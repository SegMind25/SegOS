//! AF_INET and AF_INET6 sockets: the socket calls for TCP (stream) sockets, local port
//! allocation, and the socket options every AF_INET socket answers.

use super::ip::{self, parse_sockaddr, sockaddr};
use super::ip6::{self, Ip};
use super::socket::*;
use super::tcp::{self, State, Tcb};
use crate::abi::{Errno, KResult};
use crate::fs::File;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

pub const SO_REUSEADDR: u32 = 2;
pub const SO_TYPE: u32 = 3;
pub const SO_ERROR: u32 = 4;
pub const SO_BROADCAST: u32 = 6;
pub const SO_SNDBUF: u32 = 7;
pub const SO_RCVBUF: u32 = 8;
pub const SO_KEEPALIVE: u32 = 9;
pub const SO_LINGER: u32 = 13;
pub const SO_REUSEPORT: u32 = 15;
pub const SO_RCVTIMEO: u32 = 20;
pub const SO_SNDTIMEO: u32 = 21;
pub const SO_ACCEPTCONN: u32 = 30;
pub const SO_PROTOCOL: u32 = 38;
pub const SO_DOMAIN: u32 = 39;
const TCP_NODELAY: u32 = 1;
const TCP_MAXSEG: u32 = 2;
const TCP_INFO: u32 = 11;

/// Local ports in use, per protocol.
pub struct Ports {
    map: SpinLock<BTreeMap<(u8, u16), (usize, bool)>>,
    next: AtomicU16,
}

static PORTS: Ports = Ports {
    map: SpinLock::new(BTreeMap::new()),
    next: AtomicU16::new(32768),
};

pub fn ports() -> &'static Ports {
    &PORTS
}

impl Ports {
    pub const TCP: u8 = 6;
    pub const UDP: u8 = 17;

    /// Reserves `port` for the families in `of` (0: an ephemeral one, 32768
    /// to 60999 as Linux).
    pub fn bind(&self, proto: u8, port: u16, of: Families, reuse: bool) -> KResult<Port> {
        let mut m = self.map.lock();
        // IPv6's ports are kept with the protocol's top bit set.
        let keys = |p: u16| {
            [(1, proto), (2, proto | 0x80)]
                .into_iter()
                .filter(move |(bit, _)| of & bit != 0)
                .map(move |(_, k)| (k, p))
        };
        let port = if port != 0 {
            port
        } else {
            let mut tries = 0..28232;
            loop {
                tries.next().ok_or(Errno::EADDRINUSE)?;
                let p = self.next.fetch_add(1, Ordering::Relaxed);
                if !(32768..61000).contains(&p) {
                    self.next.store(32769, Ordering::Relaxed);
                } else if !keys(p).any(|k| m.contains_key(&k)) {
                    break p;
                }
            }
        };
        if keys(port).any(|k| m.get(&k).is_some_and(|(_, r)| !(reuse && *r))) {
            return Err(Errno::EADDRINUSE);
        }
        for k in keys(port) {
            m.entry(k).or_insert((0, reuse)).0 += 1;
        }
        Ok(Port { proto, port, of })
    }
}

/// A bit for IPv4 (1) and one for IPv6 (2).
type Families = u8;

/// A reserved local port, free again when dropped.
pub struct Port {
    proto: u8,
    pub port: u16,
    of: Families,
}

impl Drop for Port {
    fn drop(&mut self) {
        let mut m = PORTS.map.lock();
        for (bit, proto) in [(1, self.proto), (2, self.proto | 0x80)] {
            let key = (proto, self.port);
            if self.of & bit != 0
                && let Some((n, _)) = m.get_mut(&key)
            {
                *n -= 1;
                if *n == 0 {
                    m.remove(&key);
                }
            }
        }
    }
}

/// What a socket's family means for its addresses.
pub struct Family {
    pub v6: bool,
    /// IPV6_V6ONLY.
    only: AtomicBool,
}

