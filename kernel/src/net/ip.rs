//! IPv4 and ICMP: packet input and output, echo replies, and raw ICMP
//! sockets (`ping`).
//!
//! A packet larger than the MTU goes out in fragments, and fragments that
//! arrive are put together again (for up to [`REASSEMBLY_NS`]). Packets
//! that fit say "don't fragment"; TCP keeps its segments that small.

use super::iface::{self, Iface};
use super::ip6::{self, Ip, as_v4, v4};
use super::socket::*;
use crate::abi::{Errno, KResult};
use crate::fs::File;
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

/// The Internet checksum of `data`, continuing from `sum`.
///
/// It is a sum of 16-bit words whose carries come back in at the bottom,
/// so eight bytes can be added at once, in whatever order this CPU has
/// them: only the result is put in the network's.
pub fn checksum(data: &[u8], sum: u32) -> u16 {
    let add = |a: u64, b: [u8; 8]| {
        let (s, carry) = a.overflowing_add(u64::from_ne_bytes(b));
        s + carry as u64
    };
    let (eights, rest) = data.as_chunks::<8>();
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    let all = add(eights.iter().fold(0, |a, &b| add(a, b)), last);
    let fold = |mut s: u64| {
        while s >> 16 != 0 {
            s = (s & 0xffff) + (s >> 16);
        }
        s as u16
    };
    !fold(u16::from_be(fold(all)) as u64 + sum as u64)
}

/// The TCP/UDP pseudo-header sum.
pub fn pseudo(src: Ip, dst: Ip, proto: u8, len: usize) -> u32 {
    let sum = |a: Ip| -> u32 {
        // (Of a mapped address only what IPv4 has of it.)
        let a = as_v4(a).map_or(ip6::on_wire(a), |a| a as u128);
        (0..8).map(|i| (a >> (16 * i)) as u32 & 0xffff).sum()
    };
    sum(src) + sum(dst) + proto as u32 + len as u32
}

pub fn is_local(a: Ip) -> bool {
    match as_v4(a) {
        Some(a) => iface::is_local(a),
        None => ip6::is_local(a),
    }
}

/// The address to send from to `dst`.
pub fn source(dst: Ip) -> KResult<Ip> {
    match as_v4(dst) {
        Some(d) => iface::route(d).map(|(_, _, src)| v4(src)),
        None => ip6::route(dst).map(|(_, _, src)| src),
    }
}

/// Sends `payload` from `src` to `dst` in packets of their family.
pub fn output(src: Ip, dst: Ip, proto: u8, payload: &[u8]) -> KResult<()> {
    match (as_v4(src), as_v4(dst)) {
        (Some(s), Some(d)) => output4(s, d, proto, payload),
        (None, None) => ip6::output(src, dst, proto, payload),
        _ => Err(Errno::ENETUNREACH),
    }
}

static ID: AtomicU16 = AtomicU16::new(1);

/// Wraps `payload` in an IPv4 header and sends it.
fn output4(src: u32, dst: u32, proto: u8, payload: &[u8]) -> KResult<()> {
    const DONT_FRAGMENT: u16 = 0x4000;
    if payload.len() > 65535 - 20 {
        return Err(Errno::EMSGSIZE);
    }
    let id = ID.fetch_add(1, Ordering::Relaxed);
    if payload.len() <= MTU - 20 || payload.len() <= mtu(v4(dst)) - 20 {
        return send_part(src, dst, proto, id, DONT_FRAGMENT, payload);
    }
    let piece = (MTU - 20) & !7;
    let mut off = 0;
    while off < payload.len() {
        let end = (off + piece).min(payload.len());
        let more = if end < payload.len() {
            MORE_FRAGMENTS
        } else {
            0
        };
        send_part(
            src,
            dst,
            proto,
            id,
            more | (off / 8) as u16,
            &payload[off..end],
        )?;
        off = end;
    }
    Ok(())
}

const MTU: usize = 1500;
/// Between programs of this machine no card limits a packet.
pub const LOCAL_MTU: usize = 65535;

/// The largest packet that goes to `dst` in one piece.
pub fn mtu(dst: Ip) -> usize {
    #[cfg(feature = "ktest")]
    if tests::disturbed() {
        return MTU;
    }
    match as_v4(dst) {
        _ if is_local(dst) => LOCAL_MTU,
        Some(_) => MTU,
        None => ip6::path_mtu(dst),
    }
}
const MORE_FRAGMENTS: u16 = 0x2000;

