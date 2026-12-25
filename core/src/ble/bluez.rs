//! [`Central`] over BlueZ's D-Bus API (`org.bluez` on the system bus).
//!
//! One thread with its own small runtime owns the bus connection and a model
//! of BlueZ's objects, kept by ObjectManager and PropertiesChanged signals.
//!
//! - **Never starts bluetoothd**: every call carries NO_AUTO_START, and the
//!   daemon is noticed when it comes and goes (NameOwnerChanged). No bus, no
//!   daemon and no adapter all read as [`RadioState::Unsupported`].
//! - **Changes nothing on the computer**: it does not pair, trust, or switch
//!   an adapter on. It removes a device object (`RemoveDevice`) only for the
//!   DSPi it is connecting to, once, when BlueZ's cached services or key for
//!   it are stale.
//! - **Scanning**: `SetDiscoveryFilter` with our service UUID, LE only, and an
//!   RSSI floor of −127, which makes BlueZ report each change of signal rather
//!   than only large ones. BlueZ merges the filters of all its clients, so each
//!   device is checked here too. A device object BlueZ kept from before is not
//!   a sighting; a signal strength is.
//! - **Connecting**: find the device object (scan if there is none), `Connect`,
//!   wait for `ServicesResolved`, `AcquireNotify` on the reply characteristic
//!   (a socket, one packet per notification; `StartNotify` where that is
//!   refused). A connection attempt BlueZ gives up is tried again until the
//!   time is up. `Disconnect` also cancels an attempt under way.
//! - **Writes** are `WriteValue` with type "command" (without response), in
//!   order, one at a time; BlueZ does not check their length, so the caller
//!   keeps to MTU − 3. The last fragment of BYE goes as "request", which
//!   answers once the device has it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use zbus::zvariant::{OwnedValue, Value};

use super::central::{Central, CentralEvent, CentralSink, Path, PathEvent, PathSink, RadioState, Sighting};
use super::{framing, COMMAND_UUID, REPLY_UUID, SERVICE_UUID};

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// A call that should be answered at once.
const CALL: Duration = Duration::from_secs(5);
/// Pause before a scan or a connection is tried again.
const SCAN_RETRY: Duration = Duration::from_secs(2);
const CONNECT_RETRY: Duration = Duration::from_millis(300);
/// How long a disconnect may take before it is left to BlueZ.
const DISCONNECT: Duration = Duration::from_secs(2);

/// Which bus BlueZ is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bus {
    System,
    /// A D-Bus address, for tests.
    Address(String),
}

impl Bus {
    /// The system bus, or the address in `DSPI_BLUEZ_BUS` (to run the whole
    /// app against a stand-in for BlueZ).
    pub fn configured() -> Bus {
        match std::env::var("DSPI_BLUEZ_BUS") {
            Ok(a) if !a.is_empty() => Bus::Address(a),
            _ => Bus::System,
        }
    }
}

type Props = HashMap<String, OwnedValue>;
type Interfaces = HashMap<String, Props>;

enum Cmd {
    Scan(bool),
    Connect { id: u64, address: String, timeout: Duration, events: PathSink },
    Write { id: u64, job: WriteJob },
    Cancel(u64),
    Stop,
}

struct WriteJob {
    fragments: Vec<Vec<u8>>,
    confirmed: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for WriteJob {
    /// However the job ends, whoever waits for it is let go.
    fn drop(&mut self) {
        if let Some(done) = self.confirmed.take() {
            done();
        }
    }
}

pub struct BluezCentral {
    tx: mpsc::UnboundedSender<Cmd>,
    state: Arc<Mutex<RadioState>>,
    next: AtomicU64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BluezCentral {
    /// Connects to the bus on its own thread; `sink` hears the radio state
    /// as soon as it is known.
    pub fn new(bus: Bus, sink: CentralSink) -> BluezCentral {
        let (tx, rx) = mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(RadioState::Unknown));
        let st = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("ble bluez".into())
            .spawn(move || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => {
                    let local = tokio::task::LocalSet::new();
                    local.block_on(&rt, run(bus, sink, st, rx));
                }
                Err(e) => {
                    log::warn!("[BLE] no runtime: {e}");
                    *st.lock().unwrap() = RadioState::Unsupported;
                    sink(CentralEvent::State(RadioState::Unsupported));
                }
            })
            .map_err(|e| log::warn!("[BLE] no thread: {e}"))
            .ok();
        BluezCentral { tx, state, next: AtomicU64::new(1), thread }
    }
}

impl Drop for BluezCentral {
    /// Disconnects what is connected, bounded.
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(t) = self.thread.take() {
            // The last handle may go on the central's own thread (a sink).
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }
}

