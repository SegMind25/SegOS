//! user32: windows, messages, input, painting.

use super::gdi::{self, Bitmap, Dc, Faces, Object, Region, Target, union, within, without};
use super::menu::Menu;
use super::sync::{Waitable, lock, wait};
use super::way::{self, Conn, Raw, Top};
use super::*;
use crate::gfx::Rect;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const WM_CREATE: u32 = 1;
pub const WM_DESTROY: u32 = 2;
pub const WM_SIZE: u32 = 5;
pub const WM_SETFOCUS: u32 = 7;
pub const WM_KILLFOCUS: u32 = 8;
pub const WM_ENABLE: u32 = 0xa;
pub const WM_SETTEXT: u32 = 0xc;
pub const WM_GETTEXT: u32 = 0xd;
pub const WM_GETTEXTLENGTH: u32 = 0xe;
pub const WM_PAINT: u32 = 0xf;
pub const WM_CLOSE: u32 = 0x10;
pub const WM_QUIT: u32 = 0x12;
pub const WM_ERASEBKGND: u32 = 0x14;
pub const WM_SETFONT: u32 = 0x30;
pub const WM_GETFONT: u32 = 0x31;
pub const WM_NOTIFY: u32 = 0x4e;
pub const WM_NCCREATE: u32 = 0x81;
pub const WM_NCDESTROY: u32 = 0x82;
pub const WM_GETDLGCODE: u32 = 0x87;
pub const WM_KEYDOWN: u32 = 0x100;
pub const WM_KEYUP: u32 = 0x101;
pub const WM_CHAR: u32 = 0x102;
pub const WM_SYSKEYDOWN: u32 = 0x104;
pub const WM_SYSCHAR: u32 = 0x106;
pub const WM_INITDIALOG: u32 = 0x110;
pub const WM_COMMAND: u32 = 0x111;
pub const WM_SYSCOMMAND: u32 = 0x112;
pub const WM_TIMER: u32 = 0x113;
pub const WM_HSCROLL: u32 = 0x114;
pub const WM_VSCROLL: u32 = 0x115;
pub const WM_MOUSEMOVE: u32 = 0x200;
pub const WM_LBUTTONDOWN: u32 = 0x201;
pub const WM_LBUTTONUP: u32 = 0x202;
pub const WM_LBUTTONDBLCLK: u32 = 0x203;
pub const WM_MOUSEWHEEL: u32 = 0x20a;
pub const WM_CAPTURECHANGED: u32 = 0x215;
pub const WM_MOUSELEAVE: u32 = 0x2a3;

pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_DISABLED: u32 = 0x0800_0000;
pub const WS_BORDER: u32 = 0x0080_0000;
pub const WS_VSCROLL: u32 = 0x0020_0000;
pub const WS_HSCROLL: u32 = 0x0010_0000;

/// How wide a scroll bar is, and how high a menu bar.
pub const BAR: i32 = 16;
pub const MENU: i32 = 23;

pub type Proc = unsafe extern "win64" fn(u64, u32, u64, i64) -> i64;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Msg {
    pub window: u64,
    pub id: u32,
    pub w: u64,
    pub l: i64,
    pub time: u32,
    pub at: (i32, i32),
}

#[derive(Clone)]
pub struct Class {
    pub name: String,
    pub style: u32,
    pub proc: u64,
    pub extra: usize,
    pub brush: u64,
    pub menu: u64,
    pub icon: u64,
    pub cursor: u64,
    pub instance: u64,
    pub wide: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Scroll {
    pub min: i32,
    pub max: i32,
    pub page: i32,
    pub pos: i32,
    pub track: i32,
}

pub struct Win {
    pub class: Class,
    pub proc: u64,
    pub wide: bool,
    pub parent: u64,
    pub owner: u64,
    pub style: u32,
    pub ex: u32,
    pub id: u64,
    pub menu: u64,
    /// In the parent's client area; a top-level window's on the screen.
    pub rect: Rect,
    pub text: String,
    pub data: i64,
    pub extra: Vec<u8>,
    pub thread: u32,
    pub children: Vec<u64>,
    pub dirty: Option<Rect>,
    pub erase: bool,
    pub edge: bool,
    pub scroll: [Scroll; 2],
    pub font: u64,
    pub props: HashMap<String, u64>,
    pub instance: u64,
    /// The window that had the keyboard while this one was the active one.
    pub last_focus: u64,
    /// It wants WM_MOUSELEAVE.
    pub leave: bool,
    pub big: bool,
    /// A dialog's, once it is ended.
    pub result: Option<i64>,
}

struct Timer {
    window: u64,
    id: u64,
    every: Duration,
    due: Instant,
    f: u64,
}

struct Sent {
    msg: Msg,
    wide: bool,
    answer: Arc<Mutex<Option<i64>>>,
}

struct Queue {
    msgs: VecDeque<Msg>,
    raws: VecDeque<Raw>,
    sent: VecDeque<Sent>,
    quit: Option<i32>,
    timers: Vec<Timer>,
    wake: Arc<Waitable>,
}

#[derive(Clone)]
pub struct Icon {
    pub w: i32,
    pub h: i32,
    /// Premultiplied.
    pub px: Vec<u32>,
    pub hot: (i32, i32),
}

#[derive(Default)]
pub struct Caret {
    pub window: u64,
    pub size: (i32, i32),
    pub at: (i32, i32),
    pub hidden: i32,
    pub drawn: bool,
}

pub struct Gui {
    pub wins: HashMap<u64, Win>,
    pub tops: HashMap<u64, Top>,
    pub classes: HashMap<String, Class>,
    pub atoms: Vec<String>,
    pub objects: HashMap<u64, Object>,
    pub next_object: u64,
    pub dcs: HashMap<u64, Dc>,
    pub faces: Faces,
    /// The top-level windows, the front one last.
    pub order: Vec<u64>,
    pub focus: u64,
    pub active: u64,
    pub capture: u64,
    hover: u64,
    pub keys: [u8; 256],
    /// Where the mouse is: a top-level window and a place on it.
    pub mouse: (u64, i32, i32),
    last_click: Option<(Instant, u64, u32, i32, i32)>,
    queues: HashMap<u32, Queue>,
    pub menus: HashMap<u64, Menu>,
    pub icons: HashMap<u64, Icon>,
    pub conn: Option<Conn>,
    pub caret: Caret,
    pub next: u64,
    one: u64,
}

// (The mapped pixels are the connection's own.)
unsafe impl Send for Gui {}

static GUI: Mutex<Option<Gui>> = Mutex::new(None);

/// Works on all of it. Never calls the program from in there.
pub fn gui<R>(f: impl FnOnce(&mut Gui) -> R) -> R {
    let mut g = lock(&GUI);
    f(g.get_or_insert_with(Gui::new))
}

pub fn with_gui<R>(f: impl FnOnce(&mut Gui) -> R) -> Option<R> {
    lock(&GUI).as_mut().map(f)
}

pub fn screen() -> (i32, i32) {
    with_gui(|g| g.conn.as_ref().map(|c| c.screen))
        .flatten()
        .unwrap_or((1280, 720))
}

fn me() -> u32 {
    sync::thread_id()
}

impl Gui {
    fn new() -> Gui {
        let mut g = Gui {
            wins: HashMap::new(),
            tops: HashMap::new(),
            classes: HashMap::new(),
            atoms: Vec::new(),
            objects: HashMap::new(),
            next_object: 0,
            dcs: HashMap::new(),
            faces: Faces::new(),
            order: Vec::new(),
            focus: 0,
            active: 0,
            capture: 0,
            hover: 0,
            keys: [0; 256],
            mouse: (0, 0, 0),
            last_click: None,
            queues: HashMap::new(),
            menus: HashMap::new(),
            icons: HashMap::new(),
            conn: None,
            caret: Caret::default(),
            next: 0x1_0010,
            one: 0,
        };
        for c in controls::classes() {
            g.classes.insert(c.name.to_lowercase(), c);
        }
        g
    }

    pub fn handle(&mut self) -> u64 {
        self.next += 2;
        self.next
    }
    pub fn new_dc(&mut self, d: Dc) -> u64 {
        let h = self.handle() | 0x1000_0000;
        self.dcs.insert(h, d);
        h
    }
    /// The bitmap every new memory DC has: one black pixel.
    pub fn one_pixel(&mut self) -> u64 {
        if self.one == 0 {
            self.one = self.add(Object::Bitmap(Bitmap {
                w: 1,
                h: 1,
                px: vec![0xff00_0000],
                mono: true,
                dib: None,
            }));
        }
        self.one
    }

    fn queue(&mut self, thread: u32) -> &mut Queue {
        self.queues.entry(thread).or_insert_with(|| Queue {
            msgs: VecDeque::new(),
            raws: VecDeque::new(),
            sent: VecDeque::new(),
            quit: None,
            timers: Vec::new(),
            wake: Waitable::new(
                sync::State::Event {
                    set: false,
                    manual: false,
                },
                0,
            ),
        })
    }

    fn wake(&mut self, thread: u32) {
        let w = self.queue(thread).wake.clone();
        if let sync::State::Event { set, .. } = &mut *lock(&w.state) {
            *set = true;
        }
        sync::changed();
    }

    pub fn queue_raw(&mut self, key: u64, r: Raw) {
        let Some(t) = self.tops.get(&key).map(|t| t.thread) else {
            return;
        };
        let q = self.queue(t);
        // Only where the mouse went last matters.
        if let (Raw::Motion(k, ..), Some(Raw::Motion(j, ..))) = (r, q.raws.back())
            && k == *j
        {
            q.raws.pop_back();
        }
        q.raws.push_back(r);
        self.wake(t);
    }

    pub fn post(&mut self, window: u64, id: u32, w: u64, l: i64) -> bool {
        let Some(t) = self.wins.get(&window).map(|w| w.thread) else {
            return false;
        };
        let m = self.message(window, id, w, l);
        self.queue(t).msgs.push_back(m);
        self.wake(t);
        true
    }

    fn message(&self, window: u64, id: u32, w: u64, l: i64) -> Msg {
        Msg {
            window,
            id,
            w,
            l,
            time: (kernel::times().0 / 10_000) as u32,
            at: self.cursor(),
        }
    }

    /// Where the mouse is on the screen, as far as is known.
    pub fn cursor(&self) -> (i32, i32) {
        let (t, x, y) = self.mouse;
        let r = self.wins.get(&t).map_or(Rect::new(0, 0, 0, 0), |w| w.rect);
        (r.x + x, r.y + y)
    }

    /// The top-level window `h` is in.
    pub fn top_of(&self, mut h: u64) -> u64 {
        while let Some(w) = self.wins.get(&h)
            && w.style & WS_CHILD != 0
            && w.parent != 0
        {
            h = w.parent;
        }
        h
    }

    /// What is around the client area: left, top, right, bottom.
    fn edges(&self, w: &Win) -> [i32; 4] {
        let child = w.style & WS_CHILD != 0;
        let b = match () {
            _ if !child => 0,
            _ if w.ex & 0x200 != 0 => 2,
            _ if w.style & WS_BORDER != 0 || w.ex & 0x2_0000 != 0 => 1,
            _ => 0,
        };
        let menu = if !child && w.menu != 0 { MENU } else { 0 };
        let v = if w.style & WS_VSCROLL != 0 { BAR } else { 0 };
        let h = if w.style & WS_HSCROLL != 0 { BAR } else { 0 };
        [b, b + menu, b + v, b + h]
    }

    /// A window on its top-level window's pixels: all of it, or what is
    /// the program's to draw on.
    pub fn place(&self, h: u64, client: bool) -> Rect {
        let Some(w) = self.wins.get(&h) else {
            return Rect::new(0, 0, 0, 0);
        };
        let mut r = if w.style & WS_CHILD != 0 && w.parent != 0 {
            let p = self.place(w.parent, true);
            Rect::new(p.x + w.rect.x, p.y + w.rect.y, w.rect.w, w.rect.h)
        } else {
            Rect::new(0, 0, w.rect.w, w.rect.h)
        };
        if client {
            let e = self.edges(w);
            r = Rect::new(
                r.x + e[0],
                r.y + e[1],
                (r.w - e[0] - e[2]).max(0),
                (r.h - e[1] - e[3]).max(0),
            );
        }
        r
    }

    /// What of a window can be seen, on its top-level window's pixels.
    fn visible(&self, h: u64, client: bool, whole: bool) -> Region {
        let mut a = vec![self.place(h, client)];
        if client && !whole {
            for c in &self.wins[&h].children {
                let w = &self.wins[c];
                if w.style & WS_VISIBLE != 0 && !controls::glass(w) {
                    a = without(a, &self.place(*c, false));
                }
            }
        }
        let mut at = h;
        while let Some(w) = self.wins.get(&at) {
            if w.style & WS_VISIBLE == 0 {
                return Vec::new();
            }
            if w.style & WS_CHILD == 0 || w.parent == 0 {
                break;
            }
            let p = w.parent;
            a = within(&a, &vec![self.place(p, true)]);
            if w.style & 0x0400_0000 != 0 {
                // WS_CLIPSIBLINGS: those in front.
                for s in self.wins[&p].children.iter().take_while(|&&s| s != at) {
                    if self.wins[s].style & WS_VISIBLE != 0 && !controls::glass(&self.wins[s]) {
                        a = without(a, &self.place(*s, false));
                    }
                }
            }
            at = p;
        }
        a
    }

    pub fn window_dc(&mut self, h: u64, client: bool, whole: bool) -> u64 {
        if !self.wins.contains_key(&h) {
            return 0;
        }
        let r = self.place(h, client);
        let area = self.visible(h, client, whole);
        let t = self.top_of(h);
        let mut d = Dc::new(Target::Window(t), h, (r.x, r.y), area);
        d.font = gdi::stock(13);
        if !whole || !client {
            d.follows = Some(client);
        }
        self.new_dc(d)
    }

    /// The windows lie differently now: what may be drawn on, too.
    fn relaid(&mut self) {
        let list: Vec<_> = self
            .dcs
            .iter()
            .filter_map(|(k, d)| Some((*k, d.window, d.follows?)))
            .collect();
        for (k, h, client) in list {
            if self.wins.contains_key(&h) {
                let r = self.place(h, client);
                let area = self.visible(h, client, !client);
                let top = self.top_of(h);
                let d = self.dcs.get_mut(&k).unwrap();
                (d.at, d.visible, d.target) = ((r.x, r.y), area, Target::Window(top));
            }
        }
    }

    pub fn dirty(&mut self, h: u64, r: Option<Rect>, erase: bool) {
        let c = self.place(h, true);
        let all = Rect::new(0, 0, c.w, c.h);
        let Some(w) = self.wins.get_mut(&h) else {
            return;
        };
        let Some(r) = r.unwrap_or(all).intersect(&all) else {
            return;
        };
        w.dirty = Some(w.dirty.map_or(r, |d| union(&d, &r)));
        w.erase |= erase;
        let t = w.thread;
        // What lies on it like glass is drawn again after it.
        for c in w.children.clone() {
            let k = &self.wins[&c];
            if controls::glass(k) && k.style & WS_VISIBLE != 0 && k.rect.intersect(&r).is_some() {
                self.dirty(c, None, false);
            }
        }
        if t != me() {
            self.wake(t);
        }
    }

