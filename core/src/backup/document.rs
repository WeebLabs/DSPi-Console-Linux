//! The `.dspibackup` file: a port of the Windows Console's
//! `DeviceBackupDocument.cs` and the file half of `DeviceBackupSections.cs`.
//!
//! JSON, camelCase, indented, every property written (an absent section is
//! `null`), as the Windows Console writes it with `System.Text.Json`. Each
//! preset is a whole preset document (`.dspipreset`, schema 1), so a backup
//! made on Windows restores here and one made here restores on Windows.
//! Unknown properties are ignored, so a file from a newer build loads.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::presetfile;

pub const SCHEMA_VERSION: i64 = 1;
pub const FILE_EXTENSION: &str = ".dspibackup";

/// A null where the Windows type is a non-null reference with a default
/// (`= new()` / `= ""`) loads as that default.
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// `default(DateTimeOffset)` as System.Text.Json writes it.
pub const NO_SAVED_UTC: &str = "0001-01-01T00:00:00+00:00";

fn saved_utc_never_null<S: serde::Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(v.as_deref().unwrap_or(NO_SAVED_UTC))
}

fn saved_utc_or_none<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.filter(|t| !t.starts_with("0001-01-01")))
}

fn one() -> i64 {
    SCHEMA_VERSION
}

/// ISO-8601 UTC for now (as `presetfile` writes `savedUtc`).
pub fn utc_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupDocument {
    #[serde(default = "one")]
    pub schema_version: i64,
    #[serde(default, deserialize_with = "null_default")]
    pub meta: BackupMeta,
    #[serde(default)]
    pub directory: Option<BackupDirectory>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub presets: Option<Vec<BackupPreset>>,
    /// The live state when it differed from the active preset (a preset document).
    #[serde(default)]
    pub live: Option<Value>,
    #[serde(default)]
    pub device_settings: Option<BackupDeviceSettings>,
    #[serde(default)]
    pub control_surfaces: Option<BackupControlSurfaces>,
    #[serde(default)]
    pub control_interfaces: Option<BackupControlInterfaces>,
    #[serde(default)]
    pub wireless: Option<BackupWireless>,
}

impl Default for BackupDocument {
    fn default() -> Self {
        BackupDocument {
            schema_version: SCHEMA_VERSION,
            meta: BackupMeta::default(),
            directory: None,
            presets: None,
            live: None,
            device_settings: None,
            control_surfaces: None,
            control_interfaces: None,
            wireless: None,
        }
    }
}

