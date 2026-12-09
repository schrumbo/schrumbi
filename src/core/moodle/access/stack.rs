//! A small TCP/IP stack in user space on top of a WireGuard link: no network device, no admin rights, no change to the system.
//! One task owns the stack; connections reach it through channels and wake it with a `Notify`.
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::socket::{dns, tcp, udp};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Notify, mpsc, oneshot};

use super::socks::{Target, reply};
use super::wireguard::{WireGuard, key_bytes};

const TICK: Duration = Duration::from_millis(250);
const CHUNK: usize = 64 * 1024;
const RX_BUFFER: usize = 1 << 20;
const TX_BUFFER: usize = 256 * 1024;
const LANES: usize = 8;
const DIAL: Duration = Duration::from_secs(9);
const HANDSHAKE: Duration = Duration::from_secs(8);
const SLEPT: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_secs(15);

/// Why a connection through the university network did not come about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The university's server never answered.
    NoHandshake,
    /// The name is unknown inside the university network.
    UnknownName,
    /// Inside the network nothing answered at that address.
    NoAnswer,
    /// The server address in the file could not be found.
    NoServer,
    /// The program that carried the tunnel has ended.
    LinkGone,
    /// The helper program, OpenConnect or OpenVPN, is not installed or too old.
    ProgramMissing,
    /// The university asks for a code or a choice that only the person can give.
    NeedsYou,
    /// The server's certificate is not known yet.
    NeedsTrust,
    /// The university refused the name or password.
    WrongPassword,
    /// The university only lets its own VPN program sign in.
    VendorOnly,
    /// The VPN server did not answer.
    NoGateway,
}

/// What the stack knows about its link, for the card and for error texts.
#[derive(Debug, Default, Clone)]
pub struct Health {
    pub handshake: Option<Instant>,
    pub problem: Option<Problem>,
    pub bytes: u64,
}

pub type Shared = Arc<Mutex<Health>>;

/// Whether this computer has no way out at all; asks the system for a route and sends nothing.
pub fn offline() -> bool {
    std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))).is_err()
}

fn health(shared: &Shared, f: impl FnOnce(&mut Health)) {
    f(&mut shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
}

/// One end of a connection carried by the stack; bytes go in through `tx` and come out of `rx`.
pub struct Lane {
    pub tx: mpsc::Sender<Vec<u8>>,
    pub rx: mpsc::Receiver<Vec<u8>>,
    pub wake: Arc<Notify>,
}

fn lane_pair(wake: &Arc<Notify>) -> (Lane, Conn) {
    let (up_tx, up_rx) = mpsc::channel(LANES);
    let (down_tx, down_rx) = mpsc::channel(LANES);
    (Lane { tx: up_tx, rx: down_rx, wake: wake.clone() }, Conn { from: up_rx, to: Some(down_tx), pending: Vec::new(), sent: 0, closed: false })
}

/// Copies between a local TCP connection and a lane until both sides are done.
pub async fn pump(stream: TcpStream, lane: Lane) {
    let Lane { tx, mut rx, wake } = lane;
    let (mut read, mut write) = stream.into_split();
    let up_wake = wake.clone();
    let up = async move {
        let mut buf = vec![0u8; CHUNK];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                    up_wake.notify_one();
                }
            }
        }
        drop(tx);
        up_wake.notify_one();
    };
    let down = async move {
        while let Some(chunk) = rx.recv().await {
            wake.notify_one();
            if write.write_all(&chunk).await.is_err() {
                break;
            }
        }
        drop(rx);
        wake.notify_one();
        let _ = write.shutdown().await;
    };
    tokio::join!(up, down);
}

struct Conn {
    from: mpsc::Receiver<Vec<u8>>,
    to: Option<mpsc::Sender<Vec<u8>>>,
    pending: Vec<u8>,
    sent: usize,
    closed: bool,
}

#[derive(Default)]
struct Pipe {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    mtu: usize,
}

struct RxToken(Vec<u8>);
struct TxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = vec![0u8; len];
        let out = f(&mut buf);
        self.0.push_back(buf);
        out
    }
}

