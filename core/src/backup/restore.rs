//! Restoring a device (macOS `DeviceRestoreEngine`). The device stores the
//! whole restore at its end, or goes back to what it had (STORE.SAVE_HOLD).
//! Presets are the exception: each is stored as it is saved.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::cs::config::{status_text, ControlsConfig};
use crate::cs::Binding;
use crate::pinio::input_source_title;
use crate::preset::RuntimeMute;
use crate::presetfile::{ImportReport, IMPORT_HARDWARE, IMPORT_IO_ONLY, IMPORT_ONLY_PRESET_WIRING, IMPORT_RESTORE, IMPORT_VOLUMES};
use crate::protocol::*;
use crate::registry::{name_of, vc};
use crate::saving::SaveHold;
use crate::transport::{Device, RefusalQueue, VcStatus};
use crate::types::{sanitize_name, I2cConfig, UartConfig};

use super::capture::name_text;
use super::cs_plan::{self, CsCaps};
use super::devio::{preset_failure, Ctx, Lease, Stop, R};
use super::document::*;
use super::plan::{self, RestoreOptions, RestoreReport, Step, SLOT_COUNT};
use super::{wireless, Cancel, CoreAccess, Progress};

const LOCK_REASON: &str = "Restoring a backup";

/// Refusals of writes that do not wait go to the report while this lives, not
/// to the main window.
struct Refusals(Arc<RefusalQueue>);

impl Refusals {
    fn collect(queue: Arc<RefusalQueue>) -> Self {
        queue.collect(true);
        Refusals(queue)
    }
    fn report(&self, phase: &str, report: &mut RestoreReport) {
        for r in self.0.take_collected() {
            report.skip(format!("{phase}: {} was refused ({})", name_of(r.command), r.status.reason()));
        }
    }
}

impl Drop for Refusals {
    fn drop(&mut self) {
        self.0.collect(false);
    }
}

/// Write a backup to the connected device, as far as `options` and the device
/// allow. The report says what was done and what was not.
pub fn restore<A: CoreAccess>(a: &A, doc: &BackupDocument, options: RestoreOptions, cancel: &Cancel, progress: &Progress) -> RestoreReport {
    let mut report = RestoreReport { muted: true, ..Default::default() };
    let mut ctx = Ctx::new(a, cancel, progress);
    ctx.report(0.0, "Restoring...");
    let (Some(transport), Ok(dev)) = (a.with(|c| c.device_manager.transport()), ctx.dev()) else {
        report.aborted = Some("No device connected.".into());
        return report;
    };
    ctx.lease = Lease::acquire(transport, LOCK_REASON, ctx.timing.lock_renew_after);
    if ctx.lease.is_none() {
        report.lock_refused = true;
        return report;
    }
    let quiet = ctx.quiesce(ctx.timing.write_settle.max(Duration::from_millis(700)), true).map(|_| SaveHold::begin(&dev));
    let hold = match quiet {
        Ok(Ok(hold)) => hold,
        Ok(Err(why)) => {
            report.aborted = Some(why);
            return report;
        }
        Err(stop) => {
            stopped(stop, &mut report);
            return report;
        }
    };
    let mut run = Run {
        doc,
        options,
        refusals: Refusals::collect(a.with(|c| c.device_manager.refusals())),
        occupied: 0,
        slot: 0,
        input: None,
        master_volume_db: 0.0,
        automations_were_armed: false,
        controls_replaced: false,
        sound_replaced: false,
        wireless_rest: vec![],
        phase: String::new(),
        dev,
        report,
        ctx,
    };
    run.before();
    let mut mute = RuntimeMute::engage(&run.dev);
    run.automations_were_armed = mute.paused;
    run.report.muted = mute.is_engaged();
    if let Err(stop) = run.steps() {
        stopped(stop, &mut run.report);
    }
    run.wrap_up(hold, &mut mute);
    run.report
}

