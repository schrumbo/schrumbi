//! Moodle through an installed OpenConnect: it signs in once, then carries a tunnel only while Moodle traffic needs it.
//! Phase one gets a cookie, phase two runs the tunnel with Schrumbi's own executable as its packet script.
//! Name, password and cookie never appear on a command line.
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use regex::Regex;

use super::bridge::{self, Door};
use super::external::{self, Found};
use super::relay::Start;
use super::stack::{self, Problem, Shared, Stack};
use super::Gateway;
use crate::core::moodle::scrub_all;

const SETTLE: Duration = Duration::from_millis(250);
const TICK: Duration = Duration::from_millis(25);
const SILENT: Duration = Duration::from_secs(45);
const BRIDGE: Duration = Duration::from_secs(30);
const KEPT_LINES: usize = 20;
const UNKNOWN: Duration = Duration::from_secs(2);
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// What OpenConnect asks of the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Several groups to sign in to; the answer is one of `choices`.
    Group { label: String, choices: Vec<String> },
    /// A code, for example from an authenticator app.
    Code { label: String },
    /// The server's certificate is not known; `pin` is what to trust, `changed` when another one was trusted before.
    Trust { pin: String, changed: bool },
}

/// Why signing in did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    WrongPassword,
    VendorOnly,
    NoGateway,
    Other(String),
}

/// What a login does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Ask(Ask),
    Failed(Fail),
    Done(Cookie),
}

/// The signed-in session that phase two continues with. It never shows up in a debug print.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    pub cookie: String,
    pub host: String,
    pub connect_url: String,
    pub fingerprint: String,
    pub resolve: String,
    pub needed_code: bool,
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cookie").field("host", &self.host).field("connect_url", &self.connect_url).field("fingerprint", &self.fingerprint).field("resolve", &self.resolve).field("needed_code", &self.needed_code).field("cookie", &"•••").finish()
    }
}

static COOKIES: Mutex<Option<HashMap<String, Cookie>>> = Mutex::new(None);
static PENDING: Mutex<Vec<(Gateway, Ask)>> = Mutex::new(Vec::new());
static BLOCKED: Mutex<Vec<(Gateway, Problem)>> = Mutex::new(Vec::new());
static STARTS: Mutex<Vec<(Gateway, Start)>> = Mutex::new(Vec::new());
static RETRIES: Mutex<Vec<(Gateway, Instant)>> = Mutex::new(Vec::new());

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn get(server: &str) -> Option<Cookie> {
    locked(&COOKIES).as_ref().and_then(|c| c.get(server).cloned())
}

pub(crate) fn put(server: &str, cookie: Cookie) {
    locked(&COOKIES).get_or_insert_with(HashMap::new).insert(server.to_string(), cookie);
}

pub(crate) fn forget(server: &str) {
    if let Some(c) = locked(&COOKIES).as_mut() {
        c.remove(server);
    }
}

/// What the university asked for that only the person can answer, when a silent start ran into it.
pub fn pending(gateway: &Gateway) -> Option<Ask> {
    locked(&PENDING).iter().find(|(k, _)| k == gateway).map(|(_, ask)| ask.clone())
}

fn answered(gateway: &Gateway) {
    locked(&PENDING).retain(|(k, _)| k != gateway);
}

fn asked(gateway: &Gateway, ask: Ask) {
    answered(gateway);
    locked(&PENDING).push((gateway.clone(), ask));
}

/// Keeps a cookie from an interactive login, so the next start goes straight to the tunnel.
pub fn remember(gateway: &Gateway, cookie: Cookie) {
    put(&gateway.server, cookie);
    answered(gateway);
    locked(&BLOCKED).retain(|(g, _)| g != gateway);
    locked(&RETRIES).retain(|(g, _)| g != gateway);
}

/// The access was saved again: what stopped a silent start may be tried once more.
pub(crate) fn saved(gateway: &Gateway) {
    locked(&BLOCKED).retain(|(g, _)| g != gateway);
    locked(&RETRIES).retain(|(g, _)| g != gateway);
    answered(gateway);
}

