//! TCP (RFC 9293): connections, listening, retransmission, flow control.
//!
//! Each connection is a [`Tcb`]: its state behind a spinlock, and a wait
//! queue for the threads reading, writing, connecting or accepting on it.
//! The network thread feeds it segments ([`input`]) and runs its timers
//! ([`tick`]); the socket calls (`inet.rs`) read and write its buffers.
//!
//! Windows scale (RFC 7323), segments arriving out of order are kept and
//! reported in selective acknowledgements (RFC 2018), and a loss the
//! acknowledgements show is repaired at once (fast retransmit, with the
//! peer's SACK blocks or as NewReno). Congestion control is Reno's (RFC
//! 5681) with ten segments to begin with (RFC 6928); the retransmission
//! timer follows the measured round trip (RFC 6298) and goes back to the
//! oldest unacknowledged byte. Every segment is acknowledged. There are no
//! timestamps, so one round trip per window is measured.

use super::ip::{self, PROTO_TCP};
use super::ip6::{self, Ip, as_v4};
use crate::abi::{Errno, KResult};
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;

pub const SNDBUF: usize = 256 * 1024;
pub const RCVBUF: usize = 1024 * 1024;
/// Our window goes out in units of 32 bytes: 2 MiB is the most it can say.
const RCV_SHIFT: u32 = 5;
/// Pieces kept out of order at most.
const OOO_MAX: usize = 1024;
/// The initial window: ten segments.
const INITIAL_SEGMENTS: u32 = 10;
const CWND_MAX: u32 = 4 << 20;
const RTO_INITIAL: u64 = 400;
const RTO_MIN: u64 = 200;
const RTO_MAX: u64 = 30_000;
const MAX_RETRIES: u32 = 12;
const TIME_WAIT_MS: u64 = 2_000;
const MS: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Closed,
    Listen,
    SynSent,
    SynRcvd,
    Established,
    FinWait1,
    FinWait2,
    Closing,
    TimeWait,
    CloseWait,
    LastAck,
}

pub type Endpoint = (Ip, u16);

/// `n` bytes of `q` from `at` on.
fn piece(q: &VecDeque<u8>, at: usize, n: usize) -> Vec<u8> {
    let (a, b) = q.as_slices();
    let mut v = Vec::with_capacity(n);
    v.extend_from_slice(&a[at.min(a.len())..(at + n).min(a.len())]);
    v.extend_from_slice(&b[at.saturating_sub(a.len())..(at + n).saturating_sub(a.len())]);
    v
}

pub struct Conn {
    pub state: State,
    pub local: Endpoint,
    pub remote: Endpoint,
    iss: u32,
    snd_una: u32,
    snd_nxt: u32,
    /// The highest `snd_nxt` ever was: it goes back on a timeout.
    snd_max: u32,
    snd_wnd: u32,
    /// The peer's window comes in units of `1 << snd_shift`.
    snd_shift: u32,
    /// Window scaling and selective acknowledgements: offered by us, and
    /// once the peer's SYN is there, agreed.
    scaling: bool,
    sack: bool,
    rcv_nxt: u32,
    adv_wnd: u32,
    /// Bytes from `snd_una` on: sent but unacknowledged, then unsent.
    sndbuf: VecDeque<u8>,
    pub rcvbuf: VecDeque<u8>,
    /// The application shut down writing: send FIN after the data.
    fin_wanted: bool,
    fin_sent: bool,
    /// The acknowledgement that covers our FIN, once it was sent.
    fin_ack: Option<u32>,
    pub peer_fin: bool,
    /// Data that came before what precedes it: in order, never
    /// overlapping, all after `rcv_nxt`.
    ooo: Vec<(u32, Vec<u8>)>,
    /// Where the newest piece out of order starts (reported first).
    ooo_last: u32,
    /// Where the peer's FIN is, if it was seen.
    fin_at: Option<u32>,
    pub rd_shut: bool,
    /// The error the next call reports (SO_ERROR).
    pub error: Option<Errno>,
    mss: u16,
    // Congestion control.
    cwnd: u32,
    ssthresh: u32,
    /// Bytes acknowledged towards the next segment of `cwnd`.
    acked: u32,
    dup_acks: u32,
    /// Repairing a loss, until this is acknowledged.
    recovering: bool,
    recover: u32,
    /// How far the repair sent again.
    rtx_next: u32,
    /// What the peer reported to have beyond `snd_una`: in order, apart.
    sacked: Vec<(u32, u32)>,
    /// The segment whose round trip is measured: its end, when it left.
    timing: Option<(u32, u64)>,
    /// Smoothed round trip and its variation, in ms.
    rtt: Option<(u64, u64)>,
    rto: u64,
    rtx_at: Option<u64>,
    retries: u32,
    time_wait_until: u64,
    // Listening sockets.
    backlog: VecDeque<Arc<Tcb>>,
    backlog_max: usize,
    parent: Weak<Tcb>,
    /// No socket refers to it any more (closed by the application).
    orphan: bool,
}

pub struct Tcb {
    pub c: SpinLock<Conn>,
    pub wait: WaitQueue,
    /// Bumped on every readiness change.
    pub generation: AtomicU64,
    /// Its pollers' key.
    pub keys: u64,
}

impl Tcb {
    fn new(c: Conn) -> Arc<Tcb> {
        Arc::new(Tcb {
            c: SpinLock::new(c),
            wait: WaitQueue::new(),
            generation: AtomicU64::new(1),
            keys: crate::fs::poll_key(crate::fs::new_ino()),
        })
    }
}

type Key = (Ip, u16, Ip, u16);

static CONNS: SpinLock<BTreeMap<Key, Arc<Tcb>>> = SpinLock::new(BTreeMap::new());
static LISTENERS: SpinLock<Vec<Arc<Tcb>>> = SpinLock::new(Vec::new());

fn now_ms() -> u64 {
    crate::time::monotonic_ns() / MS
}

fn lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}
fn le(a: u32, b: u32) -> bool {
    !lt(b, a)
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    crate::random::fill(&mut b);
    u32::from_le_bytes(b)
}

/// Who waits for data waits by this key, everybody else by all of them.
const DATA: u64 = 1;

fn changed(t: &Tcb) {
    t.generation.fetch_add(1, Ordering::Release);
    // (A receipt for what was sent is nothing for a reader.)
    let for_all = t.c.lock().readable();
    t.wait.wake_keys(if for_all { u64::MAX } else { !DATA });
    crate::fs::poll_notify_keys(t.keys);
}

impl Conn {
    /// Whether a reader need not wait: for data, or because none comes.
    fn readable(&self) -> bool {
        !self.rcvbuf.is_empty()
            || self.peer_fin
            || self.rd_shut
            || self.error.is_some()
            || self.state == State::Closed
    }