impl Device for Pipe {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(RxToken, TxToken<'_>)> {
        let packet = self.rx.pop_front()?;
        Some((RxToken(packet), TxToken(&mut self.tx)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<TxToken<'_>> {
        Some(TxToken(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

/// The WireGuard side: encrypts what the stack sends and decrypts what arrives over UDP.
struct WgLink {
    tunn: Tunn,
    udp: UdpSocket,
    endpoint: Option<SocketAddr>,
    connected: bool,
    buf: Vec<u8>,
}

impl WgLink {
    fn send(&mut self, data: &[u8]) {
        let Some(to) = self.endpoint else { return };
        let _ = if self.connected { self.udp.try_send(data) } else { self.udp.try_send_to(data, to) };
    }

    fn outgoing(&mut self, packet: &[u8]) {
        let mut buf = std::mem::take(&mut self.buf);
        if let TunnResult::WriteToNetwork(out) = self.tunn.encapsulate(packet, &mut buf) {
            let out = out.to_vec();
            self.send(&out);
        }
        self.buf = buf;
    }

    fn incoming(&mut self, from: SocketAddr, datagram: &[u8], into: &mut VecDeque<Vec<u8>>) -> bool {
        let mut buf = std::mem::take(&mut self.buf);
        let mut data = datagram.to_vec();
        let mut shook = false;
        loop {
            match self.tunn.decapsulate(Some(from.ip()), &data, &mut buf) {
                TunnResult::WriteToNetwork(out) => {
                    let out = out.to_vec();
                    if !self.connected {
                        self.endpoint = Some(from);
                    }
                    self.send(&out);
                    shook = true;
                    data.clear();
                }
                TunnResult::WriteToTunnelV4(p, _) | TunnResult::WriteToTunnelV6(p, _) => {
                    if !self.connected {
                        self.endpoint = Some(from);
                    }
                    into.push_back(p.to_vec());
                    shook = true;
                    break;
                }
                TunnResult::Done | TunnResult::Err(_) => break,
            }
        }
        self.buf = buf;
        shook
    }

    fn tick(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        if let TunnResult::WriteToNetwork(out) = self.tunn.update_timers(&mut buf) {
            let out = out.to_vec();
            self.send(&out);
        }
        self.buf = buf;
    }
}

#[derive(Default)]
struct Heard {
    heard: bool,
    bytes: u64,
    closed: bool,
}

#[cfg(unix)]
const QUEUED: usize = 4 << 20;

/// Raw IP packets over a unix stream, each framed as a big-endian `u16` length and the packet.
#[cfg(unix)]
struct PacketLink {
    stream: tokio::net::UnixStream,
    out: VecDeque<u8>,
    inbuf: Vec<u8>,
    chunk: Vec<u8>,
    open: bool,
}

#[cfg(unix)]
impl PacketLink {
    fn new(stream: tokio::net::UnixStream) -> PacketLink {
        PacketLink { stream, out: VecDeque::new(), inbuf: Vec::new(), chunk: vec![0u8; CHUNK], open: true }
    }

    fn outgoing(&mut self, packet: &[u8]) {
        let Ok(len) = u16::try_from(packet.len()) else { return };
        if !self.open || packet.is_empty() || self.out.len() + packet.len() + 2 > QUEUED {
            return;
        }
        self.out.extend(len.to_be_bytes());
        self.out.extend(packet);
        self.flush();
    }

    fn flush(&mut self) {
        while !self.out.is_empty() {
            let (head, _) = self.out.as_slices();
            match self.stream.try_write(head) {
                Ok(0) => {
                    self.open = false;
                    break;
                }
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.open = false;
                    self.out.clear();
                    break;
                }
            }
        }
    }

    fn frames(&mut self, into: &mut VecDeque<Vec<u8>>) -> u64 {
        let (mut at, mut bytes) = (0, 0);
        while let Some(head) = self.inbuf.get(at..at + 2) {
            let len = u16::from_be_bytes([head[0], head[1]]) as usize;
            let Some(body) = self.inbuf.get(at + 2..at + 2 + len) else { break };
            if len > 0 {
                into.push_back(body.to_vec());
                bytes += len as u64;
            }
            at += 2 + len;
        }
        self.inbuf.drain(..at);
        bytes
    }

    async fn receive(&mut self, into: &mut VecDeque<Vec<u8>>) -> Heard {
        loop {
            if !self.open {
                return Heard { closed: true, ..Heard::default() };
            }
            let interest = if self.out.is_empty() { tokio::io::Interest::READABLE } else { tokio::io::Interest::READABLE | tokio::io::Interest::WRITABLE };
            let Ok(ready) = self.stream.ready(interest).await else {
                self.open = false;
                continue;
            };
            if ready.is_writable() {
                self.flush();
            }
            if !ready.is_readable() {
                continue;
            }
            let mut read = false;
            loop {
                match self.stream.try_read(&mut self.chunk) {
                    Ok(0) => {
                        self.open = false;
                        break;
                    }
                    Ok(n) => {
                        self.inbuf.extend_from_slice(&self.chunk[..n]);
                        read = true;
                        if n < self.chunk.len() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        self.open = false;
                        break;
                    }
                }
            }
            if read || !self.open {
                let bytes = self.frames(into);
                return Heard { heard: read, bytes, closed: !self.open };
            }
        }
    }
}

/// What carries the stack's packets: WireGuard over UDP, or raw packets from a program on this computer.
enum Link {
    WireGuard(Box<WgLink>),
    #[cfg(unix)]
    Packets(PacketLink),
}

impl Link {
    fn wireguard(&mut self) -> Option<&mut WgLink> {
        match self {
            Link::WireGuard(l) => Some(l),
            #[cfg(unix)]
            Link::Packets(_) => None,
        }
    }

    fn outgoing(&mut self, packet: &[u8]) {
        match self {
            Link::WireGuard(l) => l.outgoing(packet),
            #[cfg(unix)]
            Link::Packets(l) => l.outgoing(packet),
        }
    }

    fn tick(&mut self) {
        match self {
            Link::WireGuard(l) => l.tick(),
            #[cfg(unix)]
            Link::Packets(_) => {}
        }
    }

    fn handshaken(&self) -> bool {
        match self {
            Link::WireGuard(l) => l.tunn.time_since_last_handshake().is_some(),
            #[cfg(unix)]
            Link::Packets(l) => l.open,
        }
    }

    async fn receive(&mut self, buf: &mut [u8], into: &mut VecDeque<Vec<u8>>) -> Heard {
        match self {
            Link::WireGuard(l) => {
                let Ok((n, from)) = l.udp.recv_from(buf).await else { return Heard::default() };
                let mut bytes = if l.incoming(from, &buf[..n], into) { n as u64 } else { 0 };
                while let Ok((n, from)) = l.udp.try_recv_from(buf) {
                    if l.incoming(from, &buf[..n], into) {
                        bytes += n as u64;
                    }
                }
                Heard { heard: true, bytes, closed: false }
            }
            #[cfg(unix)]
            Link::Packets(l) => l.receive(into).await,
        }
    }
}

fn tunn(own: &str, peer: &str, preshared: Option<&str>, keepalive: Option<u16>) -> io::Result<Tunn> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad key");
    let own = x25519::StaticSecret::from(key_bytes(own).ok_or_else(bad)?);
    let peer = x25519::PublicKey::from(key_bytes(peer).ok_or_else(bad)?);
    let preshared = match preshared {
        Some(k) => Some(key_bytes(k).ok_or_else(bad)?),
        None => None,
    };
    Ok(Tunn::new(own, peer, preshared, keepalive, rand_index(), None))
}

fn rand_index() -> u32 {
    (uuid::Uuid::new_v4().as_u128() & 0x00ff_ffff) as u32
}

/// A request the stack serves.
pub enum Cmd {
    /// Open a connection to `target` inside the network; the answer is a lane or a SOCKS reply code.
    Dial(Target, oneshot::Sender<Result<Lane, u8>>),
}

/// What runs behind the server end of a test or mock network.
pub struct Serve {
    /// Port inside the network that accepts connections, and where they are passed on to on this computer.
    pub listen: u16,
    pub forward: SocketAddr,
    /// Names the network's own name server answers.
    pub names: HashMap<String, Ipv4Addr>,
    /// Called with the local port of every passed-on connection, before it carries data.
    pub routed: Arc<dyn Fn(u16) + Send + Sync>,
}

enum Stage {
    Resolving(dns::QueryHandle, u16),
    /// A network without a name server of its own: this computer's resolver is asked, as WireGuard does.
    Looking(oneshot::Receiver<Option<IpAddr>>, u16),
    Connecting(SocketHandle),
}

struct Dial {
    stage: Stage,
    reply: oneshot::Sender<Result<Lane, u8>>,
    deadline: Instant,
}

/// One running stack and its link.
pub struct Stack {
    keep: Vec<Box<dyn Send>>,
    iface: Interface,
    dev: Pipe,
    sockets: SocketSet<'static>,
    link: Link,
    conns: HashMap<SocketHandle, Conn>,
    dials: Vec<Dial>,
    dns: Option<SocketHandle>,
    listeners: Vec<SocketHandle>,
    names: Option<(SocketHandle, HashMap<String, Ipv4Addr>)>,
    serve: Option<Serve>,
    wake: Arc<Notify>,
    shared: Shared,
    next_port: u16,
    started: Instant,
    traffic: Instant,
    has_v4: bool,
    endpoint_name: String,
}

fn now_smol(started: Instant) -> smoltcp::time::Instant {
    smoltcp::time::Instant::from_micros(started.elapsed().as_micros() as i64)
}

fn ip(a: IpAddr) -> IpAddress {
    match a {
        IpAddr::V4(v) => IpAddress::Ipv4(v),
        IpAddr::V6(v) => IpAddress::Ipv6(v),
    }
}

fn std_ip(a: IpAddress) -> IpAddr {
    match a {
        IpAddress::Ipv4(v) => IpAddr::V4(v),
        IpAddress::Ipv6(v) => IpAddr::V6(v),
    }
}

/// Whether a connection to `host` must not leave this computer: driven instances and tests only reach loopback.
pub fn fenced(host: &str) -> bool {
    !crate::core::moodle::is_loopback(host) && !host.eq_ignore_ascii_case(crate::core::moodle::mock::GATEWAY_HOST) && (cfg!(test) || crate::core::drive::fenced("network", host))
}

#[cfg(test)]
static TEST_HOSTS: std::sync::Mutex<Vec<(String, IpAddr)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn know_in_tests(host: &str, address: IpAddr) {
    TEST_HOSTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((host.to_string(), address));
}

async fn look_up(host: &str, v4: bool) -> Option<IpAddr> {
    #[cfg(test)]
    if let Some((_, address)) = TEST_HOSTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|(h, _)| h == host) {
        return Some(*address);
    }
    if fenced(host) {
        return None;
    }
    tokio::net::lookup_host((host, 0)).await.ok()?.map(|a| a.ip()).find(|a| a.is_ipv4() == v4)
}

async fn resolve(endpoint: &str) -> io::Result<SocketAddr> {
    let host = endpoint.rsplit_once(':').map_or(endpoint, |(h, _)| h).trim_start_matches('[').trim_end_matches(']');
    if fenced(host) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "fenced"));
    }
    let mut found: Vec<SocketAddr> = tokio::net::lookup_host(endpoint).await?.collect();
    found.sort_by_key(|a| !a.is_ipv4());
    found.into_iter().next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address"))
}

