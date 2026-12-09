//! Reaching Moodle through the university network: a WireGuard file or a proxy, kept inside Schrumbi.
//! Only Moodle traffic takes that way; the rest of the computer and of the app stays as it is.
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::core::i18n::{tr, trf};

#[cfg(unix)]
pub mod bridge;
pub mod external;
#[cfg(unix)]
pub mod openconnect;
pub mod openvpn;
pub mod relay;
pub mod socks;
pub mod stack;
pub mod wireguard;
#[cfg(test)]
mod tests;

pub use wireguard::WireGuard;

/// The kind of proxy a university offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    Socks5,
    Http,
    Https,
}

impl ProxyKind {
    fn scheme(self) -> &'static str {
        match self {
            ProxyKind::Socks5 => "socks5h",
            ProxyKind::Http => "http",
            ProxyKind::Https => "https",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProxyKind::Socks5 => "SOCKS5",
            ProxyKind::Http => "HTTP",
            ProxyKind::Https => "HTTPS",
        }
    }
}

/// A proxy with optional name and password. The password never shows up in a debug print.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy").field("kind", &self.kind).field("host", &self.host).field("port", &self.port).field("user", &self.user).field("password", &if self.password.is_empty() { "" } else { "•••" }).finish()
    }
}

impl Proxy {
    fn url(&self) -> String {
        let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20");
        let creds = if self.user.is_empty() { String::new() } else { format!("{}:{}@", enc(&self.user), enc(&self.password)) };
        let host = if self.host.contains(':') && !self.host.starts_with('[') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("{}://{creds}{host}:{}", self.kind.scheme(), self.port)
    }

    /// `host:port` as the user reads it.
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// The kinds of gateway OpenConnect speaks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    AnyConnect,
    GlobalProtect,
    Pulse,
    Juniper,
    Fortinet,
    F5,
    Array,
}

impl Protocol {
    /// The name OpenConnect's `--protocol` takes.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn cli(self) -> &'static str {
        match self {
            Protocol::AnyConnect => "anyconnect",
            Protocol::GlobalProtect => "gp",
            Protocol::Pulse => "pulse",
            Protocol::Juniper => "nc",
            Protocol::Fortinet => "fortinet",
            Protocol::F5 => "f5",
            Protocol::Array => "array",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Protocol::AnyConnect => "Cisco AnyConnect",
            Protocol::GlobalProtect => "GlobalProtect",
            Protocol::Pulse => "Ivanti Pulse Secure",
            Protocol::Juniper => "Juniper",
            Protocol::Fortinet => "Fortinet",
            Protocol::F5 => "F5",
            Protocol::Array => "Array",
        }
    }
}

/// A university's VPN gateway for OpenConnect. The password never shows up in a debug print.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gateway {
    /// An https address, maybe with a port and a path such as the AnyConnect group.
    pub server: String,
    #[serde(default)]
    pub protocol: Protocol,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub group: String,
    /// `pin-sha256:...` or the fingerprint OpenConnect printed; empty until the certificate was trusted.
    #[serde(default)]
    pub pin: String,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway").field("server", &self.server).field("protocol", &self.protocol).field("user", &self.user).field("group", &self.group).field("pin", &self.pin).field("password", &if self.password.is_empty() { "" } else { "•••" }).finish()
    }
}

impl Gateway {
    /// The host name or address of the server, without port and brackets.
    pub fn host(&self) -> String {
        url::Url::parse(&self.server).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())).unwrap_or_default()
    }
}

/// A university's OpenVPN file with the name and password for it. Neither the password nor the keys in the file show up in a debug print.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenVpn {
    /// Name of the file it came from, only to show it again.
    pub name: String,
    /// The file as the university wrote it, so it stays readable.
    pub config: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
}

impl std::fmt::Debug for OpenVpn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenVpn").field("name", &self.name).field("user", &self.user).field("password", &if self.password.is_empty() { "" } else { "•••" }).finish_non_exhaustive()
    }
}

impl OpenVpn {
    /// The host name or address of the first server in the file.
    pub fn host(&self) -> String {
        openvpn::remote_hosts(&self.config).into_iter().next().unwrap_or_default()
    }

    /// Whether the file asks for a name and password.
        pub fn needs_login(&self) -> bool {
        openvpn::needs_login(&self.config)
    }

