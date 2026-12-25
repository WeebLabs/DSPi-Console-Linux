//! Every route to every device, as one list, and which one the core is on.
//! A port of the macOS `CompositeTransport`: local USB boards and devices
//! shared by hubs on the network as a single list; selecting a device
//! routes to whichever transport owns it.
//!
//! The core has one device slot (`DeviceManager`). The composite decides
//! what goes in it and asks its [`Attach`] hook to put it there; the hook
//! (the C ABI layer) takes the core's lock to do so. Everything here runs on
//! the client side's serial queue.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::browser::DiscoveredHub;
use super::conn::LinkClientApi;
use super::network::{NetworkConfig, NetworkTransport, PairingReply, PairingRequest, RemoteDevice, TransportOwner, TransportTuning, PLACEHOLDER_HANDLE};
use super::notices::LinkNotices;
use super::queue::{SerialQueue, TimerHandle};
use super::tokens::TokenStore;
use crate::link::messages::LinkKind;

/// The route id of a board plugged in here.
pub const LOCAL_ROUTE: &str = "local";

/// The route id of a board this computer controls over the air, Wi-Fi or
/// Bluetooth: one route, whichever link it is reached over now.
pub const WIFI_ROUTE: &str = "wifi";

/// What the route menu calls this computer's own wireless link.
pub fn wireless_label(link: &LinkKind) -> &'static str {
    if *link == LinkKind::Ble {
        "via Bluetooth"
    } else {
        "via Wi-Fi"
    }
}

/// This computer's own wireless routes (`crate::wifi`), merged into the list
/// as local entries with `link` Wi-Fi or Bluetooth. The wireless side puts
/// its transport in the core's slot itself.
pub trait WifiRoutes: Send + Sync {
    /// One entry per device, `reason` set when another controller holds it.
    fn entries(&self) -> Vec<DeviceEntry>;
    /// Connecting or changing links: no automatic pick meanwhile.
    fn busy(&self) -> bool;
    /// The device the core is on over the air, and the link.
    fn active_serial(&self) -> Option<String>;
    fn active_link(&self) -> Option<LinkKind> {
        self.active_serial().map(|_| LinkKind::Wifi)
    }
    /// A board this Console expects back (a restart, a wake): it stays
    /// listed, and nothing else is picked automatically meanwhile.
    fn awaited(&self) -> Option<String> {
        None
    }
    /// Whether there is a link to try `serial` over.
    fn reachable(&self, _serial: &str) -> bool {
        true
    }
    fn select(&self, serial: &str) -> bool;
    /// Take Control of `serial` from whoever holds it.
    fn take_control(&self, serial: &str) -> bool;
    /// Another device or route takes the core's slot.
    fn release(&self);
}

/// The hub a remote entry goes through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubRef {
    pub hub_id: String,
    pub hub_name: String,
    pub handle: u8,
    /// From the hub's TXT `kind`; None when unknown (a hub whose session is
    /// up while discovery has lost sight of it).
    pub kind: Option<String>,
}

impl HubRef {
    /// The word in a route label: "via Kitchen (Hub)".
    pub fn route_word(&self) -> &'static str {
        if self.kind.as_deref() == Some("bridge") {
            "Bridge"
        } else {
            "Hub"
        }
    }
}

/// One way to reach a board (macOS `DSPiDevice`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEntry {
    pub serial: String,
    /// Set for a device reached through a hub; None for local USB.
    pub hub: Option<HubRef>,
    /// The hub-stored friendly name.
    pub remote_name: Option<String>,
    /// How this entry's end reaches the board.
    pub link: Option<LinkKind>,
    /// Why it cannot be driven (offline at its hub, held by another).
    pub reason: Option<String>,
    pub online: bool,
    /// Every route to the board, default first, when there is more than one.
    pub routes: Vec<DeviceEntry>,
}

impl DeviceEntry {
    pub fn local(serial: &str) -> DeviceEntry {
        DeviceEntry { serial: serial.into(), hub: None, remote_name: None, link: Some(LinkKind::Usb), reason: None, online: true, routes: vec![] }
    }

    fn remote(d: &RemoteDevice, kind: Option<String>) -> DeviceEntry {
        DeviceEntry {
            serial: d.serial.clone(),
            hub: Some(HubRef { hub_id: d.hub_id.clone(), hub_name: d.hub_name.clone(), handle: d.handle, kind }),
            remote_name: d.name.clone(),
            link: d.link.clone(),
            reason: d.reason.clone(),
            online: d.online,
            routes: vec![],
        }
    }

    /// This computer's own link to it is over the air.
    fn is_wireless(&self) -> bool {
        self.hub.is_none() && self.link.as_ref().is_some_and(LinkKind::is_wireless)
    }

    /// "local", "wifi" or the hub id.
    pub fn route_id(&self) -> &str {
        match &self.hub {
            Some(h) => h.hub_id.as_str(),
            None if self.is_wireless() => WIFI_ROUTE,
            None => LOCAL_ROUTE,
        }
    }

