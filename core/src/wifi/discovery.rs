//! Finding Wi-Fi devices (macOS `WiFiDiscovery.swift`, Windows
//! `WifiDiscovery.cs`).
//!
//! - **DISCOVER rounds** every 5 s, listening 1 s (every second, listening
//!   0.8 s, while the Console has no device): to 255.255.255.255, to
//!   every interface's directed broadcast (from `getifaddrs`, skipping
//!   interfaces that are down, loopback, point-to-point (VPN tunnels), with
//!   no mask, or /31 and /32), then unicast to every known host (a firewall
//!   that drops broadcast replies still lets these through). The first reply
//!   per host wins, and is listed as it arrives.
//! - **mDNS** `_dspi._udp.local.` through `mdns-sd`, when the firmware
//!   advertises; optional and injectable, so tests never open multicast. A
//!   new advert is often a board that just booted: it is asked at once.
//! - **Sightings** expire after 3 missed rounds and at least 10 s, or 30 s, and merge by serial,
//!   else MAC, else host; the freshest wins field by field.
//!
//! Addresses are IPv4 literals from the replies themselves: nothing here
//! resolves a name.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::wire::{self, Advert, AdvertSource};

/// One broadcast destination from an interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub addr: Ipv4Addr,
    pub broadcast: Ipv4Addr,
}

/// The directed broadcast of `addr`/`mask`, unless it is no use for DISCOVER.
pub fn directed_broadcast(addr: Ipv4Addr, mask: Ipv4Addr, flags: u32) -> Option<Ipv4Addr> {
    let up = flags & libc::IFF_UP as u32 != 0;
    let loopback = flags & libc::IFF_LOOPBACK as u32 != 0;
    let p2p = flags & libc::IFF_POINTOPOINT as u32 != 0;
    let m = u32::from(mask);
    if !up || loopback || p2p || m == 0 || m.count_ones() >= 31 || addr.is_loopback() {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(addr) | !m))
}

/// Every interface's directed broadcast.
pub fn interfaces() -> Vec<Interface> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut p = head;
    while !p.is_null() {
        // SAFETY: walking the list getifaddrs returned.
        let ifa = unsafe { &*p };
        p = ifa.ifa_next;
        if ifa.ifa_addr.is_null() || ifa.ifa_netmask.is_null() {
            continue;
        }
        // SAFETY: the family says which sockaddr it is.
        unsafe {
            if (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let m = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
            let addr = Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr));
            let mask = Ipv4Addr::from(u32::from_be(m.sin_addr.s_addr));
            if let Some(b) = directed_broadcast(addr, mask, ifa.ifa_flags) {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                out.push(Interface { name, addr, broadcast: b });
            }
        }
    }
    // SAFETY: the list from getifaddrs.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// Where a round sends DISCOVER.
#[derive(Debug, Clone, Default)]
pub struct Destinations {
    /// 255.255.255.255 and the directed broadcasts.
    pub broadcast: bool,
    /// Known hosts (records' last addresses), with their ports.
    pub hosts: Vec<SocketAddrV4>,
    /// The control port for broadcasts.
    pub port: u16,
}

/// One DISCOVER round: send, listen `listen`, first reply per host wins.
pub fn discover_round(dest: &Destinations, listen: Duration) -> Vec<Advert> {
    discover_round_until(dest, listen, &AtomicBool::new(false), &mut |_| {})
}

