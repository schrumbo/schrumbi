//! Assignments of the mock Moodle: submissions, draft areas, comments and notifications that change as they would in Moodle.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::mock::Spec;

const USER: i64 = 42;
const TEACHER: i64 = 7;
const DAY: i64 = 86400;

#[derive(Clone, Default)]
struct Sub {
    status: &'static str,
    files: Vec<(String, Vec<u8>, i64)>,
    text: String,
    modified: i64,
    graded: bool,
    grade: String,
    feedback: String,
    feedback_files: Vec<(String, Vec<u8>)>,
    comments: Vec<(i64, i64, String, i64)>,
    waiting: usize,
    me_done: bool,
}

struct Def {
    id: i64,
    cmid: i64,
    course: i64,
    name: String,
    due: i64,
    cutoff: i64,
    opens: i64,
    files: Option<(u32, u64, &'static str)>,
    online: Option<u32>,
    team: bool,
    statement: bool,
    drafts: bool,
    offline: bool,
    extension: i64,
}

/// What the mock's assignments hold, changing with every call.
pub(crate) struct State {
    defs: Vec<Def>,
    subs: HashMap<i64, Sub>,
    drafts: HashMap<i64, Vec<(String, Vec<u8>)>>,
    next_item: i64,
    next_id: i64,
    notices: Vec<(i64, String, String, String, i64, bool)>,
    upload_failed: AtomicBool,
}

fn pdf(size: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n%Schrumbi mock\n".to_vec();
    while out.len() + 420 < size {
        out.extend_from_slice(b"% feedback\n");
    }
    let page = "BT /F1 24 Tf 72 720 Td (Beispiel) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

impl State {
    pub(crate) fn new(spec: &Spec, course_id: impl Fn(usize) -> i64) -> Self {
        let now = chrono::Utc::now().timestamp();
        let mut defs = Vec::new();
        let mut subs = HashMap::new();
        let courses = spec.courses.max(1);
        let total = if spec.courses == 0 { 0 } else { spec.tasks };
        for k in 0..total {
            let id = 9000 + k as i64;
            let cmid = 7000 + k as i64;
            let course = course_id(k % courses);
            let round = k / 9;
            let suffix = if round == 0 { String::new() } else { format!(" ({})", round + 1) };
            let base = Def { id, cmid, course, name: String::new(), due: 0, cutoff: 0, opens: 0, files: Some((3, 5 << 20, ".pdf")), online: None, team: false, statement: false, drafts: true, offline: false, extension: 0 };
            let (def, sub) = match k % 9 {
                0 => (Def { name: format!("Übungsblatt 5{suffix}"), due: now + 2 * DAY, statement: true, ..base }, None),
                1 => (
                    Def { name: format!("Übungsblatt 4{suffix}"), due: now - DAY, cutoff: now + 2 * DAY, ..base },
                    Some(Sub { status: "draft", files: vec![("Blatt4_Muster-M.pdf".into(), pdf(4000), now - 2 * DAY)], modified: now - 2 * DAY, ..Default::default() }),
                ),
                2 => (
                    Def { name: format!("Übungsblatt 3{suffix}"), due: now - 5 * DAY, ..base },
                    Some(Sub { status: "submitted", files: vec![("Blatt3_Muster-M.pdf".into(), pdf(5200), now - 6 * DAY)], modified: now - 6 * DAY, comments: vec![(500 + k as i64, TEACHER, "Bitte nächstes Mal den Namen aufs Blatt schreiben.".into(), now - 3 * DAY)], ..Default::default() }),
                ),
                3 => (
                    Def { name: format!("Übungsblatt 2{suffix}"), due: now - 12 * DAY, ..base },
                    Some(Sub {
                        status: "submitted",
                        files: vec![("Blatt2_Muster-M.pdf".into(), pdf(4800), now - 13 * DAY)],
                        modified: now - 13 * DAY,
                        graded: true,
                        grade: "1,7".into(),
                        feedback: "<p>Gut gelöst. Aufgabe 3b ist unvollständig.</p>".into(),
                        feedback_files: vec![("Korrektur Blatt 2.pdf".into(), pdf(9000))],
                        ..Default::default()
                    }),
                ),
                4 => (Def { name: format!("Projektbericht{suffix}"), due: now + 10 * DAY, team: true, online: Some(0), files: Some((5, 20 << 20, "document")), ..base }, Some(Sub { status: "new", waiting: 1, ..Default::default() })),
                5 => (Def { name: format!("Essay{suffix}"), due: now + 5 * DAY, files: None, online: Some(300), extension: now + 7 * DAY, ..base }, None),
                6 => (Def { name: format!("Altes Blatt{suffix}"), due: now - 20 * DAY, cutoff: now - 18 * DAY, ..base }, None),
                7 => (Def { name: format!("Referat{suffix}"), due: now + 14 * DAY, files: None, offline: true, ..base }, None),
                _ => (Def { name: format!("Übungsblatt 6{suffix}"), due: now + 9 * DAY, opens: now + 2 * DAY, drafts: false, ..base }, None),
            };
            if let Some(s) = sub {
                subs.insert(id, s);
            }
            defs.push(def);
        }
        let first = defs.iter().find(|d| d.id % 9 == 3).map_or(0, |d| d.cmid);
        let notices = if total == 0 {
            Vec::new()
        } else {
            vec![
                (1, "Feedback zu Übungsblatt 2".to_string(), "Deine Abgabe wurde bewertet.".to_string(), format!("/mod/assign/view.php?id={first}"), now - 2 * DAY, false),
                (2, "Neue Ankündigung in Analysis 1".to_string(), "Die Übung am Freitag fällt aus.".to_string(), "/mod/forum/discuss.php?d=3".to_string(), now - 3600, false),
            ]
        };
        Self { defs, subs, drafts: HashMap::new(), next_item: 100_000, next_id: 1000, notices, upload_failed: AtomicBool::new(false) }
    }

    fn def(&self, id: i64) -> Option<&Def> {
        self.defs.iter().find(|d| d.id == id)
    }
}

fn exception(code: &str, message: &str) -> Value {
    json!({ "exception": "moodle_exception", "errorcode": code, "message": message })
}

fn access_denied() -> Value {
    json!({ "exception": "webservice_access_exception", "errorcode": "accessexception", "message": "Access control exception" })
}

fn file_json(base: &str, area: &str, assign: i64, name: &str, size: usize, time: i64) -> Value {
    let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
    json!({ "filename": name, "filepath": "/", "filesize": size, "fileurl": format!("{base}/webservice/pluginfile.php/1/{area}/{assign}/{encoded}"), "timemodified": time, "mimetype": "application/pdf" })
}

fn assignment_json(d: &Def) -> Value {
    let mut configs = Vec::new();
    if let Some((count, bytes, types)) = d.files {
        configs.push(json!({ "plugin": "file", "subtype": "assignsubmission", "name": "enabled", "value": "1" }));
        configs.push(json!({ "plugin": "file", "subtype": "assignsubmission", "name": "maxfilesubmissions", "value": count.to_string() }));
        configs.push(json!({ "plugin": "file", "subtype": "assignsubmission", "name": "maxsubmissionsizebytes", "value": bytes.to_string() }));
        configs.push(json!({ "plugin": "file", "subtype": "assignsubmission", "name": "filetypeslist", "value": types }));
    }
    if let Some(limit) = d.online {
        configs.push(json!({ "plugin": "onlinetext", "subtype": "assignsubmission", "name": "enabled", "value": "1" }));
        configs.push(json!({ "plugin": "onlinetext", "subtype": "assignsubmission", "name": "wordlimitenabled", "value": if limit > 0 { "1" } else { "0" } }));
        configs.push(json!({ "plugin": "onlinetext", "subtype": "assignsubmission", "name": "wordlimit", "value": limit.to_string() }));
    }
    configs.push(json!({ "plugin": "comments", "subtype": "assignsubmission", "name": "enabled", "value": "1" }));
    json!({
        "id": d.id, "cmid": d.cmid, "course": d.course, "name": d.name,
        "nosubmissions": i64::from(d.offline), "submissiondrafts": i64::from(d.drafts),
        "duedate": d.due, "cutoffdate": d.cutoff, "allowsubmissionsfromdate": d.opens, "gradingduedate": 0,
        "teamsubmission": i64::from(d.team), "requireallteammemberssubmit": i64::from(d.team),
        "requiresubmissionstatement": i64::from(d.statement),
        "submissionstatement": if d.statement { "<p>Ich versichere, dass ich die Arbeit selbstständig angefertigt habe.</p>" } else { "" },
        "timemodified": d.due - 30 * DAY, "configs": configs,
        "intro": format!("<p>Bearbeite alle Aufgaben von <strong>{}</strong>.</p><p>Abgabe als PDF.</p>", d.name), "introformat": 1,
        "introattachments": [],
    })
}

fn status_json(state: &State, d: &Def, base: &str) -> Value {
    let now = chrono::Utc::now().timestamp();
    let sub = state.subs.get(&d.id).cloned().unwrap_or_else(|| Sub { status: "new", ..Default::default() });
    let past_cutoff = d.cutoff > 0 && now > d.cutoff.max(d.extension);
    let open = d.opens <= now && !past_cutoff && !d.offline;
    let can_edit = open && sub.status != "submitted" && !sub.graded;
    let files: Vec<Value> = sub.files.iter().map(|(n, b, t)| file_json(base, "assignsubmission_file/submission_files", d.id, n, b.len(), *t)).collect();
    let mut plugins = vec![json!({ "type": "file", "name": "Dateiabgabe", "fileareas": [{ "area": "submission_files", "files": files }] })];
    if d.online.is_some() {
        plugins.push(json!({ "type": "onlinetext", "name": "Texteingabe online", "editorfields": [{ "name": "onlinetext", "description": "Texteingabe", "text": sub.text, "format": 1 }] }));
    }
    plugins.push(json!({ "type": "comments", "name": "Abgabekommentare" }));
    let submission = json!({ "id": 3000 + d.id, "userid": USER, "attemptnumber": 0, "timecreated": sub.modified, "timemodified": sub.modified, "status": sub.status, "groupid": 0, "assignment": d.id, "latest": 1, "plugins": plugins });
    let mut last = json!({
        "submissionsenabled": !d.offline, "locked": false, "graded": sub.graded, "canedit": can_edit, "caneditowner": can_edit,
        "cansubmit": can_edit && d.drafts && sub.status == "draft", "extensionduedate": if d.extension > 0 { Value::from(d.extension) } else { Value::Null },
        "blindmarking": false, "gradingstatus": if sub.graded { "graded" } else { "notgraded" }, "usergroups": [],
    });
    if d.team {
        last["teamsubmission"] = submission;
        last["submissiongroup"] = json!(5);
        let me = (!sub.me_done).then_some(42_i64);
        last["submissiongroupmemberswhoneedtosubmit"] = json!(me.into_iter().chain((0..sub.waiting).map(|i| 43 + i as i64)).collect::<Vec<_>>());
    } else {
        last["submission"] = submission;
    }
    let mut out = json!({ "lastattempt": last, "warnings": [] });
    if sub.graded {
        let ffiles: Vec<Value> = sub.feedback_files.iter().map(|(n, b)| file_json(base, "assignfeedback_file/feedback_files", d.id, n, b.len(), now - DAY)).collect();
        out["feedback"] = json!({
            "grade": { "id": 1, "assignment": d.id, "userid": USER, "grade": "1.70000", "timemodified": now - 2 * DAY, "grader": TEACHER },
            "gradefordisplay": sub.grade, "gradeddate": now - 2 * DAY,
            "plugins": [
                { "type": "comments", "name": "Feedback als Kommentar", "editorfields": [{ "name": "comments", "text": sub.feedback, "format": 1 }] },
                { "type": "file", "name": "Feedbackdateien", "fileareas": [{ "area": "feedback_files", "files": ffiles }] }
            ]
        });
    }
    out
}

fn comments_json(sub: &Sub) -> Value {
    let list: Vec<Value> = sub
        .comments
        .iter()
        .map(|(id, user, content, time)| json!({ "id": id, "content": format!("<p>{content}</p>"), "format": 1, "timecreated": time, "userid": user, "fullname": if *user == USER { "Muster-M" } else { "Dr. Beispiel" }, "delete": *user == USER }))
        .collect();
    json!({ "comments": list, "count": list.len(), "perpage": 15, "canpost": true, "warnings": [] })
}

/// Answers one web-service function about assignments; `None` when it is none of them.
pub(crate) fn function(name: &str, params: &HashMap<String, String>, spec: &Spec, base: &str, state: &mut State) -> Option<Value> {
    let get = |k: &str| params.get(k).map(String::as_str).unwrap_or_default();
    let num = |k: &str| get(k).parse::<i64>().unwrap_or(0);
    let assign_fn = name.starts_with("mod_assign_");
    if assign_fn && spec.assign_off {
        return Some(access_denied());
    }
    Some(match name {
        "mod_assign_get_assignments" => {
            let wanted: Vec<i64> = params.iter().filter(|(k, _)| k.starts_with("courseids[")).filter_map(|(_, v)| v.parse().ok()).collect();
            let mut by_course: Vec<(i64, Vec<Value>)> = Vec::new();
            for d in state.defs.iter().filter(|d| wanted.is_empty() || wanted.contains(&d.course)) {
                match by_course.iter_mut().find(|(c, _)| *c == d.course) {
                    Some((_, list)) => list.push(assignment_json(d)),
                    None => by_course.push((d.course, vec![assignment_json(d)])),
                }
            }
            json!({ "courses": by_course.into_iter().map(|(c, a)| json!({ "id": c, "fullname": format!("Kurs {c}"), "assignments": a })).collect::<Vec<_>>(), "warnings": [] })
        }
        "mod_assign_get_submission_status" => match state.def(num("assignid")) {
            Some(d) => status_json(state, d, base),
            None => exception("invalidrecord", "Datensatz kann nicht gefunden werden"),
        },
        "mod_assign_save_submission" => {
            let id = num("assignmentid");
            let Some(d) = state.def(id) else { return Some(exception("invalidrecord", "Datensatz kann nicht gefunden werden")) };
            let now = chrono::Utc::now().timestamp();
            if d.opens > now || (d.cutoff > 0 && now > d.cutoff.max(d.extension)) {
                return Some(json!([{ "item": "assign", "itemid": id, "warningcode": "couldnotsavesubmission", "message": "Die Abgabe ist geschlossen." }]));
            }
            let drafts = d.drafts;
            let takes_files = d.files.is_some();
            let online = d.online.is_some();
            let sub = state.subs.entry(id).or_insert_with(|| Sub { status: "new", ..Default::default() });
            if sub.status == "submitted" || sub.graded {
                return Some(json!([{ "item": "assign", "itemid": id, "warningcode": "couldnotsavesubmission", "message": "Die Abgabe kann nicht mehr geändert werden." }]));
            }
            if takes_files {
                let item = num("plugindata[files_filemanager]");
                let mut files: Vec<(String, Vec<u8>, i64)> = state.drafts.remove(&item).unwrap_or_default().into_iter().map(|(n, b)| (n, b, now)).collect();
                if spec.save_mismatch {
                    files.pop();
                }
                let sub = state.subs.get_mut(&id).expect("just inserted");
                sub.files = files;
            }
            let sub = state.subs.get_mut(&id).expect("just inserted");
            if online {
                sub.text = get("plugindata[onlinetext_editor][text]").to_string();
            }
            sub.modified = now;
            sub.status = if drafts { "draft" } else { "submitted" };
            json!([])
        }
        "mod_assign_submit_for_grading" => {
            let id = num("assignmentid");
            let Some(d) = state.def(id) else { return Some(exception("invalidrecord", "Datensatz kann nicht gefunden werden")) };
            if d.statement && get("acceptsubmissionstatement") != "1" {
                return Some(json!([{ "item": "assign", "itemid": id, "warningcode": "submissionstatementrequired", "message": "Sie müssen die Erklärung bestätigen." }]));
            }
            let team = d.team;
            let cmid = d.cmid;
            let name = d.name.clone();
            let now = chrono::Utc::now().timestamp();
            let comment_id = state.next_id;
            state.next_id += 1;
            let Some(sub) = state.subs.get_mut(&id).filter(|s| !s.files.is_empty() || !s.text.trim().is_empty()) else {
                return Some(json!([{ "item": "assign", "itemid": id, "warningcode": "submissionempty", "message": "Die Abgabe ist leer." }]));
            };
            if team && sub.waiting > 0 {
                sub.me_done = true;
                sub.status = "draft";
            } else {
                sub.status = "submitted";
            }
            sub.modified = now;
            if sub.status == "submitted" {
                sub.comments.push((comment_id, TEACHER, "Danke, ist angekommen.".into(), now + 1));
                state.notices.insert(0, (comment_id, format!("Neuer Kommentar zu {name}"), "Danke, ist angekommen.".into(), format!("/mod/assign/view.php?id={cmid}"), now + 1, false));
            }
            json!([])
        }
        "mod_assign_remove_submission" if spec.remove_off => exception("invalidrecord", "Can't find data record in database table external_functions."),
        "mod_assign_remove_submission" => {
            let id = num("assignid");
            match state.subs.get_mut(&id) {
                Some(s) if s.status == "submitted" || s.graded => json!({ "status": false, "warnings": [{ "item": "assign", "itemid": id, "warningcode": "submissionnotremovable", "message": "Die Abgabe kann nicht entfernt werden." }] }),
                Some(s) => {
                    s.files.clear();
                    s.text.clear();
                    s.status = "new";
                    json!({ "status": true, "warnings": [] })
                }
                None => json!({ "status": true, "warnings": [] }),
            }
        }
        "core_comment_get_comments" | "core_comment_add_comments" if spec.comments_off => access_denied(),
        "core_comment_get_comments" => {
            let item = num("itemid");
            match state.subs.get(&(item - 3000)) {
                Some(s) => comments_json(s),
                None => json!({ "comments": [], "count": 0, "perpage": 15, "canpost": true, "warnings": [] }),
            }
        }
        "core_comment_add_comments" => {
            let item = num("comments[0][itemid]");
            let content = get("comments[0][content]").to_string();
            let id = state.next_id;
            state.next_id += 1;
            let now = chrono::Utc::now().timestamp();
            let sub = state.subs.entry(item - 3000).or_insert_with(|| Sub { status: "new", ..Default::default() });
            sub.comments.push((id, USER, content.clone(), now));
            json!([{ "id": id, "content": format!("<p>{content}</p>"), "format": 1, "timecreated": now, "userid": USER, "fullname": "Muster-M", "delete": true }])
        }
        "message_popup_get_popup_notifications" | "core_message_mark_notification_read" if spec.notices_off => access_denied(),
        "message_popup_get_popup_notifications" => {
            let list: Vec<Value> = state
                .notices
                .iter()
                .map(|(id, subject, text, url, time, read)| json!({ "id": id, "useridfrom": TEACHER, "useridto": USER, "subject": subject, "shortenedsubject": subject, "text": text, "smallmessage": text, "fullmessage": text, "contexturl": format!("{base}{url}"), "timecreated": time, "timeread": if *read { Value::from(*time) } else { Value::Null }, "read": read, "component": "mod_assign", "eventtype": "assign_notification" }))
                .collect();
            json!({ "notifications": list, "unreadcount": state.notices.iter().filter(|n| !n.5).count() })
        }
        "core_message_mark_notification_read" => {
            let id = num("notificationid");
            for n in state.notices.iter_mut().filter(|n| n.0 == id) {
                n.5 = true;
            }
            json!({ "notificationid": id, "warnings": [] })
        }
        "core_calendar_get_calendar_events" => {
            let events: Vec<Value> = state.defs.iter().filter(|d| d.due > 0).map(|d| json!({ "id": 80000 + d.id, "name": format!("{} ist fällig", d.name), "modulename": "assign", "instance": d.id, "eventtype": "due", "timestart": d.due, "courseid": d.course })).collect();
            json!({ "events": events, "warnings": [] })
        }
        _ => return None,
    })
}

/// Takes an upload to `webservice/upload.php`; answers what Moodle answers.
pub(crate) fn upload(params: &HashMap<String, String>, files: Vec<(String, Vec<u8>)>, spec: &Spec, state: &mut State) -> Value {
    if params.get("token").map(String::as_str) != Some(super::mock::TOKEN) {
        return json!({ "error": "Ungültiges Token", "errorcode": "invalidtoken" });
    }
    if spec.upload_fail && files.iter().any(|(n, _)| n.contains("kaputt")) && !state.upload_failed.swap(true, Ordering::Relaxed) {
        return json!({ "error": "Die Datei konnte nicht gespeichert werden.", "errorcode": "upload_error_partial" });
    }
    let Some((name, bytes)) = files.into_iter().next() else { return json!({ "error": "Keine Datei", "errorcode": "nofile" }) };
    let name: String = name.chars().filter(|c| !c.is_control() && !"&<>\"`|':\\/".contains(*c)).collect();
    let mut item: i64 = params.get("itemid").and_then(|v| v.parse().ok()).unwrap_or(0);
    if item <= 0 {
        state.next_item += 1;
        item = state.next_item;
    }
    let area = state.drafts.entry(item).or_default();
    area.retain(|(n, _)| n != &name);
    area.push((name.clone(), bytes));
    json!([{ "component": "user", "contextid": 5, "userid": USER.to_string(), "filearea": "draft", "filename": name, "filepath": "/", "itemid": item, "license": "unknown", "author": "Muster-M", "source": "" }])
}

/// A submission or feedback file the mock keeps, for `pluginfile.php`.
pub(crate) fn file(path: &str, state: &State) -> Option<Vec<u8>> {
    let mut parts = path.trim_start_matches('/').split('/').skip(3);
    let (component, area, assign, name) = (parts.next()?, parts.next()?, parts.next()?.parse::<i64>().ok()?, parts.next()?);
    let name: String = url::form_urlencoded::parse(format!("n={name}").as_bytes()).next().map(|(_, v)| v.into_owned())?;
    let sub = state.subs.get(&assign)?;
    match (component, area) {
        ("assignsubmission_file", "submission_files") => sub.files.iter().find(|f| f.0 == name).map(|f| f.1.clone()),
        ("assignfeedback_file", "feedback_files") => sub.feedback_files.iter().find(|f| f.0 == name).map(|f| f.1.clone()),
        _ => None,
    }
}

type Files = Vec<(String, Vec<u8>)>;

/// The parts of a `multipart/form-data` body: fields and files.
pub(crate) fn multipart(body: &[u8], content_type: &str) -> (HashMap<String, String>, Files) {
    let mut fields = HashMap::new();
    let mut files = Vec::new();
    let Some(boundary) = content_type.split(';').find_map(|p| p.trim().strip_prefix("boundary=")) else { return (fields, files) };
    let marker = format!("--{}", boundary.trim_matches('"'));
    let marker = marker.as_bytes();
    let mut rest = body;
    while let Some(start) = find(rest, marker) {
        rest = &rest[start + marker.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        let rest_trim = rest.strip_prefix(b"\r\n").unwrap_or(rest);
        let Some(head_end) = find(rest_trim, b"\r\n\r\n") else { break };
        let head = String::from_utf8_lossy(&rest_trim[..head_end]).lines().find(|l| l.to_lowercase().starts_with("content-disposition")).unwrap_or_default().to_string();
        let content = &rest_trim[head_end + 4..];
        let end = find(content, marker).unwrap_or(content.len());
        let value = content[..end].strip_suffix(b"\r\n").unwrap_or(&content[..end]);
        let attr = |key: &str| head.split(';').find_map(|p| p.trim().strip_prefix(&format!("{key}=")).map(|v| v.trim_matches('"').to_string()));
        match (attr("name"), attr("filename")) {
            (_, Some(filename)) => files.push((filename, value.to_vec())),
            (Some(name), None) => {
                fields.insert(name, String::from_utf8_lossy(value).to_string());
            }
            _ => {}
        }
        rest = &content[end..];
    }
    (fields, files)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}
