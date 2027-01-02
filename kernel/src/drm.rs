//! DRM/KMS on the framebuffer the firmware set up: `/dev/dri/card0`, as
//! Linux's simpledrm offers it, for Wayland compositors and other KMS
//! programs.
//!
//! One CRTC, one primary plane, one encoder and one connected connector
//! with one mode (the firmware's resolution). Programs draw into dumb
//! buffers (ordinary memory they `mmap`), wrap them in framebuffers, and
//! show one with SETCRTC or PAGE_FLIP; the kernel then copies it to the
//! screen (and again on DIRTYFB). Page flips complete at once and send
//! their event. While a program shows its own picture the text console
//! stays off the screen; when its last file closes, the console returns.
//! Atomic modesetting (properties, blobs and the ATOMIC ioctl) is offered
//! alongside the legacy ioctls, and dumb buffers can be shared as dma-buf
//! fds through DRM PRIME. Presentation uses virtio-gpu when the device is
//! present, otherwise the firmware framebuffer. Where that offers virgl,
//! the card is Linux's virtio_gpu to programs: Mesa's virgl driver draws
//! with the host's GPU through the virtgpu ioctls (`virtgpu` below), also
//! on the render node `/dev/dri/renderD128`, which cannot set modes. With
//! Intel's graphics the card is Linux's i915 ([`intel`]).

mod intel;
pub mod sync;

use crate::abi::{Errno, KResult};
use crate::drivers::i915;
use crate::drivers::virtio_gpu::{Gpu, Transfer};
use crate::fs::{FileType, Inode, new_ino, poll};
use crate::mm::vm::AddressSpace;
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use crate::sync::{Mutex, Once, SpinLock};
use crate::task::wait::WaitQueue;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const CRTC: u32 = 0x20;
const ENCODER: u32 = 0x21;
const CONNECTOR: u32 = 0x22;
const PLANE: u32 = 0x23;
const CURSOR_PLANE: u32 = 0x24;
const PROP_TYPE: u32 = 0x30;
const PROP_DPMS: u32 = 0x31;
// Atomic properties (DRM_MODE_PROP_* flags in get_property).
const PROP_ACTIVE: u32 = 0x32;
const PROP_MODE_ID: u32 = 0x33;
const PROP_CRTC_ID: u32 = 0x34;
const PROP_FB_ID: u32 = 0x35;
const PROP_SRC_X: u32 = 0x36;
const PROP_SRC_Y: u32 = 0x37;
const PROP_SRC_W: u32 = 0x38;
const PROP_SRC_H: u32 = 0x39;
const PROP_CRTC_X: u32 = 0x3a;
const PROP_CRTC_Y: u32 = 0x3b;
const PROP_CRTC_W: u32 = 0x3c;
const PROP_CRTC_H: u32 = 0x3d;
// DRM_MODE_PROP_* type bits and the hidden-from-legacy atomic bit.
const PROP_RANGE: u32 = 1 << 1;
const PROP_ENUM: u32 = 1 << 3;
const PROP_BLOB: u32 = 1 << 4;
const PROP_OBJECT: u32 = 1 << 6;
const PROP_IMMUTABLE: u32 = 1 << 2;
const PROP_ATOMIC: u32 = 0x8000_0000;
// DRM_MODE_ATOMIC_* flags.
const ATOMIC_TEST_ONLY: u32 = 0x100;
const ATOMIC_NONBLOCK: u32 = 0x200;
const ATOMIC_ALLOW_MODESET: u32 = 0x400;
const PAGE_FLIP_EVENT: u32 = 0x01;
// DRM_MODE_CURSOR_* flags.
const CURSOR_BO: u32 = 0x01;
const CURSOR_MOVE: u32 = 0x02;
const OBJ_CRTC: u32 = 0xcccc_cccc;
const OBJ_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJ_PLANE: u32 = 0xeeee_eeee;
const XR24: u32 = 0x3432_5258;
const AR24: u32 = 0x3432_5241;

struct Screen {
    base: u64,
    width: u32,
    height: u32,
    /// Bytes per line.
    pitch: u32,
    /// The firmware's pixels are R, G, B (not B, G, R) in memory.
    rgb: bool,
}

static SCREEN: Once<Screen> = Once::new();
static NEXT_ID: AtomicU32 = AtomicU32::new(0x100);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// A dumb buffer: pages the program draws into. Or the pages of a 3D
/// resource, whose picture is on the host.
struct Buffer {
    width: u32,
    height: u32,
    pitch: u32,
    frames: Vec<u64>,
    /// Made with the virtgpu ioctls.
    on_host: bool,
    /// Its virtio-gpu resource, 0 before it has one.
    resource: Mutex<u32>,
    /// The batches of Intel's graphics that use it.
    used: intel::Used,
    /// How its pixels lie there, as the program said: the kind, and the
    /// bytes of a row.
    tiling: Mutex<(u32, u32)>,
}

impl Buffer {
    /// Zeroed memory of at least `size` bytes.
    fn new(width: u32, height: u32, pitch: u32, size: u64) -> KResult<Buffer> {
        // Dropping it gives back what it got so far.
        let mut b = Buffer {
            width,
            height,
            pitch,
            frames: Vec::new(),
            on_host: false,
            resource: Mutex::new(0),
            used: intel::Used::default(),
            tiling: Mutex::new((0, 0)),
        };
        let pages = size.div_ceil(PAGE_SIZE) as usize;
        b.frames
            .try_reserve_exact(pages)
            .map_err(|_| Errno::ENOMEM)?;
        for _ in 0..pages {
            b.frames.push(frame::alloc_zeroed().ok_or(Errno::ENOMEM)?);
        }
        Ok(b)
    }

    fn resource(&self, gpu: &Gpu) -> KResult<u32> {
        let mut id = self.resource.lock();
        if *id == 0 {
            *id = gpu.create_2d(self.pitch / 4, self.height, &self.frames)?;
        }
        Ok(*id)
    }

    /// Has the picture in the pages, for programs that read them: waits
    /// for who draws it, or copies it from the host.
    fn fetch(&self) -> KResult<()> {
        self.used.wait(false, None)?;
        let Some(gpu) = GPU.get().filter(|_| self.on_host) else {
            return Ok(());
        };
        let t = Transfer {
            area: [0, 0, 0, self.width, self.height, 1],
            stride: self.pitch,
            ..Default::default()
        };
        // In no context: the kernel's own.
        gpu.transfer(0, self.resource(gpu)?, false, &t)
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let frames = core::mem::take(&mut self.frames);
        match (*self.resource.get_mut(), GPU.get()) {
            (id @ 1.., Some(gpu)) => gpu.retire(id, frames),
            _ => frames.into_iter().for_each(frame::free),
        }
    }
}

/// A dma-buf: an fd that shares a dumb buffer's pages with another process
/// or device (DRM PRIME). mmap maps the frames directly; SYNC is a no-op
/// on x86, where DMA is coherent.
struct DmaBufFile {
    ino: u64,
    buf: Arc<Buffer>,
}

impl Inode for DmaBufFile {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o644
    }
    fn size(&self) -> u64 {
        self.buf.frames.len() as u64 * PAGE_SIZE
    }
    fn seekable(&self) -> bool {
        false
    }
    fn anon_name(&self) -> Option<&'static str> {
        Some("anon_inode:[dmabuf]")
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        // DMA_BUF_IOCTL_SYNC: nothing to flush on coherent x86, but a
        // picture on the host comes over before it is read (SYNC_READ
        // without SYNC_END).
        if req == 0xc008_6202 {
            // EXPORT_SYNC_FILE: the fence to wait for before it is used.
            const WRITE: u32 = 2;
            let mut b = [0u8; 8];
            mm.copy_from(arg, &mut b)?;
            let fence = self.buf.used.fence(r32(&b, 0) & WRITE != 0);
            let fd = sync::new_sync_file(fence.into_iter().collect())?;
            w32(&mut b, 4, fd as u32);
            mm.copy_to(arg, &b)?;
            Ok(0)
        } else if req == 0x4008_6203 {
            // IMPORT_SYNC_FILE: batches run in their order, so whoever uses
            // it next comes after that fence anyway.
            let mut b = [0u8; 8];
            mm.copy_from(arg, &mut b)?;
            sync::sync_file_fences(r32(&b, 4) as i32)?;
            Ok(0)
        } else if req == 0x4008_6200 {
            let mut flags = [0u8; 8];
            mm.copy_from(arg, &mut flags)?;
            if flags[0] & 0b101 == 1 {
                self.buf.fetch()?;
            }
            Ok(0)
        } else {
            Err(Errno::ENOTTY)
        }
    }
    fn mmap_frames(&self, off: u64, pages: u64) -> Option<KResult<Vec<u64>>> {
        let first = (off / PAGE_SIZE) as usize;
        let end = first.checked_add(pages as usize)?;
        if end > self.buf.frames.len() {
            return Some(Err(Errno::EINVAL));
        }
        Some(Ok(self.buf.frames[first..end].to_vec()))
    }
}

