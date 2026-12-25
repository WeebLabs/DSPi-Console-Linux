//! The sharing service: the hub, its server and advertising, the paired
//! clients, and the preferences behind the Networking settings page. Port of
//! the macOS `LinkService`.
//!
//! One per app. It owns the hub (always), the server and the advertiser
//! (while sharing), and binds the open USB board into the hub while sharing.
//! State changes reach the UI through one event callback with a bit mask
//! ([`EVENT_STATUS`], [`EVENT_CLIENTS`]), called on the service's own thread;
//! the UI then reads [`LinkService::status`] / [`LinkService::clients`].
//!
//! Preferences (`link-sharing.json` in the data dir): sharing on/off, port,
//! keep awake. Sharing that was on when the app quit starts again at launch.
//! Keep awake holds a logind `sleep:idle` inhibitor for as long as sharing
//! is on (macOS: an idle-sleep assertion, not tied to clients being
//! connected, so a phone that slept finds the hub awake).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::dnssd::{Advertisement, Advertiser};
use super::fixture_device::{self, FixtureDevice};
use super::hub::auth::AuthStore;
use super::hub::clock::SystemClock;
use super::hub::{HubConfig, LinkHub};
use super::messages::AuthMode;
use super::policy::{Policy, Role};
use super::server::{self, net, LinkServer, ServerConfig};
use super::usb_device::{UsbBinder, WifiShare};
use crate::transport::Transport;

/// Sharing state, the hub name or mode, sessions, pairing window,
/// advertising: re-read [`LinkService::status`].
pub const EVENT_STATUS: u32 = 1;
/// The paired clients or who is online: re-read [`LinkService::clients`].
pub const EVENT_CLIENTS: u32 = 2;

pub type EventSink = Arc<dyn Fn(u32) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub enabled: bool,
    pub port: u16,
    pub keep_awake: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { enabled: false, port: server::DEFAULT_PORT, keep_awake: false }
    }
}

pub struct ServiceConfig {
    /// Where `link-auth.json`, `link-device-names.json` and
    /// `link-sharing.json` live; none keeps everything in memory (tests).
    pub data_dir: Option<PathBuf>,
    pub app_version: String,
    /// Serve the fixture device instead of the USB board
    /// (`DSPI_LINK_FAKE_DEVICE`).
    pub fake_device: bool,
    /// Advertise on the network (off in tests).
    pub advertise: bool,
    /// Hold the logind inhibitor when asked (off in tests).
    pub inhibit: bool,
}

impl ServiceConfig {
    pub fn new(data_dir: Option<PathBuf>, app_version: &str) -> Self {
        ServiceConfig {
            data_dir,
            app_version: app_version.to_string(),
            fake_device: fixture_device::fake_device_requested(),
            advertise: true,
            inhibit: true,
        }
    }
}

/// `$XDG_CONFIG_HOME/DSPi/DSPi Console` (Qt's AppConfigLocation for the app).
pub fn default_data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("DSPi").join("DSPi Console"))
}

enum Msg {
    /// Something changed; `bits` are the events to send, `advertise` asks
    /// for the TXT to be refreshed.
    Changed { bits: u32, advertise: bool },
    /// The advertiser's status moved (host name, registered name, error).
    Advertiser,
    /// Take or drop the sleep inhibitor as the preference and sharing say.
    KeepAwake,
    Stop,
}

struct Live {
    running: bool,
    /// Off, but not all of it let go yet.
    stopping: bool,
    last_error: Option<String>,
    advertiser: Option<Advertiser>,
    inhibitor: Option<Inhibitor>,
}

pub struct LinkService {
    hub: Arc<LinkHub>,
    server: LinkServer,
    binder: UsbBinder,
    config: ServiceConfig,
    prefs: Mutex<Prefs>,
    live: Mutex<Live>,
    /// Serializes start/stop so two callers cannot interleave them.
    lifecycle: Mutex<()>,
    /// The open USB board and the Wi-Fi side as the app last reported them;
    /// held while the binder follows them, so changes apply in order.
    shared: Mutex<Shared>,
    tx: Mutex<mpsc::Sender<Msg>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    sink: Mutex<Option<EventSink>>,
    /// Bumped by every published change; tests wait on it.
    published: AtomicU32,
}

