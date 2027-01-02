//! What the desktop's programs are made of: a window (a Wayland client
//! with shared-memory buffers) and simple widgets, in the desktop's
//! theme. A program draws its whole window from its state each time; a
//! widget drawn where the mouse was clicked says so when it is drawn.

use crate::buffers::Buffers;
use crate::clip::Clip;
use crate::font::Font;
use crate::gfx::{Canvas, Rect, dev, lerp, rgb, rgba};
use crate::icons::{self, Icon};
use crate::look;
use crate::segterm::{Wl, key_bytes, key_char, keypad};
use crate::sharp::{Scale, Sharp};
use crate::sys::{self, POLLIN, PollFd};
use crate::theme::Theme;
use crate::wire::{Args, Event, messages};
use std::io;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// A key that went down.
#[derive(Clone, Copy, Debug)]
pub struct Key {
    /// Linux's key code.
    pub code: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// The character it types, without Control and Alt.
    pub ch: Option<char>,
}

/// Key codes programs use.
pub mod code {
    pub const ESC: u32 = 1;
    pub const BACKSPACE: u32 = 14;
    pub const TAB: u32 = 15;
    pub const ENTER: u32 = 28;
    pub const KPENTER: u32 = 96;
    pub const F2: u32 = 60;
    pub const F5: u32 = 63;
    pub const HOME: u32 = 102;
    pub const UP: u32 = 103;
    pub const PAGEUP: u32 = 104;
    pub const LEFT: u32 = 105;
    pub const RIGHT: u32 = 106;
    pub const END: u32 = 107;
    pub const DOWN: u32 = 108;
    pub const PAGEDOWN: u32 = 109;
    pub const DELETE: u32 = 111;
}

/// A program: its state, drawn into a window.
pub trait App {
    /// Draws the window, and takes what was clicked and typed.
    fn frame(&mut self, ui: &mut Ui);
    /// How often it is drawn without being touched.
    fn every(&self) -> Option<Duration> {
        None
    }
    /// Asked at each of these times: whether there is anything new to draw.
    fn stale(&mut self) -> bool {
        true
    }
    /// The window is to be closed; false keeps it open.
    fn closing(&mut self) -> bool {
        true
    }
}

/// The state of a text field.
#[derive(Default, Clone)]
pub struct Field {
    pub text: String,
    /// In characters.
    pub cursor: usize,
    /// Where a selection began, which goes on to the cursor.
    mark: Option<usize>,
    /// It shows as dots, and cannot be copied.
    pub secret: bool,
}

impl Field {
    pub fn new(text: &str) -> Field {
        Field {
            text: text.into(),
            cursor: text.chars().count(),
            ..Field::default()
        }
    }
    /// The same with all of it selected.
    pub fn chosen(text: &str) -> Field {
        let mut f = Field::new(text);
        f.mark = Some(0);
        f
    }
    /// Selects the first `n` characters (a name without its end).
    pub fn choose(&mut self, n: usize) {
        (self.mark, self.cursor) = (Some(0), n);
    }
    fn at(&self, i: usize) -> usize {
        self.text
            .char_indices()
            .nth(i)
            .map_or(self.text.len(), |(b, _)| b)
    }
    /// How its first `n` characters look.
    fn shown(&self, n: usize) -> String {
        if self.secret {
            return "\u{2022}".repeat(n.min(self.text.chars().count()));
        }
        self.text[..self.at(n)].into()
    }
    /// What is selected, in characters.
    fn range(&self) -> Option<(usize, usize)> {
        let m = self.mark.filter(|&m| m != self.cursor)?;
        Some((m.min(self.cursor), m.max(self.cursor)))
    }
    fn selected(&self) -> Option<&str> {
        let (a, b) = self.range()?;
        Some(&self.text[self.at(a)..self.at(b)])
    }
    fn insert(&mut self, s: &str) {
        if let Some((a, b)) = self.range() {
            self.text.replace_range(self.at(a)..self.at(b), "");
            self.cursor = a;
        }
        self.mark = None;
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        self.text.insert_str(self.at(self.cursor), &s);
        self.cursor += s.chars().count();
    }
    /// Where the word before or after the cursor ends.
    fn word(&self, on: bool) -> usize {
        let all: Vec<char> = self.text.chars().collect();
        let part = |i: usize| all.get(i).is_some_and(|c| c.is_alphanumeric());
        let mut i = self.cursor.min(all.len());
        if on {
            while i < all.len() && !part(i) {
                i += 1;
            }
            while part(i) {
                i += 1;
            }
        } else {
            while i > 0 && !part(i - 1) {
                i -= 1;
            }
            while i > 0 && part(i - 1) {
                i -= 1;
            }
        }
        i
    }
    fn key(&mut self, k: &Key) {
        let n = self.text.chars().count();
        if k.ctrl && k.ch == Some('a') {
            return self.choose(n);
        }
        let to = match k.code {
            code::BACKSPACE | code::DELETE if self.range().is_some() => return self.insert(""),
            code::BACKSPACE | code::DELETE => {
                let to = match (k.code == code::DELETE, k.ctrl) {
                    (on, true) => self.word(on),
                    (true, _) => (self.cursor + 1).min(n),
                    _ => self.cursor.saturating_sub(1),
                };
                self.mark = Some(to);
                return self.insert("");
            }
            code::LEFT if k.ctrl => self.word(false),
            code::RIGHT if k.ctrl => self.word(true),
            // (From a selection to its end, as everywhere.)
            code::LEFT if !k.shift && self.range().is_some() => self.range().unwrap().0,
            code::RIGHT if !k.shift && self.range().is_some() => self.range().unwrap().1,
            code::LEFT => self.cursor.saturating_sub(1),
            code::RIGHT => (self.cursor + 1).min(n),
            code::HOME => 0,
            code::END => n,
            _ => {
                if let Some(c) = k.ch.filter(|_| !k.alt && !k.ctrl) {
                    self.insert(c.encode_utf8(&mut [0; 4]));
                }
                return;
            }
        };
        self.mark = k.shift.then(|| self.mark.unwrap_or(self.cursor));
        self.cursor = to;
    }
}