struct Fb {
    buffer: Arc<Buffer>,
    width: u32,
    height: u32,
    pitch: u32,
    offset: u32,
    format: u32,
}

/// What the screen shows: (file id, framebuffer).
static SCANOUT: Mutex<Option<(u64, Arc<Fb>)>> = Mutex::new(None);
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

/// The cursor overlays the scanout. It is blended onto the screen in
/// software (the firmware framebuffer has no cursor plane of its own), so
/// a compositor moving a pointer sees it without re-uploading the picture.
struct CursorState {
    file: u64,
    image: Option<Arc<Buffer>>,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    hot_x: i32,
    hot_y: i32,
}

static CURSOR: SpinLock<CursorState> = SpinLock::new(CursorState {
    file: 0,
    image: None,
    width: 0,
    height: 0,
    x: 0,
    y: 0,
    hot_x: 0,
    hot_y: 0,
});

pub fn init(fb: &bootinfo::Framebuffer) {
    if fb.address == 0 || fb.bpp != 32 {
        return;
    }
    SCREEN.call_once(|| Screen {
        base: fb.address,
        width: fb.width,
        height: fb.height,
        pitch: fb.pitch,
        rgb: fb.format == bootinfo::PixelFormat::Rgbx,
    });
    crate::info!(
        "drm: card0, {}x{} on the firmware framebuffer",
        fb.width,
        fb.height
    );
}

/// The screen's width and height.
pub fn size() -> Option<(u32, u32)> {
    SCREEN.get().map(|s| (s.width, s.height))
}

pub fn present() -> bool {
    SCREEN.get().is_some()
}

/// The virtio-gpu device, registered after PCI discovery. When present it
/// replaces the firmware framebuffer as the scanout backend.
static GPU: Once<Gpu> = Once::new();

pub fn register_gpu(gpu: Gpu) {
    let gpu = GPU.call_once(|| gpu);
    // No linear framebuffer from the firmware (OVMF's virtio-gpu driver
    // only offers Blt): the screen is the GPU's mode, and `/dev/dri/card0`
    // appears now rather than when /dev was filled.
    let dri = || {
        let dev = crate::fs::dev_dir();
        dev.lookup("dri")
            .or_else(|_| dev.create("dri", crate::fs::FileType::Directory, 0o755))
    };
    if SCREEN.get().is_none() {
        let (width, height) = (gpu.width(), gpu.height());
        if width == 0 || height == 0 {
            return;
        }
        SCREEN.call_once(|| Screen {
            base: 0,
            width,
            height,
            pitch: width * 4,
            rgb: false,
        });
        if let Ok(dri) = dri() {
            add_nodes(&dri);
        }
        crate::info!("drm: card0, {width}x{height} on virtio-gpu");
        return;
    }
    // (card0 is there: this adds the render node.)
    if let Ok(dri) = dri() {
        add_nodes(&dri);
    }
    // The console keeps drawing into the firmware framebuffer: it becomes
    // a resource, sent to the screen ten times a second while no DRM
    // program shows a picture of its own.
    let Some(s) = SCREEN.get() else { return };
    if let Err(e) = gpu.attach_console(s.base, s.pitch, s.height) {
        crate::warn!("virtio-gpu: no console on the screen: {e:?}");
        return;
    }
    crate::task::spawn_named("gpuconsole", || {
        loop {
            crate::time::sleep_ms(100);
            if let Some(gpu) = GPU.get() {
                gpu.reap();
            }
            if SCANOUT.lock().is_none()
                && let Some(gpu) = GPU.get()
            {
                let _ = gpu.refresh_console();
            }
        }
    });
}

/// Copies `fb` to the screen (virtio-gpu scanout if available, otherwise
/// the firmware framebuffer, with the cursor on it).
fn show(fb: &Fb) {
    show_rows(fb, 0, fb.height);
}

/// The same for rows `y0..y1` only, which is all that changed. Called with
/// SCANOUT held.
fn show_rows(fb: &Fb, y0: u32, y1: u32) {
    let y1 = y1.min(fb.height);
    if y0 >= y1 {
        return;
    }
    if let Some(gpu) = GPU.get() {
        if let Ok(id) = fb.buffer.resource(gpu) {
            let whole = y0 == 0 && y1 == fb.height;
            let _ = if whole || fb.offset != 0 || fb.buffer.on_host {
                gpu.present(id, fb.width, fb.height, !fb.buffer.on_host)
            } else {
                gpu.present_rows(id, fb.width, y0, y1, fb.pitch)
            };
        }
        return;
    }
    let Some(s) = SCREEN.get() else { return };
    let _ = fb.buffer.used.wait(false, None);
    let w = fb.width.min(s.width) as usize;
    let h = y1.min(s.height) as usize;
    let mut row = vec![0u8; w * 4];
    for y in y0 as usize..h {
        let mut off = fb.offset as usize + y * fb.pitch as usize;
        let mut done = 0;
        while done < row.len() {
            let page = off / PAGE_SIZE as usize;
            let in_page = off % PAGE_SIZE as usize;
            let n = (PAGE_SIZE as usize - in_page).min(row.len() - done);
            let Some(&phys) = fb.buffer.frames.get(page) else {
                return;
            };
            let src = unsafe { core::slice::from_raw_parts(phys_to_virt(phys).add(in_page), n) };
            row[done..done + n].copy_from_slice(src);
            done += n;
            off += n;
        }
        if s.rgb {
            for p in row.as_chunks_mut::<4>().0.iter_mut() {
                p.swap(0, 2);
            }
        }
        let dst = phys_to_virt(s.base + (y * s.pitch as usize) as u64);
        unsafe { core::ptr::copy_nonoverlapping(row.as_ptr(), dst, row.len()) };
    }
    blend_cursor(y0 as i32, h as i32);
}

/// Reads one byte at `off` from a dumb buffer (walking its page array).
fn buf_byte(buf: &Buffer, off: usize) -> Option<u8> {
    let page = off / PAGE_SIZE as usize;
    let in_page = off % PAGE_SIZE as usize;
    let phys = *buf.frames.get(page)?;
    Some(unsafe { *phys_to_virt(phys).add(in_page) })
}

/// Alpha-blends a single source byte over a destination byte.
#[inline]
fn blend_byte(dst: *mut u8, src: u8, alpha: u8) {
    unsafe {
        let (d, s, a) = (*dst as u32, src as u32, alpha as u32);
        *dst = ((s * a + d * (255 - a)) / 255) as u8;
    }
}

/// Blends the cursor image (ARGB8888) over the picture's rows `y0..y1`,
/// just copied to the firmware framebuffer. (virtio-gpu has a cursor plane
/// of its own, see `cursor_to_gpu`.)
fn blend_cursor(y0: i32, y1: i32) {
    let Some(s) = SCREEN.get() else { return };
    let cur = CURSOR.lock();
    let Some(image) = cur.image.as_ref() else {
        return;
    };
    let (cw, ch) = (cur.width as i32, cur.height as i32);
    if cw == 0 || ch == 0 {
        return;
    }
    for cy in 0..ch {
        for cx in 0..cw {
            let (sx, sy) = (cur.x + cx, cur.y + cy);
            if sx < 0 || sy < y0 || sx >= s.width as i32 || sy >= y1 {
                continue;
            }
            let off = cy as usize * image.pitch as usize + cx as usize * 4;
            let (Some(b), Some(g), Some(r), Some(a)) = (
                buf_byte(image, off),
                buf_byte(image, off + 1),
                buf_byte(image, off + 2),
                buf_byte(image, off + 3),
            ) else {
                continue;
            };
            if a == 0 {
                continue;
            }
            let dst =
                phys_to_virt(s.base + (sy as usize * s.pitch as usize + sx as usize * 4) as u64);
            unsafe {
                if s.rgb {
                    blend_byte(dst, r, a);
                    blend_byte(dst.add(1), g, a);
                    blend_byte(dst.add(2), b, a);
                } else {
                    blend_byte(dst, b, a);
                    blend_byte(dst.add(1), g, a);
                    blend_byte(dst.add(2), r, a);
                }
            }
        }
    }
}

