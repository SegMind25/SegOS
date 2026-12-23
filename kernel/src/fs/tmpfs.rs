//! tmpfs: files, directories and symbolic links that live in kernel
//! memory. The root file system (filled from the initramfs) and `/tmp`.

use super::{FileType, Inode, new_ino};
use crate::abi::{Errno, KResult};
use crate::mm::{frame, phys_to_virt};
use crate::sync::{Mutex, SpinLock};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Largest tmpfs file (memory runs out before; this is for holes).
const MAX_FILE: u64 = 1 << 36;
/// A file this long still fits the kernel heap; a longer one has pages.
const SMALL: usize = 2048;
const PAGE: usize = 4096;

fn now() -> u64 {
    crate::time::realtime_ns() / crate::time::NS_PER_SEC
}

/// What every tmpfs inode has.
struct Meta {
    ino: u64,
    perm: AtomicU32,
    /// Owner (high half) and group (low half), kernel ids.
    owner: AtomicU64,
    mtime: AtomicU64,
    nlink: AtomicU32,
}

impl Meta {
    fn new(perm: u32) -> Self {
        let (uid, gid) = super::perm::fs_ids();
        Self {
            ino: new_ino(),
            perm: AtomicU32::new(perm & 0o7777),
            owner: AtomicU64::new(((uid as u64) << 32) | gid as u64),
            mtime: AtomicU64::new(now()),
            nlink: AtomicU32::new(1),
        }
    }

    fn touch(&self) {
        self.mtime.store(now(), Ordering::Relaxed);
    }
}

macro_rules! meta_methods {
    () => {
        fn ino(&self) -> u64 {
            self.meta.ino
        }
        fn perm(&self) -> u32 {
            self.meta.perm.load(Ordering::Relaxed)
        }
        fn set_perm(&self, perm: u32) -> KResult<()> {
            self.meta.perm.store(perm & 0o7777, Ordering::Relaxed);
            Ok(())
        }
        fn owner(&self) -> (u32, u32) {
            let o = self.meta.owner.load(Ordering::Relaxed);
            ((o >> 32) as u32, o as u32)
        }
        fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
            self.meta
                .owner
                .store(((uid as u64) << 32) | gid as u64, Ordering::Relaxed);
            Ok(())
        }
        fn mtime(&self) -> u64 {
            self.meta.mtime.load(Ordering::Relaxed)
        }
        fn set_mtime(&self, secs: u64) {
            self.meta.mtime.store(secs, Ordering::Relaxed);
        }
        fn link_added(&self) {
            self.meta.nlink.fetch_add(1, Ordering::Relaxed);
        }
        fn link_removed(&self) {
            self.meta.nlink.fetch_sub(1, Ordering::Relaxed);
        }
    };
}

pub struct Dir {
    meta: Meta,
    entries: SpinLock<BTreeMap<String, Arc<dyn Inode>>>,
    /// The containing directory; the root's dangling Weak means "this is
    /// the root".
    parent: SpinLock<Weak<dyn Inode>>,
    me: Weak<Dir>,
}

impl Dir {
    pub fn new_root(perm: u32) -> Arc<dyn Inode> {
        Arc::new_cyclic(|me: &Weak<Dir>| Dir {
            meta: Meta::new(perm),
            entries: SpinLock::new(BTreeMap::new()),
            parent: SpinLock::new(Weak::<Dir>::new()),
            me: me.clone(),
        })
    }

    fn new_child(&self, perm: u32) -> Arc<dyn Inode> {
        let parent: Weak<dyn Inode> = self.me.clone();
        Arc::new_cyclic(|me: &Weak<Dir>| Dir {
            meta: Meta::new(perm),
            entries: SpinLock::new(BTreeMap::new()),
            parent: SpinLock::new(parent),
            me: me.clone(),
        })
    }

    fn check_name(name: &str) -> KResult<()> {
        if name == "." || name == ".." || name.is_empty() {
            return Err(Errno::EEXIST);
        }
        Ok(())
    }
}

impl Inode for Dir {
    meta_methods!();

    fn file_type(&self) -> FileType {
        FileType::Directory
    }
    fn size(&self) -> u64 {
        4096
    }
    fn nlink(&self) -> u64 {
        let subdirs = self
            .entries
            .lock()
            .values()
            .filter(|i| i.file_type() == FileType::Directory)
            .count();
        2 + subdirs as u64
    }

