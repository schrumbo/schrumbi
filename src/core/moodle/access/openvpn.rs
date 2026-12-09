//! Moodle through an installed OpenVPN 2.7 or newer: the university's file is read, stripped of everything that could run a program
//! or touch the rest of the computer, and given to OpenVPN together with Schrumbi's own packet script and management socket.
//! Name, password, code, keys and the bridge token never appear on a command line.
#![cfg_attr(not(unix), allow(dead_code))]
use super::{Access, Detected, OpenVpn};
use crate::core::i18n::tr;

#[cfg(unix)]
mod run;
#[cfg(unix)]
pub use run::*;

const ALLOWED: &[&str] = &[
    "client", "proto", "remote", "remote-random", "resolv-retry", "nobind", "persist-key", "connect-retry", "connect-retry-max", "connect-timeout", "server-poll-timeout", "explicit-exit-notify", "ca", "cert", "key", "pkcs12", "tls-auth", "tls-crypt", "tls-crypt-v2",
    "key-direction", "tls-client", "remote-cert-tls", "remote-cert-ku", "remote-cert-eku", "verify-x509-name", "tls-version-min", "tls-version-max", "tls-cipher", "tls-ciphersuites", "tls-groups", "tls-cert-profile", "cipher", "ciphers", "data-ciphers",
    "data-ciphers-fallback", "ncp-ciphers", "auth", "comp-lzo", "compress", "allow-compression", "verb", "mute", "mute-replay-warnings", "reneg-sec", "reneg-bytes", "reneg-pkts", "tun-mtu", "tun-mtu-extra", "mssfix", "fragment", "link-mtu", "sndbuf", "rcvbuf",
    "float", "keepalive", "ping", "ping-restart", "ping-exit", "ping-timer-rem", "pull", "pull-filter", "route-nopull", "static-challenge", "http-proxy", "http-proxy-option", "socks-proxy", "port", "lport", "rport", "bind", "ifconfig-nowarn", "push-peer-info",
    "x509-username-field", "ns-cert-type", "inactive", "hand-window", "tran-window", "auth-token-user", "peer-fingerprint",
];

const CONNECTION_ALLOWED: &[&str] = &[
    "remote", "proto", "port", "rport", "lport", "bind", "nobind", "float", "connect-retry", "connect-retry-max", "connect-timeout", "explicit-exit-notify", "http-proxy", "http-proxy-option", "socks-proxy", "key-direction", "tls-auth", "tls-crypt", "tls-crypt-v2",
];

const BLOCKS: &[&str] = &["ca", "cert", "key", "tls-auth", "tls-crypt", "tls-crypt-v2", "pkcs12", "extra-certs", "peer-fingerprint", "connection"];

const CONNECTION_BLOCKS: &[&str] = &["tls-auth", "tls-crypt", "tls-crypt-v2"];

const INLINE_ONLY: &[&str] = &["ca", "cert", "key", "pkcs12", "tls-auth", "tls-crypt", "tls-crypt-v2"];

const FILE_OPTIONS: &[&str] = &["ca", "capath", "cert", "key", "tls-auth", "tls-crypt", "tls-crypt-v2", "dh", "extra-certs", "crl-verify", "pkcs12", "secret", "auth-user-pass", "askpass"];

const SECRET_BLOCKS: &[&str] = &["key", "tls-auth", "tls-crypt", "tls-crypt-v2", "pkcs12", "secret", "auth-user-pass"];

const LINE_LIMIT: usize = 250;

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Initial,
    Quoted,
    Unquoted,
    Single,
}

