//! The desktop's side of Windows' windows: one Wayland connection for
//! the program, a surface for each top-level window and each open menu,
//! and what the mouse and keyboard do, put in the queue of the thread
//! whose window it is.

use super::user::{Gui, gui, with_gui};
use super::*;
use crate::clip::Clip;
use crate::segterm::{Wl, memfd};
use crate::sys::{self, POLLIN, PollFd};
use crate::wire::{Args, Event, messages};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// What happened to a window, before it is made into messages.
#[derive(Clone, Copy, Debug)]
pub enum Raw {
    Motion(u64, i32, i32),
    Leave(u64),
    /// Which button (0 left, 1 right, 2 middle), and whether it is down.
    Button(u64, u32, bool),
    /// Lines, down positive; and whether sideways.
    Wheel(u64, f64, bool),
    /// Linux's key code; down; and whether it is held.
    Key(u32, bool, bool),
    Focus(u64, bool),
    Close(u64),
    Size(u64, i32, i32, bool),
    /// The desktop closed a menu.
    Done(u64),
}

/// The pixels and surface of a top-level window or a menu.
pub struct Top {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
    pub dirty: bool,
    pub thread: u32,
    surface: u32,
    xsurface: u32,
    role: u32,
    popup: bool,
    configured: bool,
    want: Option<(i32, i32, bool)>,
    buffer: Option<(sys::Map, i32, i32, u32, u32)>,
    busy: bool,
    frame: u32,
}

impl Top {
    pub fn new(w: i32, h: i32, thread: u32) -> Top {
        let mut t = Top {
            w: 0,
            h: 0,
            px: Vec::new(),
            dirty: false,
            thread,
            surface: 0,
            xsurface: 0,
            role: 0,
            popup: false,
            configured: false,
            want: None,
            buffer: None,
            busy: false,
            frame: 0,
        };
        t.resize(w, h);
        t
    }
    pub fn resize(&mut self, w: i32, h: i32) {
        let (w, h) = (w.clamp(1, 8192), h.clamp(1, 8192));
        let mut px = vec![0xfff0_f0f0; (w * h) as usize];
        for y in 0..h.min(self.h) {
            let (a, b) = ((y * w) as usize, (y * self.w) as usize);
            let n = w.min(self.w) as usize;
            px[a..a + n].copy_from_slice(&self.px[b..b + n]);
        }
        (self.w, self.h, self.px, self.dirty) = (w, h, px, true);
    }
}

pub struct Conn {
    pub wl: Wl,
    registry: u32,
    compositor: u32,
    shm: u32,
    wm: u32,
    seat: u32,
    keyboard: u32,
    pointer: u32,
    sync: u32,
    output: u32,
    pub clip: Clip,
    pub serial: u32,
    pub mods: u32,
    pub screen: (i32, i32),
    /// Which window has the pointer, and the keyboard.
    under: u64,
    with: u64,
    rate: (i32, i32),
    pub held: Option<(u32, Instant)>,
}

fn connect() -> std::io::Result<Conn> {
    let mut c = Conn {
        wl: Wl::connect()?,
        registry: 0,
        compositor: 0,
        shm: 0,
        wm: 0,
        seat: 0,
        keyboard: 0,
        pointer: 0,
        sync: 0,
        output: 0,
        clip: Clip::default(),
        serial: 0,
        mods: 0,
        screen: (1280, 720),
        under: 0,
        with: 0,
        rate: (25, 400),
        held: None,
    };
    c.registry = c.wl.id();
    c.wl.send(Event::new(1, 1).u32(c.registry));
    // Twice: what the first answer names is bound, and says more.
    for _ in 0..2 {
        c.sync = c.wl.id();
        c.wl.send(Event::new(1, 0).u32(c.sync));
        c.wl.flush(&[])?;
        while c.sync != 0 {
            wait(c.wl.sock.as_raw_fd(), 5000);
            if !c.wl.read()? {
                return Err(std::io::Error::other("the desktop went away"));
            }
            for (obj, op, body) in c.take() {
                c.global(obj, op, &mut Args::new(&body));
            }
        }
    }
    if c.compositor == 0 || c.shm == 0 || c.wm == 0 {
        return Err(std::io::Error::other("the desktop lacks a needed global"));
    }
    c.clip.start(&mut c.wl, c.seat);
    Ok(c)
}

