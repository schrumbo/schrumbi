//! Moodle assignments: what is due, where a submission stands, comments, feedback and Moodle's own notifications.
//! Every call blocks and belongs on a background thread. What was seen last is kept outside the study folder.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Client, Error, int, net, reachable, text};
use crate::core::i18n::{tr, trf};

/// Which files an assignment takes; zero means Moodle sets no limit of its own.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileRules {
    pub max_count: u32,
    pub max_bytes: u64,
    /// Extensions with their dot, lower case; empty takes every type.
    pub types: Vec<String>,
    /// Type groups Moodle named that Schrumbi does not know; then Moodle decides.
    pub unknown_types: bool,
}

/// One assignment of a course.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: i64,
    pub cmid: i64,
    pub course: i64,
    pub name: String,
    /// The description as plain text.
    pub intro: String,
    pub due: i64,
    pub cutoff: i64,
    pub opens: i64,
    pub team: bool,
    pub team_all: bool,
    /// A submission stays a draft until the user hands it in.
    pub drafts: bool,
    /// The statement to accept before handing in; empty when none is asked.
    pub statement: String,
    pub files: Option<FileRules>,
    pub online_text: bool,
    pub word_limit: u32,
    pub comments: bool,
    /// Nothing is handed in through Moodle, e.g. a talk.
    pub offline: bool,
    pub modified: i64,
    pub attachments: Vec<SubFile>,
}

/// A file of a submission, of the feedback or of the assignment itself.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SubFile {
    pub name: String,
    pub size: u64,
    pub modified: i64,
    pub url: String,
    pub mime: String,
}

/// Where the submission stands in Moodle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    #[default]
    New,
    Draft,
    Submitted,
    Reopened,
}

/// The teacher's answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Feedback {
    /// The grade as Moodle shows it, e.g. `8,00 / 10,00`; empty when only words came.
    pub grade: String,
    pub raw: Option<String>,
    pub text: String,
    pub files: Vec<SubFile>,
    pub at: i64,
}

/// The user's submission and what came back.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub submission: i64,
    pub stage: Stage,
    pub files: Vec<SubFile>,
    pub text: String,
    pub modified: i64,
    pub can_edit: bool,
    pub can_submit: bool,
    pub locked: bool,
    pub graded: bool,
    pub extension: i64,
    /// Group members who still have to hand in, for group submissions that need everyone.
    pub waiting: Vec<i64>,
    /// In a group that needs everyone: this user's part is in, while the group's is not yet.
    pub handed_in: bool,
    pub group: bool,
    pub feedback: Option<Feedback>,
    pub fetched: i64,
}

impl Status {
    /// Whether Moodle holds anything for this submission: a draft, a hand-in, files or text.
    pub fn holds_something(&self) -> bool {
        self.stage != Stage::New || !self.files.is_empty() || !self.text.trim().is_empty()
    }

    /// Group members still to hand in.
    pub fn waiting_for(&self) -> usize {
        self.waiting.len()
    }

    /// Marks this user's part of a group submission as in once Moodle no longer waits for them.
    pub fn settle(&mut self, user: i64) {
        self.handed_in = self.group && self.stage != Stage::Submitted && !self.waiting.is_empty() && user > 0 && !self.waiting.contains(&user);
    }
}

/// One comment on a submission.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Comment {
    pub id: i64,
    pub author: String,
    pub text: String,
    pub at: i64,
    pub mine: bool,
}

/// A notification from Moodle itself.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Notice {
    pub id: i64,
    pub subject: String,
    pub text: String,
    pub at: i64,
    pub read: bool,
    pub url: String,
    pub component: String,
}

/// What a piece of news is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Comment,
    Feedback,
    Grade,
    NewTask,
    Changed,
    DueSoon,
    Moodle,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::Comment, Kind::Feedback, Kind::Grade, Kind::NewTask, Kind::Changed, Kind::DueSoon, Kind::Moodle];

    /// The settings key that switches this kind off.
    pub fn key(self) -> &'static str {
        match self {
            Kind::Comment => "comment",
            Kind::Feedback => "feedback",
            Kind::Grade => "grade",
            Kind::NewTask => "new",
            Kind::Changed => "changed",
            Kind::DueSoon => "due",
            Kind::Moodle => "moodle",
        }
    }

    /// Whether a system notification is shown for this kind unless the user said otherwise.
    pub fn alerts_by_default(self) -> bool {
        matches!(self, Kind::Comment | Kind::Feedback | Kind::Grade)
    }

    pub fn label(self) -> String {
        match self {
            Kind::Comment => tr("Kommentare"),
            Kind::Feedback => tr("Feedback"),
            Kind::Grade => tr("Noten"),
            Kind::NewTask => tr("Neue Aufgaben"),
            Kind::Changed => tr("Geänderte Fristen"),
            Kind::DueSoon => tr("Bald fällig"),
            Kind::Moodle => tr("Mitteilungen aus Moodle"),
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Kind::Comment => "message-circle",
            Kind::Feedback => "message-square-text",
            Kind::Grade => "award",
            Kind::NewTask => "file-plus",
            Kind::Changed => "calendar-clock",
            Kind::DueSoon => "clock",
            Kind::Moodle => "bell",
        }
    }
}

/// One thing that changed in Moodle since the last look.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct News {
    /// Stable across checks, so the same news never comes twice.
    pub key: String,
    pub kind: Option<Kind>,
    pub task: i64,
    pub title: String,
    pub line: String,
    pub at: i64,
    pub read: bool,
    /// For Moodle's own notifications: its id and the page it points at.
    pub notice: i64,
    pub url: String,
}

/// Everything known about the assignments at the last look.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub site: String,
    pub user: i64,
    pub fetched: i64,
    pub tasks: Vec<Task>,
    pub status: BTreeMap<i64, Status>,
    pub comments: BTreeMap<i64, Vec<Comment>>,
    pub notices: Vec<Notice>,
    /// Calendar event id of a due date to its assignment, so a subscribed Moodle calendar never shows it twice.
    pub events: BTreeMap<i64, i64>,
    pub news: Vec<News>,
    /// Functions the university switched off.
    pub missing: BTreeSet<String>,
    /// Due dates already announced as near: task id to the due date announced.
    pub announced: BTreeMap<i64, i64>,
    #[serde(skip)]
    pub trouble: Trouble,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Trouble {
    pub statuses: usize,
    pub notices: bool,
    pub calendar: bool,
}

/// What the user can do with a task right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Submissions open later.
    NotYet,
    Open,
    Draft,
    Submitted,
    Graded,
    /// The cut-off passed without a submission, or Moodle locked it.
    Closed,
    /// Nothing is handed in through Moodle.
    Offline,
}

impl Task {
    /// The due date that counts for this user: an extension wins.
    pub fn due_for(&self, status: Option<&Status>) -> i64 {
        status.map_or(self.due, |s| if s.extension > 0 { s.extension.max(self.due) } else { self.due })
    }

