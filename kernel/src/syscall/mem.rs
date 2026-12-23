//! Memory system calls: mmap, munmap, mprotect, mremap.

use super::Ctx;
use crate::abi::mman::*;
use crate::abi::{Errno, KResult};
use crate::fs::FileType;
use crate::mm::PAGE_SIZE;
use crate::mm::vm::{Advice, Kind, MMAP_MIN, OnFork, USER_END};
use alloc::vec::Vec;

const MAP_TYPE: u32 = 0x0f;
const MAP_SHARED_VALIDATE: u32 = 0x03;

pub fn mmap(
    ctx: &Ctx,
    addr: u64,
    len: u64,
    prot: u32,
    flags: u32,
    fd: i32,
    off: u64,
) -> KResult<u64> {
    if len == 0 || !off.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    match flags & MAP_TYPE {
        MAP_PRIVATE | MAP_SHARED | MAP_SHARED_VALIDATE => {}
        _ => return Err(Errno::EINVAL),
    }
    let len = len
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(Errno::ENOMEM)?;
    if len > USER_END {
        return Err(Errno::ENOMEM);
    }
    let anonymous = flags & MAP_ANONYMOUS != 0;
    let file = if anonymous {
        None
    } else {
        let f = ctx.process().files.lock().get(fd)?;
        // Devices (DRM buffers) and io_uring map their own memory, only
        // when shared.
        let device_memory =
            flags & MAP_TYPE != MAP_PRIVATE && f.inode.mmap_frames(off, 0).is_some();
        match f.inode.file_type() {
            _ if device_memory => {}
            FileType::Regular => {}
            FileType::Directory
            | FileType::Fifo
            | FileType::Symlink
            | FileType::BlockDevice
            | FileType::Socket => {
                return Err(Errno::ENODEV);
            }
            // Device memory (/dev/zero is the common case): anonymous.
            FileType::CharDevice => {}
        }
        if !f.readable() {
            return Err(Errno::EACCES);
        }
        if flags & MAP_TYPE != MAP_PRIVATE && prot & PROT_WRITE != 0 && !f.writable() {
            return Err(Errno::EACCES);
        }
        (f.inode.file_type() == FileType::Regular || device_memory).then_some(f)
    };
    let mm = ctx.mm();
    if flags & MAP_TYPE != MAP_PRIVATE {
        return map_shared(ctx, addr, len, prot, flags, file.as_deref(), off);
    }
    let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
    let start = if fixed {
        if !addr.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        if addr < MMAP_MIN {
            return Err(Errno::EPERM);
        }
        addr
    } else {
        // A hint is used if that range is free.
        let hint = addr & !(PAGE_SIZE - 1);
        if hint >= MMAP_MIN
            && hint.checked_add(len).is_some_and(|e| e <= mm.user_end())
            && mm.map(hint, len, prot, Kind::Anon, false).is_ok()
        {
            return fill(ctx, hint, len, file.as_deref(), off);
        }
        let start = mm.map_anywhere(len, prot, Kind::Anon)?;
        return fill(ctx, start, len, file.as_deref(), off);
    };
    let replace = flags & MAP_FIXED_NOREPLACE == 0;
    mm.map(start, len, prot, Kind::Anon, replace)?;
    fill(ctx, start, len, file.as_deref(), off)
}

/// `MAP_SHARED`: the file's page-cache pages, or (anonymous) fresh pages
/// that `fork` shares rather than copies.
pub(super) fn map_shared(
    ctx: &Ctx,
    addr: u64,
    len: u64,
    prot: u32,
    flags: u32,
    file: Option<&crate::fs::File>,
    off: u64,
) -> KResult<u64> {
    let mm = ctx.mm();
    let start = if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
        if !addr.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        if addr < MMAP_MIN {
            return Err(Errno::EPERM);
        }
        mm.map(
            addr,
            len,
            prot,
            Kind::Shared,
            flags & MAP_FIXED_NOREPLACE == 0,
        )?;
        addr
    } else {
        mm.map_anywhere(len, prot, Kind::Shared)?
    };
    let pages = len / PAGE_SIZE;
    let mut frames = Vec::with_capacity(pages as usize);
    let result = (|| -> KResult<()> {
        match file {
            Some(f) if f.inode.mmap_frames(off, 0).is_some() => {
                frames = f.inode.mmap_frames(off, pages).unwrap()?;
                mm.map_shared(start, &frames)
            }
            Some(f) => {
                let cache = crate::fs::pagecache::get(&f.inode);
                if prot & PROT_WRITE != 0 {
                    cache.mark_writable();
                }
                // `page` hands out a reference each; the mappings take
                // their own.
                let r = (0..pages)
                    .try_for_each(|i| cache.page(off / PAGE_SIZE + i).map(|p| frames.push(p)))
                    .and_then(|()| {
                        mm.set_file(start, f.inode.clone(), off, f.path());
                        mm.map_shared(start, &frames)
                    });
                for &p in &frames {
                    crate::mm::frame::free(p);
                }
                r
            }
            None => {
                for _ in 0..pages {
                    frames.push(crate::mm::frame::alloc_zeroed().ok_or(Errno::ENOMEM)?);
                }
                let r = mm.map_shared(start, &frames);
                // The mappings hold the only references now.
                for &p in &frames {
                    crate::mm::frame::free(p);
                }
                r
            }
        }
    })();
    if let Err(e) = result {
        let _ = mm.unmap(start, len);
        return Err(e);
    }
    Ok(start)
}