/// [`discover_round`] that ends early (within ~100 ms) once `stop` is set,
/// telling `on_reply` of each device as it answers.
pub fn discover_round_until(dest: &Destinations, listen: Duration, stop: &AtomicBool, on_reply: &mut dyn FnMut(&Advert)) -> Vec<Advert> {
    let only_loopback = !dest.broadcast && dest.hosts.iter().all(|h| h.ip().is_loopback());
    let bind = if only_loopback { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(bind, 0)) else { return Vec::new() };
    let _ = sock.set_broadcast(dest.broadcast);
    let seq = super::clock::random_u16();
    let req = wire::discover_request(seq);
    let port = if dest.port == 0 { wire::DEFAULT_PORT } else { dest.port };
    let mut targets: Vec<SocketAddrV4> = Vec::new();
    if dest.broadcast {
        targets.push(SocketAddrV4::new(Ipv4Addr::BROADCAST, port));
        for i in interfaces() {
            targets.push(SocketAddrV4::new(i.broadcast, port));
        }
    }
    targets.extend(dest.hosts.iter().copied());
    let mut seen = HashSet::new();
    targets.retain(|t| seen.insert(*t));
    for t in &targets {
        let _ = sock.send_to(&req, t);
    }
    let end = Instant::now() + listen;
    let mut hosts = HashSet::new();
    let mut out = Vec::new();
    let mut buf = [0u8; wire::MAX_DATAGRAM];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || stop.load(Ordering::SeqCst) {
            break;
        }
        let _ = sock.set_read_timeout(Some(left.clamp(Duration::from_millis(1), Duration::from_millis(100))));
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) => {
                let host = from.ip().to_string();
                if !hosts.insert(host.clone()) {
                    continue;
                }
                if let Some(a) = wire::parse_discover_reply(&buf[..n], &host) {
                    on_reply(&a);
                    out.push(a);
                } else {
                    hosts.remove(&host);
                }
            }
            Ok(_) => {}
            // A slice of the wait ran out; the loop checks the time and stop.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => {}
        }
    }
    out
}

// ═══════════════════════════════════════════════════════════════════
// Sightings
// ═══════════════════════════════════════════════════════════════════

/// The merge key: serial, else MAC, else host.
pub fn key_of(a: &Advert) -> String {
    if let Some(s) = &a.serial {
        format!("sn:{}", s.to_ascii_uppercase())
    } else if let Some(m) = &a.mac {
        format!("mac:{}", m.to_ascii_lowercase())
    } else {
        format!("host:{}", a.host)
    }
}

#[derive(Debug, Clone)]
struct Sighting {
    advert: Advert,
    at: Duration,
    round: u64,
}

/// A device as discovery sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub advert: Advert,
    pub via_discover: bool,
    pub via_dns_sd: bool,
}

impl Found {
    pub fn to_json(&self) -> Value {
        let a = &self.advert;
        let holder = a.control.as_ref().and_then(|c| c.holder.as_ref());
        json!({
            "id": self.id,
            "serial": a.serial,
            "mac": a.mac,
            "host": a.host,
            "port": a.port,
            "name": a.name,
            "platform": a.platform,
            "firmware": a.firmware.map(|f| f.to_string()),
            "token_provisioned": a.token_provisioned,
            "open_mode": a.control.as_ref().map(|c| c.open_mode),
            "holder": holder.map(|h| h.name.clone()),
            "holder_anonymous": holder.map(|h| h.is_anonymous()),
            "via_discover": self.via_discover,
            "via_dns_sd": self.via_dns_sd,
        })
    }
}

/// Sightings from DISCOVER and DNS-SD, merged.
#[derive(Default)]
pub struct Sightings {
    by_source: HashMap<(String, bool), Sighting>,
    round: u64,
}

pub(crate) const EXPIRE_ROUNDS: u64 = 3;
pub(crate) const EXPIRE_AFTER: Duration = Duration::from_secs(30);
/// Missed rounds count only from this age, so quick rounds do not drop a
/// device sooner than slow ones.
pub(crate) const MISSED_AFTER: Duration = Duration::from_secs(10);
/// The pace while the Console has no device.
pub(crate) const FAST_ROUND_EVERY: Duration = Duration::from_secs(1);

impl Sightings {
    /// A DISCOVER round finished.
    pub fn round(&mut self, now: Duration, adverts: Vec<Advert>) {
        self.round += 1;
        for a in adverts {
            self.add(now, a);
        }
        self.expire(now);
    }

    pub fn add(&mut self, now: Duration, a: Advert) {
        let dns = a.source == AdvertSource::DnsSd;
        let k = (key_of(&a), dns);
        // A DNS-SD sighting with no serial yet merges by host with a DISCOVER one.
        self.by_source.insert(k, Sighting { advert: a, at: now, round: self.round });
    }

    /// True when the advert is new or says something else than before.
    pub fn add_dns_sd(&mut self, now: Duration, a: Advert) -> bool {
        let news = self.by_source.get(&(key_of(&a), true)).is_none_or(|s| s.advert != a);
        self.add(now, a);
        news
    }

