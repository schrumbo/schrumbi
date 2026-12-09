//! A WireGuard file as universities hand it out: `[Interface]` and `[Peer]`, read leniently.
use std::net::IpAddr;

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::core::i18n::{tr, trf};

/// One WireGuard access. Keys never show up in a debug print.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireGuard {
    pub private_key: String,
    pub addresses: Vec<(IpAddr, u8)>,
    pub dns: Vec<IpAddr>,
    pub mtu: Option<u16>,
    pub peer_key: String,
    pub preshared_key: Option<String>,
    pub endpoint: String,
    pub allowed: Vec<(IpAddr, u8)>,
    pub keepalive: Option<u16>,
}

impl std::fmt::Debug for WireGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireGuard")
            .field("addresses", &self.addresses)
            .field("dns", &self.dns)
            .field("mtu", &self.mtu)
            .field("endpoint", &self.endpoint)
            .field("allowed", &self.allowed)
            .field("keepalive", &self.keepalive)
            .field("private_key", &"•••")
            .field("preshared_key", &self.preshared_key.as_ref().map(|_| "•••"))
            .finish_non_exhaustive()
    }
}

/// The 32 bytes behind a key written in base64.
pub fn key_bytes(text: &str) -> Option<[u8; 32]> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    raw.try_into().ok()
}

fn cidr(text: &str) -> Option<(IpAddr, u8)> {
    let (ip, bits) = match text.split_once('/') {
        Some((ip, bits)) => (ip.trim(), Some(bits.trim().parse::<u8>().ok()?)),
        None => (text.trim(), None),
    };
    let ip: IpAddr = ip.trim_start_matches('[').trim_end_matches(']').parse().ok()?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    let bits = bits.unwrap_or(max);
    (bits <= max).then_some((ip, bits))
}

fn endpoint_ok(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    !host.is_empty() && !host.contains(char::is_whitespace) && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// Whether `text` looks like a WireGuard file at all, before reading it closely.
pub fn looks_like(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("[interface]") && lower.contains("privatekey")
}

/// Reads a WireGuard file; comments, CRLF, a BOM, IPv6 and several addresses are fine. Errors are one plain sentence.
pub fn parse(text: &str) -> Result<WireGuard, String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut section = String::new();
    let mut peers = 0usize;
    let mut interfaces = 0usize;
    let (mut private_key, mut peer_key, mut endpoint) = (None, None, None);
    let mut preshared_key = None;
    let (mut addresses, mut dns, mut allowed) = (Vec::new(), Vec::new(), Vec::new());
    let (mut mtu, mut keepalive) = (None, None);
    for raw in text.lines() {
        let line = raw.split(['#', ';']).next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line.trim_matches(['[', ']']).trim().to_ascii_lowercase();
            match section.as_str() {
                "interface" => interfaces += 1,
                "peer" => peers += 1,
                _ => {}
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(tr("Das ist keine WireGuard-Datei."));
        };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        let list = || value.split(',').map(str::trim).filter(|s| !s.is_empty());
        match (section.as_str(), key.as_str()) {
            ("interface", "privatekey") if interfaces == 1 => private_key = Some(value.to_string()),
            ("interface", "address") if interfaces == 1 => {
                for item in list() {
                    addresses.push(cidr(item).ok_or_else(|| trf("Die Adresse „%@“ in der Datei stimmt nicht.", &[&item]))?);
                }
            }
            ("interface", "dns") if interfaces == 1 => dns.extend(list().filter_map(|d| d.parse::<IpAddr>().ok())),
            ("interface", "mtu") if interfaces == 1 => mtu = Some(value.parse::<u16>().ok().filter(|m| (576..=9000).contains(m)).ok_or_else(|| tr("Die Paketgröße (MTU) in der Datei stimmt nicht."))?),
            ("peer", "publickey") if peers == 1 => peer_key = Some(value.to_string()),
            ("peer", "presharedkey") if peers == 1 => preshared_key = Some(value.to_string()),
            ("peer", "endpoint") if peers == 1 => endpoint = Some(value.to_string()),
            ("peer", "allowedips") if peers == 1 => allowed.extend(list().filter_map(cidr)),
            ("peer", "persistentkeepalive") if peers == 1 => keepalive = if value.eq_ignore_ascii_case("off") { None } else { value.parse::<u16>().ok().filter(|k| *k > 0) },
            _ => {}
        }
    }
    if interfaces == 0 || peers == 0 {
        return Err(tr("Das ist keine WireGuard-Datei."));
    }
    let missing = |what: &str| trf("In der Datei fehlt „%@“.", &[&what]);
    let private_key = private_key.ok_or_else(|| missing("PrivateKey"))?;
    let peer_key = peer_key.ok_or_else(|| missing("PublicKey"))?;
    let endpoint = endpoint.ok_or_else(|| missing("Endpoint"))?;
    if addresses.is_empty() {
        return Err(missing("Address"));
    }
    if key_bytes(&private_key).is_none() || key_bytes(&peer_key).is_none() || preshared_key.as_deref().is_some_and(|k| key_bytes(k).is_none()) {
        return Err(tr("Ein Schlüssel in der Datei ist beschädigt."));
    }
    if !endpoint_ok(&endpoint) {
        return Err(trf("Die Serveradresse „%@“ in der Datei stimmt nicht.", &[&endpoint]));
    }
    Ok(WireGuard { private_key, addresses, dns, mtu, peer_key, preshared_key, endpoint, allowed, keepalive })
}