impl Central for BluezCentral {
    fn state(&self) -> RadioState {
        *self.state.lock().unwrap()
    }

    fn start_scan(&self) {
        let _ = self.tx.send(Cmd::Scan(true));
    }

    fn stop_scan(&self) {
        let _ = self.tx.send(Cmd::Scan(false));
    }

    fn connect(&self, address: &str, timeout: Duration, events: PathSink) -> Option<Box<dyn Path>> {
        // Unknown: the bus is still being asked; the attempt waits for it.
        if !matches!(self.state(), RadioState::PoweredOn | RadioState::Unknown) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.tx.send(Cmd::Connect { id, address: address.to_string(), timeout, events }).ok()?;
        Some(Box::new(BluezPath { id, tx: self.tx.clone() }))
    }
}

struct BluezPath {
    id: u64,
    tx: mpsc::UnboundedSender<Cmd>,
}

impl Path for BluezPath {
    fn write(&self, fragments: Vec<Vec<u8>>, confirmed: Option<Box<dyn FnOnce() + Send>>) {
        let _ = self.tx.send(Cmd::Write { id: self.id, job: WriteJob { fragments, confirmed } });
    }

    fn cancel(&self) {
        let _ = self.tx.send(Cmd::Cancel(self.id));
    }
}

impl Drop for BluezPath {
    fn drop(&mut self) {
        self.cancel();
    }
}

// ── D-Bus calls ──

#[derive(Debug, Clone)]
struct CallError {
    /// `org.bluez.Error.Failed`, or empty for a failure on this side.
    name: String,
    text: String,
}

impl CallError {
    fn local(text: impl Into<String>) -> CallError {
        CallError { name: String::new(), text: text.into() }
    }

    fn is(&self, short: &str) -> bool {
        self.name.rsplit('.').next() == Some(short)
    }

    fn denied(&self) -> bool {
        self.name == "org.freedesktop.DBus.Error.AccessDenied"
    }

    /// The object went away under the call.
    fn gone(&self) -> bool {
        ["UnknownObject", "UnknownMethod", "UnknownInterface", "DoesNotExist"].iter().any(|n| self.is(n))
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.name.is_empty(), self.text.is_empty()) {
            (true, _) => write!(f, "{}", self.text),
            (false, true) => write!(f, "{}", self.name),
            (false, false) => write!(f, "{} ({})", self.text, self.name),
        }
    }
}

impl From<zbus::Error> for CallError {
    fn from(e: zbus::Error) -> CallError {
        match e {
            zbus::Error::MethodError(name, text, _) => CallError { name: name.to_string(), text: text.unwrap_or_default() },
            e => CallError::local(e.to_string()),
        }
    }
}

async fn call<B, R>(conn: &zbus::Connection, path: &str, iface: &str, method: &str, body: &B, within: Duration) -> Result<R, CallError>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let go = async {
        let p: zbus::Proxy = zbus::proxy::Builder::new(conn)
            .destination(BLUEZ)?
            .path(path)?
            .interface(iface)?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        p.call_with_flags(method, zbus::proxy::MethodFlags::NoAutoStart.into(), body).await
    };
    match tokio::time::timeout(within, go).await {
        Ok(Ok(Some(r))) => Ok(r),
        Ok(Ok(None)) => Err(CallError::local("no reply asked for")),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(CallError::local(format!("{method}: no answer"))),
    }
}

// ── BlueZ's objects ──

#[derive(Default)]
struct Model {
    /// bluetoothd's bus name while it runs.
    owner: Option<String>,
    /// Counts the daemon's comings and goings: sessions of an older one are gone.
    epoch: u64,
    /// The bus does not let this process talk to BlueZ.
    denied: bool,
    asked: bool,
    objects: HashMap<String, Interfaces>,
    /// `StartNotify` values not yet read, by characteristic.
    values: HashMap<String, Vec<Vec<u8>>>,
    /// Why a device disconnected (`Device1.Disconnected`).
    reasons: HashMap<String, String>,
}

fn text(p: &Props, key: &str) -> Option<String> {
    p.get(key).and_then(|v| v.downcast_ref::<&str>().ok().map(str::to_string))
}

fn flag(p: &Props, key: &str) -> bool {
    p.get(key).and_then(|v| v.downcast_ref::<bool>().ok()).unwrap_or(false)
}

fn offers_service(p: &Props) -> bool {
    let Some(v) = p.get("UUIDs") else { return false };
    let Ok(a) = v.downcast_ref::<zbus::zvariant::Array>() else { return false };
    a.iter().any(|u| u.downcast_ref::<&str>().is_ok_and(|u| u.eq_ignore_ascii_case(SERVICE_UUID)))
}