    pub fn takes_files(&self) -> bool {
        self.files.as_ref().is_some_and(|f| f.max_count > 0)
    }

    pub fn phase(&self, status: Option<&Status>, now: i64) -> Phase {
        if self.offline || (!self.takes_files() && !self.online_text) {
            return if status.is_some_and(|s| s.graded || s.feedback.as_ref().is_some_and(|f| !f.grade.is_empty())) { Phase::Graded } else { Phase::Offline };
        }
        let Some(s) = status else {
            return if self.opens > now { Phase::NotYet } else if self.cutoff > 0 && now > self.cutoff { Phase::Closed } else { Phase::Open };
        };
        if s.graded || s.feedback.as_ref().is_some_and(|f| !f.grade.is_empty()) {
            return Phase::Graded;
        }
        match s.stage {
            Stage::Submitted => Phase::Submitted,
            _ if s.handed_in => Phase::Submitted,
            _ if self.opens > now => Phase::NotYet,
            _ if s.locked || (!s.can_edit && self.cutoff > 0 && now > self.cutoff.max(s.extension)) => Phase::Closed,
            _ if !s.can_edit && s.stage == Stage::New && self.cutoff > 0 && now > self.cutoff => Phase::Closed,
            Stage::Draft if !s.files.is_empty() || !s.text.trim().is_empty() => Phase::Draft,
            _ => Phase::Open,
        }
    }

    /// Whether the due date passed and the work can still be handed in.
    pub fn late(&self, status: Option<&Status>, now: i64) -> bool {
        let due = self.due_for(status);
        due > 0 && now > due && matches!(self.phase(status, now), Phase::Open | Phase::Draft)
    }
}

impl Snapshot {
    pub fn task(&self, id: i64) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn task_by_cmid(&self, cmid: i64) -> Option<&Task> {
        self.tasks.iter().find(|t| t.cmid == cmid)
    }

    pub fn unread(&self) -> usize {
        self.news.iter().filter(|n| !n.read).count()
    }

    /// Whether `function` is known to be switched off.
    pub fn lacks(&self, function: &str) -> bool {
        self.missing.contains(function)
    }
}

pub(super) fn html_text(html: &str) -> String {
    static BREAK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>|</(li|tr)>").expect("break pattern"));
    static PARAGRAPH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</(p|div|h[1-6]|ul|ol|table)>").expect("paragraph pattern"));
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<li[^>]*>").expect("item pattern"));
    static DROP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<(script|style)[^>]*>.*?</(script|style)>").expect("drop pattern"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").expect("tag pattern"));
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#(x[0-9a-fA-F]+|[0-9]+);").expect("entity pattern"));
    let text = DROP.replace_all(html, "");
    let text = PARAGRAPH.replace_all(&text, "\n\n");
    let text = BREAK.replace_all(&text, "\n");
    let text = ITEM.replace_all(&text, "• ");
    let text = TAG.replace_all(&text, "");
    let text = NUMBER.replace_all(&text, |c: &regex::Captures| {
        let raw = &c[1];
        let code = raw.strip_prefix('x').map_or_else(|| raw.parse().ok(), |hex| u32::from_str_radix(hex, 16).ok());
        code.and_then(char::from_u32).map(String::from).unwrap_or_default()
    });
    let text = text.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&");
    let mut out = String::new();
    let mut blank = 0;
    for line in text.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        out.push_str(line.trim_start_matches(char::is_whitespace));
        blank = 0;
    }
    out
}

/// Plain text written by the user, as Moodle's editor wants it.
pub fn text_html(text: &str) -> String {
    let escaped = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    escaped.split("\n\n").filter(|p| !p.trim().is_empty()).map(|p| format!("<p>{}</p>", p.trim().replace('\n', "<br>"))).collect()
}

fn files_in(v: Option<&Value>) -> Vec<SubFile> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|f| !text(f, "filename").trim().is_empty() && text(f, "filename") != ".")
        .map(|f| SubFile { name: text(f, "filename"), size: int(f, "filesize").max(0) as u64, modified: int(f, "timemodified"), url: text(f, "fileurl"), mime: text(f, "mimetype") })
        .collect()
}

fn type_group(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "document" => &[".doc", ".docx", ".odt", ".pdf", ".rtf", ".txt", ".epub", ".odm", ".ott", ".dot", ".dotx", ".pages"],
        "image" => &[".png", ".jpg", ".jpeg", ".gif", ".bmp", ".svg", ".tif", ".tiff", ".webp", ".heic", ".ico", ".psd"],
        "web_image" => &[".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp"],
        "archive" => &[".zip", ".7z", ".tar", ".tgz", ".gz", ".rar", ".bz2", ".xz"],
        "spreadsheet" => &[".xls", ".xlsx", ".ods", ".csv", ".xlsm", ".numbers"],
        "presentation" => &[".ppt", ".pptx", ".odp", ".key", ".pps", ".ppsx"],
        "audio" => &[".mp3", ".m4a", ".wav", ".ogg", ".aac", ".flac", ".oga"],
        "video" => &[".mp4", ".mov", ".m4v", ".avi", ".webm", ".mkv", ".wmv"],
        "html_audio" => &[".mp3", ".m4a", ".ogg", ".oga", ".wav", ".aac"],
        "web_video" => &[".mp4", ".webm", ".m4v", ".ogv"],
        "html_video" => &[".mp4", ".webm", ".ogv", ".m4v"],
        "web_file" => &[".html", ".htm", ".css", ".js", ".xhtml"],
        "sourcecode" => &[".c", ".cpp", ".h", ".java", ".py", ".js", ".rs", ".cs", ".php", ".rb", ".swift", ".kt", ".go", ".m", ".sql", ".sh"],
        "application/pdf" => &[".pdf"],
        _ => return None,
    })
}

fn parse_types(raw: &str) -> (Vec<String>, bool) {
    let mut types = BTreeSet::new();
    let mut unknown = false;
    for part in raw.split([',', ';', ' ']).map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()) {
        if part == "*" {
            return (Vec::new(), false);
        }
        if let Some(ext) = part.strip_prefix('.') {
            types.insert(format!(".{ext}"));
        } else if let Some(list) = type_group(&part) {
            types.extend(list.iter().map(ToString::to_string));
        } else {
            unknown = true;
        }
    }
    (types.into_iter().collect(), unknown)
}

