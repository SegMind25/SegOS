//! The mount table: file systems attached on top of directories.
//!
//! A mount covers a directory (the mount point) with the root of another
//! file system. Path lookup crosses down into the mounted root when it
//! reaches a mount point, and back up to the mount point on "..".
//! Inodes are told apart by (st_dev, st_ino), as on Linux. Each mount also
//! knows the mount it sits in and where: that gives the paths of
//! `/proc/<pid>/mountinfo`, and what goes with a mount that is detached.
//!
//! Every process has a mount namespace with its own table (see
//! `proc::ns::MntNs`); calls made without a current process — booting, for
//! instance — use the initial namespace.

use super::{FileType, Inode};
use crate::abi::{Errno, KResult};
use crate::proc::ns::current_mnt;
use crate::sync::Once;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What `statfs` reports about a mounted file system.
pub trait FsInfo: Send + Sync {
    fn magic(&self) -> u64;
    /// (block size, blocks, free blocks, inodes, free inodes)
    fn stats(&self) -> (u64, u64, u64, u64, u64);
    /// Whether the file system can only be read (unsupported features,
    /// read-only media).
    fn read_only(&self) -> bool {
        false
    }
    /// Called when a mount of it is detached: drop what it keeps cached.
    fn unmounted(&self) {}
}

/// A mounted file system: its root, and statfs info for disk file systems.
pub type Mounted = (Arc<dyn Inode>, Option<Arc<dyn FsInfo>>);

#[derive(Clone)]
pub struct Mount {
    pub id: u64,
    /// The mount this one sits in (0: none, the kernel's first "/").
    pub parent: u64,
    /// Where in it: "" (on top of it) or "/a/b".
    at: String,
    /// The covered directory (or file).
    pub point: Arc<dyn Inode>,
    /// Root of the mounted file system.
    pub root: Arc<dyn Inode>,
    /// Which directory of its file system that is, for a bind mount: ""
    /// (all of it) or "/a/b".
    pub sub: String,
    pub source: String,
    pub fstype: String,
    pub read_only: bool,
    pub info: Option<Arc<dyn FsInfo>>,
}

/// Mount ids are unique across namespaces, as Linux's are.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What mounts cover that nothing leads to: the first "/", and one that
/// was mounted on itself.
static NOWHERE: Once<Arc<dyn Inode>> = Once::new();

fn nowhere() -> Arc<dyn Inode> {
    NOWHERE
        .call_once(|| super::tmpfs::Dir::new_root(0o700))
        .clone()
}

/// The mount of the kernel's first file system (the initramfs), `root`:
/// every table starts with it.
pub fn first(root: Arc<dyn Inode>) -> Arc<Mount> {
    Arc::new(Mount {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        parent: 0,
        at: String::new(),
        point: nowhere(),
        root,
        sub: String::new(),
        source: "rootfs".into(),
        fstype: "rootfs".into(),
        read_only: false,
        info: None,
    })
}

/// Whether something other than a directory was ever mounted on: until
/// then, looking up a file need not search the table.
static FILES: AtomicBool = AtomicBool::new(false);

fn same(a: &Arc<dyn Inode>, b: &Arc<dyn Inode>) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// If `inode` is a mount point, the root mounted on it (the latest of
/// stacked mounts); otherwise `inode` itself.
pub fn cross_down(inode: Arc<dyn Inode>) -> Arc<dyn Inode> {
    if inode.file_type() != FileType::Directory && !FILES.load(Ordering::Acquire) {
        return inode;
    }
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    let mut cur = inode;
    for _ in 0..16 {
        match mounts.iter().rev().find(|m| same(&m.point, &cur)) {
            Some(m) => cur = m.root.clone(),
            None => break,
        }
    }
    cur
}

/// The directories covered by the mounts of the file system (or, for a
/// bind mount, the directory) `inode` is the root of, newest first.
pub fn points(inode: &Arc<dyn Inode>) -> Vec<Arc<dyn Inode>> {
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    let nowhere = nowhere();
    let mine = mounts.iter().rev().filter(|m| same(&m.root, inode));
    mine.filter(|m| !same(&m.point, &nowhere))
        .map(|m| m.point.clone())
        .collect()
}

/// Whether something is mounted on `inode` in the caller's namespace: it
/// cannot be removed or renamed.
pub fn is_point(inode: &Arc<dyn Inode>) -> bool {
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    mounts.iter().any(|m| same(&m.point, inode))
}

