//! The mount table: file systems attached on top of directories.
//!
//! A mount covers a directory (the mount point) with the root of another
//! file system. Path lookup crosses down into the mounted root when it
//! reaches a mount point, and back up to the mount point on "..".
//! Inodes are told apart by (st_dev, st_ino), as on Linux. Each mount
//! knows the mount it sits in and where: a lookup knows which mount it is
//! in (`Place`), and finds what is mounted there, not what is mounted on the
//! same directory seen elsewhere (`mount --bind / /new; mount -t tmpfs t
//! /new/tmp` leaves /tmp as it is). It also gives the paths of
//! `/proc/<pid>/mountinfo`, and what goes with a mount that is detached.
//!
//! Every process has a mount namespace with its own table (see
//! `proc::ns::MntNs`); calls made without a current process — booting, for
//! instance — use the initial namespace.

use super::{FileType, Inode, Place};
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

/// What the first "/" covers.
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

/// The mount `id` of the caller's namespace.
pub fn with_id(id: u64) -> Option<Arc<Mount>> {
    if id == 0 {
        return None;
    }
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    mounts.iter().find(|m| m.id == id).cloned()
}

/// The root of the namespace's first mount, which sits in no other.
pub fn top() -> Place {
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    let first = mounts.iter().find(|m| m.parent == 0);
    first.map_or_else(
        || Place {
            inode: super::base_root(),
            mnt: 0,
        },
        |m| Place {
            inode: m.root.clone(),
            mnt: m.id,
        },
    )
}

/// If something is mounted on `place`, its root (the latest of stacked
/// mounts); otherwise `place` itself.
pub fn cross_down(place: Place) -> Place {
    if place.file_type() != FileType::Directory && !FILES.load(Ordering::Acquire) {
        return place;
    }
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    let mut cur = place;
    for _ in 0..mounts.len() {
        let on = |m: &&Arc<Mount>| m.parent == cur.mnt && same(&m.point, &cur);
        match mounts.iter().rev().find(on) {
            Some(m) => {
                cur = Place {
                    inode: m.root.clone(),
                    mnt: m.id,
                }
            }
            None => break,
        }
    }
    cur
}

