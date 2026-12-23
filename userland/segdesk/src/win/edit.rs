//! The text field: one line or many.

use super::controls::*;
use super::gdi::heights;
use super::user::{self, *};
use super::*;
use crate::gfx::Rect;

#[derive(Default)]
struct Edit {
    t: Vec<u16>,
    /// The selection: where it was begun, and the caret.
    a: usize,
    c: usize,
    /// Where each line begins and ends (without its CR LF).
    lines: Vec<(usize, usize)>,
    top: usize,
    left: i32,
    undo: Vec<(usize, Vec<u16>, Vec<u16>)>,
    limit: usize,
    modified: bool,
    ascii: Vec<i32>,
    other: HashMap<u16, i32>,
    lh: i32,
    wish: Option<i32>,
    margin: (i32, i32),
    password: u16,
    readonly: bool,
    cue: String,
    held: bool,
    multi: bool,
    wrap: i32,
    widest: i32,
}

const CR: u16 = 13;
const LF: u16 = 10;

impl Edit {
    fn adv(&self, c: u16) -> i32 {
        let c = if self.password != 0 { self.password } else { c };
        match c {
            9 => self.ascii[32] * 8,
            0..=127 => self.ascii[c as usize],
            _ => self
                .other
                .get(&c)
                .copied()
                .unwrap_or(self.ascii[b'n' as usize]),
        }
    }

    /// Learns how wide the letters of `from` are.
    fn learn(&mut self, h: u64, from: &[u16]) {
        let new: Vec<u16> = from
            .iter()
            .copied()
            .filter(|c| *c > 127 && !self.other.contains_key(c))
            .collect();
        if new.is_empty() && !self.ascii.is_empty() {
            return;
        }
        let bare = self.ascii.is_empty();
        gui(|g| {
            let f = g.font_of(g.wins.get(&h).map_or(0, |w| w.font));
            if bare {
                let (up, low) = heights(&f);
                self.lh = up + low;
                self.ascii = (0..128u8)
                    .map(|c| {
                        if c < 32 {
                            0
                        } else {
                            g.text_width(&f, (c as char).encode_utf8(&mut [0; 4]))
                        }
                    })
                    .collect();
            }
            for c in new {
                let w = match c {
                    0xdc00..=0xdfff => 0,
                    0xd800..=0xdbff => g.text_width(&f, "\u{1f600}"),
                    c => g.text_width(&f, &String::from_utf16_lossy(&[c])),
                };
                self.other.insert(c, w);
            }
        });
    }

    fn width(&self, from: usize, to: usize) -> i32 {
        let mut x = 0;
        for &c in &self.t[from..to] {
            x += if c == 9 && self.password == 0 {
                let t = self.adv(9).max(1);
                t - x % t
            } else {
                self.adv(c)
            };
        }
        x
    }

    fn layout(&mut self) {
        self.lines.clear();
        self.widest = 0;
        let n = self.t.len();
        let mut from = 0;
        let mut i = 0;
        let (mut x, mut space) = (0, None);
        loop {
            if i == n || self.multi && self.t[i] == LF {
                let end = if i > from && i < n && self.t[i - 1] == CR {
                    i - 1
                } else {
                    i
                };
                self.lines.push((from, end));
                self.widest = self.widest.max(x);
                if i == n {
                    break;
                }
                i += 1;
                (from, x, space) = (i, 0, None);
                continue;
            }
            let c = self.t[i];
            let w = if c == 9 {
                let t = self.adv(9).max(1);
                t - x % t
            } else {
                self.adv(c)
            };
            if self.wrap > 0 && x + w > self.wrap && i > from && c != CR && c != 32 {
                let at = space.unwrap_or(i);
                self.lines.push((from, at));
                (from, x, space) = (at, self.width(at, i), None);
                continue;
            }
            x += w;
            i += 1;
            if c == 32 || c == 9 {
                space = Some(i);
            }
        }
    }