    fn lookup(&self, name: &str) -> KResult<Arc<dyn Inode>> {
        self.entries.lock().get(name).cloned().ok_or(Errno::ENOENT)
    }

    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.parent.lock().upgrade().or_else(|| {
            // The root is its own parent.
            self.me.upgrade().map(|d| d as Arc<dyn Inode>)
        })
    }

    fn set_parent(&self, parent: &Arc<dyn Inode>) {
        *self.parent.lock() = Arc::downgrade(parent);
    }

    fn create(&self, name: &str, ty: FileType, perm: u32) -> KResult<Arc<dyn Inode>> {
        Self::check_name(name)?;
        let mut entries = self.entries.lock();
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        let inode: Arc<dyn Inode> = match ty {
            FileType::Regular => Arc::new(File {
                meta: Meta::new(perm),
                data: Mutex::new(Data::new()),
            }),
            FileType::Directory => self.new_child(perm),
            FileType::Fifo => super::pipe::Fifo::create(perm),
            FileType::CharDevice | FileType::BlockDevice | FileType::Symlink | FileType::Socket => {
                return Err(Errno::EPERM);
            }
        };
        entries.insert(name.to_string(), inode.clone());
        drop(entries);
        self.meta.touch();
        Ok(inode)
    }

    fn symlink(&self, name: &str, target: &str) -> KResult<()> {
        Self::check_name(name)?;
        let mut entries = self.entries.lock();
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        entries.insert(
            name.to_string(),
            Arc::new(Symlink {
                meta: Meta::new(0o777),
                target: target.to_string(),
            }),
        );
        drop(entries);
        self.meta.touch();
        Ok(())
    }

    fn insert(&self, name: &str, inode: Arc<dyn Inode>) -> KResult<()> {
        Self::check_name(name)?;
        let mut entries = self.entries.lock();
        if entries.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        entries.insert(name.to_string(), inode);
        drop(entries);
        self.meta.touch();
        Ok(())
    }

    fn remove(&self, name: &str, dir: bool) -> KResult<()> {
        if name == "." {
            return Err(Errno::EINVAL);
        }
        if name == ".." {
            return Err(Errno::ENOTEMPTY);
        }
        let mut entries = self.entries.lock();
        let inode = entries.get(name).ok_or(Errno::ENOENT)?;
        let is_dir = inode.file_type() == FileType::Directory;
        match (dir, is_dir) {
            (true, false) => return Err(Errno::ENOTDIR),
            (false, true) => return Err(Errno::EISDIR),
            (true, true) if !inode.is_empty_dir() => return Err(Errno::ENOTEMPTY),
            _ => {}
        }
        let inode = entries.remove(name).unwrap();
        drop(entries);
        inode.link_removed();
        self.meta.touch();
        Ok(())
    }

    fn take(&self, name: &str) -> KResult<Arc<dyn Inode>> {
        let inode = self.entries.lock().remove(name).ok_or(Errno::ENOENT)?;
        self.meta.touch();
        Ok(inode)
    }

    fn entries(&self) -> KResult<Vec<(String, Arc<dyn Inode>)>> {
        Ok(self
            .entries
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }

    fn is_empty_dir(&self) -> bool {
        self.entries.lock().is_empty()
    }
}

/// A file's bytes: a small file's on the kernel heap, a longer one's in
/// pages of their own, 0 for one that was never written (it reads as
/// zeros).
struct Data {
    len: usize,
    small: Vec<u8>,
    pages: Vec<u64>,
}

impl Data {
    const fn new() -> Self {
        Self {
            len: 0,
            small: Vec::new(),
            pages: Vec::new(),
        }
    }

    /// A page for a file, unless little memory is left: programs and the
    /// kernel itself need some.
    fn page() -> KResult<u64> {
        if frame::free_count() < frame::total_count() / 32 {
            return Err(Errno::ENOSPC);
        }
        frame::alloc_zeroed().ok_or(Errno::ENOSPC)
    }

