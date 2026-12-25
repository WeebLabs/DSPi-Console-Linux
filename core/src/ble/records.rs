//! What this computer remembers about each DSPi's BLE control
//! (`ble-devices.json`, beside the Wi-Fi records; macOS
//! `BLEDeviceRecords.swift`): its Bluetooth address, and whether BLE control
//! was on when last read. No secret here: the token is the Wi-Fi one, in
//! [`crate::wifi::store`].

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::wifi::store::{write_atomic, StoreError};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BleRecord {
    /// USB serial, 16 upper-case hex characters.
    pub serial: String,
    /// `C6:05:…`, once read over USB or identified over BLE.
    #[serde(default)]
    pub address: Option<String>,
    /// The advertised name, for the picker before anything else is known.
    #[serde(default)]
    pub name: Option<String>,
    /// BLE control was on when this computer last read the device, or found
    /// it advertising. Bluetooth is used only while some record says so.
    #[serde(default)]
    pub control_on: bool,
    /// The device took any computer (open mode) when last identified.
    #[serde(default)]
    pub open_mode: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    records: Vec<BleRecord>,
}

struct State {
    records: Vec<BleRecord>,
    /// The file is there but could not be read: never rewritten.
    unreadable: bool,
}

/// Read once, then kept in memory: the scan asks for a record per sighting.
pub struct BleRecords {
    path: PathBuf,
    state: Mutex<State>,
}

impl BleRecords {
    pub fn new(path: PathBuf) -> BleRecords {
        let read = match std::fs::read(&path) {
            Ok(b) if b.iter().all(|c| c.is_ascii_whitespace()) => Ok(File::default()),
            Ok(b) => serde_json::from_slice::<File>(&b).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
            Err(e) => Err(e.to_string()),
        };
        let state = match read {
            Ok(f) => State { records: f.records, unreadable: false },
            Err(e) => {
                log::warn!("[BLE] {} could not be read and is left alone: {e}", path.display());
                State { records: Vec::new(), unreadable: true }
            }
        };
        BleRecords { path, state: Mutex::new(state) }
    }

    pub fn in_dir(dir: &Path) -> BleRecords {
        BleRecords::new(dir.join("ble-devices.json"))
    }

    /// By serial.
    pub fn all(&self) -> Vec<BleRecord> {
        let mut v = self.state.lock().unwrap().records.clone();
        v.sort_by(|a, b| a.serial.cmp(&b.serial));
        v
    }

    pub fn any_control_on(&self) -> bool {
        self.state.lock().unwrap().records.iter().any(|r| r.control_on)
    }

    pub fn get(&self, serial: &str) -> Option<BleRecord> {
        self.state.lock().unwrap().records.iter().find(|r| r.serial.eq_ignore_ascii_case(serial)).cloned()
    }

    pub fn at_address(&self, address: &str) -> Option<BleRecord> {
        let same = |r: &&BleRecord| r.address.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(address));
        self.state.lock().unwrap().records.iter().find(same).cloned()
    }

    /// Changes the record of `serial`, making it first when there is none. An
    /// address that moved to this serial is taken off any other. True when
    /// something changed.
    pub fn update(&self, serial: &str, change: impl FnOnce(&mut BleRecord)) -> bool {
        let mut s = self.state.lock().unwrap();
        let at = s.records.iter().position(|r| r.serial.eq_ignore_ascii_case(serial));
        let before = at.map(|i| s.records[i].clone());
        let mut r = before.clone().unwrap_or_else(|| BleRecord { serial: serial.to_ascii_uppercase(), ..BleRecord::default() });
        change(&mut r);
        if before.as_ref() == Some(&r) {
            return false;
        }
        if let Some(a) = &r.address {
            for other in s.records.iter_mut().filter(|o| !o.serial.eq_ignore_ascii_case(serial)) {
                if other.address.as_deref().is_some_and(|o| o.eq_ignore_ascii_case(a)) {
                    other.address = None;
                }
            }
        }
        match at {
            Some(i) => s.records[i] = r,
            None => s.records.push(r),
        }
        self.save(&s);
        true
    }

    pub fn remove(&self, serial: &str) -> bool {
        let mut s = self.state.lock().unwrap();
        let n = s.records.len();
        s.records.retain(|r| !r.serial.eq_ignore_ascii_case(serial));
        if s.records.len() == n {
            return false;
        }
        self.save(&s);
        true
    }

    fn save(&self, s: &State) {
        if s.unreadable {
            return;
        }
        let file = File { records: s.records.clone() };
        let r = serde_json::to_vec_pretty(&file).map_err(|e| StoreError::Write(e.to_string())).and_then(|b| write_atomic(&self.path, &b));
        if let Err(e) = r {
            log::warn!("[BLE] records not saved: {e}");
        }
    }
}
