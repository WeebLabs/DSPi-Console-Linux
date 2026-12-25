//! Control tokens in the Secret Service (GNOME Keyring, KWallet's Secret
//! Service, KeePassXC), over the zbus connection the Link code already uses.
//!
//! Items carry the attributes `service` = `io.github.weeblabs.DSPiConsole.wifi-token`
//! and `username` = the device serial (the layout the `keyring` crate uses,
//! so other tools find them). The session is "plain": the secret travels on
//! the local session bus, as every Secret Service client without DH does.
//!
//! An operation that would need a prompt (a locked collection) fails with
//! `Locked`, and the caller keeps working without the token, unless a
//! person started it on the calling thread ([`allow_prompts`]: Set Up,
//! Forget, the Wireless resets):
//! then the keyring's own unlock prompt is shown and waited for (as the
//! macOS Keychain asks), for two minutes at most. Every other call is
//! bounded (3 s).

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Duration;

use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use super::store::{StoreError, Token, TokenBackend, TOKEN_SERVICE};

const BUS: &str = "org.freedesktop.secrets";
const PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const ITEM: &str = "org.freedesktop.Secret.Item";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const TIMEOUT: Duration = Duration::from_secs(3);
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
/// How long a person has to answer the keyring's unlock prompt.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

thread_local! {
    static PROMPTS_ALLOWED: Cell<bool> = const { Cell::new(false) };
}

/// Lets this thread's keyring calls show the keyring's unlock prompt: only
/// for an action a person started, on a thread that may wait for them.
pub fn allow_prompts(on: bool) {
    PROMPTS_ALLOWED.with(|c| c.set(on));
}

pub(crate) fn prompts_allowed() -> bool {
    PROMPTS_ALLOWED.with(|c| c.get())
}

/// (session, parameters, value, content type)
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

pub struct SecretServiceTokens {
    conn: zbus::Connection,
}

fn run<F: std::future::Future + Send>(f: F) -> F::Output
where
    F::Output: Send,
{
    let rt = crate::link::client::runtime();
    // Never block a runtime thread on itself.
    std::thread::scope(|s| s.spawn(|| rt.block_on(f)).join().expect("secret service thread"))
}

async fn call<B, R>(conn: &zbus::Connection, path: &str, iface: &str, method: &str, body: &B) -> Result<R, StoreError>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
{
    let msg = tokio::time::timeout(TIMEOUT, conn.call_method(Some(BUS), path, Some(iface), method, body))
        .await
        .map_err(|_| StoreError::Unavailable(format!("{method} timed out")))?
        .map_err(|e| StoreError::Unavailable(format!("{method}: {e}")))?;
    msg.body().deserialize::<R>().map_err(|e| StoreError::Unavailable(format!("{method} reply: {e}")))
}

fn attributes(serial: &str) -> HashMap<&'static str, String> {
    HashMap::from([("service", TOKEN_SERVICE.to_string()), ("username", serial.to_ascii_uppercase())])
}

