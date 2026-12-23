//! The part of Wi-Fi that is the same for every card: finding networks,
//! joining one (open, or WPA2 with a password), its keys, and turning
//! Ethernet's frames into 802.11's and back.
//!
//! A card's driver only implements [`Radio`]: tune, send a frame, hand over
//! what was received. Encryption is done here, so nothing about a card has
//! to be known for it. Frames are those of 802.11a/b/g: without fragments
//! and without the aggregation of 802.11n and later.
//!
//! Not there: WPA3, 802.1X logins (eduroam), protected management frames.
#![no_std]

extern crate alloc;

pub mod crypto;
pub mod frame;
pub mod keys;
mod link;

pub use link::{Failure, Link, State};

use alloc::vec::Vec;

pub type Mac = [u8; 6];

/// What a driver does for its card.
pub trait Radio {
    fn mac(&self) -> Mac;
    /// The channels the card and the law allow.
    fn channels(&self) -> &[u8];
    fn tune(&mut self, channel: u8);
    /// Sends an 802.11 frame, without its checksum; repeats it until it is
    /// acknowledged if it is for one station.
    fn send(&mut self, frame: &[u8]);
    /// The next received frame, without its checksum, and its strength in
    /// dBm.
    fn recv(&mut self) -> Option<(Vec<u8>, i8)>;
    /// The network whose frames to receive, or none; for cards that filter.
    fn joined(&mut self, _bssid: Option<Mac>) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    /// WPA2 with a password and AES (CCMP).
    Wpa2,
    /// Something else: it is shown and cannot be joined.
    Other,
}

/// A network, as one of its access points tells of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: Vec<u8>,
    pub bssid: Mac,
    pub channel: u8,
    pub signal: i8,
    pub security: Security,
    /// The security element it sent, which must come again in the handshake.
    pub(crate) rsn: Vec<u8>,
}
