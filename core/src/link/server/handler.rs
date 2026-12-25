//! The server-side protocol brain for one connection (spec 5-8): it takes
//! whole WebSocket messages (a text frame of JSON, a binary data-plane
//! frame), authenticates, drives the [`LinkHub`] as one session, and turns
//! hub events into outbound messages. No socket and no runtime in it, so the
//! tests feed it decoded input and assert what it emits.
//!
//! Port of the macOS `LinkSessionHandler`, with these choices from the
//! Windows `LinkSessionHandler`:
//! - a request that is valid JSON with an `id` but whose fields do not decode
//!   answers `bad_request` (macOS closes with 4000); anything else that does
//!   not decode closes with 4000 as on both;
//! - a request before authentication is answered `unauthenticated` only when
//!   it carries an `id` (an event wants no answer);
//! - a failed `auth.*` from an address that has reached the failure limit
//!   closes the connection with 4001 (spec 5);
//! - a session opened for a paired client is checked again once registered,
//!   so a revoke or role change that landed in between is not missed;
//! - `poll.subscribe` range-checks slot, req, val and idx too, and refuses a
//!   board whose protocol major is not 1;
//! - `auth.revoke` answers before revoking (revoking one's own client closes
//!   the connection); `hub.rename` trims, and refuses an empty name.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use serde_json::json;

use crate::link::frames::{CmdRequest, CmdResponse, Frame, FrameErrorKind, FrameType, PollFrame};
use crate::link::hub::poll::{PollGrant, PollRequest, PollSpec as HubPollSpec, MAX_SLOT};
use crate::link::hub::registry::RegistryEvent;
use crate::link::hub::relay::RelayItem;
use crate::link::hub::{HubSession, LinkHub, SessionCallbacks, MAX_LOCK_TIMEOUT};
use crate::link::messages::{
    capability, AuthListBody, AuthMode, AuthOkBody, AuthPair, AuthToken, DeviceEvent, DeviceListBody,
    DeviceRemoved, ErrReply, HelloHub, HubInfo, HubKind, HubStatsBody, Limits, Message, OkReply,
    PolicyDescriptor, PollError, PollSubscribeBody, ProtoVersion, SnapshotBody,
};
use crate::link::policy::Role;
use crate::link::status::{close_code, error_code, error_code_for, LinkStatus};

/// The largest command payload, and the largest reassembled WebSocket
/// message; both advertised in hello and enforced.
pub const MAX_PAYLOAD: usize = 8192;
pub const MAX_FRAME: usize = 65536;
pub const MAX_INFLIGHT: u64 = 8;
pub const POLL_MAX_HZ: u64 = 20;
pub const POLL_BUDGET_BPS: u64 = 200_000;
/// A lock's timeout when `lock.acquire` names none.
pub const DEFAULT_LOCK_TIMEOUT_MS: i64 = 10_000;

/// Unanswered commands a connection may have before it is closed with
/// 1013. It counts replies already decided that wait behind a slow command,
/// so it sits far above max_inflight: a client without an in-flight limiter
/// streaming through a 5 s bulk timeout must survive (macOS).
pub const MAX_HELD_REPLIES: u64 = 4096;

/// One message for the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outbound {
    Text(String),
    Binary(Vec<u8>),
    Close(u16),
}

/// Where the handler's output goes; may be called from any thread, in order.
pub type Emit = Arc<dyn Fn(Outbound) + Send + Sync>;
/// Runs a state change on the connection's dispatcher (a revocation arrives
/// on another thread). Inline in tests.
pub type Perform = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

/// What the hello says about this hub besides the auth store's identity.
#[derive(Clone, Debug)]
pub struct HandlerConfig {
    pub app_version: String,
    pub web: bool,
}

impl Default for HandlerConfig {
    fn default() -> Self {
        HandlerConfig { app_version: "0".into(), web: false }
    }
}

#[derive(Default)]
struct State {
    session: Option<Arc<HubSession>>,
}

#[derive(Default)]
struct Replies {
    next_slot: u64,
    next_to_send: u64,
    held: HashMap<u64, CmdResponse>,
    closed_for_flooding: bool,
}

