//! The UDP control wire format of firmware 1.1.7 radio builds
//! (`firmware/DSPi/radio/ctrl_wire.h`), byte for byte: requests, replies,
//! notifications, the control-taken notice, telemetry, DISCOVER and its
//! 97-byte reply, the HELLO payload, DNS-SD TXT records, the access
//! problems a device can report and the local "refused over Wi-Fi" rule.
//! A port of the macOS Console's `WiFiWire.swift` and the Windows
//! Console's `WifiWire.cs`. Little-endian throughout.

use std::fmt;

use crate::registry::{flags, vc, VendorCommand};
use crate::transport::VcStatus;

pub(crate) const SYNC: u8 = 0xA5;
pub(crate) const VERSION: u8 = 1;
pub(crate) const REQUEST_HEADER: usize = 20;
pub(crate) const REPLY_HEADER: usize = 8;
pub(crate) const NOTIFY_HEADER: usize = 6;
pub(crate) const TOKEN_LEN: usize = 8;
/// Largest `STORE.ALL_PARAMS_CHUNK` payload either way, and the largest GET reply.
pub(crate) const CHUNK_MAX: usize = 512;
/// Largest datagram either side sends: a request header and a full chunk.
pub(crate) const MAX_DATAGRAM: usize = REQUEST_HEADER + CHUNK_MAX;
/// The oldest DISCOVER reply (no serial, no holder).
pub(crate) const DISCOVER_MIN: usize = 48;
/// The full DISCOVER reply: serial at 48, holder fields from 64.
pub(crate) const DISCOVER_LEN: usize = 97;
pub(crate) const DISCOVER_SERIAL: usize = 48;
pub(crate) const DISCOVER_HOLDER: usize = 64;
pub(crate) const SERIAL_LEN: usize = 16;
pub(crate) const CLIENT_ID_LEN: usize = 8;
pub(crate) const NAME_LEN: usize = 24;
pub(crate) const HELLO_LEN: usize = 33;
pub(crate) const TELEM_HEADER: usize = 13;
pub(crate) const TELEM_SECTION_HEADER: usize = 3;
pub(crate) const DEFAULT_PORT: u16 = 43715;
/// DNS-SD service type the firmware advertises while control is on.
pub(crate) const DNS_SD_SERVICE: &str = "_dspi._udp.local.";

/// Request and reply types (a reply sets [`REPLY_BIT`]).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketType {
    Set = 0x01,
    Get = 0x02,
    Discover = 0x10,
    Hello = 0x20,
    Bye = 0x21,
}

impl PacketType {
    pub fn from_u8(b: u8) -> Option<PacketType> {
        Some(match b {
            0x01 => PacketType::Set,
            0x02 => PacketType::Get,
            0x10 => PacketType::Discover,
            0x20 => PacketType::Hello,
            0x21 => PacketType::Bye,
            _ => return None,
        })
    }
}

pub(crate) const TYPE_NOTIFY: u8 = 0x40;
pub(crate) const TYPE_TAKEN: u8 = 0x41;
pub(crate) const TYPE_TELEMETRY: u8 = 0x42;
pub(crate) const REPLY_BIT: u8 = 0x80;

/// Reply status bytes that are about access, not the command.
pub mod access_status {
    pub const AUTH: u8 = 0x08;
    pub const DISABLED: u8 = 0x09;
    pub const IN_USE: u8 = 0x0A;

    pub fn is_access(s: u8) -> bool {
        matches!(s, AUTH | DISABLED | IN_USE)
    }
}

pub(crate) fn le16(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

pub(crate) fn le32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// The page of a USB wIndex, as UDP carries it (low byte 0, not the interface).
pub fn wire_index(usb_index: u16) -> u16 {
    usb_index & 0xFF00
}

// ═══════════════════════════════════════════════════════════════════
// Requests and replies
// ═══════════════════════════════════════════════════════════════════

/// One request datagram (20-byte header, then the SET or HELLO payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub kind: PacketType,
    pub seq: u16,
    pub token: [u8; TOKEN_LEN],
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
    pub payload: Vec<u8>,
}

impl Request {
    pub fn new(kind: PacketType, seq: u16, token: &[u8]) -> Request {
        let mut t = [0u8; TOKEN_LEN];
        let n = token.len().min(TOKEN_LEN);
        t[..n].copy_from_slice(&token[..n]);
        Request { kind, seq, token: t, b_request: 0, w_value: 0, w_index: 0, w_length: 0, payload: Vec::new() }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut d = vec![0u8; REQUEST_HEADER + self.payload.len()];
        d[0] = SYNC;
        d[1] = self.kind as u8;
        d[2..4].copy_from_slice(&self.seq.to_le_bytes());
        d[4..12].copy_from_slice(&self.token);
        d[12] = self.b_request;
        d[13] = 0;
        d[14..16].copy_from_slice(&self.w_value.to_le_bytes());
        d[16..18].copy_from_slice(&self.w_index.to_le_bytes());
        d[18..20].copy_from_slice(&self.w_length.to_le_bytes());
        d[REQUEST_HEADER..].copy_from_slice(&self.payload);
        d
    }

    pub fn decode(b: &[u8]) -> Option<Request> {
        if b.len() < REQUEST_HEADER || b[0] != SYNC {
            return None;
        }
        let kind = PacketType::from_u8(b[1])?;
        let mut token = [0u8; TOKEN_LEN];
        token.copy_from_slice(&b[4..12]);
        Some(Request {
            kind,
            seq: le16(b, 2),
            token,
            b_request: b[12],
            w_value: le16(b, 14),
            w_index: le16(b, 16),
            w_length: le16(b, 18),
            payload: b[REQUEST_HEADER..].to_vec(),
        })
    }

