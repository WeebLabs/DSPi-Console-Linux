//! Opening a USB board without the core's lock. Finding it, claiming it and
//! probing what it speaks takes tens of milliseconds, and up to 1.5 s while it
//! boots; the UI thread's getters would wait on the lock for all of it.
//!
//! `DeviceManager::begin_open` (under the lock) empties the slot,
//! `UsbOpen::open` (any thread, no lock) opens the board, and
//! `DeviceManager::finish_open` (under the lock again) puts it in the slot,
//! unless something else was asked for meanwhile.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use log::warn;

use crate::notify::NotifyHub;
use crate::protocol::{LEGACY_VENDOR_ID, VENDOR_INTERFACE};
use crate::transport::{NotificationSink, Transport};
use crate::usb::UsbTransport;
use crate::{with_core, DspiCore, FfiCore};

/// How long the interface may still be held by the connection just closed (a
/// request of its own in flight ends first).
const CLAIM_WAIT: Duration = Duration::from_secs(1);

/// Stands in for USB in the tests: the board `serial`, or none.
#[cfg(test)]
pub(crate) type TestOpener = Arc<dyn Fn(&str) -> Option<Arc<dyn Transport>> + Send + Sync>;

/// The openings of one core, of which only the newest counts.
#[derive(Default)]
pub(crate) struct Openings {
    newest: AtomicU64,
    /// The transport being probed or read, so that an opening nobody wants
    /// any more ends at its next request.
    in_flight: Mutex<Weak<UsbTransport>>,
    /// Held for a whole opening: the next one starts when this one has let go
    /// of its board, which may be the same.
    turn: Mutex<()>,
    /// Connections given up on the UI thread, which must not wait for their
    /// notification readers.
    retired: Mutex<Vec<Arc<UsbTransport>>>,
    /// Held while they close.
    closing: Mutex<()>,
    #[cfg(test)]
    pub(crate) opener: Mutex<Option<TestOpener>>,
}

impl Openings {
    /// Whatever is being opened is no longer wanted.
    pub(crate) fn cancel(&self) -> u64 {
        let in_flight = self.in_flight.lock().unwrap();
        let n = self.newest.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(t) = in_flight.upgrade() {
            t.abandon();
        }
        n
    }

    /// Close `t` on another thread.
    pub(crate) fn retire(self: &Arc<Self>, t: Arc<UsbTransport>) {
        t.abandon();
        self.retired.lock().unwrap().push(t);
        let me = Arc::clone(self);
        if thread::Builder::new().name("dspi-close".into()).spawn(move || me.close_retired()).is_err() {
            self.close_retired();
        }
    }

    /// Returns once every retired connection is closed.
    fn close_retired(&self) {
        let _closing = self.closing.lock().unwrap();
        let retired = std::mem::take(&mut *self.retired.lock().unwrap());
        for t in retired {
            t.close();
        }
    }

    pub(crate) fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `t` is what opening `n` is working on; false when `n` was cancelled.
    fn working_on(&self, n: u64, t: &Arc<UsbTransport>) -> bool {
        let mut in_flight = self.in_flight.lock().unwrap();
        *in_flight = Arc::downgrade(t);
        self.newest.load(Ordering::SeqCst) == n
    }
}

pub(crate) enum Opened {
    Usb(Arc<UsbTransport>, u16),
    #[cfg(test)]
    Test(Arc<dyn Transport>),
}

impl Opened {
    pub(crate) fn transport(&self) -> Arc<dyn Transport> {
        match self {
            Opened::Usb(t, _) => Arc::clone(t) as Arc<dyn Transport>,
            #[cfg(test)]
            Opened::Test(t) => Arc::clone(t),
        }
    }
}