    fn new(local: Endpoint, remote: Endpoint, state: State) -> Conn {
        let iss = random_u32();
        Conn {
            state,
            local,
            remote,
            iss,
            snd_una: iss,
            snd_nxt: iss,
            snd_max: iss,
            snd_wnd: 0,
            snd_shift: 0,
            scaling: true,
            #[cfg(not(feature = "ktest"))]
            sack: true,
            #[cfg(feature = "ktest")]
            sack: tests::SACK.load(Ordering::Relaxed),
            rcv_nxt: 0,
            adv_wnd: 0,
            sndbuf: VecDeque::new(),
            rcvbuf: VecDeque::new(),
            fin_wanted: false,
            fin_sent: false,
            fin_ack: None,
            peer_fin: false,
            ooo: Vec::new(),
            ooo_last: 0,
            fin_at: None,
            rd_shut: false,
            error: None,
            mss: 536,
            cwnd: 536 * INITIAL_SEGMENTS,
            ssthresh: CWND_MAX,
            acked: 0,
            dup_acks: 0,
            recovering: false,
            recover: iss,
            rtx_next: iss,
            sacked: Vec::new(),
            timing: None,
            rtt: None,
            rto: RTO_INITIAL,
            rtx_at: None,
            retries: 0,
            time_wait_until: 0,
            backlog: VecDeque::new(),
            backlog_max: 0,
            parent: Weak::new(),
            orphan: false,
        }
    }

    fn window(&self) -> u32 {
        let shift = self.rcv_shift();
        let free = (RCVBUF - self.rcvbuf.len().min(RCVBUF)) as u32;
        (free >> shift).min(65535) << shift
    }

    fn rcv_shift(&self) -> u32 {
        if self.scaling { RCV_SHIFT } else { 0 }
    }

    /// What fits in a packet to the peer. (IPv6's header is 20 longer.)
    fn our_mss(&self) -> u16 {
        let header = if as_v4(self.remote.0).is_some() {
            40
        } else {
            60
        };
        (ip::mtu(self.remote.0) - header) as u16
    }

    /// Takes the terms from the peer's SYN.
    fn agree(&mut self, seg: &Seg) {
        self.rcv_nxt = seg.seq.wrapping_add(1);
        self.mss = seg.mss.unwrap_or(536).clamp(64, self.our_mss());
        self.cwnd = self.mss as u32 * INITIAL_SEGMENTS;
        self.scaling = seg.scale.is_some();
        self.snd_shift = seg.scale.unwrap_or(0).min(14) as u32;
        self.sack = seg.sack_ok;
        self.snd_wnd = seg.wnd; // (a SYN's window is not scaled)
    }

    /// The options of a segment with `flags`, padded to a multiple of 4.
    fn options(&self, flags: u8, data: usize) -> Vec<u8> {
        let mut o = Vec::new();
        if flags & SYN != 0 {
            o.extend_from_slice(&[2, 4]);
            o.extend_from_slice(&self.our_mss().to_be_bytes());
            if self.scaling {
                o.extend_from_slice(&[1, 3, 3, RCV_SHIFT as u8]);
            }
            if self.sack {
                o.extend_from_slice(&[1, 1, 4, 2]);
            }
        } else if self.sack && !self.ooo.is_empty() && flags & ACK != 0 && data == 0 {
            let mut blocks: Vec<(u32, u32)> = Vec::new();
            for (s, d) in &self.ooo {
                let end = s.wrapping_add(d.len() as u32);
                match blocks.last_mut() {
                    Some(b) if b.1 == *s => b.1 = end,
                    _ => blocks.push((*s, end)),
                }
            }
            // The one that just grew comes first.
            if let Some(i) = blocks
                .iter()
                .position(|b| le(b.0, self.ooo_last) && lt(self.ooo_last, b.1))
            {
                blocks[..=i].rotate_right(1);
            }
            blocks.truncate(4);
            o.extend_from_slice(&[1, 1, 5, 2 + 8 * blocks.len() as u8]);
            for (s, e) in blocks {
                o.extend_from_slice(&s.to_be_bytes());
                o.extend_from_slice(&e.to_be_bytes());
            }
        }
        o
    }

    /// Sends one segment.
    fn emit(&mut self, seq: u32, flags: u8, data: &[u8]) {
        let options = self.options(flags, data.len());
        let hlen = 20 + options.len();
        let mut s = Vec::with_capacity(hlen + data.len());
        s.extend_from_slice(&self.local.1.to_be_bytes());
        s.extend_from_slice(&self.remote.1.to_be_bytes());
        s.extend_from_slice(&seq.to_be_bytes());
        let ack = if flags & ACK != 0 { self.rcv_nxt } else { 0 };
        s.extend_from_slice(&ack.to_be_bytes());
        s.push(((hlen / 4) as u8) << 4);
        s.push(flags);
        let wnd = self.window();
        self.adv_wnd = wnd;
        let field = if flags & SYN != 0 {
            wnd.min(65535)
        } else {
            wnd >> self.rcv_shift()
        };
        s.extend_from_slice(&(field as u16).to_be_bytes());
        s.extend_from_slice(&[0, 0, 0, 0]);
        s.extend_from_slice(&options);
        s.extend_from_slice(data);
        let c = ip::checksum(
            &s,
            ip::pseudo(self.local.0, self.remote.0, PROTO_TCP, s.len()),
        );
        s[16..18].copy_from_slice(&c.to_be_bytes());
        let _ = ip::output(self.local.0, self.remote.0, PROTO_TCP, &s);
    }

    fn send_ack(&mut self) {
        let seq = self.snd_nxt;
        self.emit(seq, ACK, &[]);
    }

    fn in_flight(&self) -> u32 {
        self.snd_nxt.wrapping_sub(self.snd_una)
    }

    fn arm(&mut self) {
        if self.rtx_at.is_none() {
            self.rtx_at = Some(now_ms() + self.rto);
        }
    }

    /// Bytes sent and not known to have arrived or been lost.
    fn pipe(&self) -> u32 {
        if !self.recovering {
            // (What was reported lets as much more out: RFC 3042.)
            let reported: u32 = self.sacked.iter().map(|b| b.1.wrapping_sub(b.0)).sum();
            return self.in_flight().saturating_sub(reported);
        }
        // Below the highest block, what was neither reported nor sent
        // again is lost.
        let Some(&(_, high)) = self.sacked.last() else {
            return self.in_flight();
        };
        let again = self.rtx_next.wrapping_sub(self.snd_una);
        let reported: u32 = self
            .sacked
            .iter()
            .filter(|b| lt(b.0, self.rtx_next))
            .map(|b| b.1.wrapping_sub(b.0))
            .sum();
        self.snd_nxt.wrapping_sub(high) + again.saturating_sub(reported)
    }

