//! Files from the user's Moodle through its web services: sign-in, courses, file lists and downloads.
//! Every call blocks and belongs on a background thread; nothing here knows the UI.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::i18n::{tr, trf};
use super::model::{Module, ModuleLink, StudyConfig};

pub mod access;
pub mod account;
pub mod assign;
pub mod plan;
pub mod mock;
mod mock_assign;
pub mod record;
#[cfg(test)]
mod assign_tests;
#[cfg(test)]
mod tests;

/// Where a Moodle lives: scheme, host and the folder it is installed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site(url::Url);

const ENDPOINTS: [&str; 16] = ["/login/", "/my/", "/course/", "/calendar/", "/mod/", "/webservice/", "/user/", "/admin/", "/auth/", "/grade/", "/message/", "/lib/", "/blocks/", "/pluginfile.php", "/index.php", "/draftfile.php"];

/// Whether `host` is this computer; only there plain http is allowed.
pub fn is_loopback(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.eq_ignore_ascii_case("localhost") || bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Whether plain http is allowed for `host`: on this computer, and for the mock's Moodle inside its mock university network.
pub fn plain_http_ok(host: &str) -> bool {
    is_loopback(host) || ((cfg!(test) || super::drive::on()) && host.eq_ignore_ascii_case(mock::INTERNAL_HOST))
}

impl Site {
    /// The Moodle behind any address the user may paste: the site itself, a course page or the calendar export.
    pub fn parse(address: &str) -> Result<Site, Error> {
        let trimmed = address.trim();
        if trimmed.is_empty() {
            return Err(Error::Address);
        }
        let trimmed = trimmed.strip_prefix("webcal://").map_or_else(|| trimmed.to_string(), |rest| format!("https://{rest}"));
        let with_scheme = if trimmed.contains("://") { trimmed } else { format!("https://{trimmed}") };
        let mut url = url::Url::parse(&with_scheme).map_err(|_| Error::Address)?;
        let host = url.host_str().filter(|h| !h.is_empty() && !h.contains(' ')).ok_or(Error::Address)?.to_string();
        match url.scheme() {
            "https" => {}
            "http" if plain_http_ok(&host) => {}
            "http" => return Err(Error::Insecure),
            _ => return Err(Error::Address),
        }
        let path = url.path().to_string();
        let cut = ENDPOINTS.iter().filter_map(|e| path.find(e)).min().unwrap_or(path.len());
        let base = path.get(..cut).unwrap_or(&path).trim_end_matches('/').to_string();
        url.set_path(&base);
        url.set_query(None);
        url.set_fragment(None);
        let _ = url.set_username("");
        let _ = url.set_password(None);
        Ok(Site(url))
    }

    /// The address as the user reads it, without a trailing slash.
    pub fn address(&self) -> String {
        self.0.as_str().trim_end_matches('/').to_string()
    }

    /// Host and folder without the scheme; names the site in what is remembered.
    pub fn key(&self) -> String {
        let host = self.0.host_str().unwrap_or_default().to_lowercase();
        let port = self.0.port().map(|p| format!(":{p}")).unwrap_or_default();
        format!("{host}{port}{}", self.0.path().trim_end_matches('/'))
    }

    pub fn host(&self) -> &str {
        self.0.host_str().unwrap_or_default()
    }

    /// A page of this Moodle, e.g. `/course/view.php?id=7`.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.address())
    }

    /// The page in Moodle where a user finds their key for apps.
    pub fn keys_page(&self) -> String {
        self.url("/user/managetoken.php")
    }

    fn same_host(&self, other: &url::Url) -> bool {
        let strip = |h: &str| h.trim_start_matches("www.").to_lowercase();
        other.host_str().is_some_and(|h| strip(h) == strip(self.host())) && other.port_or_known_default() == self.0.port_or_known_default()
    }
}

