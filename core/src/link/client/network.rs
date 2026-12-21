//! A `Transport` over a DSPi Link client connection: the core drives a
//! board on another machine's hub exactly as it drives a local one. A port
//! of the macOS `NetworkTransport`, with the Windows Console's local
//! refusals and lock handling.
//!
//! Bound to one remote device by serial; commands tunnel as CMD frames,
//! notifications arrive as NOTIFY frames with the hub's session attribution,
//! a resync becomes the bulk re-read the core already knows, and a bulk read
//! uses the hub's snapshot when it offers one. Reconnects with backoff after
//! a socket failure, and otherwise does what the hub's close code asks
//! (spec 5).
//!
//! Threading: the connection policy (reconnect, pairing, binding) runs on
//! the client side's serial queue, as the macOS class runs on the main
//! thread. `exec` and the other `Transport` calls come from any thread and
//! block, never on the queue.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::thread::ThreadId;
use std::time::Duration;

use super::addr::Endpoint;
use super::conn::{ClientError, ClientEvent, ClientObserver, ClientState, LinkClientApi};
use super::notices::{lock_text, LinkNotices, MAX_LOCK_TIMEOUT};
use super::queue::{SerialQueue, TimerHandle};
use super::tokens::TokenStore;
use crate::link::frames::{CmdRequest as LinkCmdRequest, Direction, NotifyFrame};
use crate::link::messages::{capability, DeviceInfo, DeviceState, LinkKind, OfflineReason};
use crate::link::policy::Role;
use crate::link::status::LinkStatus;
use crate::registry::{vc, VendorCommand};
use crate::transport::{CmdRequest, CommandSet, Dir, NotificationSink, ProtocolState, SessionId, Transport, TransportCaps, VcStatus};

/// The packet a RESYNC turns into: BULK_INVALIDATED, which re-reads the
/// whole image.
pub const SYNTHETIC_BULK_INVALIDATED: [u8; 8] = [0x02, 0x03, 0, 0, 0, 0, 0, 0];
/// The handle a device is listed with while its hub is unreachable.
pub const PLACEHOLDER_HANDLE: u8 = 255;
const NO_HANDLE: u16 = u16::MAX;

/// What the hub's close code asks for (spec 5; macOS `LinkCloseDisposition`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseDisposition {
    /// A lost socket, a keepalive failure (1001, 1011, 1013), the hub
    /// shutting down (4003), or a code this build does not know.
    Reconnect,
    /// A normal close (1000) or a protocol error (4000): not on its own.
    Final,
    /// The hub's auth deadline or failure limit (4001).
    AuthEnded,
    /// The token was revoked (4002): forget it and ask to pair again.
    Revoked,
}

impl CloseDisposition {
    pub fn from_code(code: Option<u16>) -> Self {
        match code {
            Some(1000) | Some(4000) => CloseDisposition::Final,
            Some(4001) => CloseDisposition::AuthEnded,
            Some(4002) => CloseDisposition::Revoked,
            _ => CloseDisposition::Reconnect,
        }
    }
}

/// What a pairing prompt needs to word itself (spec 6.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRequest {
    pub hub_id: String,
    pub hub_name: String,
    /// The hub's PIN is fixed (a bridge), not shown in a pairing window.
    pub pin_source_fixed: bool,
}

/// The answer, called once on the serial queue: the PIN, or None to give up.
pub type PairingReply = Box<dyn FnOnce(Option<String>) + Send>;

/// The transport's owner (the composite). Called on the serial queue.
pub trait TransportOwner: Send + Sync {
    /// Devices, connection, selection or error changed.
    fn changed(&self, hub_id: &str);
    /// The connection failed (after the transport has decided what next).
    fn connection_failed(&self, hub_id: &str);
    /// The user cancelled the pairing prompt; the connection is dropped.
    fn pairing_cancelled(&self, hub_id: &str);
    /// Whether this transport may raise the pairing prompt.
    fn may_prompt_for_pairing(&self, hub_id: &str) -> bool;
    /// Ask for a PIN. None of the owner: "This hub needs pairing."
    fn prompt_for_pairing(&self, request: PairingRequest, reply: PairingReply) -> bool;
}

/// One board on a hub, as the device list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDevice {
    pub serial: String,
    /// The hub's name for the board.
    pub name: Option<String>,
    pub hub_id: String,
    pub hub_name: String,
    /// 255 while unknown (hub unreachable, inventory not in yet).
    pub handle: u8,
    /// The hub's own link to the board.
    pub link: Option<LinkKind>,
    pub online: bool,
    /// Why it cannot be driven, when it is listed but not usable.
    pub reason: Option<String>,
}

/// Timings; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct TransportTuning {
    /// First reconnect delay; doubles up to `reconnect_cap`.
    pub reconnect_base: Duration,
    pub reconnect_cap: Duration,
    /// Longest a UI-thread caller is held (macOS/Windows 1 s, 0adb7f1).
    pub ui_wait: Duration,
    /// Longest any other caller is held; the client times a command out
    /// before this.
    pub background_wait: Duration,
}

