//! SOCKS5 (RFC 1928) with name and password (RFC 1929): the server side the Moodle client talks to, and the client side for chaining.
use std::io;
use std::net::{IpAddr, SocketAddr};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Where a connection should go: an address, or a name the far side resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Ip(SocketAddr),
    Name(String, u16),
}

impl Target {
    pub fn port(&self) -> u16 {
        match self {
            Target::Ip(a) => a.port(),
            Target::Name(_, p) => *p,
        }
    }

    pub fn host(&self) -> String {
        match self {
            Target::Ip(a) => a.ip().to_string(),
            Target::Name(n, _) => n.clone(),
        }
    }
}

/// Reply codes a SOCKS5 server sends.
pub mod reply {
    pub const OK: u8 = 0;
    pub const FAILURE: u8 = 1;
    pub const NOT_ALLOWED: u8 = 2;
    pub const NETWORK: u8 = 3;
    pub const HOST: u8 = 4;
    pub const REFUSED: u8 = 5;
    pub const COMMAND: u8 = 7;
    pub const ADDRESS: u8 = 8;
}

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Runs the server side up to the CONNECT request. With `auth`, only that name and password get in.
/// Anything other than CONNECT is answered and refused.
pub async fn accept<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, auth: Option<(&str, &str)>) -> io::Result<Target> {
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(bad("not socks5"));
    }
    let mut methods = vec![0u8; head[1] as usize];
    s.read_exact(&mut methods).await?;
    let wanted = if auth.is_some() { 2 } else { 0 };
    if !methods.contains(&wanted) {
        s.write_all(&[5, 0xff]).await?;
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "no acceptable method"));
    }
    s.write_all(&[5, wanted]).await?;
    if let Some((user, password)) = auth {
        let mut version = [0u8; 2];
        s.read_exact(&mut version).await?;
        if version[0] != 1 {
            return Err(bad("bad auth version"));
        }
        let mut name = vec![0u8; version[1] as usize];
        s.read_exact(&mut name).await?;
        let mut len = [0u8; 1];
        s.read_exact(&mut len).await?;
        let mut pass = vec![0u8; len[0] as usize];
        s.read_exact(&mut pass).await?;
        let ok = same(&name, user.as_bytes()) & same(&pass, password.as_bytes());
        s.write_all(&[1, if ok { 0 } else { 1 }]).await?;
        if !ok {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong credentials"));
        }
    }
    let mut request = [0u8; 4];
    s.read_exact(&mut request).await?;
    if request[0] != 5 {
        return Err(bad("not socks5"));
    }
    let target = match request[3] {
        1 => {
            let mut b = [0u8; 6];
            s.read_exact(&mut b).await?;
            Target::Ip(SocketAddr::new(IpAddr::from([b[0], b[1], b[2], b[3]]), u16::from_be_bytes([b[4], b[5]])))
        }
        4 => {
            let mut b = [0u8; 18];
            s.read_exact(&mut b).await?;
            let mut ip = [0u8; 16];
            ip.copy_from_slice(&b[..16]);
            Target::Ip(SocketAddr::new(IpAddr::from(ip), u16::from_be_bytes([b[16], b[17]])))
        }
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize + 2];
            s.read_exact(&mut name).await?;
            let port = u16::from_be_bytes([name[name.len() - 2], name[name.len() - 1]]);
            name.truncate(name.len() - 2);
            let name = String::from_utf8(name).map_err(|_| bad("bad name"))?;
            if name.is_empty() {
                send_reply(s, reply::HOST).await?;
                return Err(bad("empty name"));
            }
            Target::Name(name, port)
        }
        _ => {
            send_reply(s, reply::ADDRESS).await?;
            return Err(bad("address kind"));
        }
    };
    if request[1] != 1 {
        send_reply(s, reply::COMMAND).await?;
        return Err(bad("only connect"));
    }
    Ok(target)
}

/// Answers the CONNECT request; anything but `reply::OK` ends the conversation.
pub async fn send_reply<S: AsyncWrite + Unpin>(s: &mut S, code: u8) -> io::Result<()> {
    s.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    s.flush().await
}

/// Asks a SOCKS5 server on `s` to connect to `target`; the stream then carries that connection.
#[cfg(test)]
pub async fn connect<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, target: &Target, auth: Option<(&str, &str)>) -> io::Result<()> {
    s.write_all(if auth.is_some() { &[5, 1, 2] } else { &[5, 1, 0] }).await?;
    let mut chosen = [0u8; 2];
    s.read_exact(&mut chosen).await?;
    match (chosen, auth) {
        ([5, 0], _) => {}
        ([5, 2], Some((user, password))) => {
            let (u, p) = (user.as_bytes(), password.as_bytes());
            if u.is_empty() || u.len() > 255 || p.len() > 255 {
                return Err(bad("credentials too long"));
            }
            let mut msg = vec![1, u.len() as u8];
            msg.extend_from_slice(u);
            msg.push(p.len() as u8);
            msg.extend_from_slice(p);
            s.write_all(&msg).await?;
            let mut status = [0u8; 2];
            s.read_exact(&mut status).await?;
            if status[1] != 0 {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong credentials"));
            }
        }
        _ => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "no acceptable method")),
    }
    let mut msg = vec![5, 1, 0];
    match target {
        Target::Ip(SocketAddr::V4(a)) => {
            msg.push(1);
            msg.extend_from_slice(&a.ip().octets());
        }
        Target::Ip(SocketAddr::V6(a)) => {
            msg.push(4);
            msg.extend_from_slice(&a.ip().octets());
        }
        Target::Name(n, _) => {
            let n = n.as_bytes();
            if n.is_empty() || n.len() > 255 {
                return Err(bad("name too long"));
            }
            msg.push(3);
            msg.push(n.len() as u8);
            msg.extend_from_slice(n);
        }
    }
    msg.extend_from_slice(&target.port().to_be_bytes());
    s.write_all(&msg).await?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(bad("not socks5"));
    }
    let rest = match head[3] {
        1 => 6,
        4 => 18,
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len).await?;
            len[0] as usize + 2
        }
        _ => return Err(bad("address kind")),
    };
    let mut skip = vec![0u8; rest];
    s.read_exact(&mut skip).await?;
    match head[1] {
        reply::OK => Ok(()),
        reply::HOST | reply::NETWORK => Err(io::Error::new(io::ErrorKind::HostUnreachable, "host unreachable")),
        reply::REFUSED => Err(io::Error::new(io::ErrorKind::ConnectionRefused, "refused")),
        reply::NOT_ALLOWED => Err(io::Error::new(io::ErrorKind::PermissionDenied, "not allowed")),
        _ => Err(io::Error::other("socks failure")),
    }
}
