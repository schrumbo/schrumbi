//! The packet bridge between an external VPN program and Schrumbi: the program hands its "script" a datagram socket of raw IP packets,
//! Schrumbi's own executable is that script and shuttles the packets over a unix stream to the main process, which feeds them into its stack.
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

pub(crate) const SOCKET_VAR: &str = "SCHRUMBI_BRIDGE_SOCKET";
pub(crate) const TOKEN_VAR: &str = "SCHRUMBI_BRIDGE_TOKEN";
pub(crate) const EXE_VAR: &str = "SCHRUMBI_BRIDGE_EXE";
const HELLO_LIMIT: usize = 64 * 1024;
const BUFFER: libc::c_int = 1 << 20;
const POLL: Duration = Duration::from_millis(250);
const GRACE: Duration = Duration::from_secs(3);
const RETRIES: u32 = 200;
const MTU: usize = 1400;

fn kept(name: &str) -> bool {
    ["INTERNAL_IP4_", "INTERNAL_IP6_", "CISCO_", "TUNTAP_", "ifconfig_", "foreign_option_", "dns_"].iter().any(|p| name.starts_with(p)) || name == "VPNPID"
}

pub(crate) fn raise_buffers(fd: &impl AsRawFd) {
    let size: libc::c_int = BUFFER;
    for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        unsafe {
            libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, option, (&raw const size).cast(), size_of::<libc::c_int>() as libc::socklen_t);
        }
    }
}

/// What ends the program that carried the tunnel when the stream to Schrumbi ends; only while that program is still the parent of the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Guard {
    None,
    Terminate(i32),
}

fn is_parent(pid: i32) -> bool {
    i32::try_from(std::os::unix::process::parent_id()).is_ok_and(|parent| parent == pid)
}

impl Guard {
    fn fire(self) {
        let Guard::Terminate(pid) = self else { return };
        let until = Instant::now() + GRACE;
        while is_parent(pid) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(25));
        }
        if is_parent(pid) {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Wire {
    token: String,
    env: HashMap<String, String>,
}

/// Writes the hello line: the token and the variables of `vars` that tell about the tunnel.
pub(crate) fn send_hello(mut stream: &UnixStream, token: &str, vars: impl IntoIterator<Item = (String, String)>) -> io::Result<()> {
    let wire = Wire { token: token.to_string(), env: vars.into_iter().filter(|(k, _)| kept(k)).collect() };
    let mut line = serde_json::to_vec(&wire).map_err(io::Error::other)?;
    line.push(b'\n');
    stream.write_all(&line)
}

fn send_retrying(fd: &UnixDatagram, packet: &[u8], stop: &AtomicBool) -> io::Result<()> {
    for _ in 0..RETRIES {
        match fd.send(packet) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted || e.raw_os_error() == Some(libc::ENOBUFS) => {
                if stop.load(Ordering::Relaxed) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset | io::ErrorKind::NotConnected | io::ErrorKind::BrokenPipe) || e.raw_os_error() == Some(libc::EBADF) => return Err(e),
            Err(_) => break,
        }
    }
    Ok(())
}

