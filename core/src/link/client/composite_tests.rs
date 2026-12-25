//! The composite device list over scripted Link clients: a port of the
//! macOS `CompositeTransportTests` (the local side is the core's slot,
//! recorded through the attach hook).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::addr::Endpoint;
use super::browser::DiscoveredHub;
use super::composite::*;
use super::conn::{ClientEvent, ClientObserver, ClientState, CmdCompletion, LinkClientApi, TokenLookup};
use super::conn::ClientError;
use super::network::{RemoteDevice, TransportTuning, PLACEHOLDER_HANDLE};
use super::notices::LinkNotices;
use super::queue::SerialQueue;
use super::tests::wait_until;
use super::tokens::TokenStore;
use crate::link::frames::{CmdRequest, CmdResponse, NotifyFrame, SessionId};
use crate::link::messages::{DeviceInfo, DeviceProtocol, DeviceState, HubInfo, LinkKind, ProtoVersion, SnapshotBody};
use crate::link::policy::Role;
use crate::link::status::LinkStatus;
use crate::transport::{NotificationSink, Transport};

const WAIT: Duration = Duration::from_secs(5);

/// A Link client driven by the test (macOS `LinkClientFake`).
#[derive(Default)]
struct FakeClient {
    observer: Mutex<Option<Arc<dyn ClientObserver>>>,
    state: Mutex<Option<ClientState>>,
    devices: Mutex<Vec<DeviceInfo>>,
    connects: Mutex<Vec<Endpoint>>,
    disconnects: AtomicU32,
    commands: Mutex<Vec<CmdRequest>>,
    pins: Mutex<Vec<String>>,
}

impl FakeClient {
    fn set_state(&self, s: ClientState) {
        *self.state.lock().unwrap() = Some(s.clone());
        let o = self.observer.lock().unwrap().clone();
        if let Some(o) = o {
            o.event(ClientEvent::State(s));
        }
    }
    fn set_devices(&self, d: Vec<DeviceInfo>) {
        *self.devices.lock().unwrap() = d.clone();
        let o = self.observer.lock().unwrap().clone();
        if let Some(o) = o {
            o.event(ClientEvent::Devices(d));
        }
    }
    fn notify(&self, frame: NotifyFrame) {
        let o = self.observer.lock().unwrap().clone();
        if let Some(o) = o {
            o.notify(&frame);
        }
    }
    fn connect_count(&self) -> usize {
        self.connects.lock().unwrap().len()
    }
}

impl LinkClientApi for FakeClient {
    fn set_observer(&self, observer: Option<Arc<dyn ClientObserver>>) {
        *self.observer.lock().unwrap() = observer;
    }
    fn connect(&self, endpoint: &Endpoint, _client_name: &str, _token_lookup: TokenLookup) {
        self.connects.lock().unwrap().push(endpoint.clone());
        self.set_state(ClientState::Connecting);
    }
    fn disconnect(&self) {
        self.disconnects.fetch_add(1, Ordering::SeqCst);
        *self.state.lock().unwrap() = Some(ClientState::Disconnected);
    }
    fn pair(&self, pin: &str, _client_name: &str, _role: Role, completion: Box<dyn FnOnce(Result<String, ClientError>) + Send>) {
        self.pins.lock().unwrap().push(pin.to_string());
        completion(Ok("tok".into()));
        self.set_state(ClientState::Ready);
    }
    fn command(&self, request: CmdRequest, completion: CmdCompletion) {
        let len = request.w_length as usize;
        let tag = request.tag;
        self.commands.lock().unwrap().push(request);
        completion(CmdResponse { tag, status: LinkStatus::OK, payload: vec![0; len] });
    }
    fn snapshot(&self, _handle: u8, completion: Box<dyn FnOnce(Result<SnapshotBody, ClientError>) + Send>) {
        completion(Err(ClientError::NotConnected));
    }
    fn acquire_lock(&self, _h: u8, _r: Option<String>, _t: Option<i64>, completion: Box<dyn FnOnce(Result<(), ClientError>) + Send>) {
        completion(Ok(()));
    }
    fn release_lock(&self, _handle: u8) {}
    fn state(&self) -> ClientState {
        self.state.lock().unwrap().clone().unwrap_or(ClientState::Disconnected)
    }
    fn devices(&self) -> Vec<DeviceInfo> {
        self.devices.lock().unwrap().clone()
    }
    fn hub_info(&self) -> Option<HubInfo> {
        None
    }
    fn hub_proto(&self) -> Option<ProtoVersion> {
        Some(ProtoVersion { major: 1, minor: 3 })
    }
    fn capabilities(&self) -> Vec<String> {
        vec![]
    }
    fn pin_source_is_fixed(&self) -> bool {
        false
    }
    fn last_close_code(&self) -> Option<u16> {
        None
    }
    fn session_id(&self) -> SessionId {
        9
    }
    fn role(&self) -> Option<Role> {
        Some(Role::Control)
    }
}

