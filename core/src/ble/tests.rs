//! The BLE link against the firmware's own control and GATT code, over the
//! mock BlueZ on a private bus (macOS `BLEControlTests.swift`, and what is
//! BlueZ's own).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::bluez::{BluezCentral, Bus};
use super::carrier::LivePaths;
use super::central::*;
use super::coordinator::*;
use super::framing::{self, Reassembler};
use super::mock_bluez::{bus_or_skip, MockBluez, DSPI_ADDRESS};
use super::records::BleRecords;
use super::*;
use crate::registry::vc;
use crate::transport::{CmdRequest, LinkKind, NotificationSink, SessionId, Transport, VcStatus, USB_SESSION};
use crate::wifi::engine::Identity;
use crate::wifi::fake::{image, FakeDevice, Model};
use crate::wifi::transport::{ConnectOptions, WifiEvent, WifiTransport};
use crate::wifi::wire::{self, AccessKind, Liveness, PacketType, Request};

const TOKEN: [u8; 8] = [8, 6, 7, 5, 3, 0, 9, 1];
const SERIAL: &str = "E66138935F2A1B2C";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(ms(3));
    }
}

fn dspi() -> FakeDevice {
    FakeDevice::start(Model::new(SERIAL), Some(TOKEN))
}

fn me(n: u8, name: &str) -> Identity {
    Identity { client_id: [n; 8], name: name.into() }
}

/// A records file of its own, removed at the end.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new() -> Dir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dspi-ble-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A console: a coordinator on the mock's bus.
struct Console {
    c: BleCoordinator,
    events: Arc<Mutex<Vec<BleEvent>>>,
    centrals: Arc<AtomicUsize>,
    _dir: Dir,
}

fn timing() -> Timing {
    Timing { scan_on: ms(400), scan_off: ms(200), freshness: ms(1500), identify_retry: ms(800), link: tuning() }
}

impl Console {
    fn new(address: String, token: Option<[u8; 8]>) -> Console {
        Console::with(address, token, timing(), me(5, "Linux PC"))
    }

    fn with(address: String, token: Option<[u8; 8]>, timing: Timing, identity: Identity) -> Console {
        let dir = Dir::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let centrals = Arc::new(AtomicUsize::new(0));
        let (e, n) = (Arc::clone(&events), Arc::clone(&centrals));
        let c = BleCoordinator::new(Wiring {
            records: Arc::new(BleRecords::in_dir(&dir.0)),
            token: Arc::new(move |_| token),
            identity: Some(identity),
            make_central: Box::new(move |sink| {
                n.fetch_add(1, Ordering::SeqCst);
                Arc::new(BluezCentral::new(Bus::Address(address.clone()), sink))
            }),
            events: Arc::new(move |ev| e.lock().unwrap().push(ev)),
            timing,
        });
        Console { c, events, centrals, _dir: dir }
    }

    /// What reading the board over USB tells: BLE control on, its address.
    fn learn(&self) {
        self.c.learn(SERIAL, Some("Fake DSPi"), &UsbFacts { control_on: true, open_mode: false, address: Some(DSPI_ADDRESS.into()) });
    }

    fn sees(&self, serial: &str) -> bool {
        self.c.reachable().iter().any(|r| r.serial == serial)
    }

    fn connect(&self) -> Arc<WifiTransport> {
        self.c.connect(self.c.options(SERIAL).expect("a way to the device")).unwrap_or_else(|e| panic!("{e:?}"))
    }
}

/// Mock BlueZ, one DSPi in range, a console that knows it.
fn setup(test: &str) -> Option<(FakeDevice, MockBluez, Console)> {
    let bus = bus_or_skip(test, "")?;
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    let c = Console::new(m.address(), Some(TOKEN));
    c.learn();
    Some((dev, m, c))
}

fn name_get() -> CmdRequest {
    CmdRequest::get(&vc::SYS::DEVICE_NAME, 0, 32)
}

// ── Framing ──

fn hello(name: &str) -> Vec<u8> {
    let mut r = Request::new(PacketType::Hello, 7, &TOKEN);
    r.payload = wire::hello_payload(&[5; 8], name, false);
    r.w_length = r.payload.len() as u16;
    r.encode()
}

#[test]
fn a_small_request_is_one_write_at_the_usual_mtu_and_two_at_the_least() {
    let get = Request::new(PacketType::Get, 1, &TOKEN).encode();
    assert_eq!(get.len(), 20);
    let one = framing::fragments(&get, framing::data_per_fragment(247));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0][0], 0xC0);
    assert_eq!(&one[0][1..], &get[..]);
    let two = framing::fragments(&get, framing::data_per_fragment(23));
    assert_eq!(two.iter().map(|f| (f[0], f.len())).collect::<Vec<_>>(), [(0x80, 20), (0x41, 2)]);
    // HELLO is 53 bytes: three writes.
    let h = framing::fragments(&hello("Linux PC"), 19);
    assert_eq!(h.iter().map(|f| f[0]).collect::<Vec<_>>(), [0x80, 0x01, 0x42]);
    assert_eq!(framing::fragments(&[], 19), [vec![0xC0]]);
}

#[test]
fn messages_come_together_again_at_every_mtu() {
    for mtu in [23u16, 27, 64, 100, 185, 247, 517] {
        for len in [1usize, 19, 20, 105, 243, 244, 276] {
            let msg: Vec<u8> = (0..len).map(|i| (i * 31) as u8).collect();
            let mut r = Reassembler::default();
            let f = framing::fragments(&msg, framing::data_per_fragment(mtu));
            assert!(f.iter().all(|f| f.len() <= mtu as usize - 3));
            let mut got = None;
            for (i, x) in f.iter().enumerate() {
                assert!(got.is_none(), "whole before its last fragment");
                got = r.feed(x);
                assert_eq!(got.is_some(), i + 1 == f.len());
            }
            assert_eq!(got.unwrap(), msg);
            assert_eq!(r.discarded, 0);
        }
    }
    // A DISCOVER reply (105 bytes) at MTU 23, as the board sends it.
    let f = framing::fragments(&[0; 105], 19);
    assert_eq!(f.iter().map(|f| f[0]).collect::<Vec<_>>(), [0x80, 1, 2, 3, 4, 0x45]);
}

