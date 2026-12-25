//! Which DSPi are in range over Bluetooth, and how to reach them (macOS
//! `BLELinkCoordinator`, `BluetoothControl`, `BLEDeviceLinks`).
//!
//! The rules for using the radio are here:
//!
//! - The central, and with it the D-Bus connection, is made once
//!   [`BleCoordinator::start`] finds a record with BLE control on, when one
//!   is learned later, or when a person asks ([`BleCoordinator::scan_for`],
//!   a connection). Until then this thread sleeps.
//! - Scanning goes in rounds (6 s on, 9 s off), and not while any BLE path is
//!   open or opening.
//! - An advertiser whose address is in no record is asked who it is, once:
//!   DISCOVER needs no token and never claims control.
//!
//! For the parts to come (UI, the USB > Wi-Fi > BLE policy, connecting by
//! itself, a board being waited for):
//!
//! | Need | Use |
//! |---|---|
//! | The computer's Bluetooth | [`BleCoordinator::radio`], [`BleEvent::Radio`] |
//! | Devices to list | [`BleCoordinator::reachable`], [`BleEvent::Reachable`] |
//! | "It is here now" (auto-connect, awaited board) | [`BleEvent::Sighted`] |
//! | Facts read over USB or another link | [`BleCoordinator::learn`] with [`super::UsbFacts::parse`] |
//! | A connection | [`BleCoordinator::options`], change what is needed, [`BleCoordinator::connect`] |
//! | Token or adoption changed | [`BleCoordinator::records_changed`] |
//! | Forget a device | [`BleCoordinator::forget`] |
//!
//! A connection is a [`WifiTransport`] whose `caps().link` is
//! `LinkKind::Ble`. Its loss is `WifiEvent::Liveness(Offline)`, at once; to
//! come back, connect again with the old transport's `generation`.

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::carrier::{BleCarrier, BleSource, LivePaths};
use super::central::{Central, CentralEvent, CentralSink, RadioState, Sighting};
use super::records::BleRecords;
use super::UsbFacts;
use crate::wifi::clock::SystemClock;
use crate::wifi::engine::{Delivery, Identity, Submit, Tuning};
use crate::wifi::link::UdpLink;
use crate::wifi::transport::{ConnectError, ConnectOptions, WifiEvent, WifiTransport};
use crate::wifi::wire::{self, AccessProblem, Liveness, PacketType, Reply};
use crate::transport::VcStatus;

/// A device this computer may control over BLE, in range now or connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reachable {
    pub serial: String,
    pub name: Option<String>,
    /// Another computer controls it: its name (maybe empty).
    pub held_by: Option<String>,
    pub open_mode: bool,
    /// Signal strength when last heard; None while only connected.
    pub rssi: Option<i16>,
}

impl Reachable {
    /// The signal moves with every advertisement; it is not news by itself.
    fn same_but_signal(&self, o: &Reachable) -> bool {
        Reachable { rssi: None, ..self.clone() } == Reachable { rssi: None, ..o.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BleEvent {
    Radio(RadioState),
    /// The list changed (not for signal strength alone).
    Reachable,
    /// This controllable device was heard advertising just now.
    Sighted(String),
}

/// What DISCOVER says about an advertiser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identified {
    pub serial: String,
    pub name: Option<String>,
    pub open_mode: bool,
}

#[derive(Debug, Clone)]
pub struct Timing {
    pub scan_on: Duration,
    pub scan_off: Duration,
    pub freshness: Duration,
    pub identify_retry: Duration,
    pub link: Tuning,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            scan_on: super::SCAN_ON,
            scan_off: super::SCAN_OFF,
            freshness: super::SIGHTING_FRESHNESS,
            identify_retry: super::IDENTIFY_RETRY,
            link: super::tuning(),
        }
    }
}

pub type TokenOf = Arc<dyn Fn(&str) -> Option<[u8; 8]> + Send + Sync>;
pub type MakeCentral = Box<dyn Fn(CentralSink) -> Arc<dyn Central> + Send + Sync>;

/// What the coordinator works with.
pub struct Wiring {
    pub records: Arc<BleRecords>,
    /// The control token of a serial (the Wi-Fi token store's).
    pub token: TokenOf,
    pub identity: Option<Identity>,
    pub make_central: MakeCentral,
    /// Called on the coordinator's own thread; must not block for long.
    pub events: Arc<dyn Fn(BleEvent) + Send + Sync>,
    pub timing: Timing,
}

