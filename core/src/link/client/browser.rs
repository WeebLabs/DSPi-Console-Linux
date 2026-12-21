//! Finds DSPi Link hubs on the local network by browsing for `_dspi._tcp`
//! and decoding each service's TXT record (spec 3.1), and lets the user add
//! a hub by typed address (spec 3.3). A port of the macOS `HubBrowser`.
//!
//! DNS-SD itself sits behind [`DnsSdBackend`] (Avahi over D-Bus, `mdns-sd`
//! where there is no Avahi, a fake in tests). Unlike Bonjour's browser,
//! Avahi's lists names only: the TXT record arrives with the resolve, so a
//! hub is listed once its first resolve answers.
//!
//! Every method runs on the client side's serial queue.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::Value;

use super::addr::{parse_address, Endpoint, DEFAULT_PATH};
use super::queue::{SerialQueue, TimerHandle};

/// A hub as discovered or entered, before connecting to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredHub {
    /// The hub id from TXT, or a stand-in for a typed address until its
    /// info endpoint names the real one.
    pub id: String,
    pub name: String,
    pub kind: String,
    pub auth_mode: String,
    pub device_count: usize,
    pub serials: Vec<String>,
    pub path: String,
    pub tls: bool,
    /// Where to connect: for a browsed service the resolved address, for a
    /// typed one what the user typed. IPv6 literals without brackets, with
    /// their zone.
    pub host: String,
    pub port: u16,
    pub is_manual: bool,
    /// A typed address that turned out to be this Console's own hub: kept so
    /// the user can remove it, never used.
    pub is_self: bool,
}

impl DiscoveredHub {
    pub fn endpoint(&self) -> Option<Endpoint> {
        if self.host.is_empty() || self.port == 0 {
            return None;
        }
        Some(Endpoint { host: self.host.clone(), port: self.port, path: self.path.clone(), tls: self.tls })
    }

    pub fn display_address(&self) -> String {
        Endpoint::new(&self.host, self.port).display_address()
    }

    /// Decode the TXT keys of spec 3.1; unknown keys are ignored.
    pub fn from_txt(txt: &[(String, String)], service_name: &str) -> DiscoveredHub {
        let get = |k: &str| txt.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
        DiscoveredHub {
            id: get("hid").filter(|s| !s.is_empty()).unwrap_or_else(|| format!("service:{service_name}")),
            name: service_name.to_string(),
            kind: get("kind").unwrap_or_else(|| "console".into()),
            auth_mode: get("auth").unwrap_or_else(|| "pin".into()),
            device_count: get("n").and_then(|n| n.parse().ok()).unwrap_or(0),
            serials: get("d").map(|d| d.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect()).unwrap_or_default(),
            path: get("path").filter(|p| p.starts_with('/')).unwrap_or_else(|| DEFAULT_PATH.into()),
            tls: get("tls").as_deref() == Some("1"),
            host: String::new(),
            port: 0,
            is_manual: false,
            is_self: false,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "kind": self.kind,
            "auth": self.auth_mode,
            "device_count": self.device_count,
            "serials": self.serials,
            "host": self.host,
            "port": self.port,
            "address": self.display_address(),
            "tls": self.tls,
            "manual": self.is_manual,
            "is_self": self.is_self,
        })
    }
}

/// The fields of a hub's info document (spec 3.2) a client uses; anything
/// unreadable is left out rather than failing the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubInfoDocument {
    pub id: String,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub auth: Option<String>,
    pub tls: Option<bool>,
    pub ws: Option<String>,
    pub serials: Vec<String>,
}

impl HubInfoDocument {
    pub fn parse(bytes: &[u8]) -> Option<HubInfoDocument> {
        let v: Value = serde_json::from_slice(bytes).ok()?;
        let hub = v.get("hub")?;
        let id = hub.get("id")?.as_str()?.to_string();
        let s = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
        Some(HubInfoDocument {
            id,
            name: s(hub.get("name")),
            kind: s(hub.get("kind")),
            auth: s(v.get("auth")),
            tls: v.get("tls").and_then(Value::as_bool),
            ws: s(v.get("ws")),
            serials: v
                .get("devices")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|d| d.get("serial").and_then(Value::as_str).map(str::to_string)).collect())
                .unwrap_or_default(),
        })
    }
}

// ═══════════════════════════════════════════════════════════════════
// DNS-SD backends
// ═══════════════════════════════════════════════════════════════════

