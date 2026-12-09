mod signin;

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::Disableable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::motion::Soft;
use super::quick::Dismissed;
use super::theme::{Theme, font, iconsize, radius, space, tint};
use super::widgets::*;
use crate::core::i18n::{tr, trf};
use crate::core::moodle::access::external::{self, Found};
use crate::core::moodle::access::{self, Access, Detected};
use crate::core::moodle::account;
use signin::{Ask, Live, Turn};

const PAUSE: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, PartialEq)]
enum Aim {
    Paste,
    User,
    Address,
    Code,
    Primary,
    Other,
    Test,
    Root,
}

#[derive(Clone, PartialEq)]
enum Check {
    Idle,
    Running,
    Works,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Helper {
    OpenConnect,
    OpenVpn,
}

impl Helper {
    fn of(access: &Access) -> Option<Helper> {
        match access {
            Access::OpenConnect { .. } => Some(Helper::OpenConnect),
            Access::OpenVpn { .. } => Some(Helper::OpenVpn),
            Access::WireGuard { .. } | Access::Proxy { .. } => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Helper::OpenConnect => "OpenConnect",
            Helper::OpenVpn => "OpenVPN",
        }
    }

    fn find(self) -> Found {
        match self {
            Helper::OpenConnect => external::openconnect(),
            Helper::OpenVpn => external::openvpn(),
        }
    }

    fn brew(self, brew: &Path, upgrade: bool) -> std::io::Result<()> {
        match (self, upgrade) {
            (Helper::OpenConnect, false) => external::install_openconnect(brew),
            (Helper::OpenConnect, true) => external::upgrade_openconnect(brew),
            (Helper::OpenVpn, false) => external::install_openvpn(brew),
            (Helper::OpenVpn, true) => external::upgrade_openvpn(brew),
        }
    }

    fn guide(self) -> &'static str {
        match (self, cfg!(target_os = "macos")) {
            (Helper::OpenConnect, true) => external::OPENCONNECT_GUIDE_MAC,
            (Helper::OpenConnect, false) => external::OPENCONNECT_GUIDE_LINUX,
            (Helper::OpenVpn, true) => external::OPENVPN_GUIDE_MAC,
            (Helper::OpenVpn, false) => external::OPENVPN_GUIDE_LINUX,
        }
    }
}

struct Probed {
    helper: Helper,
    found: Found,
    brew: Option<PathBuf>,
}

#[derive(Clone)]
struct Signing {
    access: Access,
    address: String,
}

fn asks_login(access: &Access) -> bool {
    match access {
        Access::OpenConnect { .. } => true,
        Access::OpenVpn { vpn } => vpn.needs_login(),
        Access::WireGuard { .. } | Access::Proxy { .. } => false,
    }
}

/// The sheet: hand over a file or an address, connect, and from then on leave it alone.
pub struct MoodleAccess {
    paste: Entity<TextareaState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    address: Entity<InputState>,
    known_address: Option<String>,
    candidate: Option<Detected>,
    broken_shown: bool,
    typed: u64,
    replacing: bool,
    check: Check,
    prefill: Option<(String, String)>,
    aim: Option<Aim>,
    root: FocusHandle,
    primary: FocusHandle,
    other: FocusHandle,
    test: FocusHandle,
    keep: FocusHandle,
    paste_clear: bool,
    run: u64,
    code: Entity<InputState>,
    code_clear: bool,
    probed: Option<Probed>,
    installing: bool,
    signing: Option<Signing>,
    ask: Option<Ask>,
    picked: Option<usize>,
    live: Option<Live>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Dismissed> for MoodleAccess {}

/// Opens the sheet; `address` is the Moodle address when the page knows it.
pub fn open(address: Option<String>, window: &mut Window, cx: &mut App) {
    super::sheets::show_sheet(520., window, cx, move |window, cx| MoodleAccess::new(address, window, cx));
}

/// The quiet line under the sign-in card that leads to the sheet.
pub fn entry(address: String, t: &Theme) -> Div {
    let address = Some(address).filter(|a| !a.trim().is_empty());
    let (question, link) = if signin::waiting_saved() { (access::needs_you_text(), tr("Code eingeben")) } else { (tr("Moodle nur im Uni-Netz erreichbar?"), tr("Über das Uni-Netz verbinden")) };
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(space::XS))
        .mt(px(space::L))
        .text_size(px(font::CALLOUT))
        .child(div().text_color(t.secondary).child(question))
        .child(link_button("moodle-access-entry", link, t).on_click(move |_, window, cx| open(address.clone(), window, cx)))
}

