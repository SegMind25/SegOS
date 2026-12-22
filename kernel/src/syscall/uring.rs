//! io_uring, the synchronous subset: `io_uring_setup` makes the rings
//! (one region for both ring headers, the completions and the submission
//! array, another for the submission entries, mapped as Linux's
//! IORING_OFF_* offsets name them), `io_uring_enter` runs the submitted
//! entries one after the other in the caller and posts their completions,
//! and `io_uring_register` answers IORING_REGISTER_PROBE.
//!
//! The operations are the file ones programs hand to a ring (libuv's
//! file system calls): NOP, READ, WRITE, READV, WRITEV, FSYNC, OPENAT,
//! CLOSE, STATX, FADVISE, MADVISE, RENAMEAT, UNLINKAT, MKDIRAT,
//! SYMLINKAT, LINKAT. Each runs as the system call it stands for; links
//! (IOSQE_IO_LINK) cancel the rest of a chain after a failure.
//! Everything else completes with -EINVAL, as a kernel without the
//! operation would answer.

use super::{Ctx, fs};
use crate::abi::{Errno, KResult, Pod};
use crate::fs::{File, FileType, Inode, poll};
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use crate::sync::Mutex;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering, fence};

const IORING_MAX_ENTRIES: u32 = 32768;
const IORING_MAX_CQ_ENTRIES: u32 = 2 * IORING_MAX_ENTRIES;

const IORING_SETUP_CQSIZE: u32 = 1 << 3;
const IORING_SETUP_CLAMP: u32 = 1 << 4;
const IORING_SETUP_SUBMIT_ALL: u32 = 1 << 7;
const IORING_SETUP_COOP_TASKRUN: u32 = 1 << 8;
const IORING_SETUP_TASKRUN_FLAG: u32 = 1 << 9;
const IORING_SETUP_SINGLE_ISSUER: u32 = 1 << 12;
/// Flags that change nothing when every entry completes at submission.
const SETUP_OK: u32 = IORING_SETUP_CQSIZE
    | IORING_SETUP_CLAMP
    | IORING_SETUP_SUBMIT_ALL
    | IORING_SETUP_COOP_TASKRUN
    | IORING_SETUP_TASKRUN_FLAG
    | IORING_SETUP_SINGLE_ISSUER;

const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;
const IORING_FEAT_NODROP: u32 = 1 << 1;
const IORING_FEAT_SUBMIT_STABLE: u32 = 1 << 2;
const IORING_FEAT_RW_CUR_POS: u32 = 1 << 3;

const IORING_OFF_SQ_RING: u64 = 0;
const IORING_OFF_CQ_RING: u64 = 0x800_0000;
const IORING_OFF_SQES: u64 = 0x1000_0000;

const IORING_ENTER_GETEVENTS: u32 = 1 << 0;
const IORING_ENTER_SQ_WAKEUP: u32 = 1 << 1;
const IORING_ENTER_SQ_WAIT: u32 = 1 << 2;

const IOSQE_FIXED_FILE: u8 = 1 << 0;
const IOSQE_IO_DRAIN: u8 = 1 << 1;
const IOSQE_IO_LINK: u8 = 1 << 2;
const IOSQE_IO_HARDLINK: u8 = 1 << 3;
const IOSQE_ASYNC: u8 = 1 << 4;
const IOSQE_BUFFER_SELECT: u8 = 1 << 5;
const IOSQE_CQE_SKIP_SUCCESS: u8 = 1 << 6;

const IORING_FSYNC_DATASYNC: u32 = 1;
const IORING_REGISTER_PROBE: u32 = 8;
const IO_URING_OP_SUPPORTED: u16 = 1;