    /// The paged command id the request addresses.
    pub fn command_id(&self) -> u16 {
        (self.w_index & 0xFF00) | self.b_request as u16
    }
}

/// Never print a token: requests show everything else.
impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} seq {} id 0x{:04X} wValue {} wLength {}", self.kind, self.seq, self.command_id(), self.w_value, self.w_length)
    }
}

/// One reply datagram (8-byte header, then the GET data or HELLO name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub kind: PacketType,
    pub seq: u16,
    pub status: u8,
    pub payload: Vec<u8>,
}

impl Reply {
    pub fn encode(&self) -> Vec<u8> {
        let mut d = vec![0u8; REPLY_HEADER + self.payload.len()];
        d[0] = SYNC;
        d[1] = self.kind as u8 | REPLY_BIT;
        d[2..4].copy_from_slice(&self.seq.to_le_bytes());
        d[4] = self.status;
        d[5] = 0;
        d[6..8].copy_from_slice(&(self.payload.len() as u16).to_le_bytes());
        d[REPLY_HEADER..].copy_from_slice(&self.payload);
        d
    }
}

// ═══════════════════════════════════════════════════════════════════
// Telemetry
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetrySection {
    pub id: u8,
    pub payload: Vec<u8>,
}

/// `A5 42`, seq u16, length u16, device time u32, part, parts, epoch, then
/// sections (id, u16 length, the GET reply).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryPacket {
    pub seq: u16,
    pub device_time_us: u32,
    pub part: u8,
    pub part_count: u8,
    pub epoch: u8,
    pub sections: Vec<TelemetrySection>,
}

impl TelemetryPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        for s in &self.sections {
            body.push(s.id);
            body.extend_from_slice(&(s.payload.len() as u16).to_le_bytes());
            body.extend_from_slice(&s.payload);
        }
        let mut d = vec![0u8; TELEM_HEADER];
        d[0] = SYNC;
        d[1] = TYPE_TELEMETRY;
        d[2..4].copy_from_slice(&self.seq.to_le_bytes());
        d[4..6].copy_from_slice(&(body.len() as u16).to_le_bytes());
        d[6..10].copy_from_slice(&self.device_time_us.to_le_bytes());
        d[10] = self.part;
        d[11] = self.part_count;
        d[12] = self.epoch;
        d.extend_from_slice(&body);
        d
    }

    /// Strict: the length must match, the part must be one of one or two,
    /// and every section must be whole. A malformed datagram is dropped whole.
    pub fn decode(b: &[u8]) -> Option<TelemetryPacket> {
        if b.len() < TELEM_HEADER || b[0] != SYNC || b[1] != TYPE_TELEMETRY {
            return None;
        }
        if le16(b, 4) as usize != b.len() - TELEM_HEADER {
            return None;
        }
        let (part, count) = (b[10], b[11]);
        if !(1..=2).contains(&count) || part >= count {
            return None;
        }
        let mut sections = Vec::new();
        let mut i = TELEM_HEADER;
        while i < b.len() {
            if b.len() - i < TELEM_SECTION_HEADER {
                return None;
            }
            let n = le16(b, i + 1) as usize;
            let start = i + TELEM_SECTION_HEADER;
            if b.len() - start < n {
                return None;
            }
            sections.push(TelemetrySection { id: b[i], payload: b[start..start + n].to_vec() });
            i = start + n;
        }
        Some(TelemetryPacket { seq: le16(b, 2), device_time_us: le32(b, 6), part, part_count: count, epoch: b[12], sections })
    }
}

// ═══════════════════════════════════════════════════════════════════
// Any datagram from the device
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Datagram {
    Reply(Reply),
    /// A v2 notification packet, exactly as USB EP 0x83 carries it.
    Notification(Vec<u8>),
    /// Another controller took control; its display name.
    ControlTaken(String),
    Telemetry(TelemetryPacket),
}

pub fn decode(b: &[u8]) -> Option<Datagram> {
    if b.len() < 2 || b[0] != SYNC {
        return None;
    }
    match b[1] {
        TYPE_TELEMETRY => TelemetryPacket::decode(b).map(Datagram::Telemetry),
        TYPE_TAKEN => {
            if b.len() < NOTIFY_HEADER {
                return None;
            }
            let n = (le16(b, 4) as usize).min(b.len() - NOTIFY_HEADER);
            Some(Datagram::ControlTaken(holder_name(&b[NOTIFY_HEADER..NOTIFY_HEADER + n])))
        }
        TYPE_NOTIFY => {
            if b.len() < NOTIFY_HEADER {
                return None;
            }
            let n = le16(b, 4) as usize;
            if b.len() < NOTIFY_HEADER + n {
                return None;
            }
            Some(Datagram::Notification(b[NOTIFY_HEADER..NOTIFY_HEADER + n].to_vec()))
        }
        t if t & REPLY_BIT != 0 => {
            let kind = PacketType::from_u8(t & !REPLY_BIT)?;
            if b.len() < REPLY_HEADER {
                return None;
            }
            let len = le16(b, 6) as usize;
            if b.len() < REPLY_HEADER + len {
                return None;
            }
            Some(Datagram::Reply(Reply { kind, seq: le16(b, 2), status: b[4], payload: b[REPLY_HEADER..REPLY_HEADER + len].to_vec() }))
        }
        _ => None,
    }
}