/// A packet of its own, for the caller to send.
pub fn packet(src: u32, dst: u32, proto: u8, payload: &[u8]) -> Vec<u8> {
    build(
        src,
        dst,
        proto,
        ID.fetch_add(1, Ordering::Relaxed),
        0,
        payload,
    )
}

fn build(src: u32, dst: u32, proto: u8, id: u16, frag: u16, payload: &[u8]) -> Vec<u8> {
    let len = 20 + payload.len();
    let mut p = Vec::with_capacity(len);
    p.extend_from_slice(&[0x45, 0]);
    p.extend_from_slice(&(len as u16).to_be_bytes());
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&frag.to_be_bytes());
    p.extend_from_slice(&[64, proto, 0, 0]);
    p.extend_from_slice(&src.to_be_bytes());
    p.extend_from_slice(&dst.to_be_bytes());
    let c = checksum(&p, 0);
    p[10..12].copy_from_slice(&c.to_be_bytes());
    p.extend_from_slice(payload);
    p
}

fn send_part(src: u32, dst: u32, proto: u8, id: u16, frag: u16, payload: &[u8]) -> KResult<()> {
    let p = build(src, dst, proto, id, frag, payload);
    #[cfg(feature = "ktest")]
    if tests::disturb(dst, &p) {
        return Ok(());
    }
    iface::send_ip(dst, p)
}

/// How long the rest of a packet may take.
pub const REASSEMBLY_NS: u64 = 30_000_000_000;
/// Bytes all incomplete packets may hold.
const REASSEMBLY_MAX: usize = 1 << 20;

/// A packet of which some fragments are here.
struct Partial {
    since: u64,
    /// Offset and bytes: in order, never overlapping.
    parts: BTreeMap<usize, Vec<u8>>,
    /// The length of the whole, once the last fragment came.
    total: Option<usize>,
    /// The first fragment's header (as a packet of its own).
    header: Vec<u8>,
}

type PacketId = (u32, u32, u8, u16);
static PARTIAL: SpinLock<BTreeMap<PacketId, Partial>> = SpinLock::new(BTreeMap::new());

/// Takes a fragment; returns the whole packet with the last missing one.
fn reassemble(p: &[u8], ihl: usize, frag: u16) -> Option<Vec<u8>> {
    let now = crate::time::monotonic_ns();
    let word = |i: usize| u32::from_be_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
    let key = (word(12), word(16), p[9], u16::from_be_bytes([p[4], p[5]]));
    let off = (frag & 0x1fff) as usize * 8;
    let data = &p[ihl..];
    let more = frag & MORE_FRAGMENTS != 0;
    let end = off + data.len();
    if data.is_empty() || (more && !data.len().is_multiple_of(8)) || end > 65535 - 20 {
        return None;
    }
    let mut all = PARTIAL.lock();
    all.retain(|_, q| now.saturating_sub(q.since) < REASSEMBLY_NS);
    let held: usize = all
        .values()
        .flat_map(|q| q.parts.values().map(|d| d.len()))
        .sum();
    if held + data.len() > REASSEMBLY_MAX {
        return None;
    }
    let q = all.entry(key).or_insert_with(|| Partial {
        since: now,
        parts: BTreeMap::new(),
        total: None,
        header: Vec::new(),
    });
    let last = q.parts.range(..end).next_back();
    if let Some((&o, d)) = last
        && o + d.len() > off
    {
        // A duplicate; or one that disagrees, and the packet is not to be
        // trusted (RFC 5722 has it dropped for IPv6, Linux for both).
        if o != off || d.len() != data.len() {
            all.remove(&key);
        }
        return None;
    }
    if !more {
        q.total = Some(end);
    }
    if off == 0 {
        q.header = p[..ihl].to_vec();
    }
    q.parts.insert(off, data.to_vec());
    let have: usize = q.parts.values().map(|d| d.len()).sum();
    if q.total != Some(have) {
        return None;
    }
    let q = all.remove(&key)?;
    let mut whole = q.header;
    let len = whole.len() + have;
    whole[2..4].copy_from_slice(&u16::try_from(len).ok()?.to_be_bytes());
    whole[6..8].fill(0);
    whole[10..12].fill(0);
    let c = checksum(&whole, 0);
    whole[10..12].copy_from_slice(&c.to_be_bytes());
    whole.extend(q.parts.into_values().flatten());
    Some(whole)
}

