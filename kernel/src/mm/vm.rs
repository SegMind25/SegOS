//! Process address spaces: the lower half of a page table, described by
//! regions (VMAs, as Linux calls them).
//!
//! A region says what a range of addresses is for and what access is
//! allowed. Pages are mapped lazily: the first touch of a page in an
//! anonymous region page-faults, and [`AddressSpace::handle_fault`] maps a
//! zeroed frame. A touch outside every region, or one the region's
//! protection forbids, is the program's bug (SIGSEGV).
//!
//! The kernel reads and writes user memory through the direct map, after
//! looking each page up here ([`AddressSpace::copy_from`] and friends), so
//! a bad pointer from a program becomes `EFAULT`, never a kernel fault.
//!
//! `fork` shares every page between parent and child, read-only and marked
//! copy-on-write; the first write to such a page copies it. Frames are
//! reference counted, so the last address space to let go frees them.

use super::paging::{self, flags};
use super::{PAGE_SIZE, frame, phys_to_virt};
use crate::abi::mman::{PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::abi::{Errno, KResult, Pod};
use crate::hal::tlb;
use crate::sync::{Mutex, SpinLock};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// One past the highest user address (as Linux: 128 TiB minus a page).
pub const USER_END: u64 = 0x0000_7fff_ffff_f000;
/// The same of a 32-bit program, and where its mappings start (below its
/// stack and room for the stack to be larger).
pub const USER_END32: u64 = 0xffff_e000;
const MMAP_END32: u64 = 0xf7f0_0000;
/// The main thread's stack: the top 8 MiB below `USER_END`.
pub const STACK_END: u64 = USER_END;
pub const STACK_SIZE: u64 = 8 << 20;
/// `mmap` without an address searches downwards from here.
pub const MMAP_END: u64 = 0x0000_7f00_0000_0000;
/// Lowest address `mmap` hands out (Linux's default `mmap_min_addr`).
pub const MMAP_MIN: u64 = 0x1_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Loaded from the executable.
    Image,
    /// `brk` heap.
    Heap,
    Stack,
    /// Anonymous `mmap`.
    Anon,
    /// `MAP_SHARED`: page-cache pages of a file, or shared anonymous
    /// memory; `fork` shares them instead of copying. (A private file
    /// mapping is `Anon` with a `file`.)
    Shared,
}

/// What a `fork` child gets of a region.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum OnFork {
    #[default]
    Copy,
    /// The region, reading as zeros.
    Wipe,
    /// Nothing.
    Skip,
}

/// What `madvise` can ask.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    Hint,
    /// Forget the contents: private memory reads as zeros again (or as the
    /// file it maps).
    DontNeed,
    /// The same, for private anonymous memory only.
    Free,
    Fork(OnFork),
}

#[derive(Clone)]
pub struct Vma {
    pub start: u64,
    pub end: u64,
    /// PROT_* bits.
    pub prot: u32,
    pub kind: Kind,
    /// A file mapping's file, and the file offset at `start`.
    pub file: Option<(Arc<dyn crate::fs::Inode>, u64)>,
    /// The mapped file's path when it was opened (for /proc/<pid>/maps).
    pub path: Option<Arc<str>>,
    pub on_fork: OnFork,
}

impl Vma {
    /// Page-table flags for the region's pages. x86 cannot express "no
    /// access" for a present page, so PROT_NONE pages are present but
    /// kernel-only: user access faults, and the contents survive a later
    /// mprotect.
    fn page_flags(&self) -> u64 {
        if self.prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0 {
            return flags::NO_EXECUTE;
        }
        flags::USER
            | if self.prot & PROT_WRITE != 0 {
                flags::WRITABLE
            } else {
                0
            }
            | if self.prot & PROT_EXEC != 0 {
                0
            } else {
                flags::NO_EXECUTE
            }
    }

    fn allows(&self, write: bool, exec: bool) -> bool {
        if write {
            self.prot & PROT_WRITE != 0
        } else if exec {
            self.prot & PROT_EXEC != 0
        } else {
            self.prot & (PROT_READ | PROT_WRITE | PROT_EXEC) != 0
        }
    }
}

