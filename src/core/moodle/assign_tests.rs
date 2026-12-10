use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::assign::*;
use super::mock::{self, Spec};
use super::{Client, Error, Site};

fn client(spec: Spec) -> Client {
    let s = mock::start(spec).unwrap();
    Client::with_route(Site::parse(&s.address).unwrap(), mock::TOKEN.into(), None)
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("schrumbi-abgabe-{name}-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn look(c: &Client, old: &Snapshot) -> Snapshot {
    c.snapshot(42, &[101, 102, 103], old, true, &AtomicBool::new(false)).unwrap()
}

fn named<'a>(s: &'a Snapshot, name: &str) -> &'a Task {
    s.tasks.iter().find(|t| t.name == name).unwrap_or_else(|| panic!("{name} missing"))
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[test]
fn every_state_of_an_assignment_is_told_apart() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    assert_eq!(s.tasks.len(), 9);
    let phase = |name: &str| {
        let t = named(&s, name);
        t.phase(s.status.get(&t.id), now())
    };
    assert_eq!(phase("Übungsblatt 5"), Phase::Open);
    assert_eq!(phase("Übungsblatt 4"), Phase::Draft);
    assert_eq!(phase("Übungsblatt 3"), Phase::Submitted);
    assert_eq!(phase("Übungsblatt 2"), Phase::Graded);
    assert_eq!(phase("Projektbericht"), Phase::Open);
    assert_eq!(phase("Essay"), Phase::Open);
    assert_eq!(phase("Altes Blatt"), Phase::Closed);
    assert_eq!(phase("Referat"), Phase::Offline);
    assert_eq!(phase("Übungsblatt 6"), Phase::NotYet);
    let late = named(&s, "Übungsblatt 4");
    assert!(late.late(s.status.get(&late.id), now()));
    let essay = named(&s, "Essay");
    assert!(essay.due_for(s.status.get(&essay.id)) > essay.due);
    assert!(essay.online_text && !essay.takes_files() && essay.word_limit == 300);
    let sheet = named(&s, "Übungsblatt 5");
    assert_eq!(sheet.files.as_ref().unwrap().types, vec![".pdf".to_string()]);
    assert!(sheet.statement.contains("selbstständig"));
    let team = named(&s, "Projektbericht");
    assert!(s.status[&team.id].group && s.status[&team.id].waiting_for() == 2);
    let graded = &s.status[&named(&s, "Übungsblatt 2").id];
    let fb = graded.feedback.as_ref().unwrap();
    assert_eq!(fb.grade, "1,7");
    assert_eq!(fb.text, "Gut gelöst. Aufgabe 3b ist unvollständig.");
    assert_eq!(fb.files.len(), 1);
    assert_eq!(s.comments[&named(&s, "Übungsblatt 3").id].len(), 1);
    assert_eq!(s.notices.len(), 2);
    assert!(s.events.values().any(|a| *a == sheet.id));
    assert_eq!(s.news.len(), 2, "the first look brings only Moodle's unread notifications");
    assert_eq!(s.news.iter().find(|n| n.notice == 1).unwrap().task, named(&s, "Übungsblatt 2").id);
}

#[test]
fn a_submission_is_saved_handed_in_and_read_back() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 5").clone();
    let dir = scratch("save");
    let file = dir.join("Blatt5.pdf");
    std::fs::write(&file, b"%PDF-1.4 Abgabe").unwrap();
    let cancel = AtomicBool::new(false);
    let status = c.save(&task, &[Pick::Local(file.clone())], "", &cancel, &|_, _, _| {}).unwrap();
    assert_eq!(status.stage, Stage::Draft);
    assert_eq!(status.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec!["Blatt5.pdf"]);
    assert!(matches!(c.submit(&task, false, 42), Err(Error::Moodle(m)) if m.contains("Erklärung")));
    let done = c.submit(&task, true, 42).unwrap();
    assert_eq!(done.stage, Stage::Submitted);
    let again = look(&c, &s);
    assert_eq!(named(&again, "Übungsblatt 5").phase(again.status.get(&task.id), now()), Phase::Submitted);
    assert!(again.news.iter().any(|n| n.kind == Some(Kind::Comment) && n.task == task.id), "{:?}", again.news);
    assert!(again.news.iter().any(|n| n.kind == Some(Kind::Moodle) && n.task == task.id));
    assert_eq!(std::fs::read(&file).unwrap(), b"%PDF-1.4 Abgabe", "the chosen file stays as it is");
}