fn retry_later(gateway: &Gateway) {
    let mut retries = locked(&RETRIES);
    retries.retain(|(g, at)| g != gateway && at.elapsed() < RETRY_AFTER);
    retries.push((gateway.clone(), Instant::now()));
}

fn retry_waits(gateway: &Gateway) -> bool {
    let mut retries = locked(&RETRIES);
    retries.retain(|(_, at)| at.elapsed() < RETRY_AFTER);
    retries.iter().any(|(g, _)| g == gateway)
}

/// Where the program is looked for and which script the tunnel gets; tests replace both.
#[derive(Clone, Default)]
pub(crate) struct Env {
    pub program: Option<PathBuf>,
    pub bridge_exe: Option<PathBuf>,
}

impl Env {
    fn find(&self) -> Found {
        match &self.program {
            Some(path) => external::probe(path),
            None => external::openconnect(),
        }
    }
}

#[cfg(test)]
static TEST_ENVS: Mutex<Vec<(String, Env)>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn use_in_tests(server: &str, env: Env) {
    locked(&TEST_ENVS).push((server.to_string(), env));
}

fn env_for(gateway: &Gateway) -> Env {
    #[cfg(test)]
    if let Some((_, env)) = locked(&TEST_ENVS).iter().rev().find(|(s, _)| *s == gateway.server) {
        return env.clone();
    }
    let _ = gateway;
    Env::default()
}

pub(super) fn signal_group(child: &Child, signal: i32) {
    if let Some(pid) = i32::try_from(child.id()).ok().filter(|p| *p > 1) {
        unsafe {
            libc::kill(-pid, signal);
        }
    }
}

pub(super) fn stop(child: &mut Child, signal: i32, wait: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    signal_group(child, signal);
    reap(child, wait);
}

/// Waits up to `wait` for the program to end, then kills its group; always collects it.
pub(super) fn reap(child: &mut Child, wait: Duration) {
    let until = Instant::now() + wait;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    signal_group(child, libc::SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
}

enum Piece {
    Out(Vec<u8>),
    Err(Vec<u8>),
    Closed,
}

fn reader(mut stream: impl Read + Send + 'static, wrap: fn(Vec<u8>) -> Piece, to: mpsc::Sender<Piece>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 || to.send(wrap(buf.get(..n).unwrap_or_default().to_vec())).is_err() {
                break;
            }
        }
        let _ = to.send(Piece::Closed);
    });
}

