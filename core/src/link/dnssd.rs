//! DNS-SD advertising of the hub (spec 3.1): `_dspi._tcp`, the hub's name as
//! the instance, its port, and the TXT keys of [`Advertisement::txt`].
//!
//! Avahi over D-Bus first (the system's own mDNS responder, which owns port
//! 5353 on a Linux desktop and answers for the host's `.local` name); where
//! no Avahi daemon runs, `mdns-sd` answers itself under the host name
//! `dspi-<first 8 of the hub id>.local`.
//!
//! Port of the macOS `LinkDiscovery` (TXT layout and the 400-byte rule for
//! `d`). A name or port change re-registers; a TXT change (device count,
//! serials, access mode) updates the live registration. An Avahi name
//! collision takes Avahi's alternative name ("Studio #2").

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc;

use super::messages::AuthMode;

pub const SERVICE_TYPE: &str = "_dspi._tcp";

/// What the hub advertises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertisement {
    /// The instance name: the hub's user-visible name.
    pub name: String,
    pub port: u16,
    /// Lowercase UUID.
    pub hub_id: String,
    pub auth: AuthMode,
    /// Serials of the shared devices.
    pub serials: Vec<String>,
    pub web: bool,
}

/// TXT budget: `d` is left out if the record would reach this many bytes.
const TXT_LIMIT: usize = 400;

impl Advertisement {
    /// The TXT keys, in order: `v`, `hid`, `kind`, `auth`, `n`, `web` when
    /// served, and `d` while the whole record stays under 400 bytes (and the
    /// entry fits one 255-byte TXT string).
    pub fn txt(&self) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = vec![
            ("v".into(), "1".into()),
            ("hid".into(), self.hub_id.clone()),
            ("kind".into(), "console".into()),
            ("auth".into(), self.auth.as_str().into()),
            ("n".into(), self.serials.len().to_string()),
        ];
        if self.web {
            pairs.push(("web".into(), "1".into()));
        }
        let joined = self.serials.join(",");
        if !joined.is_empty() {
            let tentative: usize = pairs.iter().map(|(k, v)| 1 + k.len() + 1 + v.len()).sum::<usize>() + 1 + 2 + joined.len();
            if tentative < TXT_LIMIT && 2 + joined.len() <= 255 {
                pairs.push(("d".into(), joined));
            }
        }
        pairs
    }

    /// The TXT strings as DNS-SD carries them (`aay` for Avahi).
    pub fn txt_strings(&self) -> Vec<Vec<u8>> {
        self.txt().into_iter().map(|(k, v)| format!("{k}={v}").into_bytes().into_iter().take(255).collect()).collect()
    }
}

/// What the advertiser is doing, for the settings UI and the Origin gate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdvertiserStatus {
    /// "avahi" or "mdns-sd" once one has registered.
    pub backend: Option<&'static str>,
    /// The instance name actually registered (after a collision rename).
    pub registered_name: Option<String>,
    /// The host name the service points at (`studio.local`).
    pub host_name: Option<String>,
    pub error: Option<String>,
}

enum Cmd {
    Publish(Advertisement),
    Stop,
}

/// Runs the advertising on its own thread.
pub struct Advertiser {
    tx: mpsc::UnboundedSender<Cmd>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<AdvertiserStatus>>,
}

type OnChange = Arc<dyn Fn() + Send + Sync>;

impl Advertiser {
    /// Starts the thread; nothing is advertised until [`Self::publish`].
    /// `on_change` runs when the status changes.
    pub fn start(on_change: OnChange) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let status = Arc::new(Mutex::new(AdvertiserStatus::default()));
        let st = Arc::clone(&status);
        let thread = std::thread::Builder::new()
            .name("dspi-link-dnssd".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(e) => {
                        log::warn!("link dnssd: no runtime: {e}");
                        return;
                    }
                };
                rt.block_on(run(rx, st, on_change));
            })
            .ok();
        Advertiser { tx, thread, status }
    }

    /// Registers, or updates the live registration.
    pub fn publish(&self, ad: Advertisement) {
        let _ = self.tx.send(Cmd::Publish(ad));
    }

    pub fn status(&self) -> AdvertiserStatus {
        self.status.lock().unwrap().clone()
    }

    /// Withdraws the service and ends the thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum Backend {
    Avahi(Avahi),
    Mdns(Mdns),
}

