//! The local door to the university network: a SOCKS5 server on 127.0.0.1 with a random port and a password only this process knows.
//! The port stays for the whole run and costs nothing while unused; the network behind it starts on the first connection
//! and stops after a quiet minute.
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{Notify, mpsc, oneshot};

use super::socks::{self, reply};
use super::stack::{Cmd, Shared, Stack, pump};
use super::wireguard::WireGuard;

/// How long the network stays up without traffic.
pub const IDLE: Duration = Duration::from_secs(60);

/// Builds a fresh stack for a tunnel that something else carries; called again whenever the network restarts.
pub type Start = Arc<dyn Fn(Shared) -> Pin<Box<dyn Future<Output = std::io::Result<Stack>> + Send>> + Send + Sync>;

/// What carries the network behind the door.
#[derive(Clone)]
pub enum Tunnel {
    WireGuard(Arc<WireGuard>),
    #[cfg_attr(not(test), allow(dead_code))]
    Start(Start),
}

fn same(a: Option<&Tunnel>, b: Option<&Tunnel>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Tunnel::WireGuard(a)), Some(Tunnel::WireGuard(b))) => a == b,
        (Some(Tunnel::Start(a)), Some(Tunnel::Start(b))) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

struct Running {
    streams: mpsc::UnboundedSender<std::net::TcpStream>,
    stop: Arc<Notify>,
}

#[derive(Default)]
struct State {
    config: Option<Tunnel>,
    running: Option<Running>,
    idle: Option<Duration>,
}

/// The door; one per process.
pub struct Relay {
    address: SocketAddr,
    user: String,
    password: String,
    state: Arc<Mutex<State>>,
    pub health: Shared,
}

static RELAY: OnceLock<Option<Relay>> = OnceLock::new();
static TRIAL: OnceLock<Option<Relay>> = OnceLock::new();

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Relay {
    /// The door of this process, opened on first use; `None` when no local port could be had.
    pub fn get() -> Option<&'static Relay> {
        RELAY.get_or_init(|| Relay::open(None).ok()).as_ref()
    }

    /// A second door for trying an access before it is saved, so the saved one keeps working meanwhile.
    pub fn trial() -> Option<&'static Relay> {
        TRIAL.get_or_init(|| Relay::open(Some(Duration::from_secs(10))).ok()).as_ref()
    }

    /// A separate door, for tests; `idle` replaces the quiet minute.
    pub fn open(idle: Option<Duration>) -> std::io::Result<Relay> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State { idle, ..State::default() }));
        let health = Shared::default();
        let password = uuid::Uuid::new_v4().simple().to_string();
        let relay = Relay { address, user: "schrumbi".into(), password: password.clone(), state: state.clone(), health: health.clone() };
        let user = relay.user.clone();
        std::thread::Builder::new().name("moodle-access".into()).spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => dispatch(&state, &health, &user, &password, stream),
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        })?;
        Ok(relay)
    }

    /// What ureq is told to use: name and password ride along, names are resolved inside the network.
    pub fn proxy_url(&self) -> String {
        format!("socks5h://{}:{}@{}", self.user, self.password, self.address)
    }

    pub fn password(&self) -> &str {
        &self.password
    }

    /// Uses `config` from the next connection on; a running network with another config stops.
    pub fn set(&self, config: Option<WireGuard>) {
        self.set_tunnel(config.map(|c| Tunnel::WireGuard(Arc::new(c))));
    }

    /// Uses `tunnel` from the next connection on; a running network with another tunnel stops, and a different `Start` always counts as another.
    pub fn set_tunnel(&self, tunnel: Option<Tunnel>) {
        let mut state = lock(&self.state);
        if same(state.config.as_ref(), tunnel.as_ref()) {
            return;
        }
        state.config = tunnel;
        if let Some(r) = state.running.take() {
            r.stop.notify_one();
        }
        let mut h = self.health.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        h.problem = None;
        h.handshake = None;
    }

    /// Whether the network is up right now.
    #[cfg(test)]
    pub fn running(&self) -> bool {
        lock(&self.state).running.is_some()
    }
}

