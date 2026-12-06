//! System V semaphore sets (`semget`, `semop`/`semtimedop`, `semctl`).
//!
//! A `semop` call applies all its operations or none: they are tried on
//! a copy of the values, and committed only if none has to wait. A
//! caller that has to wait sleeps on the set's queue and tries again
//! whenever the set changes (or it is removed: EIDRM). SEM_UNDO
//! adjustments are kept in the set, per undo list; a process's undo list
//! is applied when the last process sharing it (CLONE_SYSVSEM) exits.

use super::{Caller, IpcPerm, Object, Perm, Table};
use crate::abi::{Errno, KResult, Pod};
use crate::proc::ns::IpcNs;
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// Linux's defaults (`/proc/sys/kernel/sem`).
pub const SEMMSL: u32 = 32000;
pub const SEMMNS: u32 = 1_024_000_000;
pub const SEMOPM: u32 = 500;
pub const SEMMNI: u32 = 32000;
pub const SEMVMX: i32 = 32767;
pub const SEMAEM: i32 = SEMVMX;

pub const SEM_UNDO: i16 = 0x1000;
const IPC_NOWAIT: i16 = 0o4000;

#[derive(Clone, Copy, Default)]
pub struct Sem {
    pub val: i32,
    /// Kernel pid of the last process to change it.
    pub pid: u32,
    /// Callers waiting for it to grow, and for it to be zero.
    pub ncnt: u32,
    pub zcnt: u32,
}

pub struct SetState {
    pub perm: Perm,
    pub otime: i64,
    pub ctime: i64,
    pub sems: Vec<Sem>,
    pub removed: bool,
    /// SEM_UNDO adjustments, by undo list.
    undo: BTreeMap<u64, Vec<i32>>,
}

pub struct SemSet {
    pub id: i32,
    pub nsems: usize,
    pub state: SpinLock<SetState>,
    /// Bumped at every change; sleepers wait for it to move.
    generation: AtomicU64,
    wait: WaitQueue,
}

impl Object for SemSet {
    fn id(&self) -> i32 {
        self.id
    }
    fn perm(&self) -> Perm {
        self.state.lock().perm
    }
}

impl SemSet {
    /// Something changed: let the sleepers look again.
    fn changed(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wait.wake_all();
    }

    /// SETVAL/SETALL: a value set directly drops every adjustment to it.
    fn clear_undo(st: &mut SetState, which: Option<usize>) {
        for adj in st.undo.values_mut() {
            match which {
                Some(i) => adj[i] = 0,
                None => adj.iter_mut().for_each(|a| *a = 0),
            }
        }
    }

    pub fn set_value(&self, num: usize, val: i32, pid: u32) {
        let mut st = self.state.lock();
        st.sems[num].val = val;
        st.sems[num].pid = pid;
        st.ctime = super::now_secs();
        Self::clear_undo(&mut st, Some(num));
        drop(st);
        self.changed();
    }

    pub fn set_all(&self, vals: &[u16], pid: u32) {
        let mut st = self.state.lock();
        for (s, &v) in st.sems.iter_mut().zip(vals) {
            s.val = v as i32;
            s.pid = pid;
        }
        st.ctime = super::now_secs();
        Self::clear_undo(&mut st, None);
        drop(st);
        self.changed();
    }

    fn mark_removed(&self) {
        self.state.lock().removed = true;
        self.changed();
    }
}

/// A process's SEM_UNDO record: which sets hold adjustments for it.
/// Shared by processes created with CLONE_SYSVSEM.
pub struct UndoList {
    pub id: u64,
    sets: SpinLock<Vec<Weak<SemSet>>>,
}

static NEXT_UNDO: AtomicU64 = AtomicU64::new(1);

impl UndoList {
    pub fn new() -> Arc<UndoList> {
        Arc::new(UndoList {
            id: NEXT_UNDO.fetch_add(1, Ordering::Relaxed),
            sets: SpinLock::new(Vec::new()),
        })
    }

