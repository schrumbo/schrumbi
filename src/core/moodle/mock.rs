//! A small Moodle on 127.0.0.1 for tests and driven instances: sign-in, courses, contents and file downloads.
//! With `vpn_only` it sits inside a mock university network and answers only what arrives through its WireGuard server or its proxy.
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use serde_json::{Value, json};

/// Key the mock hands out for `student` / `geheim`.
pub const TOKEN: &str = "mock0key0123456789abcdef0123456789";
pub const USER: &str = "student";
pub const PASSWORD: &str = "geheim";
/// The Moodle's name inside the mock university network; unknown everywhere else.
pub const INTERNAL_HOST: &str = "moodle.uni-netz.test";
/// The VPN gateway's name in the mock university network; it never resolves anywhere, and a mock program stands in for OpenConnect.
pub const GATEWAY_HOST: &str = "vpn.uni-netz.test";
pub(crate) const INTERNAL_IP: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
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
    /// Reachable only through the mock university network.
    pub vpn_only: bool,
    /// Size of one extra file in the first course, for throughput runs.
    pub big: u64,
    /// How many assignments there are, spread over the courses.
    pub tasks: usize,
    /// Every assignment function answers that apps are not allowed.
    pub assign_off: bool,
    pub comments_off: bool,
    pub notices_off: bool,
    /// Removing a submission is a function this Moodle does not know.
    pub remove_off: bool,
    /// The first upload of a file with `kaputt` in its name fails once.
    pub upload_fail: bool,
    /// Saving a submission drops its last file, so the read-back must notice.
    pub save_mismatch: bool,
    /// Uploads are slowed down, so progress and cancelling can be watched.
    pub upload_slow: bool,
}

impl Default for Spec {
    fn default() -> Self {
        Self { courses: 3, files: 12, blocked: false, no_enrol: false, short: false, vpn_only: false, big: 0, tasks: 9, assign_off: false, comments_off: false, notices_off: false, remove_off: false, upload_fail: false, save_mismatch: false, upload_slow: false }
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
                Some(("big", n)) => spec.big = n.parse::<u64>().unwrap_or(0).min(4096) << 20,
                Some(("tasks", n)) => spec.tasks = n.parse().unwrap_or(spec.tasks).min(20_000),
                None if part == "assign-off" => spec.assign_off = true,
                None if part == "comments-off" => spec.comments_off = true,
                None if part == "notices-off" => spec.notices_off = true,
                None if part == "remove-off" => spec.remove_off = true,
                None if part == "upload-fail" => spec.upload_fail = true,
                None if part == "save-mismatch" => spec.save_mismatch = true,
                None if part == "upload-slow" => spec.upload_slow = true,
                None if part == "vpn-only" => spec.vpn_only = true,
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
#[cfg_attr(not(test), allow(dead_code))]
pub struct Server {
    pub address: String,
    /// Where the Moodle really listens on this computer.
    pub direct: String,
    pub network: Option<Network>,
}

/// The ways into a mock university network.
#[derive(Clone)]
pub struct Network {
    /// A WireGuard file for it.
    pub wireguard: String,
    pub socks: String,
    pub http: String,
}

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Network").finish_non_exhaustive()
    }
}

static ROUTED: Mutex<Option<HashSet<u16>>> = Mutex::new(None);

fn mark_routed(port: u16) {
    ROUTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_with(HashSet::new).insert(port);
}

fn routed(port: u16) -> bool {
    ROUTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|r| r.contains(&port))
}

pub fn start(spec: Spec) -> std::io::Result<Server> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let local = listener.local_addr()?;
    let direct = format!("http://{local}");
    let address = if spec.vpn_only { format!("http://{INTERNAL_HOST}") } else { direct.clone() };
    let base = address.clone();
    let only_routed = spec.vpn_only;
    let state = Arc::new(Mutex::new(super::mock_assign::State::new(&spec, course_id)));
    std::thread::Builder::new().name("moodle-mock".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (spec, base, state) = (spec.clone(), base.clone(), state.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &spec, &base, &state);
            });
        }
    })?;
    let network = if only_routed { Some(network(local)?) } else { None };
    if let (Some(n), Some(dir)) = (&network, super::super::drive::dir()) {
        let _ = std::fs::write(dir.join("uni-netz.conf"), &n.wireguard);
        let _ = std::fs::write(dir.join("uni-proxy.txt"), format!("{}\n{}\n", n.socks, n.http));
        #[cfg(unix)]
        let _ = fake_vpn(local, dir);
    }
    Ok(Server { address, direct, network })
}

fn key_pair() -> (String, String) {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let secret = boringtun::x25519::StaticSecret::from(bytes);
    let public = boringtun::x25519::PublicKey::from(&secret);
    let b64 = base64::engine::general_purpose::STANDARD;
    (b64.encode(secret.to_bytes()), b64.encode(public.as_bytes()))
}

/// What runs on the server end of the mock university network: its name and the Moodle behind port 80.
pub fn network_serve(moodle: SocketAddr) -> super::access::stack::Serve {
    super::access::stack::Serve { listen: 80, forward: moodle, names: HashMap::from([(INTERNAL_HOST.to_string(), INTERNAL_IP)]), routed: Arc::new(mark_routed) }
}

