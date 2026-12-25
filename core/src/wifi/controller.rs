//! Wireless routes, and the device the core is on over one: Wi-Fi, or
//! Bluetooth LE control, which carries the same protocol (macOS
//! `WiFiLinkCoordinator` and the `LinkHub` wireless parts).
//!
//! - **Routes**: one per device this computer may drive (a token stored
//!   here, or open mode), on the link it is best reached over now, listed
//!   "In use by …" when another controller holds it.
//! - **Which link**: USB, then Wi-Fi while the device answers there, then
//!   Bluetooth while it is in range, then a quiet Wi-Fi address.
//! - **One controller**: a device another console holds, or took from us, is
//!   never contacted again until a person picks **Take Control** (the
//!   displaced console never reclaims).
//! - **Losing USB is a disconnect**: nothing takes over. With nothing in the
//!   core's slot and no USB board present, a device that answers DISCOVER or
//!   is heard over Bluetooth is connected by itself, as a plugged-in board
//!   would be, which is also how one comes back after its cable came out.
//! - **Moves in place** keep the connection's generation and the state: a
//!   lost Wi-Fi link continues over Bluetooth and the other way round, a
//!   device on Bluetooth that answers on Wi-Fi moves there, and one that
//!   comes back on USB moves there.
//! - **A board waited for** ([`Controller::expect_return`]): one this Console
//!   restarted, or that went with the computer's sleep. Until it is back, or
//!   its time is over, nothing else is picked automatically.
//! - Every pick (and USB coming back) bumps an epoch: a connect that
//!   finishes after it changes nothing (Windows bugs 6 and 9).
//!
//! The core's device slot is reached through [`SlotHost`]; this module never
//! touches the core lock itself.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::discovery::{Discovery, DiscoveryTuning, DnsSdSource, Found};
use super::engine::{Identity, Tuning};
use super::store::{RecordStore, TokenBackend, WifiRecord};
use super::transport::{ConnectError, ConnectOptions, EventSink, WifiEvent, WifiTransport};
use super::wire::{self, AccessKind, AccessProblem, Advert, ControlConflict, Liveness};
use crate::ble::central::RadioState;
use crate::ble::coordinator::{BleCoordinator, Reachable};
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

pub(crate) const ON_BLUETOOTH_NOTICE: &str = "Wi-Fi lost. Continuing over Bluetooth.";
pub(crate) const BACK_ON_WIFI_NOTICE: &str = "Back on Wi-Fi.";
pub(crate) const BACK_ON_USB_NOTICE: &str = "Back on USB.";
pub(crate) const WIFI_UNREACHABLE_MESSAGE: &str = "Could not reach the device over Wi-Fi.";
pub(crate) const WIFI_LOST_MESSAGE: &str = "Lost contact with the device over Wi-Fi.";
pub(crate) const BLE_UNREACHABLE_MESSAGE: &str = "Could not reach the device over Bluetooth.";
pub(crate) const BLE_LOST_MESSAGE: &str = "Lost contact with the device over Bluetooth.";
pub(crate) const WIRED_ONLY_HELP: &str = "Available over USB only.";
pub(crate) const FIRMWARE_OVER_USB_HELP: &str = "Connect the device over USB to install firmware.";
pub(crate) const WIRELESS_OVER_USB_HELP: &str = "Connect over USB to change these settings.";

/// The synthetic BULK_INVALIDATED a link swap delivers: the state is re-read.
pub(crate) const RESYNC_PACKET: [u8; 8] = [0x02, 0x03, 0, 0, 0, 0, 0, 0];

fn unreachable_message(kind: &LinkKind) -> &'static str {
    if *kind == LinkKind::Ble { BLE_UNREACHABLE_MESSAGE } else { WIFI_UNREACHABLE_MESSAGE }
}

fn lost_message(kind: &LinkKind) -> &'static str {
    if *kind == LinkKind::Ble { BLE_LOST_MESSAGE } else { WIFI_LOST_MESSAGE }
}

/// What the controller needs of the Bluetooth side
/// ([`BleCoordinator`]; tests bring their own).
pub trait BleLinks: Send + Sync {
    /// The devices in range (or connected) this computer may drive.
    fn reachable(&self) -> Vec<Reachable>;
    fn options(&self, serial: &str) -> Option<ConnectOptions>;
    /// Blocks for up to about 16 s.
    fn connect(&self, o: ConnectOptions) -> Result<Arc<WifiTransport>, ConnectError>;
    fn radio(&self) -> RadioState;
}

impl BleLinks for BleCoordinator {
    fn reachable(&self) -> Vec<Reachable> {
        BleCoordinator::reachable(self)
    }
    fn options(&self, serial: &str) -> Option<ConnectOptions> {
        BleCoordinator::options(self, serial)
    }
    fn connect(&self, o: ConnectOptions) -> Result<Arc<WifiTransport>, ConnectError> {
        BleCoordinator::connect(self, o)
    }
    fn radio(&self) -> RadioState {
        BleCoordinator::radio(self)
    }
}

/// The core's device slot.
pub trait SlotHost: Send + Sync {
    /// Put `t` in the slot. `continues`: the same device on another link
    /// (keep the state, deliver [`RESYNC_PACKET`]); otherwise a fresh device.
    fn attach(&self, t: Arc<WifiTransport>, serial: &str, continues: bool);
    /// The wireless link left the slot. `back_on_usb`: open this USB board,
    /// keeping the state, and deliver [`RESYNC_PACKET`].
    fn detach(&self, back_on_usb: Option<&str>);
    /// Where a new link's notifications go.
    fn sink(&self) -> Option<Arc<dyn NotificationSink>>;
    fn emit(&self, bits: u32);
    /// False while the core is on a device behind a hub that a person picked:
    /// nothing is connected automatically then.
    fn may_auto_connect(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
pub struct ControllerTuning {
    pub link: Tuning,
    /// Pause between attempts to reach a device that went quiet, and for how
    /// long it is tried.
    pub retry_every: Duration,
    pub retry_for: Duration,
    /// Pause after an automatic connect that failed, or a move to Wi-Fi that did.
    pub cooldown: Duration,
    /// How recent an answer must be to count as the device being there.
    pub answer_fresh: Duration,
    /// How long a board this Console restarted is waited for.
    pub return_window: Duration,
    pub notice_for: Duration,
    pub tick: Duration,
    /// The UI thread: its requests over Wi-Fi wait a second at most.
    pub ui_thread: Option<std::thread::ThreadId>,
}

impl Default for ControllerTuning {
    fn default() -> Self {
        ControllerTuning {
            link: Tuning::default(),
            retry_every: Duration::from_secs(3),
            retry_for: Duration::from_secs(60),
            cooldown: Duration::from_secs(15),
            answer_fresh: Duration::from_secs(3),
            return_window: Duration::from_secs(15),
            notice_for: Duration::from_secs(6),
            tick: Duration::from_millis(500),
            ui_thread: None,
        }
    }
}

/// Failed automatic connects in a row after which another device may be
/// picked while the last one used is still in its pause.
const PREFERRED_MISSES: u32 = 3;

struct ActiveLink {
    serial: String,
    t: Arc<WifiTransport>,
    /// Which connection this is: events of any other are not its.
    conn: u64,
    kind: LinkKind,
    /// Connected by itself, not picked: a USB board plugged in takes over.
    auto: bool,
    offline_since: Option<Instant>,
    /// Another link to the device is taking over from this one: its own
    /// silence and refusals are expected.
    retiring: bool,
}

struct Connecting {
    serial: String,
    /// Nobody asked for it, so nobody is told.
    auto: bool,
}

/// A board this Console expects back.
struct Expectation {
    serial: String,
    /// None: until the computer wakes.
    until: Option<Instant>,
    gone: bool,
}

#[derive(Default)]
struct St {
    active: Option<ActiveLink>,
    connecting: Option<Connecting>,
    /// The active device's link is lost and another one is being tried: the
    /// hub keeps its place meanwhile.
    moving: bool,
    /// An attempt to bring the active device back is under way.
    retrying: bool,
    epoch: u64,
    /// Take Control asked for; consumed by the next connect to that serial.
    take_next: HashSet<String>,
    /// Devices another controller holds or took from us: never contacted
    /// until Take Control. Value: the holder's name, if known.
    held: HashMap<String, Option<String>>,
    /// Devices that refused this computer for another reason: not connected
    /// automatically until a person picks them or their token changes.
    refused: HashSet<String>,
    /// Open-mode devices a person picked (zero-token paths).
    open_chosen: HashSet<String>,
    access: Option<AccessProblem>,
    /// The device `access` is about (Take Control's target).
    access_serial: Option<String>,
    notice: Option<(String, Instant)>,
    error: Option<String>,
    /// The USB board the core has open.
    usb_open: Option<String>,
    usb_devices: Vec<String>,
    /// When each device last answered DISCOVER or was heard over Bluetooth.
    answered: HashMap<String, Instant>,
    /// Automatic connects that failed: when, and how many in a row.
    auto_failed: HashMap<String, (Instant, u32)>,
    upgrade_failed: HashMap<String, Instant>,
    last_attached: Option<String>,
    expected: Option<Expectation>,
    /// `expected` while it is gone.
    awaited: Option<String>,
    installing: bool,
}

impl St {
    /// Why the device in use refuses this computer. `access` may be about
    /// another one, picked while it is held elsewhere: that says nothing
    /// about the link in use.
    fn own_access(&self) -> Option<&AccessProblem> {
        let a = self.active.as_ref()?;
        self.access.as_ref().filter(|_| self.access_serial.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&a.serial)))
    }

    /// Out of reach with no other link to try: gone from the core's slot,
    /// as far as anyone can tell, until it answers again.
    fn lost(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.t.is_lost())
    }
}