    fn line_of(&self, at: usize) -> usize {
        self.lines.partition_point(|l| l.0 <= at).saturating_sub(1)
    }

    /// The place in a line nearest to `x`.
    fn index(&self, line: usize, x: i32) -> usize {
        let (from, to) = self.lines[line.min(self.lines.len() - 1)];
        let mut at = 0;
        for i in from..to {
            let w = if self.t[i] == 9 {
                let t = self.adv(9).max(1);
                t - at % t
            } else {
                self.adv(self.t[i])
            };
            if x < at + (w + 1) / 2 {
                return i;
            }
            at += w;
        }
        to
    }

    fn sel(&self) -> (usize, usize) {
        (self.a.min(self.c), self.a.max(self.c))
    }

    /// Puts `new` in place of a part of the text.
    fn put(&mut self, h: u64, from: usize, to: usize, new: &[u16], undo: bool) {
        self.learn(h, new);
        let old: Vec<u16> = self.t.splice(from..to, new.iter().copied()).collect();
        if undo {
            // Letters typed one after another are undone together.
            match self.undo.last_mut() {
                Some((at, o, n))
                    if old.is_empty()
                        && new.len() == 1
                        && o.is_empty()
                        && *at + n.len() == from
                        && new[0] != LF
                        && n.len() < 40 =>
                {
                    n.extend(new)
                }
                _ => self.undo.push((from, old, new.to_vec())),
            }
            if self.undo.len() > 1000 {
                self.undo.remove(0);
            }
            self.modified = true;
        }
        (self.a, self.c) = (from + new.len(), from + new.len());
        self.wish = None;
        self.layout();
    }
    fn step(&self, at: usize, by: i32) -> usize {
        let n = self.t.len();
        let pair = |i: usize| {
            i > 0
                && i < n
                && (self.t[i - 1] == CR && self.t[i] == LF || self.t[i] & 0xfc00 == 0xdc00)
        };
        if by > 0 {
            let to = (at + 1).min(n);
            if pair(to) { to + 1 } else { to }
        } else {
            let to = at.saturating_sub(1);
            if pair(to) { to - 1 } else { to }
        }
    }
    fn word(&self, mut at: usize, by: i32) -> usize {
        let kind = |c: u16| match char::from_u32(c as u32) {
            Some(c) if c.is_whitespace() => 0,
            Some(c) if c.is_ascii_punctuation() && c != '_' => 1,
            _ => 2,
        };
        if by > 0 {
            let k = self.t.get(at).map(|c| kind(*c));
            while at < self.t.len() && Some(kind(self.t[at])) == k && k != Some(0) {
                at += 1;
            }
            while at < self.t.len() && kind(self.t[at]) == 0 {
                at += 1;
            }
        } else {
            while at > 0 && kind(self.t[at - 1]) == 0 {
                at -= 1;
            }
            let k = at.checked_sub(1).map(|i| kind(self.t[i]));
            while at > 0 && Some(kind(self.t[at - 1])) == k {
                at -= 1;
            }
        }
        at
    }
}

type E = Edit;
const PAD: i32 = 3;

fn rows(i: &Info, e: &E) -> usize {
    ((i.h / e.lh.max(1)).max(1)) as usize
}

/// Where the first line is drawn from the top: one line in the middle.
fn drop_(i: &Info, e: &E) -> i32 {
    if e.multi {
        1
    } else {
        ((i.h - e.lh) / 2).max(0)
    }
}