/// The assignments of `mod_assign_get_assignments`, every course together.
pub fn parse_tasks(v: &Value) -> Vec<Task> {
    let mut out = Vec::new();
    for course in v.get("courses").and_then(Value::as_array).into_iter().flatten() {
        let course_id = int(course, "id");
        for a in course.get("assignments").and_then(Value::as_array).into_iter().flatten() {
            let config = |plugin: &str, name: &str| {
                a.get("configs").and_then(Value::as_array).into_iter().flatten().find(|c| text(c, "plugin") == plugin && text(c, "name") == name && matches!(text(c, "subtype").as_str(), "" | "assignsubmission")).map(|c| text(c, "value"))
            };
            let on = |plugin: &str| config(plugin, "enabled").is_some_and(|v| v.trim() == "1");
            let files = on("file").then(|| {
                let (types, unknown_types) = parse_types(&config("file", "filetypeslist").unwrap_or_default());
                FileRules {
                    max_count: config("file", "maxfilesubmissions").and_then(|v| v.trim().parse().ok()).unwrap_or(1),
                    max_bytes: config("file", "maxsubmissionsizebytes").and_then(|v| v.trim().parse().ok()).unwrap_or(0),
                    types,
                    unknown_types,
                }
            });
            let word_limit = if config("onlinetext", "wordlimitenabled").is_some_and(|v| v.trim() == "1") { config("onlinetext", "wordlimit").and_then(|v| v.trim().parse().ok()).unwrap_or(0) } else { 0 };
            let statement = if int(a, "requiresubmissionstatement") == 1 { html_text(&text(a, "submissionstatement")) } else { String::new() };
            let id = int(a, "id");
            if id <= 0 {
                continue;
            }
            let mut attachments = files_in(a.get("introattachments"));
            attachments.extend(files_in(a.get("introfiles")).into_iter().filter(|f| !f.url.is_empty()));
            out.push(Task {
                id,
                cmid: int(a, "cmid"),
                course: if int(a, "course") > 0 { int(a, "course") } else { course_id },
                name: text(a, "name").trim().to_string(),
                intro: html_text(&text(a, "intro")),
                due: int(a, "duedate"),
                cutoff: int(a, "cutoffdate"),
                opens: int(a, "allowsubmissionsfromdate"),
                team: int(a, "teamsubmission") == 1,
                team_all: int(a, "requireallteammemberssubmit") == 1,
                drafts: int(a, "submissiondrafts") == 1,
                statement: if statement.trim().is_empty() && int(a, "requiresubmissionstatement") == 1 { tr("Ich habe die Arbeit selbst angefertigt.") } else { statement },
                files,
                online_text: on("onlinetext"),
                word_limit,
                comments: on("comments"),
                offline: int(a, "nosubmissions") == 1,
                modified: int(a, "timemodified"),
                attachments,
            });
        }
    }
    out
}

/// A submission and its feedback from `mod_assign_get_submission_status`.
pub fn parse_status(v: &Value, now: i64) -> Status {
    let last = v.get("lastattempt").cloned().unwrap_or(Value::Null);
    let team = last.get("teamsubmission").filter(|t| t.is_object());
    let own = last.get("submission").filter(|t| t.is_object());
    let sub = team.or(own).cloned().unwrap_or(Value::Null);
    let stage = match text(&sub, "status").as_str() {
        "draft" => Stage::Draft,
        "submitted" => Stage::Submitted,
        "reopened" => Stage::Reopened,
        _ => Stage::New,
    };
    let mut files = Vec::new();
    let mut body = String::new();
    for plugin in sub.get("plugins").and_then(Value::as_array).into_iter().flatten() {
        match text(plugin, "type").as_str() {
            "file" => {
                for area in plugin.get("fileareas").and_then(Value::as_array).into_iter().flatten() {
                    files.extend(files_in(area.get("files")));
                }
            }
            "onlinetext" => {
                for field in plugin.get("editorfields").and_then(Value::as_array).into_iter().flatten() {
                    body = html_text(&text(field, "text"));
                }
            }
            _ => {}
        }
    }
    let feedback = v.get("feedback").filter(|f| f.is_object()).map(|f| {
        let mut fb = Feedback { grade: html_text(&text(f, "gradefordisplay")).replace('\n', " "), at: int(f, "gradeddate"), ..Default::default() };
        if let Some(g) = f.get("grade").filter(|g| g.is_object()) {
            let raw = text(g, "grade");
            if raw.trim().parse::<f64>().is_ok_and(|n| n >= 0.0) {
                fb.raw = Some(raw.trim().to_string());
            }
            fb.at = fb.at.max(int(g, "timemodified"));
        }
        if fb.raw.is_none() && fb.grade.trim() == "-" {
            fb.grade.clear();
        }
        for plugin in f.get("plugins").and_then(Value::as_array).into_iter().flatten() {
            for field in plugin.get("editorfields").and_then(Value::as_array).into_iter().flatten() {
                let t = html_text(&text(field, "text"));
                if !t.is_empty() {
                    if !fb.text.is_empty() {
                        fb.text.push_str("\n\n");
                    }
                    fb.text.push_str(&t);
                }
            }
            for area in plugin.get("fileareas").and_then(Value::as_array).into_iter().flatten() {
                fb.files.extend(files_in(area.get("files")));
            }
        }
        fb
    });
    let feedback = feedback.filter(|f| !f.grade.is_empty() || !f.text.is_empty() || !f.files.is_empty());
    Status {
        submission: int(&sub, "id"),
        stage,
        files,
        text: body,
        modified: int(&sub, "timemodified"),
        can_edit: int(&last, "canedit") == 1,
        can_submit: int(&last, "cansubmit") == 1,
        locked: int(&last, "locked") == 1,
        graded: int(&last, "graded") == 1 || text(&last, "gradingstatus") == "graded" && feedback.as_ref().is_some_and(|f| !f.grade.is_empty()),
        extension: int(&last, "extensionduedate"),
        waiting: last.get("submissiongroupmemberswhoneedtosubmit").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).collect()).unwrap_or_default(),
        handed_in: false,
        group: team.is_some(),
        feedback,
        fetched: now,
    }
}

pub fn parse_comments(v: &Value, user: i64) -> Vec<Comment> {
    let list = v.get("comments").and_then(Value::as_array).or_else(|| v.as_array());
    let mut out: Vec<Comment> = list
        .into_iter()
        .flatten()
        .map(|c| Comment { id: int(c, "id"), author: html_text(&text(c, "fullname")), text: html_text(&text(c, "content")), at: int(c, "timecreated"), mine: user > 0 && int(c, "userid") == user })
        .filter(|c| c.id > 0)
        .collect();
    out.sort_by_key(|c| (c.at, c.id));
    out
}

pub fn parse_notices(v: &Value) -> Vec<Notice> {
    v.get("notifications")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|n| Notice {
            id: int(n, "id"),
            subject: html_text(&text(n, "subject")),
            text: { let s = html_text(&text(n, "smallmessage")); if s.is_empty() { html_text(&text(n, "fullmessage")) } else { s } },
            at: int(n, "timecreated"),
            read: int(n, "read") == 1 || int(n, "timeread") > 0,
            url: text(n, "contexturl"),
            component: text(n, "component"),
        })
        .filter(|n| n.id > 0)
        .collect()
}