    pub fn dirty_all(&mut self, h: u64) {
        self.dirty(h, None, true);
        if let Some(w) = self.wins.get_mut(&h) {
            w.edge = true;
            for c in w.children.clone() {
                self.dirty_all(c);
            }
        }
    }

    /// The window at a place of a top-level one, and whether that place
    /// is in its client area.
    fn hit(&self, top: u64, x: i32, y: i32) -> (u64, bool) {
        let mut at = top;
        'down: loop {
            if !self.place(at, true).contains(x, y) {
                return (at, false);
            }
            let Some(w) = self.wins.get(&at) else {
                return (at, true);
            };
            for c in &w.children {
                let cw = &self.wins[c];
                if cw.style & (WS_VISIBLE | WS_DISABLED) == WS_VISIBLE
                    && self.place(*c, false).contains(x, y)
                    && !controls::see_through(cw)
                {
                    at = *c;
                    continue 'down;
                }
            }
            return (at, true);
        }
    }

    fn title(&self, h: u64) -> String {
        self.wins.get(&h).map_or(String::new(), |w| w.text.clone())
    }

    pub fn shown(&self, h: u64) -> bool {
        let mut at = h;
        while let Some(w) = self.wins.get(&at) {
            if w.style & WS_VISIBLE == 0 {
                return false;
            }
            if w.style & WS_CHILD == 0 {
                return true;
            }
            at = w.parent;
        }
        false
    }
}

/// Which messages carry text, and how it goes.
#[derive(PartialEq)]
enum Text {
    None,
    /// `l` is a string given.
    In,
    /// `l` is room for a string; `w` says how much, or nothing does.
    Out,
}

fn text_of(id: u32) -> Text {
    match id {
        WM_SETTEXT | 0xc2 | 0x180 | 0x181 | 0x18c | 0x18f | 0x1a2 | 0x143 | 0x14a | 0x14c
        | 0x14d | 0x158 => Text::In,
        WM_GETTEXT | 0x189 | 0x148 => Text::Out,
        _ => Text::None,
    }
}

/// Calls a window procedure, with text as that wants it.
pub unsafe fn call(proc: u64, to_wide: bool, wide_: bool, h: u64, id: u32, w: u64, l: i64) -> i64 {
    if proc == 0 {
        return 0;
    }
    let f: Proc = std::mem::transmute(proc);
    if to_wide == wide_ || l == 0 {
        return f(h, id, w, l);
    }
    if id == WM_CREATE || id == WM_NCCREATE {
        // CREATESTRUCT has two strings.
        let mut c = *(l as *const [u64; 10]);
        let mut keep: Vec<Vec<u8>> = Vec::new();
        for i in [7, 8] {
            if c[i] >= 65536 {
                keep.push(other(c[i], to_wide));
                c[i] = keep[keep.len() - 1].as_ptr() as u64;
            }
        }
        return f(h, id, w, c.as_ptr() as i64);
    }
    if id == 0xc4 && !wide_ {
        // EM_GETLINE: the room is in the first two bytes, and no end is put.
        let room = *(l as *const u16) as usize;
        let mut b = vec![0u16; room.max(1) + 1];
        b[0] = room as u16;
        let n = f(h, id, w, b.as_mut_ptr() as i64).max(0) as usize;
        let s = String::from_utf16_lossy(&b[..n]);
        let n = s.len().min(room);
        std::ptr::copy_nonoverlapping(s.as_ptr(), l as *mut u8, n);
        return n as i64;
    }
    match text_of(id) {
        _ if id != WM_SETTEXT && id != WM_GETTEXT && controls::raw_items(h) => f(h, id, w, l),
        Text::In if l as u64 >= 65536 => {
            let s = other(l as u64, to_wide);
            f(h, id, w, s.as_ptr() as i64)
        }
        Text::Out => {
            let room = if id == WM_GETTEXT {
                w as usize
            } else {
                1 << 16
            };
            let mut b = vec![0u16; 1 << 16];
            let r = f(
                h,
                id,
                if id == WM_GETTEXT { 65535 } else { w },
                b.as_mut_ptr() as i64,
            );
            if r < 0 || room == 0 {
                return r;
            }
            if to_wide {
                let s = wide(b.as_ptr());
                let n = s.len().min(room - 1);
                put_bytes(&s.as_bytes()[..n], l as *mut u8, room);
                n as i64
            } else {
                cut_wide(&narrow(b.as_ptr() as *const u8), l as *mut u16, room) as i64
            }
        }
        _ => f(h, id, w, l),
    }
}

/// The string at `p` in the other kind of text.
unsafe fn other(p: u64, to_wide: bool) -> Vec<u8> {
    if to_wide {
        let w = utf16(&narrow(p as _));
        w.iter().flat_map(|c| c.to_ne_bytes()).collect()
    } else {
        [wide(p as _).as_bytes(), &[0]].concat()
    }
}

pub unsafe fn send_as(h: u64, id: u32, w: u64, l: i64, wide_: bool) -> i64 {
    let Some((proc, to_wide, thread)) = gui(|g| {
        let w = g.wins.get(&h)?;
        Some((w.proc, w.wide, w.thread))
    }) else {
        set_error(1400);
        return 0;
    };
    if thread == me() {
        return call(proc, to_wide, wide_, h, id, w, l);
    }
    // Another thread's window: that thread calls it, and this one waits
    // (and answers what is sent to it meanwhile).
    let answer = Arc::new(Mutex::new(None));
    gui(|g| {
        let msg = g.message(h, id, w, l);
        g.queue(thread).sent.push_back(Sent {
            msg,
            wide: wide_,
            answer: answer.clone(),
        });
        g.wake(thread);
        g.queue(me());
    });
    loop {
        if let Some(r) = *lock(&answer) {
            return r;
        }
        answer_sent();
        let mine = gui(|g| g.queue(me()).wake.clone());
        wait(&[mine], false, 5);
        if !gui(|g| g.wins.contains_key(&h)) {
            return 0;
        }
    }
}

pub fn send(h: u64, id: u32, w: u64, l: i64) -> i64 {
    unsafe { send_as(h, id, w, l, true) }
}

pub fn send_text(h: u64, id: u32, w: u64, s: &str) -> i64 {
    let s = utf16(s);
    send(h, id, w, s.as_ptr() as i64)
}

unsafe fn answer_sent() {
    while let Some(s) = gui(|g| g.queue(me()).sent.pop_front()) {
        let m = s.msg;
        let r = send_as(m.window, m.id, m.w, m.l, s.wide);
        *lock(&s.answer) = Some(r);
        sync::changed();
    }
}

/// Windows' virtual key for Linux's key code.
fn virtual_key(code: u32) -> u32 {
    const LETTERS: &[u8] = b"QWERTYUIOP\0\0\0\0ASDFGHJKL\0\0\0\0\0ZXCVBNM";
    match code {
        1 => 0x1b,
        2..=10 => 0x31 + code - 2,
        11 => 0x30,
        12 => 0xbd,
        13 => 0xbb,
        14 => 8,
        15 => 9,
        26 => 0xdb,
        27 => 0xdd,
        28 | 96 => 0xd,
        29 | 97 => 0x11,
        39 => 0xba,
        40 => 0xde,
        41 => 0xc0,
        42 | 54 => 0x10,
        43 => 0xdc,
        16..=50 => LETTERS[code as usize - 16] as u32,
        51 => 0xbc,
        52 => 0xbe,
        53 => 0xbf,
        55 => 0x6a,
        56 | 100 => 0x12,
        57 => 0x20,
        58 => 0x14,
        59..=68 => 0x70 + code - 59,
        69 => 0x90,
        70 => 0x91,
        71..=73 => 0x67 + code - 71,
        74 => 0x6d,
        75..=77 => 0x64 + code - 75,
        78 => 0x6b,
        79..=81 => 0x61 + code - 79,
        82 => 0x60,
        83 => 0x6e,
        86 => 0xe2,
        87 | 88 => 0x7a + code - 87,
        98 => 0x6f,
        99 => 0x2c,
        102 => 0x24,
        103 => 0x26,
        104 => 0x21,
        105 => 0x25,
        106 => 0x27,
        107 => 0x23,
        108 => 0x28,
        109 => 0x22,
        110 => 0x2d,
        111 => 0x2e,
        119 => 0x13,
        125 | 126 => 0x5b + code - 125,
        127 => 0x5d,
        _ => 0,
    }
}

/// The character a key types, with the modifiers' mask of Wayland's.
fn typed(code: u32, mods: u32) -> Option<u16> {
    let b = crate::segterm::key_bytes(code, mods & 0x97, false);
    match (code, &b[..]) {
        (14, _) => Some(if mods & 4 != 0 { 0x7f } else { 8 }),
        (28 | 96, _) => Some(13),
        (_, [b]) if *b != 0x7f => Some(*b as u16),
        (_, [_, ..]) if b[0] >= 0x80 => {
            let c = std::str::from_utf8(&b).ok()?.chars().next()?;
            u16::try_from(c as u32).ok()
        }
        _ => None,
    }
}

fn mouse_flags(g: &Gui) -> u64 {
    let k = |v: usize, f: u64| if g.keys[v] & 0x80 != 0 { f } else { 0 };
    k(1, 1) | k(2, 2) | k(4, 0x10) | k(0x10, 4) | k(0x11, 8)
}

pub fn pack(x: i32, y: i32) -> i64 {
    ((y as u32) << 16 | x as u32 & 0xffff) as i64
}

/// Makes a message (or a call) of what the mouse or keyboard did.
unsafe fn translate(r: Raw) {
    match r {
        Raw::Motion(top, x, y) => {
            let (h, inside, flags, old) = gui(|g| {
                g.mouse = (top, x, y);
                let (h, inside) = match g.capture {
                    0 => g.hit(top, x, y),
                    c => (c, true),
                };
                let old = std::mem::replace(&mut g.hover, h);
                let left = old != h
                    && g.wins
                        .get_mut(&old)
                        .is_some_and(|w| std::mem::take(&mut w.leave));
                (h, inside, mouse_flags(g), if left { old } else { 0 })
            });
            if old != 0 {
                gui(|g| g.post(old, WM_MOUSELEAVE, 0, 0));
            }
            if inside {
                send(h, 0x20, h, 1 | (WM_MOUSEMOVE as i64) << 16);
                gui(|g| {
                    let c = g.place(h, true);
                    let (x, y) = place_on(g, h, top, x, y, c);
                    g.post(h, WM_MOUSEMOVE, flags, pack(x, y))
                });
            }
        }
        Raw::Leave(_) => gui(|g| {
            let h = std::mem::take(&mut g.hover);
            if g.capture == 0
                && g.wins
                    .get_mut(&h)
                    .is_some_and(|w| std::mem::take(&mut w.leave))
            {
                g.post(h, WM_MOUSELEAVE, 0, 0);
            }
        }),
        Raw::Button(top, b, down) => button(top, b, down),
        Raw::Wheel(top, by, side) => gui(|g| {
            let (_, x, y) = g.mouse;
            let h = if g.focus != 0 && g.top_of(g.focus) == top && !side {
                // To what is under the mouse, as Windows has done since 10.
                g.hit(top, x, y).0
            } else {
                g.hit(top, x, y).0
            };
            let at = g.cursor();
            let turn = (-by * 40.0) as i32 as u32;
            let w = (turn << 16) as u64 | mouse_flags(g);
            g.post(
                h,
                if side { 0x20e } else { WM_MOUSEWHEEL },
                w,
                pack(at.0, at.1),
            );
        }),
        Raw::Key(88, true, _) if std::env::var_os("SEGWIN_DEBUG").is_some() => gui(|g| {
            // F12: the windows and their places, for finding faults.
            fn list(g: &Gui, h: u64, d: usize) {
                let w = &g.wins[&h];
                let r = w.rect;
                let on = w.style & WS_VISIBLE != 0;
                eprintln!(
                    "{:d$}{h:#x} {} {:?} {},{} {}x{} {on} {:#x}",
                    "", w.class.name, w.text, r.x, r.y, r.w, r.h, w.style
                );
                w.children.iter().for_each(|&c| list(g, c, d + 2));
            }
            let mut v: Vec<u64> = g
                .wins
                .iter()
                .filter(|w| w.1.style & WS_CHILD == 0)
                .map(|w| *w.0)
                .collect();
            v.sort();
            v.into_iter().for_each(|h| list(g, h, 0));
        }),
        Raw::Key(code, down, held) => {
            let vk = virtual_key(code);
            gui(|g| {
                if vk == 0 {
                    return;
                }
                let was = g.keys[vk as usize];
                g.keys[vk as usize] = if down {
                    0x80 | (was ^ !held as u8) & 1
                } else {
                    was & 1
                };
                let alt = g.keys[0x12] & 0x80 != 0 && g.keys[0x11] & 0x80 == 0;
                let id = match (alt || vk == 0x12 || vk == 0x79, down) {
                    (false, true) => WM_KEYDOWN,
                    (false, false) => WM_KEYUP,
                    (true, true) => WM_SYSKEYDOWN,
                    (true, false) => WM_SYSKEYDOWN + 1,
                };
                let far = matches!(code, 96..=111 | 125..=127) as i64;
                let mut l = 1 | (code as i64) << 16 | far << 24 | (alt as i64) << 29;
                if held {
                    l |= 1 << 30;
                }
                if !down {
                    l |= 0xc000_0000;
                }
                let to = if g.focus != 0 { g.focus } else { g.active };
                g.post(to, id, vk as u64, l);
            });
        }
        Raw::Focus(top, on) => {
            if on {
                activate(top);
            } else {
                let (f, a) = gui(|g| {
                    g.keys = g.keys.map(|k| k & 1);
                    let f = std::mem::take(&mut g.focus);
                    if let Some(w) = g.wins.get_mut(&top) {
                        w.last_focus = f;
                    }
                    (f, std::mem::take(&mut g.active))
                });
                if f != 0 {
                    send(f, WM_KILLFOCUS, 0, 0);
                }
                if a != 0 {
                    send(a, 6, 0, 0);
                    send(a, 0x1c, 0, 0);
                }
            }
        }
        Raw::Close(top) => {
            if gui(|g| g.wins.get(&top).is_some_and(|w| w.style & WS_DISABLED == 0)) {
                gui(|g| g.post(top, WM_SYSCOMMAND, 0xf060, 0));
            }
        }
        Raw::Size(top, w, h, big) => {
            let same = gui(|g| {
                let Some(win) = g.wins.get_mut(&top) else {
                    return true;
                };
                let was = std::mem::replace(&mut win.big, big);
                was == big && (win.rect.w, win.rect.h) == (w, h)
            });
            if !same {
                move_to(top, None, Some((w, h)), true);
            }
        }
        Raw::Done(key) => menu::closed(key),
    }
}

