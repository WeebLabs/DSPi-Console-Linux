//! JSON control-plane messages (Link spec 7). One text frame is one
//! [`Message`], keyed by its `t`.
//!
//! Port of the macOS Console's `LinkMessages.swift`, with the Windows
//! Console's hub-administration messages (spec 7.10-7.14) and `err.field`.
//!
//! Decoding rules (spec 7.1, 10):
//! - Unknown fields are ignored; an unknown `t` decodes to
//!   [`Message::Unknown`] (a hub answers `unknown_type`, a client ignores it).
//! - Open vocabularies from a newer peer never sink a whole message: an
//!   unknown hub kind, device state, link or firmware phase is kept as
//!   `Other(text)`; a malformed `limits`, `policy` or `caps` element is
//!   dropped; a device-list entry that does not decode is skipped.
//! - Permission vocabularies read an unknown spelling as the most restrictive
//!   value: auth mode `pin` (hello), role `viewer` (the auth `ok`).
//! - Requests stay strict: a request whose fields do not decode is an error
//!   carrying its `t` and `id`, so the hub can answer `bad_request`.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use super::policy::Role;

// ═══════════════════════════════════════════════════════════════════
// Vocabularies
// ═══════════════════════════════════════════════════════════════════

/// The hub's auth mode (spec 6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    None,
    Pin,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMode::None => "none",
            AuthMode::Pin => "pin",
        }
    }
}

/// An enum over the spellings this build knows that keeps any other.
macro_rules! open_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $text:literal),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant,)*
            /// A spelling this build does not know.
            Other(String),
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                match self {
                    $($name::$variant => $text,)*
                    $name::Other(s) => s,
                }
            }

            pub fn parse(s: &str) -> Self {
                match s {
                    $($text => $name::$variant,)*
                    other => $name::Other(other.to_string()),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Ok($name::parse(&String::deserialize(d)?))
            }
        }
    };
}

open_enum!(
    /// `hello.hub.kind`.
    HubKind { Console = "console", Bridge = "bridge" }
);
open_enum!(
    /// A device's `state` (spec 7.4). Treat `Other` as not usable.
    DeviceState { Online = "online", Offline = "offline", Updating = "updating" }
);
open_enum!(
    /// How the hub reaches the device (spec 7.4).
    LinkKind { Usb = "usb", Uart = "uart", Wifi = "wifi", Ble = "ble" }
);
impl LinkKind {
    /// Reached over the air: no bootloader entry, and reads and writes cost
    /// airtime.
    pub fn is_wireless(&self) -> bool {
        matches!(self, LinkKind::Wifi | LinkKind::Ble)
    }
}
open_enum!(
    /// `fw.progress.phase` (spec 7.8).
    FwPhase { Uploading = "uploading", Rebooting = "rebooting", Copying = "copying", Verifying = "verifying" }
);
open_enum!(
    /// Why a device is offline (spec 7.4, 1.3). Parse with
    /// [`OfflineReason::parse_any`] to accept the macOS hub's spellings.
    OfflineReason {
        InUse = "in_use",
        Taken = "taken",
        Auth = "auth",
        Disabled = "disabled",
        Unreachable = "unreachable",
    }
);

impl OfflineReason {
    /// The spec 1.3 spelling, or the macOS hub's (`wifi_in_use`,
    /// `wifi_control_taken`), which differ (C-link 6.1).
    pub fn parse_any(s: &str) -> Self {
        match s {
            "wifi_in_use" => OfflineReason::InUse,
            "wifi_control_taken" => OfflineReason::Taken,
            other => OfflineReason::parse(other),
        }
    }
}

/// `hello.caps` entries (spec 7.2). The wire keeps strings so a hub may
/// advertise one this build never heard of.
pub mod capability {
    pub const CMD: &str = "cmd";
    pub const NOTIFY: &str = "notify";
    pub const POLL: &str = "poll";
    pub const SNAPSHOT: &str = "snapshot";
    pub const LOCK: &str = "lock";
    pub const FW_INSTALL: &str = "fw_install";
    pub const WEB: &str = "web";
    pub const RENAME: &str = "rename";
    pub const HUB_CONFIG: &str = "hub_config";
    pub const WIFI: &str = "wifi";
    pub const AUTH_CONFIG: &str = "auth_config";
    pub const RESET: &str = "reset";
    pub const HUB_UPDATE: &str = "hub_update";
}

/// `hello.pin_source` (spec 6.2).
pub mod pin_source {
    pub const WINDOW: &str = "window";
    pub const FIXED: &str = "fixed";
}