#[test]
fn a_group_part_counts_once_moodle_no_longer_waits_for_me() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Projektbericht").clone();
    assert_eq!(task.phase(s.status.get(&task.id), now()), Phase::Open);
    let file = scratch("team").join("Bericht.pdf");
    std::fs::write(&file, b"%PDF team").unwrap();
    c.save(&task, &[Pick::Local(file)], "", &AtomicBool::new(false), &|_, _, _| {}).unwrap();
    let done = c.submit(&task, true, 42).unwrap();
    assert!(done.handed_in && done.stage == Stage::Draft && done.waiting_for() == 1);
    assert_eq!(task.phase(Some(&done), now()), Phase::Submitted);
    let again = look(&c, &s);
    assert_eq!(named(&again, "Projektbericht").phase(again.status.get(&task.id), now()), Phase::Submitted);
}

#[test]
fn names_moodle_cleans_up_still_count_as_sent() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 5").clone();
    let file = scratch("names").join("Blatt 3&4 'final'.pdf");
    std::fs::write(&file, b"%PDF names").unwrap();
    let status = c.save(&task, &[Pick::Local(file)], "", &AtomicBool::new(false), &|_, _, _| {}).unwrap();
    assert_eq!(status.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec!["Blatt 34 final.pdf"]);
    assert_eq!(moodle_file_name("Lo\u{308}sung.pdf"), "Lösung.pdf");
}

#[test]
fn files_already_in_moodle_stay_when_more_are_added() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 4").clone();
    let kept = s.status[&task.id].files[0].clone();
    let dir = scratch("keep");
    let extra = dir.join("Anhang.pdf");
    std::fs::write(&extra, b"%PDF extra").unwrap();
    let status = c.save(&task, &[Pick::Remote(kept.clone()), Pick::Local(extra)], "", &AtomicBool::new(false), &|_, _, _| {}).unwrap();
    let mut names: Vec<_> = status.files.iter().map(|f| f.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["Anhang.pdf".to_string(), kept.name.clone()]);
    assert_eq!(status.files.iter().find(|f| f.name == kept.name).unwrap().size, kept.size);
}

#[test]
fn online_text_round_trips() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Essay").clone();
    let text = "Erster Absatz mit <Zeichen> & mehr.\n\nZweiter Absatz.";
    let status = c.save(&task, &[], text, &AtomicBool::new(false), &|_, _, _| {}).unwrap();
    assert_eq!(status.text, text);
}

#[test]
fn a_save_moodle_does_not_show_back_is_no_success() {
    let c = client(Spec { save_mismatch: true, ..Default::default() });
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 5").clone();
    let dir = scratch("mismatch");
    let (a, b) = (dir.join("a.pdf"), dir.join("b.pdf"));
    std::fs::write(&a, b"%PDF a").unwrap();
    std::fs::write(&b, b"%PDF b").unwrap();
    assert!(matches!(c.save(&task, &[Pick::Local(a), Pick::Local(b)], "", &AtomicBool::new(false), &|_, _, _| {}), Err(Error::Moodle(_))));
}

#[test]
fn a_failed_upload_changes_nothing_and_a_retry_works() {
    let c = client(Spec { upload_fail: true, ..Default::default() });
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 4").clone();
    let before = c.status(task.id).unwrap();
    let dir = scratch("retry");
    let file = dir.join("kaputt.pdf");
    std::fs::write(&file, b"%PDF kaputt").unwrap();
    assert_eq!(c.save(&task, &[Pick::Local(file.clone())], "", &AtomicBool::new(false), &|_, _, _| {}), Err(Error::Incomplete));
    assert_eq!(c.status(task.id).unwrap().files, before.files);
    let status = c.save(&task, &[Pick::Local(file)], "", &AtomicBool::new(false), &|_, _, _| {}).unwrap();
    assert_eq!(status.files.len(), 1);
}