/// A place on one top-level window, in another's window (which has the
/// mouse to itself).
fn place_on(g: &Gui, h: u64, top: u64, x: i32, y: i32, c: Rect) -> (i32, i32) {
    let own = g.top_of(h);
    let (mut dx, mut dy) = (0, 0);
    if own != top
        && let (Some(a), Some(b)) = (g.wins.get(&top), g.wins.get(&own))
    {
        (dx, dy) = (a.rect.x - b.rect.x, a.rect.y - b.rect.y);
    }
    (x + dx - c.x, y + dy - c.y)
}

unsafe fn activate(top: u64) {
    let (was, to) = gui(|g| {
        let was = std::mem::replace(&mut g.active, top);
        g.order.retain(|&w| w != top);
        g.order.push(top);
        let f = g.wins.get(&top).map_or(0, |w| w.last_focus);
        (was, if g.wins.contains_key(&f) { f } else { top })
    });
    if was == top {
        return;
    }
    if was != 0 {
        send(was, 6, 0, top as i64);
    } else {
        send(top, 0x1c, 1, 0);
    }
    send(top, 6, 1, was as i64);
    if gui(|g| g.focus == 0 || g.top_of(g.focus) != top) {
        focus(to);
    }
}

pub fn focus(h: u64) -> u64 {
    let was = gui(|g| std::mem::replace(&mut g.focus, h));
    if was != h {
        if was != 0 {
            send(was, WM_KILLFOCUS, h, 0);
        }
        if h != 0 && gui(|g| g.focus) == h {
            send(h, WM_SETFOCUS, was, 0);
        }
    }
    was
}

unsafe fn button(top: u64, b: u32, down: bool) {
    if b > 4 {
        return;
    }
    let vk = [1, 2, 4, 5, 6][b as usize];
    let (h, inside, x, y) = gui(|g| {
        g.keys[vk] = if down { 0x81 } else { 0 };
        let (_, x, y) = g.mouse;
        let (h, inside) = match g.capture {
            0 => g.hit(top, x, y),
            c => (c, true),
        };
        (h, inside, x, y)
    });
    // A window with a dialog in front of it hears nothing.
    if gui(|g| {
        g.wins
            .get(&g.top_of(h))
            .is_none_or(|w| w.style & WS_DISABLED != 0)
    }) {
        return;
    }
    if !inside {
        if b == 0 && down {
            let bar = gui(|g| {
                let f = g.place(h, false);
                let w = &g.wins[&h];
                w.style & WS_CHILD == 0 && w.menu != 0 && y - f.y < MENU
            });
            if bar {
                menu::bar(h, x);
            } else {
                scroll_with_mouse(h, x, y);
            }
        }
        return;
    }
    gui(|g| {
        let c = g.place(h, true);
        let (cx, cy) = place_on(g, h, top, x, y, c);
        let double = down
            && g.wins[&h].class.style & 8 != 0
            && g.last_click.is_some_and(|(t, w, k, lx, ly)| {
                w == h
                    && k == b
                    && t.elapsed().as_millis() < 500
                    && (lx - x).abs() < 4
                    && (ly - y).abs() < 4
            });
        if down {
            g.last_click = (!double).then(|| (Instant::now(), h, b, x, y));
        }
        let first = [WM_LBUTTONDOWN, 0x204, 0x207, 0x20b, 0x20b][b as usize];
        let id = first + if double { 2 } else { !down as u32 };
        let side = if b > 2 { (b as u64 - 2) << 16 } else { 0 };
        let f = mouse_flags(g) | side;
        g.post(h, id, f, pack(cx, cy));
    });
}

/// Where the parts of a scroll bar `len` long are: the thumb's start and
/// length.
pub fn thumb(s: &Scroll, len: i32) -> Option<(i32, i32)> {
    let room = len - 2 * BAR;
    let range = s.max - s.min + 1;
    if range <= s.page.max(1) || room < 12 {
        return None;
    }
    let size = if s.page > 0 {
        (room as i64 * s.page as i64 / range as i64) as i32
    } else {
        BAR
    }
    .max(12);
    let steps = (range - s.page.max(1)).max(1);
    let at = (room - size) as i64 * (s.pos - s.min) as i64 / steps as i64;
    Some((BAR + (at as i32).clamp(0, room - size), size))
}

/// Draws a scroll bar in `r` of a DC's target.
pub fn draw_bar(g: &mut Gui, dc: u64, r: Rect, s: &Scroll, down: bool) {
    let len = if down { r.h } else { r.w };
    let t = thumb(s, len);
    g.draw(dc, |p, _, _| {
        p.fill(r, 0xf0_f0_f0);
        let ink = if t.is_some() { 0x60_60_60 } else { 0xbf_bf_bf };
        for far in [false, true] {
            // An arrow of four rows.
            for i in 0..4 {
                let along = if far { len - BAR + 9 - i } else { 6 + i };
                let (x, y) = if down {
                    (r.x + r.w / 2, r.y + along)
                } else {
                    (r.x + along, r.y + r.h / 2)
                };
                if down {
                    p.span(x - i, x + i + 1, y, ink);
                } else {
                    p.fill(Rect::new(x, y - i, 1, 2 * i + 1), ink);
                }
            }
        }
        if let Some((at, size)) = t {
            let q = if down {
                Rect::new(r.x + 3, r.y + at, r.w - 6, size)
            } else {
                Rect::new(r.x + at, r.y + 3, size, r.h - 6)
            };
            p.fill(q, 0xc0_c0_c0);
        }
    });
}

/// Where a window's own scroll bar is on its top-level window.
fn bar_place(g: &Gui, h: u64, down: bool) -> Rect {
    let c = g.place(h, true);
    if down {
        Rect::new(c.x + c.w, c.y, BAR, c.h)
    } else {
        Rect::new(c.x, c.y + c.h, c.w, BAR)
    }
}

unsafe fn scroll_with_mouse(h: u64, x: i32, y: i32) {
    for down in [true, false] {
        let r = gui(|g| {
            let bit = if down { WS_VSCROLL } else { WS_HSCROLL };
            let on = g.wins[&h].style & bit != 0;
            on.then(|| bar_place(g, h, down))
        });
        if let Some(r) = r.filter(|r| r.contains(x, y)) {
            let id = if down { WM_VSCROLL } else { WM_HSCROLL };
            return track_bar(h, h, id, r, down, if down { y - r.y } else { x - r.x });
        }
    }
}

/// Holds a scroll bar until the button is let go. `to` hears of it.
pub unsafe fn track_bar(h: u64, to: u64, id: u32, r: Rect, down: bool, at: i32) {
    let len = if down { r.h } else { r.w };
    let read = || gui(|g| g.wins.get(&h).map(|w| w.scroll[down as usize]));
    let Some(s) = read() else { return };
    let Some((start, size)) = thumb(&s, len) else {
        return;
    };
    let me_too = if to == h { 0 } else { h as i64 };
    let what = match at {
        a if a < BAR => 0,
        a if a >= len - BAR => 1,
        a if a < start => 2,
        a if a >= start + size => 3,
        _ => 5,
    };
    let grip = at - start;
    let mut last = Instant::now() + Duration::from_millis(250);
    let mut moved = None;
    if what != 5 {
        send(to, id, what, me_too);
    }
    loop {
        match next_raw(if what == 5 { 1000 } else { 50 }) {
            Some(Raw::Motion(top, x, y)) => {
                gui(|g| g.mouse = (top, x, y));
                if what == 5 {
                    let along = if down { y - r.y } else { x - r.x } - grip - BAR;
                    let room = (len - 2 * BAR - size).max(1);
                    let steps = (s.max - s.min + 1 - s.page.max(1)).max(0);
                    let pos =
                        s.min + (along.clamp(0, room) as i64 * steps as i64 / room as i64) as i32;
                    gui(|g| {
                        if let Some(w) = g.wins.get_mut(&h) {
                            w.scroll[down as usize].track = pos;
                        }
                    });
                    moved = Some(pos);
                    send(to, id, 5 | ((pos as u32 as u64) & 0xffff) << 16, me_too);
                }
            }
            Some(Raw::Button(_, 0, false)) => break,
            Some(Raw::Focus(..) | Raw::Close(_)) => break,
            _ => {}
        }
        if what != 5 && last <= Instant::now() {
            last = Instant::now() + Duration::from_millis(50);
            send(to, id, what, me_too);
        }
    }
    gui(|g| g.keys[1] = 0);
    if let Some(p) = moved {
        send(to, id, 4 | ((p as u32 as u64) & 0xffff) << 16, me_too);
    }
    send(to, id, 8, me_too);
}

/// Waits for the next thing the user does, painting meanwhile: for what
/// holds the mouse (menus, scroll bars).
pub unsafe fn next_raw(ms: u32) -> Option<Raw> {
    let end = Instant::now() + Duration::from_millis(ms as u64);
    loop {
        answer_sent();
        while let Some(h) = gui(|g| needs_paint(g)) {
            send(h, WM_PAINT, 0, 0);
        }
        let (r, w, held) = gui(|g| {
            way::present(g);
            let held = way::repeat(g);
            let q = g.queue(me());
            (q.raws.pop_front(), q.wake.clone(), held)
        });
        if r.is_some() {
            return r;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let left = held.map_or(left, |h| left.min(h));
        wait(&[w], false, left.as_millis() as u32 + 1);
    }
}

fn needs_paint(g: &Gui) -> Option<u64> {
    let t = me();
    // From the back to the front, and parents before children.
    fn look(g: &Gui, h: u64) -> Option<u64> {
        let w = g.wins.get(&h)?;
        if w.style & WS_VISIBLE == 0 {
            return None;
        }
        if w.dirty.is_some() || w.edge {
            return Some(h);
        }
        w.children.iter().rev().find_map(|c| look(g, *c))
    }
    g.order
        .iter()
        .filter(|h| g.wins.get(h).is_some_and(|w| w.thread == t))
        .find_map(|h| look(g, *h))
}

/// The next message for this thread, if there is one.
unsafe fn pump(h: u64, low: u32, high: u32, take: bool) -> Option<Msg> {
    let fits = |m: &Msg| {
        (h == 0 || m.window == h || h == u64::MAX && m.window == 0)
            && (low == 0 && high == 0 || (low..=high).contains(&m.id))
    };
    loop {
        answer_sent();
        gui(|g| _ = way::repeat(g));
        enum Next {
            Msg(Msg),
            Raw(Raw),
            None,
        }
        let n = gui(|g| {
            let q = g.queue(me());
            if let Some(i) = q.msgs.iter().position(fits) {
                let m = q.msgs[i];
                if take {
                    q.msgs.remove(i);
                }
                return Next::Msg(m);
            }
            if let Some(r) = q.raws.pop_front() {
                return Next::Raw(r);
            }
            if let Some(c) = q.quit {
                if take {
                    q.quit = None;
                }
                return Next::Msg(g.message(0, WM_QUIT, c as u32 as u64, 0));
            }
            if let Some(w) = needs_paint(g) {
                let m = g.message(w, WM_PAINT, 0, 0);
                if fits(&m) {
                    return Next::Msg(m);
                }
            }
            let now = Instant::now();
            let q = g.queue(me());
            let due = q
                .timers
                .iter_mut()
                .find(|t| t.due <= now && (h == 0 || t.window == h));
            if let Some(t) = due {
                if take {
                    t.due = now + t.every;
                }
                let (w, id, f) = (t.window, t.id, t.f);
                let m = g.message(w, WM_TIMER, id, f as i64);
                if fits(&m) {
                    return Next::Msg(m);
                }
            }
            Next::None
        });
        match n {
            Next::Msg(m) => return Some(m),
            Next::Raw(r) => translate(r),
            Next::None => return None,
        }
    }
}

/// Waits until there may be a message, or for one of `list`.
unsafe fn sleep(list: &[Arc<Waitable>], ms: u32) -> Option<usize> {
    let (w, due) = gui(|g| {
        way::present(g);
        let held = way::repeat(g);
        let q = g.queue(me());
        let now = Instant::now();
        let t = q
            .timers
            .iter()
            .map(|t| t.due.saturating_duration_since(now));
        (q.wake.clone(), t.chain(held).min())
    });
    let ms = due.map_or(ms, |d| ms.min(d.as_millis() as u32 + 1));
    let all: Vec<_> = list.iter().cloned().chain([w]).collect();
    wait(&all, false, ms)
}

pub unsafe fn get(h: u64, low: u32, high: u32) -> Msg {
    loop {
        if let Some(m) = pump(h, low, high, true) {
            return m;
        }
        sleep(&[], u32::MAX);
    }
}

pub unsafe fn dispatch(m: &Msg, wide_: bool) -> i64 {
    if m.id == WM_TIMER && m.l != 0 {
        let f: unsafe extern "win64" fn(u64, u32, u64, u32) = std::mem::transmute(m.l);
        f(m.window, WM_TIMER, m.w, m.time);
        return 0;
    }
    if m.window == 0 {
        return 0;
    }
    let r = send_as(m.window, m.id, m.w, m.l, wide_);
    if m.id == WM_PAINT {
        // One that does not paint is not asked for ever.
        gui(|g| {
            if let Some(w) = g.wins.get_mut(&m.window) {
                (w.dirty, w.edge) = (None, false);
            }
        });
    }
    r
}

/// Draws what is around the client area.
fn draw_edges(g: &mut Gui, h: u64) {
    let Some(w) = g.wins.get_mut(&h) else { return };
    w.edge = false;
    let (style, menu, scroll, text) = (w.style, w.menu, w.scroll, w.ex & 0x200 != 0);
    let (child, e) = (style & WS_CHILD != 0, g.edges(&g.wins[&h]));
    if e == [0; 4] {
        return;
    }
    let dc = g.window_dc(h, false, true);
    let f = g.place(h, false);
    if child && e[0] > 0 {
        let c = if text { 0x7a_7a_7a } else { 0x65_65_65 };
        let inner = f.grow(-1);
        g.draw(dc, |p, _, _| {
            for r in without(vec![f], &inner) {
                p.fill(r, c);
            }
            if e[0] > 1 {
                for r in without(vec![inner], &inner.grow(-1)) {
                    p.fill(r, 0xff_ff_ff);
                }
            }
        });
    }
    for down in [true, false] {
        if style & if down { WS_VSCROLL } else { WS_HSCROLL } != 0 {
            let r = bar_place(g, h, down);
            draw_bar(g, dc, r, &scroll[down as usize], down);
        }
    }
    if style & WS_VSCROLL != 0 && style & WS_HSCROLL != 0 {
        let c = g.place(h, true);
        g.draw(dc, |p, _, _| {
            p.fill(Rect::new(c.x + c.w, c.y + c.h, BAR, BAR), 0xf0_f0_f0)
        });
    }
    if !child && menu != 0 {
        menu::draw_bar(g, dc, h, None);
    }
    g.dcs.remove(&dc);
}

pub unsafe fn begin_paint(h: u64, to: *mut u8) -> u64 {
    std::ptr::write_bytes(to, 0, 72);
    let Some((dc, r, erase)) = gui(|g| {
        caret_draw(g, h, false);
        if g.wins.get(&h)?.edge {
            draw_edges(g, h);
        }
        let w = g.wins.get_mut(&h)?;
        let r = w.dirty.take().unwrap_or(Rect::new(0, 0, 0, 0));
        let erase = std::mem::take(&mut w.erase);
        let dc = g.window_dc(h, true, false);
        let d = g.dcs.get_mut(&dc)?;
        let at = d.at;
        d.visible = within(
            &d.visible,
            &vec![Rect::new(r.x + at.0, r.y + at.1, r.w, r.h)],
        );
        Some((dc, r, erase))
    }) else {
        return 0;
    };
    let left = erase && send(h, WM_ERASEBKGND, dc, 0) == 0;
    *(to as *mut u64) = dc;
    *(to.add(8) as *mut Bool) = left as Bool;
    *(to.add(12) as *mut [i32; 4]) = [r.x, r.y, r.x + r.w, r.y + r.h];
    dc
}

pub fn end_paint(h: u64, dc: u64) {
    gui(|g| {
        g.dcs.remove(&dc);
        caret_draw(g, h, true);
    });
}

/// Moves or sizes a window, and tells it.
pub fn move_to(h: u64, at: Option<(i32, i32)>, size: Option<(i32, i32)>, tell: bool) {
    let Some((moved, sized)) = gui(|g| {
        let w = g.wins.get(&h)?;
        let (old, child, parent) = (w.rect, w.style & WS_CHILD != 0, w.parent);
        let mut r = old;
        if let Some((x, y)) = at {
            (r.x, r.y) = (x, y);
        }
        if let Some((w, h)) = size {
            (r.w, r.h) = (w.max(0), h.max(0));
        }
        if r == old {
            return Some((false, false));
        }
        let visible = w.style & WS_VISIBLE != 0;
        g.wins.get_mut(&h)?.rect = r;
        if child {
            if visible {
                g.dirty(parent, Some(old), true);
                g.dirty_all(h);
            }
        } else if (r.w, r.h) != (old.w, old.h) {
            if let Some(t) = g.tops.get_mut(&h) {
                t.resize(r.w, r.h);
            }
            g.dirty_all(h);
        }
        g.relaid();
        Some(((r.x, r.y) != (old.x, old.y), (r.w, r.h) != (old.w, old.h)))
    }) else {
        return;
    };
    if tell && (moved || sized) {
        let wp = gui(|g| {
            let r = g.wins.get(&h).map_or(Rect::new(0, 0, 0, 0), |w| w.rect);
            let f = 4 | 0x10 | (!sized) as u32 | (!moved as u32) << 1;
            [
                h,
                0,
                r.x as u32 as u64 | (r.y as u64) << 32,
                r.w as u32 as u64 | (r.h as u64) << 32,
                f as u64,
            ]
        });
        send(h, 0x47, 0, wp.as_ptr() as i64);
    }
}

pub fn send_size(h: u64) {
    let (c, big) = gui(|g| (g.place(h, true), g.wins.get(&h).is_some_and(|w| w.big)));
    send(h, WM_SIZE, if big { 2 } else { 0 }, pack(c.w, c.h));
}

/// Shows or hides a window.
pub fn show(h: u64, on: bool) -> bool {
    let Some((was, child)) = gui(|g| {
        let w = g.wins.get(&h)?;
        Some((w.style & WS_VISIBLE != 0, w.style & WS_CHILD != 0))
    }) else {
        return false;
    };
    if was == on {
        return was;
    }
    send(h, 0x18, on as u64, 0);
    let known = gui(|g| {
        let Some(w) = g.wins.get_mut(&h) else {
            return true;
        };
        w.style ^= WS_VISIBLE;
        let (r, parent, owner, style) = (w.rect, w.parent, w.owner, w.style);
        if child {
            if on {
                g.dirty_all(h);
            } else {
                g.dirty(parent, Some(r), true);
            }
            g.relaid();
            return true;
        }
        if on {
            // Not larger than the desktop's room for a window.
            let room = g
                .conn
                .as_ref()
                .map_or((0, 0), |c| (c.screen.0, c.screen.1 - 76));
            if style & 0x4_0000 != 0 && room.1 > 100 && (r.w > room.0 || r.h > room.1) {
                let w = g.wins.get_mut(&h).unwrap();
                (w.rect.w, w.rect.h) = (r.w.min(room.0), r.h.min(room.1));
                let (w, k) = (w.rect.w, w.rect.h);
                if let Some(t) = g.tops.get_mut(&h) {
                    t.resize(w, k);
                }
            }
            let title = g.title(h);
            g.order.retain(|&o| o != h);
            g.order.push(h);
            g.dirty_all(h);
            way::show(g, h, &title, owner, style & 0x4_0000 == 0);
            g.relaid();
        } else {
            way::hide(g, h);
            g.order.retain(|&o| o != h);
        }
        false
    });
    if !known && on {
        send_size(h);
        send(h, 3, 0, 0);
        unsafe { activate(h) };
    } else if !known {
        let next = gui(|g| {
            if g.active == h {
                g.active = 0;
            }
            if g.top_of(g.focus) == h {
                g.focus = 0;
            }
            let o = g.wins.get(&h).map_or(0, |w| w.owner);
            if g.shown(o) { o } else { 0 }
        });
        if next != 0 {
            unsafe { activate(next) };
        }
    }
    was
}

pub struct New<'a> {
    pub ex: u32,
    pub class: &'a str,
    pub text: &'a str,
    pub style: u32,
    pub rect: [i32; 4],
    pub parent: u64,
    pub menu: u64,
    pub instance: u64,
    pub param: u64,
}

