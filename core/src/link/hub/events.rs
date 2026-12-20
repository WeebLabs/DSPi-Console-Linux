//! Raising events outside a lock, in the order they happened (port of the
//! Windows hub's `OrderedEventQueue`).
//!
//! A change is made under the owner's lock and its event posted there; the
//! event runs after the lock is released, so a handler may call back in. If
//! two threads change state at once, whichever drains first delivers both
//! events in posting order, and a handler that triggers another change has
//! that change's event queued behind its own.

use std::collections::VecDeque;
use std::sync::Mutex;

type Event = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct OrderedEvents {
    state: Mutex<(VecDeque<Event>, bool)>,
}

impl OrderedEvents {
    /// Queues an event. Call with the owner's lock held.
    pub fn post(&self, e: impl FnOnce() + Send + 'static) {
        self.state.lock().unwrap().0.push_back(Box::new(e));
    }

    /// Runs queued events. Call with no lock held. Returns at once if
    /// another thread (or an outer frame of this one) is already draining.
    pub fn drain(&self) {
        {
            let mut st = self.state.lock().unwrap();
            if st.1 {
                return;
            }
            st.1 = true;
        }
        loop {
            let next = {
                let mut st = self.state.lock().unwrap();
                match st.0.pop_front() {
                    Some(e) => e,
                    None => {
                        st.1 = false;
                        return;
                    }
                }
            };
            // A panicking handler must not stop every later event.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(next)).is_err() {
                log::error!("link hub: an event handler panicked");
            }
        }
    }
}
