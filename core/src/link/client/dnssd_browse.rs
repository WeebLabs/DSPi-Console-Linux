//! DNS-SD browsing for the hub browser: Avahi over D-Bus when its daemon
//! runs (the system's responder, matching `link::dnssd`'s advertiser), else
//! `mdns-sd`. `DSPI_LINK_DNSSD=mdns-sd` forces the fallback.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;

use super::addr::{host_text, is_link_local, Endpoint};
use super::browser::{BrowseEvent, BrowseHandle, BrowseSink, DnsSdBackend, ResolveDone, ResolvedService};
use crate::link::dnssd::SERVICE_TYPE;

/// How long a resolve, and the connection that verifies it, may take.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether a TCP connection to the resolved address is taken (the macOS
/// resolve), within the resolve timeout.
async fn reachable(host: &str, port: u16) -> bool {
    let e = Endpoint::new(host, port);
    matches!(tokio::time::timeout(RESOLVE_TIMEOUT, super::conn::connect_tcp(&e)).await, Ok(Ok(_)))
}

/// TXT strings as key/value pairs; a key without "=" has an empty value.
fn txt_pairs(strings: &[Vec<u8>]) -> Vec<(String, String)> {
    strings
        .iter()
        .filter_map(|s| {
            let s = String::from_utf8_lossy(s);
            if s.is_empty() {
                return None;
            }
            Some(match s.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => (s.to_string(), String::new()),
            })
        })
        .collect()
}

/// The backend chosen at first use: Avahi when it answers, else mdns-sd.
pub struct AutoDnsSd {
    rt: tokio::runtime::Handle,
    chosen: OnceLock<Arc<dyn DnsSdBackend>>,
}

impl AutoDnsSd {
    pub fn new(rt: tokio::runtime::Handle) -> AutoDnsSd {
        AutoDnsSd { rt, chosen: OnceLock::new() }
    }

    /// Decides on first call; blocks up to a few seconds while the system
    /// bus is asked, so call it off the UI thread (the browser runs on the
    /// client's serial queue).
    fn backend(&self) -> &Arc<dyn DnsSdBackend> {
        self.chosen.get_or_init(|| {
            let forced = std::env::var("DSPI_LINK_DNSSD").ok();
            if forced.as_deref() != Some("mdns-sd") {
                let rt = self.rt.clone();
                let probe = std::thread::spawn(move || rt.block_on(AvahiBrowse::connect()));
                match probe.join() {
                    Ok(Ok(conn)) => {
                        log::info!("hub browser: using Avahi");
                        return Arc::new(AvahiBrowse { rt: self.rt.clone(), conn, instances: Arc::default() });
                    }
                    Ok(Err(e)) => log::info!("hub browser: Avahi unavailable ({e}); using mdns-sd"),
                    Err(_) => {}
                }
            }
            match MdnsBrowse::new() {
                Ok(m) => Arc::new(m),
                Err(e) => {
                    log::warn!("hub browser: no mDNS available: {e}");
                    Arc::new(NoDnsSd(e))
                }
            }
        })
    }
}

impl DnsSdBackend for AutoDnsSd {
    fn name(&self) -> &'static str {
        self.chosen.get().map(|b| b.name()).unwrap_or("auto")
    }
    fn browse(&self, sink: BrowseSink) -> Box<dyn BrowseHandle> {
        self.backend().browse(sink)
    }
    fn resolve(&self, name: &str, verify: bool, done: ResolveDone) {
        self.backend().resolve(name, verify, done)
    }
    fn reconfirm(&self, name: &str) {
        self.backend().reconfirm(name)
    }
}

/// Neither responder could be used.
struct NoDnsSd(String);

struct NoHandle;
impl BrowseHandle for NoHandle {}

impl DnsSdBackend for NoDnsSd {
    fn name(&self) -> &'static str {
        "none"
    }
    fn browse(&self, sink: BrowseSink) -> Box<dyn BrowseHandle> {
        sink(BrowseEvent::Failed(self.0.clone()));
        Box::new(NoHandle)
    }
    fn resolve(&self, _name: &str, _verify: bool, done: ResolveDone) {
        done(None)
    }
    fn reconfirm(&self, _name: &str) {}
}

// ═══════════════════════════════════════════════════════════════════
// Avahi
// ═══════════════════════════════════════════════════════════════════