/// What went wrong, worded for the user. Never carries the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Address,
    Insecure,
    Offline,
    WrongLogin,
    /// The site does not let apps fetch anything for students.
    Blocked,
    /// The saved key no longer works; signing in again helps.
    KeyInvalid,
    NotMoodle,
    Gone,
    Moodle(String),
    Cancelled,
    Incomplete,
    File(String),
    /// The university network or proxy did not let the request through; worded already.
    Access(String),
    /// The university switched this Moodle function off for apps.
    Unavailable,
}

impl Error {
    pub fn message(&self) -> String {
        match self {
            Error::Address => tr("Die Moodle-Adresse stimmt nicht, z. B. moodle.uni-beispiel.de."),
            Error::Insecure => tr("Die Adresse muss mit https:// beginnen."),
            Error::Offline => tr("Moodle ist gerade nicht erreichbar."),
            Error::WrongLogin => tr("Benutzername oder Passwort stimmen nicht."),
            Error::Blocked => tr("Dein Moodle lässt andere Programme nicht zu."),
            Error::KeyInvalid => tr("Die Anmeldung bei Moodle ist abgelaufen."),
            Error::NotMoodle => tr("Unter dieser Adresse antwortet kein Moodle."),
            Error::Gone => tr("Diese Datei gibt es in Moodle nicht mehr."),
            Error::Moodle(m) => trf("Moodle meldet: %@", &[m]),
            Error::Cancelled => tr("Abgebrochen."),
            Error::Incomplete => tr("Die Datei kam nicht vollständig an. Versuche es erneut."),
            Error::File(m) | Error::Access(m) => m.clone(),
            Error::Unavailable => tr("Dein Moodle erlaubt das nur im Browser."),
        }
    }

    /// Whether signing in again is what helps.
    pub fn needs_login(&self) -> bool {
        matches!(self, Error::KeyInvalid)
    }
}

/// `text` without the key or anything that looks like one, short enough for one line.
pub fn scrub(text: &str, secret: &str) -> String {
    let mut hidden = access::secrets();
    hidden.push(secret.to_string());
    scrub_all(text, &hidden)
}

pub(crate) fn scrub_all(text: &str, secrets: &[String]) -> String {
    static PARAM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)((?:ws|private)?token)=[^&\s"'<>]+"#).expect("token pattern"));
    let mut out = text.to_string();
    for hidden in secrets.iter().filter(|s| s.len() >= 4) {
        out = out.replace(hidden.as_str(), "•••");
        let encoded: String = url::form_urlencoded::byte_serialize(hidden.as_bytes()).collect();
        if encoded != *hidden {
            out = out.replace(&encoded, "•••");
        }
    }
    out = PARAM.replace_all(&out, "$1=•••").into_owned();
    if out.chars().count() > 240 {
        out = out.chars().take(240).collect::<String>() + "…";
    }
    out
}

fn moodle_error(code: &str, message: &str, secret: &str) -> Error {
    match code {
        "invalidlogin" => Error::WrongLogin,
        "invalidtoken" | "tokenexpired" | "invalidtimedtoken" | "invalidtokenaccess" => Error::KeyInvalid,
        "enablewsdescription" | "servicenotavailable" | "webservicesnotenabled" | "accessexception" | "nopermissions" | "mobileappnotenabled" => Error::Blocked,
        "sitepolicynotagreed" => Error::Moodle(tr("Bestätige im Browser die Nutzungsbedingungen von Moodle.")),
        "usernotfullysetup" => Error::Moodle(tr("Ergänze im Browser dein Moodle-Profil.")),
        _ if message.trim().is_empty() => Error::Moodle(scrub(code, secret)),
        _ => Error::Moodle(scrub(message, secret)),
    }
}

/// Moodle's answer as JSON, or the error it reports in place of one.
pub fn answer(text: &str, secret: &str) -> Result<Value, Error> {
    let value: Value = serde_json::from_str(text).map_err(|_| Error::NotMoodle)?;
    if let Some(o) = value.as_object()
        && (o.contains_key("exception") || o.contains_key("errorcode"))
    {
        let code = o.get("errorcode").and_then(Value::as_str).unwrap_or_default();
        let message = o.get("message").or_else(|| o.get("error")).and_then(Value::as_str).unwrap_or_default();
        return Err(moodle_error(code, message, secret));
    }
    Ok(value)
}

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn int(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => 0,
    }
}

