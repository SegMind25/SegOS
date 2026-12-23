//! File and directory system calls.

use super::{Ctx, path_arg};
use crate::abi::open::*;
use crate::abi::{
    AT_EMPTY_PATH, AT_FDCWD, AT_REMOVEDIR, AT_SYMLINK_NOFOLLOW, Errno, Iovec, KResult,
};
use crate::fs::event;
use crate::fs::event::in_mask::*;
use crate::fs::perm::{self, MAY_EXEC, MAY_READ, MAY_WRITE};
use crate::fs::pipe::PipeEnd;
use crate::fs::{self, File, FileType, Inode, poll as pollbits};
use crate::proc::landlock as ll;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

/// How much of a read or write goes through one kernel buffer.
const IO_CHUNK: u64 = 1 << 20;
/// Linux's MAX_RW_COUNT: the most one call transfers.
const IO_MAX: u64 = 0x7fff_f000;
/// Linux's UIO_MAXIOV.
const IOV_MAX: u64 = 1024;

fn file(ctx: &Ctx, fd: i32) -> KResult<Arc<File>> {
    ctx.process().files.lock().get(fd)
}

/// The directory entry (directory, name) that is `inode`, found from
/// `path` (as given, from `dirfd`), if it still is.
fn entry_of(
    ctx: &Ctx,
    dirfd: i32,
    path: &str,
    inode: &Arc<dyn Inode>,
) -> Option<(Arc<dyn Inode>, alloc::string::String)> {
    let base = dir_of(ctx, dirfd, path).ok()?;
    let (dir, name) = fs::lookup_parent(&base, path).ok()?;
    let found = dir.lookup(&name).ok()?;
    (found.dev() == inode.dev() && found.ino() == inode.ino()).then_some((dir, name))
}

/// inotify: `mask` about `inode`, for the watches on it and on the
/// directory `path` (from `dirfd`) shows it in.
fn notify_path(ctx: &Ctx, dirfd: i32, path: &str, inode: &Arc<dyn Inode>, mask: u32) {
    if !event::watching() {
        return;
    }
    let entry = entry_of(ctx, dirfd, path, inode);
    let dir = entry.as_ref().map(|(d, n)| (d, n.as_str()));
    event::notify(Some(inode), dir, mask, 0, false);
}

/// inotify: `mask` about the file open as `f` (its directory found by the
/// path it was opened by).
fn notify_file(ctx: &Ctx, f: &File, mask: u32) {
    if !event::watching() || f.inode.anon_name().is_some() || f.quiet.load(Ordering::Relaxed) {
        return;
    }
    match f.path() {
        Some(p) => notify_path(ctx, AT_FDCWD, &p, &f.inode, mask),
        None => event::notify(Some(&f.inode), None, mask, 0, false),
    }
}

/// fanotify: the permission marks' verdict on `mask` (FAN_OPEN_PERM,
/// FAN_ACCESS_PERM, FAN_OPEN_EXEC_PERM) for `inode`, known by `path`.
pub(super) fn fan_permission(
    ctx: &Ctx,
    inode: &Arc<dyn Inode>,
    path: Option<&str>,
    mask: u64,
) -> KResult<()> {
    if !event::watching() || inode.anon_name().is_some() {
        return Ok(());
    }
    let entry = path.and_then(|p| entry_of(ctx, AT_FDCWD, p, inode));
    let object = event::FanObject {
        inode: inode.clone(),
        path: path.map(alloc::string::String::from),
    };
    event::fanotify_permission(&object, entry.as_ref().map(|(d, _)| d), mask)
}

/// FAN_ACCESS_PERM before a read of `f`.
fn read_permission(ctx: &Ctx, f: &File) -> KResult<()> {
    if f.quiet.load(Ordering::Relaxed) || !f.readable() || !event::watching() {
        return Ok(());
    }
    let path = f.path();
    fan_permission(
        ctx,
        &f.inode,
        path.as_deref(),
        event::fan_mask::FAN_ACCESS_PERM,
    )
}

