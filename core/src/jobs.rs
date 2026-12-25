//! Operations that keep the device busy for a while (preset saves and loads,
//! imports, pin moves, undo), run off the GUI thread as macOS runs them on its
//! command queue.
//!
//! A job works on a copy of the core with the same board: `dspi_job_start`
//! takes the copy and `dspi_job_finish` puts its result back, both on the GUI
//! thread; `dspi_job_run` does the device I/O on a worker without the core's
//! lock. So the GUI's getters and the meters never wait on it, and the state
//! the GUI reads through `dspi_get_state` changes only between its own events.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::connect::UsbOpen;
use crate::cs::config::ControlsConfig;
use crate::cs::CsIo;
use crate::history::{Entry, HISTORY_CONTROLS, HISTORY_DEVICE, HISTORY_WIRING};
use crate::protocol::{encode_bulk, FLASH_ERR_WRITE, PRESET_OK};
use crate::state::DspState;
use crate::DspiCore;

/// How often a job whose device was edited meanwhile reads the state again
/// before its last reading stands.
const MAX_REREADS: u32 = 3;

pub(crate) enum Op {
    /// Open a USB board and read everything.
    Connect(UsbOpen),
    Fetch,
    Reload { may_rebaseline: bool },
    /// After a refusal: what the device holds may differ from what is shown.
    Resync,
    SavePreset(u8),
    LoadPreset(u8),
    DeletePreset(u8),
    CopyPreset(u8, u8),
    UndoPreset(u8, u8),
    LoadParams,
    ResetSound,
    PresetRecall(u8),
    ImportConfig(String, u32),
    ImportFilters(String, Vec<usize>),
    MoveOutputPins(Vec<(usize, u8)>, bool),
    Undo(Entry),
}

impl Op {
    /// From the JSON `{op, ...}` of `dspi_job_start`; the ops that need the
    /// core's own records are made there.
    fn parse(v: &Value) -> Option<Op> {
        let byte = |k: &str| v.get(k).and_then(Value::as_u64).and_then(|n| u8::try_from(n).ok());
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(match v.get("op")?.as_str()? {
            "fetch" => Op::Fetch,
            "resync" => Op::Resync,
            "savePreset" => Op::SavePreset(byte("slot")?),
            "loadPreset" => Op::LoadPreset(byte("slot")?),
            "deletePreset" => Op::DeletePreset(byte("slot")?),
            "copyPreset" => Op::CopyPreset(byte("slot")?, byte("to")?),
            "undoPreset" => Op::UndoPreset(byte("kind")?, byte("slot")?),
            "loadParams" => Op::LoadParams,
            "resetSound" => Op::ResetSound,
            "presetRecall" => Op::PresetRecall(byte("recall")?),
            "importConfig" => Op::ImportConfig(text("text")?, v.get("options")?.as_u64()? as u32),
            "importFilters" => Op::ImportFilters(
                text("text")?, v.get("wires")?.as_array()?.iter().filter_map(Value::as_u64).map(|w| w as usize).collect()),
            // 255 leaves a slot alone
            "moveOutputPins" => Op::MoveOutputPins(
                v.get("pins")?.as_array()?.iter().enumerate()
                    .filter_map(|(i, p)| p.as_u64().filter(|&p| p < 0xFF).map(|p| (i, p as u8))).collect(),
                v.get("resetRight").and_then(Value::as_bool).unwrap_or(false)),
            _ => return None,
        })
    }

    /// Puts another board's state in place of this one's: nothing of the live
    /// state is worth keeping.
    fn replaces_everything(&self) -> bool {
        matches!(self, Op::Fetch | Op::Connect(_))
    }
}

pub(crate) struct Job {
    op: Op,
    core: DspiCore,
    /// The live state the copy was taken from.
    before: DspState,
    generation: u64,
    epoch: u64,
    rereads: u32,
    done: bool,
    out: Value,
}

/// Live edits of `$live` to fields the job left as they were in `$before`.
macro_rules! keep_live {
    ($mine:expr, $before:expr, $live:expr; $($f:ident),+ $(,)?) => {
        $(if $mine.$f == $before.$f { $mine.$f = $live.$f; })+
    };
}

