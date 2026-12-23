//! Sockets: the interface every address family implements, and the file
//! a socket descriptor refers to.
//!
//! `socket(2)` makes an object implementing [`Socket`] (AF_UNIX in
//! `net/unix.rs`, AF_INET in `net/inet.rs`, AF_NETLINK in
//! `net/netlink.rs`) and wraps it in a [`SocketFile`] inode, so `read`,
//! `write`, `poll`, `epoll` and `close` work on it like on any file. The
//! socket system calls (`syscall/net.rs`) reach the object through
//! [`socket_of`].
//!
//! Addresses travel as the raw `struct sockaddr_*` bytes a program passed;
//! each family parses its own. Blocking is the socket's business: a call
//! with `nonblock` set returns EAGAIN instead of waiting, a blocking wait
//! is interruptible (ERESTARTSYS on a signal), and every change of
//! readiness calls [`crate::fs::poll_notify`] so `poll`/`epoll` waiters
//! re-check.

use crate::abi::{Errno, KResult};
use crate::fs::{File, FileType, Inode};
use crate::sync::SpinLock;
use crate::task::wait::with_limit;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// Address families (`sys/socket.h`).
pub const AF_UNIX: u16 = 1;
pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;
pub const AF_NETLINK: u16 = 16;

/// Socket types; SOCK_NONBLOCK and SOCK_CLOEXEC are flags or-ed in.
pub const SOCK_STREAM: u32 = 1;
pub const SOCK_DGRAM: u32 = 2;
pub const SOCK_RAW: u32 = 3;
pub const SOCK_SEQPACKET: u32 = 5;
pub const SOCK_NONBLOCK: u32 = 0o4000;
pub const SOCK_CLOEXEC: u32 = 0o2000000;

/// `send`/`recv` flags.
pub const MSG_OOB: u32 = 0x1;
pub const MSG_PEEK: u32 = 0x2;
pub const MSG_DONTWAIT: u32 = 0x40;
pub const MSG_TRUNC: u32 = 0x20;
pub const MSG_CTRUNC: u32 = 0x8;
pub const MSG_WAITALL: u32 = 0x100;
pub const MSG_NOSIGNAL: u32 = 0x4000;

/// Socket option levels.
pub const SOL_SOCKET: u32 = 1;
pub const IPPROTO_IP: u32 = 0;
pub const IPPROTO_TCP: u32 = 6;
pub const IPPROTO_UDP: u32 = 17;
pub const IPPROTO_IPV6: u32 = 41;

/// SOL_SOCKET option names (subset).
pub const SO_PASSCRED: u32 = 16;
pub const SO_PASSSEC: u32 = 31;
pub const SO_PEERGROUPS: u32 = 59;

/// What one `recv` delivered.
#[derive(Default)]
pub struct Received {
    /// Bytes copied into the caller's buffer.
    pub len: usize,
    /// The datagram's full length when it was longer than the buffer
    /// (MSG_TRUNC); otherwise equal to `len`.
    pub full_len: usize,
    /// The sender's address (datagram sockets), raw sockaddr bytes.
    pub from: Option<Vec<u8>>,
    /// Descriptors passed with SCM_RIGHTS (AF_UNIX).
    pub rights: Vec<Arc<File>>,
    /// Who sent it (SCM_CREDENTIALS).
    pub creds: Option<Who>,
}

/// A process and its ids, as the kernel numbers them.
#[derive(Clone, Copy, Default)]
pub struct Who {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}

impl Who {
    /// A `struct ucred`: pid, uid and gid in the caller's PID and user
    /// namespaces (0 and 65534 for what is not there).
    pub fn seen_by_caller(self) -> [u32; 3] {
        use crate::proc::ns::Ids;
        let task = crate::task::current();
        let Some(u) = task.user() else {
            return [self.pid, self.uid, self.gid];
        };
        let ns = u.process.user_ns.lock().clone();
        [
            u.process.pid_ns.nr(self.pid),
            ns.view(Ids::Uid, self.uid),
            ns.view(Ids::Gid, self.gid),
        ]
    }
}