/// `hub.reset.level` (spec 7.13).
pub mod reset_level {
    pub const NETWORK: &str = "network";
    pub const FACTORY: &str = "factory";
}

// ═══════════════════════════════════════════════════════════════════
// Lenient field helpers
// ═══════════════════════════════════════════════════════════════════

/// An optional field that reads as absent when it does not decode.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// A list whose entries that do not decode are skipped.
fn skipping<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(match v {
        Some(Value::Array(items)) => items.into_iter().filter_map(|i| serde_json::from_value(i).ok()).collect(),
        _ => Vec::new(),
    })
}

/// A role a hub granted: unknown reads as viewer, the least privileged.
fn lenient_role<'de, D: Deserializer<'de>>(d: D) -> Result<Role, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(v.as_str().and_then(Role::parse).unwrap_or(Role::Viewer))
}

/// A mode a hub advertises: unknown reads as pin, the most restrictive.
fn lenient_auth_mode<'de, D: Deserializer<'de>>(d: D) -> Result<AuthMode, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(if v.as_str() == Some("none") { AuthMode::None } else { AuthMode::Pin })
}

/// Absent, explicit null and a value kept apart (for `locked_by` and
/// `holder`, which a hub writes as an explicit null); a value that does not
/// decode reads as null.
fn lenient_double_option<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(Some(if v.is_null() { None } else { serde_json::from_value(v).ok() }))
}

// ═══════════════════════════════════════════════════════════════════
// Shared objects
// ═══════════════════════════════════════════════════════════════════

/// `proto` (spec 7.2). This build speaks 1.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtoVersion {
    pub major: u32,
    pub minor: u32,
}

impl Default for ProtoVersion {
    fn default() -> Self {
        ProtoVersion { major: 1, minor: 3 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubInfo {
    pub id: String,
    pub name: String,
    pub kind: HubKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_payload: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inflight: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_max_hz: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_budget_bps: Option<u64>,
}

/// The auth `ok`'s `policy` (spec 7.3).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDescriptor {
    /// The 1.2 `[bRequest, dir]` list; a 1.3 hub sends it empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied: Option<Vec<Vec<i64>>>,
    /// `[id, dir]` pairs, dir 0 = SET, 1 = GET.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_ids: Option<Vec<Vec<i64>>>,
}

impl PolicyDescriptor {
    /// What a 1.3 hub sends: `denied` empty, `denied_ids` from the table.
    pub fn from_denied(denied: &[[u16; 2]]) -> Self {
        PolicyDescriptor {
            denied: Some(vec![]),
            denied_ids: Some(denied.iter().map(|p| vec![p[0] as i64, p[1] as i64]).collect()),
        }
    }

    /// The well-formed `denied_ids` pairs.
    pub fn denied_commands(&self) -> Vec<(u16, super::frames::Direction)> {
        self.denied_ids
            .iter()
            .flatten()
            .filter_map(|p| {
                let id = u16::try_from(*p.first()?).ok()?;
                let dir = super::frames::Direction::from_u8(u8::try_from(*p.get(1)?).ok()?)?;
                Some((id, dir))
            })
            .collect()
    }
}

/// `protocol` of a device (spec 7.4): absent for a legacy device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProtocol {
    pub major: u32,
    pub minor: u32,
}

/// `holder` of a device held by another network controller (spec 7.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// One device object (spec 7.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub handle: i64,
    pub serial: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fw: Option<String>,
    /// Absent means unknown, not final (spec 7.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fw_beta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub protocol: Option<DeviceProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub state: Option<DeviceState>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub link: Option<LinkKind>,
    /// `None` absent; `Some(None)` an explicit null (what a hub writes for a
    /// free device); `Some(Some(s))` the holding session.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient_double_option")]
    pub locked_by: Option<Option<i64>>,
    /// The spec 1.3 spelling; see [`DeviceInfo::offline_reason`].
    #[serde(default, rename = "offline_reason", skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub offline_reason_raw: Option<String>,
    /// Spec 1.3: `{name, id?}`, or an explicit null once the device is free.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient_double_option")]
    pub holder: Option<Option<Holder>>,
    /// The macOS hub's spelling of the holder: a display name.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub offline_holder: Option<String>,
}

impl DeviceInfo {
    pub fn new(handle: i64, serial: impl Into<String>) -> Self {
        DeviceInfo {
            handle,
            serial: serial.into(),
            name: None,
            platform: None,
            fw: None,
            fw_beta: None,
            outputs: None,
            inputs: None,
            protocol: None,
            wire_version: None,
            state: None,
            link: None,
            locked_by: None,
            offline_reason_raw: None,
            holder: None,
            offline_holder: None,
        }
    }