impl MoodleAccess {
    fn new(address: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let paste = cx.new(|cx| TextareaState::new(window, cx).placeholder(if cfg!(unix) { tr("Adresse deines VPN-Zugangs oder Proxys, oder Inhalt der Datei") } else { tr("Proxy-Adresse oder Inhalt der WireGuard-Datei") }).auto_grow(2, 6));
        let user = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let address_field = cx.new(|cx| InputState::new(window, cx).placeholder(tr("moodle.uni-beispiel.de")));
        let code = cx.new(|cx| InputState::new(window, cx));
        let enter = |p: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                p.connect(false, cx);
            }
        };
        let subs = vec![
            cx.subscribe(&paste, |p, field, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    let text = field.read(cx).value().to_string();
                    p.detect_text(text, cx);
                }
            }),
            cx.subscribe(&user, enter),
            cx.subscribe(&password, enter),
            cx.subscribe(&address_field, enter),
            cx.subscribe(&code, |p, _: Entity<InputState>, e: &InputEvent, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    p.answer_code(cx);
                }
            }),
        ];
        let known_address = address.or_else(|| account::load().map(|a| a.site)).filter(|a| !a.trim().is_empty());
        if signin::waiting_saved() {
            cx.spawn(async move |p, cx| {
                let _ = p.update(cx, Self::sign_saved);
            })
            .detach();
        }
        Self {
            paste,
            user,
            password,
            address: address_field,
            known_address,
            candidate: None,
            broken_shown: false,
            typed: 0,
            replacing: false,
            check: Check::Idle,
            prefill: None,
            aim: Some(if access::load().is_some() { Aim::Primary } else { Aim::Paste }),
            root: cx.focus_handle(),
            primary: cx.focus_handle(),
            other: cx.focus_handle(),
            test: cx.focus_handle(),
            keep: cx.focus_handle(),
            paste_clear: false,
            run: 0,
            code,
            code_clear: false,
            probed: None,
            installing: false,
            signing: None,
            ask: None,
            picked: None,
            live: None,
            _subs: subs,
        }
    }

    fn detect_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.typed += 1;
        self.broken_shown = false;
        self.check = Check::Idle;
        if text.trim().is_empty() {
            self.candidate = None;
            cx.notify();
            return;
        }
        let found = access::detect(&text, None);
        if let Detected::Broken(_) = found {
            let typed = self.typed;
            cx.spawn(async move |p, cx| {
                cx.background_executor().timer(PAUSE).await;
                let _ = p.update(cx, |p, cx| {
                    if p.typed == typed {
                        p.broken_shown = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.take(found, cx);
    }

    fn clear_sign(&mut self) {
        self.live = None;
        self.ask = None;
        self.signing = None;
        self.picked = None;
    }

    fn probe(&mut self, helper: Helper, cx: &mut Context<Self>) {
        if !cfg!(unix) || self.probed.as_ref().is_some_and(|p| p.helper == helper && matches!(p.found, Found::Ready { .. })) {
            return;
        }
        self.probed = None;
        let task = cx.background_spawn(async move { (helper.find(), external::homebrew()) });
        cx.spawn(async move |p, cx| {
            let (found, brew) = task.await;
            let _ = p.update(cx, |p, cx| {
                p.probed = Some(Probed { helper, found, brew });
                if let Some(Detected::Ready(access)) = p.candidate.clone()
                    && Helper::of(&access) == Some(helper)
                {
                    p.aim = p.gateway_aim(&access, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn gateway_aim(&self, access: &Access, cx: &App) -> Option<Aim> {
        if !cfg!(unix) {
            return Some(Aim::Other);
        }
        let probed = self.probed.as_ref().filter(|p| Some(p.helper) == Helper::of(access))?;
        let ask_address = self.known_address.is_none() && self.address.read(cx).value().trim().is_empty();
        Some(match probed.found {
            Found::Ready { .. } if asks_login(access) => Aim::User,
            Found::Ready { .. } if ask_address => Aim::Address,
            _ => Aim::Primary,
        })
    }

    fn take(&mut self, found: Detected, cx: &mut Context<Self>) {
        self.clear_sign();
        let ask_address = self.known_address.is_none() && self.address.read(cx).value().trim().is_empty();
        if let Detected::Ready(access) = &found
            && let Some(helper) = Helper::of(access)
        {
            self.prefill = Some((String::new(), String::new()));
            self.probe(helper, cx);
        }
        self.aim = match &found {
            Detected::Ready(access) if Helper::of(access).is_some() => self.gateway_aim(access, cx),
            Detected::Ready(_) if ask_address => Some(Aim::Address),
            Detected::Ready(Access::Proxy { proxy }) if proxy.user.is_empty() => Some(Aim::User),
            Detected::Ready(_) => Some(Aim::Primary),
            Detected::Unsupported(_) => Some(Aim::Other),
            Detected::Broken(_) => self.aim,
        };
        if let Detected::Ready(Access::Proxy { proxy }) = &found {
            self.prefill = Some((proxy.user.clone(), proxy.password.clone()));
        }
        self.candidate = Some(found);
        self.check = Check::Idle;
        cx.notify();
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        super::platform::choose_file(cx, move |path: PathBuf, cx| {
            let _ = me.update(cx, |p, cx| p.read(path, cx));
        });
    }

    fn dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        if let Some(path) = paths.paths().first().cloned() {
            self.read(path, cx);
        }
    }

    fn read(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.typed += 1;
        let typed = self.typed;
        let task = cx.background_spawn(async move { access::read_file(&path) });
        cx.spawn(async move |p, cx| {
            let found = task.await;
            let _ = p.update(cx, |p, cx| {
                if p.typed == typed {
                    p.broken_shown = true;
                    p.aim = Some(Aim::Paste);
                    p.take(found, cx);
                }
            });
        })
        .detach();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.clear_sign();
        self.candidate = None;
        self.check = Check::Idle;
        self.broken_shown = false;
        self.aim = Some(Aim::Paste);
        self.prefill = Some((String::new(), String::new()));
        self.paste_clear = true;
        cx.notify();
    }

    fn ready(&self, cx: &App) -> Option<Access> {
        match &self.candidate {
            Some(Detected::Ready(Access::Proxy { proxy })) => {
                let mut proxy = proxy.clone();
                proxy.user = self.user.read(cx).value().trim().to_string();
                proxy.password = self.password.read(cx).value().to_string();
                Some(Access::Proxy { proxy })
            }
            Some(Detected::Ready(Access::OpenConnect { gateway })) => {
                let mut gateway = gateway.clone();
                gateway.user = self.user.read(cx).value().trim().to_string();
                gateway.password = self.password.read(cx).value().to_string();
                Some(Access::OpenConnect { gateway })
            }
            Some(Detected::Ready(Access::OpenVpn { vpn })) => {
                let mut vpn = vpn.clone();
                if vpn.needs_login() {
                    vpn.user = self.user.read(cx).value().trim().to_string();
                    vpn.password = self.password.read(cx).value().to_string();
                }
                Some(Access::OpenVpn { vpn })
            }
            Some(Detected::Ready(a)) => Some(a.clone()),
            _ => None,
        }
    }

    fn moodle_address(&self, cx: &App) -> Option<String> {
        self.known_address.clone().or_else(|| Some(self.address.read(cx).value().trim().to_string()).filter(|a| !a.is_empty()))
    }

    fn connect(&mut self, anyway: bool, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(candidate) = self.ready(cx) else { return };
        let address = self.moodle_address(cx);
        if address.is_none() && !anyway {
            self.check = Check::Failed(tr("Gib die Moodle-Adresse ein, dann kann Schrumbi die Verbindung prüfen."));
            self.aim = Some(Aim::Address);
            cx.notify();
            return;
        }
        if !anyway && Helper::of(&candidate).is_some() {
            if let Some(address) = address {
                self.signing = Some(Signing { access: candidate, address });
                self.advance(None, cx);
            }
            return;
        }
        self.run += 1;
        let run = self.run;
        self.check = Check::Running;
        self.aim = Some(Aim::Root);
        cx.notify();
        let task = cx.background_spawn(async move {
            if !anyway && let Some(address) = &address {
                access::test(&candidate, address, None)?;
            }
            access::save(&candidate).map_err(|_| tr("Schrumbi konnte den Zugang nicht speichern."))
        });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if p.run != run {
                    return;
                }
                match result {
                    Ok(()) => {
                        p.check = if anyway { Check::Idle } else { Check::Works };
                        p.candidate = None;
                        p.replacing = false;
                        p.paste_clear = true;
                        if super::moodle_page::signed_in(cx) {
                            super::moodle_page::with_page(cx, super::moodle_page::MoodlePage::refresh);
                        }
                    }
                    Err(e) => p.check = Check::Failed(e),
                }
                p.aim = Some(Aim::Primary);
                cx.notify();
            });
        })
        .detach();
    }

    fn advance(&mut self, answer: Option<String>, cx: &mut Context<Self>) {
        let Some(signing) = self.signing.clone() else { return };
        self.run += 1;
        let run = self.run;
        self.check = Check::Running;
        self.aim = Some(Aim::Root);
        cx.notify();
        let live = self.live.take();
        let task = cx.background_spawn(async move { signin::drive(live, answer.as_deref(), &signing.access, &signing.address) });
        cx.spawn(async move |p, cx| {
            let turn = task.await;
            let _ = p.update(cx, |p, cx| {
                if p.run == run {
                    p.turned(turn, cx);
                }
            });
        })
        .detach();
    }

    fn turned(&mut self, turn: Turn, cx: &mut Context<Self>) {
        self.picked = None;
        match turn {
            Turn::Ask(live, ask) => {
                self.live = live;
                self.check = Check::Idle;
                self.aim = Some(if matches!(ask, Ask::Code { .. }) { Aim::Code } else { Aim::Primary });
                self.ask = Some(ask);
            }
            Turn::Failed(text) => {
                self.clear_sign();
                self.check = Check::Failed(text);
                self.aim = Some(Aim::Primary);
            }
            Turn::Signed { saved, result } => {
                self.clear_sign();
                if saved {
                    self.candidate = None;
                    self.replacing = false;
                    self.paste_clear = true;
                    if super::moodle_page::signed_in(cx) {
                        super::moodle_page::with_page(cx, super::moodle_page::MoodlePage::refresh);
                    }
                }
                self.check = match result {
                    Ok(()) => Check::Works,
                    Err(e) => Check::Failed(e),
                };
                self.aim = Some(Aim::Primary);
            }
        }
        cx.notify();
    }

    fn sign_saved(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(saved) = access::load().filter(|a| Helper::of(a).is_some()) else { return };
        let Some(address) = self.moodle_address(cx) else {
            self.check = Check::Failed(tr("Gib die Moodle-Adresse ein, dann kann Schrumbi die Verbindung prüfen."));
            self.aim = Some(Aim::Address);
            cx.notify();
            return;
        };
        self.clear_sign();
        self.signing = Some(Signing { access: saved, address });
        self.advance(None, cx);
    }

    fn pick(&mut self, at: usize, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(choice) = (match &self.ask {
            Some(Ask::Group { choices }) => choices.get(at).cloned(),
            _ => None,
        }) else {
            return;
        };
        if let Some(Signing { access: Access::OpenConnect { gateway }, .. }) = &mut self.signing {
            gateway.group.clone_from(&choice);
        }
        self.picked = Some(at);
        self.advance(Some(choice), cx);
    }

    fn answer_code(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running || !matches!(self.ask, Some(Ask::Code { .. })) {
            return;
        }
        let code = self.code.read(cx).value().trim().to_string();
        if code.is_empty() {
            return;
        }
        self.code_clear = true;
        self.advance(Some(code), cx);
    }

    fn trust(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(Ask::Trust { pin, .. }) = self.ask.clone() else { return };
        if let Some(Signing { access: Access::OpenConnect { gateway }, .. }) = &mut self.signing {
            gateway.pin = pin;
        }
        self.advance(None, cx);
    }

    fn cancel_ask(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        self.run += 1;
        self.clear_sign();
        self.check = Check::Idle;
        self.code_clear = true;
        self.aim = Some(Aim::Primary);
        cx.notify();
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        self.replacing = false;
        self.candidate = None;
        self.aim = Some(Aim::Primary);
        cx.notify();
    }

    fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.signing.is_some() && (self.ask.is_some() || self.check == Check::Running) {
            self.run += 1;
            self.clear_sign();
            self.check = Check::Idle;
            self.code_clear = true;
            self.aim = Some(Aim::Primary);
            cx.notify();
            return true;
        }
        if self.replacing && self.check != Check::Running {
            self.keep(cx);
            return true;
        }
        false
    }

    fn install(&mut self, helper: Helper, brew: PathBuf, upgrade: bool, cx: &mut Context<Self>) {
        if self.installing {
            return;
        }
        self.installing = true;
        self.check = Check::Idle;
        cx.notify();
        let task = cx.background_spawn(async move { helper.brew(&brew, upgrade).map_err(|_| ()) });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                p.installing = false;
                match result {
                    Ok(()) => {
                        p.probed = None;
                        p.probe(helper, cx);
                    }
                    Err(()) => {
                        p.check = Check::Failed(if upgrade { tr("Das Aktualisieren hat nicht geklappt. Versuch es noch einmal.") } else { tr("Das Installieren hat nicht geklappt. Versuch es noch einmal.") });
                        p.aim = Some(Aim::Primary);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_saved(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(saved) = access::load() else { return };
        let Some(address) = self.moodle_address(cx) else {
            self.check = Check::Failed(tr("Gib die Moodle-Adresse ein, dann kann Schrumbi die Verbindung prüfen."));
            self.aim = Some(Aim::Address);
            cx.notify();
            return;
        };
        self.run += 1;
        let run = self.run;
        self.check = Check::Running;
        self.aim = Some(Aim::Root);
        cx.notify();
        let task = cx.background_spawn(async move { access::test(&saved, &address, None) });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if p.run == run {
                    p.check = match result {
                        Ok(()) => Check::Works,
                        Err(e) => Check::Failed(e),
                    };
                    p.aim = Some(Aim::Test);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        self.run += 1;
        self.clear_sign();
        self.check = Check::Idle;
        self.replacing = false;
        self.candidate = None;
        self.aim = Some(Aim::Paste);
        let task = cx.background_spawn(async move { access::forget() });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if result.is_err() {
                    p.check = Check::Failed(tr("Schrumbi konnte den Zugang nicht entfernen."));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn undo_remove(&mut self, cx: &mut Context<Self>) {
        if self.check == Check::Running {
            return;
        }
        let Some(old) = access::removed() else { return };
        self.run += 1;
        self.candidate = None;
        self.check = Check::Idle;
        self.aim = Some(Aim::Primary);
        let task = cx.background_spawn(async move { access::save(&old) });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if result.is_err() {
                    p.check = Check::Failed(tr("Schrumbi konnte den Zugang nicht speichern."));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn header(&self, t: &Theme) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(div().flex().items_center().gap(px(space::S)).child(icon("shield-check", iconsize::L, t.accent)).child(div().text_size(px(font::TITLE3)).font_weight(FontWeight::BOLD).child(tr("Moodle über das Uni-Netz"))))
            .child(div().text_color(t.secondary).child(tr("Ist Moodle nur auf dem Campus oder mit VPN erreichbar? Dann kann Schrumbi das VPN deiner Uni nutzen – nur für Moodle. Alles andere auf deinem Computer bleibt, wie es ist.")))
    }

    fn notice(text: String, icon_name: &'static str, color: Hsla, t: &Theme) -> Div {
        div().flex().items_start().gap(px(space::S)).text_size(px(font::CALLOUT)).text_color(t.ink).child(icon(icon_name, iconsize::S, color).flex_none()).child(div().flex_1().min_w_0().child(text))
    }

    fn check_line(&self, t: &Theme) -> Option<Div> {
        match &self.check {
            Check::Works => Some(Self::notice(tr("Klappt – Moodle antwortet."), "circle-check", t.green, t)),
            Check::Failed(e) => Some(Self::notice(e.clone(), "triangle-alert", t.orange, t)),
            _ => None,
        }
    }

    fn drop_zone(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let accent = t.accent;
        let wash = t.content.blend(accent.opacity(tint::DROP_ZONE));
        div()
            .id("moodle-access-drop")
            .soft(t.ink.opacity(tint::HOVER_ROW), radius::CARD)
            .key_nav()
            .cursor_pointer()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(space::XS))
            .p(px(space::L))
            .rounded(px(radius::CARD))
            .border_1()
            .border_dashed()
            .border_color(t.separator)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent).bg(wash))
            .on_drop(cx.listener(|p, paths: &ExternalPaths, _, cx| p.dropped(paths, cx)))
            .on_click(cx.listener(|p, _, _, cx| p.choose(cx)))
            .child(icon("file-up", iconsize::L, t.secondary))
            .child(div().text_color(t.ink).child(if cfg!(unix) { tr("VPN-Datei hierher ziehen") } else { tr("WireGuard-Datei (.conf) hierher ziehen") }))
            .child(div().text_size(px(font::CALLOUT)).text_color(accent).child(tr("Datei auswählen…")))
    }

    fn quiet(&self, text: String, lead: Button, t: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(space::M))
            .child(div().p(px(space::M)).rounded(px(radius::CONTROL)).bg(t.ink.opacity(tint::QUIET_BOX)).child(Self::notice(text, "info", t.secondary, t)))
            .child(div().flex().gap(px(space::M)).child(lead).child(Button::new("moodle-access-back").label(tr("Zurück")).disabled(self.installing).on_click(cx.listener(|p, _, _, cx| p.back(cx)))))
    }

    fn guide_button(helper: Helper) -> Button {
        let url = helper.guide();
        Button::new("moodle-access-guide").primary().label(tr("Anleitung öffnen")).on_click(move |_, _, cx| {
            if !crate::core::drive::fenced("open", url) {
                cx.open_url(url);
            }
        })
    }

    fn labeled(label: String, input: &Entity<InputState>, off: bool, t: &Theme) -> Div {
        div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(label)).child(Input::new(input).disabled(off))
    }

    fn connect_row(&self, show_anyway: bool, t: &Theme, cx: &mut Context<Self>) -> Div {
        let running = self.check == Check::Running;
        let failed = matches!(self.check, Check::Failed(_));
        let first = access::load().is_none();
        div()
            .flex()
            .items_center()
            .gap(px(space::M))
            .child(Button::new("moodle-access-connect").primary().label(if failed { tr("Erneut versuchen") } else { tr("Verbinden") }).track_focus(&self.primary).loading(running).disabled(running).on_click(cx.listener(|p, _, _, cx| p.connect(false, cx))))
            .child(Button::new("moodle-access-back").label(tr("Zurück")).disabled(running).on_click(cx.listener(|p, _, _, cx| p.back(cx))))
            .when(show_anyway && failed && first, |d| d.child(link_button("moodle-access-anyway", tr("Trotzdem speichern"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|p, _, _, cx| p.connect(true, cx)))))
    }

    fn ask_panel(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let ask = self.ask.as_ref()?;
        let running = self.check == Check::Running;
        let title = |text: String| div().font_weight(FontWeight::MEDIUM).text_color(t.ink).child(text);
        let cancel = |label: String| Button::new("moodle-access-cancel").label(label).disabled(running).on_click(cx.listener(|p, _, _, cx| p.cancel_ask(cx)));
        let panel = div().flex().flex_col().gap(px(space::M));
        Some(match ask {
            Ask::Group { choices } => panel.child(title(tr("Deine Uni bietet mehrere Zugänge an. Welchen nutzt du?"))).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(space::M))
                    .children(choices.iter().enumerate().map(|(i, choice)| {
                        Button::new(("moodle-access-group", i)).label(choice.clone()).when(i == 0, |b| b.primary().track_focus(&self.primary)).loading(running && self.picked == Some(i)).disabled(running).on_click(cx.listener(move |p, _, _, cx| p.pick(i, cx)))
                    }))
                    .child(cancel(tr("Abbrechen"))),
            ),
            Ask::Code { label } => panel
                .child(title(tr("Deine Uni fragt nach einem Code.")))
                .when(!label.trim().is_empty(), |d| d.child(caption(trf("Frage der Uni: „%@“", &[&label]), t)))
                .child(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Code"))).child(Input::new(&self.code).disabled(running)))
                .child(div().flex().items_center().gap(px(space::M)).child(Button::new("moodle-access-code").primary().label(tr("Weiter")).loading(running).disabled(running).on_click(cx.listener(|p, _, _, cx| p.answer_code(cx)))).child(cancel(tr("Abbrechen")))),
            Ask::Trust { changed, .. } => {
                let text = if *changed { tr("Der Zugang deiner Uni sieht anders aus als beim letzten Mal. Das passiert, wenn die Uni etwas erneuert hat.") } else { tr("Schrumbi kann nicht prüfen, ob das wirklich der Zugang deiner Uni ist. Wenn die Adresse von deiner Uni stammt und richtig geschrieben ist, kannst du ihm vertrauen.") };
                let leave = Button::new("moodle-access-distrust").label(tr("Nicht verbinden")).disabled(running).on_click(cx.listener(|p, _, _, cx| p.cancel_ask(cx)));
                let trust = Button::new("moodle-access-trust").label(if *changed { tr("Wieder vertrauen") } else { tr("Vertrauen") }).loading(running).disabled(running).on_click(cx.listener(|p, _, _, cx| p.trust(cx)));
                let (leave, trust) = if *changed { (leave.primary().track_focus(&self.primary), trust) } else { (leave, trust.primary().track_focus(&self.primary)) };
                panel.child(div().p(px(space::M)).rounded(px(radius::CONTROL)).bg(t.ink.opacity(tint::QUIET_BOX)).child(Self::notice(text, "shield-check", t.secondary, t))).child(div().flex().items_center().gap(px(space::M)).child(leave).child(trust))
            }
        })
    }

    fn gateway(&self, access: &Access, t: &Theme, cx: &mut Context<Self>) -> Div {
        if !cfg!(unix) {
            let text = match access {
                Access::OpenConnect { gateway } => access::windows_answer(gateway),
                _ => access::openvpn_windows_answer(),
            };
            return self.quiet(text, Button::new("moodle-access-other").label(tr("Andere Datei wählen…")).track_focus(&self.other).on_click(cx.listener(|p, _, _, cx| p.choose(cx))), t, cx);
        }
        let Some(helper) = Helper::of(access) else { return div() };
        let Some(probed) = self.probed.as_ref().filter(|p| p.helper == helper) else { return div() };
        let busy = self.installing;
        let failed = matches!(self.check, Check::Failed(_));
        match &probed.found {
            Found::Ready { .. } => self.sign_form(access, t, cx),
            Found::Missing { brew: Some(brew) } => {
                let brew = brew.clone();
                let lead = Button::new("moodle-access-install").primary().label(if failed { tr("Erneut versuchen") } else { tr("Installieren") }).track_focus(&self.primary).loading(busy).disabled(busy).on_click(cx.listener(move |p, _, _, cx| p.install(helper, brew.clone(), false, cx)));
                self.quiet(trf("Für diesen Zugang braucht Schrumbi das Hilfsprogramm %@.", &[&helper.name()]), lead, t, cx).child(caption(tr("Schrumbi installiert es selbst. Das dauert ein paar Minuten."), t)).children(self.check_line(t))
            }
            Found::Missing { brew: None } => {
                let text = trf("Für diesen Zugang braucht Schrumbi das Hilfsprogramm %@. Es geht auch ohne: Schalte das VPN deiner Uni wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst.", &[&helper.name()]);
                self.quiet(text, Self::guide_button(helper).track_focus(&self.primary), t, cx)
            }
            Found::TooOld { .. } => {
                match probed.brew.clone() {
                    Some(brew) => {
                        let lead = Button::new("moodle-access-upgrade").primary().label(if failed { tr("Erneut versuchen") } else { tr("Aktualisieren") }).track_focus(&self.primary).loading(busy).disabled(busy).on_click(cx.listener(move |p, _, _, cx| p.install(helper, brew.clone(), true, cx)));
                        self.quiet(trf("Das Hilfsprogramm %@ ist veraltet. Schrumbi kann es aktualisieren.", &[&helper.name()]), lead, t, cx).children(self.check_line(t))
                    }
                    None => self.quiet(trf("Das Hilfsprogramm %@ ist veraltet. In der Anleitung steht, wie du es aktualisierst.", &[&helper.name()]), Self::guide_button(helper).track_focus(&self.primary), t, cx),
                }
            }
        }
    }

    fn sign_form(&self, access: &Access, t: &Theme, cx: &mut Context<Self>) -> Div {
        if let Some(panel) = self.ask_panel(t, cx) {
            return panel;
        }
        let running = self.check == Check::Running;
        let login = asks_login(access);
        let sentence = match access {
            Access::OpenConnect { gateway } => trf("Das ist ein Zugang für %@. Schrumbi öffnet ihn selbst, nur für Moodle. Dafür fehlen noch dein Uni-Benutzername und dein Passwort.", &[&gateway.protocol.label()]),
            _ if login => tr("Das ist eine OpenVPN-Datei. Schrumbi öffnet sie selbst, nur für Moodle. Dafür fehlen noch dein Uni-Benutzername und dein Passwort."),
            _ => tr("Das ist eine OpenVPN-Datei. Schrumbi öffnet sie selbst, nur für Moodle."),
        };
        let mut body = div().flex().flex_col().gap(px(space::M)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(sentence));
        if login {
            body = body.child(div().flex().gap(px(space::M)).child(Self::labeled(tr("Benutzername"), &self.user, running, t).flex_1()).child(Self::labeled(tr("Passwort"), &self.password, running, t).flex_1()));
        }
        if self.known_address.is_none() {
            body = body.child(Self::labeled(tr("Moodle-Adresse"), &self.address, running, t));
        }
        body.children(self.check_line(t)).child(self.connect_row(false, t, cx))
    }

    fn setup(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col().gap(px(space::M));
        let footer: Vec<Div> = match &self.candidate {
            Some(Detected::Unsupported(_)) => Vec::new(),
            _ if cfg!(unix) => vec![caption(tr("Nutzt deine Uni eduVPN? Dann lade auf der eduVPN-Seite deiner Uni eine WireGuard-Datei herunter und zieh sie hierher. Mehr braucht es nicht."), t), caption(tr("IPsec? Das geht nur für den ganzen Computer: Schalte das VPN wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst."), t)],
            _ => vec![caption(tr("OpenVPN, Cisco AnyConnect oder IPsec? Das geht nur für den ganzen Computer: Schalte das VPN wie gewohnt ein, dann erreicht Schrumbi Moodle von selbst."), t), caption(tr("Nutzt deine Uni eduVPN? Dann lade auf der eduVPN-Seite deiner Uni eine WireGuard-Datei herunter und zieh sie hierher. Mehr braucht es nicht."), t)],
        };
        let running = self.check == Check::Running;
        match &self.candidate {
            Some(Detected::Ready(found)) => {
                body = body.child(Self::notice(found.summary(), "circle-check", t.green, t));
                if Helper::of(found).is_some() {
                    body = body.child(self.gateway(found, t, cx));
                } else {
                    if matches!(found, Access::Proxy { .. }) {
                        body = body
                            .child(div().flex().gap(px(space::M)).child(Self::labeled(tr("Benutzername"), &self.user, running, t).flex_1()).child(Self::labeled(tr("Passwort"), &self.password, running, t).flex_1()))
                            .child(caption(tr("Nur nötig, wenn der Proxy eine Anmeldung verlangt."), t));
                    }
                    if self.known_address.is_none() {
                        body = body.child(Self::labeled(tr("Moodle-Adresse"), &self.address, running, t));
                    }
                    body = body.children(self.check_line(t)).child(self.connect_row(true, t, cx));
                }
            }
            Some(Detected::Unsupported(kind)) => {
                body = body.child(self.quiet(kind.message(), Button::new("moodle-access-other").label(tr("Andere Datei wählen…")).track_focus(&self.other).on_click(cx.listener(|p, _, _, cx| p.choose(cx))), t, cx));
            }
            _ => {
                let broken = match &self.candidate {
                    Some(Detected::Broken(why)) if self.broken_shown => Some(why.clone()),
                    _ => None,
                };
                let drop_caption = if cfg!(unix) { tr("Die Datei bekommst du beim Rechenzentrum deiner Uni. Es geht mit WireGuard, OpenVPN und Cisco AnyConnect.") } else { tr("Die Datei bekommst du beim Rechenzentrum deiner Uni.") };
                body = body
                    .child(div().flex().flex_col().gap(px(space::XS)).child(self.drop_zone(t, cx)).child(caption(drop_caption, t)))
                    .child(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Oder einfügen"))).child(Textarea::new(&self.paste)))
                    .children(broken.map(|why| Self::notice(why, "info", t.secondary, t)));
                if self.replacing {
                    body = body.child(div().flex().child(Button::new("moodle-access-keep").label(tr("Abbrechen")).track_focus(&self.keep).on_click(cx.listener(|p, _, _, cx| p.keep(cx)))));
                }
            }
        }
        body.children(footer)
    }

    fn saved(&self, saved: &Access, t: &Theme, cx: &mut Context<Self>) -> Div {
        let running = self.check == Check::Running;
        let signed_in = super::moodle_page::signed_in(cx);
        let needs_you = self.ask.is_none() && Helper::of(saved).is_some() && (signin::waiting(saved) || matches!(&self.check, Check::Failed(e) if *e == access::needs_you_text()));
        let signing = self.signing.is_some();
        let remove = if running {
            div().text_size(px(font::CALLOUT)).text_color(t.accent_text).opacity(tint::DISABLED).child(tr("Entfernen")).into_any_element()
        } else {
            link_button("moodle-access-remove", tr("Entfernen"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|p, _, _, cx| p.remove(cx))).into_any_element()
        };
        let actions = self.ask_panel(t, cx).unwrap_or_else(|| {
            div()
                .flex()
                .items_center()
                .gap(px(space::M))
                .child(Button::new("moodle-access-test").label(tr("Verbindung testen")).track_focus(&self.test).loading(running && !signing).disabled(running).on_click(cx.listener(|p, _, _, cx| p.test_saved(cx))))
                .child(Button::new("moodle-access-replace").label(tr("Ersetzen…")).disabled(running).on_click(cx.listener(|p, _, _, cx| {
                    p.replacing = true;
                    p.check = Check::Idle;
                    p.aim = Some(Aim::Paste);
                    cx.notify();
                })))
                .child(div().flex_1())
                .when(needs_you, |d| d.child(Button::new("moodle-access-sign").primary().label(tr("Code eingeben")).track_focus(&self.primary).loading(running && signing).disabled(running).on_click(cx.listener(|p, _, _, cx| p.sign_saved(cx)))))
                .child(Button::new("moodle-access-done").label(tr("Fertig")).when(!needs_you, |b| b.primary().track_focus(&self.primary)).disabled(running).on_click(cx.listener(|_, _, _, cx| cx.emit(Dismissed))))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(space::M))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .p(px(space::M))
                    .rounded(px(radius::CONTROL))
                    .bg(t.ink.opacity(tint::QUIET_BOX))
                    .child(div().flex().items_center().gap(px(space::S)).child(div().flex_1().font_weight(FontWeight::MEDIUM).child(tr("Moodle läuft über das Uni-Netz."))).child(remove))
                    .child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(saved.summary())),
            )
            .when(self.known_address.is_none(), |d| d.child(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Moodle-Adresse"))).child(Input::new(&self.address).disabled(running))))
            .children(self.check_line(t))
            .child(actions)
            .when(signed_in, |d| d.child(caption(tr("„In Moodle öffnen“ startet deinen Browser. Der nutzt diesen Zugang nicht."), t)))
    }
}

impl Render for MoodleAccess {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        if let Some((user, password)) = self.prefill.take() {
            self.user.update(cx, |s, cx| s.set_value(user, window, cx));
            self.password.update(cx, |s, cx| s.set_value(password, window, cx));
        }
        if std::mem::take(&mut self.paste_clear) {
            self.paste.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if std::mem::take(&mut self.code_clear) {
            self.code.update(cx, |s, cx| s.set_value("", window, cx));
        }
        let saved = access::load();
        let saved_none = saved.is_none();
        let setting_up = saved_none || self.replacing;
        match self.aim.take() {
            Some(Aim::Paste) if setting_up && self.candidate.is_none() => self.paste.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::User) => self.user.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::Address) => self.address.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::Code) => self.code.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::Primary) => self.primary.focus(window, cx),
            Some(Aim::Other) => self.other.focus(window, cx),
            Some(Aim::Test) => self.test.focus(window, cx),
            Some(_) => self.root.focus(window, cx),
            None => {}
        }
        let removed = (saved_none && self.candidate.is_none() && access::removed().is_some()).then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .text_size(px(font::CALLOUT))
                .child(icon("circle-check", iconsize::S, t.secondary))
                .child(div().flex_1().child(tr("Entfernt. Moodle geht wieder den normalen Weg.")))
                .child(link_button("moodle-access-undo", tr("Rückgängig"), &t).on_click(cx.listener(|p, _, _, cx| p.undo_remove(cx))))
        });
        let body = match &saved {
            Some(a) if !self.replacing => self.saved(a, &t, cx),
            _ => self.setup(&t, cx),
        };
        div().id("moodle-access").track_focus(&self.root).on_action(cx.listener(|p, _: &Cancel, _, cx| {
            if !p.escape(cx) {
                cx.propagate();
            }
        })).flex().flex_col().gap(px(space::L)).p(px(space::XL)).child(self.header(&t)).children(removed).child(body)
    }
}
