//! A Wi-Fi device as a [`Transport`] (macOS `WiFiDeviceLink.swift`, Windows
//! `WifiDeviceLink.cs`): the UDP link plus what the command layer expects of
//! any connection.
//!
//! - **Identity**: PROTOCOL_INFO (magic and major), SERIAL (must be the
//!   device asked for), PLATFORM, DEVICE_NAME.
//! - **Capabilities** from SYS.PAGE_COMMANDS, read once per connection.
//! - **Local refusal**: a command the device would refuse from the network
//!   answers VC_BLOCKED without a datagram.
//! - **Writes queue** (`exec_queued`): the caller never waits out the
//!   ~2.25 s resend budget of a lost write.
//! - **Display reads** are disposable and answered from telemetry while a
//!   subscription is live.
//! - **Bulk** goes as STORE.ALL_PARAMS_CHUNK pieces of 512 bytes.
//! - **Keepalive** every 3 s keeps control (the device lets the holder lapse
//!   after 10 s) and notifications coming.
//! - Notifications are delivered with the origin of our own writes (UDP 10,
//!   BULK_SET 2) so the echo of an edit is dropped.
//! - Each connection is a new generation, unless it continues another
//!   (a move between Wi-Fi and Bluetooth, a new address) and adopts that one.
//! - **Shared through this Console's DSPi Link hub** (`set_link_tap`), it
//!   records every write's session (the local UI's and each hub client's) as
//!   it is queued to the device, in the order the device gets them, and
//!   gives each of our own notifications (UDP, BULK_SET) to the oldest
//!   writer within the window, as the USB transport does (macOS: the hub
//!   drives the Wi-Fi link and the local UI is its session 1). The hub's
//!   lock and analyser arbitration apply to the local UI's commands.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::carrier::CarrierSource;
use super::clock::{Clock, SystemClock};
use super::engine::{Answer, Delivery, Identity, LinkEvent, Submit, Tuning};
use super::link::{LinkSnapshot, Listener, UdpLink};
use super::telemetry::{Step, Telemetry};
use super::wire::{self, AccessProblem, Liveness, PacketType};
use crate::attribution::{WriterFifo, WriterToken, ATTRIBUTION_WINDOW};
use crate::link::client::notices::{self, lock_text};
use crate::link::hub::router::is_non_notifying_set;
use crate::protocol::parse_platform;
use crate::registry::{coalesces_repeats, vc};
use crate::transport::{
    attributed_origin, attribution_source, next_generation, CmdRequest, CommandSet, Dir, LinkTap, LocalAdmission,
    NotificationSink, ProtocolState, SessionId, Transport, TransportCaps, VcStatus, PARAM_SRC_BULK_SET, PARAM_SRC_UDP,
    PROTOCOL_MAGIC, USB_SESSION,
};
use crate::types::PlatformInfo;

/// Our own writes over Wi-Fi, for echo suppression.
pub(crate) const OWN_SOURCES: [u8; 2] = [PARAM_SRC_UDP, PARAM_SRC_BULK_SET];

/// What the transport tells its owner (on the link's event queue).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiEvent {
    Liveness(Liveness),
    Access(Option<AccessProblem>),
}

pub type EventSink = Arc<dyn Fn(&str, WifiEvent) + Send + Sync>;

/// How to reach a device.
#[derive(Clone)]
pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    /// The serial the device must report; None accepts any.
    pub serial: Option<String>,
    /// Empty for open mode.
    pub token: Vec<u8>,
    pub identity: Option<Identity>,
    /// A person pressed Take Control for this connection.
    pub take: bool,
    pub tuning: Tuning,
    /// Continue this connection generation (a move between Wi-Fi and BLE).
    pub generation: Option<u64>,
    pub sink: Option<Arc<dyn NotificationSink>>,
    pub events: Option<EventSink>,
    pub clock: Arc<dyn Clock>,
    /// The thread that must never wait long (the UI's): a request it makes
    /// waits [`UI_WAIT`] at most.
    pub ui_thread: Option<std::thread::ThreadId>,
    /// Reach the device this way rather than at `host:port` (BLE).
    pub via: Option<Arc<dyn CarrierSource>>,
}

/// Longest a UI-thread caller waits for a reply (macOS/Windows 1 s, as the
/// Link network transport).
pub const UI_WAIT: Duration = Duration::from_secs(1);

impl ConnectOptions {
    pub fn new(host: &str, port: u16) -> ConnectOptions {
        ConnectOptions {
            host: host.into(),
            port,
            serial: None,
            token: Vec::new(),
            identity: None,
            take: false,
            tuning: Tuning::default(),
            generation: None,
            sink: None,
            events: None,
            clock: Arc::new(SystemClock::new()),
            ui_thread: None,
            via: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// Not an IPv4 address, or no socket.
    Address(String),
    /// Nothing answered.
    NoAnswer,
    /// The device refused this computer.
    Access(AccessProblem),
    /// Another device answers at that address.
    WrongDevice { found: String },
    /// A paged major this Console does not speak, or not a paged board.
    Unsupported,
}

impl ConnectError {
    pub fn message(&self) -> String {
        match self {
            ConnectError::Address(e) => e.clone(),
            ConnectError::NoAnswer => "Could not reach the device over Wi-Fi.".into(),
            ConnectError::Access(p) => p.user_message(),
            ConnectError::WrongDevice { .. } => "Another DSPi now answers at this address.".into(),
            ConnectError::Unsupported => "This DSPi's firmware is not supported by this Console.".into(),
        }
    }
}

/// Identity read at connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiDeviceInfo {
    pub serial: String,
    pub name: String,
    pub platform: Option<PlatformInfo>,
    pub host: String,
    pub port: u16,
}

type SinkCell = Arc<Mutex<Option<Arc<dyn NotificationSink>>>>;

/// This Console's hub sharing the device, and who wrote what while it does.
struct Share {
    /// Sources the device gives our own writes on this link.
    own: [u8; 2],
    tap: Mutex<Option<Arc<dyn LinkTap>>>,
    /// Held while a request is recorded and queued, so the queue's order is
    /// the order the link sends them in.
    writers: Mutex<WriterFifo>,
}

impl Share {
    fn new(own: [u8; 2]) -> Share {
        Share { own, tap: Mutex::default(), writers: Mutex::default() }
    }

    fn tap(&self) -> Option<Arc<dyn LinkTap>> {
        self.tap.lock().unwrap().clone()
    }

    /// The origin of one notification: unshared, any of our own sources is
    /// the local UI's; shared, the oldest writer within the window.
    fn origin(&self, p: &[u8], shared: bool) -> SessionId {
        if !shared {
            return attributed_origin(p, USB_SESSION, &self.own);
        }
        match attribution_source(p) {
            Some(src) if self.own.contains(&src) => self.writers.lock().unwrap().consume(Instant::now(), ATTRIBUTION_WINDOW),
            _ => 0,
        }
    }

