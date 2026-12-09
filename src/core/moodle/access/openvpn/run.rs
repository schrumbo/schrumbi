//! The OpenVPN process: started with the filtered file on its standard input, spoken to over a private management socket,
//! ended by Schrumbi only; it carries Moodle traffic and nothing else.
use std::collections::VecDeque;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;

use super::super::bridge::{self, Door, EXE_VAR, SOCKET_VAR, TOKEN_VAR};
use super::super::external::{self, Found};
use super::super::openconnect::{Ask, Fail, keep_lines, stop};
use super::super::relay::Start;
use super::super::stack::{self, Problem, Shared, Stack};
use super::super::OpenVpn;
use super::{Runtime, assembled, needs_login, outer_hosts, passwords, quote};
use crate::core::moodle::scrub_all;

const TICK: Duration = Duration::from_millis(25);
const CONNECT: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(60);
const BRIDGE: Duration = Duration::from_secs(60);
const KEPT_FOR: Duration = Duration::from_secs(120);
const LINE_LIMIT: u64 = 64 * 1024;
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// What a login does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Ask(Ask),
    Failed(Fail),
    /// OpenVPN is connected; the running session can be given to `adopt`.
    Done,
}

static PENDING: Mutex<Vec<(OpenVpn, Ask)>> = Mutex::new(Vec::new());
static BLOCKED: Mutex<Vec<(OpenVpn, Problem)>> = Mutex::new(Vec::new());
static STARTS: Mutex<Vec<(OpenVpn, Start)>> = Mutex::new(Vec::new());
static KEPT: Mutex<Vec<(u64, OpenVpn, Session)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
static RETRIES: Mutex<Vec<(OpenVpn, Instant)>> = Mutex::new(Vec::new());

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the university asked for that only the person can answer, when a silent start ran into it.
pub fn pending(vpn: &OpenVpn) -> Option<Ask> {
    locked(&PENDING).iter().find(|(k, _)| k == vpn).map(|(_, ask)| ask.clone())
}

fn answered(vpn: &OpenVpn) {
    locked(&PENDING).retain(|(k, _)| k != vpn);
}

fn asked(vpn: &OpenVpn, ask: Ask) {
    answered(vpn);
    locked(&PENDING).push((vpn.clone(), ask));
}

/// The access was saved again: what stopped a silent start may be tried once more.
pub(crate) fn saved(vpn: &OpenVpn) {
    locked(&BLOCKED).retain(|(v, _)| v != vpn);
    locked(&RETRIES).retain(|(v, _)| v != vpn);
    answered(vpn);
}

fn retry_later(vpn: &OpenVpn) {
    let mut retries = locked(&RETRIES);
    retries.retain(|(v, at)| v != vpn && at.elapsed() < RETRY_AFTER);
    retries.push((vpn.clone(), Instant::now()));
}

fn retry_waits(vpn: &OpenVpn) -> bool {
    let mut retries = locked(&RETRIES);
    retries.retain(|(_, at)| at.elapsed() < RETRY_AFTER);
    retries.iter().any(|(v, _)| v == vpn)
}

/// Keeps a connected session from an interactive login for two minutes, so the next start uses it instead of asking for a code again.
pub fn adopt(vpn: &OpenVpn, session: Session) {
    if !session.connected {
        return;
    }
    saved(vpn);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let old = {
        let mut kept = locked(&KEPT);
        let (old, mut rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *kept).into_iter().partition(|(_, v, _)| v == vpn);
        rest.push((id, vpn.clone(), session));
        *kept = rest;
        old
    };
    drop(old);
    std::thread::spawn(move || {
        std::thread::sleep(KEPT_FOR);
        let gone: Vec<_> = {
            let mut kept = locked(&KEPT);
            let (gone, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *kept).into_iter().partition(|(i, _, _)| *i == id);
            *kept = rest;
            gone
        };
        drop(gone);
    });
}

fn take_kept(vpn: &OpenVpn) -> Option<Session> {
    let mut kept = locked(&KEPT);
    let at = kept.iter().position(|(_, v, _)| v == vpn)?;
    let (_, _, mut session) = kept.remove(at);
    drop(kept);
    session.alive().then_some(session)
}