/// Starts a mock university network around the Moodle at `moodle`: a WireGuard server and a proxy on 127.0.0.1,
/// both letting only the Moodle's internal name through.
pub fn network(moodle: SocketAddr) -> std::io::Result<Network> {
    use super::access::stack::Stack;
    let (server_private, server_public) = key_pair();
    let (client_private, client_public) = key_pair();
    let preshared = key_pair().0;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::io::Result<(SocketAddr, SocketAddr)>>();
    let psk = preshared.clone();
    std::thread::Builder::new().name("moodle-mock-network".into()).spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async move {
            let serve = network_serve(moodle);
            let started = Stack::server(&server_private, &client_public, Some(&psk), (INTERNAL_IP.into(), 24), serve).await;
            let proxy = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
            let (stack, udp, proxy) = match (started, proxy) {
                (Ok((stack, udp)), Ok(proxy)) => (stack, udp, proxy),
                (Err(e), _) | (_, Err(e)) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let Ok(proxy_at) = proxy.local_addr() else { return };
            let _ = ready_tx.send(Ok((udp, proxy_at)));
            let (_keep, cmds) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(stack.run(cmds, None));
            while let Ok((stream, _)) = proxy.accept().await {
                tokio::spawn(proxy_client(stream, moodle));
            }
            drop(_keep);
        });
    })?;
    let (udp, proxy) = ready_rx.recv().map_err(|_| std::io::Error::other("mock network did not start"))??;
    let wireguard = format!(
        "# Mock-Uni\r\n[Interface]\r\nPrivateKey = {client_private}\r\nAddress = 10.77.0.2/32, fd77::2/128\r\nDNS = {INTERNAL_IP}\r\n\r\n[Peer]\r\nPublicKey = {server_public}\r\nPresharedKey = {preshared}\r\nEndpoint = {udp}\r\nAllowedIPs = 10.77.0.0/24\r\nPersistentKeepalive = 25\r\n"
    );
    Ok(Network { wireguard, socks: format!("socks5://{USER}:{PASSWORD}@{proxy}"), http: format!("http://{USER}:{PASSWORD}@{proxy}") })
}

async fn proxy_client(mut stream: tokio::net::TcpStream, moodle: SocketAddr) {
    use super::access::socks::{self, Target, reply};
    let mut first = [0u8; 1];
    if stream.peek(&mut first).await.is_err() {
        return;
    }
    let allowed = |host: &str, port: u16| host.eq_ignore_ascii_case(INTERNAL_HOST) && port == 80;
    if first[0] == 5 {
        let Ok(target) = socks::accept(&mut stream, Some((USER, PASSWORD))).await else { return };
        let ok = match &target {
            Target::Name(h, p) => allowed(h, *p),
            Target::Ip(_) => false,
        };
        if !ok {
            let _ = socks::send_reply(&mut stream, reply::NOT_ALLOWED).await;
            return;
        }
        let Ok(mut inner) = tokio::net::TcpStream::connect(moodle).await else {
            let _ = socks::send_reply(&mut stream, reply::REFUSED).await;
            return;
        };
        if let Ok(a) = inner.local_addr() {
            mark_routed(a.port());
        }
        if socks::send_reply(&mut stream, reply::OK).await.is_ok() {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut inner).await;
        }
        return;
    }
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
        match stream.read(&mut byte).await {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let mut lines = text.lines();
    let first_line = lines.next().unwrap_or_default().to_string();
    let mut parts = first_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    let expected = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}")));
    let authorized = lines.any(|l| l.split_once(':').is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("proxy-authorization") && v.trim() == expected));
    let (host, port) = target.rsplit_once(':').map_or((target, 0), |(h, p)| (h, p.parse().unwrap_or(0)));
    let answer: &[u8] = if method != "CONNECT" {
        b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n"
    } else if !authorized {
        b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"uni\"\r\nContent-Length: 0\r\n\r\n"
    } else if !allowed(host, port) {
        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"
    } else {
        b""
    };
    if !answer.is_empty() {
        let _ = stream.write_all(answer).await;
        return;
    }
    let Ok(mut inner) = tokio::net::TcpStream::connect(moodle).await else { return };
    if let Ok(a) = inner.local_addr() {
        mark_routed(a.port());
    }
    if stream.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.is_ok() {
        let _ = tokio::io::copy_bidirectional(&mut stream, &mut inner).await;
    }
}

fn form(text: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(text.as_bytes()).into_owned().collect()
}

type Shared = Arc<Mutex<super::mock_assign::State>>;