/// A received IPv4 packet (header included).
pub fn input(f: &Arc<Iface>, p: &[u8]) {
    if p.len() < 20 || p[0] >> 4 != 4 {
        return;
    }
    let ihl = (p[0] & 0xf) as usize * 4;
    let total = u16::from_be_bytes([p[2], p[3]]) as usize;
    if ihl < 20 || total < ihl || total > p.len() {
        return;
    }
    let p = &p[..total];
    let frag = u16::from_be_bytes([p[6], p[7]]);
    let src = u32::from_be_bytes(p[12..16].try_into().unwrap());
    let dst = u32::from_be_bytes(p[16..20].try_into().unwrap());
    let ours = iface::is_local(dst)
        || dst == u32::MAX
        || f.addr
            .lock()
            .is_none_or(|(ip, pr)| dst == ip | !iface::mask(pr));
    if !ours {
        return;
    }
    let whole;
    let mut p = p;
    let mut ihl = ihl;
    if frag & 0x3fff != 0 {
        let Some(w) = reassemble(p, ihl, frag) else {
            return;
        };
        whole = w;
        p = &whole;
        ihl = (p[0] & 0xf) as usize * 4;
    }
    let body = &p[ihl..];
    match p[9] {
        PROTO_ICMP => icmp_input(p, src, dst, body),
        PROTO_TCP => super::tcp::input(v4(src), v4(dst), body),
        PROTO_UDP => super::udp::input(f, v4(src), v4(dst), body),
        _ => {}
    }
}

fn icmp_input(packet: &[u8], src: u32, dst: u32, body: &[u8]) {
    if body.len() < 8 || checksum(body, 0) != 0 {
        return;
    }
    icmp_sockets(false, packet, v4(src), body);
    if body[0] == 8 && dst != u32::MAX {
        // Echo request: answer from the address it was sent to.
        let mut reply = body.to_vec();
        reply[0] = 0;
        reply[2..4].fill(0);
        let c = checksum(&reply, 0);
        reply[2..4].copy_from_slice(&c.to_be_bytes());
        let _ = output4(dst, src, PROTO_ICMP, &reply);
    }
}

/// Gives an ICMP or ICMPv6 message to the sockets that want it.
pub fn icmp_sockets(v6: bool, packet: &[u8], src: Ip, body: &[u8]) {
    for s in RAW.lock().iter().filter_map(|w| w.upgrade()) {
        if s.v6 == v6 {
            s.deliver(packet, src, body);
        }
    }
}

// ---- ICMP sockets: SOCK_RAW (on receive with the IPv4 header) and the
// unprivileged SOCK_DGRAM kind (echo identifier = the socket's "port"). --

static RAW: SpinLock<Vec<Weak<IcmpSocket>>> = SpinLock::new(Vec::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);
static NEXT_ID: AtomicU16 = AtomicU16::new(0x5e60);

pub struct IcmpSocket {
    v6: bool,
    raw: bool,
    ident: u16,
    inbox: SpinLock<VecDeque<(Ip, Vec<u8>)>>,
    peer: SpinLock<Option<Ip>>,
    wait: WaitQueue,
}

impl IcmpSocket {
    #[allow(clippy::new_ret_no_self)]
    pub fn new(v6: bool, raw: bool) -> Arc<dyn Socket> {
        let s = Arc::new(IcmpSocket {
            v6,
            raw,
            ident: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            inbox: SpinLock::new(VecDeque::new()),
            peer: SpinLock::new(None),
            wait: WaitQueue::new(),
        });
        let mut r = RAW.lock();
        r.retain(|w| w.strong_count() > 0);
        r.push(Arc::downgrade(&s));
        s
    }

    fn deliver(&self, packet: &[u8], src: Ip, body: &[u8]) {
        let msg = if self.raw {
            packet.to_vec()
        } else {
            // Echo replies with our identifier only.
            if body[0] != if self.v6 { 129 } else { 0 }
                || u16::from_be_bytes([body[4], body[5]]) != self.ident
            {
                return;
            }
            body.to_vec()
        };
        let mut q = self.inbox.lock();
        if q.len() < 128 {
            q.push_back((src, msg));
        }
        drop(q);
        GENERATION.fetch_add(1, Ordering::Relaxed);
        self.wait.wake_all();
        crate::fs::poll_notify();
    }
}

/// The address and port in a sockaddr of family `v6` or not.
pub fn parse_sockaddr(a: &[u8], v6: bool) -> KResult<(Ip, u16)> {
    if a.len() < if v6 { 24 } else { 8 } {
        return Err(Errno::EINVAL);
    }
    let fam = u16::from_le_bytes([a[0], a[1]]);
    if v6 {
        if fam != AF_INET6 {
            return Err(Errno::EAFNOSUPPORT);
        }
        let ip = Ip::from_be_bytes(a[8..24].try_into().unwrap());
        let scope = a
            .get(24..28)
            .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()));
        return Ok((ip6::with_scope(ip, scope), u16::from_be_bytes([a[2], a[3]])));
    }
    if fam != AF_INET && !(fam == 0) {
        return Err(Errno::EAFNOSUPPORT);
    }
    Ok((
        v4(u32::from_be_bytes(a[4..8].try_into().unwrap())),
        u16::from_be_bytes([a[2], a[3]]),
    ))
}