    /// A client sends paged commands only to a device whose protocol major
    /// is 1 (spec 7.4).
    pub fn speaks_paged(&self) -> bool {
        matches!(self.protocol, Some(DeviceProtocol { major: 1, .. }))
    }

    /// The session holding the lock, whichever way "free" was written.
    pub fn lock_holder(&self) -> Option<i64> {
        self.locked_by.flatten()
    }

    /// `offline_reason` in either spelling.
    pub fn offline_reason(&self) -> Option<OfflineReason> {
        self.offline_reason_raw.as_deref().map(OfflineReason::parse_any)
    }

    /// The holder's display name from `holder.name` or the macOS hub's
    /// `offline_holder`.
    pub fn holder_name(&self) -> Option<&str> {
        match &self.holder {
            Some(Some(h)) => Some(&h.name),
            _ => self.offline_holder.as_deref(),
        }
    }
}

/// One entry of `poll.subscribe` (spec 7.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollSpec {
    pub slot: i64,
    pub req: i64,
    pub val: i64,
    pub idx: i64,
    pub len: i64,
    pub hz: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollGrant {
    pub slot: i64,
    pub hz: i64,
}

/// One `auth.list` entry (spec 7.3). Timestamps are ISO-8601 UTC strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthClient {
    pub cid: i64,
    pub name: String,
    #[serde(deserialize_with = "lenient_role")]
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HubDeviceStats {
    pub handle: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_rtt_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_dropped: Option<u64>,
}

// ═══════════════════════════════════════════════════════════════════
// Messages
// ═══════════════════════════════════════════════════════════════════

/// Client `hello` (spec 7.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloClient {
    pub proto: ProtoVersion,
    pub client: ClientInfo,
}

/// Hub `hello` (spec 7.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloHub {
    pub proto: ProtoVersion,
    pub hub: HubInfo,
    #[serde(deserialize_with = "lenient_auth_mode")]
    pub auth: AuthMode,
    #[serde(default, deserialize_with = "skipping")]
    pub caps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub limits: Option<Limits>,
    /// Present only in `pin` mode; absent reads as `window`.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub pin_source: Option<String>,
}

impl HelloHub {
    pub fn supports(&self, cap: &str) -> bool {
        self.caps.iter().any(|c| c == cap)
    }

