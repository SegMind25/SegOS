//! The other side: segx as a program of SegOS's desktop. Every top-level
//! X11 window is one of the desktop's, menus and hints are popups, and
//! the clipboard is the same. To X11 programs this is their window
//! manager.

use super::draw::Image;
use super::*;
use crate::clip::Clip;
use crate::segterm::Wl;
use crate::wire::{Args, Event, messages};
use std::io;

pub enum Cursor {
    /// A picture, and the point in it that points.
    Image(Image, (i32, i32)),
    /// One of the cursor font's.
    Named(u16),
}

#[derive(Default)]
pub(super) struct Ids {
    pub(super) dmabuf: u32,
    feedback: u32,
    registry: u32,
    compositor: u32,
    shm: u32,
    wm: u32,
    seat: u32,
    output: u32,
    deco: u32,
    sync: u32,
    keyboard: u32,
    pointer: u32,
    relatives: u32,
    relative: u32,
    constraints: u32,
    shapes: u32,
    shape: u32,
}

/// One of the pictures a window is shown with.
pub(super) struct Buffer {
    id: u32,
    pool: u32,
    map: sys::Map,
    pub(super) w: i32,
    pub(super) h: i32,
    alpha: bool,
    busy: bool,
    /// What changed since it was drawn.
    pub(super) stale: Option<Rect>,
}

#[derive(Default)]
pub(super) struct Top {
    pub(super) surface: u32,
    xsurface: u32,
    toplevel: u32,
    popup: u32,
    deco: u32,
    pub(super) configured: bool,
    /// The size the desktop gives it, until it is confirmed.
    want: Option<(i32, i32)>,
    states: Vec<u32>,
    pub(super) frame: u32,
    pub(super) buffers: Vec<Buffer>,
    /// Something new is to be shown.
    pub(super) fresh: bool,
    /// The program's picture it shows, in place of the server's.
    pub(super) direct: Option<Pic>,
    /// Where a popup is, by the desktop's leave.
    at: (i32, i32),
    title: String,
    geometry: Rect,
}

/// What the desktop was last told the pointer looks like.
#[derive(Default)]
enum Shown {
    #[default]
    Unknown,
    Hidden,
    Shape(u32),
    Picture(Rc<Cursor>),
}

/// The pointer kept where it is, or in its window.
struct Hold {
    id: u32,
    confine: bool,
    top: Xid,
}

pub struct Way {
    pub(super) wl: Wl,
    pub(super) ids: Ids,
    /// The graphics card programs draw with, when it does 3D.
    pub card: Option<std::path::PathBuf>,
    /// Thousandths of frames the screen shows in a second.
    pub rate: i32,
    /// Buffers of the card's that nothing needs any more.
    pub dead: Rc<RefCell<Vec<u32>>>,
    clip: Clip,
    pub screen: (i32, i32),
    pub(super) tops: HashMap<Xid, Top>,
    /// The window the pointer is in, and the one with the keyboard.
    over: Xid,
    pub active: Xid,
    serial: u32,
    wheel: [f64; 2],
    /// The serial of the pointer's coming in.
    entered: u32,
    shown: Shown,
    /// The surface of a pointer's picture, and its buffer and pool.
    picture: u32,
    picture_of: (u32, u32),
    hold: Option<Hold>,
    /// The program moves the hidden pointer itself: it looks around.
    looks: bool,
    /// The program put the pointer elsewhere; the desktop is to follow.
    follow: bool,
    /// Parts of pixels the pointer moved while held.
    rest: (f64, f64),
    /// A program's text is on its way to the desktop's clipboard.
    copying: bool,
    gone: bool,
}

impl Way {
    pub fn connect() -> io::Result<Way> {
        let mut w = Way {
            wl: Wl::connect()?,
            ids: Ids::default(),
            card: None,
            rate: 60_000,
            dead: Rc::default(),
            clip: Clip::default(),
            screen: (1280, 800),
            tops: HashMap::new(),
            over: 0,
            active: 0,
            serial: 0,
            wheel: [0.0; 2],
            entered: 0,
            shown: Shown::Unknown,
            picture: 0,
            picture_of: (0, 0),
            hold: None,
            looks: false,
            follow: false,
            rest: (0.0, 0.0),
            copying: false,
            gone: false,
        };
        w.ids.registry = w.wl.id();
        w.wl.send(Event::new(1, 1).u32(w.ids.registry));
        // Twice: the globals, and what they tell of themselves.
        for _ in 0..2 {
            w.ids.sync = w.wl.id();
            w.wl.send(Event::new(1, 0).u32(w.ids.sync));
            w.wl.flush(&[])?;
            while w.ids.sync != 0 {
                let mut p = [PollFd {
                    fd: w.fd(),
                    events: POLLIN,
                    revents: 0,
                }];
                sys::wait(&mut p, -1)?;
                if !w.wl.read()? {
                    return Err(io::Error::other("the desktop went away"));
                }
                for (obj, op, body) in w.take() {
                    w.early(obj, op, &mut Args::new(&body));
                }
            }
        }
        if w.ids.compositor == 0 || w.ids.shm == 0 || w.ids.wm == 0 {
            return Err(io::Error::other("the desktop lacks a needed global"));
        }
        if w.ids.dmabuf == 0 {
            w.card = None;
        }
        w.clip.start(&mut w.wl, w.ids.seat);
        if w.ids.pointer != 0 {
            let ids = &mut w.ids;
            for (manager, slot) in [
                (ids.relatives, &mut ids.relative),
                (ids.shapes, &mut ids.shape),
            ] {
                if manager != 0 {
                    *slot = w.wl.id();
                    w.wl.send(Event::new(manager, 1).u32(*slot).u32(ids.pointer));
                }
            }
        }
        Ok(w)
    }

    pub fn fd(&self) -> RawFd {
        self.wl.sock.as_raw_fd()
    }

    pub fn over(&self) -> Xid {
        self.over
    }

    fn take(&mut self) -> Vec<(u32, u16, Vec<u8>)> {
        let (msgs, used) = messages(&self.wl.inbuf);
        self.wl.inbuf.drain(..used);
        msgs
    }

    /// Events that need nothing of the X side.
    fn early(&mut self, obj: u32, op: u16, a: &mut Args) -> bool {
        let ids = &self.ids;
        if obj == 1 {
            if op == 0 {
                let (o, code) = (a.u32(), a.u32());
                eprintln!("segx: the desktop on {o} ({code}): {:?}", a.string());
                self.gone = true;
            }
        } else if obj == ids.registry {
            if op == 0 {
                let (name, iface, ver) = (a.u32(), a.string().unwrap_or_default(), a.u32());
                self.global(name, &iface, ver);
            }
        } else if obj == ids.feedback {
            // The device, by its number.
            if op == 2 && a.u32() == 8 {
                let dev = a.u32() as u64 | (a.u32() as u64) << 32;
                self.card = crate::drm::node_of(dev);
            }
        } else if obj == ids.sync {
            self.ids.sync = 0;
        } else if obj == ids.wm {
            let e = Event::new(self.ids.wm, 3).u32(a.u32());
            self.wl.send(e);
        } else if obj == ids.output {
            if op == 1 && a.u32() & 1 != 0 {
                self.screen = (a.i32(), a.i32());
                self.rate = a.i32();
            }
        } else if obj == ids.seat && op == 0 {
            let caps = a.u32();
            for (bit, op) in [(1, 0), (2, 1)] {
                let slot = match bit {
                    1 => &mut self.ids.pointer,
                    _ => &mut self.ids.keyboard,
                };
                if caps & bit != 0 && *slot == 0 {
                    *slot = self.wl.id();
                    self.wl.send(Event::new(self.ids.seat, op).u32(*slot));
                }
            }
        } else {
            return false;
        }
        true
    }