impl LinkService {
    /// Opens the stores, builds the hub, and resumes sharing if it was on.
    pub fn new(config: ServiceConfig) -> Arc<LinkService> {
        let dir = config.data_dir.clone();
        if let Some(d) = &dir {
            if let Err(e) = std::fs::create_dir_all(d) {
                log::warn!("link service: cannot create {}: {e}", d.display());
            }
        }
        let auth = Arc::new(AuthStore::open(dir.as_ref().map(|d| d.join("link-auth.json")), Arc::new(SystemClock)));
        let hub_config = HubConfig { device_names_path: dir.as_ref().map(|d| d.join("link-device-names.json")), ..HubConfig::default() };
        let hub = LinkHub::new(Policy::shared(), auth, hub_config);
        let server = LinkServer::new(
            Arc::clone(&hub),
            ServerConfig { app_version: config.app_version.clone(), ..ServerConfig::default() },
        );
        let prefs = dir.as_deref().map(load_prefs).unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        let service = Arc::new(LinkService {
            binder: UsbBinder::new(&hub),
            hub,
            server,
            config,
            prefs: Mutex::new(prefs.clone()),
            live: Mutex::new(Live { running: false, stopping: false, last_error: None, advertiser: None, inhibitor: None }),
            lifecycle: Mutex::new(()),
            shared: Mutex::new(Shared::default()),
            tx: Mutex::new(tx),
            worker: Mutex::new(None),
            sink: Mutex::new(None),
            published: AtomicU32::new(0),
        });
        service.wire(rx);
        if service.config.fake_device {
            log::info!("link service: {} set, serving the fixture device", fixture_device::FAKE_DEVICE_ENV);
            service.hub.attach_device(FixtureDevice::new());
        }
        if prefs.enabled {
            let _ = service.start();
        }
        service
    }

    fn wire(self: &Arc<Self>, rx: mpsc::Receiver<Msg>) {
        let weak = Arc::downgrade(self);
        let tx = self.tx.lock().unwrap().clone();
        let t = tx.clone();
        self.hub.set_on_change(move || {
            let _ = t.send(Msg::Changed { bits: EVENT_STATUS | EVENT_CLIENTS, advertise: true });
        });
        let t = tx.clone();
        self.hub.auth.add_listener(move |e| {
            use super::hub::auth::AuthEvent;
            let (bits, advertise) = match e {
                AuthEvent::HubNameChanged(_) | AuthEvent::AuthModeChanged(_) => (EVENT_STATUS | EVENT_CLIENTS, true),
                _ => (EVENT_STATUS | EVENT_CLIENTS, false),
            };
            let _ = t.send(Msg::Changed { bits, advertise });
        });
        let t = tx.clone();
        self.server.set_on_connections(move |_| {
            let _ = t.send(Msg::Changed { bits: EVENT_STATUS, advertise: false });
        });
        let handle = std::thread::Builder::new()
            .name("dspi-link-service".into())
            .spawn(move || worker(weak, rx))
            .ok();
        *self.worker.lock().unwrap() = handle;
    }

    pub fn hub(&self) -> &Arc<LinkHub> {
        &self.hub
    }

    pub fn server(&self) -> &LinkServer {
        &self.server
    }

    /// The UI's event callback; replaces any earlier one.
    pub fn set_event_sink(&self, sink: Option<EventSink>) {
        *self.sink.lock().unwrap() = sink;
    }

    fn post(&self, bits: u32, advertise: bool) {
        let _ = self.tx.lock().unwrap().send(Msg::Changed { bits, advertise });
    }

    // ── Lifecycle ──

    pub fn prefs(&self) -> Prefs {
        self.prefs.lock().unwrap().clone()
    }

    fn save_prefs(&self, p: &Prefs) {
        if let Some(dir) = &self.config.data_dir {
            save_prefs(dir, p);
        }
    }

    fn update_prefs(&self, f: impl FnOnce(&mut Prefs)) -> Prefs {
        let p = {
            let mut p = self.prefs.lock().unwrap();
            f(&mut p);
            p.clone()
        };
        self.save_prefs(&p);
        p
    }

    pub fn is_running(&self) -> bool {
        self.live.lock().unwrap().running
    }

    /// Turns sharing on or off; `port` (when given) is the port to use from
    /// now on. On a port change while running, sharing restarts on it.
    /// Errors are also kept for [`Self::status`].
    pub fn set_sharing(self: &Arc<Self>, on: bool, port: Option<u16>) -> Result<(), server::StartError> {
        if let Some(port) = port {
            let old = self.prefs().port;
            self.update_prefs(|p| p.port = port);
            if on && old != port && self.is_running() {
                self.stop_inner(false);
            }
        }
        if on {
            self.start()
        } else {
            if self.server.is_running() { self.stop_aside() } else { self.stop() }
            Ok(())
        }
    }

    /// `stop` for the UI thread: off at once as far as anyone can see, while
    /// the clients, who may not answer any more, are let go on a thread.
    fn stop_aside(self: &Arc<Self>) {
        self.update_prefs(|p| p.enabled = false);
        {
            let mut live = self.live.lock().unwrap();
            live.running = false;
            live.stopping = true;
        }
        self.post(EVENT_STATUS | EVENT_CLIENTS, false);
        let me = Arc::clone(self);
        let aside = std::thread::Builder::new().name("dspi-link-stop".into()).spawn(move || {
            let _l = me.lifecycle.lock().unwrap();
            me.finish_stop();
        });
        if aside.is_err() {
            self.stop();
        }
    }