#[test]
fn the_index_wraps_at_64() {
    let msg: Vec<u8> = (0..200).map(|i| i as u8).collect();
    let f = framing::fragments(&msg, 3);
    assert_eq!(f.len(), 67);
    assert_eq!((f[63][0], f[64][0], f[66][0]), (63, 0, 0x42));
    let mut r = Reassembler::default();
    assert_eq!(f.iter().find_map(|x| r.feed(x)), Some(msg));
}

#[test]
fn a_gap_loses_the_message_and_a_new_first_starts_over() {
    let msg = vec![7u8; 60];
    let f = framing::fragments(&msg, 19);
    let mut r = Reassembler::default();
    assert!(r.feed(&f[0]).is_none());
    assert!(r.feed(&f[2]).is_none());
    assert!(r.feed(&f[3]).is_none());
    assert_eq!(r.discarded, 2);
    // A message cut off by the next one.
    assert!(r.feed(&f[0]).is_none());
    let got = f.iter().find_map(|x| r.feed(x));
    assert_eq!(got, Some(msg.clone()));
    assert_eq!(r.discarded, 3);
    // The same message once more is a message again.
    assert_eq!(f.iter().find_map(|x| r.feed(x)), Some(msg));
    // Larger than any message.
    let big = framing::fragments(&vec![0; framing::MAX_MESSAGE + 1], 100);
    assert_eq!(big.iter().find_map(|x| r.feed(x)), None);
    assert!(r.feed(&[]).is_none());
}

#[test]
fn the_timings_keep_control_through_a_lost_request() {
    let t = tuning();
    assert_eq!(t.resend, [ms(1000), ms(2000), ms(3000)]);
    let device_lapse = Duration::from_secs(10);
    assert!(t.reclaim_after + t.reliable_budget() < device_lapse);
    assert!(t.hello_interval < t.reclaim_after && t.degraded_after < t.offline_after);
    assert_eq!(t.chunk_size + crate::wifi::wire::REQUEST_HEADER, framing::MAX_MESSAGE);
    assert_eq!(framing::MAX_SET, 256);
    assert!(t.single_flight);
}

#[test]
fn usb_facts_are_read_by_offset() {
    let mut st = vec![0u8; 52];
    st[0] = 1 | 32;
    st[4..10].copy_from_slice(&[0xC6, 5, 4, 3, 2, 1]);
    let f = UsbFacts::parse(&[2 | 4, 0, 0, 0, 0, 0, 0, 0], &st).unwrap();
    assert_eq!(f, UsbFacts { control_on: true, open_mode: true, address: Some(DSPI_ADDRESS.into()) });
    st[0] = 0;
    assert_eq!(UsbFacts::parse(&[1, 0, 0, 0, 0, 0, 0, 0], &st).unwrap(), UsbFacts { control_on: false, open_mode: false, address: None });
    assert_eq!(UsbFacts::parse(&[1], &[1, 2, 3]), None);
}

// ── The engine on a carrier with one request at a time, in virtual time ──

use crate::wifi::engine::{Action, Delivery, Engine, LinkEvent, Outcome, Submit};

struct Rig {
    e: Engine,
    now: Duration,
    sent: Vec<Request>,
    done: Vec<(u64, Outcome)>,
    events: Vec<LinkEvent>,
}

impl Rig {
    /// Holding control, nothing under way.
    fn new() -> Rig {
        let mut r = Rig { e: Engine::new(&TOKEN, Some(me(9, "Desk")), tuning(), 100), now: Duration::ZERO, sent: vec![], done: vec![], events: vec![] };
        r.e.start(r.now);
        r.e.submit(r.now, 1, Submit::hello());
        r.drain();
        r.answer(0);
        r.at(50);
        (r.sent, r.done, r.events) = Default::default();
        r
    }

    fn drain(&mut self) {
        for a in self.e.take_actions() {
            match a {
                Action::Send(d) => self.sent.push(Request::decode(&d).unwrap()),
                Action::Complete(id, o) => self.done.push((id, o)),
                Action::Event(ev) => self.events.push(ev),
            }
        }
    }

    fn at(&mut self, ms: u64) {
        let end = Duration::from_millis(ms);
        while let Some(d) = self.e.next_deadline().filter(|d| *d <= end) {
            self.now = d.max(self.now);
            self.e.on_tick(self.now);
            self.drain();
        }
        self.now = end;
    }

    fn answer(&mut self, i: usize) {
        let r = &self.sent[i];
        let d = wire::Reply { kind: r.kind, seq: r.seq, status: 0, payload: vec![] }.encode();
        self.e.on_datagram(self.now, &d);
        self.drain();
    }

    fn get(&mut self, id: u64, value: u16, delivery: Delivery) {
        self.e.submit(self.now, id, Submit::get(vc::SYS::DEVICE_NAME.id, value, 32, delivery));
        self.drain();
    }

    fn values(&self) -> Vec<u16> {
        self.sent.iter().map(|r| r.w_value).collect()
    }
}

#[test]
fn one_request_is_on_the_air_and_a_write_goes_before_a_poll() {
    let mut r = Rig::new();
    r.get(10, 1, Delivery::Disposable);
    r.get(11, 2, Delivery::Disposable);
    r.get(12, 3, Delivery::Reliable);
    assert_eq!(r.values(), [1]);
    r.answer(0);
    assert_eq!(r.values(), [1, 3], "the write before the next poll");
    r.answer(1);
    // The poll waits 10 ms for the caller's next write.
    assert_eq!(r.values(), [1, 3]);
    r.at(55);
    r.get(13, 4, Delivery::Reliable);
    assert_eq!(r.values(), [1, 3, 4]);
    r.answer(2);
    r.at(64);
    assert_eq!(r.values(), [1, 3, 4]);
    r.at(65);
    assert_eq!(r.values(), [1, 3, 4, 2]);
}

#[test]
fn a_poll_that_waited_long_enough_is_not_held_back() {
    let mut r = Rig::new();
    r.get(10, 1, Delivery::Reliable);
    r.get(11, 2, Delivery::Disposable);
    r.at(600);
    r.answer(0);
    assert_eq!(r.values(), [1, 2]);
}