/// Where the program is looked for and which program gets the packets; tests replace both.
#[derive(Clone, Default)]
pub(crate) struct Env {
    pub program: Option<PathBuf>,
    pub bridge_exe: Option<PathBuf>,
}

impl Env {
    fn find(&self) -> Found {
        match &self.program {
            Some(path) => external::probe_openvpn(path),
            None => external::openvpn(),
        }
    }
}

#[cfg(test)]
static TEST_ENVS: Mutex<Vec<(String, Env)>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn use_in_tests(name: &str, env: Env) {
    locked(&TEST_ENVS).push((name.to_string(), env));
}

fn env_for(vpn: &OpenVpn) -> Env {
    #[cfg(test)]
    if let Some((_, env)) = locked(&TEST_ENVS).iter().rev().find(|(n, _)| *n == vpn.name) {
        return env.clone();
    }
    let _ = vpn;
    Env::default()
}

enum Event {
    Line(String),
    Closed,
}

fn read_management(stream: UnixStream, to: mpsc::Sender<Event>, running: Arc<AtomicBool>, mut writer: UnixStream) {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stream);
        let mut buf = Vec::new();
        let mut listening = true;
        let mut ended = false;
        loop {
            buf.clear();
            match (&mut reader).take(LINE_LIMIT).read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
                    if running.load(Ordering::SeqCst) {
                        if !ended && text.starts_with(">PASSWORD:Need 'Auth'") {
                            ended = true;
                            let _ = writer.write_all(b"signal SIGTERM\n").and_then(|()| writer.flush());
                        }
                    } else if listening && to.send(Event::Line(text)).is_err() {
                        listening = false;
                    }
                }
            }
        }
        let _ = to.send(Event::Closed);
    });
}

/// The OpenVPN program with its management connection. Dropping it ends the program and removes its private folder.
struct Process {
    child: Option<Child>,
    writer: Option<UnixStream>,
    dir: PathBuf,
    lines: Arc<Mutex<VecDeque<String>>>,
    running: Arc<AtomicBool>,
}

impl Process {
    fn send(&mut self, line: &str) {
        if let Some(writer) = self.writer.as_mut()
            && writer.write_all(format!("{line}\n").as_bytes()).and_then(|()| writer.flush()).is_err()
        {
            self.writer = None;
        }
    }

    fn exited(&mut self) -> bool {
        self.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_))))
    }

    /// Asks the program to end and removes its folder; the program is still to be waited for.
    fn release(&mut self) -> Option<Child> {
        if let Some(writer) = self.writer.take() {
            let mut out = &writer;
            let _ = out.write_all(b"signal SIGTERM\n").and_then(|()| out.flush());
            let _ = writer.shutdown(std::net::Shutdown::Both);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        self.child.take()
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.release() {
            wait_for_end(&mut child);
        }
    }

    fn last_line(&self) -> String {
        locked(&self.lines).iter().rev().find(|l| !l.is_empty()).cloned().unwrap_or_default()
    }
}

fn wait_for_end(child: &mut Child) {
    let until = Instant::now() + Duration::from_secs(2);
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    stop(child, libc::SIGKILL, Duration::from_millis(500));
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(mut child) = self.release() {
            let _ = std::thread::Builder::new().name("moodle-reap".into()).spawn(move || wait_for_end(&mut child));
        }
    }
}

struct Challenge {
    state: String,
    user: String,
}

/// One start of OpenVPN, answered step by step; dropping it ends the program.
pub struct Session {
    process: Process,
    door: Door,
    listener: Option<UnixListener>,
    events: Option<Receiver<Event>>,
    started: Instant,
    user: String,
    password: String,
    hidden: Vec<String>,
    auth_open: bool,
    static_label: Option<String>,
    static_concat: bool,
    cr_open: bool,
    challenge: Option<Challenge>,
    code: Option<String>,
    sent: u32,
    key_sent: bool,
    queued: Option<Step>,
    connected: bool,
    done: bool,
}

