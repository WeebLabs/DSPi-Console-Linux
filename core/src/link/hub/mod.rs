//! The DSPi Link hub core (spec 5–8): everything a hub does except the
//! sockets. A server (the next phase, on tokio) authenticates connections,
//! opens a [`HubSession`] for each, and turns their requests into calls
//! here; the local UI is session 1 and goes through the same router.
//!
//! Port of the macOS `LinkHub`, with the Windows hub's choices where the two
//! differ: polls run through the router (so a poll can never split a chunk
//! session), SETs that never notify are not attributed, the snapshot is not
//! read while no remote session is connected, a firmware sequence gap
//! invalidates the snapshot, and a session demoted to viewer loses its lock.

pub mod auth;
pub mod clock;
pub mod device;
pub mod events;
pub mod poll;
pub mod registry;
pub mod relay;
pub mod router;
pub mod slot;
pub mod snapshot;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

pub use crate::link::frames::SessionId;
use crate::link::frames::{resync_reason, CmdRequest, CmdResponse, Direction, PollFrame};
use crate::link::messages::{AuthMode, DeviceState, HubDeviceStats, PollError};
use crate::link::policy::{Policy, Role};
use crate::link::status::{error_code_for, LinkStatus};

use self::auth::{AuthEvent, AuthStore};
use self::clock::{Clock, SystemClock, ThreadTimers, Timers};
use self::device::{cmd, decode_name_field, HubDevice, HubDeviceInfo, DEVICE_NAME_LEN};
use self::poll::{PollConfig, PollGrant, PollRequest, PollScheduler};
use self::registry::{board_name, board_name_payload, DeviceRegistry, OfflineNote, RegisteredDevice, RegistryEvent, RenameOutcome};
use self::relay::{NotifyRelay, RelayItem, RelayQueue, Waker};
use self::router::{session_ids, CommandRouter, RouterConfig, RouterSession};
pub use self::router::LocalAdmission;
use self::slot::HubLinkSlot;
use self::snapshot::{DeviceSnapshot, SnapshotCache};

/// The longest lock a session may take (spec 7.7).
pub const MAX_LOCK_TIMEOUT: Duration = Duration::from_secs(60);

/// What a hub can be tuned with; the defaults are the spec's.
#[derive(Clone, Debug)]
pub struct HubConfig {
    pub router: RouterConfig,
    pub poll: PollConfig,
    pub notify_queue_depth: usize,
    /// A host-sourced notification is attributed to a write this recent.
    pub attribution_window: Duration,
    /// A failed warm-up read is retried after each of these (macOS).
    pub snapshot_retry_delays: Vec<Duration>,
    /// The re-read after an invalidation waits this long; a burst costs one.
    pub snapshot_refresh_delay: Duration,
    pub reap_interval: Duration,
    /// `link-device-names.json`; none keeps names in memory only.
    pub device_names_path: Option<PathBuf>,
}

impl Default for HubConfig {
    fn default() -> Self {
        HubConfig {
            router: RouterConfig::default(),
            poll: PollConfig::default(),
            notify_queue_depth: 256,
            attribution_window: Duration::from_millis(500),
            snapshot_retry_delays: [500, 1000, 2000, 4000, 8000].into_iter().map(Duration::from_millis).collect(),
            snapshot_refresh_delay: Duration::from_millis(150),
            reap_interval: Duration::from_secs(10),
            device_names_path: None,
        }
    }
}

pub type PollCallback = Arc<dyn Fn(PollFrame) + Send + Sync>;
pub type PollErrorCallback = Arc<dyn Fn(PollError) + Send + Sync>;
pub type RegistryEventCallback = Arc<dyn Fn(&RegistryEvent) + Send + Sync>;

/// How the hub reaches a session's owner. Notifications are pulled with
/// [`HubSession::next_notify`]; `notify_ready` says there is something to
/// pull (it runs when the queue goes from empty to non-empty, on whatever
/// thread published, under no hub lock).
#[derive(Default)]
pub struct SessionCallbacks {
    pub notify_ready: Option<Waker>,
    pub poll: Option<PollCallback>,
    pub poll_error: Option<PollErrorCallback>,
    pub device_event: Option<RegistryEventCallback>,
    /// The hub closed the session (revoked, or pairing turned on): close the
    /// connection with 4002. Runs once, after the session is released.
    pub closed_by_hub: Option<Box<dyn FnOnce() + Send>>,
}

/// One session as the hub sees it.
pub struct HubSession {
    id: SessionId,
    role: Mutex<Role>,
    client_id: Option<i64>,
    poll_tag: Mutex<u16>,
    callbacks: Mutex<SessionCallbacks>,
    waker: Arc<Mutex<Option<Waker>>>,
    queue: Arc<RelayQueue>,
}

impl HubSession {
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// The live role; the router reads it for every command.
    pub fn role(&self) -> Role {
        *self.role.lock().unwrap()
    }

    pub fn client_id(&self) -> Option<i64> {
        self.client_id
    }

    /// The next NOTIFY or RESYNC for this session, in order.
    pub fn next_notify(&self) -> Option<RelayItem> {
        self.queue.pop()
    }

    pub fn pending_notifies(&self) -> usize {
        self.queue.pending_notifies()
    }

    pub fn is_open(&self) -> bool {
        !self.queue.is_closed()
    }

    /// Replaces the callbacks (a connection sets them once it is ready).
    pub fn set_callbacks(&self, callbacks: SessionCallbacks) {
        *self.waker.lock().unwrap() = callbacks.notify_ready.clone();
        *self.callbacks.lock().unwrap() = callbacks;
    }

    fn set_role(&self, role: Role) {
        *self.role.lock().unwrap() = role;
    }