/// Opcodes (`enum io_uring_op`).
mod op {
    pub const NOP: u8 = 0;
    pub const READV: u8 = 1;
    pub const WRITEV: u8 = 2;
    pub const FSYNC: u8 = 3;
    pub const OPENAT: u8 = 18;
    pub const CLOSE: u8 = 19;
    pub const STATX: u8 = 21;
    pub const READ: u8 = 22;
    pub const WRITE: u8 = 23;
    pub const FADVISE: u8 = 24;
    pub const MADVISE: u8 = 25;
    pub const RENAMEAT: u8 = 35;
    pub const UNLINKAT: u8 = 36;
    pub const MKDIRAT: u8 = 37;
    pub const SYMLINKAT: u8 = 38;
    pub const LINKAT: u8 = 39;
    /// IORING_OP_LAST on Linux 6.x: probes report this many.
    pub const LAST: u8 = 58;
    pub const SUPPORTED: [u8; 16] = [
        NOP, READV, WRITEV, FSYNC, OPENAT, CLOSE, STATX, READ, WRITE, FADVISE, MADVISE, RENAMEAT,
        UNLINKAT, MKDIRAT, SYMLINKAT, LINKAT,
    ];
}

/// `struct io_sqring_offsets`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SqOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    flags: u32,
    dropped: u32,
    array: u32,
    resv1: u32,
    user_addr: u64,
}

/// `struct io_cqring_offsets`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CqOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    overflow: u32,
    cqes: u32,
    flags: u32,
    resv1: u32,
    user_addr: u64,
}

/// `struct io_uring_params`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Params {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: SqOffsets,
    cq_off: CqOffsets,
}

/// `struct io_uring_sqe`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sqe {
    opcode: u8,
    flags: u8,
    ioprio: u16,
    fd: i32,
    off: u64,
    addr: u64,
    len: u32,
    op_flags: u32,
    user_data: u64,
    buf_index: u16,
    personality: u16,
    file_index: i32,
    addr3: u64,
    pad: u64,
}

unsafe impl Pod for Params {}
unsafe impl Pod for Sqe {}

const _: () = assert!(size_of::<Params>() == 120);
const _: () = assert!(size_of::<Sqe>() == 64);

// The ring region's layout (offsets reported in the params).
const SQ_HEAD: usize = 0;
const SQ_TAIL: usize = 64;
const CQ_HEAD: usize = 128;
const CQ_TAIL: usize = 192;
const SQ_MASK: usize = 256;
const CQ_MASK: usize = 260;
const SQ_ENTRIES: usize = 264;
const CQ_ENTRIES: usize = 268;
const SQ_DROPPED: usize = 272;
const SQ_FLAGS: usize = 276;
const CQ_FLAGS: usize = 280;
const CQ_OVERFLOW: usize = 284;
const CQES: usize = 320;
const CQE_SIZE: usize = 16;

/// Pages of memory the kernel reads and writes for the program.
struct Region {
    frames: Vec<u64>,
}

impl Region {
    fn new(bytes: usize) -> KResult<Region> {
        let pages = bytes.div_ceil(PAGE_SIZE as usize);
        let mut frames = Vec::with_capacity(pages);
        for _ in 0..pages {
            match frame::alloc_zeroed() {
                Some(f) => frames.push(f),
                None => {
                    frames.into_iter().for_each(frame::free);
                    return Err(Errno::ENOMEM);
                }
            }
        }
        Ok(Region { frames })
    }

    fn ptr(&self, off: usize) -> *mut u8 {
        let page = self.frames[off / PAGE_SIZE as usize];
        unsafe { phys_to_virt(page).add(off % PAGE_SIZE as usize) }
    }

    /// The 32-bit word at `off` (4-aligned, so within one page).
    fn word(&self, off: usize) -> &core::sync::atomic::AtomicU32 {
        unsafe { &*(self.ptr(off) as *const core::sync::atomic::AtomicU32) }
    }

    fn read<T: Pod>(&self, off: usize) -> T {
        // SAFETY: Pod types are valid for any bytes.
        let mut v: T = unsafe { core::mem::zeroed() };
        let bytes =
            unsafe { core::slice::from_raw_parts_mut(&mut v as *mut T as *mut u8, size_of::<T>()) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = unsafe { *self.ptr(off + i) };
        }
        v
    }

