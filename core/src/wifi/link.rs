//! The UDP control link: [`Engine`] on a socket.
//!
//! Threads (Windows bug 2: nothing a listener sees runs on the receive thread):
//!
//! - a **receive thread** per socket only reads datagrams and hands them to
//!   the worker; a replaced socket's thread notices and ends;
//! - the **worker** owns the engine and every timer (`recv_timeout` to the
//!   engine's next deadline), sends, and completes requests;
//! - link **events** (liveness, access, notifications, telemetry, claims) are
//!   posted to a [`SerialQueue`], so a listener may call back into the link.
//!
//! The device address is an IPv4 literal from DISCOVER, mDNS or a record:
//! nothing here resolves a name (Windows bug 3), and each socket is closed
//! with its thread.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::clock::{random_u16, Clock, SystemClock};
use super::engine::{Action, Delivery, Engine, Identity, LinkEvent, Outcome, RequestId, Submit, Tuning};
use super::wire::{self, AccessProblem, Liveness};
use crate::link::client::queue::SerialQueue;
use crate::transport::VcStatus;

/// Receives link events on the link's event queue.
pub type Listener = Arc<dyn Fn(LinkEvent) + Send + Sync>;

pub type Done = Box<dyn FnOnce(Outcome) + Send>;

enum Cmd {
    Submit(RequestId, Submit, Done),
    Abandon(RequestId),
    Datagram(u64, Vec<u8>),
    TakeControl,
    PrepareToConnect,
    Reset(Vec<u8>),
    Rebind,
    Stop(mpsc::Sender<()>),
}

/// What the link looks like now, for status reads off the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSnapshot {
    pub liveness: Liveness,
    pub access: Option<AccessProblem>,
    pub holding: bool,
    pub running: bool,
}

