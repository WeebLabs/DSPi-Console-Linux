//! Backing up a device (macOS `DeviceBackupCapture`, `DeviceStateCapture`).

use std::time::Duration;

use serde_json::{json, Value};

use crate::cs::CsState;
use crate::link::client::lock;
use crate::preset::{Listening, RuntimeMute};
use crate::presetfile;
use crate::protocol::*;
use crate::registry::vc;
use crate::saving::SaveHold;
use crate::types::*;
use crate::DspiCore;

use super::devio::{Ctx, Lease, Stop, R, SLOT_COUNT};
use super::document::*;
use super::wireless;
use super::{Cancel, CoreAccess, Progress};

const LOCK_REASON: &str = "Backing up the device";
const CHANGED: &str = "The device changed during the backup.";

/// A finished backup.
#[derive(Clone, Debug)]
pub struct Captured {
    pub document: BackupDocument,
    /// The device could not be put back quite as it was; the backup is whole.
    pub problem: Option<&'static str>,
}

/// Why there is no backup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureError {
    pub message: String,
    /// Another console holds the device; nothing was read.
    pub lock_refused: bool,
    pub cancelled: bool,
}

impl From<Stop> for CaptureError {
    fn from(s: Stop) -> Self {
        match s {
            Stop::Cancelled => CaptureError { message: "The backup was cancelled.".into(), cancelled: true, lock_refused: false },
            Stop::Io(m) => CaptureError { message: format!("The backup was not made. {m}"), ..Default::default() },
        }
    }
}

/// Why this device can't be backed up as it is now. Loading the other presets
/// would throw away an unsaved sound, and the file would hold temporary values
/// as if they were chosen.
pub fn blocked_by(c: &mut DspiCore) -> Option<&'static str> {
    // The device's own word, now: its last event may still be queued
    c.poll_save_state();
    let on_empty_slot = c.get_preset_directory()
        .is_ok_and(|d| d.occupied_mask != 0 && d.occupied_mask & 1u16.checked_shl(d.last_active as u32).unwrap_or(0) == 0);
    if c.sound_changed() || !c.automatic_changes_text().is_empty() || on_empty_slot {
        return Some("The current sound is not saved to a preset. Save or revert it first, then back up again.");
    }
    (!c.temporary_subject().is_empty()).then_some(
        "Some settings were changed by a control or an automation and last only until the device restarts. Choose Keep or \
         Discard for them at the foot of the Settings window, then back up again.",
    )
}

/// The firmware has controls of a layout this build cannot read, so a backup
/// would leave them out.
pub fn controls_unreadable(cs: &CsState) -> bool {
    !cs.supported && cs.caps_version > 0
}

/// Read the whole device into a backup. It ends on the preset it started on
/// whether or not that succeeds, and stores nothing meanwhile.
pub fn capture<A: CoreAccess>(a: &A, app_version: &str, cancel: &Cancel, progress: &Progress) -> Result<Captured, CaptureError> {
    let mut ctx = Ctx::new(a, cancel, progress);
    ctx.report(0.0, "Reading device settings...");
    let Some(transport) = a.with(|c| c.device_manager.transport()) else {
        return Err(Stop::Io("No device connected.".into()).into());
    };
    ctx.lease = Lease::acquire(transport, LOCK_REASON, ctx.timing.lock_renew_after);
    if ctx.lease.is_none() {
        return Err(CaptureError { message: format!("The backup was not made: {}.", lock::refusal_message()), lock_refused: true, cancelled: false });
    }
    // Edits still on their way must land on the sound they were made to
    ctx.quiesce(ctx.timing.write_settle.max(Duration::from_millis(700)), true)?;
    if let Some(why) = a.with(blocked_by) {
        return Err(Stop::Io(why.into()).into());
    }
    let dev = ctx.dev()?;
    // Loading presets moves the input and the volume, which are put back
    let hold = SaveHold::begin(&dev).map_err(Stop::Io)?;
    let result = read_device(&mut ctx, app_version);
    hold.save();
    let mut done = result?;
    done.document.presets.sort_by_key(|p| p.slot);
    ctx.report(1.0, "Backup complete");
    Ok(done)
}