    pub(crate) fn secrets(&self) -> Vec<String> {
        let mut out = openvpn::secret_lines(&self.config);
        out.push(self.password.clone());
        out
    }
}

/// How Moodle is reached when it is not reached directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Access {
    WireGuard {
        config: WireGuard,
        /// Name of the file it came from, only to show it again.
        #[serde(default)]
        name: String,
    },
    Proxy {
        proxy: Proxy,
    },
    OpenConnect {
        gateway: Gateway,
    },
    OpenVpn {
        vpn: OpenVpn,
    },
}

impl Access {
    /// One short line naming it, without anything secret.
    pub fn summary(&self) -> String {
        match self {
            Access::WireGuard { config, name } => {
                let server = config.endpoint.rsplit_once(':').map_or(config.endpoint.as_str(), |(h, _)| h).trim_start_matches('[').trim_end_matches(']');
                if name.is_empty() { trf("WireGuard über %@", &[&server]) } else { trf("WireGuard über %@ (%@)", &[&server, name]) }
            }
            Access::Proxy { proxy } => trf("%@-Proxy %@", &[&proxy.kind.label(), &proxy.address()]),
            Access::OpenConnect { gateway } => trf("%@ über %@", &[&gateway.protocol.label(), &gateway.host()]),
            Access::OpenVpn { vpn } if vpn.name.is_empty() => trf("OpenVPN über %@", &[&vpn.host()]),
            Access::OpenVpn { vpn } => trf("OpenVPN über %@ (%@)", &[&vpn.host(), &vpn.name]),
        }
    }

    pub(crate) fn secrets(&self) -> Vec<String> {
        match self {
            Access::WireGuard { config, .. } => [Some(config.private_key.clone()), config.preshared_key.clone()].into_iter().flatten().collect(),
            Access::Proxy { proxy } => vec![proxy.password.clone()],
            Access::OpenConnect { gateway } => vec![gateway.password.clone()],
            Access::OpenVpn { vpn } => vpn.secrets(),
        }
    }

    fn program(&self) -> &'static str {
        match self {
            Access::OpenConnect { .. } => "OpenConnect",
            Access::OpenVpn { .. } => "OpenVPN",
            Access::WireGuard { .. } | Access::Proxy { .. } => "",
        }
    }

    /// The host Schrumbi itself connects to; the fence for driven instances looks at this one.
    fn outer_host(&self) -> String {
        match self {
            Access::WireGuard { config, .. } => config.endpoint.rsplit_once(':').map_or(config.endpoint.as_str(), |(h, _)| h).trim_start_matches('[').trim_end_matches(']').to_string(),
            Access::Proxy { proxy } => proxy.host.clone(),
            Access::OpenConnect { gateway } => gateway.host(),
            Access::OpenVpn { vpn } => vpn.host(),
        }
    }
}

/// The answer for a gateway that needs OpenConnect, on a computer where Schrumbi cannot start it for Moodle alone.
pub fn windows_answer(gateway: &Gateway) -> String {
    trf("Das ist ein Zugang für %@. Unter Windows geht er nur für den ganzen Computer: Schalte das VPN deiner Uni wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst.", &[&gateway.protocol.label()])
}

/// The answer for an OpenVPN file on a computer where Schrumbi cannot start OpenVPN for Moodle alone.
pub fn openvpn_windows_answer() -> String {
    tr("Das ist eine OpenVPN-Datei. Unter Windows geht OpenVPN nur für den ganzen Computer: Schalte das VPN deiner Uni wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst.")
}

/// The answer when the OpenVPN on this computer is older than Schrumbi can use.
pub fn openvpn_too_old_answer() -> String {
    tr("Dein OpenVPN ist dafür zu alt. Schrumbi braucht Version 2.7 oder neuer.")
}

/// VPN kinds that Schrumbi recognises but cannot use for Moodle alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsupported {
    #[cfg_attr(unix, allow(dead_code))]
    OpenVpn,
    #[cfg_attr(not(test), allow(dead_code))]
    AnyConnect,
    Ipsec,
    WireGuardTcp,
}

