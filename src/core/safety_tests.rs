use std::path::{Path, PathBuf};

use super::edge_tests::VAULT_TESTS;
use super::library::Library;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("schrumbi-safety-{}", std::process::id())).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dunce::canonicalize(&dir).unwrap()
}

fn open(root: &Path) -> Library {
    let mut lib = Library::new();
    lib.open(root);
    if let Some(job) = lib.scan_job() {
        lib.apply_scan(job.run());
    }
    lib
}

fn vault(name: &str) -> (PathBuf, Library) {
    let root = folder(name);
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    let lib = open(&root);
    (root, lib)
}

fn outside(path: &Path, text: &str, seconds: u64) {
    std::fs::write(path, text).unwrap();
    let time = std::time::SystemTime::now() + std::time::Duration::from_secs(seconds);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| !n.starts_with(".schrumbi") && n != "schrumbi.json").collect();
    names.sort();
    names
}

#[test]
fn renaming_a_link_target_keeps_the_other_apps_version_of_an_open_note() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("relink-conflict");
    std::fs::write(root.join("B.md"), "Ziel").unwrap();
    std::fs::write(root.join("A.md"), "Siehe [[B]]\n").unwrap();
    super::vault::index::rebuild(&root, &[]);
    let a = root.join("A.md");
    lib.buffer(&a).edited("Siehe [[B]]\nMEIN neuer Absatz\n".into());
    outside(&a, "Siehe [[B]]\nFREMDER Absatz oben\nund mehr\n", 5);
    lib.rename(&root.join("B.md"), "C.md");
    let disk = std::fs::read_to_string(&a).unwrap();
    assert!(disk.contains("FREMDER"), "the other version was written over: {disk:?}");
    let buffer = lib.buffer(&a);
    assert!(buffer.conflict.is_some(), "the decision has to stay open");
    assert!(buffer.text.contains("MEIN"), "my unsaved text has to stay: {:?}", buffer.text);
    assert!(root.join("C.md").exists());
}

#[test]
fn undo_waits_while_another_apps_version_waits_for_a_decision() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("undo-conflict");
    let a = root.join("A.md");
    std::fs::write(&a, "eins\nzwei\n").unwrap();
    super::vault::index::rebuild(&root, &[]);
    lib.buffer(&a);
    lib.edit_note(&a, "k", "Schritt".to_string(), |t| format!("{t}drei\n"));
    lib.buffer(&a).edited("eins\nzwei\ndrei\nMEIN vierter\n".into());
    outside(&a, "eins\nzwei\ndrei\nFREMD vierter\nund fuenf\n", 5);
    lib.buffer(&a).reload_if_changed();
    assert!(lib.buffer(&a).conflict.is_some());
    lib.undo();
    assert!(std::fs::read_to_string(&a).unwrap().contains("FREMD vierter"));
    let buffer = lib.buffer(&a);
    assert!(buffer.conflict.is_some() && buffer.text.contains("MEIN vierter"), "{:?}", buffer.text);
    assert!(lib.toast.as_ref().is_some_and(|t| t.message.contains("Entscheide")), "{:?}", lib.toast.as_ref().map(|t| &t.message));
    lib.keep_note_mine(&a);
    assert!(std::fs::read_to_string(&a).unwrap().contains("MEIN vierter"));
}

#[test]
fn a_note_whose_last_edits_cannot_be_saved_does_not_go_to_the_trash() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("trash-unsaved");
    let a = root.join("A.md");
    std::fs::write(&a, "alt\n").unwrap();
    super::vault::index::rebuild(&root, &[]);
    lib.buffer(&a).edited("alt\nungesichert\n".into());
    lib.buffer(&a).hold();
    let going = lib.trashing(std::slice::from_ref(&a));
    assert!(going.is_empty(), "the note has to stay while its edits are not on disk");
    assert!(lib.last_error.is_some());
    assert!(a.exists());
    assert_eq!(names(&root), vec![".obsidian".to_string(), "A.md".to_string()]);
}