impl Wiring {
    /// BlueZ on the system bus.
    pub fn system(records: Arc<BleRecords>, token: TokenOf, identity: Identity, events: Arc<dyn Fn(BleEvent) + Send + Sync>) -> Wiring {
        Wiring {
            records,
            token,
            identity: Some(identity),
            make_central: Box::new(|sink| Arc::new(super::bluez::BluezCentral::new(super::bluez::Bus::configured(), sink))),
            events,
            timing: Timing::default(),
        }
    }
}

enum Msg {
    Central(CentralEvent),
    /// Records, tokens or paths changed.
    Look,
    Identified(String, Option<Identified>),
    ScanFor(Duration),
    Stop,
}

/// What is known of a serial's connection.
#[derive(Default)]
struct LinkFacts {
    transport: Weak<WifiTransport>,
    live: bool,
    access: Option<AccessProblem>,
}

struct Inner {
    w: Wiring,
    tx: Mutex<mpsc::Sender<Msg>>,
    central: Mutex<Option<Arc<dyn Central>>>,
    live: Arc<LivePaths>,
    links: Mutex<HashMap<String, LinkFacts>>,
    reachable: Mutex<Vec<Reachable>>,
}

impl Inner {
    fn tell(&self, m: Msg) {
        let _ = self.tx.lock().unwrap().send(m);
    }

    fn central(&self) -> Arc<dyn Central> {
        let mut c = self.central.lock().unwrap();
        if let Some(c) = &*c {
            return Arc::clone(c);
        }
        let tx = Mutex::new(self.tx.lock().unwrap().clone());
        let made = (self.w.make_central)(Arc::new(move |ev| {
            let _ = tx.lock().unwrap().send(Msg::Central(ev));
        }));
        *c = Some(Arc::clone(&made));
        made
    }

    /// The address and token to control a serial with, None when this
    /// computer may not (zeros: open mode).
    fn way_to(&self, serial: &str) -> Option<(String, [u8; 8], bool)> {
        let r = self.w.records.get(serial).filter(|r| r.control_on)?;
        let address = r.address?;
        match (self.w.token)(&r.serial) {
            Some(t) => Some((address, t, false)),
            None if r.open_mode => Some((address, [0; 8], true)),
            None => None,
        }
    }

    fn note_link(&self, serial: &str, f: impl FnOnce(&mut LinkFacts)) {
        f(self.links.lock().unwrap().entry(serial.to_ascii_uppercase()).or_default());
        self.tell(Msg::Look);
    }
}