/// Copies `data` to the caller's buffers, from byte `at` of them on.
fn scatter(ctx: &Ctx, bufs: &[Iovec], mut at: u64, mut data: &[u8]) -> KResult<()> {
    for e in bufs {
        if at >= e.len {
            at -= e.len;
            continue;
        }
        let n = (e.len - at).min(data.len() as u64) as usize;
        ctx.mm().copy_to(e.base + at, &data[..n])?;
        data = &data[n..];
        at = 0;
        if data.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Fills `data` from the caller's buffers, from byte `at` of them on.
fn gather(ctx: &Ctx, bufs: &[Iovec], mut at: u64, mut data: &mut [u8]) -> KResult<()> {
    for e in bufs {
        if at >= e.len {
            at -= e.len;
            continue;
        }
        let n = (e.len - at).min(data.len() as u64) as usize;
        let (now, later) = data.split_at_mut(n);
        ctx.mm().copy_from(e.base + at, now)?;
        data = later;
        at = 0;
        if data.is_empty() {
            break;
        }
    }
    Ok(())
}

fn total_len(bufs: &[Iovec]) -> u64 {
    let sum = bufs.iter().fold(0u64, |t, e| t.saturating_add(e.len));
    sum.min(IO_MAX)
}

/// Reads into `bufs`, at `off` or at the file's own offset. A file fills
/// them unless it ends first (programs such as resize2fs take a short
/// count for an error); a stream gives what one read of it gives.
fn read_into(ctx: &Ctx, f: &File, bufs: &[Iovec], off: Option<u64>) -> KResult<u64> {
    let total = total_len(bufs);
    let mut kbuf = vec![0u8; total.min(IO_CHUNK) as usize];
    let mut done = 0;
    loop {
        let want = (total - done).min(IO_CHUNK) as usize;
        let piece = &mut kbuf[..want];
        let got = match off {
            Some(off) => fs::pagecache::read_at(&f.inode, off + done, piece),
            None => f.read(piece),
        };
        let n = match got.and_then(|n| scatter(ctx, bufs, done, &kbuf[..n]).map(|()| n)) {
            Ok(n) => n,
            Err(_) if done > 0 => break,
            Err(e) => return Err(e),
        };
        done += n as u64;
        if n < want || done == total || !f.inode.seekable() {
            break;
        }
    }
    if done > 0 {
        notify_file(ctx, f, IN_ACCESS);
    }
    Ok(done)
}

/// Writes `bufs`, at `off` or at the file's own offset: all of them to a
/// file or a pipe, unless it stops taking them.
fn write_from(ctx: &Ctx, f: &File, bufs: &[Iovec], off: Option<u64>) -> KResult<u64> {
    let total = total_len(bufs);
    let whole = f.inode.seekable() || f.inode.file_type() == FileType::Fifo;
    let mut kbuf = vec![0u8; total.min(IO_CHUNK) as usize];
    let mut done = 0;
    loop {
        let want = (total - done).min(IO_CHUNK) as usize;
        let piece = &mut kbuf[..want];
        let put = gather(ctx, bufs, done, piece).and_then(|()| match off {
            Some(off) => fs::pagecache::write_at(&f.inode, off + done, piece),
            None => f.write(piece),
        });
        let n = match put {
            Ok(n) => n,
            Err(_) if done > 0 => break,
            Err(e) => return Err(e),
        };
        done += n as u64;
        if n < want || done == total || !whole {
            break;
        }
    }
    if done > 0 {
        notify_file(ctx, f, IN_MODIFY);
    }
    Ok(done)
}

pub fn read(ctx: &Ctx, fd: i32, buf: u64, count: u64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    if f.inode.file_type() == FileType::Directory {
        return Err(Errno::EISDIR);
    }
    read_permission(ctx, &f)?;
    let buf = Iovec {
        base: buf,
        len: count,
    };
    read_into(ctx, &f, &[buf], None)
}

pub fn write(ctx: &Ctx, fd: i32, buf: u64, count: u64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    let buf = Iovec {
        base: buf,
        len: count,
    };
    write_from(ctx, &f, &[buf], None)
}

pub(super) fn iovecs(ctx: &Ctx, iov: u64, count: u64) -> KResult<Vec<Iovec>> {
    if count > IOV_MAX {
        return Err(Errno::EINVAL);
    }
    let mut v = Vec::with_capacity(count as usize);
    for i in 0..count {
        let e: Iovec = ctx.mm().read(iov + i * 16)?;
        if e.len > isize::MAX as u64 {
            return Err(Errno::EINVAL);
        }
        v.push(e);
    }
    Ok(v)
}

pub fn readv(ctx: &Ctx, fd: i32, iov: u64, count: u64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    read_permission(ctx, &f)?;
    let bufs = iovecs(ctx, iov, count)?;
    if total_len(&bufs) == 0 {
        return Ok(0);
    }
    read_into(ctx, &f, &bufs, None)
}

pub fn writev(ctx: &Ctx, fd: i32, iov: u64, count: u64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    let bufs = iovecs(ctx, iov, count)?;
    write_from(ctx, &f, &bufs, None)
}

/// The open file for a transfer at `off`.
fn file_at(ctx: &Ctx, fd: i32, off: i64) -> KResult<Arc<File>> {
    let f = file(ctx, fd)?;
    if off < 0 {
        return Err(Errno::EINVAL);
    }
    if !f.inode.seekable() {
        return Err(Errno::ESPIPE);
    }
    Ok(f)
}

fn read_bufs_at(ctx: &Ctx, fd: i32, bufs: &[Iovec], off: i64) -> KResult<u64> {
    let f = file_at(ctx, fd, off)?;
    if !f.readable() {
        return Err(Errno::EBADF);
    }
    read_permission(ctx, &f)?;
    read_into(ctx, &f, bufs, Some(off as u64))
}

fn write_bufs_at(ctx: &Ctx, fd: i32, bufs: &[Iovec], off: i64) -> KResult<u64> {
    let f = file_at(ctx, fd, off)?;
    if !f.writable() {
        return Err(Errno::EBADF);
    }
    write_from(ctx, &f, bufs, Some(off as u64))
}

pub fn pread(ctx: &Ctx, fd: i32, buf: u64, count: u64, off: i64) -> KResult<u64> {
    let buf = Iovec {
        base: buf,
        len: count,
    };
    read_bufs_at(ctx, fd, &[buf], off)
}

pub fn pwrite(ctx: &Ctx, fd: i32, buf: u64, count: u64, off: i64) -> KResult<u64> {
    let buf = Iovec {
        base: buf,
        len: count,
    };
    write_bufs_at(ctx, fd, &[buf], off)
}

pub fn preadv(ctx: &Ctx, fd: i32, iov: u64, count: u64, off: i64) -> KResult<u64> {
    read_bufs_at(ctx, fd, &iovecs(ctx, iov, count)?, off)
}

pub fn pwritev(ctx: &Ctx, fd: i32, iov: u64, count: u64, off: i64) -> KResult<u64> {
    write_bufs_at(ctx, fd, &iovecs(ctx, iov, count)?, off)
}

pub fn lseek(ctx: &Ctx, fd: i32, off: i64, whence: u32) -> KResult<u64> {
    let f = file(ctx, fd)?;
    match f.inode.file_type() {
        FileType::Fifo => return Err(Errno::ESPIPE),
        // Character devices: seeking succeeds and means nothing (but a
        // dma-buf's end is its size, as compositors ask).
        FileType::CharDevice if f.inode.size() == 0 => return Ok(0),
        _ => {}
    }
    let mut pos = f.offset.lock();
    let base = match whence {
        0 => 0,
        1 => *pos as i64,
        2 => f.inode.size() as i64,
        _ => return Err(Errno::EINVAL),
    };
    let new = base.checked_add(off).ok_or(Errno::EINVAL)?;
    if new < 0 {
        return Err(Errno::EINVAL);
    }
    *pos = new as u64;
    Ok(new as u64)
}

fn cwd(ctx: &Ctx) -> Arc<dyn Inode> {
    ctx.process().cwd()
}

/// The directory a `*at` call's relative path starts from.
pub(crate) fn dir_of(ctx: &Ctx, dirfd: i32, path: &str) -> KResult<Arc<dyn Inode>> {
    if path.starts_with('/') {
        return Ok(fs::root());
    }
    if dirfd == AT_FDCWD {
        return Ok(cwd(ctx));
    }
    let f = file(ctx, dirfd)?;
    if f.inode.file_type() != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    Ok(f.inode.clone())
}

fn resolve(ctx: &Ctx, dirfd: i32, path: &str, follow: bool) -> KResult<Arc<dyn Inode>> {
    resolve_named(ctx, dirfd, path, follow).map(|(i, _)| i)
}

/// [`resolve`], with the canonical absolute path.
fn resolve_named(
    ctx: &Ctx,
    dirfd: i32,
    path: &str,
    follow: bool,
) -> KResult<(Arc<dyn Inode>, alloc::string::String)> {
    let base = dir_of(ctx, dirfd, path)?;
    fs::resolve(&base, path, follow)
}

/// The directory of `path` and the last name in it, for a call that adds
/// that name.
fn resolve_parent(ctx: &Ctx, dirfd: i32, path: &str) -> KResult<(Arc<dyn Inode>, String)> {
    parent_within(&dir_of(ctx, dirfd, path)?, path, 0)
}

fn parent_within(
    base: &Arc<dyn Inode>,
    path: &str,
    limits: u64,
) -> KResult<(Arc<dyn Inode>, String)> {
    let (dir, at, name) = fs::lookup_parent_within(base, path, limits)?;
    // A name that exists gets the operation's own error (EEXIST from
    // mkdir), as on Linux.
    if fs::mount::is_read_only(&dir, || at) {
        return match dir.lookup(&name) {
            Ok(_) => Ok((dir, name)),
            Err(_) => Err(Errno::EROFS),
        };
    }
    if !dir.writable_dir() {
        return Err(Errno::EACCES);
    }
    Ok((dir, name))
}

/// The same for a call that takes a name away.
fn resolve_entry(ctx: &Ctx, dirfd: i32, path: &str) -> KResult<(Arc<dyn Inode>, String)> {
    let base = dir_of(ctx, dirfd, path)?;
    let (dir, at, name) = fs::lookup_parent_within(&base, path, 0)?;
    may_write(&dir, &at)?;
    if !dir.writable_dir() {
        return Err(Errno::EACCES);
    }
    Ok((dir, name))
}

/// EROFS if `inode`, found at `path`, is on a read-only mount.
fn may_write(inode: &Arc<dyn Inode>, path: &str) -> KResult<()> {
    if fs::mount::is_read_only(inode, || path.into()) {
        return Err(Errno::EROFS);
    }
    Ok(())
}

fn umask(ctx: &Ctx) -> u32 {
    ctx.process().fs().umask.load(Ordering::Relaxed)
}

pub fn openat(ctx: &Ctx, dirfd: i32, path: u64, flags: u32, mode: u32) -> KResult<u64> {
    let path = path_arg(ctx, path)?;
    let base = dir_of(ctx, dirfd, &path)?;
    open_within(ctx, &base, &path, flags, mode, 0)
}

/// `openat2(dirfd, path, how, size)`: `openat` that knows its flags, and
/// can be told where the path must not lead.
pub fn openat2(ctx: &Ctx, dirfd: i32, path: u64, how: u64, size: u64) -> KResult<u64> {
    use crate::fs::limit::*;
    const CACHED: u64 = 0x20;
    const O_TMPFILE: u32 = 0o20000000;
    const KNOWN: u32 = O_ACCMODE
        | O_CREAT
        | O_EXCL
        | O_NOCTTY
        | O_TRUNC
        | O_APPEND
        | O_NONBLOCK
        | O_DIRECT
        | O_DIRECTORY
        | O_NOFOLLOW
        | O_CLOEXEC
        | O_PATH
        | O_TMPFILE
        | 0o4010000 // O_SYNC and O_DSYNC
        | 0o20000 // FASYNC
        | 0o100000 // O_LARGEFILE
        | 0o1000000; // O_NOATIME
    if size < 24 {
        return Err(Errno::EINVAL);
    }
    if size > 4096 {
        return Err(Errno::E2BIG);
    }
    for at in 24..size {
        if ctx.mm().read::<u8>(how + at)? != 0 {
            return Err(Errno::E2BIG);
        }
    }
    let [flags, mode, limits] = ctx.mm().read::<[u64; 3]>(how)?;
    if flags & !(KNOWN as u64) != 0
        || limits & !(NO_XDEV | NO_MAGICLINKS | NO_SYMLINKS | BENEATH | IN_ROOT | CACHED) != 0
        || limits & BENEATH != 0 && limits & IN_ROOT != 0
    {
        return Err(Errno::EINVAL);
    }
    let flags = flags as u32;
    let creates = flags & (O_CREAT | O_TMPFILE) != 0;
    if mode & !0o7777 != 0 || mode != 0 && !creates {
        return Err(Errno::EINVAL);
    }
    if flags & O_PATH != 0 && flags & !(O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if limits & CACHED != 0 {
        // Nothing promises not to wait: the caller tries without it.
        return Err(Errno::EAGAIN);
    }
    let path = path_arg(ctx, path)?;
    // The directory itself, even for "/...", where it is not to be left.
    let from = if limits & (BENEATH | IN_ROOT) != 0 {
        "."
    } else {
        &path
    };
    let base = dir_of(ctx, dirfd, from)?;
    open_within(ctx, &base, &path, flags, mode as u32, limits)
}

fn open_within(
    ctx: &Ctx,
    base: &Arc<dyn Inode>,
    path: &str,
    flags: u32,
    mode: u32,
    limits: u64,
) -> KResult<u64> {
    // O_PATH only names the file: how to read, write or make it is ignored.
    let flags = match flags & O_PATH {
        0 => flags,
        _ => flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC),
    };
    let follow = flags & O_NOFOLLOW == 0;
    let mut created = false;
    let (inode, name) = if flags & O_CREAT != 0 {
        match fs::resolve_within(base, path, follow, limits) {
            Ok(existing) => {
                if flags & O_EXCL != 0 {
                    return Err(Errno::EEXIST);
                }
                existing
            }
            Err(Errno::ENOENT) => {
                if path.ends_with('/') {
                    return Err(Errno::EISDIR);
                }
                let (dir, name) = parent_within(base, path, limits)?;
                perm::may_change_dir(&*dir)?;
                ll::check_dir(&dir, ll::MAKE_REG)?;
                match dir.create(&name, FileType::Regular, mode & 0o7777 & !umask(ctx)) {
                    Ok(i) => {
                        perm::init_owner(&*dir, &*i);
                        created = true;
                        event::notify_entry(&dir, &name, false, IN_CREATE, 0);
                        let at = fs::path_of(&dir);
                        (i, alloc::format!("{}/{name}", at.trim_end_matches('/')))
                    }
                    // A dangling symbolic link in the way.
                    Err(Errno::EEXIST) => return Err(Errno::ENOENT),
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    } else {
        fs::resolve_within(base, path, follow, limits)?
    };
    let ty = inode.file_type();
    let acc = flags & O_ACCMODE;
    if ty == FileType::Symlink && flags & O_PATH == 0 {
        // O_NOFOLLOW on a symbolic link (O_PATH opens the link itself, as
        // systemd's path resolution in libudev does).
        return Err(Errno::ELOOP);
    }
    if flags & O_DIRECTORY != 0 && ty != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    if ty == FileType::Directory && (acc != O_RDONLY || flags & O_CREAT != 0) {
        return Err(Errno::EISDIR);
    }
    if flags & O_PATH == 0 && !created {
        // What the access mode asks for (a file this call created opens
        // whatever its mode).
        let mut want = match acc {
            O_RDONLY => MAY_READ,
            O_WRONLY => MAY_WRITE,
            _ => MAY_READ | MAY_WRITE,
        };
        if flags & O_TRUNC != 0 {
            want |= MAY_WRITE;
        }
        if want & MAY_WRITE != 0 && ty == FileType::Regular {
            may_write(&inode, &name)?;
        }
        perm::permission(&*inode, want)?;
        if want & MAY_WRITE != 0 && ty == FileType::Regular && crate::proc::runs(&inode) {
            return Err(Errno::ETXTBSY);
        }
    }
    if flags & O_PATH == 0 && ll::active() {
        if ty == FileType::Directory {
            ll::check_dir(&inode, ll::READ_DIR)?;
        } else if !name.is_empty() {
            let mut access = match acc {
                O_RDONLY => ll::READ_FILE,
                O_WRONLY => ll::WRITE_FILE,
                _ => ll::READ_FILE | ll::WRITE_FILE,
            };
            if flags & O_TRUNC != 0 && ty == FileType::Regular && !created {
                access |= ll::TRUNCATE;
            }
            ll::check_file(&name, access)?;
        }
    }
    if flags & O_PATH == 0 {
        fan_permission(ctx, &inode, Some(&name), event::fan_mask::FAN_OPEN_PERM)?;
    }
    let truncated = flags & O_TRUNC != 0 && ty == FileType::Regular && acc != O_RDONLY;
    if truncated {
        inode.truncate(0)?;
    }
    // (A file just created is not reported as modified.)
    let truncated = truncated && inode.size() == 0 && !name.is_empty() && !created;
    // O_PATH only names the file: a device or FIFO is not opened.
    let inode = if flags & O_PATH != 0 {
        inode
    } else {
        inode.opened(flags)?;
        match inode.open_fifo(flags) {
            Some(end) => {
                end.opened(flags)?;
                fs::pipe::rendezvous(&end, flags & O_NONBLOCK != 0)?;
                end
            }
            None => inode,
        }
    };
    let status = flags & (O_ACCMODE | O_APPEND | O_NONBLOCK | O_DIRECTORY | O_PATH);
    let f = File::new(inode, status);
    f.set_path(&name);
    if flags & O_PATH == 0 {
        if truncated {
            notify_file(ctx, &f, IN_MODIFY);
        }
        notify_file(ctx, &f, IN_OPEN);
    }
    let fd = ctx
        .process()
        .files
        .lock()
        .alloc(0, f, flags & O_CLOEXEC != 0)?;
    Ok(fd as u64)
}

pub fn close(ctx: &Ctx, fd: i32) -> KResult<u64> {
    let f = {
        let mut files = ctx.process().files.lock();
        let f = files.get(fd)?;
        files.close(fd)?;
        f
    };
    // The last descriptor of the open file: IN_CLOSE_*.
    if Arc::strong_count(&f) == 1 && *f.flags.lock() & O_PATH == 0 {
        let mask = if f.writable() {
            IN_CLOSE_WRITE
        } else {
            IN_CLOSE_NOWRITE
        };
        notify_file(ctx, &f, mask);
    }
    // The last reference may close a pipe end: drop it outside the lock.
    drop(f);
    Ok(0)
}

/// `inode`'s stat, its owner as the caller's user namespace sees it.
fn stat_of(ctx: &Ctx, inode: &Arc<dyn Inode>) -> crate::abi::Stat {
    use crate::proc::ns::Ids;
    let mut st = inode.stat();
    let ns = ctx.process().user_ns.lock().clone();
    st.st_uid = ns.view(Ids::Uid, st.st_uid);
    st.st_gid = ns.view(Ids::Gid, st.st_gid);
    st
}

/// `chroot(path)`: the directory becomes the caller's "/" (shared with
/// the processes it shares its filesystem state with).
pub fn chroot(ctx: &Ctx, path: u64) -> KResult<u64> {
    let p = path_arg(ctx, path)?;
    let dir = resolve(ctx, AT_FDCWD, &p, true)?;
    if dir.file_type() != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    perm::permission(&*dir, MAY_EXEC)?;
    if !crate::proc::cred::capable(ctx.thread(), crate::proc::cred::CAP_SYS_CHROOT) {
        return Err(Errno::EPERM);
    }
    *ctx.process().fs().root.lock() = Some(dir);
    Ok(0)
}

pub fn fstat(ctx: &Ctx, fd: i32, buf: u64) -> KResult<u64> {
    let st = stat_of(ctx, &file(ctx, fd)?.inode);
    ctx.mm().write(buf, &st)?;
    Ok(0)
}

pub fn stat_path(ctx: &Ctx, dirfd: i32, path: u64, buf: u64, flags: u32) -> KResult<u64> {
    let p = ctx.mm().read_cstr(path, fs::PATH_MAX)?;
    let inode = if p.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(Errno::ENOENT);
        }
        if dirfd == AT_FDCWD {
            cwd(ctx)
        } else {
            file(ctx, dirfd)?.inode.clone()
        }
    } else {
        resolve(ctx, dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)?
    };
    ctx.mm().write(buf, &stat_of(ctx, &inode))?;
    Ok(0)
}

/// `statx(dirfd, path, flags, mask, buf)`: the same facts as `stat`, in
/// the newer layout (coreutils and glibc's `stat` use it).
pub fn statx(ctx: &Ctx, dirfd: i32, path: u64, flags: u32, buf: u64) -> KResult<u64> {
    const STATX_BASIC_STATS: u32 = 0x7ff;
    const STATX_MNT_ID: u32 = 0x1000;
    let p = ctx.mm().read_cstr(path, fs::PATH_MAX)?;
    let inode = if p.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(Errno::ENOENT);
        }
        if dirfd == AT_FDCWD {
            cwd(ctx)
        } else {
            file(ctx, dirfd)?.inode.clone()
        }
    } else {
        resolve(ctx, dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)?
    };
    let st = stat_of(ctx, &inode);
    let mut b = [0u8; 256];
    let mut put = |off: usize, bytes: &[u8]| b[off..off + bytes.len()].copy_from_slice(bytes);
    put(0, &(STATX_BASIC_STATS | STATX_MNT_ID).to_le_bytes());
    put(4, &(st.st_blksize as u32).to_le_bytes());
    put(16, &(st.st_nlink as u32).to_le_bytes());
    put(20, &st.st_uid.to_le_bytes());
    put(24, &st.st_gid.to_le_bytes());
    put(28, &(st.st_mode as u16).to_le_bytes());
    put(32, &st.st_ino.to_le_bytes());
    put(40, &st.st_size.to_le_bytes());
    put(48, &st.st_blocks.to_le_bytes());
    for (off, sec, nsec) in [
        (64, st.st_atime, st.st_atime_nsec),
        (96, st.st_ctime, st.st_ctime_nsec),
        (112, st.st_mtime, st.st_mtime_nsec),
    ] {
        put(off, &sec.to_le_bytes());
        put(off + 8, &(nsec as u32).to_le_bytes());
    }
    // Device numbers split into major and minor (Linux's encoding).
    let split = |d: u64| {
        (
            ((d >> 8) & 0xfff) | ((d >> 32) & !0xfff),
            (d & 0xff) | ((d >> 12) & !0xff),
        )
    };
    let (rmaj, rmin) = split(st.st_rdev);
    let (dmaj, dmin) = split(st.st_dev);
    put(128, &(rmaj as u32).to_le_bytes());
    put(132, &(rmin as u32).to_le_bytes());
    put(136, &(dmaj as u32).to_le_bytes());
    put(140, &(dmin as u32).to_le_bytes());
    // stx_mnt_id: systemd's path resolution (libudev) compares it to tell
    // "/" from a directory mounted on itself.
    let mnt_id = fs::mount::mount_of_dev(st.st_dev).map_or(0, |m| m.id);
    put(144, &mnt_id.to_le_bytes());
    ctx.mm().copy_to(buf, &b)?;
    Ok(0)
}

/// `faccessat2(dirfd, path, mode, flags)` (faccessat: flags 0): with the
/// real ids unless AT_EACCESS. R_OK, W_OK and X_OK are MAY_READ,
/// MAY_WRITE and MAY_EXEC; F_OK (0) only asks whether the file exists.
pub fn faccessat(ctx: &Ctx, dirfd: i32, path: u64, mode: u32, flags: u32) -> KResult<u64> {
    const AT_EACCESS: u32 = 0x200;
    if mode & !7 != 0 || flags & !(AT_EACCESS | AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }
    let path = path_arg(ctx, path)?;
    let inode = if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd == AT_FDCWD {
            cwd(ctx)
        } else {
            file(ctx, dirfd)?.inode.clone()
        }
    } else {
        resolve(ctx, dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0)?
    };
    if mode != 0 {
        perm::access(&*inode, mode, flags & AT_EACCESS != 0)?;
    }
    Ok(0)
}