    /// The next piece lost, as the peer's blocks show: (start, length).
    fn next_hole(&self) -> Option<(u32, usize)> {
        let mut at = self.rtx_next;
        for &(s, e) in &self.sacked {
            if lt(at, s) {
                return Some((at, (s.wrapping_sub(at) as usize).min(self.mss as usize)));
            }
            if lt(at, e) {
                at = e;
            }
        }
        None
    }

    /// Sends again up to `n` bytes from `seq`.
    fn resend(&mut self, seq: u32, n: usize) {
        let off = seq.wrapping_sub(self.snd_una) as usize;
        let end = (off + n).min(self.sndbuf.len());
        if off < end {
            let data = piece(&self.sndbuf, off, end - off);
            self.emit(seq, ACK, &data);
        }
        self.rtx_next = seq.wrapping_add(n as u32);
        self.timing = None; // which copy an answer is for, nobody knows
    }

    /// Three duplicates, or as much reported beyond a hole: repair it now.
    fn fast_retransmit(&mut self) {
        let mss = self.mss as u32;
        self.ssthresh = (self.in_flight() / 2).max(2 * mss);
        self.cwnd = self.ssthresh + if self.sack { 0 } else { 3 * mss };
        self.recovering = true;
        self.recover = self.snd_max;
        let first = match self.sacked.first() {
            Some(b) => b.0.wrapping_sub(self.snd_una).min(mss),
            None => mss,
        };
        self.resend(self.snd_una, first as usize);
    }

    /// `n` more bytes were acknowledged, `flight` having been on the way.
    fn grow(&mut self, n: u32, flight: u32) {
        let mss = self.mss as u32;
        if flight + mss < self.cwnd / 2 {
            return; // the application, not the network, is the limit
        }
        if self.cwnd < self.ssthresh {
            self.cwnd += n.min(2 * mss);
        } else {
            self.acked += n;
            if self.acked >= self.cwnd {
                self.acked -= self.cwnd;
                self.cwnd += mss;
            }
        }
        self.cwnd = self.cwnd.min(CWND_MAX);
    }

    /// A round trip took `ms`.
    fn measured(&mut self, ms: u64) {
        let (srtt, var) = match self.rtt {
            None => (ms, ms / 2),
            Some((s, v)) => ((7 * s + ms) / 8, (3 * v + s.abs_diff(ms)) / 4),
        };
        self.rtt = Some((srtt, var));
    }

    fn reset_rto(&mut self) {
        self.rto = match self.rtt {
            None => RTO_INITIAL,
            Some((srtt, var)) => (srtt + (4 * var).max(10)).clamp(RTO_MIN, RTO_MAX),
        };
    }

    /// Adds the peer's blocks to what it has; whether they said anything
    /// new.
    fn note_sacks(&mut self, blocks: &[(u32, u32)]) -> bool {
        let mut new = false;
        for &(s, e) in blocks {
            if !lt(s, e) || !lt(self.snd_una, s) || lt(self.snd_max, e) {
                continue;
            }
            if self.sacked.iter().any(|b| le(b.0, s) && le(e, b.1)) {
                continue;
            }
            new = true;
            let (mut s, mut e) = (s, e);
            self.sacked.retain(|b| {
                let apart = lt(b.1, s) || lt(e, b.0);
                if !apart {
                    if lt(b.0, s) {
                        s = b.0;
                    }
                    if lt(e, b.1) {
                        e = b.1;
                    }
                }
                apart
            });
            let at = self.sacked.partition_point(|b| lt(b.0, s));
            self.sacked.insert(at, (s, e));
        }
        new
    }

    /// Keeps the parts of `data` that are new.
    fn keep_ooo(&mut self, seq: u32, data: &[u8]) {
        let end = seq.wrapping_add(data.len() as u32);
        let mut at = seq;
        let mut pieces = Vec::new();
        for (s, d) in &self.ooo {
            let e = s.wrapping_add(d.len() as u32);
            if le(e, at) {
                continue;
            }
            if le(end, *s) {
                break;
            }
            if lt(at, *s) {
                pieces.push((at, *s));
            }
            at = e;
            if le(end, at) {
                break;
            }
        }
        if lt(at, end) {
            pieces.push((at, end));
        }
        for (s, e) in pieces {
            if self.ooo.len() >= OOO_MAX {
                return;
            }
            let part = &data[s.wrapping_sub(seq) as usize..e.wrapping_sub(seq) as usize];
            let i = self.ooo.partition_point(|p| lt(p.0, s));
            self.ooo.insert(i, (s, part.to_vec()));
        }
        self.ooo_last = seq;
    }

    /// Moves what now follows on into the receive buffer.
    fn take_ooo(&mut self) {
        let ready = self
            .ooo
            .iter()
            .scan(self.rcv_nxt, |next, (s, d)| {
                let ok = le(*s, *next);
                let e = s.wrapping_add(d.len() as u32);
                if ok && lt(*next, e) {
                    *next = e;
                }
                ok.then_some(())
            })
            .count();
        for (s, d) in self.ooo.drain(..ready) {
            let have = self.rcv_nxt.wrapping_sub(s) as usize;
            if have < d.len() {
                self.rcvbuf.extend(&d[have..]);
                self.rcv_nxt = self.rcv_nxt.wrapping_add((d.len() - have) as u32);
            }
        }
    }

    /// Sends what the windows allow: what was lost, new data, then FIN
    /// when it is due.
    fn push(&mut self) {
        if !matches!(
            self.state,
            State::Established
                | State::CloseWait
                | State::FinWait1
                | State::LastAck
                | State::Closing
        ) {
            return;
        }
        loop {
            let pipe = self.pipe();
            let open = self.cwnd.saturating_sub(pipe) as usize;
            if self.recovering
                && self.sack
                && open >= self.mss as usize
                && let Some((seq, n)) = self.next_hole()
            {
                self.resend(seq, n);
                continue;
            }
            let sent = self.in_flight() as usize - (self.fin_sent as usize);
            let unsent = self.sndbuf.len().saturating_sub(sent);
            if unsent == 0 || self.fin_sent {
                break;
            }
            let room = (self.snd_wnd as usize).saturating_sub(sent);
            let want = unsent.min(self.mss as usize);
            let n = want.min(room).min(open);
            if n < want && pipe > 0 {
                break; // no small pieces: an answer is on its way
            }
            if n == 0 {
                // Zero window: the retransmission timer probes.
                self.arm();
                break;
            }
            let data = piece(&self.sndbuf, sent, n);
            let seq = self.snd_nxt;
            self.emit(seq, ACK | PSH, &data);
            self.advance(n as u32);
        }
        let sent = self.in_flight() as usize - (self.fin_sent as usize);
        if self.fin_wanted && !self.fin_sent && sent == self.sndbuf.len() {
            let seq = self.snd_nxt;
            self.emit(seq, FIN | ACK, &[]);
            self.advance(1);
            self.fin_sent = true;
            self.fin_ack = Some(self.snd_nxt);
            self.state = match self.state {
                State::CloseWait => State::LastAck,
                State::Established => State::FinWait1,
                s => s,
            };
        }
    }

