//! The sheet that lets Moodle, and only Moodle, go through the university network.
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::Disableable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::motion::Soft;
use super::quick::Dismissed;
use super::theme::{Theme, font, iconsize, radius, space};
use super::widgets::*;
use crate::core::i18n::tr;
use crate::core::moodle::access::{self, Access, Detected};
use crate::core::moodle::account;

const PAUSE: Duration = Duration::from_millis(700);

#[derive(Clone, PartialEq)]
enum Check {
    Idle,
    Running,
    Works,
    Failed(String),
}

/// The sheet: hand over a file or an address, connect, and from then on leave it alone.
pub struct MoodleAccess {
    paste: Entity<TextareaState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    address: Entity<InputState>,
    known_address: Option<String>,
    candidate: Option<Detected>,
    broken_shown: bool,
    typed: u64,
    replacing: bool,
    check: Check,
    removed: Option<Access>,
    prefill: Option<(String, String)>,
    focus_paste: bool,
    paste_clear: bool,
    run: u64,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Dismissed> for MoodleAccess {}

/// Opens the sheet; `address` is the Moodle address when the page knows it.
pub fn open(address: Option<String>, window: &mut Window, cx: &mut App) {
    super::sheets::show_sheet(520., window, cx, move |window, cx| MoodleAccess::new(address, window, cx));
}

/// The quiet line under the sign-in card that leads to the sheet.
pub fn entry(address: String, t: &Theme) -> Div {
    let address = Some(address).filter(|a| !a.trim().is_empty());
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(space::XS))
        .mt(px(space::L))
        .text_size(px(font::CALLOUT))
        .child(div().text_color(t.secondary).child(tr("Moodle nur im Uni-Netz erreichbar?")))
        .child(link_button("moodle-access-entry", tr("Über das Uni-Netz verbinden"), t).on_click(move |_, window, cx| open(address.clone(), window, cx)))
}