const AVAHI: &str = "org.freedesktop.Avahi";
const AVAHI_SERVER: &str = "org.freedesktop.Avahi.Server";
const AVAHI_BROWSER: &str = "org.freedesktop.Avahi.ServiceBrowser";
const UNSPEC: i32 = -1;
const PROTO_INET: i32 = 0;
const SERVER_RUNNING: i32 = 2;

/// Where Avahi saw each instance: (interface, protocol) pairs.
type Instances = Arc<Mutex<HashMap<String, HashSet<(i32, i32)>>>>;

struct AvahiBrowse {
    rt: tokio::runtime::Handle,
    conn: zbus::Connection,
    instances: Instances,
}

struct AvahiHandle(tokio::task::AbortHandle);

impl BrowseHandle for AvahiHandle {}

impl Drop for AvahiHandle {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl AvahiBrowse {
    async fn connect() -> Result<zbus::Connection, String> {
        let conn = tokio::time::timeout(Duration::from_secs(3), zbus::Connection::system())
            .await
            .map_err(|_| "no answer from the system bus".to_string())?
            .map_err(|e| e.to_string())?;
        let state: i32 = server_call(&conn, "GetState", &()).await?;
        if state != SERVER_RUNNING {
            return Err(format!("the Avahi daemon is not running (state {state})"));
        }
        Ok(conn)
    }

    async fn run(conn: zbus::Connection, instances: Instances, sink: BrowseSink) {
        // ServiceBrowserPrepare + Start (Avahi 0.8) so no signal is lost
        // between creating the browser and subscribing to it.
        let args = (UNSPEC, UNSPEC, SERVICE_TYPE, "", 0u32);
        let (path, prepared): (zbus::zvariant::OwnedObjectPath, bool) =
            match server_call::<_, zbus::zvariant::OwnedObjectPath>(&conn, "ServiceBrowserPrepare", &args).await {
                Ok(p) => (p, true),
                Err(_) => match server_call::<_, zbus::zvariant::OwnedObjectPath>(&conn, "ServiceBrowserNew", &args).await {
                    Ok(p) => (p, false),
                    Err(e) => return sink(BrowseEvent::Failed(e)),
                },
            };
        let rule = match zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(AVAHI_BROWSER)
            .and_then(|b| b.path(path.clone()))
            .map(|b| b.build())
        {
            Ok(r) => r,
            Err(e) => return sink(BrowseEvent::Failed(e.to_string())),
        };
        let mut stream = match zbus::MessageStream::for_match_rule(rule, &conn, Some(64)).await {
            Ok(s) => s,
            Err(e) => return sink(BrowseEvent::Failed(e.to_string())),
        };
        let guard = FreeOnDrop { conn: conn.clone(), path: path.clone() };
        if prepared {
            let started = tokio::time::timeout(
                Duration::from_secs(5),
                conn.call_method(Some(AVAHI), path.as_str(), Some(AVAHI_BROWSER), "Start", &()),
            )
            .await;
            if !matches!(started, Ok(Ok(_))) {
                return sink(BrowseEvent::Failed("Avahi did not start the browse".into()));
            }
        }
        let mut mine: HashMap<String, HashSet<(i32, i32)>> = HashMap::new();
        let mut ready = false;
        while let Some(msg) = stream.next().await {
            let Ok(msg) = msg else { continue };
            let member = msg.header().member().map(|m| m.to_string()).unwrap_or_default();
            match member.as_str() {
                "ItemNew" | "ItemRemove" => {
                    let Ok((iface, proto, name, _ty, _domain, _flags)) = msg.body().deserialize::<(i32, i32, String, String, String, u32)>()
                    else {
                        continue;
                    };
                    let entry = mine.entry(name.clone()).or_default();
                    let first = entry.is_empty();
                    if member == "ItemNew" {
                        entry.insert((iface, proto));
                        instances.lock().unwrap().entry(name.clone()).or_default().insert((iface, proto));
                        if first {
                            sink(BrowseEvent::Added(name));
                        }
                    } else {
                        entry.remove(&(iface, proto));
                        if let Some(all) = instances.lock().unwrap().get_mut(&name) {
                            all.remove(&(iface, proto));
                        }
                        if entry.is_empty() {
                            mine.remove(&name);
                            sink(BrowseEvent::Removed(name));
                        }
                    }
                }
                "AllForNow" | "CacheExhausted" => {
                    if !ready {
                        ready = true;
                        // Where an earlier browse saw them may be gone (a hub
                        // that moved from Ethernet to Wi-Fi)
                        *instances.lock().unwrap() = mine.clone();
                        sink(BrowseEvent::Ready);
                    }
                }
                "Failure" => {
                    let e = msg.body().deserialize::<(String,)>().map(|(e,)| e).unwrap_or_else(|_| "Avahi failure".into());
                    return sink(BrowseEvent::Failed(e));
                }
                _ => {}
            }
        }
        drop(guard);
        sink(BrowseEvent::Failed("lost the connection to Avahi".into()));
    }