pub struct BleCoordinator {
    inner: Arc<Inner>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BleCoordinator {
    /// Uses no Bluetooth yet.
    pub fn new(w: Wiring) -> BleCoordinator {
        let (tx, rx) = mpsc::channel();
        let live = Arc::new(LivePaths::default());
        let poke = Mutex::new(tx.clone());
        live.on_change(Arc::new(move || {
            let _ = poke.lock().unwrap().send(Msg::Look);
        }));
        let inner = Arc::new(Inner { w, tx: Mutex::new(tx), central: Mutex::new(None), live, links: Mutex::default(), reachable: Mutex::default() });
        let i = Arc::clone(&inner);
        let thread = std::thread::Builder::new().name("ble coordinator".into()).spawn(move || Rounds::new(i).run(rx)).ok();
        BleCoordinator { inner, thread }
    }

    /// Scan in rounds from now on, while some record has BLE control on.
    pub fn start(&self) {
        self.inner.tell(Msg::Look);
    }

    /// `Unknown` until Bluetooth is first used.
    pub fn radio(&self) -> RadioState {
        self.inner.central.lock().unwrap().as_ref().map_or(RadioState::Unknown, |c| c.state())
    }

    /// By serial.
    pub fn reachable(&self) -> Vec<Reachable> {
        self.inner.reachable.lock().unwrap().clone()
    }

    pub fn records(&self) -> &Arc<BleRecords> {
        &self.inner.w.records
    }

    /// A person looks for devices: scan without pauses for this long, also
    /// when no record has BLE control on.
    pub fn scan_for(&self, d: Duration) {
        self.inner.tell(Msg::ScanFor(d));
    }

    /// Facts read from the device over another link (macOS
    /// `learnOverUSB`). Bluetooth starts, or stops, being used by them.
    pub fn learn(&self, serial: &str, name: Option<&str>, facts: &UsbFacts) {
        // A device that never had BLE control needs no record.
        if !facts.control_on && self.inner.w.records.get(serial).is_none() {
            return;
        }
        let changed = self.inner.w.records.update(serial, |r| {
            r.control_on = facts.control_on;
            r.open_mode = facts.open_mode;
            if let Some(a) = &facts.address {
                r.address = Some(a.clone());
            }
            if let Some(n) = name.filter(|n| !n.is_empty()) {
                r.name = Some(n.to_string());
            }
        });
        if changed {
            self.records_changed();
        }
    }

    /// After an adoption, a new token or a change of the records: a refusal
    /// noted before says nothing any more.
    pub fn records_changed(&self) {
        for f in self.inner.links.lock().unwrap().values_mut() {
            f.access = None;
        }
        self.inner.tell(Msg::Look);
    }

    pub fn forget(&self, serial: &str) {
        self.inner.w.records.remove(serial);
        self.inner.links.lock().unwrap().remove(&serial.to_ascii_uppercase());
        self.inner.tell(Msg::Look);
    }

    /// How to connect to a serial over BLE. None when it has no BLE control,
    /// its address is not known, or there is no token for it.
    pub fn options(&self, serial: &str) -> Option<ConnectOptions> {
        let (address, token, _) = self.inner.way_to(serial)?;
        let mut o = ConnectOptions::new("", 0);
        o.serial = Some(serial.to_ascii_uppercase());
        o.token = token.to_vec();
        o.identity = self.inner.w.identity.clone();
        o.tuning = self.inner.w.timing.link.clone();
        o.via = Some(Arc::new(BleSource::new(&address, self.inner.central(), Arc::clone(&self.inner.live))));
        Some(o)
    }

    /// Connects with [`BleCoordinator::options`]'s answer; blocks for up to
    /// about 16 s, so not on the UI thread. What the link says later
    /// (its liveness, a refusal) also shows in [`BleCoordinator::reachable`].
    pub fn connect(&self, mut o: ConnectOptions) -> Result<Arc<WifiTransport>, ConnectError> {
        let serial = o.serial.clone().unwrap_or_default();
        let (inner, theirs, s) = (Arc::downgrade(&self.inner), o.events.take(), serial.clone());
        o.events = Some(Arc::new(move |sn: &str, ev: WifiEvent| {
            if let Some(i) = inner.upgrade() {
                match &ev {
                    WifiEvent::Liveness(l) => i.note_link(&s, |f| f.live = matches!(l, Liveness::Online | Liveness::Degraded)),
                    WifiEvent::Access(a) => i.note_link(&s, |f| f.access = a.clone()),
                }
            }
            if let Some(t) = &theirs {
                t(sn, ev);
            }
        }));
        let r = WifiTransport::connect(o);
        self.inner.note_link(&serial, |f| match &r {
            Ok(t) => {
                // A refusal of an earlier link is over.
                f.access = t.snapshot().access;
                f.live = t.snapshot().liveness != Liveness::Offline;
                f.transport = Arc::downgrade(t);
            }
            Err(e) => {
                f.live = false;
                f.transport = Weak::new();
                if let ConnectError::Access(p) = e {
                    f.access = Some(p.clone());
                }
            }
        });
        r
    }
}

impl Drop for BleCoordinator {
    fn drop(&mut self) {
        self.inner.tell(Msg::Stop);
        if let Some(t) = self.thread.take() {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
        // Its thread disconnects what is left.
        let c = self.inner.central.lock().unwrap().take();
        drop(c);
    }
}

/// Who is at `address`: connects, asks once (with resends), disconnects.
pub fn identify(address: &str, central: Arc<dyn Central>, live: Arc<LivePaths>, tuning: Tuning) -> Option<Identified> {
    let give_up = Instant::now() + super::CONNECT_WINDOW;
    let link = UdpLink::open_carrier(
        std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, 0),
        &format!("ble identify {address}"),
        Box::new(BleCarrier::new(address, central, live)),
        &[],
        None,
        tuning,
        Arc::new(|_| {}),
        Arc::new(SystemClock::new()),
    )
    .ok()?;
    let ask = || Submit {
        kind: PacketType::Discover,
        b_request: 0,
        w_value: 0,
        w_index: 0,
        w_length: 0,
        payload: Vec::new(),
        delivery: Delivery::Reliable,
    };
    let answer = loop {
        let left = give_up.saturating_duration_since(Instant::now());
        match link.round_trip_within(ask(), Some(left)) {
            Err(VcStatus::Timeout) if Instant::now() < give_up => {}
            r => break r,
        }
    };
    link.stop();
    parse_discover(answer.ok().filter(|a| a.status == 0)?.payload)
}

/// The DISCOVER payload: the same 97 bytes as over UDP.
pub fn parse_discover(payload: Vec<u8>) -> Option<Identified> {
    if payload.len() < wire::DISCOVER_LEN {
        return None;
    }
    let a = wire::parse_discover_reply(&Reply { kind: PacketType::Discover, seq: 0, status: 0, payload }.encode(), "")?;
    Some(Identified { serial: a.serial?, name: a.name, open_mode: a.control.is_some_and(|c| c.open_mode) })
}

// ── The thread ──

struct Rounds {
    i: Arc<Inner>,
    radio: RadioState,
    sightings: HashMap<String, Sighting>,
    identifying: Option<String>,
    failed_at: HashMap<String, Instant>,
    /// Some record has BLE control on.
    active: bool,
    /// The current round and when it ends.
    round: (bool, Option<Instant>),
    asked_until: Option<Instant>,
    scanning: bool,
}

impl Rounds {
    fn new(i: Arc<Inner>) -> Rounds {
        Rounds {
            i,
            radio: RadioState::Unknown,
            sightings: HashMap::new(),
            identifying: None,
            failed_at: HashMap::new(),
            active: false,
            round: (false, None),
            asked_until: None,
            scanning: false,
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Msg>) {
        loop {
            let next = self.next_wake();
            let m = match next {
                Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match m {
                Ok(Msg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(Msg::Central(CentralEvent::State(s))) => self.radio_changed(s),
                Ok(Msg::Central(CentralEvent::Sighting(s))) => self.sighted(s),
                Ok(Msg::Look) => {}
                Ok(Msg::Identified(address, who)) => self.identified(address, who),
                Ok(Msg::ScanFor(d)) => {
                    let until = Instant::now() + d;
                    self.asked_until = Some(self.asked_until.map_or(until, |t| t.max(until)));
                    // Asked even of a radio that is off: it may have come back.
                    self.i.central().start_scan();
                    self.scanning = true;
                }
            }
            self.settle();
        }
    }

    /// When something changes by itself: a round, the asked scan, a device
    /// not heard for a while. None: nothing to wait for.
    fn next_wake(&self) -> Option<Instant> {
        let listed = self.i.reachable.lock().unwrap().iter().any(|r| r.rssi.is_some());
        let stale = listed.then(|| self.sightings.values().map(|s| s.at + self.i.w.timing.freshness).filter(|t| *t > Instant::now()).min()).flatten();
        [self.round.1, self.asked_until, stale].into_iter().flatten().min()
    }

    fn asked(&self) -> bool {
        self.asked_until.is_some()
    }

    fn settle(&mut self) {
        let now = Instant::now();
        if self.asked_until.is_some_and(|t| t <= now) {
            self.asked_until = None;
        }
        let active = self.i.w.records.any_control_on();
        if active != self.active {
            self.active = active;
            self.round = (active, active.then(|| now + self.i.w.timing.scan_on));
            if active {
                // Makes the central the first time.
                self.radio = self.i.central().state();
            }
        }
        if self.round.1.is_some_and(|t| t <= now) {
            let on = !self.round.0;
            self.round = (on, Some(now + if on { self.i.w.timing.scan_on } else { self.i.w.timing.scan_off }));
        }
        let round = self.active && self.round.0 && self.radio == RadioState::PoweredOn;
        let want = (round || self.asked()) && !self.i.live.any();
        if want != self.scanning {
            self.scanning = want;
            let c = self.i.central();
            if want { c.start_scan() } else { c.stop_scan() }
        }
        self.identify_next();
        self.publish();
    }

    fn radio_changed(&mut self, s: RadioState) {
        self.radio = s;
        if s != RadioState::PoweredOn {
            self.sightings.clear();
        } else if self.active {
            self.round = (true, Some(Instant::now() + self.i.w.timing.scan_on));
        }
        (self.i.w.events)(BleEvent::Radio(s));
    }

    fn sighted(&mut self, s: Sighting) {
        if !self.active && !self.asked() {
            return;
        }
        let r = self.i.w.records.at_address(&s.address);
        if let Some(r) = r {
            // Advertising proves BLE control is on, whatever the last read said.
            if !r.control_on || (s.name.is_some() && s.name != r.name) {
                self.i.w.records.update(&r.serial, |r| {
                    r.control_on = true;
                    r.name = s.name.clone().or(r.name.take());
                });
            }
            self.sightings.insert(s.address.clone(), s);
            self.publish();
            if self.i.way_to(&r.serial).is_some() {
                (self.i.w.events)(BleEvent::Sighted(r.serial));
            }
        } else {
            self.sightings.insert(s.address.clone(), s);
        }
    }

    /// One unknown advertiser at a time, the strongest first.
    fn identify_next(&mut self) {
        if self.identifying.is_some() || !(self.active || self.asked()) || self.i.live.any() {
            return;
        }
        let now = Instant::now();
        let t = &self.i.w.timing;
        self.failed_at.retain(|_, at| now.duration_since(*at) < t.identify_retry);
        self.sightings.retain(|_, s| now.duration_since(s.at) < t.freshness);
        let Some(next) = self
            .sightings
            .values()
            .filter(|s| !self.failed_at.contains_key(&s.address) && self.i.w.records.at_address(&s.address).is_none())
            .max_by_key(|s| s.rssi)
        else {
            return;
        };
        let address = next.address.clone();
        log::info!("[BLE] {address}: identifying ({} dBm)", next.rssi);
        self.identifying = Some(address.clone());
        let (central, live, tuning) = (self.i.central(), Arc::clone(&self.i.live), self.i.w.timing.link.clone());
        let tx = self.i.tx.lock().unwrap().clone();
        let a = address.clone();
        let spawned = std::thread::Builder::new().name("ble identify".into()).spawn(move || {
            let who = identify(&a, central, live, tuning);
            let _ = tx.send(Msg::Identified(a, who));
        });
        if spawned.is_err() {
            self.identifying = None;
            self.failed_at.insert(address, now);
        }
    }

    fn identified(&mut self, address: String, who: Option<Identified>) {
        self.identifying = None;
        let Some(who) = who else {
            log::info!("[BLE] {address}: did not say who it is; asked again in {} s", self.i.w.timing.identify_retry.as_secs());
            self.failed_at.insert(address, Instant::now());
            return;
        };
        log::info!("[BLE] {address}: is {}, open mode {}", who.serial, who.open_mode);
        self.i.w.records.update(&who.serial, |r| {
            r.address = Some(address.clone());
            r.control_on = true;
            r.open_mode = who.open_mode;
            if let Some(n) = who.name.filter(|n| !n.is_empty()) {
                r.name = Some(n);
            }
        });
        self.publish();
        if self.i.way_to(&who.serial).is_some() {
            (self.i.w.events)(BleEvent::Sighted(who.serial));
        }
    }

    /// A device another computer controls stays listed, marked, so it can be
    /// taken over; one that refused this computer's token does not.
    fn publish(&mut self) {
        let now = Instant::now();
        let list: Vec<Reachable> = if self.radio != RadioState::PoweredOn {
            Vec::new()
        } else {
            let links = self.i.links.lock().unwrap();
            self.i
                .w
                .records
                .all()
                .into_iter()
                .filter_map(|r| {
                    let heard = r.address.as_ref().and_then(|a| self.sightings.get(a)).filter(|s| now.duration_since(s.at) < self.i.w.timing.freshness);
                    let link = links.get(&r.serial);
                    let live = link.is_some_and(|l| l.live && l.transport.upgrade().is_some_and(|t| t.snapshot().running));
                    if heard.is_none() && !live {
                        return None;
                    }
                    let (_, _, open_mode) = self.i.way_to(&r.serial)?;
                    let access = link.and_then(|l| l.access.as_ref());
                    if access.is_some_and(|a| !a.is_held_elsewhere()) {
                        return None;
                    }
                    let held_by = access.map(|a| a.holder_name().unwrap_or_default().to_string());
                    Some(Reachable { serial: r.serial, name: r.name, held_by, open_mode, rssi: heard.map(|s| s.rssi) })
                })
                .collect()
        };
        let news = {
            let mut cur = self.i.reachable.lock().unwrap();
            let same = cur.len() == list.len() && cur.iter().zip(&list).all(|(a, b)| a.same_but_signal(b));
            *cur = list;
            !same
        };
        if news {
            (self.i.w.events)(BleEvent::Reachable);
        }
    }
}
