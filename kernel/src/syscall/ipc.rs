//! System V IPC system calls, in the caller's IPC namespace: shared
//! memory (`shm*`), semaphores (`sem*`) and message queues (`msg*`). The
//! objects themselves are in `crate::ipc`.

use super::Ctx;
use crate::abi::mman::{MAP_FIXED, MAP_SHARED, PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::abi::{Errno, KResult, Timespec, open};
use crate::ipc::msg::{self, MSG_COPY, MSG_EXCEPT, MSGMAX, MSGMNB, MsqidDs};
use crate::ipc::sem::{self, SEMOPM, SEMVMX, SemBuf, SemidDs};
use crate::ipc::shm::{
    self, SHM_LOCKED, SHMALL, SHMMAX, SHMMIN, SHMMNI, ShmInfo, ShmInfo64, ShmidDs,
};
use crate::ipc::{Caller, IPC_INFO, IPC_NOWAIT, IPC_RMID, IPC_SET, IPC_STAT, Object, ctl_cmd};
use crate::mm::vm::{Kind, MMAP_MIN};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

const PAGE: u64 = 4096;
/// `SHMLBA` on x86: attach addresses are page-aligned.
const SHMLBA: u64 = PAGE;

const SHM_RDONLY: u32 = 0o10000;
const SHM_RND: u32 = 0o20000;
const SHM_REMAP: u32 = 0o40000;
const SHM_EXEC: u32 = 0o100000;

const SHM_LOCK: i32 = 11;
const SHM_UNLOCK: i32 = 12;
const SHM_STAT: i32 = 13;
const SHM_INFO: i32 = 14;
const SHM_STAT_ANY: i32 = 15;

const GETPID: i32 = 11;
const GETVAL: i32 = 12;
const GETALL: i32 = 13;
const GETNCNT: i32 = 14;
const GETZCNT: i32 = 15;
const SETVAL: i32 = 16;
const SETALL: i32 = 17;
const SEM_STAT: i32 = 18;
const SEM_INFO: i32 = 19;
const SEM_STAT_ANY: i32 = 20;

const MSG_STAT: i32 = 11;
const MSG_INFO: i32 = 12;
const MSG_STAT_ANY: i32 = 13;

fn caller(ctx: &Ctx) -> Caller {
    Caller::of(ctx.process())
}

// ---- shared memory ----

pub fn shmget(ctx: &Ctx, key: i32, size: u64, flags: u32) -> KResult<u64> {
    let ns = ctx.process().ipc_ns.lock().clone();
    let id = ns.shm.lock().get(&ns, &caller(ctx), key, size, flags)?;
    Ok(id as u64)
}

pub fn shmat(ctx: &Ctx, id: i32, addr: u64, flags: u32) -> KResult<u64> {
    let ns = ctx.process().ipc_ns.lock().clone();
    let who = caller(ctx);
    let seg = ns.shm.lock().find(id)?;
    let mut addr = addr;
    if addr & (SHMLBA - 1) != 0 {
        if flags & SHM_RND == 0 {
            return Err(Errno::EINVAL);
        }
        addr &= !(SHMLBA - 1);
        if addr == 0 && flags & SHM_REMAP != 0 {
            return Err(Errno::EINVAL);
        }
    } else if addr == 0 && flags & SHM_REMAP != 0 {
        return Err(Errno::EINVAL);
    }
    let readonly = flags & SHM_RDONLY != 0;
    let want = if readonly { 4 } else { 6 };
    if !who.may(&ns, &seg.meta.lock(), want) {
        return Err(Errno::EACCES);
    }
    let len = seg.size.next_multiple_of(PAGE);
    let mut map_flags = MAP_SHARED;
    if addr != 0 {
        // As `mmap` with MAP_FIXED there.
        if addr < MMAP_MIN {
            return Err(Errno::EPERM);
        }
        let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
        if flags & SHM_REMAP == 0
            && ctx
                .mm()
                .regions()
                .iter()
                .any(|v| v.start < end && addr < v.end)
        {
            return Err(Errno::EINVAL);
        }
        map_flags |= MAP_FIXED;
    }
    let prot = PROT_READ
        | if readonly { 0 } else { PROT_WRITE }
        | if flags & SHM_EXEC != 0 { PROT_EXEC } else { 0 };
    let file = crate::fs::File::new(
        seg.inode.clone(),
        if readonly {
            open::O_RDONLY
        } else {
            open::O_RDWR
        },
    );
    let key = seg.meta.lock().key;
    file.set_path(&alloc::format!("/SYSV{key:08x} (deleted)"));
    let at = super::mem::map_shared(ctx, addr, len, prot, map_flags, Some(&file), 0)?;
    let mut m = seg.meta.lock();
    m.atime = crate::ipc::now_secs();
    m.lpid = who.pid;
    Ok(at)
}

/// `shmdt(addr)`: detaches the segment attached at `addr` (the mappings
/// of it from there on, as `shmat` laid them out).
pub fn shmdt(ctx: &Ctx, addr: u64) -> KResult<u64> {
    if addr & (PAGE - 1) != 0 {
        return Err(Errno::EINVAL);
    }
    let mm = ctx.mm();
    let regions = mm.regions();
    let seg = regions
        .iter()
        .find(|v| v.start == addr && v.kind == Kind::Shared)
        .and_then(|v| v.file.as_ref())
        .filter(|(_, off)| *off == 0)
        .and_then(|(f, _)| shm::segment_of(f))
        .ok_or(Errno::EINVAL)?;
    let end = addr.saturating_add(seg.size.next_multiple_of(PAGE));
    for v in &regions {
        let ours = v.start >= addr
            && v.start < end
            && v.kind == Kind::Shared
            && v.file.as_ref().is_some_and(|(f, off)| {
                core::ptr::addr_eq(Arc::as_ptr(f), Arc::as_ptr(&seg.inode))
                    && *off == v.start - addr
            });
        if ours {
            mm.unmap(v.start, v.end - v.start)?;
        }
    }
    let mut m = seg.meta.lock();
    m.dtime = crate::ipc::now_secs();
    m.lpid = ctx.process().pid;
    Ok(0)
}

pub fn shmctl(ctx: &Ctx, id: i32, cmd: i32, buf: u64) -> KResult<u64> {
    let cmd = ctl_cmd(cmd)?;
    let p = ctx.process();
    let ns = p.ipc_ns.lock().clone();
    let who = caller(ctx);
    let mut table = ns.shm.lock();
    match cmd {
        IPC_INFO => {
            let info = ShmInfo64 {
                shmmax: SHMMAX,
                shmmin: SHMMIN,
                shmmni: SHMMNI as u64,
                shmseg: SHMMNI as u64,
                shmall: SHMALL,
                ..Default::default()
            };
            let max = table.max_index();
            drop(table);
            ctx.mm().write(buf, &info)?;
            Ok(max as u64)
        }
        SHM_INFO => {
            let (used, pages) = table.usage();
            let max = table.max_index();
            drop(table);
            let info = ShmInfo {
                used_ids: used as i32,
                shm_tot: pages,
                shm_rss: pages,
                ..Default::default()
            };
            ctx.mm().write(buf, &info)?;
            Ok(max as u64)
        }
        SHM_STAT | SHM_STAT_ANY => {
            if id < 0 {
                return Err(Errno::EINVAL);
            }
            let seg = table.at_index(id as u32)?;
            drop(table);
            if cmd == SHM_STAT && !who.may(&ns, &seg.meta.lock(), 4) {
                return Err(Errno::EACCES);
            }
            ctx.mm().write(buf, &shm::stat(&seg, &who, &p.pid_ns))?;
            Ok(seg.id as u64)
        }
        IPC_STAT => {
            let seg = table.find(id)?;
            drop(table);
            if !who.may(&ns, &seg.meta.lock(), 4) {
                return Err(Errno::EACCES);
            }
            ctx.mm().write(buf, &shm::stat(&seg, &who, &p.pid_ns))?;
            Ok(0)
        }
        IPC_SET => {
            let new: ShmidDs = ctx.mm().read(buf)?;
            let seg = table.find(id)?;
            drop(table);
            if !who.owns(&ns, &seg.meta.lock()) {
                return Err(Errno::EPERM);
            }
            let mut m = seg.meta.lock();
            m.perm.set_from(&new.perm, &who)?;
            m.ctime = crate::ipc::now_secs();
            Ok(0)
        }
        IPC_RMID => {
            let seg = table.find(id)?;
            if !who.owns(&ns, &seg.meta.lock()) {
                return Err(Errno::EPERM);
            }
            table.remove(&seg);
            Ok(0)
        }
        SHM_LOCK | SHM_UNLOCK => {
            let seg = table.find(id)?;
            drop(table);
            if !who.owns(&ns, &seg.meta.lock()) {
                return Err(Errno::EPERM);
            }
            let mut m = seg.meta.lock();
            if cmd == SHM_LOCK {
                m.mode |= SHM_LOCKED;
            } else {
                m.mode &= !SHM_LOCKED;
            }
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

// ---- semaphores ----

pub fn semget(ctx: &Ctx, key: i32, nsems: i32, flags: u32) -> KResult<u64> {
    let ns = ctx.process().ipc_ns.lock().clone();
    let id = ns.sem.lock().get(&ns, &caller(ctx), key, nsems, flags)?;
    Ok(id as u64)
}

/// `semtimedop` (and `semop`, with no timeout): the timeout is relative.
pub fn semtimedop(ctx: &Ctx, id: i32, sops: u64, nsops: u64, timeout: u64) -> KResult<u64> {
    if nsops < 1 || id < 0 {
        return Err(Errno::EINVAL);
    }
    if nsops > SEMOPM as u64 {
        return Err(Errno::E2BIG);
    }
    let mut ops = vec![SemBuf::default(); nsops as usize];
    for (i, op) in ops.iter_mut().enumerate() {
        *op = ctx
            .mm()
            .read(sops + i as u64 * size_of::<SemBuf>() as u64)?;
    }
    let deadline = if timeout != 0 {
        let t: Timespec = ctx.mm().read(timeout)?;
        if t.tv_sec < 0 || !(0..1_000_000_000).contains(&t.tv_nsec) {
            return Err(Errno::EINVAL);
        }
        let ns = (t.tv_sec as u64)
            .saturating_mul(crate::time::NS_PER_SEC)
            .saturating_add(t.tv_nsec as u64);
        Some(crate::time::monotonic_ns().saturating_add(ns))
    } else {
        None
    };
    let p = ctx.process();
    let ns = p.ipc_ns.lock().clone();
    let set = ns.sem.lock().find(id)?;
    let max = ops.iter().map(|o| o.num as usize).max().unwrap_or(0);
    if max >= set.nsems {
        return Err(Errno::EFBIG);
    }
    let alter = ops.iter().any(|o| o.op != 0);
    if !caller(ctx).may(&ns, &set.perm(), if alter { 2 } else { 4 }) {
        return Err(Errno::EACCES);
    }
    let undo = p.sem_undo.lock().clone();
    sem::semop(&set, &ops, &undo, p.pid, deadline)?;
    Ok(0)
}

pub fn semctl(ctx: &Ctx, id: i32, num: i32, cmd: i32, arg: u64) -> KResult<u64> {
    let cmd = ctl_cmd(cmd)?;
    let p = ctx.process();
    let ns = p.ipc_ns.lock().clone();
    let who = caller(ctx);
    match cmd {
        IPC_INFO | SEM_INFO => {
            let t = ns.sem.lock();
            let info = sem::info((cmd == SEM_INFO).then(|| t.usage()));
            let max = t.max_index();
            drop(t);
            ctx.mm().write(arg, &info)?;
            return Ok(max as u64);
        }
        SEM_STAT | SEM_STAT_ANY => {
            if id < 0 {
                return Err(Errno::EINVAL);
            }
            let set = ns.sem.lock().at_index(id as u32)?;
            if cmd == SEM_STAT && !who.may(&ns, &set.perm(), 4) {
                return Err(Errno::EACCES);
            }
            ctx.mm().write(arg, &sem::stat(&set, &who))?;
            return Ok(set.id as u64);
        }
        _ => {}
    }
    if id < 0 {
        return Err(Errno::EINVAL);
    }
    if cmd == SETVAL && !(0..=SEMVMX).contains(&(arg as i32)) {
        return Err(Errno::ERANGE);
    }
    let mut table = ns.sem.lock();
    let set = table.find(id)?;
    if cmd == IPC_RMID || cmd == IPC_SET {
        let new: Option<SemidDs> = if cmd == IPC_SET {
            Some(ctx.mm().read(arg)?)
        } else {
            None
        };
        if !who.owns(&ns, &set.perm()) {
            return Err(Errno::EPERM);
        }
        match new {
            None => table.remove(&set),
            Some(new) => {
                let mut st = set.state.lock();
                st.perm.set_from(&new.perm, &who)?;
                st.ctime = crate::ipc::now_secs();
            }
        }
        return Ok(0);
    }
    drop(table);
    let known = matches!(
        cmd,
        IPC_STAT | GETPID | GETVAL | GETALL | GETNCNT | GETZCNT | SETVAL | SETALL
    );
    if !known {
        return Err(Errno::EINVAL);
    }
    let want = if matches!(cmd, SETVAL | SETALL) { 2 } else { 4 };
    if !who.may(&ns, &set.perm(), want) {
        return Err(Errno::EACCES);
    }
    let index = || -> KResult<usize> {
        if num < 0 || num as usize >= set.nsems {
            return Err(Errno::EINVAL);
        }
        Ok(num as usize)
    };
    match cmd {
        IPC_STAT => {
            ctx.mm().write(arg, &sem::stat(&set, &who))?;
            Ok(0)
        }
        GETALL => {
            let vals: Vec<u8> = set
                .state
                .lock()
                .sems
                .iter()
                .flat_map(|s| (s.val as u16).to_ne_bytes())
                .collect();
            ctx.mm().copy_to(arg, &vals)?;
            Ok(0)
        }
        SETALL => {
            let mut raw = vec![0u8; set.nsems * 2];
            ctx.mm().copy_from(arg, &mut raw)?;
            let vals: Vec<u16> = raw
                .chunks(2)
                .map(|c| u16::from_ne_bytes([c[0], c[1]]))
                .collect();
            if vals.iter().any(|&v| v as i32 > SEMVMX) {
                return Err(Errno::ERANGE);
            }
            set.set_all(&vals, p.pid);
            Ok(0)
        }
        SETVAL => {
            set.set_value(index()?, arg as i32, p.pid);
            Ok(0)
        }
        _ => {
            let i = index()?;
            let s = set.state.lock().sems[i];
            Ok(match cmd {
                GETVAL => s.val as u64,
                GETPID => p.pid_ns.nr(s.pid) as u64,
                GETNCNT => s.ncnt as u64,
                _ => s.zcnt as u64,
            })
        }
    }
}

// ---- message queues ----

pub fn msgget(ctx: &Ctx, key: i32, flags: u32) -> KResult<u64> {
    let ns = ctx.process().ipc_ns.lock().clone();
    let id = ns.msg.lock().get(&ns, &caller(ctx), key, flags)?;
    Ok(id as u64)
}

pub fn msgsnd(ctx: &Ctx, id: i32, msgp: u64, size: u64, flags: u32) -> KResult<u64> {
    let mtype: i64 = ctx.mm().read(msgp)?;
    if size > MSGMAX || (size as i64) < 0 || id < 0 {
        return Err(Errno::EINVAL);
    }
    if mtype < 1 {
        return Err(Errno::EINVAL);
    }
    let mut data = vec![0u8; size as usize];
    ctx.mm().copy_from(msgp + 8, &mut data)?;
    let p = ctx.process();
    let ns = p.ipc_ns.lock().clone();
    let q = ns.msg.lock().find(id)?;
    if !caller(ctx).may(&ns, &q.perm(), 2) {
        return Err(Errno::EACCES);
    }
    q.send(mtype, data, flags, p.pid)?;
    Ok(0)
}

pub fn msgrcv(ctx: &Ctx, id: i32, msgp: u64, size: u64, msgtyp: i64, flags: u32) -> KResult<u64> {
    if id < 0 || (size as i64) < 0 {
        return Err(Errno::EINVAL);
    }
    if flags & MSG_COPY != 0 && (flags & MSG_EXCEPT != 0 || flags & IPC_NOWAIT == 0) {
        return Err(Errno::EINVAL);
    }
    let p = ctx.process();
    let ns = p.ipc_ns.lock().clone();
    let q = ns.msg.lock().find(id)?;
    if !caller(ctx).may(&ns, &q.perm(), 4) {
        return Err(Errno::EACCES);
    }
    let m = q.receive(size as usize, msgtyp, flags, p.pid)?;
    ctx.mm().write(msgp, &m.mtype)?;
    ctx.mm().copy_to(msgp + 8, &m.data)?;
    Ok(m.data.len() as u64)
}

pub fn msgctl(ctx: &Ctx, id: i32, cmd: i32, buf: u64) -> KResult<u64> {
    let cmd = ctl_cmd(cmd)?;
    let p = ctx.process();
    let ns = p.ipc_ns.lock().clone();
    let who = caller(ctx);
    let mut table = ns.msg.lock();
    match cmd {
        IPC_INFO | MSG_INFO => {
            let info = msg::info((cmd == MSG_INFO).then(|| table.usage()));
            let max = table.max_index();
            drop(table);
            ctx.mm().write(buf, &info)?;
            Ok(max as u64)
        }
        MSG_STAT | MSG_STAT_ANY => {
            if id < 0 {
                return Err(Errno::EINVAL);
            }
            let q = table.at_index(id as u32)?;
            drop(table);
            if cmd == MSG_STAT && !who.may(&ns, &q.perm(), 4) {
                return Err(Errno::EACCES);
            }
            ctx.mm().write(buf, &msg::stat(&q, &who, &p.pid_ns))?;
            Ok(q.id as u64)
        }
        IPC_STAT => {
            let q = table.find(id)?;
            drop(table);
            if !who.may(&ns, &q.perm(), 4) {
                return Err(Errno::EACCES);
            }
            ctx.mm().write(buf, &msg::stat(&q, &who, &p.pid_ns))?;
            Ok(0)
        }
        IPC_SET => {
            let new: MsqidDs = ctx.mm().read(buf)?;
            let q = table.find(id)?;
            drop(table);
            if !who.owns(&ns, &q.perm()) {
                return Err(Errno::EPERM);
            }
            // More than the default needs CAP_SYS_RESOURCE (in the
            // initial user namespace).
            if new.qbytes > MSGMNB
                && !Arc::ptr_eq(&who.user_ns, &crate::proc::ns::UserNs::initial())
            {
                return Err(Errno::EPERM);
            }
            {
                let mut st = q.state.lock();
                st.perm.set_from(&new.perm, &who)?;
                st.ctime = crate::ipc::now_secs();
            }
            q.set_qbytes(new.qbytes);
            Ok(0)
        }
        IPC_RMID => {
            let q = table.find(id)?;
            if !who.owns(&ns, &q.perm()) {
                return Err(Errno::EPERM);
            }
            table.remove(&q);
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}
