//! Device enumeration, selection, and hot-plug detection. A selected DSPi
//! is opened as a `UsbTransport`, which probes what it speaks; the command
//! layer reaches it only through the `transport::Device` handle.

use std::collections::HashMap;
use std::sync::Arc;

use log::{info, warn};
use rusb::{Device as UsbDevice, GlobalContext};

use crate::bandwriter::BandWriter;
use crate::connect::{Opened, Openings, UsbOpen};
use crate::notify::NotifyHub;
use crate::protocol::{LEGACY_VENDOR_ID, PRODUCT_ID, VENDOR_ID};
use crate::rta::{RtaHub, RtaWorker};
use crate::transport::{Device, DeviceError, ProtocolState, RefusalQueue, SessionId, Transport, WriteSequence, USB_SESSION};
use crate::types::DeviceInfo;
use crate::usb::UsbTransport;

/// Manages DSPi device discovery and connection lifecycle.
pub struct DeviceManager {
    /// All currently known devices, keyed by serial number.
    devices: HashMap<String, DeviceInfo>,
    /// Serial of the selected/active device.
    selected_serial: Option<String>,
    /// The open board, whatever protocol it speaks.
    transport: Option<Arc<UsbTransport>>,
    /// Vendor ID of the connected device (current or legacy firmware).
    connected_vid: Option<u16>,
    /// Notification packets from the connected device.
    notify_hub: Arc<NotifyHub>,
    /// DSPis on the bus that couldn't be opened (no permission: the udev
    /// rule is missing), as of the last scan or poll.
    inaccessible: u32,
    /// Writes the device refused, for the GUI.
    refusals: Arc<RefusalQueue>,
    sequence: Arc<WriteSequence>,
    /// Coalesces FILTER.BAND writes per band.
    band_writer: Arc<BandWriter>,
    /// Spectrum analyser requests and results.
    rta_hub: Arc<RtaHub>,
    /// Polls the analyser while connected, once started.
    rta_worker: Option<RtaWorker>,
    /// A board reached through a DSPi Link hub, and its serial; while set
    /// it is the open board. A USB board open before stays open, shared by
    /// this Console's hub, but the UI no longer drives it (macOS: the hub
    /// keeps the USB board attached whatever the UI is on).
    remote: Option<(Arc<dyn Transport>, String)>,
    /// The serial of the USB board open (or to reopen when it comes back).
    usb_serial: Option<String>,
    openings: Arc<Openings>,
    /// The USB board being opened for the UI.
    opening: Option<String>,
    /// The USB board the UI is to open next (`wanted`).
    wanted: Option<String>,
    /// What the board spoke that goes on over USB, while it is opened there:
    /// to the UI it stays connected (`hold`).
    held: Option<ProtocolState>,
    /// A scripted board for the command-layer tests.
    #[cfg(test)]
    test_transport: Option<Arc<dyn Transport>>,
}

/// What a USB device turned out to be.
enum Probe {
    Dspi(DeviceInfo),
    /// A DSPi this user isn't allowed to open
    NoAccess,
    Other,
}

/// True for a DSPi running current or pre-May-2026 firmware.
pub(crate) fn is_dspi(vid: u16, pid: u16) -> bool {
    pid == PRODUCT_ID && (vid == VENDOR_ID || vid == LEGACY_VENDOR_ID)
}

impl DeviceManager {
    pub fn new() -> Self {
        Self {
            devices: HashMap::new(),
            selected_serial: None,
            transport: None,
            connected_vid: None,
            notify_hub: Arc::new(NotifyHub::default()),
            inaccessible: 0,
            refusals: Arc::new(RefusalQueue::default()),
            sequence: Arc::new(WriteSequence::default()),
            band_writer: Arc::new(BandWriter::new()),
            rta_hub: Arc::new(RtaHub::default()),
            rta_worker: None,
            remote: None,
            usb_serial: None,
            openings: Arc::default(),
            opening: None,
            wanted: None,
            held: None,
            #[cfg(test)]
            test_transport: None,
        }
    }

    /// Attach a scripted transport in place of a USB board (tests only).
    #[cfg(test)]
    pub(crate) fn attach_for_test(&mut self, t: Arc<dyn Transport>) {
        self.test_transport = Some(t);
    }

    /// The spectrum analyser's shared state.
    pub fn rta_hub(&self) -> Arc<RtaHub> {
        Arc::clone(&self.rta_hub)
    }

    /// Probe and poll the connected device's spectrum analyser. Call once
    /// the firmware is known to be compatible; a no-op if already running.
    pub fn start_rta(&mut self) {
        if self.rta_worker.is_some() {
            return;
        }
        if let Some(dev) = self.device() {
            self.rta_worker = Some(RtaWorker::start(dev, Arc::clone(&self.rta_hub)));
        }
    }

