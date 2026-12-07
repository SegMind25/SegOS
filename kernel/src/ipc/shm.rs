//! System V shared memory segments (`shmget`, `shmat`, `shmdt`,
//! `shmctl`).
//!
//! A segment's memory is an unnamed tmpfs file, as memfd's is: `shmat`
//! maps it `MAP_SHARED`, so `fork` shares it and the page cache keeps
//! its pages alive while any mapping (or the segment) holds the file.
//! The attach count is not kept by hand; it is counted from the address
//! spaces of the live processes (one per mapping that starts at the
//! segment's beginning), so `fork`, `munmap` and exit change it the way
//! they do on Linux. A segment removed with IPC_RMID while attached
//! stays (reachable by id only) until its last mapping goes; the table
//! drops such segments when it is next looked at.

use super::{Caller, IPC_PRIVATE, IpcPerm, Object, Perm, Table};
use crate::abi::{Errno, KResult, Pod};
use crate::fs::{FileType, Inode};
use crate::mm::vm::{AddressSpace, Kind};
use crate::proc::ns::IpcNs;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::ops::{Deref, DerefMut};

/// `shm_perm.mode` bits beyond the permissions.
pub const SHM_DEST: u32 = 0o1000;
pub const SHM_LOCKED: u32 = 0o2000;

/// Linux's defaults (`/proc/sys/kernel/shm*`).
pub const SHMMIN: u64 = 1;
pub const SHMMAX: u64 = u64::MAX - (1 << 24);
pub const SHMALL: u64 = u64::MAX - (1 << 24);
pub const SHMMNI: u32 = 4096;

const PAGE: u64 = 4096;

pub struct Segment {
    pub id: i32,
    pub size: u64,
    /// The memory: an unnamed tmpfs file of `size` bytes.
    pub inode: Arc<dyn Inode>,
    pub meta: SpinLock<Meta>,
}

/// What `IPC_STAT` reports (ids are kernel ids, times in seconds).
#[derive(Clone, Copy)]
pub struct Meta {
    pub perm: Perm,
    pub atime: i64,
    pub dtime: i64,
    pub ctime: i64,
    /// Kernel pids of the creator and of the last `shmat`/`shmdt`.
    pub cpid: u32,
    pub lpid: u32,
}

impl Deref for Meta {
    type Target = Perm;
    fn deref(&self) -> &Perm {
        &self.perm
    }
}

impl DerefMut for Meta {
    fn deref_mut(&mut self) -> &mut Perm {
        &mut self.perm
    }
}

impl Object for Segment {
    fn id(&self) -> i32 {
        self.id
    }
    fn perm(&self) -> Perm {
        self.meta.lock().perm
    }
}

/// Segments by the inode number of their memory, so that `shmdt` (and
/// `/proc`) can tell a segment's mapping from any other shared mapping.
static BY_INODE: SpinLock<BTreeMap<u64, Weak<Segment>>> = SpinLock::new(BTreeMap::new());

impl Drop for Segment {
    fn drop(&mut self) {
        BY_INODE.lock().remove(&self.inode.ino());
    }
}

