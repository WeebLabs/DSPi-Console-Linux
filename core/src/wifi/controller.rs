//! Wi-Fi routes, the device the core is on over Wi-Fi, and USB↔Wi-Fi
//! failover (macOS `WiFiLinkCoordinator` and the `LinkHub` Wi-Fi parts;
//! Windows `WifiCoordinator`).
//!
//! - **Routes**: one per discovered device this computer may drive (a token
//!   stored here, or open mode), listed "In use by …" when another
//!   controller holds it.
//! - **One controller**: a device another console holds, or took from us, is
//!   never contacted again until a person picks **Take Control** (the
//!   displaced console never reclaims).
//! - **Failover**: when the open USB board goes, its Wi-Fi path is claimed
//!   within the failover window, continuing the USB connection's generation;
//!   on failure it retries every 3 s for 60 s. When the board comes back on
//!   USB the Wi-Fi link says BYE and the core goes back to USB.
//! - Every pick (and USB coming back) bumps an epoch: a connect or failover
//!   that finishes after it changes nothing (Windows bugs 6 and 9).
//!
//! The core's device slot is reached through [`SlotHost`]; this module never
//! touches the core lock itself.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::discovery::{Discovery, DiscoveryTuning, DnsSdSource, Found};
use super::engine::{Identity, Tuning};
use super::store::{RecordStore, TokenBackend, WifiRecord};
use super::transport::{ConnectError, ConnectOptions, WifiEvent, WifiTransport};
use super::wire::{self, AccessProblem, Liveness};
use crate::link::client::composite::{DeviceEntry, WifiRoutes};
use crate::link::hub::registry::OfflineNote;
use crate::link::messages::{LinkKind, OfflineReason};
use crate::link::usb_device::WifiShare;
use crate::transport::{NotificationSink, Transport};

/// Event bits (`DSPI_WIFI_EVENT_*`).
pub(crate) const EVENT_DEVICES: u32 = 1;
pub(crate) const EVENT_STATUS: u32 = 2;
pub(crate) const EVENT_SELECTION: u32 = 4;
pub(crate) const EVENT_NOTICE: u32 = 8;
pub(crate) const EVENT_RADIO: u32 = 16;

pub(crate) const FAILED_OVER_NOTICE: &str = "USB disconnected. Continuing over Wi-Fi.";
pub(crate) const BACK_ON_USB_NOTICE: &str = "Back on USB.";
pub(crate) const FAILOVER_FAILED_MESSAGE: &str = "USB disconnected and the device did not answer over Wi-Fi.";
pub(crate) const WIFI_UNREACHABLE_MESSAGE: &str = "Could not reach the device over Wi-Fi.";
pub(crate) const WIFI_LOST_MESSAGE: &str = "Lost contact with the device over Wi-Fi.";
pub(crate) const WIRED_ONLY_HELP: &str = "Available over USB only.";
pub(crate) const FIRMWARE_OVER_USB_HELP: &str = "Connect the device over USB to install firmware.";
pub(crate) const WIRELESS_OVER_USB_HELP: &str = "Connect over USB to change these settings.";

/// The synthetic BULK_INVALIDATED a link swap delivers: the state is re-read.
pub(crate) const RESYNC_PACKET: [u8; 8] = [0x02, 0x03, 0, 0, 0, 0, 0, 0];

/// The core's device slot.
pub trait SlotHost: Send + Sync {
    /// Put `t` in the slot. `failover`: continue the previous connection
    /// (keep the state, deliver [`RESYNC_PACKET`]); otherwise a fresh device.
    fn attach(&self, t: Arc<WifiTransport>, serial: &str, failover: bool);
    /// The Wi-Fi link left the slot. `back_on_usb`: open this USB board,
    /// keeping the state, and deliver [`RESYNC_PACKET`].
    fn detach(&self, back_on_usb: Option<&str>);
    /// Where a new link's notifications go.
    fn sink(&self) -> Option<Arc<dyn NotificationSink>>;
    fn emit(&self, bits: u32);
}

#[derive(Debug, Clone)]
pub struct ControllerTuning {
    pub link: Tuning,
    pub failover_window: Duration,
    pub retry_every: Duration,
    pub retry_for: Duration,
    pub notice_for: Duration,
    pub tick: Duration,
    /// The UI thread: its requests over Wi-Fi wait a second at most.
    pub ui_thread: Option<std::thread::ThreadId>,
}

impl Default for ControllerTuning {
    fn default() -> Self {
        ControllerTuning {
            link: Tuning::default(),
            failover_window: Duration::from_secs(2),
            retry_every: Duration::from_secs(3),
            retry_for: Duration::from_secs(60),
            notice_for: Duration::from_secs(6),
            tick: Duration::from_millis(500),
            ui_thread: None,
        }
    }
}

struct ActiveLink {
    serial: String,
    t: Arc<WifiTransport>,
    via_failover: bool,
    offline_since: Option<Instant>,
}

struct Failover {
    serial: String,
    started: Instant,
    /// The first attempt missed the window: the device shows offline.
    offline: bool,
}

#[derive(Default)]
struct St {
    active: Option<ActiveLink>,
    connecting: Option<String>,
    failover: Option<Failover>,
    epoch: u64,
    /// Take Control asked for; consumed by the next connect to that serial.
    take_next: HashSet<String>,
    /// Devices another controller holds or took from us: never contacted
    /// until Take Control. Value: the holder's name, if known.
    held: HashMap<String, Option<String>>,
    /// Open-mode devices a person picked (zero-token paths).
    open_chosen: HashSet<String>,
    access: Option<AccessProblem>,
    /// The device `access` is about (Take Control's target).
    access_serial: Option<String>,
    notice: Option<(String, Instant)>,
    error: Option<String>,
    /// The USB board open last, and its connection generation.
    usb_open: Option<(String, u64)>,
    usb_devices: Vec<String>,
}

/// One Wi-Fi route, as the list and the C ABI show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub serial: String,
    pub name: Option<String>,
    pub host: String,
    pub port: u16,
    pub adopted: bool,
    pub open_mode: bool,
    /// Another controller holds it (name when known).
    pub held_by: Option<Option<String>>,
    pub active: bool,
    pub liveness: Liveness,
}

impl Route {
    pub fn to_json(&self) -> Value {
        let holder = self.held_by.clone().flatten();
        json!({
            "serial": self.serial,
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "adopted": self.adopted,
            "open_mode": self.open_mode,
            "in_use": self.held_by.is_some(),
            "in_use_by": holder,
            "in_use_text": self.held_by.as_ref().map(|h| wire::in_use_text(h.as_deref())),
            "take_control_help": self.held_by.as_ref().map(|h| wire::take_control_help(h.as_deref())),
            "active": self.active,
            "liveness": self.liveness.as_str(),
            "route_id": crate::link::client::composite::WIFI_ROUTE,
            "label": "via Wi-Fi",
        })
    }
}

pub struct Controller {
    host: Arc<dyn SlotHost>,
    records: RecordStore,
    tokens: Arc<dyn TokenBackend>,
    identity: Identity,
    tuning: ControllerTuning,
    discovery: Arc<Discovery>,
    state: Mutex<St>,
    stop: Arc<AtomicBool>,
    weak: Weak<Controller>,
    /// Held from a worker's last epoch check until its link is in the
    /// core's slot, so shutdown can wait for one already past the check.
    attach_gate: Mutex<()>,
    /// The connect, failover and ticker threads, joined at shutdown.
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// How long shutdown waits for a worker thread to end on its own.
const THREAD_JOIN_BOUND: Duration = Duration::from_secs(3);

/// Lower-case hex digits only, so `AA:BB:..` and `aabb..` compare equal.
fn mac_key(mac: &str) -> String {
    mac.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_lowercase()).collect()
}