fn base(program: &Path, gateway: &Gateway) -> Command {
    let mut command = Command::new(program);
    command.arg(format!("--protocol={}", gateway.protocol.cli())).env("LC_ALL", "C").env("LANGUAGE", "C").process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

/// One sign-in with OpenConnect, answered step by step; dropping it ends the program.
pub struct Login {
    child: Child,
    stdin: Option<ChildStdin>,
    pieces: Receiver<Piece>,
    out: Vec<u8>,
    err: Vec<u8>,
    open: u8,
    user: String,
    password: String,
    asked_user: bool,
    asked_code: bool,
    answered: usize,
    seen: (usize, Instant),
    done: bool,
}

impl Login {
    /// Starts OpenConnect at `program` for `gateway`; refuses where a driven instance or a test must not connect.
    pub fn spawn(program: &Path, gateway: &Gateway) -> io::Result<Login> {
        if stack::fenced(&gateway.host()) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "fenced"));
        }
        let mut command = base(program, gateway);
        command.args(["--authenticate", "--non-inter", "--passwd-on-stdin", "--no-external-auth"]);
        if !gateway.pin.is_empty() {
            command.args(["--servercert", gateway.pin.as_str()]);
        }
        if !gateway.group.is_empty() {
            command.args(["--authgroup", gateway.group.as_str()]);
        }
        command.arg("--").arg(&gateway.server);
        let mut child = command.spawn()?;
        let (to, pieces) = mpsc::channel();
        if let Some(s) = child.stdout.take() {
            reader(s, Piece::Out, to.clone());
        }
        if let Some(s) = child.stderr.take() {
            reader(s, Piece::Err, to);
        }
        let mut stdin = child.stdin.take();
        let first = format!("{}\n", gateway.password.replace(['\n', '\r'], ""));
        if stdin.as_mut().is_some_and(|s| s.write_all(first.as_bytes()).and_then(|()| s.flush()).is_err()) {
            stdin = None;
        }
        Ok(Login { child, stdin, pieces, out: Vec::new(), err: Vec::new(), open: 2, user: gateway.user.clone(), password: gateway.password.clone(), asked_user: false, asked_code: false, answered: 0, seen: (0, Instant::now()), done: false })
    }

    /// Answers the last question: a code, or one of the offered groups.
    pub fn answer(&mut self, text: &str) {
        self.write_line(text);
    }

    fn write_line(&mut self, text: &str) {
        let line = format!("{}\n", text.replace(['\n', '\r'], ""));
        if let Some(stdin) = self.stdin.as_mut()
            && stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err()
        {
            self.stdin = None;
        }
        self.answered = self.err.len();
        self.seen = (self.err.len(), Instant::now());
    }

    fn take(&mut self, piece: Piece) {
        match piece {
            Piece::Out(b) => self.out.extend(b),
            Piece::Err(b) => self.err.extend(b),
            Piece::Closed => self.open = self.open.saturating_sub(1),
        }
    }

    fn tail(&self) -> (String, usize) {
        let start = self.err.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1).max(self.answered);
        (String::from_utf8_lossy(self.err.get(start..).unwrap_or_default()).trim().to_string(), start)
    }

    fn failed_before(&self, start: usize) -> bool {
        let text = String::from_utf8_lossy(self.err.get(self.answered.min(start)..start).unwrap_or_default()).to_lowercase();
        ["fail", "error", "invalid", "incorrect", "denied", "wrong", "unauthori", "rejected"].iter().any(|w| text.contains(w))
    }

    fn code_ask(&mut self, prompt: &str) -> Step {
        self.asked_code = true;
        Step::Ask(Ask::Code { label: prompt.trim_end_matches(':').trim().to_string() })
    }

    fn end(&mut self, step: Step) -> Step {
        self.done = true;
        stop(&mut self.child, libc::SIGTERM, Duration::from_secs(1));
        step
    }

    fn classify_prompt(&mut self, prompt: &str, start: usize) -> Option<Step> {
        static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*?)\s*\[(.+\|.+)\]:\s*$").expect("group pattern"));
        static USER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)user|name|login|benutzer").expect("user pattern"));
        static PASSWORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)pass|kennwort").expect("password pattern"));
        if let Some(c) = GROUP.captures(prompt) {
            let label = c.get(1).map_or("", |m| m.as_str()).to_string();
            let choices = c.get(2).map_or("", |m| m.as_str()).split('|').map(|s| s.trim().to_string()).collect();
            return Some(Step::Ask(Ask::Group { label, choices }));
        }
        let refused = self.failed_before(start);
        if USER.is_match(prompt) {
            if self.asked_user {
                return Some(if refused { self.end(Step::Failed(Fail::WrongPassword)) } else { self.code_ask(prompt) });
            }
            self.asked_user = true;
            let user = self.user.clone();
            self.write_line(&user);
            return None;
        }
        if PASSWORD.is_match(prompt) && refused {
            return Some(self.end(Step::Failed(Fail::WrongPassword)));
        }
        Some(self.code_ask(prompt))
    }

    /// Waits until OpenConnect asks something, ends or `within` has passed. Questions about the name are answered from the saved one.
    pub fn next(&mut self, within: Duration) -> Step {
        if self.done {
            return Step::Failed(Fail::Other(String::new()));
        }
        let until = Instant::now() + within;
        loop {
            match self.pieces.recv_timeout(TICK) {
                Ok(piece) => self.take(piece),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(TICK),
            }
            while let Ok(piece) = self.pieces.try_recv() {
                self.take(piece);
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                self.drain();
                self.done = true;
                return self.finish(status);
            }
            if self.err.len() != self.seen.0 {
                self.seen = (self.err.len(), Instant::now());
            }
            let elapsed = self.seen.1.elapsed();
            if elapsed >= SETTLE {
                let (tail, start) = self.tail();
                if tail.ends_with(':')
                    && let Some(step) = self.classify_prompt(&tail, start)
                {
                    return step;
                }
                if elapsed >= UNKNOWN && !tail.is_empty() && !tail.ends_with(':') {
                    return self.code_ask(&tail);
                }
            }
            if Instant::now() >= until {
                return self.end(Step::Failed(Fail::Other(super::too_slow_text())));
            }
        }
    }

    fn drain(&mut self) {
        let until = Instant::now() + Duration::from_secs(1);
        while self.open > 0 && Instant::now() < until {
            match self.pieces.recv_timeout(TICK) {
                Ok(piece) => self.take(piece),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn finish(&self, status: ExitStatus) -> Step {
        let out = String::from_utf8_lossy(&self.out);
        let err = String::from_utf8_lossy(&self.err);
        if status.success()
            && out.contains("COOKIE=")
            && let Some(mut cookie) = parse_cookie(&out)
        {
            cookie.needed_code = self.asked_code;
            return Step::Done(cookie);
        }
        classify(&err, std::slice::from_ref(&self.password), &status.to_string())
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        stop(&mut self.child, libc::SIGTERM, Duration::from_secs(1));
    }
}

fn classify(err: &str, secrets: &[String], fallback: &str) -> Step {
    static CHANGED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"None of the \d+ fingerprint\(s\) specified via --servercert match server's certificate: (pin-sha256:\S+)").expect("changed pattern"));
    if let Some(c) = CHANGED.captures(err) {
        return Step::Ask(Ask::Trust { pin: c.get(1).map_or("", |m| m.as_str()).to_string(), changed: true });
    }
    if let Some(pin) = err.split_whitespace().skip_while(|w| *w != "--servercert").nth(1).filter(|p| p.starts_with("pin-sha256:")) {
        return Step::Ask(Ask::Trust { pin: pin.to_string(), changed: false });
    }
    if ["Cisco Secure Desktop", "CSD", "No SSO handler", "SAML"].iter().any(|w| err.contains(w)) {
        return Step::Failed(Fail::VendorOnly);
    }
    if err.contains("Login failed") {
        return Step::Failed(Fail::WrongPassword);
    }
    if ["getaddrinfo", "Failed to connect", "Failed to open HTTPS connection", "Failed to resolve"].iter().any(|w| err.contains(w)) {
        return Step::Failed(Fail::NoGateway);
    }
    let last = err.lines().rev().map(str::trim).find(|l| !l.is_empty()).map_or_else(|| fallback.to_string(), str::to_string);
    Step::Failed(Fail::Other(scrub_all(&last, secrets)))
}

