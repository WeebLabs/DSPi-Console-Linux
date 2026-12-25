//! The hub against a fake device: ports of the macOS `LinkHubTests`,
//! `LinkHubCoreTests`, `LinkHubDeviceNameTests`, `LinkHubIntegrationTests`
//! and `LinkRtaArbitrationTests`, and the Windows `HubAuditTests` and
//! `HubRtaSharingTests`, where they apply to a hub without sockets.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::auth::AuthStore;
use super::clock::ManualClock;
use super::device::cmd;
use super::device::fake::FakeHubDevice;
use super::poll::{PollConfig, PollRequest, PollSpec};
use super::registry::RegistryEvent;
use super::relay::RelayItem;
use super::snapshot::param_changed;
use super::*;
use crate::link::frames::{resync_reason, CmdRequest, Direction, ResyncFrame};
use crate::link::messages::AuthMode;
use crate::link::policy::{Policy, Role};
use crate::link::status::LinkStatus;

const LOCAL: SessionId = 1;
const WAIT: Duration = Duration::from_secs(5);

struct Rig {
    clock: Arc<ManualClock>,
    hub: Arc<LinkHub>,
}

fn config() -> HubConfig {
    HubConfig { poll: PollConfig { drive_with_thread: false, ..PollConfig::default() }, ..HubConfig::default() }
}

fn rig_with(config: HubConfig) -> Rig {
    let clock = Arc::new(ManualClock::new());
    let auth = Arc::new(AuthStore::open(None, clock.clone()));
    let hub = LinkHub::with_clock(Policy::shared(), auth, config, clock.clone(), clock.clone());
    Rig { clock, hub }
}

fn rig() -> Rig {
    rig_with(config())
}

fn device(serial: &str) -> Arc<FakeHubDevice> {
    FakeHubDevice::new(serial)
}

fn open(hub: &LinkHub, role: Role) -> Arc<HubSession> {
    hub.open_session(role, None, None, SessionCallbacks::default())
}

fn open_local(hub: &LinkHub) -> Arc<HubSession> {
    hub.open_session(Role::Admin, Some(LOCAL), None, SessionCallbacks::default())
}

fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cond()
}

fn boxed<T>() -> Arc<Mutex<Vec<T>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn levels(handle: u8) -> PollSpec {
    PollSpec { handle, req: 0x10, w_value: 0, w_index: 0x0902, len: 41 }
}

fn poll_req(slot: i64, spec: PollSpec, hz: f64) -> PollRequest {
    PollRequest { slot, spec, hz }
}

fn user_volume(handle: u8, value: u16) -> CmdRequest {
    CmdRequest::for_command(1, handle, 0x0560, Direction::Set, value, 4, vec![0, 0, 0xA0, 0xC1])
}

fn get_levels(handle: u8) -> CmdRequest {
    CmdRequest::for_command(1, handle, cmd::MEAS_LEVELS, Direction::Get, 0, 41, vec![])
}

fn drain(s: &HubSession) -> Vec<RelayItem> {
    std::iter::from_fn(|| s.next_notify()).collect()
}

fn notifies(s: &HubSession) -> Vec<crate::link::frames::NotifyFrame> {
    drain(s)
        .into_iter()
        .filter_map(|i| match i {
            RelayItem::Notify(n) => Some(n),
            _ => None,
        })
        .collect()
}

/// Ticks the hub's poll scheduler through `ms` of 50 ms ticks.
fn run_polls(r: &Rig, ms: u64) {
    for _ in 0..ms / 50 {
        r.clock.advance_ms(50);
        r.hub.tick_polls();
    }
}

fn snapshot_of(hub: &LinkHub, handle: u8, session: SessionId) -> Result<snapshot::DeviceSnapshot, LinkStatus> {
    let (tx, rx) = std::sync::mpsc::channel();
    hub.snapshot(handle, session, Box::new(move |r| tx.send(r).unwrap()));
    rx.recv_timeout(WAIT).unwrap()
}

fn rename(hub: &LinkHub, handle: u8, name: &str, session: SessionId) -> LinkStatus {
    let (tx, rx) = std::sync::mpsc::channel();
    hub.rename_device(handle, name, session, Box::new(move |s| tx.send(s).unwrap()));
    rx.recv_timeout(WAIT).unwrap()
}

fn chunk_reads(d: &FakeHubDevice) -> usize {
    d.requests().iter().filter(|r| r.command_id() == cmd::STORE_ALL_PARAMS_CHUNK && r.w_value == 0).count()
}

// ── Sessions ──

#[test]
fn the_local_session_is_one_and_remote_sessions_get_distinct_ids() {
    let r = rig();
    assert_eq!(open_local(&r.hub).id(), 1);
    let a = open(&r.hub, Role::Control);
    let b = open(&r.hub, Role::Control);
    assert_eq!((a.id(), b.id()), (2, 3));
    assert_eq!(r.hub.remote_session_count(), 2);
    assert_eq!(r.hub.session_count(), 3);
}

#[test]
fn the_session_id_wrap_skips_reserved_and_open_ids() {
    let r = rig();
    let two = open(&r.hub, Role::Control);
    assert_eq!(two.id(), 2);
    r.hub.set_next_session_id(0xFFFE);
    assert_eq!(open(&r.hub, Role::Control).id(), 0xFFFE);
    // 0xFFFF (the hub), 0 (nobody), 1 (the local UI) and 2 (open) are skipped.
    assert_eq!(open(&r.hub, Role::Control).id(), 3);
}

#[test]
fn without_a_device_everything_answers_no_device() {
    let r = rig();
    let s = open(&r.hub, Role::Control);
    assert_eq!(r.hub.run(get_levels(0), s.id(), WAIT).status, LinkStatus::NO_DEVICE);
    assert_eq!(snapshot_of(&r.hub, 0, s.id()).unwrap_err(), LinkStatus::NO_DEVICE);
    assert_eq!(r.hub.acquire_lock(s.id(), 0, Duration::from_secs(5)), LinkStatus::NO_DEVICE);
    assert_eq!(r.hub.subscribe_polls(s.id(), &[poll_req(0, levels(0), 10.0)]).unwrap_err(), LinkStatus::NO_DEVICE);
    assert!(r.hub.device_stats().is_empty());
}

#[test]
fn an_unknown_session_is_no_device() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    assert_eq!(r.hub.run(get_levels(0), 77, WAIT).status, LinkStatus::NO_DEVICE);
    assert!(d.requests().is_empty());
}

#[test]
fn closing_a_session_is_safe() {
    let r = rig();
    r.hub.close_session(42);
    let s = open(&r.hub, Role::Control);
    r.hub.close_session(s.id());
    r.hub.close_session(s.id());
    assert!(!s.is_open());
    assert_eq!(r.hub.session_count(), 0);
}

#[test]
fn a_device_event_reaches_every_session() {
    let r = rig();
    let events = boxed::<RegistryEvent>();
    let e = Arc::clone(&events);
    r.hub.open_session(
        Role::Control,
        None,
        None,
        SessionCallbacks {
            device_event: Some(Arc::new(move |ev: &RegistryEvent| e.lock().unwrap().push(ev.clone()))),
            ..Default::default()
        },
    );
    r.hub.attach_device(device("TESTSERIAL01"));
    assert!(matches!(events.lock().unwrap().first(), Some(RegistryEvent::Added(d)) if d.info.serial == "TESTSERIAL01"));
}

// ── Commands ──

