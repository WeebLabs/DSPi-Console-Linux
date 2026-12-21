//! The hub browser over a scripted DNS-SD backend: ports of the macOS
//! `HubBrowserTests` / `HubAddressTests` and the Windows
//! `LinkHubBrowserTests` that apply, plus one browse against the system's
//! Avahi (ignored: it needs the network stack).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::addr::Endpoint;
use super::browser::*;
use super::queue::SerialQueue;
use super::tests::wait_until;

const WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct FakeDnsSd {
    sinks: Mutex<Vec<BrowseSink>>,
    /// name → (host, port, txt); missing or `down` fails the resolve.
    services: Mutex<HashMap<String, ResolvedService>>,
    down: Mutex<Vec<String>>,
    resolves: AtomicU32,
    verified: AtomicU32,
    reconfirms: AtomicU32,
}

struct Handle;
impl BrowseHandle for Handle {}

impl FakeDnsSd {
    fn emit(&self, e: BrowseEvent) {
        let sink = self.sinks.lock().unwrap().last().cloned().expect("browsing");
        sink(e);
    }
    fn serve(&self, name: &str, hid: &str, host: &str) {
        let txt = vec![("hid".into(), hid.into()), ("kind".into(), "console".into()), ("auth".into(), "none".into()), ("n".into(), "1".into()), ("d".into(), "S1".into())];
        self.services.lock().unwrap().insert(name.into(), ResolvedService { host: host.into(), port: 11915, txt });
    }
}

impl DnsSdBackend for FakeDnsSd {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn browse(&self, sink: BrowseSink) -> Box<dyn BrowseHandle> {
        self.sinks.lock().unwrap().push(sink);
        Box::new(Handle)
    }
    fn resolve(&self, name: &str, verify: bool, done: ResolveDone) {
        self.resolves.fetch_add(1, Ordering::SeqCst);
        if verify {
            self.verified.fetch_add(1, Ordering::SeqCst);
        }
        let down = self.down.lock().unwrap().iter().any(|n| n == name);
        let r = if down { None } else { self.services.lock().unwrap().get(name).cloned() };
        done(r)
    }
    fn reconfirm(&self, _name: &str) {
        self.reconfirms.fetch_add(1, Ordering::SeqCst);
    }
}

fn tuning() -> BrowserTuning {
    BrowserTuning {
        resolve_retry_base: Duration::from_millis(10),
        browser_restart_delay: Duration::from_millis(10),
        refresh_interval: Duration::from_secs(60),
        early_refresh_delays: vec![],
        refresh_gap: Duration::from_millis(10),
        refresh_settle: Duration::from_millis(150),
        info_retry_base: Duration::from_millis(20),
    }
}

struct Rig {
    queue: SerialQueue,
    dns: Arc<FakeDnsSd>,
    browser: Arc<HubBrowser>,
    info: Arc<Mutex<HashMap<String, Option<Vec<u8>>>>>,
    info_calls: Arc<AtomicU32>,
    published: Arc<AtomicU32>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.queue.stop();
    }
}

fn rig(own: Option<&str>) -> Rig {
    let queue = SerialQueue::new("test browser");
    let dns = Arc::new(FakeDnsSd::default());
    let info: Arc<Mutex<HashMap<String, Option<Vec<u8>>>>> = Arc::default();
    let info_calls = Arc::new(AtomicU32::new(0));
    let (i2, c2) = (Arc::clone(&info), Arc::clone(&info_calls));
    let fetch: InfoFetcher = Arc::new(move |e: &Endpoint, done| {
        c2.fetch_add(1, Ordering::SeqCst);
        let body = i2.lock().unwrap().get(&e.display_address()).cloned().flatten();
        done(body)
    });
    let own = own.map(str::to_string);
    let browser = HubBrowser::new(queue.clone(), dns.clone(), fetch, Arc::new(move || own.clone()), tuning());
    let published = Arc::new(AtomicU32::new(0));
    let p2 = Arc::clone(&published);
    browser.set_on_change(Some(Arc::new(move |_| {
        p2.fetch_add(1, Ordering::SeqCst);
    })));
    Rig { queue, dns, browser, info, info_calls, published }
}

impl Rig {
    fn on<R: Send + 'static>(&self, f: impl FnOnce(&HubBrowser) -> R + Send + 'static) -> R {
        let b = Arc::clone(&self.browser);
        self.queue.sync(move || f(&b)).unwrap()
    }
    fn ids(&self) -> Vec<String> {
        self.browser.hubs().into_iter().map(|h| h.id).collect()
    }
    fn start(&self) {
        self.on(|b| b.start());
        self.dns.emit(BrowseEvent::Ready);
    }
}

