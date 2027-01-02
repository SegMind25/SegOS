//! IPv6: packet input and output, ICMPv6, neighbour discovery (RFC 4861)
//! and addresses made from what routers announce (RFC 4862).
//!
//! Every address in the stack is an [`Ip`], 128 bits; IPv4's are the
//! mapped ones, `::ffff:a.b.c.d`, as AF_INET6 sockets see them on Linux. A
//! link-local address (`fe80::`) means something on one interface only:
//! inside the kernel its second 16 bits, always zero on the wire, hold the
//! interface's index (sockets show it as `sin6_scope_id`).
//!
//! An interface makes its link-local address from its MAC address and asks
//! for routers; announced prefixes give it further addresses the same way,
//! and the router and its DNS servers are taken over. Not done: checking
//! that nobody else has an address (MAC addresses differ), temporary
//! addresses, letting addresses run out, DHCPv6.

use super::iface::{self, Iface};
use super::ip::{self, PROTO_TCP, PROTO_UDP, checksum, pseudo};
use crate::abi::{Errno, KResult};
use crate::sync::SpinLock;
use crate::time::monotonic_ns;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// Any address, IPv4's in their mapped form.
pub type Ip = u128;

pub const PROTO_ICMPV6: u8 = 58;
const HOP_BY_HOP: u8 = 0;
const ROUTING: u8 = 43;
const FRAGMENT: u8 = 44;
const DESTINATION: u8 = 60;

/// `::`: a socket bound to it takes IPv4 as well.
pub const ANY: Ip = 0;
/// `::` of a socket with IPV6_V6ONLY. (On the wire the address is
/// reserved.)
pub const ANY6: Ip = u128::MAX;
/// 0.0.0.0.
pub const ANY4: Ip = v4(0);
pub const LOOPBACK: Ip = 1;
const ALL_NODES: Ip = 0xff02 << 112 | 1;
const ALL_ROUTERS: Ip = 0xff02 << 112 | 2;

const HEADER: usize = 40;
const MTU: usize = 1500;
/// What every link carries.
const MIN_MTU: usize = 1280;

pub const fn v4(a: u32) -> Ip {
    0xffff << 32 | a as u128
}

pub fn as_v4(a: Ip) -> Option<u32> {
    (a >> 32 == 0xffff).then_some(a as u32)
}

pub fn is_any(a: Ip) -> bool {
    a == ANY || a == ANY6 || a == ANY4
}

/// Whether a socket bound to `bound` takes what comes for `dst`.
pub fn covers(bound: Ip, dst: Ip) -> bool {
    match bound {
        ANY => true,
        ANY6 => as_v4(dst).is_none(),
        ANY4 => as_v4(dst).is_some(),
        _ => bound == dst,
    }
}

pub fn is_link_local(a: Ip) -> bool {
    a >> 118 == 0xfe80 >> 6
}

pub fn is_multicast(a: Ip) -> bool {
    a >> 120 == 0xff && a != ANY6
}

/// Multicast that stays on the link.
fn is_link_multicast(a: Ip) -> bool {
    is_multicast(a) && a >> 112 & 0xf <= 2
}

/// Whether the interface belongs to the address.
pub fn is_scoped(a: Ip) -> bool {
    is_link_local(a) || is_link_multicast(a)
}

/// The address with the interface it is on.
pub fn with_scope(a: Ip, index: u32) -> Ip {
    if is_scoped(a) {
        on_wire(a) | (index as u128 & 0xffff) << 96
    } else {
        a
    }
}

pub fn scope(a: Ip) -> u32 {
    if is_scoped(a) {
        (a >> 96) as u32 & 0xffff
    } else {
        0
    }
}

/// The address as others know it.
pub fn on_wire(a: Ip) -> Ip {
    if a == ANY6 {
        0
    } else if is_scoped(a) {
        a & !(0xffff << 96)
    } else {
        a
    }
}

pub fn mask(prefix: u8) -> Ip {
    match prefix {
        0 => 0,
        p => !0 << (128 - p.min(128) as u32),
    }
}