#[test]
fn resends_are_a_second_two_and_three_apart_with_the_same_number() {
    let mut r = Rig::new();
    r.get(10, 1, Delivery::Reliable);
    r.at(1049);
    assert_eq!(r.sent.len(), 1);
    r.at(1050);
    assert_eq!(r.sent.len(), 2);
    r.at(3050);
    assert_eq!(r.sent.len(), 3);
    assert!(r.sent.iter().all(|x| x.seq == r.sent[0].seq));
    r.at(6050);
    assert_eq!((r.sent.len(), &r.done[..]), (3, &[(10, Err(VcStatus::Timeout))][..]));
}

#[test]
fn a_lost_carrier_answers_everything_and_an_opened_one_starts_with_hello() {
    let mut r = Rig::new();
    r.get(10, 1, Delivery::Reliable);
    r.get(11, 2, Delivery::Reliable);
    r.get(12, 3, Delivery::Disposable);
    r.e.carrier_lost(r.now);
    r.drain();
    assert_eq!(r.done.iter().map(|d| d.0).collect::<Vec<_>>(), [10, 11, 12]);
    assert!(r.done.iter().all(|d| d.1 == Err(VcStatus::NoDevice)));
    assert!(r.events.contains(&LinkEvent::Liveness(Liveness::Offline)));
    r.get(13, 4, Delivery::Reliable);
    assert_eq!(r.done.last(), Some(&(13, Err(VcStatus::NoDevice))));
    // No BYE into a path that is gone.
    let n = r.sent.len();
    r.e.carrier_opened(r.now);
    r.get(14, 5, Delivery::Reliable);
    assert_eq!((r.sent.len(), r.sent[n].kind), (n + 1, PacketType::Hello));
    r.answer(n);
    assert_eq!(r.sent[n + 1].w_value, 5);
    r.answer(n + 1);
    assert!(r.events.contains(&LinkEvent::Liveness(Liveness::Online)));
}

/// A request made while the connection comes up goes out when it is up.
#[test]
fn a_request_made_before_the_path_is_up_goes_out_then() {
    let mut r = Rig { e: Engine::new(&TOKEN, None, tuning(), 100), now: Duration::ZERO, sent: vec![], done: vec![], events: vec![] };
    r.e.start(r.now);
    r.get(10, 1, Delivery::Reliable);
    assert_eq!(r.sent.len(), 1, "into a carrier that drops it");
    r.at(400);
    r.e.carrier_opened(r.now);
    r.drain();
    assert_eq!((r.sent.len(), r.sent[1].seq), (2, r.sent[0].seq));
}

// ── Records ──

#[test]
fn an_address_that_moved_leaves_its_first_record() {
    let d = Dir::new();
    let r = BleRecords::in_dir(&d.0);
    assert!(!r.any_control_on());
    assert!(r.update("AAAA000000000001", |r| r.address = Some("C0:00:00:00:00:01".into())));
    assert!(r.update("AAAA000000000002", |r| {
        r.address = Some("c0:00:00:00:00:01".into());
        r.control_on = true;
    }));
    assert_eq!(r.get("AAAA000000000001").unwrap().address, None);
    assert_eq!(r.at_address("C0:00:00:00:00:01").unwrap().serial, "AAAA000000000002");
    assert!(!r.update("aaaa000000000002", |_| {}), "nothing changed");
    // Read again from the file.
    let again = BleRecords::in_dir(&d.0);
    assert!(again.any_control_on());
    assert_eq!(again.all(), r.all());
    assert!(again.remove("AAAA000000000002") && !again.any_control_on());
}

#[test]
fn a_records_file_that_cannot_be_read_is_left_alone() {
    let d = Dir::new();
    let p = d.0.join("ble-devices.json");
    std::fs::write(&p, "{ not json").unwrap();
    let r = BleRecords::in_dir(&d.0);
    assert!(r.all().is_empty());
    r.update(SERIAL, |r| r.control_on = true);
    assert!(r.any_control_on());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ not json");
}

// ── When Bluetooth is used at all ──

/// The bus is one that does not exist: using it would show.
#[test]
fn nothing_uses_bluetooth_until_a_device_has_it_on_or_a_person_asks() {
    let c = Console::new("unix:path=/nonexistent/dspi-bus".into(), Some(TOKEN));
    c.c.start();
    // A board read over USB with BLE control off, twice.
    let off = UsbFacts { control_on: false, open_mode: false, address: Some(DSPI_ADDRESS.into()) };
    c.c.learn(SERIAL, None, &off);
    c.c.learn(SERIAL, None, &off);
    assert!(c.c.options(SERIAL).is_none());
    std::thread::sleep(ms(150));
    assert_eq!(c.centrals.load(Ordering::SeqCst), 0);
    assert_eq!(c.c.radio(), RadioState::Unknown);
    assert!(c.c.records().all().is_empty());
    c.learn();
    wait("the answer", || c.c.radio() == RadioState::Unsupported);
    assert_eq!(c.centrals.load(Ordering::SeqCst), 1);
    assert!(c.c.reachable().is_empty());
    let started = Instant::now();
    let e = c.c.connect(c.c.options(SERIAL).unwrap()).err().unwrap();
    assert!(started.elapsed() < ms(500), "{:?}", started.elapsed());
    assert_eq!(error_message(&e), "Could not reach the device over Bluetooth.");
}

#[test]
fn a_person_can_scan_with_no_record_and_the_scan_ends() {
    let Some(bus) = bus_or_skip("a_person_can_scan_with_no_record_and_the_scan_ends", "") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    let c = Console::new(m.address(), Some(TOKEN));
    c.c.start();
    std::thread::sleep(ms(100));
    assert!(m.calls().is_empty(), "{:?}", m.calls());
    c.c.scan_for(ms(1200));
    wait("the device", || c.sees(SERIAL));
    assert_eq!(c.c.records().get(SERIAL).unwrap().address.as_deref(), Some(DSPI_ADDRESS));
}

#[test]
fn turning_ble_control_off_ends_the_scanning() {
    let Some((_dev, m, c)) = setup("turning_ble_control_off_ends_the_scanning") else { return };
    wait("a scan", || m.discovering());
    c.c.learn(SERIAL, None, &UsbFacts { control_on: false, open_mode: false, address: None });
    wait("no scan", || !m.discovering());
    let n = m.called("Adapter1.StartDiscovery");
    std::thread::sleep(ms(800));
    assert_eq!(m.called("Adapter1.StartDiscovery"), n);
    assert!(c.c.reachable().is_empty());
}