/// If `place` is the root of its mount, what that covers.
pub fn covered(place: &Place) -> Option<Place> {
    let m = with_id(place.mnt).filter(|m| m.parent != 0 && same(&m.root, place))?;
    Some(Place {
        inode: m.point.clone(),
        mnt: m.parent,
    })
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
fn mount_at(inode: &Arc<dyn Inode>) -> Option<Arc<Mount>> {
    let ns = current_mnt();
    ns.mounts
        .lock()
        .iter()
        .rev()
        .find(|m| same(&m.root, inode))
        .cloned()
}

/// The mount `place` is in. If that is not known, the one whose root is
/// above it. (The file systems in memory share an st_dev.)
pub fn mount_of(place: &Place) -> Option<Arc<Mount>> {
    if let Some(m) = with_id(place.mnt) {
        return Some(m);
    }
    let mut cur = place.inode.clone();
    for _ in 0..super::PATH_MAX / 2 {
        if let Some(m) = mount_at(&cur) {
            return Some(m);
        }
        match cur.parent() {
            Some(p) if !same(&p, &cur) => cur = p,
            _ => break,
        }
    }
    mount_of_dev(place.dev())
}

/// The latest mount with this st_dev.
fn mount_of_dev(dev: u64) -> Option<Arc<Mount>> {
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

/// The path of `dir` below `root`, a directory of the same file system:
/// "" (itself) or "/a/b". None if it is not below it.
fn inside(root: &Arc<dyn Inode>, dir: &Arc<dyn Inode>) -> Option<String> {
    let mut path = String::new();
    let mut cur = dir.clone();
    for _ in 0..super::PATH_MAX / 2 {
        if same(&cur, root) {
            return Some(path);
        }
        let up = cur.parent().filter(|p| !same(p, &cur))?;
        let entries = up.entries().ok()?;
        let (name, _) = entries.into_iter().find(|(_, i)| same(i, &cur))?;
        path.insert_str(0, &name);
        path.insert(0, '/');
        cur = up;
    }
    None
}

/// Where in `m` `place` is, which the caller finds at `path`: a file does
/// not know its directory, and by a descriptor it may have no path here;
/// then only its name is told.
fn position(m: &Mount, place: &Place, path: &str) -> KResult<String> {
    if same(&m.root, place) {
        return Ok(String::new());
    }
    if place.file_type() == FileType::Directory {
        return inside(&m.root, place).ok_or(Errno::ENOENT);
    }
    let (dir, name) = path.rsplit_once('/').ok_or(Errno::EINVAL)?;
    let dir = if dir.is_empty() { "/" } else { dir };
    let dir = super::lookup(&super::root(), dir).ok();
    let at = dir.and_then(|d| inside(&m.root, &d));
    let mut at = at.unwrap_or_default();
    at.push('/');
    at.push_str(name);
    Ok(at)
}

/// Mounts `m.root` on `point`, which the caller finds at `path`.
fn attach(mut m: Mount, point: Place, path: &str) -> KResult<()> {
    let dir = |i: &Arc<dyn Inode>| i.file_type() == FileType::Directory;
    if dir(&point) != dir(&m.root) {
        return Err(Errno::ENOTDIR);
    }
    if !dir(&point) {
        FILES.store(true, Ordering::Release);
    }
    let parent = mount_of(&point).ok_or(Errno::EINVAL)?;
    m.at = position(&parent, &point, path)?;
    m.parent = parent.id;
    m.point = point.inode;
    let ns = current_mnt();
    let mut mounts = ns.mounts.lock();
    mounts.retain(|o| o.id != m.id);
    mounts.push(Arc::new(m));
    Ok(())
}

/// Mounts `root` on `point`, which the caller finds at `path`.
pub fn add(
    point: Place,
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
        point: point.inode.clone(),
        root,
        sub: String::new(),
        source: source.into(),
        fstype: fstype.into(),
        read_only,
        info,
    };
    attach(m, point, path)
}

/// `mount --bind`: `src`, found at `from`, also at `path`; with `deep`
/// (`--rbind`) what is mounted inside it too. What it is does not change
/// (libudev wants /sys to be sysfs).
pub fn bind(
    point: Place,
    path: &str,
    src: Place,
    from: &str,
    read_only: bool,
    deep: bool,
) -> KResult<()> {
    let new_id = || NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let id = new_id();
    let mut inner = Vec::new();
    let m = match mount_of(&src) {
        Some(of) => {
            let start = position(&of, &src, from)?;
            if deep {
                inner = copies_inside(of.id, &start, id, new_id);
            }
            Mount {
                id,
                sub: of.sub.clone() + &start,
                root: src.inode,
                read_only,
                ..(*of).clone()
            }
        }
        None => Mount {
            id,
            parent: 0,
            at: String::new(),
            point: point.inode.clone(),
            root: src.inode,
            sub: String::new(),
            source: from.into(),
            fstype: "none".into(),
            read_only,
            info: None,
        },
    };
    attach(m, point, path)?;
    current_mnt().mounts.lock().extend(inner);
    Ok(())
}

/// Copies of all that is mounted inside the directory `start` of mount
/// `of`, for a copy of that directory: mount `to`.
fn copies_inside(of: u64, start: &str, to: u64, new_id: impl Fn() -> u64) -> Vec<Arc<Mount>> {
    let ns = current_mnt();
    let mounts = ns.mounts.lock();
    // (mount, its copy, which part of it the copy shows)
    let mut done = alloc::vec![(of, to, start)];
    let mut out = Vec::new();
    let mut k = 0;
    while let Some(&(old, new, part)) = done.get(k) {
        for m in mounts.iter().filter(|m| m.parent == old) {
            let Some(at) = m.at.strip_prefix(part) else {
                continue;
            };
            if !part.is_empty() && !at.starts_with('/') {
                continue;
            }
            let id = new_id();
            out.push(Arc::new(Mount {
                id,
                parent: new,
                at: at.into(),
                ..(**m).clone()
            }));
            done.push((m.id, id, ""));
        }
        k += 1;
    }
    out
}

/// The mount `place` is the root of, in `mounts`. (EINVAL if it is not
/// one's root.)
fn index_of(mounts: &[Arc<Mount>], place: &Place) -> KResult<usize> {
    mounts
        .iter()
        .position(|m| m.id == place.mnt && same(&m.root, place))
        .ok_or(Errno::EINVAL)
}

/// Mount `id` and all that sit inside it.
fn tree(mounts: &[Arc<Mount>], id: u64) -> Vec<u64> {
    let mut ids = alloc::vec![id];
    let mut k = 0;
    while k < ids.len() {
        let inside = mounts.iter().filter(|m| m.parent == ids[k]);
        let inside: Vec<u64> = inside.map(|m| m.id).collect();
        ids.extend(inside);
        k += 1;
    }
    ids
}

/// Whether mount `id` is `above` or sits somewhere inside it.
fn sits_in(mounts: &[Arc<Mount>], mut id: u64, above: u64) -> bool {
    for _ in 0..=mounts.len() {
        if id == above {
            return true;
        }
        match mounts.iter().find(|m| m.id == id) {
            Some(m) => id = m.parent,
            None => break,
        }
    }
    false
}

/// Detaches the mount `place` is the root of. If others sit inside it:
/// EBUSY, or with `lazy` (MNT_DETACH) they go too. Returns those detached.
pub fn remove(place: &Place, lazy: bool) -> KResult<Vec<Arc<Mount>>> {
    let ns = current_mnt();
    let mut mounts = ns.mounts.lock();
    let gone = tree(&mounts, mounts[index_of(&mounts, place)?].id);
    if gone.len() > 1 && !lazy {
        return Err(Errno::EBUSY);
    }
    let (out, left) = mounts.drain(..).partition(|m| gone.contains(&m.id));
    *mounts = left;
    Ok(out)
}

/// Moves the mount `from` is the root of onto `point` (`mount --move`).
pub fn move_to(from: &Place, point: Place, path: &str) -> KResult<()> {
    let ns = current_mnt();
    let table = ns.mounts.lock().clone();
    let m = &table[index_of(&table, from)?];
    // Not into itself.
    if sits_in(&table, point.mnt, m.id) {
        return Err(Errno::ELOOP);
    }
    attach((**m).clone(), point, path)
}

/// Makes the mount `place` is the root of read-only or writable, with
/// `deep` those inside it too. (None: only whether there is one.)
pub fn set_read_only(place: &Place, ro: Option<bool>, deep: bool) -> KResult<()> {
    let ns = current_mnt();
    let mut mounts = ns.mounts.lock();
    let i = index_of(&mounts, place)?;
    let Some(ro) = ro else { return Ok(()) };
    let ids = if deep {
        tree(&mounts, mounts[i].id)
    } else {
        alloc::vec![mounts[i].id]
    };
    for m in mounts.iter_mut().filter(|m| ids.contains(&m.id)) {
        *m = Arc::new(Mount {
            read_only: ro,
            ..(**m).clone()
        });
    }
    Ok(())
}

/// `pivot_root`: the mount `new` is the root of becomes "/" for the caller
/// and for every process of its namespace that had the same "/", which
/// moves to `old` (found at `old_path`), a directory in the new one.
pub fn pivot(new: Place, old: Place, old_path: &str) -> KResult<()> {
    let ns = current_mnt();
    let (was, system) = (super::root(), super::system_root());
    if new.mnt == was.mnt || old.mnt == was.mnt {
        return Err(Errno::EBUSY);
    }
    let holds = mount_of(&old).ok_or(Errno::EINVAL)?;
    let at = position(&holds, &old, old_path)?;
    {
        let mut mounts = ns.mounts.lock();
        let mut top = (*mounts[index_of(&mounts, &new)?]).clone();
        let mut root = (*mounts[index_of(&mounts, &was)?]).clone();
        if !sits_in(&mounts, holds.id, top.id) {
            return Err(Errno::EINVAL);
        }
        (top.parent, top.at, top.point) = (root.parent, root.at, root.point);
        (root.parent, root.at, root.point) = (holds.id, at, old.inode);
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
        if root.as_ref().unwrap_or(&system).is(&was) {
            *root = Some(new.clone());
        }
        drop(root);
        let mut cwd = fs.cwd.lock();
        if cwd.is(&was) {
            *cwd = new.clone();
        }
    }
    Ok(())
}

/// Whether `place` is on a read-only mount.
pub fn is_read_only(place: &Place) -> bool {
    with_id(place.mnt).is_some_and(|m| m.read_only)
}

/// The mounts of a process that its "/" reaches, with their paths there,
/// for `/proc/<pid>/mounts` and `mountinfo`.
pub fn seen_by(p: &crate::proc::Process) -> Vec<(Arc<Mount>, String)> {
    let mounts = p.mnt_ns.lock().mounts.lock().clone();
    // The path in the namespace of the process's "/".
    let base = p.root().and_then(|r| {
        let m = mounts.iter().find(|m| m.id == r.mnt)?;
        Some(path_in(&mounts, m) + &inside(&m.root, &r)?)
    });
    let base = base.unwrap_or_default();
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
