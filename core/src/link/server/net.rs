//! Who may connect (the peer gate, spec 6.4) and which pages may open a
//! session (the `Origin` gate, spec 4). Ports of the macOS `LinkServer`'s
//! `isLocalPeer` / `isOnLink` / `isAllowedOrigin` / `isOwnHost`, with the
//! Windows identities (the bare host name besides `<host>.local`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// One interface address and its netmask: a subnet this machine is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subnet {
    pub address: IpAddr,
    pub mask: IpAddr,
    /// The interface is a loopback one.
    pub loopback: bool,
}

/// An IPv4-mapped IPv6 address as plain IPv4.
pub fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// Loopback, RFC 1918, IPv4 link-local, CGNAT (100.64/10, where Tailscale
/// peers arrive), IPv6 loopback, link-local (fe80::/10) and ULA (fc00::/7);
/// an IPv4-mapped address is judged on its IPv4 part.
pub fn is_local_ip(ip: IpAddr) -> bool {
    match normalize(ip) {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 127
                || a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 169 && b == 254)
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6 == Ipv6Addr::LOCALHOST || (s[0] & 0xFFC0) == 0xFE80 || (s[0] & 0xFE00) == 0xFC00
        }
    }
}

fn bytes(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v) => v.octets().to_vec(),
        IpAddr::V6(v) => v.octets().to_vec(),
    }
}

/// Whether the peer shares a subnet with one of this machine's interfaces:
/// a home network with ISP IPv6 hands every machine a public address. An
/// all-zero mask (a default route) matches nothing.
pub fn is_on_link(ip: IpAddr, subnets: &[Subnet]) -> bool {
    let peer = bytes(normalize(ip));
    subnets.iter().any(|net| {
        let a = bytes(normalize(net.address));
        let m = bytes(net.mask);
        a.len() == peer.len()
            && m.len() == peer.len()
            && m.iter().any(|&b| b != 0)
            && peer.iter().zip(&a).zip(&m).all(|((p, a), m)| p & m == a & m)
    })
}

/// The peer gate: the hub is LAN-only (spec 6.4).
pub fn is_local_peer(ip: IpAddr) -> bool {
    is_local_ip(ip) || is_on_link(ip, &local_subnets())
}

fn sockaddr_ip(sa: *const libc::sockaddr) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: getifaddrs hands out valid sockaddrs of the family they say.
    unsafe {
        match (*sa).sa_family as i32 {
            libc::AF_INET => {
                let sin = &*(sa as *const libc::sockaddr_in);
                Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))))
            }
            libc::AF_INET6 => {
                let sin6 = &*(sa as *const libc::sockaddr_in6);
                Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
            }
            _ => None,
        }
    }
}

/// The subnets of every interface that is up, read fresh each time so a
/// DHCP or router-advertisement change is picked up.
pub fn local_subnets() -> Vec<Subnet> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: standard getifaddrs/freeifaddrs pairing; the list is only read
    // before it is freed.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_flags & libc::IFF_UP as u32 == 0 {
                continue;
            }
            let (Some(address), Some(mask)) = (sockaddr_ip(ifa.ifa_addr), sockaddr_ip(ifa.ifa_netmask)) else {
                continue;
            };
            out.push(Subnet { address, mask, loopback: ifa.ifa_flags & libc::IFF_LOOPBACK as u32 != 0 });
        }
        libc::freeifaddrs(head);
    }
    out
}

/// This machine's host name (no domain).
pub fn host_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; the result is NUL-terminated
    // on success.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// The address a client on this network would type: the first private,
/// non-loopback IPv4 address of an interface that is up (macOS LinkService).
pub fn primary_ipv4() -> Option<Ipv4Addr> {
    local_subnets().into_iter().find_map(|s| match s.address {
        IpAddr::V4(v4) if !s.loopback && !v4.is_loopback() && is_local_ip(IpAddr::V4(v4)) && !v4.is_link_local() => Some(v4),
        _ => None,
    })
}

/// Whether `host` (lowercased, no brackets, no trailing dot) names this
/// machine: `localhost`, its host name bare or with `.local`, one of
/// `extra_names` (the name the advertiser registered), or an address of one
/// of its interfaces, loopback included.
pub fn is_own_host(host: &str, extra_names: &[String]) -> bool {
    if host == "localhost" {
        return true;
    }
    let name = host_name().to_ascii_lowercase();
    if !name.is_empty() {
        let short = name.split('.').next().unwrap_or(&name);
        if host == name || host == short || host == format!("{short}.local") {
            return true;
        }
    }
    if extra_names.iter().any(|n| n.trim_end_matches('.').eq_ignore_ascii_case(host)) {
        return true;
    }
    let Some(ip) = parse_host_ip(host) else { return false };
    let ip = normalize(ip);
    ip.is_loopback() || local_subnets().iter().any(|s| normalize(s.address) == ip)
}

/// An address host, zone id dropped.
fn parse_host_ip(host: &str) -> Option<IpAddr> {
    let bare = host.split('%').next().unwrap_or(host);
    bare.parse::<IpAddr>().ok()
}