/// One wireless route, as the list and the C ABI show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub serial: String,
    pub link: LinkKind,
    pub name: Option<String>,
    /// Empty over Bluetooth.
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
            "link": self.link.as_str(),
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
            "label": crate::link::client::composite::wireless_label(&self.link),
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
    /// None on a computer where Bluetooth is not used.
    ble: Mutex<Option<Arc<dyn BleLinks>>>,
    next_conn: AtomicU64,
    state: Mutex<St>,
    stop: Arc<AtomicBool>,
    weak: Weak<Controller>,
    /// Held from a worker's last epoch check until its link is in the
    /// core's slot, so shutdown can wait for one already past the check.
    attach_gate: Mutex<()>,
    /// The connect, move and ticker threads, joined at shutdown.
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
        let last_attached = records.last_attached();
        let c = Arc::new_cyclic(|weak| Controller {
            host,
            records,
            tokens,
            identity,
            tuning,
            discovery: Discovery::new(),
            ble: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            state: Mutex::new(St { last_attached, ..St::default() }),
            stop: Arc::new(AtomicBool::new(false)),
            weak: weak.clone(),
            attach_gate: Mutex::new(()),
            threads: Mutex::new(Vec::new()),
        });
        let weak = Arc::downgrade(&c);
        c.discovery.on_answer(Arc::new(move |a: &Advert| {
            if let Some(c) = weak.upgrade() {
                c.discover_answered(a);
            }
        }));
        c.start_ticker();
        c
    }

    /// The Bluetooth side, once there is one.
    pub fn set_ble(&self, ble: Option<Arc<dyn BleLinks>>) {
        *self.ble.lock().unwrap() = ble;
    }

    fn ble(&self) -> Option<Arc<dyn BleLinks>> {
        self.ble.lock().unwrap().clone()
    }

    fn ble_reachable(&self) -> Vec<Reachable> {
        self.ble().map(|b| b.reachable()).unwrap_or_default()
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

    /// The name `serial` goes by, if this computer knows one.
    fn name_of(&self, serial: &str) -> Option<String> {
        self.sighting(serial)
            .and_then(|f| f.advert.name)
            .or_else(|| self.records.get(serial).and_then(|r| r.name))
            .or_else(|| self.ble_reachable().into_iter().find(|r| r.serial.eq_ignore_ascii_case(serial)).and_then(|r| r.name))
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

    /// Who else holds `serial`, as DISCOVER last saw it, else as heard over
    /// Bluetooth.
    fn holder(&self, serial: &str) -> Option<Option<String>> {
        if let Some(f) = self.sighting(serial).filter(|f| f.advert.control.is_some()) {
            return self.holder_of(&f);
        }
        let b = self.ble_reachable().into_iter().find(|r| r.serial.eq_ignore_ascii_case(serial))?;
        b.held_by.map(|n| Some(n).filter(|n| !n.is_empty()))
    }

    /// The wireless links that may reach `serial`, in the order to try them
    /// (macOS `WirelessLinkOrder`).
    fn links_for(&self, serial: &str) -> Vec<LinkKind> {
        let mut out = Vec::new();
        let wifi = self.path_for(serial).is_some();
        let answering = wifi && self.sighting(serial).is_some();
        if answering {
            out.push(LinkKind::Wifi);
        }
        if self.ble().is_some_and(|b| b.reachable().iter().any(|r| r.serial.eq_ignore_ascii_case(serial)) && b.options(serial).is_some()) {
            out.push(LinkKind::Ble);
        }
        if wifi && !answering {
            out.push(LinkKind::Wifi);
        }
        out
    }

    /// Every device this computer may drive over Wi-Fi or Bluetooth.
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
        let ble = self.ble_reachable();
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
            let link = st.active.as_ref().filter(|_| active).map_or(LinkKind::Wifi, |a| a.kind.clone());
            out.push(Route {
                link,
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
        // In range over Bluetooth and not seen on Wi-Fi.
        for b in ble {
            if out.iter().any(|r| r.serial.eq_ignore_ascii_case(&b.serial)) || st.active.as_ref().is_some_and(|a| a.serial.eq_ignore_ascii_case(&b.serial)) {
                continue;
            }
            out.push(Route {
                link: LinkKind::Ble,
                name: b.name.clone(),
                host: String::new(),
                port: 0,
                adopted: !b.open_mode,
                open_mode: b.open_mode,
                held_by: b.held_by.as_ref().map(|n| Some(n.clone()).filter(|n| !n.is_empty())).or_else(|| st.held.get(&b.serial).cloned()),
                active: false,
                liveness: Liveness::Idle,
                serial: b.serial,
            });
        }
        // The device the core is on stays listed while discovery misses it.
        if let Some(a) = &st.active {
            if !out.iter().any(|r| r.serial == a.serial) {
                let info = a.t.info();
                out.push(Route {
                    serial: a.serial.clone(),
                    link: a.kind.clone(),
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

    /// Connecting, or moving to another link.
    pub fn is_busy(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.connecting.is_some() || s.moving
    }

    /// A person picked the wireless route of `serial`. False when there is no
    /// path to it. A device held elsewhere answers with its access problem
    /// (nothing is sent) until Take Control.
    pub fn select(&self, serial: &str) -> bool {
        let take = {
            let mut s = self.state.lock().unwrap();
            // Already on it and in control: nothing to do (macOS
            // `LinkHub.connectPicked`).
            if s.connecting.is_none()
                && s.own_access().is_none()
                && s.active.as_ref().is_some_and(|a| a.serial.eq_ignore_ascii_case(serial) && a.t.snapshot().liveness != Liveness::Offline)
            {
                // Picked now, if it was not before. It settles the matter of
                // any other one picked meanwhile.
                let was_auto = std::mem::replace(&mut s.active.as_mut().unwrap().auto, false);
                if s.access.take().is_some() || was_auto {
                    s.error = None;
                    drop(s);
                    self.host.emit(EVENT_STATUS);
                }
                return true;
            }
            // Being connected already, by itself: now a person asked for it.
            if let Some(c) = s.connecting.as_mut().filter(|c| c.auto && c.serial.eq_ignore_ascii_case(serial)) {
                c.auto = false;
                s.expected = None;
                drop(s);
                self.host.emit(EVENT_STATUS | EVENT_DEVICES);
                return true;
            }
            let take = s.take_next.contains(serial);
            // A pick clears the earlier refusal; DISCOVER decides afresh.
            if !take {
                s.held.remove(serial);
            }
            s.refused.remove(serial);
            take
        };
        let links = self.links_for(serial);
        if links.is_empty() {
            let mut s = self.state.lock().unwrap();
            // Not for the next connect, whenever that is: it was asked for now.
            s.take_next.remove(serial);
            s.error = Some(WIFI_UNREACHABLE_MESSAGE.into());
            if s.own_access().is_none() {
                s.access = None;
            }
            drop(s);
            self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            return false;
        }
        // Held by another controller as seen now: answered here, nothing
        // sent, until Take Control.
        if let Some(holder) = self.holder(serial).filter(|_| !take) {
            self.refuse(serial, AccessProblem::in_use(holder));
            return true;
        }
        let epoch = {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.connecting = Some(Connecting { serial: serial.to_string(), auto: false });
            s.error = None;
            s.access = None;
            s.expected = None;
            s.epoch
        };
        self.drop_active(None);
        self.update_awaited();
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
        self.start_connect(serial, links, epoch);
        true
    }

    /// Show that `serial` cannot be had, and why.
    fn refuse(&self, serial: &str, p: AccessProblem) {
        let mut s = self.state.lock().unwrap();
        if p.is_held_elsewhere() {
            s.held.insert(serial.to_string(), p.holder.clone());
        }
        s.error = Some(p.user_message());
        s.access = Some(p);
        s.access_serial = Some(serial.to_string());
        drop(s);
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
    }

    fn start_connect(&self, serial: &str, links: Vec<LinkKind>, epoch: u64) {
        let me = self.weak.upgrade().expect("controller alive");
        let serial = serial.to_string();
        self.spawn("wifi connect", move || me.connect_worker(&serial, &links, epoch));
    }

    /// Take Control: displace the holder. Works while a connect is under
    /// way too (Windows bug 4): the connect, or a retry of it, takes.
    pub fn take_control(&self, serial: &str) -> bool {
        let (active, connecting) = {
            let mut s = self.state.lock().unwrap();
            s.held.remove(serial);
            s.take_next.insert(serial.to_string());
            let active = s.active.as_ref().filter(|a| a.serial == serial).map(|a| Arc::clone(&a.t));
            (active, s.connecting.as_ref().is_some_and(|c| c.serial == serial))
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

    /// One connection over `kind`, whose events carry `conn`.
    fn connect_over(&self, kind: &LinkKind, serial: &str, take: bool, generation: Option<u64>, conn: u64) -> Result<Arc<WifiTransport>, ConnectError> {
        let ble = self.ble();
        let mut o = if *kind == LinkKind::Ble {
            ble.as_ref().and_then(|b| b.options(serial)).ok_or(ConnectError::NoAnswer)?
        } else {
            let (host, port, token) = self.path_for(serial).ok_or(ConnectError::NoAnswer)?;
            let mut o = ConnectOptions::new(&host, port);
            o.token = token;
            o.tuning = self.tuning.link.clone();
            o
        };
        o.serial = Some(serial.to_string());
        o.identity = Some(self.identity.clone());
        o.take = take;
        o.generation = generation;
        o.ui_thread = self.tuning.ui_thread;
        o.sink = self.host.sink();
        let weak = self.weak.clone();
        let events: EventSink = Arc::new(move |_: &str, ev: WifiEvent| {
            if let Some(c) = weak.upgrade() {
                c.link_event(conn, ev);
            }
        });
        o.events = Some(events);
        log::info!("[WIFI] {serial}: trying {}", kind.as_str());
        match ble.filter(|_| *kind == LinkKind::Ble) {
            Some(b) => b.connect(o),
            None => WifiTransport::connect(o),
        }
    }

    /// Connect over the first of `links` that answers. A refusal ends the
    /// search, since the links share one token and one controller; only
    /// "control off" moves on to the next one.
    fn try_links(&self, serial: &str, links: &[LinkKind], generation: Option<u64>) -> Result<(Arc<WifiTransport>, u64, LinkKind), (LinkKind, ConnectError)> {
        let mut take = self.state.lock().unwrap().take_next.remove(serial);
        let mut last = (LinkKind::Wifi, ConnectError::NoAnswer);
        for kind in links {
            let conn = self.next_conn.fetch_add(1, Ordering::SeqCst);
            let mut r = self.connect_over(kind, serial, take, generation, conn);
            // Take Control pressed while this connect ran without it.
            let take_now = self.state.lock().unwrap().take_next.remove(serial);
            if take_now {
                match &r {
                    Ok(t) => t.take_control(),
                    Err(ConnectError::Access(_)) => r = self.connect_over(kind, serial, true, generation, conn),
                    Err(_) => take = true,
                }
            }
            match r {
                Ok(t) => return Ok((t, conn, kind.clone())),
                Err(e) => {
                    log::info!("[WIFI] {serial}: no connection over {} ({e:?})", kind.as_str());
                    let refused = matches!(&e, ConnectError::Access(p) if p.kind != AccessKind::ControlDisabled);
                    last = (kind.clone(), e);
                    if refused {
                        break;
                    }
                }
            }
        }
        Err(last)
    }

    fn connect_worker(&self, serial: &str, links: &[LinkKind], epoch: u64) {
        let r = self.try_links(serial, links, None);
        // Asked before the state is locked: the device list holds its own
        // lock while it asks this side.
        let may = self.host.may_auto_connect();
        let gate = self.attach_gate.lock().unwrap();
        let mut s = self.state.lock().unwrap();
        let auto = s.connecting.as_ref().is_some_and(|c| c.auto);
        let blocked = auto && (!may || s.installing || !s.usb_devices.is_empty());
        if s.epoch != epoch || self.stop.load(Ordering::SeqCst) || blocked {
            if s.epoch == epoch {
                s.connecting = None;
            }
            drop(s);
            drop(gate);
            if let Ok((t, ..)) = r {
                t.close();
            }
            return;
        }
        s.connecting = None;
        match r {
            Ok((t, conn, kind)) => {
                s.active = Some(ActiveLink { serial: serial.to_string(), t: Arc::clone(&t), conn, kind, auto, offline_since: None, retiring: false });
                s.held.remove(serial);
                s.auto_failed.remove(serial);
                s.access = None;
                s.error = None;
                drop(s);
                self.host.attach(Arc::clone(&t), serial, false);
                drop(gate);
                if t.info().port != 0 && !t.info().host.is_empty() {
                    let _ = self.records.touch_host(serial, &t.info().host, t.info().port);
                }
                self.attached(serial);
                self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
                self.catch_up(conn, &t);
            }
            Err((kind, e)) => {
                if let ConnectError::Access(p) = &e {
                    if p.is_held_elsewhere() {
                        s.held.insert(serial.to_string(), p.holder.clone());
                    } else {
                        s.refused.insert(serial.to_string());
                    }
                }
                if auto {
                    // Silent: nobody asked.
                    let misses = s.auto_failed.get(serial).map_or(0, |f| f.1) + 1;
                    s.auto_failed.insert(serial.to_string(), (Instant::now(), misses));
                } else {
                    s.error = Some(match &e {
                        ConnectError::NoAnswer => unreachable_message(&kind).into(),
                        e if kind == LinkKind::Ble => crate::ble::error_message(e),
                        e => e.message(),
                    });
                    if let ConnectError::Access(p) = e {
                        s.access = Some(p);
                        s.access_serial = Some(serial.to_string());
                    }
                }
                drop(s);
                drop(gate);
                self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            }
        }
    }

    /// The core is on `serial` now, over any link of this computer's own.
    fn attached(&self, serial: &str) {
        let news = {
            let mut s = self.state.lock().unwrap();
            let news = s.last_attached.as_deref() != Some(serial);
            s.last_attached = Some(serial.to_string());
            news
        };
        if news {
            self.records.set_last_attached(serial);
        }
        self.update_awaited();
        self.set_pace();
    }

    /// What `t` said between its connect and its place in the state.
    fn catch_up(&self, conn: u64, t: &WifiTransport) {
        let snap = t.snapshot();
        if snap.access.is_some() {
            self.link_event(conn, WifiEvent::Access(snap.access));
        } else if snap.liveness == Liveness::Offline {
            self.link_event(conn, WifiEvent::Liveness(Liveness::Offline));
        }
    }

    /// Ends a link: BYE, which over Bluetooth waits for its answer, so not
    /// on the caller's thread.
    fn end_link(&self, a: ActiveLink) {
        a.t.set_sink(None);
        if a.kind == LinkKind::Ble && !self.stop.load(Ordering::SeqCst) {
            self.spawn("wifi bye", move || a.t.close());
        } else {
            a.t.close();
        }
    }

    fn drop_active(&self, back_on_usb: Option<&str>) -> bool {
        let a = self.take_active();
        let Some(a) = a else { return false };
        self.end_link(a);
        self.host.detach(back_on_usb);
        true
    }

    fn take_active(&self) -> Option<ActiveLink> {
        let a = {
            let mut s = self.state.lock().unwrap();
            s.moving = false;
            s.active.take()
        };
        self.set_pace();
        a
    }

    /// Another device or route took the core's slot, by a person's pick: say
    /// BYE and wait for nothing any more.
    pub fn release(&self) {
        {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.connecting = None;
            s.error = None;
            s.access = None;
            s.expected = None;
        }
        if let Some(a) = self.take_active() {
            self.end_link(a);
        }
        self.update_awaited();
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
    }

    /// Leave the wireless device (the core's slot is emptied).
    pub fn disconnect(&self) {
        self.release();
        self.host.detach(None);
        self.host.emit(EVENT_SELECTION);
    }

    /// Tokens, adoptions or Bluetooth records changed: a refusal noted
    /// before says nothing any more.
    pub fn records_changed(&self) {
        {
            let mut s = self.state.lock().unwrap();
            s.refused.clear();
            s.auto_failed.clear();
        }
        self.refresh_known_hosts();
        self.host.emit(EVENT_DEVICES);
    }

    /// The devices in range over Bluetooth, or this computer's Bluetooth
    /// itself, changed.
    pub fn ble_changed(&self) {
        self.host.emit(EVENT_DEVICES | EVENT_STATUS);
    }

    // ── Link events ──

    fn link_event(&self, conn: u64, ev: WifiEvent) {
        // Read before the state is locked (records, the token store).
        let others = match &ev {
            WifiEvent::Liveness(Liveness::Offline) => self.other_links(conn),
            _ => Vec::new(),
        };
        let mut s = self.state.lock().unwrap();
        let Some(a) = s.active.as_mut().filter(|a| a.conn == conn && !a.retiring) else { return };
        let (serial, kind) = (a.serial.clone(), a.kind.clone());
        let mut try_others = None;
        match ev {
            WifiEvent::Liveness(l) => {
                match l {
                    Liveness::Offline if a.offline_since.is_none() => a.offline_since = Some(Instant::now()),
                    Liveness::Online => a.offline_since = None,
                    _ => {}
                }
                let generation = Transport::generation(&*a.t);
                let back = l == Liveness::Online && a.t.is_lost();
                if l == Liveness::Offline && s.own_access().is_none() {
                    if !others.is_empty() && !s.retrying {
                        s.moving = true;
                        s.retrying = true;
                        try_others = Some((generation, s.epoch));
                    } else {
                        s.error = Some(lost_message(&kind).into());
                        if !s.retrying {
                            s.active.as_ref().unwrap().t.set_lost(true);
                        }
                    }
                } else if l == Liveness::Online && s.error.as_deref() == Some(lost_message(&kind)) {
                    s.error = None;
                }
                if back {
                    drop(s);
                    self.start_return(conn);
                    return;
                }
            }
            WifiEvent::Access(p) => {
                if let Some(p) = &p {
                    if p.is_held_elsewhere() {
                        // Displaced: never reclaimed automatically.
                        s.held.insert(serial.clone(), p.holder.clone());
                    } else {
                        s.refused.insert(serial.clone());
                    }
                    s.error = Some(p.user_message());
                } else if s.own_access().is_some() {
                    s.error = None;
                } else if s.access.is_some() {
                    // About another device: it stands.
                    return;
                }
                s.access = p;
                s.access_serial = Some(serial.clone());
            }
        }
        drop(s);
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
        if let Some((generation, epoch)) = try_others {
            self.start_revive(serial, conn, others, generation, epoch);
        }
    }

    /// The active device answers again after it was lost: a new attachment,
    /// read afresh (macOS drops it and attaches it again), since anything may
    /// have changed on it meanwhile. Not on the link's own thread, which the
    /// core's lock could keep waiting.
    fn start_return(&self, conn: u64) {
        let Some(me) = self.weak.upgrade() else { return };
        self.spawn("wifi return", move || {
            let gate = me.attach_gate.lock().unwrap();
            let (t, serial) = {
                let s = me.state.lock().unwrap();
                match s.active.as_ref().filter(|a| a.conn == conn && a.t.is_lost() && a.offline_since.is_none()) {
                    Some(a) => (Arc::clone(&a.t), a.serial.clone()),
                    None => return,
                }
            };
            t.set_lost(false);
            me.host.attach(t, &serial, false);
            drop(gate);
            me.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
        });
    }

    /// The links to the active device other than the one it is on, unless
    /// another controller has it.
    fn other_links(&self, conn: u64) -> Vec<LinkKind> {
        let Some((serial, kind)) = self.state.lock().unwrap().active.as_ref().filter(|a| a.conn == conn).map(|a| (a.serial.clone(), a.kind.clone())) else {
            return Vec::new();
        };
        if self.holder(&serial).is_some() {
            return Vec::new();
        }
        self.links_for(&serial).into_iter().filter(|k| *k != kind).collect()
    }

    fn start_revive(&self, serial: String, conn: u64, links: Vec<LinkKind>, generation: u64, epoch: u64) {
        let Some(me) = self.weak.upgrade() else { return };
        self.spawn("wifi reconnect", move || me.revive_worker(&serial, conn, &links, generation, epoch));
    }

    /// The active device went quiet: reach it over `links`, in place.
    fn revive_worker(&self, serial: &str, conn: u64, links: &[LinkKind], generation: u64, epoch: u64) {
        let r = self.try_links(serial, links, Some(generation));
        let gate = self.attach_gate.lock().unwrap();
        {
            let mut s = self.state.lock().unwrap();
            s.retrying = false;
            let ours = s.epoch == epoch && s.active.as_ref().is_some_and(|a| a.conn == conn);
            if ours {
                s.moving = false;
            }
            if let (true, Err((_, e))) = (ours, &r) {
                let kind = s.active.as_ref().unwrap().kind.clone();
                match e {
                    ConnectError::Access(p) => {
                        // This Console had it, so whoever has it now took it.
                        let p = if p.is_held_elsewhere() { AccessProblem::control_taken(p.holder.clone()) } else { p.clone() };
                        drop(s);
                        drop(gate);
                        return self.refuse(serial, p);
                    }
                    _ if s.active.as_ref().unwrap().offline_since.is_some() => {
                        s.error = Some(lost_message(&kind).into());
                        s.active.as_ref().unwrap().t.set_lost(true);
                    }
                    _ => {}
                }
            }
        }
        match r {
            Ok((t, new_conn, kind)) => self.swap(gate, conn, epoch, t, new_conn, kind, false),
            Err(_) => {
                drop(gate);
                self.host.emit(EVENT_STATUS | EVENT_DEVICES);
            }
        }
    }

    /// Put `t` in the place of connection `conn`, continuing it, or close it
    /// when that one is no longer the active one.
    #[allow(clippy::too_many_arguments)]
    fn swap(&self, gate: std::sync::MutexGuard<'_, ()>, conn: u64, epoch: u64, t: Arc<WifiTransport>, new_conn: u64, kind: LinkKind, keep_writes: bool) {
        let old = {
            let mut s = self.state.lock().unwrap();
            let ok = s.epoch == epoch && !self.stop.load(Ordering::SeqCst);
            match s.active.as_mut().filter(|a| ok && a.conn == conn) {
                Some(a) => {
                    let next = ActiveLink { serial: a.serial.clone(), t: Arc::clone(&t), conn: new_conn, kind: kind.clone(), auto: a.auto, offline_since: None, retiring: false };
                    let old = std::mem::replace(a, next);
                    s.moving = false;
                    s.error = None;
                    s.access = None;
                    let notice = match (&old.kind, &kind) {
                        (LinkKind::Wifi, LinkKind::Ble) => Some(ON_BLUETOOTH_NOTICE),
                        (LinkKind::Ble, LinkKind::Wifi) => Some(BACK_ON_WIFI_NOTICE),
                        _ => None,
                    };
                    if let Some(n) = notice {
                        s.notice = Some((n.to_string(), Instant::now()));
                    }
                    Some((old, notice.is_some()))
                }
                None => None,
            }
        };
        let Some((old, notice)) = old else {
            drop(gate);
            t.close();
            return;
        };
        let serial = old.serial.clone();
        if keep_writes {
            t.adopt_writes(&old.t);
        }
        // Lost meanwhile: attached again and read afresh, as in `start_return`.
        let fresh = old.t.is_lost();
        self.host.attach(Arc::clone(&t), &serial, !fresh);
        drop(gate);
        self.end_link(old);
        if fresh {
            self.host.emit(EVENT_SELECTION);
        }
        if notice {
            self.host.emit(EVENT_NOTICE);
        }
        self.host.emit(EVENT_STATUS | EVENT_DEVICES);
        self.catch_up(new_conn, &t);
    }

    // ── Devices that answer ──

    /// A device answered DISCOVER (called as each reply arrives).
    fn discover_answered(&self, a: &Advert) {
        let serial = match (&a.serial, a.mac.as_deref().map(mac_key).filter(|m| !m.is_empty())) {
            (Some(s), _) => s.clone(),
            (None, Some(mac)) => {
                let records = self.records.all().unwrap_or_default();
                match records.into_iter().find(|r| r.mac.as_deref().map(mac_key).as_deref() == Some(mac.as_str())) {
                    Some(r) => r.serial,
                    None => return,
                }
            }
            _ => return,
        };
        self.state.lock().unwrap().answered.insert(serial.clone(), Instant::now());
        self.move_to_wifi(&serial);
        self.auto_connect();
    }

    /// A device this computer may drive was heard over Bluetooth just now.
    pub fn ble_sighted(&self, serial: &str) {
        self.state.lock().unwrap().answered.insert(serial.to_string(), Instant::now());
        self.auto_connect();
    }

    /// With nothing in the core's slot, nothing on its way and no USB board
    /// present: connect a device that just answered. The last one used comes
    /// first, then adopted ones; an open-mode board, which may be anyone's,
    /// only when it was the last one used. One that another controller holds,
    /// or that refused this computer, is left alone, and a failure is silent.
    fn auto_connect(&self) {
        let blocked = |s: &St| s.active.is_some() || s.connecting.is_some() || s.usb_open.is_some() || !s.usb_devices.is_empty() || s.installing;
        if self.stop.load(Ordering::SeqCst) || blocked(&self.state.lock().unwrap()) || !self.host.may_auto_connect() {
            return;
        }
        let routes = self.routes();
        let (pick, epoch) = {
            let mut s = self.state.lock().unwrap();
            if blocked(&s) {
                return;
            }
            let fresh = self.tuning.answer_fresh;
            s.answered.retain(|_, at| at.elapsed() <= fresh);
            let last = s.last_attached.clone();
            let is_last = |serial: &str| last.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(serial));
            let eligible: Vec<&Route> = routes
                .iter()
                .filter(|r| {
                    s.answered.contains_key(&r.serial)
                        && s.awaited.as_deref().is_none_or(|a| a.eq_ignore_ascii_case(&r.serial))
                        && r.held_by.is_none()
                        && !s.held.contains_key(&r.serial)
                        && !s.refused.contains(&r.serial)
                        && (!r.open_mode || is_last(&r.serial))
                })
                .collect();
            let pausing = |serial: &str| s.auto_failed.get(serial).filter(|f| f.0.elapsed() < self.tuning.cooldown).map(|f| f.1);
            // A miss or two of the last one used should not hand the Console
            // to another device.
            if eligible.iter().any(|r| is_last(&r.serial) && pausing(&r.serial).is_some_and(|n| n < PREFERRED_MISSES)) {
                return;
            }
            let pick = eligible
                .into_iter()
                .filter(|r| pausing(&r.serial).is_none())
                .min_by_key(|r| (!is_last(&r.serial), r.open_mode, r.serial.clone()));
            let Some(pick) = pick.map(|r| r.serial.clone()) else { return };
            s.epoch += 1;
            s.connecting = Some(Connecting { serial: pick.clone(), auto: true });
            (pick, s.epoch)
        };
        let links = self.links_for(&pick);
        self.start_connect(&pick, links, epoch);
    }

    /// The device the core is on over Bluetooth answered on Wi-Fi: move
    /// there, make before break. The Wi-Fi HELLO, with this computer's client
    /// ID, takes control over silently; only then is Bluetooth let go.
    fn move_to_wifi(&self, serial: &str) {
        let due = |s: &St| {
            s.active.as_ref().is_some_and(|a| a.kind == LinkKind::Ble && a.serial.eq_ignore_ascii_case(serial) && !a.retiring && a.offline_since.is_none())
                && s.own_access().is_none()
                && !s.retrying
                && !s.refused.contains(serial)
                && s.upgrade_failed.get(serial).is_none_or(|at| at.elapsed() >= self.tuning.cooldown)
        };
        if !due(&self.state.lock().unwrap()) || self.path_for(serial).is_none() || self.holder(serial).is_some() {
            return;
        }
        let (t, conn, epoch) = {
            let mut s = self.state.lock().unwrap();
            if !due(&s) {
                return;
            }
            let epoch = s.epoch;
            let a = s.active.as_mut().unwrap();
            a.retiring = true;
            (Arc::clone(&a.t), a.conn, epoch)
        };
        let Some(me) = self.weak.upgrade() else { return };
        let serial = serial.to_string();
        self.spawn("wifi move", move || {
            t.hold(true);
            let r = me.try_links(&serial, &[LinkKind::Wifi], Some(Transport::generation(&*t)));
            let gate = me.attach_gate.lock().unwrap();
            match r {
                Ok((new, new_conn, kind)) => {
                    me.state.lock().unwrap().upgrade_failed.remove(&serial);
                    me.swap(gate, conn, epoch, new, new_conn, kind, true);
                }
                Err(_) => {
                    {
                        let mut s = me.state.lock().unwrap();
                        s.upgrade_failed.insert(serial.clone(), Instant::now());
                        if let Some(a) = s.active.as_mut().filter(|a| a.conn == conn) {
                            a.retiring = false;
                        }
                    }
                    drop(gate);
                    t.hold(false);
                    if t.snapshot().liveness == Liveness::Offline {
                        me.link_event(conn, WifiEvent::Liveness(Liveness::Offline));
                    }
                }
            }
        });
    }

    // ── USB ──

    /// The USB side as the core sees it, after every hotplug change and USB
    /// select. `open`: the board it has open.
    pub fn usb_changed(&self, devices: Vec<String>, open: Option<String>) {
        let back = {
            let mut s = self.state.lock().unwrap();
            let before = std::mem::replace(&mut s.usb_devices, devices.clone());
            let prev_open = std::mem::replace(&mut s.usb_open, open.clone());
            if let Some(gone) = prev_open.filter(|o| s.installing && s.expected.is_none() && open.is_none() && !devices.contains(o)) {
                s.expected = Some(Expectation { serial: gone, until: Some(Instant::now() + self.tuning.return_window), gone: false });
            }
            // The device the core is on wirelessly (or on its way to) is on USB again.
            let wireless = s.active.as_ref().map(|a| a.serial.clone()).or(s.connecting.as_ref().map(|c| c.serial.clone()));
            let back = wireless.filter(|w| devices.contains(w) && !before.contains(w) && open.is_none());
            // USB wins over what nobody picked.
            if !devices.is_empty() && s.connecting.as_ref().is_some_and(|c| c.auto) {
                s.epoch += 1;
                s.connecting = None;
            }
            // On USB the device is never blocked.
            if let Some(o) = &open {
                s.held.remove(o);
                s.refused.remove(o);
                if s.access_serial.as_deref() == Some(o) && s.active.is_none() {
                    s.access = None;
                    s.error = None;
                }
            }
            back
        };
        match (back, open) {
            (Some(serial), _) => self.back_on_usb(&serial),
            (None, Some(serial)) if self.active_serial().is_none() => self.attached(&serial),
            _ => {
                self.update_awaited();
                self.set_pace();
            }
        }
    }

    /// Quick DISCOVER rounds while the Console has no device.
    fn set_pace(&self) {
        let idle = {
            let s = self.state.lock().unwrap();
            s.active.is_none() && s.usb_devices.is_empty()
        };
        self.discovery.set_fast(idle);
    }

    fn set_notice(&self, text: &str) {
        self.state.lock().unwrap().notice = Some((text.to_string(), Instant::now()));
        self.host.emit(EVENT_NOTICE);
    }

    fn back_on_usb(&self, serial: &str) {
        let was_on = {
            let mut s = self.state.lock().unwrap();
            s.epoch += 1;
            s.connecting = None;
            s.error = None;
            s.access = None;
            s.held.remove(serial);
            s.active.is_some()
        };
        // BYE over the air, then the core reopens the USB board.
        if !self.drop_active(Some(serial)) {
            self.host.detach(Some(serial));
        }
        if was_on {
            self.set_notice(BACK_ON_USB_NOTICE);
        }
        self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
    }

    // ── A board waited for (macOS `LinkHub.expectReturn`) ──

    /// This Console is about to drop `serial` (a restart, the bootloader) and
    /// waits for it, so no other device takes its place meanwhile.
    pub fn expect_return(&self, serial: &str) {
        self.expect(serial, Some(Instant::now() + self.tuning.return_window));
    }

    fn expect(&self, serial: &str, until: Option<Instant>) {
        self.state.lock().unwrap().expected = Some(Expectation { serial: serial.to_string(), until, gone: false });
        self.update_awaited();
    }

    /// While a firmware install runs, the board it works on is waited for
    /// whenever it goes, and nothing is connected automatically.
    pub fn set_installing(&self, on: bool) {
        self.state.lock().unwrap().installing = on;
        self.update_awaited();
    }

    fn in_use(s: &St) -> Option<String> {
        s.active.as_ref().map(|a| a.serial.clone()).or(s.usb_open.clone())
    }

    /// Every board re-enumerates on wake, so the one in use is waited for
    /// from the sleep until a while after the wake.
    pub fn system_sleep(&self, asleep: bool) {
        let serial = {
            let s = self.state.lock().unwrap();
            let expected = s.expected.as_ref().map(|e| e.serial.clone());
            if asleep { Self::in_use(&s) } else { expected.or(Self::in_use(&s)) }
        };
        if let Some(serial) = serial {
            self.expect(&serial, (!asleep).then(|| Instant::now() + self.tuning.return_window));
        }
    }

    /// The board waited for, while it is gone.
    pub fn awaited(&self) -> Option<String> {
        self.state.lock().unwrap().awaited.clone()
    }

    fn update_awaited(&self) {
        let news = {
            let mut s = self.state.lock().unwrap();
            let mut awaited = None;
            if let Some(mut e) = s.expected.take() {
                let live = s.installing || e.until.is_none_or(|u| Instant::now() < u);
                match Self::in_use(&s) {
                    // Not gone yet; or back.
                    Some(on) if on.eq_ignore_ascii_case(&e.serial) => {
                        if live && !e.gone {
                            s.expected = Some(e);
                        }
                    }
                    // A person picked another one.
                    Some(_) => {}
                    None if live => {
                        e.gone = true;
                        awaited = Some(e.serial.clone());
                        s.expected = Some(e);
                    }
                    None => {}
                }
            }
            let news = s.awaited != awaited;
            s.awaited = awaited;
            news
        };
        if news {
            self.host.emit(EVENT_STATUS | EVENT_DEVICES);
        }
    }

    // ── Status ──

    pub fn notice(&self) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.notice.as_ref().filter(|(_, at)| at.elapsed() < self.tuning.notice_for).map(|(t, _)| t.clone())
    }

    /// `DeviceLinkStatus` for the device the core is on over Wi-Fi or
    /// Bluetooth.
    pub fn status_json(&self) -> Value {
        let notice = self.notice();
        let keyring_locked = self.tokens.is_locked();
        let radio = self.ble().map(|b| b.radio()).unwrap_or(RadioState::Unknown);
        let about = self.state.lock().unwrap().access_serial.clone();
        let named = about.as_deref().and_then(|serial| self.name_of(serial));
        let s = self.state.lock().unwrap();
        let active = s.active.as_ref();
        // Of the device in use, or of the one that could not be had.
        let access = if active.is_some() { s.own_access() } else { s.access.as_ref() };
        let snap = active.map(|a| a.t.snapshot());
        // A link being replaced goes quiet on purpose.
        let quiet = active.is_some_and(|a| a.retiring);
        let liveness = snap.as_ref().map_or(Liveness::Idle, |sn| if quiet { Liveness::Online } else { sn.liveness });
        let wireless = active.is_some();
        let conflict = s.access.as_ref().filter(|p| p.is_held_elsewhere());
        json!({
            "link": active.map_or("usb", |a| a.kind.as_str()),
            "serial": active.map(|a| a.serial.clone()),
            "liveness": liveness.as_str(),
            // What to say of a link that is lost or slow.
            "liveness_message": active.and_then(|a| match liveness {
                Liveness::Offline => Some(lost_message(&a.kind).to_string()),
                Liveness::Degraded => Some(format!("The device is slow to answer over {}", if a.kind == LinkKind::Ble { "Bluetooth" } else { "Wi-Fi" })),
                _ => None,
            }),
            "holding": snap.as_ref().map(|s| s.holding),
            "connecting": s.connecting.as_ref().filter(|c| !c.auto).map(|c| c.serial.clone()),
            "auto": active.map(|a| a.auto),
            "moving": s.moving,
            "awaited": s.awaited,
            "wifi_host": active.filter(|a| a.kind == LinkKind::Wifi).map(|a| format!("{}:{}", a.t.info().host, a.t.info().port)),
            "bluetooth": radio.as_str(),
            "access_problem": access.map(|p| p.code()),
            "access_message": access.map(|p| p.user_message()),
            "conflict": conflict.map(|p| json!({
                "serial": s.access_serial,
                "holder": p.holder_name(),
                "message": ControlConflict { serial: s.access_serial.clone().unwrap_or_default(), problem: p.clone() }
                    .message(named.as_deref().filter(|_| s.access_serial == about)),
                "take_control_help": wire::take_control_help(p.holder_name()),
            })),
            "notice": notice,
            "error": s.error,
            "available": wireless && s.own_access().is_none() && !s.lost() && liveness != Liveness::Offline,
            "telemetry_live": active.map(|a| a.t.telemetry_live()),
            "firmware_install_available": !wireless,
            "firmware_install_help": wireless.then_some(FIRMWARE_OVER_USB_HELP),
            "wired_only_help": WIRED_ONLY_HELP,
            "wireless_help": wireless.then_some(WIRELESS_OVER_USB_HELP),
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
                    c.update_awaited();
                    if last_retry.elapsed() >= c.tuning.retry_every {
                        last_retry = Instant::now();
                        c.offline_check();
                    }
                }
            });
    }

    /// An active link offline: reach the device over any link it answers on
    /// (Wi-Fi at its present address keeps asking by itself), and drop it
    /// after the offline grace, or at once when a USB board is there to use.
    fn offline_check(&self) {
        let (serial, conn, kind, since, at, generation, epoch, usb) = {
            let s = self.state.lock().unwrap();
            let Some(a) = s.active.as_ref() else { return };
            let Some(since) = a.offline_since else { return };
            if s.own_access().is_some() || s.retrying || a.retiring {
                return;
            }
            let at = (a.t.info().host.clone(), a.t.info().port);
            (a.serial.clone(), a.conn, a.kind.clone(), since, at, Transport::generation(&*a.t), s.epoch, !s.usb_devices.is_empty())
        };
        // Taken while it was out of reach: nothing is sent.
        if let Some(holder) = self.holder(&serial) {
            return self.refuse(&serial, AccessProblem::control_taken(holder));
        }
        let links: Vec<LinkKind> = self
            .links_for(&serial)
            .into_iter()
            .filter(|k| *k != LinkKind::Wifi || kind != LinkKind::Wifi || self.path_for(&serial).is_some_and(|(h, p, _)| (h, p) != at))
            .collect();
        if since.elapsed() >= self.tuning.retry_for || (usb && links.is_empty()) {
            self.state.lock().unwrap().error = Some(lost_message(&kind).into());
            self.drop_active(None);
            self.host.emit(EVENT_SELECTION | EVENT_STATUS | EVENT_DEVICES);
            return;
        }
        if links.is_empty() {
            return;
        }
        {
            let mut s = self.state.lock().unwrap();
            if s.retrying || s.active.as_ref().is_none_or(|a| a.conn != conn) {
                return;
            }
            s.retrying = true;
        }
        self.start_revive(serial, conn, links, generation, epoch);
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

    /// The wireless side as the hub shares it: the device the core is on
    /// while this Console holds its control (`in_slot`, the transport the
    /// core has), a device moving to its other link, or a device another
    /// controller took or holds (macOS `LinkHub` keeps the device attached
    /// only while its path is live and unrefused: `bindWiFi`, `dropWiFi`).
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
            if s.moving {
                return WifiShare::Moving { serial: a.serial.clone() };
            }
            let in_core = in_slot.is_some_and(|t| Arc::ptr_eq(t, &a.t));
            if !in_core || s.own_access().is_some() || a.t.is_lost() || (!a.retiring && a.t.snapshot().liveness == Liveness::Offline) {
                return WifiShare::Idle;
            }
            return WifiShare::Driving { transport: Arc::clone(&a.t) as Arc<dyn Transport>, serial: a.serial.clone() };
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

/// The composite's view of the wireless routes.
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
                link: Some(r.link.clone()),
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

    fn reachable(&self, serial: &str) -> bool {
        self.0.upgrade().is_some_and(|c| !c.links_for(serial).is_empty())
    }

    fn select(&self, serial: &str) -> bool {
        self.0.upgrade().is_some_and(|c| c.select(serial))
    }

    fn take_control(&self, serial: &str) -> bool {
        self.0.upgrade().is_some_and(|c| c.take_control(serial))
    }

    fn release(&self) {
        if let Some(c) = self.0.upgrade() {
            c.release();
        }
    }

    fn active_link(&self) -> Option<LinkKind> {
        self.0.upgrade().and_then(|c| c.state.lock().unwrap().active.as_ref().map(|a| a.kind.clone()))
    }

    fn awaited(&self) -> Option<String> {
        self.0.upgrade().and_then(|c| c.awaited())
    }
}

#[cfg(all(test, not(dspi_no_fake_wire)))]
pub(crate) mod tests {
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
        generations: Mutex<Vec<u64>>,
        packets: Arc<Packets>,
        /// The core is on a remote a person picked.
        remote: AtomicBool,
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
        fn attach(&self, t: Arc<WifiTransport>, serial: &str, continues: bool) {
            let link = if t.caps().link == crate::transport::LinkKind::Ble { "ble" } else { "wifi" };
            self.log.lock().unwrap().push(format!("attach {serial} {link}{}", if continues { " in place" } else { "" }));
            self.generations.lock().unwrap().push(t.generation());
        }
        fn detach(&self, back: Option<&str>) {
            self.log.lock().unwrap().push(format!("detach {}", back.unwrap_or("-")));
        }
        fn sink(&self) -> Option<Arc<dyn NotificationSink>> {
            Some(Arc::clone(&self.packets) as Arc<dyn NotificationSink>)
        }
        fn emit(&self, _bits: u32) {}
        fn may_auto_connect(&self) -> bool {
            !self.remote.load(Ordering::SeqCst)
        }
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
            link: Tuning {
                resend: vec![ms(30), ms(60), ms(120)],
                hello_interval: ms(400),
                degraded_after: ms(700),
                offline_after: ms(1500),
                reclaim_after: ms(1000),
                liveness_check: ms(50),
                ..Tuning::default()
            },
            retry_every: ms(150),
            retry_for: ms(3000),
            cooldown: ms(500),
            answer_fresh: ms(3000),
            return_window: ms(400),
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
        assert_eq!(r.host.log()[0], "attach AAAA000000000001 wifi");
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

    // ── Bluetooth, moves between links, automatic connects ──

    /// The fake device again, reached by a second path that says it is BLE.
    struct FakeBle {
        dev: SocketAddrV4,
        /// In range.
        here: AtomicBool,
        open: bool,
        up: Arc<AtomicBool>,
        connects: AtomicU64,
    }

    struct FakeBleSource {
        to: SocketAddrV4,
        up: Arc<AtomicBool>,
    }

    /// A path to the fake device at `to` that says it is Bluetooth.
    pub(crate) fn ble_source(to: SocketAddrV4) -> Arc<dyn crate::wifi::carrier::CarrierSource> {
        Arc::new(FakeBleSource { to, up: Arc::new(AtomicBool::new(true)) })
    }

    /// A UDP path that breaks for good when `up` goes false, as BLE does.
    struct FakeBleCarrier {
        udp: crate::wifi::carrier::UdpCarrier,
        up: Arc<AtomicBool>,
    }

    impl crate::wifi::carrier::Carrier for FakeBleCarrier {
        fn open(&mut self, sink: crate::wifi::carrier::CarrierSink) -> Result<(), String> {
            let (s, up) = (Arc::clone(&sink), Arc::clone(&self.up));
            std::thread::spawn(move || {
                use crate::wifi::carrier::CarrierEvent;
                if !up.load(Ordering::SeqCst) || !s(CarrierEvent::Opened) {
                    s(CarrierEvent::Lost);
                    return;
                }
                while up.load(Ordering::SeqCst) {
                    if Arc::strong_count(&s) == 1 {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                s(CarrierEvent::Lost);
            });
            let up = Arc::clone(&self.up);
            self.udp.open(Arc::new(move |e| if up.load(Ordering::SeqCst) { sink(e) } else { true }))
        }
        fn send(&mut self, m: &[u8]) -> bool {
            !self.up.load(Ordering::SeqCst) || self.udp.send(m)
        }
        fn close(&mut self) {
            self.udp.close();
        }
    }

    impl crate::wifi::carrier::CarrierSource for FakeBleSource {
        fn name(&self) -> String {
            "fake ble".into()
        }
        fn carrier(&self) -> Box<dyn crate::wifi::carrier::Carrier> {
            Box::new(FakeBleCarrier { udp: crate::wifi::carrier::UdpCarrier::new_from(self.to, Ipv4Addr::new(127, 0, 0, 2)), up: Arc::clone(&self.up) })
        }
        fn link_kind(&self) -> crate::transport::LinkKind {
            crate::transport::LinkKind::Ble
        }
        fn own_source(&self) -> u8 {
            11
        }
        fn max_set(&self) -> usize {
            400
        }
        fn connect_window(&self) -> Duration {
            Duration::from_millis(500)
        }
    }

    impl BleLinks for FakeBle {
        fn reachable(&self) -> Vec<Reachable> {
            if !self.here.load(Ordering::SeqCst) {
                return Vec::new();
            }
            vec![Reachable { serial: SN.into(), name: Some("Kitchen".into()), held_by: None, open_mode: self.open, rssi: Some(-50) }]
        }
        fn options(&self, serial: &str) -> Option<ConnectOptions> {
            let mut o = ConnectOptions::new("", 0);
            o.serial = Some(serial.into());
            o.token = TOKEN.to_vec();
            o.tuning = Tuning { resend: vec![Duration::from_millis(60), Duration::from_millis(120)], single_flight: true, ..crate::ble::tuning() };
            o.via = Some(Arc::new(FakeBleSource { to: self.dev, up: Arc::clone(&self.up) }));
            Some(o)
        }
        fn connect(&self, o: ConnectOptions) -> Result<Arc<WifiTransport>, ConnectError> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            WifiTransport::connect(o)
        }
        fn radio(&self) -> RadioState {
            RadioState::PoweredOn
        }
    }

    impl Rig {
        fn with_ble(&self) -> Arc<FakeBle> {
            let b = Arc::new(FakeBle {
                dev: self.dev.addr(),
                here: AtomicBool::new(true),
                open: self.open,
                up: Arc::new(AtomicBool::new(true)),
                connects: AtomicU64::new(0),
            });
            self.c.set_ble(Some(Arc::clone(&b) as Arc<dyn BleLinks>));
            b
        }
        /// Off the Wi-Fi list: not seen there, and no address on record.
        fn off_wifi(&self) {
            self.c.discovery().forget_all();
            let mut rec = self.c.records().get(SN).unwrap();
            rec.last_host = None;
            self.c.records().put(rec).unwrap();
        }
        fn answers(&self) {
            self.see(None);
            self.c.discover_answered(&self.c.sighting(SN).unwrap().advert);
        }
        fn attached(&self, last: &str) {
            self.wait(last, |r| r.host.log().last().map(String::as_str) == Some(last));
        }
        fn link(&self) -> String {
            self.c.status_json()["link"].as_str().unwrap().to_string()
        }
        /// Every reply lost from here on; the present links go offline soon.
        fn wifi_dies(&self) {
            self.dev.faults().deaf_to = Some(Ipv4Addr::LOCALHOST);
        }
    }

    const ON_WIFI: &str = "attach AAAA000000000001 wifi";
    const ON_BLE: &str = "attach AAAA000000000001 ble";

    /// macOS testUSBUnplugIsADetachEvenWithALiveWiFiPath.
    #[test]
    fn losing_usb_is_a_disconnect() {
        let r = rig();
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        r.dev.clear_received();
        r.c.usb_changed(vec![], None);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!r.c.is_busy() && r.host.log().is_empty() && r.dev.received().is_empty());
        assert_eq!(r.link(), "usb");
        assert!(r.c.notice().is_none() && r.c.status_json()["error"].is_null());
        assert!(matches!(r.c.share_state(None), WifiShare::Idle));
        // It comes back as any idle device does, once it answers.
        r.answers();
        r.attached(ON_WIFI);
        assert_eq!(r.c.status_json()["auto"], true);
        assert!(r.c.notice().is_none(), "no handover");
    }

    /// macOS testLinkOrderIsWiFiThenBluetooth and
    /// testTheDeviceListShowsABluetoothOnlyUnitAsBluetooth.
    #[test]
    fn wifi_comes_before_bluetooth_and_a_quiet_address_last() {
        let r = rig();
        let ble = r.with_ble();
        assert_eq!(r.c.links_for(SN), [LinkKind::Wifi, LinkKind::Ble]);
        assert_eq!(r.c.routes().len(), 1);
        assert_eq!(r.c.routes()[0].link, LinkKind::Wifi);
        r.c.discovery().forget_all();
        assert_eq!(r.c.links_for(SN), [LinkKind::Ble, LinkKind::Wifi]);
        let route = &r.c.routes()[0];
        assert_eq!((route.link.clone(), route.adopted), (LinkKind::Ble, true));
        assert_eq!(route.to_json()["label"], "via Bluetooth");
        ble.here.store(false, Ordering::SeqCst);
        assert_eq!(r.c.links_for(SN), [LinkKind::Wifi]);
        assert!(r.c.routes().is_empty());
    }

    #[test]
    fn a_pick_over_bluetooth_says_so() {
        let r = rig();
        let ble = r.with_ble();
        r.off_wifi();
        assert!(r.c.select(SN));
        r.attached(ON_BLE);
        assert_eq!(r.link(), "ble");
        assert_eq!(r.c.status_json()["auto"], false);
        assert!(r.c.status_json()["wifi_host"].is_null());
        assert!(matches!(r.c.share_state(r.c.active_transport().as_ref()), WifiShare::Driving { .. }));
        // Gone at once, and no other link: lost, with Bluetooth's words.
        ble.here.store(false, Ordering::SeqCst);
        ble.up.store(false, Ordering::SeqCst);
        r.wait("lost", |r| r.c.status_json()["error"] == BLE_LOST_MESSAGE);
        assert_eq!(r.c.status_json()["liveness_message"], BLE_LOST_MESSAGE);
        assert!(matches!(r.c.share_state(r.c.active_transport().as_ref()), WifiShare::Idle));
        // In range again: attached afresh, as macOS does after a drop.
        ble.up.store(true, Ordering::SeqCst);
        ble.here.store(true, Ordering::SeqCst);
        r.wait("back", |r| r.host.log() == [ON_BLE, ON_BLE]);
        r.wait("available", |r| r.c.status_json()["available"] == true);
        assert!(r.c.notice().is_none(), "the same link again is no news");
        assert!(r.c.status_json()["error"].is_null());
    }

    /// A second device, adopted, that `holder` has; nothing answers for it.
    fn another_held_device(r: &Rig) {
        const OTHER: &str = "BBBB000000000002";
        r.c.tokens.set(OTHER, &TOKEN).unwrap();
        r.c.discovery().inject(Advert {
            source: AdvertSource::Discover,
            serial: Some(OTHER.into()),
            mac: None,
            host: "127.0.0.1".into(),
            port: 9,
            platform: None,
            firmware: None,
            vendor_major: None,
            wire_version: None,
            name: Some("Bedroom".into()),
            token_provisioned: Some(true),
            instance: None,
            control: Some(ControlAdvert { open_mode: false, holder: Some(wire::Holder { client_id: [9; 8], name: "Studio".into() }) }),
        });
    }

    /// Picking a device someone else has says so, and says nothing of the
    /// one in use: it stays connected, shared, and looked after.
    #[test]
    fn a_held_pick_does_not_touch_the_device_in_use() {
        let r = rig();
        r.c.select(SN);
        r.attached(ON_WIFI);
        another_held_device(&r);
        assert!(r.c.select("BBBB000000000002"));
        let st = r.c.status_json();
        assert_eq!(st["serial"], SN);
        assert!(st["access_problem"].is_null() && st["access_message"].is_null(), "{st}");
        assert_eq!(st["available"], true);
        assert_eq!(st["conflict"]["serial"], "BBBB000000000002");
        assert_eq!(st["conflict"]["message"], "Bedroom is in use by Studio.");
        assert!(matches!(r.c.share_state(r.c.active_transport().as_ref()), WifiShare::Driving { .. }), "still shared");
        // Its own access news does not clear the other's.
        let conn = r.c.state.lock().unwrap().active.as_ref().unwrap().conn;
        r.c.link_event(conn, WifiEvent::Access(None));
        assert_eq!(r.c.status_json()["conflict"]["serial"], "BBBB000000000002");
        // Going quiet is still noticed and dealt with.
        r.wifi_dies();
        r.wait("lost", |r| r.c.status_json()["error"] == WIFI_LOST_MESSAGE);
        assert_eq!(r.c.status_json()["available"], false);
    }

    /// The device in use picked again: the matter of the other one is over.
    #[test]
    fn picking_the_device_in_use_again_ends_the_conflict() {
        let r = rig();
        r.c.select(SN);
        r.attached(ON_WIFI);
        another_held_device(&r);
        r.c.select("BBBB000000000002");
        assert!(r.c.select(SN));
        assert!(r.c.status_json()["conflict"].is_null());
        assert_eq!(r.host.log().len(), 1, "not connected again");
    }

    #[test]
    fn take_control_of_an_unreachable_device_says_so_and_is_forgotten() {
        let r = rig();
        assert!(!r.c.take_control("CCCC000000000003"));
        assert_eq!(r.c.status_json()["error"], WIFI_UNREACHABLE_MESSAGE);
        assert!(r.c.state.lock().unwrap().take_next.is_empty(), "no later connect takes");
    }

    /// macOS `dropWiFi` and its retry: a device that went out of reach is
    /// not connected, and is read afresh when it answers again.
    #[test]
    fn a_lost_device_is_attached_afresh_when_it_returns() {
        let r = rig();
        r.c.select(SN);
        r.attached(ON_WIFI);
        let t = r.c.active_transport().unwrap();
        r.dev.faults().silent = true;
        r.wait("lost", |r| r.c.status_json()["error"] == WIFI_LOST_MESSAGE);
        assert!(!t.is_connected());
        assert_eq!(r.host.log().len(), 1);
        r.dev.faults().silent = false;
        r.wait("back", |r| r.host.log().len() > 1);
        assert_eq!(r.host.log(), [ON_WIFI, ON_WIFI], "a new attachment, not in place");
        r.wait("available", |r| r.c.status_json()["available"] == true);
        assert!(t.is_connected());
        assert!(r.c.status_json()["error"].is_null());
    }

    /// The UI thread lets go of a device: it does not wait out a tick.
    #[test]
    fn letting_go_of_a_device_is_quick() {
        let r = rig();
        r.c.select(SN);
        r.attached(ON_WIFI);
        let t = r.c.active_transport().unwrap();
        // Early in a wait of its ticker.
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let started = Instant::now();
        r.c.disconnect();
        assert!(started.elapsed() < Duration::from_millis(60), "{:?}", started.elapsed());
        assert!(!t.is_connected());
    }

    #[test]
    fn a_failed_pick_names_the_link() {
        let r = rig();
        let ble = r.with_ble();
        r.off_wifi();
        ble.up.store(false, Ordering::SeqCst);
        assert!(r.c.select(SN));
        r.wait("failed", |r| r.c.status_json()["error"] == BLE_UNREACHABLE_MESSAGE);
        assert!(r.host.log().is_empty());
        assert!(!r.c.is_busy());
    }

    /// macOS testWiFiDropHandsOverToBluetooth.
    #[test]
    fn a_lost_wifi_link_continues_over_bluetooth_in_place() {
        let r = rig();
        r.with_ble();
        assert!(r.c.select(SN));
        r.attached(ON_WIFI);
        let generation = r.host.generations.lock().unwrap()[0];
        r.wifi_dies();
        r.c.discovery().forget_all();
        let gone_out = r.c.active_transport().unwrap();
        r.wait("moving", |r| r.c.status_json()["moving"] == true || r.link() == "ble");
        r.attached("attach AAAA000000000001 ble in place");
        assert_eq!(r.host.generations.lock().unwrap().last(), Some(&generation));
        r.wait("notice", |r| r.c.notice().as_deref() == Some(ON_BLUETOOTH_NOTICE));
        assert!(r.c.status_json()["error"].is_null());
        assert!(!gone_out.is_connected(), "the old link is closed");
        assert!(matches!(r.c.share_state(r.c.active_transport().as_ref()), WifiShare::Driving { .. }));
    }

    /// The hub keeps the device's place while the other link is tried.
    #[test]
    fn a_device_changing_links_keeps_the_hubs_slot() {
        let r = rig();
        let ble = r.with_ble();
        r.c.select(SN);
        r.attached(ON_WIFI);
        r.dev.faults().silent = true;
        r.c.discovery().forget_all();
        r.wait("moving", |r| matches!(r.c.share_state(r.c.active_transport().as_ref()), WifiShare::Moving { ref serial } if serial == SN));
        assert!(r.c.is_busy(), "no hub is picked meanwhile");
        r.wait("lost", |r| r.c.status_json()["error"] == WIFI_LOST_MESSAGE);
        assert!(matches!(r.c.share_state(r.c.active_transport().as_ref()), WifiShare::Idle));
        // The grace over, the slot is emptied.
        ble.here.store(false, Ordering::SeqCst);
        r.attached("detach -");
        assert!(r.c.active_serial().is_none());
    }

    /// macOS testWiFiAnsweringMovesOffBluetoothAfterWiFiHasControl.
    #[test]
    fn a_device_on_bluetooth_that_answers_on_wifi_moves_there() {
        let r = rig();
        r.with_ble();
        r.off_wifi();
        assert!(r.c.select(SN));
        r.attached(ON_BLE);
        let old = r.c.active_transport().unwrap();
        r.dev.model().sets.clear();
        // Writes made during the move reach the device, in order, once.
        let vol = &crate::registry::vc::ROUTE::MASTER_VOLUME;
        r.answers();
        for v in 0..20u8 {
            let t = r.c.active_transport().unwrap();
            t.exec_queued(&crate::transport::CmdRequest::set(vol, 0, &[v, 0, 0, 0]), Box::new(|_| {}));
            std::thread::sleep(Duration::from_millis(5));
        }
        r.attached("attach AAAA000000000001 wifi in place");
        r.wait("notice", |r| r.c.notice().as_deref() == Some(BACK_ON_WIFI_NOTICE));
        assert_eq!(r.link(), "wifi");
        r.wait("last write", |r| r.dev.model().sets.last().is_some_and(|s| s.2[0] == 19));
        let sent: Vec<u8> = r.dev.model().sets.iter().filter(|s| s.0 == vol.id).map(|s| s.2[0]).collect();
        assert!(sent.windows(2).all(|w| w[0] < w[1]), "{sent:?}");
        r.wait("old closed", |_| !old.is_connected());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(r.dev.holder().map(|h| h.2), Some(r.c.identity().name.clone()), "Wi-Fi keeps control");
        assert!(r.c.status_json()["access_problem"].is_null());
    }

    #[test]
    fn a_move_to_wifi_that_fails_stays_on_bluetooth_for_a_while() {
        let r = rig();
        let ble = r.with_ble();
        r.off_wifi();
        r.c.select(SN);
        r.attached(ON_BLE);
        // DISCOVER answers from an address where nothing takes requests.
        let nobody = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        r.see(None);
        let mut a = r.c.sighting(SN).unwrap().advert;
        a.port = nobody.local_addr().unwrap().port();
        r.c.discovery().forget_all();
        r.c.discovery().inject(a.clone());
        r.c.discover_answered(&a);
        std::thread::sleep(Duration::from_millis(100));
        r.c.discover_answered(&a);
        r.wait("given up", |r| r.c.state.lock().unwrap().upgrade_failed.contains_key(SN));
        assert_eq!((r.link().as_str(), r.host.log().len()), ("ble", 1));
        assert_eq!(r.c.status_json()["liveness"], "online");
        let t = r.c.active_transport().unwrap();
        assert!(t.exec(&crate::transport::CmdRequest::get(&crate::registry::vc::SYS::SERIAL, 0, 16)).is_ok(), "Bluetooth goes on");
        assert_eq!(ble.connects.load(Ordering::SeqCst), 1);
    }

    /// macOS testUSBReturningWhileOnBluetoothSwitchesBackAndDisconnects.
    #[test]
    fn back_on_usb_from_bluetooth() {
        let r = rig();
        r.with_ble();
        r.off_wifi();
        r.c.select(SN);
        r.attached(ON_BLE);
        r.c.usb_changed(vec![SN.into()], None);
        assert!(r.c.active_serial().is_none());
        assert_eq!(r.host.log()[1], "detach AAAA000000000001");
        assert_eq!(r.c.notice().as_deref(), Some(BACK_ON_USB_NOTICE));
        r.wait("BYE", |r| r.dev.holder().is_none());
        r.wait("notice gone", |r| r.c.notice().is_none());
    }

    #[test]
    fn a_bluetooth_sighting_connects_when_idle() {
        let r = rig();
        r.with_ble();
        r.off_wifi();
        r.c.ble_sighted(SN);
        r.attached(ON_BLE);
    }

    /// macOS testAnOpenUSBBoardBlocksAutoConnect, testTheGateStopsAutoConnect,
    /// and an install.
    #[test]
    fn nothing_is_connected_by_itself_while_something_else_has_the_choice() {
        let r = rig();
        let quiet = |r: &Rig| {
            r.dev.clear_received();
            r.answers();
            std::thread::sleep(Duration::from_millis(80));
            assert!(!r.c.is_busy() && r.host.log().is_empty() && r.dev.received().is_empty());
        };
        r.c.usb_changed(vec!["BBBB000000000002".into()], None);
        quiet(&r);
        r.c.usb_changed(vec![], None);
        r.host.remote.store(true, Ordering::SeqCst);
        quiet(&r);
        r.host.remote.store(false, Ordering::SeqCst);
        r.c.set_installing(true);
        quiet(&r);
        r.c.set_installing(false);
        r.answers();
        r.attached(ON_WIFI);
    }

    /// macOS testUSBPluggedDuringTheAttemptWins.
    #[test]
    fn a_usb_board_arriving_during_an_automatic_connect_wins() {
        let r = rig();
        r.dev.faults().delay_min = Duration::from_millis(30);
        r.dev.faults().delay_max = Duration::from_millis(30);
        r.answers();
        assert!(r.c.is_busy());
        assert!(r.c.status_json()["connecting"].is_null(), "silent");
        r.c.usb_changed(vec!["BBBB000000000002".into()], Some("BBBB000000000002".into()));
        assert!(!r.c.is_busy());
        std::thread::sleep(Duration::from_millis(600));
        assert!(r.host.log().is_empty());
        r.wait("let go", |r| r.dev.holder().is_none());
    }

    /// macOS testABoardAnotherControllerHoldsIsNotContactedAndRaisesNoPrompt,
    /// testABoardThatRefusedThisMacIsNeverAutoConnected.
    #[test]
    fn a_held_or_refusing_device_is_not_connected_by_itself() {
        let r = rig();
        r.see(Some(wire::Holder { client_id: [9; 8], name: "Studio Mac".into() }));
        r.dev.clear_received();
        r.c.discover_answered(&r.c.sighting(SN).unwrap().advert);
        std::thread::sleep(Duration::from_millis(80));
        assert!(r.dev.received().is_empty() && r.c.status_json()["access_problem"].is_null());
        // A token the device does not take: asked once, silently.
        let r = rig();
        r.c.tokens().set(SN, &[1; 8]).unwrap();
        r.answers();
        r.wait("refused", |r| !r.c.is_busy() && r.c.state.lock().unwrap().refused.contains(SN));
        assert!(r.c.status_json()["error"].is_null());
        std::thread::sleep(Duration::from_millis(600));
        r.dev.clear_received();
        r.answers();
        std::thread::sleep(Duration::from_millis(80));
        assert!(r.dev.received().is_empty());
        // Another token: asked again.
        r.c.tokens().set(SN, &TOKEN).unwrap();
        r.c.records_changed();
        r.answers();
        r.attached(ON_WIFI);
    }

    /// A displaced console does not come back by itself either.
    #[test]
    fn a_taken_device_is_not_connected_by_itself() {
        let r = rig();
        r.c.select(SN);
        r.attached(ON_WIFI);
        let other = other_console(&r.dev, true);
        r.wait("taken", |r| r.c.status_json()["access_problem"] == "control_taken");
        r.c.release();
        other.stop();
        r.wait("free", |r| r.dev.holder().is_none());
        r.dev.clear_received();
        r.answers();
        std::thread::sleep(Duration::from_millis(80));
        assert!(r.dev.received().is_empty());
        assert!(r.c.select(SN), "a person may pick it");
        r.wait("attached", |r| r.host.log().len() == 2);
    }

    /// macOS testAFailedAttemptIsSilentAndWaitsOutTheCooldown.
    #[test]
    fn a_failed_automatic_connect_is_silent_and_waits() {
        let r = rig();
        r.dev.faults().silent = true;
        r.answers();
        r.wait("failed", |r| !r.c.is_busy());
        let failed = Instant::now();
        assert!(r.c.status_json()["error"].is_null());
        r.dev.faults().silent = false;
        r.answers();
        assert!(!r.c.is_busy(), "in its pause");
        r.wait("again", |r| {
            r.answers();
            r.c.active_serial().is_some()
        });
        assert!(failed.elapsed() >= Duration::from_millis(450));
    }

    /// macOS testAnOpenModeBoardIsNotTakenUnlessItWasTheLastAttached.
    #[test]
    fn an_open_device_is_connected_by_itself_only_when_it_was_the_last_one() {
        let r = rig_with(None, false);
        r.answers();
        std::thread::sleep(Duration::from_millis(80));
        assert!(!r.c.is_busy() && r.host.log().is_empty());
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        r.c.usb_changed(vec![], None);
        r.answers();
        r.attached(ON_WIFI);
        assert_eq!(r.c.records().last_attached().as_deref(), Some(SN), "kept for the next launch");
    }

    /// macOS testTheLastAttachedBoardIsWaitedForThroughOneMiss.
    #[test]
    fn the_last_device_is_waited_for_through_a_miss_or_two() {
        const OTHER: &str = "0000000000000002";
        let r = rig();
        let other = FakeDevice::start(Model::new(OTHER), Some(TOKEN));
        r.c.tokens().set(OTHER, &TOKEN).unwrap();
        let mut rec = r.c.records().get(SN).unwrap();
        rec.serial = OTHER.into();
        rec.port = other.port();
        r.c.records().put(rec).unwrap();
        r.c.state.lock().unwrap().last_attached = Some(SN.into());
        r.dev.faults().silent = true;
        let both = |r: &Rig| {
            r.see(None);
            let mut a = r.c.sighting(SN).unwrap().advert;
            a.serial = Some(OTHER.into());
            a.port = other.port();
            r.c.discovery().inject(a);
            let mut st = r.c.state.lock().unwrap();
            st.answered.insert(OTHER.into(), Instant::now());
            st.answered.insert(SN.into(), Instant::now());
            drop(st);
            r.c.auto_connect();
        };
        for miss in 1..=PREFERRED_MISSES {
            both(&r);
            assert_eq!(r.c.state.lock().unwrap().connecting.as_ref().map(|c| c.serial.clone()).as_deref(), Some(SN));
            r.wait("miss", |r| !r.c.is_busy());
            assert_eq!(r.c.state.lock().unwrap().auto_failed[SN].1, miss);
            if miss < PREFERRED_MISSES {
                both(&r);
                assert!(!r.c.is_busy(), "waited for");
                std::thread::sleep(Duration::from_millis(520));
            }
        }
        both(&r);
        r.attached("attach 0000000000000002 wifi");
    }

    /// macOS testAClickDuringAnAutoAttemptIsNotUndone.
    #[test]
    fn a_pick_of_the_device_being_connected_keeps_the_attempt() {
        let r = rig();
        r.dev.faults().delay_min = Duration::from_millis(20);
        r.dev.faults().delay_max = Duration::from_millis(20);
        r.answers();
        assert!(r.c.select(SN));
        assert_eq!(r.c.status_json()["connecting"], SN);
        r.attached(ON_WIFI);
        assert_eq!(r.c.status_json()["auto"], false);
        assert_eq!(r.host.log().len(), 1);
    }

    // ── A board waited for (macOS LastBoardWaitTests) ──

    const B: &str = "BBBB000000000002";

    #[test]
    fn an_unplug_waits_for_nothing_and_a_restart_does() {
        let r = rig();
        r.c.usb_changed(vec![SN.into(), B.into()], Some(SN.into()));
        r.c.usb_changed(vec![B.into()], None);
        assert_eq!(r.c.awaited(), None);
        r.c.usb_changed(vec![SN.into(), B.into()], Some(SN.into()));
        r.c.expect_return(SN);
        assert_eq!(r.c.awaited(), None, "still here");
        r.c.usb_changed(vec![], None);
        assert_eq!(r.c.awaited().as_deref(), Some(SN));
        assert_eq!(r.c.status_json()["awaited"], SN);
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        assert_eq!(r.c.awaited(), None);
        // Back once is back: the next unplug is an ordinary one.
        r.c.usb_changed(vec![], None);
        assert_eq!(r.c.awaited(), None);
    }

    #[test]
    fn the_wait_expires_and_a_pick_ends_it() {
        let r = rig();
        r.c.usb_changed(vec![B.into()], Some(B.into()));
        r.c.expect_return(B);
        r.c.usb_changed(vec![], None);
        // Another device answers: it waits, too.
        r.dev.clear_received();
        r.answers();
        std::thread::sleep(Duration::from_millis(80));
        assert!(r.dev.received().is_empty());
        assert_eq!(r.c.awaited().as_deref(), Some(B));
        r.wait("expired", |r| r.c.awaited().is_none());
        r.answers();
        r.attached(ON_WIFI);
        // A pick.
        let r = rig();
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        r.c.expect_return(SN);
        r.c.usb_changed(vec![], None);
        assert!(r.c.awaited().is_some());
        r.c.usb_changed(vec![B.into()], Some(B.into()));
        assert_eq!(r.c.awaited(), None);
    }

    /// The board waited for may come back over the air first.
    #[test]
    fn the_awaited_board_itself_is_connected() {
        let r = rig();
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        r.c.expect_return(SN);
        r.c.usb_changed(vec![], None);
        r.answers();
        r.attached(ON_WIFI);
        assert_eq!(r.c.awaited(), None);
    }

    #[test]
    fn sleep_waits_until_the_wake_and_an_install_while_it_runs() {
        let r = rig();
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        r.c.system_sleep(true);
        r.c.usb_changed(vec![], None);
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(r.c.awaited().as_deref(), Some(SN), "however long the sleep");
        r.c.system_sleep(false);
        assert_eq!(r.c.awaited().as_deref(), Some(SN));
        r.wait("expired", |r| r.c.awaited().is_none());
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        r.c.set_installing(true);
        r.c.usb_changed(vec![], None);
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(r.c.awaited().as_deref(), Some(SN));
        r.c.usb_changed(vec![SN.into()], Some(SN.into()));
        assert_eq!(r.c.awaited(), None);
        r.c.usb_changed(vec![], None);
        assert_eq!(r.c.awaited().as_deref(), Some(SN), "each time it goes");
        r.c.set_installing(false);
        r.wait("over", |r| r.c.awaited().is_none());
    }

    #[test]
    fn rounds_are_quick_only_with_no_device() {
        let r = rig();
        r.c.usb_changed(vec![], None);
        assert!(r.c.discovery().is_fast());
        r.c.usb_changed(vec![B.into()], None);
        assert!(!r.c.discovery().is_fast());
        r.c.usb_changed(vec![], None);
        r.c.select(SN);
        r.attached(ON_WIFI);
        r.wait("slow", |r| !r.c.discovery().is_fast());
        r.c.disconnect();
        assert!(r.c.discovery().is_fast());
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
