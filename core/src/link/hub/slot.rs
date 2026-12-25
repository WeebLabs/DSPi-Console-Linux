//! The device the router and poller hold for one attachment (macOS
//! `HubLinkSlot`, spec 9.1.2 "One device, two links").
//!
//! The link under it can change, Wi-Fi to Bluetooth and back or to USB, with the handle,
//! router, polls and lock kept. Each change is a new generation, so a command
//! queued for the old link answers NO_DEVICE; while a move has taken the
//! old link away and none replaced it the slot is empty and answers
//! NO_DEVICE to everything.

use std::sync::{Arc, Mutex};

use super::device::{HubDevice, HubDeviceInfo, NotificationSink};
use crate::link::frames::{CmdRequest, CmdResponse, SessionId};
use crate::link::status::LinkStatus;

struct SlotState {
    inner: Option<Arc<dyn HubDevice>>,
    info: HubDeviceInfo,
    epoch: u64,
    /// The hub's sink, handed to each link put under the slot.
    sink: Option<NotificationSink>,
}

pub struct HubLinkSlot {
    state: Mutex<SlotState>,
}

impl HubLinkSlot {
    pub fn new(inner: Arc<dyn HubDevice>, info: HubDeviceInfo) -> Arc<HubLinkSlot> {
        Arc::new(HubLinkSlot { state: Mutex::new(SlotState { inner: Some(inner), info, epoch: 0, sink: None }) })
    }

    fn inner(&self) -> Option<Arc<dyn HubDevice>> {
        self.state.lock().unwrap().inner.clone()
    }

    /// True while a move has taken the old link away and none replaced it.
    pub fn is_empty(&self) -> bool {
        self.state.lock().unwrap().inner.is_none()
    }

    /// Puts `inner` (or nothing) under the slot with `info`: a new
    /// generation. The old link stops sending notifications here.
    pub fn replace(&self, inner: Option<Arc<dyn HubDevice>>, info: HubDeviceInfo) {
        let (old, sink) = {
            let mut st = self.state.lock().unwrap();
            let old = std::mem::replace(&mut st.inner, inner.clone());
            st.info = info;
            st.epoch = st.epoch.wrapping_add(1);
            (old, st.sink.clone())
        };
        if let Some(old) = old {
            if !inner.as_ref().is_some_and(|n| Arc::ptr_eq(n, &old)) {
                old.set_notification_sink(None);
            }
        }
        if let Some(new) = inner {
            new.set_notification_sink(sink);
        }
    }

    fn no_device(request: &CmdRequest) -> CmdResponse {
        CmdResponse { tag: request.tag, status: LinkStatus::NO_DEVICE, payload: vec![] }
    }
}

impl HubDevice for HubLinkSlot {
    fn info(&self) -> HubDeviceInfo {
        self.state.lock().unwrap().info.clone()
    }

    fn generation(&self) -> u64 {
        let (inner, epoch) = {
            let st = self.state.lock().unwrap();
            (st.inner.clone(), st.epoch)
        };
        (epoch << 40).wrapping_add(inner.map_or(0, |d| d.generation()))
    }

    fn is_connected(&self) -> bool {
        self.inner().is_some_and(|d| d.is_connected())
    }

    fn control(&self, request: &CmdRequest) -> CmdResponse {
        match self.inner() {
            Some(d) => d.control(request),
            None => Self::no_device(request),
        }
    }

    fn exclusive(&self, f: &mut dyn FnMut()) {
        match self.inner() {
            Some(d) => d.exclusive(f),
            None => f(),
        }
    }

    fn execute(&self, request: &CmdRequest) -> CmdResponse {
        match self.inner() {
            Some(d) => d.execute(request),
            None => Self::no_device(request),
        }
    }

    fn execute_as(&self, request: &CmdRequest, session: SessionId) -> CmdResponse {
        match self.inner() {
            Some(d) => d.execute_as(request, session),
            None => Self::no_device(request),
        }
    }

    fn execute_poll_as(&self, request: &CmdRequest, session: SessionId) -> CmdResponse {
        match self.inner() {
            Some(d) => d.execute_poll_as(request, session),
            None => Self::no_device(request),
        }
    }

    fn attributes_writes(&self) -> bool {
        self.inner().is_some_and(|d| d.attributes_writes())
    }

    fn set_notification_sink(&self, sink: Option<NotificationSink>) {
        let inner = {
            let mut st = self.state.lock().unwrap();
            st.sink = sink.clone();
            st.inner.clone()
        };
        if let Some(d) = inner {
            d.set_notification_sink(sink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::frames::Direction;
    use crate::link::hub::device::fake::FakeHubDevice;

    #[test]
    fn a_replaced_link_is_a_new_generation_and_an_empty_slot_answers_no_device() {
        let usb = FakeHubDevice::new("S1");
        let slot = HubLinkSlot::new(usb.clone(), usb.info());
        let g0 = slot.generation();
        assert!(slot.is_connected());
        slot.replace(None, usb.info());
        assert!(slot.is_empty());
        assert!(!slot.is_connected());
        assert_ne!(slot.generation(), g0);
        let get = CmdRequest::for_command(7, 0, 0x0910, Direction::Get, 0, 41, vec![]);
        let r = slot.execute(&get);
        assert_eq!((r.tag, r.status), (7, LinkStatus::NO_DEVICE));
        let wifi = FakeHubDevice::new("S1");
        let mut info = usb.info();
        info.link = crate::link::messages::LinkKind::Wifi;
        slot.replace(Some(wifi.clone()), info);
        assert_eq!(slot.info().link, crate::link::messages::LinkKind::Wifi);
        assert!(slot.is_connected());
        assert_eq!(slot.execute(&get).status, LinkStatus::OK);
        assert_eq!(wifi.requests().len(), 1, "the new link serves");
    }

    #[test]
    fn the_hubs_sink_moves_to_the_new_link() {
        let a = FakeHubDevice::new("S1");
        let slot = HubLinkSlot::new(a.clone(), a.info());
        let got = Arc::new(Mutex::new(0));
        let g = Arc::clone(&got);
        slot.set_notification_sink(Some(Arc::new(move |_p: &[u8]| *g.lock().unwrap() += 1)));
        let b = FakeHubDevice::new("S1");
        slot.replace(Some(b.clone()), b.info());
        a.notify(&[2, 2, 0, 1]);
        b.notify(&[2, 2, 0, 2]);
        assert_eq!(*got.lock().unwrap(), 1, "only the link under the slot reaches the hub");
    }
}
