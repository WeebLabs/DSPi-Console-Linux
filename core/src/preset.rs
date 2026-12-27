//! Preset management: save/load/copy/delete, names, directory, startup.
//!
//! Save, load and delete are deferred on the device (they run in its main
//! loop under a fade), so each one waits for the device to report completion
//! before touching state. STORE.SAVE_STATE says when a save is in flash and
//! whether it worked.

use std::thread;
use std::time::{Duration, Instant};

use log::warn;

use crate::protocol::*;
use crate::registry::{vc, VendorCommand};
use crate::saving::{SaveReading, read_save_state, wait_for_save_state, SAVE_SOUND_AUTOMATIC, SAVE_SOUND_CHANGED};
use crate::transport::{Device, DeviceError, LegacyStatusFamily, Result, VcStatus};
use crate::types::*;
use crate::DspiCore;

const DEFERRED_TIMEOUT: Duration = Duration::from_millis(1500);
const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// ROUTE.USER_MUTE held while presets are loaded in turn, so the speakers do
/// not play them. The flag lives in RAM only: no preset holds it. The user's
/// automations are paused meanwhile: they would react to the mute and to every
/// preset.
pub(crate) struct RuntimeMute {
    /// The value before; None when the device has no such control, and
    /// nothing was changed.
    prior: Option<u8>,
    /// Automations were on, and go on again.
    pub(crate) paused: bool,
}

impl RuntimeMute {
    pub(crate) fn engage(dev: &Device) -> Self {
        let mut mute = RuntimeMute { prior: None, paused: false };
        mute.pause(dev);
        let prior = if dev.implements_set(&vc::ROUTE::USER_MUTE) == Some(false) { None } else { dev.get_u8(&vc::ROUTE::USER_MUTE, 0).ok() };
        mute.prior = prior.filter(|_| dev.set(&vc::ROUTE::USER_MUTE, 0, &[1], true) == VcStatus::Ok);
        mute
    }

    pub(crate) fn is_engaged(&self) -> bool {
        self.prior.is_some()
    }

    pub(crate) fn release(&mut self, dev: &Device) {
        if let Some(p) = self.prior {
            let _ = dev.set(&vc::ROUTE::USER_MUTE, 0, &[(p != 0) as u8], true);
        }
        self.resume(dev);
    }

    /// Automations, when they are on, stop reacting.
    pub(crate) fn pause(&mut self, dev: &Device) {
        let arm = &vc::CS::AUTO_ARM;
        if dev.implements_set(arm) != Some(false) && dev.get_u8(arm, 0).is_ok_and(|on| on == 1) && dev.set(arm, 0, &[0], true) == VcStatus::Ok {
            self.paused = true;
        }
    }

    /// Automations react to what changes from now on.
    pub(crate) fn resume(&mut self, dev: &Device) {
        if std::mem::take(&mut self.paused) {
            let _ = dev.set(&vc::CS::AUTO_ARM, 0, &[1], true);
        }
    }
}

/// The input and volumes in use. Loading a preset may change them, and they
/// are not part of its sound, so a flow that loads presets puts them back
/// (macOS `DeviceListening`).
pub(crate) struct Listening {
    input: Option<u8>,
    volumes: [(VendorCommand, Option<Vec<u8>>); 2],
}

impl Listening {
    pub(crate) fn read(dev: &Device) -> Self {
        let get = |cmd: VendorCommand| (cmd, dev.get_min(&cmd, 0, 4).ok());
        Listening {
            input: dev.get_u8(&vc::INPUT::SOURCE, 0).ok(),
            volumes: [get(vc::ROUTE::USER_VOLUME), get(vc::ROUTE::MASTER_VOLUME)],
        }
    }

    /// Returns once the device uses them again; false when it does not.
    pub(crate) fn put_back(&self, dev: &Device) -> bool {
        let mut done = true;
        for (cmd, was) in &self.volumes {
            let Some(was) = was else { continue };
            if dev.get_min(cmd, 0, 4).ok().as_ref() != Some(was) {
                done &= dev.set(cmd, 0, was, true) == VcStatus::Ok;
            }
        }
        // Sent even when it still reads the same: that cancels a switch the
        // load queued. The device switches on its main loop, after a fade.
        if let Some(input) = self.input {
            done &= dev.set(&vc::INPUT::SOURCE, 0, &[input], true) == VcStatus::Ok && {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    if dev.get_u8(&vc::INPUT::SOURCE, 0).is_ok_and(|v| v == input) {
                        break true;
                    }
                    if Instant::now() >= deadline {
                        break false;
                    }
                    thread::sleep(POLL_INTERVAL);
                }
            };
        }
        done
    }
}