    /// `n` more numbers went out.
    fn advance(&mut self, n: u32) {
        let first_time = self.snd_nxt == self.snd_max;
        self.snd_nxt = self.snd_nxt.wrapping_add(n);
        if lt(self.snd_max, self.snd_nxt) {
            self.snd_max = self.snd_nxt;
        }
        if first_time && self.timing.is_none() {
            self.timing = Some((self.snd_nxt, now_ms()));
        }
        self.arm();
    }

    /// The retransmission timer fired: go back to the oldest unacked byte.
    fn retransmit(&mut self) {
        self.retries += 1;
        #[cfg(feature = "ktest")]
        tests::TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        if self.retries > MAX_RETRIES || (self.state == State::SynSent && self.retries > 6) {
            self.error = Some(Errno::ETIMEDOUT);
            self.state = State::Closed;
            return;
        }
        self.rto = (self.rto * 2).min(RTO_MAX);
        self.rtx_at = None;
        self.timing = None;
        match self.state {
            State::SynSent => {
                let iss = self.iss;
                self.emit(iss, SYN, &[]);
                self.arm();
            }
            State::SynRcvd => {
                let iss = self.iss;
                self.emit(iss, SYN | ACK, &[]);
                self.arm();
            }
            _ => {
                if self.in_flight() == 0 && !self.sndbuf.is_empty() {
                    // Window probe: one byte past the closed window.
                    let b = [self.sndbuf[0]];
                    let seq = self.snd_una;
                    self.emit(seq, ACK, &b);
                    self.advance(1);
                    return;
                }
                if self.snd_wnd > 0 {
                    let mss = self.mss as u32;
                    if self.retries == 1 {
                        self.ssthresh = (self.in_flight() / 2).max(2 * mss);
                    }
                    self.cwnd = mss;
                }
                self.recovering = false;
                self.recover = self.snd_max;
                self.dup_acks = 0;
                self.sacked.clear();
                self.snd_nxt = self.snd_una;
                self.fin_sent = false;
                let wnd = self.snd_wnd.max(1);
                let saved = self.snd_wnd;
                self.snd_wnd = wnd;
                self.push();
                self.snd_wnd = saved;
            }
        }
    }
}

impl Conn {
    /// Our SYN arrived: the first round trip.
    fn acknowledged_syn(&mut self) {
        self.retries = 0;
        if let Some((_, at)) = self.timing.take() {
            self.measured(now_ms() - at);
        }
        self.reset_rto();
        self.recover = self.snd_una;
    }
}

fn send_reset(src: Endpoint, dst: Endpoint, seq: u32, ack: Option<u32>) {
    let mut c = Conn::new(src, dst, State::Closed);
    match ack {
        Some(a) => {
            c.rcv_nxt = a;
            c.emit(seq, RST | ACK, &[]);
        }
        None => c.emit(seq, RST, &[]),
    }
}

fn remove(t: &Conn) {
    CONNS
        .lock()
        .remove(&(t.local.0, t.local.1, t.remote.0, t.remote.1));
}

/// Packets to `to` may only be `mtu` long: smaller segments from now on.
/// What was lost to it is sent again so when the timer runs out.
pub fn narrow_path(to: Ip, mtu: usize) {
    let conns: Vec<Arc<Tcb>> = CONNS.lock().values().cloned().collect();
    for t in conns {
        let mut c = t.c.lock();
        if c.remote.0 == to {
            c.mss = c.mss.min(mtu as u16 - 60);
        }
    }
}

/// Whether a connection on (local, remote) exists (for port choice).
pub fn in_use(local: Endpoint, remote: Endpoint) -> bool {
    CONNS
        .lock()
        .contains_key(&(local.0, local.1, remote.0, remote.1))
}

// ---- Application side ------------------------------------------------------

/// Starts connecting `local` to `remote` (sends the SYN).
pub fn connect(local: Endpoint, remote: Endpoint) -> KResult<Arc<Tcb>> {
    let key = (local.0, local.1, remote.0, remote.1);
    let t = Tcb::new(Conn::new(local, remote, State::SynSent));
    {
        let mut conns = CONNS.lock();
        if conns.contains_key(&key) {
            return Err(Errno::EADDRINUSE);
        }
        conns.insert(key, t.clone());
    }
    let mut c = t.c.lock();
    let iss = c.iss;
    c.emit(iss, SYN, &[]);
    c.advance(1);
    drop(c);
    Ok(t)
}

pub fn listen(local: Endpoint, backlog: usize) -> Arc<Tcb> {
    let mut c = Conn::new(local, (0, 0), State::Listen);
    c.backlog_max = backlog.max(1);
    let t = Tcb::new(c);
    LISTENERS.lock().push(t.clone());
    t
}

pub fn set_backlog(t: &Tcb, backlog: usize) {
    t.c.lock().backlog_max = backlog.max(1);
}

/// The next connection a listener accepted.
pub fn accept(t: &Tcb, nonblock: bool) -> KResult<Arc<Tcb>> {
    loop {
        let first = t.c.lock().backlog.pop_front();
        if let Some(n) = first {
            changed(t);
            return Ok(n);
        }
        if t.c.lock().state != State::Listen {
            return Err(Errno::EINVAL);
        }
        if nonblock {
            return Err(Errno::EAGAIN);
        }
        t.wait.wait_interruptible(|| {
            let c = t.c.lock();
            !c.backlog.is_empty() || c.state != State::Listen
        })?;
    }
}

/// Waits until a connection attempt has an outcome.
pub fn wait_connected(t: &Tcb) -> KResult<()> {
    t.wait
        .wait_interruptible(|| t.c.lock().state != State::SynSent)?;
    let mut c = t.c.lock();
    if let Some(e) = c.error.take() {
        return Err(e);
    }
    if c.state == State::Closed {
        return Err(Errno::ECONNREFUSED);
    }
    Ok(())
}