fn stopped(stop: Stop, report: &mut RestoreReport) {
    match stop {
        Stop::Cancelled => report.cancelled = true,
        Stop::Io(m) => report.aborted = Some(m),
    }
}

struct Run<'a, A: CoreAccess> {
    ctx: Ctx<'a, A>,
    dev: Device,
    doc: &'a BackupDocument,
    options: RestoreOptions,
    report: RestoreReport,
    refusals: Refusals,
    /// What is being written, for refusals that arrive late.
    phase: String,

    // The device before it:
    occupied: u16,
    /// The preset and input an early stop goes back to.
    slot: usize,
    input: Option<u8>,
    master_volume_db: f32,

    automations_were_armed: bool,
    /// Whether automations are on is the backup's to say.
    controls_replaced: bool,
    /// What plays is no longer the preset that was active.
    sound_replaced: bool,
    /// Inputs that could not be turned off while in use.
    wireless_rest: Vec<(i64, i64)>,
}

/// "A", "A and B", "A, B, and C".
fn joined(parts: &[&str]) -> String {
    match parts {
        [] => String::new(),
        [a] => a.to_string(),
        [a, b] => format!("{a} and {b}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

impl<A: CoreAccess> Run<'_, A> {
    fn before(&mut self) {
        let dir = self.ctx.directory();
        self.input = self.ctx.read_input_source();
        let active;
        (active, self.master_volume_db) = self.ctx.a.with(|c| (c.state.active_preset_slot, c.state.master_volume_db));
        self.occupied = dir.map_or(0, |d| d.occupied_mask);
        self.slot = dir.map_or(active, |d| d.last_active) as usize;
    }

    fn steps(&mut self) -> R<()> {
        let steps = plan::steps(self.doc, &self.options, self.occupied);
        let total = steps.iter().map(Step::weight).sum::<u32>().max(1);
        let mut done = 0;
        for step in steps {
            self.ctx.check()?;
            self.ctx.ensure_connected()?;
            if !self.ctx.same_device() {
                return Err(Stop::Io("The device changed during the restore.".into()));
            }
            self.ctx.keep_lock()?;
            self.phase = self.title(step);
            self.ctx.report(done as f64 / total as f64, format!("{}...", self.phase));
            self.report.wrote_anything = true;
            let result = self.step(step);
            self.refusals.report(&self.phase, &mut self.report);
            result?;
            done += step.weight();
        }
        Ok(())
    }

    fn title(&self, step: Step) -> String {
        match step {
            Step::ReleasePins => "Releasing pins".into(),
            Step::DeviceSettings => "Device settings".into(),
            Step::Wireless => "Wireless inputs".into(),
            Step::Wiring => "Inputs and outputs".into(),
            Step::MasterVolume => "Master volume".into(),
            Step::Preset(slot) => format!("Preset {}", self.preset_label(slot)),
            Step::RemovePreset(slot) => format!("Removing preset {}", slot + 1),
            Step::UnsavedChanges => "Unsaved changes".into(),
            Step::Startup => "Startup preset".into(),
            Step::DacMute => "DAC hardware mute".into(),
            Step::ControlSurfaces => "Control surfaces".into(),
            Step::ControlInterfaces => "Control interfaces".into(),
            Step::OutputLatency => "Output latency".into(),
        }
    }

    fn preset_label(&self, slot: i64) -> String {
        slot_label(slot, self.doc.presets.iter().find(|p| p.slot == slot).map_or("", |p| &p.name))
    }

    fn step(&mut self, step: Step) -> R<()> {
        match step {
            Step::ReleasePins => self.release_pins(),
            Step::DeviceSettings => self.device_settings(),
            Step::Wireless => {
                if let Some(block) = &self.doc.wireless {
                    self.wireless_rest = wireless::restore(&self.ctx, block, &mut self.report)?;
                }
                Ok(())
            }
            Step::Wiring => self.wiring(),
            Step::MasterVolume => self.master_volume(),
            Step::Preset(slot) => self.preset(slot),
            Step::RemovePreset(slot) => self.remove_preset(slot),
            Step::UnsavedChanges => self.unsaved_changes(),
            Step::Startup => self.startup(),
            Step::DacMute => self.dac_mute(),
            Step::ControlSurfaces => self.control_surfaces(),
            Step::ControlInterfaces => self.control_interfaces(),
            Step::OutputLatency => self.output_latency(),
        }
    }

    // ── Steps ───────────────────────────────────────────────────────

    fn release_pins(&mut self) -> R<()> {
        let a = self.ctx.a;
        let controls = self.options.control_surfaces && self.doc.control_surfaces.as_ref().is_some_and(cs_plan::is_readable);
        if controls {
            self.controls_replaced = true;
            self.automations_were_armed |= self.ctx.with_cs(|cs| {
                if !cs.cs.supported {
                    return false;
                }
                // Nothing may start by itself while its steps and events are
                // replaced. A bound control moves the switch without a
                // notification, so it is read now
                cs.cs_read_auto_status();
                let armed = cs.cs.armed() == Some(true);
                if armed {
                    cs.cs_set_armed(false);
                }
                for slot in 0..cs.cs.max_bindings as usize {
                    if cs.cs.bindings[slot] != Binding::default() {
                        let _ = cs.apply(&json!({ "op": "binding", "index": slot, "binding": Binding::default().json() }));
                    }
                }
                armed
            })?;
        }
        if self.options.control_interfaces && self.doc.control_interfaces.is_some() && self.ctx.local_usb {
            a.with(|c| {
                let _ = c.fetch_ctrl_ifaces();
                if !c.state.ctrl_iface_supported {
                    return;
                }
                let (uart, i2c) = (c.state.uart, c.state.i2c);
                if uart.enabled {
                    let _ = c.set_uart(UartConfig { enabled: false, ..uart });
                }
                if i2c.enabled {
                    let _ = c.set_i2c(I2cConfig { enabled: false, ..i2c });
                }
            });
        }
        if self.options.hardware_io && self.doc.device.dac_mute.is_some() {
            let turned_off = a.with(|c| {
                let _ = c.fetch_dac_mute();
                let s = &c.state;
                let (low, pin, hold, release) = (s.dac_mute_active_low, s.dac_mute_pin, s.dac_mute_hold_ms, s.dac_mute_release_ms);
                s.dac_mute_supported && s.dac_mute_enabled && c.set_dac_mute(false, low, pin, hold, release).is_ok()
            });
            if turned_off {
                thread::sleep(Duration::from_millis(150));
                let _ = a.with(|c| c.fetch_dac_mute());
            }
        }
        // The device frees the pins on its main loop
        self.ctx.sleep(Duration::from_millis(if self.ctx.network { 400 } else { 250 }))
    }

    fn device_settings(&mut self) -> R<()> {
        let (a, d) = (self.ctx.a, &self.doc.device);
        if let Some(name) = &d.name {
            if a.with(|c| c.state.device_name_supported) {
                let clean = sanitize_name(name);
                a.with(|c| if clean != name_text(&c.state.device_name) { c.set_device_name(&clean) } else { Ok(()) })?;
                self.report.restored("Board name");
            } else if !name.is_empty() {
                self.report.skip("Board name (not supported by this firmware)");
            }
        }
        if let Some(names) = &d.input_source_names {
            if a.with(|c| c.state.source_names_supported) {
                let bluetooth = self.ctx.implements(&vc::RADIO::BT_AUDIO_STATUS, true);
                for (source, name) in names {
                    let here = *source == INPUT_SOURCE_BLUETOOTH as i64 && bluetooth
                        || (0..INPUT_SOURCE_BLUETOOTH as i64).contains(source);
                    if !here {
                        if !name.is_empty() {
                            self.report.skip(format!("Name \"{name}\" of input source {source} (no such source here)"));
                        }
                        continue;
                    }
                    let (source, clean) = (*source as u8, sanitize_name(name));
                    a.with(|c| {
                        if clean != name_text(&c.state.source_names[source as usize]) { c.set_source_name(source, &clean) } else { Ok(()) }
                    })?;
                }
                self.report.restored("Input source names");
            } else if names.iter().any(|(_, n)| !n.is_empty()) {
                self.report.skip("Input source names (not supported by this firmware)");
            }
        }
        if let Some(on) = self.doc.lg_sound_sync() {
            if self.ctx.implements(&vc::INPUT::LG_SOUND_SYNC_ENABLE, false) {
                a.with(|c| c.set_lg_sound_sync(on))?;
                self.report.restored("LG Sound Sync");
            } else if on {
                self.report.skip("LG Sound Sync (not supported by this firmware)");
            }
        }
        if let Some((at_silence, seconds)) = d.save_policy {
            if a.with(|c| c.set_save_policy(at_silence as u8, seconds.clamp(1, 60) as u8)).is_ok() {
                self.report.restored("When settings are saved");
            }
        }
        Ok(())
    }

    fn merge(&mut self, applied: &ImportReport, prefix: &str) {
        if applied.locked_out {
            self.report.skip(format!("{prefix}: the device lock was lost"));
        }
        for c in &applied.missing {
            self.report.skip(format!("{prefix}: channel {c} (not on this device)"));
        }
        for s in &applied.skipped {
            self.report.skip(format!("{prefix}: {s}"));
        }
    }

    fn wiring(&mut self) -> R<()> {
        const WHAT: &str = "Inputs and outputs";
        let a = self.ctx.a;
        let Some(doc) = self.doc.wiring() else { return Ok(()) };
        // The writes must not land in a preset that has its own
        let recall = a.with(|c| c.state.preset_recall);
        if recall & PRESET_RECALL_WIRING != 0 {
            self.sound_replaced = true;
            if let Some(why) = self.ctx.set_recall(recall & !PRESET_RECALL_WIRING, true)? {
                self.report.skip(format!("{WHAT} ({why})"));
                return Ok(());
            }
        }
        // An input cannot be switched off while it plays, and each preset
        // chooses its own
        if self.options.presets && !self.doc.presets.is_empty() && self.ctx.read_input_source() != Some(INPUT_SOURCE_USB) {
            let taken = matches!(a.with(|c| c.set_input_source_and_wait(INPUT_SOURCE_USB)), Ok(PIN_CONFIG_SUCCESS));
            if !taken || !self.wait_for_input(INPUT_SOURCE_USB)? {
                self.report.skip("The input in use could not be left, so it may keep its old settings");
            }
        }
        let applied = self.ctx.import(&doc, IMPORT_HARDWARE | IMPORT_IO_ONLY | IMPORT_RESTORE)?;
        self.merge(&applied, WHAT);
        self.report.restored(WHAT);
        self.ctx.quiesce(self.ctx.timing.write_settle, true)
    }

    /// The device switches on its main loop, after a fade.
    fn wait_for_input(&self, source: u8) -> R<bool> {
        let deadline = Instant::now() + self.ctx.timing.source_land;
        loop {
            if self.ctx.read_input_source() == Some(source) {
                return Ok(true);
            }
            self.ctx.ensure_connected()?;
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.ctx.sleep(self.ctx.poll_interval())?;
        }
    }

    fn master_volume(&mut self) -> R<()> {
        let live = self.doc.master_volume_db().is_none_or(|db| self.ctx.set_master_volume_now(db));
        let start = self.doc.startup_volume();
        if start.is_none_or(|v| self.ctx.a.with(|c| c.set_startup_volume(v.fixed as u8, v.db)).is_ok()) && live {
            self.report.restored("Master volume");
        } else if !live {
            self.report.skip("Master volume (the device did not take it)");
        }
        Ok(())
    }

    fn preset(&mut self, slot: i64) -> R<()> {
        let doc = self.doc;
        let Some(entry) = doc.presets.iter().find(|p| p.slot == slot) else { return Ok(()) };
        let label = format!("Preset {}", self.preset_label(slot));
        let lost = doc.settings_lost(entry);
        if !lost.is_empty() {
            let lost = joined(&lost);
            self.report.skip(format!("{label}: its own {lost} (now one setting for the whole device, taken from the startup preset)"));
        }
        self.sound(entry, &label)?;
        self.ctx.keep_lock()?;
        let (status, named) = self.ctx.save_settled(slot as usize, &entry.name, self.ctx.timing.flash)?;
        if status != PRESET_OK {
            self.report.skip(format!("{label} could not be saved ({})", preset_failure(status)));
            return Ok(());
        }
        if !named {
            self.report.skip(format!("{label}: its name (the device did not store it)"));
        }
        self.report.presets_restored.push(self.preset_label(slot));
        Ok(())
    }

    /// A preset's sound, live, with what it brings back besides.
    fn sound(&mut self, entry: &BackupPreset, label: &str) -> R<()> {
        self.sound_replaced = true;
        // What the document does not know of starts as the factory has it too
        if self.ctx.implements(&vc::STORE::RESET_SOUND, false) {
            self.ctx.reset_sound()?;
        }
        let mut recall = self.doc.recall(entry);
        if recall & PRESET_RECALL_WIRING != 0 && !self.options.hardware_io {
            recall &= !PRESET_RECALL_WIRING;
            self.report.skip(format!("{label}: its own inputs and outputs (not chosen for this restore)"));
        }
        let current = self.ctx.a.with(|c| c.state.preset_recall);
        // Own wiring starts from the device's, not from the preset restored
        // before this one
        let both = recall & current & PRESET_RECALL_WIRING != 0;
        let mut why = if both { self.ctx.set_recall(current & !PRESET_RECALL_WIRING, true)? } else { None };
        if why.is_none() {
            why = self.ctx.set_recall(recall, true)?;
        }
        if let Some(why) = why {
            self.report.skip(format!("{label}: what it brings back besides its sound ({why})"));
            recall &= !PRESET_RECALL_WIRING;
        }
        let own = (recall & PRESET_RECALL_MASTER_VOLUME != 0)
            .then(|| entry.document.get("global").and_then(|g| float(g, "masterVolumeDb"))).flatten();
        let device = if self.options.device_settings { self.doc.master_volume_db() } else { Some(self.master_volume_db) };
        if own.or(device).is_some_and(|db| !self.ctx.set_master_volume_now(db)) {
            self.report.skip(format!("{label}: master volume (the device did not take it)"));
        }
        let hardware = if recall & PRESET_RECALL_WIRING != 0 { IMPORT_HARDWARE | IMPORT_ONLY_PRESET_WIRING } else { 0 };
        let applied = self.ctx.import(&entry.document, IMPORT_VOLUMES | IMPORT_RESTORE | hardware)?;
        self.merge(&applied, label);
        self.ctx.quiesce(self.ctx.timing.write_settle.max(Duration::from_millis(300)), true)?;
        self.input_lands(&entry.document, label)
    }

    /// Wait until the device plays the preset's input: a save stores the one
    /// it is on.
    fn input_lands(&mut self, doc: &Value, label: &str) -> R<()> {
        let wanted = doc.get("global").and_then(|g| int(g, "inputSource")).and_then(|s| u8::try_from(s).ok()).unwrap_or(INPUT_SOURCE_USB);
        if !self.ctx.a.with(|c| c.input_source_selectable(wanted)) || self.ctx.read_input_source() == Some(wanted) {
            return Ok(());
        }
        let _ = self.ctx.a.with(|c| c.set_input_source_and_wait(wanted));
        if !self.wait_for_input(wanted)? {
            let title = self.ctx.a.with(|c| input_source_title(wanted, c.state.spdif_rx_count > 1));
            self.report.skip(format!("{label}: input source {title} (the device did not switch to it before the preset was saved)"));
        }
        Ok(())
    }

    fn remove_preset(&mut self, slot: i64) -> R<()> {
        let label = slot_label(slot, &self.ctx.preset_name(slot as usize));
        let status = self.ctx.delete_settled(slot as usize, self.ctx.timing.flash, self.ctx.timing.source_settle, true)?;
        if status == PRESET_OK {
            self.report.presets_removed.push(label);
        } else {
            self.report.skip(format!("Preset {label} could not be removed ({})", preset_failure(status)));
        }
        Ok(())
    }

    /// Over the active preset, as they were, and not saved to it.
    fn unsaved_changes(&mut self) -> R<()> {
        const WHAT: &str = "Unsaved changes";
        let Some(document) = self.doc.unsaved.clone() else { return Ok(()) };
        let slot = self.doc.device.active_slot.unwrap_or(0).clamp(0, SLOT_COUNT - 1);
        if self.ctx.directory().is_none_or(|d| d.last_active as i64 != slot) {
            if let Some(why) = self.ctx.load(slot as usize, true)? {
                self.report.skip(format!("{WHAT} (preset slot {} could not be loaded: {why})", slot + 1));
                return Ok(());
            }
        }
        self.sound(&BackupPreset { slot, name: String::new(), document }, WHAT)?;
        self.report.restored(WHAT);
        Ok(())
    }

    fn startup(&mut self) -> R<()> {
        let d = &self.doc.device;
        let Some(now) = self.ctx.directory() else { return Ok(()) };
        let mode = d.startup_mode.unwrap_or(now.startup_mode as i64);
        let slot = d.default_slot.unwrap_or(now.default_slot as i64);
        if !(0..=1).contains(&mode) || !(0..SLOT_COUNT).contains(&slot) {
            self.report.skip("Startup preset setting (values not understood by this version)");
            return Ok(());
        }
        if (mode, slot) != (now.startup_mode as i64, now.default_slot as i64) {
            self.ctx.a.with(|c| c.set_preset_startup(mode as u8, slot as u8))?;
        }
        self.report.restored("Startup preset");
        Ok(())
    }

    fn dac_mute(&mut self) -> R<()> {
        const WHAT: &str = "DAC hardware mute";
        let Some(m) = &self.doc.device.dac_mute else { return Ok(()) };
        let a = self.ctx.a;
        let on = flag(m, "enabled").unwrap_or(false);
        if !a.with(|c| c.state.dac_mute_supported) {
            if on {
                self.report.skip(format!("{WHAT} (not supported by this firmware)"));
            }
            return Ok(());
        }
        let value = |key: &str, default: i64, max: i64| int(m, key).unwrap_or(default).clamp(0, max);
        let pin = value("pin", 11, 255) as u8;
        let mut d = [0u8; 16];
        (d[0], d[1], d[2]) = (on as u8, flag(m, "activeLow").unwrap_or(true) as u8, pin);
        d[4..6].copy_from_slice(&(value("holdMs", 5, 65535) as u16).to_le_bytes());
        d[6..8].copy_from_slice(&(value("releaseMs", 0, 65535) as u16).to_le_bytes());
        let status = self.ctx.set(&vc::OUTPUT::DAC_MUTE_CONFIG, 0, &d);
        if status != VcStatus::Ok {
            self.report.skip(format!("{WHAT} ({})", status.reason()));
            return Ok(());
        }
        // The device claims the pin on its main loop; a held pin shows up as a
        // readback that did not take
        self.ctx.sleep(Duration::from_millis(150))?;
        let took = a.with(|c| c.fetch_dac_mute().is_err() || (c.state.dac_mute_enabled && c.state.dac_mute_pin == pin));
        if on && !took {
            self.report.skip(format!("{WHAT} (GPIO {pin} could not be claimed)"));
        } else {
            self.report.restored(WHAT);
        }
        Ok(())
    }

    fn control_surfaces(&mut self) -> R<()> {
        const WHAT: &str = "Control surfaces";
        let Some(block) = &self.doc.control_surfaces else { return Ok(()) };
        if !cs_plan::is_readable(block) {
            self.report.skip(format!("{WHAT} (saved by a test build whose format was never released)"));
            return Ok(());
        }
        let (live, caps) = self.ctx.a.with(|c| {
            let caps = CsCaps::of(&c.cs, c.state.num_input_channels as usize, c.state.num_output_channels as usize);
            (ControlsConfig::from_state(&c.cs), caps)
        });
        let Some(live) = live else {
            if !cs_plan::is_empty(block) {
                self.report.skip(format!("{WHAT} (not supported by this firmware)"));
            }
            return Ok(());
        };
        let plan = cs_plan::build(block, &caps, self.doc.input_count());
        for s in plan.skipped {
            self.report.skip(s);
        }
        let mut target = plan.config;
        target.armed = caps.has_automations().then(|| block.automations_armed.unwrap_or(self.automations_were_armed));
        let ctx = &self.ctx;
        for refused in ctx.with_cs(|cs| cs.write_controls(&target, &live, || ctx.same_device()))? {
            self.report.skip(refused.with_reason());
        }
        self.report.restored(WHAT);
        Ok(())
    }

    fn control_interfaces(&mut self) -> R<()> {
        const WHAT: &str = "UART / I2C control interfaces";
        let Some(block) = &self.doc.control_interfaces else { return Ok(()) };
        let a = self.ctx.a;
        let uart = block.uart.as_deref().and_then(unhex).and_then(|d| UartConfig::parse(&d));
        let i2c = block.i2c.as_deref().and_then(unhex).and_then(|d| I2cConfig::parse(&d));
        if !a.with(|c| c.state.ctrl_iface_supported) {
            if uart.is_some_and(|c| c.enabled) || i2c.is_some_and(|c| c.enabled) {
                self.report.skip(format!("{WHAT} (not supported by this firmware)"));
            }
            return Ok(());
        }
        if !self.ctx.local_usb {
            self.report.skip(format!("{WHAT} (can only be changed over USB)"));
            return Ok(());
        }
        let _ = a.with(|c| c.fetch_ctrl_ifaces());
        // Refused at once, or the pins turn out to be held when the device
        // applies it on its main loop
        let settle = Duration::from_millis(250);
        if let Some(want) = uart {
            let mut st = PIN_CONFIG_SUCCESS;
            if a.with(|c| c.state.uart) != want {
                st = a.with(|c| c.set_uart(want))?;
                thread::sleep(settle);
                let now = a.with(|c| c.fetch_ctrl_ifaces().ok().map(|_| (c.state.uart == want, c.state.ctrl_status.uart_last_status)));
                st = applied_status(st, now);
            }
            self.interface("UART control interface", st);
        }
        if let Some(want) = i2c {
            let mut st = PIN_CONFIG_SUCCESS;
            if a.with(|c| c.state.i2c) != want {
                st = a.with(|c| c.set_i2c(want))?;
                thread::sleep(settle);
                let now = a.with(|c| c.fetch_ctrl_ifaces().ok().map(|_| (c.state.i2c == want, c.state.ctrl_status.i2c_last_status)));
                st = applied_status(st, now);
            }
            self.interface("I2C control interface", st);
        }
        Ok(())
    }

    fn interface(&mut self, what: &str, status: u8) {
        if status == PIN_CONFIG_SUCCESS {
            self.report.restored(what);
        } else {
            self.report.skip(format!("{what} was refused ({})", status_text(status)));
        }
    }

    fn output_latency(&mut self) -> R<()> {
        const WHAT: &str = "Output latency";
        let Some(id) = self.doc.device.output_latency_id else { return Ok(()) };
        let (supported, offered, now) = self.ctx.a.with(|c| {
            let _ = c.fetch_output_latency();
            let s = &c.state;
            let options = &s.latency_options[..(s.latency_option_count as usize).min(s.latency_options.len())];
            (s.latency_supported, options.iter().any(|o| o.id as i64 == id), s.latency.requested_id as i64)
        });
        if !supported {
            self.report.skip(format!("{WHAT} (not supported by this firmware)"));
        } else if id <= 0 || !offered {
            self.report.skip(format!("{WHAT} option {id} (not offered by this firmware)"));
        } else if now != id && self.ctx.set(&vc::OUTPUT::LATENCY, 0, &[id as u8]) != VcStatus::Ok {
            self.report.skip(format!("{WHAT} (the device kept another setting; it may not suit the output types)"));
        } else {
            self.report.restored(WHAT);
        }
        Ok(())
    }

    // ── The end ─────────────────────────────────────────────────────

    /// After the last step, or an early stop.
    fn wrap_up(&mut self, hold: SaveHold, mute: &mut RuntimeMute) {
        if !self.ctx.same_device() {
            // Its hold runs out and it discards what was not stored
            self.report.settings_restored.clear();
            self.report.settings_put_back = Some("The device drops the settings it had not stored and goes back to its earlier ones.");
            return;
        }
        let done = self.report.completed();
        if done {
            wireless::restore_rest(&self.ctx, &std::mem::take(&mut self.wireless_rest), &mut self.report);
        }
        self.ctx.report(1.0, "Saving...");
        if done {
            // Stored as they are to stay
            mute.paused &= !self.controls_replaced;
            mute.resume(&self.dev);
            if !hold.save() {
                self.report.skip("The device settings are active but could not be stored. Use Save Now in Settings to try again");
            }
            mute.pause(&self.dev);
            // The preset's own wiring gave way to the device's, and no
            // restored preset took its place
            let plays_restored = self.options.presets && (!self.doc.presets.is_empty() || self.doc.unsaved.is_some());
            if self.sound_replaced && !plays_restored {
                self.reload_sound();
            }
        } else {
            if hold.discard() {
                self.report.settings_restored.clear();
                self.report.settings_put_back = Some("The device settings are as they were before.");
            } else {
                self.report.skip("The earlier device settings could not all be put back");
            }
            mute.pause(&self.dev);
            if self.sound_replaced { self.reload_sound() } else { self.put_input_back() }
        }
        self.ctx.report(1.0, "Reading the device back...");
        let _ = self.ctx.a.with(|c| c.fetch_all());
        let _ = self.ctx.with_cs(|cs| cs.cs_fetch_all().is_ok());
        mute.release(&self.dev);
        let _ = self.ctx.with_cs(|cs| cs.cs_read_auto_status());
        if let Ok(muted) = self.dev.get_u8(&vc::ROUTE::USER_MUTE, 0) {
            self.ctx.a.with(|c| c.state.user_mute = muted != 0);
        }
        self.refusals.report("Reading the device back", &mut self.report);
    }

    /// The preset that was active, in place of a half-restored one or one
    /// without its wiring.
    fn reload_sound(&mut self) {
        if self.slot >= SLOT_COUNT as usize || !matches!(self.ctx.load(self.slot, false), Ok(None)) {
            self.report.skip("The preset that was active could not be loaded again");
            return;
        }
        self.put_input_back();
    }

    fn put_input_back(&mut self) {
        let Some(input) = self.input.filter(|i| self.ctx.read_input_source() != Some(*i)) else { return };
        if !matches!(self.ctx.a.with(|c| c.set_input_source_and_wait(input)), Ok(PIN_CONFIG_SUCCESS)) {
            self.report.skip("The input could not be put back");
        }
    }
}

fn slot_label(slot: i64, name: &str) -> String {
    if name.is_empty() { format!("slot {}", slot + 1) } else { format!("\"{name}\" (slot {})", slot + 1) }
}

/// The write's own status, else what the read-back says of it: (as written,
/// the interface's last status).
fn applied_status(st: u8, now: Option<(bool, u8)>) -> u8 {
    match now {
        Some((false, last)) if st == PIN_CONFIG_SUCCESS && last != PIN_CONFIG_SUCCESS => last,
        _ => st,
    }
}