struct Regions {
    /// Keyed by start address; never overlapping.
    vmas: BTreeMap<u64, Vma>,
    brk_start: u64,
    brk: u64,
}

pub struct AddressSpace {
    pml4: u64,
    inner: Mutex<Regions>,
    /// Pages mapped since [`AddressSpace::take_new_pages`] was last asked.
    new_pages: AtomicU64,
    /// Where the search for room for a mapping starts, downwards.
    top: AtomicU64,
    /// Where `execve` put what `/proc/<pid>/environ` and `auxv` show.
    start: SpinLock<StartInfo>,
}

/// Address ranges on a new program's stack.
#[derive(Clone, Default)]
pub struct StartInfo {
    pub environ: core::ops::Range<u64>,
    pub auxv: core::ops::Range<u64>,
}

fn page_down(a: u64) -> u64 {
    a & !(PAGE_SIZE - 1)
}

fn page_up(a: u64) -> u64 {
    a.next_multiple_of(PAGE_SIZE)
}

impl Regions {
    fn find(&self, addr: u64) -> Option<&Vma> {
        self.vmas
            .range(..=addr)
            .next_back()
            .map(|(_, v)| v)
            .filter(|v| addr < v.end)
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.vmas
            .range(..end)
            .next_back()
            .is_some_and(|(_, v)| v.end > start)
    }

    fn add(&mut self, start: u64, end: u64, prot: u32, kind: Kind) {
        self.vmas.insert(
            start,
            Vma {
                start,
                end,
                prot,
                kind,
                file: None,
                path: None,
                on_fork: OnFork::Copy,
            },
        );
    }

    /// Splits the region containing `addr` (if any) so that a region
    /// starts exactly at `addr`.
    fn split_at(&mut self, addr: u64) {
        let Some(v) = self.find(addr).cloned() else {
            return;
        };
        if v.start == addr {
            return;
        }
        let file = v.file.clone().map(|(f, off)| (f, off + (addr - v.start)));
        self.vmas.insert(
            v.start,
            Vma {
                end: addr,
                ..v.clone()
            },
        );
        self.vmas.insert(
            addr,
            Vma {
                start: addr,
                file,
                ..v
            },
        );
    }

    /// Start addresses of the regions inside `[start, end)`, after splitting
    /// at both ends.
    fn isolate(&mut self, start: u64, end: u64) -> Vec<u64> {
        self.split_at(start);
        self.split_at(end);
        self.vmas.range(start..end).map(|(&s, _)| s).collect()
    }

    /// Highest free gap of `len` bytes ending at or below `below`.
    fn find_free(&self, len: u64, below: u64) -> Option<u64> {
        let mut top = below;
        for v in self.vmas.values().rev() {
            if v.start >= top {
                continue;
            }
            if v.end <= top && top - v.end >= len {
                return Some(top - len);
            }
            top = top.min(v.start);
        }
        (top >= MMAP_MIN + len).then(|| top - len)
    }
}

impl AddressSpace {
    pub fn new() -> KResult<Arc<Self>> {
        let pml4 = paging::new_user_pml4().ok_or(Errno::ENOMEM)?;
        Ok(Arc::new(Self {
            pml4,
            new_pages: AtomicU64::new(0),
            top: AtomicU64::new(MMAP_END),
            start: SpinLock::new(StartInfo::default()),
            inner: Mutex::new(Regions {
                vmas: BTreeMap::new(),
                brk_start: 0,
                brk: 0,
            }),
        }))
    }

    pub fn set_start_info(&self, s: StartInfo) {
        *self.start.lock() = s;
    }

    pub fn start_info(&self) -> StartInfo {
        self.start.lock().clone()
    }

    /// Physical address of the top-level table, for CR3.
    pub fn pml4(&self) -> u64 {
        self.pml4
    }