fn read_device<A: CoreAccess>(ctx: &mut Ctx<A>, app_version: &str) -> Result<Captured, Stop> {
    let a = ctx.a;
    let dev = ctx.dev()?;
    let listening = Listening::read(&dev);
    let (mut doc, occupied) = read_settings(ctx, app_version)?;
    let active = doc.device.active_slot.unwrap_or(0) as usize;
    let names: Vec<String> = (0..SLOT_COUNT).map(|s| if occupied & 1 << s != 0 { ctx.preset_name(s) } else { String::new() }).collect();
    let entry = |slot: usize| BackupPreset {
        slot: slot as i64,
        name: names[slot].clone(),
        document: a.with(|c| live_document(c, &names[slot], app_version)),
    };
    // What is live is the active preset (`blocked_by`), so it needs no load
    if occupied & 1 << active != 0 {
        doc.presets.push(entry(active));
    }
    // The device's own wiring shows only while no preset replaces it
    let device_io = || a.with(|c| {
        (c.state.preset_recall & PRESET_RECALL_WIRING == 0).then(|| shared_wiring(&live_document(c, "", app_version)))
    });
    let mut io = device_io();

    let others: Vec<usize> = (0..SLOT_COUNT).filter(|s| *s != active && occupied & 1 << s != 0).collect();
    let mut reload = !others.is_empty();
    let mute = (reload || io.is_none()).then(|| RuntimeMute::engage(&dev));
    let mut walk = || -> R<()> {
        for (i, &slot) in others.iter().enumerate() {
            ctx.check()?;
            ctx.report((i + 1) as f64 / (others.len() + 1) as f64, format!("Reading preset {}...", slot + 1));
            if !ctx.same_device() {
                return Err(Stop::Io(CHANGED.into()));
            }
            ctx.keep_lock()?;
            if let Some(why) = ctx.load(slot, true)? {
                return Err(Stop::Io(format!("Preset slot {} could not be loaded ({why}).", slot + 1)));
            }
            doc.presets.push(entry(slot));
            io = io.take().or_else(device_io);
        }
        if io.is_none() {
            // Every preset has its own. The reload below undoes this
            reload = true;
            let recall = a.with(|c| c.state.preset_recall);
            if let Some(why) = ctx.set_recall(recall & !PRESET_RECALL_WIRING, true)? {
                return Err(Stop::Io(format!("The device's own wiring could not be read ({why}).")));
            }
            io = device_io();
        }
        Ok(())
    };
    let mut result = walk();

    let mut problem = None;
    if ctx.same_device() {
        if reload {
            ctx.report(1.0, "Reloading the original preset...");
            let _ = ctx.keep_lock();
            // Without presets there is none to go back to
            let back = if occupied == 0 { Ok(None) } else { ctx.load(active, false) };
            if !matches!(back, Ok(None)) && matches!(result, Ok(()) | Err(Stop::Cancelled)) {
                result = Err(Stop::Io(format!("The original preset slot {} could not be reloaded.", active + 1)));
            }
            if ctx.same_device() && !listening.put_back(&dev) {
                problem = Some("The input or volume could not be put back");
            }
            let _ = a.with(|c| c.refresh_params());
        }
        if let Some(mut m) = mute {
            m.release(&dev);
        }
    }
    result?;
    if let (Some(io), Some(config)) = (io, doc.device.output_config.as_mut()) {
        config.io = io;
    }
    Ok(Captured { document: doc, problem })
}

fn live_document(c: &DspiCore, name: &str, app_version: &str) -> Value {
    serde_json::from_str(&presetfile::export(&c.state, name, app_version)).unwrap_or(Value::Null)
}

pub fn name_text(raw: &[u8]) -> String {
    let n = decode_name(raw);
    let len = n.iter().position(|&b| b == 0).unwrap_or(n.len());
    String::from_utf8_lossy(&n[..len]).into_owned()
}

/// Everything outside the preset slots, read again so it is current, and the
/// mask of slots in use.
fn read_settings<A: CoreAccess>(ctx: &mut Ctx<A>, app_version: &str) -> R<(BackupDocument, u16)> {
    let a = ctx.a;
    let Some(dir) = ctx.directory() else {
        ctx.ensure_connected()?;
        return Err(Stop::Io("The device's preset list could not be read.".into()));
    };
    a.with(|c| {
        let _ = (c.fetch_device_name(), c.fetch_source_names(), c.fetch_output_latency(), c.fetch_dac_mute(), c.fetch_ctrl_ifaces());
    });
    // A record that could not be read would be missing from the file, and a
    // restore would clear it
    let mut complete = ctx.with_cs(|cs| cs.cs_fetch_all().is_ok() && cs.cs.unread == 0)?;
    if !complete {
        complete = ctx.with_cs(|cs| cs.cs_fetch_all().is_ok() && cs.cs.unread == 0)?;
    }
    ctx.ensure_connected()?;
    if !complete {
        return Err(Stop::Io("The control surfaces could not be read completely. Try again.".into()));
    }
    let sources = wireless::read(ctx);
    let vban_name = sources.as_ref().and_then(|s| wireless::read_vban_name(ctx, s));
    a.with(|c| {
        c.fetch_saving();
        c.refresh_params()
    })?;
    if !ctx.same_device() {
        return Err(Stop::Io(CHANGED.into()));
    }
    let bluetooth_named = ctx.implements(&vc::RADIO::BT_AUDIO_STATUS, true);
    let mut doc = a.with(|c| settings_document(c, app_version, bluetooth_named));
    doc.wireless = sources.and_then(|s| wireless::block(&s, vban_name));
    let d = &mut doc.device;
    (d.startup_mode, d.default_slot) = (Some(dir.startup_mode as i64), Some(dir.default_slot as i64));
    d.active_slot = Some(if (dir.last_active as usize) < SLOT_COUNT { dir.last_active as i64 } else { 0 });
    Ok((doc, dir.occupied_mask))
}