    /// The board's name without any route.
    pub fn base_name(&self) -> String {
        match &self.remote_name {
            Some(n) if !n.is_empty() => n.clone(),
            _ => {
                let tail: String = self.serial.chars().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
                format!("DSPi ({tail})")
            }
        }
    }

    pub fn display_name(&self) -> String {
        match &self.hub {
            Some(h) => format!("{} via {}", self.base_name(), h.hub_name),
            None => self.base_name(),
        }
    }

    /// How this entry reaches the board, as a route submenu lists it.
    pub fn route_label(&self) -> String {
        match &self.hub {
            None => match &self.link {
                Some(l) if l.is_wireless() => wireless_label(l).into(),
                _ => "via USB (Direct)".into(),
            },
            Some(h) => format!("via {} ({})", h.hub_name, h.route_word()),
        }
    }

    fn route_json(&self) -> Value {
        json!({
            "route_id": self.route_id(),
            "label": self.route_label(),
            "kind": match &self.hub { None if self.is_wireless() => self.link.as_ref().map_or("wifi", LinkKind::as_str), None => "usb", Some(h) if h.kind.as_deref() == Some("bridge") => "bridge", Some(_) => "hub" },
            "hub_id": self.hub.as_ref().map(|h| h.hub_id.clone()),
            "hub_name": self.hub.as_ref().map(|h| h.hub_name.clone()),
            "handle": self.hub.as_ref().map(|h| h.handle),
            "known": self.hub.as_ref().is_none_or(|h| h.handle != PLACEHOLDER_HANDLE),
            "online": self.online,
            "reason": self.reason,
        })
    }

    pub fn to_json(&self, selected: Option<(&str, &str)>) -> Value {
        let mut v = self.route_json();
        let o = v.as_object_mut().unwrap();
        o.insert("serial".into(), json!(self.serial));
        o.insert("name".into(), json!(self.base_name()));
        o.insert("display_name".into(), json!(self.display_name()));
        o.insert("remote".into(), json!(self.hub.is_some()));
        o.insert("selected".into(), json!(selected.is_some_and(|(s, _)| s == self.serial)));
        o.insert("selected_route".into(), json!(selected.filter(|(s, _)| *s == self.serial).map(|(_, r)| r)));
        o.insert("routes".into(), Value::Array(self.routes.iter().map(DeviceEntry::route_json).collect()));
        v
    }
}

/// One entry per board, carrying every route to it in `routes` when there
/// is more than one. The entry itself is the default route: this machine's
/// own link, then a hub with a session up, then one known only from its TXT
/// record (handle unknown, and it may be stale). Within a rank, hub order
/// wins (browsed hubs by name, then typed ones). `pinned` is the remote the
/// core is on: it stays listed while its hub cannot be reached.
pub fn merge_routes(
    local: &[DeviceEntry],
    hubs: &[DiscoveredHub],
    connected: &HashMap<String, Vec<RemoteDevice>>,
    pinned: Option<&RemoteDevice>,
) -> Vec<DeviceEntry> {
    let mut order: Vec<String> = Vec::new();
    let mut routes: HashMap<String, Vec<(u8, DeviceEntry)>> = HashMap::new();
    let mut add = |d: DeviceEntry, rank: u8| {
        let list = routes.entry(d.serial.clone()).or_insert_with(|| {
            order.push(d.serial.clone());
            Vec::new()
        });
        if list.iter().any(|(_, e)| e.route_id() == d.route_id()) {
            return;
        }
        list.push((rank, d));
    };
    for d in local {
        // An entry another controller holds goes behind every hub.
        add(d.clone(), if d.reason.is_some() { 3 } else { 0 });
    }
    let mut listed = HashSet::new();
    for hub in hubs {
        let kind = Some(hub.kind.clone());
        match connected.get(&hub.id).filter(|d| !d.is_empty()) {
            Some(devices) => {
                for d in devices {
                    add(DeviceEntry::remote(d, kind.clone()), 1);
                }
                listed.insert(hub.id.clone());
            }
            None => {
                // Not connected yet: what the TXT record advertises.
                for serial in &hub.serials {
                    add(
                        DeviceEntry {
                            serial: serial.clone(),
                            hub: Some(HubRef { hub_id: hub.id.clone(), hub_name: hub.name.clone(), handle: PLACEHOLDER_HANDLE, kind: kind.clone() }),
                            remote_name: None,
                            link: None,
                            reason: None,
                            online: true,
                            routes: vec![],
                        },
                        2,
                    );
                }
            }
        }
    }
    // A session that is up lists its devices whether or not discovery shows
    // the hub right now: the device being driven must not vanish.
    let mut rest: Vec<_> = connected.iter().filter(|(id, _)| !listed.contains(*id)).collect();
    rest.sort_by(|a, b| a.0.cmp(b.0));
    for (_, devices) in rest {
        for d in devices {
            add(DeviceEntry::remote(d, None), 1);
        }
    }
    if let Some(p) = pinned {
        add(DeviceEntry::remote(p, None), 4);
    }
    order
        .into_iter()
        .map(|serial| {
            let mut all = routes.remove(&serial).unwrap();
            // Stable: hub order survives within a rank.
            all.sort_by_key(|(rank, _)| *rank);
            let list: Vec<DeviceEntry> = all.into_iter().map(|(_, e)| e).collect();
            let mut entry = list[0].clone();
            entry.routes = if list.len() > 1 { list } else { vec![] };
            entry
        })
        .collect()
}