/// Wait until the device has stored the preset it accepted after `before`, or
/// failed to: a `PRESET_*` code, 0xFF when it never said.
pub(crate) fn wait_for_preset_save(dev: &Device, before: &SaveReading, timeout: Duration) -> (u8, Option<SaveReading>) {
    // The device stores its list first and counts that as a save, so only the
    // result says whether the preset followed.
    let after = wait_for_save_state(dev, timeout, |s| {
        (s.saves != before.saves && !s.list_pending) || (s.last_result != 0 && before.last_result == 0)
    });
    match after {
        Some(a) => (a.last_result, after),
        None => (if before.last_result != 0 { before.last_result } else { 0xFF }, None),
    }
}

impl DspiCore {
    /// A preset SET with the 1.1.6 PRESET_* status (the old write-as-read).
    /// Refusals other than the slot ones are reported to the user.
    fn preset_action(&self, cmd: &VendorCommand, slot: u8, overrides: &[(VcStatus, u8)]) -> Result<u8> {
        let dev = self.dev()?;
        // Queued band writes land first: a save must hold them, and a load
        // must not have them land on top of the preset it applies.
        self.flush_band_writes();
        let r = dev.legacy_action(cmd, slot as u16, &[], LegacyStatusFamily::Preset, overrides);
        if let Err(e) = &r {
            if let Some(s) = e.status() {
                dev.report(cmd, slot as u16, s);
            }
        }
        r
    }

    // ═══════════════════════════════════════════════════════════════
    // Preset Save / Load / Delete
    // ═══════════════════════════════════════════════════════════════

    /// Save live state to `slot` under the device lock (spec 7.7, macOS
    /// dbbab79), so no other session's write lands in the snapshot.
    /// `PRESET_STATUS_LOCKED` when another session holds the lock; nothing
    /// is sent then.
    pub fn save_preset(&mut self, slot: u8) -> Result<u8> {
        // A save to the active slot is the flash save other consoles know by
        // that name (macOS `presetSaveLockReason`).
        let reason = if slot == self.state.active_preset_slot { "Saving to flash" } else { "Saving preset" };
        self.with_device_lock(reason, Duration::from_secs(5), |c| c.save_preset_unlocked(slot))
            .unwrap_or(Ok(PRESET_STATUS_LOCKED))
    }

    /// The save itself, for callers that already hold the lock. Taking it
    /// again would release it early, since a release is not counted. Returns
    /// when the device has stored the preset or failed to: a `PRESET_*` code,
    /// 0xFF when it never said.
    pub(crate) fn save_preset_unlocked(&mut self, slot: u8) -> Result<u8> {
        let dev = self.dev()?;
        let before = read_save_state(&dev);
        let status = self.preset_action(&vc::STORE::PRESET_SAVE, slot, &[])?;
        if status != PRESET_OK {
            return Ok(status);
        }
        if let Some(before) = before {
            let (result, after) = wait_for_preset_save(&dev, &before, SAVE_TIMEOUT);
            if let Some(after) = after {
                self.apply_save_state(&after);
            }
            if result != PRESET_OK {
                return Ok(result);
            }
        }
        self.state.active_preset_slot = slot;
        self.state.preset_occupied |= 1 << slot;
        self.fetch_preset_undo();
        Ok(PRESET_OK)
    }

    /// `PRESET_ERR_CRC`: the stored preset is damaged and nothing changed.
    pub fn load_preset(&mut self, slot: u8) -> Result<u8> {
        let status = self.preset_action(&vc::STORE::PRESET_LOAD, slot, &[(VcStatus::VcState, PRESET_ERR_CRC)])?;
        if status == PRESET_OK {
            self.state.active_preset_slot = slot;
            self.baseline_stale = true;
            // Reloading the active slot confirms at once, before the deferred
            // load has run (macOS waits 0.1 s here too); a load that also
            // moves the wiring takes longer than that.
            thread::sleep(Duration::from_millis(100));
            if !self.wait_until_active(slot, DEFERRED_TIMEOUT) {
                warn!("Preset {slot} load did not confirm in time");
            }
            // Loading the active preset again shows only here.
            let dev = self.dev()?;
            let settled = wait_for_save_state(&dev, Duration::from_secs(1), |s| !s.has(SAVE_SOUND_CHANGED | SAVE_SOUND_AUTOMATIC))
                .or_else(|| read_save_state(&dev));
            if let Some(s) = settled {
                self.apply_save_state(&s);
            }
            self.refresh_params()?;
            self.adopt_fetched_baseline();
            self.baseline_stale = false;
            self.own_load_refreshed = Some(Instant::now());
        }
        Ok(status)
    }

