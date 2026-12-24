//! Fences: what tells that a batch of drawing has finished. Programs hold
//! them in sync objects (`DRM_IOCTL_SYNCOBJ_*`), which other processes can
//! share, and in sync files (`sync_file.h`).

use super::{r32, r64, w32};
use crate::abi::{Errno, KResult};
use crate::fs::{File, FileType, Inode, new_ino, poll};
use crate::mm::vm::AddressSpace;
use crate::sync::SpinLock;
use crate::task::wait::{WaitQueue, with_limit};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

/// Who waits for any fence, or for a sync object to get one.
static CHANGED: WaitQueue = WaitQueue::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn changed() {
    GENERATION.fetch_add(1, Ordering::Release);
    CHANGED.wake_all();
    crate::fs::poll_notify();
}

const WAITING: u8 = 0;
const DONE: u8 = 1;
const FAILED: u8 = 2;

pub struct Fence(AtomicU8);

impl Fence {
    pub fn new() -> Arc<Fence> {
        Arc::new(Fence(AtomicU8::new(WAITING)))
    }

    fn done() -> Arc<Fence> {
        Arc::new(Fence(AtomicU8::new(DONE)))
    }

    pub fn is_done(&self) -> bool {
        self.0.load(Ordering::Acquire) != WAITING
    }

    /// The batch has ended, well or not.
    pub fn finish(&self, well: bool) {
        self.0
            .store(if well { DONE } else { FAILED }, Ordering::Release);
        changed();
    }

    /// Waits for it; ETIME after `ns`, if there is a limit.
    pub fn wait(&self, ns: Option<u64>) -> KResult<()> {
        wait_for(ns, || self.is_done())
    }
}

/// Waits until `ready`; ETIME after `ns`, if there is a limit.
fn wait_for(ns: Option<u64>, mut ready: impl FnMut() -> bool) -> KResult<()> {
    if ready() {
        return Ok(());
    }
    if ns == Some(0) {
        return Err(Errno::ETIME);
    }
    with_limit(ns.unwrap_or(0), || CHANGED.wait_interruptible(ready)).map_err(|e| match e {
        Errno::EAGAIN => Errno::ETIME,
        e => e,
    })
}

/// A sync object: the fence of one batch, or a line of them with rising
/// numbers.
#[derive(Default)]
pub struct Object {
    /// (Number, its fence); 0 is the one without a number.
    fences: SpinLock<Vec<(u64, Arc<Fence>)>>,
}

impl Object {
    /// The fence for `point`: of the line's first that is not before it.
    pub fn fence(&self, point: u64) -> Option<Arc<Fence>> {
        let f = self.fences.lock();
        let found = f.iter().filter(|(p, _)| *p >= point).min_by_key(|f| f.0);
        found.map(|(_, f)| f.clone())
    }

    pub fn set(&self, point: u64, fence: Option<Arc<Fence>>) {
        let mut f = self.fences.lock();
        if point == 0 {
            f.clear();
        } else {
            // Of those that are done only the last still says something.
            let last = f.iter().filter(|f| f.1.is_done()).map(|f| f.0).max();
            f.retain(|(p, x)| *p != point && (Some(*p) == last || !x.is_done()));
        }
        f.extend(fence.map(|x| (point, x)));
        drop(f);
        changed();
    }

    /// How far the line has come.
    fn reached(&self) -> u64 {
        let f = self.fences.lock();
        let waiting = f.iter().filter(|f| !f.1.is_done()).map(|f| f.0).min();
        let done = f.iter().filter(|f| f.1.is_done()).map(|f| f.0);
        done.filter(|p| waiting.is_none_or(|w| *p < w))
            .max()
            .unwrap_or(0)
    }
}

/// A fence, or several, as a file: it can be read when all are done.
struct SyncFile {
    ino: u64,
    fences: Vec<Arc<Fence>>,
}

/// A sync object as a file, to give to another process.
struct ObjectFile {
    ino: u64,
    object: Arc<Object>,
}

macro_rules! file {
    ($t:ty, $name:literal) => {
        impl Inode for $t {
            fn file_type(&self) -> FileType {
                FileType::CharDevice
            }
            fn ino(&self) -> u64 {
                self.ino
            }
            fn perm(&self) -> u32 {
                0o600
            }
            fn seekable(&self) -> bool {
                false
            }
            fn anon_name(&self) -> Option<&'static str> {
                Some($name)
            }
            fn as_any(&self) -> Option<&dyn core::any::Any> {
                Some(self)
            }
            fn poll(&self) -> u16 {
                <$t>::poll(self)
            }
            fn poll_generation(&self) -> u64 {
                GENERATION.load(Ordering::Acquire)
            }
            fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
                <$t>::ioctl(self, req, arg, mm)
            }
        }
    };
}
file!(SyncFile, "anon_inode:sync_file");
file!(ObjectFile, "anon_inode:[drm_syncobj]");