impl Unsupported {
    /// The honest sentence for the card.
    pub fn message(self) -> String {
        match self {
            Unsupported::OpenVpn => openvpn_windows_answer(),
            Unsupported::AnyConnect => tr("Das ist ein Cisco-AnyConnect-Zugang. Der geht nur für den ganzen Computer: Schalte das VPN deiner Uni wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst."),
            Unsupported::Ipsec => tr("Das ist ein IPsec-Zugang. Der geht nur für den ganzen Computer: Schalte das VPN deiner Uni wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst."),
            Unsupported::WireGuardTcp => tr("Diese WireGuard-Datei läuft über TCP und braucht ein Zusatzprogramm. Lade bei deiner Uni bitte die Datei ohne TCP."),
        }
    }
}

/// What a dropped file, pasted text or typed address turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detected {
    Ready(Access),
    Unsupported(Unsupported),
    /// One plain sentence about what is wrong.
    Broken(String),
}

fn split_userinfo(rest: &str) -> (Option<&str>, &str) {
    match rest.rsplit_once('@') {
        Some((creds, tail)) if !creds.is_empty() && !tail.is_empty() => (Some(creds), tail),
        _ => (None, rest),
    }
}

fn web_address(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    let (creds, tail) = split_userinfo(rest.unwrap_or(&lower));
    let cut = tail.find(['/', '?', '#']).unwrap_or(tail.len());
    let (hostport, path) = (tail.get(..cut).unwrap_or_default(), tail.get(cut..).unwrap_or_default());
    let (host, port) = hostport.rsplit_once(':').map_or((hostport, None), |(h, p)| (h, Some(p)));
    let web_port = matches!(port, None | Some("80" | "443"));
    if creds.is_none() && web_port && host.split(['.', '-']).any(|part| part == "moodle" || part == "elearning" || part == "lms") {
        return Some(tr("Das ist die Adresse von Moodle. Hier gehört der Zugang deiner Uni hin: eine WireGuard-Datei oder eine Proxy-Adresse."));
    }
    (rest.is_some() && creds.is_none() && !matches!(path, "" | "/") && !gateway_name(host)).then(|| tr("Das ist eine Webadresse, keine Proxy-Adresse. Eine Proxy-Adresse sieht so aus: proxy.uni-beispiel.de:3128."))
}

fn gateway_name(host: &str) -> bool {
    host.split(['.', '-']).any(|part| matches!(part, "vpn" | "gateway" | "gp" | "asa" | "sslvpn"))
}

fn proxy_first(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if ["socks5h://", "socks5://", "socks://", "http://"].iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    let (creds, tail) = split_userinfo(lower.strip_prefix("https://").unwrap_or(&lower));
    let hostport = tail.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = hostport.rsplit_once(':').map_or((hostport, None), |(h, p)| (h, Some(p)));
    creds.is_some() || matches!(port, Some("1080" | "3128" | "8080" | "8000" | "8888" | "8118")) || ["proxy", "webproxy", "wwwproxy", "cache"].iter().any(|p| host.starts_with(p))
}

fn gateway_from(text: &str) -> Option<Gateway> {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    let secure = text.to_ascii_lowercase().starts_with("https://");
    let rest = if secure { text.get("https://".len()..)? } else { text };
    if rest.contains("://") || rest.contains('@') {
        return None;
    }
    let url = url::Url::parse(&format!("https://{rest}")).ok()?;
    let host = url.host_str().filter(|h| !h.is_empty())?;
    if !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_' | '[' | ']')) || (!secure && !host.contains('.')) {
        return None;
    }
    let path = url.path();
    let lower = path.to_ascii_lowercase();
    let protocol = if lower.contains("global-protect") || lower.contains("ssl-vpn") {
        Protocol::GlobalProtect
    } else if lower.contains("dana-na") {
        Protocol::Pulse
    } else if lower.contains("remote/login") {
        Protocol::Fortinet
    } else if lower.contains("my.policy") {
        Protocol::F5
    } else {
        Protocol::AnyConnect
    };
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let server = format!("https://{host}{port}{}", if path == "/" { "" } else { path });
    Some(Gateway { server, protocol, user: String::new(), password: String::new(), group: String::new(), pin: String::new() })
}