#[test]
fn names_windows_cannot_use_are_never_created_or_renamed_to() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("names");
    for title in ["CON", "NUL", "Aux", "prn", "Com1", "...", "  ", "a."] {
        let path = lib.create_note(title, &root, "md").expect(title);
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(super::text::file_name_problem(&name), None, "{title:?} -> {name:?}");
        assert!(!name.starts_with('.'), "{title:?} -> {name:?}");
    }
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("r.md"), "x").unwrap();
    let r = root.join("sub").join("r.md");
    for bad in ["NUL.md", "x.md:ads", "..\\esc.md", "../esc.md", "C:\\b1evil.md", "/tmp/evil.md"] {
        assert!(lib.rename_checked(&r, bad).is_err(), "{bad:?}");
        assert!(r.exists(), "{bad:?}");
    }
    assert_eq!(names(&root.join("sub")), vec!["r.md".to_string()]);
    assert!(lib.create_folder("LPT1", &root).is_none());
    assert!(lib.file(&r, &root, "NUL", true).is_none());
    assert!(r.exists());
}

#[test]
fn renaming_a_folder_points_links_into_it_at_the_new_place_and_a_moved_note_keeps_its_own_links() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("folder-links");
    std::fs::create_dir_all(root.join("A")).unwrap();
    std::fs::write(root.join("A/n.md"), "Text [x](../x.md) ![](pic.png) [[n]]\n").unwrap();
    std::fs::write(root.join("A/pic.png"), "p").unwrap();
    std::fs::write(root.join("x.md"), "X\n").unwrap();
    std::fs::write(root.join("q.md"), "[[A/n]] und [md](A/n.md) und [[n]]\n").unwrap();
    super::vault::index::rebuild(&root, &[]);
    lib.rename(&root.join("A"), "Bee");
    assert_eq!(lib.last_error, None);
    let q = std::fs::read_to_string(root.join("q.md")).unwrap();
    assert!(!q.contains("A/n"), "{q:?}");
    assert!(q.contains("[[n]]"), "a link that still works stays as it was: {q:?}");
    let resolver = |root: &Path| super::vault::index::rebuild(root, &[]);
    resolver(&root);
    let vault = super::vault::index::current();
    for link in super::vault::links::find_links(&q) {
        assert_eq!(vault.resolver.resolve(&link.target, Some(&root.join("q.md"))), Some(root.join("Bee/n.md")), "{q:?}");
    }
    std::fs::create_dir_all(root.join("Z/Y")).unwrap();
    super::vault::index::rebuild(&root, &[]);
    let moved = lib.file(&root.join("Bee/n.md"), &root.join("Z/Y"), "n.md", true).unwrap();
    let text = std::fs::read_to_string(&moved).unwrap();
    super::vault::index::rebuild(&root, &[]);
    let vault = super::vault::index::current();
    let reached: Vec<Option<PathBuf>> = super::vault::links::find_links(&text).iter().map(|l| vault.resolver.resolve(&l.target, Some(&moved))).collect();
    assert_eq!(reached, vec![Some(root.join("x.md")), Some(root.join("Bee/pic.png")), Some(moved.clone())], "{text:?}");
    lib.undo();
    assert_eq!(std::fs::read_to_string(root.join("Bee/n.md")).unwrap(), "Text [x](../x.md) ![](pic.png) [[n]]\n");
    lib.redo();
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), text, "{:?}", lib.last_error);
    assert!(!root.join("Bee/n.md").exists());
    assert_eq!(names(&root.join("Z/Y")), vec!["n.md".to_string()]);
}

#[test]
fn undoing_a_rename_that_only_changes_case_gives_the_old_name_back() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("case");
    std::fs::write(root.join("notiz.md"), "x").unwrap();
    super::vault::index::rebuild(&root, &[]);
    lib.rename(&root.join("notiz.md"), "Notiz.md");
    assert!(names(&root).contains(&"Notiz.md".to_string()));
    lib.undo();
    assert_eq!(names(&root), vec![".obsidian".to_string(), "notiz.md".to_string()], "{:?}", lib.last_error);
    lib.redo();
    assert_eq!(names(&root), vec![".obsidian".to_string(), "Notiz.md".to_string()], "{:?}", lib.last_error);
}

#[test]
fn a_move_never_replaces_a_file_that_appeared_at_the_target() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("noreplace");
    std::fs::write(root.join("a.md"), "a").unwrap();
    super::vault::index::rebuild(&root, &[]);
    lib.rename(&root.join("a.md"), "b.md");
    std::fs::write(root.join("a.md"), "neu da").unwrap();
    lib.undo();
    assert_eq!(std::fs::read_to_string(root.join("a.md")).unwrap(), "neu da");
    assert!(names(&root).iter().any(|n| n.starts_with("a-") || n.starts_with("a ")) || root.join("b.md").exists(), "{:?}", names(&root));
}