/// What the core's device slot should hold.
#[derive(Clone)]
pub enum Attach {
    /// The local side: no remote attached. `reopen` is the USB board to
    /// open again, when there was one before the remote took over.
    Local { reopen: Option<String> },
    /// This transport, bound to `serial`.
    Remote { transport: Arc<NetworkTransport>, serial: String },
}

pub type AttachHook = Arc<dyn Fn(Attach) + Send + Sync>;

/// What the composite tells the UI layer.
pub trait CompositeEvents: Send + Sync {
    /// The merged device list or the active device's state changed.
    fn devices_changed(&self);
    /// The core's device slot changed (another device or route).
    fn selection_changed(&self);
    /// A pairing prompt was asked for or answered.
    fn pairing_changed(&self);
    /// The browser should look the hub's address up again.
    fn hub_unreachable(&self, hub_id: &str);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Active {
    Local,
    Remote(String),
}

/// A switch to a remote that has not connected yet, and where it came from:
/// cancelling its pairing prompt goes back there.
struct PendingSwitch {
    to: String,
    previous: Active,
    previous_serial: Option<String>,
    previous_auto_selected: bool,
}

/// A pairing prompt waiting for the UI.
pub struct PendingPrompt {
    pub id: u64,
    pub request: PairingRequest,
    reply: PairingReply,
}

struct State {
    remotes: HashMap<String, Arc<NetworkTransport>>,
    known_hubs: Vec<DiscoveredHub>,
    active: Active,
    /// Local boards (serials) as last reported.
    local_devices: Vec<String>,
    /// The USB board the core has open, if any.
    local_selected: Option<String>,
    autoselecting: bool,
    /// The active remote was picked by the composite, not the user: it
    /// yields to a local board that is opened.
    remote_was_auto_selected: bool,
    /// Hubs an automatic pick gave up on because they wanted a PIN.
    declined_auto_select: HashSet<String>,
    pending_switch: Option<PendingSwitch>,
    prune_since: HashMap<String, Instant>,
    prune_check: Option<TimerHandle>,
    merged: Vec<DeviceEntry>,
    prompts: Vec<PendingPrompt>,
    next_prompt: u64,
    error: Option<String>,
}

pub struct CompositeConfig {
    pub client_name: String,
    pub ui_thread: Option<std::thread::ThreadId>,
    pub transport_tuning: TransportTuning,
    /// How long a hub must stay off the browse list with its session down
    /// before its transport is dropped.
    pub prune_grace: Duration,
}

pub type ClientFactory = Arc<dyn Fn() -> Arc<dyn LinkClientApi> + Send + Sync>;

pub struct Composite {
    queue: SerialQueue,
    tokens: Arc<TokenStore>,
    notices: Arc<LinkNotices>,
    make_client: ClientFactory,
    config: CompositeConfig,
    attach: Mutex<Option<AttachHook>>,
    events: Mutex<Option<Arc<dyn CompositeEvents>>>,
    wifi: Mutex<Option<Arc<dyn WifiRoutes>>>,
    state: Mutex<State>,
    weak: Weak<Composite>,
}

impl Composite {
    pub fn new(queue: SerialQueue, tokens: Arc<TokenStore>, notices: Arc<LinkNotices>, make_client: ClientFactory, config: CompositeConfig) -> Arc<Composite> {
        Arc::new_cyclic(|weak| Composite {
            queue,
            tokens,
            notices,
            make_client,
            config,
            attach: Mutex::new(None),
            events: Mutex::new(None),
            wifi: Mutex::new(None),
            state: Mutex::new(State {
                remotes: HashMap::new(),
                known_hubs: Vec::new(),
                active: Active::Local,
                local_devices: Vec::new(),
                local_selected: None,
                autoselecting: false,
                remote_was_auto_selected: false,
                declined_auto_select: HashSet::new(),
                pending_switch: None,
                prune_since: HashMap::new(),
                prune_check: None,
                merged: Vec::new(),
                prompts: Vec::new(),
                next_prompt: 1,
                error: None,
            }),
            weak: weak.clone(),
        })
    }

    pub fn set_attach_hook(&self, hook: Option<AttachHook>) {
        *self.attach.lock().unwrap() = hook;
    }

    pub fn set_events(&self, events: Option<Arc<dyn CompositeEvents>>) {
        *self.events.lock().unwrap() = events;
    }