// ── A session, end to end ──

#[derive(Default)]
struct Sink(Mutex<Vec<(Vec<u8>, SessionId)>>);

impl NotificationSink for Sink {
    fn deliver(&self, p: &[u8], origin: SessionId) {
        self.0.lock().unwrap().push((p.to_vec(), origin));
    }
    fn record(&self, _p: &[u8]) {}
}

/// PARAM_CHANGED with a ParamSource.
fn changed(source: u8, n: u8) -> Vec<u8> {
    vec![2, 0x02, n, 0, 0x10, 0, 4, 0, source, 0, 0, 0, 1, 2, 3, 4]
}

#[test]
fn a_whole_session_over_bluez() {
    let Some((dev, m, c)) = setup("a_whole_session_over_bluez") else { return };
    wait("the device in the list", || c.sees(SERIAL));
    let r = &c.c.reachable()[0];
    assert_eq!((r.name.as_deref(), r.held_by.as_deref(), r.open_mode), (Some("Fake DSPi"), None, false));
    assert!(c.events.lock().unwrap().contains(&BleEvent::Sighted(SERIAL.into())));
    // The filter BlueZ was given, and nothing paired or switched.
    assert!(m.filter("UUIDs").unwrap().contains(SERVICE_UUID));
    assert!(m.filter("Transport").unwrap().contains("le"));

    let sink = Arc::new(Sink::default());
    dev.model().image = image(1000);
    let mut o = c.c.options(SERIAL).unwrap();
    o.sink = Some(sink.clone());
    let t = c.c.connect(o).unwrap();
    assert_eq!(t.caps().link, LinkKind::Ble);
    assert_eq!((t.info().serial.as_str(), t.info().name.as_str()), (SERIAL, "Fake DSPi"));
    let (_, id, name) = dev.holder().unwrap();
    assert_eq!((id, name.as_str()), ([5; 8], "Linux PC"));
    wait("the scan to stop", || !m.discovering());

    // Commands both ways, in order.
    for i in 0..20u8 {
        assert_eq!(t.exec(&CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, format!("Unit {i}").as_bytes())), Ok(vec![]));
        assert_eq!(wire::holder_name(&t.exec(&name_get()).unwrap()), format!("Unit {i}"));
    }
    // Larger than a BLE message: answered here.
    assert_eq!(t.exec(&CmdRequest { payload: vec![0; 257], ..CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, &[]) }), Err(VcStatus::VcLength));

    // The whole image both ways, 256 bytes at a time.
    dev.model().gets.clear();
    let img = t.read_bulk(1000).unwrap();
    assert_eq!(img, dev.model().image);
    let offsets: Vec<u16> = dev.model().gets.iter().filter(|(id, _)| *id == vc::STORE::ALL_PARAMS_CHUNK.id).map(|g| g.1).collect();
    assert_eq!(offsets, [0, 256, 512, 768]);
    let mut other = img.clone();
    other[500] ^= 0xFF;
    assert_eq!(t.write_bulk(&other), VcStatus::Ok);
    assert_eq!(dev.model().image_writes, [other]);

    // Notifications, exactly once and in order; our own writes come back
    // with the BLE source and are ours, another link's are not.
    dev.push_notification(changed(11, 1));
    dev.push_notification(changed(10, 2));
    dev.push_notification(changed(1, 3));
    wait("the notifications", || sink.0.lock().unwrap().len() == 3);
    let got: Vec<(u8, SessionId)> = sink.0.lock().unwrap().iter().map(|(p, o)| (p[2], *o)).collect();
    assert_eq!(got, [(1, USB_SESSION), (2, 0), (3, 0)]);

    // Meters come as telemetry at the device's BLE pace.
    let levels = CmdRequest::get(&vc::MEAS::LEVELS, 0, 41);
    wait("telemetry", || {
        assert_eq!(t.exec_poll(&levels).unwrap(), vec![0x11; 41]);
        t.telemetry_live()
    });
    assert_eq!(u16::from_le_bytes(dev.telemetry_state()[2..4].try_into().unwrap()), 250);

    assert_eq!(m.oversize(), 0);
    assert_eq!(dev.ble_stats().frag_drop, 0);
    // BYE: the last write waits for the device, then the link goes.
    t.close();
    assert!(dev.holder().is_none(), "BYE released control");
    wait("the disconnect", || !dev.ble_connected());
    let w = m.writes();
    assert_eq!(w.last().unwrap(), &(21, "request".to_string()));
    assert_eq!(w.iter().filter(|w| w.1 == "request").count(), 1);
    for never in ["Device1.Pair", "Adapter1.RemoveDevice", "Properties.Set"] {
        assert_eq!(m.called(never), 0);
    }
    // And the device is heard again.
    wait("the next sighting", || c.c.reachable().iter().any(|r| r.rssi.is_some()));
}

#[test]
fn a_dropped_link_is_offline_at_once_and_a_new_one_continues() {
    let Some((dev, _m, c)) = setup("a_dropped_link_is_offline_at_once_and_a_new_one_continues") else { return };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    let mut o = c.c.options(SERIAL).unwrap();
    o.events = Some(Arc::new(move |_: &str, e: WifiEvent| s.lock().unwrap().push(e)));
    let t = c.c.connect(o).unwrap();
    // A command under way when the link goes is answered, not left waiting.
    dev.faults().silent = true;
    let t2 = Arc::clone(&t);
    let h = std::thread::spawn(move || (t2.exec(&name_get()), Instant::now()));
    std::thread::sleep(ms(100));
    let dropped = Instant::now();
    dev.ble_air().drop_link();
    let (r, at) = h.join().unwrap();
    assert_eq!(r, Err(VcStatus::NoDevice));
    assert!(at - dropped < ms(700), "{:?}", at - dropped);
    wait("offline", || seen.lock().unwrap().last() == Some(&WifiEvent::Liveness(Liveness::Offline)));
    let started = Instant::now();
    assert_eq!(t.exec(&name_get()), Err(VcStatus::NoDevice));
    assert!(started.elapsed() < ms(100));
    assert!(dev.holder().is_none(), "the holder goes with its link");
    dev.faults().silent = false;

    let mut o = c.c.options(SERIAL).unwrap();
    o.generation = Some(t.generation());
    t.close();
    let again = c.c.connect(o).unwrap();
    assert_eq!(again.generation(), t.generation());
    assert!(again.exec(&name_get()).is_ok());
    assert!(dev.holder().is_some());
}