pub fn ioctl(ctx: &Ctx, fd: i32, req: u32, arg: u64) -> KResult<u64> {
    const FIONCLEX: u32 = 0x5450;
    const FIOCLEX: u32 = 0x5451;
    const FIONBIO: u32 = 0x5421;
    const TIOCGPTPEER: u32 = 0x5441;
    let f = file(ctx, fd)?;
    // TIOCGPTPEER returns a new descriptor (the pty's slave end), so it
    // is handled here where the file table is reachable.
    if req == TIOCGPTPEER {
        let Some(m) = f
            .inode
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::pty::Master>())
        else {
            return Err(Errno::ENOTTY);
        };
        let flags = arg as u32;
        // O_CLOEXEC is a descriptor flag: the file keeps the access mode
        // and status flags, and the descriptor remembers whether to close.
        let status = flags & !O_CLOEXEC;
        let peer = m.peer()?;
        let mut files = ctx.process().files.lock();
        let new = files.alloc(0, File::new(peer, status), flags & O_CLOEXEC != 0)?;
        return Ok(new as u64);
    }
    match req {
        FIOCLEX | FIONCLEX => {
            ctx.process().files.lock().set_cloexec(fd, req == FIOCLEX)?;
            Ok(0)
        }
        FIONBIO => {
            let on: i32 = ctx.mm().read(arg)?;
            let mut fl = f.flags.lock();
            if on != 0 {
                *fl |= O_NONBLOCK;
            } else {
                *fl &= !O_NONBLOCK;
            }
            Ok(0)
        }
        _ => {
            let nonblock = *f.flags.lock() & O_NONBLOCK != 0;
            f.inode.ioctl_nb(req, arg, ctx.mm(), nonblock)
        }
    }
}

pub fn dup(ctx: &Ctx, fd: i32) -> KResult<u64> {
    let mut files = ctx.process().files.lock();
    let f = files.get(fd)?;
    Ok(files.alloc(0, f, false)? as u64)
}

/// `dup2` (`is_dup2`: same descriptor is fine) and `dup3`.
pub fn dup3(ctx: &Ctx, old: i32, new: i32, flags: u32, is_dup2: bool) -> KResult<u64> {
    let replaced;
    {
        let mut files = ctx.process().files.lock();
        let f = files.get(old)?;
        if new < 0 || new as usize >= fs::MAX_FDS {
            return Err(Errno::EBADF);
        }
        if old == new {
            return if is_dup2 {
                Ok(new as u64)
            } else {
                Err(Errno::EINVAL)
            };
        }
        if flags & !O_CLOEXEC != 0 {
            return Err(Errno::EINVAL);
        }
        replaced = files.get(new).ok();
        files.set(new as usize, f, flags & O_CLOEXEC != 0);
    }
    drop(replaced);
    Ok(new as u64)
}

pub fn fcntl(ctx: &Ctx, fd: i32, cmd: u32, arg: u64) -> KResult<u64> {
    const F_DUPFD: u32 = 0;
    const F_GETFD: u32 = 1;
    const F_SETFD: u32 = 2;
    const F_GETFL: u32 = 3;
    const F_SETFL: u32 = 4;
    const F_GETLK: u32 = 5;
    const F_SETLK: u32 = 6;
    const F_SETLKW: u32 = 7;
    const F_OFD_GETLK: u32 = 36;
    const F_OFD_SETLKW: u32 = 38;
    const F_DUPFD_CLOEXEC: u32 = 1030;
    const F_GETPIPE_SZ: u32 = 1032;
    const F_ADD_SEALS: u32 = 1033;
    const F_GET_SEALS: u32 = 1034;
    const FD_CLOEXEC: u64 = 1;
    let mut files = ctx.process().files.lock();
    let f = files.get(fd)?;
    match cmd {
        F_ADD_SEALS | F_GET_SEALS => {
            let mut seals = SEALS.lock();
            let s = seals.get_mut(&f.inode.ino()).ok_or(Errno::EINVAL)?;
            if cmd == F_GET_SEALS {
                return Ok(*s as u64);
            }
            if *s & 1 != 0 {
                return Err(Errno::EPERM); // F_SEAL_SEAL
            }
            *s |= arg as u32 & 0x3f;
            Ok(0)
        }
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let min = usize::try_from(arg).map_err(|_| Errno::EINVAL)?;
            if min >= fs::MAX_FDS {
                return Err(Errno::EINVAL);
            }
            Ok(files.alloc(min, f, cmd == F_DUPFD_CLOEXEC)? as u64)
        }
        F_GETFD => Ok(files.cloexec(fd)? as u64),
        F_SETFD => {
            files.set_cloexec(fd, arg & FD_CLOEXEC != 0)?;
            Ok(0)
        }
        F_GETFL => Ok(*f.flags.lock() as u64),
        F_SETFL => {
            let mut fl = f.flags.lock();
            let changeable = O_APPEND | O_NONBLOCK;
            *fl = (*fl & !changeable) | (arg as u32 & changeable);
            Ok(0)
        }
        F_GETLK | F_SETLK | F_SETLKW => {
            let owner = fs::reclock::Owner::Table(files.id());
            drop(files);
            record_lock(ctx, &f, owner, cmd - F_GETLK, arg)
        }
        F_OFD_GETLK..=F_OFD_SETLKW => {
            drop(files);
            let owner = fs::reclock::Owner::File(Arc::as_ptr(&f) as usize);
            record_lock(ctx, &f, owner, cmd - F_OFD_GETLK, arg)
        }
        F_GETPIPE_SZ if f.inode.file_type() == FileType::Fifo => Ok(64 * 1024),
        _ => Err(Errno::EINVAL),
    }
}