impl Default for TransportTuning {
    fn default() -> Self {
        TransportTuning {
            reconnect_base: Duration::from_secs(1),
            reconnect_cap: Duration::from_secs(30),
            ui_wait: Duration::from_secs(1),
            background_wait: Duration::from_secs(20),
        }
    }
}

pub struct NetworkConfig {
    pub hub_id: String,
    pub hub_name: String,
    pub client_name: String,
    /// The thread that must never wait long (the UI's).
    pub ui_thread: Option<ThreadId>,
    pub tuning: TransportTuning,
}

/// State the connection policy keeps; serial queue only.
struct Policy {
    endpoint: Option<Endpoint>,
    bound_serial: Option<String>,
    /// The hub's name for the bound device, kept so the placeholder shown
    /// while the hub is unreachable reads as the same device.
    bound_name: Option<String>,
    want_connection: bool,
    reconnect_attempt: u32,
    reconnect: Option<TimerHandle>,
    /// True while the prompt is up. The connection keeps living underneath
    /// it, so a reconnect can ask for a PIN again meanwhile; that ask waits.
    pairing_prompt_showing: bool,
    /// A PIN typed after the hub's auth deadline closed the socket: sent on
    /// the next connection that asks, instead of prompting again.
    pending_pin: Option<String>,
    /// This connection asked for a PIN: it had no token, or the hub refused
    /// the one offered. Tells a 4001 about a PIN apart from any other.
    asked_for_pin: bool,
    /// The `unusable_reason` currently shown, so it can be cleared again.
    protocol_notice: Option<String>,
    /// A command-set read in progress, for this generation.
    reading_commands: Option<u64>,
}

/// What other threads read.
struct Shared {
    devices: Vec<RemoteDevice>,
    selected: Option<RemoteDevice>,
    error: Option<String>,
    protocol: ProtocolState,
}

pub struct NetworkTransport {
    client: Arc<dyn LinkClientApi>,
    hub_id: String,
    hub_name: String,
    client_name: String,
    ui_thread: Option<ThreadId>,
    tuning: TransportTuning,
    tokens: Arc<TokenStore>,
    notices: Arc<LinkNotices>,
    queue: SerialQueue,
    owner: Mutex<Option<Weak<dyn TransportOwner>>>,
    policy: Mutex<Policy>,
    shared: Mutex<Shared>,
    bound_handle: AtomicU16,
    connected: AtomicBool,
    /// Bumps on every connection that reaches ready, so work queued for one
    /// connection is not delivered over the next.
    generation: AtomicU64,
    sink: Mutex<Option<Arc<dyn NotificationSink>>>,
    /// The board's SYS.PAGE_COMMANDS, read once per generation.
    commands: Mutex<Option<(u64, CommandSet)>>,
    weak: Weak<NetworkTransport>,
}

struct Observer(Weak<NetworkTransport>);

impl ClientObserver for Observer {
    fn event(&self, event: ClientEvent) {
        let Some(t) = self.0.upgrade() else { return };
        let w = self.0.clone();
        t.queue.post(move || {
            if let Some(t) = w.upgrade() {
                match event {
                    ClientEvent::State(s) => t.client_state_changed(s),
                    ClientEvent::Devices(d) => t.remote_devices_changed(d),
                }
            }
        });
    }

    fn notify(&self, frame: &NotifyFrame) {
        let Some(t) = self.0.upgrade() else { return };
        if frame.handle as u16 != t.bound_handle.load(Ordering::SeqCst) {
            return;
        }
        let sink = t.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            let p = &frame.packet;
            if p.len() > 1 {
                sink.record(p);
            }
            if p.len() >= 4 && p[0] == 0x02 {
                sink.deliver(p, frame.origin);
            }
        }
    }

    fn resync(&self, handle: u8) {
        let Some(t) = self.0.upgrade() else { return };
        if handle as u16 != t.bound_handle.load(Ordering::SeqCst) {
            return;
        }
        let sink = t.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            sink.deliver(&SYNTHETIC_BULK_INVALIDATED, 0);
        }
    }
}

impl NetworkTransport {
    pub fn new(
        client: Arc<dyn LinkClientApi>,
        config: NetworkConfig,
        tokens: Arc<TokenStore>,
        notices: Arc<LinkNotices>,
        queue: SerialQueue,
    ) -> Arc<NetworkTransport> {
        let t = Arc::new_cyclic(|weak| NetworkTransport {
            client,
            hub_id: config.hub_id,
            hub_name: config.hub_name,
            client_name: config.client_name,
            ui_thread: config.ui_thread,
            tuning: config.tuning,
            tokens,
            notices,
            queue,
            owner: Mutex::new(None),
            policy: Mutex::new(Policy {
                endpoint: None,
                bound_serial: None,
                bound_name: None,
                want_connection: false,
                reconnect_attempt: 0,
                reconnect: None,
                pairing_prompt_showing: false,
                pending_pin: None,
                asked_for_pin: false,
                protocol_notice: None,
                reading_commands: None,
            }),
            shared: Mutex::new(Shared { devices: Vec::new(), selected: None, error: None, protocol: ProtocolState::Unknown }),
            bound_handle: AtomicU16::new(NO_HANDLE),
            connected: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            sink: Mutex::new(None),
            commands: Mutex::new(None),
            weak: weak.clone(),
        });
        t.client.set_observer(Some(Arc::new(Observer(Arc::downgrade(&t)))));
        t
    }