/// The link's own way back: the same transport on a new connection.
#[test]
fn a_rebind_opens_a_new_connection_and_claims_again() {
    let Some((dev, _m, c)) = setup("a_rebind_opens_a_new_connection_and_claims_again") else { return };
    let t = c.connect();
    dev.ble_air().drop_link();
    wait("offline", || t.snapshot().liveness == Liveness::Offline);
    t.link().rebind();
    wait("an answer", || t.exec(&name_get()).is_ok());
    assert_eq!(dev.holder().unwrap().2, "Linux PC");
    assert_eq!(dev.ble_stats().conns, 2);
    assert_eq!(t.snapshot().liveness, Liveness::Online);
}

#[test]
fn the_least_mtu_and_a_slow_connection_still_work() {
    let Some((dev, m, c)) = setup("the_least_mtu_and_a_slow_connection_still_work") else { return };
    m.knobs(|k| k.mtu = 23);
    dev.faults().ble_interval = ms(4);
    dev.model().image = image(600);
    let t = c.connect();
    assert_eq!(t.read_bulk(600).unwrap(), dev.model().image);
    let img = image(600);
    assert_eq!(t.write_bulk(&img), VcStatus::Ok);
    assert_eq!(dev.model().image_writes, [img]);
    assert!(m.writes().iter().all(|w| w.0 <= 20));
    assert_eq!((m.oversize(), dev.ble_stats().frag_drop, dev.ble_stats().preempt), (0, 0, 0));
}

/// The display's polls and the writes share one request at a time, so the
/// device never sees one cut another's answer off.
#[test]
fn polls_and_writes_never_overlap_and_polls_are_paced() {
    let Some((dev, _m, c)) = setup("polls_and_writes_never_overlap_and_polls_are_paced") else { return };
    dev.faults().ble_interval = ms(5);
    let t = c.connect();
    // Not a telemetry section, so every poll is a request.
    dev.clear_received();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pollers: Vec<_> = (0..2)
        .map(|_| {
            let (t, stop) = (Arc::clone(&t), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let _ = t.exec_poll(&CmdRequest::get(&vc::SYS::DEVICE_NAME, 9, 32));
                    std::thread::sleep(ms(5));
                }
            })
        })
        .collect();
    let started = Instant::now();
    let mut writes = 0u32;
    while started.elapsed() < ms(1000) {
        assert_eq!(t.exec(&CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, format!("N{writes}").as_bytes())), Ok(vec![]));
        writes += 1;
    }
    stop.store(true, Ordering::SeqCst);
    pollers.into_iter().for_each(|p| p.join().unwrap());
    let polls = dev.received().iter().filter(|r| r.kind == PacketType::Get && r.w_value == 9).count();
    assert!((2..=10).contains(&polls), "{polls} polls in a second");
    assert!(writes > 20, "{writes}");
    let s = dev.ble_stats();
    assert_eq!((s.preempt, s.frag_drop), (0, 0));
}

#[test]
fn a_lost_request_is_sent_again_with_its_number() {
    let Some((dev, _m, c)) = setup("a_lost_request_is_sent_again_with_its_number") else { return };
    let t = c.connect();
    dev.clear_received();
    dev.faults().drop_next_in = 1;
    let started = Instant::now();
    assert_eq!(t.exec(&CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, b"Again")), Ok(vec![]));
    assert!(started.elapsed() >= ms(950), "{:?}", started.elapsed());
    assert_eq!(dev.model().name, "Again");
}

#[test]
fn a_bulk_write_whose_session_was_dropped_starts_over() {
    let Some((dev, _m, c)) = setup("a_bulk_write_whose_session_was_dropped_starts_over") else { return };
    dev.model().image = image(1000);
    let t = c.connect();
    dev.model().sets.clear();
    let mut n = 0;
    dev.model().on_set = Some(Box::new(move |_, id, _, _| {
        if id != vc::STORE::ALL_PARAMS_CHUNK.id {
            return None;
        }
        n += 1;
        (n == 3).then_some(0x18)
    }));
    let img = image(1000);
    assert_eq!(t.write_bulk(&img), VcStatus::Ok);
    let offsets: Vec<u16> = dev.model().sets.iter().filter(|s| s.0 == vc::STORE::ALL_PARAMS_CHUNK.id).map(|s| s.1).collect();
    assert_eq!(offsets, [0, 256, 512, 0, 256, 512, 768]);
    assert_eq!(dev.model().image_writes, [img]);
}

/// Quiet for longer than the device's 10 s would lapse the controller: the
/// keepalive goes once the link has been quiet for 3 s.
#[test]
fn a_quiet_link_keeps_control() {
    let Some((dev, _m, c)) = setup("a_quiet_link_keeps_control") else { return };
    let t = c.connect();
    dev.clear_received();
    std::thread::sleep(ms(4000));
    let r = dev.received();
    assert_eq!(r.iter().filter(|r| r.kind == PacketType::Hello).count(), 1, "{r:?}");
    assert_eq!(t.snapshot().liveness, Liveness::Online);
}

// ── Who controls it ──

#[test]
fn a_device_another_computer_controls_is_marked_and_can_be_taken() {
    let Some((dev, m, c)) = setup("a_device_another_computer_controls_is_marked_and_can_be_taken") else { return };
    // The other computer is on Wi-Fi: the two links share one controller.
    let mut o = ConnectOptions::new(&dev.host(), dev.port());
    (o.token, o.identity) = (TOKEN.to_vec(), Some(me(9, "Ann's Mac")));
    let wifi = WifiTransport::connect(o).unwrap();
    let e = c.c.connect(c.c.options(SERIAL).unwrap()).err().unwrap();
    assert!(matches!(&e, crate::wifi::transport::ConnectError::Access(a) if a.kind == AccessKind::InUse), "{e:?}");
    wait("the mark", || c.c.reachable().first().and_then(|r| r.held_by.clone()).as_deref() == Some("Ann's Mac"));
    wait("the refused link to go", || !dev.ble_connected());
    let mut o = c.c.options(SERIAL).unwrap();
    o.take = true;
    let t = c.c.connect(o).unwrap();
    assert_eq!(dev.holder().unwrap().2, "Linux PC");
    wait("the other computer to hear it", || wifi.snapshot().access.is_some_and(|a| a.kind == AccessKind::ControlTaken));
    wait("no mark", || c.c.reachable().first().is_some_and(|r| r.held_by.is_none()));
    // And back: the notice reaches us over BLE.
    wifi.take_control();
    wait("our own notice", || t.snapshot().access.is_some_and(|a| a.kind == AccessKind::ControlTaken));
    assert_eq!(m.oversize(), 0);
}

