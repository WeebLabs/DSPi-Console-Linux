//! The pairing token for each hub (spec 6.2), keyed by the hub's id rather
//! than its address, so a hub that moves to a new address is still known.
//! A port of the macOS `LinkTokenStore` (keychain) and the Windows one
//! (DPAPI file): here one JSON file, `link-tokens.json`, readable by this
//! user only (mode 0600), written aside and renamed over the old one.
//!
//! Tokens are secrets: nothing here logs a value, and `Debug` shows none.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const TOKENS_FILE: &str = "link-tokens.json";

pub struct TokenStore {
    /// None keeps tokens in memory only (tests, no config directory).
    path: Option<PathBuf>,
    /// The file's contents, or what this run stored when there is no file.
    memory: Mutex<BTreeMap<String, String>>,
}

impl std::fmt::Debug for TokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TokenStore {{ path: {:?}, hubs: {} }}", self.path, self.memory.lock().unwrap().len())
    }
}

/// Keys ignore case and surrounding space, as hub ids are compared.
fn key(hub_id: &str) -> String {
    hub_id.trim().to_lowercase()
}

impl TokenStore {
    /// The store in `dir` (created on the first write), or in memory only.
    pub fn open(dir: Option<&Path>) -> TokenStore {
        let path = dir.map(|d| d.join(TOKENS_FILE));
        let memory = path.as_deref().map(load).unwrap_or_default();
        TokenStore { path, memory: Mutex::new(memory) }
    }

    pub fn in_memory() -> TokenStore {
        TokenStore::open(None)
    }

    pub fn token(&self, hub_id: &str) -> Option<String> {
        // Re-read: another instance of the app may have paired meanwhile.
        if let Some(p) = &self.path {
            let fresh = load(p);
            let mut m = self.memory.lock().unwrap();
            *m = fresh;
            return m.get(&key(hub_id)).cloned();
        }
        self.memory.lock().unwrap().get(&key(hub_id)).cloned()
    }

    pub fn set_token(&self, hub_id: &str, token: &str) {
        let mut m = self.memory.lock().unwrap();
        if let Some(p) = &self.path {
            *m = load(p);
        }
        m.insert(key(hub_id), token.to_string());
        self.save(&m);
    }

    pub fn remove_token(&self, hub_id: &str) {
        let mut m = self.memory.lock().unwrap();
        if let Some(p) = &self.path {
            *m = load(p);
        }
        if m.remove(&key(hub_id)).is_some() {
            self.save(&m);
        }
    }

    pub fn has_token(&self, hub_id: &str) -> bool {
        self.token(hub_id).is_some()
    }

    fn save(&self, all: &BTreeMap<String, String>) {
        let Some(path) = &self.path else { return };
        let bytes = serde_json::to_vec_pretty(all).unwrap_or_default();
        if let Err(e) = write_private(path, &bytes) {
            log::warn!("link client: could not save {}: {e}", path.display());
        }
    }
}

/// The stored tokens; empty when there are none or the file cannot be read
/// (damaged, another user's): pairing again is the remedy.
fn load(path: &Path) -> BTreeMap<String, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<BTreeMap<String, String>>(&bytes).unwrap_or_else(|_| {
            log::warn!("link client: {} is damaged; hubs will ask to pair again", path.display());
            BTreeMap::new()
        }),
        Err(_) => BTreeMap::new(),
    }
}

/// Writes `bytes` to a mode-0600 file beside `path` and renames it over, so
/// a crash mid-write cannot lose every token and no other user can read it.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dspi-tokens-{name}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn tokens_are_keyed_by_hub_id_ignoring_case_and_persist() {
        let dir = temp_dir("persist");
        let s = TokenStore::open(Some(&dir));
        assert_eq!(s.token("Hub-A"), None);
        s.set_token(" Hub-A ", "secret-a");
        s.set_token("hub-b", "secret-b");
        assert_eq!(s.token("hub-a").as_deref(), Some("secret-a"));
        let again = TokenStore::open(Some(&dir));
        assert_eq!(again.token("HUB-B").as_deref(), Some("secret-b"));
        again.remove_token("hub-a");
        assert_eq!(s.token("hub-a"), None, "the other instance re-reads the file");
        assert_eq!(s.token("hub-b").as_deref(), Some("secret-b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_is_private_and_written_atomically() {
        let dir = temp_dir("mode");
        let s = TokenStore::open(Some(&dir));
        s.set_token("hub", "t");
        let path = dir.join(TOKENS_FILE);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!dir.join("link-tokens.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_reads_as_no_tokens() {
        let dir = temp_dir("damaged");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(TOKENS_FILE), b"{not json").unwrap();
        let s = TokenStore::open(Some(&dir));
        assert_eq!(s.token("hub"), None);
        s.set_token("hub", "t");
        assert_eq!(TokenStore::open(Some(&dir)).token("hub").as_deref(), Some("t"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debug_never_shows_a_token() {
        let s = TokenStore::in_memory();
        s.set_token("hub", "very-secret");
        assert!(!format!("{s:?}").contains("very-secret"));
    }
}
