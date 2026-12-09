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
const INTERNAL_IP: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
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
}

impl Default for Spec {
    fn default() -> Self {
        Self { courses: 3, files: 12, blocked: false, no_enrol: false, short: false, vpn_only: false, big: 0 }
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
    std::thread::Builder::new().name("moodle-mock".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (spec, base) = (spec.clone(), base.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &spec, &base);
            });
        }
    })?;
    let network = if only_routed { Some(network(local)?) } else { None };
    if let (Some(n), Some(dir)) = (&network, super::super::drive::dir()) {
        let _ = std::fs::write(dir.join("uni-netz.conf"), &n.wireguard);
        let _ = std::fs::write(dir.join("uni-proxy.txt"), format!("{}\n{}\n", n.socks, n.http));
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
    let outside = spec.vpn_only && !stream.peer_addr().is_ok_and(|a| routed(a.port()));
    let (status, kind, bytes) = if outside { ("403 Forbidden", "text/html", b"<html>Nur aus dem Uni-Netz</html>".to_vec()) } else { route(&method, path, &params, spec, base) };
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