#[cfg(windows)]
#[test]
fn renaming_a_folder_with_a_file_open_elsewhere_leaves_no_copy_behind() {
    use std::os::windows::fs::OpenOptionsExt;
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("locked");
    let d = root.join("Vorlesung");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a.pdf"), vec![1u8; 100_000]).unwrap();
    std::fs::write(d.join("b.pdf"), vec![2u8; 100]).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(d.join("a.pdf")).unwrap();
    super::vault::index::rebuild(&root, &[]);
    lib.rename(&d, "Vorlesung neu");
    assert!(lib.last_error.is_some());
    assert_eq!(names(&root), vec![".obsidian".to_string(), "Vorlesung".to_string()]);
    assert_eq!(names(&d), vec!["a.pdf".to_string(), "b.pdf".to_string()]);
    drop(held);
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let out = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(windows)]
#[test]
fn trashing_a_folder_never_copies_what_a_link_inside_points_at() {
    let root = folder("junction");
    let big = root.join("big");
    std::fs::create_dir_all(&big).unwrap();
    std::fs::write(big.join("huge.bin"), vec![7u8; 100_000]).unwrap();
    let f = root.join("Ordner");
    std::fs::create_dir_all(&f).unwrap();
    std::fs::write(f.join("a.md"), "a").unwrap();
    junction(&f.join("link"), &big);
    junction(&f.join("loop"), &f);
    let results = super::library::trash_files(std::slice::from_ref(&f));
    match &results[0].1 {
        Ok(super::library::Change::Restore { backup, .. }) => {
            assert!(backup.join("a.md").exists());
            assert!(!backup.join("link").join("huge.bin").exists());
            assert!(!backup.join("loop").exists());
        }
        other => panic!("{other:?}"),
    }
    assert!(big.join("huge.bin").exists());
}

#[test]
fn a_file_too_large_for_a_copy_goes_to_the_trash_without_an_undo_step() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("large");
    let big = root.join("video.mp4");
    std::fs::write(&big, vec![0u8; 2 << 20]).unwrap();
    super::vault::index::rebuild(&root, &[]);
    let going = lib.trashing(std::slice::from_ref(&big));
    let results = super::library::trash_files(&going);
    assert!(matches!(results[0].1, Ok(super::library::Change::InTrash(_))), "{:?}", results[0].1);
    let label = lib.undo_label().map(String::from);
    lib.trashed(results);
    assert_eq!(lib.undo_label().map(String::from), label, "only the trash can bring it back, so there is no undo step that fails");
    assert!(lib.toast.as_ref().is_some_and(|t| t.message.contains("Papierkorb")));
}

#[test]
fn a_note_in_an_old_encoding_gets_a_readable_copy_and_stays_as_it_is() {
    let _guard = VAULT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (root, mut lib) = vault("encoding");
    let latin = root.join("Bio.md");
    std::fs::write(&latin, b"M\xfcller \x80 Gr\xfc\xdfe\n").unwrap();
    let wide = root.join("Chemie.md");
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend("Säure\n".encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(&wide, &utf16).unwrap();
    super::vault::index::rebuild(&root, &[]);
    let copy = lib.utf8_copy(&latin).unwrap();
    assert_eq!(copy.file_name().unwrap(), "Bio (UTF-8).md");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "Müller € Grüße\n");
    assert_eq!(std::fs::read(&latin).unwrap(), b"M\xfcller \x80 Gr\xfc\xdfe\n");
    assert_eq!(std::fs::read_to_string(lib.utf8_copy(&wide).unwrap()).unwrap(), "Säure\n");
    assert_eq!(std::fs::read(&wide).unwrap(), utf16);
    assert_eq!(lib.utf8_copy(&latin).unwrap(), copy, "a second click opens the same copy");
    let mixed = root.join("Physik.md");
    std::fs::write(&mixed, b"Gr\xc3\xbc\xc3\x9fe und M\xfcller\n").unwrap();
    assert_eq!(std::fs::read_to_string(lib.utf8_copy(&mixed).unwrap()).unwrap(), "Grüße und Müller\n", "UTF-8 with one stray byte keeps its umlauts");
    let marked = root.join("Mathe.md");
    std::fs::write(&marked, b"\xef\xbb\xbfGr\xc3\xbc\xc3\x9fe M\xfcller").unwrap();
    assert_eq!(std::fs::read_to_string(lib.utf8_copy(&marked).unwrap()).unwrap(), "Grüße Müller");
    std::fs::write(&copy, "bearbeitet").unwrap();
    assert_eq!(lib.utf8_copy(&latin).unwrap().file_name().unwrap(), "Bio (UTF-8)-2.md");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "bearbeitet");
}

