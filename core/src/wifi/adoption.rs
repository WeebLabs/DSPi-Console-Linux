//! Settings > Wireless over local USB: joining a network, provisioning the
//! control token, the control switches, scans, Bluetooth settings and the
//! wireless reset (macOS `WiFiAdoption.swift`, Windows `DspDevice.Radio.cs`).
//!
//! Every function blocks (seconds, for a join up to a minute): run them off
//! the GUI thread. The caller checks the board is on local USB first; the
//! device refuses these SETs from the network anyway.
//!
//! The join logic carries the Windows corrections:
//! - the pill is not Active before the join (bug 11, in the snapshot);
//! - NOT_FOUND gives up only after several attempts counted from the landed
//!   write (bug 12);
//! - no 60 s wait with the join switch off, or for a network already joined
//!   (bug 13).
//!
//! The passphrase is wiped after it is sent and never logged.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::radio::{
    bluetooth, commit_security, replies, validate_join, ControlConfig, Country, ErrorKind, Failure, JoinReason, JoinStage, JoinState,
    RadioSnapshot, ScanEntry, ScanStatus, Security, TokenState, WifiStatus,
};
use super::sources::{self, Sources, VbanName};
use super::store::{new_token, RecordStore, StoreError, TokenBackend, WifiRecord};
use crate::ble::{records::BleRecords, UsbFacts};
use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, VcStatus};
use crate::types::{WIRELESS_SOURCE_BLUETOOTH, WIRELESS_SOURCE_VBAN};

/// Every wait and poll. Tests pass short ones.
#[derive(Debug, Clone)]
pub struct Timing {
    pub write_timeout: Duration,
    pub write_poll: Duration,
    pub join_timeout: Duration,
    pub join_poll: Duration,
    /// NOT_FOUND attempts before giving up early (the firmware keeps trying).
    pub not_found_attempts: u16,
    pub address_timeout: Duration,
    pub address_poll: Duration,
    pub live_timeout: Duration,
    pub live_poll: Duration,
    pub busy_attempts: u32,
    pub busy_interval: Duration,
    pub scan_timeout: Duration,
    pub scan_poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        let ms = Duration::from_millis;
        Timing {
            write_timeout: ms(8000),
            write_poll: ms(100),
            join_timeout: ms(60_000),
            join_poll: ms(250),
            not_found_attempts: 3,
            address_timeout: ms(20_000),
            address_poll: ms(250),
            live_timeout: ms(5000),
            live_poll: ms(100),
            busy_attempts: 50,
            busy_interval: ms(100),
            scan_timeout: ms(15_000),
            scan_poll: ms(250),
        }
    }
}

pub type Result<T> = std::result::Result<T, Failure>;

fn status_of(e: crate::transport::DeviceError) -> VcStatus {
    e.status().unwrap_or(VcStatus::VcLength)
}

fn failure(s: VcStatus) -> Failure {
    Failure::from_status(s)
}

/// The radio and the stores one wireless action works with.
pub struct Radio<'a> {
    pub dev: &'a Device,
    pub tokens: &'a dyn TokenBackend,
    pub records: &'a RecordStore,
    /// Which boards have Bluetooth control on.
    pub ble: &'a BleRecords,
    pub timing: Timing,
}

/// One read of the radio's inputs (`Radio::read_inputs`).
#[derive(Debug, Default)]
pub struct InputsReading {
    pub needs_update: bool,
    pub sources: Option<Sources>,
    pub live: Option<bluetooth::Live>,
    pub vban_name: Option<VbanName>,
}