    fn events(&self) -> Option<Arc<dyn CompositeEvents>> {
        self.events.lock().unwrap().clone()
    }

    pub fn set_wifi_routes(&self, wifi: Option<Arc<dyn WifiRoutes>>) {
        *self.wifi.lock().unwrap() = wifi;
    }

    fn wifi(&self) -> Option<Arc<dyn WifiRoutes>> {
        self.wifi.lock().unwrap().clone()
    }

    fn wifi_active(&self) -> Option<String> {
        self.wifi().and_then(|w| w.active_serial())
    }

    /// The Wi-Fi routes or their state changed.
    pub fn wifi_changed(&self) {
        self.recompute();
    }

    /// The core is on a remote a person picked: nothing else is connected
    /// automatically.
    pub fn is_remote_picked(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.active != Active::Local && !s.remote_was_auto_selected
    }

    /// The wireless side put a device in the core's slot on its own: a
    /// remote that was there was picked automatically, and yields.
    pub fn local_took_over(&self) {
        let yielded = {
            let mut s = self.state.lock().unwrap();
            s.pending_switch = None;
            s.remote_was_auto_selected = false;
            std::mem::replace(&mut s.active, Active::Local) != Active::Local
        };
        if yielded {
            if let Some(e) = self.events() {
                e.selection_changed();
            }
        }
    }

    fn do_attach(&self, a: Attach) {
        let hook = self.attach.lock().unwrap().clone();
        if let Some(h) = hook {
            h(a);
        }
        if let Some(e) = self.events() {
            e.selection_changed();
        }
    }

    // ── Reads (any thread) ──

    pub fn devices(&self) -> Vec<DeviceEntry> {
        self.state.lock().unwrap().merged.clone()
    }

    /// The active remote transport, if the core is on one.
    pub fn active_remote(&self) -> Option<Arc<NetworkTransport>> {
        let s = self.state.lock().unwrap();
        match &s.active {
            Active::Remote(id) => s.remotes.get(id).cloned(),
            Active::Local => None,
        }
    }

    pub fn remote(&self, hub_id: &str) -> Option<Arc<NetworkTransport>> {
        self.state.lock().unwrap().remotes.get(hub_id).cloned()
    }

    pub fn remotes(&self) -> Vec<Arc<NetworkTransport>> {
        self.state.lock().unwrap().remotes.values().cloned().collect()
    }

    pub fn remote_was_auto_selected(&self) -> bool {
        self.state.lock().unwrap().remote_was_auto_selected
    }

    /// The error a failed selection left, or the active remote's.
    pub fn error(&self) -> Option<String> {
        if let Some(r) = self.active_remote() {
            if let Some(e) = r.error() {
                return Some(e);
            }
        }
        self.state.lock().unwrap().error.clone()
    }

    /// The selection as JSON for the UI.
    pub fn selection_json(&self) -> Value {
        match self.active_remote() {
            Some(t) => {
                let sel = t.selected();
                json!({
                    "remote": true,
                    "serial": sel.as_ref().map(|d| d.serial.clone()),
                    "name": sel.as_ref().and_then(|d| d.name.clone()),
                    "route_id": t.hub_id(),
                    "hub_id": t.hub_id(),
                    "hub_name": t.hub_name(),
                    "handle": sel.as_ref().map(|d| d.handle),
                    "connected": crate::transport::Transport::is_connected(&*t),
                    "auto_selected": self.remote_was_auto_selected(),
                    "error": t.error(),
                    "can_update_firmware": false,
                    "link": sel.as_ref().and_then(|d| d.link.as_ref().map(|l| l.as_str().to_string())),
                })
            }
            None if self.wifi_active().is_some() => json!({
                "remote": false,
                "serial": self.wifi_active(),
                "route_id": WIFI_ROUTE,
                "link": self.wifi().and_then(|w| w.active_link()).unwrap_or(LinkKind::Wifi).as_str(),
                "can_update_firmware": false,
                "error": self.state.lock().unwrap().error,
            }),
            None => {
                // A board expected back stays the selected one.
                let awaited = self.wifi().and_then(|w| w.awaited());
                let s = self.state.lock().unwrap();
                json!({
                    "remote": false,
                    "serial": s.local_selected.clone().or(awaited),
                    "route_id": LOCAL_ROUTE,
                    "can_update_firmware": true,
                    "error": s.error,
                })
            }
        }
    }

    pub fn devices_json(&self) -> Value {
        let selected = match self.active_remote() {
            Some(t) => t.selected().map(|d| (d.serial, t.hub_id().to_string())),
            None => match self.wifi_active() {
                Some(w) => Some((w, WIFI_ROUTE.to_string())),
                None => {
                    let awaited = self.wifi().and_then(|w| w.awaited());
                    self.state.lock().unwrap().local_selected.clone().or(awaited).map(|s| (s, LOCAL_ROUTE.to_string()))
                }
            },
        };
        let sel = selected.as_ref().map(|(s, r)| (s.as_str(), r.as_str()));
        Value::Array(self.devices().iter().map(|d| d.to_json(sel)).collect())
    }

