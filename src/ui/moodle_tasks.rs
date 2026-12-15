use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::state;
use crate::core::moodle::account;
use crate::core::moodle::assign::{self, Drafts, Snapshot};
use crate::core::moodle::{Client, Error, Site};
use crate::core::i18n::{tr, trf};
use crate::core::library::Reminder;
use crate::core::prefs;

const FIRST_LOOK: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(30 * 60);
const STALE: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub error: Option<Error>,
    pub news: BTreeMap<assign::Kind, usize>,
    pub tasks: usize,
    pub off: Vec<String>,
    pub trouble: assign::Trouble,
}

/// Moodle's assignments as last seen, the drafts kept for them, and the quiet checks in the background.
pub struct Tasks {
    pub snapshot: Arc<Snapshot>,
    pub drafts: Drafts,
    pub checking: bool,
    pub problem: Option<Error>,
    pub looks: u64,
    pub look: Option<Look>,
    last: Option<Instant>,
    cancel: Arc<AtomicBool>,
    loaded: bool,
    drafts_ready: bool,
    generation: u64,
}

struct Store(Entity<Tasks>);

impl Global for Store {}

/// Whether the user switched assignments on.
pub fn enabled() -> bool {
    prefs::with(|p| p.moodle_assignments)
}

pub fn entity(cx: &App) -> Entity<Tasks> {
    cx.global::<Store>().0.clone()
}

pub fn read<R>(cx: &App, f: impl FnOnce(&Tasks) -> R) -> R {
    f(cx.global::<Store>().0.read(cx))
}

/// Sets up the store and the rare background checks; they run only while the app runs.
pub fn init(cx: &mut App) {
    let tasks = cx.new(|_| Tasks { snapshot: Arc::new(Snapshot::default()), drafts: Drafts::default(), checking: false, problem: None, looks: 0, look: None, last: None, cancel: Arc::new(AtomicBool::new(false)), loaded: false, drafts_ready: false, generation: 0 });
    cx.set_global(Store(tasks));
    if enabled() {
        load(cx);
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_LOOK).await;
        loop {
            cx.update(|cx| {
                let due = read(cx, |t| t.last.is_none_or(|at| at.elapsed() >= EVERY));
                if due {
                    check(false, cx);
                }
            });
            cx.background_executor().timer(Duration::from_secs(60)).await;
        }
    })
    .detach();
}

/// Reads the last look and the drafts from disk, once, and shows the deadlines right away.
fn load(cx: &mut App) {
    let me = entity(cx);
    if me.read(cx).loaded {
        return;
    }
    me.update(cx, |t, _| t.loaded = true);
    let task = cx.background_spawn(async move {
        let site = account::load()?.site;
        Some(assign::load_snapshot(&site))
    });
    cx.spawn(async move |cx| {
        let Some(snapshot) = task.await else { return };
        cx.update(|cx| {
            me.update(cx, |t, cx| {
                if t.snapshot.fetched == 0
                    && let Some(s) = snapshot
                {
                    t.snapshot = Arc::new(s);
                }
                cx.notify();
            });
            drafts_for_site(cx);
            publish(cx);
        });
    })
    .detach();
}

/// Brings the drafts of the Moodle in view from disk; edits made meanwhile win and are only written after that.
fn drafts_for_site(cx: &mut App) {
    let me = entity(cx);
    let site = me.read(cx).snapshot.site.clone();
    if site.is_empty() || me.read(cx).drafts.site == site {
        return;
    }
    me.update(cx, |t, _| {
        t.drafts = Drafts { site: site.clone(), ..Default::default() };
        t.drafts_ready = false;
    });
    let path_site = site.clone();
    let task = cx.background_spawn(async move {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner).get(&path_site).cloned();
        pending.unwrap_or_else(|| assign::load_drafts(&path_site))
    });
    cx.spawn(async move |cx| {
        let disk = task.await;
        cx.update(|cx| {
            let merged = me.update(cx, |t, cx| {
                if t.drafts.site != site {
                    return None;
                }
                let typed = !t.drafts.items.is_empty() || !t.drafts.grades.is_empty();
                for (id, draft) in disk.items {
                    t.drafts.items.entry(id).or_insert(draft);
                }
                t.drafts.grades.extend(disk.grades);
                t.drafts_ready = true;
                cx.notify();
                typed.then(|| t.drafts.clone())
            });
            if let Some(d) = merged {
                save_drafts_later(d, cx);
            }
        });
    })
    .detach();
}

static PENDING: Mutex<BTreeMap<String, Drafts>> = Mutex::new(BTreeMap::new());
static WRITING: Mutex<()> = Mutex::new(());

/// Writes the newest drafts of a site; an older copy never lands after a newer one.
fn save_drafts_later(drafts: Drafts, cx: &mut App) {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner).insert(drafts.site.clone(), drafts);
    cx.background_spawn(async move {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let next = std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner));
        for d in next.values() {
            let _ = assign::save_drafts(d);
        }
    })
    .detach();
}