fn serve(stream: TcpStream, spec: &Spec, base: &str, state: &Shared) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let mut length = 0usize;
    let mut content_type = String::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap_or(0);
            } else if k.trim().eq_ignore_ascii_case("content-type") {
                content_type = v.trim().to_string();
            }
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let uploading = path == "/webservice/upload.php";
    let mut body = vec![0; length.min(if uploading { 512 << 20 } else { 1 << 20 })];
    if uploading && spec.upload_slow {
        let mut at = 0;
        while at < body.len() {
            let end = (at + 64 * 1024).min(body.len());
            reader.read_exact(&mut body[at..end])?;
            at = end;
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    } else {
        reader.read_exact(&mut body)?;
    }
    let mut params = form(query);
    let outside = spec.vpn_only && !stream.peer_addr().is_ok_and(|a| routed(a.port()));
    let (status, kind, bytes) = if outside {
        ("403 Forbidden", "text/html", b"<html>Nur aus dem Uni-Netz</html>".to_vec())
    } else if uploading && method == "POST" {
        let (fields, files) = super::mock_assign::multipart(&body, &content_type);
        params.extend(fields);
        let mut s = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        json_reply(super::mock_assign::upload(&params, files, spec, &mut s))
    } else {
        params.extend(form(&String::from_utf8_lossy(&body)));
        route(&method, path, &params, spec, base, state)
    };
    let mut out = stream;
    write!(out, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len())?;
    out.write_all(&bytes)?;
    out.flush()?;
    out.shutdown(std::net::Shutdown::Write)?;
    out.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    std::io::copy(&mut reader, &mut std::io::sink()).map(drop)
}

fn json_reply(v: Value) -> (&'static str, &'static str, Vec<u8>) {
    ("200 OK", "application/json; charset=utf-8", v.to_string().into_bytes())
}

fn route(method: &str, path: &str, params: &HashMap<String, String>, spec: &Spec, base: &str, state: &Shared) -> (&'static str, &'static str, Vec<u8>) {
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
            let mut s = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            super::mock_assign::function(get("wsfunction"), params, spec, base, &mut s).unwrap_or_else(|| function(get("wsfunction"), params, spec, base))
        }),
        ("GET", p) if p.starts_with("/webservice/pluginfile.php/1/assign") => {
            if get("token") != TOKEN {
                return json_reply(json!({ "error": "Invalid token", "errorcode": "invalidtoken" }));
            }
            let s = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match super::mock_assign::file(p, &s) {
                Some(bytes) => ("200 OK", "application/pdf", bytes),
                None => ("404 Not Found", "text/plain", b"not found".to_vec()),
            }
        }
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
        ("GET", "/login/index.php") => ("200 OK", "text/html; charset=utf-8", b"<html><title>Moodle der Beispiel-Uni</title></html>".to_vec()),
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
        .chain((spec.big > 0).then(|| {
            let i = spec.files;
            (i, 0, json!({ "type": "file", "filename": "Vorlesungsaufzeichnung.mp4", "filepath": "/", "filesize": spec.big, "fileurl": format!("{base}/webservice/pluginfile.php/{i}/mod_resource/content/1/Vorlesungsaufzeichnung.mp4"), "timecreated": BASE_TIME, "timemodified": BASE_TIME + 60, "mimetype": "video/mp4" }))
        }))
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

#[cfg(unix)]
#[cfg_attr(not(test), allow(unused_imports))]
pub use fake::{FakeGateway, Launch, fake_gateway, fake_openconnect, fake_openvpn};

#[cfg(unix)]
fn fake_vpn(moodle: SocketAddr, dir: &std::path::Path) -> std::io::Result<()> {
    let launch = Launch { exe: std::env::current_exe()?, args: Vec::new(), libtest: false, scenario: None };
    let gateway = fake_gateway(moodle, launch)?;
    gateway.install(&dir.join("bin"))?;
    std::fs::write(dir.join("uni-netz.ovpn"), format!("client\ndev tun\nproto udp\nremote {GATEWAY_HOST} 1194\nauth-user-pass\n<ca>\n-----BEGIN CERTIFICATE-----\nTU9DSy1aRVJUSUZJS0FULUZVRVItRElFLVRFU1RT\n-----END CERTIFICATE-----\n</ca>\n"))?;
    std::fs::write(dir.join("uni-anyconnect.xml"), format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<AnyConnectProfile xmlns=\"http://schemas.xmlsoap.org/encoding/\"><ServerList><HostEntry><HostName>Mock-Uni</HostName><HostAddress>{GATEWAY_HOST}</HostAddress></HostEntry></ServerList></AnyConnectProfile>\n"))?;
    std::mem::forget(gateway);
    Ok(())
}

#[cfg(unix)]
mod fake {
    use std::io::{self, BufRead, Read, Write};
    use std::net::SocketAddr;
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use base64::Engine;

    use super::super::access::bridge::{self, Guard};
    use super::super::access::openvpn::tokens;
    use super::super::access::stack::Stack;
    use super::{GATEWAY_HOST, INTERNAL_IP, network_serve};

    const USER_NAME: &str = "student";
    const PASSWORD_TEXT: &str = "geheim";
    const CODE: &str = "123456";
    const GROUP: &str = "Studierende";
    const PIN: &str = "pin-sha256:FAKEPIN=";
    const OPENVPN_VERSION_TEXT: &str = "OpenVPN 2.7.1 aarch64-apple-darwin [SSL (OpenSSL)] [LZO] [LZ4]\n";
    const VERSION_TEXT: &str = "OpenConnect version v9.12\nUsing GnuTLS 3.8.0. Features present: PKCS#11, RSA software token, HOTP software token, TOTP software token, Yubikey OATH, System keys, DTLS, ESP\nSupported protocols: anyconnect (default), nc, gp, pulse, f5, fortinet, array\n";