    fn read(&self, off: usize, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.len.saturating_sub(off));
        let buf = &mut buf[..n];
        if self.pages.is_empty() {
            // What is not there is a hole.
            let have = self.small.get(off..).unwrap_or(&[]);
            let have = &have[..have.len().min(n)];
            buf[..have.len()].copy_from_slice(have);
            buf[have.len()..].fill(0);
            return n;
        }
        let mut done = 0;
        while done < n {
            let (page, at) = ((off + done) / PAGE, (off + done) % PAGE);
            let part = (PAGE - at).min(n - done);
            let to = &mut buf[done..done + part];
            match self.pages.get(page) {
                Some(&p) if p != 0 => {
                    // SAFETY: a page of this file's, in the direct map.
                    let from = unsafe { core::slice::from_raw_parts(phys_to_virt(p), PAGE) };
                    to.copy_from_slice(&from[at..at + part]);
                }
                _ => to.fill(0),
            }
            done += part;
        }
        n
    }

    /// Writes what there is memory for; an error if that is nothing.
    fn write(&mut self, off: usize, src: &[u8]) -> KResult<usize> {
        let end = off + src.len();
        if self.pages.is_empty() && end <= SMALL {
            if self.small.len() < end {
                let more = end - self.small.len();
                self.small.try_reserve(more).map_err(|_| Errno::ENOSPC)?;
                self.small.resize(end, 0);
            }
            self.small[off..end].copy_from_slice(src);
            self.len = self.len.max(end);
            return Ok(src.len());
        }
        if self.pages.is_empty() && !self.small.is_empty() {
            let small = core::mem::take(&mut self.small);
            if let Err(e) = self.write_pages(0, &small) {
                self.small = small;
                return Err(e);
            }
        }
        let n = self.write_pages(off, src)?;
        self.len = self.len.max(off + n);
        Ok(n)
    }

    fn write_pages(&mut self, off: usize, src: &[u8]) -> KResult<usize> {
        let mut done = 0;
        while done < src.len() {
            let (page, at) = ((off + done) / PAGE, (off + done) % PAGE);
            let part = (PAGE - at).min(src.len() - done);
            let got = match self.pages.get(page) {
                Some(&p) if p != 0 => Ok(p),
                _ => Self::page(),
            };
            let room = page.saturating_sub(self.pages.len()) + 1;
            let got = got.and_then(|p| match self.pages.try_reserve(room) {
                Ok(()) => Ok(p),
                Err(_) => {
                    frame::free(p);
                    Err(Errno::ENOSPC)
                }
            });
            let p = match got {
                Ok(p) => p,
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            };
            if page >= self.pages.len() {
                self.pages.resize(page + 1, 0);
            }
            self.pages[page] = p;
            // SAFETY: a page of this file's, which is locked.
            let to = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(p), PAGE) };
            to[at..at + part].copy_from_slice(&src[done..done + part]);
            done += part;
        }
        Ok(done)
    }

    fn truncate(&mut self, len: usize) {
        self.len = len;
        if self.pages.is_empty() {
            self.small.truncate(len);
            self.small.shrink_to_fit();
            return;
        }
        if len < self.pages.len() * PAGE {
            for p in self.pages.drain(len.div_ceil(PAGE)..) {
                if p != 0 {
                    frame::free(p);
                }
            }
            self.pages.shrink_to_fit();
            // The rest of the last page is zeros if the file grows again.
            if let Some(&p) = self.pages.get(len / PAGE)
                && p != 0
            {
                // SAFETY: as in write_pages.
                let last = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(p), PAGE) };
                last[len % PAGE..].fill(0);
            }
        }
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        self.truncate(0);
    }
}

pub struct File {
    meta: Meta,
    data: Mutex<Data>,
}

impl Inode for File {
    meta_methods!();

    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn size(&self) -> u64 {
        self.data.lock().len as u64
    }
    fn nlink(&self) -> u64 {
        self.meta.nlink.load(Ordering::Relaxed) as u64
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let off = usize::try_from(off).unwrap_or(usize::MAX);
        Ok(self.data.lock().read(off, buf))
    }

    fn write_at(&self, off: u64, src: &[u8]) -> KResult<usize> {
        let end = off.checked_add(src.len() as u64).ok_or(Errno::EFBIG)?;
        if end > MAX_FILE {
            return Err(Errno::EFBIG);
        }
        let n = self.data.lock().write(off as usize, src)?;
        self.meta.touch();
        Ok(n)
    }

    fn truncate(&self, len: u64) -> KResult<()> {
        if len > MAX_FILE {
            return Err(Errno::EFBIG);
        }
        self.data.lock().truncate(len as usize);
        self.meta.touch();
        Ok(())
    }
}

pub struct Symlink {
    meta: Meta,
    target: String,
}

impl Inode for Symlink {
    meta_methods!();

    fn file_type(&self) -> FileType {
        FileType::Symlink
    }
    fn size(&self) -> u64 {
        self.target.len() as u64
    }
    fn readlink(&self) -> KResult<String> {
        Ok(self.target.clone())
    }
}

/// Small and long files, holes, and the memory given back.
#[cfg(feature = "ktest")]
pub fn file_pages() {
    let free = frame::free_count();
    let mut d = Data::new();
    let mut plain: Vec<u8> = Vec::new();
    // Writes and cuts, compared with the same on a plain list.
    let steps: [(usize, usize); 9] = [
        (0, 100),
        (1500, 500),
        (3000, 0),
        (2040, 20),
        (4090, 9000),
        (70_000, 10),
        (5000, 0),
        (20_000, 4096),
        (100, 0),
    ];
    for (k, &(at, n)) in steps.iter().enumerate() {
        if n == 0 {
            d.truncate(at);
            plain.resize(at, 0);
        } else {
            let b: Vec<u8> = (0..n).map(|i| (i * 7 + k + 1) as u8).collect();
            assert_eq!(d.write(at, &b), Ok(n));
            plain.resize(plain.len().max(at + n), 0);
            plain[at..at + n].copy_from_slice(&b);
        }
        let mut got = alloc::vec![0xaau8; plain.len() + 10];
        assert_eq!(d.read(0, &mut got), plain.len());
        assert!(got[..plain.len()] == plain[..], "step {k}");
    }
    d.truncate(1 << 35);
    let mut end = [1u8; 8];
    assert_eq!(d.read((1 << 35) - 4, &mut end), 4);
    assert_eq!(end[..4], [0; 4]);
    assert_eq!(d.write(1 << 24, &[9; PAGE * 3]), Ok(PAGE * 3));
    drop(d);
    drop(plain);
    // (The heap may have grown, by 4 MiB at a time.)
    assert!(frame::free_count() + 4096 >= free);
}