fn b64(text: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
}

fn quoted(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix('\'')?.split_once('\'')
}

fn env_value(env: &[(String, String)], name: &str) -> String {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default()
}

impl Session {
    fn spawn(vpn: &OpenVpn, program: &Path, bridge_exe: Option<&Path>) -> io::Result<Session> {
        if outer_hosts(&vpn.config).iter().any(|h| stack::fenced(h)) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "fenced"));
        }
        let door = Door::open_with(bridge_exe)?;
        let env = door.env();
        let (exe, socket, token) = (env_value(&env, EXE_VAR), env_value(&env, SOCKET_VAR), env_value(&env, TOKEN_VAR));
        if exe.is_empty() || socket.is_empty() {
            return Err(io::Error::other("no packet program"));
        }
        let dir = std::env::temp_dir().join(format!("sv-{}", uuid::Uuid::new_v4().simple().to_string().chars().take(12).collect::<String>()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        match Session::start(vpn, program, door, dir.clone(), &exe, &socket, &token) {
            Ok(session) => Ok(session),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    fn start(vpn: &OpenVpn, program: &Path, door: Door, dir: PathBuf, exe: &str, socket: &str, token: &str) -> io::Result<Session> {
        let path = dir.join("m.sock");
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let management = path.to_str().ok_or_else(|| io::Error::other("bad folder name"))?;
        let runtime = Runtime { bridge_exe: exe, bridge_socket: socket, token, management, login: needs_login(&vpn.config), passwords: passwords(&vpn.config) };
        let text = assembled(&vpn.config, &runtime).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unreadable file"))?;
        let mut command = Command::new(program);
        command.args(["--config", "stdin"]).env("LC_ALL", "C").env("LANGUAGE", "C").current_dir(&dir).process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(s) = child.stdout.take() {
            keep_lines(s, lines.clone());
        }
        if let Some(s) = child.stderr.take() {
            keep_lines(s, lines.clone());
        }
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                let _ = stdin.write_all(text.as_bytes());
            });
        }
        let mut hidden = vpn.secrets();
        hidden.push(token.to_string());
        let process = Process { child: Some(child), writer: None, dir, lines, running: Arc::new(AtomicBool::new(false)) };
        Ok(Session {
            process,
            door,
            listener: Some(listener),
            events: None,
            started: Instant::now(),
            user: vpn.user.clone(),
            password: vpn.password.clone(),
            hidden,
            auth_open: false,
            static_label: None,
            static_concat: false,
            cr_open: false,
            challenge: None,
            code: None,
            sent: 0,
            key_sent: false,
            queued: None,
            connected: false,
            done: false,
        })
    }

    fn alive(&mut self) -> bool {
        !self.done && !self.process.exited()
    }

    fn end(&mut self, step: Step) -> Step {
        self.done = true;
        self.process.terminate();
        step
    }

    fn scrubbed(&self, text: &str) -> String {
        scrub_all(text, &self.hidden)
    }

    /// Tries to take the management connection; a step when it cannot come about.
    fn connect(&mut self) -> Option<Step> {
        let accepted = self.listener.as_ref()?.accept();
        match accepted {
            Ok((stream, _)) => {
                let ready = stream.set_nonblocking(false).and_then(|()| Ok((stream.try_clone()?, stream.try_clone()?)));
                let Ok((reader, signaller)) = ready else { return Some(self.end(Step::Failed(Fail::NoGateway))) };
                let (to, events) = mpsc::channel();
                read_management(reader, to, self.process.running.clone(), signaller);
                self.process.writer = Some(stream);
                self.events = Some(events);
                self.listener = None;
                None
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if self.process.exited() {
                    Some(self.finished())
                } else if self.started.elapsed() >= CONNECT {
                    Some(self.end(Step::Failed(Fail::NoGateway)))
                } else {
                    None
                }
            }
            Err(_) => Some(self.end(Step::Failed(Fail::NoGateway))),
        }
    }

    /// The step for a program that ended without being connected.
    fn finished(&mut self) -> Step {
        self.done = true;
        self.process.terminate();
        std::thread::sleep(Duration::from_millis(150));
        let text = locked(&self.process.lines).iter().cloned().collect::<Vec<_>>().join("\n").to_lowercase();
        if text.contains("auth_failed") {
            return Step::Failed(Fail::WrongPassword);
        }
        if ["cannot resolve", "tls error", "connection refused", "network is unreachable", "no route to host"].iter().any(|w| text.contains(w)) {
            return Step::Failed(Fail::NoGateway);
        }
        let last = self.scrubbed(&self.process.last_line());
        Step::Failed(Fail::Other(if last.is_empty() { super::super::no_way_text() } else { last }))
    }

    /// Waits until OpenVPN asks something, is connected, ends or `within` has passed. Name and password come from what was saved.
    pub fn next(&mut self, within: Duration) -> Step {
        if let Some(step) = self.queued.take() {
            return step;
        }
        if self.connected {
            return Step::Done;
        }
        if self.done {
            return Step::Failed(Fail::Other(String::new()));
        }
        let until = Instant::now() + within;
        loop {
            let got = match self.events.as_ref() {
                None => {
                    if let Some(step) = self.connect() {
                        return step;
                    }
                    if self.events.is_none() {
                        std::thread::sleep(TICK);
                    }
                    Err(RecvTimeoutError::Timeout)
                }
                Some(events) => events.recv_timeout(TICK),
            };
            match got {
                Ok(Event::Line(line)) => {
                    if let Some(step) = self.handle(&line) {
                        return step;
                    }
                }
                Ok(Event::Closed) | Err(RecvTimeoutError::Disconnected) => return self.finished(),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.connected {
                return Step::Done;
            }
            if Instant::now() >= until {
                return self.end(Step::Failed(Fail::Other(super::super::too_slow_text())));
            }
        }
    }

    /// Answers the last question: the code from an authenticator app.
    pub fn answer(&mut self, text: &str) {
        let code = text.replace(['\n', '\r'], "");
        self.hidden.push(code.clone());
        if self.cr_open {
            self.cr_open = false;
            self.hidden.push(b64(&code));
            let line = format!("cr-response {}", b64(&code));
            self.process.send(&line);
            return;
        }
        self.code = Some(code);
        if let Some(step) = self.credentials() {
            self.queued = Some(step);
        }
    }

    fn handle(&mut self, line: &str) -> Option<Step> {
        let (kind, body) = line.strip_prefix('>')?.split_once(':')?;
        match kind {
            "HOLD" => {
                self.process.send("hold release");
                self.process.send("state on");
                None
            }
            "PASSWORD" => self.password_line(body),
            "STATE" => {
                if body.split(',').nth(1) == Some("CONNECTED") {
                    self.connected = true;
                    return Some(Step::Done);
                }
                None
            }
            "INFOMSG" => self.info(body),
            "FATAL" => {
                let text = self.scrubbed(body);
                Some(self.end(Step::Failed(Fail::Other(text))))
            }
            "NEED-OK" | "NEED-STR" => Some(self.end(Step::Failed(Fail::Other(super::super::system_wide_text())))),
            _ => None,
        }
    }

    fn info(&mut self, body: &str) -> Option<Step> {
        if let Some(rest) = body.strip_prefix("CR_TEXT:") {
            let label = self.scrubbed(rest.split_once(':').map_or(rest, |(_, text)| text).trim());
            self.cr_open = true;
            return Some(Step::Ask(Ask::Code { label }));
        }
        if body.starts_with("WEB_AUTH:") || body.starts_with("OPEN_URL:") {
            return Some(self.end(Step::Failed(Fail::VendorOnly)));
        }
        None
    }

    fn password_line(&mut self, body: &str) -> Option<Step> {
        if let Some(rest) = body.strip_prefix("Verification Failed: ") {
            return self.rejected(rest);
        }
        self.requested(body.strip_prefix("Need ")?)
    }

    fn rejected(&mut self, rest: &str) -> Option<Step> {
        let (kind, tail) = quoted(rest)?;
        let reason = tail.trim().strip_prefix("['").and_then(|r| r.strip_suffix("']"));
        if kind == "Auth"
            && let Some(parts) = reason.and_then(|r| r.strip_prefix("CRV1:"))
        {
            let mut fields = parts.splitn(4, ':');
            let (_, state, user, label) = (fields.next(), fields.next(), fields.next(), fields.next());
            if let (Some(state), Some(user), Some(label)) = (state, user, label)
                && !state.is_empty()
            {
                let user = base64::engine::general_purpose::STANDARD.decode(user).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
                self.hidden.push(state.to_string());
                self.challenge = Some(Challenge { state: state.to_string(), user });
                self.code = None;
                return Some(Step::Ask(Ask::Code { label: label.trim().to_string() }));
            }
        }
        Some(self.end(Step::Failed(Fail::WrongPassword)))
    }

    fn requested(&mut self, rest: &str) -> Option<Step> {
        let (kind, tail) = quoted(rest)?;
        match kind {
            "Auth" => {
                self.auth_open = true;
                let challenge = tail.split_once(" SC:").map(|(_, sc)| sc.split_once(',').map_or(("0", sc), |(flag, text)| (flag, text)));
                self.static_concat = challenge.is_some_and(|(flag, _)| flag.trim().parse::<u8>().is_ok_and(|f| f & 2 != 0));
                self.static_label = challenge.map(|(_, text)| text.trim().to_string());
                if self.static_label.is_some() && self.code.is_none() {
                    let label = self.static_label.clone().unwrap_or_default();
                    return Some(Step::Ask(Ask::Code { label }));
                }
                self.credentials()
            }
            "Private Key" => {
                if self.key_sent {
                    return Some(self.end(Step::Failed(Fail::WrongPassword)));
                }
                self.key_sent = true;
                let line = format!("password \"Private Key\" {}", quote(&self.password));
                self.process.send(&line);
                None
            }
            _ => Some(self.end(Step::Failed(Fail::Other(super::super::system_wide_text())))),
        }
    }

    /// Sends name and password once OpenVPN asked and everything it needs is known.
    fn credentials(&mut self) -> Option<Step> {
        if !self.auth_open {
            return None;
        }
        let user = if self.user.is_empty() { self.challenge.as_ref().map(|c| c.user.clone()).unwrap_or_default() } else { self.user.clone() };
        if user.is_empty() {
            return Some(self.end(Step::Failed(Fail::WrongPassword)));
        }
        let password = if self.static_label.is_some() {
            let code = self.code.take()?;
            if self.static_concat { format!("{}{code}", self.password) } else { format!("SCRV1:{}:{}", b64(&self.password), b64(&code)) }
        } else if let Some(challenge) = &self.challenge {
            format!("CRV1::{}::{}", challenge.state, self.code.take()?)
        } else if self.sent > 0 {
            return Some(self.end(Step::Failed(Fail::WrongPassword)));
        } else {
            self.password.clone()
        };
        self.challenge = None;
        self.auth_open = false;
        self.sent += 1;
        let (name, secret) = (format!("username \"Auth\" {}", quote(&user)), format!("password \"Auth\" {}", quote(&password)));
        self.process.send(&name);
        self.process.send(&secret);
        None
    }

    fn into_parts(self) -> (Process, Door) {
        self.process.running.store(true, Ordering::SeqCst);
        (self.process, self.door)
    }

    #[cfg(test)]
    pub(crate) fn door(&self) -> &Door {
        &self.door
    }

    #[cfg(test)]
    pub(crate) fn exited(&mut self, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if self.process.exited() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

/// Starts OpenVPN for `vpn` with the saved name and password, to be answered step by step; `io::Error` when OpenVPN is missing or this instance may not connect.
pub fn login(vpn: &OpenVpn) -> io::Result<Session> {
    let env = env_for(vpn);
    match env.find() {
        Found::Ready { path, .. } => Session::spawn(vpn, &path, env.bridge_exe.as_deref()),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, super::super::program_missing_text("OpenVPN"))),
    }
}