/// An explicit null entry would otherwise reach the restore: dropped, as
/// Windows drops null presets (its other lists would fail on one later).
fn list_without_nulls<'de, D, T>(d: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let list = Option::<Vec<Option<T>>>::deserialize(d)?;
    Ok(list.map(|l| l.into_iter().flatten().collect()))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupMeta {
    /// ISO-8601. Windows reads this as a non-null `DateTimeOffset`, so an
    /// unknown time is written as its default, never as null.
    #[serde(default, serialize_with = "saved_utc_never_null", deserialize_with = "saved_utc_or_none")]
    pub saved_utc: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub firmware_version: Option<String>,
    /// "RP2040" / "RP2350".
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub wire_format_version: i64,
    /// What could not be read, said once at backup time.
    #[serde(default)]
    pub warnings: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupDirectory {
    #[serde(default)]
    pub startup_mode: Option<i64>,
    #[serde(default)]
    pub default_slot: Option<i64>,
    #[serde(default)]
    pub active_slot: Option<i64>,
    /// 0 independent, 1 with each preset.
    #[serde(default)]
    pub output_config_mode: Option<i64>,
    /// 0 independent, 1 with each preset.
    #[serde(default)]
    pub master_volume_mode: Option<i64>,
    #[serde(default)]
    pub saved_master_volume_db: Option<f32>,
    #[serde(default)]
    pub occupied_slots: Option<Vec<i64>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupPreset {
    /// 0-based.
    #[serde(default)]
    pub slot: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub document: Option<Value>,
}

impl BackupPreset {
    /// "Preset 3" for an unnamed slot (not written to the file).
    pub fn display_name(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => n.clone(),
            _ => format!("Preset {}", self.slot + 1),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupDeviceSettings {
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub input_source_names: Option<Vec<BackupSourceName>>,
    #[serde(default)]
    pub output_latency_id: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupSourceName {
    #[serde(default)]
    pub source: i64,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
}

// ── Control Surfaces ────────────────────────────────────────────────

/// The Control Surfaces tables, stored by meaning (values in their unit) so
/// they can be re-encoded for another capability version.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupControlSurfaces {
    #[serde(default)]
    pub caps_version: i64,
    #[serde(default)]
    pub had_unsaved_changes: bool,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub slots: Option<Vec<BackupCsSlot>>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub ir_commands: Option<Vec<BackupCsIrCommand>>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub groups: Option<Vec<BackupCsGroup>>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub macros: Option<Vec<BackupCsMacro>>,
    #[serde(default)]
    pub display: Option<BackupCsDisplay>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsSlot {
    #[serde(default)]
    pub slot: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub control: Option<BackupCsControl>,
}

/// What a control, remote button or macro step does (`DeviceBackupCsAction`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsAction {
    #[serde(default)]
    pub noun: i64,
    #[serde(default)]
    pub action: i64,
    #[serde(default)]
    pub flags: i64,
    #[serde(default)]
    pub target: i64,
    #[serde(default)]
    pub index: i64,
    /// The unit `value` and `step` are in (`CsUnit`).
    #[serde(default)]
    pub unit: i64,
    #[serde(default)]
    pub value: f64,
    /// Null for the default step; in octaves for Hz, Q and log ms.
    #[serde(default)]
    pub step: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsControl {
    #[serde(flatten)]
    pub act: BackupCsAction,
    #[serde(default, rename = "type")]
    pub ty: i64,
    #[serde(default)]
    pub pin: i64,
    #[serde(default)]
    pub pin2: Option<i64>,
    #[serde(default)]
    pub event: i64,
    #[serde(default)]
    pub brightness: i64,
    #[serde(default)]
    pub range_min: Option<f64>,
    #[serde(default)]
    pub range_max: Option<f64>,
    #[serde(default)]
    pub on_delay_seconds: f64,
    #[serde(default)]
    pub off_delay_seconds: f64,
    #[serde(default)]
    pub extras: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsIrCommand {
    #[serde(flatten)]
    pub act: BackupCsAction,
    #[serde(default)]
    pub slot: i64,
    #[serde(default)]
    pub protocol: i64,
    #[serde(default)]
    pub code: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsGroup {
    #[serde(default)]
    pub slot: i64,
    #[serde(default)]
    pub kind: i64,
    /// 0-based channel numbers.
    #[serde(default)]
    pub channels: Option<Vec<i64>>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsMacro {
    #[serde(default)]
    pub slot: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub steps: Option<Vec<BackupCsMacroStep>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsMacroStep {
    #[serde(flatten)]
    pub act: BackupCsAction,
    #[serde(default)]
    pub delay_seconds: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsDisplay {
    #[serde(default)]
    pub mode: Option<i64>,
    #[serde(default)]
    pub home_page: Option<i64>,
    #[serde(default)]
    pub dwell_seconds: Option<f64>,
    #[serde(default)]
    pub overlay_seconds: Option<f64>,
    #[serde(default)]
    pub brightness: Option<i64>,
    #[serde(default)]
    pub overlay_any: Option<bool>,
    #[serde(default)]
    pub edit_gated: Option<bool>,
    #[serde(default)]
    pub label_align: Option<i64>,
    #[serde(default)]
    pub value_align: Option<i64>,
    #[serde(default)]
    pub edit_timeout_seconds: Option<f64>,
    #[serde(default)]
    pub scroll_step_ms: Option<i64>,
    #[serde(default, deserialize_with = "list_without_nulls")]
    pub pages: Option<Vec<BackupCsDisplayPage>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupCsDisplayPage {
    #[serde(default)]
    pub slot: i64,
    #[serde(default)]
    pub noun: i64,
    #[serde(default)]
    pub target: i64,
    #[serde(default)]
    pub index: i64,
    #[serde(default)]
    pub grouped: bool,
    #[serde(default)]
    pub large: bool,
    #[serde(default)]
    pub bar: bool,
}

// ── Control interfaces ──────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupControlInterfaces {
    #[serde(default)]
    pub uart: Option<BackupUart>,
    #[serde(default)]
    pub i2c: Option<BackupI2c>,
}

/// The UART interface. A field a (hand-edited) file leaves out keeps the
/// device's value; a backup writes them all.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupUart {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub tx_pin: Option<i64>,
    #[serde(default)]
    pub rx_pin: Option<i64>,
    #[serde(default)]
    pub notifications: Option<bool>,
    #[serde(default)]
    pub baud: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupI2c {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub sda_pin: Option<i64>,
    #[serde(default)]
    pub scl_pin: Option<i64>,
    /// 7-bit target address.
    #[serde(default)]
    pub address: Option<i64>,
}

/// The device's UART interface (`UartCtrlConfig`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UartCfg {
    pub enabled: bool,
    pub tx_pin: u8,
    pub rx_pin: u8,
    pub notify: bool,
    pub baud: u32,
}

/// The device's I2C interface (`I2cCtrlConfig`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct I2cCfg {
    pub enabled: bool,
    pub sda_pin: u8,
    pub scl_pin: u8,
    pub address: u8,
}

impl BackupUart {
    pub fn from_cfg(c: &UartCfg) -> Self {
        BackupUart {
            enabled: Some(c.enabled),
            tx_pin: Some(c.tx_pin as i64),
            rx_pin: Some(c.rx_pin as i64),
            notifications: Some(c.notify),
            baud: Some(c.baud as i64),
        }
    }

    /// The config to write: this record over `current` (the device's). None
    /// when a field cannot be the wire's (a hand-edited file), or one is
    /// missing and the device's could not be read.
    pub fn to_cfg(&self, current: Option<&UartCfg>) -> Option<UartCfg> {
        let complete = self.enabled.is_some() && self.tx_pin.is_some() && self.rx_pin.is_some()
            && self.notifications.is_some() && self.baud.is_some();
        if !complete && current.is_none() {
            return None;
        }
        let pin_bad = |p: Option<i64>| p.is_some_and(|p| !(0..=255).contains(&p));
        if pin_bad(self.tx_pin) || pin_bad(self.rx_pin) || self.baud.is_some_and(|b| !(0..=u32::MAX as i64).contains(&b)) {
            return None;
        }
        let cur = current.copied().unwrap_or_default();
        Some(UartCfg {
            enabled: self.enabled.unwrap_or(cur.enabled),
            tx_pin: self.tx_pin.map_or(cur.tx_pin, |p| p as u8),
            rx_pin: self.rx_pin.map_or(cur.rx_pin, |p| p as u8),
            notify: self.notifications.unwrap_or(cur.notify),
            baud: self.baud.map_or(cur.baud, |b| b as u32),
        })
    }
}

impl BackupI2c {
    pub fn from_cfg(c: &I2cCfg) -> Self {
        BackupI2c {
            enabled: Some(c.enabled),
            sda_pin: Some(c.sda_pin as i64),
            scl_pin: Some(c.scl_pin as i64),
            address: Some(c.address as i64),
        }
    }

    pub fn to_cfg(&self, current: Option<&I2cCfg>) -> Option<I2cCfg> {
        let complete = self.enabled.is_some() && self.sda_pin.is_some() && self.scl_pin.is_some() && self.address.is_some();
        if !complete && current.is_none() {
            return None;
        }
        let bad = |p: Option<i64>| p.is_some_and(|p| !(0..=255).contains(&p));
        if bad(self.sda_pin) || bad(self.scl_pin) || bad(self.address) {
            return None;
        }
        let cur = current.copied().unwrap_or_default();
        Some(I2cCfg {
            enabled: self.enabled.unwrap_or(cur.enabled),
            sda_pin: self.sda_pin.map_or(cur.sda_pin, |p| p as u8),
            scl_pin: self.scl_pin.map_or(cur.scl_pin, |p| p as u8),
            address: self.address.map_or(cur.address, |a| a as u8),
        })
    }
}

// ── Wireless ────────────────────────────────────────────────────────

/// The radio settings a host can read back. The Wi-Fi password, the control
/// access token and Bluetooth pairings can't be read, so they are not here;
/// the stored network name is kept for information only. Each field is
/// optional: None leaves the device's alone.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupWireless {
    /// "Join this network".
    #[serde(default)]
    pub wifi_enabled: Option<bool>,
    #[serde(default)]
    pub country: Option<String>,
    /// Information only: never restored.
    #[serde(default)]
    pub ssid: Option<String>,
    #[serde(default)]
    pub control: Option<BackupWifiControl>,
    #[serde(default)]
    pub air_play_enabled: Option<bool>,
    #[serde(default)]
    pub bluetooth: Option<BackupBluetooth>,
}

impl BackupWireless {
    /// Anything in here that is switched on or set, as opposed to a radio
    /// left at its defaults.
    pub fn has_settings(&self) -> bool {
        let set = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
        self.wifi_enabled == Some(true)
            || set(&self.country)
            || set(&self.ssid)
            || self.control.as_ref().is_some_and(|c| c.udp == Some(true) || c.ble == Some(true) || c.open_mode == Some(true))
            || self.air_play_enabled == Some(true)
            || self.bluetooth.as_ref().is_some_and(|b| b.sink == Some(true) || b.auto_switch == Some(true))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupWifiControl {
    #[serde(default)]
    pub udp: Option<bool>,
    #[serde(default)]
    pub ble: Option<bool>,
    #[serde(default)]
    pub open_mode: Option<bool>,
    /// Stored UDP port; 0 is the default.
    #[serde(default)]
    pub port: Option<i64>,
    /// Information only: the token itself is never readable.
    #[serde(default)]
    pub token_set: Option<bool>,
}

pub const WIFI_UDP_BIT: u8 = 0x01;
pub const WIFI_BLE_BIT: u8 = 0x02;
pub const WIFI_OPEN_BIT: u8 = 0x04;

impl BackupWifiControl {
    /// The switches over `current`'s: a switch this leaves out keeps the device's bit.
    pub fn bits_over(&self, current: u8) -> u8 {
        let mut bits = current;
        for (on, bit) in [(self.udp, WIFI_UDP_BIT), (self.ble, WIFI_BLE_BIT), (self.open_mode, WIFI_OPEN_BIT)] {
            match on {
                Some(true) => bits |= bit,
                Some(false) => bits &= !bit,
                None => {}
            }
        }
        bits
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupBluetooth {
    #[serde(default)]
    pub sink: Option<bool>,
    #[serde(default)]
    pub discoverable: Option<bool>,
    #[serde(default)]
    pub connectable: Option<bool>,
    #[serde(default)]
    pub auto_switch: Option<bool>,
}

impl BackupBluetooth {
    pub fn is_complete(&self) -> bool {
        self.sink.is_some() && self.discoverable.is_some() && self.connectable.is_some() && self.auto_switch.is_some()
    }
}

// ── Reading and writing ─────────────────────────────────────────────

/// The file's text (`DeviceBackupJson.Serialize`): indented, two spaces.
pub fn serialize(doc: &BackupDocument) -> String {
    serde_json::to_string_pretty(doc).unwrap_or_default()
}

/// Read a file (`DeviceBackupJson.Deserialize`); Err is the message to show.
pub fn deserialize(json: &str) -> Result<BackupDocument, String> {
    // A UTF-8 byte-order mark is skipped (Windows strips it before reading).
    let json = json.strip_prefix('\u{feff}').unwrap_or(json);
    // `null` parses as no document at all.
    let value: Value = serde_json::from_str(json).map_err(|e| format!("Not a valid device backup: {e}"))?;
    if value.is_null() {
        return Err("Not a valid device backup: the file is empty.".into());
    }
    let doc: BackupDocument = serde_json::from_value(value).map_err(|e| format!("Not a valid device backup: {e}"))?;
    if doc.schema_version > SCHEMA_VERSION {
        return Err(format!(
            "This backup was written by a newer version of DSPi Console (format {}, this build reads {SCHEMA_VERSION}).",
            doc.schema_version
        ));
    }
    // A preset file, or any other JSON, parses as a backup with nothing in
    // it: say so rather than restore nothing.
    if doc.schema_version <= 0 || !has_content(&doc) {
        return Err("Not a valid device backup: no device settings found.".into());
    }
    // A preset inside is checked as a preset file is: one from a newer layout
    // would be applied wrongly, so the whole file is refused.
    for d in documents(&doc) {
        let v = d.get("schemaVersion").and_then(Value::as_i64).unwrap_or(0);
        if v > presetfile::SCHEMA_VERSION {
            return Err(format!(
                "This backup holds presets written by a newer version of DSPi Console (preset format {v}, this build reads {}).",
                presetfile::SCHEMA_VERSION
            ));
        }
    }
    Ok(doc)
}

fn has_content(d: &BackupDocument) -> bool {
    d.directory.is_some()
        || d.presets.is_some()
        || d.live.is_some()
        || d.device_settings.is_some()
        || d.control_surfaces.is_some()
        || d.control_interfaces.is_some()
        || d.wireless.is_some()
}

fn documents(d: &BackupDocument) -> impl Iterator<Item = &Value> {
    d.live.iter().chain(d.presets.iter().flatten().filter_map(|p| p.document.as_ref()))
}