    pub fn remove_dns_sd(&mut self, instance: &str) {
        self.by_source.retain(|(_, dns), s| !(*dns && s.advert.instance.as_deref() == Some(instance)));
    }

    pub fn expire(&mut self, now: Duration) {
        let round = self.round;
        self.by_source.retain(|(_, dns), s| {
            let age = now.saturating_sub(s.at);
            let old = age > EXPIRE_AFTER;
            // DISCOVER sightings also go after three rounds without a reply.
            let missed = !*dns && round.saturating_sub(s.round) >= EXPIRE_ROUNDS && age >= MISSED_AFTER;
            !(old || missed)
        });
    }

    /// Merged: by serial, else MAC, else host; fields from the freshest sighting first.
    pub fn devices(&self) -> Vec<Found> {
        let mut all: Vec<&Sighting> = self.by_source.values().collect();
        all.sort_by(|a, b| b.at.cmp(&a.at));
        let mut out: Vec<Found> = Vec::new();
        for s in all {
            let a = &s.advert;
            let dns = a.source == AdvertSource::DnsSd;
            let pos = out.iter().position(|f| {
                let b = &f.advert;
                match (&a.serial, &b.serial) {
                    (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                    _ => match (&a.mac, &b.mac) {
                        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                        _ => a.host == b.host && a.port == b.port,
                    },
                }
            });
            match pos {
                Some(i) => {
                    let f = &mut out[i];
                    let b = &mut f.advert;
                    b.serial = b.serial.take().or(a.serial.clone());
                    b.mac = b.mac.take().or(a.mac.clone());
                    b.platform = b.platform.or(a.platform);
                    b.firmware = b.firmware.or(a.firmware);
                    b.vendor_major = b.vendor_major.or(a.vendor_major);
                    b.wire_version = b.wire_version.or(a.wire_version);
                    b.name = b.name.take().or(a.name.clone());
                    b.token_provisioned = b.token_provisioned.or(a.token_provisioned);
                    b.instance = b.instance.take().or(a.instance.clone());
                    b.control = b.control.take().or(a.control.clone());
                    f.via_discover |= !dns;
                    f.via_dns_sd |= dns;
                }
                None => out.push(Found { id: String::new(), advert: a.clone(), via_discover: !dns, via_dns_sd: dns }),
            }
        }
        for f in &mut out {
            f.id = key_of(&f.advert);
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }
}

// ═══════════════════════════════════════════════════════════════════
// mDNS
// ═══════════════════════════════════════════════════════════════════

/// A source of DNS-SD sightings (resolved, removed by instance).
pub trait DnsSdSource: Send {
    /// Start; call `found` / `lost` from any thread until stopped.
    fn start(&mut self, found: Box<dyn Fn(Advert) + Send + Sync>, lost: Box<dyn Fn(String) + Send + Sync>) -> Result<(), String>;
    fn stop(&mut self);
}

/// `_dspi._udp.local.` through the pure-Rust `mdns-sd` daemon (coexists with
/// avahi-daemon; works in the AppImage without it).
#[derive(Default)]
pub struct MdnsSd {
    daemon: Option<mdns_sd::ServiceDaemon>,
}

impl DnsSdSource for MdnsSd {
    fn start(&mut self, found: Box<dyn Fn(Advert) + Send + Sync>, lost: Box<dyn Fn(String) + Send + Sync>) -> Result<(), String> {
        let daemon = mdns_sd::ServiceDaemon::new().map_err(|e| e.to_string())?;
        let rx = daemon.browse(wire::DNS_SD_SERVICE).map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("wifi mdns".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    match ev {
                        mdns_sd::ServiceEvent::ServiceResolved(r) => {
                            let instance = mdns_sd::instance_name_unescaped(r.get_fullname());
                            let instance = instance.split("._dspi").next().unwrap_or(&instance).to_string();
                            let Some(ip) = r.get_addresses().iter().find_map(|a| match a {
                                mdns_sd::ScopedIp::V4(v4) => Some(*v4.addr()),
                                _ => None,
                            }) else {
                                continue;
                            };
                            let txt: Vec<(String, String)> =
                                r.get_properties().iter().map(|p| (p.key().to_string(), p.val_str().to_string())).collect();
                            if let Some(a) = wire::parse_dns_sd(&instance, &ip.to_string(), r.get_port(), &txt) {
                                found(a);
                            }
                        }
                        mdns_sd::ServiceEvent::ServiceRemoved(_, full) => {
                            let instance = mdns_sd::instance_name_unescaped(&full);
                            lost(instance.split("._dspi").next().unwrap_or(&instance).to_string());
                        }
                        mdns_sd::ServiceEvent::SearchStopped(_) => return,
                        _ => {}
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        self.daemon = Some(daemon);
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(d) = self.daemon.take() {
            let _ = d.stop_browse(wire::DNS_SD_SERVICE);
            let _ = d.shutdown();
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// The browser
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct DiscoveryTuning {
    pub round_every: Duration,
    pub listen: Duration,
    pub broadcast: bool,
}

impl Default for DiscoveryTuning {
    fn default() -> Self {
        DiscoveryTuning { round_every: Duration::from_secs(5), listen: Duration::from_secs(1), broadcast: true }
    }
}

/// Runs DISCOVER rounds (and mDNS) while started; `changed` is called after
/// every change of the merged list.
pub struct Discovery {
    sightings: Arc<Mutex<Sightings>>,
    known: Arc<Mutex<Vec<SocketAddrV4>>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    mdns: Mutex<Option<Box<dyn DnsSdSource>>>,
    origin: Instant,
    fast: AtomicBool,
    /// A round is wanted now.
    refresh: Arc<AtomicBool>,
    answered: Mutex<Option<Arc<dyn Fn(&Advert) + Send + Sync>>>,
}

impl Discovery {
    pub fn new() -> Arc<Discovery> {
        Arc::new(Discovery {
            sightings: Arc::default(),
            known: Arc::default(),
            stop: Arc::new(AtomicBool::new(true)),
            thread: Mutex::new(None),
            mdns: Mutex::new(None),
            origin: Instant::now(),
            fast: AtomicBool::new(false),
            refresh: Arc::default(),
            answered: Mutex::new(None),
        })
    }

    /// Told of every reply to DISCOVER as it arrives, on the discovery thread.
    pub fn on_answer(&self, f: Arc<dyn Fn(&Advert) + Send + Sync>) {
        *self.answered.lock().unwrap() = Some(f);
    }

    /// A round every second while the Console has no device, the normal pace
    /// otherwise.
    pub fn set_fast(&self, on: bool) {
        if self.fast.swap(on, Ordering::SeqCst) != on && on {
            self.refresh.store(true, Ordering::SeqCst);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_fast(&self) -> bool {
        self.fast.load(Ordering::SeqCst)
    }

    pub fn devices(&self) -> Vec<Found> {
        self.sightings.lock().unwrap().devices()
    }

    pub fn set_known_hosts(&self, hosts: Vec<SocketAddrV4>) {
        *self.known.lock().unwrap() = hosts;
    }

    fn every(&self, t: &DiscoveryTuning) -> Duration {
        if self.fast.load(Ordering::SeqCst) {
            t.round_every.min(FAST_ROUND_EVERY)
        } else {
            t.round_every
        }
    }

    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::SeqCst)
    }

    /// Start rounds (and `mdns` when given). Idempotent.
    pub fn start(self: &Arc<Self>, tuning: DiscoveryTuning, mdns: Option<Box<dyn DnsSdSource>>, changed: Arc<dyn Fn() + Send + Sync>) {
        if !self.stop.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Some(mut m) = mdns {
            let (s1, s2, o1) = (Arc::clone(&self.sightings), Arc::clone(&self.sightings), self.origin);
            let (c1, c2) = (Arc::clone(&changed), Arc::clone(&changed));
            let refresh = Arc::clone(&self.refresh);
            let r = m.start(
                Box::new(move |a| {
                    if s1.lock().unwrap().add_dns_sd(o1.elapsed(), a) {
                        refresh.store(true, Ordering::SeqCst);
                    }
                    c1();
                }),
                Box::new(move |inst| {
                    s2.lock().unwrap().remove_dns_sd(&inst);
                    c2();
                }),
            );
            match r {
                Ok(()) => *self.mdns.lock().unwrap() = Some(m),
                Err(e) => log::info!("[WIFI] mDNS browse not started: {e}"),
            }
        }
        let me = Arc::clone(self);
        let h = std::thread::Builder::new()
            .name("wifi discovery".into())
            .spawn(move || {
                while !me.stop.load(Ordering::SeqCst) {
                    me.refresh.store(false, Ordering::SeqCst);
                    let started = Instant::now();
                    let dest = Destinations { broadcast: tuning.broadcast, hosts: me.known.lock().unwrap().clone(), port: wire::DEFAULT_PORT };
                    if dest.broadcast || !dest.hosts.is_empty() {
                        let answered = me.answered.lock().unwrap().clone();
                        let mut arrived = |a: &Advert| {
                            let before = me.devices();
                            me.sightings.lock().unwrap().add(me.origin.elapsed(), a.clone());
                            if me.devices() != before {
                                changed();
                            }
                            if let Some(f) = &answered {
                                f(a);
                            }
                        };
                        let listen = tuning.listen.min(me.every(&tuning) * 4 / 5);
                        let found = discover_round_until(&dest, listen, &me.stop, &mut arrived);
                        if me.stop.load(Ordering::SeqCst) {
                            return;
                        }
                        let before = me.devices();
                        me.sightings.lock().unwrap().round(me.origin.elapsed(), found);
                        if me.devices() != before {
                            changed();
                        }
                    }
                    while started.elapsed() < me.every(&tuning) && !me.stop.load(Ordering::SeqCst) && !me.refresh.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            })
            .expect("spawn wifi discovery");
        *self.thread.lock().unwrap() = Some(h);
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(mut m) = self.mdns.lock().unwrap().take() {
            m.stop();
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }

    #[cfg(test)]
    pub(crate) fn forget_all(&self) {
        self.sightings.lock().unwrap().by_source.clear();
    }

    /// Test hook: a sighting as if heard now.
    pub fn inject(&self, a: Advert) {
        self.sightings.lock().unwrap().add(self.origin.elapsed(), a);
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advert(serial: Option<&str>, mac: Option<&str>, host: &str, src: AdvertSource, name: Option<&str>) -> Advert {
        Advert {
            source: src,
            serial: serial.map(String::from),
            mac: mac.map(String::from),
            host: host.into(),
            port: 43715,
            platform: None,
            firmware: None,
            vendor_major: None,
            wire_version: None,
            name: name.map(String::from),
            token_provisioned: None,
            instance: None,
            control: None,
        }
    }

    #[test]
    fn directed_broadcasts_skip_useless_interfaces() {
        let up = libc::IFF_UP as u32;
        let ip = Ipv4Addr::new(192, 168, 1, 20);
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 255, 0), up), Some(Ipv4Addr::new(192, 168, 1, 255)));
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 252, 0), up), Some(Ipv4Addr::new(192, 168, 3, 255)));
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 255, 0), 0), None, "down");
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 255, 0), up | libc::IFF_LOOPBACK as u32), None);
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 255, 0), up | libc::IFF_POINTOPOINT as u32), None, "VPN tunnel");
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 255, 254), up), None, "/31");
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(255, 255, 255, 255), up), None, "/32");
        assert_eq!(directed_broadcast(ip, Ipv4Addr::new(0, 0, 0, 0), up), None);
        // Whatever this machine has, none is loopback.
        assert!(interfaces().iter().all(|i| !i.addr.is_loopback()));
    }

    #[test]
    fn merge_by_serial_then_mac_then_host_and_freshest_wins() {
        let mut s = Sightings::default();
        s.add(Duration::from_secs(1), advert(Some("AAAA000000000001"), Some("28:cd:c1:00:00:01"), "10.0.0.2", AdvertSource::Discover, Some("Old")));
        let mut dns = advert(Some("AAAA000000000001"), None, "10.0.0.2", AdvertSource::DnsSd, None);
        dns.instance = Some("DSPi Kitchen".into());
        s.add(Duration::from_secs(2), dns);
        s.add(Duration::from_secs(3), advert(Some("AAAA000000000001"), Some("28:cd:c1:00:00:01"), "10.0.0.7", AdvertSource::Discover, Some("New")));
        s.add(Duration::from_secs(3), advert(None, Some("28:cd:c1:00:00:02"), "10.0.0.3", AdvertSource::Discover, None));
        s.add(Duration::from_secs(3), advert(None, None, "10.0.0.4", AdvertSource::Discover, None));
        let d = s.devices();
        assert_eq!(d.len(), 3);
        let k = d.iter().find(|f| f.id == "sn:AAAA000000000001").unwrap();
        assert_eq!(k.advert.host, "10.0.0.7");
        assert_eq!(k.advert.name.as_deref(), Some("New"));
        assert_eq!(k.advert.mac.as_deref(), Some("28:cd:c1:00:00:01"));
        assert_eq!(k.advert.instance.as_deref(), Some("DSPi Kitchen"), "filled from the older DNS-SD sighting");
        assert!(k.via_discover && k.via_dns_sd);
        assert!(d.iter().any(|f| f.id == "mac:28:cd:c1:00:00:02"));
        assert!(d.iter().any(|f| f.id == "host:10.0.0.4"));
    }

    #[test]
    fn sightings_expire_after_three_missed_rounds_or_thirty_seconds() {
        let mut s = Sightings::default();
        s.round(Duration::from_secs(0), vec![advert(Some("AAAA000000000001"), None, "10.0.0.2", AdvertSource::Discover, None)]);
        s.round(Duration::from_secs(5), vec![]);
        s.round(Duration::from_secs(10), vec![]);
        assert_eq!(s.devices().len(), 1);
        s.round(Duration::from_secs(15), vec![]);
        assert!(s.devices().is_empty());
        let mut dns = advert(Some("AAAA000000000002"), None, "10.0.0.3", AdvertSource::DnsSd, None);
        dns.instance = Some("x".into());
        s.add(Duration::from_secs(20), dns);
        for t in [25, 30, 35, 40, 45] {
            s.round(Duration::from_secs(t), vec![]);
        }
        assert_eq!(s.devices().len(), 1, "DNS-SD lives by time, not rounds");
        s.round(Duration::from_secs(51), vec![]);
        assert!(s.devices().is_empty());
    }

    #[cfg(not(dspi_no_fake_wire))]
    #[test]
    fn discover_on_loopback_finds_the_fake_devices() {
        use crate::wifi::fake::{FakeDevice, Model};
        let a = FakeDevice::start(Model::new("AAAA000000000001"), Some([1; 8]));
        let b = FakeDevice::start(Model::new("BBBB000000000002"), None);
        let dest = Destinations { broadcast: false, hosts: vec![a.addr(), b.addr(), a.addr()], port: 0 };
        let mut found = discover_round(&dest, Duration::from_millis(300));
        found.sort_by(|x, y| x.serial.cmp(&y.serial));
        // Both on 127.0.0.1: the first reply for the host wins.
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].host, "127.0.0.1");
        let dest = Destinations { broadcast: false, hosts: vec![b.addr()], port: 0 };
        let found = discover_round(&dest, Duration::from_millis(300));
        assert_eq!(found[0].serial.as_deref(), Some("BBBB000000000002"));
        assert_eq!(found[0].control.as_ref().map(|c| c.open_mode), Some(true));
    }

    #[cfg(not(dspi_no_fake_wire))]
    #[test]
    fn the_browser_runs_rounds_and_reports_changes() {
        use crate::wifi::fake::{FakeDevice, Model};
        let a = FakeDevice::start(Model::new("AAAA000000000001"), Some([1; 8]));
        let d = Discovery::new();
        d.set_known_hosts(vec![a.addr()]);
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = Arc::clone(&hits);
        d.start(
            DiscoveryTuning { round_every: Duration::from_millis(100), listen: Duration::from_millis(50), broadcast: false },
            None,
            Arc::new(move || {
                h.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let end = Instant::now() + Duration::from_secs(3);
        while d.devices().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        d.stop();
        assert_eq!(d.devices()[0].id, "sn:AAAA000000000001");
        assert!(hits.load(Ordering::SeqCst) >= 1);
    }

    struct FakeMdns(Vec<Advert>);
    impl DnsSdSource for FakeMdns {
        fn start(&mut self, found: Box<dyn Fn(Advert) + Send + Sync>, lost: Box<dyn Fn(String) + Send + Sync>) -> Result<(), String> {
            for a in self.0.drain(..) {
                found(a);
            }
            lost("gone".into());
            Ok(())
        }
        fn stop(&mut self) {}
    }

    #[test]
    fn mdns_sightings_join_the_list() {
        let d = Discovery::new();
        let a = wire::parse_dns_sd("DSPi Den", "10.1.1.5", 43715, &[("sn".into(), "CCCC000000000003".into()), ("fw".into(), "1.1.7".into())]).unwrap();
        d.start(
            DiscoveryTuning { round_every: Duration::from_millis(50), listen: Duration::from_millis(10), broadcast: false },
            Some(Box::new(FakeMdns(vec![a]))),
            Arc::new(|| {}),
        );
        d.stop();
        let f = d.devices();
        assert_eq!(f[0].id, "sn:CCCC000000000003");
        assert!(f[0].via_dns_sd);
    }

    /// Quick rounds do not drop a device before it is 10 s old.
    #[test]
    fn missed_rounds_count_from_ten_seconds() {
        let mut s = Sightings::default();
        s.round(Duration::ZERO, vec![advert(Some("AAAA000000000001"), None, "10.0.0.2", AdvertSource::Discover, None)]);
        for t in 1..10 {
            s.round(Duration::from_secs(t), vec![]);
        }
        assert_eq!(s.devices().len(), 1);
        s.round(Duration::from_secs(10), vec![]);
        assert!(s.devices().is_empty());
    }

    /// A reply is listed and told before the listen ends; the quick pace
    /// comes and goes with `set_fast`; a new advert starts a round at once.
    #[cfg(not(dspi_no_fake_wire))]
    #[test]
    fn replies_are_told_as_they_arrive_and_the_pace_changes() {
        use crate::wifi::fake::{FakeDevice, Model};
        let a = FakeDevice::start(Model::new("AAAA000000000001"), Some([1; 8]));
        let d = Discovery::new();
        d.set_known_hosts(vec![a.addr()]);
        let answers = Arc::new(Mutex::new(Vec::new()));
        let n = Arc::clone(&answers);
        d.on_answer(Arc::new(move |a| n.lock().unwrap().push((Instant::now(), a.serial.clone()))));
        let count = || answers.lock().unwrap().len();
        let until = |n: usize, by: Duration| {
            let end = Instant::now() + by;
            while count() < n && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            count() >= n
        };
        let started = Instant::now();
        d.start(DiscoveryTuning { round_every: Duration::from_secs(60), listen: Duration::from_millis(700), broadcast: false }, None, Arc::new(|| {}));
        assert!(until(1, Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_millis(600), "told before the listen ended");
        assert_eq!(d.devices().len(), 1, "and listed");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(count(), 1, "one round so far");
        d.set_fast(true);
        assert!(until(3, Duration::from_secs(4)), "a round each second");
        d.set_fast(false);
        std::thread::sleep(Duration::from_millis(1200));
        let settled = count();
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(count(), settled, "the normal pace again");
        d.stop();
    }

    #[test]
    fn a_new_or_changed_advert_is_news_once() {
        let mut s = Sightings::default();
        let mut a = advert(Some("AAAA000000000001"), None, "10.0.0.2", AdvertSource::DnsSd, None);
        assert!(s.add_dns_sd(Duration::from_secs(1), a.clone()));
        assert!(!s.add_dns_sd(Duration::from_secs(2), a.clone()));
        a.host = "10.0.0.9".into();
        assert!(s.add_dns_sd(Duration::from_secs(3), a));
    }

    /// m11: stopping never waits out a DISCOVER round's listen.
    #[test]
    fn stop_does_not_wait_out_a_round() {
        let d = Discovery::new();
        d.set_known_hosts(vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)]);
        d.start(DiscoveryTuning { round_every: Duration::from_secs(5), listen: Duration::from_secs(3), broadcast: false }, None, Arc::new(|| {}));
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        d.stop();
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
    }
}