#[test]
fn finding_hubs_is_off_until_started() {
    let r = rig(None);
    assert!(r.dns.sinks.lock().unwrap().is_empty());
    assert!(!r.browser.is_browsing());
    assert_eq!(super::service::ClientPrefs::default().look_for_hubs, false, "off by default, as on macOS");
}

#[test]
fn a_browsed_hub_is_listed_once_resolved_and_dropped_on_goodbye() {
    let r = rig(None);
    r.dns.serve("Studio", "H1", "192.168.1.20");
    r.start();
    assert!(wait_until(WAIT, || r.browser.is_browsing()));
    r.dns.emit(BrowseEvent::Added("Studio".into()));
    assert!(wait_until(WAIT, || r.ids() == ["H1"]));
    let h = &r.browser.hubs()[0];
    assert_eq!((h.name.as_str(), h.host.as_str(), h.port, h.auth_mode.as_str()), ("Studio", "192.168.1.20", 11915, "none"));
    assert_eq!(h.serials, vec!["S1"]);
    assert!(!h.is_manual);
    assert_eq!(r.dns.verified.load(Ordering::SeqCst), 0, "a routine resolve does not connect");
    r.dns.emit(BrowseEvent::Removed("Studio".into()));
    assert!(wait_until(WAIT, || r.ids().is_empty()));
}

/// A flood of announcements is followed only up to the cap: the list and
/// the resolves stay bounded, and a hub is followed again once room is made.
#[test]
fn a_flood_of_announced_hubs_is_capped() {
    let r = rig(None);
    for i in 0..(MAX_BROWSED_SERVICES + 100) {
        r.dns.serve(&format!("Spam{i}"), &format!("H{i}"), "192.168.1.20");
    }
    r.start();
    for i in 0..(MAX_BROWSED_SERVICES + 100) {
        r.dns.emit(BrowseEvent::Added(format!("Spam{i}")));
    }
    assert!(wait_until(WAIT, || r.ids().len() == MAX_BROWSED_SERVICES));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(r.ids().len(), MAX_BROWSED_SERVICES);
    assert_eq!(r.dns.resolves.load(Ordering::SeqCst) as usize, MAX_BROWSED_SERVICES, "the rest are not resolved");
    r.dns.emit(BrowseEvent::Removed("Spam0".into()));
    r.dns.emit(BrowseEvent::Added(format!("Spam{}", MAX_BROWSED_SERVICES + 5)));
    let late = format!("H{}", MAX_BROWSED_SERVICES + 5);
    assert!(wait_until(WAIT, || r.ids().contains(&late)), "room made is used");
}

#[test]
fn this_consoles_own_hub_is_left_out() {
    let r = rig(Some("own-hub"));
    r.dns.serve("Me", "OWN-HUB", "192.168.1.2");
    r.dns.serve("Other", "H2", "192.168.1.3");
    r.start();
    r.dns.emit(BrowseEvent::Added("Me".into()));
    r.dns.emit(BrowseEvent::Added("Other".into()));
    assert!(wait_until(WAIT, || r.ids() == ["H2"]));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(r.ids(), ["H2"]);
}

#[test]
fn a_re_announced_hub_is_resolved_again_for_its_new_address() {
    let r = rig(None);
    r.dns.serve("Studio", "H1", "192.168.1.20");
    r.start();
    r.dns.emit(BrowseEvent::Added("Studio".into()));
    assert!(wait_until(WAIT, || r.ids() == ["H1"]));
    r.dns.serve("Studio", "H1", "192.168.1.99");
    r.dns.emit(BrowseEvent::Added("Studio".into()));
    assert!(wait_until(WAIT, || r.browser.hubs()[0].host == "192.168.1.99"), "addresses stay current without a restart");
}

