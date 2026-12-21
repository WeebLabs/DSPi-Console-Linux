//! A fixed TCP port for tests that let go of a port and bind it again (a
//! server restarted, sharing resumed by a new service).
//!
//! An ephemeral port cannot be used for that: between the stop and the
//! restart any outgoing connection may take the number as its local port. A
//! port below the ephemeral range is never taken that way, but another run
//! of this suite (debug and release at once, other worktrees) may be looking
//! for one in the same range at that moment and take it. So the range is
//! handed out under a lock file shared by every test process: while a
//! [`ReservedPort`] lives, no other test anywhere probes the range.

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

/// Below Linux's ephemeral range (32768–60999).
const RANGE: std::ops::Range<u16> = 20_000..20_200;

/// A free port no other test will touch until this is dropped. Hold it for
/// as long as the port may be released and bound again.
pub(crate) struct ReservedPort {
    pub port: u16,
    _lock: File,
}

/// Waits for the lock (other test processes hold it for a moment), then
/// picks a free port in the range.
pub(crate) fn reserve() -> ReservedPort {
    let path = std::env::temp_dir().join("dspi-core-test-ports.lock");
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(&path).expect("open the test port lock");
    lock.lock().expect("take the test port lock");
    let port = RANGE.clone().find(|&p| is_free(p)).expect("a free port below the ephemeral range");
    ReservedPort { port, _lock: lock }
}

/// Whether the server could listen on `port` (dual-stack, as it binds;
/// IPv4 only on a host without IPv6).
fn is_free(port: u16) -> bool {
    match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)) {
        Ok(_) => true,
        Err(e) if matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => false,
        Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok(),
    }
}