    pub fn delete_preset(&mut self, slot: u8) -> Result<u8> {
        let status = self.preset_action(&vc::STORE::PRESET_DELETE, slot, &[])?;
        if status == PRESET_OK {
            let bit = 1u16 << slot;
            self.wait_for(|c| Ok(c.read_preset_directory()?.occupied_mask & bit == 0));
            self.state.preset_occupied &= !bit;
            // The device clears the slot's name with it
            self.state.preset_names[slot as usize] = [0u8; CHANNEL_NAME_LEN];
            self.fetch_preset_undo();
            // Deleting the active slot applies the default sound on the device.
            if self.state.active_preset_slot == slot {
                self.refresh_params()?;
            }
        }
        Ok(status)
    }

    /// Copy the live state into `dest` and leave `source` the active preset.
    /// A save makes its slot active, so the source is loaded again after it:
    /// saving it again would replace what the device can undo, and store
    /// unsaved changes. One lock covers both. 0xFF when the copy was made but
    /// the source could not be loaded again.
    pub fn copy_preset(&mut self, source: u8, dest: u8) -> Result<u8> {
        self.with_device_lock("Copying preset", Duration::from_secs(10), |c| c.copy_preset_unlocked(source, dest))
            .unwrap_or(Ok(PRESET_STATUS_LOCKED))
    }

    fn copy_preset_unlocked(&mut self, source: u8, dest: u8) -> Result<u8> {
        let dev = self.dev()?;
        // The load may bring back another input and volume.
        let listening = Listening::read(&dev);
        let status = self.save_preset_unlocked(dest)?;
        if status != PRESET_OK {
            return Ok(status);
        }
        // A device switch during the save must not let the load run against
        // the new device.
        let same_board = |c: &Self| c.dev().is_ok_and(|d| d.generation() == dev.generation());
        if !same_board(self) {
            return Ok(0xFF);
        }
        let mut mute = RuntimeMute::engage(&dev);
        let loaded = self.load_preset(source);
        let active = matches!(loaded, Ok(PRESET_OK)) && self.wait_until_active(source, Duration::from_secs(5));
        if !same_board(self) {
            return Ok(0xFF);
        }
        if !listening.put_back(&dev) {
            warn!("The input or volume could not be put back");
        }
        mute.release(&dev);
        if !active {
            let _ = self.get_preset_active();
        }
        self.refresh_params()?;
        let loaded = loaded?;
        Ok(if loaded == PRESET_OK && !active { 0xFF } else { loaded })
    }