impl ObjectFile {
    fn poll(&self) -> u16 {
        0
    }
    fn ioctl(&self, _: u32, _: u64, _: &AddressSpace) -> KResult<u64> {
        Err(Errno::ENOTTY)
    }
}

impl SyncFile {
    fn poll(&self) -> u16 {
        if self.fences.iter().all(|f| f.is_done()) {
            poll::POLLIN
        } else {
            0
        }
    }

    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        match req {
            0xc030_3e03 => {
                // SYNC_IOC_MERGE: one that waits for both.
                let mut b = [0u8; 48];
                mm.copy_from(arg, &mut b)?;
                let mut fences = self.fences.clone();
                fences.extend(sync_file_fences(r32(&b, 32) as i32)?);
                w32(&mut b, 36, new_sync_file(fences)? as u32);
                mm.copy_to(arg, &b)?;
                Ok(0)
            }
            0xc038_3e04 => {
                // SYNC_IOC_FILE_INFO, without the list.
                let mut b = [0u8; 56];
                mm.copy_from(arg, &mut b)?;
                b[..32].fill(0);
                w32(&mut b, 32, (self.poll() != 0) as u32);
                w32(&mut b, 40, self.fences.len() as u32);
                mm.copy_to(arg, &b)?;
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}

/// Puts a new file into the process's table.
fn install(inode: Arc<dyn Inode>, cloexec: bool) -> KResult<i32> {
    let file = File::new(inode, crate::abi::open::O_RDWR);
    let task = crate::task::current();
    let process = task.user().ok_or(Errno::EPERM)?.process.clone();
    process.files.lock().alloc(3, file, cloexec)
}

fn file(fd: i32) -> KResult<Arc<File>> {
    let task = crate::task::current();
    let process = task.user().ok_or(Errno::EPERM)?.process.clone();
    process.files.lock().get(fd)
}

pub fn new_sync_file(mut fences: Vec<Arc<Fence>>) -> KResult<i32> {
    fences.retain(|f| !f.is_done());
    let ino = new_ino();
    install(Arc::new(SyncFile { ino, fences }), true)
}

/// The fences of the sync file `fd`.
pub fn sync_file_fences(fd: i32) -> KResult<Vec<Arc<Fence>>> {
    let file = file(fd)?;
    let any = file.inode.as_any().ok_or(Errno::EINVAL)?;
    let sync = any.downcast_ref::<SyncFile>().ok_or(Errno::EINVAL)?;
    Ok(sync.fences.clone())
}

/// The sync objects of an open file of the card.
#[derive(Default)]
pub struct Objects {
    all: SpinLock<BTreeMap<u32, Arc<Object>>>,
    last: core::sync::atomic::AtomicU32,
}

impl Objects {
    pub fn get(&self, handle: u32) -> KResult<Arc<Object>> {
        self.all.lock().get(&handle).cloned().ok_or(Errno::ENOENT)
    }

    fn add(&self, o: Arc<Object>) -> u32 {
        let handle = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        self.all.lock().insert(handle, o);
        handle
    }

    fn list(&self, mm: &AddressSpace, at: u64, n: u32) -> KResult<Vec<Arc<Object>>> {
        words(mm, at, n)?.iter().map(|h| self.get(*h)).collect()
    }

    /// The ioctls of sync objects; None: it is not one.
    pub fn ioctl(&self, nr: u32, b: &mut [u8], mm: &AddressSpace) -> Option<KResult<()>> {
        Some(match nr {
            0xbf..=0xc5 | 0xca..=0xcd => self.handle(nr, b, mm),
            _ => return None,
        })
    }

    fn handle(&self, nr: u32, b: &mut [u8], mm: &AddressSpace) -> KResult<()> {
        const SYNC_FILE: u32 = 1;
        match nr {
            0xbf => {
                // CREATE, with a fence that is done if so asked
                let o = Object::default();
                if r32(b, 4) & 1 != 0 {
                    o.set(0, Some(Fence::done()));
                }
                let handle = self.add(Arc::new(o));
                w32(b, 0, handle);
            }
            0xc0 => {
                let o = self.all.lock().remove(&r32(b, 0));
                o.ok_or(Errno::EINVAL)?;
            }
            0xc1 => {
                // HANDLE_TO_FD
                let o = self.get(r32(b, 0))?;
                let fd = if r32(b, 4) & SYNC_FILE != 0 {
                    new_sync_file(vec![o.fence(0).ok_or(Errno::EINVAL)?])?
                } else {
                    let ino = new_ino();
                    install(Arc::new(ObjectFile { ino, object: o }), true)?
                };
                w32(b, 8, fd as u32);
            }
            0xc2 => {
                // FD_TO_HANDLE
                let fd = r32(b, 8) as i32;
                if r32(b, 4) & SYNC_FILE != 0 {
                    // Batches finish in the order they came: the last one's
                    // fence stands for all.
                    let fence = sync_file_fences(fd)?.pop().unwrap_or_else(Fence::done);
                    self.get(r32(b, 0))?.set(0, Some(fence));
                } else {
                    let file = file(fd)?;
                    let any = file.inode.as_any().ok_or(Errno::EINVAL)?;
                    let of = any.downcast_ref::<ObjectFile>().ok_or(Errno::EINVAL)?;
                    let handle = self.add(of.object.clone());
                    w32(b, 0, handle);
                }
            }
            0xc3 => {
                // WAIT
                let n = r32(b, 16);
                let first = self.wait(mm, r64(b, 0), None, r64(b, 8), n, r32(b, 20))?;
                w32(b, 24, first);
            }
            0xc4 | 0xc5 => {
                // RESET, SIGNAL
                for o in self.list(mm, r64(b, 0), r32(b, 8))? {
                    o.set(0, (nr == 0xc5).then(Fence::done));
                }
            }
            0xca => {
                // TIMELINE_WAIT
                let (points, n) = (Some(r64(b, 8)), r32(b, 24));
                let first = self.wait(mm, r64(b, 0), points, r64(b, 16), n, r32(b, 28))?;
                w32(b, 32, first);
            }
            0xcb => {
                // QUERY; or the last one given to it
                const LAST_GIVEN: u32 = 1;
                let given = r32(b, 20) & LAST_GIVEN != 0;
                let objects = self.list(mm, r64(b, 0), r32(b, 16))?;
                for (i, o) in objects.iter().enumerate() {
                    let v = if given {
                        o.fences.lock().iter().map(|f| f.0).max().unwrap_or(0)
                    } else {
                        o.reached()
                    };
                    mm.copy_to(r64(b, 8) + 8 * i as u64, &v.to_le_bytes())?;
                }
            }
            0xcc => {
                // TRANSFER
                let fence = self.get(r32(b, 0))?.fence(r64(b, 8));
                let fence = fence.ok_or(Errno::EINVAL)?;
                self.get(r32(b, 4))?.set(r64(b, 16), Some(fence));
            }
            _ => {
                // TIMELINE_SIGNAL
                let objects = self.list(mm, r64(b, 0), r32(b, 16))?;
                let points = points(mm, r64(b, 8), r32(b, 16))?;
                for (o, p) in objects.iter().zip(points) {
                    o.set(p, Some(Fence::done()));
                }
            }
        }
        Ok(())
    }

    /// Waits for one of the objects, or all; the first that was ready.
    fn wait(
        &self,
        mm: &AddressSpace,
        handles: u64,
        at: Option<u64>,
        until: u64,
        n: u32,
        flags: u32,
    ) -> KResult<u32> {
        const ALL: u32 = 1;
        const NOT_GIVEN_YET: u32 = 2;
        /// Enough that they have a fence.
        const GIVEN: u32 = 4;
        let objects = self.list(mm, handles, n)?;
        let points = match at {
            Some(at) => points(mm, at, n)?,
            None => vec![0; objects.len()],
        };
        // What counts is the first fence seen, also if the object gets
        // another one meanwhile.
        let mut wanted = Vec::new();
        for (o, p) in objects.iter().zip(points) {
            let fence = o.fence(p);
            if flags & (NOT_GIVEN_YET | GIVEN) == 0 && fence.is_none() {
                return Err(Errno::EINVAL);
            }
            wanted.push((o, p, fence));
        }
        let ready = |(o, p, fence): &mut (&Arc<Object>, u64, Option<Arc<Fence>>)| {
            if fence.is_none() {
                *fence = o.fence(*p);
            }
            let given = flags & GIVEN != 0;
            fence.as_ref().is_some_and(|f| given || f.is_done())
        };
        // (The time is one of CLOCK_MONOTONIC; the largest is none.)
        let ns = match until as i64 {
            i64::MAX => None,
            t => Some((t.max(0) as u64).saturating_sub(crate::time::monotonic_ns())),
        };
        if wanted.is_empty() {
            return Ok(0);
        }
        let mut found = None;
        wait_for(ns, || {
            found = if flags & ALL != 0 {
                wanted.iter_mut().all(ready).then_some(0)
            } else {
                wanted.iter_mut().position(ready)
            };
            found.is_some()
        })?;
        Ok(found.unwrap_or(0) as u32)
    }
}

/// `n` numbers of a program's list.
fn words(mm: &AddressSpace, at: u64, n: u32) -> KResult<Vec<u32>> {
    if n > 4096 {
        return Err(Errno::EINVAL);
    }
    let mut b = vec![0u8; n as usize * 4];
    mm.copy_from(at, &mut b)?;
    Ok((0..n as usize).map(|i| r32(&b, 4 * i)).collect())
}

fn points(mm: &AddressSpace, at: u64, n: u32) -> KResult<Vec<u64>> {
    if n > 4096 {
        return Err(Errno::EINVAL);
    }
    let mut b = vec![0u8; n as usize * 8];
    mm.copy_from(at, &mut b)?;
    Ok((0..n as usize).map(|i| r64(&b, 8 * i)).collect())
}