fn parse_line(line: &str, newline: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut parm = String::new();
    let mut state = State::Initial;
    let mut backslash = false;
    for c in line.chars().chain(newline.then_some('\n')).chain(Some('\0')) {
        if !backslash && c == '\\' && state != State::Single {
            backslash = true;
            continue;
        }
        let mut out = None;
        let mut done = false;
        match state {
            State::Initial if !is_space(c) && c != '\0' => {
                if matches!(c, ';' | '#') {
                    break;
                }
                if !backslash && c == '"' {
                    state = State::Quoted;
                } else if !backslash && c == '\'' {
                    state = State::Single;
                } else {
                    out = Some(c);
                    state = State::Unquoted;
                }
            }
            State::Initial => {}
            State::Unquoted if !backslash && (is_space(c) || c == '\0') => done = true,
            State::Quoted if !backslash && c == '"' => done = true,
            State::Single if c == '\'' => done = true,
            State::Unquoted | State::Quoted | State::Single => out = Some(c),
        }
        if done {
            words.push(std::mem::take(&mut parm));
            state = State::Initial;
        }
        out = out.filter(|c| *c != '\0');
        if backslash && out.is_some_and(|c| !(c == '\\' || c == '"' || is_space(c))) {
            return Vec::new();
        }
        backslash = false;
        parm.extend(out);
    }
    if state == State::Initial { words } else { Vec::new() }
}

/// Splits a line of an OpenVPN file exactly like OpenVPN's own reader: ASCII spaces, quotes that end a word, backslashes and comments; a line it would refuse has no words.
pub(crate) fn tokens(line: &str) -> Vec<String> {
    parse_line(line, true)
}

enum Item {
    Option(Vec<String>),
    Block { tag: String, body: Vec<String>, closed: bool },
    Connection(Vec<Item>),
}

struct Scan {
    items: Vec<Item>,
    safe: bool,
}

fn option_name(words: &[String]) -> &str {
    let first = words.first().map_or("", String::as_str);
    if first.len() >= 3 { first.strip_prefix("--").unwrap_or(first) } else { first }
}

fn inline_tag(words: &[String]) -> Option<&str> {
    let [word] = words else { return None };
    word.strip_prefix('<')?.strip_suffix('>')
}

fn suspicious(words: &[String]) -> bool {
    let name = option_name(words);
    let value = words.get(1).map_or(String::new(), |v| v.to_ascii_lowercase());
    words.first().is_some_and(|w| w.contains(['"', '\'']))
        || name == "ignore-unknown-option"
        || (name == "setenv" && value == "opt")
        || (name == "dev" && value.starts_with("tap"))
        || (name == "dev-type" && value == "tap")
}

fn parse_items(lines: &[(&str, bool)], nested: bool, safe: &mut bool) -> Vec<Item> {
    let mut items = Vec::new();
    let mut at = 0;
    while let Some(&(line, newline)) = lines.get(at) {
        at += 1;
        let words = parse_line(line, newline);
        if words.is_empty() {
            continue;
        }
        if !line.is_ascii() {
            *safe = false;
        }
        let Some(tag) = inline_tag(&words) else {
            if suspicious(&words) {
                *safe = false;
            }
            items.push(Item::Option(words));
            continue;
        };
        let tag = tag.to_string();
        let close = format!("</{tag}>");
        let mut body = Vec::new();
        let mut closed = false;
        while let Some(&(inner, _)) = lines.get(at) {
            at += 1;
            if inner.trim_start_matches(is_space).starts_with(&close) {
                closed = true;
                break;
            }
            body.push(inner);
        }
        if !closed {
            *safe = false;
        }
        if tag == "connection" && !nested {
            let inner: Vec<(&str, bool)> = body.iter().map(|l| (*l, true)).collect();
            items.push(Item::Connection(parse_items(&inner, true, safe)));
        } else {
            items.push(Item::Block { tag, body: body.into_iter().map(|l| l.trim_end_matches('\r').to_string()).collect(), closed });
        }
    }
    items
}

fn scan(config: &str) -> Scan {
    let text = config.strip_prefix('\u{feff}').unwrap_or(config);
    let mut lines: Vec<(&str, bool)> = text.split('\n').map(|l| (l, true)).collect();
    if let Some(last) = lines.last_mut() {
        last.1 = false;
    }
    if lines.last().is_some_and(|(l, _)| l.is_empty()) {
        lines.pop();
    }
    let mut safe = !text.contains('\0') && lines.iter().all(|(l, _)| l.len() < LINE_LIMIT);
    let items = parse_items(&lines, false, &mut safe);
    Scan { items, safe }
}