/// A fresh private mapping of a file: its pages fault in from the file's
/// page cache, shared copy-on-write until written.
fn fill(
    ctx: &Ctx,
    start: u64,
    _len: u64,
    file: Option<&crate::fs::File>,
    off: u64,
) -> KResult<u64> {
    if let Some(f) = file {
        ctx.mm().set_file(start, f.inode.clone(), off, f.path());
    }
    Ok(start)
}

pub fn munmap(ctx: &Ctx, addr: u64, len: u64) -> KResult<u64> {
    let shared = ctx
        .mm()
        .regions()
        .iter()
        .any(|v| v.kind == Kind::Shared && v.start < addr.saturating_add(len) && addr < v.end);
    ctx.mm().unmap(addr, len)?;
    if shared {
        crate::fs::pagecache::sync_all();
    }
    Ok(0)
}

/// `mlock`, `mlock2` and `munlock`: there is no swap, so memory is always
/// resident; only Linux's argument checks remain (ENOMEM for a range not
/// all mapped, EINVAL for unknown flags).
pub fn mlock(ctx: &Ctx, addr: u64, len: u64, flags: u64) -> KResult<u64> {
    const MLOCK_ONFAULT: u64 = 1;
    if flags & !MLOCK_ONFAULT != 0 {
        return Err(Errno::EINVAL);
    }
    if len != 0 && !ctx.mm().covers(addr, len) {
        return Err(Errno::ENOMEM);
    }
    Ok(0)
}

/// `mincore`: every page a program mapped counts as in memory. (Mesa asks
/// whether an address is mapped at all with it: ENOMEM if not.)
pub fn mincore(ctx: &Ctx, addr: u64, len: u64, vec: u64) -> KResult<u64> {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    if len != 0 && !ctx.mm().covers(addr, len) {
        return Err(Errno::ENOMEM);
    }
    let ones = [1u8; 256];
    let mut left = len.div_ceil(PAGE_SIZE);
    let mut to = vec;
    while left > 0 {
        let n = left.min(ones.len() as u64);
        ctx.mm().copy_to(to, &ones[..n as usize])?;
        (to, left) = (to + n, left - n);
    }
    Ok(0)
}

/// `madvise`. Advice about speed changes nothing here; what changes the
/// memory a program sees is done.
pub fn madvise(ctx: &Ctx, addr: u64, len: u64, advice: u32) -> KResult<u64> {
    let advice = match advice {
        4 | 24 => Advice::DontNeed, // MADV_DONTNEED, MADV_DONTNEED_LOCKED
        8 => Advice::Free,
        10 => Advice::Fork(OnFork::Skip),      // MADV_DONTFORK
        18 => Advice::Fork(OnFork::Wipe),      // MADV_WIPEONFORK
        11 | 19 => Advice::Fork(OnFork::Copy), // MADV_DOFORK, MADV_KEEPONFORK
        // NORMAL, RANDOM, SEQUENTIAL, WILLNEED, (UN)MERGEABLE, (NO)HUGEPAGE,
        // DONTDUMP, DODUMP, COLD, PAGEOUT.
        0..=3 | 12..=17 | 20 | 21 => Advice::Hint,
        // REMOVE, POPULATE_READ, POPULATE_WRITE, COLLAPSE: as a kernel
        // without them, so that programs do it another way.
        _ => return Err(Errno::EINVAL),
    };
    ctx.mm().advise(addr, len, advice)?;
    Ok(0)
}

/// `mlockall`: MCL_CURRENT, MCL_FUTURE, and MCL_ONFAULT with one of them.
pub fn mlockall(flags: u64) -> KResult<u64> {
    const MCL_CURRENT: u64 = 1;
    const MCL_FUTURE: u64 = 2;
    const MCL_ONFAULT: u64 = 4;
    if flags == 0 || flags & !(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) != 0 || flags == MCL_ONFAULT
    {
        return Err(Errno::EINVAL);
    }
    Ok(0)
}

pub fn mprotect(ctx: &Ctx, addr: u64, len: u64, prot: u32) -> KResult<u64> {
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if len == 0 {
        return if addr.is_multiple_of(PAGE_SIZE) {
            Ok(0)
        } else {
            Err(Errno::EINVAL)
        };
    }
    ctx.mm().protect(addr, len, prot)?;
    Ok(0)
}

/// `mremap(old, old_len, new_len, flags)`: shrinks, grows or (with
/// MREMAP_MAYMOVE) moves a mapping. A grown shared file mapping shows more
/// of the file (Wayland compositors grow clients' wl_shm pools this way).
pub fn mremap(ctx: &Ctx, old: u64, old_len: u64, new_len: u64, flags: u32) -> KResult<u64> {
    const MREMAP_MAYMOVE: u32 = 1;
    if flags & !MREMAP_MAYMOVE != 0 {
        return Err(Errno::EINVAL);
    }
    let mm = ctx.mm();
    let (addr, tail) = mm.remap(old, old_len, new_len, flags & MREMAP_MAYMOVE != 0)?;
    if let Some((start, inode, off)) = tail {
        let end = addr + new_len.next_multiple_of(PAGE_SIZE);
        let cache = crate::fs::pagecache::get(&inode);
        cache.mark_writable();
        let mut frames = Vec::new();
        let r = (0..(end - start) / PAGE_SIZE)
            .try_for_each(|i| cache.page(off / PAGE_SIZE + i).map(|p| frames.push(p)))
            .and_then(|()| mm.map_shared(start, &frames));
        for &p in &frames {
            crate::mm::frame::free(p);
        }
        r?;
    }
    Ok(addr)
}