struct Inner {
    weak: Weak<Inner>,
    hub: Arc<LinkHub>,
    peer: String,
    config: HandlerConfig,
    emit: Emit,
    perform: Perform,
    state: Mutex<State>,
    replies: Mutex<Replies>,
    /// Serialises the relay drain so two wakers can't reorder frames.
    drain: Mutex<()>,
}

pub struct SessionHandler {
    inner: Arc<Inner>,
}

/// The outcome of the gated part of an auth message, acted on outside the
/// gate (the auth store must not be called inside it).
enum Gated {
    Reply(Outbound),
    Opened { session: Arc<HubSession>, cid: Option<i64>, role: Role, token: Option<String>, replaced: Option<Arc<HubSession>> },
    Failed(&'static str),
}

impl SessionHandler {
    pub fn new(hub: Arc<LinkHub>, peer: impl Into<String>, config: HandlerConfig, emit: Emit, perform: Perform) -> Self {
        let inner = Arc::new_cyclic(|weak| Inner {
            weak: weak.clone(),
            hub,
            peer: peer.into(),
            config,
            emit,
            perform,
            state: Mutex::new(State::default()),
            replies: Mutex::new(Replies::default()),
            drain: Mutex::new(()),
        });
        SessionHandler { inner }
    }

    /// A handler whose state changes run inline (tests).
    pub fn inline(hub: Arc<LinkHub>, peer: impl Into<String>, config: HandlerConfig, emit: Emit) -> Self {
        Self::new(hub, peer, config, emit, Arc::new(|f: Box<dyn FnOnce() + Send>| f()))
    }

    pub fn is_authenticated(&self) -> bool {
        self.inner.current().is_some()
    }

    /// The session this connection drives, if any.
    pub fn session(&self) -> Option<Arc<HubSession>> {
        self.inner.current()
    }

    pub fn receive_text(&self, text: &str) {
        self.inner.receive_text(text)
    }

    pub fn receive_binary(&self, data: &[u8]) {
        self.inner.receive_binary(data)
    }

    /// The connection closed: the hub session and what it held (polls, lock)
    /// go with it.
    pub fn connection_closed(&self) {
        let s = self.inner.state.lock().unwrap().session.take();
        if let Some(s) = s {
            self.inner.hub.close_session(s.id());
        }
    }
}

fn err(id: Option<i64>, code: &str, msg: Option<&str>) -> Outbound {
    Outbound::Text(Message::Err(ErrReply::new(id, code, msg.map(str::to_string))).encode())
}

fn err_field(id: i64, code: &str, msg: &str, field: &str) -> Outbound {
    let mut e = ErrReply::new(Some(id), code, Some(msg.to_string()));
    e.field = Some(field.to_string());
    Outbound::Text(Message::Err(e).encode())
}

fn ok_empty(id: i64) -> Outbound {
    Outbound::Text(Message::Ok(OkReply::empty(Some(id))).encode())
}

fn ok_body<T: serde::Serialize>(id: i64, body: &T) -> Outbound {
    Outbound::Text(Message::Ok(OkReply::with_body(Some(id), body)).encode())
}

fn frame_out(frame: Frame) -> Option<Outbound> {
    frame.encode().ok().map(Outbound::Binary)
}

/// The header tag of a binary frame, when the header is all there.
fn tag_of(data: &[u8]) -> Option<u16> {
    (data.len() >= 4).then(|| u16::from_le_bytes([data[2], data[3]]))
}

/// A handle from JSON as the byte binary frames carry, or `None` when it is
/// outside that range and so names no device.
fn device_handle(handle: i64) -> Option<u8> {
    u8::try_from(handle).ok()
}

impl Inner {
    fn current(&self) -> Option<Arc<HubSession>> {
        self.state.lock().unwrap().session.clone()
    }

    fn role(&self) -> Role {
        self.current().map_or(Role::Viewer, |s| s.role())
    }

    fn send(&self, out: Outbound) {
        (self.emit)(out)
    }

    fn send_message(&self, message: Message) {
        self.send(Outbound::Text(message.encode()))
    }

    // ── Inbound ──

    fn receive_text(&self, text: &str) {
        match Message::decode(text) {
            Ok(message) => self.dispatch(message),
            Err(e) => match (e.id, e.t.as_deref()) {
                (Some(id), Some(t)) if t != "hello" => {
                    self.send(err(Some(id), error_code::BAD_REQUEST, Some("Malformed message")));
                }
                _ => self.send(Outbound::Close(close_code::PROTOCOL_ERROR)),
            },
        }
    }

