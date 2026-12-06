//! System V shared memory: `shmget`, `shmat`, `shmdt` and `shmctl`, in
//! the caller's IPC namespace (the segments themselves: `crate::ipc`).

use super::Ctx;
use crate::abi::mman::{MAP_FIXED, MAP_SHARED, PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::abi::{Errno, KResult, open};
use crate::ipc::{
    self, Caller, SHM_LOCKED, SHMALL, SHMMAX, SHMMIN, SHMMNI, ShmInfo, ShmInfo64, ShmidDs,
};
use crate::mm::vm::{Kind, MMAP_MIN};
use crate::proc::ns::Ids;
use alloc::sync::Arc;

const PAGE: u64 = 4096;
/// `SHMLBA` on x86: attach addresses are page-aligned.
const SHMLBA: u64 = PAGE;

const SHM_RDONLY: u32 = 0o10000;
const SHM_RND: u32 = 0o20000;
const SHM_REMAP: u32 = 0o40000;
const SHM_EXEC: u32 = 0o100000;

const IPC_RMID: i32 = 0;
const IPC_SET: i32 = 1;
const IPC_STAT: i32 = 2;
const IPC_INFO: i32 = 3;
const SHM_LOCK: i32 = 11;
const SHM_UNLOCK: i32 = 12;
const SHM_STAT: i32 = 13;
const SHM_INFO: i32 = 14;
const SHM_STAT_ANY: i32 = 15;
/// Set by C libraries that ask for the 64-bit structures (the only kind
/// x86-64 has).
const IPC_64: i32 = 0x100;

fn caller(ctx: &Ctx) -> Caller {
    let p = ctx.process();
    Caller {
        user_ns: p.user_ns.lock().clone(),
        pid: p.pid,
    }
}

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
    m.atime = ipc::now_secs();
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
        .and_then(|(f, _)| ipc::segment_of(f))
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
    m.dtime = ipc::now_secs();
    m.lpid = ctx.process().pid;
    Ok(0)
}

pub fn shmctl(ctx: &Ctx, id: i32, cmd: i32, buf: u64) -> KResult<u64> {
    if cmd < 0 {
        return Err(Errno::EINVAL);
    }
    let cmd = cmd & !IPC_64;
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
            ctx.mm().write(buf, &ipc::stat(&seg, &who, &p.pid_ns))?;
            Ok(seg.id as u64)
        }
        IPC_STAT => {
            let seg = table.find(id)?;
            drop(table);
            if !who.may(&ns, &seg.meta.lock(), 4) {
                return Err(Errno::EACCES);
            }
            ctx.mm().write(buf, &ipc::stat(&seg, &who, &p.pid_ns))?;
            Ok(0)
        }
        IPC_SET => {
            let new: ShmidDs = ctx.mm().read(buf)?;
            let seg = table.find(id)?;
            drop(table);
            if !who.owns(&ns, &seg.meta.lock()) {
                return Err(Errno::EPERM);
            }
            let uid = who
                .user_ns
                .to_kernel(Ids::Uid, new.perm.uid)
                .ok_or(Errno::EINVAL)?;
            let gid = who
                .user_ns
                .to_kernel(Ids::Gid, new.perm.gid)
                .ok_or(Errno::EINVAL)?;
            let mut m = seg.meta.lock();
            m.uid = uid;
            m.gid = gid;
            m.mode = (m.mode & !0o777) | (new.perm.mode & 0o777);
            m.ctime = ipc::now_secs();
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