impl SecretServiceTokens {
    /// Connect when a Secret Service runs (or can be started) on the session bus.
    pub fn connect() -> Result<SecretServiceTokens, StoreError> {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() && std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return Err(StoreError::Unavailable("no session bus".into()));
        }
        run(async {
            let conn = tokio::time::timeout(TIMEOUT, zbus::Connection::session())
                .await
                .map_err(|_| StoreError::Unavailable("session bus timed out".into()))?
                .map_err(|e| StoreError::Unavailable(e.to_string()))?;
            Self::on(conn).await
        })
    }

    /// On `conn`, when a Secret Service runs (or can be started) there.
    async fn on(conn: zbus::Connection) -> Result<SecretServiceTokens, StoreError> {
            let owned: bool = {
                let msg = tokio::time::timeout(
                    TIMEOUT,
                    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &(BUS,)),
                )
                .await
                .map_err(|_| StoreError::Unavailable("bus timed out".into()))?
                .map_err(|e| StoreError::Unavailable(e.to_string()))?;
                msg.body().deserialize::<bool>().unwrap_or(false)
            };
            let activatable = owned || {
                match tokio::time::timeout(
                    TIMEOUT,
                    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "ListActivatableNames", &()),
                )
                .await
                {
                    Ok(Ok(msg)) => msg.body().deserialize::<Vec<String>>().map(|n| n.iter().any(|x| x == BUS)).unwrap_or(false),
                    _ => false,
                }
            };
            if !activatable {
                return Err(StoreError::Unavailable("no Secret Service on the session bus".into()));
            }
            let me = SecretServiceTokens { conn };
            // A session must open, or nothing else will work.
            me.session().await?;
            Ok(me)
    }

    async fn session(&self) -> Result<OwnedObjectPath, StoreError> {
        let (_out, path): (OwnedValue, OwnedObjectPath) = call(&self.conn, PATH, SERVICE, "OpenSession", &("plain", Value::from(""))).await?;
        Ok(path)
    }

    /// Shows `prompt` and waits for the person's answer; `Locked` when they
    /// dismiss it or do not answer. What it made, if anything, comes back.
    async fn complete_prompt(&self, prompt: &str) -> Result<OwnedValue, StoreError> {
        use futures_util::StreamExt;
        let unavailable = |e: zbus::Error| StoreError::Unavailable(format!("prompt: {e}"));
        let proxy = zbus::Proxy::new(&self.conn, BUS, prompt.to_string(), PROMPT).await.map_err(unavailable)?;
        let mut completed = proxy.receive_signal("Completed").await.map_err(unavailable)?;
        call::<_, ()>(&self.conn, prompt, PROMPT, "Prompt", &("",)).await?;
        match tokio::time::timeout(PROMPT_TIMEOUT, completed.next()).await {
            Ok(Some(msg)) => match msg.body().deserialize::<(bool, OwnedValue)>() {
                Ok((false, made)) => Ok(made),
                _ => Err(StoreError::Locked),
            },
            _ => {
                let _ = call::<_, ()>(&self.conn, prompt, PROMPT, "Dismiss", &()).await;
                Err(StoreError::Locked)
            }
        }
    }

    /// A prompt the service asks for: shown when a person started this
    /// call, else dismissed.
    async fn prompt_or_refuse(&self, prompt: &OwnedObjectPath, allow: bool) -> Result<(), StoreError> {
        if prompt.as_str() == "/" {
            return Ok(());
        }
        if allow {
            return self.complete_prompt(prompt.as_str()).await.map(|_| ());
        }
        let _ = call::<_, ()>(&self.conn, prompt.as_str(), PROMPT, "Dismiss", &()).await;
        Err(StoreError::Locked)
    }

    async fn search(&self, serial: &str) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), StoreError> {
        call(&self.conn, PATH, SERVICE, "SearchItems", &(attributes(serial),)).await
    }

    async fn get_async(&self, serial: &str, allow: bool) -> Result<Option<Token>, StoreError> {
        let (mut unlocked, locked) = self.search(serial).await?;
        if unlocked.is_empty() && !locked.is_empty() {
            if !allow {
                return Err(StoreError::Locked);
            }
            let (_done, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&self.conn, PATH, SERVICE, "Unlock", &(&locked,)).await?;
            self.prompt_or_refuse(&prompt, allow).await?;
            unlocked = self.search(serial).await?.0;
        }
        let Some(item) = unlocked.first() else {
            return if locked.is_empty() { Ok(None) } else { Err(StoreError::Locked) };
        };
        let session = self.session().await?;
        let (_s, _params, value, _ct): Secret = call(&self.conn, item.as_str(), ITEM, "GetSecret", &(&session,)).await?;
        let _ = call::<_, ()>(&self.conn, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).await;
        Ok((value.len() == 8).then(|| {
            let mut t = [0u8; 8];
            t.copy_from_slice(&value);
            t
        }))
    }

    /// The keyring new items go in. A computer that has none yet (a login
    /// without a password never makes one) gets one, as libsecret does: the
    /// service asks the person for its password.
    async fn default_collection(&self, allow: bool) -> Result<OwnedObjectPath, StoreError> {
        let collection: OwnedObjectPath = call(&self.conn, PATH, SERVICE, "ReadAlias", &("default",)).await?;
        if collection.as_str() != "/" {
            return Ok(collection);
        }
        if !allow {
            return Err(StoreError::Locked);
        }
        let props = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from("Default keyring"))]);
        let (made, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&self.conn, PATH, SERVICE, "CreateCollection", &(props, "default")).await?;
        if made.as_str() != "/" {
            return Ok(made);
        }
        let made = self.complete_prompt(prompt.as_str()).await?;
        OwnedObjectPath::try_from(made).map_err(|e| StoreError::Unavailable(format!("CreateCollection: {e}")))
    }

    async fn set_async(&self, serial: &str, token: &Token, allow: bool) -> Result<(), StoreError> {
        let collection = self.default_collection(allow).await?;
        let session = self.session().await?;
        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(format!("DSPi Wi-Fi access token ({})", serial.to_ascii_uppercase())));
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attributes(serial)));
        let secret = (ObjectPath::from(session.as_ref()), Vec::<u8>::new(), token.to_vec(), "application/octet-stream");
        let (_item, prompt): (OwnedObjectPath, OwnedObjectPath) =
            call(&self.conn, collection.as_str(), COLLECTION, "CreateItem", &(props, secret, true)).await?;
        let _ = call::<_, ()>(&self.conn, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).await;
        // A locked collection asks the person to unlock it: only when they
        // started this.
        self.prompt_or_refuse(&prompt, allow).await
    }

    async fn remove_async(&self, serial: &str, allow: bool) -> Result<(), StoreError> {
        let (unlocked, locked) = self.search(serial).await?;
        for item in unlocked {
            let prompt: OwnedObjectPath = call(&self.conn, item.as_str(), ITEM, "Delete", &()).await?;
            self.prompt_or_refuse(&prompt, allow).await?;
        }
        if locked.is_empty() {
            return Ok(());
        }
        if !allow {
            return Err(StoreError::Locked);
        }
        let (_done, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&self.conn, PATH, SERVICE, "Unlock", &(&locked,)).await?;
        self.prompt_or_refuse(&prompt, allow).await?;
        for item in self.search(serial).await?.0 {
            let prompt: OwnedObjectPath = call(&self.conn, item.as_str(), ITEM, "Delete", &()).await?;
            self.prompt_or_refuse(&prompt, allow).await?;
        }
        Ok(())
    }
}