    /// Queues a request on `link`, first recording `session` as the writer
    /// of `req` if it is a SET the device notifies and the device is shared.
    /// `done` is made with the recorded token (to give back on failure).
    fn submit(
        &self,
        link: &UdpLink,
        req: &CmdRequest,
        session: SessionId,
        s: Submit,
        done: impl FnOnce(Option<WriterToken>) -> super::link::Done,
    ) -> super::engine::RequestId {
        let mut w = self.writers.lock().unwrap();
        let token = (req.dir == Dir::Set && !is_non_notifying_set(req.id()) && self.tap.lock().unwrap().is_some())
            .then(|| w.record(session, req.id(), req.w_value as u32, Instant::now()));
        link.submit(s, done(token))
    }

    fn rollback(&self, token: Option<WriterToken>) {
        if let Some(t) = token {
            self.writers.lock().unwrap().rollback(t);
        }
    }
}

pub struct WifiTransport {
    link: Arc<UdpLink>,
    sink: SinkCell,
    info: WifiDeviceInfo,
    generation: u64,
    protocol: ProtocolState,
    commands: CommandSet,
    telemetry: Arc<Mutex<Telemetry>>,
    clock: Arc<dyn Clock>,
    stop: Arc<AtomicBool>,
    /// Requests out (for the keepalive's quiet check).
    last_traffic: Arc<AtomicU64>,
    ticker: Mutex<Option<std::thread::JoinHandle<()>>>,
    ui_thread: Option<std::thread::ThreadId>,
    share: Arc<Share>,
    /// The local UI's writes waiting for the link.
    writes: Arc<WriteQueue>,
    /// Another link is taking over: no polls, no keepalive.
    held: Arc<AtomicBool>,
    /// Out of reach, and given up on for now ([`WifiTransport::set_lost`]).
    lost: AtomicBool,
    /// One bulk transfer at a time: the local UI's and a hub client's would
    /// share the device's one chunk session for this source.
    bulk: Mutex<()>,
    via: Option<Arc<dyn CarrierSource>>,
    chunk_size: usize,
    poll_floor: Duration,
    /// The last over-the-air answer per display poll, for `poll_floor`.
    last_polls: Mutex<HashMap<(u16, u16), (Duration, u16, Vec<u8>)>>,
}

/// The local UI's queued writes. The link itself sends one request at a time
/// in order, and what it holds is on its way; writes wait here instead, one
/// out at a time, so that a drag's newer value replaces the one still
/// waiting ([`coalesces_repeats`], the Link spec's 9.1.3 rule). Everything
/// else that goes to the device flushes the queue first, so the order stays
/// the order of the calls.
struct WriteQueue {
    link: Arc<UdpLink>,
    share: Arc<Share>,
    state: Mutex<WriteState>,
}

#[derive(Default)]
struct WriteState {
    waiting: VecDeque<QueuedWrite>,
    /// Writes from here now in the link's hands.
    out: usize,
    /// The device is moving to another link: what waits goes there.
    held: bool,
    /// The link that replaced this one: writes made here go there.
    moved_to: Option<Arc<WriteQueue>>,
}

struct QueuedWrite {
    req: CmdRequest,
    /// Its own, and those of the writes it replaced.
    done: Vec<Box<dyn FnOnce(VcStatus) + Send>>,
}

impl WriteQueue {
    fn push(self: &Arc<Self>, req: &CmdRequest, done: Box<dyn FnOnce(VcStatus) + Send>) {
        let mut st = self.state.lock().unwrap();
        if let Some(next) = &st.moved_to {
            return next.push(req, done);
        }
        let mut dones = Vec::new();
        if coalesces_repeats(req.id(), &req.payload) {
            let same = |w: &QueuedWrite| w.req.id() == req.id() && w.req.w_value == req.w_value;
            if let Some(old) = st.waiting.iter().position(same).and_then(|i| st.waiting.remove(i)) {
                dones = old.done;
            }
        }
        dones.push(done);
        st.waiting.push_back(QueuedWrite { req: req.clone(), done: dones });
        if st.out == 0 && !st.held {
            self.send_next(&mut st);
        }
    }

    /// Hands everything waiting to the link: another request follows.
    fn flush(self: &Arc<Self>) {
        let mut st = self.state.lock().unwrap();
        while !st.held && !st.waiting.is_empty() {
            self.send_next(&mut st);
        }
    }

    fn send_next(self: &Arc<Self>, st: &mut WriteState) {
        let Some(QueuedWrite { req, done }) = st.waiting.pop_front() else { return };
        st.out += 1;
        let me = Arc::clone(self);
        self.share.submit(&self.link, &req, USB_SESSION, submit_of(&req, Delivery::Reliable), move |token| {
            Box::new(move |o| {
                let status = match result_of(o) {
                    Ok(_) => VcStatus::Ok,
                    Err(s) => s,
                };
                if status != VcStatus::Ok {
                    me.share.rollback(token);
                }
                {
                    let mut st = me.state.lock().unwrap();
                    st.out -= 1;
                    if st.out == 0 && !st.held {
                        me.send_next(&mut st);
                    }
                }
                for d in done {
                    d(status);
                }
            })
        });
    }
}

/// Longest [`WifiTransport::hold`] waits for a write already on its way.
const HOLD_WAIT: Duration = Duration::from_secs(1);

/// What a link that is not at an IP address answers as its peer.
const NO_ADDRESS: std::net::SocketAddrV4 = std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, 0);

fn submit_of(req: &CmdRequest, delivery: Delivery) -> Submit {
    Submit {
        kind: if req.dir == Dir::Get { PacketType::Get } else { PacketType::Set },
        b_request: req.b_request,
        w_value: req.w_value,
        w_index: req.w_index & 0xFF00,
        w_length: if req.dir == Dir::Get { req.w_length } else { req.payload.len() as u16 },
        payload: req.payload.clone(),
        delivery,
    }
}

fn result_of(o: Result<Answer, VcStatus>) -> Result<Vec<u8>, VcStatus> {
    match o {
        Ok(a) => match wire::status_of(a.status) {
            VcStatus::Ok => Ok(a.payload),
            s => Err(s),
        },
        Err(s) => Err(s),
    }
}

/// Refused from the network: answered here as VC_BLOCKED.
pub fn refused_over_wifi(req: &CmdRequest) -> bool {
    crate::registry::lookup(req.id()).is_some_and(|c| wire::is_refused_over_wifi(c, req.dir == Dir::Set))
}

const TRANSIENT: [VcStatus; 3] = [VcStatus::Busy, VcStatus::BulkLocked, VcStatus::VcBusy];

