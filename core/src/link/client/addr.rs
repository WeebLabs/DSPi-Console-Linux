//! Hub addresses: what the user types (spec 3.3), what a WebSocket URL and
//! the info URL look like, and how to reach an IPv6 link-local address.
//!
//! Hosts are stored without brackets; an IPv6 literal keeps its zone
//! ("fe80::1%eth0"), since a link-local address is unroutable without it on
//! a machine with several interfaces. The zone never goes into a URL: the
//! socket is connected by `SocketAddrV6` with the scope id, and the
//! request's Host header names the bare address (C-link L5 risk).

use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};

use crate::link::server::DEFAULT_PORT;

/// The default WebSocket path (spec 3.1 `path`).
pub const DEFAULT_PATH: &str = "/dspi/v1";
/// The info document, whatever path the WebSocket uses (spec 3.2).
pub const INFO_PATH: &str = "/dspi/v1/info";

/// Where to dial a hub.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
    /// A name, an IPv4 literal, or an IPv6 literal without brackets, with
    /// its zone if it has one.
    pub host: String,
    pub port: u16,
    /// WebSocket path, starting with "/".
    pub path: String,
    pub tls: bool,
}

impl Endpoint {
    pub fn new(host: &str, port: u16) -> Endpoint {
        Endpoint { host: host.to_string(), port, path: DEFAULT_PATH.to_string(), tls: false }
    }

    pub fn is_ipv6_literal(&self) -> bool {
        self.host.contains(':')
    }

    /// The host as a URL writes it: an IPv6 literal bracketed, with its
    /// zone written "%25" (RFC 6874), as the macOS Console shows it.
    fn url_host(&self) -> String {
        if self.is_ipv6_literal() {
            format!("[{}]", self.host.replace('%', "%25"))
        } else {
            self.host.clone()
        }
    }

    /// The host for a request line or Host header: no zone (it means
    /// nothing to the other end).
    pub fn request_host(&self) -> String {
        let bare = self.host.split('%').next().unwrap_or_default();
        if self.is_ipv6_literal() {
            format!("[{bare}]")
        } else {
            bare.to_string()
        }
    }

    /// The WebSocket URL, for display and as the browser's identity of an
    /// address (`hub_seen`).
    pub fn ws_url(&self) -> String {
        format!("{}://{}:{}{}", if self.tls { "wss" } else { "ws" }, self.url_host(), self.port, self.path)
    }

    /// The URL the handshake request carries (zone dropped).
    pub fn ws_request_url(&self) -> String {
        format!("{}://{}:{}{}", if self.tls { "wss" } else { "ws" }, self.request_host(), self.port, self.path)
    }

    pub fn info_url(&self) -> String {
        format!("{}://{}:{}{}", if self.tls { "https" } else { "http" }, self.url_host(), self.port, INFO_PATH)
    }

    /// "host:port", bracketing an IPv6 literal.
    pub fn display_address(&self) -> String {
        if self.is_ipv6_literal() {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The socket address for a literal host, with the zone turned into a
    /// scope id; None for a name (resolve it) or an unknown zone.
    pub fn literal_socket_addr(&self) -> Option<SocketAddr> {
        let (addr, zone) = match self.host.split_once('%') {
            Some((a, z)) => (a, Some(z)),
            None => (self.host.as_str(), None),
        };
        match addr.parse::<IpAddr>().ok()? {
            IpAddr::V4(v4) => Some(SocketAddr::new(IpAddr::V4(v4), self.port)),
            IpAddr::V6(v6) => {
                let scope = match zone {
                    Some(z) => scope_id(z)?,
                    None => 0,
                };
                Some(SocketAddr::V6(SocketAddrV6::new(v6, self.port, 0, scope)))
            }
        }
    }
}

/// An interface name or a numeric zone as a scope id.
pub fn scope_id(zone: &str) -> Option<u32> {
    if let Ok(n) = zone.parse::<u32>() {
        return Some(n);
    }
    let name = std::ffi::CString::new(zone).ok()?;
    // SAFETY: a valid NUL-terminated string; the call only reads it.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    (index != 0).then_some(index)
}

/// An interface index as its name ("eth0"), for writing a zone.
pub fn interface_name(index: u32) -> Option<String> {
    let mut buf = [0 as libc::c_char; libc::IF_NAMESIZE];
    // SAFETY: the buffer is IF_NAMESIZE bytes, as the call requires.
    let p = unsafe { libc::if_indextoname(index, buf.as_mut_ptr()) };
    if p.is_null() {
        return None;
    }
    // SAFETY: on success the buffer holds a NUL-terminated name.
    let name = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    name.to_str().ok().map(str::to_string)
}

/// An address as `Endpoint.host` stores it: IPv4 plain, IPv6 with its zone
/// when link-local (from `interface` if the text has none).
pub fn host_text(addr: &str, interface: Option<u32>) -> String {
    let Ok(ip) = addr.split('%').next().unwrap_or_default().parse::<IpAddr>() else { return addr.to_string() };
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if is_link_local(&v6) {
                if let Some((_, zone)) = addr.split_once('%') {
                    return format!("{v6}%{zone}");
                }
                if let Some(name) = interface.and_then(interface_name) {
                    return format!("{v6}%{name}");
                }
            }
            v6.to_string()
        }
    }
}

