use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::motion::{Soft, spinner};
use super::moodle_tasks;
use super::state;
use super::theme::{Theme, control, font, iconsize, moodle as metrics, radius, space, tint};
use super::widgets::*;
use crate::core::i18n::tr;
use crate::core::shortcuts::ShortcutAction;
use crate::core::moodle::assign::{Kind, News, Snapshot};

const KEEP_READ: i64 = 30 * 86400;

/// What is shown under "Neues": unread first is not needed, newest first, read ones grey for a month.
pub fn shown(snapshot: &Snapshot, now: i64) -> Vec<News> {
    let mut out: Vec<News> = snapshot.news.iter().filter(|n| !n.read || now - n.at < KEEP_READ).cloned().collect();
    out.sort_by_key(|n| std::cmp::Reverse(n.at));
    out
}

fn ago(at: i64, now: i64) -> String {
    if (0..60).contains(&(now - at)) {
        return tr("gerade eben");
    }
    match chrono::DateTime::from_timestamp(at, 0) {
        Some(t) if at > 0 => crate::core::day::countdown(t.with_timezone(&chrono::Local), chrono::Local::now()),
        _ => String::new(),
    }
}

/// Opens where a piece of news points and marks it read.
pub fn open(news: &News, cx: &mut App) {
    moodle_tasks::mark_read(vec![news.key.clone()], cx);
    if news.task > 0 {
        super::moodle_submit::show_task(news.task, cx);
    } else if !news.url.is_empty() {
        crate::core::library::open_path(&news.url);
    }
}

