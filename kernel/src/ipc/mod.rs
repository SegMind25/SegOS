//! System V IPC: shared memory (`shm`), semaphore sets (`sem`) and
//! message queues (`msg`), one set of tables per IPC namespace.
//!
//! What the three share lives here: the permission record every object
//! carries (`struct ipc64_perm`), who the caller is as far as IPC checks
//! go, and the id table, which hands out ids as Linux 6.x does: cyclic
//! indexes, and a sequence number that moves on when an index at or
//! below the last one handed out is used again (so a recycled index
//! gets a new id).

pub mod msg;
pub mod sem;
pub mod shm;

pub use shm::{SHMALL, SHMMAX, SHMMNI};

use crate::abi::{Errno, KResult};
use crate::proc::ns::{Ids, IpcNs, UserNs};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// `IPC_PRIVATE`: a key that always makes a new object.
pub const IPC_PRIVATE: i32 = 0;
pub const IPC_CREAT: u32 = 0o1000;
pub const IPC_EXCL: u32 = 0o2000;
pub const IPC_NOWAIT: u32 = 0o4000;

/// `*ctl` commands common to the three kinds.
pub const IPC_RMID: i32 = 0;
pub const IPC_SET: i32 = 1;
pub const IPC_STAT: i32 = 2;
pub const IPC_INFO: i32 = 3;
/// Set by C libraries that ask for the 64-bit structures (the only kind
/// x86-64 has).
pub const IPC_64: i32 = 0x100;

/// Ids are `seq << 15 | index` (IPCMNI_SHIFT).
const SEQ_SHIFT: u32 = 15;
const SEQ_MAX: u32 = (i32::MAX as u32) >> SEQ_SHIFT;
/// Indexes run below this (IPCMNI); each kind's own limit bounds how many
/// are in use.
const IPCMNI: u32 = 1 << SEQ_SHIFT;

/// An object's owner, creator, permissions and key (ids are kernel ids).
#[derive(Clone, Copy, Default)]
pub struct Perm {
    /// The key; IPC_PRIVATE once removed.
    pub key: i32,
    pub uid: u32,
    pub gid: u32,
    pub cuid: u32,
    pub cgid: u32,
    /// Permission bits (and, for segments, SHM_DEST and SHM_LOCKED).
    pub mode: u32,
    pub seq: u16,
}

impl Perm {
    /// A new object's record: the caller (kernel uid and gid 0) owns it.
    pub fn new(key: i32, mode: u32, seq: u16) -> Perm {
        Perm {
            key,
            mode: mode & 0o777,
            seq,
            ..Default::default()
        }
    }

    /// `struct ipc64_perm` as `caller` sees it.
    pub fn to_user(self, caller: &Caller) -> IpcPerm {
        IpcPerm {
            key: self.key,
            uid: caller.view(Ids::Uid, self.uid),
            gid: caller.view(Ids::Gid, self.gid),
            cuid: caller.view(Ids::Uid, self.cuid),
            cgid: caller.view(Ids::Gid, self.cgid),
            mode: self.mode,
            seq: self.seq,
            ..Default::default()
        }
    }

    /// IPC_SET: owner and permission bits from `new`, as the caller names
    /// them (EINVAL for ids not mapped in its user namespace).
    pub fn set_from(&mut self, new: &IpcPerm, caller: &Caller) -> KResult<()> {
        let uid = caller
            .user_ns
            .to_kernel(Ids::Uid, new.uid)
            .ok_or(Errno::EINVAL)?;
        let gid = caller
            .user_ns
            .to_kernel(Ids::Gid, new.gid)
            .ok_or(Errno::EINVAL)?;
        self.uid = uid;
        self.gid = gid;
        self.mode = (self.mode & !0o777) | (new.mode & 0o777);
        Ok(())
    }
}

pub fn now_secs() -> i64 {
    (crate::time::realtime_ns() / crate::time::NS_PER_SEC) as i64
}

