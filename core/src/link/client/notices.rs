//! Short notices the transports post for the status row: a command refused
//! because another console holds the device lock, a lock this console could
//! not get, and a status code this build does not know (macOS
//! `DeviceLockNotice`, `DeviceRefusal.notice`).

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Shared wording and limits for the device lock (macOS `DeviceLock`).
pub mod lock_text {
    pub const LOCKED: &str = "Another console is applying changes";
    /// A viewer session asked for the lock: the hub refuses it `denied`
    /// (spec 7.7), and nobody else is to blame.
    pub const DENIED: &str = "This console has view-only access to this device and cannot make changes";
    pub const NOT_CONNECTED: &str = "The device is not connected";
}

/// Hubs cap a lock at 60 s (spec 7.7).
pub const MAX_LOCK_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a lock notice stays up after the last refusal.
pub const LOCK_NOTICE_SECONDS: u64 = 4;
/// How long an unknown-status notice stays up.
pub const REFUSAL_NOTICE_SECONDS: u64 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub detail: Option<String>,
}

struct State {
    lock: Option<(Notice, Instant)>,
    refusal: Option<(Notice, Instant)>,
    /// How many unknown-status refusals there were: which one shows.
    refusals: u64,
    last_refusal: String,
}

pub struct LinkNotices {
    state: Mutex<State>,
    /// Called whenever a notice is posted; the service turns it into a UI
    /// event. Never called with the lock held.
    /// Read-locked for each call, so clearing it waits for one in progress.
    on_post: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for LinkNotices {
    fn default() -> Self {
        LinkNotices {
            state: Mutex::new(State { lock: None, refusal: None, refusals: 0, last_refusal: lock_text::LOCKED.into() }),
            on_post: RwLock::new(None),
        }
    }
}

impl LinkNotices {
    /// Set or clear the callback; clearing returns once no call to the old
    /// one is in progress.
    pub fn set_on_post(&self, f: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.on_post.write().unwrap_or_else(|e| e.into_inner()) = f;
    }

    fn posted(&self) {
        let f = self.on_post.read().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = f.as_ref() {
            f();
        }
    }

    /// Record why a lock attempt failed, or reset it at the start of one,
    /// without showing anything.
    pub fn note(&self, text: &str) {
        self.state.lock().unwrap().last_refusal = text.to_string();
    }

    /// Show `text` in the status row for a few seconds.
    pub fn post_lock(&self, text: &str) {
        {
            let mut s = self.state.lock().unwrap();
            s.last_refusal = text.to_string();
            s.lock = Some((Notice { text: text.into(), detail: None }, Instant::now()));
        }
        self.posted();
    }

    /// A status code this build does not name: a final refusal shown in hex
    /// (spec 8.1).
    pub fn post_unknown_status(&self, command: u16, w_value: u16, raw: u8) {
        let code = format!("0x{raw:02X}");
        let name = crate::registry::name_of(command);
        log::warn!("[LINK] {name} wValue {w_value} refused with unknown status {code}");
        {
            let mut s = self.state.lock().unwrap();
            s.refusals += 1;
            s.refusal = Some((
                Notice {
                    text: format!("Device refused a request: status {code}"),
                    detail: Some(format!("{name} (wValue {w_value}): status {code}, not known to this Console")),
                },
                Instant::now(),
            ));
        }
        self.posted();
    }

    /// Why the last lock or command was refused, for a flow's own alert.
    pub fn last_refusal(&self) -> String {
        self.state.lock().unwrap().last_refusal.clone()
    }

    /// The lock notice, while it is still up.
    pub fn lock_notice(&self) -> Option<Notice> {
        let s = self.state.lock().unwrap();
        s.lock.as_ref().filter(|(_, at)| at.elapsed() < Duration::from_secs(LOCK_NOTICE_SECONDS)).map(|(n, _)| n.clone())
    }

    /// Tells one refusal from the next with the same words.
    pub fn refusal_seq(&self) -> u64 {
        self.state.lock().unwrap().refusals
    }

    pub fn refusal_notice(&self) -> Option<Notice> {
        let s = self.state.lock().unwrap();
        s.refusal.as_ref().filter(|(_, at)| at.elapsed() < Duration::from_secs(REFUSAL_NOTICE_SECONDS)).map(|(n, _)| n.clone())
    }
}

/// The process's notices: the Console has one status row.
pub fn shared() -> Arc<LinkNotices> {
    static SHARED: std::sync::OnceLock<Arc<LinkNotices>> = std::sync::OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| Arc::new(LinkNotices::default())))
}

#[cfg(test)]
mod sink_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn the_same_refusal_again_is_another_one() {
        let n = LinkNotices::default();
        n.post_unknown_status(0x0230, 0, 0x7E);
        let (first, seq) = (n.refusal_notice(), n.refusal_seq());
        n.post_unknown_status(0x0230, 0, 0x7E);
        assert_eq!(n.refusal_notice(), first);
        assert_ne!(n.refusal_seq(), seq);
    }

    /// Clearing the callback waits for a call already running: the GUI frees
    /// what it points at right after (review m7).
    #[test]
    fn clearing_the_callback_waits_for_a_call_in_progress() {
        let n = Arc::new(LinkNotices::default());
        let done = Arc::new(AtomicBool::new(false));
        let d = Arc::clone(&done);
        n.set_on_post(Some(Arc::new(move || {
            std::thread::sleep(Duration::from_millis(200));
            d.store(true, Ordering::SeqCst);
        })));
        let n2 = Arc::clone(&n);
        let t = std::thread::spawn(move || n2.posted());
        std::thread::sleep(Duration::from_millis(50));
        n.set_on_post(None);
        assert!(done.load(Ordering::SeqCst), "returned while the callback ran");
        t.join().unwrap();
    }
}