impl WifiTransport {
    /// Open the link, claim control (taking it only when `take`), read the
    /// identity and the command set.
    pub fn connect(opts: ConnectOptions) -> Result<Arc<WifiTransport>, ConnectError> {
        let telemetry = Arc::new(Mutex::new(Telemetry::new(opts.tuning.clone())));
        let serial_cell: Arc<Mutex<String>> = Arc::new(Mutex::new(opts.serial.clone().unwrap_or_default()));
        let sink_cell: SinkCell = Arc::new(Mutex::new(opts.sink.clone()));
        let own = opts.via.as_ref().map_or(OWN_SOURCES, |v| [v.own_source(), PARAM_SRC_BULK_SET]);
        let share = Arc::new(Share::new(own));
        let listener: Listener = {
            let (tel, sink, events, clock, serial, share) = (
                Arc::clone(&telemetry),
                Arc::clone(&sink_cell),
                opts.events.clone(),
                Arc::clone(&opts.clock),
                Arc::clone(&serial_cell),
                Arc::clone(&share),
            );
            Arc::new(move |ev: LinkEvent| match ev {
                LinkEvent::Notification(p) => {
                    let sink = sink.lock().unwrap().clone();
                    if let Some(s) = &sink {
                        s.record(&p);
                    }
                    // Header and sequence number, as from USB: the state
                    // reader indexes them.
                    if p.len() < 4 {
                        return;
                    }
                    let tap = share.tap();
                    let origin = share.origin(&p, tap.is_some());
                    if let Some(s) = &sink {
                        s.deliver(&p, origin);
                    }
                    if let Some(tap) = tap {
                        tap.notification(&p, origin);
                    }
                }
                LinkEvent::Telemetry(t) => tel.lock().unwrap().on_push(clock.now(), &t),
                LinkEvent::Claim => tel.lock().unwrap().on_claim(),
                LinkEvent::Liveness(l) => {
                    if let Some(e) = &events {
                        e(&serial.lock().unwrap(), WifiEvent::Liveness(l));
                    }
                }
                LinkEvent::Access(a) => {
                    if let Some(e) = &events {
                        e(&serial.lock().unwrap(), WifiEvent::Access(a));
                    }
                }
            })
        };
        let link = match &opts.via {
            None => UdpLink::open_with(&opts.host, opts.port, &opts.token, opts.identity.clone(), opts.tuning.clone(), listener,
                                       Arc::clone(&opts.clock)),
            Some(v) => UdpLink::open_carrier(NO_ADDRESS, &v.name(), v.carrier(), &opts.token, opts.identity.clone(),
                                             opts.tuning.clone(), listener, Arc::clone(&opts.clock)),
        }
        .map_err(ConnectError::Address)?;
        if opts.take {
            link.take_control();
        }
        let fail = |link: &UdpLink, s: VcStatus| -> ConnectError {
            match link.snapshot().access {
                Some(p) => ConnectError::Access(p),
                None if s == VcStatus::Timeout || s == VcStatus::NoDevice => ConnectError::NoAnswer,
                None => ConnectError::Unsupported,
            }
        };
        let get = |cmd: &crate::registry::VendorCommand, value: u16, len: u16| {
            result_of(link.round_trip(Submit::get(cmd.id, value, len, Delivery::Reliable)))
        };
        // Identity.
        // A path still coming up answers TIMEOUT; asked again until its window ends.
        let give_up = Instant::now() + opts.via.as_ref().map_or(Duration::ZERO, |v| v.connect_window());
        let info = loop {
            match get(&vc::SYS::PROTOCOL_INFO, 0, 16) {
                Err(VcStatus::Timeout) if Instant::now() < give_up && link.snapshot().access.is_none() => {}
                r => break r.map_err(|s| fail(&link, s))?,
            }
        };
        if info.len() < 6 || info[..4] != PROTOCOL_MAGIC || info[4] != vc::PROTOCOL_MAJOR {
            link.stop();
            return Err(ConnectError::Unsupported);
        }
        let protocol = ProtocolState::Paged { major: info[4], minor: info[5] };
        let serial_raw = get(&vc::SYS::SERIAL, 0, 16).map_err(|s| fail(&link, s))?;
        let serial = String::from_utf8_lossy(&serial_raw).trim_end_matches('\0').trim().to_string();
        if let Some(want) = &opts.serial {
            if !want.eq_ignore_ascii_case(&serial) {
                link.stop();
                return Err(ConnectError::WrongDevice { found: serial });
            }
        }
        *serial_cell.lock().unwrap() = serial.clone();
        let platform = get(&vc::SYS::PLATFORM, 0, 7).ok().and_then(|p| parse_platform(&p));
        let name = (0..2)
            .find_map(|_| get(&vc::SYS::DEVICE_NAME, 0, 32).ok())
            .map(|n| wire::holder_name(&n))
            .unwrap_or_default();
        let commands = CommandSet::read(|page| get(&vc::SYS::PAGE_COMMANDS, page as u16, 64));
        let t = Arc::new(WifiTransport {
            info: WifiDeviceInfo { serial, name, platform, host: opts.host.clone(), port: link.peer().port() },
            writes: Arc::new(WriteQueue { link: Arc::clone(&link), share: Arc::clone(&share), state: Mutex::default() }),
            link,
            sink: sink_cell,
            generation: opts.generation.unwrap_or_else(next_generation),
            protocol,
            commands,
            telemetry,
            clock: Arc::clone(&opts.clock),
            stop: Arc::new(AtomicBool::new(false)),
            last_traffic: Arc::new(AtomicU64::new(0)),
            ticker: Mutex::new(None),
            ui_thread: opts.ui_thread,
            share,
            bulk: Mutex::new(()),
            via: opts.via.clone(),
            chunk_size: opts.tuning.chunk_size.clamp(1, wire::CHUNK_MAX),
            poll_floor: opts.tuning.poll_floor,
            last_polls: Mutex::default(),
            held: Arc::default(),
            lost: AtomicBool::new(false),
        });
        t.start_ticker(opts.tuning.clone(), opts.sink.is_some() || opts.identity.is_some());
        Ok(t)
    }

    pub fn info(&self) -> &WifiDeviceInfo {
        &self.info
    }

    pub fn snapshot(&self) -> LinkSnapshot {
        self.link.snapshot()
    }