/// `fcntl`'s record locks: `op` 0 tests, 1 sets or fails, 2 sets or waits.
/// `arg`: struct flock (l_type, l_whence, l_start, l_len, l_pid).
fn record_lock(ctx: &Ctx, f: &File, owner: fs::reclock::Owner, op: u32, arg: u64) -> KResult<u64> {
    use fs::reclock::{self, F_RDLCK, F_UNLCK, F_WRLCK, Owner, Range};
    if *f.flags.lock() & O_PATH != 0 {
        return Err(Errno::EBADF);
    }
    let [kind, whence]: [u16; 2] = ctx.mm().read(arg)?;
    let [start, len]: [i64; 2] = ctx.mm().read(arg + 8)?;
    let pid: i32 = ctx.mm().read(arg + 24)?;
    let ofd = matches!(owner, Owner::File(_));
    if kind > F_UNLCK || ofd && pid != 0 {
        return Err(Errno::EINVAL);
    }
    let base = match whence {
        0 => 0,
        1 => *f.offset.lock(),
        2 => f.inode.size(),
        _ => return Err(Errno::EINVAL),
    };
    let start = start.checked_add_unsigned(base).ok_or(Errno::EOVERFLOW)?;
    let end = start.checked_add(len).ok_or(Errno::EOVERFLOW)?;
    let (from, to) = if len < 0 { (end, start) } else { (start, end) };
    let range = Range {
        start: u64::try_from(from).map_err(|_| Errno::EINVAL)?,
        end: if len == 0 { u64::MAX } else { to as u64 },
    };
    let exclusive = kind == F_WRLCK;
    if op == 0 {
        if kind == F_UNLCK {
            return Err(Errno::EINVAL);
        }
        let Some(l) = reclock::test(f, owner, range, exclusive) else {
            ctx.mm().write(arg, &F_UNLCK)?;
            return Ok(0);
        };
        let len = match l.range.end {
            u64::MAX => 0,
            end => (end - l.range.start) as i64,
        };
        let pid = if l.pid == 0 { -1 } else { l.pid as i32 };
        let kind = if l.exclusive { F_WRLCK } else { F_RDLCK };
        ctx.mm().write(arg, &[kind, 0])?;
        ctx.mm().write(arg + 8, &[l.range.start as i64, len])?;
        ctx.mm().write(arg + 24, &pid)?;
        return Ok(0);
    }
    if kind == F_UNLCK {
        reclock::unlock(f, owner, range);
        return Ok(0);
    }
    if exclusive && !f.writable() || !exclusive && !f.readable() {
        return Err(Errno::EBADF);
    }
    let pid = if ofd { 0 } else { ctx.process().pid };
    reclock::lock(f, owner, pid, range, exclusive, op == 2)?;
    Ok(0)
}

/// EBADF unless `fd` is open.
pub fn check_fd(ctx: &Ctx, fd: i32) -> KResult<u64> {
    file(ctx, fd).map(|_| 0)
}

pub fn fsync(ctx: &Ctx, fd: i32) -> KResult<u64> {
    let f = file(ctx, fd)?;
    fs::pagecache::sync_inode(&f.inode)?;
    if f.inode.dev() != fs::DEV_TMPFS {
        crate::block::sync_all();
    }
    Ok(0)
}

pub fn ftruncate(ctx: &Ctx, fd: i32, len: i64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    if len < 0 {
        return Err(Errno::EINVAL);
    }
    if !f.writable() || f.inode.file_type() != FileType::Regular {
        return Err(Errno::EINVAL);
    }
    f.inode.truncate(len as u64)?;
    notify_file(ctx, &f, IN_MODIFY);
    Ok(0)
}

pub fn flock(ctx: &Ctx, fd: i32, op: u32) -> KResult<u64> {
    let f = file(ctx, fd)?;
    fs::flock::flock(&f, op)?;
    Ok(0)
}

/// `fallocate(fd, mode, offset, len)`: mode 0 only, which makes the file
/// at least `offset + len` long (blocks are not reserved ahead).
pub fn fallocate(ctx: &Ctx, fd: i32, mode: u32, offset: i64, len: i64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    if offset < 0 || len <= 0 {
        return Err(Errno::EINVAL);
    }
    if !f.writable() {
        return Err(Errno::EBADF);
    }
    match f.inode.file_type() {
        FileType::Regular => {}
        FileType::Directory => return Err(Errno::EISDIR),
        _ => return Err(Errno::ENODEV),
    }
    if mode != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let end = offset.checked_add(len).ok_or(Errno::EFBIG)? as u64;
    if end > f.inode.size() {
        f.inode.truncate(end)?;
        notify_file(ctx, &f, IN_MODIFY);
    }
    Ok(0)
}

