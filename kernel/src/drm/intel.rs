//! Linux's i915 ioctls (`i915_drm.h`), as Mesa's drivers use them: memory,
//! contexts and batches for the graphics in [`crate::drivers::i915`].
//! Programs choose the addresses of their buffers themselves ("softpin"),
//! and there is one engine, the one that draws; those are the ways that all
//! of today's drivers know.

use super::sync::{Fence, Objects, new_sync_file, sync_file_fences};
use super::{Buffer, DrmFile, r32, r64, w32, w64};
use crate::abi::{Errno, KResult};
use crate::drivers::i915::{self, Context, Gpu, Job, Space};
use crate::mm::vm::AddressSpace;
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use crate::sync::{Mutex, SpinLock};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU32, Ordering};
use intelgpu::{Error, SPACE_BITS, Topology};

fn errno(e: Error) -> Errno {
    match e {
        Error::OutOfMemory => Errno::ENOMEM,
        Error::NoSpace => Errno::ENOSPC,
        Error::BadAddress => Errno::EINVAL,
        Error::Busy | Error::NoAnswer(_) => Errno::EIO,
    }
}

/// The batches that last used a buffer.
#[derive(Default)]
pub struct Used {
    by: SpinLock<Option<Arc<Fence>>>,
    written: SpinLock<Option<Arc<Fence>>>,
}

impl Used {
    fn note(&self, fence: &Arc<Fence>, written: bool) {
        *self.by.lock() = Some(fence.clone());
        if written {
            *self.written.lock() = Some(fence.clone());
        }
    }

    /// The batch to wait for before the buffer may be read, or written.
    pub fn fence(&self, to_write: bool) -> Option<Arc<Fence>> {
        let which = if to_write { &self.by } else { &self.written };
        which.lock().clone().filter(|f| !f.is_done())
    }

    pub fn wait(&self, to_write: bool, ns: Option<u64>) -> KResult<()> {
        self.fence(to_write).map_or(Ok(()), |f| f.wait(ns))
    }
}

/// A buffer at its place in a space.
struct Place {
    buffer: Arc<Buffer>,
    /// The program has closed it, while a batch still used it.
    closed: bool,
}

/// An address space, and what is in it.
pub struct Vm {
    space: Arc<Space>,
    places: Mutex<BTreeMap<u64, Place>>,
}

impl Vm {
    fn new(gpu: &Gpu) -> KResult<Arc<Vm>> {
        Ok(Arc::new(Vm {
            space: gpu.space().map_err(errno)?,
            places: Mutex::new(BTreeMap::new()),
        }))
    }

    fn take_out(&self, places: &mut BTreeMap<u64, Place>, at: u64) {
        if let Some(p) = places.get(&at) {
            self.space.unmap(at, p.buffer.frames.len() as u64);
            places.remove(&at);
        }
    }

    /// Puts each buffer at its address. What was there goes, when the
    /// batches that use it are done.
    fn bind(&self, wanted: &[(Arc<Buffer>, u64)]) -> KResult<()> {
        let mut places = self.places.lock();
        let gone: Vec<u64> = places
            .iter()
            .filter(|(_, p)| p.closed && p.buffer.used.fence(true).is_none())
            .map(|(at, _)| *at)
            .collect();
        for at in gone {
            self.take_out(&mut places, at);
        }
        for (buffer, at) in wanted {
            if let Some(p) = places.get_mut(at)
                && Arc::ptr_eq(&p.buffer, buffer)
            {
                p.closed = false;
                continue;
            }
            let len = |b: &Buffer| b.frames.len() as u64 * PAGE_SIZE;
            let end = at.checked_add(len(buffer)).ok_or(Errno::EINVAL)?;
            // Those that start before its end, from the last on.
            while let Some((&old, p)) = places.range(..end).next_back() {
                if old + len(&p.buffer) <= *at {
                    break;
                }
                p.buffer.used.wait(true, None)?;
                self.take_out(&mut places, old);
            }
            self.space.map(*at, &buffer.frames).map_err(errno)?;
            let buffer = buffer.clone();
            places.insert(
                *at,
                Place {
                    buffer,
                    closed: false,
                },
            );
        }
        Ok(())
    }