/// Spec 4: a browser sends `Origin` with every upgrade and a native app
/// sends none. An upgrade is allowed with no `Origin`, or with one naming
/// this hub on the hub's port, which is where its web UI is served from.
/// Anything else, including `null` and a list, is refused. Never compared
/// with the request's `Host`, which a hostile page controls through DNS
/// rebinding.
pub fn is_allowed_origin(origin: Option<&str>, hub_port: u16, is_own_host: impl Fn(&str) -> bool) -> bool {
    let Some(origin) = origin else { return true };
    let origin = origin.trim();
    let Some((scheme, rest)) = origin.split_once("://") else { return false };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    // An origin has no path, but tolerate a bare "/".
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains(['/', '?', '#', '@', ',', ' ']) {
        return false;
    }
    let (host, port) = if let Some(after) = authority.strip_prefix('[') {
        let Some((h, tail)) = after.split_once(']') else { return false };
        let port = match tail {
            "" => None,
            t => match t.strip_prefix(':') {
                Some(p) => Some(p),
                None => return false,
            },
        };
        (h.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h.to_string(), Some(p)),
            Some(_) => return false,
            None => (authority.to_string(), None),
        }
    };
    let port = match port {
        None => {
            if scheme == "https" {
                443
            } else {
                80
            }
        }
        Some(p) => match p.parse::<u16>() {
            Ok(p) => p,
            _ => return false,
        },
    };
    if port != hub_port {
        return false;
    }
    let mut host = host.to_ascii_lowercase();
    if host.ends_with('.') {
        host.pop();
    }
    if host.is_empty() {
        return false;
    }
    is_own_host(&host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn peer_gate_accepts_lan_and_rejects_public_addresses() {
        for a in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.5", "169.254.3.4", "100.64.0.1", "100.127.255.255", "::1", "fe80::1", "febf::1", "fd12::1", "fc00::1", "::ffff:192.168.1.5"] {
            assert!(is_local_ip(ip(a)), "{a}");
        }
        for a in ["8.8.8.8", "172.32.0.1", "172.15.0.1", "100.128.0.1", "100.63.0.1", "192.169.0.1", "2001:db8::1", "fec0::1", "::ffff:8.8.8.8"] {
            assert!(!is_local_ip(ip(a)), "{a}");
        }
    }

    #[test]
    fn peer_gate_accepts_on_link_public_addresses() {
        let subnets = [
            Subnet { address: ip("2a01:4f8::10"), mask: ip("ffff:ffff:ffff:ffff::"), loopback: false },
            Subnet { address: ip("0.0.0.0"), mask: ip("0.0.0.0"), loopback: false },
            Subnet { address: ip("81.2.3.4"), mask: ip("255.255.255.0"), loopback: false },
        ];
        assert!(is_on_link(ip("2a01:4f8::99"), &subnets));
        assert!(!is_on_link(ip("2a01:4f9::99"), &subnets));
        assert!(is_on_link(ip("81.2.3.200"), &subnets));
        assert!(is_on_link(ip("::ffff:81.2.3.200"), &subnets), "IPv4-mapped compares as IPv4");
        assert!(!is_on_link(ip("8.8.8.8"), &subnets), "a default route matches nothing");
    }

    #[test]
    fn local_subnets_include_loopback() {
        let subnets = local_subnets();
        assert!(subnets.iter().any(|s| s.address == ip("127.0.0.1")));
    }

    #[test]
    fn origin_gate_allows_only_the_hub_itself() {
        let own = |h: &str| h == "studio.local" || h == "192.168.1.10" || h == "fe80::1" || h == "localhost";
        assert!(is_allowed_origin(None, 11915, own), "a native app sends none");
        assert!(is_allowed_origin(Some("http://studio.local:11915"), 11915, own));
        assert!(is_allowed_origin(Some("http://STUDIO.local.:11915"), 11915, own));
        assert!(is_allowed_origin(Some("http://192.168.1.10:11915"), 11915, own));
        assert!(is_allowed_origin(Some("http://[fe80::1]:11915"), 11915, own));
        assert!(is_allowed_origin(Some("http://localhost:80"), 80, own), "default port");
        assert!(!is_allowed_origin(Some("http://studio.local:8080"), 11915, own), "another port");
        assert!(!is_allowed_origin(Some("http://studio.local"), 11915, own), "port 80 is not the hub's");
        assert!(!is_allowed_origin(Some("http://evil.example:11915"), 11915, own));
        assert!(!is_allowed_origin(Some("null"), 11915, own));
        assert!(!is_allowed_origin(Some("http://studio.local:11915, http://evil.example"), 11915, own), "a list");
        assert!(!is_allowed_origin(Some("file:///x"), 11915, own));
        assert!(!is_allowed_origin(Some("ws://studio.local:11915"), 11915, own));
        assert!(!is_allowed_origin(Some("http://user@studio.local:11915"), 11915, own));
        assert!(!is_allowed_origin(Some("http://studio.local:notaport"), 11915, own));
    }

    #[test]
    fn own_host_knows_loopback_and_not_others() {
        assert!(is_own_host("localhost", &[]));
        assert!(is_own_host("127.0.0.1", &[]));
        assert!(is_own_host("::1", &[]));
        assert!(is_own_host("::ffff:127.0.0.1", &[]));
        assert!(!is_own_host("8.8.8.8", &[]));
        assert!(!is_own_host("example.com", &[]));
        assert!(is_own_host("dspi-1234.local", &["dspi-1234.local.".into()]));
        let name = host_name().to_ascii_lowercase();
        if !name.is_empty() {
            let short = name.split('.').next().unwrap().to_string();
            assert!(is_own_host(&format!("{short}.local"), &[]));
        }
    }
}