pub fn truncate(ctx: &Ctx, path: u64, len: i64) -> KResult<u64> {
    let path = path_arg(ctx, path)?;
    let (inode, name) = resolve_named(ctx, AT_FDCWD, &path, true)?;
    if len < 0 {
        return Err(Errno::EINVAL);
    }
    match inode.file_type() {
        FileType::Directory => Err(Errno::EISDIR),
        FileType::Regular => {
            may_write(&inode, &name)?;
            perm::permission(&*inode, MAY_WRITE)?;
            ll::check_file(&name, ll::TRUNCATE)?;
            if crate::proc::runs(&inode) {
                return Err(Errno::ETXTBSY);
            }
            inode.truncate(len as u64)?;
            notify_path(ctx, AT_FDCWD, &path, &inode, IN_MODIFY);
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

pub fn getcwd(ctx: &Ctx, buf: u64, size: u64) -> KResult<u64> {
    let path = fs::path_of(&cwd(ctx));
    let len = path.len() as u64 + 1;
    if size < len {
        return Err(Errno::ERANGE);
    }
    let mut bytes = path.into_bytes();
    bytes.push(0);
    ctx.mm().copy_to(buf, &bytes)?;
    Ok(len)
}

fn set_cwd(ctx: &Ctx, inode: Arc<dyn Inode>) -> KResult<u64> {
    if inode.file_type() != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    perm::permission(&*inode, MAY_EXEC)?;
    *ctx.process().fs().cwd.lock() = inode;
    Ok(0)
}

pub fn chdir(ctx: &Ctx, path: u64) -> KResult<u64> {
    let path = path_arg(ctx, path)?;
    let inode = resolve(ctx, AT_FDCWD, &path, true)?;
    set_cwd(ctx, inode)
}

pub fn fchdir(ctx: &Ctx, fd: i32) -> KResult<u64> {
    let inode = file(ctx, fd)?.inode.clone();
    set_cwd(ctx, inode)
}

pub fn mkdirat(ctx: &Ctx, dirfd: i32, path: u64, mode: u32) -> KResult<u64> {
    let path = path_arg(ctx, path)?;
    let (dir, name) = resolve_parent(ctx, dirfd, &path)?;
    if dir.lookup(&name).is_ok() {
        return Err(Errno::EEXIST);
    }
    perm::may_change_dir(&*dir)?;
    ll::check_dir(&dir, ll::MAKE_DIR)?;
    let new = dir.create(&name, FileType::Directory, mode & 0o7777 & !umask(ctx))?;
    perm::init_owner(&*dir, &*new);
    event::notify_entry(&dir, &name, true, IN_CREATE, 0);
    Ok(0)
}

/// `mknod`/`mknodat`: FIFOs and regular files (no device nodes: /dev is
/// the kernel's).
pub fn mknodat(ctx: &Ctx, dirfd: i32, path: u64, mode: u32) -> KResult<u64> {
    use crate::abi::mode::*;
    let path = path_arg(ctx, path)?;
    let (dir, name) = resolve_parent(ctx, dirfd, &path)?;
    let perm = mode & 0o7777 & !umask(ctx);
    let ty = match mode & S_IFMT {
        S_IFIFO => FileType::Fifo,
        0 | S_IFREG => FileType::Regular,
        _ => return Err(Errno::EPERM),
    };
    perm::may_change_dir(&*dir)?;
    ll::check_dir(&dir, ll::make_right(ty))?;
    let new = dir.create(&name, ty, perm)?;
    perm::init_owner(&*dir, &*new);
    event::notify_entry(&dir, &name, false, IN_CREATE, 0);
    Ok(0)
}

pub fn unlinkat(ctx: &Ctx, dirfd: i32, path: u64, flags: u32) -> KResult<u64> {
    let path = path_arg(ctx, path)?;
    if flags & !AT_REMOVEDIR != 0 {
        return Err(Errno::EINVAL);
    }
    let dir_wanted = flags & AT_REMOVEDIR != 0;
    if !dir_wanted && path.ends_with('/') {
        // unlink("dir/") names a directory.
        let target = resolve(ctx, dirfd, &path, true)?;
        return Err(if target.file_type() == FileType::Directory {
            Errno::EISDIR
        } else {
            Errno::ENOTDIR
        });
    }
    let (dir, name) = resolve_entry(ctx, dirfd, &path)?;
    if dir_wanted && name == "." {
        return Err(Errno::EINVAL);
    }
    let victim = dir.lookup(&name)?;
    perm::may_delete(&*dir, &*victim)?;
    ll::check_dir(
        &dir,
        if victim.file_type() == FileType::Directory {
            ll::REMOVE_DIR
        } else {
            ll::REMOVE_FILE
        },
    )?;
    if fs::mount::is_point(&victim) {
        return Err(Errno::EBUSY);
    }
    dir.remove(&name, dir_wanted)?;
    if event::watching() {
        notify_removed(&dir, &name, &victim);
    }
    Ok(0)
}

/// inotify: `name` (`inode`) left `dir`.
fn notify_removed(dir: &Arc<dyn Inode>, name: &str, inode: &Arc<dyn Inode>) {
    let is_dir = inode.file_type() == FileType::Directory;
    if !is_dir {
        event::notify(Some(inode), None, IN_ATTRIB, 0, false); // its link count
    }
    // As Linux: the inode's own end first, then the directory's event.
    if is_dir || inode.nlink() == 0 {
        event::notify(Some(inode), None, IN_DELETE_SELF, 0, true);
    }
    event::notify_entry(dir, name, is_dir, IN_DELETE, 0);
}

pub fn renameat(
    ctx: &Ctx,
    olddir: i32,
    old: u64,
    newdir: i32,
    new: u64,
    flags: u32,
) -> KResult<u64> {
    const RENAME_NOREPLACE: u32 = 1;
    if flags & !RENAME_NOREPLACE != 0 {
        return Err(Errno::EINVAL);
    }
    let old = path_arg(ctx, old)?;
    let new = path_arg(ctx, new)?;
    let (from_dir, from) = resolve_entry(ctx, olddir, &old)?;
    let (to_dir, to) = resolve_entry(ctx, newdir, &new)?;
    if matches!(from.as_str(), "." | "..") || matches!(to.as_str(), "." | "..") {
        return Err(Errno::EBUSY);
    }
    let inode = from_dir.lookup(&from)?;
    let is_dir = inode.file_type() == FileType::Directory;
    if from_dir.dev() != to_dir.dev() {
        return Err(Errno::EXDEV);
    }
    perm::may_delete(&*from_dir, &*inode)?;
    perm::may_change_dir(&*to_dir)?;
    ll::check_move(&from_dir, &to_dir, inode.file_type(), true)?;
    // A directory that changes parent gets a new "..": it must be
    // writable too.
    if is_dir && !Arc::ptr_eq(&from_dir, &to_dir) {
        perm::permission(&*inode, MAY_WRITE)?;
    }
    if fs::mount::is_point(&inode) || to_dir.lookup(&to).is_ok_and(|t| fs::mount::is_point(&t)) {
        return Err(Errno::EBUSY);
    }
    if is_dir && fs::is_within(&to_dir, &inode) {
        return Err(Errno::EINVAL); // into itself
    }
    match to_dir.lookup(&to) {
        Ok(existing) => {
            if existing.ino() == inode.ino() {
                return Ok(0); // the same file: nothing to do
            }
            if flags & RENAME_NOREPLACE != 0 {
                return Err(Errno::EEXIST);
            }
            let target_dir = existing.file_type() == FileType::Directory;
            match (is_dir, target_dir) {
                (true, false) => return Err(Errno::ENOTDIR),
                (false, true) => return Err(Errno::EISDIR),
                _ => {}
            }
            perm::may_delete(&*to_dir, &*existing)?;
            ll::check_dir(
                &to_dir,
                if target_dir {
                    ll::REMOVE_DIR
                } else {
                    ll::REMOVE_FILE
                },
            )?;
            to_dir.remove(&to, target_dir)?;
            if event::watching() {
                event::notify(Some(&existing), None, IN_DELETE_SELF, 0, true);
            }
        }
        Err(Errno::ENOENT) => {}
        Err(e) => return Err(e),
    }
    let inode = from_dir.take(&from)?;
    if let Err(e) = to_dir.insert(&to, inode.clone()) {
        let _ = from_dir.insert(&from, inode);
        return Err(e);
    }
    if is_dir {
        inode.set_parent(&to_dir);
    }
    if event::watching() {
        let cookie = event::move_cookie();
        event::notify_entry(&from_dir, &from, is_dir, IN_MOVED_FROM, cookie);
        event::notify_entry(&to_dir, &to, is_dir, IN_MOVED_TO, cookie);
        event::notify(Some(&inode), None, IN_MOVE_SELF, 0, false);
    }
    Ok(0)
}

pub fn linkat(ctx: &Ctx, olddir: i32, old: u64, newdir: i32, new: u64) -> KResult<u64> {
    let old = path_arg(ctx, old)?;
    let new = path_arg(ctx, new)?;
    let inode = resolve(ctx, olddir, &old, false)?;
    if inode.file_type() == FileType::Directory {
        return Err(Errno::EPERM);
    }
    let (dir, name) = resolve_parent(ctx, newdir, &new)?;
    perm::may_change_dir(&*dir)?;
    perm::may_link(&*inode)?;
    if ll::active() {
        let base = dir_of(ctx, olddir, &old)?;
        let (from, _) = fs::lookup_parent(&base, &old)?;
        ll::check_move(&from, &dir, inode.file_type(), false)?;
    }
    dir.insert(&name, inode.clone())?;
    inode.link_added();
    event::notify(Some(&inode), None, IN_ATTRIB, 0, false);
    event::notify_entry(&dir, &name, false, IN_CREATE, 0);
    Ok(0)
}

pub fn symlinkat(ctx: &Ctx, target: u64, newdir: i32, path: u64) -> KResult<u64> {
    let target = path_arg(ctx, target)?;
    let path = path_arg(ctx, path)?;
    let (dir, name) = resolve_parent(ctx, newdir, &path)?;
    perm::may_change_dir(&*dir)?;
    ll::check_dir(&dir, ll::MAKE_SYM)?;
    dir.symlink(&name, &target)?;
    if let Ok(link) = dir.lookup(&name) {
        perm::init_owner(&*dir, &*link);
    }
    event::notify_entry(&dir, &name, false, IN_CREATE, 0);
    Ok(0)
}

pub fn readlinkat(ctx: &Ctx, dirfd: i32, path: u64, buf: u64, size: u64) -> KResult<u64> {
    let path = ctx.mm().read_cstr(path, fs::PATH_MAX)?;
    if size as i64 <= 0 {
        return Err(Errno::EINVAL);
    }
    let inode = if path.is_empty() {
        if dirfd == AT_FDCWD {
            return Err(Errno::ENOENT);
        }
        // The link itself, opened with O_PATH | O_NOFOLLOW.
        file(ctx, dirfd)?.inode.clone()
    } else {
        resolve(ctx, dirfd, &path, false)?
    };
    let target = inode.readlink()?;
    let n = target.len().min(size as usize);
    ctx.mm().copy_to(buf, &target.as_bytes()[..n])?;
    Ok(n as u64)
}

/// `chown` (92), `fchown` (93), `lchown` (94), `fchownat` (260): ids
/// from the caller's user namespace (-1: unchanged; EINVAL when not
/// mapped), by `perm::chown`'s rules. A non-directory loses its set-id
/// bits.
pub fn chown(ctx: &Ctx, nr: u64, a: [u64; 6]) -> KResult<u64> {
    use crate::proc::ns::Ids;
    let (inode, uid, gid) = match nr {
        93 => (file(ctx, a[0] as i32)?.inode.clone(), a[1], a[2]),
        260 => {
            let (dirfd, flags) = (a[0] as i32, a[4] as u32);
            if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
                return Err(Errno::EINVAL);
            }
            let p = path_arg(ctx, a[1])?;
            let inode = if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
                if dirfd == AT_FDCWD {
                    cwd(ctx)
                } else {
                    file(ctx, dirfd)?.inode.clone()
                }
            } else {
                let (i, at) = resolve_named(ctx, dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)?;
                may_write(&i, &at)?;
                i
            };
            (inode, a[2], a[3])
        }
        _ => {
            let p = path_arg(ctx, a[0])?;
            (resolve(ctx, AT_FDCWD, &p, nr == 92)?, a[1], a[2])
        }
    };
    let ns = ctx.process().user_ns.lock().clone();
    let kernel = |which: Ids, id: u64| -> KResult<u32> {
        let id = id as u32;
        if id == u32::MAX {
            Ok(id)
        } else {
            ns.to_kernel(which, id).ok_or(Errno::EINVAL)
        }
    };
    let (uid, gid) = (kernel(Ids::Uid, uid)?, kernel(Ids::Gid, gid)?);
    let (nuid, ngid) = perm::chown(&*inode, uid, gid)?;
    // Even chown(-1, -1) drops set-user-ID (Linux's ATTR_KILL_SUID),
    // which is a mode change: only for the owner or CAP_FOWNER.
    let bits = perm::bits_after_chown(&*inode);
    if bits.is_some() {
        perm::owner_or_capable(&*inode)?;
    }
    if inode.owner() != (nuid, ngid) {
        inode.set_owner(nuid, ngid)?;
    }
    if let Some(bits) = bits {
        inode.set_perm(bits)?;
    }
    event::notify(Some(&inode), None, IN_ATTRIB, 0, false);
    Ok(0)
}

pub fn fchmodat(ctx: &Ctx, dirfd: i32, path: u64, mode: u32) -> KResult<u64> {
    fchmodat2(ctx, dirfd, path, mode, 0)
}

pub fn fchmodat2(ctx: &Ctx, dirfd: i32, path: u64, mode: u32, flags: u32) -> KResult<u64> {
    const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }
    if flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD {
        // The open file itself.
        if ctx.mm().read_cstr(path, fs::PATH_MAX)?.is_empty() {
            return fchmod(ctx, dirfd, mode);
        }
    }
    let path = path_arg(ctx, path)?;
    let (inode, at) = resolve_named(ctx, dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0)?;
    may_write(&inode, &at)?;
    inode.set_perm(perm::chmod_bits(&*inode, mode & 0o7777)?)?;
    notify_path(ctx, dirfd, &path, &inode, IN_ATTRIB);
    Ok(0)
}

pub fn fchmod(ctx: &Ctx, fd: i32, mode: u32) -> KResult<u64> {
    let f = file(ctx, fd)?;
    f.inode
        .set_perm(perm::chmod_bits(&*f.inode, mode & 0o7777)?)?;
    notify_file(ctx, &f, IN_ATTRIB);
    Ok(0)
}

/// `utime` (132), `utimes` (235), `utimensat` (280): only the modification
/// time is kept.
pub fn utimes(ctx: &Ctx, nr: u64, a: [u64; 6]) -> KResult<u64> {
    const UTIME_NOW: i64 = (1 << 30) - 1;
    const UTIME_OMIT: i64 = (1 << 30) - 2;
    let now = crate::time::realtime_ns() / crate::time::NS_PER_SEC;
    let (inode, mtime, explicit) = match nr {
        280 => {
            let (dirfd, path, times, flags) = (a[0] as i32, a[1], a[2], a[3] as u32);
            let inode = if path == 0 {
                file(ctx, dirfd)?.inode.clone()
            } else {
                let p = path_arg(ctx, path)?;
                resolve(ctx, dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)?
            };
            let (mtime, explicit) = if times == 0 {
                (Some(now), false)
            } else {
                let at: crate::abi::Timespec = ctx.mm().read(times)?;
                let t: crate::abi::Timespec = ctx.mm().read(times + 16)?;
                let set = |n: i64| n != UTIME_OMIT && n != UTIME_NOW;
                let explicit = set(at.tv_nsec) || set(t.tv_nsec);
                let both_omitted = at.tv_nsec == UTIME_OMIT && t.tv_nsec == UTIME_OMIT;
                let m = match t.tv_nsec {
                    UTIME_OMIT => None,
                    UTIME_NOW => Some(now),
                    _ => Some(t.tv_sec.max(0) as u64),
                };
                if both_omitted {
                    return Ok(0);
                }
                (m, explicit)
            };
            (inode, mtime, explicit)
        }
        _ => {
            let p = path_arg(ctx, a[0])?;
            let inode = resolve(ctx, AT_FDCWD, &p, true)?;
            let (mtime, explicit) = if a[1] == 0 {
                (Some(now), false)
            } else {
                // utime: {actime, modtime}; utimes: two timevals.
                let off = if nr == 132 { 8 } else { 16 };
                (Some(ctx.mm().read::<i64>(a[1] + off)?.max(0) as u64), true)
            };
            (inode, mtime, explicit)
        }
    };
    // Explicit times: the owner (or CAP_FOWNER); the current time: also
    // anyone who may write the file.
    if perm::owner_or_capable(&*inode).is_err() {
        if explicit {
            return Err(Errno::EPERM);
        }
        perm::permission(&*inode, MAY_WRITE)?;
    }
    if let Some(t) = mtime {
        inode.set_mtime(t);
    }
    event::notify(Some(&inode), None, IN_ATTRIB, 0, false);
    Ok(0)
}

