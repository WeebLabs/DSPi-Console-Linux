//! C ABI for device backup and restore (`.dspibackup`, see `backup`).
//!
//! A backup or restore runs on a core thread; the UI starts it, polls
//! `dspi_backup_progress_json` (fraction and status line) while
//! `dspi_backup_running` is true, may `dspi_backup_cancel` it, and reads the
//! outcome with `dspi_backup_result_json` once it has stopped. The run takes
//! the core lock one step at a time, so other calls keep working; the UI
//! should still hold its own device edits back until it ends (the Windows
//! Console's device flow gate).
//!
//! Call `dspi_backup_shutdown` before `dspi_core_free`: it cancels a run and
//! waits for its thread, which holds the core pointer.
//!
//! JSON strings come back through the caller's buffer: the return value is
//! the size needed including the NUL (call again with a bigger buffer when
//! it is larger than `buf_len`), 0 when there is nothing to return.

use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde_json::{json, Value};

use crate::backup::document::{self, BackupDocument};
use crate::backup::{self, firmware_text, Cancel, CaptureInput, CoreAccess, Progress, RestoreOptions};
use crate::{c_str, copy_out, with_core, DspiCore, FfiCore};

/// `dspi_backup_start_restore` options: what to restore.
pub const DSPI_BACKUP_RESTORE_PRESETS: u32 = 1;
/// Remove presets the backup does not have (only with PRESETS).
pub const DSPI_BACKUP_RESTORE_REMOVE_PRESETS: u32 = 2;
/// Pins, clocks, inputs and outputs, limiters, decode.
pub const DSPI_BACKUP_RESTORE_HARDWARE_IO: u32 = 4;
/// Board name, input source names, output latency.
pub const DSPI_BACKUP_RESTORE_DEVICE_SETTINGS: u32 = 8;
pub const DSPI_BACKUP_RESTORE_CONTROL_SURFACES: u32 = 16;
/// UART and I2C control interfaces.
pub const DSPI_BACKUP_RESTORE_CONTROL_INTERFACES: u32 = 32;
pub const DSPI_BACKUP_RESTORE_WIRELESS: u32 = 64;
pub const DSPI_BACKUP_RESTORE_ALL: u32 = 127;

struct FfiAccess(usize);

impl CoreAccess for FfiAccess {
    fn with<R>(&self, f: impl FnOnce(&mut DspiCore) -> R) -> R {
        with_core(self.0 as *mut FfiCore, f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Backup,
    Restore,
}

struct Job {
    kind: Kind,
    cancel: Cancel,
    progress: Progress,
    done: AtomicBool,
    result: Mutex<Option<Value>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// The latest run per core.
static JOBS: Mutex<Vec<(usize, Arc<Job>)>> = Mutex::new(Vec::new());

fn job(core: *const FfiCore) -> Option<Arc<Job>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == core as usize).map(|(_, j)| Arc::clone(j))
}

fn write_json(v: Option<Value>, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let Some(v) = v else { return 0 };
    let s = v.to_string();
    copy_out(&s, out_buf, buf_len);
    (s.len() + 1) as u32
}

/// A panic's message, as far as it has one.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "an internal error".into())
}

/// The result of a run that panicked: nothing is known about the device. The
/// UI words it as Windows words an exception (`"crashed": true`).
fn crashed(kind: Kind, message: &str) -> Value {
    match kind {
        Kind::Backup => json!({
            "kind": "backup", "ok": false, "crashed": true, "message": message,
            "lockRefused": false, "cancelled": false, "document": null,
        }),
        Kind::Restore => json!({
            "kind": "restore", "crashed": true, "message": message, "completed": false, "cancelled": false,
            "lockRefused": false, "wroteAnything": true, "abortReason": null,
            "presetsRestored": [], "presetsRemoved": [], "presetSkips": [], "skipped": [], "failed": [], "notes": [],
            "hasProblems": true,
        }),
    }
}