fn profile_gateway(text: &str) -> Detected {
    let root = crate::core::office::xml::parse(text.as_bytes());
    let entry = root.as_ref().and_then(|r| if r.name == "HostEntry" { Some(r) } else { r.find("HostEntry") });
    let field = |name: &str| entry.and_then(|e| e.child(name)).map(|e| e.text().trim().to_string()).unwrap_or_default();
    let address = field("HostAddress");
    if address.is_empty() {
        return Detected::Broken(tr("In dieser Datei steht keine Adresse für den VPN-Zugang."));
    }
    let Some(mut gateway) = gateway_from(&address) else {
        return Detected::Broken(tr("Die Adresse des VPN-Zugangs in dieser Datei stimmt nicht."));
    };
    gateway.protocol = Protocol::AnyConnect;
    let group = field("UserGroup");
    if !group.is_empty()
        && let Ok(mut url) = url::Url::parse(&gateway.server)
    {
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().push(&group);
        }
        gateway.server = url.to_string();
    }
    Detected::Ready(Access::OpenConnect { gateway })
}

fn proxy_from(text: &str) -> Option<Result<Proxy, String>> {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    let (kind, rest) = if let Some(r) = ["socks5h://", "socks5://", "socks://"].iter().find_map(|p| lower.starts_with(p).then(|| t.get(p.len()..).unwrap_or_default())) {
        (Some(ProxyKind::Socks5), r)
    } else if lower.starts_with("http://") {
        (Some(ProxyKind::Http), t.get("http://".len()..).unwrap_or_default())
    } else if lower.starts_with("https://") {
        (Some(ProxyKind::Https), t.get("https://".len()..).unwrap_or_default())
    } else {
        (None, t)
    };
    if rest.contains(char::is_whitespace) || rest.is_empty() {
        return None;
    }
    let (creds, tail) = split_userinfo(rest);
    let hostport = tail.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        let (h, after) = inner.split_once(']')?;
        (h.to_string(), after.strip_prefix(':').map(str::to_string))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.to_string())),
            None => (hostport.to_string(), None),
        }
    };
    if kind.is_none() && port.is_none() && !proxy_first(t) {
        return None;
    }
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_')) {
        return Some(Err(tr("Die Proxy-Adresse stimmt nicht, z. B. proxy.uni-beispiel.de:3128.")));
    }
    let port = match port {
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n > 0 => n,
            _ => return Some(Err(tr("Der Port der Proxy-Adresse stimmt nicht."))),
        },
        None => match kind {
            Some(ProxyKind::Socks5) => 1080,
            Some(ProxyKind::Https) => 443,
            _ => 3128,
        },
    };
    let kind = kind.unwrap_or(if port == 1080 { ProxyKind::Socks5 } else { ProxyKind::Http });
    let decode = |s: &str| url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default();
    let (user, password) = match creds.map(|c| c.split_once(':').unwrap_or((c, ""))) {
        Some((u, p)) => (decode(u), decode(p)),
        None => (String::new(), String::new()),
    };
    Some(Ok(Proxy { kind, host, port, user, password }))
}

/// Works out what the user handed over: a WireGuard file, an OpenVPN file, a proxy address, a gateway address or AnyConnect profile, or a VPN kind that cannot work for Moodle alone.
pub fn detect(text: &str, file_name: Option<&str>) -> Detected {
    let text = text.trim_start_matches('\u{feff}');
    let lower = text.to_ascii_lowercase();
    let ext = file_name.and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())).unwrap_or_default();
    if wireguard::looks_like(text) {
        if lower.lines().any(|l| l.trim_start().starts_with("proxyendpoint")) {
            return Detected::Unsupported(Unsupported::WireGuardTcp);
        }
        return match wireguard::parse(text) {
            Ok(config) => Detected::Ready(Access::WireGuard { config, name: file_name.map(str::to_string).unwrap_or_default() }),
            Err(e) => Detected::Broken(e),
        };
    }
    let lines: Vec<&str> = lower.lines().map(str::trim).collect();
    let openvpn = ext == "ovpn" || lines.iter().any(|l| l.starts_with("remote ") || *l == "client" || l.starts_with("dev tun") || l.starts_with("auth-user-pass") || *l == "<ca>");
    if openvpn {
        #[cfg(unix)]
        return openvpn::detect(text, file_name);
        #[cfg(not(unix))]
        return Detected::Unsupported(Unsupported::OpenVpn);
    }
    if lower.contains("<anyconnectprofile") || (ext == "xml" && lower.contains("anyconnect")) || lower.contains("<hostentry>") {
        return profile_gateway(text);
    }
    let ipsec = matches!(ext.as_str(), "mobileconfig" | "sswan" | "pcf") || lower.contains("ikev2") || (lines.iter().any(|l| l.starts_with("conn ")) && lower.contains("leftauth"));
    if ipsec {
        return Detected::Unsupported(Unsupported::Ipsec);
    }
    if !text.trim().contains('\n') {
        if let Some(sentence) = web_address(text.trim()) {
            return Detected::Broken(sentence);
        }
        if !proxy_first(text.trim())
            && let Some(gateway) = gateway_from(text)
        {
            return Detected::Ready(Access::OpenConnect { gateway });
        }
        match proxy_from(text) {
            Some(Ok(proxy)) => return Detected::Ready(Access::Proxy { proxy }),
            Some(Err(e)) => return Detected::Broken(e),
            None => {}
        }
    }
    if text.trim().is_empty() {
        return Detected::Broken(tr("Da ist noch nichts drin."));
    }
    Detected::Broken(tr("Das hat Schrumbi nicht erkannt. Es passt eine WireGuard-Datei oder eine Proxy-Adresse."))
}