impl Radio<'_> {
    fn read(&self, cmd: &VendorCommand, len: usize) -> Result<Vec<u8>> {
        let d = self.dev.get_len(cmd, 0, len as u16).map_err(|e| failure(status_of(e)))?;
        if d.len() < len {
            return Err(failure(VcStatus::VcLength));
        }
        Ok(d)
    }

    fn write(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> Result<()> {
        match self.dev.set(cmd, value, data, true) {
            VcStatus::Ok => Ok(()),
            s => Err(failure(s)),
        }
    }

    fn write_retrying_busy(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> Result<()> {
        let mut status = VcStatus::VcBusy;
        for attempt in 0..self.timing.busy_attempts.max(1) {
            if attempt > 0 {
                std::thread::sleep(self.timing.busy_interval);
            }
            status = self.dev.set(cmd, value, data, true);
            if !matches!(status, VcStatus::VcBusy | VcStatus::Busy) {
                break;
            }
        }
        match status {
            VcStatus::Ok => Ok(()),
            s => Err(failure(s)),
        }
    }

    /// RADIO.PRESENCE gate: a radio build with a radio fitted.
    pub fn ensure_radio(&self) -> Result<()> {
        if self.dev.implements(&vc::RADIO::WIFI_STATUS) != Some(false) && super::radio::radio_presence(self.dev).map_err(failure)? {
            return Ok(());
        }
        Err(Failure::of(ErrorKind::RadioAbsent))
    }

    pub fn wifi_status(&self) -> Result<WifiStatus> {
        WifiStatus::decode(&self.read(&vc::RADIO::WIFI_STATUS, WifiStatus::LEN)?).ok_or_else(|| failure(VcStatus::VcLength))
    }

    pub fn control_config(&self) -> Result<ControlConfig> {
        ControlConfig::decode(&self.read(&vc::RADIO::CTRL_CONFIG, ControlConfig::LEN)?).ok_or_else(|| failure(VcStatus::VcLength))
    }

    /// Everything the Wireless page shows (GETs only).
    pub fn snapshot(&self) -> Result<RadioSnapshot> {
        self.ensure_radio()?;
        let mac = replies::mac(&self.read(&vc::RADIO::STATUS, 18)?).ok_or_else(|| failure(VcStatus::Error))?;
        let serial = replies::serial(&self.read(&vc::SYS::SERIAL, 16)?).ok_or_else(|| failure(VcStatus::Error))?;
        let wifi = self.wifi_status()?;
        let ssid = replies::ssid(&self.read(&vc::RADIO::WIFI_SSID, 33)?);
        let ip = replies::ip_address(&self.read(&vc::RADIO::NET_STATUS, 8)?);
        let ctrl = self.control_config()?;
        // The stored switch; WIFI_STATUS flag 2 is the join logic's live state.
        let enabled = self.dev.get_len(&vc::RADIO::WIFI_ENABLE, 0, 1).ok().and_then(|d| d.first().map(|&b| b != 0)).unwrap_or(wifi.enabled());
        let token_state = if !ctrl.token_provisioned() {
            TokenState::NotSet
        } else {
            match self.tokens.get(&serial) {
                Ok(Some(_)) => TokenState::SetOnThisComputer,
                Err(StoreError::Locked) => TokenState::KeyringLocked,
                _ => TokenState::SetByAnotherComputer,
            }
        };
        let joined = wifi.state == JoinState::Joined;
        let ble = if self.dev.implements(&vc::RADIO::BLE_STATUS) == Some(false) { None } else { self.dev.get(&vc::RADIO::BLE_STATUS, 0).ok() };
        Ok(RadioSnapshot {
            serial,
            mac,
            wifi_state: wifi.state,
            wifi_reason: wifi.reason,
            wifi_enabled: enabled,
            key_stored: ssid.is_some() && wifi.key_stored(),
            ssid,
            rssi: joined.then_some(wifi.rssi),
            channel: joined.then_some(wifi.channel),
            // Bug 11: CTRL_CONFIG's flag mirrors the switch; control works once
            // the device is also joined with an address.
            control_live: ctrl.udp_live() && joined && ip.is_some(),
            ip_address: ip,
            control_enabled: ctrl.udp_stored(),
            token_state,
            port: ctrl.port_in_use,
            stored_port: ctrl.stored_port,
            open_mode: ctrl.open_stored(),
            open_mode_live: ctrl.open_live(),
            write_pending: wifi.write_pending() || ctrl.write_pending(),
            country: self.dev.get(&vc::RADIO::WIFI_COUNTRY, 0).ok().and_then(|d| Country::decode(&d)),
            ble_supported: ble.is_some(),
            ble_enabled: ctrl.ble_stored(),
            ble_live: ctrl.ble_live(),
            ble_address: ble.and_then(|b| UsbFacts::parse(&[ctrl.bits], &b)).and_then(|f| f.address),
        })
    }

    /// Until no radio settings write is queued. A failed read is retried (the
    /// flash write can stall a transfer); a gone device is not.
    fn wait_for_write(&self, deadline: ErrorKind) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < self.timing.write_timeout {
            match self.dev.get_len(&vc::RADIO::WIFI_STATUS, 0, WifiStatus::LEN as u16) {
                Err(e) if status_of(e.clone()) == VcStatus::NoDevice => return Err(Failure::of(ErrorKind::Disconnected)),
                Ok(d) if WifiStatus::decode(&d).is_some_and(|s| !s.write_pending()) => return Ok(()),
                _ => {}
            }
            std::thread::sleep(self.timing.write_poll);
        }
        Err(Failure::of(deadline))
    }

    fn join_failure(reason: JoinReason) -> Failure {
        match reason {
            JoinReason::AuthFailed | JoinReason::Handshake => Failure::of(ErrorKind::WrongPassphrase),
            JoinReason::NotFound => Failure::of(ErrorKind::NetworkNotFound),
            r => Failure { kind: ErrorKind::JoinFailed, join_reason: r, status: None },
        }
    }

    /// After the write landed, so the attempt count starts from zero for this
    /// network (bug 12: not a baseline taken before it).
    fn wait_for_join(&self, baseline_joins: u16) -> Result<()> {
        let start = Instant::now();
        loop {
            let w = self.wifi_status()?;
            if w.state == JoinState::Joined && w.joins != baseline_joins {
                return Ok(());
            }
            if w.state == JoinState::Failed {
                return Err(Self::join_failure(w.reason));
            }
            // Bug 13: with the join switch off the device never tries.
            if w.state == JoinState::Off {
                return Err(Failure::of(ErrorKind::WifiOff));
            }
            if w.reason == JoinReason::NotFound && w.attempts >= self.timing.not_found_attempts {
                return Err(Failure::of(ErrorKind::NetworkNotFound));
            }
            if start.elapsed() >= self.timing.join_timeout {
                return Err(match w.reason {
                    JoinReason::AuthFailed | JoinReason::Handshake => Failure::of(ErrorKind::WrongPassphrase),
                    JoinReason::NotFound => Failure::of(ErrorKind::NetworkNotFound),
                    _ => Failure::of(ErrorKind::TimedOut),
                });
            }
            std::thread::sleep(self.timing.join_poll);
        }
    }

    fn wait_for_address(&self) -> Result<String> {
        let start = Instant::now();
        loop {
            if let Some(ip) = replies::ip_address(&self.read(&vc::RADIO::NET_STATUS, 8)?) {
                return Ok(ip);
            }
            if start.elapsed() >= self.timing.address_timeout {
                return Err(Failure::of(ErrorKind::NoAddress));
            }
            std::thread::sleep(self.timing.address_poll);
        }
    }

    /// Send a network and wait for the join and an address. The password goes
    /// to the device and is wiped here.
    pub fn join(&self, ssid: &str, password: &str, security: Security, progress: &dyn Fn(JoinStage)) -> Result<RadioSnapshot> {
        if let Some(k) = validate_join(ssid, password, security) {
            return Err(Failure::of(k));
        }
        let mut key: Vec<u8> = if security == Security::Open { Vec::new() } else { password.as_bytes().to_vec() };
        let r = (|| {
            self.ensure_radio()?;
            progress(JoinStage::SendingNetwork);
            // Its password stays when the stored network is joined again
            // without typing it. Automatic would store WPA2, whatever it was.
            let stored = if security == Security::Auto && key.is_empty() { self.stored_security(ssid)? } else { None };
            let commit = commit_security(security, password, stored);
            self.write(&vc::RADIO::WIFI_SSID, 0, ssid.as_bytes())?;
            if !key.is_empty() {
                self.write(&vc::RADIO::WIFI_PASSPHRASE, 0, &key[..key.len().min(32)])?;
                if key.len() > 32 {
                    self.write(&vc::RADIO::WIFI_PASSPHRASE, 1, &key[32..])?;
                }
            }
            key.iter_mut().for_each(|b| *b = 0);
            self.write(&vc::RADIO::WIFI_COMMIT, 0, &[commit as u8])?;
            progress(JoinStage::Saving);
            // Read at once: its join count tells the new join from the old.
            let baseline = self.wifi_status()?;
            self.wait_for_write(ErrorKind::TimedOut)?;
            // The landed write restarts the join (and zeroes the attempts) only
            // when the record changed: still joined with the same count means
            // the device already held this network (bug 13).
            let landed = self.wifi_status()?;
            progress(JoinStage::Connecting);
            if !(landed.state == JoinState::Joined && landed.joins == baseline.joins) {
                self.wait_for_join(baseline.joins)?;
            }
            progress(JoinStage::WaitingForAddress);
            let ip = self.wait_for_address()?;
            let snap = self.snapshot()?;
            if snap.token_state == TokenState::SetOnThisComputer {
                let _ = self.records.touch_host(&snap.serial, &ip, if snap.port != 0 { snap.port } else { super::wire::DEFAULT_PORT });
            }
            Ok(snap)
        })();
        key.iter_mut().for_each(|b| *b = 0);
        r
    }

    /// The security the device has stored for `ssid`: None unless it is the
    /// stored network and has a password.
    fn stored_security(&self, ssid: &str) -> Result<Option<Security>> {
        let b = self.read(&vc::RADIO::WIFI_SSID, 33)?;
        let n = (b[0] as usize).min(32);
        if b[1..1 + n] != *ssid.as_bytes() {
            return Ok(None);
        }
        let w = self.wifi_status()?;
        Ok(w.key_stored().then(|| Security::from_u8(w.security).filter(|s| !matches!(s, Security::Open)).unwrap_or(Security::Auto)))
    }

    /// WIFI_FORGET scope 0: the stored network only.
    pub fn forget_network(&self) -> Result<RadioSnapshot> {
        self.ensure_radio()?;
        self.write_retrying_busy(&vc::RADIO::WIFI_FORGET, 0, &[bluetooth::FORGET_NETWORK])?;
        self.wait_for_write(ErrorKind::TimedOut)?;
        self.snapshot()
    }

    /// The "join this network" switch.
    pub fn set_join_enabled(&self, on: bool) -> Result<RadioSnapshot> {
        self.ensure_radio()?;
        self.write_retrying_busy(&vc::RADIO::WIFI_ENABLE, 0, &[on as u8])?;
        self.wait_for_write(ErrorKind::TimedOut)?;
        self.snapshot()
    }

    /// A token someone else may hold is only replaced after asking.
    fn may_replace(&self, state: TokenState, allowed: bool) -> Result<()> {
        match state {
            TokenState::SetByAnotherComputer if !allowed => Err(Failure::of(ErrorKind::NeedsConfirmation)),
            TokenState::KeyringLocked if !allowed => Err(Failure::of(ErrorKind::TokenStoreUnavailable)),
            _ => Ok(()),
        }
    }

    /// Make a fresh token and switch UDP control on (adoption). The token is
    /// stored here before it goes to the device (a token no store holds locks
    /// everyone out), and put back if the device write fails. A token another
    /// computer set is replaced only with `allow_replace`.
    pub fn provision(&self, port: Option<u16>, allow_replace: bool, name: Option<&str>) -> Result<RadioSnapshot> {
        let snap = self.snapshot()?;
        let p = port.unwrap_or(snap.stored_port);
        if p != 0 && p < 1024 {
            return Err(Failure::of(ErrorKind::InvalidPort));
        }
        self.may_replace(snap.token_state, allow_replace)?;
        self.provision_token(&snap.serial)?;
        // Bluetooth and open-mode bits are kept: a new token does not change who may connect.
        let before = self.control_config()?;
        self.write_retrying_busy(&vc::RADIO::CTRL_CONFIG, 0, &ControlConfig::payload(before.bits | ControlConfig::UDP, p))?;
        self.wait_for_write(ErrorKind::TimedOut)?;
        let start = Instant::now();
        let ctrl = loop {
            let c = self.control_config()?;
            if c.token_provisioned() && c.udp_live() {
                break c;
            }
            if start.elapsed() >= self.timing.live_timeout {
                return Err(Failure::of(ErrorKind::TimedOut));
            }
            std::thread::sleep(self.timing.live_poll);
        };
        let existing = self.records.get(&snap.serial);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let rec = WifiRecord {
            serial: snap.serial.clone(),
            mac: Some(snap.mac.clone()),
            name: name.filter(|n| !n.trim().is_empty()).map(String::from).or(existing.as_ref().and_then(|r| r.name.clone())),
            port: if ctrl.port_in_use != 0 { ctrl.port_in_use } else { super::wire::DEFAULT_PORT },
            last_host: snap.ip_address.clone().or(existing.as_ref().and_then(|r| r.last_host.clone())),
            token_set_here: true,
            open_mode: ctrl.open_stored(),
            adopted_at: existing.map(|r| r.adopted_at).filter(|&t| t != 0).unwrap_or(now),
        };
        if let Err(e) = self.records.put(rec) {
            log::warn!("[WIFI] record for {} not saved: {e}", snap.serial);
        }
        self.snapshot()
    }

    /// Switch Bluetooth control on, keeping the other bits and the port. The
    /// token and open mode are Wi-Fi's too: a token is made only when open
    /// mode is off and this computer has none.
    pub fn enable_ble(&self, allow_replace: bool) -> Result<RadioSnapshot> {
        let snap = self.snapshot()?;
        if !snap.ble_supported {
            return Err(Failure::of(ErrorKind::BluetoothUnsupported));
        }
        if !snap.open_mode && snap.token_state != TokenState::SetOnThisComputer {
            self.may_replace(snap.token_state, allow_replace)?;
            self.provision_token(&snap.serial)?;
        }
        let c = self.control_config()?;
        self.write_retrying_busy(&vc::RADIO::CTRL_CONFIG, 0, &ControlConfig::payload(c.bits | ControlConfig::BLE, c.stored_port))?;
        self.wait_for_write(ErrorKind::TimedOut)?;
        let start = Instant::now();
        while !self.control_config()?.ble_live() {
            if start.elapsed() >= self.timing.live_timeout {
                return Err(Failure::of(ErrorKind::TimedOut));
            }
            std::thread::sleep(self.timing.live_poll);
        }
        let snap = self.snapshot()?;
        self.note_ble(&snap);
        Ok(snap)
    }

    /// A fresh token, and nothing else: any other holder loses access.
    pub fn new_token(&self) -> Result<RadioSnapshot> {
        let snap = self.snapshot()?;
        self.provision_token(&snap.serial)?;
        self.snapshot()
    }

    /// Switch Bluetooth control off. The device drops its central at once.
    pub fn disable_ble(&self) -> Result<RadioSnapshot> {
        self.change_control_bits(|b| b & !ControlConfig::BLE)
    }

    /// Remember whether Bluetooth control is on, the reason Console uses
    /// Bluetooth at all. A board never seen with it on gets no record.
    /// True when that is news.
    pub fn note_ble(&self, snap: &RadioSnapshot) -> bool {
        if !snap.ble_supported || !(snap.ble_enabled || self.ble.get(&snap.serial).is_some()) {
            return false;
        }
        self.ble.update(&snap.serial, |r| {
            r.control_on = snap.ble_enabled;
            r.open_mode = snap.open_mode;
            if snap.ble_address.is_some() {
                r.address = snap.ble_address.clone();
            }
        })
    }

    /// The same from as few reads as it takes, for a board just plugged in.
    pub fn learn_ble(&self) -> bool {
        if self.dev.implements(&vc::RADIO::BLE_STATUS) != Some(true) {
            return false;
        }
        let read = || -> Option<bool> {
            let ctrl = ControlConfig::decode(&self.dev.get(&vc::RADIO::CTRL_CONFIG, 0).ok()?)?;
            let serial = replies::serial(&self.read(&vc::SYS::SERIAL, 16).ok()?)?;
            if !ctrl.ble_stored() && self.ble.get(&serial).is_none() {
                return None;
            }
            let status = self.dev.get(&vc::RADIO::BLE_STATUS, 0).ok()?;
            let facts = UsbFacts::parse(&[ctrl.bits], &status)?;
            let name = self.dev.get(&vc::SYS::DEVICE_NAME, 0).ok().map(|n| super::wire::holder_name(&n)).filter(|n| !n.is_empty());
            Some(self.ble.update(&serial, |r| {
                r.control_on = facts.control_on;
                r.open_mode = facts.open_mode;
                r.address = facts.address.clone().or(r.address.take());
                r.name = name.clone().or(r.name.take());
            }))
        };
        read().unwrap_or(false)
    }

    /// Switch UDP control off, keeping the port and the token. Open mode is
    /// kept as stored, so switching back on restores the same access (macOS
    /// `WiFiAdoption.disableControl`).
    pub fn disable_control(&self) -> Result<RadioSnapshot> {
        self.change_control_bits(|b| b & !ControlConfig::UDP)
    }

    /// Open mode on or off; the other bits and the port are kept.
    pub fn set_open_mode(&self, on: bool) -> Result<RadioSnapshot> {
        let snap = self.change_control_bits(|b| if on { b | ControlConfig::OPEN } else { b & !ControlConfig::OPEN })?;
        if let Some(mut r) = self.records.get(&snap.serial) {
            r.open_mode = snap.open_mode;
            let _ = self.records.put(r);
        }
        Ok(snap)
    }

    /// A fresh token: stored here before it goes to the device (a token no
    /// store holds locks everyone out), and put back if the write fails.
    fn provision_token(&self, serial: &str) -> Result<()> {
        let saved = self.tokens.get(serial).map_err(|_| Failure::of(ErrorKind::TokenStoreUnavailable))?;
        let mut token = new_token();
        self.tokens.set(serial, &token).map_err(|_| Failure::of(ErrorKind::TokenStoreUnavailable))?;
        let sent = self.write_retrying_busy(&vc::RADIO::CTRL_TOKEN, 0, &token);
        token.iter_mut().for_each(|b| *b = 0);
        if let Err(e) = sent {
            let _ = match saved {
                Some(t) => self.tokens.set(serial, &t),
                None => self.tokens.remove(serial),
            };
            return Err(e);
        }
        self.wait_for_write(ErrorKind::TimedOut)
    }

    fn change_control_bits(&self, change: impl Fn(u8) -> u8) -> Result<RadioSnapshot> {
        self.ensure_radio()?;
        let c = self.control_config()?;
        self.write_retrying_busy(&vc::RADIO::CTRL_CONFIG, 0, &ControlConfig::payload(change(c.bits), c.stored_port))?;
        self.wait_for_write(ErrorKind::TimedOut)?;
        let snap = self.snapshot()?;
        self.note_ble(&snap);
        Ok(snap)
    }

    /// WIFI_FORGET scope 1: every radio setting, the token, every pairing.
    /// Accepted means queued, so this computer's token and record go as soon
    /// as the device accepts it. A reset the device refused changes nothing
    /// here (bug 15: nothing else is thrown away either).
    pub fn reset_wireless(&self) -> Result<RadioSnapshot> {
        self.ensure_radio()?;
        let serial = replies::serial(&self.read(&vc::SYS::SERIAL, 16)?).ok_or_else(|| failure(VcStatus::Error))?;
        self.write_retrying_busy(&vc::RADIO::WIFI_FORGET, 0, &[bluetooth::FORGET_EVERYTHING])?;
        let _ = self.tokens.remove(&serial);
        let _ = self.records.remove(&serial);
        // The reset also erases the board's Bluetooth address.
        self.ble.remove(&serial);
        self.wait_for_write(ErrorKind::StillSaving)?;
        self.snapshot()
    }

    // ── Scan ──

    /// Start a scan, wait for it, and read every result.
    pub fn scan(&self, hidden_ssid: Option<&str>) -> Result<Vec<ScanEntry>> {
        self.ensure_radio()?;
        self.write_retrying_busy(&vc::RADIO::WIFI_SCAN, 0, &super::radio::scan_start(hidden_ssid))?;
        let start = Instant::now();
        let status = loop {
            let s = ScanStatus::decode(&self.read(&vc::RADIO::WIFI_SCAN, 16)?).ok_or_else(|| failure(VcStatus::VcLength))?;
            if s.done() || s.failed() {
                break s;
            }
            if start.elapsed() >= self.timing.scan_timeout {
                return Err(Failure::of(ErrorKind::TimedOut));
            }
            std::thread::sleep(self.timing.scan_poll);
        };
        if status.failed() {
            return Err(Failure { kind: ErrorKind::DeviceRefused, join_reason: JoinReason::None, status: Some(VcStatus::Error) });
        }
        let mut out = Vec::new();
        let mut first = 0u16;
        loop {
            let d = self.dev.get_len(&vc::RADIO::WIFI_SCAN_RESULTS, first, 4 + 5 * 44).map_err(|e| failure(status_of(e)))?;
            let Some((total, _, entries)) = super::radio::decode_scan_results(&d) else { break };
            if entries.is_empty() {
                break;
            }
            first += entries.len() as u16;
            out.extend(entries);
            if first >= total as u16 {
                break;
            }
        }
        Ok(out)
    }

    // ── Bluetooth ──

    /// The radio's inputs: every row of RADIO.WL_SOURCES, the Bluetooth
    /// status and the VBAN stream name (GETs only).
    pub fn read_inputs(&self) -> InputsReading {
        if self.dev.implements(&vc::RADIO::WL_SOURCES) == Some(false) {
            return InputsReading { needs_update: true, ..Default::default() };
        }
        let sources = self.dev.get_len(&vc::RADIO::WL_SOURCES, 0, sources::REPLY_LEN).ok().and_then(|d| Sources::decode(&d));
        // Firmware that builds the VBAN row has the name command.
        let vban = sources.as_ref().and_then(|s| s.row(WIRELESS_SOURCE_VBAN)).is_some_and(|r| r.is_built());
        let vban_name = (vban && self.dev.implements(&vc::RADIO::VBAN_NAME) != Some(false))
            .then(|| self.dev.get(&vc::RADIO::VBAN_NAME, 0).ok().and_then(|d| VbanName::decode(&d)))
            .flatten();
        InputsReading { needs_update: false, sources, live: self.bt_live().ok(), vban_name }
    }

    /// The settings of one WL_SOURCES row. The device stores them later: the
    /// row reads `queued` until then.
    pub fn write_source(&self, row: u8, settings: u8) -> Result<()> {
        self.write_retrying_busy(&vc::RADIO::WL_SOURCES, 0, &[row, settings])
    }

    pub fn write_vban_name(&self, name: &str) -> Result<()> {
        self.write_retrying_busy(&vc::RADIO::VBAN_NAME, 0, &VbanName::payload(name))
    }

    pub fn bt_live(&self) -> Result<bluetooth::Live> {
        let d = self.dev.get(&vc::RADIO::BT_AUDIO_STATUS, 0).map_err(|e| failure(status_of(e)))?;
        bluetooth::Live::from_status(&d).ok_or_else(|| failure(VcStatus::VcLength))
    }

    /// Write the Bluetooth switches. VC_STATE: the sink cannot go off while
    /// Bluetooth is the input source.
    pub fn set_bt_config(&self, c: bluetooth::Config) -> Result<()> {
        self.ensure_radio()?;
        self.write_source(WIRELESS_SOURCE_BLUETOOTH, c.raw())?;
        self.wait_for_write(ErrorKind::StillSaving)
    }

    /// WIFI_FORGET scope 2: every Bluetooth pairing and nothing else.
    pub fn forget_pairings(&self) -> Result<bluetooth::Live> {
        self.ensure_radio()?;
        self.write_retrying_busy(&vc::RADIO::WIFI_FORGET, 0, &[bluetooth::FORGET_PAIRINGS])?;
        self.wait_for_write(ErrorKind::StillSaving)?;
        self.bt_live()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::{device, MockTransport};
    use crate::wifi::store::MemoryTokens;
    use std::sync::{Arc, Mutex};

    const SERIAL: &str = "E66138935F2A1B2C";

    /// A radio over USB: GETs answer from the state, SETs change it, a
    /// flash write lands after `write_polls` WIFI_STATUS reads, and the join
    /// follows `script` (one WIFI_STATUS per poll once the write landed).
    #[derive(Clone)]
    struct Radio0 {
        state: u8,
        reason: u8,
        security: u8,
        flags: u8,
        attempts: u16,
        joins: u16,
        ip: Option<[u8; 4]>,
        ssid: Vec<u8>,
        enable: u8,
        ctrl_bits: u8,
        ctrl_flags: u8,
        port: u16,
        bt: u8,
        bonds: u8,
        /// The firmware has RADIO.BLE_STATUS.
        ble: bool,
        write_polls_left: u32,
        write_polls: u32,
        /// (state, reason, attempts, joins delta, ip after) applied per poll after the write lands.
        script: Vec<(u8, u8, u16, u16, bool)>,
        refuse: Vec<(u16, VcStatus)>,
        sets: Vec<(u16, u16, Vec<u8>)>,
        presence: u8,
        busy_token: u32,
    }

    impl Default for Radio0 {
        fn default() -> Self {
            Radio0 {
                state: 0,
                reason: 0,
                security: 0,
                flags: 0x02,
                attempts: 0,
                joins: 0,
                ip: None,
                ssid: Vec::new(),
                enable: 1,
                ctrl_bits: 0,
                ctrl_flags: 0,
                port: 0,
                bt: 0x07,
                bonds: 2,
                ble: true,
                write_polls_left: 0,
                write_polls: 2,
                script: Vec::new(),
                refuse: Vec::new(),
                sets: Vec::new(),
                presence: 0,
                busy_token: 0,
            }
        }
    }

    impl Radio0 {
        fn queue_write(&mut self) {
            self.flags |= 0x04;
            self.write_polls_left = self.write_polls;
        }

        fn wifi_status(&mut self) -> Vec<u8> {
            if self.flags & 0x04 != 0 {
                if self.write_polls_left == 0 {
                    self.flags &= !0x04;
                    if self.ctrl_flags & 0x02 != 0 {
                        self.ctrl_flags &= !0x02;
                    }
                } else {
                    self.write_polls_left -= 1;
                }
            } else if !self.script.is_empty() {
                let (st, rs, at, dj, ip) = self.script.remove(0);
                self.state = st;
                self.reason = rs;
                self.attempts = at;
                self.joins += dj;
                self.ip = ip.then_some([192, 168, 1, 50]);
            }
            let mut b = vec![0u8; 40];
            b[0] = self.state;
            b[1] = self.reason;
            b[2] = self.security;
            b[3] = self.flags;
            b[4] = (-58i8) as u8;
            b[5] = 6;
            b[12..14].copy_from_slice(&self.attempts.to_le_bytes());
            b[14..16].copy_from_slice(&self.joins.to_le_bytes());
            b
        }

        fn answer(&mut self, r: &crate::transport::CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
            let id = r.id();
            if let Some(i) = self.refuse.iter().position(|(c, _)| *c == id) {
                return Err(self.refuse.remove(i).1);
            }
            if r.dir == crate::transport::Dir::Set {
                self.sets.push((id, r.w_value, r.payload.clone()));
                return self.set(id, &r.payload);
            }
            let ctrl_live = if self.ctrl_bits & 1 != 0 && self.ctrl_flags & 1 != 0 { 0x04 } else { 0 } | if self.ctrl_bits & 2 != 0 { 0x10 } else { 0 };
            Ok(match id {
                x if x == vc::RADIO::PRESENCE.id => vec![self.presence, 1, 0, 0, 0, 0, 0, 0],
                x if x == vc::RADIO::STATUS.id => {
                    let mut s = vec![0u8; 32];
                    s[12..18].copy_from_slice(&[0x28, 0xcd, 0xc1, 1, 2, 3]);
                    s
                }
                x if x == vc::SYS::SERIAL.id => SERIAL.as_bytes().to_vec(),
                x if x == vc::RADIO::WIFI_STATUS.id => self.wifi_status(),
                x if x == vc::RADIO::WIFI_SSID.id => {
                    let mut b = vec![self.ssid.len() as u8];
                    b.extend(&self.ssid);
                    b.resize(33, 0);
                    b
                }
                x if x == vc::RADIO::NET_STATUS.id => {
                    let mut b = vec![0u8; 68];
                    if let Some(ip) = self.ip {
                        b[1] = 0x03;
                        b[4..8].copy_from_slice(&ip);
                    }
                    b
                }
                x if x == vc::RADIO::CTRL_CONFIG.id => {
                    let p = if self.port == 0 { 43715 } else { self.port };
                    let mut b = vec![self.ctrl_bits, self.ctrl_flags | ctrl_live, 0, 0, 0, 0, 0, 0];
                    b[2..4].copy_from_slice(&self.port.to_le_bytes());
                    b[4..6].copy_from_slice(&p.to_le_bytes());
                    b
                }
                x if x == vc::RADIO::WIFI_ENABLE.id => vec![self.enable],
                x if x == vc::RADIO::WL_SOURCES.id => vec![3, 4, 0, 0, self.bt, self.bt, 0x0F, 0, 0, 0, 0x0B, 0, 0, 0, 0x08, 0],
                x if x == vc::RADIO::BLE_STATUS.id && self.ble => {
                    let mut b = vec![0u8; 52];
                    b[0] = 0x20;
                    b[4..10].copy_from_slice(&[0xC6, 5, 4, 3, 2, 1]);
                    b
                }
                x if x == vc::RADIO::WIFI_COUNTRY.id => b"DEDE\0\0".to_vec(),
                x if x == vc::RADIO::BT_AUDIO_STATUS.id => {
                    let mut b = vec![0u8; 256];
                    b[0] = 1;
                    b[25] = self.bonds;
                    b
                }
                _ => return Err(VcStatus::VcUnknown),
            })
        }

        fn set(&mut self, id: u16, p: &[u8]) -> std::result::Result<Vec<u8>, VcStatus> {
            match id {
                x if x == vc::RADIO::WIFI_SSID.id => self.ssid = p.to_vec(),
                x if x == vc::RADIO::WIFI_COMMIT.id => self.queue_write(),
                x if x == vc::RADIO::WIFI_ENABLE.id => {
                    self.enable = p[0];
                    self.queue_write();
                }
                x if x == vc::RADIO::CTRL_TOKEN.id => {
                    if self.busy_token > 0 {
                        self.busy_token -= 1;
                        return Err(VcStatus::VcBusy);
                    }
                    self.ctrl_flags |= 0x01;
                    self.queue_write();
                }
                x if x == vc::RADIO::CTRL_CONFIG.id => {
                    self.ctrl_bits = p[0];
                    self.port = u16::from_le_bytes([p[2], p[3]]);
                    self.queue_write();
                }
                x if x == vc::RADIO::WIFI_FORGET.id => {
                    match p[0] {
                        0 => self.ssid.clear(),
                        1 => {
                            self.ssid.clear();
                            self.ctrl_bits = 0;
                            self.ctrl_flags = 0;
                            self.bonds = 0;
                        }
                        2 => self.bonds = 0,
                        _ => return Err(VcStatus::VcValue),
                    }
                    self.queue_write();
                }
                x if x == vc::RADIO::WL_SOURCES.id => {
                    assert_eq!(p[0], WIRELESS_SOURCE_BLUETOOTH);
                    self.bt = p[1];
                    self.queue_write();
                }
                _ => {}
            }
            Ok(Vec::new())
        }
    }

    struct Rig {
        radio: Arc<Mutex<Radio0>>,
        dev: Device,
        tokens: MemoryTokens,
        records: RecordStore,
        ble: BleRecords,
        dir: std::path::PathBuf,
    }

    impl Rig {
        fn new(r: Radio0) -> Rig {
            let radio = Arc::new(Mutex::new(r));
            let rr = Arc::clone(&radio);
            let t = MockTransport::new(move |req| rr.lock().unwrap().answer(req));
            let (dev, _) = device(t);
            let dir = std::env::temp_dir().join(format!("dspi-adopt-{}-{:x}", std::process::id(), u64::from_le_bytes(new_token())));
            Rig { radio, dev, tokens: MemoryTokens::default(), records: RecordStore::in_dir(&dir), ble: BleRecords::in_dir(&dir), dir }
        }

        fn r(&self) -> Radio<'_> {
            let ms = Duration::from_millis;
            Radio {
                dev: &self.dev,
                tokens: &self.tokens,
                records: &self.records,
                ble: &self.ble,
                timing: Timing {
                    write_timeout: ms(500),
                    write_poll: ms(1),
                    join_timeout: ms(300),
                    join_poll: ms(1),
                    address_timeout: ms(100),
                    address_poll: ms(1),
                    live_timeout: ms(100),
                    live_poll: ms(1),
                    busy_interval: ms(1),
                    scan_timeout: ms(100),
                    scan_poll: ms(1),
                    ..Timing::default()
                },
            }
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn stages() -> (Arc<Mutex<Vec<JoinStage>>>, impl Fn(JoinStage)) {
        let v = Arc::new(Mutex::new(Vec::new()));
        let w = Arc::clone(&v);
        (v, move |s| w.lock().unwrap().push(s))
    }

    /// Joining the stored network again with the password left empty keeps
    /// its password and security; a new network never gets the old key.
    #[test]
    fn a_blank_password_keeps_only_the_same_networks_key() {
        for (name, flags, security, commit) in [
            ("home", 0x13, Security::Wpa3, Security::Wpa3),
            ("home", 0x13, Security::Wpa2Wpa3, Security::Wpa2Wpa3),
            ("cafe", 0x13, Security::Wpa2, Security::Open),
            ("hom", 0x13, Security::Wpa2, Security::Open),
            ("home", 0x03, Security::Open, Security::Open),
        ] {
            let rig = Rig::new(Radio0 {
                ssid: b"home".to_vec(),
                flags,
                security: security as u8,
                script: vec![(2, 0, 1, 0, false), (3, 0, 1, 1, true)],
                ..Radio0::default()
            });
            rig.r().join(name, "", Security::Auto, &|_| {}).unwrap();
            let sets = rig.radio.lock().unwrap().sets.clone();
            assert_eq!(sets.iter().map(|s| s.0).collect::<Vec<_>>(), [vc::RADIO::WIFI_SSID.id, vc::RADIO::WIFI_COMMIT.id]);
            assert_eq!(sets[1].2, vec![commit as u8], "{name} {flags:#x}");
        }
        // Chosen "None" is meant.
        let rig = Rig::new(Radio0 { ssid: b"home".to_vec(), flags: 0x13, security: 2, script: vec![(3, 0, 1, 1, true)], ..Radio0::default() });
        rig.r().join("home", "", Security::Open, &|_| {}).unwrap();
        assert_eq!(rig.radio.lock().unwrap().sets[1].2, vec![Security::Open as u8]);
    }

    /// A locked keyring is said to be locked, not taken for another
    /// computer's token, and nothing is replaced behind it.
    #[test]
    fn a_locked_keyring_is_not_another_computer() {
        let rig = Rig::new(Radio0 { ctrl_bits: 1, ctrl_flags: 1, ..Radio0::default() });
        *rig.tokens.fail.lock().unwrap() = Some(StoreError::Locked);
        let snap = rig.r().snapshot().unwrap();
        assert_eq!(snap.token_state, TokenState::KeyringLocked);
        assert_eq!(rig.r().provision(None, false, None).unwrap_err().kind, ErrorKind::TokenStoreUnavailable);
        assert!(rig.radio.lock().unwrap().sets.is_empty());
    }

    /// A lost read says so, not that there is no radio.
    #[test]
    fn a_lost_presence_read_is_not_an_absent_radio() {
        let rig = Rig::new(Radio0 { refuse: vec![(vc::RADIO::PRESENCE.id, VcStatus::Timeout)], ..Radio0::default() });
        assert_eq!(rig.r().snapshot().unwrap_err().kind, ErrorKind::TimedOut);
        assert!(rig.r().snapshot().is_ok(), "the next one is fine");
        let rig = Rig::new(Radio0 { presence: 1, ..Radio0::default() });
        assert_eq!(rig.r().snapshot().unwrap_err().kind, ErrorKind::RadioAbsent);
    }

    #[test]
    fn join_happy_path_sends_the_network_and_waits_for_an_address() {
        let rig = Rig::new(Radio0 { script: vec![(2, 0, 1, 0, false), (2, 0, 1, 0, false), (3, 0, 1, 1, true)], ..Radio0::default() });
        let (seen, progress) = stages();
        let snap = rig.r().join("home", "correct horse", Security::Wpa2, &progress).unwrap();
        assert_eq!(snap.ssid.as_deref(), Some("home"));
        assert_eq!(snap.ip_address.as_deref(), Some("192.168.1.50"));
        let sets = rig.radio.lock().unwrap().sets.clone();
        let ids: Vec<u16> = sets.iter().map(|s| s.0).collect();
        assert_eq!(ids, vec![vc::RADIO::WIFI_SSID.id, vc::RADIO::WIFI_PASSPHRASE.id, vc::RADIO::WIFI_COMMIT.id]);
        assert_eq!(sets[1].2, b"correct horse");
        assert_eq!(sets[2].2, vec![Security::Wpa2 as u8]);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![JoinStage::SendingNetwork, JoinStage::Saving, JoinStage::Connecting, JoinStage::WaitingForAddress]
        );
    }

    #[test]
    fn long_passphrase_goes_in_two_halves_and_open_networks_send_none() {
        let rig = Rig::new(Radio0 { script: vec![(3, 0, 1, 1, true)], ..Radio0::default() });
        let pmk = "ab".repeat(32);
        rig.r().join("home", &pmk, Security::Wpa2, &|_| {}).unwrap();
        let sets = rig.radio.lock().unwrap().sets.clone();
        let halves: Vec<(u16, usize)> = sets.iter().filter(|s| s.0 == vc::RADIO::WIFI_PASSPHRASE.id).map(|s| (s.1, s.2.len())).collect();
        assert_eq!(halves, vec![(0, 32), (1, 32)]);
        let rig = Rig::new(Radio0 { script: vec![(3, 0, 1, 1, true)], ..Radio0::default() });
        rig.r().join("cafe", "", Security::Auto, &|_| {}).unwrap();
        let sets = rig.radio.lock().unwrap().sets.clone();
        assert!(sets.iter().all(|s| s.0 != vc::RADIO::WIFI_PASSPHRASE.id));
        assert_eq!(sets.iter().find(|s| s.0 == vc::RADIO::WIFI_COMMIT.id).unwrap().2, vec![Security::Open as u8]);
    }

    #[test]
    fn wrong_passphrase_and_failed_join_are_told_apart() {
        let rig = Rig::new(Radio0 { script: vec![(2, 0, 1, 0, false), (5, 2, 2, 0, false)], ..Radio0::default() });
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::WrongPassphrase);
        let rig = Rig::new(Radio0 { script: vec![(5, 7, 1, 0, false)], ..Radio0::default() });
        let e = rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err();
        assert_eq!((e.kind, e.join_reason), (ErrorKind::JoinFailed, JoinReason::Ioctl));
    }

    /// Windows bug 12: join gave up after one NOT_FOUND (a stale attempt
    /// baseline). The count after the write landed is what matters.
    #[test]
    fn regression_bug12_not_found_gives_up_only_after_several_attempts() {
        // Before the write lands the old network had 9 attempts; the landed
        // write zeroes them and the new network is found on attempt 2.
        let mut r = Radio0 { attempts: 9, reason: 1, state: 4, ..Radio0::default() };
        r.script = vec![(2, 0, 0, 0, false), (4, 1, 1, 0, false), (2, 1, 2, 0, false), (3, 0, 2, 1, true)];
        let rig = Rig::new(r);
        assert!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).is_ok());
        // Three NOT_FOUND attempts in a row: given up early, before the timeout.
        let r = Radio0 { script: vec![(4, 1, 1, 0, false), (4, 1, 2, 0, false), (4, 1, 3, 0, false), (4, 1, 3, 0, false)], ..Radio0::default() };
        let rig = Rig::new(r);
        let start = Instant::now();
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::NetworkNotFound);
        assert!(start.elapsed() < Duration::from_millis(250));
    }

    /// Windows bug 13: join waited out the timeout with the join switch off,
    /// or for a network already joined.
    #[test]
    fn regression_bug13_no_needless_wait() {
        // Join switch off: the device settles in OFF.
        let rig = Rig::new(Radio0 { enable: 0, script: vec![(0, 0, 0, 0, false)], ..Radio0::default() });
        let start = Instant::now();
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::WifiOff);
        assert!(start.elapsed() < Duration::from_millis(250));
        // Already joined to this network: the landed write did not restart it.
        let rig = Rig::new(Radio0 { state: 3, joins: 4, ip: Some([10, 0, 0, 9]), ssid: b"home".to_vec(), ..Radio0::default() });
        let start = Instant::now();
        let snap = rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap();
        assert!(start.elapsed() < Duration::from_millis(250));
        assert_eq!(snap.ip_address.as_deref(), Some("10.0.0.9"));
    }

    #[test]
    fn join_timeout_and_no_address() {
        let rig = Rig::new(Radio0 { script: vec![(2, 0, 1, 0, false); 1000], ..Radio0::default() });
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::TimedOut);
        let rig = Rig::new(Radio0 { script: vec![(3, 0, 1, 1, false)], ..Radio0::default() });
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::NoAddress);
    }

    #[test]
    fn invalid_input_never_reaches_the_device() {
        let rig = Rig::new(Radio0::default());
        assert_eq!(rig.r().join("", "x", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::InvalidSsid);
        assert!(rig.radio.lock().unwrap().sets.is_empty());
    }

    #[test]
    fn presence_gate_refuses_a_board_without_a_radio() {
        let rig = Rig::new(Radio0 { presence: 1, ..Radio0::default() });
        assert_eq!(rig.r().snapshot().unwrap_err().kind, ErrorKind::RadioAbsent);
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, &|_| {}).unwrap_err().kind, ErrorKind::RadioAbsent);
    }

    #[test]
    fn a_device_that_goes_away_is_disconnected() {
        let rig = Rig::new(Radio0::default());
        rig.radio.lock().unwrap().refuse = vec![(vc::RADIO::WIFI_STATUS.id, VcStatus::NoDevice); 1];
        rig.radio.lock().unwrap().flags |= 0x04;
        assert_eq!(rig.r().wait_for_write(ErrorKind::TimedOut).unwrap_err().kind, ErrorKind::Disconnected);
    }

    fn joined() -> Radio0 {
        Radio0 { state: 3, joins: 1, ip: Some([192, 168, 1, 50]), ssid: b"home".to_vec(), ..Radio0::default() }
    }

    #[test]
    fn provision_stores_the_token_first_and_records_the_device() {
        let rig = Rig::new(Radio0 { busy_token: 3, ..joined() });
        let snap = rig.r().provision(None, false, Some("Kitchen")).unwrap();
        assert_eq!(snap.token_state, TokenState::SetOnThisComputer);
        assert!(snap.control_live);
        let stored = rig.tokens.get(SERIAL).unwrap().unwrap();
        let sent = rig.radio.lock().unwrap().sets.iter().rev().find(|s| s.0 == vc::RADIO::CTRL_TOKEN.id).unwrap().2.clone();
        assert_eq!(stored.to_vec(), sent);
        let rec = rig.records.get(SERIAL).unwrap();
        assert_eq!((rec.port, rec.last_host.as_deref(), rec.name.as_deref(), rec.token_set_here), (43715, Some("192.168.1.50"), Some("Kitchen"), true));
        let cfg = rig.radio.lock().unwrap().sets.iter().find(|s| s.0 == vc::RADIO::CTRL_CONFIG.id).unwrap().2.clone();
        assert_eq!(cfg, vec![0x01, 0, 0, 0]);
    }

    #[test]
    fn provision_keeps_other_bits_and_checks_the_port() {
        let rig = Rig::new(Radio0 { ctrl_bits: 0x06, ..joined() });
        assert_eq!(rig.r().provision(Some(80), false, None).unwrap_err().kind, ErrorKind::InvalidPort);
        rig.r().provision(Some(5000), false, None).unwrap();
        let cfg = rig.radio.lock().unwrap().sets.iter().find(|s| s.0 == vc::RADIO::CTRL_CONFIG.id).unwrap().2.clone();
        assert_eq!(cfg, vec![0x07, 0, 0x88, 0x13]);
    }

    #[test]
    fn another_computers_token_needs_confirmation_and_a_failed_write_restores_ours() {
        let rig = Rig::new(Radio0 { ctrl_flags: 0x01, ctrl_bits: 1, ..joined() });
        assert_eq!(rig.r().provision(None, false, None).unwrap_err().kind, ErrorKind::NeedsConfirmation);
        assert!(rig.radio.lock().unwrap().sets.is_empty());
        // Replace allowed, but the device refuses the token: the store goes back.
        rig.tokens.set(SERIAL, &[9; 8]).unwrap();
        let rig2 = Rig::new(Radio0 { refuse: vec![(vc::RADIO::CTRL_TOKEN.id, VcStatus::VcState)], ..joined() });
        rig2.tokens.set(SERIAL, &[9; 8]).unwrap();
        assert!(rig2.r().provision(None, true, None).is_err());
        assert_eq!(rig2.tokens.get(SERIAL).unwrap(), Some([9; 8]));
        let rig3 = Rig::new(Radio0 { refuse: vec![(vc::RADIO::CTRL_TOKEN.id, VcStatus::VcState)], ..joined() });
        assert!(rig3.r().provision(None, true, None).is_err());
        assert_eq!(rig3.tokens.get(SERIAL).unwrap(), None);
    }

    #[test]
    fn token_store_failure_stops_before_the_device() {
        let rig = Rig::new(joined());
        *rig.tokens.fail.lock().unwrap() = Some(crate::wifi::store::StoreError::Locked);
        assert_eq!(rig.r().provision(None, false, None).unwrap_err().kind, ErrorKind::TokenStoreUnavailable);
        assert!(rig.radio.lock().unwrap().sets.iter().all(|s| s.0 != vc::RADIO::CTRL_TOKEN.id));
    }

    #[test]
    fn control_switches_keep_the_port() {
        let rig = Rig::new(Radio0 { ctrl_bits: 0x05, ctrl_flags: 1, port: 5000, ..joined() });
        rig.r().disable_control().unwrap();
        let cfg = rig.radio.lock().unwrap().sets.last().unwrap().2.clone();
        // UDP off, open mode kept as stored (macOS disableControl).
        assert_eq!(cfg, vec![0x04, 0, 0x88, 0x13]);
        rig.r().set_open_mode(true).unwrap();
        assert_eq!(rig.radio.lock().unwrap().sets.last().unwrap().2, vec![0x04, 0, 0x88, 0x13]);
    }

    #[test]
    fn reset_drops_our_token_and_record_once_accepted() {
        let rig = Rig::new(Radio0 { ctrl_bits: 1, ctrl_flags: 1, ..joined() });
        rig.tokens.set(SERIAL, &[3; 8]).unwrap();
        rig.records.put(WifiRecord { serial: SERIAL.into(), mac: None, name: None, port: 43715, last_host: None, token_set_here: true, open_mode: false, adopted_at: 1 }).unwrap();
        rig.r().reset_wireless().unwrap();
        assert_eq!(rig.tokens.get(SERIAL).unwrap(), None);
        assert!(rig.records.get(SERIAL).is_none());
        assert_eq!(rig.radio.lock().unwrap().sets.last().unwrap().2, vec![1]);
    }

    /// Windows bug 15: a reset that never ran discarded things it should not have.
    #[test]
    fn regression_bug15_a_refused_reset_changes_nothing() {
        let rig = Rig::new(Radio0 { refuse: vec![(vc::RADIO::WIFI_FORGET.id, VcStatus::VcState)], ..joined() });
        rig.tokens.set(SERIAL, &[3; 8]).unwrap();
        rig.records.put(WifiRecord { serial: SERIAL.into(), mac: None, name: None, port: 43715, last_host: None, token_set_here: true, open_mode: false, adopted_at: 1 }).unwrap();
        assert!(rig.r().reset_wireless().is_err());
        assert_eq!(rig.tokens.get(SERIAL).unwrap(), Some([3; 8]));
        assert!(rig.records.get(SERIAL).is_some());
        assert_eq!(rig.radio.lock().unwrap().bt, 0x07);
    }

    #[test]
    fn bluetooth_settings_and_pairings() {
        let rig = Rig::new(Radio0 { bt: 0x31, ..joined() });
        let got = rig.r().read_inputs();
        let c = bluetooth::Config::from_raw(got.sources.unwrap().bluetooth().unwrap().in_effect);
        assert_eq!((c.other_bits, got.live.unwrap().bonds, got.vban_name), (0x30, 2, None), "no name without a VBAN row");
        rig.r().set_bt_config(bluetooth::Config { auto_switch: true, ..c }).unwrap();
        assert_eq!(rig.radio.lock().unwrap().bt, 0x39, "unknown bits written back");
        assert_eq!(rig.r().bt_live().unwrap().bonds, 2);
        assert_eq!(rig.r().forget_pairings().unwrap().bonds, 0);
        assert_eq!(rig.radio.lock().unwrap().sets.last().unwrap().2, vec![2], "scope 2");
        let rig = Rig::new(Radio0 { refuse: vec![(vc::RADIO::WL_SOURCES.id, VcStatus::VcState)], ..joined() });
        let e = rig.r().set_bt_config(bluetooth::Config::from_raw(0)).unwrap_err();
        assert_eq!(e.status, Some(VcStatus::VcState));
    }

    #[test]
    fn bluetooth_control_makes_a_token_only_when_one_is_needed() {
        let set = |rig: &Rig, cmd: &VendorCommand| rig.radio.lock().unwrap().sets.iter().filter(|s| s.0 == cmd.id).map(|s| s.2.clone()).collect::<Vec<_>>();
        // Wi-Fi control off, no token anywhere: one is made, and the record kept.
        let rig = Rig::new(Radio0 { port: 5000, ..joined() });
        let s = rig.r().enable_ble(false).unwrap();
        assert!(s.ble_supported && s.ble_enabled && s.ble_live && !s.control_enabled);
        assert_eq!(set(&rig, &vc::RADIO::CTRL_TOKEN), [rig.tokens.get(SERIAL).unwrap().unwrap().to_vec()]);
        assert_eq!(set(&rig, &vc::RADIO::CTRL_CONFIG), [vec![0x02, 0, 0x88, 0x13]], "the port is kept");
        let rec = rig.ble.get(SERIAL).unwrap();
        assert_eq!((rec.control_on, rec.open_mode, rec.address.as_deref()), (true, false, Some("C6:05:04:03:02:01")));
        assert!(rig.records.get(SERIAL).is_none(), "not a Wi-Fi device");
        // Wi-Fi control keeps the Bluetooth bit, and switching it off keeps both.
        rig.r().provision(None, true, None).unwrap();
        assert_eq!(set(&rig, &vc::RADIO::CTRL_CONFIG)[1], [0x03, 0, 0x88, 0x13]);
        // Off: the record stays, saying so.
        rig.r().disable_ble().unwrap();
        assert_eq!(set(&rig, &vc::RADIO::CTRL_CONFIG)[2], [0x01, 0, 0x88, 0x13]);
        assert!(!rig.ble.get(SERIAL).unwrap().control_on);
        // On again with the token held here, or in open mode: no new token.
        rig.r().enable_ble(false).unwrap();
        assert_eq!(set(&rig, &vc::RADIO::CTRL_TOKEN).len(), 2);
        let open = Rig::new(Radio0 { ctrl_bits: 0x04, ..joined() });
        assert!(open.r().enable_ble(false).unwrap().open_mode);
        assert!(set(&open, &vc::RADIO::CTRL_TOKEN).is_empty() && open.ble.get(SERIAL).unwrap().open_mode);
        // A new token alone leaves the switches as they are.
        let before = open.radio.lock().unwrap().ctrl_bits;
        assert_eq!(open.r().new_token().unwrap().token_state, TokenState::SetOnThisComputer);
        assert_eq!(set(&open, &vc::RADIO::CTRL_CONFIG).len(), 1);
        assert_eq!(open.radio.lock().unwrap().ctrl_bits, before);
        // Another computer's token is replaced only when asked to.
        let other = Rig::new(Radio0 { ctrl_flags: 0x01, ..joined() });
        assert_eq!(other.r().enable_ble(false).unwrap_err().kind, ErrorKind::NeedsConfirmation);
        assert!(other.radio.lock().unwrap().sets.is_empty() && other.ble.get(SERIAL).is_none());
        assert!(other.r().enable_ble(true).unwrap().ble_enabled);
        // A refused token leaves nothing behind.
        let refused = Rig::new(Radio0 { refuse: vec![(vc::RADIO::CTRL_TOKEN.id, VcStatus::VcState)], ..joined() });
        assert!(refused.r().enable_ble(false).is_err());
        assert!(refused.tokens.get(SERIAL).unwrap().is_none() && set(&refused, &vc::RADIO::CTRL_CONFIG).is_empty());
        // Firmware without it.
        let old = Rig::new(Radio0 { ble: false, ..joined() });
        assert_eq!(old.r().enable_ble(false).unwrap_err().kind, ErrorKind::BluetoothUnsupported);
        // A reset erases the board's address, so the record goes too.
        rig.r().reset_wireless().unwrap();
        assert!(rig.ble.get(SERIAL).is_none());
    }

    #[test]
    fn a_board_never_seen_with_bluetooth_control_gets_no_record() {
        let rig = Rig::new(joined());
        let s = rig.r().snapshot().unwrap();
        rig.r().note_ble(&s);
        assert!(rig.ble.all().is_empty());
    }

    #[test]
    fn snapshot_wording_follows_the_device() {
        let rig = Rig::new(Radio0 { ctrl_bits: 1, ctrl_flags: 1, state: 2, ssid: b"home".to_vec(), ..Radio0::default() });
        let s = rig.r().snapshot().unwrap();
        assert!(s.control_enabled && !s.control_live, "bug 11: not live before the join");
        assert_eq!(s.token_state, TokenState::SetByAnotherComputer);
        assert_eq!(s.mac, "28:cd:c1:01:02:03");
        assert_eq!(s.rssi, None);
        assert_eq!(s.country.unwrap().in_use.as_deref(), Some("DE"));
    }
}