fn device(handle: i64, serial: &str, name: Option<&str>) -> DeviceInfo {
    let mut d = DeviceInfo::new(handle, serial);
    d.name = name.map(str::to_string);
    d.state = Some(DeviceState::Online);
    d.protocol = Some(DeviceProtocol { major: 1, minor: 0 });
    d
}

fn hub(id: &str, serials: &[&str]) -> DiscoveredHub {
    DiscoveredHub {
        id: id.into(),
        name: "Studio".into(),
        kind: "console".into(),
        auth_mode: "pin".into(),
        device_count: serials.len(),
        serials: serials.iter().map(|s| s.to_string()).collect(),
        path: "/dspi/v1".into(),
        tls: false,
        host: "10.0.0.2".into(),
        port: 11915,
        is_manual: false,
        is_self: false,
    }
}

fn open_bridge() -> DiscoveredHub {
    let mut h = hub("bridge-1", &["REMOTE0000REMOTE"]);
    h.auth_mode = "none".into();
    h
}

#[derive(Default)]
struct Recorder {
    attached: Mutex<Vec<String>>,
    unreachable: Mutex<Vec<String>>,
    pairing: AtomicU32,
}

impl CompositeEvents for Recorder {
    fn devices_changed(&self) {}
    fn selection_changed(&self) {}
    fn pairing_changed(&self) {
        self.pairing.fetch_add(1, Ordering::SeqCst);
    }
    fn hub_unreachable(&self, hub_id: &str) {
        self.unreachable.lock().unwrap().push(hub_id.into());
    }
}

struct Rig {
    queue: SerialQueue,
    tokens: Arc<TokenStore>,
    composite: Arc<Composite>,
    clients: Arc<Mutex<Vec<Arc<FakeClient>>>>,
    rec: Arc<Recorder>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let c = Arc::clone(&self.composite);
        self.queue.sync(move || c.shutdown());
        self.queue.stop();
    }
}

fn rig_with(clients: Vec<Arc<FakeClient>>, grace: Duration) -> Rig {
    let queue = SerialQueue::new("test composite");
    let tokens = Arc::new(TokenStore::in_memory());
    let pool = Arc::new(Mutex::new(clients));
    let made: Arc<Mutex<Vec<Arc<FakeClient>>>> = Arc::default();
    let (p2, m2) = (Arc::clone(&pool), Arc::clone(&made));
    let factory: ClientFactory = Arc::new(move || {
        let c = {
            let mut p = p2.lock().unwrap();
            if p.is_empty() {
                Arc::new(FakeClient::default())
            } else {
                p.remove(0)
            }
        };
        m2.lock().unwrap().push(Arc::clone(&c));
        c as Arc<dyn LinkClientApi>
    });
    let composite = Composite::new(
        queue.clone(),
        Arc::clone(&tokens),
        Arc::new(LinkNotices::default()),
        factory,
        CompositeConfig {
            client_name: "T".into(),
            ui_thread: None,
            transport_tuning: TransportTuning { reconnect_base: Duration::from_secs(30), ..TransportTuning::default() },
            prune_grace: grace,
        },
    );
    let rec = Arc::new(Recorder::default());
    let r2 = Arc::clone(&rec);
    composite.set_attach_hook(Some(Arc::new(move |a: Attach| {
        let s = match a {
            Attach::Local { reopen } => format!("local:{}", reopen.unwrap_or_default()),
            Attach::Remote { transport, serial } => format!("{}:{serial}", transport.hub_id()),
        };
        r2.attached.lock().unwrap().push(s);
    })));
    composite.set_events(Some(rec.clone() as Arc<dyn CompositeEvents>));
    Rig { queue, tokens, composite, clients: made, rec }
}

fn rig() -> Rig {
    rig_with(vec![], Duration::from_secs(10))
}

impl Rig {
    fn on<R: Send + 'static>(&self, f: impl FnOnce(&Composite) -> R + Send + 'static) -> R {
        let c = Arc::clone(&self.composite);
        let r = self.queue.sync(move || f(&c)).unwrap();
        self.settle();
        r
    }
    /// Let what the fake client posted run.
    fn settle(&self) {
        for _ in 0..4 {
            self.queue.flush();
        }
    }
    fn update(&self, hubs: Vec<DiscoveredHub>) {
        self.on(move |c| c.update_hubs(hubs));
    }
    fn local(&self, devices: &[&str], open: Option<&str>) {
        let d: Vec<String> = devices.iter().map(|s| s.to_string()).collect();
        let o = open.map(str::to_string);
        // A USB board open means the core's slot left the remote.
        let attached = o.is_none() && self.is_remote_active();
        self.on(move |c| c.local_changed(d, o, attached));
    }
    fn remote_entry(&self) -> DeviceEntry {
        self.composite.devices().into_iter().find(|d| d.hub.is_some()).expect("a remote device")
    }
    fn select_remote(&self) {
        let e = self.remote_entry();
        assert!(self.on(move |c| c.select(&e.serial, Some(e.route_id()))));
    }
    fn client(&self, i: usize) -> Arc<FakeClient> {
        Arc::clone(&self.clients.lock().unwrap()[i])
    }
    fn is_remote_active(&self) -> bool {
        self.composite.active_remote().is_some()
    }
    fn attached(&self) -> Vec<String> {
        self.rec.attached.lock().unwrap().clone()
    }
    /// Answer every waiting prompt.
    fn answer(&self, pin: Option<&str>) {
        let prompts = self.composite.prompts_json();
        for p in prompts.as_array().unwrap() {
            let id = p["id"].as_u64().unwrap();
            let pin = pin.map(str::to_string);
            self.on(move |c| c.answer_prompt(id, pin.as_deref()));
        }
    }
}

