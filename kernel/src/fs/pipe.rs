//! Pipes: `pipe2` and named FIFOs.
//!
//! A pipe is a 64 KiB buffer with a read end and a write end. Reading an
//! empty pipe sleeps until data arrives or every writer has closed (then
//! it reads end-of-file); writing a full one sleeps until a reader makes
//! room. Writes of up to PIPE_BUF bytes are never interleaved with other
//! writers'. Writing with no reader left gets SIGPIPE and EPIPE.

use super::{FileType, Inode, new_ino, poll, poll_key, poll_notify_keys};
use crate::abi::{Errno, KResult};
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Capacity (Linux's default: 16 pages).
const CAPACITY: usize = 64 * 1024;
/// Writes up to this size are atomic (POSIX PIPE_BUF).
pub const PIPE_BUF: usize = 4096;

pub struct Pipe {
    ino: u64,
    /// Its creator, who may open it again (`/dev/fd/N`).
    owner: SpinLock<(u32, u32)>,
    buf: SpinLock<VecDeque<u8>>,
    readers: AtomicUsize,
    writers: AtomicUsize,
    /// How many times each side was ever opened: an open of a FIFO that
    /// waits for the other side sees one that came and went.
    reader_opens: AtomicU64,
    writer_opens: AtomicU64,
    read_wait: WaitQueue,
    write_wait: WaitQueue,
    /// Bumped on every change (edge-triggered epoll).
    generation: AtomicU64,
}

impl Pipe {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ino: new_ino(),
            owner: SpinLock::new(super::perm::fs_ids()),
            buf: SpinLock::new(VecDeque::new()),
            readers: AtomicUsize::new(0),
            writers: AtomicUsize::new(0),
            reader_opens: AtomicU64::new(0),
            writer_opens: AtomicU64::new(0),
            read_wait: WaitQueue::new(),
            write_wait: WaitQueue::new(),
            generation: AtomicU64::new(0),
        })
    }

    fn end(self: &Arc<Self>, read: bool, write: bool) -> Arc<dyn Inode> {
        // The number of ends first, then of opens: who sees the open
        // counted sees the end too.
        if write {
            self.writers.fetch_add(1, Ordering::SeqCst);
            self.writer_opens.fetch_add(1, Ordering::SeqCst);
        }
        if read {
            self.readers.fetch_add(1, Ordering::SeqCst);
            self.reader_opens.fetch_add(1, Ordering::SeqCst);
        }
        let other = if read {
            &self.writer_opens
        } else {
            &self.reader_opens
        };
        Arc::new(PipeEnd {
            other_opens: other.load(Ordering::SeqCst),
            early: AtomicBool::new(false),
            pipe: self.clone(),
            read,
            write,
        })
    }

    fn changed(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        self.read_wait.wake_all();
        self.write_wait.wake_all();
        poll_notify_keys(poll_key(self.ino));
    }
}

/// A new pipe: (read end, write end).
pub fn pipe() -> (Arc<dyn Inode>, Arc<dyn Inode>) {
    let p = Pipe::new();
    (p.end(true, false), p.end(false, true))
}

/// One end of a pipe, or both (a FIFO opened O_RDWR). Dropping the last
/// open file of an end closes it.
pub struct PipeEnd {
    pipe: Arc<Pipe>,
    read: bool,
    write: bool,
    /// The other side's opens when this end was made.
    other_opens: u64,
    /// A FIFO's read end opened without waiting for a writer: no POLLHUP
    /// until one has been there.
    early: AtomicBool,
}

/// What `splice` and `tee` need of a pipe besides reading and writing.
impl PipeEnd {
    pub fn of(inode: &Arc<dyn Inode>) -> Option<&PipeEnd> {
        inode.as_any()?.downcast_ref()
    }

    pub fn same_pipe(&self, other: &PipeEnd) -> bool {
        Arc::ptr_eq(&self.pipe, &other.pipe)
    }