/// The command status for a reply's status byte. The access statuses are
/// the link's business, never a command's: they read as no device.
pub fn status_of(raw: u8) -> VcStatus {
    if access_status::is_access(raw) {
        VcStatus::NoDevice
    } else {
        VcStatus::from_u8(raw)
    }
}

/// Whether the device would refuse `cmd` from a network source, so the
/// Console answers `VcBlocked` without sending it (macOS
/// `WiFiWire.isRefusedOverWiFi`, with the Windows rule for BULK). The bulk
/// image goes as `ALL_PARAMS_CHUNK` pieces instead.
pub fn is_refused_over_wifi(cmd: &VendorCommand, is_set: bool) -> bool {
    if cmd.id == vc::STORE::ALL_PARAMS.id || cmd.id == vc::STORE::ALL_PARAMS_CHUNK.id {
        return false;
    }
    let Some(info) = crate::registry::lookup(cmd.id) else { return false };
    let f = info.flags;
    if f & flags::BULK != 0 || f & flags::USB_ONLY != 0 {
        return true;
    }
    is_set && f & (flags::SET_USB_ONLY | flags::WIRED_ONLY) != 0
}

/// A display read: over Wi-Fi it is sent once on the disposable lane and
/// may be answered from telemetry (macOS `WiFiPollClass.displayTelemetry`).
pub fn is_display_telemetry(id: u16) -> bool {
    const IDS: [VendorCommand; 18] = [
        vc::MEAS::LEVELS,
        vc::MEAS::RTA_BANDS,
        vc::MEAS::RTA_BANDS_ALL,
        vc::MEAS::RTA_BINS,
        vc::MEAS::RTA_STATUS,
        vc::MEAS::SIGGEN_STATUS,
        vc::DYN::LIMITER_METERS,
        vc::FX::UPMIX_STATUS,
        vc::FX::SUBHARM_METER,
        vc::OUTPUT::LATENCY_STATUS,
        vc::SYS::PIPELINE_STATS,
        vc::SYS::USB_AUDIO_STATUS,
        vc::SYS::SPDIF_TX_STATS,
        vc::CLOCK::I2S_SLAVE_STATUS,
        vc::SYS::BUFFER_STATS,
        vc::OUTPUT::ADAT_TX_STATUS,
        vc::INPUT::LG_SOUND_SYNC_STATUS,
        vc::INPUT::SPDIF_RX_STATUS,
    ];
    IDS.iter().any(|c| c.id == id)
}

// ═══════════════════════════════════════════════════════════════════
// HELLO, names, the holder
// ═══════════════════════════════════════════════════════════════════

/// HELLO payload: client ID[8], name[24] (UTF-8, NUL padded), flags (bit 0 take control).
pub fn hello_payload(client_id: &[u8], name: &str, take: bool) -> Vec<u8> {
    let mut d = vec![0u8; HELLO_LEN];
    let n = client_id.len().min(CLIENT_ID_LEN);
    d[..n].copy_from_slice(&client_id[..n]);
    let name = truncated_name(name, NAME_LEN);
    d[CLIENT_ID_LEN..CLIENT_ID_LEN + name.len()].copy_from_slice(name.as_bytes());
    d[CLIENT_ID_LEN + NAME_LEN] = take as u8;
    d
}

/// `name` cut to at most `max` UTF-8 bytes at a character boundary.
pub fn truncated_name(name: &str, max: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in name.chars() {
        let n = c.len_utf8();
        if used + n > max {
            break;
        }
        out.push(c);
        used += n;
    }
    out
}

/// A holder name from the wire: up to the first NUL, control characters
/// dropped, blanks trimmed.
pub fn holder_name(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let raw = String::from_utf8_lossy(&bytes[..end]);
    let kept: String = raw.chars().filter(|c| !c.is_control()).collect();
    kept.trim_matches(|c| c == ' ' || c == '\t').to_string()
}

/// Who holds control of a device, from DISCOVER.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub client_id: [u8; CLIENT_ID_LEN],
    pub name: String,
}

impl Holder {
    /// A client that claimed control with a plain GET or SET (no HELLO).
    pub fn is_anonymous(&self) -> bool {
        self.client_id.iter().all(|&b| b == 0)
    }
}

/// DISCOVER's control fields (bytes 64..97).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlAdvert {
    pub open_mode: bool,
    pub holder: Option<Holder>,
}

// ═══════════════════════════════════════════════════════════════════
// Discovery adverts
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvertSource {
    Discover,
    DnsSd,
}

/// A firmware version as DISCOVER or the TXT record gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirmwareVersion {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
    /// 0 for a final release.
    pub beta: u8,
}

impl FirmwareVersion {
    /// "1.1.7", "1.1.7-beta3".
    pub fn parse(s: &str) -> Option<FirmwareVersion> {
        let (main, beta) = match s.split_once("-beta") {
            Some((m, b)) => (m, b.parse::<u8>().ok()?),
            None => (s, 0),
        };
        let mut it = main.split('.').map(|p| p.parse::<u8>());
        let v = FirmwareVersion { major: it.next()?.ok()?, minor: it.next()?.ok()?, patch: it.next()?.ok()?, beta };
        if it.next().is_some() {
            return None;
        }
        Some(v)
    }
}

