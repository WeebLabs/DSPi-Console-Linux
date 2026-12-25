//! The client half of DSPi Link: one WebSocket to one hub, the session
//! lifecycle of spec section 5, the JSON control plane of section 7 and the
//! binary data plane of section 8. A port of the macOS `LinkClient`.
//!
//! It owns no reconnect policy (the transport above decides when to connect
//! again) but is reusable: a connect after a failure starts a clean session
//! on the same object.
//!
//! Threading: requests may be issued from any thread. State lives behind one
//! lock; completions are always called outside it. State and inventory
//! changes go to the observer's `event` *with the lock held*, in the order
//! they happened, so an observer must only queue them (the network
//! transport posts them to its serial queue). NOTIFY and RESYNC frames go to
//! `frame`, outside the lock, from the socket's reader.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::addr::Endpoint;
use crate::link::frames::{CmdRequest, CmdResponse, Direction, Frame, NotifyFrame, SessionId};
use crate::link::messages::{
    AuthOkBody, AuthPair, AuthToken, DeviceInfo, DeviceListBody, DeviceState, HandleRequest, HelloClient, HelloHub, HubInfo,
    IdOnly, Limits, LockAcquire, Message, OkReply, ProtoVersion, SnapshotBody,
};
use crate::link::policy::Role;
use crate::link::status::LinkStatus;

/// Sub-protocol the hub requires and echoes (spec 4).
pub const SUB_PROTOCOL: &str = "dspi-link-1";
/// PIN sent by the `none`-mode probe; the hub ignores its value there.
const OPEN_ACCESS_PIN: &str = "000000";

/// Timings; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct ClientTuning {
    /// JSON requests.
    pub request_timeout: Duration,
    /// How long a sent command waits for its answer.
    pub command_timeout: Duration,
    /// Bulk transfers: the hub itself waits 5 s for the device and the blob
    /// is thousands of bytes on the wire behind that.
    pub bulk_timeout: Duration,
    /// Keepalive (spec 4): the hub pings every 10 s and drops a session
    /// silent for 30 s; a pong missing for `pong_timeout` means the hub, or
    /// the path to it, has gone, and the session fails so it reconnects.
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
    /// TCP connect plus the WebSocket handshake.
    pub connect_timeout: Duration,
}

impl Default for ClientTuning {
    fn default() -> Self {
        ClientTuning {
            request_timeout: Duration::from_secs(10),
            command_timeout: Duration::from_secs(10),
            bulk_timeout: Duration::from_secs(15),
            ping_interval: Duration::from_secs(15),
            pong_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// Where a connection is, as the transport above sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientState {
    Disconnected,
    Connecting,
    /// `needs_pairing`: no token, or the hub refused the one offered.
    AwaitingAuth { needs_pairing: bool },
    Ready,
    Failed(String),
}

impl ClientState {
    pub fn is_down(&self) -> bool {
        matches!(self, ClientState::Disconnected | ClientState::Failed(_))
    }
}

/// Why a JSON request did not get an `ok`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    NotConnected,
    Timeout,
    /// The hub answered `err` with this code.
    Rejected { code: String, message: Option<String> },
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotConnected => write!(f, "not connected"),
            ClientError::Timeout => write!(f, "the hub did not answer"),
            ClientError::Rejected { code, message: Some(m) } => write!(f, "{m} ({code})"),
            ClientError::Rejected { code, message: None } => write!(f, "{code}"),
            ClientError::Protocol(m) => write!(f, "{m}"),
        }
    }
}

/// What the client reports, in order.
#[derive(Clone, Debug)]
pub enum ClientEvent {
    State(ClientState),
    Devices(Vec<DeviceInfo>),
}

/// The transport above. See the module comment for which thread and lock
/// each is called under.
pub trait ClientObserver: Send + Sync {
    /// Called with the client's lock held: queue it, never call back.
    fn event(&self, event: ClientEvent);
    /// A NOTIFY frame (from the reader, outside the lock).
    fn notify(&self, frame: &NotifyFrame);
    /// A RESYNC for `handle`, or a gap in the notification sequence handled
    /// as one (reason 0).
    fn resync(&self, handle: u8);
}

pub type CmdCompletion = Box<dyn FnOnce(CmdResponse) + Send>;
pub type JsonCompletion = Box<dyn FnOnce(Result<OkReply, ClientError>) + Send>;
/// Looks up the token for the hub id the hello names. Called at most once
/// per connection, outside the lock (it reads a file).
pub type TokenLookup = Box<dyn FnOnce(&str) -> Option<String> + Send>;