fn addr_at(p: &[u8], at: usize) -> Ip {
    u128::from_be_bytes(p[at..at + 16].try_into().unwrap())
}

/// An address of an interface.
#[derive(Clone, Copy, PartialEq)]
pub struct Addr {
    pub ip: Ip,
    pub prefix: u8,
}

/// The lower half of an address made from a MAC address (EUI-64).
fn from_mac(mac: [u8; 6]) -> u64 {
    let [a, b, c, d, e, f] = mac;
    u64::from_be_bytes([a ^ 2, b, c, 0xff, 0xfe, d, e, f])
}

/// Gives a new interface its first address and starts asking for routers.
pub fn start(f: &Arc<Iface>) {
    let addr = if f.is_loopback() {
        Addr {
            ip: LOOPBACK,
            prefix: 128,
        }
    } else {
        SOLICITING.lock().push((f.index, 0, 0));
        Addr {
            ip: with_scope(0xfe80 << 112 | from_mac(f.mac) as u128, f.index),
            prefix: 64,
        }
    };
    f.addrs6.lock().push(addr);
}

pub fn is_local(a: Ip) -> bool {
    iface::all()
        .iter()
        .any(|f| f.addrs6.lock().iter().any(|x| x.ip == a))
}

/// Where a packet to `dst` goes: (interface, next hop, source address).
pub fn route(dst: Ip) -> KResult<(Arc<Iface>, Ip, Ip)> {
    let list = iface::all();
    let up = |f: &&Arc<Iface>| f.up.load(Ordering::Relaxed);
    let lo = list
        .iter()
        .find(|f| f.is_loopback())
        .ok_or(Errno::ENETUNREACH)?;
    if dst == LOOPBACK || is_local(dst) {
        return Ok((lo.clone(), dst, dst));
    }
    let eths = || list.iter().filter(|f| !f.is_loopback()).filter(up);
    if is_scoped(dst) || is_multicast(dst) {
        let f = match scope(dst) {
            0 => eths().next(),
            i => list.iter().filter(up).find(|f| f.index == i),
        }
        .ok_or(Errno::ENETUNREACH)?;
        let src = source(f, dst).ok_or(Errno::EADDRNOTAVAIL)?;
        return Ok((f.clone(), with_scope(dst, f.index), src));
    }
    for f in eths() {
        let near =
            f.addrs6.lock().iter().any(|a| {
                a.prefix < 128 && !is_link_local(a.ip) && (a.ip ^ dst) & mask(a.prefix) == 0
            });
        if near {
            let src = source(f, dst).ok_or(Errno::EADDRNOTAVAIL)?;
            return Ok((f.clone(), dst, src));
        }
    }
    for f in eths() {
        if let Some(gw) = *f.gateway6.lock()
            && let Some(src) = source(f, dst)
        {
            return Ok((f.clone(), gw, src));
        }
    }
    Err(Errno::ENETUNREACH)
}

/// The address of `f` to use towards `dst`: link-local for the link, else
/// the one with the most in common.
fn source(f: &Iface, dst: Ip) -> Option<Ip> {
    let list = f.addrs6.lock();
    let near = is_scoped(dst);
    list.iter()
        .filter(|a| is_link_local(a.ip) == near)
        .max_by_key(|a| (a.ip ^ dst).leading_zeros())
        .or(list.first().filter(|_| near))
        .map(|a| a.ip)
}

// ---- Output ---------------------------------------------------------------

/// Paths narrower than the link, as routers told.
static PATHS: SpinLock<BTreeMap<Ip, usize>> = SpinLock::new(BTreeMap::new());

pub fn path_mtu(dst: Ip) -> usize {
    PATHS.lock().get(&dst).copied().unwrap_or(MTU)
}

fn header(src: Ip, dst: Ip, next: u8, hops: u8, len: usize) -> Vec<u8> {
    let mut p = Vec::with_capacity(HEADER + len);
    p.extend_from_slice(&[0x60, 0, 0, 0]);
    p.extend_from_slice(&(len as u16).to_be_bytes());
    p.extend_from_slice(&[next, hops]);
    p.extend_from_slice(&on_wire(src).to_be_bytes());
    p.extend_from_slice(&on_wire(dst).to_be_bytes());
    p
}