    /// Starts the server, advertises, binds the USB board and holds the
    /// inhibitor. Persists sharing as on when it worked.
    pub fn start(&self) -> Result<(), server::StartError> {
        let _l = self.lifecycle.lock().unwrap();
        self.finish_stop();
        if self.is_running() {
            return Ok(());
        }
        let port = self.prefs().port;
        self.live.lock().unwrap().last_error = None;
        let bound = match self.server.start(port) {
            Ok(p) => p,
            Err(e) => {
                log::error!("link hub failed to start on port {port}: {e}");
                self.live.lock().unwrap().last_error = Some(format!("Could not start on port {port}: {}", e.message));
                self.post(EVENT_STATUS, false);
                return Err(e);
            }
        };
        self.update_prefs(|p| p.enabled = true);
        let advertiser = self.config.advertise.then(|| {
            let t = self.tx.lock().unwrap().clone();
            let a = Advertiser::start(Arc::new(move || {
                let _ = t.send(Msg::Advertiser);
            }));
            a.publish(self.advertisement(bound));
            a
        });
        {
            let mut live = self.live.lock().unwrap();
            live.running = true;
            live.advertiser = advertiser;
        }
        // logind can take seconds to answer: the service thread asks it.
        self.post_keep_awake();
        self.bind();
        log::info!("link hub listening on port {bound}");
        self.post(EVENT_STATUS, false);
        Ok(())
    }

    /// Stops advertising and the server (clients hear 4003), unbinds the
    /// board, drops the inhibitor. Persists sharing as off.
    pub fn stop(&self) {
        self.stop_inner(true);
    }

    fn stop_inner(&self, persist: bool) {
        let _l = self.lifecycle.lock().unwrap();
        if persist {
            self.update_prefs(|p| p.enabled = false);
        }
        self.live.lock().unwrap().stopping = true;
        self.finish_stop();
    }

    /// What stopping does, once, with `lifecycle` held.
    fn finish_stop(&self) {
        let (advertiser, inhibitor, was) = {
            let mut live = self.live.lock().unwrap();
            if !std::mem::take(&mut live.stopping) {
                return;
            }
            live.running = false;
            (live.advertiser.take(), live.inhibitor.take(), self.server.is_running())
        };
        if let Some(a) = advertiser {
            a.stop();
        }
        drop(inhibitor);
        self.server.stop();
        if !self.config.fake_device {
            let _held = self.shared.lock().unwrap();
            self.binder.connection_changed(None, "");
        }
        if was {
            log::info!("link hub stopped");
        }
        self.post(EVENT_STATUS | EVENT_CLIENTS, false);
    }