#[test]
fn a_local_burst_of_writes_all_reach_the_device_and_a_remote_one_is_capped() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open_local(&r.hub);
    let remote = open(&r.hub, Role::Control);
    d.close_gate();
    let answers = boxed::<(SessionId, LinkStatus)>();
    for i in 0..20 {
        let a = Arc::clone(&answers);
        r.hub.submit(user_volume(0, i), LOCAL, Box::new(move |resp| a.lock().unwrap().push((LOCAL, resp.status))));
    }
    for i in 0..10 {
        let a = Arc::clone(&answers);
        let id = remote.id();
        r.hub.submit(user_volume(0, 100 + i), id, Box::new(move |resp| a.lock().unwrap().push((id, resp.status))));
    }
    d.open_gate();
    assert!(wait_until(|| answers.lock().unwrap().len() == 30));
    let a = answers.lock().unwrap();
    assert!(a.iter().filter(|x| x.0 == LOCAL).all(|x| x.1 == LinkStatus::OK), "the local UI is never capped");
    assert_eq!(a.iter().filter(|x| x.0 == remote.id() && x.1 == LinkStatus::RATE_LIMITED).count(), 2);
}

#[test]
fn a_remote_radio_set_is_denied_but_the_local_ui_may() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open_local(&r.hub);
    let admin = open(&r.hub, Role::Admin);
    let radio = CmdRequest::for_command(1, 0, 0x0D10, Direction::Set, 0, 1, vec![1]);
    // The admin's session started the snapshot warm read, which reaches the
    // board on its own thread: count only the RADIO writes.
    let radio_writes = || d.command_ids().iter().filter(|&&id| id == 0x0D10).count();
    assert_eq!(r.hub.run(radio.clone(), admin.id(), WAIT).status, LinkStatus::DENIED);
    assert_eq!(radio_writes(), 0);
    let local = r.hub.run(radio, LOCAL, WAIT).status;
    assert_ne!(local, LinkStatus::DENIED, "the local UI owns the radio");
    assert_eq!(radio_writes(), 1, "only the local write reached the board");
    // A RADIO read is not a write.
    let read = CmdRequest::for_command(1, 0, 0x0D10, Direction::Get, 0, 1, vec![]);
    assert!(!is_radio_set(&read));
}

#[test]
fn a_role_change_applies_to_the_next_command() {
    let r = rig();
    r.hub.auth.set_auth_mode(AuthMode::Pin);
    let pin = r.hub.auth.begin_pairing();
    let (client, _) = r.hub.auth.pair(&pin, "Phone", Role::Control, "10.0.0.2").unwrap();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d);
    let s = r.hub.open_session(client.role, None, Some(client.cid), SessionCallbacks::default());
    assert_eq!(r.hub.run(user_volume(0, 1), s.id(), WAIT).status, LinkStatus::OK);
    r.hub.auth.set_role(client.cid, Role::Viewer);
    assert_eq!(s.role(), Role::Viewer);
    assert_eq!(r.hub.run(user_volume(0, 2), s.id(), WAIT).status, LinkStatus::DENIED);
    assert_eq!(r.hub.run(get_levels(0), s.id(), WAIT).status, LinkStatus::OK);
}

// ── Attribution (spec 8.3) ──

#[test]
fn a_host_sourced_notification_carries_the_writers_session() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let local = open_local(&r.hub);
    let remote = open(&r.hub, Role::Control);
    assert_eq!(r.hub.run(user_volume(0, 0), remote.id(), WAIT).status, LinkStatus::OK);
    d.notify(&param_changed(1, 16, &[0, 0, 0xA0, 0xC1], 1));
    let n = notifies(&remote);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].origin, remote.id());
    assert_eq!(n[0].handle, 0);
    assert_eq!(notifies(&local)[0].origin, remote.id(), "the local UI sees who wrote it");
}

#[test]
fn a_knob_sourced_notification_has_no_origin() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let remote = open(&r.hub, Role::Control);
    r.hub.run(user_volume(0, 0), remote.id(), WAIT);
    d.notify(&param_changed(1, 16, &[0; 4], 0));
    assert_eq!(notifies(&remote)[0].origin, 0);
    // The write is still waiting for its own notification.
    d.notify(&param_changed(2, 16, &[0; 4], 1));
    assert_eq!(notifies(&remote)[0].origin, remote.id());
}

#[test]
fn attribution_expires_and_reads_do_not_attribute() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let remote = open(&r.hub, Role::Control);
    r.hub.run(get_levels(0), remote.id(), WAIT);
    d.notify(&param_changed(1, 16, &[0; 4], 1));
    assert_eq!(notifies(&remote)[0].origin, 0);
    r.hub.run(user_volume(0, 0), remote.id(), WAIT);
    r.clock.advance(Duration::from_secs(1));
    d.notify(&param_changed(2, 16, &[0; 4], 1));
    assert_eq!(notifies(&remote)[0].origin, 0);
}

#[test]
fn attribution_follows_write_order_not_the_latest_writer() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let a = open(&r.hub, Role::Control);
    let b = open(&r.hub, Role::Control);
    r.hub.run(user_volume(0, 1), a.id(), WAIT);
    r.hub.run(user_volume(0, 2), b.id(), WAIT);
    d.notify(&param_changed(1, 16, &[0; 4], 1));
    d.notify(&param_changed(2, 16, &[0; 4], 1));
    let origins: Vec<_> = notifies(&a).iter().map(|n| n.origin).collect();
    assert_eq!(origins, vec![a.id(), b.id()]);
}

/// A board that works out its own attribution (the shared USB board, whose
/// queue also holds the local UI's writes).
struct SelfAttributing {
    inner: Arc<FakeHubDevice>,
    sessions: Mutex<Vec<SessionId>>,
}

impl device::HubDevice for SelfAttributing {
    fn info(&self) -> device::HubDeviceInfo {
        self.inner.info()
    }
    fn generation(&self) -> u64 {
        self.inner.generation()
    }
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    fn control(&self, request: &CmdRequest) -> crate::link::frames::CmdResponse {
        self.inner.control(request)
    }
    fn execute_as(&self, request: &CmdRequest, session: SessionId) -> crate::link::frames::CmdResponse {
        self.sessions.lock().unwrap().push(session);
        self.inner.execute(request)
    }
    fn attributes_writes(&self) -> bool {
        true
    }
}

#[test]
fn a_device_that_attributes_itself_gets_the_session_and_its_origins_are_relayed() {
    let r = rig();
    let d = Arc::new(SelfAttributing { inner: device("E46058388B1A2E2C"), sessions: Mutex::new(vec![]) });
    r.hub.attach_device(d.clone());
    let remote = open(&r.hub, Role::Control);
    let other = open(&r.hub, Role::Control);
    assert_eq!(r.hub.run(user_volume(0, 0), remote.id(), WAIT).status, LinkStatus::OK);
    assert!(d.sessions.lock().unwrap().contains(&remote.id()), "the device is told who writes");
    let (router, _) = r.hub.current_router();
    assert!(router.unwrap().pending_writers().is_empty(), "the router keeps no queue for it");
    // The board's own verdict is relayed as is: the local UI's write (1),
    // and a remote one.
    r.hub.ingest_attributed(&param_changed(1, 16, &[0; 4], 1), LOCAL);
    r.hub.ingest_attributed(&param_changed(2, 16, &[0; 4], 1), remote.id());
    let origins: Vec<_> = notifies(&other).iter().map(|n| n.origin).collect();
    assert_eq!(origins, vec![LOCAL, remote.id()]);
}

