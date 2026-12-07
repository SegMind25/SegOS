//! Who may do what to a file: Linux's generic_permission and the checks
//! built on it (sticky directories, owners, set-group-ID inheritance).
//!
//! The mode bits that apply are the owner's when the caller's file-system
//! uid owns the inode, the group's when its file-system gid or one of its
//! supplementary groups is the inode's group, the others' otherwise.
//! CAP_DAC_OVERRIDE allows everything but executing a file with no execute
//! bit at all; CAP_DAC_READ_SEARCH allows reading files and searching
//! directories. Both count only when the inode's owner and group are
//! mapped in the caller's user namespace. Kernel threads may do anything.

use super::{FileType, Inode};
use crate::abi::{Errno, KResult};
use crate::proc::UserThread;
use crate::proc::cred::{self, Creds};
use crate::proc::ns::Ids;

pub const MAY_EXEC: u32 = 1;
pub const MAY_WRITE: u32 = 2;
pub const MAY_READ: u32 = 4;

const S_ISUID: u32 = 0o4000;
const S_ISGID: u32 = 0o2000;
const S_ISVTX: u32 = 0o1000;

/// Runs `f` with the calling user thread, or returns `kernel` on a kernel
/// thread.
fn with_caller<T>(kernel: T, f: impl FnOnce(&UserThread) -> T) -> T {
    match crate::task::try_current() {
        Some(t) => match t.user() {
            Some(u) => f(u),
            None => kernel,
        },
        None => kernel,
    }
}

/// The caller's file-system uid and gid (root's on a kernel thread).
pub fn fs_ids() -> (u32, u32) {
    with_caller((0, 0), |u| {
        let c = u.creds.lock();
        (c.fsuid, c.fsgid)
    })
}

/// Whether capability `cap`, from the effective set `eff`, applies to an
/// inode owned by `uid`/`gid`: both must be mapped in `u`'s namespace.
fn cap_over(u: &UserThread, eff: u64, uid: u32, gid: u32, cap: u32) -> bool {
    if eff & cred::bit(cap) == 0 {
        return false;
    }
    let ns = u.process.user_ns.lock().clone();
    ns.inside(Ids::Uid, uid).is_some() && ns.inside(Ids::Gid, gid).is_some()
}

/// generic_permission for `mask` (MAY_*), with ids `c` and effective
/// capabilities `eff`.
pub fn check_as(u: &UserThread, c: &Creds, eff: u64, inode: &dyn Inode, mask: u32) -> KResult<()> {
    let mode = inode.perm();
    let (uid, gid) = inode.owner();
    let bits = if c.fsuid == uid {
        mode >> 6
    } else if c.in_group(gid) {
        mode >> 3
    } else {
        mode
    } & 7;
    if mask & !bits == 0 {
        return Ok(());
    }
    let dir = inode.file_type() == FileType::Directory;
    if (mask & MAY_EXEC == 0 || dir || mode & 0o111 != 0)
        && cap_over(u, eff, uid, gid, cred::CAP_DAC_OVERRIDE)
    {
        return Ok(());
    }
    let read_search = if dir { MAY_READ | MAY_EXEC } else { MAY_READ };
    if mask & !read_search == 0 && cap_over(u, eff, uid, gid, cred::CAP_DAC_READ_SEARCH) {
        return Ok(());
    }
    Err(Errno::EACCES)
}

/// Whether the caller may access `inode` for `mask` (MAY_*): EACCES if
/// not.
pub fn permission(inode: &dyn Inode, mask: u32) -> KResult<()> {
    with_caller(Ok(()), |u| {
        let c = u.creds.lock().clone();
        let eff = u.caps.lock().effective;
        check_as(u, &c, eff, inode, mask)
    })
}

/// access(2)'s check: with the real uid and gid, and the capabilities
/// root would have (all permitted ones when the real uid is root in the
/// caller's namespace, none otherwise), unless `effective` (AT_EACCESS).
pub fn access(inode: &dyn Inode, mask: u32, effective: bool) -> KResult<()> {
    if effective {
        return permission(inode, mask);
    }
    with_caller(Ok(()), |u| {
        let c = u.creds.lock().real();
        let caps = *u.caps.lock();
        let root = cred::root_uid(&u.process.user_ns.lock());
        let eff = if caps.securebits & cred::SECURE_NO_SETUID_FIXUP != 0 {
            caps.effective
        } else if Some(c.uid) == root {
            caps.permitted
        } else {
            0
        };
        check_as(u, &c, eff, inode, mask)
    })
}

