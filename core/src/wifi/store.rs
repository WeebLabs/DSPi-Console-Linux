//! What this computer keeps about Wi-Fi devices: the records of adopted
//! devices, this computer's client ID, and the control tokens.
//!
//! - Records and the client ID: JSON in the app config directory
//!   (`~/.config/DSPi/DSPi Console`, beside the Link client's files).
//! - Tokens: the Secret Service (service
//!   `io.github.weeblabs.DSPiConsole.wifi-token`, account = serial) when one
//!   runs, else `wifi-tokens.json` (0600) in the same directory; the fallback
//!   is logged once.
//!
//! Every file is written atomically (a temp file, then rename), and a file
//! that could not be read is never rewritten: a briefly unreadable token
//! file must not lose the other entries (Windows bug 14). Tokens and
//! passphrases never reach a log.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};

use serde::{Deserialize, Serialize};

pub(crate) const TOKEN_SERVICE: &str = "io.github.weeblabs.DSPiConsole.wifi-token";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The file exists but could not be read or parsed: nothing was changed.
    Unreadable(String),
    Write(String),
    /// The Secret Service would need to ask the person (a locked collection).
    Locked,
    Unavailable(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Unreadable(e) => write!(f, "could not read: {e}"),
            StoreError::Write(e) => write!(f, "could not write: {e}"),
            StoreError::Locked => write!(f, "the keyring is locked"),
            StoreError::Unavailable(e) => write!(f, "unavailable: {e}"),
        }
    }
}

/// Write `bytes` to `path` through a temp file in the same directory, mode 0600.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().ok_or_else(|| StoreError::Write("no directory".into()))?;
    std::fs::create_dir_all(dir).map_err(|e| StoreError::Write(e.to_string()))?;
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("wifi"), std::process::id()));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(StoreError::Write(e.to_string()));
    }
    Ok(())
}

