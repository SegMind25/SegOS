//! virtio-gpu: 2D scanout on QEMU's virtio-gpu PCI device.
//!
//! Virtio 1.x over PCI (the modern interface), with split virtqueues:
//! control (0) for resource commands and cursor (1) for the hardware
//! cursor. A dumb buffer is exported as a 2D resource whose backing is the
//! buffer's own physical frames; showing it creates the resource once,
//! sets it as the scanout, transfers its pixels to the host and flushes its
//! rectangle. The cursor is a 64x64 ARGB resource of its own, shown and
//! moved with UPDATE_CURSOR and MOVE_CURSOR. Commands are one at a time,
//! completed by polling the used ring.
//!
//! This complements `drm.rs`: when a virtio-gpu device is present its
//! scanout replaces the firmware framebuffer; otherwise the firmware path
//! is used. No 3D (virgl) yet.

use super::pci;
use super::virtio_blk::{self, Mmio, common};
use crate::abi::{Errno, KResult};
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use crate::sync::Mutex;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering, fence};

/// Modern virtio GPU is device type 16 (0x1040 + 16); 0x1001 is the
/// transitional device id, checked by its subsystem id below.
const VENDOR: u16 = 0x1af4;
const DEVICE_IDS: [u16; 2] = [0x1050, 0x1001];
const SUBSYSTEM_GPU: u16 = 16;
const QUEUE_SIZE: u16 = 64;
const CONTROL_QUEUE: u16 = 0;
const CURSOR_QUEUE: u16 = 1;
/// The cursor's size (what QEMU and Linux's virtio-gpu use).
pub(crate) const CURSOR_SIZE: u32 = 64;
/// The cursor resource's id (dumb buffers count up from 1).
const CURSOR_RESOURCE: u32 = 0x7fff_0000;
/// The console's (the firmware framebuffer's) resource id.
const CONSOLE_RESOURCE: u32 = 0x7fff_0001;

// Feature bits.
const F_VERSION_1: u64 = 1 << 32;

// Control commands (`enum virtio_gpu_ctrl_type`).
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_RESOURCE_UNREF: u32 = 0x0102;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const CMD_UPDATE_CURSOR: u32 = 0x0300;
const CMD_MOVE_CURSOR: u32 = 0x0301;

// Responses (`enum virtio_gpu_ctrl_type`).
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;

/// `VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM`: XRGB8888 dumb buffers in memory.
const FORMAT_XRGB8888: u32 = 2;
/// `VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM`: the ARGB8888 cursor.
const FORMAT_ARGB8888: u32 = 1;

// Descriptor flags.
const D_NEXT: u16 = 1;
const D_WRITE: u16 = 2;

// Maximum frames we can attach in one command: 8 pages of 256 entries.
const MAX_FRAMES: usize = 8 * 256;

// ---- Command encoding (kept separate so it can be unit-tested) ----------

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// Bytes in `struct virtio_gpu_ctrl_hdr`: type, flags, fence_id (u64),
/// ctx_id, ring_idx and padding. QEMU drops a command whose header is
/// short without answering it.
const HDR: usize = 24;

/// A command of `N` bytes starting with a `struct virtio_gpu_ctrl_hdr`.
fn command_of<const N: usize>(ty: u32) -> [u8; N] {
    let mut b = [0u8; N];
    put_u32(&mut b, 0, ty);
    b
}

/// `struct virtio_gpu_ctrl_hdr` alone.
fn header(ty: u32) -> [u8; HDR] {
    command_of(ty)
}

/// `struct virtio_gpu_resource_create_2d`.
fn create_2d(id: u32, width: u32, height: u32) -> [u8; 40] {
    create_2d_format(id, FORMAT_XRGB8888, width, height)
}

fn create_2d_format(id: u32, format: u32, width: u32, height: u32) -> [u8; 40] {
    let mut b = command_of(CMD_RESOURCE_CREATE_2D);
    put_u32(&mut b, HDR, id);
    put_u32(&mut b, HDR + 4, format);
    put_u32(&mut b, HDR + 8, width);
    put_u32(&mut b, HDR + 12, height);
    b
}