#[test]
fn the_local_ui_on_a_shared_board_meets_the_lock_and_the_analyser_arbitration() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let remote = open(&r.hub, Role::Control);
    let set = user_volume(0, 1);
    assert_eq!(r.hub.admit_local(&set), LocalAdmission::Run);
    // Another console's lock refuses the local UI, reads included (macOS:
    // the local session goes through the router's check).
    assert_eq!(r.hub.acquire_lock(remote.id(), 0, Duration::from_secs(30)), LinkStatus::OK);
    assert_eq!(r.hub.admit_local(&set), LocalAdmission::Locked);
    assert_eq!(r.hub.admit_local(&get_levels(0)), LocalAdmission::Locked);
    assert!(!r.hub.acquire_local_lock(Duration::from_secs(5)), "the lock is taken");
    r.hub.release_lock(remote.id(), 0);
    assert_eq!(r.hub.admit_local(&set), LocalAdmission::Run);
    // The local UI's own lock keeps the remote out, not itself.
    assert!(r.hub.acquire_local_lock(Duration::from_secs(5)));
    assert_eq!(r.hub.admit_local(&set), LocalAdmission::Run);
    assert_eq!(r.hub.run(user_volume(0, 2), remote.id(), WAIT).status, LinkStatus::LOCKED);
    r.hub.release_local_lock();
    assert_eq!(r.hub.run(user_volume(0, 2), remote.id(), WAIT).status, LinkStatus::OK);
    // An analyser STOP while another console watches is answered, not sent.
    let bands = CmdRequest::for_command(1, 0, cmd::MEAS_RTA_BANDS, Direction::Get, 0, 64, vec![]);
    r.hub.run(bands, remote.id(), WAIT);
    let stop = CmdRequest::for_command(1, 0, cmd::MEAS_RTA_STOP, Direction::Set, 0, 0, vec![]);
    assert_eq!(r.hub.admit_local(&stop), LocalAdmission::AnswerOk);
}

#[test]
fn host_sourced_follows_each_events_source_byte() {
    assert!(is_host_sourced(&param_changed(1, 0, &[0], 1)));
    assert!(is_host_sourced(&param_changed(1, 0, &[0], 2)));
    assert!(!is_host_sourced(&param_changed(1, 0, &[0], 0)));
    assert!(!is_host_sourced(&param_changed(1, 0, &[0], 8)), "UART is a bridge's own source");
    assert!(is_host_sourced(&[2, 0x03, 0, 1, 1]));
    assert!(is_host_sourced(&[2, 0x10, 0, 1, 0, 1]));
    let mut rta = vec![0u8; 17];
    rta[0] = 2;
    rta[1] = 0x0D;
    rta[16] = 2;
    assert!(is_host_sourced(&rta));
    assert!(!is_host_sourced(&[1, 0x02, 0, 0, 0, 0, 0, 0, 1]), "v1 has no source");
    assert!(!is_host_sourced(&[2, 0x05, 0, 0, 1, 1, 1, 1, 1]));
    assert!(!is_host_sourced(&[2, 0x02, 0]));
}

// ── Notifications ──

#[test]
fn notifications_without_an_attached_device_are_dropped() {
    let r = rig();
    let s = open(&r.hub, Role::Control);
    let note = param_changed(1, 16, &[0; 4], 5);
    r.hub.ingest(&note); // still probing
    let mut legacy = HubDeviceInfo::new("LEGACY0000000001");
    legacy.platform = 1;
    r.hub.list_legacy(legacy);
    r.hub.ingest(&note); // a legacy board is never attached
    r.hub.attach_device(device("PAGED00000000001"));
    r.hub.ingest(&note);
    let n = notifies(&s);
    assert_eq!(n.len(), 1, "only the attached device's packet is relayed");
    assert_eq!(Some(n[0].handle), r.hub.attached_handle());
    assert_ne!(r.hub.attached_handle(), r.hub.registry.device_by_serial("LEGACY0000000001").map(|d| d.handle));
}

#[test]
fn only_v2_events_are_relayed() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Control);
    d.notify(&[0x01, 0x02, 0, 0, 0, 0, 0, 0]);
    d.notify(&[0x02, 0x00, 0, 0]);
    assert!(drain(&s).is_empty());
}

#[test]
fn a_detach_stops_the_devices_notifications() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    assert!(d.has_sink());
    r.hub.detach_device();
    assert!(!d.has_sink());
}

#[test]
fn resync_reason_one_is_sent_when_the_device_comes_back() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let remote = open(&r.hub, Role::Control);
    let local = open_local(&r.hub);
    r.hub.detach_device();
    assert!(drain(&remote).is_empty(), "a detach sends no RESYNC");
    r.hub.attach_device(device("E46058388B1A2E2C")); // the same serial, back again
    let handle = r.hub.attached_handle().unwrap();
    assert_eq!(drain(&remote), vec![RelayItem::Resync(ResyncFrame { handle, reason: resync_reason::DEVICE_REATTACHED })]);
    r.hub.attach_device(device("NEWBOARD00000001")); // never seen before
    assert!(drain(&remote).is_empty(), "a device seen for the first time is not reattached");
    assert!(drain(&local).is_empty(), "the local UI re-reads on attach by itself");
}

// ── One device, two links (spec 9.1.2) ──

fn wifi_info(d: &FakeHubDevice) -> HubDeviceInfo {
    let mut info = d.info();
    info.link = crate::link::messages::LinkKind::Wifi;
    info
}

#[test]
fn a_change_of_link_keeps_the_handle_and_says_changed_and_resync_not_removed() {
    let r = rig();
    let events = boxed::<RegistryEvent>();
    let e = Arc::clone(&events);
    let remote = r.hub.open_session(
        Role::Control,
        None,
        None,
        SessionCallbacks {
            device_event: Some(Arc::new(move |ev: &RegistryEvent| e.lock().unwrap().push(ev.clone()))),
            ..Default::default()
        },
    );
    let usb = device("E46058388B1A2E2C");
    r.hub.attach_device(usb.clone());
    let handle = r.hub.attached_handle().unwrap();
    assert_eq!(r.hub.acquire_lock(remote.id(), handle, Duration::from_secs(30)), LinkStatus::OK);
    drain(&remote);
    events.lock().unwrap().clear();

    // The link is lost, and the other one tried.
    assert!(r.hub.switch_link(None, usb.info()));
    assert!(r.hub.attached_link_is_empty());
    assert!(!usb.has_sink(), "the old link no longer reaches the hub");
    assert_eq!(r.hub.run(get_levels(handle), remote.id(), WAIT).status, LinkStatus::NO_DEVICE);
    assert_eq!(r.hub.shared_devices().len(), 1, "still listed meanwhile");
    assert!(events.lock().unwrap().is_empty());

    // Reached over Wi-Fi: same handle, link "wifi", RESYNC 1, lock kept.
    let wifi = device("E46058388B1A2E2C");
    assert!(r.hub.switch_link(Some(wifi.clone()), wifi_info(&wifi)));
    assert_eq!(r.hub.attached_handle(), Some(handle));
    let ev = events.lock().unwrap().clone();
    assert!(
        matches!(ev.as_slice(), [RegistryEvent::Changed(d)] if d.handle == handle && d.to_device_info().link == Some(crate::link::messages::LinkKind::Wifi)),
        "{ev:?}"
    );
    assert!(drain(&remote).contains(&RelayItem::Resync(ResyncFrame { handle, reason: resync_reason::DEVICE_REATTACHED })));
    assert_eq!(r.hub.run(get_levels(handle), remote.id(), WAIT).status, LinkStatus::OK);
    assert!(wifi.command_ids().contains(&cmd::MEAS_LEVELS), "commands now go over Wi-Fi");
    assert!(!usb.command_ids().contains(&cmd::MEAS_LEVELS));
    assert_eq!(r.hub.registry.device_by_serial("E46058388B1A2E2C").unwrap().locked_by, Some(remote.id()));
    wifi.notify(&param_changed(1, 16, &[0; 4], 0));
    assert_eq!(notifies(&remote).len(), 1, "the Wi-Fi link's events are relayed");

    // And back to USB.
    events.lock().unwrap().clear();
    let usb2 = device("E46058388B1A2E2C");
    assert!(r.hub.switch_link(Some(usb2.clone()), usb2.info()));
    assert!(!wifi.has_sink());
    assert!(matches!(events.lock().unwrap().as_slice(), [RegistryEvent::Changed(d)] if d.to_device_info().link == Some(crate::link::messages::LinkKind::Usb)));
    assert_eq!(r.hub.attached_handle(), Some(handle));
}