pub fn send(t: &Tcb, data: &[u8], nonblock: bool) -> KResult<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    let mut done = 0;
    loop {
        {
            let mut c = t.c.lock();
            if let Some(e) = c.error.take() {
                return if done > 0 { Ok(done) } else { Err(e) };
            }
            match c.state {
                State::Established | State::CloseWait if !c.fin_wanted => {}
                State::SynSent | State::SynRcvd => {}
                _ => {
                    return if done > 0 {
                        Ok(done)
                    } else {
                        Err(Errno::EPIPE)
                    };
                }
            }
            let room = SNDBUF.saturating_sub(c.sndbuf.len());
            if room > 0 {
                let n = room.min(data.len() - done);
                c.sndbuf.extend(&data[done..done + n]);
                done += n;
                c.push();
                if done == data.len() {
                    return Ok(done);
                }
            }
        }
        if nonblock {
            return if done > 0 {
                Ok(done)
            } else {
                Err(Errno::EAGAIN)
            };
        }
        let r = t.wait.wait_interruptible(|| {
            let c = t.c.lock();
            c.sndbuf.len() < SNDBUF
                || c.error.is_some()
                || !matches!(
                    c.state,
                    State::Established | State::CloseWait | State::SynSent | State::SynRcvd
                )
        });
        if let Err(e) = r {
            return if done > 0 { Ok(done) } else { Err(e) };
        }
    }
}

/// Reads into `buf`. Ok(0) at end of stream.
pub fn recv(t: &Tcb, buf: &mut [u8], peek: bool, waitall: bool, nonblock: bool) -> KResult<usize> {
    let mut done = 0;
    loop {
        {
            let mut c = t.c.lock();
            let n = c.rcvbuf.len().min(buf.len() - done);
            if n > 0 {
                let (a, b) = c.rcvbuf.as_slices();
                let k = n.min(a.len());
                buf[done..done + k].copy_from_slice(&a[..k]);
                buf[done + k..done + n].copy_from_slice(&b[..n - k]);
                if !peek {
                    c.rcvbuf.drain(..n);
                    // Tell the peer when the window opened up again.
                    let w = c.window();
                    if w >= c.adv_wnd + 2 * c.mss as u32
                        || (c.adv_wnd < c.mss as u32 && w >= c.mss as u32)
                    {
                        c.send_ack();
                    }
                }
                done += n;
                if done == buf.len() || !waitall || peek {
                    return Ok(done);
                }
            }
            if c.peer_fin || c.rd_shut {
                return Ok(done);
            }
            if let Some(e) = c.error.take() {
                return if done > 0 { Ok(done) } else { Err(e) };
            }
            if matches!(c.state, State::Closed | State::Listen) {
                return Ok(done);
            }
            if c.state == State::SynSent && nonblock {
                return Err(Errno::EAGAIN);
            }
        }
        if nonblock {
            return if done > 0 {
                Ok(done)
            } else {
                Err(Errno::EAGAIN)
            };
        }
        let r = t.wait.wait_keys(DATA, || t.c.lock().readable());
        if let Err(e) = r {
            return if done > 0 { Ok(done) } else { Err(e) };
        }
    }
}

/// SHUT_WR: FIN after the data.
pub fn shutdown_write(t: &Tcb) {
    let mut c = t.c.lock();
    match c.state {
        State::SynSent => {
            c.state = State::Closed;
            remove(&c);
        }
        State::Established | State::CloseWait | State::SynRcvd => {
            c.fin_wanted = true;
            c.push();
        }
        _ => {}
    }
    drop(c);
    changed(t);
}

pub fn shutdown_read(t: &Tcb) {
    let mut c = t.c.lock();
    c.rd_shut = true;
    c.rcvbuf.clear();
    c.ooo.clear();
    drop(c);
    changed(t);
}

/// The application closed its last descriptor.
pub fn close(t: &Arc<Tcb>) {
    let mut c = t.c.lock();
    c.orphan = true;
    match c.state {
        State::Listen => {
            c.state = State::Closed;
            let pending: Vec<Arc<Tcb>> = c.backlog.drain(..).collect();
            drop(c);
            LISTENERS.lock().retain(|l| !Arc::ptr_eq(l, t));
            for p in pending {
                abort(&p);
            }
            changed(t);
            return;
        }
        State::SynSent | State::Closed => {
            c.state = State::Closed;
            remove(&c);
        }
        _ if !c.rcvbuf.is_empty() => {
            // Unread data: reset, as Linux does.
            drop(c);
            abort(t);
            return;
        }
        State::Established | State::CloseWait | State::SynRcvd => {
            c.fin_wanted = true;
            c.push();
        }
        _ => {}
    }
    drop(c);
    changed(t);
}

/// Resets the connection.
pub fn abort(t: &Tcb) {
    let mut c = t.c.lock();
    if !matches!(
        c.state,
        State::Closed | State::Listen | State::SynSent | State::TimeWait
    ) {
        let seq = c.snd_nxt;
        c.emit(seq, RST | ACK, &[]);
    }
    c.state = State::Closed;
    c.orphan = true;
    remove(&c);
    drop(c);
    changed(t);
}

pub fn poll(t: &Tcb) -> u16 {
    use crate::fs::poll::*;
    const POLLRDHUP: u16 = 0x2000;
    let c = t.c.lock();
    let mut r = 0;
    match c.state {
        State::Listen => {
            if !c.backlog.is_empty() {
                r |= POLLIN;
            }
        }
        State::SynSent | State::SynRcvd => {}
        _ => {
            if !c.rcvbuf.is_empty() || c.peer_fin || c.rd_shut {
                r |= POLLIN;
            }
            if c.peer_fin {
                r |= POLLRDHUP;
            }
            let writable =
                matches!(c.state, State::Established | State::CloseWait) && !c.fin_wanted;
            if writable && c.sndbuf.len() < SNDBUF {
                r |= POLLOUT;
            }
            if c.state == State::Closed || (c.peer_fin && c.fin_wanted) {
                r |= POLLHUP;
                if c.state == State::Closed {
                    r |= POLLIN | POLLOUT;
                }
            }
        }
    }
    if c.error.is_some() {
        r |= POLLERR;
    }
    r
}

pub fn info(t: &Tcb) -> (State, usize, usize) {
    let c = t.c.lock();
    (c.state, c.rcvbuf.len(), c.sndbuf.len())
}

// ---- Network side ------------------------------------------------------------

struct Seg<'a> {
    seq: u32,
    ack: u32,
    flags: u8,
    wnd: u32,
    mss: Option<u16>,
    scale: Option<u8>,
    sack_ok: bool,
    sacks: Vec<(u32, u32)>,
    data: &'a [u8],
}