    pub fn set_owner(&self, owner: Option<Weak<dyn TransportOwner>>) {
        *self.owner.lock().unwrap() = owner;
    }

    fn owner(&self) -> Option<Arc<dyn TransportOwner>> {
        self.owner.lock().unwrap().as_ref().and_then(Weak::upgrade)
    }

    fn changed(&self) {
        if let Some(o) = self.owner() {
            o.changed(&self.hub_id);
        }
    }

    pub fn hub_id(&self) -> &str {
        &self.hub_id
    }

    pub fn hub_name(&self) -> &str {
        &self.hub_name
    }

    pub fn client(&self) -> &Arc<dyn LinkClientApi> {
        &self.client
    }

    /// Where notification packets go while this transport is the core's.
    pub fn set_sink(&self, sink: Option<Arc<dyn NotificationSink>>) {
        *self.sink.lock().unwrap() = sink;
    }

    // ── Reads for the composite and the UI (any thread) ──

    pub fn remote_devices(&self) -> Vec<RemoteDevice> {
        self.shared.lock().unwrap().devices.clone()
    }

    pub fn selected(&self) -> Option<RemoteDevice> {
        self.shared.lock().unwrap().selected.clone()
    }

    pub fn error(&self) -> Option<String> {
        self.shared.lock().unwrap().error.clone()
    }

    pub fn endpoint(&self) -> Option<Endpoint> {
        self.policy.lock().unwrap().endpoint.clone()
    }

    pub fn bound_serial(&self) -> Option<String> {
        self.policy.lock().unwrap().bound_serial.clone()
    }

    /// True when no session exists or the last one failed. Connecting,
    /// authenticating and ready sessions are all "up" for deciding whether
    /// the hub is really gone.
    pub fn is_session_down(&self) -> bool {
        self.client.state().is_down()
    }

    pub fn wants_connection(&self) -> bool {
        self.policy.lock().unwrap().want_connection
    }

    fn set_error(&self, error: Option<String>) {
        self.shared.lock().unwrap().error = error;
    }

    // ── Connection (serial queue) ──

    /// Open (or re-open) the connection to the hub.
    pub fn connect(&self, endpoint: Endpoint) {
        let w = self.weak.clone();
        self.queue.run_or_post(move || {
            let Some(t) = w.upgrade() else { return };
            {
                let mut p = t.policy.lock().unwrap();
                p.endpoint = Some(endpoint.clone());
                p.want_connection = true;
                p.reconnect_attempt = 0;
                if let Some(r) = p.reconnect.take() {
                    r.cancel();
                }
            }
            t.dial(&endpoint);
        });
    }

    /// The token is chosen once the hello names the hub that answered, so
    /// one hub's token is never offered to another at the same address.
    fn dial(&self, endpoint: &Endpoint) {
        self.policy.lock().unwrap().asked_for_pin = false;
        let w = self.weak.clone();
        self.client.connect(
            endpoint,
            &self.client_name,
            Box::new(move |id: &str| w.upgrade().and_then(|t| t.stored_token(id))),
        );
    }

    /// A hub reached by a typed address whose info endpoint never answered,
    /// or browsed without a `hid` in its TXT record, is known by a stand-in id.
    fn has_provisional_id(&self) -> bool {
        self.hub_id.starts_with("manual:") || self.hub_id.starts_with("service:")
    }

    /// For a stand-in id, the key recording which hub issued its token.
    fn issuer_key(&self) -> String {
        format!("{}#hid", self.hub_id)
    }

    /// The token to offer the hub whose hello names `id` (spec 6.2). Tokens
    /// live under this transport's own id, which for a browsed hub is its
    /// `hid`; the hello must name that same hub, so a host claiming another
    /// hub's id (they are public in TXT) is offered nothing. A stand-in id
    /// has no hub id to compare, so its token goes only to the hub that
    /// issued it, or, for one stored without that record, to the typed
    /// address as before.
    fn stored_token(&self, id: &str) -> Option<String> {
        if self.has_provisional_id() {
            let token = self.tokens.token(&self.hub_id)?;
            if let Some(issuer) = self.tokens.token(&self.issuer_key()) {
                if issuer.to_lowercase() != id.to_lowercase() {
                    return None;
                }
            }
            return Some(token);
        }
        if id.to_lowercase() != self.hub_id.to_lowercase() {
            return None;
        }
        self.tokens.token(&self.hub_id)
    }

    fn store_token(&self, token: &str) {
        self.tokens.set_token(&self.hub_id, token);
        if self.has_provisional_id() {
            if let Some(issuer) = self.client.hub_info().map(|h| h.id) {
                self.tokens.set_token(&self.issuer_key(), &issuer);
            }
        }
    }

    /// The one token this transport could have offered, and its record.
    fn forget_token(&self) {
        self.tokens.remove_token(&self.hub_id);
        if self.has_provisional_id() {
            self.tokens.remove_token(&self.issuer_key());
        }
    }

