//! A stand-in for bluetoothd on a private message bus: `org.bluez` with
//! ObjectManager, Adapter1, Device1 and GattCharacteristic1, answering as
//! BlueZ's documentation and source do, and wired to the fake DSPi's own ATT
//! server ([`crate::wifi::fake::ble`]). Its services are read from the device
//! with real ATT requests, so UUIDs, properties and handles are the firmware's.
//!
//! The bus is a `dbus-daemon` child with its own socket in a temporary
//! directory. **No test here ever opens the system bus** or a radio. Without
//! `dbus-daemon` the tests say so and are skipped: see [`bus_or_skip`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use super::SERVICE_UUID;
use crate::wifi::fake::ble::{BleAir, BleEvent};
use crate::wifi::fake::FakeDevice;

// ── The private bus ──

pub struct TestBus {
    child: std::process::Child,
    dir: std::path::PathBuf,
    pub address: String,
}

impl TestBus {
    /// `policy`: extra lines of the default policy.
    fn start(policy: &str) -> Result<TestBus, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("dspi-bus-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let conf = dir.join("bus.conf");
        std::fs::write(
            &conf,
            format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type>\
                 <listen>unix:path={}/bus</listen><auth>EXTERNAL</auth><policy context=\"default\">\
                 <allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/>{policy}</policy></busconfig>\n",
                dir.display()
            ),
        )
        .map_err(|e| e.to_string())?;
        let mut cmd = std::process::Command::new("dbus-daemon");
        cmd.arg(format!("--config-file={}", conf.display()))
            .args(["--nofork", "--nopidfile", "--print-address=1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        // It goes with the test thread, also when the test binary is killed.
        // SAFETY: prctl is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e.to_string());
            }
        };
        let mut address = String::new();
        let _ = BufReader::new(child.stdout.take().unwrap()).read_line(&mut address);
        let bus = TestBus { child, dir, address: address.trim().to_string() };
        assert!(bus.address.contains("dspi-bus-"), "the private bus did not start: {:?}", bus.address);
        Ok(bus)
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A private bus, or None after saying on the terminal (past the test
/// harness's capture) that the test did not run.
pub fn bus_or_skip(test: &str, policy: &str) -> Option<TestBus> {
    match TestBus::start(policy) {
        Ok(b) => Some(b),
        Err(e) => {
            if let Ok(mut tty) = std::fs::OpenOptions::new().append(true).open("/proc/self/fd/2") {
                let _ = writeln!(tty, "\nSKIPPED {test}: no dbus-daemon for the mock BlueZ ({e}). Bluetooth was NOT tested.");
            }
            None
        }
    }
}

// ── What the tests set and see ──

/// How this BlueZ misbehaves.
#[derive(Default)]
pub struct Knobs {
    /// The next Connect calls fail: error name after `org.bluez.Error.`, text.
    pub connect_errors: VecDeque<(&'static str, &'static str)>,
    /// Connect answers before the Connected property changes.
    pub reply_first: bool,
    /// Connect works but the link drops before the services are read.
    pub drop_early: u32,
    /// ServicesResolved never comes.
    pub never_resolved: bool,
    /// AcquireNotify answers this.
    pub acquire_error: Option<(&'static str, &'static str)>,
    /// The next WriteValue calls fail.
    pub write_errors: VecDeque<(&'static str, &'static str)>,
    /// The services BlueZ remembers are not the device's, until RemoveDevice.
    pub stale_services: bool,
    /// The ATT MTU BlueZ asks for.
    pub mtu: u16,
    /// Notifications are held back this long (a slow connection interval).
    pub notify_delay: Duration,
}

pub struct Airborne {
    pub address: String,
    pub air: Option<BleAir>,
    pub rssi: i16,
    /// Out of range: not heard, and a connection does not come up.
    pub away: bool,
    /// For devices that are not DSPi.
    pub uuids: Vec<String>,
    pub name: String,
}

struct World {
    adapter: Option<bool>,
    air: Vec<Airborne>,
    knobs: Knobs,
    /// Method calls, `Interface.Method`, in order.
    calls: Vec<String>,
    filter: Option<HashMap<String, OwnedValue>>,
    /// Bus names with a discovery session.
    sessions: HashSet<String>,
    oversize: u32,
    writes: Vec<(usize, String)>,
}

enum Ctl {
    Power(bool),
    Adapter(bool),
    Daemon(bool),
    Forget,
    Stop,
}

pub struct MockBluez {
    bus: TestBus,
    world: Arc<Mutex<World>>,
    ctl: mpsc::UnboundedSender<(Ctl, std::sync::mpsc::Sender<()>)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub const HCI: &str = "/org/bluez/hci0";
/// The fake DSPi's address on the air.
pub const DSPI_ADDRESS: &str = "C6:05:04:03:02:01";

impl MockBluez {
    pub fn start(bus: TestBus) -> MockBluez {
        let world = Arc::new(Mutex::new(World {
            adapter: Some(true),
            air: Vec::new(),
            knobs: Knobs { mtu: 517, ..Knobs::default() },
            calls: Vec::new(),
            filter: None,
            sessions: HashSet::new(),
            oversize: 0,
            writes: Vec::new(),
        }));
        let (ctl, rx) = mpsc::unbounded_channel();
        let (w, address) = (Arc::clone(&world), bus.address.clone());
        let (ready, up) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("mock bluez".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                tokio::task::LocalSet::new().block_on(&rt, serve(address, w, rx, ready));
            })
            .unwrap();
        up.recv_timeout(Duration::from_secs(5)).expect("the mock BlueZ did not start");
        MockBluez { bus, world, ctl, thread: Some(thread) }
    }

    /// With one DSPi in range, BLE control on.
    pub fn with_device(bus: TestBus, dev: &FakeDevice) -> MockBluez {
        let m = MockBluez::start(bus);
        dev.set_ble(true);
        m.add(DSPI_ADDRESS, dev, -50);
        m
    }

    pub fn address(&self) -> String {
        self.bus.address.clone()
    }

    pub fn add(&self, address: &str, dev: &FakeDevice, rssi: i16) {
        self.world.lock().unwrap().air.push(Airborne {
            address: address.into(),
            air: Some(dev.ble_air()),
            rssi,
            away: false,
            uuids: Vec::new(),
            name: String::new(),
        });
    }

    /// Something else that advertises.
    pub fn add_other(&self, address: &str, name: &str, uuids: &[&str]) {
        self.world.lock().unwrap().air.push(Airborne {
            address: address.into(),
            air: None,
            rssi: -30,
            away: false,
            uuids: uuids.iter().map(|u| u.to_string()).collect(),
            name: name.into(),
        });
    }

    pub fn set_away(&self, address: &str, away: bool) {
        for a in self.world.lock().unwrap().air.iter_mut().filter(|a| a.address == address) {
            a.away = away;
        }
    }

    pub fn move_address(&self, from: &str, to: &str) {
        for a in self.world.lock().unwrap().air.iter_mut().filter(|a| a.address == from) {
            a.address = to.into();
        }
    }

    pub fn knobs(&self, f: impl FnOnce(&mut Knobs)) {
        f(&mut self.world.lock().unwrap().knobs);
    }

    pub fn calls(&self) -> Vec<String> {
        self.world.lock().unwrap().calls.clone()
    }

    pub fn called(&self, name: &str) -> usize {
        self.world.lock().unwrap().calls.iter().filter(|c| c.as_str() == name).count()
    }

    pub fn discovering(&self) -> bool {
        !self.world.lock().unwrap().sessions.is_empty()
    }

    /// Fragment sizes and write types, in order.
    pub fn writes(&self) -> Vec<(usize, String)> {
        self.world.lock().unwrap().writes.clone()
    }

    pub fn oversize(&self) -> u32 {
        self.world.lock().unwrap().oversize
    }

    /// A key of the discovery filter as text.
    pub fn filter(&self, key: &str) -> Option<String> {
        self.world.lock().unwrap().filter.as_ref()?.get(key).map(|v| format!("{v:?}"))
    }

    fn ctl(&self, c: Ctl) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.ctl.send((c, tx)).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).expect("the mock BlueZ hung");
    }