#[test]
fn switching_the_link_of_another_board_changes_nothing() {
    let r = rig();
    let usb = device("AAAA000000000001");
    r.hub.attach_device(usb.clone());
    let other = device("BBBB000000000001");
    assert!(!r.hub.switch_link(Some(other.clone()), other.info()));
    assert!(usb.has_sink() && !other.has_sink());
    let r2 = rig();
    assert!(!r2.hub.switch_link(Some(other.clone()), other.info()), "nothing attached");
}

#[test]
fn a_command_queued_for_the_old_link_is_not_sent_on_the_new_one() {
    let r = rig();
    let usb = device("E46058388B1A2E2C");
    r.hub.attach_device(usb.clone());
    let handle = r.hub.attached_handle().unwrap();
    let remote = open(&r.hub, Role::Control);
    usb.close_gate();
    let (tx, rx) = std::sync::mpsc::channel();
    let tx2 = tx.clone();
    r.hub.submit(get_levels(handle), remote.id(), Box::new(move |resp| tx.send(resp.status).unwrap()));
    std::thread::sleep(Duration::from_millis(30));
    r.hub.submit(get_levels(handle), remote.id(), Box::new(move |resp| tx2.send(resp.status).unwrap()));
    let wifi = device("E46058388B1A2E2C");
    assert!(r.hub.switch_link(Some(wifi.clone()), wifi_info(&wifi)));
    usb.open_gate();
    let a = rx.recv_timeout(WAIT).unwrap();
    let b = rx.recv_timeout(WAIT).unwrap();
    assert_eq!((a, b), (LinkStatus::NO_DEVICE, LinkStatus::NO_DEVICE), "both were for the old link");
    // The new link's only traffic is the hub's own snapshot re-read
    let levels = get_levels(handle);
    assert!(!wifi.requests().iter().any(|q| q.b_request == levels.b_request && q.w_index == levels.w_index),
            "{:?}", wifi.requests());
}

#[test]
fn a_device_taken_elsewhere_is_offline_with_why_and_who() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    r.hub.detach_device_because(Some(registry::OfflineNote {
        reason: crate::link::messages::OfflineReason::Taken,
        holder: Some("Kitchen Mac".into()),
    }));
    let d = r.hub.registry.device_by_serial("E46058388B1A2E2C").unwrap().to_device_info();
    let v = serde_json::to_value(&d).unwrap();
    assert_eq!(v["state"], "offline");
    assert_eq!(v["offline_reason"], "taken");
    assert_eq!(v["holder"]["name"], "Kitchen Mac");
    // Back online: neither is written.
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let v = serde_json::to_value(r.hub.registry.device_by_serial("E46058388B1A2E2C").unwrap().to_device_info()).unwrap();
    assert!(v.get("offline_reason").is_none_or(|x| x.is_null()), "{v}");
    assert!(v.get("holder").is_none_or(|x| x.is_null()), "{v}");
}

#[test]
fn the_waker_says_when_to_pull() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = Arc::clone(&woken);
    let s = r.hub.open_session(
        Role::Control,
        None,
        None,
        SessionCallbacks {
            notify_ready: Some(Arc::new(move || {
                w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })),
            ..Default::default()
        },
    );
    d.notify(&param_changed(1, 16, &[0; 4], 0));
    d.notify(&param_changed(2, 16, &[0; 4], 0));
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(drain(&s).len(), 2);
    r.hub.close_session(s.id());
    d.notify(&param_changed(3, 16, &[0; 4], 0));
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1, "a closed session is not woken");
}

// ── Shared devices (spec 3.1, 3.2) ──

#[test]
fn shared_devices_are_only_online_and_drivable() {
    let r = rig();
    r.hub.attach_device(device("AAAA000000000001"));
    let serials = |h: &LinkHub| h.shared_devices().into_iter().map(|d| d.info.serial).collect::<Vec<_>>();
    assert_eq!(serials(&r.hub), vec!["AAAA000000000001"]);
    r.hub.detach_device();
    assert_eq!(r.hub.registry.devices().len(), 1, "still listed inside its grace");
    assert!(serials(&r.hub).is_empty(), "but not shared");
    r.hub.list_legacy(HubDeviceInfo::new("BBBB000000000001"));
    assert_eq!(r.hub.registry.devices().len(), 2);
    assert!(serials(&r.hub).is_empty(), "a legacy board is listed but not shared");
}

#[test]
fn a_legacy_board_is_listed_but_takes_nothing() {
    let r = rig();
    r.hub.list_legacy(HubDeviceInfo::new("LEGACY0000000001"));
    let s = open(&r.hub, Role::Admin);
    let handle = r.hub.registry.device_by_serial("LEGACY0000000001").unwrap().handle;
    assert_eq!(r.hub.run(get_levels(handle), s.id(), WAIT).status, LinkStatus::UNSUPPORTED);
    assert_eq!(r.hub.acquire_lock(s.id(), handle, Duration::from_secs(5)), LinkStatus::UNSUPPORTED);
    assert_eq!(r.hub.release_lock(s.id(), handle), LinkStatus::UNSUPPORTED);
    assert_eq!(snapshot_of(&r.hub, handle, s.id()).unwrap_err(), LinkStatus::UNSUPPORTED);
    assert_eq!(r.hub.subscribe_polls(s.id(), &[poll_req(0, levels(handle), 1.0)]).unwrap_err(), LinkStatus::UNSUPPORTED);
    r.hub.unlist_legacy();
    assert_eq!(r.hub.registry.device(handle).unwrap().state, crate::link::messages::DeviceState::Offline);
}

// ── Polls (spec 7.6, 8.4) ──

#[test]
fn a_failing_poll_sends_one_poll_error() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    d.refuse(cmd::MEAS_LEVELS, Direction::Get, LinkStatus::VC_BUSY);
    r.hub.attach_device(d);
    let errors = boxed::<crate::link::messages::PollError>();
    let e = Arc::clone(&errors);
    let s = r.hub.open_session(
        Role::Control,
        None,
        None,
        SessionCallbacks { poll_error: Some(Arc::new(move |pe| e.lock().unwrap().push(pe))), ..Default::default() },
    );
    let granted = r.hub.subscribe_polls(s.id(), &[poll_req(3, levels(0), 20.0)]).unwrap();
    assert!(granted[0].hz > 0.0);
    run_polls(&r, 1000);
    let errors = errors.lock().unwrap();
    assert_eq!(errors.len(), 1, "one event per failure episode");
    assert_eq!((errors[0].handle, errors[0].slot), (0, Some(3)));
    assert_eq!(errors[0].code.as_deref(), Some("busy"));
    assert_eq!(errors[0].msg, Some(format!("poll failing with status 0x{:02X}", LinkStatus::VC_BUSY.0)));
}

#[test]
fn poll_frames_carry_a_per_session_sequence() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let tags_a = boxed::<(u16, u8, usize)>();
    let tags_b = boxed::<(u16, u8, usize)>();
    let cb = |b: &Arc<Mutex<Vec<(u16, u8, usize)>>>| {
        let b = Arc::clone(b);
        SessionCallbacks {
            poll: Some(Arc::new(move |f: crate::link::frames::PollFrame| b.lock().unwrap().push((f.tag, f.slot, f.payload.len())))),
            ..Default::default()
        }
    };
    let a = r.hub.open_session(Role::Control, None, None, cb(&tags_a));
    let b = r.hub.open_session(Role::Viewer, None, None, cb(&tags_b));
    r.hub.subscribe_polls(a.id(), &[poll_req(0, levels(0), 20.0)]).unwrap();
    run_polls(&r, 200);
    r.hub.subscribe_polls(b.id(), &[poll_req(1, levels(0), 20.0)]).unwrap();
    run_polls(&r, 200);
    let ta = tags_a.lock().unwrap();
    let tb = tags_b.lock().unwrap();
    assert_eq!(ta.len(), 8);
    assert_eq!(tb.len(), 4);
    assert_eq!(ta.iter().map(|t| t.0).collect::<Vec<_>>(), (0..8).collect::<Vec<u16>>(), "a counts from 0 without gaps");
    assert_eq!(tb.iter().map(|t| t.0).collect::<Vec<_>>(), (0..4).collect::<Vec<u16>>(), "b has its own sequence");
    assert!(tb.iter().all(|t| t.1 == 1 && t.2 == 41));
}