#[test]
fn a_typed_entry_for_a_browsed_hub_is_the_same_hub() {
    let r = rig();
    let browsed = hub("hub-1", &["REMOTE0000REMOTE"]);
    let mut typed = hub("HUB-1", &["REMOTE0000REMOTE"]);
    typed.host = "studio.local".into();
    typed.is_manual = true;
    r.update(vec![browsed.clone(), typed.clone()]);
    let remote: Vec<_> = r.composite.devices().into_iter().filter(|d| d.hub.is_some()).collect();
    assert_eq!(remote.len(), 1);
    assert!(remote[0].routes.is_empty(), "one route, not two");
    r.select_remote();
    r.update(vec![browsed, typed]);
    let hosts: Vec<String> = r.client(0).connects.lock().unwrap().iter().map(|e| e.host.clone()).collect();
    assert_eq!(hosts, ["10.0.0.2"], "dialled once, at the browsed address");
}

#[test]
fn advertised_remote_devices_appear_before_connecting() {
    let r = rig();
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    let e = r.remote_entry();
    assert_eq!(e.serial, "REMOTE0000REMOTE");
    assert_eq!(e.hub.as_ref().unwrap().handle, PLACEHOLDER_HANDLE, "handle unknown until connected");
    assert_eq!(e.display_name(), "DSPi (00REMOTE) via Studio");
    assert!(r.clients.lock().unwrap().is_empty(), "nothing connects unasked to a PIN hub");
}

#[test]
fn a_lone_remote_device_on_an_open_hub_is_selected_automatically() {
    let r = rig();
    r.update(vec![open_bridge()]);
    assert!(r.is_remote_active());
    assert_eq!(r.client(0).connect_count(), 1, "connects once, not again on the re-entrant recompute");
    assert_eq!(r.attached(), ["bridge-1:REMOTE0000REMOTE"]);
    r.update(vec![open_bridge()]);
    assert_eq!(r.client(0).connect_count(), 1, "a later browse update does not reconnect");
    assert!(r.composite.remote_was_auto_selected());
}

#[test]
fn an_auto_selected_hub_never_prompts_for_pairing() {
    let r = rig();
    r.update(vec![open_bridge()]);
    assert!(r.is_remote_active());
    r.client(0).set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    assert_eq!(r.rec.pairing.load(Ordering::SeqCst), 0, "nobody asked for this hub");
    assert!(!r.is_remote_active(), "back where it was");
    r.update(vec![open_bridge()]);
    assert!(!r.is_remote_active(), "not picked on its own again");
    assert_eq!(r.client(0).connect_count(), 1);

    r.select_remote();
    r.client(0).set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    assert_eq!(r.composite.prompts_json().as_array().unwrap().len(), 1, "the user's own choice may ask");
}

#[test]
fn a_pin_hub_is_auto_selected_only_with_a_stored_token() {
    let r = rig();
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    assert!(!r.is_remote_active());
    assert!(r.clients.lock().unwrap().is_empty());
    r.tokens.set_token("hub-2", "tok");
    r.update(vec![hub("hub-2", &["REMOTE0000REMOTE"])]);
    assert!(r.is_remote_active());
    assert_eq!(r.client(0).connect_count(), 1);
}

#[test]
fn unplugging_the_local_board_selects_an_open_remote() {
    let r = rig();
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    r.update(vec![open_bridge()]);
    assert!(!r.is_remote_active(), "the local board is in use");
    r.local(&[], None);
    assert!(r.is_remote_active());
    assert_eq!(r.client(0).connect_count(), 1);
}

#[test]
fn an_auto_selected_remote_hands_back_to_a_local_board() {
    let r = rig();
    r.update(vec![open_bridge()]);
    assert!(r.is_remote_active());
    // The core never opens a USB board on its own while a remote is in the
    // slot (macOS USBDevice does): the composite opens it.
    r.local(&["LOCAL0000LOCAL00"], None);
    assert!(!r.is_remote_active());
    assert_eq!(r.attached().last().unwrap(), "local:LOCAL0000LOCAL00");
}

#[test]
fn an_auto_selected_remote_yields_to_a_board_the_core_opened() {
    let r = rig();
    r.update(vec![open_bridge()]);
    assert!(r.is_remote_active());
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    assert!(!r.is_remote_active());
}