    /// The device went out of reach and nothing else reaches it: not
    /// connected, though the link keeps asking, until the owner takes it back.
    pub fn set_lost(&self, on: bool) {
        self.lost.store(on, Ordering::SeqCst);
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub fn link(&self) -> &Arc<UdpLink> {
        &self.link
    }

    pub fn telemetry_live(&self) -> bool {
        self.telemetry.lock().unwrap().is_live(self.clock.now())
    }

    pub fn telemetry_stats(&self) -> super::telemetry::TelemetryStats {
        self.telemetry.lock().unwrap().stats
    }

    /// Where notifications go (None: dropped), e.g. once another device
    /// takes the core's slot.
    pub fn set_sink(&self, sink: Option<Arc<dyn NotificationSink>>) {
        *self.sink.lock().unwrap() = sink;
    }

    /// A person pressed Take Control.
    pub fn take_control(&self) {
        self.link.take_control();
    }

    /// Another link to the device is about to take control (the same client:
    /// silently): this one goes quiet, or its next request would win control
    /// back. The local UI's writes wait, for [`WifiTransport::adopt_writes`]
    /// or for `hold(false)`; one already on its way has a second to finish.
    pub fn hold(&self, on: bool) {
        self.held.store(on, Ordering::SeqCst);
        if on {
            self.writes.state.lock().unwrap().held = true;
            let end = Instant::now() + HOLD_WAIT;
            while self.writes.state.lock().unwrap().out > 0 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            return;
        }
        self.link.prepare_to_connect();
        let mut st = self.writes.state.lock().unwrap();
        st.held = false;
        if st.out == 0 {
            self.writes.send_next(&mut st);
        }
    }

    /// The writes that waited on `old`, which this link replaces, in order;
    /// one still made there follows them.
    pub fn adopt_writes(&self, old: &WifiTransport) {
        let mut st = old.writes.state.lock().unwrap();
        for w in std::mem::take(&mut st.waiting) {
            let done = w.done;
            self.writes.push(&w.req, Box::new(move |s| done.into_iter().for_each(|d| d(s))));
        }
        st.moved_to = Some(Arc::clone(&self.writes));
    }

    /// Say BYE (when holding) and stop. Idempotent. The link stops first,
    /// so a ticker waiting on a telemetry round trip is answered at once
    /// rather than after its resend budget.
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.link.stop();
        if let Some(t) = self.ticker.lock().unwrap().take() {
            t.thread().unpark();
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }

    /// The 250 ms telemetry tick and the 3 s keepalive, on one thread.
    fn start_ticker(self: &Arc<Self>, tuning: Tuning, hello_keepalive: bool) {
        let weak = Arc::downgrade(self);
        let stop = Arc::clone(&self.stop);
        let link = Arc::clone(&self.link);
        let tel = Arc::clone(&self.telemetry);
        let clock = Arc::clone(&self.clock);
        let generation = self.generation;
        let keepalive_out = Arc::new(AtomicBool::new(false));
        let last_traffic = Arc::clone(&self.last_traffic);
        let held = Arc::clone(&self.held);
        let h = std::thread::Builder::new()
            .name(format!("wifi tick {}", self.info.serial))
            .spawn(move || {
                let mut next_keepalive = clock.now() + tuning.hello_interval;
                while !stop.load(Ordering::SeqCst) {
                    // Until `close` ends the wait.
                    std::thread::park_timeout(tuning.telemetry_evaluate.min(Duration::from_millis(250)));
                    if stop.load(Ordering::SeqCst) || weak.upgrade().is_none() {
                        return;
                    }
                    let now = clock.now();
                    let snap = link.snapshot();
                    if !snap.running {
                        return;
                    }
                    if held.load(Ordering::SeqCst) {
                        continue;
                    }
                    // Telemetry: at most one request per tick.
                    let holding = snap.holding && snap.access.is_none();
                    let step = tel.lock().unwrap().evaluate(now, holding, generation);
                    if let Some(step) = step {
                        let outcome = run_step(&link, &step);
                        tel.lock().unwrap().on_result(clock.now(), &step, outcome);
                    }
                    // Keepalive: one outstanding; nothing while refused.
                    if now >= next_keepalive && snap.access.as_ref().is_none_or(|a| !a.is_terminal()) {
                        next_keepalive = now + tuning.hello_interval;
                        let quiet_at = last_traffic.load(Ordering::Relaxed) + tuning.hello_interval.as_millis() as u64;
                        let quiet = now.as_millis() as u64 >= quiet_at;
                        // Any request keeps control; on a slow link (BLE) a
                        // HELLO goes only once it has been quiet.
                        if tuning.single_flight && !quiet {
                            next_keepalive = Duration::from_millis(quiet_at);
                            continue;
                        }
                        if !keepalive_out.swap(true, Ordering::SeqCst) {
                            let k = Arc::clone(&keepalive_out);
                            let s = if hello_keepalive {
                                Some(Submit::hello())
                            } else if quiet {
                                Some(Submit::get(vc::SYS::PROTOCOL_INFO.id, 0, 16, Delivery::Reliable))
                            } else {
                                None
                            };
                            match s {
                                Some(s) => {
                                    link.submit(s, Box::new(move |_| k.store(false, Ordering::SeqCst)));
                                }
                                None => keepalive_out.store(false, Ordering::SeqCst),
                            }
                        }
                    }
                }
            })
            .expect("spawn wifi tick");
        *self.ticker.lock().unwrap() = Some(h);
    }

    /// How long the calling thread may wait for a reply: the UI thread (or a
    /// worker reading for it) a second at most, any other the whole resend
    /// budget.
    fn wait_limit(&self) -> Option<Duration> {
        let ui = self.ui_thread.is_some() && self.ui_thread == Some(std::thread::current().id());
        (ui || crate::transport::reads_capped()).then_some(UI_WAIT)
    }

    /// A SET longer than one message of this link holds: answered here, not
    /// sent into silence. (A GET's answer the device cuts to fit.)
    fn too_long(&self, req: &CmdRequest) -> bool {
        req.dir == Dir::Set && self.via.as_ref().is_some_and(|v| req.payload.len() > v.max_set())
    }

    fn note_traffic(&self) {
        self.last_traffic.store(self.clock.now().as_millis() as u64, Ordering::Relaxed);
    }

    /// The hub's checks for a command of the local UI, while it shares the
    /// device.
    fn admit_local(&self, req: &CmdRequest) -> LocalAdmission {
        match self.share.tap() {
            Some(tap) => tap.admit_local(req),
            None => LocalAdmission::Run,
        }
    }

    /// One request as `session`'s, recorded as its writer while shared.
    fn exec_recorded(&self, req: &CmdRequest, session: SessionId) -> Result<Vec<u8>, VcStatus> {
        if refused_over_wifi(req) {
            return Err(VcStatus::VcBlocked);
        }
        if self.too_long(req) {
            return Err(VcStatus::VcLength);
        }
        self.note_traffic();
        self.writes.flush();
        let mut token = None;
        let o = self.link.round_trip_submitted(submit_of(req, Delivery::Reliable), self.wait_limit(), |link, s, done| {
            self.share.submit(link, req, session, s, |t| {
                token = t;
                done
            })
        });
        let r = result_of(o);
        if r.is_err() {
            self.share.rollback(token);
        }
        r
    }

    fn read_bulk_unchecked(&self, len: usize) -> Result<Vec<u8>, VcStatus> {
        let _one = self.bulk.lock().unwrap_or_else(|e| e.into_inner());
        let cmd = vc::STORE::ALL_PARAMS_CHUNK;
        let mut restarts = 0;
        'again: loop {
            let mut out = Vec::with_capacity(len);
            while out.len() < len {
                let off = out.len();
                let n = self.chunk_size.min(len - off);
                match self.chunk(&CmdRequest::get(&cmd, off as u16, n as u16)) {
                    Ok((d, _)) if !d.is_empty() => out.extend_from_slice(&d),
                    Err(VcStatus::VcState) if restarts < 2 => {
                        restarts += 1;
                        continue 'again;
                    }
                    // The end of another format's shorter image: its version says so
                    _ if out.first().is_some_and(|&v| v != crate::protocol::WIRE_FORMAT_VERSION) => return Ok(out),
                    Ok(_) => return Err(VcStatus::Error),
                    Err(s) => return Err(s),
                }
            }
            out.truncate(len);
            return Ok(out);
        }
    }

