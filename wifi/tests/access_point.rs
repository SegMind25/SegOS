//! Joins networks of an access point that is made here, as the standard
//! describes it.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use wifi::crypto::*;
use wifi::{Failure, Link, Mac, Radio, Security, State};

const AP: Mac = [2, 0, 0, 0, 0, 0xa1];
const ME: Mac = [2, 0, 0, 0, 0, 0x01];
const HOST: Mac = [2, 0, 0, 0, 0, 0xee];
const RSN: [u8; 22] = *b"\x30\x14\x01\0\0\x0f\xac\x04\x01\0\0\x0f\xac\x04\x01\0\0\x0f\xac\x02\0\0";
const GROUP: [u8; 16] = [7; 16];

#[derive(Default)]
struct Ap {
    password: Option<&'static str>,
    tuned: u8,
    to_station: VecDeque<Vec<u8>>,
    /// Ethernet frames that arrived.
    arrived: Vec<Vec<u8>>,
    keys: Option<[u8; 48]>,
    sent: u64,
    sequence: u16,
    /// The third message, to send it again.
    third: Vec<u8>,
    joined: bool,
    deaf: bool,
}

/// RFC 3394, the way there.
fn wrap(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let aes = Aes::new(key);
    let (mut a, mut r) = ([0xa6u8; 8], data.to_vec());
    for t in 1..=6 * r.len() / 8 {
        let i = (t - 1) % (r.len() / 8) * 8;
        let mut b = [0; 16];
        b[..8].copy_from_slice(&a);
        b[8..].copy_from_slice(&r[i..i + 8]);
        aes.encrypt(&mut b);
        let n = u64::from_be_bytes(b[..8].try_into().unwrap()) ^ t as u64;
        a = n.to_be_bytes();
        r[i..i + 8].copy_from_slice(&b[8..]);
    }
    [&a[..], &r].concat()
}

impl Ap {
    fn frame(&mut self, kind: u8, flags: u8, to: Mac, third: Mac, body: &[u8]) {
        self.sequence += 1;
        let s = (self.sequence << 4).to_le_bytes();
        let f = [&[kind, flags, 0, 0][..], &to, &AP, &third, &s, body].concat();
        self.to_station.push_back(f);
    }

    /// Data from `HOST`, encrypted with `key`.
    fn data(&mut self, to: Mac, id: u8, key: &[u8; 16], payload: &[u8]) {
        self.sent += 1;
        let s = (self.sequence << 4).to_le_bytes();
        let h = [&[8, 2, 0, 0][..], &to, &AP, &HOST, &s].concat();
        let d = [b"\xaa\xaa\x03\0\0\0\x08\0", payload].concat();
        let f = ccmp_seal(key, id, self.sent, &h, &d);
        self.to_station.push_back(f);
    }

    fn eapol(&mut self, info: u16, replay: u64, data: &[u8]) -> Vec<u8> {
        let mut m = vec![0; 99];
        (m[0], m[1], m[4]) = (2, 3, 2);
        m[2..4].copy_from_slice(&(95 + data.len() as u16).to_be_bytes());
        m[5..7].copy_from_slice(&info.to_be_bytes());
        m[16] = replay as u8;
        m[17..49].fill(0x55); // the random number
        m[97..99].copy_from_slice(&(data.len() as u16).to_be_bytes());
        m.extend_from_slice(data);
        if info & 0x100 != 0 {
            let c = hmac_sha1(&self.keys.unwrap()[..16], &[&m]);
            m[81..97].copy_from_slice(&c[..16]);
        }
        let d = [b"\xaa\xaa\x03\0\0\0\x88\x8e", &m[..]].concat();
        self.frame(8, 2, ME, AP, &d);
        self.to_station.back().unwrap().clone()
    }

    fn input(&mut self, f: &[u8]) {
        let body = &f[24..];
        match f[0] {
            0x40 if self.tuned == 6 => {
                let secret = if self.password.is_some() { 0x11 } else { 1 };
                let mut b = vec![0, 0, 0, 0, 0, 0, 0, 0, 100, 0, secret, 0];
                b.extend(b"\0\x04Home\x03\x01\x06");
                if self.password.is_some() {
                    b.extend(RSN);
                }
                self.frame(0x50, 0, ME, AP, &b);
            }
            0xb0 if self.tuned == 6 => self.frame(0xb0, 0, ME, AP, &[0, 0, 2, 0, 0, 0]),
            0x00 => {
                self.frame(0x10, 0, ME, AP, &[1, 0, 0, 0, 1, 0xc0]);
                match self.password {
                    Some(_) => drop(self.eapol(0x008a, 1, &[])),
                    None => self.joined = true,
                }
            }
            0x08 => {
                let clear;
                let d = if f[1] & 0x40 != 0 {
                    let k = self.keys.unwrap()[32..].try_into().unwrap();
                    clear = ccmp_open(&k, &f[..24], body).expect("wrongly encrypted");
                    &clear[..]
                } else {
                    body
                };
                if d[6..8] == [0x88, 0x8e] {
                    self.handshake(&d[8..]);
                } else {
                    assert!(self.joined);
                    self.arrived
                        .push([&f[16..22], &f[10..16], &d[6..]].concat());
                }
            }
            _ => {}
        }
    }