    /// The browser listed the hub at `endpoint`; `reappeared` says it was
    /// absent from the previous list. A session that is up is left alone
    /// whatever the address says (a dual-stack hub resolves to a different
    /// family from one probe to the next); the new address is kept for the
    /// next dial. A session that is down is dialled now on news only: a new
    /// address, or the hub back after an absence while a backoff wait is
    /// pending. The ladder is not reset, so a hub that keeps refusing cannot
    /// be hammered by browse traffic.
    pub fn hub_seen(&self, endpoint: Endpoint, reappeared: bool) {
        let w = self.weak.clone();
        self.queue.run_or_post(move || {
            let Some(t) = w.upgrade() else { return };
            let dial = {
                let mut p = t.policy.lock().unwrap();
                let moved = p.endpoint.as_ref() != Some(&endpoint);
                p.endpoint = Some(endpoint.clone());
                if !p.want_connection || t.client.state() == ClientState::Ready {
                    false
                } else if moved || (reappeared && p.reconnect.is_some()) {
                    if let Some(r) = p.reconnect.take() {
                        r.cancel();
                    }
                    true
                } else {
                    false
                }
            };
            if dial {
                t.dial(&endpoint);
            }
        });
    }

    /// Bind to one of the hub's devices. The device list may not have
    /// arrived yet, so bind by serial and resolve the handle when it does.
    /// Selecting a device again after the user cancelled pairing (which gave
    /// the connection up) is how they ask to try again. Serial queue.
    pub fn bind(&self, serial: &str) {
        let reconnect = {
            let mut p = self.policy.lock().unwrap();
            if p.bound_serial.as_deref() != Some(serial) {
                p.bound_name = None;
            }
            p.bound_serial = Some(serial.to_string());
            (!p.want_connection).then(|| p.endpoint.clone()).flatten()
        };
        self.resolve_binding();
        self.publish_connected();
        if let Some(e) = reconnect {
            self.connect(e);
        }
        self.changed();
    }

    /// The bound device stays selected while the hub's inventory lacks it
    /// (the hub unreachable, the session restarting, the device dropped off
    /// the hub): a handle-255 placeholder keeps the selection on the device
    /// the user chose.
    fn resolve_binding(&self) {
        let (serial, name) = {
            let p = self.policy.lock().unwrap();
            (p.bound_serial.clone(), p.bound_name.clone())
        };
        let Some(serial) = serial else {
            self.bound_handle.store(NO_HANDLE, Ordering::SeqCst);
            self.shared.lock().unwrap().selected = None;
            return;
        };
        let info = self.client.devices().into_iter().find(|d| d.serial == serial);
        let Some(info) = info else {
            self.bound_handle.store(NO_HANDLE, Ordering::SeqCst);
            let mut s = self.shared.lock().unwrap();
            s.protocol = ProtocolState::Unknown;
            s.selected = Some(RemoteDevice {
                serial,
                name,
                hub_id: self.hub_id.clone(),
                hub_name: self.hub_name.clone(),
                handle: PLACEHOLDER_HANDLE,
                link: None,
                online: false,
                reason: None,
            });
            return;
        };
        self.bound_handle.store(info.handle as u8 as u16, Ordering::SeqCst);
        self.policy.lock().unwrap().bound_name = info.name.clone();
        let device = self.device_from(&info);
        let mut s = self.shared.lock().unwrap();
        s.protocol = protocol_state(&info);
        s.selected = Some(device);
    }

    fn device_from(&self, info: &DeviceInfo) -> RemoteDevice {
        RemoteDevice {
            serial: info.serial.clone(),
            name: info.name.clone(),
            hub_id: self.hub_id.clone(),
            hub_name: self.hub_name.clone(),
            handle: info.handle as u8,
            link: info.link.clone(),
            online: info.state != Some(DeviceState::Offline),
            reason: offline_reason(info, &self.hub_name),
        }
    }

    fn client_state_changed(&self, state: ClientState) {
        match &state {
            ClientState::Ready => {
                {
                    let mut p = self.policy.lock().unwrap();
                    p.reconnect_attempt = 0;
                    p.asked_for_pin = false;
                    // Cleared below; publish_connected re-shows it.
                    p.protocol_notice = None;
                }
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.set_error(None);
            }
            ClientState::AwaitingAuth { needs_pairing: true } => {
                let pin = {
                    let mut p = self.policy.lock().unwrap();
                    p.asked_for_pin = true;
                    p.pending_pin.take()
                };
                match pin {
                    Some(pin) => self.send_pin(pin),
                    None => self.pair(),
                }
            }
            ClientState::Failed(reason) => {
                self.set_error(Some(reason.clone()));
                self.hub_closed(CloseDisposition::from_code(self.client.last_close_code()));
                // The owner reads is_connected to decide what to do about
                // the failure, so it must already say false.
                self.publish_connected();
                if let Some(o) = self.owner() {
                    o.connection_failed(&self.hub_id);
                }
            }
            _ => {}
        }
        self.publish_connected();
        self.changed();
    }

