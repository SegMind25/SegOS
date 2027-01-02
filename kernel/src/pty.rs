//! Pseudo-terminals: `/dev/ptmx` and `/dev/pts/N`.
//!
//! Opening `/dev/ptmx` makes a new pair. The opener holds the master: what
//! it writes is the slave's typed input (through the slave's line
//! discipline), and it reads what programs on the slave write. The slave
//! appears as `/dev/pts/N` once the master unlocks it (`unlockpt`).
//! Closing the master hangs the slave up (SIGHUP to its session); reading
//! the master fails with EIO once every slave file is closed.

use crate::abi::{Errno, KResult};
use crate::fs::{FileType, Inode, new_ino};
use crate::mm::vm::AddressSpace;
use crate::sync::SpinLock;
use crate::tty::{PtyState, Tty};
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

const TIOCGPTN: u32 = 0x8004_5430;
const TIOCSPTLCK: u32 = 0x4004_5431;
const TIOCGPTLCK: u32 = 0x8004_5439;
const TIOCGPTPEER: u32 = 0x5441;
const FIONREAD: u32 = 0x541b;

/// Pty numbers in use.
static USED: SpinLock<Vec<u32>> = SpinLock::new(Vec::new());

fn pts_dir() -> Option<Arc<dyn Inode>> {
    crate::fs::dev_dir().lookup("pts").ok()
}

/// Opens `/dev/ptmx`: a new pair, whose master the caller gets.
pub fn open_master() -> Arc<dyn Inode> {
    let index = {
        let mut used = USED.lock();
        let n = (0..).find(|n| !used.contains(n)).unwrap();
        used.push(n);
        n
    };
    let tty = Arc::new(Tty::new(Some(PtyState::new(index))));
    let slave_ino = new_ino();
    if let Some(dir) = pts_dir() {
        let _ = dir.remove(&index.to_string(), false);
        let _ = dir.insert(
            &index.to_string(),
            Arc::new(SlaveNode {
                ino: slave_ino,
                tty: tty.clone(),
            }),
        );
    }
    Arc::new(Master {
        ino: new_ino(),
        tty,
        slave_ino,
    })
}

fn state(tty: &Tty) -> &PtyState {
    tty.pty.as_ref().expect("a pty")
}

/// One open of `/dev/ptmx`.
pub struct Master {
    ino: u64,
    tty: Arc<Tty>,
    /// The inode number `/dev/pts/N` has for this pair (TIOCGPTPEER
    /// opens the slave without looking its name up).
    slave_ino: u64,
}

impl Master {
    /// The open file `TIOCGPTPEER` gives: the slave end of this pair.
    /// Unlike opening `/dev/pts/N` by name, it never makes the terminal
    /// the caller's controlling terminal (Linux's TIOCGPTPEER behaves the
    /// same); the slave lock still refuses it until `unlockpt`.
    pub fn peer(&self) -> KResult<Arc<dyn Inode>> {
        let p = state(&self.tty);
        if p.locked.load(Ordering::Acquire) || !p.master_open.load(Ordering::Acquire) {
            return Err(Errno::EIO);
        }
        Ok(slave(&self.tty, self.slave_ino))
    }
}

impl Drop for Master {
    fn drop(&mut self) {
        self.tty.master_closed();
        let index = state(&self.tty).index;
        if let Some(dir) = pts_dir() {
            let _ = dir.remove(&index.to_string(), false);
        }
        USED.lock().retain(|&n| n != index);
    }
}