/// The caller's credentials, as far as SysV IPC is concerned: every
/// process runs as kernel uid and gid 0; privilege (CAP_IPC_OWNER,
/// CAP_SYS_ADMIN) is a capability over the namespace's owner: in the
/// effective set in that user namespace, or all of them above it.
pub struct Caller {
    pub user_ns: Arc<UserNs>,
    pub pid: u32,
    /// The calling thread's effective capabilities.
    pub effective: u64,
}

impl Caller {
    /// Process `p`, with the calling thread's capabilities.
    pub fn of(p: &crate::proc::Process) -> Caller {
        let effective = crate::task::try_current()
            .and_then(|t| t.user().map(|u| u.caps.lock().effective))
            .unwrap_or(crate::proc::cred::CAP_FULL);
        Caller {
            user_ns: p.user_ns.lock().clone(),
            pid: p.pid,
            effective,
        }
    }

    /// Whether the caller has capability `cap` over the namespace.
    pub fn capable(&self, ns: &IpcNs, cap: u32) -> bool {
        if Arc::ptr_eq(&self.user_ns, &ns.owner) {
            return self.effective & crate::proc::cred::bit(cap) != 0;
        }
        self.user_ns.is_ancestor_of(&ns.owner)
    }

    /// `ipcperms`: whether the caller may have access `want` (the 0o7
    /// bits: 4 read, 2 write) to an object with `perm`.
    pub fn may(&self, ns: &IpcNs, perm: &Perm, want: u32) -> bool {
        let granted = if perm.uid == 0 || perm.cuid == 0 {
            perm.mode >> 6
        } else if perm.gid == 0 || perm.cgid == 0 {
            perm.mode >> 3
        } else {
            perm.mode
        };
        want & !granted & 0o7 == 0 || self.capable(ns, crate::proc::cred::CAP_IPC_OWNER)
    }

    /// Whether the caller owns the object (or is privileged): who may
    /// IPC_SET and IPC_RMID it.
    pub fn owns(&self, ns: &IpcNs, perm: &Perm) -> bool {
        perm.uid == 0 || perm.cuid == 0 || self.capable(ns, crate::proc::cred::CAP_SYS_ADMIN)
    }

    pub fn view(&self, which: Ids, kid: u32) -> u32 {
        self.user_ns.view(which, kid)
    }
}

/// What a table needs from its objects.
pub trait Object {
    fn id(&self) -> i32;
    fn perm(&self) -> Perm;
}

/// The objects of one kind in one namespace, by index.
pub struct Table<T> {
    by_index: BTreeMap<u32, Arc<T>>,
    seq: u32,
    last_index: Option<u32>,
    /// How many may exist at once (SHMMNI, SEMMNI, MSGMNI).
    limit: u32,
}

/// Where a new object goes: its index, sequence number and id.
#[derive(Clone, Copy)]
pub struct Slot {
    pub index: u32,
    pub seq: u16,
    pub id: i32,
}

impl<T: Object> Table<T> {
    pub const fn new(limit: u32) -> Self {
        Self {
            by_index: BTreeMap::new(),
            seq: 0,
            last_index: None,
            limit,
        }
    }

