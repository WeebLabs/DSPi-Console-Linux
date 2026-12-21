//! The radio and control-interface parts of a restore (the Windows Console's
//! `DeviceBackupWirelessPlan` and `DeviceBackupControlInterfacePlan`). Pure.

use super::document::*;

/// How the app reaches the device a restore writes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Usb,
    Wifi,
    Hub,
}

/// Which radio settings one pass of a restore writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WirelessPart {
    All,
    Inputs,
    Network,
}

/// One radio setting a restore will write, in the order they go: country
/// last, since it restarts the radio.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WirelessWriteKind {
    Bluetooth,
    AirPlay,
    WifiEnabled,
    Control,
    Country,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WirelessWrite {
    pub kind: WirelessWriteKind,
    pub on: bool,
    pub country: Option<String>,
    pub control_bits: u8,
    pub port: u16,
    pub bluetooth: Option<BluetoothConfig>,
}

impl WirelessWrite {
    fn new(kind: WirelessWriteKind) -> Self {
        WirelessWrite { kind, on: false, country: None, control_bits: 0, port: 0, bluetooth: None }
    }
}

/// The stored Bluetooth switches (RADIO.BT_CONFIG). Bits this app does not
/// know are written back as read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BluetoothConfig {
    pub sink: bool,
    pub discoverable: bool,
    pub connectable: bool,
    pub auto_switch: bool,
    pub other_bits: u8,
}

impl BluetoothConfig {
    pub const AUTO_SWITCH_BIT: u8 = 0x08;
    const KNOWN_BITS: u8 = 0x0F;

    pub fn from_raw(raw: u8) -> Self {
        BluetoothConfig {
            sink: raw & 0x01 != 0,
            discoverable: raw & 0x02 != 0,
            connectable: raw & 0x04 != 0,
            auto_switch: raw & Self::AUTO_SWITCH_BIT != 0,
            other_bits: raw & !Self::KNOWN_BITS,
        }
    }
    /// The GET reply: stored config, flags, queued config. While a write is
    /// queued (flags bit 0) the queued byte is what the device will hold.
    pub fn from_reply(d: &[u8]) -> Option<Self> {
        if d.is_empty() {
            return None;
        }
        Some(Self::from_raw(if d.len() >= 3 && d[1] & 0x01 != 0 { d[2] } else { d[0] }))
    }
    pub fn raw(&self) -> u8 {
        self.sink as u8
            | (self.discoverable as u8) << 1
            | (self.connectable as u8) << 2
            | if self.auto_switch { Self::AUTO_SWITCH_BIT } else { 0 }
            | self.other_bits
    }
}

/// RADIO.CTRL_CONFIG (GET 8 B): u8 stored enable bits, flags; u16 stored
/// port, port in use; u8 queued bits, 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WifiControlConfig {
    pub bits: u8,
    pub flags: u8,
    pub stored_port: u16,
    pub port_in_use: u16,
    pub queued_bits: u8,
}

impl WifiControlConfig {
    pub const LENGTH: usize = 8;
    pub const DEFAULT_PORT: u16 = 43715;
    pub fn token_provisioned(&self) -> bool {
        self.flags & 0x01 != 0
    }
    pub fn write_pending(&self) -> bool {
        self.flags & 0x02 != 0
    }
    /// The switches the device will hold: a queued write's while one is
    /// waiting, else the stored ones.
    pub fn bits_to_hold(&self) -> u8 {
        if self.write_pending() { self.queued_bits } else { self.bits }
    }
    pub fn from_reply(b: &[u8]) -> Option<Self> {
        if b.len() < Self::LENGTH {
            return None;
        }
        Some(WifiControlConfig {
            bits: b[0],
            flags: b[1],
            stored_port: u16::from_le_bytes([b[2], b[3]]),
            port_in_use: u16::from_le_bytes([b[4], b[5]]),
            queued_bits: b[6],
        })
    }
    pub fn payload(bits: u8, port: u16) -> Vec<u8> {
        vec![bits, 0, port as u8, (port >> 8) as u8]
    }
}