/// The signed-in user as Moodle names them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SiteInfo {
    pub user: i64,
    pub sitename: String,
}

pub fn parse_site_info(v: &Value) -> Result<SiteInfo, Error> {
    let user = int(v, "userid");
    if user <= 0 {
        return Err(Error::NotMoodle);
    }
    Ok(SiteInfo { user, sitename: text(v, "sitename") })
}

/// A course the user is enrolled in.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Course {
    pub id: i64,
    pub name: String,
}

/// Courses from either course list Moodle offers: a plain list or `{ "courses": [...] }`.
pub fn parse_courses(v: &Value) -> Vec<Course> {
    let list = v.as_array().or_else(|| v.get("courses").and_then(Value::as_array));
    let mut out: Vec<Course> = list
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let id = int(c, "id");
            let name = [text(c, "fullname"), text(c, "displayname"), text(c, "shortname")].into_iter().map(|s| s.trim().to_string()).find(|s| !s.is_empty()).unwrap_or_default();
            (id > 0).then_some(Course { id, name })
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    out.retain(|c| seen.insert(c.id));
    out
}

/// One file Moodle offers in a course.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteFile {
    pub course: i64,
    /// The activity holding it; 0 when Moodle did not say.
    pub module: i64,
    /// `resource` or `folder`.
    pub kind: String,
    pub section: String,
    pub activity: String,
    /// The name as Moodle has it.
    pub raw_name: String,
    /// The name it gets on disk.
    pub name: String,
    /// Folder inside a folder activity, e.g. `/Übungen/`.
    pub path: String,
    pub size: u64,
    pub modified: i64,
    pub url: String,
    pub mime: String,
}

impl RemoteFile {
    /// What identifies this file across lists: site, course, activity and its place there, or its address when Moodle gave no activity.
    pub fn key(&self, site: &str) -> String {
        if self.module > 0 {
            format!("{site}|{}|{}|{}{}", self.course, self.module, self.path, self.raw_name)
        } else {
            let path = url::Url::parse(&self.url).map_or_else(|_| self.url.clone(), |u| u.path().to_string());
            format!("{site}|{}|url:{path}", self.course)
        }
    }
}

fn part_stem(name: &str) -> String {
    name.chars().take(24).collect()
}

/// Moves a finished download next to `wanted` under a free name; never replaces a file, even one that appears meanwhile.
fn place(part: &Path, wanted: &Path) -> std::io::Result<PathBuf> {
    for _ in 0..64 {
        let target = super::library::unique_path(wanted);
        match std::fs::hard_link(part, &target) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(target);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                super::library::move_path(part, &target)?;
                return Ok(target);
            }
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
}

/// Removes downloads left half done by an earlier run, once they are an hour old.
pub fn sweep_parts(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && name.ends_with(".schrumbi-part") && entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < old) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A name that works on every system: no separators or reserved names, at most 120 characters before the extension.
pub fn local_name(raw: &str) -> String {
    let flat = raw.replace(['/', '\\'], " ");
    let ext = super::naming::extension(&flat);
    let ext: String = if ext.chars().all(char::is_alphanumeric) { ext.chars().take(16).collect() } else { String::new() };
    let stem = if ext.is_empty() { flat.as_str() } else { super::naming::stem(&flat) };
    let clean = super::text::safe_file_name(stem, "Datei");
    let room = 160usize.saturating_sub(ext.len());
    let mut stem = String::new();
    for c in clean.chars().take(120) {
        if stem.len() + c.len_utf8() > room {
            break;
        }
        stem.push(c);
    }
    let stem = stem.trim_end_matches(['.', ' ']);
    let stem = if stem.is_empty() { "Datei" } else { stem };
    let joined = if ext.is_empty() { stem.to_string() } else { format!("{stem}.{ext}") };
    super::text::safe_file_name(&joined, "Datei")
}