async fn run(mut rx: mpsc::UnboundedReceiver<Cmd>, status: Arc<Mutex<AdvertiserStatus>>, on_change: OnChange) {
    let set = |f: &dyn Fn(&mut AdvertiserStatus)| {
        f(&mut status.lock().unwrap());
        on_change();
    };
    let mut backend: Option<Backend> = None;
    loop {
        // Avahi's collision signal, while registered with it.
        let collision = async {
            match &mut backend {
                Some(Backend::Avahi(a)) => a.next_collision().await,
                _ => std::future::pending().await,
            }
        };
        let mut latest = tokio::select! {
            cmd = rx.recv() => match cmd {
                Some(Cmd::Publish(ad)) => ad,
                Some(Cmd::Stop) | None => break,
            },
            _ = collision => {
                if let Some(Backend::Avahi(a)) = &mut backend {
                    match a.rename_after_collision().await {
                        Ok(name) => set(&|s| s.registered_name = Some(name.clone())),
                        Err(e) => set(&|s| s.error = Some(format!("Avahi: {e}"))),
                    }
                }
                continue;
            }
        };
        // Coalesce a burst of changes into the latest.
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::Publish(ad) => latest = ad,
                Cmd::Stop => {
                    withdraw(backend.take()).await;
                    return;
                }
            }
        }
        let ad = latest;
        if backend.is_none() {
            backend = match Avahi::connect().await {
                Ok(a) => {
                    let host = a.host.clone();
                    set(&|s| {
                        s.backend = Some("avahi");
                        s.host_name = Some(host.clone());
                    });
                    Some(Backend::Avahi(a))
                }
                Err(e) => {
                    log::info!("link dnssd: Avahi unavailable ({e}); answering mDNS ourselves");
                    match Mdns::new(&ad.hub_id) {
                        Ok(m) => {
                            let host = m.host.trim_end_matches('.').to_string();
                            set(&|s| {
                                s.backend = Some("mdns-sd");
                                s.host_name = Some(host.clone());
                            });
                            Some(Backend::Mdns(m))
                        }
                        Err(e) => {
                            set(&|s| s.error = Some(format!("Could not advertise on the network: {e}")));
                            None
                        }
                    }
                }
            };
        }
        let result = match &mut backend {
            Some(Backend::Avahi(a)) => a.publish(&ad).await,
            Some(Backend::Mdns(m)) => m.publish(&ad),
            None => continue,
        };
        match result {
            Ok(name) => set(&|s| {
                s.registered_name = Some(name.clone());
                s.error = None;
            }),
            Err(e) => {
                log::warn!("link dnssd: {e}");
                set(&|s| s.error = Some(e.clone()));
            }
        }
    }
    withdraw(backend.take()).await;
}

async fn withdraw(backend: Option<Backend>) {
    match backend {
        Some(Backend::Avahi(a)) => a.withdraw().await,
        Some(Backend::Mdns(m)) => m.withdraw(),
        None => {}
    }
}

// ═══════════════════════════════════════════════════════════════════
// Avahi (org.freedesktop.Avahi over the system bus)
// ═══════════════════════════════════════════════════════════════════

const AVAHI: &str = "org.freedesktop.Avahi";
const AVAHI_SERVER: &str = "org.freedesktop.Avahi.Server";
const AVAHI_GROUP: &str = "org.freedesktop.Avahi.EntryGroup";
/// AVAHI_IF_UNSPEC / AVAHI_PROTO_UNSPEC: every interface, IPv4 and IPv6.
const UNSPEC: i32 = -1;
const SERVER_RUNNING: i32 = 2;
const GROUP_COLLISION: i32 = 3;

struct Avahi {
    conn: zbus::Connection,
    host: String,
    group: Option<zbus::zvariant::OwnedObjectPath>,
    signals: Option<zbus::MessageStream>,
    current: Option<Advertisement>,
    registered_name: String,
}

fn zerr(e: zbus::Error) -> String {
    e.to_string()
}

impl Avahi {
    async fn connect() -> Result<Avahi, String> {
        let conn = tokio::time::timeout(Duration::from_secs(3), zbus::Connection::system())
            .await
            .map_err(|_| "no answer from the system bus".to_string())?
            .map_err(zerr)?;
        let state: i32 = Self::server_call(&conn, "GetState", &()).await?;
        if state != SERVER_RUNNING {
            return Err(format!("the Avahi daemon is not running (state {state})"));
        }
        let host: String = Self::server_call(&conn, "GetHostNameFqdn", &()).await?;
        Ok(Avahi { conn, host, group: None, signals: None, current: None, registered_name: String::new() })
    }

    async fn server_call<B, R>(conn: &zbus::Connection, method: &str, body: &B) -> Result<R, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
    {
        let reply = tokio::time::timeout(Duration::from_secs(5), conn.call_method(Some(AVAHI), "/", Some(AVAHI_SERVER), method, body))
            .await
            .map_err(|_| format!("Avahi {method} timed out"))?
            .map_err(zerr)?;
        reply.body().deserialize::<R>().map_err(zerr)
    }