impl fmt::Display for FirmwareVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if self.beta > 0 {
            write!(f, "-beta{}", self.beta)?;
        }
        Ok(())
    }
}

/// One sighting of a device: a DISCOVER reply or a DNS-SD instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    pub source: AdvertSource,
    pub serial: Option<String>,
    /// Lower case, colon separated.
    pub mac: Option<String>,
    /// Dotted IPv4.
    pub host: String,
    pub port: u16,
    pub platform: Option<u8>,
    pub firmware: Option<FirmwareVersion>,
    pub vendor_major: Option<u8>,
    pub wire_version: Option<u8>,
    pub name: Option<String>,
    pub token_provisioned: Option<bool>,
    /// The DNS-SD instance name.
    pub instance: Option<String>,
    pub control: Option<ControlAdvert>,
}

/// A DISCOVER request: zero token, no payload.
pub fn discover_request(seq: u16) -> Vec<u8> {
    Request::new(PacketType::Discover, seq, &[]).encode()
}

/// 16 upper-case hex digits, as the USB serial string.
fn valid_serial(bytes: &[u8]) -> Option<String> {
    if bytes.len() != SERIAL_LEN || !bytes.iter().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b)) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

pub fn mac_string(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(":")
}

/// DISCOVER's control fields; open mode only from byte 64 (whatever byte 7 says).
pub fn control_from_discover(p: &[u8]) -> Option<ControlAdvert> {
    let o = DISCOVER_HOLDER;
    if p.len() <= o {
        return None;
    }
    let open_mode = p[o] & 0x01 != 0;
    if p.len() < DISCOVER_LEN {
        return Some(ControlAdvert { open_mode, holder: None });
    }
    let held = p[o] & 0x02 != 0;
    let id_end = o + 1 + CLIENT_ID_LEN;
    let holder = held.then(|| {
        let mut id = [0u8; CLIENT_ID_LEN];
        id.copy_from_slice(&p[o + 1..id_end]);
        Holder { client_id: id, name: holder_name(&p[id_end..DISCOVER_LEN]) }
    });
    Some(ControlAdvert { open_mode, holder })
}

/// A DISCOVER reply from `host`, or None for anything else.
pub fn parse_discover_reply(datagram: &[u8], host: &str) -> Option<Advert> {
    let Some(Datagram::Reply(r)) = decode(datagram) else { return None };
    if r.kind != PacketType::Discover || r.status != 0 || r.payload.len() < DISCOVER_MIN {
        return None;
    }
    let p = &r.payload;
    if p[0] != VERSION {
        return None;
    }
    let name_end = p[16..48].iter().position(|&b| b == 0).map(|i| 16 + i).unwrap_or(48);
    let name = (name_end > 16).then(|| String::from_utf8_lossy(&p[16..name_end]).into_owned());
    let serial = (p.len() >= DISCOVER_SERIAL + SERIAL_LEN).then(|| valid_serial(&p[DISCOVER_SERIAL..DISCOVER_SERIAL + SERIAL_LEN])).flatten();
    Some(Advert {
        source: AdvertSource::Discover,
        serial,
        mac: Some(mac_string(&p[8..14])),
        host: host.to_string(),
        port: le16(p, 14),
        platform: Some(p[1]),
        firmware: Some(FirmwareVersion { major: p[2], minor: p[3], patch: p[4], beta: p[5] }),
        vendor_major: Some(p[6]),
        wire_version: Some(p[0]),
        name,
        token_provisioned: Some(p[7] & 0x02 != 0),
        instance: None,
        control: control_from_discover(p),
    })
}

/// A resolved `_dspi._udp` instance. TXT keys: txtvers, wire, vc, plat, fw, sn.
pub fn parse_dns_sd(instance: &str, host: &str, port: u16, txt: &[(String, String)]) -> Option<Advert> {
    let get = |k: &str| txt.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str());
    let wire = get("wire").and_then(|w| w.parse::<u8>().ok());
    if wire.is_some_and(|w| w != VERSION) {
        return None;
    }
    let platform = get("plat").and_then(|p| match p.to_ascii_lowercase().as_str() {
        "rp2040" => Some(0),
        "rp2350" => Some(1),
        _ => None,
    });
    Some(Advert {
        source: AdvertSource::DnsSd,
        serial: get("sn").and_then(|s| valid_serial(s.as_bytes())),
        mac: None,
        host: host.to_string(),
        port,
        platform,
        firmware: get("fw").and_then(FirmwareVersion::parse),
        vendor_major: get("vc").and_then(|v| v.parse().ok()),
        wire_version: wire,
        name: None,
        token_provisioned: None,
        instance: Some(instance.to_string()),
        control: None,
    })
}

// ═══════════════════════════════════════════════════════════════════
// Liveness and access
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Liveness {
    /// Started, nothing heard yet.
    Idle,
    Online,
    /// 4 s with nothing heard.
    Degraded,
    /// 10 s with nothing heard, or the device refused this computer.
    Offline,
}

impl Liveness {
    pub fn as_str(self) -> &'static str {
        match self {
            Liveness::Idle => "idle",
            Liveness::Online => "online",
            Liveness::Degraded => "degraded",
            Liveness::Offline => "offline",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessKind {
    TokenRejected,
    ControlDisabled,
    OpenModeOff,
    InUse,
    ControlTaken,
}

/// Why the device will not take requests from this computer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccessProblem {
    pub kind: AccessKind,
    /// The holder's name, for InUse and ControlTaken.
    pub holder: Option<String>,
}

impl AccessProblem {
    pub const TOKEN_REJECTED: AccessProblem = AccessProblem { kind: AccessKind::TokenRejected, holder: None };
    pub const CONTROL_DISABLED: AccessProblem = AccessProblem { kind: AccessKind::ControlDisabled, holder: None };
    pub const OPEN_MODE_OFF: AccessProblem = AccessProblem { kind: AccessKind::OpenModeOff, holder: None };

