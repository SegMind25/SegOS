//! Finds networks, joins one, and carries Ethernet's frames over it.

use crate::crypto::{ccmp_number, ccmp_open, ccmp_seal, hmac_sha1, password_key};
use crate::frame::{self, Frame, header};
use crate::keys::{EAPOL, Group, Handshake, Outcome};
use crate::{Mac, Network, Radio, Security};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// How long to listen on each channel.
const LISTEN_MS: u64 = 110;
/// How long to wait for an answer, and how often to ask.
const ANSWER_MS: u64 = 300;
const TRIES: u32 = 5;
/// The handshake's: the access point repeats its messages itself.
const HANDSHAKE_MS: u64 = 5000;
/// A network that was silent this long is gone.
const SILENCE_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The access point did not answer, or no longer does.
    NoAnswer,
    /// It refused, or ended the connection, with this reason.
    Refused(u16),
    /// The handshake did not come to its end: mostly the password.
    WrongPassword,
    /// It needs something that is not there.
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Scanning,
    Joining,
    Connected,
    Failed(Failure),
}

/// A step on the way into a network.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Authenticate,
    Associate,
    Handshake,
    Done,
}

struct Session {
    network: Network,
    step: Step,
    tries: u32,
    /// When to ask again or give up.
    due: u64,
    /// When the access point was last heard.
    heard: u64,
    handshake: Option<Handshake>,
    pairwise: Option<[u8; 16]>,
    /// The number of the last frame sent, and of the last received.
    sent: u64,
    received: u64,
    /// The group's keys: the new one and the one before.
    groups: Vec<Group>,
    last_sequence: Option<u16>,
}

pub struct Link<R: Radio> {
    pub radio: R,
    state: State,
    networks: Vec<Network>,
    /// The scan: which channel is next, and when.
    scan: Option<(usize, u64)>,
    tuned: u8,
    session: Option<Session>,
    sequence: u16,
    /// Random, and how many numbers were made of it.
    seed: [u8; 32],
    drawn: u32,
    received: VecDeque<Vec<u8>>,
}

