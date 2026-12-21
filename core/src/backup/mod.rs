//! Device backup and restore (`.dspibackup`): a port of the Windows Console's
//! `DeviceBackupService` (v1.1.7-beta3), which is the reference (the macOS
//! Console has no backup).
//!
//! A backup reads everything a board stores: every stored preset (by loading
//! each in turn, then putting the board back as it was), the startup preset
//! and the persistence modes, the board and input names and the output
//! latency, the Control Surfaces tables, the control interfaces and the
//! readable radio settings. A restore writes them back in the order
//! `plan::build` gives, reporting what it could not do.
//!
//! The file is the Windows one, field for field (`document`), so a backup
//! made by either Console restores on the other.
//!
//! The work runs on a caller's thread and takes the core lock one step at a
//! time ([`CoreAccess`]), so the UI keeps running. The waits between steps
//! (preset load and save actions, directory and notification polls) run with
//! the lock released; a step that changes the core's state (a re-read of the
//! parameters, a document apply) holds it for its transfers, as the GUI's
//! own calls do. The GUI holds its reads and notifications back while a run
//! goes on (`DSPiBridge::deviceFlowRunning`). The C ABI is in `backup_ffi.rs`.

pub mod cs_plan;
pub mod cs_wire;
pub mod document;
pub mod plan;
pub mod radio_plan;

mod devio;
mod sections;
mod service;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tests_engine;
#[cfg(test)]
mod tests_sections;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::DspiCore;

pub use document::{BackupDocument, FILE_EXTENSION, SCHEMA_VERSION};
pub use plan::{RestoreOptions, RestoreReport};
pub use service::{capture, firmware_text, restore, CaptureError, CaptureInput};

/// `LinkLockNotice.RetryHint` ("" when this console may only view the device).
pub fn devio_retry_hint() -> &'static str {
    devio::retry_hint()
}

/// How the backup reaches the core: one closure at a time, each holding the
/// core's lock only while it runs.
pub trait CoreAccess: Sync {
    fn with<R>(&self, f: impl FnOnce(&mut DspiCore) -> R) -> R;
}

/// A core behind a mutex (tests, and anything else that owns one).
impl CoreAccess for Mutex<DspiCore> {
    fn with<R>(&self, f: impl FnOnce(&mut DspiCore) -> R) -> R {
        let mut guard = self.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

/// Where a running backup or restore is, for the progress dialog.
#[derive(Default)]
pub struct Progress {
    inner: Mutex<(f64, String)>,
}

impl Progress {
    pub fn report(&self, fraction: f64, status: impl Into<String>) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = (fraction.clamp(0.0, 1.0), status.into());
    }
    pub fn get(&self) -> (f64, String) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Set from any thread to stop a run at its next step.
#[derive(Default)]
pub struct Cancel(AtomicBool);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