/// Brings the scroll bars, the caret and the picture up to date.
unsafe fn fit(h: u64, show_caret: bool) {
    let i = info(h);
    let (at, focus, bars) = state(h, |e: &mut E| {
        if e.lines.is_empty() {
            return ((0, 0), false, None);
        }
        let page = rows(&i, e);
        let line = e.line_of(e.c);
        let x = e.width(
            e.lines[line].0,
            e.c.min(e.lines[line].1.max(e.lines[line].0)),
        );
        let room = i.w - 2 * PAD - e.margin.0 - e.margin.1;
        if show_caret {
            if line < e.top {
                e.top = line;
            } else if line >= e.top + page {
                e.top = line + 1 - page;
            }
            if e.wrap == 0 {
                if x - e.left > room - 2 {
                    e.left = x - room + 2 + if e.multi { room / 5 } else { 0 };
                } else if x < e.left {
                    e.left = (x - room / 5).max(0);
                }
            }
        }
        e.top = e.top.min((e.lines.len()).saturating_sub(if e.multi {
            page.min(e.lines.len())
        } else {
            1
        }));
        if e.wrap > 0 {
            e.left = 0;
        }
        let y = (line as i32 - e.top as i32) * e.lh + drop_(&i, e);
        let bars = e
            .multi
            .then_some((e.lines.len(), e.top, page, e.widest + 20, e.left, room));
        ((PAD + e.margin.0 + x - e.left, y), true, bars)
    });
    if let Some((n, top, page, wide_, left, room)) = bars {
        if i.style & WS_VSCROLL != 0
            || gui(|g| g.wins.get(&h).is_some_and(|w| w.props.contains_key("v")))
        {
            SetScrollInfo(
                h,
                1,
                [28, 15, 0, n as u32 - 1, page as u32, top as u32, 0].as_ptr(),
                1,
            );
        }
        if i.style & WS_HSCROLL != 0 {
            SetScrollInfo(
                h,
                0,
                [28, 15, 0, wide_ as u32, room.max(1) as u32, left as u32, 0].as_ptr(),
                1,
            );
        }
    }
    if focus {
        caret_move(h, at.0, at.1);
    }
    redraw(h);
}

fn draw(h: u64, dc: u64) {
    let i = info(h);
    let (id, plain) = state(h, |e: &mut E| {
        if e.readonly || !i.on {
            (0x138, false)
        } else {
            (0x133, true)
        }
    });
    let (back, ink) = behind(h, dc, id);
    let back = if plain {
        back
    } else if back == 0xf0_f0_f0 && i.on {
        0xf0_f0_f0
    } else {
        back
    };
    fill(dc, Rect::new(0, 0, i.w, i.h), back);
    let ink = if i.on { ink } else { GREY };
    struct Row {
        y: i32,
        parts: Vec<(i32, i32, String, bool)>,
    }
    let hide = i.style & 0x100 == 0 && !i.focus;
    let (list, x0, lh, cue) = state(h, |e: &mut E| {
        let (a, b) = if hide { (0, 0) } else { e.sel() };
        let mut out = Vec::new();
        let n = rows(&i, e) + 2;
        for l in e.top..(e.top + n).min(e.lines.len()) {
            let (from, to) = e.lines[l];
            let mut parts = Vec::new();
            let mut p = from;
            let mut x = 0;
            while p < to {
                // A run: all chosen or not, and without tabs.
                let lit = (a..b).contains(&p);
                let mut q = p + 1;
                if e.t[p] != 9 {
                    while q < to && e.t[q] != 9 && (a..b).contains(&q) == lit && q - p < 512 {
                        q += 1;
                    }
                }
                let w = e.width(from, q) - x;
                let s = if e.password != 0 {
                    String::from_utf16_lossy(&vec![e.password; q - p])
                } else if e.t[p] == 9 {
                    String::new()
                } else {
                    String::from_utf16_lossy(&e.t[p..q])
                };
                parts.push((x, w, s, lit));
                x += w;
                p = q;
            }
            if (a..b).contains(&to) && e.multi {
                parts.push((x, 5, String::new(), true));
            }
            let side = match i.style & 3 {
                1 => (i.w - 2 * PAD - x) / 2,
                2 => i.w - 2 * PAD - x,
                _ => 0,
            };
            for p in &mut parts {
                p.0 += side;
            }
            out.push(Row {
                y: (l - e.top) as i32 * e.lh + drop_(&i, e),
                parts,
            });
        }
        let cue = if e.t.is_empty() && !i.focus {
            e.cue.clone()
        } else {
            String::new()
        };
        (out, PAD + e.margin.0 - e.left, e.lh, cue)
    });
    for r in list {
        for (x, w, s, lit) in r.parts {
            let q = Rect::new(x0 + x, r.y, w, lh);
            if q.x + q.w < 0 || q.x > i.w {
                continue;
            }
            if lit {
                fill(dc, q, accent());
            }
            if !s.is_empty() {
                words(dc, &i.font, q, &s, if lit { 0xff_ffff } else { ink }, 0x920);
            }
        }
    }
    if !cue.is_empty() {
        words(dc, &i.font, Rect::new(PAD, 0, i.w, i.h), &cue, GREY, 0x824);
    }
}

