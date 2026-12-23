//! `fcntl`'s record locks: advisory locks on a range of a file's bytes,
//! which SQLite, account tools and package managers keep each other out
//! with. The classic ones (`F_SETLK`) belong to a process's descriptor
//! table and go when it closes any descriptor of the file; the "open file
//! description" ones (`F_OFD_SETLK`) belong to the open file and go with it,
//! as `flock`'s do.

use super::File;
use crate::abi::{Errno, KResult};
use crate::sync::SpinLock;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub const F_RDLCK: u16 = 0;
pub const F_WRLCK: u16 = 1;
pub const F_UNLCK: u16 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// A descriptor table, by `next_table`'s number.
    Table(u64),
    /// An open file, by its address (released before it is freed).
    File(usize),
}

#[derive(Clone, Copy)]
pub struct Range {
    pub start: u64,
    /// The first byte after it; `u64::MAX`: up to the end, however far.
    pub end: u64,
}

#[derive(Clone, Copy)]
pub struct Lock {
    dev: u64,
    ino: u64,
    owner: Owner,
    /// For `F_GETLK`; 0 for an open file's.
    pub pid: u32,
    pub range: Range,
    pub exclusive: bool,
}

struct Locks {
    held: Vec<Lock>,
    /// (who waits, for whom): to find processes that wait in a circle.
    waiting: Vec<(Owner, Owner)>,
}

static LOCKS: SpinLock<Locks> = SpinLock::new(Locks {
    held: Vec::new(),
    waiting: Vec::new(),
});
/// How many are held: closing a file need not look while there are none.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// A number for a new descriptor table.
pub fn next_table() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Locks {
    fn conflict(&self, new: &Lock) -> Option<&Lock> {
        self.held.iter().find(|l| {
            l.dev == new.dev
                && l.ino == new.ino
                && l.owner != new.owner
                && (l.exclusive || new.exclusive)
                && l.range.start < new.range.end
                && new.range.start < l.range.end
        })
    }

    /// Takes `r` out of what `new.owner` holds of the file: a lock that
    /// reaches over it is split.
    fn clear(&mut self, new: &Lock) {
        let r = new.range;
        let mut rest = Vec::new();
        self.held.retain(|l| {
            let mine = l.owner == new.owner && l.dev == new.dev && l.ino == new.ino;
            if !mine || l.range.start >= r.end || r.start >= l.range.end {
                return true;
            }
            for (start, end) in [(l.range.start, r.start), (r.end, l.range.end)] {
                if start < end {
                    let range = Range { start, end };
                    rest.push(Lock { range, ..*l });
                }
            }
            false
        });
        self.held.append(&mut rest);
    }

    /// Whether `from` waits, over any number of others, for `to`.
    fn waits_for(&self, from: Owner, to: Owner) -> bool {
        let mut at = from;
        for _ in 0..=self.waiting.len() {
            if at == to {
                return true;
            }
            match self.waiting.iter().find(|(who, _)| *who == at) {
                Some((_, whom)) => at = *whom,
                None => return false,
            }
        }
        false
    }

    fn count(&self) {
        HELD.store(self.held.len(), Ordering::Release);
    }
}

fn lock_of(file: &File, owner: Owner, pid: u32, range: Range, exclusive: bool) -> Lock {
    Lock {
        dev: file.inode.dev(),
        ino: file.inode.ino(),
        owner,
        pid,
        range,
        exclusive,
    }
}

/// The lock that keeps `owner` from having this one, if any.
pub fn test(file: &File, owner: Owner, range: Range, exclusive: bool) -> Option<Lock> {
    let new = lock_of(file, owner, 0, range, exclusive);
    LOCKS.lock().conflict(&new).copied()
}

pub fn unlock(file: &File, owner: Owner, range: Range) {
    let mut locks = LOCKS.lock();
    locks.clear(&lock_of(file, owner, 0, range, false));
    locks.count();
}

/// Takes the lock in place of what `owner` held of the range; `wait`: once
/// nobody is in the way, else EAGAIN.
pub fn lock(
    file: &File,
    owner: Owner,
    pid: u32,
    range: Range,
    exclusive: bool,
    wait: bool,
) -> KResult<()> {
    let new = lock_of(file, owner, pid, range, exclusive);
    loop {
        {
            let mut locks = LOCKS.lock();
            locks.waiting.retain(|(who, _)| *who != owner);
            let Some(whom) = locks.conflict(&new).map(|l| l.owner) else {
                locks.clear(&new);
                locks.held.push(new);
                locks.count();
                if matches!(owner, Owner::File(_)) {
                    file.locked.store(true, Ordering::Relaxed);
                }
                return Ok(());
            };
            if !wait {
                return Err(Errno::EAGAIN);
            }
            if matches!(owner, Owner::Table(_)) {
                if locks.waits_for(whom, owner) {
                    return Err(Errno::EDEADLK);
                }
                locks.waiting.push((owner, whom));
            }
        }
        // (Rare: poll every 10 ms, as `flock`.)
        let deadline = crate::time::monotonic_ns() + 10_000_000;
        if crate::time::sleep_until(deadline, true).is_err() {
            LOCKS.lock().waiting.retain(|(who, _)| *who != owner);
            return Err(Errno::EINTR);
        }
    }
}

/// `owner` is gone.
pub fn release(owner: Owner) {
    if HELD.load(Ordering::Acquire) != 0 {
        let mut locks = LOCKS.lock();
        locks.held.retain(|l| l.owner != owner);
        locks.count();
    }
}

/// Descriptor table `table` closed a descriptor of `file`.
pub fn closed(table: u64, file: &File) {
    if HELD.load(Ordering::Acquire) != 0 {
        let (dev, ino) = (file.inode.dev(), file.inode.ino());
        let mut locks = LOCKS.lock();
        locks
            .held
            .retain(|l| l.owner != Owner::Table(table) || l.dev != dev || l.ino != ino);
        locks.count();
    }
}