    /// Unmaps every page in `[start, end)` and frees the frames.
    fn unmap_pages(&self, start: u64, end: u64) {
        let mut gone = Vec::new();
        let mut a = start;
        while a < end {
            gone.extend(paging::unmap_user(self.pml4, a));
            a += PAGE_SIZE;
            if gone.len() == 1024 {
                self.free_unmapped(&mut gone);
            }
        }
        self.free_unmapped(&mut gone);
    }

    /// Frees frames just unmapped, once no CPU can reach them.
    fn free_unmapped(&self, gone: &mut Vec<u64>) {
        if !gone.is_empty() {
            tlb::flush(self.pml4, None);
            gone.drain(..).for_each(frame::free);
        }
    }

    /// Puts `frames` at `start` (inside a region already mapped), one per
    /// page, marked shared. Each mapping takes its own frame reference.
    pub fn map_shared(&self, start: u64, frames: &[u64]) -> KResult<()> {
        let r = self.inner.lock();
        let vma = r.find(start).ok_or(Errno::EFAULT)?;
        let page_flags = vma.page_flags() | flags::SHARED;
        let mut gone = Vec::new();
        let mut result = Ok(());
        for (i, &phys) in frames.iter().enumerate() {
            let va = start + i as u64 * PAGE_SIZE;
            gone.extend(paging::unmap_user(self.pml4, va));
            frame::get(phys);
            if paging::map_user(self.pml4, va, phys, page_flags).is_err() {
                frame::free(phys);
                result = Err(Errno::ENOMEM);
                break;
            }
        }
        self.new_pages
            .fetch_add(frames.len() as u64, Ordering::Relaxed);
        self.free_unmapped(&mut gone);
        result
    }

    /// Puts the kernel's own `phys` in the one-page region at `start`, by
    /// the name `name`: a program that writes to it gets a copy.
    pub fn map_own(&self, start: u64, phys: u64, name: &str) -> KResult<()> {
        let mut r = self.inner.lock();
        let vma = r.vmas.get_mut(&start).ok_or(Errno::EFAULT)?;
        vma.path = Some(name.into());
        let page_flags = (vma.page_flags() & !flags::WRITABLE) | flags::COW;
        frame::get(phys);
        if paging::map_user(self.pml4, start, phys, page_flags).is_err() {
            frame::free(phys);
            return Err(Errno::ENOMEM);
        }
        Ok(())
    }

    /// Adds a region. With `fixed`, whatever was there is unmapped first;
    /// otherwise the range must be free.
    pub fn map(&self, start: u64, len: u64, prot: u32, kind: Kind, fixed: bool) -> KResult<()> {
        let end = start.checked_add(len).ok_or(Errno::ENOMEM)?;
        if !start.is_multiple_of(PAGE_SIZE) || len == 0 || end > USER_END || start < PAGE_SIZE {
            return Err(Errno::EINVAL);
        }
        let end = page_up(end);
        let mut r = self.inner.lock();
        if r.overlaps(start, end) {
            if !fixed {
                return Err(Errno::EEXIST);
            }
            for s in r.isolate(start, end) {
                r.vmas.remove(&s);
            }
            self.unmap_pages(start, end);
        }
        r.add(start, end, prot, kind);
        Ok(())
    }

    /// Adds a region of `len` bytes wherever there is room and returns its
    /// address: one step, so two threads never pick the same place.
    pub fn map_anywhere(&self, len: u64, prot: u32, kind: Kind) -> KResult<u64> {
        let len = page_up(len);
        let mut r = self.inner.lock();
        let start = r.find_free(len, self.mmap_top()).ok_or(Errno::ENOMEM)?;
        r.add(start, start + len, prot, kind);
        Ok(start)
    }

    /// The same where a 32-bit program cannot look.
    pub fn map_hidden(&self, len: u64) -> KResult<u64> {
        let mut r = self.inner.lock();
        let start = r.find_free(len, MMAP_END).ok_or(Errno::ENOMEM)?;
        r.add(start, start + len, PROT_READ | PROT_WRITE, Kind::Anon);
        Ok(start)
    }

    /// The program is a 32-bit one: nothing above 4 GiB.
    pub fn set_32bit(&self) {
        self.top.store(MMAP_END32, Ordering::Relaxed);
    }