/// The calls the network transport makes; implemented by [`LinkClient`] and
/// by test fakes.
pub trait LinkClientApi: Send + Sync {
    fn set_observer(&self, observer: Option<Arc<dyn ClientObserver>>);
    fn connect(&self, endpoint: &Endpoint, client_name: &str, token_lookup: TokenLookup);
    fn disconnect(&self);
    fn pair(&self, pin: &str, client_name: &str, role: Role, completion: Box<dyn FnOnce(Result<String, ClientError>) + Send>);
    fn command(&self, request: CmdRequest, completion: CmdCompletion);
    fn snapshot(&self, handle: u8, completion: Box<dyn FnOnce(Result<SnapshotBody, ClientError>) + Send>);
    fn acquire_lock(&self, handle: u8, reason: Option<String>, timeout_ms: Option<i64>, completion: Box<dyn FnOnce(Result<(), ClientError>) + Send>);
    fn release_lock(&self, handle: u8);
    fn state(&self) -> ClientState;
    fn devices(&self) -> Vec<DeviceInfo>;
    fn hub_info(&self) -> Option<HubInfo>;
    fn hub_proto(&self) -> Option<ProtoVersion>;
    fn capabilities(&self) -> Vec<String>;
    fn pin_source_is_fixed(&self) -> bool;
    fn last_close_code(&self) -> Option<u16>;
    fn session_id(&self) -> SessionId;
    fn role(&self) -> Option<Role>;
}

// ═══════════════════════════════════════════════════════════════════
// The client
// ═══════════════════════════════════════════════════════════════════

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Connecting,
    AwaitingAuth,
    Ready,
    Closed,
}

enum Out {
    Text(String),
    Binary(Vec<u8>),
    Ping,
    Close(u16),
}

struct PendingJson {
    completion: JsonCompletion,
}

struct PendingCmd {
    tag: u16,
    /// Distinguishes this command's timeout from one for an earlier use of
    /// the same tag.
    serial: u64,
    completion: CmdCompletion,
}

struct QueuedCmd {
    request: CmdRequest,
    frame: Vec<u8>,
    wait: Duration,
}

struct Inner {
    phase: Phase,
    /// Bumped on every connect and teardown, so callbacks belonging to a
    /// previous socket (a late frame, a pending timeout) do nothing.
    generation: u64,
    out: Option<UnboundedSender<Out>>,
    tasks: Vec<AbortHandle>,
    client_name: String,
    token_lookup: Option<TokenLookup>,
    state: ClientState,
    /// The authoritative inventory.
    inventory: Vec<DeviceInfo>,
    hub_info: Option<HubInfo>,
    hub_proto: Option<ProtoVersion>,
    caps: Vec<String>,
    limits: Option<Limits>,
    pin_source_fixed: bool,
    last_close_code: Option<u16>,
    session_id: SessionId,
    role: Option<Role>,
    /// The last NOTIFY tag and, per handle, the firmware `seq` of the last
    /// packet, for spotting missed notifications (spec 8.3).
    last_notify_tag: Option<u16>,
    last_firmware_seq: HashMap<u8, u8>,
    next_request_id: i64,
    /// Tags are ours to assign (spec 8.2); 0 is skipped so a zero tag in a
    /// log always means "unset".
    next_tag: u16,
    next_serial: u64,
    pending_json: HashMap<i64, PendingJson>,
    /// Every command awaiting its answer, sent or still queued.
    pending_cmds: HashMap<u16, PendingCmd>,
    /// Commands held back until the hub has a free in-flight slot, in the
    /// order they were issued (spec 7.2 `max_inflight`, 8.2 ordering).
    unsent: VecDeque<QueuedCmd>,
    /// The ping awaiting its pong.
    ping_outstanding: Option<u64>,
    observer: Option<Arc<dyn ClientObserver>>,
}

/// Completions collected under the lock, run after it is released.
#[derive(Default)]
struct Deferred {
    cmds: Vec<(CmdCompletion, CmdResponse)>,
    json: Vec<(JsonCompletion, Result<OkReply, ClientError>)>,
}

impl Deferred {
    fn run(self) {
        for (c, r) in self.json {
            c(r);
        }
        for (c, r) in self.cmds {
            c(r);
        }
    }
}

pub struct LinkClient {
    inner: Mutex<Inner>,
    rt: tokio::runtime::Handle,
    tuning: ClientTuning,
    app_version: String,
    weak: Weak<LinkClient>,
}