fn set_problem(shared: &Shared, problem: Problem) -> io::Error {
    shared.lock().unwrap_or_else(PoisonError::into_inner).problem = Some(problem);
    io::Error::other(format!("{problem:?}"))
}

fn silent(vpn: &OpenVpn, program: &Path, bridge_exe: Option<&Path>) -> Result<Session, Problem> {
    if retry_waits(vpn) {
        return Err(Problem::NoGateway);
    }
    let Ok(mut session) = Session::spawn(vpn, program, bridge_exe) else { return Err(Problem::NoGateway) };
    let step = session.next(SILENT);
    let sent = session.sent > 0;
    let problem = match step {
        Step::Done => return Ok(session),
        Step::Ask(ask) => {
            asked(vpn, ask);
            Problem::NeedsYou
        }
        Step::Failed(Fail::WrongPassword) => Problem::WrongPassword,
        Step::Failed(Fail::VendorOnly) => Problem::VendorOnly,
        Step::Failed(Fail::NoGateway | Fail::Other(_)) if sent => Problem::NoGateway,
        Step::Failed(_) => {
            retry_later(vpn);
            return Err(Problem::NoGateway);
        }
    };
    let mut blocked = locked(&BLOCKED);
    if !blocked.iter().any(|(v, _)| v == vpn) {
        blocked.push((vpn.clone(), problem));
    }
    Err(problem)
}

