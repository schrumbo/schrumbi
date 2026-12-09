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

const DROPPED: &[&str] = &[
    "up",
    "down",
    "route-up",
    "route-pre-down",
    "ipchange",
    "client-connect",
    "client-disconnect",
    "learn-address",
    "auth-user-pass-verify",
    "tls-verify",
    "plugin",
    "management",
    "management-client",
    "management-query-passwords",
    "management-hold",
    "management-client-auth",
    "management-external-key",
    "management-external-cert",
    "management-up-down",
    "management-log-cache",
    "management-forget-disconnect",
    "management-client-user",
    "management-client-group",
    "management-signal",
    "script-security",
    "setenv",
    "setenv-safe",
    "dev-node",
    "dev",
    "dev-type",
    "daemon",
    "log",
    "log-append",
    "syslog",
    "status",
    "writepid",
    "user",
    "group",
    "chroot",
    "cd",
    "auth-user-pass",
    "askpass",
    "auth-retry",
    "route-noexec",
    "ifconfig-noexec",
    "persist-tun",
    "up-delay",
    "up-restart",
    "down-pre",
    "dhcp-option",
    "dns",
    "dns-updown",
    "redirect-gateway",
    "block-outside-dns",
    "register-dns",
    "config",
    "iproute",
    "route-delay",
    "tmp-dir",
    "lladdr",
    "remap-usr1",
    "engine",
    "providers",
    "pkcs11-providers",
    "tls-export-cert",
    "genkey",
    "show-ciphers",
    "show-digests",
    "show-tls",
    "show-engines",
    "show-curves",
    "show-gateway",
    "show-net",
    "show-net-up",
    "show-pkcs11-ids",
];

const FILE_OPTIONS: &[&str] = &["ca", "capath", "cert", "key", "tls-auth", "tls-crypt", "tls-crypt-v2", "dh", "extra-certs", "crl-verify", "pkcs12", "secret", "auth-user-pass", "askpass"];

const SECRET_BLOCKS: &[&str] = &["key", "tls-auth", "tls-crypt", "tls-crypt-v2", "pkcs12", "secret", "auth-user-pass"];

/// Splits a line of an OpenVPN file the way OpenVPN does: spaces, quotes, backslashes and comments.
pub(crate) fn tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '#' | ';') if !started => break,
            (None, c) if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => current.push(c),
            (_, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            (_, c) => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

enum Item<'a> {
    Option { line: &'a str, words: Vec<String> },
    Block { open: &'a str, tag: String, body: Vec<&'a str>, close: Option<&'a str> },
}

fn open_tag(line: &str) -> Option<String> {
    let inner = line.trim().strip_prefix('<')?.strip_suffix('>')?;
    (!inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))).then(|| inner.to_ascii_lowercase())
}

fn scan(config: &str) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    let mut lines = config.lines();
    while let Some(line) = lines.next() {
        let Some(tag) = open_tag(line) else {
            items.push(Item::Option { line, words: tokens(line) });
            continue;
        };
        let closing = format!("</{tag}>");
        let mut body = Vec::new();
        let mut close = None;
        for inner in lines.by_ref() {
            if inner.trim().to_ascii_lowercase().starts_with(&closing) {
                close = Some(inner);
                break;
            }
            body.push(inner);
        }
        items.push(Item::Block { open: line, tag, body, close });
    }
    items
}

fn name(words: &[String]) -> String {
    words.first().map(|w| w.trim_start_matches('-').to_ascii_lowercase()).unwrap_or_default()
}

fn dropped(name: &str) -> bool {
    DROPPED.contains(&name)
}

/// Every option of the file, also those inside `<connection>` blocks, as its words.
fn options(items: &[Item<'_>]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Item::Option { words, .. } => out.push(words.clone()),
            Item::Block { tag, body, .. } if tag == "connection" => out.extend(body.iter().map(|l| tokens(l))),
            Item::Block { .. } => {}
        }
    }
    out
}

