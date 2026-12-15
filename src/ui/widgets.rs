use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

use gpui_kit::component::Icon;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::browser::DraggedFile;
use super::drive::Mark;
use super::motion::{self, Soft};
use super::state::{self, act};
use super::theme::{Theme, font, radius, space, iconsize};
use crate::core::i18n::{tr, trf};
use crate::core::library::{self, Library};
use crate::core::model::{Assignment, Kind, Status};
use crate::core::naming::extension;

/// Digits of equal width, for numbers that change or stand in columns.
pub fn tabular() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".to_string(), 1)]))
}

/// Makes a clickable element reachable with Tab; Enter and Space then click it.
pub trait KeyNav {
    fn key_nav(self) -> Self;
}

impl KeyNav for Stateful<Div> {
    fn key_nav(self) -> Self {
        let ring = super::theme::ring::fill();
        super::drive::marked(self, "clickable").tab_index(0).focus_visible(move |s| s.bg(ring))
    }
}

/// A Lucide icon from `assets/icons`, tinted like an SF Symbol.
pub fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).size(px(size)).flex_none().text_color(color)
}

/// File-type icon from the Material Icon Theme, as in VS Code.
pub fn file_icon(path: &Path, size: f32) -> Img {
    let name = match extension(&path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).to_lowercase().as_str() {
        "md" | "markdown" | "mdown" => "markdown",
        "pdf" => "pdf",
        "doc" | "docx" | "pages" | "odt" | "rtf" | "rtfd" => "word",
        "ppt" | "pptx" | "key" | "odp" => "powerpoint",
        "xls" | "xlsx" | "numbers" | "ods" | "csv" | "tsv" => "table",
        "png" | "jpg" | "jpeg" | "heic" | "gif" | "webp" | "tiff" | "bmp" => "image",
        "svg" => "svg",
        "mp4" | "mov" | "m4v" | "avi" => "video",
        "mp3" | "m4a" | "wav" | "aiff" => "audio",
        "zip" | "rar" | "7z" | "tar" | "gz" => "zip",
        "json" => "json",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "js" | "jsx" | "mjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "swift" => "swift",
        "java" => "java",
        "py" => "python",
        "c" | "h" => "c",
        "cpp" | "hpp" | "cc" => "cpp",
        "yml" | "yaml" => "yaml",
        "tex" | "bib" => "tex",
        "xml" | "plist" => "xml",
        "fig" => "figma",
        "sketch" => "sketch",
        "ttf" | "otf" | "woff" | "woff2" => "font",
        _ if path.is_dir() => "folder-base",
        _ => "document",
    };
    img(SharedString::from(format!("fileicons/{name}.svg"))).size(px(size)).flex_none()
}

/// Icon for menus and component buttons.
pub fn menu_icon(name: &str) -> Icon {
    Icon::empty().path(SharedString::from(format!("icons/{name}.svg")))
}

/// Accent strength behind a selected list row, clearly apart from the grey hover.
pub const SELECTED_ROW: f32 = 0.2;

/// How long after a right click tooltips stay away, so none covers the context menu that just opened.
const TOOLTIP_PAUSE: std::time::Duration = std::time::Duration::from_secs(3);

struct LastRightClick(std::time::Instant);

impl Global for LastRightClick {}

struct NoTooltip;

impl Render for NoTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Notes a right click for `tip`; call it from the window's root.
pub fn pause_tooltips(cx: &mut App) {
    cx.set_global(LastRightClick(std::time::Instant::now()));
}

/// Tooltip builder for `.tooltip(...)`.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| {
        if cx.try_global::<LastRightClick>().is_some_and(|c| c.0.elapsed() < TOOLTIP_PAUSE) {
            return cx.new(|_| NoTooltip).into();
        }
        gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
    }
}

pub fn text(s: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div().text_size(px(size)).text_color(color).child(s.into())
}

pub fn caption(s: impl Into<SharedString>, t: &Theme) -> Div {
    text(s, font::CAPTION, t.secondary)
}

