//! The client side as one object for the C ABI: the hub browser, the
//! composite device list, the token store and the notices, all on one
//! serial queue (the macOS main thread), with the two preferences the
//! Networking page shows ("Find hubs automatically", off by default as on
//! macOS, and the typed addresses).
//!
//! Changes are announced through one callback with a bit mask of
//! `EVENT_*`, called on a core thread.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::browser::{AddOutcome, BrowserTuning, DiscoveredHub, DnsSdBackend, HubBrowser, InfoFetcher, OwnHubId};
use super::composite::{AttachHook, Composite, CompositeConfig, CompositeEvents};
use super::conn::{ClientTuning, LinkClient, LinkClientApi};
use super::network::TransportTuning;
use super::notices::LinkNotices;
use super::queue::SerialQueue;
use super::tokens::TokenStore;

/// The hubs list, or whether / how the browser is looking.
pub const EVENT_HUBS: u32 = 1 << 0;
/// The merged device list (routes, names, online state, hub errors).
pub const EVENT_DEVICES: u32 = 1 << 1;
/// The core's device changed (another device or route): reload state.
pub const EVENT_SELECTION: u32 = 1 << 2;
/// A pairing prompt was asked for or answered.
pub const EVENT_PAIRING: u32 = 1 << 3;
/// A lock or refusal notice was posted.
pub const EVENT_NOTICE: u32 = 1 << 4;
/// Who drives the spectrum analyser changed.
pub const EVENT_RTA_SHARING: u32 = 1 << 5;

pub type EventSink = Arc<dyn Fn(u32) + Send + Sync>;

/// The file holding the client preferences in the data directory.
pub const PREFS_FILE: &str = "link-client.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPrefs {
    /// "Find hubs automatically": off until the user turns it on (macOS
    /// `LinkLookForHubs`).
    #[serde(default)]
    pub look_for_hubs: bool,
    /// Typed addresses, as typed (macOS `LinkManualHubs`).
    #[serde(default)]
    pub manual_hubs: Vec<String>,
}

pub struct ClientConfig {
    pub data_dir: Option<PathBuf>,
    pub client_name: String,
    pub app_version: String,
    pub own_hub_id: OwnHubId,
    pub ui_thread: Option<std::thread::ThreadId>,
    /// None: Avahi, else mdns-sd.
    pub backend: Option<Arc<dyn DnsSdBackend>>,
    /// None: plain HTTP.
    pub fetch_info: Option<InfoFetcher>,
    pub browser_tuning: BrowserTuning,
    pub transport_tuning: TransportTuning,
    pub client_tuning: ClientTuning,
    pub prune_grace: Duration,
}

impl ClientConfig {
    pub fn new(data_dir: Option<PathBuf>, client_name: &str, app_version: &str) -> ClientConfig {
        ClientConfig {
            data_dir,
            client_name: client_name.to_string(),
            app_version: app_version.to_string(),
            own_hub_id: Arc::new(|| None),
            ui_thread: None,
            backend: None,
            fetch_info: None,
            browser_tuning: BrowserTuning::default(),
            transport_tuning: TransportTuning::default(),
            client_tuning: ClientTuning::default(),
            prune_grace: Duration::from_secs(10),
        }
    }
}

/// The default name a client shows its hubs: the host name.
pub fn default_client_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is ours and its length is passed.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    let name = if ok {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    } else {
        String::new()
    };
    computer_name(&name)
}

/// `host` as people know the computer: without its domain, as the hub's own
/// name has it.
fn computer_name(host: &str) -> String {
    let name = host.split('.').next().unwrap_or_default().trim().to_string();
    if name.is_empty() {
        "DSPi Console".into()
    } else {
        name
    }
}

pub struct ClientService {
    queue: SerialQueue,
    tokens: Arc<TokenStore>,
    notices: Arc<LinkNotices>,
    browser: Arc<HubBrowser>,
    composite: Arc<Composite>,
    prefs: Mutex<ClientPrefs>,
    prefs_path: Option<PathBuf>,
    /// Read-locked for each call, so clearing it waits for a call in
    /// progress: the GUI frees what the sink points at right after.
    events: RwLock<Option<EventSink>>,
}

struct Events(Weak<ClientService>);

impl Events {
    fn emit(&self, bits: u32) {
        if let Some(s) = self.0.upgrade() {
            s.emit(bits);
        }
    }
}

impl CompositeEvents for Events {
    fn devices_changed(&self) {
        self.emit(EVENT_DEVICES);
    }
    fn selection_changed(&self) {
        self.emit(EVENT_SELECTION | EVENT_DEVICES);
    }
    fn pairing_changed(&self) {
        self.emit(EVENT_PAIRING);
    }
    fn hub_unreachable(&self, hub_id: &str) {
        if let Some(s) = self.0.upgrade() {
            s.browser.refresh_address(hub_id);
        }
    }
}

impl ClientService {
    pub fn new(config: ClientConfig) -> Arc<ClientService> {
        Self::with_notices(config, super::notices::shared())
    }