    // ── Local side ──

    /// The local boards and the one the core has open. A board opened while
    /// a remote picked automatically is active takes back over (a USB
    /// firmware flash unplugs it for a moment, and the installer verifies
    /// whichever device the core is on). The core's slot is the truth: a
    /// USB board open means no remote is attached.
    pub fn local_changed(&self, devices: Vec<String>, open: Option<String>, remote_attached: bool) {
        let (yielded, user_took_local) = {
            let mut s = self.state.lock().unwrap();
            s.local_devices = devices;
            s.local_selected = open.clone();
            let remote_active = matches!(s.active, Active::Remote(_));
            if remote_active && !remote_attached {
                // The core left the remote on its own (the UI opened a USB
                // board, or disconnected): the composite follows.
                s.active = Active::Local;
                s.pending_switch = None;
                s.remote_was_auto_selected = false;
                (false, true)
            } else if remote_active && s.remote_was_auto_selected && (open.is_some() || !s.local_devices.is_empty()) {
                // macOS USBDevice opens a board that arrives with nothing
                // selected; here the core leaves that to whoever holds the
                // slot, so the composite opens it.
                s.remote_was_auto_selected = false;
                s.active = Active::Local;
                s.pending_switch = None;
                (true, false)
            } else {
                (false, false)
            }
        };
        if yielded {
            let reopen = open.or_else(|| self.state.lock().unwrap().local_devices.first().cloned());
            self.do_attach(Attach::Local { reopen });
        } else if user_took_local {
            if let Some(e) = self.events() {
                e.selection_changed();
            }
        }
        self.recompute();
    }

    // ── Hubs ──

    /// The browser's current view of the network. A hub with a transport
    /// already is told its current address; a hub that has gone takes its
    /// unconnected transport with it. A typed address that is a hub the
    /// browse also lists is the same hub: the first entry (the browsed one)
    /// wins, so one transport is never fed two addresses.
    pub fn update_hubs(&self, listed: Vec<DiscoveredHub>) {
        let mut ids = HashSet::new();
        let hubs: Vec<DiscoveredHub> = listed.into_iter().filter(|h| !h.is_self && ids.insert(h.id.to_lowercase())).collect();
        let (previous, existing) = {
            let mut s = self.state.lock().unwrap();
            let previous: HashSet<String> = s.known_hubs.iter().map(|h| h.id.clone()).collect();
            s.known_hubs = hubs.clone();
            (previous, s.remotes.clone())
        };
        for hub in &hubs {
            if let (Some(remote), Some(endpoint)) = (existing.get(&hub.id), hub.endpoint()) {
                remote.hub_seen(endpoint, !previous.contains(&hub.id));
            }
        }
        self.prune_remotes();
        self.recompute();
    }

    /// The transport for a hub, connecting on first use.
    fn remote_connecting(&self, hub: &DiscoveredHub) -> Option<Arc<NetworkTransport>> {
        if let Some(r) = self.remote(&hub.id) {
            return Some(r);
        }
        let endpoint = hub.endpoint()?;
        let transport = NetworkTransport::new(
            (self.make_client)(),
            NetworkConfig {
                hub_id: hub.id.clone(),
                hub_name: hub.name.clone(),
                client_name: self.config.client_name.clone(),
                ui_thread: self.config.ui_thread,
                tuning: self.config.transport_tuning,
            },
            Arc::clone(&self.tokens),
            Arc::clone(&self.notices),
            self.queue.clone(),
        );
        let owner: Weak<dyn TransportOwner> = self.weak.clone();
        transport.set_owner(Some(owner));
        self.state.lock().unwrap().remotes.insert(hub.id.clone(), Arc::clone(&transport));
        transport.connect(endpoint);
        Some(transport)
    }

    /// The user cancelled pairing with the hub the core is on: back to the
    /// device it was on before, when that is still reachable; otherwise the
    /// local side, which may have no device.
    fn pairing_cancelled_on(&self, hub_id: &str) {
        let back = {
            let mut s = self.state.lock().unwrap();
            if s.active != Active::Remote(hub_id.to_string()) {
                return;
            }
            let pending = s.pending_switch.take();
            let mut back = (Active::Local, s.local_selected.clone(), false);
            if let Some(p) = pending.filter(|p| p.to == hub_id) {
                let alive = match &p.previous {
                    Active::Local => true,
                    Active::Remote(id) => s.remotes.contains_key(id),
                };
                if alive {
                    back = (p.previous, p.previous_serial, p.previous_auto_selected);
                }
            }
            s.active = back.0.clone();
            s.remote_was_auto_selected = back.0 != Active::Local && back.2;
            back
        };
        match back.0 {
            Active::Local => self.do_attach(Attach::Local { reopen: back.1 }),
            Active::Remote(id) => match (self.remote(&id), back.1) {
                (Some(t), Some(serial)) => self.do_attach(Attach::Remote { transport: t, serial }),
                _ => self.do_attach(Attach::Local { reopen: None }),
            },
        }
        self.recompute();
    }