    fn close(&self, buffer: &Arc<Buffer>) {
        let mut places = self.places.lock();
        let of = |p: &Place| Arc::ptr_eq(&p.buffer, buffer);
        let at: Vec<u64> = places
            .iter()
            .filter(|(_, p)| of(p))
            .map(|(a, _)| *a)
            .collect();
        let busy = buffer.used.fence(true).is_some();
        for at in at {
            if !busy {
                self.take_out(&mut places, at);
            } else if let Some(p) = places.get_mut(&at) {
                p.closed = true;
            }
        }
    }
}

/// What a program calls a context: a space, and the state of each of the
/// engines it has asked for (they are all the same one here).
struct Client {
    vm: Arc<Vm>,
    engines: Vec<Option<Arc<Context>>>,
    /// Whether it chose its engines, and counts them from 0.
    chosen: bool,
    params: BTreeMap<u64, u64>,
}

impl Client {
    fn new(vm: Arc<Vm>) -> Client {
        Client {
            vm,
            engines: vec![None],
            chosen: false,
            params: BTreeMap::new(),
        }
    }

    fn lost(&self) -> bool {
        let mut made = self.engines.iter().flatten();
        made.any(|c| c.lost.load(Ordering::Relaxed))
    }

    fn started(&self) -> bool {
        self.engines.iter().any(|e| e.is_some())
    }
}

/// What an open file of the card has of these.
#[derive(Default)]
pub struct Session {
    clients: Mutex<BTreeMap<u32, Client>>,
    vms: Mutex<BTreeMap<u32, Arc<Vm>>>,
    pub objects: Objects,
    last: AtomicU32,
}

impl Session {
    /// The program has closed the last handle of `buffer`.
    pub fn close(&self, buffer: &Arc<Buffer>) {
        for vm in self.vms.lock().values() {
            vm.close(buffer);
        }
        for c in self.clients.lock().values() {
            c.vm.close(buffer);
        }
    }