    pub fn in_use(holder: Option<String>) -> AccessProblem {
        AccessProblem { kind: AccessKind::InUse, holder }
    }

    pub fn control_taken(holder: Option<String>) -> AccessProblem {
        AccessProblem { kind: AccessKind::ControlTaken, holder }
    }

    /// Nothing more is sent until a person acts (all but ControlDisabled).
    pub fn is_terminal(&self) -> bool {
        self.kind != AccessKind::ControlDisabled
    }

    pub fn is_held_elsewhere(&self) -> bool {
        matches!(self.kind, AccessKind::InUse | AccessKind::ControlTaken)
    }

    pub fn holder_name(&self) -> Option<&str> {
        self.holder.as_deref().filter(|h| self.is_held_elsewhere() && !h.is_empty())
    }

    pub fn code(&self) -> &'static str {
        match self.kind {
            AccessKind::TokenRejected => "token_rejected",
            AccessKind::ControlDisabled => "control_disabled",
            AccessKind::OpenModeOff => "open_mode_off",
            AccessKind::InUse => "in_use",
            AccessKind::ControlTaken => "control_taken",
        }
    }

    /// macOS `WiFiAccessProblem.userMessage`, "this Mac" as "this computer".
    pub fn user_message(&self) -> String {
        match self.kind {
            AccessKind::TokenRejected => {
                "The device rejected this computer's access token. Connect it over USB to set it up again.".into()
            }
            AccessKind::ControlDisabled => "Wi-Fi control is off on the device. Connect it over USB to turn it on.".into(),
            AccessKind::OpenModeOff => "This DSPi no longer allows any Console on the network. Connect it over USB to set up Wi-Fi control from this computer.".into(),
            AccessKind::InUse => format!("This DSPi is in use by {}.", self.holder_name().unwrap_or("another controller")),
            AccessKind::ControlTaken => match self.holder_name() {
                Some(n) => format!("Disconnected because {n} took control of this DSPi."),
                None => "Disconnected because another controller took control of this DSPi.".into(),
            },
        }
    }

    /// The same problem, naming `holder` when it names nobody yet.
    pub fn naming(&self, holder: Option<&str>) -> AccessProblem {
        match holder {
            Some(h) if self.holder_name().is_none() && !h.is_empty() && self.is_held_elsewhere() => {
                AccessProblem { kind: self.kind, holder: Some(h.to_string()) }
            }
            _ => self.clone(),
        }
    }
}

/// The picker subtitle for a device another controller holds.
pub fn in_use_text(holder: Option<&str>) -> String {
    match holder.filter(|h| !h.is_empty()) {
        Some(h) => format!("In use by {h}"),
        None => "In use by another controller".into(),
    }
}

/// The help under Take Control (macOS `takeControlHelp`).
pub fn take_control_help(holder: Option<&str>) -> String {
    format!(
        "Disconnects {} and controls this DSPi from this computer.",
        holder.filter(|h| !h.is_empty()).unwrap_or("the other controller")
    )
}

/// The prompt for a device another controller holds (macOS `WiFiControlConflict`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlConflict {
    pub serial: String,
    pub problem: AccessProblem,
}