    pub fn is_32bit(&self) -> bool {
        self.mmap_top() == MMAP_END32
    }

    fn mmap_top(&self) -> u64 {
        self.top.load(Ordering::Relaxed)
    }

    /// The end of what the program may use.
    pub fn user_end(&self) -> u64 {
        if self.is_32bit() {
            USER_END32
        } else {
            USER_END
        }
    }

    /// A free range of `len` bytes, for a caller no other thread competes
    /// with (`execve`).
    pub fn find_free(&self, len: u64) -> KResult<u64> {
        self.inner
            .lock()
            .find_free(page_up(len), self.mmap_top())
            .ok_or(Errno::ENOMEM)
    }

    /// Records the file a mapping at `start` (just made by `map`) shows,
    /// from file offset `off`: a shared mapping's pages are the file's
    /// page-cache pages; a private one's are faulted in from them.
    pub fn set_file(
        &self,
        start: u64,
        file: Arc<dyn crate::fs::Inode>,
        off: u64,
        path: Option<Arc<str>>,
    ) {
        if let Some(v) = self.inner.lock().vmas.get_mut(&start) {
            v.file = Some((file, off));
            v.path = path;
        }
    }

    /// `mremap` of the pages `[old, old + old_len)`, all in one region, to
    /// `new_len` bytes: shrinks or grows in place, or (with `may_move`)
    /// moves the pages to a free range. Returns the new address and, for
    /// a grown shared file mapping, where the new part starts with the
    /// file and file offset it should show (the caller maps those pages).
    #[allow(clippy::type_complexity)]
    pub fn remap(
        &self,
        old: u64,
        old_len: u64,
        new_len: u64,
        may_move: bool,
    ) -> KResult<(u64, Option<(u64, Arc<dyn crate::fs::Inode>, u64)>)> {
        if !old.is_multiple_of(PAGE_SIZE) || new_len == 0 || old_len == 0 {
            return Err(Errno::EINVAL);
        }
        let old_len = page_up(old_len);
        let new_len = page_up(new_len);
        let old_end = old.checked_add(old_len).ok_or(Errno::EFAULT)?;
        if new_len > USER_END || old_end > USER_END {
            return Err(Errno::ENOMEM);
        }
        if new_len <= old_len {
            if new_len < old_len {
                self.unmap(old + new_len, old_len - new_len)?;
            }
            return Ok((old, None));
        }
        let mut r = self.inner.lock();
        let vma = r.find(old).cloned().ok_or(Errno::EFAULT)?;
        if vma.end < old_end {
            return Err(Errno::EFAULT);
        }
        // (A private file mapping's new pages fault in from the file.)
        let tail_file = |start: u64| {
            vma.file
                .clone()
                .filter(|_| vma.kind == Kind::Shared)
                .map(|(f, off)| (start + old_len, f, off + (old - vma.start) + old_len))
        };
        let new_end = old + new_len;
        // In place, when the region ends here and the pages after are free.
        if vma.end == old_end && new_end <= self.user_end() && !r.overlaps(old_end, new_end) {
            r.vmas.get_mut(&vma.start).unwrap().end = new_end;
            return Ok((old, tail_file(old)));
        }
        if !may_move {
            return Err(Errno::ENOMEM);
        }
        let new = r.find_free(new_len, self.mmap_top()).ok_or(Errno::ENOMEM)?;
        let tail = tail_file(new);
        for s in r.isolate(old, old_end) {
            r.vmas.remove(&s);
        }
        r.vmas.insert(
            new,
            Vma {
                start: new,
                end: new + new_len,
                file: vma
                    .file
                    .clone()
                    .map(|(f, off)| (f, off + (old - vma.start))),
                ..vma
            },
        );
        // The pages move with their frames (and copy-on-write state).
        let mut lost = Vec::new();
        let mut a = 0;
        while a < old_len {
            if let Some(e) = paging::user_entry(self.pml4, old + a) {
                paging::unmap_user(self.pml4, old + a);
                let page_flags = e & !paging::entry_phys(e) & !flags::PRESENT;
                if paging::map_user(self.pml4, new + a, paging::entry_phys(e), page_flags).is_err()
                {
                    lost.push(paging::entry_phys(e));
                }
            }
            a += PAGE_SIZE;
        }
        tlb::flush(self.pml4, None);
        lost.into_iter().for_each(frame::free);
        Ok((new, tail))
    }