    /// Whether the analyser's worker belongs to the device in the slot.
    pub fn rta_running(&self) -> bool {
        self.rta_worker.is_some()
    }

    /// Refused writes waiting for the GUI.
    pub fn refusals(&self) -> Arc<RefusalQueue> {
        Arc::clone(&self.refusals)
    }

    pub fn band_writer(&self) -> Arc<BandWriter> {
        Arc::clone(&self.band_writer)
    }

    /// The command handle of a connected board that speaks the paged
    /// protocol. None for no board, a legacy board or an unknown one: none
    /// of those may be sent any command.
    pub fn device(&self) -> Option<Device> {
        let t = self.transport()?;
        if !t.is_connected() || !t.protocol().is_paged() {
            return None;
        }
        Some(Device::new(t, Arc::clone(&self.refusals), Arc::clone(&self.sequence)))
    }

    /// The open board's transport, whatever it speaks.
    pub fn transport(&self) -> Option<Arc<dyn Transport>> {
        #[cfg(test)]
        if let Some(t) = &self.test_transport {
            return Some(Arc::clone(t));
        }
        if let Some((t, _)) = &self.remote {
            return Some(Arc::clone(t));
        }
        self.transport.as_ref().map(|t| Arc::clone(t) as Arc<dyn Transport>)
    }

    /// A manager on the open board alone, sharing this one's refusal queue,
    /// write order and band writer: for work on the board without the core's
    /// lock (`jobs.rs`).
    pub(crate) fn shared(&self) -> Option<DeviceManager> {
        let t = self.transport()?;
        let mut m = self.beside();
        m.work_on(Some(t));
        Some(m)
    }

    /// A manager with no board yet, sharing the same: for a `connect` job.
    pub(crate) fn beside(&self) -> DeviceManager {
        let mut m = DeviceManager::new();
        m.refusals = Arc::clone(&self.refusals);
        m.sequence = Arc::clone(&self.sequence);
        m.band_writer = Arc::clone(&self.band_writer);
        m
    }

    /// The board a `connect` job works on.
    pub(crate) fn work_on(&mut self, t: Option<Arc<dyn Transport>>) {
        self.remote = t.map(|t| (t, String::new()));
    }

    /// The open USB board's transport only: what a hub may share.
    pub fn usb_transport(&self) -> Option<Arc<dyn Transport>> {
        self.transport.as_ref().map(|t| Arc::clone(t) as Arc<dyn Transport>)
    }

    /// Make a board reached through a DSPi Link hub the open board. A USB
    /// board stays open for the hub to share, but its notifications no
    /// longer reach the UI. Notifications start afresh.
    pub fn attach_remote(&mut self, transport: Arc<dyn Transport>, serial: &str) {
        self.rta_worker = None;
        self.remote = None;
        // One being opened comes up for sharing only
        (self.opening, self.wanted, self.held) = (None, None, None);
        if let Some(t) = &self.transport {
            t.set_local_delivery(false);
        }
        self.notify_hub.reset();
        info!("Using DSPi device {serial} through a DSPi Link hub");
        self.remote = Some((transport, serial.to_owned()));
        self.selected_serial = Some(serial.to_owned());
    }

    /// Let go of the remote board, if one is open. True when one was. The
    /// UI is back on the USB board if one is open.
    pub fn detach_remote(&mut self) -> bool {
        let Some((_, serial)) = self.remote.take() else { return false };
        info!("Stopped using DSPi device {serial} through a DSPi Link hub");
        self.rta_worker = None;
        self.notify_hub.reset();
        if let Some(t) = &self.transport {
            t.set_local_delivery(true);
        }
        if self.selected_serial.as_deref() == Some(serial.as_str()) {
            self.selected_serial = self.usb_serial.clone();
        }
        true
    }

    /// The serial of the open USB board, if one is open.
    pub fn usb_serial(&self) -> Option<&str> {
        self.transport.as_ref().and(self.usb_serial.as_deref())
    }

    /// The serial of the remote board in use, if any.
    pub fn remote_serial(&self) -> Option<&str> {
        self.remote.as_ref().map(|(_, s)| s.as_str())
    }

    /// What the open board speaks (Unknown when none is open).
    pub fn protocol(&self) -> ProtocolState {
        self.transport().map(|t| t.protocol()).or(self.held).unwrap_or(ProtocolState::Unknown)
    }

    /// This console's session on the open link, for echo suppression.
    pub fn session(&self) -> SessionId {
        if let Some((t, _)) = &self.remote {
            return t.session();
        }
        self.transport.as_ref().map(|t| t.session()).unwrap_or(USB_SESSION)
    }

