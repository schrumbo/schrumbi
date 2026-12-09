mod signin;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::Disableable;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::drive::{Mark, marked};
use super::motion::{Soft, spinner};
use super::quick::Dismissed;
use super::theme::{Theme, control, font, iconsize, radius, space, tint};
use super::widgets::*;
use crate::core::i18n::{tr, trf};
use crate::core::moodle::access::external::{self, Found};
use crate::core::moodle::access::{self, Access, Detected};
use crate::core::moodle::account;
use signin::{Ask, Live, Pending, Turn};

const PAUSE: Duration = Duration::from_millis(700);
const SLOW: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, PartialEq)]
enum Aim {
    Paste,
    User,
    Password,
    Address,
    Code,
    Primary,
    Other,
    Test,
    Back,
    Root,
}

#[derive(Clone, Copy, PartialEq)]
enum Working {
    Connect,
    Test,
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

#[derive(Clone)]
struct Reveal {
    scroll: ScrollHandle,
    field: Rc<Cell<bool>>,
    note: Rc<Cell<bool>>,
}

impl Reveal {
    fn new() -> Self {
        Self { scroll: ScrollHandle::new(), field: Rc::new(Cell::new(false)), note: Rc::new(Cell::new(false)) }
    }

    fn show(&self, target: Bounds<Pixels>, window: &mut Window) -> bool {
        let scroll = &self.scroll;
        let view = scroll.bounds();
        if view.size.height <= px(0.) {
            window.on_next_frame(|window, _| window.refresh());
            return false;
        }
        let margin = px(space::M);
        let offset = scroll.offset();
        let y = if target.top() < view.top() + margin {
            offset.y + (view.top() + margin - target.top())
        } else if target.bottom() > view.bottom() - margin {
            offset.y - (target.bottom() - (view.bottom() - margin))
        } else {
            return true;
        };
        let y = y.clamp(-scroll.max_offset().y, px(0.));
        if y != offset.y {
            scroll.set_offset(point(offset.x, y));
            window.on_next_frame(|window, _| window.refresh());
        }
        true
    }

    fn watch<T: Focusable + 'static>(&self, flag: &Rc<Cell<bool>>, focus: Option<Entity<T>>) -> impl IntoElement {
        let (reveal, flag) = (self.clone(), flag.clone());
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if !flag.get() || focus.as_ref().is_some_and(|field| !field.focus_handle(cx).is_focused(window)) {
                    return;
                }
                if reveal.show(bounds, window) {
                    flag.set(false);
                }
            },
        )
        .absolute()
        .size_full()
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

struct Pane {
    heading: String,
    body: Div,
    actions: Option<Div>,
}

impl Pane {
    fn new(heading: String) -> Self {
        Self { heading, body: div().flex().flex_col().gap(px(space::M)), actions: None }
    }

    fn put(mut self, element: impl IntoElement) -> Self {
        self.body = self.body.child(element);
        self
    }

    fn act(mut self, row: Div) -> Self {
        self.actions = Some(row);
        self
    }
}

fn tag(id: &'static str, label: impl Into<SharedString>, button: Button) -> Stateful<Div> {
    div().id(id).mark("button", label).child(button)
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(space::M))
}

fn sentence(text: String, t: &Theme) -> Div {
    div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(text)
}

fn status(text: String, detail: Option<String>, lead: Svg, t: &Theme) -> Stateful<Div> {
    div().id("moodle-access-status").flex().items_center().gap(px(space::S)).text_size(px(font::CALLOUT)).text_color(t.ink).child(lead).child(div().min_w_0().child(text)).when_some(detail, |d, text| d.tooltip(tip(text)))
}

fn found_status(access: &Access, t: &Theme) -> Stateful<Div> {
    status(access.summary(), access.detail(), icon("circle-check", iconsize::S, t.green), t)
}

fn notice(text: String, lead: impl IntoElement, t: &Theme) -> Div {
    div().flex().items_start().gap(px(space::S)).text_size(px(font::CALLOUT)).text_color(t.ink).child(div().flex_none().child(lead)).child(div().flex_1().min_w_0().child(text))
}

fn ask_heading(ask: &Ask) -> String {
    match ask {
        Ask::Group { .. } => tr("Welchen Zugang nutzt du?"),
        Ask::Code { .. } => tr("Deine Uni fragt nach einem Code"),
        Ask::Trust { changed: true, .. } => tr("Der Zugang sieht anders aus als zuletzt"),
        Ask::Trust { changed: false, .. } => tr("Stammt diese Adresse von deiner Uni?"),
    }
}