    /// What the hub's close code asks for (spec 5). 4001 ends a session
    /// that did not authenticate in time: when that session was waiting for
    /// a PIN, the PIN decides (one already typed redials now, a prompt still
    /// up redials on its answer, with neither the transport stops rather
    /// than loop). A session that offered a token was closed for some other
    /// reason (a bridge closes an address's oldest unauthenticated session
    /// when a third opens) and is retried.
    fn hub_closed(&self, disposition: CloseDisposition) {
        match disposition {
            CloseDisposition::Reconnect => self.schedule_reconnect(),
            CloseDisposition::Final => self.stop_connecting(),
            CloseDisposition::AuthEnded => {
                let (pending, showing, asked) = {
                    let p = self.policy.lock().unwrap();
                    (p.pending_pin.is_some(), p.pairing_prompt_showing, p.asked_for_pin)
                };
                if pending {
                    self.redial_now();
                } else if showing {
                } else if asked {
                    self.stop_connecting();
                } else {
                    self.schedule_reconnect();
                }
            }
            CloseDisposition::Revoked => {
                self.forget_token();
                self.schedule_reconnect();
            }
        }
    }

    /// The hub said not to come back. Selecting the device again, or a PIN
    /// typed into a prompt still on screen, opens a new session.
    fn stop_connecting(&self) {
        let mut p = self.policy.lock().unwrap();
        p.want_connection = false;
        if let Some(r) = p.reconnect.take() {
            r.cancel();
        }
    }

    fn redial_now(&self) {
        let endpoint = {
            let mut p = self.policy.lock().unwrap();
            let Some(e) = p.endpoint.clone() else { return };
            p.want_connection = true;
            if let Some(r) = p.reconnect.take() {
                r.cancel();
            }
            e
        };
        self.dial(&endpoint);
    }

    fn pair(&self) {
        let Some(owner) = self.owner() else {
            self.set_error(Some("This hub needs pairing.".into()));
            return;
        };
        if self.policy.lock().unwrap().pairing_prompt_showing {
            return;
        }
        // A hub the user did not pick (the composite chose it because it was
        // open or held a token) gives up rather than raise a prompt nobody
        // asked for; selecting it then asks for the PIN.
        if !owner.may_prompt_for_pairing(&self.hub_id) {
            return self.pairing_answered(None);
        }
        self.policy.lock().unwrap().pairing_prompt_showing = true;
        let w = self.weak.clone();
        let request =
            PairingRequest { hub_id: self.hub_id.clone(), hub_name: self.hub_name.clone(), pin_source_fixed: self.client.pin_source_is_fixed() };
        let shown = owner.prompt_for_pairing(
            request,
            Box::new(move |pin| {
                let Some(t) = w.upgrade() else { return };
                t.policy.lock().unwrap().pairing_prompt_showing = false;
                t.pairing_answered(pin);
            }),
        );
        if !shown {
            self.policy.lock().unwrap().pairing_prompt_showing = false;
            self.set_error(Some("This hub needs pairing.".into()));
            self.changed();
        }
    }

    fn pairing_answered(&self, pin: Option<String>) {
        let Some(pin) = pin else {
            {
                let mut p = self.policy.lock().unwrap();
                p.want_connection = false;
                if let Some(r) = p.reconnect.take() {
                    r.cancel();
                }
            }
            self.client.disconnect();
            // A hub that asks to pair has refused any token we hold (revoked,
            // or the hub was reset). Keeping it would let the composite
            // auto-select this hub again at once and ask for the PIN again.
            self.forget_token();
            if let Some(o) = self.owner() {
                o.pairing_cancelled(&self.hub_id);
            }
            return;
        };
        // The hub gives a client 30 s to authenticate; a slower answer finds
        // the socket closed. Hold the PIN for the next connection, and open
        // one now when no reconnect is coming (the hub closed with 4001).
        if !matches!(self.client.state(), ClientState::AwaitingAuth { .. }) {
            let redial = {
                let mut p = self.policy.lock().unwrap();
                p.pending_pin = Some(pin);
                p.reconnect.is_none()
            };
            if self.is_session_down() && redial {
                self.redial_now();
            }
            return;
        }
        self.send_pin(pin);
    }

    fn send_pin(&self, pin: String) {
        let w = self.weak.clone();
        self.client.pair(
            &pin,
            &self.client_name,
            Role::Control,
            Box::new(move |result| {
                let Some(t) = w.upgrade() else { return };
                let w2 = Arc::downgrade(&t);
                t.queue.run_or_post(move || {
                    let Some(t) = w2.upgrade() else { return };
                    match result {
                        // An open-access hub grants a session without a token.
                        Ok(token) => {
                            if !token.is_empty() {
                                t.store_token(&token);
                            }
                        }
                        Err(e) => {
                            t.set_error(Some(format!("Pairing failed: {e}")));
                            // A wrong PIN leaves the hub waiting; ask again.
                            if matches!(e, ClientError::Rejected { .. }) {
                                t.pair();
                            }
                            t.changed();
                        }
                    }
                });
            }),
        );
    }