impl Inode for Master {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(5, 2)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn read_at(&self, _off: u64, buf: &mut [u8]) -> KResult<usize> {
        self.read_stream(buf, false)
    }
    fn write_at(&self, _off: u64, data: &[u8]) -> KResult<usize> {
        self.write_stream(data, false)
    }
    fn read_stream(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        self.tty.master_read(buf, nonblock)
    }
    fn write_stream(&self, data: &[u8], _nonblock: bool) -> KResult<usize> {
        self.tty.master_write(data)
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Ok(())
    }
    fn poll(&self) -> u16 {
        self.tty.master_poll()
    }
    fn poll_generation(&self) -> u64 {
        state(&self.tty).generation.load(Ordering::Acquire)
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        let p = state(&self.tty);
        match req {
            TIOCGPTN => {
                mm.write(arg, &p.index)?;
                Ok(0)
            }
            TIOCSPTLCK => {
                let lock: i32 = mm.read(arg)?;
                p.locked.store(lock != 0, Ordering::Release);
                Ok(0)
            }
            TIOCGPTLCK => {
                mm.write(arg, &(p.locked.load(Ordering::Acquire) as i32))?;
                Ok(0)
            }
            // Openers fall back to opening /dev/pts/N by name.
            TIOCGPTPEER => Err(Errno::EINVAL),
            FIONREAD => {
                mm.write(arg, &(self.tty.master_pending() as i32))?;
                Ok(0)
            }
            // The rest (termios, window size, process groups) is the slave's.
            _ => self.tty.ioctl(req, arg, mm),
        }
    }
}

/// Owner and mode, the same through every file of the slave (`chown` of
/// the open file, as `login` and `sshd` do, counts for the name).
macro_rules! slave_meta {
    () => {
        fn perm(&self) -> u32 {
            state(&self.tty).perm.load(Ordering::Relaxed)
        }
        fn set_perm(&self, perm: u32) -> KResult<()> {
            let p = &state(&self.tty).perm;
            p.store(perm & 0o7777, Ordering::Relaxed);
            Ok(())
        }
        fn owner(&self) -> (u32, u32) {
            let o = state(&self.tty).owner.load(Ordering::Relaxed);
            ((o >> 32) as u32, o as u32)
        }
        fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
            let owner = (uid as u64) << 32 | gid as u64;
            state(&self.tty).owner.store(owner, Ordering::Relaxed);
            Ok(())
        }
    };
}

/// `/dev/pts/N`.
pub struct SlaveNode {
    ino: u64,
    tty: Arc<Tty>,
}

impl Inode for SlaveNode {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    slave_meta!();
    fn rdev(&self) -> u64 {
        self.tty.rdev()
    }
    fn opened(&self, flags: u32) -> KResult<()> {
        let p = state(&self.tty);
        if p.locked.load(Ordering::Acquire) || !p.master_open.load(Ordering::Acquire) {
            return Err(Errno::EIO);
        }
        self.tty.opened(flags);
        Ok(())
    }
    fn open_fifo(&self, _flags: u32) -> Option<Arc<dyn Inode>> {
        Some(slave(&self.tty, self.ino))
    }
}

/// An open file of a pty's slave (also `/dev/tty` for its session).
pub fn slave(tty: &Arc<Tty>, ino: u64) -> Arc<dyn Inode> {
    state(tty).slave_opened();
    Arc::new(Slave {
        ino,
        tty: tty.clone(),
    })
}

pub struct Slave {
    ino: u64,
    tty: Arc<Tty>,
}

impl Drop for Slave {
    fn drop(&mut self) {
        state(&self.tty).slave_closed();
    }
}

impl Inode for Slave {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    slave_meta!();
    fn rdev(&self) -> u64 {
        self.tty.rdev()
    }
    fn seekable(&self) -> bool {
        false
    }
    fn read_at(&self, _off: u64, buf: &mut [u8]) -> KResult<usize> {
        self.read_stream(buf, false)
    }
    fn write_at(&self, _off: u64, data: &[u8]) -> KResult<usize> {
        self.write_stream(data, false)
    }
    fn read_stream(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        self.tty.read(buf, nonblock)
    }
    fn write_stream(&self, data: &[u8], nonblock: bool) -> KResult<usize> {
        self.tty.write(data, nonblock)
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Ok(())
    }
    fn poll(&self) -> u16 {
        self.tty.poll()
    }
    fn poll_generation(&self) -> u64 {
        self.tty.generation.load(Ordering::Acquire)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        if req == TIOCGPTN {
            return Err(Errno::ENOTTY);
        }
        self.tty.ioctl(req, arg, mm)
    }
}
