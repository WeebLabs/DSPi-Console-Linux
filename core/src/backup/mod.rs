//! Device backup and restore (`.dspibackup`), after the macOS Console's
//! `DeviceBackup*.swift`.
//!
//! A backup reads everything a board stores: every preset (by loading each in
//! turn, then the first one again) and the device's own settings. A restore
//! writes them back in the order `plan::steps` gives, and reports what it left
//! out. The file is the macOS one (`document`); files of the older format,
//! which the Windows Console writes too, are read (`old`).
//!
//! The work runs on a caller's thread and takes the core lock one step at a
//! time ([`CoreAccess`]), so the UI keeps running. The GUI holds its reads and
//! notifications back while a run goes on (`DSPiBridge::deviceFlowRunning`).
//! The C ABI is in `backup_ffi.rs`.

pub mod cs_plan;
pub mod document;
pub mod plan;

mod capture;
mod devio;
mod old;
mod restore;
mod wireless;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tests_engine;
#[cfg(test)]
mod tests_cs_plan;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::DspiCore;

pub use capture::{blocked_by, capture, controls_unreadable, CaptureError, Captured};
pub use document::BackupDocument;
pub use plan::{RestoreOptions, RestoreReport};
pub use restore::restore;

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