/// How a button looks.
#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Plain,
    /// What is most likely wanted.
    Main,
    /// What takes something away.
    Danger,
    /// No box until the pointer is over it.
    Flat,
}

pub struct Ui {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
    /// Pixels in `px` for one of those that all is measured in.
    pub k: f32,
    /// Nothing is drawn, or clicked, outside this.
    pub clip: Rect,
    pub t: &'static Theme,
    pub font: Font,
    pub bold: Font,
    pub mono: Font,
    pub mx: i32,
    pub my: i32,
    /// The left button is down.
    pub down: bool,
    /// The left button went down now: 1, or 2 for a double click.
    pub click: u32,
    pub rclick: bool,
    /// The middle button went down now.
    pub mclick: bool,
    /// The buttons at the mouse's side: -1 for back, 1 for forward.
    pub side_click: i32,
    /// These were held when that happened.
    pub shift: bool,
    pub control: bool,
    /// Lines the wheel turned, down positive.
    pub wheel: i32,
    pub keys: Vec<Key>,
    /// The clipboard, when Control+V was typed.
    pub pasted: Option<String>,
    /// Text to put on the clipboard.
    pub copied: Option<String>,
    /// Files to put there: as text, as a list of addresses, and whether they
    /// are to move.
    pub copied_files: Option<(String, String, bool)>,
    /// Set to have the clipboard's files in `pasted_files` in the next frame.
    pub want_files: bool,
    /// Set to what was selected with the mouse, for the middle button.
    pub marked: Option<String>,
    /// Set to have that in `pasted` in the next frame.
    pub want_marked: bool,
    pub pasted_files: Option<(String, bool)>,
    /// Which field has the keyboard, and which widget the mouse holds.
    pub focus: u32,
    pub held: u32,
    pub title: String,
    pub quit: bool,
}

/// What was clicked and typed, put away while something covers it.
pub struct Masked(i32, i32, u32, bool, i32, Vec<Key>, Option<String>);

impl Ui {
    pub fn new(w: i32, h: i32) -> Ui {
        let t = crate::theme::saved();
        let (font, bold, mono) = fonts(t);
        let mut ui = Ui {
            w,
            h,
            px: vec![0; (w * h) as usize],
            k: 1.0,
            clip: Rect::new(0, 0, w, h),
            t,
            font,
            bold,
            mono,
            mx: -1,
            my: -1,
            down: false,
            click: 0,
            rclick: false,
            mclick: false,
            side_click: 0,
            shift: false,
            control: false,
            wheel: 0,
            keys: Vec::new(),
            pasted: None,
            copied: None,
            copied_files: None,
            want_files: false,
            marked: None,
            want_marked: false,
            pasted_files: None,
            focus: 0,
            held: 0,
            title: String::new(),
            quit: false,
        };
        if crate::theme::beside_kde() {
            ui.dress(true);
        }
        ui
    }

    /// Puts on the look that is chosen now; `plain` with KDE's shapes.
    pub fn dress(&mut self, plain: bool) {
        self.t = crate::theme::saved();
        if plain {
            // (Looks are for good; this happens when one is chosen.)
            self.t = Box::leak(Box::new(self.t.plain()));
        }
        (self.font, self.bold, self.mono) = fonts(self.t);
        for (to, name) in [
            (&mut self.font, "NotoSans-Regular"),
            (&mut self.bold, "NotoSans-SemiBold"),
        ] {
            if plain && let Some(f) = Font::named(name) {
                *to = f;
            }
        }
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        (self.w, self.h) = (w, h);
        self.px = vec![0; (dev(w, self.k) * dev(h, self.k)) as usize];
        self.clip = Rect::new(0, 0, w, h);
    }

    pub(crate) fn one_shot_done(&mut self) {
        self.click = 0;
        self.rclick = false;
        self.mclick = false;
        self.side_click = 0;
        self.wheel = 0;
        self.keys.clear();
        self.pasted = None;
    }

    /// Hides the mouse and keyboard from what is drawn next.
    pub fn mask(&mut self) -> Masked {
        let m = Masked(
            self.mx,
            self.my,
            self.click,
            self.rclick,
            self.wheel,
            std::mem::take(&mut self.keys),
            self.pasted.take(),
        );
        (self.mx, self.my) = (-1, -1);
        (self.click, self.rclick, self.wheel) = (0, false, 0);
        m
    }
    pub fn unmask(&mut self, m: Masked) {
        let Masked(mx, my, click, rclick, wheel, keys, pasted) = m;
        (self.mx, self.my) = (mx, my);
        (self.click, self.rclick, self.wheel) = (click, rclick, wheel);
        (self.keys, self.pasted) = (keys, pasted);
    }