    fn global(&mut self, name: u32, iface: &str, ver: u32) {
        let ids = &mut self.ids;
        let (slot, most) = match iface {
            "wl_compositor" => (&mut ids.compositor, 4),
            "wl_shm" => (&mut ids.shm, 1),
            "xdg_wm_base" => (&mut ids.wm, 2),
            "wl_seat" => (&mut ids.seat, 5),
            "wl_output" => (&mut ids.output, 2),
            "zxdg_decoration_manager_v1" => (&mut ids.deco, 1),
            "zwp_relative_pointer_manager_v1" => (&mut ids.relatives, 1),
            "zwp_pointer_constraints_v1" => (&mut ids.constraints, 1),
            "wp_cursor_shape_manager_v1" => (&mut ids.shapes, 1),
            "zwp_linux_dmabuf_v1" if ver >= 4 => (&mut ids.dmabuf, 4),
            "wl_data_device_manager" => (&mut self.clip.manager, 3),
            _ => return,
        };
        if *slot != 0 {
            return;
        }
        *slot = self.wl.id();
        self.wl.send(
            Event::new(ids.registry, 0)
                .u32(name)
                .string(iface)
                .u32(ver.min(most))
                .u32(*slot),
        );
        if iface == "zwp_linux_dmabuf_v1" {
            self.ids.feedback = self.wl.id();
            self.send_id(self.ids.dmabuf, 2, self.ids.feedback);
        }
    }

    fn send_id(&mut self, obj: u32, op: u16, id: u32) {
        self.wl.send(Event::new(obj, op).u32(id));
    }

    fn send(&mut self, obj: u32, op: u16) {
        if obj != 0 {
            self.wl.send(Event::new(obj, op));
        }
    }

    fn drop_top(&mut self, id: Xid) {
        if self.hold.as_ref().is_some_and(|h| h.top == id) {
            self.release(None);
        }
        let Some(t) = self.tops.remove(&id) else {
            return;
        };
        for (obj, op) in [
            (t.deco, 0),
            (t.popup, 0),
            (t.toplevel, 0),
            (t.xsurface, 0),
            (t.surface, 0),
        ] {
            self.send(obj, op);
        }
        for b in t.buffers {
            self.send(b.id, 0);
            self.send(b.pool, 1);
        }
        if self.over == id {
            self.over = 0;
        }
        if self.active == id {
            self.active = 0;
        }
    }

    /// Lets the pointer go; from that place, if it was kept at one.
    fn release(&mut self, at: Option<(i32, i32)>) {
        let Some(h) = self.hold.take() else { return };
        if let (Some((x, y)), false, Some(t)) = (at, h.confine, self.tops.get(&h.top)) {
            self.wl.send(Event::new(h.id, 1).i32(x << 8).i32(y << 8));
            self.wl.send(Event::new(t.surface, 6));
        }
        self.wl.send(Event::new(h.id, 0));
    }

    /// Whether the pointer stays where it is while the mouse moves.
    fn held(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| !h.confine)
    }

    /// Shows `img` as the pointer.
    fn picture(&mut self, img: &Image, hot: (i32, i32)) -> io::Result<()> {
        let len = (img.w * img.h * 4) as usize;
        let fd = sys::memfd(len)?;
        let map = sys::Map::new(fd, len, 0, true);
        if let Ok(mut m) = map {
            m.words_mut()[..img.px.len()].copy_from_slice(&img.px);
        }
        if self.picture == 0 {
            self.picture = self.wl.id();
            self.wl
                .send(Event::new(self.ids.compositor, 0).u32(self.picture));
        }
        let (pool, buf) = (self.wl.id(), self.wl.id());
        self.wl
            .send(Event::new(self.ids.shm, 0).u32(pool).i32(len as i32));
        let sent = self.wl.flush(&[fd]);
        sys::close_fd(fd);
        sent?;
        self.wl.send(
            Event::new(pool, 0)
                .u32(buf)
                .i32(0)
                .i32(img.w)
                .i32(img.h)
                .i32(img.w * 4)
                .u32(0),
        );
        self.wl.send(
            Event::new(self.ids.pointer, 0)
                .u32(self.entered)
                .u32(self.picture)
                .i32(hot.0)
                .i32(hot.1),
        );
        let s = self.picture;
        self.wl.send(Event::new(s, 1).u32(buf).i32(0).i32(0));
        self.wl
            .send(Event::new(s, 2).i32(0).i32(0).i32(img.w).i32(img.h));
        self.wl.send(Event::new(s, 6));
        let (old, old_pool) = std::mem::replace(&mut self.picture_of, (buf, pool));
        self.send(old, 0);
        self.send(old_pool, 1);
        Ok(())
    }

    /// A buffer of that size that the desktop does not use now.
    fn buffer(&mut self, id: Xid, w: i32, h: i32, alpha: bool) -> Option<usize> {
        let t = self.tops.get_mut(&id)?;
        let fits = |b: &Buffer| (b.w, b.h, b.alpha) == (w, h, alpha);
        if let Some(i) = t.buffers.iter().position(|b| fits(b) && !b.busy) {
            return Some(i);
        }
        let old: Vec<Buffer> = t.buffers.extract_if(.., |b| !b.busy).collect();
        for b in old {
            self.wl.send(Event::new(b.id, 0));
            self.wl.send(Event::new(b.pool, 1));
        }
        let t = self.tops.get_mut(&id)?;
        if t.buffers.len() > 2 {
            return None;
        }
        let len = (w * h * 4) as usize;
        let fd = sys::memfd(len).ok()?;
        let map = sys::Map::new(fd, len, 0, true);
        let (pool, buf) = (self.wl.id(), self.wl.id());
        self.wl
            .send(Event::new(self.ids.shm, 0).u32(pool).i32(len as i32));
        let _ = self.wl.flush(&[fd]);
        sys::close_fd(fd);
        self.wl.send(
            Event::new(pool, 0)
                .u32(buf)
                .i32(0)
                .i32(w)
                .i32(h)
                .i32(w * 4)
                .u32(!alpha as u32),
        );
        t.buffers.push(Buffer {
            id: buf,
            pool,
            map: map.ok()?,
            w,
            h,
            alpha,
            busy: false,
            stale: Some(Rect::new(0, 0, w, h)),
        });
        Some(t.buffers.len() - 1)
    }
}