#[test]
fn a_wrong_token_is_refused_and_not_listed_until_it_changes() {
    let Some(bus) = bus_or_skip("a_wrong_token_is_refused_and_not_listed_until_it_changes", "") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    let c = Console::new(m.address(), Some([1; 8]));
    c.learn();
    wait("the device", || c.sees(SERIAL));
    let e = c.c.connect(c.c.options(SERIAL).unwrap()).err().unwrap();
    assert!(matches!(&e, crate::wifi::transport::ConnectError::Access(a) if a.kind == AccessKind::TokenRejected), "{e:?}");
    wait("it to leave the list", || !c.sees(SERIAL));
    c.c.records_changed();
    wait("it to come back", || c.sees(SERIAL));
}

#[test]
fn an_unknown_device_is_asked_once_and_remembered() {
    let Some(bus) = bus_or_skip("an_unknown_device_is_asked_once_and_remembered", "") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    // Some other board has BLE control on, so this console scans.
    let c = Console::new(m.address(), Some(TOKEN));
    c.c.learn("AAAA000000000001", None, &UsbFacts { control_on: true, open_mode: false, address: Some("C0:00:00:00:00:01".into()) });
    wait("the device", || c.sees(SERIAL));
    let r = c.c.records().get(SERIAL).unwrap();
    assert_eq!((r.address.as_deref(), r.name.as_deref(), r.control_on), (Some(DSPI_ADDRESS), Some("Fake DSPi"), true));
    // Asking needs no token and claims nothing.
    assert!(dev.received().iter().all(|r| r.kind == PacketType::Discover && r.token == [0; 8]));
    std::thread::sleep(ms(900));
    assert_eq!(dev.ble_stats().conns, 1, "asked once");
    assert!(!c.sees("AAAA000000000001"));
}

#[test]
fn a_device_without_a_token_is_remembered_but_not_offered_unless_open() {
    let Some(bus) = bus_or_skip("a_device_without_a_token_is_remembered_but_not_offered_unless_open", "") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    let c = Console::new(m.address(), None);
    c.c.scan_for(Duration::from_secs(5));
    wait("the record", || c.c.records().get(SERIAL).is_some());
    std::thread::sleep(ms(200));
    assert!(c.c.reachable().is_empty() && c.c.options(SERIAL).is_none());
    assert!(!c.events.lock().unwrap().contains(&BleEvent::Sighted(SERIAL.into())));
    // Open mode, learned over USB: offered, and nothing contacts it unasked.
    dev.config(crate::wifi::fake::WireConfig { enabled: true, open: true, token: Some(TOKEN) });
    let before = dev.ble_stats().conns;
    c.c.learn(SERIAL, None, &UsbFacts { control_on: true, open_mode: true, address: None });
    wait("the offer", || c.c.reachable().first().is_some_and(|r| r.open_mode));
    std::thread::sleep(ms(300));
    assert_eq!(dev.ble_stats().conns, before);
    let t = c.connect();
    assert!(t.exec(&name_get()).is_ok());
}

#[test]
fn a_device_that_moved_to_a_new_address_is_found_again() {
    let Some((_dev, m, c)) = setup("a_device_that_moved_to_a_new_address_is_found_again") else { return };
    wait("the device", || c.sees(SERIAL));
    m.move_address(DSPI_ADDRESS, "D1:00:00:00:00:02");
    wait("its new address", || c.c.records().get(SERIAL).unwrap().address.as_deref() == Some("D1:00:00:00:00:02"));
    assert!(c.connect().exec(&name_get()).is_ok());
}

#[test]
fn other_bluetooth_devices_are_left_alone() {
    let Some((dev, m, c)) = setup("other_bluetooth_devices_are_left_alone") else { return };
    m.add_other("11:22:33:44:55:66", "Headset", &["0000110b-0000-1000-8000-00805f9b34fb"]);
    m.add_other("11:22:33:44:55:67", "Watch", &[]);
    wait("the device", || c.sees(SERIAL));
    std::thread::sleep(ms(300));
    assert_eq!(c.c.reachable().len(), 1);
    assert_eq!((m.called("Device1.Connect"), dev.ble_stats().conns), (0, 0));
}

#[test]
fn a_device_out_of_range_leaves_the_list_and_a_rename_shows() {
    let Some((dev, m, c)) = setup("a_device_out_of_range_leaves_the_list_and_a_rename_shows") else { return };
    wait("the device", || c.sees(SERIAL));
    dev.ble_renamed("Living Room");
    wait("the new name", || c.c.reachable().first().and_then(|r| r.name.clone()).as_deref() == Some("Living Room"));
    m.set_away(DSPI_ADDRESS, true);
    wait("it to leave", || !c.sees(SERIAL));
    // Rounds go on, with pauses.
    let n = m.called("Adapter1.StartDiscovery");
    wait("two more rounds", || m.called("Adapter1.StartDiscovery") >= n + 2);
    assert!(m.called("Adapter1.StopDiscovery") >= n);
}

// ── What BlueZ does ──

#[test]
fn failed_connects_are_tried_again_within_the_time() {
    let Some((_dev, m, c)) = setup("failed_connects_are_tried_again_within_the_time") else { return };
    m.knobs(|k| {
        k.connect_errors.extend([("Failed", "le-connection-abort-by-local"), ("InProgress", "In Progress"), ("Failed", "le-connection-timeout")]);
        k.drop_early = 1;
        k.reply_first = true;
    });
    assert!(c.connect().exec(&name_get()).is_ok());
    assert_eq!(m.called("Device1.Connect"), 5);
    assert_eq!(m.called("Adapter1.RemoveDevice"), 0);
}