    fn write_bytes(&self, off: usize, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            unsafe { *self.ptr(off + i) = *b };
        }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        self.frames.drain(..).for_each(frame::free);
    }
}

struct Cqe {
    user_data: u64,
    res: i32,
}

pub struct Ring {
    ino: u64,
    sq_entries: u32,
    cq_entries: u32,
    sq_array: usize,
    rings: Region,
    sqes: Region,
    /// Submission is one caller at a time; completions that did not fit
    /// wait here (IORING_FEAT_NODROP).
    lock: Mutex<VecDeque<Cqe>>,
    generation: AtomicU64,
}

static NEXT_INO: AtomicU64 = AtomicU64::new(1);

impl Ring {
    fn create(sq: u32, cq: u32) -> KResult<Arc<Ring>> {
        let sq_array = (CQES + cq as usize * CQE_SIZE).next_multiple_of(64);
        let rings = Region::new(sq_array + sq as usize * 4)?;
        let sqes = Region::new(sq as usize * size_of::<Sqe>())?;
        rings.word(SQ_MASK).store(sq - 1, Ordering::Relaxed);
        rings.word(CQ_MASK).store(cq - 1, Ordering::Relaxed);
        rings.word(SQ_ENTRIES).store(sq, Ordering::Relaxed);
        rings.word(CQ_ENTRIES).store(cq, Ordering::Relaxed);
        Ok(Arc::new(Ring {
            ino: NEXT_INO.fetch_add(1, Ordering::Relaxed),
            sq_entries: sq,
            cq_entries: cq,
            sq_array,
            rings,
            sqes,
            lock: Mutex::new(VecDeque::new()),
            generation: AtomicU64::new(0),
        }))
    }

    fn cq_ready(&self) -> u32 {
        let tail = self.rings.word(CQ_TAIL).load(Ordering::Acquire);
        let head = self.rings.word(CQ_HEAD).load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }

    /// Posts a completion, or keeps it until there is room.
    fn post(&self, overflow: &mut VecDeque<Cqe>, c: Cqe) {
        self.flush(overflow);
        if !overflow.is_empty() || self.cq_ready() >= self.cq_entries {
            overflow.push_back(c);
            return;
        }
        self.write_cqe(&c);
    }

    fn write_cqe(&self, c: &Cqe) {
        let tail = self.rings.word(CQ_TAIL).load(Ordering::Relaxed);
        let at = CQES + (tail & (self.cq_entries - 1)) as usize * CQE_SIZE;
        let mut rec = [0u8; CQE_SIZE];
        rec[0..8].copy_from_slice(&c.user_data.to_le_bytes());
        rec[8..12].copy_from_slice(&c.res.to_le_bytes());
        self.rings.write_bytes(at, &rec);
        fence(Ordering::Release);
        self.rings
            .word(CQ_TAIL)
            .store(tail.wrapping_add(1), Ordering::Release);
    }

    /// Moves kept completions into the ring as room appears.
    fn flush(&self, overflow: &mut VecDeque<Cqe>) {
        while !overflow.is_empty() && self.cq_ready() < self.cq_entries {
            let c = overflow.pop_front().unwrap();
            self.write_cqe(&c);
        }
    }