fn unquote(value: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = value.trim().chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

pub(super) fn parse_cookie(out: &str) -> Option<Cookie> {
    let mut fields: HashMap<&str, String> = HashMap::new();
    for line in out.lines() {
        if let Some((key, value)) = line.split_once('=')
            && matches!(key.trim(), "COOKIE" | "HOST" | "CONNECT_URL" | "FINGERPRINT" | "RESOLVE")
        {
            fields.insert(key.trim(), unquote(value));
        }
    }
    let mut take = |k: &str| fields.remove(k).unwrap_or_default();
    let cookie = Cookie { cookie: take("COOKIE"), host: take("HOST"), connect_url: take("CONNECT_URL"), fingerprint: take("FINGERPRINT"), resolve: take("RESOLVE"), needed_code: false };
    (!cookie.cookie.is_empty() && !cookie.connect_url.is_empty()).then_some(cookie)
}

/// Starts a login for `gateway` with the saved name and password; `io::Error` when OpenConnect is missing or this instance may not connect.
pub fn login(gateway: &Gateway) -> io::Result<Login> {
    match env_for(gateway).find() {
        Found::Ready { path, .. } => Login::spawn(&path, gateway),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, super::program_missing_text("OpenConnect"))),
    }
}

fn set_problem(shared: &Shared, problem: Problem) -> io::Error {
    shared.lock().unwrap_or_else(PoisonError::into_inner).problem = Some(problem);
    io::Error::other(format!("{problem:?}"))
}

fn silent_step(program: &Path, gateway: &Gateway) -> Step {
    match Login::spawn(program, gateway) {
        Ok(mut login) => login.next(SILENT),
        Err(e) => Step::Failed(Fail::Other(e.to_string())),
    }
}

