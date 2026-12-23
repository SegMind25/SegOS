//! Keyboard and pointer: which program is told of what. The core
//! protocol's events and those of the input extension (XI2), grabs,
//! and who has the focus.

use super::*;

/// XI2's devices: the pointer and keyboard programs see, and the "real"
/// ones behind them.
const POINTER: u16 = 2;
const KEYBOARD: u16 = 3;

/// Number, use, whose they are or who is theirs, and name.
const DEVICES: [(u16, u16, u16, &str); 4] = [
    (2, 1, 3, "Virtual core pointer"),
    (3, 2, 2, "Virtual core keyboard"),
    (4, 3, 2, "Mouse"),
    (5, 4, 3, "Keyboard"),
];

const BUTTONS: [&str; 9] = [
    "Button Left",
    "Button Middle",
    "Button Right",
    "Button Wheel Up",
    "Button Wheel Down",
    "Button Horiz Wheel Left",
    "Button Horiz Wheel Right",
    "Button Side",
    "Button Extra",
];

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const MOTION: u8 = 6;

pub struct Grab {
    pub client: Cid,
    pub win: Xid,
    /// The client's own windows get their events as always.
    owner: bool,
    mask: u32,
    /// By XI2: with its mask of events.
    xi: Option<u32>,
    pub cursor: Xid,
    /// The window the pointer may not leave.
    pub confine: Xid,
    /// Ends when the buttons, or this key, are let go.
    held: bool,
    key: u8,
}

/// A grab that begins when a button or key is pressed.
pub struct Passive {
    pub client: Cid,
    key: bool,
    detail: u32,
    mods: Option<u16>,
    owner: bool,
    mask: u32,
    xi: Option<u32>,
    cursor: Xid,
}

pub struct Input {
    /// The pointer's place on the screen, and the deepest window there.
    pub x: i32,
    pub y: i32,
    pub under: Xid,
    /// Modifier keys that are down, and the locked ones (CapsLock 2,
    /// NumLock 16).
    pub mods: u16,
    pub locked: u16,
    /// The buttons that are down: as in events' states, and by number.
    pub buttons: u16,
    down: u32,
    pub keys: [u8; 32],
    /// 0 nobody, 1 wherever the pointer is, or a window.
    pub focus: Xid,
    revert: u8,
    pub grab: Option<Grab>,
    pub key_grab: Option<Grab>,
    repeat: Option<(u8, Instant)>,
    /// Those who hid the pointer.
    pub hidden: Vec<Cid>,
    last: u32,
}

impl Input {
    pub fn new(w: i32, h: i32) -> Input {
        Input {
            x: w / 2,
            y: h / 2,
            under: ROOT,
            mods: 0,
            locked: 0,
            buttons: 0,
            down: 0,
            keys: [0; 32],
            focus: 1,
            revert: 0,
            grab: None,
            key_grab: None,
            repeat: None,
            hidden: Vec::new(),
            last: 0,
        }
    }

    pub fn state(&self) -> u16 {
        self.mods | self.locked | self.buttons
    }

    pub fn drop_client(&mut self, c: Cid) {
        self.grab.take_if(|g| g.client == c);
        self.key_grab.take_if(|g| g.client == c);
        self.hidden.retain(|h| *h != c);
    }
}

/// An event before it is known whom it is for.
#[derive(Clone, Copy)]
struct Ev {
    kind: u8,
    detail: u32,
    state: u16,
    down: u32,
    repeat: bool,
}

impl Ev {
    /// The core protocol's mask that asks for it.
    fn mask(&self) -> u32 {
        match self.kind {
            KEY_PRESS => mask::KEY_PRESS,
            KEY_RELEASE => mask::KEY_RELEASE,
            BUTTON_PRESS => mask::BUTTON_PRESS,
            BUTTON_RELEASE => mask::BUTTON_RELEASE,
            _ => {
                let held = (self.state >> 8 & 0x1f) as u32;
                let any = if held != 0 { mask::BUTTON_MOTION } else { 0 };
                mask::MOTION | held << 8 | any
            }
        }
    }
    fn is_key(&self) -> bool {
        self.kind <= KEY_RELEASE
    }
    fn device(&self) -> u16 {
        if self.is_key() { KEYBOARD } else { POINTER }
    }
}

/// A window's XI2 events a client asked of a device.
fn xi_mask(w: &Window, c: Cid, device: u16) -> u32 {
    let of = |m: &&(Cid, u16, u32)| m.0 == c && (m.1 <= 1 || m.1 == device);
    w.xi.iter().filter(of).fold(0, |a, m| a | m.2)
}

fn fixed(v: i32) -> u32 {
    (v << 16) as u32
}

impl Server {
    // ---- what happened

    /// The pointer moved to a place on the screen.
    pub fn point(&mut self, x: i32, y: i32) {
        if (x, y) == (self.input.x, self.input.y) {
            return self.look_under();
        }
        (self.input.x, self.input.y) = (x, y);
        self.look_under();
        self.event(MOTION, 0, false);
    }