#[test]
fn finishing_the_setup_list_travels_with_the_folder_and_leaves_old_files_as_they_are() {
    let plain = serde_json::to_string(&super::model::StudyState::default()).unwrap();
    assert!(!plain.contains("setup"), "{plain}");
    let done = super::model::StudyState { setup_completed: true, ..Default::default() };
    let read: super::model::StudyState = serde_json::from_str(&serde_json::to_string(&done).unwrap()).unwrap();
    assert!(read.setup_completed && !read.setup_dismissed);
}

#[test]
fn saving_after_the_study_folder_disappeared_names_the_missing_folder() {
    let root = folder("gone-while-open");
    let mut lib = open(&root);
    lib.config.get_or_insert_with(Default::default);
    std::fs::remove_dir_all(&root).unwrap();
    lib.write_config();
    let say = crate::core::i18n::tr("Der Studienordner fehlt. Wurde er verschoben oder gelöscht?");
    assert_eq!(lib.last_error.as_deref(), Some(say.as_str()));
    assert!(!root.exists(), "no folder is created behind the user's back");
}

#[test]
fn a_moodle_date_is_a_hint_until_the_user_takes_it_up() {
    use super::model::{CoursePlan, Module, ModuleLink, Semester, Status, StudyConfig};
    use super::moodle::assign::{Snapshot, Task};
    use std::sync::Arc;
    let root = folder("moodle-hint");
    let mut lib = open(&root);
    let today = chrono::Local::now().date_naive();
    let day = |d: i64| (today + chrono::Duration::days(d)).format("%Y-%m-%d").to_string();
    lib.save_config(StudyConfig {
        semesters: vec![Semester { id: "s".into(), start: day(-60), end: day(60), ..Default::default() }],
        modules: vec![Module { id: "ana".into(), name: "Analysis".into(), semester: "s".into(), folder: "Analysis".into(), links: vec![ModuleLink { address: "https://moodle.beispiel.de/course/view.php?id=5".into(), ..Default::default() }], ..Default::default() }],
        ..Default::default()
    });
    let now = chrono::Utc::now().timestamp();
    let task = |id: i64, due: i64| Task { id, cmid: id + 100, course: 5, name: format!("Blatt {id}"), due, ..Default::default() };
    let snapshot = |due: i64| Arc::new(Snapshot { site: "https://moodle.beispiel.de".into(), tasks: vec![task(1, due), task(2, now - 3 * 86400), task(3, 0)], ..Default::default() });
    lib.set_moodle(Some(snapshot(now - 2 * 86400)));
    let a = lib.assignment("moodle.101").cloned().unwrap();
    assert_eq!(lib.status(&a), Status::Open, "a passed Moodle date nobody took up is no alarm");
    assert!(!lib.needs_action(&a) && lib.action_items().is_empty());
    assert!(lib.assignment("moodle.103").is_none(), "no date, no place in the planner");
    assert_eq!(lib.course_question(), Some(5));

    lib.set_status(Some(Status::Skipped), "moodle.101", true);
    assert_eq!(lib.status(&a), Status::Skipped);
    assert!(lib.moodle_quiet(1));
    lib.undo();
    assert_eq!(lib.status(&a), Status::Open);

    let own = chrono::Utc::now() - chrono::Duration::days(1);
    lib.move_occurrence("moodle.101", Some(own));
    let a = lib.assignment("moodle.101").cloned().unwrap();
    assert_eq!(a.due.timestamp(), own.timestamp());
    assert!(lib.needs_action(&a), "a date the user set is meant");
    assert_eq!(lib.moodle_due_changed("moodle.101"), None);
    lib.set_moodle(Some(snapshot(now + 86400)));
    assert_eq!(lib.moodle_due_changed("moodle.101"), Some(now + 86400));
    assert_eq!(lib.assignment("moodle.101").unwrap().due.timestamp(), own.timestamp(), "Moodle's change never overrides");
    lib.keep_own_due("moodle.101");
    assert_eq!(lib.moodle_due_changed("moodle.101"), None);

    let id = lib.moodle_deadline_id(3).unwrap();
    lib.move_occurrence(&id, Some(chrono::Utc::now() + chrono::Duration::days(4)));
    assert!(lib.assignment(&id).is_some(), "an own date puts a task without one into the planner");

    lib.set_course_plan(5, "Analysis", Some(CoursePlan::Off));
    assert!(lib.assignment("moodle.102").is_none());
    assert!(lib.assignment("moodle.101").is_some(), "own dates stay");
    assert_eq!(lib.course_question(), None);
    lib.set_course_plan(5, "Analysis", Some(CoursePlan::Hint));
    lib.move_occurrence("moodle.101", None);
    let a = lib.assignment("moodle.101").cloned().unwrap();
    assert!(a.optional && !lib.needs_action(&a));
    let saved = std::fs::read_to_string(root.join(super::workspace::STATE_NAME)).unwrap();
    assert!(saved.contains("moodle.beispiel.de/5"), "{saved}");
}