#[test]
fn a_poll_subscribe_for_another_handle_is_no_device() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = open(&r.hub, Role::Control);
    assert_eq!(r.hub.subscribe_polls(s.id(), &[poll_req(0, levels(9), 10.0)]).unwrap_err(), LinkStatus::NO_DEVICE);
    assert_eq!(
        r.hub.subscribe_polls(s.id(), &[poll_req(0, levels(0), 10.0), poll_req(1, levels(9), 10.0)]).unwrap_err(),
        LinkStatus::NO_DEVICE
    );
    assert_eq!(r.hub.subscribe_polls(s.id(), &[poll_req(0, levels(0), 10.0)]).unwrap()[0].hz, 10.0);
}

#[test]
fn the_bulk_blob_cant_be_polled() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = open(&r.hub, Role::Admin);
    let bulk = PollSpec { handle: 0, req: 0x40, w_value: 0, w_index: 0x0202, len: 6136 };
    let chunk = PollSpec { req: 0x41, ..bulk };
    let g = r.hub.subscribe_polls(s.id(), &[poll_req(0, bulk, 1.0), poll_req(1, chunk, 1.0)]).unwrap();
    assert!(g.iter().all(|g| g.hz == 0.0));
}

#[test]
fn polls_run_through_the_router_and_through_a_lock() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let holder = open(&r.hub, Role::Control);
    let viewer = open(&r.hub, Role::Viewer);
    let got = boxed::<u16>();
    let g = Arc::clone(&got);
    viewer.set_callbacks(SessionCallbacks {
        poll: Some(Arc::new(move |f: crate::link::frames::PollFrame| g.lock().unwrap().push(f.tag))),
        ..Default::default()
    });
    assert_eq!(r.hub.acquire_lock(holder.id(), 0, Duration::from_secs(30)), LinkStatus::OK);
    r.hub.subscribe_polls(viewer.id(), &[poll_req(0, levels(0), 10.0)]).unwrap();
    run_polls(&r, 500);
    assert_eq!(got.lock().unwrap().len(), 5, "the hub's own reads are not locked out");
    assert!(d.requests().iter().all(|r| r.w_index & 0xFF == 2));
}

#[test]
fn closing_a_session_drops_its_polls() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Viewer);
    r.hub.subscribe_polls(s.id(), &[poll_req(0, levels(0), 10.0)]).unwrap();
    r.hub.close_session(s.id());
    run_polls(&r, 500);
    assert!(!d.command_ids().contains(&cmd::MEAS_LEVELS));
}

/// A subscribe racing a detach answers no_device, never ok with 0 Hz from a
/// stopped scheduler.
#[test]
fn a_poll_subscribe_racing_a_detach_is_never_a_zero_grant() {
    let r = rig();
    let s = open(&r.hub, Role::Control);
    for _ in 0..100 {
        r.hub.attach_device(device("E46058388B1A2E2C"));
        let handle = r.hub.attached_handle().unwrap();
        let hub = Arc::clone(&r.hub);
        let id = s.id();
        let t = std::thread::spawn(move || hub.subscribe_polls(id, &[poll_req(0, levels(handle), 10.0)]));
        r.hub.detach_device();
        if let Ok(granted) = t.join().unwrap() {
            assert!(granted[0].hz > 0.0, "ok carries a real grant");
        }
    }
}

// ── Locks (spec 7.7) ──

#[test]
fn a_lock_names_its_handle() {
    let r = rig();
    let s = open(&r.hub, Role::Control);
    assert_eq!(r.hub.acquire_lock(s.id(), 0, Duration::from_secs(5)), LinkStatus::NO_DEVICE);
    r.hub.attach_device(device("E46058388B1A2E2C"));
    assert_eq!(r.hub.acquire_lock(s.id(), 9, Duration::from_secs(5)), LinkStatus::NO_DEVICE);
    assert_eq!(r.hub.release_lock(s.id(), 9), LinkStatus::NO_DEVICE);
    assert_eq!(r.hub.acquire_lock(s.id(), 0, Duration::from_secs(5)), LinkStatus::OK);
    assert_eq!(r.hub.registry.device(0).unwrap().locked_by, Some(s.id()));
    let other = open(&r.hub, Role::Control);
    assert_eq!(r.hub.acquire_lock(other.id(), 0, Duration::from_secs(5)), LinkStatus::LOCKED);
    assert_eq!(r.hub.run(user_volume(0, 1), other.id(), WAIT).status, LinkStatus::LOCKED);
    assert_eq!(r.hub.release_lock(s.id(), 0), LinkStatus::OK);
    assert_eq!(r.hub.registry.device(0).unwrap().locked_by, None);
}

#[test]
fn a_viewer_cannot_lock() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let v = open(&r.hub, Role::Viewer);
    assert_eq!(r.hub.acquire_lock(v.id(), 0, Duration::from_secs(5)), LinkStatus::DENIED);
}

#[test]
fn a_lock_is_capped_at_60_s() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = open(&r.hub, Role::Control);
    let other = open(&r.hub, Role::Control);
    assert_eq!(r.hub.acquire_lock(s.id(), 0, Duration::from_secs(600)), LinkStatus::OK);
    r.clock.advance(Duration::from_secs(59));
    assert_eq!(r.hub.acquire_lock(other.id(), 0, Duration::from_secs(5)), LinkStatus::LOCKED);
    r.clock.advance(Duration::from_secs(2));
    assert_eq!(r.hub.acquire_lock(other.id(), 0, Duration::from_secs(5)), LinkStatus::OK);
}

/// An expired lock must not leave device.changed naming its holder.
#[test]
fn an_expired_lock_clears_locked_by() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let events = boxed::<RegistryEvent>();
    let e = Arc::clone(&events);
    let s = r.hub.open_session(
        Role::Control,
        None,
        None,
        SessionCallbacks { device_event: Some(Arc::new(move |ev: &RegistryEvent| e.lock().unwrap().push(ev.clone()))), ..Default::default() },
    );
    assert_eq!(r.hub.acquire_lock(s.id(), 0, Duration::from_millis(100)), LinkStatus::OK);
    assert_eq!(r.hub.registry.device(0).unwrap().locked_by, Some(s.id()));
    r.clock.advance(Duration::from_millis(200));
    assert_eq!(r.hub.registry.device(0).unwrap().locked_by, None, "the lapsed lock is cleared without any command");
    let last = events.lock().unwrap().last().cloned();
    match last {
        Some(RegistryEvent::Changed(d)) => assert_eq!(d.locked_by, None),
        other => panic!("expected device.changed, got {other:?}"),
    }
}

#[test]
fn a_closed_sessions_lock_is_released_and_published() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = open(&r.hub, Role::Control);
    r.hub.acquire_lock(s.id(), 0, Duration::from_secs(30));
    r.hub.close_session(s.id());
    assert_eq!(r.hub.registry.device(0).unwrap().locked_by, None);
    let other = open(&r.hub, Role::Control);
    assert_eq!(r.hub.run(user_volume(0, 1), other.id(), WAIT).status, LinkStatus::OK);
}

/// A lock taken while the device detaches never leaves `locked_by` on the
/// offline entry.
#[test]
fn a_lock_racing_a_detach_leaves_no_holder_offline() {
    let r = rig();
    let s = open(&r.hub, Role::Control);
    for _ in 0..100 {
        r.hub.attach_device(device("E46058388B1A2E2C"));
        let handle = r.hub.attached_handle().unwrap();
        let hub = Arc::clone(&r.hub);
        let id = s.id();
        let t = std::thread::spawn(move || hub.acquire_lock(id, handle, Duration::from_secs(5)));
        r.hub.detach_device();
        t.join().unwrap();
        assert_eq!(r.hub.registry.device(handle).unwrap().locked_by, None, "an offline device names no holder");
    }
}