    /// The mouse moved by this much, whether the pointer did or not.
    pub fn raw_motion(&mut self, dx: f64, dy: f64) {
        let mut tail = Out::default();
        tail.u32(3);
        for _ in 0..2 {
            for v in [dx, dy] {
                let v = (v * 4_294_967_296.0) as i64;
                tail.u32((v >> 32) as u32).u32(v as u32);
            }
        }
        self.raw(17, 0, 1, &tail.0);
    }

    pub fn button(&mut self, button: u32, press: bool) {
        let bit = 1u32 << button.min(31);
        if (self.input.down & bit != 0) == press {
            return;
        }
        self.raw(if press { 15 } else { 16 }, button, 0, &[]);
        let kind = if press { BUTTON_PRESS } else { BUTTON_RELEASE };
        self.event(kind, button, false);
        self.input.down ^= bit;
        self.input.buttons = ((self.input.down >> 1 & 0x1f) << 8) as u16;
        if self.input.down == 0
            && let Some(g) = self.input.grab.take_if(|g| g.held)
        {
            let under = self.input.under;
            if g.win != under {
                self.cross(g.win, under, 2);
            }
            self.cursor_changed();
        }
    }

    /// A key, by its X code.
    pub fn key(&mut self, code: u8, press: bool) {
        let (i, bit) = (code as usize / 8, 1 << (code % 8));
        if (self.input.keys[i] & bit != 0) == press {
            return;
        }
        self.raw(if press { 13 } else { 14 }, code as u32, 0, &[]);
        let kind = if press { KEY_PRESS } else { KEY_RELEASE };
        let m = xkb::modifier(code);
        self.event(kind, code as u32, false);
        self.input.keys[i] ^= bit;
        self.input.mods = (8..=255u8)
            .filter(|k| self.input.keys[*k as usize / 8] & 1 << (k % 8) != 0)
            .fold(0, |a, k| a | xkb::modifier(k) & !0x12);
        if press && m & 0x12 != 0 {
            self.input.locked ^= m;
        }
        if m != 0 {
            self.tell_xkb_state(code, press);
        }
        self.input
            .key_grab
            .take_if(|g| g.held && g.key == code && !press);
        self.input.repeat.take_if(|r| r.0 == code || press);
        if press && m == 0 {
            let first = Instant::now() + Duration::from_millis(500);
            self.input.repeat = Some((code, first));
        }
    }

    /// The desktop took the keyboard away: nothing is held any more.
    pub fn let_go(&mut self) {
        self.input.repeat = None;
        for k in 8..=255u8 {
            if self.input.keys[k as usize / 8] & 1 << (k % 8) != 0 {
                self.key(k, false);
            }
        }
    }

    /// Milliseconds until something is to be done by itself; -1: never.
    pub fn next_repeat(&self) -> i32 {
        let left = |r: &(u8, Instant)| r.1.saturating_duration_since(Instant::now());
        let r = self.input.repeat.as_ref().map(left);
        r.map_or(-1, |d| d.as_millis() as i32 + 1)
    }

    pub fn repeat_keys(&mut self) {
        if let Some((code, at)) = self.input.repeat
            && Instant::now() >= at
        {
            let next = Instant::now() + Duration::from_millis(33);
            self.input.repeat = Some((code, next));
            self.event(KEY_RELEASE, code as u32, true);
            self.event(KEY_PRESS, code as u32, true);
        }
    }

    // ---- whom it is told

    fn event(&mut self, kind: u8, detail: u32, repeat: bool) {
        self.input.last = self.now();
        let e = Ev {
            kind,
            detail,
            state: self.input.state(),
            down: self.input.down,
            repeat,
        };
        if matches!(kind, KEY_PRESS | BUTTON_PRESS) && !repeat {
            self.begin_passive(&e);
        }
        let grab = if e.is_key() {
            &self.input.key_grab
        } else {
            &self.input.grab
        };
        if let Some(g) = grab {
            let (c, win, owner, mask, xi) = (g.client, g.win, g.owner, g.mask, g.xi);
            if owner && self.walk(&e, Some(c)).is_some() {
                return;
            }
            match xi {
                Some(m) if m & 1 << kind != 0 => self.give_xi(c, &e, win, 0),
                None if mask & e.mask() != 0 || e.is_key() => self.give(c, &e, win, 0),
                _ => {}
            }
            return;
        }
        let got = self.walk(&e, None);
        // Who got the press gets all until the button is let go.
        if kind == BUTTON_PRESS
            && let Some((c, win, xi)) = got
            && let Ok(w) = self.win(win)
        {
            let mask = w.masks.iter().find(|m| m.0 == c).map_or(0, |m| m.1);
            self.input.grab = Some(Grab {
                client: c,
                win,
                owner: mask & 1 << 24 != 0,
                mask,
                xi: xi.then(|| xi_mask(w, c, POINTER)),
                cursor: 0,
                held: true,
                confine: 0,
                key: 0,
            });
        }
    }