/// The mount whose root is `inode`, in the caller's namespace.
pub fn mount_at(inode: &Arc<dyn Inode>) -> Option<Arc<Mount>> {
    let ns = current_mnt();
    ns.mounts
        .lock()
        .iter()
        .rev()
        .find(|m| same(&m.root, inode))
        .cloned()
}

/// The mount `inode` belongs to: the one whose root is above it. (The
/// file systems in memory share an st_dev.)
pub fn mount_of(inode: &Arc<dyn Inode>) -> Option<Arc<Mount>> {
    let mut cur = inode.clone();
    for _ in 0..super::PATH_MAX / 2 {
        if let Some(m) = mount_at(&cur) {
            return Some(m);
        }
        match cur.parent() {
            Some(p) if !same(&p, &cur) => cur = p,
            _ => break,
        }
    }
    mount_of_dev(inode.dev())
}

/// The latest mount with this st_dev.
pub fn mount_of_dev(dev: u64) -> Option<Arc<Mount>> {
    let ns = current_mnt();
    ns.mounts
        .lock()
        .iter()
        .rev()
        .find(|m| m.root.dev() == dev)
        .cloned()
}

/// The rest of `path` below `base` ("" or "/..."), if it is there.
fn below<'a>(path: &'a str, base: &str) -> Option<&'a str> {
    path.strip_prefix(base)
        .filter(|r| r.is_empty() || r.starts_with('/'))
}

/// The path of a mount in its namespace, "" for "/".
fn path_in(mounts: &[Arc<Mount>], m: &Mount) -> String {
    let mut path = m.at.clone();
    let mut parent = m.parent;
    for _ in 0..mounts.len() {
        let Some(up) = mounts.iter().find(|o| o.id == parent) else {
            break;
        };
        path.insert_str(0, &up.at);
        parent = up.parent;
    }
    path
}

/// The mount `path` leads into, as a lookup from "/" crosses them, and
/// the path in it.
fn containing(mounts: &[Arc<Mount>], path: &str) -> (Option<Arc<Mount>>, String) {
    let mut cur: Option<Arc<Mount>> = None;
    let mut rest = path.trim_end_matches('/');
    for _ in 0..mounts.len() {
        let id = cur.as_ref().map_or(0, |m| m.id);
        let next = mounts
            .iter()
            .rev()
            .filter(|m| m.parent == id)
            .filter_map(|m| Some((m, below(rest, &m.at)?)))
            .max_by_key(|(_, r)| r.len());
        let Some((m, r)) = next else { break };
        rest = r;
        cur = Some(m.clone());
    }
    (cur, rest.to_string())
}

/// The path in the namespace of `root`, a process's "/": "" for the
/// namespace's own.
fn root_path(mounts: &[Arc<Mount>], root: Option<Arc<dyn Inode>>) -> String {
    let mut path = String::new();
    let Some(mut cur) = root else { return path };
    for _ in 0..super::PATH_MAX / 2 {
        if let Some(m) = mounts.iter().rev().find(|m| same(&m.root, &cur)) {
            path.insert_str(0, &path_in(mounts, m));
            break;
        }
        let Some(up) = cur.parent().filter(|p| !same(p, &cur)) else {
            break;
        };
        let entries = up.entries().unwrap_or_default();
        let Some((name, _)) = entries.into_iter().find(|(_, i)| same(i, &cur)) else {
            break;
        };
        path.insert_str(0, &name);
        path.insert(0, '/');
        cur = up;
    }
    path
}

/// `path`, absolute for the calling process, as a path in its namespace.
fn global(mounts: &[Arc<Mount>], path: &str) -> String {
    let root = crate::task::try_current().and_then(|t| t.user().and_then(|u| u.process.root()));
    let mut out = root_path(mounts, root);
    out.push_str(path.trim_end_matches('/'));
    out
}

/// The mount that `path` (absolute, for the caller) leads into, and the
/// path in it.
pub fn at_path(path: &str) -> (Option<Arc<Mount>>, String) {
    let ns = current_mnt();
    let mounts = ns.mounts.lock().clone();
    containing(&mounts, &global(&mounts, path))
}