    pub fn power(&self, on: bool) {
        self.ctl(Ctl::Power(on));
    }

    /// Plug the adapter in or out.
    pub fn adapter(&self, there: bool) {
        self.ctl(Ctl::Adapter(there));
    }

    /// Start or stop bluetoothd.
    pub fn daemon(&self, up: bool) {
        self.ctl(Ctl::Daemon(up));
    }

    /// Unconnected device objects time out.
    pub fn forget(&self) {
        self.ctl(Ctl::Forget);
    }
}

impl Drop for MockBluez {
    fn drop(&mut self) {
        let (tx, _rx) = std::sync::mpsc::channel();
        let _ = self.ctl.send((Ctl::Stop, tx));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ── The daemon ──

type Props = HashMap<String, OwnedValue>;
type Interfaces = HashMap<String, Props>;

fn v<'a>(x: impl Into<Value<'a>>) -> OwnedValue {
    OwnedValue::try_from(x.into()).unwrap()
}

fn path_of(p: &str) -> OwnedValue {
    v(ObjectPath::try_from(p.to_string()).unwrap())
}

enum Notify {
    Socket(OwnedFd),
    Signals,
}

struct Link {
    air: BleAir,
    mtu: u16,
    /// The ATT response being waited for.
    answer: Option<oneshot::Sender<Vec<u8>>>,
    turn: Rc<AsyncMutex<()>>,
    /// Characteristic path → value handle.
    handles: HashMap<String, u16>,
    notify: Option<(String, Notify)>,
}

struct Daemon {
    conn: zbus::Connection,
    w: Arc<Mutex<World>>,
    up: RefCell<bool>,
    objects: RefCell<HashMap<String, Interfaces>>,
    links: RefCell<HashMap<String, Link>>,
    /// Connect calls under way, by device path: dropped to cancel.
    pending: RefCell<HashMap<String, oneshot::Sender<()>>>,
    events: mpsc::UnboundedSender<(String, BleEvent)>,
}

type Reply<T> = Result<T, (String, String)>;

fn fail<T>(name: &str, text: &str) -> Reply<T> {
    Err((format!("org.bluez.Error.{name}"), text.to_string()))
}

async fn serve(address: String, w: Arc<Mutex<World>>, mut ctl: mpsc::UnboundedReceiver<(Ctl, std::sync::mpsc::Sender<()>)>, ready: std::sync::mpsc::Sender<()>) {
    let conn = zbus::connection::Builder::address(address.as_str()).unwrap().max_queued(4096).build().await.expect("private bus");
    let mut calls = zbus::MessageStream::from(&conn);
    let (events, mut happened) = mpsc::unbounded_channel();
    let d = Rc::new(Daemon {
        conn,
        w,
        up: RefCell::new(false),
        objects: RefCell::default(),
        links: RefCell::default(),
        pending: RefCell::default(),
        events,
    });
    d.start().await;
    let _ = ready.send(());
    let mut advert = tokio::time::interval(Duration::from_millis(20));
    advert.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut beat = 0i16;
    loop {
        tokio::select! {
            m = calls.next() => {
                let Some(Ok(m)) = m else { return };
                if m.message_type() == zbus::message::Type::MethodCall {
                    tokio::task::spawn_local(Rc::clone(&d).method(m));
                }
            }
            e = happened.recv() => {
                let Some((dev, e)) = e else { return };
                d.event(&dev, e).await;
            }
            _ = advert.tick() => {
                beat = (beat + 1) % 3;
                d.advertise(beat).await;
            }
            c = ctl.recv() => {
                let Some((c, done)) = c else { return };
                match c {
                    Ctl::Stop => {
                        d.stop().await;
                        return;
                    }
                    Ctl::Power(on) => {
                        d.w.lock().unwrap().adapter = Some(on);
                        if !on {
                            d.radio_off().await;
                        }
                        d.set(HCI, "org.bluez.Adapter1", vec![("Powered", v(on))]).await;
                    }
                    Ctl::Adapter(there) => {
                        d.w.lock().unwrap().adapter = there.then_some(true);
                        if there {
                            d.add_adapter().await;
                        } else {
                            d.radio_off().await;
                            let all: Vec<String> = d.objects.borrow().keys().filter(|p| p.starts_with(HCI)).cloned().collect();
                            for p in all {
                                d.remove(&p).await;
                            }
                        }
                    }
                    Ctl::Daemon(true) => d.start().await,
                    Ctl::Daemon(false) => d.stop().await,
                    Ctl::Forget => {
                        let idle: Vec<String> = d.objects.borrow().iter().filter(|(p, i)| i.contains_key("org.bluez.Device1") && !d.links.borrow().contains_key(*p)).map(|(p, _)| p.clone()).collect();
                        for p in idle {
                            d.remove_device(&p).await;
                        }
                    }
                }
                let _ = done.send(());
            }
        }
    }
}

impl Daemon {
    async fn start(&self) {
        *self.up.borrow_mut() = true;
        self.objects.borrow_mut().insert("/org/bluez".into(), HashMap::from([("org.bluez.AgentManager1".to_string(), Props::new())]));
        self.add_adapter().await;
        self.conn.request_name("org.bluez").await.expect("own org.bluez");
    }