/// The name a newer version of a file gets, so the earlier one stays as it is: `Folien (2026-12-09).pdf`.
pub fn version_name(name: &str, modified: i64) -> String {
    let date = chrono::DateTime::from_timestamp(modified, 0).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string()).unwrap_or_default();
    if date.is_empty() {
        return name.to_string();
    }
    let ext = super::naming::extension(name);
    let stem = super::naming::stem(name);
    if ext.is_empty() { format!("{stem} ({date})") } else { format!("{stem} ({date}).{ext}") }
}

pub fn parse_contents(course: i64, v: &Value) -> Vec<RemoteFile> {
    let mut out = Vec::new();
    for section in v.as_array().into_iter().flatten() {
        let section_name = text(section, "name");
        for m in section.get("modules").and_then(Value::as_array).into_iter().flatten() {
            let kind = text(m, "modname");
            if matches!(kind.as_str(), "" | "page" | "scorm" | "imscp" | "label" | "url" | "lti") {
                continue;
            }
            for c in m.get("contents").and_then(Value::as_array).into_iter().flatten() {
                let (raw_name, url) = (text(c, "filename"), text(c, "fileurl"));
                if text(c, "type") != "file" || raw_name.trim().is_empty() || url.is_empty() {
                    continue;
                }
                if kind == "book" && text(c, "mimetype") == "text/html" {
                    continue;
                }
                out.push(RemoteFile {
                    course,
                    module: int(m, "id"),
                    kind: kind.clone(),
                    section: section_name.trim().to_string(),
                    activity: text(m, "name").trim().to_string(),
                    name: local_name(&raw_name),
                    raw_name,
                    path: text(c, "filepath"),
                    size: int(c, "filesize").max(0) as u64,
                    modified: int(c, "timemodified").max(int(c, "timecreated")),
                    url,
                    mime: text(c, "mimetype"),
                });
            }
        }
    }
    out
}

/// Everything Moodle offered at the last look; kept outside the study folder so the tab opens with it at once.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Listing {
    pub site: String,
    pub sitename: String,
    pub fetched: i64,
    pub courses: Vec<Course>,
    pub files: Vec<RemoteFile>,
    /// Courses whose files could not be read this time.
    pub missed: Vec<i64>,
    #[serde(skip)]
    pub missed_why: std::collections::BTreeMap<i64, Error>,
}

/// Whether a driven instance or a test must not reach this Moodle, whatever way it takes.
pub(crate) fn site_fenced(site: &Site) -> bool {
    access::stack::fenced(site.host()) && !site.host().eq_ignore_ascii_case(mock::INTERNAL_HOST)
}

fn reachable(site: &Site, route: Option<&access::Route>) -> Result<(), Error> {
    match route {
        Some(r) if r.fenced() => Err(Error::Access(access::trouble(r))),
        Some(_) if site_fenced(site) => Err(Error::Offline),
        None if access::stack::fenced(site.host()) => Err(Error::Offline),
        _ => Ok(()),
    }
}