    /// The queue the notification listener fills.
    pub fn notify_hub(&self) -> Arc<NotifyHub> {
        Arc::clone(&self.notify_hub)
    }

    /// Scan for all connected DSPi devices (VID/PID match).
    /// Returns the list of discovered devices.
    pub fn scan(&mut self) -> Vec<DeviceInfo> {
        self.devices.clear();

        let Ok(device_list) = rusb::DeviceList::new() else {
            warn!("Failed to enumerate USB devices");
            return Vec::new();
        };

        self.inaccessible = 0;
        for device in device_list.iter() {
            match Self::probe_device(&device) {
                Probe::Dspi(info) => { self.devices.insert(info.serial_str().to_owned(), info); }
                Probe::NoAccess => self.inaccessible += 1,
                Probe::Other => {}
            }
        }

        self.devices.values().cloned().collect()
    }

    /// DSPis found by the last scan or poll that couldn't be opened for
    /// want of permission.
    pub fn inaccessible(&self) -> u32 {
        self.inaccessible
    }

    /// Probe a single USB device to check if it's a DSPi device.
    fn probe_device(device: &UsbDevice<GlobalContext>) -> Probe {
        let Ok(desc) = device.device_descriptor() else { return Probe::Other };
        if !is_dspi(desc.vendor_id(), desc.product_id()) {
            return Probe::Other;
        }

        let handle = match device.open() {
            Ok(h) => h,
            // Listed by the kernel but not ours to open: no udev rule
            Err(rusb::Error::Access) => return Probe::NoAccess,
            Err(_) => return Probe::Other,
        };
        let serial = handle
            .read_serial_number_string_ascii(&desc)
            .unwrap_or_default();

        if serial.is_empty() {
            return Probe::Other;
        }

        let mut info = DeviceInfo {
            serial: [0u8; 64],
            serial_len: serial.len().min(63) as u32,
            location_id: device.address() as u32
                | ((device.bus_number() as u32) << 8),
        };
        let len = info.serial_len as usize;
        info.serial[..len].copy_from_slice(&serial.as_bytes()[..len]);

        Probe::Dspi(info)
    }

    /// Select and open a specific device by serial number, and probe what it
    /// speaks (blocks while a freshly booted board settles, up to ~1.5 s; the
    /// app opens boards with a `connect` job instead).
    pub fn select_device(&mut self, serial: &str) -> Result<(), DeviceError> {
        if self.resume_usb(serial) {
            return Ok(());
        }
        let mut open = self.begin_open(serial, true);
        let openings = Arc::clone(&open.openings);
        let _turn = openings.turn();
        open.open();
        if self.finish_open(&mut open) { Ok(()) } else { Err(DeviceError::NotConnected) }
    }

    /// Back from a remote board to the USB board `serial` kept open for
    /// sharing: the UI takes it over as it is. False when that is not so.
    pub(crate) fn resume_usb(&mut self, serial: &str) -> bool {
        let kept = self.remote.is_some()
            && self.usb_serial.as_deref() == Some(serial)
            && self.transport.as_ref().is_some_and(|t| t.is_connected());
        if kept {
            self.detach_remote();
            self.notify_hub.reset();
            self.selected_serial = Some(serial.to_owned());
        }
        kept
    }

    /// Start opening the USB board `serial`: the UI's connection ends here
    /// (`local`), or one only for sharing is added beside a remote board.
    pub(crate) fn begin_open(&mut self, serial: &str, local: bool) -> UsbOpen {
        if local {
            self.disconnect();
            self.notify_hub.reset();
            self.opening = Some(serial.to_owned());
            self.selected_serial = Some(serial.to_owned());
        }
        UsbOpen::new(serial, local, &self.openings, Arc::clone(&self.notify_hub))
    }

    /// Put what `open` opened into the slot. False when it opened nothing,
    /// the board has gone again, or something else was asked for meanwhile.
    pub(crate) fn finish_open(&mut self, open: &mut UsbOpen) -> bool {
        if !open.current() {
            return false;
        }
        (self.opening, self.held) = (None, None);
        if !open.opened.as_ref().is_some_and(|o| o.transport().is_connected()) {
            return false;
        }
        match open.opened.take() {
            Some(Opened::Usb(t, vid)) => {
                // A remote board may have been picked meanwhile
                t.set_local_delivery(self.remote.is_none());
                self.transport = Some(t);
                self.connected_vid = Some(vid);
            }
            #[cfg(test)]
            Some(Opened::Test(t)) => self.test_transport = Some(t),
            None => return false,
        }
        self.usb_serial = Some(open.serial.clone());
        info!("Opened DSPi device {}: {:?}", open.serial, self.protocol());
        true
    }