/// Waits for `h` to end for at most `bound`; a thread still running is left
/// to finish on its own (it checks the epoch and touches nothing).
pub(crate) fn join_bounded(h: std::thread::JoinHandle<()>, bound: Duration) {
    if h.thread().id() == std::thread::current().id() {
        return;
    }
    let end = Instant::now() + bound;
    while !h.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    if h.is_finished() {
        let _ = h.join();
    }
}

impl Controller {
    pub fn new(host: Arc<dyn SlotHost>, records: RecordStore, tokens: Arc<dyn TokenBackend>, tuning: ControllerTuning) -> Arc<Controller> {
        let identity = Identity { client_id: records.client_id(), name: super::store::client_name() };
        let c = Arc::new_cyclic(|weak| Controller {
            host,
            records,
            tokens,
            identity,
            tuning,
            discovery: Discovery::new(),
            state: Mutex::new(St::default()),
            stop: Arc::new(AtomicBool::new(false)),
            weak: weak.clone(),
            attach_gate: Mutex::new(()),
            threads: Mutex::new(Vec::new()),
        });
        c.start_ticker();
        c
    }

    /// Starts a worker thread, kept for shutdown to join.
    fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) {
        let h = std::thread::Builder::new().name(name.into()).spawn(f).expect("spawn wifi worker");
        let mut threads = self.threads.lock().unwrap();
        threads.retain(|t| !t.is_finished());
        threads.push(h);
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn records(&self) -> &RecordStore {
        &self.records
    }

    pub fn tokens(&self) -> &Arc<dyn TokenBackend> {
        &self.tokens
    }

    pub fn discovery(&self) -> &Arc<Discovery> {
        &self.discovery
    }

    // ── Discovery ──

    /// Look for devices (DISCOVER rounds, unicast to known hosts, mDNS).
    pub fn start_discovery(&self, tuning: DiscoveryTuning, mdns: Option<Box<dyn DnsSdSource>>) {
        self.refresh_known_hosts();
        let weak = self.weak.clone();
        self.discovery.start(
            tuning,
            mdns,
            Arc::new(move || {
                if let Some(c) = weak.upgrade() {
                    c.discovery_changed();
                }
            }),
        );
    }

    pub fn stop_discovery(&self) {
        self.discovery.stop();
    }

    fn refresh_known_hosts(&self) {
        let hosts = self
            .records
            .all()
            .unwrap_or_default()
            .iter()
            .filter_map(|r| Some(SocketAddrV4::new(r.last_host.as_ref()?.parse::<Ipv4Addr>().ok()?, r.port)))
            .collect();
        self.discovery.set_known_hosts(hosts);
    }

    fn discovery_changed(&self) {
        // A device seen at a new address: the record follows.
        let records = self.records.all().unwrap_or_default();
        for (serial, f) in self.sightings(&records) {
            if let Some(r) = records.iter().find(|r| r.serial.eq_ignore_ascii_case(&serial)) {
                if r.last_host.as_deref() != Some(f.advert.host.as_str()) || r.port != f.advert.port {
                    let _ = self.records.touch_host(&serial, &f.advert.host, f.advert.port);
                }
            }
        }
        self.host.emit(EVENT_DEVICES);
    }

    /// What discovery sees, by serial. A reply without a serial is matched
    /// by the MAC recorded at adoption (macOS `WiFiFailover.update`); a
    /// device seen both ways counts once, by its own serial first.
    fn sightings(&self, records: &[WifiRecord]) -> Vec<(String, Found)> {
        let mut out: Vec<(String, Found)> = Vec::new();
        let mut by_mac = Vec::new();
        for f in self.discovery.devices() {
            match &f.advert.serial {
                Some(s) => out.push((s.clone(), f)),
                None => by_mac.push(f),
            }
        }
        for f in by_mac {
            let Some(mac) = f.advert.mac.as_deref().map(mac_key).filter(|m| !m.is_empty()) else { continue };
            let Some(r) = records.iter().find(|r| r.mac.as_deref().map(mac_key).as_deref() == Some(mac.as_str())) else { continue };
            if !out.iter().any(|(s, _)| s.eq_ignore_ascii_case(&r.serial)) {
                out.push((r.serial.clone(), f));
            }
        }
        out
    }

    /// Discovery's latest sighting of `serial`.
    fn sighting(&self, serial: &str) -> Option<Found> {
        let records = self.records.all().unwrap_or_default();
        self.sightings(&records).into_iter().find(|(s, _)| s.eq_ignore_ascii_case(serial)).map(|(_, f)| f)
    }

    // ── Routes ──

    fn path_for(&self, serial: &str) -> Option<(String, u16, Vec<u8>)> {
        let found = self.sighting(serial);
        let record = self.records.get(serial);
        let token = self.tokens.get(serial).ok().flatten();
        let (host, port) = match (&found, &record) {
            (Some(f), _) => (f.advert.host.clone(), f.advert.port),
            (None, Some(r)) => (r.last_host.clone()?, r.port),
            _ => return None,
        };
        match token {
            Some(t) => Some((host, port, t.to_vec())),
            None if found.as_ref().is_some_and(|f| f.advert.control.as_ref().is_some_and(|c| c.open_mode)) => Some((host, port, Vec::new())),
            None => None,
        }
    }

    fn holder_of(&self, f: &Found) -> Option<Option<String>> {
        let h = f.advert.control.as_ref()?.holder.as_ref()?;
        // Our own claim is not "in use".
        if h.client_id == self.identity.client_id {
            return None;
        }
        Some(Some(h.name.clone()).filter(|n| !n.is_empty()))
    }

    /// Every device this computer may drive over Wi-Fi.
    pub fn routes(&self) -> Vec<Route> {
        // The records file and the keyring are read before the state is
        // locked: a slow Secret Service must not hold up the link threads.
        let records = self.records.all().unwrap_or_default();
        let seen: Vec<(String, Found, Option<WifiRecord>, bool)> = self
            .sightings(&records)
            .into_iter()
            .map(|(serial, f)| {
                let record = records.iter().find(|r| r.serial.eq_ignore_ascii_case(&serial)).cloned();
                let adopted = record.is_some() && matches!(self.tokens.get(&serial), Ok(Some(_)));
                (serial, f, record, adopted)
            })
            .collect();
        let st = self.state.lock().unwrap();
        let mut out: Vec<Route> = Vec::new();
        for (serial, f, record, adopted) in seen {
            let open = f.advert.control.as_ref().is_some_and(|c| c.open_mode);
            if !adopted && !open {
                continue;
            }
            let active = st.active.as_ref().is_some_and(|a| a.serial == serial);
            // The device the core is on: its own link is the freshest view
            // (held by us, or refused). Any other: DISCOVER is the live view
            // (macOS `WiFiFailover.publishReachable`), so a refusal recorded
            // earlier no longer stands once DISCOVER shows the device free;
            // without a DISCOVER view the recorded refusal stands.
            let held = if active {
                st.access
                    .as_ref()
                    .filter(|p| p.is_held_elsewhere() && st.access_serial.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&serial)))
                    .map(|p| p.holder.clone())
            } else if f.advert.control.is_some() {
                self.holder_of(&f)
            } else {
                st.held.get(&serial).cloned()
            };
            out.push(Route {
                name: f.advert.name.clone().or(record.and_then(|r| r.name)),
                host: f.advert.host.clone(),
                port: f.advert.port,
                adopted,
                open_mode: open,
                held_by: held,
                active,
                liveness: if active { st.active.as_ref().unwrap().t.snapshot().liveness } else { Liveness::Idle },
                serial,
            });
        }
        // The device the core is on stays listed while discovery misses it.
        if let Some(a) = &st.active {
            if !out.iter().any(|r| r.serial == a.serial) {
                let info = a.t.info();
                out.push(Route {
                    serial: a.serial.clone(),
                    name: Some(info.name.clone()).filter(|n| !n.is_empty()),
                    host: info.host.clone(),
                    port: info.port,
                    adopted: true,
                    open_mode: false,
                    held_by: st.held.get(&a.serial).cloned(),
                    active: true,
                    liveness: a.t.snapshot().liveness,
                });
            }
        }
        out.sort_by(|a, b| a.serial.cmp(&b.serial));
        out
    }

    pub fn routes_json(&self) -> Value {
        Value::Array(self.routes().iter().map(Route::to_json).collect())
    }

    // ── Selecting ──

    pub fn active_serial(&self) -> Option<String> {
        self.state.lock().unwrap().active.as_ref().map(|a| a.serial.clone())
    }

    pub fn active_transport(&self) -> Option<Arc<WifiTransport>> {
        self.state.lock().unwrap().active.as_ref().map(|a| Arc::clone(&a.t))
    }

    pub fn is_busy(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.connecting.is_some() || s.failover.is_some()
    }

    /// A person picked the Wi-Fi route of `serial`. False when there is no
    /// path to it. A device held elsewhere answers with its access problem
    /// (no datagram is sent) until Take Control.
    pub fn select(&self, serial: &str) -> bool {
        let take = {
            let mut s = self.state.lock().unwrap();
            // Already on it and in control: nothing to do (macOS
            // `LinkHub.connectPicked`).
            if s.connecting.is_none()
                && s.access.is_none()
                && s.active.as_ref().is_some_and(|a| a.serial.eq_ignore_ascii_case(serial) && a.t.snapshot().liveness != Liveness::Offline)
            {
                return true;
            }
            let take = s.take_next.contains(serial);
            // A pick clears the earlier refusal; DISCOVER decides afresh.
            if !take {
                s.held.remove(serial);
            }
            take
        };
        if self.path_for(serial).is_none() {
            return false;
        }
        // Held by another controller as DISCOVER sees it now: answered here,
        // nothing sent, until Take Control.
        if let Some(holder) = self.sighting(serial).filter(|_| !take).and_then(|f| self.holder_of(&f)) {
            let mut s = self.state.lock().unwrap();
            s.held.insert(serial.to_string(), holder.clone());
            s.access = Some(AccessProblem::in_use(holder));
            s.access_serial = Some(serial.to_string());
            s.error = s.access.as_ref().map(|a| a.user_message());
            drop(s);
            self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            return true;
        }
        let epoch = {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.failover = None;
            s.connecting = Some(serial.to_string());
            s.error = None;
            s.access = None;
            s.epoch
        };
        self.drop_active(None);
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
        let me = self.weak.upgrade().expect("controller alive");
        let serial = serial.to_string();
        self.spawn("wifi connect", move || me.connect_worker(&serial, epoch));
        true
    }

    /// Take Control: displace the holder. Works while a connect is under
    /// way too (Windows bug 4): the connect, or a retry of it, takes.
    pub fn take_control(&self, serial: &str) -> bool {
        let (active, connecting) = {
            let mut s = self.state.lock().unwrap();
            s.held.remove(serial);
            s.take_next.insert(serial.to_string());
            let active = s.active.as_ref().filter(|a| a.serial == serial).map(|a| Arc::clone(&a.t));
            (active, s.connecting.as_deref() == Some(serial))
        };
        if let Some(t) = active {
            self.state.lock().unwrap().take_next.remove(serial);
            t.take_control();
            self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            return true;
        }
        if connecting {
            return true;
        }
        self.select(serial)
    }

    fn connect_options(&self, host: &str, port: u16, token: Vec<u8>, serial: &str, take: bool, generation: Option<u64>) -> ConnectOptions {
        let mut o = ConnectOptions::new(host, port);
        o.serial = Some(serial.to_string());
        o.token = token;
        o.identity = Some(self.identity.clone());
        o.take = take;
        o.tuning = self.tuning.link.clone();
        o.generation = generation;
        o.ui_thread = self.tuning.ui_thread;
        o.sink = self.host.sink();
        let weak = self.weak.clone();
        o.events = Some(Arc::new(move |serial: &str, ev: WifiEvent| {
            if let Some(c) = weak.upgrade() {
                c.link_event(serial, ev);
            }
        }));
        o
    }

    fn try_connect(&self, serial: &str, generation: Option<u64>) -> Result<Arc<WifiTransport>, ConnectError> {
        let Some((host, port, token)) = self.path_for(serial) else { return Err(ConnectError::NoAnswer) };
        let take = self.state.lock().unwrap().take_next.remove(serial);
        let r = WifiTransport::connect(self.connect_options(&host, port, token.clone(), serial, take, generation));
        // Take Control pressed while this connect ran without it.
        let take_now = self.state.lock().unwrap().take_next.remove(serial);
        match r {
            Ok(t) => {
                if take_now {
                    t.take_control();
                }
                Ok(t)
            }
            Err(ConnectError::Access(_)) if take_now => WifiTransport::connect(self.connect_options(&host, port, token, serial, true, generation)),
            Err(e) => Err(e),
        }
    }

    fn connect_worker(&self, serial: &str, epoch: u64) {
        let r = self.try_connect(serial, None);
        let gate = self.attach_gate.lock().unwrap();
        let mut s = self.state.lock().unwrap();
        if s.epoch != epoch || self.stop.load(Ordering::SeqCst) {
            drop(s);
            drop(gate);
            if let Ok(t) = r {
                t.close();
            }
            return;
        }
        s.connecting = None;
        match r {
            Ok(t) => {
                s.active = Some(ActiveLink { serial: serial.to_string(), t: Arc::clone(&t), via_failover: false, offline_since: None });
                s.held.remove(serial);
                drop(s);
                self.host.attach(Arc::clone(&t), serial, false);
                drop(gate);
                if t.info().port != 0 {
                    let _ = self.records.touch_host(serial, &t.info().host, t.info().port);
                }
                self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
            }
            Err(e) => {
                if let ConnectError::Access(p) = &e {
                    if p.is_held_elsewhere() {
                        s.held.insert(serial.to_string(), p.holder.clone());
                    }
                    s.access = Some(p.clone());
                    s.access_serial = Some(serial.to_string());
                }
                s.error = Some(match e {
                    ConnectError::NoAnswer => WIFI_UNREACHABLE_MESSAGE.into(),
                    e => e.message(),
                });
                drop(s);
                drop(gate);
                self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            }
        }
    }

    fn drop_active(&self, back_on_usb: Option<&str>) -> bool {
        let a = self.state.lock().unwrap().active.take();
        let Some(a) = a else { return false };
        a.t.set_sink(None);
        a.t.close();
        self.host.detach(back_on_usb);
        true
    }

    /// Another device or route took the core's slot: say BYE, stop any
    /// failover, and forget the notice of one.
    pub fn release(&self) {
        {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.failover = None;
            s.connecting = None;
            s.error = None;
            s.access = None;
        }
        let a = self.state.lock().unwrap().active.take();
        if let Some(a) = a {
            a.t.set_sink(None);
            a.t.close();
        }
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
    }

    /// Leave the Wi-Fi device (the core's slot is emptied).
    pub fn disconnect(&self) {
        self.release();
        self.host.detach(None);
        self.host.emit(EVENT_SELECTION);
    }

    // ── Link events ──

    fn link_event(&self, serial: &str, ev: WifiEvent) {
        let mut s = self.state.lock().unwrap();
        let is_active = s.active.as_ref().is_some_and(|a| a.serial.eq_ignore_ascii_case(serial));
        if !is_active {
            return;
        }
        match ev {
            WifiEvent::Liveness(l) => {
                let a = s.active.as_mut().unwrap();
                match l {
                    Liveness::Offline if a.offline_since.is_none() => a.offline_since = Some(Instant::now()),
                    Liveness::Online => a.offline_since = None,
                    _ => {}
                }
                if l == Liveness::Offline && s.access.is_none() {
                    s.error = Some(WIFI_LOST_MESSAGE.into());
                } else if l == Liveness::Online && s.error.as_deref() == Some(WIFI_LOST_MESSAGE) {
                    s.error = None;
                }
            }
            WifiEvent::Access(p) => {
                if let Some(p) = &p {
                    if p.is_held_elsewhere() {
                        // Displaced: never reclaimed automatically.
                        s.held.insert(serial.to_string(), p.holder.clone());
                    }
                    s.error = Some(p.user_message());
                } else if s.access.is_some() {
                    s.error = None;
                }
                s.access = p;
                s.access_serial = Some(serial.to_string());
            }
        }
        drop(s);
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
    }

    // ── USB and failover ──

    /// The USB side as the core sees it, after every hotplug change and USB
    /// select. `open`: the open USB board and its connection generation.
    pub fn usb_changed(&self, devices: Vec<String>, open: Option<(String, u64)>) {
        let (lost, back) = {
            let mut s = self.state.lock().unwrap();
            let before = std::mem::replace(&mut s.usb_devices, devices.clone());
            let prev_open = s.usb_open.clone();
            if open.is_some() {
                s.usb_open = open.clone();
            }
            // The open board left USB while the core was on it.
            let lost = match (&prev_open, &open) {
                (Some((serial, gen)), None) if !devices.contains(serial) && before.contains(serial) && s.active.is_none() => {
                    s.usb_open = None;
                    Some((serial.clone(), *gen))
                }
                _ => None,
            };
            // A board the core is on over Wi-Fi (or failing over to) is back on USB.
            let wifi_serial = s.active.as_ref().map(|a| a.serial.clone()).or(s.failover.as_ref().map(|f| f.serial.clone()));
            let back = wifi_serial.filter(|w| devices.contains(w) && !before.contains(w) && open.is_none());
            (lost, back)
        };
        if let Some(serial) = back {
            self.back_on_usb(&serial);
        } else if let Some((serial, gen)) = lost {
            self.start_failover(&serial, gen);
        }
    }

    fn set_notice(&self, text: &str) {
        self.state.lock().unwrap().notice = Some((text.to_string(), Instant::now()));
        self.host.emit(EVENT_NOTICE);
    }

    fn back_on_usb(&self, serial: &str) {
        {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.failover = None;
            s.connecting = None;
            s.error = None;
            s.access = None;
        }
        // BYE over Wi-Fi, then the core reopens the USB board.
        if !self.drop_active(Some(serial)) {
            self.host.detach(Some(serial));
        }
        self.set_notice(BACK_ON_USB_NOTICE);
        self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
    }

    fn start_failover(&self, serial: &str, generation: u64) {
        if self.path_for(serial).is_none() {
            return;
        }
        // Held by another controller (as recorded, or as DISCOVER sees it
        // now): show it, and never contact it (macOS `LinkHub.usbDetached`).
        let holder = self.state.lock().unwrap().held.get(serial).cloned().or_else(|| self.sighting(serial).and_then(|f| self.holder_of(&f)));
        if let Some(holder) = holder {
            let mut s = self.state.lock().unwrap();
            s.held.insert(serial.to_string(), holder.clone());
            s.access = Some(AccessProblem::in_use(holder));
            s.access_serial = Some(serial.to_string());
            s.error = s.access.as_ref().map(|a| a.user_message());
            drop(s);
            self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            return;
        }
        let epoch = {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.failover = Some(Failover { serial: serial.to_string(), started: Instant::now(), offline: false });
            s.epoch
        };
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
        let me = self.weak.upgrade().expect("controller alive");
        let serial = serial.to_string();
        self.spawn("wifi failover", move || me.failover_worker(&serial, generation, epoch));
    }

    fn failover_worker(&self, serial: &str, generation: u64, epoch: u64) {
        let started = Instant::now();
        loop {
            let attempt = Instant::now();
            let r = self.try_connect(serial, Some(generation));
            let gate = self.attach_gate.lock().unwrap();
            let mut s = self.state.lock().unwrap();
            if s.epoch != epoch || self.stop.load(Ordering::SeqCst) {
                drop(s);
                drop(gate);
                if let Ok(t) = r {
                    t.close();
                }
                return;
            }
            match r {
                Ok(t) => {
                    s.failover = None;
                    s.error = None;
                    s.active = Some(ActiveLink { serial: serial.to_string(), t: Arc::clone(&t), via_failover: true, offline_since: None });
                    s.notice = Some((FAILED_OVER_NOTICE.to_string(), Instant::now()));
                    drop(s);
                    self.host.attach(t, serial, true);
                    drop(gate);
                    self.host.emit(EVENT_NOTICE);
                    self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
                    return;
                }
                Err(ConnectError::Access(p)) => {
                    // Refused (held elsewhere, token): retrying changes nothing.
                    if p.is_held_elsewhere() {
                        s.held.insert(serial.to_string(), p.holder.clone());
                    }
                    s.failover = None;
                    s.error = Some(p.user_message());
                    s.access = Some(p);
                    s.access_serial = Some(serial.to_string());
                    drop(s);
                    drop(gate);
                    self.host.emit(EVENT_STATUS | EVENT_DEVICES);
                    return;
                }
                Err(_) => {
                    if started.elapsed() + self.tuning.retry_every > self.tuning.retry_for {
                        s.failover = None;
                        s.error = Some(FAILOVER_FAILED_MESSAGE.into());
                        drop(s);
                        drop(gate);
                        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
                        return;
                    }
                    let newly_offline = s.failover.as_mut().map(|f| !std::mem::replace(&mut f.offline, true)).unwrap_or(false);
                    drop(s);
                    drop(gate);
                    if newly_offline {
                        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
                    }
                }
            }
            // Retry every `retry_every` from the start of the last attempt.
            let next = attempt + self.tuning.retry_every;
            while Instant::now() < next {
                if self.state.lock().unwrap().epoch != epoch || self.stop.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20).min(self.tuning.retry_every));
            }
        }
    }

    // ── Status ──

    pub fn notice(&self) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.notice.as_ref().filter(|(_, at)| at.elapsed() < self.tuning.notice_for).map(|(t, _)| t.clone())
    }

    /// `DeviceLinkStatus` for the device the core is on over Wi-Fi (or
    /// failing over to).
    pub fn status_json(&self) -> Value {
        let notice = self.notice();
        let keyring_locked = self.tokens.is_locked();
        let s = self.state.lock().unwrap();
        let active = s.active.as_ref();
        let snap = active.map(|a| a.t.snapshot());
        let failover = s.failover.as_ref();
        let liveness = match (&snap, failover) {
            (Some(sn), _) => sn.liveness,
            (None, Some(f)) if f.offline => Liveness::Offline,
            _ => Liveness::Idle,
        };
        let on_wifi = active.is_some() || failover.is_some();
        let conflict = s.access.as_ref().filter(|p| p.is_held_elsewhere());
        json!({
            "link": if on_wifi { "wifi" } else { "usb" },
            "serial": active.map(|a| a.serial.clone()).or(failover.map(|f| f.serial.clone())),
            "liveness": liveness.as_str(),
            "holding": snap.as_ref().map(|s| s.holding),
            "connecting": s.connecting,
            "failing_over": failover.map(|f| f.serial.clone()),
            "failover_since_ms": failover.map(|f| f.started.elapsed().as_millis() as u64),
            "via_failover": active.map(|a| a.via_failover),
            "wifi_host": active.map(|a| format!("{}:{}", a.t.info().host, a.t.info().port)),
            "access_problem": s.access.as_ref().map(|p| p.code()),
            "access_message": s.access.as_ref().map(|p| p.user_message()),
            "conflict": conflict.map(|p| json!({
                "serial": s.access_serial,
                "holder": p.holder_name(),
                "take_control_help": wire::take_control_help(p.holder_name()),
            })),
            "notice": notice,
            "error": s.error,
            "available": active.is_some() && s.access.is_none() && liveness != Liveness::Offline,
            "telemetry_live": active.map(|a| a.t.telemetry_live()),
            "firmware_install_available": !on_wifi,
            "firmware_install_help": on_wifi.then_some(FIRMWARE_OVER_USB_HELP),
            "wired_only_help": WIRED_ONLY_HELP,
            "wireless_help": on_wifi.then_some(WIRELESS_OVER_USB_HELP),
            // Adopted devices are hidden while their tokens cannot be read.
            "token_store_locked": keyring_locked,
            "token_store_message": keyring_locked.then_some(super::store::KEYRING_LOCKED_MESSAGE),
        })
    }

    // ── Ticker: notice expiry, the offline grace, address changes ──

    fn start_ticker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let stop = Arc::clone(&self.stop);
        let tick = self.tuning.tick;
        self.spawn("wifi controller", move || {
                let mut notice_shown = false;
                let mut last_retry = Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(tick);
                    let Some(c) = weak.upgrade() else { return };
                    // The notice ending is one event, not a repaint per tick.
                    let shown = c.notice().is_some();
                    if notice_shown && !shown {
                        c.host.emit(EVENT_NOTICE);
                    }
                    notice_shown = shown;
                    if last_retry.elapsed() >= c.tuning.retry_every {
                        last_retry = Instant::now();
                        c.offline_check();
                    }
                }
            });
    }

    /// An active link offline: follow the device to a new address, and drop
    /// it after the offline grace (Windows bug 7: the retry).
    fn offline_check(&self) {
        let (serial, since, host, port, generation) = {
            let s = self.state.lock().unwrap();
            let Some(a) = s.active.as_ref() else { return };
            let Some(since) = a.offline_since else { return };
            if s.access.is_some() {
                return;
            }
            (a.serial.clone(), since, a.t.info().host.clone(), a.t.info().port, crate::transport::Transport::generation(&*a.t))
        };
        if since.elapsed() >= self.tuning.retry_for {
            let mut s = self.state.lock().unwrap();
            s.error = Some(WIFI_LOST_MESSAGE.into());
            drop(s);
            self.drop_active(None);
            self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
            return;
        }
        let Some((h, p, _)) = self.path_for(&serial) else { return };
        if h == host && p == port {
            return;
        }
        // Seen at a new address: continue there with the same generation.
        if let Ok(t) = self.try_connect(&serial, Some(generation)) {
            let gate = self.attach_gate.lock().unwrap();
            let old = {
                let mut s = self.state.lock().unwrap();
                match s.active.as_mut() {
                    Some(a) if a.serial == serial && !self.stop.load(Ordering::SeqCst) => {
                        let old = std::mem::replace(&mut a.t, Arc::clone(&t));
                        a.offline_since = None;
                        s.error = None;
                        Some(old)
                    }
                    _ => None,
                }
            };
            match old {
                Some(old) => {
                    old.set_sink(None);
                    old.close();
                    self.host.attach(t, &serial, true);
                    drop(gate);
                    self.host.emit(EVENT_STATUS | EVENT_DEVICES);
                }
                None => {
                    drop(gate);
                    t.close();
                }
            }
        }
    }

    /// Stops everything; returns once no worker can touch the core's slot
    /// (one still connecting is waited for a few seconds at most, and then
    /// only closes what it opened).
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.discovery.stop();
        let a = {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.failover = None;
            s.connecting = None;
            s.active.take()
        };
        // A worker past its epoch check is putting its link in the slot:
        // wait for it; any later one sees the epoch and stops.
        drop(self.attach_gate.lock().unwrap());
        let a = a.or_else(|| self.state.lock().unwrap().active.take());
        if let Some(a) = a {
            a.t.set_sink(None);
            a.t.close();
        }
        let threads = std::mem::take(&mut *self.threads.lock().unwrap());
        for t in threads {
            join_bounded(t, THREAD_JOIN_BOUND);
        }
    }

    /// The Wi-Fi side as the hub shares it: the device the core is on while
    /// this Console holds its control (`in_slot`, the transport the core
    /// has), a failover in its window, or a device another controller took
    /// or holds (macOS `LinkHub` keeps the Wi-Fi device attached only while
    /// its path is live and unrefused: `bindWiFi`, `dropWiFi`).
    pub fn share_state(&self, in_slot: Option<&Arc<WifiTransport>>) -> WifiShare {
        let s = self.state.lock().unwrap();
        let held = |serial: &str| {
            s.access
                .as_ref()
                .filter(|p| p.is_held_elsewhere() && s.access_serial.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(serial)))
                .map(|p| OfflineNote {
                    reason: if p.kind == wire::AccessKind::ControlTaken { OfflineReason::Taken } else { OfflineReason::InUse },
                    holder: p.holder.clone(),
                })
        };
        if let Some(a) = &s.active {
            if let Some(note) = held(&a.serial) {
                return WifiShare::LetGo { serial: a.serial.clone(), note };
            }
            let in_core = in_slot.is_some_and(|t| Arc::ptr_eq(t, &a.t));
            if !in_core || s.access.is_some() || a.t.snapshot().liveness == Liveness::Offline {
                return WifiShare::Idle;
            }
            return WifiShare::Driving { transport: Arc::clone(&a.t) as Arc<dyn Transport>, serial: a.serial.clone() };
        }
        if let Some(f) = &s.failover {
            // Missed the window: the device is offline until a retry lands.
            return if f.offline { WifiShare::Idle } else { WifiShare::FailingOver { serial: f.serial.clone() } };
        }
        match s.access_serial.as_deref().and_then(|serial| held(serial).map(|n| (serial, n))) {
            Some((serial, note)) => WifiShare::LetGo { serial: serial.to_string(), note },
            None => WifiShare::Idle,
        }
    }

    /// A record for an open-mode device a person chose (no token).
    pub fn remember_open(&self, serial: &str) {
        self.state.lock().unwrap().open_chosen.insert(serial.to_string());
    }

    pub fn record(&self, serial: &str) -> Option<WifiRecord> {
        self.records.get(serial)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The composite's view of the Wi-Fi routes.
pub struct CompositeRoutes(pub Weak<Controller>);

impl WifiRoutes for CompositeRoutes {
    fn entries(&self) -> Vec<DeviceEntry> {
        let Some(c) = self.0.upgrade() else { return Vec::new() };
        c.routes()
            .into_iter()
            .map(|r| DeviceEntry {
                serial: r.serial.clone(),
                hub: None,
                remote_name: r.name.clone(),
                link: Some(LinkKind::Wifi),
                // Held elsewhere: ranked behind every hub (Windows bug 10).
                reason: r.held_by.as_ref().map(|h| wire::in_use_text(h.as_deref())),
                online: !r.active || r.liveness != Liveness::Offline,
                routes: vec![],
            })
            .collect()
    }

    fn busy(&self) -> bool {
        self.0.upgrade().is_some_and(|c| c.is_busy())
    }

    fn active_serial(&self) -> Option<String> {
        self.0.upgrade().and_then(|c| c.active_serial())
    }

    fn select(&self, serial: &str) -> bool {
        self.0.upgrade().is_some_and(|c| c.select(serial))
    }

    fn release(&self) {
        if let Some(c) = self.0.upgrade() {
            c.release();
        }
    }
}

#[cfg(all(test, not(dspi_no_fake_wire)))]
mod tests {
    use super::*;
    use crate::transport::Transport;
    use crate::wifi::fake::{FakeDevice, Model};
    use crate::wifi::store::MemoryTokens;
    use crate::wifi::wire::{Advert, AdvertSource, ControlAdvert};

    const SN: &str = "AAAA000000000001";
    const TOKEN: [u8; 8] = [7, 1, 2, 3, 4, 5, 6, 8];

    #[derive(Default)]
    struct Host {
        log: Mutex<Vec<String>>,
        packets: Arc<Packets>,
    }

    #[derive(Default)]
    struct Packets(Mutex<Vec<Vec<u8>>>);
    impl NotificationSink for Packets {
        fn deliver(&self, p: &[u8], _o: crate::transport::SessionId) {
            self.0.lock().unwrap().push(p.to_vec());
        }
        fn record(&self, _p: &[u8]) {}
    }

    impl SlotHost for Host {
        fn attach(&self, t: Arc<WifiTransport>, serial: &str, failover: bool) {
            self.log.lock().unwrap().push(format!("attach {serial} failover={failover} gen={}", t.generation()));
        }
        fn detach(&self, back: Option<&str>) {
            self.log.lock().unwrap().push(format!("detach {}", back.unwrap_or("-")));
        }
        fn sink(&self) -> Option<Arc<dyn NotificationSink>> {
            Some(Arc::clone(&self.packets) as Arc<dyn NotificationSink>)
        }
        fn emit(&self, _bits: u32) {}
    }

    impl Host {
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    struct Rig {
        open: bool,
        dev: FakeDevice,
        host: Arc<Host>,
        c: Arc<Controller>,
        dir: std::path::PathBuf,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.c.shutdown();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fast() -> ControllerTuning {
        let ms = Duration::from_millis;
        ControllerTuning {
            link: Tuning { resend: vec![ms(30), ms(60), ms(120)], ..Tuning::default() },
            failover_window: ms(400),
            retry_every: ms(150),
            retry_for: ms(3000),
            notice_for: ms(1500),
            tick: ms(20),
            ui_thread: None,
        }
    }

    fn rig_with(token: Option<[u8; 8]>, adopt: bool) -> Rig {
        let dev = FakeDevice::start(Model::new(SN), token);
        let dir = std::env::temp_dir().join(format!("dspi-wifi-ctl-{}-{:x}", std::process::id(), u64::from_le_bytes(crate::wifi::store::new_token())));
        let records = RecordStore::in_dir(&dir);
        let tokens = Arc::new(MemoryTokens::default());
        if adopt {
            tokens.set(SN, &TOKEN).unwrap();
            records
                .put(WifiRecord {
                    serial: SN.into(),
                    mac: None,
                    name: Some("Kitchen".into()),
                    port: dev.port(),
                    last_host: Some("127.0.0.1".into()),
                    token_set_here: true,
                    open_mode: false,
                    adopted_at: 1,
                })
                .unwrap();
        }
        let host = Arc::new(Host::default());
        let c = Controller::new(Arc::clone(&host) as Arc<dyn SlotHost>, records, tokens, fast());
        let r = Rig { open: token.is_none(), dev, host, c, dir };
        r.see(None);
        r
    }

    fn rig() -> Rig {
        rig_with(Some(TOKEN), true)
    }

    impl Rig {
        /// A DISCOVER sighting of the fake (holder as given).
        fn see(&self, holder: Option<wire::Holder>) {
            let open = self.open;
            self.c.discovery().inject(Advert {
                source: AdvertSource::Discover,
                serial: Some(SN.into()),
                mac: None,
                host: "127.0.0.1".into(),
                port: self.dev.port(),
                platform: None,
                firmware: None,
                vendor_major: None,
                wire_version: None,
                name: Some("Kitchen".into()),
                token_provisioned: Some(!open),
                instance: None,
                control: Some(ControlAdvert { open_mode: open, holder }),
            });
        }
        fn wait(&self, what: &str, f: impl Fn(&Rig) -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !f(self) {
                assert!(Instant::now() < end, "timed out waiting for {what}; log {:?}", self.host.log());
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Another console holding the fake, through a raw link.
    fn other_console(dev: &FakeDevice, take: bool) -> Arc<crate::wifi::link::UdpLink> {
        let id = Identity { client_id: [9; 8], name: "Studio Mac".into() };
        let l = crate::wifi::link::UdpLink::open_with(
            "127.0.0.1",
            dev.port(),
            &TOKEN,
            Some(id),
            Tuning::default(),
            Arc::new(|_| {}),
            Arc::new(crate::wifi::clock::SystemClock::new()),
        )
        .unwrap();
        if take {
            l.take_control();
        }
        let _ = l.round_trip(crate::wifi::engine::Submit::get(crate::registry::vc::SYS::PROTOCOL_INFO.id, 0, 16, crate::wifi::engine::Delivery::Reliable));
        l
    }

    #[test]
    fn routes_list_adopted_and_open_devices_only() {
        let r = rig();
        let routes = r.c.routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].name.as_deref(), Some("Kitchen"));
        assert!(routes[0].adopted && routes[0].held_by.is_none());
        let stranger = rig_with(Some(TOKEN), false);
        assert!(stranger.c.routes().is_empty(), "provisioned elsewhere, no token here");
        let open = rig_with(None, false);
        assert!(open.c.routes()[0].open_mode);
    }

    #[test]
    fn selecting_connects_and_attaches() {
        let r = rig();
        assert!(r.c.select(SN));
        r.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        assert_eq!(r.host.log().len(), 1, "{:?}", r.host.log());
        assert!(r.host.log()[0].starts_with("attach AAAA000000000001 failover=false"));
        assert_eq!(r.c.status_json()["link"], "wifi");
        assert_eq!(r.c.status_json()["firmware_install_available"], false);
        assert!(r.dev.holder().is_some());
        // Open mode: a zero-token path.
        let o = rig_with(None, false);
        assert!(o.c.select(SN));
        o.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
    }

    #[test]
    fn a_device_held_elsewhere_is_listed_in_use_and_never_contacted() {
        let r = rig();
        let _other = other_console(&r.dev, false);
        r.see(Some(wire::Holder { client_id: [9; 8], name: "Studio Mac".into() }));
        assert_eq!(r.c.routes()[0].held_by, Some(Some("Studio Mac".into())));
        assert!(r.c.select(SN));
        r.wait("refusal", |r| r.c.status_json()["access_problem"] == "in_use");
        assert!(r.c.active_serial().is_none());
        r.dev.clear_received();
        // Picked again: answered here, nothing sent.
        assert!(r.c.select(SN));
        std::thread::sleep(Duration::from_millis(100));
        assert!(r.dev.received().is_empty(), "a held device is not contacted");
        // Take Control displaces the other console.
        assert!(r.c.take_control(SN));
        r.wait("taken", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        assert_eq!(r.dev.holder().map(|h| h.2), Some(r.c.identity().name.clone()));
    }

    /// Our own claim in DISCOVER is not "in use".
    #[test]
    fn our_own_claim_is_not_in_use() {
        let r = rig();
        r.see(Some(wire::Holder { client_id: r.c.identity().client_id, name: "me".into() }));
        assert!(r.c.routes()[0].held_by.is_none());
    }

    #[test]
    fn a_displaced_console_never_reclaims() {
        let r = rig();
        r.c.select(SN);
        r.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        let _other = other_console(&r.dev, true);
        r.wait("taken", |r| r.c.status_json()["access_problem"] == "control_taken");
        assert_eq!(r.c.routes()[0].held_by, Some(Some("Studio Mac".into())));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(r.dev.holder().map(|h| h.2), Some("Studio Mac".into()), "not reclaimed");
    }

    /// Windows bug 4: Take Control pressed during a connect was lost.
    #[test]
    fn regression_bug04_take_during_connect() {
        let r = rig();
        let _other = other_console(&r.dev, false);
        r.dev.faults().delay_min = Duration::from_millis(40);
        r.dev.faults().delay_max = Duration::from_millis(40);
        assert!(r.c.select(SN));
        assert!(r.c.take_control(SN), "while connecting");
        r.wait("taken", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        assert_eq!(r.dev.holder().map(|h| h.2), Some(r.c.identity().name.clone()));
    }

    #[test]
    fn failover_continues_the_usb_generation_and_back_on_usb_returns() {
        let r = rig();
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 4242)));
        r.c.usb_changed(vec![], None);
        r.wait("failover", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        assert_eq!(r.host.log(), ["attach AAAA000000000001 failover=true gen=4242"]);
        assert_eq!(r.c.notice().as_deref(), Some(FAILED_OVER_NOTICE));
        assert_eq!(r.c.status_json()["via_failover"], true);
        r.c.usb_changed(vec![SN.into()], None);
        assert!(r.c.active_serial().is_none());
        assert_eq!(r.host.log()[1], "detach AAAA000000000001");
        assert_eq!(r.c.notice().as_deref(), Some(BACK_ON_USB_NOTICE));
        r.wait("BYE", |r| r.dev.holder().is_none());
        // The notice ends on its own.
        r.wait("notice gone", |r| r.c.notice().is_none());
    }

    #[test]
    fn no_failover_without_a_path_or_for_a_board_that_was_not_open() {
        let r = rig_with(Some(TOKEN), false);
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 1)));
        r.c.usb_changed(vec![], None);
        assert!(!r.c.is_busy());
        let r = rig();
        r.c.usb_changed(vec![SN.into()], None);
        r.c.usb_changed(vec![], None);
        assert!(!r.c.is_busy(), "nothing was open");
    }

    /// Windows bug 7: the Wi-Fi retry after a missed failover window.
    #[test]
    fn regression_bug07_failover_retries() {
        let r = rig();
        r.dev.faults().silent = true;
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 7)));
        r.c.usb_changed(vec![], None);
        r.wait("offline", |r| r.c.status_json()["liveness"] == "offline");
        assert!(r.c.is_busy());
        r.dev.faults().silent = false;
        r.wait("retry succeeds", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        assert_eq!(r.host.log(), ["attach AAAA000000000001 failover=true gen=7"]);
    }

    #[test]
    fn failover_gives_up_after_the_grace() {
        let r = rig();
        r.dev.faults().silent = true;
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 7)));
        r.c.usb_changed(vec![], None);
        r.wait("given up", |r| !r.c.is_busy());
        assert_eq!(r.c.status_json()["error"], FAILOVER_FAILED_MESSAGE);
        assert!(r.host.log().is_empty());
    }

    /// Windows bug 6: a pick during a failover stranded the view.
    #[test]
    fn regression_bug06_a_pick_cancels_the_failover() {
        let r = rig();
        r.dev.faults().silent = true;
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 7)));
        r.c.usb_changed(vec![], None);
        assert!(r.c.is_busy());
        r.c.release();
        assert!(!r.c.is_busy());
        r.dev.faults().silent = false;
        std::thread::sleep(Duration::from_millis(600));
        assert!(r.host.log().is_empty(), "the failover never lands after the pick: {:?}", r.host.log());
        assert!(r.c.active_serial().is_none());
    }

    /// Windows bug 9: a failover notice after "Back on USB."
    #[test]
    fn regression_bug09_no_failover_notice_after_back_on_usb() {
        let r = rig();
        r.dev.faults().silent = true;
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 7)));
        r.c.usb_changed(vec![], None);
        r.c.usb_changed(vec![SN.into()], None);
        assert_eq!(r.c.notice().as_deref(), Some(BACK_ON_USB_NOTICE));
        r.dev.faults().silent = false;
        std::thread::sleep(Duration::from_millis(400));
        assert_ne!(r.c.notice().as_deref(), Some(FAILED_OVER_NOTICE));
        assert!(r.c.active_serial().is_none());
        assert_eq!(r.host.log(), ["detach AAAA000000000001"]);
    }

    #[test]
    fn notifications_reach_the_sink_until_released() {
        let r = rig();
        r.c.select(SN);
        r.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        r.dev.push_notification(vec![0x02, 0x04, 1, 0, 3, 0, 0, 0]);
        r.wait("delivered", |r| !r.host.packets.0.lock().unwrap().is_empty());
        r.c.release();
        r.host.packets.0.lock().unwrap().clear();
        r.dev.push_notification(vec![0x02, 0x04, 2, 0, 3, 0, 0, 0]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(r.host.packets.0.lock().unwrap().is_empty());
    }

    /// M9: a refusal recorded earlier does not outlive DISCOVER showing the
    /// device free (macOS `publishReachable`, `connectPicked`).
    #[test]
    fn a_stale_refusal_gives_way_to_discover() {
        let r = rig();
        r.see(Some(wire::Holder { client_id: [9; 8], name: "Studio Mac".into() }));
        assert!(r.c.select(SN));
        assert_eq!(r.c.status_json()["access_problem"], "in_use");
        // The other console let go; the next round shows the device free.
        r.see(None);
        assert_eq!(r.c.routes()[0].held_by, None, "DISCOVER is the live view");
        assert!(r.c.select(SN));
        r.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        assert_eq!(r.dev.holder().map(|h| h.2), Some(r.c.identity().name.clone()));
    }

    /// M9: without a DISCOVER view (older firmware) the recorded refusal stands.
    #[test]
    fn without_a_discover_view_the_recorded_refusal_stands() {
        let r = rig();
        r.c.state.lock().unwrap().held.insert(SN.into(), Some("Studio Mac".into()));
        r.c.discovery().inject(Advert {
            source: AdvertSource::Discover,
            serial: Some(SN.into()),
            mac: None,
            host: "127.0.0.1".into(),
            port: r.dev.port(),
            platform: None,
            firmware: None,
            vendor_major: None,
            wire_version: None,
            name: None,
            token_provisioned: Some(true),
            instance: None,
            control: None,
        });
        assert_eq!(r.c.routes()[0].held_by, Some(Some("Studio Mac".into())));
    }

    /// M9: a failover never contacts a device DISCOVER shows held elsewhere,
    /// and says who has it.
    #[test]
    fn no_failover_to_a_device_held_elsewhere() {
        let r = rig();
        r.see(Some(wire::Holder { client_id: [9; 8], name: "Studio Mac".into() }));
        r.dev.clear_received();
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 9)));
        r.c.usb_changed(vec![], None);
        assert!(!r.c.is_busy());
        assert_eq!(r.c.status_json()["access_problem"], "in_use");
        assert_eq!(r.c.status_json()["conflict"]["holder"], "Studio Mac");
        std::thread::sleep(Duration::from_millis(150));
        assert!(r.dev.received().is_empty(), "never contacted");
        assert!(r.host.log().is_empty());
        match r.c.share_state(None) {
            WifiShare::LetGo { serial, note } => {
                assert_eq!(serial, SN);
                assert_eq!(note, OfflineNote { reason: OfflineReason::InUse, holder: Some("Studio Mac".into()) });
            }
            _ => panic!("the hub lets the device go"),
        }
    }

    /// m15: picking the device already on keeps the link (no BYE, no HELLO).
    #[test]
    fn picking_the_device_already_on_keeps_the_link() {
        let r = rig();
        r.c.select(SN);
        r.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        let t = r.c.active_transport().unwrap();
        r.dev.clear_received();
        assert!(r.c.select(SN));
        std::thread::sleep(Duration::from_millis(100));
        assert!(Arc::ptr_eq(&t, &r.c.active_transport().unwrap()), "the same link");
        assert_eq!(r.host.log().len(), 1, "{:?}", r.host.log());
        assert!(r.dev.received().iter().all(|q| q.kind != wire::PacketType::Bye && q.kind != wire::PacketType::Hello));
    }

    /// m20: a DISCOVER reply without a serial is matched by the MAC recorded
    /// at adoption (macOS `WiFiFailover.update`).
    #[test]
    fn a_reply_without_a_serial_is_matched_by_its_mac() {
        let r = rig_with(Some(TOKEN), false);
        r.c.records()
            .put(WifiRecord {
                serial: SN.into(),
                mac: Some("28:CD:C1:00:00:01".into()),
                name: Some("Kitchen".into()),
                port: 1,
                last_host: None,
                token_set_here: true,
                open_mode: false,
                adopted_at: 1,
            })
            .unwrap();
        // A controller on the same records that has seen only a
        // serial-less reply.
        let host = Arc::new(Host::default());
        let tokens = Arc::new(MemoryTokens::default());
        tokens.set(SN, &TOKEN).unwrap();
        let c = Controller::new(Arc::clone(&host) as Arc<dyn SlotHost>, RecordStore::in_dir(&r.dir), tokens, fast());
        c.discovery().inject(Advert {
            source: AdvertSource::Discover,
            serial: None,
            mac: Some("28cdc1000001".into()),
            host: "127.0.0.1".into(),
            port: r.dev.port(),
            platform: None,
            firmware: None,
            vendor_major: None,
            wire_version: None,
            name: None,
            token_provisioned: Some(true),
            instance: None,
            control: Some(ControlAdvert { open_mode: false, holder: None }),
        });
        let routes = c.routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].serial, SN);
        assert_eq!(routes[0].port, r.dev.port());
        assert!(c.select(SN));
        let end = Instant::now() + Duration::from_secs(10);
        while !host.log().iter().any(|l| l.starts_with("attach")) {
            assert!(Instant::now() < end, "never attached");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(r.c.records().get(SN).unwrap().last_host.as_deref(), Some("127.0.0.1"), "the record follows the address");
        c.shutdown();
    }

    /// m18: once shutdown returns, a connect that was under way never puts
    /// its link in the slot.
    #[test]
    fn nothing_reaches_the_slot_after_shutdown() {
        let r = rig();
        r.dev.faults().delay_min = Duration::from_millis(60);
        r.dev.faults().delay_max = Duration::from_millis(60);
        assert!(r.c.select(SN));
        std::thread::sleep(Duration::from_millis(30));
        let started = Instant::now();
        r.c.shutdown();
        assert!(started.elapsed() < THREAD_JOIN_BOUND + Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(600));
        assert!(r.host.log().iter().all(|l| !l.starts_with("attach")), "{:?}", r.host.log());
        assert!(r.c.active_serial().is_none());
    }

    /// M11: what the hub shares while the core is on the device over Wi-Fi.
    #[test]
    fn the_hub_shares_the_device_only_while_this_console_drives_it() {
        let r = rig();
        assert!(matches!(r.c.share_state(None), WifiShare::Idle));
        r.c.select(SN);
        r.wait("attach", |r| r.c.active_serial().is_some() && r.host.log().iter().any(|l| l.starts_with("attach")));
        let t = r.c.active_transport().unwrap();
        assert!(matches!(r.c.share_state(None), WifiShare::Idle), "not the core's device");
        match r.c.share_state(Some(&t)) {
            WifiShare::Driving { serial, transport } => {
                assert_eq!(serial, SN);
                assert_eq!(transport.generation(), t.generation());
            }
            _ => panic!("driving"),
        }
        // Taken by another console: let go, saying who.
        let _other = other_console(&r.dev, true);
        r.wait("taken", |r| r.c.status_json()["access_problem"] == "control_taken");
        match r.c.share_state(Some(&t)) {
            WifiShare::LetGo { note, .. } => assert_eq!(note, OfflineNote { reason: OfflineReason::Taken, holder: Some("Studio Mac".into()) }),
            _ => panic!("let go"),
        }
    }

    #[test]
    fn a_failover_in_its_window_keeps_the_hubs_slot() {
        let r = rig();
        r.dev.faults().silent = true;
        r.c.usb_changed(vec![SN.into()], Some((SN.into(), 7)));
        r.c.usb_changed(vec![], None);
        assert!(matches!(r.c.share_state(None), WifiShare::FailingOver { ref serial } if serial == SN));
        r.wait("offline", |r| r.c.status_json()["liveness"] == "offline");
        assert!(matches!(r.c.share_state(None), WifiShare::Idle), "missed the window: offline");
    }

    /// Windows bug 10: a hub-driven device listed by its Wi-Fi route.
    #[test]
    fn regression_bug10_a_device_held_elsewhere_ranks_behind_hubs() {
        use crate::link::client::browser::DiscoveredHub;
        use crate::link::client::composite::merge_routes;
        use crate::link::client::network::RemoteDevice;
        let r = rig();
        r.see(Some(wire::Holder { client_id: [5; 8], name: "Kitchen Hub".into() }));
        let wifi = CompositeRoutes(Arc::downgrade(&r.c)).entries();
        let mut connected = HashMap::new();
        connected.insert(
            "hub-1".to_string(),
            vec![RemoteDevice {
                serial: SN.into(),
                name: None,
                hub_id: "hub-1".into(),
                hub_name: "Kitchen Hub".into(),
                handle: 1,
                link: Some(LinkKind::Wifi),
                online: true,
                reason: None,
            }],
        );
        let hub = DiscoveredHub::from_txt(&[("hid".into(), "hub-1".into())], "Kitchen Hub");
        let merged = merge_routes(&wifi, &[hub], &connected, None);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].route_id(), "hub-1", "the hub route is the default");
        assert_eq!(merged[0].routes[1].route_id(), "wifi");
        assert_eq!(merged[0].routes[1].reason.as_deref(), Some("In use by Kitchen Hub"));
        // Not held: our own Wi-Fi comes first.
        r.see(None);
        let wifi = CompositeRoutes(Arc::downgrade(&r.c)).entries();
        let merged = merge_routes(&wifi, &[], &connected, None);
        assert_eq!(merged[0].route_id(), "wifi");
        assert_eq!(merged[0].route_label(), "via Wi-Fi");
    }
}