    /// Waits until something can be written; returns how much. (EPIPE,
    /// with SIGPIPE, when nobody reads.)
    pub fn wait_room(&self, nonblock: bool) -> KResult<usize> {
        let p = &self.pipe;
        loop {
            if p.readers.load(Ordering::Acquire) == 0 {
                sigpipe();
                return Err(Errno::EPIPE);
            }
            let room = CAPACITY.saturating_sub(p.buf.lock().len());
            if room > 0 {
                return Ok(room);
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            p.write_wait.wait_interruptible(|| {
                p.buf.lock().len() < CAPACITY || p.readers.load(Ordering::Acquire) == 0
            })?;
        }
    }

    /// Waits until there is something to read, or nobody writes any more,
    /// and copies it without taking it.
    pub fn peek(&self, out: &mut [u8], nonblock: bool) -> KResult<usize> {
        let p = &self.pipe;
        loop {
            // (As in `read_stream`.)
            let ended = p.writers.load(Ordering::Acquire) == 0;
            {
                let buf = p.buf.lock();
                if !buf.is_empty() {
                    let n = out.len().min(buf.len());
                    for (o, b) in out.iter_mut().zip(buf.iter()) {
                        *o = *b;
                    }
                    return Ok(n);
                }
            }
            if ended {
                return Ok(0);
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            p.read_wait.wait_interruptible(|| {
                !p.buf.lock().is_empty() || p.writers.load(Ordering::Acquire) == 0
            })?;
        }
    }

    /// Puts back what was read but found no taker.
    pub fn unread(&self, data: &[u8]) {
        if !data.is_empty() {
            let mut buf = self.pipe.buf.lock();
            data.iter().rev().for_each(|&b| buf.push_front(b));
            drop(buf);
            self.pipe.changed();
        }
    }
}

/// The rest of opening a named FIFO, whose end `inode` is (anything else
/// is left alone): as on Linux, an open for reading waits for a writer and
/// one for writing for a reader. With O_NONBLOCK the first succeeds at once
/// and the second fails with ENXIO; O_RDWR never waits.
pub fn rendezvous(inode: &Arc<dyn Inode>, nonblock: bool) -> KResult<()> {
    let Some(e) = inode.as_any().and_then(|a| a.downcast_ref::<PipeEnd>()) else {
        return Ok(());
    };
    let p = &e.pipe;
    let (ends, opens, queue) = if e.write {
        (&p.readers, &p.reader_opens, &p.write_wait)
    } else {
        (&p.writers, &p.writer_opens, &p.read_wait)
    };
    p.changed();
    if e.read && e.write || ends.load(Ordering::SeqCst) != 0 {
        return Ok(());
    }
    if nonblock {
        if e.write {
            return Err(Errno::ENXIO);
        }
        e.early.store(true, Ordering::Relaxed);
        return Ok(());
    }
    queue.wait_interruptible(|| {
        ends.load(Ordering::SeqCst) != 0 || opens.load(Ordering::SeqCst) != e.other_opens
    })
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let p = &self.pipe;
        if self.write {
            p.writers.fetch_sub(1, Ordering::SeqCst);
        }
        if self.read {
            p.readers.fetch_sub(1, Ordering::SeqCst);
        }
        // Nobody has a FIFO open any more: what was not read is gone.
        {
            let mut buf = p.buf.lock();
            if p.writers.load(Ordering::SeqCst) == 0 && p.readers.load(Ordering::SeqCst) == 0 {
                buf.clear();
            }
        }
        p.changed();
    }
}

fn sigpipe() {
    let task = crate::task::current();
    if let Some(u) = task.user() {
        crate::proc::signal::send(
            &u.process,
            crate::proc::signo::SIGPIPE,
            crate::proc::signal::SigInfo::kernel(),
        );
    }
}

impl Inode for PipeEnd {
    fn file_type(&self) -> FileType {
        FileType::Fifo
    }
    fn ino(&self) -> u64 {
        self.pipe.ino
    }
    fn dev(&self) -> u64 {
        super::DEV_PIPEFS
    }
    fn perm(&self) -> u32 {
        0o600
    }
    fn owner(&self) -> (u32, u32) {
        *self.pipe.owner.lock()
    }
    fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
        *self.pipe.owner.lock() = (uid, gid);
        Ok(())
    }
    fn seekable(&self) -> bool {
        false
    }
    fn size(&self) -> u64 {
        if !self.read {
            0
        } else {
            self.pipe.buf.lock().len() as u64
        }
    }

    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> KResult<usize> {
        Err(Errno::ESPIPE)
    }
    fn write_at(&self, _off: u64, _data: &[u8]) -> KResult<usize> {
        Err(Errno::ESPIPE)
    }

