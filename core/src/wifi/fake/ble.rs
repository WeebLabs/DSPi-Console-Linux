//! The fake device's Bluetooth LE side: the firmware's own advertising, ATT
//! server and message layer (`bt_le.c`, `bt_gatt.c`), with this module as the
//! controller and the central's end of the air. A central (the mock BlueZ, or
//! a test) connects with [`FakeDevice::ble_connect`], writes ATT PDUs and gets
//! the device's PDUs one per pass of the device loop (one per
//! `Faults::ble_interval` when set, as a connection event would carry them).

use std::ffi::{c_char, c_void};
use std::sync::Arc;
use std::time::Duration;

use super::{FakeCw, FakeDevice, LoopState, Shared};

extern "C" {
    fn fake_ble_config(f: *mut FakeCw, on: bool, now: u32);
    fn fake_ble_service(f: *mut FakeCw, now: u32) -> bool;
    fn fake_ble_rename(f: *mut FakeCw);
    fn fake_ble_adv(f: *const FakeCw, adv: *mut u8, rsp: *mut u8) -> bool;
    fn fake_ble_connect(f: *mut FakeCw, mac: *const u8, now: u32) -> bool;
    fn fake_ble_down(f: *mut FakeCw);
    fn fake_ble_att(f: *mut FakeCw, d: *const u8, n: u16, now: u32);
    fn fake_ble_req(f: *mut FakeCw, n: *mut u16) -> *const u8;
    fn fake_ble_run(f: *mut FakeCw, ctx: *mut c_void, m: *const u8, n: u16, drop: bool);
    fn fake_ble_tx(f: *mut FakeCw, out: *mut u8, cap: u16) -> u16;
    fn fake_ble_connected(f: *const FakeCw) -> bool;
    fn fake_ble_stats(f: *const FakeCw, out: *mut u16);
}

/// Handles of the firmware's fixed database (`bt_gatt.h`).
pub mod handle {
    pub const COMMAND: u16 = 0x000C;
    pub const REPLY: u16 = 0x000E;
    pub const REPLY_CCCD: u16 = 0x000F;
}

/// What reaches the central.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BleEvent {
    Att(Vec<u8>),
    /// The link is down (either side, or the air).
    Down,
}

/// What a scanner hears.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Advert {
    /// 128-bit service UUIDs, as text.
    pub uuids: Vec<String>,
    pub name: Option<String>,
}

/// The central's ear, called on the device thread.
pub type CentralEnd = Box<dyn Fn(BleEvent) + Send>;

/// `BT_LE_N_*` by index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BleStats {
    pub conns: u16,
    pub disconnects: u16,
    pub msg_in: u16,
    pub msg_out: u16,
    pub frag_drop: u16,
    pub preempt: u16,
    pub notify_off: u16,
}

#[derive(Default)]
pub(super) struct BleState {
    central: Option<CentralEnd>,
    next_tx: Duration,
}

/// Length-type-value structures of one advertising packet (32 bytes, the
/// significant length first).
fn parse_ad(d: &[u8], into: &mut Advert) {
    let mut d = &d[1..1 + (d[0] as usize).min(31)];
    while d.len() >= 2 && d[0] > 0 && d.len() > d[0] as usize {
        let (kind, v) = (d[1], &d[2..1 + d[0] as usize]);
        match kind {
            0x06 | 0x07 => {
                for u in v.chunks_exact(16) {
                    let h: String = u.iter().rev().map(|b| format!("{b:02x}")).collect();
                    into.uuids.push(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]));
                }
            }
            0x08 | 0x09 => into.name = Some(String::from_utf8_lossy(v).into_owned()),
            _ => {}
        }
        d = &d[1 + d[0] as usize..];
    }
}

impl LoopState {
    fn ble_event(&mut self, e: BleEvent) {
        let gone = matches!(e, BleEvent::Down);
        if let Some(c) = &self.ble.central {
            c(e);
        }
        if gone {
            self.ble.central = None;
        }
    }

    /// `ctrl_radio_ble_step()`: a whole request, run once.
    fn ble_dispatch(&mut self) {
        let mut n = 0u16;
        let m = unsafe { fake_ble_req(self.wire, &mut n) };
        if m.is_null() {
            return;
        }
        let d = unsafe { std::slice::from_raw_parts(m, n as usize) }.to_vec();
        let lost = {
            let mut f = self.shared.faults.lock().unwrap();
            if f.drop_next_in > 0 {
                f.drop_next_in -= 1;
                true
            } else {
                f.silent
            }
        };
        if !lost {
            self.shared.received.lock().unwrap().push(d);
        }
        self.enter(|w, ctx| unsafe { fake_ble_run(w, ctx, m, n, lost) });
    }

    /// One pass: the host's own work, a waiting request, one packet out.
    pub(super) fn ble_step(&mut self) {
        let now = self.now_us();
        if self.enter(|w, _| unsafe { fake_ble_service(w, now) }) {
            self.ble_event(BleEvent::Down);
        }
        self.ble_dispatch();
    }