/// Reads a dropped or chosen file without copying it anywhere; large or binary files are refused with a sentence.
pub fn read_file(path: &Path) -> Detected {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string());
    match std::fs::metadata(path) {
        Ok(m) if m.len() > 256 * 1024 => return Detected::Broken(tr("Die Datei ist zu groß für einen Zugang.")),
        Err(_) => return Detected::Broken(tr("Die Datei lässt sich nicht lesen.")),
        _ => {}
    }
    match std::fs::read(path).map(String::from_utf8) {
        Ok(Ok(text)) => detect(&text, name.as_deref()),
        Ok(Err(_)) => Detected::Broken(tr("Das ist keine Textdatei mit einem Zugang.")),
        Err(_) => Detected::Broken(tr("Die Datei lässt sich nicht lesen.")),
    }
}

static CURRENT: Mutex<Option<Option<Access>>> = Mutex::new(None);

fn file() -> Option<PathBuf> {
    crate::core::prefs::config_dir().map(|d| d.join("moodle-access.json"))
}

fn current() -> std::sync::MutexGuard<'static, Option<Option<Access>>> {
    CURRENT.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The saved access, or `None` when Moodle is reached directly.
pub fn load() -> Option<Access> {
    let mut cur = current();
    if cur.is_none() {
        *cur = Some(file().and_then(|f| load_from(&f)));
    }
    cur.clone().flatten()
}

pub(crate) fn load_from(path: &Path) -> Option<Access> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Keeps `access` next to the Moodle key, readable only by this user, and uses it from the next request on.
pub fn save(access: &Access) -> std::io::Result<()> {
    save_at(&file().ok_or_else(|| std::io::Error::other("no settings folder"))?, access)?;
    *REMOVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    *current() = Some(Some(access.clone()));
    #[cfg(unix)]
    if let Access::OpenConnect { gateway } = access {
        openconnect::saved(gateway);
    }
    #[cfg(unix)]
    if let Access::OpenVpn { vpn } = access {
        openvpn::saved(vpn);
    }
    apply(Some(access));
    Ok(())
}

/// Deletes the saved access with its keys and passwords; Moodle is reached directly again.
pub fn forget() -> std::io::Result<()> {
    let old = load();
    file().map_or(Ok(()), |f| forget_at(&f))?;
    if old.is_some() {
        *REMOVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = old;
    }
    *current() = Some(None);
    apply(None);
    Ok(())
}

pub(crate) fn save_at(path: &Path, access: &Access) -> std::io::Result<()> {
    super::account::write_private(path, &serde_json::to_vec_pretty(access).map_err(std::io::Error::other)?)
}

pub(crate) fn forget_at(path: &Path) -> std::io::Result<()> {
    super::account::remove_private(path)
}

fn apply(access: Option<&Access>) {
    if let Some(relay) = relay::Relay::get() {
        match access {
            Some(Access::WireGuard { config, .. }) => relay.set(Some(config.clone())),
            #[cfg(unix)]
            Some(Access::OpenConnect { gateway }) => relay.set_tunnel(Some(relay::Tunnel::Start(openconnect::start(gateway.clone())))),
            #[cfg(unix)]
            Some(Access::OpenVpn { vpn }) => relay.set_tunnel(Some(relay::Tunnel::Start(openvpn::start(vpn.clone())))),
            _ => relay.set(None),
        }
    }
}

/// Everything secret the access knows, so error texts can leave it out.
pub fn secrets() -> Vec<String> {
    let mut out: Vec<String> = load().map(|a| a.secrets()).unwrap_or_default();
    out.extend(RELAY_SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().cloned());
    out.retain(|s| s.len() >= 4);
    out
}