fn same_inode(a: &Arc<dyn Inode>, b: &Arc<dyn Inode>) -> bool {
    core::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// The segment whose memory `inode` is, if it is one. (A segment whose
/// IPC namespace is gone is no longer known here: its mappings stay
/// until unmapped, but `shmdt` no longer recognises them.)
pub fn segment_of(inode: &Arc<dyn Inode>) -> Option<Arc<Segment>> {
    BY_INODE
        .lock()
        .get(&inode.ino())
        .and_then(Weak::upgrade)
        .filter(|s| same_inode(&s.inode, inode))
}

/// The address spaces of every live process, each once.
fn address_spaces() -> Vec<Arc<AddressSpace>> {
    let mut spaces: Vec<Arc<AddressSpace>> = Vec::new();
    for p in crate::proc::all() {
        for t in p.threads() {
            let Some(mm) = t.user().and_then(|u| u.try_mm()) else {
                continue;
            };
            if !spaces.iter().any(|s| Arc::ptr_eq(s, &mm)) {
                spaces.push(mm);
            }
        }
    }
    spaces
}

impl Segment {
    /// The number of current attaches: mappings of the segment that start
    /// at its beginning, in all address spaces.
    pub fn nattch(&self) -> u64 {
        address_spaces()
            .iter()
            .map(|mm| {
                mm.regions()
                    .iter()
                    .filter(|v| {
                        v.kind == Kind::Shared
                            && v.file
                                .as_ref()
                                .is_some_and(|(f, off)| *off == 0 && same_inode(f, &self.inode))
                    })
                    .count() as u64
            })
            .sum()
    }

    /// Removed and no longer attached: gone for good.
    fn is_dead(&self) -> bool {
        let removed = self.meta.lock().mode & SHM_DEST != 0;
        removed && self.nattch() == 0
    }
}

pub struct ShmTable {
    t: Table<Segment>,
}

impl Default for ShmTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ShmTable {
    pub const fn new() -> Self {
        Self {
            t: Table::new(SHMMNI),
        }
    }

    /// Drops segments that were removed and are no longer attached.
    fn prune(&mut self) {
        self.t.retain(|s| !s.is_dead());
    }

    /// `shmget`: the id of the segment with `key`, made if need be.
    pub fn get(
        &mut self,
        ns: &IpcNs,
        caller: &Caller,
        key: i32,
        size: u64,
        flags: u32,
    ) -> KResult<i32> {
        self.prune();
        let check = |s: &Segment| {
            if s.size < size {
                Err(Errno::EINVAL)
            } else {
                Ok(())
            }
        };
        if let Some(id) = self.t.lookup(ns, caller, key, flags, check)? {
            return Ok(id);
        }
        if !(SHMMIN..=SHMMAX).contains(&size) {
            return Err(Errno::EINVAL);
        }
        let slot = self.t.slot()?;
        // The memory: a file in a private tmpfs directory, unlinked.
        let dir = crate::fs::tmpfs::Dir::new_root(0o700);
        let name = alloc::format!("SYSV{key:08x}");
        let inode = dir.create(&name, FileType::Regular, 0o600)?;
        dir.remove(&name, false)?;
        inode.truncate(size)?;
        let seg = Arc::new(Segment {
            id: slot.id,
            size,
            inode: inode.clone(),
            meta: SpinLock::new(Meta {
                perm: Perm::new(key, flags, slot.seq),
                atime: 0,
                dtime: 0,
                ctime: super::now_secs(),
                cpid: caller.pid,
                lpid: 0,
            }),
        });
        BY_INODE.lock().insert(inode.ino(), Arc::downgrade(&seg));
        self.t.insert(slot, seg);
        Ok(slot.id)
    }

    /// The segment with id `id` (EINVAL if there is none, its sequence
    /// number is stale, or it is gone).
    pub fn find(&mut self, id: i32) -> KResult<Arc<Segment>> {
        let s = self.t.find(id)?;
        if s.is_dead() {
            self.t.remove(id);
            return Err(Errno::EINVAL);
        }
        Ok(s)
    }

    /// `IPC_RMID`: the key is freed now, the segment once unattached.
    pub fn remove(&mut self, seg: &Arc<Segment>) {
        {
            let mut m = seg.meta.lock();
            m.mode |= SHM_DEST;
            m.key = IPC_PRIVATE;
        }
        self.prune();
    }

    pub fn max_index(&mut self) -> u32 {
        self.prune();
        self.t.max_index()
    }

    pub fn at_index(&mut self, index: u32) -> KResult<Arc<Segment>> {
        self.prune();
        self.t.at_index(index)
    }

    /// Segments in use, and the pages they hold (`SHM_INFO`).
    pub fn usage(&mut self) -> (u32, u64) {
        self.prune();
        let segs = self.t.objects();
        let pages = segs.iter().map(|s| s.size.div_ceil(PAGE)).sum();
        (segs.len() as u32, pages)
    }

    pub fn segments(&mut self) -> Vec<Arc<Segment>> {
        self.prune();
        self.t.objects()
    }
}

/// `struct shmid64_ds` (x86-64).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ShmidDs {
    pub perm: IpcPerm,
    pub segsz: u64,
    pub atime: i64,
    pub dtime: i64,
    pub ctime: i64,
    pub cpid: i32,
    pub lpid: i32,
    pub nattch: u64,
    pub unused4: u64,
    pub unused5: u64,
}

/// `struct shminfo64`: what IPC_INFO reports.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ShmInfo64 {
    pub shmmax: u64,
    pub shmmin: u64,
    pub shmmni: u64,
    pub shmseg: u64,
    pub shmall: u64,
    pub unused: [u64; 4],
}

/// `struct shm_info`: what SHM_INFO reports.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ShmInfo {
    pub used_ids: i32,
    pub pad: u32,
    pub shm_tot: u64,
    pub shm_rss: u64,
    pub shm_swp: u64,
    pub swap_attempts: u64,
    pub swap_successes: u64,
}

unsafe impl Pod for ShmidDs {}
unsafe impl Pod for ShmInfo64 {}
unsafe impl Pod for ShmInfo {}

const _: () = assert!(size_of::<ShmidDs>() == 112);
const _: () = assert!(size_of::<ShmInfo64>() == 72);
const _: () = assert!(size_of::<ShmInfo>() == 48);