pub(crate) fn agent(read: Duration, secure: bool, route: Option<&access::Route>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(route.map(|r| r.proxy.clone()))
        .https_only(secure)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(45)))
        .timeout_per_read(Some(read))
        .http_status_as_error(false)
        .max_redirects(5)
        .user_agent(concat!("Schrumbi/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub(crate) fn net(e: ureq::Error, secret: &str, route: Option<&access::Route>) -> Error {
    let denied = match &e {
        ureq::Error::Io(io) => io.kind() == std::io::ErrorKind::PermissionDenied,
        ureq::Error::ConnectProxyFailed(reason) => reason.contains(" 407"),
        _ => false,
    };
    match e {
        _ if denied && route.is_some() => Error::Access(tr("Der Proxy lehnt Benutzername oder Passwort ab.")),
        ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectProxyFailed(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed if route.is_some() => Error::Access(route.map(access::trouble).unwrap_or_default()),
        ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::BodyStalled => Error::Offline,
        ureq::Error::BodyExceedsLimit(_) => Error::Moodle(tr("Die Antwort ist zu groß.")),
        other => Error::Moodle(scrub(&other.to_string(), secret)),
    }
}

fn post(agent: &ureq::Agent, url: &str, form: &[(&str, &str)], secret: &str, route: Option<&access::Route>) -> Result<(u16, String), Error> {
    let mut response = agent.post(url).send_form(form.iter().copied()).map_err(|e| net(e, secret, route))?;
    let status = response.status().as_u16();
    let body = response.body_mut().with_config().limit(256 << 20).read_to_string().map_err(|e| net(e, secret, route))?;
    Ok((status, body))
}

/// Signs in with name and password and returns the key Moodle hands out for its app. The password is sent once and kept nowhere.
pub fn login(site: &Site, user: &str, password: &str) -> Result<String, Error> {
    login_with(site, user, password, access::route().as_ref())
}

/// Like `login`, through `route` or directly.
pub fn login_with(site: &Site, user: &str, password: &str, route: Option<&access::Route>) -> Result<String, Error> {
    reachable(site, route)?;
    let (status, body) = post(&agent(Duration::from_secs(30), !plain_http_ok(site.host()), route), &site.url("/login/token.php"), &[("username", user.trim()), ("password", password), ("service", "moodle_mobile_app")], password, route)?;
    if status == 404 {
        return Err(Error::NotMoodle);
    }
    let value = answer(&body, password)?;
    let token = text(&value, "token");
    if token.trim().is_empty() {
        return Err(if value.get("error").is_some() { Error::WrongLogin } else { Error::NotMoodle });
    }
    Ok(token.trim().to_string())
}

/// Talks to one Moodle with one key.
pub struct Client {
    site: Site,
    token: String,
    agent: ureq::Agent,
    route: Option<access::Route>,
}

impl Client {
    pub fn new(site: Site, token: String) -> Self {
        Self::with_route(site, token, access::route())
    }

    /// A client whose requests take `route`, or go directly.
    pub fn with_route(site: Site, token: String, route: Option<access::Route>) -> Self {
        let agent = agent(Duration::from_secs(45), !plain_http_ok(site.host()), route.as_ref());
        Self { site, token: token.trim().to_string(), agent, route }
    }

    /// Calls a web-service function through REST with JSON answers.
    pub fn call(&self, function: &str, params: &[(&str, String)]) -> Result<Value, Error> {
        reachable(&self.site, self.route.as_ref())?;
        let mut form: Vec<(&str, &str)> = vec![("wstoken", self.token.as_str()), ("wsfunction", function), ("moodlewsrestformat", "json")];
        form.extend(params.iter().map(|(k, v)| (*k, v.as_str())));
        let (status, body) = post(&self.agent, &self.site.url("/webservice/rest/server.php"), &form, &self.token, self.route.as_ref())?;
        match answer(&body, &self.token) {
            Err(Error::NotMoodle) if status == 401 || status == 403 => Err(Error::KeyInvalid),
            other => other,
        }
    }

    pub fn site_info(&self) -> Result<SiteInfo, Error> {
        parse_site_info(&self.call("core_webservice_get_site_info", &[])?)
    }

    /// The user's courses; sites that hide the plain list get the dashboard's list instead.
    pub fn courses(&self, user: i64) -> Result<Vec<Course>, Error> {
        match self.call("core_enrol_get_users_courses", &[("userid", user.to_string())]) {
            Ok(v) => Ok(parse_courses(&v)),
            Err(first @ (Error::KeyInvalid | Error::Offline)) => Err(first),
            Err(first) => self.call("core_course_get_enrolled_courses_by_timeline_classification", &[("classification", "all".into())]).map(|v| parse_courses(&v)).map_err(|_| first),
        }
    }

    pub fn files(&self, course: i64) -> Result<Vec<RemoteFile>, Error> {
        Ok(parse_contents(course, &self.call("core_course_get_contents", &[("courseid", course.to_string())])?))
    }

    /// Courses and their files, four courses at a time. A course that cannot be read is listed in `missed`.
    pub fn listing(&self, cancel: &AtomicBool) -> Result<Listing, Error> {
        let info = self.site_info()?;
        let courses = self.courses(info.user)?;
        let next = AtomicUsize::new(0);
        let results: Vec<(i64, Result<Vec<RemoteFile>, Error>)> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..4.min(courses.len()).max(1))
                .map(|_| {
                    s.spawn(|| {
                        let mut got = Vec::new();
                        while !cancel.load(Ordering::Relaxed) {
                            let Some(c) = courses.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                            got.push((c.id, self.files(c.id)));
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
        if let Some(e) = results.iter().find_map(|(_, r)| r.as_ref().err().filter(|e| e.needs_login())) {
            return Err(e.clone());
        }
        if !results.is_empty() && results.iter().all(|(_, r)| r.is_err()) {
            return Err(results.into_iter().find_map(|(_, r)| r.err()).unwrap_or(Error::Offline));
        }
        let mut files = Vec::new();
        let mut missed = Vec::new();
        let mut missed_why = std::collections::BTreeMap::new();
        for (course, r) in results {
            match r {
                Ok(list) => files.extend(list),
                Err(e) => {
                    missed.push(course);
                    missed_why.insert(course, e);
                }
            }
        }
        Ok(Listing { site: self.site.address(), sitename: info.sitename, fetched: chrono::Utc::now().timestamp(), courses, files, missed, missed_why })
    }

    /// The address that hands out a file to this key; `None` for a file on another server, which never gets the key.
    pub fn file_url(&self, raw: &str) -> Option<String> {
        let mut url = url::Url::parse(raw).ok()?;
        if !self.site.same_host(&url) {
            return None;
        }
        let path = url.path().to_string();
        if !path.contains("/webservice/pluginfile.php") {
            url.set_path(&path.replacen("/pluginfile.php", "/webservice/pluginfile.php", 1));
        }
        let kept: Vec<(String, String)> = url.query_pairs().filter(|(k, _)| k != "token").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        url.query_pairs_mut().clear().extend_pairs(kept).append_pair("token", &self.token);
        Some(url.into())
    }

    /// Loads `file` into `folder` as `name`: first into a hidden file next to it, which becomes the real one only when complete.
    /// An existing file is never replaced; the new one gets the next free number. Returns where it landed.
    pub fn download(&self, file: &RemoteFile, folder: &Path, name: &str, cancel: &AtomicBool, mut progress: impl FnMut(u64)) -> Result<PathBuf, Error> {
        reachable(&self.site, self.route.as_ref())?;
        let url = self.file_url(&file.url).ok_or_else(|| Error::Moodle(tr("Die Datei liegt auf einem anderen Server.")))?;
        if let Some(problem) = super::text::file_name_problem(name) {
            return Err(Error::File(problem));
        }
        let io = |e: std::io::Error| Error::File(super::errors::explain_io(&e).unwrap_or_else(|| e.to_string()));
        std::fs::create_dir_all(folder).map_err(io)?;
        let part = folder.join(format!(".{}.{}.schrumbi-part", part_stem(name), uuid::Uuid::new_v4().simple()));
        let result = (|| {
            let mut response = self.agent.get(&url).call().map_err(|e| net(e, &self.token, self.route.as_ref()))?;
            match response.status().as_u16() {
                404 | 410 => return Err(Error::Gone),
                401 | 403 => return Err(Error::KeyInvalid),
                s if s >= 400 => return Err(Error::Offline),
                _ => {}
            }
            let json = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
            if json && file.mime != "application/json" {
                let body = response.body_mut().with_config().limit(1 << 20).read_to_string().map_err(|e| net(e, &self.token, self.route.as_ref()))?;
                answer(&body, &self.token)?;
                return Err(Error::NotMoodle);
            }
            let mut reader = response.body_mut().as_reader();
            let mut out = std::fs::File::create(&part).map_err(io)?;
            let mut buffer = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let n = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(if self.route.is_some() { Error::Access(self.route.as_ref().map(access::trouble).unwrap_or_default()) } else { Error::Offline }),
                };
                out.write_all(&buffer[..n]).map_err(io)?;
                total += n as u64;
                progress(total);
            }
            out.sync_all().map_err(io)?;
            drop(out);
            if file.size > 0 && total != file.size {
                return Err(Error::Incomplete);
            }
            place(&part, &folder.join(name)).map_err(io)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result
    }
}

/// The course a module link points at, when it is a course page of `site`.
pub fn course_in(link: &ModuleLink, site: &Site) -> Option<i64> {
    let url = link.url()?;
    if !site.same_host(&url) || !url.path().ends_with("/course/view.php") {
        return None;
    }
    url.query_pairs().find(|(k, _)| k == "id").and_then(|(_, v)| v.trim().parse().ok()).filter(|id: &i64| *id > 0)
}

/// The module whose Moodle link names `course`; one of `semester` wins over older ones. Never a guess.
pub fn module_for<'a>(config: &'a StudyConfig, site: &Site, course: i64, semester: Option<&str>) -> Option<&'a Module> {
    let linked: Vec<&Module> = config.modules.iter().filter(|m| m.links.iter().any(|l| course_in(l, site) == Some(course))).collect();
    linked.iter().rev().find(|m| Some(m.semester.as_str()) == semester).or_else(|| linked.last()).copied()
}

/// Whether any module links a course page; then the Moodle tab is worth showing.
pub fn linked_anywhere(config: &StudyConfig) -> bool {
    config.modules.iter().flat_map(|m| &m.links).any(|l| l.url().is_some_and(|u| u.path().ends_with("/course/view.php")))
}

/// The Moodle a module link or a calendar address belongs to, to fill in the sign-in.
pub fn guess_site(calendar: Option<&str>, config: Option<&StudyConfig>) -> Option<String> {
    if let Some(site) = calendar.filter(|c| c.contains("/calendar/export_execute.php")).and_then(|c| Site::parse(c).ok()) {
        return Some(site.address());
    }
    let link = config?.modules.iter().flat_map(|m| &m.links).find(|l| l.url().is_some_and(|u| u.path().ends_with("/course/view.php")))?;
    Site::parse(&link.address).ok().map(|s| s.address())
}

pub fn course_url(site: &Site, course: i64) -> String {
    site.url(&format!("/course/view.php?id={course}"))
}

/// The Moodle page of the activity holding `file`, which opens in the browser without the key.
pub fn activity_url(site: &Site, file: &RemoteFile) -> String {
    if file.module > 0 && !file.kind.is_empty() && file.kind.chars().all(|c| c.is_ascii_alphanumeric()) { site.url(&format!("/mod/{}/view.php?id={}", file.kind, file.module)) } else { course_url(site, file.course) }
}

fn cache_file() -> Option<PathBuf> {
    super::prefs::config_dir().map(|d| d.join("moodle-liste.json"))
}

/// The list from the last look; `None` when there is none or it belongs to another site.
pub fn load_cache(site: &str) -> Option<Listing> {
    let listing: Listing = serde_json::from_slice(&std::fs::read(cache_file()?).ok()?).ok()?;
    (listing.site == site).then_some(listing)
}

static CACHE_TURN: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

/// Changes whenever the cache is forgotten; pass it to `save_cache`.
pub fn cache_turn() -> u64 {
    *CACHE_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keeps the list for the next start, unless the cache was forgotten since `turn`.
pub fn save_cache(listing: &Listing, turn: u64) {
    let current = CACHE_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *current != turn {
        return;
    }
    if let Some(path) = cache_file() {
        let _ = path.parent().map(std::fs::create_dir_all);
        if let Ok(bytes) = serde_json::to_vec(listing) {
            let _ = super::note_buffer::write_atomic(&path, &bytes);
        }
    }
}

pub fn forget_cache() {
    let mut current = CACHE_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *current += 1;
    if let Some(path) = cache_file() {
        let _ = std::fs::remove_file(path);
    }
}
