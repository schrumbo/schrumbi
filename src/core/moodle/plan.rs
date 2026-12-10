use std::collections::HashMap;
use std::path::Path;

use chrono::{Local, TimeZone};

use super::assign::{Phase, Snapshot, Task};
use super::{Site, module_for};
use crate::core::day;
use crate::core::model::{Assignment, Evaluation, Kind, ManualAssignment, Status, StudyConfig};
use crate::core::schedule::lecture_weeks;

const PREFIX: &str = "moodle.";

/// The planner id of an assignment that no calendar entry stood for.
pub fn id_of(cmid: i64) -> String {
    format!("{PREFIX}{cmid}")
}

/// The calendar event behind an imported entry, read from its UID `{event}@{host}`.
fn event_of(manual: &ManualAssignment, site: &Site) -> Option<i64> {
    let uid = manual.external_id.as_deref()?;
    let (event, host) = uid.split_once('@')?;
    host.eq_ignore_ascii_case(site.host()).then(|| event.parse().ok()).flatten()
}

/// The imported calendar entry that stands for `task`: by its event, else by module and the same time.
fn calendar_entry<'a>(task: &Task, snapshot: &Snapshot, site: &Site, manual: &'a [ManualAssignment], module: Option<&str>, due: i64, taken: &HashMap<String, i64>) -> Option<&'a ManualAssignment> {
    let imported = || manual.iter().filter(|m| m.external_id.is_some() && m.kind == Kind::Submission && !taken.contains_key(&format!("manual.{}", m.id)));
    imported()
        .find(|m| event_of(m, site).and_then(|e| snapshot.events.get(&e)) == Some(&task.id))
        .or_else(|| imported().find(|m| module.is_some_and(|id| m.module == id) && (m.due.timestamp() - due).abs() <= 60))
}

/// Moodle assignments as deadlines of the planner, merged into `planned`: an imported calendar entry for the same
/// assignment is replaced and lends it its id, so links, notes and states made on it stay. Returns planner id to task id.
pub fn merge(planned: &mut Vec<Assignment>, snapshot: &Snapshot, config: &StudyConfig, manual: &[ManualAssignment], root: &Path, semester: Option<&str>) -> HashMap<String, i64> {
    let mut owned = HashMap::new();
    let Ok(site) = Site::parse(&snapshot.site) else { return owned };
    for task in &snapshot.tasks {
        let status = snapshot.status.get(&task.id);
        let due = task.due_for(status);
        if due <= 0 {
            continue;
        }
        let mapped = module_for(config, &site, task.course, semester).map(|m| m.id.clone());
        let entry = calendar_entry(task, snapshot, &site, manual, mapped.as_deref(), task.due, &owned);
        let Some(module) = mapped.as_deref().or_else(|| entry.map(|m| m.module.as_str())).and_then(|id| config.module(id)) else { continue };
        let id = entry.map_or_else(|| id_of(task.cmid), |m| format!("manual.{}", m.id));
        planned.retain(|a| a.id != id);
        let Some(due) = Local.timestamp_opt(due, 0).single() else { continue };
        let week = config.semester(&module.semester).and_then(|s| lecture_weeks(s).into_iter().rev().find(|w| w.monday <= day::local_date(due)));
        planned.push(Assignment {
            id: id.clone(),
            module_id: module.id.clone(),
            semester_id: module.semester.clone(),
            rule_id: None,
            title: task.name.clone(),
            short: task.name.clone(),
            kind: Kind::Submission,
            due,
            week: week.map(|w| w.index),
            iso_week: Some(day::iso_week(day::local_date(due))),
            optional: false,
            upload: !task.offline && (task.takes_files() || task.online_text),
            folder: root.join(config.submissions_of(module)),
            per_week_folder: false,
            file_pattern: "*".into(),
            window_start: None,
            recursive: true,
            keywords: Vec::new(),
            is_moved: false,
            legacy: None,
        });
        owned.insert(id, task.id);
    }
    planned.sort_by_key(|a| a.due);
    owned
}