    /// 1 s, 2 s, 4 s ... capped at 30 s (spec 5).
    fn schedule_reconnect(&self) {
        let mut p = self.policy.lock().unwrap();
        let (true, Some(endpoint)) = (p.want_connection, p.endpoint.clone()) else { return };
        let factor = 1u32.checked_shl(p.reconnect_attempt).unwrap_or(u32::MAX);
        let delay = self.tuning.reconnect_base.saturating_mul(factor).min(self.tuning.reconnect_cap);
        p.reconnect_attempt = p.reconnect_attempt.saturating_add(1);
        if let Some(r) = p.reconnect.take() {
            r.cancel();
        }
        let w = self.weak.clone();
        p.reconnect = Some(self.queue.after(delay, move || {
            let Some(t) = w.upgrade() else { return };
            {
                let mut p = t.policy.lock().unwrap();
                if !p.want_connection {
                    return;
                }
                p.reconnect = None;
            }
            t.dial(&endpoint);
        }));
    }

    fn remote_devices_changed(&self, infos: Vec<DeviceInfo>) {
        let devices = infos.iter().map(|i| self.device_from(i)).collect();
        self.shared.lock().unwrap().devices = devices;
        self.resolve_binding();
        self.publish_connected();
        self.changed();
    }

    /// Only a board this Console can drive counts as connected; a legacy or
    /// unknown-protocol board stays not-connected with a reason.
    fn publish_connected(&self) {
        let handle = self.bound_handle.load(Ordering::SeqCst);
        let devices = self.client.devices();
        let bound = (handle != NO_HANDLE).then(|| devices.iter().find(|d| d.handle as u8 as u16 == handle)).flatten();
        let online = handle != NO_HANDLE && bound.is_none_or(|b| b.state != Some(DeviceState::Offline));
        let reachable = self.client.state() == ClientState::Ready && online;
        let protocol = self.shared.lock().unwrap().protocol;
        let reason = if reachable {
            unusable_reason(&protocol, self.client.hub_proto().map(|p| p.minor), &self.hub_name)
        } else {
            bound.and_then(|b| offline_reason(b, &self.hub_name))
        };
        let mut value = reachable && reason.is_none();
        // The board's command set is read before it counts as connected, as
        // a USB board's is at open.
        if value {
            let generation = self.generation.load(Ordering::SeqCst);
            if !self.commands.lock().unwrap().as_ref().is_some_and(|(g, _)| *g == generation) {
                value = false;
                self.read_commands(generation);
            }
        }
        let was = self.connected.swap(value, Ordering::SeqCst);
        // Shown and cleared without disturbing another error, such as a
        // pairing failure, that is already on screen.
        let mut p = self.policy.lock().unwrap();
        if reason != p.protocol_notice {
            let mut s = self.shared.lock().unwrap();
            match &reason {
                Some(r) => s.error = Some(r.clone()),
                None if s.error == p.protocol_notice => s.error = None,
                None => {}
            }
            p.protocol_notice = reason;
        }
        drop(p);
        if was != value {
            log::info!("link client: {} {}", self.hub_name, if value { "connected" } else { "not connected" });
        }
    }

    /// Reads SYS.PAGE_COMMANDS off the serial queue, then publishes again.
    fn read_commands(&self, generation: u64) {
        {
            let mut p = self.policy.lock().unwrap();
            if p.reading_commands == Some(generation) {
                return;
            }
            p.reading_commands = Some(generation);
        }
        let w = self.weak.clone();
        let spawned = std::thread::Builder::new().name("DSPi Link commands".into()).spawn(move || {
            let Some(t) = w.upgrade() else { return };
            let cmd = vc::SYS::PAGE_COMMANDS;
            let set = CommandSet::read(|page| t.send_command(&CmdRequest::get(&cmd, page as u16, 64), false));
            if t.generation.load(Ordering::SeqCst) == generation {
                *t.commands.lock().unwrap() = Some((generation, set));
            }
            let w2 = Arc::downgrade(&t);
            t.queue.post(move || {
                let Some(t) = w2.upgrade() else { return };
                {
                    let mut p = t.policy.lock().unwrap();
                    if p.reading_commands == Some(generation) {
                        p.reading_commands = None;
                    }
                }
                t.publish_connected();
                t.changed();
            });
        });
        if spawned.is_err() {
            self.policy.lock().unwrap().reading_commands = None;
        }
    }

    /// Detach from the hub: no reconnect, the socket closed.
    pub fn disconnect(&self) {
        let w = self.weak.clone();
        self.queue.run_or_post(move || {
            let Some(t) = w.upgrade() else { return };
            t.stop_connecting();
            t.client.disconnect();
        });
    }

    /// The command layer gave up on the link (a bulk read that never
    /// answered): drop the socket so the core sees connected=false, then
    /// come back with backoff.
    pub fn mark_disconnected(&self) {
        let w = self.weak.clone();
        self.queue.run_or_post(move || {
            let Some(t) = w.upgrade() else { return };
            if !t.policy.lock().unwrap().want_connection {
                return;
            }
            t.client.disconnect();
            t.connected.store(false, Ordering::SeqCst);
            t.schedule_reconnect();
            t.changed();
        });
    }

    // ── Commands (any thread) ──

    fn is_ui_thread(&self) -> bool {
        self.ui_thread == Some(std::thread::current().id())
    }

    fn wait_limit(&self) -> Duration {
        if self.is_ui_thread() || crate::transport::reads_capped() {
            self.tuning.ui_wait
        } else {
            self.tuning.background_wait
        }
    }