/// Hands the current look to the planner, or takes the deadlines away when switched off.
fn publish(cx: &mut App) {
    let snapshot = if enabled() { read(cx, |t| (t.snapshot.fetched > 0).then(|| t.snapshot.clone())) } else { None };
    let lib = state::lib(cx);
    lib.update(cx, |l, cx| {
        l.set_moodle(snapshot);
        cx.notify();
    });
    state::sync_reminders(cx);
}

/// Switches assignments on or off; off forgets nothing the user typed.
pub fn set_enabled(on: bool, cx: &mut App) {
    prefs::update(|p| {
        p.moodle_assignments = on;
        p.moodle_offer_closed = true;
    });
    if on {
        load(cx);
        check(true, cx);
    } else {
        entity(cx).update(cx, |t, cx| {
            t.cancel.store(true, Ordering::Relaxed);
            t.checking = false;
            cx.notify();
        });
    }
    publish(cx);
    super::app::bind_keys(cx);
    super::app::rebuild_menus(cx);
}

/// Looks again when the last look is older than a few minutes, e.g. when the page opens.
pub fn freshen(cx: &mut App) {
    if read(cx, |t| t.last.is_none_or(|at| at.elapsed() >= STALE)) {
        check(false, cx);
    }
}

/// Asks Moodle what changed, off the UI thread. Never asks the person for anything: the university
/// network starts only silently, and a problem waits on the Moodle page.
pub fn check(full: bool, cx: &mut App) {
    if !enabled() || (!full && read(cx, |t| t.checking)) {
        return;
    }
    let me = entity(cx);
    me.read(cx).cancel.store(true, Ordering::Relaxed);
    let cancel = Arc::new(AtomicBool::new(false));
    let (old, generation) = me.update(cx, |t, cx| {
        t.checking = true;
        t.cancel = cancel.clone();
        t.last = Some(Instant::now());
        cx.notify();
        (t.snapshot.clone(), t.generation)
    });
    let stop = cancel.clone();
    let task = cx.background_spawn(async move {
        let account = account::load().ok_or(Error::KeyInvalid)?;
        let site = Site::parse(&account.site).map_err(|_| Error::Address)?;
        let old = if old.site == site.address() { old } else { Arc::new(assign::load_snapshot(&site.address()).unwrap_or_default()) };
        let client = Client::new(site, account.token);
        let info = client.site_info()?;
        let courses: Vec<i64> = client.courses(info.user)?.into_iter().map(|c| c.id).collect();
        let fresh = client.snapshot(info.user, &courses, &old, full || old.fetched == 0, &stop)?;
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        assign::save_snapshot(&fresh);
        Ok::<_, Error>(fresh)
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let mut alerts = Vec::new();
            let mut again = false;
            let changed = me.update(cx, |t, cx| {
                t.checking = false;
                let mut look = Look { error: None, news: BTreeMap::new(), tasks: 0, off: Vec::new(), trouble: assign::Trouble::default() };
                let changed = match result {
                    Ok(_) if t.generation != generation => {
                        again = true;
                        let current = t.snapshot.clone();
                        cx.background_spawn(async move { assign::save_snapshot(&current) }).detach();
                        false
                    }
                    Ok(fresh) => {
                        t.problem = None;
                        look.tasks = fresh.tasks.len();
                        look.off = fresh.missing.iter().cloned().collect();
                        look.trouble = fresh.trouble.clone();
                        let changed = *t.snapshot != fresh;
                        if t.snapshot.fetched > 0 && t.snapshot.site == fresh.site {
                            alerts = fresh.news.iter().filter(|n| !n.read && !t.snapshot.news.iter().any(|o| o.key == n.key)).cloned().collect();
                        }
                        let quiet = |n: &assign::News| matches!(n.kind, Some(assign::Kind::NewTask | assign::Kind::DueSoon | assign::Kind::Changed)) && state::read(cx, |l| l.moodle_quiet(n.task));
                        for n in alerts.iter().filter(|n| !quiet(n)) {
                            *look.news.entry(n.kind.unwrap_or(assign::Kind::Moodle)).or_default() += 1;
                        }
                        if changed {
                            t.snapshot = Arc::new(fresh);
                        }
                        t.look = Some(look);
                        t.looks += 1;
                        changed
                    }
                    Err(Error::Cancelled) => false,
                    Err(e) => {
                        t.problem = Some(e.clone());
                        look.error = Some(e);
                        t.look = Some(look);
                        t.looks += 1;
                        false
                    }
                };
                cx.notify();
                changed
            });
            if changed {
                publish(cx);
            }
            drafts_for_site(cx);
            let quiet = |n: &assign::News| matches!(n.kind, Some(assign::Kind::NewTask | assign::Kind::DueSoon | assign::Kind::Changed)) && state::read(cx, |l| l.moodle_quiet(n.task));
            let hushed: Vec<String> = alerts.iter().filter(|n| quiet(n)).map(|n| n.key.clone()).collect();
            alerts.retain(|n| !hushed.contains(&n.key));
            if !hushed.is_empty() {
                mark_read(hushed, cx);
            }
            alert(alerts, cx);
            if again {
                check(full, cx);
            }
        });
    })
    .detach();
}