/// Redraws rows `y0..y1` of the picture, where the cursor was or is now.
fn redraw(y0: i32, y1: i32) {
    // virtio-gpu's cursor plane needs no repaint of the picture.
    if GPU.get().is_some() {
        return;
    }
    let sc = SCANOUT.lock();
    if let Some((_, fb)) = sc.as_ref() {
        show_rows(fb, y0.max(0) as u32, y1.max(0) as u32);
    }
}

/// Installs a new cursor image/position and repaints the screen.
#[allow(clippy::too_many_arguments)]
fn set_cursor_state(
    file: u64,
    image: Option<Arc<Buffer>>,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    hot_x: i32,
    hot_y: i32,
) {
    if let Some(gpu) = GPU.get() {
        let moved_only = {
            let cur = CURSOR.lock();
            match (&cur.image, &image) {
                (Some(a), Some(b)) => {
                    Arc::ptr_eq(a, b) && cur.width == width && cur.height == height
                }
                _ => false,
            }
        };
        cursor_to_gpu(gpu, image.as_deref(), width, height, x, y, moved_only);
    }
    let (was, is) = {
        let mut cur = CURSOR.lock();
        let was = (cur.y, cur.y.saturating_add(cur.height as i32));
        cur.file = file;
        cur.image = image;
        cur.width = width;
        cur.height = height;
        cur.x = x;
        cur.y = y;
        cur.hot_x = hot_x;
        cur.hot_y = hot_y;
        (was, (y, y.saturating_add(height as i32)))
    };
    if was.0 < is.1 && is.0 < was.1 {
        redraw(was.0.min(is.0), was.1.max(is.1));
    } else {
        redraw(was.0, was.1);
        redraw(is.0, is.1);
    }
}

/// The cursor on virtio-gpu's cursor plane: a new image (cut to the
/// device's 64x64), a move, or hidden.
fn cursor_to_gpu(
    gpu: &Gpu,
    image: Option<&Buffer>,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    moved_only: bool,
) {
    use crate::drivers::virtio_gpu::CURSOR_SIZE;
    let Some(buf) = image.filter(|_| width > 0 && height > 0) else {
        let _ = gpu.set_cursor(None, 0, 0);
        return;
    };
    if moved_only {
        let _ = gpu.move_cursor(x, y);
        return;
    }
    let side = CURSOR_SIZE as usize;
    let mut argb = vec![0u8; side * side * 4];
    for row in 0..(height as usize).min(side) {
        for col in 0..(width as usize).min(side) * 4 {
            if let Some(v) = buf_byte(buf, row * buf.pitch as usize + col) {
                argb[row * side * 4 + col] = v;
            }
        }
    }
    let _ = gpu.set_cursor(Some(&argb), x, y);
}

/// The console's picture, kept while the screen is dark.
static DARK: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// Makes the screen dark for a suspend, or shows again what it showed. A
/// firmware framebuffer cannot be turned off, only black.
pub fn blank(on: bool) {
    let sc = SCANOUT.lock();
    let picture = sc.as_ref().map(|(_, fb)| fb);
    if let Some(gpu) = GPU.get() {
        if on {
            let _ = gpu.blank();
        } else if let Some(fb) = picture {
            show(fb);
        } else {
            let _ = gpu.show_console();
        }
        return;
    }
    let Some(s) = SCREEN.get() else { return };
    let len = s.pitch as usize * s.height as usize;
    let screen = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(s.base), len) };
    if on {
        if picture.is_none() {
            let mut copy = Vec::new();
            if copy.try_reserve_exact(len).is_err() {
                return;
            }
            copy.extend_from_slice(screen);
            *DARK.lock() = Some(copy);
        }
        screen.fill(0);
    } else if let Some(fb) = picture {
        show(fb);
    } else if let Some(copy) = DARK.lock().take() {
        screen.copy_from_slice(&copy);
    }
}

fn set_scanout(file: u64, fb: Option<Arc<Fb>>) {
    let mut sc = SCANOUT.lock();
    match fb {
        Some(fb) => {
            crate::console::set_graphics(true);
            show(&fb);
            *sc = Some((file, fb));
        }
        None => {
            if sc.take().is_some() {
                crate::console::set_graphics(false);
                if let Some(gpu) = GPU.get() {
                    let _ = gpu.show_console();
                }
            }
        }
    }
}

/// `/dev/dri/card0`, or `/dev/dri/renderD128`: minor 0 or 128.
pub struct CardNode {
    ino: u64,
    minor: u32,
}

/// Whether programs can draw with the GPU.
pub fn has_3d() -> bool {
    i915::gpu().is_some() || GPU.get().is_some_and(|g| g.has_3d())
}

/// A GPU that draws and shows nothing itself has started.
pub fn new_render_node() {
    if let Ok(dri) = crate::fs::dev_dir().lookup("dri") {
        let _ = dri.insert("renderD128", node(128));
    }
}

/// The PCI device of the GPU that programs can draw with.
pub fn device_3d() -> Option<crate::drivers::pci::Device> {
    if let Some(gpu) = i915::gpu() {
        return Some(gpu.device.clone());
    }
    Some(GPU.get().filter(|g| g.has_3d())?.device.clone())
}

fn node(minor: u32) -> Arc<CardNode> {
    let ino = new_ino();
    Arc::new(CardNode { ino, minor })
}

/// Puts the device nodes into `/dev/dri`.
pub fn add_nodes(dri: &Arc<dyn Inode>) {
    let _ = dri.insert("card0", node(0));
    if has_3d() {
        let _ = dri.insert("renderD128", node(128));
    }
}

impl Inode for CardNode {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(226, self.minor)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn open_fifo(&self, _flags: u32) -> Option<Arc<dyn Inode>> {
        Some(Arc::new(DrmFile {
            id: NEXT_FILE.fetch_add(1, Ordering::Relaxed),
            ino: self.ino,
            minor: self.minor,
            context: Mutex::new(false),
            intel: intel::Session::default(),
            st: SpinLock::new(State::default()),
            events: SpinLock::new(VecDeque::new()),
            wait: WaitQueue::new(),
        }))
    }
}

#[derive(Default)]
struct State {
    buffers: BTreeMap<u32, Arc<Buffer>>,
    fbs: BTreeMap<u32, Arc<Fb>>,
    /// Blob properties (notably MODE_ID), keyed by their object id.
    blobs: BTreeMap<u32, Vec<u8>>,
    next_handle: u32,
    universal: bool,
    /// The current atomic state of the CRTC, connector and planes.
    crtc_active: bool,
    crtc_mode: u32,
    connector_crtc: u32,
    plane_fb: u32,
    plane_crtc: u32,
    cursor_fb: u32,
    cursor_crtc: u32,
}

/// One open file of the card: its buffers, framebuffers and events.
pub struct DrmFile {
    id: u64,
    ino: u64,
    minor: u32,
    /// Whether it has a context on the host, `id`.
    context: Mutex<bool>,
    intel: intel::Session,
    st: SpinLock<State>,
    events: SpinLock<VecDeque<[u8; 32]>>,
    wait: WaitQueue,
}

impl Drop for DrmFile {
    fn drop(&mut self) {
        let mine = SCANOUT.lock().as_ref().is_some_and(|(f, _)| *f == self.id);
        if mine {
            set_scanout(self.id, None);
        }
        if CURSOR.lock().file == self.id {
            set_cursor_state(self.id, None, 0, 0, 0, 0, 0, 0);
        }
        if let Some(gpu) = GPU.get().filter(|_| *self.context.get_mut()) {
            gpu.destroy_context(self.id as u32);
        }
    }
}

fn mode_info(s: &Screen) -> [u8; 68] {
    let mut m = [0u8; 68];
    let (w, h) = (s.width as u16, s.height as u16);
    let (ht, vt) = (w + 48, h + 9);
    let clock = ht as u32 * vt as u32 * 60 / 1000;
    m[0..4].copy_from_slice(&clock.to_le_bytes());
    for (i, v) in [w, w + 16, w + 32, ht, 0, h, h + 3, h + 6, vt, 0]
        .iter()
        .enumerate()
    {
        m[4 + i * 2..6 + i * 2].copy_from_slice(&v.to_le_bytes());
    }
    m[24..28].copy_from_slice(&60u32.to_le_bytes());
    m[28..32].copy_from_slice(&0xau32.to_le_bytes()); // -hsync, -vsync
    m[32..36].copy_from_slice(&0x48u32.to_le_bytes()); // preferred | driver
    let name = alloc::format!("{w}x{h}");
    m[36..36 + name.len()].copy_from_slice(name.as_bytes());
    m
}