/// What a running browse reports, from any thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseEvent {
    /// A service instance is announced (again, after a restart).
    Added(String),
    /// It said goodbye, or its record expired.
    Removed(String),
    /// The browse is up (Avahi: started; first results are in).
    Ready,
    /// The browse failed and will not recover by itself.
    Failed(String),
}

/// One resolved instance: where it is and its TXT record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedService {
    /// `Endpoint.host` form (a link-local IPv6 keeps its zone).
    pub host: String,
    pub port: u16,
    pub txt: Vec<(String, String)>,
}

pub type BrowseSink = Arc<dyn Fn(BrowseEvent) + Send + Sync>;
pub type ResolveDone = Box<dyn FnOnce(Option<ResolvedService>) + Send>;

/// A running browse; dropping it stops it.
pub trait BrowseHandle: Send {}

pub trait DnsSdBackend: Send + Sync {
    /// "avahi", "mdns-sd", "fake".
    fn name(&self) -> &'static str;
    fn browse(&self, sink: BrowseSink) -> Box<dyn BrowseHandle>;
    /// Resolve `name` to an address and its TXT record. With `verify`, the
    /// address must also take a TCP connection (macOS resolves by
    /// connecting): a hub that lost power fails here, not in the cache.
    fn resolve(&self, name: &str, verify: bool, done: ResolveDone);
    /// Ask the responder to re-query the record, so a hub that lost power
    /// (no goodbye) drops out within seconds. Avahi has no such call over
    /// D-Bus; the browser then hides the hub itself until it answers again.
    fn reconfirm(&self, name: &str);
}

/// Fetches a hub's info document; injected so tests need no server.
pub type InfoFetcher = Arc<dyn Fn(&Endpoint, Box<dyn FnOnce(Option<Vec<u8>>) + Send>) + Send + Sync>;

// ═══════════════════════════════════════════════════════════════════
// The browser
// ═══════════════════════════════════════════════════════════════════

/// Timings; tests shorten them.
#[derive(Clone, Debug)]
pub struct BrowserTuning {
    /// First retry after a failed resolve; doubles up to 30 s.
    pub resolve_retry_base: Duration,
    /// How long a dead browser waits before it is rebuilt.
    pub browser_restart_delay: Duration,
    /// How often a running search is restarted. A long-lived browse
    /// re-queries ever more rarely, so a hub whose announcement was lost
    /// (an ESP32 on Wi-Fi misses multicast often) stayed unlisted for hours.
    pub refresh_interval: Duration,
    /// Extra restarts soon after the search starts, each counted from the
    /// previous one: at 5, 10 and 20 s, then every `refresh_interval`.
    pub early_refresh_delays: Vec<Duration>,
    /// Gap between stopping the old browse and starting the new one.
    pub refresh_gap: Duration,
    /// How long after a restart the new browse's results only add hubs.
    pub refresh_settle: Duration,
    /// First retry after a typed hub's info endpoint did not answer;
    /// doubles up to 60 s while the entry stays.
    pub info_retry_base: Duration,
}

impl Default for BrowserTuning {
    fn default() -> Self {
        BrowserTuning {
            resolve_retry_base: Duration::from_secs(1),
            browser_restart_delay: Duration::from_secs(1),
            refresh_interval: Duration::from_secs(30),
            early_refresh_delays: vec![Duration::from_secs(5), Duration::from_secs(5), Duration::from_secs(10)],
            refresh_gap: Duration::from_secs(1),
            refresh_settle: Duration::from_secs(5),
            info_retry_base: Duration::from_secs(5),
        }
    }
}

/// Resolve failures in a row before the responder is asked to reconfirm.
pub const RECONFIRM_AFTER_FAILURES: u32 = 3;

/// Services followed at once. A network can announce any number of names
/// (a misbehaving or hostile responder); past this many, new ones are
/// ignored until some go, so the list, the resolves and their retries stay
/// bounded. Far more than any real network has hubs.
pub const MAX_BROWSED_SERVICES: usize = 64;

/// The outcome of adding a typed address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    /// That address is already listed.
    Duplicate,
    Invalid,
}