/// What the server offers window managers' clients.
const SUPPORTED: &[&str] = &[
    "_NET_ACTIVE_WINDOW",
    "_NET_CLIENT_LIST",
    "_NET_CLIENT_LIST_STACKING",
    "_NET_CLOSE_WINDOW",
    "_NET_CURRENT_DESKTOP",
    "_NET_DESKTOP_GEOMETRY",
    "_NET_DESKTOP_VIEWPORT",
    "_NET_FRAME_EXTENTS",
    "_NET_NUMBER_OF_DESKTOPS",
    "_NET_REQUEST_FRAME_EXTENTS",
    "_NET_SUPPORTING_WM_CHECK",
    "_NET_WM_ALLOWED_ACTIONS",
    "_NET_WM_DESKTOP",
    "_NET_WM_MOVERESIZE",
    "_NET_WM_NAME",
    "_NET_WM_PID",
    "_NET_WM_STATE",
    "_NET_WM_STATE_FOCUSED",
    "_NET_WM_STATE_FULLSCREEN",
    "_NET_WM_STATE_HIDDEN",
    "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_NET_WM_STATE_MAXIMIZED_VERT",
    "_NET_WM_WINDOW_TYPE",
    "_NET_WM_WINDOW_TYPE_DIALOG",
    "_NET_WM_WINDOW_TYPE_NORMAL",
    "_NET_WORKAREA",
    "_GTK_FRAME_EXTENTS",
    "_MOTIF_WM_HINTS",
];

/// The cursor font's glyphs as shapes of the cursor-shape protocol.
fn shape_of(glyph: u16) -> u32 {
    match glyph {
        12 => 24,           // bottom left corner
        14 => 23,           // bottom right corner
        16 => 22,           // bottom side
        70 => 25,           // left side
        96 => 18,           // right side
        134 => 21,          // top left corner
        136 => 20,          // top right corner
        138 => 19,          // top side
        108 => 26,          // both ways, across
        116 => 27,          // both ways, up and down
        52 => 13,           // four arrows
        58 | 60 => 4,       // hands
        92 => 3,            // question mark
        150 | 26 => 6,      // watch, clock
        152 => 9,           // text
        24 | 88 | 0 => 15,  // circle, skull, cross
        30..=34 | 130 => 8, // crosses
        _ => 1,
    }
}

const FULL: &str = "_NET_WM_STATE_FULLSCREEN";
const WIDE: &str = "_NET_WM_STATE_MAXIMIZED_HORZ";
const HIGH: &str = "_NET_WM_STATE_MAXIMIZED_VERT";

impl Server {
    // ---- the window manager

    /// What programs find on the screen's window.
    pub fn manager_props(&mut self) {
        let (w, h) = (self.w as u32, self.h as u32);
        let list: Vec<u32> = SUPPORTED.iter().map(|n| self.atoms.id(n)).collect();
        self.set_prop32(ROOT, "_NET_SUPPORTED", "ATOM", &list);
        for win in [ROOT, OWN] {
            self.set_prop32(win, "_NET_SUPPORTING_WM_CHECK", "WINDOW", &[OWN]);
        }
        self.set_text(OWN, "_NET_WM_NAME", "UTF8_STRING", b"SegOS");
        for (name, v) in [
            ("_NET_NUMBER_OF_DESKTOPS", &[1][..]),
            ("_NET_CURRENT_DESKTOP", &[0]),
            ("_NET_DESKTOP_VIEWPORT", &[0, 0]),
            ("_NET_DESKTOP_GEOMETRY", &[w, h]),
            ("_NET_WORKAREA", &[0, 0, w, h]),
        ] {
            self.set_prop32(ROOT, name, "CARDINAL", v);
        }
        self.set_text(
            ROOT,
            "RESOURCE_MANAGER",
            "STRING",
            b"Xft.dpi:\t96\nXft.antialias:\t1\nXft.hinting:\t1\nXft.hintstyle:\thintslight\nXft.rgba:\tnone\n",
        );
        self.set_text(
            ROOT,
            "_XKB_RULES_NAMES",
            "STRING",
            b"evdev\0pc105\0us\0\0\0",
        );
        // The marks of a window manager, and that windows may be
        // translucent.
        for name in ["WM_S0", "_NET_WM_CM_S0"] {
            let a = self.atoms.id(name);
            self.selections.insert(a, (OWN, 0, 1));
        }
        self.client_list();
    }

    fn set_text(&mut self, win: Xid, name: &str, kind: &str, text: &[u8]) {
        let (atom, kind) = (self.atoms.id(name), self.atoms.id(kind));
        self.set_prop(
            win,
            Prop {
                atom,
                kind,
                format: 8,
                data: text.to_vec(),
            },
        );
    }

    /// Whether a top-level window is one the manager looks after.
    fn managed(&self, id: Xid) -> bool {
        self.win(id)
            .is_ok_and(|w| w.parent == ROOT && !w.no_redirect && !w.input_only)
    }

    fn client_list(&mut self) {
        let all = self.win(ROOT).map(|w| w.children.clone());
        let mut all = all.unwrap_or_default();
        all.retain(|w| self.managed(*w) && self.win(*w).is_ok_and(|w| w.mapped));
        for name in ["_NET_CLIENT_LIST", "_NET_CLIENT_LIST_STACKING"] {
            if self.prop32(ROOT, name) != all || self.prop(ROOT, name).is_none() {
                self.set_prop32(ROOT, name, "WINDOW", &all);
            }
        }
    }

    /// The names of a window's states.
    fn states(&self, id: Xid) -> Vec<String> {
        let name = |a: &u32| self.atoms.name(*a).map(String::from);
        let v = self.prop32(id, "_NET_WM_STATE");
        v.iter().filter_map(name).collect()
    }

    fn set_states(&mut self, id: Xid, v: &[String]) {
        if self.states(id) != v {
            let ids: Vec<u32> = v.iter().map(|n| self.atoms.id(n)).collect();
            self.set_prop32(id, "_NET_WM_STATE", "ATOM", &ids);
        }
    }

    fn has_state(&self, id: Xid, name: &str) -> bool {
        self.states(id).iter().any(|s| s == name)
    }

    /// A window of the whole screen, or as big as it can be.
    fn filled(&self, id: Xid) -> bool {
        self.has_state(id, FULL) || (self.has_state(id, WIDE) && self.has_state(id, HIGH))
    }

    fn send_message(&mut self, id: Xid, name: &str, data: &[u32]) {
        let (kind, first) = (self.atoms.id("WM_PROTOCOLS"), self.atoms.id(name));
        let mut o = Out::default();
        o.u8(33).u8(32).u16(0).u32(id).u32(kind).u32(first);
        data.iter().for_each(|v| _ = o.u32(*v));
        o.0.resize(32, 0);
        o.0[0] |= 0x80;
        self.send(owner(id), o.0);
    }

    fn speaks(&self, id: Xid, name: &str) -> bool {
        let a = self.atoms.find(name);
        a.is_some_and(|a| self.prop32(id, "WM_PROTOCOLS").contains(&a))
    }