    fn note(&self, set: &Arc<SemSet>) {
        let mut sets = self.sets.lock();
        sets.retain(|w| w.strong_count() > 0);
        if !sets
            .iter()
            .any(|w| core::ptr::eq(w.as_ptr(), Arc::as_ptr(set)))
        {
            sets.push(Arc::downgrade(set));
        }
    }

    /// The last process holding the list exits (`exit_sem`): each
    /// adjustment is added back, the result kept within 0..=SEMVMX.
    pub fn apply(&self, pid: u32) {
        let sets = core::mem::take(&mut *self.sets.lock());
        for set in sets.iter().filter_map(Weak::upgrade) {
            let mut st = set.state.lock();
            if st.removed {
                continue;
            }
            let Some(adj) = st.undo.remove(&self.id) else {
                continue;
            };
            for (s, a) in st.sems.iter_mut().zip(adj) {
                if a != 0 {
                    s.val = (s.val + a).clamp(0, SEMVMX);
                    s.pid = pid;
                }
            }
            drop(st);
            set.changed();
        }
    }
}

/// `struct sembuf`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SemBuf {
    pub num: u16,
    pub op: i16,
    pub flg: i16,
}

unsafe impl Pod for SemBuf {}

/// Where a `semop` that cannot go on now would wait.
struct Blocked {
    sem: usize,
    for_zero: bool,
}

/// Tries `ops` on `st`: all are applied (Ok), or none (Err: which one
/// would wait, or the error).
fn try_ops(
    st: &mut SetState,
    ops: &[SemBuf],
    undo: Option<u64>,
    pid: u32,
) -> Result<(), Result<Blocked, Errno>> {
    let mut vals: Vec<i32> = st.sems.iter().map(|s| s.val).collect();
    let zero = vec![0; st.sems.len()];
    let mut adj = undo
        .and_then(|u| st.undo.get(&u).cloned())
        .unwrap_or_else(|| zero.clone());
    for op in ops {
        let n = op.num as usize;
        let v = vals[n];
        let delta = op.op as i32;
        if delta == 0 {
            if v != 0 {
                return Err(if op.flg & IPC_NOWAIT != 0 {
                    Err(Errno::EAGAIN)
                } else {
                    Ok(Blocked {
                        sem: n,
                        for_zero: true,
                    })
                });
            }
            continue;
        }
        let nv = v + delta;
        if nv < 0 {
            return Err(if op.flg & IPC_NOWAIT != 0 {
                Err(Errno::EAGAIN)
            } else {
                Ok(Blocked {
                    sem: n,
                    for_zero: false,
                })
            });
        }
        if nv > SEMVMX {
            return Err(Err(Errno::ERANGE));
        }
        if op.flg & SEM_UNDO != 0 {
            let a = adj[n] - delta;
            if !(-SEMAEM - 1..=SEMAEM).contains(&a) {
                return Err(Err(Errno::ERANGE));
            }
            adj[n] = a;
        }
        vals[n] = nv;
    }
    for op in ops {
        st.sems[op.num as usize].pid = pid;
    }
    for (s, v) in st.sems.iter_mut().zip(vals) {
        s.val = v;
    }
    if let Some(u) = undo
        && (adj != zero || st.undo.contains_key(&u))
    {
        st.undo.insert(u, adj);
    }
    Ok(())
}