fn problem_of(step: Step, gateway: &Gateway) -> Result<Cookie, Problem> {
    let problem = match step {
        Step::Done(cookie) => return Ok(cookie),
        Step::Ask(ask @ (Ask::Code { .. } | Ask::Group { .. })) => {
            asked(gateway, ask);
            Problem::NeedsYou
        }
        Step::Ask(ask @ Ask::Trust { .. }) => {
            asked(gateway, ask);
            Problem::NeedsTrust
        }
        Step::Failed(Fail::WrongPassword) => Problem::WrongPassword,
        Step::Failed(Fail::VendorOnly) => Problem::VendorOnly,
        Step::Failed(Fail::NoGateway) => {
            retry_later(gateway);
            return Err(Problem::NoGateway);
        }
        Step::Failed(Fail::Other(_)) => Problem::NoGateway,
    };
    let mut blocked = locked(&BLOCKED);
    if !blocked.iter().any(|(g, _)| g == gateway) {
        blocked.push((gateway.clone(), problem));
    }
    Err(problem)
}

async fn sign_in(program: &Path, gateway: &Gateway) -> Result<Cookie, Problem> {
    if let Some((_, problem)) = locked(&BLOCKED).iter().find(|(g, _)| g == gateway) {
        return Err(*problem);
    }
    if retry_waits(gateway) {
        return Err(Problem::NoGateway);
    }
    let (program, owned) = (program.to_path_buf(), gateway.clone());
    let step = tokio::task::spawn_blocking(move || silent_step(&program, &owned)).await.unwrap_or(Step::Failed(Fail::NoGateway));
    problem_of(step, gateway)
}

pub(super) struct Session {
    child: Option<Child>,
    _stdin: Option<ChildStdin>,
    server: String,
    needed_code: bool,
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.needed_code {
            forget(&self.server);
        }
        let Some(mut child) = self.child.take() else { return };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        signal_group(&child, if self.needed_code { libc::SIGHUP } else { libc::SIGINT });
        let _ = std::thread::Builder::new().name("moodle-reap".into()).spawn(move || reap(&mut child, Duration::from_secs(2)));
    }
}

impl Session {
    #[cfg(test)]
    pub(super) fn exited(&mut self, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if self.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_)))) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

pub(super) fn keep_lines(stream: impl Read + Send + 'static, lines: Arc<Mutex<VecDeque<String>>>) {
    std::thread::spawn(move || {
        let mut pending = Vec::new();
        let mut stream = stream;
        let mut buf = [0u8; 4096];
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            pending.extend_from_slice(buf.get(..n).unwrap_or_default());
            while let Some(i) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=i).collect();
                let mut kept = locked(&lines);
                if kept.len() == KEPT_LINES {
                    kept.pop_front();
                }
                kept.push_back(String::from_utf8_lossy(&line).trim().to_string());
            }
            pending.truncate(8192);
        }
    });
}

pub(super) fn spawn_tunnel(program: &Path, gateway: &Gateway, cookie: &Cookie, door: &Door) -> io::Result<Session> {
    let mut command = base(program, gateway);
    command.args(["--non-inter", "--cookie-on-stdin"]);
    if !cookie.fingerprint.is_empty() {
        command.args(["--servercert", cookie.fingerprint.as_str()]);
    }
    if !cookie.resolve.is_empty() {
        command.args(["--resolve", cookie.resolve.as_str()]);
    }
    command.args(["--script-tun", "--script", "exec \"$SCHRUMBI_BRIDGE_EXE\"", "--reconnect-timeout", "30", "--"]).arg(&cookie.connect_url);
    command.envs(door.env());
    let mut child = command.spawn()?;
    let lines = Arc::new(Mutex::new(VecDeque::new()));
    if let Some(s) = child.stdout.take() {
        keep_lines(s, lines.clone());
    }
    if let Some(s) = child.stderr.take() {
        keep_lines(s, lines.clone());
    }
    let mut stdin = child.stdin.take();
    let first = format!("{}\n", cookie.cookie);
    let written = stdin.as_mut().map_or(Ok(()), |s| s.write_all(first.as_bytes()).and_then(|()| s.flush()));
    let tunnel = Session { child: Some(child), _stdin: stdin, server: gateway.server.clone(), needed_code: cookie.needed_code, lines };
    written.map(|()| tunnel)
}