/// Module dot plus code.
pub fn module_tag(code: &str, color: Hsla) -> Div {
    div().flex().items_center().gap(px(space::XS)).child(div().size(px(space::S)).rounded_full().bg(color)).child(code.to_string())
}

/// Capsule with the module code on a tinted background.
pub fn module_chip(code: &str, color: Hsla) -> Div {
    div().px(px(space::S)).py(px(space::XXS)).rounded_full().bg(color.opacity(0.18)).text_color(color).text_size(px(font::CAPTION)).font_weight(FontWeight::SEMIBOLD).child(code.to_string())
}

/// Left half of a disc, inset like the Swift `Circle().trim(0, 0.5)` in the status glyph.
fn half_disc(color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let c = bounds.center();
            let r = bounds.size.width / 2. - px(3.);
            let mut b = PathBuilder::fill();
            b.move_to(point(c.x, c.y - r));
            for i in 0..=32 {
                let a = -TAU / 4. - TAU / 2. * i as f32 / 32.;
                b.line_to(point(c.x + r * a.cos(), c.y + r * a.sin()));
            }
            b.close();
            if let Ok(p) = b.build() {
                window.paint_path(p, color);
            }
        },
    )
    .absolute()
    .size_full()
}

/// The Things-style completion glyph.
pub fn status_glyph(status: Status, kind: Kind, optional: bool, tint: Hsla, size: f32, t: &Theme) -> AnyElement {
    let base = div().size(px(size)).flex_none().rounded_full().flex().items_center().justify_center();
    let mark = |name: &str, color: Hsla, scale: f32| icon(name, size * scale, color);
    match status {
        Status::Uploaded | Status::Done => base.bg(t.green).child(mark("check", white(), 0.62)).into_any_element(),
        Status::Skipped => base.bg(t.gray.opacity(0.35)).child(mark("minus", white(), 0.62)).into_any_element(),
        Status::Ready => base.border(px(1.6)).border_color(t.blue).child(mark("check", t.blue, 0.58)).into_any_element(),
        Status::InProgress => base.border(px(1.6)).border_color(t.orange).relative().child(half_disc(t.orange)).into_any_element(),
        Status::Overdue => base.border(px(1.8)).border_color(t.red).into_any_element(),
        Status::Open if kind == Kind::Exam => div().size(px(size)).flex().items_center().justify_center().child(mark("graduation-cap", tint, 0.85)).into_any_element(),
        Status::Open => {
            let ring = base.border(px(1.5)).border_color(tint.opacity(0.8));
            if optional { ring.border_dashed() } else { ring }.into_any_element()
        }
    }
}

fn status_help(a: &Assignment, status: Status) -> String {
    if status.is_closed() {
        crate::core::i18n::trf("%@ – klicken zum Zurücksetzen", &[&status.label()])
    } else if a.upload {
        tr("Als hochgeladen markieren")
    } else {
        tr("Als erledigt markieren")
    }
}

/// Clickable completion control that toggles done and stops the click from selecting the row.
pub fn status_toggle(a: &Assignment, lib: &Library, size: f32, t: &Theme) -> Stateful<Div> {
    let status = lib.status(a);
    let tint = t.palette(lib.module(a).map_or("blue", |m| m.color.as_str()));
    let id = a.id.clone();
    let help = status_help(a, status);
    div()
        .id(SharedString::from(format!("toggle-{}", a.id)))
        .flex_none()
        .relative()
        .rounded_full()
        .cursor_pointer().key_nav()
        .soft(t.ink.opacity(0.08), radius::FULL)
        .child(status_glyph(status, a.kind, a.optional, tint, size, t))
        .child(motion::done_pulse("done", status.is_closed() && status != Status::Skipped, size))
        .tooltip(tip(help))
        .on_click(move |e, _, cx| {
            cx.stop_propagation();
            if e.click_count() < 2 {
                if state::read(cx, |l| l.is_moodle(&id)) {
                    super::upload::begin(&id, cx);
                } else {
                    act(cx, |l| l.toggle_done(&id));
                }
            }
        })
}