    /// As `new`, with its own notices (tests run several at once).
    pub fn with_notices(config: ClientConfig, notices: Arc<LinkNotices>) -> Arc<ClientService> {
        let queue = SerialQueue::new("DSPi Link client");
        let tokens = Arc::new(TokenStore::open(config.data_dir.as_deref()));
        let rt = super::runtime();
        let backend = config.backend.clone().unwrap_or_else(|| Arc::new(super::dnssd_browse::AutoDnsSd::new(rt.clone())));
        let fetch_info = config.fetch_info.clone().unwrap_or_else(|| {
            let rt = rt.clone();
            Arc::new(move |endpoint: &super::addr::Endpoint, done: Box<dyn FnOnce(Option<Vec<u8>>) + Send>| {
                let e = endpoint.clone();
                rt.spawn(async move { done(super::browser::fetch_info_http(e).await) });
            })
        });
        let browser = HubBrowser::new(queue.clone(), backend, fetch_info, Arc::clone(&config.own_hub_id), config.browser_tuning.clone());
        let (client_tuning, app_version) = (config.client_tuning.clone(), config.app_version.clone());
        let make_client = Arc::new(move || {
            let c: Arc<dyn LinkClientApi> = LinkClient::new(super::runtime(), client_tuning.clone(), &app_version);
            c
        });
        let composite = Composite::new(
            queue.clone(),
            Arc::clone(&tokens),
            Arc::clone(&notices),
            make_client,
            CompositeConfig {
                client_name: config.client_name.clone(),
                ui_thread: config.ui_thread,
                transport_tuning: config.transport_tuning,
                prune_grace: config.prune_grace,
            },
        );
        let prefs_path = config.data_dir.as_ref().map(|d| d.join(PREFS_FILE));
        let prefs = prefs_path.as_deref().map(load_prefs).unwrap_or_default();
        let svc = Arc::new(ClientService {
            queue,
            tokens,
            notices: Arc::clone(&notices),
            browser,
            composite,
            prefs: Mutex::new(prefs.clone()),
            prefs_path,
            events: RwLock::new(None),
        });
        let weak = Arc::downgrade(&svc);
        svc.composite.set_events(Some(Arc::new(Events(weak.clone()))));
        {
            let w = weak.clone();
            let composite = Arc::downgrade(&svc.composite);
            svc.browser.set_on_change(Some(Arc::new(move |hubs: Vec<DiscoveredHub>| {
                if let Some(c) = composite.upgrade() {
                    c.update_hubs(hubs);
                }
                if let Some(s) = w.upgrade() {
                    s.emit(EVENT_HUBS);
                }
            })));
        }
        {
            let w = weak.clone();
            svc.browser.set_on_status(Some(Arc::new(move || {
                if let Some(s) = w.upgrade() {
                    s.emit(EVENT_HUBS);
                }
            })));
        }
        {
            let w = weak;
            notices.set_on_post(Some(Arc::new(move || {
                if let Some(s) = w.upgrade() {
                    s.emit(EVENT_NOTICE);
                }
            })));
        }
        // Typed addresses come back, and the search resumes if it was on.
        let s = Arc::clone(&svc);
        svc.queue.post(move || {
            for text in &prefs.manual_hubs {
                s.browser.add_manual(text);
            }
            if prefs.look_for_hubs {
                s.browser.start();
            }
        });
        svc
    }

    pub fn queue(&self) -> &SerialQueue {
        &self.queue
    }

    pub fn tokens(&self) -> &Arc<TokenStore> {
        &self.tokens
    }

    pub fn notices(&self) -> &Arc<LinkNotices> {
        &self.notices
    }

    pub fn browser(&self) -> &Arc<HubBrowser> {
        &self.browser
    }

    pub fn composite(&self) -> &Arc<Composite> {
        &self.composite
    }

    /// Set or clear the sink. Clearing returns once no call to the old one
    /// is in progress.
    pub fn set_event_sink(&self, sink: Option<EventSink>) {
        *self.events.write().unwrap_or_else(|e| e.into_inner()) = sink;
    }

    pub fn emit(&self, bits: u32) {
        let sink = self.events.read().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = sink.as_ref() {
            s(bits);
        }
    }

    pub fn set_attach_hook(&self, hook: Option<AttachHook>) {
        self.composite.set_attach_hook(hook);
    }

