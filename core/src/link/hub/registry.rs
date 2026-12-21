//! The hub's device inventory (spec 7.4): handles, names, online/offline
//! state with a 60 s grace, lock holders, and the stored names of boards that
//! cannot keep their own.
//!
//! Port of the macOS `DeviceRegistry` with the Windows registry's stored-name
//! file and its rename rules (trimmed, at most 64 characters, empty restores
//! the default) and handle reuse.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::clock::Clock;
use super::device::{HubDeviceInfo, DEVICE_NAME_LEN};
use super::events::OrderedEvents;
use crate::link::messages::{DeviceInfo, DeviceState, Holder, OfflineReason};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredDevice {
    pub handle: u8,
    pub info: HubDeviceInfo,
    pub name: String,
    pub state: DeviceState,
    pub locked_by: Option<u16>,
    /// Why it went offline, when the hub knows something a client should
    /// show (macOS `RegisteredDevice.offlineReason`); cleared when it is
    /// back online.
    pub offline: Option<OfflineNote>,
}

/// `offline_reason` and `holder` of an offline device (spec 7.4): another
/// network controller took or holds the device's Wi-Fi control, so the hub
/// let go of it and will not try to get it back by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineNote {
    pub reason: OfflineReason,
    /// The other controller's display name; `None` when anonymous.
    pub holder: Option<String>,
}

