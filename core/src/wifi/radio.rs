//! The RADIO page (0x0D) as Settings > Wireless and Bluetooth use it: reply
//! decoders, the page's wording rules and copy, join-dialog validation, the
//! Bluetooth input (source 7), and the radio notifications 0x12–0x14.
//!
//! Layouts follow the firmware (`vendor/vc_page_radio.c`, the registry
//! docs); behaviour and copy the macOS Console (`WiFiAdoption.swift`,
//! `WirelessSettingsView.swift`) through the Windows port
//! (`WirelessModels.cs`, `BluetoothModels.cs`), with "this Mac" / "this PC"
//! as "this computer".

use serde_json::{json, Value};

use crate::registry::vc;
use crate::transport::{Device, VcStatus};

// ═══════════════════════════════════════════════════════════════════
// Wi-Fi join state
// ═══════════════════════════════════════════════════════════════════

/// RADIO.WIFI_STATUS byte 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinState {
    Off,
    WaitRadio,
    Joining,
    Joined,
    RetryWait,
    Failed,
    Other(u8),
}

impl JoinState {
    pub fn from_u8(b: u8) -> JoinState {
        match b {
            0 => JoinState::Off,
            1 => JoinState::WaitRadio,
            2 => JoinState::Joining,
            3 => JoinState::Joined,
            4 => JoinState::RetryWait,
            5 => JoinState::Failed,
            n => JoinState::Other(n),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            JoinState::Off => "off",
            JoinState::WaitRadio => "wait_radio",
            JoinState::Joining => "joining",
            JoinState::Joined => "joined",
            JoinState::RetryWait => "retry_wait",
            JoinState::Failed => "failed",
            JoinState::Other(_) => "other",
        }
    }
}

/// RADIO.WIFI_STATUS byte 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinReason {
    None,
    NotFound,
    AuthFailed,
    Handshake,
    JoinFailed,
    Timeout,
    LinkLost,
    Ioctl,
    BadConfig,
    Radio,
    Other(u8),
}

impl JoinReason {
    pub fn from_u8(b: u8) -> JoinReason {
        use JoinReason::*;
        match b {
            0 => None,
            1 => NotFound,
            2 => AuthFailed,
            3 => Handshake,
            4 => JoinFailed,
            5 => Timeout,
            6 => LinkLost,
            7 => Ioctl,
            8 => BadConfig,
            9 => Radio,
            n => Other(n),
        }
    }

    pub fn text(self) -> String {
        use JoinReason::*;
        match self {
            None => "no reason given".into(),
            NotFound => "network not found".into(),
            AuthFailed => "authentication failed".into(),
            Handshake => "the security handshake failed".into(),
            JoinFailed => "the network refused the join".into(),
            Timeout => "the join took too long".into(),
            LinkLost => "the connection was lost".into(),
            Ioctl => "the radio refused the request".into(),
            BadConfig => "the stored settings are unusable".into(),
            Radio => "the radio restarted".into(),
            Other(n) => format!("reason {n}"),
        }
    }
}

/// RADIO.WIFI_COMMIT security byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Security {
    Auto = 0,
    Open = 1,
    Wpa2 = 2,
    Wpa3 = 3,
    Wpa2Wpa3 = 4,
}

impl Security {
    pub fn from_u8(b: u8) -> Option<Security> {
        Some(match b {
            0 => Security::Auto,
            1 => Security::Open,
            2 => Security::Wpa2,
            3 => Security::Wpa3,
            4 => Security::Wpa2Wpa3,
            _ => return None,
        })
    }
}

/// The Security picker's entries, in order.
pub(crate) const SECURITY_CHOICES: [(Security, &str); 5] =
    [(Security::Auto, "Automatic"), (Security::Open, "None"), (Security::Wpa2, "WPA2"), (Security::Wpa3, "WPA3"), (Security::Wpa2Wpa3, "WPA2/WPA3")];

/// RADIO.WIFI_STATUS (40 B): u8 state, reason, security, flags; i8 RSSI; u8
/// channel; u8[6] BSSID; u16 attempts, joins, losses, ...
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WifiStatus {
    pub state: JoinState,
    pub reason: JoinReason,
    pub security: u8,
    pub flags: u8,
    pub rssi: i8,
    pub channel: u8,
    pub attempts: u16,
    pub joins: u16,
    pub losses: u16,
}

impl WifiStatus {
    pub const LEN: usize = 40;

    pub fn decode(b: &[u8]) -> Option<WifiStatus> {
        if b.len() < Self::LEN {
            return None;
        }
        let u16at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        Some(WifiStatus {
            state: JoinState::from_u8(b[0]),
            reason: JoinReason::from_u8(b[1]),
            security: b[2],
            flags: b[3],
            rssi: b[4] as i8,
            channel: b[5],
            attempts: u16at(12),
            joins: u16at(14),
            losses: u16at(16),
        })
    }

    /// A network is stored.
    pub fn network_stored(&self) -> bool {
        self.flags & 0x01 != 0
    }
    /// The join logic is enabled.
    pub fn enabled(&self) -> bool {
        self.flags & 0x02 != 0
    }
    /// A radio settings flash write is queued.
    pub fn write_pending(&self) -> bool {
        self.flags & 0x04 != 0
    }
    /// The stored network has a password.
    pub fn key_stored(&self) -> bool {
        self.flags & 0x10 != 0
    }
    /// A WIFI_SSID / WIFI_PASSPHRASE stage is open.
    pub fn stage_open(&self) -> bool {
        self.flags & 0x08 != 0
    }
}

/// RADIO.CTRL_CONFIG (GET 8 B): u8 stored bits, flags; u16 stored port (0
/// default), port in use; u8 queued bits, 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlConfig {
    pub bits: u8,
    pub flags: u8,
    pub stored_port: u16,
    pub port_in_use: u16,
    pub queued_bits: u8,
}

impl ControlConfig {
    pub const LEN: usize = 8;
    pub const UDP: u8 = 0x01;
    pub const BLE: u8 = 0x02;
    pub const OPEN: u8 = 0x04;

    pub fn decode(b: &[u8]) -> Option<ControlConfig> {
        if b.len() < Self::LEN {
            return None;
        }
        Some(ControlConfig {
            bits: b[0],
            flags: b[1],
            stored_port: u16::from_le_bytes([b[2], b[3]]),
            port_in_use: u16::from_le_bytes([b[4], b[5]]),
            queued_bits: b[6],
        })
    }

    pub fn token_provisioned(&self) -> bool {
        self.flags & 0x01 != 0
    }
    pub fn write_pending(&self) -> bool {
        self.flags & 0x02 != 0
    }
    /// The UDP service runs. Mirrors the switch: not proof the device is on a
    /// network (Windows bug 11).
    pub fn udp_live(&self) -> bool {
        self.flags & 0x04 != 0
    }
    pub fn open_live(&self) -> bool {
        self.flags & 0x08 != 0
    }
    /// The board advertises, or a Console is on it over Bluetooth.
    pub fn ble_live(&self) -> bool {
        self.flags & 0x10 != 0
    }
    pub fn ble_stored(&self) -> bool {
        self.bits & Self::BLE != 0
    }
    pub fn udp_stored(&self) -> bool {
        self.bits & Self::UDP != 0
    }
    pub fn open_stored(&self) -> bool {
        self.bits & Self::OPEN != 0
    }
    /// The switches the device will hold: a queued write's while one waits.
    pub fn bits_to_hold(&self) -> u8 {
        if self.write_pending() { self.queued_bits } else { self.bits }
    }

    /// The SET payload: bits, 0, port (0 for the default).
    pub fn payload(bits: u8, port: u16) -> [u8; 4] {
        [bits, 0, port as u8, (port >> 8) as u8]
    }
}

/// RADIO.WIFI_COUNTRY: char[2] the firmware's, char[2] in use, u8 flags.
/// Read only since firmware 1.1.7 beta 4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Country {
    pub asked: Option<String>,
    pub in_use: Option<String>,
    /// The radio refused it and uses worldwide channels only (XX).
    pub refused: bool,
    pub write_pending: bool,
}

impl Country {
    pub fn decode(b: &[u8]) -> Option<Country> {
        if b.len() < 5 {
            return None;
        }
        let code = |s: &[u8]| (s[0].is_ascii_alphabetic() && s[1].is_ascii_alphabetic()).then(|| String::from_utf8_lossy(s).to_ascii_uppercase());
        Some(Country { asked: code(&b[0..2]), in_use: code(&b[2..4]), refused: b[4] & 1 != 0, write_pending: b[4] & 2 != 0 })
    }
}

