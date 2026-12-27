//! The hub's identity, access mode and paired clients (spec 6.1–6.2, 7.3),
//! persisted to `link-auth.json`.
//!
//! Port of the Windows `LinkAuthStore` (itself the macOS `AuthStore` with a
//! stricter loader): a token is 32 random bytes sent once as base64url, and
//! only its SHA-256 is kept; the PIN window lasts 120 s and closes after five
//! wrong PINs; an address with five failures in a minute is refused for a
//! minute; changing the access mode revokes every client. A store file that
//! cannot be read right now is never overwritten (the hub runs from a fresh
//! identity in memory); a damaged one is kept aside as `.corrupt`. Either
//! way the hub then requires pairing (unlike macOS and Windows, which fall
//! back to open access).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::clock::{iso8601, parse_iso8601, Clock};
use super::events::OrderedEvents;
use crate::link::messages::{pin_source, AuthClient, AuthMode};
use crate::link::policy::Role;
use crate::link::status::error_code;

pub const FAILURE_LIMIT: usize = 5;
pub const RATE_WINDOW: Duration = Duration::from_secs(60);
pub const PAIRING_TTL: Duration = Duration::from_secs(120);
pub const MAX_CLIENT_NAME_LEN: usize = 64;
pub const MAX_HUB_NAME_BYTES: usize = 63;
const TOKEN_BYTES: usize = 32;
const STORE_VERSION: i64 = 1;
const LEDGER_SWEEP_THRESHOLD: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthFailure {
    NoPairingActive,
    WrongPin,
    Expired,
    RateLimited,
    UnknownToken,
}