fn from_program(fd: &UnixDatagram, stream: &UnixStream, stop: &AtomicBool) {
    let mut out = stream;
    let mut buf = vec![0u8; 2 + 65_535];
    while !stop.load(Ordering::Relaxed) {
        match fd.recv(&mut buf[2..]) {
            Ok(0) => {}
            Ok(n) => {
                let [a, b] = (n as u16).to_be_bytes();
                (buf[0], buf[1]) = (a, b);
                if out.write_all(&buf[..2 + n]).is_err() {
                    break;
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
            Err(_) => break,
        }
    }
}

fn to_program(fd: &UnixDatagram, stream: &UnixStream, stop: &AtomicBool) {
    let mut reader = BufReader::with_capacity(128 * 1024, stream);
    let mut head = [0u8; 2];
    let mut packet = vec![0u8; 65_535];
    loop {
        if reader.read_exact(&mut head).is_err() {
            break;
        }
        let len = u16::from_be_bytes(head) as usize;
        if reader.read_exact(&mut packet[..len]).is_err() {
            break;
        }
        if len > 0 && send_retrying(fd, &packet[..len], stop).is_err() {
            stop.store(true, Ordering::Relaxed);
            break;
        }
    }
}

/// Shuttles packets between the program's socket and the stream until either ends; fires `guard` when the stream ended first. Returns the exit code.
pub(crate) fn run(fd: UnixDatagram, stream: UnixStream, guard: Guard) -> i32 {
    raise_buffers(&fd);
    if fd.set_nonblocking(false).is_err() || fd.set_read_timeout(Some(POLL)).is_err() || fd.set_write_timeout(Some(Duration::from_millis(10))).is_err() {
        return 1;
    }
    let fd_gone = AtomicBool::new(false);
    let stream_ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            from_program(&fd, &stream, &fd_gone);
            fd_gone.store(true, Ordering::Relaxed);
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
        scope.spawn(|| {
            to_program(&fd, &stream, &fd_gone);
            if !fd_gone.swap(true, Ordering::Relaxed) {
                stream_ended.store(true, Ordering::Relaxed);
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
    });
    if stream_ended.load(Ordering::Relaxed) {
        guard.fire();
    }
    0
}

fn setup(socket: &std::ffi::OsStr, fd: &str, tuntap: bool) -> io::Result<i32> {
    let number: i32 = fd.trim().parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad fd"))?;
    if number < 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad fd"));
    }
    let datagram = UnixDatagram::from(unsafe { OwnedFd::from_raw_fd(number) });
    let stream = UnixStream::connect(socket)?;
    let vars = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect::<Vec<_>>();
    let var = |name: &str| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    send_hello(&stream, var(TOKEN_VAR).unwrap_or_default(), vars.iter().cloned())?;
    let pid_of = |name: &str| var(name).and_then(|p| p.trim().parse::<i32>().ok()).filter(|p| *p > 1);
    let guard = match pid_of("VPNPID") {
        Some(pid) => Guard::Terminate(pid),
        None if tuntap => pid_of("daemon_pid").or_else(|| i32::try_from(std::os::unix::process::parent_id()).ok().filter(|p| *p > 1)).map_or(Guard::None, Guard::Terminate),
        None => Guard::None,
    };
    Ok(run(datagram, stream, guard))
}

/// Runs the bridge when this process was started as a VPN program's script; `None` for a normal start. Returns the exit code.
pub fn entry() -> Option<i32> {
    let socket = std::env::var_os(SOCKET_VAR)?;
    let (fd, tuntap) = match std::env::var("VPNFD") {
        Ok(fd) => (fd, false),
        Err(_) => (std::env::var("TUNTAP_SOCKET_FD").ok()?, true),
    };
    Some(setup(&socket, &fd, tuntap).unwrap_or(1))
}

/// The Schrumbi end: a socket in a private folder that the bridge connects to.
pub struct Door {
    dir: PathBuf,
    path: PathBuf,
    token: String,
    listener: UnixListener,
    exe: Option<PathBuf>,
}

/// Addresses with prefix length, name servers and packet size of a tunnel.
pub type LinkSpec = (Vec<(IpAddr, u8)>, Vec<IpAddr>, usize);

/// What the bridge told on connecting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hello {
    pub env: HashMap<String, String>,
}

impl Door {
    #[cfg(test)]
    pub fn open() -> io::Result<Door> {
        Door::open_with(None)
    }

    /// Like `open`, with `exe` as the script the VPN program runs instead of this executable.
    pub fn open_with(exe: Option<&std::path::Path>) -> io::Result<Door> {
        let dir = std::env::temp_dir().join(format!("sb-{}", uuid::Uuid::new_v4().simple().to_string().chars().take(12).collect::<String>()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join("b.sock");
        let listener = match UnixListener::bind(&path).and_then(|l| l.set_nonblocking(true).map(|()| l)) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_dir(&dir);
                return Err(e);
            }
        };
        Ok(Door { dir, path, token: uuid::Uuid::new_v4().simple().to_string(), listener, exe: exe.map(PathBuf::from) })
    }

    /// The variables to give the VPN program so that its script finds its way back.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut out = vec![(SOCKET_VAR.to_string(), self.path.to_string_lossy().into_owned()), (TOKEN_VAR.to_string(), self.token.clone())];
        if let Some(exe) = self.exe.clone().or_else(|| std::env::current_exe().ok()).and_then(|e| e.into_os_string().into_string().ok()) {
            out.push((EXE_VAR.to_string(), exe));
        }
        out
    }

    /// Waits up to `within` for a bridge that knows the token; others are turned away.
    pub async fn accept(&self, within: Duration) -> io::Result<(tokio::net::UnixStream, Hello)> {
        let listener = tokio::net::UnixListener::from_std(self.listener.try_clone()?)?;
        let until = Instant::now() + within;
        let found = async {
            loop {
                let (mut stream, _) = listener.accept().await?;
                let Ok(Ok(wire)) = tokio::time::timeout(Duration::from_secs(2), read_hello(&mut stream)).await else { continue };
                if wire.token == self.token {
                    return Ok::<_, io::Error>((stream, Hello { env: wire.env }));
                }
            }
        };
        match tokio::time::timeout(until.saturating_duration_since(Instant::now()), found).await {
            Ok(found) => found,
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "no bridge came")),
        }
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

