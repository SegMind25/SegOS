//! The compositor's state: Wayland clients and their objects, surfaces,
//! and the windows the shell shows. Requests are handled in `proto.rs`;
//! drawing and input in `shell.rs`.

use crate::font::Font;
use crate::gfx::Rect;
use crate::input::Mods;
use crate::sys::{self, Map};
use crate::wire::Event;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::process::Child;
use std::rc::Rc;
use std::time::Instant;

pub type Cid = u32;

/// Object ids from here on are the desktop's to give; those below, the
/// clients'.
pub const SERVER_IDS: u32 = 0xff00_0000;

/// A surface: the client and its object id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SKey {
    pub c: Cid,
    pub s: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Display,
    Registry,
    Compositor,
    Surface,
    Region,
    Shm,
    Pool,
    Buffer,
    Output,
    Seat,
    Pointer,
    Keyboard,
    Touch,
    DataManager,
    DataDevice,
    DataSource,
    /// What the clipboard holds: a client's data source.
    DataOffer(Cid, u32),
    Dmabuf,
    DmabufParams,
    DmabufFeedback,
    WmBase,
    Positioner,
    /// xdg_surface of this wl_surface.
    XdgSurface(u32),
    Toplevel(u32),
    Popup(u32),
    Subcompositor,
    Subsurface(u32),
    DecoManager,
    /// A toplevel decoration object, for this wl_surface.
    Deco(u32),
    RelativeManager,
    RelativePointer,
    Constraints,
    /// Keeps the pointer where it is, or in its window.
    Constraint,
    ShapeManager,
    ShapeDevice,
    /// The clipboard for programs without the keyboard (ext-data-control):
    /// clipboard managers, and command line ones.
    ControlManager,
    ControlDevice,
    ControlSource,
    ControlOffer(Cid, u32),
    /// Pictures shown at another size, or in part (wp_viewporter).
    Viewporter,
    Viewport(u32),
    /// Where the screen is among the others (xdg-output).
    Outputs,
    OutputPlace,
    /// Programs that bring another's window to the front, with a token.
    Activation,
    Token,
    /// For programs that share or record the screen: the list of windows
    /// (capture.rs), one of them, what a picture is of, and the pictures.
    Windows,
    WindowsStopped,
    WindowHandle(SKey),
    OutputSources,
    WindowSources,
    Source(Option<SKey>),
    Captures,
    PointerCapture,
    Capture,
    /// Of this session.
    Frame(u32),
}

#[derive(Clone, Copy)]
pub struct Obj {
    pub kind: Kind,
    pub ver: u32,
}

pub struct Pool {
    pub map: Option<Map>,
    pub fd: RawFd,
    /// A dma-buf the GPU draws into: its format and modifier.
    pub gpu: Option<(u32, u64)>,
    /// Where the card copies it to.
    pub slot: Option<crate::copier::Slot>,
    /// It as the screen can show it; Some(None) if it cannot.
    pub fb: Option<Option<Rc<crate::drm::Fb>>>,
    /// It as the card's process knows it, to be drawn larger.
    pub known: Option<crate::copier::Known>,
}

/// Pixel formats of dma-bufs: the DRM code, the modifier and the wl_shm
/// format they are read as. The modifiers are "linear" and "not told".
/// (`X_TILED` comes with them on Intel's cards.)
pub const FORMATS: [(u32, u64, u32); 4] = [
    (0x3432_5241, 0, 0),
    (0x3432_5241, 0x00ff_ffff_ffff_ffff, 0),
    (0x3432_5258, 0, 1),
    (0x3432_5258, 0x00ff_ffff_ffff_ffff, 1),
];

/// Intel's: tiles of 512 bytes by 8 rows. All its cards draw into that
/// faster than into rows, and can show it.
pub const X_TILED: u64 = 1 << 56 | 1;

/// The GPU programs draw with, when it does 3D.
pub struct Gpu {
    /// The render node's device number.
    pub dev: u64,
    /// The formats and modifiers, as a file for the clients, and how many.
    pub table: RawFd,
    pub formats: u32,
    pub node: std::path::PathBuf,
}

impl Gpu {
    fn find() -> Option<Gpu> {
        use std::os::unix::fs::MetadataExt;
        // (SEGDESK_CARD: also one that only the card itself can copy from.)
        let any = std::env::var_os("SEGDESK_CARD").is_some();
        let node = crate::drm::render_node().filter(|n| any || crate::drm::readable(n))?;
        let dev = std::fs::metadata(&node).ok()?.rdev();
        let mut t = Vec::new();
        let mut all: Vec<_> = FORMATS.iter().map(|f| (f.0, f.1)).collect();
        if crate::drm::intel(&node) {
            all.extend([(FORMATS[0].0, X_TILED), (FORMATS[2].0, X_TILED)]);
        }
        for &(format, modifier) in &all {
            t.extend_from_slice(&(format as u64).to_ne_bytes());
            t.extend_from_slice(&modifier.to_ne_bytes());
        }
        let table = sys::memfd_with(&t).ok()?;
        Some(Gpu {
            dev,
            table,
            formats: all.len() as u32,
            node,
        })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.map = None;
        sys::close_fd(self.fd);
    }
}

#[derive(Clone)]
pub struct Buffer {
    pub pool: Rc<RefCell<Pool>>,
    pub offset: usize,
    pub w: i32,
    pub h: i32,
    pub stride: usize,
    pub format: u32,
}

#[derive(Default, Clone, Copy)]
pub struct Positioner {
    pub w: i32,
    pub h: i32,
    pub anchor_rect: (i32, i32, i32, i32),
    pub anchor: u32,
    pub gravity: u32,
    pub offset: (i32, i32),
    /// What may be done if it does not fit: 1 and 2 slide it, 4 and 8 put
    /// it on the other side (sideways, up and down).
    pub adjust: u32,
}

impl Positioner {
    /// Where it is to be, or that on the other side: the anchor point on
    /// the anchor rectangle, then the popup placed from it by gravity (1
    /// top, 2 bottom, 3 left, 4 right, then the corners top-left,
    /// bottom-left, top-right, bottom-right).
    pub fn wish(&self, flip_x: bool, flip_y: bool) -> (i32, i32) {
        // -1, 0 or 1 for each direction.
        let way = |v: u32| {
            let x = matches!(v, 4 | 7 | 8) as i32 - matches!(v, 3 | 5 | 6) as i32;
            let y = matches!(v, 2 | 6 | 8) as i32 - matches!(v, 1 | 5 | 7) as i32;
            (if flip_x { -x } else { x }, if flip_y { -y } else { y })
        };
        let (x, y, w, h) = self.anchor_rect;
        let ((ax, ay), (gx, gy)) = (way(self.anchor), way(self.gravity));
        let (ox, oy) = self.offset;
        (
            x + w * (ax + 1) / 2 + self.w * (gx - 1) / 2 + if flip_x { -ox } else { ox },
            y + h * (ay + 1) / 2 + self.h * (gy - 1) / 2 + if flip_y { -oy } else { oy },
        )
    }