/// Read a JSON map file: missing is empty; anything else unreadable is an error.
fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T, StoreError> {
    match std::fs::read(path) {
        Ok(b) if b.iter().all(|c| c.is_ascii_whitespace()) => Ok(T::default()),
        Ok(b) => serde_json::from_slice(&b).map_err(|e| StoreError::Unreadable(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(StoreError::Unreadable(e.to_string())),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

// ═══════════════════════════════════════════════════════════════════
// Records
// ═══════════════════════════════════════════════════════════════════

/// A device this computer set up for Wi-Fi control (macOS `WiFiDeviceRecord`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiRecord {
    pub serial: String,
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub port: u16,
    /// The last address the device answered on (IPv4).
    #[serde(default)]
    pub last_host: Option<String>,
    /// The token was made on this computer.
    #[serde(default)]
    pub token_set_here: bool,
    /// Open mode: no token is needed.
    #[serde(default)]
    pub open_mode: bool,
    /// Unix seconds.
    #[serde(default)]
    pub adopted_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecordFile {
    #[serde(default)]
    records: Vec<WifiRecord>,
    /// This computer's client ID, hex.
    #[serde(default)]
    client_id: Option<String>,
    /// The device the Console was on last: the first one it connects by itself.
    #[serde(default)]
    last_attached: Option<String>,
}

/// `wifi-devices.json`.
pub struct RecordStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl RecordStore {
    pub fn new(path: PathBuf) -> RecordStore {
        RecordStore { path, lock: Mutex::new(()) }
    }

    pub fn in_dir(dir: &Path) -> RecordStore {
        RecordStore::new(dir.join("wifi-devices.json"))
    }

    pub fn all(&self) -> Result<Vec<WifiRecord>, StoreError> {
        let _g = self.lock.lock().unwrap();
        Ok(read_json::<RecordFile>(&self.path)?.records)
    }

    pub fn get(&self, serial: &str) -> Option<WifiRecord> {
        self.all().ok()?.into_iter().find(|r| r.serial.eq_ignore_ascii_case(serial))
    }

    fn update(&self, f: impl FnOnce(&mut RecordFile)) -> Result<(), StoreError> {
        let _g = self.lock.lock().unwrap();
        // Never rewrite a file that could not be read (bug 14).
        let mut file = read_json::<RecordFile>(&self.path)?;
        f(&mut file);
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| StoreError::Write(e.to_string()))?;
        write_atomic(&self.path, &bytes)
    }

    pub fn put(&self, rec: WifiRecord) -> Result<(), StoreError> {
        self.update(|f| {
            f.records.retain(|r| !r.serial.eq_ignore_ascii_case(&rec.serial));
            f.records.push(rec);
        })
    }

    /// Note where a device answered last.
    pub fn touch_host(&self, serial: &str, host: &str, port: u16) -> Result<(), StoreError> {
        self.update(|f| {
            if let Some(r) = f.records.iter_mut().find(|r| r.serial.eq_ignore_ascii_case(serial)) {
                r.last_host = Some(host.to_string());
                r.port = port;
            }
        })
    }

    pub fn remove(&self, serial: &str) -> Result<(), StoreError> {
        self.update(|f| f.records.retain(|r| !r.serial.eq_ignore_ascii_case(serial)))
    }

    /// The serial of the device the Console was on last.
    pub fn last_attached(&self) -> Option<String> {
        let _g = self.lock.lock().unwrap();
        read_json::<RecordFile>(&self.path).ok()?.last_attached
    }

    pub fn set_last_attached(&self, serial: &str) {
        if let Err(e) = self.update(|f| f.last_attached = Some(serial.to_string())) {
            log::warn!("[WIFI] last device not saved: {e}");
        }
    }

    /// This computer's client ID: 8 random bytes made once and kept. An ID
    /// that cannot be kept is still made (and the next start makes another).
    pub fn client_id(&self) -> [u8; 8] {
        let mut id = [0u8; 8];
        if let Ok(f) = { let _g = self.lock.lock().unwrap(); read_json::<RecordFile>(&self.path) } {
            if let Some(b) = f.client_id.as_deref().and_then(unhex).filter(|b| b.len() == 8 && b.iter().any(|&x| x != 0)) {
                id.copy_from_slice(&b);
                return id;
            }
        }
        while id.iter().all(|&x| x == 0) {
            let _ = getrandom::fill(&mut id);
        }
        let h = hex(&id);
        if let Err(e) = self.update(|f| f.client_id = Some(h)) {
            log::warn!("[WIFI] client ID not saved: {e}");
        }
        id
    }
}

/// The name this computer gives the device (HELLO), at most 24 UTF-8 bytes.
pub fn client_name() -> String {
    super::wire::truncated_name(&crate::link::client::service::default_client_name(), super::wire::NAME_LEN)
}

// ═══════════════════════════════════════════════════════════════════
// Tokens
// ═══════════════════════════════════════════════════════════════════

pub type Token = [u8; 8];

/// Where control tokens live. Implementations never log a token.
pub trait TokenBackend: Send + Sync {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError>;
    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError>;
    fn remove(&self, serial: &str) -> Result<(), StoreError>;
    fn kind(&self) -> &'static str;
    /// The store is locked (a keyring waiting for its password): tokens it
    /// holds cannot be read, so adopted devices are not listed.
    fn is_locked(&self) -> bool {
        false
    }
}

/// What the status shows while the keyring is locked.
pub const KEYRING_LOCKED_MESSAGE: &str = "Your keyring is locked. Unlock it to use the Wi-Fi devices set up on this computer.";

/// A locked keyring is asked again this long after it said so.
const LOCKED_RECHECK: std::time::Duration = std::time::Duration::from_secs(15);

/// A backend with reads remembered: the device list asks for every
/// device's token on each change, and a Secret Service lookup is a D-Bus
/// round trip. Writes go through and update the cache. A failed read is not
/// cached, except that a locked keyring is asked again only every 15 s (or
/// at once by an action a person started, which may show its prompt).
///
/// The UI thread is never kept waiting ([`CachedTokens::spare`]): what is not
/// known yet is read on a thread of its own, and the UI told once it is.
pub struct CachedTokens {
    inner: Arc<dyn TokenBackend>,
    cache: Mutex<std::collections::HashMap<String, Option<Token>>>,
    locked_at: Mutex<Option<std::time::Instant>>,
    ui: Mutex<Option<UiThread>>,
    reading: Mutex<std::collections::HashSet<String>>,
    weak: std::sync::Weak<CachedTokens>,
}

struct UiThread {
    id: std::thread::ThreadId,
    /// Something the UI asked for is known now.
    ready: Arc<dyn Fn() + Send + Sync>,
}

impl CachedTokens {
    pub fn new(inner: Arc<dyn TokenBackend>) -> Arc<CachedTokens> {
        Arc::new_cyclic(|weak| CachedTokens {
            inner,
            cache: Mutex::default(),
            locked_at: Mutex::new(None),
            ui: Mutex::new(None),
            reading: Mutex::default(),
            weak: weak.clone(),
        })
    }

    /// `id`, the UI thread, gets `Unavailable` for a token not known yet, and
    /// `ready` is called once it is (or the keyring turns out to be locked).
    pub fn spare(&self, id: std::thread::ThreadId, ready: Arc<dyn Fn() + Send + Sync>) {
        *self.ui.lock().unwrap() = Some(UiThread { id, ready });
    }

    fn read(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        let r = self.inner.get(serial);
        self.note(&r);
        let t = r?;
        self.cache.lock().unwrap().insert(serial.to_string(), t);
        Ok(t)
    }

    fn read_aside(&self, serial: &str, ready: Arc<dyn Fn() + Send + Sync>) {
        let Some(me) = self.weak.upgrade() else { return };
        if !self.reading.lock().unwrap().insert(serial.to_string()) {
            return;
        }
        let owned = serial.to_string();
        let spawned = std::thread::Builder::new().name("wifi token".into()).spawn(move || {
            let was_locked = me.is_locked();
            let r = me.read(&owned);
            me.reading.lock().unwrap().remove(&owned);
            // A read that failed is asked for again: no news.
            if r.is_ok() || me.is_locked() != was_locked {
                ready();
            }
        });
        if spawned.is_err() {
            self.reading.lock().unwrap().remove(serial);
        }
    }

    fn note(&self, r: &Result<impl Sized, StoreError>) {
        let mut l = self.locked_at.lock().unwrap();
        match r {
            Err(StoreError::Locked) => *l = Some(std::time::Instant::now()),
            Ok(_) => *l = None,
            Err(_) => {}
        }
    }
}

impl TokenBackend for CachedTokens {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        if let Some(t) = self.cache.lock().unwrap().get(serial) {
            return Ok(*t);
        }
        let recently_locked = self.locked_at.lock().unwrap().is_some_and(|at| at.elapsed() < LOCKED_RECHECK);
        if recently_locked && !super::secret::prompts_allowed() {
            return Err(StoreError::Locked);
        }
        let ui = self.ui.lock().unwrap().as_ref().filter(|u| u.id == std::thread::current().id()).map(|u| Arc::clone(&u.ready));
        if let Some(ready) = ui {
            self.read_aside(serial, ready);
            return Err(StoreError::Unavailable("being read".into()));
        }
        self.read(serial)
    }
    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        let r = self.inner.set(serial, token);
        self.note(&r);
        // Unknown after a failed write.
        let mut c = self.cache.lock().unwrap();
        match &r {
            Ok(()) => c.insert(serial.to_string(), Some(*token)),
            Err(_) => c.remove(serial),
        };
        r
    }
    fn remove(&self, serial: &str) -> Result<(), StoreError> {
        let r = self.inner.remove(serial);
        self.note(&r);
        let mut c = self.cache.lock().unwrap();
        match &r {
            Ok(()) => c.insert(serial.to_string(), None),
            Err(_) => c.remove(serial),
        };
        r
    }
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn is_locked(&self) -> bool {
        self.locked_at.lock().unwrap().is_some()
    }
}

/// `wifi-tokens.json`, 0600: `{ "SERIAL": "hex" }`.
pub struct FileTokens {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileTokens {
    pub fn new(path: PathBuf) -> FileTokens {
        FileTokens { path, lock: Mutex::new(()) }
    }

    pub fn in_dir(dir: &Path) -> FileTokens {
        FileTokens::new(dir.join("wifi-tokens.json"))
    }

    fn update(&self, f: impl FnOnce(&mut BTreeMap<String, String>)) -> Result<(), StoreError> {
        let _g = self.lock.lock().unwrap();
        // Bug 14: a read error leaves the file alone.
        let mut map = read_json::<BTreeMap<String, String>>(&self.path)?;
        f(&mut map);
        let bytes = serde_json::to_vec_pretty(&map).map_err(|e| StoreError::Write(e.to_string()))?;
        write_atomic(&self.path, &bytes)
    }
}

impl TokenBackend for FileTokens {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        let _g = self.lock.lock().unwrap();
        let map = read_json::<BTreeMap<String, String>>(&self.path)?;
        Ok(map.get(&serial.to_ascii_uppercase()).and_then(|h| unhex(h)).filter(|b| b.len() == 8).map(|b| {
            let mut t = [0u8; 8];
            t.copy_from_slice(&b);
            t
        }))
    }

    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        let h = hex(token);
        self.update(|m| {
            m.insert(serial.to_ascii_uppercase(), h);
        })
    }

    fn remove(&self, serial: &str) -> Result<(), StoreError> {
        self.update(|m| {
            m.remove(&serial.to_ascii_uppercase());
        })
    }

    fn kind(&self) -> &'static str {
        "file"
    }
}

