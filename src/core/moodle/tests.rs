use std::sync::atomic::AtomicBool;

use serde_json::Value;

use super::mock::{self, Spec};
use super::record::{Got, Record, Seen};
use super::*;
use crate::core::model::{Module, ModuleLink, StudyConfig};

fn fixture(name: &str) -> Value {
    let text = match name {
        "site_info" => include_str!("testdata/site_info.json"),
        "courses" => include_str!("testdata/courses.json"),
        "timeline" => include_str!("testdata/timeline.json"),
        "contents" => include_str!("testdata/contents.json"),
        _ => unreachable!(),
    };
    serde_json::from_str(text).unwrap()
}

fn site() -> Site {
    Site::parse("https://moodle.beispiel.de").unwrap()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("schrumbi-moodle-{name}-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn any_moodle_address_leads_to_the_site() {
    for (input, want) in [
        ("moodle.beispiel.de", "https://moodle.beispiel.de"),
        ("  https://moodle.beispiel.de/  ", "https://moodle.beispiel.de"),
        ("https://moodle.beispiel.de/course/view.php?id=12#section-3", "https://moodle.beispiel.de"),
        ("https://lms.beispiel.de/moodle/calendar/export_execute.php?userid=7&authtoken=abc&preset_what=all", "https://lms.beispiel.de/moodle"),
        ("webcal://moodle.beispiel.de/calendar/export_execute.php?x=1", "https://moodle.beispiel.de"),
        ("https://moodle.beispiel.de/my/", "https://moodle.beispiel.de"),
        ("http://127.0.0.1:8080/login/index.php", "http://127.0.0.1:8080"),
        ("http://localhost:9", "http://localhost:9"),
    ] {
        assert_eq!(Site::parse(input).unwrap().address(), want, "{input}");
    }
    assert_eq!(Site::parse("http://moodle.beispiel.de"), Err(Error::Insecure));
    for bad in ["", "   ", "ftp://moodle.beispiel.de", "https://", "kein host mit leerzeichen"] {
        assert!(Site::parse(bad).is_err(), "{bad}");
    }
    assert_eq!(Site::parse("https://LMS.beispiel.de:8443/moodle/my/").unwrap().key(), "lms.beispiel.de:8443/moodle");
    assert_eq!(site().keys_page(), "https://moodle.beispiel.de/user/managetoken.php");
}

#[test]
fn site_info_and_course_lists_parse_defensively() {
    assert_eq!(parse_site_info(&fixture("site_info")).unwrap(), SiteInfo { user: 4711, sitename: "Moodle der Hochschule Beispiel".into() });
    assert_eq!(parse_site_info(&serde_json::json!({ "sitename": "x" })), Err(Error::NotMoodle));
    let courses = parse_courses(&fixture("courses"));
    assert_eq!(courses, vec![Course { id: 1234, name: "Analysis 1 (WS 2026/27)".into() }, Course { id: 1240, name: "LA".into() }, Course { id: 77, name: "STAT".into() }]);
    assert_eq!(parse_courses(&fixture("timeline")), vec![Course { id: 55, name: "Rechnerarchitektur".into() }]);
    assert!(parse_courses(&serde_json::json!({ "warnings": [] })).is_empty());
    assert!(parse_courses(&serde_json::json!("nonsense")).is_empty());
}

#[test]
fn contents_include_files_of_books_and_skip_pages_and_links() {
    let v = serde_json::json!([{ "name": "Woche 1", "modules": [
        { "id": 10, "modname": "book", "name": "Skript", "contents": [{ "type": "file", "filename": "Kapitel.pdf", "fileurl": "https://m.example/f/1", "filesize": 5, "timemodified": 7 }] },
        { "id": 13, "modname": "book", "name": "Buch", "contents": [{ "type": "file", "filename": "index.html", "filepath": "/5/", "mimetype": "text/html", "fileurl": "https://m.example/f/4" }] },
        { "id": 11, "modname": "page", "name": "Seite", "contents": [{ "type": "file", "filename": "index.html", "fileurl": "https://m.example/f/2" }] },
        { "id": 12, "modname": "url", "name": "Link", "contents": [{ "type": "url", "filename": "x", "fileurl": "https://m.example/f/3" }] },
    ] }]);
    let files = parse_contents(1, &v);
    assert_eq!(files.iter().map(|f| (f.kind.as_str(), f.name.as_str())).collect::<Vec<_>>(), [("book", "Kapitel.pdf")]);
}

#[test]
fn contents_keep_only_files_of_resources_and_folders() {
    let files = parse_contents(1234, &fixture("contents"));
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Skript Analysis.pdf", "Blatt 1.pdf", "_CON"]);
    let skript = &files[0];
    assert_eq!((skript.module, skript.kind.as_str(), skript.section.as_str(), skript.activity.as_str()), (2, "resource", "Allgemeines", "Skript"));
    assert_eq!((skript.size, skript.modified, skript.mime.as_str()), (2_483_021, 1_765_000_000, "application/pdf"));
    let blatt = &files[1];
    assert_eq!((blatt.size, blatt.modified, blatt.path.as_str(), blatt.kind.as_str()), (10_240, 1_764_000_000, "/Übungen/", "folder"));
    assert_eq!(files[2].raw_name, "..\\..\\CON");
    assert!(parse_contents(1, &serde_json::json!({ "exception": "x" })).is_empty());
}

#[test]
fn error_replies_become_plain_words_without_the_key() {
    assert_eq!(answer(include_str!("testdata/error_invalidtoken.json"), "k"), Err(Error::KeyInvalid));
    assert_eq!(answer(include_str!("testdata/error_access.json"), "abcdef123456"), Err(Error::Blocked));
    assert_eq!(answer(include_str!("testdata/token_invalid.json"), ""), Err(Error::WrongLogin));
    assert_eq!(answer(include_str!("testdata/token_disabled.json"), ""), Err(Error::Blocked));
    assert_eq!(answer("<html>Wartung</html>", ""), Err(Error::NotMoodle));
    let other = answer(r#"{"exception":"x","errorcode":"sitemaintenance","message":"Wartung mit wstoken=geheim123 und geheim123"}"#, "geheim123").unwrap_err();
    let shown = other.message();
    assert!(!shown.contains("geheim123"), "{shown}");
    assert!(shown.contains("Wartung"));
    assert!(Error::KeyInvalid.needs_login() && !Error::Offline.needs_login());
    let token = answer(include_str!("testdata/token_ok.json"), "").unwrap();
    assert_eq!(token["token"], "0123456789abcdef0123456789abcdef");
}

#[test]
fn scrub_removes_keys_from_any_text() {
    let s = scrub("GET https://m.de/webservice/pluginfile.php/1/a.pdf?forcedownload=1&token=0123abcd failed; wstoken=xyz; privatetoken=p1", "0123abcd");
    assert!(!s.contains("0123abcd") && !s.contains("xyz") && !s.contains("p1"), "{s}");
    assert!(scrub(&"a".repeat(1000), "").chars().count() <= 241);
}

#[test]
fn file_names_work_on_every_system() {
    assert_eq!(local_name("Blatt 3: Lösung?.pdf"), "Blatt 3 Lösung.pdf");
    assert_eq!(local_name("../../etc/passwd"), "etc passwd");
    assert_eq!(local_name("Abgabe/Vorlage.docx"), "Abgabe Vorlage.docx");
    assert_eq!(local_name("CON.txt"), "_CON.txt");
    assert_eq!(local_name("   "), "Datei");
    assert_eq!(local_name("..."), "Datei");
    let long = local_name(&format!("{}.pdf", "Zusammenfassung ".repeat(30)));
    assert!(long.ends_with(".pdf") && long.chars().count() <= 124, "{long}");
    assert!(crate::core::text::file_name_problem(&long).is_none());
    assert_eq!(super::super::text::file_name_problem(&local_name("tab\there\u{7}.pdf")), None);
}

#[test]
fn a_newer_version_gets_its_date_and_keeps_the_extension() {
    let at = chrono::Local.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap().timestamp();
    assert_eq!(version_name("Folien 03.pdf", at), "Folien 03 (2026-12-09).pdf");
    assert_eq!(version_name("README", at), "README (2026-12-09)");
}

use chrono::TimeZone;

fn remote(module: i64, modified: i64) -> RemoteFile {
    RemoteFile { course: 7, module, raw_name: "Blatt 1.pdf".into(), name: "Blatt 1.pdf".into(), path: "/".into(), size: 100, modified, url: "https://moodle.beispiel.de/webservice/pluginfile.php/1/mod_resource/content/1/Blatt%201.pdf".into(), ..Default::default() }
}

#[test]
fn the_record_knows_loaded_newer_and_present_files() {
    let site = site().key();
    let file = remote(5, 1000);
    let key = file.key(&site);
    assert_eq!(key, "moodle.beispiel.de|7|5|/Blatt 1.pdf");
    assert_eq!(remote(0, 1).key(&site), "moodle.beispiel.de|7|url:/webservice/pluginfile.php/1/mod_resource/content/1/Blatt%201.pdf");
    let mut record = Record::default();
    assert_eq!(record.seen(&key, &file, false), Seen::New);
    assert_eq!(record.seen(&key, &file, true), Seen::Got);
    record.files.insert(key.clone(), Got { modified: 1000, size: 100, path: "x".into(), at: 1, hidden: false });
    assert_eq!(record.seen(&key, &file, false), Seen::Got);
    assert_eq!(record.seen(&key, &remote(5, 2000), false), Seen::Newer);
    record.files.get_mut(&key).unwrap().hidden = true;
    assert_eq!(record.seen(&key, &remote(5, 2000), false), Seen::Got);
    let dir = scratch("record");
    let path = dir.join("r.json");
    std::fs::write(&path, "{kaputt").unwrap();
    assert_eq!(super::record::load_from(&path), Record::default());
    assert!(dir.join("r.defekt.json").exists());
}

#[test]
fn putting_entries_returns_what_undo_needs() {
    let key = format!("test|{}", uuid::Uuid::new_v4());
    let got = Got { modified: 5, size: 1, path: "a".into(), at: 2, hidden: false };
    assert_eq!(super::record::put(vec![(key.clone(), Some(got.clone()))]), vec![(key.clone(), None)]);
    assert!(super::record::with(|r| r.files.get(&key) == Some(&got)));
    assert_eq!(super::record::put(vec![(key.clone(), None)]), vec![(key.clone(), Some(got))]);
    assert!(super::record::with(|r| !r.files.contains_key(&key)));
}

fn module(id: &str, semester: &str, links: &[&str]) -> Module {
    Module { id: id.into(), code: id.to_uppercase(), semester: semester.into(), links: links.iter().map(|a| ModuleLink { address: a.to_string(), ..Default::default() }).collect(), ..Default::default() }
}

#[test]
fn a_course_maps_to_the_module_that_links_it() {
    let config = StudyConfig {
        modules: vec![
            module("ana-alt", "ws25", &["https://moodle.beispiel.de/course/view.php?id=1234"]),
            module("ana", "ws26", &["moodle.beispiel.de/course/view.php?id=1234&section=2"]),
            module("la", "ws26", &["https://www.moodle.beispiel.de/course/view.php?id=1240"]),
            module("fremd", "ws26", &["https://moodle.andere-uni.de/course/view.php?id=55", "https://moodle.beispiel.de/mod/resource/view.php?id=55"]),
        ],
        ..Default::default()
    };
    let s = site();
    assert_eq!(module_for(&config, &s, 1234, Some("ws26")).map(|m| m.id.as_str()), Some("ana"));
    assert_eq!(module_for(&config, &s, 1234, Some("ws25")).map(|m| m.id.as_str()), Some("ana-alt"));
    assert_eq!(module_for(&config, &s, 1234, None).map(|m| m.id.as_str()), Some("ana"));
    assert_eq!(module_for(&config, &s, 1240, Some("ws26")).map(|m| m.id.as_str()), Some("la"));
    assert_eq!(module_for(&config, &s, 55, Some("ws26")), None);
    assert_eq!(module_for(&config, &s, 999, Some("ws26")), None);
    assert!(linked_anywhere(&config));
    assert!(!linked_anywhere(&StudyConfig::default()));
    assert_eq!(guess_site(None, Some(&config)).as_deref(), Some("https://moodle.beispiel.de"));
    assert_eq!(guess_site(Some("https://lms.beispiel.de/m/calendar/export_execute.php?a=1"), Some(&config)).as_deref(), Some("https://lms.beispiel.de/m"));
    assert_eq!(guess_site(Some("https://kalender.example.org/feed.ics"), None), None);
    assert_eq!(activity_url(&s, &RemoteFile { module: 9, kind: "folder".into(), course: 3, ..Default::default() }), "https://moodle.beispiel.de/mod/folder/view.php?id=9");
    assert_eq!(activity_url(&s, &RemoteFile { course: 3, ..Default::default() }), "https://moodle.beispiel.de/course/view.php?id=3");
}

#[test]
fn file_addresses_get_the_key_only_on_the_same_server() {
    let client = Client::new(site(), "k3y".into());
    assert_eq!(client.file_url("https://moodle.beispiel.de/pluginfile.php/22/mod_folder/content/0/a.pdf?forcedownload=1").unwrap(), "https://moodle.beispiel.de/webservice/pluginfile.php/22/mod_folder/content/0/a.pdf?forcedownload=1&token=k3y");
    assert_eq!(client.file_url("https://moodle.beispiel.de/webservice/pluginfile.php/1/a.pdf?token=old").unwrap(), "https://moodle.beispiel.de/webservice/pluginfile.php/1/a.pdf?token=k3y");
    assert_eq!(client.file_url("https://evil.example.org/pluginfile.php/1/a.pdf"), None);
    assert_eq!(client.file_url("http://moodle.beispiel.de/pluginfile.php/1/a.pdf"), None);
    assert_eq!(client.file_url("kein link"), None);
}

#[test]
fn the_key_file_is_private_and_never_printed() {
    let dir = scratch("account");
    let path = dir.join("moodle-key.json");
    let account = super::account::Account { site: "https://moodle.beispiel.de".into(), token: "geheimer-schluessel".into(), sitename: "M".into(), user: 4 };
    super::account::save_to(&path, &account).unwrap();
    assert_eq!(super::account::load_from(&path), Some(account.clone()));
    assert!(!format!("{account:?}").contains("geheimer-schluessel"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    super::account::save_to(&path, &super::account::Account { token: "zweiter".into(), ..account }).unwrap();
    assert_eq!(super::account::load_from(&path).unwrap().token, "zweiter");
    std::fs::write(&path, r#"{"site":"x","token":"  "}"#).unwrap();
    assert_eq!(super::account::load_from(&path), None);
}

fn server(spec: Spec) -> (Site, String) {
    let s = mock::start(spec).unwrap();
    (Site::parse(&s.address).unwrap(), s.address)
}

#[test]
fn mock_moodle_signs_in_lists_and_refuses_bad_keys() {
    let (site, _) = server(Spec::default());
    assert_eq!(login(&site, "student", "falsch"), Err(Error::WrongLogin));
    let token = login(&site, " student ", mock::PASSWORD).unwrap();
    assert_eq!(token, mock::TOKEN);
    let client = Client::new(site.clone(), token);
    let listing = client.listing(&AtomicBool::new(false)).unwrap();
    assert_eq!(listing.sitename, "Moodle der Beispiel-Uni");
    assert_eq!(listing.courses.len(), 3);
    assert_eq!(listing.files.len(), 12);
    assert!(listing.missed.is_empty());
    assert!(listing.files.iter().all(|f| f.kind == "resource" || f.kind == "folder"));
    let wrong = Client::new(site, "falscher-schluessel".into());
    let e = wrong.listing(&AtomicBool::new(false)).unwrap_err();
    assert_eq!(e, Error::KeyInvalid);
    assert!(!e.message().contains("falscher-schluessel"));
}

#[test]
fn mock_moodle_falls_back_to_the_dashboard_course_list() {
    let (site, _) = server(Spec { no_enrol: true, ..Default::default() });
    let listing = Client::new(site, mock::TOKEN.into()).listing(&AtomicBool::new(false)).unwrap();
    assert_eq!(listing.courses.len(), 3);
    assert_eq!(listing.files.len(), 12);
}

#[test]
fn mock_moodle_that_blocks_apps_says_so() {
    let (site, _) = server(Spec { blocked: true, ..Default::default() });
    assert_eq!(login(&site, mock::USER, mock::PASSWORD), Err(Error::Blocked));
    assert_eq!(Client::new(site, mock::TOKEN.into()).listing(&AtomicBool::new(false)), Err(Error::Blocked));
}

#[test]
fn a_dead_address_is_offline_not_an_error_wall() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let site = Site::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    assert_eq!(login(&site, "a", "b"), Err(Error::Offline));
    let (other, address) = server(Spec::default());
    let _ = other;
    assert_eq!(login(&Site::parse(&format!("{address}/nichts")).unwrap(), "a", "b"), Err(Error::NotMoodle));
}

#[test]
fn downloads_land_whole_and_never_replace_a_file() {
    let (site, _) = server(Spec::default());
    let client = Client::new(site, mock::TOKEN.into());
    let listing = client.listing(&AtomicBool::new(false)).unwrap();
    let dir = scratch("download");
    let file = listing.files.iter().find(|f| f.url.contains("/pluginfile.php/1/") && !f.url.contains("/webservice/")).unwrap();
    std::fs::write(dir.join(&file.name), b"meine Notizen").unwrap();
    let mut seen = 0;
    let path = client.download(file, &dir, &file.name, &AtomicBool::new(false), |n| seen = n).unwrap();
    assert_ne!(path, dir.join(&file.name));
    assert_eq!(std::fs::read(dir.join(&file.name)).unwrap(), b"meine Notizen");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), file.size);
    assert_eq!(seen, file.size);
    let second = client.download(file, &dir, &file.name, &AtomicBool::new(false), |_| {}).unwrap();
    assert_ne!(second, path);
    let left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert!(left.iter().all(|n| !n.ends_with(".schrumbi-part")), "{left:?}");
    assert_eq!(left.len(), 3);
}

#[test]
fn a_short_or_cancelled_download_leaves_nothing_behind() {
    let (site, _) = server(Spec { short: true, ..Default::default() });
    let client = Client::new(site.clone(), mock::TOKEN.into());
    let listing = client.listing(&AtomicBool::new(false)).unwrap();
    let dir = scratch("short");
    let first = listing.files.iter().find(|f| f.url.contains("/pluginfile.php/0/")).unwrap();
    assert_eq!(client.download(first, &dir, &first.name, &AtomicBool::new(false), |_| {}), Err(Error::Incomplete));
    let other = listing.files.iter().find(|f| f.url.contains("/pluginfile.php/3/")).unwrap();
    assert_eq!(client.download(other, &dir, &other.name, &AtomicBool::new(true), |_| {}), Err(Error::Cancelled));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let wrong = Client::new(site, "falsch".into());
    assert_eq!(wrong.download(other, &dir, &other.name, &AtomicBool::new(false), |_| {}), Err(Error::KeyInvalid));
    assert_eq!(client.download(other, &dir, "CON", &AtomicBool::new(false), |_| {}).map_err(|e| matches!(e, Error::File(_))), Err(true));
}

#[test]
fn two_thousand_files_list_quickly() {
    let (site, _) = server(Spec { courses: 12, files: 2000, ..Default::default() });
    let started = std::time::Instant::now();
    let listing = Client::new(site, mock::TOKEN.into()).listing(&AtomicBool::new(false)).unwrap();
    assert_eq!(listing.files.len(), 2000);
    assert_eq!(listing.courses.len(), 12);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let keys: std::collections::HashSet<String> = listing.files.iter().map(|f| f.key("s")).collect();
    assert_eq!(keys.len(), 2000);
}