    /// What is being opened is not wanted any more.
    pub(crate) fn cancel_open(&mut self) {
        self.openings.cancel();
        (self.opening, self.wanted, self.held) = (None, None, None);
    }

    /// Until the board being opened is in the slot, the UI is told it is
    /// connected, speaking `protocol`: it goes on over USB, its state kept.
    pub(crate) fn hold(&mut self, protocol: ProtocolState) {
        self.held = Some(protocol);
    }

    /// The UI is to open the USB board `serial` (a pick in the DSPi Link
    /// list, made on another thread).
    pub(crate) fn want_usb(&mut self, serial: &str) {
        self.wanted = Some(serial.to_owned());
    }

    pub(crate) fn wanted(&self) -> Option<&str> {
        self.wanted.as_deref()
    }

    /// The USB board the UI is on, or about to be on.
    pub(crate) fn ui_usb_serial(&self) -> Option<&str> {
        self.wanted.as_deref().or(self.opening.as_deref()).or(self.usb_serial())
    }

    #[cfg(test)]
    pub(crate) fn usb_serial_for_test(&self) -> Option<&str> {
        self.usb_serial.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn set_opener(&self, opener: crate::connect::TestOpener) {
        *self.openings.opener.lock().unwrap() = Some(opener);
    }

    /// Close current device connection.
    pub fn disconnect(&mut self) {
        if let Some(serial) = self.selected_serial.as_ref().filter(|_| self.transport.is_some() || self.remote.is_some()) {
            info!("Disconnected from DSPi device: {serial}");
        }
        self.cancel_open();
        if let Some(t) = &self.transport {
            t.abandon();
        }
        self.rta_worker = None;
        self.remote = None;
        #[cfg(test)]
        {
            self.test_transport = None;
        }
        self.close_usb();
    }

    /// The UI thread calls this: the notification reader ends on another one.
    fn close_usb(&mut self) {
        if let Some(t) = self.transport.take() {
            self.openings.retire(t);
        }
        self.connected_vid = None;
    }

    /// Vendor ID of the connected device, if any.
    pub fn connected_vendor_id(&self) -> Option<u16> {
        if self.remote.is_some() {
            return None;
        }
        self.connected_vid
    }

    /// A board is open (it may still be a legacy one; see `protocol`).
    pub fn is_connected(&self) -> bool {
        self.held.is_some() || self.transport().is_some_and(|t| t.is_connected())
    }

    /// Get the selected serial number (retained after a disconnect).
    pub fn selected_serial(&self) -> Option<&str> {
        self.selected_serial.as_deref()
    }

    /// Get the list of known devices.
    pub fn known_devices(&self) -> Vec<DeviceInfo> {
        self.devices.values().cloned().collect()
    }

    /// Poll for device changes (for platforms without native hotplug).
    /// Returns (arrivals, departures) as serial number lists, and the opening
    /// of a board that is back for sharing. A board the UI was on is opened
    /// by the UI, which reads it.
    pub(crate) fn poll_changes(&mut self) -> (Vec<String>, Vec<String>, Option<UsbOpen>) {
        let Ok(device_list) = rusb::DeviceList::new() else {
            return (Vec::new(), Vec::new(), None);
        };

        let mut current_serials: HashMap<String, DeviceInfo> = HashMap::new();
        self.inaccessible = 0;
        for device in device_list.iter() {
            match Self::probe_device(&device) {
                Probe::Dspi(info) => { current_serials.insert(info.serial_str().to_owned(), info); }
                Probe::NoAccess => self.inaccessible += 1,
                Probe::Other => {}
            }
        }

        // Find arrivals (in current but not in previous)
        let arrivals: Vec<String> = current_serials
            .keys()
            .filter(|s| !self.devices.contains_key(*s))
            .cloned()
            .collect();

        // Find departures (in previous but not in current)
        let departures: Vec<String> = self
            .devices
            .keys()
            .filter(|s| !current_serials.contains_key(*s))
            .cloned()
            .collect();

        // While the UI is on a remote board, the USB board it had open comes
        // back for sharing only.
        let back = self.usb_serial.clone().filter(|s| self.remote.is_some() && self.transport.is_none() && arrivals.contains(s));
        let reopen = back.map(|serial| {
            info!("Reopening {serial} for sharing");
            self.begin_open(&serial, false)
        });

        // Handle disconnect on departure
        for dep in &departures {
            if Some(dep.as_str()) == self.usb_serial.as_deref() && self.transport.is_some() {
                info!("Open USB device departed: {dep}");
                if self.remote.is_some() {
                    self.close_usb();
                } else {
                    self.disconnect();
                }
            }
        }

        self.devices = current_serials;
        (arrivals, departures, reopen)
    }
}

impl Default for DeviceManager {
    fn default() -> Self {
        Self::new()
    }
}