    fn handshake(&mut self, m: &[u8]) {
        let good = |k: &[u8; 48]| {
            let mut z = m.to_vec();
            z[81..97].fill(0);
            hmac_sha1(&k[..16], &[&z])[..16] == m[81..97]
        };
        match u16::from_be_bytes([m[5], m[6]]) {
            0x010a => {
                let password = self.password.unwrap().as_bytes();
                let nonce = &m[17..49];
                let (a, b) = (nonce.min(&[0x55; 32]), nonce.max(&[0x55; 32]));
                let seed = [&ME[..], &AP, a, b].concat();
                let keys = prf(
                    &password_key(password, b"Home"),
                    "Pairwise key expansion",
                    &seed,
                );
                if !good(&keys) {
                    return; // it asks again, and then gives up
                }
                assert_eq!(m[99..], RSN);
                self.keys = Some(keys);
                let mut d = [&RSN[..], b"\xdd\x16\0\x0f\xac\x01\x01\0", &GROUP].concat();
                d.push(0xdd);
                d.resize(48, 0);
                let d = wrap(keys[16..32].try_into().unwrap(), &d);
                self.third = self.eapol(0x13ca, 2, &d);
            }
            0x030a => {
                assert!(good(&self.keys.unwrap()));
                self.joined = true;
            }
            0x0302 => assert!(good(&self.keys.unwrap())),
            i => panic!("a message with {i:#x}"),
        }
    }
}

#[derive(Clone)]
struct Air(Rc<RefCell<Ap>>);

impl Radio for Air {
    fn mac(&self) -> Mac {
        ME
    }
    fn channels(&self) -> &[u8] {
        &[1, 6, 11]
    }
    fn tune(&mut self, channel: u8) {
        self.0.borrow_mut().tuned = channel;
    }
    fn send(&mut self, frame: &[u8]) {
        let mut ap = self.0.borrow_mut();
        if !ap.deaf {
            ap.input(frame);
        }
    }
    fn recv(&mut self) -> Option<(Vec<u8>, i8)> {
        Some((self.0.borrow_mut().to_station.pop_front()?, -40))
    }
}

struct Test {
    ap: Air,
    link: Link<Air>,
    now: u64,
}

impl Test {
    fn new(password: Option<&'static str>) -> Test {
        let ap = Air(Rc::new(RefCell::new(Ap {
            password,
            ..Ap::default()
        })));
        let link = Link::new(ap.clone(), [9; 32]);
        Test { ap, link, now: 0 }
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            self.link.poll(self.now);
        }
    }

    /// Finds the network and joins it.
    fn join(&mut self, password: &str) -> State {
        self.link.scan(self.now);
        self.wait(500);
        assert_eq!(self.link.state(), State::Idle);
        let found = self.link.networks();
        assert_eq!((found.len(), &found[0].ssid[..]), (1, &b"Home"[..]));
        assert_eq!((found[0].channel, found[0].signal), (6, -40));
        self.link.join(&found[0], password.as_bytes(), self.now);
        self.wait(100);
        self.link.state()
    }

    /// The payloads that came through.
    fn received(&mut self) -> Vec<Vec<u8>> {
        self.wait(10);
        std::iter::from_fn(|| self.link.recv()).collect()
    }
}

fn ethernet(to: Mac, from: Mac, payload: &[u8]) -> Vec<u8> {
    [&to[..], &from, &[8, 0], payload].concat()
}

#[test]
fn open_network() {
    let mut t = Test::new(None);
    assert_eq!(t.join(""), State::Connected);
    assert_eq!(t.link.networks()[0].security, Security::Open);
    let e = ethernet(HOST, ME, b"hello");
    t.link.send(&e);
    assert_eq!(t.ap.0.borrow().arrived, [e]);
    let body = b"\xaa\xaa\x03\0\0\0\x08\0welcome";
    t.ap.0.borrow_mut().frame(8, 2, ME, HOST, body);
    assert_eq!(t.received(), [ethernet(ME, HOST, b"welcome")]);
}