const IPV6_V6ONLY: u32 = 26;

impl Family {
    pub fn new(v6: bool) -> Family {
        Family {
            v6,
            only: AtomicBool::new(false),
        }
    }

    pub fn number(&self) -> u16 {
        if self.v6 { AF_INET6 } else { AF_INET }
    }

    /// The address that stands for all of this machine's.
    pub fn any(&self) -> Ip {
        match (self.v6, self.only.load(Ordering::Relaxed)) {
            (false, _) => ip6::ANY4,
            (true, false) => ip6::ANY,
            (true, true) => ip6::ANY6,
        }
    }

    /// Whose ports a socket on `ip` takes.
    pub fn families(&self, ip: Ip) -> Families {
        match ip {
            ip6::ANY => 3,
            _ if ip6::as_v4(ip).is_some() => 1,
            _ => 2,
        }
    }

    /// An address to bind to.
    pub fn local(&self, addr: &[u8]) -> KResult<(Ip, u16)> {
        let (ip, port) = parse_sockaddr(addr, self.v6)?;
        if ip6::is_link_local(ip) && ip6::scope(ip) == 0 {
            return Err(Errno::EINVAL); // on which interface?
        }
        if ip == ip6::ANY {
            return Ok((self.any(), port));
        }
        let mapped = self.v6 && ip6::as_v4(ip).is_some();
        if mapped && self.only.load(Ordering::Relaxed) {
            return Err(Errno::EINVAL);
        }
        Ok((ip, port))
    }

    /// An address to send to; none in particular is this machine.
    pub fn remote(&self, addr: &[u8]) -> KResult<(Ip, u16)> {
        let (ip, port) = parse_sockaddr(addr, self.v6)?;
        if ip6::is_link_local(ip) && ip6::scope(ip) == 0 {
            return Err(Errno::EINVAL); // on which interface?
        }
        let mapped = self.v6 && ip6::as_v4(ip).is_some();
        if mapped && self.only.load(Ordering::Relaxed) {
            return Err(Errno::ENETUNREACH);
        }
        let ip = match ip {
            ip6::ANY => ip6::LOOPBACK,
            ip6::ANY4 => ip6::v4(super::iface::LOOPBACK_IP),
            ip => ip,
        };
        Ok((ip, port))
    }

    pub fn sockaddr(&self, (ip, port): (Ip, u16)) -> Vec<u8> {
        sockaddr(self.v6, ip, port)
    }

    /// Options at the level of IPv6; None if it is another.
    pub fn set_option(
        &self,
        level: u32,
        name: u32,
        value: &[u8],
        fresh: bool,
    ) -> Option<KResult<()>> {
        if !self.v6 || (level, name) != (IPPROTO_IPV6, IPV6_V6ONLY) {
            return None;
        }
        if !fresh {
            return Some(Err(Errno::EINVAL));
        }
        Some(int_opt(value).map(|v| self.only.store(v != 0, Ordering::Relaxed)))
    }

    pub fn get_option(&self, level: u32, name: u32) -> Option<Vec<u8>> {
        (self.v6 && (level, name) == (IPPROTO_IPV6, IPV6_V6ONLY))
            .then(|| int(self.only.load(Ordering::Relaxed) as u32))
    }
}