async fn wait_for_bridge(door: &Door, process: &mut Process) -> Option<(tokio::net::UnixStream, bridge::Hello)> {
    let accept = door.accept(BRIDGE);
    tokio::pin!(accept);
    loop {
        tokio::select! {
            got = &mut accept => return got.ok(),
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if process.exited() {
                    return None;
                }
            }
        }
    }
}

async fn bring_up(vpn: OpenVpn, env: Env, shared: Shared) -> io::Result<Stack> {
    if outer_hosts(&vpn.config).iter().any(|h| stack::fenced(h)) {
        return Err(set_problem(&shared, Problem::NoGateway));
    }
    let find = env.clone();
    let Ok(Found::Ready { path: program, .. }) = tokio::task::spawn_blocking(move || find.find()).await else {
        return Err(set_problem(&shared, Problem::ProgramMissing));
    };
    let session = match take_kept(&vpn) {
        Some(session) => session,
        None => {
            if let Some((_, problem)) = locked(&BLOCKED).iter().find(|(v, _)| *v == vpn) {
                return Err(set_problem(&shared, *problem));
            }
            let (owned, bridge_exe) = (vpn.clone(), env.bridge_exe.clone());
            let made = tokio::task::spawn_blocking(move || silent(&owned, &program, bridge_exe.as_deref())).await.unwrap_or(Err(Problem::NoGateway));
            made.map_err(|p| set_problem(&shared, p))?
        }
    };
    let (mut process, door) = session.into_parts();
    let Some((stream, hello)) = wait_for_bridge(&door, &mut process).await else {
        return Err(set_problem(&shared, Problem::NoGateway));
    };
    let Some((addresses, dns, mtu)) = hello.link() else { return Err(set_problem(&shared, Problem::NoGateway)) };
    let mut stack = Stack::packets(stream, &addresses, &dns, mtu, shared.clone());
    stack.keep(Box::new(process));
    shared.lock().unwrap_or_else(PoisonError::into_inner).problem = None;
    answered(&vpn);
    Ok(stack)
}

fn start_with(vpn: OpenVpn, env: Env) -> Start {
    Arc::new(move |shared| {
        let (vpn, env) = (vpn.clone(), env.clone());
        Box::pin(bring_up(vpn, env, shared))
    })
}

/// The way to start the tunnel for `vpn`; the same one for the same file, so asking again does not restart a running tunnel.
pub(crate) fn start(vpn: OpenVpn) -> Start {
    let mut starts = locked(&STARTS);
    if let Some((_, start)) = starts.iter().find(|(v, _)| *v == vpn) {
        return start.clone();
    }
    let env = env_for(&vpn);
    let start = start_with(vpn.clone(), env);
    if starts.len() >= 16 {
        starts.remove(0);
    }
    starts.push((vpn, start.clone()));
    start
}