struct State {
    want_browsing: bool,
    browse: Option<Box<dyn BrowseHandle>>,
    /// Bumped per browse started, so events from a stopped one are ignored.
    browse_id: u64,
    restart: Option<TimerHandle>,
    refresh: Option<TimerHandle>,
    pending_early: VecDeque<Duration>,
    refresh_generation: u64,
    /// Names the restarted browse reported while its settle window is open.
    seen_since_refresh: Option<HashSet<String>>,
    results_since_refresh: bool,
    browser_ready: bool,
    browser_starts: u32,
    is_browsing: bool,
    browse_error: Option<String>,
    /// Names the current browse lists.
    present: HashSet<String>,
    /// Browsed hubs by service name; listed once resolved.
    browsed: HashMap<String, DiscoveredHub>,
    /// Services that turned out to be this Console's own hub.
    own_names: HashSet<String>,
    /// The resolve in flight per service, by attempt token.
    resolvers: HashMap<String, u64>,
    next_token: u64,
    resolve_retries: HashMap<String, TimerHandle>,
    resolve_failures: HashMap<String, u32>,
    /// Reconfirmed after failing to resolve: hidden until a resolve answers.
    gone: HashSet<String>,
    manual: Vec<DiscoveredHub>,
    /// Typed entries ("host|port") whose info request is in flight.
    info_fetches: HashSet<String>,
    /// The one retry waiting per typed entry.
    info_retries: HashMap<String, TimerHandle>,
    published: Vec<DiscoveredHub>,
}

/// This Console's own hub id, when it shares (asked each time: sharing can
/// start after the browser).
pub type OwnHubId = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub type HubsChanged = Arc<dyn Fn(Vec<DiscoveredHub>) + Send + Sync>;

pub struct HubBrowser {
    queue: SerialQueue,
    backend: Arc<dyn DnsSdBackend>,
    fetch_info: InfoFetcher,
    own_hub_id: OwnHubId,
    tuning: BrowserTuning,
    state: Mutex<State>,
    on_change: Mutex<Option<HubsChanged>>,
    /// Called when browsing state or its error changes.
    on_status: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    weak: Weak<HubBrowser>,
}

impl HubBrowser {
    pub fn new(
        queue: SerialQueue,
        backend: Arc<dyn DnsSdBackend>,
        fetch_info: InfoFetcher,
        own_hub_id: OwnHubId,
        tuning: BrowserTuning,
    ) -> Arc<HubBrowser> {
        Arc::new_cyclic(|weak| HubBrowser {
            queue,
            backend,
            fetch_info,
            own_hub_id,
            tuning,
            state: Mutex::new(State {
                want_browsing: false,
                browse: None,
                browse_id: 0,
                restart: None,
                refresh: None,
                pending_early: VecDeque::new(),
                refresh_generation: 0,
                seen_since_refresh: None,
                results_since_refresh: false,
                browser_ready: false,
                browser_starts: 0,
                is_browsing: false,
                browse_error: None,
                present: HashSet::new(),
                browsed: HashMap::new(),
                own_names: HashSet::new(),
                resolvers: HashMap::new(),
                next_token: 1,
                resolve_retries: HashMap::new(),
                resolve_failures: HashMap::new(),
                gone: HashSet::new(),
                manual: Vec::new(),
                info_fetches: HashSet::new(),
                info_retries: HashMap::new(),
                published: Vec::new(),
            }),
            on_change: Mutex::new(None),
            on_status: Mutex::new(None),
            weak: weak.clone(),
        })
    }

    pub fn set_on_change(&self, f: Option<HubsChanged>) {
        *self.on_change.lock().unwrap() = f;
    }