    fn id(&self) -> u32 {
        self.last.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Where an ioctl's list of extensions leads: (what, where).
fn extensions(mm: &AddressSpace, mut at: u64) -> KResult<Vec<(u32, u64)>> {
    let mut all = Vec::new();
    while at != 0 {
        if all.len() == 64 {
            return Err(Errno::E2BIG);
        }
        let mut b = [0u8; 32];
        mm.copy_from(at, &mut b)?;
        all.push((r32(&b, 8), at));
        at = r64(&b, 0);
    }
    Ok(all)
}

const PARAM_GTT_SIZE: u64 = 0x3;
const PARAM_PRIORITY: u64 = 0x6;
const PARAM_VM: u64 = 0x9;
const PARAM_ENGINES: u64 = 0xa;
const PARAM_LAST: u64 = 0xc;
/// Engines are of a class and a number; drawing is the first of both.
const CLASS_RENDER: u16 = 0;

fn topology_info(t: &Topology) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    let counts = [
        0,
        Topology::SLICES,
        Topology::SUBSLICES,
        Topology::UNITS,
        // Where the masks of subslices are after the one of slices, a byte
        // for each slice, and then those of units, one for each subslice.
        1,
        1,
        1 + Topology::SLICES,
        1,
    ];
    for (i, v) in counts.iter().enumerate() {
        b[2 * i..2 * i + 2].copy_from_slice(&(*v as u16).to_le_bytes());
    }
    b.push(t.slices);
    b.extend((0..Topology::SLICES).map(|s| {
        if t.slices >> s & 1 == 1 {
            t.subslices
        } else {
            0
        }
    }));
    b.extend(t.units.iter().flatten());
    b
}

fn engine_info() -> Vec<u8> {
    let mut b = vec![0u8; 16 + 56];
    w32(&mut b, 0, 1);
    b[16..18].copy_from_slice(&CLASS_RENDER.to_le_bytes());
    b
}

/// Copies between a buffer and a program.
fn copy(
    buffer: &Buffer,
    offset: u64,
    size: u64,
    mut f: impl FnMut(u64, &mut [u8]) -> KResult<()>,
) -> KResult<()> {
    let end = offset.checked_add(size).ok_or(Errno::EINVAL)?;
    if end > buffer.frames.len() as u64 * PAGE_SIZE {
        return Err(Errno::EINVAL);
    }
    let mut at = offset;
    while at < end {
        let n = (PAGE_SIZE - at % PAGE_SIZE).min(end - at);
        let page = phys_to_virt(buffer.frames[(at / PAGE_SIZE) as usize]);
        // SAFETY: a part of a page the buffer has.
        let part = unsafe {
            core::slice::from_raw_parts_mut(page.add((at % PAGE_SIZE) as usize), n as usize)
        };
        f(at - offset, part)?;
        at += n;
    }
    Ok(())
}

impl DrmFile {
    pub(super) fn intel(&self, nr: u32, b: &mut [u8], mm: &AddressSpace) -> KResult<()> {
        let gpu = i915::gpu().ok_or(Errno::EIO)?;
        let s = &self.intel;
        match nr {
            0x06 => {
                // GETPARAM
                let v = getparam(gpu, r32(b, 0)).ok_or(Errno::EINVAL)?;
                mm.copy_to(r64(b, 8), &v.to_le_bytes())?;
            }
            0x17 => {
                // BUSY: the class that reads, and the one that writes
                let used = &self.buffer(r32(b, 0))?.used;
                let read = used.fence(true).map_or(0, |_| 1 << (16 + CLASS_RENDER));
                let write = used.fence(false).map_or(0, |_| CLASS_RENDER as u32 + 1);
                w32(b, 4, read | write);
            }
            0x18 | 0x20 => {} // THROTTLE, SW_FINISH
            0x1b => {
                // CREATE
                let size = r64(b, 0).next_multiple_of(PAGE_SIZE);
                if size == 0 || size / PAGE_SIZE > frame::total_count() {
                    return Err(if size == 0 {
                        Errno::EINVAL
                    } else {
                        Errno::E2BIG
                    });
                }
                let buffer = Buffer::new(0, 0, 0, size)?;
                let handle = self.add_buffer(Arc::new(buffer))?;
                w64(b, 0, size);
                w32(b, 8, handle);
            }
            0x1c | 0x1d => {
                // PREAD, PWRITE
                let buffer = self.buffer(r32(b, 0))?;
                let (offset, size, data) = (r64(b, 8), r64(b, 16), r64(b, 24));
                buffer.used.wait(nr == 0x1d, None)?;
                copy(&buffer, offset, size, |at, part| match nr {
                    0x1c => mm.copy_to(data + at, part),
                    _ => mm.copy_from(data + at, part),
                })?;
            }
            0x1f => {
                // SET_DOMAIN: the program is about to read it, or write
                let write = r32(b, 8) != 0;
                self.buffer(r32(b, 0))?.used.wait(write, None)?;
            }
            0x21 => {
                // SET_TILING: kept for who asks
                let buffer = self.buffer(r32(b, 0))?;
                if r32(b, 4) > 2 {
                    return Err(Errno::EINVAL);
                }
                let stride = if r32(b, 4) == 0 { 0 } else { r32(b, 8) };
                *buffer.tiling.lock() = (r32(b, 4), stride);
                w32(b, 8, stride);
                w32(b, 12, 0); // addresses are not swizzled
            }
            0x22 => {
                // GET_TILING
                let tiling = self.buffer(r32(b, 0))?.tiling.lock().0;
                w32(b, 4, tiling);
                w32(b, 8, 0);
                w32(b, 12, 0);
            }
            0x23 => {
                // GET_APERTURE: what may be in use at once
                let of = |frames: u64| frames * PAGE_SIZE / 4 * 3;
                w64(b, 0, of(frame::total_count()));
                w64(b, 8, of(frame::free_count()));
            }
            0x24 => {
                // MMAP_OFFSET. Any kind of caching asked for is the same
                // memory: the two processors share their last cache.
                let h = r32(b, 0);
                self.buffer(h)?;
                w64(b, 8, (h as u64) << 32);
            }
            0x26 => {
                // MADVISE: nothing is ever taken away
                self.buffer(r32(b, 0))?;
                w32(b, 8, 1);
            }
            0x29 => self.execute(gpu, b, mm)?,
            0x2c => {
                // WAIT
                let used = self.buffer(r32(b, 0))?;
                let ns = r64(b, 8) as i64;
                let start = crate::time::monotonic_ns();
                used.used.wait(true, (ns >= 0).then_some(ns as u64))?;
                if ns > 0 {
                    let took = (crate::time::monotonic_ns() - start) as i64;
                    w64(b, 8, (ns - took).max(0) as u64);
                }
            }
            0x2d => {
                // CONTEXT_CREATE
                const EXTENDED: u32 = 1;
                let mut c = Client::new(Vm::new(gpu)?);
                if r32(b, 4) & EXTENDED != 0 {
                    for (name, at) in extensions(mm, r64(b, 8))? {
                        // (0: a parameter from the start.)
                        if name != 0 {
                            return Err(Errno::EINVAL);
                        }
                        let mut p = [0u8; 24];
                        mm.copy_from(at + 32, &mut p)?;
                        self.set_param(&mut c, &p, mm)?;
                    }
                }
                let id = s.id();
                s.clients.lock().insert(id, c);
                w32(b, 0, id);
            }
            0x2e => {
                let c = s.clients.lock().remove(&r32(b, 0));
                c.ok_or(Errno::ENOENT)?;
            }
            0x2f => {
                self.buffer(r32(b, 0))?; // SET_CACHING
            }
            0x30 => {
                self.buffer(r32(b, 0))?;
                w32(b, 4, 1); // GET_CACHING: cached
            }
            0x31 => {
                // REG_READ: the clock (bit 0: all of it at once)
                if r64(b, 0) & !1 != intelgpu::regs::TIMESTAMP as u64 {
                    return Err(Errno::EINVAL);
                }
                w64(b, 8, gpu.timestamp());
            }
            0x32 => {
                // GET_RESET_STATS
                let clients = s.clients.lock();
                let lost = match clients.get(&r32(b, 0)) {
                    Some(c) => c.lost(),
                    None if r32(b, 0) == 0 => false,
                    None => return Err(Errno::ENOENT),
                };
                w32(b, 8, gpu.resets.load(Ordering::Relaxed));
                w32(b, 12, lost as u32);
                w32(b, 16, 0);
            }
            0x34 => {
                // CONTEXT_GETPARAM
                self.first_client(gpu, r32(b, 0))?;
                let clients = s.clients.lock();
                let c = clients.get(&r32(b, 0)).ok_or(Errno::ENOENT)?;
                let v = match r64(b, 8) {
                    PARAM_GTT_SIZE => 1 << SPACE_BITS,
                    PARAM_VM => {
                        let vm = c.vm.clone();
                        let id = s.id();
                        s.vms.lock().insert(id, vm);
                        id as u64
                    }
                    PARAM_ENGINES => return Err(Errno::EINVAL),
                    p @ 1..=PARAM_LAST => {
                        // Those that are on unless turned off.
                        let usual = matches!(p, 0x5 | 0x8 | 0xb) as u64;
                        c.params.get(&p).copied().unwrap_or(usual)
                    }
                    _ => return Err(Errno::EINVAL),
                };
                w32(b, 4, 0);
                w64(b, 16, v);
            }
            0x35 => {
                // CONTEXT_SETPARAM
                self.first_client(gpu, r32(b, 0))?;
                let mut clients = s.clients.lock();
                let c = clients.get_mut(&r32(b, 0)).ok_or(Errno::ENOENT)?;
                self.set_param(c, b, mm)?;
            }
            0x39 => {
                // QUERY
                for i in 0..r32(b, 0).min(64) as u64 {
                    let at = r64(b, 8) + 24 * i;
                    let mut item = [0u8; 24];
                    mm.copy_from(at, &mut item)?;
                    let data = match r64(&item, 0) {
                        1 => Ok(topology_info(&gpu.topology)),
                        2 => Ok(engine_info()),
                        _ => Err(Errno::EINVAL),
                    };
                    let room = r32(&item, 8);
                    let n = match &data {
                        Ok(d) if room == 0 => d.len() as i32,
                        Ok(d) if room as usize >= d.len() => {
                            mm.copy_to(r64(&item, 16), d)?;
                            d.len() as i32
                        }
                        Ok(_) => -(Errno::EINVAL.0),
                        Err(e) => -(e.0),
                    };
                    mm.copy_to(at + 8, &n.to_le_bytes())?;
                }
            }
            0x3a => {
                // VM_CREATE
                let vm = Vm::new(gpu)?;
                let id = s.id();
                s.vms.lock().insert(id, vm);
                w32(b, 12, id);
            }
            0x3b => {
                let vm = s.vms.lock().remove(&r32(b, 12));
                vm.ok_or(Errno::ENOENT)?;
            }
            0x33 => return Err(Errno::ENODEV), // USERPTR
            _ => return Err(Errno::EINVAL),
        }
        Ok(())
    }