impl DspiCore {
    /// A copy on the same board for work without the core's lock.
    fn detached(&self) -> Option<DspiCore> {
        let mut c = DspiCore::new();
        c.device_manager = self.device_manager.shared()?;
        c.state = self.state.clone();
        c.cs = self.cs.clone();
        c.pin_map = self.pin_map.clone();
        c.baseline = self.baseline.clone();
        c.saving = self.saving;
        c.baseline_stale = self.baseline_stale;
        c.automatic_groups = self.automatic_groups.clone();
        c.own_load_refreshed = self.own_load_refreshed;
        c.state_epoch = self.state_epoch;
        Some(c)
    }

    pub(crate) fn job(&mut self, op: Op) -> Option<Job> {
        let generation = self.device_manager.transport()?.generation();
        let core = self.detached()?;
        Some(Job { op, before: self.state.clone(), generation, epoch: self.state_epoch, core, rereads: 0, done: false, out: Value::Null })
    }

    /// The UI is to be on the USB board `serial`: its last connection and
    /// that board's state end here.
    pub(crate) fn connect_job(&mut self, serial: &str) -> Option<Job> {
        if self.device_manager.resume_usb(serial) {
            self.forget_device();
            return self.job(Op::Fetch);
        }
        let open = self.device_manager.begin_open(serial, true);
        self.forget_device();
        let mut core = DspiCore::new();
        core.device_manager = self.device_manager.beside();
        core.state_epoch = self.state_epoch;
        Some(Job {
            op: Op::Connect(open), before: DspState::default(), generation: 0, epoch: self.state_epoch, core, rereads: 0,
            done: false, out: Value::Null,
        })
    }

    /// Put the board a `connect` job opened into the slot. False when the UI
    /// is not on it: it did not open or left again (as the result says), or
    /// another one was picked meanwhile (`gone`).
    fn finish_connect(&mut self, job: &mut Job) -> bool {
        let Op::Connect(open) = &mut job.op else { return true };
        let current = open.current();
        let opened = self.device_manager.finish_open(open);
        if !current || self.state_epoch != job.epoch {
            // Picked over by a remote board, it may be in use for sharing
            job.out = json!({ "ok": false, "gone": true, "open": opened });
            return false;
        }
        if !opened {
            job.out["ok"] = json!(false);
            job.out["open"] = json!(false);
            return false;
        }
        job.generation = self.device_manager.transport().map_or(0, |t| t.generation());
        true
    }

    /// Take over what `job` made of the device. False when the live state was
    /// edited meanwhile: run it again (it only reads the device afresh) and
    /// finish again. `gone` in the result when another board is open now.
    pub(crate) fn finish_job(&mut self, job: &mut Job) -> bool {
        if !self.finish_connect(job) {
            return true;
        }
        let undo = matches!(job.op, Op::Undo(_));
        let here = self.device_manager.transport().map(|t| t.generation()) == Some(job.generation) && self.state_epoch == job.epoch;
        if !here {
            if undo {
                self.history_end();
            }
            // The same board over another link (Wi-Fi to Bluetooth) keeps its
            // state: what the operation did there is read again
            let relinked = self.state_epoch == job.epoch && self.dev().is_ok();
            job.out[if relinked { "relinked" } else { "gone" }] = json!(true);
            return true;
        }
        if !job.op.replaces_everything() {
            let (mine, before, live) = (&mut job.core.state, &job.before, &self.state);
            keep_live!(mine, before, live;
                startup_volume_mode, startup_volume_db, output_slot_count_live, outputs_on_live, bitstream, bluetooth_enabled,
                wireless_sources, input_sources_valid, input_sources_selectable, subharm_solo, uart, i2c, ctrl_status, core1_mode,
                device_name, source_names, latency, latency_option_count, latency_options, preset_names, preset_startup_mode,
                preset_default_slot);
            // An edit in the device's own image: which side of the operation it
            // landed on only the device knows
            if job.rereads < MAX_REREADS && encode_bulk(&self.state) != encode_bulk(&job.before) {
                job.before = self.state.clone();
                job.rereads += 1;
                return false;
            }
        }
        let mut c = std::mem::take(&mut job.core);
        self.state = std::mem::take(&mut c.state);
        self.saving = c.saving;
        self.baseline = c.baseline.take();
        self.baseline_stale = c.baseline_stale;
        self.automatic_groups = std::mem::take(&mut c.automatic_groups);
        self.own_load_refreshed = c.own_load_refreshed;
        self.link_hold.clear();
        if undo {
            if let Op::Undo(Entry::Controls(_)) = job.op {
                c.cs.learn = self.cs.learn;
                self.cs = std::mem::take(&mut c.cs);
            }
            self.history_end();
        }
        true
    }
}