/// `struct virtio_gpu_resource_attach_backing` (mem entries follow).
fn attach_backing(id: u32, entries: u32) -> [u8; 32] {
    let mut b = command_of(CMD_RESOURCE_ATTACH_BACKING);
    put_u32(&mut b, HDR, id);
    put_u32(&mut b, HDR + 4, entries);
    b
}

/// `struct virtio_gpu_set_scanout`: rect { x, y, width, height },
/// scanout_id, resource_id.
fn set_scanout(id: u32, width: u32, height: u32) -> [u8; 48] {
    let mut b = command_of(CMD_SET_SCANOUT);
    put_u32(&mut b, HDR + 8, width);
    put_u32(&mut b, HDR + 12, height);
    put_u32(&mut b, HDR + 16, 0); // scanout_id
    put_u32(&mut b, HDR + 20, id); // resource_id
    b
}

/// `struct virtio_gpu_resource_flush`: rect, resource_id, padding.
fn flush(id: u32, width: u32, height: u32) -> [u8; 48] {
    let mut b = command_of(CMD_RESOURCE_FLUSH);
    put_u32(&mut b, HDR + 8, width);
    put_u32(&mut b, HDR + 12, height);
    put_u32(&mut b, HDR + 16, id); // resource_id
    b
}

/// `struct virtio_gpu_transfer_to_host_2d`: rect, offset (u64),
/// resource_id, padding; the whole resource, from offset 0 of its
/// backing.
fn transfer_2d(id: u32, width: u32, height: u32) -> [u8; 56] {
    let mut b = command_of(CMD_TRANSFER_TO_HOST_2D);
    put_u32(&mut b, HDR + 8, width);
    put_u32(&mut b, HDR + 12, height);
    put_u64(&mut b, HDR + 16, 0); // offset
    put_u32(&mut b, HDR + 24, id);
    b
}

/// `struct virtio_gpu_update_cursor`: pos { scanout_id, x, y, padding },
/// resource_id, hot_x, hot_y, padding. UPDATE_CURSOR (a new image, or
/// none with resource 0) or MOVE_CURSOR, at (`x`, `y`) on scanout 0.
fn cursor_cmd(ty: u32, x: u32, y: u32, id: u32, hot_x: u32, hot_y: u32) -> [u8; 56] {
    let mut b = command_of(ty);
    put_u32(&mut b, HDR, 0); // scanout_id
    put_u32(&mut b, HDR + 4, x);
    put_u32(&mut b, HDR + 8, y);
    put_u32(&mut b, HDR + 16, id);
    put_u32(&mut b, HDR + 20, hot_x);
    put_u32(&mut b, HDR + 24, hot_y);
    b
}

/// Writes one `struct virtio_gpu_mem_entry` at `off`.
fn mem_entry(b: &mut [u8], off: usize, addr: u64, len: u32) {
    put_u64(b, off, addr);
    put_u32(b, off + 8, len);
}

// ---- The control virtqueue ---------------------------------------------

struct Queue {
    /// One page: descriptors at 0, available ring at 1024, used at 2048.
    ring: u64,
    /// A page for the command and one for the response header.
    cmd: u64,
    resp: u64,
    /// Eight pages of `struct virtio_gpu_mem_entry` (2048 entries).
    data: Vec<u64>,
    notify: Mmio,
    index: u16,
    /// Entries in its rings (the cursor queue may be smaller).
    size: u16,
    last_used: u16,
    /// Mode from GET_DISPLAY_INFO (scanout 0).
    width: u32,
    height: u32,
}

impl Queue {
    fn desc(&self, i: usize, addr: u64, len: u32, flags: u16, next: u16) {
        let d = phys_to_virt(self.ring + i as u64 * 16);
        unsafe {
            write_volatile(d.cast::<u64>(), addr);
            write_volatile(d.add(8).cast::<u32>(), len);
            write_volatile(d.add(12).cast::<u16>(), flags);
            write_volatile(d.add(14).cast::<u16>(), next);
        }
    }