/// The sockaddr of an address for a socket of family `v6` or not.
pub fn sockaddr(v6: bool, ip: Ip, port: u16) -> Vec<u8> {
    if !v6 {
        return iface::sockaddr_in(as_v4(ip).unwrap_or(0), port);
    }
    let mut a = alloc::vec![0u8; 28];
    a[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
    a[2..4].copy_from_slice(&port.to_be_bytes());
    a[8..24].copy_from_slice(&ip6::on_wire(ip).to_be_bytes());
    // (Only of a link-local address.)
    if ip6::is_link_local(ip) {
        a[24..28].copy_from_slice(&ip6::scope(ip).to_le_bytes());
    }
    a
}

impl Socket for IcmpSocket {
    fn kind(&self) -> (u16, u32) {
        (
            if self.v6 { AF_INET6 } else { AF_INET },
            if self.raw { SOCK_RAW } else { SOCK_DGRAM },
        )
    }
    fn bind(&self, _addr: &[u8]) -> KResult<()> {
        Ok(())
    }
    fn connect(&self, addr: &[u8], _nonblock: bool) -> KResult<()> {
        *self.peer.lock() = Some(parse_sockaddr(addr, self.v6)?.0);
        Ok(())
    }
    fn send(
        &self,
        data: &[u8],
        to: Option<&[u8]>,
        _flags: u32,
        _nonblock: bool,
        _rights: Vec<Arc<File>>,
    ) -> KResult<usize> {
        let dst = match to {
            Some(a) => parse_sockaddr(a, self.v6)?.0,
            None => self.peer.lock().ok_or(Errno::EDESTADDRREQ)?,
        };
        if data.len() < 8 {
            return Err(Errno::EINVAL);
        }
        let mut msg = data.to_vec();
        if !self.raw {
            msg[4..6].copy_from_slice(&self.ident.to_be_bytes());
            msg[2..4].fill(0);
            let c = checksum(&msg, 0);
            msg[2..4].copy_from_slice(&c.to_be_bytes());
        }
        let src = source(dst)?;
        if self.v6 {
            // The kernel fills the checksum in, for raw sockets too.
            let msg = ip6::icmp(src, dst, msg);
            output(src, dst, ip6::PROTO_ICMPV6, &msg)?;
        } else {
            output(src, dst, PROTO_ICMP, &msg)?;
        }
        Ok(data.len())
    }
    fn recv(&self, buf: &mut [u8], flags: u32, nonblock: bool) -> KResult<Received> {
        loop {
            {
                let mut q = self.inbox.lock();
                if let Some((src, msg)) = if flags & MSG_PEEK != 0 {
                    q.front().cloned()
                } else {
                    q.pop_front()
                } {
                    let n = msg.len().min(buf.len());
                    buf[..n].copy_from_slice(&msg[..n]);
                    return Ok(Received {
                        len: n,
                        full_len: msg.len(),
                        from: Some(sockaddr(self.v6, src, 0)),
                        ..Default::default()
                    });
                }
            }
            if nonblock || flags & MSG_DONTWAIT != 0 {
                return Err(Errno::EAGAIN);
            }
            self.wait
                .wait_interruptible(|| !self.inbox.lock().is_empty())?;
        }
    }
    fn shutdown(&self, _how: u32) -> KResult<()> {
        Ok(())
    }
    fn local_addr(&self) -> KResult<Vec<u8>> {
        Ok(match (self.v6, self.raw) {
            (true, true) => sockaddr(true, 0, ip6::PROTO_ICMPV6 as u16),
            (v6, raw) => sockaddr(v6, 0, if raw { 1 } else { self.ident }),
        })
    }
    fn set_option(&self, _level: u32, _name: u32, _value: &[u8]) -> KResult<()> {
        Ok(())
    }
    fn get_option(&self, level: u32, name: u32) -> KResult<Vec<u8>> {
        super::inet::common_option(level, name, self.kind())
    }
    fn poll(&self) -> u16 {
        use crate::fs::poll::*;
        POLLOUT
            | if self.inbox.lock().is_empty() {
                0
            } else {
                POLLIN
            }
    }
    fn poll_generation(&self) -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }
    fn bytes_ready(&self) -> usize {
        self.inbox.lock().front().map_or(0, |(_, m)| m.len())
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

/// A bad network for the kernel tests.
#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;
    use core::sync::atomic::AtomicU32;

    /// Of every 1000 packets, how many are lost, and how many arrive
    /// after the one sent next.
    pub static LOSE: AtomicU32 = AtomicU32::new(0);
    pub static DELAY: AtomicU32 = AtomicU32::new(0);
    static RANDOM: AtomicU32 = AtomicU32::new(1);
    static HELD: SpinLock<Option<(u32, Vec<u8>)>> = SpinLock::new(None);

    /// Whether packets are being lost: then the small ones of a network.
    pub fn disturbed() -> bool {
        LOSE.load(Ordering::Relaxed) != 0
    }

    /// Eight bytes at a time or two: the same sum, at every length, and
    /// whatever it goes on from.
    pub fn sums() {
        let slow = |d: &[u8], mut sum: u32| {
            for c in d.chunks(2) {
                sum += u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32;
            }
            while sum >> 16 != 0 {
                sum = (sum & 0xffff) + (sum >> 16);
            }
            !(sum as u16)
        };
        let mut x = 1u32;
        let d: Vec<u8> = (0..1500)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        for n in (0..64).chain([1459, 1460, 1500]) {
            for from in [0, 1, 0xffff, 0x3_1234] {
                assert_eq!(checksum(&d[..n], from), slow(&d[..n], from), "{n} {from}");
            }
        }
        assert_eq!(checksum(&[0xff; 1500], 0xffff), slow(&[0xff; 1500], 0xffff));
        assert_eq!(checksum(&[], 0), 0xffff);
    }

    /// Whether the packet was taken care of (lost or held back).
    pub fn disturb(dst: u32, p: &[u8]) -> bool {
        let (lose, delay) = (LOSE.load(Ordering::Relaxed), DELAY.load(Ordering::Relaxed));
        if lose + delay == 0 {
            return false;
        }
        let next = |x: u32| x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        let r = RANDOM
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| Some(next(x)))
            .unwrap_or(0);
        let r = (r >> 8) % 1000;
        if r < lose {
            return true;
        }
        let held = HELD.lock().take();
        if r < lose + delay && held.is_none() {
            *HELD.lock() = Some((dst, p.to_vec()));
            return true;
        }
        if let Some((d, q)) = held {
            let _ = iface::send_ip(dst, p.to_vec());
            let _ = iface::send_ip(d, q);
            return true;
        }
        false
    }

    pub fn calm() {
        LOSE.store(0, Ordering::Relaxed);
        DELAY.store(0, Ordering::Relaxed);
        if let Some((d, q)) = HELD.lock().take() {
            let _ = iface::send_ip(d, q);
        }
    }

    /// Fragments: out of order, twice, disagreeing, incomplete.
    pub fn fragments() {
        let part = |id: u16, off: usize, more: bool, data: &[u8]| {
            let mut p = alloc::vec![0u8; 20];
            p[0] = 0x45;
            p[4..6].copy_from_slice(&id.to_be_bytes());
            p[9] = PROTO_UDP;
            p[12..16].copy_from_slice(&[10, 0, 0, 1]);
            p[16..20].copy_from_slice(&[10, 0, 0, 2]);
            p.extend_from_slice(data);
            let frag = (off / 8) as u16 | if more { MORE_FRAGMENTS } else { 0 };
            reassemble(&p, 20, frag)
        };
        assert!(part(1, 16, false, b"end").is_none());
        assert!(part(1, 8, true, b"BBBBBBBB").is_none());
        assert!(part(1, 8, true, b"BBBBBBBB").is_none());
        let whole = part(1, 0, true, b"AAAAAAAA").unwrap();
        assert_eq!(&whole[20..], b"AAAAAAAABBBBBBBBend");
        assert_eq!(u16::from_be_bytes([whole[2], whole[3]]), 39);
        assert_eq!(checksum(&whole[..20], 0), 0);
        // Overlapping: the packet is dropped, its rest goes nowhere.
        assert!(part(2, 0, true, b"AAAAAAAAAAAAAAAA").is_none());
        assert!(part(2, 8, true, b"BBBBBBBBBBBBBBBB").is_none());
        assert!(part(2, 24, false, b"end").is_none());
        // Not a multiple of eight, and past the largest packet.
        assert!(part(3, 0, true, b"AAAA").is_none());
        assert!(part(4, 65528, false, b"AAAAAAAA").is_none());
        PARTIAL.lock().clear();
    }
}