    /// The same, but on a screen of `room`, where its parent is at `from`.
    pub fn place(&self, from: (i32, i32), room: (i32, i32)) -> (i32, i32) {
        let fits = |at: i32, from: i32, len: i32, room: i32| {
            let at = at + from;
            at >= 0 && at + len <= room
        };
        let own = self.wish(false, false);
        let other = self.wish(true, true);
        let one = |own, other, from, len, room, flip: bool| {
            if fits(own, from, len, room) {
                return own;
            }
            if flip && fits(other, from, len, room) {
                return other;
            }
            // (Also if it did not ask for it: it is no use out there.)
            (own + from).clamp(0, (room - len).max(0)) - from
        };
        (
            one(own.0, other.0, from.0, self.w, room.0, self.adjust & 4 != 0),
            one(own.1, other.1, from.1, self.h, room.1, self.adjust & 8 != 0),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Role {
    #[default]
    None,
    Toplevel,
    Popup,
    Sub,
}

/// A wl_region: what was added (true) and taken away, in that order.
pub type Region = Vec<(Rect, bool)>;

#[derive(Default)]
pub struct Surface {
    /// Pending state, applied on commit.
    pub attach: Option<Option<u32>>,
    pub frames_pending: Vec<u32>,
    /// What is shown: a copy of the last committed buffer.
    pub pix: Vec<u32>,
    pub w: i32,
    pub h: i32,
    /// The part of it that is shown and its size, and the next ones.
    pub view: View,
    pub view_next: View,
    /// If those are not the picture's own: what the program drew.
    pub raw: (Vec<u32>, i32, i32),
    pub opaque: bool,
    /// Where it wants the pointer (everywhere if None), and what that is
    /// after the next commit.
    pub input: Option<Region>,
    pub input_next: Option<Option<Region>>,
    pub mapped: bool,
    /// Frame callbacks to answer after the next frame.
    pub frames: Vec<u32>,
    pub role: Role,
    pub xdg: u32,
    pub toplevel: u32,
    /// The largest and smallest size the client wants.
    pub limits: [(i32, i32); 2],
    pub popup: u32,
    /// Its program draws the frame itself: it says where its window is
    /// within its surface. (One that is maximized has no shadow around it,
    /// but its frame it has.)
    pub own_frame: bool,
    /// Window geometry (xdg_surface.set_window_geometry), surface-local.
    pub geometry: Option<Rect>,
    pub configured: bool,
    /// The size it was last sent.
    pub sent: (i32, i32),
    /// Its size when it was sent that, if it differed.
    pub before_sent: Option<(i32, i32)>,
    /// It has the whole screen, without the panel.
    pub full: bool,
    /// It asked to be maximized before it was on the screen.
    pub start_max: bool,
    pub acked: bool,
    /// For a subsurface: the parent surface and its position on it.
    pub parent: Option<u32>,
    pub sub_pos: (i32, i32),
    pub children: Vec<u32>,
    pub title: String,
    pub app_id: String,
    /// The client chose its decorations (xdg-decoration): Some(true)
    /// for ours, Some(false) for its own.
    pub ssd: Option<bool>,
}

/// What a wp_viewport says: a part of the picture (x, y, width, height, in
/// 256ths), and the size to show it at.
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct View {
    pub part: Option<[i32; 4]>,
    pub size: Option<(i32, i32)>,
}

impl View {
    /// Whether it shows all of a `w` by `h` picture as it is.
    pub fn whole(&self, w: i32, h: i32) -> bool {
        self.part.is_none_or(|p| p == [0, 0, w * 256, h * 256])
            && self.size.is_none_or(|s| s == (w, h))
    }

    /// Shows a `w` by `h` picture so; None if it is to stay as it is.
    pub fn apply(&self, pix: &[u32], w: i32, h: i32) -> Option<(Vec<u32>, i32, i32)> {
        let all = [0, 0, w * 256, h * 256];
        let [x, y, pw, ph] = self.part.unwrap_or(all);
        let (tw, th) = self.size.unwrap_or(((pw + 255) / 256, (ph + 255) / 256));
        if ([x, y, pw, ph], tw, th) == (all, w, h) || w <= 0 || h <= 0 || pw <= 0 || ph <= 0 {
            return None;
        }
        // (Not larger than any screen.)
        let (tw, th) = (tw.clamp(1, 16384), th.clamp(1, 16384));
        // For each row or column: the two it is between, and how far.
        let steps = |from: i32, len: i32, to: i32, most: i32| -> Vec<(usize, usize, u32)> {
            (0..to as i64)
                .map(|i| {
                    let at = from as i64 + (2 * i + 1) * len as i64 / (2 * to as i64) - 128;
                    // (Not between the part and what is beside it.)
                    let (first, last) = (from as i64, from as i64 + (len as i64 - 256).max(0));
                    let at = at.clamp(first, last).clamp(0, (most as i64 - 1) * 256);
                    let a = (at / 256) as usize;
                    (a, (a + 1).min(most as usize - 1), (at % 256) as u32)
                })
                .collect()
        };
        let mix = |a: u32, b: u32, n: u32| {
            let two = |p: u32| p & 0xff_00ff;
            let low = (two(a) * (256 - n) + two(b) * n) >> 8 & 0xff_00ff;
            let high = (two(a >> 8) * (256 - n) + two(b >> 8) * n) & 0xff00_ff00;
            low | high
        };
        let (cols, w) = (steps(x, pw, tw, w), w as usize);
        let mut out = Vec::with_capacity((tw * th) as usize);
        // The two rows, already as wide as they are to be: in a picture
        // that is made larger most are needed again for the next row.
        let mut wide = [(usize::MAX, Vec::new()), (usize::MAX, Vec::new())];
        for (r0, r1, n) in steps(y, ph, th, h) {
            if wide[1].0 == r0 {
                wide.swap(0, 1);
            }
            for (have, r) in wide.iter_mut().zip([r0, r1]) {
                if have.0 != r {
                    let row = &pix[r * w..][..w];
                    have.0 = r;
                    have.1.clear();
                    let all = cols.iter().map(|&(a, b, m)| mix(row[a], row[b], m));
                    have.1.extend(all);
                }
            }
            let (a, b) = (&wide[0].1, &wide[1].1);
            if n == 0 {
                out.extend_from_slice(a);
            } else {
                out.extend(a.iter().zip(b).map(|(&a, &b)| mix(a, b, n)));
            }
        }
        Some((out, tw, th))
    }
}

impl Surface {
    /// The window geometry, or the whole surface.
    pub fn geo(&self) -> Rect {
        self.geometry.unwrap_or(Rect::new(0, 0, self.w, self.h))
    }
    /// Makes what is shown of the picture its program drew, if that is not
    /// all of it as it is.
    pub fn show_view(&mut self) -> bool {
        let Some((pix, w, h)) = self.view.apply(&self.pix, self.w, self.h) else {
            return false;
        };
        self.raw = (std::mem::replace(&mut self.pix, pix), self.w, self.h);
        (self.w, self.h) = (w, h);
        true
    }
    /// Its size, or the one it was sent and has not drawn itself in yet.
    pub fn size_to_be(&self) -> (i32, i32) {
        let g = self.geo();
        if self.before_sent == Some((g.w, g.h)) {
            self.sent
        } else {
            (g.w, g.h)
        }
    }
}

pub struct Client {
    pub id: Cid,
    pub stream: UnixStream,
    pub inbuf: Vec<u8>,
    /// What it asked for and was not done yet.
    pub queue: VecDeque<(u32, u16, Vec<u8>)>,
    /// The dma-buf that must be finished before the queue goes on.
    pub drawing: Option<RawFd>,
    pub infds: VecDeque<RawFd>,
    pub out: Vec<u8>,
    pub outfds: Vec<RawFd>,
    /// Those of `outfds` to close once they are sent.
    pub closefds: Vec<RawFd>,
    pub next_server_id: u32,
    pub data_devices: Vec<u32>,
    /// Clipboard sources and the types they offer.
    pub sources: HashMap<u32, Vec<String>>,
    /// What may be done with those that are dragged.
    pub source_actions: HashMap<u32, u32>,
    /// Planes given to dma-buf params: fd, offset, stride.
    pub planes: HashMap<u32, Vec<(RawFd, u32, u32, u64)>>,
    pub objs: HashMap<u32, Obj>,
    pub surfaces: HashMap<u32, Surface>,
    pub pools: HashMap<u32, Rc<RefCell<Pool>>>,
    pub buffers: HashMap<u32, Buffer>,
    pub positioners: HashMap<u32, Positioner>,
    pub regions: HashMap<u32, Region>,
    pub pointers: Vec<u32>,
    pub relatives: Vec<u32>,
    pub keyboards: Vec<u32>,
}

impl Client {
    /// If a request shows a picture that the graphics card still draws:
    /// its dma-buf, which can be read from (says poll) once it is done.
    pub fn unfinished(&self, obj: u32, op: u16) -> Option<RawFd> {
        const COMMIT: u16 = 6;
        if op != COMMIT || !matches!(self.objs.get(&obj)?.kind, Kind::Surface) {
            return None;
        }
        let buffer = self.buffers.get(&self.surfaces.get(&obj)?.attach??)?;
        let pool = buffer.pool.borrow();
        pool.gpu?;
        let mut p = [sys::PollFd {
            fd: pool.fd,
            events: sys::POLLIN,
            revents: 0,
        }];
        // (Nothing to read, and no error either.)
        matches!(sys::wait(&mut p, 0), Ok(0)).then_some(pool.fd)
    }

    /// The events "send" and "cancelled" of one of its data sources.
    pub fn source_ops(&self, source: u32) -> (u16, u16) {
        match self.objs.get(&source).map(|o| o.kind) {
            Some(Kind::ControlSource) => (0, 1),
            _ => (1, 2),
        }
    }

    pub fn new(id: Cid, stream: UnixStream) -> Client {
        let mut objs = HashMap::new();
        objs.insert(
            1,
            Obj {
                kind: Kind::Display,
                ver: 1,
            },
        );
        Client {
            id,
            stream,
            inbuf: Vec::new(),
            queue: VecDeque::new(),
            drawing: None,
            infds: VecDeque::new(),
            out: Vec::new(),
            outfds: Vec::new(),
            closefds: Vec::new(),
            next_server_id: SERVER_IDS,
            data_devices: Vec::new(),
            sources: HashMap::new(),
            source_actions: HashMap::new(),
            planes: HashMap::new(),
            objs,
            surfaces: HashMap::new(),
            pools: HashMap::new(),
            buffers: HashMap::new(),
            positioners: HashMap::new(),
            regions: HashMap::new(),
            pointers: Vec::new(),
            relatives: Vec::new(),
            keyboards: Vec::new(),
        }
    }

    pub fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    pub fn send(&mut self, ev: Event) {
        self.out.extend_from_slice(&ev.finish());
    }

    pub fn ver(&self, id: u32) -> u32 {
        self.objs.get(&id).map_or(0, |o| o.ver)
    }

    /// Writes what is queued; false if the client is gone.
    pub fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            match sys::send_with_fds(self.fd(), &self.out, &self.outfds) {
                Ok(n) => {
                    self.out.drain(..n);
                    self.outfds.clear();
                    for fd in self.closefds.drain(..) {
                        sys::close_fd(fd);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                Err(_) => return false,
            }
        }
        true
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let planes = self.planes.drain().flat_map(|(_, p)| p).map(|p| p.0);
        for fd in planes
            .chain(self.infds.drain(..))
            .chain(self.closefds.drain(..))
        {
            sys::close_fd(fd);
        }
    }
}

/// A toplevel window on the desktop.
pub struct Win {
    pub key: SKey,
    /// Where its window geometry's top-left corner is on the screen.
    pub x: i32,
    pub y: i32,
    pub minimized: bool,
    /// When it was opened: the order of the task bar's buttons.
    pub opened: u32,
    /// The part of the screen it fills: with `saved`, or neither.
    pub snap: Option<Snap>,
    /// Its place before it filled one.
    pub saved: Option<(i32, i32, i32, i32)>,
    /// The same, before it had the whole screen.
    pub before: Option<(i32, i32, i32, i32)>,
    /// The right and bottom edges that stay where they are while the
    /// window is resized by its left or top one.
    pub anchor: (Option<i32>, Option<i32>),
}

/// Parts of the screen a window can fill.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Snap {
    /// It is maximized.
    Full,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Snap {
    pub fn right(self) -> bool {
        matches!(self, Snap::Right | Snap::TopRight | Snap::BottomRight)
    }
    /// The part of a screen this wide and high (the panel is not in it).
    pub fn rect(self, w: i32, h: i32) -> Rect {
        let (x, y) = (w / 2, h / 2);
        match self {
            Snap::Full => Rect::new(0, 0, w, h),
            Snap::Left => Rect::new(0, 0, x, h),
            Snap::Right => Rect::new(x, 0, w - x, h),
            Snap::TopLeft => Rect::new(0, 0, x, y),
            Snap::TopRight => Rect::new(x, 0, w - x, y),
            Snap::BottomLeft => Rect::new(0, y, x, h - y),
            Snap::BottomRight => Rect::new(x, y, w - x, h - y),
        }
    }
    /// Where a window goes that is let go with the pointer at (`x`, `y`):
    /// the sides are halves, their ends quarters, the top is all of it.
    pub fn at(x: i32, y: i32, w: i32, h: i32) -> Option<Snap> {
        const NEAR: i32 = 3;
        let (left, right) = (x < NEAR, x >= w - NEAR);
        let (high, low) = (y < h / 4, y >= h - h / 4);
        Some(match () {
            _ if y < NEAR && x < w / 8 || left && high => Snap::TopLeft,
            _ if y < NEAR && x >= w - w / 8 || right && high => Snap::TopRight,
            _ if left && low => Snap::BottomLeft,
            _ if right && low => Snap::BottomRight,
            _ if left => Snap::Left,
            _ if right => Snap::Right,
            _ if y < NEAR => Snap::Full,
            _ => return None,
        })
    }
    /// Where Super and an arrow (its key code) take a window from here;
    /// None: back to its own place.
    pub fn go(from: Option<Snap>, code: u16) -> Option<Snap> {
        use crate::input::key::{DOWN, LEFT, UP};
        Some(match (from, code) {
            (Some(Snap::Left), UP) => Snap::TopLeft,
            (Some(Snap::Left), DOWN) => Snap::BottomLeft,
            (Some(Snap::Right), UP) => Snap::TopRight,
            (Some(Snap::Right), DOWN) => Snap::BottomRight,
            (Some(Snap::TopLeft), DOWN) => Snap::Left,
            (Some(Snap::TopRight), DOWN) => Snap::Right,
            (Some(Snap::BottomLeft), UP) => Snap::Left,
            (Some(Snap::BottomRight), UP) => Snap::Right,
            (_, UP) => Snap::Full,
            (_, DOWN) => return None,
            (_, LEFT) => Snap::Left,
            _ => Snap::Right,
        })
    }
}

/// What the pointer looks like.
#[derive(Clone, Copy, PartialEq)]
pub enum Pointer {
    /// One of ours, by its number in the cursor-shape protocol.
    Shape(u32),
    Hidden,
    /// A surface, and the point on it that points.
    Surface(SKey, i32, i32),
}

/// A program's wish that the pointer stays where it is, or inside its
/// window: games look around with the mouse.
pub struct Constraint {
    pub c: Cid,
    pub id: u32,
    pub s: u32,
    pub confine: bool,
    pub on: bool,
    /// Where the program would have the pointer when it is free again.
    pub hint: Option<(f64, f64)>,
}

/// A popup (menu, tooltip): placed relative to its parent's geometry.
pub struct Pop {
    pub key: SKey,
    pub parent: SKey,
    pub x: i32,
    pub y: i32,
}

pub struct App {
    pub name: String,
    pub cmd: String,
    pub comment: String,
    /// More to find it by.
    pub words: String,
    /// Its icon, by name or file.
    pub icon: String,
    /// What its windows call themselves, if they say it.
    pub class: String,
    /// Its `.desktop` file, without the ending.
    pub id: String,
}

#[derive(Clone, Copy)]
pub struct Drag {
    pub key: SKey,
    pub dx: i32,
    pub dy: i32,
    /// The pointer went somewhere since: a click alone moves nothing.
    pub moved: bool,
    /// Where the window goes when it is let go here.
    pub to: Option<Snap>,
    /// Resizing by these edges (xdg_toplevel's: 1 top, 2 bottom, 4 left,
    /// 8 right), or 0 when the window is moved.
    pub edges: u32,
    /// Its size when the resize began, and the one last asked for.
    pub from: (i32, i32),
    pub asked: (i32, i32),
}

pub struct Desk {
    pub w: i32,
    pub h: i32,
    pub clients: HashMap<Cid, Client>,
    pub next_cid: Cid,
    pub wins: Vec<Win>,
    pub pops: Vec<Pop>,
    /// The window with the keyboard.
    pub focus: Option<SKey>,
    /// The surface under the pointer that has been told so.
    pub ptr_focus: Option<SKey>,
    pub px: f64,
    pub py: f64,
    pub drag: Option<Drag>,
    /// The client and data source the clipboard holds.
    pub selection: Option<(Cid, u32)>,
    /// What was copied last, kept by the desktop.
    pub held: crate::held::Shared,
    /// What is dragged with the pointer.
    pub carried: Option<crate::held::Carried>,
    /// What was dropped and is still being taken: by whom, their offer;
    /// whose, their source.
    pub dropped: Option<(Cid, u32, Cid, u32)>,
    pub gpu: Option<Gpu>,
    /// Gets the pictures out of its memory.
    pub copier: crate::copier::Copier,
    pub direct: crate::direct::Direct,
    pub serial: u32,
    pub mods: Mods,
    pub keys_down: Vec<u32>,
    /// The logo key went down, and nothing since.
    pub logo_alone: bool,
    pub menu: Option<usize>,
    pub menu_open: bool,
    /// What was typed in the launcher, to find a program.
    pub menu_find: String,
    pub apps: Vec<App>,
    pub apps_stamp: Option<std::time::SystemTime>,
    pub font: Option<Font>,
    pub bold: Option<Font>,
    pub wallpaper: Vec<u32>,
    pub theme: &'static crate::theme::Theme,
    /// When the saved theme was last read, to see it change.
    pub theme_stamp: crate::theme::Stamp,
    /// The buttons that were pressed on `ptr_focus` and are still down.
    pub pressed: u32,
    pub pointer: Pointer,
    pub constraints: Vec<Constraint>,
    /// The sockets X11 programs connect to, and the server for them.
    pub x11: Option<crate::x::Door>,
    /// The pointer's image must be set again.
    pub cursor_changed: bool,
    pub frame: Vec<u32>,
    /// Everything is to be drawn again.
    pub dirty: bool,
    /// Else what is, on the screen; empty to answer frame callbacks only.
    pub damage: Option<Rect>,
    pub start: Instant,
    pub keymap: Option<(RawFd, u32)>,
    /// The chosen keyboard layouts, and when they were.
    pub layouts: Vec<usize>,
    pub layouts_stamp: Option<std::time::SystemTime>,
    pub children: Vec<Child>,
    /// The programs' session bus (D-Bus) and its address.
    bus: Option<(Child, String)>,
    pub socket: String,
    pub runtime_dir: String,
    /// Whose desktop it is, for the launcher.
    pub user: String,
    pub quit: bool,
    /// Suspend the machine once what is to be seen afterwards is drawn.
    pub sleep: bool,
    /// The login screen, or a locked session's: over everything, and the
    /// only thing keys and the mouse reach.
    pub lock: Option<crate::lock::Lock>,
    /// What the pointer is over in the shell (for hover highlights).
    pub hover: Hover,
    pub battery: crate::battery::Battery,
    /// There is a newer SegOS (`news.rs`).
    pub news: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The volume, the network and the like.
    pub knobs: crate::knobs::Knobs,
    /// Tokens that bring a window to the front, the newest last.
    pub tokens: Vec<String>,
    pub notes: crate::notes::Notes,
    /// Programs' icons, once there is somebody to look for them.
    pub pictures: Option<crate::pictures::Pictures>,
    /// The pinned programs, by their ids.
    pub pins: Vec<String>,
    /// How far the launcher is scrolled, in rows.
    pub menu_top: usize,
    /// The menu of a right click.
    pub choices: Option<crate::quick::Choices>,
    /// The quick panel is open; and which slider is held.
    pub quick: bool,
    pub sliding: Option<crate::quick::Act>,
    /// Who is shown the screen or a window, and how many times the screen
    /// was drawn.
    pub captures: Vec<crate::capture::Capture>,
    pub drawn: u64,
    /// The program that was just started, until its window is there: since
    /// when, its icon and its name.
    pub starting: Option<(Instant, String, String)>,
    /// The volume or the light, shown large for a moment after a key.
    pub level: Option<(Instant, crate::quick::Act)>,
    /// The clipboard's last texts are shown.
    pub texts: bool,
    /// A part of the screen is being chosen for a picture: from where.
    pub cutting: Option<Option<(i32, i32)>>,
    /// Threads write to it when there is something new.
    pub wake: (UnixStream, UnixStream),
    pub last_click: Option<(Instant, SKey)>,
    pub log: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hover {
    Nothing,
    Launcher,
    Task(usize),
    MenuItem(usize),
    /// The theme button, then the ways out (`shell::LEAVE`).
    MenuFoot(usize),
    Close(SKey),
    Maximize(SKey),
    Minimize(SKey),
    /// The volume, the network and the clock: they open the quick panel.
    Clock,
    Pin(usize),
    /// Something of the quick panel or of a right click's menu.
    Quick(crate::quick::Act),
    Choice(usize),
    /// "There is a newer SegOS."
    Update,
}

/// How far outside a window its edges can be dragged.
pub const GRIP: i32 = 6;

impl Desk {
    pub fn new(w: i32, h: i32) -> Desk {
        let theme = crate::theme::saved();
        let (font, bold) = fonts(theme);
        let gpu = Gpu::find();
        let copier = crate::copier::Copier::new(gpu.as_ref().map(|g| g.node.clone()));
        let mut d = Desk {
            w,
            h,
            clients: HashMap::new(),
            next_cid: 1,
            wins: Vec::new(),
            pops: Vec::new(),
            focus: None,
            ptr_focus: None,
            px: w as f64 / 2.0,
            py: h as f64 / 2.0,
            drag: None,
            selection: None,
            held: Default::default(),
            carried: None,
            dropped: None,
            gpu,
            copier,
            direct: Default::default(),
            serial: 1,
            mods: Mods::default(),
            keys_down: Vec::new(),
            logo_alone: false,
            menu: None,
            menu_open: false,
            menu_find: String::new(),
            apps: crate::apps::load(),
            apps_stamp: crate::apps::stamp(),
            font,
            bold,
            wallpaper: crate::theme::wallpaper(theme, w, h),
            theme,
            theme_stamp: crate::theme::stamp(),
            cursor_changed: false,
            pressed: 0,
            pointer: Pointer::Shape(1),
            constraints: Vec::new(),
            x11: None,
            frame: vec![0; (w * h) as usize],
            dirty: true,
            damage: None,
            start: Instant::now(),
            keymap: None,
            layouts: crate::layout::chosen(),
            layouts_stamp: crate::layout::stamp(),
            children: Vec::new(),
            bus: None,
            socket: String::new(),
            runtime_dir: String::new(),
            user: segauth::by_uid("", segauth::caller())
                .map_or("root".into(), |u| crate::lock::shown(&u).into()),
            quit: false,
            sleep: false,
            lock: None,
            hover: Hover::Nothing,
            battery: crate::battery::Battery::new(),
            news: Default::default(),
            knobs: crate::knobs::Knobs::none(),
            tokens: Vec::new(),
            notes: Default::default(),
            pictures: None,
            pins: Vec::new(),
            menu_top: 0,
            choices: None,
            quick: false,
            sliding: None,
            starting: None,
            captures: Vec::new(),
            drawn: 0,
            level: None,
            texts: false,
            cutting: None,
            wake: UnixStream::pair().expect("a pair of sockets"),
            last_click: None,
            log: false,
        };
        for s in [&d.wake.0, &d.wake.1] {
            let _ = s.set_nonblocking(true);
        }
        d.pins = crate::apps::pins(&d.apps);
        crate::layout::set(d.layouts[0]);
        d.make_keymap();
        d
    }

    fn make_keymap(&mut self) {
        let text = crate::layout::now().keymap();
        if let Some((fd, _)) = self.keymap.take() {
            sys::close_fd(fd);
        }
        let fd = sys::memfd_with(text.as_bytes()).ok();
        self.keymap = fd.map(|fd| (fd, text.len() as u32));
    }

    /// Has the keyboard type as this layout says, for all programs.
    pub fn set_layout(&mut self, i: usize) {
        crate::layout::set(i);
        self.make_keymap();
        let all: Vec<(Cid, u32)> = self
            .clients
            .iter()
            .flat_map(|(&c, cl)| cl.keyboards.iter().map(move |&k| (c, k)))
            .collect();
        for (c, kb) in all {
            self.send_keymap(c, kb);
            if self.focus.is_some_and(|f| f.c == c) {
                let serial = self.next_serial();
                let m = self.mods;
                let e = Event::new(kb, 4).u32(serial).u32(m.depressed()).u32(0);
                self.send(c, e.u32(m.locked()).u32(crate::layout::now().group()));
            }
        }
        self.dirty = true;
    }

    /// The next of the chosen layouts.
    pub fn next_layout(&mut self) {
        let now = crate::layout::index(crate::layout::now().id);
        let at = self.layouts.iter().position(|l| Some(*l) == now);
        let i = at.map_or(0, |a| (a + 1) % self.layouts.len());
        self.set_layout(self.layouts[i]);
    }

    /// Takes up layouts chosen in the settings since the last look.
    fn check_layouts(&mut self) {
        let stamp = crate::layout::stamp();
        if stamp != self.layouts_stamp {
            self.layouts_stamp = stamp;
            self.layouts = crate::layout::chosen();
            self.set_layout(self.layouts[0]);
        }
    }

    /// Starts the threads that ask and listen for the desktop. Not on the
    /// login screen, which forks.
    pub fn start_helpers(&mut self) {
        let wake = || {
            let w = self.wake.1.try_clone();
            move || {
                if let Ok(mut w) = w.as_ref() {
                    // (Full: it is awake.)
                    let _ = std::io::Write::write(&mut w, b"!");
                }
            }
        };
        self.knobs = crate::knobs::Knobs::new(wake());
        self.pictures = Some(crate::pictures::Pictures::new(wake()));
        let outside = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let address = self.bus.as_ref().map(|b| b.1.clone()).or(outside);
        let path = address.and_then(|a| {
            let path = a.split("unix:path=").nth(1)?;
            Some(path.split([',', ';']).next()?.to_string())
        });
        if let Some(path) = path {
            self.notes.watch(path, wake());
        }
    }

    /// Switches to theme `t`: fonts, wallpaper and pointer.
    pub fn set_theme(&mut self, t: &'static crate::theme::Theme) {
        if (t.id, t.light) == (self.theme.id, self.theme.light) {
            return;
        }
        self.theme = t;
        (self.font, self.bold) = fonts(t);
        self.wallpaper = crate::theme::wallpaper(t, self.w, self.h);
        self.cursor_changed = true;
        self.dirty = true;
    }

    /// Takes up a theme saved by `segos-theme` since the last look.
    pub fn check_theme(&mut self) {
        self.check_layouts();
        let stamp = crate::theme::stamp();
        if stamp != self.theme_stamp {
            self.theme_stamp = stamp;
            self.set_theme(crate::theme::saved());
            self.tell_theme();
        }
    }

    /// Has other programs follow the desktop's looks.
    pub fn tell_theme(&mut self) {
        self.spawn("exec segos-theme --tell");
    }

    pub fn now_ms(&self) -> u32 {
        self.start.elapsed().as_millis() as u32
    }

    pub fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    pub fn surface(&self, k: SKey) -> Option<&Surface> {
        self.clients.get(&k.c)?.surfaces.get(&k.s)
    }

    pub fn surface_mut(&mut self, k: SKey) -> Option<&mut Surface> {
        self.clients.get_mut(&k.c)?.surfaces.get_mut(&k.s)
    }

    pub fn send(&mut self, c: Cid, ev: Event) {
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.send(ev);
        }
    }

    /// Tells client `c` that it may use `id` again. Only of ids it chose
    /// itself: of the desktop's own (a clipboard offer's), its library
    /// knows nothing, and Firefox ends itself over such an error.
    pub fn delete_id(&mut self, c: Cid, id: u32) {
        if id < SERVER_IDS {
            self.send(c, Event::new(1, 1).u32(id));
        }
    }

    pub fn win_index(&self, k: SKey) -> Option<usize> {
        self.wins.iter().position(|w| w.key == k)
    }

    /// The window or popup that `k` is a part of.
    pub fn root(&self, mut k: SKey) -> SKey {
        // (A program could put them in a circle.)
        for _ in 0..16 {
            match self.surface(k) {
                Some(s) if s.role == Role::Sub && s.parent.is_some() => k.s = s.parent.unwrap(),
                _ => break,
            }
        }
        k
    }

    /// The part of `k` at a point of the screen that wants the pointer: the
    /// uppermost of the surfaces that lie on it, or itself.
    pub fn part_at(&self, k: SKey, x: i32, y: i32) -> Option<SKey> {
        let s = self.surface(k)?;
        let mut parts = s.children.iter().rev();
        if let Some(p) = parts.find_map(|&ch| self.part_at(SKey { c: k.c, s: ch }, x, y)) {
            return Some(p);
        }
        let (ox, oy) = self.origin(k)?;
        let (x, y) = (x - ox, y - oy);
        let wanted = s.input.as_ref().is_none_or(|i| {
            let last = i.iter().rev().find(|(r, _)| r.contains(x, y));
            last.is_some_and(|l| l.1)
        });
        (wanted && Rect::new(0, 0, s.w, s.h).contains(x, y)).then_some(k)
    }

    /// Where surface `k`'s (0, 0) is on the screen.
    pub fn origin(&self, k: SKey) -> Option<(i32, i32)> {
        let s = self.surface(k)?;
        match s.role {
            Role::Toplevel => {
                let w = self.wins.iter().find(|w| w.key == k)?;
                let g = s.geo();
                Some((w.x - g.x, w.y - g.y))
            }
            Role::Popup => {
                let p = self.pops.iter().find(|p| p.key == k)?;
                let (ox, oy) = self.origin(p.parent)?;
                let pg = self.surface(p.parent)?.geo();
                let g = s.geo();
                Some((ox + pg.x + p.x - g.x, oy + pg.y + p.y - g.y))
            }
            Role::Sub => {
                let parent = SKey {
                    c: k.c,
                    s: s.parent?,
                };
                let (ox, oy) = self.origin(parent)?;
                Some((ox + s.sub_pos.0, oy + s.sub_pos.1))
            }
            Role::None => None,
        }
    }

    /// Whether the shell draws `k`'s title bar and frame.
    pub fn decorated(&self, k: SKey) -> bool {
        let Some(s) = self.surface(k) else {
            return false;
        };
        if s.full {
            return false;
        }
        match s.ssd {
            Some(v) => v,
            None => !s.own_frame,
        }
    }

    /// Starts the session's bus, unless there is one already. KDE's
    /// programs, for one, end at once without it.
    pub fn start_bus(&mut self) {
        const DAEMON: &str = "/usr/bin/dbus-daemon";
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
            || !std::path::Path::new(DAEMON).exists()
        {
            return;
        }
        let path = format!("{}/bus", self.runtime_dir);
        let _ = std::fs::remove_file(&path);
        let address = format!("unix:path={path}");
        let bus = std::process::Command::new(DAEMON)
            .args(["--session", "--nofork", "--nopidfile", "--address"])
            .arg(&address)
            // (For what it starts itself, as the portal.)
            .env("WAYLAND_DISPLAY", &self.socket)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_CURRENT_DESKTOP", "SegOS")
            .env("DISPLAY", self.x11.as_ref().map_or("", |x| &x.display))
            .stdin(std::process::Stdio::null())
            .spawn();
        match bus {
            Ok(child) => self.bus = Some((child, address)),
            Err(e) => eprintln!("segdesk: {DAEMON}: {e}"),
        }
    }

    pub fn stop_bus(&mut self) {
        if let Some((mut child, _)) = self.bus.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn spawn(&mut self, cmd: &str) {
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c")
            .arg(cmd)
            .env("WAYLAND_DISPLAY", &self.socket)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("MOZ_ENABLE_WAYLAND", "1")
            .env("GDK_BACKEND", "wayland,x11")
            .env("QT_QPA_PLATFORM", "wayland;xcb")
            // AppImages mount themselves with FUSE, which SegOS has not:
            // this has them unpacked into /tmp while they run.
            .env("APPIMAGE_EXTRACT_AND_RUN", "1");
        match &self.x11 {
            Some(x) => c.env("DISPLAY", &x.display),
            None => c.env_remove("DISPLAY"),
        };
        if std::env::var_os("HOME").is_none() {
            c.env("HOME", "/root");
        }
        if let Some((_, address)) = &self.bus {
            c.env("DBUS_SESSION_BUS_ADDRESS", address);
        }
        match c.spawn() {
            Ok(child) => self.children.push(child),
            Err(e) => eprintln!("segdesk: {cmd}: {e}"),
        }
    }

    /// Collects finished programs.
    pub fn reap(&mut self) {
        self.children
            .retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        if let Some(x) = &mut self.x11 {
            x.reap();
        }
    }
}

/// The shell's regular and bold fonts for theme `t`.
fn fonts(t: &crate::theme::Theme) -> (Option<Font>, Option<Font>) {
    if t.pixel {
        return (Some(Font::pixel(false)), Some(Font::pixel(true)));
    }
    (Font::named("DejaVuSans"), Font::named("DejaVuSans-Bold"))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A client of a desktop without a screen: it sends requests, and
    /// reads what it is told.
    pub struct Tester {
        pub d: Desk,
        pub c: Cid,
        pub next: u32,
    }

    impl Tester {
        pub fn new() -> Tester {
            let mut d = Desk::new(1280, 800);
            let (ours, _) = UnixStream::pair().unwrap();
            d.clients.insert(1, Client::new(1, ours));
            let mut t = Tester { d, c: 1, next: 2 };
            // The registry, and all globals: ids 3, 4, ... in their order.
            t.next += 1;
            t.ask(1, 1, &[2]);
            for i in 0..11 {
                let id = t.id();
                t.ask(2, 0, &[i + 1, 0, 99, id]);
            }
            t
        }
        pub fn id(&mut self) -> u32 {
            self.next += 1;
            self.next - 1
        }
        pub fn ask(&mut self, obj: u32, op: u16, args: &[u32]) {
            let b: Vec<u8> = args.iter().flat_map(|a| a.to_ne_bytes()).collect();
            self.d.request(self.c, obj, op, &b).unwrap();
        }
        /// The events since the last look: object, opcode, arguments.
        pub fn told(&mut self) -> Vec<(u32, u16, Vec<u32>)> {
            let out = std::mem::take(&mut self.d.clients.get_mut(&self.c).unwrap().out);
            let words = |b: Vec<u8>| {
                let w = b.chunks_exact(4);
                w.map(|w| u32::from_ne_bytes(w.try_into().unwrap()))
                    .collect()
            };
            let (all, _) = crate::wire::messages(&out);
            all.into_iter().map(|(o, n, b)| (o, n, words(b))).collect()
        }
        /// A window of this size, whose program draws its own frame with
        /// a shadow of `inset` around it, or none at all: its surface and
        /// toplevel.
        pub fn window(&mut self, w: i32, h: i32, inset: Option<i32>) -> (SKey, u32) {
            let (s, x, t) = (self.id(), self.id(), self.id());
            self.ask(3, 0, &[s]);
            self.ask(7, 2, &[x, s]);
            self.ask(x, 1, &[t]);
            self.ask(s, 6, &[]);
            self.ask(x, 4, &[1]);
            let k = SKey { c: self.c, s };
            self.size(k, w, h, inset);
            (k, t)
        }
        /// The window's next picture has this size, its frame included.
        pub fn size(&mut self, k: SKey, w: i32, h: i32, inset: Option<i32>) {
            let n = inset.unwrap_or(0);
            let xdg = self.d.surface(k).unwrap().xdg;
            let s = self.d.surface_mut(k).unwrap();
            (s.w, s.h) = (w + 2 * n, h + 2 * n);
            s.pix = vec![0; (s.w * s.h) as usize];
            if inset.is_some() {
                self.ask(xdg, 3, &[n as u32, n as u32, w as u32, h as u32]);
            }
            self.ask(k.s, 6, &[]);
        }
    }

    #[test]
    fn offers_end_silently() {
        let mut t = Tester::new();
        let (k, _) = t.window(300, 200, None);
        let (device, source) = (t.id(), t.id());
        t.ask(8, 1, &[device, 5]);
        t.ask(8, 0, &[source]);
        t.told();
        t.ask(device, 1, &[source, 0]);
        let offer = t
            .told()
            .iter()
            .find(|e| (e.0, e.1) == (device, 0))
            .unwrap()
            .2[0];
        assert!(offer >= SERVER_IDS);
        // Its end is not told: libwayland takes that for an error.
        t.ask(offer, 2, &[]);
        assert_eq!(t.told(), []);
        // That of one's own is.
        t.ask(k.s, 0, &[]);
        assert!(t.told().contains(&(1, 1, vec![k.s])));
    }

    /// Presses at one place, goes to another (in two steps), and lets go.
    fn drag(t: &mut Tester, from: (i32, i32), to: (i32, i32)) {
        let go = |t: &mut Tester, x: i32, y: i32| {
            let (dx, dy) = (x as f64 - t.d.px, y as f64 - t.d.py);
            t.d.pointer_motion(dx, dy);
        };
        go(t, from.0, from.1);
        t.d.pointer_button(crate::input::BTN_LEFT, true);
        go(t, (from.0 + to.0) / 2, (from.1 + to.1) / 2);
        go(t, to.0, to.1);
        t.d.pointer_button(crate::input::BTN_LEFT, false);
    }

    /// The last size and states the toplevel was sent.
    fn sent(t: &mut Tester, top: u32) -> (u32, u32, Vec<u32>) {
        let all = t.told();
        let (_, _, a) = all.iter().rfind(|e| (e.0, e.1) == (top, 0)).unwrap();
        (a[0], a[1], a[3..].to_vec())
    }

    #[test]
    fn windows_snap_to_edges_and_come_back() {
        let mut t = Tester::new();
        let (k, top) = t.window(400, 300, None);
        let (deco, area) = (crate::shell::TITLE, 800 - crate::shell::PANEL);
        let title = |t: &Tester| {
            let w = t.d.wins.last().unwrap();
            (w.x + 100, w.y - deco / 2)
        };
        let own = (t.d.wins[0].x, t.d.wins[0].y);
        // The right edge: half the screen.
        let from = title(&t);
        drag(&mut t, from, (1279, 400));
        assert_eq!(t.d.wins[0].snap, Some(Snap::Right));
        assert_eq!((t.d.wins[0].x, t.d.wins[0].y), (640, deco));
        let (w, h, states) = sent(&mut t, top);
        assert_eq!((w, h), (640, (area - deco) as u32));
        assert!(states.contains(&6) && !states.contains(&1), "{states:?}");
        t.size(k, 640, area - deco, None);
        // From there to a corner: a quarter.
        let from = title(&t);
        drag(&mut t, from, (0, 2));
        assert_eq!(t.d.wins[0].snap, Some(Snap::TopLeft));
        assert_eq!(sent(&mut t, top).0, 640);
        t.size(k, 640, area / 2 - deco, None);
        // Away from the edges it has its own size again.
        let from = title(&t);
        drag(&mut t, from, (600, 400));
        assert_eq!(t.d.wins[0].snap, None);
        assert_eq!((sent(&mut t, top).0, t.d.wins[0].saved), (400, None));
        t.size(k, 400, 300, None);
        // The top maximizes; restoring puts it back.
        let was = (t.d.wins[0].x, t.d.wins[0].y);
        assert_ne!(was, own);
        t.d.snap(k, Some(Snap::Full));
        assert!(sent(&mut t, top).2.contains(&1));
        t.d.snap(k, None);
        assert_eq!((t.d.wins[0].x, t.d.wins[0].y), was);
        assert_eq!(sent(&mut t, top).0, 400);
    }

    #[test]
    fn an_unfinished_picture_holds_only_its_program() {
        use std::io::Write;
        use std::os::fd::IntoRawFd;
        let mut t = Tester::new();
        let (k, _) = t.window(300, 200, None);
        // Like a dma-buf: nothing to read from it until it is drawn.
        let (fence, mut card) = std::io::pipe().unwrap();
        let memory = sys::memfd_with(&[7; 64]).unwrap();
        let pool = Rc::new(RefCell::new(Pool {
            map: Map::new(memory, 64, 0, false).ok(),
            fd: fence.into_raw_fd(),
            gpu: Some((FORMATS[0].0, 0)),
            slot: None,
            fb: None,
            known: None,
        }));
        sys::close_fd(memory);
        let id = t.id();
        let buffer = Buffer {
            pool,
            offset: 0,
            w: 4,
            h: 4,
            stride: 16,
            format: 0,
        };
        let cl = t.d.clients.get_mut(&1).unwrap();
        cl.buffers.insert(id, buffer);
        let words = |w: &[u32]| w.iter().flat_map(|w| w.to_ne_bytes()).collect();
        let call = t.next;
        cl.queue.push_back((k.s, 1, words(&[id, 0, 0])));
        cl.queue.push_back((k.s, 6, Vec::new()));
        // (A wl_display.sync after it, which is not to come first.)
        cl.queue.push_back((1, 0, words(&[call])));
        assert!(t.d.answer_client(1));
        assert_eq!(t.d.clients[&1].queue.len(), 2);
        assert!(t.d.clients[&1].drawing.is_some());
        assert_eq!(t.d.surface(k).unwrap().w, 300);
        card.write_all(&[1]).unwrap();
        assert!(t.d.answer_client(1));
        assert!(t.d.clients[&1].queue.is_empty() && t.d.clients[&1].drawing.is_none());
        assert_eq!(t.d.surface(k).unwrap().w, 4);
        assert!(t.told().iter().any(|e| e.0 == call));
    }

    #[test]
    fn pictures_at_another_size() {
        let pix = [1, 2, 3, 4];
        let v = |part, size| View { part, size }.apply(&pix, 2, 2);
        assert_eq!(v(None, None), None);
        assert_eq!(v(None, Some((2, 2))), None);
        let one = Some([256, 256, 256, 256]);
        assert_eq!(v(one, None), Some((vec![4], 1, 1)));
        assert_eq!(v(one, Some((2, 1))), Some((vec![4, 4], 2, 1)));
        let (big, w, h) = v(None, Some((4, 4))).unwrap();
        assert_eq!((big[0], big[3], big[15], w, h), (1, 2, 4, 4, 4));
        // Through a program's requests: the window has the size told, and
        // its picture's own once the viewport is gone.
        let mut t = Tester::new();
        let (k, _) = t.window(300, 200, None);
        let n = crate::proto::GLOBALS
            .iter()
            .position(|g| g.0 == "wp_viewporter");
        let (m, p) = (t.id(), t.id());
        t.ask(2, 0, &[n.unwrap() as u32 + 1, 0, 99, m]);
        t.ask(m, 1, &[p, k.s]);
        t.ask(p, 2, &[600, 400]);
        assert_eq!(t.d.surface(k).unwrap().w, 300);
        t.ask(k.s, 6, &[]);
        let s = t.d.surface(k).unwrap();
        assert_eq!((s.w, s.h, s.pix.len()), (600, 400, 240_000));
        t.ask(p, 0, &[]);
        t.ask(k.s, 6, &[]);
        assert_eq!(t.d.surface(k).unwrap().w, 300);
    }

    #[test]
    fn menus_open_up_where_there_is_no_room_below() {
        // Below a button, its left edges in line.
        let mut p = Positioner {
            w: 100,
            h: 200,
            anchor_rect: (10, 50, 40, 20),
            anchor: 6,
            gravity: 8,
            offset: (0, 2),
            adjust: 2 | 8,
        };
        assert_eq!(p.place((0, 0), (800, 600)), (10, 72));
        // Low on the screen: above it, not over it.
        assert_eq!(p.place((0, 500), (800, 600)), (10, 50 - 200 - 2));
        // No room there either, or it did not say so: moved.
        assert_eq!(p.place((0, 80), (800, 300)), (10, 20));
        p.adjust = 2;
        assert_eq!(p.place((0, 500), (800, 600)), (10, -100));
        // At the right edge it is moved to the left.
        assert_eq!(p.place((750, 0), (800, 600)).0, -50);
    }

    #[test]
    fn what_lies_on_a_window_gets_its_own_clicks() {
        let mut t = Tester::new();
        let (k, _) = t.window(600, 400, None);
        // A browser's question, on a surface of its own (wl_subsurface).
        let (s, sub) = (t.id(), t.id());
        t.ask(3, 0, &[s]);
        t.ask(9, 1, &[sub, s, k.s]);
        t.ask(sub, 1, &[400, 50]);
        let part = SKey { c: k.c, s };
        {
            let s = t.d.surface_mut(part).unwrap();
            (s.w, s.h, s.pix) = (150, 100, vec![0; 15000]);
        }
        t.ask(s, 6, &[]);
        let (ox, oy) = t.d.origin(k).unwrap();
        let over = |t: &mut Tester, x: i32, y: i32| {
            (t.d.px, t.d.py) = ((ox + x) as f64, (oy + y) as f64);
            t.d.under_pointer().map(|u| (u.0.s, u.1 as i32, u.2 as i32))
        };
        assert_eq!(over(&mut t, 410, 60), Some((s, 10, 10)));
        assert_eq!(over(&mut t, 390, 60), Some((k.s, 390, 60)));
        assert_eq!(t.d.root(part), k);
        // Half of it does not want the pointer, after the next commit.
        let r = t.id();
        t.ask(3, 1, &[r]);
        t.ask(r, 1, &[0, 0, 150, 100]);
        t.ask(r, 2, &[0, 0, 75, 100]);
        t.ask(s, 5, &[r]);
        assert_eq!(over(&mut t, 410, 60), Some((s, 10, 10)));
        t.ask(s, 6, &[]);
        assert_eq!(over(&mut t, 410, 60), Some((k.s, 410, 60)));
        assert_eq!(over(&mut t, 500, 60), Some((s, 100, 10)));
        // It may stand out of its window, and a click there is the window's.
        t.ask(sub, 1, &[550, 50]);
        t.ask(s, 5, &[0]);
        t.ask(s, 6, &[]);
        assert_eq!(over(&mut t, 650, 60), Some((s, 100, 10)));
        assert_eq!(t.d.window_at(ox + 650, oy + 60), Some(0));
    }

    #[test]
    fn pictures_of_the_screen_and_of_a_window() {
        use std::os::fd::IntoRawFd;
        let mut t = Tester::new();
        let (k, _) = t.window(300, 200, None);
        t.d.surface_mut(k).unwrap().pix.fill(0xff12_3456);
        t.d.compose();
        let bind = |t: &mut Tester, name: &str| {
            let all = crate::proto::GLOBALS;
            let n = all.iter().position(|g| g.0 == name).unwrap() as u32 + 1;
            let id = t.id();
            t.ask(2, 0, &[n, 0, 1, id]);
            id
        };
        t.told();
        let list = bind(&mut t, "ext_foreign_toplevel_list_v1");
        let told = t.told();
        let handle = told.iter().find(|m| (m.0, m.1) == (list, 0)).unwrap();
        let handle = handle.2[0];
        let of_screen = bind(&mut t, "ext_output_image_capture_source_manager_v1");
        let of_window = bind(
            &mut t,
            "ext_foreign_toplevel_image_capture_source_manager_v1",
        );
        let captures = bind(&mut t, "ext_image_copy_capture_manager_v1");
        let path = std::env::temp_dir().join(format!("segdesk-capture-{}", std::process::id()));
        for (manager, what, w, h) in [(of_screen, 6, t.d.w, t.d.h), (of_window, handle, 300, 200)] {
            let file = std::fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            let len = w * h * 4;
            file.set_len(len as u64).unwrap();
            let fd = file.into_raw_fd();
            t.d.clients.get_mut(&k.c).unwrap().infds.push_back(fd);
            let (pool, buffer, source) = (t.id(), t.id(), t.id());
            t.ask(4, 0, &[pool, len as u32]);
            t.ask(pool, 0, &[buffer, 0, w as u32, h as u32, w as u32 * 4, 1]);
            t.ask(manager, 0, &[source, what]);
            let session = t.id();
            t.told();
            t.ask(captures, 0, &[session, source, 0]);
            let size = vec![w as u32, h as u32];
            assert!(t.told().contains(&(session, 0, size)));
            let shot = |t: &mut Tester| {
                let frame = t.id();
                t.ask(session, 0, &[frame]);
                t.ask(frame, 1, &[buffer]);
                t.ask(frame, 3, &[]);
                t.d.feed_captures();
                frame
            };
            let ready = |t: &mut Tester, f| t.told().iter().any(|m| (m.0, m.1) == (f, 3));
            let frame = shot(&mut t);
            assert!(ready(&mut t, frame));
            assert!(t.d.shared());
            let px = std::fs::read(&path).unwrap();
            let (x, y) = match manager == of_window {
                true => (0, 0),
                false => t.d.origin(k).unwrap(),
            };
            let at = ((y + 100) * w + x + 100) as usize * 4;
            assert_eq!(px[at..at + 4], 0xff12_3456u32.to_ne_bytes());
            // The next one waits until something is drawn.
            t.ask(frame, 0, &[]);
            let frame = shot(&mut t);
            assert!(!ready(&mut t, frame));
            t.d.dirty = true;
            t.d.compose();
            t.d.feed_captures();
            assert!(ready(&mut t, frame));
            t.ask(frame, 0, &[]);
        }
        // A closed window's pictures end; the screen's do not.
        t.d.unmap(k);
        assert!(t.told().contains(&(handle, 0, vec![])));
        assert_eq!(t.d.captures.len(), 1);
        t.d.drop_client(k.c);
        assert!(t.d.captures.is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn corners_and_sides() {
        let at = |x, y| Snap::at(x, y, 1000, 600);
        assert_eq!(at(0, 300), Some(Snap::Left));
        assert_eq!(at(999, 599), Some(Snap::BottomRight));
        assert_eq!(at(500, 0), Some(Snap::Full));
        assert_eq!(at(990, 0), Some(Snap::TopRight));
        assert_eq!((at(500, 599), at(500, 300)), (None, None));
        // The quarters are the whole, with odd sizes too.
        let all = [
            Snap::TopLeft,
            Snap::TopRight,
            Snap::BottomLeft,
            Snap::BottomRight,
        ];
        let sum: i32 = all
            .iter()
            .map(|q| q.rect(1365, 733))
            .map(|r| r.w * r.h)
            .sum();
        assert_eq!(sum, 1365 * 733);
    }

    #[test]
    fn own_frames_stay_when_maximized() {
        let mut t = Tester::new();
        let (k, top) = t.window(400, 300, Some(20));
        assert!(!t.d.decorated(k));
        t.ask(top, 9, &[]);
        let (w, h, states) = sent(&mut t, top);
        assert_eq!((w, h), (1280, (800 - crate::shell::PANEL) as u32));
        assert!(states.contains(&1));
        // Maximized, its shadow is gone: it still has its own frame.
        t.size(k, w as i32, h as i32, Some(0));
        assert!(!t.d.decorated(k));
        t.ask(top, 10, &[]);
        assert_eq!(sent(&mut t, top).0, 400);
        // One that draws none has ours.
        let (other, _) = t.window(300, 200, None);
        assert!(t.d.decorated(other));
    }

    #[test]
    fn one_click_with_a_tooltip_open_arrives() {
        let mut t = Tester::new();
        let (k, _) = t.window(400, 300, None);
        let pointer = t.id();
        t.ask(5, 0, &[pointer]);
        let (positioner, s, x, pop) = (t.id(), t.id(), t.id(), t.id());
        t.ask(7, 1, &[positioner]);
        t.ask(positioner, 1, &[50, 20]);
        t.ask(positioner, 2, &[10, 10, 5, 5]);
        t.ask(3, 0, &[s]);
        t.ask(7, 2, &[x, s]);
        let parent = t.d.surface(k).unwrap().xdg;
        t.ask(x, 2, &[pop, parent, positioner]);
        t.ask(s, 6, &[]);
        t.ask(x, 4, &[1]);
        t.size(SKey { c: 1, s }, 50, 20, None);
        assert_eq!(t.d.pops.len(), 1);
        let (px, py) = (t.d.wins[0].x + 300, t.d.wins[0].y + 200);
        t.told();
        drag(&mut t, (px, py), (px, py));
        let buttons = t
            .told()
            .iter()
            .filter(|e| (e.0, e.1) == (pointer, 3))
            .count();
        assert_eq!(buttons, 2);
    }
}