/// The small cloud beside a deadline that comes from Moodle.
pub fn moodle_mark(id: &str, t: &Theme) -> Stateful<Div> {
    div().id(SharedString::from(format!("moodle-mark-{id}"))).flex_none().flex().items_center().tooltip(tip(tr("Aus Moodle"))).child(icon("cloud", iconsize::XS, t.tertiary))
}

/// The status actions offered in context menus and the inspector's "…" menu.
pub fn status_menu(menu: PopupMenu, id: &str, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let lib = state::lib(cx);
    let l = lib.read(cx);
    let Some(a) = l.assignment(id).cloned() else { return menu };
    let e = l.evaluation(&a);
    let manual = l.manual_for(&a).is_some();
    let course = l.moodle_task(id).map(|task| (task.course, l.module(&a).map(|m| m.name.clone()).unwrap_or_default()));
    let renames = if a.tracks_files() { super::convention_rename::named_menu_items(&e.files, cx) } else { Vec::new() };
    let mut menu = menu;
    let item = |label: String, icon_name: &'static str, f: Box<dyn Fn(&mut App)>| PopupMenuItem::new(label).icon(menu_icon(icon_name)).on_click(move |_, _, cx| f(cx));
    let set = |s: Option<Status>| {
        let id = id.to_string();
        Box::new(move |cx: &mut App| act(cx, |l| l.set_status(s, &id, true))) as Box<dyn Fn(&mut App)>
    };
    let moodle = l.is_moodle(id);
    if moodle {
        let id2 = id.to_string();
        menu = menu.item(item(tr("Abgeben…"), "file-up", Box::new(move |cx| super::upload::begin(&id2, cx)))).separator();
    } else if a.upload && !e.status.is_closed() {
        let id2 = id.to_string();
        menu = menu.item(item(tr("Hochladen…"), "file-up", Box::new(move |cx| super::upload::begin(&id2, cx)))).separator();
    }
    menu = if a.upload && !moodle { menu.item(item(tr("Hochgeladen"), "circle-check", set(Some(Status::Uploaded)))) } else { menu.item(item(tr("Erledigt"), "circle-check", set(Some(Status::Done)))) };
    if a.kind == Kind::Submission && !moodle {
        menu = menu.item(item(tr("In Arbeit"), "circle-dot", set(Some(Status::InProgress))));
    }
    menu = menu.item(item(tr("Entfällt"), "circle-minus", set(Some(Status::Skipped))));
    if e.is_override {
        menu = menu.separator().item(item(if e.status == Status::Skipped { tr("Wieder offen") } else { tr("Automatisch erkennen") }, "undo-2", set(None)));
    }
    menu = menu.separator();
    if moodle {
        let id2 = id.to_string();
        menu = menu.item(item(tr("Eigene Frist…"), "calendar-clock", Box::new(move |cx| act(cx, |l| l.reschedule_id = Some(id2.clone())))));
        if let Some((course, name)) = course {
            menu = menu.submenu_with_icon(Some(menu_icon("calendar-check")), tr("Fristen dieses Kurses"), window, cx, move |m, _, cx| course_plan_items(m, course, name.clone(), cx));
        }
    } else if !a.is_manual() {
        let id2 = id.to_string();
        menu = menu.item(item(tr("Termin verschieben…"), "calendar-clock", Box::new(move |cx| act(cx, |l| l.reschedule_id = Some(id2.clone())))));
    }
    if a.tracks_files() {
        let (id2, id3) = (id.to_string(), id.to_string());
        let folder = a.folder.ancestors().find(|p| p.is_dir()).map(Path::to_path_buf).unwrap_or_else(|| a.folder.clone());
        menu = menu
            .item(item(tr("Neue Notiz"), "square-pen", Box::new(move |cx| new_assignment_note(&id3, cx))))
            .item(item(tr("Datei zuordnen…"), "link", Box::new(move |cx| act(cx, |l| l.link_pick = Some(id2.clone())))))
            .item(item(tr("Abgabeordner öffnen"), "folder", Box::new(move |_| library::open_path(&folder))));
        for rename in renames {
            menu = menu.item(rename);
        }
    }
    if manual && !moodle {
        let id2 = id.to_string();
        menu = menu.separator().item(item(tr("Löschen"), "trash-2", Box::new(move |cx| act(cx, |l| l.remove_manual(&id2)))));
    }
    menu
}