#[test]
fn a_stale_cache_or_key_is_forgotten_once() {
    let Some((_dev, m, c)) = setup("a_stale_cache_or_key_is_forgotten_once") else { return };
    m.knobs(|k| k.stale_services = true);
    let t = c.connect();
    assert!(t.exec(&name_get()).is_ok());
    assert_eq!(m.called("Adapter1.RemoveDevice"), 1);
    t.close();
    m.knobs(|k| k.connect_errors.push_back(("Failed", "le-connection-key-missing")));
    assert!(c.connect().exec(&name_get()).is_ok());
    assert_eq!(m.called("Adapter1.RemoveDevice"), 2);
}

/// Known over USB, never heard: found by a scan for the connection itself.
#[test]
fn a_connection_finds_a_device_bluez_has_forgotten() {
    let Some((_dev, m, c)) = setup("a_connection_finds_a_device_bluez_has_forgotten") else { return };
    wait("the device", || c.sees(SERIAL));
    m.set_away(DSPI_ADDRESS, true);
    m.forget();
    let o = c.c.options(SERIAL).unwrap();
    let h = std::thread::scope(|s| {
        let h = s.spawn(|| c.c.connect(o));
        std::thread::sleep(ms(500));
        m.set_away(DSPI_ADDRESS, false);
        h.join().unwrap()
    });
    assert!(h.unwrap().exec(&name_get()).is_ok());
}

#[test]
fn notifications_by_property_change_where_the_socket_is_refused() {
    for e in [("NotSupported", "Operation is not supported"), ("NotPermitted", "Notify acquired"), ("InProgress", "In Progress")] {
        let Some((dev, m, c)) = setup("notifications_by_property_change_where_the_socket_is_refused") else { return };
        m.knobs(|k| k.acquire_error = Some(e));
        dev.model().image = image(1000);
        let t = c.connect();
        assert_eq!(t.read_bulk(1000).unwrap(), dev.model().image);
        assert_eq!(m.called("GattCharacteristic1.StartNotify"), 1);
        dev.ble_air().drop_link();
        wait("offline", || t.snapshot().liveness == Liveness::Offline);
    }
}

#[test]
fn a_busy_write_waits_and_a_refused_one_ends_the_link() {
    let Some((_dev, m, c)) = setup("a_busy_write_waits_and_a_refused_one_ends_the_link") else { return };
    let t = c.connect();
    m.knobs(|k| k.write_errors.extend([("InProgress", "In Progress"); 3]));
    let started = Instant::now();
    assert!(t.exec(&name_get()).is_ok());
    assert!(started.elapsed() < ms(900));
    m.knobs(|k| k.write_errors.push_back(("NotPermitted", "Write acquired")));
    assert_eq!(t.exec(&name_get()), Err(VcStatus::NoDevice));
    assert_eq!(t.snapshot().liveness, Liveness::Offline);
}

#[test]
fn services_that_never_come_end_in_a_plain_message() {
    let Some((dev, m, c)) = setup("services_that_never_come_end_in_a_plain_message") else { return };
    m.knobs(|k| k.never_resolved = true);
    let started = Instant::now();
    let e = c.c.connect(c.c.options(SERIAL).unwrap()).err().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(error_message(&e), "Could not reach the device over Bluetooth.");
    wait("the link to be let go", || !dev.ble_connected());
}

#[test]
fn the_radio_going_off_and_on() {
    let Some((dev, m, c)) = setup("the_radio_going_off_and_on") else { return };
    let t = c.connect();
    m.power(false);
    wait("off", || c.c.radio() == RadioState::PoweredOff);
    wait("offline", || t.snapshot().liveness == Liveness::Offline);
    wait("an empty list", || c.c.reachable().is_empty());
    let started = Instant::now();
    assert!(c.c.connect(c.c.options(SERIAL).unwrap()).is_err());
    assert!(started.elapsed() < ms(300));
    let n = m.called("Adapter1.StartDiscovery");
    std::thread::sleep(ms(700));
    assert_eq!(m.called("Adapter1.StartDiscovery"), n, "no scan on a radio that is off");
    m.power(true);
    wait("the device again", || c.sees(SERIAL));
    assert!(c.connect().exec(&name_get()).is_ok());
    drop(dev);
    let e = c.events.lock().unwrap();
    let radio: Vec<_> = e.iter().filter_map(|e| if let BleEvent::Radio(s) = e { Some(*s) } else { None }).collect();
    assert_eq!(radio, [RadioState::PoweredOn, RadioState::PoweredOff, RadioState::PoweredOn]);
}

#[test]
fn bluetoothd_and_the_adapter_coming_and_going() {
    let Some(bus) = bus_or_skip("bluetoothd_and_the_adapter_coming_and_going", "") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    m.daemon(false);
    let c = Console::new(m.address(), Some(TOKEN));
    c.learn();
    wait("no Bluetooth", || c.c.radio() == RadioState::Unsupported);
    std::thread::sleep(ms(100));
    assert!(m.calls().is_empty(), "bluetoothd is not started: {:?}", m.calls());
    m.daemon(true);
    wait("the device", || c.sees(SERIAL));
    let t = c.connect();
    m.daemon(false);
    wait("offline", || t.snapshot().liveness == Liveness::Offline);
    wait("no Bluetooth again", || c.c.radio() == RadioState::Unsupported);
    m.daemon(true);
    wait("the device again", || c.sees(SERIAL));
    m.adapter(false);
    wait("no adapter", || c.c.radio() == RadioState::Unsupported && c.c.reachable().is_empty());
    m.adapter(true);
    wait("the device once more", || c.sees(SERIAL));
    assert!(c.connect().exec(&name_get()).is_ok());
}

/// The bus itself refuses, as a system policy would.
#[test]
fn a_bus_policy_that_denies_bluez_reads_as_unauthorized() {
    let Some(bus) = bus_or_skip("a_bus_policy_that_denies_bluez_reads_as_unauthorized", "<deny send_destination=\"org.bluez\"/>") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    let c = Console::new(m.address(), Some(TOKEN));
    c.learn();
    wait("the refusal", || c.c.radio() == RadioState::Unauthorized);
    assert!(RadioState::Unauthorized.message().is_some());
    assert!(c.c.reachable().is_empty());
    assert!(c.c.connect(c.c.options(SERIAL).unwrap()).is_err());
    assert!(m.calls().is_empty());
}