    /// How the mock OpenConnect is started: this executable, with which arguments, and whether libtest sits in between.
    #[derive(Debug, Clone)]
    pub struct Launch {
        pub exe: PathBuf,
        pub args: Vec<String>,
        /// The executable is a test binary: its own output must not mix with the program's, and the arguments travel in the environment.
        pub libtest: bool,
        pub scenario: Option<String>,
    }

    /// A packet server that stands in for the university's VPN gateway, with a wrapper that stands in for OpenConnect.
    #[derive(Debug)]
    pub struct FakeGateway {
        /// The unix socket the mock program connects its packets to.
        pub tun: PathBuf,
        /// A folder with executable `openconnect` and `openvpn`.
        pub bin: PathBuf,
        /// One line per run of the mock program and per signal it got.
        pub log: PathBuf,
        dir: PathBuf,
        launch: Launch,
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    impl FakeGateway {
        fn script(&self, program: &str) -> String {
            let mut out = String::from("#!/bin/sh\n");
            let mut vars = vec![("SCHRUMBI_FAKE_VPN", program.to_string()), ("SCHRUMBI_FAKE_TUN", self.tun.to_string_lossy().into_owned()), ("SCHRUMBI_FAKE_LOG", self.log.to_string_lossy().into_owned())];
            if let Some(s) = &self.launch.scenario {
                vars.push(("SCHRUMBI_FAKE_SCENARIO", s.clone()));
            }
            if self.launch.libtest {
                out.push_str("exec 3>&1\n");
                vars.push(("SCHRUMBI_TEST_ROLE", program.into()));
                vars.push(("SCHRUMBI_FAKE_STDOUT_FD", "3".into()));
            }
            for (k, v) in vars {
                out.push_str(&format!("export {k}={}\n", quote(&v)));
            }
            if self.launch.libtest {
                out.push_str("export SCHRUMBI_TEST_ARGS=\"$(printf '%s\\n' \"$@\")\"\n");
            }
            out.push_str(&format!("exec {}", quote(&self.launch.exe.to_string_lossy())));
            for a in &self.launch.args {
                out.push(' ');
                out.push_str(&quote(a));
            }
            out.push_str(if self.launch.libtest { " >/dev/null\n" } else { " \"$@\"\n" });
            out
        }

        /// Writes the wrappers as `openconnect` and `openvpn` into `dir`, which is created when needed; returns the first.
        pub fn install(&self, dir: &Path) -> io::Result<PathBuf> {
            std::fs::create_dir_all(dir)?;
            self.install_program(dir, "openvpn")?;
            self.install_program(dir, "openconnect")
        }

        fn install_program(&self, dir: &Path, program: &str) -> io::Result<PathBuf> {
            let path = dir.join(program);
            let temp = dir.join(format!(".{program}-{}", uuid::Uuid::new_v4().simple()));
            std::fs::write(&temp, self.script(program))?;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
            std::fs::rename(&temp, &path)?;
            Ok(path)
        }

        #[cfg_attr(not(test), allow(dead_code))]
        /// The lines of the log.
        pub fn lines(&self) -> Vec<String> {
            std::fs::read_to_string(&self.log).unwrap_or_default().lines().map(str::to_string).collect()
        }
    }

    impl Drop for FakeGateway {
        fn drop(&mut self) {
            for _ in 0..40 {
                let _ = std::fs::remove_dir_all(&self.dir);
                if !self.dir.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// Starts the packet server for the Moodle at `moodle` and the wrapper that starts the mock program.
    pub fn fake_gateway(moodle: SocketAddr, launch: Launch) -> io::Result<FakeGateway> {
        let dir = std::env::temp_dir().join(format!("sf-{}", uuid::Uuid::new_v4().simple().to_string().chars().take(10).collect::<String>()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let tun = dir.join("t.sock");
        let listener = UnixListener::bind(&tun)?;
        std::thread::Builder::new().name("moodle-mock-gateway".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    rt.block_on(async move {
                        if stream.set_nonblocking(true).is_err() {
                            return;
                        }
                        let Ok(stream) = tokio::net::UnixStream::from_std(stream) else { return };
                        let server = Stack::serve_packets(stream, (INTERNAL_IP.into(), 24), network_serve(moodle));
                        let (keep, cmds) = tokio::sync::mpsc::unbounded_channel();
                        server.run(cmds, None).await;
                        drop(keep);
                    });
                });
            }
        })?;
        let gateway = FakeGateway { bin: dir.join("bin"), log: dir.join("fake.log"), tun, dir, launch };
        gateway.install(&gateway.bin)?;
        Ok(gateway)
    }

    static SIGNAL: AtomicI32 = AtomicI32::new(0);

    extern "C" fn caught(signal: libc::c_int) {
        SIGNAL.store(signal, Ordering::SeqCst);
    }