const DEFAULT: i32 = i32::MIN;

pub unsafe fn create(n: New, wide_: bool) -> u64 {
    let Some(class) = gui(|g| g.classes.get(&n.class.to_lowercase()).cloned()) else {
        if std::env::var_os("SEGWIN_DEBUG").is_some() {
            eprintln!("segwin: no window class {}", n.class);
        }
        set_error(1407);
        return 0;
    };
    let child = n.style & WS_CHILD != 0;
    let mut r = n.rect;
    if r[2] == DEFAULT {
        (r[2], r[3]) = if child { (0, 0) } else { (820, 560) };
    }
    if r[0] == DEFAULT {
        (r[0], r[1]) = if child { (0, 0) } else { (100, 100) };
    }
    if r[3] == DEFAULT {
        r[3] = 560;
    }
    if r[1] == DEFAULT {
        r[1] = 100;
    }
    let h = gui(|g| {
        if !child {
            way::start(g);
        }
        let h = g.handle();
        let menu = match (child, n.menu, class.menu) {
            (true, ..) => 0,
            (_, 0, m) if m != 0 => menu::load(g, class.instance, m),
            (_, m, _) => m,
        };
        let owner = if child { 0 } else { g.top_of(n.parent) };
        // A combo box means its list by this, not itself.
        let bars = if class.name == "ComboBox" {
            WS_VSCROLL
        } else {
            0
        };
        let win = Win {
            proc: class.proc,
            wide: class.wide,
            parent: n.parent,
            owner,
            style: n.style & !(WS_VISIBLE | bars),
            ex: n.ex,
            id: if child { n.menu } else { 0 },
            menu,
            rect: Rect::new(r[0], r[1], r[2].max(0), r[3].max(0)),
            text: String::new(),
            data: 0,
            extra: vec![0; class.extra],
            thread: me(),
            children: Vec::new(),
            dirty: None,
            erase: false,
            edge: false,
            scroll: [Scroll {
                max: 100,
                ..Scroll::default()
            }; 2],
            font: 0,
            props: HashMap::new(),
            instance: n.instance,
            last_focus: 0,
            leave: false,
            big: false,
            result: None,
            class,
        };
        if child {
            if let Some(p) = g.wins.get_mut(&n.parent) {
                p.children.push(h);
            }
        } else {
            g.tops
                .insert(h, Top::new(win.rect.w, win.rect.h, win.thread));
        }
        g.wins.insert(h, win);
        h
    });
    let (cls, txt) = (utf16(n.class), utf16(n.text));
    let cs: [u64; 10] = [
        n.param,
        n.instance,
        n.menu,
        n.parent,
        r[3] as u32 as u64 | (r[2] as u64) << 32,
        r[1] as u32 as u64 | (r[0] as u64) << 32,
        n.style as u64,
        txt.as_ptr() as u64,
        cls.as_ptr() as u64,
        n.ex as u64,
    ];
    let _ = wide_;
    if !child {
        // MINMAXINFO: programs only write to it.
        let (w, hh) = screen();
        let mut m = [0, 0, w, hh, 0, 0, 1, 1, w, hh];
        send(h, 0x24, 0, m.as_mut_ptr() as i64);
    }
    if send(h, WM_NCCREATE, 0, cs.as_ptr() as i64) == 0
        || send(h, WM_CREATE, 0, cs.as_ptr() as i64) == -1
    {
        destroy(h);
        return 0;
    }
    if !gui(|g| g.wins.contains_key(&h)) {
        return 0;
    }
    if child {
        send_size(h);
        if n.ex & 4 == 0 {
            notify_parent(h, WM_CREATE, 0);
        }
    }
    if n.style & WS_VISIBLE != 0 {
        show(h, true);
    }
    if n.style & 0x0100_0000 != 0 && !child {
        gui(|g| way::state(g, h, 9));
    }
    h
}

fn notify_parent(h: u64, what: u32, l: i64) {
    let (p, id) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.parent, w.id)));
    if p != 0 {
        send(
            p,
            0x210,
            what as u64 | (id & 0xffff) << 16,
            if l == 0 { h as i64 } else { l },
        );
    }
}

pub fn destroy(h: u64) -> bool {
    let Some((child, visible)) = gui(|g| {
        let w = g.wins.get(&h)?;
        Some((w.style & WS_CHILD != 0, w.style & WS_VISIBLE != 0))
    }) else {
        set_error(1400);
        return false;
    };
    if child {
        notify_parent(h, WM_DESTROY, 0);
    } else {
        // What it owns goes with it.
        for o in gui(|g| {
            g.wins
                .iter()
                .filter(|(_, w)| w.owner == h)
                .map(|(o, _)| *o)
                .collect::<Vec<_>>()
        }) {
            destroy(o);
        }
    }
    if visible {
        show(h, false);
    }
    fn tell(h: u64) {
        send(h, WM_DESTROY, 0, 0);
        for c in gui(|g| g.wins.get(&h).map_or(Vec::new(), |w| w.children.clone())) {
            tell(c);
        }
    }
    fn end(h: u64) {
        for c in gui(|g| g.wins.get(&h).map_or(Vec::new(), |w| w.children.clone())) {
            end(c);
        }
        send(h, WM_NCDESTROY, 0, 0);
        controls::forget(h);
        gui(|g| {
            let p = g.wins.remove(&h).map_or(0, |w| w.parent);
            if let Some(p) = g.wins.get_mut(&p) {
                p.children.retain(|&c| c != h);
            }
            g.tops.remove(&h);
            g.dcs.retain(|_, d| d.window != h || d.follows.is_none());
            g.order.retain(|&o| o != h);
            for x in [&mut g.focus, &mut g.active, &mut g.capture, &mut g.hover] {
                if *x == h {
                    *x = 0;
                }
            }
            if g.caret.window == h {
                g.caret = Caret::default();
            }
            for q in g.queues.values_mut() {
                q.timers.retain(|t| t.window != h);
                q.msgs.retain(|m| m.window != h);
            }
        });
    }
    tell(h);
    end(h);
    true
}

/// Turns the caret on or off, if it is `h`'s.
pub fn caret_draw(g: &mut Gui, h: u64, on: bool) {
    let c = &g.caret;
    if c.window != h || h == 0 || c.drawn == on || c.hidden > 0 && on {
        return;
    }
    let (at, size) = (c.at, c.size);
    g.caret.drawn = on;
    let dc = g.window_dc(h, true, false);
    g.draw(dc, |p, d, _| {
        p.rop = 6;
        p.fill(
            Rect::new(d.at.0 + at.0, d.at.1 + at.1, size.0.max(1), size.1),
            0,
        );
    });
    g.dcs.remove(&dc);
}

pub fn caret_move(h: u64, x: i32, y: i32) {
    gui(|g| {
        if g.caret.window == h {
            caret_draw(g, h, false);
            g.caret.at = (x, y);
            caret_draw(g, h, true);
        }
    });
}

/// DefWindowProc.
pub unsafe fn default(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_NCCREATE => {
            let c = l as *const u64;
            if *c.add(7) >= 65536 {
                let t = wide(*c.add(7) as _);
                gui(|g| g.wins.get_mut(&h).map(|w| w.text = t));
            }
            1
        }
        WM_SETTEXT => {
            let t = if l == 0 { String::new() } else { wide(l as _) };
            gui(|g| {
                way::set_title(g, h, &t);
                if let Some(w) = g.wins.get_mut(&h) {
                    w.text = t;
                }
            });
            1
        }
        WM_GETTEXT => {
            let t = gui(|g| g.title(h));
            cut_wide(&t, l as _, w as usize) as i64
        }
        WM_GETTEXTLENGTH => gui(|g| g.title(h)).encode_utf16().count() as i64,
        WM_PAINT => {
            let mut p = Room::<72>::new();
            let dc = begin_paint(h, p.as_mut_ptr());
            end_paint(h, dc);
            0
        }
        WM_ERASEBKGND => {
            let b = gui(|g| g.wins.get(&h).map_or(0, |w| w.class.brush));
            if b == 0 {
                return 0;
            }
            let mut r = [0; 4];
            GetClientRect(h, &mut r);
            gdi::FillRect(w, &r, b);
            1
        }
        0x47 => {
            // WM_WINDOWPOSCHANGED.
            let p = l as *const u64;
            let f = *(p.add(4) as *const u32);
            if f & 2 == 0 {
                let (x, y) = (*p.add(2) as i32, (*p.add(2) >> 32) as i32);
                send(h, 3, 0, pack(x, y));
            }
            if f & 1 == 0 {
                send_size(h);
            }
            0
        }
        WM_CLOSE => {
            destroy(h);
            0
        }
        WM_SYSCOMMAND => {
            match w & 0xfff0 {
                0xf060 => _ = send(h, WM_CLOSE, 0, 0),
                0xf030 => gui(|g| way::state(g, h, 9)),
                0xf120 => gui(|g| way::state(g, h, 10)),
                0xf020 => gui(|g| way::state(g, h, 13)),
                _ => {}
            }
            0
        }
        WM_SYSKEYDOWN if w == 0x73 => {
            let t = gui(|g| g.top_of(h));
            gui(|g| g.post(t, WM_SYSCOMMAND, 0xf060, 0));
            0
        }
        WM_SYSKEYDOWN if w == 0x79 => {
            menu::keys(gui(|g| g.top_of(h)), None);
            0
        }
        WM_SYSCHAR => {
            menu::keys(gui(|g| g.top_of(h)), char::from_u32(w as u32));
            0
        }
        0x205 => {
            // The right button was let go: a menu is asked for.
            let at = gui(|g| g.cursor());
            send(h, 0x7b, h, pack(at.0, at.1));
            0
        }
        0x7b | WM_MOUSEWHEEL | 0x20e => {
            let p = gui(|g| {
                g.wins
                    .get(&h)
                    .filter(|w| w.style & WS_CHILD != 0)
                    .map(|w| w.parent)
            });
            p.map_or(0, |p| send(p, id, w, l))
        }
        0x20 => 0,
        // Colours of controls.
        0x132..=0x138 => {
            gdi::SetTextColor(w, 0);
            let (back, brush) = if id == 0x133 || id == 0x134 {
                (0xff_ffff, 6)
            } else {
                (0xf0_f0_f0, 16)
            };
            gdi::SetBkColor(w, back);
            gdi::stock(0x100 + brush - 1) as i64
        }
        0x317 => {
            if l & 8 != 0 {
                send(h, WM_ERASEBKGND, w, 0);
            }
            if l & 4 != 0 {
                send(h, 0x318, w, l);
            }
            0
        }
        0x7f => 0,
        0x84 => 1,
        0x86 | 0x11 | 0x55 => 1,
        0x21 => 1,
        _ => 0,
    }
}