/// Whether the caller owns `inode` or has CAP_FOWNER over it (chmod,
/// utimes with explicit times, sticky-directory deletes): EPERM if not.
pub fn owner_or_capable(inode: &dyn Inode) -> KResult<()> {
    with_caller(Ok(()), |u| {
        let (uid, gid) = inode.owner();
        let eff = u.caps.lock().effective;
        if u.creds.lock().fsuid == uid || cap_over(u, eff, uid, gid, cred::CAP_FOWNER) {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    })
}

/// Creating or removing a name in `dir`: write and search permission.
pub fn may_change_dir(dir: &dyn Inode) -> KResult<()> {
    permission(dir, MAY_WRITE | MAY_EXEC)
}

/// Removing (or renaming away) `victim` from `dir`: write and search
/// permission on `dir` and, when `dir` is sticky, owning `dir` or
/// `victim` (or CAP_FOWNER).
pub fn may_delete(dir: &dyn Inode, victim: &dyn Inode) -> KResult<()> {
    may_change_dir(dir)?;
    if dir.perm() & S_ISVTX == 0 {
        return Ok(());
    }
    with_caller(Ok(()), |u| {
        let fsuid = u.creds.lock().fsuid;
        if fsuid == dir.owner().0 || fsuid == victim.owner().0 {
            return Ok(());
        }
        let (uid, gid) = victim.owner();
        let eff = u.caps.lock().effective;
        if cap_over(u, eff, uid, gid, cred::CAP_FOWNER) {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    })
}

/// Gives a new inode, just created in `dir`, its owner: the caller's
/// file-system uid, and its file-system gid, or `dir`'s group when `dir`
/// is set-group-ID (a new directory then is too).
pub fn init_owner(dir: &dyn Inode, inode: &dyn Inode) {
    let (uid, mut gid) = fs_ids();
    let sgid_dir = dir.perm() & S_ISGID != 0;
    if sgid_dir {
        gid = dir.owner().1;
    }
    if inode.owner() != (uid, gid) {
        let _ = inode.set_owner(uid, gid);
    }
    if sgid_dir && inode.file_type() == FileType::Directory {
        let _ = inode.set_perm(inode.perm() | S_ISGID);
    }
}

/// chmod: the caller must own the file (or have CAP_FOWNER); without
/// CAP_FSETID, the set-group-ID bit goes when the caller is not in the
/// file's group. Returns the permission bits to store.
pub fn chmod_bits(inode: &dyn Inode, perm: u32) -> KResult<u32> {
    owner_or_capable(inode)?;
    Ok(with_caller(perm, |u| {
        let (uid, gid) = inode.owner();
        let eff = u.caps.lock().effective;
        if perm & S_ISGID != 0
            && !u.creds.lock().in_egroup(gid)
            && !cap_over(u, eff, uid, gid, cred::CAP_FSETID)
        {
            perm & !S_ISGID
        } else {
            perm
        }
    }))
}

/// chown: changing the owner needs CAP_CHOWN; the owner may change the
/// group to one of its own groups. Kernel ids, u32::MAX: unchanged.
/// Returns the new owner and group (see `bits_after_chown` for what
/// happens to the set-id bits).
pub fn chown(inode: &dyn Inode, uid: u32, gid: u32) -> KResult<(u32, u32)> {
    let (ouid, ogid) = inode.owner();
    let nuid = if uid == u32::MAX { ouid } else { uid };
    let ngid = if gid == u32::MAX { ogid } else { gid };
    with_caller(Ok(()), |u| {
        let c = u.creds.lock().clone();
        let eff = u.caps.lock().effective;
        let chown_cap = cap_over(u, eff, ouid, ogid, cred::CAP_CHOWN);
        // Linux's chown_ok and chgrp_ok: an id left alone (-1) needs
        // nothing; the owner may "change" its uid to itself and its gid to
        // one of its groups.
        let owner = c.fsuid == ouid;
        let uid_ok = uid == u32::MAX || owner && nuid == ouid || chown_cap;
        let gid_ok = gid == u32::MAX || owner && (ngid == ogid || c.in_egroup(ngid)) || chown_cap;
        if uid_ok && gid_ok {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    })?;
    Ok((nuid, ngid))
}

/// The permission bits after a chown of a non-directory: set-user-ID
/// goes, and set-group-ID when group execute is set.
pub fn bits_after_chown(inode: &dyn Inode) -> Option<u32> {
    let perm = inode.perm();
    if inode.file_type() == FileType::Directory {
        return None;
    }
    let mut new = perm & !S_ISUID;
    if perm & 0o010 != 0 {
        new &= !S_ISGID;
    }
    (new != perm).then_some(new)
}

/// A hard link to `inode` by someone who does not own it: only to a
/// regular file they may read and write, without set-user-ID (or
/// set-group-ID with group execute) bits (Linux's protected_hardlinks,
/// on by default), or with CAP_FOWNER.
pub fn may_link(inode: &dyn Inode) -> KResult<()> {
    if owner_or_capable(inode).is_ok() {
        return Ok(());
    }
    let mode = inode.perm();
    let setid = mode & S_ISUID != 0 || mode & (S_ISGID | 0o010) == S_ISGID | 0o010;
    if inode.file_type() == FileType::Regular
        && !setid
        && permission(inode, MAY_READ | MAY_WRITE).is_ok()
    {
        return Ok(());
    }
    Err(Errno::EPERM)
}