fn copy_out(h: u64) {
    let t = state(h, |e: &mut E| {
        let (a, b) = e.sel();
        if e.password != 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&e.t[a..b])
        }
    });
    if !t.is_empty() {
        user::copy(&t);
    }
}

/// Puts text where the selection is, as typing does, and tells the parent.
unsafe fn replace(h: u64, s: &str, undo: bool) {
    let upper = info(h).style;
    let s = match upper & 0x18 {
        8 => s.to_uppercase(),
        0x10 => s.to_lowercase(),
        _ => s.into(),
    };
    let full = state(h, |e: &mut E| {
        let mut new: Vec<u16> = s.encode_utf16().collect();
        if !e.multi {
            new.truncate(
                new.iter()
                    .position(|c| *c == CR || *c == LF)
                    .unwrap_or(new.len()),
            );
        }
        if upper & 0x2000 != 0 {
            new.retain(|c| (48..58).contains(c));
        }
        let (a, b) = e.sel();
        let room = e.limit.saturating_sub(e.t.len() - (b - a));
        let full = new.len() > room;
        new.truncate(room);
        if new.is_empty() && a == b {
            return full;
        }
        e.put(h, a, b, &new, undo);
        full
    });
    fit(h, true);
    command(h, 0x400);
    redraw(h);
    command(h, 0x300);
    if full {
        command(h, 0x501);
    }
}

unsafe fn go(h: u64, to: usize, keep: bool) {
    state(h, |e: &mut E| {
        e.c = to.min(e.t.len());
        if !keep {
            e.a = e.c;
        }
    });
    fit(h, true);
}

unsafe fn key(h: u64, k: u64) -> bool {
    let (shift, ctrl) = gui(|g| (g.keys[0x10] & 0x80 != 0, g.keys[0x11] & 0x80 != 0));
    let i = info(h);
    let to = state(h, |e: &mut E| {
        let line = e.line_of(e.c);
        let last = e.lines.len() - 1;
        let page = rows(&i, e);
        let go_line = |e: &mut E, to: usize| {
            let x = *e.wish.get_or_insert(e.width(e.lines[line].0, e.c));
            Some(e.index(to, x))
        };
        let (a, b) = e.sel();
        let r = match k {
            0x25 if ctrl => Some(e.word(e.c, -1)),
            0x27 if ctrl => Some(e.word(e.c, 1)),
            0x25 if a != b && !shift => Some(a),
            0x27 if a != b && !shift => Some(b),
            0x25 => Some(e.step(e.c, -1)),
            0x27 => Some(e.step(e.c, 1)),
            0x26 if e.multi => return go_line(e, line.saturating_sub(1)),
            0x28 if e.multi => return go_line(e, (line + 1).min(last)),
            0x21 if e.multi => {
                e.top = e.top.saturating_sub(page);
                return go_line(e, line.saturating_sub(page));
            }
            0x22 if e.multi => {
                e.top += page;
                return go_line(e, (line + page).min(last));
            }
            0x24 => Some(if ctrl { 0 } else { e.lines[line].0 }),
            0x23 => Some(if ctrl { e.t.len() } else { e.lines[line].1 }),
            _ => None,
        };
        if r.is_some() {
            e.wish = None;
        }
        r
    });
    if let Some(to) = to {
        go(h, to, shift);
        return true;
    }
    let readonly = state(h, |e: &mut E| e.readonly);
    match k {
        0x2e if !readonly => {
            if shift {
                copy_out(h);
            }
            state(h, |e: &mut E| {
                if e.a == e.c {
                    e.a = if ctrl { e.word(e.c, 1) } else { e.step(e.c, 1) };
                }
            });
            replace(h, "", true);
        }
        0x2d if ctrl => copy_out(h),
        0x2d if shift => _ = send(h, 0x302, 0, 0),
        _ => return false,
    }
    true
}