#[test]
fn a_hub_that_lost_power_is_hidden_within_seconds_and_returns_when_it_answers() {
    let r = rig(None);
    r.dns.serve("Studio", "H1", "192.168.1.20");
    r.start();
    r.dns.emit(BrowseEvent::Added("Studio".into()));
    assert!(wait_until(WAIT, || r.ids() == ["H1"]));
    // No goodbye: the composite's connection fails and asks the browser.
    r.dns.down.lock().unwrap().push("Studio".into());
    r.on(|b| b.refresh_address("h1"));
    assert!(wait_until(WAIT, || r.ids().is_empty()), "hidden after three failed resolves");
    assert!(r.dns.reconfirms.load(Ordering::SeqCst) >= 1, "the responder is asked to reconfirm");
    assert!(r.dns.verified.load(Ordering::SeqCst) >= 3, "each try connects");
    // Power back: it answers a retry and is listed again.
    r.dns.down.lock().unwrap().clear();
    assert!(wait_until(WAIT, || r.ids() == ["H1"]));
}

#[test]
fn a_restarted_search_drops_only_what_it_no_longer_sees() {
    let r = rig(None);
    r.dns.serve("A", "HA", "10.0.0.1");
    r.dns.serve("B", "HB", "10.0.0.2");
    r.start();
    r.dns.emit(BrowseEvent::Added("A".into()));
    r.dns.emit(BrowseEvent::Added("B".into()));
    assert!(wait_until(WAIT, || r.ids().len() == 2));
    let starts = r.browser.browser_starts();
    r.on(|b| b.refresh());
    assert!(wait_until(WAIT, || r.browser.browser_starts() == starts + 1));
    // The new browse reports A only; B is kept until the settle window ends.
    r.dns.emit(BrowseEvent::Ready);
    r.dns.emit(BrowseEvent::Added("A".into()));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(r.ids().len(), 2, "results only add while the window is open");
    assert!(wait_until(WAIT, || r.ids() == ["HA"]));
}

#[test]
fn a_restart_that_reports_nothing_drops_nothing() {
    let r = rig(None);
    r.dns.serve("A", "HA", "10.0.0.1");
    r.start();
    r.dns.emit(BrowseEvent::Added("A".into()));
    assert!(wait_until(WAIT, || r.ids() == ["HA"]));
    let starts = r.browser.browser_starts();
    r.on(|b| b.refresh());
    assert!(wait_until(WAIT, || r.browser.browser_starts() == starts + 1));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.ids(), ["HA"], "a browse that never became ready is no evidence");
}

#[test]
fn a_failed_browser_is_rebuilt() {
    let r = rig(None);
    r.start();
    let starts = r.browser.browser_starts();
    r.dns.emit(BrowseEvent::Failed("daemon restarted".into()));
    assert!(wait_until(WAIT, || r.browser.browser_starts() == starts + 1));
}

#[test]
fn stopping_forgets_browsed_hubs_but_keeps_typed_ones() {
    let r = rig(None);
    r.dns.serve("A", "HA", "10.0.0.1");
    r.start();
    r.dns.emit(BrowseEvent::Added("A".into()));
    assert!(wait_until(WAIT, || r.ids() == ["HA"]));
    assert_eq!(r.on(|b| b.add_manual("10.0.0.9")), AddOutcome::Added);
    r.on(|b| b.stop());
    assert_eq!(r.ids(), ["manual:10.0.0.9:11915"]);
    assert!(!r.browser.is_browsing());
}

// ── Typed addresses ──

fn info_doc(id: &str, name: &str) -> Vec<u8> {
    serde_json::json!({"hub": {"id": id, "name": name, "kind": "bridge"}, "auth": "pin", "tls": false, "ws": "/dspi/v1",
        "devices": [{"serial": "S9"}]})
    .to_string()
    .into_bytes()
}

#[test]
fn a_typed_address_is_listed_at_once_and_named_by_its_info() {
    let r = rig(None);
    r.info.lock().unwrap().insert("10.0.0.9:11915".into(), Some(info_doc("H9", "Garage")));
    assert_eq!(r.on(|b| b.add_manual("10.0.0.9")), AddOutcome::Added);
    assert!(wait_until(WAIT, || r.ids() == ["H9"]));
    let h = &r.browser.hubs()[0];
    assert_eq!((h.name.as_str(), h.kind.as_str(), h.auth_mode.as_str()), ("Garage", "bridge", "pin"));
    assert_eq!(h.serials, vec!["S9"]);
    assert!(h.is_manual && !h.is_self);
    assert_eq!(r.on(|b| b.add_manual("10.0.0.9:11915")), AddOutcome::Duplicate);
    assert_eq!(r.on(|b| b.add_manual("not an address")), AddOutcome::Invalid);
    assert!(r.on(|b| b.remove_manual("10.0.0.9")));
    assert!(r.ids().is_empty());
}