    fn write_bulk_recorded(&self, blob: &[u8], session: SessionId) -> VcStatus {
        let _one = self.bulk.lock().unwrap_or_else(|e| e.into_inner());
        // One image, one BULK_INVALIDATED (source BULK_SET) once the last
        // chunk lands: one writer, as over USB.
        let token = self.share.tap().is_some().then(|| {
            let whole = CmdRequest::set(&vc::STORE::ALL_PARAMS, 0, &[]);
            self.share.writers.lock().unwrap().record(session, whole.id(), 0, Instant::now())
        });
        let cmd = vc::STORE::ALL_PARAMS_CHUNK;
        // Over BLE the device may drop a transfer's session under it (a link
        // blip): the image starts over, twice at most.
        let mut restarts = if self.via.is_some() { 2 } else { 0 };
        let mut off = 0;
        while off < blob.len() {
            let part = &blob[off..blob.len().min(off + self.chunk_size)];
            match self.chunk(&CmdRequest::set(&cmd, off as u16, part)) {
                Ok(_) => off += part.len(),
                Err(VcStatus::VcState) if restarts > 0 => {
                    restarts -= 1;
                    off = 0;
                }
                Err(s) => {
                    self.share.rollback(token);
                    return s;
                }
            }
        }
        VcStatus::Ok
    }

    fn chunk(&self, req: &CmdRequest) -> Result<(Vec<u8>, u32), VcStatus> {
        let end = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            self.note_traffic();
            self.writes.flush();
            let o = self.link.round_trip_within(submit_of(req, Delivery::Reliable), self.wait_limit());
            let sends = o.as_ref().map(|a| a.sends).unwrap_or(0);
            match result_of(o) {
                Ok(d) => return Ok((d, sends)),
                Err(VcStatus::VcState) if sends > 1 => return Err(VcStatus::VcState),
                Err(s) if TRANSIENT.contains(&s) && std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                Err(s) => return Err(s),
            }
        }
    }
}

fn run_step(link: &UdpLink, step: &Step) -> Result<(VcStatus, Vec<u8>), VcStatus> {
    let (id, w_value, payload, len) = step.request();
    let s = match payload {
        Some(p) => Submit::set(id, w_value, &p),
        None => Submit::get(id, w_value, len, Delivery::Reliable),
    };
    link.round_trip(s).map(|a| (wire::status_of(a.status), a.payload))
}

impl Drop for WifiTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.link.stop();
    }
}

impl Transport for WifiTransport {
    /// A direct link to this computer, like USB: the device attributes our
    /// writes to the UDP source, matched in `OWN_SOURCES`.
    fn session(&self) -> SessionId {
        USB_SESSION
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_connected(&self) -> bool {
        let s = self.link.snapshot();
        s.running && !self.is_lost() && s.access.as_ref().is_none_or(|a| !a.is_terminal())
    }

    /// The local UI's command. While the device is shared, the hub's lock
    /// and analyser arbitration apply to it as to any session.
    fn exec(&self, req: &CmdRequest) -> Result<Vec<u8>, VcStatus> {
        match self.admit_local(req) {
            LocalAdmission::Run => self.exec_recorded(req, USB_SESSION),
            LocalAdmission::AnswerOk => Ok(Vec::new()),
            LocalAdmission::Locked => {
                notices::shared().post_lock(lock_text::LOCKED);
                Err(VcStatus::Locked)
            }
        }
    }

    /// A hub session's command; the hub's router already checked it.
    fn exec_as(&self, req: &CmdRequest, session: SessionId) -> Result<Vec<u8>, VcStatus> {
        if session == USB_SESSION {
            return self.exec(req);
        }
        self.exec_recorded(req, session)
    }

    fn exec_poll(&self, req: &CmdRequest) -> Result<Vec<u8>, VcStatus> {
        if req.dir != Dir::Get {
            return self.exec(req);
        }
        if refused_over_wifi(req) {
            return Err(VcStatus::VcBlocked);
        }
        if self.admit_local(req) == LocalAdmission::Locked {
            notices::shared().post_lock(lock_text::LOCKED);
            return Err(VcStatus::Locked);
        }
        self.exec_poll_as(req, USB_SESSION)
    }

    fn exec_poll_as(&self, req: &CmdRequest, session: SessionId) -> Result<Vec<u8>, VcStatus> {
        if req.dir != Dir::Get {
            return self.exec_as(req, session);
        }
        if refused_over_wifi(req) {
            return Err(VcStatus::VcBlocked);
        }
        if self.held.load(Ordering::SeqCst) {
            return Err(VcStatus::Busy);
        }
        let now = self.clock.now();
        {
            let mut t = self.telemetry.lock().unwrap();
            if t.note_demand(now, req.id(), req.w_value) {
                let holding = self.link.snapshot().holding;
                if let Some(d) = t.cached(now, holding, req.id(), req.w_value) {
                    let mut d = d;
                    d.truncate(req.w_length as usize);
                    return Ok(d);
                }
            }
        }
        if self.poll_floor.is_zero() {
            return result_of(self.link.round_trip(submit_of(req, Delivery::Disposable)));
        }
        // Slow link: a poll repeated too soon gets the last answer, and a
        // poll waits behind the writes, so the UI thread's wait is bounded.
        let key = (req.id(), req.w_value);
        if let Some((at, asked, d)) = self.last_polls.lock().unwrap().get(&key) {
            if now.saturating_sub(*at) < self.poll_floor && *asked >= req.w_length {
                return Ok(d[..d.len().min(req.w_length as usize)].to_vec());
            }
        }
        self.note_traffic();
        let r = result_of(self.link.round_trip_within(submit_of(req, Delivery::Disposable), self.wait_limit()));
        if let Ok(d) = &r {
            self.last_polls.lock().unwrap().insert(key, (self.clock.now(), req.w_length, d.clone()));
        }
        r
    }

    fn queues_writes(&self) -> bool {
        true
    }

    /// The local UI's write, queued; the hub's checks apply while shared.
    fn exec_queued(&self, req: &CmdRequest, done: Box<dyn FnOnce(VcStatus) + Send>) {
        if refused_over_wifi(req) {
            done(VcStatus::VcBlocked);
            return;
        }
        match self.admit_local(req) {
            LocalAdmission::Run if self.too_long(req) => return done(VcStatus::VcLength),
            LocalAdmission::Run => {}
            LocalAdmission::AnswerOk => return done(VcStatus::Ok),
            LocalAdmission::Locked => {
                notices::shared().post_lock(lock_text::LOCKED);
                return done(VcStatus::Locked);
            }
        }
        self.note_traffic();
        self.writes.push(req, done);
    }

    /// STORE.ALL_PARAMS_CHUNK reads at increasing offsets. A chunk answered
    /// VC_STATE after a resend means the session was reset under it (the
    /// resend reopened it): the read starts over, twice at most. The hub's
    /// lock applies while shared.
    fn read_bulk(&self, len: usize) -> Result<Vec<u8>, VcStatus> {
        if self.admit_local(&CmdRequest::get(&vc::STORE::ALL_PARAMS, 0, len.min(u16::MAX as usize) as u16)) == LocalAdmission::Locked {
            notices::shared().post_lock(lock_text::LOCKED);
            return Err(VcStatus::Locked);
        }
        self.read_bulk_unchecked(len)
    }

    fn read_bulk_as(&self, len: usize, session: SessionId) -> Result<Vec<u8>, VcStatus> {
        if session == USB_SESSION {
            return self.read_bulk(len);
        }
        self.read_bulk_unchecked(len)
    }

    fn write_bulk(&self, blob: &[u8]) -> VcStatus {
        let whole = CmdRequest::set(&vc::STORE::ALL_PARAMS, 0, &[]);
        match self.admit_local(&whole) {
            LocalAdmission::Run | LocalAdmission::AnswerOk => self.write_bulk_recorded(blob, USB_SESSION),
            LocalAdmission::Locked => {
                notices::shared().post_lock(lock_text::LOCKED);
                VcStatus::Locked
            }
        }
    }

    fn write_bulk_as(&self, blob: &[u8], session: SessionId) -> VcStatus {
        if session == USB_SESSION {
            return self.write_bulk(blob);
        }
        self.write_bulk_recorded(blob, session)
    }

    fn set_link_tap(&self, tap: Option<Arc<dyn LinkTap>>) {
        *self.share.tap.lock().unwrap() = tap;
        // Writers recorded for another hub (or none) are nobody's now.
        *self.share.writers.lock().unwrap() = WriterFifo::default();
    }

    fn attributes_writes(&self) -> bool {
        true
    }

    /// The hub's lock, as the local UI, while the device is shared.
    fn acquire_lock(&self, _reason: &str, timeout: Duration) -> bool {
        notices::shared().note(lock_text::LOCKED);
        match self.share.tap() {
            Some(tap) => {
                let ok = tap.acquire_local_lock(timeout);
                if !ok {
                    notices::shared().post_lock(lock_text::LOCKED);
                }
                ok
            }
            None => true,
        }
    }

    fn release_lock(&self) {
        if let Some(tap) = self.share.tap() {
            tap.release_local_lock();
        }
    }

    fn protocol(&self) -> ProtocolState {
        self.protocol
    }

    fn implements(&self, cmd: &crate::registry::VendorCommand, set: bool) -> Option<bool> {
        self.commands.implements(cmd, set)
    }

    fn caps(&self) -> TransportCaps {
        TransportCaps { is_remote: true, retries_timed_out_reads: true, link: self.via.as_ref().map_or(crate::transport::LinkKind::Wifi, |v| v.link_kind()) }
    }
}

#[cfg(all(test, not(dspi_no_fake_wire)))]
mod tests {
    use super::*;
    use crate::transport::{Device, RefusalQueue, WriteSequence};
    use crate::wifi::fake::{self, FakeDevice, Faults, Model, WireConfig, ANY};