fn index_at(h: u64, l: i64) -> usize {
    let i = info(h);
    let (x, y) = at(l);
    state(h, |e: &mut E| {
        let line = e.top as i32 + (y - drop_(&i, e)).div_euclid(e.lh.max(1));
        let line = if e.multi {
            line.clamp(0, e.lines.len() as i32 - 1)
        } else {
            0
        };
        let side = match i.style & 3 {
            0 => 0,
            s => {
                (i.w - 2 * PAD - e.width(e.lines[line as usize].0, e.lines[line as usize].1))
                    / if s == 1 { 2 } else { 1 }
            }
        };
        e.index(line as usize, x - PAD - e.margin.0 - side + e.left)
    })
}

pub unsafe extern "win64" fn edit(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_NCCREATE => {
            default(h, id, w, l);
            let i = info(h);
            let t: Vec<u16> = i.text.encode_utf16().collect();
            state(h, |e: &mut E| {
                e.multi = i.style & 4 != 0;
                e.limit = if e.multi { 1 << 30 } else { 1 << 20 };
                e.password = if i.style & 0x20 != 0 { 0x25cf } else { 0 };
                e.readonly = i.style & 0x800 != 0;
                e.learn(h, &[0x25cf]);
                e.learn(h, &t);
                e.t = t;
                e.layout();
            });
            1
        }
        WM_CREATE => 0,
        WM_SIZE => {
            let i = info(h);
            state(h, |e: &mut E| {
                e.wrap = if e.multi && i.style & (0x80 | WS_HSCROLL) == 0 {
                    (i.w - 2 * PAD - e.margin.0 - e.margin.1).max(20)
                } else {
                    0
                };
                e.layout();
            });
            fit(h, false);
            0
        }
        WM_SETFONT => {
            set_font(h, w);
            state(h, |e: &mut E| {
                e.ascii.clear();
                e.other.clear();
                let t = [&e.t[..], &[0x25cf]].concat();
                e.learn(h, &t);
                e.layout();
            });
            if gui(|g| g.caret.window == h) {
                let lh = state(h, |e: &mut E| e.lh);
                CreateCaret(h, 0, 1, lh);
                ShowCaret(h);
            }
            fit(h, true);
            0
        }
        WM_GETFONT => info(h).handle as i64,
        WM_PAINT | 0x318 => paint(h, if id == WM_PAINT { 0 } else { w }, |dc| draw(h, dc)),
        WM_ERASEBKGND => 1,
        WM_ENABLE => {
            redraw(h);
            0
        }
        WM_GETDLGCODE => {
            let multi = state(h, |e: &mut E| e.multi);
            // Tabs are for the dialog, but Enter may be wanted.
            0x89 | if multi && info(h).style & 0x1000 != 0 {
                0x1_0000
            } else {
                0
            }
        }
        WM_SETFOCUS => {
            let lh = state(h, |e: &mut E| e.lh);
            CreateCaret(h, 0, 1, lh);
            ShowCaret(h);
            fit(h, false);
            command(h, 0x100);
            0
        }
        WM_KILLFOCUS => {
            DestroyCaret();
            redraw(h);
            command(h, 0x200);
            0
        }
        WM_SETTEXT => {
            let t: Vec<u16> = if l == 0 {
                Vec::new()
            } else {
                wide(l as _).encode_utf16().collect()
            };
            state(h, |e: &mut E| {
                e.learn(h, &t);
                e.t = t;
                (e.a, e.c, e.top, e.left) = (0, 0, 0, 0);
                e.undo.clear();
                e.modified = false;
                e.layout();
            });
            fit(h, true);
            if !state(h, |e: &mut E| e.multi) {
                command(h, 0x400);
                command(h, 0x300);
            }
            1
        }
        WM_GETTEXT => state(h, |e: &mut E| {
            if w == 0 {
                return 0;
            }
            let n = e.t.len().min(w as usize - 1);
            std::ptr::copy_nonoverlapping(e.t.as_ptr(), l as *mut u16, n);
            *(l as *mut u16).add(n) = 0;
            n as i64
        }),
        WM_GETTEXTLENGTH => state(h, |e: &mut E| e.t.len() as i64),
        WM_LBUTTONDOWN => {
            focus(h);
            let to = index_at(h, l);
            state(h, |e: &mut E| (e.held, e.wish) = (true, None));
            gui(|g| g.capture = h);
            go(h, to, w & 4 != 0);
            0
        }
        WM_LBUTTONDBLCLK => {
            let to = index_at(h, l);
            state(h, |e: &mut E| {
                e.a = e.word((to + 1).min(e.t.len()), -1);
                e.c = e.word(e.a, 1);
                while e.c > e.a && e.t[e.c - 1] <= 32 {
                    e.c -= 1;
                }
            });
            fit(h, true);
            0
        }
        WM_MOUSEMOVE => {
            if state(h, |e: &mut E| e.held) {
                let to = index_at(h, l);
                go(h, to, true);
            }
            0
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            if state(h, |e: &mut E| std::mem::take(&mut e.held)) {
                gui(|g| {
                    if g.capture == h {
                        g.capture = 0;
                    }
                });
            }
            0
        }
        0x205 => {
            // The right button: the usual menu.
            let m = menu::CreatePopupMenu();
            let (some, can, ro) =
                state(h, |e: &mut E| (e.a != e.c, !e.undo.is_empty(), e.readonly));
            for (n, t, on) in [
                (0x304u64, "&Undo", can && !ro),
                (0, "", true),
                (0x300, "Cu&t", some && !ro),
                (0x301, "&Copy", some),
                (0x302, "&Paste", !ro),
                (0x303, "&Delete", some && !ro),
                (0, "", true),
                (0xb1, "Select &All", true),
            ] {
                let t = utf16(t);
                let f = if n == 0 { 0x800 } else { !on as u32 };
                menu::AppendMenuW(m, f, n, t.as_ptr() as u64);
            }
            focus(h);
            let p = gui(|g| g.cursor());
            match menu::TrackPopupMenu(m, 0x100, p.0, p.1, 0, h, 0) {
                0 => {}
                0xb1 => _ = edit(h, 0xb1, 0, -1),
                n => _ = edit(h, n as u32, 0, 0),
            }
            menu::DestroyMenu(m);
            0
        }
        WM_MOUSEWHEEL => {
            if !state(h, |e: &mut E| e.multi) {
                return default(h, id, w, l);
            }
            let by = (w >> 16) as i16 as i32 * 3 / 120;
            edit(h, 0xb6, 0, -by as i64)
        }
        WM_VSCROLL | WM_HSCROLL => {
            let i = info(h);
            state(h, |e: &mut E| {
                let down = id == WM_VSCROLL;
                let (one, page) = if down {
                    (1, rows(&i, e) as i32)
                } else {
                    (16, i.w / 2)
                };
                let now = if down { e.top as i32 } else { e.left };
                let to = match w & 0xffff {
                    0 => now - one,
                    1 => now + one,
                    2 => now - page,
                    3 => now + page,
                    // More than sixteen bits hold: ask the bar.
                    4 | 5 => gui(|g| {
                        g.wins[&h].scroll[down as usize]
                            .track
                            .max((w >> 16 & 0xffff) as i32)
                    }),
                    6 => 0,
                    7 => i32::MAX / 2,
                    _ => now,
                };
                if down {
                    e.top = to.max(0) as usize;
                } else {
                    e.left = to.clamp(0, (e.widest + 20 - i.w).max(0));
                }
            });
            fit(h, false);
            0
        }
        WM_KEYDOWN => {
            let p = gui(|g| g.wins.get(&h).map_or(0, |w| w.parent));
            if key(h, w) {
                0
            } else if matches!(w, 0xd | 0x26 | 0x28 | 0x73)
                && gui(|g| {
                    g.wins
                        .get(&p)
                        .is_some_and(|w| controls::named(w, "ComboBox"))
                })
            {
                send(p, id, w, l)
            } else {
                default(h, id, w, l)
            }
        }
        WM_CHAR => {
            let (readonly, multi) = state(h, |e: &mut E| (e.readonly, e.multi));
            let c = w as u32;
            match c {
                1 => return edit(h, 0xb1, 0, -1),
                3 => return edit(h, 0x301, 0, 0),
                22 => return edit(h, 0x302, 0, 0),
                24 => return edit(h, 0x300, 0, 0),
                26 => return edit(h, 0x304, 0, 0),
                _ if readonly => {}
                8 | 0x7f => {
                    state(h, |e: &mut E| {
                        if e.a == e.c {
                            e.a = if c == 8 {
                                e.step(e.c, -1)
                            } else {
                                e.word(e.c, -1)
                            };
                        }
                    });
                    replace(h, "", true);
                }
                13 | 10 if multi => replace(h, "\r\n", true),
                9 if multi => replace(h, "\t", true),
                0..32 => {}
                _ => {
                    if let Some(c) = char::from_u32(c) {
                        replace(h, c.encode_utf8(&mut [0; 4]), true);
                    }
                }
            }
            0
        }
        0x300 => {
            copy_out(h);
            if !state(h, |e: &mut E| e.readonly) {
                replace(h, "", true);
            }
            0
        }
        0x301 => {
            copy_out(h);
            0
        }
        0x302 => {
            if !state(h, |e: &mut E| e.readonly)
                && let Some(t) = user::paste()
            {
                replace(h, &t, true);
            }
            0
        }
        0x303 => {
            replace(h, "", true);
            0
        }
        0x304 | 0xc7 => {
            let did = state(h, |e: &mut E| {
                let Some((at, old, new)) = e.undo.pop() else {
                    return false;
                };
                let n = new.len();
                e.put(h, at, at + n, &old, false);
                // Undone again, it comes back.
                e.undo.push((at, new, old));
                true
            });
            if did {
                fit(h, true);
                command(h, 0x300);
            }
            did as i64
        }
        0xb0 => state(h, |e: &mut E| {
            let (a, b) = e.sel();
            for (p, v) in [(w, a), (l as u64, b)] {
                if p != 0 {
                    *(p as *mut u32) = v as u32;
                }
            }
            if b > 0xffff { -1 } else { (b << 16 | a) as i64 }
        }),
        0xb1 => {
            state(h, |e: &mut E| {
                let n = e.t.len();
                let (a, b) = (w as i32, l as i32);
                if a == -1 {
                    e.a = e.c;
                } else {
                    e.a = (a.max(0) as usize).min(n);
                    e.c = if b < 0 { n } else { (b as usize).min(n) };
                }
            });
            fit(h, !state(h, |e: &mut E| e.multi));
            1
        }
        0xb2 => {
            let i = info(h);
            *(l as *mut [i32; 4]) = [PAD, 0, i.w - PAD, i.h];
            0
        }
        0xb5 => edit(h, WM_VSCROLL, w, 0),
        0xb6 => {
            state(h, |e: &mut E| {
                e.top = (e.top as i64 + l as i32 as i64).max(0) as usize
            });
            fit(h, false);
            1
        }
        0xb7 => {
            fit(h, true);
            1
        }
        0xb8 => state(h, |e: &mut E| e.modified as i64),
        0xb9 => state(h, |e: &mut E| {
            e.modified = w != 0;
            0
        }),
        0xba => state(h, |e: &mut E| e.lines.len() as i64),
        0xbb => state(h, |e: &mut E| {
            let n = if w as i32 == -1 {
                e.line_of(e.c)
            } else {
                w as usize
            };
            e.lines.get(n).map_or(-1, |l| l.0 as i64)
        }),
        0xc1 => state(h, |e: &mut E| {
            let n = e.line_of(if w as i32 == -1 { e.c } else { w as usize });
            (e.lines[n].1 - e.lines[n].0) as i64
        }),
        0xc2 => {
            let s = if l == 0 { String::new() } else { wide(l as _) };
            let limit = state(h, |e: &mut E| std::mem::replace(&mut e.limit, usize::MAX));
            replace(h, &s, w != 0);
            state(h, |e: &mut E| e.limit = limit);
            0
        }
        0xc4 => state(h, |e: &mut E| {
            let Some(&(a, b)) = e.lines.get(w as usize) else {
                return 0;
            };
            let n = (b - a).min(*(l as *const u16) as usize);
            std::ptr::copy_nonoverlapping(e.t[a..].as_ptr(), l as *mut u16, n);
            n as i64
        }),
        0xc5 => state(h, |e: &mut E| {
            e.limit = if w == 0 { 1 << 30 } else { w as usize };
            0
        }),
        0xc6 => state(h, |e: &mut E| !e.undo.is_empty() as i64),
        0xc9 => state(h, |e: &mut E| {
            e.line_of(if w as i32 == -1 {
                e.sel().0
            } else {
                w as usize
            }) as i64
        }),
        0xcc => {
            state(h, |e: &mut E| {
                e.password = w as u16;
                e.layout();
            });
            redraw(h);
            0
        }
        0xcd => state(h, |e: &mut E| {
            e.undo.clear();
            0
        }),
        0xce => state(h, |e: &mut E| if e.multi { e.top as i64 } else { 0 }),
        0xcf => {
            state(h, |e: &mut E| e.readonly = w != 0);
            gui(|g| {
                g.wins
                    .get_mut(&h)
                    .map(|x| x.style = x.style & !0x800 | if w != 0 { 0x800 } else { 0 })
            });
            redraw(h);
            1
        }
        0xd2 => state(h, |e: &mut E| e.password as i64),
        0xd3 => {
            state(h, |e: &mut E| {
                let (a, b) = ((l & 0xffff) as i32, (l >> 16 & 0xffff) as i32);
                let ok = |v: i32| if v == 0xffff { 0 } else { v };
                if w & 1 != 0 {
                    e.margin.0 = ok(a);
                }
                if w & 2 != 0 {
                    e.margin.1 = ok(b);
                }
            });
            redraw(h);
            0
        }
        0xd4 => state(h, |e: &mut E| (e.margin.0 | e.margin.1 << 16) as i64),
        0xd5 => state(h, |e: &mut E| e.limit as i64),
        0xd6 => {
            let i = info(h);
            state(h, |e: &mut E| {
                let c = (w as usize).min(e.t.len());
                let n = e.line_of(c);
                let x = e.width(e.lines[n].0, c) + PAD + e.margin.0 - e.left;
                pack(x, (n as i32 - e.top as i32) * e.lh + drop_(&i, e))
            })
        }
        0xd7 => {
            let k = index_at(h, l);
            state(h, |e: &mut E| (k & 0xffff | e.line_of(k) << 16) as i64)
        }
        0x1501 => {
            let t = wide(l as _);
            state(h, |e: &mut E| e.cue = t);
            redraw(h);
            1
        }
        _ => default(h, id, w, l),
    }
}