    /// A remote's socket failed. It reconnects with backoff on its own; the
    /// browser is asked whether the hub moved, and a hub that has also left
    /// the browse list is given up on.
    fn remote_failed(&self, hub_id: &str) {
        if let Some(e) = self.events() {
            e.hub_unreachable(hub_id);
        }
        self.prune_remotes();
        self.recompute();
    }

    /// Drop every transport whose hub has been off the browse list, with no
    /// session up, for the grace period. The active one hands the core back
    /// to the local side.
    fn prune_remotes(&self) {
        let now = Instant::now();
        let (gone, waiting) = {
            let mut s = self.state.lock().unwrap();
            let hub_ids: HashSet<String> = s.known_hubs.iter().map(|h| h.id.clone()).collect();
            let mut gone = Vec::new();
            let ids: Vec<String> = s.remotes.keys().cloned().collect();
            for id in ids {
                let down = s.remotes[&id].is_session_down();
                if hub_ids.contains(&id) || !down {
                    s.prune_since.remove(&id);
                    continue;
                }
                let since = *s.prune_since.entry(id.clone()).or_insert(now);
                if now.duration_since(since) >= self.config.prune_grace {
                    s.prune_since.remove(&id);
                    gone.push(id);
                }
            }
            let mut removed = Vec::new();
            for id in gone {
                if let Some(r) = s.remotes.remove(&id) {
                    removed.push((id, r));
                }
            }
            (removed, !s.prune_since.is_empty())
        };
        if waiting {
            self.schedule_prune_check();
        }
        for (id, remote) in gone {
            log::info!("link client: dropping {} (gone from the network)", remote.hub_name());
            let was_active = {
                let mut s = self.state.lock().unwrap();
                if s.active == Active::Remote(id.clone()) {
                    s.remote_was_auto_selected = false;
                    s.active = Active::Local;
                    s.pending_switch = None;
                    true
                } else {
                    false
                }
            };
            if was_active {
                self.do_attach(Attach::Local { reopen: None });
            }
            remote.disconnect();
            remote.set_owner(None);
        }
    }

    fn schedule_prune_check(&self) {
        let mut s = self.state.lock().unwrap();
        if s.prune_check.is_some() {
            return;
        }
        let w = self.weak.clone();
        s.prune_check = Some(self.queue.after(self.config.prune_grace + Duration::from_millis(50), move || {
            let Some(c) = w.upgrade() else { return };
            c.state.lock().unwrap().prune_check = None;
            c.prune_remotes();
            c.recompute();
        }));
    }

    // ── Device list ──

    fn recompute(&self) {
        let (local, hubs, connected, pinned) = {
            let s = self.state.lock().unwrap();
            let mut local: Vec<DeviceEntry> = s.local_devices.iter().map(|d| DeviceEntry::local(d)).collect();
            if let Some(w) = self.wifi() {
                if let Some(a) = w.awaited().filter(|a| !local.iter().any(|d| d.serial == *a)) {
                    local.push(DeviceEntry { online: false, ..DeviceEntry::local(&a) });
                }
                local.extend(w.entries());
            }
            let connected: HashMap<String, Vec<RemoteDevice>> = s.remotes.iter().map(|(id, r)| (id.clone(), r.remote_devices())).collect();
            let pinned = match &s.active {
                Active::Remote(id) => s.remotes.get(id).and_then(|r| r.selected()),
                Active::Local => None,
            };
            (local, s.known_hubs.clone(), connected, pinned)
        };
        let merged = merge_routes(&local, &hubs, &connected, pinned.as_ref());
        self.state.lock().unwrap().merged = merged.clone();
        if let Some(e) = self.events() {
            e.devices_changed();
        }
        self.auto_select_remote_if_idle(&merged, &hubs);
    }

    /// With only a shared device on the network, pick it when no local board
    /// is present or selected, and only on a hub that will not stop to ask
    /// for a PIN: a pairing prompt nobody asked for at launch is worse than
    /// a click.
    fn auto_select_remote_if_idle(&self, merged: &[DeviceEntry], hubs: &[DiscoveredHub]) {
        let declined = {
            let s = self.state.lock().unwrap();
            if s.autoselecting || s.active != Active::Local || !s.local_devices.is_empty() || s.local_selected.is_some() {
                return;
            }
            // Never during a wireless connect or over a wireless device, nor
            // while a board is expected back.
            if self.wifi().is_some_and(|w| w.busy() || w.active_serial().is_some() || w.awaited().is_some()) {
                return;
            }
            s.declined_auto_select.clone()
        };
        // Any route will do: a board's default may be a PIN hub while a
        // second route to it is open.
        let candidate = merged
            .iter()
            .flat_map(|d| if d.routes.is_empty() { vec![d.clone()] } else { d.routes.clone() })
            .find(|d| {
                let Some(r) = &d.hub else { return false };
                if declined.contains(&r.hub_id) {
                    return false;
                }
                let Some(hub) = hubs.iter().find(|h| h.id == r.hub_id) else { return false };
                hub.auth_mode == "none" || self.tokens.has_token(&hub.id)
            });
        let Some(device) = candidate else { return };
        self.state.lock().unwrap().autoselecting = true;
        self.select_entry(&device, false);
        let mut s = self.state.lock().unwrap();
        s.autoselecting = false;
        s.remote_was_auto_selected = s.active != Active::Local;
    }