    /// Tells the first window from the one under the pointer (or with the
    /// focus) outwards that wants it; returns who that was.
    fn walk(&mut self, e: &Ev, only: Option<Cid>) -> Option<(Cid, Xid, bool)> {
        let (mut id, stop) = self.begins(e);
        let mut child = 0;
        while let Ok(w) = self.win(id) {
            let mine = |c: Cid| only.is_none_or(|o| o == c);
            let mut xi: Vec<Cid> = w.xi.iter().map(|m| m.0).filter(|c| mine(*c)).collect();
            xi.dedup();
            xi.retain(|c| xi_mask(w, *c, e.device()) & 1 << e.kind != 0);
            let core: Vec<Cid> = w
                .masks
                .iter()
                .filter(|m| mine(m.0) && m.1 & e.mask() != 0)
                .map(|m| m.0)
                .collect();
            let (parent, blocked) = (w.parent, w.stop & e.mask() != 0);
            if let Some(&first) = xi.first() {
                for c in xi {
                    self.give_xi(c, e, id, child);
                }
                return Some((first, id, true));
            }
            if let Some(&first) = core.first() {
                for c in core {
                    self.give(c, e, id, child);
                }
                return Some((first, id, false));
            }
            if blocked || id == stop {
                break;
            }
            (child, id) = (id, parent);
        }
        None
    }

    /// Where an event begins, and the window it does not go beyond.
    fn begins(&self, e: &Ev) -> (Xid, Xid) {
        let under = self.input.under;
        match self.input.focus {
            _ if !e.is_key() => (under, 0),
            1 => (under, 0),
            f if self.is_in(under, f) => (under, f),
            f => (f, f),
        }
    }

    /// Whether a window is `outer` or in it.
    pub fn is_in(&self, mut id: Xid, outer: Xid) -> bool {
        while id != 0 {
            if id == outer {
                return true;
            }
            id = self.win(id).map_or(0, |w| w.parent);
        }
        false
    }

    /// From the screen to `id`.
    fn path(&self, mut id: Xid) -> Vec<Xid> {
        let mut v = Vec::new();
        while let Ok(w) = self.win(id) {
            v.insert(0, id);
            id = w.parent;
        }
        v
    }

    fn begin_passive(&mut self, e: &Ev) {
        let busy = if e.is_key() {
            self.input.key_grab.is_some()
        } else {
            self.input.grab.is_some()
        };
        if busy {
            return;
        }
        let state = e.state & 0xff;
        for id in self.path(self.begins(e).0) {
            let Ok(w) = self.win(id) else { continue };
            let fits = |g: &&Passive| {
                g.key == e.is_key()
                    && (g.detail == 0 || g.detail == e.detail)
                    && g.mods.is_none_or(|m| m == state)
            };
            let Some(g) = w.grabs.iter().find(fits) else {
                continue;
            };
            let grab = Grab {
                client: g.client,
                win: id,
                owner: g.owner,
                mask: g.mask,
                xi: g.xi,
                cursor: g.cursor,
                held: true,
                confine: 0,
                key: if e.is_key() { e.detail as u8 } else { 0 },
            };
            if e.is_key() {
                self.input.key_grab = Some(grab);
            } else {
                self.input.grab = Some(grab);
                self.cursor_changed();
            }
            return;
        }
    }

    /// The window in `id` that the pointer is in, if it is in one.
    fn child_under(&self, id: Xid) -> Xid {
        let p = self.path(self.input.under);
        let i = p.iter().position(|w| *w == id);
        i.and_then(|i| p.get(i + 1)).copied().unwrap_or(0)
    }

    fn give(&mut self, c: Cid, e: &Ev, win: Xid, child: Xid) {
        if e.repeat
            && e.kind == KEY_RELEASE
            && self.clients.get(&c).is_some_and(|cl| cl.plain_repeat)
        {
            return;
        }
        let child = if child == 0 {
            self.child_under(win)
        } else {
            child
        };
        let (px, py) = self.place(win);
        let (x, y) = (self.input.x, self.input.y);
        let mut o = Out::default();
        o.u8(e.kind).u8(e.detail as u8).u16(0).u32(self.input.last);
        o.u32(ROOT).u32(win).u32(child);
        o.i16(x).i16(y).i16(x - px).i16(y - py);
        o.u16(e.state).u8(1).u8(0);
        self.send(c, o.0);
    }

    fn give_xi(&mut self, c: Cid, e: &Ev, win: Xid, child: Xid) {
        if e.repeat && e.kind == KEY_RELEASE {
            return;
        }
        let child = if child == 0 {
            self.child_under(win)
        } else {
            child
        };
        let (px, py) = self.place(win);
        let (x, y) = (self.input.x, self.input.y);
        let mut o = Out::default();
        o.u8(35).u8(ext::XI).u16(0).u32((84 - 32) / 4);
        o.u16(e.kind as u16).u16(e.device()).u32(self.input.last);
        o.u32(e.detail).u32(ROOT).u32(win).u32(child);
        o.u32(fixed(x)).u32(fixed(y));
        o.u32(fixed(x - px)).u32(fixed(y - py));
        o.u16(1).u16(0).u16(e.device() + 2).u16(0);
        o.u32((e.repeat as u32) << 16);
        self.xi_mods(&mut o, e.state);
        o.u32(e.down);
        self.send(c, o.0);
    }