    fn log_line(line: String) {
        if let Some(path) = std::env::var_os("SCHRUMBI_FAKE_LOG")
            && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = file.write_all(format!("{line}\n").as_bytes());
        }
    }

    fn side_file(suffix: &str) -> Option<PathBuf> {
        std::env::var_os("SCHRUMBI_FAKE_LOG").map(|l| {
            let mut name = PathBuf::from(l).into_os_string();
            name.push(suffix);
            PathBuf::from(name)
        })
    }

    fn output() -> Box<dyn Write> {
        let fd = std::env::var("SCHRUMBI_FAKE_STDOUT_FD").ok().and_then(|v| v.parse::<i32>().ok()).filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } >= 0);
        match fd {
            Some(fd) => Box::new(unsafe { std::fs::File::from_raw_fd(fd) }),
            None => Box::new(io::stdout()),
        }
    }

    fn prompt(text: &str) {
        let mut err = io::stderr();
        let _ = err.write_all(text.as_bytes());
        let _ = err.flush();
    }

    fn read_line(input: &mut impl BufRead) -> Option<String> {
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
        }
    }

    /// Behaves like OpenConnect for the command lines Schrumbi uses; what it does comes from `SCHRUMBI_FAKE_SCENARIO`.
    pub fn fake_openconnect(args: Vec<String>) -> i32 {
        let scenario: Vec<String> = std::env::var("SCHRUMBI_FAKE_SCENARIO").unwrap_or_default().split(',').map(|s| s.trim().to_string()).collect();
        let has = |name: &str| scenario.iter().any(|s| s == name);
        let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
        let mut out = output();
        let phase = if args.iter().any(|a| a == "--version") {
            0
        } else if args.iter().any(|a| a == "--authenticate") {
            1
        } else {
            2
        };
        log_line(format!("run phase={phase} pid={} argv={}", std::process::id(), args.join(" ")));
        match phase {
            0 => {
                let _ = out.write_all(VERSION_TEXT.as_bytes());
                let _ = out.flush();
                0
            }
            1 => authenticate(&args, &has, &value, &mut out),
            _ => tunnel(&args, &has, &value),
        }
    }

    fn authenticate(args: &[String], has: &dyn Fn(&str) -> bool, value: &dyn Fn(&str) -> Option<String>, out: &mut Box<dyn Write>) -> i32 {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let password = read_line(&mut input).unwrap_or_default();
        if has("cert") && value("--servercert").as_deref() != Some(PIN) {
            prompt(&format!("Server certificate verify failed: signer not found\n\nCertificate from VPN server \"{GATEWAY_HOST}\" failed verification.\nReason: signer not found\nTo trust this server in future, perhaps add this to your command line:\n    --servercert {PIN}\n"));
            return 1;
        }
        if has("cert-changed") && value("--servercert").is_some_and(|v| v != PIN) {
            prompt(&format!("None of the 1 fingerprint(s) specified via --servercert match server's certificate: {PIN}\n"));
            return 1;
        }
        if has("unreachable") {
            prompt(&format!("Failed to connect to host {GATEWAY_HOST}\n"));
            return 1;
        }
        if has("odd") {
            prompt("Etwas Unerwartetes ist passiert\n");
            return 1;
        }
        if has("silent-prompt") {
            prompt("Token");
            while read_line(&mut input).is_some() {}
            return 1;
        }
        if has("hostscan") {
            prompt("Error: Server asked us to run CSD hostscan.\nYou need to provide a suitable --csd-wrapper argument.\n");
            return 1;
        }
        prompt("Username:");
        let user = read_line(&mut input).unwrap_or_default();
        let mut group_ok = true;
        if has("group") && value("--authgroup").as_deref() != Some(GROUP) {
            prompt("GROUP: [Studierende|Mitarbeitende]:");
            group_ok = read_line(&mut input).is_some_and(|g| g == GROUP);
        }
        let second = if has("second-password") { Some("Second Password:") } else { has("passcode").then_some("Passcode:") };
        if let Some(label) = second {
            prompt(label);
            if read_line(&mut input).is_none_or(|c| c != CODE) {
                prompt("Login failed.\n");
                return 1;
            }
        }
        if password != PASSWORD_TEXT || user != USER_NAME || !group_ok || has("wrongpw") {
            prompt("Login failed.\n");
            prompt("Password:");
            while read_line(&mut input).is_some() {}
            return 1;
        }
        if has("code") {
            prompt("Response:");
            if read_line(&mut input).is_none_or(|c| c != CODE) {
                prompt("Login failed.\n");
                return 1;
            }
        }
        let cookie = format!("fakecookie-{}", uuid::Uuid::new_v4().simple());
        if let Some(path) = side_file(".cookies")
            && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = file.write_all(format!("{cookie}\n").as_bytes());
        }
        let _ = args;
        let _ = out.write_all(format!("COOKIE='{cookie}'\nHOST='127.0.0.1'\nCONNECT_URL='https://{GATEWAY_HOST}/'\nFINGERPRINT='{PIN}'\nRESOLVE='{GATEWAY_HOST}:127.0.0.1'\n").as_bytes());
        let _ = out.flush();
        0
    }

    fn tunnel(args: &[String], has: &dyn Fn(&str) -> bool, value: &dyn Fn(&str) -> Option<String>) -> i32 {
        let _ = args;
        let stdin = io::stdin();
        let cookie = read_line(&mut stdin.lock()).unwrap_or_default();
        let known = side_file(".cookies").and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|c| c.lines().any(|l| l == cookie));
        let first_run = has("rejectcookie-once") && side_file(".rejected").is_some_and(|p| std::fs::OpenOptions::new().write(true).create_new(true).open(p).is_ok());
        if !known || first_run {
            prompt("Cookie was rejected by server; exiting.\n");
            return 2;
        }
        let Some(script) = value("--script") else { return 1 };
        let Some(tun) = std::env::var_os("SCHRUMBI_FAKE_TUN") else { return 1 };
        let Ok((mine, theirs)) = UnixDatagram::pair() else { return 1 };
        let Ok(stream) = UnixStream::connect(tun) else { return 1 };
        use std::os::fd::AsRawFd;
        let inherited = theirs.as_raw_fd();
        let stdout_fd = std::env::var("SCHRUMBI_FAKE_STDOUT_FD").ok().and_then(|v| v.parse::<i32>().ok());
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script).env("VPNFD", inherited.to_string()).env("INTERNAL_IP4_ADDRESS", "10.77.0.2").env("INTERNAL_IP4_NETMASKLEN", "32").env("INTERNAL_IP4_DNS", "10.77.0.1").env("INTERNAL_IP4_MTU", "1400").env("VPNPID", std::process::id().to_string());
        unsafe {
            command.pre_exec(move || {
                libc::setpgid(0, 0);
                libc::fcntl(inherited, libc::F_SETFD, 0);
                if let Some(fd) = stdout_fd {
                    libc::close(fd);
                }
                Ok(())
            });
        }
        let Ok(mut script) = command.spawn() else { return 1 };
        drop(theirs);
        let handler = if has("stubborn") { libc::SIG_IGN } else { caught as *const () as libc::sighandler_t };
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
            unsafe {
                libc::signal(signal, handler);
            }
        }
        let pump = std::thread::spawn(move || bridge::run(mine, stream, Guard::None));
        let pid = std::process::id();
        loop {
            let signal = SIGNAL.load(Ordering::SeqCst);
            if signal != 0 {
                let name = match signal {
                    libc::SIGHUP => "SIGHUP",
                    libc::SIGINT => "SIGINT",
                    _ => "SIGTERM",
                };
                log_line(format!("signal pid={pid} {name}"));
                break;
            }
            if pump.is_finished() || matches!(script.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Ok(id) = i32::try_from(script.id()) {
            unsafe {
                libc::kill(-id, libc::SIGHUP);
            }
        }
        let _ = script.wait();
        0
    }

    struct Config {
        dev_node: String,
        setenv: Vec<(String, String)>,
        management: String,
        login: bool,
        key_line: String,
    }

    fn parse_config(text: &str) -> Config {
        let mut config = Config { dev_node: String::new(), setenv: Vec::new(), management: String::new(), login: false, key_line: String::new() };
        let mut block: Option<String> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(tag) = &block {
                if trimmed.starts_with(&format!("</{tag}>")) {
                    block = None;
                } else if tag == "key" && config.key_line.is_empty() && !trimmed.is_empty() {
                    config.key_line = trimmed.to_string();
                }
                continue;
            }
            if let Some(tag) = trimmed.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
                block = Some(tag.to_string());
                continue;
            }
            let words = tokens(line);
            match words.first().map(String::as_str) {
                Some("dev-node") => config.dev_node = words.get(1).cloned().unwrap_or_default(),
                Some("setenv") => config.setenv.extend(words.get(1).map(|k| (k.clone(), words.get(2).cloned().unwrap_or_default()))),
                Some("management") => config.management = words.get(1).cloned().unwrap_or_default(),
                Some("auth-user-pass") => config.login = true,
                _ => {}
            }
        }
        config
    }

    enum Poll {
        Line(Vec<String>),
        Idle,
        Over,
    }

    struct Management {
        stream: UnixStream,
        lines: mpsc::Receiver<String>,
    }

    static SIGNAL_LOGGED: AtomicBool = AtomicBool::new(false);
    static STUBBORN: AtomicBool = AtomicBool::new(false);

    fn log_signal(signal: i32) {
        SIGNAL_LOGGED.store(true, Ordering::SeqCst);
        let name = match signal {
            libc::SIGHUP => "SIGHUP",
            libc::SIGINT => "SIGINT",
            _ => "SIGTERM",
        };
        log_line(format!("signal pid={} {name}", std::process::id()));
    }

    impl Management {
        fn say(&mut self, text: &str) {
            let _ = self.stream.write_all(format!("{text}\n").as_bytes());
        }

        fn poll(&mut self) -> Poll {
            let signal = SIGNAL.load(Ordering::SeqCst);
            if signal != 0 {
                log_signal(signal);
                return Poll::Over;
            }
            match self.lines.recv_timeout(Duration::from_millis(20)) {
                Ok(line) => {
                    let words = tokens(&line);
                    match words.first().map(String::as_str) {
                        Some("signal") if STUBBORN.load(Ordering::SeqCst) => {
                            self.say("SUCCESS: signal SIGTERM thrown");
                            Poll::Idle
                        }
                        Some("signal") => {
                            log_line(format!("signal pid={} {}", std::process::id(), words.get(1).map_or("", String::as_str)));
                            self.say("SUCCESS: signal SIGTERM thrown");
                            Poll::Over
                        }
                        Some("state") => {
                            self.say("SUCCESS: real-time state notification set to ON");
                            Poll::Idle
                        }
                        _ => Poll::Line(words),
                    }
                }
                Err(RecvTimeoutError::Timeout) => Poll::Idle,
                Err(RecvTimeoutError::Disconnected) if STUBBORN.load(Ordering::SeqCst) => {
                    std::thread::sleep(Duration::from_millis(20));
                    Poll::Idle
                }
                Err(RecvTimeoutError::Disconnected) => Poll::Over,
            }
        }

        fn credentials(&mut self) -> Option<(String, String)> {
            let (mut user, mut password) = (None, None);
            while user.is_none() || password.is_none() {
                match self.poll() {
                    Poll::Line(words) => {
                        let value = words.get(2).cloned().unwrap_or_default();
                        match words.first().map(String::as_str) {
                            Some("username") => {
                                self.say("SUCCESS: 'Auth' username entered, but not yet verified");
                                user = Some(value);
                            }
                            Some("password") => {
                                self.say("SUCCESS: 'Auth' password entered, but not yet verified");
                                password = Some(value);
                            }
                            _ => {}
                        }
                    }
                    Poll::Idle => {}
                    Poll::Over => return None,
                }
            }
            user.zip(password)
        }
    }

    fn b64(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    }

    fn login_dialogue(management: &mut Management, has: &dyn Fn(&str) -> bool) -> Option<bool> {
        let concat = has("sc-concat");
        let sc = has("sc") || concat;
        management.say(&format!(">PASSWORD:Need 'Auth' username/password{}", if sc { format!(" SC:{},Bitte Code eingeben", if concat { 3 } else { 1 }) } else { String::new() }));
        let (user, password) = management.credentials()?;
        let mut accepted = !has("wrongpw") && user == USER_NAME;
        if concat {
            accepted &= password == format!("{PASSWORD_TEXT}{CODE}");
        } else if sc {
            accepted &= password == format!("SCRV1:{}:{}", b64(PASSWORD_TEXT), b64(CODE));
        } else if has("crv1") {
            accepted &= password == PASSWORD_TEXT;
            if accepted {
                management.say(">PASSWORD:Verification Failed: 'Auth' ['CRV1:R,E:state42:c3R1ZGVudA==:Code aus der App']");
                management.say(">PASSWORD:Need 'Auth' username/password");
                let (user, password) = management.credentials()?;
                accepted = user == USER_NAME && password == format!("CRV1::state42::{CODE}");
            }
        } else {
            accepted &= password == PASSWORD_TEXT;
        }
        log_line(format!("auth accepted={accepted}"));
        if !accepted {
            management.say(">PASSWORD:Verification Failed: 'Auth'");
            management.say(">FATAL:Auth failed");
        }
        Some(accepted)
    }

    fn crtext_dialogue(management: &mut Management) -> Option<bool> {
        management.say(">STATE:1700000000,AUTH_PENDING,,,,,,");
        management.say(">INFOMSG:CR_TEXT:R,E:Bitte Code eingeben");
        loop {
            match management.poll() {
                Poll::Line(words) if words.first().map(String::as_str) == Some("cr-response") => {
                    let given = words.get(1).and_then(|w| base64::engine::general_purpose::STANDARD.decode(w).ok()).and_then(|b| String::from_utf8(b).ok());
                    let accepted = given.as_deref() == Some(CODE);
                    log_line(format!("cr accepted={accepted}"));
                    return Some(accepted);
                }
                Poll::Line(_) | Poll::Idle => {}
                Poll::Over => return None,
            }
        }
    }

    fn say_and_wait(management: &mut Management, text: &str) {
        management.say(text);
        while !matches!(management.poll(), Poll::Over) {}
    }

    /// Behaves like OpenVPN 2.7 for the command lines Schrumbi uses: the file arrives on standard input, the packets go to the program named by `dev-node`.
    pub fn fake_openvpn(args: Vec<String>) -> i32 {
        let scenario: Vec<String> = std::env::var("SCHRUMBI_FAKE_SCENARIO").unwrap_or_default().split(',').map(|s| s.trim().to_string()).collect();
        let has = |name: &str| scenario.iter().any(|s| s == name);
        if args.iter().any(|a| a == "--version") {
            log_line(format!("run phase=0 pid={} argv={}", std::process::id(), args.join(" ")));
            let mut out = output();
            let _ = out.write_all(OPENVPN_VERSION_TEXT.as_bytes());
            let _ = out.flush();
            return 0;
        }
        log_line(format!("run phase=2 pid={} argv={}", std::process::id(), args.join(" ")));
        let source = args.iter().position(|a| a == "--config").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
        let mut text = String::new();
        let read = if source == "stdin" { io::stdin().read_to_string(&mut text).is_ok() } else { std::fs::read_to_string(&source).map(|t| text = t).is_ok() };
        log_line(format!("config stdin={}", source == "stdin"));
        if !read {
            return 1;
        }
        let config = parse_config(&text);
        if has("leak") {
            prompt(&format!("Options error: unrecognized option near {} (password {PASSWORD_TEXT})\n", config.key_line));
            return 1;
        }
        let (Some(tun), Ok(stream)) = (std::env::var_os("SCHRUMBI_FAKE_TUN"), UnixStream::connect(&config.management)) else { return 1 };
        let Ok(reader) = stream.try_clone() else { return 1 };
        let (to, lines) = mpsc::channel();
        std::thread::spawn(move || {
            let mut input = io::BufReader::new(reader);
            while let Some(line) = read_line(&mut input) {
                if to.send(line).is_err() {
                    break;
                }
            }
        });
        STUBBORN.store(has("stubborn"), Ordering::SeqCst);
        let handler = if has("stubborn") { libc::SIG_IGN } else { caught as *const () as libc::sighandler_t };
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
            unsafe {
                libc::signal(signal, handler);
            }
        }
        let mut management = Management { stream, lines };
        management.say(">INFO:OpenVPN Management Interface Version 5 -- type 'help' for more info");
        management.say(">HOLD:Waiting for hold release:0");
        loop {
            match management.poll() {
                Poll::Line(words) if words.first().map(String::as_str) == Some("hold") && words.get(1).map(String::as_str) == Some("release") => {
                    management.say("SUCCESS: hold release succeeded");
                    break;
                }
                Poll::Line(_) | Poll::Idle => {}
                Poll::Over => return 0,
            }
        }
        if config.login {
            match login_dialogue(&mut management, &has) {
                Some(true) => {}
                Some(false) => {
                    while !matches!(management.poll(), Poll::Over) {}
                    return 1;
                }
                None => return 0,
            }
        }
        if has("fatal-after-auth") {
            say_and_wait(&mut management, ">FATAL:Tunnel kaputt");
            return 1;
        }
        if has("webauth") {
            say_and_wait(&mut management, ">INFOMSG:WEB_AUTH::https://sso.beispiel.example/x");
            return 1;
        }
        if has("crtext") {
            match crtext_dialogue(&mut management) {
                Some(true) => {}
                Some(false) => {
                    say_and_wait(&mut management, ">FATAL:Auth failed");
                    return 1;
                }
                None => return 0,
            }
        }
        let program = config.dev_node.strip_prefix("unix:").unwrap_or_default().to_string();
        let Ok((mine, theirs)) = UnixDatagram::pair() else { return 1 };
        let Ok(tun_stream) = UnixStream::connect(tun) else { return 1 };
        use std::os::fd::AsRawFd;
        let inherited = theirs.as_raw_fd();
        let stdout_fd = std::env::var("SCHRUMBI_FAKE_STDOUT_FD").ok().and_then(|v| v.parse::<i32>().ok());
        let mut command = Command::new(&program);
        command
            .env("TUNTAP_SOCKET_FD", inherited.to_string())
            .env("TUNTAP_DEV_TYPE", "tun")
            .env("TUNTAP_MTU", "1400")
            .env("daemon_pid", std::process::id().to_string())
            .env("ifconfig_local", "10.77.0.2")
            .env("ifconfig_netmask", "255.255.255.0")
            .env("foreign_option_1", "dhcp-option DNS 10.77.0.1")
            .envs(config.setenv.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        unsafe {
            command.pre_exec(move || {
                libc::fcntl(inherited, libc::F_SETFD, 0);
                if let Some(fd) = stdout_fd {
                    libc::close(fd);
                }
                Ok(())
            });
        }
        let Ok(mut child) = command.spawn() else { return 1 };
        drop(theirs);
        log_line(format!("tun pid={}", child.id()));
        management.say(">STATE:1700000000,CONNECTED,SUCCESS,10.77.0.2,127.0.0.1,1194,,");
        let pump = std::thread::spawn(move || bridge::run(mine, tun_stream, Guard::None));
        let connected = Instant::now();
        let mut reauth = has("reauth");
        while matches!(management.poll(), Poll::Line(_) | Poll::Idle) {
            if reauth && connected.elapsed() >= Duration::from_millis(800) {
                reauth = false;
                management.say(">PASSWORD:Need 'Auth' username/password");
            }
            if pump.is_finished() || matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
        }
        let signal = SIGNAL.load(Ordering::SeqCst);
        if signal != 0 && !SIGNAL_LOGGED.load(Ordering::SeqCst) {
            log_signal(signal);
        }
        if let Ok(id) = i32::try_from(child.id()) {
            unsafe {
                libc::kill(id, libc::SIGINT);
            }
        }
        let _ = child.wait();
        0
    }
}