#[test]
fn a_user_chosen_remote_is_kept_when_a_local_board_appears() {
    let r = rig();
    r.update(vec![open_bridge()]);
    r.select_remote();
    assert!(!r.composite.remote_was_auto_selected());
    r.local(&["LOCAL0000LOCAL00"], None);
    assert!(r.is_remote_active());
}

#[test]
fn the_core_opening_a_usb_board_itself_leaves_the_remote() {
    let r = rig();
    r.update(vec![open_bridge()]);
    r.select_remote();
    // dspi_select_device closed the remote: the slot is the truth.
    r.on(|c| c.local_changed(vec!["LOCAL0000LOCAL00".into()], Some("LOCAL0000LOCAL00".into()), false));
    assert!(!r.is_remote_active());
}

#[test]
fn selecting_a_remote_connects_binds_and_switches() {
    let r = rig();
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let c = r.client(0);
    assert_eq!(c.connect_count(), 1, "the first selection connects to the hub");
    assert_eq!(c.connects.lock().unwrap()[0].ws_url(), "ws://10.0.0.2:11915/dspi/v1");
    assert!(r.is_remote_active());
    c.set_devices(vec![device(4, "REMOTE0000REMOTE", Some("Kitchen"))]);
    c.set_state(ClientState::Ready);
    let t = r.composite.active_remote().unwrap();
    assert!(wait_until(WAIT, || t.is_connected()));
    assert_eq!(t.session(), 9);
    let sel = t.selected().unwrap();
    assert_eq!(sel.handle, 4);
    r.settle();
    let e = r.remote_entry();
    assert_eq!(e.display_name(), "Kitchen via Studio");
    // Commands go to the hub with the resolved handle.
    let _ = t.exec(&crate::transport::CmdRequest::set(&crate::registry::vc::ROUTE::MASTER_VOLUME, 0, &[0, 0, 0, 0]));
    assert_eq!(c.commands.lock().unwrap().last().unwrap().handle, 4);
    let sel = r.composite.selection_json();
    assert_eq!(sel["remote"], true);
    assert_eq!(sel["can_update_firmware"], false);
}

#[test]
fn switching_back_to_local_reopens_the_usb_board() {
    let r = rig();
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    assert!(r.is_remote_active());
    assert!(r.on(|c| c.select("LOCAL0000LOCAL00", Some(LOCAL_ROUTE))));
    assert!(!r.is_remote_active());
    assert_eq!(r.attached(), ["hub-1:REMOTE0000REMOTE", "local:LOCAL0000LOCAL00"]);
}

#[test]
fn a_hub_back_at_a_new_address_is_dialled_there() {
    let r = rig();
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let mut moved = hub("hub-1", &["REMOTE0000REMOTE"]);
    moved.host = "10.0.0.7".into();
    r.update(vec![moved]);
    let c = r.client(0);
    assert_eq!(c.connect_count(), 2);
    assert_eq!(c.connects.lock().unwrap().last().unwrap().host, "10.0.0.7");
}

#[test]
fn a_failure_asks_for_a_fresh_address_and_a_reappearing_hub_reconnects_at_once() {
    let r = rig();
    let studio = hub("hub-1", &["REMOTE0000REMOTE"]);
    r.update(vec![studio.clone()]);
    r.select_remote();
    let c = r.client(0);
    c.set_state(ClientState::Failed("connection lost".into()));
    r.settle();
    assert_eq!(*r.rec.unreachable.lock().unwrap(), ["hub-1"]);
    assert!(r.is_remote_active(), "the hub is still advertised: keep trying");
    r.update(vec![studio.clone()]);
    assert_eq!(c.connect_count(), 1, "re-listed with no news: the backoff stands");
    r.update(vec![]);
    assert!(r.is_remote_active(), "a short absence is within the grace period");
    r.update(vec![studio]);
    assert_eq!(c.connect_count(), 2, "back: dial now");
    assert_eq!(c.disconnects.load(Ordering::SeqCst), 0);
}

#[test]
fn the_active_hub_leaving_the_network_falls_back_to_local() {
    let r = rig_with(vec![], Duration::ZERO);
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let c = r.client(0);
    c.set_state(ClientState::Failed("connection lost".into()));
    r.settle();
    r.update(vec![]);
    assert!(!r.is_remote_active());
    assert_eq!(r.attached().last().unwrap(), "local:");
    assert!(c.disconnects.load(Ordering::SeqCst) >= 1, "the dead transport is given up");
    assert!(r.composite.devices().iter().all(|d| d.hub.is_none()));
    // Back later: listed again, but a PIN hub is not re-selected unasked.
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    assert!(r.composite.devices().iter().any(|d| d.hub.is_some()));
    assert!(!r.is_remote_active());
}

#[test]
fn a_session_in_progress_is_spared_and_a_dead_one_dropped_after_the_grace() {
    let r = rig_with(vec![], Duration::from_millis(100));
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let c = r.client(0);
    c.set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    r.update(vec![]);
    std::thread::sleep(Duration::from_millis(300));
    r.update(vec![]);
    assert!(r.is_remote_active(), "waiting for a PIN is a session in progress");
    c.set_state(ClientState::Failed("authentication timed out".into()));
    r.settle();
    assert!(r.is_remote_active(), "the grace period starts now");
    assert!(wait_until(WAIT, || !r.is_remote_active()), "dropped by the booked check");
}