/// The user's file without every option that runs a program, changes the computer or reaches the management port.
pub(crate) fn filtered(config: &str) -> String {
    let mut out = String::new();
    let mut put = |line: &str| {
        out.push_str(line);
        out.push('\n');
    };
    for item in scan(config) {
        match item {
            Item::Option { line, words } => {
                if !dropped(&name(&words)) {
                    put(line);
                }
            }
            Item::Block { open, tag, body, close } => {
                if !dropped(&tag) {
                    put(open);
                    body.into_iter().chain(close).for_each(&mut put);
                }
            }
        }
    }
    out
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

/// The text OpenVPN gets on its standard input: the user's file, filtered, then Schrumbi's own lines.
pub(crate) fn assembled(config: &str, runtime: &Runtime<'_>) -> String {
    let mut out = filtered(config);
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
    out
}

/// The servers OpenVPN would connect to, in the order of the file: `remote` lines, also inside `<connection>` blocks.
pub(crate) fn remote_hosts(config: &str) -> Vec<String> {
    options(&scan(config)).into_iter().filter(|w| name(w) == "remote").filter_map(|w| w.get(1).cloned()).filter(|h| !h.is_empty()).collect()
}

/// Every host the file makes OpenVPN talk to: servers and proxies.
pub(crate) fn outer_hosts(config: &str) -> Vec<String> {
    options(&scan(config)).into_iter().filter(|w| matches!(name(w).as_str(), "remote" | "http-proxy" | "socks-proxy")).filter_map(|w| w.get(1).cloned()).filter(|h| !h.is_empty()).collect()
}

/// Whether the file asks for a name and password, with or without a file for them.
pub(crate) fn needs_login(config: &str) -> bool {
    scan(config).iter().any(|item| match item {
        Item::Option { words, .. } => name(words) == "auth-user-pass",
        Item::Block { tag, .. } => tag == "auth-user-pass",
    })
}

/// Whether the file holds a key or container that is probably protected by a password.
pub(crate) fn passwords(config: &str) -> bool {
    scan(config).iter().any(|item| match item {
        Item::Block { tag, body, .. } => tag == "pkcs12" || (tag == "key" && body.iter().any(|l| l.to_ascii_uppercase().contains("ENCRYPTED"))),
        Item::Option { .. } => false,
    })
}

/// Every line of the blocks that hold keys, so error texts can leave them out.
pub(crate) fn secret_lines(config: &str) -> Vec<String> {
    scan(config)
        .into_iter()
        .filter_map(|item| match item {
            Item::Block { tag, body, .. } if SECRET_BLOCKS.contains(&tag.as_str()) => Some(body),
            _ => None,
        })
        .flatten()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn references_files(config: &str) -> bool {
    scan(config).iter().any(|item| {
        let Item::Option { words, .. } = item else { return false };
        let option = name(words);
        let Some(argument) = words.get(1) else { return false };
        let inline = matches!(argument.to_ascii_lowercase().as_str(), "[inline]" | "[[inline]]");
        FILE_OPTIONS.contains(&option.as_str()) && !inline && !(option == "dh" && argument == "none")
    })
}

/// Reads an OpenVPN file as an access; files that point to other files and files without a server get one plain sentence.
pub(crate) fn detect(text: &str, file_name: Option<&str>) -> Detected {
    if references_files(text) {
        return Detected::Broken(tr("Diese OpenVPN-Datei verweist auf weitere Dateien. Lade bei deiner Uni bitte die Datei, in der alles enthalten ist."));
    }
    if remote_hosts(text).is_empty() {
        return Detected::Broken(tr("In dieser OpenVPN-Datei steht kein Server. Lade bei deiner Uni bitte die vollständige Datei."));
    }
    Detected::Ready(Access::OpenVpn { vpn: OpenVpn { name: file_name.unwrap_or_default().to_string(), config: text.to_string(), user: String::new(), password: String::new() } })
}