pub fn is_link_local(v6: &Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

/// Split "host", "host:port", "[v6]", "[v6]:port" or a bare IPv6 literal
/// into host and port (macOS `HubBrowser.parseAddress`). A bare literal has
/// several colons, so its last group is never taken for a port.
pub fn parse_address(text: &str) -> Option<(String, u16)> {
    let (host, port) = parse_address_parts(text)?;
    // Beyond macOS: what cannot be a host name or literal is refused here
    // rather than listed as a hub that never answers.
    if host.chars().any(|c| c.is_whitespace() || "/?#@\\[]".contains(c)) {
        return None;
    }
    Some((host, port))
}

fn parse_address_parts(text: &str) -> Option<(String, u16)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let tail = &rest[close + 1..];
        if host.is_empty() {
            return None;
        }
        if tail.is_empty() {
            return Some((host.to_string(), DEFAULT_PORT));
        }
        let port = tail.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((host.to_string(), port));
    }
    if trimmed.matches(':').count() > 1 {
        return Some((trimmed.to_string(), DEFAULT_PORT));
    }
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        let port = port.parse::<u16>().ok()?;
        if host.is_empty() {
            return None;
        }
        return Some((host.to_string(), port));
    }
    Some((trimmed.to_string(), DEFAULT_PORT))
}

#[cfg(test)]
mod tests {
    use super::*;

    // macOS HubAddressTests.

    #[test]
    fn parses_every_typed_form() {
        assert_eq!(parse_address("192.168.1.20"), Some(("192.168.1.20".into(), 11915)));
        assert_eq!(parse_address(" studio.local:12000 "), Some(("studio.local".into(), 12000)));
        assert_eq!(parse_address("[fe80::1%eth0]"), Some(("fe80::1%eth0".into(), 11915)));
        assert_eq!(parse_address("[fe80::1%eth0]:11916"), Some(("fe80::1%eth0".into(), 11916)));
        assert_eq!(parse_address("fe80::1:2"), Some(("fe80::1:2".into(), 11915)), "a bare literal's last group is no port");
        assert_eq!(parse_address(""), None);
        assert_eq!(parse_address("host:"), None);
        assert_eq!(parse_address("host:99999"), None);
        assert_eq!(parse_address("[]:1"), None);
        assert_eq!(parse_address("[::1]x"), None);
        assert_eq!(parse_address(":80"), None);
        assert_eq!(parse_address("not an address"), None, "no spaces in a host");
        assert_eq!(parse_address("ws://hub/dspi"), None);
    }

    #[test]
    fn urls_bracket_ipv6_and_escape_the_zone() {
        let mut e = Endpoint::new("fe80::1%eth0", 11915);
        assert_eq!(e.ws_url(), "ws://[fe80::1%25eth0]:11915/dspi/v1");
        assert_eq!(e.ws_request_url(), "ws://[fe80::1]:11915/dspi/v1");
        assert_eq!(e.info_url(), "http://[fe80::1%25eth0]:11915/dspi/v1/info");
        assert_eq!(e.display_address(), "[fe80::1%eth0]:11915");
        e.path = "/other".into();
        e.tls = true;
        assert_eq!(e.ws_url(), "wss://[fe80::1%25eth0]:11915/other");
        assert_eq!(e.info_url(), "https://[fe80::1%25eth0]:11915/dspi/v1/info", "info lives at its own path");
        let v4 = Endpoint::new("10.0.0.2", 80);
        assert_eq!(v4.ws_url(), "ws://10.0.0.2:80/dspi/v1");
        assert_eq!(v4.display_address(), "10.0.0.2:80");
    }

    #[test]
    fn a_link_local_zone_becomes_a_scope_id() {
        let lo = interface_name(1).expect("interface 1 exists");
        let e = Endpoint::new(&format!("fe80::1%{lo}"), 5);
        match e.literal_socket_addr() {
            Some(SocketAddr::V6(a)) => {
                assert_eq!(a.scope_id(), 1);
                assert_eq!(a.port(), 5);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(Endpoint::new("fe80::1%3", 5).literal_socket_addr().map(|a| match a {
            SocketAddr::V6(a) => a.scope_id(),
            _ => 99,
        }), Some(3));
        assert_eq!(Endpoint::new("fe80::1%nosuchif0", 5).literal_socket_addr(), None);
        assert_eq!(Endpoint::new("hub.local", 5).literal_socket_addr(), None);
        assert_eq!(host_text("fe80::2", Some(1)), format!("fe80::2%{lo}"));
        assert_eq!(host_text("2001:db8::1", Some(1)), "2001:db8::1");
        assert_eq!(host_text("192.168.1.2", Some(1)), "192.168.1.2");
    }
}