    /// `munmap`: removes every region (or part of one) in the range.
    pub fn unmap(&self, start: u64, len: u64) -> KResult<()> {
        if !start.is_multiple_of(PAGE_SIZE) || len == 0 || start >= USER_END {
            return Err(Errno::EINVAL);
        }
        let end = page_up(start.saturating_add(len)).min(USER_END);
        let mut r = self.inner.lock();
        for s in r.isolate(start, end) {
            r.vmas.remove(&s);
        }
        self.unmap_pages(start, end);
        Ok(())
    }

    /// `madvise`: does `advice` for the regions in the range, then fails
    /// with ENOMEM if parts of it are not mapped.
    pub fn advise(&self, start: u64, len: u64, advice: Advice) -> KResult<()> {
        if !start.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        let end = start
            .checked_add(len)
            .filter(|&e| e <= u64::MAX - PAGE_SIZE)
            .map(page_up)
            .ok_or(Errno::EINVAL)?;
        let mut r = self.inner.lock();
        let mut at = start;
        let mut hole = false;
        while at < end {
            let Some(v) = r.find(at) else {
                hole = true;
                match r.vmas.range(at..end).next() {
                    Some((&s, _)) => at = s,
                    None => break,
                }
                continue;
            };
            let upto = v.end.min(end);
            let private = v.kind != Kind::Shared && v.file.is_none();
            match advice {
                Advice::Hint => {}
                Advice::Free | Advice::Fork(OnFork::Wipe) if !private => {
                    return Err(Errno::EINVAL);
                }
                // (Shared pages stay as they are in the file or the shared
                // memory; the loader's own regions are its only copy.)
                Advice::DontNeed | Advice::Free => {
                    if v.kind != Kind::Shared && v.kind != Kind::Image {
                        self.unmap_pages(at, upto);
                    }
                }
                Advice::Fork(f) => {
                    for s in r.isolate(at, upto) {
                        r.vmas.get_mut(&s).unwrap().on_fork = f;
                    }
                }
            }
            at = upto;
        }
        if hole { Err(Errno::ENOMEM) } else { Ok(()) }
    }

    /// `mprotect`: every page in the range must be in some region.
    pub fn protect(&self, start: u64, len: u64, prot: u32) -> KResult<()> {
        if !start.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        let end = page_up(start.checked_add(len).ok_or(Errno::ENOMEM)?);
        if end > USER_END {
            return Err(Errno::ENOMEM);
        }
        let mut r = self.inner.lock();
        // Linux: ENOMEM if part of the range is not mapped.
        let mut a = start;
        while a < end {
            let v = r.find(a).ok_or(Errno::ENOMEM)?;
            a = v.end;
        }
        let mut lost = false;
        for s in r.isolate(start, end) {
            let v = r.vmas.get_mut(&s).unwrap();
            v.prot = prot;
            let (vs, ve, fl) = (v.start, v.end, v.page_flags());
            let mut p = vs;
            while p < ve {
                lost |= paging::protect_user(self.pml4, p, fl);
                p += PAGE_SIZE;
            }
        }
        if lost {
            tlb::flush(self.pml4, None);
        }
        Ok(())
    }

    /// Whether every page from `start` (rounded down) for `len` bytes is in
    /// some region (`mlock`'s ENOMEM check).
    pub fn covers(&self, start: u64, len: u64) -> bool {
        let start = start & !(PAGE_SIZE - 1);
        let Some(end) = start.checked_add(len).map(page_up) else {
            return false;
        };
        if end > USER_END {
            return false;
        }
        let r = self.inner.lock();
        let mut a = start;
        while a < end {
            match r.find(a) {
                Some(v) => a = v.end,
                None => return false,
            }
        }
        true
    }