/// The target's radio, as read when a restore starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WirelessTarget {
    /// The build has the radio page and a radio is fitted.
    pub radio_present: bool,
    pub wifi_supported: bool,
    pub wifi_enabled: Option<bool>,
    pub country: Option<String>,
    pub control: Option<WifiControlConfig>,
    pub air_play_supported: bool,
    pub air_play_enabled: Option<bool>,
    pub bluetooth_supported: bool,
    pub bluetooth: Option<BluetoothConfig>,
    /// The firmware knows Bluetooth auto switch.
    pub auto_switch_supported: bool,
}

/// The one remark every wireless restore carries.
pub fn secrets_note(ssid: Option<&str>) -> String {
    let tail = match ssid {
        Some(s) if !s.is_empty() => format!(" (the backup's Wi-Fi network was \"{s}\")."),
        _ => ".".into(),
    };
    format!(
        "Wi-Fi passwords, the Wi-Fi control access token and Bluetooth pairings are not part of a backup. \
         If this device no longer has them, set them up again in Settings > Connectivity{tail}"
    )
}

/// Two letters A to Z, upper-cased, or None.
pub fn valid_country(code: Option<&str>) -> Option<String> {
    let c = code?.trim().to_uppercase();
    (c.len() == 2 && c.chars().all(|ch| ch.is_ascii_uppercase())).then_some(c)
}

/// What to write and what to report. Only settings that differ from the
/// target's are written. Over Wi-Fi or through a hub nothing is: each one
/// that differs is reported instead. A restore runs it in two parts: the
/// inputs (Bluetooth, AirPlay) before any preset, the network settings last.
/// A board without a radio is reported by the inputs part only.
pub fn build_wireless(
    backup: &BackupWireless, target: &WirelessTarget, link: Link, skipped: &mut Vec<String>, part: WirelessPart,
) -> Vec<WirelessWrite> {
    let mut writes = Vec::new();
    let inputs = part != WirelessPart::Network;
    let network = part != WirelessPart::Inputs;
    if !target.radio_present {
        if inputs && backup.has_settings() {
            skipped.push("Wireless settings (this device has no Wi-Fi or Bluetooth radio)".into());
        }
        return writes;
    }
    let not_here = match link {
        Link::Wifi => Some("not changed over a Wi-Fi connection, which it could cut off; restore over USB to apply it"),
        Link::Hub => Some("radio settings are not changed through a DSPi Link hub; restore over USB to apply it"),
        Link::Usb => None,
    };
    let usb_only = match link {
        Link::Usb => None,
        Link::Wifi => Some("the device takes it over USB only; restore over USB to apply it"),
        Link::Hub => not_here,
    };

    if inputs {
        if let Some(bt) = &backup.bluetooth {
            if !target.bluetooth_supported {
                if bt.sink == Some(true) || bt.auto_switch == Some(true) {
                    skipped.push("Bluetooth settings (not supported by this firmware)".into());
                }
            } else if !bt.is_complete() && target.bluetooth.is_none() {
                skipped.push(
                    "Bluetooth settings (the backup does not hold all of them, and the device's own could not be read)".into(),
                );
            } else {
                let current = target.bluetooth.unwrap_or_default();
                let mut auto_switch = bt.auto_switch.unwrap_or(current.auto_switch);
                if auto_switch && !target.auto_switch_supported {
                    auto_switch = false;
                    skipped.push("Bluetooth auto switch (not supported by this firmware)".into());
                }
                let want = BluetoothConfig {
                    sink: bt.sink.unwrap_or(current.sink),
                    discoverable: bt.discoverable.unwrap_or(current.discoverable),
                    connectable: bt.connectable.unwrap_or(current.connectable),
                    auto_switch,
                    other_bits: current.other_bits,
                };
                if Some(want) != target.bluetooth {
                    if let Some(u) = usb_only {
                        skipped.push(format!("Bluetooth settings ({u})"));
                    } else {
                        writes.push(WirelessWrite { bluetooth: Some(want), ..WirelessWrite::new(WirelessWriteKind::Bluetooth) });
                    }
                }
            }
        }
        if let Some(airplay) = backup.air_play_enabled {
            if !target.air_play_supported {
                if airplay {
                    skipped.push("AirPlay (not supported by this firmware)".into());
                }
            } else if Some(airplay) != target.air_play_enabled {
                if let Some(u) = usb_only {
                    skipped.push(format!("AirPlay {} ({u})", if airplay { "on" } else { "off" }));
                } else {
                    writes.push(WirelessWrite { on: airplay, ..WirelessWrite::new(WirelessWriteKind::AirPlay) });
                }
            }
        }
    }

    if network {
        if !target.wifi_supported {
            if backup.wifi_enabled == Some(true)
                || backup.control.as_ref().is_some_and(|c| c.udp == Some(true))
                || valid_country(backup.country.as_deref()).is_some()
            {
                skipped.push("Wi-Fi settings (not supported by this firmware)".into());
            }
        } else {
            if let Some(join) = backup.wifi_enabled {
                if Some(join) != target.wifi_enabled {
                    if let Some(n) = not_here {
                        skipped.push(format!("Wi-Fi \"Join This Network\" {} ({n})", if join { "on" } else { "off" }));
                    } else {
                        writes.push(WirelessWrite { on: join, ..WirelessWrite::new(WirelessWriteKind::WifiEnabled) });
                    }
                }
            }
            if let Some(control) = &backup.control {
                // What the device will hold: a queued write's switches when one
                // is waiting. Its queued port can't be read, so the stored one stands.
                let current = target.control.map_or(0, |c| c.bits_to_hold());
                let mut bits = control.bits_over(current);
                let stored = target.control.map_or(0, |c| c.stored_port);
                let mut port = control.port.map_or(stored, |p| p.clamp(0, u16::MAX as i64) as u16);
                if port > 0 && port < 1024 {
                    port = 0;
                }
                let differs = target.control.is_none() || bits != current || port != stored;
                if differs {
                    if let Some(n) = not_here {
                        skipped.push(format!("Wi-Fi control settings ({n})"));
                    } else {
                        // Control without a token answers nobody, unless open mode needs none.
                        let udp = bits & WIFI_UDP_BIT != 0;
                        let open = bits & WIFI_OPEN_BIT != 0;
                        if control.udp == Some(true) && udp && !open && target.control.is_some_and(|c| !c.token_provisioned()) {
                            bits &= !WIFI_UDP_BIT;
                            skipped.push(
                                "Wi-Fi control on (this device has no access token; turn Wi-Fi control on in \
                                 Settings > Connectivity > Wi-Fi, which sets one)"
                                    .into(),
                            );
                        }
                        if target.control.is_none() || bits != current || port != stored {
                            writes.push(WirelessWrite { control_bits: bits, port, ..WirelessWrite::new(WirelessWriteKind::Control) });
                        }
                    }
                }
            }
            if let Some(country) = valid_country(backup.country.as_deref()) {
                if Some(&country) != target.country.as_ref() {
                    if let Some(n) = not_here {
                        skipped.push(format!("Wi-Fi country {country} ({n})"));
                    } else {
                        writes.push(WirelessWrite { country: Some(country), ..WirelessWrite::new(WirelessWriteKind::Country) });
                    }
                }
            }
        }
    }
    writes.sort_by_key(|w| w.kind);
    writes
}

