//! Reaching Moodle through the university network: a WireGuard file or a proxy, kept inside Schrumbi.
//! Only Moodle traffic takes that way; the rest of the computer and of the app stays as it is.
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::core::i18n::{tr, trf};

#[cfg(unix)]
pub mod bridge;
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
        }
    }

    pub(crate) fn secrets(&self) -> Vec<String> {
        match self {
            Access::WireGuard { config, .. } => [Some(config.private_key.clone()), config.preshared_key.clone()].into_iter().flatten().collect(),
            Access::Proxy { proxy } => vec![proxy.password.clone()],
        }
    }

    /// The host Schrumbi itself connects to; the fence for driven instances looks at this one.
    fn outer_host(&self) -> String {
        match self {
            Access::WireGuard { config, .. } => config.endpoint.rsplit_once(':').map_or(config.endpoint.as_str(), |(h, _)| h).trim_start_matches('[').trim_end_matches(']').to_string(),
            Access::Proxy { proxy } => proxy.host.clone(),
        }
    }
}

/// VPN kinds that Schrumbi recognises but cannot use for Moodle alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsupported {
    OpenVpn,
    AnyConnect,
    Ipsec,
    WireGuardTcp,
}

impl Unsupported {
    /// The honest sentence for the card.
    pub fn message(self) -> String {
        match self {
            Unsupported::OpenVpn => tr("Das ist eine OpenVPN-Datei. OpenVPN geht nur für den ganzen Computer: Schalte das VPN deiner Uni wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst."),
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
    (rest.is_some() && creds.is_none() && !matches!(path, "" | "/")).then(|| tr("Das ist eine Webadresse, keine Proxy-Adresse. Eine Proxy-Adresse sieht so aus: proxy.uni-beispiel.de:3128."))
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
    if kind.is_none() && port.is_none() {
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

/// Works out what the user handed over: a WireGuard file, a proxy address, or a VPN kind that cannot work for Moodle alone.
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
        return Detected::Unsupported(Unsupported::OpenVpn);
    }
    if lower.contains("<anyconnectprofile") || (ext == "xml" && lower.contains("anyconnect")) || lower.contains("<hostentry>") {
        return Detected::Unsupported(Unsupported::AnyConnect);
    }
    let ipsec = matches!(ext.as_str(), "mobileconfig" | "sswan" | "pcf") || lower.contains("ikev2") || (lines.iter().any(|l| l.starts_with("conn ")) && lower.contains("leftauth"));
    if ipsec {
        return Detected::Unsupported(Unsupported::Ipsec);
    }
    if !text.trim().contains('\n') {
        if let Some(sentence) = web_address(text.trim()) {
            return Detected::Broken(sentence);
        }
        match proxy_from(text) {
            Some(Ok(proxy)) => return Detected::Ready(Access::Proxy { proxy }),
            Some(Err(e)) => return Detected::Broken(e),
            None => {}
        }
        let host = text.trim().to_ascii_lowercase();
        if !host.is_empty() && !host.contains(char::is_whitespace) && host.contains('.') {
            return Detected::Unsupported(Unsupported::AnyConnect);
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
        relay.set(match access {
            Some(Access::WireGuard { config, .. }) => Some(config.clone()),
            _ => None,
        });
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
        Access::Proxy { proxy } => Some(Route { proxy: ureq::Proxy::new(&proxy.url()).ok()?, outer: access.outer_host(), health: None }),
        Access::WireGuard { config, .. } => {
            let relay = relay?;
            relay.set(Some(config.clone()));
            let mut seen = RELAY_SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !seen.iter().any(|p| p == relay.password()) {
                seen.push(relay.password().to_string());
            }
            Some(Route { proxy: ureq::Proxy::new(&relay.proxy_url()).ok()?, outer: access.outer_host(), health: Some(relay.health.clone()) })
        }
    }
}

/// The way Moodle requests take right now; `None` means directly.
pub fn route() -> Option<Route> {
    let access = load()?;
    route_for(&access, if matches!(access, Access::WireGuard { .. }) { relay::Relay::get() } else { None })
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
        None if up => tr("Das Uni-Netz ist erreichbar, aber Moodle antwortet gerade nicht."),
        None => tr("Über das Uni-Netz kam gerade keine Antwort. Versuch es gleich noch einmal."),
    }
}


/// Opens the sign-in page of the Moodle at `address` through `access`, without signing in. Blocks; call it off the UI thread.
pub fn test(access: &Access, address: &str, relay: Option<&relay::Relay>) -> Result<(), String> {
    try_access(access, address, relay).map_err(|e| super::scrub_all(&e, &access.secrets()))
}

fn try_access(access: &Access, address: &str, relay: Option<&relay::Relay>) -> Result<(), String> {
    let site = super::Site::parse(address).map_err(|e| e.message())?;
    let relay = relay.or_else(|| match access {
        Access::WireGuard { .. } if load().as_ref() == Some(access) => relay::Relay::get(),
        Access::WireGuard { .. } => relay::Relay::trial(),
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