pub struct UdpLink {
    to: SocketAddrV4,
    cmds: mpsc::Sender<Cmd>,
    next_id: AtomicU64,
    snapshot: Arc<Mutex<LinkSnapshot>>,
    budget: Duration,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// Parse a device host: an IPv4 literal only (never a name lookup).
pub fn parse_host(host: &str) -> Option<Ipv4Addr> {
    host.trim().parse::<Ipv4Addr>().ok()
}

fn bind_for(to: SocketAddrV4) -> std::io::Result<UdpSocket> {
    let local = if to.ip().is_loopback() { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let sock = UdpSocket::bind(SocketAddrV4::new(local, 0))?;
    sock.connect(to)?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    Ok(sock)
}

impl UdpLink {
    /// Open a link to `host:port`. `token` is empty or all zero for open mode.
    /// `identity` None: firmware without HELLO (anonymous control).
    pub fn open(host: &str, port: u16, token: &[u8], identity: Option<Identity>, tuning: Tuning, listener: Listener) -> Result<Arc<UdpLink>, String> {
        UdpLink::open_with(host, port, token, identity, tuning, listener, Arc::new(SystemClock::new()))
    }

    pub fn open_with(host: &str, port: u16, token: &[u8], identity: Option<Identity>, tuning: Tuning, listener: Listener,
                     clock: Arc<dyn Clock>) -> Result<Arc<UdpLink>, String> {
        let ip = parse_host(host).ok_or_else(|| format!("not an IPv4 address: {host}"))?;
        let to = SocketAddrV4::new(ip, if port == 0 { wire::DEFAULT_PORT } else { port });
        let sock = bind_for(to).map_err(|e| format!("socket for {to}: {e}"))?;
        let budget = tuning.reliable_budget();
        let (tx, rx) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(LinkSnapshot { liveness: Liveness::Idle, access: None, holding: false, running: true }));
        let mut engine = Engine::new(token, identity, tuning, random_u16());
        engine.start(clock.now());
        let events = SerialQueue::new("wifi link events");
        let mut w = Worker { to, engine, cmds_tx: tx.clone(), sock: None, epoch: 0, clock, waiting: HashMap::new(), listener, events,
                             snapshot: Arc::clone(&snapshot), rebind_at: None };
        w.install(sock);
        w.apply();
        let worker = std::thread::Builder::new().name(format!("wifi link {to}")).spawn(move || w.run(rx)).map_err(|e| e.to_string())?;
        Ok(Arc::new(UdpLink { to, cmds: tx, next_id: AtomicU64::new(1), snapshot, budget, worker: Mutex::new(Some(worker)) }))
    }

    pub fn peer(&self) -> SocketAddrV4 {
        self.to
    }

    pub fn snapshot(&self) -> LinkSnapshot {
        self.snapshot.lock().unwrap().clone()
    }

    /// Queue a request; `done` runs on the link worker when it completes.
    pub fn submit(&self, s: Submit, done: Done) -> RequestId {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if self.cmds.send(Cmd::Submit(id, s, done)).is_err() {
            // The worker is gone: nothing will answer. (`done` went with the message.)
        }
        id
    }

    /// One round trip, waiting at most the resend budget (plus slack). A
    /// request given up on is abandoned, so it is never sent late.
    pub fn round_trip(&self, s: Submit) -> Outcome {
        self.round_trip_within(s, None)
    }

    /// A round trip the caller waits on for at most `limit` (the UI thread's
    /// one second, as the Link transport): past it the request is abandoned
    /// and answers TIMEOUT, so it is never sent late either.
    pub fn round_trip_within(&self, s: Submit, limit: Option<Duration>) -> Outcome {
        self.round_trip_submitted(s, limit, |link, s, done| link.submit(s, done))
    }

    /// [`UdpLink::round_trip_within`] with the submit done by `submit`
    /// (which must call [`UdpLink::submit`] once), so a caller can record
    /// something in the same breath as the request is queued.
    pub fn round_trip_submitted(&self, s: Submit, limit: Option<Duration>, submit: impl FnOnce(&UdpLink, Submit, Done) -> RequestId) -> Outcome {
        let disposable = s.delivery == Delivery::Disposable;
        let (tx, rx) = mpsc::sync_channel(1);
        let id = submit(self, s, Box::new(move |o| {
            let _ = tx.send(o);
        }));
        let mut bound = if disposable { Duration::from_secs(2) } else { self.budget } + Duration::from_secs(5);
        if let Some(l) = limit {
            bound = bound.min(l);
        }
        match rx.recv_timeout(bound) {
            Ok(o) => o,
            Err(RecvTimeoutError::Timeout) => {
                let _ = self.cmds.send(Cmd::Abandon(id));
                Err(VcStatus::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => Err(VcStatus::NoDevice),
        }
    }

    /// A person pressed Take Control.
    pub fn take_control(&self) {
        let _ = self.cmds.send(Cmd::TakeControl);
    }

    pub fn prepare_to_connect(&self) {
        let _ = self.cmds.send(Cmd::PrepareToConnect);
    }

    /// Start over with another token.
    pub fn reset(&self, token: &[u8]) {
        let _ = self.cmds.send(Cmd::Reset(token.to_vec()));
    }

    /// A new socket (the network changed under the old one).
    pub fn rebind(&self) {
        let _ = self.cmds.send(Cmd::Rebind);
    }

    /// Say BYE when holding, fail everything waiting, close the socket.
    /// Idempotent; also run on drop.
    pub fn stop(&self) {
        let (tx, rx) = mpsc::channel();
        if self.cmds.send(Cmd::Stop(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(t) = self.worker.lock().unwrap().take() {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for UdpLink {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Worker {
    to: SocketAddrV4,
    engine: Engine,
    cmds_tx: mpsc::Sender<Cmd>,
    sock: Option<Arc<UdpSocket>>,
    epoch: u64,
    clock: Arc<dyn Clock>,
    waiting: HashMap<RequestId, Done>,
    listener: Listener,
    events: SerialQueue,
    snapshot: Arc<Mutex<LinkSnapshot>>,
    rebind_at: Option<Duration>,
}

impl Worker {
    fn install(&mut self, sock: UdpSocket) {
        self.epoch += 1;
        let sock = Arc::new(sock);
        self.sock = Some(Arc::clone(&sock));
        let epoch = self.epoch;
        let tx = self.cmds_tx.clone();
        let name = format!("wifi recv {}", self.to);
        let _ = std::thread::Builder::new().name(name).spawn(move || {
            let mut buf = vec![0u8; 2048];
            loop {
                match sock.recv(&mut buf) {
                    Ok(n) => {
                        if tx.send(Cmd::Datagram(epoch, buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    // ICMP port unreachable on a connected socket: a loss, keep listening.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
                // Ends when the socket is replaced or the link stops (only this
                // thread and the worker hold it).
                if Arc::strong_count(&sock) == 1 {
                    return;
                }
            }
        });
    }

    fn run(mut self, rx: mpsc::Receiver<Cmd>) {
        loop {
            let now = self.clock.now();
            let wait = self.engine.next_deadline().map(|d| d.saturating_sub(now)).unwrap_or(Duration::from_millis(500));
            let wait = match self.rebind_at {
                Some(at) => wait.min(at.saturating_sub(now)),
                None => wait,
            };
            match rx.recv_timeout(wait.max(Duration::from_millis(1)).min(Duration::from_millis(500))) {
                Ok(Cmd::Stop(ack)) => {
                    self.engine.stop(self.clock.now());
                    self.apply();
                    self.sock = None;
                    self.events.stop();
                    let _ = ack.send(());
                    return;
                }
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.engine.stop(self.clock.now());
                    self.apply();
                    self.events.stop();
                    return;
                }
            }
            let now = self.clock.now();
            if self.rebind_at.is_some_and(|at| at <= now) {
                self.rebind_at = None;
                self.rebind();
            }
            self.engine.on_tick(now);
            self.apply();
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        let now = self.clock.now();
        match cmd {
            Cmd::Submit(id, s, done) => {
                self.waiting.insert(id, done);
                self.engine.submit(now, id, s);
            }
            Cmd::Abandon(id) => self.engine.abandon(now, id),
            Cmd::Datagram(epoch, d) => {
                if epoch == self.epoch {
                    self.engine.on_datagram(now, &d);
                }
            }
            Cmd::TakeControl => self.engine.take_control(),
            Cmd::PrepareToConnect => self.engine.prepare_to_connect(),
            Cmd::Reset(token) => self.engine.reset(now, &token),
            Cmd::Rebind => self.rebind(),
            Cmd::Stop(_) => unreachable!(),
        }
    }

    fn rebind(&mut self) {
        match bind_for(self.to) {
            Ok(s) => {
                self.install(s);
                self.engine.socket_replaced();
            }
            Err(e) => {
                log::warn!("[WIFI] new socket for {}: {e}", self.to);
                self.rebind_at = Some(self.clock.now() + Duration::from_secs(1));
            }
        }
    }

    fn apply(&mut self) {
        let actions = self.engine.take_actions();
        // The snapshot first: a caller woken by a completion (a refused
        // connect) reads the access problem that refused it.
        let snap = LinkSnapshot {
            liveness: self.engine.liveness(),
            access: self.engine.access().cloned(),
            holding: self.engine.holding(),
            running: self.engine.running(),
        };
        if *self.snapshot.lock().unwrap() != snap {
            *self.snapshot.lock().unwrap() = snap;
        }
        for a in actions {
            match a {
                Action::Send(d) => {
                    let failed = match &self.sock {
                        Some(s) => match s.send(&d) {
                            Ok(_) => false,
                            // Refused: the device's port is closed right now; a loss.
                            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => false,
                            Err(e) => {
                                log::debug!("[WIFI] send to {}: {e}", self.to);
                                true
                            }
                        },
                        None => true,
                    };
                    // The network went away under the socket: a new one in a second.
                    if failed && self.rebind_at.is_none() && self.engine.running() {
                        self.rebind_at = Some(self.clock.now() + Duration::from_secs(1));
                    }
                }
                Action::Complete(id, o) => {
                    if let Some(done) = self.waiting.remove(&id) {
                        done(o);
                    }
                }
                Action::Event(ev) => {
                    let l = Arc::clone(&self.listener);
                    self.events.post(move || l(ev));
                }
            }
        }
    }
}

/// The local address the link would use to reach `to` (for picking the
/// interface a host is on). Never sends anything.
pub fn local_addr_for(to: SocketAddrV4) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(to).ok()?;
    match s.local_addr().ok()? {
        SocketAddr::V4(a) => Some(*a.ip()),
        _ => None,
    }
}

#[cfg(all(test, not(dspi_no_fake_wire)))]
mod tests {
    use super::*;
    use crate::registry::vc;
    use crate::wifi::fake::{FakeDevice, Faults, Model, WireConfig};
    use crate::wifi::wire::AccessKind;

    const TOKEN: [u8; 8] = [3, 1, 4, 1, 5, 9, 2, 6];

    fn ident(n: u8, name: &str) -> Identity {
        Identity { client_id: [n; 8], name: name.into() }
    }

    fn quiet() -> Listener {
        Arc::new(|_| {})
    }

    fn serial_get() -> Submit {
        Submit::get(vc::SYS::SERIAL.id, 0, 16, Delivery::Reliable)
    }

    #[test]
    fn round_trip_against_the_firmware() {
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        let link = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(1, "Desk")), Tuning::default(), quiet()).unwrap();
        let a = link.round_trip(serial_get()).unwrap();
        assert_eq!(a.payload, b"ABCDEF0123456789");
        assert!(link.snapshot().holding);
        assert_eq!(dev.holder().unwrap().2, "Desk");
        link.stop();
        // BYE released control.
        dev.wait_for("release", |d| d.holder().is_none());
    }

    #[test]
    fn lossy_network_still_completes_every_request_in_order() {
        for seed in 1..=4u64 {
            let dev = FakeDevice::start_with(
                Model::new("ABCDEF0123456789"),
                WireConfig { enabled: true, open: false, token: Some(TOKEN) },
                Faults { seed, drop_in: 0.1, drop_out: 0.1, duplicate: 0.1, delay_max: Duration::from_millis(30), ..Faults::default() },
                Arc::new(SystemClock::new()),
            );
            let link = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(1, "Desk")), Tuning::default(), quiet()).unwrap();
            let mut ok = 0;
            for i in 0..20u8 {
                if link.round_trip(Submit::set(0x0521, i as u16, &[i, 0, 0, 0])).is_ok() {
                    ok += 1;
                }
            }
            // Per send 0.81 gets through; four lost in a row is ~0.1 %.
            assert!(ok >= 19, "seed {seed}: {ok}/20 completed");
            // Each SET ran at most once (dedupe), in order.
            let sets: Vec<u16> = dev.model().sets.iter().filter(|s| s.0 == 0x0521).map(|s| s.1).collect();
            let mut sorted = sets.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(sets, sorted, "seed {seed}: no repeats, in order");
        }
    }

    #[test]
    fn silent_device_times_out_after_the_budget_and_never_sends_late() {
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        dev.faults().silent = true;
        let mut t = Tuning::default();
        t.resend = vec![Duration::from_millis(20); 4];
        let link = UdpLink::open(&dev.host(), dev.port(), &TOKEN, None, t, quiet()).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(link.round_trip(serial_get()), Err(VcStatus::Timeout));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    /// Windows bug 2: link events ran on the UDP receive thread (deadlock
    /// when a listener called back into the link).
    #[test]
    fn regression_bug02_events_never_run_on_the_receive_thread_and_may_call_back() {
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let link_slot: Arc<Mutex<Option<Arc<UdpLink>>>> = Arc::default();
        let (s, slot) = (Arc::clone(&seen), Arc::clone(&link_slot));
        let listener: Listener = Arc::new(move |ev| {
            s.lock().unwrap().push(std::thread::current().name().unwrap_or("").to_string());
            if let LinkEvent::Notification(_) = ev {
                // Calling back into the link from a listener must not deadlock.
                if let Some(l) = slot.lock().unwrap().clone() {
                    let _ = l.round_trip(Submit::get(vc::SYS::SERIAL.id, 0, 16, Delivery::Reliable));
                }
            }
        });
        let link = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(1, "Desk")), Tuning::default(), listener).unwrap();
        *link_slot.lock().unwrap() = Some(Arc::clone(&link));
        link.round_trip(serial_get()).unwrap();
        dev.push_notification(vec![2, 3, 0, 0, 2, 0, 0, 0]);
        dev.wait_for("the callback's request", |d| d.model().gets.iter().filter(|g| g.0 == vc::SYS::SERIAL.id).count() >= 2);
        let names = seen.lock().unwrap().clone();
        assert!(!names.is_empty());
        assert!(names.iter().all(|n| n == "wifi link events"), "{names:?}");
        *link_slot.lock().unwrap() = None;
    }

    /// Windows bug 3: blocking DNS under the link lock, and a socket leak.
    #[test]
    fn regression_bug03_names_are_never_resolved_and_sockets_close() {
        let start = std::time::Instant::now();
        assert!(UdpLink::open("dspi-1234.local", 43715, &TOKEN, None, Tuning::default(), quiet()).is_err());
        assert!(UdpLink::open("example.invalid", 43715, &TOKEN, None, Tuning::default(), quiet()).is_err());
        assert!(start.elapsed() < Duration::from_millis(50), "no lookup was made");
        let fds = || std::fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0);
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        let before = fds();
        for _ in 0..20 {
            let link = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(1, "Desk")), Tuning::default(), quiet()).unwrap();
            link.rebind();
            link.round_trip(serial_get()).unwrap();
            drop(link);
        }
        std::thread::sleep(Duration::from_millis(250));
        // Other tests run in parallel and open sockets too: allow slack, but
        // 20 links with a rebind each leaking would be 40.
        assert!(fds() < before + 20, "sockets leaked: {} -> {}", before, fds());
    }

    #[test]
    fn rebind_keeps_working_and_says_hello_from_the_new_port() {
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        let link = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(4, "Desk")), Tuning::default(), quiet()).unwrap();
        link.round_trip(serial_get()).unwrap();
        let p1 = dev.holder().unwrap().0;
        link.rebind();
        link.round_trip(serial_get()).unwrap();
        let p2 = dev.holder().unwrap().0;
        assert_ne!(p1, p2, "the same ID from a new socket reclaimed");
    }

    #[test]
    fn take_control_against_the_firmware() {
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        let a = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(1, "Ann's Mac")), Tuning::default(), quiet()).unwrap();
        a.round_trip(serial_get()).unwrap();
        let b = UdpLink::open(&dev.host(), dev.port(), &TOKEN, Some(ident(2, "Desk")), Tuning::default(), quiet()).unwrap();
        assert_eq!(b.round_trip(serial_get()), Err(VcStatus::NoDevice));
        let p = b.snapshot().access.unwrap();
        assert_eq!(p, AccessProblem::in_use(Some("Ann's Mac".into())));
        b.take_control();
        b.round_trip(serial_get()).unwrap();
        assert_eq!(dev.holder().unwrap().2, "Desk");
        // A is told, and stays off.
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while a.snapshot().access.is_none() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(a.snapshot().access.unwrap().kind, AccessKind::ControlTaken);
        assert_eq!(a.round_trip(serial_get()), Err(VcStatus::NoDevice));
        assert_eq!(dev.holder().unwrap().2, "Desk", "the displaced link never reclaims");
    }

    #[test]
    fn wrong_token_is_terminal() {
        let dev = FakeDevice::start(Model::new("ABCDEF0123456789"), Some(TOKEN));
        let link = UdpLink::open(&dev.host(), dev.port(), &[7; 8], Some(ident(1, "Desk")), Tuning::default(), quiet()).unwrap();
        assert_eq!(link.round_trip(serial_get()), Err(VcStatus::NoDevice));
        assert_eq!(link.snapshot().access, Some(AccessProblem::TOKEN_REJECTED));
    }

    #[test]
    fn local_addr_for_loopback() {
        assert_eq!(local_addr_for(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)), Some(Ipv4Addr::LOCALHOST));
    }
}
