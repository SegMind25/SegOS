//! 802.11's frames: those that find and join a network, and data.

use crate::{Mac, Network, Security};
use alloc::vec::Vec;

pub const BROADCAST: Mac = [0xff; 6];

// The first byte of a frame: its type and subtype.
pub const ASSOC_REQUEST: u8 = 0x00;
pub const ASSOC_RESPONSE: u8 = 0x10;
pub const PROBE_REQUEST: u8 = 0x40;
pub const PROBE_RESPONSE: u8 = 0x50;
pub const BEACON: u8 = 0x80;
pub const DISASSOC: u8 = 0xa0;
pub const AUTH: u8 = 0xb0;
pub const DEAUTH: u8 = 0xc0;
pub const DATA: u8 = 0x08;
pub const QOS_DATA: u8 = 0x88;

// The second byte.
pub const TO_AP: u8 = 1;
pub const FROM_AP: u8 = 2;
const FRAGMENTS: u8 = 4;
pub const RETRY: u8 = 8;
pub const PROTECTED: u8 = 0x40;

// Elements.
const SSID: u8 = 0;
const RATES: u8 = 1;
const CHANNEL: u8 = 3;
pub const RSN: u8 = 48;
const MORE_RATES: u8 = 50;

/// WPA2 with a password: AES for the group's and our frames.
pub const RSN_WPA2: [u8; 22] = [
    RSN, 20, 1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 2, 0, 0,
];

/// What goes before the data of an EAPOL or IP packet (LLC and SNAP).
const SNAP: [u8; 6] = [0xaa, 0xaa, 3, 0, 0, 0];

/// A received frame, taken apart.
pub struct Frame<'a> {
    pub kind: u8,
    pub flags: u8,
    pub to: Mac,
    pub from: Mac,
    pub third: Mac,
    pub sequence: u16,
    pub header: &'a [u8],
    pub body: &'a [u8],
}

impl<'a> Frame<'a> {
    /// None for control frames, fragments, and what is not a frame.
    pub fn parse(b: &'a [u8]) -> Option<Frame<'a>> {
        let len = match *b.first()? {
            QOS_DATA => 26,
            DATA => 24,
            kind if kind & 0x0f == 0 => 24,
            _ => return None,
        };
        let (header, body) = b.split_at_checked(len)?;
        let sequence = u16::from_le_bytes([b[22], b[23]]);
        let between_aps = b[1] & 3 == 3;
        if b[1] & FRAGMENTS != 0 || sequence & 15 != 0 || between_aps {
            return None;
        }
        let mac = |at: usize| b[at..at + 6].try_into().unwrap();
        Some(Frame {
            kind: b[0],
            flags: b[1],
            to: mac(4),
            from: mac(10),
            third: mac(16),
            sequence,
            header,
            body,
        })
    }
}

pub fn header(kind: u8, flags: u8, to: Mac, from: Mac, third: Mac, sequence: u16) -> Vec<u8> {
    let mut f = alloc::vec![kind, flags, 0, 0];
    f.extend(to);
    f.extend(from);
    f.extend(third);
    f.extend((sequence << 4).to_le_bytes());
    f
}

/// The elements in `b`, each a number and its data.
pub fn elements(mut b: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let (&[id, len], rest) = b.split_first_chunk::<2>()?;
        let (data, rest) = rest.split_at_checked(len as usize)?;
        b = rest;
        Some((id, data))
    })
}

pub fn element(id: u8, data: &[u8]) -> Vec<u8> {
    let mut e = alloc::vec![id, data.len() as u8];
    e.extend_from_slice(data);
    e
}

pub fn ssid(name: &[u8]) -> Vec<u8> {
    element(SSID, name)
}

/// The rates of 802.11b (on 2.4 GHz) and g/a, in units of 500 kbit/s; the
/// high bit marks those everyone in the network must know.
pub fn rates(channel: u8) -> Vec<u8> {
    if channel > 14 {
        return element(RATES, &[0x8c, 18, 0x98, 36, 0xb0, 72, 96, 108]);
    }
    let mut e = element(RATES, &[0x82, 0x84, 0x8b, 0x96, 12, 18, 24, 36]);
    e.extend(element(MORE_RATES, &[48, 72, 96, 108]));
    e
}

/// The access point's network, from the body of a beacon or its like.
pub fn network(f: &Frame, tuned: u8, signal: i8) -> Option<Network> {
    // The time, the interval, the capabilities.
    let fixed: &[u8; 12] = f.body.first_chunk()?;
    let capabilities = u16::from_le_bytes([fixed[10], fixed[11]]);
    if capabilities & 1 == 0 {
        return None; // no access point
    }
    let find = |id| elements(&f.body[12..]).find(|e| e.0 == id).map(|e| e.1);
    let name = find(SSID)?;
    if name.is_empty() || name.len() > 32 || name.iter().all(|&b| b == 0) {
        return None; // hidden
    }
    let rsn = find(RSN);
    let security = match rsn {
        Some(r) if takes_wpa2(r) => Security::Wpa2,
        None if capabilities & 0x10 == 0 => Security::Open,
        _ => Security::Other,
    };
    Some(Network {
        ssid: name.to_vec(),
        bssid: f.third,
        channel: find(CHANNEL)
            .and_then(|c| c.first().copied())
            .unwrap_or(tuned),
        signal,
        security,
        rsn: rsn.map_or(Vec::new(), |r| element(RSN, r)),
    })
}

/// Whether an RSN element lets a station in with a password and AES.
fn takes_wpa2(r: &[u8]) -> bool {
    let suite = |n: u8| [0, 0x0f, 0xac, n];
    let list = |at: usize| {
        let n = u16::from_le_bytes(*r.get(at..)?.first_chunk()?) as usize;
        Some((
            r.get(at + 2..at + 2 + 4 * n)?.as_chunks::<4>().0,
            at + 2 + 4 * n,
        ))
    };
    let yes = || {
        let group = r.get(2..6)? == suite(4);
        let (ciphers, next) = list(6)?;
        let (logins, next) = list(next)?;
        // Protected management frames must not be a must.
        let must = r.get(next).is_some_and(|c| c & 0x40 != 0);
        Some(group && ciphers.contains(&suite(4)) && logins.contains(&suite(2)) && !must)
    };
    yes().unwrap_or(false)
}

/// An Ethernet frame's data as 802.11 carries it.
pub fn from_ethernet(e: &[u8]) -> Vec<u8> {
    let mut d = SNAP.to_vec();
    d.extend_from_slice(&e[12..]);
    d
}

/// The Ethernet frame in 802.11 data from `from` to `to`.
pub fn to_ethernet(to: Mac, from: Mac, data: &[u8]) -> Option<Vec<u8>> {
    let rest = data.strip_prefix(&SNAP)?;
    if rest.len() < 2 {
        return None;
    }
    Some([&to[..], &from, rest].concat())
}