/// Calendar event ids of due dates, to the assignment instance they belong to.
pub fn parse_events(v: &Value) -> BTreeMap<i64, i64> {
    v.get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|e| text(e, "modulename") == "assign" && matches!(text(e, "eventtype").as_str(), "due" | "gradingdue" | ""))
        .filter(|e| text(e, "eventtype") != "gradingdue")
        .filter(|e| int(e, "id") > 0 && int(e, "instance") > 0)
        .map(|e| (int(e, "id"), int(e, "instance")))
        .collect()
}

/// The course module a Moodle page points at, from `/mod/assign/view.php?id=…`.
pub fn cmid_in(url: &str) -> Option<i64> {
    let u = url::Url::parse(url).ok()?;
    if !u.path().contains("/mod/assign/") {
        return None;
    }
    u.query_pairs().find(|(k, _)| k == "id").and_then(|(_, v)| v.parse().ok()).filter(|n: &i64| *n > 0)
}

fn short(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 120 { flat.chars().take(119).collect::<String>() + "…" } else { flat }
}

/// What changed between two looks, worded once. The first look ever brings no news but Moodle's unread notifications.
pub fn news_between(old: &Snapshot, new: &Snapshot, now: i64) -> Vec<News> {
    let mut out = Vec::new();
    let first = old.fetched == 0;
    for n in new.notices.iter().filter(|n| !n.read && !old.notices.iter().any(|o| o.id == n.id)) {
        let task = cmid_in(&n.url).and_then(|c| new.task_by_cmid(c)).map_or(0, |t| t.id);
        out.push(News { key: format!("moodle:{}", n.id), kind: Some(Kind::Moodle), task, title: n.subject.clone(), line: short(&n.text), at: n.at.max(1), read: false, notice: n.id, url: n.url.clone() });
    }
    if first {
        return out;
    }
    for t in &new.tasks {
        let Some(before) = old.task(t.id) else {
            if old.tasks.iter().any(|o| o.course == t.course) || !old.tasks.is_empty() {
                out.push(News { key: format!("new:{}", t.id), kind: Some(Kind::NewTask), task: t.id, title: t.name.clone(), line: due_line(t.due), at: now, ..Default::default() });
            }
            continue;
        };
        if before.due != t.due && t.due > 0 {
            out.push(News { key: format!("due:{}:{}", t.id, t.due), kind: Some(Kind::Changed), task: t.id, title: t.name.clone(), line: due_line(t.due), at: now, ..Default::default() });
        }
    }
    for (id, s) in &new.status {
        let Some(t) = new.task(*id) else { continue };
        let before = old.status.get(id);
        let had = before.and_then(|b| b.feedback.as_ref());
        if let Some(fb) = &s.feedback {
            if !fb.grade.is_empty() && had.is_none_or(|h| h.grade != fb.grade) {
                out.push(News { key: format!("grade:{id}:{}", fb.grade), kind: Some(Kind::Grade), task: *id, title: t.name.clone(), line: fb.grade.clone(), at: fb.at.max(now), ..Default::default() });
            }
            if (!fb.text.is_empty() || !fb.files.is_empty()) && had.is_none_or(|h| h.text != fb.text || h.files != fb.files) {
                let line = if fb.text.is_empty() { trf("%@ Dateien", &[&fb.files.len().to_string()]) } else { short(&fb.text) };
                out.push(News { key: format!("feedback:{id}:{}", fb.at), kind: Some(Kind::Feedback), task: *id, title: t.name.clone(), line, at: fb.at.max(now), ..Default::default() });
            }
        }
    }
    for (id, list) in &new.comments {
        let Some(t) = new.task(*id) else { continue };
        let Some(known) = old.comments.get(id) else { continue };
        for c in list.iter().filter(|c| !c.mine && !known.iter().any(|k| k.id == c.id)) {
            out.push(News { key: format!("comment:{}", c.id), kind: Some(Kind::Comment), task: *id, title: t.name.clone(), line: format!("{}: {}", c.author, short(&c.text)), at: c.at.max(1), ..Default::default() });
        }
    }
    out
}

/// News of due dates within a day for work not handed in yet, once per due date.
pub fn due_soon(snapshot: &Snapshot, now: i64) -> Vec<News> {
    snapshot
        .tasks
        .iter()
        .filter_map(|t| {
            let status = snapshot.status.get(&t.id);
            let due = t.due_for(status);
            let open = matches!(t.phase(status, now), Phase::Open | Phase::Draft);
            (open && due > now && due - now <= 24 * 3600 && snapshot.announced.get(&t.id) != Some(&due)).then(|| News { key: format!("soon:{}:{due}", t.id), kind: Some(Kind::DueSoon), task: t.id, title: t.name.clone(), line: due_line(due), at: now, ..Default::default() })
        })
        .collect()
}

fn due_line(due: i64) -> String {
    match chrono::DateTime::from_timestamp(due, 0) {
        Some(d) if due > 0 => trf("Fällig %@", &[&crate::core::day::due(d.with_timezone(&chrono::Local), chrono::Local::now())]),
        _ => tr("Ohne Frist"),
    }
}

/// Takes in fresh news: known keys keep their read state, at most 200 stay, newest first.
pub fn merge_news(old: &[News], fresh: Vec<News>) -> Vec<News> {
    let mut out: Vec<News> = old.to_vec();
    for n in fresh {
        if !out.iter().any(|o| o.key == n.key) {
            out.push(n);
        }
    }
    out.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.key.cmp(&b.key)));
    out.truncate(200);
    out
}

/// A function the university does not offer, told apart from other errors.
fn switched_off(e: &Error) -> bool {
    match e {
        Error::Blocked => true,
        Error::Moodle(m) => {
            let m = m.to_lowercase();
            m.contains("external_functions") || m.contains("function does not exist") || m.contains("die funktion gibt es nicht") || m.contains("access control exception")
        }
        _ => false,
    }
}

/// One file to hand in, or one already in Moodle that stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Pick {
    Local(PathBuf),
    Remote(SubFile),
}

impl Pick {
    pub fn name(&self) -> String {
        match self {
            Pick::Local(p) => p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            Pick::Remote(f) => f.name.clone(),
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            Pick::Local(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
            Pick::Remote(f) => f.size,
        }
    }
}

/// What does not fit an assignment's rules, worded for one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Misfit {
    TooMany(u32),
    TooBig(String),
    WrongType(String),
    Missing(String),
    Same(String),
    Folder(String),
    TooManyWords(u32),
    Empty,
}