#[test]
fn a_cancelled_upload_changes_nothing() {
    let c = client(Spec { upload_slow: true, ..Default::default() });
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 4").clone();
    let before = c.status(task.id).unwrap();
    let dir = scratch("cancel");
    let file = dir.join("gross.pdf");
    std::fs::write(&file, vec![b'x'; 2 << 20]).unwrap();
    let cancel = AtomicBool::new(false);
    let seen = std::sync::atomic::AtomicU64::new(0);
    let r = c.save(&task, &[Pick::Local(file)], "", &cancel, &|_, sent, _| {
        seen.store(sent, std::sync::atomic::Ordering::Relaxed);
        if sent > 256 * 1024 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    assert_eq!(r, Err(Error::Cancelled));
    assert!(seen.load(std::sync::atomic::Ordering::Relaxed) > 0);
    assert_eq!(c.status(task.id).unwrap().files, before.files);
}

#[test]
fn a_draft_can_be_removed_and_a_missing_function_is_told() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 4").clone();
    let status = c.remove(&task, 42).unwrap();
    assert!(status.files.is_empty());
    let off = client(Spec { remove_off: true, ..Default::default() });
    assert_eq!(off.remove(&task, 42), Err(Error::Unavailable));
}

#[test]
fn switched_off_functions_leave_the_rest_working() {
    let c = client(Spec { assign_off: true, comments_off: true, ..Default::default() });
    let s = look(&c, &Snapshot::default());
    assert!(s.tasks.is_empty());
    assert!(s.lacks("mod_assign_get_assignments"));
    assert_eq!(s.notices.len(), 2);
    let quiet = client(Spec { notices_off: true, ..Default::default() });
    let s = look(&quiet, &Snapshot::default());
    assert_eq!(s.tasks.len(), 9);
    assert!(s.lacks("message_popup_get_popup_notifications"));
}

#[test]
fn comments_are_written_and_read_back() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let task = named(&s, "Übungsblatt 3").clone();
    let sub = s.status[&task.id].submission;
    let thread = c.add_comment(&task, sub, 42, "Mache ich, danke!").unwrap();
    assert_eq!(thread.len(), 2);
    assert!(thread.last().unwrap().mine);
    let next = look(&c, &s);
    assert!(!next.news.iter().any(|n| n.kind == Some(Kind::Comment)), "own comments are no news");
}

#[test]
fn marking_a_notice_read_sticks() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    c.mark_read(1).unwrap();
    let next = look(&c, &s);
    assert!(next.news.iter().find(|n| n.notice == 1).unwrap().read);
    assert!(!next.news.iter().find(|n| n.notice == 2).unwrap().read);
}

#[test]
fn feedback_files_land_without_replacing() {
    let c = client(Spec::default());
    let s = look(&c, &Snapshot::default());
    let fb = s.status[&named(&s, "Übungsblatt 2").id].feedback.clone().unwrap();
    let dir = scratch("feedback");
    std::fs::write(dir.join("Korrektur Blatt 2.pdf"), b"mine").unwrap();
    let got = c.download_feedback(&fb.files[0], &dir, &AtomicBool::new(false)).unwrap();
    assert_ne!(got, dir.join("Korrektur Blatt 2.pdf"));
    assert_eq!(std::fs::read(dir.join("Korrektur Blatt 2.pdf")).unwrap(), b"mine");
    assert!(std::fs::read(&got).unwrap().starts_with(b"%PDF"));
}

#[test]
fn limits_are_checked_before_anything_is_sent() {
    let dir = scratch("limits");
    let small = dir.join("ok.pdf");
    let big = dir.join("gross.pdf");
    let word = dir.join("text.docx");
    std::fs::write(&small, b"x").unwrap();
    std::fs::write(&big, vec![0u8; 2000]).unwrap();
    std::fs::write(&word, b"x").unwrap();
    let task = Task { files: Some(FileRules { max_count: 2, max_bytes: 1000, types: vec![".pdf".into()], unknown_types: false }), ..Default::default() };
    assert!(check(&task, &[Pick::Local(small.clone())], "").is_empty());
    let problems = check(&task, &[Pick::Local(small.clone()), Pick::Local(big), Pick::Local(word)], "");
    assert!(problems.contains(&Misfit::TooMany(2)));
    assert!(problems.contains(&Misfit::TooBig("gross.pdf".into())));
    assert!(problems.contains(&Misfit::WrongType("text.docx".into())));
    assert_eq!(check(&task, &[], ""), vec![Misfit::Empty]);
    assert_eq!(check(&task, &[Pick::Local(dir.join("weg.pdf"))], ""), vec![Misfit::Missing("weg.pdf".into())]);
    assert_eq!(check(&task, &[Pick::Local(small.clone()), Pick::Local(small)], ""), vec![Misfit::Same("ok.pdf".into())]);
    let text = Task { online_text: true, word_limit: 3, ..Default::default() };
    assert_eq!(check(&text, &[], "eins zwei drei vier"), vec![Misfit::TooManyWords(3)]);
    assert!(check(&text, &[], "eins zwei").is_empty());
}