/// `statfs` (path) and `fstatfs` (descriptor): tmpfs numbers come from
/// free memory; /proc has none.
pub fn statfs(ctx: &Ctx, target: u64, buf: u64, by_fd: bool) -> KResult<u64> {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    const PROC_SUPER_MAGIC: u64 = 0x9fa0;
    const PIPEFS_MAGIC: u64 = 0x5049_5045;
    const SYSFS_MAGIC: u64 = 0x6265_6572;
    let inode = if by_fd {
        file(ctx, target as i32)?.inode.clone()
    } else {
        let p = path_arg(ctx, target)?;
        resolve(ctx, AT_FDCWD, &p, true)?
    };
    let mount = fs::mount::mount_of(&inode);
    let is_sysfs = mount.as_ref().is_some_and(|m| m.fstype == "sysfs");
    let disk = mount.and_then(|m| m.info.clone().map(|i| (m, i)));
    let (magic, bsize, total, free, files, ffree, flags) = match (inode.dev(), disk) {
        (_, Some((m, info))) => {
            let (bsize, blocks, bfree, files, ffree) = info.stats();
            (
                info.magic(),
                bsize,
                blocks,
                bfree,
                files,
                ffree,
                if m.read_only { 1 } else { 0 },
            )
        }
        (fs::DEV_PROC, None) => (PROC_SUPER_MAGIC, 4096, 0, 0, 0, 0, 0),
        (fs::cgroup::DEV_CGROUP, None) => (fs::cgroup::CGROUP2_SUPER_MAGIC, 4096, 0, 0, 0, 0, 0),
        // libudev accepts device directories only on sysfs.
        (_, None) if is_sysfs => (SYSFS_MAGIC, 4096, 0, 0, 0, 0, 0),
        (fs::DEV_PIPEFS, None) => (PIPEFS_MAGIC, 4096, 0, 0, 0, 0, 0),
        _ => (
            TMPFS_MAGIC,
            4096,
            crate::mm::frame::total_count(),
            crate::mm::frame::free_count(),
            1 << 20,
            1 << 20,
            0,
        ),
    };
    let words: [u64; 12] = [
        magic,       // f_type
        bsize,       // f_bsize
        total,       // f_blocks
        free,        // f_bfree
        free,        // f_bavail
        files,       // f_files
        ffree,       // f_ffree
        inode.dev(), // f_fsid
        255,         // f_namelen
        bsize,       // f_frsize
        flags,       // f_flags (ST_RDONLY)
        0,
    ];
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.resize(120, 0);
    ctx.mm().copy_to(buf, &bytes)?;
    Ok(0)
}

pub fn pipe2(ctx: &Ctx, fds: u64, flags: u32) -> KResult<u64> {
    if flags & !(O_CLOEXEC | O_NONBLOCK | O_DIRECT) != 0 {
        return Err(Errno::EINVAL);
    }
    let (r, w) = fs::pipe::pipe();
    let status = flags & O_NONBLOCK;
    let cloexec = flags & O_CLOEXEC != 0;
    let (rfd, wfd) = {
        let mut files = ctx.process().files.lock();
        let rfd = files.alloc(0, File::new(r, O_RDONLY | status), cloexec)?;
        match files.alloc(0, File::new(w, O_WRONLY | status), cloexec) {
            Ok(wfd) => (rfd, wfd),
            Err(e) => {
                let _ = files.close(rfd);
                return Err(e);
            }
        }
    };
    let pair = [rfd, wfd];
    if let Err(e) = ctx.mm().write(fds, &pair) {
        let mut files = ctx.process().files.lock();
        let _ = files.close(rfd);
        let _ = files.close(wfd);
        return Err(e);
    }
    Ok(0)
}

/// Waits until one of `fds` (descriptor, wanted events) is ready, a signal
/// arrives, or `timeout` (ns, None for ever) passes. Returns the events.
fn wait_ready(ctx: &Ctx, fds: &[(i32, u16)], timeout: Option<u64>) -> KResult<Vec<u16>> {
    let deadline = timeout.map(|t| crate::time::monotonic_ns().saturating_add(t));
    let _timer = deadline
        .filter(|_| timeout != Some(0))
        .map(crate::time::wake_at);
    loop {
        let seen = fs::PollSeen::new();
        let mut keys = 0;
        let mut ready = 0;
        let files = ctx.process().files.lock();
        let events: Vec<u16> = fds
            .iter()
            .map(|&(fd, want)| {
                if fd < 0 {
                    return 0;
                }
                let r = match files.get(fd) {
                    Ok(f) => {
                        keys |= f.inode.poll_keys();
                        f.inode.poll() & (want | pollbits::POLLERR | pollbits::POLLHUP)
                    }
                    Err(_) => pollbits::POLLNVAL,
                };
                if r != 0 {
                    ready += 1;
                }
                r
            })
            .collect();
        drop(files);
        if ready > 0 || deadline.is_some_and(|d| crate::time::monotonic_ns() >= d) {
            return Ok(events);
        }
        let timed_out = || deadline.is_some_and(|d| crate::time::monotonic_ns() >= d);
        match seen.wait(keys, timed_out) {
            Ok(()) => {}
            // poll and select are not restarted after a handler (Linux).
            Err(_) => return Err(Errno::EINTR),
        }
    }
}

fn do_poll(ctx: &Ctx, ufds: u64, nfds: u64, timeout: Option<u64>) -> KResult<u64> {
    if nfds > fs::MAX_FDS as u64 {
        return Err(Errno::EINVAL);
    }
    let mut fds = Vec::with_capacity(nfds as usize);
    for i in 0..nfds {
        let fd: i32 = ctx.mm().read(ufds + i * 8)?;
        let events: u16 = ctx.mm().read(ufds + i * 8 + 4)?;
        fds.push((fd, events));
    }
    let revents = wait_ready(ctx, &fds, timeout)?;
    for (i, r) in revents.iter().enumerate() {
        ctx.mm().write(ufds + i as u64 * 8 + 6, r)?;
    }
    Ok(revents.iter().filter(|&&r| r != 0).count() as u64)
}

pub fn poll(ctx: &Ctx, ufds: u64, nfds: u64, timeout_ms: i64) -> KResult<u64> {
    let timeout = (timeout_ms >= 0).then(|| timeout_ms as u64 * 1_000_000);
    do_poll(ctx, ufds, nfds, timeout)
}

fn timespec_ns(ctx: &Ctx, addr: u64) -> KResult<Option<u64>> {
    if addr == 0 {
        return Ok(None);
    }
    let t: crate::abi::Timespec = ctx.mm().read(addr)?;
    if t.tv_sec < 0 || !(0..1_000_000_000).contains(&t.tv_nsec) {
        return Err(Errno::EINVAL);
    }
    Ok(Some(
        (t.tv_sec as u64)
            .saturating_mul(crate::time::NS_PER_SEC)
            .saturating_add(t.tv_nsec as u64),
    ))
}

/// ppoll and pselect6 run with a temporary signal mask, restored on the
/// way back to user mode (or from the signal frame if a handler runs), as
/// with sigsuspend.
fn apply_sigmask(ctx: &Ctx, mask: u64) -> KResult<()> {
    if mask != 0 {
        let m: u64 = ctx.mm().read(mask)?;
        ctx.thread().sig.suspend_mask(m);
    }
    Ok(())
}

pub fn ppoll(ctx: &Ctx, ufds: u64, nfds: u64, tsp: u64, sigmask: u64) -> KResult<u64> {
    let timeout = timespec_ns(ctx, tsp)?;
    apply_sigmask(ctx, sigmask)?;
    do_poll(ctx, ufds, nfds, timeout)
}

/// `select`, and `pselect6` (with `sigmask`: a pointer to {mask pointer,
/// size}).
pub fn select(ctx: &Ctx, nfds: i32, sets: [u64; 3], tv: u64, sigmask: Option<u64>) -> KResult<u64> {
    let pselect = sigmask.is_some();
    if !(0..=fs::MAX_FDS as i32).contains(&nfds) {
        return Err(Errno::EINVAL);
    }
    let words = (nfds as usize).div_ceil(64);
    let mut bits = [vec![0u64; words], vec![0u64; words], vec![0u64; words]];
    for (set, &addr) in bits.iter_mut().zip(&sets) {
        if addr != 0 {
            for (w, word) in set.iter_mut().enumerate() {
                *word = ctx.mm().read(addr + w as u64 * 8)?;
            }
        }
    }
    let timeout = if tv == 0 {
        None
    } else if pselect {
        timespec_ns(ctx, tv)?
    } else {
        let s: i64 = ctx.mm().read(tv)?;
        let us: i64 = ctx.mm().read(tv + 8)?;
        if s < 0 || !(0..1_000_000).contains(&us) {
            return Err(Errno::EINVAL);
        }
        Some(s as u64 * crate::time::NS_PER_SEC + us as u64 * 1000)
    };
    let mut fds = Vec::new();
    for fd in 0..nfds as usize {
        let (w, b) = (fd / 64, 1u64 << (fd % 64));
        let mut want = 0;
        if bits[0][w] & b != 0 {
            want |= pollbits::POLLIN;
        }
        if bits[1][w] & b != 0 {
            want |= pollbits::POLLOUT;
        }
        if bits[2][w] & b != 0 {
            want |= pollbits::POLLPRI;
        }
        if want != 0 {
            if file(ctx, fd as i32).is_err() {
                return Err(Errno::EBADF);
            }
            fds.push((fd as i32, want));
        }
    }
    if let Some(m) = sigmask.filter(|&m| m != 0) {
        let mask_ptr: u64 = ctx.mm().read(m)?;
        apply_sigmask(ctx, mask_ptr)?;
    }
    let revents = wait_ready(ctx, &fds, timeout)?;
    let mut out = [vec![0u64; words], vec![0u64; words], vec![0u64; words]];
    let mut count = 0;
    for (&(fd, want), &r) in fds.iter().zip(&revents) {
        let (w, b) = (fd as usize / 64, 1u64 << (fd % 64));
        if want & pollbits::POLLIN != 0
            && r & (pollbits::POLLIN | pollbits::POLLHUP | pollbits::POLLERR) != 0
        {
            out[0][w] |= b;
            count += 1;
        }
        if want & pollbits::POLLOUT != 0 && r & (pollbits::POLLOUT | pollbits::POLLERR) != 0 {
            out[1][w] |= b;
            count += 1;
        }
        if want & pollbits::POLLPRI != 0 && r & pollbits::POLLPRI != 0 {
            out[2][w] |= b;
            count += 1;
        }
    }
    for (set, &addr) in out.iter().zip(&sets) {
        if addr != 0 {
            for (w, word) in set.iter().enumerate() {
                ctx.mm().write(addr + w as u64 * 8, word)?;
            }
        }
    }
    Ok(count)
}

