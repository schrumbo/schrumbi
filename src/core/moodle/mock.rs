//! A small Moodle on 127.0.0.1 for tests and driven instances: sign-in, courses, contents and file downloads.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

use serde_json::{Value, json};

/// Key the mock hands out for `student` / `geheim`.
pub const TOKEN: &str = "mock0key0123456789abcdef0123456789";
pub const USER: &str = "student";
pub const PASSWORD: &str = "geheim";
const BASE_TIME: i64 = 1_765_000_000;

/// What the mock offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub courses: usize,
    pub files: usize,
    /// Sign-in and every call answer that apps are not allowed.
    pub blocked: bool,
    /// The plain course list is refused, so the dashboard's list has to be used.
    pub no_enrol: bool,
    /// The first file arrives shorter than announced.
    pub short: bool,
}

impl Default for Spec {
    fn default() -> Self {
        Self { courses: 3, files: 12, blocked: false, no_enrol: false, short: false }
    }
}

impl Spec {
    /// Reads `SCHRUMBI_MOODLE_MOCK`, e.g. `courses=12,files=2000` or `blocked`; only driven instances start it.
    pub fn from_env() -> Option<Spec> {
        if !super::super::drive::on() {
            return None;
        }
        let raw = std::env::var("SCHRUMBI_MOODLE_MOCK").ok()?;
        let mut spec = Spec::default();
        for part in raw.split(',').map(str::trim) {
            match part.split_once('=') {
                Some(("courses", n)) => spec.courses = n.parse().unwrap_or(spec.courses).clamp(0, 500),
                Some(("files", n)) => spec.files = n.parse().unwrap_or(spec.files).min(100_000),
                None if part == "blocked" => spec.blocked = true,
                None if part == "noenrol" => spec.no_enrol = true,
                None if part == "short" => spec.short = true,
                _ => {}
            }
        }
        Some(spec)
    }
}

/// A running mock; it serves until the process ends.
#[derive(Debug, Clone)]
pub struct Server {
    pub address: String,
}

pub fn start(spec: Spec) -> std::io::Result<Server> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", listener.local_addr()?);
    let base = address.clone();
    std::thread::Builder::new().name("moodle-mock".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (spec, base) = (spec.clone(), base.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &spec, &base);
            });
        }
    })?;
    Ok(Server { address })
}

fn form(text: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(text.as_bytes()).into_owned().collect()
}

fn serve(stream: TcpStream, spec: &Spec, base: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length.min(1 << 20)];
    reader.read_exact(&mut body)?;
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let mut params = form(query);
    params.extend(form(&String::from_utf8_lossy(&body)));
    let (status, kind, bytes) = route(&method, path, &params, spec, base);
    let mut out = stream;
    write!(out, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len())?;
    out.write_all(&bytes)?;
    out.flush()
}

fn json_reply(v: Value) -> (&'static str, &'static str, Vec<u8>) {
    ("200 OK", "application/json; charset=utf-8", v.to_string().into_bytes())
}

fn route(method: &str, path: &str, params: &HashMap<String, String>, spec: &Spec, base: &str) -> (&'static str, &'static str, Vec<u8>) {
    let get = |k: &str| params.get(k).map(String::as_str).unwrap_or_default();
    match (method, path) {
        ("POST", "/login/token.php") => json_reply(if spec.blocked {
            json!({ "error": "Web services must be enabled in Advanced features.", "errorcode": "enablewsdescription" })
        } else if get("username") == USER && get("password") == PASSWORD && get("service") == "moodle_mobile_app" {
            json!({ "token": TOKEN, "privatetoken": null })
        } else {
            json!({ "error": "Ungültige Anmeldedaten. Versuchen Sie es noch einmal!", "errorcode": "invalidlogin", "stacktrace": null })
        }),
        ("POST", "/webservice/rest/server.php") => json_reply(if spec.blocked {
            json!({ "exception": "webservice_access_exception", "errorcode": "accessexception", "message": "Access control exception" })
        } else if get("wstoken") != TOKEN {
            json!({ "exception": "moodle_exception", "errorcode": "invalidtoken", "message": format!("Ungültiges Token - Token nicht gefunden ({})", get("wstoken")) })
        } else {
            function(get("wsfunction"), params, spec, base)
        }),
        ("GET", p) if p.starts_with("/webservice/pluginfile.php/") => {
            if get("token") != TOKEN {
                return json_reply(json!({ "error": "Invalid token", "errorcode": "invalidtoken" }));
            }
            let index = p.split('/').nth(3).and_then(|n| n.parse::<usize>().ok()).unwrap_or(usize::MAX);
            match files(spec, base).into_iter().find(|f| f.0 == index) {
                Some((i, _, file)) => {
                    let size = file["filesize"].as_u64().unwrap_or(0) as usize;
                    let name = file["filename"].as_str().unwrap_or_default();
                    let served = if spec.short && i == 0 { size.saturating_sub(10) } else { size };
                    ("200 OK", "application/octet-stream", content(name, served))
                }
                None => ("404 Not Found", "text/plain", b"not found".to_vec()),
            }
        }
        _ => ("404 Not Found", "text/html", b"<html>404</html>".to_vec()),
    }
}