    fn read_stream(&self, out: &mut [u8], nonblock: bool) -> KResult<usize> {
        if !self.read {
            return Err(Errno::EBADF);
        }
        if out.is_empty() {
            return Ok(0);
        }
        let p = &self.pipe;
        loop {
            // Before the look at the data: a writer may write its last
            // bytes and close between the two, and they are not to be lost.
            let ended = p.writers.load(Ordering::Acquire) == 0;
            {
                let mut buf = p.buf.lock();
                if !buf.is_empty() {
                    let n = out.len().min(buf.len());
                    for (o, b) in out.iter_mut().zip(buf.drain(..n)) {
                        *o = b;
                    }
                    drop(buf);
                    p.changed();
                    return Ok(n);
                }
            }
            if ended {
                return Ok(0);
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            p.read_wait.wait_interruptible(|| {
                !p.buf.lock().is_empty() || p.writers.load(Ordering::Acquire) == 0
            })?;
        }
    }

    fn write_stream(&self, data: &[u8], nonblock: bool) -> KResult<usize> {
        if !self.write {
            return Err(Errno::EBADF);
        }
        let p = &self.pipe;
        let mut done = 0;
        loop {
            if p.readers.load(Ordering::Acquire) == 0 {
                if done > 0 {
                    return Ok(done);
                }
                sigpipe();
                return Err(Errno::EPIPE);
            }
            let left = data.len() - done;
            // A small write goes in whole or not at all.
            let need = if left <= PIPE_BUF { left } else { 1 };
            {
                let mut buf = p.buf.lock();
                let space = CAPACITY.saturating_sub(buf.len());
                if space >= need {
                    let n = left.min(space);
                    buf.extend(&data[done..done + n]);
                    done += n;
                }
            }
            p.changed();
            if done == data.len() {
                return Ok(done);
            }
            if nonblock {
                return if done > 0 {
                    Ok(done)
                } else {
                    Err(Errno::EAGAIN)
                };
            }
            let waited = p.write_wait.wait_interruptible(|| {
                CAPACITY.saturating_sub(p.buf.lock().len()) >= need
                    || p.readers.load(Ordering::Acquire) == 0
            });
            if let Err(e) = waited {
                return if done > 0 { Ok(done) } else { Err(e) };
            }
        }
    }

    fn poll_generation(&self) -> u64 {
        self.pipe.generation.load(Ordering::Acquire)
    }

    fn poll_keys(&self) -> u64 {
        poll_key(self.pipe.ino)
    }

    fn poll(&self) -> u16 {
        let p = &self.pipe;
        let mut r = 0;
        if self.write {
            if p.readers.load(Ordering::Acquire) == 0 {
                r |= poll::POLLOUT | poll::POLLERR;
            } else if CAPACITY.saturating_sub(p.buf.lock().len()) >= PIPE_BUF {
                r |= poll::POLLOUT;
            }
        }
        if self.read {
            // (First, as in `read_stream`.)
            let ended = p.writers.load(Ordering::Acquire) == 0;
            if !p.buf.lock().is_empty() {
                r |= poll::POLLIN;
            }
            if ended
                && !(self.early.load(Ordering::Relaxed)
                    && p.writer_opens.load(Ordering::Acquire) == self.other_opens)
            {
                r |= poll::POLLHUP;
            }
        }
        r
    }

    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }

    fn ioctl(&self, req: u32, arg: u64, mm: &crate::mm::vm::AddressSpace) -> KResult<u64> {
        const FIONREAD: u32 = 0x541b;
        match req {
            FIONREAD => {
                mm.write(arg, &(self.pipe.buf.lock().len() as i32))?;
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}

/// A named pipe in tmpfs (`mkfifo`): every open gets an end of one shared
/// pipe.
pub struct Fifo {
    ino: u64,
    perm: core::sync::atomic::AtomicU32,
    pipe: Arc<Pipe>,
}

impl Fifo {
    pub fn create(perm: u32) -> Arc<dyn Inode> {
        Arc::new(Self {
            ino: new_ino(),
            perm: core::sync::atomic::AtomicU32::new(perm & 0o7777),
            pipe: Pipe::new(),
        })
    }

    /// The end an `open` with `flags` gets (see [`rendezvous`]).
    pub fn open_end(&self, flags: u32) -> Arc<dyn Inode> {
        use crate::abi::open::{O_ACCMODE, O_RDONLY, O_WRONLY};
        match flags & O_ACCMODE {
            O_RDONLY => self.pipe.end(true, false),
            O_WRONLY => self.pipe.end(false, true),
            _ => self.pipe.end(true, true),
        }
    }
}

impl Inode for Fifo {
    fn file_type(&self) -> FileType {
        FileType::Fifo
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        self.perm.load(Ordering::Relaxed)
    }
    fn set_perm(&self, perm: u32) -> KResult<()> {
        self.perm.store(perm & 0o7777, Ordering::Relaxed);
        Ok(())
    }
    fn owner(&self) -> (u32, u32) {
        *self.pipe.owner.lock()
    }
    fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
        *self.pipe.owner.lock() = (uid, gid);
        Ok(())
    }
    fn seekable(&self) -> bool {
        false
    }
    fn open_fifo(&self, flags: u32) -> Option<Arc<dyn Inode>> {
        Some(self.open_end(flags))
    }
}