    fn receive_binary(&self, data: &[u8]) {
        // No data-plane traffic before auth (spec 5): dropped silently.
        let Some(session) = self.current() else { return };
        let frame = match Frame::decode(data) {
            Ok(f) => f,
            Err(e) => {
                // Spec 8: an unknown request type (below 0x80) gets
                // UNSUPPORTED under its own tag; a CMD whose header is
                // readable but whose body is not gets BAD_FRAME (8.1).
                let status = match (e.kind, e.frame_type) {
                    (FrameErrorKind::UnknownType, _) if e.value < 0x80 => Some(LinkStatus::UNSUPPORTED),
                    (FrameErrorKind::UnknownType, _) => None,
                    (_, Some(t)) if t == FrameType::CmdRequest as u8 => Some(LinkStatus::BAD_FRAME),
                    _ => None,
                };
                if let (Some(status), Some(tag)) = (status, e.tag.or_else(|| tag_of(data))) {
                    if let Some(slot) = self.reserve_reply() {
                        self.reply(slot, CmdResponse { tag, status, payload: vec![] });
                    }
                }
                return;
            }
        };
        match frame {
            Frame::CmdRequest(req) => {
                if let Some(slot) = self.reserve_reply() {
                    self.handle_command(req, &session, slot);
                }
            }
            Frame::FwData(chunk) => {
                // fw.install is not implemented, so no transfer can be open.
                // The spec has no "no transfer" status; UNSUPPORTED says the
                // feature is missing.
                let ack = crate::link::frames::FwDataAck { tag: chunk.tag, offset: chunk.offset, status: LinkStatus::UNSUPPORTED };
                if let Some(out) = frame_out(Frame::FwDataAck(ack)) {
                    self.send(out);
                }
            }
            _ => {} // hub-to-client types from a client: ignored
        }
    }

    // ── Reply order (spec 8.2) ──

    /// Takes the next reply slot, or `None` once the client has outrun the
    /// hub (closed with 1013, once).
    fn reserve_reply(&self) -> Option<u64> {
        let mut r = self.replies.lock().unwrap();
        if r.closed_for_flooding {
            return None;
        }
        if r.next_slot - r.next_to_send >= MAX_HELD_REPLIES {
            r.closed_for_flooding = true;
            drop(r);
            self.send(Outbound::Close(close_code::TRY_AGAIN_LATER));
            return None;
        }
        let slot = r.next_slot;
        r.next_slot += 1;
        Some(slot)
    }

    /// Replies leave in the order their requests arrived, whichever path
    /// answers them; emitting under the lock keeps two completing threads
    /// from reordering the flush.
    fn reply(&self, slot: u64, response: CmdResponse) {
        let mut r = self.replies.lock().unwrap();
        r.held.insert(slot, response);
        loop {
            let next = r.next_to_send;
            let Some(resp) = r.held.remove(&next) else { break };
            r.next_to_send += 1;
            if let Some(out) = frame_out(Frame::CmdResponse(resp)) {
                self.send(out);
            }
        }
    }

    fn handle_command(&self, req: CmdRequest, session: &HubSession, slot: u64) {
        if req.payload.len() > MAX_PAYLOAD || req.w_length as usize > MAX_PAYLOAD {
            return self.reply(slot, CmdResponse { tag: req.tag, status: LinkStatus::TOO_LARGE, payload: vec![] });
        }
        let w = self.weak.clone();
        self.hub.submit(
            req,
            session.id(),
            Box::new(move |response| {
                if let Some(i) = w.upgrade() {
                    i.reply(slot, response);
                }
            }),
        );
    }

    // ── Dispatch ──