impl Model {
    fn get(&self, path: &str, iface: &str) -> Option<&Props> {
        self.objects.get(path)?.get(iface)
    }

    /// The first adapter that is on.
    fn adapter(&self) -> Option<String> {
        let mut on: Vec<&String> = self.objects.iter().filter(|(_, i)| i.get(ADAPTER).is_some_and(|a| flag(a, "Powered"))).map(|(p, _)| p).collect();
        on.sort();
        on.first().map(|p| p.to_string())
    }

    fn radio(&self) -> RadioState {
        if !self.asked {
            RadioState::Unknown
        } else if self.denied {
            RadioState::Unauthorized
        } else if self.adapter().is_some() {
            RadioState::PoweredOn
        } else if self.objects.values().any(|i| i.contains_key(ADAPTER)) {
            RadioState::PoweredOff
        } else {
            RadioState::Unsupported
        }
    }

    /// The object of `address` on the adapter in use.
    fn device(&self, address: &str) -> Option<String> {
        let adapter = format!("{}/", self.adapter()?);
        self.objects
            .iter()
            .find(|(p, i)| p.starts_with(&adapter) && i.get(DEVICE).and_then(|d| text(d, "Address")).is_some_and(|a| a.eq_ignore_ascii_case(address)))
            .map(|(p, _)| p.clone())
    }

    fn device_flag(&self, dev: &str, key: &str) -> bool {
        self.get(dev, DEVICE).is_some_and(|d| flag(d, key))
    }

    fn characteristic(&self, dev: &str, uuid: &str) -> Option<String> {
        let under = format!("{dev}/");
        self.objects
            .iter()
            .find(|(p, i)| p.starts_with(&under) && i.get(CHARACTERISTIC).and_then(|c| text(c, "UUID")).is_some_and(|u| u.eq_ignore_ascii_case(uuid)))
            .map(|(p, _)| p.clone())
    }

    fn sighting(&self, path: &str, changed: &Props) -> Option<Sighting> {
        let rssi = changed.get("RSSI")?.downcast_ref::<i16>().ok()?;
        let d = self.get(path, DEVICE)?;
        if !offers_service(d) {
            return None;
        }
        Some(Sighting { address: text(d, "Address")?.to_ascii_uppercase(), name: text(d, "Name"), rssi, at: Instant::now() })
    }
}

struct Shared {
    conn: RefCell<Option<zbus::Connection>>,
    model: RefCell<Model>,
    /// Bumped on every change of the model or of what is wanted.
    version: watch::Sender<u64>,
    sink: CentralSink,
    state: Arc<Mutex<RadioState>>,
    want_scan: Cell<bool>,
    /// Connections being made: the caller's scan waits for them.
    connecting: Cell<usize>,
    /// Connections waiting for BlueZ to find their device.
    finding: Cell<usize>,
    /// One connection per address at a time, its disconnect included.
    busy: RefCell<HashMap<String, Rc<AsyncMutex<()>>>>,
}

/// Counts up while it lives.
struct Count<'a>(&'a Shared, &'a Cell<usize>);

impl<'a> Count<'a> {
    fn new(sh: &'a Shared, c: &'a Cell<usize>) -> Count<'a> {
        c.set(c.get() + 1);
        sh.bump();
        Count(sh, c)
    }
}

impl Drop for Count<'_> {
    fn drop(&mut self) {
        self.1.set(self.1.get() - 1);
        self.0.bump();
    }
}

impl Shared {
    fn bump(&self) {
        self.version.send_modify(|v| *v += 1);
    }

    /// After the model changed: tell the waiters, and the owner if the radio did.
    fn changed(&self) {
        let now = self.model.borrow().radio();
        let news = {
            let mut s = self.state.lock().unwrap();
            std::mem::replace(&mut *s, now) != now
        };
        self.bump();
        if news {
            log::info!("[BLE] Bluetooth: {now:?}");
            (self.sink)(CentralEvent::State(now));
        }
    }

    async fn call<B, R>(&self, path: &str, iface: &str, method: &str, body: &B, within: Duration) -> Result<R, CallError>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
    {
        let conn = self.conn.borrow().clone().ok_or_else(|| CallError::local("no connection to the bus"))?;
        let r = call(&conn, path, iface, method, body, within).await;
        if r.as_ref().is_err_and(|e: &CallError| e.denied()) {
            self.model.borrow_mut().denied = true;
            self.changed();
        }
        r
    }