fn wait(fd: i32, ms: i32) -> bool {
    let mut p = [PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    }];
    sys::wait(&mut p, ms).is_ok_and(|n| n > 0)
}

/// Connects to the desktop, once; then a thread reads what it says.
pub fn start(g: &mut Gui) -> &mut Conn {
    g.conn.get_or_insert_with(|| {
        let c = match connect() {
            Ok(c) => c,
            Err(e) => stop(&format!("it needs the desktop: {e}")),
        };
        let fd = c.wl.sock.as_raw_fd();
        let read = move || {
            loop {
                wait(fd, -1);
                let on = gui(|g| {
                    let on = matches!(g.conn.as_mut().map(|c| c.wl.read()), Some(Ok(true)));
                    let msgs = g.conn.as_mut().map(|c| c.take()).unwrap_or_default();
                    for (obj, op, body) in msgs {
                        event(g, obj, op, &body);
                    }
                    present(g);
                    on
                });
                sync::changed();
                if !on {
                    crt::flush_all();
                    std::process::exit(1);
                }
            }
        };
        let b = std::thread::Builder::new().stack_size(256 << 10);
        let _ = b.spawn(read);
        c
    })
}

impl Conn {
    fn take(&mut self) -> Vec<(u32, u16, Vec<u8>)> {
        let (msgs, used) = messages(&self.wl.inbuf);
        self.wl.inbuf.drain(..used);
        msgs
    }

    /// Events of the objects there is one of.
    fn global(&mut self, obj: u32, op: u16, a: &mut Args) {
        if obj == self.registry && op == 0 {
            let (name, iface, ver) = (a.u32(), a.string().unwrap_or_default(), a.u32());
            let (slot, max) = match iface.as_str() {
                "wl_compositor" => (&mut self.compositor, 4),
                "wl_shm" => (&mut self.shm, 1),
                "xdg_wm_base" => (&mut self.wm, 2),
                "wl_seat" => (&mut self.seat, 5),
                "wl_data_device_manager" => (&mut self.clip.manager, 3),
                "wl_output" => (&mut self.output, 1),
                _ => return,
            };
            if *slot == 0 {
                *slot = self.wl.id();
                let e = Event::new(self.registry, 0).u32(name).string(&iface);
                self.wl.send(e.u32(ver.min(max)).u32(*slot));
            }
        } else if obj == self.sync && op == 0 {
            self.sync = 0;
        } else if obj == self.seat && op == 0 {
            let caps = a.u32();
            if caps & 2 != 0 && self.keyboard == 0 {
                self.keyboard = self.wl.id();
                self.wl.send(Event::new(self.seat, 1).u32(self.keyboard));
            }
            if caps & 1 != 0 && self.pointer == 0 {
                self.pointer = self.wl.id();
                self.wl.send(Event::new(self.seat, 0).u32(self.pointer));
            }
        } else if obj == self.output && op == 1 {
            let (flags, w, h) = (a.u32(), a.i32(), a.i32());
            if flags & 1 != 0 && w > 0 && h > 0 {
                self.screen = (w, h);
            }
        } else if obj == self.wm && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(self.wm, 3).u32(serial));
        }
    }
}