    const TOKEN: [u8; 8] = [8, 6, 7, 5, 3, 0, 9, 1];
    const SERIAL: &str = "E66138935F2A1B2C";

    #[derive(Default)]
    struct Sink {
        got: Mutex<Vec<(Vec<u8>, SessionId)>>,
    }
    impl NotificationSink for Sink {
        fn deliver(&self, p: &[u8], origin: SessionId) {
            self.got.lock().unwrap().push((p.to_vec(), origin));
        }
        fn record(&self, _p: &[u8]) {}
    }

    fn opts(dev: &FakeDevice) -> ConnectOptions {
        let mut o = ConnectOptions::new(&dev.host(), dev.port());
        o.serial = Some(SERIAL.into());
        o.token = TOKEN.to_vec();
        o.identity = Some(Identity { client_id: [5; 8], name: "Linux PC".into() });
        o
    }

    fn device_of(t: &Arc<WifiTransport>) -> (Device, Arc<RefusalQueue>) {
        let q = Arc::new(RefusalQueue::default());
        (Device::new(Arc::clone(t) as Arc<dyn Transport>, Arc::clone(&q), Arc::new(WriteSequence::default())), q)
    }

    /// A lost reply holds the UI thread a second at most (as the Link
    /// transport); any other thread waits out the resend budget.
    #[test]
    fn the_ui_thread_waits_a_second_at_most() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let mut o = opts(&dev);
        o.ui_thread = Some(std::thread::current().id());
        let t = WifiTransport::connect(o).unwrap();
        dev.faults().silent = true;
        let started = std::time::Instant::now();
        let r = t.exec(&CmdRequest::get(&vc::SYS::DEVICE_NAME, 0, 32));
        let waited = started.elapsed();
        assert_eq!(r, Err(VcStatus::Timeout));
        assert!(waited >= UI_WAIT && waited < UI_WAIT + Duration::from_millis(400), "{waited:?}");
        // Another thread waits the whole budget (~2.25 s)
        let t2 = Arc::clone(&t);
        let waited = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let _ = t2.exec(&CmdRequest::get(&vc::SYS::DEVICE_NAME, 0, 32));
            started.elapsed()
        })
        .join()
        .unwrap();
        assert!(waited > Duration::from_millis(2000), "{waited:?}");
        // A worker reading for the UI waits a second, as the UI thread
        let t3 = Arc::clone(&t);
        let waited = std::thread::spawn(move || {
            crate::transport::set_reads_capped(true);
            let started = std::time::Instant::now();
            let _ = t3.exec(&CmdRequest::get(&vc::SYS::DEVICE_NAME, 0, 32));
            started.elapsed()
        })
        .join()
        .unwrap();
        assert!(waited >= UI_WAIT && waited < UI_WAIT + Duration::from_millis(400), "{waited:?}");
        t.close();
    }

    #[test]
    fn connects_identifies_and_reads_capabilities() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        dev.model().unsupported.insert(vc::RADIO::AIRPLAY_STATUS.id);
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        assert_eq!(t.info().serial, SERIAL);
        assert_eq!(t.info().name, "Fake DSPi");
        let p = t.info().platform.unwrap();
        assert_eq!((p.fw_major, p.fw_minor, p.fw_patch), (1, 1, 7));
        assert!(t.protocol().is_paged());
        assert_eq!(t.implements(&vc::RADIO::WIFI_STATUS, false), Some(true));
        assert_eq!(t.implements(&vc::RADIO::AIRPLAY_STATUS, false), Some(false));
        assert!(t.is_connected());
        assert_eq!(dev.holder().unwrap().2, "Linux PC");
    }

    #[test]
    fn wrong_device_and_wrong_token_are_told_apart() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let mut o = opts(&dev);
        o.serial = Some("0000000000000000".into());
        assert_eq!(WifiTransport::connect(o).err(), Some(ConnectError::WrongDevice { found: SERIAL.into() }));
        let mut o = opts(&dev);
        o.token = vec![1; 8];
        assert_eq!(WifiTransport::connect(o).err(), Some(ConnectError::Access(AccessProblem::TOKEN_REJECTED)));
    }

    #[test]
    fn usb_only_commands_are_refused_locally_without_a_datagram() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        dev.clear_received();
        let req = CmdRequest::set(&vc::RADIO::CTRL_TOKEN, 0, &[0; 8]);
        assert_eq!(t.exec(&req), Err(VcStatus::VcBlocked));
        let req = CmdRequest::set(&vc::RADIO::WIFI_SSID, 0, b"net");
        assert_eq!(t.exec(&req), Err(VcStatus::VcBlocked));
        // A GET of a SET_USB_ONLY command is fine.
        dev.model().regs.insert((vc::RADIO::WIFI_SSID.id, ANY), vec![3, b'n', b'e', b't']);
        assert!(t.exec(&CmdRequest::get(&vc::RADIO::WIFI_SSID, 0, 33)).is_ok());
        assert!(dev.received().iter().all(|r| r.command_id() != vc::RADIO::CTRL_TOKEN.id));
    }

    #[test]
    fn writes_queue_and_report_refusals_later() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        let (d, refusals) = device_of(&t);
        dev.faults().silent = true;
        let start = std::time::Instant::now();
        assert_eq!(d.send(&vc::SYS::DEVICE_NAME, 0, b"Kitchen"), VcStatus::Ok);
        assert!(start.elapsed() < Duration::from_millis(100), "send never waits for the device");
        dev.faults().silent = false;
        // A refusal arrives as a reported refusal.
        dev.model().script.insert(vc::SYS::DEVICE_NAME.id, [fake::st::VC_VALUE].into());
        d.send(&vc::SYS::DEVICE_NAME, 0, b"x");
        let end = std::time::Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while got.is_none() && std::time::Instant::now() < end {
            got = refusals.take().filter(|r| r.status == VcStatus::VcValue);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(got.is_some());
    }

    #[test]
    fn queued_writes_keep_their_order() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        let (d, _) = device_of(&t);
        for i in 0..30u8 {
            d.send(&vc::SYS::DEVICE_NAME, 0, &[b'a' + (i % 26)]);
        }
        dev.wait_for("all writes", |dv| dv.model().sets.iter().filter(|s| s.0 == vc::SYS::DEVICE_NAME.id).count() >= 30);
        let seen: Vec<u8> = dev.model().sets.iter().filter(|s| s.0 == vc::SYS::DEVICE_NAME.id).map(|s| s.2[0]).collect();
        let want: Vec<u8> = (0..30u8).map(|i| b'a' + (i % 26)).collect();
        assert_eq!(seen, want);
    }

    #[test]
    fn bulk_round_trips_in_512_byte_chunks() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        dev.model().image = fake::image(1500);
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        let img = t.read_bulk(1500).unwrap();
        assert_eq!(img, fake::image(1500));
        let gets: Vec<u16> = dev.model().gets.iter().filter(|g| g.0 == vc::STORE::ALL_PARAMS_CHUNK.id).map(|g| g.1).collect();
        assert_eq!(gets, vec![0, 512, 1024]);
        let mut new = img.clone();
        new[100] ^= 0xFF;
        assert_eq!(t.write_bulk(&new), VcStatus::Ok);
        assert_eq!(dev.model().image, new);
    }

    #[test]
    fn busy_chunks_are_retried() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        dev.model().image = fake::image(600);
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        dev.model().script.insert(vc::STORE::ALL_PARAMS_CHUNK.id, [fake::st::BUSY, fake::st::VC_BUSY].into());
        assert_eq!(t.read_bulk(600).unwrap(), fake::image(600));
    }

    #[test]
    fn notifications_arrive_with_our_echo_attributed() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let sink = Arc::new(Sink::default());
        let mut o = opts(&dev);
        o.sink = Some(Arc::clone(&sink) as Arc<dyn NotificationSink>);
        let _t = WifiTransport::connect(o).unwrap();
        // PARAM_CHANGED from UDP (ours) and from GPIO (someone else's).
        let mut ours = vec![2, 2, 0, 0, 0, 0, 0, 0, PARAM_SRC_UDP, 0];
        ours[4] = 1;
        let theirs = vec![2, 2, 0, 0, 1, 0, 0, 0, 5, 0];
        dev.push_notification(ours.clone());
        dev.push_notification(theirs.clone());
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while sink.got.lock().unwrap().len() < 2 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let got = sink.got.lock().unwrap().clone();
        assert_eq!(got, vec![(ours, USB_SESSION), (theirs, 0)]);
    }

    /// The hub's side, as the tests see it.
    #[derive(Default)]
    struct Tap {
        got: Mutex<Vec<(Vec<u8>, SessionId)>>,
        locked: AtomicBool,
    }
    impl LinkTap for Tap {
        fn notification(&self, p: &[u8], origin: SessionId) {
            self.got.lock().unwrap().push((p.to_vec(), origin));
        }
        fn admit_local(&self, _req: &CmdRequest) -> LocalAdmission {
            if self.locked.load(Ordering::SeqCst) { LocalAdmission::Locked } else { LocalAdmission::Run }
        }
        fn acquire_local_lock(&self, _timeout: Duration) -> bool {
            true
        }
        fn release_local_lock(&self) {}
    }

    fn param_from(source: u8, seq: u8) -> Vec<u8> {
        vec![2, 2, 0, seq, 1, 0, 0, 0, source, 0]
    }

    fn wait_for(what: &str, f: impl Fn() -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(std::time::Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// M11: shared through the hub, each of our own notifications goes to
    /// the session whose write caused it, in the order the writes went out,
    /// to the local UI and to the hub alike; someone else's has no origin.
    #[test]
    fn shared_notifications_carry_the_writers_session() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let sink = Arc::new(Sink::default());
        let mut o = opts(&dev);
        o.sink = Some(Arc::clone(&sink) as Arc<dyn NotificationSink>);
        let t = WifiTransport::connect(o).unwrap();
        assert!(t.attributes_writes());
        let tap = Arc::new(Tap::default());
        t.set_link_tap(Some(Arc::clone(&tap) as Arc<dyn LinkTap>));
        // A hub client's write, then the local UI's.
        assert!(t.exec_as(&CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, b"Den"), 5).is_ok());
        let (tx, rx) = std::sync::mpsc::channel();
        t.exec_queued(&CmdRequest::set(&vc::SYS::DEVICE_NAME, 1, b"Hall"), Box::new(move |s| tx.send(s).unwrap()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), VcStatus::Ok);
        dev.push_notification(param_from(PARAM_SRC_UDP, 1));
        dev.push_notification(param_from(PARAM_SRC_UDP, 2));
        dev.push_notification(param_from(5, 3));
        wait_for("three", || tap.got.lock().unwrap().len() == 3 && sink.got.lock().unwrap().len() == 3);
        let origins: Vec<SessionId> = tap.got.lock().unwrap().iter().map(|g| g.1).collect();
        assert_eq!(origins, vec![5, USB_SESSION, 0]);
        let local: Vec<SessionId> = sink.got.lock().unwrap().iter().map(|g| g.1).collect();
        assert_eq!(local, origins, "the local UI applies the client's change and drops its own echo");
        // Unshared again: our own sources are the local UI's.
        t.set_link_tap(None);
        dev.push_notification(param_from(PARAM_SRC_UDP, 4));
        wait_for("fourth", || sink.got.lock().unwrap().len() == 4);
        assert_eq!(sink.got.lock().unwrap()[3].1, USB_SESSION);
        assert_eq!(tap.got.lock().unwrap().len(), 3);
    }

    /// M11: the hub's lock applies to the local UI's commands while shared;
    /// a hub session's command is the router's to check.
    #[test]
    fn the_hubs_lock_holds_the_local_ui_back() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        let tap = Arc::new(Tap::default());
        t.set_link_tap(Some(Arc::clone(&tap) as Arc<dyn LinkTap>));
        tap.locked.store(true, Ordering::SeqCst);
        dev.clear_received();
        let name = CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, b"Den");
        assert_eq!(t.exec(&name), Err(VcStatus::Locked));
        let (tx, rx) = std::sync::mpsc::channel();
        t.exec_queued(&name, Box::new(move |s| tx.send(s).unwrap()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), VcStatus::Locked);
        assert_eq!(t.read_bulk(16), Err(VcStatus::Locked));
        assert!(dev.received().iter().all(|r| r.command_id() != vc::SYS::DEVICE_NAME.id), "nothing sent");
        assert!(t.exec_as(&name, 5).is_ok(), "the router already checked a session's command");
    }

    /// A notification too short for its header and sequence number never
    /// reaches the state reader (it indexes them), as from USB.
    #[test]
    fn a_runt_notification_is_dropped() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let sink = Arc::new(Sink::default());
        let mut o = opts(&dev);
        o.sink = Some(Arc::clone(&sink) as Arc<dyn NotificationSink>);
        let _t = WifiTransport::connect(o).unwrap();
        dev.push_notification(vec![2]);
        dev.push_notification(vec![2, 2, 0]);
        dev.push_notification(param_from(5, 1));
        wait_for("the whole one", || !sink.got.lock().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(sink.got.lock().unwrap().clone(), vec![(param_from(5, 1), 0)]);
    }

    /// A drag's values: the newest one waiting replaces the older ones, in
    /// its own place, and every write is answered once. Actions all go out,
    /// and a read finds what was written before it.
    #[test]
    fn waiting_values_are_replaced_by_newer_ones() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        dev.clear_received();
        let (tx, rx) = std::sync::mpsc::channel();
        let queue = |cmd: &crate::registry::VendorCommand, value: u16, data: &[u8]| {
            let tx = tx.clone();
            t.exec_queued(&CmdRequest::set(cmd, value, data), Box::new(move |s| tx.send(s).unwrap()));
        };
        let gain = |v: f32| v.to_le_bytes();
        for i in 0..20 {
            queue(&vc::ROUTE::OUTPUT_GAIN, 0, &gain(-(i as f32)));
        }
        queue(&vc::ROUTE::OUTPUT_GAIN, 1, &gain(-3.0));
        for _ in 0..3 {
            queue(&vc::SYS::STATS_RESET, 0, &[]);
        }
        let _ = t.exec(&CmdRequest::get(&vc::ROUTE::OUTPUT_GAIN, 0, 4));
        for _ in 0..24 {
            rx.recv_timeout(Duration::from_secs(5)).expect("every write is answered");
        }
        assert!(rx.try_recv().is_err(), "once");
        let sent = dev.received();
        let gains: Vec<_> = sent.iter().filter(|r| r.command_id() == vc::ROUTE::OUTPUT_GAIN.id).collect();
        assert_eq!(gains.len(), 4, "the first, the newest, the other output's, and the read");
        assert_eq!(gains[1].payload, gain(-19.0));
        assert_eq!(gains[2].w_value, 1);
        assert!(gains[3].payload.is_empty(), "the read comes after the writes");
        assert_eq!(sent.iter().filter(|r| r.command_id() == vc::SYS::STATS_RESET.id).count(), 3);
    }

    /// m11: closing never waits out a round trip the ticker has in flight.
    #[test]
    fn close_returns_promptly_from_a_silent_device() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        dev.faults().silent = true;
        // A display read makes the ticker ask about telemetry: a round trip
        // the silent device never answers.
        let _ = t.exec_poll(&CmdRequest::get(&vc::MEAS::LEVELS, 0, 41));
        std::thread::sleep(Duration::from_millis(400));
        let started = std::time::Instant::now();
        t.close();
        assert!(started.elapsed() < Duration::from_millis(1500), "{:?}", started.elapsed());
    }

    #[test]
    fn display_reads_are_served_by_telemetry_once_live() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        let (d, _) = device_of(&t);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !t.telemetry_live() {
            assert!(std::time::Instant::now() < end, "telemetry never went live");
            let _ = d.poll(&vc::MEAS::LEVELS, 0, 41);
            std::thread::sleep(Duration::from_millis(30));
        }
        let before = dev.model().gets.iter().filter(|g| g.0 == vc::MEAS::LEVELS.id).count();
        for _ in 0..10 {
            assert_eq!(d.poll(&vc::MEAS::LEVELS, 0, 41).unwrap(), vec![0x11; 41]);
        }
        let after = dev.model().gets.iter().filter(|g| g.0 == vc::MEAS::LEVELS.id).count();
        assert_eq!(before, after, "served from pushes, no GETs");
        assert!(t.telemetry_stats().served >= 10);
    }

    #[test]
    fn display_reads_without_telemetry_go_disposable() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        dev.model().unsupported.insert(vc::RADIO::TELEMETRY.id);
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        let (d, _) = device_of(&t);
        dev.faults().drop_next_out = 1;
        let start = std::time::Instant::now();
        // Lost: one attempt, given up at 200 ms, no resend.
        let r = d.poll(&vc::MEAS::LEVELS, 0, 41);
        assert_eq!(r.unwrap_err().status(), Some(VcStatus::Timeout));
        assert!(start.elapsed() < Duration::from_millis(800));
        assert_eq!(d.poll(&vc::MEAS::LEVELS, 0, 41).unwrap(), vec![0x11; 41]);
    }

    #[test]
    fn keepalive_holds_control_past_the_lapse() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let mut o = opts(&dev);
        o.tuning.hello_interval = Duration::from_millis(200);
        let t = WifiTransport::connect(o).unwrap();
        dev.clear_received();
        std::thread::sleep(Duration::from_millis(700));
        assert!(dev.received().iter().filter(|r| r.kind == PacketType::Hello).count() >= 2);
        assert!(t.snapshot().holding);
    }

    #[test]
    fn close_says_bye() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        assert!(dev.holder().is_some());
        t.close();
        dev.wait_for("bye", |d| d.holder().is_none());
        assert!(!t.is_connected() || !t.snapshot().running);
    }

    #[test]
    fn generation_is_new_per_connection_unless_continued() {
        let dev = FakeDevice::start(Model::new(SERIAL), Some(TOKEN));
        let a = WifiTransport::connect(opts(&dev)).unwrap();
        let ga = a.generation();
        a.close();
        let b = WifiTransport::connect(opts(&dev)).unwrap();
        assert_ne!(b.generation(), ga);
        b.close();
        let mut o = opts(&dev);
        o.generation = Some(ga);
        let c = WifiTransport::connect(o).unwrap();
        assert_eq!(c.generation(), ga);
    }

    #[test]
    fn lossy_link_connects_and_works() {
        let dev = FakeDevice::start_with(
            Model::new(SERIAL),
            WireConfig { enabled: true, open: false, token: Some(TOKEN) },
            Faults { seed: 7, drop_in: 0.1, drop_out: 0.1, delay_max: Duration::from_millis(20), ..Faults::default() },
            Arc::new(SystemClock::new()),
        );
        let t = WifiTransport::connect(opts(&dev)).unwrap();
        assert!(t.exec(&CmdRequest::get(&vc::SYS::SERIAL, 0, 16)).is_ok());
    }
}