    /// Asks a window to close.
    fn close(&mut self, id: Xid) {
        if self.speaks(id, "WM_DELETE_WINDOW") {
            let now = self.now();
            self.send_message(id, "WM_DELETE_WINDOW", &[now]);
        } else if let Some(cl) = self.clients.get_mut(&owner(id)) {
            cl.gone = true;
        }
    }

    /// The desktop gave the keyboard to a window (0: to none of ours).
    fn activate(&mut self, id: Xid) {
        let old = self.way.as_mut().map_or(0, |w| {
            let old = w.active;
            w.active = id;
            old
        });
        if old != 0 && old != id {
            let mut s = self.states(old);
            s.retain(|s| s != "_NET_WM_STATE_FOCUSED");
            self.set_states(old, &s);
        }
        self.set_prop32(ROOT, "_NET_ACTIVE_WINDOW", "WINDOW", &[id]);
        if id == 0 {
            self.let_go();
            self.set_focus(0, 0, 0);
            return;
        }
        let mut s = self.states(id);
        if !s.iter().any(|s| s == "_NET_WM_STATE_FOCUSED") {
            s.push("_NET_WM_STATE_FOCUSED".into());
            self.set_states(id, &s);
        }
        let hints = self.prop32(id, "WM_HINTS");
        let takes = hints.first().is_none_or(|f| f & 1 == 0) || hints.get(1) != Some(&0);
        if takes {
            self.set_focus(id, 1, 0);
        }
        if self.speaks(id, "WM_TAKE_FOCUS") {
            let now = self.now();
            self.send_message(id, "WM_TAKE_FOCUS", &[now]);
        }
    }

    /// Messages to the window manager.
    pub fn manager_message(&mut self, ev: &[u8]) {
        let mut r = In::new(ev);
        r.skip(4);
        let (id, kind) = (r.u32(), r.u32());
        let data = [r.u32(), r.u32(), r.u32(), r.u32(), r.u32()];
        let Some(name) = self.atoms.name(kind).map(String::from) else {
            return;
        };
        if !self.managed(id) {
            return;
        }
        match &*name {
            "_NET_WM_STATE" => {
                let mut s = self.states(id);
                for a in &data[1..3] {
                    let Some(n) = self.atoms.name(*a).map(String::from) else {
                        continue;
                    };
                    let has = s.contains(&n);
                    let want = match data[0] {
                        0 => false,
                        1 => true,
                        _ => !has,
                    };
                    if has && !want {
                        s.retain(|x| *x != n);
                    } else if want && !has {
                        s.push(n);
                    }
                }
                let was = (self.has_state(id, FULL), self.filled(id));
                self.set_states(id, &s);
                self.ask_filled(id, was);
            }
            "_NET_CLOSE_WINDOW" => self.close(id),
            "_NET_REQUEST_FRAME_EXTENTS" => {
                self.set_prop32(id, "_NET_FRAME_EXTENTS", "CARDINAL", &[0; 4]);
            }
            "WM_CHANGE_STATE" if data[0] == 3 => {
                if let Some(w) = &mut self.way {
                    let t = w.tops.get(&id).map_or(0, |t| t.toplevel);
                    w.send(t, 13);
                }
            }
            "_NET_WM_MOVERESIZE" => {
                let Some(w) = &mut self.way else { return };
                let t = w.tops.get(&id).map_or(0, |t| t.toplevel);
                if t == 0 || data[2] > 8 {
                    return;
                }
                let edges = [5, 1, 9, 8, 10, 2, 6, 4].get(data[2] as usize);
                let op = if edges.is_some() { 6 } else { 5 };
                let mut e = Event::new(t, op).u32(w.ids.seat).u32(w.serial);
                if let Some(v) = edges {
                    e = e.u32(*v);
                }
                w.wl.send(e);
                // The desktop has the mouse now.
                for b in 1..=3 {
                    self.button(b, false);
                }
            }
            _ => {}
        }
    }

    /// Tells the desktop that a window wants the screen, or no more.
    fn ask_filled(&mut self, id: Xid, was: (bool, bool)) {
        let now = (self.has_state(id, FULL), self.filled(id));
        let Some(w) = &mut self.way else { return };
        let t = w.tops.get(&id).map_or(0, |t| t.toplevel);
        if t == 0 || now == was {
            return;
        }
        if now.0 != was.0 {
            let e = Event::new(t, if now.0 { 11 } else { 12 });
            w.wl.send(if now.0 { e.u32(0) } else { e });
        }
        if !now.0 && (now.1 != was.1 || was.0) {
            w.send(t, if now.1 { 9 } else { 10 });
        }
    }

    /// Events programs send to the server's own window.
    pub fn own_event(&mut self, ev: &[u8]) {
        let copying = self.way.as_mut().is_some_and(|w| w.copying);
        if ev[0] & 0x7f != 31 || !copying {
            return;
        }
        let text = self.prop(OWN, "_SEGOS_COPY").map(|p| p.data.clone());
        let Some(w) = &mut self.way else { return };
        w.copying = false;
        if let Some(t) = text {
            let t = String::from_utf8_lossy(&t).into_owned();
            w.clip.copy(&mut w.wl, w.serial, t);
        }
    }

    // ---- the clipboard

    /// A program copied something: the desktop's clipboard has it too.
    pub fn selection_changed(&mut self, atom: u32, c: Cid) {
        if c == 0 || self.atoms.name(atom) != Some("CLIPBOARD") {
            return;
        }
        let Some(w) = &mut self.way else { return };
        if !self.selections.contains_key(&atom) {
            return;
        }
        w.copying = true;
        let (utf8, prop) = (self.atoms.id("UTF8_STRING"), self.atoms.id("_SEGOS_COPY"));
        if let Ok(own) = self.win_mut(OWN) {
            own.props.retain(|p| p.atom != prop);
        }
        self.convert(0, OWN, atom, utf8, prop, 0);
    }

    /// The desktop's clipboard changed.
    fn clipboard_changed(&mut self) {
        let a = self.atoms.id("CLIPBOARD");
        if self.way.as_ref().is_some_and(|w| w.clip.of_others()) {
            let now = self.now();
            self.set_selection(a, OWN, 0, now);
        } else if self.selections.get(&a).is_some_and(|s| s.1 == 0) {
            self.set_selection(a, 0, 0, 0);
        }
    }