    /// Submits the descriptor chain starting at 0 and waits for the used
    /// ring; returns the response header's `type`.
    fn submit(&mut self, n: usize) -> KResult<u32> {
        if n == 0 || n > self.size as usize {
            return Err(Errno::EINVAL);
        }
        let avail = phys_to_virt(self.ring + 1024);
        let used = phys_to_virt(self.ring + 2048);
        unsafe {
            let idx = read_volatile(avail.add(2).cast::<u16>());
            write_volatile(
                avail.add(4 + 2 * (idx % self.size) as usize).cast::<u16>(),
                0,
            );
            fence(Ordering::SeqCst);
            write_volatile(avail.add(2).cast::<u16>(), idx.wrapping_add(1));
            fence(Ordering::SeqCst);
        }
        self.notify.w16(0, self.index);

        let mut spins: u64 = 0;
        loop {
            let used_idx = unsafe { read_volatile(used.add(2).cast::<u16>()) };
            if used_idx != self.last_used {
                self.last_used = used_idx;
                break;
            }
            spins += 1;
            if spins.is_multiple_of(1024) {
                crate::task::yield_now();
            }
            if spins > 200_000_000 {
                return Err(Errno::ETIMEDOUT);
            }
            core::hint::spin_loop();
        }
        fence(Ordering::SeqCst);
        Ok(unsafe { read_volatile(phys_to_virt(self.resp).cast::<u32>()) })
    }

    fn response(&mut self, n: usize) -> KResult<()> {
        match self.submit(n)? {
            RESP_OK_NODATA | RESP_OK_DISPLAY_INFO => Ok(()),
            _ => Err(Errno::EIO),
        }
    }

    /// Runs a header-only command, reusing the response page.
    fn command(&mut self, cmd: &[u8]) -> KResult<()> {
        unsafe { core::ptr::copy_nonoverlapping(cmd.as_ptr(), phys_to_virt(self.cmd), cmd.len()) };
        self.desc(0, self.cmd, cmd.len() as u32, D_NEXT, 1);
        self.desc(1, self.resp, PAGE_SIZE as u32, D_WRITE, 0);
        self.response(2)
    }

    /// A command that has no response (the cursor queue's).
    fn post(&mut self, cmd: &[u8]) -> KResult<()> {
        unsafe { core::ptr::copy_nonoverlapping(cmd.as_ptr(), phys_to_virt(self.cmd), cmd.len()) };
        self.desc(0, self.cmd, cmd.len() as u32, 0, 0);
        self.submit(1).map(|_| ())
    }

    /// Creates a 2D resource and attaches `frames` as its backing pages.
    fn create_resource(&mut self, id: u32, width: u32, height: u32, frames: &[u64]) -> KResult<()> {
        self.create_resource_format(id, FORMAT_XRGB8888, width, height, frames)
    }

    fn create_resource_format(
        &mut self,
        id: u32,
        format: u32,
        width: u32,
        height: u32,
        frames: &[u64],
    ) -> KResult<()> {
        if frames.is_empty() || frames.len() > MAX_FRAMES {
            return Err(Errno::EINVAL);
        }
        // 1. RESOURCE_CREATE_2D.
        let create = create_2d_format(id, format, width, height);
        self.command(&create)?;

        // 2. RESOURCE_ATTACH_BACKING with one descriptor per data page.
        let attach = attach_backing(id, frames.len() as u32);
        unsafe {
            core::ptr::copy_nonoverlapping(attach.as_ptr(), phys_to_virt(self.cmd), attach.len())
        };
        self.desc(0, self.cmd, attach.len() as u32, D_NEXT, 1);

        let pages = frames.len().div_ceil(256);
        for (p, &page) in self.data.iter().enumerate().take(pages) {
            let entries = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(page), 4096) };
            for (i, &f) in frames.iter().skip(p * 256).take(256).enumerate() {
                mem_entry(entries, i * 16, f, PAGE_SIZE as u32);
            }
            let len = (frames.len() - p * 256).min(256) * 16;
            let next = (p + 2) as u16;
            self.desc(p + 1, page, len as u32, D_NEXT, next);
        }
        self.desc(pages + 1, self.resp, PAGE_SIZE as u32, D_WRITE, 0);
        self.response(pages + 2)
    }
}