impl Misfit {
    pub fn message(&self) -> String {
        match self {
            Misfit::TooMany(n) if *n == 1 => tr("Nur eine Datei erlaubt."),
            Misfit::TooMany(n) => trf("Höchstens %@ Dateien erlaubt.", &[&n.to_string()]),
            Misfit::TooBig(name) => trf("%@ ist zu groß.", &[name]),
            Misfit::WrongType(name) => trf("%@: Dieser Dateityp ist nicht erlaubt.", &[name]),
            Misfit::Missing(name) => trf("%@ gibt es nicht mehr.", &[name]),
            Misfit::Same(name) => trf("%@ ist schon dabei.", &[name]),
            Misfit::Folder(name) => trf("%@ ist ein Ordner.", &[name]),
            Misfit::TooManyWords(n) => trf("Höchstens %@ Wörter.", &[&n.to_string()]),
            Misfit::Empty => tr("Noch nichts gewählt."),
        }
    }
}

/// Whether `name` is a type the rules take.
pub fn type_allowed(rules: &FileRules, name: &str) -> bool {
    if rules.types.is_empty() {
        return true;
    }
    let lower = name.to_lowercase();
    rules.unknown_types || rules.types.iter().any(|t| lower.ends_with(t.as_str()))
}

/// Checks a whole submission against the rules before anything is sent.
pub fn check(task: &Task, picks: &[Pick], text: &str) -> Vec<Misfit> {
    let mut out = Vec::new();
    let has_text = task.online_text && !text.trim().is_empty();
    if picks.is_empty() && !has_text {
        out.push(Misfit::Empty);
        return out;
    }
    if let Some(rules) = &task.files {
        if rules.max_count > 0 && picks.len() > rules.max_count as usize {
            out.push(Misfit::TooMany(rules.max_count));
        }
        let mut names = BTreeSet::new();
        for p in picks {
            let name = p.name();
            if !names.insert(moodle_file_name(&name).to_lowercase()) {
                out.push(Misfit::Same(name.clone()));
            }
            if let Pick::Local(path) = p {
                match std::fs::metadata(path) {
                    Err(_) => {
                        out.push(Misfit::Missing(name.clone()));
                        continue;
                    }
                    Ok(m) if m.is_dir() => {
                        out.push(Misfit::Folder(name.clone()));
                        continue;
                    }
                    Ok(_) => {}
                }
            }
            if rules.max_bytes > 0 && p.size() > rules.max_bytes {
                out.push(Misfit::TooBig(name.clone()));
            }
            if !type_allowed(rules, &name) {
                out.push(Misfit::WrongType(name));
            }
        }
    } else if !picks.is_empty() {
        out.push(Misfit::TooMany(0));
    }
    if task.online_text && task.word_limit > 0 && text.split_whitespace().count() > task.word_limit as usize {
        out.push(Misfit::TooManyWords(task.word_limit));
    }
    out
}

/// Files of the study folder that look like they belong to `task`, best first: the assignment's words in the name, then newest.
pub fn suggest(task: &Task, candidates: &[(PathBuf, i64)], rules: Option<&FileRules>, limit: usize) -> Vec<PathBuf> {
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").expect("digits pattern"));
    let lower = task.name.to_lowercase();
    let numbers: Vec<String> = DIGITS.find_iter(&lower).map(|m| m.as_str().trim_start_matches('0').to_string()).filter(|n| !n.is_empty()).collect();
    let words: Vec<String> = lower.split(|c: char| !c.is_alphabetic()).filter(|w| w.chars().count() >= 3 && !["die", "der", "das", "und", "zur", "zum", "abgabe", "the", "and", "for"].contains(w)).map(String::from).collect();
    let mut scored: Vec<(i64, i64, &PathBuf)> = candidates
        .iter()
        .filter(|(p, _)| rules.is_none_or(|r| type_allowed(r, &p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())))
        .filter(|(p, _)| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .map(|(p, modified)| {
            let name = p.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            let parts: Vec<&str> = name.split(|c: char| !c.is_alphabetic()).filter(|t| t.chars().count() >= 4).collect();
            let mut score = words.iter().filter(|w| name.contains(w.as_str()) || parts.iter().any(|t| w.contains(t))).count() as i64 * 2;
            if numbers.iter().any(|n| DIGITS.find_iter(&name).any(|m| m.as_str().trim_start_matches('0') == n)) {
                score += 5;
            }
            (score, *modified, p)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    scored.into_iter().take(limit).map(|(_, _, p)| p.clone()).collect()
}

/// A submission not sent yet: chosen files and text, kept per assignment until it is handed in.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub picks: Vec<Pick>,
    pub text: String,
    /// Whether `picks` and `text` were changed by the user; otherwise they mirror what Moodle has.
    pub touched: bool,
    pub at: i64,
}

/// Drafts per assignment id.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Drafts {
    pub site: String,
    pub items: BTreeMap<i64, Draft>,
    /// Assignments whose grade was offered for the grade list and answered.
    pub grades: BTreeSet<i64>,
    /// Linked files the user took out of a submission, so they never fill it again.
    pub declined: BTreeMap<i64, BTreeSet<PathBuf>>,
}

/// What stays here when a submission is taken out of Moodle: its text and the user's own files, as a draft.
pub fn kept_after_removal(picks: Vec<Pick>, text: String, at: i64) -> Option<Draft> {
    let picks: Vec<Pick> = picks.into_iter().filter(|p| matches!(p, Pick::Local(_))).collect();
    (!picks.is_empty() || !text.trim().is_empty()).then_some(Draft { picks, text, touched: true, at })
}

/// Linked files that fill an untouched submission: only when Moodle answered and holds nothing, never one the user
/// took out, at most `max`.
pub fn prefill(status: Option<&Status>, linked: Vec<PathBuf>, declined: Option<&BTreeSet<PathBuf>>, max: usize) -> Vec<Pick> {
    if !status.is_some_and(|s| !s.holds_something()) {
        return Vec::new();
    }
    linked.into_iter().filter(|p| declined.is_none_or(|d| !d.contains(p))).take(max).map(Pick::Local).collect()
}

fn snapshot_file() -> Option<PathBuf> {
    crate::core::prefs::config_dir().map(|d| d.join("moodle-abgaben.json"))
}

fn drafts_file(site: &str) -> Option<PathBuf> {
    crate::core::prefs::config_dir().map(|d| d.join(drafts_name(site)))
}

/// One file per Moodle, so drafts of two sites never meet.
pub(crate) fn drafts_name(site: &str) -> String {
    let hash = site.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("moodle-entwuerfe-{hash:016x}.json")
}

pub(crate) fn load_snapshot_from(path: &Path, site: &str) -> Option<Snapshot> {
    let s: Snapshot = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (s.site == site).then_some(s)
}

pub fn load_snapshot(site: &str) -> Option<Snapshot> {
    load_snapshot_from(&snapshot_file()?, site)
}

static SAVING: Mutex<()> = Mutex::new(());

pub(crate) fn save_json_at<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let _one = SAVING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::core::note_buffer::write_atomic(path, &serde_json::to_vec(value).map_err(std::io::Error::other)?)
}

pub fn save_snapshot(s: &Snapshot) {
    if let Some(path) = snapshot_file() {
        let _ = save_json_at(&path, s);
    }
}