/// Windows HubAuditTests: a session made a viewer gives up its lock.
#[test]
fn a_viewer_gives_up_its_lock() {
    let r = rig();
    r.hub.auth.set_auth_mode(AuthMode::Pin);
    let pin = r.hub.auth.begin_pairing();
    let (client, _) = r.hub.auth.pair(&pin, "Phone", Role::Control, "p").unwrap();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = r.hub.open_session(Role::Control, None, Some(client.cid), SessionCallbacks::default());
    assert_eq!(r.hub.acquire_lock(s.id(), 0, Duration::from_secs(30)), LinkStatus::OK);
    r.hub.auth.set_role(client.cid, Role::Viewer);
    assert_eq!(r.hub.registry.device(0).unwrap().locked_by, None);
}

// ── Snapshot (spec 7.5) ──

#[test]
fn the_snapshot_warms_through_the_router_only_once_a_client_connects() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open_local(&r.hub);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(chunk_reads(&d), 0, "nobody would read it: the local UI is not made to wait");
    let s = open(&r.hub, Role::Viewer);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    let snap = r.hub.current_snapshot().unwrap();
    assert_eq!(snap.wire_version, 32);
    assert_eq!(snap.bulk, FakeHubDevice::blob(32, 6136));
    assert_eq!(chunk_reads(&d), 1);
    // Served from the cache without another read.
    assert_eq!(snapshot_of(&r.hub, 0, s.id()).unwrap().bulk.len(), 6136);
    assert_eq!(chunk_reads(&d), 1);
}

#[test]
fn param_changes_keep_the_snapshot_current() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open(&r.hub, Role::Viewer);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    d.notify(&param_changed(1, 100, &[9, 9, 9, 9], 0));
    assert_eq!(&r.hub.current_snapshot().unwrap().bulk[100..104], &[9, 9, 9, 9]);
}

#[test]
fn a_failed_warm_read_is_retried() {
    let r = rig_with(HubConfig { snapshot_retry_delays: vec![Duration::from_millis(50)], ..config() });
    let d = device("E46058388B1A2E2C");
    let attempts = Arc::new(Mutex::new(0));
    let a = Arc::clone(&attempts);
    d.set_handler(move |req| {
        if req.command_id() == cmd::STORE_ALL_PARAMS_CHUNK && req.w_value == 0 {
            let mut n = a.lock().unwrap();
            *n += 1;
            if *n == 1 {
                return Some(crate::link::frames::CmdResponse { tag: req.tag, status: LinkStatus::VC_BUSY, payload: vec![] });
            }
        }
        None
    });
    r.hub.attach_device(d.clone());
    open(&r.hub, Role::Viewer);
    assert!(wait_until(|| *attempts.lock().unwrap() == 1 && r.clock.pending_timers() >= 2));
    assert!(r.hub.current_snapshot().is_none());
    r.clock.advance_ms(50);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()), "the busy read is tried again");
    assert_eq!(*attempts.lock().unwrap(), 2);
}

#[test]
fn a_cold_cache_is_read_on_demand_as_the_asking_session() {
    let r = rig_with(HubConfig { snapshot_retry_delays: vec![], ..config() });
    let d = device("E46058388B1A2E2C");
    // The blob read times out while `refusing`; `refused` counts the reads
    // answered so, at the moment the board decides (warm reads run on the
    // router's thread, so the test waits for them by this count).
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (on, n) = (Arc::clone(&refusing), Arc::clone(&refused));
    d.set_handler(move |req| {
        use std::sync::atomic::Ordering::SeqCst;
        let blob = req.command_id() == cmd::STORE_ALL_PARAMS_CHUNK && req.direction == Direction::Get;
        (blob && on.load(SeqCst)).then(|| {
            n.fetch_add(1, SeqCst);
            crate::link::frames::CmdResponse { tag: req.tag, status: LinkStatus::TIMEOUT, payload: vec![] }
        })
    });
    let refusals = || refused.load(std::sync::atomic::Ordering::SeqCst);
    let set_refusing = |on: bool| refusing.store(on, std::sync::atomic::Ordering::SeqCst);
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Viewer);
    assert!(wait_until(|| refusals() == 1));
    std::thread::sleep(Duration::from_millis(30));
    assert!(r.hub.current_snapshot().is_none(), "the warm read failed and is not retried");
    assert_eq!(chunk_reads(&d), 1);
    assert_eq!(snapshot_of(&r.hub, 0, s.id()).unwrap_err(), LinkStatus::TIMEOUT, "a failure answers its status");
    set_refusing(false);
    let snap = snapshot_of(&r.hub, 0, s.id()).unwrap();
    assert_eq!(snap.wire_version, 32);
    assert!(r.hub.current_snapshot().is_some(), "the on-demand read warms the cache");
    // As the asking session: a lock applies. The hub's own warm reads (one
    // from the re-attach, one from the holder's session opening on a cold
    // cache) run as the hub, which a lock does not stop: they are refused,
    // and waited for, before the board would answer.
    set_refusing(true);
    r.hub.detach_device();
    let before = refusals();
    r.hub.attach_device(d.clone());
    let holder = open(&r.hub, Role::Control);
    assert!(wait_until(|| refusals() == before + 2), "both warm reads ran");
    assert_eq!(r.hub.acquire_lock(holder.id(), 0, Duration::from_secs(30)), LinkStatus::OK);
    assert!(r.hub.current_snapshot().is_none());
    // The board would answer now: only the lock stops the read.
    set_refusing(false);
    assert_eq!(snapshot_of(&r.hub, 0, s.id()).unwrap_err(), LinkStatus::LOCKED);
}

#[test]
fn a_snapshot_for_another_handle_is_no_device() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = open(&r.hub, Role::Viewer);
    assert_eq!(snapshot_of(&r.hub, 9, s.id()).unwrap_err(), LinkStatus::NO_DEVICE);
    assert_eq!(snapshot_of(&r.hub, 0, 99).unwrap_err(), LinkStatus::NO_DEVICE, "an unknown session");
}

/// Windows HubAuditTests: a firmware seq gap means lost notifications, so
/// the cache is dropped and read again.
#[test]
fn a_firmware_seq_gap_drops_the_snapshot_and_reads_it_again() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open(&r.hub, Role::Viewer);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    d.notify(&param_changed(1, 100, &[1], 0));
    d.notify(&param_changed(2, 100, &[2], 0));
    assert_eq!(r.hub.current_snapshot().unwrap().bulk[100], 2);
    d.notify(&param_changed(5, 100, &[5], 0));
    assert!(r.hub.current_snapshot().is_none(), "three events were lost");
    let before = chunk_reads(&d);
    r.clock.advance_ms(150);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    assert_eq!(chunk_reads(&d), before + 1);
    // The sequence wraps without a gap.
    d.notify(&param_changed(255, 100, &[7], 0));
    assert!(r.hub.current_snapshot().is_none(), "6 → 255 is a gap");
    r.clock.advance_ms(150);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    d.notify(&param_changed(0, 100, &[8], 0));
    assert_eq!(r.hub.current_snapshot().unwrap().bulk[100], 8, "255 → 0 is no gap");
}

#[test]
fn bulk_invalidated_rereads_once_per_burst() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open(&r.hub, Role::Viewer);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    let before = chunk_reads(&d);
    for seq in 1..=3 {
        d.notify(&[0x02, 0x03, 0, seq, 0]);
    }
    assert!(r.hub.current_snapshot().is_none());
    r.clock.advance_ms(150);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(chunk_reads(&d), before + 1, "a burst of invalidations costs one read");
}