    fn dispatch(&self, message: Message) {
        match message {
            Message::HelloClient(_) => return self.handle_hello(),
            Message::AuthToken(m) => return self.handle_auth_token(m),
            Message::AuthPair(m) => return self.handle_auth_pair(m),
            _ => {}
        }
        if self.current().is_none() {
            // Events carry no id and want no answer.
            if let Some(id) = message.request_id() {
                self.send(err(Some(id), error_code::UNAUTHENTICATED, None));
            }
            return;
        }
        match message {
            Message::DeviceList(m) => self.handle_device_list(m.id),
            Message::DeviceSnapshot(m) => self.handle_snapshot(m.id, m.handle),
            Message::DeviceRename(m) => self.handle_rename(m.id, m.handle, &m.name),
            Message::PollSubscribe(m) => self.handle_poll_subscribe(m.id, m.handle, &m.polls),
            Message::PollUnsubscribe(m) => self.handle_poll_unsubscribe(m.id, &m.slots),
            Message::LockAcquire(m) => self.handle_lock_acquire(m.id, m.handle, m.timeout_ms),
            Message::LockRelease(m) => self.handle_lock_release(m.id, m.handle),
            Message::AuthList(m) => self.handle_auth_list(m.id),
            Message::AuthRevoke(m) => self.handle_auth_revoke(m.id, m.cid),
            Message::AuthSetRole(m) => self.handle_auth_set_role(m.id, m.cid, m.role),
            Message::HubStats(m) => self.handle_hub_stats(m.id),
            Message::HubRename(m) => self.handle_hub_rename(m.id, &m.name),
            Message::FwInstall(m) if self.is_wireless_device(m.handle) => {
                // The firmware refuses bootloader entry from a wireless link (7.8).
                self.send(err(Some(m.id), error_code::UNSUPPORTED, None));
            }
            other => {
                // Unknown types, and the messages this hub does not
                // implement (fw.install, hub.config.*, hub.wifi.*, ...).
                if let Some(id) = other.request_id() {
                    self.send(err(Some(id), error_code::UNKNOWN_TYPE, None));
                }
            }
        }
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps: Vec<String> = [capability::CMD, capability::NOTIFY, capability::POLL, capability::SNAPSHOT, capability::LOCK, capability::RENAME]
            .iter()
            .map(|s| s.to_string())
            .collect();
        if self.config.web {
            caps.push(capability::WEB.into());
        }
        caps
    }

    fn handle_hello(&self) {
        let auth = &self.hub.auth;
        let mode = auth.auth_mode();
        let hello = HelloHub {
            proto: ProtoVersion::default(),
            hub: HubInfo { id: auth.hub_id(), name: auth.hub_name(), kind: HubKind::Console, version: Some(self.config.app_version.clone()) },
            auth: mode,
            caps: self.capabilities(),
            limits: Some(Limits {
                max_frame: Some(MAX_FRAME as u64),
                max_payload: Some(MAX_PAYLOAD as u64),
                max_inflight: Some(MAX_INFLIGHT),
                poll_max_hz: Some(POLL_MAX_HZ),
                poll_budget_bps: Some(POLL_BUDGET_BPS),
            }),
            pin_source: (mode == AuthMode::Pin).then(|| auth.pin_source().to_string()),
        };
        self.send_message(Message::HelloHub(hello));
        // Open access: every connection is an admin session, opened with the
        // hello (spec 6.1). Under the gate, so a switch to pairing cannot
        // miss the session opened here.
        let opened = self.hub.with_auth_mode_gate(|mode| {
            if mode == AuthMode::None && self.current().is_none() {
                Some(self.open_in_gate(None, Role::Admin))
            } else {
                None
            }
        });
        if let Some((session, replaced)) = opened {
            self.after_open(&session, replaced);
        }
    }

    // ── Auth (spec 6, 7.3) ──

    fn handle_auth_token(&self, m: AuthToken) {
        let auth = Arc::clone(&self.hub.auth);
        // The token is checked outside the gate: the auth store must not be
        // called inside it (its events take the gate).
        let checked = (auth.auth_mode() == AuthMode::Pin).then(|| auth.authenticate(&m.token, &self.peer));
        let gated = self.hub.with_auth_mode_gate(|mode| match mode {
            AuthMode::None => self.confirm_open_access(m.id),
            AuthMode::Pin => match checked {
                None => Gated::Failed(error_code::UNAUTHENTICATED),
                Some(Err(e)) => Gated::Failed(e.error_code()),
                Some(Ok(client)) => {
                    // The same client again keeps its session, polls and
                    // lock included.
                    if let Some(s) = self.current().filter(|s| s.client_id() == Some(client.cid)) {
                        let role = s.role();
                        return Gated::Reply(self.auth_ok(&s, role, m.id, None));
                    }
                    let (session, replaced) = self.open_in_gate(Some(client.cid), client.role);
                    Gated::Opened { session, cid: Some(client.cid), role: client.role, token: None, replaced }
                }
            },
        });
        self.finish_auth(m.id, gated);
    }