/// Wraps `payload` in an IPv6 header and sends it, in fragments if the
/// path asks for it.
pub fn output(src: Ip, dst: Ip, proto: u8, payload: &[u8]) -> KResult<()> {
    static ID: AtomicU32 = AtomicU32::new(1);
    if payload.len() > 65535 {
        return Err(Errno::EMSGSIZE);
    }
    let (f, next_hop, _) = route(dst)?;
    let hops = if is_multicast(dst) { 1 } else { 64 };
    let mtu = super::ip::mtu(dst);
    if HEADER + payload.len() <= mtu {
        let mut p = header(src, dst, proto, hops, payload.len());
        p.extend_from_slice(payload);
        return send(&f, next_hop, dst, p);
    }
    let id = ID.fetch_add(1, Ordering::Relaxed);
    let piece = (mtu - HEADER - 8) & !7;
    for (i, part) in payload.chunks(piece).enumerate() {
        let more = (i + 1) * piece < payload.len();
        let mut p = header(src, dst, FRAGMENT, hops, 8 + part.len());
        p.extend_from_slice(&[proto, 0]);
        p.extend_from_slice(&((i * piece) as u16 | more as u16).to_be_bytes());
        p.extend_from_slice(&id.to_be_bytes());
        p.extend_from_slice(part);
        send(&f, next_hop, dst, p)?;
    }
    Ok(())
}

fn send(f: &Arc<Iface>, next_hop: Ip, dst: Ip, p: Vec<u8>) -> KResult<()> {
    if f.is_loopback() {
        iface::loop_back(f, p);
        return Ok(());
    }
    if is_multicast(dst) {
        let [.., a, b, c, d] = dst.to_be_bytes();
        iface::eth_send(f, [0x33, 0x33, a, b, c, d], iface::ETH_IP6, &p);
        return Ok(());
    }
    let mut n = NEIGHBOURS.lock();
    if let Some(Neighbour::Known(mac)) = n.get(&next_hop) {
        let mac = *mac;
        drop(n);
        iface::eth_send(f, mac, iface::ETH_IP6, &p);
        return Ok(());
    }
    let entry = n.entry(next_hop).or_insert_with(|| Neighbour::Asked {
        index: f.index,
        queue: Vec::new(),
        next: 0,
        tries: 0,
    });
    let mut ask = false;
    if let Neighbour::Asked {
        queue, next, tries, ..
    } = entry
    {
        if queue.len() < 64 {
            queue.push(p);
        }
        if *tries == 0 {
            *tries = 1;
            *next = monotonic_ns() + 1_000_000_000;
            ask = true;
        }
    }
    drop(n);
    if ask {
        solicit(f, next_hop);
    }
    Ok(())
}

// ---- Neighbours and routers -------------------------------------------------

enum Neighbour {
    Known([u8; 6]),
    /// Packets wait for the answer.
    Asked {
        index: u32,
        queue: Vec<Vec<u8>>,
        next: u64,
        tries: u32,
    },
}

/// By address, link-local ones with their interface.
static NEIGHBOURS: SpinLock<BTreeMap<Ip, Neighbour>> = SpinLock::new(BTreeMap::new());

/// Interfaces still asking for a router: index, tries, when next.
static SOLICITING: SpinLock<Vec<(u32, u32, u64)>> = SpinLock::new(Vec::new());

const ROUTER_SOLICITATION: u8 = 133;
const ROUTER_ADVERTISEMENT: u8 = 134;
const NEIGHBOUR_SOLICITATION: u8 = 135;
const NEIGHBOUR_ADVERTISEMENT: u8 = 136;

/// An ICMPv6 message with its checksum.
pub fn icmp(src: Ip, dst: Ip, mut m: Vec<u8>) -> Vec<u8> {
    m[2..4].fill(0);
    let c = checksum(&m, pseudo(src, dst, PROTO_ICMPV6, m.len()));
    m[2..4].copy_from_slice(&c.to_be_bytes());
    m
}