    async fn stop(&self) {
        *self.up.borrow_mut() = false;
        self.radio_off().await;
        let _ = self.conn.release_name("org.bluez").await;
        self.objects.borrow_mut().clear();
    }

    async fn add_adapter(&self) {
        let Some(on) = self.w.lock().unwrap().adapter else { return };
        let p = Props::from([("Address".into(), v("00:1A:7D:DA:71:13")), ("Powered".into(), v(on)), ("Discovering".into(), v(false))]);
        self.add(HCI, HashMap::from([("org.bluez.Adapter1".to_string(), p)])).await;
    }

    async fn radio_off(&self) {
        self.w.lock().unwrap().sessions.clear();
        self.pending.borrow_mut().clear();
        let all: Vec<BleAir> = self.links.borrow().values().map(|l| l.air.clone()).collect();
        for a in all {
            a.drop_link();
        }
        let devs: Vec<String> = self.links.borrow().keys().cloned().collect();
        for dev in devs {
            self.event(&dev, BleEvent::Down).await;
        }
    }

    async fn signal<B: serde::Serialize + zbus::zvariant::DynamicType>(&self, path: &str, iface: &str, name: &str, body: &B) {
        let _ = self.conn.emit_signal(None::<&str>, path, iface, name, body).await;
    }

    async fn add(&self, path: &str, ifaces: Interfaces) {
        let copy: Interfaces = ifaces.iter().map(|(k, p)| (k.clone(), p.iter().map(|(k, x)| (k.clone(), x.try_clone().unwrap())).collect())).collect();
        self.objects.borrow_mut().insert(path.into(), ifaces);
        self.signal("/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded", &(ObjectPath::try_from(path).unwrap(), copy)).await;
    }