    // ── Selecting ──

    /// The user's choice: a remote picked here stays put when a local board
    /// appears. `route_id` "local" or a hub id; None takes the default route.
    /// False when the device or route is not listed.
    pub fn select(&self, serial: &str, route_id: Option<&str>) -> bool {
        let entry = {
            let s = self.state.lock().unwrap();
            s.merged.iter().find(|d| d.serial == serial).and_then(|d| match route_id {
                None => Some(d.clone()),
                Some(r) if d.route_id() == r => Some(d.clone()),
                Some(r) => d.routes.iter().find(|x| x.route_id() == r).cloned(),
            })
        };
        let entry = match (entry, route_id) {
            (Some(e), _) => e,
            // A board plugged in here that the list has not caught up with.
            (None, Some(LOCAL_ROUTE)) => DeviceEntry::local(serial),
            _ => return false,
        };
        let was_auto = {
            let mut s = self.state.lock().unwrap();
            std::mem::replace(&mut s.remote_was_auto_selected, false)
        };
        self.select_entry(&entry, was_auto);
        self.recompute();
        true
    }

    /// The user picked `serial` over this computer's own wireless link, or
    /// (`take`) asked to take control of it. A board in use through a hub is
    /// let go first, so no edit can reach it once the UI shows this one
    /// (macOS `takeWiFiControl`: `attach(to: local)`, then the pick). False,
    /// with everything left as it was, when there is no link to it.
    pub fn pick_wireless(&self, serial: &str, take: bool) -> bool {
        let Some(w) = self.wifi() else { return false };
        let picked = |w: &dyn WifiRoutes| if take { w.take_control(serial) } else { w.select(serial) };
        if !w.reachable(serial) {
            // Nothing to connect to: the wireless side says so.
            return picked(&*w);
        }
        let was_remote = {
            let mut s = self.state.lock().unwrap();
            s.pending_switch = None;
            s.error = None;
            s.remote_was_auto_selected = false;
            std::mem::replace(&mut s.active, Active::Local) != Active::Local
        };
        if was_remote {
            self.do_attach(Attach::Local { reopen: None });
        }
        let ok = picked(&*w);
        self.recompute();
        ok
    }

    fn select_entry(&self, device: &DeviceEntry, previous_auto_selected: bool) {
        if device.is_wireless() {
            self.pick_wireless(&device.serial, false);
            return;
        }
        let wifi = self.wifi();
        // Any other pick ends the wireless link.
        if let Some(w) = wifi {
            w.release();
        }
        let Some(r) = &device.hub else {
            {
                let mut s = self.state.lock().unwrap();
                s.pending_switch = None;
                s.error = None;
                s.active = Active::Local;
            }
            self.do_attach(Attach::Local { reopen: Some(device.serial.clone()) });
            return;
        };
        // A hub with a transport already (its session may be up while
        // discovery has lost sight of it) is used as is.
        let transport = match self.remote(&r.hub_id) {
            Some(t) => t,
            None => {
                let hub = self.state.lock().unwrap().known_hubs.iter().find(|h| h.id == r.hub_id).cloned();
                let Some(hub) = hub else {
                    self.set_error(format!("Hub {} is no longer on the network.", r.hub_name));
                    return;
                };
                match self.remote_connecting(&hub) {
                    Some(t) => t,
                    None => {
                        self.set_error(format!("Hub {} has an address DSPi Console cannot connect to ({}).", r.hub_name, hub.display_address()));
                        return;
                    }
                }
            }
        };
        {
            let mut s = self.state.lock().unwrap();
            s.error = None;
            let switching = s.active != Active::Remote(r.hub_id.clone());
            if switching && !crate::transport::Transport::is_connected(&*transport) {
                let previous_serial = match &s.active {
                    Active::Local => s.local_selected.clone(),
                    Active::Remote(id) => s.remotes.get(id).and_then(|t| t.bound_serial()),
                };
                s.pending_switch =
                    Some(PendingSwitch { to: r.hub_id.clone(), previous: s.active.clone(), previous_serial, previous_auto_selected });
            } else if switching {
                s.pending_switch = None;
            }
            // Re-selecting the active hub keeps any pending switch.
            s.active = Active::Remote(r.hub_id.clone());
        }
        transport.bind(&device.serial);
        // Another device on the same hub is another device for the core too.
        self.do_attach(Attach::Remote { transport, serial: device.serial.clone() });
    }