/// Sends a discovery message; its hop limit of 255 shows that no router
/// passed it on.
fn discover(f: &Arc<Iface>, src: Ip, dst: Ip, m: Vec<u8>) {
    let m = icmp(src, dst, m);
    let mut p = header(src, dst, PROTO_ICMPV6, 255, m.len());
    p.extend_from_slice(&m);
    let _ = send(f, with_scope(dst, f.index), dst, p);
}

fn solicit(f: &Arc<Iface>, who: Ip) {
    let Some(src) = source(f, who) else { return };
    let mut m = alloc::vec![NEIGHBOUR_SOLICITATION, 0, 0, 0, 0, 0, 0, 0];
    m.extend_from_slice(&on_wire(who).to_be_bytes());
    m.extend_from_slice(&[1, 1]);
    m.extend_from_slice(&f.mac);
    // To the group everyone with these last 24 bits listens to.
    let group = 0xff02 << 112 | 0x1_ff00_0000 | who & 0xff_ffff;
    discover(f, src, group, m);
}

fn learn(who: Ip, mac: [u8; 6]) {
    let old = {
        let mut n = NEIGHBOURS.lock();
        if n.len() > 1024 {
            n.clear();
        }
        n.insert(who, Neighbour::Known(mac))
    };
    if let Some(Neighbour::Asked { index, queue, .. }) = old
        && let Some(f) = iface::by_index(index)
    {
        for p in queue {
            iface::eth_send(&f, mac, iface::ETH_IP6, &p);
        }
    }
}

/// Repeats what was not answered.
pub fn tick(now: u64) {
    let mut again = Vec::new();
    NEIGHBOURS.lock().retain(|who, n| {
        if let Neighbour::Asked {
            index, next, tries, ..
        } = n
            && now >= *next
        {
            *tries += 1;
            if *tries > 3 {
                return false;
            }
            *next = now + 1_000_000_000;
            again.push((*index, *who));
        }
        true
    });
    for (i, who) in again {
        if let Some(f) = iface::by_index(i) {
            solicit(&f, who);
        }
    }
    let mut ask = Vec::new();
    SOLICITING.lock().retain_mut(|(i, tries, next)| {
        if now >= *next {
            ask.push(*i);
            *tries += 1;
            *next = now + 4_000_000_000;
        }
        *tries < 3
    });
    for f in ask.into_iter().filter_map(iface::by_index) {
        let mut m = alloc::vec![ROUTER_SOLICITATION, 0, 0, 0, 0, 0, 0, 0, 1, 1];
        m.extend_from_slice(&f.mac);
        let dst = with_scope(ALL_ROUTERS, f.index);
        if let Some(src) = source(&f, dst) {
            discover(&f, src, dst, m);
        }
    }
}

/// The options of a discovery message: type and contents.
fn options(mut o: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let len = *o.get(1)? as usize * 8;
        if len == 0 || len > o.len() {
            return None;
        }
        let (this, rest) = o.split_at(len);
        o = rest;
        Some((this[0], &this[2..]))
    })
}

fn option_mac(o: &[u8], kind: u8) -> Option<[u8; 6]> {
    options(o)
        .find(|(k, _)| *k == kind)
        .and_then(|(_, v)| v.get(..6)?.try_into().ok())
}

fn discovery_input(f: &Arc<Iface>, src: Ip, dst: Ip, m: &[u8]) {
    match m[0] {
        NEIGHBOUR_SOLICITATION if m.len() >= 24 => {
            let target = with_scope(addr_at(m, 8), f.index);
            if !f.addrs6.lock().iter().any(|a| a.ip == target) {
                return;
            }
            let theirs = option_mac(&m[24..], 1);
            if let Some(mac) = theirs
                && src != ANY
            {
                learn(src, mac);
            }
            // Solicited (unless it asks for a free address), and to be
            // taken over.
            let known = src != ANY;
            let to = if known { src } else { ALL_NODES };
            let mut r = alloc::vec![NEIGHBOUR_ADVERTISEMENT, 0, 0, 0];
            r.extend_from_slice(&[if known { 0x60 } else { 0x20 }, 0, 0, 0]);
            r.extend_from_slice(&on_wire(target).to_be_bytes());
            r.extend_from_slice(&[2, 1]);
            r.extend_from_slice(&f.mac);
            discover(f, target, with_scope(to, f.index), r);
        }
        NEIGHBOUR_ADVERTISEMENT if m.len() >= 24 => {
            let target = with_scope(addr_at(m, 8), f.index);
            let asked = NEIGHBOURS.lock().contains_key(&target);
            if asked && let Some(mac) = option_mac(&m[24..], 2) {
                learn(target, mac);
            }
        }
        ROUTER_ADVERTISEMENT if m.len() >= 16 && is_link_local(src) => {
            router(f, src, m);
        }
        _ => {}
    }
    let _ = dst;
}