impl RegisteredDevice {
    /// The spec 7.4 device object. `offline_reason` and `holder` only while
    /// offline, in the spec's spelling (a macOS hub writes `wifi_in_use` /
    /// `wifi_control_taken` and `offline_holder`; this hub follows the spec).
    pub fn to_device_info(&self) -> DeviceInfo {
        let mut d = self.info.to_device_info(self.handle, &self.name, self.state.clone(), self.locked_by);
        if let (DeviceState::Offline, Some(note)) = (&self.state, &self.offline) {
            d.offline_reason_raw = Some(note.reason.as_str().to_string());
            if let Some(name) = note.holder.as_ref().filter(|n| !n.is_empty()) {
                d.holder = Some(Some(Holder { name: name.clone(), id: None }));
            }
        }
        d
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryEvent {
    Added(RegisteredDevice),
    Changed(RegisteredDevice),
    Removed { handle: u8, serial: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameOutcome {
    Renamed,
    NoDevice,
    /// The board keeps its own name; write `SYS.DEVICE_NAME` instead.
    BoardStoresName,
}

/// Stored names are cut to this (Windows), so the file cannot grow without
/// bound from a hostile `device.rename`.
pub const MAX_STORED_NAME_LEN: usize = 64;

/// Handles 0..254; 255 is the clients' placeholder.
const HANDLE_COUNT: usize = 255;

type Listener = Arc<dyn Fn(&RegistryEvent) + Send + Sync>;

struct State {
    by_serial: HashMap<String, RegisteredDevice>,
    offline_since: HashMap<String, Instant>,
    stored_names: HashMap<String, String>,
}

pub struct DeviceRegistry {
    state: Mutex<State>,
    events: OrderedEvents,
    listener: Mutex<Option<Listener>>,
    clock: Arc<dyn Clock>,
    names_path: Option<PathBuf>,
    offline_grace: Duration,
}

impl DeviceRegistry {
    /// `names_path` is `link-device-names.json` (none in tests that don't
    /// persist). A missing or unreadable file starts empty.
    pub fn new(names_path: Option<PathBuf>, clock: Arc<dyn Clock>) -> Self {
        let stored_names = names_path.as_deref().map(load_names).unwrap_or_default();
        DeviceRegistry {
            state: Mutex::new(State { by_serial: HashMap::new(), offline_since: HashMap::new(), stored_names }),
            events: OrderedEvents::default(),
            listener: Mutex::new(None),
            clock,
            names_path,
            offline_grace: Duration::from_secs(60),
        }
    }

    pub fn with_offline_grace(mut self, grace: Duration) -> Self {
        self.offline_grace = grace;
        self
    }

    /// Where events go (the hub). Events are raised outside the lock, in order.
    pub fn set_listener(&self, f: impl Fn(&RegistryEvent) + Send + Sync + 'static) {
        *self.listener.lock().unwrap() = Some(Arc::new(f));
    }

    fn post(&self, e: RegistryEvent) {
        let listener = self.listener.lock().unwrap().clone();
        if let Some(l) = listener {
            self.events.post(move || l(&e));
        }
    }

    // ── Presence ──

    /// A board came online (attach): a new handle, or its old one back with
    /// the name resolved again. `changed` only when something differs.
    pub fn device_online(&self, info: HubDeviceInfo) -> RegisteredDevice {
        let device = {
            let mut st = self.state.lock().unwrap();
            st.offline_since.remove(&info.serial);
            let name = self.resolve_name_locked(&mut st, &info);
            if let Some(existing) = st.by_serial.get(&info.serial).cloned() {
                let device = RegisteredDevice { info: info.clone(), name, state: DeviceState::Online, offline: None, ..existing.clone() };
                st.by_serial.insert(info.serial.clone(), device.clone());
                if device != existing {
                    self.post(RegistryEvent::Changed(device.clone()));
                }
                device
            } else {
                let handle = self.allocate_handle_locked(&mut st);
                let device = RegisteredDevice { handle, info: info.clone(), name, state: DeviceState::Online, locked_by: None, offline: None };
                st.by_serial.insert(info.serial.clone(), device.clone());
                self.post(RegistryEvent::Added(device.clone()));
                device
            }
        };
        self.events.drain();
        device
    }

    /// Unplugged: kept, offline, for the grace period. The lock goes.
    pub fn device_offline(&self, serial: &str) {
        self.device_offline_because(serial, None);
    }

    /// [`Self::device_offline`] with why, when the hub knows (macOS
    /// `deviceOffline(serial:reason:)`).
    pub fn device_offline_because(&self, serial: &str, note: Option<OfflineNote>) {
        self.set_state_with(serial, DeviceState::Offline, note);
    }

    pub fn set_state(&self, serial: &str, state: DeviceState) {
        self.set_state_with(serial, state, None);
    }

    fn set_state_with(&self, serial: &str, state: DeviceState, note: Option<OfflineNote>) {
        {
            let mut st = self.state.lock().unwrap();
            let now = self.clock.now();
            let Some(d) = st.by_serial.get(serial).cloned() else { return };
            if d.state == state {
                return;
            }
            let d = if state == DeviceState::Offline {
                st.offline_since.insert(serial.to_string(), now);
                RegisteredDevice { state, locked_by: None, offline: note, ..d }
            } else {
                st.offline_since.remove(serial);
                RegisteredDevice { state, offline: None, ..d }
            };
            st.by_serial.insert(serial.to_string(), d.clone());
            self.post(RegistryEvent::Changed(d));
        }
        self.events.drain();
    }

    /// Removes devices offline for longer than the grace (`device.removed`).
    pub fn reap_offline(&self) {
        {
            let mut st = self.state.lock().unwrap();
            let now = self.clock.now();
            let expired: Vec<String> = st
                .offline_since
                .iter()
                .filter(|(_, &t)| now.saturating_duration_since(t) >= self.offline_grace)
                .map(|(s, _)| s.clone())
                .collect();
            for serial in expired {
                self.remove_locked(&mut st, &serial);
            }
        }
        self.events.drain();
    }

    /// Publishes the lock holder (`locked_by`); `changed` only on a change.
    pub fn set_lock_holder(&self, handle: u8, session: Option<u16>) -> bool {
        {
            let mut st = self.state.lock().unwrap();
            let Some(d) = find(&st, handle) else { return false };
            if d.locked_by == session {
                return true;
            }
            let d = RegisteredDevice { locked_by: session, ..d };
            st.by_serial.insert(d.info.serial.clone(), d.clone());
            self.post(RegistryEvent::Changed(d));
        }
        self.events.drain();
        true
    }

    // ── Names ──

    /// `device.rename` for a board that cannot store its name: the hub keeps
    /// it. Trimmed, at most 64 characters; empty restores the default.
    pub fn rename(&self, handle: u8, name: &str) -> RenameOutcome {
        {
            let mut st = self.state.lock().unwrap();
            let Some(d) = find(&st, handle) else { return RenameOutcome::NoDevice };
            if d.info.board_name.is_some() {
                return RenameOutcome::BoardStoresName;
            }
            let mut clean: String = name.trim().to_string();
            if clean.chars().count() > MAX_STORED_NAME_LEN {
                clean = clean.chars().take(MAX_STORED_NAME_LEN).collect::<String>().trim_end().to_string();
            }
            if clean.is_empty() {
                self.remove_stored_name_locked(&mut st, &d.info.serial);
            } else {
                self.set_stored_name_locked(&mut st, &d.info.serial, &clean);
            }
            let resolved = if clean.is_empty() { default_name(&d.info.serial) } else { clean };
            if resolved != d.name {
                let d = RegisteredDevice { name: resolved, ..d };
                st.by_serial.insert(d.info.serial.clone(), d.clone());
                self.post(RegistryEvent::Changed(d));
            }
        }
        self.events.drain();
        RenameOutcome::Renamed
    }

    /// The board reported its stored name (`NOTIFY_EVT_DEVICE_NAME`, or a
    /// read). The board's name wins from now on, so the hub's entry goes, and
    /// a later clear is never undone. `changed` only if the shown name moved.
    pub fn board_name_stored(&self, serial: &str, name: &str) {
        {
            let mut st = self.state.lock().unwrap();
            self.remove_stored_name_locked(&mut st, serial);
            let Some(d) = st.by_serial.get(serial).cloned() else { return };
            let resolved = if name.is_empty() { default_name(serial) } else { name.to_string() };
            let mut info = d.info.clone();
            info.board_name = Some(name.to_string());
            let updated = RegisteredDevice { info, name: resolved, ..d.clone() };
            st.by_serial.insert(serial.to_string(), updated.clone());
            if updated.name != d.name {
                self.post(RegistryEvent::Changed(updated));
            }
        }
        self.events.drain();
    }

    /// The name to write to a board that can store one but reports none,
    /// when the hub holds one for it (spec 7.4: once, at attach).
    pub fn adoption_name(&self, info: &HubDeviceInfo) -> Option<String> {
        if info.board_name.as_deref() != Some("") {
            return None;
        }
        let st = self.state.lock().unwrap();
        let stored = st.stored_names.get(&info.serial)?;
        let ascii = board_name(stored);
        (!ascii.is_empty()).then_some(ascii)
    }

    /// The board accepted the adopted name: the hub's entry goes at once, so
    /// adoption runs at most once even if the confirming notify is lost.
    pub fn adoption_accepted(&self, serial: &str) {
        let mut st = self.state.lock().unwrap();
        self.remove_stored_name_locked(&mut st, serial);
    }

    pub fn stored_name(&self, serial: &str) -> Option<String> {
        self.state.lock().unwrap().stored_names.get(serial).cloned()
    }

    // ── Lookup ──

    pub fn devices(&self) -> Vec<RegisteredDevice> {
        let st = self.state.lock().unwrap();
        let mut v: Vec<_> = st.by_serial.values().cloned().collect();
        v.sort_by_key(|d| d.handle);
        v
    }

    pub fn device(&self, handle: u8) -> Option<RegisteredDevice> {
        find(&self.state.lock().unwrap(), handle)
    }

    pub fn device_by_serial(&self, serial: &str) -> Option<RegisteredDevice> {
        self.state.lock().unwrap().by_serial.get(serial).cloned()
    }

    // ── Private (lock held) ──

    fn remove_locked(&self, st: &mut State, serial: &str) {
        st.offline_since.remove(serial);
        if let Some(d) = st.by_serial.remove(serial) {
            self.post(RegistryEvent::Removed { handle: d.handle, serial: serial.to_string() });
        }
    }

    fn allocate_handle_locked(&self, st: &mut State) -> u8 {
        let mut used = [false; HANDLE_COUNT];
        for d in st.by_serial.values() {
            if (d.handle as usize) < HANDLE_COUNT {
                used[d.handle as usize] = true;
            }
        }
        if let Some(h) = used.iter().position(|u| !u) {
            return h as u8;
        }
        // Every handle taken: reuse the one offline longest.
        let oldest = st.offline_since.iter().min_by_key(|(_, &t)| t).map(|(s, _)| s.clone());
        match oldest {
            Some(serial) => {
                let freed = st.by_serial[&serial].handle;
                self.remove_locked(st, &serial);
                freed
            }
            None => (HANDLE_COUNT - 1) as u8,
        }
    }

    /// A non-empty board name wins (and retires the stored one); else the
    /// stored name; else the default.
    fn resolve_name_locked(&self, st: &mut State, info: &HubDeviceInfo) -> String {
        if let Some(board) = info.board_name.as_deref().filter(|b| !b.is_empty()) {
            self.remove_stored_name_locked(st, &info.serial);
            return board.to_string();
        }
        st.stored_names.get(&info.serial).cloned().unwrap_or_else(|| default_name(&info.serial))
    }

    fn set_stored_name_locked(&self, st: &mut State, serial: &str, name: &str) {
        if st.stored_names.get(serial).map(String::as_str) == Some(name) {
            return;
        }
        st.stored_names.insert(serial.to_string(), name.to_string());
        self.save_names_locked(st);
    }

    fn remove_stored_name_locked(&self, st: &mut State, serial: &str) {
        if st.stored_names.remove(serial).is_some() {
            self.save_names_locked(st);
        }
    }

    fn save_names_locked(&self, st: &State) {
        let Some(path) = &self.names_path else { return };
        let sorted: std::collections::BTreeMap<_, _> = st.stored_names.iter().collect();
        match serde_json::to_vec_pretty(&sorted) {
            Ok(bytes) => {
                if let Err(e) = write_atomic(path, &bytes) {
                    log::warn!("link hub: could not save device names: {e}");
                }
            }
            Err(e) => log::warn!("link hub: could not encode device names: {e}"),
        }
    }
}

fn find(st: &State, handle: u8) -> Option<RegisteredDevice> {
    st.by_serial.values().find(|d| d.handle == handle).cloned()
}

/// `"DSPi "` and the serial's last six characters.
pub fn default_name(serial: &str) -> String {
    let chars: Vec<char> = serial.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(6)..].iter().collect();
    format!("DSPi {tail}")
}

/// A name as a board stores it (spec 7.4, device_name_spec): printable ASCII,
/// gaps left by dropped characters closed, ends trimmed, at most 31.
pub fn board_name(name: &str) -> String {
    let ascii: String = name.chars().filter(|c| (' '..='~').contains(c)).collect();
    let joined = ascii.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    joined.chars().take(DEVICE_NAME_LEN - 1).collect::<String>().trim().to_string()
}

/// The 32-byte `SYS.DEVICE_NAME` payload: the name, NUL padded.
pub fn board_name_payload(ascii: &str) -> Vec<u8> {
    let mut p = vec![0u8; DEVICE_NAME_LEN];
    let bytes = ascii.as_bytes();
    let n = bytes.len().min(DEVICE_NAME_LEN - 1);
    p[..n].copy_from_slice(&bytes[..n]);
    p
}

fn load_names(path: &std::path::Path) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return names,
        Err(e) => {
            log::warn!("link hub: could not read device names, starting empty: {e}");
            return names;
        }
    };
    match serde_json::from_slice::<HashMap<String, Option<String>>>(&bytes) {
        Ok(map) => {
            for (serial, name) in map {
                if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
                    if !serial.trim().is_empty() {
                        names.insert(serial, name);
                    }
                }
            }
        }
        Err(e) => log::warn!("link hub: device names file is damaged, starting empty: {e}"),
    }
    names
}