pub(crate) fn load_drafts_from(path: &Path, site: &str) -> Drafts {
    let Ok(bytes) = std::fs::read(path) else { return Drafts { site: site.into(), ..Default::default() } };
    match serde_json::from_slice::<Drafts>(&bytes) {
        Ok(d) if d.site == site => d,
        Ok(_) => Drafts { site: site.into(), ..Default::default() },
        Err(_) => {
            let _ = std::fs::copy(path, path.with_extension("defekt.json"));
            Drafts { site: site.into(), ..Default::default() }
        }
    }
}

pub fn load_drafts(site: &str) -> Drafts {
    drafts_file(site).map_or_else(|| Drafts { site: site.into(), ..Default::default() }, |p| load_drafts_from(&p, site))
}

pub fn save_drafts(d: &Drafts) -> std::io::Result<()> {
    if d.site.is_empty() {
        return Err(std::io::Error::other("drafts without a site"));
    }
    save_json_at(&drafts_file(&d.site).ok_or_else(|| std::io::Error::other("no settings folder"))?, d)
}

/// Deletes what was last seen in Moodle; typed drafts stay.
pub fn forget() {
    if let Some(path) = snapshot_file() {
        let _ = std::fs::remove_file(path);
    }
}

struct Counting<'a, R: Read> {
    inner: R,
    sent: u64,
    total: u64,
    cancel: &'a AtomicBool,
    report: &'a (dyn Fn(u64) + Sync),
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.sent += n as u64;
        (self.report)(self.sent.min(self.total));
        Ok(n)
    }
}

fn upload_error(code: &str, message: &str, secret: &str) -> Error {
    match code {
        "upload_error_ini_size" | "upload_error_form_size" | "maxbytes" | "maxareabytes" | "userquotalimit" => Error::Moodle(tr("Die Datei ist zu groß für Moodle.")),
        "invalidtoken" | "invalidtokenaccess" | "tokenexpired" => Error::KeyInvalid,
        "nofile" | "upload_error_partial" | "upload_error_no_file" => Error::Incomplete,
        "servicenotavailable" | "accessexception" | "nopermissions" => Error::Blocked,
        _ if !message.trim().is_empty() => Error::Moodle(super::scrub(&html_text(message), secret)),
        _ => Error::Moodle(super::scrub(code, secret)),
    }
}

/// The name Moodle keeps for an uploaded file: composed Unicode without the characters it strips.
pub(crate) fn moodle_file_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let clean: String = name.nfc().filter(|c| !c.is_control() && !"&<>\"`|':\\/".contains(*c)).collect();
    if clean.trim().is_empty() || clean == "." || clean == ".." { "Datei".into() } else { clean }
}

