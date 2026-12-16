use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{Local, TimeZone};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::browser::DraggedFile;
use super::motion::{Soft, spinner};
use super::moodle_tasks;
use super::quick::Dismissed;
use super::state::{self, act};
use super::theme::{Theme, control, font, iconsize, moodle as metrics, radius, space, tint};
use super::widgets::*;
use crate::core::day;
use crate::core::shortcuts::ShortcutAction;
use crate::core::i18n::{tr, trf};
use crate::core::model::{Kind, Status};
use crate::core::moodle::account;
use crate::core::moodle::assign::{self, Comment, Draft, Misfit, Phase, Pick, Snapshot, Stage, SubFile, Task};
use crate::core::moodle::{Client, Error, Site};

const SUGGESTED: usize = 3;
const NAMED: usize = 5;
const DONE_PEEK: usize = 3;

/// A file of a submission dragged to another place in the list.
#[derive(Clone)]
struct DraggedPick {
    task: i64,
    index: usize,
    name: String,
}

impl Render for DraggedPick {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div().flex().items_center().gap(px(space::S)).px(px(space::S)).py(px(space::XS)).rounded(px(radius::INNER)).bg(t.material).text_color(t.primary).shadow_md().child(file_icon(Path::new(&self.name), iconsize::M)).child(self.name.clone())
    }
}

/// An upload running for one assignment.
struct Sending {
    task: i64,
    hand_in: bool,
    cancel: Arc<AtomicBool>,
    file: Arc<AtomicUsize>,
    sent: Arc<AtomicU64>,
    sizes: Vec<u64>,
    finishing: bool,
}

#[derive(Clone, PartialEq)]
enum Problem {
    Save(String),
    /// Stopped by the user; whether a draft already reached Moodle, and whether it was meant to be handed in.
    Cancelled { stored: bool, hand_in: bool },
    Other(String),
}

/// One row of the list, worked out from the last look.
#[derive(Clone)]
struct Item {
    id: i64,
    phase: Phase,
    late: bool,
    due: i64,
    group: Group,
    skipped: bool,
    own: bool,
    at: i64,
}

type Marks = HashMap<i64, (bool, Option<i64>)>;

/// What the list shows at one place: a group heading or an assignment with where it belongs.
#[derive(Clone)]
enum Entry {
    Header(Group, usize),
    Row(Item, String, Option<String>),
}

type Rows = (Arc<Snapshot>, (bool, i64, u64, usize, Option<(i64, Group)>), std::rc::Rc<Vec<Entry>>);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Group {
    Week,
    Later,
    NoDue,
    Done,
}