/// Whether to write one control interface's config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfaceDecision {
    None,
    Write,
    Skip,
}

/// Only when it differs, the firmware has it, and the link can carry it. The
/// firmware takes these SETs from its own USB port only, so a board reached
/// through a DSPi Link hub is treated as over Wi-Fi.
pub fn decide_iface(backed_up: bool, differs: bool, supported: bool, can_write: bool, link: Link) -> (IfaceDecision, Option<&'static str>) {
    if !backed_up || (supported && !differs) {
        return (IfaceDecision::None, None);
    }
    if !supported {
        return (IfaceDecision::Skip, Some("not supported by this firmware"));
    }
    if link == Link::Hub {
        return (IfaceDecision::Skip, Some("not changed through a DSPi Link hub; restore over USB to apply it"));
    }
    if !can_write || link == Link::Wifi {
        return (IfaceDecision::Skip, Some("the device takes it over USB only; restore over USB to apply it"));
    }
    (IfaceDecision::Write, None)
}

/// A PIN_CONFIG_* result in words, for a refused write.
pub fn iface_refusal(status: u8, uart: bool) -> String {
    match status {
        0x01 => format!("a pin is out of range or can't carry {}", if uart { "a UART" } else { "I2C" }),
        0x02 => "a pin is already used by an output, a control or the other interface".into(),
        0x05 => if uart { "the baud rate is out of range" } else { "the I2C address is out of range" }.into(),
        0xFF => "the device did not answer".into(),
        s => format!("error 0x{s:02X}"),
    }
}