fn release(s: &mut State, stop: &Arc<Notify>) {
    if s.running.as_ref().is_some_and(|r| Arc::ptr_eq(&r.stop, stop)) {
        s.running = None;
    }
}

fn dispatch(state: &Arc<Mutex<State>>, health: &Shared, user: &str, password: &str, stream: std::net::TcpStream) {
    let mut s = lock(state);
    let Some(config) = s.config.clone() else { return };
    let stream = match &s.running {
        Some(r) => match r.streams.send(stream) {
            Ok(()) => return,
            Err(e) => e.0,
        },
        None => stream,
    };
    let (tx, rx) = mpsc::unbounded_channel();
    let stop = Arc::new(Notify::new());
    let _ = tx.send(stream);
    let idle = s.idle.unwrap_or(IDLE);
    s.running = Some(Running { streams: tx, stop: stop.clone() });
    let (state, health, auth) = (state.clone(), health.clone(), Arc::new((user.to_string(), password.to_string())));
    let spawned = std::thread::Builder::new().name("moodle-network".into()).spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(serve(config, rx, stop, idle, health, auth, state));
    });
    if spawned.is_err() {
        s.running = None;
    }
}

async fn serve(config: Tunnel, mut streams: mpsc::UnboundedReceiver<std::net::TcpStream>, stop: Arc<Notify>, idle: Duration, health: Shared, auth: Arc<(String, String)>, state: Arc<Mutex<State>>) {
    let mut tasks = tokio::task::JoinSet::new();
    let mut waiting: Vec<std::net::TcpStream> = Vec::new();
    loop {
        let (cmds, cmd_rx) = mpsc::unbounded_channel::<Cmd>();
        let finished = Arc::new(Notify::new());
        let built = match &config {
            Tunnel::WireGuard(wg) => Stack::client(wg, health.clone()).await,
            Tunnel::Start(start) => start(health.clone()).await,
        };
        let up = match built {
            Ok(stack) => {
                let done = finished.clone();
                tokio::spawn(async move {
                    stack.run(cmd_rx, Some(idle)).await;
                    done.notify_one();
                });
                true
            }
            Err(_) => {
                drop(cmd_rx);
                false
            }
        };
        for stream in waiting.drain(..) {
            tasks.spawn(client(stream, cmds.clone(), auth.clone()));
        }
        if up {
            loop {
                tokio::select! {
                    got = streams.recv() => match got {
                        Some(stream) if cmds.is_closed() => {
                            waiting.push(stream);
                            break;
                        }
                        Some(stream) => {
                            tasks.spawn(client(stream, cmds.clone(), auth.clone()));
                        }
                        None => return,
                    },
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                    _ = finished.notified() => break,
                    _ = stop.notified() => return,
                }
            }
        }
        drop(cmds);
        loop {
            tokio::select! {
                next = tasks.join_next() => if next.is_none() { break },
                _ = stop.notified() => return,
            }
        }
        let mut s = lock(&state);
        if waiting.is_empty() && streams.is_empty() {
            release(&mut s, &stop);
            return;
        }
        drop(s);
        while let Ok(stream) = streams.try_recv() {
            waiting.push(stream);
        }
    }
}

async fn client(stream: std::net::TcpStream, cmds: mpsc::UnboundedSender<Cmd>, auth: Arc<(String, String)>) {
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let Ok(mut stream) = tokio::net::TcpStream::from_std(stream) else { return };
    let _ = stream.set_nodelay(true);
    let Ok(Ok(target)) = tokio::time::timeout(Duration::from_secs(10), socks::accept(&mut stream, Some((&auth.0, &auth.1)))).await else { return };
    let (tx, rx) = oneshot::channel();
    if cmds.send(Cmd::Dial(target, tx)).is_err() {
        let _ = socks::send_reply(&mut stream, reply::NETWORK).await;
        return;
    }
    match rx.await {
        Ok(Ok(lane)) => {
            if socks::send_reply(&mut stream, reply::OK).await.is_ok() {
                pump(stream, lane).await;
            }
        }
        Ok(Err(code)) => {
            let _ = socks::send_reply(&mut stream, code).await;
        }
        Err(_) => {
            let _ = socks::send_reply(&mut stream, reply::FAILURE).await;
        }
    }
}