/// The countries the radio's firmware knows; XX is its worldwide set.
const COUNTRY_NAMES: &[(&str, &str)] = &[
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("BE", "Belgium"),
    ("BG", "Bulgaria"),
    ("BR", "Brazil"),
    ("CA", "Canada"),
    ("CH", "Switzerland"),
    ("CL", "Chile"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CY", "Cyprus"),
    ("CZ", "Czechia"),
    ("DE", "Germany"),
    ("DK", "Denmark"),
    ("EE", "Estonia"),
    ("ES", "Spain"),
    ("FI", "Finland"),
    ("FR", "France"),
    ("GB", "United Kingdom"),
    ("GR", "Greece"),
    ("HK", "Hong Kong"),
    ("HR", "Croatia"),
    ("HU", "Hungary"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IN", "India"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JP", "Japan"),
    ("KE", "Kenya"),
    ("KR", "South Korea"),
    ("LI", "Liechtenstein"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("MT", "Malta"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("NG", "Nigeria"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NZ", "New Zealand"),
    ("PE", "Peru"),
    ("PH", "Philippines"),
    ("PL", "Poland"),
    ("PT", "Portugal"),
    ("RO", "Romania"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SI", "Slovenia"),
    ("SK", "Slovakia"),
    ("TH", "Thailand"),
    ("TR", "Türkiye"),
    ("TW", "Taiwan"),
    ("UA", "Ukraine"),
    ("US", "United States"),
    ("XX", "Worldwide"),
    ("ZA", "South Africa"),
];

/// "Germany (DE)", or the code alone for one not in the table.
pub fn country_text(code: &str) -> String {
    match COUNTRY_NAMES.binary_search_by(|(c, _)| (*c).cmp(code)) {
        Ok(i) => format!("{} ({code})", COUNTRY_NAMES[i].1),
        Err(_) => code.to_string(),
    }
}

/// The other RADIO / SYS reads.
pub mod replies {
    /// RADIO.STATUS bytes 12..18: the radio MAC.
    pub fn mac(status: &[u8]) -> Option<String> {
        (status.len() >= 18).then(|| super::super::wire::mac_string(&status[12..18]))
    }

    pub fn normalized_mac(mac: &str) -> String {
        mac.trim().to_ascii_lowercase().replace('-', ":")
    }

    /// RADIO.WIFI_SSID GET: u8 length, SSID[32]. None when none is stored.
    pub fn ssid(b: &[u8]) -> Option<String> {
        let n = (*b.first()? as usize).min(32);
        if n == 0 || b.len() < 1 + n {
            return None;
        }
        Some(String::from_utf8_lossy(&b[1..1 + n]).into_owned())
    }

    /// RADIO.NET_STATUS: the address in use (flags bit 2), dotted.
    pub fn ip_address(b: &[u8]) -> Option<String> {
        (b.len() >= 8 && b[1] & 0x02 != 0).then(|| format!("{}.{}.{}.{}", b[4], b[5], b[6], b[7]))
    }

    /// SYS.SERIAL: ASCII, NUL padded.
    pub fn serial(b: &[u8]) -> Option<String> {
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        let s = String::from_utf8_lossy(&b[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    /// RADIO.PRESENCE byte 0: 1 when no radio is fitted.
    pub fn radio_fitted(b: &[u8]) -> Option<bool> {
        b.first().map(|&x| x != 1)
    }
}

// ═══════════════════════════════════════════════════════════════════
// Scan
// ═══════════════════════════════════════════════════════════════════

/// RADIO.WIFI_SCAN GET (16 B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanStatus {
    /// 0 idle, 1 waiting, 2 running, 3 done, 4 failed.
    pub state: u8,
    pub entries: u8,
    pub capacity: u8,
    pub flags: u8,
    pub heard: u16,
    pub dropped: u16,
    pub ms: u32,
    pub status: i32,
}

impl ScanStatus {
    pub fn decode(b: &[u8]) -> Option<ScanStatus> {
        if b.len() < 16 {
            return None;
        }
        Some(ScanStatus {
            state: b[0],
            entries: b[1],
            capacity: b[2],
            flags: b[3],
            heard: u16::from_le_bytes([b[4], b[5]]),
            dropped: u16::from_le_bytes([b[6], b[7]]),
            ms: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            status: i32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        })
    }

    pub fn running(&self) -> bool {
        matches!(self.state, 1 | 2)
    }
    pub fn done(&self) -> bool {
        self.state == 3
    }
    pub fn failed(&self) -> bool {
        self.state == 4
    }
    pub fn state_str(&self) -> &'static str {
        match self.state {
            0 => "idle",
            1 => "waiting",
            2 => "running",
            3 => "done",
            4 => "failed",
            _ => "other",
        }
    }
}

/// The SET that starts a scan (optionally for one hidden SSID), or drops the results.
pub fn scan_start(hidden_ssid: Option<&str>) -> Vec<u8> {
    let mut p = vec![1u8];
    if let Some(s) = hidden_ssid.filter(|s| !s.is_empty()) {
        p.extend(s.as_bytes().iter().take(32));
    }
    p
}

/// One network a scan heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanEntry {
    pub ssid: String,
    pub bssid: String,
    pub channel: u8,
    pub rssi: i8,
    pub security_flags: u8,
    pub cipher_flags: u8,
    pub heard: u8,
}

impl ScanEntry {
    pub fn secured(&self) -> bool {
        self.security_flags != 0
    }
}

/// RADIO.WIFI_SCAN_RESULTS: u8 total, first, count, entry size (44); entries
/// of u8 length, SSID[32], BSSID[6], channel, i8 RSSI, security, cipher, heard.
pub fn decode_scan_results(b: &[u8]) -> Option<(u8, u8, Vec<ScanEntry>)> {
    if b.len() < 4 {
        return None;
    }
    let (total, first, count, size) = (b[0], b[1], b[2] as usize, b[3] as usize);
    if size < 44 {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..count {
        let off = 4 + i * size;
        let Some(e) = b.get(off..off + 44) else { break };
        let n = (e[0] as usize).min(32);
        out.push(ScanEntry {
            ssid: String::from_utf8_lossy(&e[1..1 + n]).into_owned(),
            bssid: super::wire::mac_string(&e[33..39]),
            channel: e[39],
            rssi: e[40] as i8,
            security_flags: e[41],
            cipher_flags: e[42],
            heard: e[43],
        });
    }
    Some((total, first, out))
}

/// Merge entries by SSID (strongest first), hidden ones dropped: what the
/// join dialog lists.
pub fn scan_networks(entries: &[ScanEntry]) -> Vec<ScanEntry> {
    let mut best: Vec<ScanEntry> = Vec::new();
    for e in entries.iter().filter(|e| !e.ssid.is_empty()) {
        match best.iter_mut().find(|b| b.ssid == e.ssid) {
            Some(b) if e.rssi > b.rssi => *b = e.clone(),
            Some(_) => {}
            None => best.push(e.clone()),
        }
    }
    best.sort_by(|a, b| b.rssi.cmp(&a.rssi).then(a.ssid.cmp(&b.ssid)));
    best
}

// ═══════════════════════════════════════════════════════════════════
// The page
// ═══════════════════════════════════════════════════════════════════

/// Whether the device holds a control token, and whether this computer has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenState {
    NotSet,
    SetOnThisComputer,
    SetByAnotherComputer,
    /// Set, by whom cannot be told: the keyring is locked.
    KeyringLocked,
}

impl TokenState {
    pub fn as_str(self) -> &'static str {
        match self {
            TokenState::NotSet => "not_set",
            TokenState::SetOnThisComputer => "this_computer",
            TokenState::SetByAnotherComputer => "another_computer",
            TokenState::KeyringLocked => "keyring_locked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinStage {
    SendingNetwork,
    Saving,
    Connecting,
    WaitingForAddress,
}

impl JoinStage {
    pub fn as_str(self) -> &'static str {
        match self {
            JoinStage::SendingNetwork => "sending_network",
            JoinStage::Saving => "saving",
            JoinStage::Connecting => "connecting",
            JoinStage::WaitingForAddress => "waiting_for_address",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Secondary,
    Green,
    Yellow,
    Orange,
    Red,
}

impl Tint {
    pub fn as_str(self) -> &'static str {
        match self {
            Tint::Secondary => "secondary",
            Tint::Green => "green",
            Tint::Yellow => "yellow",
            Tint::Orange => "orange",
            Tint::Red => "red",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Network,
    Control,
    Reset,
}

impl Area {
    pub fn as_str(self) -> &'static str {
        match self {
            Area::Network => "network",
            Area::Control => "control",
            Area::Reset => "reset",
        }
    }
}

/// What Settings > Wireless shows for one device's radio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioSnapshot {
    pub serial: String,
    pub mac: String,
    pub wifi_state: JoinState,
    pub wifi_reason: JoinReason,
    /// The stored "join this network" switch (RADIO.WIFI_ENABLE).
    pub wifi_enabled: bool,
    pub ssid: Option<String>,
    /// `ssid` has a stored password.
    pub key_stored: bool,
    /// Only while joined.
    pub rssi: Option<i8>,
    pub channel: Option<u8>,
    /// Only while the device holds an address.
    pub ip_address: Option<String>,
    /// The stored UDP switch.
    pub control_enabled: bool,
    /// Wi-Fi control really works: the service runs and the device is joined
    /// with an address (Windows bug 11).
    pub control_live: bool,
    pub token_state: TokenState,
    pub port: u16,
    pub stored_port: u16,
    pub open_mode: bool,
    pub open_mode_live: bool,
    pub write_pending: bool,
    /// None when it could not be read.
    pub country: Option<Country>,
    /// The firmware has Bluetooth control (RADIO.BLE_STATUS).
    pub ble_supported: bool,
    pub ble_enabled: bool,
    pub ble_live: bool,
    /// The address it advertises at, once it has made one.
    pub ble_address: Option<String>,
}

impl RadioSnapshot {
    pub fn to_json(&self) -> Value {
        let (status, tint) = network_status(self);
        let (pill_word, pill_tint) = pill(self.control_live, self.control_enabled);
        let (token_text, token_tint) = token_text(self.token_state, self.open_mode);
        let (ble_word, ble_tint) = pill(self.ble_live, self.ble_enabled);
        let open = open_mode_copy(self.control_enabled, self.ble_enabled);
        json!({
            "serial": self.serial,
            "mac": self.mac,
            "wifi_state": self.wifi_state.as_str(),
            "wifi_reason": self.wifi_reason.text(),
            "wifi_enabled": self.wifi_enabled,
            "ssid": self.ssid,
            "key_stored": self.key_stored,
            "rssi": self.rssi,
            "channel": self.channel,
            "ip": self.ip_address,
            "control_enabled": self.control_enabled,
            "control_live": self.control_live,
            "token_state": self.token_state.as_str(),
            "port": self.port,
            "stored_port": self.stored_port,
            "port_text": port_text(self.port, self.stored_port),
            "open_mode": self.open_mode,
            "open_mode_live": self.open_mode_live,
            "write_pending": self.write_pending,
            "country": self.country.as_ref().and_then(|c| c.in_use.as_ref().map(|code| json!({
                "in_use": code, "name": country_text(code), "refused": c.refused,
                "caption": if c.refused { COUNTRY_REFUSED_NOTE } else { COUNTRY_CAPTION },
            }))),
            "ble_supported": self.ble_supported,
            "ble_enabled": self.ble_enabled,
            "ble_live": self.ble_live,
            "ble_pill": ble_word,
            "ble_pill_tint": ble_tint.as_str(),
            "open_mode_title": open.title,
            "open_mode_caption": open.caption,
            "open_mode_alert_title": open.alert_title,
            "open_mode_alert_message": open.alert_message,
            "network_status": status,
            "network_tint": tint.as_str(),
            "network_button": network_button(self.ssid.as_deref(), false),
            "pill": pill_word,
            "pill_tint": pill_tint.as_str(),
            "control_warning": control_warning(self.control_enabled, self.control_live, self.wifi_state),
            "token_text": token_text,
            "token_tint": token_tint.as_str(),
            "token_button": token_button(self.token_state),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    WrongPassphrase,
    NetworkNotFound,
    NoAddress,
    JoinFailed,
    RadioAbsent,
    TokenUnknownHere,
    DeviceRefused,
    TimedOut,
    NotOverUsb,
    InvalidSsid,
    InvalidPassphrase,
    InvalidPort,
    TokenStoreUnavailable,
    /// The device went away before the action finished.
    Disconnected,
    /// Accepted, but the flash write was still queued at the deadline.
    StillSaving,
    /// "Join this network" is off: the device will not try.
    WifiOff,
    /// Replacing another computer's token needs the person's say-so.
    NeedsConfirmation,
    BluetoothUnsupported,
}

impl ErrorKind {
    pub fn code(self) -> &'static str {
        use ErrorKind::*;
        match self {
            WrongPassphrase => "wrong_passphrase",
            NetworkNotFound => "network_not_found",
            NoAddress => "no_address",
            JoinFailed => "join_failed",
            RadioAbsent => "radio_absent",
            TokenUnknownHere => "token_unknown_here",
            DeviceRefused => "device_refused",
            TimedOut => "timed_out",
            NotOverUsb => "not_over_usb",
            InvalidSsid => "invalid_ssid",
            InvalidPassphrase => "invalid_passphrase",
            InvalidPort => "invalid_port",
            TokenStoreUnavailable => "token_store_unavailable",
            Disconnected => "disconnected",
            StillSaving => "still_saving",
            WifiOff => "wifi_off",
            NeedsConfirmation => "needs_confirmation",
            BluetoothUnsupported => "bluetooth_unsupported",
        }
    }
}

/// Why a Wireless action failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: ErrorKind,
    pub join_reason: JoinReason,
    pub status: Option<VcStatus>,
}

impl Failure {
    pub fn of(kind: ErrorKind) -> Failure {
        Failure { kind, join_reason: JoinReason::None, status: None }
    }

    /// A command that failed with `s` (macOS `WiFiAdoptionError.from(status)`).
    pub fn from_status(s: VcStatus) -> Failure {
        let kind = match s {
            VcStatus::VcUnknown | VcStatus::VcUnsupported => ErrorKind::RadioAbsent,
            VcStatus::Timeout => ErrorKind::TimedOut,
            VcStatus::NoDevice => ErrorKind::Disconnected,
            VcStatus::VcBlocked => ErrorKind::NotOverUsb,
            _ => ErrorKind::DeviceRefused,
        };
        Failure { kind, join_reason: JoinReason::None, status: Some(s) }
    }

    pub fn user_message(&self) -> String {
        use ErrorKind::*;
        match self.kind {
            WrongPassphrase => "The network rejected the passphrase. Check it and try again.".into(),
            NetworkNotFound => "The device could not find that network. Check the name and that it is in range.".into(),
            NoAddress => "The device joined the network but did not get an address from it.".into(),
            JoinFailed => format!("The device could not join the network ({}).", self.join_reason.text()),
            RadioAbsent => "This device has no Wi-Fi radio, or its firmware was built without one.".into(),
            TokenUnknownHere => "Wi-Fi control on this device was set up from another computer. Replace its access token to control it from this computer.".into(),
            DeviceRefused => format!("The device refused the change: {}.", self.status.map(|s| s.reason()).unwrap_or("status unknown")),
            TimedOut => "The device did not finish in time. Try again.".into(),
            NotOverUsb => NOT_OVER_USB_WIFI_BANNER.into(),
            InvalidSsid => "A network name is 1 to 32 bytes long.".into(),
            InvalidPassphrase => "A passphrase is 8 to 63 characters (letters, digits, spaces and symbols), or 64 hexadecimal digits.".into(),
            InvalidPort => "The port must be 1024 or above.".into(),
            TokenStoreUnavailable => "The access token could not be saved on this computer.".into(),
            Disconnected => "The device was disconnected before the change finished. Reconnect it over USB and check this page.".into(),
            StillSaving => "The device is still saving. Check this page again in a moment.".into(),
            WifiOff => "The network was saved, but Join this network is off, so the device will not join it. Turn it on to connect.".into(),
            NeedsConfirmation => REGENERATE_MESSAGE.into(),
            BluetoothUnsupported => "This device's firmware does not offer Bluetooth control.".into(),
        }
    }

    /// The red line, its tooltip, and the section it shows under.
    pub fn line(&self, last_action: Area, ssid: Option<&str>) -> (String, Option<String>, Area) {
        let name = ssid.unwrap_or("The network");
        use ErrorKind::*;
        match self.kind {
            WrongPassphrase => ("The password was not accepted. Check it and try again.".into(), None, Area::Network),
            NetworkNotFound => (format!("{name} was not found. Check the name and that the network is in range."), None, Area::Network),
            NoAddress => (format!("Joined {name} but the router gave no address. Check that DHCP is on."), None, Area::Network),
            JoinFailed => (format!("Could not join {name}."), Some(self.join_reason.text()), Area::Network),
            InvalidSsid | InvalidPassphrase => (self.user_message(), None, Area::Network),
            TokenUnknownHere | TokenStoreUnavailable | InvalidPort | NeedsConfirmation | BluetoothUnsupported => (self.user_message(), None, Area::Control),
            _ => (self.user_message(), None, last_action),
        }
    }

    pub fn to_json(&self, last_action: Area, ssid: Option<&str>) -> Value {
        let (line, tip, area) = self.line(last_action, ssid);
        json!({
            "code": self.kind.code(),
            "message": self.user_message(),
            "line": line,
            "tooltip": tip,
            "area": area.as_str(),
            "status": self.status.map(|s| s as u8),
        })
    }
}

// ── Copy ──

pub(crate) const PAGE_TITLE: &str = "Wi-Fi";
pub(crate) const NETWORK_SECTION: &str = "Wi-Fi Network";
pub(crate) const CONTROL_SECTION: &str = "Wi-Fi Control";
/// Where the firmware has Bluetooth control too.
pub(crate) const WIRELESS_CONTROL_SECTION: &str = "Wireless Control";
pub(crate) const COUNTRY_CAPTION: &str = "Built into the firmware. Sets the channels the radio may use.";
pub(crate) const COUNTRY_REFUSED_NOTE: &str =
    "The radio refused the firmware's country, so it uses worldwide channels only. Networks on some channels may not be found.";
pub(crate) const OVER_BLUETOOTH_BANNER: &str =
    "Connect the device over USB to change wireless settings. Changes made over Bluetooth could cut off the connection they travel on.";
pub(crate) const NOT_OVER_USB_BANNER: &str = "Connect the device over USB to change its wireless settings.";
pub(crate) const NOT_OVER_USB_WIFI_BANNER: &str = "Connect the device over USB to change its Wi-Fi settings.";
pub(crate) const BLE_TITLE: &str = "Enable Bluetooth Control";
pub(crate) const BLE_DETAIL: &str = "Lets this computer control the device over Bluetooth when USB and Wi-Fi are out of reach.";
pub(crate) const HOST_BLUETOOTH_OFF: &str = "Bluetooth is off on this computer.";
pub(crate) const HOST_BLUETOOTH_DENIED: &str = "Console is not allowed to use Bluetooth on this computer.";
pub(crate) const HOST_BLUETOOTH_NONE: &str = "This computer has no Bluetooth LE. Console uses USB and Wi-Fi.";
pub(crate) const OVER_WIFI_BANNER: &str =
    "Connect the device over USB to change wireless settings. Changes made over Wi-Fi could cut off the connection they travel on.";
pub(crate) const RADIO_ABSENT_TEXT: &str = "The radio did not start. Restart the device; if this persists, reinstall the firmware.";
pub(crate) const FOOTER: &str =
    "Wireless settings change only over USB. Over Wi-Fi or Bluetooth this page is read-only, so a setting can never cut off the link it travels on.";
pub(crate) const WIRED_ONLY_HELP: &str = "Available over USB only.";
pub(crate) const WIRED_ONLY_SECTION_CAPTION: &str = "Connect over USB to change these settings.";
pub(crate) const FIRMWARE_OVER_WIFI_HELP: &str = "Connect the device over USB to install firmware.";
pub(crate) const NOT_SET: &str = "Not set";
pub(crate) const CONNECTED_OVER_WIFI: &str = "Connected over Wi-Fi";
pub(crate) const JOIN_SWITCH_TITLE: &str = "Join This Network";
pub(crate) const JOIN_SWITCH_DETAIL: &str = "Off keeps the network stored but leaves Wi-Fi idle.";
pub(crate) const CONTROL_TITLE: &str = "Enable Wi-Fi Control";
pub(crate) const CONTROL_DETAIL: &str = "Lets this computer control the device over Wi-Fi.";
pub(crate) const CONTROL_INACTIVE_UNTIL_JOINED: &str = "Inactive until the device joins a network.";
pub(crate) const OPEN_MODE_TITLE: &str = "Allow Any Console on This Network";
pub(crate) const OPEN_MODE_CAPTION: &str = "No access token is needed, so anything on this network can control this DSPi.";
pub(crate) const TOKEN_TITLE: &str = "Access Token";
pub(crate) const TOKEN_KEYRING_LOCKED: &str = "Set. Your keyring is locked, so Console cannot tell by which computer.";
pub(crate) const TOKEN_SET_HERE: &str = "Set on this computer";
pub(crate) const TOKEN_SET_ELSEWHERE: &str =
    "Set by another computer. Regenerate to control it from this computer; the other computer then loses access.";
pub(crate) const TOKEN_OPEN_TEXT: &str = "Not needed while any Console is allowed";
pub(crate) const TOKEN_KEPT_TEXT: &str = "Set on this computer. Not needed while any Console is allowed.";
pub(crate) const PORT_TITLE: &str = "Port";
pub(crate) const PORT_DETAIL: &str = "UDP port the device listens on.";
pub(crate) const RESET_TITLE: &str = "Reset Wireless Settings";
pub(crate) const RESET_DETAIL: &str = "Removes the network, turns off Wi-Fi control and the Bluetooth input, and forgets every Bluetooth pairing.";
pub(crate) const RESET_DETAIL_BLE: &str = "Removes the network, the access token and every Bluetooth pairing, and turns off Wi-Fi control, Bluetooth control and the Bluetooth input.";
pub(crate) const RESET_BUTTON: &str = "Reset...";
pub(crate) const SAVED_TO_DEVICE: &str = "Saved to the device";
pub(crate) const SAVING_TO_DEVICE: &str = "Saving to the device...";
pub(crate) const RESET_DONE: &str = "Wireless settings reset";
pub(crate) const REGENERATE_TITLE: &str = "Replace the access token?";
pub(crate) const REGENERATE_MESSAGE: &str =
    "Any other computer using the current token loses Wi-Fi access to this device until it is set up again over USB.";
pub(crate) const REGENERATE_ACTION: &str = "Replace";
pub(crate) const OPEN_MODE_ALERT_TITLE: &str = "Allow any Console on this network?";
pub(crate) const OPEN_MODE_ALERT_ACTION: &str = "Allow";
pub(crate) const RESET_ALERT_TITLE: &str = "Reset wireless settings?";
pub(crate) const RESET_ALERT_MESSAGE: &str = "This removes the stored Wi-Fi network, turns off Wi-Fi control and the Bluetooth input, and forgets every Bluetooth pairing.\n\nThis computer can no longer reach this DSPi over Wi-Fi until Wi-Fi control is turned on again over USB. Each Bluetooth device must also forget this DSPi in its own Bluetooth settings before it can pair again.";
pub(crate) const RESET_ALERT_MESSAGE_BLE: &str = "This removes the stored Wi-Fi network, the access token and every Bluetooth pairing, and turns off Wi-Fi control, Bluetooth control and the Bluetooth input.\n\nThis computer can no longer reach this DSPi over Wi-Fi or Bluetooth until control is turned on again over USB. Once it is, any Console is allowed until the access token is required again. Each device that was paired must also forget this DSPi in its own Bluetooth settings before it can pair again.";
pub(crate) const RESET_ALERT_ACTION: &str = "Reset";
pub(crate) const JOIN_TITLE: &str = "Join a Wi-Fi Network";
pub(crate) const JOIN_ACTION: &str = "Join";
pub(crate) const FORGET_NETWORK_ACTION: &str = "Forget Network";

/// The whole copy table, for the UI.
pub fn copy_json() -> Value {
    let pairs: Vec<(&str, Value)> = vec![
        ("page_title", json!(PAGE_TITLE)),
        ("network_section", json!(NETWORK_SECTION)),
        ("control_section", json!(CONTROL_SECTION)),
        ("wireless_control_section", json!(WIRELESS_CONTROL_SECTION)),
        ("over_wifi_banner", json!(OVER_WIFI_BANNER)),
        ("over_bluetooth_banner", json!(OVER_BLUETOOTH_BANNER)),
        ("not_over_usb_banner", json!(NOT_OVER_USB_BANNER)),
        ("not_over_usb_wifi_banner", json!(NOT_OVER_USB_WIFI_BANNER)),
        ("ble_title", json!(BLE_TITLE)),
        ("ble_detail", json!(BLE_DETAIL)),
        ("host_bluetooth_off", json!(HOST_BLUETOOTH_OFF)),
        ("host_bluetooth_denied", json!(HOST_BLUETOOTH_DENIED)),
        ("host_bluetooth_none", json!(HOST_BLUETOOTH_NONE)),
        ("radio_absent", json!(RADIO_ABSENT_TEXT)),
        ("footer", json!(FOOTER)),
        ("wired_only_help", json!(WIRED_ONLY_HELP)),
        ("wired_only_section_caption", json!(WIRED_ONLY_SECTION_CAPTION)),
        ("firmware_over_wifi_help", json!(FIRMWARE_OVER_WIFI_HELP)),
        ("not_set", json!(NOT_SET)),
        ("token_unknown_here", json!(Failure::of(ErrorKind::TokenUnknownHere).user_message())),
        ("connected_over_wifi", json!(CONNECTED_OVER_WIFI)),
        ("join_switch_title", json!(JOIN_SWITCH_TITLE)),
        ("join_switch_detail", json!(JOIN_SWITCH_DETAIL)),
        ("control_title", json!(CONTROL_TITLE)),
        ("control_detail", json!(CONTROL_DETAIL)),
        ("token_title", json!(TOKEN_TITLE)),
        ("port_title", json!(PORT_TITLE)),
        ("port_detail", json!(PORT_DETAIL)),
        ("reset_title", json!(RESET_TITLE)),
        ("reset_detail", json!(RESET_DETAIL)),
        ("reset_detail_ble", json!(RESET_DETAIL_BLE)),
        ("reset_button", json!(RESET_BUTTON)),
        ("saved", json!(SAVED_TO_DEVICE)),
        ("saving", json!(SAVING_TO_DEVICE)),
        ("reset_done", json!(RESET_DONE)),
        ("regenerate_title", json!(REGENERATE_TITLE)),
        ("regenerate_message", json!(REGENERATE_MESSAGE)),
        ("regenerate_action", json!(REGENERATE_ACTION)),
        ("open_mode_alert_action", json!(OPEN_MODE_ALERT_ACTION)),
        ("reset_alert_title", json!(RESET_ALERT_TITLE)),
        ("reset_alert_message", json!(RESET_ALERT_MESSAGE)),
        ("reset_alert_message_ble", json!(RESET_ALERT_MESSAGE_BLE)),
        ("reset_alert_action", json!(RESET_ALERT_ACTION)),
        ("join_title", json!(JOIN_TITLE)),
        ("join_action", json!(JOIN_ACTION)),
        ("forget_network_action", json!(FORGET_NETWORK_ACTION)),
        ("security_choices", json!(SECURITY_CHOICES.iter().map(|(v, l)| json!({"value": *v as u8, "label": l})).collect::<Vec<_>>())),
        ("bluetooth", json!(bluetooth::copy_json())),
        ("wifi_inputs", super::sources::copy_json()),
    ];
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

// ── Wording rules ──

/// good at -60 dBm or better, fair -61 to -72, weak below.
pub fn signal_word(rssi: i32) -> &'static str {
    if rssi >= -60 {
        "good"
    } else if rssi >= -72 {
        "fair"
    } else {
        "weak"
    }
}

pub fn joining_text(stage: JoinStage, ssid: Option<&str>) -> String {
    match stage {
        JoinStage::SendingNetwork => "Sending the network...".into(),
        JoinStage::Saving => SAVING_TO_DEVICE.into(),
        JoinStage::Connecting | JoinStage::WaitingForAddress => format!("Connecting to {}...", ssid.unwrap_or("the network")),
    }
}

/// The Network row's status line.
pub fn network_status(s: &RadioSnapshot) -> (String, Tint) {
    let Some(ssid) = &s.ssid else { return (NOT_SET.into(), Tint::Secondary) };
    if !s.wifi_enabled {
        return ("Wi-Fi is off. The device will not join any network.".into(), Tint::Secondary);
    }
    match s.wifi_state {
        JoinState::Joined => {
            if s.ip_address.is_none() {
                return ("Connected, waiting for an address from the router".into(), Tint::Orange);
            }
            let mut t = "Connected".to_string();
            if let Some(r) = s.rssi {
                t += &format!(", signal {} ({r} dBm)", signal_word(r as i32));
            }
            if let Some(c) = s.channel {
                t += &format!(", channel {c}");
            }
            (t, Tint::Secondary)
        }
        JoinState::Joining | JoinState::WaitRadio => (format!("Connecting to {ssid}..."), Tint::Secondary),
        JoinState::RetryWait => (format!("Retrying {ssid}: {}", s.wifi_reason.text()), Tint::Orange),
        JoinState::Failed => (format!("Could not join {ssid} ({}).", s.wifi_reason.text()), Tint::Red),
        _ => (ssid.clone(), Tint::Secondary),
    }
}

pub fn network_button(ssid: Option<&str>, reached_over_wifi: bool) -> &'static str {
    if ssid.is_none() && !reached_over_wifi { "Choose..." } else { "Change..." }
}

/// The Wi-Fi Control pill. `live` must be the snapshot's `control_live`
/// (service running, joined, with an address): Windows bug 11 showed Active
/// from CTRL_CONFIG's flag alone, which only mirrors the switch.
pub fn pill(live: bool, config_enabled: bool) -> (&'static str, Tint) {
    if live {
        ("Active", Tint::Green)
    } else if config_enabled {
        ("Inactive", Tint::Orange)
    } else {
        ("Disabled", Tint::Secondary)
    }
}

pub fn control_warning(enabled: bool, live: bool, state: JoinState) -> Option<&'static str> {
    (enabled && !live && state != JoinState::Joined).then_some(CONTROL_INACTIVE_UNTIL_JOINED)
}

/// Copy for the open-mode row and its alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenModeCopy {
    pub title: &'static str,
    pub caption: &'static str,
    pub alert_title: &'static str,
    pub alert_message: String,
}

/// Open mode covers every control link that is on.
pub fn open_mode_copy(wifi: bool, ble: bool) -> OpenModeCopy {
    let (title, caption, alert_title, who) = match (wifi, ble) {
        (false, true) => (
            "Allow Any Console Over Bluetooth",
            "No access token is needed, so anything in Bluetooth range can control this DSPi.",
            "Allow any Console over Bluetooth?",
            "in Bluetooth range",
        ),
        (true, true) => (
            "Allow Any Console Over Wi-Fi or Bluetooth",
            "No access token is needed, so anything on this network or in Bluetooth range can control this DSPi.",
            "Allow any Console over Wi-Fi or Bluetooth?",
            "on this network or in Bluetooth range",
        ),
        _ => (OPEN_MODE_TITLE, OPEN_MODE_CAPTION, OPEN_MODE_ALERT_TITLE, "on this network"),
    };
    OpenModeCopy {
        title,
        caption,
        alert_title,
        alert_message: format!("Any computer or app {who} can then control this DSPi without an access token. Only one can control it at a time, and any of them can take control from another.\n\nTurn this off to require the access token again."),
    }
}

pub fn token_text(state: TokenState, open_mode: bool) -> (&'static str, Tint) {
    if open_mode && state != TokenState::SetOnThisComputer {
        return (TOKEN_OPEN_TEXT, Tint::Secondary);
    }
    match state {
        TokenState::SetOnThisComputer => (if open_mode { TOKEN_KEPT_TEXT } else { TOKEN_SET_HERE }, Tint::Secondary),
        TokenState::SetByAnotherComputer => (TOKEN_SET_ELSEWHERE, Tint::Orange),
        TokenState::KeyringLocked => (TOKEN_KEYRING_LOCKED, Tint::Orange),
        TokenState::NotSet => (NOT_SET, Tint::Secondary),
    }
}

pub fn token_button(state: TokenState) -> &'static str {
    if state == TokenState::NotSet { "Set Up" } else { "Regenerate" }
}

pub fn port_text(port: u16, stored_port: u16) -> String {
    let p = if port != 0 { port } else { super::wire::DEFAULT_PORT };
    if stored_port == 0 { format!("{p} (default)") } else { p.to_string() }
}

// ── Join dialog validation (firmware wifi_creds_check) ──

/// Why the join dialog's values cannot be sent, or None when they can.
pub fn validate_join(ssid: &str, password: &str, security: Security) -> Option<ErrorKind> {
    let n = ssid.len();
    if !(1..=32).contains(&n) {
        return Some(ErrorKind::InvalidSsid);
    }
    if security != Security::Open && !passphrase_ok(password, security) {
        return Some(ErrorKind::InvalidPassphrase);
    }
    None
}

fn passphrase_ok(p: &str, security: Security) -> bool {
    if p.is_empty() {
        return security == Security::Auto;
    }
    let n = p.chars().count();
    if (8..=63).contains(&n) {
        return p.chars().all(|c| (' '..='~').contains(&c));
    }
    // 64 hex digits become a PMK, which only WPA2 (or Automatic) can use.
    n == 64 && p.chars().all(|c| c.is_ascii_hexdigit()) && matches!(security, Security::Auto | Security::Wpa2)
}

/// The security byte to commit. Automatic with no password: the firmware
/// keeps the stored key whatever the network, so that is only asked for when
/// `stored` says this very network has one (its security; joining it again
/// must not lose its password), and any other goes as None (open).
pub fn commit_security(security: Security, password: &str, stored: Option<Security>) -> Security {
    if security == Security::Auto && password.is_empty() { stored.unwrap_or(Security::Open) } else { security }
}

// ═══════════════════════════════════════════════════════════════════
// Presence gate
// ═══════════════════════════════════════════════════════════════════

/// Whether the board has a working radio: it implements RADIO.PRESENCE (a
/// radio build) and PRESENCE does not say "no radio fitted". Every 1.1.7
/// board has the RADIO page, even a plain Pico, so the page alone proves
/// nothing.
pub fn radio_present(dev: &Device) -> bool {
    radio_presence(dev).unwrap_or(false)
}

/// [`radio_present`], with a read that failed told apart from the answer no.
pub fn radio_presence(dev: &Device) -> Result<bool, VcStatus> {
    if dev.implements(&vc::RADIO::PRESENCE) == Some(false) {
        return Ok(false);
    }
    match dev.get(&vc::RADIO::PRESENCE, 0) {
        Ok(b) => replies::radio_fitted(&b).ok_or(VcStatus::VcLength),
        Err(e) => match e.status() {
            Some(VcStatus::VcUnknown | VcStatus::VcUnsupported) => Ok(false),
            s => Err(s.unwrap_or(VcStatus::VcLength)),
        },
    }
}

// ═══════════════════════════════════════════════════════════════════
// Bluetooth
// ═══════════════════════════════════════════════════════════════════

pub mod bluetooth {
    use serde_json::{json, Value};

    use super::Tint;
    use crate::wifi::sources::Row;

    /// INPUT.SOURCE value of the Bluetooth sink.
    pub const INPUT_SOURCE: u8 = 7;
    /// RADIO.WIFI_FORGET scopes.
    pub const FORGET_NETWORK: u8 = 0;
    pub const FORGET_EVERYTHING: u8 = 1;
    pub const FORGET_PAIRINGS: u8 = 2;

    pub const INPUT_SOURCE_HOLDS_MESSAGE: &str = "Bluetooth is the input source. Choose another source before turning this input off.";
    /// macOS `DSPViewModel.bluetoothSourceOffMessage` (Bluetooth is on the
    /// Inputs page, as on macOS; Windows has its own page).
    pub const SOURCE_OFF_MESSAGE: &str = "Bluetooth input is off. Turn it on in Settings > Inputs.";
    pub const ENABLE_CAPTION: &str = "Lets Bluetooth devices play audio to this DSPi. Turn it on, then choose Bluetooth as the input source.";
    pub const AUTO_SWITCH_DETAIL: &str = "Reachable while another input is selected. A device that starts playing takes the input, and the previous input comes back when it disconnects.";
    pub const MEMORY_HELD_TEXT: &str = "Inactive while the current input source or AirPlay needs its memory. Choosing Bluetooth as the source starts it.";
    pub const REACHABLE_TEXT: &str = "Reachable while another input is selected";
    pub const SAVING_TEXT: &str = "Saving to the device...";
    pub const UPDATE_TITLE: &str = "Firmware Update Needed";
    pub const UPDATE_NOTE: &str = "Update the firmware to change Bluetooth input settings.";
    pub const FOOTER: &str = "Devices pair with this DSPi as a Bluetooth speaker. These settings change only over USB.";
    pub const USB_ONLY_CAPTION: &str = "Connect over USB to change these settings.";
    pub const PAIRINGS_FORGOTTEN: &str = "Pairings forgotten. On each device, forget this DSPi before pairing it again.";
    pub const FORGET_TITLE: &str = "Forget all Bluetooth pairings?";
    pub const FORGET_MESSAGE: &str = "Every paired device is removed from this DSPi, and a device connected now is disconnected. Before a device can pair again, forget this DSPi in that device's Bluetooth settings.";
    pub const FORGET_ACTION: &str = "Forget Pairings";

    pub fn copy_json() -> Value {
        json!({
            "input_source_holds": INPUT_SOURCE_HOLDS_MESSAGE, "source_off": SOURCE_OFF_MESSAGE,
            "enable_caption": ENABLE_CAPTION, "auto_switch_detail": AUTO_SWITCH_DETAIL,
            "memory_held": MEMORY_HELD_TEXT, "footer": FOOTER, "usb_only_caption": USB_ONLY_CAPTION,
            "saving": SAVING_TEXT, "update_title": UPDATE_TITLE, "update_note": UPDATE_NOTE,
            "pairings_forgotten": PAIRINGS_FORGOTTEN, "forget_title": FORGET_TITLE,
            "forget_message": FORGET_MESSAGE, "forget_action": FORGET_ACTION,
        })
    }

    pub fn paired_text(bonds: u32) -> String {
        match bonds {
            0 => "No devices paired".into(),
            1 => "1 device paired".into(),
            n => format!("{n} devices paired"),
        }
    }

    pub fn can_forget_pairings(bonds: u32, locked: bool) -> bool {
        bonds > 0 && !locked
    }

    /// The Bluetooth settings of RADIO.WL_SOURCES. Unknown bits are written back as read: the device
    /// stored them, and dropping them would undo another host's setting.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Config {
        pub sink: bool,
        pub discoverable: bool,
        pub connectable: bool,
        pub auto_switch: bool,
        pub other_bits: u8,
    }

    impl Config {
        const KNOWN: u8 = 0x0F;

        pub fn from_raw(raw: u8) -> Config {
            Config {
                sink: raw & 0x01 != 0,
                discoverable: raw & 0x02 != 0,
                connectable: raw & 0x04 != 0,
                auto_switch: raw & 0x08 != 0,
                other_bits: raw & !Self::KNOWN,
            }
        }

        pub fn raw(&self) -> u8 {
            self.sink as u8 | (self.discoverable as u8) << 1 | (self.connectable as u8) << 2 | (self.auto_switch as u8) << 3 | self.other_bits
        }

        pub fn to_json(&self) -> Value {
            json!({"sink": self.sink, "discoverable": self.discoverable, "connectable": self.connectable,
                   "auto_switch": self.auto_switch, "raw": self.raw()})
        }
    }

    /// From RADIO.BT_AUDIO_STATUS: byte 0, bonds at 25, the playout from 168.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Live {
        pub on: bool,
        pub device_connected: bool,
        pub memory_held_elsewhere: bool,
        pub bonds: u32,
        pub is_input_source: bool,
        pub playing: bool,
        pub rate_hz: u32,
    }

    impl Live {
        pub fn from_status(b: &[u8]) -> Option<Live> {
            if b.len() <= 25 {
                return None;
            }
            let mut l = Live {
                on: b[0] & 0x01 != 0,
                device_connected: b[0] & 0x08 != 0,
                memory_held_elsewhere: b[0] & 0x40 != 0,
                bonds: b[25] as u32,
                ..Live::default()
            };
            if b.len() >= 232 {
                l.is_input_source = b[169] & 0x01 != 0;
                l.playing = b[169] & 0x02 != 0;
                l.rate_hz = u32::from_le_bytes([b[228], b[229], b[230], b[231]]);
            }
            Some(l)
        }

        /// The status pill; while Bluetooth is the source, its playout. `row`
        /// adds why it is the source and whether another input leaves it
        /// reachable.
        pub fn pill(&self, row: Option<&Row>) -> (&'static str, Tint, Option<String>) {
            if self.is_input_source {
                let source = if row.is_some_and(|r| r.return_armed()) { "Switched here automatically" } else { "Input source" };
                if !self.playing {
                    return ("Waiting", Tint::Yellow, Some(format!("{source}, no audio yet")));
                }
                let rate = if self.rate_hz > 0 { format!(", {:.1} kHz", self.rate_hz as f64 / 1000.0) } else { String::new() };
                return ("Playing", Tint::Green, Some(format!("{source}{rate}")));
            }
            let reachable = row.filter(|r| r.reachable() && r.auto_switch()).map(|_| REACHABLE_TEXT.to_string());
            if self.on && !self.memory_held_elsewhere { ("Active", Tint::Green, reachable) } else { ("Inactive", Tint::Orange, reachable) }
        }

        pub fn to_json(&self, row: Option<&Row>) -> Value {
            let (word, tint, detail) = self.pill(row);
            json!({
                "on": self.on, "device_connected": self.device_connected, "memory_held": self.memory_held_elsewhere,
                "bonds": self.bonds, "paired_text": paired_text(self.bonds), "is_input_source": self.is_input_source,
                "playing": self.playing, "rate_hz": self.rate_hz, "pill": word, "pill_tint": tint.as_str(), "pill_detail": detail,
                "can_forget": can_forget_pairings(self.bonds, false),
            })
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// Radio notifications (0x12–0x14)
// ═══════════════════════════════════════════════════════════════════

pub(crate) const NOTIFY_RADIO: u8 = 0x12;
pub(crate) const NOTIFY_BT_STATE: u8 = 0x13;
pub(crate) const NOTIFY_BT_NOW_PLAYING: u8 = 0x14;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioNotification {
    /// The radio link changed (subsystem 0 = Wi-Fi): re-read WIFI_STATUS.
    Radio { subsystem: u8, state: JoinState, reason: JoinReason },
    /// Bluetooth changed: link bits (1 connected, 2 streaming, 4 AVRCP,
    /// 8 return armed), play state 0–3, moved flags, the input to return to.
    BtState { connected: bool, streaming: bool, avrcp: bool, return_armed: bool, play: u8, moved: u8, return_input: Option<u8> },
    /// Now-playing text changed: re-read RADIO.BT_NOW_PLAYING.
    BtNowPlaying { changes: u8 },
}

impl RadioNotification {
    pub fn decode(p: &[u8]) -> Option<RadioNotification> {
        if p.len() < 8 || p[0] != 0x02 {
            return None;
        }
        Some(match p[1] {
            NOTIFY_RADIO => RadioNotification::Radio { subsystem: p[4], state: JoinState::from_u8(p[5]), reason: JoinReason::from_u8(p[6]) },
            NOTIFY_BT_STATE => RadioNotification::BtState {
                connected: p[4] & 1 != 0,
                streaming: p[4] & 2 != 0,
                avrcp: p[4] & 4 != 0,
                return_armed: p[4] & 8 != 0,
                play: p[5],
                moved: p[6],
                return_input: (p[7] != 0xFF).then_some(p[7]),
            },
            NOTIFY_BT_NOW_PLAYING => RadioNotification::BtNowPlaying { changes: p[4] },
            _ => return None,
        })
    }

    pub fn to_json(&self) -> Value {
        match self {
            RadioNotification::Radio { subsystem, state, reason } => {
                json!({"event": "radio", "subsystem": subsystem, "state": state.as_str(), "reason": reason.text()})
            }
            RadioNotification::BtState { connected, streaming, avrcp, return_armed, play, moved, return_input } => json!({
                "event": "bt_state", "connected": connected, "streaming": streaming, "avrcp": avrcp,
                "return_armed": return_armed, "play": play, "moved": moved, "return_input": return_input,
            }),
            RadioNotification::BtNowPlaying { changes } => json!({"event": "bt_now_playing", "changes": changes}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::bluetooth::{Config, Live};
    use super::*;

    fn wifi_status(state: u8, reason: u8, flags: u8, rssi: i8, attempts: u16, joins: u16) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        b[0] = state;
        b[1] = reason;
        b[3] = flags;
        b[4] = rssi as u8;
        b[5] = 6;
        b[12..14].copy_from_slice(&attempts.to_le_bytes());
        b[14..16].copy_from_slice(&joins.to_le_bytes());
        b
    }

    #[test]
    fn wifi_status_decodes() {
        let s = WifiStatus::decode(&wifi_status(3, 0, 0x07, -55, 2, 9)).unwrap();
        assert_eq!(s.state, JoinState::Joined);
        assert_eq!((s.rssi, s.channel, s.attempts, s.joins), (-55, 6, 2, 9));
        assert!(s.network_stored() && s.enabled() && s.write_pending() && !s.stage_open());
        assert!(WifiStatus::decode(&[0; 39]).is_none());
    }

    #[test]
    fn control_config_decodes_and_encodes() {
        let c = ControlConfig::decode(&[0x05, 0x0D, 0, 0, 0xC3, 0xAA, 0x01, 0]).unwrap();
        assert!(c.udp_stored() && c.open_stored() && c.token_provisioned() && c.udp_live() && c.open_live());
        assert_eq!(c.port_in_use, 43715);
        assert_eq!(c.bits_to_hold(), 0x05);
        assert_eq!(ControlConfig::payload(0x01, 50000), [1, 0, 0x50, 0xC3]);
        let q = ControlConfig::decode(&[0x01, 0x02, 0, 0, 0, 0, 0x05, 0]).unwrap();
        assert_eq!(q.bits_to_hold(), 0x05);
    }

    #[test]
    fn replies_decode() {
        let mut st = vec![0u8; 32];
        st[12..18].copy_from_slice(&[0x28, 0xCD, 0xC1, 1, 2, 3]);
        assert_eq!(replies::mac(&st).as_deref(), Some("28:cd:c1:01:02:03"));
        assert_eq!(replies::ssid(&[4, b'h', b'o', b'm', b'e', 0, 0]).as_deref(), Some("home"));
        assert_eq!(replies::ssid(&[0; 33]), None);
        let mut net = vec![0u8; 68];
        net[1] = 0x03;
        net[4..8].copy_from_slice(&[192, 168, 1, 40]);
        assert_eq!(replies::ip_address(&net).as_deref(), Some("192.168.1.40"));
        net[1] = 0x01;
        assert_eq!(replies::ip_address(&net), None);
        assert_eq!(replies::serial(b"ABC\0\0").as_deref(), Some("ABC"));
        assert_eq!(replies::radio_fitted(&[1, 0, 0, 0]), Some(false));
        assert_eq!(replies::radio_fitted(&[0, 2, 0, 0]), Some(true));
        assert_eq!(replies::normalized_mac(" 28-CD-C1-01-02-03 "), "28:cd:c1:01:02:03");
    }

    #[test]
    fn country_decodes() {
        let c = Country::decode(b"gbUS\x03\x00").unwrap();
        assert_eq!(c.asked.as_deref(), Some("GB"));
        assert_eq!(c.in_use.as_deref(), Some("US"));
        assert!(c.refused && c.write_pending);
        assert_eq!(Country::decode(&[0, 0, b'X', b'X', 0, 0]).unwrap().asked, None);
    }

    fn entry(ssid: &str, rssi: i8, sec: u8) -> Vec<u8> {
        let mut e = vec![0u8; 44];
        e[0] = ssid.len() as u8;
        e[1..1 + ssid.len()].copy_from_slice(ssid.as_bytes());
        e[33..39].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        e[39] = 11;
        e[40] = rssi as u8;
        e[41] = sec;
        e[43] = 3;
        e
    }

    #[test]
    fn scan_decodes_and_merges() {
        let s = ScanStatus::decode(&[3, 3, 32, 1, 9, 0, 1, 0, 0xE8, 3, 0, 0, 0, 0, 0, 0]).unwrap();
        assert!(s.done());
        assert_eq!((s.entries, s.heard, s.dropped, s.ms), (3, 9, 1, 1000));
        let mut b = vec![3, 0, 3, 44];
        b.extend(entry("home", -70, 1));
        b.extend(entry("home", -50, 1));
        b.extend(entry("", -40, 0));
        let (total, first, es) = decode_scan_results(&b).unwrap();
        assert_eq!((total, first, es.len()), (3, 0, 3));
        assert_eq!(es[0].bssid, "01:02:03:04:05:06");
        assert_eq!((es[0].channel, es[0].rssi, es[0].heard), (11, -70, 3));
        let nets = scan_networks(&es);
        assert_eq!(nets.len(), 1);
        assert_eq!(nets[0].rssi, -50);
        assert_eq!(scan_start(Some("hidden")), b"\x01hidden".to_vec());
        assert_eq!(scan_start(None), vec![1]);
    }

    fn snap() -> RadioSnapshot {
        RadioSnapshot {
            serial: "S".into(),
            mac: "m".into(),
            wifi_state: JoinState::Joined,
            wifi_reason: JoinReason::None,
            wifi_enabled: true,
            ssid: Some("home".into()),
            key_stored: true,
            rssi: Some(-65),
            channel: Some(6),
            ip_address: Some("10.0.0.2".into()),
            control_enabled: true,
            control_live: true,
            token_state: TokenState::SetOnThisComputer,
            port: 43715,
            stored_port: 0,
            open_mode: false,
            open_mode_live: false,
            write_pending: false,
            country: None,
            ble_supported: true,
            ble_enabled: false,
            ble_live: false,
            ble_address: None,
        }
    }

    #[test]
    fn open_mode_names_the_links_that_are_on() {
        let mut s = snap();
        let title = |s: &RadioSnapshot| s.to_json()["open_mode_title"].as_str().unwrap().to_string();
        assert_eq!(title(&s), "Allow Any Console on This Network");
        s.ble_enabled = true;
        assert_eq!(title(&s), "Allow Any Console Over Wi-Fi or Bluetooth");
        assert!(s.to_json()["open_mode_alert_message"].as_str().unwrap().starts_with("Any computer or app on this network or in Bluetooth range can then"));
        assert_eq!(s.to_json()["ble_pill"], "Inactive");
        s.control_enabled = false;
        s.ble_live = true;
        assert_eq!(title(&s), "Allow Any Console Over Bluetooth");
        assert_eq!(s.to_json()["ble_pill"], "Active");
    }

    /// Why Bluetooth is the input, and that another input leaves it reachable.
    #[test]
    fn bluetooth_pill_follows_the_source_row() {
        use crate::wifi::sources::Sources;
        let row = |state: u8, bits: u8| Sources::decode(&[3, 4, 0, 0, bits, bits, 0x0F, state, 0, 0, 0x0B, 0, 0, 0, 0x0B, 0]).unwrap().rows[0];
        let mut b = vec![0u8; 256];
        b[0] = 0x01;
        b[169] = 0x01;
        let l = Live::from_status(&b).unwrap();
        let armed = (0..8).map(|i| row(1 << i, 0x0F)).find(|r| r.return_armed()).expect("a bit arms the return");
        assert_eq!(l.pill(Some(&armed)).2.as_deref(), Some("Switched here automatically, no audio yet"));
        assert_eq!(l.pill(Some(&row(0, 0x0F))).2.as_deref(), Some("Input source, no audio yet"));
        b[169] = 0;
        let l = Live::from_status(&b).unwrap();
        let near = (0..8).map(|i| row(1 << i, 0x0F)).find(|r| r.reachable()).expect("a bit says reachable");
        assert_eq!(l.pill(Some(&near)).2.as_deref(), Some("Reachable while another input is selected"));
        assert_eq!(l.pill(Some(&row(0, 0x07))).2, None);
    }

    #[test]
    fn country_reads_as_a_name() {
        assert!(COUNTRY_NAMES.windows(2).all(|w| w[0].0 < w[1].0), "sorted, for the search");
        let of = |b: &[u8]| {
            let mut s = snap();
            s.country = Country::decode(b);
            s.to_json()["country"].clone()
        };
        let c = of(b"DEDE\0\0");
        assert_eq!((c["name"].as_str(), c["caption"].as_str()), (Some("Germany (DE)"), Some(COUNTRY_CAPTION)));
        // Refused: worldwide channels, and said so.
        let c = of(b"DEXX\x01\0");
        assert_eq!((c["name"].as_str(), c["caption"].as_str()), (Some("Worldwide (XX)"), Some(COUNTRY_REFUSED_NOTE)));
        assert_eq!(country_text("QZ"), "QZ");
        assert!(of(&[]).is_null());
    }

    #[test]
    fn network_status_lines() {
        let mut s = snap();
        assert_eq!(network_status(&s), ("Connected, signal fair (-65 dBm), channel 6".into(), Tint::Secondary));
        s.ip_address = None;
        assert_eq!(network_status(&s).1, Tint::Orange);
        s.wifi_state = JoinState::Failed;
        s.wifi_reason = JoinReason::AuthFailed;
        assert_eq!(network_status(&s), ("Could not join home (authentication failed).".into(), Tint::Red));
        s.wifi_state = JoinState::RetryWait;
        s.wifi_reason = JoinReason::NotFound;
        assert_eq!(network_status(&s).0, "Retrying home: network not found");
        s.wifi_enabled = false;
        assert_eq!(network_status(&s).0, "Wi-Fi is off. The device will not join any network.");
        s.ssid = None;
        assert_eq!(network_status(&s).0, NOT_SET);
        assert_eq!(signal_word(-60), "good");
        assert_eq!(signal_word(-72), "fair");
        assert_eq!(signal_word(-73), "weak");
    }

    /// Windows bug 11: the pill said Active before the device joined.
    #[test]
    fn regression_bug11_pill_is_active_only_when_control_really_works() {
        assert_eq!(pill(false, true), ("Inactive", Tint::Orange));
        assert_eq!(pill(true, true), ("Active", Tint::Green));
        assert_eq!(pill(false, false), ("Disabled", Tint::Secondary));
        assert_eq!(control_warning(true, false, JoinState::Joining), Some(CONTROL_INACTIVE_UNTIL_JOINED));
        assert_eq!(control_warning(true, true, JoinState::Joined), None);
    }

    #[test]
    fn token_wording() {
        assert_eq!(token_text(TokenState::NotSet, false).0, NOT_SET);
        assert_eq!(token_text(TokenState::SetByAnotherComputer, false).1, Tint::Orange);
        assert_eq!(token_text(TokenState::SetByAnotherComputer, true).0, TOKEN_OPEN_TEXT);
        assert_eq!(token_text(TokenState::SetOnThisComputer, true).0, TOKEN_KEPT_TEXT);
        assert_eq!(token_text(TokenState::KeyringLocked, false), (TOKEN_KEYRING_LOCKED, Tint::Orange));
        assert_eq!(token_button(TokenState::NotSet), "Set Up");
        assert_eq!(port_text(0, 0), "43715 (default)");
        assert_eq!(port_text(5000, 5000), "5000");
    }

    #[test]
    fn join_validation_matches_the_firmware() {
        assert_eq!(validate_join("", "password", Security::Auto), Some(ErrorKind::InvalidSsid));
        assert_eq!(validate_join(&"x".repeat(33), "password", Security::Auto), Some(ErrorKind::InvalidSsid));
        assert_eq!(validate_join("home", "short", Security::Wpa2), Some(ErrorKind::InvalidPassphrase));
        assert_eq!(validate_join("home", "", Security::Auto), None);
        assert_eq!(validate_join("home", "", Security::Wpa2), Some(ErrorKind::InvalidPassphrase));
        assert_eq!(validate_join("home", "anything", Security::Open), None);
        assert_eq!(validate_join("home", &"a".repeat(64), Security::Wpa2), None);
        assert_eq!(validate_join("home", &"a".repeat(64), Security::Wpa3), Some(ErrorKind::InvalidPassphrase));
        assert_eq!(validate_join("home", "pässword", Security::Wpa2), Some(ErrorKind::InvalidPassphrase));
        assert_eq!(commit_security(Security::Auto, "", None), Security::Open);
        assert_eq!(commit_security(Security::Auto, "", Some(Security::Wpa3)), Security::Wpa3);
        assert_eq!(commit_security(Security::Auto, "password", Some(Security::Wpa3)), Security::Auto);
        assert_eq!(commit_security(Security::Open, "", Some(Security::Wpa2)), Security::Open);
    }

    #[test]
    fn failures_map_and_place() {
        assert_eq!(Failure::from_status(VcStatus::VcUnknown).kind, ErrorKind::RadioAbsent);
        assert_eq!(Failure::from_status(VcStatus::Timeout).kind, ErrorKind::TimedOut);
        assert_eq!(Failure::from_status(VcStatus::NoDevice).kind, ErrorKind::Disconnected);
        assert_eq!(Failure::from_status(VcStatus::VcValue).kind, ErrorKind::DeviceRefused);
        let f = Failure { kind: ErrorKind::JoinFailed, join_reason: JoinReason::Handshake, status: None };
        assert_eq!(f.line(Area::Control, Some("home")), ("Could not join home.".into(), Some("the security handshake failed".into()), Area::Network));
        assert!(Failure::of(ErrorKind::TokenUnknownHere).user_message().contains("this computer"));
        assert!(!copy_json().to_string().contains("this PC"));
        assert!(!copy_json().to_string().contains("this Mac"));
    }

    #[test]
    fn bluetooth_config_keeps_unknown_bits() {
        let c = Config::from_raw(0x35);
        assert!(c.sink && !c.discoverable && c.connectable && !c.auto_switch);
        assert_eq!(c.other_bits, 0x30);
        assert_eq!(c.raw(), 0x35);
        let c = Config { auto_switch: true, ..c };
        assert_eq!(c.raw(), 0x3D);
    }

    #[test]
    fn bluetooth_live_and_pill() {
        let mut b = vec![0u8; 256];
        b[0] = 0x09;
        b[25] = 2;
        let l = Live::from_status(&b).unwrap();
        assert!(l.on && l.device_connected && !l.memory_held_elsewhere);
        assert_eq!(l.pill(None).0, "Active");
        assert_eq!(bluetooth::paired_text(l.bonds), "2 devices paired");
        b[169] = 0x03;
        b[228..232].copy_from_slice(&44100u32.to_le_bytes());
        let l = Live::from_status(&b).unwrap();
        assert_eq!(l.pill(None), ("Playing", Tint::Green, Some("Input source, 44.1 kHz".into())));
        b[169] = 0x01;
        assert_eq!(Live::from_status(&b).unwrap().pill(None).0, "Waiting");
        b[0] = 0x41;
        b[169] = 0;
        assert_eq!(Live::from_status(&b).unwrap().pill(None).0, "Inactive");
        assert!(Live::from_status(&b[..25]).is_none());
    }

    #[test]
    fn radio_notifications_decode() {
        assert_eq!(
            RadioNotification::decode(&[2, 0x12, 0, 9, 0, 3, 0, 0]),
            Some(RadioNotification::Radio { subsystem: 0, state: JoinState::Joined, reason: JoinReason::None })
        );
        assert_eq!(
            RadioNotification::decode(&[2, 0x13, 0, 9, 0x0B, 2, 1, 0xFF]),
            Some(RadioNotification::BtState { connected: true, streaming: true, avrcp: false, return_armed: true, play: 2, moved: 1, return_input: None })
        );
        assert_eq!(RadioNotification::decode(&[2, 0x14, 0, 9, 4, 0, 0, 0]), Some(RadioNotification::BtNowPlaying { changes: 4 }));
        assert_eq!(RadioNotification::decode(&[2, 0x02, 0, 9, 4, 0, 0, 0]), None);
    }

    #[test]
    fn presence_gate() {
        use crate::transport::mock::{device, MockTransport};
        let t = MockTransport::new(|r| if r.id() == vc::RADIO::PRESENCE.id { Ok(vec![1, 1, 0, 0, 0, 0, 0, 0]) } else { Err(VcStatus::VcUnknown) });
        assert!(!radio_present(&device(t).0));
        let t = MockTransport::new(|r| if r.id() == vc::RADIO::PRESENCE.id { Ok(vec![0, 3, 0, 0, 0, 0, 0, 0]) } else { Err(VcStatus::VcUnknown) });
        assert!(radio_present(&device(t).0));
        let t = MockTransport::new(|_| Err(VcStatus::VcUnknown));
        assert_eq!(radio_presence(&device(t).0), Ok(false));
        // A lost read is not an answer.
        let t = MockTransport::new(|_| Err(VcStatus::Timeout));
        assert_eq!(radio_presence(&device(t).0), Err(VcStatus::Timeout));
    }
}