async fn bind_for(to: SocketAddr) -> io::Result<UdpSocket> {
    let local: SocketAddr = if to.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (std::net::Ipv6Addr::UNSPECIFIED, 0).into() };
    let udp = UdpSocket::bind(local).await?;
    udp.connect(to).await?;
    Ok(udp)
}

impl Stack {
    fn build(link: Link, addresses: &[(IpAddr, u8)], dns_servers: &[IpAddr], mtu: usize, serve: Option<Serve>, shared: Shared) -> Stack {
        let mut dev = Pipe { mtu, ..Pipe::default() };
        let started = Instant::now();
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = uuid::Uuid::new_v4().as_u128() as u64;
        let mut iface = Interface::new(config, &mut dev, now_smol(started));
        let mut v4 = None;
        let mut v6 = None;
        for (a, bits) in addresses {
            match a {
                IpAddr::V4(x) if v4.is_none() => v4 = Some((*x, *bits)),
                IpAddr::V6(x) if v6.is_none() => v6 = Some((*x, *bits)),
                _ => {}
            }
        }
        iface.update_ip_addrs(|list| {
            if let Some((a, b)) = v4 {
                let _ = list.push(IpCidr::new(IpAddress::Ipv4(a), b));
            }
            if let Some((a, b)) = v6 {
                let _ = list.push(IpCidr::new(IpAddress::Ipv6(a), b));
            }
        });
        if let Some((a, _)) = v4 {
            let _ = iface.routes_mut().add_default_ipv4_route(a);
        }
        if let Some((a, _)) = v6 {
            let _ = iface.routes_mut().add_default_ipv6_route(a);
        }
        let mut sockets = SocketSet::new(Vec::new());
        let servers: Vec<IpAddress> = dns_servers.iter().copied().filter(|d| if d.is_ipv4() { v4.is_some() } else { v6.is_some() }).take(4).map(ip).collect();
        let dns = (!servers.is_empty()).then(|| sockets.add(dns::Socket::new(&servers, vec![])));
        let mut stack = Stack {
            keep: Vec::new(),
            iface,
            dev,
            sockets,
            link,
            conns: HashMap::new(),
            dials: Vec::new(),
            dns,
            listeners: Vec::new(),
            names: None,
            serve: None,
            wake: Arc::new(Notify::new()),
            shared,
            next_port: 49152 + (rand_index() % 16000) as u16,
            started,
            traffic: Instant::now(),
            has_v4: v4.is_some(),
            endpoint_name: String::new(),
        };
        if let Some(serve) = serve {
            let mut socket = udp::Socket::new(udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 16], vec![0; 16 * 1024]), udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 16], vec![0; 16 * 1024]));
            let _ = socket.bind(53);
            let handle = stack.sockets.add(socket);
            stack.names = Some((handle, serve.names.clone()));
            stack.serve = Some(serve);
            for _ in 0..4 {
                stack.add_listener();
            }
        }
        stack
    }

    /// The client end: connects to the university's server named in `config`.
    pub async fn client(config: &WireGuard, shared: Shared) -> io::Result<Stack> {
        let endpoint = match resolve(&config.endpoint).await {
            Ok(e) => e,
            Err(e) => {
                health(&shared, |h| h.problem = Some(Problem::NoServer));
                return Err(e);
            }
        };
        let udp = bind_for(endpoint).await?;
        let tunn = tunn(&config.private_key, &config.peer_key, config.preshared_key.as_deref(), config.keepalive)?;
        let link = Link::WireGuard(Box::new(WgLink { tunn, udp, endpoint: Some(endpoint), connected: true, buf: vec![0u8; 65_600] }));
        let mut stack = Stack::build(link, &config.addresses, &config.dns, config.mtu.unwrap_or(1420) as usize, None, shared);
        stack.endpoint_name = config.endpoint.clone();
        Ok(stack)
    }

    /// The server end of a test or mock network on 127.0.0.1: answers names and passes connections on.
    pub async fn server(own_key: &str, peer_key: &str, preshared: Option<&str>, address: (IpAddr, u8), serve: Serve) -> io::Result<(Stack, SocketAddr)> {
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let at = udp.local_addr()?;
        let link = Link::WireGuard(Box::new(WgLink { tunn: tunn(own_key, peer_key, preshared, None)?, udp, endpoint: None, connected: false, buf: vec![0u8; 65_600] }));
        Ok((Stack::build(link, &[address], &[], 1420, Some(serve), Shared::default()), at))
    }

    /// Hands over something that must live exactly as long as this stack, such as the program that carries its link; it is dropped before the link ends.
    #[cfg(unix)]
    pub fn keep(&mut self, thing: Box<dyn Send>) {
        self.keep.push(thing);
    }

    /// The client end on raw IP packets from a program on this computer, framed over `stream`.
    #[cfg(unix)]
    pub fn packets(stream: tokio::net::UnixStream, addresses: &[(IpAddr, u8)], dns: &[IpAddr], mtu: usize, shared: Shared) -> Stack {
        Stack::build(Link::Packets(PacketLink::new(stream)), addresses, dns, mtu, None, shared)
    }

    /// The server end of a test or mock network on raw IP packets: answers names and passes connections on.
    #[cfg(unix)]
    pub fn serve_packets(stream: tokio::net::UnixStream, address: (IpAddr, u8), serve: Serve) -> Stack {
        Stack::build(Link::Packets(PacketLink::new(stream)), &[address], &[], 1420, Some(serve), Shared::default())
    }

    fn tcp_socket() -> tcp::Socket<'static> {
        let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; RX_BUFFER]), tcp::SocketBuffer::new(vec![0; TX_BUFFER]));
        s.set_nagle_enabled(false);
        s.set_ack_delay(Some(smoltcp::time::Duration::from_millis(5)));
        s.set_timeout(Some(smoltcp::time::Duration::from_secs(120)));
        s
    }

    fn add_listener(&mut self) {
        let Some(port) = self.serve.as_ref().map(|s| s.listen) else { return };
        let mut s = Self::tcp_socket();
        if s.listen(IpListenEndpoint { addr: None, port }).is_ok() {
            self.listeners.push(self.sockets.add(s));
        }
    }

    fn port(&mut self) -> u16 {
        self.next_port = if self.next_port >= 65000 { 49152 } else { self.next_port + 1 };
        self.next_port
    }

    fn dial(&mut self, target: Target, reply_to: oneshot::Sender<Result<Lane, u8>>) {
        let deadline = Instant::now() + DIAL;
        let address = match &target {
            Target::Ip(a) => Some(a.ip()),
            Target::Name(n, _) => n.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().ok(),
        };
        if let Some(a) = address {
            self.connect(a, target.port(), reply_to, deadline);
            return;
        }
        let Some(dns) = self.dns else {
            let (host, port, v4, wake) = (target.host(), target.port(), self.has_v4, self.wake.clone());
            let (found, looking) = oneshot::channel();
            tokio::spawn(async move {
                let _ = found.send(look_up(&host, v4).await);
                wake.notify_one();
            });
            self.dials.push(Dial { stage: Stage::Looking(looking, port), reply: reply_to, deadline });
            return;
        };
        let kind = if self.has_v4 { smoltcp::wire::DnsQueryType::A } else { smoltcp::wire::DnsQueryType::Aaaa };
        let cx = self.iface.context();
        match self.sockets.get_mut::<dns::Socket>(dns).start_query(cx, &target.host(), kind) {
            Ok(q) => self.dials.push(Dial { stage: Stage::Resolving(q, target.port()), reply: reply_to, deadline }),
            Err(_) => {
                let _ = reply_to.send(Err(reply::HOST));
            }
        }
    }

    fn connect(&mut self, to: IpAddr, port: u16, reply_to: oneshot::Sender<Result<Lane, u8>>, deadline: Instant) {
        let mut s = Self::tcp_socket();
        let local = self.port();
        let cx = self.iface.context();
        if s.connect(cx, IpEndpoint::new(ip(to), port), local).is_err() {
            let _ = reply_to.send(Err(reply::NETWORK));
            return;
        }
        let handle = self.sockets.add(s);
        self.dials.push(Dial { stage: Stage::Connecting(handle), reply: reply_to, deadline });
    }

    fn handshaken(&self) -> bool {
        self.link.handshaken()
    }

    fn advance_dials(&mut self, now: Instant) {
        let dials = std::mem::take(&mut self.dials);
        for d in dials {
            match d.stage {
                Stage::Resolving(q, port) => {
                    let Some(dns) = self.dns else { continue };
                    match self.sockets.get_mut::<dns::Socket>(dns).get_query_result(q) {
                        Ok(found) => match found.first() {
                            Some(a) => self.connect(std_ip(*a), port, d.reply, d.deadline),
                            None => self.fail(d.reply, Problem::UnknownName, reply::HOST),
                        },
                        Err(dns::GetQueryResultError::Pending) if now < d.deadline && !d.reply.is_closed() => self.dials.push(Dial { stage: Stage::Resolving(q, port), ..d }),
                        Err(dns::GetQueryResultError::Pending) => {
                            self.sockets.get_mut::<dns::Socket>(dns).cancel_query(q);
                            let problem = if self.handshaken() { Problem::UnknownName } else { Problem::NoHandshake };
                            self.fail(d.reply, problem, reply::HOST);
                        }
                        Err(_) => self.fail(d.reply, Problem::UnknownName, reply::HOST),
                    }
                }
                Stage::Looking(mut looking, port) => match looking.try_recv() {
                    Ok(Some(a)) => self.connect(a, port, d.reply, d.deadline),
                    Err(oneshot::error::TryRecvError::Empty) if now < d.deadline && !d.reply.is_closed() => self.dials.push(Dial { stage: Stage::Looking(looking, port), ..d }),
                    _ => self.fail(d.reply, Problem::UnknownName, reply::HOST),
                },
                Stage::Connecting(h) => {
                    let state = self.sockets.get::<tcp::Socket>(h).state();
                    if matches!(state, tcp::State::Established | tcp::State::FinWait1 | tcp::State::FinWait2 | tcp::State::CloseWait | tcp::State::Closing | tcp::State::LastAck | tcp::State::TimeWait) {
                        let (lane, conn) = lane_pair(&self.wake);
                        match d.reply.send(Ok(lane)) {
                            Ok(()) => {
                                self.conns.insert(h, conn);
                                health(&self.shared, |x| x.problem = None);
                            }
                            Err(_) => {
                                self.sockets.get_mut::<tcp::Socket>(h).abort();
                                self.conns.insert(h, Conn { closed: true, ..conn });
                            }
                        }
                    } else if state == tcp::State::Closed || now >= d.deadline || d.reply.is_closed() {
                        self.sockets.get_mut::<tcp::Socket>(h).abort();
                        self.sockets.remove(h);
                        let problem = if self.handshaken() { Problem::NoAnswer } else { Problem::NoHandshake };
                        self.fail(d.reply, problem, if state == tcp::State::Closed { reply::REFUSED } else { reply::HOST });
                    } else {
                        self.dials.push(Dial { stage: Stage::Connecting(h), ..d });
                    }
                }
            }
        }
    }

    fn fail(&mut self, reply_to: oneshot::Sender<Result<Lane, u8>>, problem: Problem, code: u8) {
        health(&self.shared, |h| h.problem = Some(problem));
        let _ = reply_to.send(Err(code));
    }

    fn accept_listeners(&mut self) {
        let Some((forward, routed)) = self.serve.as_ref().map(|s| (s.forward, s.routed.clone())) else { return };
        let mut ready = Vec::new();
        self.listeners.retain(|h| {
            let s = self.sockets.get::<tcp::Socket>(*h);
            if s.state() == tcp::State::Established {
                ready.push(*h);
                false
            } else {
                true
            }
        });
        for h in ready {
            let (lane, conn) = lane_pair(&self.wake);
            self.conns.insert(h, conn);
            self.add_listener();
            let routed = routed.clone();
            tokio::spawn(async move {
                let Ok(stream) = TcpStream::connect(forward).await else { return };
                if let Ok(local) = stream.local_addr() {
                    routed(local.port());
                }
                pump(stream, lane).await;
            });
        }
    }

    fn answer_names(&mut self) {
        let Some((handle, names)) = &self.names else { return };
        let s = self.sockets.get_mut::<udp::Socket>(*handle);
        let mut buf = [0u8; 1500];
        while let Ok((n, meta)) = s.recv_slice(&mut buf) {
            if let Some(answer) = dns_answer(&buf[..n], names) {
                let _ = s.send_slice(&answer, meta.endpoint);
            }
        }
    }

    fn service(&mut self) -> bool {
        let mut moved = false;
        let mut gone = Vec::new();
        for (h, c) in &mut self.conns {
            let s = self.sockets.get_mut::<tcp::Socket>(*h);
            loop {
                if c.sent < c.pending.len() {
                    if !s.can_send() {
                        break;
                    }
                    let n = s.send_slice(&c.pending[c.sent..]).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    c.sent += n;
                    moved = true;
                    continue;
                }
                match c.from.try_recv() {
                    Ok(v) => {
                        c.pending = v;
                        c.sent = 0;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        if !c.closed {
                            s.close();
                            c.closed = true;
                        }
                        break;
                    }
                }
            }
            let mut reader_gone = false;
            while s.can_recv() {
                let Some(to) = &c.to else { break };
                match to.try_reserve() {
                    Ok(permit) => {
                        let mut buf = vec![0u8; CHUNK];
                        let n = s.recv_slice(&mut buf).unwrap_or(0);
                        buf.truncate(n);
                        permit.send(buf);
                        moved = true;
                    }
                    Err(mpsc::error::TrySendError::Full(())) => break,
                    Err(mpsc::error::TrySendError::Closed(())) => {
                        reader_gone = true;
                        break;
                    }
                }
            }
            if reader_gone {
                s.abort();
                c.to = None;
                c.closed = true;
            }
            if !s.may_recv() && !s.can_recv() {
                c.to = None;
            }
            if matches!(s.state(), tcp::State::Closed | tcp::State::TimeWait) && (c.to.is_none() || s.state() == tcp::State::Closed) {
                gone.push(*h);
            }
        }
        for h in gone {
            self.conns.remove(&h);
            self.sockets.remove(h);
        }
        moved
    }

    fn poll(&mut self) {
        loop {
            let now = now_smol(self.started);
            self.iface.poll(now, &mut self.dev, &mut self.sockets);
            let mut sent = false;
            while let Some(p) = self.dev.tx.pop_front() {
                self.link.outgoing(&p);
                sent = true;
            }
            self.answer_names();
            self.accept_listeners();
            let dials = self.dials.len();
            self.advance_dials(Instant::now());
            let moved = self.service() || dials != self.dials.len();
            if moved {
                self.traffic = Instant::now();
            }
            if !moved && !sent && self.dev.rx.is_empty() {
                break;
            }
        }
    }

    fn busy(&self) -> bool {
        !self.conns.is_empty() || !self.dials.is_empty()
    }

    async fn rebind(&mut self) {
        if !self.link.wireguard().is_some_and(|l| l.connected) {
            return;
        }
        if let Ok(to) = resolve(&self.endpoint_name).await
            && let Ok(udp) = bind_for(to).await
            && let Some(link) = self.link.wireguard()
        {
            link.udp = udp;
            link.endpoint = Some(to);
            link.outgoing(&[]);
        }
    }

    /// Serves until it has been idle for `idle`, or forever for `None`. Stops when `cmds` closes.
    pub async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>, idle: Option<Duration>) {
        let wake = self.wake.clone();
        let mut buf = vec![0u8; 65_600];
        let mut last_tick = Instant::now();
        let mut last_loop = (Instant::now(), SystemTime::now());
        let mut heard = Instant::now();
        let mut busy_since = None::<Instant>;
        let mut rebound = Instant::now();
        let mut lost = false;
        loop {
            self.poll();
            let now = Instant::now();
            let wall = SystemTime::now().duration_since(last_loop.1).unwrap_or_default();
            if now.duration_since(last_loop.0) > SLEPT || wall.saturating_sub(now.duration_since(last_loop.0)) > SLEPT {
                rebound = now;
                self.rebind().await;
            }
            last_loop = (now, SystemTime::now());
            if now.duration_since(last_tick) >= TICK {
                self.link.tick();
                last_tick = now;
                if self.busy() {
                    let since = *busy_since.get_or_insert(now);
                    let limit = if self.handshaken() { QUIET } else { HANDSHAKE };
                    if now.duration_since(heard.max(since)) > limit && now.duration_since(rebound) > limit {
                        rebound = now;
                        self.rebind().await;
                    }
                } else {
                    busy_since = None;
                }
                self.poll();
            }
            if let Some(idle) = idle
                && !self.busy()
                && cmds.is_empty()
                && now.duration_since(self.traffic) > idle
            {
                break;
            }
            let smol_delay = self.iface.poll_delay(now_smol(self.started), &self.sockets).map_or(TICK, |d| Duration::from_micros(d.total_micros()));
            let delay = smol_delay.min(TICK.saturating_sub(now.duration_since(last_tick)));
            tokio::select! {
                got = self.link.receive(&mut buf, &mut self.dev.rx) => {
                    if got.heard {
                        heard = Instant::now();
                    }
                    if got.bytes > 0 && self.handshaken() {
                        health(&self.shared, |h| {
                            h.bytes += got.bytes;
                            h.handshake = Some(Instant::now());
                        });
                    }
                    if got.closed {
                        lost = true;
                        break;
                    }
                }
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::Dial(target, reply_to)) => {
                        self.traffic = Instant::now();
                        self.dial(target, reply_to);
                    }
                    None => break,
                },
                _ = wake.notified() => {}
                _ = tokio::time::sleep(delay) => {}
            }
        }
        for d in std::mem::take(&mut self.dials) {
            let _ = d.reply.send(Err(reply::NETWORK));
        }
        if lost {
            health(&self.shared, |h| h.problem = Some(Problem::LinkGone));
        }
    }
}