fn event(g: &mut Gui, obj: u32, op: u16, body: &[u8]) {
    let mut a = Args::new(body);
    let Some(c) = g.conn.as_mut() else { return };
    if c.clip.event(&mut c.wl, obj, op, &mut a) {
        return;
    }
    if obj == 1 {
        if op == 0 {
            let (o, code) = (a.u32(), a.u32());
            eprintln!("segwin: protocol error on {o} ({code}): {:?}", a.string());
        }
        return;
    }
    if obj == c.keyboard {
        return keyboard(g, op, &mut a);
    }
    if obj == c.pointer {
        return pointer(g, op, &mut a);
    }
    let Some((&key, t)) = g.tops.iter_mut().find(|(_, t)| {
        [t.surface, t.xsurface, t.role, t.frame].contains(&obj)
            || t.buffer.as_ref().is_some_and(|b| b.3 == obj)
    }) else {
        return c.global(obj, op, &mut a);
    };
    let mut raw = None;
    if obj == t.frame {
        t.frame = 0;
    } else if obj == t.xsurface && op == 0 {
        let serial = a.u32();
        c.wl.send(Event::new(obj, 4).u32(serial));
        if !t.configured {
            (t.configured, t.dirty) = (true, true);
        }
        if let Some((w, h, big)) = t.want.take() {
            raw = Some(Raw::Size(key, w, h, big));
        }
    } else if obj == t.role && t.popup {
        raw = (op == 1).then_some(Raw::Done(key));
    } else if obj == t.role {
        match op {
            0 => {
                let (w, h, n) = (a.i32(), a.i32(), a.u32() / 4);
                let big = (0..n).any(|_| matches!(a.u32(), 1 | 2));
                if w > 0 && h > 0 {
                    t.want = Some((w, h, big));
                }
            }
            1 => raw = Some(Raw::Close(key)),
            _ => {}
        }
    } else if op == 0 && t.buffer.as_ref().is_some_and(|b| b.3 == obj) {
        t.busy = false;
    }
    if let Some(r) = raw {
        g.queue_raw(key, r);
    }
}

fn key_of(g: &Gui, surface: u32) -> u64 {
    let t = g.tops.iter().find(|(_, t)| t.surface == surface);
    t.map_or(0, |t| *t.0)
}

fn keyboard(g: &mut Gui, op: u16, a: &mut Args) {
    let Some(c) = g.conn.as_mut() else { return };
    let raw = match op {
        0 => {
            if !c.wl.fds.is_empty() {
                crate::layout::from_keymap(c.wl.fds.remove(0));
            }
            return;
        }
        1 | 2 => {
            let (serial, surface) = (a.u32(), a.u32());
            c.serial = serial;
            c.held = None;
            let key = key_of(g, surface);
            if let Some(c) = g.conn.as_mut() {
                c.with = if op == 1 { key } else { 0 };
            }
            return g.queue_raw(key, Raw::Focus(key, op == 1));
        }
        3 => {
            let (serial, _time, code, state) = (a.u32(), a.u32(), a.u32(), a.u32());
            c.serial = serial;
            if state == 1 {
                let delay = Duration::from_millis(c.rate.1.max(0) as u64);
                c.held = (c.rate.0 > 0).then(|| (code, Instant::now() + delay));
            } else if c.held.is_some_and(|(k, _)| k == code) {
                c.held = None;
            }
            Raw::Key(code, state == 1, false)
        }
        4 => {
            let (_serial, dep, latched, locked) = (a.u32(), a.u32(), a.u32(), a.u32());
            c.mods = dep | latched | locked;
            return;
        }
        5 => {
            c.rate = (a.i32(), a.i32());
            return;
        }
        _ => return,
    };
    let key = c.with;
    g.queue_raw(key, raw);
}

/// A held key types again: when next, or 0 now (and it is queued).
pub fn repeat(g: &mut Gui) -> Option<Duration> {
    let c = g.conn.as_mut()?;
    let (code, at) = c.held?;
    let now = Instant::now();
    if at > now {
        return Some(at - now);
    }
    let gap = Duration::from_millis(1000 / c.rate.0.max(1) as u64);
    c.held = Some((code, now + gap));
    let key = c.with;
    g.queue_raw(key, Raw::Key(code, true, true));
    Some(Duration::ZERO)
}