unsafe fn class_name(p: u64, wide_: bool) -> String {
    if p < 65536 {
        let i = (p as usize).wrapping_sub(0xc000);
        return gui(|g| g.atoms.get(i).cloned()).unwrap_or(if p == 0x8002 {
            "#32770".into()
        } else {
            String::new()
        });
    }
    if wide_ { wide(p as _) } else { narrow(p as _) }
}

pub fn atom(name: &str) -> u16 {
    gui(|g| {
        let i = g.atoms.iter().position(|a| a.eq_ignore_ascii_case(name));
        let i = i.unwrap_or_else(|| {
            g.atoms.push(name.into());
            g.atoms.len() - 1
        });
        0xc000 + i as u16
    })
}

/// WNDCLASS from its style on.
unsafe fn register(p: *const u8, wide_: bool) -> u16 {
    let q = p.add(8) as *const u64;
    let name = class_name(*(p.add(64) as *const u64), wide_);
    let menu = *(p.add(56) as *const u64);
    let c = Class {
        style: *(p as *const u32),
        proc: *q,
        extra: *(p.add(20) as *const i32) as usize,
        instance: *(p.add(24) as *const u64),
        icon: *(p.add(32) as *const u64),
        cursor: *(p.add(40) as *const u64),
        brush: *(p.add(48) as *const u64),
        menu: match menu {
            m if m < 65536 || wide_ => m,
            m => utf16(&narrow(m as _)).leak().as_ptr() as u64,
        },
        wide: wide_,
        name: name.clone(),
    };
    gui(|g| g.classes.insert(name.to_lowercase(), c));
    atom(&name)
}

/// WNDCLASSEX is WNDCLASS after its size (and the small icon).
unsafe fn register_ex(p: *const u8, wide_: bool) -> u16 {
    let mut b = Room::<72>::new();
    *(b.as_mut_ptr() as *mut u32) = *(p.add(4) as *const u32);
    std::ptr::copy_nonoverlapping(p.add(8), b.as_mut_ptr().add(8), 64);
    register(b.as_ptr(), wide_)
}

unsafe fn long(h: u64, i: i32, new: Option<i64>, eight: bool, wide_: bool) -> i64 {
    let r = gui(|g| {
        let w = g.wins.get_mut(&h)?;
        let new32 = |old: &mut u32| {
            let was = *old;
            if let Some(n) = new {
                *old = n as u32;
            }
            was as i64
        };
        Some(match i {
            -4 => {
                let was = w.proc;
                if let Some(n) = new {
                    (w.proc, w.wide) = (n as u64, wide_ || controls::is_proc(n as u64));
                }
                was as i64
            }
            -16 => {
                // Being visible is not the program's to say here.
                let was = new32(&mut w.style);
                w.style = w.style & !WS_VISIBLE | was as u32 & WS_VISIBLE;
                w.edge = true;
                was
            }
            -20 => new32(&mut w.ex),
            -21 => new.map_or(w.data, |n| std::mem::replace(&mut w.data, n)),
            -12 => {
                let was = w.id as i64;
                if let Some(n) = new {
                    w.id = n as u64;
                }
                was
            }
            -6 => w.instance as i64,
            -8 => {
                let was = if w.style & WS_CHILD != 0 {
                    w.parent
                } else {
                    w.owner
                } as i64;
                if let Some(n) = new {
                    w.owner = n as u64;
                }
                was
            }
            i if i >= 0 && i as usize + if eight { 8 } else { 4 } <= w.extra.len() => {
                let p = w.extra.as_mut_ptr().add(i as usize);
                let was = if eight {
                    (p as *const i64).read_unaligned()
                } else {
                    (p as *const i32).read_unaligned() as i64
                };
                if let Some(n) = new {
                    if eight {
                        (p as *mut i64).write_unaligned(n)
                    } else {
                        (p as *mut i32).write_unaligned(n as i32)
                    }
                }
                was
            }
            _ => return None,
        })
    });
    r.unwrap_or_else(|| {
        set_error(1413);
        0
    })
}

unsafe fn class_long(h: u64, i: i32, new: Option<i64>) -> i64 {
    gui(|g| {
        let Some(w) = g.wins.get_mut(&h) else {
            return 0;
        };
        let name = w.class.name.to_lowercase();
        let c = &mut w.class;
        let was = match i {
            -10 => c.brush as i64,
            -12 => c.cursor as i64,
            -14 | -34 => c.icon as i64,
            -16 => c.instance as i64,
            -24 => c.proc as i64,
            -26 => c.style as i64,
            _ => 0,
        };
        if let Some(n) = new {
            match i {
                -10 => c.brush = n as u64,
                -12 => c.cursor = n as u64,
                -14 => c.icon = n as u64,
                -26 => c.style = n as u32,
                _ => {}
            }
            let c = c.clone();
            g.classes.insert(name, c);
        }
        was
    })
}

/// Windows a caller may be told of: `h`'s children, or the top-level ones.
fn list(h: u64) -> Vec<u64> {
    gui(|g| match g.wins.get(&h) {
        Some(w) => w.children.clone(),
        None => g.order.iter().rev().copied().collect(),
    })
}

fn all_below(h: u64) -> Vec<u64> {
    let mut v = Vec::new();
    for c in list(h) {
        v.push(c);
        if h != 0 {
            v.extend(all_below(c));
        }
    }
    v
}

fn rect4(r: Rect) -> [i32; 4] {
    [r.x, r.y, r.x + r.w, r.y + r.h]
}

/// A window (or its client area) on the screen, as the program knows it.
pub fn on_screen(h: u64, client: bool) -> Rect {
    gui(|g| {
        if !g.wins.contains_key(&h) {
            let (w, h) = g.conn.as_ref().map_or((1280, 720), |c| c.screen);
            return Rect::new(0, 0, w, h);
        }
        let r = g.place(h, client);
        let t = g
            .wins
            .get(&g.top_of(h))
            .map_or((0, 0), |w| (w.rect.x, w.rect.y));
        Rect::new(r.x + t.0, r.y + t.1, r.w, r.h)
    })
}

unsafe fn monitor(to: *mut u8) -> Bool {
    let size = *(to as *const u32);
    let (w, h) = screen();
    *(to.add(4) as *mut [i32; 4]) = [0, 0, w, h];
    *(to.add(20) as *mut [i32; 4]) = [0, 0, w, h - 44];
    *(to.add(36) as *mut u32) = 1;
    if size >= 104 {
        put_wide(r"\\.\DISPLAY1", to.add(40) as _, 32);
    } else if size > 40 {
        put_bytes(br"\\.\DISPLAY1", to.add(40), 32);
    }
    1
}

unsafe fn scroll_set(h: u64, down: bool, p: *const u32, redraw: bool) -> i32 {
    let (f, old) = (
        *p.add(1),
        gui(|g| g.wins.get(&h).map(|w| w.scroll[down as usize])),
    );
    let Some(mut s) = old else { return 0 };
    let i = p as *const i32;
    if f & 1 != 0 {
        (s.min, s.max) = (*i.add(2), *i.add(3));
    }
    if f & 2 != 0 {
        s.page = *i.add(4);
    }
    if f & 4 != 0 {
        s.pos = *i.add(5);
    }
    s.pos = s.pos.clamp(s.min, (s.max - (s.page - 1).max(0)).max(s.min));
    let bit = if down { WS_VSCROLL } else { WS_HSCROLL };
    let control = gui(|g| controls::is_bar(&g.wins[&h]));
    if f & 3 != 0 && !control {
        // A bar with nothing to scroll goes away, unless asked not to.
        let on = s.max - s.min + 1 > s.page.max(1) || f & 8 != 0;
        let changed = gui(|g| {
            let w = g.wins.get_mut(&h).unwrap();
            w.scroll[down as usize] = s;
            let changed = (w.style & bit != 0) != on;
            if changed {
                w.style ^= bit;
                g.dirty_all(h);
            }
            changed
        });
        if changed {
            send_size(h);
        }
    }
    gui(|g| {
        let Some(w) = g.wins.get_mut(&h) else { return };
        w.scroll[down as usize] = s;
        if control {
            g.dirty(h, None, false);
        } else if redraw && w.style & bit != 0 && g.shown(h) {
            let dc = g.window_dc(h, false, true);
            let r = bar_place(g, h, down);
            draw_bar(g, dc, r, &s, down);
            g.dcs.remove(&dc);
        }
    });
    s.pos
}

/// What bar SetScrollInfo's number means.
unsafe fn which(h: u64, bar: i32) -> bool {
    match bar {
        2 => gui(|g| g.wins.get(&h).is_some_and(|w| w.style & 1 != 0)),
        b => b == 1,
    }
}

unsafe fn scroll_window(
    h: u64,
    dx: i32,
    dy: i32,
    r: *const [i32; 4],
    clip: *const [i32; 4],
    children: bool,
) -> Rect {
    if children && r.is_null() {
        for c in list(h) {
            gui(|g| {
                if let Some(w) = g.wins.get_mut(&c) {
                    (w.rect.x, w.rect.y) = (w.rect.x + dx, w.rect.y + dy);
                }
                g.dirty_all(c);
            });
        }
    }
    gui(|g| {
        caret_draw(g, h, false);
        let c = g.place(h, true);
        let read = |p: *const [i32; 4]| {
            let whole = Rect::new(c.x, c.y, c.w, c.h);
            if p.is_null() {
                return whole;
            }
            let q = *p;
            Rect::new(c.x + q[0], c.y + q[1], q[2] - q[0], q[3] - q[1])
                .intersect(&whole)
                .unwrap_or(Rect::new(0, 0, 0, 0))
        };
        let a = read(r)
            .intersect(&read(clip))
            .unwrap_or(Rect::new(0, 0, 0, 0));
        let t = g.top_of(h);
        let Some(t) = g.tops.get_mut(&t) else {
            return a;
        };
        let a = a
            .intersect(&Rect::new(0, 0, t.w, t.h))
            .unwrap_or(Rect::new(0, 0, 0, 0));
        let from = Rect::new(a.x - dx, a.y - dy, a.w, a.h).intersect(&a);
        if let Some(f) = from {
            let w = t.w;
            let rows: Vec<i32> = if dy > 0 {
                (0..f.h).rev().collect()
            } else {
                (0..f.h).collect()
            };
            for y in rows {
                let s = ((f.y + y) * w + f.x) as usize;
                t.px.copy_within(
                    s..s + f.w as usize,
                    ((f.y + y + dy) * w + f.x + dx) as usize,
                );
            }
            t.dirty = true;
        }
        // What was scrolled in from nowhere is drawn anew.
        let kept = from.map(|f| Rect::new(f.x + dx, f.y + dy, f.w, f.h));
        let new = kept.map_or(vec![a], |k| without(vec![a], &k));
        let mut b = gdi::bounds(&new);
        // And what was waiting to be drawn has moved along.
        if let Some(d) = g.wins.get(&h).and_then(|w| w.dirty) {
            b = union(&b, &Rect::new(c.x + d.x + dx, c.y + d.y + dy, d.w, d.h));
            b = b.intersect(&a).unwrap_or(b);
        }
        b.x -= c.x;
        b.y -= c.y;
        g.dirty(h, Some(b), true);
        caret_draw(g, h, true);
        b
    })
}

/// SetWindowPos.
fn set_pos(h: u64, after: i64, x: i32, y: i32, w: i32, k: i32, f: u32) -> Bool {
    if !gui(|g| g.wins.contains_key(&h)) {
        set_error(1400);
        return 0;
    }
    if f & 4 == 0 {
        gui(|g| {
            let p = g.wins[&h].parent;
            if let Some(p) = g.wins.get_mut(&p)
                && let Some(i) = p.children.iter().position(|&c| c == h)
            {
                p.children.remove(i);
                let at = match after {
                    -2..=0 => 0,
                    1 => p.children.len(),
                    a => p
                        .children
                        .iter()
                        .position(|&c| c == a as u64)
                        .map_or(0, |i| i + 1),
                };
                p.children.insert(at, h);
            }
        });
    }
    move_to(
        h,
        (f & 2 == 0).then_some((x, y)),
        (f & 1 == 0).then_some((w, k)),
        true,
    );
    if f & 0x20 != 0 {
        gui(|g| g.dirty_all(h));
    }
    if f & 0x40 != 0 {
        show(h, true);
    }
    if f & 0x80 != 0 {
        show(h, false);
    }
    1
}

fn metric(i: i32) -> i32 {
    let (w, h) = screen();
    match i {
        0 | 16 | 78 => w,
        1 | 79 => h,
        17 => h - 74,
        61 => w,
        62 => h - 44,
        2 | 3 | 20 | 21 => BAR,
        // Borders and titles are the desktop's, outside the window.
        5 | 6 => 1,
        45 | 46 => 2,
        9 | 10 => BAR,
        11..=14 => 32,
        15 => MENU,
        49 | 50 => 16,
        30 | 31 => 28,
        36 | 37 => 4,
        38 | 39 => 100,
        43 => 3,
        19 | 75 => 1,
        80 | 81 => 1,
        68 | 69 => 4,
        28 | 34 => 120,
        29 | 35 => 60,
        71 | 72 => 13,
        _ => 0,
    }
}

unsafe fn with_text(p: u64, wide_: bool) -> String {
    match (p < 65536, wide_) {
        (true, _) => String::new(),
        (_, true) => wide(p as _),
        _ => narrow(p as _),
    }
}