enum Came {
    Up(tokio::net::UnixStream, bridge::Hello),
    Rejected,
    Failed,
}

async fn wait_for_bridge(door: &Door, tunnel: &mut Session) -> Came {
    let accept = door.accept(BRIDGE);
    tokio::pin!(accept);
    loop {
        tokio::select! {
            got = &mut accept => return match got {
                Ok((stream, hello)) => Came::Up(stream, hello),
                Err(_) => Came::Failed,
            },
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if let Some(status) = tunnel.child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                    return if status.code() == Some(2) { Came::Rejected } else { Came::Failed };
                }
            }
        }
    }
}

fn why_failed(tunnel: &Session, gateway: &Gateway, cookie: &Cookie) -> Problem {
    let text = locked(&tunnel.lines).iter().cloned().collect::<Vec<_>>().join("\n");
    let secrets = [gateway.password.clone(), cookie.cookie.clone()];
    let scrubbed = scrub_all(&text, &secrets);
    match classify(&scrubbed, &secrets, "") {
        Step::Ask(Ask::Trust { .. }) => Problem::NeedsTrust,
        Step::Failed(Fail::VendorOnly) => Problem::VendorOnly,
        _ => Problem::NoGateway,
    }
}

async fn bring_up(gateway: Gateway, env: Env, shared: Shared) -> io::Result<Stack> {
    if stack::fenced(&gateway.host()) {
        return Err(set_problem(&shared, Problem::NoGateway));
    }
    let find = env.clone();
    let Ok(Found::Ready { path: program, .. }) = tokio::task::spawn_blocking(move || find.find()).await else {
        return Err(set_problem(&shared, Problem::ProgramMissing));
    };
    let mut renewed = false;
    loop {
        let cookie = match get(&gateway.server) {
            Some(cookie) => cookie,
            None => {
                let cookie = sign_in(&program, &gateway).await.map_err(|p| set_problem(&shared, p))?;
                put(&gateway.server, cookie.clone());
                cookie
            }
        };
        let door = Door::open_with(env.bridge_exe.as_deref())?;
        let mut tunnel = spawn_tunnel(&program, &gateway, &cookie, &door).map_err(|_| set_problem(&shared, Problem::NoGateway))?;
        match wait_for_bridge(&door, &mut tunnel).await {
            Came::Up(stream, hello) => {
                let Some((addresses, dns, mtu)) = hello.link() else { return Err(set_problem(&shared, Problem::NoGateway)) };
                let mut stack = Stack::packets(stream, &addresses, &dns, mtu, shared.clone());
                stack.keep(Box::new(tunnel));
                shared.lock().unwrap_or_else(PoisonError::into_inner).problem = None;
                answered(&gateway);
                return Ok(stack);
            }
            Came::Rejected if !renewed => {
                renewed = true;
                forget(&gateway.server);
            }
            Came::Rejected => {
                forget(&gateway.server);
                return Err(set_problem(&shared, Problem::NoGateway));
            }
            Came::Failed => {
                let problem = why_failed(&tunnel, &gateway, &cookie);
                return Err(set_problem(&shared, problem));
            }
        }
    }
}

fn start_with(gateway: Gateway, env: Env) -> Start {
    Arc::new(move |shared| {
        let (gateway, env) = (gateway.clone(), env.clone());
        Box::pin(bring_up(gateway, env, shared))
    })
}

/// The way to start the tunnel for `gateway`; the same one for the same gateway, so asking again does not restart a running tunnel.
pub(crate) fn start(gateway: Gateway) -> Start {
    let mut starts = locked(&STARTS);
    if let Some((_, start)) = starts.iter().find(|(g, _)| *g == gateway) {
        return start.clone();
    }
    let env = env_for(&gateway);
    let start = start_with(gateway.clone(), env);
    if starts.len() >= 16 {
        starts.remove(0);
    }
    starts.push((gateway, start.clone()));
    start
}