    async fn group_call<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let Some(path) = &self.group else { return Err("no entry group".into()) };
        tokio::time::timeout(Duration::from_secs(5), self.conn.call_method(Some(AVAHI), path.as_str(), Some(AVAHI_GROUP), method, body))
            .await
            .map_err(|_| format!("Avahi {method} timed out"))?
            .map_err(zerr)?;
        Ok(())
    }

    async fn ensure_group(&mut self) -> Result<(), String> {
        if self.group.is_some() {
            return Ok(());
        }
        let path: zbus::zvariant::OwnedObjectPath = Self::server_call(&self.conn, "EntryGroupNew", &()).await?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(AVAHI_GROUP)
            .map_err(zerr)?
            .member("StateChanged")
            .map_err(zerr)?
            .path(path.clone())
            .map_err(zerr)?
            .build();
        self.signals = zbus::MessageStream::for_match_rule(rule, &self.conn, Some(16)).await.ok();
        self.group = Some(path);
        Ok(())
    }

    async fn add_and_commit(&mut self, ad: &Advertisement, name: &str) -> Result<(), String> {
        let txt = ad.txt_strings();
        self.group_call("AddService", &(UNSPEC, UNSPEC, 0u32, name, SERVICE_TYPE, "", "", ad.port, txt)).await?;
        self.group_call("Commit", &()).await
    }

    /// Adds the service under `name`, or under Avahi's alternative ("Studio
    /// #2") while the name is taken on this host; returns the name used.
    async fn add_with_alternatives(&mut self, ad: &Advertisement, name: &str) -> Result<String, String> {
        let mut name = name.to_string();
        for _ in 0..16 {
            match self.add_and_commit(ad, &name).await {
                Ok(()) => return Ok(name),
                Err(e) if e.contains("Collision") => {
                    let _ = self.group_call("Reset", &()).await;
                    let next: String = Self::server_call(&self.conn, "GetAlternativeServiceName", &(name.as_str(),)).await?;
                    log::info!("link dnssd: \"{name}\" is taken on this host; trying \"{next}\"");
                    name = next;
                }
                Err(e) => return Err(e),
            }
        }
        Err(format!("no free service name near \"{name}\""))
    }

    /// Registers, re-registers or updates; returns the registered name.
    async fn publish(&mut self, ad: &Advertisement) -> Result<String, String> {
        self.ensure_group().await?;
        let same_service = self.current.as_ref().is_some_and(|c| c.name == ad.name && c.port == ad.port);
        if same_service {
            if self.current.as_ref().is_some_and(|c| c.txt() == ad.txt()) {
                return Ok(self.registered_name.clone());
            }
            let txt = ad.txt_strings();
            self.group_call("UpdateServiceTxt", &(UNSPEC, UNSPEC, 0u32, self.registered_name.as_str(), SERVICE_TYPE, "", txt))
                .await?;
        } else {
            if self.current.is_some() {
                self.group_call("Reset", &()).await?;
            }
            self.registered_name = self.add_with_alternatives(ad, &ad.name).await?;
        }
        self.current = Some(ad.clone());
        log::info!("link dnssd: advertising \"{}\" on port {} via Avahi", self.registered_name, ad.port);
        Ok(self.registered_name.clone())
    }

    /// Waits for the entry group to report a name collision.
    async fn next_collision(&mut self) {
        loop {
            let Some(stream) = &mut self.signals else { return std::future::pending().await };
            match stream.next().await {
                Some(Ok(msg)) => {
                    if let Ok((state, _err)) = msg.body().deserialize::<(i32, String)>() {
                        if state == GROUP_COLLISION {
                            return;
                        }
                    }
                }
                _ => {
                    self.signals = None;
                }
            }
        }
    }

    async fn rename_after_collision(&mut self) -> Result<String, String> {
        let Some(ad) = self.current.clone() else { return Err("nothing registered".into()) };
        let name: String = Self::server_call(&self.conn, "GetAlternativeServiceName", &(self.registered_name.as_str(),)).await?;
        log::info!("link dnssd: \"{}\" is taken on the network; advertising as \"{name}\"", self.registered_name);
        self.group_call("Reset", &()).await?;
        self.registered_name = self.add_with_alternatives(&ad, &name).await?;
        Ok(self.registered_name.clone())
    }

    async fn withdraw(self) {
        if self.group.is_some() {
            let _ = self.group_call("Free", &()).await;
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// mdns-sd (no Avahi)
// ═══════════════════════════════════════════════════════════════════

struct Mdns {
    daemon: mdns_sd::ServiceDaemon,
    host: String,
    fullname: Option<String>,
    current: Option<Advertisement>,
}

impl Mdns {
    fn new(hub_id: &str) -> Result<Mdns, String> {
        let daemon = mdns_sd::ServiceDaemon::new().map_err(|e| e.to_string())?;
        let short: String = hub_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
        Ok(Mdns { daemon, host: format!("dspi-{short}.local."), fullname: None, current: None })
    }

    fn publish(&mut self, ad: &Advertisement) -> Result<String, String> {
        if self.current.as_ref() == Some(ad) {
            return Ok(ad.name.clone());
        }
        // Registering the same instance again replaces its records (a TXT
        // update); only a new name or port withdraws the old one first.
        let same = self.current.as_ref().is_some_and(|c| c.name == ad.name && c.port == ad.port);
        if let Some(old) = self.fullname.take().filter(|_| !same) {
            if let Ok(rx) = self.daemon.unregister(&old) {
                let _ = rx.recv_timeout(Duration::from_secs(1));
            }
        }
        let props: Vec<(String, String)> = ad.txt();
        let info = mdns_sd::ServiceInfo::new(&format!("{SERVICE_TYPE}.local."), &ad.name, &self.host, (), ad.port, &props[..])
            .map_err(|e| e.to_string())?
            .enable_addr_auto();
        self.fullname = Some(info.get_fullname().to_string());
        self.daemon.register(info).map_err(|e| e.to_string())?;
        self.current = Some(ad.clone());
        log::info!("link dnssd: advertising \"{}\" on port {} via mdns-sd as {}", ad.name, ad.port, self.host);
        Ok(ad.name.clone())
    }

    fn withdraw(self) {
        if let Some(name) = &self.fullname {
            if let Ok(rx) = self.daemon.unregister(name) {
                let _ = rx.recv_timeout(Duration::from_secs(1));
            }
        }
        if let Ok(rx) = self.daemon.shutdown() {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn txt_map(ad: &Advertisement) -> HashMap<String, String> {
        ad.txt().into_iter().collect()
    }

    fn ad(serials: Vec<String>) -> Advertisement {
        Advertisement { name: "Studio".into(), port: 11915, hub_id: "abc-123".into(), auth: AuthMode::Pin, serials, web: false }
    }

    #[test]
    fn required_keys_present() {
        let txt = ad(vec!["AAAA".into(), "BBBB".into()]).txt_strings();
        let entries: Vec<String> = txt.iter().map(|e| String::from_utf8(e.clone()).unwrap()).collect();
        assert_eq!(entries, ["v=1", "hid=abc-123", "kind=console", "auth=pin", "n=2", "d=AAAA,BBBB"]);
    }

    #[test]
    fn serials_dropped_when_too_long() {
        let many: Vec<String> = (0..40).map(|i| format!("SERIAL{i:010}")).collect();
        let m = txt_map(&ad(many));
        assert!(!m.contains_key("d"), "an oversize serial list is omitted, not truncated");
        assert_eq!(m["n"], "40", "the count is still advertised");
        // Under 400 bytes but over one TXT string: also omitted.
        let long: Vec<String> = (0..16).map(|i| format!("{i:016X}")).collect();
        assert!(!txt_map(&ad(long)).contains_key("d"));
    }

    #[test]
    fn optional_flags() {
        let mut a = ad(vec![]);
        a.web = true;
        a.auth = AuthMode::None;
        let m = txt_map(&a);
        assert_eq!(m["web"], "1");
        assert_eq!(m["auth"], "none");
        assert!(!m.contains_key("d"), "no serials, no d key");
        assert!(!m.contains_key("tls"));
    }

    /// The fallback responder on the real network: run with `--ignored`
    /// and browse (`avahi-browse -rt _dspi._tcp`) within 8 s.
    #[test]
    #[ignore]
    fn mdns_sd_backend_announces() {
        let mut m = Mdns::new("0f1e2d3c-aaaa-bbbb-cccc-000000000000").unwrap();
        let mut a = ad(vec!["AAAA".into()]);
        a.name = "mdns-sd Fallback Test".into();
        assert_eq!(m.publish(&a).unwrap(), a.name);
        std::thread::sleep(Duration::from_secs(4));
        a.auth = AuthMode::None;
        m.publish(&a).unwrap();
        std::thread::sleep(Duration::from_secs(4));
        m.withdraw();
    }

    #[test]
    fn the_service_type_and_port_are_the_specs() {
        assert_eq!(SERVICE_TYPE, "_dspi._tcp");
        assert_eq!(super::super::server::DEFAULT_PORT, 11915); // 0x2E8B
    }
}