    pub fn canvas(&mut self) -> Canvas<'_> {
        let mut c = Canvas::scaled(self.w, self.h, self.k, &mut self.px);
        c.clip = self.clip;
        c
    }

    pub fn over(&self, r: Rect) -> bool {
        r.contains(self.mx, self.my) && self.clip.contains(self.mx, self.my)
    }
    pub fn clicked(&self, r: Rect) -> bool {
        self.click > 0 && self.over(r)
    }

    /// Takes the key press `f` picks, if there is one.
    pub fn key(&mut self, f: impl Fn(&Key) -> bool) -> Option<Key> {
        let i = self.keys.iter().position(f)?;
        Some(self.keys.remove(i))
    }
    pub fn pressed(&mut self, code: u32) -> bool {
        self.key(|k| k.code == code && !k.ctrl && !k.alt).is_some()
    }
    /// Control and a letter.
    pub fn ctrl(&mut self, c: char) -> bool {
        self.key(|k| k.ctrl && k.ch.is_some_and(|x| x.eq_ignore_ascii_case(&c)))
            .is_some()
    }

    // Colours, from the theme.
    pub fn bg(&self) -> u32 {
        self.t.content
    }
    pub fn side(&self) -> u32 {
        self.t.menu
    }
    pub fn face(&self) -> u32 {
        lerp(self.t.menu, self.t.text, 26) & 0xff_ffff
    }

    pub fn fill(&mut self, r: Rect, color: u32) {
        self.canvas().fill(r, rgb(color));
    }

    /// A box to put things on.
    pub fn card(&mut self, r: Rect) {
        let (t, face) = (self.t, self.side());
        let mut c = self.canvas();
        if t.pixel {
            look::outline(&mut c, r.grow(2), 2, rgb(crate::theme::P_INK));
            look::bevel(&mut c, r, face, false);
        } else {
            c.round_rect(r, t.radius.min(10), rgb(face));
        }
    }

    /// Text in `r`, centred up and down, cut to fit; `size` in pixels.
    pub fn label(&mut self, r: Rect, size: u16, text: &str, color: u32) {
        let base = r.y + r.h / 2 + size as i32 * 5 / 13;
        let mut c = Canvas::scaled(self.w, self.h, self.k, &mut self.px);
        c.clip = self.clip;
        c.text_fit(&mut self.font, size, r.x, base, text, r.w, rgb(color));
    }
    pub fn strong(&mut self, r: Rect, size: u16, text: &str, color: u32) {
        let base = r.y + r.h / 2 + size as i32 * 5 / 13;
        let mut c = Canvas::scaled(self.w, self.h, self.k, &mut self.px);
        c.clip = self.clip;
        c.text_fit(&mut self.bold, size, r.x, base, text, r.w, rgb(color));
    }
    /// Text that ends at the right edge of `r`.
    pub fn label_right(&mut self, r: Rect, size: u16, text: &str, color: u32) {
        let w = self.font.width(text, size).min(r.w);
        self.label(Rect::new(r.x + r.w - w, r.y, w + 1, r.h), size, text, color);
    }
    pub fn label_centre(&mut self, r: Rect, size: u16, text: &str, color: u32) {
        let w = self.font.width(text, size).min(r.w);
        let at = Rect::new(r.x + (r.w - w) / 2, r.y, w + 1, r.h);
        self.label(at, size, text, color);
    }
    pub fn icon(&mut self, i: Icon, cx: i32, cy: i32, size: i32, color: u32) {
        let pixel = self.t.pixel;
        icons::draw(&mut self.canvas(), pixel, i, cx, cy, size, color);
    }

    fn button_box(&mut self, r: Rect, look: Look, over: bool) -> u32 {
        let t = self.t;
        let (face, ink) = match look {
            Look::Main => (t.accent, t.on_accent()),
            Look::Danger => (t.close, 0xff_ff_ff),
            _ => (self.face(), t.text),
        };
        let sunken = over && self.down;
        let mut c = self.canvas();
        if look == Look::Flat && !over {
            return ink;
        }
        if t.pixel {
            look::outline(&mut c, r.grow(2), 2, rgb(crate::theme::P_INK));
            let f = if over {
                lerp(face, if t.light { t.text } else { 0xff_ff_ff }, 30)
            } else {
                face
            };
            look::bevel(&mut c, r, f & 0xff_ffff, sunken);
        } else {
            let k = if sunken { 10 } else { 28 };
            let f = if over {
                lerp(face, if t.light { t.text } else { 0xff_ff_ff }, k)
            } else {
                face
            };
            c.round_rect(r, t.radius.min(7), rgb(f & 0xff_ffff));
        }
        ink
    }

    pub fn button(&mut self, r: Rect, label: &str, look: Look) -> bool {
        let over = self.over(r);
        let ink = self.button_box(r, look, over);
        self.label_centre(r, 13, label, ink);
        self.clicked(r)
    }

    /// A button with a picture, greyed and dead unless `on`.
    pub fn icon_button(&mut self, r: Rect, icon: Icon, look: Look, on: bool) -> bool {
        let over = on && self.over(r);
        let ink = self.button_box(r, look, over);
        let ink = if on {
            ink
        } else {
            lerp(self.t.menu, ink, 90) & 0xff_ffff
        };
        let size = (r.h.min(r.w) * 5 / 9).max(14);
        self.icon(icon, r.x + r.w / 2, r.y + r.h / 2, size, ink);
        on && self.clicked(r)
    }

    /// A line of a list or a side bar.
    pub fn row(&mut self, r: Rect, selected: bool) -> bool {
        let over = self.over(r);
        let t = self.t;
        let mut c = self.canvas();
        if selected {
            if t.pixel {
                look::bevel(&mut c, r, t.select, false);
            } else {
                c.round_rect(r, t.radius.min(7), rgba(t.accent, 90));
            }
        } else if over {
            let light = rgba(t.text, 18);
            if t.pixel {
                c.fill(r, light);
            } else {
                c.round_rect(r, t.radius.min(7), light);
            }
        }
        self.clicked(r)
    }

    /// An entry of a side bar.
    pub fn nav(&mut self, r: Rect, icon: Icon, label: &str, selected: bool) -> bool {
        let hit = self.row(r, selected);
        let t = self.t;
        let ink = if selected || t.pixel {
            t.text
        } else {
            t.accent
        };
        self.icon(icon, r.x + 18, r.y + r.h / 2, 16, ink);
        self.label(Rect::new(r.x + 36, r.y, r.w - 42, r.h), 13, label, t.text);
        hit
    }

    /// A switch; true when it was turned.
    pub fn toggle(&mut self, x: i32, y: i32, on: bool) -> bool {
        let r = Rect::new(x, y, 42, 22);
        let t = self.t;
        let track = if on { t.accent } else { self.face() };
        let mut c = self.canvas();
        let knob = if on { r.x + 22 } else { r.x + 2 };
        if t.pixel {
            look::outline(&mut c, r.grow(2), 2, rgb(crate::theme::P_INK));
            look::bevel(&mut c, r, track, true);
            look::bevel(&mut c, Rect::new(knob, r.y + 2, 18, 18), t.text, false);
        } else {
            c.round_rect(r, 11, rgb(track));
            c.circle(knob as f32 + 9.0, r.y as f32 + 11.0, 8.5, rgb(0xff_ff_ff));
        }
        self.clicked(r)
    }

    /// A slider from 0 to 1; true while it is moved.
    pub fn slider(&mut self, id: u32, r: Rect, v: &mut f32) -> bool {
        if self.clicked(r.grow(4)) {
            self.held = id;
        }
        let moved = self.held == id && self.down;
        if moved {
            *v = ((self.mx - r.x) as f32 / r.w as f32).clamp(0.0, 1.0);
        }
        let (t, face) = (self.t, self.face());
        let cy = r.y + r.h / 2;
        let at = r.x + (r.w as f32 * *v) as i32;
        let mut c = self.canvas();
        c.round_rect(
            Rect::new(r.x, cy - 3, r.w, 6),
            3 * !t.pixel as i32,
            rgb(face),
        );
        c.round_rect(
            Rect::new(r.x, cy - 3, at - r.x, 6),
            3 * !t.pixel as i32,
            rgb(t.accent),
        );
        if t.pixel {
            look::bevel(&mut c, Rect::new(at - 6, cy - 9, 12, 18), t.text, false);
        } else {
            c.circle(at as f32, cy as f32, 8.0, rgb(0xff_ff_ff));
        }
        moved
    }

    /// How full something is, 0 to 1.
    pub fn meter(&mut self, r: Rect, v: f32) {
        let (t, face) = (self.t, self.face());
        let rad = if t.pixel { 0 } else { r.h / 2 };
        let mut c = self.canvas();
        c.round_rect(r, rad, rgb(face));
        let w = (r.w as f32 * v.clamp(0.0, 1.0)) as i32;
        let col = if v > 0.9 { t.close } else { t.accent };
        if w > 0 {
            c.round_rect(Rect::new(r.x, r.y, w, r.h), rad, rgb(col));
        }
    }

    /// A line of text to type in; true when Enter was pressed in it.
    pub fn field(&mut self, id: u32, r: Rect, f: &mut Field, hint: &str) -> bool {
        // (No other part of a window has such a number.)
        let held = id | 1 << 30;
        let inner = Rect::new(r.x + 8, r.y, r.w - 16, r.h);
        // Long text is moved left so that the cursor shows.
        let moved = |ui: &mut Ui, f: &Field| {
            let before = ui.font.width(&f.shown(f.cursor), 13);
            (before - inner.w + 4).max(0)
        };
        let middle = self.mclick && self.over(r);
        let drag = self.held == held && self.click == 0;
        if self.clicked(r) || middle || (drag && self.down) {
            let mut n = 0;
            let mut at = inner.x - if self.focus == id { moved(self, f) } else { 0 };
            for c in f.shown(usize::MAX).chars() {
                let w = self.font.width(c.encode_utf8(&mut [0; 4]), 13);
                if at + w / 2 > self.mx {
                    break;
                }
                at += w;
                n += 1;
            }
            self.focus = id;
            f.cursor = n;
            if middle {
                f.mark = None;
                self.want_marked = true;
            } else if self.click == 2 {
                f.choose(f.text.chars().count());
            } else if self.click == 1 {
                (self.held, f.mark) = (held, Some(n));
            }
        } else if drag && !f.secret {
            // (Let go: the middle button pastes it from here.)
            self.marked = f.selected().map(String::from).or(self.marked.take());
        } else if self.click > 0 && self.focus == id {
            self.focus = 0;
        }
        let mut entered = false;
        let focused = self.focus == id;
        if focused {
            let keep = |k: &Key| matches!(k.code, code::ESC | code::TAB);
            let (kept, mine): (Vec<Key>, Vec<Key>) =
                std::mem::take(&mut self.keys).into_iter().partition(keep);
            self.keys = kept;
            for k in mine {
                if matches!(k.code, code::ENTER | code::KPENTER) {
                    entered = true;
                } else if k.ctrl && matches!(k.ch, Some('c' | 'x')) {
                    if f.secret {
                        continue;
                    }
                    // (All of it if nothing is selected.)
                    let some = f.selected().map(String::from);
                    if k.ch == Some('x') && some.is_some() {
                        f.insert("");
                    }
                    self.copied = some.or_else(|| Some(f.text.clone()));
                } else {
                    f.key(&k);
                }
            }
            if let Some(p) = self.pasted.take() {
                f.insert(&p);
            }
        }
        let t = self.t;
        let mut c = self.canvas();
        let deep = lerp(t.content, 0, 70) & 0xff_ffff;
        if t.pixel {
            look::outline(&mut c, r.grow(2), 2, rgb(crate::theme::P_INK));
            look::bevel(&mut c, r, deep, true);
        } else {
            let edge = if focused {
                t.accent
            } else {
                lerp(t.menu, t.text, 50)
            };
            c.round_rect(r, t.radius.min(7), rgb(edge & 0xff_ffff));
            c.round_rect(r.grow(-1), t.radius.min(7) - 1, rgb(deep));
        }
        let saved = self.clip;
        self.clip = inner.intersect(&saved).unwrap_or(Rect::new(0, 0, 0, 0));
        if f.text.is_empty() {
            self.label(inner, 13, hint, t.dim);
        }
        let before = self.font.width(&f.shown(f.cursor), 13);
        let x = inner.x - moved(self, f);
        if let Some((a, b)) = f.range().filter(|_| focused) {
            let a = self.font.width(&f.shown(a), 13);
            let b = self.font.width(&f.shown(b), 13);
            let mark = Rect::new(x + a, r.y + 5, b - a, r.h - 10);
            self.canvas().fill(mark, rgba(t.accent, 110));
        }
        let line = Rect::new(x, r.y, 1 << 20, r.h);
        self.label(line, 13, &f.shown(usize::MAX), t.text);
        if focused {
            let at = Rect::new(x + before, r.y + 6, 1 + t.pixel as i32, r.h - 12);
            self.fill(at, t.text);
        }
        self.clip = saved;
        entered
    }

    /// Scrolls `len` pixels of content shown in `r` and draws where it
    /// is; `off` is how far it is moved up.
    pub fn scroll(&mut self, id: u32, r: Rect, len: i32, off: &mut i32) {
        if self.wheel != 0 && self.over(r) {
            *off += self.wheel * 48;
        }
        let most = (len - r.h).max(0);
        let bar = (r.h * r.h / len.max(1)).clamp(24.min(r.h), r.h);
        let track = Rect::new(r.x + r.w - 12, r.y, 12, r.h);
        if most > 0 {
            if self.clicked(track) {
                self.held = id;
            }
            if self.held == id && self.down {
                *off = (self.my - r.y - bar / 2) * most / (r.h - bar).max(1);
            }
        }
        *off = (*off).clamp(0, most);
        if most > 0 {
            let y = r.y + (r.h - bar) * *off / most;
            let (t, on) = (self.t, self.held == id || self.over(track));
            let col = rgba(t.text, if on { 150 } else { 80 });
            let rad = if t.pixel { 0 } else { 3 };
            self.canvas()
                .round_rect(Rect::new(r.x + r.w - 8, y, 6, bar), rad, col);
        }
    }

    /// A question over the window: its buttons, the last one meant most.
    /// Esc is the first, Enter the last.
    pub fn ask(&mut self, title: &str, text: &str, buttons: &[(&str, Look)]) -> Option<usize> {
        let w = 420.min(self.w - 20);
        let font = &mut self.font;
        let lines = wrapped(text, |s| font.width(s, 13) <= w - 40);
        let h = 104 + 20 * lines.len() as i32;
        let r = Rect::new((self.w - w) / 2, (self.h - h) / 2, w, h);
        let whole = Rect::new(0, 0, self.w, self.h);
        self.canvas().fill(whole, rgba(0, 120));
        self.card(r);
        let t = self.t;
        self.strong(Rect::new(r.x + 20, r.y + 14, w - 40, 24), 15, title, t.text);
        for (i, l) in lines.iter().enumerate() {
            let at = Rect::new(r.x + 20, r.y + 42 + 20 * i as i32, w - 40, 20);
            self.label(at, 13, l, t.dim);
        }
        let mut hit = None;
        let mut x = r.x + w - 20;
        for (i, (b, look)) in buttons.iter().enumerate().rev() {
            let bw = (self.font.width(b, 13) + 32).max(84);
            x -= bw;
            if self.button(Rect::new(x, r.y + h - 46, bw, 30), b, *look) {
                hit = Some(i);
            }
            x -= 10;
        }
        if self.pressed(code::ESC) {
            hit = Some(0);
        }
        if self.pressed(code::ENTER) || self.pressed(code::KPENTER) {
            hit = Some(buttons.len() - 1);
        }
        hit
    }
}