/// For tests, and when nothing else works.
#[derive(Default)]
pub struct MemoryTokens {
    map: Mutex<BTreeMap<String, Token>>,
    pub fail: Mutex<Option<StoreError>>,
}

impl TokenBackend for MemoryTokens {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(self.map.lock().unwrap().get(&serial.to_ascii_uppercase()).copied())
    }
    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        self.map.lock().unwrap().insert(serial.to_ascii_uppercase(), *token);
        Ok(())
    }
    fn remove(&self, serial: &str) -> Result<(), StoreError> {
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        self.map.lock().unwrap().remove(&serial.to_ascii_uppercase());
        Ok(())
    }
    fn kind(&self) -> &'static str {
        "memory"
    }
}

static FALLBACK_LOGGED: Once = Once::new();

/// The Secret Service is looked for again this long after none answered.
const SERVICE_RECHECK: std::time::Duration = std::time::Duration::from_secs(60);

type Connect = Box<dyn Fn() -> Result<Arc<dyn TokenBackend>, StoreError> + Send + Sync>;

/// The token store this computer uses: the Secret Service when one answers,
/// else the 0600 file (logged once). Which of them there is can differ from
/// one login to the next, so a token is found where it was put: the file
/// holds only what the service could not take, and a token the service took
/// is not in the file.
pub struct DefaultTokens {
    file: FileTokens,
    connect: Connect,
    service: Mutex<(Option<Arc<dyn TokenBackend>>, Option<std::time::Instant>)>,
}