fn pointer(g: &mut Gui, op: u16, a: &mut Args) {
    let Some(c) = g.conn.as_mut() else { return };
    let key = c.under;
    let raw = match op {
        0 => {
            let (_serial, surface) = (a.u32(), a.u32());
            let (x, y) = (a.i32() >> 8, a.i32() >> 8);
            let key = key_of(g, surface);
            if let Some(c) = g.conn.as_mut() {
                c.under = key;
            }
            return g.queue_raw(key, Raw::Motion(key, x, y));
        }
        1 => {
            c.under = 0;
            Raw::Leave(key)
        }
        2 => {
            let _time = a.u32();
            Raw::Motion(key, a.i32() >> 8, a.i32() >> 8)
        }
        3 => {
            let (serial, _time, button, state) = (a.u32(), a.u32(), a.u32(), a.u32());
            c.serial = serial;
            Raw::Button(key, button.wrapping_sub(0x110), state == 1)
        }
        4 => {
            let (_time, axis, v) = (a.u32(), a.u32(), a.i32());
            Raw::Wheel(key, v as f64 / 2560.0, axis == 1)
        }
        _ => return,
    };
    g.queue_raw(key, raw);
}

/// Gives a window its place on the desktop.
pub fn show(g: &mut Gui, key: u64, title: &str, parent: u64, fixed: bool) {
    start(g);
    let above = g.tops.get(&parent).map_or(0, |t| t.role);
    let name = pe::program().path.file_stem();
    let name = name.map_or("segwin".into(), |n| n.to_string_lossy().into_owned());
    let (Some(c), Some(t)) = (g.conn.as_mut(), g.tops.get_mut(&key)) else {
        return;
    };
    let wl = &mut c.wl;
    (t.surface, t.xsurface, t.role) = (wl.id(), wl.id(), wl.id());
    wl.send(Event::new(c.compositor, 0).u32(t.surface));
    wl.send(Event::new(c.wm, 2).u32(t.xsurface).u32(t.surface));
    wl.send(Event::new(t.xsurface, 1).u32(t.role));
    wl.send(Event::new(t.role, 2).string(title));
    wl.send(Event::new(t.role, 3).string(&name));
    if above != 0 {
        wl.send(Event::new(t.role, 1).u32(above));
    }
    if fixed {
        wl.send(Event::new(t.role, 7).i32(t.w).i32(t.h));
        wl.send(Event::new(t.role, 8).i32(t.w).i32(t.h));
    }
    wl.send(Event::new(t.surface, 6));
    let _ = wl.flush(&[]);
}

/// Opens a menu at (`x`, `y`) of the window or menu `parent`.
pub fn popup(g: &mut Gui, key: u64, parent: u64, x: i32, y: i32) {
    start(g);
    let Some(over) = g.tops.get(&parent).map(|t| t.xsurface) else {
        return;
    };
    let (Some(c), Some(t)) = (g.conn.as_mut(), g.tops.get_mut(&key)) else {
        return;
    };
    let wl = &mut c.wl;
    t.popup = true;
    let place = wl.id();
    (t.surface, t.xsurface, t.role) = (wl.id(), wl.id(), wl.id());
    wl.send(Event::new(c.wm, 1).u32(place));
    wl.send(Event::new(place, 1).i32(t.w).i32(t.h));
    wl.send(Event::new(place, 2).i32(x).i32(y).i32(1).i32(1));
    wl.send(Event::new(place, 3).u32(5)); // its top left corner
    wl.send(Event::new(place, 4).u32(8)); // down and to the right
    wl.send(Event::new(place, 5).u32(3)); // moved to stay on the screen
    wl.send(Event::new(c.compositor, 0).u32(t.surface));
    wl.send(Event::new(c.wm, 2).u32(t.xsurface).u32(t.surface));
    wl.send(Event::new(t.xsurface, 2).u32(t.role).u32(over).u32(place));
    if c.seat != 0 && c.serial != 0 {
        wl.send(Event::new(t.role, 1).u32(c.seat).u32(c.serial));
    }
    wl.send(Event::new(place, 0));
    wl.send(Event::new(t.surface, 6));
    let _ = wl.flush(&[]);
}