fn moodle_library(name: &str) -> (PathBuf, Library) {
    use super::model::{Module, ModuleLink, Semester, StudyConfig};
    let root = folder(name);
    let mut lib = open(&root);
    let today = chrono::Local::now().date_naive();
    let day = |d: i64| (today + chrono::Duration::days(d)).format("%Y-%m-%d").to_string();
    lib.save_config(StudyConfig {
        semesters: vec![Semester { id: "s".into(), start: day(-60), end: day(60), ..Default::default() }],
        modules: vec![Module { id: "ana".into(), name: "Analysis".into(), semester: "s".into(), folder: "Analysis".into(), links: vec![ModuleLink { address: "https://moodle.beispiel.de/course/view.php?id=5".into(), ..Default::default() }], ..Default::default() }],
        ..Default::default()
    });
    (root, lib)
}

#[test]
fn moodle_tasks_off_the_planner_keep_their_own_ids() {
    use super::model::{CoursePlan, Kind, ManualAssignment, Status};
    use super::moodle::assign::{Snapshot, Task};
    use std::sync::Arc;
    let (_root, mut lib) = moodle_library("moodle-ids");
    let due = chrono::Utc::now().timestamp() + 2 * 86400;
    lib.add_manual(ManualAssignment { id: "a".into(), module: "ana".into(), title: "Kalender".into(), due: chrono::DateTime::from_timestamp(due, 0).unwrap(), kind: Kind::Submission, external_id: Some("77@moodle.beispiel.de".into()), ..Default::default() });
    let task = |id: i64| Task { id, cmid: id + 100, course: 5, name: format!("Blatt {id}"), due, ..Default::default() };
    lib.set_moodle(Some(Arc::new(Snapshot { site: "https://moodle.beispiel.de".into(), tasks: vec![task(1), task(2)], ..Default::default() })));
    lib.set_course_plan(5, "Analysis", Some(CoursePlan::Off));
    let (one, two) = (lib.moodle_deadline_id(1).unwrap(), lib.moodle_deadline_id(2).unwrap());
    assert_ne!(one, two, "two tasks at the same time never share a calendar entry");
    lib.set_status(Some(Status::Skipped), &two, true);
    let marks = lib.moodle_marks();
    assert!(marks.get(&2).is_some_and(|m| m.0), "a skip off the planner is seen");
    assert!(!marks.get(&1).is_some_and(|m| m.0), "and only on its own task");
    lib.set_status(Some(Status::Skipped), &one, true);
    assert!(lib.moodle_marks().get(&1).is_some_and(|m| m.0), "also for a calendar entry's id");
}

#[test]
fn a_hint_course_keeps_what_the_user_or_moodle_took_up() {
    use super::model::{CoursePlan, Status};
    use super::moodle::assign::{Snapshot, Stage, Status as Sub, Task};
    use std::sync::Arc;
    let (_root, mut lib) = moodle_library("moodle-taken-up");
    let now = chrono::Utc::now().timestamp();
    let task = |id: i64| Task { id, cmid: id + 100, course: 5, name: format!("Blatt {id}"), due: now - 86400, cutoff: now + 86400, ..Default::default() };
    let mut snapshot = Snapshot { site: "https://moodle.beispiel.de".into(), tasks: vec![task(1), task(2)], ..Default::default() };
    snapshot.status.insert(1, Sub { stage: Stage::Draft, text: "Lösung".into(), can_edit: true, ..Default::default() });
    lib.set_moodle(Some(Arc::new(snapshot)));
    lib.set_course_plan(5, "Analysis", Some(CoursePlan::Hint));
    assert!(lib.assignment("moodle.101").is_some(), "a draft in Moodle keeps a passed hint");
    assert!(lib.assignment("moodle.102").is_none());
    assert!(!lib.moodle_quiet(1), "news about a task in Moodle's hands is not hushed");
    assert!(lib.moodle_quiet(2));
    lib.set_status(Some(Status::InProgress), "moodle.102", true);
    assert!(!lib.moodle_quiet(2), "nor about one the user took up");
}