/// The answer of a tiny name server: an A record for each known name, "no such name" for the rest.
pub fn dns_answer(query: &[u8], names: &HashMap<String, Ipv4Addr>) -> Option<Vec<u8>> {
    if query.len() < 12 || query[2] & 0x80 != 0 {
        return None;
    }
    let mut at = 12;
    let mut labels = Vec::new();
    loop {
        let len = *query.get(at)? as usize;
        at += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        labels.push(String::from_utf8_lossy(query.get(at..at + len)?).to_lowercase());
        at += len;
    }
    let qtype = u16::from_be_bytes([*query.get(at)?, *query.get(at + 1)?]);
    let question_end = at + 4;
    let question = query.get(12..question_end)?;
    let name = labels.join(".");
    let found = names.get(&name).filter(|_| qtype == 1);
    let mut out = Vec::with_capacity(question_end + 16);
    out.extend_from_slice(&query[0..2]);
    let rcode = if found.is_some() || names.contains_key(&name) { 0 } else { 3 };
    out.extend_from_slice(&[0x81 | (query[2] & 0x01), 0x80 | rcode]);
    out.extend_from_slice(&[0, 1, 0, u8::from(found.is_some()), 0, 0, 0, 0]);
    out.extend_from_slice(question);
    if let Some(a) = found {
        out.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        out.extend_from_slice(&a.octets());
    }
    Some(out)
}