static RELAY_SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
static REMOVED: Mutex<Option<Access>> = Mutex::new(None);

/// The access removed last in this run, so it can be put back.
pub fn removed() -> Option<Access> {
    REMOVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// How Moodle requests leave this computer while an access is set.
#[derive(Clone)]
pub struct Route {
    pub proxy: ureq::Proxy,
    outer: String,
    health: Option<stack::Shared>,
    program: &'static str,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route").field("outer", &self.outer).field("wireguard", &self.health.is_some()).finish_non_exhaustive()
    }
}

impl Route {
    /// Whether this computer may connect where the route starts; driven instances and tests only reach loopback.
    pub fn fenced(&self) -> bool {
        stack::fenced(&self.outer)
    }
}

/// The way for `access`, starting the local door for WireGuard; `None` when no local port could be had.
pub fn route_for(access: &Access, relay: Option<&relay::Relay>) -> Option<Route> {
    match access {
        Access::Proxy { proxy } => Some(Route { proxy: ureq::Proxy::new(&proxy.url()).ok()?, outer: access.outer_host(), health: None, program: "" }),
        Access::WireGuard { config, .. } => {
            let relay = relay?;
            relay.set(Some(config.clone()));
            relay_route(access, relay)
        }
        #[cfg(unix)]
        Access::OpenConnect { gateway } => {
            let relay = relay?;
            relay.set_tunnel(Some(relay::Tunnel::Start(openconnect::start(gateway.clone()))));
            relay_route(access, relay)
        }
        #[cfg(unix)]
        Access::OpenVpn { vpn } => {
            let relay = relay?;
            relay.set_tunnel(Some(relay::Tunnel::Start(openvpn::start(vpn.clone()))));
            relay_route(access, relay)
        }
        #[cfg(not(unix))]
        Access::OpenConnect { .. } | Access::OpenVpn { .. } => None,
    }
}

fn relay_route(access: &Access, relay: &relay::Relay) -> Option<Route> {
    let mut seen = RELAY_SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !seen.iter().any(|p| p == relay.password()) {
        seen.push(relay.password().to_string());
    }
    Some(Route { proxy: ureq::Proxy::new(&relay.proxy_url()).ok()?, outer: access.outer_host(), health: Some(relay.health.clone()), program: access.program() })
}

/// The way Moodle requests take right now; `None` means directly.
pub fn route() -> Option<Route> {
    let access = load()?;
    route_for(&access, if matches!(access, Access::WireGuard { .. } | Access::OpenConnect { .. } | Access::OpenVpn { .. }) { relay::Relay::get() } else { None })
}

/// The sentence for a university that wants a code or a group chosen by the person.
pub fn needs_you_text() -> String {
    tr("Für Moodle fragt deine Uni wieder nach einem Code.")
}

fn wrong_password_text() -> String {
    tr("Benutzername oder Passwort stimmen nicht. Schrumbi versucht es nicht von selbst noch einmal.")
}

fn vendor_only_text() -> String {
    tr("Deine Uni verlangt eine Anmeldung, die nur ihr eigenes VPN-Programm kann. Schalte es wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst.")
}

fn no_gateway_text() -> String {
    tr("Der VPN-Zugang deiner Uni antwortet gerade nicht.")
}

fn no_answer_text() -> String {
    tr("Über das Uni-Netz kam gerade keine Antwort. Versuch es gleich noch einmal.")
}

/// The plain sentence for a sign-in that did not work.
#[cfg(unix)]
pub fn fail_text(fail: &openconnect::Fail) -> String {
    match fail {
        openconnect::Fail::WrongPassword => wrong_password_text(),
        openconnect::Fail::VendorOnly => vendor_only_text(),
        openconnect::Fail::NoGateway => no_gateway_text(),
        openconnect::Fail::Other(text) if text.trim().is_empty() => no_answer_text(),
        openconnect::Fail::Other(text) => text.clone(),
    }
}

/// Whether a start without the person ran into a question for `access` that only the person can answer.
#[cfg(unix)]
pub fn asks_again(access: &Access) -> bool {
    match access {
        Access::OpenConnect { .. } => openconnect::pending().is_some(),
        Access::OpenVpn { .. } => openvpn::pending().is_some(),
        Access::WireGuard { .. } | Access::Proxy { .. } => false,
    }
}