/// `getdents64`: the file offset counts entries already returned
/// ("." and ".." first).
pub fn getdents64(ctx: &Ctx, fd: i32, buf: u64, count: u64) -> KResult<u64> {
    let f = file(ctx, fd)?;
    let dir = &f.inode;
    if dir.file_type() != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    let mut list: Vec<(String, u64, u8)> = vec![
        (".".into(), dir.ino(), 4),
        ("..".into(), dir.parent().map_or(dir.ino(), |p| p.ino()), 4),
    ];
    for (name, inode) in dir.entries()? {
        list.push((name, inode.ino(), inode.file_type().dirent_type()));
    }
    let mut pos = f.offset.lock();
    let mut out = Vec::new();
    let mut i = *pos as usize;
    while let Some((name, ino, t)) = list.get(i) {
        let reclen = (19 + name.len() + 1).next_multiple_of(8);
        if (out.len() + reclen) as u64 > count {
            break;
        }
        out.extend_from_slice(&ino.to_le_bytes());
        out.extend_from_slice(&((i + 1) as i64).to_le_bytes());
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(*t);
        out.extend_from_slice(name.as_bytes());
        out.resize(out.len() + reclen - 19 - name.len(), 0);
        i += 1;
    }
    if out.is_empty() && i < list.len() {
        return Err(Errno::EINVAL); // buffer too small for one entry
    }
    ctx.mm().copy_to(buf, &out)?;
    *pos = i as u64;
    Ok(out.len() as u64)
}

/// One side of a copy inside the kernel: a file, and the offset the caller
/// keeps in its memory (null: the file's own position).
struct Side {
    file: Arc<File>,
    ptr: u64,
    pos: Option<u64>,
}

impl Side {
    /// `no_offset` is the error for an offset into something without one.
    fn new(ctx: &Ctx, file: Arc<File>, ptr: u64, no_offset: Errno) -> KResult<Self> {
        let mut pos = None;
        if ptr != 0 {
            if !file.inode.seekable() {
                return Err(no_offset);
            }
            let p: i64 = ctx.mm().read(ptr)?;
            pos = Some(u64::try_from(p).map_err(|_| Errno::EINVAL)?);
        }
        Ok(Self { file, ptr, pos })
    }

    fn at(&self) -> u64 {
        self.pos.unwrap_or_else(|| *self.file.offset.lock())
    }

    fn read(&mut self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        let Some(pos) = &mut self.pos else {
            if !self.file.inode.seekable() {
                let nonblock = nonblock || self.file.nonblock();
                return self.file.inode.read_stream(buf, nonblock);
            }
            return self.file.read(buf);
        };
        let n = fs::pagecache::read_at(&self.file.inode, *pos, buf)?;
        *pos += n as u64;
        Ok(n)
    }

    /// Gives back what was read last but not taken. (A socket or terminal
    /// cannot take it back.)
    fn unread(&mut self, data: &[u8]) {
        let n = data.len() as u64;
        if let Some(pos) = &mut self.pos {
            *pos -= n;
        } else if let Some(p) = PipeEnd::of(&self.file.inode) {
            p.unread(data);
        } else if self.file.inode.seekable() {
            let mut off = self.file.offset.lock();
            *off = off.saturating_sub(n);
        }
    }

    fn write(&mut self, data: &[u8], nonblock: bool) -> KResult<usize> {
        let Some(pos) = &mut self.pos else {
            if !self.file.inode.seekable() {
                let nonblock = nonblock || self.file.nonblock();
                return self.file.inode.write_stream(data, nonblock);
            }
            return self.file.write(data);
        };
        let n = fs::pagecache::write_at(&self.file.inode, *pos, data)?;
        *pos += n as u64;
        Ok(n)
    }

    /// Stores the caller's offset.
    fn finish(&self, ctx: &Ctx) -> KResult<()> {
        match self.pos {
            Some(pos) => ctx.mm().write(self.ptr, &(pos as i64)),
            None => Ok(()),
        }
    }
}

/// Copies up to `max` bytes, one read's worth. `nonblock` is for pipes.
fn copy_once(from: &mut Side, to: &mut Side, max: usize, nonblock: bool) -> KResult<usize> {
    let mut buf = vec![0u8; max];
    let pipe_in = PipeEnd::of(&from.file.inode).is_some();
    let pipe_out = PipeEnd::of(&to.file.inode).is_some();
    let n = from.read(&mut buf, nonblock && pipe_in)?;
    let mut done = 0;
    while done < n {
        match to.write(&buf[done..n], nonblock && pipe_out) {
            Ok(w) if w > 0 => done += w,
            r => {
                from.unread(&buf[done..n]);
                if done == 0 {
                    return r;
                }
                break;
            }
        }
    }
    Ok(done)
}

/// Copies `count` bytes, or until the end or an error after the first.
fn copy_all(ctx: &Ctx, from: &mut Side, to: &mut Side, count: u64) -> KResult<u64> {
    let mut done = 0;
    while done < count {
        let max = (count - done).min(IO_CHUNK) as usize;
        match copy_once(from, to, max, false) {
            Ok(0) => break,
            Ok(n) => {
                done += n as u64;
                if n < max || crate::proc::signal::pending() {
                    break;
                }
            }
            Err(_) if done > 0 => break,
            Err(e) => return Err(e),
        }
    }
    copied(ctx, from, to, done)
}

/// The end of a copy: the caller's offsets and inotify.
fn copied(ctx: &Ctx, from: &Side, to: &Side, done: u64) -> KResult<u64> {
    from.finish(ctx)?;
    to.finish(ctx)?;
    if done > 0 {
        notify_file(ctx, &from.file, IN_ACCESS);
        notify_file(ctx, &to.file, IN_MODIFY);
    }
    Ok(done)
}

/// `sendfile(out, in, offset, count)`: copies between files in the kernel.
pub fn sendfile(ctx: &Ctx, out_fd: i32, in_fd: i32, offset: u64, count: u64) -> KResult<u64> {
    let input = file(ctx, in_fd)?;
    let output = file(ctx, out_fd)?;
    if !input.readable() || !output.writable() {
        return Err(Errno::EBADF);
    }
    read_permission(ctx, &input)?;
    let mut from = Side::new(ctx, input, offset, Errno::ESPIPE)?;
    let mut to = Side::new(ctx, output, 0, Errno::ESPIPE)?;
    copy_all(ctx, &mut from, &mut to, count)
}

/// `copy_file_range`: copies between regular files.
pub fn copy_file_range(ctx: &Ctx, a: [u64; 6]) -> KResult<u64> {
    let [in_fd, in_off, out_fd, out_off, len, flags] = a;
    if flags != 0 {
        return Err(Errno::EINVAL);
    }
    let input = file(ctx, in_fd as i32)?;
    let output = file(ctx, out_fd as i32)?;
    let types = [input.inode.file_type(), output.inode.file_type()];
    if types.contains(&FileType::Directory) {
        return Err(Errno::EISDIR);
    }
    if types != [FileType::Regular; 2] {
        return Err(Errno::EINVAL);
    }
    let append = *output.flags.lock() & O_APPEND != 0;
    if !input.readable() || !output.writable() || append {
        return Err(Errno::EBADF);
    }
    read_permission(ctx, &input)?;
    let mut from = Side::new(ctx, input, in_off, Errno::EINVAL)?;
    let mut to = Side::new(ctx, output, out_off, Errno::EINVAL)?;
    let (i, o) = (from.at(), to.at());
    let ends = |at: u64| at.checked_add(len).filter(|&e| e <= i64::MAX as u64);
    if ends(i).is_none() || ends(o).is_none() {
        return Err(Errno::EOVERFLOW);
    }
    // Onto itself only where the two do not meet.
    let len = len.min(from.file.inode.size().saturating_sub(i));
    let (fi, fo) = (&from.file.inode, &to.file.inode);
    if fi.ino() == fo.ino() && fi.dev() == fo.dev() && i < o + len && o < i + len {
        return Err(Errno::EINVAL);
    }
    copy_all(ctx, &mut from, &mut to, len)
}

const SPLICE_F_NONBLOCK: u32 = 2;
/// SPLICE_F_MOVE, NONBLOCK, MORE and GIFT; the others are hints.
const SPLICE_F_ALL: u32 = 0xf;

/// `splice(in, off_in, out, off_out, len, flags)`: moves data from or into
/// a pipe.
pub fn splice(ctx: &Ctx, a: [u64; 6]) -> KResult<u64> {
    let [in_fd, in_off, out_fd, out_off, len, flags] = a;
    let flags = flags as u32;
    if len == 0 {
        return Ok(0);
    }
    if flags & !SPLICE_F_ALL != 0 {
        return Err(Errno::EINVAL);
    }
    let input = file(ctx, in_fd as i32)?;
    let output = file(ctx, out_fd as i32)?;
    let (from_pipe, to_pipe) = (PipeEnd::of(&input.inode), PipeEnd::of(&output.inode));
    if from_pipe.is_some() && in_off != 0 || to_pipe.is_some() && out_off != 0 {
        return Err(Errno::ESPIPE);
    }
    if !input.readable() || !output.writable() {
        return Err(Errno::EBADF);
    }
    let mut nonblock = flags & SPLICE_F_NONBLOCK != 0;
    match (from_pipe, to_pipe) {
        (None, None) => return Err(Errno::EINVAL),
        (Some(i), Some(o)) if i.same_pipe(o) => return Err(Errno::EINVAL),
        (Some(_), Some(_)) => nonblock |= input.nonblock() || output.nonblock(),
        (Some(_), None) if *output.flags.lock() & O_APPEND != 0 => return Err(Errno::EINVAL),
        _ => {}
    }
    if input.inode.file_type() == FileType::Directory {
        return Err(Errno::EINVAL);
    }
    read_permission(ctx, &input)?;
    let mut from = Side::new(ctx, input.clone(), in_off, Errno::EINVAL)?;
    let mut to = Side::new(ctx, output.clone(), out_off, Errno::EINVAL)?;
    let mut max = len.min(IO_CHUNK) as usize;
    if let Some(o) = to_pipe {
        if let Some(i) = from_pipe
            && i.peek(&mut [0], nonblock)? == 0
        {
            return Ok(0);
        }
        max = max.min(o.wait_room(nonblock || output.nonblock())?);
    }
    let n = copy_once(&mut from, &mut to, max, nonblock)?;
    copied(ctx, &from, &to, n as u64)
}