    /// ConvertSelection: asks the owner, who may be the desktop.
    pub fn convert(&mut self, c: Cid, win: Xid, sel: u32, target: u32, prop: u32, time: u32) {
        let from = self.selections.get(&sel).copied();
        if let Some((w, oc, _)) = from
            && oc != 0
        {
            let mut o = Out::default();
            o.u8(30).zero(3).u32(time).u32(w).u32(win).u32(sel);
            o.u32(target).u32(prop).zero(4);
            return self.send(oc, o.0);
        }
        let mut done = 0;
        if from.is_some() && self.atoms.name(sel) == Some("CLIPBOARD") {
            let name = self.atoms.name(target).unwrap_or("").to_string();
            let prop = if prop == 0 { target } else { prop };
            if name == "TARGETS" {
                let list = [
                    "TARGETS",
                    "UTF8_STRING",
                    "STRING",
                    "TEXT",
                    "text/plain",
                    "text/plain;charset=utf-8",
                ]
                .map(|n| self.atoms.id(n));
                let data = list.iter().flat_map(|v| v.to_le_bytes()).collect();
                self.set_prop(
                    win,
                    Prop {
                        atom: prop,
                        kind: atoms::ATOM,
                        format: 32,
                        data,
                    },
                );
                done = prop;
            } else if matches!(&*name, "UTF8_STRING" | "STRING" | "TEXT")
                || name.starts_with("text/plain")
            {
                let text = self
                    .way
                    .as_mut()
                    .and_then(|w| w.clip.paste(&mut w.wl))
                    .unwrap_or_default();
                let kind = if name == "TEXT" {
                    self.atoms.id("UTF8_STRING")
                } else {
                    target
                };
                self.set_prop(
                    win,
                    Prop {
                        atom: prop,
                        kind,
                        format: 8,
                        data: text.into_bytes(),
                    },
                );
                done = prop;
            }
        }
        let mut o = Out::default();
        o.u8(31).zero(3).u32(time).u32(win).u32(sel).u32(target);
        o.u32(done).zero(8);
        self.send(c, o.0);
    }

    // ---- windows

    /// Before a top-level window is shown: where it goes.
    pub fn before_top(&mut self, id: Xid) {
        if !self.managed(id) {
            return;
        }
        let Ok(w) = self.win(id) else { return };
        let mut r = Rect::new(w.x, w.y, w.w, w.h);
        let (border, was) = (w.border, r);
        if self.has_state(id, FULL) {
            r = Rect::new(0, 0, self.w, self.h);
        } else if (r.x, r.y) == (0, 0) {
            // The desktop puts it somewhere; most likely the middle.
            r.x = ((self.w - r.w) / 2).max(0);
            r.y = ((self.h - r.h) / 2).max(0);
        }
        if r != was {
            self.configure(id, r, border, None);
        }
        self.set_prop32(id, "WM_STATE", "WM_STATE", &[1, 0]);
        self.set_prop32(id, "_NET_FRAME_EXTENTS", "CARDINAL", &[0; 4]);
        self.set_prop32(id, "_NET_WM_DESKTOP", "CARDINAL", &[0]);
    }

    /// The window a menu or hint belongs to.
    fn parent_of(&self, id: Xid) -> Option<Xid> {
        let w = self.way.as_ref()?;
        let mut p = self.prop32(id, "WM_TRANSIENT_FOR").first().copied();
        for _ in 0..8 {
            let Some(top) = p.and_then(|p| self.top_of(p)) else {
                break;
            };
            match w.tops.get(&top) {
                Some(t) if t.toplevel != 0 => return Some(top),
                _ => p = self.prop32(top, "WM_TRANSIENT_FOR").first().copied(),
            }
        }
        // Not said: the program's window in front of the user.
        let is = |i: Xid| owner(i) == owner(id) && w.tops.get(&i).is_some_and(|t| t.toplevel != 0);
        let kids = &self.win(ROOT).ok()?.children;
        [w.active, w.over]
            .into_iter()
            .chain(kids.iter().rev().copied())
            .find(|i| *i != id && is(*i))
    }

    pub fn show_top(&mut self, id: Xid) {
        self.client_list();
        let managed = self.managed(id);
        let parent = if managed { None } else { self.parent_of(id) };
        let screen = Rect::new(0, 0, self.w, self.h);
        let Ok(w) = self.win(id) else { return };
        if w.input_only {
            return;
        }
        let (at, size) = ((w.x, w.y), (w.w + 2 * w.border, w.h + 2 * w.border));
        let whole = !managed && Rect::new(at.0, at.1, size.0, size.1) == screen;
        let from = parent.and_then(|p| self.win(p).ok());
        let from = from.map_or((0, 0), |p| (p.x, p.y));
        let frame = parent.map_or(Rect::default(), |p| self.frame(p));
        let filled = (self.has_state(id, FULL) || whole, self.filled(id));
        let plain = whole || !managed || self.plain(id);
        let Some(way) = &mut self.way else { return };
        way.drop_top(id);
        let parent = parent.filter(|_| !whole);
        let parent = parent.and_then(|p| way.tops.get(&p)).map(|t| t.xsurface);
        let (surface, xsurface) = (way.wl.id(), way.wl.id());
        let (comp, wm) = (way.ids.compositor, way.ids.wm);
        way.wl.send(Event::new(comp, 0).u32(surface));
        way.wl.send(Event::new(wm, 2).u32(xsurface).u32(surface));
        let mut t = Top {
            surface,
            xsurface,
            fresh: true,
            at,
            ..Default::default()
        };
        if let Some(p) = parent {
            let pos = way.wl.id();
            way.wl.send(Event::new(wm, 1).u32(pos));
            way.wl.send(Event::new(pos, 1).i32(size.0).i32(size.1));
            let (x, y) = (at.0 - from.0 - frame.x, at.1 - from.1 - frame.y);
            way.wl.send(Event::new(pos, 2).i32(x).i32(y).i32(1).i32(1));
            way.wl.send(Event::new(pos, 3).u32(5)); // its corner there,
            way.wl.send(Event::new(pos, 4).u32(8)); // going right and down
            let role = way.wl.id();
            way.wl
                .send(Event::new(xsurface, 2).u32(role).u32(p).u32(pos));
            way.wl.send(Event::new(pos, 0));
            t.popup = role;
        } else {
            let role = way.wl.id();
            way.wl.send(Event::new(xsurface, 1).u32(role));
            t.toplevel = role;
            if way.ids.deco != 0 {
                t.deco = way.wl.id();
                let mode = if plain { 1 } else { 2 };
                way.wl
                    .send(Event::new(way.ids.deco, 1).u32(t.deco).u32(role));
                way.wl.send(Event::new(t.deco, 1).u32(mode));
            }
            if filled.0 {
                way.wl.send(Event::new(role, 11).u32(0));
            } else if filled.1 {
                way.wl.send(Event::new(role, 9));
            }
        }
        way.tops.insert(id, t);
        self.describe(id);
        if let Some(way) = &mut self.way {
            way.send(surface, 6);
        }
    }

    /// Whether a window draws its own frame, or wants none.
    fn plain(&self, id: Xid) -> bool {
        let m = self.prop32(id, "_MOTIF_WM_HINTS");
        let none = m.first().is_some_and(|f| f & 2 != 0) && m.get(2) == Some(&0);
        let kinds = self.prop32(id, "_NET_WM_WINDOW_TYPE");
        let splash = self.atoms.find("_NET_WM_WINDOW_TYPE_SPLASH");
        none || self.frame(id) != Rect::default()
            || splash.is_some_and(|s| kinds.first() == Some(&s))
    }