fn r32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn r64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn w32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn w64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Copies `ids` to the user array at `ptr` if it has room for them all
/// (`cap` entries); returns how many there are, as the ioctls report.
fn put_ids(mm: &AddressSpace, ptr: u64, cap: u32, ids: &[u32]) -> KResult<u32> {
    if ptr != 0 && cap as usize >= ids.len() {
        let b: Vec<u8> = ids.iter().flat_map(|i| i.to_le_bytes()).collect();
        mm.copy_to(ptr, &b)?;
    }
    Ok(ids.len() as u32)
}

fn put_u64s(mm: &AddressSpace, ptr: u64, cap: u32, v: &[u64]) -> KResult<u32> {
    if ptr != 0 && cap as usize >= v.len() {
        let b: Vec<u8> = v.iter().flat_map(|i| i.to_le_bytes()).collect();
        mm.copy_to(ptr, &b)?;
    }
    Ok(v.len() as u32)
}

/// What `GETPROPERTY` reports about a property.
struct PropMeta {
    name: &'static str,
    flags: u32,
    values: &'static [u64],
    enums: &'static [(u64, &'static str)],
}

fn prop_meta(id: u32) -> KResult<PropMeta> {
    Ok(match id {
        PROP_TYPE => PropMeta {
            name: "type",
            flags: PROP_ENUM | PROP_IMMUTABLE,
            values: &[],
            enums: &[(0, "Overlay"), (1, "Primary"), (2, "Cursor")],
        },
        PROP_DPMS => PropMeta {
            name: "DPMS",
            flags: PROP_ENUM,
            values: &[],
            enums: &[(0, "On"), (1, "Standby"), (2, "Suspend"), (3, "Off")],
        },
        PROP_ACTIVE => PropMeta {
            name: "ACTIVE",
            flags: PROP_RANGE | PROP_ATOMIC,
            values: &[0, 1],
            enums: &[],
        },
        PROP_MODE_ID => PropMeta {
            name: "MODE_ID",
            flags: PROP_BLOB | PROP_ATOMIC,
            values: &[],
            enums: &[],
        },
        PROP_CRTC_ID => PropMeta {
            name: "CRTC_ID",
            flags: PROP_OBJECT | PROP_ATOMIC,
            values: &[],
            enums: &[],
        },
        PROP_FB_ID => PropMeta {
            name: "FB_ID",
            flags: PROP_OBJECT | PROP_ATOMIC,
            values: &[],
            enums: &[],
        },
        PROP_SRC_X | PROP_SRC_Y | PROP_CRTC_X | PROP_CRTC_Y => PropMeta {
            name: match id {
                PROP_SRC_X => "SRC_X",
                PROP_SRC_Y => "SRC_Y",
                PROP_CRTC_X => "CRTC_X",
                _ => "CRTC_Y",
            },
            flags: PROP_RANGE | PROP_ATOMIC,
            values: &[0, 16384],
            enums: &[],
        },
        PROP_SRC_W | PROP_SRC_H | PROP_CRTC_W | PROP_CRTC_H => PropMeta {
            name: match id {
                PROP_SRC_W => "SRC_W",
                PROP_SRC_H => "SRC_H",
                PROP_CRTC_W => "CRTC_W",
                _ => "CRTC_H",
            },
            flags: PROP_RANGE | PROP_ATOMIC,
            // Widths and heights are 16.16 fixed point.
            values: &[0, (16384u64) << 16],
            enums: &[],
        },
        _ => return Err(Errno::ENOENT),
    })
}

/// Properties attached to each mode object, with their current values.
fn object_props(st: &State, obj_type: u32, obj_id: u32) -> KResult<(Vec<u32>, Vec<u64>)> {
    Ok(match obj_type {
        OBJ_CRTC => (
            alloc::vec![PROP_ACTIVE, PROP_MODE_ID],
            alloc::vec![st.crtc_active as u64, st.crtc_mode as u64],
        ),
        OBJ_CONNECTOR => (
            alloc::vec![PROP_CRTC_ID, PROP_DPMS],
            alloc::vec![st.connector_crtc as u64, 0],
        ),
        OBJ_PLANE if obj_id == PLANE => (
            alloc::vec![
                PROP_TYPE,
                PROP_FB_ID,
                PROP_CRTC_ID,
                PROP_SRC_X,
                PROP_SRC_Y,
                PROP_SRC_W,
                PROP_SRC_H,
                PROP_CRTC_X,
                PROP_CRTC_Y,
                PROP_CRTC_W,
                PROP_CRTC_H,
            ],
            alloc::vec![
                1, // primary plane
                st.plane_fb as u64,
                st.plane_crtc as u64,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ],
        ),
        OBJ_PLANE if obj_id == CURSOR_PLANE => {
            let cur = CURSOR.lock();
            (
                alloc::vec![
                    PROP_TYPE,
                    PROP_FB_ID,
                    PROP_CRTC_ID,
                    PROP_CRTC_X,
                    PROP_CRTC_Y,
                ],
                alloc::vec![
                    2, // cursor plane
                    st.cursor_fb as u64,
                    st.cursor_crtc as u64,
                    (cur.x as i64 as u64) & 0xffff_ffff,
                    (cur.y as i64 as u64) & 0xffff_ffff,
                ],
            )
        }
        _ => return Err(Errno::ENOENT),
    })
}