    fn handle_auth_pair(&self, m: AuthPair) {
        let auth = Arc::clone(&self.hub.auth);
        let paired = (auth.auth_mode() == AuthMode::Pin)
            .then(|| auth.pair(&m.pin, &m.name, m.role.unwrap_or(Role::Control), &self.peer));
        let gated = self.hub.with_auth_mode_gate(|mode| match mode {
            AuthMode::None => self.confirm_open_access(m.id),
            AuthMode::Pin => match paired {
                None => Gated::Failed(error_code::UNAUTHENTICATED),
                Some(Err(e)) => Gated::Failed(e.error_code()),
                Some(Ok((client, token))) => {
                    let (session, replaced) = self.open_in_gate(Some(client.cid), client.role);
                    Gated::Opened { session, cid: Some(client.cid), role: client.role, token: Some(token), replaced }
                }
            },
        });
        self.finish_auth(m.id, gated);
    }

    /// `none` mode: an auth message is a courtesy for learning the session
    /// id, so it answers with the session opened at hello, still admin,
    /// rather than replacing it and dropping its polls and lock.
    fn confirm_open_access(&self, id: i64) -> Gated {
        match self.current() {
            Some(s) => Gated::Reply(self.auth_ok(&s, Role::Admin, id, None)),
            None => {
                let (session, replaced) = self.open_in_gate(None, Role::Admin);
                Gated::Opened { session, cid: None, role: Role::Admin, token: None, replaced }
            }
        }
    }