/// The letters and digits of a text, so filters Moodle runs on it, such as emoticons or links, do not count as a change.
fn letters(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    text.nfc().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn quote_name(name: &str) -> String {
    name.replace(['"', '\r', '\n'], "_")
}

impl Client {
    fn try_call(&self, missing: &Mutex<BTreeSet<String>>, function: &str, params: &[(&str, String)]) -> Result<Value, Error> {
        match self.call(function, params) {
            Err(e) if switched_off(&e) && !matches!(e, Error::KeyInvalid) => {
                missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(function.to_string());
                Err(Error::Unavailable)
            }
            other => other,
        }
    }

    fn call_switch(&self, function: &str, params: &[(&str, String)]) -> Result<Value, Error> {
        match self.call(function, params) {
            Err(e) if switched_off(&e) => Err(Error::Unavailable),
            other => other,
        }
    }

    pub fn status(&self, task: i64) -> Result<Status, Error> {
        let v = self.call_switch("mod_assign_get_submission_status", &[("assignid", task.to_string())])?;
        Ok(parse_status(&v, chrono::Utc::now().timestamp()))
    }

    pub fn comments(&self, task: &Task, submission: i64, user: i64) -> Result<Vec<Comment>, Error> {
        let v = self.call_switch("core_comment_get_comments", &comment_params(task, submission))?;
        Ok(parse_comments(&v, user))
    }

    /// Writes a comment and returns the thread as Moodle has it afterwards.
    pub fn add_comment(&self, task: &Task, submission: i64, user: i64, content: &str) -> Result<Vec<Comment>, Error> {
        let v = self.call_switch(
            "core_comment_add_comments",
            &[
                ("comments[0][contextlevel]", "module".into()),
                ("comments[0][instanceid]", task.cmid.to_string()),
                ("comments[0][component]", "assignsubmission_comments".into()),
                ("comments[0][content]", content.trim().to_string()),
                ("comments[0][itemid]", submission.to_string()),
                ("comments[0][area]", "submission_comments".into()),
            ],
        )?;
        let added = parse_comments(&v, user);
        let thread = self.comments(task, submission, user)?;
        if !added.iter().all(|a| thread.iter().any(|c| c.id == a.id)) && !thread.iter().any(|c| c.mine && c.text.trim() == content.trim()) {
            return Err(Error::Moodle(tr("Der Kommentar ist in Moodle nicht angekommen.")));
        }
        Ok(thread)
    }

    pub fn mark_read(&self, notice: i64) -> Result<(), Error> {
        self.call_switch("core_message_mark_notification_read", &[("notificationid", notice.to_string()), ("timeread", chrono::Utc::now().timestamp().to_string())]).map(|_| ())
    }

    /// Everything at once for a fresh look: assignments, the status of the ones that matter, comments, notifications.
    /// `old` lets unchanged work be skipped; `full` reads every status, as a refresh asked for by the user does.
    pub fn snapshot(&self, user: i64, courses: &[i64], old: &Snapshot, full: bool, cancel: &AtomicBool) -> Result<Snapshot, Error> {
        let now = chrono::Utc::now().timestamp();
        let missing = Mutex::new(BTreeSet::new());
        let tasks = match self.try_call(&missing, "mod_assign_get_assignments", &refs(&numbered("courseids", courses))) {
            Ok(v) => parse_tasks(&v),
            Err(Error::Unavailable) => Vec::new(),
            Err(e) => return Err(e),
        };
        let wanted: Vec<&Task> = tasks
            .iter()
            .filter(|t| {
                let before = old.status.get(&t.id);
                let settled = before.is_some_and(|s| s.graded && s.feedback.as_ref().is_some_and(|f| !f.grade.is_empty()));
                let recent = t.due == 0 || (t.due - now).abs() < 45 * 86400 || t.modified > old.fetched;
                let waiting = before.is_some_and(|s| !s.graded && s.holds_something());
                full || before.is_none() || (!settled && (recent || waiting)) || old.task(t.id).is_none_or(|o| o.modified != t.modified)
            })
            .collect();
        let next = AtomicUsize::new(0);
        let statuses: Vec<(i64, Result<Status, Error>)> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..4.min(wanted.len()).max(1))
                .map(|_| {
                    s.spawn(|| {
                        let mut got = Vec::new();
                        while !cancel.load(Ordering::Relaxed) {
                            let Some(t) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                            got.push((t.id, self.try_call(&missing, "mod_assign_get_submission_status", &[("assignid", t.id.to_string())]).map(|v| parse_status(&v, now))));
                        }
                        got
                    })
                })
                .collect();
            workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
        });
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if let Some(e) = statuses.iter().find_map(|(_, r)| r.as_ref().err().filter(|e| e.needs_login())) {
            return Err(e.clone());
        }
        let failed_statuses = statuses.iter().filter(|(_, r)| r.as_ref().is_err_and(|e| !matches!(e, Error::Unavailable))).count();
        if statuses.iter().any(|(_, r)| r.is_ok()) {
            missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove("mod_assign_get_submission_status");
        }
        let mut status: BTreeMap<i64, Status> = old.status.iter().filter(|(id, _)| tasks.iter().any(|t| t.id == **id)).map(|(k, v)| (*k, v.clone())).collect();
        for (id, r) in statuses {
            if let Ok(s) = r {
                status.insert(id, s);
            }
        }
        let mut comments: BTreeMap<i64, Vec<Comment>> = old.comments.iter().filter(|(id, _)| tasks.iter().any(|t| t.id == **id)).map(|(k, v)| (*k, v.clone())).collect();
        let lacks_comments = missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains("core_comment_get_comments");
        if !lacks_comments {
            let (mut read, mut refused) = (0, 0);
            for t in tasks.iter().filter(|t| t.comments) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let Some(s) = status.get(&t.id).filter(|s| s.submission > 0) else { continue };
                let active = full || (t.due - now).abs() < 45 * 86400 || s.modified > old.fetched - 86400;
                if !active && comments.contains_key(&t.id) {
                    continue;
                }
                match self.try_call(&missing, "core_comment_get_comments", &comment_params(t, s.submission)) {
                    Ok(v) => {
                        read += 1;
                        comments.insert(t.id, parse_comments(&v, user));
                    }
                    Err(Error::Unavailable) => {
                        refused += 1;
                        if read == 0 && refused >= 3 {
                            break;
                        }
                    }
                    Err(_) => {}
                }
            }
            if read > 0 {
                missing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove("core_comment_get_comments");
            }
        }
        let mut trouble = Trouble { statuses: failed_statuses, ..Trouble::default() };
        let notices = match self.try_call(&missing, "message_popup_get_popup_notifications", &[("useridto", user.to_string()), ("newestfirst", "1".into()), ("limit", "30".into()), ("offset", "0".into())]) {
            Ok(v) => parse_notices(&v),
            Err(e) => {
                trouble.notices = !matches!(e, Error::Unavailable);
                old.notices.clone()
            }
        };
        let events = if old.lacks("core_calendar_get_calendar_events") && !full {
            old.events.clone()
        } else {
            match self.try_call(&missing, "core_calendar_get_calendar_events", &refs(&event_params(courses, now))) {
                Ok(v) => parse_events(&v),
                Err(e) => {
                    trouble.calendar = !matches!(e, Error::Unavailable);
                    old.events.clone()
                }
            }
        };
        for s in status.values_mut() {
            s.settle(user);
        }
        let mut fresh = Snapshot { site: self.site.address(), user, fetched: now, tasks, status, comments, notices, events, news: Vec::new(), missing: missing.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner), announced: old.announced.clone(), trouble };
        let mut news = news_between(old, &fresh, now);
        let soon = due_soon(&fresh, now);
        for n in &soon {
            fresh.announced.insert(n.task, fresh.task(n.task).map_or(0, |t| t.due_for(fresh.status.get(&t.id))));
        }
        news.extend(soon);
        for n in news.iter_mut().filter(|n| n.kind == Some(Kind::Moodle)) {
            n.read = fresh.notices.iter().any(|o| o.id == n.notice && o.read);
        }
        fresh.news = merge_news(&old.news, news);
        for n in fresh.news.iter_mut().filter(|n| n.notice > 0) {
            if fresh.notices.iter().any(|o| o.id == n.notice && o.read) {
                n.read = true;
            }
        }
        Ok(fresh)
    }

    /// Puts one file into the draft area `item` (0 starts a new one) and returns the area's id.
    pub fn upload_file(&self, path: &Path, name: &str, item: i64, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<i64, Error> {
        reachable(&self.site, self.route.as_ref())?;
        let io = |e: std::io::Error| Error::File(crate::core::errors::explain_io(&e).unwrap_or_else(|| e.to_string()));
        let file = std::fs::File::open(path).map_err(io)?;
        let size = file.metadata().map_err(io)?.len();
        let boundary = format!("----schrumbi{}", uuid::Uuid::new_v4().simple());
        let mut head = String::new();
        for (k, v) in [("token", self.token.clone()), ("filearea", "draft".into()), ("itemid", item.to_string()), ("filepath", "/".into())] {
            head.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
        }
        head.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file_1\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n", quote_name(name)));
        let tail = format!("\r\n--{boundary}--\r\n");
        let total = head.len() as u64 + size + tail.len() as u64;
        let body = std::io::Cursor::new(head.into_bytes()).chain(file.take(size)).chain(std::io::Cursor::new(tail.into_bytes()));
        let mut counting = Counting { inner: body, sent: 0, total, cancel, report: progress };
        let agent = super::agent(Duration::from_secs(120), !super::plain_http_ok(self.site.host()), self.route.as_ref());
        let sent = agent
            .post(&self.site.url("/webservice/upload.php"))
            .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
            .header("Content-Length", &total.to_string())
            .send(ureq::SendBody::from_reader(&mut counting));
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut response = sent.map_err(|e| net(e, &self.token, self.route.as_ref()))?;
        let status = response.status().as_u16();
        let body = response.body_mut().with_config().limit(1 << 20).read_to_string().map_err(|e| net(e, &self.token, self.route.as_ref()))?;
        if status == 413 {
            return Err(Error::Moodle(tr("Die Datei ist zu groß für Moodle.")));
        }
        let value: Value = serde_json::from_str(&body).map_err(|_| if status >= 500 { Error::Offline } else { Error::NotMoodle })?;
        if let Some(o) = value.as_object()
            && (o.contains_key("error") || o.contains_key("errorcode") || o.contains_key("exception"))
        {
            let code = o.get("errorcode").and_then(Value::as_str).unwrap_or_default();
            let message = o.get("error").or_else(|| o.get("message")).and_then(Value::as_str).unwrap_or_default();
            return Err(upload_error(code, message, &self.token));
        }
        let first = value.as_array().and_then(|a| a.first()).ok_or(Error::Incomplete)?;
        let id = int(first, "itemid");
        if id <= 0 {
            return Err(Error::Incomplete);
        }
        Ok(id)
    }

    /// Loads a file of the submission into `dir`, e.g. to open it.
    pub fn fetch_temp(&self, file: &SubFile, dir: &Path, cancel: &AtomicBool) -> Result<PathBuf, Error> {
        let remote = super::RemoteFile { url: file.url.clone(), size: file.size, mime: file.mime.clone(), name: super::local_name(&file.name), raw_name: file.name.clone(), ..Default::default() };
        self.download(&remote, dir, &remote.name, cancel, |_| {})
    }

    /// Replaces the submission's files and text with `picks` and `text`, as a draft where Moodle keeps drafts.
    /// Files already in Moodle that stay are loaded into a temporary folder and sent again, as Moodle wants the whole set.
    /// Reads the status back and returns it; an answer that does not match what was sent is an error.
    pub fn save(&self, task: &Task, picks: &[Pick], text: &str, cancel: &AtomicBool, progress: &(dyn Fn(usize, u64, u64) + Sync)) -> Result<Status, Error> {
        let temp = std::env::temp_dir().join(format!("schrumbi-abgabe-{}", uuid::Uuid::new_v4().simple()));
        let result = (|| {
            let mut item = 0i64;
            let mut names = Vec::new();
            for (i, pick) in picks.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let name = moodle_file_name(&pick.name());
                let path = match pick {
                    Pick::Local(p) => p.clone(),
                    Pick::Remote(f) => {
                        std::fs::create_dir_all(&temp).map_err(|e| Error::File(e.to_string()))?;
                        self.fetch_temp(f, &temp, cancel)?
                    }
                };
                let total = std::fs::metadata(&path).map_or(0, |m| m.len());
                let report = |sent: u64| progress(i, sent, total);
                item = self.upload_file(&path, &name, item, cancel, &report)?;
                names.push(name);
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let mut params: Vec<(&str, String)> = vec![("assignmentid", task.id.to_string())];
            if task.takes_files() {
                params.push(("plugindata[files_filemanager]", item.to_string()));
            }
            if task.online_text {
                params.push(("plugindata[onlinetext_editor][text]", text_html(text)));
                params.push(("plugindata[onlinetext_editor][format]", "1".into()));
                params.push(("plugindata[onlinetext_editor][itemid]", "0".into()));
            }
            let v = self.call_switch("mod_assign_save_submission", &params)?;
            warnings(&v)?;
            let back = self.status(task.id)?;
            let mut got: Vec<String> = back.files.iter().map(|f| moodle_file_name(&f.name).to_lowercase()).collect();
            let mut want: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
            got.sort();
            want.sort();
            if task.takes_files() && got != want {
                return Err(Error::Moodle(tr("Moodle zeigt andere Dateien als gesendet. Prüfe die Abgabe.")));
            }
            if task.online_text && letters(&back.text) != letters(text) {
                return Err(Error::Moodle(tr("Moodle zeigt einen anderen Text als gesendet. Prüfe die Abgabe.")));
            }
            if back.stage == Stage::New && (!names.is_empty() || !text.trim().is_empty()) {
                return Err(Error::Moodle(tr("Moodle hat die Abgabe nicht gespeichert.")));
            }
            Ok(back)
        })();
        let _ = std::fs::remove_dir_all(&temp);
        result
    }

    /// Hands the submission in for grading and reads back that Moodle has it as submitted.
    pub fn submit(&self, task: &Task, accept: bool, user: i64) -> Result<Status, Error> {
        let v = self.call_switch("mod_assign_submit_for_grading", &[("assignmentid", task.id.to_string()), ("acceptsubmissionstatement", if accept { "1" } else { "0" }.into())])?;
        warnings(&v)?;
        let mut back = self.status(task.id)?;
        back.settle(user);
        if back.stage != Stage::Submitted && !back.handed_in {
            return Err(Error::Moodle(tr("Moodle hat die Abgabe nicht angenommen.")));
        }
        Ok(back)
    }

    /// Removes the submission's content where Moodle allows it, and reads the status back.
    pub fn remove(&self, task: &Task, user: i64) -> Result<Status, Error> {
        let v = self.call_switch("mod_assign_remove_submission", &[("userid", user.to_string()), ("assignid", task.id.to_string())])?;
        if v.get("status").is_some_and(|s| s == &Value::Bool(false)) {
            warnings(&v)?;
            return Err(Error::Moodle(tr("Moodle lässt das Entfernen gerade nicht zu.")));
        }
        warnings(&v)?;
        let back = self.status(task.id)?;
        if !back.files.is_empty() || !back.text.trim().is_empty() {
            return Err(Error::Moodle(tr("Moodle zeigt die Abgabe noch.")));
        }
        Ok(back)
    }

    /// Loads a feedback file into `folder` under a free name, never replacing a file.
    pub fn download_feedback(&self, file: &SubFile, folder: &Path, cancel: &AtomicBool) -> Result<PathBuf, Error> {
        let remote = super::RemoteFile { url: file.url.clone(), size: file.size, mime: file.mime.clone(), name: super::local_name(&file.name), raw_name: file.name.clone(), ..Default::default() };
        self.download(&remote, folder, &remote.name, cancel, |_| {})
    }
}