/// `semtimedop` on `set`, once the arguments are checked: applies `ops`
/// atomically, sleeping until it can (or the deadline, a signal or the
/// removal of the set ends the wait).
pub fn semop(
    set: &Arc<SemSet>,
    ops: &[SemBuf],
    undo: &Arc<UndoList>,
    pid: u32,
    deadline: Option<u64>,
) -> KResult<()> {
    let undoing = ops.iter().any(|o| o.flg & SEM_UNDO != 0);
    let _timer = deadline.map(crate::time::wake_at);
    loop {
        let mut st = set.state.lock();
        if st.removed {
            return Err(Errno::EIDRM);
        }
        let blocked = match try_ops(&mut st, ops, undoing.then_some(undo.id), pid) {
            Ok(()) => {
                st.otime = super::now_secs();
                drop(st);
                if undoing {
                    undo.note(set);
                }
                set.changed();
                return Ok(());
            }
            Err(Err(e)) => return Err(e),
            Err(Ok(b)) => b,
        };
        let count = |st: &mut SetState, up: bool| {
            let s = &mut st.sems[blocked.sem];
            let c = if blocked.for_zero {
                &mut s.zcnt
            } else {
                &mut s.ncnt
            };
            *c = if up { *c + 1 } else { c.saturating_sub(1) };
        };
        count(&mut st, true);
        let seen = set.generation.load(Ordering::SeqCst);
        drop(st);
        let timed_out = || deadline.is_some_and(|d| crate::time::monotonic_ns() >= d);
        let r = set
            .wait
            .wait_interruptible(|| set.generation.load(Ordering::SeqCst) != seen || timed_out());
        count(&mut set.state.lock(), false);
        // semop is never restarted after a signal handler.
        r.map_err(|_| Errno::EINTR)?;
        if set.generation.load(Ordering::SeqCst) == seen && timed_out() {
            return Err(Errno::EAGAIN);
        }
    }
}

pub struct SemTable {
    t: Table<SemSet>,
}

impl Default for SemTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SemTable {
    pub const fn new() -> Self {
        Self {
            t: Table::new(SEMMNI),
        }
    }

    fn used_sems(&self) -> u64 {
        self.t.objects().iter().map(|s| s.nsems as u64).sum()
    }

    /// `semget`: the id of the set with `key`, made if need be.
    pub fn get(
        &mut self,
        ns: &IpcNs,
        caller: &Caller,
        key: i32,
        nsems: i32,
        flags: u32,
    ) -> KResult<i32> {
        if !(0..=SEMMSL as i32).contains(&nsems) {
            return Err(Errno::EINVAL);
        }
        let check = |s: &SemSet| {
            if nsems as usize > s.nsems {
                Err(Errno::EINVAL)
            } else {
                Ok(())
            }
        };
        if let Some(id) = self.t.lookup(ns, caller, key, flags, check)? {
            return Ok(id);
        }
        if nsems == 0 {
            return Err(Errno::EINVAL);
        }
        if self.used_sems() + nsems as u64 > SEMMNS as u64 {
            return Err(Errno::ENOSPC);
        }
        let slot = self.t.slot()?;
        let set = Arc::new(SemSet {
            id: slot.id,
            nsems: nsems as usize,
            state: SpinLock::new(SetState {
                perm: Perm::new(key, flags, slot.seq),
                otime: 0,
                ctime: super::now_secs(),
                sems: vec![Sem::default(); nsems as usize],
                removed: false,
                undo: BTreeMap::new(),
            }),
            generation: AtomicU64::new(0),
            wait: WaitQueue::new(),
        });
        self.t.insert(slot, set);
        Ok(slot.id)
    }

    pub fn find(&self, id: i32) -> KResult<Arc<SemSet>> {
        self.t.find(id)
    }

    /// IPC_RMID: gone at once; sleepers get EIDRM.
    pub fn remove(&mut self, set: &Arc<SemSet>) {
        self.t.remove(set.id);
        set.mark_removed();
    }

    pub fn max_index(&self) -> u32 {
        self.t.max_index()
    }

    pub fn at_index(&self, index: u32) -> KResult<Arc<SemSet>> {
        self.t.at_index(index)
    }

    /// Sets in use and the semaphores in them (SEM_INFO).
    pub fn usage(&self) -> (u32, u64) {
        (self.t.len() as u32, self.used_sems())
    }
}

/// `struct semid64_ds` (x86-64).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SemidDs {
    pub perm: IpcPerm,
    pub otime: i64,
    pub unused1: u64,
    pub ctime: i64,
    pub unused2: u64,
    pub nsems: u64,
    pub unused3: u64,
    pub unused4: u64,
}

/// `struct seminfo`: IPC_INFO and SEM_INFO.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SemInfo {
    pub semmap: i32,
    pub semmni: i32,
    pub semmns: i32,
    pub semmnu: i32,
    pub semmsl: i32,
    pub semopm: i32,
    pub semume: i32,
    pub semusz: i32,
    pub semvmx: i32,
    pub semaem: i32,
}