    /// The part of a window without the shadow it draws itself: left,
    /// top, and how much less wide and high it is.
    fn frame(&self, id: Xid) -> Rect {
        match self.prop32(id, "_GTK_FRAME_EXTENTS")[..] {
            [l, r, t, b] => Rect::new(l as i32, t as i32, (l + r) as i32, (t + b) as i32),
            _ => Rect::default(),
        }
    }

    /// Tells the desktop a window's name, program, sizes and frame.
    fn describe(&mut self, id: Xid) {
        let text = |n: &str| {
            let p = self.prop(id, n)?;
            Some(String::from_utf8_lossy(&p.data).into_owned())
        };
        let title = text("_NET_WM_NAME").or_else(|| text("WM_NAME"));
        let title = title.unwrap_or_default().trim_matches('\0').to_string();
        let class = text("WM_CLASS").unwrap_or_default();
        let class = class.split('\0').nth(1).unwrap_or("").to_string();
        let hints = self.prop32(id, "WM_NORMAL_HINTS");
        let f = self.frame(id);
        let limit = |bit: u32, at: usize| {
            let on = hints.first().is_some_and(|h| h & bit != 0);
            match (hints.get(at), hints.get(at + 1)) {
                (Some(w), Some(h)) if on => {
                    let v = |v: u32, less: i32| (v as i32 - less).clamp(0, 32767);
                    (v(*w, f.w), v(*h, f.h))
                }
                _ => (0, 0),
            }
        };
        let (least, most) = (limit(0x10, 5), limit(0x20, 7));
        let Ok(w) = self.win(id) else { return };
        let b = 2 * w.border;
        let g = Rect::new(f.x, f.y, w.w + b - f.w, w.h + b - f.h);
        let Some(way) = &mut self.way else { return };
        let Some(t) = way.tops.get_mut(&id) else {
            return;
        };
        if f != Rect::default() && t.geometry != g {
            t.geometry = g;
            way.wl.send(
                Event::new(t.xsurface, 3)
                    .i32(g.x)
                    .i32(g.y)
                    .i32(g.w)
                    .i32(g.h),
            );
        }
        if t.toplevel == 0 {
            return;
        }
        if t.title != title || title.is_empty() {
            way.wl.send(Event::new(t.toplevel, 2).string(&title));
            t.title = title;
        }
        way.wl.send(Event::new(t.toplevel, 3).string(&class));
        way.wl
            .send(Event::new(t.toplevel, 8).i32(least.0).i32(least.1));
        way.wl
            .send(Event::new(t.toplevel, 7).i32(most.0).i32(most.1));
    }

    /// A property of a window changed.
    pub fn top_prop(&mut self, id: Xid, atom: u32) {
        let known = self.way.as_ref().is_some_and(|w| w.tops.contains_key(&id));
        let Some(name) = self.atoms.name(atom).filter(|_| known) else {
            return;
        };
        match name {
            "WM_NAME" | "_NET_WM_NAME" | "WM_CLASS" | "WM_NORMAL_HINTS" | "_GTK_FRAME_EXTENTS" => {
                self.describe(id)
            }
            "_MOTIF_WM_HINTS" => {
                let mode = if self.plain(id) { 1 } else { 2 };
                let Some(way) = &mut self.way else { return };
                let deco = way.tops.get(&id).map_or(0, |t| t.deco);
                if deco != 0 {
                    way.wl.send(Event::new(deco, 1).u32(mode));
                }
            }
            _ => {}
        }
    }

    pub fn hide_top(&mut self, id: Xid) {
        if self.managed(id) {
            self.set_prop32(id, "WM_STATE", "WM_STATE", &[0, 0]);
        }
        if let Some(way) = &mut self.way {
            way.drop_top(id);
        }
        self.client_list();
    }

    pub fn forget_top(&mut self, id: Xid) {
        if let Some(way) = &mut self.way {
            way.drop_top(id);
        }
        self.drawn.remove(&id);
    }

    pub fn shape_changed(&mut self, id: Xid) {
        self.drawn.insert(id);
        if let Some(t) = self.way.as_mut().and_then(|w| w.tops.get_mut(&id)) {
            t.fresh = true;
            for b in &mut t.buffers {
                b.stale = Some(Rect::new(0, 0, b.w, b.h));
            }
        }
    }

    /// A program wants a place and size for its window; what it gets.
    pub fn ask_top(&mut self, id: Xid, r: Rect) -> Rect {
        let Ok(w) = self.win(id) else { return r };
        let now = Rect::new(w.x, w.y, w.w, w.h);
        let border = w.border;
        if w.mapped && self.managed(id) && self.filled(id) {
            // It has all there is; it is told so.
            self.tell_configure(id, now, border);
            return now;
        }
        r
    }

    /// A top-level window has another place or size.
    pub fn moved_top(&mut self, id: Xid, _resized: bool) {
        self.drawn.insert(id);
        let Ok(w) = self.win(id) else { return };
        let at = (w.x, w.y);
        let Some(t) = self.way.as_mut().and_then(|w| w.tops.get_mut(&id)) else {
            return;
        };
        t.fresh = true;
        if t.popup != 0 && t.at != at {
            self.show_top(id);
        } else {
            self.describe(id);
        }
    }

    /// The program put the pointer elsewhere.
    pub fn warped(&mut self) {
        let hidden = self.pointer_hidden();
        if let Some(way) = &mut self.way {
            way.looks |= hidden;
            way.follow = !way.held();
        }
        self.hold_pointer();
    }

    fn pointer_hidden(&self) -> bool {
        !self.input.hidden.is_empty()
            || matches!(self.cursor_now().as_deref(), Some(Cursor::Image(i, _))
                if i.px.iter().all(|p| p >> 24 == 0))
    }

    /// Has the desktop hold the pointer when the program would.
    fn hold_pointer(&mut self) {
        let hidden = self.pointer_hidden();
        let confine = self.input.grab.as_ref().is_some_and(|g| g.confine != 0);
        let at = (self.input.x, self.input.y);
        let Some(way) = &mut self.way else { return };
        way.looks &= hidden;
        let lock = way.looks || way.follow || hidden && confine;
        let over = way.over;
        let want = over != 0 && way.ids.constraints != 0 && (lock || confine);
        let same = |h: &Hold| want && (h.top, h.confine) == (over, !lock);
        if way.hold.as_ref().is_some_and(same) {
            return;
        }
        if let Some(h) = &way.hold {
            let top = h.top;
            let place = self.place(top);
            if let Some(way) = &mut self.way {
                way.release(Some((at.0 - place.0, at.1 - place.1)));
            }
        }
        let Some(way) = &mut self.way else { return };
        way.rest = (0.0, 0.0);
        if want && let Some(t) = way.tops.get(&over) {
            let id = way.wl.id();
            let e = Event::new(way.ids.constraints, 2 - lock as u16);
            let e = e.u32(id).u32(t.surface).u32(way.ids.pointer);
            // (Everywhere on it, and again whenever it may.)
            way.wl.send(e.u32(0).u32(2));
            way.hold = Some(Hold {
                id,
                confine: !lock,
                top: over,
            });
        }
    }