/// `shmid64_ds` for `seg` as `caller` sees it (pids in its PID
/// namespace, ids in its user namespace).
pub fn stat(seg: &Segment, caller: &Caller, pid_ns: &crate::proc::ns::PidNs) -> ShmidDs {
    let m = *seg.meta.lock();
    ShmidDs {
        perm: m.perm.to_user(caller),
        segsz: seg.size,
        atime: m.atime,
        dtime: m.dtime,
        ctime: m.ctime,
        cpid: pid_ns.nr(m.cpid) as i32,
        lpid: pid_ns.nr(m.lpid) as i32,
        nattch: seg.nattch(),
        ..Default::default()
    }
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::super::{IPC_CREAT, IPC_EXCL};
    use super::*;
    use crate::proc::ns::UserNs;

    pub(crate) fn caller() -> Caller {
        Caller {
            user_ns: UserNs::initial(),
            pid: 0,
            effective: crate::proc::cred::CAP_FULL,
        }
    }

    /// Keys, IPC_CREAT/IPC_EXCL and sizes, as `shmget` checks them.
    pub(crate) fn get_rules() {
        let ns = IpcNs::new(&UserNs::initial());
        let c = caller();
        let mut t = ns.shm.lock();
        assert_eq!(t.get(&ns, &c, 7, 100, 0o600), Err(Errno::ENOENT));
        assert_eq!(t.get(&ns, &c, 7, 0, IPC_CREAT | 0o600), Err(Errno::EINVAL));
        let id = t.get(&ns, &c, 7, 100, IPC_CREAT | 0o600).unwrap();
        assert_eq!(id, 0);
        assert_eq!(t.get(&ns, &c, 7, 0, 0), Ok(id));
        assert_eq!(t.get(&ns, &c, 7, 101, 0), Err(Errno::EINVAL));
        assert_eq!(
            t.get(&ns, &c, 7, 100, IPC_CREAT | IPC_EXCL),
            Err(Errno::EEXIST)
        );
        // The memory is a file of exactly the asked size.
        assert_eq!(t.find(id).unwrap().inode.size(), 100);
        // IPC_PRIVATE always makes a new one.
        assert_eq!(t.get(&ns, &c, IPC_PRIVATE, 1, 0), Ok(1));
        assert_eq!(t.get(&ns, &c, IPC_PRIVATE, 1, 0), Ok(2));
    }

    /// Ids: cyclic indexes, and a new sequence number once an index at or
    /// below the last one is used again; removal frees the key.
    pub(crate) fn ids_and_removal() {
        let ns = IpcNs::new(&UserNs::initial());
        let c = caller();
        let mut t = ns.shm.lock();
        let a = t.get(&ns, &c, 1, 4096, IPC_CREAT).unwrap();
        let b = t.get(&ns, &c, 2, 4096, IPC_CREAT).unwrap();
        assert_eq!((a, b), (0, 1));
        let seg = t.find(a).unwrap();
        t.remove(&seg);
        drop(seg);
        assert_eq!(t.find(a).err(), Some(Errno::EINVAL));
        assert_eq!(t.get(&ns, &c, 1, 4096, 0), Err(Errno::ENOENT));
        // Index 2 next (cyclic), still sequence 0.
        assert_eq!(t.get(&ns, &c, 1, 4096, IPC_CREAT), Ok(2));
        // Force a wrap: the next free index after the last is 0 again
        // once the top is reached, with sequence 1.
        t.t.set_last_index((1 << 15) - 1);
        let wrapped = t.get(&ns, &c, 3, 4096, IPC_CREAT).unwrap();
        assert_eq!(wrapped, 1 << 15);
        // A stale id (right index, old sequence) is not found.
        assert_eq!(t.find(0).err(), Some(Errno::EINVAL));
        assert!(t.find(wrapped).is_ok());
    }

    /// `sethostname`'s rules: privilege over the owner first, then the
    /// length; a copied namespace starts with its parent's names.
    pub(crate) fn uts_names() {
        use crate::proc::ns::UtsNs;
        let root = UserNs::initial();
        let child = UserNs::new(&root, 0, 0).unwrap();
        let uts = UtsNs::copy_of(&UtsNs::initial(), &root);
        assert_eq!(uts.names().hostname, UtsNs::initial().names().hostname);
        assert_eq!(uts.set(false, b"x", &child), Err(Errno::EPERM));
        assert_eq!(uts.set(false, &[b'a'; 65], &root), Err(Errno::EINVAL));
        uts.set(false, &[b'a'; 64], &root).unwrap();
        assert_eq!(uts.names().hostname.len(), 64);
        let own = UtsNs::copy_of(&uts, &child);
        own.set(true, b"example.org", &child).unwrap();
        assert_eq!(own.names().domainname, b"example.org");
        assert_eq!(uts.names().domainname, b"(none)");
    }
}