    /// The `*get` lookup shared by the three kinds: the object with `key`
    /// (EEXIST with IPC_CREAT|IPC_EXCL, then `check`'s verdict, then
    /// EACCES), or ENOENT without IPC_CREAT; None: make a new one.
    pub fn lookup(
        &self,
        ns: &IpcNs,
        caller: &Caller,
        key: i32,
        flags: u32,
        check: impl Fn(&T) -> KResult<()>,
    ) -> KResult<Option<i32>> {
        if key == IPC_PRIVATE {
            return Ok(None);
        }
        let Some(found) = self.by_index.values().find(|o| o.perm().key == key) else {
            if flags & IPC_CREAT == 0 {
                return Err(Errno::ENOENT);
            }
            return Ok(None);
        };
        if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
            return Err(Errno::EEXIST);
        }
        check(found)?;
        let want = (flags >> 6 | flags >> 3 | flags) & 0o7;
        if !caller.may(ns, &found.perm(), want) {
            return Err(Errno::EACCES);
        }
        Ok(Some(found.id()))
    }

    /// Picks the index and id for a new object (ENOSPC at the limit).
    pub fn slot(&mut self) -> KResult<Slot> {
        if self.by_index.len() >= self.limit as usize {
            return Err(Errno::ENOSPC);
        }
        // Cyclic, as `idr_alloc_cyclic`: the first free index after the
        // last one handed out, wrapping around.
        let next = self.last_index.map_or(0, |l| l + 1);
        let index = (next..IPCMNI)
            .chain(0..next.min(IPCMNI))
            .find(|i| !self.by_index.contains_key(i))
            .ok_or(Errno::ENOSPC)?;
        if self.last_index.is_some_and(|last| index <= last) {
            self.seq += 1;
            if self.seq >= SEQ_MAX {
                self.seq = 0;
            }
        }
        self.last_index = Some(index);
        Ok(Slot {
            index,
            seq: self.seq as u16,
            id: (self.seq << SEQ_SHIFT | index) as i32,
        })
    }

    pub fn insert(&mut self, slot: Slot, obj: Arc<T>) {
        self.by_index.insert(slot.index, obj);
    }

    /// The object with id `id` (EINVAL if there is none, or its sequence
    /// number is stale).
    pub fn find(&self, id: i32) -> KResult<Arc<T>> {
        if id < 0 {
            return Err(Errno::EINVAL);
        }
        let index = id as u32 & (IPCMNI - 1);
        let o = self.by_index.get(&index).cloned().ok_or(Errno::EINVAL)?;
        if o.id() != id {
            return Err(Errno::EINVAL);
        }
        Ok(o)
    }

    /// Takes the object with id `id` out of the table.
    pub fn remove(&mut self, id: i32) {
        let index = id as u32 & (IPCMNI - 1);
        if self.by_index.get(&index).is_some_and(|o| o.id() == id) {
            self.by_index.remove(&index);
        }
    }

    /// Drops the objects `dead` says are gone.
    pub fn retain(&mut self, keep: impl Fn(&T) -> bool) {
        self.by_index.retain(|_, o| keep(o));
    }

    /// The highest index in use (`IPC_INFO` and `*_INFO` return it), or 0.
    pub fn max_index(&self) -> u32 {
        self.by_index.keys().next_back().copied().unwrap_or(0)
    }

    /// The object at table index `index` (`*_STAT`).
    pub fn at_index(&self, index: u32) -> KResult<Arc<T>> {
        self.by_index.get(&index).cloned().ok_or(Errno::EINVAL)
    }

    pub fn len(&self) -> usize {
        self.by_index.len()
    }

    pub fn objects(&self) -> Vec<Arc<T>> {
        self.by_index.values().cloned().collect()
    }

    #[cfg(feature = "ktest")]
    pub fn set_last_index(&mut self, index: u32) {
        self.last_index = Some(index);
    }
}

/// `struct ipc64_perm` (x86-64).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IpcPerm {
    pub key: i32,
    pub uid: u32,
    pub gid: u32,
    pub cuid: u32,
    pub cgid: u32,
    pub mode: u32,
    pub seq: u16,
    pub pad2: u16,
    pub pad3: u32,
    pub unused1: u64,
    pub unused2: u64,
}

const _: () = assert!(size_of::<IpcPerm>() == 48);

/// The `*ctl` command without IPC_64 (EINVAL if negative).
pub fn ctl_cmd(cmd: i32) -> KResult<i32> {
    if cmd < 0 {
        return Err(Errno::EINVAL);
    }
    Ok(cmd & !IPC_64)
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    pub(crate) use super::msg::tests::*;
    pub(crate) use super::sem::tests::*;
    pub(crate) use super::shm::tests::*;
}