impl DrmFile {
    fn queue_event(&self, ty: u32, user_data: u64) {
        let now = crate::time::monotonic_ns();
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed) as u32;
        let mut e = [0u8; 32];
        w32(&mut e, 0, ty);
        w32(&mut e, 4, 32);
        w64(&mut e, 8, user_data);
        w32(&mut e, 16, (now / 1_000_000_000) as u32);
        w32(&mut e, 20, (now % 1_000_000_000 / 1000) as u32);
        w32(&mut e, 24, seq);
        w32(&mut e, 28, CRTC);
        self.events.lock().push_back(e);
        GENERATION.fetch_add(1, Ordering::Relaxed);
        self.wait.wake_all();
        crate::fs::poll_notify();
    }

    fn fb(&self, id: u32) -> KResult<Arc<Fb>> {
        self.st.lock().fbs.get(&id).cloned().ok_or(Errno::ENOENT)
    }

    fn add_fb(
        &self,
        handle: u32,
        width: u32,
        height: u32,
        pitch: u32,
        offset: u32,
        format: u32,
    ) -> KResult<u32> {
        let mut st = self.st.lock();
        let buffer = st.buffers.get(&handle).cloned().ok_or(Errno::ENOENT)?;
        let need = offset as u64 + pitch as u64 * height as u64;
        if width == 0
            || height == 0
            || pitch < width * 4
            || need > buffer.frames.len() as u64 * PAGE_SIZE
        {
            return Err(Errno::EINVAL);
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        st.fbs.insert(
            id,
            Arc::new(Fb {
                buffer,
                width,
                height,
                pitch,
                offset,
                format,
            }),
        );
        Ok(id)
    }

    fn buffer(&self, handle: u32) -> KResult<Arc<Buffer>> {
        let b = self.st.lock().buffers.get(&handle).cloned();
        b.ok_or(Errno::ENOENT)
    }

    /// A handle for `b`, which the file's context may use too.
    fn add_buffer(&self, b: Arc<Buffer>) -> KResult<u32> {
        if let Some(gpu) = GPU.get().filter(|_| *self.context.lock()) {
            gpu.attach_context(self.id as u32, b.resource(gpu)?, true)?;
        }
        let mut st = self.st.lock();
        st.next_handle += 1;
        let handle = st.next_handle;
        st.buffers.insert(handle, b);
        Ok(handle)
    }

    fn close(&self, handle: u32) -> Option<()> {
        let b = self.st.lock().buffers.remove(&handle)?;
        self.intel.close(&b);
        if let Some(gpu) = GPU.get().filter(|_| *self.context.lock())
            && let Ok(id) = b.resource(gpu)
        {
            let _ = gpu.attach_context(self.id as u32, id, false);
        }
        Some(())
    }

    /// The file's context on the host, made when it is first needed.
    fn context(&self, gpu: &Gpu) -> KResult<u32> {
        let mut made = self.context.lock();
        let ctx = self.id as u32;
        if !*made {
            gpu.create_context(ctx)?;
            let old: Vec<_> = self.st.lock().buffers.values().cloned().collect();
            for b in old {
                gpu.attach_context(ctx, b.resource(gpu)?, true)?;
            }
            *made = true;
        }
        Ok(ctx)
    }

    /// Linux's virtio_gpu ioctls (`virtgpu_drm.h`), as Mesa's virgl driver
    /// uses them. A command is done when its ioctl returns, so nothing is
    /// ever busy and there are no fences.
    fn virtgpu(&self, nr: u32, b: &mut [u8], mm: &AddressSpace) -> KResult<()> {
        let gpu = GPU.get().filter(|g| g.has_3d()).ok_or(Errno::EINVAL)?;
        match nr {
            0x01 => {
                // MAP
                let h = r32(b, 8);
                self.buffer(h)?;
                w64(b, 0, (h as u64) << 32);
            }
            0x02 => {
                // EXECBUFFER
                let (flags, size) = (r32(b, 0), r32(b, 4) as usize);
                if flags != 0 || size == 0 || !size.is_multiple_of(4) {
                    return Err(Errno::EINVAL);
                }
                let command = r64(b, 8);
                let ctx = self.context(gpu)?;
                gpu.run(ctx, size, |at, page| {
                    mm.copy_from(command + at as u64, page)
                })?;
            }
            0x03 => {
                // GETPARAM
                let v: i32 = match r64(b, 0) {
                    1 | 2 => 1,     // 3D_FEATURES, CAPSET_QUERY_FIX
                    3..=6 | 8 => 0, // blobs, CONTEXT_INIT, debug names
                    7 => 0b110,     // SUPPORTED_CAPSET_IDs
                    _ => return Err(Errno::EINVAL),
                };
                mm.copy_to(r64(b, 8), &v.to_le_bytes())?;
            }
            0x04 => {
                // RESOURCE_CREATE
                let what: [u32; 10] = core::array::from_fn(|i| r32(b, i * 4));
                let size = r32(b, 48).max(1) as u64;
                let ctx = self.context(gpu)?;
                let mut buf = Buffer::new(what[3], what[4], what[3].saturating_mul(4), size)?;
                let id = gpu.create_3d(ctx, &what, &buf.frames)?;
                buf.on_host = true;
                *buf.resource.get_mut() = id;
                let handle = self.add_buffer(Arc::new(buf))?;
                w32(b, 40, handle);
                w32(b, 44, id);
            }
            0x05 => {
                // RESOURCE_INFO
                let buf = self.buffer(r32(b, 0))?;
                self.context(gpu)?;
                w32(b, 4, buf.resource(gpu)?);
                w32(b, 8, (buf.frames.len() as u64 * PAGE_SIZE) as u32);
                w32(b, 12, 0);
            }
            0x06 | 0x07 => {
                // TRANSFER_FROM_HOST, TRANSFER_TO_HOST
                let buf = self.buffer(r32(b, 0))?;
                let ctx = self.context(gpu)?;
                let t = Transfer {
                    area: core::array::from_fn(|i| r32(b, 4 + i * 4)),
                    level: r32(b, 28),
                    offset: r32(b, 32) as u64,
                    stride: r32(b, 36),
                    layer_stride: r32(b, 40),
                };
                gpu.transfer(ctx, buf.resource(gpu)?, nr == 0x07, &t)?;
            }
            0x08 => {
                self.buffer(r32(b, 0))?; // WAIT
            }
            0x09 => {
                // GET_CAPS
                let caps = gpu.capset(r32(b, 0), r32(b, 4))?;
                let n = caps.len().min(r32(b, 16) as usize);
                mm.copy_to(r64(b, 8), &caps[..n])?;
            }
            _ => return Err(Errno::EINVAL),
        }
        Ok(())
    }

    /// Handles MODE_CURSOR (0xa3) and MODE_CURSOR2 (0xbb). CURSOR_BO sets
    /// the image (a dumb-buffer handle) and position; CURSOR_MOVE only
    /// moves it; a zero handle hides it.
    fn set_cursor(&self, b: &[u8], cursor2: bool) -> KResult<()> {
        if r32(b, 4) != CRTC {
            return Err(Errno::ENOENT);
        }
        let (flags, x, y) = (r32(b, 0), r32(b, 8) as i32, r32(b, 12) as i32);
        if flags & !(CURSOR_BO | CURSOR_MOVE) != 0 {
            return Err(Errno::EINVAL);
        }
        if flags & CURSOR_MOVE != 0 && flags & CURSOR_BO == 0 {
            // Move only: keep the current image, but it must be ours. Copy
            // the state out before repainting (set_cursor_state relocks).
            let (image, width, height, hot_x, hot_y) = {
                let cur = CURSOR.lock();
                if cur.file != self.id || cur.image.is_none() {
                    return Err(Errno::EINVAL);
                }
                (
                    cur.image.clone(),
                    cur.width,
                    cur.height,
                    cur.hot_x,
                    cur.hot_y,
                )
            };
            set_cursor_state(self.id, image, width, height, x, y, hot_x, hot_y);
            return Ok(());
        }
        let (width, height, handle) = (r32(b, 16), r32(b, 20), r32(b, 24));
        let (hot_x, hot_y) = if cursor2 {
            (r32(b, 28) as i32, r32(b, 32) as i32)
        } else {
            (0, 0)
        };
        let image = if handle == 0 {
            None
        } else {
            if width == 0 || height == 0 || width > 256 || height > 256 {
                return Err(Errno::EINVAL);
            }
            let buf = self
                .st
                .lock()
                .buffers
                .get(&handle)
                .cloned()
                .ok_or(Errno::ENOENT)?;
            if width * 4 > buf.pitch
                || height as u64 * buf.pitch as u64 > buf.frames.len() as u64 * PAGE_SIZE
            {
                return Err(Errno::EINVAL);
            }
            Some(buf)
        };
        // A new image, even in the same buffer: virtio-gpu takes it again.
        CURSOR.lock().image = None;
        set_cursor_state(
            self.id,
            image,
            if handle == 0 { 0 } else { width },
            if handle == 0 { 0 } else { height },
            x,
            y,
            hot_x,
            hot_y,
        );
        Ok(())
    }

    /// Applies one `DRM_MODE_ATOMIC` transaction: read the property arrays,
    /// validate the whole state, then install it at once (or only validate
    /// it for TEST_ONLY). The geometry is fixed to one full-screen plane,
    /// so those properties are checked but do not change the blit.
    fn atomic(&self, b: &[u8], mm: &AddressSpace) -> KResult<()> {
        let flags = r32(b, 0);
        if flags & !(ATOMIC_TEST_ONLY | ATOMIC_NONBLOCK | ATOMIC_ALLOW_MODESET | PAGE_FLIP_EVENT)
            != 0
        {
            return Err(Errno::EINVAL);
        }
        let nobj = r32(b, 4) as usize;
        if nobj > 64 {
            return Err(Errno::EINVAL);
        }
        let (objs_ptr, counts_ptr) = (r64(b, 8), r64(b, 16));
        let (props_ptr, vals_ptr) = (r64(b, 24), r64(b, 32));
        let user_data = r64(b, 48);

        let mut objs = Vec::with_capacity(nobj);
        let mut counts = Vec::with_capacity(nobj);
        for i in 0..nobj {
            let mut x = [0u8; 4];
            mm.copy_from(objs_ptr + i as u64 * 4, &mut x)?;
            objs.push(u32::from_le_bytes(x));
            mm.copy_from(counts_ptr + i as u64 * 4, &mut x)?;
            counts.push(u32::from_le_bytes(x));
        }
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        if total > 256 {
            return Err(Errno::EINVAL);
        }
        let mut props = Vec::with_capacity(total);
        let mut values = Vec::with_capacity(total);
        for i in 0..total {
            let mut p = [0u8; 4];
            mm.copy_from(props_ptr + i as u64 * 4, &mut p)?;
            props.push(u32::from_le_bytes(p));
            let mut v = [0u8; 8];
            mm.copy_from(vals_ptr + i as u64 * 8, &mut v)?;
            values.push(u64::from_le_bytes(v));
        }

        let mut st = self.st.lock();
        let (mut active, mut mode, mut conn_crtc, mut plane_fb, mut plane_crtc) = (
            st.crtc_active,
            st.crtc_mode,
            st.connector_crtc,
            st.plane_fb,
            st.plane_crtc,
        );
        let (mut cursor_fb, mut cursor_crtc) = (st.cursor_fb, st.cursor_crtc);
        let (mut cursor_x, mut cursor_y) = {
            let cur = CURSOR.lock();
            (cur.x, cur.y)
        };
        let mut cursor_updated = false;
        let mut i = 0;
        for (j, &obj) in objs.iter().enumerate() {
            for _ in 0..counts[j] {
                let (prop, val) = (props[i], values[i]);
                i += 1;
                match (obj, prop) {
                    (CRTC, PROP_ACTIVE) => {
                        if val > 1 {
                            return Err(Errno::EINVAL);
                        }
                        active = val != 0;
                    }
                    (CRTC, PROP_MODE_ID) => {
                        let id = u32::try_from(val).map_err(|_| Errno::EINVAL)?;
                        if id != 0 && !st.blobs.contains_key(&id) {
                            return Err(Errno::ENOENT);
                        }
                        mode = id;
                    }
                    (CONNECTOR, PROP_CRTC_ID)
                    | (PLANE, PROP_CRTC_ID)
                    | (CURSOR_PLANE, PROP_CRTC_ID) => {
                        if val != 0 && val != CRTC as u64 {
                            return Err(Errno::EINVAL);
                        }
                        match obj {
                            CONNECTOR => conn_crtc = val as u32,
                            PLANE => plane_crtc = val as u32,
                            _ => {
                                cursor_crtc = val as u32;
                                cursor_updated = true;
                            }
                        }
                    }
                    (PLANE, PROP_FB_ID) | (CURSOR_PLANE, PROP_FB_ID) => {
                        let id = u32::try_from(val).map_err(|_| Errno::EINVAL)?;
                        if id != 0 && !st.fbs.contains_key(&id) {
                            return Err(Errno::ENOENT);
                        }
                        if obj == PLANE {
                            plane_fb = id;
                        } else {
                            cursor_fb = id;
                            cursor_updated = true;
                        }
                    }
                    (
                        PLANE,
                        PROP_SRC_X | PROP_SRC_Y | PROP_SRC_W | PROP_SRC_H | PROP_CRTC_X
                        | PROP_CRTC_Y | PROP_CRTC_W | PROP_CRTC_H,
                    ) => {
                        if val > (16384u64) << 16 {
                            return Err(Errno::EINVAL);
                        }
                    }
                    (CURSOR_PLANE, PROP_CRTC_X) => {
                        cursor_x = val as i32;
                        cursor_updated = true;
                    }
                    (CURSOR_PLANE, PROP_CRTC_Y) => {
                        cursor_y = val as i32;
                        cursor_updated = true;
                    }
                    _ => return Err(Errno::EINVAL),
                }
            }
        }
        if flags & ATOMIC_TEST_ONLY != 0 {
            return Ok(());
        }
        // Legacy and atomic endpoints share the scanout: the atomic state
        // now describes what SETCRTC/PAGE_FLIP report too.
        let cursor_buffer = st
            .fbs
            .get(&cursor_fb)
            .map(|fb| (fb.buffer.clone(), fb.width.min(256), fb.height.min(256)));
        st.crtc_active = active;
        st.crtc_mode = mode;
        st.connector_crtc = conn_crtc;
        st.plane_fb = plane_fb;
        st.plane_crtc = plane_crtc;
        st.cursor_fb = cursor_fb;
        st.cursor_crtc = cursor_crtc;
        drop(st);
        if active && plane_fb != 0 {
            let fb = self.fb(plane_fb)?;
            set_scanout(self.id, Some(fb));
        } else if !active {
            set_scanout(self.id, None);
        }
        if cursor_updated {
            if let Some((image, w, h)) = cursor_buffer {
                let (hot_x, hot_y) = {
                    let cur = CURSOR.lock();
                    (cur.hot_x, cur.hot_y)
                };
                set_cursor_state(self.id, Some(image), w, h, cursor_x, cursor_y, hot_x, hot_y);
            } else {
                set_cursor_state(self.id, None, 0, 0, cursor_x, cursor_y, 0, 0);
            }
        }
        if flags & PAGE_FLIP_EVENT != 0 {
            self.queue_event(2, user_data);
        }
        Ok(())
    }

    fn handle(&self, nr: u32, b: &mut [u8], mm: &AddressSpace) -> KResult<()> {
        let s = SCREEN.get().ok_or(Errno::ENODEV)?;
        if (0x40..0xa0).contains(&nr) {
            if i915::gpu().is_some() {
                return self.intel(nr - 0x40, b, mm);
            }
            return self.virtgpu(nr - 0x40, b, mm);
        }
        if let Some(r) = self.intel.objects.ioctl(nr, b, mm) {
            return r;
        }
        // A render node draws, and shares buffers, and nothing else.
        if self.minor == 128 && !matches!(nr, 0x00 | 0x09 | 0x0c | 0x2d | 0x2e) {
            return Err(Errno::EACCES);
        }
        match nr {
            0x00 => {
                // VERSION
                // Linux's virtio_gpu is 0.1.0; with 0.0 Mesa knows not to
                // ask for fence files, which are not there.
                let (major, texts) = if i915::gpu().is_some() {
                    (1, [&b"i915"[..], b"20201103", b"Intel Graphics"])
                } else if has_3d() {
                    (0, [&b"virtio_gpu"[..], b"0", b"virtio GPU"])
                } else {
                    (
                        1,
                        [
                            &b"simpledrm"[..],
                            b"20200625",
                            b"DRM over the firmware framebuffer",
                        ],
                    )
                };
                w32(b, 0, major);
                w32(b, 4, 0);
                w32(b, 8, !has_3d() as u32);
                for (i, text) in texts.iter().enumerate() {
                    let o = 16 + i * 16;
                    let cap = r64(b, o) as usize;
                    let ptr = r64(b, o + 8);
                    if ptr != 0 && cap > 0 {
                        mm.copy_to(ptr, &text[..text.len().min(cap)])?;
                    }
                    w64(b, o, text.len() as u64);
                }
            }
            0x01 | 0x02 => {
                // GET_UNIQUE / GET_MAGIC: empty.
                if nr == 0x02 {
                    w32(b, 0, 1);
                } else {
                    w64(b, 0, 0);
                }
            }
            0x09 => {
                // GEM_CLOSE
                self.close(r32(b, 0)).ok_or(Errno::EINVAL)?;
            }
            0x0c => {
                let v = match r64(b, 0) {
                    0x1 => 1,        // DUMB_BUFFER
                    0x3 => 24,       // DUMB_PREFERRED_DEPTH
                    0x5 => 3,        // PRIME: import and export
                    0x6 => 1,        // TIMESTAMP_MONOTONIC
                    0x8 | 0x9 => 64, // CURSOR_WIDTH/HEIGHT
                    0x12 => 1,       // CRTC_IN_VBLANK_EVENT
                    // SYNCOBJ, SYNCOBJ_TIMELINE
                    0x13 | 0x14 => i915::gpu().is_some() as u64,
                    0x2 | 0x4 | 0x7 | 0x10 | 0x11 | 0x15 => 0,
                    _ => return Err(Errno::EINVAL),
                };
                w64(b, 8, v);
            }
            0x0d => match r64(b, 0) {
                1 | 4 => {}
                2 => self.st.lock().universal = r64(b, 8) != 0,
                3 => {
                    // DRM_CLIENT_CAP_ATOMIC
                    if r64(b, 8) > 1 {
                        return Err(Errno::EINVAL);
                    }
                }
                _ => return Err(Errno::EINVAL),
            },
            0x11 | 0x1e | 0x1f => {} // AUTH_MAGIC, SET_MASTER, DROP_MASTER
            0x2d => {
                // PRIME_HANDLE_TO_FD: export a dumb buffer as a dma-buf fd.
                let handle = r32(b, 0);
                let flags = r32(b, 4); // DRM_CLOEXEC, DRM_RDWR
                if flags & !(0o2000000 | 0o2) != 0 {
                    return Err(Errno::EINVAL);
                }
                let buf = self
                    .st
                    .lock()
                    .buffers
                    .get(&handle)
                    .cloned()
                    .ok_or(Errno::ENOENT)?;
                let inode: Arc<dyn Inode> = Arc::new(DmaBufFile {
                    ino: new_ino(),
                    buf,
                });
                let file = crate::fs::File::new(inode, crate::abi::open::O_RDWR);
                let task = crate::task::current();
                let process = task.user().ok_or(Errno::EPERM)?.process.clone();
                let mut files = process.files.lock();
                let fd = files.alloc(3, file, flags & 0o2000000 != 0)?;
                w32(b, 8, fd as u32);
            }
            0x2e => {
                // PRIME_FD_TO_HANDLE: import a dma-buf fd as a dumb buffer.
                let fd = r32(b, 8) as i32;
                let task = crate::task::current();
                let process = task.user().ok_or(Errno::EPERM)?.process.clone();
                let file = process.files.lock().get(fd)?;
                let dma = file
                    .inode
                    .as_any()
                    .and_then(|a| a.downcast_ref::<DmaBufFile>())
                    .ok_or(Errno::EINVAL)?;
                // The same buffer has the same handle.
                let handle = {
                    let st = self.st.lock();
                    let old = st.buffers.iter();
                    old.filter(|(_, x)| Arc::ptr_eq(x, &dma.buf))
                        .map(|(h, _)| *h)
                        .next()
                };
                let handle = match handle {
                    Some(h) => h,
                    None => self.add_buffer(dma.buf.clone())?,
                };
                w32(b, 0, handle);
            }
            0x3a => {
                // WAIT_VBLANK: answer with the current count and time.
                let ty = r32(b, 0);
                let now = crate::time::monotonic_ns();
                if ty & 0x0400_0000 != 0 {
                    self.queue_event(1, r64(b, 8));
                }
                w32(b, 4, SEQUENCE.load(Ordering::Relaxed) as u32);
                w64(b, 8, now / 1_000_000_000);
                w64(b, 16, now % 1_000_000_000 / 1000);
            }
            0x3b => {
                // CRTC_GET_SEQUENCE
                w32(b, 4, 1);
                w64(b, 8, SEQUENCE.load(Ordering::Relaxed));
                w64(b, 16, crate::time::monotonic_ns());
            }
            0xa0 => {
                // GETRESOURCES
                let fbs: Vec<u32> = self.st.lock().fbs.keys().copied().collect();
                let n = put_ids(mm, r64(b, 0), r32(b, 32), &fbs)?;
                w32(b, 32, n);
                let n = put_ids(mm, r64(b, 8), r32(b, 36), &[CRTC])?;
                w32(b, 36, n);
                let n = put_ids(mm, r64(b, 16), r32(b, 40), &[CONNECTOR])?;
                w32(b, 40, n);
                let n = put_ids(mm, r64(b, 24), r32(b, 44), &[ENCODER])?;
                w32(b, 44, n);
                for (i, v) in [1, s.width, 1, s.height].iter().enumerate() {
                    w32(b, 48 + i * 4, *v);
                }
            }
            0xa1 => {
                // GETCRTC
                if r32(b, 12) != CRTC {
                    return Err(Errno::ENOENT);
                }
                let sc = SCANOUT.lock();
                let fb_id = match &*sc {
                    Some((f, fb)) if *f == self.id => self
                        .st
                        .lock()
                        .fbs
                        .iter()
                        .find(|(_, x)| Arc::ptr_eq(x, fb))
                        .map_or(0, |(id, _)| *id),
                    _ => 0,
                };
                w32(b, 16, fb_id);
                w32(b, 20, 0);
                w32(b, 24, 0);
                w32(b, 28, 0);
                w32(b, 32, sc.is_some() as u32);
                b[36..104].copy_from_slice(&mode_info(s));
            }
            0xa2 => {
                // SETCRTC
                if r32(b, 12) != CRTC {
                    return Err(Errno::ENOENT);
                }
                let fb_id = r32(b, 16);
                if fb_id == 0 || r32(b, 32) == 0 {
                    set_scanout(self.id, None);
                } else {
                    let fb = self.fb(fb_id)?;
                    set_scanout(self.id, Some(fb));
                }
            }
            0xa3 => self.set_cursor(b, false)?, // MODE_CURSOR
            0xbb => self.set_cursor(b, true)?,  // MODE_CURSOR2 (hotspot)
            0xa4 | 0xa5 => {}                   // gamma: size 0
            0xa6 => {
                if r32(b, 0) != ENCODER {
                    return Err(Errno::ENOENT);
                }
                w32(b, 4, 0); // DRM_MODE_ENCODER_NONE
                w32(b, 8, CRTC);
                w32(b, 12, 1);
                w32(b, 16, 0);
            }
            0xa7 => {
                // GETCONNECTOR
                if r32(b, 48) != CONNECTOR {
                    return Err(Errno::ENOENT);
                }
                let n = put_ids(mm, r64(b, 0), r32(b, 40), &[ENCODER])?;
                w32(b, 40, n);
                if r64(b, 8) != 0 && r32(b, 32) >= 1 {
                    mm.copy_to(r64(b, 8), &mode_info(s))?;
                }
                w32(b, 32, 1);
                let n = put_ids(mm, r64(b, 16), r32(b, 36), &[PROP_DPMS])?;
                put_u64s(mm, r64(b, 24), r32(b, 36), &[0])?;
                w32(b, 36, n);
                w32(b, 44, ENCODER);
                w32(b, 52, 15); // DRM_MODE_CONNECTOR_VIRTUAL
                w32(b, 56, 1);
                w32(b, 60, 1); // connected
                w32(b, 64, s.width * 254 / 960);
                w32(b, 68, s.height * 254 / 960);
                w32(b, 72, 1); // subpixel unknown
            }
            0xaa => {
                // GETPROPERTY
                let meta = prop_meta(r32(b, 16))?;
                w32(b, 20, meta.flags);
                b[24..56].fill(0);
                b[24..24 + meta.name.len()].copy_from_slice(meta.name.as_bytes());
                let n = put_u64s(mm, r64(b, 0), r32(b, 56), meta.values)?;
                w32(b, 56, n);
                if !meta.enums.is_empty()
                    && r64(b, 8) != 0
                    && r32(b, 60) as usize >= meta.enums.len()
                {
                    let mut blob = Vec::new();
                    for (v, name) in meta.enums {
                        blob.extend_from_slice(&v.to_le_bytes());
                        let mut nm = [0u8; 32];
                        nm[..name.len()].copy_from_slice(name.as_bytes());
                        blob.extend_from_slice(&nm);
                    }
                    mm.copy_to(r64(b, 8), &blob)?;
                }
                w32(b, 60, meta.enums.len() as u32);
            }
            0xab => {} // legacy SETPROPERTY: ignore
            0xba => {
                // OBJ_SETPROPERTY: legacy single-property setter, kept in
                // sync with the atomic state.
                let value = r64(b, 0);
                let prop = r32(b, 8);
                let obj = r32(b, 12);
                let mut st = self.st.lock();
                match (obj, prop) {
                    (CRTC, PROP_ACTIVE) => {
                        if value > 1 {
                            return Err(Errno::EINVAL);
                        }
                        st.crtc_active = value != 0;
                    }
                    (CRTC, PROP_MODE_ID) => {
                        let id = u32::try_from(value).map_err(|_| Errno::EINVAL)?;
                        if id != 0 && !st.blobs.contains_key(&id) {
                            return Err(Errno::ENOENT);
                        }
                        st.crtc_mode = id;
                    }
                    (CONNECTOR, PROP_CRTC_ID)
                    | (PLANE, PROP_CRTC_ID)
                    | (CURSOR_PLANE, PROP_CRTC_ID) => {
                        if value != 0 && value != CRTC as u64 {
                            return Err(Errno::EINVAL);
                        }
                        match obj {
                            CONNECTOR => st.connector_crtc = value as u32,
                            PLANE => st.plane_crtc = value as u32,
                            _ => st.cursor_crtc = value as u32,
                        }
                    }
                    (PLANE, PROP_FB_ID) | (CURSOR_PLANE, PROP_FB_ID) => {
                        let id = u32::try_from(value).map_err(|_| Errno::EINVAL)?;
                        if id != 0 && !st.fbs.contains_key(&id) {
                            return Err(Errno::ENOENT);
                        }
                        if obj == PLANE {
                            st.plane_fb = id;
                        } else {
                            st.cursor_fb = id;
                        }
                    }
                    (CURSOR_PLANE, PROP_CRTC_X) => {
                        let mut cur = CURSOR.lock();
                        cur.x = value as i32;
                    }
                    (CURSOR_PLANE, PROP_CRTC_Y) => {
                        let mut cur = CURSOR.lock();
                        cur.y = value as i32;
                    }
                    _ if prop == PROP_DPMS && value <= 3 => {}
                    _ => return Err(Errno::EINVAL),
                }
            }
            0xad => {
                // GETFB
                let fb = self.fb(r32(b, 0))?;
                w32(b, 4, fb.width);
                w32(b, 8, fb.height);
                w32(b, 12, fb.pitch);
                w32(b, 16, 32);
                w32(b, 20, 24);
                w32(b, 24, 0);
            }
            0xae => {
                // ADDFB
                if r32(b, 16) != 32 {
                    return Err(Errno::EINVAL);
                }
                let id = self.add_fb(r32(b, 24), r32(b, 4), r32(b, 8), r32(b, 12), 0, XR24)?;
                w32(b, 0, id);
            }
            0xaf | 0xd0 => {
                // RMFB, CLOSEFB
                let id = r32(b, 0);
                let fb = self.st.lock().fbs.remove(&id).ok_or(Errno::ENOENT)?;
                let showing = SCANOUT
                    .lock()
                    .as_ref()
                    .is_some_and(|(f, x)| *f == self.id && Arc::ptr_eq(x, &fb));
                if showing && nr == 0xaf {
                    set_scanout(self.id, None);
                }
            }
            0xb0 => {
                // PAGE_FLIP
                if r32(b, 0) != CRTC {
                    return Err(Errno::ENOENT);
                }
                let fb = self.fb(r32(b, 4))?;
                set_scanout(self.id, Some(fb));
                if r32(b, 8) & 1 != 0 {
                    self.queue_event(2, r64(b, 16));
                }
            }
            0xb1 => {
                // DIRTYFB: the rows that the rectangles (x1, y1, x2, y2,
                // 16 bits each) cover, or everything without them.
                let fb = self.fb(r32(b, 0))?;
                let (flags, n) = (r32(b, 4), r32(b, 12));
                if n > 256 {
                    return Err(Errno::EINVAL);
                }
                let mut rows = (0, fb.height);
                // DRM_MODE_FB_DIRTY_ANNOTATE_COPY's come in pairs, source
                // and destination: all of it then.
                if n > 0 && r64(b, 16) != 0 && flags == 0 {
                    let mut clips = vec![0u8; n as usize * 8];
                    mm.copy_from(r64(b, 16), &mut clips)?;
                    let at = |c: &[u8], i| u16::from_le_bytes([c[i], c[i + 1]]) as u32;
                    rows = clips
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .fold((u32::MAX, 0), |r, c| (r.0.min(at(c, 2)), r.1.max(at(c, 6))));
                }
                if let Some((_, x)) = &*SCANOUT.lock()
                    && Arc::ptr_eq(x, &fb)
                {
                    show_rows(&fb, rows.0, rows.1);
                }
            }
            0xb2 => {
                // CREATE_DUMB
                let (h, w, bpp) = (r32(b, 0), r32(b, 4), r32(b, 8));
                if w == 0 || h == 0 || w > 16384 || h > 16384 || bpp == 0 || bpp > 32 {
                    return Err(Errno::EINVAL);
                }
                let pitch = (w * bpp.div_ceil(8)).next_multiple_of(64);
                let size = (pitch as u64 * h as u64).next_multiple_of(PAGE_SIZE);
                let handle = self.add_buffer(Arc::new(Buffer::new(w, h, pitch, size)?))?;
                w32(b, 16, handle);
                w32(b, 20, pitch);
                w64(b, 24, size);
            }
            0xb3 => {
                // MAP_DUMB: the mmap offset names the buffer.
                let h = r32(b, 0);
                if !self.st.lock().buffers.contains_key(&h) {
                    return Err(Errno::ENOENT);
                }
                w64(b, 8, (h as u64) << 32);
            }
            0xb4 => {
                self.close(r32(b, 0)).ok_or(Errno::ENOENT)?;
            }
            0xb5 => {
                // GETPLANERESOURCES
                let planes: &[u32] = if self.st.lock().universal {
                    &[PLANE, CURSOR_PLANE]
                } else {
                    &[]
                };
                let n = put_ids(mm, r64(b, 0), r32(b, 8), planes)?;
                w32(b, 8, n);
            }
            0xb6 => {
                // GETPLANE
                let plane = r32(b, 0);
                if plane != PLANE && plane != CURSOR_PLANE {
                    return Err(Errno::ENOENT);
                }
                let showing = SCANOUT.lock().as_ref().is_some_and(|(f, _)| *f == self.id);
                let cur_showing = CURSOR.lock().file == self.id && CURSOR.lock().image.is_some();
                w32(b, 4, if showing { CRTC } else { 0 });
                w32(
                    b,
                    8,
                    if plane == CURSOR_PLANE && cur_showing {
                        1
                    } else {
                        0
                    },
                );
                w32(b, 12, 1);
                w32(b, 16, 0);
                let formats: &[u32] = if plane == PLANE {
                    &[XR24, AR24]
                } else {
                    &[AR24]
                };
                let n = put_ids(mm, r64(b, 24), r32(b, 20), formats)?;
                w32(b, 20, n);
            }
            0xb7 => {
                // SETPLANE on the primary plane: show that framebuffer.
                if r32(b, 0) != PLANE {
                    return Err(Errno::EINVAL);
                }
                match r32(b, 8) {
                    0 => set_scanout(self.id, None),
                    id => {
                        let fb = self.fb(id)?;
                        set_scanout(self.id, Some(fb));
                    }
                }
            }
            0xb8 => {
                // ADDFB2
                let format = r32(b, 12);
                if !matches!(format, XR24 | AR24) || r32(b, 16) & 2 != 0 && r64(b, 72) != 0 {
                    return Err(Errno::EINVAL);
                }
                let id = self.add_fb(
                    r32(b, 20),
                    r32(b, 4),
                    r32(b, 8),
                    r32(b, 36),
                    r32(b, 52),
                    format,
                )?;
                w32(b, 0, id);
            }
            0xb9 => {
                // OBJ_GETPROPERTIES
                let (obj_id, obj_type) = (r32(b, 20), r32(b, 24));
                let (ids, vals) = object_props(&self.st.lock(), obj_type, obj_id)?;
                let n = put_ids(mm, r64(b, 0), r32(b, 16), &ids)?;
                put_u64s(mm, r64(b, 8), r32(b, 16), &vals)?;
                w32(b, 16, n);
            }
            0xac => {
                // GETPROPBLOB
                let st = self.st.lock();
                let blob = st.blobs.get(&r32(b, 0)).ok_or(Errno::ENOENT)?;
                let cap = r32(b, 4) as usize;
                w32(b, 4, blob.len() as u32);
                if r64(b, 8) != 0 && cap >= blob.len() {
                    mm.copy_to(r64(b, 8), blob)?;
                }
            }
            0xbc => self.atomic(b, mm)?,
            0xbd => {
                // CREATEPROPBLOB
                let len = r32(b, 8) as usize;
                if len > 65536 {
                    return Err(Errno::EINVAL);
                }
                let mut data = vec![0u8; len];
                mm.copy_from(r64(b, 0), &mut data)?;
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                self.st.lock().blobs.insert(id, data);
                w32(b, 12, id);
            }
            0xbe => {
                // DESTROYPROPBLOB
                let id = r32(b, 0);
                self.st.lock().blobs.remove(&id).ok_or(Errno::ENOENT)?;
            }
            0xce => {
                // GETFB2
                let fb = self.fb(r32(b, 0))?;
                w32(b, 4, fb.width);
                w32(b, 8, fb.height);
                w32(b, 12, fb.format);
                w32(b, 36, fb.pitch);
            }
            _ => return Err(Errno::EINVAL),
        }
        Ok(())
    }

    fn buffer_frames(&self, off: u64, pages: u64) -> KResult<Vec<u64>> {
        let st = self.st.lock();
        let buf = st.buffers.get(&((off >> 32) as u32)).ok_or(Errno::EINVAL)?;
        let first = ((off & 0xffff_ffff) / PAGE_SIZE) as usize;
        let end = first + pages as usize;
        if end > buf.frames.len() {
            return Err(Errno::EINVAL);
        }
        Ok(buf.frames[first..end].to_vec())
    }
}