#[test]
fn a_typed_address_of_this_console_is_kept_but_marked() {
    let r = rig(Some("me"));
    r.info.lock().unwrap().insert("127.0.0.1:11915".into(), Some(info_doc("ME", "This Mac")));
    r.on(|b| b.add_manual("127.0.0.1"));
    assert!(wait_until(WAIT, || r.browser.hubs().first().is_some_and(|h| h.is_self)));
}

#[test]
fn a_typed_hub_that_is_down_is_asked_again_with_one_retry_chain() {
    let r = rig(None);
    r.on(|b| b.add_manual("[fe80::1%lo]:9000"));
    assert!(wait_until(WAIT, || r.info_calls.load(Ordering::SeqCst) >= 3), "retried with backoff");
    // Asking for the address again while a retry waits restarts the chain
    // rather than adding a second one.
    for _ in 0..5 {
        r.on(|b| b.refresh_address("manual:fe80::1%lo:9000"));
    }
    assert!(r.browser.pending_info_retries() <= 1);
    r.info.lock().unwrap().insert("[fe80::1%lo]:9000".into(), Some(info_doc("H6", "Six")));
    assert!(wait_until(WAIT, || r.ids() == ["H6"]));
    assert!(wait_until(WAIT, || r.browser.pending_info_retries() == 0));
    let calls = r.info_calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(r.info_calls.load(Ordering::SeqCst), calls, "no chain left running");
    let _ = r.published.load(Ordering::SeqCst);
}

#[test]
fn removing_a_typed_hub_stops_its_retries() {
    let r = rig(None);
    r.on(|b| b.add_manual("10.1.1.1"));
    assert!(wait_until(WAIT, || r.info_calls.load(Ordering::SeqCst) >= 2));
    r.on(|b| b.remove_manual("10.1.1.1"));
    std::thread::sleep(Duration::from_millis(100));
    let calls = r.info_calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.info_calls.load(Ordering::SeqCst), calls);
}

#[test]
fn the_info_probe_reads_a_real_hub() {
    let hub = super::tests::hub_rig(crate::link::messages::AuthMode::Pin);
    let body = super::runtime().block_on(fetch_info_http(hub.endpoint())).expect("the hub answers");
    let info = HubInfoDocument::parse(&body).unwrap();
    assert_eq!(info.id, hub.id());
    assert_eq!(info.auth.as_deref(), Some("pin"));
    assert_eq!(info.serials, vec![crate::link::fixture_device::FIXTURE_SERIAL]);
    // Nobody there: None within the limit.
    let dead = Endpoint::new("127.0.0.1", 1);
    assert!(super::runtime().block_on(fetch_info_http(dead)).is_none());
}

/// Browse the real network through Avahi (or mdns-sd) for a hub this test
/// shares itself. Needs the Avahi daemon and multicast on a real
/// interface: `cargo test -- --ignored avahi`.
#[test]
#[ignore]
fn avahi_finds_a_locally_advertised_hub() {
    use crate::link::dnssd::{Advertisement, Advertiser};
    let hub = super::tests::hub_rig(crate::link::messages::AuthMode::None);
    let ad = Advertiser::start(Arc::new(|| {}));
    ad.publish(Advertisement {
        name: format!("DSPi Link browse test {}", std::process::id()),
        port: hub.port,
        hub_id: hub.id(),
        auth: crate::link::messages::AuthMode::None,
        serials: vec![crate::link::fixture_device::FIXTURE_SERIAL.into()],
        web: false,
    });
    let queue = SerialQueue::new("avahi test");
    let backend: Arc<dyn DnsSdBackend> = Arc::new(super::dnssd_browse::AutoDnsSd::new(super::runtime()));
    let fetch: InfoFetcher = Arc::new(|_e: &Endpoint, done| done(None));
    let browser = HubBrowser::new(queue.clone(), backend, fetch, Arc::new(|| None), BrowserTuning::default());
    let b = Arc::clone(&browser);
    queue.sync(move || b.start());
    let id = hub.id();
    assert!(
        wait_until(Duration::from_secs(20), || browser.hubs().iter().any(|h| h.id == id)),
        "found through {}: {:?}",
        browser.backend_name(),
        browser.hubs()
    );
    let h = browser.hubs().into_iter().find(|h| h.id == id).unwrap();
    assert_eq!(h.port, hub.port);
    eprintln!("found {} at {} through {}", h.name, h.display_address(), browser.backend_name());
    ad.stop();
    queue.stop();
}