api! { table;
    fn RegisterClassW(p: *const u8) -> u16 { register(p, true) }
    fn RegisterClassA(p: *const u8) -> u16 { register(p, false) }
    fn RegisterClassExW(p: *const u8) -> u16 { register_ex(p, true) }
    fn RegisterClassExA(p: *const u8) -> u16 { register_ex(p, false) }
    fn UnregisterClassW(n: u64, _i: u64) -> Bool { let n = class_name(n, true); gui(|g| g.classes.remove(&n.to_lowercase()).is_some()) as Bool }
    fn UnregisterClassA(n: u64, _i: u64) -> Bool { let n = class_name(n, false); gui(|g| g.classes.remove(&n.to_lowercase()).is_some()) as Bool }
    fn GetClassInfoExW(_i: u64, n: u64, to: *mut u64) -> Bool {
        let name = class_name(n, true);
        let Some(c) = gui(|g| g.classes.get(&name.to_lowercase()).cloned()) else { set_error(1411); return 0 };
        *(to as *mut [u32; 2]) = [80, c.style];
        *(to.add(1) as *mut [u64; 9]) = [c.proc, (c.extra as u64) << 32, c.instance, c.icon, c.cursor, c.brush, c.menu, n, c.icon];
        1
    }
    fn GetClassInfoW(_i: u64, n: u64, to: *mut u64) -> Bool {
        let mut b = [0u64; 10];
        if GetClassInfoExW(0, n, b.as_mut_ptr()) == 0 { return 0; }
        *to = b[0] >> 32;
        std::ptr::copy_nonoverlapping(b.as_ptr().add(1), to.add(1), 8);
        1
    }
    fn CreateWindowExW(ex: u32, c: u64, t: u64, style: u32, x: i32, y: i32, w: i32, h: i32, parent: u64, menu: u64, instance: u64, param: u64) -> u64 {
        create(New { ex, class: &class_name(c, true), text: &with_text(t, true), style, rect: [x, y, w, h], parent, menu, instance, param }, true)
    }
    fn CreateWindowExA(ex: u32, c: u64, t: u64, style: u32, x: i32, y: i32, w: i32, h: i32, parent: u64, menu: u64, instance: u64, param: u64) -> u64 {
        create(New { ex, class: &class_name(c, false), text: &with_text(t, false), style, rect: [x, y, w, h], parent, menu, instance, param }, false)
    }
    fn DestroyWindow(h: u64) -> Bool { destroy(h) as Bool }
    fn DefWindowProcW(h: u64, id: u32, w: u64, l: i64) -> i64 { default(h, id, w, l) }
    fn DefWindowProcA(h: u64, id: u32, w: u64, l: i64) -> i64 { call(DefWindowProcW as *const () as u64, true, false, h, id, w, l) }
    fn CallWindowProcW(f: u64, h: u64, id: u32, w: u64, l: i64) -> i64 { call(f, true, true, h, id, w, l) }
    fn CallWindowProcA(f: u64, h: u64, id: u32, w: u64, l: i64) -> i64 { call(f, controls::is_proc(f), false, h, id, w, l) }
    fn SendMessageW(h: u64, id: u32, w: u64, l: i64) -> i64 { send_as(h, id, w, l, true) }
    fn SendMessageA(h: u64, id: u32, w: u64, l: i64) -> i64 { send_as(h, id, w, l, false) }
    fn SendMessageTimeoutW(h: u64, id: u32, w: u64, l: i64, _f: u32, _t: u32, r: *mut i64) -> i64 {
        let v = send_as(h, id, w, l, true);
        if !r.is_null() { *r = v; }
        1
    }
    fn SendNotifyMessageW(h: u64, id: u32, w: u64, l: i64) -> Bool { send_as(h, id, w, l, true); 1 }
    fn PostMessageW(h: u64, id: u32, w: u64, l: i64) -> Bool {
        if h == 0 { return PostThreadMessageW(me(), id, w, l); }
        gui(|g| g.post(h, id, w, l)) as Bool
    }
    fn PostMessageA(h: u64, id: u32, w: u64, l: i64) -> Bool { PostMessageW(h, id, w, l) }
    fn PostThreadMessageW(t: u32, id: u32, w: u64, l: i64) -> Bool {
        gui(|g| { let m = g.message(0, id, w, l); g.queue(t).msgs.push_back(m); g.wake(t); });
        1
    }
    fn PostThreadMessageA(t: u32, id: u32, w: u64, l: i64) -> Bool { PostThreadMessageW(t, id, w, l) }
    fn PostQuitMessage(c: i32) { gui(|g| { g.queue(me()).quit = Some(c); g.wake(me()); }) }
    fn GetMessageW(to: *mut Msg, h: u64, a: u32, b: u32) -> Bool { *to = get(h, a, b); ((*to).id != WM_QUIT) as Bool }
    fn GetMessageA(to: *mut Msg, h: u64, a: u32, b: u32) -> Bool { GetMessageW(to, h, a, b) }
    fn PeekMessageW(to: *mut Msg, h: u64, a: u32, b: u32, f: u32) -> Bool {
        match pump(h, a, b, f & 1 != 0) {
            Some(m) => { *to = m; 1 }
            None => { gui(way::present); 0 }
        }
    }
    fn PeekMessageA(to: *mut Msg, h: u64, a: u32, b: u32, f: u32) -> Bool { PeekMessageW(to, h, a, b, f) }
    fn DispatchMessageW(m: *const Msg) -> i64 { dispatch(&*m, true) }
    fn DispatchMessageA(m: *const Msg) -> i64 { dispatch(&*m, false) }
    fn TranslateMessage(m: *const Msg) -> Bool {
        let m = *m;
        if m.id != WM_KEYDOWN && m.id != WM_SYSKEYDOWN { return 0; }
        gui(|g| {
            let mods = g.conn.as_ref().map_or(0, |c| c.mods);
            let caps = mods & 0x12;
            let held = |g: &Gui, k: usize, b: u32| if g.keys[k] & 0x80 != 0 { b } else { 0 };
            let mods = caps | held(g, 0x10, 1) | held(g, 0x11, 4);
            let Some(c) = typed(m.l as u32 >> 16 & 0xff, mods) else { return 0 };
            let id = if m.id == WM_KEYDOWN { WM_CHAR } else { WM_SYSCHAR };
            // Before what else waits.
            let n = g.message(m.window, id, c as u64, m.l);
            g.queue(me()).msgs.push_front(n);
            1
        })
    }
    fn WaitMessage() -> Bool { sleep(&[], u32::MAX); 1 }
    fn MsgWaitForMultipleObjects(n: u32, h: *const u64, _all: Bool, ms: u32, m: u32) -> u32 { MsgWaitForMultipleObjectsEx(n, h, ms, m, 0) }
    fn MsgWaitForMultipleObjectsEx(n: u32, h: *const u64, ms: u32, _m: u32, _f: u32) -> u32 {
        let list: Vec<_> = (0..n as usize).filter_map(|i| sync::waitable(*h.add(i))).collect();
        let end = (ms != u32::MAX).then(|| Instant::now() + Duration::from_millis(ms as u64));
        loop {
            if gui(|g| { let paint = needs_paint(g).is_some(); let q = g.queue(me()); paint || !q.msgs.is_empty() || !q.raws.is_empty() || !q.sent.is_empty() || q.quit.is_some() || q.timers.iter().any(|t| t.due <= Instant::now()) }) {
                return n;
            }
            let left = end.map_or(u32::MAX, |e| e.saturating_duration_since(Instant::now()).as_millis() as u32);
            match sleep(&list, left) {
                Some(i) if i < list.len() => return i as u32,
                _ if left == 0 => return 258,
                _ => {}
            }
        }
    }
    fn GetQueueStatus(_f: u32) -> u32 { gui(|g| { let q = g.queue(me()); (!q.msgs.is_empty() || !q.raws.is_empty()) as u32 * 0x40_0008 }) }
    fn GetInputState() -> Bool { gui(|g| !g.queue(me()).raws.is_empty()) as Bool }
    fn GetMessageTime() -> i32 { (kernel::times().0 / 10_000) as i32 }
    fn GetMessagePos() -> u32 { let (x, y) = gui(|g| g.cursor()); pack(x, y) as u32 }
    fn GetMessageExtraInfo() -> i64 { 0 }
    fn InSendMessage() -> Bool { 0 }
    fn ReplyMessage(_r: i64) -> Bool { 0 }
    fn RegisterWindowMessageW(n: *const u16) -> u32 { atom(&wide(n)) as u32 }
    fn RegisterWindowMessageA(n: *const u8) -> u32 { atom(&narrow(n)) as u32 }
    fn RegisterClipboardFormatW(n: *const u16) -> u32 { atom(&wide(n)) as u32 }
    fn RegisterClipboardFormatA(n: *const u8) -> u32 { atom(&narrow(n)) as u32 }
    fn GlobalAddAtomW(n: *const u16) -> u16 { atom(&wide(n)) }
    fn GlobalDeleteAtom(_a: u16) -> u16 { 0 }
    fn SetCoalescableTimer(h: u64, id: u64, ms: u32, f: u64, _t: u32) -> u64 { SetTimer(h, id, ms, f) }
    fn SetTimer(h: u64, id: u64, ms: u32, f: u64) -> u64 {
        let every = Duration::from_millis(ms.max(10) as u64);
        gui(|g| {
            let t = g.wins.get(&h).map_or(me(), |w| w.thread);
            let id = if h == 0 { g.handle() } else { id };
            let q = g.queue(t);
            q.timers.retain(|t| (t.window, t.id) != (h, id));
            q.timers.push(Timer { window: h, id, every, due: Instant::now() + every, f });
            g.wake(t);
            id.max(1)
        })
    }
    fn KillTimer(h: u64, id: u64) -> Bool {
        gui(|g| {
            let t = g.wins.get(&h).map_or(me(), |w| w.thread);
            let q = g.queue(t);
            let n = q.timers.len();
            q.timers.retain(|t| (t.window, t.id) != (h, id));
            (q.timers.len() < n) as Bool
        })
    }

    fn ShowWindow(h: u64, how: i32) -> Bool {
        let was = show(h, how != 0);
        match how {
            3 => gui(|g| way::state(g, h, 9)),
            2 | 6 | 7 | 11 => gui(|g| way::state(g, h, 13)),
            9 | 1 if gui(|g| g.wins.get(&h).is_some_and(|w| w.big)) => gui(|g| way::state(g, h, 10)),
            _ => {}
        }
        was as Bool
    }
    fn ShowWindowAsync(h: u64, how: i32) -> Bool { ShowWindow(h, how) }
    fn UpdateWindow(h: u64) -> Bool {
        if gui(|g| g.shown(h) && g.wins[&h].dirty.is_some()) { send(h, WM_PAINT, 0, 0); }
        for c in list(h) { if h != 0 { UpdateWindow(c); } }
        1
    }
    fn SetWindowPos(h: u64, after: i64, x: i32, y: i32, w: i32, k: i32, f: u32) -> Bool { set_pos(h, after, x, y, w, k, f) }
    fn MoveWindow(h: u64, x: i32, y: i32, w: i32, k: i32, _r: Bool) -> Bool { set_pos(h, 0, x, y, w, k, 4) }
    fn BeginDeferWindowPos(_n: i32) -> u64 { 1 }
    fn DeferWindowPos(d: u64, h: u64, after: i64, x: i32, y: i32, w: i32, k: i32, f: u32) -> u64 { set_pos(h, after, x, y, w, k, f); d }
    fn EndDeferWindowPos(_d: u64) -> Bool { 1 }
    fn BringWindowToTop(h: u64) -> Bool { set_pos(h, 0, 0, 0, 0, 0, 3) }
    fn SetForegroundWindow(_h: u64) -> Bool { 1 }
    fn GetForegroundWindow() -> u64 { gui(|g| g.active) }
    fn SetActiveWindow(h: u64) -> u64 { let was = gui(|g| g.active); activate(h); was }
    fn GetActiveWindow() -> u64 { gui(|g| g.active) }
    fn AllowSetForegroundWindow(_p: u32) -> Bool { 1 }
    fn FlashWindow(_h: u64, _i: Bool) -> Bool { 0 }
    fn FlashWindowEx(_p: u64) -> Bool { 0 }
    fn SetFocus(h: u64) -> u64 { focus(h) }
    fn GetFocus() -> u64 { gui(|g| g.focus) }
    fn SetCapture(h: u64) -> u64 { let was = gui(|g| std::mem::replace(&mut g.capture, h)); if was != 0 && was != h { send(was, WM_CAPTURECHANGED, 0, h as i64); } was }
    fn GetCapture() -> u64 { gui(|g| g.capture) }
    fn ReleaseCapture() -> Bool {
        let was = gui(|g| std::mem::take(&mut g.capture));
        if was != 0 { send(was, WM_CAPTURECHANGED, 0, 0); }
        1
    }
    fn EnableWindow(h: u64, on: Bool) -> Bool {
        let Some(was) = gui(|g| {
            let w = g.wins.get_mut(&h)?;
            let was = w.style & WS_DISABLED != 0;
            w.style = w.style & !WS_DISABLED | if on == 0 { WS_DISABLED } else { 0 };
            Some(was)
        }) else { return 0 };
        if was != (on == 0) {
            send(h, WM_ENABLE, on as u64, 0);
            gui(|g| g.dirty(h, None, true));
        }
        was as Bool
    }
    fn IsWindowEnabled(h: u64) -> Bool { gui(|g| g.wins.get(&h).is_some_and(|w| w.style & WS_DISABLED == 0)) as Bool }
    fn IsWindow(h: u64) -> Bool { gui(|g| g.wins.contains_key(&h)) as Bool }
    fn IsWindowVisible(h: u64) -> Bool { gui(|g| g.shown(h)) as Bool }
    fn IsWindowUnicode(h: u64) -> Bool { gui(|g| g.wins.get(&h).is_some_and(|w| w.wide)) as Bool }
    fn IsIconic(_h: u64) -> Bool { 0 }
    fn IsZoomed(h: u64) -> Bool { gui(|g| g.wins.get(&h).is_some_and(|w| w.big)) as Bool }
    fn IsChild(p: u64, h: u64) -> Bool {
        gui(|g| {
            let mut at = h;
            while let Some(w) = g.wins.get(&at) && w.style & WS_CHILD != 0 {
                at = w.parent;
                if at == p { return 1; }
            }
            0
        })
    }
    fn GetParent(h: u64) -> u64 { gui(|g| g.wins.get(&h).map_or(0, |w| if w.style & WS_CHILD != 0 { w.parent } else { w.owner })) }
    fn GetAncestor(h: u64, f: u32) -> u64 { if f == 1 { GetParent(h) } else { gui(|g| g.top_of(h)) } }
    fn SetParent(h: u64, p: u64) -> u64 {
        gui(|g| {
            let Some(w) = g.wins.get_mut(&h) else { return 0 };
            let was = std::mem::replace(&mut w.parent, p);
            if let Some(o) = g.wins.get_mut(&was) { o.children.retain(|&c| c != h); }
            if let Some(n) = g.wins.get_mut(&p) { n.children.push(h); }
            g.dirty_all(h);
            was
        })
    }
    fn GetWindow(h: u64, f: u32) -> u64 {
        gui(|g| {
            let Some(w) = g.wins.get(&h) else { return 0 };
            if f == 4 { return w.owner; }
            if f == 5 { return w.children.first().copied().unwrap_or(0); }
            let rev: Vec<u64> = g.order.iter().rev().copied().collect();
            let l = g.wins.get(&w.parent).filter(|_| w.style & WS_CHILD != 0).map_or(&rev, |p| &p.children);
            let i = l.iter().position(|&c| c == h).unwrap_or(0);
            let v = match f { 0 => l.first(), 1 => l.last(), 2 => l.get(i + 1), _ => i.checked_sub(1).and_then(|i| l.get(i)) };
            v.copied().unwrap_or(0)
        })
    }
    fn GetTopWindow(h: u64) -> u64 { list(h).first().copied().unwrap_or(0) }
    fn GetDesktopWindow() -> u64 { 0x1_0000 }
    fn GetShellWindow() -> u64 { 0 }
    fn GetLastActivePopup(h: u64) -> u64 { h }
    fn EnumWindows(f: u64, l: i64) -> Bool { EnumChildWindows(0, f, l) }
    fn EnumThreadWindows(_t: u32, f: u64, l: i64) -> Bool { EnumChildWindows(0, f, l) }
    fn EnumChildWindows(h: u64, f: u64, l: i64) -> Bool {
        let f: unsafe extern "win64" fn(u64, i64) -> Bool = std::mem::transmute(f);
        for c in all_below(h) { if f(c, l) == 0 { return 0; } }
        1
    }
    fn FindWindowW(c: u64, t: u64) -> u64 {
        let (c, t) = (class_name(c, true), with_text(t, true));
        gui(|g| g.order.iter().copied().find(|h| {
            let w = &g.wins[h];
            (c.is_empty() || w.class.name.eq_ignore_ascii_case(&c)) && (t.is_empty() || w.text == t)
        }).unwrap_or(0))
    }
    fn FindWindowA(c: u64, t: u64) -> u64 { let (c, t) = (utf16(&class_name(c, false)), utf16(&with_text(t, false))); FindWindowW(c.as_ptr() as u64, t.as_ptr() as u64) }
    fn FindWindowExW(p: u64, after: u64, c: u64, t: u64) -> u64 {
        let (c, t) = (class_name(c, true), with_text(t, true));
        let l = list(p);
        let from = l.iter().position(|&x| x == after).map_or(0, |i| i + 1);
        gui(|g| l[from..].iter().copied().find(|h| {
            let w = &g.wins[h];
            (c.is_empty() || w.class.name.eq_ignore_ascii_case(&c)) && (t.is_empty() || w.text == t)
        }).unwrap_or(0))
    }
    fn WindowFromPoint(p: i64) -> u64 {
        let p = (p as i32, (p >> 32) as i32);
        gui(|g| g.order.iter().rev().copied().find(|h| g.wins[h].rect.contains(p.0, p.1)).map_or(0, |h| {
            let r = g.wins[&h].rect;
            g.hit(h, p.0 - r.x, p.1 - r.y).0
        }))
    }
    fn ChildWindowFromPoint(h: u64, p: i64) -> u64 {
        let p = (p as i32, (p >> 32) as i32);
        gui(|g| g.wins.get(&h).map_or(0, |w| w.children.iter().copied().find(|c| g.wins[c].rect.contains(p.0, p.1)).unwrap_or(h)))
    }
    fn GetWindowThreadProcessId(h: u64, p: *mut u32) -> u32 {
        if !p.is_null() { *p = std::process::id(); }
        gui(|g| g.wins.get(&h).map_or(0, |w| w.thread))
    }
    fn AttachThreadInput(_a: u32, _b: u32, _on: Bool) -> Bool { 1 }

    fn GetClientRect(h: u64, to: *mut [i32; 4]) -> Bool { let r = if gui(|g| g.wins.contains_key(&h)) { gui(|g| g.place(h, true)) } else { on_screen(0, true) }; *to = [0, 0, r.w, r.h]; 1 }
    fn GetWindowRect(h: u64, to: *mut [i32; 4]) -> Bool { *to = rect4(on_screen(h, false)); 1 }
    fn ClientToScreen(h: u64, p: *mut (i32, i32)) -> Bool { let r = on_screen(h, true); *p = ((*p).0 + r.x, (*p).1 + r.y); 1 }
    fn ScreenToClient(h: u64, p: *mut (i32, i32)) -> Bool { let r = on_screen(h, true); *p = ((*p).0 - r.x, (*p).1 - r.y); 1 }
    fn MapWindowPoints(a: u64, b: u64, p: *mut (i32, i32), n: u32) -> i32 {
        let place = |h| if h == 0 { Rect::new(0, 0, 0, 0) } else { on_screen(h, true) };
        let (a, b) = (place(a), place(b));
        for i in 0..n as usize { let q = &mut *p.add(i); *q = (q.0 + a.x - b.x, q.1 + a.y - b.y); }
        pack(a.x - b.x, a.y - b.y) as i32
    }
    fn AdjustWindowRect(r: *mut [i32; 4], _s: u32, menu: Bool) -> Bool { if menu != 0 { (*r)[1] -= MENU; } 1 }
    fn AdjustWindowRectEx(r: *mut [i32; 4], s: u32, menu: Bool, ex: u32) -> Bool {
        let b = if s & WS_CHILD == 0 { 0 } else if ex & 0x200 != 0 { 2 } else { (s & WS_BORDER != 0) as i32 };
        *r = [(*r)[0] - b, (*r)[1] - b, (*r)[2] + b, (*r)[3] + b];
        AdjustWindowRect(r, s, menu)
    }
    fn AdjustWindowRectExForDpi(r: *mut [i32; 4], s: u32, menu: Bool, ex: u32, _d: u32) -> Bool { AdjustWindowRectEx(r, s, menu, ex) }
    fn GetWindowPlacement(h: u64, to: *mut i32) -> Bool {
        let r = gui(|g| g.wins.get(&h).map(|w| (w.rect, w.big)));
        let Some((r, big)) = r else { return 0 };
        *(to as *mut [i32; 11]) = [44, 0, if big { 3 } else { 1 }, -1, -1, -1, -1, r.x, r.y, r.x + r.w, r.y + r.h];
        1
    }
    fn SetWindowPlacement(h: u64, p: *const i32) -> Bool {
        let p = *(p as *const [i32; 11]);
        set_pos(h, 0, p[7], p[8], p[9] - p[7], p[10] - p[8], 4);
        ShowWindow(h, p[2]);
        1
    }
    fn GetWindowTextW(h: u64, to: *mut u16, n: i32) -> i32 { if n > 0 { *to = 0; } send(h, WM_GETTEXT, n as u64, to as i64) as i32 }
    fn GetWindowTextA(h: u64, to: *mut u8, n: i32) -> i32 { if n > 0 { *to = 0; } send_as(h, WM_GETTEXT, n as u64, to as i64, false) as i32 }
    fn GetWindowTextLengthW(h: u64) -> i32 { send(h, WM_GETTEXTLENGTH, 0, 0) as i32 }
    fn GetWindowTextLengthA(h: u64) -> i32 { let mut b = vec![0u8; 65536]; GetWindowTextA(h, b.as_mut_ptr(), 65536) }
    fn SetWindowTextW(h: u64, s: *const u16) -> Bool { send(h, WM_SETTEXT, 0, s as i64); 1 }
    fn SetWindowTextA(h: u64, s: *const u8) -> Bool { send_as(h, WM_SETTEXT, 0, s as i64, false); 1 }
    fn GetClassNameW(h: u64, to: *mut u16, n: i32) -> i32 { let c = gui(|g| g.wins.get(&h).map_or(String::new(), |w| w.class.name.clone())); cut_wide(&c, to, n as usize) }
    fn GetClassNameA(h: u64, to: *mut u8, n: i32) -> i32 { let c = gui(|g| g.wins.get(&h).map_or(String::new(), |w| w.class.name.clone())); put_bytes(c.as_bytes(), to, n as usize) as i32 }
    fn RealGetWindowClassW(h: u64, to: *mut u16, n: u32) -> u32 { GetClassNameW(h, to, n as i32) as u32 }
    fn GetWindowLongW(h: u64, i: i32) -> i32 { long(h, i, None, false, true) as i32 }
    fn GetWindowLongA(h: u64, i: i32) -> i32 { long(h, i, None, false, false) as i32 }
    fn SetWindowLongW(h: u64, i: i32, v: i32) -> i32 { long(h, i, Some(v as i64), false, true) as i32 }
    fn SetWindowLongA(h: u64, i: i32, v: i32) -> i32 { long(h, i, Some(v as i64), false, false) as i32 }
    fn GetWindowLongPtrW(h: u64, i: i32) -> i64 { long(h, i, None, true, true) }
    fn GetWindowLongPtrA(h: u64, i: i32) -> i64 { long(h, i, None, true, false) }
    fn SetWindowLongPtrW(h: u64, i: i32, v: i64) -> i64 { long(h, i, Some(v), true, true) }
    fn SetWindowLongPtrA(h: u64, i: i32, v: i64) -> i64 { long(h, i, Some(v), true, false) }
    fn GetClassLongPtrW(h: u64, i: i32) -> i64 { class_long(h, i, None) }
    fn GetClassLongPtrA(h: u64, i: i32) -> i64 { class_long(h, i, None) }
    fn SetClassLongPtrW(h: u64, i: i32, v: i64) -> i64 { class_long(h, i, Some(v)) }
    fn SetClassLongPtrA(h: u64, i: i32, v: i64) -> i64 { class_long(h, i, Some(v)) }
    fn GetClassLongW(h: u64, i: i32) -> u32 { class_long(h, i, None) as u32 }
    fn SetPropW(h: u64, n: u64, v: u64) -> Bool { let n = class_name(n, true); gui(|g| g.wins.get_mut(&h).map(|w| w.props.insert(n, v)).is_some()) as Bool }
    fn GetPropW(h: u64, n: u64) -> u64 { let n = class_name(n, true); gui(|g| g.wins.get(&h).and_then(|w| w.props.get(&n).copied())).unwrap_or(0) }
    fn RemovePropW(h: u64, n: u64) -> u64 { let n = class_name(n, true); gui(|g| g.wins.get_mut(&h).and_then(|w| w.props.remove(&n))).unwrap_or(0) }
    fn SetPropA(h: u64, n: u64, v: u64) -> Bool { let n = class_name(n, false); gui(|g| g.wins.get_mut(&h).map(|w| w.props.insert(n, v)).is_some()) as Bool }
    fn GetPropA(h: u64, n: u64) -> u64 { let n = class_name(n, false); gui(|g| g.wins.get(&h).and_then(|w| w.props.get(&n).copied())).unwrap_or(0) }
    fn RemovePropA(h: u64, n: u64) -> u64 { let n = class_name(n, false); gui(|g| g.wins.get_mut(&h).and_then(|w| w.props.remove(&n))).unwrap_or(0) }

    fn BeginPaint(h: u64, to: *mut u8) -> u64 { begin_paint(h, to) }
    fn EndPaint(h: u64, p: *const u64) -> Bool { end_paint(h, *p); 1 }
    fn GetDC(h: u64) -> u64 {
        gui(|g| {
            if g.wins.contains_key(&h) {
                caret_draw(g, h, false);
                let own = g.wins[&h].class.style & 0x20 != 0;
                let old = g.dcs.iter().find(|(_, d)| own && d.own && d.window == h).map(|d| *d.0);
                return old.unwrap_or_else(|| {
                    let k = g.window_dc(h, true, false);
                    g.dcs.get_mut(&k).unwrap().own = own;
                    k
                });
            }
            // The screen itself is the desktop's: nothing shows there.
            let d = Dc::new(Target::Memory, 0, (0, 0), Vec::new());
            g.new_dc(d)
        })
    }
    fn GetDCEx(h: u64, _r: u64, f: u32) -> u64 { if f & 1 != 0 { GetWindowDC(h) } else { GetDC(h) } }
    fn GetWindowDC(h: u64) -> u64 { if gui(|g| g.wins.contains_key(&h)) { gui(|g| g.window_dc(h, false, true)) } else { GetDC(0) } }
    fn ReleaseDC(_h: u64, dc: u64) -> i32 {
        gui(|g| {
            let Some((w, own)) = g.dcs.get(&dc).map(|d| (d.window, d.own)) else { return };
            if !own {
                g.dcs.remove(&dc);
            }
            caret_draw(g, w, true);
            way::present(g);
        });
        1
    }
    fn WindowFromDC(dc: u64) -> u64 { gui(|g| g.dcs.get(&dc).map_or(0, |d| d.window)) }
    fn InvalidateRect(h: u64, r: *const [i32; 4], erase: Bool) -> Bool {
        let q = (!r.is_null()).then(|| { let q = *r; Rect::new(q[0], q[1], q[2] - q[0], q[3] - q[1]) });
        gui(|g| g.dirty(h, q, erase != 0));
        1
    }
    fn InvalidateRgn(h: u64, _r: u64, erase: Bool) -> Bool { InvalidateRect(h, std::ptr::null(), erase) }
    fn ValidateRect(h: u64, r: *const [i32; 4]) -> Bool { if r.is_null() { gui(|g| g.wins.get_mut(&h).map(|w| w.dirty = None)); } 1 }
    fn ValidateRgn(h: u64, _r: u64) -> Bool { ValidateRect(h, std::ptr::null()) }
    fn GetUpdateRect(h: u64, to: *mut [i32; 4], _e: Bool) -> Bool {
        let r = gui(|g| g.wins.get(&h).and_then(|w| w.dirty));
        if !to.is_null() { *to = rect4(r.unwrap_or(Rect::new(0, 0, 0, 0))); }
        r.is_some() as Bool
    }
    fn RedrawWindow(h: u64, r: *const [i32; 4], _g: u64, f: u32) -> Bool {
        if f & 1 != 0 {
            if f & 0x80 != 0 { gui(|g| g.dirty_all(h)); } else { InvalidateRect(h, r, (f & 4) as Bool); }
        }
        if f & 0x400 != 0 { gui(|g| g.wins.get_mut(&h).map(|w| w.edge = true)); }
        if f & 0x100 != 0 { UpdateWindow(h); }
        1
    }
    fn LockWindowUpdate(_h: u64) -> Bool { 1 }
    fn ScrollWindow(h: u64, dx: i32, dy: i32, r: *const [i32; 4], c: *const [i32; 4]) -> Bool { scroll_window(h, dx, dy, r, c, true); 1 }
    fn ScrollWindowEx(h: u64, dx: i32, dy: i32, r: *const [i32; 4], c: *const [i32; 4], _g: u64, to: *mut [i32; 4], f: u32) -> i32 {
        let b = scroll_window(h, dx, dy, r, c, f & 1 != 0);
        if !to.is_null() { *to = rect4(b); }
        2
    }
    fn SetScrollInfo(h: u64, bar: i32, p: *const u32, redraw: Bool) -> i32 { let d = which(h, bar); scroll_set(h, d, p, redraw != 0) }
    fn GetScrollInfo(h: u64, bar: i32, p: *mut i32) -> Bool {
        let d = which(h, bar);
        let Some(s) = gui(|g| g.wins.get(&h).map(|w| w.scroll[d as usize])) else { return 0 };
        let f = *p.add(1);
        if f & 1 != 0 { (*p.add(2), *p.add(3)) = (s.min, s.max); }
        if f & 2 != 0 { *p.add(4) = s.page; }
        if f & 4 != 0 { *p.add(5) = s.pos; }
        if f & 16 != 0 { *p.add(6) = s.track; }
        1
    }
    fn SetScrollPos(h: u64, bar: i32, pos: i32, redraw: Bool) -> i32 {
        let was = GetScrollPos(h, bar);
        SetScrollInfo(h, bar, [28, 4, 0, 0, 0, pos as u32, 0].as_ptr(), redraw);
        was
    }
    fn GetScrollPos(h: u64, bar: i32) -> i32 { let d = which(h, bar); gui(|g| g.wins.get(&h).map_or(0, |w| w.scroll[d as usize].pos)) }
    fn SetScrollRange(h: u64, bar: i32, a: i32, b: i32, redraw: Bool) -> Bool { SetScrollInfo(h, bar, [28, 1, a as u32, b as u32, 0, 0, 0].as_ptr(), redraw); 1 }
    fn GetScrollRange(h: u64, bar: i32, a: *mut i32, b: *mut i32) -> Bool {
        let d = which(h, bar);
        (*a, *b) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.scroll[d as usize].min, w.scroll[d as usize].max)));
        1
    }
    fn ShowScrollBar(h: u64, bar: i32, on: Bool) -> Bool {
        if bar == 2 { ShowWindow(h, on); return 1; }
        let bits = match bar { 0 => WS_HSCROLL, 1 => WS_VSCROLL, _ => WS_HSCROLL | WS_VSCROLL };
        gui(|g| { if let Some(w) = g.wins.get_mut(&h) { w.style = if on != 0 { w.style | bits } else { w.style & !bits }; } g.dirty_all(h); });
        send_size(h);
        1
    }
    fn EnableScrollBar(_h: u64, _b: u32, _a: u32) -> Bool { 1 }

    fn CreateCaret(h: u64, _b: u64, w: i32, k: i32) -> Bool {
        gui(|g| {
            let old = g.caret.window;
            caret_draw(g, old, false);
            g.caret = Caret { window: h, size: (w.max(1), k), hidden: 1, ..Caret::default() };
        });
        1
    }
    fn DestroyCaret() -> Bool { gui(|g| { let h = g.caret.window; caret_draw(g, h, false); g.caret = Caret::default(); }); 1 }
    fn SetCaretPos(x: i32, y: i32) -> Bool { let h = gui(|g| g.caret.window); caret_move(h, x, y); 1 }
    fn GetCaretPos(to: *mut (i32, i32)) -> Bool { *to = gui(|g| g.caret.at); 1 }
    fn ShowCaret(_h: u64) -> Bool { gui(|g| { g.caret.hidden = (g.caret.hidden - 1).max(0); let h = g.caret.window; caret_draw(g, h, true); }); 1 }
    fn HideCaret(_h: u64) -> Bool { gui(|g| { let h = g.caret.window; caret_draw(g, h, false); g.caret.hidden += 1; }); 1 }
    fn GetCaretBlinkTime() -> u32 { 530 }

    fn GetCursorPos(to: *mut (i32, i32)) -> Bool { *to = gui(|g| g.cursor()); 1 }
    fn SetCursorPos(_x: i32, _y: i32) -> Bool { 1 }
    fn SetCursor(c: u64) -> u64 { c }
    fn GetCursor() -> u64 { 0 }
    fn ShowCursor(on: Bool) -> i32 { on - 1 }
    fn ClipCursor(_r: u64) -> Bool { 1 }
    fn TrackMouseEvent(p: *mut u32) -> Bool {
        let (f, h) = (*p.add(1), *(p.add(2) as *const u64));
        if f & 2 != 0 { gui(|g| g.wins.get_mut(&h).map(|w| w.leave = f & 0x8000_0000 == 0)); }
        1
    }
    fn _TrackMouseEvent(p: *mut u32) -> Bool { TrackMouseEvent(p) }
    fn GetDoubleClickTime() -> u32 { 500 }
    fn SwapMouseButton(_s: Bool) -> Bool { 0 }
    fn DragDetect(_h: u64, _p: u64) -> Bool { 0 }
    fn GetKeyState(k: i32) -> i16 {
        gui(|g| {
            let v = g.keys[match k as usize & 0xff { 0xa0 | 0xa1 => 0x10, 0xa2 | 0xa3 => 0x11, 0xa4 | 0xa5 => 0x12, k => k }];
            if v & 0x80 != 0 { (0xff80u16 as i16) | (v & 1) as i16 } else { (v & 1) as i16 }
        })
    }
    fn GetAsyncKeyState(k: i32) -> i16 { gui(way::present); if GetKeyState(k) < 0 { i16::MIN } else { 0 } }
    fn GetKeyboardState(to: *mut [u8; 256]) -> Bool { *to = gui(|g| g.keys); 1 }
    fn SetKeyboardState(p: *const [u8; 256]) -> Bool { gui(|g| g.keys = *p); 1 }
    fn MapVirtualKeyW(v: u32, how: u32) -> u32 {
        match how {
            0 | 4 => (1..128).find(|&c| virtual_key(c) == v).unwrap_or(0),
            1 | 3 => virtual_key(v & 0xff),
            _ => (1..128).find(|&c| virtual_key(c) == v).and_then(|c| typed(c, 1)).map_or(0, |c| c as u32),
        }
    }
    fn MapVirtualKeyA(v: u32, how: u32) -> u32 { MapVirtualKeyW(v, how) }
    fn VkKeyScanW(c: u16) -> i16 {
        for m in [0, 1] {
            if let Some(k) = (1..128).find(|&k| typed(k, m) == Some(c)) { return virtual_key(k) as i16 | (m as i16) << 8; }
        }
        -1
    }
    fn ToUnicode(_v: u32, scan: u32, s: *const u8, to: *mut u16, _n: i32, _f: u32) -> i32 {
        let m = (*s.add(0x10) >> 7) as u32 | ((*s.add(0x11) >> 7) as u32 * 4);
        match typed(scan & 0xff, m) { Some(c) => { *to = c; 1 } None => 0 }
    }
    fn GetKeyNameTextW(l: i32, to: *mut u16, n: i32) -> i32 {
        let s = match virtual_key(l as u32 >> 16 & 0xff) {
            v @ 0x30..=0x5a => char::from(v as u8).to_string(),
            v @ 0x70..=0x7b => format!("F{}", v - 0x6f),
            0x0d => "Enter".into(), 0x1b => "Esc".into(), 0x20 => "Space".into(), 0x10 => "Shift".into(),
            0x11 => "Ctrl".into(), 0x12 => "Alt".into(), 0x09 => "Tab".into(), 0x25 => "Left".into(),
            0x26 => "Up".into(), 0x27 => "Right".into(), 0x28 => "Down".into(), _ => String::new(),
        };
        cut_wide(&s, to, n as usize)
    }
    fn GetKeyboardLayout(_t: u32) -> u64 { 0x0409_0409 }
    fn RegisterHotKey(_h: u64, _i: i32, _m: u32, _v: u32) -> Bool { 1 }
    fn UnregisterHotKey(_h: u64, _i: i32) -> Bool { 1 }
    fn SetWindowsHookExW(_i: i32, _f: u64, _m: u64, _t: u32) -> u64 { 1 }
    fn SetWindowsHookExA(_i: i32, _f: u64, _m: u64, _t: u32) -> u64 { 1 }
    fn UnhookWindowsHookEx(_h: u64) -> Bool { 1 }
    fn CallNextHookEx(_h: u64, _c: i32, _w: u64, _l: i64) -> i64 { 0 }

    fn GetSystemMetrics(i: i32) -> i32 { metric(i) }
    fn GetSystemMetricsForDpi(i: i32, _d: u32) -> i32 { metric(i) }
    fn GetDpiForWindow(_h: u64) -> u32 { 96 }
    fn GetDpiForSystem() -> u32 { 96 }
    fn SetProcessDPIAware() -> Bool { 1 }
    fn SetProcessDpiAwarenessContext(_c: u64) -> Bool { 1 }
    fn SetProcessDpiAwareness(_c: u32) -> i32 { 0 }
    fn SystemParametersInfoW(what: u32, _n: u32, to: *mut u8, _f: u32) -> Bool {
        match what {
            0x30 => { let (w, h) = screen(); *(to as *mut [i32; 4]) = [0, 0, w, h - 44]; }
            0x68 => *(to as *mut u32) = 3,
            0x29 => {
                // NONCLIENTMETRICS: numbers, and the fonts of its parts.
                let i = to as *mut i32;
                *(i.add(1) as *mut [i32; 5]) = [1, BAR, BAR, 30, 30];
                *(to.add(116) as *mut [i32; 2]) = [22, 22];
                *(to.add(216) as *mut [i32; 2]) = [22, MENU - 1];
                for at in [24, 124, 224, 316, 408] { gdi::GetObjectW(gdi::stock(17), 92, to.add(at)); }
            }
            0x1f => _ = gdi::GetObjectW(gdi::stock(17), 92, to),
            0x25 | 0x4a | 0x5a | 0x1022 | 0x1042 => *(to as *mut u32) = 0,
            _ => return 0,
        }
        1
    }
    fn SystemParametersInfoA(what: u32, n: u32, to: *mut u8, f: u32) -> Bool { if matches!(what, 0x29 | 0x1f) { 0 } else { SystemParametersInfoW(what, n, to, f) } }
    fn MonitorFromWindow(_h: u64, _f: u32) -> u64 { 0x1_0001 }
    fn MonitorFromPoint(_p: u64, _f: u32) -> u64 { 0x1_0001 }
    fn MonitorFromRect(_p: u64, _f: u32) -> u64 { 0x1_0001 }
    fn GetMonitorInfoW(_m: u64, to: *mut u8) -> Bool { monitor(to) }
    fn GetMonitorInfoA(_m: u64, to: *mut u8) -> Bool { monitor(to) }
    fn EnumDisplayMonitors(_d: u64, _r: u64, f: u64, l: i64) -> Bool {
        let f: unsafe extern "win64" fn(u64, u64, *const [i32; 4], i64) -> Bool = std::mem::transmute(f);
        let (w, h) = screen();
        f(0x1_0001, 0, &[0, 0, w, h], l)
    }
    fn EnumDisplaySettingsW(_d: u64, i: u32, to: *mut u8) -> Bool {
        if i != 0 && i < u32::MAX - 1 { return 0; }
        let (w, h) = screen();
        *(to.add(168) as *mut [u32; 5]) = [32, w as u32, h as u32, 0, 60];
        1
    }
    fn ChangeDisplaySettingsW(_p: u64, _f: u32) -> i32 { 0 }
    fn MessageBeep(_t: u32) -> Bool { 1 }
    fn GetProcessWindowStation() -> u64 { 1 }
    fn GetUserObjectInformationW(_h: u64, _i: i32, _p: u64, _n: u32, _r: u64) -> Bool { 0 }
    fn SetLayeredWindowAttributes(_h: u64, _c: u32, _a: u8, _f: u32) -> Bool { 1 }
    fn SetWindowRgn(_h: u64, _r: u64, _d: Bool) -> i32 { 1 }
    fn AnimateWindow(h: u64, _ms: u32, f: u32) -> Bool { show(h, f & 0x1_0000 == 0); 1 }
    fn DwmSetWindowAttribute(_h: u64, _a: u32, _p: u64, _n: u32) -> i32 { 0 }
    fn DwmExtendFrameIntoClientArea(_h: u64, _m: u64) -> i32 { 0 }
    fn DwmIsCompositionEnabled(p: *mut Bool) -> i32 { *p = 1; 0 }
    fn DwmFlush() -> i32 { 0 }
    fn SetWindowTheme(_h: u64, _a: u64, _b: u64) -> i32 { 0 }
    fn OpenThemeData(_h: u64, _c: u64) -> u64 { 0 }
    fn CloseThemeData(_t: u64) -> i32 { 0 }
    fn IsThemeActive() -> Bool { 0 }
    fn IsAppThemed() -> Bool { 0 }

    fn OpenClipboard(_h: u64) -> Bool { 1 }
    fn CloseClipboard() -> Bool { 1 }
    fn EmptyClipboard() -> Bool { 1 }
    fn IsClipboardFormatAvailable(f: u32) -> Bool { matches!(f, 1 | 13) as Bool }
    fn CountClipboardFormats() -> i32 { 1 }
    fn GetClipboardData(f: u32) -> u64 {
        if !matches!(f, 1 | 13) { return 0; }
        let Some(s) = paste() else { return 0 };
        let b: Vec<u8> = if f == 13 { utf16(&s).iter().flat_map(|c| c.to_ne_bytes()).collect() } else { [s.as_bytes(), &[0]].concat() };
        let p = kernel::heap(0, b.len(), false);
        std::ptr::copy_nonoverlapping(b.as_ptr(), p as *mut u8, b.len());
        p
    }
    fn SetClipboardData(f: u32, p: u64) -> u64 {
        match f { 13 => copy(&wide(p as _)), 1 | 7 => copy(&narrow(p as _)), _ => {} }
        p
    }

    fn SetRect(r: *mut [i32; 4], a: i32, b: i32, c: i32, d: i32) -> Bool { *r = [a, b, c, d]; 1 }
    fn SetRectEmpty(r: *mut [i32; 4]) -> Bool { *r = [0; 4]; 1 }
    fn CopyRect(to: *mut [i32; 4], r: *const [i32; 4]) -> Bool { *to = *r; 1 }
    fn InflateRect(r: *mut [i32; 4], x: i32, y: i32) -> Bool { let q = *r; *r = [q[0] - x, q[1] - y, q[2] + x, q[3] + y]; 1 }
    fn OffsetRect(r: *mut [i32; 4], x: i32, y: i32) -> Bool { let q = *r; *r = [q[0] + x, q[1] + y, q[2] + x, q[3] + y]; 1 }
    fn IsRectEmpty(r: *const [i32; 4]) -> Bool { let q = *r; (q[2] <= q[0] || q[3] <= q[1]) as Bool }
    fn EqualRect(a: *const [i32; 4], b: *const [i32; 4]) -> Bool { (*a == *b) as Bool }
    fn PtInRect(r: *const [i32; 4], p: i64) -> Bool { let (q, p) = (*r, (p as i32, (p >> 32) as i32)); (p.0 >= q[0] && p.0 < q[2] && p.1 >= q[1] && p.1 < q[3]) as Bool }
    fn IntersectRect(to: *mut [i32; 4], a: *const [i32; 4], b: *const [i32; 4]) -> Bool {
        let (a, b) = (*a, *b);
        let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
        let on = r[0] < r[2] && r[1] < r[3];
        *to = if on { r } else { [0; 4] };
        on as Bool
    }
    fn UnionRect(to: *mut [i32; 4], a: *const [i32; 4], b: *const [i32; 4]) -> Bool {
        *to = match (IsRectEmpty(a) != 0, IsRectEmpty(b) != 0) {
            (true, _) => *b,
            (_, true) => *a,
            _ => { let (a, b) = (*a, *b); [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])] }
        };
        1 - IsRectEmpty(to)
    }
    fn SubtractRect(to: *mut [i32; 4], a: *const [i32; 4], _b: *const [i32; 4]) -> Bool { *to = *a; 1 }
}

/// Puts text on the desktop's clipboard, and takes it from there.
pub fn copy(s: &str) {
    let s = s.replace("\r\n", "\n");
    gui(|g| {
        let c = way::start(g);
        let serial = c.serial;
        c.clip.copy(&mut c.wl, serial, s);
        let _ = c.wl.flush(&[]);
    });
}

pub fn paste() -> Option<String> {
    let s = gui(|g| {
        let c = way::start(g);
        c.clip.paste(&mut c.wl)
    })?;
    Some(s.replace("\r\n", "\n").replace('\n', "\r\n"))
}
