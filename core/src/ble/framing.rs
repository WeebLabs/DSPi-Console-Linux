//! One control message over the BLE characteristics: whole messages (the same
//! bytes as over UDP) cut into fragments with a one-byte header, and put
//! together again (macOS `BLEFraming.swift`, firmware `bt_gatt.h`).

/// Largest message either way: a 20-byte header and 256 bytes, or a reply.
pub const MAX_MESSAGE: usize = 276;
/// Largest SET payload that fits one message.
pub const MAX_SET: usize = MAX_MESSAGE - crate::wifi::wire::REQUEST_HEADER;
/// STORE.ALL_PARAMS_CHUNK size both ways.
pub const CHUNK: usize = 256;

pub const FIRST: u8 = 0x80;
pub const LAST: u8 = 0x40;
/// Counts 0, 1, 2 … within a message, modulo 64.
pub const INDEX: u8 = 0x3F;

/// Data bytes per fragment at an ATT MTU: 3 bytes of ATT header, 1 of ours.
pub fn data_per_fragment(mtu: u16) -> usize {
    (mtu.max(23) as usize) - 4
}

/// The writes that carry `message`. An empty message is one bare header.
pub fn fragments(message: &[u8], data: usize) -> Vec<Vec<u8>> {
    let data = data.max(1);
    let n = message.len().div_ceil(data).max(1);
    (0..n)
        .map(|i| {
            let mut h = i as u8 & INDEX;
            if i == 0 {
                h |= FIRST;
            }
            if i == n - 1 {
                h |= LAST;
            }
            let part = &message[(i * data).min(message.len())..((i + 1) * data).min(message.len())];
            let mut f = Vec::with_capacity(part.len() + 1);
            f.push(h);
            f.extend_from_slice(part);
            f
        })
        .collect()
}

/// Puts notifications together. A gap loses the message (the engine resends).
#[derive(Debug, Default)]
pub struct Reassembler {
    buf: Vec<u8>,
    next: u8,
    gathering: bool,
    /// Fragments and partial messages dropped.
    pub discarded: u32,
}

impl Reassembler {
    pub fn feed(&mut self, fragment: &[u8]) -> Option<Vec<u8>> {
        let (&h, data) = fragment.split_first()?;
        if h & FIRST != 0 {
            if self.gathering {
                self.discarded += 1;
            }
            self.buf.clear();
            self.next = 0;
            self.gathering = true;
        } else if !self.gathering {
            self.discarded += 1;
            return None;
        }
        if h & INDEX != self.next || self.buf.len() + data.len() > MAX_MESSAGE {
            self.discarded += 1;
            self.reset();
            return None;
        }
        self.next = (self.next + 1) & INDEX;
        self.buf.extend_from_slice(data);
        if h & LAST == 0 {
            return None;
        }
        self.gathering = false;
        Some(std::mem::take(&mut self.buf))
    }

    /// A new connection starts clean.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.next = 0;
        self.gathering = false;
    }
}