    /// Ends everything; the service is unusable afterwards. Call before the
    /// app frees the core.
    pub fn shutdown(&self) {
        let enabled = self.prefs().enabled;
        self.stop_inner(false);
        // Quitting keeps the preference: sharing resumes at the next launch.
        self.update_prefs(|p| p.enabled = enabled);
        self.hub.shutdown();
        let _ = self.tx.lock().unwrap().send(Msg::Stop);
        if let Some(t) = self.worker.lock().unwrap().take() {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }

    // ── The shared board ──

    /// The app's open board changed (opened, closed, another selected).
    pub fn usb_changed(&self, transport: Option<Arc<dyn Transport>>, serial: Option<&str>) {
        self.shared.lock().unwrap().usb = (transport, serial.unwrap_or_default().to_string());
        self.bind();
    }

    /// The open USB board and the Wi-Fi side together (one change).
    pub fn board_changed(&self, transport: Option<Arc<dyn Transport>>, serial: Option<&str>, wifi: WifiShare) {
        {
            let mut sh = self.shared.lock().unwrap();
            sh.usb = (transport, serial.unwrap_or_default().to_string());
            sh.wifi = wifi;
        }
        self.bind();
    }

    /// The Wi-Fi side changed: the hub shares the Wi-Fi device the local UI
    /// is on, follows a move between links in place, or lets the device go.
    pub fn wifi_changed(&self, wifi: WifiShare) {
        self.shared.lock().unwrap().wifi = wifi;
        self.bind();
    }

    /// A notification packet the app read from the board.
    pub fn usb_notification(&self, packet: &[u8]) {
        if self.is_running() {
            self.binder.ingest(packet);
        }
    }

    fn bind(&self) {
        if self.config.fake_device {
            return;
        }
        let sh = self.shared.lock().unwrap();
        if !self.is_running() {
            return;
        }
        let (t, serial) = sh.usb.clone();
        self.binder.share(t.map(|t| (t, serial)), &sh.wifi);
    }

    // ── Hub settings ──

    pub fn set_hub_name(&self, name: &str) {
        self.hub.auth.set_hub_name(name);
    }

    /// Changing the mode revokes every paired client (spec 6.1).
    pub fn set_auth_mode(&self, mode: AuthMode) {
        self.hub.auth.set_auth_mode(mode);
    }

    /// The preference is saved at once; the inhibitor is taken (logind may
    /// take seconds to answer) on the service thread, which then reports
    /// the status again.
    pub fn set_keep_awake(&self, on: bool) {
        self.update_prefs(|p| p.keep_awake = on);
        self.post_keep_awake();
        self.post(EVENT_STATUS, false);
    }

    fn post_keep_awake(&self) {
        let _ = self.tx.lock().unwrap().send(Msg::KeepAwake);
    }

    /// Holds the inhibitor while sharing runs with keep-awake on; drops it
    /// otherwise. On the service thread.
    fn apply_keep_awake(&self) {
        let wanted = || self.config.inhibit && self.prefs().keep_awake && self.is_running();
        let have = self.live.lock().unwrap().inhibitor.is_some();
        if wanted() && !have {
            let taken = Inhibitor::take();
            let mut live = self.live.lock().unwrap();
            // Stopped or switched off meanwhile: dropped here.
            if wanted() && live.inhibitor.is_none() {
                live.inhibitor = taken;
            }
        } else if !wanted() && have {
            let old = self.live.lock().unwrap().inhibitor.take();
            drop(old);
        }
    }

    // ── Pairing and clients ──

    /// Opens the two-minute pairing window (pin mode; sharing on).
    pub fn begin_pairing(&self) -> Option<String> {
        if self.hub.auth.auth_mode() != AuthMode::Pin {
            return None;
        }
        Some(self.hub.auth.begin_pairing())
    }

    pub fn cancel_pairing(&self) {
        self.hub.auth.cancel_pairing();
    }

    pub fn revoke(&self, cid: i64) -> bool {
        self.hub.auth.revoke(cid)
    }

    pub fn set_role(&self, cid: i64, role: Role) -> bool {
        self.hub.auth.set_role(cid, role)
    }

    pub fn rename_client(&self, cid: i64, name: &str) -> bool {
        self.hub.auth.rename_client(cid, name)
    }

    // ── Snapshots for the UI ──

    fn advertisement(&self, port: u16) -> Advertisement {
        Advertisement {
            name: self.hub.auth.hub_name(),
            port,
            hub_id: self.hub.auth.hub_id(),
            auth: self.hub.auth.auth_mode(),
            serials: self.hub.shared_devices().into_iter().map(|d| d.info.serial).collect(),
            web: self.server.serves_web(),
        }
    }

    /// The Networking page's state, as JSON.
    pub fn status(&self) -> serde_json::Value {
        let prefs = self.prefs();
        let (running, last_error, advertising, inhibited) = {
            let live = self.live.lock().unwrap();
            (live.running, live.last_error.clone(), live.advertiser.as_ref().map(|a| a.status()), live.inhibitor.is_some())
        };
        let bound = self.server.bound_port();
        let address = if running { net::primary_ipv4().zip(bound).map(|(ip, p)| format!("{ip}:{p}")) } else { None };
        let auth = &self.hub.auth;
        let pin_expires_ms = auth
            .pairing_expires()
            .and_then(|e| e.duration_since(SystemTime::now()).ok())
            .map(|d| d.as_millis() as u64);
        let devices: Vec<_> = self.hub.shared_devices().into_iter().map(|d| json!({"serial": d.info.serial, "name": d.name})).collect();
        json!({
            "enabled": prefs.enabled,
            "running": running,
            "port": prefs.port,
            "bound_port": bound,
            "address": address,
            "sessions": self.hub.remote_session_count(),
            "connections": self.server.connection_count(),
            "last_error": last_error,
            "hub_id": auth.hub_id(),
            "hub_name": auth.hub_name(),
            "auth_mode": auth.auth_mode().as_str(),
            "pin": auth.active_pin(),
            "pin_expires_ms": pin_expires_ms,
            "keep_awake": prefs.keep_awake,
            "keep_awake_held": inhibited,
            "web": self.server.serves_web(),
            "devices": devices,
            "fake_device": self.config.fake_device,
            "advertising": advertising.map(|a| json!({
                "backend": a.backend,
                "name": a.registered_name,
                "host": a.host_name,
                "error": a.error,
            })),
        })
    }

    /// Paired clients, oldest first, with whether each is connected.
    pub fn clients(&self) -> serde_json::Value {
        let online = self.hub.online_client_ids();
        let list: Vec<_> = self.hub.auth.clients().iter().map(|c| c.to_wire(Some(online.contains(&c.cid)))).collect();
        serde_json::to_value(list).unwrap_or_default()
    }

    /// `hub.stats` for the local UI: sessions, uptime, the board's counters,
    /// and the server's shed-frame count.
    pub fn stats(&self) -> serde_json::Value {
        json!({
            "sessions": self.hub.remote_session_count(),
            "uptime_s": self.hub.uptime().as_secs(),
            "devices": self.hub.device_stats(),
            "frames_shed": self.server.frames_shed(),
        })
    }

    #[cfg(test)]
    pub(crate) fn published(&self) -> u32 {
        self.published.load(Ordering::SeqCst)
    }
}

impl Drop for LinkService {
    fn drop(&mut self) {
        let _ = self.tx.lock().unwrap().send(Msg::Stop);
    }
}

/// The service's thread: coalesces change notices, refreshes the TXT
/// record, keeps the Origin gate's host names current, runs the pairing
/// window's expiry, and calls the UI.
fn worker(service: Weak<LinkService>, rx: mpsc::Receiver<Msg>) {
    loop {
        // Wake at the pairing window's end so the UI hears it closed.
        let timeout = service
            .upgrade()
            .and_then(|s| s.hub.auth.pairing_expires())
            .map(|e| e.duration_since(SystemTime::now()).unwrap_or_default() + Duration::from_millis(20))
            .unwrap_or(Duration::from_secs(3600));
        let first = match rx.recv_timeout(timeout) {
            Ok(m) => Some(m),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let Some(s) = service.upgrade() else { return };
        let mut bits = 0;
        let mut advertise = false;
        let mut advertiser_moved = false;
        let mut keep_awake = false;
        let mut stop = false;
        for m in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            match m {
                Msg::Changed { bits: b, advertise: a } => {
                    bits |= b;
                    advertise |= a;
                }
                Msg::Advertiser => advertiser_moved = true,
                Msg::KeepAwake => keep_awake = true,
                Msg::Stop => stop = true,
            }
        }
        if stop {
            return;
        }
        // A window that ran out: clear it (posts a change for the UI). One
        // call, so a window opened since this round began is left alone.
        s.hub.auth.clear_expired_pairing();
        if advertise && s.is_running() {
            if let Some(port) = s.server.bound_port() {
                let ad = s.advertisement(port);
                if let Some(a) = &s.live.lock().unwrap().advertiser {
                    a.publish(ad);
                }
            }
        }
        if advertiser_moved {
            let host = s.live.lock().unwrap().advertiser.as_ref().and_then(|a| a.status().host_name);
            s.server.set_extra_names(host.into_iter().collect());
            bits |= EVENT_STATUS;
        }
        let sink = if bits != 0 {
            s.published.fetch_add(1, Ordering::SeqCst);
            s.sink.lock().unwrap().clone()
        } else {
            None
        };
        drop(s);
        if let Some(sink) = sink {
            sink(bits);
        }
        // After this round's events, so a slow logind delays none of them.
        if keep_awake {
            let Some(s) = service.upgrade() else { return };
            let before = s.live.lock().unwrap().inhibitor.is_some();
            s.apply_keep_awake();
            if s.live.lock().unwrap().inhibitor.is_some() != before {
                s.post(EVENT_STATUS, false);
            }
        }
    }
}

/// The board the hub may share, as last reported.
#[derive(Default)]
struct Shared {
    usb: (Option<Arc<dyn Transport>>, String),
    wifi: WifiShare,
}

fn prefs_path(dir: &Path) -> PathBuf {
    dir.join("link-sharing.json")
}

fn load_prefs(dir: &Path) -> Prefs {
    std::fs::read(prefs_path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_prefs(dir: &Path, p: &Prefs) {
    let path = prefs_path(dir);
    let tmp = path.with_extension("json.tmp");
    let Ok(text) = serde_json::to_vec_pretty(p) else { return };
    if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
        log::warn!("link service: cannot save {}", path.display());
    }
}

// ── Keep awake ──

/// Keeps the computer from sleeping by itself, as macOS does with
/// `PreventUserIdleSystemSleep`: a person's own Suspend still works.
/// Released when dropped.
struct Inhibitor {
    /// logind's `idle` block.
    _fd: Option<zbus::zvariant::OwnedFd>,
    /// The desktop's own power manager suspends on a timer of its own: its
    /// inhibitor lasts as long as this connection.
    _session: Option<zbus::Connection>,
}

impl Inhibitor {
    fn take() -> Option<Inhibitor> {
        Self::blocking(async { Self::take_on(zbus::Connection::system().await, zbus::Connection::session().await).await })
    }

    fn blocking<F>(f: F) -> Option<Inhibitor>
    where
        F: std::future::Future<Output = Option<Inhibitor>> + Send,
    {
        // The session connection stays, so on the runtime that does.
        let rt = super::client::runtime();
        let r = std::thread::scope(|s| s.spawn(|| rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), f).await })).join().ok());
        match r {
            Some(Ok(i)) => i,
            _ => {
                log::warn!("link service: no answer for the sleep inhibitor");
                None
            }
        }
    }

    async fn take_on(system: zbus::Result<zbus::Connection>, session: zbus::Result<zbus::Connection>) -> Option<Inhibitor> {
        const WHY: &str = "Sharing DSPi devices on the local network";
        const WHO: &str = "DSPi Console";
        let logind = async {
            let reply = system?
                .call_method(
                    Some("org.freedesktop.login1"),
                    "/org/freedesktop/login1",
                    Some("org.freedesktop.login1.Manager"),
                    "Inhibit",
                    &("idle", WHO, WHY, "block"),
                )
                .await?;
            reply.body().deserialize::<zbus::zvariant::OwnedFd>()
        };
        let fd = logind.await.map_err(|e| log::warn!("link service: logind refused the idle inhibitor: {e}")).ok();
        let session = match session {
            Ok(c) => {
                // KDE, Xfce and others, else GNOME (4: automatic suspend).
                let pm = "org.freedesktop.PowerManagement";
                let r = c.call_method(Some(pm), "/org/freedesktop/PowerManagement/Inhibit", Some("org.freedesktop.PowerManagement.Inhibit"), "Inhibit", &(WHO, WHY)).await;
                let held = r.is_ok()
                    || c.call_method(
                        Some("org.gnome.SessionManager"),
                        "/org/gnome/SessionManager",
                        Some("org.gnome.SessionManager"),
                        "Inhibit",
                        &("io.github.weeblabs.DSPiConsole", 0u32, WHY, 4u32),
                    )
                    .await
                    .is_ok();
                held.then_some(c)
            }
            Err(_) => None,
        };
        if fd.is_none() && session.is_none() {
            return None;
        }
        log::info!("link service: keeping the computer awake while sharing (logind {}, desktop {})", fd.is_some(), session.is_some());
        Some(Inhibitor { _fd: fd, _session: session })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only automatic sleep is held off, with logind and with the desktop's
    /// power manager, until sharing ends: a person's own Suspend goes ahead.
    #[cfg(not(dspi_no_fake_wire))]
    #[test]
    fn keep_awake_blocks_only_idle_sleep() {
        use futures_util::StreamExt;
        let Some(bus) = crate::ble::mock_bluez::bus_or_skip("keep_awake_blocks_only_idle_sleep", "") else { return };
        let asked: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let (seen, address) = (Arc::clone(&asked), bus.address.clone());
        let connect = move || {
            let a = address.clone();
            async move { zbus::connection::Builder::address(a.as_str())?.build().await }
        };
        let rt = crate::link::client::runtime();
        let server = connect.clone();
        let conn = std::thread::scope(|s| s.spawn(|| rt.block_on(server())).join().unwrap()).unwrap();
        let serving = conn.clone();
        std::thread::scope(|s| {
            s.spawn(|| {
                rt.block_on(async {
                    for name in ["org.freedesktop.login1", "org.freedesktop.PowerManagement"] {
                        serving.request_name(name).await.unwrap();
                    }
                })
            });
        });
        let mut calls = zbus::MessageStream::from(&conn);
        rt.spawn(async move {
            while let Some(Ok(m)) = calls.next().await {
                let h = m.header();
                if h.member().map(|n| n.as_str()) != Some("Inhibit") {
                    continue;
                }
                let iface = h.interface().unwrap().to_string();
                if iface.starts_with("org.freedesktop.login1") {
                    let (what, _, _, mode): (String, String, String, String) = m.body().deserialize().unwrap();
                    seen.lock().unwrap().push((what, mode));
                    let fd: std::os::fd::OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
                    serving.reply(&h, &zbus::zvariant::OwnedFd::from(fd)).await.unwrap();
                } else {
                    seen.lock().unwrap().push((iface, String::new()));
                    serving.reply(&h, &7u32).await.unwrap();
                }
            }
        });
        let (a, b) = (connect.clone(), connect);
        let i = Inhibitor::blocking(async move { Inhibitor::take_on(a().await, b().await).await }).unwrap();
        assert_eq!(
            *asked.lock().unwrap(),
            [("idle".to_string(), "block".to_string()), ("org.freedesktop.PowerManagement.Inhibit".to_string(), String::new())]
        );
        assert!(i._fd.is_some() && i._session.is_some());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dspi-link-service-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn config(dir: Option<PathBuf>) -> ServiceConfig {
        ServiceConfig { data_dir: dir, app_version: "1.1.7".into(), fake_device: false, advertise: false, inhibit: false }
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        f()
    }

    #[test]
    fn sharing_starts_stops_and_resumes_at_launch() {
        let dir = temp_dir("resume");
        // The port is let go of and bound again by the next service: one no
        // other test takes meanwhile.
        let reserved = crate::link::test_port::reserve();
        let port = reserved.port;
        {
            let s = LinkService::new(config(Some(dir.clone())));
            assert!(!s.is_running(), "off by default");
            s.set_sharing(true, Some(port)).unwrap();
            assert!(s.is_running());
            let st = s.status();
            assert_eq!(st["bound_port"], port);
            assert_eq!(st["enabled"], true);
            s.shutdown();
        }
        let s = LinkService::new(config(Some(dir.clone())));
        assert!(s.is_running(), "sharing that was on resumes");
        assert_eq!(s.server().bound_port(), Some(port));
        s.stop();
        assert!(!s.is_running());
        s.shutdown();
        let s = LinkService::new(config(Some(dir.clone())));
        assert!(!s.is_running(), "sharing turned off stays off");
        s.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M11: with sharing on, the Wi-Fi device the local UI drives is the
    /// shared device (link "wifi"); it is bound only while sharing runs.
    #[cfg(not(dspi_no_fake_wire))]
    #[test]
    fn the_wifi_device_the_ui_drives_is_shared() {
        use crate::link::messages::LinkKind;
        use crate::wifi::fake::{FakeDevice, Model};
        use crate::wifi::transport::{ConnectOptions, WifiTransport};
        const SN: &str = "AAAA000000000003";
        let dev = FakeDevice::start(Model::new(SN), None);
        let mut o = ConnectOptions::new(&dev.host(), dev.port());
        o.serial = Some(SN.into());
        let wifi = WifiTransport::connect(o).unwrap();
        let s = LinkService::new(config(None));
        let driving = WifiShare::Driving { transport: wifi.clone() as Arc<dyn Transport>, serial: SN.into() };
        s.wifi_changed(driving.clone());
        std::thread::sleep(Duration::from_millis(100));
        assert!(!s.hub().is_device_attached(), "not while sharing is off");
        let reserved = crate::link::test_port::reserve();
        s.set_sharing(true, Some(reserved.port)).unwrap();
        assert!(wait_until(|| s.hub().attached_info().is_some_and(|i| i.serial == SN && i.link == LinkKind::Wifi)));
        assert_eq!(s.status()["devices"][0]["serial"], SN);
        s.wifi_changed(WifiShare::Idle);
        assert!(!s.hub().is_device_attached());
        s.shutdown();
        wifi.close();
    }

    /// m12: the keep-awake switch never waits for logind on the caller's
    /// thread; the preference is saved at once.
    #[test]
    fn keep_awake_returns_at_once() {
        let s = LinkService::new(config(None));
        let started = std::time::Instant::now();
        s.set_keep_awake(true);
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(s.status()["keep_awake"], true);
        assert_eq!(s.status()["keep_awake_held"], false, "inhibit is off in tests");
        s.shutdown();
    }

    #[test]
    fn a_failed_start_reports_the_port() {
        let taken = std::net::TcpListener::bind("[::]:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let s = LinkService::new(config(None));
        let e = s.set_sharing(true, Some(port)).unwrap_err();
        assert!(e.in_use);
        assert!(!s.is_running());
        let err = s.status()["last_error"].as_str().unwrap().to_string();
        assert!(err.starts_with(&format!("Could not start on port {port}:")), "{err}");
        assert_eq!(s.status()["enabled"], false);
        s.shutdown();
    }

    /// A client that answers nothing any more (a closed laptop) keeps the
    /// server two seconds on its close; the switch does not wait for it.
    #[test]
    fn turning_sharing_off_does_not_wait_for_a_silent_client() {
        use std::io::{Read, Write};
        let s = LinkService::new(config(None));
        let reserved = std::net::TcpListener::bind("[::]:0").unwrap().local_addr().unwrap().port();
        s.set_sharing(true, Some(reserved)).unwrap();
        let mut c = std::net::TcpStream::connect(("127.0.0.1", reserved)).unwrap();
        write!(
            c,
            "GET /dspi/v1 HTTP/1.1\r\nHost: 127.0.0.1:{reserved}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: dspi-link-1\r\n\r\n"
        )
        .unwrap();
        let mut b = [0u8; 12];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"HTTP/1.1 101");
        assert!(wait_until(|| s.status()["connections"] == 1));
        let started = std::time::Instant::now();
        s.set_sharing(false, None).unwrap();
        assert!(started.elapsed() < Duration::from_millis(200), "{:?}", started.elapsed());
        assert_eq!((&s.status()["running"], &s.status()["enabled"]), (&json!(false), &json!(false)));
        // On again before the old one is gone: it starts anew.
        s.set_sharing(true, None).unwrap();
        assert!(started.elapsed() > Duration::from_secs(1), "the client held it up");
        assert!(s.is_running() && s.server.is_running());
        assert_eq!(s.status()["connections"], 0);
        s.stop();
        assert!(!s.server.is_running());
        s.shutdown();
    }

    #[test]
    fn hub_identity_survives_a_restart_of_the_app() {
        let dir = temp_dir("identity");
        let (id, name) = {
            let s = LinkService::new(config(Some(dir.clone())));
            s.set_hub_name("Studio");
            let st = s.status();
            s.shutdown();
            (st["hub_id"].as_str().unwrap().to_string(), st["hub_name"].as_str().unwrap().to_string())
        };
        assert_eq!(name, "Studio");
        let s = LinkService::new(config(Some(dir.clone())));
        assert_eq!(s.status()["hub_id"], id);
        assert_eq!(s.status()["hub_name"], "Studio");
        s.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_reach_the_sink_for_mode_pairing_and_sessions() {
        let s = LinkService::new(config(None));
        let seen = Arc::new(Mutex::new(0u32));
        let k = Arc::clone(&seen);
        s.set_event_sink(Some(Arc::new(move |bits| *k.lock().unwrap() |= bits)));
        s.set_auth_mode(AuthMode::Pin);
        assert!(wait_until(|| *seen.lock().unwrap() & EVENT_CLIENTS != 0));
        *seen.lock().unwrap() = 0;
        let pin = s.begin_pairing().unwrap();
        assert!(wait_until(|| *seen.lock().unwrap() & EVENT_STATUS != 0));
        assert_eq!(s.status()["pin"], pin);
        assert!(s.status()["pin_expires_ms"].as_u64().unwrap() > 100_000);
        s.cancel_pairing();
        assert!(s.status()["pin"].is_null());
        s.set_auth_mode(AuthMode::None);
        assert_eq!(s.begin_pairing(), None, "no pairing in open access");
        s.shutdown();
    }

    #[test]
    fn the_fake_device_is_served_and_listed() {
        let s = LinkService::new(ServiceConfig { fake_device: true, ..config(None) });
        let devices = s.status()["devices"].clone();
        assert_eq!(devices, json!([{"serial": fixture_device::FIXTURE_SERIAL, "name": "Fixture DSPi"}]));
        let reserved = crate::link::test_port::reserve();
        s.set_sharing(true, Some(reserved.port)).unwrap();
        assert_eq!(s.hub().shared_devices().len(), 1, "USB binding leaves the fixture alone");
        s.stop();
        assert_eq!(s.hub().shared_devices().len(), 1);
        s.shutdown();
    }

    #[test]
    fn clients_list_and_admin_calls() {
        let s = LinkService::new(config(None));
        s.set_auth_mode(AuthMode::Pin);
        let pin = s.begin_pairing().unwrap();
        let (c, _token) = s.hub().auth.pair(&pin, "Phone", Role::Control, "192.168.1.9").unwrap();
        let list = s.clients();
        assert_eq!(list[0]["cid"], c.cid);
        assert_eq!(list[0]["online"], false);
        assert!(s.rename_client(c.cid, "Tablet"));
        assert!(s.set_role(c.cid, Role::Viewer));
        assert_eq!(s.clients()[0]["name"], "Tablet");
        assert_eq!(s.clients()[0]["role"], "viewer");
        assert!(s.revoke(c.cid));
        assert_eq!(s.clients(), json!([]));
        let n = s.published();
        s.set_hub_name("Other");
        assert!(wait_until(|| s.published() > n));
        s.shutdown();
    }

    #[test]
    fn stats_report_sessions_and_uptime() {
        let s = LinkService::new(config(None));
        let st = s.stats();
        assert_eq!(st["sessions"], 0);
        assert!(st["uptime_s"].as_u64().is_some());
        assert_eq!(st["frames_shed"], 0);
        s.shutdown();
    }

    #[test]
    fn prefs_round_trip() {
        let dir = temp_dir("prefs");
        std::fs::create_dir_all(&dir).unwrap();
        let p = Prefs { enabled: true, port: 12000, keep_awake: true };
        save_prefs(&dir, &p);
        assert_eq!(load_prefs(&dir), p);
        std::fs::write(prefs_path(&dir), b"{\"port\": 12001}").unwrap();
        assert_eq!(load_prefs(&dir), Prefs { port: 12001, ..Prefs::default() }, "missing keys take defaults");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