    pub fn cursor_changed(&mut self) {
        if self.way.is_none() {
            return;
        }
        self.hold_pointer();
        let hidden = self.pointer_hidden();
        let now = self.cursor_now();
        let Some(way) = &mut self.way else { return };
        if way.over == 0 || way.ids.pointer == 0 {
            return;
        }
        let same = match (&way.shown, now.as_deref()) {
            _ if hidden => matches!(way.shown, Shown::Hidden),
            (Shown::Picture(p), Some(Cursor::Image(..))) => {
                now.as_ref().is_some_and(|n| Rc::ptr_eq(p, n))
            }
            (Shown::Shape(s), Some(Cursor::Named(n))) => *s == shape_of(*n),
            (Shown::Shape(s), None) => *s == 1,
            _ => false,
        };
        if same {
            return;
        }
        if hidden {
            let e = Event::new(way.ids.pointer, 0).u32(way.entered);
            way.wl.send(e.u32(0).i32(0).i32(0));
            way.shown = Shown::Hidden;
            return;
        }
        if let (Some(c), Some(Cursor::Image(img, hot))) = (&now, now.as_deref()) {
            if way.picture(img, *hot).is_ok() {
                way.shown = Shown::Picture(c.clone());
            }
            return;
        }
        let shape = match now.as_deref() {
            Some(Cursor::Named(n)) => shape_of(*n),
            _ => 1,
        };
        if way.ids.shape != 0 {
            let e = Event::new(way.ids.shape, 1);
            way.wl.send(e.u32(way.entered).u32(shape));
        } else {
            let (px, hot) = crate::look::shape_image(shape, false);
            let mut img = Image::new(64, 64, 32);
            img.px = px;
            let _ = way.picture(&img, hot);
        }
        way.shown = Shown::Shape(shape);
    }

    // ---- drawing

    /// Shows what was drawn.
    pub fn show(&mut self) {
        let drawn: Vec<Xid> = self.drawn.drain().collect();
        for id in drawn {
            let Ok(w) = self.win(id) else { continue };
            let Some(img) = w.img.clone() else { continue };
            let Some(r) = img.borrow_mut().dirty.take() else {
                continue;
            };
            // Something was drawn over the program's own picture.
            self.undo_direct(id, Some(r));
            let r = img.borrow_mut().dirty.take().unwrap_or(r);
            if !self.damages.is_empty() {
                self.tell_damage(id, r);
            }
            if let Some(t) = self.way.as_mut().and_then(|w| w.tops.get_mut(&id)) {
                t.fresh = true;
                for b in &mut t.buffers {
                    b.stale = Some(b.stale.map_or(r, |s| s.union(&r)));
                }
            }
        }
        let Some(way) = &mut self.way else { return };
        let dead = std::mem::take(&mut *way.dead.borrow_mut());
        for b in dead {
            way.send(b, 0);
        }
        let ready: Vec<Xid> = way
            .tops
            .iter()
            .filter(|(_, t)| t.fresh && t.configured && t.frame == 0)
            .map(|(i, _)| *i)
            .collect();
        for id in ready {
            self.present(id);
        }
        if let Some(way) = &mut self.way
            && way.wl.flush(&[]).is_err()
        {
            way.gone = true;
        }
    }

    fn present(&mut self, id: Xid) {
        let Ok(w) = self.win(id) else { return };
        let Some(img) = w.img.clone() else { return };
        let shape = w.shape.clone().map(|s| s.moved(w.border, w.border));
        let deep = w.depth == 32;
        let img = img.borrow();
        let alpha = deep || shape.is_some();
        let Some(way) = &mut self.way else { return };
        let Some(i) = way.buffer(id, img.w, img.h, alpha) else {
            return; // the desktop has them all; one comes back
        };
        let frame = way.wl.id();
        let Some(t) = way.tops.get_mut(&id) else {
            return;
        };
        t.fresh = false;
        t.frame = frame;
        let b = &mut t.buffers[i];
        let r = b.stale.take().and_then(|r| r.intersect(&img.rect()));
        let r = r.unwrap_or_default();
        let to = b.map.words_mut();
        for y in r.y..r.y + r.h {
            let at = (y * img.w + r.x) as usize;
            let n = r.w as usize;
            to[at..at + n].copy_from_slice(&img.px[at..at + n]);
        }
        if let Some(s) = &shape {
            // Only what is in the shape is there.
            for y in r.y..r.y + r.h {
                let at = (y * img.w) as usize;
                to[at + r.x as usize..at + (r.x + r.w) as usize].fill(0);
            }
            for p in s.within(&r).0 {
                for y in p.y..p.y + p.h {
                    for x in p.x..p.x + p.w {
                        let at = (y * img.w + x) as usize;
                        to[at] = img.px[at] | if deep { 0 } else { 0xff00_0000 };
                    }
                }
            }
        }
        b.busy = true;
        let e = Event::new(t.surface, 1).u32(b.id).i32(0).i32(0);
        way.wl.send(e);
        let r = if r.w > 0 { r } else { Rect::new(0, 0, 1, 1) };
        way.wl
            .send(Event::new(t.surface, 2).i32(r.x).i32(r.y).i32(r.w).i32(r.h));
        way.wl.send(Event::new(t.surface, 3).u32(frame));
        way.wl.send(Event::new(t.surface, 6));
    }

    // ---- the desktop's events

    pub fn timeout(&self) -> i32 {
        let repeat = self.next_repeat();
        // (Now and then in any case: to end when nobody is left.)
        let least = if self.way.is_some() { 5000 } else { -1 };
        let all = [repeat, self.next_flip(), least];
        all.into_iter().filter(|t| *t >= 0).min().unwrap_or(-1)
    }

    pub fn tick(&mut self) {
        self.repeat_keys();
        self.wake();
        self.run_flips();
    }

    /// Reads what the desktop has to tell; false when it went away.
    pub fn read_way(&mut self) -> io::Result<bool> {
        let Some(way) = &mut self.way else {
            return Ok(true);
        };
        if !way.wl.read()? {
            return Ok(false);
        }
        for (obj, op, body) in way.take() {
            self.desktop(obj, op, &mut Args::new(&body));
        }
        let Some(way) = &self.way else {
            return Ok(false);
        };
        let (gone, (w, h)) = (way.gone, way.screen);
        self.resize_screen(w, h);
        Ok(!gone)
    }