impl Job {
    /// A `fetch` read the board that is still open.
    pub(crate) fn ok(&self) -> bool {
        self.out["ok"] == true && self.out.get("gone").or(self.out.get("relinked")).is_none()
    }

    #[cfg(test)]
    pub(crate) fn out(&self) -> &Value {
        &self.out
    }

    /// The device I/O, on a worker. A second call reads the state again.
    pub(crate) fn run(&mut self) {
        let c = &mut self.core;
        if self.done {
            let _ = c.refresh_params();
            return;
        }
        self.done = true;
        let status = |s: u8| json!({ "status": s });
        self.out = match &mut self.op {
            Op::Connect(open) => {
                let openings = Arc::clone(&open.openings);
                let _turn = openings.turn();
                if !open.open() {
                    json!({ "ok": false, "open": false, "left": !open.shut })
                } else {
                    let t = open.opened.as_ref().map(|o| o.transport());
                    c.device_manager.work_on(t.clone());
                    let ok = c.fetch_all().is_ok();
                    c.device_manager.work_on(None);
                    // Another one was picked, which may be this board again:
                    // it is let go of before the next opening's turn
                    if !open.current() {
                        open.opened = None;
                    }
                    json!({ "ok": ok, "open": true, "left": !t.is_some_and(|t| t.is_connected()) })
                }
            }
            Op::Fetch => json!({ "ok": c.fetch_all().is_ok() }),
            Op::Resync => {
                let ok = c.refresh_params().is_ok();
                if ok {
                    let _ = c.fetch_source_names();
                    let _ = c.fetch_device_name();
                }
                json!({ "ok": ok })
            }
            Op::Reload { may_rebaseline } => json!({ "ok": c.reload(*may_rebaseline).is_some() }),
            Op::SavePreset(slot) => {
                let s = c.save_preset(*slot).unwrap_or(0xFF);
                if s == PRESET_OK && *slot == self.before.active_preset_slot {
                    c.capture_baseline();
                }
                status(s)
            }
            Op::LoadPreset(slot) => status(c.load_preset(*slot).unwrap_or(0xFF)),
            Op::DeletePreset(slot) => status(c.delete_preset(*slot).unwrap_or(0xFF)),
            Op::CopyPreset(from, to) => status(c.copy_preset(*from, *to).unwrap_or(0xFF)),
            Op::UndoPreset(kind, slot) => status(c.undo_preset(*kind, *slot)),
            Op::LoadParams => status(c.load_params().unwrap_or(FLASH_ERR_WRITE)),
            Op::ResetSound => status(c.reset_sound().unwrap_or(FLASH_ERR_WRITE)),
            Op::PresetRecall(recall) => json!({ "ok": c.set_preset_recall(*recall).is_ok() }),
            Op::ImportConfig(text, options) => c.import_config_json(text, *options),
            Op::ImportFilters(text, wires) => c.import_filters_json(text, wires),
            Op::MoveOutputPins(pins, reset_right) => {
                let wiring = |s: &DspState| (s.output_pins, s.output_pins_r, s.output_types);
                let (problems, notes) = c.move_output_pins(pins, *reset_right);
                json!({ "problems": problems, "notes": notes, "moved": wiring(&c.state) != wiring(&self.before) })
            }
            Op::Undo(entry) => {
                let (kind, problems) = match entry {
                    Entry::Wiring(io, decode) => (HISTORY_WIRING, c.restore_wiring((**io).clone(), *decode)),
                    Entry::Device(old) => (HISTORY_DEVICE, c.restore_device_settings(old)),
                    Entry::Controls(old) => (HISTORY_CONTROLS, c.restore_controls(old)),
                };
                json!({ "kind": kind, "problems": problems })
            }
        };
    }
}

