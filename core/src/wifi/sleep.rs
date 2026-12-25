//! The computer going to sleep and waking, from logind's `PrepareForSleep`
//! signal (macOS `NSWorkspace.willSleepNotification`): every board
//! re-enumerates on wake, so the one in use is waited for.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::oneshot;

use crate::ble::bluez::Bus;

/// Watches until dropped.
pub struct SleepWatch {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SleepWatch {
    /// `on(true)` before the sleep, `on(false)` after the wake, on a thread
    /// of its own. Without logind nothing is ever said.
    pub fn start(bus: Bus, on: Arc<dyn Fn(bool) + Send + Sync>) -> SleepWatch {
        let (stop, stopped) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("sleep watch".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                rt.block_on(async {
                    tokio::select! {
                        r = watch(bus, on) => if let Err(e) = r {
                            log::info!("sleep is not watched: {e}");
                        },
                        _ = stopped => {}
                    }
                });
                rt.shutdown_timeout(Duration::from_millis(200));
            })
            .ok();
        SleepWatch { stop: Some(stop), thread }
    }
}

impl Drop for SleepWatch {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

async fn watch(bus: Bus, on: Arc<dyn Fn(bool) + Send + Sync>) -> zbus::Result<()> {
    let conn = match bus {
        Bus::System => zbus::Connection::system().await?,
        Bus::Address(a) => zbus::connection::Builder::address(a.as_str())?.build().await?,
    };
    let rule = "type='signal',sender='org.freedesktop.login1',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'";
    let mut signals = zbus::MessageStream::for_match_rule(rule, &conn, Some(4)).await?;
    while let Some(m) = signals.next().await {
        if let Ok(asleep) = m?.body().deserialize::<bool>() {
            on(asleep);
        }
    }
    Ok(())
}

#[cfg(all(test, not(dspi_no_fake_wire)))]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    /// Against a stand-in for logind on a private bus.
    #[test]
    fn sleep_and_wake_are_told() {
        let Some(bus) = crate::ble::mock_bluez::bus_or_skip("sleep_and_wake_are_told", "") else { return };
        let said = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&said);
        let w = SleepWatch::start(Bus::Address(bus.address.clone()), Arc::new(move |v| s.lock().unwrap().push(v)));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let c = zbus::connection::Builder::address(bus.address.as_str()).unwrap().name("org.freedesktop.login1").unwrap().build().await.unwrap();
            let end = Instant::now() + Duration::from_secs(10);
            // The watch may still be subscribing.
            while said.lock().unwrap().first() != Some(&true) {
                assert!(Instant::now() < end, "never told");
                c.emit_signal(None::<&str>, "/org/freedesktop/login1", "org.freedesktop.login1.Manager", "PrepareForSleep", &(true,)).await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            c.emit_signal(None::<&str>, "/org/freedesktop/login1", "org.freedesktop.login1.Manager", "PrepareForSleep", &(false,)).await.unwrap();
            while said.lock().unwrap().last() != Some(&false) {
                assert!(Instant::now() < end, "never woke");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let started = Instant::now();
        drop(w);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