    fn next_poll_tag(&self) -> u16 {
        let mut t = self.poll_tag.lock().unwrap();
        let tag = *t;
        *t = t.wrapping_add(1);
        tag
    }

    /// Drops every callback (they capture the connection) and returns the
    /// closed-by-hub one.
    fn clear(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.waker.lock().unwrap().take();
        let mut cb = self.callbacks.lock().unwrap();
        let closed = cb.closed_by_hub.take();
        *cb = SessionCallbacks::default();
        closed
    }
}

impl std::fmt::Debug for HubSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubSession").field("id", &self.id).field("role", &self.role()).field("client_id", &self.client_id).finish()
    }
}

#[derive(Default)]
struct Attachment {
    /// The slot below, as the router and scheduler see it.
    device: Option<Arc<dyn HubDevice>>,
    /// The link under the attachment, replaceable without a new handle.
    slot: Option<Arc<HubLinkSlot>>,
    router: Option<CommandRouter>,
    scheduler: Option<PollScheduler>,
    handle: u8,
    serial: String,
    last_seq: Option<u8>,
    dropped_at_attach: u64,
}

struct Sessions {
    map: HashMap<SessionId, Arc<HubSession>>,
    next_id: SessionId,
}

pub struct LinkHub {
    weak: Weak<LinkHub>,
    pub policy: Arc<Policy>,
    pub auth: Arc<AuthStore>,
    pub registry: Arc<DeviceRegistry>,
    snapshot: SnapshotCache,
    relay: NotifyRelay,
    clock: Arc<dyn Clock>,
    timers: Arc<dyn Timers>,
    config: HubConfig,
    attachment: Mutex<Attachment>,
    sessions: Mutex<Sessions>,
    auth_mode_gate: Mutex<()>,
    legacy: Mutex<Option<(u8, String)>>,
    refresh_pending: AtomicBool,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    on_restart: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    started_at: Instant,
}

fn is_remote(id: SessionId) -> bool {
    id != session_ids::LOCAL && id != session_ids::INTERNAL
}

/// Whether the firmware tags a v2 notification as a host or bulk write
/// (source 1 or 2), the only kind a session caused. The source byte sits
/// where each event puts it: PARAM_CHANGED and CS_AUX at 8,
/// BULK_INVALIDATED at 4, RTA_CONFIG at 16, the name events at 5.
pub fn is_host_sourced(packet: &[u8]) -> bool {
    if packet.len() < 2 || packet[0] != 0x02 {
        return false;
    }
    let offset = match packet[1] {
        0x02 | 0x0C => 8,
        0x03 => 4,
        0x0D => 16,
        0x0F | 0x10 => 5,
        _ => return false,
    };
    matches!(packet.get(offset), Some(1) | Some(2))
}

/// A SET on the RADIO page: local only, whatever the role (a client could
/// replace this hub's link or cut the one it travels on).
pub fn is_radio_set(request: &CmdRequest) -> bool {
    request.direction == Direction::Set && (request.command_id() >> 8) as u8 == cmd::RADIO_PAGE
}

const EVENT_BULK_INVALIDATED: u8 = 0x03;
const EVENT_DEVICE_NAME: u8 = 0x10;

impl LinkHub {
    /// A hub on the system clock and a timer thread.
    pub fn new(policy: Arc<Policy>, auth: Arc<AuthStore>, config: HubConfig) -> Arc<LinkHub> {
        Self::with_clock(policy, auth, config, Arc::new(SystemClock), Arc::new(ThreadTimers::default()))
    }

    pub fn with_clock(
        policy: Arc<Policy>,
        auth: Arc<AuthStore>,
        config: HubConfig,
        clock: Arc<dyn Clock>,
        timers: Arc<dyn Timers>,
    ) -> Arc<LinkHub> {
        let registry = Arc::new(DeviceRegistry::new(config.device_names_path.clone(), Arc::clone(&clock)));
        let hub = Arc::new_cyclic(|weak| LinkHub {
            weak: weak.clone(),
            policy,
            auth,
            registry,
            snapshot: SnapshotCache::new(Arc::clone(&clock)),
            relay: NotifyRelay::new(config.notify_queue_depth),
            clock: Arc::clone(&clock),
            timers,
            config,
            attachment: Mutex::new(Attachment::default()),
            sessions: Mutex::new(Sessions { map: HashMap::new(), next_id: 2 }),
            auth_mode_gate: Mutex::new(()),
            legacy: Mutex::new(None),
            refresh_pending: AtomicBool::new(false),
            on_change: Mutex::new(None),
            on_restart: Mutex::new(None),
            started_at: clock.now(),
        });
        let w = Arc::downgrade(&hub);
        hub.registry.set_listener(move |ev| {
            if let Some(h) = w.upgrade() {
                h.broadcast_device_event(ev);
            }
        });
        let w = Arc::downgrade(&hub);
        hub.auth.add_listener(move |ev| {
            let Some(h) = w.upgrade() else { return };
            match ev {
                AuthEvent::ClientRevoked(cid) => h.close_sessions(*cid),
                AuthEvent::ClientRoleChanged { cid, role } => h.set_role(*cid, *role),
                AuthEvent::AuthModeChanged(mode) => h.auth_mode_changed(*mode),
                _ => {}
            }
        });
        hub.schedule_reaper();
        hub
    }