    pub fn pin_source_is_fixed(&self) -> bool {
        self.pin_source.as_deref() == Some(pin_source::FIXED)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthToken {
    pub id: i64,
    pub token: String,
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AuthToken {{ id: {} }}", self.id)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPair {
    pub id: i64,
    pub pin: String,
    pub name: String,
    /// A request: an unknown role is refused, not downgraded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
}

impl fmt::Debug for AuthPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AuthPair {{ id: {}, name: {:?}, role: {:?} }}", self.id, self.name, self.role)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdOnly {
    pub id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthRevoke {
    pub id: i64,
    pub cid: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSetRole {
    pub id: i64,
    pub cid: i64,
    pub role: Role,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEvent {
    pub device: DeviceInfo,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRemoved {
    pub handle: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRename {
    pub id: i64,
    pub handle: i64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandleRequest {
    pub id: i64,
    pub handle: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollSubscribe {
    pub id: i64,
    pub handle: i64,
    pub polls: Vec<PollSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollUnsubscribe {
    pub id: i64,
    pub handle: i64,
    pub slots: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollError {
    pub handle: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockAcquire {
    pub id: i64,
    pub handle: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FwInstall {
    pub id: i64,
    pub handle: i64,
    pub size: i64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FwProgress {
    pub handle: i64,
    pub phase: FwPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pct: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FwDone {
    pub handle: i64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fw_beta: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubRename {
    pub id: i64,
    pub name: String,
}

/// `hub.config.set`: only the keys being changed (spec 7.10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubConfigSet {
    pub id: i64,
    pub config: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubConfigChanged {
    pub config: Map<String, Value>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubWifiJoin {
    pub id: i64,
    pub ssid: String,
    pub password: String,
}

impl fmt::Debug for HubWifiJoin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HubWifiJoin {{ id: {}, ssid: {:?} }}", self.id, self.ssid)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubAuthSet {
    pub id: i64,
    /// A request: an unknown mode is refused.
    pub mode: AuthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

impl fmt::Debug for HubAuthSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HubAuthSet {{ id: {}, mode: {:?}, pin: {} }}", self.id, self.mode, if self.pin.is_some() { "set" } else { "none" })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubReset {
    pub id: i64,
    pub level: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubUpdate {
    pub id: i64,
    pub size: i64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubUpdateDone {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

/// `err` (spec 7.1). `field` names the offending key of a `hub.config.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl ErrReply {
    pub fn new(id: Option<i64>, code: &str, msg: Option<String>) -> Self {
        ErrReply { id, code: code.to_string(), msg, field: None }
    }
}

/// `ok`: every field but `t` and `id` is the body, read with
/// [`OkReply::decode_body`] into one of the typed bodies below.
#[derive(Clone, PartialEq, Eq)]
pub struct OkReply {
    pub id: Option<i64>,
    pub body: Map<String, Value>,
}

impl fmt::Debug for OkReply {
    /// Field names only: an auth reply's body holds the token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OkReply {{ id: {:?}, fields: {:?} }}", self.id, self.body.keys().collect::<Vec<_>>())
    }
}

impl OkReply {
    pub fn empty(id: Option<i64>) -> Self {
        OkReply { id, body: Map::new() }
    }

    /// An `ok` whose body is `body` serialized. `body` must serialize to an
    /// object.
    pub fn with_body<T: Serialize>(id: Option<i64>, body: &T) -> Self {
        let body = match serde_json::to_value(body) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        OkReply { id, body }
    }

    pub fn decode_body<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_value(Value::Object(self.body.clone()))
    }
}

// ── Typed ok bodies ──

/// Reply to `auth.token` / `auth.pair` (spec 7.3).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthOkBody {
    pub session: i64,
    #[serde(deserialize_with = "lenient_role")]
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub policy: Option<PolicyDescriptor>,
}

impl fmt::Debug for AuthOkBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AuthOkBody {{ session: {}, role: {:?}, token: {} }}", self.session, self.role, if self.token.is_some() { "set" } else { "none" })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceListBody {
    #[serde(deserialize_with = "skipping")]
    pub devices: Vec<DeviceInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthListBody {
    pub clients: Vec<AuthClient>,
}

/// Reply to `device.snapshot` (spec 7.5). Blobs are standard base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotBody {
    pub handle: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bulk_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_b64: Option<String>,
}

impl SnapshotBody {
    pub fn bulk(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        self.bulk_b64.as_ref().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
    }

    pub fn status(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        self.status_b64.as_ref().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollSubscribeBody {
    pub granted: Vec<PollGrant>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FwInstallBody {
    pub xfer: i64,
}

/// Reply to `lock.acquire`: the granted timeout (spec 7.7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOkBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubConfigBody {
    pub config: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiCurrent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiScanBody {
    pub networks: Vec<WifiNetwork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<WifiCurrent>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubAuthSetBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl fmt::Debug for HubAuthSetBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HubAuthSetBody {{ token: {} }}", if self.token.is_some() { "set" } else { "none" })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HubStatsBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<HubDeviceStats>>,
}

// ═══════════════════════════════════════════════════════════════════
// The message enum
// ═══════════════════════════════════════════════════════════════════

/// One control-plane message.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    HelloClient(HelloClient),
    HelloHub(HelloHub),
    AuthToken(AuthToken),
    AuthPair(AuthPair),
    AuthList(IdOnly),
    AuthRevoke(AuthRevoke),
    AuthSetRole(AuthSetRole),
    DeviceList(IdOnly),
    DeviceAdded(DeviceEvent),
    DeviceRemoved(DeviceRemoved),
    DeviceChanged(DeviceEvent),
    DeviceRename(DeviceRename),
    DeviceSnapshot(HandleRequest),
    PollSubscribe(PollSubscribe),
    PollUnsubscribe(PollUnsubscribe),
    PollError(PollError),
    LockAcquire(LockAcquire),
    LockRelease(HandleRequest),
    FwInstall(FwInstall),
    FwProgress(FwProgress),
    FwDone(FwDone),
    HubStats(IdOnly),
    HubRename(HubRename),
    HubConfigGet(IdOnly),
    HubConfigSet(HubConfigSet),
    HubConfigChanged(HubConfigChanged),
    HubWifiScan(IdOnly),
    HubWifiJoin(HubWifiJoin),
    HubAuthSet(HubAuthSet),
    HubRestart(IdOnly),
    HubReset(HubReset),
    HubUpdate(HubUpdate),
    HubUpdateDone(HubUpdateDone),
    Ok(OkReply),
    Err(ErrReply),
    /// A type this build does not know (spec 7.1).
    Unknown { t: String, id: Option<i64> },
}

/// A message that failed to decode. `t` and `id` are filled in as far as
/// they were readable, so a hub can answer `bad_request` to the right id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageError {
    pub t: Option<String>,
    pub id: Option<i64>,
    pub msg: String,
}

impl fmt::Display for MessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.t {
            Some(t) => write!(f, "{t}: {}", self.msg),
            None => write!(f, "{}", self.msg),
        }
    }
}

impl std::error::Error for MessageError {}

/// The largest id a JSON number carries exactly (2^53 - 1).
const MAX_SAFE_ID: i64 = (1 << 53) - 1;

fn read_id(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64).filter(|id| id.abs() <= MAX_SAFE_ID)
}

impl Message {
    /// The `t` this message travels as.
    pub fn type_name(&self) -> &str {
        match self {
            Message::HelloClient(_) | Message::HelloHub(_) => "hello",
            Message::AuthToken(_) => "auth.token",
            Message::AuthPair(_) => "auth.pair",
            Message::AuthList(_) => "auth.list",
            Message::AuthRevoke(_) => "auth.revoke",
            Message::AuthSetRole(_) => "auth.set_role",
            Message::DeviceList(_) => "device.list",
            Message::DeviceAdded(_) => "device.added",
            Message::DeviceRemoved(_) => "device.removed",
            Message::DeviceChanged(_) => "device.changed",
            Message::DeviceRename(_) => "device.rename",
            Message::DeviceSnapshot(_) => "device.snapshot",
            Message::PollSubscribe(_) => "poll.subscribe",
            Message::PollUnsubscribe(_) => "poll.unsubscribe",
            Message::PollError(_) => "poll.error",
            Message::LockAcquire(_) => "lock.acquire",
            Message::LockRelease(_) => "lock.release",
            Message::FwInstall(_) => "fw.install",
            Message::FwProgress(_) => "fw.progress",
            Message::FwDone(_) => "fw.done",
            Message::HubStats(_) => "hub.stats",
            Message::HubRename(_) => "hub.rename",
            Message::HubConfigGet(_) => "hub.config.get",
            Message::HubConfigSet(_) => "hub.config.set",
            Message::HubConfigChanged(_) => "hub.config.changed",
            Message::HubWifiScan(_) => "hub.wifi.scan",
            Message::HubWifiJoin(_) => "hub.wifi.join",
            Message::HubAuthSet(_) => "hub.auth.set",
            Message::HubRestart(_) => "hub.restart",
            Message::HubReset(_) => "hub.reset",
            Message::HubUpdate(_) => "hub.update",
            Message::HubUpdateDone(_) => "hub.update.done",
            Message::Ok(_) => "ok",
            Message::Err(_) => "err",
            Message::Unknown { t, .. } => t,
        }
    }

    /// The `id` of a request or reply; `None` for an event or a hello.
    pub fn request_id(&self) -> Option<i64> {
        match self {
            Message::AuthToken(m) => Some(m.id),
            Message::AuthPair(m) => Some(m.id),
            Message::AuthList(m)
            | Message::DeviceList(m)
            | Message::HubStats(m)
            | Message::HubConfigGet(m)
            | Message::HubWifiScan(m)
            | Message::HubRestart(m) => Some(m.id),
            Message::AuthRevoke(m) => Some(m.id),
            Message::AuthSetRole(m) => Some(m.id),
            Message::DeviceRename(m) => Some(m.id),
            Message::DeviceSnapshot(m) | Message::LockRelease(m) => Some(m.id),
            Message::PollSubscribe(m) => Some(m.id),
            Message::PollUnsubscribe(m) => Some(m.id),
            Message::LockAcquire(m) => Some(m.id),
            Message::FwInstall(m) => Some(m.id),
            Message::HubRename(m) => Some(m.id),
            Message::HubConfigSet(m) => Some(m.id),
            Message::HubWifiJoin(m) => Some(m.id),
            Message::HubAuthSet(m) => Some(m.id),
            Message::HubReset(m) => Some(m.id),
            Message::HubUpdate(m) => Some(m.id),
            Message::Ok(m) => m.id,
            Message::Err(m) => m.id,
            Message::Unknown { id, .. } => *id,
            _ => None,
        }
    }

    /// Decodes one text frame.
    pub fn decode(text: &str) -> Result<Message, MessageError> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| MessageError { t: None, id: None, msg: format!("not JSON: {e}") })?;
        Self::from_value(value)
    }

    /// Decodes an already-parsed JSON value.
    pub fn from_value(value: Value) -> Result<Message, MessageError> {
        let Value::Object(mut obj) = value else {
            return Err(MessageError { t: None, id: None, msg: "a Link message is a JSON object".into() });
        };
        let id = read_id(obj.get("id"));
        let t = match obj.remove("t") {
            Some(Value::String(t)) => t,
            _ => return Err(MessageError { t: None, id, msg: "a Link message needs a string \"t\"".into() }),
        };
        fn body<T: DeserializeOwned>(obj: Map<String, Value>) -> Result<T, serde_json::Error> {
            serde_json::from_value(Value::Object(obj))
        }
        let result: Result<Message, serde_json::Error> = (|| {
            Ok(match t.as_str() {
                "hello" => {
                    if obj.contains_key("hub") || obj.contains_key("auth") {
                        Message::HelloHub(body(obj)?)
                    } else {
                        Message::HelloClient(body(obj)?)
                    }
                }
                "auth.token" => Message::AuthToken(body(obj)?),
                "auth.pair" => Message::AuthPair(body(obj)?),
                "auth.list" => Message::AuthList(body(obj)?),
                "auth.revoke" => Message::AuthRevoke(body(obj)?),
                "auth.set_role" => Message::AuthSetRole(body(obj)?),
                "device.list" => Message::DeviceList(body(obj)?),
                "device.added" => Message::DeviceAdded(body(obj)?),
                "device.removed" => Message::DeviceRemoved(body(obj)?),
                "device.changed" => Message::DeviceChanged(body(obj)?),
                "device.rename" => Message::DeviceRename(body(obj)?),
                "device.snapshot" => Message::DeviceSnapshot(body(obj)?),
                "poll.subscribe" => Message::PollSubscribe(body(obj)?),
                "poll.unsubscribe" => Message::PollUnsubscribe(body(obj)?),
                "poll.error" => Message::PollError(body(obj)?),
                "lock.acquire" => Message::LockAcquire(body(obj)?),
                "lock.release" => Message::LockRelease(body(obj)?),
                "fw.install" => Message::FwInstall(body(obj)?),
                "fw.progress" => Message::FwProgress(body(obj)?),
                "fw.done" => Message::FwDone(body(obj)?),
                "hub.stats" => Message::HubStats(body(obj)?),
                "hub.rename" => Message::HubRename(body(obj)?),
                "hub.config.get" => Message::HubConfigGet(body(obj)?),
                "hub.config.set" => Message::HubConfigSet(body(obj)?),
                "hub.config.changed" => Message::HubConfigChanged(body(obj)?),
                "hub.wifi.scan" => Message::HubWifiScan(body(obj)?),
                "hub.wifi.join" => Message::HubWifiJoin(body(obj)?),
                "hub.auth.set" => Message::HubAuthSet(body(obj)?),
                "hub.restart" => Message::HubRestart(body(obj)?),
                "hub.reset" => Message::HubReset(body(obj)?),
                "hub.update" => Message::HubUpdate(body(obj)?),
                "hub.update.done" => Message::HubUpdateDone(body(obj)?),
                "ok" => {
                    let mut obj = obj;
                    obj.remove("id");
                    Message::Ok(OkReply { id, body: obj })
                }
                "err" => {
                    // Read the id the same way as an ok's, so they agree.
                    let mut obj = obj;
                    obj.remove("id");
                    let mut e: ErrReply = body(obj)?;
                    e.id = id;
                    Message::Err(e)
                }
                _ => Message::Unknown { t: t.clone(), id },
            })
        })();
        result.map_err(|e| MessageError { t: Some(t.clone()), id, msg: e.to_string() })
    }

    /// The message as a JSON object, `t` included.
    pub fn to_value(&self) -> Value {
        fn obj<T: Serialize>(m: &T) -> Map<String, Value> {
            match serde_json::to_value(m) {
                Ok(Value::Object(o)) => o,
                _ => Map::new(),
            }
        }
        let mut out = match self {
            Message::HelloClient(m) => obj(m),
            Message::HelloHub(m) => obj(m),
            Message::AuthToken(m) => obj(m),
            Message::AuthPair(m) => obj(m),
            Message::AuthList(m)
            | Message::DeviceList(m)
            | Message::HubStats(m)
            | Message::HubConfigGet(m)
            | Message::HubWifiScan(m)
            | Message::HubRestart(m) => obj(m),
            Message::AuthRevoke(m) => obj(m),
            Message::AuthSetRole(m) => obj(m),
            Message::DeviceAdded(m) | Message::DeviceChanged(m) => obj(m),
            Message::DeviceRemoved(m) => obj(m),
            Message::DeviceRename(m) => obj(m),
            Message::DeviceSnapshot(m) | Message::LockRelease(m) => obj(m),
            Message::PollSubscribe(m) => obj(m),
            Message::PollUnsubscribe(m) => obj(m),
            Message::PollError(m) => obj(m),
            Message::LockAcquire(m) => obj(m),
            Message::FwInstall(m) => obj(m),
            Message::FwProgress(m) => obj(m),
            Message::FwDone(m) => obj(m),
            Message::HubRename(m) => obj(m),
            Message::HubConfigSet(m) => obj(m),
            Message::HubConfigChanged(m) => obj(m),
            Message::HubWifiJoin(m) => obj(m),
            Message::HubAuthSet(m) => obj(m),
            Message::HubReset(m) => obj(m),
            Message::HubUpdate(m) => obj(m),
            Message::HubUpdateDone(m) => obj(m),
            Message::Ok(m) => {
                let mut o = m.body.clone();
                if let Some(id) = m.id {
                    o.insert("id".into(), Value::from(id));
                }
                o
            }
            Message::Err(m) => obj(m),
            Message::Unknown { id, .. } => {
                let mut o = Map::new();
                if let Some(id) = id {
                    o.insert("id".into(), Value::from(*id));
                }
                o
            }
        };
        out.insert("t".into(), Value::String(self.type_name().to_string()));
        Value::Object(out)
    }

    /// The message as one text frame.
    pub fn encode(&self) -> String {
        self.to_value().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(v: Value) -> Message {
        Message::from_value(v).unwrap()
    }

    #[test]
    fn hello_is_told_apart_by_hub_or_auth() {
        let c = decode(json!({"t":"hello","proto":{"major":1,"minor":3},"client":{"name":"x"}}));
        assert!(matches!(c, Message::HelloClient(_)));
        let h = decode(json!({"t":"hello","proto":{"major":1,"minor":3},"hub":{"id":"a","name":"b","kind":"console"},"auth":"none","caps":[]}));
        assert!(matches!(h, Message::HelloHub(_)));
        assert_eq!(h.request_id(), None);
    }

    #[test]
    fn an_unknown_type_keeps_its_id_and_round_trips() {
        let m = decode(json!({"t":"future.thing","id":4,"x":1}));
        assert_eq!(m, Message::Unknown { t: "future.thing".into(), id: Some(4) });
        assert_eq!(m.to_value(), json!({"t":"future.thing","id":4}));
    }

    #[test]
    fn a_malformed_request_reports_its_type_and_id() {
        let e = Message::from_value(json!({"t":"lock.acquire","id":9,"handle":"zero"})).unwrap_err();
        assert_eq!(e.t.as_deref(), Some("lock.acquire"));
        assert_eq!(e.id, Some(9));
        let e = Message::decode("[1,2]").unwrap_err();
        assert_eq!(e.t, None);
        let e = Message::from_value(json!({"id":3})).unwrap_err();
        assert_eq!(e.id, Some(3));
        assert!(Message::decode("{").is_err());
    }

    #[test]
    fn requests_stay_strict() {
        // An unknown role in a request is refused, not downgraded.
        assert!(Message::from_value(json!({"t":"auth.set_role","id":1,"cid":2,"role":"owner"})).is_err());
        assert!(Message::from_value(json!({"t":"auth.pair","id":1,"pin":"1","name":"n","role":"owner"})).is_err());
        assert!(Message::from_value(json!({"t":"hub.auth.set","id":1,"mode":"open"})).is_err());
        assert!(Message::from_value(json!({"t":"poll.subscribe","id":1,"handle":0})).is_err());
    }

    #[test]
    fn open_vocabularies_are_lenient() {
        let h = match decode(json!({"t":"hello","proto":{"major":1,"minor":4},
            "hub":{"id":"a","name":"b","kind":"toaster"},"auth":"biometric",
            "caps":["cmd", 7, "future"],"limits":"nonsense","pin_source":"telepathy"})) {
            Message::HelloHub(h) => h,
            other => panic!("{other:?}"),
        };
        assert_eq!(h.hub.kind, HubKind::Other("toaster".into()));
        assert_eq!(h.auth, AuthMode::Pin);
        assert_eq!(h.caps, vec!["cmd".to_string(), "future".to_string()]);
        assert_eq!(h.limits, None);
        assert!(!h.pin_source_is_fixed());

        let ok = match decode(json!({"t":"ok","id":1,"session":5,"role":"overlord","policy":7})) {
            Message::Ok(o) => o,
            other => panic!("{other:?}"),
        };
        let body: AuthOkBody = ok.decode_body().unwrap();
        assert_eq!(body.role, Role::Viewer);
        assert_eq!(body.policy, None);
    }

    #[test]
    fn a_device_list_skips_entries_it_cannot_read() {
        let ok = match decode(json!({"t":"ok","id":5,"devices":[
            {"handle":0,"serial":"A","state":"hibernating","link":"carrier_pigeon"},
            {"serial":"no handle"},
            "junk",
            {"handle":1,"serial":"B","state":"online","locked_by":null}]})) {
            Message::Ok(o) => o,
            other => panic!("{other:?}"),
        };
        let list: DeviceListBody = ok.decode_body().unwrap();
        assert_eq!(list.devices.len(), 2);
        assert_eq!(list.devices[0].state, Some(DeviceState::Other("hibernating".into())));
        assert_eq!(list.devices[0].link, Some(LinkKind::Other("carrier_pigeon".into())));
        assert_eq!(list.devices[1].locked_by, Some(None));
        assert_eq!(list.devices[0].locked_by, None);
    }

    #[test]
    fn locked_by_writes_an_explicit_null_when_asked() {
        let mut d = DeviceInfo::new(0, "S");
        d.locked_by = Some(None);
        assert_eq!(serde_json::to_value(&d).unwrap()["locked_by"], Value::Null);
        d.locked_by = Some(Some(12));
        assert_eq!(serde_json::to_value(&d).unwrap()["locked_by"], json!(12));
        assert_eq!(d.lock_holder(), Some(12));
    }

    /// C-link 6.1: the spec's and the macOS hub's offline spellings.
    #[test]
    fn both_offline_spellings_are_accepted() {
        let spec: DeviceInfo = serde_json::from_value(json!({"handle":1,"serial":"S","state":"offline",
            "link":"wifi","offline_reason":"taken","holder":{"name":"Studio Mac","id":"0f1e2d3c4b5a6978"},"locked_by":null}))
        .unwrap();
        assert_eq!(spec.offline_reason(), Some(OfflineReason::Taken));
        assert_eq!(spec.holder_name(), Some("Studio Mac"));
        assert_eq!(spec.link, Some(LinkKind::Wifi));
        let mac: DeviceInfo = serde_json::from_value(json!({"handle":1,"serial":"S","state":"offline",
            "offline_reason":"wifi_control_taken","offline_holder":"Studio Mac"}))
        .unwrap();
        assert_eq!(mac.offline_reason(), Some(OfflineReason::Taken));
        assert_eq!(mac.holder_name(), Some("Studio Mac"));
        let in_use: DeviceInfo =
            serde_json::from_value(json!({"handle":1,"serial":"S","offline_reason":"wifi_in_use","holder":null})).unwrap();
        assert_eq!(in_use.offline_reason(), Some(OfflineReason::InUse));
        assert_eq!(in_use.holder, Some(None));
        assert_eq!(in_use.holder_name(), None);
        let odd: DeviceInfo = serde_json::from_value(json!({"handle":1,"serial":"S","offline_reason":"solar_flare"})).unwrap();
        assert_eq!(odd.offline_reason(), Some(OfflineReason::Other("solar_flare".into())));
    }

    #[test]
    fn err_and_ok_read_ids_the_same_way() {
        let e = decode(json!({"t":"err","id":1e300,"code":"busy"}));
        assert_eq!(e.request_id(), None);
        let e = decode(json!({"t":"err","id":7,"code":"denied"}));
        assert_eq!(e.request_id(), Some(7));
        let o = decode(json!({"t":"ok","id":9007199254740993i64}));
        assert_eq!(o.request_id(), None);
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let m = decode(json!({"t":"auth.token","id":1,"token":"SECRET"}));
        assert!(!format!("{m:?}").contains("SECRET"));
        let m = decode(json!({"t":"hub.wifi.join","id":1,"ssid":"s","password":"SECRET"}));
        assert!(!format!("{m:?}").contains("SECRET"));
        let m = decode(json!({"t":"ok","id":1,"token":"SECRET","session":1,"role":"admin"}));
        assert!(!format!("{m:?}").contains("SECRET"));
    }

    #[test]
    fn policy_descriptor_filters_malformed_pairs() {
        let p = PolicyDescriptor { denied: None, denied_ids: Some(vec![vec![304, 0], vec![1], vec![70000, 0], vec![5, 2], vec![560, 1]]) };
        use super::super::frames::Direction;
        assert_eq!(p.denied_commands(), vec![(304, Direction::Set), (560, Direction::Get)]);
        let d = PolicyDescriptor::from_denied(&[[304, 0]]);
        assert_eq!(serde_json::to_value(&d).unwrap(), json!({"denied":[],"denied_ids":[[304,0]]}));
    }
}