#[test]
fn a_detach_drops_the_snapshot() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    open(&r.hub, Role::Viewer);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    r.hub.detach_device();
    assert!(r.hub.current_snapshot().is_none());
}

// ── Stats (spec 7.9) ──

#[test]
fn device_stats_count_commands_and_errors() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Control);
    assert!(wait_until(|| r.hub.current_snapshot().is_some()));
    let before = r.hub.device_stats()[0].clone();
    r.hub.run(get_levels(0), s.id(), WAIT);
    r.hub.run(get_levels(0), s.id(), WAIT);
    d.refuse(cmd::MEAS_LEVELS, Direction::Get, LinkStatus::VC_VALUE);
    r.hub.run(get_levels(0), s.id(), WAIT);
    let after = r.hub.device_stats()[0].clone();
    assert_eq!(after.handle, 0);
    assert_eq!(after.cmds.unwrap() - before.cmds.unwrap(), 3);
    assert_eq!(after.errors.unwrap() - before.errors.unwrap(), 1);
    assert!(after.avg_rtt_ms.unwrap() >= 0.0);
    assert_eq!(after.notify_dropped, Some(0));
    r.hub.detach_device();
    assert!(r.hub.device_stats().is_empty(), "no device, no device stats");
}

/// notify_dropped restarts at each attach, like the other counters.
#[test]
fn notify_dropped_counts_only_this_attachment() {
    let r = rig_with(HubConfig { notify_queue_depth: 1, ..config() });
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let _s = open(&r.hub, Role::Control); // never reads
    for seq in 0..4 {
        d.notify(&param_changed(seq, 16, &[0; 4], 0));
    }
    assert_eq!(r.hub.device_stats()[0].notify_dropped, Some(3));
    r.hub.detach_device();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    assert_eq!(r.hub.device_stats()[0].notify_dropped, Some(0), "a fresh attachment");
}

// ── Auth mode (spec 6.1, 7.12) ──

/// A switch to pairing revokes every token and closes every network
/// session, paired ones included; the local UI stays.
#[test]
fn requiring_pairing_closes_every_network_session() {
    let r = rig();
    assert_eq!(r.hub.auth.auth_mode(), AuthMode::None);
    let closed = boxed::<&'static str>();
    let tell = |name: &'static str| {
        let c = Arc::clone(&closed);
        SessionCallbacks { closed_by_hub: Some(Box::new(move || c.lock().unwrap().push(name))), ..Default::default() }
    };
    let local = r.hub.open_session(Role::Admin, Some(LOCAL), None, tell("local"));
    r.hub.open_session(Role::Admin, None, None, tell("open"));
    let pin = r.hub.auth.begin_pairing();
    let (client, _) = r.hub.auth.pair(&pin, "Phone", Role::Control, "192.168.1.5").unwrap();
    r.hub.open_session(Role::Admin, None, Some(client.cid), tell("paired"));

    r.hub.auth.set_auth_mode(AuthMode::Pin);

    assert_eq!(r.hub.session_count(), 1, "only the local UI remains");
    assert!(r.hub.auth.clients().is_empty(), "every token is revoked");
    let mut c = closed.lock().unwrap().clone();
    c.sort();
    assert_eq!(c, vec!["open", "paired"], "each network session hears 4002");
    assert_eq!(local.role(), Role::Admin);
}

/// A session opened under the gate on the old mode is caught by a switch
/// announced while it was opening.
#[test]
fn a_session_opened_as_the_mode_switches_is_still_closed() {
    let r = rig();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let hub = Arc::clone(&r.hub);
    let opener = std::thread::spawn(move || {
        hub.with_auth_mode_gate(|mode| {
            assert_eq!(mode, AuthMode::None);
            entered_tx.send(()).unwrap();
            proceed_rx.recv().unwrap(); // the switch is written meanwhile
            let closed_tx = Mutex::new(closed_tx);
            hub.open_session(
                Role::Admin,
                None,
                None,
                SessionCallbacks {
                    closed_by_hub: Some(Box::new(move || closed_tx.lock().unwrap().send(()).unwrap())),
                    ..Default::default()
                },
            );
        });
    });
    entered_rx.recv().unwrap();
    let auth = Arc::clone(&r.hub.auth);
    let switcher = std::thread::spawn(move || auth.set_auth_mode(AuthMode::Pin));
    std::thread::sleep(Duration::from_millis(100)); // the switch now waits on the gate
    proceed_tx.send(()).unwrap();
    opener.join().unwrap();
    switcher.join().unwrap();
    closed_rx.recv_timeout(WAIT).expect("closed by the switch");
    assert_eq!(r.hub.session_count(), 0);
}

#[test]
fn open_access_makes_every_session_admin() {
    let r = rig();
    r.hub.auth.set_auth_mode(AuthMode::Pin);
    let viewer = r.hub.open_session(Role::Viewer, None, Some(42), SessionCallbacks::default());
    r.hub.auth.set_auth_mode(AuthMode::None);
    assert_eq!(viewer.role(), Role::Admin);
    // Under open access a stored role change does not demote anyone.
    r.hub.set_role(42, Role::Viewer);
    assert_eq!(viewer.role(), Role::Admin);
}

#[test]
fn revoking_a_client_closes_its_live_sessions() {
    let r = rig();
    r.hub.auth.set_auth_mode(AuthMode::Pin);
    let pin = r.hub.auth.begin_pairing();
    let (client, _) = r.hub.auth.pair(&pin, "Phone", Role::Control, "p").unwrap();
    let closed = Arc::new(Mutex::new(0));
    let c = Arc::clone(&closed);
    let s = r.hub.open_session(
        client.role,
        None,
        Some(client.cid),
        SessionCallbacks { closed_by_hub: Some(Box::new(move || *c.lock().unwrap() += 1)), ..Default::default() },
    );
    let other = open(&r.hub, Role::Control);
    assert_eq!(r.hub.online_client_ids(), std::collections::HashSet::from([client.cid]));
    r.hub.auth.revoke(client.cid);
    assert_eq!(*closed.lock().unwrap(), 1);
    assert!(!s.is_open());
    assert!(r.hub.session(s.id()).is_none());
    assert!(r.hub.session(other.id()).is_some());
}

// ── Device names (spec 7.4) ──

fn names_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("dspi-link-hub-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("link-device-names.json")
}

fn name_writes(d: &FakeHubDevice) -> Vec<CmdRequest> {
    d.requests().into_iter().filter(|r| r.command_id() == cmd::SYS_DEVICE_NAME && r.direction == Direction::Set).collect()
}

fn name_event(seq: u8, name: &str) -> Vec<u8> {
    let mut p = vec![0x02, 0x10, 0, seq, 0, 1, 0, 0];
    p.extend_from_slice(&registry::board_name_payload(name));
    p
}