/// One opening of a USB board.
pub(crate) struct UsbOpen {
    pub(crate) serial: String,
    /// The UI is to be on it, not only this console's hub.
    pub(crate) local: bool,
    number: u64,
    pub(crate) openings: Arc<Openings>,
    sink: Arc<NotifyHub>,
    pub(crate) opened: Option<Opened>,
    /// A DSPi was there that would not open, so its serial is not known.
    pub(crate) shut: bool,
}

impl UsbOpen {
    pub(crate) fn new(serial: &str, local: bool, openings: &Arc<Openings>, sink: Arc<NotifyHub>) -> Self {
        UsbOpen { serial: serial.to_owned(), local, number: openings.cancel(), openings: Arc::clone(openings), sink, opened: None, shut: false }
    }

    /// Nothing else was asked for since.
    pub(crate) fn current(&self) -> bool {
        self.openings.newest.load(Ordering::SeqCst) == self.number
    }

    /// Find, claim and probe the board. The caller holds the turn.
    pub(crate) fn open(&mut self) -> bool {
        self.openings.close_retired();
        if !self.current() {
            return false;
        }
        #[cfg(test)]
        if let Some(opener) = self.openings.opener.lock().unwrap().clone() {
            self.opened = opener(&self.serial).map(Opened::Test);
            return self.opened.is_some();
        }
        self.opened = self.find();
        self.opened.is_some()
    }