/// `text` in lines that fit, broken between words, or in one that is too long.
fn wrapped(text: &str, mut fits: impl FnMut(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    for l in text.lines().take(12) {
        let mut line = String::new();
        for word in l.split(' ') {
            let gap = if line.is_empty() { "" } else { " " };
            if fits(&format!("{line}{gap}{word}")) {
                line = format!("{line}{gap}{word}");
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            for c in word.chars() {
                if !line.is_empty() && !fits(&format!("{line}{c}")) {
                    out.push(std::mem::take(&mut line));
                }
                line.push(c);
            }
        }
        out.push(line);
    }
    out
}

fn fonts(t: &Theme) -> (Font, Font, Font) {
    let load = |name: &str, bold: bool| {
        (!t.pixel)
            .then(|| Font::named(name))
            .flatten()
            .unwrap_or_else(|| Font::pixel(bold))
    };
    (
        load("DejaVuSans", false),
        load("DejaVuSans-Bold", true),
        load("DejaVuSansMono", false),
    )
}

/// A size in bytes for people.
pub fn size_text(bytes: u64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u + 1 < units.len() {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 || v >= 100.0 {
        format!("{v:.0} {}", units[u])
    } else {
        format!("{v:.1} {}", units[u])
    }
}

/// The user's home directory.
pub fn home() -> std::path::PathBuf {
    std::env::var_os("HOME").map_or("/root".into(), Into::into)
}

/// The terminal, which is the same in all desktops.
pub fn terminal() -> &'static str {
    "segterm"
}

/// What shows a folder: the user's choice, or in SegOS's own desktop its own.
pub fn files() -> &'static str {
    match std::env::var("XDG_CURRENT_DESKTOP") {
        Ok(d) if !d.is_empty() && d != "SegOS" => "segos-files",
        _ => "segfiles",
    }
}

/// Starts a program of the desktop without waiting for it.
pub fn start(program: impl AsRef<std::ffi::OsStr>, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let mut child = std::process::Command::new(program).args(args).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[derive(Default)]
struct Ids {
    registry: u32,
    compositor: u32,
    shm: u32,
    wm: u32,
    seat: u32,
    surface: u32,
    xsurface: u32,
    toplevel: u32,
    keyboard: u32,
    pointer: u32,
    frame: u32,
    sync: u32,
    frames: u32,
}

struct Window<'a> {
    app: &'a mut dyn App,
    ui: Ui,
    wl: Wl,
    ids: Ids,
    clip: Clip,
    serial: u32,
    mods: u32,
    want: Option<(i32, i32)>,
    configured: bool,
    bufs: Buffers,
    sharp: Sharp,
    scale: Scale,
    dirty: bool,
    repeat: Option<(u32, Instant)>,
    repeat_rate: (i32, i32),
    wheel: f64,
    last_click: Option<(Instant, i32, i32)>,
    shown_title: String,
}

/// Runs `app` in a window of its own, or with `--snapshot FILE` among
/// `args` draws it into a PNG.
pub fn run(name: &str, args: &[String], w: i32, h: i32, app: &mut dyn App) {
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        let mut ui = Ui::new(w, h);
        app.frame(&mut ui);
        app.frame(&mut ui);
        let out = args.get(i + 1).map_or("window.png", |s| s.as_str());
        std::fs::write(out, crate::png::encode(w as u32, h as u32, &ui.px)).expect("write");
        return;
    }
    let r = Wl::connect().and_then(|wl| {
        let mut win = Window {
            app,
            ui: Ui::new(w, h),
            wl,
            ids: Ids::default(),
            clip: Clip::default(),
            serial: 0,
            mods: 0,
            want: None,
            configured: false,
            bufs: Buffers::default(),
            sharp: Sharp::default(),
            scale: Scale::default(),
            dirty: true,
            repeat: None,
            repeat_rate: (25, 400),
            wheel: 0.0,
            last_click: None,
            shown_title: String::new(),
        };
        win.start(name)?;
        win.event_loop()
    });
    if let Err(e) = r {
        eprintln!("{name}: {e}");
        std::process::exit(1);
    }
}