    async fn remove(&self, path: &str) {
        let Some(i) = self.objects.borrow_mut().remove(path) else { return };
        let names: Vec<String> = i.into_keys().collect();
        self.signal("/", "org.freedesktop.DBus.ObjectManager", "InterfacesRemoved", &(ObjectPath::try_from(path).unwrap(), names)).await;
    }

    async fn remove_device(&self, dev: &str) {
        let mut under: Vec<String> = self.objects.borrow().keys().filter(|p| p.starts_with(&format!("{dev}/"))).cloned().collect();
        under.sort_by(|a, b| b.cmp(a));
        for p in under {
            self.remove(&p).await;
        }
        self.remove(dev).await;
    }

    async fn set(&self, path: &str, iface: &str, changed: Vec<(&str, OwnedValue)>) {
        let map: Props = changed.into_iter().map(|(k, x)| (k.to_string(), x)).collect();
        {
            let mut o = self.objects.borrow_mut();
            let Some(p) = o.get_mut(path).and_then(|i| i.get_mut(iface)) else { return };
            for (k, x) in &map {
                p.insert(k.clone(), x.try_clone().unwrap());
            }
        }
        self.signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged", &(iface, map, Vec::<String>::new())).await;
    }

    fn device_path(address: &str) -> String {
        format!("{HCI}/dev_{}", address.replace(':', "_"))
    }