/// Mounts `m.root` on `m.point`, which the caller finds at `path`.
fn attach(mut m: Mount, path: &str) -> KResult<()> {
    let dir = |i: &Arc<dyn Inode>| i.file_type() == FileType::Directory;
    if dir(&m.point) != dir(&m.root) {
        return Err(Errno::ENOTDIR);
    }
    if !dir(&m.point) {
        FILES.store(true, Ordering::Release);
    }
    let ns = current_mnt();
    let table = ns.mounts.lock().clone();
    let path = global(&table, path);
    let mut mounts = ns.mounts.lock();
    mounts.retain(|o| o.id != m.id);
    let (parent, at) = containing(&mounts, &path);
    m.parent = parent.map_or(0, |p| p.id);
    m.at = at;
    mounts.push(Arc::new(m));
    Ok(())
}

pub fn add(
    point: Arc<dyn Inode>,
    root: Arc<dyn Inode>,
    source: &str,
    fstype: &str,
    path: &str,
    read_only: bool,
    info: Option<Arc<dyn FsInfo>>,
) -> KResult<()> {
    let m = Mount {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        parent: 0,
        at: String::new(),
        point,
        root,
        sub: String::new(),
        source: source.into(),
        fstype: fstype.into(),
        read_only,
        info,
    };
    attach(m, path)
}

/// `mount --bind`: what is at `from` also at `path`. What it is does not
/// change (libudev wants /sys to be sysfs).
pub fn bind(
    point: Arc<dyn Inode>,
    path: &str,
    root: Arc<dyn Inode>,
    from: &str,
    read_only: bool,
) -> KResult<()> {
    let (of, rest) = at_path(from);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let m = match of {
        Some(of) => Mount {
            id,
            point,
            root,
            sub: alloc::format!("{}{rest}", of.sub),
            read_only,
            ..(*of).clone()
        },
        None => Mount {
            id,
            parent: 0,
            at: String::new(),
            point,
            root,
            sub: rest,
            source: from.into(),
            fstype: "none".into(),
            read_only,
            info: None,
        },
    };
    attach(m, path)
}

/// The mount of `root` at `path` in the namespace. (EINVAL for another
/// way to the same directory: that is not where it is mounted.)
fn position(mounts: &[Arc<Mount>], root: &Arc<dyn Inode>, path: &str) -> KResult<usize> {
    mounts
        .iter()
        .rposition(|m| same(&m.root, root) && path_in(mounts, m) == path)
        .ok_or(Errno::EINVAL)
}

/// Detaches the mount of `root` at `path`. If others sit inside it: EBUSY,
/// or with `lazy` (MNT_DETACH) they go too. Returns those detached.
pub fn remove(root: &Arc<dyn Inode>, path: &str, lazy: bool) -> KResult<Vec<Arc<Mount>>> {
    let ns = current_mnt();
    let table = ns.mounts.lock().clone();
    let path = global(&table, path);
    let mut mounts = ns.mounts.lock();
    let i = position(&mounts, root, &path)?;
    let mut gone = alloc::vec![mounts[i].id];
    let mut k = 0;
    while k < gone.len() {
        let inside = mounts.iter().filter(|m| m.parent == gone[k]);
        let inside: Vec<u64> = inside.map(|m| m.id).collect();
        if !inside.is_empty() && !lazy {
            return Err(Errno::EBUSY);
        }
        gone.extend(inside);
        k += 1;
    }
    let (out, left) = mounts.drain(..).partition(|m| gone.contains(&m.id));
    *mounts = left;
    Ok(out)
}

/// Moves the mount of `root` at `from` onto `point` (`mount --move`).
pub fn move_to(
    root: &Arc<dyn Inode>,
    from: &str,
    point: Arc<dyn Inode>,
    path: &str,
) -> KResult<()> {
    let ns = current_mnt();
    let table = ns.mounts.lock().clone();
    let m = &table[position(&table, root, &global(&table, from))?];
    // Not into itself.
    let mut up = containing(&table, &global(&table, path)).0;
    while let Some(u) = up {
        if u.id == m.id {
            return Err(Errno::ELOOP);
        }
        up = table.iter().find(|o| o.id == u.parent).cloned();
    }
    let m = Mount {
        point,
        ..(**m).clone()
    };
    attach(m, path)
}