/// What Moodle knows wins over what the folder suggests: handed in, graded, or a draft in Moodle.
pub fn overlay(e: &mut Evaluation, task: &Task, snapshot: &Snapshot, now: i64) {
    let status = snapshot.status.get(&task.id);
    let due = task.due_for(status);
    let at = status.map_or(0, |s| s.modified);
    let on_time = Some(at == 0 || due == 0 || at <= due);
    match task.phase(status, now) {
        Phase::Graded => {
            *e = Evaluation { status: Status::Done, is_override: false, completed_on_time: on_time, suggested: Vec::new(), ..std::mem::replace(e, Evaluation::empty()) };
        }
        Phase::Submitted if !(e.is_override && e.status == Status::Done) => {
            *e = Evaluation { status: Status::Uploaded, is_override: false, completed_on_time: on_time, suggested: Vec::new(), ..std::mem::replace(e, Evaluation::empty()) };
        }
        Phase::Draft if matches!(e.status, Status::Open | Status::Overdue) => e.status = Status::InProgress,
        Phase::Closed if !e.status.is_closed() => {
            *e = Evaluation { status: Status::Skipped, is_override: false, suggested: Vec::new(), ..std::mem::replace(e, Evaluation::empty()) };
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{Module, ModuleLink, Semester};
    use crate::core::moodle::assign::{FileRules, Stage, Status as Sub};

    fn config() -> StudyConfig {
        StudyConfig {
            semesters: vec![Semester { id: "s".into(), start: "2026-10-12".into(), end: "2027-02-07".into(), ..Default::default() }],
            modules: vec![
                Module { id: "ana".into(), name: "Analysis".into(), semester: "s".into(), folder: "Analysis".into(), links: vec![ModuleLink { address: "https://moodle.beispiel.de/course/view.php?id=5".into(), ..Default::default() }], ..Default::default() },
                Module { id: "lin".into(), name: "Lineare Algebra".into(), semester: "s".into(), folder: "LA".into(), ..Default::default() },
            ],
            ..Default::default()
        }
    }

    fn task(id: i64, course: i64, due: i64) -> Task {
        Task { id, cmid: id + 100, course, name: format!("Blatt {id}"), due, files: Some(FileRules { max_count: 1, ..Default::default() }), ..Default::default() }
    }

    fn snapshot(tasks: Vec<Task>) -> Snapshot {
        Snapshot { site: "https://moodle.beispiel.de".into(), tasks, ..Default::default() }
    }

    fn imported(id: &str, module: &str, due: i64, uid: &str) -> ManualAssignment {
        ManualAssignment { id: id.into(), module: module.into(), title: "Kalender".into(), due: chrono::Utc.timestamp_opt(due, 0).unwrap(), kind: Kind::Submission, external_id: Some(uid.into()), ..Default::default() }
    }

    const DUE: i64 = 1_797_000_000;

    #[test]
    fn mapped_courses_become_deadlines_and_others_stay_on_the_moodle_page() {
        let s = snapshot(vec![task(1, 5, DUE), task(2, 9, DUE), task(3, 5, 0)]);
        let mut planned = Vec::new();
        let owned = merge(&mut planned, &s, &config(), &[], Path::new("/r"), Some("s"));
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].id, "moodle.101");
        assert_eq!(planned[0].module_id, "ana");
        assert!(planned[0].upload && planned[0].tracks_files() && !planned[0].owns_folder());
        assert_eq!(owned["moodle.101"], 1);
    }

    #[test]
    fn a_calendar_entry_is_replaced_not_doubled_and_lends_its_id() {
        let mut s = snapshot(vec![task(1, 5, DUE), task(2, 9, DUE + 7200)]);
        s.events.insert(77, 2);
        let manual = vec![imported("a", "lin", DUE + 7200, "77@moodle.beispiel.de"), imported("b", "ana", DUE + 30, "99@moodle.beispiel.de"), imported("c", "ana", DUE + 86400, "98@moodle.beispiel.de")];
        let mut planned: Vec<Assignment> = manual.iter().map(|m| Assignment { id: format!("manual.{}", m.id), module_id: m.module.clone(), ..sample() }).collect();
        let owned = merge(&mut planned, &s, &config(), &manual, Path::new("/r"), Some("s"));
        let ids: Vec<&str> = planned.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(planned.len(), 3, "{ids:?}");
        assert_eq!(owned["manual.a"], 2, "the event names it even for a course without module");
        assert_eq!(planned.iter().find(|a| a.id == "manual.a").unwrap().module_id, "lin");
        assert_eq!(owned["manual.b"], 1, "same module and time");
        assert!(!owned.contains_key("manual.c"), "a different day is another deadline");
        assert_eq!(planned.iter().find(|a| a.id == "manual.b").unwrap().title, "Blatt 1");
    }

    #[test]
    fn two_tasks_at_the_same_time_take_one_entry_each() {
        let s = snapshot(vec![task(1, 5, DUE), task(2, 5, DUE)]);
        let manual = vec![imported("a", "ana", DUE, "1@woanders.de"), imported("b", "ana", DUE, "2@woanders.de")];
        let mut planned: Vec<Assignment> = manual.iter().map(|m| Assignment { id: format!("manual.{}", m.id), module_id: m.module.clone(), ..sample() }).collect();
        let owned = merge(&mut planned, &s, &config(), &manual, Path::new("/r"), Some("s"));
        assert_eq!(planned.len(), 2);
        assert_eq!(owned.len(), 2);
        assert!(owned.contains_key("manual.a") && owned.contains_key("manual.b"));
    }

    #[test]
    fn an_extension_moves_the_deadline() {
        let mut s = snapshot(vec![task(1, 5, DUE)]);
        s.status.insert(1, Sub { extension: DUE + 86400, ..Default::default() });
        let mut planned = Vec::new();
        merge(&mut planned, &s, &config(), &[], Path::new("/r"), Some("s"));
        assert_eq!(planned[0].due.timestamp(), DUE + 86400);
    }

    #[test]
    fn moodle_status_wins_over_the_folder() {
        let t = task(1, 5, DUE);
        let mut s = snapshot(vec![t.clone()]);
        let mut e = Evaluation { status: Status::Overdue, ..Evaluation::empty() };
        s.status.insert(1, Sub { stage: Stage::Draft, files: vec![Default::default()], can_edit: true, ..Default::default() });
        overlay(&mut e, &t, &s, DUE + 10);
        assert_eq!(e.status, Status::InProgress);
        s.status.insert(1, Sub { stage: Stage::Submitted, modified: DUE - 10, ..Default::default() });
        overlay(&mut e, &t, &s, DUE + 10);
        assert_eq!((e.status, e.completed_on_time), (Status::Uploaded, Some(true)));
        s.status.get_mut(&1).unwrap().graded = true;
        overlay(&mut e, &t, &s, DUE + 10);
        assert_eq!(e.status, Status::Done);
        let mut skipped = Evaluation { status: Status::Skipped, is_override: true, ..Evaluation::empty() };
        s.status.insert(1, Sub::default());
        overlay(&mut skipped, &t, &s, DUE + 10);
        assert_eq!(skipped.status, Status::Skipped, "the user's own choice stays while Moodle has nothing");
    }

    #[test]
    fn a_closed_task_is_no_longer_overdue() {
        let t = Task { cutoff: DUE + 5, ..task(1, 5, DUE) };
        let s = snapshot(vec![t.clone()]);
        let mut e = Evaluation { status: Status::Overdue, ..Evaluation::empty() };
        overlay(&mut e, &t, &s, DUE + 10);
        assert_eq!(e.status, Status::Skipped);
    }

    fn sample() -> Assignment {
        Assignment {
            id: String::new(),
            module_id: String::new(),
            semester_id: "s".into(),
            rule_id: None,
            title: "Kalender".into(),
            short: String::new(),
            kind: Kind::Submission,
            due: Local::now(),
            week: None,
            iso_week: None,
            optional: false,
            upload: false,
            folder: Default::default(),
            per_week_folder: false,
            file_pattern: "*".into(),
            window_start: None,
            recursive: true,
            keywords: Vec::new(),
            is_moved: false,
            legacy: None,
        }
    }
}