fn int(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

/// Options with the same answer on every AF_INET socket.
pub fn common_option(level: u32, name: u32, kind: (u16, u32)) -> KResult<Vec<u8>> {
    match (level, name) {
        (SOL_SOCKET, SO_TYPE) => Ok(int(kind.1)),
        (SOL_SOCKET, SO_DOMAIN) => Ok(int(kind.0 as u32)),
        (SOL_SOCKET, SO_PROTOCOL) => Ok(int(match kind.1 {
            SOCK_STREAM => 6,
            SOCK_DGRAM => 17,
            _ => 1,
        })),
        (SOL_SOCKET, SO_ERROR | SO_ACCEPTCONN | SO_KEEPALIVE | SO_REUSEADDR | SO_BROADCAST) => {
            Ok(int(0))
        }
        (SOL_SOCKET, SO_SNDBUF) => Ok(int(tcp::SNDBUF as u32)),
        (SOL_SOCKET, SO_RCVBUF) => Ok(int(tcp::RCVBUF as u32)),
        (SOL_SOCKET, SO_LINGER) => Ok(vec![0; 8]),
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => Ok(vec![0; 16]),
        (SOL_SOCKET, SO_PASSSEC | SO_PASSCRED) => Ok(int(0)),
        (SOL_SOCKET, SO_PEERGROUPS) => Ok(Vec::new()),
        (IPPROTO_IP, 1) => Ok(int(0)),       // IP_TOS
        (IPPROTO_IP, 2) => Ok(int(64)),      // IP_TTL
        (IPPROTO_IP, 10) => Ok(int(0)),      // IP_MTU_DISCOVER
        (IPPROTO_IP, 14) => Ok(int(1500)),   // IP_MTU
        (IPPROTO_IPV6, 16) => Ok(int(64)),   // IPV6_UNICAST_HOPS
        (IPPROTO_IPV6, 18) => Ok(int(1)),    // IPV6_MULTICAST_HOPS
        (IPPROTO_IPV6, 24) => Ok(int(1500)), // IPV6_MTU
        (IPPROTO_IPV6, 23 | 49 | 51 | 66 | 67) => Ok(int(0)),
        (IPPROTO_TCP, TCP_NODELAY) => Ok(int(0)),
        (IPPROTO_TCP, TCP_MAXSEG) => Ok(int(1460)),
        _ => Err(Errno::ENOPROTOOPT),
    }
}

enum TState {
    Fresh,
    Bound((Ip, u16)),
    Conn { t: Arc<Tcb>, reported: bool },
    Listen(Arc<Tcb>),
}

pub struct TcpSocket {
    family: Family,
    st: SpinLock<TState>,
    /// The local port this socket reserved (released on close).
    port: SpinLock<Option<Port>>,
    reuse: AtomicBool,
    opts: SpinLock<BTreeMap<(u32, u32), Vec<u8>>>,
}

impl TcpSocket {
    #[allow(clippy::new_ret_no_self)]
    pub fn new(v6: bool) -> Arc<dyn Socket> {
        Self::with(TState::Fresh, v6)
    }

    fn with(st: TState, v6: bool) -> Arc<dyn Socket> {
        Arc::new(TcpSocket {
            family: Family::new(v6),
            st: SpinLock::new(st),
            port: SpinLock::new(None),
            reuse: AtomicBool::new(false),
            opts: SpinLock::new(BTreeMap::new()),
        })
    }

    pub fn tcb(&self) -> Option<Arc<Tcb>> {
        match &*self.st.lock() {
            TState::Conn { t, .. } => Some(t.clone()),
            _ => None,
        }
    }

    /// Takes `port` (0: any) for a socket on `ip`.
    fn take_port(&self, ip: Ip, port: u16, reuse: bool) -> KResult<u16> {
        let of = self.family.families(ip);
        let p = ports().bind(Ports::TCP, port, of, reuse)?;
        let n = p.port;
        *self.port.lock() = Some(p);
        Ok(n)
    }

    fn release_port(&self) {
        *self.port.lock() = None;
    }
}

impl Socket for TcpSocket {
    fn kind(&self) -> (u16, u32) {
        (self.family.number(), SOCK_STREAM)
    }

    fn bind(&self, addr: &[u8]) -> KResult<()> {
        let (ip, port) = self.family.local(addr)?;
        if !ip6::is_any(ip) && !ip::is_local(ip) {
            return Err(Errno::EADDRNOTAVAIL);
        }
        let mut st = self.st.lock();
        if !matches!(*st, TState::Fresh) {
            return Err(Errno::EINVAL);
        }
        let port = self.take_port(ip, port, self.reuse.load(Ordering::Relaxed))?;
        *st = TState::Bound((ip, port));
        Ok(())
    }

    fn listen(&self, backlog: u32) -> KResult<()> {
        let mut st = self.st.lock();
        let local = match &*st {
            TState::Fresh => {
                let ip = self.family.any();
                (ip, self.take_port(ip, 0, false)?)
            }
            TState::Bound(l) => *l,
            TState::Listen(t) => {
                tcp::set_backlog(t, backlog as usize);
                return Ok(());
            }
            TState::Conn { .. } => return Err(Errno::EINVAL),
        };
        *st = TState::Listen(tcp::listen(local, backlog as usize));
        drop(st);
        crate::fs::poll_notify();
        Ok(())
    }

    fn accept(&self, nonblock: bool) -> KResult<(Arc<dyn Socket>, Vec<u8>)> {
        let l = match &*self.st.lock() {
            TState::Listen(t) => t.clone(),
            _ => return Err(Errno::EINVAL),
        };
        let t = tcp::accept(&l, nonblock)?;
        let remote = t.c.lock().remote;
        Ok((
            Self::with(TState::Conn { t, reported: true }, self.family.v6),
            self.family.sockaddr(remote),
        ))
    }

    fn connect(&self, addr: &[u8], nonblock: bool) -> KResult<()> {
        let existing = match &mut *self.st.lock() {
            TState::Conn { t, reported } => {
                let (state, _, _) = tcp::info(t);
                match state {
                    State::SynSent | State::SynRcvd if nonblock => return Err(Errno::EALREADY),
                    State::SynSent | State::SynRcvd => Some(t.clone()),
                    State::Closed => {
                        let e = t.c.lock().error.take();
                        return Err(e.unwrap_or(Errno::ECONNREFUSED));
                    }
                    _ if !*reported => {
                        *reported = true;
                        return Ok(());
                    }
                    _ => return Err(Errno::EISCONN),
                }
            }
            TState::Listen(_) => return Err(Errno::EINVAL),
            _ => None,
        };
        if let Some(t) = existing {
            return tcp::wait_connected(&t);
        }
        let (ip, port) = self.family.remote(addr)?;
        let src = ip::source(ip)?;
        let mut st = self.st.lock();
        let local = match &*st {
            TState::Bound((lip, lport)) => (if ip6::is_any(*lip) { src } else { *lip }, *lport),
            _ => {
                let mut p;
                loop {
                    p = self.take_port(src, 0, false)?;
                    if !tcp::in_use((src, p), (ip, port)) {
                        break;
                    }
                }
                (src, p)
            }
        };
        let t = tcp::connect(local, (ip, port))?;
        *st = TState::Conn {
            t: t.clone(),
            reported: !nonblock,
        };
        drop(st);
        // Who polls it already has another key to wait for.
        crate::fs::poll_notify();
        if nonblock {
            return Err(Errno::EINPROGRESS);
        }
        let r = tcp::wait_connected(&t);
        if r.is_err() {
            *self.st.lock() = TState::Fresh;
            self.release_port();
        }
        r
    }

    fn send(
        &self,
        data: &[u8],
        _to: Option<&[u8]>,
        flags: u32,
        nonblock: bool,
        _rights: Vec<Arc<File>>,
    ) -> KResult<usize> {
        let t = self.tcb().ok_or(Errno::EPIPE)?;
        tcp::send(&t, data, nonblock || flags & MSG_DONTWAIT != 0)
    }

    fn recv(&self, buf: &mut [u8], flags: u32, nonblock: bool) -> KResult<Received> {
        let t = self.tcb().ok_or(Errno::ENOTCONN)?;
        let n = tcp::recv(
            &t,
            buf,
            flags & MSG_PEEK != 0,
            flags & MSG_WAITALL != 0,
            nonblock || flags & MSG_DONTWAIT != 0,
        )?;
        Ok(Received {
            len: n,
            full_len: n,
            ..Default::default()
        })
    }

    fn shutdown(&self, how: u32) -> KResult<()> {
        let t = self.tcb().ok_or(Errno::ENOTCONN)?;
        if how == 0 || how == 2 {
            tcp::shutdown_read(&t);
        }
        if how == 1 || how == 2 {
            tcp::shutdown_write(&t);
        }
        Ok(())
    }

    fn local_addr(&self) -> KResult<Vec<u8>> {
        let local = match &*self.st.lock() {
            TState::Fresh => (self.family.any(), 0),
            TState::Bound(l) => *l,
            TState::Conn { t, .. } | TState::Listen(t) => t.c.lock().local,
        };
        Ok(self.family.sockaddr(local))
    }

    fn peer_addr(&self) -> KResult<Vec<u8>> {
        let t = self.tcb().ok_or(Errno::ENOTCONN)?;
        let c = t.c.lock();
        if matches!(c.state, State::SynSent | State::Closed) {
            return Err(Errno::ENOTCONN);
        }
        Ok(self.family.sockaddr(c.remote))
    }

    fn set_option(&self, level: u32, name: u32, value: &[u8]) -> KResult<()> {
        let fresh = matches!(*self.st.lock(), TState::Fresh);
        if let Some(r) = self.family.set_option(level, name, value, fresh) {
            return r;
        }
        if level == SOL_SOCKET && (name == SO_REUSEADDR || name == SO_REUSEPORT) {
            self.reuse.store(int_opt(value)? != 0, Ordering::Relaxed);
        }
        self.opts.lock().insert((level, name), value.to_vec());
        Ok(())
    }

    fn get_option(&self, level: u32, name: u32) -> KResult<Vec<u8>> {
        match (level, name) {
            (SOL_SOCKET, SO_ERROR) => {
                let e = self.tcb().and_then(|t| t.c.lock().error.take());
                return Ok(int(e.map_or(0, |e| e.0 as u32)));
            }
            (SOL_SOCKET, SO_ACCEPTCONN) => {
                return Ok(int(matches!(*self.st.lock(), TState::Listen(_)) as u32));
            }
            (IPPROTO_TCP, TCP_INFO) => {
                let mut info = vec![0u8; 104];
                if let Some(t) = self.tcb() {
                    info[0] = match tcp::info(&t).0 {
                        State::Established => 1,
                        State::SynSent => 2,
                        State::CloseWait => 8,
                        _ => 7,
                    };
                }
                return Ok(info);
            }
            _ => {}
        }
        if let Some(v) = self.family.get_option(level, name) {
            return Ok(v);
        }
        if let Some(v) = self.opts.lock().get(&(level, name)) {
            return Ok(v.clone());
        }
        common_option(level, name, self.kind())
    }

    fn poll(&self) -> u16 {
        use crate::fs::poll::*;
        match &*self.st.lock() {
            TState::Conn { t, .. } | TState::Listen(t) => tcp::poll(t),
            _ => POLLOUT | POLLHUP,
        }
    }

    fn poll_generation(&self) -> u64 {
        match &*self.st.lock() {
            TState::Conn { t, .. } | TState::Listen(t) => t.generation.load(Ordering::Acquire),
            _ => 0,
        }
    }

    fn poll_keys(&self) -> u64 {
        match &*self.st.lock() {
            TState::Conn { t, .. } | TState::Listen(t) => t.keys,
            _ => crate::fs::POLL_ANY,
        }
    }

    fn bytes_ready(&self) -> usize {
        self.tcb().map_or(0, |t| tcp::info(&t).1)
    }

    fn close(&self) {
        let st = core::mem::replace(&mut *self.st.lock(), TState::Fresh);
        match st {
            TState::Conn { t, .. } | TState::Listen(t) => tcp::close(&t),
            _ => {}
        }
        self.release_port();
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}