/// The assignments of the user's courses and handing them in: list on the left, the chosen one on the right.
pub struct SubmitView {
    focus: FocusHandle,
    selected: Option<i64>,
    detail: bool,
    done_open: bool,
    pinned: Option<(i64, Group)>,
    groups: HashMap<i64, Group>,
    statement_open: bool,
    editing: HashSet<i64>,
    text: Entity<TextareaState>,
    text_for: Option<i64>,
    text_open: HashSet<i64>,
    comment: Entity<TextareaState>,
    pending_text: Option<String>,
    pending_comment: Option<String>,
    rows_state: ListState,
    rows: Option<Rows>,
    comments_typed: HashMap<i64, String>,
    sending: Option<Sending>,
    busy: Option<(i64, &'static str)>,
    problem: Option<(i64, Problem)>,
    loaded: HashMap<String, PathBuf>,
    suggestions: Option<(i64, u64, Arc<Vec<PathBuf>>)>,
    question: Option<i64>,
    courses: Arc<HashMap<i64, String>>,
    wants_focus: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Dismissed> for SubmitView {}

thread_local! {
    static VIEW: std::cell::RefCell<Option<WeakEntity<SubmitView>>> = const { std::cell::RefCell::new(None) };
    static WANTED: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` on the assignments view, if it exists.
pub fn with_view(cx: &mut App, f: impl FnOnce(&mut SubmitView, &mut Window, &mut Context<SubmitView>) + 'static) {
    cx.defer(move |cx| {
        let Some(view) = VIEW.with(|v| v.borrow().as_ref().and_then(WeakEntity::upgrade)) else { return };
        let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
        let _ = window.update(cx, |_, window, cx| view.update(cx, |v, cx| f(v, window, cx)));
    });
}

/// Opens the Moodle page on one assignment, e.g. from "Abgeben" on a deadline.
pub fn show_task(task: i64, cx: &mut App) {
    WANTED.with(|w| w.set(Some(task)));
    super::moodle_page::open_part(super::moodle_page::Part::Tasks, cx);
    with_view(cx, |v, _, cx| v.take_wanted(cx));
}

fn shown(cx: &App) -> bool {
    super::moodle_page::part_is(super::moodle_page::Part::Tasks, cx)
}

/// A time from Moodle in local time; `None` for 0, which Moodle uses for no date.
pub fn ts(at: i64) -> Option<chrono::DateTime<Local>> {
    (at > 0).then(|| Local.timestamp_opt(at, 0).single()).flatten()
}

fn when(at: i64) -> String {
    ts(at).map(|t| day::due(t, Local::now())).unwrap_or_default()
}

fn size_label(bytes: u64) -> String {
    let b = bytes as f64;
    let label = match b {
        b if b < 1e3 => format!("{b} B"),
        b if b < 1e6 => format!("{:.0} KB", b / 1e3),
        b if b < 1e9 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.1} GB", b / 1e9),
    };
    if crate::core::i18n::lang() == crate::core::i18n::Lang::De { label.replace('.', ",") } else { label }
}

fn limits(task: &Task) -> Option<String> {
    let rules = task.files.as_ref().filter(|r| r.max_count > 0)?;
    let mut parts = vec![if rules.max_count == 1 { tr("Eine Datei") } else { trf("Bis zu %@ Dateien", &[&rules.max_count.to_string()]) }];
    if !rules.types.is_empty() && !rules.unknown_types {
        let mut names: Vec<String> = rules.types.iter().map(|t| t.trim_start_matches('.').to_uppercase()).collect();
        names.dedup();
        if names.len() > 4 {
            names.truncate(4);
            names.push("…".into());
        }
        parts.push(names.join(", "));
    }
    if rules.max_bytes > 0 {
        parts.push(trf("je %@", &[&size_label(rules.max_bytes)]));
    }
    Some(parts.join(" · "))
}

/// A file the submission view can show: on this computer or still in Moodle.
#[derive(Clone)]
enum Viewable {
    Local(PathBuf),
    Remote(SubFile),
}

impl From<&Pick> for Viewable {
    fn from(p: &Pick) -> Self {
        match p {
            Pick::Local(path) => Viewable::Local(path.clone()),
            Pick::Remote(f) => Viewable::Remote(f.clone()),
        }
    }
}

fn eye_button(key: (&'static str, usize), t: &Theme) -> Stateful<Div> {
    div()
        .id(ElementId::NamedInteger(SharedString::from(format!("{}-eye", key.0)), key.1 as u64))
        .flex_none()
        .size(px(control::S))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::INNER))
        .soft(t.ink.opacity(tint::HOVER), radius::INNER)
        .cursor_pointer()
        .key_nav()
        .tooltip(tip(keyed(&tr("Vorschau"), "space")))
        .child(icon("eye", iconsize::S, t.secondary))
}

/// Files linked to the Moodle deadline in the planner, as far as the task takes them; they fill an untouched draft.
fn linked_paths(snapshot: &Snapshot, id: i64, cx: &App) -> Vec<PathBuf> {
    let Some(rules) = snapshot.task(id).and_then(|t| t.files.as_ref()).filter(|r| r.max_count > 0) else { return Vec::new() };
    let lib = state::lib(cx).read(cx);
    let Some(deadline) = lib.deadline_for_task(id) else { return Vec::new() };
    let mut names = HashSet::new();
    lib.linked_paths(deadline)
        .into_iter()
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let size = std::fs::metadata(p).ok().filter(std::fs::Metadata::is_file).map(|m| m.len());
            size.is_some_and(|s| rules.max_bytes == 0 || s <= rules.max_bytes) && assign::type_allowed(rules, &name) && names.insert(assign::moodle_file_name(&name).to_lowercase())
        })
        .collect()
}

fn linked_picks(snapshot: &Snapshot, id: i64, cx: &App) -> Vec<Pick> {
    let max = snapshot.task(id).and_then(|t| t.files.as_ref()).map_or(0, |r| r.max_count as usize);
    let status = snapshot.status.get(&id);
    if status.is_none_or(assign::Status::holds_something) {
        return Vec::new();
    }
    moodle_tasks::read(cx, |t| assign::prefill(status, linked_paths(snapshot, id, cx), t.drafts.declined.get(&id), max))
}

fn remote_picks(status: Option<&assign::Status>) -> Vec<Pick> {
    status.map(|s| s.files.iter().cloned().map(Pick::Remote).collect()).unwrap_or_default()
}

fn status_of(phase: Phase) -> Status {
    match phase {
        Phase::Draft => Status::InProgress,
        Phase::Submitted => Status::Uploaded,
        Phase::Graded => Status::Done,
        Phase::Closed => Status::Skipped,
        _ => Status::Open,
    }
}

fn phase_word(phase: Phase, late: bool) -> Option<String> {
    match phase {
        _ if late => Some(tr("Noch möglich")),
        Phase::Draft => Some(tr("Entwurf")),
        Phase::Submitted => Some(tr("Abgegeben")),
        Phase::Graded => Some(tr("Bewertet")),
        Phase::Closed => Some(tr("Geschlossen")),
        Phase::NotYet => Some(tr("Noch nicht offen")),
        Phase::Offline => Some(tr("Ohne Abgabe")),
        Phase::Open => None,
    }
}

fn client() -> Result<Client, Error> {
    let account = account::load().ok_or(Error::KeyInvalid)?;
    let site = Site::parse(&account.site).map_err(|_| Error::Address)?;
    Ok(Client::new(site, account.token))
}

const STALE_AFTER: i64 = 14 * 86400;

fn items(snapshot: &Snapshot, now: i64, marks: &Marks, skipped_at: &HashMap<i64, i64>, pin: Option<(i64, Group)>) -> Vec<Item> {
    let week = now + 7 * 86400;
    let mut out: Vec<Item> = snapshot
        .tasks
        .iter()
        .map(|t| {
            let status = snapshot.status.get(&t.id);
            let phase = t.phase(status, now);
            let (skipped, own) = marks.get(&t.id).copied().unwrap_or_default();
            let late = t.late(status, now) && !skipped;
            let due = own.unwrap_or_else(|| t.due_for(status));
            let long_ago = due > 0 && due < now - STALE_AFTER;
            let finished = skipped || matches!(phase, Phase::Submitted | Phase::Graded | Phase::Closed) || (phase == Phase::Offline && due > 0 && due < now) || (late && long_ago);
            let group = if finished {
                Group::Done
            } else if late || (due > 0 && due <= week) {
                Group::Week
            } else if due == 0 {
                Group::NoDue
            } else {
                Group::Later
            };
            let handed = status.map(|s| s.modified.max(s.feedback.as_ref().map_or(0, |f| f.at))).filter(|at| *at > 0 && matches!(phase, Phase::Submitted | Phase::Graded));
            let at = if skipped { skipped_at.get(&t.id).copied().filter(|at| *at > 0) } else { handed }.unwrap_or(due);
            Item { id: t.id, phase, late, due, group, skipped, own: own.is_some(), at }
        })
        .collect();
    if let Some((id, group)) = pin
        && let Some(item) = out.iter_mut().find(|i| i.id == id && i.group == Group::Done && !i.skipped)
    {
        item.group = group;
    }
    out.sort_by(|a, b| {
        let key = |i: &Item| (i.group, if i.group == Group::Done { -i.at } else if i.due == 0 { i64::MAX } else { i.due });
        key(a).cmp(&key(b))
    });
    out
}

fn pin_after(before: &HashMap<i64, Group>, now: &[Item], selected: Option<i64>) -> Option<(i64, Group)> {
    let id = selected?;
    let item = now.iter().find(|i| i.id == id && i.group == Group::Done && !i.skipped)?;
    before.get(&id).copied().filter(|g| *g != Group::Done).map(|g| (item.id, g))
}

fn peek(all: Vec<Item>, open: bool) -> Vec<Item> {
    let mut done = 0;
    all.into_iter()
        .filter(|i| {
            if i.group != Group::Done || open {
                return true;
            }
            done += 1;
            done <= DONE_PEEK
        })
        .collect()
}

fn marks_of(cx: &App) -> (Marks, HashMap<i64, i64>) {
    state::read(cx, |l| (l.moodle_marks(), l.moodle_skipped_at()))
}

impl SubmitView {
    pub fn new(courses: Arc<HashMap<i64, String>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| TextareaState::new(window, cx).placeholder(tr("Text schreiben …")).auto_grow(5, 16));
        let comment = cx.new(|cx| TextareaState::new(window, cx).placeholder(tr("Kommentar schreiben …")).auto_grow(1, 6).submit_on_enter(true));
        let subs = vec![
            cx.subscribe(&text, |v: &mut Self, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    v.text_changed(cx);
                }
            }),
            cx.subscribe(&comment, |v: &mut Self, _, e: &InputEvent, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = e {
                    v.send_comment(cx);
                }
            }),
            cx.observe(&moodle_tasks::entity(cx), |v, _, cx| v.snapshot_changed(cx)),
        ];
        VIEW.with(|v| *v.borrow_mut() = Some(cx.weak_entity()));
        let mut view = Self {
            focus: cx.focus_handle(),
            selected: None,
            detail: false,
            done_open: false,
            pinned: None,
            groups: HashMap::new(),
            statement_open: false,
            editing: HashSet::new(),
            text,
            text_for: None,
            text_open: HashSet::new(),
            comment,
            pending_text: None,
            pending_comment: None,
            rows_state: ListState::new(0, ListAlignment::Top, px(400.)),
            rows: None,
            comments_typed: HashMap::new(),
            sending: None,
            busy: None,
            problem: None,
            loaded: HashMap::new(),
            suggestions: None,
            question: None,
            courses,
            wants_focus: true,
            _subs: subs,
        };
        view.take_wanted(cx);
        moodle_tasks::freshen(cx);
        view
    }

    pub fn set_courses(&mut self, courses: Arc<HashMap<i64, String>>, cx: &mut Context<Self>) {
        self.courses = courses;
        cx.notify();
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    fn take_wanted(&mut self, cx: &mut Context<Self>) {
        if let Some(task) = WANTED.with(std::cell::Cell::take) {
            self.select(Some(task), cx);
            self.detail = true;
            self.wants_focus = true;
        }
    }

    fn snapshot(&self, cx: &App) -> Arc<Snapshot> {
        moodle_tasks::read(cx, |t| t.snapshot.clone())
    }

    fn snapshot_changed(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.snapshot(cx);
        if self.selected.is_some_and(|id| snapshot.task(id).is_none()) {
            self.selected = None;
            self.detail = false;
        }
        if self.selected.is_none() {
            self.pinned = None;
        }
        let now = chrono::Utc::now().timestamp();
        let (marks, skipped_at) = marks_of(cx);
        let natural = items(&snapshot, now, &marks, &skipped_at, None);
        if let Some(pin) = pin_after(&self.groups, &natural, self.selected) {
            self.pinned = Some(pin);
        }
        self.groups = natural.iter().map(|i| (i.id, i.group)).collect();
        if self.selected.is_none() {
            self.selected = natural.first().filter(|i| i.group != Group::Done).map(|i| i.id);
        }
        self.load_text(cx);
        cx.notify();
    }

    fn draft(&self, id: i64, cx: &App) -> Option<Draft> {
        moodle_tasks::read(cx, |t| t.drafts.items.get(&id).filter(|d| d.touched).cloned())
    }

    /// What would be handed in: the user's own choice, else what Moodle has.
    fn picks(&self, id: i64, cx: &App) -> (Vec<Pick>, String) {
        match self.draft(id, cx) {
            Some(d) => (d.picks, d.text),
            None => {
                let snapshot = self.snapshot(cx);
                let status = snapshot.status.get(&id);
                let remote = remote_picks(status);
                let picks = if remote.is_empty() { linked_picks(&snapshot, id, cx) } else { remote };
                (picks, status.map(|s| s.text.clone()).unwrap_or_default())
            }
        }
    }

    fn preview(&mut self, id: i64, file: Viewable, cx: &mut Context<Self>) {
        match file {
            Viewable::Local(path) => super::preview::show(&path, cx),
            Viewable::Remote(f) => self.fetch_remote(id, f, true, cx),
        }
    }

    fn open_outside(&mut self, id: i64, file: Viewable, cx: &mut Context<Self>) {
        match file {
            Viewable::Local(path) => crate::core::library::open_path(&path),
            Viewable::Remote(f) => self.fetch_remote(id, f, false, cx),
        }
    }

    fn viewable(&self, row: Stateful<Div>, key: (&'static str, usize), file: Viewable, extra: Option<AnyElement>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = self.selected.unwrap_or_default();
        let (on_click, eye, menu_file) = (file.clone(), file.clone(), file);
        let me = cx.entity();
        row.soft(t.ink.opacity(tint::HOVER_ROW), 0.)
            .key_nav()
            .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                if e.is_keyboard() || e.click_count() == 2 {
                    v.preview(id, on_click.clone(), cx);
                }
            }))
            .child(eye_button(key, t).on_click(cx.listener(move |v, _, _, cx| {
                cx.stop_propagation();
                v.preview(id, eye.clone(), cx);
            })))
            .children(extra)
            .context_menu(move |menu: PopupMenu, _, _| {
                let (a, b, fa, fb) = (me.clone(), me.clone(), menu_file.clone(), menu_file.clone());
                menu.item(PopupMenuItem::new(tr("Vorschau")).icon(menu_icon("eye")).on_click(move |_, _, cx| a.update(cx, |v, cx| v.preview(id, fa.clone(), cx))))
                    .item(PopupMenuItem::new(tr("Mit Standard-App öffnen")).icon(menu_icon("external-link")).on_click(move |_, _, cx| b.update(cx, |v, cx| v.open_outside(id, fb.clone(), cx))))
            })
            .into_any_element()
    }

    fn changed(&self, id: i64, cx: &App) -> bool {
        let snapshot = self.snapshot(cx);
        let status = snapshot.status.get(&id);
        let (picks, text) = self.picks(id, cx);
        picks != remote_picks(status) || text.trim() != status.map(|s| s.text.trim().to_string()).unwrap_or_default()
    }

    fn select(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        if self.selected != id {
            if let Some(old) = self.selected {
                let typed = self.comment.read(cx).value().to_string();
                if typed.trim().is_empty() {
                    self.comments_typed.remove(&old);
                } else {
                    self.comments_typed.insert(old, typed);
                }
            }
            self.selected = id;
            if self.pinned.is_some_and(|(p, _)| Some(p) != id) {
                self.pinned = None;
            }
            self.statement_open = false;
            self.load_text(cx);
            self.pending_comment = Some(id.and_then(|i| self.comments_typed.remove(&i)).unwrap_or_default());
        }
        cx.notify();
    }

    fn load_text(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        if self.text_for == Some(id) || !moodle_tasks::drafts_ready(cx) {
            return;
        }
        self.text_for = Some(id);
        let (_, text) = self.picks(id, cx);
        self.pending_text = Some(text);
    }

    fn text_changed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.text_for else { return };
        let value = self.text.read(cx).value().to_string();
        let (picks, text) = self.picks(id, cx);
        if value == text {
            return;
        }
        self.keep(id, picks, value, cx);
    }

    fn keep(&mut self, id: i64, picks: Vec<Pick>, text: String, cx: &mut Context<Self>) {
        self.problem = None;
        let at = chrono::Utc::now().timestamp();
        moodle_tasks::keep_drafts(cx, |d| {
            d.items.insert(id, Draft { picks, text, touched: true, at });
        });
        cx.notify();
    }

    fn set_picks(&mut self, id: i64, f: impl FnOnce(&mut Vec<Pick>), cx: &mut Context<Self>) {
        let (mut picks, text) = self.picks(id, cx);
        f(&mut picks);
        self.editing.insert(id);
        self.keep(id, picks, text, cx);
    }

    fn add(&mut self, id: i64, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
        if paths.is_empty() || !self.takes_files(id, cx) {
            return;
        }
        self.set_picks(
            id,
            |picks| {
                for p in paths {
                    if !picks.iter().any(|q| matches!(q, Pick::Local(o) if *o == p)) {
                        picks.push(Pick::Local(p));
                    }
                }
            },
            cx,
        );
    }

    /// Opens the file chooser for the chosen assignment.
    pub fn choose(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.filter(|id| shown(cx) && self.can_edit(*id, cx) && self.takes_files(*id, cx)) else { return };
        let me = cx.weak_entity();
        super::platform::pick(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(tr("Wählen").into()) }, cx, move |paths, cx| {
            let _ = me.update(cx, |v, cx| v.add(id, paths, cx));
        });
    }

    fn takes_files(&self, id: i64, cx: &App) -> bool {
        self.snapshot(cx).task(id).is_some_and(|t| t.files.as_ref().is_some_and(|r| r.max_count > 0))
    }

    fn can_edit(&self, id: i64, cx: &App) -> bool {
        let snapshot = self.snapshot(cx);
        let Some(task) = snapshot.task(id) else { return false };
        let status = snapshot.status.get(&id);
        let now = chrono::Utc::now().timestamp();
        let phase = task.phase(status, now);
        let sending = self.sending.as_ref().is_some_and(|s| s.task == id);
        !sending && match phase {
            Phase::Open | Phase::Draft => true,
            Phase::Submitted | Phase::Graded => self.editing.contains(&id) && status.is_some_and(|s| s.can_edit),
            _ => false,
        }
    }

    fn remove_pick(&mut self, id: i64, index: usize, cx: &mut Context<Self>) {
        if let Some(Pick::Local(path)) = self.picks(id, cx).0.get(index).cloned()
            && linked_paths(&self.snapshot(cx), id, cx).contains(&path)
        {
            moodle_tasks::keep_drafts(cx, |d| {
                d.declined.entry(id).or_default().insert(path);
            });
        }
        self.set_picks(
            id,
            |picks| {
                if index < picks.len() {
                    picks.remove(index);
                }
            },
            cx,
        );
    }

    fn move_pick(&mut self, id: i64, from: usize, to: usize, cx: &mut Context<Self>) {
        self.set_picks(
            id,
            |picks| {
                if from < picks.len() && to < picks.len() && from != to {
                    let p = picks.remove(from);
                    picks.insert(to, p);
                }
            },
            cx,
        );
    }

    fn discard(&mut self, id: i64, cx: &mut Context<Self>) {
        moodle_tasks::keep_drafts(cx, |d| {
            d.items.remove(&id);
        });
        self.editing.remove(&id);
        self.problem = None;
        self.text_for = None;
        self.load_text(cx);
        cx.notify();
    }

    /// Asks before handing in the chosen assignment, naming it, its files and the due date.
    pub fn ask_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.filter(|_| shown(cx)) else { return };
        let snapshot = self.snapshot(cx);
        let Some(task) = snapshot.task(id).cloned() else { return };
        if !self.can_edit(id, cx) || moodle_tasks::read(cx, |t| t.problem.as_ref().is_some_and(|e| matches!(e, Error::Offline))) {
            return;
        }
        let (picks, text) = self.picks(id, cx);
        if !assign::check(&task, &picks, &text).is_empty() {
            return;
        }
        let status = snapshot.status.get(&id).cloned();
        let me = cx.weak_entity();
        let shown = (picks.clone(), text.clone());
        super::sheets::show_sheet(440., window, cx, move |_, _| Confirm { task, status, picks, text, accepted: false, then: Some(Box::new(move |accept, cx| {
            let _ = me.update(cx, |v, cx| v.send(id, true, accept, shown, cx));
        })) });
    }

    /// Saves the chosen files as a draft in Moodle without handing them in.
    pub fn save_draft(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.filter(|_| shown(cx)) else { return };
        let snapshot = self.snapshot(cx);
        let Some(task) = snapshot.task(id) else { return };
        let (picks, text) = self.picks(id, cx);
        if !task.drafts || !self.can_edit(id, cx) || !self.changed(id, cx) || !assign::check(task, &picks, &text).is_empty() {
            return;
        }
        self.send(id, false, false, (picks, text), cx);
    }

    fn send(&mut self, id: i64, hand_in: bool, accept: bool, (picks, text): (Vec<Pick>, String), cx: &mut Context<Self>) {
        let snapshot = self.snapshot(cx);
        let Some(task) = snapshot.task(id).cloned() else { return };
        if self.sending.is_some() {
            return;
        }
        if !assign::check(&task, &picks, &text).is_empty() {
            self.problem = Some((id, Problem::Other(tr("Die Auswahl hat sich geändert. Bitte noch einmal prüfen."))));
            cx.notify();
            return;
        }
        let status = snapshot.status.get(&id);
        let changed = picks != remote_picks(status) || text.trim() != status.map(|s| s.text.trim().to_string()).unwrap_or_default() || status.is_none_or(|s| s.stage == Stage::New);
        let sizes: Vec<u64> = picks.iter().map(Pick::size).collect();
        let (cancel, file, sent) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(0)));
        let (stop, at, bytes) = (cancel.clone(), file.clone(), sent.clone());
        self.sending = Some(Sending { task: id, hand_in, cancel, file, sent, sizes, finishing: false });
        self.problem = None;
        let user = snapshot.user;
        let stored = Arc::new(AtomicBool::new(false));
        let reached = stored.clone();
        let job = cx.background_spawn(async move {
            let client = client()?;
            let mut status = None;
            if changed {
                let progress = |i: usize, s: u64, _: u64| {
                    at.store(i, Ordering::Relaxed);
                    bytes.store(s, Ordering::Relaxed);
                };
                status = Some(client.save(&task, &picks, &text, &stop, &progress)?);
                reached.store(true, Ordering::Relaxed);
            }
            let saved = status.as_ref().is_some_and(|s| s.stage == Stage::Submitted);
            if hand_in && !saved {
                if stop.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                status = Some(client.submit(&task, accept, user)?);
            }
            let status = match status {
                Some(s) => s,
                None => client.status(task.id)?,
            };
            let comments = if task.comments && status.submission > 0 { client.comments(&task, status.submission, user).ok() } else { None };
            Ok::<_, Error>((status, comments))
        });
        let ticker = cx.spawn(async move |v, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                if v.update(cx, |v, cx| {
                    cx.notify();
                    v.sending.is_some()
                })
                .ok()
                    != Some(true)
                {
                    break;
                }
            }
        });
        cx.spawn(async move |v, cx| {
            let result = job.await;
            drop(ticker);
            let stored = stored.load(Ordering::Relaxed);
            let _ = v.update(cx, |v, cx| v.sent(id, hand_in, stored, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn sent(&mut self, id: i64, hand_in: bool, stored: bool, result: Result<(assign::Status, Option<Vec<Comment>>), Error>, cx: &mut Context<Self>) {
        let cancelled = self.sending.take().is_some_and(|s| s.cancel.load(Ordering::Relaxed));
        let name = self.snapshot(cx).task(id).map(|t| t.name.clone()).unwrap_or_default();
        match result {
            Ok((status, comments)) => {
                let mut snapshot = (*self.snapshot(cx)).clone();
                let waiting = status.waiting_for();
                let submitted = status.stage == Stage::Submitted;
                let handed_in = status.handed_in;
                snapshot.status.insert(id, status);
                if let Some(c) = comments {
                    snapshot.comments.insert(id, c);
                }
                moodle_tasks::put(snapshot, cx);
                moodle_tasks::keep_drafts(cx, |d| {
                    d.items.remove(&id);
                });
                self.editing.remove(&id);
                self.text_for = None;
                self.load_text(cx);
                let message = if hand_in && submitted {
                    trf("„%@“ ist abgegeben · von Moodle bestätigt", &[&name])
                } else if hand_in && handed_in && waiting > 0 {
                    trf("„%@“ ist abgegeben · Moodle wartet noch auf deine Gruppe", &[&name])
                } else {
                    trf("Entwurf von „%@“ liegt in Moodle", &[&name])
                };
                act(cx, |l| l.notify(message, "circle-check", None, None));
            }
            Err(_) if cancelled => self.problem = Some((id, Problem::Cancelled { stored, hand_in })),
            Err(Error::Cancelled) => self.problem = Some((id, Problem::Cancelled { stored, hand_in })),
            Err(e) => {
                if e.needs_login() {
                    moodle_tasks::check(false, cx);
                }
                self.problem = Some((id, if hand_in { Problem::Other(e.message()) } else { Problem::Save(e.message()) }));
            }
        }
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.sending {
            s.cancel.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    fn ask_remove(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.snapshot(cx);
        let Some(task) = snapshot.task(id).cloned() else { return };
        let submitted = snapshot.status.get(&id).is_some_and(|s| s.stage == Stage::Submitted);
        let me = cx.weak_entity();
        let (title, ok) = if submitted { (tr("Abgabe entfernen?"), tr("Abgabe entfernen")) } else { (tr("Entwurf entfernen?"), tr("Entwurf entfernen")) };
        super::sheets::ask(window, cx, title, tr("In Moodle wird alles gelöscht. Deine Dateien und dein Text bleiben hier als Entwurf."), ok, true, move |cx| {
            let task = task.clone();
            let _ = me.update(cx, |v, cx| v.remove(task, cx));
        });
    }

    fn remove(&mut self, task: Task, cx: &mut Context<Self>) {
        let id = task.id;
        let user = self.snapshot(cx).user;
        let (picks, text) = self.picks(id, cx);
        self.busy = Some((id, "remove"));
        let job = cx.background_spawn(async move { client().and_then(|c| c.remove(&task, user)) });
        cx.spawn(async move |v, cx| {
            let result = job.await;
            let _ = v.update(cx, |v, cx| {
                v.busy = None;
                match result {
                    Ok(status) => {
                        let mut snapshot = (*v.snapshot(cx)).clone();
                        snapshot.status.insert(id, status);
                        moodle_tasks::put(snapshot, cx);
                        moodle_tasks::keep_drafts(cx, |d| match assign::kept_after_removal(picks, text, chrono::Utc::now().timestamp()) {
                            Some(kept) => {
                                d.items.insert(id, kept);
                            }
                            None => {
                                d.items.remove(&id);
                            }
                        });
                        v.editing.remove(&id);
                        v.text_for = None;
                        v.load_text(cx);
                        act(cx, |l| l.notify(tr("In Moodle entfernt"), "trash-2", None, None));
                    }
                    Err(e) => v.problem = Some((id, Problem::Other(e.message()))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn send_comment(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let content = self.comment.read(cx).value().trim().to_string();
        if content.is_empty() || self.busy.is_some() {
            return;
        }
        let snapshot = self.snapshot(cx);
        let Some(task) = snapshot.task(id).cloned() else { return };
        let Some(submission) = snapshot.status.get(&id).map(|s| s.submission).filter(|s| *s > 0) else { return };
        let user = snapshot.user;
        self.busy = Some((id, "comment"));
        let job = cx.background_spawn(async move { client().and_then(|c| c.add_comment(&task, submission, user, &content)) });
        cx.spawn(async move |v, cx| {
            let result = job.await;
            let _ = v.update(cx, |v, cx| {
                v.busy = None;
                match result {
                    Ok(thread) => {
                        let mut snapshot = (*v.snapshot(cx)).clone();
                        snapshot.comments.insert(id, thread);
                        moodle_tasks::put(snapshot, cx);
                        v.comments_typed.remove(&id);
                        if v.selected == Some(id) {
                            v.pending_comment = Some(String::new());
                        }
                    }
                    Err(e) => v.problem = Some((id, Problem::Other(e.message()))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn feedback_folder(&self, task: &Task, cx: &App) -> Option<PathBuf> {
        let lib = state::lib(cx).read(cx);
        if let Some(a) = lib.deadline_for_task(task.id).and_then(|id| lib.assignment(id)) {
            return Some(a.folder.clone());
        }
        lib.inbox_folder()
    }

    fn load_feedback(&mut self, task: &Task, file: SubFile, cx: &mut Context<Self>) {
        let Some(folder) = self.feedback_folder(task, cx) else { return };
        let url = file.url.clone();
        self.busy = Some((task.id, "feedback"));
        let job = cx.background_spawn(async move {
            std::fs::create_dir_all(&folder).map_err(|e| Error::File(e.to_string()))?;
            client().and_then(|c| c.download_feedback(&file, &folder, &AtomicBool::new(false)))
        });
        let id = task.id;
        cx.spawn(async move |v, cx| {
            let result = job.await;
            let _ = v.update(cx, |v, cx| {
                v.busy = None;
                match result {
                    Ok(path) => {
                        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let place = path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        v.loaded.insert(url, path.clone());
                        act(cx, |l| l.notify(trf("„%@“ liegt in %@", &[&name, &place]), "file-text", Some(tr("Öffnen")), Some(Box::new(move |l| l.open_file(&path)))));
                        state::scan(cx);
                    }
                    Err(e) => v.problem = Some((id, Problem::Other(e.message()))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fetch_remote(&mut self, id: i64, file: SubFile, show: bool, cx: &mut Context<Self>) {
        let open = move |path: &Path, cx: &mut App| if show { super::preview::show(path, cx) } else { crate::core::library::open_path(path) };
        if let Some(path) = self.loaded.get(&file.url).filter(|p| p.exists()).cloned() {
            open(&path, cx);
            return;
        }
        let dir = std::env::temp_dir().join(format!("schrumbi-moodle-{}", uuid::Uuid::new_v4().simple()));
        let url = file.url.clone();
        let job = cx.background_spawn(async move {
            std::fs::create_dir_all(&dir).map_err(|e| Error::File(e.to_string()))?;
            client().and_then(|c| c.fetch_temp(&file, &dir, &AtomicBool::new(false)))
        });
        cx.spawn(async move |v, cx| {
            let result = job.await;
            let _ = v.update(cx, |v, cx| {
                match result {
                    Ok(path) => {
                        open(&path, cx);
                        v.loaded.insert(url, path);
                    }
                    Err(e) => v.problem = Some((id, Problem::Other(e.message()))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn take_grade(&mut self, task: &Task, grade: f64, cx: &mut Context<Self>) {
        let id = task.id;
        let name = task.name.clone();
        act(cx, |l| {
            let Some(module) = l.deadline_for_task(id).and_then(|a| l.assignment(a)).map(|a| a.module_id.clone()) else { return };
            let Some(mut config) = l.config.clone() else { return };
            let Some(m) = config.module_mut(&module) else { return };
            m.grade = Some(grade);
            l.apply_settings(trf("Note aus „%@“", &[&name]), config, None);
        });
        self.close_grade(id, cx);
    }

    fn close_grade(&mut self, id: i64, cx: &mut Context<Self>) {
        moodle_tasks::keep_drafts(cx, |d| {
            d.grades.insert(id);
        });
        cx.notify();
    }

    /// Moves to the next or previous assignment of the list.
    pub fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let snapshot = self.snapshot(cx);
        let now = chrono::Utc::now().timestamp();
        let (marks, skipped_at) = marks_of(cx);
        let shown: Vec<i64> = peek(items(&snapshot, now, &marks, &skipped_at, self.pinned), self.done_open).into_iter().map(|i| i.id).collect();
        if shown.is_empty() {
            return;
        }
        let at = self.selected.and_then(|id| shown.iter().position(|s| *s == id));
        let next = match at {
            Some(i) if down => (i + 1).min(shown.len() - 1),
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        self.select(Some(shown[next]), cx);
        if let Some(ix) = self.rows.as_ref().and_then(|(_, _, rows)| rows.iter().position(|e| matches!(e, Entry::Row(i, ..) if i.id == shown[next]))) {
            self.rows_state.scroll_to_reveal_item(ix);
        }
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let typing = super::sheets::typing(window);
        let key = e.keystroke.key.as_str();
        let m = &e.keystroke.modifiers;
        let command = m.platform || m.control;
        match key {
            "down" | "up" if !typing && !command && !m.alt && !m.shift => self.step(key == "down", cx),
            "enter" if !typing && !command && !m.shift => {
                self.detail = true;
                cx.notify();
            }
            "escape" if self.detail && !typing => {
                self.detail = false;
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn entries(&mut self, snapshot: &Arc<Snapshot>, now: i64, cx: &mut Context<Self>) -> std::rc::Rc<Vec<Entry>> {
        let key = (self.done_open, now / 3600, state::lib(cx).read(cx).revision, self.courses.len(), self.pinned);
        if let Some((s, k, rows)) = &self.rows
            && Arc::ptr_eq(s, snapshot)
            && *k == key
        {
            return rows.clone();
        }
        let lib = state::lib(cx).read(cx);
        let all = items(snapshot, now, &lib.moodle_marks(), &lib.moodle_skipped_at(), self.pinned);
        self.question = lib.course_question();
        let done = all.iter().filter(|i| i.group == Group::Done).count();
        let mut out = Vec::with_capacity(all.len() + 3);
        let mut last: Option<Group> = None;
        let mut peeked = 0;
        for item in all {
            if last != Some(item.group) {
                last = Some(item.group);
                out.push(Entry::Header(item.group, done));
            }
            if item.group == Group::Done && !self.done_open {
                peeked += 1;
                if peeked > DONE_PEEK {
                    break;
                }
            }
            let Some(task) = snapshot.task(item.id) else { continue };
            let module = lib.deadline_for_task(task.id).and_then(|id| lib.assignment(id)).and_then(|a| lib.module(a));
            let (place, color) = match module {
                Some(m) => (if m.name.trim().is_empty() { m.code.clone() } else { m.name.clone() }, Some(m.color.clone())),
                None => (self.courses.get(&task.course).cloned().unwrap_or_default(), None),
            };
            out.push(Entry::Row(item, place, color));
        }
        let rows = std::rc::Rc::new(out);
        let top = self.rows_state.logical_scroll_top();
        self.rows_state.reset(rows.len());
        if top.item_ix > 0 && top.item_ix < rows.len() {
            self.rows_state.scroll_to(top);
        }
        self.rows = Some((snapshot.clone(), key, rows.clone()));
        rows
    }

    fn list(&mut self, snapshot: &Arc<Snapshot>, now: i64, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.entries(snapshot, now, cx).is_empty() {
            let again = Button::new("abgaben-check").small().label(tr("Jetzt prüfen")).on_click(|_, _, cx| moodle_tasks::check(true, cx));
            return div().size_full().child(unavailable("circle-check", tr("Keine Abgaben"), tr("Aufgaben aus deinen Kursen erscheinen hier."), t).child(div().pt(px(space::S)).child(again))).into_any_element();
        }
        let rows = list(self.rows_state.clone(), cx.processor(|v, ix, _, cx| v.entry(ix, cx))).size_full();
        div().id("abgaben-list").size_full().flex().flex_col().children(self.question.map(|c| self.question_box(c, t, cx))).child(div().relative().flex_1().min_h_0().child(rows).vertical_scrollbar(&self.rows_state)).into_any_element()
    }

    fn course_name(&self, course: i64, cx: &App) -> String {
        let task = self.snapshot(cx).tasks.iter().find(|t| t.course == course).map(|t| t.id);
        let module = state::read(cx, |l| task.and_then(|t| l.deadline_for_task(t)).and_then(|id| l.assignment(id)).and_then(|a| l.module(a)).map(|m| m.name.clone()));
        module.filter(|n| !n.trim().is_empty()).or_else(|| self.courses.get(&course).cloned()).unwrap_or_default()
    }

    fn question_box(&self, course: i64, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        use crate::core::model::CoursePlan;
        let name = self.course_name(course, cx);
        let (hint, off) = (name.clone(), name.clone());
        div()
            .id("abgaben-question")
            .m(px(space::S))
            .p(px(space::M))
            .rounded(px(radius::CONTROL))
            .bg(t.ink.opacity(tint::QUIET_BOX))
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(space::S))
                    .child(div().flex_1().min_w_0().text_size(px(font::CALLOUT)).child(trf("In „%@“ oft nichts abzugeben?", &[&name])))
                    .child(Button::new("abgaben-question-close").ghost().xsmall().icon(menu_icon("x")).tooltip(tr("Nicht mehr fragen")).on_click(move |_, _, cx| act(cx, |l| l.dismiss_course_question(course)))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(space::S))
                    .child(Button::new("abgaben-question-hint").small().label(tr("Nur als Hinweis")).tooltip(tr("Fristen bleiben sichtbar, zählen aber nirgends")).on_click(move |_, _, cx| act(cx, |l| l.set_course_plan(course, &hint, Some(CoursePlan::Hint)))))
                    .child(Button::new("abgaben-question-off").small().label(tr("Nicht einplanen")).tooltip(tr("Fristen stehen nur hier unter Abgaben")).on_click(move |_, _, cx| act(cx, |l| l.set_course_plan(course, &off, Some(CoursePlan::Off))))),
            )
            .into_any_element()
    }

    fn entry(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some((_, _, rows)) = self.rows.clone() else { return div().into_any_element() };
        let Some(entry) = rows.get(ix) else { return div().into_any_element() };
        let t = Theme::get(cx);
        let last = ix + 1 == rows.len();
        let element = match entry {
            Entry::Header(group, done) => {
                let label = match group {
                    Group::Week => tr("Diese Woche"),
                    Group::Later => tr("Später"),
                    Group::NoDue => tr("Ohne Frist"),
                    Group::Done => trf("Vorbei (%@)", &[&done.to_string()]),
                };
                let header = div().px(px(space::L)).pt(px(space::L)).pb(px(space::XS)).text_size(px(font::CAPTION)).font_weight(FontWeight::SEMIBOLD).text_color(t.secondary).child(label);
                if *group == Group::Done {
                    div()
                        .id("abgaben-done")
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .cursor_pointer()
                        .key_nav()
                        .soft(t.ink.opacity(tint::QUIET_BOX), 0.)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.done_open = !v.done_open;
                            cx.notify();
                        }))
                        .child(header.flex_1())
                        .child(div().pr(px(space::L)).pt(px(space::L)).child(super::motion::chevron("abgaben-done-chevron", self.done_open, t.secondary)))
                        .into_any_element()
                } else {
                    header.into_any_element()
                }
            }
            Entry::Row(item, place, color) => {
                let snapshot = self.snapshot(cx);
                let Some(task) = snapshot.task(item.id) else { return div().into_any_element() };
                self.row(task, item, place.clone(), color.as_ref().map(|c| t.palette(c)), &snapshot, &t, cx)
            }
        };
        div().w_full().flex().flex_col().when(last, |d| d.pb(px(space::XL))).child(element).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn row(&self, task: &Task, item: &Item, place: String, color: Option<Hsla>, snapshot: &Snapshot, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = task.id;
        let selected = self.selected == Some(id);
        let status = snapshot.status.get(&id);
        let tint_color = color.unwrap_or(t.secondary);
        let glyph = status_glyph(if item.skipped { Status::Skipped } else { status_of(item.phase) }, Kind::Submission, false, tint_color, iconsize::M, t);
        let due = ts(item.due).map_or_else(|| tr("Ohne Frist"), |d| day::due(d, Local::now()));
        let word = if item.skipped { Some(tr("Entfällt")) } else if item.own { Some(tr("eigene Frist")) } else { phase_word(item.phase, item.late) };
        let sending = self.sending.as_ref().is_some_and(|s| s.task == id);
        let unread = snapshot.news.iter().any(|n| !n.read && n.task == id);
        let meta = div()
            .flex()
            .items_center()
            .gap(px(space::XS))
            .min_w_0()
            .text_size(px(font::CAPTION))
            .text_color(t.secondary)
            .when_some(color, |d, c| d.child(div().flex_none().size(px(space::S)).rounded_full().bg(c)))
            .child(div().min_w_0().truncate().child(place))
            .when(status.is_some_and(|s| s.extension > 0), |d| d.child("·").child(div().flex_none().child(tr("Verlängert"))))
            .when(task.team, |d| d.child("·").child(div().flex_none().child(tr("Gruppe"))));
        let right = div()
            .flex_none()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(space::XXS))
            .text_size(px(font::CAPTION))
            .child(div().text_color(if item.late { t.orange_text } else { t.secondary }).font_features(tabular()).child(due))
            .children(word.map(|w| div().text_color(if item.late { t.orange_text } else { t.tertiary }).child(w)));
        let skip_id = (item.group != Group::Done && !item.skipped && !matches!(item.phase, Phase::Submitted | Phase::Graded)).then(|| state::read(cx, |l| l.moodle_deadline_id(id))).flatten();
        let skip = skip_id.map(|pid| {
            div()
                .id(("abgabe-skip", id as u64))
                .size(px(control::S))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::INNER))
                .when(!selected, |d| d.opacity(0.).group_hover("abgabe-row", |s| s.opacity(1.)))
                .soft(t.ink.opacity(tint::HOVER), radius::INNER)
                .cursor_pointer()
                .key_nav()
                .tooltip(tip(tr("Entfällt · nichts abzugeben")))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    act(cx, |l| l.set_status(Some(Status::Skipped), &pid, true));
                })
                .child(icon("circle-minus", iconsize::S, t.secondary))
        });
        div()
            .id(("abgabe", id as u64))
            .group("abgabe-row")
            .mx(px(space::S))
            .px(px(space::S))
            .py(px(space::S))
            .rounded(px(radius::CONTROL))
            .when(selected, |d| d.bg(t.accent.opacity(tint::SELECTED)))
            .soft(t.ink.opacity(tint::HOVER_ROW), radius::CONTROL)
            .cursor_pointer()
            .key_nav()
            .on_click(cx.listener(move |v, _, window, cx| {
                v.select(Some(id), cx);
                v.detail = true;
                window.focus(&v.focus, cx);
            }))
            .flex()
            .items_center()
            .gap(px(space::S))
            .child(div().flex_none().w(px(iconsize::M)).child(if sending { spinner(iconsize::S, t.accent).into_any_element() } else { glyph }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .child(div().flex().items_center().gap(px(space::XS)).min_w_0().child(div().min_w_0().truncate().font_weight(if unread { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).child(task.name.clone())).when(unread, |d| d.child(div().flex_none().size(px(metrics::UNREAD)).rounded_full().bg(t.accent))))
                    .child(meta),
            )
            .child(right)
            .child(div().flex_none().size(px(control::S)).children(skip))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn detail(&mut self, snapshot: &Snapshot, id: i64, now: i64, narrow: bool, window: &mut Window, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(task) = snapshot.task(id).cloned() else { return div().into_any_element() };
        let status = snapshot.status.get(&id).cloned();
        let phase = task.phase(status.as_ref(), now);
        let late = task.late(status.as_ref(), now);
        let lib = state::lib(cx).read(cx);
        let deadline = lib.deadline_for_task(id).and_then(|a| lib.assignment(a)).cloned();
        let module = deadline.as_ref().and_then(|a| lib.module(a)).cloned();
        let due = task.due_for(status.as_ref());
        let planner_id = lib.moodle_deadline_id(id);
        let (skipped, own) = lib.moodle_marks().get(&id).copied().unwrap_or_default();
        let changed = planner_id.as_deref().and_then(|p| lib.moodle_due_changed(p));
        let course_name = module.as_ref().map(|m| m.name.clone()).filter(|n| !n.trim().is_empty()).or_else(|| self.courses.get(&task.course).cloned()).unwrap_or_default();
        let offline = moodle_tasks::read(cx, |t| t.problem.as_ref().is_some_and(|e| matches!(e, Error::Offline | Error::Access(_))));
        let me = cx.entity();
        let site = Site::parse(&snapshot.site).ok();
        let browser = site.as_ref().map(|s| s.url(&format!("/mod/assign/view.php?id={}", task.cmid)));

        let mut head = div().flex().flex_col().gap(px(space::XS));
        let back = narrow.then(|| link_button("abgabe-back", format!("‹ {}", tr("Abgaben")), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|v, _, _, cx| {
            v.detail = false;
            cx.notify();
        })));
        let browser_for_menu = browser.clone();
        let can_remove = status.as_ref().is_some_and(|s| s.can_edit && (s.stage == Stage::Submitted || !s.files.is_empty() || !s.text.trim().is_empty())) && !snapshot.lacks("mod_assign_remove_submission");
        let submitted = status.as_ref().is_some_and(|s| s.stage == Stage::Submitted);
        let menu_id = planner_id.clone();
        let more = Button::new("abgabe-more").ghost().small().icon(menu_icon("ellipsis")).tooltip(tr("Mehr")).dropdown_menu(move |menu: PopupMenu, window, cx| {
            let url = browser_for_menu.clone();
            let mut menu = menu;
            if let Some(pid) = menu_id.clone() {
                let (skip, date) = (pid.clone(), pid);
                menu = menu
                    .item(PopupMenuItem::new(if skipped { tr("Wieder offen") } else { tr("Entfällt") }).icon(menu_icon(if skipped { "undo-2" } else { "circle-minus" })).on_click(move |_, _, cx| act(cx, |l| l.set_status((!skipped).then_some(Status::Skipped), &skip, true))))
                    .item(PopupMenuItem::new(tr("Eigene Frist…")).icon(menu_icon("calendar-clock")).on_click(move |_, _, cx| act(cx, |l| l.reschedule_id = Some(date.clone()))));
                let name = course_name.clone();
                menu = menu.submenu_with_icon(Some(menu_icon("calendar-check")), tr("Fristen dieses Kurses"), window, cx, move |m, _, cx| super::widgets::course_plan_items(m, task.course, name.clone(), cx)).separator();
            }
            let mut menu = menu.item(PopupMenuItem::new(tr("In Moodle öffnen")).icon(menu_icon("globe")).on_click(move |_, _, _| {
                if let Some(u) = &url {
                    crate::core::library::open_path(u);
                }
            }));
            if can_remove {
                let me = me.clone();
                menu = menu.separator().item(PopupMenuItem::new(if submitted { tr("Abgabe entfernen") } else { tr("Entwurf entfernen") }).icon(menu_icon("trash-2")).on_click(move |_, window, cx| me.update(cx, |v, cx| v.ask_remove(id, window, cx))));
            }
            menu
        });
        let title = div().flex().items_start().gap(px(space::S)).child(div().flex_1().min_w_0().text_size(px(font::TITLE2)).font_weight(FontWeight::BOLD).child(task.name.clone())).child(more);
        let mut line = div().flex().flex_wrap().items_center().gap_x(px(space::XS)).text_size(px(font::CALLOUT)).text_color(t.secondary);
        if let Some(m) = &module {
            line = line.child(module_tag(if m.name.trim().is_empty() { &m.code } else { &m.name }, t.palette(&m.color))).child("·");
        } else if let Some(c) = self.courses.get(&task.course) {
            line = line.child(div().child(c.clone())).child("·");
        }
        match own {
            Some(mine) => {
                let moodle = if due > 0 { trf("Moodle: %@", &[&when(due)]) } else { tr("Moodle: ohne Frist") };
                line = line.child(div().child(trf("bis %@", &[&when(mine)]))).child("·").child(div().child(tr("eigene Frist"))).child("·").child(div().text_color(t.tertiary).child(moodle));
            }
            None => line = line.child(div().text_color(if late && !skipped { t.orange_text } else { t.secondary }).child(if due > 0 { trf("bis %@", &[&when(due)]) } else { tr("Ohne Frist") })),
        }
        if let Some(word) = phase_word(phase, late).filter(|_| !skipped) {
            line = line.child("·").child(div().child(word));
        }
        if let Some(s) = status.as_ref().filter(|s| s.extension > 0) {
            line = line.child("·").child(div().child(trf("Verlängert bis %@", &[&when(s.extension)])));
        }
        head = head.children(back).child(title).child(line);
        if !task.intro.trim().is_empty() || !task.attachments.is_empty() {
            let open = self.statement_open;
            head = head.child(
                div()
                    .id("abgabe-intro")
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .text_size(px(font::CALLOUT))
                    .text_color(t.secondary)
                    .rounded(px(radius::INNER))
                    .soft(t.ink.opacity(tint::HOVER_ROW), radius::INNER)
                    .cursor_pointer()
                    .key_nav()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.statement_open = !v.statement_open;
                        cx.notify();
                    }))
                    .child(super::motion::chevron("abgabe-intro-chevron", open, t.secondary))
                    .child(tr("Aufgabenstellung")),
            );
            if open {
                let mut intro = div().pl(px(space::L)).flex().flex_col().gap(px(space::S)).text_size(px(font::CALLOUT)).child(div().child(task.intro.clone()));
                for (i, f) in task.attachments.iter().enumerate() {
                    intro = intro.child(self.viewable(file_line(("abgabe-att", i), &f.name, f.size, t).rounded(px(radius::INNER)), ("abgabe-att", i), Viewable::Remote(f.clone()), None, t, cx));
                }
                head = head.child(intro);
            }
        }

        let mut body = div().flex().flex_col().gap(px(space::L));
        if let (true, Some(pid)) = (skipped && matches!(phase, Phase::NotYet | Phase::Open | Phase::Draft | Phase::Offline), planner_id.clone()) {
            let again = link_button("abgabe-reopen", tr("Wieder offen"), t).on_click(move |_, _, cx| act(cx, |l| l.set_status(None, &pid, true))).into_any_element();
            body = body.child(quiet(t, "circle-minus", tr("Entfällt · nichts abzugeben"), Some(again)));
        }
        if let (Some(at), Some(pid)) = (changed, planner_id) {
            let (take, keep) = (pid.clone(), pid);
            let words = if at > 0 { trf("Moodle hat die Frist geändert: %@", &[&when(at)]) } else { tr("Moodle nennt keine Frist mehr.") };
            let actions = div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .child(link_button("abgabe-due-take", tr("Übernehmen"), t).on_click(move |_, _, cx| act(cx, |l| l.move_occurrence(&take, None))))
                .child(Button::new("abgabe-due-keep").ghost().xsmall().icon(menu_icon("x")).tooltip(tr("Eigene Frist behalten")).on_click(move |_, _, cx| act(cx, |l| l.keep_own_due(&keep))))
                .into_any_element();
            body = body.child(quiet(t, "calendar-clock", words, Some(actions)));
        }
        if offline {
            body = body.child(quiet(t, "cloud-off", tr("Moodle ist gerade nicht erreichbar. Du siehst den Stand vom letzten Mal."), None));
        }
        if let Some((pid, problem)) = self.problem.clone().filter(|(p, _)| *p == id) {
            let (text, retry) = match problem {
                Problem::Cancelled { stored: false, hand_in } => (tr("Das Hochladen ist abgebrochen. In Moodle hat sich nichts geändert."), Some(hand_in)),
                Problem::Cancelled { stored: true, hand_in } => (tr("Abgebrochen. Der Entwurf liegt in Moodle, abgegeben ist noch nichts."), Some(hand_in)),
                Problem::Save(e) | Problem::Other(e) => (e, None),
            };
            let action = retry.map(|hand_in| link_button("abgabe-retry", tr("Erneut versuchen"), t).on_click(cx.listener(move |v, _, window, cx| {
                v.problem = None;
                v.selected = Some(pid);
                if hand_in {
                    v.ask_submit(window, cx);
                } else {
                    v.save_draft(cx);
                }
            })).into_any_element());
            body = body.child(quiet(t, "info", text, action));
        }
        if snapshot.lacks("mod_assign_save_submission") && matches!(phase, Phase::Open | Phase::Draft) {
            body = body.child(quiet(
                t,
                "globe",
                tr("Dein Moodle erlaubt das Abgeben nur im Browser."),
                browser.clone().map(|u| link_button("abgabe-browser", tr("In Moodle öffnen"), t).on_click(move |_, _, _| crate::core::library::open_path(&u)).into_any_element()),
            ));
        }
        let editable = self.can_edit(id, cx) && !snapshot.lacks("mod_assign_save_submission");
        match phase {
            Phase::Graded => {
                body = body.child(self.feedback(&task, status.as_ref(), module.as_ref(), t, cx));
                body = body.child(self.files_done(status.as_ref(), t, cx));
            }
            Phase::Submitted if !editable => {
                let at = status.as_ref().map_or(0, |s| s.modified);
                let waiting = status.as_ref().map_or(0, assign::Status::waiting_for);
                let mut block = div().flex().flex_col().gap(px(space::XS)).child(section_title(tr("Abgegeben"))).child(caption(trf("%@ · von Moodle bestätigt", &[&when(at)]), t));
                if waiting > 0 {
                    block = block.child(caption(trf("Moodle wartet noch auf %@ aus deiner Gruppe.", &[&waiting.to_string()]), t));
                }
                body = body.child(block).child(self.files_done(status.as_ref(), t, cx));
                if status.as_ref().is_some_and(|s| s.can_edit) && !snapshot.lacks("mod_assign_save_submission") {
                    body = body.child(div().child(Button::new("abgabe-change").small().label(tr("Abgabe ändern")).on_click(cx.listener(move |v, _, _, cx| {
                        v.editing.insert(id);
                        cx.notify();
                    }))));
                }
                if status.as_ref().and_then(|s| s.feedback.as_ref()).is_some_and(|f| !f.text.is_empty() || !f.files.is_empty()) {
                    body = body.child(self.feedback(&task, status.as_ref(), module.as_ref(), t, cx));
                }
            }
            Phase::Closed => {
                let cutoff = task.cutoff.max(status.as_ref().map_or(0, |s| s.extension));
                let text = if cutoff > 0 { trf("Die Abgabe ist seit %@ geschlossen.", &[&when(cutoff)]) } else { tr("Die Abgabe ist geschlossen.") };
                body = body.child(div().flex().flex_col().gap(px(space::S)).child(section_title(tr("Geschlossen"))).child(caption(text, t)).children(browser.map(|u| div().child(Button::new("abgabe-closed-browser").small().label(tr("In Moodle öffnen")).on_click(move |_, _, _| crate::core::library::open_path(&u))))));
                if status.as_ref().is_some_and(|s| !s.files.is_empty()) {
                    body = body.child(self.files_done(status.as_ref(), t, cx));
                }
            }
            Phase::NotYet => {
                body = body.child(div().flex().flex_col().gap(px(space::S)).child(section_title(tr("Noch nicht offen"))).child(caption(trf("Abgeben geht ab %@.", &[&when(task.opens)]), t)));
            }
            Phase::Offline => {
                body = body.child(div().flex().flex_col().gap(px(space::S)).child(section_title(tr("Ohne Abgabe in Moodle"))).child(caption(tr("Diese Aufgabe gibst du nicht über Moodle ab."), t)));
            }
            _ => {
                if phase == Phase::Draft && !self.editing.contains(&id) && self.draft(id, cx).is_none() {
                    body = body.child(div().flex().flex_col().gap(px(space::XXS)).child(section_title(tr("Entwurf in Moodle"))).child(caption(tr("Noch nicht abgegeben."), t)));
                }
                if status.as_ref().is_some_and(|s| s.waiting_for() > 0) {
                    body = body.child(caption(trf("Moodle wartet noch auf %@ aus deiner Gruppe.", &[&status.as_ref().map_or(0, assign::Status::waiting_for).to_string()]), t));
                }
                body = body.child(self.editor(&task, status.as_ref(), deadline.as_ref().map(|a| a.id.clone()), editable, window, t, cx));
            }
        }
        if task.comments && status.as_ref().is_some_and(|s| s.submission > 0) && !snapshot.lacks("core_comment_get_comments") {
            body = body.child(self.comments(snapshot.comments.get(&id).map(Vec::as_slice).unwrap_or_default(), t, cx));
        }

        let footer = (matches!(phase, Phase::Open | Phase::Draft) || (phase == Phase::Submitted && editable)).then(|| self.footer(&task, status.as_ref(), editable, offline, t, cx));
        let accent = t.accent;
        let content = div()
            .id("abgabe-detail")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(div().px(px(space::XL)).py(px(space::L)).flex().flex_col().gap(px(space::L)).child(head).child(body));
        let drop = div()
            .id("abgabe-drop")
            .size_full()
            .flex()
            .flex_col()
            .when(editable, |d| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(accent.opacity(tint::DROP_ZONE)))
                    .drag_over::<DraggedFile>(move |s, _, _, _| s.bg(accent.opacity(tint::DROP_ZONE)))
                    .on_drop(cx.listener(move |v, paths: &ExternalPaths, _, cx| v.add(id, paths.paths().to_vec(), cx)))
                    .on_drop(cx.listener(move |v, file: &DraggedFile, _, cx| v.add(id, vec![file.0.clone()], cx)))
            })
            .child(content)
            .children(footer);
        drop.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn editor(&mut self, task: &Task, status: Option<&assign::Status>, deadline: Option<String>, editable: bool, _window: &mut Window, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = task.id;
        let (picks, text) = self.picks(id, cx);
        let misfits = assign::check(task, &picks, &text);
        let sending = self.sending.as_ref().filter(|s| s.task == id);
        let mut col = div().flex().flex_col().gap(px(space::M));
        if task.takes_files() {
            if picks.is_empty() {
                let zone = div()
                    .id("abgabe-zone")
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(space::S))
                    .py(px(space::XL))
                    .rounded(px(radius::CARD))
                    .border_1()
                    .border_dashed()
                    .border_color(t.separator)
                    .when(editable, |d| d.soft(t.ink.opacity(tint::HOVER_ROW), radius::CARD).cursor_pointer().on_click(cx.listener(|v, _, _, cx| v.choose(cx))))
                    .child(icon("file-up", iconsize::L, t.secondary))
                    .child(div().text_color(t.secondary).child(tr("Dateien hierher ziehen")))
                    .child(Button::new("abgabe-choose").small().label(tr("Dateien wählen …")).tooltip(keyed(&tr("Dateien hinzufügen"), &key_of(ShortcutAction::AddSubmissionFiles))).disabled(!editable).on_click(cx.listener(|v, _, _, cx| {
                        cx.stop_propagation();
                        v.choose(cx);
                    })));
                col = col.child(zone);
            } else {
                let mut list = div().flex().flex_col().rounded(px(radius::CARD)).border_1().border_color(t.separator);
                let total = picks.len();
                for (i, pick) in picks.iter().enumerate() {
                    let misfit = misfits.iter().find(|m| match m {
                        Misfit::TooBig(n) | Misfit::WrongType(n) | Misfit::Missing(n) | Misfit::Same(n) | Misfit::Folder(n) => *n == pick.name(),
                        _ => false,
                    });
                    let progress = sending.map(|s| {
                        let at = s.file.load(Ordering::Relaxed);
                        let size = s.sizes.get(i).copied().unwrap_or(0).max(1);
                        if i < at { 1. } else if i == at { s.sent.load(Ordering::Relaxed) as f32 / size as f32 } else { 0. }
                    });
                    list = list.child(self.pick_row(id, i, total, pick, misfit, progress, editable, t, cx));
                }
                col = col.child(list);
                if editable && task.files.as_ref().is_none_or(|r| r.max_count == 0 || picks.len() < r.max_count as usize) {
                    col = col.child(div().child(link_button("abgabe-add", format!("+ {}", tr("Dateien hinzufügen")), t).text_size(px(font::CALLOUT)).tooltip(tip(keyed(&tr("Dateien hinzufügen"), &key_of(ShortcutAction::AddSubmissionFiles)))).on_click(cx.listener(|v, _, _, cx| v.choose(cx)))));
                }
            }
            if editable {
                let suggestions = self.suggested(task, deadline.as_deref(), &picks, cx);
                if !suggestions.is_empty() {
                    let mut box_ = div().flex().flex_col().gap(px(space::XXS)).child(caption(tr("Passt vielleicht"), t));
                    for (i, path) in suggestions.iter().enumerate() {
                        let p = path.clone();
                        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        box_ = box_.child(
                            div()
                                .id(("abgabe-suggest", i))
                                .flex()
                                .items_center()
                                .gap(px(space::S))
                                .px(px(space::S))
                                .py(px(space::XS))
                                .rounded(px(radius::INNER))
                                .soft(t.ink.opacity(tint::HOVER_ROW), radius::INNER)
                                .cursor_pointer()
                                .key_nav()
                                .tooltip(tip(tr("Hinzufügen")))
                                .on_click(cx.listener(move |v, _, _, cx| v.add(id, vec![p.clone()], cx)))
                                .child(file_icon(path, iconsize::M))
                                .child(div().flex_1().min_w_0().truncate().text_size(px(font::CALLOUT)).child(name))
                                .child(icon("plus", iconsize::S, t.secondary)),
                        );
                    }
                    col = col.child(box_);
                }
            }
            if let Some(l) = limits(task) {
                col = col.child(caption(l, t).text_color(t.tertiary));
            }
        }
        if task.online_text {
            let open = !task.takes_files() || !text.trim().is_empty() || self.text_open.contains(&id);
            if open {
                let words = text.split_whitespace().count();
                let mut field = div().flex().flex_col().gap(px(space::XS)).child(Textarea::new(&self.text).disabled(!editable));
                if task.word_limit > 0 {
                    let over = words > task.word_limit as usize;
                    field = field.child(caption(trf("%@ von %@ Wörtern", &[&words.to_string(), &task.word_limit.to_string()]), t).when(over, |d| d.text_color(t.orange_text)));
                }
                col = col.child(field);
            } else if editable {
                col = col.child(div().child(link_button("abgabe-text", tr("Text schreiben"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(move |v, _, window, cx| {
                    v.text_open.insert(id);
                    v.text.update(cx, |s, cx| s.focus(window, cx));
                    cx.notify();
                }))));
            }
        }
        let _ = status;
        col.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn pick_row(&self, id: i64, i: usize, total: usize, pick: &Pick, misfit: Option<&Misfit>, progress: Option<f32>, editable: bool, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = pick.name();
        let path: PathBuf = match pick {
            Pick::Local(p) => p.clone(),
            Pick::Remote(f) => PathBuf::from(&f.name),
        };
        let size = size_label(pick.size());
        let remote = matches!(pick, Pick::Remote(_));
        let accent = t.accent;
        let me = cx.entity();
        let open_pick = pick.clone();
        let (menu_pick, eye_pick) = (pick.clone(), pick.clone());
        let row = div()
            .id(("abgabe-pick", i))
            .group("pick")
            .flex()
            .items_center()
            .gap(px(space::S))
            .px(px(space::M))
            .py(px(space::S))
            .when(i > 0, |d| d.border_t_1().border_color(t.separator))
            .soft(t.ink.opacity(tint::HOVER_ROW), 0.)
            .when(editable && total > 1, |d| {
                d.on_drag(DraggedPick { task: id, index: i, name: name.clone() }, |d, _, _, cx| cx.new(|_| d.clone()))
                    .drag_over::<DraggedPick>(move |s, _, _, _| s.border_t_2().border_color(accent))
                    .on_drop(cx.listener(move |v, d: &DraggedPick, _, cx| {
                        if d.task == id {
                            v.move_pick(id, d.index, i, cx);
                        }
                    }))
            })
            .key_nav()
            .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                if e.is_keyboard() || e.click_count() == 2 {
                    v.preview(id, Viewable::from(&open_pick), cx);
                }
            }))
            .context_menu(move |menu: PopupMenu, _, _| {
                let (a, b, c, d, e) = (me.clone(), me.clone(), me.clone(), me.clone(), me.clone());
                let (shown, outside) = (Viewable::from(&menu_pick), Viewable::from(&menu_pick));
                let mut menu = menu
                    .item(PopupMenuItem::new(tr("Vorschau")).icon(menu_icon("eye")).on_click(move |_, _, cx| d.update(cx, |v, cx| v.preview(id, shown.clone(), cx))))
                    .item(PopupMenuItem::new(tr("Mit Standard-App öffnen")).icon(menu_icon("external-link")).on_click(move |_, _, cx| e.update(cx, |v, cx| v.open_outside(id, outside.clone(), cx))));
                if editable && total > 1 {
                    menu = menu.separator();
                }
                if editable && i > 0 {
                    menu = menu.item(PopupMenuItem::new(tr("Nach oben")).icon(menu_icon("arrow-up")).on_click(move |_, _, cx| a.update(cx, |v, cx| v.move_pick(id, i, i - 1, cx))));
                }
                if editable && i + 1 < total {
                    menu = menu.item(PopupMenuItem::new(tr("Nach unten")).icon(menu_icon("arrow-down")).on_click(move |_, _, cx| b.update(cx, |v, cx| v.move_pick(id, i, i + 1, cx))));
                }
                if editable {
                    menu = menu.separator().item(PopupMenuItem::new(tr("Entfernen")).icon(menu_icon("x")).on_click(move |_, _, cx| c.update(cx, |v, cx| v.remove_pick(id, i, cx))));
                }
                menu
            })
            .when(editable && total > 1, |d| d.child(div().flex_none().cursor_grab().child(icon("grip-vertical", iconsize::S, t.tertiary))))
            .child(file_icon(&path, iconsize::M))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .child(div().truncate().child(name))
                    .child(match (misfit, progress) {
                        (Some(m), _) => div().text_size(px(font::CAPTION)).text_color(t.orange_text).child(m.message()),
                        (None, Some(p)) => div().pt(px(space::XXS)).child(progress_bar(p, t.accent, t)),
                        (None, None) => div().text_size(px(font::CAPTION)).text_color(t.secondary).child(if remote { format!("{size} · {}", tr("in Moodle")) } else { size }),
                    }),
            )
            .child(eye_button(("abgabe-pick", i), t).on_click(cx.listener(move |v, _, _, cx| {
                cx.stop_propagation();
                v.preview(id, Viewable::from(&eye_pick), cx);
            })))
            .when(editable, |d| {
                d.child(
                    div()
                        .id(("abgabe-pick-x", i))
                        .flex_none()
                        .size(px(control::S))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(radius::INNER))
                        .soft(t.ink.opacity(tint::HOVER), radius::INNER)
                        .cursor_pointer()
                        .key_nav()
                        .tooltip(tip(tr("Entfernen")))
                        .on_click(cx.listener(move |v, _, _, cx| v.remove_pick(id, i, cx)))
                        .child(icon("x", iconsize::S, t.secondary)),
                )
            });
        row.into_any_element()
    }

    fn suggested(&mut self, task: &Task, deadline: Option<&str>, picks: &[Pick], cx: &mut Context<Self>) -> Arc<Vec<PathBuf>> {
        let lib = state::lib(cx).read(cx);
        let version = lib.index_version ^ (picks.len() as u64) << 48;
        if let Some((tid, v, s)) = &self.suggestions
            && *tid == task.id
            && *v == version
        {
            return s.clone();
        }
        let picked: HashSet<&Path> = picks.iter().filter_map(|p| if let Pick::Local(p) = p { Some(p.as_path()) } else { None }).collect();
        let a = deadline.and_then(|id| lib.assignment(id));
        let module = a.map(|a| a.module_id.clone());
        let mut out: Vec<PathBuf> = a.map(|a| lib.evaluation(a)).map(|e| e.files.into_iter().chain(e.suggested).collect()).unwrap_or_default();
        let candidates: Vec<(PathBuf, i64)> = lib.catalog.iter().filter(|f| module.is_some() && f.module_id == module && !f.is_brief).map(|f| (f.file.path.clone(), f.file.modified.timestamp())).collect();
        out.extend(assign::suggest(task, &candidates, task.files.as_ref(), SUGGESTED * 2));
        let mut seen = HashSet::new();
        let rules = task.files.as_ref();
        let names: HashSet<String> = picks.iter().map(|p| p.name().to_lowercase()).collect();
        out.retain(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            !picked.contains(p.as_path()) && !names.contains(&name.to_lowercase()) && seen.insert(p.clone()) && rules.is_none_or(|r| assign::type_allowed(r, &name)) && p.is_file()
        });
        out.truncate(SUGGESTED);
        let out = Arc::new(out);
        self.suggestions = Some((task.id, version, out.clone()));
        out
    }

    fn footer(&self, task: &Task, status: Option<&assign::Status>, editable: bool, offline: bool, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = task.id;
        let (picks, text) = self.picks(id, cx);
        let misfits = assign::check(task, &picks, &text);
        let bar = div().flex_none().flex().items_center().gap(px(space::S)).px(px(space::XL)).py(px(space::M)).border_t_1().border_color(t.separator);
        if let Some(s) = self.sending.as_ref().filter(|s| s.task == id) {
            let total: u64 = s.sizes.iter().sum::<u64>().max(1);
            let at = s.file.load(Ordering::Relaxed).min(s.sizes.len().saturating_sub(1));
            let done: u64 = s.sizes.iter().take(at).sum::<u64>() + s.sent.load(Ordering::Relaxed).min(s.sizes.get(at).copied().unwrap_or(0));
            let percent = (done as f64 / total as f64 * 100.).round() as u64;
            let label = if s.sizes.is_empty() || s.finishing { tr("Moodle bestätigt …") } else { trf("%@ von %@ · %@ %", &[&(at + 1).to_string(), &s.sizes.len().to_string(), &percent.to_string()]) };
            let busy = if s.hand_in { Button::new("abgabe-submit").primary().small().label(tr("Abgeben")) } else { Button::new("abgabe-draft").small().label(tr("Als Entwurf sichern")) };
            return bar
                .child(div().flex_1().min_w_0().text_size(px(font::CALLOUT)).text_color(t.secondary).font_features(tabular()).child(label))
                .child(Button::new("abgabe-cancel").ghost().small().label(tr("Abbrechen")).on_click(cx.listener(|v, _, _, cx| v.cancel(cx))))
                .child(busy.loading(true).disabled(true))
                .into_any_element();
        }
        let blocked = misfits.iter().find(|m| **m != Misfit::Empty).map(Misfit::message);
        let changed = self.changed(id, cx);
        let empty = misfits.contains(&Misfit::Empty);
        let can_send = editable && !offline && misfits.is_empty();
        let mut bar = bar.child(div().flex_1().min_w_0().text_size(px(font::CALLOUT)).text_color(t.orange_text).children(blocked));
        let editing_submitted = status.is_some_and(|s| s.stage == Stage::Submitted);
        if editing_submitted || (self.draft(id, cx).is_some() && changed) {
            bar = bar.child(Button::new("abgabe-discard").ghost().small().label(if editing_submitted { tr("Abbrechen") } else { tr("Verwerfen") }).on_click(cx.listener(move |v, _, _, cx| v.discard(id, cx))));
        }
        if task.drafts && changed && !empty {
            bar = bar.child(Button::new("abgabe-draft").small().label(tr("Als Entwurf sichern")).tooltip(keyed(&tr("Als Entwurf sichern"), &key_of(ShortcutAction::SaveSubmissionDraft))).disabled(!can_send).on_click(cx.listener(|v, _, _, cx| v.save_draft(cx))));
        }
        let me = cx.entity();
        bar.child(
            Button::new("abgabe-submit")
                .primary()
                .small()
                .label(tr("Abgeben"))
                .tooltip(keyed(&tr("Abgeben"), &key_of(ShortcutAction::SubmitAssignment)))
                .disabled(!can_send)
                .on_click(move |_, window, cx| me.update(cx, |v, cx| v.ask_submit(window, cx))),
        )
        .into_any_element()
    }

    fn files_done(&self, status: Option<&assign::Status>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap(px(space::XS));
        let Some(s) = status else { return col.into_any_element() };
        if !s.files.is_empty() {
            let mut list = div().flex().flex_col().rounded(px(radius::CARD)).border_1().border_color(t.separator);
            for (i, f) in s.files.iter().enumerate() {
                list = list.child(self.viewable(file_line(("abgabe-file", i), &f.name, f.size, t).when(i > 0, |d| d.border_t_1().border_color(t.separator)), ("abgabe-file", i), Viewable::Remote(f.clone()), None, t, cx));
            }
            col = col.child(list);
        }
        if !s.text.trim().is_empty() {
            col = col.child(div().p(px(space::M)).rounded(px(radius::CARD)).bg(t.ink.opacity(tint::QUIET_BOX)).text_size(px(font::CALLOUT)).child(s.text.clone()));
        }
        col.into_any_element()
    }

    fn feedback(&self, task: &Task, status: Option<&assign::Status>, module: Option<&crate::core::model::Module>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = task.id;
        let me = cx.entity();
        let mut col = div().flex().flex_col().gap(px(space::S));
        let Some(fb) = status.and_then(|s| s.feedback.as_ref()) else { return col.into_any_element() };
        if !fb.grade.is_empty() {
            col = col.child(section_title(trf("Bewertet: %@", &[&fb.grade])));
        } else {
            col = col.child(section_title(tr("Feedback")));
        }
        if !fb.text.trim().is_empty() {
            col = col.child(div().p(px(space::M)).rounded(px(radius::CARD)).bg(t.ink.opacity(tint::QUIET_BOX)).text_size(px(font::CALLOUT)).child(fb.text.clone()));
        }
        for (i, f) in fb.files.iter().enumerate() {
            let file = f.clone();
            let loaded = self.loaded.get(&f.url).filter(|p| p.exists()).cloned();
            let busy = self.busy.is_some_and(|(b, what)| b == id && what == "feedback");
            let task_c = task.clone();
            let me = me.clone();
            let shown = loaded.clone().map_or_else(|| Viewable::Remote(f.clone()), Viewable::Local);
            let action = match loaded {
                Some(path) => link_button(("abgabe-fb-open", i), tr("Öffnen"), t).text_size(px(font::CALLOUT)).on_click(move |_, _, _| crate::core::library::open_path(&path)).into_any_element(),
                None if busy => spinner(iconsize::S, t.secondary).into_any_element(),
                None => link_button(("abgabe-fb-load", i), tr("Laden"), t).text_size(px(font::CALLOUT)).tooltip(tip(tr("In den Modulordner laden"))).on_click(move |_, _, cx| me.update(cx, |v, cx| v.load_feedback(&task_c, file.clone(), cx))).into_any_element(),
            };
            col = col.child(self.viewable(file_line(("abgabe-fb", i), &f.name, f.size, t).rounded(px(radius::INNER)).border_1().border_color(t.separator), ("abgabe-fb", i), shown, Some(action), t, cx));
        }
        let grade = fb.grade.trim().replace(',', ".").parse::<f64>().ok().filter(|g| (0.5..=6.0).contains(g));
        let snapshot = self.snapshot(cx);
        let answered = moodle_tasks::read(cx, |t| t.drafts.grades.iter().any(|g| *g == id || snapshot.task(*g).is_some_and(|o| o.course == task.course)));
        if let (Some(g), Some(m)) = (grade, module)
            && !answered
            && m.grade.is_none()
        {
            let (take, close) = (me.clone(), me);
            let (task_t, task_c) = (task.clone(), task.clone());
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .px(px(space::M))
                    .py(px(space::S))
                    .rounded(px(radius::CONTROL))
                    .bg(t.ink.opacity(tint::QUIET_BOX))
                    .text_size(px(font::CALLOUT))
                    .child(div().flex_1().min_w_0().child(trf("Note %@ für %@ übernehmen?", &[&fb.grade, &if m.name.trim().is_empty() { m.code.clone() } else { m.name.clone() }])))
                    .child(Button::new("abgabe-grade").small().label(tr("Übernehmen")).on_click(move |_, _, cx| take.update(cx, |v, cx| v.take_grade(&task_t, g, cx))))
                    .child(
                        div()
                            .id("abgabe-grade-x")
                            .size(px(control::S))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(radius::INNER))
                            .soft(t.ink.opacity(tint::HOVER), radius::INNER)
                            .cursor_pointer()
                            .key_nav()
                            .tooltip(tip(tr("Nicht übernehmen")))
                            .on_click(move |_, _, cx| close.update(cx, |v, cx| v.close_grade(task_c.id, cx)))
                            .child(icon("x", iconsize::S, t.secondary)),
                    ),
            );
        }
        col.into_any_element()
    }

    fn comments(&self, thread: &[Comment], t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy.is_some_and(|(_, what)| what == "comment");
        let mut col = div().flex().flex_col().gap(px(space::S)).child(div().text_size(px(font::CALLOUT)).font_weight(FontWeight::SEMIBOLD).child(if thread.is_empty() { tr("Kommentare") } else { trf("Kommentare (%@)", &[&thread.len().to_string()]) }));
        for c in thread {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .p(px(space::S))
                    .rounded(px(radius::CONTROL))
                    .bg(if c.mine { t.accent.opacity(tint::MINE) } else { t.ink.opacity(tint::QUIET_BOX) })
                    .child(div().flex().gap(px(space::XS)).text_size(px(font::CAPTION)).text_color(t.secondary).child(div().font_weight(FontWeight::MEDIUM).child(if c.mine { tr("Du") } else { c.author.clone() })).child("·").child(when(c.at)))
                    .child(div().text_size(px(font::CALLOUT)).child(c.text.clone())),
            );
        }
        let send = Button::new("abgabe-comment-send").small().ghost().icon(menu_icon("send")).tooltip(keyed(&tr("Senden"), "↩")).loading(busy).on_click(cx.listener(|v, _, _, cx| v.send_comment(cx)));
        col = col.child(div().flex().items_end().gap(px(space::S)).child(div().flex_1().min_w_0().child(Textarea::new(&self.comment))).child(send));
        col.into_any_element()
    }
}

fn file_line(id: impl Into<ElementId>, name: &str, size: u64, t: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(space::S))
        .px(px(space::M))
        .py(px(space::S))
        .child(file_icon(Path::new(name), iconsize::M))
        .child(div().flex_1().min_w_0().flex().flex_col().child(div().truncate().child(name.to_string())).child(div().text_size(px(font::CAPTION)).text_color(t.secondary).child(size_label(size))))
}

fn quiet(t: &Theme, icon_name: &str, text: String, action: Option<AnyElement>) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(space::S))
        .px(px(space::M))
        .py(px(space::S))
        .rounded(px(radius::CONTROL))
        .bg(t.ink.opacity(tint::QUIET_BOX))
        .text_size(px(font::CALLOUT))
        .child(icon(icon_name, iconsize::S, t.secondary))
        .child(div().flex_1().min_w_0().text_color(t.secondary).child(text))
        .children(action)
        .into_any_element()
}

fn keyed(action: &str, key: &str) -> String {
    if key.is_empty() { action.to_string() } else { format!("{action}  {key}") }
}

fn key_of(action: ShortcutAction) -> String {
    action.active_shortcut().map(|s| s.display()).unwrap_or_default()
}

impl Render for SubmitView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        if std::mem::take(&mut self.wants_focus) {
            window.focus(&self.focus, cx);
        }
        if let Some(text) = self.pending_text.take() {
            self.text.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        if let Some(text) = self.pending_comment.take() {
            self.comment.update(cx, |c, cx| c.set_value(text, window, cx));
        }
        self.take_wanted(cx);
        let snapshot = self.snapshot(cx);
        let now = chrono::Utc::now().timestamp();
        let checking = moodle_tasks::read(cx, |t| t.checking);
        let wide = window.viewport_size().width >= px(metrics::SPLIT);
        let root = div()
            .id("abgaben")
            .track_focus(&self.focus)
            .key_context("MoodleSubmit")
            .size_full()
            .flex()
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|v, _: &super::app::SubmitAssignment, window, cx| v.ask_submit(window, cx)))
            .on_action(cx.listener(|v, _: &super::app::SaveSubmissionDraft, _, cx| v.save_draft(cx)))
            .on_action(cx.listener(|v, _: &super::app::AddSubmissionFiles, _, cx| v.choose(cx)))
            .on_action(cx.listener(|v, _: &super::app::PreviousAssignment, _, cx| v.step(false, cx)))
            .on_action(cx.listener(|v, _: &super::app::NextAssignment, _, cx| v.step(true, cx)));
        if snapshot.fetched == 0 {
            let problem = moodle_tasks::read(cx, |t| t.problem.clone());
            let body = match problem {
                Some(e) if !checking => {
                    let retry = Button::new("abgaben-retry").label(tr("Erneut versuchen")).on_click(|_, _, cx| moodle_tasks::check(true, cx));
                    unavailable("cloud-off", tr("Abgaben noch nicht geladen"), e.message(), &t).child(div().pt(px(space::S)).child(retry)).into_any_element()
                }
                _ => div().size_full().flex().items_center().justify_center().child(spinner(iconsize::L, t.secondary)).into_any_element(),
            };
            return root.child(body);
        }
        if snapshot.lacks("mod_assign_get_assignments") {
            let home = Site::parse(&snapshot.site).ok().map(|s| s.url("/my/"));
            let open = home.map(|u| div().pt(px(space::S)).child(Button::new("abgaben-browser").small().label(tr("In Moodle öffnen")).on_click(move |_, _, _| crate::core::library::open_path(&u))));
            return root.child(unavailable("globe", tr("Abgaben nur im Browser"), tr("Dein Moodle erlaubt das Abgeben nur im Browser."), &t).children(open));
        }
        let selected = self.selected.filter(|id| snapshot.task(*id).is_some());
        if wide {
            let list = div().w(px(metrics::LIST)).flex_none().h_full().border_r_1().border_color(t.separator).child(self.list(&snapshot, now, &t, cx));
            let detail = match selected {
                Some(id) => self.detail(&snapshot, id, now, false, window, &t, cx),
                None => unavailable("file-up", tr("Abgabe wählen"), tr("Links eine Aufgabe wählen."), &t).into_any_element(),
            };
            root.child(list).child(div().flex_1().min_w_0().h_full().flex().flex_col().child(detail))
        } else if let Some(id) = selected.filter(|_| self.detail) {
            let detail = self.detail(&snapshot, id, now, true, window, &t, cx);
            root.child(div().size_full().flex().flex_col().child(detail))
        } else {
            root.child(self.list(&snapshot, now, &t, cx))
        }
    }
}

/// Asks once before handing in, naming the assignment, its files and the due date, with Moodle's statement to confirm.
struct Confirm {
    task: Task,
    status: Option<assign::Status>,
    picks: Vec<Pick>,
    text: String,
    accepted: bool,
    then: Option<Then>,
}

type Then = Box<dyn FnOnce(bool, &mut App)>;

impl EventEmitter<Dismissed> for Confirm {}

impl Confirm {
    fn needs_statement(&self) -> bool {
        self.task.drafts && !self.task.statement.trim().is_empty()
    }

    fn go(&mut self, cx: &mut Context<Self>) {
        if self.needs_statement() && !self.accepted {
            return;
        }
        let accepted = self.accepted;
        if let Some(then) = self.then.take() {
            cx.emit(Dismissed);
            cx.defer(move |cx| then(accepted, cx));
        }
    }
}

impl Render for Confirm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let due = self.task.due_for(self.status.as_ref());
        let count = self.picks.len();
        let excerpt = self.text.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string);
        let files = match (count, excerpt.is_some()) {
            (0, _) => tr("Nur Text"),
            (1, false) => tr("1 Datei"),
            (n, false) => trf("%@ Dateien", &[&n.to_string()]),
            (1, true) => tr("1 Datei und Text"),
            (n, true) => trf("%@ Dateien und Text", &[&n.to_string()]),
        };
        let line = if due > 0 { format!("{files} · {}", trf("bis %@", &[&when(due)])) } else { files };
        let mut names = div().flex().flex_col().gap(px(space::XXS)).text_size(px(font::CALLOUT));
        for p in self.picks.iter().take(NAMED) {
            names = names.child(div().flex().items_center().gap(px(space::S)).child(file_icon(Path::new(&p.name()), iconsize::S)).child(div().truncate().child(p.name())));
        }
        if count > NAMED {
            names = names.child(caption(trf("+ %@ weitere", &[&(count - NAMED).to_string()]), &t));
        }
        if let Some(line) = excerpt {
            names = names.child(div().flex().items_center().gap(px(space::S)).child(icon("text", iconsize::S, t.secondary)).child(div().truncate().text_color(t.secondary).child(line)));
        }
        let locks = self.task.drafts && !(self.task.team && self.task.team_all);
        let statement = self.needs_statement().then(|| {
            Checkbox::new("abgabe-statement").label(self.task.statement.clone()).checked(self.accepted).on_click(cx.listener(|c, v: &bool, _, cx| {
                c.accepted = *v;
                cx.notify();
            }))
        });
        let ready = !self.needs_statement() || self.accepted;
        div()
            .w_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|c, _: &gpui_kit::base::actions::Confirm, _, cx| c.go(cx)))
            .child(
                div()
                    .px(px(space::XL))
                    .pt(px(space::L))
                    .pb(px(space::M))
                    .flex()
                    .flex_col()
                    .gap(px(space::S))
                    .child(div().text_size(px(font::TITLE2)).font_weight(FontWeight::SEMIBOLD).child(trf("„%@“ abgeben?", &[&self.task.name])))
                    .child(caption(line, &t))
                    .child(names)
                    .when(locks, |d| d.child(caption(tr("Danach lässt sich nichts mehr ändern."), &t)))
                    .children(statement.map(|s| div().pt(px(space::S)).text_size(px(font::CALLOUT)).child(s))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(space::S))
                    .p(px(space::L))
                    .border_t_1()
                    .border_color(t.separator)
                    .child(Button::new("abgabe-confirm-no").label(tr("Abbrechen")).on_click(cx.listener(|_, _, _, cx| cx.emit(Dismissed))))
                    .child(Button::new("abgabe-confirm-yes").primary().label(tr("Abgeben")).disabled(!ready).on_click(cx.listener(|c, _, _, cx| c.go(cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Group, Item, Marks, assign, items, peek, pin_after};
    use crate::core::moodle::assign::{Snapshot, Stage, Task};

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86400;

    fn task(id: i64, due: i64) -> Task {
        Task { id, due, online_text: true, ..Default::default() }
    }

    fn handed(modified: i64) -> assign::Status {
        assign::Status { stage: Stage::Submitted, modified, ..Default::default() }
    }

    fn snapshot(tasks: Vec<Task>, status: Vec<(i64, assign::Status)>) -> Snapshot {
        Snapshot { tasks, status: status.into_iter().collect(), ..Default::default() }
    }

    fn ids(list: &[Item]) -> Vec<i64> {
        list.iter().map(|i| i.id).collect()
    }

    #[test]
    fn done_starts_with_the_latest_hand_in() {
        let s = snapshot(vec![task(1, NOW - 20 * DAY), task(2, NOW - 3 * DAY), task(3, NOW - 10 * DAY)], vec![(1, handed(NOW - DAY)), (2, handed(NOW - 9 * DAY)), (3, handed(NOW - 5 * DAY))]);
        let list = items(&s, NOW, &Marks::new(), &HashMap::new(), None);
        assert_eq!(ids(&list), vec![1, 3, 2]);
        assert!(list.iter().all(|i| i.group == Group::Done));
    }

    #[test]
    fn done_without_a_time_falls_back_to_the_due_date() {
        let s = snapshot(vec![task(1, NOW - 9 * DAY), task(2, NOW - 3 * DAY)], vec![(1, handed(0)), (2, handed(0))]);
        assert_eq!(ids(&items(&s, NOW, &Marks::new(), &HashMap::new(), None)), vec![2, 1]);
    }

    #[test]
    fn skipped_sorts_by_when_it_was_skipped() {
        let s = snapshot(vec![task(1, NOW + 2 * DAY), task(2, NOW + 3 * DAY), task(3, NOW + 4 * DAY), task(4, NOW + 5 * DAY)], vec![(4, handed(NOW - 2 * DAY))]);
        let marks: Marks = [(1, (true, None)), (2, (true, None)), (3, (true, None))].into_iter().collect();
        let skipped_at: HashMap<i64, i64> = [(1, NOW - 5 * DAY), (2, NOW - DAY), (3, NOW - 3 * DAY)].into_iter().collect();
        let list = items(&s, NOW, &marks, &skipped_at, None);
        assert_eq!(ids(&list), vec![2, 4, 3, 1]);
    }

    #[test]
    fn a_pinned_item_keeps_its_group_and_place() {
        let s = snapshot(vec![task(1, NOW + DAY), task(2, NOW + 2 * DAY), task(3, NOW + 3 * DAY)], vec![(2, handed(NOW))]);
        let free = items(&s, NOW, &Marks::new(), &HashMap::new(), None);
        assert_eq!(ids(&free), vec![1, 3, 2]);
        let pinned = items(&s, NOW, &Marks::new(), &HashMap::new(), Some((2, Group::Week)));
        assert_eq!(ids(&pinned), vec![1, 2, 3]);
        assert_eq!(pinned[1].group, Group::Week);
    }

    #[test]
    fn a_skipped_item_is_never_held_back_by_a_pin() {
        let s = snapshot(vec![task(1, NOW + DAY)], vec![]);
        let marks: Marks = [(1, (true, None))].into_iter().collect();
        let list = items(&s, NOW, &marks, &HashMap::new(), Some((1, Group::Week)));
        assert_eq!(list[0].group, Group::Done);
    }

    #[test]
    fn only_the_selected_item_that_turns_done_is_pinned() {
        let before = snapshot(vec![task(1, NOW + DAY), task(2, NOW + 2 * DAY)], vec![]);
        let after = snapshot(vec![task(1, NOW + DAY), task(2, NOW + 2 * DAY)], vec![(1, handed(NOW))]);
        let old: HashMap<i64, Group> = items(&before, NOW, &Marks::new(), &HashMap::new(), None).iter().map(|i| (i.id, i.group)).collect();
        let now = items(&after, NOW, &Marks::new(), &HashMap::new(), None);
        assert_eq!(pin_after(&old, &now, Some(1)), Some((1, Group::Week)));
        assert_eq!(pin_after(&old, &now, Some(2)), None);
        assert_eq!(pin_after(&old, &now, None), None);
        let settled: HashMap<i64, Group> = now.iter().map(|i| (i.id, i.group)).collect();
        assert_eq!(pin_after(&settled, &now, Some(1)), None);
    }

    #[test]
    fn collapsed_done_shows_the_newest_three() {
        let tasks: Vec<Task> = (1..=6).map(|i| task(i, NOW - i * DAY)).collect();
        let status = (1..=6).map(|i| (i, handed(NOW - i * DAY))).collect();
        let s = snapshot(tasks, status);
        let all = items(&s, NOW, &Marks::new(), &HashMap::new(), None);
        assert_eq!(ids(&peek(all.clone(), false)), vec![1, 2, 3]);
        assert_eq!(peek(all, true).len(), 6);
    }
}
