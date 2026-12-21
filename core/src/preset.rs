//! Preset management: save/load/delete, names, directory, startup.
//!
//! Save, load and delete are deferred on the device (they run in its main
//! loop, bracketed by a pipeline reset), so each one waits for the device to
//! report completion before touching state.

use std::thread;
use std::time::{Duration, Instant};

use log::warn;

use crate::protocol::*;
use crate::registry::{vc, VendorCommand};
use crate::transport::{DeviceError, LegacyStatusFamily, Result};
use crate::types::*;
use crate::DspiCore;

const DEFERRED_TIMEOUT: Duration = Duration::from_millis(1500);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

impl DspiCore {
    /// A preset SET with the 1.1.6 PRESET_* status (the old write-as-read).
    /// Refusals other than the slot ones are reported to the user.
    fn preset_action(&self, cmd: &VendorCommand, slot: u8) -> Result<u8> {
        let dev = self.dev()?;
        // Queued band writes land first: a save must hold them, and a load
        // must not have them land on top of the preset it applies.
        self.flush_band_writes();
        let r = dev.legacy_action(cmd, slot as u16, &[], LegacyStatusFamily::Preset, &[]);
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
        self.with_device_lock("Saving preset", Duration::from_secs(5), |c| c.save_preset_unlocked(slot))
            .unwrap_or(Ok(PRESET_STATUS_LOCKED))
    }

    /// The save itself, for callers that already hold the lock. Taking it
    /// again would release it early, since a release is not counted.
    pub(crate) fn save_preset_unlocked(&mut self, slot: u8) -> Result<u8> {
        let status = self.preset_action(&vc::STORE::PRESET_SAVE, slot)?;
        if status == PRESET_OK {
            // Wait for the flash write: the slot shows up as occupied and
            // active. Saving over an occupied slot shows it occupied at once,
            // and the firmware has one pending save that its main loop runs
            // after a pending load, so a load sent before the save ran would
            // be saved into this slot (`copy_preset_unlocked` waits the same).
            let bit = 1u16 << slot;
            self.wait_for(|c| {
                let d = c.read_preset_directory()?;
                Ok(d.occupied_mask & bit != 0 && d.last_active == slot)
            });
            self.state.active_preset_slot = slot;
            self.state.preset_occupied |= bit;
        }
        Ok(status)
    }

    pub fn load_preset(&mut self, slot: u8) -> Result<u8> {
        let status = self.preset_action(&vc::STORE::PRESET_LOAD, slot)?;
        if status == PRESET_OK {
            if !self.wait_for(|c| Ok(c.get_preset_active()? == slot)) {
                warn!("Preset {slot} load did not confirm in time");
            }
            self.state.active_preset_slot = slot;
            // Reloading the active slot confirms at once, before the deferred
            // load has run (macOS waits 0.1 s here too).
            thread::sleep(Duration::from_millis(100));
            self.refresh_params()?;
            self.own_load_refreshed = Some(Instant::now());
        }
        Ok(status)
    }

    pub fn delete_preset(&mut self, slot: u8) -> Result<u8> {
        let status = self.preset_action(&vc::STORE::PRESET_DELETE, slot)?;
        if status == PRESET_OK {
            let bit = 1u16 << slot;
            self.wait_for(|c| Ok(c.read_preset_directory()?.occupied_mask & bit == 0));
            self.state.preset_occupied &= !bit;
            // The device clears the slot's name with it
            self.state.preset_names[slot as usize] = [0u8; CHANNEL_NAME_LEN];
            // Deleting the active slot applies factory defaults on the device.
            if self.state.active_preset_slot == slot {
                self.refresh_params()?;
            }
        }
        Ok(status)
    }

    /// Copy the live state into `dest`, then save it back to `source` so
    /// `source` stays active (as the macOS Console does). Each deferred save
    /// must finish (the device reports that slot active) before the next is
    /// sent, or the second would replace the first's pending slot.
    ///
    /// One lock covers both saves and both waits, so no other session can
    /// write between the destination and source snapshots.
    pub fn copy_preset(&mut self, source: u8, dest: u8) -> Result<u8> {
        self.with_device_lock("Copying preset", Duration::from_secs(10), |c| c.copy_preset_unlocked(source, dest))
            .unwrap_or(Ok(PRESET_STATUS_LOCKED))
    }

    fn copy_preset_unlocked(&mut self, source: u8, dest: u8) -> Result<u8> {
        let status = self.save_preset_unlocked(dest)?;
        if status != PRESET_OK {
            return Ok(status);
        }
        if !self.wait_for(|c| Ok(c.get_preset_active()? == dest)) {
            return Ok(0xFF);
        }
        let status = self.save_preset_unlocked(source)?;
        if status == PRESET_OK {
            self.wait_for(|c| Ok(c.get_preset_active()? == source));
            self.state.active_preset_slot = source;
        }
        Ok(status)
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
            output_config_mode: d.get(5).copied().unwrap_or(1),
            master_volume_mode: d.get(6).copied().unwrap_or(0),
        })
    }

    pub fn get_preset_directory(&mut self) -> Result<PresetDirectory> {
        let dir = self.read_preset_directory()?;
        let s = &mut self.state;
        s.preset_occupied = dir.occupied_mask;
        s.preset_startup_mode = dir.startup_mode;
        s.preset_default_slot = dir.default_slot;
        s.active_preset_slot = dir.last_active;
        s.output_config_mode = dir.output_config_mode;
        s.master_volume_mode = dir.master_volume_mode;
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
mod tests {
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
        c.preset_action(&vc::STORE::PRESET_SAVE, 3).unwrap();
        let log = t.requests();
        let last_band = log.iter().rposition(|r| r.dir == Dir::Set && r.id() == vc::FILTER::BAND.id).expect("band sent");
        let save = log.iter().position(|r| r.dir == Dir::Set && r.id() == vc::STORE::PRESET_SAVE.id).expect("save sent");
        assert!(busy.load(Ordering::SeqCst) >= 5, "the band was retried until accepted");
        assert!(save > last_band, "the save went out before the band landed");
    }

    /// Saving over an occupied slot shows it occupied at once: the save is
    /// done only when the directory also shows it active, or a load sent
    /// right after could run first and be saved into it (review m1).
    #[test]
    fn a_save_over_an_occupied_slot_waits_until_it_is_active() {
        let reads = Arc::new(AtomicU32::new(0));
        let n = Arc::clone(&reads);
        let t = MockTransport::new(move |r| {
            if r.dir == Dir::Get && r.id() == vc::STORE::DIRECTORY.id {
                let active = if n.fetch_add(1, Ordering::SeqCst) < 3 { 1 } else { 3 };
                Ok(vec![0b1010, 0, 0, 0, active, 1, 0])
            } else {
                Ok(vec![0; r.w_length as usize])
            }
        });
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        assert_eq!(c.save_preset_unlocked(3).unwrap(), crate::protocol::PRESET_OK);
        assert!(reads.load(Ordering::SeqCst) >= 4, "returned before the save ran");
        assert_eq!(c.state.active_preset_slot, 3);
    }
}