/// The three ways a Moodle course's dates can count, the current one checked.
pub fn course_plan_items(mut menu: PopupMenu, course: i64, name: String, cx: &App) -> PopupMenu {
    use crate::core::model::CoursePlan;
    let current = state::read(cx, |l| l.course_plan(course));
    for (plan, label) in [(None, tr("Einplanen")), (Some(CoursePlan::Hint), tr("Nur als Hinweis")), (Some(CoursePlan::Off), tr("Nicht einplanen"))] {
        let name = name.clone();
        menu = menu.item(PopupMenuItem::new(label).checked(current == plan).on_click(move |_, _, cx| act(cx, |l| l.set_course_plan(course, &name, plan))));
    }
    menu
}

/// Makes a note that belongs to the deadline and opens it.
pub fn new_assignment_note(id: &str, cx: &mut App) {
    if let Some(p) = act(cx, |l| l.create_assignment_note(id)) {
        state::reindex(cx);
        act(cx, |l| l.open_document(&p));
    }
}

/// The deadlines a file may belong to, checked where it does; picking one links or unlinks it.
pub fn deadline_items(mut menu: PopupMenu, path: &Path, cx: &App) -> PopupMenu {
    let (choices, now) = state::read(cx, |l| (l.link_choices(path), l.now));
    if choices.is_empty() {
        return menu.item(PopupMenuItem::new(tr("Keine offenen Abgaben")).disabled(true));
    }
    for (a, on) in choices {
        let (p, id) = (path.to_path_buf(), a.id.clone());
        let label = format!("{} · {}", library::deadline_label(&a), crate::core::day::countdown(a.due, now));
        menu = menu.item(PopupMenuItem::new(label).checked(on).on_click(move |_, _, cx| act(cx, |l| l.toggle_link(&p, &id))));
    }
    menu
}

/// "Abgabe zuordnen ›" for a file's context menu.
pub fn deadline_submenu(menu: PopupMenu, path: &Path, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let path = path.to_path_buf();
    menu.submenu_with_icon(Some(menu_icon("link")), tr("Abgabe zuordnen"), window, cx, move |m, _, cx| deadline_items(m, &path, cx))
}

/// Common file actions for context menus.
pub fn file_menu(menu: PopupMenu, path: PathBuf) -> PopupMenu {
    let root = crate::core::vault::index::current().root.clone();
    let in_obsidian = !root.as_os_str().is_empty() && root.join(".obsidian").is_dir() && path.starts_with(&root);
    let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path);
    menu.item(PopupMenuItem::new(tr("Öffnen")).on_click(move |_, _, cx| act(cx, |l| l.open_file(&p1))))
        .when(in_obsidian, |m| m.item(PopupMenuItem::new(tr("In Obsidian öffnen")).icon(menu_icon("external-link")).on_click(move |_, _, cx| super::vault_tools::open_in_obsidian(&p4, cx))))
        .item(PopupMenuItem::new(tr("Mit Standard-App öffnen")).on_click(move |_, _, _| library::open_path(&p2)))
        .item(PopupMenuItem::new(super::platform::reveal_label()).on_click(move |_, _, _| library::reveal(&p3)))
}