/// Start `run` for `core` unless a run is going; false if one is.
fn start(core: *mut FfiCore, kind: Kind, run: impl FnOnce(&FfiAccess, &Job) -> Value + Send + 'static) -> bool {
    if core.is_null() {
        return false;
    }
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if jobs.iter().any(|(k, j)| *k == core as usize && !j.done.load(Ordering::SeqCst)) {
        return false;
    }
    // A finished run's thread has ended; join it before it is dropped.
    if let Some(i) = jobs.iter().position(|(k, _)| *k == core as usize) {
        let (_, old) = jobs.remove(i);
        let handle = old.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
    let job = Arc::new(Job {
        kind,
        cancel: Cancel::default(),
        progress: Progress::default(),
        done: AtomicBool::new(false),
        result: Mutex::new(None),
        thread: Mutex::new(None),
    });
    job.progress.report(0.0, "Starting\u{2026}");
    let worker = Arc::clone(&job);
    let access = FfiAccess(core as usize);
    let handle = std::thread::Builder::new()
        .name(match kind {
            Kind::Backup => "dspi-backup".into(),
            Kind::Restore => "dspi-restore".into(),
        })
        .spawn(move || {
            // A panic in a step must still end the run with a result (the UI
            // waits for one), and must not leave the core's lock poisoned
            // for the UI's next call (`lock_core` takes it back).
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&access, &worker)))
                .unwrap_or_else(|payload| crashed(kind, &panic_text(payload.as_ref())));
            *worker.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
            worker.done.store(true, Ordering::SeqCst);
        });
    match handle {
        Ok(h) => {
            *job.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
            jobs.push((core as usize, job));
            true
        }
        Err(_) => false,
    }
}

/// Back up the connected device in the background. `app_version` goes in the
/// file; `links` is the input pair link mask (bit p: pair p linked) the
/// preset documents carry. False if a run is going or no core.
///
/// The result (`dspi_backup_result_json`) is
/// `{"kind":"backup","ok":true,"document":"<file text>","presetCount":n,"unsavedChanges":bool,"warnings":[..]}`
/// or, when it did not finish, `{"kind":"backup","ok":false,"message":"..",
/// "lockRefused":bool,"cancelled":bool,"lastRefusal":"..","retryHint":"..","document":"<file text>"|null}`
/// (`document` set when the backup is complete but the device could not be
/// put back as it was: it can still be saved).
#[no_mangle]
pub extern "C" fn dspi_backup_start_capture(core: *mut FfiCore, app_version: *const c_char, links: u8) -> bool {
    let input = CaptureInput { app_version: c_str(app_version).unwrap_or(env!("CARGO_PKG_VERSION")).to_string(), links };
    start(core, Kind::Backup, move |a, job| match backup::capture(a, &input, &job.cancel, &job.progress) {
        Ok(doc) => backup_ok(&doc),
        Err(e) => json!({
            "kind": "backup",
            "ok": false,
            "message": e.message,
            "lockRefused": e.lock_refused,
            "cancelled": e.cancelled,
            "lastRefusal": crate::link::client::lock::refusal_message(),
            "retryHint": crate::backup::devio_retry_hint(),
            "document": e.document.as_ref().map(document::serialize),
            "presetCount": e.document.as_ref().map(|d| d.presets.as_ref().map_or(0, Vec::len)),
            "unsavedChanges": e.document.as_ref().map(|d| d.live.is_some()),
            "warnings": e.document.as_ref().and_then(|d| d.meta.warnings.clone()),
        }),
    })
}

fn backup_ok(doc: &BackupDocument) -> Value {
    json!({
        "kind": "backup",
        "ok": true,
        "document": document::serialize(doc),
        "presetCount": doc.presets.as_ref().map_or(0, Vec::len),
        "unsavedChanges": doc.live.is_some(),
        "warnings": doc.meta.warnings.clone().unwrap_or_default(),
    })
}

/// Restore a backup file's text to the connected device in the background,
/// with `DSPI_BACKUP_RESTORE_*` options. False if a run is going, no core,
/// or the text is not a backup (`dspi_backup_inspect_json` says why).
///
/// The result is `{"kind":"restore","lockRefused","completed","cancelled",
/// "abortReason","wroteAnything","presetsRestored":[..],"presetsRemoved":[..],
/// "presetSkips":[..],"skipped":[..],"failed":[..],"notes":[..],"hasProblems",
/// "lastRefusal","retryHint"}`.
#[no_mangle]
pub extern "C" fn dspi_backup_start_restore(core: *mut FfiCore, json: *const c_char, options: u32) -> bool {
    let Some(text) = c_str(json) else { return false };
    let Ok(doc) = document::deserialize(text) else { return false };
    let options = RestoreOptions {
        presets: options & DSPI_BACKUP_RESTORE_PRESETS != 0,
        remove_presets_not_in_backup: options & DSPI_BACKUP_RESTORE_REMOVE_PRESETS != 0,
        hardware_io: options & DSPI_BACKUP_RESTORE_HARDWARE_IO != 0,
        device_settings: options & DSPI_BACKUP_RESTORE_DEVICE_SETTINGS != 0,
        control_surfaces: options & DSPI_BACKUP_RESTORE_CONTROL_SURFACES != 0,
        control_interfaces: options & DSPI_BACKUP_RESTORE_CONTROL_INTERFACES != 0,
        wireless: options & DSPI_BACKUP_RESTORE_WIRELESS != 0,
    };
    start(core, Kind::Restore, move |a, job| {
        let report = backup::restore(a, &doc, options, &job.cancel, &job.progress);
        let mut v = report.to_json();
        if let Value::Object(m) = &mut v {
            m.insert("kind".into(), json!("restore"));
            m.insert("lastRefusal".into(), json!(crate::link::client::lock::refusal_message()));
            m.insert("retryHint".into(), json!(crate::backup::devio_retry_hint()));
        }
        v
    })
}