impl LinkClient {
    pub fn new(rt: tokio::runtime::Handle, tuning: ClientTuning, app_version: &str) -> Arc<LinkClient> {
        Arc::new_cyclic(|weak| LinkClient {
            inner: Mutex::new(Inner {
                phase: Phase::Idle,
                generation: 0,
                out: None,
                tasks: Vec::new(),
                client_name: "DSPi Console".into(),
                token_lookup: None,
                state: ClientState::Disconnected,
                inventory: Vec::new(),
                hub_info: None,
                hub_proto: None,
                caps: Vec::new(),
                limits: None,
                pin_source_fixed: false,
                last_close_code: None,
                session_id: 0,
                role: None,
                last_notify_tag: None,
                last_firmware_seq: HashMap::new(),
                next_request_id: 1,
                next_tag: 1,
                next_serial: 1,
                pending_json: HashMap::new(),
                pending_cmds: HashMap::new(),
                unsent: VecDeque::new(),
                ping_outstanding: None,
                observer: None,
            }),
            rt,
            tuning,
            app_version: app_version.to_string(),
            weak: weak.clone(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    /// Commands sent and not yet answered, for tests.
    pub fn commands_in_flight(&self) -> usize {
        let g = self.lock();
        g.pending_cmds.len() - g.unsent.len()
    }

    /// Commands waiting for a slot, for tests.
    pub fn commands_queued(&self) -> usize {
        self.lock().unsent.len()
    }

    // ── Publishing (lock held) ──

    fn publish_state(g: &mut Inner, state: ClientState) {
        if g.state == state {
            return;
        }
        g.state = state.clone();
        if let Some(o) = &g.observer {
            o.event(ClientEvent::State(state));
        }
    }

    fn publish_devices(g: &mut Inner) {
        if let Some(o) = &g.observer {
            o.event(ClientEvent::Devices(g.inventory.clone()));
        }
    }

    // ── Connect ──

    fn start(&self, endpoint: &Endpoint, client_name: &str, token_lookup: TokenLookup) {
        let mut deferred = Deferred::default();
        let (generation, rx) = {
            let mut g = self.lock();
            // Reuse: whatever a previous session left behind goes now, with
            // its pending requests failed, before the new socket exists.
            Self::reset_locked(&mut g, &mut deferred);
            g.generation += 1;
            g.client_name = client_name.to_string();
            // Stored before the socket exists: the hub's hello can arrive
            // at once, and that is when the token is offered.
            g.token_lookup = Some(token_lookup);
            g.phase = Phase::Connecting;
            let (tx, rx) = unbounded_channel();
            let hello = Message::HelloClient(HelloClient {
                proto: ProtoVersion::default(),
                client: crate::link::messages::ClientInfo {
                    name: client_name.to_string(),
                    app: Some("DSPi Console".into()),
                    version: Some(self.app_version.clone()),
                },
            });
            let _ = tx.send(Out::Text(hello.encode()));
            g.out = Some(tx);
            Self::publish_state(&mut g, ClientState::Connecting);
            g.inventory.clear();
            Self::publish_devices(&mut g);
            (g.generation, rx)
        };
        deferred.run();

        let weak = self.weak.clone();
        let endpoint = endpoint.clone();
        let tuning = self.tuning;
        let task = self.rt.spawn(async move {
            run_socket(weak, generation, endpoint, rx, tuning).await;
        });
        let ping = self.start_ping(generation);
        let mut g = self.lock();
        if g.generation == generation {
            g.tasks.push(task.abort_handle());
            g.tasks.push(ping);
        } else {
            task.abort();
            ping.abort();
        }
    }

    fn start_ping(&self, generation: u64) -> AbortHandle {
        let weak = self.weak.clone();
        let interval = self.tuning.ping_interval;
        let pong_timeout = self.tuning.pong_timeout;
        self.rt
            .spawn(async move {
                let mut seq = 0u64;
                loop {
                    tokio::time::sleep(interval).await;
                    let Some(c) = weak.upgrade() else { return };
                    seq += 1;
                    {
                        let mut g = c.lock();
                        if g.generation != generation || g.phase == Phase::Closed {
                            return;
                        }
                        let Some(out) = &g.out else { return };
                        // A ping that cannot be written is the earliest
                        // evidence of all that the socket is gone.
                        if out.send(Out::Ping).is_err() {
                            drop(g);
                            c.shutdown(generation, ClientState::Failed("connection lost".into()), false);
                            return;
                        }
                        g.ping_outstanding = Some(seq);
                    }
                    let w = weak.clone();
                    let s = seq;
                    c.rt.spawn(async move {
                        tokio::time::sleep(pong_timeout).await;
                        let Some(c) = w.upgrade() else { return };
                        let missed = {
                            let g = c.lock();
                            g.generation == generation && g.ping_outstanding == Some(s)
                        };
                        if missed {
                            c.shutdown(generation, ClientState::Failed("the hub stopped answering".into()), false);
                        }
                    });
                }
            })
            .abort_handle()
    }

    // ── Requests ──

    /// Send one JSON request and route its reply back by `id`.
    /// `requires_ready` is false only for the auth exchange.
    fn send_request(&self, make: impl FnOnce(i64) -> Message, requires_ready: bool, completion: JsonCompletion) {
        let sent = {
            let mut g = self.lock();
            let usable = if requires_ready {
                g.phase == Phase::Ready
            } else {
                matches!(g.phase, Phase::Connecting | Phase::AwaitingAuth | Phase::Ready)
            };
            match (&g.out, usable) {
                (Some(out), true) => {
                    let id = g.next_request_id;
                    let message = make(id);
                    if out.send(Out::Text(message.encode())).is_ok() {
                        g.next_request_id += 1;
                        g.pending_json.insert(id, PendingJson { completion });
                        Ok((id, g.generation))
                    } else {
                        Err(completion)
                    }
                }
                _ => Err(completion),
            }
        };
        match sent {
            Ok((id, generation)) => {
                let weak = self.weak.clone();
                let wait = self.tuning.request_timeout;
                self.rt.spawn(async move {
                    tokio::time::sleep(wait).await;
                    if let Some(c) = weak.upgrade() {
                        c.time_out_request(id, generation);
                    }
                });
            }
            Err(completion) => completion(Err(ClientError::NotConnected)),
        }
    }

    fn time_out_request(&self, id: i64, generation: u64) {
        let pending = {
            let mut g = self.lock();
            if g.generation != generation {
                return;
            }
            g.pending_json.remove(&id)
        };
        if let Some(p) = pending {
            (p.completion)(Err(ClientError::Timeout));
        }
    }

    /// True when the hub's `max_payload` (spec 7.2) rules the request out:
    /// a SET's payload, or the bytes a GET asks for.
    pub fn exceeds_payload_limit(request: &CmdRequest, limits: Option<&Limits>) -> bool {
        let Some(max) = limits.and_then(|l| l.max_payload).filter(|m| *m > 0) else { return false };
        request.effective_length() as u64 > max
    }

    fn is_bulk(request: &CmdRequest) -> bool {
        crate::registry::lookup(request.command_id()).is_some_and(|c| c.is_bulk())
    }

    /// A write still waiting for a slot is dropped when a newer write to the
    /// same command and address arrives: during a drag only the latest value
    /// matters. The dropped write's completion then answers with the newer
    /// one's status. Only plain values: actions and edits whose order matters
    /// all go out ([`crate::registry::coalesces_repeats`]). Lock held.
    fn take_superseded_locked(g: &mut Inner, request: &CmdRequest) -> Option<PendingCmd> {
        if request.direction != Direction::Set
            || !crate::registry::coalesces_repeats(request.command_id(), &request.payload)
        {
            return None;
        }
        let index = g.unsent.iter().position(|q| {
            q.request.direction == Direction::Set
                && q.request.handle == request.handle
                && q.request.command_id() == request.command_id()
                && q.request.w_value == request.w_value
                && !q.request.payload.is_empty()
        })?;
        let old = g.unsent.remove(index)?;
        g.pending_cmds.remove(&old.request.tag)
    }

    /// Send queued commands while the hub has in-flight slots free (spec
    /// 7.2 `max_inflight`). A command's timeout starts as it leaves. Lock held.
    fn pump_commands_locked(&self, g: &mut Inner) {
        if g.phase != Phase::Ready {
            return;
        }
        let Some(out) = g.out.clone() else { return };
        let cap = g.limits.as_ref().and_then(|l| l.max_inflight).map(|m| m.max(1) as usize).unwrap_or(usize::MAX);
        while !g.unsent.is_empty() && g.pending_cmds.len() - g.unsent.len() < cap {
            let next = g.unsent.pop_front().unwrap();
            let tag = next.request.tag;
            let Some(serial) = g.pending_cmds.get(&tag).map(|p| p.serial) else { continue };
            let _ = out.send(Out::Binary(next.frame));
            let weak = self.weak.clone();
            let generation = g.generation;
            let wait = next.wait;
            self.rt.spawn(async move {
                tokio::time::sleep(wait).await;
                if let Some(c) = weak.upgrade() {
                    c.time_out_command(tag, serial, generation);
                }
            });
        }
    }

    /// Only a sent command times out; it gives up its slot so the queue
    /// keeps moving.
    fn time_out_command(&self, tag: u16, serial: u64, generation: u64) {
        let pending = {
            let mut g = self.lock();
            if g.generation != generation || g.pending_cmds.get(&tag).is_none_or(|p| p.serial != serial) {
                return;
            }
            self.take_pending_command_locked(&mut g, tag)
        };
        if let Some(p) = pending {
            (p.completion)(CmdResponse { tag, status: LinkStatus::TIMEOUT, payload: Vec::new() });
        }
    }

    /// Forget a command, queued or sent, and let the next one out. Lock held.
    fn take_pending_command_locked(&self, g: &mut Inner, tag: u16) -> Option<PendingCmd> {
        let pending = g.pending_cmds.remove(&tag)?;
        g.unsent.retain(|q| q.request.tag != tag);
        self.pump_commands_locked(g);
        Some(pending)
    }

    // ── Inbound ──

    /// One control-plane message from the hub.
    fn handle_text(&self, generation: u64, text: &str) {
        let Ok(message) = Message::decode(text) else {
            log::debug!("link client: unreadable message ignored");
            return;
        };
        match message {
            Message::HelloHub(hello) => self.handle_hub_hello(generation, hello),
            Message::Ok(ok) => {
                if let Some(p) = ok.id.and_then(|id| self.take_pending_json(generation, id)) {
                    (p.completion)(Ok(ok));
                }
            }
            Message::Err(err) => {
                if let Some(p) = err.id.and_then(|id| self.take_pending_json(generation, id)) {
                    (p.completion)(Err(ClientError::Rejected { code: err.code, message: err.msg }));
                }
            }
            Message::DeviceAdded(e) | Message::DeviceChanged(e) => self.upsert_device(generation, e.device),
            Message::DeviceRemoved(e) => self.remove_device(generation, e.handle),
            // Events this build does not act on; spec 7.1 says ignore.
            _ => {}
        }
    }

    fn take_pending_json(&self, generation: u64, id: i64) -> Option<PendingJson> {
        let mut g = self.lock();
        if g.generation != generation {
            return None;
        }
        g.pending_json.remove(&id)
    }

    fn handle_binary(&self, generation: u64, data: &[u8]) {
        let Ok(frame) = Frame::decode(data) else { return };
        match frame {
            Frame::CmdResponse(response) => {
                // An answer for a tag still queued (a confused hub) also
                // takes it off the queue, so it is neither sent later nor
                // counted twice.
                let pending = {
                    let mut g = self.lock();
                    if g.generation != generation {
                        return;
                    }
                    self.take_pending_command_locked(&mut g, response.tag)
                };
                if let Some(p) = pending {
                    (p.completion)(response);
                }
            }
            Frame::Notify(frame) => {
                let (observer, missed) = {
                    let mut g = self.lock();
                    if g.generation != generation {
                        return;
                    }
                    let missed = Self::check_notify_sequence_locked(&mut g, &frame);
                    (g.observer.clone(), missed)
                };
                if let Some(o) = observer {
                    // A missed notification is handled as a RESYNC (reason 0)
                    // would be: the transport re-reads, then takes this packet.
                    for handle in missed {
                        o.resync(handle);
                    }
                    o.notify(&frame);
                }
            }
            Frame::Resync(frame) => {
                // A reattached device restarts its firmware `seq`; its next
                // packet is a fresh baseline, not a gap.
                let observer = {
                    let mut g = self.lock();
                    if g.generation != generation {
                        return;
                    }
                    g.last_firmware_seq.remove(&frame.handle);
                    g.observer.clone()
                };
                if let Some(o) = observer {
                    o.resync(frame.handle);
                }
            }
            // Frames only a hub receives, POLL (this client subscribes to
            // none), or ones this build ignores.
            _ => {}
        }
    }

    /// The handles this frame shows notifications were missed for (spec
    /// 8.3, 12): a gap in the session's NOTIFY tags could have been any
    /// device's, a gap in the firmware's 8-bit `seq` only this one's. The
    /// first frame of a session, and of a device, only sets the baseline.
    fn check_notify_sequence_locked(g: &mut Inner, frame: &NotifyFrame) -> Vec<u8> {
        let mut stale = HashSet::new();
        if let Some(last) = g.last_notify_tag {
            if frame.tag != last.wrapping_add(1) {
                stale.extend(g.inventory.iter().map(|d| d.handle as u8));
                stale.insert(frame.handle);
            }
        }
        g.last_notify_tag = Some(frame.tag);
        let p = &frame.packet;
        // A v2 packet: version byte 0x02, `seq` at byte 3.
        if p.len() > 3 && p[0] == 0x02 {
            let seq = p[3];
            if let Some(last) = g.last_firmware_seq.get(&frame.handle) {
                if seq != last.wrapping_add(1) {
                    stale.insert(frame.handle);
                }
            }
            g.last_firmware_seq.insert(frame.handle, seq);
        }
        let mut v: Vec<u8> = stale.into_iter().collect();
        v.sort_unstable();
        v
    }

    // ── Session lifecycle ──

    fn handle_hub_hello(&self, generation: u64, hello: HelloHub) {
        let name = {
            let mut g = self.lock();
            if g.generation != generation {
                return;
            }
            g.hub_info = Some(hello.hub.clone());
            g.hub_proto = Some(hello.proto);
            g.caps = hello.caps.clone();
            g.limits = hello.limits.clone();
            g.pin_source_fixed = hello.pin_source_is_fixed();
            g.client_name.clone()
        };
        match hello.auth {
            crate::link::messages::AuthMode::None => {
                // Open access: the hub opened the session when it answered
                // hello. Ask anyway with any PIN, which is how spec 6.1 says
                // a client learns its session id; it needs that id to tell
                // its own writes in NOTIFY origins.
                let weak = self.weak.clone();
                self.send_request(
                    |id| Message::AuthPair(AuthPair { id, pin: OPEN_ACCESS_PIN.into(), name, role: None }),
                    false,
                    Box::new(move |result| {
                        let Some(c) = weak.upgrade() else { return };
                        match result.ok().and_then(|ok| ok.decode_body::<AuthOkBody>().ok()) {
                            Some(body) => c.became_ready(generation, body.session, body.role),
                            // The courtesy pair failed, but the session is
                            // open and admin all the same (spec 6.1). Session
                            // 0 matches no NOTIFY origin: only echo
                            // suppression is lost.
                            None => c.became_ready(generation, 0, Role::Admin),
                        }
                    }),
                );
            }
            crate::link::messages::AuthMode::Pin => {
                let lookup = {
                    let mut g = self.lock();
                    if g.generation != generation {
                        return;
                    }
                    g.phase = Phase::AwaitingAuth;
                    g.token_lookup.take()
                };
                // A file read: never under the lock every command takes.
                let token = lookup.and_then(|f| f(&hello.hub.id));
                let mut g = self.lock();
                if g.generation != generation {
                    return;
                }
                let Some(token) = token else {
                    Self::publish_state(&mut g, ClientState::AwaitingAuth { needs_pairing: true });
                    return;
                };
                drop(g);
                let weak = self.weak.clone();
                self.send_request(
                    |id| Message::AuthToken(AuthToken { id, token }),
                    false,
                    Box::new(move |result| {
                        let Some(c) = weak.upgrade() else { return };
                        match result.ok().and_then(|ok| ok.decode_body::<AuthOkBody>().ok()) {
                            Some(body) => c.became_ready(generation, body.session, body.role),
                            // A refused or expired token is indistinguishable
                            // from having none: the user pairs again.
                            None => c.awaiting_pairing(generation),
                        }
                    }),
                );
            }
        }
    }

    fn awaiting_pairing(&self, generation: u64) {
        let mut g = self.lock();
        if g.generation == generation && matches!(g.phase, Phase::AwaitingAuth | Phase::Connecting) {
            Self::publish_state(&mut g, ClientState::AwaitingAuth { needs_pairing: true });
        }
    }

    fn became_ready(&self, generation: u64, session: i64, role: Role) {
        {
            let mut g = self.lock();
            if g.generation != generation || !matches!(g.phase, Phase::Connecting | Phase::AwaitingAuth) {
                return;
            }
            g.session_id = session as SessionId;
            g.role = Some(role);
            g.phase = Phase::Ready;
            // The session the hub opened at hello may be replaced by the one
            // auth opens, whose NOTIFY tags start again: sequence checking
            // starts afresh from here.
            g.last_notify_tag = None;
            g.last_firmware_seq.clear();
            Self::publish_state(&mut g, ClientState::Ready);
            self.pump_commands_locked(&mut g);
        }
        self.request_device_list(generation);
    }

    fn request_device_list(&self, generation: u64) {
        let weak = self.weak.clone();
        self.send_request(
            |id| Message::DeviceList(IdOnly { id }),
            true,
            Box::new(move |result| {
                let Some(c) = weak.upgrade() else { return };
                let Some(body) = result.ok().and_then(|ok| ok.decode_body::<DeviceListBody>().ok()) else { return };
                let mut g = c.lock();
                if g.generation != generation {
                    return;
                }
                g.inventory = body.devices;
                Self::publish_devices(&mut g);
            }),
        );
    }

    /// A device that is new, or back online, has restarted its firmware
    /// `seq`, so its next packet sets a fresh baseline instead of a gap.
    fn upsert_device(&self, generation: u64, device: DeviceInfo) {
        let mut g = self.lock();
        if g.generation != generation {
            return;
        }
        let handle = device.handle as u8;
        if let Some(i) = g.inventory.iter().position(|d| d.handle == device.handle) {
            if g.inventory[i].state != Some(DeviceState::Online) && device.state == Some(DeviceState::Online) {
                g.last_firmware_seq.remove(&handle);
            }
            g.inventory[i] = device;
        } else {
            g.last_firmware_seq.remove(&handle);
            g.inventory.push(device);
        }
        Self::publish_devices(&mut g);
    }

    fn remove_device(&self, generation: u64, handle: i64) {
        let mut g = self.lock();
        if g.generation != generation {
            return;
        }
        g.inventory.retain(|d| d.handle != handle);
        g.last_firmware_seq.remove(&(handle as u8));
        Self::publish_devices(&mut g);
    }

    fn pong(&self, generation: u64) {
        let mut g = self.lock();
        if g.generation == generation {
            g.ping_outstanding = None;
        }
    }

    // ── Failure and teardown ──

    /// The hub closed with `code`: kept for the transport, whose next step
    /// depends on it (spec 5), before the failed state is published.
    fn closed(&self, generation: u64, code: u16) {
        {
            let mut g = self.lock();
            if g.generation != generation || g.phase == Phase::Closed {
                return;
            }
            g.last_close_code = Some(code);
        }
        self.shutdown(generation, ClientState::Failed(reason_for_close_code(code)), false);
    }

    fn socket_failed(&self, generation: u64, reason: String) {
        self.shutdown(generation, ClientState::Failed(reason), false);
    }

    fn shutdown(&self, generation: u64, new_state: ClientState, close_normally: bool) {
        let mut deferred = Deferred::default();
        {
            let mut g = self.lock();
            if g.generation != generation || g.phase == Phase::Closed {
                return;
            }
            g.phase = Phase::Closed;
            if let Some(out) = g.out.take() {
                if close_normally {
                    // The writer sends the close frame, then ends.
                    let _ = out.send(Out::Close(1000));
                }
            }
            for t in g.tasks.drain(..) {
                // The writer outlives the reader just long enough to send
                // the close frame: it ends when its channel does.
                t.abort();
            }
            Self::fail_pending_locked(&mut g, &mut deferred);
            g.session_id = 0;
            g.role = None;
            g.token_lookup = None;
            g.ping_outstanding = None;
            Self::publish_state(&mut g, new_state);
        }
        deferred.run();
    }

    fn fail_pending_locked(g: &mut Inner, deferred: &mut Deferred) {
        for (_, p) in g.pending_json.drain() {
            deferred.json.push((p.completion, Err(ClientError::NotConnected)));
        }
        // The data plane has no "not connected"; NO_DEVICE is the status for
        // a command the hub could not put on a device (spec 8.1).
        for (_, p) in g.pending_cmds.drain() {
            let tag = p.tag;
            deferred.cmds.push((p.completion, CmdResponse { tag, status: LinkStatus::NO_DEVICE, payload: Vec::new() }));
        }
        g.unsent.clear();
    }

    /// Drop everything a previous connection left, without publishing a
    /// state: the caller is about to publish its own. Lock held.
    fn reset_locked(g: &mut Inner, deferred: &mut Deferred) {
        Self::fail_pending_locked(g, deferred);
        for t in g.tasks.drain(..) {
            t.abort();
        }
        g.out = None;
        g.hub_info = None;
        g.hub_proto = None;
        g.caps.clear();
        g.limits = None;
        g.pin_source_fixed = false;
        g.last_close_code = None;
        g.session_id = 0;
        g.role = None;
        g.token_lookup = None;
        g.last_notify_tag = None;
        g.last_firmware_seq.clear();
        g.ping_outstanding = None;
        g.phase = Phase::Idle;
    }
}

/// The words a failed state carries for a close code (macOS
/// `LinkClient.reason(forCloseCode:)`).
pub fn reason_for_close_code(code: u16) -> String {
    match code {
        1000 => "hub closed the connection".into(),
        1001 => "the hub lost contact with this console".into(),
        1011 | 1013 => "the hub could not keep up with this console".into(),
        4000 => "protocol error".into(),
        4001 => "authentication timed out".into(),
        4002 => "access revoked".into(),
        4003 => "hub shutting down".into(),
        _ => format!("connection closed ({code})"),
    }
}

impl LinkClientApi for LinkClient {
    fn set_observer(&self, observer: Option<Arc<dyn ClientObserver>>) {
        self.lock().observer = observer;
    }

    fn connect(&self, endpoint: &Endpoint, client_name: &str, token_lookup: TokenLookup) {
        self.start(endpoint, client_name, token_lookup);
    }

    fn disconnect(&self) {
        let generation = self.lock().generation;
        self.shutdown(generation, ClientState::Disconnected, true);
    }

    fn pair(&self, pin: &str, client_name: &str, role: Role, completion: Box<dyn FnOnce(Result<String, ClientError>) + Send>) {
        let weak = self.weak.clone();
        let generation = self.lock().generation;
        let pin = pin.to_string();
        let name = client_name.to_string();
        self.send_request(
            move |id| Message::AuthPair(AuthPair { id, pin, name, role: Some(role) }),
            false,
            Box::new(move |result| match result {
                Ok(ok) => match ok.decode_body::<AuthOkBody>() {
                    Ok(body) => {
                        if let Some(c) = weak.upgrade() {
                            c.became_ready(generation, body.session, body.role);
                        }
                        // A `none`-mode hub grants the session without a
                        // token; there is nothing to store.
                        completion(Ok(body.token.unwrap_or_default()))
                    }
                    Err(_) => completion(Err(ClientError::Protocol("auth.pair reply had no session".into()))),
                },
                Err(e) => completion(Err(e)),
            }),
        );
    }

    fn command(&self, request: CmdRequest, completion: CmdCompletion) {
        let refused = {
            let mut g = self.lock();
            // Before the session is ready there is no device the hub could
            // reach for us; NO_DEVICE is the status for exactly that (8.1).
            if g.phase != Phase::Ready || g.out.is_none() {
                Some((LinkStatus::NO_DEVICE, completion))
            } else if Self::exceeds_payload_limit(&request, g.limits.as_ref()) {
                // The hub would refuse it anyway; say so without the trip.
                Some((LinkStatus::TOO_LARGE, completion))
            } else {
                let mut outbound = request.clone();
                let tag = g.next_tag;
                g.next_tag = if g.next_tag == u16::MAX { 1 } else { g.next_tag + 1 };
                outbound.tag = tag;
                let serial = g.next_serial;
                g.next_serial += 1;
                let bulk = Self::is_bulk(&outbound);
                let completion: CmdCompletion = match (!bulk).then(|| Self::take_superseded_locked(&mut g, &outbound)).flatten() {
                    Some(superseded) => {
                        let old_tag = superseded.tag;
                        let old = superseded.completion;
                        Box::new(move |response: CmdResponse| {
                            old(CmdResponse { tag: old_tag, status: response.status, payload: Vec::new() });
                            completion(response);
                        })
                    }
                    None => completion,
                };
                match Frame::CmdRequest(outbound.clone()).encode() {
                    Ok(frame) => {
                        g.pending_cmds.insert(tag, PendingCmd { tag, serial, completion });
                        // Queued behind anything already waiting, so the hub
                        // sees the commands in the order they were issued.
                        let wait = if bulk { self.tuning.bulk_timeout } else { self.tuning.command_timeout };
                        g.unsent.push_back(QueuedCmd { request: outbound, frame, wait });
                        self.pump_commands_locked(&mut g);
                        None
                    }
                    Err(_) => Some((LinkStatus::TOO_LARGE, completion)),
                }
            }
        };
        if let Some((status, completion)) = refused {
            completion(CmdResponse { tag: request.tag, status, payload: Vec::new() });
        }
    }

    fn snapshot(&self, handle: u8, completion: Box<dyn FnOnce(Result<SnapshotBody, ClientError>) + Send>) {
        self.send_request(
            |id| Message::DeviceSnapshot(HandleRequest { id, handle: handle as i64 }),
            true,
            Box::new(move |result| {
                completion(result.and_then(|ok| {
                    ok.decode_body::<SnapshotBody>()
                        .map_err(|_| ClientError::Protocol("device.snapshot reply was not a snapshot".into()))
                }))
            }),
        );
    }

    fn acquire_lock(&self, handle: u8, reason: Option<String>, timeout_ms: Option<i64>, completion: Box<dyn FnOnce(Result<(), ClientError>) + Send>) {
        self.send_request(
            |id| Message::LockAcquire(LockAcquire { id, handle: handle as i64, reason, timeout_ms }),
            true,
            Box::new(move |result| completion(result.map(|_| ()))),
        );
    }

    fn release_lock(&self, handle: u8) {
        self.send_request(|id| Message::LockRelease(HandleRequest { id, handle: handle as i64 }), true, Box::new(|_| {}));
    }

    fn state(&self) -> ClientState {
        self.lock().state.clone()
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        self.lock().inventory.clone()
    }

    fn hub_info(&self) -> Option<HubInfo> {
        self.lock().hub_info.clone()
    }

    fn hub_proto(&self) -> Option<ProtoVersion> {
        self.lock().hub_proto
    }

    fn capabilities(&self) -> Vec<String> {
        self.lock().caps.clone()
    }

    fn pin_source_is_fixed(&self) -> bool {
        self.lock().pin_source_fixed
    }

    fn last_close_code(&self) -> Option<u16> {
        self.lock().last_close_code
    }

    fn session_id(&self) -> SessionId {
        self.lock().session_id
    }

    fn role(&self) -> Option<Role> {
        self.lock().role
    }
}

// ═══════════════════════════════════════════════════════════════════
// The socket
// ═══════════════════════════════════════════════════════════════════

/// TCP to the hub: a literal address directly (a link-local one with its
/// scope id), a name through the resolver, each address in turn.
pub(crate) async fn connect_tcp(endpoint: &Endpoint) -> std::io::Result<TcpStream> {
    if let Some(addr) = endpoint.literal_socket_addr() {
        return TcpStream::connect(addr).await;
    }
    if endpoint.host.contains('%') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "unknown network interface in the address"));
    }
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "the hub's name did not resolve");
    for addr in tokio::net::lookup_host((endpoint.host.as_str(), endpoint.port)).await? {
        match TcpStream::connect(addr).await {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

async fn run_socket(
    weak: Weak<LinkClient>,
    generation: u64,
    endpoint: Endpoint,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Out>,
    tuning: ClientTuning,
) {
    let fail = |reason: String| {
        if let Some(c) = weak.upgrade() {
            c.socket_failed(generation, reason);
        }
    };
    if endpoint.tls {
        return fail("this hub requires a secure connection, which DSPi Console for Linux does not support yet".into());
    }
    let opened = tokio::time::timeout(tuning.connect_timeout, async {
        let stream = connect_tcp(&endpoint).await.map_err(|e| e.to_string())?;
        let _ = stream.set_nodelay(true);
        let mut request = endpoint.ws_request_url().into_client_request().map_err(|e| e.to_string())?;
        request.headers_mut().insert("Sec-WebSocket-Protocol", SUB_PROTOCOL.parse().unwrap());
        tokio_tungstenite::client_async(request, stream).await.map_err(|e| match e {
            tokio_tungstenite::tungstenite::Error::Http(resp) => format!("the hub refused the connection (HTTP {})", resp.status().as_u16()),
            other => other.to_string(),
        })
    })
    .await;
    let ws = match opened {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(e)) => return fail(e),
        Err(_) => return fail("the hub did not answer".into()),
    };
    let (mut sink, mut stream) = ws.split();

    // The writer: frames in the order they were queued. It ends when the
    // client drops its sender (after a close frame, for a normal close).
    let w = weak.clone();
    tokio::spawn(async move {
        while let Some(out) = rx.recv().await {
            let (msg, last) = match out {
                Out::Text(s) => (WsMessage::Text(s.into()), false),
                Out::Binary(b) => (WsMessage::Binary(b.into()), false),
                Out::Ping => (WsMessage::Ping(Vec::new().into()), false),
                Out::Close(code) => (WsMessage::Close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() })), true),
            };
            if sink.send(msg).await.is_err() {
                if let Some(c) = w.upgrade() {
                    c.socket_failed(generation, "connection lost".into());
                }
                return;
            }
            if last {
                let _ = sink.close().await;
                return;
            }
        }
        let _ = sink.close().await;
    });

    // The reader.
    let mut close_code: Option<u16> = None;
    while let Some(msg) = stream.next().await {
        let Some(c) = weak.upgrade() else { return };
        match msg {
            Ok(WsMessage::Text(t)) => c.handle_text(generation, t.as_str()),
            Ok(WsMessage::Binary(b)) => c.handle_binary(generation, &b),
            Ok(WsMessage::Pong(_)) => c.pong(generation),
            Ok(WsMessage::Close(frame)) => {
                close_code = Some(frame.map(|f| u16::from(f.code)).unwrap_or(1005));
                break;
            }
            Ok(_) => {}
            Err(e) => {
                drop(c);
                return fail(e.to_string());
            }
        }
    }
    let Some(c) = weak.upgrade() else { return };
    match close_code {
        // 1005 "no status": the hub closed without saying why.
        Some(code) if code != 1005 => c.closed(generation, code),
        _ => c.socket_failed(generation, "connection lost".into()),
    }
}