    async fn resolve_async(conn: zbus::Connection, instances: Instances, name: String, verify: bool) -> Option<ResolvedService> {
        let mut places: Vec<(i32, i32)> = instances.lock().unwrap().get(&name).map(|s| s.iter().copied().collect()).unwrap_or_default();
        // IPv4 queries first, then whatever else Avahi saw it on.
        places.sort_by_key(|(iface, proto)| (*proto != PROTO_INET, *iface));
        places.push((UNSPEC, UNSPEC));
        for (iface, proto) in places {
            // A private IPv4 address first; then any family (an IPv6-only hub).
            for aproto in [PROTO_INET, UNSPEC] {
                type Reply = (i32, i32, String, String, String, String, i32, String, u16, Vec<Vec<u8>>, u32);
                let args = (iface, proto, name.as_str(), SERVICE_TYPE, "", aproto, 0u32);
                let Ok(reply) = server_call::<_, Reply>(&conn, "ResolveService", &args).await else { continue };
                let (r_iface, _, _, _, _, _host, _, address, port, txt, _) = reply;
                let host = host_text(&address, (r_iface >= 0).then_some(r_iface as u32));
                if verify && !reachable(&host, port).await {
                    return None;
                }
                return Some(ResolvedService { host, port, txt: txt_pairs(&txt) });
            }
        }
        None
    }
}

/// Frees the Avahi browser object when the browse ends.
struct FreeOnDrop {
    conn: zbus::Connection,
    path: zbus::zvariant::OwnedObjectPath,
}

impl Drop for FreeOnDrop {
    fn drop(&mut self) {
        let conn = self.conn.clone();
        let path = self.path.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = conn.call_method(Some(AVAHI), path.as_str(), Some(AVAHI_BROWSER), "Free", &()).await;
            });
        }
    }
}

async fn server_call<B, R>(conn: &zbus::Connection, method: &str, body: &B) -> Result<R, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
{
    let reply = tokio::time::timeout(RESOLVE_TIMEOUT, conn.call_method(Some(AVAHI), "/", Some(AVAHI_SERVER), method, body))
        .await
        .map_err(|_| format!("Avahi {method} timed out"))?
        .map_err(|e| e.to_string())?;
    reply.body().deserialize::<R>().map_err(|e| e.to_string())
}

impl DnsSdBackend for AvahiBrowse {
    fn name(&self) -> &'static str {
        "avahi"
    }

    fn browse(&self, sink: BrowseSink) -> Box<dyn BrowseHandle> {
        let task = self.rt.spawn(AvahiBrowse::run(self.conn.clone(), Arc::clone(&self.instances), sink));
        Box::new(AvahiHandle(task.abort_handle()))
    }

    fn resolve(&self, name: &str, verify: bool, done: ResolveDone) {
        let (conn, instances, name) = (self.conn.clone(), Arc::clone(&self.instances), name.to_string());
        self.rt.spawn(async move { done(AvahiBrowse::resolve_async(conn, instances, name, verify).await) });
    }

    /// Avahi offers no reconfirm over D-Bus; the browser hides the hub
    /// until a resolve with a connection answers again.
    fn reconfirm(&self, _name: &str) {}
}

// ═══════════════════════════════════════════════════════════════════
// mdns-sd
// ═══════════════════════════════════════════════════════════════════

struct MdnsBrowse {
    daemon: mdns_sd::ServiceDaemon,
    /// The latest resolved record per instance name, with its full name.
    resolved: Arc<Mutex<HashMap<String, (String, mdns_sd::ResolvedService)>>>,
}

fn service_domain() -> String {
    format!("{SERVICE_TYPE}.local.")
}

struct MdnsHandle {
    daemon: mdns_sd::ServiceDaemon,
}

impl BrowseHandle for MdnsHandle {}

impl Drop for MdnsHandle {
    fn drop(&mut self) {
        let _ = self.daemon.stop_browse(&service_domain());
    }
}

