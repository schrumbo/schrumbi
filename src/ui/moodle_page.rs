use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::drive::Mark;
use super::motion::{Soft, chevron, spinner};
use super::state::{self, act};
use super::theme::{Theme, control, font, iconsize, radius, space, tint};
use super::theme::moodle as metrics;
use super::widgets::*;
use crate::core::i18n::{tr, trf};
use crate::core::shortcuts::ShortcutAction;
use crate::core::library::{self, Library};
use crate::core::moodle::account::{self, Account};
use crate::core::moodle::record::{self, Got, Seen};
use crate::core::moodle::{self, Client, Error, Listing, RemoteFile, Site};
use crate::core::prefs;

const DIRECT_FILES: usize = 50;
const DIRECT_BYTES: u64 = 500_000_000;
const CAP_OVER: usize = 8;
const CAP_SHOW: usize = 5;

/// The parts of the Moodle page once assignments are switched on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Files,
    Tasks,
    News,
}

impl Part {
    fn key(self) -> &'static str {
        match self {
            Part::Files => "files",
            Part::Tasks => "tasks",
            Part::News => "news",
        }
    }

    fn saved() -> Self {
        if !super::moodle_tasks::enabled() {
            return Part::Files;
        }
        match prefs::with(|p| p.moodle_part.clone()).as_str() {
            "tasks" => Part::Tasks,
            "news" => Part::News,
            _ => Part::Files,
        }
    }
}

/// Where files of a course go when they are filed right away.
#[derive(Clone)]
struct Target {
    title: SharedString,
    color: String,
    folder: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    Newer,
    Done,
    Got,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum RowKey {
    Course(i64),
    File(Arc<str>),
    Rest(i64),
}

#[derive(Clone)]
enum Row {
    Course { course: i64, title: SharedString, module: Option<(SharedString, String)>, open: bool, waiting: usize },
    File { key: Arc<str>, index: usize, name: SharedString, meta: SharedString, state: State, place: Option<SharedString>, course: i64 },
    Rest { course: i64, count: usize },
}

impl Row {
    fn key(&self) -> Option<RowKey> {
        match self {
            Row::Course { course, .. } => Some(RowKey::Course(*course)),
            Row::File { key, .. } => Some(RowKey::File(key.clone())),
            Row::Rest { course, .. } => Some(RowKey::Rest(*course)),
        }
    }

    fn waiting_key(&self) -> Option<&Arc<str>> {
        match self {
            Row::File { key, state: State::New | State::Newer, .. } => Some(key),
            _ => None,
        }
    }