/// A router says what it has.
fn router(f: &Arc<Iface>, src: Ip, m: &[u8]) {
    SOLICITING.lock().retain(|(i, ..)| *i != f.index);
    if let Some(mac) = option_mac(&m[16..], 1) {
        learn(src, mac);
    }
    let lifetime = u16::from_be_bytes([m[6], m[7]]);
    {
        let mut gw = f.gateway6.lock();
        if lifetime > 0 {
            *gw = Some(src);
        } else if *gw == Some(src) {
            *gw = None;
        }
    }
    for (kind, v) in options(&m[16..]) {
        match kind {
            // A prefix to make an address from.
            3 if v.len() >= 30 && v[0] == 64 && v[1] & 0x40 != 0 => {
                let valid = u32::from_be_bytes(v[2..6].try_into().unwrap());
                let prefix = addr_at(v, 14) & mask(64);
                if is_link_local(prefix) || is_multicast(prefix) || valid == 0 {
                    continue;
                }
                let new = Addr {
                    ip: prefix | from_mac(f.mac) as u128,
                    prefix: 64,
                };
                let mut list = f.addrs6.lock();
                if !list.contains(&new) && list.len() < 16 {
                    list.push(new);
                    drop(list);
                    crate::info!("net: {} is {}/64", f.name, fmt(new.ip));
                }
            }
            // DNS servers (RFC 8106).
            25 if v.len() >= 22 => {
                let forever = v[2..6].iter().any(|&b| b != 0);
                let mut dns = f.dns6.lock();
                for s in v[6..].as_chunks::<16>().0.iter() {
                    let s = with_scope(addr_at(s, 0), f.index);
                    dns.retain(|d| *d != s);
                    if forever && dns.len() < 3 {
                        dns.push(s);
                    }
                }
            }
            _ => {}
        }
    }
}

// ---- Input ----------------------------------------------------------------

/// Fragments of a packet: offset and bytes, never overlapping.
struct Partial {
    since: u64,
    parts: BTreeMap<usize, Vec<u8>>,
    total: Option<usize>,
}

/// Source, destination, identification.
type PacketId = (Ip, Ip, u32);
static PARTIAL: SpinLock<BTreeMap<PacketId, Partial>> = SpinLock::new(BTreeMap::new());

/// `p` from its fragment header on; the whole payload with the last
/// missing piece.
fn reassemble(src: Ip, dst: Ip, p: &[u8]) -> Option<Vec<u8>> {
    let now = monotonic_ns();
    let field = u16::from_be_bytes([p[2], p[3]]);
    let (off, more) = ((field & !7) as usize, field & 1 != 0);
    let data = &p[8..];
    let end = off + data.len();
    if data.is_empty() || (more && !data.len().is_multiple_of(8)) || end > 65535 {
        return None;
    }
    let key = (src, dst, u32::from_be_bytes(p[4..8].try_into().unwrap()));
    let mut all = PARTIAL.lock();
    all.retain(|_, q| now.saturating_sub(q.since) < ip::REASSEMBLY_NS);
    let held: usize = all
        .values()
        .flat_map(|q| q.parts.values().map(|d| d.len()))
        .sum();
    if held + data.len() > 1 << 20 {
        return None;
    }
    let q = all.entry(key).or_insert_with(|| Partial {
        since: now,
        parts: BTreeMap::new(),
        total: None,
    });
    if let Some((&o, d)) = q.parts.range(..end).next_back()
        && o + d.len() > off
    {
        if o != off || d.len() != data.len() {
            all.remove(&key); // overlapping: RFC 5722
        }
        return None;
    }
    if !more {
        q.total = Some(end);
    }
    q.parts.insert(off, data.to_vec());
    let have: usize = q.parts.values().map(|d| d.len()).sum();
    if q.total != Some(have) {
        return None;
    }
    let q = all.remove(&key)?;
    Some(q.parts.into_values().flatten().collect())
}