    fn finish_auth(&self, id: i64, gated: Gated) {
        match gated {
            Gated::Reply(out) => self.send(out),
            Gated::Failed(code) => {
                self.send(err(Some(id), code, None));
                // The address reached the failure limit: close (spec 5).
                if self.current().is_none() && self.hub.auth.is_blocked(&self.peer) {
                    self.send(Outbound::Close(close_code::AUTH_TIMEOUT));
                }
            }
            Gated::Opened { session, cid, mut role, token, replaced } => {
                self.after_open(&session, replaced);
                if let Some(cid) = cid {
                    // A revoke or role change can land between checking the
                    // token and registering the session, and would miss it.
                    match self.hub.auth.client(cid) {
                        None => {
                            let ours = {
                                let mut st = self.state.lock().unwrap();
                                let ours = st.session.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session));
                                if ours {
                                    st.session = None;
                                }
                                ours
                            };
                            self.hub.close_session(session.id());
                            if ours {
                                self.send(err(Some(id), error_code::UNAUTHENTICATED, None));
                            }
                            return;
                        }
                        Some(current) => {
                            if current.role != role && self.hub.auth.auth_mode() == AuthMode::Pin {
                                self.hub.set_role(cid, current.role);
                            }
                            role = session.role();
                        }
                    }
                }
                log::info!("link server: session {} ({}) for {}", session.id(), role.as_str(), self.peer);
                let ok = self.auth_ok(&session, role, id, token);
                self.send(ok);
            }
        }
    }

    fn auth_ok(&self, s: &HubSession, role: Role, id: i64, token: Option<String>) -> Outbound {
        // 1.3: denied_ids carries command ids; denied ([bRequest, dir]) is
        // always empty, since a bRequest cannot name a paged command.
        let policy = PolicyDescriptor::from_denied(&self.hub.policy.denied_ids(role));
        ok_body(id, &AuthOkBody { session: s.id() as i64, role, token, policy: Some(policy) })
    }

    /// Opens the hub session this connection will drive; inside the gate.
    /// A previous session is replaced and closed by [`Self::after_open`],
    /// outside the gate (releasing polls can wait on a device read).
    fn open_in_gate(&self, cid: Option<i64>, role: Role) -> (Arc<HubSession>, Option<Arc<HubSession>>) {
        let slot: Arc<OnceLock<Weak<HubSession>>> = Arc::new(OnceLock::new());
        let session = self.hub.open_session(role, None, cid, self.callbacks(&slot));
        let _ = slot.set(Arc::downgrade(&session));
        let replaced = self.state.lock().unwrap().session.replace(Arc::clone(&session));
        (session, replaced)
    }

    fn after_open(&self, session: &Arc<HubSession>, replaced: Option<Arc<HubSession>>) {
        if let Some(old) = replaced {
            if !Arc::ptr_eq(&old, session) {
                self.hub.close_session(old.id());
            }
        }
        // Anything relayed before the slot was set.
        self.drain(session);
    }

    fn callbacks(&self, slot: &Arc<OnceLock<Weak<HubSession>>>) -> SessionCallbacks {
        let mine = |slot: &Arc<OnceLock<Weak<HubSession>>>| slot.get().and_then(Weak::upgrade);
        let (w1, s1) = (self.weak.clone(), Arc::clone(slot));
        let notify_ready: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let (Some(i), Some(s)) = (w1.upgrade(), mine(&s1)) {
                i.drain(&s);
            }
        });
        let w2 = self.weak.clone();
        let poll = Arc::new(move |frame: PollFrame| {
            if let Some(i) = w2.upgrade() {
                if let Some(out) = frame_out(Frame::Poll(frame)) {
                    i.send(out);
                }
            }
        });
        let w3 = self.weak.clone();
        let poll_error = Arc::new(move |e: PollError| {
            if let Some(i) = w3.upgrade() {
                i.send_message(Message::PollError(e));
            }
        });
        let w4 = self.weak.clone();
        let device_event = Arc::new(move |e: &RegistryEvent| {
            if let Some(i) = w4.upgrade() {
                i.send_message(match e {
                    RegistryEvent::Added(d) => Message::DeviceAdded(DeviceEvent { device: d.to_device_info() }),
                    RegistryEvent::Changed(d) => Message::DeviceChanged(DeviceEvent { device: d.to_device_info() }),
                    RegistryEvent::Removed { handle, serial } => {
                        Message::DeviceRemoved(DeviceRemoved { handle: *handle as i64, serial: Some(serial.clone()) })
                    }
                });
            }
        });
        // Revoked while connected: the hub has already closed the session;
        // drop it so nothing routes, and close with 4002. On the dispatcher.
        let (w5, s5) = (self.weak.clone(), Arc::clone(slot));
        let closed_by_hub = Box::new(move || {
            let Some(i) = w5.upgrade() else { return };
            let perform = Arc::clone(&i.perform);
            let w = i.weak.clone();
            perform(Box::new(move || {
                let Some(i) = w.upgrade() else { return };
                let Some(closed) = mine(&s5) else { return };
                let was_current = {
                    let mut st = i.state.lock().unwrap();
                    let cur = st.session.as_ref().is_some_and(|s| Arc::ptr_eq(s, &closed));
                    if cur {
                        st.session = None;
                    }
                    cur
                };
                if was_current {
                    i.send(Outbound::Close(close_code::REVOKED));
                }
            }));
        });
        SessionCallbacks {
            notify_ready: Some(notify_ready),
            poll: Some(poll),
            poll_error: Some(poll_error),
            device_event: Some(device_event),
            closed_by_hub: Some(closed_by_hub),
        }
    }

    /// Moves every queued NOTIFY and RESYNC to the wire, in order.
    fn drain(&self, session: &HubSession) {
        let _g = self.drain.lock().unwrap();
        while let Some(item) = session.next_notify() {
            let frame = match item {
                RelayItem::Notify(n) => Frame::Notify(n),
                RelayItem::Resync(r) => Frame::Resync(r),
            };
            if let Some(out) = frame_out(frame) {
                self.send(out);
            }
        }
    }

    // ── Devices (spec 7.4, 7.5) ──

    fn handle_device_list(&self, id: i64) {
        let devices = self.hub.registry.devices().iter().map(|d| d.to_device_info()).collect();
        self.send(ok_body(id, &DeviceListBody { devices }));
    }

    fn handle_snapshot(&self, id: i64, handle: i64) {
        let (Some(session), Some(h)) = (self.current(), device_handle(handle)) else {
            return self.send(err(Some(id), error_code::NO_DEVICE, None));
        };
        let w = self.weak.clone();
        self.hub.snapshot(
            h,
            session.id(),
            Box::new(move |result| {
                let Some(i) = w.upgrade() else { return };
                match result {
                    Ok(snap) => {
                        use base64::Engine;
                        let b64 = base64::engine::general_purpose::STANDARD;
                        let body = SnapshotBody {
                            handle,
                            wire_version: Some(snap.wire_version as i64),
                            age_ms: Some(snap.age.as_millis().min(i64::MAX as u128) as i64),
                            bulk_b64: Some(b64.encode(&snap.bulk)),
                            status_b64: snap.status.as_ref().map(|s| b64.encode(s)),
                        };
                        i.send(ok_body(id, &body));
                    }
                    Err(status) => i.send(err(Some(id), error_code_for(status), None)),
                }
            }),
        );
    }

    fn handle_rename(&self, id: i64, handle: i64, name: &str) {
        let Some(session) = self.current().filter(|s| s.role() != Role::Viewer) else {
            return self.send(err(Some(id), error_code::DENIED, None));
        };
        let Some(h) = device_handle(handle) else {
            return self.send(err(Some(id), error_code::NO_DEVICE, None));
        };
        let w = self.weak.clone();
        self.hub.rename_device(
            h,
            name,
            session.id(),
            Box::new(move |status| {
                let Some(i) = w.upgrade() else { return };
                let out = match status {
                    LinkStatus::OK => ok_empty(id),
                    LinkStatus::LOCKED => err(Some(id), error_code::LOCKED, None),
                    LinkStatus::NO_DEVICE => err(Some(id), error_code::NO_DEVICE, None),
                    LinkStatus::DENIED => err(Some(id), error_code::DENIED, None),
                    LinkStatus::BUSY | LinkStatus::RATE_LIMITED => err(Some(id), error_code::BUSY, None),
                    _ => err(Some(id), error_code::INTERNAL, None),
                };
                i.send(out);
            }),
        );
    }

    fn is_wireless_device(&self, handle: i64) -> bool {
        device_handle(handle)
            .and_then(|h| self.hub.registry.device(h))
            .is_some_and(|d| d.info.link.is_wireless())
    }

    // ── Polls (spec 7.6) ──

    fn handle_poll_subscribe(&self, id: i64, handle: i64, polls: &[crate::link::messages::PollSpec]) {
        let Some(session) = self.current() else { return };
        let Some(h) = device_handle(handle) else {
            return self.send(err(Some(id), error_code::NO_DEVICE, None));
        };
        if let Some(bad) = polls.iter().find(|p| !(0..=MAX_SLOT).contains(&p.slot)) {
            return self.send(err(Some(id), error_code::BAD_REQUEST, Some(&format!("slot {}: slot must be 0 to {MAX_SLOT}", bad.slot))));
        }
        // len 0 is a GET of nothing (spec 7.6, 8.2).
        if let Some(bad) = polls.iter().find(|p| p.len < 1 || p.len > MAX_PAYLOAD as i64) {
            return self.send(err(Some(id), error_code::BAD_REQUEST, Some(&format!("slot {}: len must be 1 to {MAX_PAYLOAD}", bad.slot))));
        }
        if let Some(bad) = polls.iter().find(|p| !(0..=255).contains(&p.req) || !(0..=0xFFFF).contains(&p.val) || !(0..=0xFFFF).contains(&p.idx)) {
            return self.send(err(Some(id), error_code::BAD_REQUEST, Some(&format!("slot {}: poll out of range", bad.slot))));
        }
        // A legacy board takes no paged command, polls included (7.4); only a
        // board that speaks protocol major 1 is polled.
        let legacy = self.hub.is_legacy(h);
        let foreign = self.hub.registry.device(h).and_then(|d| d.info.protocol).is_some_and(|p| p.major != 1);
        if legacy || foreign {
            return self.send(err(Some(id), error_code::UNSUPPORTED, None));
        }
        let requests: Vec<PollRequest> = polls
            .iter()
            .map(|p| PollRequest {
                slot: p.slot,
                spec: HubPollSpec { handle: h, req: p.req as u8, w_value: p.val as u16, w_index: p.idx as u16, len: p.len as u16 },
                hz: p.hz as f64,
            })
            .collect();
        if requests.is_empty() {
            return self.send(ok_body(id, &PollSubscribeBody { granted: vec![] }));
        }
        match self.hub.subscribe_polls(session.id(), &requests) {
            Ok(granted) => {
                let granted = granted
                    .iter()
                    .map(|g: &PollGrant| crate::link::messages::PollGrant { slot: g.slot, hz: g.hz.round() as i64 })
                    .collect();
                self.send(ok_body(id, &PollSubscribeBody { granted }));
            }
            Err(status) => self.send(err(Some(id), error_code_for(status), None)),
        }
    }

    fn handle_poll_unsubscribe(&self, id: i64, slots: &[i64]) {
        let Some(session) = self.current() else { return };
        self.hub.unsubscribe_polls(session.id(), slots);
        self.send(ok_empty(id));
    }

    // ── Locks (spec 7.7) ──

    fn handle_lock_acquire(&self, id: i64, handle: i64, timeout_ms: Option<i64>) {
        let Some(session) = self.current() else { return };
        // A viewer cannot write, so its lock would only block everyone else.
        if session.role() == Role::Viewer {
            return self.send(err(Some(id), error_code::DENIED, None));
        }
        let requested = timeout_ms.unwrap_or(DEFAULT_LOCK_TIMEOUT_MS);
        if requested < 0 {
            return self.send(err_field(id, error_code::BAD_REQUEST, "timeout_ms must not be negative", "timeout_ms"));
        }
        let Some(h) = device_handle(handle) else {
            return self.send(err(Some(id), error_code::NO_DEVICE, None));
        };
        let granted = requested.min(MAX_LOCK_TIMEOUT.as_millis() as i64);
        let status = self.hub.acquire_lock(session.id(), h, Duration::from_millis(granted as u64));
        if status == LinkStatus::OK {
            self.send(ok_body(id, &json!({ "timeout_ms": granted })));
        } else {
            self.send(err(Some(id), error_code_for(status), None));
        }
    }

    fn handle_lock_release(&self, id: i64, handle: i64) {
        let Some(session) = self.current() else { return };
        let Some(h) = device_handle(handle) else {
            return self.send(err(Some(id), error_code::NO_DEVICE, None));
        };
        let status = self.hub.release_lock(session.id(), h);
        if status == LinkStatus::OK {
            self.send(ok_empty(id));
        } else {
            self.send(err(Some(id), error_code_for(status), None));
        }
    }

    // ── Admin (spec 7.3, 7.9) ──

    fn require_admin(&self, id: i64) -> bool {
        if self.role() == Role::Admin {
            return true;
        }
        self.send(err(Some(id), error_code::DENIED, Some("admin role required")));
        false
    }

    fn handle_auth_list(&self, id: i64) {
        if !self.require_admin(id) {
            return;
        }
        let online = self.hub.online_client_ids();
        let clients = self.hub.auth.clients().iter().map(|c| c.to_wire(Some(online.contains(&c.cid)))).collect();
        self.send(ok_body(id, &AuthListBody { clients }));
    }

    fn handle_auth_revoke(&self, id: i64, cid: i64) {
        if !self.require_admin(id) {
            return;
        }
        // Answer first: revoking one's own client closes this connection.
        self.send(ok_empty(id));
        self.hub.auth.revoke(cid);
    }

    fn handle_auth_set_role(&self, id: i64, cid: i64, role: Role) {
        if !self.require_admin(id) {
            return;
        }
        self.hub.auth.set_role(cid, role);
        self.send(ok_empty(id));
    }

    fn handle_hub_stats(&self, id: i64) {
        if !self.require_admin(id) {
            return;
        }
        let body = HubStatsBody {
            sessions: Some(self.hub.remote_session_count() as u64),
            uptime_s: Some(self.hub.uptime().as_secs()),
            devices: Some(self.hub.device_stats()),
        };
        self.send(ok_body(id, &body));
    }

    fn handle_hub_rename(&self, id: i64, name: &str) {
        if !self.require_admin(id) {
            return;
        }
        let name = name.trim();
        if name.is_empty() {
            return self.send(err_field(id, error_code::BAD_REQUEST, "name must not be empty", "name"));
        }
        self.hub.auth.set_hub_name(name);
        self.send(ok_empty(id));
    }
}