fn parse(body: &[u8]) -> Option<(u16, u16, Seg<'_>)> {
    if body.len() < 20 {
        return None;
    }
    let off = (body[12] >> 4) as usize * 4;
    if off < 20 || off > body.len() {
        return None;
    }
    let mut mss = None;
    let mut scale = None;
    let mut sack_ok = false;
    let mut sacks = Vec::new();
    let mut i = 20;
    while i < off {
        match body[i] {
            0 => break,
            1 => i += 1,
            k => {
                let l = *body.get(i + 1)? as usize;
                if l < 2 || i + l > off {
                    break;
                }
                let v = &body[i + 2..i + l];
                match (k, v.len()) {
                    (2, 2) => mss = Some(u16::from_be_bytes([v[0], v[1]])),
                    (3, 1) => scale = Some(v[0]),
                    (4, 0) => sack_ok = true,
                    (5, _) => sacks.extend(v.as_chunks::<8>().0.iter().map(|b| {
                        let n = |i| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                        (n(0), n(4))
                    })),
                    _ => {}
                }
                i += l;
            }
        }
    }
    Some((
        u16::from_be_bytes([body[0], body[1]]),
        u16::from_be_bytes([body[2], body[3]]),
        Seg {
            seq: u32::from_be_bytes(body[4..8].try_into().unwrap()),
            ack: u32::from_be_bytes(body[8..12].try_into().unwrap()),
            flags: body[13],
            wnd: u16::from_be_bytes([body[14], body[15]]) as u32,
            mss,
            scale,
            sack_ok,
            sacks,
            data: &body[off..],
        },
    ))
}

/// A TCP segment for this machine.
pub fn input(src: Ip, dst: Ip, body: &[u8]) {
    if ip::checksum(body, ip::pseudo(src, dst, PROTO_TCP, body.len())) != 0 {
        return;
    }
    let Some((sport, dport, seg)) = parse(body) else {
        return;
    };
    let conn = CONNS.lock().get(&(dst, dport, src, sport)).cloned();
    if let Some(t) = conn {
        arrives(&t, &seg);
        return;
    }
    let listener = LISTENERS
        .lock()
        .iter()
        .find(|l| {
            let c = l.c.lock();
            c.local.1 == dport && ip6::covers(c.local.0, dst)
        })
        .cloned();
    if let Some(l) = listener
        && seg.flags & (SYN | ACK | RST) == SYN
    {
        let lc = l.c.lock();
        let queued = lc.backlog.len();
        if queued >= lc.backlog_max {
            return;
        }
        let mut c = Conn::new((dst, dport), (src, sport), State::SynRcvd);
        c.agree(&seg);
        c.parent = Arc::downgrade(&l);
        let iss = c.iss;
        c.emit(iss, SYN | ACK, &[]);
        c.advance(1);
        drop(lc);
        let t = Tcb::new(c);
        CONNS.lock().insert((dst, dport, src, sport), t);
        return;
    }
    if seg.flags & RST != 0 {
        return;
    }
    // Nobody here: reset.
    if seg.flags & ACK != 0 {
        send_reset((dst, dport), (src, sport), seg.ack, None);
    } else {
        let len =
            seg.data.len() as u32 + (seg.flags & SYN != 0) as u32 + (seg.flags & FIN != 0) as u32;
        send_reset(
            (dst, dport),
            (src, sport),
            0,
            Some(seg.seq.wrapping_add(len)),
        );
    }
}