    fn set_error(&self, e: String) {
        self.state.lock().unwrap().error = Some(e);
        if let Some(ev) = self.events() {
            ev.devices_changed();
        }
    }

    /// The active remote connected: there is no pairing left to cancel.
    fn connected_check(&self, hub_id: &str) {
        let Some(t) = self.remote(hub_id) else { return };
        if crate::transport::Transport::is_connected(&*t) {
            let mut s = self.state.lock().unwrap();
            if s.pending_switch.as_ref().is_some_and(|p| p.to == hub_id) {
                s.pending_switch = None;
            }
        }
    }

    // ── Pairing prompts ──

    /// Prompts waiting for the UI, oldest first.
    pub fn prompts_json(&self) -> Value {
        let s = self.state.lock().unwrap();
        Value::Array(
            s.prompts
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "hub_id": p.request.hub_id,
                        "hub_name": p.request.hub_name,
                        "pin_source": if p.request.pin_source_fixed { "fixed" } else { "window" },
                        "instructions": pairing_instructions(&p.request.hub_name, p.request.pin_source_fixed),
                    })
                })
                .collect(),
        )
    }

    /// The UI's answer to prompt `id`: a PIN (digits kept, at most six) or
    /// None to cancel. False when no such prompt is waiting.
    pub fn answer_prompt(&self, id: u64, pin: Option<&str>) -> bool {
        let prompt = {
            let mut s = self.state.lock().unwrap();
            let Some(i) = s.prompts.iter().position(|p| p.id == id) else { return false };
            s.prompts.remove(i)
        };
        let pin = pin.map(sanitize_pin).filter(|p| !p.is_empty());
        (prompt.reply)(pin);
        if let Some(e) = self.events() {
            e.pairing_changed();
        }
        true
    }

    /// Drop every transport (shutdown).
    pub fn shutdown(&self) {
        let (remotes, prompts) = {
            let mut s = self.state.lock().unwrap();
            if let Some(t) = s.prune_check.take() {
                t.cancel();
            }
            let r: Vec<_> = s.remotes.drain().map(|(_, r)| r).collect();
            (r, std::mem::take(&mut s.prompts))
        };
        drop(prompts);
        for r in remotes {
            r.set_owner(None);
            r.disconnect();
        }
    }
}

/// The prompt's text, worded from the hub's `pin_source` (spec 6.2), in the
/// words the hubs show: a Console hub's Networking page has the button "Pair
/// a New Client" and shows "Enter this code on the new client"; its tray or
/// menu bar shows "Pairing code 123456" (macOS PairingPrompt says "PIN" and
/// "Allow a New Client", the tray item's name, which its Networking page does
/// not have). A bridge has no screen: its fixed PIN is the one it was set up
/// with.
pub fn pairing_instructions(hub_name: &str, pin_source_fixed: bool) -> String {
    if pin_source_fixed {
        format!("Enter the PIN of {hub_name}, the one chosen when the hub was set up.")
    } else {
        format!("Enter the pairing code shown on {hub_name}. On a DSPi Console hub, open Settings > Networking and choose Pair a New Client to show one.")
    }
}

/// The PIN is six digits (spec 6.2); anything else typed is dropped.
pub fn sanitize_pin(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_digit()).take(6).collect()
}

impl TransportOwner for Composite {
    fn changed(&self, hub_id: &str) {
        self.connected_check(hub_id);
        self.recompute();
    }

    fn connection_failed(&self, hub_id: &str) {
        self.remote_failed(hub_id);
    }

    fn pairing_cancelled(&self, hub_id: &str) {
        {
            let mut s = self.state.lock().unwrap();
            if s.remote_was_auto_selected && s.active == Active::Remote(hub_id.to_string()) {
                s.declined_auto_select.insert(hub_id.to_string());
            }
        }
        self.pairing_cancelled_on(hub_id);
    }

    /// A hub picked automatically gives up rather than raise a prompt the
    /// user never asked for, and is not picked on its own again this run.
    fn may_prompt_for_pairing(&self, hub_id: &str) -> bool {
        let s = self.state.lock().unwrap();
        !(s.remote_was_auto_selected && s.active == Active::Remote(hub_id.to_string()))
    }

    /// One prompt per hub at a time; requests from several hubs queue.
    fn prompt_for_pairing(&self, request: PairingRequest, reply: PairingReply) -> bool {
        if self.events().is_none() {
            return false;
        }
        {
            let mut s = self.state.lock().unwrap();
            let id = s.next_prompt;
            s.next_prompt += 1;
            s.prompts.retain(|p| p.request.hub_id != request.hub_id);
            s.prompts.push(PendingPrompt { id, request, reply });
        }
        if let Some(e) = self.events() {
            e.pairing_changed();
        }
        true
    }
}