fn flat(items: &[Item]) -> Vec<&Item> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Item::Connection(inner) => out.extend(flat(inner)),
            other => out.push(other),
        }
    }
    out
}

fn word(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | '@' | '+' | '=' | ',' | '%' | '[' | ']')) { text.to_string() } else { quote(text) }
}

fn inline_form(text: Option<&String>) -> bool {
    text.is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "[inline]" | "[[inline]]"))
}

fn allowed_line(words: &[String], allowed: &[&str]) -> Option<String> {
    let name = option_name(words);
    if !allowed.contains(&name) || words.iter().any(|w| w.contains('\n')) {
        return None;
    }
    let keep = match name {
        _ if INLINE_ONLY.contains(&name) => inline_form(words.get(1)),
        "pull-filter" => words.get(1).is_some_and(|a| a != "accept"),
        "http-proxy" => words.get(3).is_none_or(|a| matches!(a.as_str(), "auto" | "auto-nct")),
        "socks-proxy" => words.len() <= 3,
        _ => true,
    };
    keep.then(|| std::iter::once(name.to_string()).chain(words.iter().skip(1).map(|w| word(w))).collect::<Vec<_>>().join(" "))
}

fn put(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

fn emit(items: &[Item], options: &[&str], blocks: &[&str], out: &mut String) {
    for item in items {
        match item {
            Item::Option(words) => {
                if let Some(line) = allowed_line(words, options) {
                    put(out, &line);
                }
            }
            Item::Block { tag, body, closed: true } if blocks.contains(&tag.as_str()) => {
                put(out, &format!("<{tag}>"));
                body.iter().for_each(|l| put(out, l));
                put(out, &format!("</{tag}>"));
            }
            Item::Block { .. } => {}
            Item::Connection(inner) => {
                put(out, "<connection>");
                emit(inner, CONNECTION_ALLOWED, CONNECTION_BLOCKS, out);
                put(out, "</connection>");
            }
        }
    }
}

/// The user's file reduced to the options a university file needs, rewritten line by line the way OpenVPN reads it; `None` when the file cannot be read with certainty.
pub(crate) fn filtered(config: &str) -> Option<String> {
    let scan = scan(config);
    let mut out = String::new();
    if !scan.safe {
        return None;
    }
    emit(&scan.items, ALLOWED, BLOCKS, &mut out);
    out.lines().all(|l| l.len() < LINE_LIMIT).then_some(out)
}

/// What is only known when OpenVPN starts.
pub(crate) struct Runtime<'a> {
    /// The program OpenVPN runs for packets: this executable.
    pub bridge_exe: &'a str,
    pub bridge_socket: &'a str,
    pub token: &'a str,
    /// Where Schrumbi listens for OpenVPN's management connection.
    pub management: &'a str,
    /// The file asks for a name and password.
    pub login: bool,
    /// OpenVPN may ask for a key's password.
    pub passwords: bool,
}