impl DspiCore {
    fn restore_controls(&mut self, old: &ControlsConfig) -> Vec<String> {
        let Ok(dev) = self.dev() else { return vec!["The device did not answer".into()] };
        let live = ControlsConfig::from_state(&self.cs).unwrap_or_default();
        CsIo { dev: &dev, cs: &mut self.cs }.write_controls(old, &live, || true).into_iter().map(|r| r.text).collect()
    }

    pub(crate) fn import_config_json(&mut self, text: &str, options: u32) -> Value {
        match crate::presetfile::parse(text) {
            Err(e) => json!({ "ok": false, "error": e }),
            Ok(v) => match self.import_preset(&v, options) {
                Ok(r) if r.locked_out => json!({ "ok": false, "lockedOut": true,
                    "error": format!("The configuration was not applied: {}.", crate::link::client::lock::refusal_message()) }),
                Ok(r) => json!({ "ok": true, "lines": r.lines, "clean": r.clean }),
                Err(e) => json!({ "ok": false, "error": format!("The device could not be written: {e}.") }),
            },
        }
    }

    pub(crate) fn import_filters_json(&mut self, text: &str, wires: &[usize]) -> Value {
        match self.import_filters(text, wires) {
            Ok(lines) => json!({ "ok": true, "lines": lines }),
            Err(e) => json!({ "ok": false, "error": format!("The device could not be written: {e}.") }),
        }
    }