/// The GPU device, shared through `drm.rs`. `resources` maps the first
/// physical frame of a buffer to its resource id; `created` tracks which
/// ids already exist in the device.
pub(crate) struct Gpu {
    ctrl: Mutex<Queue>,
    cursor: Mutex<Cursor>,
    /// The firmware framebuffer as a resource: (id, width, height).
    console: Mutex<Option<(u32, u32, u32)>>,
    resources: Mutex<BTreeMap<u64, u32>>,
    created: Mutex<BTreeSet<u32>>,
    next_id: AtomicU32,
}

impl Gpu {
    /// Shows a dumb buffer on scanout 0. `key` identifies the buffer and
    /// `frames` are its physical pages, attached once as the resource's
    /// backing memory.
    pub(crate) fn present(&self, key: u64, width: u32, height: u32, frames: &[u64]) -> KResult<()> {
        let id = {
            let mut r = self.resources.lock();
            match r.get(&key) {
                Some(&id) => id,
                None => {
                    let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                    r.insert(key, id);
                    id
                }
            }
        };
        let mut q = self.ctrl.lock();
        let fresh = !self.created.lock().contains(&id);
        if fresh {
            q.create_resource(id, width, height, frames)?;
            self.created.lock().insert(id);
        }
        q.command(&set_scanout(id, width, height))?;
        // QEMU shows what it was given last: the pixels go over first.
        q.command(&transfer_2d(id, width, height))?;
        q.command(&flush(id, width, height))
    }

    /// Makes the firmware framebuffer (which the device stopped showing
    /// when it was reset) a resource of its own, for the console.
    pub(crate) fn attach_console(&self, base: u64, pitch: u32, height: u32) -> KResult<()> {
        let width = pitch / 4;
        let pages = (pitch as u64 * height as u64).div_ceil(PAGE_SIZE);
        let frames: Vec<u64> = (0..pages).map(|i| base + i * PAGE_SIZE).collect();
        let id = CONSOLE_RESOURCE;
        self.ctrl
            .lock()
            .create_resource(id, width, height, &frames)?;
        *self.console.lock() = Some((id, width, height));
        self.show_console()
    }

    /// Shows the console's framebuffer again (a DRM program let go).
    pub(crate) fn show_console(&self) -> KResult<()> {
        let Some((id, w, h)) = *self.console.lock() else {
            return Ok(());
        };
        let mut q = self.ctrl.lock();
        q.command(&set_scanout(id, w, h))?;
        q.command(&transfer_2d(id, w, h))?;
        q.command(&flush(id, w, h))
    }

    /// Shows nothing (the display goes dark or to sleep).
    pub(crate) fn blank(&self) -> KResult<()> {
        self.ctrl.lock().command(&set_scanout(0, 0, 0))
    }

    /// Sends what the console drew since.
    pub(crate) fn refresh_console(&self) -> KResult<()> {
        let Some((id, w, h)) = *self.console.lock() else {
            return Ok(());
        };
        let mut q = self.ctrl.lock();
        q.command(&transfer_2d(id, w, h))?;
        q.command(&flush(id, w, h))
    }