#[test]
fn type_groups_become_extensions() {
    let v = json!({ "courses": [{ "id": 5, "assignments": [{ "id": 1, "cmid": 2, "name": "A", "configs": [
        { "plugin": "file", "subtype": "assignsubmission", "name": "enabled", "value": "1" },
        { "plugin": "file", "subtype": "assignsubmission", "name": "maxfilesubmissions", "value": "4" },
        { "plugin": "file", "subtype": "assignsubmission", "name": "filetypeslist", "value": ".zip, document, unbekannt" }
    ] }] }] });
    let t = &parse_tasks(&v)[0];
    let rules = t.files.as_ref().unwrap();
    assert!(rules.types.contains(&".zip".to_string()) && rules.types.contains(&".pdf".to_string()));
    assert!(rules.unknown_types);
    assert_eq!(t.course, 5);
    assert!(type_allowed(rules, "irgendwas.xyz"), "an unknown group leaves the decision to Moodle");
}

#[test]
fn likely_files_come_first() {
    let task = Task { name: "Übungsblatt 05".into(), ..Default::default() };
    let files = vec![("a/Notizen.pdf".into(), 30), ("a/Blatt5_Muster-M.pdf".into(), 10), ("a/Blatt 15.pdf".into(), 40), ("a/.versteckt.pdf".into(), 50), ("a/Übungsblatt-5-Lösung.docx".into(), 20)];
    let rules = FileRules { types: vec![".pdf".into()], ..Default::default() };
    let got = suggest(&task, &files, Some(&rules), 3);
    assert_eq!(got[0], std::path::PathBuf::from("a/Blatt5_Muster-M.pdf"));
    assert!(!got.iter().any(|p| p.to_string_lossy().contains("versteckt") || p.to_string_lossy().ends_with(".docx")));
}

#[test]
fn moodle_html_becomes_plain_text() {
    assert_eq!(super::assign::html_text("<p>Hallo &amp; <b>willkommen</b></p><p>Zeile&nbsp;2<br>Zeile 3</p><ul><li>A</li><li>B</li></ul>"), "Hallo & willkommen\n\nZeile 2\nZeile 3\n\n• A\n• B");
    assert_eq!(super::assign::html_text("&#252;ber &#x00e4;"), "über ä");
    assert_eq!(super::assign::html_text("<script>alert(1)</script>Text"), "Text");
    assert_eq!(text_html("a < b\nc\n\nd"), "<p>a &lt; b<br>c</p><p>d</p>");
}

#[test]
fn drafts_survive_a_restart_and_belong_to_one_site() {
    assert_ne!(drafts_name("https://a"), drafts_name("https://b"));
    assert_eq!(drafts_name("https://a"), drafts_name("https://a"));
    let path = scratch("drafts").join(drafts_name("https://a"));
    let mut d = Drafts { site: "https://a".into(), ..Default::default() };
    d.items.insert(7, Draft { picks: vec![Pick::Local("/x/Blatt.pdf".into())], text: "Entwurf".into(), touched: true, at: 1 });
    save_json_at(&path, &d).unwrap();
    assert_eq!(load_drafts_from(&path, "https://a"), d);
    assert!(load_drafts_from(&path, "https://b").items.is_empty());
    std::fs::write(&path, b"{kaputt").unwrap();
    assert!(load_drafts_from(&path, "https://a").items.is_empty());
    assert!(path.with_extension("defekt.json").exists(), "a broken file is kept aside, not lost");
}