fn numbered(name: &str, values: &[i64]) -> Vec<(String, String)> {
    values.iter().enumerate().map(|(i, v)| (format!("{name}[{i}]"), v.to_string())).collect()
}

fn refs(params: &[(String, String)]) -> Vec<(&str, String)> {
    params.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}

fn event_params(courses: &[i64], now: i64) -> Vec<(String, String)> {
    let mut params = numbered("events[courseids]", courses);
    params.push(("options[userevents]".into(), "0".into()));
    params.push(("options[siteevents]".into(), "0".into()));
    params.push(("options[timestart]".into(), (now - 120 * 86400).to_string()));
    params
}

fn comment_params(task: &Task, submission: i64) -> Vec<(&'static str, String)> {
    vec![
        ("contextlevel", "module".into()),
        ("instanceid", task.cmid.to_string()),
        ("component", "assignsubmission_comments".into()),
        ("itemid", submission.to_string()),
        ("area", "submission_comments".into()),
        ("sortdirection", "ASC".into()),
    ]
}

fn warnings(v: &Value) -> Result<(), Error> {
    let list = v.get("warnings").and_then(Value::as_array).or_else(|| v.as_array());
    let Some(first) = list.and_then(|l| l.first()) else { return Ok(()) };
    let code = text(first, "warningcode");
    let message = html_text(&text(first, "message"));
    Err(match code.as_str() {
        "submissionstatementrequired" | "submissionstatement" => Error::Moodle(tr("Bestätige zuerst die Erklärung.")),
        "couldnotsavesubmission" | "submissionnotready" | "submissionempty" if message.is_empty() => Error::Moodle(tr("Moodle hat die Abgabe nicht gespeichert.")),
        _ if message.is_empty() => Error::Moodle(code),
        _ => Error::Moodle(message),
    })
}