    pub(super) fn ble_tx(&mut self) {
        let now = self.clock.now();
        if self.ble.central.is_none() || now < self.ble.next_tx {
            return;
        }
        let mut out = [0u8; 256];
        let n = self.enter(|w, _| unsafe { fake_ble_tx(w, out.as_mut_ptr(), out.len() as u16) }) as usize;
        if n > 0 {
            self.ble.next_tx = now + self.shared.faults.lock().unwrap().ble_interval;
            self.ble_event(BleEvent::Att(out[..n].to_vec()));
        }
    }

    fn ble_drop(&mut self) {
        self.enter(|w, _| unsafe { fake_ble_down(w) });
        self.ble_event(BleEvent::Down);
    }
}

#[no_mangle]
unsafe extern "C" fn rs_cw_name(out: *mut c_char) {
    super::with_cur(|s| {
        let m = s.shared.model.lock().unwrap();
        let n = m.name.as_bytes();
        let n = &n[..n.len().min(31)];
        std::ptr::copy_nonoverlapping(n.as_ptr(), out as *mut u8, n.len());
        *out.add(n.len()) = 0;
    });
}

/// A way to reach the device from another thread (the mock BlueZ's) without
/// owning it.
#[derive(Clone)]
pub struct BleAir {
    jobs: std::sync::mpsc::Sender<super::LoopJob>,
    #[allow(dead_code)]
    shared: Arc<Shared>,
}

impl BleAir {
    fn on_loop<R: Send + 'static>(&self, f: impl FnOnce(&mut LoopState) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.jobs
            .send(Box::new(move |s: &mut LoopState| {
                let _ = tx.send(f(s));
            }))
            .ok()?;
        rx.recv().ok()
    }

    /// What it advertises, None while it does not (off, or connected).
    pub fn advert(&self) -> Option<Advert> {
        self.on_loop(|s| {
            s.ble_step();
            let (mut a, mut r) = ([0u8; 32], [0u8; 32]);
            let on = s.enter(|w, _| unsafe { fake_ble_adv(w, a.as_mut_ptr(), r.as_mut_ptr()) });
            on.then(|| {
                let mut ad = Advert::default();
                parse_ad(&a, &mut ad);
                parse_ad(&r, &mut ad);
                ad
            })
        })
        .flatten()
    }

    /// Connects as the one central; false when it is not advertising.
    pub fn connect(&self, events: CentralEnd) -> bool {
        self.on_loop(move |s| {
            s.ble_step();
            let now = s.now_us();
            let mac = [0x5A, 0, 0, 0, 0, 0x5A];
            let ok = s.enter(|w, _| unsafe { fake_ble_connect(w, mac.as_ptr(), now) });
            if ok {
                s.ble.central = Some(events);
                s.ble.next_tx = Duration::ZERO;
            }
            ok
        })
        .unwrap_or(false)
    }

    /// One ATT PDU from the central.
    pub fn att(&self, pdu: Vec<u8>) {
        let _ = self.jobs.send(Box::new(move |s: &mut LoopState| {
            let now = s.now_us();
            s.enter(|w, _| unsafe { fake_ble_att(w, pdu.as_ptr(), pdu.len() as u16, now) });
            s.ble_dispatch();
        }));
    }

    /// The link goes away (the central's Disconnect, or the air).
    pub fn drop_link(&self) {
        let _ = self.on_loop(|s| s.ble_drop());
    }
}

impl FakeDevice {
    /// BLE control on or off (RADIO.CTRL_CONFIG's BLE bit).
    pub fn set_ble(&self, on: bool) {
        self.on_loop(move |s| {
            let now = s.now_us();
            s.enter(|w, _| unsafe { fake_ble_config(w, on, now) });
            s.ble_step();
        });
    }

    pub fn ble_air(&self) -> BleAir {
        BleAir { jobs: self.jobs.clone(), shared: Arc::clone(&self.shared) }
    }

    pub fn ble_connected(&self) -> bool {
        self.on_loop(|s| s.enter(|w, _| unsafe { fake_ble_connected(w) }))
    }

    pub fn ble_renamed(&self, name: &str) {
        self.model().name = name.into();
        self.on_loop(|s| {
            s.enter(|w, _| unsafe { fake_ble_rename(w) });
            s.ble_step();
        });
    }

    pub fn ble_stats(&self) -> BleStats {
        let n = self.on_loop(|s| {
            let mut n = [0u16; 13];
            s.enter(|w, _| unsafe { fake_ble_stats(w, n.as_mut_ptr()) });
            n
        });
        BleStats { conns: n[0], disconnects: n[1], msg_in: n[5], msg_out: n[6], frag_drop: n[7], preempt: n[8], notify_off: n[10] }
    }
}