    fn course(&self) -> i64 {
        match self {
            Row::Course { course, .. } | Row::File { course, .. } | Row::Rest { course, .. } => *course,
        }
    }
}

type Arrived = Arc<Mutex<Vec<(Arc<str>, PathBuf)>>>;

struct FilesLook {
    error: Option<Error>,
    new: usize,
    newer: usize,
    files: usize,
    courses: usize,
    missed: Vec<(String, Error)>,
}

struct Update {
    files: bool,
    tasks_from: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Good,
    Warn,
    Info,
}

struct Report {
    at: i64,
    title: String,
    lines: Vec<(Level, String)>,
    login: bool,
    retry: bool,
}

fn why(e: &Error) -> String {
    match e {
        Error::Offline => tr("Moodle ist gerade nicht erreichbar. Prüfe deine Verbindung oder das Uni-Netz."),
        Error::KeyInvalid => format!("{} {}", e.message(), tr("Melde dich neu an.")),
        other => other.message(),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { tr(one) } else { trf(many, &[&n.to_string()]) }
}

fn function_word(function: &str) -> Option<String> {
    Some(match function {
        "mod_assign_get_assignments" => tr("Abgaben"),
        "mod_assign_get_submission_status" => tr("Abgabestatus"),
        "core_comment_get_comments" => tr("Kommentare"),
        "message_popup_get_popup_notifications" => tr("Mitteilungen"),
        "core_calendar_get_calendar_events" => tr("Kalender"),
        _ => return None,
    })
}

fn news_parts(look: &super::moodle_tasks::Look) -> Vec<String> {
    use crate::core::moodle::assign::Kind;
    let mut parts = Vec::new();
    for (kind, n) in &look.news {
        parts.push(match kind {
            Kind::NewTask => plural(*n, "1 neue Aufgabe", "%@ neue Aufgaben"),
            Kind::Changed => plural(*n, "1 Frist geändert", "%@ Fristen geändert"),
            Kind::Grade => plural(*n, "1 neue Note", "%@ neue Noten"),
            Kind::Feedback => plural(*n, "1 neues Feedback", "%@ neue Feedbacks"),
            Kind::Comment => plural(*n, "1 neuer Kommentar", "%@ neue Kommentare"),
            Kind::DueSoon => plural(*n, "1 Aufgabe bald fällig", "%@ Aufgaben bald fällig"),
            Kind::Moodle => plural(*n, "1 Mitteilung", "%@ Mitteilungen"),
        });
    }
    parts
}

/// A running bulk download.
struct Bulk {
    total: usize,
    bytes: u64,
    done: Arc<AtomicUsize>,
    loaded: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    arrived: Arrived,
}

struct Setup {
    address: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    key: Entity<InputState>,
    with_key: bool,
    busy: bool,
    error: Option<String>,
    rejected: bool,
    attention: bool,
    guessed: bool,
    clear: bool,
    prefill: Option<String>,
    focus_page: bool,
}

/// The Moodle tab: new files from the user's courses, ready to drop into the Inbox or straight into a module.
pub struct MoodlePage {
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    account: Option<Account>,
    setup: Setup,
    listing: Option<Arc<Listing>>,
    keys: Arc<Vec<Arc<str>>>,
    present: Arc<HashSet<Arc<str>>>,
    index: HashMap<Arc<str>, usize>,
    targets: Arc<HashMap<i64, Target>>,
    inbox: Option<PathBuf>,
    signature: u64,
    generation: u64,
    rows: Arc<Vec<Row>>,
    waiting: usize,
    waiting_bytes: u64,
    unmapped: usize,
    expanded: HashSet<i64>,
    got: usize,
    show_got: bool,
    loading: bool,
    problem: Option<Error>,
    selected: Option<RowKey>,
    marked: BTreeSet<Arc<str>>,
    anchor: Option<usize>,
    bulk: Option<Bulk>,
    confirm: Option<(Vec<Arc<str>>, bool, bool)>,
    failed: Vec<Arc<str>>,
    cancel_refresh: Arc<AtomicBool>,
    arrived: HashMap<Arc<str>, PathBuf>,
    done: usize,
    focus_field: bool,
    opened: i64,
    part: Part,
    courses_from: usize,
    submit: Option<Entity<super::moodle_submit::SubmitView>>,
    news: Option<Entity<super::moodle_news::NewsView>>,
    files_look: Option<FilesLook>,
    updating: Option<Update>,
    report: Option<Report>,
    _subs: Vec<Subscription>,
}

fn mock_address() -> Option<String> {
    static MOCK: OnceLock<Option<String>> = OnceLock::new();
    MOCK.get_or_init(|| moodle::mock::Spec::from_env().and_then(|spec| moodle::mock::start(spec).ok()).map(|s| s.address)).clone()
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

fn ago(at: i64) -> String {
    let now = chrono::Local::now();
    if (0..60).contains(&(now.timestamp() - at)) {
        return tr("gerade eben");
    }
    match chrono::DateTime::from_timestamp(at, 0) {
        Some(t) if at > 0 => crate::core::day::countdown(t.with_timezone(&chrono::Local), now),
        _ => String::new(),
    }
}

fn keyed(action: &str, key: &str) -> String {
    format!("{action}  {key}")
}

/// Whether the sidebar shows the Moodle tab: once the user met Moodle anywhere in Schrumbi.
pub fn wanted(lib: &Library) -> bool {
    let root = lib.root.as_ref().map(|r| r.to_string_lossy().to_string()).unwrap_or_default();
    prefs::with(|p| p.moodle_seen || p.calendar_sources.get(&root).is_some_and(|u| u.contains("/calendar/export_execute.php"))) || lib.config.as_ref().is_some_and(moodle::linked_anywhere)
}

fn mapping_signature(lib: &Library) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    lib.root.hash(&mut h);
    lib.semester().map(|s| s.id.clone()).hash(&mut h);
    if let Some(c) = &lib.config {
        c.inbox.hash(&mut h);
        c.create_folders.hash(&mut h);
        for m in &c.modules {
            (&m.id, &m.name, &m.code, &m.folder, &m.color, &m.semester).hash(&mut h);
            for l in &m.links {
                l.address.hash(&mut h);
            }
        }
    }
    h.finish()
}

fn targets_for(lib: &Library, site: &Site) -> HashMap<i64, Target> {
    let Some(config) = &lib.config else { return HashMap::new() };
    let semester = lib.semester().map(|s| s.id.clone());
    let courses: BTreeSet<i64> = config.modules.iter().flat_map(|m| &m.links).filter_map(|l| moodle::course_in(l, site)).collect();
    courses
        .into_iter()
        .filter_map(|course| {
            let m = moodle::module_for(config, site, course, semester.as_deref())?;
            let title = if m.name.trim().is_empty() { m.code.clone() } else { m.name.clone() };
            Some((course, Target { title: title.into(), color: m.color.clone(), folder: lib.material_folder(&m.id) }))
        })
        .collect()
}

fn present_keys(files: &[RemoteFile], keys: &[Arc<str>], targets: &HashMap<i64, Target>, inbox: Option<&Path>) -> HashSet<Arc<str>> {
    let known: HashSet<Arc<str>> = record::with(|r| keys.iter().filter(|k| r.files.contains_key(k.as_ref())).cloned().collect());
    let same = |dir: &Path, f: &RemoteFile| std::fs::metadata(dir.join(&f.name)).is_ok_and(|m| m.is_file() && m.len() == f.size);
    files
        .iter()
        .zip(keys)
        .filter(|(f, k)| !known.contains(*k) && (inbox.is_some_and(|d| same(d, f)) || targets.get(&f.course).and_then(|t| t.folder.as_deref()).is_some_and(|d| same(d, f))))
        .map(|(_, k)| k.clone())
        .collect()
}

type Outcome = (Arc<str>, RemoteFile, Result<PathBuf, Error>);

/// Remembers what arrived and makes it one undo step, also when the page is gone by then.
fn commit_downloads(results: Vec<Outcome>, unmapped: bool, inbox: Option<PathBuf>, cx: &mut App) -> (Vec<Arc<str>>, Option<Error>) {
    let now = chrono::Utc::now().timestamp();
    let (mut entries, mut paths, mut failed, mut problem) = (Vec::new(), Vec::new(), Vec::new(), None);
    let mut first: Option<PathBuf> = None;
    for (key, file, result) in results {
        match result {
            Ok(path) => {
                if first.is_none() {
                    first = Some(path.clone());
                }
                let settled = path.parent().and_then(|d| dunce::canonicalize(d).ok()).zip(path.file_name()).map_or_else(|| path.clone(), |(d, n)| d.join(n));
                entries.push((key.to_string(), Some(Got { modified: file.modified, size: file.size, path: settled, at: now, hidden: false })));
                paths.push(path);
            }
            Err(Error::Cancelled) => {}
            Err(e) => {
                if e.needs_login() {
                    problem = Some(e);
                }
                failed.push(key);
            }
        }
    }
    let count = paths.len();
    if count > 0 {
        let previous = record::put(entries);
        let message = match first.filter(|_| count == 1) {
            Some(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let parent = path.parent();
                if parent.is_some() && parent == inbox.as_deref() {
                    trf("„%@“ liegt in der Inbox", &[&name])
                } else {
                    trf("„%@“ liegt in %@", &[&name, &parent.and_then(Path::file_name).map(|n| n.to_string_lossy().to_string()).unwrap_or_default()])
                }
            }
            None if unmapped => format!("{} · {}", trf("%@ Dateien geladen", &[&count.to_string()]), tr("Kurse ohne Modul in der Inbox")),
            None => trf("%@ Dateien geladen", &[&count.to_string()]),
        };
        act(cx, |l| l.take_downloads(paths, previous, message));
    }
    (failed, problem)
}

thread_local! {
    static PAGE: std::cell::RefCell<Option<WeakEntity<MoodlePage>>> = const { std::cell::RefCell::new(None) };
}

fn place_label(path: &Path, inbox: &[PathBuf]) -> String {
    let parent = path.parent();
    if parent.is_some_and(|p| inbox.iter().any(|i| i == p)) {
        tr("Liegt in der Inbox")
    } else {
        trf("Liegt in %@", &[&parent.and_then(Path::file_name).map(|n| n.to_string_lossy().to_string()).unwrap_or_default()])
    }
}

/// Opens the Moodle page on one of its parts.
pub fn open_part(part: Part, cx: &mut App) {
    let part = if super::moodle_tasks::enabled() { part } else { Part::Files };
    prefs::update(|p| p.moodle_part = part.key().into());
    act(cx, |l| l.set_route(crate::core::library::Route::Moodle));
    with_page(cx, |p, cx| p.show_part(part, cx));
}

/// Whether the Moodle page shows `part` right now.
pub fn part_is(part: Part, cx: &App) -> bool {
    PAGE.with(|p| p.borrow().as_ref().and_then(WeakEntity::upgrade)).is_some_and(|page| page.read(cx).part_shown() == part) && state::read(cx, |l| *l.route() == crate::core::library::Route::Moodle)
}

pub fn shown(cx: &App) -> bool {
    signed_in(cx) && state::read(cx, |l| *l.route() == crate::core::library::Route::Moodle)
}

/// Runs `f` on the Moodle page, if it was opened; for palette commands.
pub fn with_page(cx: &mut App, f: impl FnOnce(&mut MoodlePage, &mut Context<MoodlePage>)) {
    if let Some(page) = PAGE.with(|p| p.borrow().as_ref().and_then(WeakEntity::upgrade)) {
        page.update(cx, |p, cx| {
            p.setup.focus_page = true;
            f(p, cx);
            cx.notify();
        });
    }
}

/// Tells the Moodle page that the access changed, so it drops what it said about the old one.
pub fn access_changed(cx: &mut App) {
    if let Some(page) = PAGE.with(|p| p.borrow().as_ref().and_then(WeakEntity::upgrade)) {
        page.update(cx, |p, cx| {
            if p.setup.attention {
                p.setup.attention = false;
                p.setup.error = None;
            }
            cx.notify();
        });
    }
}

/// The Moodle address typed on the sign-in card or used by the account, when the page is open.
pub fn typed_address(cx: &App) -> Option<String> {
    let page = PAGE.with(|p| p.borrow().as_ref().and_then(WeakEntity::upgrade))?;
    let page = page.read(cx);
    Some(page.account.as_ref().map_or_else(|| page.setup.address.read(cx).value().to_string(), |a| a.site.clone())).filter(|a| !a.trim().is_empty())
}

/// Whether the Moodle page is open and someone is signed in.
pub fn signed_in(cx: &App) -> bool {
    PAGE.with(|p| p.borrow().as_ref().and_then(WeakEntity::upgrade)).is_some_and(|page| page.read(cx).account.is_some())
}

impl MoodlePage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lib = state::lib(cx).read(cx);
        let root = lib.root.as_ref().map(|r| r.to_string_lossy().to_string()).unwrap_or_default();
        let calendar = prefs::with(|p| p.calendar_sources.get(&root).cloned());
        let mock = mock_address();
        let guess = mock.clone().or_else(|| moodle::guess_site(calendar.as_deref(), lib.config.as_ref()));
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(tr("moodle.uni-beispiel.de")).default_value(guess.clone().unwrap_or_default()));
        let user = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let key = cx.new(|cx| InputState::new(window, cx).masked(true));
        let enter = |p: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                p.sign_in(cx);
            }
        };
        let subs = vec![cx.subscribe(&address, enter), cx.subscribe(&user, enter), cx.subscribe(&password, enter), cx.subscribe(&key, enter), cx.observe(&state::lib(cx), |p, _, cx| p.library_changed(cx)), cx.observe(&super::moodle_tasks::entity(cx), |p, _, cx| p.try_finish(cx))];
        if !prefs::with(|p| p.moodle_seen) {
            prefs::update(|p| p.moodle_seen = true);
        }
        let mut page = Self {
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            account: account::load(),
            setup: Setup { address, user, password, key, with_key: false, busy: false, error: None, rejected: false, attention: false, guessed: guess.is_some() && mock.is_none(), clear: false, prefill: None, focus_page: false },
            listing: None,
            keys: Arc::new(Vec::new()),
            present: Arc::new(HashSet::new()),
            index: HashMap::new(),
            targets: Arc::new(HashMap::new()),
            inbox: None,
            signature: 0,
            generation: u64::MAX,
            rows: Arc::new(Vec::new()),
            waiting: 0,
            waiting_bytes: 0,
            unmapped: 0,
            expanded: HashSet::new(),
            got: 0,
            show_got: false,
            loading: false,
            problem: None,
            selected: None,
            marked: BTreeSet::new(),
            anchor: None,
            bulk: None,
            confirm: None,
            failed: Vec::new(),
            cancel_refresh: Arc::new(AtomicBool::new(false)),
            arrived: HashMap::new(),
            done: 0,
            focus_field: false,
            opened: chrono::Utc::now().timestamp(),
            part: Part::saved(),
            courses_from: 0,
            submit: None,
            news: None,
            files_look: None,
            updating: None,
            report: None,
            _subs: subs,
        };
        PAGE.with(|p| *p.borrow_mut() = Some(cx.weak_entity()));
        page.update_targets(cx);
        page.start(cx);
        page
    }

    /// Shows one part of the page: files, assignments or news.
    pub fn show_part(&mut self, part: Part, cx: &mut Context<Self>) {
        let part = if super::moodle_tasks::enabled() { part } else { Part::Files };
        if part != Part::Files {
            super::moodle_tasks::freshen(cx);
        }
        prefs::update(|p| p.moodle_part = part.key().into());
        self.part = part;
        self.focus_field = true;
        cx.notify();
    }

    fn courses(&self) -> Arc<HashMap<i64, String>> {
        Arc::new(self.listing.as_ref().map(|l| l.courses.iter().map(|c| (c.id, c.name.clone())).collect()).unwrap_or_default())
    }

    fn submit_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<super::moodle_submit::SubmitView> {
        let from = self.listing.as_ref().map_or(0, |l| Arc::as_ptr(l) as usize);
        if let Some(v) = self.submit.clone() {
            if from != self.courses_from {
                self.courses_from = from;
                let courses = self.courses();
                v.update(cx, |v, cx| v.set_courses(courses, cx));
            }
            return v;
        }
        self.courses_from = from;
        let courses = self.courses();
        let v = cx.new(|cx| super::moodle_submit::SubmitView::new(courses, window, cx));
        self.submit = Some(v.clone());
        v
    }

    fn news_view(&mut self, cx: &mut Context<Self>) -> Entity<super::moodle_news::NewsView> {
        if let Some(v) = &self.news {
            return v.clone();
        }
        let v = cx.new(super::moodle_news::NewsView::new);
        self.news = Some(v.clone());
        v
    }

    fn part_shown(&self) -> Part {
        if super::moodle_tasks::enabled() { self.part } else { Part::Files }
    }

    /// Takes the keyboard, so the keys of the page work right away.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.account.is_some() && self.part_shown() == Part::Tasks {
            let v = self.submit_view(window, cx);
            v.update(cx, |v, cx| v.focus(window, cx));
        } else if self.account.is_some() && self.part_shown() == Part::News {
            let v = self.news_view(cx);
            v.update(cx, |v, cx| v.focus(window, cx));
        } else if self.account.is_some() {
            window.focus(&self.focus, cx);
        } else {
            let s = &self.setup;
            let field = if s.address.read(cx).value().is_empty() {
                s.address.clone()
            } else if s.with_key {
                s.key.clone()
            } else if s.user.read(cx).value().trim().is_empty() {
                s.user.clone()
            } else {
                s.password.clone()
            };
            field.update(cx, |f, cx| f.focus(window, cx));
        }
    }

    fn site(&self) -> Option<Site> {
        Site::parse(&self.account.as_ref()?.site).ok()
    }

    fn update_targets(&mut self, cx: &mut Context<Self>) {
        let lib = state::lib(cx).read(cx);
        self.signature = mapping_signature(lib);
        self.inbox = lib.inbox_folder();
        self.targets = Arc::new(self.site().map(|s| targets_for(lib, &s)).unwrap_or_default());
    }

    fn library_changed(&mut self, cx: &mut Context<Self>) {
        let mapping = mapping_signature(state::lib(cx).read(cx)) != self.signature;
        if mapping {
            self.update_targets(cx);
        }
        if mapping || record::generation() != self.generation {
            self.rebuild();
            cx.notify();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(site) = self.site() else { return };
        let (targets, inbox) = (self.targets.clone(), self.inbox.clone());
        let task = cx.background_spawn(async move {
            let listing = moodle::load_cache(&site.address())?;
            let keys: Vec<Arc<str>> = listing.files.iter().map(|f| Arc::from(f.key(&site.key()))).collect();
            let present = present_keys(&listing.files, &keys, &targets, inbox.as_deref());
            Some((listing, keys, present))
        });
        cx.spawn(async move |page, cx| {
            let cached = task.await;
            let _ = page.update(cx, |p, cx| {
                if let Some((listing, keys, present)) = cached
                    && p.listing.is_none()
                {
                    p.apply(listing, keys, present);
                }
                p.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, listing: Listing, keys: Vec<Arc<str>>, present: HashSet<Arc<str>>) {
        self.index = keys.iter().enumerate().map(|(i, k)| (k.clone(), i)).collect();
        self.listing = Some(Arc::new(listing));
        self.keys = Arc::new(keys);
        self.present = Arc::new(present);
        self.rebuild();
    }

    /// Asks Moodle for the current list of files.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let (Some(account), Some(site)) = (self.account.clone(), self.site()) else { return };
        if self.loading {
            return;
        }
        self.loading = true;
        self.update_targets(cx);
        let (targets, inbox) = (self.targets.clone(), self.inbox.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_refresh = cancel.clone();
        let asked = (account.site.clone(), account.token.clone());
        let cancel_now = cancel.clone();
        let known = self.listing.clone();
        let task = cx.background_spawn(async move {
            let mut listing = Client::new(site.clone(), account.token).listing(&cancel)?;
            let known = known.or_else(|| moodle::load_cache(&site.address()).map(Arc::new));
            if let Some(old) = known.filter(|o| o.site == listing.site && !listing.missed.is_empty()) {
                let kept: Vec<RemoteFile> = old.files.iter().filter(|f| listing.missed.contains(&f.course)).cloned().collect();
                listing.files.extend(kept);
            }
            let keys: Vec<Arc<str>> = listing.files.iter().map(|f| Arc::from(f.key(&site.key()))).collect();
            let present = present_keys(&listing.files, &keys, &targets, inbox.as_deref());
            Ok::<_, Error>((listing, keys, present))
        });
        cx.spawn(async move |page, cx| {
            let result = task.await;
            match page.update(cx, |p, cx| {
                p.loading = false;
                if cancel_now.load(Ordering::Relaxed) || !Arc::ptr_eq(&p.cancel_refresh, &cancel_now) || p.account.as_ref().map(|a| (a.site.clone(), a.token.clone())) != Some(asked) {
                    if p.account.is_some() {
                        p.refresh(cx);
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Ok((listing, keys, present)) => {
                        p.problem = None;
                        let (saved, turn) = (listing.clone(), moodle::cache_turn());
                        cx.background_spawn(async move { moodle::save_cache(&saved, turn) }).detach();
                        let before = p.waiting_set();
                        let names: HashMap<i64, String> = listing.courses.iter().map(|c| (c.id, c.name.clone())).collect();
                        let missed: Vec<(String, Error)> = listing
                            .missed
                            .iter()
                            .map(|id| (names.get(id).filter(|n| !n.trim().is_empty()).cloned().unwrap_or_else(|| trf("Kurs %@", &[&id.to_string()])), listing.missed_why.get(id).cloned().unwrap_or(Error::Offline)))
                            .collect();
                        let (files, courses) = (listing.files.len(), listing.courses.len());
                        p.apply(listing, keys, present);
                        let after = p.waiting_set();
                        let (new, newer) = after.iter().filter(|(k, _)| !before.contains_key(*k)).fold((0, 0), |(a, b), (_, newer)| if *newer { (a, b + 1) } else { (a + 1, b) });
                        p.files_look = Some(FilesLook { error: None, new, newer, files, courses, missed });
                    }
                    Err(Error::Cancelled) => {}
                    Err(e) => {
                        p.files_look = Some(FilesLook { error: Some(e.clone()), new: 0, newer: 0, files: 0, courses: 0, missed: Vec::new() });
                        p.problem = Some(e);
                    }
                }
                if let Some(u) = &mut p.updating
                    && p.files_look.is_some()
                {
                    u.files = true;
                }
                p.try_finish(cx);
                cx.notify();
            }) {
                Ok(()) | Err(_) => {}
            }
        })
        .detach();
        cx.notify();
    }

    fn waiting_set(&self) -> HashMap<Arc<str>, bool> {
        let Some(listing) = &self.listing else { return HashMap::new() };
        record::with(|r| {
            listing
                .files
                .iter()
                .zip(self.keys.iter())
                .filter_map(|(f, k)| match r.seen(k, f, self.present.contains(k)) {
                    Seen::New => Some((k.clone(), false)),
                    Seen::Newer => Some((k.clone(), true)),
                    Seen::Got => None,
                })
                .collect()
        })
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        if self.account.is_none() || self.updating.is_some() {
            return;
        }
        self.report = None;
        self.files_look = None;
        let tasks_from = super::moodle_tasks::enabled().then(|| super::moodle_tasks::read(cx, |t| t.looks));
        self.updating = Some(Update { files: false, tasks_from });
        if tasks_from.is_some() {
            super::moodle_tasks::check(true, cx);
        }
        if self.loading {
            self.cancel_refresh.store(true, Ordering::Relaxed);
        } else {
            self.refresh(cx);
        }
        cx.notify();
    }

    fn try_finish(&mut self, cx: &mut Context<Self>) {
        let Some(update) = &self.updating else { return };
        if !update.files {
            return;
        }
        let look = match update.tasks_from.filter(|_| super::moodle_tasks::enabled()) {
            None => None,
            Some(from) => {
                let (looks, checking, look) = super::moodle_tasks::read(cx, |t| (t.looks, t.checking, t.look.clone()));
                if looks <= from && checking {
                    return;
                }
                look.filter(|_| looks > from)
            }
        };
        let tasks_asked = update.tasks_from.is_some() && super::moodle_tasks::enabled();
        self.updating = None;
        self.report = Some(self.build_report(look, tasks_asked));
        cx.notify();
    }

    fn build_report(&self, look: Option<super::moodle_tasks::Look>, tasks_asked: bool) -> Report {
        let mut lines: Vec<(Level, String)> = Vec::new();
        let mut login = false;
        let mut files_failed = false;
        match &self.files_look {
            Some(f) if f.error.is_none() => {
                let mut parts = Vec::new();
                if f.new > 0 {
                    parts.push(plural(f.new, "1 neue Datei", "%@ neue Dateien"));
                }
                if f.newer > 0 {
                    parts.push(plural(f.newer, "1 neue Version", "%@ neue Versionen"));
                }
                let text = if parts.is_empty() { trf("nichts Neues · %@ Dateien in %@ Kursen geprüft", &[&f.files.to_string(), &f.courses.to_string()]) } else { parts.join(", ") };
                lines.push((Level::Good, format!("{}: {text}", tr("Dateien"))));
                if !f.missed.is_empty() {
                    let names: Vec<&str> = f.missed.iter().take(2).map(|(n, _)| n.as_str()).collect();
                    let more = if f.missed.len() > 2 { " …" } else { "" };
                    let reason = f.missed.first().map(|(_, e)| why(e)).unwrap_or_default();
                    lines.push((Level::Warn, trf("Nicht lesbar, Stand wie zuletzt: %@%@. %@", &[&names.join(", "), &more, &reason])));
                }
            }
            Some(f) => {
                files_failed = true;
                let e = f.error.clone().unwrap_or(Error::Offline);
                login |= e.needs_login();
                lines.push((Level::Warn, trf("Dateien nicht geprüft: %@", &[&why(&e)])));
            }
            None => files_failed = true,
        }
        let mut tasks_failed = false;
        if tasks_asked {
            match &look {
                Some(l) if l.error.is_none() => {
                    let parts = news_parts(l);
                    let parts_empty = parts.is_empty();
                    let text = if !parts.is_empty() {
                        parts.join(", ")
                    } else if l.tasks == 0 {
                        tr("keine Aufgaben in deinen Kursen")
                    } else {
                        trf("nichts Neues · %@ Aufgaben geprüft", &[&l.tasks.to_string()])
                    };
                    let mut off: Vec<String> = l.off.iter().filter_map(|f| function_word(f)).collect();
                    off.sort();
                    off.dedup();
                    if !(parts_empty && l.tasks == 0 && !off.is_empty()) {
                        lines.push((Level::Good, format!("{}: {text}", tr("Abgaben und Neues"))));
                    }
                    if l.trouble.statuses > 0 {
                        lines.push((Level::Warn, plural(l.trouble.statuses, "1 Aufgabe ließ sich nicht lesen, ihr Stand bleibt wie zuletzt.", "%@ Aufgaben ließen sich nicht lesen, ihr Stand bleibt wie zuletzt.")));
                    }
                    if l.trouble.notices {
                        lines.push((Level::Warn, tr("Mitteilungen aus Moodle ließen sich nicht lesen.")));
                    }
                    if l.trouble.calendar {
                        lines.push((Level::Warn, tr("Der Moodle-Kalender ließ sich nicht lesen.")));
                    }
                    if !off.is_empty() {
                        lines.push((Level::Info, trf("Bei deinem Moodle nur im Browser möglich: %@", &[&off.join(", ")])));
                    }
                }
                Some(l) => {
                    tasks_failed = true;
                    let e = l.error.clone().unwrap_or(Error::Offline);
                    login |= e.needs_login();
                    lines.push((Level::Warn, trf("Abgaben und Neues nicht geprüft: %@", &[&why(&e)])));
                }
                None => tasks_failed = true,
            }
        }
        let warn = lines.iter().any(|(l, _)| *l == Level::Warn);
        let everything_failed = files_failed && (tasks_failed || !tasks_asked);
        let title = if everything_failed {
            tr("Nicht aktualisiert")
        } else if warn || files_failed || tasks_failed {
            tr("Teilweise aktualisiert")
        } else {
            tr("Aktualisiert")
        };
        Report { at: chrono::Local::now().timestamp(), title, lines, login, retry: warn && !login }
    }

    fn report_card(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let report = self.report.as_ref()?;
        let stamp = chrono::DateTime::from_timestamp(report.at, 0).map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default();
        let rows = report.lines.iter().map(|(level, text)| {
            let (name, color) = match level {
                Level::Good => ("check", t.green),
                Level::Warn => ("circle-alert", t.orange),
                Level::Info => ("info", t.secondary),
            };
            div().flex().items_start().gap(px(space::S)).child(div().flex_none().pt(px(space::XXS)).child(icon(name, iconsize::S, color))).child(div().flex_1().min_w_0().text_color(t.primary).child(text.clone()))
        });
        let action: Option<AnyElement> = if report.login {
            Some(Button::new("moodle-report-login").small().primary().label(tr("Neu anmelden")).on_click(cx.listener(|p, _, _, cx| p.sign_in_again(cx))).into_any_element())
        } else if report.retry {
            Some(Button::new("moodle-report-retry").small().label(tr("Erneut versuchen")).on_click(cx.listener(|p, _, _, cx| p.refresh_all(cx))).into_any_element())
        } else {
            None
        };
        let close = div()
            .id("moodle-report-x")
            .flex_none()
            .size(px(control::S))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius::INNER))
            .soft(t.ink.opacity(tint::HOVER), radius::INNER)
            .cursor_pointer()
            .key_nav()
            .tooltip(tip(tr("Schließen")))
            .on_click(cx.listener(|p, _, _, cx| {
                p.report = None;
                cx.notify();
            }))
            .child(icon("x", iconsize::S, t.secondary));
        Some(
            div()
                .id("moodle-report")
                .flex_none()
                .mx(px(space::XL))
                .mb(px(space::M))
                .px(px(space::M))
                .py(px(space::S))
                .rounded(px(radius::CONTROL))
                .bg(t.ink.opacity(tint::QUIET_BOX))
                .flex()
                .items_start()
                .gap(px(space::S))
                .text_size(px(font::CALLOUT))
                .child(
                    div()
                        .id("moodle-report-lines")
                        .flex_1()
                        .min_w_0()
                        .max_h(px(metrics::REPORT_MAX))
                        .overflow_y_scrollbar()
                        .flex()
                        .flex_col()
                        .gap(px(space::XS))
                        .child(div().flex().items_center().gap(px(space::XS)).font_weight(FontWeight::SEMIBOLD).text_color(t.primary).child(report.title.clone()).child(div().font_weight(FontWeight::NORMAL).text_color(t.tertiary).child(stamp)))
                        .children(rows),
                )
                .children(action)
                .child(close)
                .into_any_element(),
        )
    }

    fn rebuild(&mut self) {
        self.generation = record::generation();
        let Some(listing) = self.listing.clone() else {
            self.rows = Arc::new(Vec::new());
            return;
        };
        let inbox: Vec<PathBuf> = self.inbox.iter().flat_map(|i| [i.clone(), dunce::canonicalize(i).unwrap_or_else(|_| i.clone())]).collect();
        let opened = self.opened;
        let mut states = Vec::with_capacity(listing.files.len());
        record::with(|r| {
            for (f, key) in listing.files.iter().zip(self.keys.iter()) {
                if let Some(path) = self.arrived.get(key) {
                    states.push((State::Done, Some(SharedString::from(place_label(path, &inbox)))));
                    continue;
                }
                let state = match r.seen(key, f, self.present.contains(key)) {
                    Seen::New => (State::New, None),
                    Seen::Newer => (State::Newer, None),
                    Seen::Got => match r.files.get(key.as_ref()) {
                        Some(g) if g.at >= opened && !g.hidden && !g.path.as_os_str().is_empty() => (State::Done, Some(SharedString::from(place_label(&g.path, &inbox)))),
                        _ => (State::Got, None),
                    },
                };
                states.push(state);
            }
        });
        let (mut waiting, mut waiting_bytes, mut unmapped, mut got, mut done) = (0, 0, 0, 0, 0);
        let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
        for (i, (state, _)) in states.iter().enumerate() {
            match state {
                State::New | State::Newer => {
                    waiting += 1;
                    waiting_bytes += listing.files[i].size;
                    if self.targets.get(&listing.files[i].course).and_then(|t| t.folder.as_ref()).is_none() {
                        unmapped += 1;
                    }
                }
                State::Got => got += 1,
                State::Done => done += 1,
            }
            if *state != State::Got || self.show_got {
                groups.entry(listing.files[i].course).or_default().push(i);
            }
        }
        let names: HashMap<i64, &str> = listing.courses.iter().map(|c| (c.id, c.name.as_str())).collect();
        let folded = prefs::with(|p| p.moodle_folded.clone());
        let mut ordered: Vec<(i64, Vec<usize>)> = groups.into_iter().collect();
        for (_, files) in &mut ordered {
            files.sort_by(|a, b| listing.files[*b].modified.cmp(&listing.files[*a].modified).then(a.cmp(b)));
        }
        ordered.sort_by_key(|(course, files)| (std::cmp::Reverse(files.first().map_or(0, |i| listing.files[*i].modified)), *course));
        let mut rows = Vec::new();
        for (course, files) in ordered {
            let target = self.targets.get(&course);
            let course_name = names.get(&course).filter(|n| !n.trim().is_empty()).map_or_else(|| trf("Kurs %@", &[&course.to_string()]), |n| (*n).to_string());
            let open = !folded.get(&course.to_string()).copied().unwrap_or(false);
            let count = files.iter().filter(|i| matches!(states[**i].0, State::New | State::Newer)).count();
            rows.push(Row::Course { course, title: course_name.into(), module: target.map(|t| (t.title.clone(), t.color.clone())), open, waiting: count });
            if open {
                let capped = files.len() > CAP_OVER && !self.expanded.contains(&course);
                let shown = if capped { CAP_SHOW } else { files.len() };
                for &i in &files[..shown] {
                    let f = &listing.files[i];
                    let (state, place) = states[i].clone();
                    let age = ago(f.modified);
                    let meta = if age.is_empty() { size_label(f.size) } else { format!("{} · {age}", size_label(f.size)) };
                    rows.push(Row::File { key: self.keys[i].clone(), index: i, name: f.name.clone().into(), meta: meta.into(), state, place, course });
                }
                if capped {
                    rows.push(Row::Rest { course, count: files.len() - shown });
                }
            }
        }
        self.waiting = waiting;
        self.waiting_bytes = waiting_bytes;
        self.unmapped = unmapped;
        self.got = got;
        self.done = done;
        let alive: HashSet<&Arc<str>> = rows.iter().filter_map(Row::waiting_key).collect();
        self.marked.retain(|k| alive.contains(k));
        self.rows = Arc::new(rows);
    }

    fn waiting_keys(&self, course: Option<i64>) -> Vec<Arc<str>> {
        let Some(listing) = &self.listing else { return Vec::new() };
        let mut keys: Vec<(i64, Arc<str>)> = record::with(|r| {
            listing.files.iter().zip(self.keys.iter()).filter(|(f, k)| course.is_none_or(|c| f.course == c) && matches!(r.seen(k, f, self.present.contains(*k)), Seen::New | Seen::Newer)).map(|(f, k)| (f.modified, k.clone())).collect()
        });
        keys.sort_by_key(|(m, _)| std::cmp::Reverse(*m));
        keys.into_iter().map(|(_, k)| k).collect()
    }

    /// Loads every new file, or the selection when several rows are marked.
    pub fn load_all_new(&mut self, cx: &mut Context<Self>) {
        let keys = if self.marked.is_empty() { self.waiting_keys(None) } else { self.marked.iter().cloned().collect() };
        self.load(keys, Self::sort_default(), false, cx);
    }

    fn sort_default() -> bool {
        prefs::with(|p| p.moodle_sort)
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        if self.setup.busy {
            return;
        }
        let address = self.setup.address.read(cx).value().to_string();
        let site = match Site::parse(&address) {
            Ok(s) => s,
            Err(e) => {
                self.setup.error = Some(e.message());
                cx.notify();
                return;
            }
        };
        let with_key = self.setup.with_key;
        let user = self.setup.user.read(cx).value().trim().to_string();
        let password = self.setup.password.read(cx).value().to_string();
        let pasted = self.setup.key.read(cx).value().trim().to_string();
        if with_key && pasted.is_empty() {
            self.setup.error = Some(tr("Füge den Schlüssel aus Moodle ein."));
            cx.notify();
            return;
        }
        if !with_key && (user.is_empty() || password.is_empty()) {
            self.setup.error = Some(tr("Gib Benutzername und Passwort ein."));
            cx.notify();
            return;
        }
        self.setup.busy = true;
        self.setup.error = None;
        let task = cx.background_spawn(async move {
            let token = if with_key { pasted } else { moodle::login(&site, &user, &password)? };
            let info = Client::new(site.clone(), token.clone()).site_info()?;
            let account = Account { site: site.address(), token, sitename: info.sitename, user: info.user };
            account::save(&account).map_err(|e| Error::File(e.to_string()))?;
            Ok::<_, Error>(account)
        });
        cx.spawn(async move |page, cx| {
            let result = task.await;
            match page.update(cx, |p, cx| {
                p.setup.busy = false;
                match result {
                    Ok(account) => {
                        p.account = Some(account);
                        p.setup.clear = true;
                        p.setup.focus_page = true;
                        p.setup.rejected = false;
                        p.setup.attention = false;
                        p.problem = None;
                        p.report = None;
                        p.listing = None;
                        p.update_targets(cx);
                        p.rebuild();
                        p.start(cx);
                        super::moodle_tasks::check(true, cx);
                    }
                    Err(e) => {
                        p.setup.rejected |= matches!(e, Error::WrongLogin | Error::KeyInvalid | Error::Blocked);
                        p.setup.attention = matches!(e, Error::Offline | Error::Access(_));
                        let asked = matches!(e, Error::Access(_)) && super::moodle_access::waiting_saved();
                        p.setup.error = (!asked).then(|| if with_key && e == Error::KeyInvalid { tr("Dieser Schlüssel passt nicht. Kopiere ihn noch einmal aus Moodle.") } else { e.message() });
                    }
                }
                cx.notify();
            }) {
                Ok(()) | Err(_) => {}
            }
        })
        .detach();
        cx.notify();
    }

    /// Forgets the key and the fetched list; downloaded files stay.
    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        if let Some(b) = &self.bulk {
            b.cancel.store(true, Ordering::Relaxed);
        }
        self.cancel_refresh.store(true, Ordering::Relaxed);
        self.updating = None;
        self.report = None;
        let _ = account::forget();
        self.account = None;
        self.listing = None;
        self.problem = None;
        self.submit = None;
        self.news = None;
        super::moodle_tasks::signed_out(cx);
        self.failed.clear();
        self.confirm = None;
        self.marked.clear();
        self.selected = None;
        self.rebuild();
        act(cx, |l| l.notify(tr("Abgemeldet. Deine geladenen Dateien bleiben."), "log-out", None, None));
        cx.notify();
    }

    fn sign_in_again(&mut self, cx: &mut Context<Self>) {
        self.setup.prefill = self.account.as_ref().map(|a| a.site.clone());
        self.setup.guessed = false;
        self.setup.error = None;
        let _ = account::forget();
        self.account = None;
        self.problem = None;
        cx.notify();
    }

    /// Opens the Moodle site, or `url` on it, in the browser.
    pub fn open_in_browser(&self, url: Option<String>) {
        if let Some(url) = url.or_else(|| self.site().map(|s| s.address())) {
            library::open_path(url);
        }
    }

    fn load(&mut self, keys: Vec<Arc<str>>, sort: bool, confirmed: bool, cx: &mut Context<Self>) {
        self.fetch(keys, sort, confirmed, false, cx);
    }

    fn fetch(&mut self, keys: Vec<Arc<str>>, sort: bool, confirmed: bool, again: bool, cx: &mut Context<Self>) {
        if self.bulk.is_some() || keys.is_empty() {
            return;
        }
        let (Some(account), Some(listing), Some(site)) = (self.account.clone(), self.listing.clone(), self.site()) else { return };
        let Some(inbox) = self.inbox.clone() else { return };
        let mut jobs = Vec::new();
        let mut unmapped = false;
        record::with(|r| {
            for key in &keys {
                let Some(file) = self.index.get(key).and_then(|i| listing.files.get(*i)).cloned() else { continue };
                let seen = r.seen(key, &file, self.present.contains(key));
                if !again && seen == Seen::Got {
                    continue;
                }
                let newer = seen == Seen::Newer;
                let folder = match self.targets.get(&file.course).and_then(|t| t.folder.clone()) {
                    Some(f) if sort => f,
                    _ => {
                        unmapped |= sort;
                        inbox.clone()
                    }
                };
                let name = if newer { moodle::version_name(&file.name, file.modified) } else { file.name.clone() };
                jobs.push((key.clone(), file, folder, name));
            }
        });
        if jobs.is_empty() {
            self.confirm = None;
            cx.notify();
            return;
        }
        let bytes: u64 = jobs.iter().map(|j| j.1.size).sum();
        if !confirmed && (jobs.len() > DIRECT_FILES || bytes > DIRECT_BYTES) {
            self.confirm = Some((jobs.iter().map(|j| j.0.clone()).collect(), sort, again));
            cx.notify();
            return;
        }
        self.confirm = None;
        self.failed.retain(|k| !keys.contains(k));
        let bulk = Bulk { total: jobs.len(), bytes, done: Arc::new(AtomicUsize::new(0)), loaded: Arc::new(AtomicU64::new(0)), cancel: Arc::new(AtomicBool::new(false)), arrived: Arc::new(Mutex::new(Vec::new())) };
        let (done, loaded, cancel, arrived) = (bulk.done.clone(), bulk.loaded.clone(), bulk.cancel.clone(), bulk.arrived.clone());
        self.bulk = Some(bulk);
        let task = cx.background_spawn(async move {
            let client = Client::new(site, account.token);
            let folders: BTreeSet<PathBuf> = jobs.iter().map(|j| j.2.clone()).collect();
            folders.iter().for_each(|f| moodle::sweep_parts(f));
            let mut results = Vec::new();
            for (key, file, folder, name) in jobs {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let before = loaded.load(Ordering::Relaxed);
                let result = std::fs::create_dir_all(&folder).map_err(|e| Error::File(e.to_string())).and_then(|_| client.download(&file, &folder, &name, &cancel, |n| loaded.store(before + n, Ordering::Relaxed)));
                loaded.store(before + file.size, Ordering::Relaxed);
                done.fetch_add(1, Ordering::Relaxed);
                let stop = matches!(result, Err(Error::KeyInvalid | Error::Cancelled));
                if let Ok(path) = &result {
                    arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key.clone(), path.clone()));
                }
                results.push((key, file, result));
                if stop {
                    break;
                }
            }
            results
        });
        cx.spawn(async move |page, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let running = page.update(cx, |p, cx| {
                    let fresh: Vec<(Arc<str>, PathBuf)> = p.bulk.as_ref().map(|b| std::mem::take(&mut *b.arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner))).unwrap_or_default();
                    if !fresh.is_empty() {
                        p.arrived.extend(fresh);
                        p.rebuild();
                    }
                    cx.notify();
                    p.bulk.is_some()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        let inbox_now = Some(inbox);
        cx.spawn(async move |page, cx| {
            let results = task.await;
            cx.update(|cx| {
                let (failed, problem) = commit_downloads(results, unmapped, inbox_now, cx);
                if let Some(page) = page.upgrade() {
                    page.update(cx, |p, cx| p.finish(failed, problem, cx));
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn finish(&mut self, failed: Vec<Arc<str>>, problem: Option<Error>, cx: &mut Context<Self>) {
        self.bulk = None;
        self.arrived.clear();
        self.marked.clear();
        self.failed.extend(failed);
        if problem.is_some() {
            self.problem = problem;
        }
        self.rebuild();
        cx.notify();
    }

    fn set_folded(&mut self, course: i64, open: bool, cx: &mut Context<Self>) {
        prefs::update(|p| {
            if open {
                p.moodle_folded.remove(&course.to_string());
            } else {
                p.moodle_folded.insert(course.to_string(), !open);
            }
        });
        self.rebuild();
        cx.notify();
    }

    fn assign(&mut self, course: i64, module: String, cx: &mut Context<Self>) {
        let Some(site) = self.site() else { return };
        let address = moodle::course_url(&site, course);
        state::set_edited_field(&format!("moodle-map-{course}"));
        state::edit_config(cx, |config| {
            if !config.modules.iter().any(|m| m.id == module) {
                return;
            }
            for m in &mut config.modules {
                m.links.retain(|link| moodle::course_in(link, &site) != Some(course));
            }
            if let Some(m) = config.modules.iter_mut().find(|m| m.id == module) {
                let first = m.links.is_empty();
                m.links.push(crate::core::model::ModuleLink { title: "Moodle".into(), address, upload: first, ..Default::default() });
            }
        });
        cx.notify();
    }

    fn unassign(&mut self, course: i64, cx: &mut Context<Self>) {
        let Some(site) = self.site() else { return };
        state::set_edited_field(&format!("moodle-map-{course}"));
        state::edit_config(cx, |config| {
            for m in &mut config.modules {
                m.links.retain(|link| moodle::course_in(link, &site) != Some(course));
            }
        });
        cx.notify();
    }

    fn map_menu(mut menu: PopupMenu, modules: &[(String, String)], me: &Entity<Self>, course: i64, mapped: bool) -> PopupMenu {
        menu = menu.label(if mapped { tr("Anderes Modul") } else { tr("Kurs einem Modul zuordnen") });
        for (id, name) in modules {
            let (e, id) = (me.clone(), id.clone());
            menu = menu.item(PopupMenuItem::new(name.clone()).icon(menu_icon("link")).on_click(move |_, _, cx| {
                let id = id.clone();
                e.update(cx, |p, cx| p.assign(course, id, cx));
            }));
        }
        if mapped {
            let e = me.clone();
            menu = menu.separator().item(PopupMenuItem::new(tr("Zuordnung aufheben")).icon(menu_icon("unlink")).on_click(move |_, _, cx| e.update(cx, |p, cx| p.unassign(course, cx))));
        }
        menu
    }

    fn expand(&mut self, course: i64, cx: &mut Context<Self>) {
        let at = self.rows.iter().position(|r| matches!(r, Row::Rest { course: c, .. } if *c == course));
        self.expanded.insert(course);
        self.rebuild();
        if let Some(Row::File { key, .. }) = at.and_then(|i| self.rows.get(i)) {
            self.selected = Some(RowKey::File(key.clone()));
        }
        cx.notify();
    }

    fn toggle_mark(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(Row::File { key, state: State::New | State::Newer, .. }) = self.rows.get(i).cloned() else { return };
        if !self.marked.remove(&key) {
            self.marked.insert(key.clone());
        }
        self.anchor = Some(i);
        self.selected = Some(RowKey::File(key));
        cx.notify();
    }

    fn clear_marks(&mut self, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn set_sort(sort: bool, me: &Entity<Self>, cx: &mut App) {
        me.update(cx, |p, cx| p.set_place(sort, cx));
    }

    /// Chooses where new files go: the Inbox, or straight into the folders of their modules.
    pub fn set_place(&mut self, sort: bool, cx: &mut Context<Self>) {
        prefs::update(|p| p.moodle_sort = sort);
        self.rebuild();
        cx.notify();
    }

    fn access_card(&mut self, t: &Theme, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        Some(super::moodle_access::entry(self.setup.address.read(cx).value().to_string(), self.setup.attention && !moodle::access::is_saved(), t).into_any_element())
    }

    fn access_menu(menu: PopupMenu, _me: &Entity<Self>) -> PopupMenu {
        menu.item(PopupMenuItem::new(if moodle::access::is_saved() { tr("Uni-Netz-Zugang…") } else { tr("Über das Uni-Netz verbinden…") }).icon(menu_icon("shield-check")).on_click(|_, window, cx| super::moodle_access::open(None, window, cx)))
    }

    fn primary(&mut self, key: Arc<str>, other: bool, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter().find(|r| matches!(r, Row::File { key: k, .. } if *k == key)).cloned() else { return };
        let Row::File { state, .. } = row else { return };
        match state {
            State::New | State::Newer => {
                let sort = Self::sort_default() != other;
                let keys = if self.marked.len() > 1 && self.marked.contains(&key) { self.marked.iter().cloned().collect() } else { vec![key] };
                self.load(keys, sort, false, cx);
            }
            State::Done | State::Got => {
                if let Some(path) = self.saved_path(&key) {
                    if other {
                        library::reveal(&path);
                    } else {
                        act(cx, |l| l.open_file(&path));
                    }
                } else {
                    act(cx, |l| l.notify(tr("Die Datei liegt nicht mehr dort, wo sie geladen wurde."), "file-question", None, None));
                }
            }
        }
    }

    fn saved_path(&self, key: &Arc<str>) -> Option<PathBuf> {
        self.arrived.get(key).cloned().or_else(|| record::with(|r| r.files.get(key.as_ref()).map(|g| g.path.clone()))).filter(|p| p.exists())
    }

    fn row_index(&self, key: &RowKey) -> Option<usize> {
        self.rows.iter().position(|r| r.key().as_ref() == Some(key))
    }

    fn select_at(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(key) = self.rows.get(i).and_then(Row::key) {
            self.selected = Some(key);
            self.scroll.scroll_to_item(i, ScrollStrategy::Center);
            cx.notify();
        }
    }

    fn click(&mut self, i: usize, modifiers: Modifiers, cx: &mut Context<Self>) {
        let Some(Row::File { key, .. }) = self.rows.get(i).cloned() else { return };
        if modifiers.platform || modifiers.control {
            if !self.marked.remove(&key) {
                if self.marked.is_empty()
                    && let Some(RowKey::File(k)) = &self.selected
                    && self.rows.iter().filter_map(Row::waiting_key).any(|w| w == k)
                {
                    self.marked.insert(k.clone());
                }
                if self.rows.get(i).and_then(Row::waiting_key).is_some() {
                    self.marked.insert(key.clone());
                }
            }
            self.anchor = Some(i);
        } else if modifiers.shift {
            let from = self.anchor.or_else(|| self.selected.as_ref().and_then(|k| self.row_index(k))).unwrap_or(i).min(self.rows.len().saturating_sub(1));
            let (a, b) = (from.min(i), from.max(i));
            self.marked = self.rows.get(a..=b).unwrap_or_default().iter().filter_map(Row::waiting_key).cloned().collect();
        } else {
            self.marked.clear();
            self.anchor = Some(i);
        }
        self.selected = Some(RowKey::File(key));
        cx.notify();
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.contains_focused(window, cx) || self.account.is_none() || self.part_shown() != Part::Files {
            return;
        }
        let key = e.keystroke.key.as_str();
        let m = &e.keystroke.modifiers;
        if (m.platform || m.control) && key == "a" {
            self.marked = self.rows.iter().filter_map(Row::waiting_key).cloned().collect();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if m.platform || m.control || m.alt {
            return;
        }
        if key == "enter"
            && let Some((keys, sort, again)) = self.confirm.clone()
        {
            self.fetch(keys, sort, true, again, cx);
            cx.stop_propagation();
            return;
        }
        let current = self.selected.as_ref().and_then(|k| self.row_index(k));
        let last = self.rows.len().saturating_sub(1);
        let step = |i: usize, down: bool, by: usize| if down { (i + by).min(last) } else { i.saturating_sub(by) };
        match key {
            "down" | "up" | "pagedown" | "pageup" | "home" | "end" => {
                let target = match key {
                    "home" => 0,
                    "end" => last,
                    "pagedown" | "pageup" => current.map_or(0, |i| step(i, key == "pagedown", 10)),
                    _ => current.map_or(0, |i| step(i, key == "down", 1)),
                };
                if m.shift {
                    let from = self.anchor.or(current).unwrap_or(target).min(last);
                    self.anchor = Some(from);
                    let (a, b) = (from.min(target), from.max(target));
                    self.marked = self.rows.get(a..=b).unwrap_or_default().iter().filter_map(Row::waiting_key).cloned().collect();
                } else {
                    self.anchor = Some(target);
                }
                self.select_at(target, cx);
            }
            "space" => match current.and_then(|i| self.rows.get(i).cloned()) {
                Some(Row::File { key, state: State::New | State::Newer, .. }) => {
                    if !self.marked.remove(&key) {
                        self.marked.insert(key);
                    }
                    self.anchor = current;
                    cx.notify();
                }
                Some(Row::Course { course, open, .. }) => self.set_folded(course, !open, cx),
                Some(Row::Rest { course, .. }) => self.expand(course, cx),
                Some(Row::File { .. }) | None => return,
            },
            "enter" => match current.and_then(|i| self.rows.get(i).cloned()) {
                Some(Row::File { key, .. }) => self.primary(key, m.shift, cx),
                Some(Row::Course { course, .. }) if m.shift => {
                    let keys = self.waiting_keys(Some(course));
                    self.load(keys, Self::sort_default(), false, cx);
                }
                Some(Row::Course { course, open, .. }) => self.set_folded(course, !open, cx),
                Some(Row::Rest { course, .. }) => self.expand(course, cx),
                None => return,
            },
            "left" | "right" => {
                let open = key == "right";
                let Some(course) = current.and_then(|i| self.rows.get(i)).map(Row::course) else { return };
                self.selected = Some(RowKey::Course(course));
                self.set_folded(course, open, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.account.is_none() || (self.marked.is_empty() && self.confirm.is_none() && self.selected.is_none()) {
            cx.propagate();
            return;
        }
        if self.confirm.take().is_none() && self.marked.is_empty() {
            self.selected = None;
        }
        self.marked.clear();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Shows or hides the files that were already downloaded.
    pub fn toggle_got(&mut self, cx: &mut Context<Self>) {
        self.show_got = !self.show_got;
        self.rebuild();
        cx.notify();
    }

    fn setup_card(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(address) = self.setup.prefill.take() {
            self.setup.address.update(cx, |s, cx| s.set_value(address, window, cx));
        }
        let access = self.access_card(t, window, cx);
        let s = &self.setup;
        let field = |label: String, input: &Entity<InputState>, hint: Option<String>| {
            div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(label)).child(Input::new(input)).children(hint.map(|h| caption(h, t)))
        };
        let address_hint = s.guessed.then(|| tr("Aus deinem Moodle-Kalender übernommen"));
        let keys_page = Site::parse(&s.address.read(cx).value()).ok().map(|site| site.keys_page());
        let step = |n: &'static str, body: AnyElement| {
            div()
                .flex()
                .items_start()
                .gap(px(space::S))
                .child(div().flex_none().size(px(iconsize::L)).rounded_full().bg(t.ink.opacity(tint::HOVER)).flex().items_center().justify_center().text_size(px(font::CAPTION)).font_weight(FontWeight::SEMIBOLD).text_color(t.secondary).child(n))
                .child(div().flex_1().min_w_0().min_h(px(iconsize::L)).flex().flex_col().justify_center().gap(px(space::XS)).child(body))
        };
        let open_keys = Button::new("moodle-keys-page").small().label(tr("Schlüssel-Seite öffnen")).disabled(keys_page.is_none()).tooltip(if keys_page.is_none() { tr("Gib zuerst die Moodle-Adresse ein") } else { tr("Oder in Moodle: Profilbild → Einstellungen → Sicherheitsschlüssel") }).on_click(move |_, _, _| {
            if let Some(url) = &keys_page {
                library::open_path(url);
            }
        });
        let steps = div()
            .flex()
            .flex_col()
            .gap(px(space::M))
            .p(px(space::M))
            .rounded(px(radius::CONTROL))
            .bg(t.ink.opacity(tint::CANVAS))
            .text_size(px(font::CALLOUT))
            .child(step("1", div().flex().flex_col().items_start().gap(px(space::XS)).child(open_keys).into_any_element()))
            .child(step("2", div().child(tr("Schlüssel bei „Moodle mobile web service“ kopieren")).into_any_element()))
            .child(step("3", div().child(tr("Unten einfügen")).into_any_element()));
        let fields = if s.with_key {
            div().flex().flex_col().gap(px(space::M)).child(field(tr("Moodle-Adresse"), &s.address, address_hint)).child(steps).child(field(tr("Schlüssel"), &s.key, None))
        } else {
            div().flex().flex_col().gap(px(space::M)).child(field(tr("Moodle-Adresse"), &s.address, address_hint)).child(field(tr("Benutzername"), &s.user, None)).child(field(tr("Passwort"), &s.password, None))
        };
        let toggle = cx.listener(|p, _, _, cx| {
            p.setup.with_key = !p.setup.with_key;
            p.setup.error = None;
            p.focus_field = true;
            cx.notify();
        });
        let switch = if s.with_key {
            div().flex().text_size(px(font::CALLOUT)).child(link_button("moodle-switch", tr("Mit Passwort anmelden"), t).on_click(toggle))
        } else {
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x(px(space::XS))
                .text_size(px(font::CALLOUT))
                .child(div().text_color(if s.rejected { t.primary } else { t.secondary }).when(s.rejected, |d| d.font_weight(FontWeight::MEDIUM)).child(tr("Anmeldung über eine Seite der Uni?")))
                .child(link_button("moodle-switch", tr("Mit Schlüssel anmelden"), t).when(s.rejected, |d| d.font_weight(FontWeight::MEDIUM)).on_click(toggle))
        };
        let (privacy, privacy_tip) = if s.with_key { (tr("Nur der Schlüssel wird gespeichert"), tr("Schrumbi merkt sich nur diesen Schlüssel.")) } else { (tr("Passwort wird nicht gespeichert"), tr("Dein Passwort geht nur an dein Moodle und wird nicht gespeichert.")) };
        let card = div()
            .w(px(metrics::CARD))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(space::L))
            .p(px(space::XL))
            .rounded(px(radius::CARD))
            .bg(t.secondary_bg)
            .border_1()
            .border_color(t.separator.opacity(0.6))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .child(div().flex().items_center().gap(px(space::S)).child(icon("cloud-download", iconsize::L, t.accent)).child(div().text_size(px(font::TITLE2)).font_weight(FontWeight::BOLD).child(tr("Dateien aus Moodle holen"))))
                    .child(div().text_color(t.secondary).child(tr("Neue Folien und Übungsblätter kommen in deine Ordner."))),
            )
            .child(fields)
            .children(s.error.clone().map(|e| div().flex().items_start().gap(px(space::S)).text_size(px(font::CALLOUT)).child(icon("info", iconsize::S, t.secondary)).child(div().flex_1().min_w_0().child(e))))
            .child(div().flex().child(Button::new("moodle-sign-in").primary().label(tr("Anmelden")).loading(s.busy).disabled(s.busy).on_click(cx.listener(|p, _, _, cx| p.sign_in(cx)))))
            .child(switch)
            .child(div().id("moodle-privacy").flex().items_start().gap(px(space::S)).tooltip(tip(privacy_tip)).child(icon("lock", iconsize::XS, t.tertiary).mt(px(space::XXS))).child(caption(privacy, t).flex_1().min_w_0()))
            .children(access);
        div().id("moodle-setup").size_full().overflow_y_scrollbar().flex().flex_col().items_center().py(px(space::XXL)).px(px(space::L)).child(card).into_any_element()
    }

    fn place_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let sort = Self::sort_default();
        let me = cx.entity();
        let label = if sort { tr("die Ordner ihrer Module") } else { tr("die Inbox") };
        Button::new("moodle-place").ghost().small().label(label).dropdown_caret(true).tooltip(tr("Wohin neue Dateien kommen")).dropdown_menu(move |menu: PopupMenu, _, _| {
            let (a, b) = (me.clone(), me.clone());
            menu.item(PopupMenuItem::new(tr("In die Inbox")).checked(!sort).on_click(move |_, _, cx| Self::set_sort(false, &a, cx)))
                .item(PopupMenuItem::new(tr("Gleich in die Ordner der Module")).checked(sort).on_click(move |_, _, cx| Self::set_sort(true, &b, cx)))
                .separator()
                .label(tr("Kurse ohne Modul kommen in die Inbox"))
        })
    }

    fn marked_bytes(&self) -> u64 {
        let Some(listing) = &self.listing else { return 0 };
        self.marked.iter().filter_map(|k| self.index.get(k)).filter_map(|i| listing.files.get(*i)).map(|f| f.size).sum()
    }

    fn header(&self, t: &Theme, quiet: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let selection = self.marked.len();
        let sort = Self::sort_default();
        let me = cx.entity();
        let busy = self.bulk.is_some();
        let quiet = quiet && !busy;
        let menu = Button::new("moodle-more").ghost().small().icon(menu_icon("ellipsis")).tooltip(tr("Mehr")).dropdown_menu(move |menu: PopupMenu, _, _| {
            let (a, b, c) = (me.clone(), me.clone(), me.clone());
            let menu = menu
                .item(PopupMenuItem::new(tr("Aktualisieren")).icon(menu_icon("refresh-cw")).disabled(busy).on_click(move |_, _, cx| a.update(cx, Self::refresh_all)))
                .item(PopupMenuItem::new(tr("In Moodle öffnen")).icon(menu_icon("globe")).on_click(move |_, _, cx| b.read(cx).open_in_browser(None)))
                .separator();
            let d = c.clone();
            let on = super::moodle_tasks::enabled();
            let menu = menu.item(PopupMenuItem::new(if on { tr("Abgaben ausschalten") } else { tr("Abgaben einschalten") }).icon(menu_icon("file-up")).on_click(move |_, _, cx| d.update(cx, |p, cx| p.set_tasks(!on, cx)))).separator();
            Self::access_menu(menu, &c).item(PopupMenuItem::new(tr("Abmelden")).icon(menu_icon("log-out")).on_click(move |_, _, cx| c.update(cx, Self::sign_out)))
        });
        let updating = self.updating.is_some();
        let update = Button::new("moodle-refresh-all")
            .small()
            .icon(menu_icon("refresh-cw"))
            .label(tr("Aktualisieren"))
            .loading(updating)
            .disabled(updating || busy)
            .tooltip(format!("{}{}", tr("Moodle aktualisieren"), ShortcutAction::Refresh.hint()))
            .on_click(cx.listener(|p, _, _, cx| p.refresh_all(cx)));
        let report = self.report_card(t, cx);
        if self.part_shown() != Part::Files {
            let title = div().flex_1().min_w_0().text_size(px(font::TITLE)).font_weight(FontWeight::BOLD).child(tr("Moodle"));
            let row = div().flex().items_center().gap(px(space::S)).child(title).child(self.segments(t, window, cx)).child(update).child(menu);
            let head = div().flex_none().px(px(space::XL)).pt(px(space::XL)).pb(px(space::M)).child(row);
            return div().flex_none().flex().flex_col().child(head).children(report).into_any_element();
        }
        let line = |d: Div| d.flex().flex_wrap().items_center().gap_x(px(space::XS)).min_h(px(control::S)).text_size(px(font::CALLOUT)).text_color(t.secondary);
        let goes = |n: usize| if n == 1 { tr("kommt in") } else { tr("kommen in") };
        let problem = self.problem.as_ref().filter(|e| !e.needs_login() && !matches!(e, Error::Blocked) && self.listing.is_some());
        let problem_text = |e: &Error| {
            if matches!(e, Error::Offline) {
                let at = self.listing.as_ref().map(|l| l.fetched).unwrap_or_default();
                let stamp = (at > 0).then(|| chrono::DateTime::from_timestamp(at, 0)).flatten().map(|d| d.with_timezone(&chrono::Local)).map(|d| if d.date_naive() == chrono::Local::now().date_naive() { d.format("%H:%M").to_string() } else { d.format("%d.%m. %H:%M").to_string() });
                match stamp {
                    Some(stamp) => trf("Moodle ist gerade nicht erreichbar · Liste von %@", &[&stamp]),
                    None => tr("Moodle ist gerade nicht erreichbar"),
                }
            } else {
                e.message()
            }
        };
        let loading = self.loading;
        let retry = move |cx: &mut Context<Self>| Button::new("moodle-retry").small().label(tr("Erneut versuchen")).loading(loading).on_click(cx.listener(|p, _, _, cx| p.refresh_all(cx)));
        let mut extra = None;
        let (subline, mut actions): (Div, Vec<AnyElement>) = if quiet {
            (line(div()), Vec::new())
        } else if let Some(b) = &self.bulk {
            let done = b.done.load(Ordering::Relaxed).min(b.total);
            let loaded = b.loaded.load(Ordering::Relaxed).min(b.bytes);
            let value = if b.bytes > 0 { loaded as f32 / b.bytes as f32 } else { done as f32 / b.total.max(1) as f32 };
            let cancel = Button::new("moodle-cancel").small().label(tr("Abbrechen")).on_click(cx.listener(|p, _, _, cx| {
                if let Some(b) = &p.bulk {
                    b.cancel.store(true, Ordering::Relaxed);
                }
                cx.notify();
            }));
            (
                line(div()).gap_x(px(space::M)).child(div().w(px(metrics::PROGRESS)).child(progress_bar(value, t.accent, t))).child(div().font_features(tabular()).child(trf("%@ von %@ · %@ von %@", &[&done.to_string(), &b.total.to_string(), &size_label(loaded), &size_label(b.bytes)]))),
                vec![cancel.into_any_element()],
            )
        } else if let Some((keys, sort, again)) = self.confirm.clone() {
            let picked: Vec<&RemoteFile> = keys.iter().filter_map(|k| self.index.get(k)).filter_map(|i| self.listing.as_ref().and_then(|l| l.files.get(*i))).collect();
            let bytes: u64 = picked.iter().map(|f| f.size).sum();
            let courses: HashSet<i64> = picked.iter().map(|f| f.course).collect();
            let args = [keys.len().to_string(), courses.len().to_string(), size_label(bytes)];
            let to_inbox = picked.iter().filter(|f| self.targets.get(&f.course).and_then(|t| t.folder.as_ref()).is_none()).count();
            let sort_words = sort && to_inbox < picked.len();
            let question = match (courses.len() == 1, sort_words) {
                _ if sort_words && to_inbox > 0 => trf("%@ Dateien (%@) laden? %@ kommen in die Ordner ihrer Module, %@ in die Inbox.", &[&args[0], &args[2], &(picked.len() - to_inbox).to_string(), &to_inbox.to_string()]),
                _ if keys.len() == 1 && sort_words => trf("1 Datei (%@) in den Ordner ihres Moduls laden?", &[&args[2]]),
                _ if keys.len() == 1 => trf("1 Datei (%@) in die Inbox laden?", &[&args[2]]),
                (true, false) => trf("%@ Dateien aus einem Kurs (%@) in die Inbox laden?", &[&args[0], &args[2]]),
                (true, true) => trf("%@ Dateien aus einem Kurs (%@) in die Ordner ihrer Module laden?", &[&args[0], &args[2]]),
                (false, false) => trf("%@ Dateien aus %@ Kursen (%@) in die Inbox laden?", &[&args[0], &args[1], &args[2]]),
                (false, true) => trf("%@ Dateien aus %@ Kursen (%@) in die Ordner ihrer Module laden?", &[&args[0], &args[1], &args[2]]),
            };
            let yes = Button::new("moodle-confirm").primary().small().label(tr("Laden")).on_click(cx.listener(move |p, _, _, cx| p.fetch(keys.clone(), sort, true, again, cx)));
            let no = Button::new("moodle-confirm-no").small().label(tr("Abbrechen")).on_click(cx.listener(|p, _, _, cx| {
                p.confirm = None;
                cx.notify();
            }));
            (line(div()).text_color(t.primary).child(question), vec![yes.into_any_element(), no.into_any_element()])
        } else if let Some(e) = problem.filter(|_| selection == 0 && self.waiting == 0) {
            (line(div()).child(icon("cloud-off", iconsize::S, t.secondary)).child(div().min_w_0().child(problem_text(e))), vec![retry(cx).into_any_element()])
        } else if selection > 0 {
            extra = problem;
            let load = Button::new("moodle-load-all").primary().small().icon(menu_icon("cloud-download")).label(trf("%@ ausgewählte laden", &[&selection.to_string()])).on_click(cx.listener(|p, _, _, cx| p.load_all_new(cx)));
            let clear = Button::new("moodle-clear").ghost().small().label(tr("Auswahl aufheben")).tooltip(keyed(&tr("Auswahl aufheben"), "esc")).on_click(cx.listener(|p, _, _, cx| p.clear_marks(cx)));
            (
                line(div()).child(trf("%@ ausgewählt", &[&selection.to_string()])).child("·").child(size_label(self.marked_bytes())).child("·").child(goes(selection)).child(self.place_button(cx)),
                vec![load.into_any_element(), clear.into_any_element()],
            )
        } else if self.waiting > 0 {
            extra = problem;
            let count = if self.waiting == 1 { tr("1 neue Datei") } else { trf("%@ neue Dateien", &[&self.waiting.to_string()]) };
            let label = if self.waiting == 1 { tr("1 Datei laden") } else { trf("Alle %@ laden", &[&self.waiting.to_string()]) };
            let load = Button::new("moodle-load-all").primary().small().icon(menu_icon("cloud-download")).label(label).on_click(cx.listener(|p, _, _, cx| p.load_all_new(cx)));
            let rest = (sort && self.unmapped > 0).then(|| div().child(trf("%@ davon in die Inbox", &[&self.unmapped.to_string()])));
            (line(div()).child(count).child("·").child(goes(self.waiting)).child(self.place_button(cx)).children(rest.map(|r| div().flex().gap_x(px(space::XS)).child("·").child(r))), vec![load.into_any_element()])
        } else if self.listing.is_none() {
            (line(div()).child(tr("Sucht nach neuen Dateien …")), Vec::new())
        } else if self.show_got {
            (line(div()).child(tr("Keine neuen Dateien")), Vec::new())
        } else {
            (line(div()), Vec::new())
        };
        let subline = match extra {
            Some(e) => {
                actions.push(retry(cx).ghost().into_any_element());
                subline.child("·").child(icon("cloud-off", iconsize::S, t.secondary)).child(div().min_w_0().child(problem_text(e)))
            }
            None => subline,
        };
        let title = div().flex_1().min_w_0().text_size(px(font::TITLE)).font_weight(FontWeight::BOLD).child(tr("Moodle"));
        let segments = super::moodle_tasks::enabled().then(|| self.segments(t, window, cx));
        let row = div().flex().items_center().gap(px(space::S)).child(title).children(actions).children(segments).child(update).child(menu);
        let head = div().flex_none().flex().flex_col().gap(px(space::XS)).px(px(space::XL)).pt(px(space::XL)).pb(px(space::M)).child(row).child(subline);
        div().flex_none().flex().flex_col().child(head).children(report).into_any_element()
    }

    fn set_tasks(&mut self, on: bool, cx: &mut Context<Self>) {
        super::moodle_tasks::set_enabled(on, cx);
        self.show_part(if on { Part::Tasks } else { Part::Files }, cx);
    }

    fn segments(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let at = match self.part_shown() {
            Part::Files => 0.,
            Part::Tasks => 1.,
            Part::News => 2.,
        };
        let at = super::motion::follow("moodle-segment", at, super::motion::FAST, window, cx);
        let unread = super::moodle_tasks::unread(cx);
        let button = |id: &'static str, label: String, key: ShortcutAction, part: Part, badge: usize, cx: &mut Context<Self>| {
            let on = self.part_shown() == part;
            div()
                .id(id)
                .w(px(metrics::SEGMENT))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(space::XS))
                .rounded(px(radius::INNER))
                .soft(t.ink.opacity(tint::HOVER_ROW), radius::INNER)
                .cursor_pointer()
                .key_nav()
                .tooltip(tip(format!("{label}{}", key.hint())))
                .on_click(cx.listener(move |p, _, _, cx| p.show_part(part, cx)))
                .child(div().text_size(px(font::CAPTION)).font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM }).text_color(if on { t.primary } else { t.secondary }).child(label))
                .when(badge > 0, |d| d.child(div().px(px(space::XS)).min_w(px(iconsize::S)).h(px(iconsize::S)).flex().items_center().justify_center().rounded_full().bg(t.accent).text_size(px(font::CAPTION2)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_accent).child(if badge > 99 { "99+".to_string() } else { badge.to_string() })))
        };
        div()
            .id("moodle-parts")
            .relative()
            .flex()
            .flex_none()
            .h(px(control::M))
            .p(px(space::XXS))
            .rounded(px(radius::CONTROL))
            .bg(t.ink.opacity(tint::HOVER_FIELD))
            .child(div().absolute().top(px(space::XXS)).bottom(px(space::XXS)).left(px(space::XXS + at * metrics::SEGMENT)).w(px(metrics::SEGMENT)).rounded(px(radius::INNER)).bg(t.content).shadow_sm())
            .child(button("moodle-part-files", tr("Dateien"), ShortcutAction::GoMoodle, Part::Files, 0, cx))
            .child(button("moodle-part-tasks", tr("Abgaben"), ShortcutAction::GoMoodleTasks, Part::Tasks, 0, cx))
            .child(button("moodle-part-news", tr("Neues"), ShortcutAction::GoMoodleNews, Part::News, unread, cx))
            .into_any_element()
    }

    fn footer(&self, t: &Theme, empty: bool, cx: &mut Context<Self>) -> AnyElement {
        let sitename = self.listing.as_ref().map(|l| l.sitename.clone()).filter(|s| !s.is_empty()).or_else(|| self.account.as_ref().map(|a| a.sitename.clone())).unwrap_or_default();
        let checked = self.listing.as_ref().map(|l| l.fetched).filter(|f| *f > 0);
        let detail = match (self.loading, checked) {
            (true, _) => tr("Prüft gerade …"),
            (false, Some(at)) => trf("Zuletzt geprüft %@", &[&ago(at)]),
            (false, None) => String::new(),
        };
        let text = if detail.is_empty() { sitename } else if sitename.is_empty() { detail } else { format!("{sitename} · {detail}") };
        let toggle = (!empty && (self.got > 0 || self.show_got)).then(|| {
            let label = if self.show_got { tr("Bereits geladene ausblenden") } else { trf("Bereits geladene zeigen (%@)", &[&self.got.to_string()]) };
            div()
                .id("moodle-show-got")
                .flex_none()
                .px(px(space::S))
                .h(px(control::S))
                .flex()
                .items_center()
                .gap(px(space::XS))
                .rounded(px(radius::INNER))
                .text_size(px(font::CALLOUT))
                .text_color(t.secondary)
                .cursor_pointer()
                .key_nav()
                .soft(t.ink.opacity(tint::HOVER), radius::INNER)
                .child(icon(if self.show_got { "eye-off" } else { "eye" }, iconsize::S, t.tertiary))
                .child(label)
                .on_click(cx.listener(|p, _, _, cx| p.toggle_got(cx)))
        });
        div()
            .flex_none()
            .h(px(control::SUBBAR))
            .px(px(space::XL))
            .flex()
            .items_center()
            .gap(px(space::XS))
            .border_t_1()
            .border_color(t.separator)
            .child(caption(text, t).min_w_0().truncate())
            .child(div().flex_1())
            .children(toggle)
            .into_any_element()
    }

    fn pill(id: impl Into<ElementId>, label: String, strong: bool, t: &Theme) -> Stateful<Div> {
        let fill = if strong { t.accent.opacity(tint::DROP_ZONE) } else { t.ink.opacity(tint::CANVAS) };
        div()
            .id(id)
            .flex_none()
            .h(px(control::S))
            .px(px(space::S))
            .flex()
            .items_center()
            .rounded(px(radius::INNER))
            .bg(fill)
            .text_size(px(font::CALLOUT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if strong { t.accent_text } else { t.primary })
            .cursor_pointer()
            .mark("button", label.clone())
            .soft(t.ink.opacity(tint::HOVER), radius::INNER)
            .child(label)
    }

    #[allow(clippy::too_many_arguments)]
    fn file_row(row: &Row, i: usize, selected: bool, marked: bool, marking: bool, to_module: bool, busy: bool, me: Entity<Self>, t: &Theme) -> AnyElement {
        let Row::File { key, index, name, meta, state, place, course } = row.clone() else { return div().into_any_element() };
        let quiet = state == State::Got;
        let waiting = matches!(state, State::New | State::Newer);
        let group = SharedString::from(format!("moodle-row-{i}"));
        let (m1, m2, m3, m4) = (me.clone(), me.clone(), me.clone(), me.clone());
        let (label, tip_text) = match state {
            State::New | State::Newer if busy => (tr("Laden"), tr("Es wird gerade geladen")),
            State::New | State::Newer => (tr("Laden"), keyed(&if to_module { tr("In den Ordner des Moduls legen") } else { tr("In die Inbox legen") }, "↵")),
            State::Done | State::Got => (tr("Öffnen"), keyed(&tr("Öffnen"), "↵")),
        };
        let k1 = key.clone();
        let action = Self::pill(("moodle-act", i), label, waiting, t)
            .tooltip(tip(tip_text))
            .when(busy && waiting, |d| d.opacity(tint::DISABLED))
            .when(!selected, |d| d.invisible().group_hover(group.clone(), Styled::visible))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let key = k1.clone();
                m1.update(cx, |p, cx| p.primary(key, false, cx));
            });
        let show_check = waiting && (marked || marking);
        let check = div()
            .id(("moodle-check", i))
            .soft(t.ink.opacity(tint::HOVER), radius::INNER)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .mark("checkbox", tr("Auswählen"))
            .tooltip(tip(if marked { tr("Abwählen") } else { tr("Auswählen") }))
            .when(!show_check, |d| d.invisible().group_hover(group.clone(), Styled::visible))
            .child(div().size(px(iconsize::S)).rounded(px(radius::SMALL)).border_1().border_color(if marked { t.accent } else { t.secondary }).when(marked, |d| d.bg(t.accent)).flex().items_center().justify_center().when(marked, |d| d.child(icon("check", iconsize::XS, t.on_accent))))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                m4.update(cx, |p, cx| {
                    window.focus(&p.focus, cx);
                    p.toggle_mark(i, cx);
                });
            });
        let lead = div()
            .relative()
            .flex_none()
            .size(px(control::S))
            .child(div().absolute().inset_0().flex().items_center().justify_center().when(show_check, Styled::invisible).when(!show_check && waiting, |d| d.group_hover(group.clone(), Styled::invisible)).child(file_icon(Path::new(name.as_ref()), iconsize::M)))
            .when(waiting, |d| d.child(check));
        let k2 = key.clone();
        let k3 = key.clone();
        let tag = (state == State::Newer).then(|| {
            div()
                .id(("moodle-newer", i))
                .flex_none()
                .px(px(space::XS))
                .rounded(px(radius::SMALL))
                .bg(t.accent.opacity(0.12))
                .text_color(t.accent_text)
                .text_size(px(font::CAPTION))
                .tooltip(tip(tr("Die Datei hat sich in Moodle geändert. Die neue Fassung bekommt das Datum im Namen, die alte bleibt liegen.")))
                .child(tr("Neue Fassung"))
        });
        let trailing = if state == State::Done {
            div().flex_none().flex().items_center().gap(px(space::XS)).max_w(px(metrics::PLACE)).child(icon("check", iconsize::S, t.green_text)).child(caption(place.unwrap_or_default(), t).min_w_0().truncate())
        } else {
            div().flex_none().text_size(px(font::CAPTION)).text_color(t.tertiary).font_features(tabular()).child(meta)
        };
        div()
            .id(("moodle-row", i))
            .group(group)
            .h(px(control::M + space::XS))
            .w_full()
            .pl(px(space::XL + space::M))
            .pr(px(space::XL))
            .flex()
            .items_center()
            .gap(px(space::S))
            .cursor_pointer()
            .text_size(px(font::BODY))
            .when(marked, |d| d.bg(t.accent.opacity(SELECTED_ROW)))
            .when(selected && !marked, |d| d.bg(t.accent.opacity(SELECTED_ROW * 0.6)))
            .soft(t.ink.opacity(tint::HOVER_ROW), 0.)
            .child(lead)
            .child(div().flex_1().min_w_0().flex().items_center().gap(px(space::S)).child(div().min_w_0().truncate().text_color(if quiet { t.secondary } else { t.primary }).child(name)).children(tag))
            .child(trailing)
            .child(div().flex_none().w(px(metrics::ACTION)).flex().justify_end().child(action))
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                let key = k2.clone();
                m2.update(cx, |p, cx| {
                    if !p.marked.contains(&key) {
                        p.marked.clear();
                    }
                    p.selected = Some(RowKey::File(key));
                    cx.notify();
                });
            })
            .on_click(move |e, window, cx| {
                let double = e.click_count() >= 2;
                let modifiers = e.modifiers();
                let key = k3.clone();
                m3.update(cx, |p, cx| {
                    window.focus(&p.focus, cx);
                    if double {
                        p.primary(key, false, cx);
                    } else {
                        p.click(i, modifiers, cx);
                    }
                });
            })
            .context_menu(move |menu, _, cx| Self::file_menu(menu, key.clone(), index, state, course, me.clone(), cx))
            .into_any_element()
    }

    fn file_menu(menu: PopupMenu, key: Arc<str>, index: usize, state: State, course: i64, me: Entity<Self>, cx: &App) -> PopupMenu {
        let page = me.read(cx);
        let target = page.targets.get(&course).cloned();
        let url = page.site().zip(page.listing.as_ref().and_then(|l| l.files.get(index).cloned())).map(|(s, f)| moodle::activity_url(&s, &f));
        let many = page.marked.len() > 1 && page.marked.contains(&key);
        let keys: Vec<Arc<str>> = if many { page.marked.iter().cloned().collect() } else { vec![key.clone()] };
        let path = page.saved_path(&key);
        let mut menu = menu;
        match state {
            State::New | State::Newer => {
                let (a, b, k1, k2) = (me.clone(), me.clone(), keys.clone(), keys);
                menu = menu.item(PopupMenuItem::new(if many { trf("%@ Dateien in die Inbox legen", &[&k1.len().to_string()]) } else { tr("In die Inbox legen") }).icon(menu_icon("inbox")).on_click(move |_, _, cx| {
                    let keys = k1.clone();
                    a.update(cx, |p, cx| p.load(keys, false, false, cx));
                }));
                menu = match target.filter(|t| t.folder.is_some()) {
                    Some(t) => menu.item(PopupMenuItem::new(trf("In „%@“ einsortieren", &[&t.title])).icon(menu_icon("folder-input")).on_click(move |_, _, cx| {
                        let keys = k2.clone();
                        b.update(cx, |p, cx| p.load(keys, true, false, cx));
                    })),
                    None => menu.item(PopupMenuItem::new(tr("Einsortieren geht erst, wenn der Kurs einem Modul zugeordnet ist")).disabled(true)),
                };
            }
            State::Done | State::Got => {
                if let Some(p) = path {
                    let (p1, p2) = (p.clone(), p);
                    menu = menu.item(PopupMenuItem::new(tr("Öffnen")).icon(menu_icon("external-link")).on_click(move |_, _, cx| act(cx, |l| l.open_file(&p1)))).item(PopupMenuItem::new(super::platform::reveal_label()).icon(menu_icon("folder")).on_click(move |_, _, _| library::reveal(&p2)));
                }
                let a = me.clone();
                let k = key;
                menu = menu.item(PopupMenuItem::new(tr("Erneut laden")).icon(menu_icon("rotate-ccw")).on_click(move |_, _, cx| {
                    let key = k.clone();
                    a.update(cx, |p, cx| p.fetch(vec![key], Self::sort_default(), false, true, cx));
                }));
            }
        }
        let c = me.clone();
        menu.separator().item(PopupMenuItem::new(tr("In Moodle öffnen")).icon(menu_icon("globe")).on_click(move |_, _, cx| c.read(cx).open_in_browser(url.clone())))
    }

    fn course_row(row: &Row, i: usize, selected: bool, sort: bool, me: Entity<Self>, t: &Theme, cx: &App) -> AnyElement {
        let Row::Course { course, title, module, open, waiting } = row.clone() else { return div().into_any_element() };
        let mapped = module.is_some();
        let (m1, m2, m3, m4) = (me.clone(), me.clone(), me.clone(), me);
        let group = SharedString::from(format!("moodle-course-{course}"));
        let modules: Rc<Vec<(String, String)>> = Rc::new(state::read(cx, |l| l.semester_modules().iter().map(|m| (m.id.clone(), if m.name.trim().is_empty() { m.code.clone() } else { m.name.clone() })).collect()));
        let load_all = (waiting > 0).then(|| {
            Self::pill(("moodle-course-load", i), tr("Alle laden"), true, t)
                .tooltip(tip(keyed(&tr("Alle neuen Dateien dieses Kurses laden"), "⇧↵")))
                .when(!selected, |d| d.invisible().group_hover(group.clone(), Styled::visible))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    m2.update(cx, |p, cx| {
                        let keys = p.waiting_keys(Some(course));
                        p.load(keys, Self::sort_default(), false, cx);
                    });
                })
        });
        let chip: Option<AnyElement> = match &module {
            Some((name, color)) => {
                let list = modules.clone();
                let m = m4;
                let button = Button::new(("moodle-module", i))
                    .ghost()
                    .xsmall()
                    .max_w(px(metrics::PLACE))
                    .child(div().flex_none().size(px(space::S)).rounded_full().bg(t.palette(color)))
                    .child(caption(name.clone(), t).min_w_0().truncate())
                    .dropdown_caret(true)
                    .tooltip(trf("Gehört zum Modul „%@“", &[name]))
                    .dropdown_menu(move |menu: PopupMenu, _, _| Self::map_menu(menu, &list, &m, course, true));
                Some(div().flex_none().min_w_0().child(button).into_any_element())
            }
            None if !modules.is_empty() => {
                let list = modules.clone();
                let m = m4;
                let button = Button::new(("moodle-map", i)).ghost().xsmall().label(tr("Modul zuordnen")).dropdown_caret(true).tooltip(tr("Dann kommen seine Dateien in den Ordner des Moduls")).dropdown_menu(move |menu: PopupMenu, _, _| Self::map_menu(menu, &list, &m, course, false));
                Some(div().flex_none().when(!sort && !selected, |d| d.invisible().group_hover(group.clone(), Styled::visible)).child(button).into_any_element())
            }
            None => None,
        };
        let count = (waiting > 0).then(|| div().flex_none().text_size(px(font::CAPTION)).text_color(t.secondary).font_features(tabular()).child(trf("%@ neu", &[&waiting.to_string()])));
        let plan_name = module.as_ref().map_or_else(|| title.to_string(), |(name, _)| name.to_string());
        div()
            .id(("moodle-course", i))
            .group(group)
            .h(px(control::M + space::S))
            .w_full()
            .px(px(space::XL))
            .flex()
            .items_center()
            .gap(px(space::S))
            .cursor_pointer()
            .when(selected, |d| d.bg(t.accent.opacity(SELECTED_ROW * 0.6)))
            .soft(t.ink.opacity(tint::HOVER_ROW), 0.)
            .child(div().flex_none().w(px(iconsize::M)).flex().justify_center().child(chevron(("moodle-chev", i), open, t.tertiary)))
            .child(div().id(("moodle-course-title", i)).min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).tooltip(tip(title.clone())).child(title))
            .children(chip)
            .child(div().flex_1())
            .children(count)
            .child(div().flex_none().w(px(metrics::ACTION)).flex().justify_end().children(load_all))
            .on_click(move |_, window, cx| {
                m1.update(cx, |p, cx| {
                    window.focus(&p.focus, cx);
                    p.selected = Some(RowKey::Course(course));
                    p.set_folded(course, !open, cx);
                });
            })
            .context_menu(move |menu, window, cx| {
                let (a, b) = (m3.clone(), m3.clone());
                let mut menu = menu.item(PopupMenuItem::new(tr("Alle laden")).icon(menu_icon("cloud-download")).disabled(waiting == 0).on_click(move |_, _, cx| {
                    a.update(cx, |p, cx| {
                        let keys = p.waiting_keys(Some(course));
                        p.load(keys, Self::sort_default(), false, cx);
                    });
                }));
                if !modules.is_empty() {
                    menu = Self::map_menu(menu.separator(), &modules, &m3, course, mapped);
                }
                if mapped && super::moodle_tasks::enabled() {
                    let name = plan_name.clone();
                    menu = menu.separator().submenu_with_icon(Some(menu_icon("calendar-check")), tr("Fristen dieses Kurses"), window, cx, move |m, _, cx| super::widgets::course_plan_items(m, course, name.clone(), cx));
                }
                menu.separator().item(PopupMenuItem::new(tr("In Moodle öffnen")).icon(menu_icon("globe")).on_click(move |_, _, cx| {
                    let url = b.read(cx).site().map(|s| moodle::course_url(&s, course));
                    b.read(cx).open_in_browser(url);
                }))
            })
            .into_any_element()
    }

    fn rest_row(course: i64, count: usize, i: usize, selected: bool, me: Entity<Self>, t: &Theme) -> AnyElement {
        let label = trf("%@ weitere zeigen", &[&count.to_string()]);
        div()
            .id(("moodle-rest", i))
            .h(px(control::M + space::XS))
            .w_full()
            .pl(px(space::XL + space::M + iconsize::L + space::S))
            .pr(px(space::XL))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(font::CALLOUT))
            .text_color(t.accent_text)
            .when(selected, |d| d.bg(t.accent.opacity(SELECTED_ROW * 0.6)))
            .mark("link", label.clone())
            .soft(t.ink.opacity(tint::HOVER_ROW), 0.)
            .child(label)
            .on_click(move |_, window, cx| {
                me.update(cx, |p, cx| {
                    window.focus(&p.focus, cx);
                    p.expand(course, cx);
                });
            })
            .into_any_element()
    }

    fn state_screen(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.problem.clone()?;
        let (title, text, label): (String, String, String) = match &e {
            Error::KeyInvalid => (tr("Die Anmeldung bei Moodle ist abgelaufen."), tr("Melde dich neu an, dann geht es hier weiter. Deine Dateien bleiben, wo sie sind."), tr("Neu anmelden")),
            Error::Blocked => (tr("Dein Moodle erlaubt anderen Programmen nicht, Dateien zu laden."), tr("Das legt deine Uni fest. Im Browser kommst du weiter an alles heran."), tr("In Moodle öffnen")),
            Error::Offline => (tr("Moodle ist gerade nicht erreichbar."), tr("Deine geladenen Dateien sind davon nicht betroffen."), tr("Erneut versuchen")),
            other => (tr("Moodle hat gerade nicht geantwortet."), other.message(), tr("Erneut versuchen")),
        };
        if self.listing.is_some() && !e.needs_login() && !matches!(e, Error::Blocked) {
            return None;
        }
        let kind = e;
        let button = Button::new("moodle-state-action").label(label).loading(self.loading).on_click(cx.listener(move |p, _, _, cx| match kind {
            Error::KeyInvalid => p.sign_in_again(cx),
            Error::Blocked => p.open_in_browser(None),
            _ => p.refresh_all(cx),
        }));
        Some(unavailable("cloud-off", title, text, t).child(div().pt(px(space::S)).child(button)).into_any_element())
    }

    fn body(&mut self, t: &Theme, cx: &mut Context<Self>) -> (AnyElement, bool) {
        let Some(listing) = self.listing.clone() else {
            return (div().size_full().flex().items_center().justify_center().child(spinner(iconsize::L, t.secondary)).into_any_element(), true);
        };
        let mut notes: Vec<AnyElement> = Vec::new();
        if !self.failed.is_empty() && self.bulk.is_none() {
            let n = self.failed.len();
            let line = if n == 1 { tr("1 Datei konnte nicht geladen werden") } else { trf("%@ Dateien konnten nicht geladen werden", &[&n.to_string()]) };
            notes.push(Self::quiet_line(
                "moodle-failed",
                line,
                tr("Erneut versuchen"),
                t,
                cx.listener(|p, _, _, cx| {
                    let keys = std::mem::take(&mut p.failed);
                    p.load(keys, Self::sort_default(), false, cx);
                }),
            ));
        }
        if !super::moodle_tasks::enabled() && !prefs::with(|p| p.moodle_offer_closed) {
            notes.push(
                div()
                    .flex_none()
                    .mx(px(space::XL))
                    .mb(px(space::S))
                    .px(px(space::M))
                    .py(px(space::S))
                    .rounded(px(radius::CONTROL))
                    .bg(t.ink.opacity(tint::QUIET_BOX))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .text_size(px(font::CALLOUT))
                    .child(icon("file-up", iconsize::S, t.secondary))
                    .child(div().flex_1().min_w_0().text_color(t.secondary).child(tr("Abgaben direkt hier abgeben?")))
                    .child(link_button("moodle-offer", tr("Einschalten"), t).on_click(cx.listener(|p, _, _, cx| p.set_tasks(true, cx))))
                    .child(
                        div()
                            .id("moodle-offer-x")
                            .flex_none()
                            .size(px(control::S))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(radius::INNER))
                            .soft(t.ink.opacity(tint::HOVER), radius::INNER)
                            .cursor_pointer()
                            .key_nav()
                            .tooltip(tip(tr("Nicht mehr anbieten")))
                            .on_click(cx.listener(|_, _, _, cx| {
                                prefs::update(|p| p.moodle_offer_closed = true);
                                cx.notify();
                            }))
                            .child(icon("x", iconsize::S, t.secondary)),
                    )
                    .into_any_element(),
            );
        }
        if !listing.missed.is_empty() {
            notes.push(div().px(px(space::XL)).pb(px(space::S)).child(caption(trf("%@ Kurse ließen sich gerade nicht lesen.", &[&listing.missed.len().to_string()]), t)).into_any_element());
        }
        let files_shown = self.waiting > 0 || self.show_got || self.bulk.is_some();
        let mut empty = false;
        let list: AnyElement = if listing.courses.is_empty() {
            empty = true;
            let refresh = Button::new("moodle-empty-refresh").label(tr("Aktualisieren")).loading(self.loading || self.updating.is_some()).disabled(self.updating.is_some()).on_click(cx.listener(|p, _, _, cx| p.refresh_all(cx)));
            unavailable("graduation-cap", tr("In deinem Moodle sind noch keine Kurse."), tr("Sobald du in einem Kurs eingeschrieben bist, erscheinen seine Dateien hier."), t).child(div().pt(px(space::S)).child(refresh)).into_any_element()
        } else if !files_shown {
            empty = true;
            let got = self.got + self.done;
            let refresh = Button::new("moodle-done-refresh").label(tr("Aktualisieren")).loading(self.loading || self.updating.is_some()).disabled(self.updating.is_some()).on_click(cx.listener(|p, _, _, cx| p.refresh_all(cx)));
            let buttons = div().pt(px(space::S)).flex().flex_wrap().justify_center().gap(px(space::S)).child(refresh).when(got > 0, |d| d.child(Button::new("moodle-show-got-empty").ghost().label(trf("Bereits geladene zeigen (%@)", &[&got.to_string()])).on_click(cx.listener(|p, _, _, cx| p.toggle_got(cx)))));
            unavailable("circle-check", tr("Alles geladen."), tr("Neue Dateien aus Moodle erscheinen hier."), t).child(buttons).into_any_element()
        } else {
            let rows = self.rows.clone();
            let me = cx.entity();
            let selected = self.selected.clone();
            let marked = Arc::new(self.marked.clone());
            let marking = !self.marked.is_empty();
            let sort = Self::sort_default();
            let targets = self.targets.clone();
            let busy = self.bulk.is_some();
            let rows_list = uniform_list("moodle-list", rows.len(), move |range, _, cx| {
                let t = Theme::get(cx);
                range
                    .map(|i| {
                        let row = &rows[i];
                        let is_selected = selected.is_some() && row.key() == selected;
                        match row {
                            Row::File { key, course, .. } => {
                                let to_module = sort && targets.get(course).is_some_and(|t| t.folder.is_some());
                                Self::file_row(row, i, is_selected, marked.contains(key), marking, to_module, busy, me.clone(), &t)
                            }
                            Row::Course { .. } => Self::course_row(row, i, is_selected, sort, me.clone(), &t, cx),
                            Row::Rest { course, count } => Self::rest_row(*course, *count, i, is_selected, me.clone(), &t),
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .track_scroll(&self.scroll)
            .size_full()
            .pt(px(space::XS))
            .pb(px(space::XL));
            div().relative().size_full().child(rows_list).vertical_scrollbar(&self.scroll).into_any_element()
        };
        (div().flex_1().min_h_0().flex().flex_col().children(notes).child(div().flex_1().min_h_0().child(list)).into_any_element(), empty)
    }

    fn quiet_line(id: &'static str, line: String, action: String, t: &Theme, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
        div()
            .flex_none()
            .mx(px(space::XL))
            .mb(px(space::S))
            .px(px(space::M))
            .py(px(space::S))
            .rounded(px(radius::CONTROL))
            .bg(t.ink.opacity(tint::QUIET_BOX))
            .flex()
            .items_center()
            .gap(px(space::S))
            .text_size(px(font::CALLOUT))
            .child(div().flex_1().min_w_0().text_color(t.secondary).child(line))
            .child(link_button(id, action, t).on_click(on_click))
            .into_any_element()
    }
}

impl Render for MoodlePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        if std::mem::take(&mut self.setup.clear) {
            self.setup.password.update(cx, |s, cx| s.set_value("", window, cx));
            self.setup.key.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if std::mem::take(&mut self.setup.focus_page) {
            window.focus(&self.focus, cx);
        }
        if std::mem::take(&mut self.focus_field) {
            let page = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                let _ = page.update(cx, |p, cx| p.take_focus(window, cx));
            });
        }
        let content: AnyElement = if self.account.is_none() {
            self.setup_card(&t, window, cx)
        } else {
            let part = self.part_shown();
            let screen = if part == Part::Files { self.state_screen(&t, cx) } else { None };
            let header = self.header(&t, screen.is_some(), window, cx);
            let page = div().size_full().flex().flex_col().child(header).child(div().h(px(1.)).flex_none().bg(t.separator));
            match screen {
                _ if part == Part::Tasks => page.child(div().flex_1().min_h_0().child(self.submit_view(window, cx))).into_any_element(),
                _ if part == Part::News => page.child(div().flex_1().min_h_0().child(self.news_view(cx))).into_any_element(),
                Some(screen) => page.child(screen).into_any_element(),
                None => {
                    let (body, empty) = self.body(&t, cx);
                    let footer = self.footer(&t, empty, cx);
                    page.child(body).child(footer).into_any_element()
                }
            }
        };
        div().id("moodle-page").track_focus(&self.focus).key_context("MoodlePage").size_full().flex().flex_col().bg(t.content).on_key_down(cx.listener(Self::on_key)).on_action(cx.listener(|p, _: &super::main_window::Dismiss, window, cx| p.dismiss(window, cx))).child(content)
    }
}