#[test]
fn a_connected_remote_stays_listed_through_a_browse_flap() {
    let r = rig();
    let studio = hub("hub-1", &["REMOTE0000REMOTE"]);
    r.update(vec![studio.clone()]);
    r.select_remote();
    let c = r.client(0);
    c.set_devices(vec![device(4, "REMOTE0000REMOTE", Some("Kitchen"))]);
    c.set_state(ClientState::Ready);
    r.settle();
    r.update(vec![]);
    let names: Vec<String> = r.composite.devices().iter().filter(|d| d.hub.is_some()).map(|d| d.display_name()).collect();
    assert_eq!(names, ["Kitchen via Studio"]);
    // Re-selecting it while the hub is unlisted uses the live transport.
    r.on(|c| c.select("LOCAL0000LOCAL00", Some(LOCAL_ROUTE)));
    r.select_remote();
    assert!(r.is_remote_active());
    assert_eq!(c.connect_count(), 1, "no second connection");
    r.update(vec![studio]);
    assert_eq!(r.composite.devices().iter().filter(|d| d.hub.is_some()).count(), 1, "listed once, not twice");
}

#[test]
fn the_bound_device_stays_selected_while_its_hub_is_unreachable() {
    let r = rig();
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let c = r.client(0);
    c.set_devices(vec![device(4, "REMOTE0000REMOTE", Some("Kitchen"))]);
    c.set_state(ClientState::Ready);
    r.settle();
    c.set_state(ClientState::Failed("connection lost".into()));
    c.set_devices(vec![]);
    r.settle();
    let t = r.composite.active_remote().unwrap();
    assert!(!t.is_connected());
    let sel = t.selected().unwrap();
    assert_eq!(sel.handle, PLACEHOLDER_HANDLE);
    assert_eq!(sel.name.as_deref(), Some("Kitchen"), "under its last name");
    assert!(r.composite.devices().iter().any(|d| d.serial == "REMOTE0000REMOTE"));
}

#[derive(Default)]
struct Sink(Mutex<Vec<SessionId>>);
impl NotificationSink for Sink {
    fn deliver(&self, _packet: &[u8], origin: SessionId) {
        self.0.lock().unwrap().push(origin);
    }
    fn record(&self, _packet: &[u8]) {}
}