    /// Shows `image` (CURSOR_SIZE x CURSOR_SIZE ARGB8888, rows of
    /// CURSOR_SIZE * 4 bytes) as the cursor with its top left corner at
    /// (`x`, `y`), or hides the cursor (`None`).
    pub(crate) fn set_cursor(&self, image: Option<&[u8]>, x: i32, y: i32) -> KResult<()> {
        let mut c = self.cursor.lock();
        let Some(image) = image else {
            return c.queue.post(&cursor_cmd(CMD_UPDATE_CURSOR, 0, 0, 0, 0, 0));
        };
        let bytes = (CURSOR_SIZE * CURSOR_SIZE * 4) as usize;
        if c.frames.is_empty() {
            for _ in 0..bytes.div_ceil(PAGE_SIZE as usize) {
                c.frames.push(frame::alloc_zeroed().ok_or(Errno::ENOMEM)?);
            }
        }
        for (i, chunk) in image[..bytes.min(image.len())]
            .chunks(PAGE_SIZE as usize)
            .enumerate()
        {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    chunk.as_ptr(),
                    phys_to_virt(c.frames[i]),
                    chunk.len(),
                )
            };
        }
        {
            let mut q = self.ctrl.lock();
            if !c.created {
                q.create_resource_format(
                    CURSOR_RESOURCE,
                    FORMAT_ARGB8888,
                    CURSOR_SIZE,
                    CURSOR_SIZE,
                    &c.frames,
                )?;
                c.created = true;
            }
            q.command(&transfer_2d(CURSOR_RESOURCE, CURSOR_SIZE, CURSOR_SIZE))?;
        }
        let (px, py, hx, hy) = place(x, y);
        c.queue.post(&cursor_cmd(
            CMD_UPDATE_CURSOR,
            px,
            py,
            CURSOR_RESOURCE,
            hx,
            hy,
        ))
    }

    /// Moves the cursor shown, its top left corner to (`x`, `y`).
    pub(crate) fn move_cursor(&self, x: i32, y: i32) -> KResult<()> {
        let (px, py, hx, hy) = place(x, y);
        let mut c = self.cursor.lock();
        // MOVE_CURSOR keeps the hot spot: off the left or top edge the
        // image is shown again with the hot spot that puts it there.
        if (hx, hy) != c.hot {
            c.hot = (hx, hy);
            return c.queue.post(&cursor_cmd(
                CMD_UPDATE_CURSOR,
                px,
                py,
                CURSOR_RESOURCE,
                hx,
                hy,
            ));
        }
        c.queue.post(&cursor_cmd(CMD_MOVE_CURSOR, px, py, 0, 0, 0))
    }
}

/// The cursor queue and the cursor's image resource.
struct Cursor {
    queue: Queue,
    frames: Vec<u64>,
    created: bool,
    hot: (u32, u32),
}

/// A cursor at (`x`, `y`) as the device takes it: a position on screen
/// and a hot spot in the image (so a cursor partly off the top or left
/// edge has its hot spot at the edge).
fn place(x: i32, y: i32) -> (u32, u32, u32, u32) {
    let max = CURSOR_SIZE as i32 - 1;
    (
        x.max(0) as u32,
        y.max(0) as u32,
        (-x).clamp(0, max) as u32,
        (-y).clamp(0, max) as u32,
    )
}

/// Finds a virtio-gpu device, initialises its control queue and registers
/// it as the scanout backend in `drm.rs`. Does nothing if there is none.
pub fn init() {
    for d in pci::devices() {
        if d.vendor != VENDOR || !DEVICE_IDS.contains(&d.device) {
            continue;
        }
        if d.device == 0x1001 && d.addr.read16(0x2e) != SUBSYSTEM_GPU {
            continue;
        }
        match setup(&d) {
            Ok(gpu) => {
                crate::info!("virtio-gpu: {}x{} scanout", gpu.width(), gpu.height());
                crate::drm::register_gpu(gpu);
            }
            Err(e) => crate::warn!("virtio-gpu at {:?}: {e}", d.addr),
        }
    }
}

impl Gpu {
    pub(crate) fn width(&self) -> u32 {
        self.ctrl.lock().width
    }
    pub(crate) fn height(&self) -> u32 {
        self.ctrl.lock().height
    }
}