    /// STORE.PRESET_ACTIVE names `slot`: a deferred load or save has run.
    pub(crate) fn wait_until_active(&mut self, slot: u8, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.get_min(&vc::STORE::PRESET_ACTIVE, 0, 1).is_ok_and(|d| d[0] == slot) {
                return true;
            }
            thread::sleep(POLL_INTERVAL);
        }
        false
    }

    /// Poll `done` until it returns true or the deferred-operation timeout passes.
    fn wait_for(&mut self, mut done: impl FnMut(&mut Self) -> Result<bool>) -> bool {
        let deadline = Instant::now() + DEFERRED_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(true) = done(self) {
                return true;
            }
            thread::sleep(POLL_INTERVAL);
        }
        false
    }

    // ═══════════════════════════════════════════════════════════════
    // Preset Names
    // ═══════════════════════════════════════════════════════════════

    pub fn set_preset_name(&mut self, slot: u8, name: &str) -> Result<()> {
        if slot as usize >= MAX_PRESETS {
            return Err(DeviceError::InvalidArgument);
        }
        let buf = name_to_bytes(name);
        self.state.preset_names[slot as usize] = buf;
        let len = buf.iter().position(|&b| b == 0).unwrap_or(CHANNEL_NAME_LEN - 1);
        self.send(&vc::STORE::PRESET_NAME, slot as u16, &buf[..=len])
    }

    pub fn get_preset_name(&mut self, slot: u8) -> Result<String> {
        if slot as usize >= MAX_PRESETS {
            return Err(DeviceError::InvalidArgument);
        }
        let data = self.get_min(&vc::STORE::PRESET_NAME, slot as u16, 1)?;
        let mut buf = [0u8; CHANNEL_NAME_LEN];
        let len = data.len().min(CHANNEL_NAME_LEN - 1);
        buf[..len].copy_from_slice(&data[..len]);
        self.state.preset_names[slot as usize] = buf;
        Ok(name_from_bytes(&buf))
    }

    pub(crate) fn fetch_preset_name_internal(&mut self, slot: u8) {
        // Empty slots STALL; that is not an error worth logging.
        if self.get_preset_name(slot).is_err() {
            self.state.preset_names[slot as usize] = [0u8; CHANNEL_NAME_LEN];
        }
    }

    // ═══════════════════════════════════════════════════════════════
    // Preset Directory
    // ═══════════════════════════════════════════════════════════════

    fn read_preset_directory(&self) -> Result<PresetDirectory> {
        let d = self.get_min(&vc::STORE::DIRECTORY, 0, 5)?;
        Ok(PresetDirectory {
            occupied_mask: u16::from_le_bytes([d[0], d[1]]),
            startup_mode: d[2],
            default_slot: d[3],
            last_active: d[4],
        })
    }

    pub fn get_preset_directory(&mut self) -> Result<PresetDirectory> {
        let dir = self.read_preset_directory()?;
        let s = &mut self.state;
        s.preset_occupied = dir.occupied_mask;
        s.preset_startup_mode = dir.startup_mode;
        s.preset_default_slot = dir.default_slot;
        s.active_preset_slot = dir.last_active;
        // An empty slot never shows a stale name
        for slot in (0..MAX_PRESETS).filter(|k| dir.occupied_mask & (1 << k) == 0) {
            s.preset_names[slot] = [0u8; CHANNEL_NAME_LEN];
        }
        self.fetch_preset_undo();
        Ok(dir)
    }

    pub(crate) fn fetch_preset_directory_internal(&mut self) {
        if let Err(e) = self.get_preset_directory() {
            warn!("Failed to fetch preset directory: {e}");
        }
    }

    // ═══════════════════════════════════════════════════════════════
    // Startup / Active
    // ═══════════════════════════════════════════════════════════════

    /// mode 0 = load `default_slot` at boot, 1 = load the last active slot.
    pub fn set_preset_startup(&mut self, mode: u8, default_slot: u8) -> Result<()> {
        self.state.preset_startup_mode = mode;
        self.state.preset_default_slot = default_slot;
        self.send(&vc::STORE::STARTUP, 0, &[mode, default_slot])
    }

    pub fn get_preset_active(&mut self) -> Result<u8> {
        let v = self.get_min(&vc::STORE::PRESET_ACTIVE, 0, 1)?[0];
        self.state.active_preset_slot = v;
        Ok(v)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use crate::registry::vc;
    use crate::transport::mock::MockTransport;
    use crate::transport::{Dir, VcStatus};
    use crate::types::*;
    use crate::DspiCore;

    /// A preset save waits for band writes the device is still refusing as
    /// busy, so the saved slot holds them (review finding 13).
    #[test]
    fn a_save_lands_after_pending_band_writes() {
        let busy = Arc::new(AtomicU32::new(0));
        let b = Arc::clone(&busy);
        let t = MockTransport::new(move |r| {
            if r.dir == Dir::Set && r.id() == vc::FILTER::BAND.id && b.fetch_add(1, Ordering::SeqCst) < 4 {
                Err(VcStatus::VcBusy)
            } else {
                Ok(vec![])
            }
        });
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        c.set_filter(2, 4, FilterParams { filter_type: 1, freq: 500.0, q: 1.0, gain: 3.0, qp: 0.707, bypass: false }).unwrap();
        c.preset_action(&vc::STORE::PRESET_SAVE, 3, &[]).unwrap();
        let log = t.requests();
        let last_band = log.iter().rposition(|r| r.dir == Dir::Set && r.id() == vc::FILTER::BAND.id).expect("band sent");
        let save = log.iter().position(|r| r.dir == Dir::Set && r.id() == vc::STORE::PRESET_SAVE.id).expect("save sent");
        assert!(busy.load(Ordering::SeqCst) >= 5, "the band was retried until accepted");
        assert!(save > last_band, "the save went out before the band landed");
    }

    /// A board that saves, loads and answers SAVE_STATE as the firmware does,
    /// each request taking a few polls to run.
    pub(crate) struct Board {
        saves: u32,
        /// Reads of SAVE_STATE until a queued request has run.
        pending: u32,
        queued: Option<(u16, u8)>,
        active: u8,
        input: u8,
        volume: f32,
        last_result: u8,
        /// What a save ends with.
        result: u8,
        /// Automations may start by themselves.
        pub(crate) armed: bool,
    }

    impl Board {
        pub(crate) fn transport() -> (Arc<std::sync::Mutex<Board>>, Arc<MockTransport>) {
            let b = Arc::new(std::sync::Mutex::new(Board {
                saves: 7, pending: 0, queued: None, active: 1, input: 0, volume: -20.0, last_result: 0, result: 0, armed: false,
            }));
            let s = Arc::clone(&b);
            let t = MockTransport::new(move |r| s.lock().unwrap().answer(r));
            *t.bulk.lock().unwrap() = crate::protocol::tests::v42_image();
            (b, t)
        }

        fn answer(&mut self, r: &crate::transport::CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
            let id = r.id();
            if r.dir == Dir::Set {
                if id == vc::STORE::PRESET_SAVE.id || id == vc::STORE::PRESET_LOAD.id {
                    self.queued = Some((id, r.w_value as u8));
                    self.pending = 3;
                } else if id == vc::CS::AUTO_ARM.id {
                    self.armed = r.payload[0] != 0;
                } else if id == vc::INPUT::SOURCE.id {
                    self.input = r.payload[0];
                } else if id == vc::ROUTE::MASTER_VOLUME.id {
                    self.volume = f32::from_le_bytes(r.payload[..4].try_into().unwrap());
                }
                return Ok(vec![]);
            }
            if id == vc::STORE::SAVE_STATE.id || id == vc::STORE::PRESET_ACTIVE.id {
                if self.pending > 0 {
                    self.pending -= 1;
                } else if let Some((cmd, slot)) = self.queued.take() {
                    if cmd == vc::STORE::PRESET_SAVE.id {
                        // The list is written first, and counts
                        self.last_result = self.result;
                        self.saves += 1;
                    } else {
                        // What the preset recalls
                        self.input = 2;
                        self.volume = -40.0;
                    }
                    if self.last_result == 0 {
                        self.active = slot;
                    }
                }
            }
            let mut d = vec![0u8; r.w_length as usize];
            if id == vc::STORE::SAVE_STATE.id {
                d[2] = self.last_result;
                d[4..8].copy_from_slice(&self.saves.to_le_bytes());
                d[8] = if self.queued.is_some() { 0x02 } else { 0 };
            } else if id == vc::STORE::PRESET_ACTIVE.id {
                d[0] = self.active;
            } else if id == vc::CS::AUTO_ARM.id {
                d[0] = self.armed as u8;
            } else if id == vc::INPUT::SOURCE.id {
                d[0] = self.input;
            } else if id == vc::ROUTE::MASTER_VOLUME.id {
                d[..4].copy_from_slice(&self.volume.to_le_bytes());
            }
            Ok(d)
        }
    }

    /// macOS LinkLockUsageTests: a save and a copy take the device lock and
    /// give it back however they end; refused, they send nothing.
    #[test]
    fn saves_and_copies_hold_the_device_lock() {
        for result in [0, 4] {
            let (b, t) = Board::transport();
            b.lock().unwrap().result = result;
            t.lock.lock().unwrap().0 = true;
            let mut c = DspiCore::new();
            c.device_manager.attach_for_test(t.clone());
            assert_eq!(c.save_preset(2).unwrap() == 0, result == 0);
            assert_eq!(*t.lock.lock().unwrap(), (true, 1, 1));
            let _ = c.copy_preset(2, 5);
            assert_eq!(*t.lock.lock().unwrap(), (true, 2, 2));
        }
        let (_b, t) = Board::transport();
        t.lock.lock().unwrap().0 = false;
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        assert_eq!(c.save_preset(2).unwrap(), crate::protocol::PRESET_STATUS_LOCKED);
        assert_eq!(c.copy_preset(2, 5).unwrap(), crate::protocol::PRESET_STATUS_LOCKED);
        assert!(t.requests().iter().all(|r| r.dir == Dir::Get), "nothing written");
    }

    /// macOS testSavePresetWaitsForTheDeviceAndReportsItsResult: a save over
    /// an occupied slot shows it occupied at once, so only SAVE_STATE says
    /// when it is in flash (a load sent before that would be saved into it).
    #[test]
    fn a_save_waits_for_the_device_and_reports_its_result() {
        let (board, t) = Board::transport();
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        c.state.preset_occupied = 0b1010;
        assert_eq!(c.save_preset(3).unwrap(), crate::protocol::PRESET_OK);
        assert!(board.lock().unwrap().queued.is_none(), "returned before the save ran");
        assert_eq!(c.state.active_preset_slot, 3);
        // The flash write fails
        board.lock().unwrap().result = crate::protocol::PRESET_ERR_FLASH_WRITE;
        assert_eq!(c.save_preset(5).unwrap(), crate::protocol::PRESET_ERR_FLASH_WRITE);
        assert_eq!((c.state.active_preset_slot, c.state.preset_occupied), (3, 0b1010));
    }

    /// macOS testCopyPresetSavesOnlyTheDestinationAndPutsEverythingElseBack.
    #[test]
    fn a_copy_saves_only_the_destination_and_puts_the_rest_back() {
        let (board, t) = Board::transport();
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        assert_eq!(c.copy_preset(1, 4).unwrap(), crate::protocol::PRESET_OK);
        let sets: Vec<(u16, u16)> = t.requests().iter().filter(|r| r.dir == Dir::Set).map(|r| (r.id(), r.w_value)).collect();
        let saves: Vec<u16> = sets.iter().filter(|s| s.0 == vc::STORE::PRESET_SAVE.id).map(|s| s.1).collect();
        let loads: Vec<u16> = sets.iter().filter(|s| s.0 == vc::STORE::PRESET_LOAD.id).map(|s| s.1).collect();
        assert_eq!((saves, loads), (vec![4], vec![1]));
        let b = board.lock().unwrap();
        assert_eq!((b.active, b.input, b.volume), (1, 0, -20.0));
        assert_eq!(c.state.active_preset_slot, 1);
        assert_eq!(c.state.preset_occupied & (1 << 4), 1 << 4);
        // Muted while the source loads, and released last
        let mutes: Vec<u8> = t.requests().iter().filter(|r| r.dir == Dir::Set && r.id() == vc::ROUTE::USER_MUTE.id).map(|r| r.payload[0]).collect();
        assert_eq!(mutes, vec![1, 0]);
        assert!(!t.requests().iter().any(|r| r.dir == Dir::Set && r.id() == vc::CS::AUTO_ARM.id), "automations are off");
    }

    /// "When Mute goes on, switch the amplifier off" must not run because a
    /// copy or a backup mutes the outputs.
    #[test]
    fn automations_are_paused_around_the_mute() {
        let (board, t) = Board::transport();
        board.lock().unwrap().armed = true;
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        assert_eq!(c.copy_preset(1, 4).unwrap(), crate::protocol::PRESET_OK);
        let ids = [vc::CS::AUTO_ARM.id, vc::ROUTE::USER_MUTE.id, vc::STORE::PRESET_LOAD.id];
        let sets: Vec<(u16, u8)> = t.requests().iter().filter(|r| r.dir == Dir::Set && ids.contains(&r.id()))
            .map(|r| (r.id(), r.payload.first().copied().unwrap_or(0))).collect();
        assert_eq!(sets, [(ids[0], 0), (ids[1], 1), (ids[2], 0), (ids[1], 0), (ids[0], 1)]);
        assert!(board.lock().unwrap().armed);
    }

    #[test]
    fn a_damaged_preset_changes_nothing() {
        let t = MockTransport::new(|r| if r.dir == Dir::Set { Err(VcStatus::VcState) } else { Ok(vec![0; r.w_length as usize]) });
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t);
        c.state.active_preset_slot = 2;
        assert_eq!(c.load_preset(6).unwrap(), crate::protocol::PRESET_ERR_CRC);
        assert_eq!(c.state.active_preset_slot, 2);
    }
}