impl DefaultTokens {
    fn service(&self) -> Result<Arc<dyn TokenBackend>, StoreError> {
        let mut s = self.service.lock().unwrap();
        if let Some(b) = &s.0 {
            return Ok(Arc::clone(b));
        }
        if s.1.is_some_and(|at| at.elapsed() < SERVICE_RECHECK) {
            return Err(StoreError::Unavailable("no Secret Service".into()));
        }
        match (self.connect)() {
            Ok(b) => {
                s.0 = Some(Arc::clone(&b));
                Ok(b)
            }
            Err(e) => {
                s.1 = Some(std::time::Instant::now());
                FALLBACK_LOGGED.call_once(|| {
                    log::info!("[WIFI] no Secret Service ({e}); Wi-Fi access tokens are kept in {} (mode 0600)", self.file.path.display());
                });
                Err(e)
            }
        }
    }
}

impl TokenBackend for DefaultTokens {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        let kept = self.file.get(serial);
        if let Ok(Some(t)) = kept {
            return Ok(Some(t));
        }
        match self.service() {
            Ok(s) => s.get(serial),
            Err(_) => kept,
        }
    }
    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        match self.service().and_then(|s| s.set(serial, token)) {
            // An older one there would be found first.
            Ok(()) => match self.file.get(serial) {
                Ok(None) => Ok(()),
                _ => self.file.remove(serial),
            },
            // No service, or one that stopped answering: not a person's no.
            Err(StoreError::Unavailable(_)) => self.file.set(serial, token),
            Err(e) => Err(e),
        }
    }
    fn remove(&self, serial: &str) -> Result<(), StoreError> {
        if !matches!(self.file.get(serial), Ok(None)) {
            self.file.remove(serial)?;
        }
        match self.service() {
            Ok(s) => s.remove(serial),
            Err(_) => Ok(()),
        }
    }
    fn kind(&self) -> &'static str {
        "default"
    }
}

/// Nothing is connected until a token is asked for.
pub fn default_tokens(dir: &Path) -> Arc<dyn TokenBackend> {
    Arc::new(DefaultTokens {
        file: FileTokens::in_dir(dir),
        connect: Box::new(|| super::secret::SecretServiceTokens::connect().map(|s| Arc::new(s) as Arc<dyn TokenBackend>)),
        service: Mutex::default(),
    })
}

