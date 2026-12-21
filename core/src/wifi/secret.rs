//! Control tokens in the Secret Service (GNOME Keyring, KWallet's Secret
//! Service, KeePassXC), over the zbus connection the Link code already uses.
//!
//! Items carry the attributes `service` = `io.github.weeblabs.DSPiConsole.wifi-token`
//! and `username` = the device serial (the layout the `keyring` crate uses,
//! so other tools find them). The session is "plain": the secret travels on
//! the local session bus, as every Secret Service client without DH does.
//!
//! Nothing here ever asks the person anything: an operation that would need
//! a prompt (a locked collection) fails with `Locked` instead, and the
//! caller keeps working without the token. Every call is bounded (3 s).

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
        })
    }

    async fn session(&self) -> Result<OwnedObjectPath, StoreError> {
        let (_out, path): (OwnedValue, OwnedObjectPath) = call(&self.conn, PATH, SERVICE, "OpenSession", &("plain", Value::from(""))).await?;
        Ok(path)
    }

    async fn search(&self, serial: &str) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), StoreError> {
        call(&self.conn, PATH, SERVICE, "SearchItems", &(attributes(serial),)).await
    }

    async fn get_async(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        let (unlocked, locked) = self.search(serial).await?;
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

    async fn set_async(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        let collection: OwnedObjectPath = call(&self.conn, PATH, SERVICE, "ReadAlias", &("default",)).await?;
        if collection.as_str() == "/" {
            return Err(StoreError::Locked);
        }
        let session = self.session().await?;
        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(format!("DSPi Wi-Fi access token ({})", serial.to_ascii_uppercase())));
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attributes(serial)));
        let secret = (ObjectPath::from(session.as_ref()), Vec::<u8>::new(), token.to_vec(), "application/octet-stream");
        let (_item, prompt): (OwnedObjectPath, OwnedObjectPath) =
            call(&self.conn, collection.as_str(), COLLECTION, "CreateItem", &(props, secret, true)).await?;
        let _ = call::<_, ()>(&self.conn, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).await;
        if prompt.as_str() != "/" {
            // It would ask the person to unlock: never.
            let _ = call::<_, ()>(&self.conn, prompt.as_str(), "org.freedesktop.Secret.Prompt", "Dismiss", &()).await;
            return Err(StoreError::Locked);
        }
        Ok(())
    }

    async fn remove_async(&self, serial: &str) -> Result<(), StoreError> {
        let (unlocked, locked) = self.search(serial).await?;
        for item in unlocked {
            let prompt: OwnedObjectPath = call(&self.conn, item.as_str(), ITEM, "Delete", &()).await?;
            if prompt.as_str() != "/" {
                let _ = call::<_, ()>(&self.conn, prompt.as_str(), "org.freedesktop.Secret.Prompt", "Dismiss", &()).await;
                return Err(StoreError::Locked);
            }
        }
        if locked.is_empty() { Ok(()) } else { Err(StoreError::Locked) }
    }
}

impl TokenBackend for SecretServiceTokens {
    fn get(&self, serial: &str) -> Result<Option<Token>, StoreError> {
        run(self.get_async(serial))
    }

    fn set(&self, serial: &str, token: &Token) -> Result<(), StoreError> {
        run(self.set_async(serial, token))
    }

    fn remove(&self, serial: &str) -> Result<(), StoreError> {
        run(self.remove_async(serial))
    }

    fn kind(&self) -> &'static str {
        "secret_service"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