/// Ask a running backup or restore to stop at its next step. A backup still
/// puts the device back as it was; a restore finishes the step it is on.
#[no_mangle]
pub extern "C" fn dspi_backup_cancel(core: *mut FfiCore) {
    if let Some(j) = job(core) {
        j.cancel.cancel();
    }
}

/// A backup or restore is running.
#[no_mangle]
pub extern "C" fn dspi_backup_running(core: *mut FfiCore) -> bool {
    job(core).is_some_and(|j| !j.done.load(Ordering::SeqCst))
}

/// `{"running":bool,"kind":"backup"|"restore","fraction":0..1,"status":"..","cancelling":bool}`;
/// 0 when nothing has run.
#[no_mangle]
pub extern "C" fn dspi_backup_progress_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = job(core).map(|j| {
        let (fraction, status) = j.progress.get();
        json!({
            "running": !j.done.load(Ordering::SeqCst),
            "kind": if j.kind == Kind::Backup { "backup" } else { "restore" },
            "fraction": fraction,
            "status": status,
            "cancelling": j.cancel.is_cancelled(),
        })
    });
    write_json(v, out_buf, buf_len)
}

/// The finished run's outcome (see the start functions); 0 while it runs or
/// when nothing has run.
#[no_mangle]
pub extern "C" fn dspi_backup_result_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = job(core).filter(|j| j.done.load(Ordering::SeqCst)).and_then(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).clone());
    write_json(v, out_buf, buf_len)
}

