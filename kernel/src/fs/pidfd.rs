//! Process file descriptors: the object `pidfd_open` returns.
//!
//! A pidfd names a process, not a file: it can be polled for its exit
//! (`POLLIN` once it has exited) and is what `pidfd_send_signal` and
//! `waitid(P_PIDFD)` take. Linux's pidfds also survive the process; the
//! kernel keeps the `Arc<Process>` alive here just the same way.

use crate::abi::{Errno, KResult};
use crate::fs::{FileType, Inode, new_ino, poll};
use crate::proc::Process;
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

/// A pidfd's inode.
pub struct PidFd {
    ino: u64,
    process: Arc<Process>,
}

/// The pidfd inode for `process`.
pub fn new(process: Arc<Process>) -> Arc<dyn Inode> {
    Arc::new(PidFd {
        ino: new_ino(),
        process,
    })
}

/// The process a pidfd names, for the calls that take one.
pub fn target(inode: &Arc<dyn Inode>) -> Option<Arc<Process>> {
    inode
        .as_any()
        .and_then(|a| a.downcast_ref::<PidFd>())
        .map(|p| p.process.clone())
}

impl Inode for PidFd {
    fn file_type(&self) -> FileType {
        // Linux reports a regular file with mode 0600.
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o600
    }
    fn size(&self) -> u64 {
        0
    }
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> KResult<usize> {
        // pidfds cannot be read (Linux gives EINVAL for a read).
        Err(Errno::EINVAL)
    }
    fn write_at(&self, _off: u64, _data: &[u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn poll(&self) -> u16 {
        if self.process.exit_status().is_some() {
            poll::POLLIN
        } else {
            0
        }
    }
    fn poll_generation(&self) -> u64 {
        self.process.exit_generation.load(Ordering::Acquire)
    }
    fn anon_name(&self) -> Option<&'static str> {
        Some("pidfd")
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}