/// The instance label of a full name ("Studio._dspi._tcp.local." → "Studio").
fn instance_of(fullname: &str) -> String {
    let unescaped = mdns_sd::instance_name_unescaped(fullname);
    match unescaped.find(&format!(".{SERVICE_TYPE}")) {
        Some(i) => unescaped[..i].to_string(),
        None => unescaped,
    }
}

impl MdnsBrowse {
    fn new() -> Result<MdnsBrowse, String> {
        let daemon = mdns_sd::ServiceDaemon::new().map_err(|e| e.to_string())?;
        Ok(MdnsBrowse { daemon, resolved: Arc::default() })
    }

    /// A private IPv4 address first, then link-local IPv6 with its scope,
    /// then anything (Windows `BestAddress`).
    fn best_address(r: &mdns_sd::ResolvedService) -> Option<String> {
        let addrs: Vec<&mdns_sd::ScopedIp> = r.get_addresses().iter().collect();
        let private_v4 = addrs.iter().find(|a| matches!(a.to_ip_addr(), IpAddr::V4(v4) if v4.is_private()));
        let link_local = addrs.iter().find(|a| matches!(a.to_ip_addr(), IpAddr::V6(v6) if is_link_local(&v6)));
        let pick = private_v4.or(link_local).or_else(|| addrs.first())?;
        Some(match pick {
            mdns_sd::ScopedIp::V6(v6) if is_link_local(v6.addr()) => format!("{}%{}", v6.addr(), v6.scope_id().name),
            other => other.to_ip_addr().to_string(),
        })
    }
}

impl DnsSdBackend for MdnsBrowse {
    fn name(&self) -> &'static str {
        "mdns-sd"
    }

    fn browse(&self, sink: BrowseSink) -> Box<dyn BrowseHandle> {
        let rx = match self.daemon.browse(&service_domain()) {
            Ok(rx) => rx,
            Err(e) => {
                sink(BrowseEvent::Failed(e.to_string()));
                return Box::new(NoHandle);
            }
        };
        let resolved = Arc::clone(&self.resolved);
        let _ = std::thread::Builder::new().name("DSPi Link mdns browse".into()).spawn(move || {
            let mut ready = false;
            while let Ok(event) = rx.recv() {
                match event {
                    mdns_sd::ServiceEvent::SearchStarted(_) if !ready => {
                        ready = true;
                        sink(BrowseEvent::Ready);
                    }
                    mdns_sd::ServiceEvent::ServiceResolved(info) => {
                        let name = instance_of(info.get_fullname());
                        resolved.lock().unwrap().insert(name.clone(), (info.get_fullname().to_string(), *info));
                        // New, or changed (a TXT update): the browser resolves again.
                        sink(BrowseEvent::Added(name));
                    }
                    mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                        let name = instance_of(&fullname);
                        resolved.lock().unwrap().remove(&name);
                        sink(BrowseEvent::Removed(name));
                    }
                    mdns_sd::ServiceEvent::SearchStopped(_) => return,
                    _ => {}
                }
            }
        });
        Box::new(MdnsHandle { daemon: self.daemon.clone() })
    }

    fn resolve(&self, name: &str, verify: bool, done: ResolveDone) {
        let found = self.resolved.lock().unwrap().get(name).map(|(_, r)| {
            let txt = r.get_properties().iter().map(|p| (p.key().to_string(), p.val_str().to_string())).collect();
            (Self::best_address(r), r.get_port(), txt)
        });
        let Some((Some(host), port, txt)) = found else { return done(None) };
        if !verify {
            return done(Some(ResolvedService { host, port, txt }));
        }
        std::thread::spawn(move || {
            let ok = super::runtime().block_on(reachable(&host, port));
            done(ok.then_some(ResolvedService { host, port, txt }));
        });
    }

    /// RFC 6762 10.4: re-query, and drop the record when nothing answers.
    fn reconfirm(&self, name: &str) {
        if let Some((fullname, _)) = self.resolved.lock().unwrap().get(name) {
            let _ = self.daemon.verify(fullname.clone(), Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_strings_split_at_the_first_equals() {
        let t = txt_pairs(&[b"hid=a=b".to_vec(), b"flag".to_vec(), Vec::new()]);
        assert_eq!(t, vec![("hid".to_string(), "a=b".to_string()), ("flag".to_string(), String::new())]);
    }

    #[test]
    fn instance_names_come_from_full_names() {
        assert_eq!(instance_of("Studio Mac._dspi._tcp.local."), "Studio Mac");
        assert_eq!(instance_of("L\\.A Hub._dspi._tcp.local."), "L.A Hub");
    }
}