    /// Runs up to `n` submitted entries; how many were consumed.
    fn submit(&self, ctx: &Ctx, n: u32) -> u32 {
        let mut overflow = self.lock.lock();
        let mask = self.sq_entries - 1;
        let mut head = self.rings.word(SQ_HEAD).load(Ordering::Relaxed);
        let tail = self.rings.word(SQ_TAIL).load(Ordering::Acquire);
        let mut done = 0;
        // In a failed chain: the rest of it is cancelled.
        let mut cancel = false;
        while done < n && head != tail {
            let idx = self
                .rings
                .word(self.sq_array + (head & mask) as usize * 4)
                .load(Ordering::Acquire);
            head = head.wrapping_add(1);
            done += 1;
            if idx >= self.sq_entries {
                let d = self.rings.word(SQ_DROPPED);
                d.store(d.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
                continue;
            }
            let sqe: Sqe = self.sqes.read(idx as usize * size_of::<Sqe>());
            let linked = sqe.flags & (IOSQE_IO_LINK | IOSQE_IO_HARDLINK) != 0;
            let res = if cancel {
                -Errno::ECANCELED.0
            } else {
                match run(ctx, &sqe) {
                    Ok(v) => v as i32,
                    // (An interrupted wait is EINTR here: nothing restarts.)
                    Err(Errno::ERESTARTSYS) => -Errno::EINTR.0,
                    Err(e) => -e.0,
                }
            };
            // A failure breaks a soft link; anything ends at the chain's
            // last entry.
            cancel = linked && (cancel || (res < 0 && sqe.flags & IOSQE_IO_HARDLINK == 0));
            if res >= 0 && sqe.flags & IOSQE_CQE_SKIP_SUCCESS != 0 {
                continue;
            }
            self.post(
                &mut overflow,
                Cqe {
                    user_data: sqe.user_data,
                    res,
                },
            );
        }
        self.rings.word(SQ_HEAD).store(head, Ordering::Release);
        self.rings
            .word(CQ_OVERFLOW)
            .store(overflow.len() as u32, Ordering::Relaxed);
        drop(overflow);
        self.generation.fetch_add(1, Ordering::Release);
        crate::fs::poll_notify();
        done
    }
}

/// Runs one entry as the system call it stands for.
fn run(ctx: &Ctx, s: &Sqe) -> KResult<u64> {
    if s.flags & (IOSQE_FIXED_FILE | IOSQE_BUFFER_SELECT) != 0 {
        return Err(Errno::EINVAL);
    }
    let _ = (IOSQE_IO_DRAIN, IOSQE_ASYNC); // ordered and synchronous anyway
    let fd = s.fd;
    // READ/WRITE at offset -1: the file position.
    let at_pos = s.off == u64::MAX;
    match s.opcode {
        op::NOP => Ok(0),
        op::READ if at_pos => fs::read(ctx, fd, s.addr, s.len as u64),
        op::READ => fs::pread(ctx, fd, s.addr, s.len as u64, s.off as i64),
        op::WRITE if at_pos => fs::write(ctx, fd, s.addr, s.len as u64),
        op::WRITE => fs::pwrite(ctx, fd, s.addr, s.len as u64, s.off as i64),
        op::READV if at_pos => fs::readv(ctx, fd, s.addr, s.len as u64),
        op::WRITEV if at_pos => fs::writev(ctx, fd, s.addr, s.len as u64),
        op::READV | op::WRITEV => {
            // One positioned transfer per vector.
            let write = s.opcode == op::WRITEV;
            let mut total = 0u64;
            for v in fs::iovecs(ctx, s.addr, s.len as u64)? {
                let off = (s.off + total) as i64;
                let n = if write {
                    fs::pwrite(ctx, fd, v.base, v.len, off)
                } else {
                    fs::pread(ctx, fd, v.base, v.len, off)
                };
                match n {
                    Ok(n) => {
                        total += n;
                        if n < v.len {
                            break;
                        }
                    }
                    Err(_) if total > 0 => break,
                    Err(e) => return Err(e),
                }
            }
            Ok(total)
        }
        op::FSYNC if s.op_flags & !IORING_FSYNC_DATASYNC != 0 => Err(Errno::EINVAL),
        op::FSYNC => fs::fsync(ctx, fd),
        op::OPENAT => fs::openat(ctx, fd, s.addr, s.op_flags, s.len),
        op::CLOSE => fs::close(ctx, fd),
        op::STATX => fs::statx(ctx, fd, s.addr, s.op_flags, s.off),
        op::FADVISE => Ok(0),
        op::MADVISE => super::mem::madvise(ctx, s.addr, s.len as u64, s.op_flags),
        op::RENAMEAT => fs::renameat(ctx, fd, s.addr, s.len as i32, s.off, s.op_flags),
        op::UNLINKAT => fs::unlinkat(ctx, fd, s.addr, s.op_flags),
        op::MKDIRAT => fs::mkdirat(ctx, fd, s.addr, s.len),
        op::SYMLINKAT => fs::symlinkat(ctx, s.addr, fd, s.off),
        op::LINKAT => fs::linkat(ctx, fd, s.addr, s.len as i32, s.off),
        _ => Err(Errno::EINVAL),
    }
}

impl Inode for Ring {
    fn file_type(&self) -> FileType {
        FileType::Fifo
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        crate::fs::event::DEV_ANON
    }
    fn perm(&self) -> u32 {
        0o600
    }
    fn seekable(&self) -> bool {
        false
    }
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn write_at(&self, _off: u64, _data: &[u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn anon_name(&self) -> Option<&'static str> {
        Some("[io_uring]")
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
    /// Readable while completions wait.
    fn poll(&self) -> u16 {
        if self.cq_ready() > 0 {
            poll::POLLIN | poll::POLLOUT
        } else {
            poll::POLLOUT
        }
    }
    fn poll_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    fn mmap_frames(&self, off: u64, pages: u64) -> Option<KResult<Vec<u64>>> {
        let region = match off {
            IORING_OFF_SQ_RING | IORING_OFF_CQ_RING => &self.rings,
            IORING_OFF_SQES => &self.sqes,
            _ => return Some(Err(Errno::EINVAL)),
        };
        if pages as usize > region.frames.len() {
            return Some(Err(Errno::EINVAL));
        }
        Some(Ok(region.frames[..pages as usize].to_vec()))
    }
}

/// `io_uring_setup(entries, params)`.
pub fn setup(ctx: &Ctx, entries: u32, params: u64) -> KResult<u64> {
    let mut p: Params = ctx.mm().read(params)?;
    if p.resv.iter().any(|&r| r != 0) || p.flags & !SETUP_OK != 0 {
        return Err(Errno::EINVAL);
    }
    let clamp = p.flags & IORING_SETUP_CLAMP != 0;
    let mut sq = entries;
    if sq == 0 || (sq > IORING_MAX_ENTRIES && !clamp) {
        return Err(Errno::EINVAL);
    }
    sq = sq.min(IORING_MAX_ENTRIES).next_power_of_two();
    let cq = if p.flags & IORING_SETUP_CQSIZE != 0 {
        let c = p.cq_entries;
        if c == 0 || (c > IORING_MAX_CQ_ENTRIES && !clamp) {
            return Err(Errno::EINVAL);
        }
        let c = c.min(IORING_MAX_CQ_ENTRIES).next_power_of_two();
        if c < sq {
            return Err(Errno::EINVAL);
        }
        c
    } else {
        2 * sq
    };
    let ring = Ring::create(sq, cq)?;
    p.sq_entries = sq;
    p.cq_entries = cq;
    p.features = IORING_FEAT_SINGLE_MMAP
        | IORING_FEAT_NODROP
        | IORING_FEAT_SUBMIT_STABLE
        | IORING_FEAT_RW_CUR_POS;
    p.sq_off = SqOffsets {
        head: SQ_HEAD as u32,
        tail: SQ_TAIL as u32,
        ring_mask: SQ_MASK as u32,
        ring_entries: SQ_ENTRIES as u32,
        flags: SQ_FLAGS as u32,
        dropped: SQ_DROPPED as u32,
        array: ring.sq_array as u32,
        ..Default::default()
    };
    p.cq_off = CqOffsets {
        head: CQ_HEAD as u32,
        tail: CQ_TAIL as u32,
        ring_mask: CQ_MASK as u32,
        ring_entries: CQ_ENTRIES as u32,
        overflow: CQ_OVERFLOW as u32,
        cqes: CQES as u32,
        flags: CQ_FLAGS as u32,
        ..Default::default()
    };
    ctx.mm().write(params, &p)?;
    use crate::abi::open::O_RDWR;
    let file = File::new(ring, O_RDWR);
    let fd = ctx.process().files.lock().alloc(0, file, true)?;
    Ok(fd as u64)
}

fn ring_of(ctx: &Ctx, fd: i32) -> KResult<Arc<File>> {
    let f = ctx.process().files.lock().get(fd)?;
    if f.inode
        .as_any()
        .and_then(|a| a.downcast_ref::<Ring>())
        .is_none()
    {
        return Err(Errno::EOPNOTSUPP);
    }
    Ok(f)
}

/// `io_uring_enter(fd, to_submit, min_complete, flags, arg, argsz)`.
pub fn enter(ctx: &Ctx, fd: i32, to_submit: u32, min_complete: u32, flags: u32) -> KResult<u64> {
    let f = ring_of(ctx, fd)?;
    let ring = f.inode.as_any().unwrap().downcast_ref::<Ring>().unwrap();
    if flags & !(IORING_ENTER_GETEVENTS | IORING_ENTER_SQ_WAKEUP | IORING_ENTER_SQ_WAIT) != 0 {
        return Err(Errno::EINVAL);
    }
    let submitted = if to_submit > 0 {
        ring.submit(ctx, to_submit)
    } else {
        0
    };
    if flags & IORING_ENTER_GETEVENTS != 0 {
        let mut overflow = ring.lock.lock();
        ring.flush(&mut overflow);
        ring.rings
            .word(CQ_OVERFLOW)
            .store(overflow.len() as u32, Ordering::Relaxed);
        // Nothing is ever in flight: what has completed is all there is.
        let _ = min_complete;
    }
    Ok(submitted as u64)
}

/// `io_uring_register(fd, opcode, arg, nr_args)`: IORING_REGISTER_PROBE.
pub fn register(ctx: &Ctx, fd: i32, opcode: u32, arg: u64, nr_args: u32) -> KResult<u64> {
    ring_of(ctx, fd)?;
    match opcode {
        IORING_REGISTER_PROBE => {
            let nr = nr_args.min(256) as usize;
            // struct io_uring_probe: last_op, ops_len, then 8-byte ops.
            let mut buf = alloc::vec![0u8; 16 + nr * 8];
            ctx.mm().copy_from(arg, &mut buf)?;
            if buf.iter().any(|&b| b != 0) {
                return Err(Errno::EINVAL);
            }
            buf[0] = op::LAST - 1;
            buf[1] = nr.min(op::LAST as usize) as u8;
            for i in 0..nr.min(op::LAST as usize) {
                let at = 16 + i * 8;
                buf[at] = i as u8;
                if op::SUPPORTED.contains(&(i as u8)) {
                    buf[at + 2..at + 4].copy_from_slice(&IO_URING_OP_SUPPORTED.to_le_bytes());
                }
            }
            ctx.mm().copy_to(arg, &buf)?;
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::*;

    /// Completions go into the ring in order, wait when it is full, and
    /// follow the reader's head.
    pub(crate) fn completion_ring() {
        let r = Ring::create(2, 4).unwrap();
        let mut over = VecDeque::new();
        for i in 0..6 {
            r.post(
                &mut over,
                Cqe {
                    user_data: i,
                    res: i as i32,
                },
            );
        }
        assert_eq!((r.cq_ready(), over.len()), (4, 2));
        let first: u64 = r.rings.read(CQES);
        assert_eq!(first, 0);
        // The reader takes two: two more move in.
        r.rings.word(CQ_HEAD).store(2, Ordering::Release);
        r.flush(&mut over);
        assert_eq!((r.cq_ready(), over.len()), (4, 0));
        let fifth: u64 = r.rings.read(CQES);
        assert_eq!(fifth, 4);
    }
}