#[test]
fn moodle_dates_lost_by_an_older_version_come_back() {
    use super::moodle::assign::{Snapshot, Task};
    use std::sync::Arc;
    let (root, mut lib) = moodle_library("moodle-seen");
    let now = chrono::Utc::now().timestamp();
    let snapshot = |due: i64| Arc::new(Snapshot { site: "https://moodle.beispiel.de".into(), tasks: vec![Task { id: 1, cmid: 101, course: 5, name: "Blatt".into(), due, ..Default::default() }], ..Default::default() });
    lib.set_moodle(Some(snapshot(now + 86400)));
    lib.move_occurrence("moodle.101", Some(chrono::Utc::now() + chrono::Duration::days(5)));
    let path = root.join(super::workspace::STATE_NAME);
    let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let state = json.as_object_mut().unwrap();
    state.remove("moodleSeen");
    state.insert("laterField".into(), serde_json::json!({"kept": true}));
    std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();
    let mut lib = open(&root);
    lib.set_moodle(Some(snapshot(now + 86400)));
    lib.set_moodle(Some(snapshot(now + 2 * 86400)));
    assert_eq!(lib.moodle_due_changed("moodle.101"), Some(now + 2 * 86400), "a change after the loss is reported");
    lib.keep_own_due("moodle.101");
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("laterField") && saved.contains("kept"), "fields of a newer version survive: {saved}");
}

#[test]
fn dragging_a_moodle_deadline_never_moves_its_calendar_entry() {
    use super::model::{Kind, ManualAssignment};
    use super::moodle::assign::{Snapshot, Task};
    use std::sync::Arc;
    let (_root, mut lib) = moodle_library("moodle-drag");
    let due = chrono::Utc::now().timestamp() + 2 * 86400;
    let at = chrono::DateTime::from_timestamp(due, 0).unwrap();
    lib.add_manual(ManualAssignment { id: "a".into(), module: "ana".into(), title: "Kalender".into(), due: at, kind: Kind::Submission, external_id: Some("77@moodle.beispiel.de".into()), ..Default::default() });
    lib.set_moodle(Some(Arc::new(Snapshot { site: "https://moodle.beispiel.de".into(), tasks: vec![Task { id: 1, cmid: 101, course: 5, name: "Blatt".into(), due, ..Default::default() }], ..Default::default() })));
    assert!(lib.is_moodle("manual.a"));
    let later = at + chrono::Duration::days(3);
    lib.move_deadline("manual.a", later);
    assert_eq!(lib.state.manual.iter().find(|m| m.id == "a").unwrap().due, at, "the hidden calendar entry stays");
    assert_eq!(lib.assignment("manual.a").unwrap().due.timestamp(), later.timestamp(), "the drag is the user's own date");
    lib.move_deadline("manual.a", at);
    assert!(!lib.state.moved.contains_key("manual.a") && !lib.state.moodle_seen.contains_key("manual.a"), "dragged back onto Moodle's date, Moodle's date again");
}

#[test]
fn calm_deadlines_still_show_what_can_be_handed_in() {
    use super::moodle::assign::{Snapshot, Stage, Status as Sub, Task};
    use std::sync::Arc;
    let (_root, mut lib) = moodle_library("moodle-calm");
    let now = chrono::Utc::now().timestamp();
    let mut snapshot = Snapshot { site: "https://moodle.beispiel.de".into(), tasks: vec![Task { id: 4, cmid: 104, course: 5, name: "Blatt 4".into(), due: now - 86400, cutoff: now + 86400, drafts: true, ..Default::default() }], ..Default::default() };
    snapshot.status.insert(4, Sub { stage: Stage::Draft, text: "Lösung".into(), can_edit: true, ..Default::default() });
    lib.set_moodle(Some(Arc::new(snapshot)));
    lib.reevaluate_calm(false);
    assert_eq!(lib.action_items().len(), 1, "a late draft counts while warnings are on");
    lib.reevaluate_calm(true);
    assert!(lib.action_items().is_empty(), "calm counts nothing as missed");
    assert_eq!(lib.still_open().iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["moodle.104"], "but the draft stays in sight");
}