#[test]
fn news_comes_once_and_keeps_its_read_state() {
    let t = Task { id: 1, cmid: 11, name: "Blatt".into(), due: 100, ..Default::default() };
    let old = Snapshot { fetched: 1, tasks: vec![t], ..Default::default() };
    let mut new = old.clone();
    new.tasks[0].due = 200;
    new.tasks.push(Task { id: 2, name: "Neu".into(), ..Default::default() });
    new.status.insert(1, Status { feedback: Some(Feedback { grade: "2,0".into(), text: "Gut".into(), at: 5, ..Default::default() }), graded: true, ..Default::default() });
    let news = news_between(&old, &new, 10);
    let kinds: Vec<_> = news.iter().filter_map(|n| n.kind).collect();
    assert!(kinds.contains(&Kind::Changed) && kinds.contains(&Kind::NewTask) && kinds.contains(&Kind::Grade) && kinds.contains(&Kind::Feedback));
    let mut merged = merge_news(&[], news.clone());
    merged[0].read = true;
    let again = merge_news(&merged, news);
    assert_eq!(again.len(), merged.len());
    assert!(again[0].read);
    assert!(news_between(&new, &new, 20).is_empty());
}

#[test]
fn a_near_due_date_is_announced_once() {
    let now = 1_000_000;
    let mut s = Snapshot { tasks: vec![Task { id: 1, name: "Blatt".into(), due: now + 3600, files: Some(FileRules { max_count: 1, ..Default::default() }), ..Default::default() }], ..Default::default() };
    assert_eq!(due_soon(&s, now).len(), 1);
    s.announced.insert(1, now + 3600);
    assert!(due_soon(&s, now).is_empty());
    s.status.insert(1, Status { stage: Stage::Submitted, ..Default::default() });
    s.announced.clear();
    assert!(due_soon(&s, now).is_empty(), "handed in work is not announced");
}

#[test]
fn upload_errors_never_carry_the_key() {
    let c = client(Spec::default());
    let wrong = Client::with_route(c.site, "geheimer-schluessel-123".into(), None);
    let dir = scratch("key");
    let file = dir.join("a.pdf");
    std::fs::write(&file, b"x").unwrap();
    let e = wrong.upload_file(&file, "a.pdf", 0, &AtomicBool::new(false), &|_| {}).unwrap_err();
    assert_eq!(e, Error::KeyInvalid);
    assert!(!e.message().contains("geheimer"));
}


#[test]
fn linked_files_fill_only_an_untouched_submission() {
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    let (a, b) = (PathBuf::from("/s/A.pdf"), PathBuf::from("/s/B.pdf"));
    let linked = || vec![a.clone(), b.clone()];
    let empty = Status::default();
    assert_eq!(prefill(Some(&empty), linked(), None, 3), vec![Pick::Local(a.clone()), Pick::Local(b.clone())]);
    assert_eq!(prefill(Some(&empty), linked(), None, 1), vec![Pick::Local(a.clone())]);
    assert!(prefill(None, linked(), None, 3).is_empty(), "before Moodle answered nothing is assumed");
    let text = Status { stage: Stage::Draft, text: "Lösung".into(), ..Default::default() };
    assert!(prefill(Some(&text), linked(), None, 3).is_empty(), "a saved text draft is not untouched");
    let reopened = Status { stage: Stage::Submitted, ..Default::default() };
    assert!(prefill(Some(&reopened), linked(), None, 3).is_empty());
    let declined = BTreeSet::from([a.clone()]);
    assert_eq!(prefill(Some(&empty), linked(), Some(&declined), 1), vec![Pick::Local(b)], "a file the user took out never comes back");
}

#[test]
fn taking_a_submission_out_of_moodle_keeps_the_text_here() {
    use std::path::PathBuf;
    let remote = Pick::Remote(SubFile { name: "Blatt.pdf".into(), ..Default::default() });
    let local = Pick::Local(PathBuf::from("/s/A.pdf"));
    let kept = kept_after_removal(vec![remote.clone(), local.clone()], "Meine Lösung".into(), 7).unwrap();
    assert_eq!((kept.picks, kept.text.as_str(), kept.touched), (vec![local], "Meine Lösung", true), "Moodle's copies go, the text and own files stay");
    assert!(kept_after_removal(vec![remote], "  ".into(), 7).is_none(), "nothing to keep, no draft");
}