#[test]
fn wpa2_network() {
    let mut t = Test::new(Some("correct horse"));
    assert_eq!(t.join("correct horse"), State::Connected);
    let e = ethernet(HOST, ME, b"hello");
    t.link.send(&e);
    assert_eq!(t.ap.0.borrow().arrived, [e]);

    let pair: [u8; 16] = t.ap.0.borrow().keys.unwrap()[32..].try_into().unwrap();
    let all = [0xff; 6];
    {
        let mut ap = t.ap.0.borrow_mut();
        ap.data(ME, 0, &pair, b"for you");
        ap.data(all, 1, &GROUP, b"for all");
        // In the clear: not from the network.
        ap.frame(8, 2, ME, HOST, b"\xaa\xaa\x03\0\0\0\x08\0forged");
        // Once more, as it was.
        let again = ap.to_station[0].clone();
        ap.to_station.push_back(again);
    }
    let want = [
        ethernet(ME, HOST, b"for you"),
        ethernet(all, HOST, b"for all"),
    ];
    assert_eq!(t.received(), want);

    // The third message again does not make the frames' numbers begin
    // again (the attack called KRACK).
    let third = t.ap.0.borrow().third.clone();
    t.ap.0.borrow_mut().to_station.push_back(third);
    t.wait(20);
    t.link.send(&ethernet(HOST, ME, b"two"));
    assert_eq!(t.ap.0.borrow().arrived.len(), 2);
    assert_eq!(t.link.state(), State::Connected);
}

#[test]
fn new_group_key() {
    let mut t = Test::new(Some("correct horse"));
    t.join("correct horse");
    let new = [8; 16];
    {
        let mut ap = t.ap.0.borrow_mut();
        let mut d = [b"\xdd\x16\0\x0f\xac\x01\x02\0", &new[..]].concat();
        d.resize(24, 0);
        let keys = ap.keys.unwrap();
        let d = wrap(keys[16..32].try_into().unwrap(), &d);
        // (Encrypted, as all is by now.)
        ap.eapol(0x1382, 3, &d);
        let f = ap.to_station.pop_back().unwrap();
        ap.sent += 1;
        let f = ccmp_seal(
            keys[32..].try_into().unwrap(),
            0,
            ap.sent,
            &f[..24],
            &f[24..],
        );
        ap.to_station.push_back(f);
        ap.data([0xff; 6], 2, &new, b"new");
        ap.data([0xff; 6], 1, &GROUP, b"old");
    }
    assert_eq!(t.received().len(), 2);
}

#[test]
fn failures() {
    let wrong = State::Failed(Failure::WrongPassword);
    let mut t = Test::new(Some("correct horse"));
    assert_eq!(t.join("wrong horse"), State::Joining);
    t.wait(6000);
    assert_eq!(t.link.state(), wrong);
    assert_eq!(t.join("short"), wrong);

    // It goes away, and comes back.
    assert_eq!(t.join("correct horse"), State::Connected);
    t.wait(11_000);
    assert_eq!(t.link.state(), State::Failed(Failure::NoAnswer));
    assert_eq!(t.join("correct horse"), State::Connected);
    t.ap.0.borrow_mut().frame(0xc0, 0, ME, AP, &[4, 0]);
    t.wait(10);
    assert_eq!(t.link.state(), State::Failed(Failure::Refused(4)));

    let found = t.link.networks();
    t.ap.0.borrow_mut().deaf = true;
    t.link.join(&found[0], b"correct horse", t.now);
    t.wait(3000);
    assert_eq!(t.link.state(), State::Failed(Failure::NoAnswer));
}

/// Whatever is in the air, it does not end the program.
#[test]
fn noise() {
    let mut seed = 1u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize
    };
    for round in 0..30 {
        let mut t = Test::new(Some("correct horse"));
        t.join("correct horse");
        let third = t.ap.0.borrow().third.clone();
        t.ap.0.borrow_mut().frame(0x80, 0, [0xff; 6], AP, &[1; 60]);
        let beacon = t.ap.0.borrow_mut().to_station.pop_back().unwrap();
        if round % 2 == 0 {
            t.link.scan(t.now);
        }
        for _ in 0..50 {
            let mut f = if next() % 2 == 0 {
                third.clone()
            } else {
                beacon.clone()
            };
            for _ in 0..1 + next() % 4 {
                // (The addresses stay, or it would not even look.)
                let at = [0, 1, 22 + next() % (f.len() - 22)][next() % 3];
                f[at] = next() as u8;
            }
            f.truncate(next() % (2 * f.len()));
            t.ap.0.borrow_mut().to_station.push_back(f);
        }
        t.wait(20);
    }
}