/// A received IPv6 packet (header included).
pub fn input(f: &Arc<Iface>, p: &[u8]) {
    if p.len() < HEADER || p[0] >> 4 != 6 {
        return;
    }
    let len = u16::from_be_bytes([p[4], p[5]]) as usize;
    let Some(body) = p.get(HEADER..HEADER + len) else {
        return;
    };
    let (src, dst) = (addr_at(p, 8), addr_at(p, 24));
    // Neither the loopback address nor IPv4's come from outside.
    let inner = |a: Ip| a == LOOPBACK || as_v4(a).is_some();
    if is_multicast(src) || (!f.is_loopback() && (inner(src) || inner(dst))) {
        return;
    }
    // (On the loopback interface, the scope is found by whose it is.)
    let whose = |a: Ip| {
        iface::all()
            .iter()
            .map(|f| with_scope(a, f.index))
            .find(|&x| is_local(x))
            .unwrap_or(a)
    };
    let (src, dst) = if f.is_loopback() {
        (whose(src), whose(dst))
    } else {
        (with_scope(src, f.index), with_scope(dst, f.index))
    };
    if !is_multicast(dst) && !is_local(dst) {
        return;
    }
    payload(f, src, dst, p[7], p[6], body);
}

fn payload(f: &Arc<Iface>, src: Ip, dst: Ip, hops: u8, mut next: u8, mut body: &[u8]) {
    for _ in 0..8 {
        match next {
            PROTO_TCP => return super::tcp::input(src, dst, body),
            PROTO_UDP => return super::udp::input(f, src, dst, body),
            PROTO_ICMPV6 => return icmp_input(f, src, dst, hops, body),
            HOP_BY_HOP | ROUTING | DESTINATION if body.len() >= 8 => {
                let len = 8 + body[1] as usize * 8;
                // A routing header that wants us to pass it on: no.
                if len > body.len() || (next == ROUTING && body[3] != 0) {
                    return;
                }
                next = body[0];
                body = &body[len..];
            }
            FRAGMENT if body.len() >= 8 => {
                if let Some(whole) = reassemble(src, dst, body)
                    && body[0] != FRAGMENT
                {
                    payload(f, src, dst, hops, body[0], &whole);
                }
                return;
            }
            _ => return,
        }
    }
}

fn icmp_input(f: &Arc<Iface>, src: Ip, dst: Ip, hops: u8, m: &[u8]) {
    if m.len() < 8 || checksum(m, pseudo(src, dst, PROTO_ICMPV6, m.len())) != 0 {
        return;
    }
    ip::icmp_sockets(true, m, src, m);
    match m[0] {
        // Echo request.
        128 => {
            let mut r = m.to_vec();
            r[0] = 129;
            let from = if is_multicast(dst) {
                source(f, src)
            } else {
                Some(dst)
            };
            if let Some(from) = from {
                let _ = output(from, src, PROTO_ICMPV6, &icmp(from, src, r));
            }
        }
        // Packet too big: the path to where it was sent is narrower.
        2 if m.len() >= 8 + HEADER => {
            let mtu = u32::from_be_bytes(m[4..8].try_into().unwrap()) as usize;
            let to = addr_at(m, 8 + 24);
            let mtu = mtu.max(MIN_MTU);
            if mtu < path_mtu(to) && is_local(addr_at(m, 8 + 8)) {
                let mut paths = PATHS.lock();
                if paths.len() > 1024 {
                    paths.clear();
                }
                paths.insert(to, mtu);
                drop(paths);
                super::tcp::narrow_path(to, mtu);
            }
        }
        ROUTER_SOLICITATION..=NEIGHBOUR_ADVERTISEMENT if hops == 255 && m[1] == 0 => {
            discovery_input(f, src, dst, m);
        }
        _ => {}
    }
}