/// Shows system notifications for fresh news of the kinds the user left on; never names a grade.
fn alert(news: Vec<assign::News>, cx: &mut App) {
    let wanted: Vec<assign::News> = news
        .into_iter()
        .filter(|n| {
            let kind = n.kind.unwrap_or(assign::Kind::Moodle);
            prefs::with(|p| p.moodle_alerts.get(kind.key()).copied().unwrap_or_else(|| kind.alerts_by_default()))
        })
        .collect();
    let now = chrono::Local::now();
    let reminder = |id: String, title: String, body: String, task: i64| Reminder { assignment_id: format!("{TASK_PREFIX}{task}"), upload: false, id, title, body, fire: now };
    if wanted.len() > 3 {
        let n = wanted.len().to_string();
        super::notifications::show(reminder(format!("moodle-news-{}", now.timestamp()), tr("Moodle"), trf("%@ Neues aus Moodle", &[&n]), 0), cx);
        return;
    }
    for n in wanted {
        let kind = n.kind.unwrap_or(assign::Kind::Moodle);
        let body = match kind {
            assign::Kind::Grade => tr("Neue Note in Moodle"),
            assign::Kind::Comment => trf("Neuer Kommentar · %@", &[&n.line]),
            assign::Kind::Feedback => tr("Neues Feedback in Moodle"),
            _ => n.line.clone(),
        };
        super::notifications::show(reminder(format!("moodle-{}", n.key), n.title.clone(), body, n.task), cx);
    }
}

/// What a notification for Moodle news carries instead of a deadline id.
pub const TASK_PREFIX: &str = "moodle-task:";

/// Puts a fresh look in place after the user changed something in Moodle, and keeps it on disk.
pub fn put(snapshot: Snapshot, cx: &mut App) {
    let snapshot = Arc::new(snapshot);
    let saved = snapshot.clone();
    cx.background_spawn(async move { assign::save_snapshot(&saved) }).detach();
    entity(cx).update(cx, |t, cx| {
        t.snapshot = snapshot;
        t.generation += 1;
        cx.notify();
    });
    drafts_for_site(cx);
    publish(cx);
}

/// Whether the drafts of the Moodle in view are read from disk, so an editor may show them.
pub fn drafts_ready(cx: &App) -> bool {
    read(cx, |t| t.drafts_ready && t.drafts.site == t.snapshot.site)
}

/// Keeps the drafts on disk right away, so a crash or going offline loses nothing.
pub fn keep_drafts(cx: &mut App, f: impl FnOnce(&mut Drafts)) {
    drafts_for_site(cx);
    let me = entity(cx);
    let drafts = me.update(cx, |t, cx| {
        f(&mut t.drafts);
        cx.notify();
        t.drafts_ready.then(|| t.drafts.clone())
    });
    if let Some(d) = drafts {
        save_drafts_later(d, cx);
    }
}

/// After signing out: what was known goes, typed drafts stay.
pub fn signed_out(cx: &mut App) {
    entity(cx).update(cx, |t, cx| {
        t.cancel.store(true, Ordering::Relaxed);
        t.snapshot = Arc::new(Snapshot::default());
        t.checking = false;
        t.problem = None;
        t.last = None;
        cx.notify();
    });
    cx.background_spawn(async move { assign::forget() }).detach();
    publish(cx);
}

/// Marks news read here and, for Moodle's own notifications, in Moodle too.
pub fn mark_read(keys: Vec<String>, cx: &mut App) {
    let snapshot = read(cx, |t| t.snapshot.clone());
    if !snapshot.news.iter().any(|n| !n.read && keys.contains(&n.key)) {
        return;
    }
    let mut fresh = (*snapshot).clone();
    let mut notices = Vec::new();
    for n in fresh.news.iter_mut().filter(|n| !n.read && keys.contains(&n.key)) {
        n.read = true;
        if n.notice > 0 {
            notices.push(n.notice);
        }
    }
    for o in fresh.notices.iter_mut().filter(|o| notices.contains(&o.id)) {
        o.read = true;
    }
    put(fresh, cx);
    if !notices.is_empty() {
        cx.background_spawn(async move {
            let Some(account) = account::load() else { return };
            let Ok(site) = Site::parse(&account.site) else { return };
            let client = Client::new(site, account.token);
            for id in notices {
                let _ = client.mark_read(id);
            }
        })
        .detach();
    }
}

/// Marks every piece of news read.
pub fn mark_all_read(cx: &mut App) {
    let keys = read(cx, |t| t.snapshot.news.iter().filter(|n| !n.read).map(|n| n.key.clone()).collect());
    mark_read(keys, cx);
}

/// How many pieces of news are unread, for the sidebar and the overview.
pub fn unread(cx: &App) -> usize {
    if !enabled() {
        return 0;
    }
    read(cx, |t| t.snapshot.unread())
}