    /// One advertising interval: what BlueZ does with what it hears.
    async fn advertise(&self, beat: i16) {
        let heard: Vec<(String, String, Vec<String>, i16)> = {
            let w = self.w.lock().unwrap();
            if !*self.up.borrow() || w.sessions.is_empty() || w.adapter != Some(true) {
                return;
            }
            let wanted = w.filter.as_ref().and_then(|f| f.get("UUIDs")).and_then(|u| u.try_clone().ok()).and_then(|u| Vec::<String>::try_from(u).ok()).unwrap_or_default();
            w.air
                .iter()
                .filter(|a| !a.away)
                .filter_map(|a| {
                    let (name, uuids) = match &a.air {
                        Some(air) => {
                            let ad = air.advert()?;
                            (ad.name.unwrap_or_default(), ad.uuids)
                        }
                        None => (a.name.clone(), a.uuids.clone()),
                    };
                    // Another program's wider filter lets others through: BlueZ merges them.
                    let ours = wanted.is_empty() || uuids.iter().any(|u| wanted.contains(u)) || a.air.is_none();
                    ours.then(|| (a.address.clone(), name, uuids, a.rssi + beat))
                })
                .collect()
        };
        for (address, name, uuids, rssi) in heard {
            let path = Daemon::device_path(&address);
            if self.links.borrow().contains_key(&path) {
                continue;
            }
            let known = self.objects.borrow().contains_key(&path);
            if known {
                self.set(&path, "org.bluez.Device1", vec![("RSSI", v(rssi)), ("Name", v(name.clone())), ("Alias", v(name))]).await;
            } else {
                let p = Props::from([
                    ("Address".into(), v(address.clone())),
                    ("AddressType".into(), v("random")),
                    ("Adapter".into(), path_of(HCI)),
                    ("Name".into(), v(name.clone())),
                    ("Alias".into(), v(name)),
                    ("UUIDs".into(), v(uuids)),
                    ("RSSI".into(), v(rssi)),
                    ("Paired".into(), v(false)),
                    ("Trusted".into(), v(false)),
                    ("Connected".into(), v(false)),
                    ("ServicesResolved".into(), v(false)),
                ]);
                self.add(&path, HashMap::from([("org.bluez.Device1".to_string(), p)])).await;
            }
        }
    }

    // ── The link ──

    async fn event(&self, dev: &str, e: BleEvent) {
        match e {
            BleEvent::Att(pdu) if pdu.first() == Some(&0x1B) && pdu.len() >= 3 => {
                let h = u16::from_le_bytes([pdu[1], pdu[2]]);
                let delay = self.w.lock().unwrap().knobs.notify_delay;
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let signal = {
                    let links = self.links.borrow();
                    let Some(l) = links.get(dev) else { return };
                    match &l.notify {
                        Some((p, n)) if l.handles.get(p) == Some(&h) => match n {
                            Notify::Socket(fd) => {
                                unsafe { libc::send(fd.as_raw_fd(), pdu[3..].as_ptr().cast(), pdu.len() - 3, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
                                None
                            }
                            Notify::Signals => Some(p.clone()),
                        },
                        _ => None,
                    }
                };
                if let Some(p) = signal {
                    self.set(&p, "org.bluez.GattCharacteristic1", vec![("Value", v(pdu[3..].to_vec()))]).await;
                }
            }
            BleEvent::Att(pdu) => {
                if let Some(tx) = self.links.borrow_mut().get_mut(dev).and_then(|l| l.answer.take()) {
                    let _ = tx.send(pdu);
                }
            }
            BleEvent::Down => {
                if self.links.borrow_mut().remove(dev).is_none() {
                    return;
                }
                self.signal(dev, "org.bluez.Device1", "Disconnected", &("org.bluez.Reason.Remote", "Connection terminated by remote user")).await;
                self.set(dev, "org.bluez.Device1", vec![("ServicesResolved", v(false)), ("Connected", v(false))]).await;
            }
        }
    }

    /// One ATT request and its answer.
    async fn att(&self, dev: &str, pdu: Vec<u8>) -> Reply<Vec<u8>> {
        let gone = || fail("Failed", "Not connected");
        let Some(turn) = self.links.borrow().get(dev).map(|l| Rc::clone(&l.turn)) else { return gone() };
        let _turn = turn.lock().await;
        let (tx, rx) = oneshot::channel();
        {
            let mut links = self.links.borrow_mut();
            let Some(l) = links.get_mut(dev) else { return gone() };
            l.answer = Some(tx);
            l.air.att(pdu);
        }
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(r)) => Ok(r),
            _ => gone(),
        }
    }

