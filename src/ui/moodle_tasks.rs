use std::sync::Arc;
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

/// Moodle's assignments as last seen, the drafts kept for them, and the quiet checks in the background.
pub struct Tasks {
    pub snapshot: Arc<Snapshot>,
    pub drafts: Drafts,
    pub checking: bool,
    pub problem: Option<Error>,
    last: Option<Instant>,
    cancel: Arc<AtomicBool>,
    loaded: bool,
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
    let tasks = cx.new(|_| Tasks { snapshot: Arc::new(Snapshot::default()), drafts: Drafts::default(), checking: false, problem: None, last: None, cancel: Arc::new(AtomicBool::new(false)), loaded: false });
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
        Some((assign::load_snapshot(&site), assign::load_drafts(&site)))
    });
    cx.spawn(async move |cx| {
        let Some((snapshot, drafts)) = task.await else { return };
        cx.update(|cx| {
            me.update(cx, |t, cx| {
                if t.snapshot.fetched == 0
                    && let Some(s) = snapshot
                {
                    t.snapshot = Arc::new(s);
                }
                if t.drafts.items.is_empty() {
                    t.drafts = drafts;
                }
                cx.notify();
            });
            publish(cx);
        });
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
    if !enabled() || read(cx, |t| t.checking) {
        return;
    }
    let me = entity(cx);
    let cancel = Arc::new(AtomicBool::new(false));
    let old = me.update(cx, |t, cx| {
        t.checking = true;
        t.cancel = cancel.clone();
        t.last = Some(Instant::now());
        cx.notify();
        t.snapshot.clone()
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
            let changed = me.update(cx, |t, cx| {
                t.checking = false;
                let changed = match result {
                    Ok(fresh) => {
                        t.problem = None;
                        let changed = *t.snapshot != fresh;
                        if changed {
                            if t.snapshot.fetched > 0 && t.snapshot.site == fresh.site {
                                alerts = fresh.news.iter().filter(|n| !n.read && !t.snapshot.news.iter().any(|o| o.key == n.key)).cloned().collect();
                            }
                            t.snapshot = Arc::new(fresh);
                        }
                        changed
                    }
                    Err(Error::Cancelled) => false,
                    Err(e) => {
                        t.problem = Some(e);
                        false
                    }
                };
                cx.notify();
                changed
            });
            if changed {
                publish(cx);
            }
            alert(alerts, cx);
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
        cx.notify();
    });
    publish(cx);
}

/// Keeps the drafts on disk right away, so a crash or going offline loses nothing.
pub fn keep_drafts(cx: &mut App, f: impl FnOnce(&mut Drafts)) {
    let me = entity(cx);
    let site = me.read(cx).snapshot.site.clone();
    let drafts = me.update(cx, |t, cx| {
        if t.drafts.site.is_empty() {
            t.drafts.site = site;
        }
        f(&mut t.drafts);
        cx.notify();
        t.drafts.clone()
    });
    cx.background_spawn(async move { assign::save_drafts(&drafts) }).detach();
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
    cx.background_spawn(async move { assign::forget(false) }).detach();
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