/// The key press an event of key `code` is, with the modifiers' mask.
pub(crate) fn key_of(code: u32, mods: u32) -> Key {
    let code = keypad(code, mods);
    // (With Control it is the key's letter, on any keyboard.)
    let ch = match mods & 4 {
        0 => key_char(code, mods),
        _ => crate::layout::typed(code, mods),
    };
    Key {
        code,
        ctrl: mods & 4 != 0,
        shift: mods & 1 != 0,
        alt: mods & 8 != 0,
        ch,
    }
}

impl Window<'_> {
    fn start(&mut self, name: &str) -> io::Result<()> {
        let wl = &mut self.wl;
        self.ids.registry = wl.id();
        self.ids.sync = wl.id();
        wl.send(Event::new(1, 1).u32(self.ids.registry));
        wl.send(Event::new(1, 0).u32(self.ids.sync));
        wl.flush(&[])?;
        while self.ids.sync != 0 && !self.ui.quit {
            self.wait(-1)?;
        }
        if self.ids.compositor == 0 || self.ids.shm == 0 || self.ids.wm == 0 {
            return Err(io::Error::other("the desktop lacks a needed global"));
        }
        self.clip.start(&mut self.wl, self.ids.seat);
        let wl = &mut self.wl;
        self.ids.surface = wl.id();
        self.ids.xsurface = wl.id();
        self.ids.toplevel = wl.id();
        let ids = &self.ids;
        wl.send(Event::new(ids.compositor, 0).u32(ids.surface));
        wl.send(Event::new(ids.wm, 2).u32(ids.xsurface).u32(ids.surface));
        wl.send(Event::new(ids.xsurface, 1).u32(ids.toplevel));
        self.scale = self.sharp.surface(wl, ids.surface);
        wl.send(Event::new(ids.toplevel, 3).string(name));
        if ids.frames != 0 {
            // The desktop draws the title bar: others than SegOS's ask.
            let frame = wl.id();
            wl.send(Event::new(ids.frames, 1).u32(frame).u32(ids.toplevel));
            wl.send(Event::new(frame, 1).u32(2));
        }
        wl.send(Event::new(ids.surface, 6));
        wl.flush(&[])
    }

    fn wait(&mut self, timeout: i32) -> io::Result<()> {
        let mut p = [PollFd {
            fd: self.wl.sock.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        sys::wait(&mut p, timeout)?;
        if p[0].revents != 0 {
            if !self.wl.read()? {
                self.ui.quit = true;
            }
            let (msgs, used) = messages(&self.wl.inbuf);
            self.wl.inbuf.drain(..used);
            for (obj, op, body) in msgs {
                self.event(obj, op, &body);
            }
        }
        Ok(())
    }

    /// Lets the program take what was just clicked or typed.
    fn act(&mut self) {
        (self.ui.shift, self.ui.control) = (self.mods & 1 != 0, self.mods & 4 != 0);
        self.app.frame(&mut self.ui);
        self.ui.one_shot_done();
        if std::mem::take(&mut self.ui.want_files) {
            self.ui.pasted_files = self.clip.paste_files(&mut self.wl);
            if self.ui.pasted_files.is_some() {
                self.app.frame(&mut self.ui);
                self.ui.pasted_files = None;
            }
        }
        if std::mem::take(&mut self.ui.want_marked) {
            self.ui.pasted = self.clip.paste_marked(&mut self.wl);
            self.app.frame(&mut self.ui);
            self.ui.one_shot_done();
        }
        if let Some(t) = self.ui.marked.take() {
            self.clip.marked.put(&mut self.wl, self.serial, t);
        }
        if let Some((text, list, cut)) = self.ui.copied_files.take() {
            let (wl, serial) = (&mut self.wl, self.serial);
            self.clip.copy_files(wl, serial, text, list, cut);
        }
        self.dirty = true;
        if let Some(t) = self.ui.copied.take() {
            self.clip.copy(&mut self.wl, self.serial, t);
        }
    }

    fn press(&mut self, code: u32) {
        let mut k = key_of(code, self.mods);
        // Insert with Control and Shift is the older way.
        let old = k.code == 110 && k.ctrl != k.shift;
        if old && k.ctrl {
            (k.code, k.ch) = (46, Some('c'));
        }
        if old && k.shift || k.ctrl && k.ch.is_some_and(|c| c.eq_ignore_ascii_case(&'v')) {
            self.ui.pasted = self.clip.paste(&mut self.wl);
        }
        self.ui.keys.push(k);
        self.act();
    }

    fn event(&mut self, obj: u32, op: u16, body: &[u8]) {
        let mut a = Args::new(body);
        if self.clip.event(&mut self.wl, obj, op, &mut a) {
            return;
        }
        if self.scale.event(obj, op, &mut a) {
            self.ui.k = self.scale.k;
            self.ui.resize(self.ui.w, self.ui.h);
            self.dirty = true;
            return;
        }
        let ids = &mut self.ids;
        if obj == 1 {
            if op == 0 {
                let (o, code) = (a.u32(), a.u32());
                eprintln!("protocol error on {o} ({code}): {:?}", a.string());
                self.ui.quit = true;
            }
        } else if obj == ids.registry && op == 0 {
            let (name, iface, ver) = (a.u32(), a.string().unwrap_or_default(), a.u32());
            let (slot, max) = match iface.as_str() {
                "wl_compositor" => (&mut ids.compositor, 4),
                "wl_shm" => (&mut ids.shm, 1),
                "xdg_wm_base" => (&mut ids.wm, 2),
                "wl_seat" => (&mut ids.seat, 5),
                crate::clip::MARKED => (&mut self.clip.marked.manager, 1),
                "wl_data_device_manager" => (&mut self.clip.manager, 3),
                "zxdg_decoration_manager_v1" => (&mut ids.frames, 1),
                other => match self.sharp.slot(other) {
                    Some(slot) => (slot, 1),
                    None => return,
                },
            };
            if *slot == 0 {
                *slot = self.wl.id();
                self.wl.send(
                    Event::new(ids.registry, 0)
                        .u32(name)
                        .string(&iface)
                        .u32(ver.min(max))
                        .u32(*slot),
                );
            }
        } else if obj == ids.sync && op == 0 {
            ids.sync = 0;
        } else if obj == ids.frame && op == 0 {
            ids.frame = 0;
        } else if obj == ids.wm && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(ids.wm, 3).u32(serial));
        } else if obj == ids.xsurface && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(ids.xsurface, 4).u32(serial));
            self.configured = true;
            if let Some((w, h)) = self.want.take()
                && (w, h) != (self.ui.w, self.ui.h)
            {
                self.ui.resize(w, h);
            }
            self.dirty = true;
        } else if obj == ids.toplevel {
            match op {
                0 => {
                    let (w, h) = (a.i32(), a.i32());
                    if w > 0 && h > 0 {
                        self.want = Some((w, h));
                    }
                }
                1 => {
                    self.ui.quit |= self.app.closing();
                    self.dirty = true;
                }
                _ => {}
            }
        } else if obj == ids.seat && op == 0 {
            let caps = a.u32();
            if caps & 2 != 0 && ids.keyboard == 0 {
                ids.keyboard = self.wl.id();
                self.wl.send(Event::new(ids.seat, 1).u32(ids.keyboard));
            }
            if caps & 1 != 0 && ids.pointer == 0 {
                ids.pointer = self.wl.id();
                self.wl.send(Event::new(ids.seat, 0).u32(ids.pointer));
            }
        } else if obj == ids.keyboard {
            self.keyboard(op, &mut a);
        } else if obj == ids.pointer {
            self.pointer(op, &mut a);
        } else if op == 0 {
            self.bufs.released(obj);
        }
    }

    fn keyboard(&mut self, op: u16, a: &mut Args) {
        match op {
            0 if !self.wl.fds.is_empty() => crate::layout::from_keymap(self.wl.fds.remove(0)),
            2 => self.repeat = None,
            3 => {
                let (serial, _time, code, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                self.serial = serial;
                if state == 1 {
                    self.press(code);
                    if self.repeat_rate.0 > 0 && !key_bytes(code, 0, false).is_empty() {
                        let delay = Duration::from_millis(self.repeat_rate.1.max(0) as u64);
                        self.repeat = Some((code, Instant::now() + delay));
                    }
                } else if self.repeat.is_some_and(|(k, _)| k == code) {
                    self.repeat = None;
                }
            }
            4 => {
                let (_serial, dep, latched, locked) = (a.u32(), a.u32(), a.u32(), a.u32());
                self.mods = dep | latched | locked;
                crate::layout::set_group(a.u32());
            }
            5 => self.repeat_rate = (a.i32(), a.i32()),
            _ => {}
        }
    }

    fn pointer(&mut self, op: u16, a: &mut Args) {
        let at = |a: &mut Args| ((a.i32() >> 8), (a.i32() >> 8));
        match op {
            0 => {
                let (_serial, _surface) = (a.u32(), a.u32());
                (self.ui.mx, self.ui.my) = at(a);
                self.dirty = true;
            }
            1 => {
                (self.ui.mx, self.ui.my) = (-1, -1);
                self.dirty = true;
            }
            2 => {
                let _time = a.u32();
                (self.ui.mx, self.ui.my) = at(a);
                self.dirty = true;
            }
            3 => {
                let (serial, _time, button, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                self.serial = serial;
                let (x, y) = (self.ui.mx, self.ui.my);
                match (button, state) {
                    (0x110, 1) => {
                        let double = self.last_click.is_some_and(|(t, lx, ly)| {
                            t.elapsed().as_millis() < 400 && (lx - x).abs() + (ly - y).abs() < 6
                        });
                        self.last_click = (!double).then(|| (Instant::now(), x, y));
                        self.ui.down = true;
                        self.ui.click = 1 + double as u32;
                        self.act();
                    }
                    (0x110, _) => {
                        self.ui.down = false;
                        self.act();
                        self.ui.held = 0;
                    }
                    (0x111, 1) => {
                        self.ui.rclick = true;
                        self.act();
                    }
                    (0x112, 1) => {
                        self.ui.mclick = true;
                        self.act();
                    }
                    (0x113 | 0x114, 1) => {
                        self.ui.side_click = if button == 0x113 { -1 } else { 1 };
                        self.act();
                    }
                    _ => {}
                }
            }
            4 => {
                let (_time, axis) = (a.u32(), a.u32());
                if axis == 0 {
                    self.wheel += a.i32() as f64 / 256.0;
                    let lines = (self.wheel / 10.0).trunc();
                    if lines != 0.0 {
                        self.wheel -= lines * 10.0;
                        self.ui.wheel = lines as i32;
                        self.act();
                    }
                }
            }
            _ => {}
        }
    }

    fn event_loop(&mut self) -> io::Result<()> {
        let mut last = Instant::now();
        let mut theme = (crate::theme::stamp(), Instant::now());
        while !self.ui.quit {
            self.wl.flush(&[])?;
            let every = self.app.every();
            let until = |t: Instant| t.saturating_duration_since(Instant::now()).as_millis() as i32;
            let mut timeout = 1000;
            if let Some((_, at)) = self.repeat {
                timeout = timeout.min(until(at));
            }
            if let Some(e) = every {
                timeout = timeout.min(until(last + e) + 1);
            }
            self.wait(timeout)?;
            if let Some((code, at)) = self.repeat
                && Instant::now() >= at
            {
                self.press(code);
                let gap = 1000 / self.repeat_rate.0.max(1) as u64;
                self.repeat = Some((code, Instant::now() + Duration::from_millis(gap)));
            }
            if every.is_some_and(|e| last.elapsed() >= e) {
                last = Instant::now();
                self.dirty |= self.app.stale();
            }
            // Another theme was chosen: this window changes too.
            if theme.1.elapsed() > Duration::from_millis(900) {
                let stamp = crate::theme::stamp();
                if stamp != theme.0 {
                    self.ui.dress(crate::theme::beside_kde());
                    self.dirty = true;
                }
                theme = (stamp, Instant::now());
            }
            if self.dirty && self.configured && self.ids.frame == 0 {
                self.draw()?;
            }
        }
        // What was copied stays on the clipboard only while its program
        // runs, as on every Wayland desktop.
        self.wl.flush(&[])
    }

    fn draw(&mut self) -> io::Result<()> {
        self.app.frame(&mut self.ui);
        if self.ui.title != self.shown_title {
            self.shown_title = self.ui.title.clone();
            let id = self.ids.toplevel;
            self.wl.send(Event::new(id, 2).string(&self.shown_title));
        }
        let (w, h) = (self.ui.w, self.ui.h);
        let (bw, bh) = self.scale.size(w, h);
        let Some(b) = self.bufs.take(&mut self.wl, self.ids.shm, bw, bh)? else {
            return Ok(()); // it draws when one comes back
        };
        b.px()[..self.ui.px.len()].copy_from_slice(&self.ui.px);
        let buffer = b.id;
        self.ids.frame = self.wl.id();
        let ids = &self.ids;
        let s = ids.surface;
        self.scale.show(&mut self.wl, w, h);
        self.wl.send(Event::new(s, 1).u32(buffer).i32(0).i32(0));
        self.wl.send(Event::new(s, 2).i32(0).i32(0).i32(w).i32(h));
        self.wl.send(Event::new(s, 3).u32(ids.frame));
        self.wl.send(Event::new(s, 6));
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(f: &mut Field, codes: &[(u32, u32)]) {
        for &(c, m) in codes {
            f.key(&key_of(c, m));
        }
    }

    #[test]
    fn fields_edit() {
        let mut f = Field::new("ab");
        typed(&mut f, &[(code::LEFT, 0), (46, 1)]); // Shift+C
        assert_eq!((f.text.as_str(), f.cursor), ("aCb", 2));
        typed(&mut f, &[(code::BACKSPACE, 0), (code::DELETE, 0)]);
        assert_eq!(f.text, "a");
        typed(&mut f, &[(30, 4), (48, 0)]); // Control+A, b
        assert_eq!(f.text, "b");
    }

    #[test]
    fn a_field_is_marked_with_the_mouse() {
        let mut ui = Ui::new(300, 60);
        let r = Rect::new(0, 10, 300, 30);
        let mut f = Field::new("some words here");
        let edge = 8 + ui.font.width("some", 13);
        (ui.mx, ui.my, ui.click, ui.down) = (1, 20, 1, true);
        ui.field(5, r, &mut f, "");
        ui.one_shot_done();
        ui.mx = edge + 1;
        ui.field(5, r, &mut f, "");
        ui.down = false;
        ui.field(5, r, &mut f, "");
        assert_eq!(ui.marked.take().as_deref(), Some("some"));
        ui.held = 0;
        let copy = |ui: &mut Ui, f: &mut Field| {
            ui.keys.push(key_of(46, 4));
            ui.field(5, r, f, "");
            ui.copied.take()
        };
        assert_eq!(copy(&mut ui, &mut f).as_deref(), Some("some"));
        // What shows as dots stays there.
        f.secret = true;
        ui.field(5, r, &mut f, "");
        assert_eq!(copy(&mut ui, &mut f), None);
        assert_eq!(ui.marked, None);
        assert_eq!(f.shown(3), "\u{2022}\u{2022}\u{2022}");
    }

    #[test]
    fn parts_of_a_field() {
        let press = |f: &mut Field, code, ctrl, shift| {
            let (alt, ch) = (false, None);
            f.key(&Key {
                code,
                ctrl,
                shift,
                alt,
                ch,
            });
        };
        let mut f = Field::new("one two three");
        press(&mut f, code::LEFT, true, true);
        assert_eq!(f.selected(), Some("three"));
        f.insert("2\n");
        assert_eq!(f.text, "one two 2");
        press(&mut f, code::HOME, false, false);
        press(&mut f, code::RIGHT, false, true);
        press(&mut f, code::RIGHT, false, true);
        assert_eq!(f.selected(), Some("on"));
        press(&mut f, code::BACKSPACE, false, false);
        assert_eq!((f.text.as_str(), f.cursor), ("e two 2", 0));
        press(&mut f, code::END, false, false);
        press(&mut f, code::BACKSPACE, true, false);
        assert_eq!(f.text, "e two ");
        press(&mut f, code::BACKSPACE, false, false);
        assert_eq!((f.text.as_str(), f.cursor), ("e two", 5));
    }

    #[test]
    fn lines() {
        let short = |s: &str| s.len() <= 6;
        let l = wrapped("ab cd efg\nabcdefgh i\n ", short);
        assert_eq!(l, ["ab cd", "efg", "abcdef", "gh i", ""]);
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(999), "999 B");
        assert_eq!(size_text(1500), "1.5 kB");
        assert_eq!(size_text(250_000_000), "250 MB");
    }
}