    async fn connect(self: &Rc<Self>, dev: &str) -> Reply<()> {
        if self.w.lock().unwrap().adapter != Some(true) {
            return fail("NotReady", "Resource Not Ready");
        }
        if self.links.borrow().contains_key(dev) {
            return fail("AlreadyConnected", "Already Connected");
        }
        if self.pending.borrow().contains_key(dev) {
            return fail("InProgress", "In Progress");
        }
        if let Some((n, t)) = self.w.lock().unwrap().knobs.connect_errors.pop_front() {
            return fail(n, t);
        }
        let (cancel, mut cancelled) = oneshot::channel();
        self.pending.borrow_mut().insert(dev.into(), cancel);
        // The kernel waits for the device's next advertisement.
        let end = Instant::now() + Duration::from_secs(20);
        let air = loop {
            let found = self.w.lock().unwrap().air.iter().find(|a| !a.away && Daemon::device_path(&a.address) == dev).and_then(|a| a.air.clone());
            if let Some(air) = found {
                let (tx, d) = (self.events.clone(), dev.to_string());
                if air.connect(Box::new(move |e| {
                    let _ = tx.send((d.clone(), e));
                })) {
                    break air;
                }
            }
            tokio::select! {
                _ = &mut cancelled => return fail("Failed", "le-connection-abort-by-local"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if Instant::now() > end {
                self.pending.borrow_mut().remove(dev);
                return fail("Failed", "le-connection-abort-by-local");
            }
        };
        self.pending.borrow_mut().remove(dev);
        self.links.borrow_mut().insert(
            dev.into(),
            Link { air, mtu: 23, answer: None, turn: Rc::default(), handles: HashMap::new(), notify: None },
        );
        let me = Rc::clone(self);
        let d = dev.to_string();
        let first = self.w.lock().unwrap().knobs.reply_first;
        if first {
            tokio::task::spawn_local(async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                me.up_and_browse(&d).await;
            });
        } else {
            self.set(dev, "org.bluez.Device1", vec![("Connected", v(true))]).await;
            tokio::task::spawn_local(async move { me.browse(&d).await });
        }
        Ok(())
    }

    async fn up_and_browse(&self, dev: &str) {
        self.set(dev, "org.bluez.Device1", vec![("Connected", v(true))]).await;
        self.browse(dev).await;
    }

    /// Exchange MTU, then the services and characteristics, as BlueZ's GATT client reads them.
    async fn browse(&self, dev: &str) {
        let (early, never, mtu, stale) = {
            let mut w = self.w.lock().unwrap();
            let early = w.knobs.drop_early > 0;
            w.knobs.drop_early = w.knobs.drop_early.saturating_sub(1);
            (early, w.knobs.never_resolved, w.knobs.mtu, w.knobs.stale_services)
        };
        if early {
            let air = self.links.borrow().get(dev).map(|l| l.air.clone());
            if let Some(a) = air {
                a.drop_link();
            }
            return;
        }
        if never {
            return;
        }
        if mtu > 23 {
            let Ok(r) = self.att(dev, [&[0x02u8][..], &mtu.to_le_bytes()].concat()).await else { return };
            assert_eq!(r[0], 0x03, "Exchange MTU");
            let theirs = u16::from_le_bytes([r[1], r[2]]);
            if let Some(l) = self.links.borrow_mut().get_mut(dev) {
                l.mtu = theirs.min(mtu).max(23);
            }
        }
        // Read By Group Type, primary services: 128-bit ones come alone.
        let (mut at, mut service) = (1u16, None);
        while at != 0 {
            let q = [&[0x10u8][..], &at.to_le_bytes(), &0xFFFFu16.to_le_bytes(), &0x2800u16.to_le_bytes()].concat();
            let Ok(r) = self.att(dev, q).await else { return };
            if r[0] != 0x11 {
                break;
            }
            let each = r[1] as usize;
            for g in r[2..].chunks_exact(each) {
                let (s, e) = (u16::from_le_bytes([g[0], g[1]]), u16::from_le_bytes([g[2], g[3]]));
                if each == 20 && uuid_text(&g[4..20]) == SERVICE_UUID {
                    service = Some((s, e));
                }
                at = e.wrapping_add(1);
            }
        }
        let (s, e) = service.expect("the firmware's control service");
        let base = format!("{dev}/service{s:04x}");
        let mut chars = Vec::new();
        let mut at = s;
        loop {
            // Read By Type, characteristic declarations.
            let q = [&[0x08u8][..], &at.to_le_bytes(), &e.to_le_bytes(), &0x2803u16.to_le_bytes()].concat();
            let Ok(r) = self.att(dev, q).await else { return };
            if r[0] != 0x09 {
                break;
            }
            let each = r[1] as usize;
            for c in r[2..].chunks_exact(each) {
                let decl = u16::from_le_bytes([c[0], c[1]]);
                chars.push((decl, c[2], u16::from_le_bytes([c[3], c[4]]), uuid_text(&c[5..21])));
                at = decl + 1;
            }
        }
        let have = self.objects.borrow().contains_key(&base);
        if !have {
            let p = Props::from([("UUID".into(), v(SERVICE_UUID)), ("Device".into(), path_of(dev)), ("Primary".into(), v(true))]);
            self.add(&base, HashMap::from([("org.bluez.GattService1".to_string(), p)])).await;
        }
        for (decl, props, value, uuid) in chars {
            let path = format!("{base}/char{decl:04x}");
            let mtu = {
                let mut links = self.links.borrow_mut();
                let Some(l) = links.get_mut(dev) else { return };
                l.handles.insert(path.clone(), value);
                l.mtu
            };
            if have {
                self.set(&path, "org.bluez.GattCharacteristic1", vec![("MTU", v(mtu))]).await;
                continue;
            }
            let mut flags = Vec::new();
            for (bit, name) in [(0x02, "read"), (0x04, "write-without-response"), (0x08, "write"), (0x10, "notify"), (0x20, "indicate")] {
                if props & bit != 0 {
                    flags.push(name);
                }
            }
            let uuid = if stale { uuid.replace("dcdd93", "dcdd00") } else { uuid };
            let p = Props::from([
                ("UUID".into(), v(uuid)),
                ("Service".into(), path_of(&base)),
                ("Flags".into(), v(flags)),
                ("MTU".into(), v(mtu)),
                ("Notifying".into(), v(false)),
            ]);
            self.add(&path, HashMap::from([("org.bluez.GattCharacteristic1".to_string(), p)])).await;
        }
        self.set(dev, "org.bluez.Device1", vec![("ServicesResolved", v(true))]).await;
    }

    /// The device of a characteristic path, and its value handle.
    fn characteristic(&self, path: &str) -> Reply<(String, u16)> {
        let dev = path.split("/service").next().unwrap_or_default().to_string();
        match self.links.borrow().get(&dev).and_then(|l| l.handles.get(path).copied()) {
            Some(h) => Ok((dev, h)),
            None => fail("Failed", "Not connected"),
        }
    }

    async fn subscribe(&self, path: &str, how: Notify) -> Reply<u16> {
        let (dev, h) = self.characteristic(path)?;
        let r = self.att(&dev, [&[0x12u8][..], &(h + 1).to_le_bytes(), &[1, 0]].concat()).await?;
        if r[0] != 0x13 {
            return fail("Failed", "Failed to subscribe");
        }
        let mut links = self.links.borrow_mut();
        let Some(l) = links.get_mut(&dev) else { return fail("Failed", "Not connected") };
        l.notify = Some((path.into(), how));
        Ok(l.mtu)
    }

    // ── Method calls ──

    async fn method(self: Rc<Self>, m: zbus::Message) {
        let h = m.header();
        let (path, iface, name) = (
            h.path().map(|p| p.to_string()).unwrap_or_default(),
            h.interface().map(|i| i.to_string()).unwrap_or_default(),
            h.member().map(|i| i.to_string()).unwrap_or_default(),
        );
        let sender = h.sender().map(|s| s.to_string()).unwrap_or_default();
        if !*self.up.borrow() {
            let _ = self.conn.reply_error(&h, "org.freedesktop.DBus.Error.ServiceUnknown", &"not running").await;
            return;
        }
        let short = iface.rsplit('.').next().unwrap_or_default();
        self.w.lock().unwrap().calls.push(format!("{short}.{name}"));
        assert!(
            m.primary_header().flags().contains(zbus::message::Flags::NoAutoStart),
            "{iface}.{name} could start bluetoothd"
        );
        if !self.objects.borrow().contains_key(&path) && path != "/" {
            let _ = self.conn.reply_error(&h, "org.freedesktop.DBus.Error.UnknownObject", &format!("no object {path}")).await;
            return;
        }
        let r: Reply<()> = match (short, name.as_str()) {
            ("ObjectManager", "GetManagedObjects") => {
                let all: HashMap<OwnedObjectPath, Interfaces> = self
                    .objects
                    .borrow()
                    .iter()
                    .map(|(p, i)| {
                        let i = i.iter().map(|(k, p)| (k.clone(), p.iter().map(|(k, x)| (k.clone(), x.try_clone().unwrap())).collect())).collect();
                        (OwnedObjectPath::try_from(p.clone()).unwrap(), i)
                    })
                    .collect();
                let _ = self.conn.reply(&h, &(all,)).await;
                return;
            }
            ("Adapter1", "SetDiscoveryFilter") => {
                let (f,) = m.body().deserialize::<(HashMap<String, OwnedValue>,)>().unwrap();
                self.w.lock().unwrap().filter = Some(f);
                Ok(())
            }
            ("Adapter1", "StartDiscovery") => {
                let mut w = self.w.lock().unwrap();
                if w.adapter != Some(true) {
                    fail("NotReady", "Resource Not Ready")
                } else if !w.sessions.insert(sender) {
                    fail("InProgress", "Operation already in progress")
                } else {
                    Ok(())
                }
            }
            ("Adapter1", "StopDiscovery") => {
                let had = self.w.lock().unwrap().sessions.remove(&sender);
                if had { Ok(()) } else { fail("Failed", "No discovery started") }
            }
            ("Adapter1", "RemoveDevice") => {
                let (p,) = m.body().deserialize::<(OwnedObjectPath,)>().unwrap();
                let p = p.to_string();
                if self.objects.borrow().contains_key(&p) {
                    let air = self.links.borrow().get(&p).map(|l| l.air.clone());
                    if let Some(a) = air {
                        a.drop_link();
                        self.event(&p, BleEvent::Down).await;
                    }
                    self.w.lock().unwrap().knobs.stale_services = false;
                    self.remove_device(&p).await;
                    Ok(())
                } else {
                    fail("DoesNotExist", "Does Not Exist")
                }
            }
            ("Device1", "Connect") => self.connect(&path).await,
            ("Device1", "Disconnect") => {
                let pending = self.pending.borrow_mut().remove(&path).is_some();
                let air = self.links.borrow().get(&path).map(|l| l.air.clone());
                match air {
                    Some(a) => {
                        a.drop_link();
                        self.event(&path, BleEvent::Down).await;
                        Ok(())
                    }
                    None if pending => Ok(()),
                    None => fail("NotConnected", "Not Connected"),
                }
            }
            ("GattCharacteristic1", "AcquireNotify") => {
                let forced = self.w.lock().unwrap().knobs.acquire_error;
                if let Some((n, t)) = forced {
                    fail(n, t)
                } else {
                    let mut fds = [0i32; 2];
                    let ok = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) };
                    assert_eq!(ok, 0);
                    // SAFETY: both ends are new and owned here.
                    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
                    match self.subscribe(&path, Notify::Socket(ours)).await {
                        Ok(mtu) => {
                            let _ = self.conn.reply(&h, &(zbus::zvariant::OwnedFd::from(theirs), mtu)).await;
                            return;
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            ("GattCharacteristic1", "StartNotify") => self.subscribe(&path, Notify::Signals).await.map(|_| ()),
            ("GattCharacteristic1", "WriteValue") => {
                let (value, opts) = m.body().deserialize::<(Vec<u8>, HashMap<String, OwnedValue>)>().unwrap();
                let how = opts.get("type").and_then(|t| t.downcast_ref::<&str>().ok().map(str::to_string)).unwrap_or_default();
                self.write(&path, value, how).await
            }
            _ => Err(("org.freedesktop.DBus.Error.UnknownMethod".into(), format!("{iface}.{name}"))),
        };
        let _ = match r {
            Ok(()) => self.conn.reply(&h, &()).await,
            Err((n, t)) => self.conn.reply_error(&h, n.as_str(), &t).await,
        };
    }

    async fn write(&self, path: &str, value: Vec<u8>, how: String) -> Reply<()> {
        if let Some((n, t)) = self.w.lock().unwrap().knobs.write_errors.pop_front() {
            return fail(n, t);
        }
        let (dev, h) = self.characteristic(path)?;
        let (air, mtu) = {
            let links = self.links.borrow();
            let l = &links[&dev];
            (l.air.clone(), l.mtu)
        };
        self.w.lock().unwrap().writes.push((value.len(), how.clone()));
        if value.len() > mtu as usize - 3 {
            // BlueZ queues it all the same; ATT cannot carry it.
            self.w.lock().unwrap().oversize += 1;
            return Ok(());
        }
        let pdu = |op: u8| [&[op][..], &h.to_le_bytes(), &value].concat();
        if how == "command" {
            air.att(pdu(0x52));
            return Ok(());
        }
        let r = self.att(&dev, pdu(0x12)).await?;
        if r[0] == 0x13 { Ok(()) } else { fail("Failed", "Operation failed with ATT error") }
    }
}

fn uuid_text(le: &[u8]) -> String {
    let h: String = le.iter().rev().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}