    /// Sets where the `brk` heap starts (just after the executable).
    pub fn init_brk(&self, at: u64) {
        let mut r = self.inner.lock();
        r.brk_start = page_up(at);
        r.brk = r.brk_start;
    }

    /// `brk`: moves the end of the heap; returns the (possibly unchanged)
    /// end, as Linux does.
    pub fn brk(&self, new: u64) -> u64 {
        let mut r = self.inner.lock();
        let (start, old) = (r.brk_start, r.brk);
        if new < start || new > self.mmap_top() {
            return old;
        }
        let (old_top, new_top) = (page_up(old), page_up(new));
        if new_top > old_top {
            if r.overlaps(old_top, new_top) {
                return old;
            }
            // Extend the heap region (or create it).
            let prev = r.find(old_top - 1).cloned();
            match prev {
                Some(v) if v.kind == Kind::Heap && v.end == old_top => {
                    r.vmas.get_mut(&v.start).unwrap().end = new_top;
                }
                _ => {
                    r.vmas.insert(
                        old_top,
                        Vma {
                            start: old_top,
                            end: new_top,
                            prot: PROT_READ | PROT_WRITE,
                            kind: Kind::Heap,
                            file: None,
                            path: None,
                            on_fork: OnFork::Copy,
                        },
                    );
                }
            }
        } else if new_top < old_top {
            for s in r.isolate(new_top, old_top) {
                r.vmas.remove(&s);
            }
            self.unmap_pages(new_top, old_top);
        }
        r.brk = new;
        new
    }

    /// Maps the page holding `addr` if a region allows the access. Returns
    /// the page's frame. `force` ignores the protection (for the kernel
    /// filling in a read-only executable segment). A new empty page is made
    /// of `spare` if there is one.
    fn fault_in(
        &self,
        r: &Regions,
        addr: u64,
        write: bool,
        exec: bool,
        force: bool,
        spare: &mut Option<u64>,
    ) -> KResult<u64> {
        let pml4 = self.pml4;
        let page = page_down(addr);
        let vma = r.find(addr).ok_or(Errno::EFAULT)?;
        if !force && !vma.allows(write, exec) {
            return Err(Errno::EFAULT);
        }
        if let Some(e) = paging::user_entry(pml4, page) {
            if write && e & flags::COW != 0 {
                return self.break_cow(page, e, vma.page_flags());
            }
            return Ok(paging::entry_phys(e));
        }
        self.new_pages.fetch_add(1, Ordering::Relaxed);
        // A private file mapping shows the file's page-cache page,
        // copy-on-write; the first write (or a write fault) copies it.
        if vma.kind != Kind::Shared
            && let Some((file, off)) = &vma.file
        {
            let pos = off + (page - vma.start);
            if pos < file.size() {
                // (`page` takes a reference: this mapping's, or ours to
                // drop after copying.)
                let cached = crate::fs::pagecache::get(file).page(pos / PAGE_SIZE)?;
                if !write {
                    let fl = (vma.page_flags() & !flags::WRITABLE) | flags::COW;
                    if paging::map_user(pml4, page, cached, fl).is_err() {
                        frame::free(cached);
                        return Err(Errno::ENOMEM);
                    }
                    return Ok(cached);
                }
                let copy = frame::alloc_copy(cached);
                frame::free(cached);
                let phys = copy.ok_or(Errno::ENOMEM)?;
                if paging::map_user(pml4, page, phys, vma.page_flags()).is_err() {
                    frame::free(phys);
                    return Err(Errno::ENOMEM);
                }
                return Ok(phys);
            }
        }
        let phys = spare
            .take()
            .or_else(frame::alloc_zeroed)
            .ok_or(Errno::ENOMEM)?;
        if paging::map_user(pml4, page, phys, vma.page_flags()).is_err() {
            frame::free(phys);
            return Err(Errno::ENOMEM);
        }
        Ok(phys)
    }