/// Rounded card with a caption header, as the Swift `Tile`.
pub fn tile(id: impl Into<SharedString>, title: impl Into<SharedString>, icon_name: &str, tint: Hsla, clickable: bool, t: &Theme) -> Stateful<Div> {
    let title = title.into();
    let ink = t.ink;
    let bg = t.secondary_bg;
    let card = div()
        .id(id.into())
        .mark("tile", title.clone())
        .group("tile")
        .flex_1()
        .min_w_0()
        .min_h(px(112.))
        .p(px(space::L))
        .flex()
        .flex_col()
        .gap(px(space::S))
        .rounded(px(radius::CARD))
        .bg(bg)
        .border_1()
        .border_color(ink.opacity(0.1))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .text_size(px(font::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.secondary)
                .child(icon(icon_name, iconsize::XS, tint))
                .child(title)
                .when(clickable, |d| d.child(div().flex_1()).child(div().invisible().group_hover("tile", |s| s.visible()).child(icon("chevron-right", iconsize::XS, t.tertiary)))),
        );
    if clickable { card.cursor_pointer().key_nav().soft(ink.opacity(0.04), radius::CARD) } else { card }
}

/// Thin capsule progress bar.
pub fn progress_bar(value: f32, color: Hsla, t: &Theme) -> Div {
    div().h(px(6.)).w_full().rounded_full().bg(t.ink.opacity(0.1)).child(div().h_full().rounded_full().bg(color).w(relative(value.clamp(0., 1.))))
}

fn circle_path(center: Point<Pixels>, r: Pixels, from: f32, to: f32, width: f32) -> Option<gpui_kit::Path<Pixels>> {
    let steps = ((to - from).abs() / TAU * 96.).ceil().max(2.) as usize;
    let mut b = PathBuilder::stroke(px(width));
    for i in 0..=steps {
        let a = from + (to - from) * i as f32 / steps as f32;
        let p = point(center.x + r * a.cos(), center.y + r * a.sin());
        if i == 0 { b.move_to(p) } else { b.line_to(p) }
    }
    b.build().ok()
}

/// Circular progress with the percentage in the middle, as the Swift `ProgressRing`.
pub fn progress_ring(value: f32, size: f32, t: &Theme) -> Div {
    let (track, accent, value) = (t.ink.opacity(0.12), t.accent, value.clamp(0., 1.));
    div()
        .size(px(size))
        .flex_none()
        .relative()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let c = bounds.center();
                    let r = bounds.size.width / 2. - px(3.);
                    if let Some(p) = circle_path(c, r, 0., TAU, 6.) {
                        window.paint_path(p, track);
                    }
                    if value > 0. {
                        let start = -TAU / 4.;
                        let end = start + TAU * value;
                        if let Some(p) = circle_path(c, r, start, end, 6.) {
                            window.paint_path(p, accent);
                        }
                        for a in [start, end] {
                            if let Some(p) = circle_path(point(c.x + r * a.cos(), c.y + r * a.sin()), px(1.5), 0., TAU, 3.) {
                                window.paint_path(p, accent);
                            }
                        }
                    }
                },
            )
            .absolute()
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(font::CAPTION2))
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("{}%", (value * 100.).round() as i32)),
        )
}

/// Container with the secondary background, a hairline border and clipped rounded corners.
pub fn grouped(t: &Theme) -> Div {
    div().flex().flex_col().rounded(px(radius::CARD)).bg(t.secondary_bg).border_1().border_color(t.separator.opacity(0.6)).overflow_hidden()
}

/// A [`grouped`] container whose rows sit inset, for lists without dividers.
pub fn inset_list(t: &Theme) -> Div {
    grouped(t).p(px(space::XS))
}

pub fn divider(t: &Theme) -> Div {
    div().h(px(1.)).w_full().bg(t.separator)
}

/// Tinted banner with a hairline border, used for hints and attention groups.
pub fn banner(tint: Hsla) -> Div {
    div().p(px(space::L)).rounded(px(radius::CARD)).bg(tint.opacity(0.08)).border_1().border_color(tint.opacity(0.25))
}