/// SO_PEERGROUPS: `groups` in the caller's user namespace.
pub fn groups_seen_by_caller(groups: &[u32]) -> Vec<u8> {
    let task = crate::task::current();
    let ns = task.user().map(|u| u.process.user_ns.lock().clone());
    let see = |g: u32| {
        ns.as_ref()
            .map_or(g, |ns| ns.view(crate::proc::ns::Ids::Gid, g))
    };
    groups.iter().flat_map(|&g| see(g).to_le_bytes()).collect()
}

pub trait Socket: Send + Sync {
    /// (family, type) as `socket()` created it.
    fn kind(&self) -> (u16, u32);

    fn bind(&self, addr: &[u8]) -> KResult<()>;
    fn listen(&self, _backlog: u32) -> KResult<()> {
        Err(Errno::EOPNOTSUPP)
    }
    /// A new connection, and the peer's address.
    fn accept(&self, _nonblock: bool) -> KResult<(Arc<dyn Socket>, Vec<u8>)> {
        Err(Errno::EOPNOTSUPP)
    }
    /// EINPROGRESS for a non-blocking connect still under way.
    fn connect(&self, addr: &[u8], nonblock: bool) -> KResult<()>;
    /// Sends `data` (to `to` on datagram sockets). EPIPE when the other
    /// side is gone (the caller raises SIGPIPE unless MSG_NOSIGNAL).
    fn send(
        &self,
        data: &[u8],
        to: Option<&[u8]>,
        flags: u32,
        nonblock: bool,
        rights: Vec<Arc<File>>,
    ) -> KResult<usize>;
    fn recv(&self, buf: &mut [u8], flags: u32, nonblock: bool) -> KResult<Received>;
    /// SHUT_RD = 0, SHUT_WR = 1, SHUT_RDWR = 2.
    fn shutdown(&self, how: u32) -> KResult<()>;
    fn local_addr(&self) -> KResult<Vec<u8>>;
    fn peer_addr(&self) -> KResult<Vec<u8>> {
        Err(Errno::ENOTCONN)
    }
    fn set_option(&self, level: u32, name: u32, value: &[u8]) -> KResult<()>;
    fn get_option(&self, level: u32, name: u32) -> KResult<Vec<u8>>;
    /// POLLIN/POLLOUT/POLLHUP/POLLERR/POLLRDHUP as they hold now.
    fn poll(&self) -> u16;
    /// Bumped on every readiness change (for edge-triggered epoll).
    fn poll_generation(&self) -> u64 {
        0
    }
    /// See [`Inode::poll_keys`].
    fn poll_keys(&self) -> u64 {
        crate::fs::POLL_ANY
    }
    /// Called when the last descriptor closes (the socket file is dropped).
    fn close(&self) {}
    /// For `ioctl(FIONREAD)`: bytes ready to read.
    fn bytes_ready(&self) -> usize {
        0
    }
    fn as_any(&self) -> &dyn core::any::Any;
}

/// The inode behind a socket descriptor.
pub struct SocketFile {
    pub sock: Arc<dyn Socket>,
    ino: u64,
    owner: SpinLock<(u32, u32)>,
    /// SO_RCVTIMEO and SO_SNDTIMEO in ns, 0 for none.
    limits: [AtomicU64; 2],
}

impl SocketFile {
    pub fn inode(sock: Arc<dyn Socket>) -> Arc<dyn Inode> {
        Arc::new(SocketFile {
            sock,
            ino: crate::fs::new_ino(),
            owner: SpinLock::new(crate::fs::perm::fs_ids()),
            limits: [const { AtomicU64::new(0) }; 2],
        })
    }

    /// Which of the time limits an option names.
    fn limit(&self, level: u32, name: u32) -> Option<&AtomicU64> {
        match (level, name) {
            // The second names are those with 64-bit times everywhere.
            (SOL_SOCKET, 20 | 66) => Some(&self.limits[0]),
            (SOL_SOCKET, 21 | 67) => Some(&self.limits[1]),
            _ => None,
        }
    }