/// The sheet: hand over a file or an address, connect, and from then on leave it alone.
pub struct MoodleAccess {
    paste: Entity<TextareaState>,
    pasted: String,
    pending: Option<Detected>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    address: Entity<InputState>,
    known_address: Option<String>,
    candidate: Option<Detected>,
    broken_shown: bool,
    typed: u64,
    replacing: bool,
    check: Check,
    working: Working,
    slow: bool,
    prefill: Option<(String, String)>,
    optional: bool,
    optional_set: bool,
    aim: Option<Aim>,
    root: FocusHandle,
    primary: FocusHandle,
    other: FocusHandle,
    test: FocusHandle,
    keep: FocusHandle,
    back: FocusHandle,
    paste_clear: bool,
    reveal: Reveal,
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

/// Whether a start without the person ran into a question of the saved access.
pub fn waiting_saved() -> bool {
    signin::pending_saved().is_some()
}

fn typed_by_hand(before: &str, after: &str) -> bool {
    let (old, new) = (before.chars().count(), after.chars().count());
    let head = before.chars().zip(after.chars()).take_while(|(a, b)| a == b).count();
    let tail = before.chars().rev().zip(after.chars().rev()).take_while(|(a, b)| a == b).count().min(old.min(new) - head);
    new - head - tail <= 1
}

/// The quiet line under the sign-in card that leads to the sheet; `attention` stresses it after Moodle was not reachable.
pub fn entry(address: String, attention: bool, t: &Theme) -> Div {
    let address = Some(address).filter(|a| !a.trim().is_empty());
    let line = div().flex().flex_wrap().items_center().justify_center().gap(px(space::XS)).mt(px(space::L)).text_size(px(font::CALLOUT));
    let link = |label: String, strong: bool| link_button("moodle-access-entry", label, t).when(strong, |d| d.font_weight(FontWeight::MEDIUM)).on_click(move |_, window, cx| open(address.clone(), window, cx));
    match (signin::pending_saved(), access::is_saved()) {
        (Some(Pending::Trust), _) => line.child(div().text_color(t.secondary).child(access::needs_trust_text())).child(link(tr("Bestätigen"), false)),
        (Some(Pending::Code), _) => line.child(div().text_color(t.secondary).child(access::needs_you_text())).child(link(tr("Code eingeben"), false)),
        (None, true) => line.child(icon("shield-check", iconsize::S, t.secondary)).child(div().text_color(t.secondary).child(tr("Über das Uni-Netz"))).child(link(tr("Ändern"), false)),
        (None, false) => line.child(div().text_color(if attention { t.primary } else { t.secondary }).when(attention, |d| d.font_weight(FontWeight::MEDIUM)).child(tr("Nur im Uni-Netz erreichbar?"))).child(link(tr("Über das Uni-Netz verbinden"), attention)),
    }
}

impl MoodleAccess {
    fn new(address: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let paste = cx.new(|cx| TextareaState::new(window, cx).placeholder(if cfg!(unix) { tr("vpn.uni-beispiel.de") } else { tr("proxy.uni-beispiel.de:3128") }).auto_grow(2, 6).submit_on_enter(true));
        let user = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let address_field = cx.new(|cx| InputState::new(window, cx).placeholder(tr("moodle.uni-beispiel.de")));
        let code = cx.new(|cx| InputState::new(window, cx));
        let typed = |p: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| match e {
            InputEvent::PressEnter { .. } => p.connect(false, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        };
        let subs = vec![
            cx.subscribe(&paste, |p, field, e: &InputEvent, cx| match e {
                InputEvent::Change => {
                    let text = field.read(cx).value().to_string();
                    p.detect_text(text, cx);
                }
                InputEvent::PressEnter { shift: false, .. } => p.go_on(cx),
                _ => {}
            }),
            cx.subscribe(&user, typed),
            cx.subscribe(&password, typed),
            cx.subscribe(&address_field, typed),
            cx.subscribe(&code, |p, _: Entity<InputState>, e: &InputEvent, cx| match e {
                InputEvent::PressEnter { .. } => p.answer_code(cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
        let known_address = address.or_else(|| account::load().map(|a| a.site)).filter(|a| !a.trim().is_empty());
        if signin::pending_saved().is_some() {
            cx.spawn(async move |p, cx| {
                let _ = p.update(cx, Self::sign_saved);
            })
            .detach();
        }
        Self {
            paste,
            pasted: String::new(),
            pending: None,
            user,
            password,
            address: address_field,
            known_address,
            candidate: None,
            broken_shown: false,
            typed: 0,
            replacing: false,
            check: Check::Idle,
            working: Working::Connect,
            slow: false,
            prefill: None,
            optional: false,
            optional_set: false,
            aim: Some(if access::is_saved() { Aim::Primary } else { Aim::Paste }),
            root: cx.focus_handle(),
            primary: cx.focus_handle(),
            other: cx.focus_handle(),
            test: cx.focus_handle(),
            keep: cx.focus_handle(),
            back: cx.focus_handle(),
            paste_clear: false,
            reveal: Reveal::new(),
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
        let before = std::mem::replace(&mut self.pasted, text.clone());
        if before.trim() == text.trim() {
            return;
        }
        self.typed += 1;
        self.broken_shown = false;
        self.check = Check::Idle;
        self.pending = None;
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
                        p.reveal.note.set(true);
                        cx.notify();
                    }
                });
            })
            .detach();
        } else if typed_by_hand(&before, &text) {
            self.clear_sign();
            self.candidate = None;
            self.pending = Some(found);
            cx.notify();
            return;
        }
        self.take(found, cx);
    }