impl ControlConflict {
    /// Names the device when its name is known, else says "this DSPi".
    pub fn message(&self, device_name: Option<&str>) -> String {
        let Some(device_name) = device_name.map(str::trim).filter(|n| !n.is_empty()) else {
            return self.problem.user_message();
        };
        let who = self.problem.holder_name().unwrap_or("another controller");
        if self.problem.kind == AccessKind::ControlTaken {
            format!("Disconnected from {device_name} because {who} took control.")
        } else {
            format!("{device_name} is in use by {who}.")
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// Tests (macOS WiFiWireTests, Windows WifiWireTests)
// ═══════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    fn full_discover_payload(serial: &[u8], open: bool, holder: Option<(&[u8; 8], &str)>) -> Vec<u8> {
        let mut p = vec![0u8; DISCOVER_LEN];
        p[0] = 1;
        p[1] = 1;
        p[2..6].copy_from_slice(&[1, 1, 7, 3]);
        p[6] = 1;
        p[7] = 0x03;
        p[8..14].copy_from_slice(&[0x28, 0xCD, 0xC1, 0x0A, 0x0B, 0x0C]);
        p[14..16].copy_from_slice(&DEFAULT_PORT.to_le_bytes());
        p[16..23].copy_from_slice(b"Kitchen");
        p[48..64].copy_from_slice(serial);
        p[64] = (open as u8) | if holder.is_some() { 2 } else { 0 };
        if let Some((id, name)) = holder {
            p[65..73].copy_from_slice(id);
            p[73..73 + name.len()].copy_from_slice(name.as_bytes());
        }
        p
    }

    fn reply(kind: PacketType, seq: u16, status: u8, payload: Vec<u8>) -> Vec<u8> {
        Reply { kind, seq, status, payload }.encode()
    }

    #[test]
    fn discover_request_exact_bytes() {
        let d = discover_request(0x1234);
        assert_eq!(d, vec![0xA5, 0x10, 0x34, 0x12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn request_round_trip() {
        let mut r = Request::new(PacketType::Set, 7, &[1, 2, 3, 4, 5, 6, 7, 8]);
        r.b_request = 0x10;
        r.w_value = 3;
        r.w_index = 0x0500;
        r.w_length = 4;
        r.payload = vec![9, 8, 7, 6];
        let d = r.encode();
        assert_eq!(d.len(), 24);
        assert_eq!(&d[..4], &[0xA5, 1, 7, 0]);
        assert_eq!(&d[4..12], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&d[12..20], &[0x10, 0, 3, 0, 0x00, 0x05, 4, 0]);
        assert_eq!(Request::decode(&d), Some(r.clone()));
        assert_eq!(r.command_id(), 0x0510);
    }

    #[test]
    fn short_token_is_zero_padded_and_display_hides_it() {
        let r = Request::new(PacketType::Get, 1, &[0xAA, 0xBB]);
        assert_eq!(r.token, [0xAA, 0xBB, 0, 0, 0, 0, 0, 0]);
        let shown = format!("{r}");
        assert!(!shown.contains("170") && !shown.to_lowercase().contains("aa"));
    }

    #[test]
    fn request_decode_rejects_garbage() {
        assert!(Request::decode(&[0xA5, 1, 0]).is_none());
        let mut d = Request::new(PacketType::Get, 1, &[]).encode();
        d[0] = 0x5A;
        assert!(Request::decode(&d).is_none());
        let mut d = Request::new(PacketType::Get, 1, &[]).encode();
        d[1] = 0x33;
        assert!(Request::decode(&d).is_none());
    }

    #[test]
    fn wire_index_drops_the_interface() {
        assert_eq!(wire_index(0x0902), 0x0900);
        assert_eq!(wire_index(vc::MEAS::LEVELS.usb_index()), 0x0900);
    }

    #[test]
    fn reply_round_trip_and_truncation() {
        let d = reply(PacketType::Get, 9, 0, vec![1, 2, 3]);
        assert_eq!(&d[..8], &[0xA5, 0x82, 9, 0, 0, 0, 3, 0]);
        assert_eq!(decode(&d), Some(Datagram::Reply(Reply { kind: PacketType::Get, seq: 9, status: 0, payload: vec![1, 2, 3] })));
        assert!(decode(&d[..d.len() - 1]).is_none());
        assert!(decode(&[0xA5]).is_none());
        assert!(decode(&[0xA5, 0x99, 0, 0, 0, 0, 0, 0]).is_none());
        assert!(decode(&[0x00, 0x82, 0, 0, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn notification_and_taken_notice() {
        let pkt = [2u8, 0x02, 0, 5, 0, 0, 4, 0, 10, 0, 0, 0, 1, 2, 3, 4];
        let mut d = vec![0xA5, 0x40, 0, 0, pkt.len() as u8, 0];
        d.extend_from_slice(&pkt);
        assert_eq!(decode(&d), Some(Datagram::Notification(pkt.to_vec())));
        let mut t = vec![0xA5, 0x41, 0, 0, 24, 0];
        let mut name = [0u8; 24];
        name[..5].copy_from_slice(b"Alice");
        t.extend_from_slice(&name);
        assert_eq!(decode(&t), Some(Datagram::ControlTaken("Alice".into())));
    }

    #[test]
    fn discover_48_byte_reply_has_no_serial() {
        let mut p = full_discover_payload(b"0123456789ABCDEF", false, None);
        p.truncate(48);
        let a = parse_discover_reply(&reply(PacketType::Discover, 1, 0, p), "10.0.0.5").unwrap();
        assert_eq!(a.serial, None);
        assert_eq!(a.mac.as_deref(), Some("28:cd:c1:0a:0b:0c"));
        assert_eq!(a.name.as_deref(), Some("Kitchen"));
        assert_eq!(a.port, DEFAULT_PORT);
        assert_eq!(a.control, None);
        assert_eq!(a.firmware.unwrap().to_string(), "1.1.7-beta3");
    }

    #[test]
    fn discover_64_byte_reply_carries_serial() {
        let mut p = full_discover_payload(b"0123456789ABCDEF", false, None);
        p.truncate(64);
        let a = parse_discover_reply(&reply(PacketType::Discover, 1, 0, p), "10.0.0.5").unwrap();
        assert_eq!(a.serial.as_deref(), Some("0123456789ABCDEF"));
        assert_eq!(a.token_provisioned, Some(true));
    }

    #[test]
    fn bad_serial_field_ignored() {
        for bad in [b"0123456789abcdef", b"0123456789ABCDE\0", b"0123456789ABCDEG"] {
            let p = full_discover_payload(bad, false, None);
            let a = parse_discover_reply(&reply(PacketType::Discover, 1, 0, p), "h").unwrap();
            assert_eq!(a.serial, None);
        }
    }

    #[test]
    fn discover_rejects() {
        let p = full_discover_payload(b"0123456789ABCDEF", false, None);
        assert!(parse_discover_reply(&reply(PacketType::Discover, 1, 8, p.clone()), "h").is_none());
        assert!(parse_discover_reply(&reply(PacketType::Get, 1, 0, p.clone()), "h").is_none());
        assert!(parse_discover_reply(&reply(PacketType::Discover, 1, 0, p[..47].to_vec()), "h").is_none());
        let mut v2 = p;
        v2[0] = 2;
        assert!(parse_discover_reply(&reply(PacketType::Discover, 1, 0, v2), "h").is_none());
    }

    #[test]
    fn full_discover_reply_carries_the_holder() {
        let id = [1, 2, 3, 4, 5, 6, 7, 8];
        let p = full_discover_payload(b"0123456789ABCDEF", false, Some((&id, "Bob's Mac")));
        let a = parse_discover_reply(&reply(PacketType::Discover, 1, 0, p), "h").unwrap();
        let c = a.control.unwrap();
        assert!(!c.open_mode);
        assert_eq!(c.holder, Some(Holder { client_id: id, name: "Bob's Mac".into() }));
    }

    #[test]
    fn open_mode_read_from_offset_64_whatever_byte_7_says() {
        let mut p = full_discover_payload(b"0123456789ABCDEF", true, None);
        p[7] = 0x01; // "token required"
        let a = parse_discover_reply(&reply(PacketType::Discover, 1, 0, p.clone()), "h").unwrap();
        assert!(a.control.unwrap().open_mode);
        p[7] = 0;
        p[64] = 0;
        let a = parse_discover_reply(&reply(PacketType::Discover, 1, 0, p), "h").unwrap();
        assert!(!a.control.unwrap().open_mode);
    }

    fn txt(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn dns_sd_with_and_without_serial_and_other_wire() {
        let a = parse_dns_sd(
            "DSPi-0b0c",
            "10.0.0.5",
            43715,
            &txt(&[("txtvers", "1"), ("wire", "1"), ("vc", "1"), ("plat", "rp2350"), ("fw", "1.1.7-beta3"), ("sn", "0123456789ABCDEF")]),
        )
        .unwrap();
        assert_eq!(a.serial.as_deref(), Some("0123456789ABCDEF"));
        assert_eq!(a.platform, Some(1));
        assert_eq!(a.firmware, Some(FirmwareVersion { major: 1, minor: 1, patch: 7, beta: 3 }));
        assert_eq!(a.instance.as_deref(), Some("DSPi-0b0c"));
        let b = parse_dns_sd("DSPi-0b0c", "10.0.0.5", 43715, &txt(&[("wire", "1"), ("plat", "rp2040")])).unwrap();
        assert_eq!(b.serial, None);
        assert_eq!(b.platform, Some(0));
        assert!(parse_dns_sd("x", "h", 1, &txt(&[("wire", "2")])).is_none());
    }

    #[test]
    fn hello_payload_layout() {
        let d = hello_payload(&[1, 2, 3, 4, 5, 6, 7, 8], "Studio", true);
        assert_eq!(d.len(), 33);
        assert_eq!(&d[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&d[8..14], b"Studio");
        assert!(d[14..32].iter().all(|&b| b == 0));
        assert_eq!(d[32], 1);
        assert_eq!(hello_payload(&[0; 8], "x", false)[32], 0);
    }

    #[test]
    fn name_truncates_on_a_character_boundary() {
        let name = "Ünïcödé Wörkstätion Ünïcödé";
        let t = truncated_name(name, 24);
        assert!(t.len() <= 24);
        assert!(name.starts_with(&t));
        assert_eq!(truncated_name("ab€", 4), "ab");
        let d = hello_payload(&[0; 8], name, false);
        assert!(std::str::from_utf8(&d[8..8 + t.len()]).is_ok());
    }

    #[test]
    fn holder_name_drops_control_characters() {
        assert_eq!(holder_name(b"  Bo\x07b\x1b \0garbage"), "Bob");
        assert_eq!(holder_name(&[0; 24]), "");
    }

    #[test]
    fn status_of_access_bytes() {
        assert_eq!(status_of(0), VcStatus::Ok);
        assert_eq!(status_of(0x14), VcStatus::VcValue);
        assert_eq!(status_of(access_status::AUTH), VcStatus::NoDevice);
        assert_eq!(status_of(access_status::DISABLED), VcStatus::NoDevice);
        assert_eq!(status_of(access_status::IN_USE), VcStatus::NoDevice);
    }

    #[test]
    fn access_messages() {
        assert_eq!(
            AccessProblem::TOKEN_REJECTED.user_message(),
            "The device rejected this computer's access token. Connect it over USB to set it up again."
        );
        assert_eq!(AccessProblem::in_use(Some("Ann".into())).user_message(), "This DSPi is in use by Ann.");
        assert_eq!(AccessProblem::in_use(None).user_message(), "This DSPi is in use by another controller.");
        assert_eq!(
            AccessProblem::control_taken(Some("Ann".into())).user_message(),
            "Disconnected because Ann took control of this DSPi."
        );
        assert_eq!(in_use_text(Some("Ann")), "In use by Ann");
        assert_eq!(in_use_text(Some("")), "In use by another controller");
        assert!(!AccessProblem::CONTROL_DISABLED.is_terminal());
        assert!(AccessProblem::OPEN_MODE_OFF.is_terminal());
        assert_eq!(AccessProblem::in_use(None).naming(Some("Bo")).holder.as_deref(), Some("Bo"));
        assert_eq!(AccessProblem::TOKEN_REJECTED.naming(Some("Bo")).holder, None);
        let c = ControlConflict { serial: "S".into(), problem: AccessProblem::control_taken(Some("Ann".into())) };
        assert_eq!(c.message(Some("Kitchen")), "Disconnected from Kitchen because Ann took control.");
        let c = ControlConflict { serial: "S".into(), problem: AccessProblem::in_use(None) };
        assert_eq!(c.message(Some("Kitchen")), "Kitchen is in use by another controller.");
        assert_eq!(c.message(Some(" ")), "This DSPi is in use by another controller.");
        assert_eq!(c.message(None), "This DSPi is in use by another controller.");
        assert_eq!(take_control_help(None), "Disconnects the other controller and controls this DSPi from this computer.");
        // No copy says Mac or PC.
        for p in [AccessProblem::TOKEN_REJECTED, AccessProblem::OPEN_MODE_OFF, AccessProblem::CONTROL_DISABLED] {
            let m = p.user_message();
            assert!(!m.contains("Mac") && !m.contains(" PC"), "{m}");
        }
    }

    #[test]
    fn refused_over_wifi() {
        // Bulk is chunked, not refused.
        assert!(!is_refused_over_wifi(&vc::STORE::ALL_PARAMS, false));
        assert!(!is_refused_over_wifi(&vc::STORE::ALL_PARAMS, true));
        assert!(!is_refused_over_wifi(&vc::STORE::ALL_PARAMS_CHUNK, true));
        // USB only both ways.
        assert!(is_refused_over_wifi(&vc::MEAS::RTA_BANDS_ALL, false));
        assert!(is_refused_over_wifi(&vc::RADIO::CTRL_TOKEN, true));
        assert!(is_refused_over_wifi(&vc::RADIO::WIFI_PASSPHRASE, true));
        // SET_USB_ONLY: the SET only.
        assert!(is_refused_over_wifi(&vc::RADIO::CTRL_CONFIG, true));
        assert!(!is_refused_over_wifi(&vc::RADIO::CTRL_CONFIG, false));
        assert!(is_refused_over_wifi(&vc::RADIO::WL_SOURCES, true));
        // Wired only: the bootloader.
        assert!(is_refused_over_wifi(&vc::SYS::ENTER_BOOTLOADER, true));
        // Ordinary controls go.
        assert!(!is_refused_over_wifi(&vc::ROUTE::OUTPUT_GAIN, true));
        assert!(!is_refused_over_wifi(&vc::MEAS::LEVELS, false));
    }

    #[test]
    fn every_wired_only_set_is_refused_and_its_get_is_not() {
        for c in vc::ALL.iter() {
            if c.flags & flags::WIRED_ONLY != 0 && c.flags & (flags::USB_ONLY | flags::BULK) == 0 {
                assert!(is_refused_over_wifi(c, true), "{c}");
                assert!(!is_refused_over_wifi(c, false), "{c}");
            }
        }
    }

    #[test]
    fn telemetry_header_layout_and_round_trip() {
        let p = TelemetryPacket {
            seq: 0x0102,
            device_time_us: 0x0A0B0C0D,
            part: 0,
            part_count: 2,
            epoch: 5,
            sections: vec![TelemetrySection { id: 1, payload: vec![1, 2, 3] }, TelemetrySection { id: 2, payload: vec![] }],
        };
        let d = p.encode();
        assert_eq!(&d[..13], &[0xA5, 0x42, 2, 1, 9, 0, 0x0D, 0x0C, 0x0B, 0x0A, 0, 2, 5]);
        assert_eq!(decode(&d), Some(Datagram::Telemetry(p)));
    }

    #[test]
    fn malformed_telemetry_rejected_whole() {
        let good = TelemetryPacket { seq: 1, device_time_us: 0, part: 0, part_count: 1, epoch: 1, sections: vec![TelemetrySection { id: 1, payload: vec![7; 4] }] }.encode();
        let mut bad_len = good.clone();
        bad_len[4] += 1;
        assert!(decode(&bad_len).is_none());
        let mut bad_part = good.clone();
        bad_part[10] = 1;
        assert!(decode(&bad_part).is_none());
        let mut bad_count = good.clone();
        bad_count[11] = 3;
        assert!(decode(&bad_count).is_none());
        let mut cut = good.clone();
        cut[14] = 9; // section says 9 bytes, 4 follow
        assert!(decode(&cut).is_none());
    }

    #[test]
    fn a_push_is_never_a_reply() {
        let t = TelemetryPacket { seq: 1, device_time_us: 0, part: 0, part_count: 1, epoch: 1, sections: vec![] }.encode();
        assert!(!matches!(decode(&t), Some(Datagram::Reply(_))));
        let n = [0xA5, 0x40, 0, 0, 0, 0];
        assert!(!matches!(decode(&n), Some(Datagram::Reply(_))));
    }

    #[test]
    fn display_telemetry_class() {
        assert!(is_display_telemetry(vc::MEAS::LEVELS.id));
        assert!(is_display_telemetry(vc::SYS::BUFFER_STATS.id));
        assert!(!is_display_telemetry(vc::ROUTE::OUTPUT_GAIN.id));
        assert!(!is_display_telemetry(vc::RADIO::WIFI_STATUS.id));
    }

    #[test]
    fn firmware_version_parse() {
        assert_eq!(FirmwareVersion::parse("1.1.7"), Some(FirmwareVersion { major: 1, minor: 1, patch: 7, beta: 0 }));
        assert_eq!(FirmwareVersion::parse("1.1.7-beta3").unwrap().to_string(), "1.1.7-beta3");
        assert_eq!(FirmwareVersion::parse("1.1"), None);
        assert_eq!(FirmwareVersion::parse("x"), None);
    }
}