fn settings_document(c: &DspiCore, app_version: &str, bluetooth_named: bool) -> BackupDocument {
    let s = &c.state;
    let live = live_document(c, "", app_version);
    let name = s.device_name_supported.then(|| name_text(&s.device_name));
    let limiters: Vec<Value> = {
        let mut l: Vec<(i64, Value)> = list(&live, "channels").into_iter().flatten()
            .filter(|ch| flag(ch, "isOutput") == Some(true))
            .filter_map(|ch| Some((int(ch, "outputIndex").unwrap_or(0), object(ch, "limiter")?.clone())))
            .collect();
        l.sort_by_key(|(o, _)| *o);
        l.into_iter().map(|(_, v)| v).collect()
    };
    let serial = c.device_manager.remote_serial().or_else(|| c.device_manager.selected_serial());
    let saving = &c.saving;
    BackupDocument {
        schema: SCHEMA,
        meta: BackupMeta {
            saved_utc: presetfile::utc_now(),
            app_version: Some(app_version.to_string()),
            platform: Some(s.platform_name().to_string()).filter(|p| !p.is_empty()),
            firmware_version: live.get("meta").and_then(|m| text(m, "firmwareVersion")),
            wire_format_version: s.format_version as i64,
            serial: serial.filter(|s| !s.is_empty()).map(str::to_string),
            device_name: name.clone().filter(|n| !n.is_empty()),
        },
        device: DeviceBlock {
            name,
            input_source_names: s.source_names_supported.then(|| {
                s.source_names.iter().enumerate()
                    .filter(|(i, _)| *i <= INPUT_SOURCE_MAX as usize && (*i != INPUT_SOURCE_BLUETOOTH as usize || bluetooth_named))
                    .map(|(i, n)| (i as i64, name_text(n)))
                    .collect()
            }),
            master_volume_db: Some(s.master_volume_db),
            startup_volume: Some(StartupVolume { fixed: s.startup_volume_mode == 1, db: s.startup_volume_db }),
            save_policy: saving.supported.then(|| (saving.policy_mode == crate::saving::SAVE_POLICY_AT_SILENCE, saving.policy_seconds as i64)),
            lg_sound_sync: Some(s.lg_sound_sync_enabled),
            output_latency_id: (s.latency_supported && s.latency.requested_id != 0).then_some(s.latency.requested_id as i64),
            dac_mute: s.dac_mute_supported.then(|| json!({
                "enabled": s.dac_mute_enabled, "activeLow": s.dac_mute_active_low, "pin": s.dac_mute_pin,
                "holdMs": s.dac_mute_hold_ms, "releaseMs": s.dac_mute_release_ms,
            })),
            output_config: Some(OutputConfig {
                io: shared_wiring(&live),
                limiters: Some(limiters).filter(|l| !l.is_empty()),
                decode: object(&live, "decode").cloned(),
            }),
            ..Default::default()
        },
        control_surfaces: controls_block(&c.cs),
        control_interfaces: s.ctrl_iface_supported.then(|| ControlInterfacesBlock {
            uart: Some(hex(&s.uart.encode())),
            i2c: Some(hex(&s.i2c.encode())),
        }),
        ..Default::default()
    }
}

fn controls_block(cs: &CsState) -> Option<ControlSurfacesBlock> {
    // As Undo takes them, so both cover the same records
    let config = crate::cs::config::ControlsConfig::from_state(cs)?;
    Some(ControlSurfacesBlock {
        caps_version: cs.caps_version as i64,
        bindings: config.bindings.iter().map(|b| hex(&b.encode())).collect(),
        names: config.names,
        ir_commands: config.ir.iter().map(|c| hex(&c.encode())).collect(),
        groups: None,
        macros: config.macros.iter().map(|m| hex(&m.encode())).collect(),
        automations: config.triggers.iter().map(|t| hex(&t.encode())).collect(),
        automations_armed: config.armed,
        display_config: config.display.map(|d| hex(&d.encode())),
        display_pages: config.pages.iter().map(|p| hex(&p.encode())).collect(),
    })
}