    /// Runs on attach, detach, session open and close, and registry changes
    /// (the advertiser and the settings UI refresh from it).
    /// Told the serial of the attached board when a session sends it to its
    /// bootloader.
    pub fn set_on_restart(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        *self.on_restart.lock().unwrap() = Some(Arc::new(f));
    }

    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_change.lock().unwrap() = Some(Arc::new(f));
    }

    fn changed(&self) {
        let f = self.on_change.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    fn schedule_reaper(&self) {
        let w = self.weak.clone();
        self.timers.after(
            self.config.reap_interval,
            Box::new(move || {
                let Some(h) = w.upgrade() else { return };
                h.registry.reap_offline();
                // A lock that lapsed unannounced stops being published.
                let (router, handle) = h.current_router();
                if let Some(r) = router {
                    h.publish_lock_holder(&r, handle);
                }
                h.schedule_reaper();
            }),
        );
    }

    pub fn uptime(&self) -> Duration {
        self.clock.now().saturating_duration_since(self.started_at)
    }

    // ── Device lifecycle ──

    /// Attaches a board: registers it, builds its router and scheduler,
    /// takes its notifications, and warms the snapshot if a client is
    /// connected. Replaces a board already attached.
    pub fn attach_device(&self, link: Arc<dyn HubDevice>) {
        self.detach_device();
        let info = link.info();
        // The router holds the slot, so the link under it can change (USB to
        // Wi-Fi and back) with the handle, polls and lock kept (spec 9.1.2).
        let slot = HubLinkSlot::new(link, info.clone());
        let device: Arc<dyn HubDevice> = slot.clone();
        let returning = self.registry.device_by_serial(&info.serial).is_some();
        let registered = self.registry.device_online(info.clone());
        let handle = registered.handle;
        let router = CommandRouter::new(
            handle,
            Arc::clone(&device),
            Arc::clone(&self.policy),
            Arc::clone(&self.clock),
            self.config.router.clone(),
        );
        // Over USB polls take their turn in the router like any command;
        // over a wireless link they go beside it.
        let poll_router = router.clone();
        let wait = self.config.router.ble_bulk_timeout + Duration::from_secs(1);
        let w_poll = self.weak.clone();
        let w_err = self.weak.clone();
        let scheduler = PollScheduler::new(
            Arc::new(move |request: CmdRequest| poll_router.run_poll(request, wait)),
            Arc::clone(&self.policy),
            Arc::new(move |session, slot, handle, payload| {
                if let Some(h) = w_poll.upgrade() {
                    h.deliver_poll(session, slot, handle, payload);
                }
            }),
            Some(Arc::new(move |session, slot, handle, status| {
                if let Some(h) = w_err.upgrade() {
                    h.deliver_poll_error(session, slot, handle, status);
                }
            })),
            Arc::clone(&self.clock),
            self.config.poll.clone(),
        );
        scheduler.set_max_requests_per_second(poll::max_requests_over(&info.link));
        let s2 = scheduler.clone();
        router.set_other_session_polls(Some(Arc::new(move |codes: &HashSet<u16>, excluding| s2.sessions_subscribed(codes, excluding))));
        {
            let mut a = self.attachment.lock().unwrap();
            *a = Attachment {
                device: Some(Arc::clone(&device)),
                slot: Some(slot),
                router: Some(router.clone()),
                scheduler: Some(scheduler),
                handle,
                serial: info.serial.clone(),
                last_seq: None,
                dropped_at_attach: self.relay.dropped_count(),
            };
        }
        let w = self.weak.clone();
        device.set_notification_sink(Some(Arc::new(move |packet: &[u8]| {
            if let Some(h) = w.upgrade() {
                h.ingest(packet);
            }
        })));
        self.changed();
        self.warm_snapshot(0);
        if returning {
            // Clients holding state for this board re-read it. The local UI
            // reloads on attach by itself.
            self.relay.resync_all(handle, resync_reason::DEVICE_REATTACHED, &HashSet::from([session_ids::LOCAL]));
        }
        // An accepted write retires the stored name at once, so adoption runs
        // at most once even if the confirming notify is lost.
        if let Some(name) = self.registry.adoption_name(&info) {
            let serial = info.serial.clone();
            let w = self.weak.clone();
            self.write_board_name(&name, None, Box::new(move |status| {
                if status == LinkStatus::OK {
                    if let Some(h) = w.upgrade() {
                        h.registry.adoption_accepted(&serial);
                    }
                }
            }));
        }
    }

    /// Detaches the board: queued commands answer NO_DEVICE, polls stop, the
    /// lock goes, and the device is listed offline. A no-op with none.
    pub fn detach_device(&self) {
        self.detach_device_because(None);
    }

    /// [`LinkHub::detach_device`] saying why, so clients can show it (spec
    /// 7.4 `offline_reason`, `holder`; macOS `detachDevice(offlineReason:)`).
    pub fn detach_device_because(&self, note: Option<OfflineNote>) {
        let a = std::mem::take(&mut *self.attachment.lock().unwrap());
        let Some(device) = a.device else { return };
        device.set_notification_sink(None);
        if let Some(s) = &a.scheduler {
            s.stop();
        }
        if let Some(r) = &a.router {
            r.set_other_session_polls(None);
            r.shutdown();
        }
        self.registry.device_offline_because(&a.serial, note);
        self.snapshot.invalidate();
        self.changed();
    }

    /// The attached board as its current link describes it.
    pub fn attached_info(&self) -> Option<HubDeviceInfo> {
        let slot = self.attachment.lock().unwrap().slot.clone();
        slot.map(|s| s.info())
    }

    /// True while the attached board's link was taken away for a move
    /// and nothing replaced it yet.
    pub fn attached_link_is_empty(&self) -> bool {
        let slot = self.attachment.lock().unwrap().slot.clone();
        slot.is_some_and(|s| s.is_empty())
    }

    /// Moves the attached board to another link (Wi-Fi to Bluetooth or
    /// back, or to USB), or takes its link away while the other one is tried (`None`).
    /// The handle, router, polls and lock stay; commands queued for the old
    /// link answer NO_DEVICE. With a new link, clients get `device.changed`
    /// (its `link`) and RESYNC reason 1, and the snapshot is read again
    /// (macOS `LinkHub.switchLink`, spec 9.1.2). False, and nothing changes,
    /// when no board with `info.serial` is attached.
    pub fn switch_link(&self, link: Option<Arc<dyn HubDevice>>, info: HubDeviceInfo) -> bool {
        let (slot, handle, scheduler) = {
            let mut a = self.attachment.lock().unwrap();
            let Some(slot) = a.slot.clone() else { return false };
            if !a.serial.eq_ignore_ascii_case(&info.serial) {
                return false;
            }
            // The new link's first event may follow a gap the old one never
            // delivered; the re-read below covers it.
            a.last_seq = None;
            (slot, a.handle, a.scheduler.clone())
        };
        let back = link.is_some();
        slot.replace(link, info.clone());
        if !back {
            return true;
        }
        if let Some(s) = scheduler {
            s.set_max_requests_per_second(poll::max_requests_over(&info.link));
        }
        self.registry.device_online(info);
        self.snapshot.invalidate();
        self.changed();
        self.warm_snapshot(0);
        self.relay.resync_all(handle, resync_reason::DEVICE_REATTACHED, &HashSet::from([session_ids::LOCAL]));
        true
    }

    pub fn is_device_attached(&self) -> bool {
        self.attachment.lock().unwrap().device.is_some()
    }

    /// The attached device's handle.
    pub fn attached_handle(&self) -> Option<u8> {
        let a = self.attachment.lock().unwrap();
        a.device.as_ref().map(|_| a.handle)
    }

    fn current_router(&self) -> (Option<CommandRouter>, u8) {
        let a = self.attachment.lock().unwrap();
        (a.router.clone(), a.handle)
    }

    fn router_for(&self, handle: u8) -> Option<CommandRouter> {
        let a = self.attachment.lock().unwrap();
        if a.device.is_some() && a.handle == handle {
            a.router.clone()
        } else {
            None
        }
    }

    fn scheduler_for(&self, handle: u8) -> Option<PollScheduler> {
        let a = self.attachment.lock().unwrap();
        if a.device.is_some() && a.handle == handle {
            a.scheduler.clone()
        } else {
            None
        }
    }

    /// Lists a board the hub cannot drive (pre-1.1.7 firmware), so clients
    /// see it and why (spec 7.4). Nothing is forwarded to it.
    pub fn list_legacy(&self, info: HubDeviceInfo) {
        let serial = info.serial.clone();
        let registered = self.registry.device_online(info);
        *self.legacy.lock().unwrap() = Some((registered.handle, serial));
        // The registry event fired before the handle was known to be legacy.
        self.changed();
    }

    pub fn unlist_legacy(&self) {
        let taken = self.legacy.lock().unwrap().take();
        if let Some((_, serial)) = taken {
            self.registry.device_offline(&serial);
        }
    }

    pub fn is_legacy(&self, handle: u8) -> bool {
        self.legacy.lock().unwrap().as_ref().is_some_and(|(h, _)| *h == handle)
    }

    /// The devices clients are offered: neither offline nor legacy.
    pub fn shared_devices(&self) -> Vec<RegisteredDevice> {
        self.registry.devices().into_iter().filter(|d| d.state != DeviceState::Offline && !self.is_legacy(d.handle)).collect()
    }

    // ── Notifications ──

    /// One notification packet from the attached board: attributes it,
    /// keeps the snapshot current, and relays it (v2 only) to every session.
    /// Returns the origin. Called by the device's sink, or by its owner.
    pub fn ingest(&self, packet: &[u8]) -> SessionId {
        self.ingest_with(packet, None)
    }

    /// [`LinkHub::ingest`] for a device that attributes its own
    /// notifications ([`HubDevice::attributes_writes`]): `origin` is the
    /// session the device found for the packet.
    pub fn ingest_attributed(&self, packet: &[u8], origin: SessionId) -> SessionId {
        self.ingest_with(packet, Some(origin))
    }

    fn ingest_with(&self, packet: &[u8], known_origin: Option<SessionId>) -> SessionId {
        let (router, handle, serial) = {
            let a = self.attachment.lock().unwrap();
            if a.device.is_none() {
                return 0;
            }
            (a.router.clone(), a.handle, a.serial.clone())
        };
        // The device only says a packet was host-written; which session's
        // write it was, only the router (or the device itself) knows.
        let origin = match known_origin {
            Some(o) => o,
            None if is_host_sourced(packet) => {
                router.as_ref().map_or(0, |r| r.consume_attribution(self.config.attribution_window))
            }
            None => 0,
        };
        if packet.len() < 2 || packet[0] != 0x02 || packet[1] == 0x00 {
            return origin;
        }
        // The firmware numbers every v2 event as it queues it; a jump means
        // its queue overflowed, so the cache missed changes (clients see the
        // same gap in the relayed packets and re-read).
        let mut lost = false;
        if let Some(&seq) = packet.get(3) {
            let mut a = self.attachment.lock().unwrap();
            lost = a.last_seq.is_some_and(|last| seq != last.wrapping_add(1));
            a.last_seq = Some(seq);
        }
        if lost {
            self.snapshot.invalidate();
            self.refresh_snapshot_soon();
        }
        match packet[1] {
            EVENT_BULK_INVALIDATED => {
                self.snapshot.invalidate();
                self.refresh_snapshot_soon();
            }
            EVENT_DEVICE_NAME => {
                if packet.len() >= 8 + DEVICE_NAME_LEN {
                    let name = decode_name_field(&packet[8..8 + DEVICE_NAME_LEN]);
                    self.registry.board_name_stored(&serial, &name);
                }
            }
            _ => {
                self.snapshot.apply_param_change(packet);
            }
        }
        self.relay.publish(handle, origin, packet);
        origin
    }

    // ── Snapshot (spec 7.5) ──

    fn bulk_read(handle: u8) -> CmdRequest {
        CmdRequest::for_command(0, handle, cmd::STORE_ALL_PARAMS, Direction::Get, 0, u16::MAX, vec![])
    }

    /// Reads the blob through the router as the hub, so it takes its turn
    /// and respects locks like any command. Only clients read it: with none,
    /// the local UI is not made to wait behind a read nobody will use.
    fn warm_snapshot(&self, attempt: usize) {
        if self.remote_session_count() == 0 {
            return;
        }
        let (Some(router), handle) = self.current_router() else { return };
        let token = self.snapshot.begin_read();
        let w = self.weak.clone();
        let r2 = router.clone();
        router.submit(
            Self::bulk_read(handle),
            RouterSession::internal(),
            Box::new(move |result| {
                let Some(h) = w.upgrade() else { return };
                let response = result.response;
                if response.status == LinkStatus::OK && !response.payload.is_empty() {
                    // Refused because the blob was invalidated during the
                    // read: read again, or the cache stays cold.
                    if !h.snapshot.set_bulk(&response.payload, token) {
                        h.refresh_snapshot_soon();
                    }
                    return;
                }
                log::info!("link hub: snapshot read answered {:?}", response.status);
                // NO_DEVICE means the board is gone; its successor warms itself.
                if response.status == LinkStatus::NO_DEVICE || attempt >= h.config.snapshot_retry_delays.len() {
                    return;
                }
                let delay = h.config.snapshot_retry_delays[attempt];
                let w = h.weak.clone();
                h.timers.after(
                    delay,
                    Box::new(move || {
                        let Some(h) = w.upgrade() else { return };
                        let current = h.current_router().0;
                        if current.is_some_and(|c| c.same(&r2)) && !h.snapshot.has_bulk() {
                            h.warm_snapshot(attempt + 1);
                        }
                    }),
                );
            }),
        );
    }

    /// A moment after an invalidation, read again; a burst costs one read.
    fn refresh_snapshot_soon(&self) {
        if self.refresh_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let w = self.weak.clone();
        self.timers.after(
            self.config.snapshot_refresh_delay,
            Box::new(move || {
                if let Some(h) = w.upgrade() {
                    h.refresh_pending.store(false, Ordering::SeqCst);
                    h.warm_snapshot(0);
                }
            }),
        );
    }

    pub fn current_snapshot(&self) -> Option<DeviceSnapshot> {
        self.snapshot.snapshot()
    }

    /// The cache's generation (tests and diagnostics).
    pub fn snapshot_generation(&self) -> u64 {
        self.snapshot.generation()
    }

    /// `device.snapshot`: the cached copy, or while the cache is cold one
    /// bulk read as the asking session (its role and the lock apply), which
    /// also fills the cache. The completion runs on any thread.
    pub fn snapshot(
        &self,
        handle: u8,
        session: SessionId,
        done: Box<dyn FnOnce(Result<DeviceSnapshot, LinkStatus>) + Send>,
    ) {
        if self.is_legacy(handle) {
            return done(Err(LinkStatus::UNSUPPORTED));
        }
        if self.session(session).is_none() || self.router_for(handle).is_none() {
            return done(Err(LinkStatus::NO_DEVICE));
        }
        if let Some(cached) = self.snapshot.snapshot() {
            return done(Ok(cached));
        }
        let token = self.snapshot.begin_read();
        let w = self.weak.clone();
        let clock = Arc::clone(&self.clock);
        self.submit(
            Self::bulk_read(handle),
            session,
            Box::new(move |response| {
                if response.status != LinkStatus::OK || response.payload.is_empty() {
                    let status = if response.status == LinkStatus::OK { LinkStatus::ERROR } else { response.status };
                    return done(Err(status));
                }
                let stored = w.upgrade().and_then(|h| {
                    h.snapshot.set_bulk(&response.payload, token);
                    h.snapshot.snapshot()
                });
                done(Ok(stored.unwrap_or_else(|| DeviceSnapshot {
                    wire_version: response.payload[0],
                    bulk: response.payload,
                    status: None,
                    updated_at: clock.wall(),
                    age: Duration::ZERO,
                })));
            }),
        );
    }

    // ── Sessions ──

    /// Registers a session. The local UI passes id 1; remote sessions pass
    /// none and get the next free id.
    pub fn open_session(
        &self,
        role: Role,
        id: Option<SessionId>,
        client_id: Option<i64>,
        callbacks: SessionCallbacks,
    ) -> Arc<HubSession> {
        let waker_slot: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(callbacks.notify_ready.clone()));
        let slot = Arc::clone(&waker_slot);
        let relay_waker: Waker = Arc::new(move || {
            let w = slot.lock().unwrap().clone();
            if let Some(w) = w {
                w();
            }
        });
        let session = {
            let mut s = self.sessions.lock().unwrap();
            let sid = id.unwrap_or_else(|| allocate_session_id(&mut s));
            let queue = self.relay.add_session(sid, relay_waker);
            let session = Arc::new(HubSession {
                id: sid,
                role: Mutex::new(role),
                client_id,
                poll_tag: Mutex::new(0),
                callbacks: Mutex::new(callbacks),
                waker: waker_slot,
                queue,
            });
            if let Some(old) = s.map.insert(sid, Arc::clone(&session)) {
                old.clear();
            }
            session
        };
        // The first client: warm the snapshot it will likely ask for.
        if is_remote(session.id) && !self.snapshot.has_bulk() {
            self.warm_snapshot(0);
        }
        self.changed();
        session
    }

    /// Releases everything a session held: queue, polls, lock, analyser
    /// watching.
    pub fn close_session(&self, id: SessionId) {
        let closing = self.sessions.lock().unwrap().map.remove(&id);
        let Some(closing) = closing else { return };
        self.release(&closing);
        self.changed();
    }

    fn release(&self, closing: &HubSession) -> Option<Box<dyn FnOnce() + Send>> {
        let tell = closing.clear();
        self.relay.remove_session(closing.id);
        let (router, scheduler, handle) = {
            let a = self.attachment.lock().unwrap();
            (a.router.clone(), a.scheduler.clone(), a.handle)
        };
        if let Some(s) = scheduler {
            s.unsubscribe_all(closing.id);
        }
        if let Some(r) = router {
            r.session_did_close(closing.id);
            self.publish_lock_holder(&r, handle);
        }
        tell
    }

    fn close_by_hub(&self, victims: Vec<Arc<HubSession>>) {
        for s in victims {
            let removed = {
                let mut t = self.sessions.lock().unwrap();
                match t.map.get(&s.id) {
                    Some(cur) if Arc::ptr_eq(cur, &s) => t.map.remove(&s.id).is_some(),
                    _ => false,
                }
            };
            if removed {
                if let Some(tell) = self.release(&s) {
                    tell();
                }
            }
        }
        self.changed();
    }

    /// Closes every session of a client (revoked), telling each.
    pub fn close_sessions(&self, cid: i64) {
        let victims: Vec<_> = self.sessions.lock().unwrap().map.values().filter(|s| s.client_id == Some(cid)).cloned().collect();
        if !victims.is_empty() {
            self.close_by_hub(victims);
        }
    }

    /// Serialises reading the auth mode and opening a session against a mode
    /// change, so a session opened on the old mode is already listed when
    /// the change applies. The body must not call into the auth store.
    pub fn with_auth_mode_gate<T>(&self, body: impl FnOnce(AuthMode) -> T) -> T {
        let _g = self.auth_mode_gate.lock().unwrap();
        body(self.auth.auth_mode())
    }

    /// Open access makes every remote session an admin. Requiring pairing
    /// closes those let in while open (no client behind them, or one since
    /// forgotten); a paired one goes back to its stored role (the store has
    /// usually revoked them all already). The local UI stays.
    pub fn auth_mode_changed(&self, mode: AuthMode) {
        let mut victims = Vec::new();
        let mut demoted = Vec::new();
        {
            let _g = self.auth_mode_gate.lock().unwrap();
            let remote: Vec<_> = self.sessions.lock().unwrap().map.values().filter(|s| is_remote(s.id)).cloned().collect();
            for s in remote {
                match mode {
                    AuthMode::None => s.set_role(Role::Admin),
                    AuthMode::Pin => match s.client_id.and_then(|cid| self.auth.client(cid)) {
                        Some(client) => {
                            s.set_role(client.role);
                            if client.role == Role::Viewer {
                                demoted.push(s.id);
                            }
                        }
                        None => victims.push(s),
                    },
                }
            }
        }
        for id in demoted {
            self.release_lock_anywhere(id);
        }
        if !victims.is_empty() {
            self.close_by_hub(victims);
        }
    }

    /// A client's role changed: applies from its sessions' next command. A
    /// session made a viewer gives up its lock. Under open access every
    /// session stays an admin; the stored role applies when pairing returns.
    pub fn set_role(&self, cid: i64, role: Role) {
        if self.auth.auth_mode() == AuthMode::None {
            return;
        }
        let affected: Vec<_> = self.sessions.lock().unwrap().map.values().filter(|s| s.client_id == Some(cid)).cloned().collect();
        for s in &affected {
            s.set_role(role);
        }
        if role == Role::Viewer {
            for s in affected {
                self.release_lock_anywhere(s.id);
            }
        }
    }

    fn release_lock_anywhere(&self, session: SessionId) {
        let (router, handle) = self.current_router();
        if let Some(r) = router {
            r.release_lock(session);
            self.publish_lock_holder(&r, handle);
        }
    }

    pub fn session(&self, id: SessionId) -> Option<Arc<HubSession>> {
        self.sessions.lock().unwrap().map.get(&id).cloned()
    }

    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().map.len()
    }

    /// Everyone but the local UI and the hub itself.
    pub fn remote_session_count(&self) -> usize {
        self.sessions.lock().unwrap().map.keys().filter(|id| is_remote(**id)).count()
    }

    /// Paired clients with a live session (`auth.list` online).
    pub fn online_client_ids(&self) -> HashSet<i64> {
        self.sessions.lock().unwrap().map.values().filter_map(|s| s.client_id).collect()
    }

    /// Tests start the counter near the wrap.
    #[cfg(test)]
    fn set_next_session_id(&self, id: SessionId) {
        self.sessions.lock().unwrap().next_id = id;
    }

    /// Runs the poll scheduler once (tests drive it without its thread).
    #[cfg(test)]
    fn tick_polls(&self) {
        let s = self.attachment.lock().unwrap().scheduler.clone();
        if let Some(s) = s {
            s.tick();
        }
    }

    // ── Commands ──

    /// One command for a session. The completion runs on any thread, once.
    /// A legacy board takes nothing; a remote RADIO SET is denied; an unknown
    /// session or a handle that is not the attached board's is NO_DEVICE.
    pub fn submit(&self, request: CmdRequest, session: SessionId, done: Box<dyn FnOnce(CmdResponse) + Send>) {
        let tag = request.tag;
        let fail = |status| CmdResponse { tag, status, payload: vec![] };
        if self.is_legacy(request.handle) {
            return done(fail(LinkStatus::UNSUPPORTED));
        }
        if is_remote(session) && is_radio_set(&request) {
            return done(fail(LinkStatus::DENIED));
        }
        let (Some(s), Some(router)) = (self.session(session), self.router_for(request.handle)) else {
            return done(fail(LinkStatus::NO_DEVICE));
        };
        // Whoever sends it, the board drops to restart and is waited for.
        if request.command_id() == cmd::SYS_ENTER_BOOTLOADER && request.direction == Direction::Set {
            let told = self.on_restart.lock().unwrap().clone();
            if let (Some(f), Some(info)) = (told, self.attached_info()) {
                f(&info.serial);
            }
        }
        // The local UI fires bursts (a preset apply is dozens of writes) and
        // cannot retry a RATE_LIMITED, so it is not capped.
        let routed = RouterSession { id: s.id, role: s.role(), exempt_from_inflight_cap: s.id == session_ids::LOCAL };
        router.submit(request, routed, Box::new(move |r| done(r.response)));
    }

    /// [`LinkHub::submit`], waiting up to `wait` (TIMEOUT after).
    pub fn run(&self, request: CmdRequest, session: SessionId, wait: Duration) -> CmdResponse {
        let tag = request.tag;
        let (tx, rx) = std::sync::mpsc::channel();
        self.submit(request, session, Box::new(move |r| {
            let _ = tx.send(r);
        }));
        rx.recv_timeout(wait).unwrap_or(CmdResponse { tag, status: LinkStatus::TIMEOUT, payload: vec![] })
    }

    // ── Device names (spec 7.4) ──

    /// `device.rename`: a board that stores its name is written (its notify
    /// then updates the registry), as the asking session; otherwise the hub
    /// keeps the name. A name-capable board that is not attached is
    /// NO_DEVICE: its own name would override a stored one when it returned.
    pub fn rename_device(&self, handle: u8, name: &str, session: SessionId, done: Box<dyn FnOnce(LinkStatus) + Send>) {
        let Some(known) = self.registry.device(handle) else { return done(LinkStatus::NO_DEVICE) };
        if known.info.board_name.is_some() {
            if self.router_for(handle).is_none() {
                return done(LinkStatus::NO_DEVICE);
            }
            return self.write_board_name(&board_name(name), Some(session), done);
        }
        done(match self.registry.rename(handle, name) {
            RenameOutcome::Renamed => LinkStatus::OK,
            _ => LinkStatus::NO_DEVICE,
        })
    }

    fn write_board_name(&self, ascii: &str, session: Option<SessionId>, done: Box<dyn FnOnce(LinkStatus) + Send>) {
        let (router, handle) = self.current_router();
        let request = CmdRequest::for_command(0, handle, cmd::SYS_DEVICE_NAME, Direction::Set, 0, 0, board_name_payload(ascii));
        if let Some(id) = session {
            return self.submit(request, id, Box::new(move |r| done(r.status)));
        }
        match router {
            Some(r) => r.submit(request, RouterSession::internal(), Box::new(move |r| done(r.response.status))),
            None => done(LinkStatus::NO_DEVICE),
        }
    }

    // ── Polls (spec 7.6) ──

    /// Subscribes a session's polls on the attached board. `Err(NO_DEVICE)`
    /// when the session is unknown, a poll names another handle, or the board
    /// went away meanwhile; `Err(UNSUPPORTED)` for a legacy board.
    pub fn subscribe_polls(&self, session: SessionId, requests: &[PollRequest]) -> Result<Vec<PollGrant>, LinkStatus> {
        let handle = requests.first().map(|r| r.spec.handle).or_else(|| self.attached_handle());
        let Some(handle) = handle else { return Err(LinkStatus::NO_DEVICE) };
        if self.is_legacy(handle) {
            return Err(LinkStatus::UNSUPPORTED);
        }
        let Some(s) = self.session(session) else { return Err(LinkStatus::NO_DEVICE) };
        if requests.iter().any(|r| r.spec.handle != handle) {
            return Err(LinkStatus::NO_DEVICE);
        }
        let Some(scheduler) = self.scheduler_for(handle) else { return Err(LinkStatus::NO_DEVICE) };
        let granted = scheduler.subscribe(session, s.role(), requests);
        // Detached between the lookup and the call: the device went away.
        if self.scheduler_for(handle).is_none_or(|cur| !cur.is_same(&scheduler)) {
            return Err(LinkStatus::NO_DEVICE);
        }
        Ok(granted)
    }

    pub fn unsubscribe_polls(&self, session: SessionId, slots: &[i64]) {
        let s = self.attachment.lock().unwrap().scheduler.clone();
        if let Some(s) = s {
            s.unsubscribe(session, slots);
        }
    }

    fn deliver_poll(&self, session: SessionId, slot: u8, handle: u8, payload: Vec<u8>) {
        let Some(s) = self.session(session) else { return };
        let cb = s.callbacks.lock().unwrap().poll.clone();
        if let Some(cb) = cb {
            cb(PollFrame { tag: s.next_poll_tag(), handle, slot, payload });
        }
    }

    fn deliver_poll_error(&self, session: SessionId, slot: u8, handle: u8, status: LinkStatus) {
        let Some(s) = self.session(session) else { return };
        let cb = s.callbacks.lock().unwrap().poll_error.clone();
        if let Some(cb) = cb {
            cb(PollError {
                handle: handle as i64,
                slot: Some(slot as i64),
                code: Some(error_code_for(status).to_string()),
                msg: Some(format!("poll failing with status 0x{:02X}", status.0)),
            });
        }
    }

    // ── Locks (spec 7.7) ──

    /// `lock.acquire`: OK; LOCKED while another session holds it; DENIED for
    /// a viewer (it cannot write, so its lock would only block others);
    /// NO_DEVICE when the handle is not the attached board or the session is
    /// unknown; UNSUPPORTED for a legacy board. The timeout is capped at 60 s.
    pub fn acquire_lock(&self, session: SessionId, handle: u8, timeout: Duration) -> LinkStatus {
        if self.is_legacy(handle) {
            return LinkStatus::UNSUPPORTED;
        }
        let Some(s) = self.session(session) else { return LinkStatus::NO_DEVICE };
        let Some(router) = self.router_for(handle) else { return LinkStatus::NO_DEVICE };
        if s.role() == Role::Viewer {
            return LinkStatus::DENIED;
        }
        let timeout = timeout.min(MAX_LOCK_TIMEOUT);
        if !router.acquire_lock(session, timeout) {
            return LinkStatus::LOCKED;
        }
        self.publish_lock_holder(&router, handle);
        // Detached in the meantime: the lock went with the router.
        if self.router_for(handle).is_none_or(|r| !r.same(&router)) {
            return LinkStatus::NO_DEVICE;
        }
        // The router lets a lock lapse silently; check back after the
        // deadline so `locked_by` stops naming a holder that has gone.
        let w = self.weak.clone();
        self.timers.after(
            timeout + Duration::from_millis(50),
            Box::new(move || {
                if let Some(h) = w.upgrade() {
                    h.publish_lock_holder(&router, handle);
                }
            }),
        );
        LinkStatus::OK
    }

    /// The local UI (session 1, admin) takes the attached board's lock, as
    /// the macOS local session does on its own hub. True when granted, or
    /// when no board is attached (nobody to lock out).
    pub fn acquire_local_lock(&self, timeout: Duration) -> bool {
        let (router, handle) = self.current_router();
        let Some(router) = router else { return true };
        if !router.acquire_lock(session_ids::LOCAL, timeout.min(MAX_LOCK_TIMEOUT)) {
            return false;
        }
        self.publish_lock_holder(&router, handle);
        let w = self.weak.clone();
        self.timers.after(
            timeout.min(MAX_LOCK_TIMEOUT) + Duration::from_millis(50),
            Box::new(move || {
                if let Some(h) = w.upgrade() {
                    h.publish_lock_holder(&router, handle);
                }
            }),
        );
        true
    }

    pub fn release_local_lock(&self) {
        let (router, handle) = self.current_router();
        if let Some(r) = router {
            r.release_lock(session_ids::LOCAL);
            self.publish_lock_holder(&r, handle);
        }
    }

    /// A command of the local UI that goes straight to the shared USB board:
    /// the router's checks for session 1 (lock, analyser STOP arbitration).
    /// Run when no board is attached.
    pub fn admit_local(&self, request: &CmdRequest) -> LocalAdmission {
        let (router, _) = self.current_router();
        router.map_or(LocalAdmission::Run, |r| r.admit_local(request))
    }

    /// `lock.release`; a no-op unless this session holds it.
    pub fn release_lock(&self, session: SessionId, handle: u8) -> LinkStatus {
        if self.is_legacy(handle) {
            return LinkStatus::UNSUPPORTED;
        }
        let Some(router) = self.router_for(handle) else { return LinkStatus::NO_DEVICE };
        router.release_lock(session);
        self.publish_lock_holder(&router, handle);
        LinkStatus::OK
    }

    /// Mirrors `router`'s holder into the registry. If `router` is no longer
    /// the device at `handle`, the current one's is written instead (a detach
    /// in between already cleared it).
    fn publish_lock_holder(&self, router: &CommandRouter, handle: u8) {
        self.registry.set_lock_holder(handle, router.current_lock_holder());
        let current = self.router_for(handle);
        if !current.as_ref().is_some_and(|c| c.same(router)) {
            self.registry.set_lock_holder(handle, current.and_then(|c| c.current_lock_holder()));
        }
    }

    // ── Stats (spec 7.9) ──

    /// The attached board's counters; they start again at each attach.
    pub fn device_stats(&self) -> Vec<HubDeviceStats> {
        let (router, handle, baseline) = {
            let a = self.attachment.lock().unwrap();
            (a.router.clone(), a.handle, a.dropped_at_attach)
        };
        let Some(router) = router else { return vec![] };
        let s = router.stats();
        vec![HubDeviceStats {
            handle: handle as i64,
            cmds: Some(s.commands),
            errors: Some(s.errors),
            avg_rtt_ms: Some((s.avg_rtt_ms() * 10.0).round() / 10.0),
            notify_dropped: Some(self.relay.dropped_count().saturating_sub(baseline)),
        }]
    }

    // ── Fan-out ──

    fn broadcast_device_event(&self, event: &RegistryEvent) {
        let all: Vec<_> = self.sessions.lock().unwrap().map.values().cloned().collect();
        for s in all {
            let cb = s.callbacks.lock().unwrap().device_event.clone();
            if let Some(cb) = cb {
                cb(event);
            }
        }
        self.changed();
    }

    /// Detaches the board and closes every session (the hub is stopping).
    pub fn shutdown(&self) {
        self.detach_device();
        let all: Vec<_> = self.sessions.lock().unwrap().map.drain().map(|(_, s)| s).collect();
        for s in all {
            self.release(&s);
        }
        self.relay.close_all();
    }
}

/// The counter wraps and one socket can re-authenticate without end, so the
/// reserved ids and any still open are skipped.
fn allocate_session_id(s: &mut Sessions) -> SessionId {
    loop {
        let n = s.next_id;
        s.next_id = s.next_id.wrapping_add(1);
        if n == session_ids::NONE || n == session_ids::LOCAL || n == session_ids::INTERNAL {
            continue;
        }
        if !s.map.contains_key(&n) {
            return n;
        }
    }
}