impl Inode for DrmFile {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(226, self.minor)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn read_stream(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        loop {
            {
                let mut q = self.events.lock();
                let mut n = 0;
                while n + 32 <= buf.len() {
                    let Some(e) = q.pop_front() else { break };
                    buf[n..n + 32].copy_from_slice(&e);
                    n += 32;
                }
                if n > 0 {
                    return Ok(n);
                }
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            self.wait
                .wait_interruptible(|| !self.events.lock().is_empty())?;
        }
    }
    fn poll(&self) -> u16 {
        poll::POLLOUT
            | if self.events.lock().is_empty() {
                0
            } else {
                poll::POLLIN
            }
    }
    fn poll_generation(&self) -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        if (req >> 8) & 0xff != b'd' as u32 {
            return Err(Errno::ENOTTY);
        }
        let size = ((req >> 16) & 0x3fff) as usize;
        let mut b = vec![0u8; size.max(128)];
        if size > 0 {
            mm.copy_from(arg, &mut b[..size])?;
        }
        self.handle(req & 0xff, &mut b, mm)?;
        if size > 0 && req >> 30 & 2 != 0 {
            mm.copy_to(arg, &b[..size])?;
        }
        Ok(0)
    }
    fn mmap_frames(&self, off: u64, pages: u64) -> Option<KResult<Vec<u64>>> {
        Some(self.buffer_frames(off, pages))
    }
}