/// A hint that needs an answer: what happened, optionally why, and the buttons passed as `actions`.
pub fn notice(icon_name: &str, tint: Hsla, title: impl Into<SharedString>, detail: Option<String>, actions: impl IntoElement, t: &Theme) -> Div {
    banner(tint)
        .px(px(space::L))
        .py(px(space::M))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(space::M))
        .child(
            div()
                .flex_1()
                .min_w(px(220.))
                .flex()
                .items_start()
                .gap(px(space::S))
                .child(icon(icon_name, iconsize::M, tint))
                .child(div().flex_1().min_w_0().flex().flex_col().gap(px(space::XXS)).child(div().font_weight(FontWeight::MEDIUM).child(title.into())).when_some(detail, |d, text| d.child(caption(text, t)))),
        )
        .child(div().flex_none().flex().items_center().gap(px(space::S)).child(actions))
}

/// Section heading in title3 weight.
pub fn section_title(s: impl Into<SharedString>) -> Div {
    div().text_size(px(font::TITLE3)).font_weight(FontWeight::SEMIBOLD).child(s.into())
}

/// A file Schrumbi cannot show, with the way out: its default app.
pub fn unopenable(path: &Path, locked: bool, title: impl Into<SharedString>, description: impl Into<SharedString>, t: &Theme) -> Div {
    use gpui_kit::component::Sizable as _;
    let path = path.to_path_buf();
    unavailable(if locked { "file-lock-2" } else { "file-warning" }, title, description, t).child(
        div().pt(px(space::S)).child(gpui_kit::component::button::Button::new("unopenable-open").small().label(tr("Mit Standard-App öffnen")).icon(menu_icon("square-arrow-out-up-right")).on_click(move |_, _, _| library::open_path(&path))),
    )
}

/// Empty-state placeholder like SwiftUI's `ContentUnavailableView`.
pub fn unavailable(icon_name: &str, title: impl Into<SharedString>, description: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(space::S))
        .p(px(space::XL))
        .child(icon(icon_name, iconsize::HERO, t.secondary))
        .child(div().text_size(px(font::TITLE2)).font_weight(FontWeight::BOLD).child(title.into()))
        .child(div().max_w(px(320.)).text_center().text_color(t.secondary).child(description.into()))
}

/// The label of a plain row button with hover feedback.
/// One line for a file, the same in every list: icon, name, then whatever the list adds.
pub fn file_row(id: impl Into<ElementId>, path: &Path, name: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    file_row_shaped(id, path, name, 0., t)
}

/// A file row inside an [`inset_list`]: rounded, so every row hovers with the same shape.
pub fn inset_file_row(id: impl Into<ElementId>, path: &Path, name: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    file_row_shaped(id, path, name, radius::CONTROL, t).px(px(space::S)).rounded(px(radius::CONTROL))
}

fn file_row_shaped(id: impl Into<ElementId>, path: &Path, name: impl Into<SharedString>, corner: f32, t: &Theme) -> Stateful<Div> {
    let name = name.into();
    div()
        .id(id)
        .mark("file", name.clone())
        .h(px(super::theme::control::M))
        .flex()
        .items_center()
        .gap(px(space::S))
        .cursor_pointer()
        .key_nav()
        .soft(t.ink.opacity(0.05), corner)
        .child(file_icon(path, iconsize::S))
        .child(div().flex_1().min_w_0().truncate().child(name))
}

pub fn row_button(id: impl Into<ElementId>, top: f32, bottom: f32, t: &Theme) -> Stateful<Div> {
    let hover = t.ink.opacity(0.06);
    div().id(id).w_full().cursor_pointer().key_nav().soft_clipped(hover, top, bottom)
}

/// Compact text button styled like `.borderless` / `.link` buttons.
pub fn link_button(id: impl Into<ElementId>, label: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    let accent = t.accent_text;
    let label = label.into();
    div().id(id).mark("link", label.clone()).text_color(accent).cursor_pointer().key_nav().hover(move |s| s.text_color(accent.opacity(0.8))).child(label)
}