    /// How far the running job is, 0..1 (only an import says).
    pub(crate) fn report_progress(&self, fraction: f32) {
        if let Some(p) = &self.progress {
            p.store(fraction.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }
}

/// A job behind the C ABI. One thread at a time works on it; the progress may
/// be read meanwhile.
pub struct FfiJob {
    job: Mutex<Job>,
    progress: Arc<AtomicU32>,
}

mod ffi {
    use super::*;
    use crate::{c_str, copy_text, with_core, FfiCore};
    use std::os::raw::c_char;

    /// A notification that needs everything read again asks for a `reload` job
    /// (`NOTIFY_RELOAD`) instead of reading it there and then.
    #[no_mangle]
    pub extern "C" fn dspi_reload_by_job(core: *mut FfiCore) {
        with_core(core, |c| c.reload_by_job = true);
    }

    /// Prepare the operation `op` (JSON `{op, ...}`) for the open board, or
    /// `{op: "connect", serial}` for one to open: the last board's connection
    /// and state end at once, and `ok` and `open` in the result say how far the
    /// new one came (`left`: it is not plugged in any more). Null when
    /// no board is open, there is nothing to undo, or the text is not an
    /// operation. On the GUI thread; then `dspi_job_run` on a worker, and
    /// `dspi_job_finish` on the GUI thread again. One job at a time.
    #[no_mangle]
    pub extern "C" fn dspi_job_start(core: *mut FfiCore, op: *const c_char) -> *mut FfiJob {
        let Ok(v) = serde_json::from_str::<Value>(c_str(op).unwrap_or("")) else { return std::ptr::null_mut() };
        let kind = v.get("op").and_then(Value::as_str).unwrap_or("");
        let job = with_core(core, |c| {
            if kind == "connect" {
                return c.connect_job(v.get("serial")?.as_str()?);
            }
            let op = match kind {
                "undo" => Op::Undo(c.history_begin()?),
                "reload" => Op::Reload { may_rebaseline: std::mem::take(&mut c.reload_rebaselines) },
                _ => Op::parse(&v)?,
            };
            let undo = matches!(op, Op::Undo(_));
            let job = c.job(op);
            if job.is_none() && undo {
                c.history_end();
            }
            job
        });
        let Some(mut job) = job else { return std::ptr::null_mut() };
        let progress = Arc::new(AtomicU32::new(0));
        job.core.progress = Some(Arc::clone(&progress));
        Box::into_raw(Box::new(FfiJob { job: Mutex::new(job), progress }))
    }

    /// The device I/O. Takes the core's lock nowhere: any thread.
    #[no_mangle]
    pub extern "C" fn dspi_job_run(job: *const FfiJob) {
        let Some(job) = (unsafe { job.as_ref() }) else { return };
        job.job.lock().unwrap_or_else(|e| e.into_inner()).run();
    }

    /// 0..1, while an import runs.
    #[no_mangle]
    pub extern "C" fn dspi_job_progress(job: *const FfiJob) -> f32 {
        (unsafe { job.as_ref() }).map_or(0.0, |j| f32::from_bits(j.progress.load(Ordering::Relaxed)))
    }

    /// Put the result back into the core. 1 when done, 0 when the state was
    /// edited meanwhile: `dspi_job_run` once more, then this again.
    #[no_mangle]
    pub extern "C" fn dspi_job_finish(core: *mut FfiCore, job: *const FfiJob) -> u32 {
        let Some(job) = (unsafe { job.as_ref() }) else { return 1 };
        let mut j = job.job.lock().unwrap_or_else(|e| e.into_inner());
        with_core(core, |c| c.finish_job(&mut j)) as u32
    }

    /// The outcome as JSON: `gone` when another board is open now, `relinked` when
    /// this one is on another link and a `reload` job is due. Returns the length
    /// needed.
    #[no_mangle]
    pub extern "C" fn dspi_job_result(job: *const FfiJob, buf: *mut c_char, len: u32) -> u32 {
        let text = (unsafe { job.as_ref() }).map_or(String::new(), |j| j.job.lock().unwrap_or_else(|e| e.into_inner()).out.to_string());
        copy_text(&text, buf, len)
    }

    /// Not while it runs.
    #[no_mangle]
    pub extern "C" fn dspi_job_free(job: *mut FfiJob) {
        if !job.is_null() {
            drop(unsafe { Box::from_raw(job) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::tests::Board;
    use crate::protocol::decode_bulk;
    use crate::transport::mock::MockTransport;

    fn core() -> (DspiCore, Arc<Mutex<Board>>, Arc<MockTransport>) {
        let (board, t) = Board::transport();
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        decode_bulk(&t.bulk.lock().unwrap(), &mut c.state).unwrap();
        c.state.active_preset_slot = 1;
        (c, board, t)
    }

    /// The bulk image with output 0 at `db`.
    fn image_with_gain(c: &DspiCore, db: f32) -> Vec<u8> {
        let mut s = c.state.clone();
        s.output_gain_db[0] = db;
        encode_bulk(&s)
    }

    /// The state the GUI reads does not move until the job is finished, and
    /// then holds what the preset brought.
    #[test]
    fn a_load_shows_only_when_finished() {
        let (mut c, _b, t) = core();
        *t.bulk.lock().unwrap() = image_with_gain(&c, -7.0);
        let mut j = c.job(Op::LoadPreset(4)).unwrap();
        j.run();
        assert_eq!((c.state.active_preset_slot, c.state.output_gain_db[0]), (1, 0.0));
        assert!(c.finish_job(&mut j));
        assert_eq!(j.out, json!({ "status": 0 }));
        assert_eq!((c.state.active_preset_slot, c.state.output_gain_db[0]), (4, -7.0));
        assert!(c.own_load_refreshed.is_some() && c.baseline.is_some());
    }

    /// An edit while the job ran is read back from the device, not lost.
    #[test]
    fn an_edit_meanwhile_is_read_again() {
        let (mut c, _b, t) = core();
        let mut j = c.job(Op::LoadPreset(4)).unwrap();
        j.run();
        c.state.output_gain_db[0] = -3.0;
        c.state.device_name[0] = b'x';
        *t.bulk.lock().unwrap() = image_with_gain(&c, -3.0);
        assert!(!c.finish_job(&mut j), "asks for another reading");
        let sets = t.requests().iter().filter(|r| r.dir == crate::transport::Dir::Set).count();
        j.run();
        assert_eq!(t.requests().iter().filter(|r| r.dir == crate::transport::Dir::Set).count(), sets, "the load runs once");
        assert!(c.finish_job(&mut j));
        assert_eq!((c.state.active_preset_slot, c.state.output_gain_db[0], c.state.device_name[0]), (4, -3.0, b'x'));
    }

    /// The last reading stands when the user keeps editing.
    #[test]
    fn rereads_end() {
        let (mut c, _b, _t) = core();
        let mut j = c.job(Op::LoadPreset(4)).unwrap();
        let mut runs = 0;
        loop {
            j.run();
            runs += 1;
            c.state.output_gain_db[0] -= 1.0;
            if c.finish_job(&mut j) {
                break;
            }
        }
        assert_eq!(runs, MAX_REREADS + 1);
    }

    /// Another board, or another route to it, takes nothing from the last one.
    #[test]
    fn a_result_for_another_board_is_dropped() {
        for reconnect in [true, false] {
            let (mut c, _b, _t) = core();
            c.history_record(HISTORY_WIRING);
            let mut j = c.job(Op::LoadPreset(4)).unwrap();
            j.run();
            if reconnect {
                c.device_manager.attach_for_test(Board::transport().1);
            } else {
                c.state_epoch += 1;
            }
            assert!(c.finish_job(&mut j));
            assert_eq!(j.out[if reconnect { "relinked" } else { "gone" }], true);
            assert_eq!(c.state.active_preset_slot, 1);
        }
    }

    /// An undo ends its hold on the history whatever became of it.
    #[test]
    fn an_undo_for_another_board_lets_go_of_the_history() {
        let (mut c, _b, _t) = core();
        c.history_record(HISTORY_WIRING);
        c.state.mck_multiplier ^= 1;
        let entry = c.history_begin().unwrap();
        let mut j = c.job(Op::Undo(entry)).unwrap();
        j.run();
        c.device_manager.attach_for_test(Board::transport().1);
        assert!(c.finish_job(&mut j));
        c.history_record(HISTORY_DEVICE);
        assert_eq!(c.history_last(), Some(HISTORY_DEVICE));
    }

    /// The notification asks for the job instead of reading, once the GUI
    /// said it runs jobs.
    #[test]
    fn a_lost_notification_asks_for_a_job() {
        let (mut c, _b, t) = core();
        c.state.compat = crate::state::COMPAT_OK;
        c.reload_by_job = true;
        for seq in [1u8, 5] {
            c.device_manager.notify_hub().deliver_for_test(&[0x02, 0x7F, 0, seq]);
        }
        let r = c.process_notifications();
        assert_eq!(r.flags, crate::notify::NOTIFY_RELOAD);
        assert!(t.requests().is_empty() && c.reload_rebaselines);
        let mut j = c.job(Op::Reload { may_rebaseline: true }).unwrap();
        j.run();
        assert!(c.finish_job(&mut j) && j.out["ok"] == true);
        assert!(c.baseline.is_some());
    }

    /// After a refusal the device's own value comes back, and the preset is
    /// not taken as saved.
    #[test]
    fn a_resync_brings_the_devices_state_back_without_a_new_baseline() {
        let (mut c, _b, _t) = core();
        let held = c.state.output_gain_db;
        c.state.output_gain_db[0] = -33.0;
        c.baseline = None;
        let mut j = c.job(Op::parse(&json!({ "op": "resync" })).unwrap()).unwrap();
        j.run();
        assert!(c.finish_job(&mut j) && j.out["ok"] == true);
        assert_eq!(c.state.output_gain_db, held);
        assert!(c.baseline.is_none());
    }

    #[test]
    fn operations_are_read_from_json() {
        let op = |v: Value| Op::parse(&v);
        assert!(matches!(op(json!({ "op": "copyPreset", "slot": 1, "to": 5 })), Some(Op::CopyPreset(1, 5))));
        assert!(matches!(op(json!({ "op": "moveOutputPins", "pins": [255, 7, 6], "resetRight": true })),
                         Some(Op::MoveOutputPins(p, true)) if p == [(1, 7), (2, 6)]));
        assert!(matches!(op(json!({ "op": "importFilters", "text": "x", "wires": [0, 9] })),
                         Some(Op::ImportFilters(t, w)) if t == "x" && w == [0, 9]));
        for bad in [json!({ "op": "savePreset" }), json!({ "op": "savePreset", "slot": 256 }), json!({ "op": "nothing" }), json!([])] {
            assert!(op(bad.clone()).is_none(), "{bad}");
        }
    }
}
