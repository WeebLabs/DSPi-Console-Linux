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
    bluetooth, commit_security, country_code, replies, validate_join, ControlConfig, ErrorKind, Failure, JoinReason, JoinStage, JoinState,
    RadioSnapshot, ScanEntry, ScanStatus, Security, TokenState, WifiStatus,
};
use super::store::{new_token, RecordStore, TokenBackend, WifiRecord};
use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, VcStatus};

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
    pub timing: Timing,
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
        if self.dev.implements(&vc::RADIO::WIFI_STATUS) == Some(false) || !super::radio::radio_present(self.dev) {
            return Err(Failure::of(ErrorKind::RadioAbsent));
        }
        Ok(())
    }

    pub fn wifi_status(&self) -> Result<WifiStatus> {
        WifiStatus::decode(&self.read(&vc::RADIO::WIFI_STATUS, WifiStatus::LEN)?).ok_or_else(|| failure(VcStatus::VcLength))
    }

    pub fn control_config(&self) -> Result<ControlConfig> {
        ControlConfig::decode(&self.read(&vc::RADIO::CTRL_CONFIG, ControlConfig::LEN)?).ok_or_else(|| failure(VcStatus::VcLength))
    }

    fn has_token(&self, serial: &str) -> bool {
        matches!(self.tokens.get(serial), Ok(Some(_)))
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
        } else if self.has_token(&serial) {
            TokenState::SetOnThisComputer
        } else {
            TokenState::SetByAnotherComputer
        };
        let joined = wifi.state == JoinState::Joined;
        Ok(RadioSnapshot {
            serial,
            mac,
            wifi_state: wifi.state,
            wifi_reason: wifi.reason,
            wifi_enabled: enabled,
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
    pub fn join(&self, ssid: &str, password: &str, security: Security, country: Option<&str>, progress: &dyn Fn(JoinStage)) -> Result<RadioSnapshot> {
        if let Some(k) = validate_join(ssid, password, security, country) {
            return Err(Failure::of(k));
        }
        let commit = commit_security(security, password);
        let cc = country_code(country);
        let mut key: Vec<u8> = if commit == Security::Open { Vec::new() } else { password.as_bytes().to_vec() };
        let r = (|| {
            self.ensure_radio()?;
            if let Some(cc) = &cc {
                progress(JoinStage::SettingCountry);
                self.write(&vc::RADIO::WIFI_COUNTRY, 0, cc.as_bytes())?;
                self.wait_for_write(ErrorKind::TimedOut)?;
            }
            progress(JoinStage::SendingNetwork);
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
        if snap.token_state == TokenState::SetByAnotherComputer && !allow_replace {
            return Err(Failure::of(ErrorKind::NeedsConfirmation));
        }
        let saved = self.tokens.get(&snap.serial).map_err(|_| Failure::of(ErrorKind::TokenStoreUnavailable))?;
        let mut token = new_token();
        self.tokens.set(&snap.serial, &token).map_err(|_| Failure::of(ErrorKind::TokenStoreUnavailable))?;
        let sent = self.write_retrying_busy(&vc::RADIO::CTRL_TOKEN, 0, &token);
        token.iter_mut().for_each(|b| *b = 0);
        if let Err(e) = sent {
            let _ = match saved {
                Some(t) => self.tokens.set(&snap.serial, &t),
                None => self.tokens.remove(&snap.serial),
            };
            return Err(e);
        }
        self.wait_for_write(ErrorKind::TimedOut)?;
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

    fn change_control_bits(&self, change: impl Fn(u8) -> u8) -> Result<RadioSnapshot> {
        self.ensure_radio()?;
        let c = self.control_config()?;
        self.write_retrying_busy(&vc::RADIO::CTRL_CONFIG, 0, &ControlConfig::payload(change(c.bits), c.stored_port))?;
        self.wait_for_write(ErrorKind::TimedOut)?;
        self.snapshot()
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

    pub fn bt_config(&self) -> Result<bluetooth::Config> {
        let d = self.dev.get(&vc::RADIO::BT_CONFIG, 0).map_err(|e| failure(status_of(e)))?;
        bluetooth::Config::from_reply(&d).ok_or_else(|| failure(VcStatus::VcLength))
    }

    pub fn bt_live(&self) -> Result<bluetooth::Live> {
        let d = self.dev.get(&vc::RADIO::BT_AUDIO_STATUS, 0).map_err(|e| failure(status_of(e)))?;
        bluetooth::Live::from_status(&d).ok_or_else(|| failure(VcStatus::VcLength))
    }

    /// Write the Bluetooth switches. VC_STATE: the sink cannot go off while
    /// Bluetooth is the input source.
    pub fn set_bt_config(&self, c: bluetooth::Config) -> Result<bluetooth::Config> {
        self.ensure_radio()?;
        self.write_retrying_busy(&vc::RADIO::BT_CONFIG, 0, &[c.raw()])?;
        self.wait_for_write(ErrorKind::StillSaving)?;
        self.bt_config()
    }

    /// WIFI_FORGET scope 2: every Bluetooth pairing and nothing else.
    pub fn forget_pairings(&self) -> Result<bluetooth::Live> {
        self.ensure_radio()?;
        self.write_retrying_busy(&vc::RADIO::WIFI_FORGET, 0, &[bluetooth::FORGET_PAIRINGS])?;
        self.wait_for_write(ErrorKind::StillSaving)?;
        self.bt_live()
    }
}

/// The message for a Bluetooth write refused with `s`.
pub fn bt_refusal_text(s: Option<VcStatus>) -> Option<&'static str> {
    (s == Some(VcStatus::VcState)).then_some(bluetooth::INPUT_SOURCE_HOLDS_MESSAGE)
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
            let ctrl_live = if self.ctrl_bits & 1 != 0 && self.ctrl_flags & 1 != 0 { 0x04 } else { 0 };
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
                x if x == vc::RADIO::BT_CONFIG.id => vec![self.bt, 0, 0, 0],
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
                x if x == vc::RADIO::WIFI_COUNTRY.id => self.queue_write(),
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
                x if x == vc::RADIO::BT_CONFIG.id => {
                    self.bt = p[0];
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
        dir: std::path::PathBuf,
    }

    impl Rig {
        fn new(r: Radio0) -> Rig {
            let radio = Arc::new(Mutex::new(r));
            let rr = Arc::clone(&radio);
            let t = MockTransport::new(move |req| rr.lock().unwrap().answer(req));
            let (dev, _) = device(t);
            let dir = std::env::temp_dir().join(format!("dspi-adopt-{}-{:x}", std::process::id(), u64::from_le_bytes(new_token())));
            Rig { radio, dev, tokens: MemoryTokens::default(), records: RecordStore::in_dir(&dir), dir }
        }

        fn r(&self) -> Radio<'_> {
            let ms = Duration::from_millis;
            Radio {
                dev: &self.dev,
                tokens: &self.tokens,
                records: &self.records,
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

    #[test]
    fn join_happy_path_sends_the_network_and_waits_for_an_address() {
        let rig = Rig::new(Radio0 { script: vec![(2, 0, 1, 0, false), (2, 0, 1, 0, false), (3, 0, 1, 1, true)], ..Radio0::default() });
        let (seen, progress) = stages();
        let snap = rig.r().join("home", "correct horse", Security::Wpa2, Some("gb"), &progress).unwrap();
        assert_eq!(snap.ssid.as_deref(), Some("home"));
        assert_eq!(snap.ip_address.as_deref(), Some("192.168.1.50"));
        let sets = rig.radio.lock().unwrap().sets.clone();
        let ids: Vec<u16> = sets.iter().map(|s| s.0).collect();
        assert_eq!(ids, vec![vc::RADIO::WIFI_COUNTRY.id, vc::RADIO::WIFI_SSID.id, vc::RADIO::WIFI_PASSPHRASE.id, vc::RADIO::WIFI_COMMIT.id]);
        assert_eq!(sets[0].2, b"GB");
        assert_eq!(sets[2].2, b"correct horse");
        assert_eq!(sets[3].2, vec![Security::Wpa2 as u8]);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![JoinStage::SettingCountry, JoinStage::SendingNetwork, JoinStage::Saving, JoinStage::Connecting, JoinStage::WaitingForAddress]
        );
    }

    #[test]
    fn long_passphrase_goes_in_two_halves_and_open_networks_send_none() {
        let rig = Rig::new(Radio0 { script: vec![(3, 0, 1, 1, true)], ..Radio0::default() });
        let pmk = "ab".repeat(32);
        rig.r().join("home", &pmk, Security::Wpa2, None, &|_| {}).unwrap();
        let sets = rig.radio.lock().unwrap().sets.clone();
        let halves: Vec<(u16, usize)> = sets.iter().filter(|s| s.0 == vc::RADIO::WIFI_PASSPHRASE.id).map(|s| (s.1, s.2.len())).collect();
        assert_eq!(halves, vec![(0, 32), (1, 32)]);
        let rig = Rig::new(Radio0 { script: vec![(3, 0, 1, 1, true)], ..Radio0::default() });
        rig.r().join("cafe", "", Security::Auto, None, &|_| {}).unwrap();
        let sets = rig.radio.lock().unwrap().sets.clone();
        assert!(sets.iter().all(|s| s.0 != vc::RADIO::WIFI_PASSPHRASE.id));
        assert_eq!(sets.iter().find(|s| s.0 == vc::RADIO::WIFI_COMMIT.id).unwrap().2, vec![Security::Open as u8]);
    }

    #[test]
    fn wrong_passphrase_and_failed_join_are_told_apart() {
        let rig = Rig::new(Radio0 { script: vec![(2, 0, 1, 0, false), (5, 2, 2, 0, false)], ..Radio0::default() });
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::WrongPassphrase);
        let rig = Rig::new(Radio0 { script: vec![(5, 7, 1, 0, false)], ..Radio0::default() });
        let e = rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err();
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
        assert!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).is_ok());
        // Three NOT_FOUND attempts in a row: given up early, before the timeout.
        let r = Radio0 { script: vec![(4, 1, 1, 0, false), (4, 1, 2, 0, false), (4, 1, 3, 0, false), (4, 1, 3, 0, false)], ..Radio0::default() };
        let rig = Rig::new(r);
        let start = Instant::now();
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::NetworkNotFound);
        assert!(start.elapsed() < Duration::from_millis(250));
    }

    /// Windows bug 13: join waited out the timeout with the join switch off,
    /// or for a network already joined.
    #[test]
    fn regression_bug13_no_needless_wait() {
        // Join switch off: the device settles in OFF.
        let rig = Rig::new(Radio0 { enable: 0, script: vec![(0, 0, 0, 0, false)], ..Radio0::default() });
        let start = Instant::now();
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::WifiOff);
        assert!(start.elapsed() < Duration::from_millis(250));
        // Already joined to this network: the landed write did not restart it.
        let rig = Rig::new(Radio0 { state: 3, joins: 4, ip: Some([10, 0, 0, 9]), ssid: b"home".to_vec(), ..Radio0::default() });
        let start = Instant::now();
        let snap = rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap();
        assert!(start.elapsed() < Duration::from_millis(250));
        assert_eq!(snap.ip_address.as_deref(), Some("10.0.0.9"));
    }

    #[test]
    fn join_timeout_and_no_address() {
        let rig = Rig::new(Radio0 { script: vec![(2, 0, 1, 0, false); 1000], ..Radio0::default() });
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::TimedOut);
        let rig = Rig::new(Radio0 { script: vec![(3, 0, 1, 1, false)], ..Radio0::default() });
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::NoAddress);
    }

    #[test]
    fn invalid_input_never_reaches_the_device() {
        let rig = Rig::new(Radio0::default());
        assert_eq!(rig.r().join("", "x", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::InvalidSsid);
        assert!(rig.radio.lock().unwrap().sets.is_empty());
    }

    #[test]
    fn presence_gate_refuses_a_board_without_a_radio() {
        let rig = Rig::new(Radio0 { presence: 1, ..Radio0::default() });
        assert_eq!(rig.r().snapshot().unwrap_err().kind, ErrorKind::RadioAbsent);
        assert_eq!(rig.r().join("home", "password1", Security::Wpa2, None, &|_| {}).unwrap_err().kind, ErrorKind::RadioAbsent);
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
        let bt_before = rig.r().bt_config().unwrap();
        assert!(rig.r().reset_wireless().is_err());
        assert_eq!(rig.tokens.get(SERIAL).unwrap(), Some([3; 8]));
        assert!(rig.records.get(SERIAL).is_some());
        assert_eq!(rig.r().bt_config().unwrap(), bt_before);
    }

    #[test]
    fn bluetooth_settings_and_pairings() {
        let rig = Rig::new(Radio0 { bt: 0x31, ..joined() });
        let c = rig.r().bt_config().unwrap();
        assert_eq!(c.other_bits, 0x30);
        let c2 = rig.r().set_bt_config(bluetooth::Config { auto_switch: true, ..c }).unwrap();
        assert_eq!(c2.raw(), 0x39, "unknown bits written back");
        assert_eq!(rig.r().bt_live().unwrap().bonds, 2);
        assert_eq!(rig.r().forget_pairings().unwrap().bonds, 0);
        assert_eq!(rig.radio.lock().unwrap().sets.last().unwrap().2, vec![2], "scope 2");
        let rig = Rig::new(Radio0 { refuse: vec![(vc::RADIO::BT_CONFIG.id, VcStatus::VcState)], ..joined() });
        let e = rig.r().set_bt_config(bluetooth::Config::from_raw(0)).unwrap_err();
        assert_eq!(bt_refusal_text(e.status), Some(bluetooth::INPUT_SOURCE_HOLDS_MESSAGE));
    }

    #[test]
    fn snapshot_wording_follows_the_device() {
        let rig = Rig::new(Radio0 { ctrl_bits: 1, ctrl_flags: 1, state: 2, ssid: b"home".to_vec(), ..Radio0::default() });
        let s = rig.r().snapshot().unwrap();
        assert!(s.control_enabled && !s.control_live, "bug 11: not live before the join");
        assert_eq!(s.token_state, TokenState::SetByAnotherComputer);
        assert_eq!(s.mac, "28:cd:c1:01:02:03");
        assert_eq!(s.rssi, None);
    }
}