/// Takes a window off the desktop; its pixels stay.
pub fn hide(g: &mut Gui, key: u64) {
    let (Some(c), Some(t)) = (g.conn.as_mut(), g.tops.get_mut(&key)) else {
        return;
    };
    if t.surface == 0 {
        return;
    }
    let wl = &mut c.wl;
    wl.send(Event::new(t.role, 0));
    wl.send(Event::new(t.xsurface, 0));
    wl.send(Event::new(t.surface, 0));
    if let Some((_, _, _, buffer, pool)) = t.buffer.take() {
        wl.send(Event::new(buffer, 0));
        wl.send(Event::new(pool, 1));
    }
    (t.surface, t.xsurface, t.role, t.frame) = (0, 0, 0, 0);
    (t.configured, t.busy, t.popup) = (false, false, false);
    if c.under == key {
        c.under = 0;
    }
    if c.with == key {
        c.with = 0;
    }
    let _ = wl.flush(&[]);
}

pub fn set_title(g: &mut Gui, key: u64, title: &str) {
    if let (Some(c), Some(t)) = (g.conn.as_mut(), g.tops.get(&key))
        && t.role != 0
        && !t.popup
    {
        c.wl.send(Event::new(t.role, 2).string(title));
        let _ = c.wl.flush(&[]);
    }
}

/// Maximised (9 and 10) or minimised (13): the desktop does it.
pub fn state(g: &mut Gui, key: u64, op: u16) {
    if let (Some(c), Some(t)) = (g.conn.as_mut(), g.tops.get(&key))
        && t.role != 0
        && !t.popup
    {
        c.wl.send(Event::new(t.role, op));
        let _ = c.wl.flush(&[]);
    }
}

/// Shows what was drawn, in every window that is ready for it.
pub fn present(g: &mut Gui) {
    let Some(c) = g.conn.as_mut() else { return };
    for t in g.tops.values_mut() {
        if !t.dirty || !t.configured || t.busy || t.frame != 0 || t.surface == 0 {
            continue;
        }
        let (w, h) = (t.w, t.h);
        if t.buffer.as_ref().is_none_or(|b| (b.1, b.2) != (w, h)) {
            if let Some((_, _, _, buffer, pool)) = t.buffer.take() {
                c.wl.send(Event::new(buffer, 0));
                c.wl.send(Event::new(pool, 1));
            }
            let len = (w * h * 4) as usize;
            let Ok(fd) = memfd(len) else { continue };
            let Ok(map) = sys::Map::new(fd, len, 0, true) else {
                sys::close_fd(fd);
                continue;
            };
            let (pool, buffer) = (c.wl.id(), c.wl.id());
            c.wl.send(Event::new(c.shm, 0).u32(pool).i32(len as i32));
            let _ = c.wl.flush(&[fd]);
            sys::close_fd(fd);
            let e = Event::new(pool, 0).u32(buffer).i32(0).i32(w).i32(h);
            c.wl.send(e.i32(w * 4).u32(1));
            t.buffer = Some((map, w, h, buffer, pool));
        }
        let Some((map, .., buffer, _)) = &mut t.buffer else {
            continue;
        };
        map.words_mut()[..t.px.len()].copy_from_slice(&t.px);
        t.frame = c.wl.id();
        let s = t.surface;
        c.wl.send(Event::new(s, 1).u32(*buffer).i32(0).i32(0));
        c.wl.send(Event::new(s, 2).i32(0).i32(0).i32(w).i32(h));
        c.wl.send(Event::new(s, 3).u32(t.frame));
        c.wl.send(Event::new(s, 6));
        (t.busy, t.dirty) = (true, false);
    }
    let _ = c.wl.flush(&[]);
}

/// Whether a window can be shown at all here.
pub fn possible() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || with_gui(|g| g.conn.is_some()).unwrap_or(false)
}