impl<R: Radio> Link<R> {
    /// `seed` must be random.
    pub fn new(radio: R, seed: [u8; 32]) -> Link<R> {
        Link {
            radio,
            state: State::Idle,
            networks: Vec::new(),
            scan: None,
            tuned: 1,
            session: None,
            sequence: 0,
            seed,
            drawn: 0,
            received: VecDeque::new(),
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// What the last scan found, the strongest first, each name once.
    pub fn networks(&self) -> Vec<Network> {
        let mut all = self.networks.clone();
        all.sort_by_key(|n| -(n.signal as i32));
        let mut out: Vec<Network> = Vec::new();
        for n in all {
            if !out
                .iter()
                .any(|o| o.ssid == n.ssid && o.security == n.security)
            {
                out.push(n);
            }
        }
        out
    }

    /// Looks for networks; it leaves the one it is in.
    pub fn scan(&mut self, now: u64) {
        self.leave();
        self.networks.clear();
        self.scan = Some((0, now));
        self.state = State::Scanning;
    }

    /// Joins `network`; the password is of no matter in an open one.
    pub fn join(&mut self, network: &Network, password: &[u8], now: u64) {
        self.leave();
        self.scan = None;
        let station = self.radio.mac();
        let handshake = match network.security {
            Security::Open => None,
            Security::Wpa2 if (8..=63).contains(&password.len()) => Some(Handshake::new(
                password_key(password, &network.ssid),
                (network.bssid, station),
                self.random(),
                (&frame::RSN_WPA2, &network.rsn),
            )),
            Security::Wpa2 => return self.state = State::Failed(Failure::WrongPassword),
            Security::Other => return self.state = State::Failed(Failure::Unsupported),
        };
        self.tune(network.channel);
        self.radio.joined(Some(network.bssid));
        self.session = Some(Session {
            network: network.clone(),
            step: Step::Authenticate,
            tries: 0,
            due: now,
            heard: now,
            handshake,
            pairwise: None,
            sent: 0,
            received: 0,
            groups: Vec::new(),
            last_sequence: None,
        });
        self.state = State::Joining;
        self.poll(now);
    }

    pub fn leave(&mut self) {
        if let Some(s) = self.session.take() {
            if s.step != Step::Authenticate {
                // "The station is leaving."
                self.manage(frame::DEAUTH, s.network.bssid, &[3, 0]);
            }
            self.radio.joined(None);
        }
        self.state = State::Idle;
    }

    /// Sends an Ethernet frame; nothing happens without a connection.
    pub fn send(&mut self, ethernet: &[u8]) {
        if self.state == State::Connected && ethernet.len() >= 14 {
            self.data(ethernet);
        }
    }

    /// The next Ethernet frame that came.
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        self.received.pop_front()
    }

    /// Takes what the radio has, and does what is due. To be called when
    /// something was received, and every few hundredths of a second.
    pub fn poll(&mut self, now: u64) {
        while let Some((f, signal)) = self.radio.recv() {
            if let Some(f) = Frame::parse(&f) {
                self.input(&f, signal, now);
            }
        }
        if let Some((next, due)) = self.scan
            && now >= due
        {
            self.next_channel(next, now);
        }
        self.ask(now);
    }

    fn next_channel(&mut self, next: usize, now: u64) {
        let Some(&channel) = self.radio.channels().get(next) else {
            self.scan = None;
            self.state = State::Idle;
            return;
        };
        self.tune(channel);
        self.scan = Some((next + 1, now + LISTEN_MS));
        // From 52 on radar may be there: only listen.
        if channel < 52 {
            let ask = [frame::ssid(&[]), frame::rates(channel)].concat();
            self.manage(frame::PROBE_REQUEST, frame::BROADCAST, &ask);
        }
    }

    /// Asks the access point (again), or gives up.
    fn ask(&mut self, now: u64) {
        let Some(s) = &mut self.session else { return };
        let gone = s.step == Step::Done && now >= s.heard + SILENCE_MS;
        if !gone && (s.step == Step::Done || now < s.due) {
            return;
        }
        if gone || s.tries == TRIES {
            return self.fail(Failure::NoAnswer);
        }
        s.tries += 1;
        s.due = now + ANSWER_MS;
        let (step, network) = (s.step, s.network.clone());
        match step {
            // An open network's way, which WPA2 has too; then its number.
            Step::Authenticate => self.manage(frame::AUTH, network.bssid, &[0, 0, 1, 0, 0, 0]),
            Step::Associate => {
                let secure = network.security == Security::Wpa2;
                // In an access point's network, perhaps with secrets; short
                // preambles and slots; listens to every tenth beacon.
                let capabilities = 0x0421 | (secure as u16) << 4;
                let mut b = capabilities.to_le_bytes().to_vec();
                b.extend([10, 0]);
                b.extend(frame::ssid(&network.ssid));
                b.extend(frame::rates(network.channel));
                if secure {
                    b.extend(frame::RSN_WPA2);
                }
                self.manage(frame::ASSOC_REQUEST, network.bssid, &b);
            }
            Step::Handshake => self.fail(Failure::WrongPassword),
            Step::Done => {}
        }
    }

    fn input(&mut self, f: &Frame, signal: i8, now: u64) {
        if matches!(f.kind, frame::BEACON | frame::PROBE_RESPONSE) && self.scan.is_some() {
            if let Some(n) = frame::network(f, self.tuned, signal) {
                self.networks
                    .retain(|o| o.bssid != n.bssid || o.ssid != n.ssid);
                self.networks.push(n);
            }
            return;
        }
        let me = self.radio.mac();
        let Some(s) = &mut self.session else { return };
        let for_us = f.to == me || f.to[0] & 1 != 0;
        if f.from != s.network.bssid || !for_us {
            return;
        }
        s.heard = now;
        // What was repeated because our acknowledgement got lost.
        let again = f.flags & frame::RETRY != 0 && s.last_sequence == Some(f.sequence);
        if f.to == me {
            s.last_sequence = Some(f.sequence);
        }
        if again {
            return;
        }
        match f.kind {
            frame::AUTH | frame::ASSOC_RESPONSE if f.to == me => self.answer(f, now),
            frame::DEAUTH | frame::DISASSOC => {
                let reason = f.body.first_chunk().map_or(0, |b| u16::from_le_bytes(*b));
                let handshake = s.step == Step::Handshake;
                self.fail(if handshake {
                    Failure::WrongPassword
                } else {
                    Failure::Refused(reason)
                });
            }
            frame::DATA | frame::QOS_DATA if f.flags & 3 == frame::FROM_AP => self.data_in(f, now),
            _ => {}
        }
    }

    /// An answer to what [`Link::ask`] asked.
    fn answer(&mut self, f: &Frame, now: u64) {
        let Some(s) = &mut self.session else { return };
        let word = |at: usize| {
            f.body
                .get(at..at + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
        };
        let (ok, next) = match (s.step, f.kind) {
            (Step::Authenticate, frame::AUTH) if word(2) == Some(2) => (word(4), Step::Associate),
            (Step::Associate, frame::ASSOC_RESPONSE) if s.handshake.is_some() => {
                (word(2), Step::Handshake)
            }
            (Step::Associate, frame::ASSOC_RESPONSE) => (word(2), Step::Done),
            _ => return,
        };
        match ok {
            Some(0) => {}
            why => return self.fail(Failure::Refused(why.unwrap_or(0))),
        }
        (s.step, s.tries, s.due) = (next, 0, now);
        match next {
            Step::Handshake => s.due = now + HANDSHAKE_MS,
            Step::Done => self.state = State::Connected,
            _ => {}
        }
    }

    fn data_in(&mut self, f: &Frame, now: u64) {
        let Some(s) = &mut self.session else { return };
        let data = if f.flags & frame::PROTECTED != 0 {
            let Some(data) = s.open(f) else { return };
            data
        } else {
            f.body.to_vec()
        };
        let Some(e) = frame::to_ethernet(f.to, f.third, &data) else {
            return;
        };
        let kind = u16::from_be_bytes([e[12], e[13]]);
        let clear = f.flags & frame::PROTECTED == 0;
        if kind == EAPOL {
            // In the clear only until there are keys.
            if clear && s.pairwise.is_some() {
                return;
            }
            let out = s.handshake.as_mut().and_then(|h| h.input(&e[14..]));
            if let Some(out) = out {
                self.handshake_step(out, now);
            }
        } else if self.state == State::Connected && !(clear && s.handshake.is_some()) {
            self.received.push_back(e);
        }
    }

    fn handshake_step(&mut self, out: Outcome, now: u64) {
        let Some(s) = &self.session else { return };
        if let Some(m) = out.reply {
            // (Before the new keys are used: it goes as the question came.)
            let (ap, me) = (s.network.bssid, self.radio.mac());
            self.data(&[&ap[..], &me, &EAPOL.to_be_bytes(), &m].concat());
        }
        let Some(s) = &mut self.session else { return };
        if let Some(k) = out.pairwise {
            s.pairwise = Some(k);
            (s.sent, s.received, s.step, s.heard) = (0, 0, Step::Done, now);
            self.state = State::Connected;
        }
        if let Some(g) = out.group {
            // The one before is still used for a moment.
            s.groups.retain(|o| o.id != g.id);
            s.groups.insert(0, g);
            s.groups.truncate(2);
        }
    }

    /// Sends an Ethernet frame, encrypted once there are keys.
    fn data(&mut self, ethernet: &[u8]) {
        let sequence = self.next_sequence();
        let Some(s) = &mut self.session else { return };
        let to = ethernet[..6].try_into().unwrap();
        let from = ethernet[6..12].try_into().unwrap();
        let h = header(
            frame::DATA,
            frame::TO_AP,
            s.network.bssid,
            from,
            to,
            sequence,
        );
        let data = frame::from_ethernet(ethernet);
        let f = match &s.pairwise {
            Some(key) => {
                s.sent += 1;
                ccmp_seal(key, 0, s.sent, &h, &data)
            }
            None => [h, data].concat(),
        };
        self.radio.send(&f);
    }

    fn manage(&mut self, kind: u8, to: Mac, body: &[u8]) {
        let (me, sequence) = (self.radio.mac(), self.next_sequence());
        let mut f = header(kind, 0, to, me, to, sequence);
        f.extend_from_slice(body);
        self.radio.send(&f);
    }

    fn fail(&mut self, why: Failure) {
        self.session = None;
        self.radio.joined(None);
        self.state = State::Failed(why);
    }

    fn tune(&mut self, channel: u8) {
        self.tuned = channel;
        self.radio.tune(channel);
    }

    fn next_sequence(&mut self) -> u16 {
        self.sequence = (self.sequence + 1) & 0xfff;
        self.sequence
    }

    fn random(&mut self) -> [u8; 32] {
        self.drawn += 1;
        let mut out = [0; 32];
        for (i, part) in out.chunks_mut(20).enumerate() {
            let h = hmac_sha1(&self.seed, &[&self.drawn.to_le_bytes(), &[i as u8]]);
            part.copy_from_slice(&h[..part.len()]);
        }
        out
    }
}

impl Session {
    /// Decrypts a frame; None if it is not good, or was there before.
    fn open(&mut self, f: &Frame) -> Option<Vec<u8>> {
        let (id, number) = ccmp_number(f.body)?;
        let (key, received) = if f.to[0] & 1 != 0 {
            let g = self.groups.iter_mut().find(|g| g.id == id)?;
            (&g.key, &mut g.received)
        } else {
            (self.pairwise.as_ref()?, &mut self.received)
        };
        if number <= *received {
            return None;
        }
        let data = ccmp_open(key, f.header, f.body)?;
        *received = number;
        Some(data)
    }
}