    /// Context 0 is there from the start; it is made when it is first used.
    fn first_client(&self, gpu: &Gpu, id: u32) -> KResult<()> {
        if id == 0 && !self.intel.clients.lock().contains_key(&0) {
            let c = Client::new(Vm::new(gpu)?);
            self.intel.clients.lock().entry(0).or_insert(c);
        }
        Ok(())
    }

    fn set_param(&self, c: &mut Client, p: &[u8], mm: &AddressSpace) -> KResult<()> {
        let (size, value) = (r32(p, 4) as usize, r64(p, 16));
        match r64(p, 8) {
            PARAM_VM => {
                if c.started() {
                    return Err(Errno::EINVAL);
                }
                let vm = self.intel.vms.lock().get(&(value as u32)).cloned();
                c.vm = vm.ok_or(Errno::ENOENT)?;
            }
            PARAM_ENGINES => {
                if c.started() || !(8..=8 + 4 * 64).contains(&size) || !size.is_multiple_of(4) {
                    return Err(Errno::EINVAL);
                }
                let mut list = vec![0u8; size];
                mm.copy_from(value, &mut list)?;
                // (Engines that take turns, as extensions, need several.)
                if r64(&list, 0) != 0 || list[8..].as_chunks::<4>().0.iter().any(|e| *e != [0; 4]) {
                    return Err(Errno::EINVAL);
                }
                c.chosen = true;
                c.engines = vec![None; (size - 8) / 4];
            }
            PARAM_GTT_SIZE => return Err(Errno::EINVAL),
            PARAM_PRIORITY => {
                // Accepted, though batches run in their order: more than
                // the usual is for the administrator.
                if value as i64 > 0 {
                    return Err(Errno::EPERM);
                }
            }
            p @ 1..=PARAM_LAST => {
                c.params.insert(p, value);
            }
            _ => return Err(Errno::EINVAL),
        }
        Ok(())
    }