/// Like `asks_again`, for the saved access, without copying it.
#[cfg(unix)]
pub fn saved_asks_again() -> bool {
    let mut cur = current();
    cur.get_or_insert_with(|| file().and_then(|f| load_from(&f))).as_ref().is_some_and(asks_again)
}

/// The plain sentence for a request that did not get through the access.
pub fn trouble(route: &Route) -> String {
    let Some(health) = &route.health else {
        return tr("Der Proxy antwortet nicht. Prüfe die Adresse.");
    };
    let (problem, up) = {
        let h = health.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (h.problem, h.handshake.is_some())
    };
    match problem {
        Some(stack::Problem::NoServer | stack::Problem::NoHandshake) if stack::offline() => tr("Gerade ist kein Internet da. Sobald es wieder da ist, klappt es von selbst."),
        Some(stack::Problem::UnknownName) => tr("Das Uni-Netz ist erreichbar, aber diese Moodle-Adresse kennt es nicht."),
        Some(stack::Problem::NoServer) => tr("Das Uni-Netz ist nicht erreichbar: Den Server aus der Datei gibt es nicht. Prüfe die Datei."),
        Some(stack::Problem::NoHandshake) => tr("Das Uni-Netz ist nicht erreichbar. Prüfe die Datei, vielleicht ist sie abgelaufen."),
        Some(stack::Problem::NoAnswer) => tr("Das Uni-Netz ist erreichbar, aber Moodle antwortet gerade nicht."),
        Some(stack::Problem::LinkGone) => tr("Die Verbindung zum Uni-Netz ist abgebrochen. Schrumbi verbindet beim nächsten Mal neu."),
        Some(stack::Problem::ProgramMissing) => trf("Für diesen Zugang braucht Schrumbi das Hilfsprogramm %@.", &[&route.program]),
        Some(stack::Problem::NeedsYou) => needs_you_text(),
        Some(stack::Problem::NeedsTrust) => tr("Schrumbi kann nicht prüfen, ob das wirklich der Zugang deiner Uni ist."),
        Some(stack::Problem::WrongPassword) => wrong_password_text(),
        Some(stack::Problem::VendorOnly) => vendor_only_text(),
        Some(stack::Problem::NoGateway) => no_gateway_text(),
        None if up => tr("Das Uni-Netz ist erreichbar, aber Moodle antwortet gerade nicht."),
        None => no_answer_text(),
    }
}


/// Opens the sign-in page of the Moodle at `address` through `access`, without signing in. Blocks; call it off the UI thread.
pub fn test(access: &Access, address: &str, relay: Option<&relay::Relay>) -> Result<(), String> {
    try_access(access, address, relay).map_err(|e| super::scrub_all(&e, &access.secrets()))
}

fn try_access(access: &Access, address: &str, relay: Option<&relay::Relay>) -> Result<(), String> {
    let site = super::Site::parse(address).map_err(|e| e.message())?;
    #[cfg(not(unix))]
    if let Access::OpenConnect { gateway } = access {
        return Err(windows_answer(gateway));
    }
    #[cfg(not(unix))]
    if matches!(access, Access::OpenVpn { .. }) {
        return Err(openvpn_windows_answer());
    }
    let relay = relay.or_else(|| match access {
        Access::WireGuard { .. } | Access::OpenConnect { .. } | Access::OpenVpn { .. } if load().as_ref() == Some(access) => relay::Relay::get(),
        Access::WireGuard { .. } | Access::OpenConnect { .. } | Access::OpenVpn { .. } => relay::Relay::trial(),
        Access::Proxy { .. } => None,
    });
    let route = route_for(access, relay).ok_or_else(|| tr("Schrumbi konnte keinen Zugang öffnen."))?;
    if route.fenced() {
        return Err(trouble(&route));
    }
    if super::site_fenced(&site) {
        return Err(super::Error::Offline.message());
    }
    let agent = super::agent(Duration::from_secs(20), !super::plain_http_ok(site.host()), Some(&route));
    match agent.get(&site.url("/login/index.php")).call() {
        Ok(r) if r.status().as_u16() < 500 => Ok(()),
        Ok(_) => Err(tr("Das Uni-Netz ist erreichbar, aber Moodle antwortet gerade nicht.")),
        Err(e) => Err(super::net(e, "", Some(&route)).message()),
    }
}