    /// Refuse what must never go to the hub (macOS `refusesPagedRequest`,
    /// Windows `SendRefusal`), or None.
    fn local_refusal(&self, req: &CmdRequest) -> Option<VcStatus> {
        let protocol = self.shared.lock().unwrap().protocol;
        // A legacy board, or one behind a hub older than 1.3 that does not
        // say, would run a paged request as an unrelated 1.1.6 opcode.
        match protocol {
            ProtocolState::Unknown => return Some(VcStatus::NoDevice),
            ProtocolState::Paged { .. } => {}
            _ => return Some(VcStatus::Unsupported),
        }
        if req.page() == 0 {
            return Some(VcStatus::VcUnknown);
        }
        if req.dir == Dir::Get && req.w_length == 0 {
            return Some(VcStatus::VcLength);
        }
        // Bootloader entry is never sent over Link: only the computer the
        // board is plugged into can update it.
        if req.dir == Dir::Set && req.id() == vc::SYS::ENTER_BOOTLOADER.id {
            return Some(VcStatus::Denied);
        }
        None
    }

    /// One command through the client, waiting for its answer.
    fn send_command(&self, req: &CmdRequest, report_lock: bool) -> Result<Vec<u8>, VcStatus> {
        let handle = self.bound_handle.load(Ordering::SeqCst);
        if handle == NO_HANDLE {
            return Err(VcStatus::NoDevice);
        }
        // A UI-thread caller cannot be left waiting on the network: with no
        // ready session the answer is known now.
        if self.is_ui_thread() && self.client.state() != ClientState::Ready {
            return Err(VcStatus::NoDevice);
        }
        let link = match req.dir {
            Dir::Get => LinkCmdRequest::get(0, handle as u8, req.b_request, req.w_value, req.w_index, req.w_length),
            Dir::Set => LinkCmdRequest::set(0, handle as u8, req.b_request, req.w_value, req.w_index, req.payload.clone()),
        };
        debug_assert_eq!(link.direction, if req.dir == Dir::Get { Direction::Get } else { Direction::Set });
        let (tx, rx) = mpsc::sync_channel(1);
        self.client.command(
            link,
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
        );
        let Ok(response) = rx.recv_timeout(self.wait_limit()) else { return Err(VcStatus::Timeout) };
        if !response.status.is_known() {
            self.notices.post_unknown_status(req.id(), req.w_value, response.status.raw());
        }
        if response.status == LinkStatus::OK {
            return Ok(response.payload);
        }
        if response.status == LinkStatus::LOCKED && report_lock {
            self.notices.post_lock(lock_text::LOCKED);
        }
        Err(VcStatus::from_u8(response.status.raw()))
    }

    fn await_snapshot(&self, handle: u8) -> Option<Vec<u8>> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.client.snapshot(
            handle,
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
        );
        rx.recv_timeout(self.wait_limit()).ok()?.ok()?.bulk()
    }

    fn has_cap(&self, cap: &str) -> bool {
        self.client.capabilities().iter().any(|c| c == cap)
    }
}

/// A board whose object carries protocol major 1 is paged; no protocol at
/// all is a legacy board, or a hub older than spec 1.3 that does not say,
/// and either way it takes no paged command.
pub fn protocol_state(info: &DeviceInfo) -> ProtocolState {
    match info.protocol {
        None => ProtocolState::Unknown,
        Some(p) if p.major == vc::PROTOCOL_MAJOR as u32 => ProtocolState::Paged { major: p.major as u8, minor: p.minor.min(255) as u8 },
        Some(p) => ProtocolState::Unsupported { major: p.major.min(255) as u8 },
    }
}

/// A hub that let go of a board because another controller took its Wi-Fi
/// control says so.
pub fn offline_reason(d: &DeviceInfo, hub_name: &str) -> Option<String> {
    if d.state != Some(DeviceState::Offline) {
        return None;
    }
    let who = d.holder_name().filter(|n| !n.is_empty()).unwrap_or("another controller");
    match d.offline_reason()? {
        OfflineReason::Taken => Some(format!("{hub_name} was disconnected because {who} took control of this DSPi.")),
        OfflineReason::InUse => Some(format!("{hub_name} cannot reach this DSPi: it is in use by {who}.")),
        _ => None,
    }
}

/// Why a reachable board cannot be driven, or None when it can. A board
/// without `protocol` is either legacy firmware or behind a hub older than
/// spec 1.3, which does not say (spec 7.4, 13.1); the hub's version tells
/// the two apart.
pub fn unusable_reason(state: &ProtocolState, hub_minor: Option<u32>, hub_name: &str) -> Option<String> {
    match state {
        ProtocolState::Paged { .. } => None,
        ProtocolState::Unsupported { major } => {
            Some(format!("This board speaks a newer DSPi protocol (version {major}). Update DSPi Console to use it."))
        }
        ProtocolState::Legacy(_) | ProtocolState::Unknown => {
            if hub_minor.is_some_and(|m| m < 3) {
                Some(format!("{hub_name} runs an older DSPi Link that cannot reach boards on firmware 1.1.7. Update the software on that hub."))
            } else {
                Some("This board runs firmware older than 1.1.7. Update it over USB with DSPi Console on the computer it is plugged into.".into())
            }
        }
    }
}