    fn xi_mods(&self, o: &mut Out, state: u16) {
        let locked = self.input.locked as u32;
        o.u32(state as u32 & 0xff & !locked).u32(0).u32(locked);
        o.u32(state as u32 & 0xff).u32(0);
    }

    /// Events without a window, for those who asked on the screen's.
    fn raw(&mut self, kind: u16, detail: u32, valuators: u16, tail: &[u8]) {
        let device = if matches!(kind, 13 | 14) {
            KEYBOARD
        } else {
            POINTER
        };
        let Ok(w) = self.win(ROOT) else { return };
        let mut to: Vec<Cid> = w.xi.iter().map(|m| m.0).collect();
        to.dedup();
        to.retain(|c| xi_mask(w, *c, device) & 1 << kind != 0);
        for c in to {
            let mut o = Out::default();
            o.u8(35).u8(ext::XI).u16(0).u32(tail.len() as u32 / 4);
            o.u16(kind).u16(device).u32(self.now()).u32(detail);
            o.u16(device + 2).u16(valuators).u32(0).u32(0);
            o.bytes(tail);
            self.send(c, o.0);
        }
    }

    // ---- entering and leaving

    /// Finds the window under the pointer anew.
    pub fn look_under(&mut self) {
        let (x, y) = (self.input.x, self.input.y);
        let mut under = ROOT;
        let over = self.way.as_ref().map(|w| w.over());
        'down: while let Ok(w) = self.win(under) {
            let (ox, oy) = self.place(under);
            for &k in w.children.iter().rev() {
                if under == ROOT && over.is_some_and(|o| o != k) {
                    continue;
                }
                let Ok(c) = self.win(k) else { continue };
                let b = c.border;
                let (dx, dy) = (x - ox - c.x - b, y - oy - c.y - b);
                let outside = Rect::new(-b, -b, c.w + 2 * b, c.h + 2 * b);
                let shaped = |s: &Option<Region>| s.as_ref().is_none_or(|s| s.contains(dx, dy));
                if c.mapped
                    && outside.contains(dx, dy)
                    && shaped(&c.shape)
                    && shaped(&c.shape_input)
                {
                    under = k;
                    continue 'down;
                }
            }
            break;
        }
        let was = std::mem::replace(&mut self.input.under, under);
        if was != under {
            self.cross(was, under, 0);
        }
        self.cursor_changed();
    }

    /// Tells the windows between two that the pointer went from the one
    /// to the other. Mode: 0 it did, 1 as a grab began, 2 as one ended.
    fn cross(&mut self, from: Xid, to: Xid, mode: u8) {
        self.input.last = self.now();
        let (a, b) = (self.path(from), self.path(to));
        let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        // 0 to an outer window, 1 passed through, 2 to an inner one, 3
        // and 4: neither is in the other.
        let (leave, enter) = if same == a.len() {
            (2, 0)
        } else if same == b.len() {
            (0, 2)
        } else {
            (3, 3)
        };
        let through = |d: u8| if d == 3 { 4 } else { 1 };
        if !a.is_empty() {
            self.crossed(8, from, mode, leave);
        }
        for i in (same..a.len().saturating_sub(1)).rev() {
            self.crossed(8, a[i], mode, through(leave));
        }
        for w in b.iter().take(b.len().saturating_sub(1)).skip(same) {
            self.crossed(7, *w, mode, through(enter));
        }
        if !b.is_empty() {
            self.crossed(7, to, mode, enter);
        }
    }

    fn crossed(&mut self, kind: u8, id: Xid, mode: u8, detail: u8) {
        let Ok(w) = self.win(id) else { return };
        let wanted = if kind == 7 { mask::ENTER } else { mask::LEAVE };
        // While one has the pointer for itself, only it is told.
        let only = match &self.input.grab {
            Some(g) if mode == 0 => Some((g.client, g.win, g.owner, g.mask, g.xi)),
            _ => None,
        };
        let told = |c: Cid| only.is_none_or(|g| g.0 == c && (g.2 || g.1 == id));
        let mut core: Vec<Cid> = Vec::new();
        for m in &w.masks {
            let of_grab = only.is_some_and(|g| !g.2 && g.4.is_none() && g.3 & wanted != 0);
            if told(m.0) && (m.1 & wanted != 0 || of_grab) {
                core.push(m.0);
            }
        }
        let mut xi: Vec<Cid> = w.xi.iter().map(|m| m.0).filter(|c| told(*c)).collect();
        xi.dedup();
        xi.retain(|c| xi_mask(w, *c, POINTER) & 1 << kind != 0);
        core.retain(|c| !xi.contains(c));
        let (px, py) = self.place(id);
        let (x, y) = (self.input.x, self.input.y);
        let child = self.child_under(id);
        let focus = self.input.focus == 1 || self.is_in(id, self.input.focus);
        let state = self.input.state();
        for c in core {
            let mut o = Out::default();
            o.u8(kind).u8(detail).u16(0).u32(self.input.last);
            o.u32(ROOT).u32(id).u32(child);
            o.i16(x).i16(y).i16(x - px).i16(y - py);
            o.u16(state).u8(mode).u8(2 | focus as u8);
            self.send(c, o.0);
        }
        for c in xi {
            self.xi_crossed(c, kind, POINTER, id, child, mode, detail, focus);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn xi_crossed(
        &mut self,
        c: Cid,
        kind: u8,
        device: u16,
        id: Xid,
        child: Xid,
        mode: u8,
        detail: u8,
        focus: bool,
    ) {
        let (px, py) = self.place(id);
        let (x, y) = (self.input.x, self.input.y);
        let mut o = Out::default();
        o.u8(35).u8(ext::XI).u16(0).u32((76 - 32) / 4);
        o.u16(kind as u16).u16(device).u32(self.now());
        o.u16(device + 2).u8(mode).u8(detail);
        o.u32(ROOT).u32(id).u32(child);
        o.u32(fixed(x)).u32(fixed(y));
        o.u32(fixed(x - px)).u32(fixed(y - py));
        o.u8(1).u8(focus as u8).u16(1);
        self.xi_mods(&mut o, self.input.state());
        o.u32(self.input.down);
        self.send(c, o.0);
    }

    // ---- the focus

    pub fn set_focus(&mut self, to: Xid, revert: u8, mode: u8) {
        let from = std::mem::replace(&mut self.input.focus, to);
        self.input.revert = revert;
        if from == to {
            return;
        }
        let real = |f: Xid| if f == 1 { ROOT } else { f };
        let (a, b) = (self.path(real(from)), self.path(real(to)));
        let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let (out, into) = if from <= 1 || to <= 1 {
            (3, 3)
        } else if same == a.len() {
            (2, 0)
        } else if same == b.len() {
            (0, 2)
        } else {
            (3, 3)
        };
        let through = |d: u8| if d == 3 { 4 } else { 1 };
        // (To and from nobody: details of their own.)
        let end = |f: Xid, d: u8| match f {
            0 => 7,
            1 => 6,
            _ => d,
        };
        let same = if from <= 1 || to <= 1 { 0 } else { same };
        for (i, w) in a.iter().enumerate().skip(same).rev() {
            let last = i + 1 == a.len();
            let d = if last { end(from, out) } else { through(out) };
            self.focused(10, *w, mode, d);
        }
        if same == a.len() && same > 0 {
            self.focused(10, from, mode, 2);
        }
        if same == b.len() && same > 0 {
            return self.focused(9, to, mode, 2);
        }
        for (i, w) in b.iter().enumerate().skip(same) {
            let last = i + 1 == b.len();
            let d = if last { end(to, into) } else { through(into) };
            self.focused(9, *w, mode, d);
        }
    }

    fn focused(&mut self, kind: u8, id: Xid, mode: u8, detail: u8) {
        let Ok(w) = self.win(id) else { return };
        let mut xi: Vec<Cid> = w.xi.iter().map(|m| m.0).collect();
        xi.dedup();
        xi.retain(|c| xi_mask(w, *c, KEYBOARD) & 1 << kind != 0);
        let core: Vec<Cid> = w
            .masks
            .iter()
            .filter(|m| m.1 & mask::FOCUS != 0 && !xi.contains(&m.0))
            .map(|m| m.0)
            .collect();
        for c in core {
            let mut o = Out::default();
            o.u8(kind).u8(detail).u16(0).u32(id).u8(mode).zero(23);
            self.send(c, o.0);
        }
        for c in xi {
            self.xi_crossed(c, kind, KEYBOARD, id, 0, mode, detail, true);
        }
    }

    /// Windows went off the screen.
    pub fn input_gone(&mut self, gone: &[Xid]) {
        let on = |w: Xid| gone.contains(&w);
        let mut ended = false;
        if self.input.grab.as_ref().is_some_and(|g| on(g.win)) {
            self.input.grab = None;
            ended = true;
        }
        if self.input.key_grab.as_ref().is_some_and(|g| on(g.win)) {
            self.input.key_grab = None;
        }
        if on(self.input.focus) {
            let mut to = match self.input.revert {
                0 => 0,
                1 => 1,
                _ => self.win(self.input.focus).map_or(1, |w| w.parent),
            };
            while on(to) {
                to = self.win(to).map_or(1, |w| w.parent);
            }
            // (The screen has no use for keys.)
            self.set_focus(if to == ROOT { 1 } else { to }, 1, 0);
        }
        if ended {
            self.cursor_changed();
        }
    }

    /// The pointer's picture now.
    pub fn cursor_now(&self) -> Option<Rc<way::Cursor>> {
        let get = |id: Xid| match self.things.get(&id) {
            Some(Thing::Cursor(c)) => Some(c.clone()),
            _ => None,
        };
        if let Some(g) = &self.input.grab
            && g.cursor != 0
        {
            return get(g.cursor);
        }
        let mut id = self.input.under;
        while let Ok(w) = self.win(id) {
            if w.cursor != 0 {
                return get(w.cursor);
            }
            id = w.parent;
        }
        None
    }

    // ---- requests

    fn begin_grab(&mut self, g: Grab) -> u8 {
        if self
            .input
            .grab
            .as_ref()
            .is_some_and(|h| h.client != g.client)
        {
            return 1;
        }
        if !self.viewable(g.win) {
            return 3;
        }
        let (from, to) = (self.input.under, g.win);
        let was = self.input.grab.replace(g);
        if was.is_none_or(|w| w.held) && from != to {
            self.cross(from, to, 1);
        }
        self.cursor_changed();
        0
    }

    fn end_grab(&mut self, c: Cid) {
        if let Some(g) = self.input.grab.take_if(|g| g.client == c) {
            let under = self.input.under;
            if g.win != under {
                self.cross(g.win, under, 2);
            }
            self.cursor_changed();
        }
    }

    pub fn input_request(&mut self, c: Cid, op: u8, data: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            26 => {
                let (win, mask) = (r.u32(), r.u16() as u32);
                r.skip(2);
                let (confine, cursor) = (r.u32(), r.u32());
                self.win(win)?;
                let status = self.begin_grab(Grab {
                    client: c,
                    win,
                    owner: data != 0,
                    mask,
                    xi: None,
                    cursor,
                    held: false,
                    confine,
                    key: 0,
                });
                self.reply(c, status, o);
            }
            27 => self.end_grab(c),
            28 => {
                let (win, mask) = (r.u32(), r.u16() as u32);
                r.skip(2);
                let (_confine, cursor) = (r.u32(), r.u32());
                let (button, _, mods) = (r.u8(), r.u8(), r.u16());
                self.add_passive(
                    win,
                    Passive {
                        client: c,
                        key: false,
                        detail: button as u32,
                        mods: (mods != 0x8000).then_some(mods),
                        owner: data != 0,
                        mask,
                        xi: None,
                        cursor,
                    },
                )?;
            }
            29 | 34 => {
                let (win, mods) = (r.u32(), r.u16());
                let mods = (mods != 0x8000).then_some(mods);
                self.drop_passive(c, win, op == 34, data as u32, &[mods], false)?;
            }
            30 => {
                let (cursor, _time, mask) = (r.u32(), r.u32(), r.u16());
                if let Some(g) = self.input.grab.as_mut().filter(|g| g.client == c) {
                    (g.cursor, g.mask) = (cursor, mask as u32);
                }
                self.cursor_changed();
            }
            31 => {
                let win = r.u32();
                self.win(win)?;
                let held = &self.input.key_grab;
                let status = if held.as_ref().is_some_and(|g| g.client != c) {
                    1
                } else if !self.viewable(win) {
                    3
                } else {
                    self.input.key_grab = Some(Grab {
                        client: c,
                        win,
                        owner: data != 0,
                        mask: 3,
                        xi: None,
                        cursor: 0,
                        held: false,
                        confine: 0,
                        key: 0,
                    });
                    0
                };
                self.reply(c, status, o);
            }
            32 => {
                self.input.key_grab.take_if(|g| g.client == c);
            }
            33 => {
                let (win, mods, key) = (r.u32(), r.u16(), r.u8());
                self.add_passive(
                    win,
                    Passive {
                        client: c,
                        key: true,
                        detail: key as u32,
                        mods: (mods != 0x8000).then_some(mods),
                        owner: data != 0,
                        mask: 3,
                        xi: None,
                        cursor: 0,
                    },
                )?;
            }
            // AllowEvents: nothing is ever held back. GrabServer: nor is
            // anybody.
            35 | 36 => {}
            38 => {
                let win = r.u32();
                self.win(win)?;
                let (px, py) = self.place(win);
                let (x, y) = (self.input.x, self.input.y);
                o.u32(ROOT).u32(self.child_under(win));
                o.i16(x).i16(y).i16(x - px).i16(y - py);
                o.u16(self.input.state());
                self.reply(c, 1, o);
            }
            39 => self.reply(c, 0, o),
            40 => {
                let (from, to, x, y) = (r.u32(), r.u32(), r.i16(), r.i16());
                self.win(from)?;
                self.win(to)?;
                let ((ax, ay), (bx, by)) = (self.place(from), self.place(to));
                let (x, y) = (ax + x - bx, ay + y - by);
                let inside = |k: &&Xid| {
                    self.win(**k)
                        .is_ok_and(|w| w.mapped && w.outer().contains(x, y))
                };
                let child = self.win(to)?.children.iter().rev().find(inside);
                o.u32(child.copied().unwrap_or(0)).i16(x).i16(y);
                self.reply(c, 1, o);
            }
            41 => {
                let (_from, to) = (r.u32(), r.u32());
                r.skip(8);
                let (x, y) = (r.i16(), r.i16());
                self.warp(to, x, y)?;
            }
            42 => {
                let to = r.u32();
                self.ask_focus(to, data)?;
            }
            43 => {
                o.u32(self.input.focus);
                let revert = self.input.revert;
                self.reply(c, revert, o);
            }
            _ => {
                o.bytes(&self.input.keys);
                self.reply(c, 0, o);
            }
        }
        Ok(())
    }

    fn ask_focus(&mut self, to: Xid, revert: u8) -> Res {
        if to > 1 {
            self.win(to)?;
            if !self.viewable(to) {
                return Err((err::MATCH, to));
            }
        }
        self.set_focus(to, revert, 0);
        Ok(())
    }

    fn warp(&mut self, to: Xid, x: i32, y: i32) -> Res {
        let (px, py) = match to {
            0 => (self.input.x, self.input.y),
            w => {
                self.win(w)?;
                self.place(w)
            }
        };
        let (x, y) = (px + x, py + y);
        self.point(x.clamp(0, self.w - 1), y.clamp(0, self.h - 1));
        self.warped();
        Ok(())
    }

    fn add_passive(&mut self, win: Xid, g: Passive) -> Res {
        let w = self.win_mut(win)?;
        w.grabs
            .retain(|h| (h.client, h.key, h.detail, h.mods) != (g.client, g.key, g.detail, g.mods));
        w.grabs.push(g);
        Ok(())
    }

    fn drop_passive(
        &mut self,
        c: Cid,
        win: Xid,
        key: bool,
        detail: u32,
        mods: &[Option<u16>],
        xi: bool,
    ) -> Res {
        self.win_mut(win)?.grabs.retain(|g| {
            g.client != c
                || g.key != key
                || (detail != 0 && g.detail != detail)
                || g.xi.is_some() != xi
                || !mods.iter().any(|m| m.is_none() || *m == g.mods)
        });
        Ok(())
    }

    /// The input extension's requests.
    pub fn xi(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            // GetExtensionVersion
            1 => {
                o.u16(2).u16(2).u8(1);
                self.reply(c, op, o);
            }
            // ListInputDevices: the old way to say the same.
            2 => {
                o.u8(DEVICES.len() as u8).zero(23);
                for (id, kind, other, _) in DEVICES {
                    let pointer = kind % 2 == 1;
                    let name = if pointer { "MOUSE" } else { "KEYBOARD" };
                    o.u32(self.atoms.id(name)).u8(id as u8);
                    o.u8(if pointer { 2 } else { 1 });
                    // Core pointer, core keyboard, others.
                    o.u8([0, 1, 4, 3][kind as usize - 1]).u8(other as u8);
                }
                for (_, kind, ..) in DEVICES {
                    if kind % 2 == 1 {
                        o.u8(1).u8(4).u16(BUTTONS.len() as u16);
                        o.u8(2).u8(32).u8(2).u8(0).u32(256);
                        for _ in 0..2 {
                            o.u32(1).u32(-1i32 as u32).u32(-1i32 as u32);
                        }
                    } else {
                        o.u8(0).u8(8).u8(xkb::MIN).u8(xkb::MAX);
                        o.u16((xkb::MAX - xkb::MIN) as u16 + 1).u16(0);
                    }
                }
                for (.., name) in DEVICES {
                    o.u8(name.len() as u8).bytes(name.as_bytes());
                }
                self.reply(c, op, o);
            }
            // XIQueryPointer
            40 => {
                let win = r.u32();
                self.win(win)?;
                let (px, py) = self.place(win);
                let (x, y) = (self.input.x, self.input.y);
                o.u32(ROOT).u32(self.child_under(win));
                o.u32(fixed(x)).u32(fixed(y));
                o.u32(fixed(x - px)).u32(fixed(y - py));
                o.u8(1).u8(0).u16(1);
                self.xi_mods(&mut o, self.input.state());
                o.u32(self.input.down);
                self.reply(c, op, o);
            }
            // XIWarpPointer
            41 => {
                let (_from, to) = (r.u32(), r.u32());
                r.skip(12);
                let (x, y) = (r.fixed() as i32, r.fixed() as i32);
                self.warp(to, x, y)?;
            }
            // XIChangeCursor
            42 => {
                let (win, cursor) = (r.u32(), r.u32());
                self.win_mut(win)?.cursor = cursor;
                self.cursor_changed();
            }
            43 | 44 | 53 | 57 | 58 | 61 => {}
            45 => {
                o.u8(1).u8(0).u16(POINTER);
                self.reply(c, op, o);
            }
            // XISelectEvents
            46 => {
                let (win, n) = (r.u32(), r.u16());
                r.skip(2);
                let w = self.win_mut(win)?;
                for _ in 0..n {
                    let (device, words) = (r.u16(), r.u16());
                    let mask = if words > 0 { r.u32() } else { 0 };
                    r.skip((words as usize).saturating_sub(1) * 4);
                    w.xi.retain(|m| (m.0, m.1) != (c, device));
                    if mask != 0 {
                        w.xi.push((c, device, mask));
                    }
                }
                // (Each client's together.)
                w.xi.sort_by_key(|m| m.0);
            }
            47 => {
                let (_major, minor) = (r.u16(), r.u16());
                o.u16(2).u16(minor.min(3));
                self.reply(c, op, o);
            }
            48 => {
                let which = r.u16();
                self.xi_devices(c, which);
            }
            49 => {
                let to = r.u32();
                self.ask_focus(to, 1)?;
            }
            50 => {
                o.u32(self.input.focus);
                self.reply(c, op, o);
            }
            // XIGrabDevice
            51 => {
                let (win, _time, cursor, device) = (r.u32(), r.u32(), r.u32(), r.u16());
                let (_modes, owner) = (r.u16(), r.u8());
                r.skip(1);
                let words = r.u16();
                r.skip(2);
                let mask = if words > 0 { r.u32() } else { 0 };
                self.win(win)?;
                let g = Grab {
                    client: c,
                    win,
                    owner: owner != 0,
                    mask: 0,
                    xi: Some(mask),
                    cursor,
                    held: false,
                    confine: 0,
                    key: 0,
                };
                let status = if device % 2 == 0 {
                    self.begin_grab(g)
                } else if self.input.key_grab.as_ref().is_some_and(|h| h.client != c) {
                    1
                } else if !self.viewable(win) {
                    3
                } else {
                    self.input.key_grab = Some(g);
                    0
                };
                o.u8(status);
                self.reply(c, op, o);
            }
            52 => {
                let (_time, device) = (r.u32(), r.u16());
                if device % 2 == 0 {
                    self.end_grab(c);
                } else {
                    self.input.key_grab.take_if(|g| g.client == c);
                }
            }
            // XIPassiveGrabDevice
            54 => {
                let (_time, win, cursor, detail) = (r.u32(), r.u32(), r.u32(), r.u32());
                let (_device, n, words) = (r.u16(), r.u16(), r.u16());
                let (kind, _mode, _paired, owner) = (r.u8(), r.u8(), r.u8(), r.u8());
                r.skip(2);
                let mask = if words > 0 { r.u32() } else { 0 };
                r.skip((words as usize).saturating_sub(1) * 4);
                for _ in 0..n {
                    let mods = r.u32();
                    if kind < 2 {
                        self.add_passive(
                            win,
                            Passive {
                                client: c,
                                key: kind == 1,
                                detail,
                                mods: (mods != 1 << 31).then_some(mods as u16),
                                owner: owner != 0,
                                mask: 0,
                                xi: Some(mask),
                                cursor,
                            },
                        )?;
                    }
                }
                self.reply(c, op, o);
            }
            55 => {
                let (win, detail, _device, n) = (r.u32(), r.u32(), r.u16(), r.u16());
                let kind = r.u8();
                r.skip(3);
                let mods: Vec<Option<u16>> = (0..n)
                    .map(|_| r.u32())
                    .map(|m| (m != 1 << 31).then_some(m as u16))
                    .collect();
                if kind < 2 {
                    self.drop_passive(c, win, kind == 1, detail, &mods, true)?;
                }
            }
            56 | 59 => self.reply(c, op, o),
            60 => {
                let w = self.win(r.u32())?;
                let mine: Vec<(u16, u32)> =
                    w.xi.iter()
                        .filter(|m| m.0 == c)
                        .map(|m| (m.1, m.2))
                        .collect();
                o.u16(mine.len() as u16).zero(22);
                for (device, mask) in mine {
                    o.u16(device).u16(1).u32(mask);
                }
                self.reply(c, op, o);
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    fn xi_devices(&mut self, c: Cid, which: u16) {
        let wanted = |d: &&(u16, u16, u16, &str)| match which {
            0 => true,
            1 => d.1 <= 2,
            w => d.0 == w,
        };
        let list: Vec<_> = DEVICES.iter().filter(wanted).collect();
        let mut o = Out::default();
        o.u16(list.len() as u16).zero(22);
        for (id, kind, other, name) in list {
            let pointer = kind % 2 == 1;
            o.u16(*id).u16(*kind).u16(*other);
            o.u16(if pointer { 3 } else { 1 });
            o.u16(name.len() as u16).u8(1).u8(0);
            o.bytes(name.as_bytes()).pad();
            if !pointer {
                let n = (xkb::MAX - xkb::MIN) as u16 + 1;
                o.u16(0).u16(2 + n).u16(*id).u16(n);
                for k in xkb::MIN..=xkb::MAX {
                    o.u32(k as u32);
                }
                continue;
            }
            let n = BUTTONS.len() as u16;
            o.u16(1).u16(2 + 1 + n).u16(*id).u16(n);
            o.u32(self.input.down);
            for b in BUTTONS {
                o.u32(self.atoms.id(b));
            }
            for (i, axis) in ["Rel X", "Rel Y"].iter().enumerate() {
                o.u16(2).u16(11).u16(*id).u16(i as u16);
                o.u32(self.atoms.id(axis));
                o.u32(-1i32 as u32).u32(0).u32(-1i32 as u32).u32(0);
                o.u32(0).u32(0).u32(1).u8(0).zero(3);
            }
        }
        self.reply(c, 48, o);
    }
}