fn content(name: &str, size: usize) -> Vec<u8> {
    let mut out = if name.to_lowercase().ends_with(".pdf") {
        b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n".to_vec()
    } else {
        Vec::new()
    };
    while out.len() < size {
        out.extend_from_slice(b"% Schrumbi Moodle mock\n");
    }
    out.truncate(size);
    out
}

const NAMES: [&str; 10] = ["Vorlesung {n}.pdf", "Übungsblatt {n}.pdf", "Lösung Blatt {n}.pdf", "Folien Kapitel {n}.pptx", "Skript.pdf", "Daten {n}.xlsx", "Blatt {n}: Aufgaben?.pdf", "CON.txt", "Abgabe/Vorlage {n}.docx", "Zusammenfassung mit einem sehr langen Namen, den Moodle so hergibt, weil Lehrende gern alles in den Titel schreiben {n}.pdf"];

fn course_id(i: usize) -> i64 {
    101 + i as i64
}

fn course_name(i: usize) -> String {
    ["Analysis 1", "Lineare Algebra", "Einführung in die Programmierung", "Rechnerarchitektur", "Statistik", "Technisches Englisch", "Datenbanken", "Betriebssysteme"].get(i).map_or_else(|| format!("Kurs {}", i + 1), ToString::to_string)
}

/// Every file: index, course index and its content entry.
fn files(spec: &Spec, base: &str) -> Vec<(usize, usize, Value)> {
    if spec.courses == 0 {
        return Vec::new();
    }
    (0..spec.files)
        .map(|i| {
            let course = i % spec.courses;
            let n = i / spec.courses + 1;
            let name = NAMES[(i / spec.courses) % NAMES.len()].replace("{n}", &format!("{n:02}"));
            let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
            let prefix = if i % 2 == 0 { "/webservice/pluginfile.php" } else { "/pluginfile.php" };
            let entry = json!({
                "type": "file",
                "filename": name,
                "filepath": if i % 5 == 4 { "/Übungen/" } else { "/" },
                "filesize": 1000 + (i * 7919) % 300_000,
                "fileurl": format!("{base}{prefix}/{i}/mod_resource/content/1/{encoded}?forcedownload=1"),
                "timecreated": BASE_TIME - (i as i64) * 5400 - 60,
                "timemodified": BASE_TIME - (i as i64) * 5400,
                "mimetype": "application/octet-stream",
            });
            (i, course, entry)
        })
        .collect()
}

fn courses(spec: &Spec) -> Vec<Value> {
    (0..spec.courses).map(|i| json!({ "id": course_id(i), "fullname": course_name(i), "shortname": format!("K{}", i + 1), "visible": 1 })).collect()
}

fn function(name: &str, params: &HashMap<String, String>, spec: &Spec, base: &str) -> Value {
    match name {
        "core_webservice_get_site_info" => json!({ "sitename": "Moodle der Beispiel-Uni", "username": USER, "userid": 42, "release": "4.5" }),
        "core_enrol_get_users_courses" if spec.no_enrol => json!({ "exception": "webservice_access_exception", "errorcode": "accessexception", "message": "Access control exception" }),
        "core_enrol_get_users_courses" => Value::Array(courses(spec)),
        "core_course_get_enrolled_courses_by_timeline_classification" => json!({ "courses": courses(spec), "nextoffset": spec.courses }),
        "core_course_get_contents" => {
            let wanted: i64 = params.get("courseid").and_then(|c| c.parse().ok()).unwrap_or(0);
            let mut modules: Vec<Value> = files(spec, base)
                .into_iter()
                .filter(|(_, course, _)| course_id(*course) == wanted)
                .map(|(i, _, entry)| json!({ "id": 5000 + i, "name": format!("Material {}", i / spec.courses.max(1) + 1), "modname": if i % 5 == 4 { "folder" } else { "resource" }, "contents": [entry] }))
                .collect();
            if wanted < course_id(0) || wanted >= course_id(spec.courses) {
                return json!({ "exception": "moodle_exception", "errorcode": "invalidrecord", "message": "Datensatz kann nicht gefunden werden" });
            }
            modules.push(json!({ "id": 1, "name": "Ankündigungen", "modname": "forum" }));
            modules.push(json!({ "id": 2, "name": "Webseite", "modname": "url", "contents": [{ "type": "url", "filename": "Webseite", "fileurl": "https://example.org" }] }));
            let mut sections: Vec<Value> = modules.chunks(8).enumerate().map(|(w, chunk)| json!({ "id": w, "name": format!("Woche {}", w + 1), "modules": chunk })).collect();
            if sections.is_empty() {
                sections.push(json!({ "id": 0, "name": "Allgemeines", "modules": [] }));
            }
            Value::Array(sections)
        }
        _ => json!({ "exception": "dml_missing_record_exception", "errorcode": "invalidrecord", "message": "Die Funktion gibt es nicht" }),
    }
}