/// Keyboard-shortcut chip.
pub fn kbd(s: impl Into<SharedString>, t: &Theme) -> Div {
    div().px(px(space::XS)).py(px(space::XXS)).rounded(px(radius::SMALL)).bg(t.ink.opacity(0.08)).text_size(px(font::CAPTION)).text_color(t.secondary).child(s.into())
}

/// The color of what still needs the user: red, or blue when the user switched deadline warnings off and only uploads wait.
pub fn alarm(lib: &Library, t: &Theme) -> Hsla {
    if lib.calm { t.blue } else { t.red }
}

/// Remaining time as the Swift `DueLabel` shows it.
pub fn due_label(lib: &Library, a: &Assignment, t: &Theme) -> Div {
    let e = lib.evaluation(a);
    let soon = !lib.calm && (a.due - lib.now).num_seconds() < 86400 && a.due > lib.now;
    let (text, color) = if e.status.is_closed() {
        (e.status.label(), t.secondary)
    } else if e.status == Status::Ready && lib.needs_action(a) {
        (tr("Upload bestätigen"), t.blue)
    } else if lib.needs_action(a) {
        (crate::core::day::countdown(a.due, lib.now), t.red)
    } else {
        (if a.due < lib.now { crate::core::day::countdown(a.due, lib.now) } else { crate::core::day::compact(a.due, lib.now) }, if soon { t.orange } else { t.secondary })
    };
    div().text_size(px(font::CALLOUT)).text_color(color).child(text)
}

/// One assignment as a list row: status, title, module, week, date and file hints.
pub fn assignment_row(lib: &Library, a: &Assignment, show_module: bool, show_date: bool, show_week: bool, t: &Theme) -> impl IntoElement + use<> {
    assignment_row_with(lib, a, show_module, show_date, show_week, None, t)
}

/// Like `assignment_row`, with `trailing` inside the row so the hover covers it.
pub fn assignment_row_with(lib: &Library, a: &Assignment, show_module: bool, show_date: bool, show_week: bool, trailing: Option<AnyElement>, t: &Theme) -> impl IntoElement + use<> {
    let e = lib.evaluation(a);
    let module = lib.module(a);
    let tint = t.palette(module.map_or("blue", |m| m.color.as_str()));
    let (menu_id, sel, pick) = (a.id.clone(), a.id.clone(), a.id.clone());
    let title = div().font_weight(FontWeight::MEDIUM).text_color(if e.status.is_closed() { t.secondary } else { t.primary }).child(a.title.clone());
    let mut meta = div().flex().items_center().gap(px(space::S)).text_size(px(font::CAPTION)).text_color(t.secondary);
    if show_module {
        meta = meta.child(module_tag(&module.map_or("?".to_string(), |m| m.badge()), tint));
    }
    if let (true, Some(w)) = (show_week, a.week) {
        meta = meta.child(format!("W{w:02}"));
    }
    meta = meta.child(if show_date { crate::core::day::due(a.due, lib.now) } else { crate::core::day::hm(a.due) });
    if !e.files.is_empty() {
        meta = meta.child(div().flex().items_center().gap(px(space::XXS)).child(icon("file", iconsize::XS, t.secondary)).child(e.files.len().to_string()));
    } else if !e.briefs.is_empty() && !e.status.is_closed() {
        meta = meta.child(div().id(SharedString::from(format!("brief-{}", a.id))).flex().items_center().gap(px(space::XXS)).child(icon("clipboard-list", iconsize::XS, t.secondary)).child(tr("Aufgabe da")).tooltip(tip(tr("Aufgabenstellung liegt im Ordner, Abgabe fehlt noch"))));
    }
    let tracks = a.tracks_files();
    let selected = lib.is_selected(&a.id);
    let moodle = lib.is_moodle(&a.id).then(|| moodle_mark(&a.id, t));
    div()
        .id(SharedString::from(format!("row-{}", a.id)))
        .relative()
        .flex()
        .items_center()
        .gap(px(space::M))
        .py(px(space::XS))
        .mx(px(-space::S))
        .px(px(space::S))
        .rounded(px(radius::INNER))
        .cursor_pointer().key_nav()
        .when(selected, |d| d.bg(t.accent.opacity(SELECTED_ROW)))
        .soft(t.ink.opacity(0.045), radius::INNER)
        .on_click(move |_, _, cx| act(cx, |l| l.select(Some(sel.clone()))))
        .on_mouse_down(MouseButton::Right, move |_, _, cx| if !state::read(cx, |l| l.is_selected(&pick)) {
            act(cx, |l| l.select(Some(pick.clone())));
        })
        .child(status_toggle(a, lib, iconsize::M, t))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(space::XS))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::S))
                        .when(a.kind != Kind::Submission, |d| d.child(icon(a.kind.icon(), iconsize::XS, t.secondary)))
                        .child(if e.status == Status::Skipped { title.line_through() } else { title })
                        .children(moodle)
                        .when(a.optional && !e.status.is_closed(), |d| d.child(div().px(px(space::XS)).py(px(space::XXS)).rounded_full().bg(t.ink.opacity(0.08)).text_size(px(font::CAPTION2)).text_color(t.secondary).child(tr("optional")))),
                )
                .child(meta),
        )
        .child(due_label(lib, a, t))
        .children(trailing.map(|e| div().id(SharedString::from(format!("trail-{}", a.id))).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).flex().items_center().gap(px(space::S)).on_click(|_, _, cx| cx.stop_propagation()).child(e)))
        .when(tracks, |c| file_target(c, a, t))
        .context_menu(move |menu, window, cx| super::ai::deadline_submenu(status_menu(menu, &menu_id, window, cx), &menu_id, window, cx))
}