    /// Wait until `f` gives an answer about the model.
    async fn until<R>(&self, mut f: impl FnMut(&Model) -> Option<R>) -> R {
        let mut v = self.version.subscribe();
        loop {
            v.borrow_and_update();
            if let Some(r) = f(&self.model.borrow()) {
                return r;
            }
            if v.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// bluetoothd is there (or not): read its objects.
    async fn load(&self, conn: &zbus::Connection, owner: Option<String>) {
        {
            let mut m = self.model.borrow_mut();
            m.epoch += 1;
            m.objects.clear();
            m.values.clear();
            m.denied = false;
            m.asked = owner.is_none();
            m.owner = owner.clone();
        }
        if owner.is_some() {
            type Managed = HashMap<zbus::zvariant::OwnedObjectPath, Interfaces>;
            let r: Result<Managed, CallError> = call(conn, "/", MANAGER, "GetManagedObjects", &(), CALL).await;
            let mut m = self.model.borrow_mut();
            m.asked = true;
            match r {
                Ok(o) => m.objects = o.into_iter().map(|(p, i)| (p.to_string(), i)).collect(),
                Err(e) => {
                    log::info!("[BLE] BlueZ: {e}");
                    m.denied = e.denied();
                }
            }
        }
        self.changed();
    }

    /// One signal from BlueZ applied to the model.
    fn signal(&self, msg: &zbus::Message) {
        let h = msg.header();
        let (Some(path), Some(member)) = (h.path().map(|p| p.to_string()), h.member().map(|m| m.to_string())) else { return };
        {
            let m = self.model.borrow();
            if m.owner.is_none() || h.sender().map(|s| s.as_str()) != m.owner.as_deref() {
                return;
            }
        }
        let iface = h.interface().map(|i| i.to_string()).unwrap_or_default();
        let mut seen = None;
        match (iface.as_str(), member.as_str()) {
            (MANAGER, "InterfacesAdded") => {
                let Ok((path, added)) = msg.body().deserialize::<(zbus::zvariant::OwnedObjectPath, Interfaces)>() else { return };
                let path = path.to_string();
                let mut m = self.model.borrow_mut();
                let device = added.get(DEVICE).map(|d| d.iter().filter(|(k, _)| k.as_str() == "RSSI").filter_map(|(k, v)| Some((k.clone(), v.try_clone().ok()?))).collect::<Props>());
                m.objects.entry(path.clone()).or_default().extend(added);
                seen = device.and_then(|d| m.sighting(&path, &d));
            }
            (MANAGER, "InterfacesRemoved") => {
                let Ok((path, gone)) = msg.body().deserialize::<(zbus::zvariant::OwnedObjectPath, Vec<String>)>() else { return };
                let mut m = self.model.borrow_mut();
                let empty = m.objects.get_mut(path.as_str()).is_some_and(|i| {
                    i.retain(|name, _| !gone.contains(name));
                    i.is_empty()
                });
                if empty {
                    m.objects.remove(path.as_str());
                    m.reasons.remove(path.as_str());
                }
            }
            (PROPERTIES, "PropertiesChanged") => {
                let Ok((of, changed, invalid)) = msg.body().deserialize::<(String, Props, Vec<String>)>() else { return };
                let mut m = self.model.borrow_mut();
                if of == CHARACTERISTIC {
                    if let Some(v) = changed.get("Value").and_then(|v| v.try_clone().ok()).and_then(|v| Vec::<u8>::try_from(v).ok()) {
                        if let Some(q) = m.values.get_mut(&path) {
                            q.push(v);
                        }
                    }
                }
                let has_rssi = of == DEVICE && changed.contains_key("RSSI");
                let rssi: Props = if has_rssi { changed.iter().filter(|(k, _)| k.as_str() == "RSSI").filter_map(|(k, v)| Some((k.clone(), v.try_clone().ok()?))).collect() } else { Props::new() };
                let Some(p) = m.objects.get_mut(&path).and_then(|i| i.get_mut(&of)) else { return };
                p.extend(changed);
                for k in invalid {
                    p.remove(&k);
                }
                if has_rssi {
                    seen = m.sighting(&path, &rssi);
                }
            }
            (DEVICE, "Disconnected") => {
                let why = msg.body().deserialize::<(String, String)>().map(|(reason, text)| if text.is_empty() { reason } else { text }).unwrap_or_default();
                self.model.borrow_mut().reasons.insert(path, why);
                return;
            }
            _ => return,
        }
        self.changed();
        if let Some(s) = seen {
            (self.sink)(CentralEvent::Sighting(s));
        }
    }
}

// ── The thread ──

async fn open_bus(bus: &Bus) -> Result<(zbus::Connection, zbus::MessageStream, Option<String>), String> {
    let go = async {
        let conn = match bus {
            Bus::System => zbus::connection::Builder::system()?,
            Bus::Address(a) => zbus::connection::Builder::address(a.as_str())?,
        }
        .max_queued(1024)
        .build()
        .await?;
        let stream = zbus::MessageStream::from(&conn);
        let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
        // Every signal BlueZ sends (its objects, its devices), and its comings and goings.
        let rules = [
            "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.ObjectManager'",
            "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.Properties',path_namespace='/org/bluez'",
            "type='signal',sender='org.bluez',interface='org.bluez.Device1'",
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.bluez'",
        ];
        for r in rules {
            dbus.add_match_rule(zbus::MatchRule::try_from(r)?).await?;
        }
        let owner = dbus.get_name_owner(BLUEZ.try_into()?).await.ok().map(|n| n.to_string());
        Ok::<_, zbus::Error>((conn, stream, owner))
    };
    tokio::time::timeout(Duration::from_secs(3), go).await.map_err(|_| "no answer from the bus".to_string())?.map_err(|e| e.to_string())
}

struct PathCtl {
    writes: mpsc::UnboundedSender<WriteJob>,
    /// Dropped to cancel.
    _cancel: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

async fn run(bus: Bus, sink: CentralSink, state: Arc<Mutex<RadioState>>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let sh = Rc::new(Shared {
        conn: RefCell::new(None),
        model: RefCell::new(Model::default()),
        version: watch::channel(0).0,
        sink,
        state,
        want_scan: Cell::new(false),
        connecting: Cell::new(0),
        finding: Cell::new(0),
        busy: RefCell::new(HashMap::new()),
    });
    let mut stream: Option<zbus::MessageStream> = None;
    let mut paths: HashMap<u64, PathCtl> = HashMap::new();
    tokio::task::spawn_local(scan_loop(Rc::clone(&sh)));
    let mut retry_bus = true;
    loop {
        if stream.is_none() && std::mem::take(&mut retry_bus) {
            match open_bus(&bus).await {
                Ok((conn, s, owner)) => {
                    *sh.conn.borrow_mut() = Some(conn.clone());
                    stream = Some(s);
                    sh.load(&conn, owner).await;
                }
                Err(e) => {
                    log::info!("[BLE] no bus: {e}");
                    sh.model.borrow_mut().asked = true;
                    sh.changed();
                }
            }
        }
        let next = async {
            match stream.as_mut() {
                Some(s) => s.next().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            msg = next => match msg {
                Some(Ok(msg)) => {
                    if msg.message_type() != zbus::message::Type::Signal {
                        continue;
                    }
                    let h = msg.header();
                    if h.member().is_some_and(|m| m == "NameOwnerChanged") && h.sender().is_some_and(|s| s == "org.freedesktop.DBus") {
                        let Ok((name, _, new)) = msg.body().deserialize::<(String, String, String)>() else { continue };
                        if name == BLUEZ {
                            let conn = sh.conn.borrow().clone();
                            if let Some(conn) = conn {
                                sh.load(&conn, (!new.is_empty()).then_some(new)).await;
                            }
                        }
                    } else {
                        sh.signal(&msg);
                    }
                }
                Some(Err(e)) => log::debug!("[BLE] bus: {e}"),
                None => {
                    // The bus went away: tried again when something is asked for.
                    stream = None;
                    *sh.conn.borrow_mut() = None;
                    {
                        let mut m = sh.model.borrow_mut();
                        *m = Model { epoch: m.epoch + 1, asked: true, ..Model::default() };
                    }
                    sh.changed();
                }
            },
            cmd = rx.recv() => match cmd {
                Some(Cmd::Scan(on)) => {
                    retry_bus |= on;
                    sh.want_scan.set(on);
                    sh.bump();
                }
                Some(Cmd::Connect { id, address, timeout, events }) => {
                    retry_bus = true;
                    paths.retain(|_, p| !p.task.is_finished());
                    let (writes, wrx) = mpsc::unbounded_channel();
                    let (cancel, crx) = tokio::sync::oneshot::channel();
                    let task = tokio::task::spawn_local(path_task(Rc::clone(&sh), address, timeout, events, wrx, crx));
                    paths.insert(id, PathCtl { writes, _cancel: cancel, task });
                }
                Some(Cmd::Write { id, job }) => {
                    if let Some(p) = paths.get(&id) {
                        let _ = p.writes.send(job);
                    }
                }
                Some(Cmd::Cancel(id)) => {
                    // The task disconnects by itself.
                    paths.remove(&id);
                }
                Some(Cmd::Stop) | None => break,
            },
        }
    }
    // Disconnect and stop scanning before the bus connection goes.
    sh.want_scan.set(false);
    sh.bump();
    let locks: Vec<_> = sh.busy.borrow().values().cloned().collect();
    paths.clear();
    let settle = async {
        for l in locks {
            let _ = l.lock().await;
        }
    };
    let _ = tokio::time::timeout(DISCONNECT, settle).await;
}

/// Keeps BlueZ's discovery session at what is wanted.
async fn scan_loop(sh: Rc<Shared>) {
    let mut v = sh.version.subscribe();
    // The adapter our session is on, and the daemon it is with.
    let mut on: Option<(String, u64)> = None;
    let mut retry_at: Option<Instant> = None;
    loop {
        v.borrow_and_update();
        let (adapter, epoch) = {
            let m = sh.model.borrow();
            (m.adapter(), m.epoch)
        };
        let wanted = (sh.want_scan.get() && sh.connecting.get() == 0) || sh.finding.get() > 0;
        // Its session went with the daemon, or with the adapter's power.
        if on.as_ref().is_some_and(|(a, e)| *e != epoch || adapter.as_ref() != Some(a)) {
            on = None;
        }
        let want = adapter.filter(|_| wanted);
        if want.is_none() {
            retry_at = None;
        }
        match (&on, want) {
            (Some((a, _)), None) => {
                let a = a.clone();
                on = None;
                if let Err(e) = sh.call::<_, ()>(&a, ADAPTER, "StopDiscovery", &(), CALL).await {
                    log::debug!("[BLE] StopDiscovery: {e}");
                }
                continue;
            }
            (None, Some(a)) if retry_at.is_none_or(|t| Instant::now() >= t) => {
                match start_discovery(&sh, &a).await {
                    Ok(()) => {
                        retry_at = None;
                        on = Some((a, epoch));
                    }
                    Err(e) => {
                        log::info!("[BLE] scan: {e}");
                        if e.is("InProgress") {
                            // A session of ours BlueZ still counts: end it first.
                            let _ = sh.call::<_, ()>(&a, ADAPTER, "StopDiscovery", &(), CALL).await;
                        }
                        retry_at = Some(Instant::now() + SCAN_RETRY);
                    }
                }
                continue;
            }
            _ => {}
        }
        let wake = async {
            match retry_at {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = v.changed() => if r.is_err() { return },
            _ = wake => {}
        }
    }
}

async fn start_discovery(sh: &Shared, adapter: &str) -> Result<(), CallError> {
    let filter: HashMap<&str, Value> = HashMap::from([
        ("UUIDs", Value::from(vec![SERVICE_UUID])),
        ("Transport", Value::from("le")),
        ("RSSI", Value::from(-127i16)),
    ]);
    // Without the filter the scan still works, only wider.
    if let Err(e) = sh.call::<_, ()>(adapter, ADAPTER, "SetDiscoveryFilter", &(filter,), CALL).await {
        log::debug!("[BLE] SetDiscoveryFilter: {e}");
    }
    sh.call(adapter, ADAPTER, "StartDiscovery", &(), CALL).await
}

// ── One connection ──

enum Fail {
    /// Worth another try within the time left.
    Again(String),
    /// What BlueZ remembers of the device is wrong: forget it, once.
    Stale(String),
    Final(String),
}

enum Notifications {
    Socket(AsyncFd<OwnedFd>),
    /// `StartNotify`: values come as property changes.
    Signals(String),
}

struct Link {
    device: String,
    command: String,
    replies: Notifications,
    mtu: u16,
}

async fn path_task(sh: Rc<Shared>, address: String, timeout: Duration, events: PathSink, mut writes: mpsc::UnboundedReceiver<WriteJob>,
                   mut cancel: tokio::sync::oneshot::Receiver<()>) {
    let lock = Rc::clone(sh.busy.borrow_mut().entry(address.to_ascii_uppercase()).or_default());
    // The device object Connect was called on: whatever happens, it is let go.
    let touched: RefCell<Option<String>> = RefCell::new(None);
    let last: RefCell<String> = RefCell::new("the device was not found".into());
    let held = Cell::new(None);
    let made = {
        let establish = async {
            held.set(Some(lock.lock().await));
            establish(&sh, &address, &touched, &last).await
        };
        tokio::select! {
            _ = &mut cancel => Err("cancelled".to_string()),
            r = tokio::time::timeout(timeout, establish) => r.unwrap_or_else(|_| Err(format!("no connection in {} s: {}", timeout.as_secs_f32(), last.borrow()))),
        }
    };
    let why = match made {
        Err(why) => why,
        Ok(link) => {
            log::info!("[BLE] {address}: connected, MTU {}", link.mtu);
            events(PathEvent::Ready { fragment_data: framing::data_per_fragment(link.mtu) });
            tokio::select! {
                _ = &mut cancel => "disconnected here".to_string(),
                why = serve(&sh, link, &events, &mut writes) => why,
            }
        }
    };
    writes.close();
    while writes.try_recv().is_ok() {}
    events(PathEvent::Closed(why));
    let dev = touched.borrow_mut().take();
    if let Some(dev) = dev {
        // Also cancels a connection attempt BlueZ still has under way.
        if let Err(e) = sh.call::<_, ()>(&dev, DEVICE, "Disconnect", &(), DISCONNECT).await {
            log::debug!("[BLE] {address}: Disconnect: {e}");
        }
    }
    drop(held);
}

async fn establish(sh: &Shared, address: &str, touched: &RefCell<Option<String>>, last: &RefCell<String>) -> Result<Link, String> {
    let _connecting = Count::new(sh, &sh.connecting);
    let radio = sh.until(|m| Some(m.radio()).filter(|r| *r != RadioState::Unknown)).await;
    if radio != RadioState::PoweredOn {
        return Err(format!("Bluetooth: {radio:?}"));
    }
    let mut forgot = false;
    loop {
        let off = |m: &Model| m.adapter().is_none().then(|| Err("Bluetooth went off".to_string()));
        let known = sh.model.borrow().device(address);
        let dev = match known {
            Some(d) => d,
            None => {
                let _finding = Count::new(sh, &sh.finding);
                sh.until(|m| m.device(address).map(Ok).or_else(|| off(m))).await?
            }
        };
        let why = match attach(sh, &dev, touched).await {
            Ok(l) => return Ok(l),
            Err(Fail::Final(why)) => return Err(why),
            Err(Fail::Stale(why)) if forgot => return Err(why),
            Err(Fail::Stale(why)) => {
                forgot = true;
                log::info!("[BLE] {address}: {why}; forgetting what BlueZ kept of it");
                if let Some((adapter, _)) = dev.rsplit_once('/') {
                    let path = zbus::zvariant::ObjectPath::try_from(dev.as_str()).map_err(|e| e.to_string())?;
                    match sh.call::<_, ()>(adapter, ADAPTER, "RemoveDevice", &(path,), CALL).await {
                        Ok(()) => {
                            touched.borrow_mut().take();
                            let _ = tokio::time::timeout(CALL, sh.until(|m| (!m.objects.contains_key(&dev)).then_some(()))).await;
                        }
                        Err(e) => return Err(format!("{why}; RemoveDevice: {e}")),
                    }
                }
                why
            }
            Err(Fail::Again(why)) => {
                log::debug!("[BLE] {address}: {why}; trying again");
                tokio::time::sleep(CONNECT_RETRY).await;
                why
            }
        };
        *last.borrow_mut() = why;
        if sh.model.borrow().adapter().is_none() {
            return Err("Bluetooth went off".into());
        }
    }
}

/// Connect, wait for the services, subscribe.
async fn attach(sh: &Shared, dev: &str, touched: &RefCell<Option<String>>) -> Result<Link, Fail> {
    *touched.borrow_mut() = Some(dev.to_string());
    if !sh.model.borrow().device_flag(dev, "Connected") {
        match sh.call::<_, ()>(dev, DEVICE, "Connect", &(), Duration::from_secs(60)).await {
            Ok(()) => {}
            Err(e) if e.is("AlreadyConnected") => {}
            Err(e) if e.text.contains("key-missing") => return Err(Fail::Stale(format!("Connect: {e}"))),
            Err(e) if e.denied() || e.is("NotReady") => return Err(Fail::Final(format!("Connect: {e}"))),
            Err(e) => return Err(Fail::Again(format!("Connect: {e}"))),
        }
        // The reply may be handled before the signal that says the same.
        let up = sh.until(|m| m.device_flag(dev, "Connected").then_some(()));
        if tokio::time::timeout(Duration::from_secs(2), up).await.is_err() {
            return Err(Fail::Again("the connection did not stay up".into()));
        }
    }
    sh.until(|m| {
        if m.device_flag(dev, "ServicesResolved") {
            Some(Ok(()))
        } else if !m.device_flag(dev, "Connected") {
            Some(Err(Fail::Again("lost while reading the services".into())))
        } else {
            None
        }
    })
    .await?;
    let (command, reply, mtu) = {
        let m = sh.model.borrow();
        let (c, r) = (m.characteristic(dev, COMMAND_UUID), m.characteristic(dev, REPLY_UUID));
        let (Some(c), Some(r)) = (c, r) else {
            return Err(Fail::Stale("the control service is not there".into()));
        };
        // Older BlueZ has no MTU property; AcquireNotify gives it too.
        let mtu = m.get(&r, CHARACTERISTIC).and_then(|p| p.get("MTU")).and_then(|v| v.downcast_ref::<u16>().ok()).unwrap_or(23);
        (c, r, mtu)
    };
    let none: HashMap<&str, Value> = HashMap::new();
    match sh.call::<_, (zbus::zvariant::OwnedFd, u16)>(&reply, CHARACTERISTIC, "AcquireNotify", &(none,), CALL).await {
        Ok((fd, mtu)) => {
            let fd: OwnedFd = fd.into();
            // BlueZ hands over a nonblocking socket; make sure.
            unsafe {
                let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
            // SAFETY: the descriptor is owned by the AsyncFd and stays the same one.
            let fd = unsafe { AsyncFd::register(fd) }.map_err(|e| Fail::Final(e.to_string()))?;
            Ok(Link { device: dev.into(), command, replies: Notifications::Socket(fd), mtu: mtu.max(23) })
        }
        Err(e) if e.is("NotSupported") || e.is("InProgress") || e.gone() || e.text.contains("acquired") => {
            log::debug!("[BLE] AcquireNotify: {e}; using StartNotify");
            sh.model.borrow_mut().values.insert(reply.clone(), Vec::new());
            match sh.call::<_, ()>(&reply, CHARACTERISTIC, "StartNotify", &(), CALL).await {
                Ok(()) => Ok(Link { device: dev.into(), command, replies: Notifications::Signals(reply), mtu: mtu.max(23) }),
                Err(e) => Err(Fail::Again(format!("StartNotify: {e}"))),
            }
        }
        Err(e) if e.denied() => Err(Fail::Final(format!("AcquireNotify: {e}"))),
        Err(_) if !sh.model.borrow().device_flag(dev, "Connected") => Err(Fail::Again("lost while subscribing".into())),
        Err(e) => Err(Fail::Stale(format!("AcquireNotify: {e}"))),
    }
}

/// Moves fragments both ways until the connection ends; says why it did.
async fn serve(sh: &Shared, link: Link, events: &PathSink, writes: &mut mpsc::UnboundedReceiver<WriteJob>) -> String {
    let lost = sh.until(|m| {
        (!m.device_flag(&link.device, "Connected")).then(|| match m.reasons.get(&link.device) {
            Some(r) => format!("disconnected: {r}"),
            None => "disconnected".to_string(),
        })
    });
    let read = async {
        match &link.replies {
            Notifications::Socket(fd) => loop {
                match read_packet(fd).await {
                    Ok(p) if p.is_empty() => {
                        // Closed: the device's disconnect says why a moment later.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        return "the notifications ended".to_string();
                    }
                    Ok(p) => events(PathEvent::Fragment(p)),
                    Err(e) => return format!("notifications: {e}"),
                }
            },
            Notifications::Signals(path) => loop {
                let got = sh.until(|m| m.values.get(path).is_some_and(|q| !q.is_empty()).then_some(())).await;
                let () = got;
                let values = sh.model.borrow_mut().values.get_mut(path).map(std::mem::take).unwrap_or_default();
                for v in values {
                    events(PathEvent::Fragment(v));
                }
            },
        }
    };
    let write = async {
        while let Some(mut job) = writes.recv().await {
            let n = job.fragments.len();
            for (i, f) in std::mem::take(&mut job.fragments).into_iter().enumerate() {
                let how = if i + 1 == n && job.confirmed.is_some() { "request" } else { "command" };
                if let Err(e) = write_value(sh, &link.command, &f, how).await {
                    return format!("WriteValue: {e}");
                }
            }
        }
        std::future::pending().await
    };
    let why = first_of(lost, read, write).await;
    if let Notifications::Signals(path) = &link.replies {
        sh.model.borrow_mut().values.remove(path);
    }
    why
}

async fn first_of(a: impl Future<Output = String>, b: impl Future<Output = String>, c: impl Future<Output = String>) -> String {
    tokio::select! {
        biased;
        r = b => r,
        r = a => r,
        r = c => r,
    }
}

async fn write_value(sh: &Shared, path: &str, value: &[u8], how: &str) -> Result<(), CallError> {
    let mut tries = 0;
    loop {
        let opts: HashMap<&str, Value> = HashMap::from([("type", Value::from(how))]);
        match sh.call::<_, ()>(path, CHARACTERISTIC, "WriteValue", &(value, opts), CALL).await {
            // Another write under way on the characteristic.
            Err(e) if e.is("InProgress") && tries < 50 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            r => return r,
        }
    }
}

/// One notification; empty when the socket is closed.
async fn read_packet(fd: &AsyncFd<OwnedFd>) -> std::io::Result<Vec<u8>> {
    let mut buf = [0u8; 600];
    loop {
        let mut ready = fd.readable().await?;
        let r = ready.try_io(|f| {
            // SAFETY: buf outlives the call and its length is given.
            let n = unsafe { libc::recv(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
        });
        match r {
            Ok(Ok(n)) => return Ok(buf[..n].to_vec()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => {}
        }
    }
}
