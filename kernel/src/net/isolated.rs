//! AF_INET in a network namespace of its own (`unshare(CLONE_NEWNET)`),
//! which has only a loopback interface, down, and no routes: a socket can
//! be bound (each namespace has its own ports) and can listen, but
//! nothing reaches it and every destination is unreachable, as on Linux.

use super::ip6::{self, Ip};
use super::socket::*;
use crate::abi::{Errno, KResult};
use crate::fs::File;
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

static NEXT_PORT: AtomicU16 = AtomicU16::new(32768);

pub struct IsolatedInet {
    v6: bool,
    ty: u32,
    local: SpinLock<Option<(Ip, u16)>>,
    listening: AtomicBool,
    wait: WaitQueue,
}

pub fn new(v6: bool, ty: u32, protocol: u32) -> KResult<Arc<dyn Socket>> {
    match (ty, protocol) {
        (SOCK_STREAM, 0 | 6) | (SOCK_DGRAM, 0 | 1 | 17) | (SOCK_RAW, 1) => {}
        (SOCK_STREAM | SOCK_DGRAM | SOCK_RAW, _) => return Err(Errno::EPROTONOSUPPORT),
        _ => return Err(Errno::ESOCKTNOSUPPORT),
    }
    Ok(Arc::new(IsolatedInet {
        v6,
        ty,
        local: SpinLock::new(None),
        listening: AtomicBool::new(false),
        wait: WaitQueue::new(),
    }))
}

impl IsolatedInet {
    fn any(&self) -> Ip {
        if self.v6 { ip6::ANY } else { ip6::ANY4 }
    }

    fn autobind(&self) {
        let mut l = self.local.lock();
        if l.is_none() {
            *l = Some((
                self.any(),
                NEXT_PORT.fetch_add(1, Ordering::Relaxed).max(32768),
            ));
        }
    }

    /// Nothing ever arrives: wait for a signal (or EAGAIN).
    fn never(&self, nonblock: bool) -> Errno {
        if nonblock {
            return Errno::EAGAIN;
        }
        match self.wait.wait_interruptible(|| false) {
            Err(e) => e,
            Ok(()) => Errno::EINTR,
        }
    }
}

impl Socket for IsolatedInet {
    fn kind(&self) -> (u16, u32) {
        (if self.v6 { AF_INET6 } else { AF_INET }, self.ty)
    }
    fn bind(&self, addr: &[u8]) -> KResult<()> {
        let (ip, port) = super::ip::parse_sockaddr(addr, self.v6)?;
        let mut l = self.local.lock();
        if l.is_some() {
            return Err(Errno::EINVAL);
        }
        let port = if port == 0 {
            NEXT_PORT.fetch_add(1, Ordering::Relaxed).max(32768)
        } else {
            port
        };
        *l = Some((ip, port));
        Ok(())
    }
    fn listen(&self, _backlog: u32) -> KResult<()> {
        if self.ty != SOCK_STREAM {
            return Err(Errno::EOPNOTSUPP);
        }
        self.autobind();
        self.listening.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn accept(&self, nonblock: bool) -> KResult<(Arc<dyn Socket>, Vec<u8>)> {
        if !self.listening.load(Ordering::Relaxed) {
            return Err(Errno::EINVAL);
        }
        Err(self.never(nonblock))
    }
    fn connect(&self, addr: &[u8], _nonblock: bool) -> KResult<()> {
        super::ip::parse_sockaddr(addr, self.v6)?;
        Err(Errno::ENETUNREACH)
    }
    fn send(
        &self,
        _data: &[u8],
        to: Option<&[u8]>,
        _flags: u32,
        _nonblock: bool,
        _rights: Vec<Arc<File>>,
    ) -> KResult<usize> {
        match to {
            Some(_) if self.ty != SOCK_STREAM => {
                self.autobind();
                Err(Errno::ENETUNREACH)
            }
            _ if self.ty == SOCK_STREAM => Err(Errno::EPIPE),
            _ => Err(Errno::EDESTADDRREQ),
        }
    }
    fn recv(&self, _buf: &mut [u8], _flags: u32, nonblock: bool) -> KResult<Received> {
        if self.ty == SOCK_STREAM && !self.listening.load(Ordering::Relaxed) {
            return Err(Errno::ENOTCONN);
        }
        Err(self.never(nonblock))
    }
    fn shutdown(&self, _how: u32) -> KResult<()> {
        Err(Errno::ENOTCONN)
    }
    fn local_addr(&self) -> KResult<Vec<u8>> {
        let (ip, port) = self.local.lock().unwrap_or((self.any(), 0));
        Ok(super::ip::sockaddr(self.v6, ip, port))
    }
    fn set_option(&self, _level: u32, _name: u32, _value: &[u8]) -> KResult<()> {
        Ok(())
    }
    fn get_option(&self, _level: u32, _name: u32) -> KResult<Vec<u8>> {
        Ok(alloc::vec![0u8; 4])
    }
    fn poll(&self) -> u16 {
        0
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}