thread_local! {
    static DRAGGING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether something is being dragged in this frame, so drop targets build their highlight only then.
pub fn note_drag(on: bool) {
    DRAGGING.set(on);
}

/// Lets an assignment take files: from outside they are filed, from the file list they are linked where they are. Call it after the last child, the element must be relative.
pub fn file_target(element: Stateful<Div>, a: &Assignment, t: &Theme) -> Stateful<Div> {
    let (outside, inside) = (a.id.clone(), a.id.clone());
    let element = element
        .on_drop(move |p: &ExternalPaths, _, cx| {
            let paths = p.paths().to_vec();
            act(cx, |l| l.request_filing(paths, Some(outside.clone())));
        })
        .on_drop(move |f: &DraggedFile, _, cx| link_dropped(&f.0, &inside, cx));
    if !DRAGGING.get() {
        return element;
    }
    let group = SharedString::from(format!("drop-{}", a.id));
    let overlay = |label: String| {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right_0()
            .invisible()
            .hover(|s| s)
            .flex()
            .items_center()
            .justify_center()
            .px(px(space::S))
            .rounded(px(radius::CONTROL))
            .bg(t.accent)
            .text_color(t.on_accent)
            .text_size(px(font::CALLOUT))
            .font_weight(FontWeight::SEMIBOLD)
            .child(div().truncate().child(label))
    };
    element
        .group(group.clone())
        .child(overlay(trf("In %@ ablegen", &[&a.title])).group_drag_over::<ExternalPaths>(group.clone(), |s| s.visible()))
        .child(overlay(trf("Zu %@ zuordnen", &[&library::deadline_label(a)])).group_drag_over::<DraggedFile>(group, |s| s.visible()))
}

/// A file dragged from the file list onto a deadline: linked where it is, or filed when it lives outside the study folder.
pub fn link_dropped(path: &Path, id: &str, cx: &mut App) {
    let path = path.to_path_buf();
    act(cx, |l| if l.inside(&path) { l.link(std::slice::from_ref(&path), id) } else { l.request_filing(vec![path.clone()], Some(id.to_string())) });
}