fn setup(d: &pci::Device) -> Result<Gpu, &'static str> {
    let caps = virtio_blk::find_caps(d).ok_or("no virtio 1.x capabilities")?;
    d.enable();
    let mut bars = Vec::new();
    let common = Mmio(
        virtio_blk::map_bar(d, caps.common.0, &mut bars).ok_or("bad BAR")? + caps.common.1 as u64,
    );
    let notify_base =
        virtio_blk::map_bar(d, caps.notify.0, &mut bars).ok_or("bad BAR")? + caps.notify.1 as u64;

    common.w8(common::DEVICE_STATUS, 0);
    while common.r8(common::DEVICE_STATUS) != 0 {
        core::hint::spin_loop();
    }
    common.w8(
        common::DEVICE_STATUS,
        virtio_blk::ACKNOWLEDGE | virtio_blk::DRIVER,
    );

    let mut offered = 0u64;
    for sel in 0..2 {
        common.w32(common::DEVICE_FEATURE_SELECT, sel);
        offered |= (common.r32(common::DEVICE_FEATURE) as u64) << (32 * sel);
    }
    if offered & F_VERSION_1 == 0 {
        common.w8(common::DEVICE_STATUS, virtio_blk::FAILED);
        return Err("device does not offer VIRTIO_F_VERSION_1");
    }
    // No VIRGL: 2D scanout only, so the only driver feature is VERSION_1.
    for sel in 0..2 {
        common.w32(common::DRIVER_FEATURE_SELECT, sel);
        common.w32(common::DRIVER_FEATURE, (F_VERSION_1 >> (32 * sel)) as u32);
    }
    common.w8(
        common::DEVICE_STATUS,
        virtio_blk::ACKNOWLEDGE | virtio_blk::DRIVER | virtio_blk::FEATURES_OK,
    );
    if common.r8(common::DEVICE_STATUS) & virtio_blk::FEATURES_OK == 0 {
        common.w8(common::DEVICE_STATUS, virtio_blk::FAILED);
        return Err("features not accepted");
    }

    // Queue 1, the cursor queue: no responses, so a ring and a command
    // page.
    common.w16(common::QUEUE_SELECT, CURSOR_QUEUE);
    let csize = common.r16(common::QUEUE_SIZE).min(QUEUE_SIZE);
    if csize == 0 {
        common.w8(common::DEVICE_STATUS, virtio_blk::FAILED);
        return Err("no cursor queue");
    }
    let cring = frame::alloc_zeroed().ok_or("out of memory")?;
    let ccmd = frame::alloc_zeroed().ok_or("out of memory")?;
    common.w16(common::QUEUE_SIZE, csize);
    common.w16(common::QUEUE_MSIX_VECTOR, 0xffff);
    common.w64(common::QUEUE_DESC, cring);
    common.w64(common::QUEUE_DRIVER, cring + 1024);
    common.w64(common::QUEUE_DEVICE, cring + 2048);
    let cnotify_off = common.r16(common::QUEUE_NOTIFY_OFF) as u64;
    common.w16(common::QUEUE_ENABLE, 1);

    // Queue 0, the control queue.
    common.w16(common::QUEUE_SELECT, CONTROL_QUEUE);
    if common.r16(common::QUEUE_SIZE) < QUEUE_SIZE {
        common.w8(common::DEVICE_STATUS, virtio_blk::FAILED);
        return Err("control queue too small");
    }
    let ring = frame::alloc_zeroed().ok_or("out of memory")?;
    let cmd = frame::alloc_zeroed().ok_or("out of memory")?;
    let resp = frame::alloc_zeroed().ok_or("out of memory")?;
    let mut data = Vec::with_capacity(8);
    for _ in 0..8 {
        data.push(frame::alloc_zeroed().ok_or("out of memory")?);
    }
    common.w16(common::QUEUE_SIZE, QUEUE_SIZE);
    common.w16(common::QUEUE_MSIX_VECTOR, 0xffff); // poll
    common.w64(common::QUEUE_DESC, ring);
    common.w64(common::QUEUE_DRIVER, ring + 1024);
    common.w64(common::QUEUE_DEVICE, ring + 2048);
    let notify_off = common.r16(common::QUEUE_NOTIFY_OFF) as u64;
    common.w16(common::QUEUE_ENABLE, 1);
    common.w8(
        common::DEVICE_STATUS,
        virtio_blk::ACKNOWLEDGE
            | virtio_blk::DRIVER
            | virtio_blk::FEATURES_OK
            | virtio_blk::DRIVER_OK,
    );

    // GET_DISPLAY_INFO on the control queue to learn the mode.
    let mut queue = Queue {
        ring,
        cmd,
        resp,
        data,
        notify: Mmio(notify_base + notify_off * caps.notify.2 as u64),
        index: CONTROL_QUEUE,
        size: QUEUE_SIZE,
        last_used: 0,
        width: 0,
        height: 0,
    };
    let cursor = Cursor {
        queue: Queue {
            ring: cring,
            cmd: ccmd,
            resp: ccmd,
            data: Vec::new(),
            notify: Mmio(notify_base + cnotify_off * caps.notify.2 as u64),
            index: CURSOR_QUEUE,
            size: csize,
            last_used: 0,
            width: 0,
            height: 0,
        },
        frames: Vec::new(),
        created: false,
        hot: (0, 0),
    };
    let info = header(0x0100); // VIRTIO_GPU_CMD_GET_DISPLAY_INFO
    if let Err(e) = queue.command(&info) {
        let ty = unsafe { read_volatile(phys_to_virt(queue.resp).cast::<u32>()) };
        crate::warn!("virtio-gpu: GET_DISPLAY_INFO: {e:?}, response {ty:#x}");
        return Err("GET_DISPLAY_INFO failed");
    }
    // `struct virtio_gpu_resp_display_info`: hdr (24), then pmodes[0].r
    // = { x @24, y @28, width @32, height @36 }.
    let response = phys_to_virt(queue.resp);
    let width = unsafe { read_volatile(response.add(32).cast::<u32>()) };
    let height = unsafe { read_volatile(response.add(36).cast::<u32>()) };
    queue.width = width;
    queue.height = height;

    Ok(Gpu {
        ctrl: Mutex::new(queue),
        cursor: Mutex::new(cursor),
        console: Mutex::new(None),
        resources: Mutex::new(BTreeMap::new()),
        created: Mutex::new(BTreeSet::new()),
        next_id: AtomicU32::new(1),
    })
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn create_2d_layout() {
        let c = create_2d(7, 1280, 800);
        assert_eq!(&c[..4], &0x0101u32.to_le_bytes());
        assert_eq!(&c[24..28], &7u32.to_le_bytes());
        assert_eq!(&c[28..32], &FORMAT_XRGB8888.to_le_bytes());
        assert_eq!(&c[32..36], &1280u32.to_le_bytes());
        assert_eq!(&c[36..40], &800u32.to_le_bytes());
    }

    pub(crate) fn set_scanout_layout() {
        let s = set_scanout(3, 640, 480);
        assert_eq!(&s[..4], &0x0103u32.to_le_bytes());
        assert_eq!(&s[24..28], &0u32.to_le_bytes()); // x
        assert_eq!(&s[28..32], &0u32.to_le_bytes()); // y
        assert_eq!(&s[32..36], &640u32.to_le_bytes());
        assert_eq!(&s[36..40], &480u32.to_le_bytes());
        assert_eq!(&s[40..44], &0u32.to_le_bytes()); // scanout_id
        assert_eq!(&s[44..48], &3u32.to_le_bytes()); // resource_id
    }

    pub(crate) fn flush_and_attach_layout() {
        let f = flush(9, 100, 200);
        assert_eq!(&f[..4], &0x0104u32.to_le_bytes());
        assert_eq!(&f[40..44], &9u32.to_le_bytes());
        let a = attach_backing(9, 4);
        assert_eq!(&a[..4], &0x0106u32.to_le_bytes());
        assert_eq!(&a[24..28], &9u32.to_le_bytes());
        assert_eq!(&a[28..32], &4u32.to_le_bytes());
    }

    pub(crate) fn transfer_and_cursor_layout() {
        let t = transfer_2d(5, 64, 32);
        assert_eq!(&t[..4], &0x0105u32.to_le_bytes());
        assert_eq!(&t[32..36], &64u32.to_le_bytes());
        assert_eq!(&t[36..40], &32u32.to_le_bytes());
        assert_eq!(&t[48..52], &5u32.to_le_bytes());
        let c = cursor_cmd(CMD_UPDATE_CURSOR, 10, 20, 7, 1, 2);
        assert_eq!(&c[..4], &0x0300u32.to_le_bytes());
        assert_eq!(&c[28..32], &10u32.to_le_bytes());
        assert_eq!(&c[32..36], &20u32.to_le_bytes());
        assert_eq!(&c[40..44], &7u32.to_le_bytes());
        assert_eq!(&c[44..48], &1u32.to_le_bytes());
        assert_eq!(&c[48..52], &2u32.to_le_bytes());
        assert_eq!(place(-5, 7), (0, 7, 5, 0));
    }

    pub(crate) fn mem_entry_layout() {
        let mut b = [0u8; 32];
        mem_entry(&mut b, 0, 0x1234_5678_9abc_def0, 4096);
        assert_eq!(&b[..8], &0x1234_5678_9abc_def0u64.to_le_bytes());
        assert_eq!(&b[8..12], &4096u32.to_le_bytes());
    }
}
