//! The DSPi Link device lock around long operations (spec 7.7, macOS
//! `withDeviceLock`, commit dbbab79): a flow that writes several commands
//! in a row holds the hub's lock so another console cannot interleave its
//! own writes. On a USB board, or a hub without the `lock` capability, the
//! lock is a no-op that always succeeds.
//!
//! The command layer is to wrap, as macOS does: config import, preset save
//! and copy, output-config and flash saves, IR learn, and (USB only)
//! firmware install. When the lock is refused, the flow touches nothing and
//! shows [`refusal_message`].
//!
//! The lock is released on the transport it was taken on, even if the core
//! has moved to another device meanwhile.

use std::sync::Arc;
use std::time::Duration;

use crate::transport::Transport;

/// A held lock; dropping it releases it (also on a panic or early return).
pub struct DeviceLockGuard {
    transport: Arc<dyn Transport>,
}

impl Drop for DeviceLockGuard {
    fn drop(&mut self) {
        self.transport.release_lock();
    }
}

/// Take the lock for `reason`, waiting up to `timeout` (hubs cap it at
/// 60 s). None when refused: another console holds it, this console only
/// views the device, or the device is not connected.
pub fn acquire(transport: &Arc<dyn Transport>, reason: &str, timeout: Duration) -> Option<DeviceLockGuard> {
    transport.acquire_lock(reason, timeout).then(|| DeviceLockGuard { transport: Arc::clone(transport) })
}

/// Run `body` holding the lock; None (and `body` not run) when refused.
pub fn with_device_lock<T>(transport: &Arc<dyn Transport>, reason: &str, timeout: Duration, body: impl FnOnce() -> T) -> Option<T> {
    let _guard = acquire(transport, reason, timeout)?;
    Some(body())
}

/// Why the last lock attempt was refused, worded for the flow's alert.
pub fn refusal_message() -> String {
    super::notices::shared().last_refusal()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{CmdRequest, ProtocolState, SessionId, TransportCaps, VcStatus};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[derive(Default)]
    struct Counting {
        grant: bool,
        acquired: AtomicU32,
        released: AtomicU32,
    }

    impl Transport for Counting {
        fn session(&self) -> SessionId {
            0
        }
        fn generation(&self) -> u64 {
            1
        }
        fn is_connected(&self) -> bool {
            true
        }
        fn exec(&self, _req: &CmdRequest) -> Result<Vec<u8>, VcStatus> {
            Ok(vec![])
        }
        fn read_bulk(&self, _len: usize) -> Result<Vec<u8>, VcStatus> {
            Ok(vec![])
        }
        fn write_bulk(&self, _blob: &[u8]) -> VcStatus {
            VcStatus::Ok
        }
        fn protocol(&self) -> ProtocolState {
            ProtocolState::Paged { major: 1, minor: 0 }
        }
        fn implements(&self, _cmd: &crate::registry::VendorCommand, _set: bool) -> Option<bool> {
            Some(true)
        }
        fn caps(&self) -> TransportCaps {
            TransportCaps::default()
        }
        fn acquire_lock(&self, _reason: &str, _timeout: Duration) -> bool {
            self.acquired.fetch_add(1, Ordering::SeqCst);
            self.grant
        }
        fn release_lock(&self) {
            self.released.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn the_lock_is_released_on_every_exit() {
        let t = Arc::new(Counting { grant: true, ..Default::default() });
        let dyn_t: Arc<dyn Transport> = t.clone();
        assert_eq!(with_device_lock(&dyn_t, "test", Duration::from_secs(5), || 7), Some(7));
        assert_eq!(t.released.load(Ordering::SeqCst), 1);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_device_lock(&dyn_t, "test", Duration::from_secs(5), || panic!("body failed"))
        }));
        assert!(r.is_err());
        assert_eq!(t.released.load(Ordering::SeqCst), 2, "released when the body fails");
    }

    #[test]
    fn a_refused_lock_runs_nothing_and_releases_nothing() {
        let t = Arc::new(Counting { grant: false, ..Default::default() });
        let dyn_t: Arc<dyn Transport> = t.clone();
        let mut ran = false;
        assert_eq!(with_device_lock(&dyn_t, "test", Duration::from_secs(5), || ran = true), None);
        assert!(!ran);
        assert_eq!(t.released.load(Ordering::SeqCst), 0);
    }
}