    /// EXECBUFFER2: a batch, and all the buffers it uses.
    fn execute(&self, gpu: &Gpu, b: &mut [u8], mm: &AddressSpace) -> KResult<()> {
        const RING: u64 = 0x3f;
        const RING_RENDER: u64 = 1;
        const SECURE: u64 = 1 << 9;
        const FENCE_IN: u64 = 1 << 16;
        const FENCE_OUT: u64 = 1 << 17;
        const BATCH_FIRST: u64 = 1 << 18;
        const FENCE_ARRAY: u64 = 1 << 19;
        const FENCE_SUBMIT: u64 = 1 << 20;
        const EXTENDED: u64 = 1 << 21;
        const SIGNAL: u32 = 2;
        const WAIT: u32 = 1;
        const MOST: u32 = 1 << 16;
        let flags = r64(b, 40);
        let (list, count, start) = (r64(b, 0), r32(b, 8), r32(b, 12));
        if count == 0 || count > MOST || !start.is_multiple_of(8) || flags & SECURE != 0 {
            return Err(Errno::EINVAL);
        }

        // Fences to wait for need no waiting: batches run in the order they
        // come, and those are of earlier ones.
        if flags & (FENCE_IN | FENCE_SUBMIT) != 0 {
            sync_file_fences(r64(b, 56) as u32 as i32)?;
        }
        let mut signals = Vec::new();
        let mut fences = |handles: Vec<u8>, points: Vec<u8>| -> KResult<()> {
            for (i, f) in handles.as_chunks::<8>().0.iter().enumerate() {
                let point = points.get(8 * i..8 * i + 8).map_or(0, |p| r64(p, 0));
                let object = self.intel.objects.get(r32(f, 0))?;
                if r32(f, 4) & WAIT != 0 && object.fence(point).is_none() {
                    return Err(Errno::EINVAL);
                }
                if r32(f, 4) & SIGNAL != 0 {
                    signals.push((object, point));
                }
            }
            Ok(())
        };
        let read = |at: u64, len: u64| -> KResult<Vec<u8>> {
            if len > MOST as u64 * 8 {
                return Err(Errno::EINVAL);
            }
            let mut v = vec![0u8; len as usize];
            mm.copy_from(at, &mut v)?;
            Ok(v)
        };
        if flags & FENCE_ARRAY != 0 {
            fences(read(r64(b, 32), r32(b, 28) as u64 * 8)?, Vec::new())?;
        }
        if flags & EXTENDED != 0 {
            for (name, at) in extensions(mm, r64(b, 32))? {
                // (0: fences with numbers.)
                if name != 0 {
                    return Err(Errno::EINVAL);
                }
                let ext = read(at + 32, 24)?;
                let n = r64(&ext, 0).min(MOST as u64 + 1) * 8;
                let points = match r64(&ext, 16) {
                    0 => Vec::new(),
                    at => read(at, n)?,
                };
                fences(read(r64(&ext, 8), n)?, points)?;
            }
        }

        // The buffers.
        let objects = read_objects(mm, list, count)?;
        let mut wanted = Vec::with_capacity(objects.len());
        for o in &objects {
            const PINNED: u64 = 1 << 4;
            if o.flags & PINNED == 0 || o.relocations != 0 {
                return Err(Errno::EINVAL);
            }
            let at = o.offset & ((1 << SPACE_BITS) - 1);
            wanted.push((self.buffer(o.handle)?, at));
        }
        let batch = if flags & BATCH_FIRST != 0 {
            wanted[0].1
        } else {
            wanted[wanted.len() - 1].1
        };

        // The context, made when its engine is first used.
        let id = r64(b, 48) as u32;
        self.first_client(gpu, id)?;
        let mut clients = self.intel.clients.lock();
        let c = clients.get_mut(&id).ok_or(Errno::ENOENT)?;
        let ring = match (flags & RING, c.chosen) {
            (n, true) => n as usize,
            (0 | RING_RENDER, false) => 0,
            _ => return Err(Errno::EINVAL),
        };
        let slot = c.engines.get_mut(ring).ok_or(Errno::EINVAL)?;
        let context = match slot {
            Some(c) => c.clone(),
            None => {
                let new = Arc::new(gpu.context(c.vm.space.clone()).map_err(errno)?);
                slot.insert(new).clone()
            }
        };
        if context.lost.load(Ordering::Relaxed) {
            return Err(Errno::EIO);
        }
        c.vm.bind(&wanted)?;

        let fence = Fence::new();
        let out = match flags & FENCE_OUT {
            0 => None,
            _ => Some(new_sync_file(vec![fence.clone()])?),
        };
        const WRITE: u64 = 1 << 2;
        for ((buffer, _), o) in wanted.iter().zip(&objects) {
            buffer.used.note(&fence, o.flags & WRITE != 0);
        }
        for (object, point) in signals {
            object.set(point, Some(fence.clone()));
        }
        // The space must outlive the batch too.
        let mut keep: Vec<Arc<dyn Any + Send + Sync>> = Vec::with_capacity(wanted.len() + 1);
        keep.push(c.vm.clone());
        for (buffer, _) in wanted {
            keep.push(buffer);
        }
        // (With the clients still locked: a context's batches keep their
        // order.)
        gpu.submit(Job {
            context,
            batch: batch + start as u64,
            fence,
            keep,
        });
        if let Some(fd) = out {
            let both = r64(b, 56) & 0xffff_ffff | (fd as u64) << 32;
            w64(b, 56, both);
        }
        Ok(())
    }
}

/// An entry of a batch's list of buffers.
struct Object {
    handle: u32,
    relocations: u32,
    offset: u64,
    flags: u64,
}

fn read_objects(mm: &AddressSpace, at: u64, n: u32) -> KResult<Vec<Object>> {
    const LEN: usize = 56;
    let mut b = vec![0u8; n as usize * LEN];
    mm.copy_from(at, &mut b)?;
    let object = |o: &[u8]| Object {
        handle: r32(o, 0),
        relocations: r32(o, 4),
        offset: r64(o, 24),
        flags: r64(o, 32),
    };
    Ok(b.as_chunks::<LEN>().0.iter().map(|o| object(o)).collect())
}

fn getparam(gpu: &Gpu, param: u32) -> Option<i32> {
    let t = &gpu.topology;
    Some(match param {
        4 => gpu.device.device as i32,
        // GEM, execbuffer2, fences for free, coherent rings, relative
        // relocations, waits with a limit, no relocations, handles as
        // indices, a shared last cache, coherent memory, mmap's kinds of
        // caching, softpin, a reset, asynchronous buffers, fence files,
        // capture, batch first, arrays of fences, coherent mmap offsets,
        // submit fences, fences with numbers.
        5 | 9 | 12 | 13 | 15 | 16 | 17 | 19 | 21 | 25 | 26 | 29 | 30 | 35 | 37 | 43 | 44 | 45
        | 48 | 49 | 52 | 53 | 55 => 1,
        // No overlay, page flips here, video, copy or other engines,
        // batches with rights, write-through, a parser, a streamer, pools,
        // priorities, firmware, or memory of the program's own.
        6 | 7 | 8 | 10 | 11 | 14 | 20 | 22 | 23 | 24 | 27 | 28 | 31 | 36 | 38 | 39 | 41 | 42
        | 56 => 0,
        18 => 3, // a space of its own, of 48 bits, for each context
        32 => gpu.device.addr.read8(0x08) as i32,
        33 => (t.slices.count_ones() * t.subslices.count_ones()) as i32,
        34 => t.total() as i32,
        40 => 4, // mmap offsets for every kind of caching
        46 => t.slices as i32,
        47 => t.subslices as i32,
        50 => 1 << CLASS_RENDER, // contexts do not see each other's state
        51 => gpu.chip.timestamp_hz as i32,
        _ => return None,
    })
}