    pub fn set_option(&self, level: u32, name: u32, value: &[u8]) -> KResult<()> {
        let Some(limit) = self.limit(level, name) else {
            return self.sock.set_option(level, name, value);
        };
        let long = |i: usize| {
            let b = value.get(i..i + 8).ok_or(Errno::EINVAL)?;
            Ok(i64::from_le_bytes(b.try_into().unwrap()))
        };
        let (secs, micros) = (long(0)?, long(8)?);
        if !(0..1_000_000).contains(&micros) {
            return Err(Errno::EDOM);
        }
        let ns = (secs.max(0) as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(micros as u64 * 1000);
        // (A negative time passes at once.)
        limit.store(if secs < 0 { 1 } else { ns }, Ordering::Relaxed);
        Ok(())
    }

    pub fn get_option(&self, level: u32, name: u32) -> KResult<Vec<u8>> {
        let Some(limit) = self.limit(level, name) else {
            return self.sock.get_option(level, name);
        };
        let ns = limit.load(Ordering::Relaxed);
        let time = [ns / 1_000_000_000, ns % 1_000_000_000 / 1000];
        Ok(time.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    /// Runs what may wait for data (or a connection) within SO_RCVTIMEO.
    pub fn receiving<T>(&self, f: impl FnOnce(&dyn Socket) -> KResult<T>) -> KResult<T> {
        let limit = self.limits[0].load(Ordering::Relaxed);
        with_limit(limit, || f(&*self.sock))
    }

    /// Runs what may wait for room (or to connect) within SO_SNDTIMEO.
    pub fn sending<T>(&self, f: impl FnOnce(&dyn Socket) -> KResult<T>) -> KResult<T> {
        let limit = self.limits[1].load(Ordering::Relaxed);
        with_limit(limit, || f(&*self.sock))
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        self.sock.close();
    }
}

impl Inode for SocketFile {
    fn file_type(&self) -> FileType {
        FileType::Socket
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o777
    }
    fn owner(&self) -> (u32, u32) {
        *self.owner.lock()
    }
    fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
        *self.owner.lock() = (uid, gid);
        Ok(())
    }
    fn dev(&self) -> u64 {
        crate::fs::DEV_SOCKFS
    }
    fn seekable(&self) -> bool {
        false
    }
    fn read_stream(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        self.receiving(|s| s.recv(buf, 0, nonblock)).map(|r| r.len)
    }
    fn write_stream(&self, data: &[u8], nonblock: bool) -> KResult<usize> {
        self.sending(|s| s.send(data, None, 0, nonblock, Vec::new()))
    }
    fn poll(&self) -> u16 {
        self.sock.poll()
    }
    fn poll_generation(&self) -> u64 {
        self.sock.poll_generation()
    }
    fn poll_keys(&self) -> u64 {
        self.sock.poll_keys()
    }
    fn anon_name(&self) -> Option<&'static str> {
        Some("socket")
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &crate::mm::vm::AddressSpace) -> KResult<u64> {
        const FIONREAD: u32 = 0x541b;
        const FIONBIO: u32 = 0x5421;
        match req {
            FIONREAD => {
                mm.write(arg, &(self.sock.bytes_ready() as i32))?;
                Ok(0)
            }
            FIONBIO => Ok(0), // the descriptor's flag is set by fcntl's path
            0x8900..=0x89ff => crate::net::iface::ioctl(req, arg, mm),
            _ => Err(Errno::ENOTTY),
        }
    }
}

/// The socket behind a descriptor's inode (ENOTSOCK otherwise).
pub fn socket_of(inode: &dyn Inode) -> KResult<&SocketFile> {
    inode
        .as_any()
        .and_then(|a| a.downcast_ref::<SocketFile>())
        .ok_or(Errno::ENOTSOCK)
}

/// Reads a `u32` (an `int`) option value.
pub fn int_opt(value: &[u8]) -> KResult<u32> {
    value
        .get(..4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or(Errno::EINVAL)
}