impl AuthFailure {
    /// The spec 7.1 error code for a failed `auth.*`.
    pub fn error_code(self) -> &'static str {
        if self == AuthFailure::RateLimited {
            error_code::RATE_LIMITED
        } else {
            error_code::UNAUTHENTICATED
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedClient {
    pub cid: i64,
    pub name: String,
    pub role: Role,
    pub created: SystemTime,
    pub last_seen: Option<SystemTime>,
    /// Lowercase hex SHA-256 of the token.
    pub token_hash: String,
}

impl PairedClient {
    /// The `auth.list` entry.
    pub fn to_wire(&self, online: Option<bool>) -> AuthClient {
        AuthClient {
            cid: self.cid,
            name: self.name.clone(),
            role: self.role,
            created: Some(iso8601(self.created)),
            last_seen: self.last_seen.map(iso8601),
            online,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthEvent {
    HubNameChanged(String),
    AuthModeChanged(AuthMode),
    ClientRevoked(i64),
    ClientRoleChanged { cid: i64, role: Role },
    /// Anything shown in the settings changed (clients, window, names).
    Changed,
}

type Listener = Arc<dyn Fn(&AuthEvent) + Send + Sync>;

struct Persisted {
    hub_id: String,
    hub_name: String,
    auth_mode: AuthMode,
    next_cid: i64,
    clients: Vec<PairedClient>,
}

struct State {
    p: Persisted,
    pin: Option<String>,
    pin_expiry: Option<Instant>,
    pin_wall_expiry: Option<SystemTime>,
    pin_failures: usize,
    failures: HashMap<String, Vec<Instant>>,
    blocked_until: HashMap<String, Instant>,
}

pub struct AuthStore {
    path: Option<PathBuf>,
    persist: bool,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
    events: OrderedEvents,
    listeners: Mutex<Vec<Listener>>,
}

impl AuthStore {
    /// Loads `path` (none: memory only, for tests). A missing file starts a
    /// new hub, in access mode none, and saves it.
    pub fn open(path: Option<PathBuf>, clock: Arc<dyn Clock>) -> Self {
        let mut persist = path.is_some();
        // Deliberate deviation from macOS (`AuthStore.swift`) and Windows
        // (`LinkAuthStore.cs`), which start an unreadable or damaged store in
        // open access: a store this hub had and cannot use now fails closed,
        // to pairing with no clients, so a truncated file after a power loss
        // never makes every client on the LAN an admin. Only a store that was
        // never there (a new installation) starts open, as on both.
        let (p, save) = match path.as_deref().map(load) {
            Some(Loaded::State(p)) => (p, false),
            Some(Loaded::Unreadable) => {
                // Held by a scan or a backup right now: run from a fresh
                // identity in memory, but never write it over the real one, or
                // every paired client would have to pair again.
                persist = false;
                (fresh_requiring_pairing(), false)
            }
            Some(Loaded::Damaged) => (fresh_requiring_pairing(), true),
            Some(Loaded::Missing) | None => (fresh(), true),
        };
        let store = AuthStore {
            path,
            persist,
            clock,
            state: Mutex::new(State {
                p,
                pin: None,
                pin_expiry: None,
                pin_wall_expiry: None,
                pin_failures: 0,
                failures: HashMap::new(),
                blocked_until: HashMap::new(),
            }),
            events: OrderedEvents::default(),
            listeners: Mutex::new(Vec::new()),
        };
        if save {
            store.save_locked(&store.state.lock().unwrap());
        }
        store
    }

    /// Adds a listener (the hub, the settings UI). Events run outside the
    /// store's lock, in the order they happened.
    pub fn add_listener(&self, f: impl Fn(&AuthEvent) + Send + Sync + 'static) {
        self.listeners.lock().unwrap().push(Arc::new(f));
    }

    fn post(&self, e: AuthEvent) {
        let listeners = self.listeners.lock().unwrap().clone();
        if !listeners.is_empty() {
            self.events.post(move || {
                for l in &listeners {
                    l(&e);
                }
            });
        }
    }

    // ── Identity and mode ──

    pub fn hub_id(&self) -> String {
        self.state.lock().unwrap().p.hub_id.clone()
    }

    pub fn hub_name(&self) -> String {
        self.state.lock().unwrap().p.hub_name.clone()
    }

    pub fn set_hub_name(&self, value: &str) {
        let name = clean_hub_name(value);
        {
            let mut st = self.state.lock().unwrap();
            if st.p.hub_name == name {
                return;
            }
            st.p.hub_name = name.clone();
            self.save_locked(&st);
            self.post(AuthEvent::HubNameChanged(name));
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
    }

    pub fn auth_mode(&self) -> AuthMode {
        self.state.lock().unwrap().p.auth_mode
    }

    /// Changing the mode revokes every client (spec 6.1): a token issued
    /// under one policy is not carried into another.
    pub fn set_auth_mode(&self, mode: AuthMode) {
        {
            let mut st = self.state.lock().unwrap();
            if st.p.auth_mode == mode {
                return;
            }
            st.p.auth_mode = mode;
            if mode == AuthMode::None {
                clear_pin(&mut st);
            }
            let revoked: Vec<i64> = st.p.clients.drain(..).map(|c| c.cid).collect();
            for &cid in &revoked {
                self.post(AuthEvent::ClientRevoked(cid));
            }
            if !revoked.is_empty() {
                log::info!("link hub: auth mode {}, revoked {} client(s)", mode.as_str(), revoked.len());
            }
            self.save_locked(&st);
            self.post(AuthEvent::AuthModeChanged(mode));
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
    }

    pub fn pin_source(&self) -> &'static str {
        pin_source::WINDOW
    }

    // ── Pairing window ──

    pub fn active_pin(&self) -> Option<String> {
        let st = self.state.lock().unwrap();
        self.window_open(&st).then(|| st.pin.clone()).flatten()
    }

    pub fn pairing_expires(&self) -> Option<SystemTime> {
        let st = self.state.lock().unwrap();
        if self.window_open(&st) {
            st.pin_wall_expiry
        } else {
            None
        }
    }

    /// Opens (or reopens with a new PIN) the 120 s pairing window.
    pub fn begin_pairing(&self) -> String {
        let pin = make_pin(random_u32);
        {
            let mut st = self.state.lock().unwrap();
            st.pin = Some(pin.clone());
            st.pin_expiry = Some(self.clock.now() + PAIRING_TTL);
            st.pin_wall_expiry = Some(self.clock.wall() + PAIRING_TTL);
            st.pin_failures = 0;
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
        pin
    }

    pub fn cancel_pairing(&self) {
        {
            let mut st = self.state.lock().unwrap();
            if st.pin.is_none() {
                return;
            }
            clear_pin(&mut st);
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
    }

    /// Clears a window that has run out (posts a change for the UI). Checks
    /// and clears under one lock, so a window opened meanwhile is never
    /// mistaken for the expired one.
    pub fn clear_expired_pairing(&self) {
        {
            let mut st = self.state.lock().unwrap();
            if st.pin.is_none() || self.window_open(&st) {
                return;
            }
            clear_pin(&mut st);
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
    }

    fn window_open(&self, st: &State) -> bool {
        st.pin.is_some() && st.pin_expiry.is_some_and(|e| self.clock.now() < e)
    }

    // ── Pairing and authentication ──

    /// `auth.pair`: on success the client is stored and the token returned
    /// (the only time it exists outside the client).
    pub fn pair(&self, pin: &str, client_name: &str, role: Role, peer: &str) -> Result<(PairedClient, String), AuthFailure> {
        let result = {
            let mut st = self.state.lock().unwrap();
            let now = self.clock.now();
            if is_blocked(&mut st, peer, now) {
                return Err(AuthFailure::RateLimited);
            }
            let Some(expected) = st.pin.clone() else {
                note_failure(&mut st, peer, now);
                return Err(AuthFailure::NoPairingActive);
            };
            if st.pin_expiry.is_none_or(|e| now >= e) {
                // A window that has run out is gone for good.
                clear_pin(&mut st);
                note_failure(&mut st, peer, now);
                self.post(AuthEvent::Changed);
                Err(AuthFailure::Expired)
            } else if !fixed_time_eq(pin.as_bytes(), expected.as_bytes()) {
                note_failure(&mut st, peer, now);
                st.pin_failures += 1;
                if st.pin_failures >= FAILURE_LIMIT {
                    clear_pin(&mut st);
                    self.post(AuthEvent::Changed);
                    log::info!("link hub: pairing window closed after 5 wrong PINs");
                }
                Err(AuthFailure::WrongPin)
            } else {
                clear_pin(&mut st);
                clear_failures(&mut st, peer);
                let mut raw = [0u8; TOKEN_BYTES];
                fill_random(&mut raw);
                let cid = st.p.next_cid;
                st.p.next_cid += 1;
                let now = whole_seconds(self.clock.wall());
                let client = PairedClient {
                    cid,
                    name: clean_client_name(client_name),
                    role,
                    created: now,
                    // Pairing signs it in
                    last_seen: Some(now),
                    token_hash: hash_hex(&raw),
                };
                st.p.clients.push(client.clone());
                self.save_locked(&st);
                self.post(AuthEvent::Changed);
                log::info!("link hub: paired client {} as {}", client.cid, client.role.as_str());
                Ok((client, base64url(&raw)))
            }
        };
        self.events.drain();
        result
    }

    /// `auth.token`.
    pub fn authenticate(&self, token: &str, peer: &str) -> Result<PairedClient, AuthFailure> {
        let client = {
            let mut st = self.state.lock().unwrap();
            let now = self.clock.now();
            if is_blocked(&mut st, peer, now) {
                return Err(AuthFailure::RateLimited);
            }
            let index = decode_base64url(token).and_then(|raw| {
                let hash = Sha256::digest(&raw);
                // Fixed-time; every stored hash is 64 hex digits.
                st.p.clients.iter().position(|c| hex_decode(&c.token_hash).is_some_and(|h| fixed_time_eq(&h, &hash)))
            });
            let Some(i) = index else {
                note_failure(&mut st, peer, now);
                return Err(AuthFailure::UnknownToken);
            };
            clear_failures(&mut st, peer);
            st.p.clients[i].last_seen = Some(whole_seconds(self.clock.wall()));
            let c = st.p.clients[i].clone();
            self.save_locked(&st);
            self.post(AuthEvent::Changed);
            c
        };
        self.events.drain();
        Ok(client)
    }

    pub fn is_blocked(&self, peer: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        let now = self.clock.now();
        is_blocked(&mut st, peer, now)
    }

    // ── Client management (admin) ──

    pub fn clients(&self) -> Vec<PairedClient> {
        self.state.lock().unwrap().p.clients.clone()
    }

    pub fn client(&self, cid: i64) -> Option<PairedClient> {
        self.state.lock().unwrap().p.clients.iter().find(|c| c.cid == cid).cloned()
    }

    pub fn revoke(&self, cid: i64) -> bool {
        {
            let mut st = self.state.lock().unwrap();
            let before = st.p.clients.len();
            st.p.clients.retain(|c| c.cid != cid);
            if st.p.clients.len() == before {
                return false;
            }
            self.save_locked(&st);
            self.post(AuthEvent::ClientRevoked(cid));
            self.post(AuthEvent::Changed);
            log::info!("link hub: revoked client {cid}");
        }
        self.events.drain();
        true
    }

    pub fn set_role(&self, cid: i64, role: Role) -> bool {
        {
            let mut st = self.state.lock().unwrap();
            let Some(c) = st.p.clients.iter_mut().find(|c| c.cid == cid) else { return false };
            if c.role == role {
                return true;
            }
            c.role = role;
            self.save_locked(&st);
            self.post(AuthEvent::ClientRoleChanged { cid, role });
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
        true
    }

    pub fn rename_client(&self, cid: i64, name: &str) -> bool {
        {
            let mut st = self.state.lock().unwrap();
            let clean = clean_client_name(name);
            let Some(c) = st.p.clients.iter_mut().find(|c| c.cid == cid) else { return false };
            if c.name == clean {
                return true;
            }
            c.name = clean;
            self.save_locked(&st);
            self.post(AuthEvent::Changed);
        }
        self.events.drain();
        true
    }

    // ── Persistence ──

    fn save_locked(&self, st: &State) {
        if !self.persist {
            return;
        }
        let Some(path) = &self.path else { return };
        let clients: Vec<Value> = st
            .p
            .clients
            .iter()
            .map(|c| {
                let mut m = Map::new();
                m.insert("cid".into(), json!(c.cid));
                m.insert("name".into(), json!(c.name));
                m.insert("role".into(), json!(c.role.as_str()));
                m.insert("created".into(), json!(iso8601(c.created)));
                if let Some(t) = c.last_seen {
                    m.insert("last_seen".into(), json!(iso8601(t)));
                }
                m.insert("token_hash".into(), json!(c.token_hash));
                Value::Object(m)
            })
            .collect();
        let doc = json!({
            "version": STORE_VERSION,
            "hub_id": st.p.hub_id,
            "hub_name": st.p.hub_name,
            "auth_mode": st.p.auth_mode.as_str(),
            "next_cid": st.p.next_cid,
            "clients": clients,
        });
        let bytes = serde_json::to_vec_pretty(&doc).unwrap_or_default();
        // Written aside and moved over, so a crash mid-write can't lose the
        // hub id and every pairing. A failure keeps the hub working from
        // memory; the next change tries again.
        if let Err(e) = super::registry::write_atomic(path, &bytes) {
            log::warn!("link hub: could not save the auth store: {e}");
        }
    }
}

// ── Rate limiting and the window (lock held) ──

fn clear_pin(st: &mut State) {
    st.pin = None;
    st.pin_expiry = None;
    st.pin_wall_expiry = None;
    st.pin_failures = 0;
}

fn is_blocked(st: &mut State, peer: &str, now: Instant) -> bool {
    let Some(&until) = st.blocked_until.get(peer) else { return false };
    if now < until {
        return true;
    }
    // The block has lapsed: the address starts again from a clean slate.
    clear_failures(st, peer);
    false
}

fn note_failure(st: &mut State, peer: &str, now: Instant) {
    if !st.failures.contains_key(peer) && st.failures.len() >= LEDGER_SWEEP_THRESHOLD {
        sweep_ledger(st, now);
    }
    let recent = st.failures.entry(peer.to_string()).or_default();
    recent.retain(|&t| now.saturating_duration_since(t) < RATE_WINDOW);
    recent.push(now);
    // The block runs 60 s from the fifth failure. That fifth attempt still
    // gets its own error; the sixth is refused outright.
    if recent.len() >= FAILURE_LIMIT {
        st.blocked_until.insert(peer.to_string(), now + RATE_WINDOW);
        log::info!("link hub: blocking {peer} for 60 s after {FAILURE_LIMIT} failed attempts");
    }
}

fn clear_failures(st: &mut State, peer: &str) {
    st.failures.remove(peer);
    st.blocked_until.remove(peer);
}

fn sweep_ledger(st: &mut State, now: Instant) {
    let peers: Vec<String> = st.failures.keys().cloned().collect();
    for peer in peers {
        let blocked = st.blocked_until.get(&peer).is_some_and(|&u| now < u);
        let stale = st.failures[&peer].iter().all(|&t| now.saturating_duration_since(t) >= RATE_WINDOW);
        if !blocked && stale {
            clear_failures(st, &peer);
        }
    }
    let lapsed: Vec<String> = st.blocked_until.iter().filter(|(_, &u)| now >= u).map(|(p, _)| p.clone()).collect();
    for peer in lapsed {
        clear_failures(st, &peer);
    }
}

// ── Loading ──

enum Loaded {
    State(Persisted),
    Missing,
    Unreadable,
    Damaged,
}

fn fresh() -> Persisted {
    Persisted { hub_id: uuid_v4(), hub_name: default_hub_name(), auth_mode: AuthMode::None, next_cid: 1, clients: vec![] }
}

/// A fresh identity in pairing mode with no clients: what a store that
/// cannot be used falls back to (see [`AuthStore::open`]).
fn fresh_requiring_pairing() -> Persisted {
    Persisted { auth_mode: AuthMode::Pin, ..fresh() }
}

fn load(path: &std::path::Path) -> Loaded {
    if !path.exists() {
        return Loaded::Missing;
    }
    // A scan or a backup can hold the file for a moment.
    let mut attempt = 0;
    let bytes = loop {
        match std::fs::read(path) {
            Ok(b) => break b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
            Err(e) => {
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(100 * (attempt + 1)));
                    attempt += 1;
                    continue;
                }
                log::warn!("link hub: could not read the auth store, running without it this time: {e}");
                return Loaded::Unreadable;
            }
        }
    };
    match parse_store(&bytes) {
        Some(p) => Loaded::State(p),
        None => {
            log::warn!("link hub: the auth store is damaged; starting a fresh hub (old file kept as .corrupt)");
            let mut corrupt = path.as_os_str().to_owned();
            corrupt.push(".corrupt");
            let _ = std::fs::copy(path, PathBuf::from(corrupt));
            Loaded::Damaged
        }
    }
}

/// Lenient: a client entry that cannot be matched or told apart is dropped
/// (that client pairs again) rather than sinking the store; a damaged
/// document or a missing hub id is `None`.
fn parse_store(bytes: &[u8]) -> Option<Persisted> {
    let obj = match serde_json::from_slice::<Value>(bytes).ok()? {
        Value::Object(o) => o,
        _ => return None,
    };
    let hub_id = obj.get("hub_id")?.as_str().filter(|s| is_uuid(s))?.to_ascii_lowercase();
    let hub_name = obj.get("hub_name").and_then(Value::as_str).unwrap_or("");
    let hub_name = if hub_name.trim().is_empty() { default_hub_name() } else { hub_name.to_string() };
    // An unknown mode fails safe to pin.
    let auth_mode = match obj.get("auth_mode") {
        None | Some(Value::Null) => AuthMode::None,
        Some(Value::String(s)) if s == "none" => AuthMode::None,
        Some(_) => AuthMode::Pin,
    };
    let mut seen = std::collections::HashSet::new();
    let clients: Vec<PairedClient> = obj
        .get("clients")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(parse_client).filter(|c| seen.insert(c.cid)).collect())
        .unwrap_or_default();
    let floor = clients.iter().map(|c| c.cid).max().map_or(1, |m| m + 1);
    let next_cid = obj.get("next_cid").and_then(Value::as_i64).unwrap_or(1).max(floor);
    Some(Persisted { hub_id, hub_name, auth_mode, next_cid, clients })
}

fn parse_client(v: &Value) -> Option<PairedClient> {
    let cid = v.get("cid")?.as_i64().filter(|&c| c > 0)?;
    let name = v.get("name")?.as_str()?.to_string();
    let role = Role::parse(v.get("role")?.as_str()?)?;
    let token_hash = v.get("token_hash")?.as_str().filter(|h| is_hash_hex(h))?.to_string();
    let created = v.get("created").and_then(Value::as_str).and_then(parse_iso8601).unwrap_or(SystemTime::UNIX_EPOCH);
    let last_seen = v.get("last_seen").and_then(Value::as_str).and_then(parse_iso8601);
    Some(PairedClient { cid, name, role, created, last_seen, token_hash })
}

// ── Names ──

/// The `hub_name` as stored: control characters dropped, trimmed, at most
/// 63 UTF-8 bytes (it goes in an mDNS TXT record); blank is the default.
pub fn clean_hub_name(value: &str) -> String {
    let mut name: String = value.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
    while name.len() > MAX_HUB_NAME_BYTES {
        name.pop();
    }
    let name = name.trim().to_string();
    if name.is_empty() {
        default_hub_name()
    } else {
        name
    }
}

pub fn clean_client_name(value: &str) -> String {
    let mut kept: String = value.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
    if kept.chars().count() > MAX_CLIENT_NAME_LEN {
        kept = kept.chars().take(MAX_CLIENT_NAME_LEN).collect::<String>().trim_end().to_string();
    }
    if kept.is_empty() {
        "Unnamed client".into()
    } else {
        kept
    }
}

/// `"<host> DSPi Console"`.
pub fn default_hub_name() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "Linux".into());
    let host = host.split('.').next().unwrap_or(&host).to_string();
    let mut name = format!("{host} DSPi Console");
    while name.len() > MAX_HUB_NAME_BYTES {
        name.pop();
    }
    name
}

// ── Token and PIN helpers ──

pub fn hash_hex(raw: &[u8]) -> String {
    Sha256::digest(raw).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn base64url(raw: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

/// Unpadded or padded base64url; `None` for anything else or over 1024
/// characters.
pub fn decode_base64url(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() > 1024 {
        return None;
    }
    let trimmed = text.trim_end_matches('=');
    if trimmed.len() % 4 == 1 {
        return None;
    }
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(trimmed).ok()
}

/// A uniform six-digit PIN: values in the uneven top of the u32 range are
/// drawn again.
pub fn make_pin(mut next_u32: impl FnMut() -> u32) -> String {
    const RANGE: u32 = 1_000_000;
    const LIMIT: u32 = u32::MAX - u32::MAX % RANGE;
    let mut v = next_u32();
    while v >= LIMIT {
        v = next_u32();
    }
    format!("{:06}", v % RANGE)
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    fill_random(&mut b);
    u32::from_le_bytes(b)
}

fn fill_random(buf: &mut [u8]) {
    // The OS generator does not fail on Linux once booted; if it ever does,
    // refusing to mint a guessable token is the only safe answer.
    getrandom::fill(buf).expect("the system random generator failed");
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    fill_random(&mut b);
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { *c == b'-' } else { c.is_ascii_hexdigit() })
        && s != "00000000-0000-0000-0000-000000000000"
}

fn is_hash_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn fixed_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn whole_seconds(t: SystemTime) -> SystemTime {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::hub::clock::ManualClock;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dspi-link-auth-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("link-auth.json")
    }

    fn store() -> (Arc<ManualClock>, AuthStore) {
        let c = Arc::new(ManualClock::new());
        (c.clone(), AuthStore::open(None, c))
    }

    fn events(s: &AuthStore) -> Arc<Mutex<Vec<AuthEvent>>> {
        let e = Arc::new(Mutex::new(vec![]));
        let e2 = Arc::clone(&e);
        s.add_listener(move |ev| e2.lock().unwrap().push(ev.clone()));
        e
    }

    #[test]
    fn a_new_hub_is_open_with_an_id_and_a_name() {
        let (_c, s) = store();
        assert_eq!(s.auth_mode(), AuthMode::None);
        assert!(is_uuid(&s.hub_id()));
        assert!(s.hub_name().ends_with(" DSPi Console"));
        assert_eq!(s.pin_source(), "window");
    }

    #[test]
    fn pairing_mints_a_token_that_authenticates() {
        let (_c, s) = store();
        s.set_auth_mode(AuthMode::Pin);
        let pin = s.begin_pairing();
        assert_eq!(pin.len(), 6);
        assert_eq!(s.active_pin(), Some(pin.clone()));
        let (client, token) = s.pair(&pin, "  Laptop\n ", Role::Control, "10.0.0.2").unwrap();
        assert_eq!(client.cid, 1);
        assert_eq!(client.name, "Laptop");
        assert_eq!(client.role, Role::Control);
        assert!(client.last_seen.is_some(), "connected, not \"Never connected\"");
        assert_eq!(token.len(), 43, "32 bytes, base64url without padding");
        assert!(!token.contains('='));
        assert_eq!(client.token_hash, hash_hex(&decode_base64url(&token).unwrap()));
        assert_eq!(s.active_pin(), None, "a pairing closes the window");
        let back = s.authenticate(&token, "10.0.0.2").unwrap();
        assert_eq!(back.cid, 1);
        assert!(back.last_seen.is_some());
        assert_eq!(s.authenticate(&format!("{token}="), "x").unwrap().cid, 1, "padding is accepted");
        assert_eq!(s.authenticate("AAAA", "10.0.0.2"), Err(AuthFailure::UnknownToken));
    }

    #[test]
    fn the_window_expires_after_120_s() {
        let (c, s) = store();
        let pin = s.begin_pairing();
        assert!(s.pairing_expires().is_some());
        c.advance(Duration::from_secs(121));
        assert_eq!(s.active_pin(), None);
        assert_eq!(s.pair(&pin, "x", Role::Viewer, "p").unwrap_err(), AuthFailure::Expired);
        assert_eq!(s.pair(&pin, "x", Role::Viewer, "p").unwrap_err(), AuthFailure::NoPairingActive);
    }

    /// The service's expiry sweep clears only a window that ran out: one
    /// opened just before it runs stays open.
    #[test]
    fn clearing_an_expired_window_leaves_an_open_one() {
        let (c, s) = store();
        let e = events(&s);
        s.clear_expired_pairing();
        assert!(e.lock().unwrap().is_empty(), "no window, nothing to clear");
        let pin = s.begin_pairing();
        s.clear_expired_pairing();
        assert_eq!(s.active_pin(), Some(pin.clone()));
        c.advance(Duration::from_secs(121));
        e.lock().unwrap().clear();
        s.clear_expired_pairing();
        assert_eq!(*e.lock().unwrap(), vec![AuthEvent::Changed]);
        assert_eq!(s.pair(&pin, "x", Role::Viewer, "p").unwrap_err(), AuthFailure::NoPairingActive);
    }

    #[test]
    fn five_wrong_pins_close_the_window_and_block_the_address() {
        let (c, s) = store();
        let pin = s.begin_pairing();
        let wrong = if pin == "000000" { "000001" } else { "000000" };
        for _ in 0..4 {
            assert_eq!(s.pair(wrong, "x", Role::Viewer, "a").unwrap_err(), AuthFailure::WrongPin);
        }
        assert_eq!(s.pair(wrong, "x", Role::Viewer, "b").unwrap_err(), AuthFailure::WrongPin);
        assert_eq!(s.active_pin(), None, "five wrong PINs in all close the window");
        // Address a has four failures: one more blocks it.
        assert_eq!(s.authenticate("nope", "a"), Err(AuthFailure::UnknownToken));
        assert!(s.is_blocked("a"));
        assert_eq!(s.authenticate("nope", "a"), Err(AuthFailure::RateLimited));
        assert_eq!(AuthFailure::RateLimited.error_code(), "rate_limited");
        assert_eq!(AuthFailure::WrongPin.error_code(), "unauthenticated");
        assert!(!s.is_blocked("b"));
        c.advance(Duration::from_secs(60));
        assert!(!s.is_blocked("a"), "the block lapses after a minute");
    }

    #[test]
    fn failures_older_than_the_window_do_not_count() {
        let (c, s) = store();
        for _ in 0..4 {
            let _ = s.authenticate("nope", "a");
        }
        c.advance(Duration::from_secs(61));
        let _ = s.authenticate("nope", "a");
        assert!(!s.is_blocked("a"));
    }

    #[test]
    fn changing_the_mode_revokes_every_client() {
        let (_c, s) = store();
        let pin = s.begin_pairing();
        s.pair(&pin, "a", Role::Admin, "p").unwrap();
        let pin = s.begin_pairing();
        s.pair(&pin, "b", Role::Viewer, "p").unwrap();
        let ev = events(&s);
        s.set_auth_mode(AuthMode::Pin);
        assert!(s.clients().is_empty());
        let ev = ev.lock().unwrap();
        assert_eq!(&ev[..3], &[AuthEvent::ClientRevoked(1), AuthEvent::ClientRevoked(2), AuthEvent::AuthModeChanged(AuthMode::Pin)]);
    }

    #[test]
    fn mode_none_closes_the_window() {
        let (_c, s) = store();
        s.set_auth_mode(AuthMode::Pin);
        s.begin_pairing();
        s.set_auth_mode(AuthMode::None);
        assert_eq!(s.active_pin(), None);
    }

    #[test]
    fn revoke_set_role_and_rename() {
        let (_c, s) = store();
        let pin = s.begin_pairing();
        let (c, token) = s.pair(&pin, "a", Role::Admin, "p").unwrap();
        let ev = events(&s);
        assert!(s.set_role(c.cid, Role::Viewer));
        assert!(s.set_role(c.cid, Role::Viewer));
        assert!(s.rename_client(c.cid, &"n".repeat(80)));
        assert_eq!(s.client(c.cid).unwrap().name.len(), 64);
        assert!(s.rename_client(c.cid, "\u{7}"));
        assert_eq!(s.client(c.cid).unwrap().name, "Unnamed client");
        assert!(s.revoke(c.cid));
        assert!(!s.revoke(c.cid));
        assert!(!s.set_role(99, Role::Admin));
        assert_eq!(s.authenticate(&token, "p"), Err(AuthFailure::UnknownToken));
        let ev = ev.lock().unwrap();
        assert!(ev.contains(&AuthEvent::ClientRoleChanged { cid: 1, role: Role::Viewer }));
        assert_eq!(ev.iter().filter(|e| matches!(e, AuthEvent::ClientRoleChanged { .. })).count(), 1);
        assert!(ev.contains(&AuthEvent::ClientRevoked(1)));
    }

    #[test]
    fn hub_names_are_cleaned() {
        let (_c, s) = store();
        let ev = events(&s);
        s.set_hub_name("  Studio\u{1} ");
        assert_eq!(s.hub_name(), "Studio");
        s.set_hub_name("Studio");
        assert_eq!(ev.lock().unwrap().iter().filter(|e| matches!(e, AuthEvent::HubNameChanged(_))).count(), 1);
        s.set_hub_name(&"é".repeat(40));
        assert!(s.hub_name().len() <= 63);
        assert_eq!(s.hub_name().chars().count(), 31);
        s.set_hub_name("   ");
        assert!(s.hub_name().ends_with("DSPi Console"));
    }

    #[test]
    fn the_store_persists_and_reloads() {
        let path = tmp("persist");
        let c = Arc::new(ManualClock::new());
        let s = AuthStore::open(Some(path.clone()), c.clone());
        s.set_auth_mode(AuthMode::Pin);
        s.set_hub_name("Rack");
        let pin = s.begin_pairing();
        let (client, token) = s.pair(&pin, "Phone", Role::Control, "p").unwrap();
        let id = s.hub_id();
        let again = AuthStore::open(Some(path.clone()), c.clone());
        assert_eq!(again.hub_id(), id);
        assert_eq!(again.hub_name(), "Rack");
        assert_eq!(again.auth_mode(), AuthMode::Pin);
        assert_eq!(again.clients(), vec![client]);
        assert_eq!(again.authenticate(&token, "p").unwrap().cid, 1);
        let doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["auth_mode"], "pin");
        assert_eq!(doc["next_cid"], 2);
        assert!(doc["clients"][0]["token_hash"].as_str().unwrap().len() == 64);
        assert!(doc["clients"][0]["created"].as_str().unwrap().ends_with('Z'));
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_damaged_store_is_kept_aside_and_replaced() {
        let path = tmp("damaged");
        std::fs::write(&path, b"{oops").unwrap();
        let s = AuthStore::open(Some(path.clone()), Arc::new(ManualClock::new()));
        assert_eq!(s.auth_mode(), AuthMode::Pin, "a damaged store fails closed");
        assert!(s.clients().is_empty());
        let mut corrupt = path.as_os_str().to_owned();
        corrupt.push(".corrupt");
        assert_eq!(std::fs::read(PathBuf::from(corrupt)).unwrap(), b"{oops");
        let doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["hub_id"], s.hub_id());
        assert_eq!(doc["auth_mode"], "pin");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_missing_store_starts_open_and_the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = tmp("missing");
        let s = AuthStore::open(Some(path.clone()), Arc::new(ManualClock::new()));
        assert_eq!(s.auth_mode(), AuthMode::None, "a new installation starts open, as on macOS and Windows");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn bad_client_entries_are_dropped_and_next_cid_kept_ahead() {
        let path = tmp("lenient");
        let good = "a".repeat(64);
        let doc = json!({
            "version": 1,
            "hub_id": "8D1E0C3A-1111-4222-8333-444455556666",
            "hub_name": "",
            "auth_mode": "fortress",
            "next_cid": 2,
            "clients": [
                {"cid": 7, "name": "ok", "role": "control", "created": "2026-01-01T00:00:00Z", "token_hash": good},
                {"cid": 7, "name": "dup", "role": "control", "token_hash": good},
                {"cid": 0, "name": "zero", "role": "control", "token_hash": good},
                {"cid": 8, "name": "badrole", "role": "owner", "token_hash": good},
                {"cid": 9, "name": "badhash", "role": "viewer", "token_hash": "ABC"},
                "nonsense"
            ]
        });
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
        let s = AuthStore::open(Some(path.clone()), Arc::new(ManualClock::new()));
        assert_eq!(s.hub_id(), "8d1e0c3a-1111-4222-8333-444455556666");
        assert_eq!(s.auth_mode(), AuthMode::Pin, "an unknown mode fails safe");
        assert!(s.hub_name().ends_with("DSPi Console"));
        assert_eq!(s.clients().iter().map(|c| c.cid).collect::<Vec<_>>(), vec![7]);
        let pin = s.begin_pairing();
        assert_eq!(s.pair(&pin, "n", Role::Viewer, "p").unwrap().0.cid, 8);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_unreadable_store_is_never_overwritten() {
        let path = tmp("unreadable");
        // A directory where the file should be: reading fails every time.
        std::fs::create_dir_all(&path).unwrap();
        let s = AuthStore::open(Some(path.clone()), Arc::new(ManualClock::new()));
        assert_eq!(s.auth_mode(), AuthMode::Pin, "an unreadable store fails closed");
        assert!(s.clients().is_empty());
        s.set_hub_name("Changed");
        assert!(path.is_dir(), "nothing was written over it");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pins_are_uniform_six_digits() {
        assert_eq!(make_pin(|| 42), "000042");
        let mut draws = vec![u32::MAX, 4_294_000_000, 1_234_567].into_iter();
        assert_eq!(make_pin(|| draws.next().unwrap()), "234567", "values at or above the limit are redrawn");
        assert_eq!(make_pin(|| 4_293_999_999), "999999");
    }

    #[test]
    fn base64url_edges() {
        assert_eq!(decode_base64url(""), None);
        assert_eq!(decode_base64url("A"), None);
        assert_eq!(decode_base64url("AA"), Some(vec![0]));
        assert_eq!(decode_base64url("AAA"), Some(vec![0, 0]));
        assert_eq!(decode_base64url("-_8"), Some(vec![0xFB, 0xFF]));
        assert_eq!(decode_base64url("+/8"), None, "standard alphabet refused");
        assert_eq!(decode_base64url(&"A".repeat(1028)), None);
        assert_eq!(base64url(&[0xFB, 0xFF]), "-_8");
    }
}