unsafe impl Pod for SemidDs {}
unsafe impl Pod for SemInfo {}

const _: () = assert!(size_of::<SemidDs>() == 104);
const _: () = assert!(size_of::<SemInfo>() == 40);

pub fn stat(set: &SemSet, caller: &Caller) -> SemidDs {
    let st = set.state.lock();
    SemidDs {
        perm: st.perm.to_user(caller),
        otime: st.otime,
        ctime: st.ctime,
        nsems: set.nsems as u64,
        ..Default::default()
    }
}

/// IPC_INFO's limits; SEM_INFO puts usage in two of the fields.
pub fn info(usage: Option<(u32, u64)>) -> SemInfo {
    let mut i = SemInfo {
        semmap: SEMMNS as i32,
        semmni: SEMMNI as i32,
        semmns: SEMMNS as i32,
        semmnu: SEMMNS as i32,
        semmsl: SEMMSL as i32,
        semopm: SEMOPM as i32,
        semume: SEMOPM as i32,
        semusz: 20,
        semvmx: SEMVMX,
        semaem: SEMAEM,
    };
    if let Some((sets, sems)) = usage {
        i.semusz = sets as i32;
        i.semaem = sems as i32;
    }
    i
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::super::IPC_CREAT;
    use super::super::shm::tests::caller;
    use super::*;
    use crate::proc::ns::UserNs;

    fn op(num: u16, op: i16, flg: i16) -> SemBuf {
        SemBuf { num, op, flg }
    }

    /// All or nothing: a set of operations that cannot all go through now
    /// changes nothing; undo adjustments are added back on exit.
    pub(crate) fn sem_atomic_and_undo() {
        let ns = IpcNs::new(&UserNs::initial());
        let c = caller();
        let id = ns.sem.lock().get(&ns, &c, 0, 2, IPC_CREAT | 0o600).unwrap();
        let set = ns.sem.lock().find(id).unwrap();
        let undo = UndoList::new();
        // +1 on #0, then -1 on #1 (which is 0): nothing happens.
        let r = semop(&set, &[op(0, 1, 0), op(1, -1, IPC_NOWAIT)], &undo, 7, None);
        assert_eq!(r, Err(Errno::EAGAIN));
        assert_eq!(set.state.lock().sems[0].val, 0);
        semop(&set, &[op(0, 3, SEM_UNDO), op(1, 2, 0)], &undo, 7, None).unwrap();
        {
            let st = set.state.lock();
            assert_eq!((st.sems[0].val, st.sems[1].val, st.sems[0].pid), (3, 2, 7));
        }
        assert_eq!(
            semop(&set, &[op(0, SEMVMX as i16, 0)], &undo, 7, None),
            Err(Errno::ERANGE)
        );
        // Exit: the +3 under SEM_UNDO is taken back, the +2 stays.
        undo.apply(8);
        let st = set.state.lock();
        assert_eq!((st.sems[0].val, st.sems[1].val, st.sems[0].pid), (0, 2, 8));
    }

    /// semget's rules for nsems; IPC_RMID wakes nothing up wrongly and
    /// later operations see EIDRM.
    pub(crate) fn sem_get_and_remove() {
        let ns = IpcNs::new(&UserNs::initial());
        let c = caller();
        let mut t = ns.sem.lock();
        assert_eq!(t.get(&ns, &c, 5, 0, IPC_CREAT), Err(Errno::EINVAL));
        assert_eq!(t.get(&ns, &c, 5, -1, IPC_CREAT), Err(Errno::EINVAL));
        let id = t.get(&ns, &c, 5, 3, IPC_CREAT).unwrap();
        assert_eq!(t.get(&ns, &c, 5, 0, 0), Ok(id));
        assert_eq!(t.get(&ns, &c, 5, 4, 0), Err(Errno::EINVAL));
        let set = t.find(id).unwrap();
        t.remove(&set);
        assert!(t.find(id).is_err());
        drop(t);
        let undo = UndoList::new();
        assert_eq!(
            semop(&set, &[op(0, 1, 0)], &undo, 1, None),
            Err(Errno::EIDRM)
        );
    }
}