// ---- Text and sockets -------------------------------------------------------

/// The address as text (RFC 5952).
pub fn fmt(a: Ip) -> String {
    if let Some(a) = as_v4(a) {
        return iface::fmt_ip(a);
    }
    let a = on_wire(a);
    let g: [u16; 8] = core::array::from_fn(|i| (a >> (112 - 16 * i)) as u16);
    // The longest run of zeros, if there are two at least.
    let run = |i: usize| g[i..].iter().take_while(|&&x| x == 0).count();
    let (len, at) = (0..8).map(|i| (run(i), 8 - i)).max().unwrap_or((0, 0));
    let at = 8 - at;
    let text = |g: &[u16]| {
        let v: Vec<String> = g.iter().map(|x| format!("{x:x}")).collect();
        v.join(":")
    };
    if len < 2 {
        return text(&g);
    }
    format!("{}::{}", text(&g[..at]), text(&g[at + len..]))
}

/// `/proc/net/if_inet6`.
pub fn proc_if_inet6() -> String {
    let mut s = String::new();
    for f in iface::all() {
        for a in f.addrs6.lock().iter() {
            let scope = match a.ip {
                LOOPBACK => 0x10,
                x if is_link_local(x) => 0x20,
                x if x >> 118 == 0xfec0 >> 6 => 0x40,
                _ => 0,
            };
            s.push_str(&format!(
                "{:032x} {:02x} {:02x} {:02x} 80 {:>8}\n",
                on_wire(a.ip),
                f.index,
                a.prefix,
                scope,
                f.name
            ));
        }
    }
    s
}

#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;

    /// Addresses as text, scopes, and what a bound address takes.
    pub fn addresses() {
        assert_eq!(fmt(0), "::");
        assert_eq!(fmt(LOOPBACK), "::1");
        assert_eq!(fmt(0x2001_0db8 << 96 | 1 << 64 | 5), "2001:db8:0:1::5");
        assert_eq!(fmt(0x2001_0db8 << 96 | 1 << 48), "2001:db8:0:0:1::");
        assert_eq!(fmt(0x2001_0db8 << 96 | 1 << 48 | 1), "2001:db8::1:0:0:1");
        assert_eq!(fmt(0xfec0 << 112), "fec0::");
        assert_eq!(fmt(v4(0x0a00_020f)), "10.0.2.15");
        let ll = 0xfe80 << 112 | 7;
        let here = with_scope(ll, 3);
        assert_eq!((scope(here), on_wire(here)), (3, ll));
        assert_eq!(with_scope(LOOPBACK, 3), LOOPBACK);
        assert!(covers(ANY, v4(1)) && covers(ANY, 1));
        assert!(!covers(ANY6, v4(1)) && covers(ANY6, 1));
        assert!(covers(ANY4, v4(1)) && !covers(ANY4, 1));
        assert_eq!(
            from_mac([0x52, 0x54, 0, 0x12, 0x34, 0x56]),
            0x5054_00ff_fe12_3456
        );
    }

    /// Fragments out of order, and overlapping ones.
    pub fn fragments() {
        let part = |id: u8, off: u16, more: bool, data: &[u8]| {
            let mut p = alloc::vec![17, 0];
            p.extend_from_slice(&(off | more as u16).to_be_bytes());
            p.extend_from_slice(&[0, 0, 0, id]);
            p.extend_from_slice(data);
            reassemble(5, 6, &p)
        };
        assert!(part(1, 8, false, b"end").is_none());
        assert_eq!(part(1, 0, true, b"AAAAAAAA").unwrap(), b"AAAAAAAAend");
        assert!(part(2, 0, true, b"AAAAAAAAAAAAAAAA").is_none());
        assert!(part(2, 8, true, b"BBBBBBBBBBBBBBBB").is_none());
        assert!(part(2, 24, false, b"end").is_none());
        PARTIAL.lock().clear();
    }
}