    fn find(&mut self) -> Option<Opened> {
        for device in rusb::DeviceList::new().ok()?.iter() {
            let Ok(desc) = device.device_descriptor() else { continue };
            if !crate::device::is_dspi(desc.vendor_id(), desc.product_id()) {
                continue;
            }
            let Ok(handle) = device.open() else {
                self.shut = true;
                continue;
            };
            if handle.read_serial_number_string_ascii(&desc).ok().as_deref() != Some(self.serial.as_str()) {
                continue;
            }
            let until = Instant::now() + CLAIM_WAIT;
            while let Err(e) = handle.claim_interface(VENDOR_INTERFACE) {
                if e != rusb::Error::Busy || Instant::now() >= until || !self.current() {
                    warn!("Could not claim the interface of {}: {e}", self.serial);
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let sink = Arc::clone(&self.sink) as Arc<dyn NotificationSink>;
            let legacy_vid = desc.vendor_id() == LEGACY_VENDOR_ID;
            let t = UsbTransport::open(handle, legacy_vid, sink, self.local, |t| {
                if !self.openings.working_on(self.number, t) {
                    t.abandon();
                }
            });
            return Some(Opened::Usb(t, desc.vendor_id()));
        }
        None
    }
}

/// Open the board on a thread of the core's own, for an opening the UI does
/// not follow (one shared only, or the board in use going on over USB).
/// `after` gets the core, locked, and whether the board is in the slot; it is
/// not called when something else was asked for meanwhile.
pub(crate) fn open_on_thread(core: *mut FfiCore, mut open: UsbOpen, after: impl FnOnce(&mut DspiCore, bool) + Send + 'static) {
    let key = core as usize;
    let thread = thread::Builder::new().name("dspi-open".into()).spawn(move || {
        let core = key as *mut FfiCore;
        let openings = Arc::clone(&open.openings);
        let turn = openings.turn();
        open.open();
        // Never held while waiting for the core
        drop(turn);
        let current = with_core(core, |c| {
            let current = open.current();
            if current {
                let ok = c.device_manager.finish_open(&mut open);
                after(c, ok);
            }
            current
        });
        drop(open);
        if current {
            crate::link::ffi::dspi_link_usb_changed(core);
        }
    });
    if let Ok(t) = thread {
        // `dspi_core_free` waits for them
        with_core(core, |c| {
            c.openers.retain(|t| !t.is_finished());
            c.openers.push(t);
        });
    }
}

mod ffi {
    use super::*;
    use std::os::raw::c_char;

    /// The USB board the core wants the UI on (picked in the DSPi Link list):
    /// start a `connect` job for it. Returns the length needed; 1 for none.
    #[no_mangle]
    pub extern "C" fn dspi_wanted_device(core: *mut FfiCore, buf: *mut c_char, len: u32) -> u32 {
        let serial = with_core(core, |c| c.device_manager.wanted().unwrap_or_default().to_owned());
        crate::copy_text(&serial, buf, len)
    }

    /// The app is quitting: a board being opened is let go of, so its job ends
    /// soon. One already open stays.
    #[no_mangle]
    pub extern "C" fn dspi_cancel_connect(core: *mut FfiCore) {
        with_core(core, |c| c.device_manager.cancel_open());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HISTORY_DEVICE;
    use crate::jobs::Job;
    use crate::preset::tests::Board;
    use crate::state::{COMPAT_FIRMWARE_TOO_OLD, COMPAT_OK};
    use crate::transport::mock::MockTransport;
    use crate::transport::ProtocolState;
    use crate::types::PlatformInfo;

    /// Every board opened is one of these.
    fn core_with(boards: &[(&'static str, Arc<MockTransport>)]) -> DspiCore {
        let c = DspiCore::new();
        let boards = boards.to_vec();
        c.device_manager.set_opener(Arc::new(move |serial| {
            boards.iter().find(|(s, _)| *s == serial).map(|(_, t)| Arc::clone(t) as Arc<dyn Transport>)
        }));
        c
    }

    /// The platform reply a paged board needs before anything else is read.
    fn board() -> Arc<MockTransport> {
        let (_b, t) = Board::transport();
        let inner = std::mem::replace(&mut *t.answer.lock().unwrap(), Box::new(|_| Ok(vec![])));
        let inner = Mutex::new(inner);
        *t.answer.lock().unwrap() = Box::new(move |r| {
            if r.id() == crate::registry::vc::SYS::PLATFORM.id {
                return Ok(vec![1, 1, 0x17, 8, 1, 7, 4]);
            }
            (inner.lock().unwrap())(r)
        });
        t
    }

    fn connect(c: &mut DspiCore, serial: &str) -> Job {
        let mut j = c.connect_job(serial).unwrap();
        j.run();
        assert!(c.finish_job(&mut j));
        j
    }

    #[test]
    fn a_connect_empties_the_state_at_once_and_fills_it_when_finished() {
        let (a, b) = (board(), board());
        let mut c = core_with(&[("A", a.clone()), ("B", b.clone())]);
        let j = connect(&mut c, "A");
        assert!(j.ok(), "{}", j.out());
        assert_eq!((c.state.compat, c.device_manager.usb_serial_for_test()), (COMPAT_OK, Some("A")));
        c.history_record(HISTORY_DEVICE);
        c.state.output_gain_db[0] = -9.0;
        let (asked_a, epoch) = (a.requests().len(), c.state_epoch);

        let mut j = c.connect_job("B").unwrap();
        // Nothing of A is left to show, and B is not there yet
        assert_eq!((c.state.compat, c.state.output_gain_db[0], c.state.fw_major), (0, 0.0, 0));
        assert!(!c.device_manager.is_connected() && c.state_epoch == epoch + 1);
        assert_eq!(c.device_manager.ui_usb_serial(), Some("B"));
        j.run();
        assert!(!c.device_manager.is_connected(), "only on the UI thread");
        assert!(c.finish_job(&mut j) && j.ok());
        assert_eq!((c.state.compat, c.state.fw_major), (COMPAT_OK, 1));
        assert_eq!(c.device_manager.transport().unwrap().generation(), b.generation);
        assert_eq!(a.requests().len(), asked_a, "A is asked nothing more");
    }

    #[test]
    fn a_legacy_board_opens_and_is_asked_nothing() {
        let t = board();
        *t.state.lock().unwrap() = ProtocolState::Legacy(PlatformInfo { platform_id: 1, fw_major: 1, fw_minor: 1, fw_patch: 6, ..Default::default() });
        let mut c = core_with(&[("A", t.clone())]);
        let j = connect(&mut c, "A");
        assert!(j.ok() && j.out()["open"] == true);
        assert_eq!((c.state.compat, c.state.fw_patch), (COMPAT_FIRMWARE_TOO_OLD, 6));
        assert!(c.device_manager.is_connected() && c.device_manager.device().is_none());
        assert!(t.requests().is_empty());
    }

    #[test]
    fn a_board_that_leaves_half_way_is_not_open() {
        let t = board();
        let weak = Arc::downgrade(&t);
        let first = std::mem::replace(&mut *t.answer.lock().unwrap(), Box::new(|_| Ok(vec![])));
        let (first, asked) = (Mutex::new(first), AtomicU64::new(0));
        *t.answer.lock().unwrap() = Box::new(move |r| {
            if asked.fetch_add(1, Ordering::SeqCst) == 5 {
                weak.upgrade().unwrap().connected.store(false, Ordering::SeqCst);
            }
            (first.lock().unwrap())(r)
        });
        let mut c = core_with(&[("A", t)]);
        let started = Instant::now();
        let j = connect(&mut c, "A");
        assert!(!j.ok());
        assert_eq!((&j.out()["open"], &j.out()["left"]), (&false.into(), &true.into()));
        assert!(!c.device_manager.is_connected() && c.state.fw_major == 0, "nor half its state");
        assert!(started.elapsed() < Duration::from_millis(500), "no retries on a board that is gone");
        // One that is not there at all
        let j = connect(&mut c, "Z");
        assert!(!j.ok() && j.out()["open"] == false && j.out()["left"] == true);
        assert_eq!(c.device_manager.ui_usb_serial(), None);
    }

    #[test]
    fn only_the_newest_pick_counts() {
        let (a, b) = (board(), board());
        let mut c = core_with(&[("A", a.clone()), ("B", b.clone())]);
        // B picked while A opens
        let mut first = c.connect_job("A").unwrap();
        first.run();
        let mut second = c.connect_job("B").unwrap();
        assert!(c.finish_job(&mut first) && first.out()["gone"] == true);
        assert!(!c.device_manager.is_connected());
        second.run();
        assert!(c.finish_job(&mut second) && second.ok());
        assert_eq!(c.device_manager.usb_serial_for_test(), Some("B"));
        // The app quits, or the poll sees it unplugged
        let mut j = c.connect_job("A").unwrap();
        c.device_manager.cancel_open();
        let asked = a.requests().len();
        j.run();
        assert!(c.finish_job(&mut j) && j.out()["gone"] == true);
        assert_eq!(a.requests().len(), asked, "not even opened");
    }

    /// A board on a hub picked while a USB board opens: the UI is on the
    /// remote one, and the USB board is open for sharing.
    #[test]
    fn a_remote_pick_leaves_the_board_for_sharing() {
        let (a, r) = (board(), board());
        let mut c = core_with(&[("A", a)]);
        let mut j = c.connect_job("A").unwrap();
        j.run();
        c.device_manager.attach_remote(r, "R");
        crate::link::client_ffi::reset_state(&mut c);
        c.state.output_gain_db[0] = -2.0;
        assert!(c.finish_job(&mut j));
        assert_eq!((&j.out()["gone"], &j.out()["open"]), (&true.into(), &true.into()));
        assert_eq!(c.state.output_gain_db[0], -2.0);
        assert_eq!(c.device_manager.remote_serial(), Some("R"));
    }

    /// Picked in the DSPi Link list, on its own thread: the UI opens it.
    #[test]
    fn a_wanted_board_is_the_selected_one_until_it_is_opened() {
        let mut c = core_with(&[("A", board())]);
        c.device_manager.want_usb("A");
        assert_eq!((c.device_manager.wanted(), c.device_manager.ui_usb_serial()), (Some("A"), Some("A")));
        assert!(connect(&mut c, "A").ok());
        assert_eq!(c.device_manager.wanted(), None);
    }
}