impl Transport for NetworkTransport {
    fn session(&self) -> SessionId {
        self.client.session_id()
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn exec(&self, req: &CmdRequest) -> Result<Vec<u8>, VcStatus> {
        if let Some(r) = self.local_refusal(req) {
            return Err(r);
        }
        self.send_command(req, true)
    }

    /// The hub's snapshot when it offers one (it can answer from its cache
    /// in a single reply), else one single-shot STORE.ALL_PARAMS GET; never
    /// the chunked form over Link (spec 8.2).
    fn read_bulk(&self, len: usize) -> Result<Vec<u8>, VcStatus> {
        let handle = self.bound_handle.load(Ordering::SeqCst);
        if handle == NO_HANDLE {
            return Err(VcStatus::NoDevice);
        }
        if self.is_ui_thread() && self.client.state() != ClientState::Ready {
            return Err(VcStatus::NoDevice);
        }
        if self.has_cap(capability::SNAPSHOT) {
            if let Some(mut blob) = self.await_snapshot(handle as u8) {
                if blob.len() >= len {
                    blob.truncate(len);
                    return Ok(blob);
                }
            }
        }
        let cmd = vc::STORE::ALL_PARAMS;
        let req = CmdRequest::get(&cmd, 0, len.min(u16::MAX as usize) as u16);
        if let Some(r) = self.local_refusal(&req) {
            return Err(r);
        }
        let mut blob = self.send_command(&req, true)?;
        if blob.len() < len {
            return Err(VcStatus::Error);
        }
        blob.truncate(len);
        Ok(blob)
    }

    /// One single-shot STORE.ALL_PARAMS SET.
    fn write_bulk(&self, blob: &[u8]) -> VcStatus {
        let req = CmdRequest::set(&vc::STORE::ALL_PARAMS, 0, blob);
        if let Some(r) = self.local_refusal(&req) {
            return r;
        }
        match self.send_command(&req, true) {
            Ok(_) => VcStatus::Ok,
            Err(s) => s,
        }
    }

    fn protocol(&self) -> ProtocolState {
        self.shared.lock().unwrap().protocol
    }

    /// From the board's own SYS.PAGE_COMMANDS, read once per connection.
    fn implements(&self, cmd: &VendorCommand, set: bool) -> Option<bool> {
        let generation = self.generation.load(Ordering::SeqCst);
        self.commands.lock().unwrap().as_ref().filter(|(g, _)| *g == generation).and_then(|(_, c)| c.implements(cmd, set))
    }

    fn caps(&self) -> TransportCaps {
        // A TIMEOUT through a hub may be a slow hop, so a read gets one retry.
        TransportCaps { is_remote: true, retries_timed_out_reads: true, link: crate::transport::LinkKind::Hub }
    }

    /// A hub without the `lock` capability serialises commands itself, so
    /// the step is skipped (spec 7.7). Any other failure to get the lock
    /// fails the flow rather than letting it run unlocked. A viewer is
    /// refused `denied`, which is about this console's role.
    fn acquire_lock(&self, reason: &str, timeout: Duration) -> bool {
        if !self.has_cap(capability::LOCK) {
            return true;
        }
        self.notices.note(lock_text::LOCKED);
        let handle = self.bound_handle.load(Ordering::SeqCst);
        if handle == NO_HANDLE {
            self.notices.note(lock_text::NOT_CONNECTED);
            return false;
        }
        let ms = timeout.min(MAX_LOCK_TIMEOUT).as_millis() as i64;
        let (tx, rx) = mpsc::sync_channel(1);
        // A grant that lands after the caller gave up is released at once,
        // or it would lock everyone out until it expired (Windows).
        let abandoned = Arc::new(AtomicBool::new(false));
        let gave_up = Arc::clone(&abandoned);
        let client = Arc::downgrade(&self.client);
        self.client.acquire_lock(
            handle as u8,
            Some(reason.to_string()),
            Some(ms),
            Box::new(move |r| {
                if gave_up.load(Ordering::SeqCst) {
                    if r.is_ok() {
                        if let Some(c) = client.upgrade() {
                            c.release_lock(handle as u8);
                        }
                    }
                    return;
                }
                let _ = tx.send(r);
            }),
        );
        let outcome = rx.recv_timeout(self.wait_limit());
        if outcome.is_err() {
            abandoned.store(true, Ordering::SeqCst);
            // The completion may have raced the flag; drain it.
            if let Ok(Ok(())) = rx.try_recv() {
                self.client.release_lock(handle as u8);
            }
        }
        match outcome {
            Ok(Ok(())) => true,
            Ok(Err(ClientError::Rejected { code, .. })) if code == crate::link::status::error_code::DENIED => {
                self.notices.post_lock(lock_text::DENIED);
                false
            }
            _ => {
                self.notices.post_lock(lock_text::LOCKED);
                false
            }
        }
    }

    /// Fire and forget: the release travels on the same socket after the
    /// flow's last command (one writer keeps them in order), and a lost one
    /// expires on the hub.
    fn release_lock(&self) {
        let handle = self.bound_handle.load(Ordering::SeqCst);
        if !self.has_cap(capability::LOCK) || handle == NO_HANDLE {
            return;
        }
        self.client.release_lock(handle as u8);
    }
}