/// Makes the mount of `root` at `path` read-only or writable, with
/// `deep` those inside it too. (None: only whether there is one.)
pub fn set_read_only(
    root: &Arc<dyn Inode>,
    path: &str,
    ro: Option<bool>,
    deep: bool,
) -> KResult<()> {
    let ns = current_mnt();
    let table = ns.mounts.lock().clone();
    let path = global(&table, path);
    let mut mounts = ns.mounts.lock();
    let i = position(&mounts, root, &path)?;
    let Some(ro) = ro else { return Ok(()) };
    let mut ids = alloc::vec![mounts[i].id];
    let mut k = 0;
    while deep && k < ids.len() {
        let inside = mounts.iter().filter(|m| m.parent == ids[k]);
        let inside: Vec<u64> = inside.map(|m| m.id).collect();
        ids.extend(inside);
        k += 1;
    }
    for m in mounts.iter_mut().filter(|m| ids.contains(&m.id)) {
        *m = Arc::new(Mount {
            read_only: ro,
            ..(**m).clone()
        });
    }
    Ok(())
}

/// `pivot_root`: the mount of `new` (at `path`) becomes "/" for the
/// caller and for every process of its namespace that had the same "/",
/// which moves to `old`, a directory in the new one.
pub fn pivot(new: Arc<dyn Inode>, path: &str, old: Arc<dyn Inode>, old_path: &str) -> KResult<()> {
    let ns = current_mnt();
    let was = super::root();
    if same(&new, &was) || same(&old, &was) {
        return Err(Errno::EBUSY);
    }
    let table = ns.mounts.lock().clone();
    let (path, old_path) = (global(&table, path), global(&table, old_path));
    let root_path = global(&table, "");
    {
        let mut mounts = ns.mounts.lock();
        let at = |i: &Arc<dyn Inode>, p: &str| -> KResult<Arc<Mount>> {
            Ok(mounts[position(&mounts, i, p)?].clone())
        };
        let mut top = (*at(&new, &path)?).clone();
        let mut root = (*at(&was, &root_path)?).clone();
        if below(&old_path, &path_in(&mounts, &top)).is_none() {
            return Err(Errno::EINVAL);
        }
        let (inside, rest) = containing(&mounts, &old_path);
        // A directory mounted on itself (for this call) covers itself no
        // more: nothing in the namespace leads there now.
        top.point = if same(&root.point, &root.root) {
            nowhere()
        } else {
            root.point
        };
        (top.parent, top.at) = (root.parent, root.at);
        root.point = old;
        (root.parent, root.at) = (inside.map_or(top.id, |m| m.id), rest);
        mounts.retain(|m| m.id != top.id && m.id != root.id);
        mounts.push(Arc::new(top));
        mounts.push(Arc::new(root));
    }
    for p in crate::proc::all() {
        if !Arc::ptr_eq(&*p.mnt_ns.lock(), &ns) {
            continue;
        }
        let fs = p.fs();
        let mut root = fs.root.lock();
        if root.as_ref().is_none_or(|r| same(r, &was)) {
            *root = Some(new.clone());
        }
        drop(root);
        let mut cwd = fs.cwd.lock();
        if same(&cwd, &was) {
            *cwd = new.clone();
        }
    }
    Ok(())
}

/// Whether what the caller finds at `path` (`inode`) is on a read-only
/// mount. `path` is only asked for if the file system has one.
pub fn is_read_only(inode: &Arc<dyn Inode>, path: impl FnOnce() -> String) -> bool {
    let ns = current_mnt();
    let any = |m: &Arc<Mount>| m.read_only && m.root.dev() == inode.dev();
    if !ns.mounts.lock().iter().any(any) {
        return false;
    }
    at_path(&path()).0.is_some_and(|m| m.read_only)
}

/// The mounts of a process that its "/" reaches, with their paths there,
/// for `/proc/<pid>/mounts` and `mountinfo`.
pub fn seen_by(p: &crate::proc::Process) -> Vec<(Arc<Mount>, String)> {
    let mounts = p.mnt_ns.lock().mounts.lock().clone();
    let base = root_path(&mounts, p.root());
    let of = |m: &Arc<Mount>| {
        // (As on Linux, not the first "/" once a disk's is over it.)
        if m.parent == 0 && mounts.iter().any(|o| o.parent == m.id && o.at.is_empty()) {
            return None;
        }
        let path = path_in(&mounts, m);
        let path = below(&path, &base)?;
        let path = if path.is_empty() { "/" } else { path };
        Some((m.clone(), path.to_string()))
    };
    mounts.iter().filter_map(of).collect()
}

/// The caller's mounts, for `umount`.
pub fn all() -> Vec<Arc<Mount>> {
    let ns = current_mnt();
    ns.mounts.lock().clone()
}