    fn desktop(&mut self, obj: u32, op: u16, a: &mut Args) {
        let Some(way) = &mut self.way else { return };
        let had = way.clip.of_others();
        if way.clip.event(&mut way.wl, obj, op, a) {
            if had || way.clip.of_others() {
                self.clipboard_changed();
            }
            return;
        }
        if way.early(obj, op, a) {
            return;
        }
        if obj == way.ids.keyboard {
            return self.keyboard_event(op, a);
        }
        if obj == way.ids.pointer {
            return self.pointer_event(op, a);
        }
        if obj == way.ids.relative {
            return self.mouse_moved(a);
        }
        if way.hold.as_ref().is_some_and(|h| h.id == obj) {
            if op == 0 && way.held() && way.follow {
                // Held now: let go where the program put it.
                way.follow = false;
                self.hold_pointer();
            }
            return;
        }
        if self.returned(obj) {
            return;
        }
        let Some(way) = &mut self.way else { return };
        let find = |t: &Top| {
            [t.xsurface, t.toplevel, t.popup, t.frame, t.surface].contains(&obj)
                || t.buffers.iter().any(|b| b.id == obj)
        };
        let Some((&id, t)) = way.tops.iter_mut().find(|(_, t)| find(t)) else {
            return;
        };
        if obj == t.frame {
            t.frame = 0;
        } else if obj == t.toplevel {
            match op {
                0 => {
                    t.want = Some((a.i32(), a.i32()));
                    let n = a.u32() / 4;
                    t.states = (0..n).map(|_| a.u32()).collect();
                }
                1 => self.close(id),
                _ => {}
            }
        } else if obj == t.popup {
            if op == 1 {
                self.click_away();
            }
        } else if obj == t.xsurface {
            t.configured = true;
            let (want, states) = (t.want.take(), t.states.clone());
            way.wl.send(Event::new(obj, 4).u32(a.u32()));
            if let Some((w, h)) = want {
                self.given(id, w, h, &states);
            }
        } else if let Some(b) = t.buffers.iter_mut().find(|b| b.id == obj) {
            b.busy = false;
        }
    }

    /// The desktop gave a window a size and states.
    fn given(&mut self, id: Xid, w: i32, h: i32, states: &[u32]) {
        let big = states.contains(&1) || states.contains(&2);
        let full = self.has_state(id, FULL);
        let mut s = self.states(id);
        for n in [WIDE, HIGH] {
            s.retain(|x| x != n);
            if big && !full {
                s.push(n.into());
            }
        }
        if !big {
            s.retain(|x| x != FULL);
        }
        if self.managed(id) {
            self.set_states(id, &s);
        }
        let f = self.frame(id);
        let Ok(win) = self.win(id) else { return };
        let b = 2 * win.border;
        let mut r = Rect::new(win.x, win.y, win.w, win.h);
        if w > 0 && h > 0 {
            (r.w, r.h) = ((w + f.w - b).max(1), (h + f.h - b).max(1));
        }
        if big {
            (r.x, r.y) = (-f.x, -f.y);
        }
        let border = win.border;
        self.configure(id, r, border, None);
    }

    /// The user clicked on something that is not the program's: menus
    /// go when they see a click beside them.
    fn click_away(&mut self) {
        let Some(way) = &mut self.way else { return };
        way.over = 0;
        self.point(-1, -1);
        self.button(1, true);
        self.button(1, false);
    }

    fn keyboard_event(&mut self, op: u16, a: &mut Args) {
        let Some(way) = &mut self.way else { return };
        match op {
            0 if !way.wl.fds.is_empty() => {
                let was = crate::layout::now().id;
                crate::layout::from_keymap(way.wl.fds.remove(0));
                if crate::layout::now().id != was {
                    self.tell_new_keys();
                }
            }
            1 => {
                let (serial, surface) = (a.u32(), a.u32());
                way.serial = serial;
                let top = way.tops.iter().find(|(_, t)| t.surface == surface);
                if let Some((&id, _)) = top {
                    self.activate(id);
                }
            }
            2 => {
                if self.input.grab.as_ref().is_some_and(|g| g.win != 0) {
                    self.click_away();
                }
                self.activate(0);
            }
            3 => {
                let (serial, _time, key, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                way.serial = serial;
                if key + 8 <= 255 {
                    self.key(key as u8 + 8, state == 1);
                }
            }
            4 => {
                let (_serial, _down, _latched, locked) = (a.u32(), a.u32(), a.u32(), a.u32());
                let locked = locked as u16 & 0x12;
                if self.input.locked != locked {
                    self.input.locked = locked;
                    self.tell_xkb_state(0, true);
                }
            }
            _ => {}
        }
    }

    /// How far the mouse itself went.
    fn mouse_moved(&mut self, a: &mut Args) {
        let _time = (a.u32(), a.u32());
        let mut part = || a.i32() as f64 / 256.0;
        let ((dx, dy), raw) = ((part(), part()), (part(), part()));
        self.raw_motion(raw.0, raw.1);
        let Some(way) = &mut self.way else { return };
        if !way.held() || way.follow {
            return;
        }
        // The pointer moves only here.
        let (x, y) = (way.rest.0 + dx, way.rest.1 + dy);
        way.rest = (x.fract(), y.fract());
        let over = way.over;
        let keep = self.input.grab.as_ref().map_or(0, |g| g.confine);
        let keep = if keep != 0 { keep } else { over };
        let (left, top) = self.place(keep);
        let Ok(w) = self.win(keep) else { return };
        let (w, h) = (w.w.max(1), w.h.max(1));
        let x = (self.input.x + x as i32).clamp(left, left + w - 1);
        let y = (self.input.y + y as i32).clamp(top, top + h - 1);
        self.point(x, y);
    }

    fn pointer_event(&mut self, op: u16, a: &mut Args) {
        let Some(way) = &mut self.way else { return };
        match op {
            0 | 2 => {
                if op == 0 {
                    way.serial = a.u32();
                    way.entered = way.serial;
                    way.shown = Shown::Unknown;
                    let surface = a.u32();
                    let top = way.tops.iter().find(|(_, t)| t.surface == surface);
                    way.over = top.map_or(0, |t| *t.0);
                } else {
                    let _time = a.u32();
                }
                way.follow = false;
                let relative = way.ids.relative != 0;
                let (x, y) = (a.i32() >> 8, a.i32() >> 8);
                let Ok(w) = self.win(self.way.as_ref().map_or(0, |w| w.over)) else {
                    return;
                };
                let (x, y) = (w.x + x, w.y + y);
                if !relative {
                    self.raw_motion((x - self.input.x) as f64, (y - self.input.y) as f64);
                }
                self.point(x, y);
            }
            1 => {
                way.over = 0;
                way.follow = false;
                self.look_under();
            }
            3 => {
                let (serial, _time, button, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                way.serial = serial;
                let button = match button {
                    0x110 => 1,
                    0x111 => 3,
                    0x112 => 2,
                    b => b.wrapping_sub(0x113).min(15) + 8,
                };
                self.button(button, state == 1);
            }
            4 => {
                let (_time, axis) = (a.u32(), a.u32().min(1) as usize);
                way.wheel[axis] += a.i32() as f64 / 256.0;
                // A notch is 10.
                while let v = self.way.as_ref().map_or(0.0, |w| w.wheel[axis])
                    && v.abs() >= 10.0
                {
                    if let Some(w) = &mut self.way {
                        w.wheel[axis] -= 10.0 * v.signum();
                    }
                    let b = [4, 6][axis] + (v > 0.0) as u32;
                    self.button(b, true);
                    self.button(b, false);
                }
            }
            _ => {}
        }
    }
}
