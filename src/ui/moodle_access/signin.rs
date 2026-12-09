#![cfg_attr(not(unix), allow(dead_code))]
#[cfg(unix)]
use std::time::Duration;

use crate::core::moodle::access::{self, Access};
#[cfg(unix)]
use crate::core::moodle::access::{openconnect, openvpn};
#[cfg(unix)]
use crate::core::i18n::tr;

#[cfg(unix)]
const WITHIN: Duration = Duration::from_secs(120);

/// What the university asks the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Group { choices: Vec<String> },
    Code { label: String },
    Trust { pin: String, changed: bool },
}

/// Where a sign-in stands after one blocking step.
pub enum Turn {
    Ask(Option<Live>, Ask),
    Failed(String),
    /// The access was saved with `saved`; `result` is what the check of Moodle said.
    Signed { saved: bool, result: Result<(), String> },
}

/// A sign-in that waits for an answer; dropping it ends the program.
#[cfg(unix)]
pub enum Live {
    Connect(Box<openconnect::Login>),
    Vpn(Box<openvpn::Session>),
}

#[cfg(not(unix))]
pub struct Live;

#[cfg(unix)]
enum Next {
    Ask(openconnect::Ask),
    Failed(openconnect::Fail),
    Done(Option<openconnect::Cookie>),
}

#[cfg(unix)]
impl Live {
    fn start(access: &Access) -> Result<Live, String> {
        let io = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { e.to_string() } else { access::fail_text(&openconnect::Fail::NoGateway) };
        match access {
            Access::OpenConnect { gateway } => openconnect::login(gateway).map(|login| Live::Connect(Box::new(login))).map_err(io),
            Access::OpenVpn { vpn } => openvpn::login(vpn).map(|session| Live::Vpn(Box::new(session))).map_err(io),
            Access::WireGuard { .. } | Access::Proxy { .. } => Err(access::fail_text(&openconnect::Fail::NoGateway)),
        }
    }

    fn answer(&mut self, text: &str) {
        match self {
            Live::Connect(login) => login.answer(text),
            Live::Vpn(session) => session.answer(text),
        }
    }

    fn next(&mut self) -> Next {
        match self {
            Live::Connect(login) => match login.next(WITHIN) {
                openconnect::Step::Ask(ask) => Next::Ask(ask),
                openconnect::Step::Failed(fail) => Next::Failed(fail),
                openconnect::Step::Done(cookie) => Next::Done(Some(cookie)),
            },
            Live::Vpn(session) => match session.next(WITHIN) {
                openvpn::Step::Ask(ask) => Next::Ask(ask),
                openvpn::Step::Failed(fail) => Next::Failed(fail),
                openvpn::Step::Done => Next::Done(None),
            },
        }
    }
}

/// Starts or continues a sign-in for `access` and waits for what comes next; when it is through, the access is saved first and Moodle is checked through it. Blocks; call it off the UI thread.
#[cfg(unix)]
pub fn drive(live: Option<Live>, answer: Option<&str>, access: &Access, address: &str) -> Turn {
    let mut live = match live {
        Some(live) => live,
        None => match Live::start(access) {
            Ok(live) => live,
            Err(text) => return Turn::Failed(text),
        },
    };
    if let Some(text) = answer {
        live.answer(text);
    }
    match live.next() {
        Next::Ask(openconnect::Ask::Group { choices, .. }) => Turn::Ask(Some(live), Ask::Group { choices }),
        Next::Ask(openconnect::Ask::Code { label }) => Turn::Ask(Some(live), Ask::Code { label }),
        Next::Ask(openconnect::Ask::Trust { pin, changed }) => Turn::Ask(None, Ask::Trust { pin, changed }),
        Next::Failed(fail) => Turn::Failed(access::fail_text(&fail)),
        Next::Done(cookie) => {
            match (live, access, cookie) {
                (Live::Vpn(session), Access::OpenVpn { vpn }, _) => openvpn::adopt(vpn, *session),
                (Live::Connect(_), Access::OpenConnect { gateway }, Some(cookie)) => openconnect::remember(gateway, cookie),
                _ => {}
            }
            if access::save(access).is_err() {
                return Turn::Signed { saved: false, result: Err(tr("Speichern hat nicht geklappt.")) };
            }
            Turn::Signed { saved: true, result: access::test(access, address, None) }
        }
    }
}

#[cfg(not(unix))]
pub fn drive(_live: Option<Live>, _answer: Option<&str>, _access: &Access, _address: &str) -> Turn {
    Turn::Failed(access::system_wide_text())
}

/// What the university asked while Moodle was reached without the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    Code,
    Trust,
}

#[cfg(unix)]
fn pending_of(ask: Option<openconnect::Ask>) -> Option<Pending> {
    ask.map(|ask| if matches!(ask, openconnect::Ask::Trust { .. }) { Pending::Trust } else { Pending::Code })
}

/// The question the university asked for `access` while Moodle was reached without the person.
pub fn pending(access: &Access) -> Option<Pending> {
    #[cfg(unix)]
    return pending_of(access::pending_of(access));
    #[cfg(not(unix))]
    {
        let _ = access;
        None
    }
}

/// Like `pending`, for the access that is saved now.
pub fn pending_saved() -> Option<Pending> {
    #[cfg(unix)]
    return pending_of(access::saved_pending());
    #[cfg(not(unix))]
    None
}