    /// Run `f` on the queue and wait for it (never from the queue itself).
    fn on_queue<R: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Arc<ClientService>) -> R + Send + 'static) -> Option<R> {
        let s = Arc::clone(self);
        if self.queue.is_current() {
            return Some(f(&s));
        }
        self.queue.sync(move || f(&s))
    }

    pub fn prefs(&self) -> ClientPrefs {
        self.prefs.lock().unwrap().clone()
    }

    fn save_prefs(&self) {
        let Some(path) = &self.prefs_path else { return };
        let prefs = self.prefs();
        if let Ok(text) = serde_json::to_string_pretty(&prefs) {
            if let Err(e) = crate::link::hub::registry::write_atomic(path, text.as_bytes()) {
                log::warn!("could not save {}: {e}", path.display());
            }
        }
    }

    // ── Hubs ──

    /// "Find hubs automatically".
    pub fn set_look_for_hubs(self: &Arc<Self>, on: bool) {
        {
            let mut p = self.prefs.lock().unwrap();
            if p.look_for_hubs == on {
                return;
            }
            p.look_for_hubs = on;
        }
        self.save_prefs();
        self.on_queue(move |s| if on { s.browser.start() } else { s.browser.stop() });
        self.emit(EVENT_HUBS);
    }

    pub fn add_manual(self: &Arc<Self>, text: &str) -> AddOutcome {
        let t = text.trim().to_string();
        let outcome = self.on_queue(move |s| s.browser.add_manual(&t)).unwrap_or(AddOutcome::Invalid);
        if outcome == AddOutcome::Added {
            self.prefs.lock().unwrap().manual_hubs.push(text.trim().to_string());
            self.save_prefs();
        }
        outcome
    }

    pub fn remove_manual(self: &Arc<Self>, text: &str) -> bool {
        let t = text.trim().to_string();
        let removed = self.on_queue(move |s| s.browser.remove_manual(&t)).unwrap_or(false);
        if let Some((host, port)) = super::addr::parse_address(text) {
            let mut p = self.prefs.lock().unwrap();
            let before = p.manual_hubs.len();
            p.manual_hubs.retain(|m| super::addr::parse_address(m).is_none_or(|(h, q)| !(h.eq_ignore_ascii_case(&host) && q == port)));
            let changed = p.manual_hubs.len() != before;
            drop(p);
            if changed {
                self.save_prefs();
            }
        }
        removed
    }

    pub fn hubs_json(&self) -> Value {
        let hubs = self.browser.hubs();
        let mut out = Vec::new();
        for h in hubs {
            let mut v = h.to_json();
            let remote = self.composite.remote(&h.id);
            let o = v.as_object_mut().unwrap();
            o.insert("paired".into(), json!(self.tokens.has_token(&h.id)));
            o.insert("connected".into(), json!(remote.as_ref().is_some_and(|r| !r.is_session_down())));
            o.insert("error".into(), json!(remote.as_ref().and_then(|r| r.error())));
            out.push(v);
        }
        json!({
            "look_for_hubs": self.prefs().look_for_hubs,
            "browsing": self.browser.is_browsing(),
            "backend": self.browser.backend_name(),
            "error": self.browser.browse_error(),
            "hubs": out,
        })
    }

    // ── Devices ──

    pub fn devices_json(&self) -> Value {
        self.composite.devices_json()
    }

    pub fn selection_json(&self) -> Value {
        self.composite.selection_json()
    }

    pub fn select(self: &Arc<Self>, serial: &str, route_id: Option<&str>) -> bool {
        let (serial, route) = (serial.to_string(), route_id.map(str::to_string));
        self.on_queue(move |s| s.composite.select(&serial, route.as_deref())).unwrap_or(false)
    }

    /// The local side as the core sees it (after a hotplug or a USB select).
    pub fn local_changed(self: &Arc<Self>, devices: Vec<String>, open: Option<String>, remote_attached: bool) {
        let s = Arc::clone(self);
        self.queue.post(move || s.composite.local_changed(devices, open, remote_attached));
    }

    // ── Pairing ──

    pub fn pairing_json(&self) -> Value {
        self.composite.prompts_json()
    }

    pub fn answer_pairing(self: &Arc<Self>, id: u64, pin: Option<&str>) -> bool {
        let pin = pin.map(str::to_string);
        self.on_queue(move |s| s.composite.answer_prompt(id, pin.as_deref())).unwrap_or(false)
    }

    // ── Notices ──

    pub fn notice_json(&self) -> Value {
        let n = |x: Option<super::notices::Notice>| x.map(|n| json!({ "text": n.text, "detail": n.detail }));
        let mut refusal = n(self.notices.refusal_notice());
        if let Some(r) = &mut refusal {
            r["seq"] = json!(self.notices.refusal_seq());
        }
        json!({
            "lock": n(self.notices.lock_notice()),
            "refusal": refusal,
            "last_refusal": self.notices.last_refusal(),
        })
    }

    /// Close every hub connection and stop browsing; the object is done.
    pub fn shutdown(self: &Arc<Self>) {
        self.set_event_sink(None);
        self.set_attach_hook(None);
        self.notices.set_on_post(None);
        self.on_queue(|s| {
            s.browser.set_on_change(None);
            s.browser.set_on_status(None);
            s.browser.stop();
            s.composite.shutdown();
        });
        self.queue.stop();
    }
}

fn load_prefs(path: &Path) -> ClientPrefs {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_computers_name_has_no_domain() {
        assert_eq!(super::computer_name("studio.example.org"), "studio");
        assert_eq!(super::computer_name("studio.local"), "studio");
        assert_eq!(super::computer_name(" studio "), "studio");
        assert_eq!(super::computer_name(""), "DSPi Console");
    }
}