/// The list of news from Moodle: one sentence each, a click leads there.
pub struct NewsView {
    focus: FocusHandle,
    selected: usize,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl NewsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let subs = vec![cx.observe(&moodle_tasks::entity(cx), |_, _, cx| cx.notify())];
        Self { focus: cx.focus_handle(), selected: 0, scroll: ScrollHandle::new(), _subs: subs }
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    fn on_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if m.platform || m.control || m.alt {
            return;
        }
        let snapshot = moodle_tasks::read(cx, |t| t.snapshot.clone());
        let list = shown(&snapshot, chrono::Utc::now().timestamp());
        if list.is_empty() {
            return;
        }
        match e.keystroke.key.as_str() {
            "down" => {
                self.selected = (self.selected + 1).min(list.len() - 1);
                self.scroll.scroll_to_item(self.selected);
            }
            "up" => {
                self.selected = self.selected.saturating_sub(1);
                self.scroll.scroll_to_item(self.selected);
            }
            "enter" => {
                if let Some(n) = list.get(self.selected) {
                    open(n, cx);
                }
            }
            "space" => {
                if let Some(n) = list.get(self.selected) {
                    moodle_tasks::mark_read(vec![n.key.clone()], cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn row(n: &News, i: usize, selected: bool, place: Option<(String, Hsla)>, now: i64, t: &Theme) -> AnyElement {
        let kind = n.kind.unwrap_or(Kind::Moodle);
        let news = n.clone();
        let key = n.key.clone();
        let read = n.read;
        div()
            .id(("neues", i))
            .group("neues-row")
            .mx(px(space::S))
            .px(px(space::S))
            .py(px(space::S))
            .rounded(px(radius::CONTROL))
            .when(selected, |d| d.bg(t.accent.opacity(tint::SELECTED)))
            .soft(t.ink.opacity(tint::HOVER_ROW), radius::CONTROL)
            .cursor_pointer()
            .key_nav()
            .on_click(move |_, _, cx| open(&news, cx))
            .flex()
            .items_center()
            .gap(px(space::S))
            .child(div().flex_none().size(px(metrics::UNREAD)).rounded_full().when(!read, |d| d.bg(t.accent)))
            .child(icon(kind.icon(), iconsize::S, if read { t.tertiary } else { t.secondary }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .child(div().truncate().text_color(if read { t.secondary } else { t.primary }).font_weight(if read { FontWeight::NORMAL } else { FontWeight::MEDIUM }).child(format!("{}: {}", kind_word(kind), n.title)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .min_w_0()
                            .text_size(px(font::CAPTION))
                            .text_color(t.secondary)
                            .when(!n.line.is_empty(), |d| d.child(div().min_w_0().truncate().child(n.line.clone())))
                            .when_some(place, |d, (name, color)| d.child("·").child(div().flex_none().size(px(space::S)).rounded_full().bg(color)).child(div().flex_none().child(name))),
                    ),
            )
            .child(div().flex_none().text_size(px(font::CAPTION)).text_color(t.tertiary).child(ago(n.at, now)))
            .when(!read, |d| {
                d.child(
                    div()
                        .id(("neues-read", i))
                        .flex_none()
                        .size(px(control::S))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(radius::INNER))
                        .when(!selected, |d| d.invisible().group_hover("neues-row", Styled::visible))
                        .soft(t.ink.opacity(tint::HOVER), radius::INNER)
                        .cursor_pointer()
                        .key_nav()
                        .tooltip(tip(tr("Gelesen")))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            moodle_tasks::mark_read(vec![key.clone()], cx);
                        })
                        .child(icon("check", iconsize::S, t.secondary)),
                )
            })
            .into_any_element()
    }
}

fn kind_word(kind: Kind) -> String {
    match kind {
        Kind::Comment => tr("Neuer Kommentar"),
        Kind::Feedback => tr("Feedback"),
        Kind::Grade => tr("Neue Note"),
        Kind::NewTask => tr("Neue Aufgabe"),
        Kind::Changed => tr("Frist geändert"),
        Kind::DueSoon => tr("Bald fällig"),
        Kind::Moodle => tr("Moodle"),
    }
}

impl Render for NewsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let snapshot: Arc<Snapshot> = moodle_tasks::read(cx, |t| t.snapshot.clone());
        let now = chrono::Utc::now().timestamp();
        let list = shown(&snapshot, now);
        let root = div().id("neues").track_focus(&self.focus).key_context("MoodleNews").size_full().flex().flex_col().on_key_down(cx.listener(Self::on_key));
        if list.is_empty() {
            let (checking, problem) = moodle_tasks::read(cx, |t| (t.checking, t.problem.clone()));
            let check = |id: &'static str, label: String| div().pt(px(space::S)).child(Button::new(id).small().label(label).on_click(|_, _, cx| moodle_tasks::check(true, cx)));
            let body = match problem {
                _ if checking && snapshot.fetched == 0 => div().size_full().flex().items_center().justify_center().child(spinner(iconsize::L, t.secondary)),
                Some(e) if snapshot.fetched == 0 => unavailable("cloud-off", tr("Noch nicht geladen"), e.message(), &t).child(check("neues-retry", tr("Erneut versuchen"))),
                _ => unavailable("inbox", tr("Nichts Neues"), tr("Kommentare, Feedback und Noten aus Moodle erscheinen hier."), &t).child(check("neues-check", tr("Jetzt prüfen"))),
            };
            return root.child(body);
        }
        let lib = state::lib(cx).read(cx);
        let unread = list.iter().filter(|n| !n.read).count();
        self.selected = self.selected.min(list.len() - 1);
        let mut col = div().id("neues-list").size_full().overflow_y_scroll().track_scroll(&self.scroll).flex().flex_col().py(px(space::S));
        for (i, n) in list.iter().enumerate() {
            let place = lib.deadline_for_task(n.task).and_then(|id| lib.assignment(id)).and_then(|a| lib.module(a)).map(|m| (if m.name.trim().is_empty() { m.code.clone() } else { m.name.clone() }, t.palette(&m.color)));
            col = col.child(Self::row(n, i, i == self.selected, place, now, &t));
        }
        let bar = (unread > 0).then(|| {
            div().flex_none().flex().justify_end().px(px(space::L)).pt(px(space::S)).child(
                Button::new("neues-all-read")
                    .ghost()
                    .small()
                    .icon(menu_icon("check-check"))
                    .label(tr("Alle gelesen"))
                    .tooltip(format!("{}{}", tr("Alle gelesen"), ShortcutAction::MarkAllRead.hint()))
                    .on_click(|_, _, cx| moodle_tasks::mark_all_read(cx)),
            )
        });
        root.children(bar).child(div().relative().flex_1().min_h_0().child(col).vertical_scrollbar(&self.scroll))
    }
}