    /// The first write to a copy-on-write page: copy it, unless this
    /// address space is the last one holding the frame, which can simply
    /// take it over. Returns the frame now mapped.
    fn break_cow(&self, page: u64, entry: u64, page_flags: u64) -> KResult<u64> {
        let pml4 = self.pml4;
        let old = paging::entry_phys(entry);
        if frame::ref_count(old) == 1 {
            paging::set_user_entry(pml4, page, old | page_flags | flags::PRESENT);
            return Ok(old);
        }
        let new = frame::alloc_copy(old).ok_or(Errno::ENOMEM)?;
        self.new_pages.fetch_add(1, Ordering::Relaxed);
        // First every CPU forgets the old page, and only then is there a new
        // one: or a thread could write to that while another still reads the
        // old one, and misses what was written before something it does see.
        // (Whoever touches the page meanwhile faults, and waits for us.)
        paging::set_user_entry(pml4, page, 0);
        tlb::flush(pml4, Some(page));
        paging::set_user_entry(pml4, page, new | page_flags | flags::PRESENT);
        frame::free(old);
        Ok(new)
    }

    /// A copy of this address space for `fork`: the same regions, every
    /// page shared copy-on-write.
    pub fn fork(&self) -> KResult<Arc<Self>> {
        let r = self.inner.lock();
        let pml4 = paging::new_user_pml4().ok_or(Errno::ENOMEM)?;
        let child = Arc::new(Self {
            pml4,
            new_pages: AtomicU64::new(0),
            top: AtomicU64::new(self.mmap_top()),
            start: SpinLock::new(self.start_info()),
            inner: Mutex::new(Regions {
                vmas: r.vmas.clone(),
                brk_start: r.brk_start,
                brk: r.brk,
            }),
        });
        let result = paging::fork_user(self.pml4, pml4);
        // Our writable pages just became read-only, on every CPU.
        tlb::flush(self.pml4, None);
        result.map_err(|_| Errno::ENOMEM)?;
        {
            let mut c = child.inner.lock();
            for v in r.vmas.values().filter(|v| v.on_fork != OnFork::Copy) {
                child.unmap_pages(v.start, v.end);
                if v.on_fork == OnFork::Skip {
                    c.vmas.remove(&v.start);
                }
            }
        }
        Ok(child)
    }

    /// Resolves a user page fault. Returns false if the access is invalid
    /// (the program gets SIGSEGV).
    pub fn handle_fault(&self, addr: u64, write: bool, exec: bool) -> bool {
        if addr >= USER_END {
            return false;
        }
        // Most writes to a page not there yet want an empty one. It is
        // cleared before the lock is taken, so that threads that do so at
        // once need not wait for each other's.
        let mut spare = None;
        if write && !paging::seems_present(self.pml4, page_down(addr)) {
            spare = frame::alloc_zeroed();
        }
        let done = self.resolve(addr, write, exec, &mut spare);
        if let Some(phys) = spare {
            frame::free(phys);
        }
        done
    }

    fn resolve(&self, addr: u64, write: bool, exec: bool, spare: &mut Option<u64>) -> bool {
        let r = self.inner.lock();
        let Some(vma) = r.find(addr) else {
            return false;
        };
        if !vma.allows(write, exec) {
            return false;
        }
        if let Some(e) = paging::user_entry(self.pml4, page_down(addr)) {
            if write && e & flags::COW != 0 {
                return self.break_cow(page_down(addr), e, vma.page_flags()).is_ok();
            }
            // Present, and the region allows the access: the entry's flags
            // are stale (they should not be). Make them match and retry.
            paging::protect_user(self.pml4, page_down(addr), vma.page_flags());
            return true;
        }
        self.fault_in(&r, addr, write, exec, false, spare).is_ok()
    }

    /// Walks `[addr, addr + len)` page by page, giving `f` each piece's
    /// kernel pointer and its offset in the range.
    fn each_page(
        &self,
        addr: u64,
        len: usize,
        write: bool,
        force: bool,
        mut f: impl FnMut(*mut u8, usize, usize),
    ) -> KResult<()> {
        if len == 0 {
            return Ok(());
        }
        let end = addr.checked_add(len as u64).ok_or(Errno::EFAULT)?;
        if end > USER_END {
            return Err(Errno::EFAULT);
        }
        let r = self.inner.lock();
        let mut done = 0usize;
        while done < len {
            let a = addr + done as u64;
            let in_page = (PAGE_SIZE - a % PAGE_SIZE).min((len - done) as u64) as usize;
            let phys = self.fault_in(&r, a, write, false, force, &mut None)?;
            f(
                unsafe { phys_to_virt(phys).add((a % PAGE_SIZE) as usize) },
                done,
                in_page,
            );
            done += in_page;
        }
        Ok(())
    }