fn arrives(t: &Arc<Tcb>, seg: &Seg) {
    let mut c = t.c.lock();
    let mut notify = false;
    let mut established_child = false;
    if c.state == State::SynSent {
        if seg.flags & ACK != 0 && seg.ack != c.iss.wrapping_add(1) {
            if seg.flags & RST == 0 {
                let local = c.local;
                let remote = c.remote;
                drop(c);
                send_reset(local, remote, seg.ack, None);
            }
            return;
        }
        if seg.flags & RST != 0 {
            if seg.flags & ACK != 0 {
                c.error = Some(Errno::ECONNREFUSED);
                c.state = State::Closed;
                remove(&c);
                drop(c);
                changed(t);
            }
            return;
        }
        if seg.flags & SYN != 0 {
            c.agree(seg);
            if seg.flags & ACK != 0 {
                c.snd_una = seg.ack;
                c.state = State::Established;
                c.rtx_at = None;
                c.acknowledged_syn();
                c.send_ack();
                c.push();
            } else {
                c.state = State::SynRcvd;
                let iss = c.iss;
                c.emit(iss, SYN | ACK, &[]);
            }
            drop(c);
            changed(t);
        }
        return;
    }
    if c.state == State::Closed {
        return;
    }

    // Is the segment within the receive window?
    let mut data = seg.data;
    let mut seq = seg.seq;
    if lt(seq, c.rcv_nxt) {
        let old = c.rcv_nxt.wrapping_sub(seq) as usize;
        if old >= data.len() + (seg.flags & FIN != 0) as usize && seg.flags & RST == 0 {
            if !data.is_empty() || seg.flags & (FIN | SYN) != 0 {
                c.send_ack(); // a duplicate: re-acknowledge
            }
            if seg.flags & ACK == 0 {
                return;
            }
            data = &[];
            seq = c.rcv_nxt;
        } else {
            data = &data[old.min(data.len())..];
            seq = c.rcv_nxt;
        }
    }
    if seg.flags & RST != 0 {
        if seq == c.rcv_nxt || seg.seq == c.rcv_nxt {
            if !matches!(c.state, State::TimeWait | State::LastAck | State::Closing) && !c.orphan {
                c.error = Some(if c.state == State::SynRcvd {
                    Errno::ECONNREFUSED
                } else {
                    Errno::ECONNRESET
                });
            }
            c.state = State::Closed;
            remove(&c);
            drop(c);
            changed(t);
        }
        return;
    }
    if seg.flags & SYN != 0 || lt(c.rcv_nxt.wrapping_add(RCVBUF as u32), seq) {
        c.send_ack();
        return;
    }
    if seg.flags & ACK == 0 {
        return;
    }
    let wnd = seg.wnd << c.snd_shift;

    // Acknowledgements.
    if c.state == State::SynRcvd {
        if lt(c.snd_una, seg.ack) && le(seg.ack, c.snd_nxt) {
            c.snd_una = seg.ack;
            c.state = State::Established;
            c.rtx_at = None;
            c.acknowledged_syn();
            c.snd_wnd = wnd;
            established_child = true;
        } else {
            let (l, r) = (c.local, c.remote);
            drop(c);
            send_reset(l, r, seg.ack, None);
            return;
        }
    } else if lt(c.snd_una, seg.ack) && le(seg.ack, c.snd_max) {
        let acked = seg.ack.wrapping_sub(c.snd_una);
        let flight = c.in_flight();
        let fin_acked = c.fin_ack == Some(seg.ack);
        let bytes = acked as usize - fin_acked as usize;
        let n = bytes.min(c.sndbuf.len());
        c.sndbuf.drain(..n);
        c.snd_una = seg.ack;
        if lt(c.snd_nxt, seg.ack) {
            // What a timeout went back over had arrived after all.
            c.snd_nxt = seg.ack;
        }
        c.fin_sent |= fin_acked;
        c.retries = 0;
        if let Some((end, at)) = c.timing
            && le(end, seg.ack)
        {
            c.timing = None;
            c.measured(now_ms() - at);
        }
        c.reset_rto();
        c.sacked.retain(|b| lt(seg.ack, b.1));
        c.note_sacks(&seg.sacks);
        if lt(c.rtx_next, seg.ack) {
            c.rtx_next = seg.ack;
        }
        c.dup_acks = 0;
        if !c.recovering && lt(c.recover, seg.ack) {
            c.recover = seg.ack; // (never so far behind that it wraps)
        }
        if !c.recovering {
            c.grow(acked, flight);
        } else if le(c.recover, seg.ack) {
            c.recovering = false;
            c.cwnd = c.ssthresh;
        } else if c.sack {
            // `push` goes on with the holes. One the blocks do not show
            // (nothing beyond it arrived) is sent here.
            if c.sacked.is_empty() && c.rtx_next == seg.ack {
                let mss = c.mss as usize;
                c.resend(seg.ack, mss);
            }
        } else {
            let mss = c.mss as u32;
            c.cwnd = (c.cwnd.saturating_sub(acked) + mss).max(mss);
            c.resend(seg.ack, mss as usize);
        }
        c.rtx_at = None;
        if c.in_flight() > 0 {
            c.arm();
        }
        notify = true;
        if fin_acked {
            match c.state {
                State::FinWait1 => c.state = State::FinWait2,
                State::Closing => {
                    c.state = State::TimeWait;
                    c.time_wait_until = now_ms() + TIME_WAIT_MS;
                }
                State::LastAck => {
                    c.state = State::Closed;
                    remove(&c);
                    drop(c);
                    changed(t);
                    return;
                }
                _ => {}
            }
        }
    } else if lt(c.snd_max, seg.ack) {
        c.send_ack();
        return;
    } else if seg.ack == c.snd_una {
        let news = c.note_sacks(&seg.sacks);
        let plain = data.is_empty() && seg.flags & FIN == 0 && wnd == c.snd_wnd;
        if c.in_flight() > 0 && (news || (plain && !c.sack)) {
            c.dup_acks += 1;
            if c.recovering {
                if !c.sack {
                    c.cwnd += c.mss as u32; // one more has left the network
                }
            } else if c.dup_acks >= 3 && le(c.recover, c.snd_una) {
                c.fast_retransmit();
            }
        }
        if wnd == 0 {
            c.retries = 0; // closed, but there
        }
    }
    if le(c.snd_una, seg.ack) {
        if c.snd_wnd == 0 && wnd > 0 && seg.ack == c.snd_una && c.in_flight() > 0 {
            // Open again: what probed it was thrown away.
            c.snd_nxt = c.snd_una;
            c.fin_sent = false;
            c.rtx_at = None;
            c.reset_rto();
        }
        if wnd > c.snd_wnd {
            notify = true;
        }
        c.snd_wnd = wnd;
    }

    // Data.
    let mut need_ack = false;
    if !data.is_empty() {
        if matches!(
            c.state,
            State::Established | State::FinWait1 | State::FinWait2
        ) {
            // (Counted from `rcv_nxt`, as the window is.)
            let ahead = seq.wrapping_sub(c.rcv_nxt) as usize;
            let room = RCVBUF.saturating_sub(c.rcvbuf.len() + ahead);
            let take = if c.rd_shut {
                data.len()
            } else {
                data.len().min(room)
            };
            if ahead > 0 {
                if !c.rd_shut {
                    c.keep_ooo(seq, &data[..take]);
                }
            } else {
                if !c.rd_shut {
                    c.rcvbuf.extend(&data[..take]);
                }
                c.rcv_nxt = c.rcv_nxt.wrapping_add(take as u32);
                c.take_ooo();
            }
            if take < data.len() {
                // Did not fit: the rest (and any FIN) comes again.
                c.send_ack();
                drop(c);
                changed(t);
                return;
            }
            notify = true;
        }
        need_ack = true;
    }
    if seg.flags & FIN != 0 {
        c.fin_at = Some(seq.wrapping_add(data.len() as u32));
        need_ack = true;
    }
    if c.fin_at == Some(c.rcv_nxt)
        && matches!(
            c.state,
            State::Established | State::FinWait1 | State::FinWait2 | State::SynRcvd
        )
    {
        c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
        c.peer_fin = true;
        notify = true;
        need_ack = true;
        c.state = match c.state {
            State::Established | State::SynRcvd => State::CloseWait,
            State::FinWait1 if c.snd_una == c.snd_nxt => State::TimeWait,
            State::FinWait1 => State::Closing,
            State::FinWait2 => State::TimeWait,
            s => s,
        };
        if c.state == State::TimeWait {
            c.time_wait_until = now_ms() + TIME_WAIT_MS;
            c.rtx_at = None;
        }
    }
    if need_ack {
        c.send_ack();
    }
    c.push();
    let parent = c.parent.upgrade();
    drop(c);
    if established_child {
        match parent {
            Some(p) if p.c.lock().state == State::Listen => {
                p.c.lock().backlog.push_back(t.clone());
                changed(&p);
            }
            _ => abort(t),
        }
    }
    if notify || established_child {
        changed(t);
    }
}

/// Timers: retransmission, TIME_WAIT expiry, orphans' cleanup.
pub fn tick(now_ns: u64) {
    let now = now_ns / MS;
    let all: Vec<Arc<Tcb>> = CONNS.lock().values().cloned().collect();
    for t in all {
        let mut c = t.c.lock();
        let mut wake = false;
        // (In FIN_WAIT_2 the time is set only once nobody has the socket.)
        let waits = match c.state {
            State::TimeWait => true,
            State::FinWait2 => c.time_wait_until != 0,
            _ => false,
        };
        if waits && now >= c.time_wait_until {
            c.state = State::Closed;
            remove(&c);
            wake = true;
        } else if let Some(at) = c.rtx_at
            && now >= at
        {
            c.retransmit();
            if c.state == State::Closed {
                remove(&c);
                wake = true;
            }
        } else if c.orphan && c.state == State::FinWait2 && c.time_wait_until == 0 {
            // An orphan waiting for the peer's FIN gives up after a while.
            c.time_wait_until = now + 60_000;
        }
        drop(c);
        if wake {
            changed(&t);
        }
    }
}