async fn read_hello(stream: &mut tokio::net::UnixStream) -> io::Result<Wire> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if stream.read_exact(&mut byte).await.is_err() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
        if line.len() > HELLO_LIMIT {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "hello too long"));
        }
    }
    serde_json::from_slice(&line).map_err(io::Error::other)
}

fn prefix_of(mask: &str) -> Option<u8> {
    let bits = u32::from(mask.trim().parse::<Ipv4Addr>().ok()?);
    (bits.leading_ones() + bits.trailing_zeros() == 32).then_some(bits.leading_ones() as u8)
}

fn split_prefix(text: &str, default: u8, max: u8) -> Option<(IpAddr, u8)> {
    let text = text.trim();
    let (address, bits) = match text.split_once('/') {
        Some((a, b)) => (a, b.trim().parse::<u8>().ok().filter(|b| *b <= max).unwrap_or(default)),
        None => (text, default),
    };
    Some((address.trim().parse().ok()?, bits))
}

impl Hello {
    fn var(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
    }

    /// Addresses, name servers and packet size the tunnel was set up with, from openconnect's or openvpn's variables; `None` without any address.
    pub fn link(&self) -> Option<LinkSpec> {
        let mut addresses = Vec::new();
        let mut dns: Vec<IpAddr> = Vec::new();
        if let Some(a) = self.var("INTERNAL_IP4_ADDRESS") {
            let bits = self.var("INTERNAL_IP4_NETMASKLEN").and_then(|b| b.parse::<u8>().ok()).filter(|b| *b <= 32).or_else(|| self.var("INTERNAL_IP4_NETMASK").and_then(prefix_of)).unwrap_or(32);
            addresses.extend(split_prefix(a, bits, 32).filter(|(a, _)| a.is_ipv4()));
        }
        if let Some(a) = self.var("INTERNAL_IP6_ADDRESS") {
            addresses.extend(split_prefix(a, 128, 128).filter(|(a, _)| a.is_ipv6()));
        }
        if let Some(a) = self.var("ifconfig_local") {
            let bits = self.var("ifconfig_netmask").and_then(prefix_of).unwrap_or(32);
            addresses.extend(split_prefix(a, bits, 32).filter(|(a, _)| a.is_ipv4()));
        }
        if let Some(a) = self.var("ifconfig_ipv6_local") {
            let bits = self.var("ifconfig_ipv6_netbits").and_then(|b| b.parse::<u8>().ok()).filter(|b| *b <= 128).unwrap_or(128);
            addresses.extend(split_prefix(a, bits, 128).filter(|(a, _)| a.is_ipv6()));
        }
        if addresses.is_empty() {
            return None;
        }
        for name in ["INTERNAL_IP4_DNS", "INTERNAL_IP6_DNS"] {
            dns.extend(self.var(name).into_iter().flat_map(str::split_whitespace).filter_map(|d| d.parse::<IpAddr>().ok()));
        }
        let mut options: Vec<(u32, &str)> = self.env.iter().filter_map(|(k, v)| Some((k.strip_prefix("foreign_option_")?.parse().ok()?, v.as_str()))).collect();
        options.sort_unstable();
        for (_, value) in options {
            let mut words = value.split_whitespace();
            if words.next() == Some("dhcp-option") && words.next().is_some_and(|w| w.eq_ignore_ascii_case("DNS") || w.eq_ignore_ascii_case("DNS6")) {
                dns.extend(words.next().and_then(|d| d.parse::<IpAddr>().ok()));
            }
        }
        let mut seen = Vec::new();
        dns.retain(|d| {
            let fresh = !seen.contains(d);
            seen.push(*d);
            fresh
        });
        let mtu = ["INTERNAL_IP4_MTU", "TUNTAP_MTU"].iter().find_map(|n| self.var(n)?.parse::<usize>().ok()).filter(|m| (576..=65_535).contains(m)).unwrap_or(MTU);
        Some((addresses, dns, mtu))
    }
}