    /// Copies from user memory into `buf`.
    pub fn copy_from(&self, addr: u64, buf: &mut [u8]) -> KResult<()> {
        self.each_page(addr, buf.len(), false, false, |p, off, n| unsafe {
            core::ptr::copy_nonoverlapping(p, buf.as_mut_ptr().add(off), n)
        })
    }

    /// Copies `data` into user memory.
    pub fn copy_to(&self, addr: u64, data: &[u8]) -> KResult<()> {
        self.each_page(addr, data.len(), true, false, |p, off, n| unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr().add(off), p, n)
        })
    }

    /// An atomic read-modify-write of the word at `addr`; returns the old
    /// value.
    pub fn update_u32(&self, addr: u64, f: impl Fn(u32) -> u32) -> KResult<u32> {
        if !addr.is_multiple_of(4) {
            return Err(Errno::EINVAL);
        }
        let mut old = 0;
        self.each_page(addr, 4, true, false, |p, _, _| {
            let word = unsafe { AtomicU32::from_ptr(p.cast()) };
            let (Ok(v) | Err(v)) =
                word.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(f(v)));
            old = v;
        })?;
        Ok(old)
    }

    /// Writes `data` whatever the region's protection (loading executables).
    pub fn fill(&self, addr: u64, data: &[u8]) -> KResult<()> {
        self.each_page(addr, data.len(), true, true, |p, off, n| unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr().add(off), p, n)
        })
    }

    pub fn read<T: Pod>(&self, addr: u64) -> KResult<T> {
        let mut v = core::mem::MaybeUninit::<T>::zeroed();
        let bytes =
            unsafe { core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, size_of::<T>()) };
        self.copy_from(addr, bytes)?;
        Ok(unsafe { v.assume_init() })
    }

    pub fn write<T: Pod>(&self, addr: u64, v: &T) -> KResult<()> {
        self.copy_to(addr, crate::abi::as_bytes(v))
    }

    /// A NUL-terminated string from user memory, at most `max` bytes.
    pub fn read_cstr(&self, addr: u64, max: usize) -> KResult<String> {
        let mut out = Vec::new();
        let mut a = addr;
        loop {
            let mut chunk = [0u8; 64];
            let n = (PAGE_SIZE - a % PAGE_SIZE).min(64) as usize;
            self.copy_from(a, &mut chunk[..n])?;
            if let Some(i) = chunk[..n].iter().position(|&b| b == 0) {
                out.extend_from_slice(&chunk[..i]);
                break;
            }
            out.extend_from_slice(&chunk[..n]);
            if out.len() > max {
                return Err(Errno::ENAMETOOLONG);
            }
            a += n as u64;
        }
        String::from_utf8(out).map_err(|_| Errno::EINVAL)
    }

    /// How many pages were mapped since the last call.
    pub fn take_new_pages(&self) -> u64 {
        match self.new_pages.load(Ordering::Relaxed) {
            0 => 0,
            _ => self.new_pages.swap(0, Ordering::Relaxed),
        }
    }

    /// Bytes mapped now, a page others hold as well counted in shares.
    pub fn share_bytes(&self) -> u64 {
        let _r = self.inner.lock();
        paging::share_user(self.pml4)
    }

    /// Pages mapped now (the resident set).
    pub fn resident_pages(&self) -> u64 {
        let _r = self.inner.lock();
        paging::count_user(self.pml4)
    }

    /// The regions, for diagnostics and tests.
    pub fn regions(&self) -> Vec<Vma> {
        self.inner.lock().vmas.values().cloned().collect()
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        paging::free_user_pml4(self.pml4);
    }
}