pub(crate) fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars().filter(|c| !matches!(c, '\n' | '\r')) {
        if matches!(c, '\\' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The text OpenVPN gets on its standard input: the user's file, filtered, then Schrumbi's own lines; `None` when the file cannot be read with certainty.
pub(crate) fn assembled(config: &str, runtime: &Runtime<'_>) -> Option<String> {
    let mut out = filtered(config)?;
    let mut add = |line: String| {
        out.push_str(&line);
        out.push('\n');
    };
    add("dev tun".into());
    add(format!("dev-node {}", quote(&format!("unix:{}", runtime.bridge_exe))));
    add("script-security 2".into());
    if let Some(noop) = ["/usr/bin/true", "/bin/true"].into_iter().find(|p| std::path::Path::new(p).is_file()) {
        add(format!("up {}", quote(noop)));
    }
    add(format!("setenv SCHRUMBI_BRIDGE_SOCKET {}", quote(runtime.bridge_socket)));
    add(format!("setenv SCHRUMBI_BRIDGE_TOKEN {}", quote(runtime.token)));
    add(format!("management {} unix", quote(runtime.management)));
    add("management-client".into());
    add("management-hold".into());
    if runtime.login || runtime.passwords {
        add("management-query-passwords".into());
    }
    if runtime.login {
        add("auth-user-pass".into());
        add("auth-retry interact".into());
    }
    add("auth-nocache".into());
    for ignored in ["redirect-gateway", "route-ipv6", "block-outside-dns"] {
        add(format!("pull-filter ignore \"{ignored}\""));
    }
    add("route-noexec".into());
    Some(out)
}

fn hosts(config: &str, names: &[&str]) -> Vec<String> {
    let scan = scan(config);
    flat(&scan.items)
        .into_iter()
        .filter_map(|item| match item {
            Item::Option(words) if names.contains(&option_name(words)) => words.get(1).cloned(),
            _ => None,
        })
        .filter(|h| !h.is_empty())
        .collect()
}

/// The servers OpenVPN would connect to, in the order of the file: `remote` lines, also inside `<connection>` blocks.
pub(crate) fn remote_hosts(config: &str) -> Vec<String> {
    hosts(config, &["remote"])
}

/// Every host the file makes OpenVPN talk to: servers and proxies.
pub(crate) fn outer_hosts(config: &str) -> Vec<String> {
    hosts(config, &["remote", "http-proxy", "socks-proxy"])
}

/// Whether the file asks for a name and password, with or without a file for them.
pub(crate) fn needs_login(config: &str) -> bool {
    flat(&scan(config).items).into_iter().any(|item| match item {
        Item::Option(words) => option_name(words) == "auth-user-pass",
        Item::Block { tag, .. } => tag == "auth-user-pass",
        Item::Connection(_) => false,
    })
}

/// Whether the file holds a key or container that is probably protected by a password.
pub(crate) fn passwords(config: &str) -> bool {
    flat(&scan(config).items).into_iter().any(|item| match item {
        Item::Block { tag, body, .. } => tag == "pkcs12" || (tag == "key" && body.iter().any(|l| l.to_ascii_uppercase().contains("ENCRYPTED"))),
        _ => false,
    })
}

/// Every line of the blocks that hold keys, so error texts can leave them out.
pub(crate) fn secret_lines(config: &str) -> Vec<String> {
    flat(&scan(config).items)
        .into_iter()
        .filter_map(|item| match item {
            Item::Block { tag, body, .. } if SECRET_BLOCKS.contains(&tag.as_str()) => Some(body),
            _ => None,
        })
        .flatten()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn references_files(config: &str) -> bool {
    flat(&scan(config).items).into_iter().any(|item| {
        let Item::Option(words) = item else { return false };
        let option = option_name(words);
        let Some(argument) = words.get(1) else { return false };
        FILE_OPTIONS.contains(&option) && !inline_form(Some(argument)) && !(option == "dh" && argument == "none")
    })
}

/// Reads an OpenVPN file as an access; files Schrumbi cannot read safely, files that point to other files and files without a server get one plain sentence.
pub(crate) fn detect(text: &str, file_name: Option<&str>) -> Detected {
    if !scan(text).safe || filtered(text).is_none() {
        return Detected::Broken(tr("Diese OpenVPN-Datei kann Schrumbi nicht sicher lesen. Lade bei deiner Uni bitte eine neue herunter."));
    }
    if references_files(text) {
        return Detected::Broken(tr("Diese OpenVPN-Datei verweist auf weitere Dateien. Lade bei deiner Uni bitte die Datei, in der alles enthalten ist."));
    }
    if remote_hosts(text).is_empty() {
        return Detected::Broken(tr("In dieser OpenVPN-Datei steht kein Server. Lade bei deiner Uni bitte die vollständige Datei."));
    }
    Detected::Ready(Access::OpenVpn { vpn: OpenVpn { name: file_name.unwrap_or_default().to_string(), config: text.to_string(), user: String::new(), password: String::new() } })
}