/// `/proc/net/tcp`, or `tcp6`.
pub fn proc_tcp(v6: bool) -> alloc::string::String {
    use alloc::format;
    let mut s = alloc::string::String::from(if v6 {
        "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
    } else {
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
    });
    // Words of the address as they are in memory.
    let show = |a: Ip| -> alloc::string::String {
        let bytes = ip6::on_wire(a).to_be_bytes();
        let from = if v6 { 0 } else { 12 };
        bytes[from..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| format!("{:08X}", u32::from_le_bytes(*w)))
            .collect()
    };
    let st = |x: State| match x {
        State::Established => 1,
        State::SynSent => 2,
        State::SynRcvd => 3,
        State::FinWait1 => 4,
        State::FinWait2 => 5,
        State::TimeWait => 6,
        State::Closed => 7,
        State::CloseWait => 8,
        State::LastAck => 9,
        State::Listen => 10,
        State::Closing => 11,
    };
    let mut list: Vec<Arc<Tcb>> = LISTENERS.lock().clone();
    list.extend(CONNS.lock().values().cloned());
    list.retain(|t| as_v4(t.c.lock().local.0).is_none() == v6);
    // The sockets processes have open: lsof looks for whose a connection
    // is by the inode's number.
    let mut open: Vec<(Arc<Tcb>, u32, u64)> = Vec::new();
    for p in crate::proc::all() {
        let files = p.files.lock().list();
        open.extend(files.iter().filter_map(|(_, f)| {
            let s = super::socket::socket_of(&*f.inode).ok()?;
            let s = s.sock.as_any().downcast_ref::<super::inet::TcpSocket>()?;
            Some((s.tcb()?, f.inode.owner().0, f.inode.ino()))
        }));
    }
    let task = crate::task::current();
    let ns = task.user().map(|u| u.process.user_ns.lock().clone());
    let see = |uid: u32| {
        ns.as_ref()
            .map_or(uid, |ns| ns.view(crate::proc::ns::Ids::Uid, uid))
    };
    for (i, t) in list.iter().enumerate() {
        let c = t.c.lock();
        let of = open.iter().find(|(o, ..)| Arc::ptr_eq(o, t));
        let (uid, ino) = of.map_or((0, 0), |&(_, uid, ino)| (see(uid), ino));
        s.push_str(&format!(
            "{:4}: {}:{:04X} {}:{:04X} {:02X} {:08X}:{:08X} 00:00000000 00000000 {uid:5}        0 {ino}\n",
            i,
            show(c.local.0),
            c.local.1,
            show(c.remote.0),
            c.remote.1,
            st(c.state),
            c.sndbuf.len(),
            c.rcvbuf.len()
        ));
    }
    s
}

/// The listener on `port` (for bind conflicts).
pub fn listening_on(port: u16) -> bool {
    LISTENERS.lock().iter().any(|l| l.c.lock().local.1 == port)
}

#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;
    use crate::net::ip::tests::{DELAY, LOSE, calm};
    use core::sync::atomic::AtomicBool;

    pub static SACK: AtomicBool = AtomicBool::new(true);
    pub static TIMEOUTS: AtomicU64 = AtomicU64::new(0);

    const V4: Ip = ip6::v4(0x7f00_0001);
    const V6: Ip = ip6::LOOPBACK;
    const TOTAL: usize = 2 << 20;

    fn byte(i: usize) -> u8 {
        (i as u32).wrapping_mul(2_654_435_761).to_be_bytes()[0]
    }

    /// Sends TOTAL bytes over a connection to this machine and checks what
    /// arrives; returns how many timeouts it took.
    /// One side closes, much later the other: its FIN is still answered.
    pub fn half_close() {
        let l = listen((V4, 5030), 4);
        let a = connect((V4, 5031), (V4, 5030)).unwrap();
        wait_connected(&a).unwrap();
        let b = accept(&l, false).unwrap();
        close(&b);
        crate::time::sleep_ns(300 * MS);
        assert!(b.c.lock().state == State::FinWait2);
        close(&a);
        crate::time::sleep_ns(300 * MS);
        assert!(a.c.lock().state == State::Closed);
        assert!(b.c.lock().state == State::TimeWait);
        close(&l);
    }

    fn transfer(here: Ip, port: u16) -> u64 {
        let l = listen((here, port), 4);
        let sender = crate::task::spawn_named("tcp-sender", move || {
            let t = connect((here, port + 1), (here, port)).unwrap();
            wait_connected(&t).unwrap();
            let data: Vec<u8> = (0..TOTAL).map(byte).collect();
            assert_eq!(send(&t, &data, false), Ok(TOTAL));
            close(&t);
        });
        let before = TIMEOUTS.load(Ordering::Relaxed);
        let t = accept(&l, false).unwrap();
        let mut buf = alloc::vec![0u8; 100_000];
        let mut got = 0;
        loop {
            let n = recv(&t, &mut buf, false, false, false).unwrap();
            if n == 0 {
                break;
            }
            for (i, &b) in buf[..n].iter().enumerate() {
                assert_eq!(b, byte(got + i), "byte {} is wrong", got + i);
            }
            got += n;
        }
        assert_eq!(got, TOTAL);
        close(&t);
        close(&l);
        drop(sender);
        TIMEOUTS.load(Ordering::Relaxed) - before
    }

    /// A clean network needs no retransmission.
    pub fn clean() {
        // Pieces of a queue that goes round its end.
        let mut q: VecDeque<u8> = (0..16).collect();
        for _ in 0..11 {
            let b = q.pop_front().unwrap();
            q.push_back(b);
        }
        for at in 0..16 {
            for n in 0..=16 - at {
                let want: Vec<u8> = q.range(at..at + n).copied().collect();
                assert_eq!(piece(&q, at, n), want);
            }
        }
        assert_eq!(transfer(V4, 5000), 0);
        assert_eq!(transfer(V6, 5000), 0);
    }

    /// 3% lost, and as many out of order: everything arrives, nearly
    /// always without waiting for the timer (some 90 packets are lost).
    pub fn lossy() {
        LOSE.store(30, Ordering::Relaxed);
        DELAY.store(30, Ordering::Relaxed);
        let with = transfer(V4, 5010);
        SACK.store(false, Ordering::Relaxed);
        let without = transfer(V4, 5020);
        SACK.store(true, Ordering::Relaxed);
        calm();
        crate::console::print(format_args!(
            "(timeouts: {with} with SACK, {without} without) "
        ));
        assert!(with < 25 && without < 50, "{with} and {without} timeouts");
    }
}