impl TokenBackend for SecretServiceTokens {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        run(self.get_async(serial, prompts_allowed()))
    }

    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        run(self.set_async(serial, token, prompts_allowed()))
    }

    fn remove(&self, serial: &str) -> Result<(), StoreError> {
        run(self.remove_async(serial, prompts_allowed()))
    }

    fn kind(&self) -> &'static str {
        "secret_service"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Secret Service with no keyring at all, on a private bus: storing a
    /// token makes the default one, through the service's own prompt, but
    /// only for an action a person started.
    #[cfg(not(dspi_no_fake_wire))]
    #[test]
    fn a_computer_without_a_keyring_gets_one() {
        use futures_util::StreamExt;
        use std::sync::{Arc, Mutex};
        let Some(bus) = crate::ble::mock_bluez::bus_or_skip("a_computer_without_a_keyring_gets_one", "") else { return };
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&log);
        let address = bus.address.clone();
        let store = run(async move {
            let connect = || async { zbus::connection::Builder::address(address.as_str()).unwrap().build().await.unwrap() };
            let conn = connect().await;
            conn.request_name(BUS).await.unwrap();
            let mut calls = zbus::MessageStream::from(&conn);
            tokio::spawn(async move {
                let path = |p: &str| OwnedObjectPath::try_from(p.to_string()).unwrap();
                let mut made = false;
                while let Some(Ok(m)) = calls.next().await {
                    let h = m.header();
                    if m.message_type() != zbus::message::Type::MethodCall {
                        continue;
                    }
                    let member = h.member().unwrap().to_string();
                    seen.lock().unwrap().push(member.clone());
                    match member.as_str() {
                        "OpenSession" => conn.reply(&h, &(Value::from(""), path("/s/1"))).await.unwrap(),
                        "ReadAlias" => conn.reply(&h, &path(if made { "/c/1" } else { "/" })).await.unwrap(),
                        "CreateCollection" => conn.reply(&h, &(path("/"), path("/p/1"))).await.unwrap(),
                        "Prompt" => {
                            conn.reply(&h, &()).await.unwrap();
                            made = true;
                            conn.emit_signal(None::<&str>, "/p/1", PROMPT, "Completed", &(false, Value::from(path("/c/1")))).await.unwrap();
                        }
                        "CreateItem" => {
                            assert_eq!(h.path().unwrap().as_str(), "/c/1");
                            conn.reply(&h, &(path("/i/1"), path("/"))).await.unwrap()
                        }
                        _ => conn.reply(&h, &()).await.unwrap(),
                    }
                }
            });
            SecretServiceTokens::on(connect().await).await
        })
        .unwrap();
        assert_eq!(store.set("S1", &[1; 8]), Err(StoreError::Locked), "nobody asked: no prompt");
        assert!(!log.lock().unwrap().iter().any(|m| m == "CreateCollection"));
        run(store.set_async("S1", &[1; 8], true)).unwrap();
        let log = log.lock().unwrap();
        assert!(log.iter().any(|m| m == "Prompt") && log.iter().any(|m| m == "CreateItem"), "{log:?}");
    }

    /// Read-only (connects, opens a session, searches a serial that does not
    /// exist): never writes to the keyring. Ignored by default; run by hand
    /// with `cargo test secret_service_read_only_probe -- --ignored`.
    #[test]
    #[ignore]
    fn secret_service_read_only_probe() {
        match SecretServiceTokens::connect() {
            Ok(s) => assert_eq!(s.get("0000000000000000-NOT-A-DEVICE").unwrap(), None),
            Err(e) => eprintln!("no Secret Service here: {e}"),
        }
    }
}
