//! WPA2's handshake, as the station: both sides show that they know the
//! password without telling it, and agree on keys.

use crate::Mac;
use crate::crypto::{self, hmac_sha1, prf, same};
use crate::frame::{RSN, elements};
use alloc::vec::Vec;

/// EAPOL's number in Ethernet.
pub const EAPOL: u16 = 0x888e;

// What a message says of itself.
const VERSION: u16 = 2; // AES and HMAC-SHA1
const PAIRWISE: u16 = 1 << 3;
const INSTALL: u16 = 1 << 6;
const ACK: u16 = 1 << 7;
const CHECKED: u16 = 1 << 8;
const SECURE: u16 = 1 << 9;
const ENCRYPTED: u16 = 1 << 12;

// Where things are in a message.
const INFO: usize = 5;
const REPLAY: usize = 9;
const NONCE: usize = 17;
const CHECK: usize = 81;
const DATA_LEN: usize = 97;
const DATA: usize = 99;

/// A key, its number, and the number of the last frame it opened.
#[derive(Clone, PartialEq, Eq)]
pub struct Group {
    pub id: u8,
    pub key: [u8; 16],
    pub received: u64,
}

/// What came of a message.
#[derive(Default)]
pub struct Outcome {
    pub reply: Option<Vec<u8>>,
    /// New keys, to use from now on (after the reply).
    pub pairwise: Option<[u8; 16]>,
    pub group: Option<Group>,
}

pub struct Handshake {
    network_key: [u8; 32],
    ap: Mac,
    station: Mac,
    nonce: [u8; 32],
    /// The security elements: ours, and the one the network announced.
    ours: Vec<u8>,
    theirs: Vec<u8>,
    ap_nonce: [u8; 32],
    /// Checks messages, unwraps keys, encrypts data: 16 bytes each.
    keys: Option<[u8; 48]>,
    /// The number of the last message that was checked.
    replay: Option<u64>,
    /// Keys are taken into use once, however often the message comes:
    /// their frame numbers must not begin again.
    installed: bool,
    group: Option<(u8, [u8; 16])>,
}

impl Handshake {
    /// `nonce` must be random, and new each time.
    pub fn new(
        network_key: [u8; 32],
        (ap, station): (Mac, Mac),
        nonce: [u8; 32],
        (ours, theirs): (&[u8], &[u8]),
    ) -> Handshake {
        Handshake {
            network_key,
            ap,
            station,
            nonce,
            ours: ours.to_vec(),
            theirs: theirs.to_vec(),
            ap_nonce: [0; 32],
            keys: None,
            replay: None,
            installed: false,
            group: None,
        }
    }

    /// Takes a message (from the EAPOL header on); None if it is wrong.
    pub fn input(&mut self, m: &[u8]) -> Option<Outcome> {
        let len = 4 + u16::from_be_bytes([*m.get(2)?, *m.get(3)?]) as usize;
        let m = m
            .get(..len)
            .filter(|m| m.len() >= DATA && m[1] == 3 && m[4] == 2)?;
        let info = u16::from_be_bytes([m[INFO], m[INFO + 1]]);
        let replay = u64::from_be_bytes(*m[REPLAY..].first_chunk()?);
        let data =
            m.get(DATA..DATA + u16::from_be_bytes([m[DATA_LEN], m[DATA_LEN + 1]]) as usize)?;
        if info & 7 != VERSION || info & ACK == 0 {
            return None;
        }
        if info & CHECKED == 0 {
            return (info & PAIRWISE != 0).then(|| self.first(m, replay))?;
        }
        let keys = self.keys?;
        let good = same(&check(&keys, m), &m[CHECK..CHECK + 16]);
        if !good || self.replay.is_some_and(|r| replay <= r) {
            return None;
        }
        self.replay = Some(replay);
        if info & ENCRYPTED == 0 {
            return None;
        }
        let data = crypto::unwrap(keys[16..32].try_into().unwrap(), data)?;
        let group = group_key(&data);
        let mut out = Outcome::default();
        if info & PAIRWISE != 0 {
            // The third message. The network says again what it is, now
            // where nobody else can.
            let said = elements(&data).find(|e| e.0 == RSN)?.1;
            let real = self.theirs.get(2..) == Some(said) && m[NONCE..NONCE + 32] == self.ap_nonce;
            if !real || info & INSTALL == 0 || group.is_none() {
                return None;
            }
            if !core::mem::replace(&mut self.installed, true) {
                out.pairwise = keys[32..].try_into().ok();
            }
            out.reply = Some(self.message(PAIRWISE | SECURE, replay, &[0; 32], &[]));
        } else {
            out.reply = Some(self.message(SECURE, replay, &[0; 32], &[]));
        }
        if let Some((id, key)) = group.filter(|g| self.group != Some(*g)) {
            self.group = Some((id, key));
            // The last number used before we came.
            let n: [u8; 8] = *m[65..].first_chunk()?;
            let received = u64::from_le_bytes(n) & 0xffff_ffff_ffff;
            out.group = Some(Group { id, key, received });
        }
        Some(out)
    }

    /// The first message: the access point's random number. Ours goes back.
    fn first(&mut self, m: &[u8], replay: u64) -> Option<Outcome> {
        // (Not once the keys are in use: anyone could have sent it.)
        if self.installed {
            return None;
        }
        self.ap_nonce = m[NONCE..NONCE + 32].try_into().unwrap();
        let (a, b) = (self.ap.min(self.station), self.ap.max(self.station));
        let (c, d) = (self.ap_nonce.min(self.nonce), self.ap_nonce.max(self.nonce));
        let data = [&a[..], &b, &c, &d].concat();
        self.keys = Some(prf(&self.network_key, "Pairwise key expansion", &data));
        let (nonce, ours) = (self.nonce, self.ours.clone());
        Some(Outcome {
            reply: Some(self.message(PAIRWISE, replay, &nonce, &ours)),
            ..Outcome::default()
        })
    }

    fn message(&self, info: u16, replay: u64, nonce: &[u8; 32], data: &[u8]) -> Vec<u8> {
        let mut m = alloc::vec![0; DATA];
        (m[0], m[1], m[4]) = (1, 3, 2);
        m[2..4].copy_from_slice(&((DATA - 4 + data.len()) as u16).to_be_bytes());
        m[INFO..INFO + 2].copy_from_slice(&(info | VERSION | CHECKED).to_be_bytes());
        m[REPLAY..REPLAY + 8].copy_from_slice(&replay.to_be_bytes());
        m[NONCE..NONCE + 32].copy_from_slice(nonce);
        m[DATA_LEN..DATA].copy_from_slice(&(data.len() as u16).to_be_bytes());
        m.extend_from_slice(data);
        let c = check(self.keys.as_ref().unwrap(), &m);
        m[CHECK..CHECK + 16].copy_from_slice(&c);
        m
    }
}

/// The check of a message, which is made with zeros in its place.
fn check(keys: &[u8; 48], m: &[u8]) -> [u8; 16] {
    let parts = [&m[..CHECK], &[0; 16], &m[CHECK + 16..]];
    *hmac_sha1(&keys[..16], &parts).first_chunk().unwrap()
}

/// The group's key among a message's data.
fn group_key(data: &[u8]) -> Option<(u8, [u8; 16])> {
    elements(data).find_map(|(id, d)| {
        let d = d.strip_prefix(&[0, 0x0f, 0xac, 1])?;
        (id == 0xdd).then_some((d.first()? & 3, d.get(2..)?.try_into().ok()?))
    })
}