/// `tee(in, out, len, flags)`: copies from one pipe into another, leaving
/// the data in the first.
pub fn tee(ctx: &Ctx, in_fd: i32, out_fd: i32, len: u64, flags: u32) -> KResult<u64> {
    if flags & !SPLICE_F_ALL != 0 {
        return Err(Errno::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let input = file(ctx, in_fd)?;
    let output = file(ctx, out_fd)?;
    if !input.readable() || !output.writable() {
        return Err(Errno::EBADF);
    }
    let (Some(i), Some(o)) = (PipeEnd::of(&input.inode), PipeEnd::of(&output.inode)) else {
        return Err(Errno::EINVAL);
    };
    if i.same_pipe(o) {
        return Err(Errno::EINVAL);
    }
    let nonblock = flags & SPLICE_F_NONBLOCK != 0 || input.nonblock() || output.nonblock();
    let mut buf = vec![0u8; len.min(IO_CHUNK) as usize];
    if i.peek(&mut buf[..1], nonblock)? == 0 {
        return Ok(0);
    }
    let room = o.wait_room(nonblock)?.min(buf.len());
    let n = i.peek(&mut buf[..room], nonblock)?;
    Ok(output.inode.write_stream(&buf[..n], nonblock)? as u64)
}

/// Mounts a file system of type `fstype` on `point`: (root, info).
fn make_fs(
    ctx: &Ctx,
    fstype: &str,
    source: &str,
    point: &Arc<dyn Inode>,
) -> KResult<fs::mount::Mounted> {
    match fstype {
        "tmpfs" | "ramfs" => Ok((fs::tmpfs::Dir::new_root(0o1777), None)),
        // The mounter's PID namespace: its processes, as it numbers them.
        "proc" => Ok((fs::procfs::root(point, ctx.process().pid_ns.clone()), None)),
        "sysfs" => Ok((fs::sysfs::create(), None)),
        "cgroup2" => Ok((fs::cgroup::mount_root(), None)),
        // The kernel's own /dev, wherever it is asked for.
        "devtmpfs" => Ok((fs::dev_dir(), None)),
        // The one pty directory, wherever devpts is mounted.
        "devpts" => Ok((fs::dev_dir().lookup("pts")?, None)),
        "ext4" | "ext3" | "ext2" => {
            let node = resolve(ctx, AT_FDCWD, source, true)?;
            let dev = crate::block::device_of(&node).ok_or(Errno::ENOTBLK)?;
            fs::disk::mount_ext4(dev)
        }
        "vfat" | "msdos" | "fat" => {
            let node = resolve(ctx, AT_FDCWD, source, true)?;
            let dev = crate::block::device_of(&node).ok_or(Errno::ENOTBLK)?;
            fs::disk::mount_fat(dev)
        }
        _ => Err(Errno::ENODEV),
    }
}

/// `mount(source, target, fstype, flags, data)`: new mounts of tmpfs,
/// proc, devtmpfs and ext2/3/4 (read-only for now), bind mounts,
/// read-only remounts. Propagation changes are accepted and mean nothing;
/// mounts affect only the calling process's mount namespace.
pub fn mount(
    ctx: &Ctx,
    source: u64,
    target: u64,
    fstype: u64,
    flags: u64,
    data: u64,
) -> KResult<u64> {
    const MS_RDONLY: u64 = 1;
    const MS_REMOUNT: u64 = 32;
    const MS_BIND: u64 = 4096;
    const MS_MOVE: u64 = 8192;
    const PROPAGATION: u64 = 1 << 17 | 1 << 18 | 1 << 19 | 1 << 20;
    let target = path_arg(ctx, target)?;
    let (point, path) = resolve_named(ctx, AT_FDCWD, &target, true)?;
    may_mount(ctx)?;
    if flags & MS_REMOUNT != 0 {
        fs::mount::set_read_only(&point, &path, Some(flags & MS_RDONLY != 0), false)?;
        return Ok(0);
    }
    if flags & PROPAGATION != 0 && flags & (MS_BIND | MS_MOVE) == 0 {
        return Ok(0);
    }
    let source = if source == 0 {
        String::from("none")
    } else {
        ctx.mm().read_cstr(source, fs::PATH_MAX)?
    };
    if flags & MS_MOVE != 0 {
        let (src, from) = resolve_named(ctx, AT_FDCWD, &source, true)?;
        fs::mount::move_to(&src, &from, point, &path)?;
        return Ok(0);
    }
    if flags & MS_BIND != 0 {
        let (src, from) = resolve_named(ctx, AT_FDCWD, &source, true)?;
        fs::mount::bind(point, &path, src, &from, flags & MS_RDONLY != 0)?;
        return Ok(0);
    }
    if point.file_type() != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    let fstype = ctx.mm().read_cstr(fstype, 64)?;
    let (root, info) = make_fs(ctx, &fstype, &source, &point)?;
    if fstype == "tmpfs" && data != 0 {
        let options = ctx.mm().read_cstr(data, 4096)?;
        for o in options.split(',') {
            if let Some(mode) = o.strip_prefix("mode=") {
                let mode = u32::from_str_radix(mode, 8).map_err(|_| Errno::EINVAL)?;
                root.set_perm(mode & 0o7777)?;
            }
        }
    }
    let ro = flags & MS_RDONLY != 0 || info.as_ref().is_some_and(|i| i.read_only());
    fs::mount::add(point, root, &source, &fstype, &path, ro, info)?;
    Ok(0)
}

/// `umount2(target, flags)`.
/// CAP_SYS_ADMIN over the mount namespace (EPERM).
fn may_mount(ctx: &Ctx) -> KResult<()> {
    let owner = ctx.process().mnt_ns.lock().owner.clone();
    if !crate::proc::cred::ns_capable(ctx.thread(), &owner, crate::proc::cred::CAP_SYS_ADMIN) {
        return Err(Errno::EPERM);
    }
    Ok(())
}

pub fn umount2(ctx: &Ctx, target: u64, flags: u64) -> KResult<u64> {
    const MNT_DETACH: u64 = 2;
    const UMOUNT_NOFOLLOW: u64 = 8;
    let target = path_arg(ctx, target)?;
    let (root, path) = resolve_named(ctx, AT_FDCWD, &target, flags & UMOUNT_NOFOLLOW == 0)?;
    may_mount(ctx)?;
    for m in fs::mount::remove(&root, &path, flags & MNT_DETACH != 0)? {
        let Some(info) = &m.info else { continue };
        crate::block::sync_all();
        // Bind mounts of it may be left.
        let left = fs::mount::all().into_iter().any(|o| {
            o.info
                .as_ref()
                .is_some_and(|x| alloc::sync::Arc::ptr_eq(x, info))
        });
        if !left {
            info.unmounted();
        }
    }
    Ok(0)
}

/// `mount_setattr(dirfd, path, flags, attr, size)`. As with `mount`'s
/// flags, only "read-only" means something here.
pub fn mount_setattr(ctx: &Ctx, dirfd: i32, a: [u64; 6]) -> KResult<u64> {
    const AT_RECURSIVE: u32 = 0x8000;
    const RDONLY: u64 = 1;
    /// nosuid, nodev, noexec, the atime choices, nodiratime, nosymfollow.
    const ACCEPTED: u64 = RDONLY | 2 | 4 | 8 | 0x70 | 0x80 | 0x20_0000;
    const IDMAP: u64 = 0x10_0000;
    let (path, flags, attr, size) = (a[1], a[2] as u32, a[3], a[4]);
    if flags & !(AT_EMPTY_PATH | AT_RECURSIVE | AT_SYMLINK_NOFOLLOW | 0x800) != 0 || size < 32 {
        return Err(Errno::EINVAL);
    }
    if size > 4096 {
        return Err(Errno::E2BIG);
    }
    for at in 32..size {
        if ctx.mm().read::<u8>(attr + at)? != 0 {
            return Err(Errno::E2BIG);
        }
    }
    may_mount(ctx)?;
    let [set, clear, _propagation, _userns] = ctx.mm().read::<[u64; 4]>(attr)?;
    if (set | clear) & IDMAP != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    if (set | clear) & !ACCEPTED != 0 {
        return Err(Errno::EINVAL);
    }
    let path = ctx.mm().read_cstr(path, fs::PATH_MAX)?;
    let (root, at) = if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD {
        let f = file(ctx, dirfd)?;
        let at = f.path().map(|p| String::from(&*p));
        (f.inode.clone(), at.unwrap_or_else(|| fs::path_of(&f.inode)))
    } else {
        resolve_named(ctx, dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0)?
    };
    let deep = flags & AT_RECURSIVE != 0;
    let ro = ((set | clear) & RDONLY != 0).then_some(set & RDONLY != 0);
    fs::mount::set_read_only(&root, &at, ro, deep)?;
    Ok(0)
}

/// `pivot_root(new_root, put_old)`.
pub fn pivot_root(ctx: &Ctx, new: u64, old: u64) -> KResult<u64> {
    may_mount(ctx)?;
    let (new, old) = (path_arg(ctx, new)?, path_arg(ctx, old)?);
    let (new, path) = resolve_named(ctx, AT_FDCWD, &new, true)?;
    let (old, old_path) = resolve_named(ctx, AT_FDCWD, &old, true)?;
    if new.file_type() != FileType::Directory || old.file_type() != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    fs::mount::pivot(new, &path, old, &old_path)?;
    Ok(0)
}

/// `close_range`: closes (or, with CLOSE_RANGE_CLOEXEC, marks
/// close-on-exec) every descriptor from `first` to `last`.
pub fn close_range(ctx: &Ctx, first: u32, last: u32, flags: u32) -> KResult<u64> {
    const UNSHARE: u32 = 2;
    const CLOEXEC: u32 = 4;
    if flags & !(UNSHARE | CLOEXEC) != 0 || first > last {
        return Err(Errno::EINVAL);
    }
    let mut files = ctx.process().files.lock();
    let fds: alloc::vec::Vec<i32> = files
        .list()
        .into_iter()
        .map(|(fd, _)| fd)
        .filter(|&fd| fd as u32 >= first && fd as u32 <= last)
        .collect();
    for fd in fds {
        if flags & CLOEXEC != 0 {
            let _ = files.set_cloexec(fd, true);
        } else {
            let _ = files.close(fd);
        }
    }
    Ok(0)
}

/// Seals of memfd files, by inode number (F_ADD_SEALS / F_GET_SEALS).
static SEALS: crate::sync::SpinLock<alloc::collections::BTreeMap<u64, u32>> =
    crate::sync::SpinLock::new(alloc::collections::BTreeMap::new());

/// `memfd_create`: a tmpfs file with no name, for sharing memory (Wayland
/// clients hand their buffers to the compositor this way).
pub fn memfd_create(ctx: &Ctx, name: u64, flags: u32) -> KResult<u64> {
    const MFD_CLOEXEC: u32 = 1;
    const MFD_ALLOW_SEALING: u32 = 2;
    const MFD_NOEXEC_SEAL: u32 = 8;
    const MFD_EXEC: u32 = 0x10;
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL | MFD_EXEC | 4) != 0 {
        return Err(Errno::EINVAL);
    }
    let name = ctx.mm().read_cstr(name, 249)?;
    let dir = fs::tmpfs::Dir::new_root(0o700);
    let file_name = alloc::format!("memfd:{name}");
    let inode = dir.create(&file_name, FileType::Regular, 0o777)?;
    dir.remove(&file_name, false)?;
    let (uid, gid) = perm::fs_ids();
    inode.set_owner(uid, gid)?;
    let sealing = flags & (MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL) != 0;
    {
        let mut seals = SEALS.lock();
        if seals.len() > 4096 {
            seals.clear(); // a bound, not a policy: old memfds lose their seals
        }
        seals.insert(inode.ino(), if sealing { 0 } else { 1 });
    }
    let file = fs::File::new(inode, crate::abi::open::O_RDWR);
    file.set_path(&alloc::format!("/memfd:{name} (deleted)"));
    let fd = ctx
        .process()
        .files
        .lock()
        .alloc(0, file, flags & MFD_CLOEXEC != 0)?;
    Ok(fd as u64)
}