    fn go_on(&mut self, cx: &mut Context<Self>) {
        if let Some(found) = self.pending.take() {
            self.take(found, cx);
        } else if matches!(self.candidate, Some(Detected::Broken(_))) {
            self.broken_shown = true;
            self.reveal.note.set(true);
            cx.notify();
        }
    }

    fn clear_sign(&mut self) {
        self.live = None;
        self.ask = None;
        self.signing = None;
        self.picked = None;
    }

    fn begin(&mut self, working: Working, cx: &mut Context<Self>) {
        self.check = Check::Running;
        self.working = working;
        self.slow = false;
        self.aim = Some(Aim::Root);
        let run = self.run;
        cx.spawn(async move |p, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = p.update(cx, |p, cx| {
                if p.run == run && p.check == Check::Running {
                    p.slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn announce(cx: &mut App) {
        if super::moodle_page::signed_in(cx) {
            super::moodle_page::with_page(cx, super::moodle_page::MoodlePage::refresh);
        }
        super::moodle_page::access_changed(cx);
    }

    fn can_login(&self, cx: &App) -> bool {
        !self.user.read(cx).value().trim().is_empty() && !self.password.read(cx).value().is_empty()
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
            return Some(Aim::Back);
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
        self.pending = None;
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
            Detected::Unsupported(access::Unsupported::WireGuardTcp) => Some(Aim::Other),
            Detected::Unsupported(_) => Some(Aim::Back),
            Detected::Broken(_) => self.aim,
        };
        if let Detected::Ready(Access::Proxy { proxy }) = &found {
            self.prefill = Some((proxy.user.clone(), proxy.password.clone()));
        }
        self.optional = matches!(found, Detected::Ready(Access::Proxy { .. }));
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
                    p.reveal.note.set(true);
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
        self.optional = false;
        self.aim = Some(Aim::Paste);
        self.prefill = Some((String::new(), String::new()));
        let text = self.paste.read(cx).value().to_string();
        if !text.trim().is_empty() {
            let found = access::detect(&text, None);
            if let Detected::Broken(_) = found {
                self.broken_shown = true;
                self.take(found, cx);
            } else {
                self.pending = Some(found);
            }
        }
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
        if asks_login(&candidate) && !self.can_login(cx) {
            self.aim = Some(if self.user.read(cx).value().trim().is_empty() { Aim::User } else { Aim::Password });
            cx.notify();
            return;
        }
        let address = self.moodle_address(cx);
        if address.is_none() && !anyway {
            self.check = Check::Failed(tr("Gib zuerst die Moodle-Adresse ein."));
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
        self.begin(Working::Connect, cx);
        let task = cx.background_spawn(async move {
            if !anyway && let Some(address) = &address {
                access::test(&candidate, address, None)?;
            }
            access::save(&candidate).map_err(|_| tr("Speichern hat nicht geklappt."))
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
                        Self::announce(cx);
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
        self.begin(Working::Connect, cx);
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
                self.aim = Some(match &ask {
                    Ask::Code { .. } => Aim::Code,
                    Ask::Trust { changed: false, .. } => Aim::Root,
                    Ask::Group { .. } | Ask::Trust { changed: true, .. } => Aim::Primary,
                });
                self.ask = Some(ask);
            }
            Turn::Failed(text) => {
                self.clear_sign();
                self.aim = Some(if text == access::wrong_password_text() {
                    Aim::Password
                } else if text == access::system_wide_text() {
                    Aim::Back
                } else {
                    Aim::Primary
                });
                self.check = Check::Failed(text);
            }
            Turn::Signed { saved, result } => {
                self.clear_sign();
                if saved {
                    self.candidate = None;
                    self.replacing = false;
                    self.paste_clear = true;
                    Self::announce(cx);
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
            self.check = Check::Failed(tr("Gib zuerst die Moodle-Adresse ein."));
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
                        p.check = Check::Failed(if upgrade { tr("Aktualisieren hat nicht geklappt.") } else { tr("Installieren hat nicht geklappt.") });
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
            self.check = Check::Failed(tr("Gib zuerst die Moodle-Adresse ein."));
            self.aim = Some(Aim::Address);
            cx.notify();
            return;
        };
        self.run += 1;
        let run = self.run;
        self.begin(Working::Test, cx);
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
        self.aim = Some(Aim::Root);
        let task = cx.background_spawn(async move { access::forget() });
        cx.spawn(async move |p, cx| {
            let result = task.await;
            let _ = p.update(cx, |p, cx| {
                if result.is_err() {
                    p.check = Check::Failed(tr("Entfernen hat nicht geklappt."));
                }
                Self::announce(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn removed_visible(&self) -> bool {
        !access::is_saved() && self.candidate.is_none() && access::removed().is_some()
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
                    p.check = Check::Failed(tr("Speichern hat nicht geklappt."));
                }
                Self::announce(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn result_line(&self, t: &Theme) -> Option<Div> {
        match &self.check {
            Check::Running if self.slow => Some(notice(if self.working == Working::Test { tr("Prüfe …") } else { tr("Verbinde …") }, spinner(iconsize::S, t.secondary), t)),
            Check::Works => Some(notice(tr("Moodle antwortet"), icon("circle-check", iconsize::S, t.green), t)),
            Check::Failed(e) => Some(notice(e.clone(), icon("triangle-alert", iconsize::S, t.orange), t)),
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
            .tooltip(tip(format!("{} {}", tr("Die Datei bekommst du beim Rechenzentrum deiner Uni."), tr("eduVPN? Lade dort eine WireGuard-Datei herunter."))))
            .child(icon("file-up", iconsize::L, t.secondary))
            .child(div().text_color(t.ink).child(if cfg!(unix) { tr("VPN-Datei hierher ziehen") } else { tr("WireGuard-Datei (.conf) hierher ziehen") }))
            .child(div().text_size(px(font::CALLOUT)).text_color(accent).child(tr("Datei auswählen…")))
    }

    fn guide_button(helper: Helper, focus: &FocusHandle) -> Stateful<Div> {
        let url = helper.guide();
        let label = tr("Anleitung öffnen");
        tag(
            "moodle-access-guide",
            label.clone(),
            Button::new("moodle-access-guide").primary().label(label).track_focus(focus).on_click(move |_, _, cx| {
                if !crate::core::drive::fenced("open", url) {
                    cx.open_url(url);
                }
            }),
        )
    }

    fn back_button(&self, off: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr("Zurück");
        tag("moodle-access-back", label.clone(), Button::new("moodle-access-back").label(label).track_focus(&self.back).disabled(off).on_click(cx.listener(|p, _, _, cx| p.back(cx))))
    }

    fn labeled(&self, label: String, input: &Entity<InputState>, off: bool, id: &'static str, hint: Option<String>, t: &Theme) -> Div {
        let label = match hint {
            Some(hint) => div().id(SharedString::from(format!("{id}-label"))).tooltip(tip(hint)).child(label).into_any_element(),
            None => label.into_any_element(),
        };
        div().flex().flex_col().gap(px(space::XS)).child(div().flex().text_size(px(font::CALLOUT)).text_color(t.secondary).child(label)).child(marked(div().id(id).relative().child(Input::new(input).disabled(off)).child(self.reveal.watch(&self.reveal.field, Some(input.clone()))), "input"))
    }

    fn login_fields(&self, running: bool, t: &Theme) -> Div {
        div()
            .flex()
            .gap(px(space::M))
            .child(self.labeled(tr("Benutzername"), &self.user, running, "moodle-access-user", None, t).flex_1())
            .child(self.labeled(tr("Passwort"), &self.password, running, "moodle-access-password", Some(tr("Schrumbi merkt es sich nur auf diesem Computer.")), t).flex_1())
    }

    fn connect_row(&self, show_anyway: bool, ready: bool, t: &Theme, cx: &mut Context<Self>) -> Div {
        let running = self.check == Check::Running;
        let failed = matches!(self.check, Check::Failed(_));
        let first = !access::is_saved();
        let label = if failed { tr("Erneut versuchen") } else { tr("Verbinden") };
        row()
            .child(tag("moodle-access-connect", label.clone(), Button::new("moodle-access-connect").primary().label(label).track_focus(&self.primary).loading(running).disabled(running || !ready).on_click(cx.listener(|p, _, _, cx| p.connect(false, cx)))))
            .child(self.back_button(running, cx))
            .when(show_anyway && failed && first, |d| d.child(link_button("moodle-access-anyway", tr("Trotzdem speichern"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|p, _, _, cx| p.connect(true, cx)))))
    }

    fn ask_pane(&self, ask: &Ask, mark: impl IntoElement, t: &Theme, cx: &mut Context<Self>) -> Pane {
        let running = self.check == Check::Running;
        let cancel = |label: String| tag("moodle-access-cancel", label.clone(), Button::new("moodle-access-cancel").label(label).disabled(running).on_click(cx.listener(|p, _, _, cx| p.cancel_ask(cx))));
        let pane = Pane::new(ask_heading(ask)).put(mark);
        match ask {
            Ask::Group { choices } => pane.act(
                row()
                    .children(choices.iter().enumerate().map(|(i, choice)| {
                        div().id(("moodle-access-group", i)).mark("button", choice.clone()).child(Button::new(("moodle-access-group-button", i)).label(choice.clone()).when(i == 0, |b| b.primary().track_focus(&self.primary)).loading(running && self.picked == Some(i)).disabled(running).on_click(cx.listener(move |p, _, _, cx| p.pick(i, cx))))
                    }))
                    .child(cancel(tr("Abbrechen"))),
            ),
            Ask::Code { label } => {
                let hint = Some(label.trim().to_string()).filter(|l| !l.is_empty() && l.to_lowercase() != "code");
                let empty = self.code.read(cx).value().trim().is_empty();
                pane.put(self.labeled(tr("Code"), &self.code, running, "moodle-access-code", hint, t)).act(row().child(tag("moodle-access-continue", tr("Weiter"), Button::new("moodle-access-continue").primary().label(tr("Weiter")).loading(running).disabled(running || empty).on_click(cx.listener(|p, _, _, cx| p.answer_code(cx))))).child(cancel(tr("Abbrechen"))))
            }
            Ask::Trust { changed, .. } => {
                let (leave_label, trust_label) = (tr("Nicht verbinden"), if *changed { tr("Wieder vertrauen") } else { tr("Vertrauen") });
                let leave = Button::new("moodle-access-distrust").label(leave_label.clone()).disabled(running).on_click(cx.listener(|p, _, _, cx| p.cancel_ask(cx)));
                let trust = Button::new("moodle-access-trust").label(trust_label.clone()).loading(running).disabled(running).on_click(cx.listener(|p, _, _, cx| p.trust(cx)));
                let (leave, trust) = if *changed { (leave.primary().track_focus(&self.primary), trust) } else { (leave, trust.tooltip(tr("Nur, wenn die Adresse von deiner Uni stammt und richtig geschrieben ist."))) };
                pane.put(sentence(if *changed { tr("Meist hat deine Uni nur etwas erneuert.") } else { tr("Schrumbi kann das nicht selbst prüfen.") }, t)).act(row().child(tag("moodle-access-distrust", leave_label, leave)).child(tag("moodle-access-trust", trust_label, trust)))
            }
        }
    }

    fn system_wide(&self, name: String, heading: String, why: Option<String>, text: String, t: &Theme, cx: &mut Context<Self>) -> Pane {
        Pane::new(heading)
            .put(status(name, why, icon("info", iconsize::S, t.secondary), t))
            .put(sentence(text, t))
            .act(row().child(tag("moodle-access-other", tr("Andere Datei wählen…"), Button::new("moodle-access-other").label(tr("Andere Datei wählen…")).track_focus(&self.other).on_click(cx.listener(|p, _, _, cx| p.choose(cx))))).child(self.back_button(false, cx)))
    }

    fn gateway(&self, access: &Access, t: &Theme, cx: &mut Context<Self>) -> Pane {
        let dead = matches!(&self.check, Check::Failed(e) if *e == access::system_wide_text());
        if !cfg!(unix) || dead {
            let name = match access {
                Access::OpenConnect { gateway } => gateway.protocol.label().to_string(),
                _ => "OpenVPN".to_string(),
            };
            let why = (!cfg!(unix)).then(|| tr("Geht unter Windows nur für den ganzen Computer."));
            return self.system_wide(name, tr("Nur mit dem VPN-Programm deiner Uni"), why, tr("Schalte es ein, dann klappt Moodle von selbst."), t, cx);
        }
        let mark = found_status(access, t);
        let Some(helper) = Helper::of(access) else { return Pane::new(tr("Zugang erkannt")).put(mark) };
        let Some(probed) = self.probed.as_ref().filter(|p| p.helper == helper) else { return Pane::new(tr("Zugang erkannt")).put(mark) };
        let busy = self.installing;
        let failed = matches!(self.check, Check::Failed(_));
        match &probed.found {
            Found::Ready { .. } => self.sign_form(access, mark, t, cx),
            Found::Missing { brew: Some(brew) } => {
                let brew = brew.clone();
                let label = if failed { tr("Erneut versuchen") } else { tr("Installieren") };
                let lead = tag("moodle-access-install", label.clone(), Button::new("moodle-access-install").primary().label(label).track_focus(&self.primary).loading(busy).disabled(busy).on_click(cx.listener(move |p, _, _, cx| p.install(helper, brew.clone(), false, cx))));
                Pane::new(trf("Hilfsprogramm %@ fehlt", &[&helper.name()])).put(mark).put(sentence(tr("Das dauert ein paar Minuten."), t)).act(row().child(lead).child(self.back_button(busy, cx)))
            }
            Found::Missing { brew: None } => Pane::new(trf("Hilfsprogramm %@ fehlt", &[&helper.name()])).put(mark).put(sentence(tr("Installiere es oder schalte das VPN-Programm deiner Uni ein."), t)).act(row().child(Self::guide_button(helper, &self.primary)).child(self.back_button(false, cx))),
            Found::TooOld { .. } => {
                let heading = trf("Hilfsprogramm %@ ist veraltet", &[&helper.name()]);
                let lead = match probed.brew.clone() {
                    Some(brew) => {
                        let label = if failed { tr("Erneut versuchen") } else { tr("Aktualisieren") };
                        tag("moodle-access-upgrade", label.clone(), Button::new("moodle-access-upgrade").primary().label(label).track_focus(&self.primary).loading(busy).disabled(busy).on_click(cx.listener(move |p, _, _, cx| p.install(helper, brew.clone(), true, cx))))
                    }
                    None => Self::guide_button(helper, &self.primary),
                };
                Pane::new(heading).put(mark).act(row().child(lead).child(self.back_button(busy, cx)))
            }
        }
    }

    fn sign_form(&self, access: &Access, mark: Stateful<Div>, t: &Theme, cx: &mut Context<Self>) -> Pane {
        if let Some(ask) = &self.ask {
            return self.ask_pane(ask, mark, t, cx);
        }
        let running = self.check == Check::Running;
        let login = asks_login(access);
        let mut pane = Pane::new(if login { tr("Mit Uni-Konto anmelden") } else { tr("Zugang erkannt") }).put(mark);
        if login {
            pane = pane.put(self.login_fields(running, t));
        }
        if self.known_address.is_none() {
            pane = pane.put(self.labeled(tr("Moodle-Adresse"), &self.address, running, "moodle-access-address", None, t));
        }
        pane.act(self.connect_row(false, !login || self.can_login(cx), t, cx))
    }

    fn setup(&self, t: &Theme, cx: &mut Context<Self>) -> Pane {
        let running = self.check == Check::Running;
        match &self.candidate {
            Some(Detected::Ready(found)) if Helper::of(found).is_some() => self.gateway(found, t, cx),
            Some(Detected::Ready(found)) => {
                let mut pane = Pane::new(tr("Zugang erkannt")).put(found_status(found, t));
                if matches!(found, Access::Proxy { .. }) {
                    pane = pane.put(self.login_fields(running, t));
                }
                if self.known_address.is_none() {
                    pane = pane.put(self.labeled(tr("Moodle-Adresse"), &self.address, running, "moodle-access-address", None, t));
                }
                pane.act(self.connect_row(true, true, t, cx))
            }
            Some(Detected::Unsupported(kind)) => {
                let why = match kind {
                    access::Unsupported::OpenVpn => Some(tr("Geht unter Windows nur für den ganzen Computer.")),
                    access::Unsupported::AnyConnect | access::Unsupported::Ipsec => Some(tr("Geht nur für den ganzen Computer.")),
                    access::Unsupported::WireGuardTcp => None,
                };
                let heading = match kind {
                    access::Unsupported::WireGuardTcp => kind.heading(),
                    access::Unsupported::OpenVpn | access::Unsupported::AnyConnect | access::Unsupported::Ipsec => tr("Nur mit dem VPN-Programm deiner Uni"),
                };
                self.system_wide(kind.name(), heading, why, kind.message(), t, cx)
            }
            _ => {
                let broken = match &self.candidate {
                    Some(Detected::Broken(why)) if self.broken_shown => Some(why.clone()),
                    _ => None,
                };
                let mut pane = Pane::new(if self.replacing { tr("Zugang ersetzen") } else { tr("Moodle über das Uni-Netz") })
                    .put(sentence(tr("Zieh die VPN-Datei deiner Uni hierher oder füg die Adresse ein."), t))
                    .put(self.drop_zone(t, cx))
                    .put(div().flex().flex_col().gap(px(space::XS)).child(div().text_size(px(font::CALLOUT)).text_color(t.secondary).child(tr("Oder einfügen"))).child(marked(div().id("moodle-access-paste").relative().child(Textarea::new(&self.paste)).child(self.reveal.watch(&self.reveal.field, Some(self.paste.clone()))), "input")));
                if let Some(why) = broken {
                    pane = pane.put(notice(why, icon("info", iconsize::S, t.secondary), t).relative().child(self.reveal.watch::<InputState>(&self.reveal.note, None)));
                }
                let next = self.pending.is_some().then(|| tag("moodle-access-next", tr("Weiter"), Button::new("moodle-access-next").primary().label(tr("Weiter")).track_focus(&self.primary).on_click(cx.listener(|p, _, _, cx| p.go_on(cx)))));
                let keep = self.replacing.then(|| tag("moodle-access-keep", tr("Abbrechen"), Button::new("moodle-access-keep").label(tr("Abbrechen")).track_focus(&self.keep).on_click(cx.listener(|p, _, _, cx| p.keep(cx)))));
                if next.is_some() || keep.is_some() { pane.act(row().children(next).children(keep)) } else { pane }
            }
        }
    }

    fn saved(&self, saved: &Access, t: &Theme, cx: &mut Context<Self>) -> Pane {
        let running = self.check == Check::Running;
        let question = signin::pending(saved).or_else(|| match &self.check {
            Check::Failed(e) if *e == access::needs_you_text() => Some(Pending::Code),
            Check::Failed(e) if *e == access::needs_trust_text() => Some(Pending::Trust),
            _ => None,
        });
        let needs_you = self.ask.is_none() && Helper::of(saved).is_some() && question.is_some();
        let signing = self.signing.is_some();
        let remove = if running {
            div().text_size(px(font::CALLOUT)).text_color(t.accent_text).opacity(tint::DISABLED).child(tr("Entfernen")).into_any_element()
        } else {
            link_button("moodle-access-remove", tr("Entfernen"), t).text_size(px(font::CALLOUT)).on_click(cx.listener(|p, _, _, cx| p.remove(cx))).into_any_element()
        };
        let mark = div().flex().items_center().gap(px(space::S)).p(px(space::M)).rounded(px(radius::CONTROL)).bg(t.ink.opacity(tint::QUIET_BOX)).child(div().flex_1().min_w_0().child(found_status(saved, t))).child(remove);
        if let Some(ask) = &self.ask {
            return self.ask_pane(ask, mark, t, cx);
        }
        let heading = if needs_you || matches!(self.check, Check::Failed(_)) || (running && signing) { tr("Uni-Netz-Zugang") } else { tr("Moodle läuft über das Uni-Netz") };
        let again = if question == Some(Pending::Trust) { tr("Bestätigen") } else { tr("Code eingeben") };
        let actions = row()
            .child(tag("moodle-access-test", tr("Testen"), Button::new("moodle-access-test").label(tr("Testen")).track_focus(&self.test).loading(running && !signing).disabled(running).on_click(cx.listener(|p, _, _, cx| p.test_saved(cx)))))
            .child(tag(
                "moodle-access-replace",
                tr("Ersetzen…"),
                Button::new("moodle-access-replace").label(tr("Ersetzen…")).disabled(running).on_click(cx.listener(|p, _, _, cx| {
                    p.replacing = true;
                    p.check = Check::Idle;
                    p.aim = Some(Aim::Paste);
                    cx.notify();
                })),
            ))
            .child(div().flex_1())
            .when(needs_you, |d| d.child(tag("moodle-access-sign", again.clone(), Button::new("moodle-access-sign").primary().label(again).track_focus(&self.primary).loading(running && signing).disabled(running).on_click(cx.listener(|p, _, _, cx| p.sign_saved(cx))))))
            .child(tag("moodle-access-done", tr("Fertig"), Button::new("moodle-access-done").label(tr("Fertig")).when(!needs_you, |b| b.primary().track_focus(&self.primary)).disabled(running).on_click(cx.listener(|_, _, _, cx| cx.emit(Dismissed)))));
        let mut pane = Pane::new(heading).put(mark);
        if self.known_address.is_none() {
            pane = pane.put(self.labeled(tr("Moodle-Adresse"), &self.address, running, "moodle-access-address", None, t));
        }
        pane.act(actions)
    }
}

impl Render for MoodleAccess {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        if let Some((user, password)) = self.prefill.take() {
            self.user.update(cx, |s, cx| s.set_value(user, window, cx));
            self.password.update(cx, |s, cx| s.set_value(password, window, cx));
        }
        if self.optional != self.optional_set {
            self.optional_set = self.optional;
            let hint = if self.optional { tr("optional") } else { String::new() };
            for field in [&self.user, &self.password] {
                field.update(cx, |s, cx| s.set_placeholder(hint.clone(), window, cx));
            }
        }
        if std::mem::take(&mut self.paste_clear) {
            self.paste.update(cx, |s, cx| s.set_value("", window, cx));
            self.pasted.clear();
            self.pending = None;
        }
        if std::mem::take(&mut self.code_clear) {
            self.code.update(cx, |s, cx| s.set_value("", window, cx));
        }
        let saved = access::load();
        let setting_up = saved.is_none() || self.replacing;
        let removed_visible = self.removed_visible();
        let aim = self.aim.take();
        if matches!(aim, Some(Aim::Paste | Aim::User | Aim::Password | Aim::Address | Aim::Code)) {
            self.reveal.field.set(true);
        }
        match aim {
            Some(Aim::Paste) if setting_up && matches!(self.candidate, None | Some(Detected::Broken(_))) && !removed_visible => self.paste.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::User) => self.user.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::Password) if self.candidate.is_some() => {
                self.password.update(cx, |s, cx| {
                    s.focus(window, cx);
                    s.select_all(window, cx);
                });
                let field = self.password.clone();
                window.on_next_frame(move |window, cx| {
                    field.update(cx, |s, cx| {
                        s.focus(window, cx);
                        s.select_all(window, cx);
                    });
                });
            }
            Some(Aim::Address) => self.address.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::Code) => self.code.update(cx, |s, cx| s.focus(window, cx)),
            Some(Aim::Primary | Aim::Password) => self.primary.focus(window, cx),
            Some(Aim::Other) => self.other.focus(window, cx),
            Some(Aim::Test) => self.test.focus(window, cx),
            Some(Aim::Back) => self.back.focus(window, cx),
            Some(Aim::Paste | Aim::Root) => self.root.focus(window, cx),
            None => {}
        }
        let removed = removed_visible.then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .text_size(px(font::CALLOUT))
                .child(icon("circle-check", iconsize::S, t.secondary))
                .child(div().flex_1().child(tr("Zugang entfernt")))
                .child(link_button("moodle-access-undo", tr("Rückgängig"), &t).on_click(cx.listener(|p, _, _, cx| p.undo_remove(cx))))
        });
        let in_saved = saved.is_some() && !self.replacing;
        let pane = match &saved {
            Some(a) if !self.replacing => self.saved(a, &t, cx),
            _ => self.setup(&t, cx),
        };
        let line = self.result_line(&t);
        let reserve = in_saved && self.ask.is_none() && self.check != Check::Idle;
        let dead = matches!(&self.check, Check::Failed(e) if *e == access::system_wide_text()) && !in_saved;
        let slot = match (line.filter(|_| !dead), reserve && !dead) {
            (Some(l), true) => Some(div().min_h(px(control::S)).flex().items_center().child(l)),
            (Some(l), false) => Some(l),
            (None, true) => Some(div().min_h(px(control::S))),
            (None, false) => None,
        };
        let pinned = pane.actions.is_some() || slot.is_some();
        let room = (f32::from(window.viewport_size().height) - 2. * (control::BAR + space::L)).max(240.);
        let head = div()
            .id("moodle-access-head")
            .flex()
            .items_center()
            .gap(px(space::S))
            .tooltip(tip(tr("Nur für Moodle – alles andere auf deinem Computer bleibt, wie es ist.")))
            .child(icon("shield-check", iconsize::L, t.accent))
            .child(div().text_size(px(font::TITLE3)).font_weight(FontWeight::BOLD).child(pane.heading));
        div()
            .id("moodle-access")
            .track_focus(&self.root)
            .key_context("MoodleAccess")
            .on_action(cx.listener(|p, _: &Cancel, _, cx| {
                if !p.escape(cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|p, _: &super::app::Undo, _, cx| {
                if p.removed_visible() {
                    p.undo_remove(cx);
                }
            }))
            .flex()
            .flex_col()
            .max_h(px(room))
            .child(
                div()
                    .id("moodle-access-scroll")
                    .size_full()
                    .min_h_0()
                    .relative()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div().id("moodle-access-area").size_full().flex().flex_col().track_scroll(&self.reveal.scroll).overflow_y_scroll().child(
                            div()
                                .id("moodle-access-body")
                                .flex_none()
                                .h_auto()
                                .min_h_full()
                                .flex()
                                .flex_col()
                                .gap(px(space::L))
                                .px(px(space::XL))
                                .pt(px(space::XL))
                                .pb(px(if pinned { space::M } else { space::XL }))
                                .child(head)
                                .children(removed)
                                .child(pane.body),
                        ),
                    )
                    .vertical_scrollbar(&self.reveal.scroll),
            )
            .when(pinned, |d| d.child(div().flex().flex_col().gap(px(space::M)).px(px(space::XL)).pb(px(space::XL)).children(pane.actions).children(slot)))
    }
}

#[cfg(test)]
mod tests {
    use super::typed_by_hand;

    #[test]
    fn typing_is_told_from_pasting() {
        assert!(typed_by_hand("vpn.u", "vpn.un"));
        assert!(typed_by_hand("vpn.un", "vpn.u"));
        assert!(typed_by_hand("vn.uni", "vpn.uni"));
        assert!(typed_by_hand("aa", "aaa"));
        assert!(!typed_by_hand("", "vpn.uni-beispiel.de"));
        assert!(!typed_by_hand("vpn.", "vpn.uni-beispiel.de"));
    }
}