/// Quitting while connected lets the device go, and quickly.
#[test]
fn the_end_of_the_program_disconnects() {
    let Some((dev, m, c)) = setup("the_end_of_the_program_disconnects") else { return };
    let t = c.connect();
    let started = Instant::now();
    drop(c);
    drop(t);
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    wait("the disconnect", || !dev.ble_connected() && !m.discovering());
}

#[test]
fn identify_gives_up_on_a_device_that_does_not_answer() {
    let Some(bus) = bus_or_skip("identify_gives_up_on_a_device_that_does_not_answer", "") else { return };
    let dev = dspi();
    let m = MockBluez::with_device(bus, &dev);
    let central = Arc::new(BluezCentral::new(Bus::Address(m.address()), Arc::new(|_| {})));
    let live = Arc::new(LivePaths::default());
    let who = identify(DSPI_ADDRESS, central.clone(), Arc::clone(&live), tuning()).unwrap();
    assert_eq!(who, Identified { serial: SERIAL.into(), name: Some("Fake DSPi".into()), open_mode: false });
    assert!(!live.any());
    dev.faults().silent = true;
    let mut quick = tuning();
    quick.resend = vec![ms(100)];
    let started = Instant::now();
    assert_eq!(identify(DSPI_ADDRESS, central, Arc::clone(&live), quick), None);
    assert!(started.elapsed() < CONNECT_WINDOW + Duration::from_secs(1));
    assert!(!live.any());
}

#[test]
fn a_discover_payload_that_is_not_one_is_refused() {
    let mut p = vec![0u8; wire::DISCOVER_LEN];
    p[0] = 1;
    p[16..20].copy_from_slice(b"Desk");
    p[48..64].copy_from_slice(SERIAL.as_bytes());
    assert_eq!(parse_discover(p.clone()).unwrap(), Identified { serial: SERIAL.into(), name: Some("Desk".into()), open_mode: false });
    p[64] = 1;
    assert!(parse_discover(p.clone()).unwrap().open_mode);
    assert_eq!(parse_discover(p[..90].to_vec()), None);
    p[0] = 2;
    assert_eq!(parse_discover(p), None);
}

// ── Queued writes (phase 1's queue) over Bluetooth ──

const VOLUME: &crate::registry::VendorCommand = &vc::ROUTE::MASTER_VOLUME;

fn volume(v: u8) -> CmdRequest {
    CmdRequest::set(VOLUME, 0, &[v, 0, 0, 0])
}

fn volumes(dev: &FakeDevice) -> Vec<u8> {
    dev.model().sets.iter().filter(|s| s.0 == VOLUME.id).map(|s| s.2[0]).collect()
}

/// macOS BLEWriteLagTests: a fast drag over a slow link, with the meters
/// running, sends the newest value and not a backlog.
#[test]
fn a_fast_drag_over_a_slow_link_ends_on_its_last_value_without_a_backlog() {
    let Some((dev, m, c)) = setup("a_fast_drag_over_a_slow_link_ends_on_its_last_value_without_a_backlog") else { return };
    m.knobs(|k| k.notify_delay = ms(60));
    let t = c.connect();
    dev.model().sets.clear();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let poller = {
        let (t, stop) = (Arc::clone(&t), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let _ = t.exec_poll(&name_get());
            }
        })
    };
    let answered = Arc::new(AtomicUsize::new(0));
    for v in 0..100u8 {
        let a = Arc::clone(&answered);
        t.exec_queued(&volume(v), Box::new(move |s| {
            assert_eq!(s, VcStatus::Ok);
            a.fetch_add(1, Ordering::SeqCst);
        }));
        std::thread::sleep(ms(10));
    }
    let end = Instant::now();
    wait("the last value", || volumes(&dev).last() == Some(&99));
    assert!(end.elapsed() < ms(700), "{:?} behind", end.elapsed());
    wait("every write answered", || answered.load(Ordering::SeqCst) == 100);
    stop.store(true, Ordering::SeqCst);
    poller.join().unwrap();
    let sent = volumes(&dev);
    assert!(sent.windows(2).all(|w| w[0] < w[1]), "{sent:?}");
    assert!(sent.len() < 40, "{} of 100 were sent", sent.len());
    t.close();
}

/// A read after a write sees it, whatever waits.
#[test]
fn a_request_goes_after_the_writes_made_before_it() {
    let Some((dev, m, c)) = setup("a_request_goes_after_the_writes_made_before_it") else { return };
    m.knobs(|k| k.notify_delay = ms(40));
    let t = c.connect();
    dev.model().sets.clear();
    for v in 0..5u8 {
        t.exec_queued(&volume(v), Box::new(|_| {}));
    }
    t.exec(&name_get()).unwrap();
    assert_eq!(volumes(&dev).last(), Some(&4));
    t.close();
}

#[test]
fn writes_waiting_when_the_link_drops_are_all_answered() {
    let Some((dev, _m, c)) = setup("writes_waiting_when_the_link_drops_are_all_answered") else { return };
    let t = c.connect();
    dev.faults().silent = true;
    let said = Arc::new(Mutex::new(Vec::new()));
    for v in 0..8u8 {
        let s = Arc::clone(&said);
        // Different values of w_value: none replaces another.
        t.exec_queued(&CmdRequest::set(VOLUME, v as u16, &[v, 0, 0, 0]), Box::new(move |r| s.lock().unwrap().push(r)));
    }
    std::thread::sleep(ms(100));
    dev.ble_air().drop_link();
    wait("all answered", || said.lock().unwrap().len() == 8);
    assert!(said.lock().unwrap().iter().all(|s| *s != VcStatus::Ok));
    t.close();
}

/// Held for a move to Wi-Fi: writes wait and polls say busy, then all goes on.
#[test]
fn a_held_link_keeps_writes_and_answers_polls_busy() {
    let Some((dev, _m, c)) = setup("a_held_link_keeps_writes_and_answers_polls_busy") else { return };
    let t = c.connect();
    dev.model().sets.clear();
    t.hold(true);
    for v in 1..4u8 {
        t.exec_queued(&volume(v), Box::new(|_| {}));
    }
    assert_eq!(t.exec_poll(&name_get()), Err(VcStatus::Busy));
    std::thread::sleep(ms(150));
    assert!(volumes(&dev).is_empty());
    t.hold(false);
    wait("the newest", || volumes(&dev) == [3]);
    assert!(t.exec_poll(&name_get()).is_ok());
    t.close();
}