    pub fn set_on_status(&self, f: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.on_status.lock().unwrap() = f;
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    pub fn hubs(&self) -> Vec<DiscoveredHub> {
        self.state.lock().unwrap().published.clone()
    }

    pub fn is_browsing(&self) -> bool {
        self.state.lock().unwrap().is_browsing
    }

    pub fn browse_error(&self) -> Option<String> {
        self.state.lock().unwrap().browse_error.clone()
    }

    /// Browses started so far; lets a test see the restarts.
    pub fn browser_starts(&self) -> u32 {
        self.state.lock().unwrap().browser_starts
    }

    /// Info retries waiting, for tests.
    pub fn pending_info_retries(&self) -> usize {
        self.state.lock().unwrap().info_retries.len()
    }

    fn status_changed(&self) {
        let f = self.on_status.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    // ── Browsing ──

    pub fn start(&self) {
        {
            let mut s = self.state.lock().unwrap();
            if s.want_browsing {
                return;
            }
            s.want_browsing = true;
            s.pending_early = self.tuning.early_refresh_delays.iter().copied().collect();
        }
        self.start_browser();
        self.schedule_refresh();
    }

    fn start_browser(&self) {
        let id = {
            let mut s = self.state.lock().unwrap();
            if s.browse.is_some() {
                return;
            }
            s.browser_ready = false;
            s.browser_starts += 1;
            s.browse_id += 1;
            s.present.clear();
            s.browse_id
        };
        let w = self.weak.clone();
        let q = self.queue.clone();
        let handle = self.backend.browse(Arc::new(move |event| {
            let w = w.clone();
            q.post(move || {
                if let Some(b) = w.upgrade() {
                    b.browse_event(id, event);
                }
            });
        }));
        let mut s = self.state.lock().unwrap();
        if s.browse_id == id && s.want_browsing {
            s.browse = Some(handle);
        }
    }

    fn browse_event(&self, id: u64, event: BrowseEvent) {
        if self.state.lock().unwrap().browse_id != id {
            return;
        }
        match event {
            BrowseEvent::Ready => {
                {
                    let mut s = self.state.lock().unwrap();
                    s.browser_ready = true;
                    s.is_browsing = true;
                    s.browse_error = None;
                }
                self.status_changed();
            }
            BrowseEvent::Failed(e) => {
                log::info!("hub browser failed, rebuilding: {e}");
                {
                    let mut s = self.state.lock().unwrap();
                    s.browser_ready = false;
                    s.is_browsing = false;
                    s.browse_error = Some(format!("Could not look for hubs: {e}"));
                    s.browse = None;
                    s.browse_id += 1;
                }
                self.status_changed();
                self.schedule_browser_restart();
            }
            BrowseEvent::Added(name) => self.service_added(name),
            BrowseEvent::Removed(name) => {
                {
                    let mut s = self.state.lock().unwrap();
                    s.present.remove(&name);
                }
                self.forget(&name);
                self.publish();
            }
        }
    }

    /// A service the browse lists (new, re-announced, or reported again by a
    /// restarted browse): resolve it from the responder's cache to keep its
    /// address and TXT record current, without a connection. Only a hub
    /// hidden for not answering must take a connection to be listed again.
    fn service_added(&self, name: String) {
        let (resolve, verify) = {
            let mut s = self.state.lock().unwrap();
            if !s.present.contains(&name) && s.present.len() >= MAX_BROWSED_SERVICES {
                log::warn!("hub browser: more than {MAX_BROWSED_SERVICES} services announced; {name:?} ignored");
                return;
            }
            s.present.insert(name.clone());
            if let Some(seen) = &mut s.seen_since_refresh {
                seen.insert(name.clone());
                s.results_since_refresh = true;
            }
            if s.own_names.contains(&name) {
                (false, false)
            } else if s.gone.contains(&name) {
                // Hidden after failing to answer: listed again only once it
                // takes a connection.
                (true, true)
            } else {
                (true, false)
            }
        };
        if resolve {
            self.resolve(&name, verify);
        }
    }

    fn schedule_browser_restart(&self) {
        let w = self.weak.clone();
        let t = self.queue.after(self.tuning.browser_restart_delay, move || {
            let Some(b) = w.upgrade() else { return };
            {
                let mut s = b.state.lock().unwrap();
                if !s.want_browsing {
                    return;
                }
                s.restart = None;
            }
            b.start_browser();
        });
        if let Some(old) = self.state.lock().unwrap().restart.replace(t) {
            old.cancel();
        }
    }

    fn schedule_refresh(&self) {
        let delay = {
            let mut s = self.state.lock().unwrap();
            s.pending_early.pop_front().unwrap_or(self.tuning.refresh_interval)
        };
        let w = self.weak.clone();
        let t = self.queue.after(delay, move || {
            let Some(b) = w.upgrade() else { return };
            {
                let mut s = b.state.lock().unwrap();
                if !s.want_browsing {
                    return;
                }
                s.refresh = None;
            }
            b.refresh();
        });
        if let Some(old) = self.state.lock().unwrap().refresh.replace(t) {
            old.cancel();
        }
    }

    /// Restart the search without forgetting what it has found: stop the
    /// browse, start a new one after `refresh_gap`, and let the new one's
    /// results only add hubs until `refresh_settle` has passed.
    pub fn refresh(&self) {
        let generation = {
            let mut s = self.state.lock().unwrap();
            if !s.want_browsing {
                return;
            }
            s.refresh_generation += 1;
            if let Some(r) = s.restart.take() {
                r.cancel();
            }
            s.browse = None;
            s.browse_id += 1;
            s.seen_since_refresh = Some(HashSet::new());
            s.results_since_refresh = false;
            s.refresh_generation
        };
        let w = self.weak.clone();
        let settle = self.tuning.refresh_settle;
        let q = self.queue.clone();
        self.queue.after(self.tuning.refresh_gap, move || {
            let Some(b) = w.upgrade() else { return };
            {
                let s = b.state.lock().unwrap();
                if !s.want_browsing || s.refresh_generation != generation {
                    return;
                }
            }
            b.start_browser();
            let w2 = Arc::downgrade(&b);
            q.after(settle, move || {
                let Some(b) = w2.upgrade() else { return };
                if b.state.lock().unwrap().refresh_generation != generation {
                    return;
                }
                b.end_refresh_window();
            });
        });
        self.schedule_refresh();
    }

    /// The restarted browse has had its chance to report: drop what it did
    /// not. One that neither reported nor became ready is no evidence.
    fn end_refresh_window(&self) {
        let drop: Vec<String> = {
            let mut s = self.state.lock().unwrap();
            let Some(seen) = s.seen_since_refresh.take() else { return };
            if !(s.results_since_refresh || s.browser_ready) {
                return;
            }
            s.browsed.keys().filter(|n| !seen.contains(*n)).cloned().collect()
        };
        for name in drop {
            self.forget(&name);
        }
        self.publish();
    }

    /// Stop browsing and forget every browsed hub, so the next start
    /// resolves each afresh. Typed entries stay.
    pub fn stop(&self) {
        {
            let mut s = self.state.lock().unwrap();
            s.want_browsing = false;
            if let Some(t) = s.restart.take() {
                t.cancel();
            }
            if let Some(t) = s.refresh.take() {
                t.cancel();
            }
            s.refresh_generation += 1;
            s.seen_since_refresh = None;
            s.browse = None;
            s.browse_id += 1;
            s.resolvers.clear();
            for (_, t) in s.resolve_retries.drain() {
                t.cancel();
            }
            s.resolve_failures.clear();
            s.browsed.clear();
            s.present.clear();
            s.gone.clear();
            s.own_names.clear();
            s.is_browsing = false;
            s.browse_error = None;
        }
        self.status_changed();
        self.publish();
    }

    fn forget(&self, name: &str) {
        let mut s = self.state.lock().unwrap();
        if s.browsed.remove(name).is_some() {
            log::info!("hub {name} gone from the browse");
        }
        s.resolvers.remove(name);
        if let Some(t) = s.resolve_retries.remove(name) {
            t.cancel();
        }
        s.resolve_failures.remove(name);
        s.gone.remove(name);
    }

    /// Resolve a hub's address again, now, with a connection. The composite
    /// asks when a connection to the hub fails: it may be on a new address,
    /// or gone.
    pub fn refresh_address(&self, hub_id: &str) {
        let (name, manual) = {
            let s = self.state.lock().unwrap();
            let name = s.browsed.iter().find(|(_, h)| h.id.eq_ignore_ascii_case(hub_id)).map(|(n, _)| n.clone());
            let manual = s.manual.iter().find(|h| h.id.eq_ignore_ascii_case(hub_id)).map(|h| (h.host.clone(), h.port));
            (name, manual)
        };
        match (name, manual) {
            (Some(name), _) => self.resolve(&name, true),
            // A typed address cannot move, but the hub behind it may have
            // changed its id, path or devices: ask now and restart the
            // backoff, never adding a second chain.
            (None, Some((host, port))) => self.fetch_manual_info(&host, port, 0),
            _ => {}
        }
    }

    /// One attempt per service at a time; a failure is retried with backoff
    /// while the service is still listed.
    fn resolve(&self, name: &str, verify: bool) {
        let token = {
            let mut s = self.state.lock().unwrap();
            if s.resolvers.contains_key(name) {
                return;
            }
            if let Some(t) = s.resolve_retries.remove(name) {
                t.cancel();
            }
            let token = s.next_token;
            s.next_token += 1;
            s.resolvers.insert(name.to_string(), token);
            token
        };
        let w = self.weak.clone();
        let q = self.queue.clone();
        let n = name.to_string();
        self.backend.resolve(
            name,
            verify,
            Box::new(move |result| {
                q.post(move || {
                    if let Some(b) = w.upgrade() {
                        b.resolved(&n, token, verify, result);
                    }
                });
            }),
        );
    }

    /// A result whose attempt was abandoned (the service left and came
    /// back, starting a new attempt) is ignored.
    fn resolved(&self, name: &str, token: u64, verify: bool, result: Option<ResolvedService>) {
        {
            let mut s = self.state.lock().unwrap();
            if s.resolvers.get(name) != Some(&token) {
                return;
            }
            s.resolvers.remove(name);
            if !s.present.contains(name) && !s.browsed.contains_key(name) {
                return;
            }
        }
        let Some(r) = result else {
            let (failures, reconfirm) = {
                let mut s = self.state.lock().unwrap();
                let f = s.resolve_failures.entry(name.to_string()).or_insert(0);
                *f += 1;
                let f = *f;
                (f, f >= RECONFIRM_AFTER_FAILURES)
            };
            if failures == 1 {
                log::info!("hub {name} did not resolve; retrying");
            }
            if reconfirm {
                self.backend.reconfirm(name);
                let newly = self.state.lock().unwrap().gone.insert(name.to_string());
                if newly {
                    log::info!("hub {name} does not answer; hidden until it does");
                    self.publish();
                }
            }
            let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
            let delay = self.tuning.resolve_retry_base.saturating_mul(factor).min(Duration::from_secs(30));
            let w = self.weak.clone();
            let n = name.to_string();
            let t = self.queue.after(delay, move || {
                let Some(b) = w.upgrade() else { return };
                {
                    let mut s = b.state.lock().unwrap();
                    s.resolve_retries.remove(&n);
                    if !s.present.contains(&n) && !s.browsed.contains_key(&n) {
                        return;
                    }
                }
                b.resolve(&n, verify);
            });
            if let Some(old) = self.state.lock().unwrap().resolve_retries.insert(name.to_string(), t) {
                old.cancel();
            }
            return;
        };
        let mut hub = DiscoveredHub::from_txt(&r.txt, name);
        hub.host = r.host;
        hub.port = r.port;
        let changed = {
            let mut s = self.state.lock().unwrap();
            s.resolve_failures.remove(name);
            let was_gone = s.gone.remove(name);
            if (self.own_hub_id)().is_some_and(|own| hub.id.eq_ignore_ascii_case(&own)) {
                s.own_names.insert(name.to_string());
                s.browsed.remove(name).is_some() || was_gone
            } else {
                if s.browsed.get(name).is_none() {
                    log::info!("hub {name} found (kind {}) at {}", hub.kind, hub.display_address());
                } else if s.browsed.get(name).is_some_and(|h| h.host != hub.host || h.port != hub.port) {
                    log::info!("hub {name} at {}", hub.display_address());
                }
                let old = s.browsed.insert(name.to_string(), hub.clone());
                old.as_ref() != Some(&hub) || was_gone
            }
        };
        if changed {
            self.publish();
        }
    }

    // ── Typed addresses ──

    /// Add a hub by typed address. It is listed at once under a stand-in id
    /// and resolved to the hub's own id, name and path by its info endpoint
    /// (spec 3.3), so its token is keyed by `hid`.
    pub fn add_manual(&self, text: &str) -> AddOutcome {
        let Some((host, port)) = parse_address(text) else { return AddOutcome::Invalid };
        {
            let mut s = self.state.lock().unwrap();
            if s.manual.iter().any(|h| h.host.eq_ignore_ascii_case(&host) && h.port == port) {
                return AddOutcome::Duplicate;
            }
            s.manual.push(DiscoveredHub {
                id: format!("manual:{host}:{port}"),
                name: host.clone(),
                kind: "unknown".into(),
                auth_mode: "pin".into(),
                device_count: 0,
                serials: Vec::new(),
                path: DEFAULT_PATH.into(),
                tls: false,
                host: host.clone(),
                port,
                is_manual: true,
                is_self: false,
            });
        }
        self.publish();
        self.fetch_manual_info(&host, port, 0);
        AddOutcome::Added
    }

    /// Remove a typed entry by its address (as typed or as listed).
    pub fn remove_manual(&self, text: &str) -> bool {
        let Some((host, port)) = parse_address(text) else { return false };
        let removed = {
            let mut s = self.state.lock().unwrap();
            let before = s.manual.len();
            s.manual.retain(|h| !(h.host.eq_ignore_ascii_case(&host) && h.port == port));
            if let Some(t) = s.info_retries.remove(&format!("{host}|{port}")) {
                t.cancel();
            }
            s.manual.len() != before
        };
        if removed {
            self.publish();
        }
        removed
    }

    /// The info endpoint answers without a session. A hub that is down when
    /// added is asked again later: until it answers, its devices are unknown
    /// and its id is only a stand-in.
    fn fetch_manual_info(&self, host: &str, port: u16, attempt: u32) {
        let key = format!("{host}|{port}");
        let endpoint = {
            let mut s = self.state.lock().unwrap();
            if let Some(t) = s.info_retries.remove(&key) {
                t.cancel();
            }
            if s.info_fetches.contains(&key) {
                return;
            }
            let Some(hub) = s.manual.iter().find(|h| h.host == host && h.port == port) else { return };
            let Some(e) = hub.endpoint() else { return };
            s.info_fetches.insert(key.clone());
            e
        };
        let w = self.weak.clone();
        let q = self.queue.clone();
        let (host, key2) = (host.to_string(), key.clone());
        (self.fetch_info)(
            &endpoint,
            Box::new(move |data| {
                let info = data.and_then(|d| HubInfoDocument::parse(&d));
                q.post(move || {
                    let Some(b) = w.upgrade() else { return };
                    b.state.lock().unwrap().info_fetches.remove(&key2);
                    match info {
                        Some(info) => b.apply_info(info, &host, port),
                        None => b.schedule_info_retry(&host, port, attempt),
                    }
                });
            }),
        );
    }

    fn schedule_info_retry(&self, host: &str, port: u16, attempt: u32) {
        let key = format!("{host}|{port}");
        if !self.state.lock().unwrap().manual.iter().any(|h| h.host == host && h.port == port) {
            return;
        }
        let factor = 1u32.checked_shl(attempt).unwrap_or(u32::MAX);
        let delay = self.tuning.info_retry_base.saturating_mul(factor).min(Duration::from_secs(60));
        let w = self.weak.clone();
        let (h, k) = (host.to_string(), key.clone());
        let t = self.queue.after(delay, move || {
            let Some(b) = w.upgrade() else { return };
            b.state.lock().unwrap().info_retries.remove(&k);
            b.fetch_manual_info(&h, port, attempt + 1);
        });
        if let Some(old) = self.state.lock().unwrap().info_retries.insert(key, t) {
            old.cancel();
        }
    }

    fn apply_info(&self, info: HubInfoDocument, host: &str, port: u16) {
        let changed = {
            let mut s = self.state.lock().unwrap();
            let own = (self.own_hub_id)();
            let Some(hub) = s.manual.iter_mut().find(|h| h.host == host && h.port == port) else { return };
            let before = hub.clone();
            if !info.id.is_empty() {
                hub.id = info.id.clone();
            }
            if let Some(n) = info.name.filter(|n| !n.is_empty()) {
                hub.name = n;
            }
            if let Some(k) = info.kind {
                hub.kind = k;
            }
            if let Some(a) = info.auth {
                hub.auth_mode = a;
            }
            hub.tls = info.tls.unwrap_or(false);
            if let Some(ws) = info.ws.filter(|w| w.starts_with('/')) {
                hub.path = ws;
            }
            hub.device_count = info.serials.len();
            hub.serials = info.serials;
            hub.is_self = own.is_some_and(|o| hub.id.eq_ignore_ascii_case(&o));
            *hub != before
        };
        if changed {
            self.publish();
        }
    }

    // ── Publishing ──

    fn publish(&self) {
        let (list, changed) = {
            let mut s = self.state.lock().unwrap();
            let mut browsed: Vec<DiscoveredHub> =
                s.browsed.iter().filter(|(n, h)| !h.host.is_empty() && !s.gone.contains(*n)).map(|(_, h)| h.clone()).collect();
            browsed.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
            browsed.extend(s.manual.iter().cloned());
            let changed = browsed != s.published;
            s.published = browsed.clone();
            (browsed, changed)
        };
        if changed {
            let f = self.on_change.lock().unwrap().clone();
            if let Some(f) = f {
                f(list);
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// The info probe (plain HTTP over tokio)
// ═══════════════════════════════════════════════════════════════════

/// GET `/dspi/v1/info` with a 5 s limit; the body, or None.
pub async fn fetch_info_http(endpoint: Endpoint) -> Option<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if endpoint.tls {
        return None;
    }
    let work = async {
        let mut stream = super::conn::connect_tcp(&endpoint).await.ok()?;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json\r\nConnection: close\r\nUser-Agent: DSPi-Console\r\n\r\n",
            super::addr::INFO_PATH,
            endpoint.request_host(),
            endpoint.port
        );
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return match parse_response(&buf, true) {
                    Parsed::Done(body) => body,
                    Parsed::Incomplete => None,
                };
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > 256 * 1024 {
                return None;
            }
            if let Parsed::Done(body) = parse_response(&buf, false) {
                return body;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), work).await.ok().flatten()
}

enum Parsed {
    /// More is due.
    Incomplete,
    /// The body, or None for a refusal (not 200) or a malformed response.
    Done(Option<Vec<u8>>),
}

/// Parses a response; `at_eof` accepts a body delimited by the close.
fn parse_response(buf: &[u8], at_eof: bool) -> Parsed {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut resp = httparse::Response::new(&mut headers);
    let head = match resp.parse(buf) {
        Ok(httparse::Status::Complete(head)) => head,
        Ok(httparse::Status::Partial) if !at_eof => return Parsed::Incomplete,
        _ => return Parsed::Done(None),
    };
    if resp.code != Some(200) {
        return Parsed::Done(None);
    }
    let header = |name: &str| {
        resp.headers.iter().find(|h| h.name.eq_ignore_ascii_case(name)).and_then(|h| std::str::from_utf8(h.value).ok()).map(str::trim)
    };
    let body = &buf[head..];
    if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        return match decode_chunked(body) {
            Some(b) => Parsed::Done(Some(b)),
            None if at_eof => Parsed::Done(None),
            None => Parsed::Incomplete,
        };
    }
    if let Some(len) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        return if body.len() >= len {
            Parsed::Done(Some(body[..len].to_vec()))
        } else if at_eof {
            Parsed::Done(None)
        } else {
            Parsed::Incomplete
        };
    }
    if at_eof {
        Parsed::Done(Some(body.to_vec()))
    } else {
        Parsed::Incomplete
    }
}

fn decode_chunked(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = body.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&body[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        if body.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;

    fn done(p: Parsed) -> Option<Option<Vec<u8>>> {
        match p {
            Parsed::Done(b) => Some(b),
            Parsed::Incomplete => None,
        }
    }

    #[test]
    fn bodies_by_length_chunks_and_close() {
        let r = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd";
        assert_eq!(done(parse_response(r, false)), Some(Some(b"abcd".to_vec())));
        assert_eq!(done(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabcd", false)), None);
        assert_eq!(done(parse_response(b"HTTP/1.1 200 OK\r\nContent-Le", false)), None);
        let c = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
        assert_eq!(done(parse_response(c, false)), Some(Some(b"abcde".to_vec())));
        assert_eq!(done(parse_response(b"HTTP/1.0 200 OK\r\n\r\n{}", true)), Some(Some(b"{}".to_vec())));
        assert_eq!(done(parse_response(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", false)), Some(None));
    }

    #[test]
    fn the_info_document_is_read_leniently() {
        let doc = br#"{"hub":{"id":"H1","name":"Studio","kind":"bridge"},"auth":"none","tls":false,"ws":"/x",
            "devices":[{"serial":"AAA"},{"name":"no serial"},{"serial":"BBB"}]}"#;
        let i = HubInfoDocument::parse(doc).unwrap();
        assert_eq!(i.id, "H1");
        assert_eq!(i.name.as_deref(), Some("Studio"));
        assert_eq!(i.kind.as_deref(), Some("bridge"));
        assert_eq!(i.auth.as_deref(), Some("none"));
        assert_eq!(i.ws.as_deref(), Some("/x"));
        assert_eq!(i.serials, vec!["AAA", "BBB"]);
        assert!(HubInfoDocument::parse(br#"{"hub":{}}"#).is_none());
        assert!(HubInfoDocument::parse(b"nope").is_none());
    }

    #[test]
    fn txt_decoding_and_defaults() {
        let txt = vec![("hid".into(), "abc".into()), ("kind".into(), "bridge".into()), ("auth".into(), "none".into()),
            ("n".into(), "2".into()), ("d".into(), "S1,S2".into()), ("tls".into(), "1".into()), ("path".into(), "/p".into())];
        let h = DiscoveredHub::from_txt(&txt, "Kitchen");
        assert_eq!((h.id.as_str(), h.kind.as_str(), h.auth_mode.as_str(), h.device_count), ("abc", "bridge", "none", 2));
        assert_eq!(h.serials, vec!["S1", "S2"]);
        assert!(h.tls);
        assert_eq!(h.path, "/p");
        let d = DiscoveredHub::from_txt(&[], "Bare");
        assert_eq!((d.id.as_str(), d.kind.as_str(), d.auth_mode.as_str(), d.path.as_str()), ("service:Bare", "console", "pin", "/dspi/v1"));
        assert!(!d.tls);
        assert!(d.endpoint().is_none(), "not resolved yet");
    }
}