/// Cancel a run and wait for its thread. Call before `dspi_core_free`.
#[no_mangle]
pub extern "C" fn dspi_backup_shutdown(core: *mut FfiCore) {
    let j = {
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        match jobs.iter().position(|(k, _)| *k == core as usize) {
            Some(i) => Some(jobs.remove(i).1),
            None => None,
        }
    };
    if let Some(j) = j {
        j.cancel.cancel();
        let handle = j.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

/// What a backup file holds, for the restore options dialog. `json` is the
/// file's text; `core` (may be null) is the device it would go to.
///
/// `{"ok":false,"message":".."}` when it is not a backup this build reads,
/// else `{"ok":true,"meta":{savedUtc,appVersion,firmwareVersion,platform,
/// serial,deviceName,wireFormatVersion},"serialTail":"..","presetCount":n|null,
/// "available":{"presets","removePresets","hardwareIo","deviceSettings",
/// "controlSurfaces","controlInterfaces","wireless"},"deviceFirmware":"..",
/// "devicePlatform":"..","firmwareNewer":bool,"platformDiffers":bool}`.
#[no_mangle]
pub extern "C" fn dspi_backup_inspect_json(core: *mut FfiCore, json: *const c_char, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let text = c_str(json).unwrap_or("");
    let device = if core.is_null() {
        None
    } else {
        with_core(core, |c| {
            c.device_manager.device().map(|_| (firmware_text(&c.state), c.state.platform_name().to_string()))
        })
    };
    write_json(Some(inspect(text, device)), out_buf, buf_len)
}

/// `dspi_backup_inspect_json` without the C strings.
pub fn inspect(text: &str, device: Option<(Option<String>, String)>) -> Value {
    let doc = match document::deserialize(text) {
        Ok(d) => d,
        Err(message) => return json!({ "ok": false, "message": message }),
    };
    let m = &doc.meta;
    let any_preset_doc = doc.presets.iter().flatten().any(|p| p.document.is_some());
    let serial_tail = m.serial.as_deref().map(|s| {
        let chars: Vec<char> = s.chars().collect();
        chars[chars.len().saturating_sub(8)..].iter().collect::<String>()
    });
    let (device_fw, device_platform) = device.clone().unwrap_or((None, String::new()));
    let firmware_newer = match (m.firmware_version.as_deref().and_then(parse_firmware), device_fw.as_deref().and_then(parse_firmware)) {
        (Some(b), Some(d)) => b > d,
        _ => false,
    };
    let platform_differs = device.is_some()
        && m.platform.as_deref().is_some_and(|p| !p.is_empty() && !device_platform.is_empty() && p != device_platform);
    json!({
        "ok": true,
        "meta": {
            "savedUtc": m.saved_utc,
            "appVersion": m.app_version,
            "firmwareVersion": m.firmware_version,
            "platform": m.platform,
            "serial": m.serial,
            "deviceName": m.device_name,
            "wireFormatVersion": m.wire_format_version,
        },
        "serialTail": serial_tail,
        // Presets that carry a document (Windows counts those for the label)
        "presetCount": doc.presets.as_ref().map(|p| p.iter().filter(|x| x.document.is_some()).count()),
        "available": {
            "presets": doc.presets.is_some() || doc.directory.is_some() || doc.live.is_some(),
            "removePresets": doc.presets.is_some(),
            "hardwareIo": doc.live.is_some() || any_preset_doc,
            "deviceSettings": doc.device_settings.is_some(),
            "controlSurfaces": doc.control_surfaces.is_some(),
            "controlInterfaces": doc.control_interfaces.is_some(),
            "wireless": doc.wireless.is_some(),
        },
        "deviceFirmware": device_fw,
        "devicePlatform": device_platform,
        "firmwareNewer": firmware_newer,
        "platformDiffers": platform_differs,
    })
}

/// "1.1.7", "1.1.7 beta 3", "1.1.7-beta3", "1.1.6 early beta" as a sortable
/// key: a release sorts above its betas, an early beta below numbered ones.
pub fn parse_firmware(s: &str) -> Option<(u32, u32, u32, i64)> {
    let s = s.trim();
    let (version, rest) = match s.find(|c: char| c == ' ' || c == '-') {
        Some(i) => (&s[..i], s[i..].trim_start_matches(['-', ' ']).trim()),
        None => (s, ""),
    };
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0));
    let beta = if rest.is_empty() {
        i64::MAX
    } else if rest.starts_with("early") {
        -1
    } else {
        rest.trim_start_matches("beta").trim().parse::<i64>().ok()?
    };
    Some((major, minor, patch, beta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::fake::{self, Fake};
    use std::ffi::CString;
    use std::time::{Duration, Instant};

    /// One call into a buffer with room to spare: the progress of a running
    /// job changes between calls (its status text grows and shrinks), so a
    /// size asked for first may no longer fit by the second call.
    fn read(f: impl Fn(*mut c_char, u32) -> u32) -> Option<Value> {
        let room = (f(std::ptr::null_mut(), 0) as usize).max(1) * 2 + 4096;
        let mut buf = vec![0u8; room];
        let need = f(buf.as_mut_ptr() as *mut c_char, room as u32);
        if need == 0 {
            return None;
        }
        assert!(need as usize <= room, "{need} bytes do not fit in {room}");
        let text = std::ffi::CStr::from_bytes_until_nul(&buf).unwrap().to_str().unwrap();
        Some(serde_json::from_str(text).unwrap())
    }

    fn wait_done(core: *mut FfiCore) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        while dspi_backup_running(core) {
            assert!(Instant::now() < deadline, "the run did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
        read(|b, n| dspi_backup_result_json(core, b, n)).expect("a result")
    }

    /// Through the C ABI: a backup, then its file restored, one at a time.
    #[test]
    fn a_backup_and_a_restore_run_in_the_background() {
        let (_f, c) = Fake::new(fake::three_presets());
        let core = Box::into_raw(Box::new(FfiCore { inner: c }));
        assert!(read(|b, n| dspi_backup_result_json(core, b, n)).is_none());

        let version = CString::new("1.2.3").unwrap();
        assert!(dspi_backup_start_capture(core, version.as_ptr(), 0));
        assert!(!dspi_backup_start_capture(core, version.as_ptr(), 0), "one run at a time");
        let progress = read(|b, n| dspi_backup_progress_json(core, b, n)).unwrap();
        assert_eq!(progress["kind"], "backup");
        let result = wait_done(core);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["presetCount"], 3);
        assert_eq!(result["unsavedChanges"], false);
        let file = result["document"].as_str().unwrap().to_string();
        assert!(file.contains("\"appVersion\": \"1.2.3\""));

        let text = CString::new(file.clone()).unwrap();
        let inspected = read(|b, n| dspi_backup_inspect_json(core, text.as_ptr(), b, n)).unwrap();
        assert_eq!(inspected["ok"], true);
        assert_eq!(inspected["presetCount"], 3);
        assert_eq!(inspected["available"]["controlSurfaces"], false);
        assert_eq!(inspected["firmwareNewer"], false);

        let junk = CString::new("{}").unwrap();
        assert!(!dspi_backup_start_restore(core, junk.as_ptr(), DSPI_BACKUP_RESTORE_ALL));
        assert!(dspi_backup_start_restore(core, text.as_ptr(), DSPI_BACKUP_RESTORE_ALL));
        let report = wait_done(core);
        assert_eq!(report["kind"], "restore");
        assert_eq!(report["completed"], true, "{report}");
        assert_eq!(report["presetsRestored"].as_array().unwrap().len(), 3);
        let progress = read(|b, n| dspi_backup_progress_json(core, b, n)).unwrap();
        assert_eq!((progress["running"].as_bool(), progress["fraction"].as_f64()), (Some(false), Some(1.0)));

        dspi_backup_shutdown(core);
        assert!(read(|b, n| dspi_backup_result_json(core, b, n)).is_none());
        crate::dspi_core_free(core);
    }

    /// Shutdown cancels a run and waits for it, so the core can be freed.
    #[test]
    fn shutdown_stops_a_running_backup() {
        let (f, c) = Fake::new(fake::three_presets());
        let core = Box::into_raw(Box::new(FfiCore { inner: c }));
        let version = CString::new("1").unwrap();
        assert!(dspi_backup_start_capture(core, version.as_ptr(), 0));
        dspi_backup_shutdown(core);
        assert!(!dspi_backup_running(core));
        // Put back as it was, whatever step the cancel caught.
        assert_eq!(f.fw.lock().unwrap().last_active, 2);
        crate::dspi_core_free(core);
    }

    /// A step that panics while it holds the core's lock ends the run with
    /// a result, and the core stays usable through the C ABI afterwards.
    #[test]
    fn a_panic_in_a_step_ends_the_run_and_leaves_the_core_usable() {
        let (_f, c) = Fake::new(fake::three_presets());
        let core = Box::into_raw(Box::new(FfiCore { inner: c }));
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        assert!(start(core, Kind::Restore, |a, _job| a.with(|_c| -> Value { panic!("step blew up") })));
        let result = wait_done(core);
        std::panic::set_hook(prev);
        assert_eq!(result["kind"], "restore");
        assert_eq!(result["crashed"], true);
        assert_eq!(result["message"], "step blew up");
        // The lock was poisoned by the panic; the next call takes it back.
        assert!(crate::with_core(core, |c| c.device_manager.device().is_some()));
        assert!(dspi_backup_start_capture(core, CString::new("1").unwrap().as_ptr(), 0));
        assert_eq!(wait_done(core)["ok"], true);
        dspi_backup_shutdown(core);
        crate::dspi_core_free(core);
    }

    #[test]
    fn firmware_versions_sort_as_releases() {
        assert!(parse_firmware("1.1.7").unwrap() > parse_firmware("1.1.7 beta 3").unwrap());
        assert!(parse_firmware("1.1.7-beta3").unwrap() == parse_firmware("1.1.7 beta 3").unwrap());
        assert!(parse_firmware("1.1.6 early beta").unwrap() < parse_firmware("1.1.6 beta 1").unwrap());
        assert!(parse_firmware("1.1.8 beta 1").unwrap() > parse_firmware("1.1.7").unwrap());
        assert_eq!(parse_firmware("nonsense"), None);
    }

    #[test]
    fn inspect_reports_sections_and_provenance() {
        let text = r#"{"schemaVersion":1,"meta":{"firmwareVersion":"1.1.8","platform":"RP2040","serial":"E66164084319A82B"},
                      "presets":[],"controlSurfaces":{"capsVersion":24}}"#;
        let v = inspect(text, Some((Some("1.1.7 beta 3".into()), "RP2350".into())));
        assert_eq!(v["ok"], true);
        assert_eq!(v["presetCount"], 0);
        assert_eq!(v["serialTail"], "4319A82B");
        assert_eq!(v["available"]["presets"], true);
        assert_eq!(v["available"]["hardwareIo"], false);
        assert_eq!(v["available"]["controlSurfaces"], true);
        assert_eq!(v["available"]["wireless"], false);
        assert_eq!(v["firmwareNewer"], true);
        assert_eq!(v["platformDiffers"], true);
        let bad = inspect("{\"schemaVersion\":1}", None);
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["message"], "Not a valid device backup: no device settings found.");
    }
}