#[test]
fn notifications_of_the_bound_device_reach_the_sink() {
    let r = rig();
    r.update(vec![hub("hub-1", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let c = r.client(0);
    c.set_devices(vec![device(1, "REMOTE0000REMOTE", None), device(2, "OTHER", None)]);
    r.settle();
    let t = r.composite.active_remote().unwrap();
    let sink = Arc::new(Sink::default());
    t.set_sink(Some(sink.clone() as Arc<dyn NotificationSink>));
    let packet = vec![0x02, 0x10, 0, 1, 0, 0];
    c.notify(NotifyFrame { tag: 1, handle: 2, origin: 41, packet: packet.clone() });
    c.notify(NotifyFrame { tag: 2, handle: 1, origin: 42, packet });
    assert_eq!(*sink.0.lock().unwrap(), [42], "only the bound device's frames");
}

// ── Cancelled pairing ──

fn pin_hub(id: &str, name: &str, serials: &[&str]) -> DiscoveredHub {
    let mut h = hub(id, serials);
    h.name = name.into();
    h
}

#[test]
fn cancelling_pairing_returns_to_the_local_device() {
    let r = rig();
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    r.update(vec![pin_hub("p", "Private", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    assert!(r.is_remote_active());
    r.client(0).set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    assert_eq!(r.rec.pairing.load(Ordering::SeqCst), 1);
    r.answer(None);
    assert!(!r.is_remote_active(), "back on the local board");
    assert_eq!(r.attached().last().unwrap(), "local:LOCAL0000LOCAL00");
}

#[test]
fn cancelling_pairing_returns_to_the_previous_remote_device() {
    let (open, locked) = (Arc::new(FakeClient::default()), Arc::new(FakeClient::default()));
    let r = rig_with(vec![open.clone(), locked.clone()], Duration::from_secs(10));
    r.update(vec![pin_hub("a", "Kitchen", &["AAAA0000AAAA0000"]), pin_hub("b", "Private", &["BBBB0000BBBB0000"])]);
    assert!(r.on(|c| c.select("AAAA0000AAAA0000", Some("a"))));
    open.set_devices(vec![device(1, "AAAA0000AAAA0000", Some("Kitchen DSPi"))]);
    open.set_state(ClientState::Ready);
    r.settle();
    assert!(wait_until(WAIT, || r.composite.active_remote().is_some_and(|t| t.is_connected())));
    assert!(r.on(|c| c.select("BBBB0000BBBB0000", Some("b"))));
    locked.set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    r.answer(None);
    let t = r.composite.active_remote().unwrap();
    assert_eq!(t.hub_id(), "a");
    assert_eq!(t.selected().unwrap().serial, "AAAA0000AAAA0000");
    assert_eq!(r.attached().last().unwrap(), "a:AAAA0000AAAA0000");
}

#[test]
fn cancelling_a_repair_of_a_connected_hub_drops_to_local() {
    let r = rig();
    r.update(vec![pin_hub("p", "Private", &["REMOTE0000REMOTE"])]);
    r.select_remote();
    let c = r.client(0);
    c.set_devices(vec![device(2, "REMOTE0000REMOTE", None)]);
    c.set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    r.answer(Some("12-34 56"));
    assert_eq!(*c.pins.lock().unwrap(), ["123456"], "digits only");
    assert!(wait_until(WAIT, || r.composite.active_remote().is_some_and(|t| t.is_connected())));
    assert_eq!(r.tokens.token("p").as_deref(), Some("tok"));

    c.set_state(ClientState::AwaitingAuth { needs_pairing: true });
    r.settle();
    r.answer(None);
    assert!(!r.is_remote_active());
    assert!(r.tokens.token("p").is_none(), "the refused token is dropped");
    r.update(vec![pin_hub("p", "Private", &["REMOTE0000REMOTE"])]);
    assert!(!r.is_remote_active(), "not auto-selected and asked again");
}

// ── Routes ──

fn route_hub(id: &str, name: &str, kind: &str, serials: &[&str]) -> DiscoveredHub {
    let mut h = hub(id, serials);
    h.name = name.into();
    h.kind = kind.into();
    h
}

fn route_remote(serial: &str, hub_id: &str, hub_name: &str, handle: u8) -> RemoteDevice {
    RemoteDevice {
        serial: serial.into(),
        name: None,
        hub_id: hub_id.into(),
        hub_name: hub_name.into(),
        handle,
        link: None,
        online: true,
        reason: None,
    }
}

fn labels(e: &DeviceEntry) -> Vec<String> {
    e.routes.iter().map(DeviceEntry::route_label).collect()
}

#[test]
fn a_board_plugged_in_here_and_behind_a_bridge_lists_both_routes() {
    let serial = "LOCAL0000LOCAL00";
    let merged = merge_routes(
        &[DeviceEntry::local(serial)],
        &[route_hub("esp", "MyESP32", "bridge", &[serial])],
        &Default::default(),
        None,
    );
    assert_eq!(merged.len(), 1, "still one board");
    assert!(merged[0].hub.is_none(), "local USB is the default route");
    assert_eq!(labels(&merged[0]), ["via USB (Direct)", "via MyESP32 (Bridge)"]);
}

#[test]
fn the_composite_publishes_routes_from_its_hubs() {
    let r = rig();
    let serial = "REMOTE0000REMOTE";
    r.update(vec![route_hub("k", "Kitchen", "console", &[serial]), route_hub("esp", "MyESP32", "bridge", &[serial])]);
    let d = r.composite.devices();
    assert_eq!(d.len(), 1);
    assert_eq!(labels(&d[0]), ["via Kitchen (Hub)", "via MyESP32 (Bridge)"]);
    let json = r.composite.devices_json();
    assert_eq!(json[0]["routes"][1]["kind"], "bridge");
    assert_eq!(json[0]["routes"][1]["route_id"], "esp");
}

#[test]
fn single_route_devices_carry_no_routes() {
    let merged = merge_routes(
        &[DeviceEntry::local("LOCAL0000LOCAL00")],
        &[route_hub("h1", "Kitchen", "console", &["REMOTE0000REMOTE"])],
        &Default::default(),
        None,
    );
    assert_eq!(merged.iter().map(|d| d.serial.as_str()).collect::<Vec<_>>(), ["LOCAL0000LOCAL00", "REMOTE0000REMOTE"]);
    assert!(merged.iter().all(|d| d.routes.is_empty()));
    assert_eq!(merged[1].display_name(), "DSPi (00REMOTE) via Kitchen");
}

#[test]
fn a_connected_hub_is_preferred_over_an_advertised_one() {
    let serial = "REMOTE0000REMOTE";
    let connected = [("k".to_string(), vec![route_remote(serial, "k", "Kitchen", 3)])].into_iter().collect();
    let merged = merge_routes(
        &[],
        &[route_hub("a", "Attic", "console", &[serial]), route_hub("k", "Kitchen", "console", &[serial])],
        &connected,
        None,
    );
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].hub.as_ref().unwrap().hub_id, "k");
    assert_eq!(merged[0].hub.as_ref().unwrap().handle, 3);
    assert_eq!(labels(&merged[0]), ["via Kitchen (Hub)", "via Attic (Hub)"]);
}

#[test]
fn a_connected_route_takes_its_kind_from_the_hub() {
    let serial = "REMOTE0000REMOTE";
    let connected = [("esp".to_string(), vec![route_remote(serial, "esp", "MyESP32", 0)])].into_iter().collect();
    let merged = merge_routes(
        &[DeviceEntry::local(serial)],
        &[route_hub("esp", "MyESP32", "bridge", &[serial]), route_hub("odd", "Typed", "unknown", &[serial])],
        &connected,
        None,
    );
    assert_eq!(labels(&merged[0]), ["via USB (Direct)", "via MyESP32 (Bridge)", "via Typed (Hub)"]);
}

#[test]
fn a_session_off_the_browse_list_and_the_pinned_route_stay_listed() {
    let serial = "LOCAL0000LOCAL00";
    let connected = [("gone".to_string(), vec![route_remote(serial, "gone", "Gone", 1)])].into_iter().collect();
    let pinned = route_remote(serial, "lost", "Lost", 2);
    let merged = merge_routes(&[DeviceEntry::local(serial)], &[], &connected, Some(&pinned));
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].routes.iter().map(|d| d.route_id().to_string()).collect::<Vec<_>>(), ["local", "gone", "lost"]);
}

#[test]
fn pins_keep_digits_only() {
    assert_eq!(sanitize_pin(" 12 34-56 7"), "123456");
    assert!(pairing_instructions("Kitchen", true).contains("chosen when the hub was set up"));
    // Worded as a Console hub shows it: its Networking page's button and code
    let window = pairing_instructions("Kitchen", false);
    assert!(window.contains("pairing code shown on Kitchen") && window.contains("Pair a New Client"), "{window}");
}

/// This computer's Wi-Fi routes, scripted.
#[derive(Default)]
struct FakeWifi {
    entries: Mutex<Vec<DeviceEntry>>,
    busy: std::sync::atomic::AtomicBool,
    active: Mutex<Option<String>>,
    link: Mutex<Option<LinkKind>>,
    awaited: Mutex<Option<String>>,
    unreachable: std::sync::atomic::AtomicBool,
    calls: Mutex<Vec<String>>,
}

impl WifiRoutes for FakeWifi {
    fn entries(&self) -> Vec<DeviceEntry> {
        self.entries.lock().unwrap().clone()
    }
    fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
    fn active_serial(&self) -> Option<String> {
        self.active.lock().unwrap().clone()
    }
    fn reachable(&self, _serial: &str) -> bool {
        !self.unreachable.load(Ordering::SeqCst)
    }
    fn select(&self, serial: &str) -> bool {
        self.calls.lock().unwrap().push(format!("select {serial}"));
        if !self.reachable(serial) {
            return false;
        }
        *self.active.lock().unwrap() = Some(serial.into());
        true
    }
    fn take_control(&self, serial: &str) -> bool {
        self.calls.lock().unwrap().push(format!("take {serial}"));
        if !self.reachable(serial) {
            return false;
        }
        *self.active.lock().unwrap() = Some(serial.into());
        true
    }
    fn release(&self) {
        self.calls.lock().unwrap().push("release".into());
        *self.active.lock().unwrap() = None;
    }
    fn active_link(&self) -> Option<LinkKind> {
        self.link.lock().unwrap().clone()
    }
    fn awaited(&self) -> Option<String> {
        self.awaited.lock().unwrap().clone()
    }
}

fn wifi_entry(serial: &str) -> DeviceEntry {
    DeviceEntry { serial: serial.into(), hub: None, remote_name: None, link: Some(crate::link::messages::LinkKind::Wifi), reason: None, online: true, routes: vec![] }
}

/// Windows bug 5: a hub was auto-selected during a wireless connect.
#[test]
fn regression_bug05_no_hub_auto_select_during_a_wireless_connect() {
    let r = rig();
    let wifi = Arc::new(FakeWifi::default());
    r.composite.set_wifi_routes(Some(wifi.clone() as Arc<dyn WifiRoutes>));
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    r.update(vec![open_bridge()]);
    wifi.busy.store(true, Ordering::SeqCst);
    r.local(&[], None);
    assert!(!r.is_remote_active(), "the connect owns the slot");
    *wifi.active.lock().unwrap() = Some("LOCAL0000LOCAL00".into());
    wifi.busy.store(false, Ordering::SeqCst);
    r.update(vec![open_bridge()]);
    assert!(!r.is_remote_active(), "nor while the core is on Wi-Fi");
}

#[test]
fn wifi_routes_merge_and_select_through_the_wifi_side() {
    let r = rig();
    let wifi = Arc::new(FakeWifi::default());
    *wifi.entries.lock().unwrap() = vec![wifi_entry("LOCAL0000LOCAL00"), wifi_entry("WIFI00000000WIFI")];
    r.composite.set_wifi_routes(Some(wifi.clone() as Arc<dyn WifiRoutes>));
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    let d = r.composite.devices();
    assert_eq!(d.len(), 2);
    assert_eq!(labels(&d[0]), ["via USB (Direct)", "via Wi-Fi"], "USB first");
    assert_eq!(d[1].route_id(), WIFI_ROUTE);
    assert!(r.on(|c| c.select("WIFI00000000WIFI", Some(WIFI_ROUTE))));
    assert_eq!(*wifi.calls.lock().unwrap(), ["select WIFI00000000WIFI"]);
    assert_eq!(r.composite.selection_json()["route_id"], WIFI_ROUTE);
    assert_eq!(r.composite.devices_json()[1]["selected_route"], WIFI_ROUTE);
    assert_eq!(r.composite.devices_json()[1]["kind"], "wifi");
    assert!(r.on(|c| c.select("LOCAL0000LOCAL00", Some(LOCAL_ROUTE))));
    assert_eq!(wifi.calls.lock().unwrap().last().unwrap(), "release");
    assert_eq!(r.attached().last().unwrap(), "local:LOCAL0000LOCAL00");
}

/// On a board behind a hub, picking or taking a wireless one: the hub's
/// board leaves the core's slot first, or edits would go on reaching it.
#[test]
fn a_wireless_pick_lets_go_of_the_hubs_board_first() {
    for take in [false, true] {
        let r = rig();
        let wifi = Arc::new(FakeWifi::default());
        *wifi.entries.lock().unwrap() = vec![wifi_entry("WIFI00000000WIFI")];
        r.composite.set_wifi_routes(Some(wifi.clone() as Arc<dyn WifiRoutes>));
        r.update(vec![open_bridge()]);
        r.select_remote();
        assert!(r.is_remote_active());
        assert!(!r.attached().last().unwrap().starts_with("local"));
        // No link to it: nothing changes.
        wifi.unreachable.store(true, Ordering::SeqCst);
        assert!(!r.on(move |c| c.pick_wireless("WIFI00000000WIFI", take)));
        assert!(r.is_remote_active(), "the board in use stays");
        wifi.unreachable.store(false, Ordering::SeqCst);
        if take {
            assert!(r.on(|c| c.pick_wireless("WIFI00000000WIFI", true)));
        } else {
            assert!(r.on(|c| c.select("WIFI00000000WIFI", Some(WIFI_ROUTE))));
        }
        assert!(!r.is_remote_active());
        assert!(r.attached().last().unwrap().starts_with("local"), "{:?}", r.attached());
        assert_eq!(*wifi.calls.lock().unwrap().last().unwrap(), format!("{} WIFI00000000WIFI", if take { "take" } else { "select" }));
        assert!(!r.composite.remote_was_auto_selected());
    }
}

/// One route for this computer's own wireless link, named by what it is now.
#[test]
fn a_bluetooth_route_is_this_computers_own() {
    let r = rig();
    let wifi = Arc::new(FakeWifi::default());
    const SN: &str = "BLE000000000000B";
    *wifi.entries.lock().unwrap() = vec![DeviceEntry { link: Some(LinkKind::Ble), ..wifi_entry(SN) }];
    *wifi.link.lock().unwrap() = Some(LinkKind::Ble);
    r.composite.set_wifi_routes(Some(wifi.clone() as Arc<dyn WifiRoutes>));
    r.local(&[], None);
    let d = r.composite.devices();
    assert_eq!((d.len(), d[0].route_label().as_str()), (1, "via Bluetooth"));
    assert_eq!(d[0].route_id(), WIFI_ROUTE);
    assert!(r.on(|c| c.select(SN, Some(WIFI_ROUTE))));
    assert_eq!(*wifi.calls.lock().unwrap(), [format!("select {SN}")]);
    let s = r.composite.selection_json();
    assert_eq!((&s["route_id"], &s["link"]), (&serde_json::json!("wifi"), &serde_json::json!("ble")));
    let j = r.composite.devices_json();
    assert_eq!(j[0]["kind"], "ble");
}

/// A board expected back stays listed, and no hub is picked instead.
#[test]
fn an_awaited_board_stays_listed_and_blocks_the_automatic_pick() {
    let r = rig();
    let wifi = Arc::new(FakeWifi::default());
    r.composite.set_wifi_routes(Some(wifi.clone() as Arc<dyn WifiRoutes>));
    r.local(&["LOCAL0000LOCAL00"], Some("LOCAL0000LOCAL00"));
    *wifi.awaited.lock().unwrap() = Some("LOCAL0000LOCAL00".into());
    r.local(&[], None);
    r.update(vec![open_bridge()]);
    assert!(!r.is_remote_active());
    let d = r.composite.devices();
    assert!(d.iter().any(|d| d.serial == "LOCAL0000LOCAL00" && !d.online));
    assert_eq!(r.composite.selection_json()["serial"], "LOCAL0000LOCAL00");
    assert!(r.composite.devices_json().as_array().unwrap().iter().any(|d| d["serial"] == "LOCAL0000LOCAL00" && d["selected"] == true));
    *wifi.awaited.lock().unwrap() = None;
    r.composite.wifi_changed();
    assert!(!r.composite.devices().iter().any(|d| d.serial == "LOCAL0000LOCAL00"));
    assert!(r.is_remote_active(), "given up: the hub it is");
    assert!(!r.composite.is_remote_picked());
    // Its own device answers over the air: the hub picked by itself yields.
    r.composite.local_took_over();
    assert!(!r.is_remote_active());
}