/// Writes beside the target (owner-only, 0600), flushes it to disk, and
/// renames over it, so a crash or a power loss mid-write leaves the old
/// contents or the new, never a truncated file.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        // A leftover temp file keeps its old mode through `mode()`.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path)?;
    // The rename itself survives a power loss once the directory is synced.
    if let Some(d) = dir.and_then(|d| std::fs::File::open(d).ok()) {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::hub::clock::ManualClock;

    fn info(serial: &str, board: Option<&str>) -> HubDeviceInfo {
        let mut i = HubDeviceInfo::new(serial).with_platform(&[1, 1, 0x17, 9, 1, 7, 0]);
        i.board_name = board.map(str::to_string);
        i
    }

    fn registry() -> (Arc<ManualClock>, DeviceRegistry, Arc<Mutex<Vec<RegistryEvent>>>) {
        let clock = Arc::new(ManualClock::new());
        let r = DeviceRegistry::new(None, clock.clone());
        let events = Arc::new(Mutex::new(vec![]));
        let e = Arc::clone(&events);
        r.set_listener(move |ev| e.lock().unwrap().push(ev.clone()));
        (clock, r, events)
    }

    fn tmp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dspi-link-test-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("link-device-names.json")
    }

    #[test]
    fn handles_are_the_lowest_free_and_kept_through_offline() {
        let (clock, r, events) = registry();
        assert_eq!(r.device_online(info("AAAAAAAA0001", None)).handle, 0);
        assert_eq!(r.device_online(info("AAAAAAAA0002", None)).handle, 1);
        r.device_offline("AAAAAAAA0001");
        clock.advance(Duration::from_secs(30));
        r.reap_offline();
        assert_eq!(r.device_online(info("AAAAAAAA0001", None)).handle, 0);
        r.device_offline("AAAAAAAA0001");
        clock.advance(Duration::from_secs(60));
        r.reap_offline();
        assert!(r.device_by_serial("AAAAAAAA0001").is_none());
        assert_eq!(r.device_online(info("AAAAAAAA0003", None)).handle, 0);
        let ev = events.lock().unwrap();
        assert!(ev.contains(&RegistryEvent::Removed { handle: 0, serial: "AAAAAAAA0001".into() }));
    }

    #[test]
    fn online_again_emits_changed_only_when_something_changed() {
        let (_c, r, events) = registry();
        r.device_online(info("S1", None));
        r.device_online(info("S1", None));
        assert_eq!(events.lock().unwrap().len(), 1, "same info: no event");
        let mut i = info("S1", None);
        i.wire_version = Some(38);
        r.device_online(i);
        assert!(matches!(events.lock().unwrap().last(), Some(RegistryEvent::Changed(_))));
    }

    #[test]
    fn offline_clears_the_lock_holder() {
        let (_c, r, _e) = registry();
        let d = r.device_online(info("S1", None));
        r.set_lock_holder(d.handle, Some(7));
        assert_eq!(r.device(d.handle).unwrap().locked_by, Some(7));
        r.device_offline("S1");
        let d = r.device(d.handle).unwrap();
        assert_eq!(d.locked_by, None);
        assert_eq!(d.state, DeviceState::Offline);
    }

    #[test]
    fn set_lock_holder_emits_only_on_change() {
        let (_c, r, events) = registry();
        let d = r.device_online(info("S1", None));
        r.set_lock_holder(d.handle, Some(3));
        r.set_lock_holder(d.handle, Some(3));
        r.set_lock_holder(d.handle, None);
        assert_eq!(events.lock().unwrap().len(), 3);
        assert!(!r.set_lock_holder(99, Some(1)));
    }

    #[test]
    fn names_resolve_board_then_stored_then_default() {
        let (_c, r, _e) = registry();
        assert_eq!(r.device_online(info("0123456789ABCDEF", Some(""))).name, "DSPi ABCDEF");
        assert_eq!(r.device_online(info("0123456789ABCDEF", Some("Bench"))).name, "Bench");
        assert_eq!(default_name("ABC"), "DSPi ABC");
    }

    #[test]
    fn a_legacy_rename_is_stored_trimmed_and_capped() {
        let path = tmp_path("rename");
        let clock = Arc::new(ManualClock::new());
        let r = DeviceRegistry::new(Some(path.clone()), clock.clone());
        let d = r.device_online(info("LEGACY000001", None));
        assert_eq!(r.rename(d.handle, "  Rack  "), RenameOutcome::Renamed);
        assert_eq!(r.device(d.handle).unwrap().name, "Rack");
        let long = "x".repeat(100);
        r.rename(d.handle, &long);
        assert_eq!(r.device(d.handle).unwrap().name.len(), MAX_STORED_NAME_LEN);
        // It persists.
        let again = DeviceRegistry::new(Some(path.clone()), clock.clone());
        assert_eq!(again.stored_name("LEGACY000001").unwrap().len(), MAX_STORED_NAME_LEN);
        r.rename(d.handle, "   ");
        assert_eq!(r.device(d.handle).unwrap().name, "DSPi 000001");
        assert_eq!(r.stored_name("LEGACY000001"), None);
        assert_eq!(r.rename(77, "x"), RenameOutcome::NoDevice);
        let b = r.device_online(info("BOARD0000001", Some("")));
        assert_eq!(r.rename(b.handle, "x"), RenameOutcome::BoardStoresName);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Mac LinkHubDeviceNameTests: a board's name retires the stored entry;
    /// a notify changes the name and emits only when it moved.
    #[test]
    fn board_name_stored_retires_the_entry_and_emits_on_change() {
        let path = tmp_path("stored");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"SERIAL000001":"Kitchen"}"#).unwrap();
        let clock = Arc::new(ManualClock::new());
        let r = DeviceRegistry::new(Some(path.clone()), clock);
        let events = Arc::new(Mutex::new(vec![]));
        let e = Arc::clone(&events);
        r.set_listener(move |ev| e.lock().unwrap().push(ev.clone()));
        let i = info("SERIAL000001", Some(""));
        assert_eq!(r.device_online(i.clone()).name, "Kitchen");
        assert_eq!(r.adoption_name(&i).as_deref(), Some("Kitchen"));
        r.board_name_stored("SERIAL000001", "Kitchen");
        assert_eq!(r.stored_name("SERIAL000001"), None);
        assert_eq!(events.lock().unwrap().len(), 1, "same shown name: no changed");
        r.board_name_stored("SERIAL000001", "Studio");
        assert_eq!(r.device_by_serial("SERIAL000001").unwrap().name, "Studio");
        r.board_name_stored("SERIAL000001", "");
        assert_eq!(r.device_by_serial("SERIAL000001").unwrap().name, "DSPi 000001");
        assert_eq!(events.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn adoption_only_for_an_empty_capable_board_with_a_stored_name() {
        let path = tmp_path("adopt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"S1":"  Living   Room\u00e9 ","S2":"\u00e9\u00e9"}"#).unwrap();
        let r = DeviceRegistry::new(Some(path.clone()), Arc::new(ManualClock::new()));
        assert_eq!(r.adoption_name(&info("S1", Some(""))).as_deref(), Some("Living Room"));
        assert_eq!(r.adoption_name(&info("S1", None)), None, "old firmware cannot store a name");
        assert_eq!(r.adoption_name(&info("S1", Some("Bench"))), None, "the board already has one");
        assert_eq!(r.adoption_name(&info("S2", Some(""))), None, "nothing printable left");
        r.adoption_accepted("S1");
        assert_eq!(r.stored_name("S1"), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_damaged_names_file_starts_empty() {
        let path = tmp_path("damaged");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        let r = DeviceRegistry::new(Some(path.clone()), Arc::new(ManualClock::new()));
        assert_eq!(r.stored_name("x"), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn board_name_cleaning() {
        assert_eq!(board_name("  Living\u{00e9}   Room \t"), "Living Room");
        assert_eq!(board_name(&"a".repeat(40)).len(), 31);
        assert_eq!(board_name("a b"), "a b");
        assert_eq!(board_name(""), "");
        let p = board_name_payload("Bench");
        assert_eq!(p.len(), 32);
        assert_eq!(&p[..6], b"Bench\0");
    }

    #[test]
    fn every_handle_taken_reuses_the_longest_offline() {
        let (clock, r, _e) = registry();
        for i in 0..255 {
            r.device_online(info(&format!("S{i:03}"), None));
        }
        r.device_offline("S010");
        clock.advance_ms(1);
        r.device_offline("S020");
        let d = r.device_online(info("NEW", None));
        assert_eq!(d.handle, 10);
        assert!(r.device_by_serial("S010").is_none());
    }
}