impl MoodleAccess {
    fn new(address: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let paste = cx.new(|cx| TextareaState::new(window, cx).placeholder(tr("Proxy-Adresse, z. B. socks5://proxy.uni-beispiel.de:1080, oder Inhalt der WireGuard-Datei")).auto_grow(2, 6));
        let user = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let address_field = cx.new(|cx| InputState::new(window, cx).placeholder(tr("moodle.uni-beispiel.de")));
        let enter = |p: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                p.connect(false, cx);
            }
        };
        let subs = vec![
            cx.subscribe(&paste, |p, field, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    let text = field.read(cx).value().to_string();
                    p.detect_text(text, cx);
                }
            }),
            cx.subscribe(&user, enter),
            cx.subscribe(&password, enter),
            cx.subscribe(&address_field, enter),
        ];
        let known_address = address.or_else(|| account::load().map(|a| a.site)).filter(|a| !a.trim().is_empty());
        Self {
            paste,
            user,
            password,
            address: address_field,
            known_address,
            candidate: None,
            broken_shown: false,
            typed: 0,
            replacing: false,
            check: Check::Idle,
            removed: None,
            prefill: None,
            focus_paste: true,
            paste_clear: false,
            run: 0,
            _subs: subs,
        }
    }

    fn detect_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.typed += 1;
        self.broken_shown = false;
        self.check = Check::Idle;
        if text.trim().is_empty() {
            self.candidate = None;
            cx.notify();
            return;
        }
        let found = access::detect(&text, None);
        if let Detected::Broken(_) = found {
            let typed = self.typed;
            cx.spawn(async move |p, cx| {
                cx.background_executor().timer(PAUSE).await;
                let _ = p.update(cx, |p, cx| {
                    if p.typed == typed {
                        p.broken_shown = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.take(found, cx);
    }

    fn take(&mut self, found: Detected, cx: &mut Context<Self>) {
        if let Detected::Ready(Access::Proxy { proxy }) = &found {
            self.prefill = Some((proxy.user.clone(), proxy.password.clone()));
        }
        self.candidate = Some(found);
        self.check = Check::Idle;
        cx.notify();
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        super::platform::choose_file(cx, move |path: PathBuf, cx| {
            let found = access::read_file(&path);
            let _ = me.update(cx, |p, cx| {
                p.typed += 1;
                p.broken_shown = true;
                p.take(found, cx);
            });
        });
    }

    fn dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let Some(path) = paths.paths().first().cloned() else { return };
        self.typed += 1;
        self.broken_shown = true;
        self.take(access::read_file(&path), cx);
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.candidate = None;
        self.check = Check::Idle;
        self.broken_shown = false;
        self.focus_paste = true;
        self.prefill = Some((String::new(), String::new()));
        self.paste_clear = true;
        cx.notify();
    }

    fn ready(&self, cx: &App) -> Option<Access> {
        match &self.candidate {
            Some(Detected::Ready(Access::Proxy { proxy })) => {
                let mut proxy = proxy.clone();
                proxy.user = self.user.read(cx).value().trim().to_string();
                proxy.password = self.password.read(cx).value().to_string();
                Some(Access::Proxy { proxy })
            }
            Some(Detected::Ready(a)) => Some(a.clone()),
            _ => None,
        }
    }

    fn moodle_address(&self, cx: &App) -> Option<String> {
        self.known_address.clone().or_else(|| Some(self.address.read(cx).value().trim().to_string()).filter(|a| !a.is_empty()))
    }

    fn connect(&mut self, anyway: bool, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(candidate) = self.ready(cx) else { return };
        let address = self.moodle_address(cx);
        if address.is_none() && !anyway {
            self.check = Check::Failed(tr("Gib die Moodle-Adresse ein, dann kann Schrumbi die Verbindung prüfen."));
            cx.notify();
            return;
        }
        self.run += 1;
        let run = self.run;
        self.check = Check::Running;
        cx.notify();
        let task = cx.background_spawn(async move {
            if !anyway && let Some(address) = &address {
                access::test(&candidate, address, None)?;
            }
            access::save(&candidate).map_err(|_| tr("Schrumbi konnte den Zugang nicht speichern."))
        });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if p.run != run {
                    return;
                }
                match result {
                    Ok(()) => {
                        p.check = if anyway { Check::Idle } else { Check::Works };
                        p.candidate = None;
                        p.replacing = false;
                        p.removed = None;
                        p.paste_clear = true;
                        if super::moodle_page::signed_in(cx) {
                            super::moodle_page::with_page(cx, super::moodle_page::MoodlePage::refresh);
                        }
                    }
                    Err(e) => p.check = Check::Failed(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_saved(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(saved) = access::load() else { return };
        let Some(address) = self.moodle_address(cx) else {
            self.check = Check::Failed(tr("Gib die Moodle-Adresse ein, dann kann Schrumbi die Verbindung prüfen."));
            cx.notify();
            return;
        };
        self.run += 1;
        let run = self.run;
        self.check = Check::Running;
        cx.notify();
        let task = cx.background_spawn(async move { access::test(&saved, &address, None) });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if p.run == run {
                    p.check = match result {
                        Ok(()) => Check::Works,
                        Err(e) => Check::Failed(e),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let old = access::load();
        self.run += 1;
        self.check = Check::Idle;
        self.replacing = false;
        self.candidate = None;
        let task = cx.background_spawn(async move { access::forget() });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                match result {
                    Ok(()) => p.removed = old,
                    Err(_) => p.check = Check::Failed(tr("Schrumbi konnte den Zugang nicht entfernen.")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn undo_remove(&mut self, cx: &mut Context<Self>) {
        let Some(old) = self.removed.take() else { return };
        let task = cx.background_spawn(async move { access::save(&old) });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if result.is_err() {
                    p.check = Check::Failed(tr("Schrumbi konnte den Zugang nicht speichern."));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn header(&self, t: &Theme) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(div().flex().items_center().gap(px(space::S)).child(icon("shield-check", iconsize::L, t.accent)).child(div().text_size(px(font::TITLE3)).font_weight(FontWeight::BOLD).child(tr("Moodle über das Uni-Netz"))))
            .child(div().text_color(t.secondary).child(tr("Ist Moodle nur auf dem Campus oder mit VPN erreichbar? Dann kann Schrumbi das VPN oder den Proxy deiner Uni nutzen – nur für Moodle. Alles andere auf deinem Computer bleibt, wie es ist.")))
    }

    fn notice(text: String, icon_name: &'static str, color: Hsla, t: &Theme) -> Div {
        div().flex().items_start().gap(px(space::S)).text_size(px(font::CALLOUT)).child(div().pt(px(1.)).child(icon(icon_name, iconsize::S, color))).child(div().flex_1().min_w_0().child(text)).text_color(t.ink)
    }

    fn check_line(&self, t: &Theme) -> Option<Div> {
        match &self.check {
            Check::Works => Some(Self::notice(tr("Klappt – Moodle antwortet."), "circle-check", t.green, t)),
            Check::Failed(e) => Some(Self::notice(e.clone(), "info", t.secondary, t)),
            _ => None,
        }
    }

    fn drop_zone(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let accent = t.accent;
        let tint = t.content.blend(accent.opacity(0.10));
        div()
            .id("moodle-access-drop")
            .soft(t.ink.opacity(0.03), radius::CARD)
            .key_nav()
            .cursor_pointer()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(space::XS))
            .p(px(space::L))
            .rounded(px(radius::CARD))
            .border_1()
            .border_dashed()
            .border_color(t.separator)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent).bg(tint))
            .on_drop(cx.listener(|p, paths: &ExternalPaths, _, cx| p.dropped(paths, cx)))
            .on_click(cx.listener(|p, _, _, cx| p.choose(cx)))
            .tooltip(tip(tr("Datei auswählen")))
            .child(icon("file-up", iconsize::L, t.secondary))
            .child(div().text_color(t.ink).child(tr("WireGuard-Datei (.conf) hierher ziehen")))
            .child(div().text_size(px(font::CALLOUT)).text_color(accent).child(tr("Datei auswählen…")))
    }

    fn setup(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col().gap(px(space::M));
        let footer = caption(tr("OpenVPN, Cisco AnyConnect oder IPsec? Das geht nur für den ganzen Computer: Schalte das VPN wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst."), t);
        let running = self.check == Check::Running;
        match &self.candidate {
            Some(Detected::Ready(found)) => {
                body = body.child(Self::notice(found.summary(), "circle-check", t.green, t));
                if matches!(found, Access::Proxy { .. }) {
                    let field = |label: String, input: &Entity<InputState>| div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(label)).child(Input::new(input));
                    body = body
                        .child(div().flex().gap(px(space::M)).child(field(tr("Benutzername"), &self.user).flex_1()).child(field(tr("Passwort"), &self.password).flex_1()))
                        .child(caption(tr("Nur nötig, wenn der Proxy eine Anmeldung verlangt."), t));
                }
                if self.known_address.is_none() {
                    body = body.child(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Moodle-Adresse"))).child(Input::new(&self.address)));
                }
                let failed = matches!(self.check, Check::Failed(_));
                body = body.children(self.check_line(t)).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::M))
                        .child(Button::new("moodle-access-connect").primary().label(if failed { tr("Erneut versuchen") } else { tr("Verbinden") }).loading(running).disabled(running).on_click(cx.listener(|p, _, _, cx| p.connect(false, cx))))
                        .child(Button::new("moodle-access-back").label(tr("Zurück")).disabled(running).on_click(cx.listener(|p, _, _, cx| p.back(cx))))
                        .when(failed, |d| d.child(link_button("moodle-access-anyway", tr("Trotzdem speichern"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|p, _, _, cx| p.connect(true, cx))))),
                );
            }
            Some(Detected::Unsupported(kind)) => {
                body = body.child(div().p(px(space::M)).rounded(px(radius::CONTROL)).bg(t.ink.opacity(0.04)).child(Self::notice(kind.message(), "info", t.secondary, t))).child(
                    div()
                        .flex()
                        .gap(px(space::M))
                        .child(Button::new("moodle-access-other").label(tr("Andere Datei wählen")).on_click(cx.listener(|p, _, _, cx| p.choose(cx))))
                        .child(Button::new("moodle-access-back").label(tr("Zurück")).on_click(cx.listener(|p, _, _, cx| p.back(cx)))),
                );
            }
            _ => {
                let broken = match &self.candidate {
                    Some(Detected::Broken(why)) if self.broken_shown => Some(why.clone()),
                    _ => None,
                };
                body = body
                    .child(self.drop_zone(t, cx))
                    .child(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Oder einfügen"))).child(Textarea::new(&self.paste)))
                    .children(broken.map(|why| Self::notice(why, "info", t.secondary, t)));
                if self.replacing {
                    body = body.child(div().flex().child(Button::new("moodle-access-keep").label(tr("Abbrechen")).on_click(cx.listener(|p, _, _, cx| {
                        p.replacing = false;
                        p.candidate = None;
                        cx.notify();
                    }))));
                }
            }
        }
        body.child(footer)
    }

    fn saved(&self, saved: &Access, t: &Theme, cx: &mut Context<Self>) -> Div {
        let running = self.check == Check::Running;
        let tested = !matches!(self.check, Check::Idle | Check::Running);
        div()
            .flex()
            .flex_col()
            .gap(px(space::M))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .p(px(space::M))
                    .rounded(px(radius::CONTROL))
                    .bg(t.ink.opacity(0.04))
                    .child(div().font_weight(FontWeight::MEDIUM).child(tr("Moodle läuft über das Uni-Netz.")))
                    .child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(saved.summary())),
            )
            .when(self.known_address.is_none(), |d| d.child(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Moodle-Adresse"))).child(Input::new(&self.address))))
            .children(self.check_line(t))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(Button::new("moodle-access-test").label(if tested { tr("Erneut testen") } else { tr("Verbindung testen") }).loading(running).disabled(running).on_click(cx.listener(|p, _, _, cx| p.test_saved(cx))))
                    .child(Button::new("moodle-access-replace").label(tr("Ersetzen…")).disabled(running).on_click(cx.listener(|p, _, _, cx| {
                        p.replacing = true;
                        p.check = Check::Idle;
                        p.focus_paste = true;
                        cx.notify();
                    })))
                    .child(div().flex_1())
                    .child(link_button("moodle-access-remove", tr("Entfernen"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|p, _, _, cx| p.remove(cx)))),
            )
            .child(caption(tr("„In Moodle öffnen“ startet deinen Browser. Der nutzt diesen Zugang nicht."), t))
    }
}

impl Render for MoodleAccess {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        if let Some((user, password)) = self.prefill.take() {
            self.user.update(cx, |s, cx| s.set_value(user, window, cx));
            self.password.update(cx, |s, cx| s.set_value(password, window, cx));
        }
        if std::mem::take(&mut self.paste_clear) {
            self.paste.update(cx, |s, cx| s.set_value("", window, cx));
        }
        let saved = access::load();
        let setting_up = saved.is_none() || self.replacing;
        if std::mem::take(&mut self.focus_paste) && setting_up && self.candidate.is_none() {
            self.paste.update(cx, |s, cx| s.focus(window, cx));
        }
        let removed = self.removed.is_some().then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .text_size(px(font::CALLOUT))
                .child(icon("circle-check", iconsize::S, t.secondary))
                .child(div().flex_1().child(tr("Entfernt. Moodle geht wieder den normalen Weg.")))
                .child(link_button("moodle-access-undo", tr("Rückgängig"), &t).on_click(cx.listener(|p, _, _, cx| p.undo_remove(cx))))
        });
        let body = match &saved {
            Some(a) if !self.replacing => self.saved(a, &t, cx),
            _ => self.setup(&t, cx),
        };
        div().id("moodle-access").flex().flex_col().gap(px(space::L)).p(px(space::XL)).child(self.header(&t)).children(removed).child(body)
    }
}