#[test]
fn an_unnamed_capable_board_adopts_the_stored_name_once() {
    let path = names_path("adopt");
    std::fs::write(&path, r#"{"E46058388B1A2E2C":"Kitchen"}"#).unwrap();
    let r = rig_with(HubConfig { device_names_path: Some(path.clone()), ..config() });
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    assert!(wait_until(|| !name_writes(&d).is_empty()));
    let w = name_writes(&d);
    assert_eq!(w.len(), 1);
    assert_eq!(&w[0].payload[..8], b"Kitchen\0");
    assert_eq!(w[0].payload.len(), 32);
    assert!(wait_until(|| r.hub.registry.stored_name("E46058388B1A2E2C").is_none()), "accepted: the stored name retires");
    r.hub.detach_device();
    r.hub.attach_device(d.clone());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(name_writes(&d).len(), 1, "adoption happens once");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_named_board_is_not_overwritten() {
    let path = names_path("named");
    std::fs::write(&path, r#"{"E46058388B1A2E2C":"Kitchen"}"#).unwrap();
    let r = rig_with(HubConfig { device_names_path: Some(path.clone()), ..config() });
    let d = device("E46058388B1A2E2C");
    d.set_info(|i| i.board_name = Some("Bench".into()));
    r.hub.attach_device(d.clone());
    std::thread::sleep(Duration::from_millis(50));
    assert!(name_writes(&d).is_empty());
    assert_eq!(r.hub.registry.device(0).unwrap().name, "Bench");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_rename_writes_a_capable_board_and_its_notify_updates_the_registry() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Control);
    assert_eq!(rename(&r.hub, 0, "  Living\u{e9}   Room ", s.id()), LinkStatus::OK);
    let w = name_writes(&d);
    assert_eq!(w.len(), 1);
    assert_eq!(&w[0].payload[..12], b"Living Room\0", "unsupported characters dropped, gaps closed");
    assert_eq!(r.hub.registry.device(0).unwrap().name, "DSPi 1A2E2C", "unchanged until the board says so");
    d.notify(&name_event(1, "Living Room"));
    assert_eq!(r.hub.registry.device(0).unwrap().name, "Living Room");
}

#[test]
fn a_rename_is_written_as_the_asking_session() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let v = open(&r.hub, Role::Viewer);
    assert_eq!(rename(&r.hub, 0, "Studio", v.id()), LinkStatus::DENIED, "its role applies");
    assert!(name_writes(&d).is_empty());
}

#[test]
fn a_rename_on_old_firmware_keeps_a_hub_stored_name() {
    let r = rig();
    let d = device("OLDFIRMWARE00001");
    d.set_info(|i| i.board_name = None);
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Control);
    assert_eq!(rename(&r.hub, 0, "Rack", s.id()), LinkStatus::OK);
    assert!(name_writes(&d).is_empty());
    assert_eq!(r.hub.registry.device(0).unwrap().name, "Rack");
    // It can be renamed while offline, too.
    r.hub.detach_device();
    assert_eq!(rename(&r.hub, 0, "Rack 2", s.id()), LinkStatus::OK);
    assert_eq!(r.hub.registry.stored_name("OLDFIRMWARE00001").as_deref(), Some("Rack 2"));
}

#[test]
fn a_rename_of_a_detached_capable_board_or_an_unknown_handle_is_no_device() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let s = open(&r.hub, Role::Control);
    r.hub.detach_device();
    assert_eq!(rename(&r.hub, 0, "Kitchen", s.id()), LinkStatus::NO_DEVICE);
    assert_eq!(rename(&r.hub, 9, "Kitchen", s.id()), LinkStatus::NO_DEVICE);
}

// ── Analyser sharing (spec 7.15) ──

fn rta(id: u16) -> CmdRequest {
    CmdRequest::for_command(1, 0, id, Direction::Set, 0, 0, vec![])
}

fn stops(d: &FakeHubDevice) -> usize {
    d.command_ids().iter().filter(|&&id| id == cmd::MEAS_RTA_STOP).count()
}

/// Windows HubRtaSharingTests: the local UI's STOP waits for a remote band
/// poll.
#[test]
fn the_local_uis_stop_waits_for_a_remote_band_poll() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open_local(&r.hub);
    let remote = open(&r.hub, Role::Viewer);
    let bands = PollSpec { handle: 0, req: 0x23, w_value: 0, w_index: 0x0902, len: 82 };
    assert!(r.hub.subscribe_polls(remote.id(), &[poll_req(0, bands, 10.0)]).unwrap()[0].hz > 0.0);
    assert_eq!(r.hub.run(rta(cmd::MEAS_RTA_STOP), LOCAL, WAIT).status, LinkStatus::OK);
    assert_eq!(stops(&d), 0);
    r.hub.unsubscribe_polls(remote.id(), &[0]);
    r.hub.run(rta(cmd::MEAS_RTA_STOP), LOCAL, WAIT);
    assert_eq!(stops(&d), 1);
}

#[test]
fn a_remote_stop_waits_for_the_local_ui_watching() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    open_local(&r.hub);
    let remote = open(&r.hub, Role::Control);
    r.hub.run(CmdRequest::for_command(1, 0, cmd::MEAS_RTA_BANDS, Direction::Get, 0, 82, vec![]), LOCAL, WAIT);
    assert_eq!(r.hub.run(rta(cmd::MEAS_RTA_STOP), remote.id(), WAIT).status, LinkStatus::OK);
    assert_eq!(stops(&d), 0);
    // The local UI went away: nothing is sent, the firmware idles itself.
    r.hub.close_session(LOCAL);
    r.hub.run(rta(cmd::MEAS_RTA_STOP), remote.id(), WAIT);
    assert_eq!(stops(&d), 1);
}

// ── Lifecycle ──

#[test]
fn a_replacement_device_is_routable_on_its_own_handle() {
    let r = rig();
    let first = device("AAAA000000000001");
    r.hub.attach_device(first.clone());
    let s = open(&r.hub, Role::Control);
    let second = device("BBBB000000000002");
    r.hub.attach_device(second.clone());
    assert_eq!(r.hub.attached_handle(), Some(1));
    assert_eq!(r.hub.run(get_levels(0), s.id(), WAIT).status, LinkStatus::NO_DEVICE, "the old handle is gone");
    assert_eq!(r.hub.run(get_levels(1), s.id(), WAIT).status, LinkStatus::OK);
    assert!(first.command_ids().iter().all(|&id| id != cmd::MEAS_LEVELS));
    assert_eq!(r.hub.registry.device(0).unwrap().state, crate::link::messages::DeviceState::Offline);
    assert!(!first.has_sink());
}

#[test]
fn an_unplugged_board_answers_no_device_and_is_reaped_after_the_grace() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Control);
    d.set_connected(false);
    assert_eq!(r.hub.run(get_levels(0), s.id(), WAIT).status, LinkStatus::NO_DEVICE);
    r.hub.detach_device();
    r.clock.advance(Duration::from_secs(50));
    assert!(r.hub.registry.device(0).is_some());
    r.clock.advance(Duration::from_secs(20)); // the 10 s reaper runs past the 60 s grace
    assert!(r.hub.registry.device(0).is_none());
}

#[test]
fn shutdown_closes_everything() {
    let r = rig();
    let d = device("E46058388B1A2E2C");
    r.hub.attach_device(d.clone());
    let s = open(&r.hub, Role::Control);
    r.hub.shutdown();
    assert!(!r.hub.is_device_attached());
    assert_eq!(r.hub.session_count(), 0);
    assert!(!s.is_open());
}

/// The hub holds no strong references to itself: dropping it ends it. Its
/// worker threads hold only weak ones, upgraded for a moment while they run,
/// so the last of those may still be finishing when the test's own goes.
#[test]
fn the_hub_is_freed_when_dropped() {
    let r = rig();
    r.hub.attach_device(device("E46058388B1A2E2C"));
    open(&r.hub, Role::Control);
    let weak = Arc::downgrade(&r.hub);
    r.hub.shutdown();
    drop(r.hub);
    assert!(wait_until(|| weak.upgrade().is_none()));
}

/// Whoever sends a board to its bootloader, it is waited for (macOS
/// `LinkHub.expectReturn`).
#[test]
fn a_restart_asked_for_by_a_session_is_told() {
    let r = rig();
    let told = boxed::<String>();
    let t = Arc::clone(&told);
    r.hub.set_on_restart(move |s| t.lock().unwrap().push(s.to_string()));
    r.hub.attach_device(device("E46058388B1A2E2C"));
    let handle = r.hub.attached_handle().unwrap();
    let remote = open(&r.hub, Role::Admin);
    r.hub.run(get_levels(handle), remote.id(), WAIT);
    assert!(told.lock().unwrap().is_empty());
    r.hub.run(CmdRequest::for_command(3, handle, cmd::SYS_ENTER_BOOTLOADER, Direction::Set, 0, 0, vec![]), remote.id(), WAIT);
    assert_eq!(*told.lock().unwrap(), ["E46058388B1A2E2C"]);
}