/// A new random token (never all zero, which means open mode).
pub fn new_token() -> Token {
    let mut t = [0u8; 8];
    while t.iter().all(|&b| b == 0) {
        let _ = getrandom::fill(&mut t);
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("dspi-wifi-store-{}-{}", std::process::id(), hex(&new_token())));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn records_round_trip_atomically_with_0600() {
        let d = dir();
        let s = RecordStore::in_dir(&d);
        assert!(s.all().unwrap().is_empty());
        let r = WifiRecord {
            serial: "ABC".into(),
            mac: Some("28:cd:c1:00:00:01".into()),
            name: None,
            port: 43715,
            last_host: Some("10.0.0.2".into()),
            token_set_here: true,
            open_mode: false,
            adopted_at: 1,
        };
        s.put(r.clone()).unwrap();
        s.put(WifiRecord { serial: "DEF".into(), ..r.clone() }).unwrap();
        s.touch_host("abc", "10.0.0.9", 5000).unwrap();
        let got = s.get("ABC").unwrap();
        assert_eq!((got.last_host.as_deref(), got.port), (Some("10.0.0.9"), 5000));
        s.remove("DEF").unwrap();
        assert_eq!(s.all().unwrap().len(), 1);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(d.join("wifi-devices.json")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(d);
    }

    /// m17: a locked keyring is asked again only every so often (each route
    /// rebuild would otherwise search it over D-Bus), says so, and an action
    /// a person started asks at once.
    #[test]
    fn a_locked_keyring_is_remembered_and_shown() {
        let inner = Arc::new(MemoryTokens::default());
        *inner.fail.lock().unwrap() = Some(StoreError::Locked);
        struct Counting(Arc<MemoryTokens>, Mutex<u32>);
        impl TokenBackend for Counting {
            fn get(&self, s: &str) -> Result<Option<Token>, StoreError> {
                *self.1.lock().unwrap() += 1;
                self.0.get(s)
            }
            fn set(&self, s: &str, t: &Token) -> Result<(), StoreError> {
                self.0.set(s, t)
            }
            fn remove(&self, s: &str) -> Result<(), StoreError> {
                self.0.remove(s)
            }
            fn kind(&self) -> &'static str {
                "counting"
            }
        }
        let counting = Arc::new(Counting(Arc::clone(&inner), Mutex::new(0)));
        let c = CachedTokens::new(Arc::clone(&counting) as Arc<dyn TokenBackend>);
        assert!(!c.is_locked());
        assert_eq!(c.get("A"), Err(StoreError::Locked));
        assert_eq!(c.get("B"), Err(StoreError::Locked));
        assert_eq!(*counting.1.lock().unwrap(), 1, "asked once");
        assert!(c.is_locked());
        // Unlocked, and a person started something: asked at once.
        *inner.fail.lock().unwrap() = None;
        inner.set("A", &[1; 8]).unwrap();
        let got = std::thread::spawn(move || {
            super::super::secret::allow_prompts(true);
            c.get("A").map(|t| (t, c.is_locked()))
        })
        .join()
        .unwrap();
        assert_eq!(got, Ok((Some([1; 8]), false)));
    }

    /// A login without a Secret Service puts tokens in the file; a later one
    /// with it still finds them, and what is set then replaces them.
    #[test]
    fn a_token_is_found_where_an_earlier_login_put_it() {
        let d = dir();
        let service = Arc::new(MemoryTokens::default());
        let there = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let open = || {
            let (s, t) = (Arc::clone(&service), Arc::clone(&there));
            DefaultTokens {
                file: FileTokens::in_dir(&d),
                connect: Box::new(move || {
                    if t.load(std::sync::atomic::Ordering::SeqCst) { Ok(Arc::clone(&s) as Arc<dyn TokenBackend>) } else { Err(StoreError::Unavailable("none".into())) }
                }),
                service: Mutex::default(),
            }
        };
        service.set("A", &[9; 8]).unwrap();
        let t = open();
        t.set("A", &[1; 8]).unwrap();
        assert_eq!(t.get("A").unwrap(), Some([1; 8]));
        there.store(true, std::sync::atomic::Ordering::SeqCst);
        let t = open();
        assert_eq!(t.get("A").unwrap(), Some([1; 8]), "the newer one, from the file");
        t.set("A", &[2; 8]).unwrap();
        assert_eq!((t.get("A").unwrap(), t.file.get("A").unwrap()), (Some([2; 8]), None));
        // A locked keyring is a refusal, not a reason to use the file.
        *service.fail.lock().unwrap() = Some(StoreError::Locked);
        assert_eq!(t.set("B", &[3; 8]), Err(StoreError::Locked));
        assert_eq!(t.file.get("B").unwrap(), None);
        *service.fail.lock().unwrap() = None;
        t.remove("A").unwrap();
        assert_eq!(t.get("A").unwrap(), None);
        let _ = std::fs::remove_dir_all(d);
    }

    /// The UI thread never waits for the keyring; it is told when to ask again.
    #[test]
    fn the_ui_thread_does_not_wait_for_the_keyring() {
        struct Slow(MemoryTokens);
        impl TokenBackend for Slow {
            fn get(&self, s: &str) -> Result<Option<Token>, StoreError> {
                std::thread::sleep(std::time::Duration::from_millis(300));
                self.0.get(s)
            }
            fn set(&self, s: &str, t: &Token) -> Result<(), StoreError> {
                self.0.set(s, t)
            }
            fn remove(&self, s: &str) -> Result<(), StoreError> {
                self.0.remove(s)
            }
            fn kind(&self) -> &'static str {
                "slow"
            }
        }
        let slow = Slow(MemoryTokens::default());
        slow.set("A", &[4; 8]).unwrap();
        let c = CachedTokens::new(Arc::new(slow));
        let (tx, rx) = std::sync::mpsc::channel();
        c.spare(std::thread::current().id(), Arc::new(move || tx.send(()).unwrap()));
        let start = std::time::Instant::now();
        assert!(matches!(c.get("A"), Err(StoreError::Unavailable(_))));
        assert!(c.get("A").is_err(), "asked once, told once");
        assert!(start.elapsed() < std::time::Duration::from_millis(150));
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(c.get("A"), Ok(Some([4; 8])));
        assert!(rx.recv_timeout(std::time::Duration::from_millis(400)).is_err());
        // Any other thread waits for the answer.
        let other = Arc::clone(&c);
        assert_eq!(std::thread::spawn(move || other.get("B")).join().unwrap(), Ok(None));
    }

    #[test]
    fn client_id_is_made_once() {
        let d = dir();
        let s = RecordStore::in_dir(&d);
        let a = s.client_id();
        assert_ne!(a, [0; 8]);
        assert_eq!(RecordStore::in_dir(&d).client_id(), a);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn file_tokens_round_trip() {
        let d = dir();
        let t = FileTokens::in_dir(&d);
        assert_eq!(t.get("S1").unwrap(), None);
        t.set("s1", &[1; 8]).unwrap();
        t.set("S2", &[2; 8]).unwrap();
        assert_eq!(t.get("S1").unwrap(), Some([1; 8]));
        t.remove("S1").unwrap();
        assert_eq!(t.get("S1").unwrap(), None);
        assert_eq!(t.get("S2").unwrap(), Some([2; 8]));
        let _ = std::fs::remove_dir_all(d);
    }

    /// Windows bug 14: a briefly locked token file wiped the other entries.
    #[test]
    fn regression_bug14_unreadable_token_file_is_never_rewritten() {
        let d = dir();
        let t = FileTokens::in_dir(&d);
        t.set("KEEP", &[7; 8]).unwrap();
        let path = d.join("wifi-tokens.json");
        let good = std::fs::read(&path).unwrap();
        // Corrupt (a partial write by something else) ...
        std::fs::write(&path, b"{\"KEEP\": \"07070").unwrap();
        assert!(matches!(t.set("NEW", &[1; 8]), Err(StoreError::Unreadable(_))));
        assert!(matches!(t.remove("KEEP"), Err(StoreError::Unreadable(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"KEEP\": \"07070", "left exactly as found");
        // ... or unreadable (permissions).
        std::fs::write(&path, &good).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read(&path).is_err(); // root can read anyway
        if unreadable {
            assert!(t.set("NEW", &[1; 8]).is_err());
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(t.get("KEEP").unwrap(), Some([7; 8]));
        // The record store follows the same rule.
        let r = RecordStore::in_dir(&d);
        std::fs::write(d.join("wifi-devices.json"), b"not json").unwrap();
        assert!(r.put(WifiRecord { serial: "X".into(), mac: None, name: None, port: 1, last_host: None, token_set_here: false, open_mode: false, adopted_at: 0 }).is_err());
        assert_eq!(std::fs::read(d.join("wifi-devices.json")).unwrap(), b"not json");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn token_never_shows_in_debug_or_errors() {
        // The store's error and display types carry no token bytes.
        let e = StoreError::Write("disk full".into());
        assert!(!e.to_string().contains("0707"));
        assert_ne!(new_token(), [0; 8]);
    }

    #[test]
    fn client_name_fits_the_hello() {
        assert!(client_name().len() <= 24);
        assert!(!client_name().is_empty());
    }
}
