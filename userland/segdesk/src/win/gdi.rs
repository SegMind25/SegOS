//! gdi32: drawing. Pens, brushes, fonts, bitmaps and regions, and device
//! contexts that draw on windows and bitmaps. Shapes are rows of pixels
//! with hard edges, as GDI's are; text is the desktop's.

use super::user::{Gui, gui};
use super::*;
use crate::font::Font;
use crate::gfx::{Canvas, Rect, over};

/// An area: rectangles that do not overlap.
pub type Region = Vec<Rect>;

/// `a` without `r`.
pub fn without(a: Region, r: &Rect) -> Region {
    let mut out = Vec::new();
    for q in a {
        let Some(i) = q.intersect(r) else {
            out.push(q);
            continue;
        };
        let (qr, qb, ir, ib) = (q.x + q.w, q.y + q.h, i.x + i.w, i.y + i.h);
        let parts = [
            Rect::new(q.x, q.y, q.w, i.y - q.y),
            Rect::new(q.x, ib, q.w, qb - ib),
            Rect::new(q.x, i.y, i.x - q.x, i.h),
            Rect::new(ir, i.y, qr - ir, i.h),
        ];
        out.extend(parts.into_iter().filter(|p| p.w > 0 && p.h > 0));
    }
    out
}

pub fn within(a: &Region, b: &Region) -> Region {
    a.iter()
        .flat_map(|x| b.iter().filter_map(move |y| x.intersect(y)))
        .collect()
}

pub fn bounds(a: &Region) -> Rect {
    let mut it = a.iter();
    let Some(&f) = it.next() else {
        return Rect::new(0, 0, 0, 0);
    };
    it.fold(f, |b, r| union(&b, r))
}

pub fn union(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    let (r, l) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Rect::new(x, y, r - x, l - y)
}

/// COLORREF is blue, green, red; pixels are red, green, blue.
pub fn colour(c: u32) -> u32 {
    (c & 0xff) << 16 | c & 0xff00 | c >> 16 & 0xff
}

#[derive(Clone)]
pub struct Bitmap {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
    /// Two colours: a mask.
    pub mono: bool,
    /// Pixels in the program's own memory, in this format.
    pub dib: Option<(u64, Dib)>,
}

/// How a device-independent bitmap's pixels lie.
#[derive(Clone)]
pub struct Dib {
    pub w: i32,
    pub h: i32,
    pub up: bool,
    pub bits: u32,
    pub masks: [u32; 3],
    pub colours: Vec<u32>,
    /// Compressed as runs (1 or 2: BI_RLE8, BI_RLE4).
    pub runs: u32,
}

impl Dib {
    fn stride(&self) -> usize {
        ((self.w as usize * self.bits as usize).div_ceil(32)) * 4
    }
    pub fn size(&self) -> usize {
        self.stride() * self.h as usize
    }

    /// Reads BITMAPINFO; also where its pixels start if they follow it.
    pub unsafe fn parse(p: *const u8, indexes: bool) -> (Dib, usize) {
        let u = |o: usize| (p.add(o) as *const u32).read_unaligned();
        let s = |o: usize| (p.add(o) as *const u16).read_unaligned();
        let head = u(0) as usize;
        if head == 12 {
            let bits = s(10) as u32;
            let n = if bits <= 8 { 1usize << bits } else { 0 };
            let colours = (0..n).map(|i| u(12 + 3 * i) & 0xff_ffff).collect();
            let d = Dib {
                w: s(4) as i32,
                h: s(6) as i32,
                up: true,
                bits,
                masks: masks(bits),
                colours,
                runs: 0,
            };
            return (d, 12 + 3 * n);
        }
        let (h, bits, kind) = (u(8) as i32, s(14) as u32, u(16));
        let mut at = head;
        let mut m = masks(bits);
        if kind == 3 {
            m = [u(40), u(44), u(48)];
            if head == 40 {
                at += 12;
            }
        }
        let n = match u(32) as usize {
            0 if bits <= 8 => 1 << bits,
            n if bits <= 8 => n.min(256),
            _ => 0,
        };
        let colours = (0..n)
            .map(|i| {
                if indexes {
                    i as u32 * 0x01_01_01
                } else {
                    u(at + 4 * i) & 0xff_ffff
                }
            })
            .collect();
        let d = Dib {
            w: u(4) as i32,
            h: h.abs(),
            up: h > 0,
            bits,
            masks: m,
            colours,
            runs: if kind < 3 { kind } else { 0 },
        };
        (d, at + if indexes { 2 } else { 4 } * n)
    }

    /// Row `y` from the top of the pixels at `p`.
    fn row(&self, p: u64, y: i32) -> u64 {
        let y = if self.up { self.h - 1 - y } else { y };
        p + y as u64 * self.stride() as u64
    }

    pub unsafe fn load(&self, p: u64) -> Vec<u32> {
        let mut out = vec![0; (self.w * self.h) as usize];
        if self.runs != 0 {
            self.unpack(p, &mut out);
            return out;
        }
        for y in 0..self.h {
            let from = self.row(p, y) as *const u8;
            let to = &mut out[(y * self.w) as usize..((y + 1) * self.w) as usize];
            for (x, t) in to.iter_mut().enumerate() {
                *t = self.pixel(from, x);
            }
        }
        out
    }

    unsafe fn pixel(&self, row: *const u8, x: usize) -> u32 {
        let index = |i: u8| {
            self.colours
                .get(i as usize)
                .map_or(0xff00_0000, |c| 0xff00_0000 | c)
        };
        match self.bits {
            32 if self.masks[0] == 0xff_0000 => (row.add(4 * x) as *const u32).read_unaligned(),
            24 => {
                let p = row.add(3 * x);
                0xff00_0000 | (*p.add(2) as u32) << 16 | (*p.add(1) as u32) << 8 | *p as u32
            }
            8 => index(*row.add(x)),
            4 => index(*row.add(x / 2) >> (4 * (1 - x % 2)) & 15),
            1 => index(*row.add(x / 8) >> (7 - x % 8) & 1),
            b => {
                let v = if b == 32 {
                    (row.add(4 * x) as *const u32).read_unaligned()
                } else {
                    (row.add(2 * x) as *const u16).read_unaligned() as u32
                };
                let c = |m: u32| {
                    let top = m >> m.trailing_zeros().min(31);
                    (v & m).checked_shr(m.trailing_zeros()).unwrap_or(0) * 255 / top.max(1)
                };
                0xff00_0000 | c(self.masks[0]) << 16 | c(self.masks[1]) << 8 | c(self.masks[2])
            }
        }
    }

    pub unsafe fn store(&self, p: u64, px: &[u32]) {
        for y in 0..self.h {
            let to = self.row(p, y) as *mut u8;
            let from = &px[(y * self.w) as usize..((y + 1) * self.w) as usize];
            for (x, &v) in from.iter().enumerate() {
                let nearest = || {
                    let d = |c: u32| {
                        let e = |s: u32| ((c >> s & 0xff) as i32 - (v >> s & 0xff) as i32).pow(2);
                        e(0) + e(8) + e(16)
                    };
                    let i = (0..self.colours.len()).min_by_key(|&i| d(self.colours[i]));
                    i.unwrap_or(0) as u8
                };
                match self.bits {
                    32 if self.masks[0] == 0xff_0000 => {
                        (to.add(4 * x) as *mut u32).write_unaligned(v)
                    }
                    24 => {
                        let b = v.to_le_bytes();
                        std::ptr::copy_nonoverlapping(b.as_ptr(), to.add(3 * x), 3);
                    }
                    8 => *to.add(x) = nearest(),
                    4 | 1 => {
                        let per = 8 / self.bits as usize;
                        let shift = (per - 1 - x % per) * self.bits as usize;
                        let m = ((1u32 << self.bits) - 1) as u8;
                        let b = to.add(x / per);
                        *b = *b & !(m << shift) | nearest() << shift;
                    }
                    b => {
                        let c = |m: u32, s: u32| {
                            let k = m.count_ones();
                            (v >> s & 0xff) >> (8 - k.min(8)) << m.trailing_zeros().min(31)
                        };
                        let v = c(self.masks[0], 16) | c(self.masks[1], 8) | c(self.masks[2], 0);
                        if b == 32 {
                            (to.add(4 * x) as *mut u32).write_unaligned(v);
                        } else {
                            (to.add(2 * x) as *mut u16).write_unaligned(v as u16);
                        }
                    }
                }
            }
        }
    }

    unsafe fn unpack(&self, p: u64, out: &mut [u32]) {
        let mut p = p as *const u8;
        let mut next = || {
            p = p.add(1);
            *p.sub(1)
        };
        let (mut x, mut y) = (0, self.h - 1);
        let mut put = |x: i32, y: i32, i: u8| {
            if (0..self.w).contains(&x) && (0..self.h).contains(&y) {
                let c = self.colours.get(i as usize).copied().unwrap_or(0);
                out[(y * self.w + x) as usize] = 0xff00_0000 | c;
            }
        };
        let half = |v: u8, i: i32| if i % 2 == 0 { v >> 4 } else { v & 15 };
        while y >= 0 {
            let (n, v) = (next(), next());
            match (n, v) {
                (0, 0) => (x, y) = (0, y - 1),
                (0, 1) => return,
                (0, 2) => (x, y) = (x + next() as i32, y - next() as i32),
                (0, n) => {
                    let n = n as i32;
                    let mut used = 0;
                    let mut b = 0;
                    for i in 0..n {
                        if self.runs == 1 || i % 2 == 0 {
                            b = next();
                            used += 1;
                        }
                        put(x, y, if self.runs == 1 { b } else { half(b, i) });
                        x += 1;
                    }
                    if used % 2 == 1 {
                        next();
                    }
                }
                (n, v) => {
                    for i in 0..n as i32 {
                        put(x, y, if self.runs == 1 { v } else { half(v, i) });
                        x += 1;
                    }
                }
            }
        }
    }
}

fn masks(bits: u32) -> [u32; 3] {
    if bits == 16 {
        [0x7c00, 0x3e0, 0x1f]
    } else {
        [0xff_0000, 0xff00, 0xff]
    }
}

#[derive(Clone)]
pub struct FontSpec {
    /// The letters' size, and what LOGFONT said the height is.
    pub px: u16,
    pub height: i32,
    pub weight: i32,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub mono: bool,
    pub face: String,
}

#[derive(Clone)]
pub enum Object {
    Pen {
        style: u32,
        width: i32,
        colour: u32,
    },
    /// No colour: a hollow one. Or a pattern: size and pixels.
    Brush(Option<u32>, Option<(i32, i32, Vec<u32>)>),
    Font(FontSpec),
    Bitmap(Bitmap),
    Region(Region),
    Palette,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Target {
    /// The backing pixels of a top-level window.
    Window(u64),
    /// The bitmap that is selected.
    Memory,
}

#[derive(Clone)]
pub struct Dc {
    pub target: Target,
    pub window: u64,
    /// From GetDC (of the client area) or GetWindowDC: it follows its
    /// window's size and place.
    pub follows: Option<bool>,
    /// The class's own (CS_OWNDC): never given back.
    pub own: bool,
    /// Where on the target (0, 0) is.
    pub at: (i32, i32),
    /// What of the target may be drawn on, in its coordinates.
    pub visible: Region,
    pub clip: Option<Region>,
    pub pen: u64,
    pub brush: u64,
    pub font: u64,
    pub bitmap: u64,
    pub ink: u32,
    pub paper: u32,
    pub opaque: bool,
    pub align: u32,
    pub pos: (i32, i32),
    pub rop: i32,
    pub mode: i32,
    pub worg: (i32, i32),
    pub wext: (i32, i32),
    pub vorg: (i32, i32),
    pub vext: (i32, i32),
    pub brush_colour: u32,
    pub pen_colour: u32,
    pub winding: bool,
    pub stretch: i32,
    pub saved: Vec<Dc>,
}

impl Dc {
    pub fn new(target: Target, window: u64, at: (i32, i32), visible: Region) -> Dc {
        Dc {
            target,
            window,
            follows: None,
            own: false,
            at,
            visible,
            clip: None,
            pen: stock(7),
            brush: stock(0),
            font: stock(13),
            bitmap: 0,
            ink: 0,
            paper: 0xff_ffff,
            opaque: true,
            align: 0,
            pos: (0, 0),
            rop: 13,
            mode: 1,
            worg: (0, 0),
            wext: (1, 1),
            vorg: (0, 0),
            vext: (1, 1),
            brush_colour: 0xff_ffff,
            pen_colour: 0,
            winding: false,
            stretch: 1,
            saved: Vec::new(),
        }
    }

    fn sx(&self, v: i32) -> i32 {
        if self.wext.0 == self.vext.0 {
            return v;
        }
        scale(v, self.vext.0, self.wext.0)
    }
    fn sy(&self, v: i32) -> i32 {
        if self.wext.1 == self.vext.1 {
            return v;
        }
        scale(v, self.vext.1, self.wext.1)
    }
    /// A place in the program's coordinates on the target.
    pub fn point(&self, x: i32, y: i32) -> (i32, i32) {
        (
            self.sx(x.wrapping_sub(self.worg.0)) + self.vorg.0 + self.at.0,
            self.sy(y.wrapping_sub(self.worg.1)) + self.vorg.1 + self.at.1,
        )
    }
    fn back(&self, x: i32, y: i32) -> (i32, i32) {
        let f = |v: i32, w: i32, e: i32| if w == e { v } else { scale(v, w, e) };
        (
            f(x - self.at.0 - self.vorg.0, self.wext.0, self.vext.0) + self.worg.0,
            f(y - self.at.1 - self.vorg.1, self.wext.1, self.vext.1) + self.worg.1,
        )
    }
    pub fn rect(&self, l: i32, t: i32, r: i32, b: i32) -> Rect {
        let ((x0, y0), (x1, y1)) = (self.point(l, t), self.point(r, b));
        Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }
    pub fn area(&self) -> Region {
        match &self.clip {
            Some(c) => within(&self.visible, c),
            None => self.visible.clone(),
        }
    }
}

fn scale(v: i32, a: i32, b: i32) -> i32 {
    if b == 0 {
        return v;
    }
    let n = v as i64 * a as i64 * b.signum() as i64;
    let b = b.unsigned_abs() as i64;
    ((n + n.signum() * b / 2) / b) as i32
}

/// The handle of a stock object.
pub fn stock(i: u32) -> u64 {
    0x90_0000 + i as u64
}

fn stock_object(h: u64) -> Option<Object> {
    let brush = |c| Object::Brush(Some(c), None);
    let pen = |c| Object::Pen {
        style: 0,
        width: 1,
        colour: c,
    };
    let font = |h, mono| {
        Object::Font(spec(
            h,
            400,
            mono,
            if mono { "Courier New" } else { "MS Shell Dlg" },
        ))
    };
    Some(match h.checked_sub(0x90_0000)? {
        0 => brush(0xff_ffff),
        1 => brush(0xc0_c0_c0),
        2 => brush(0x80_80_80),
        3 => brush(0x40_40_40),
        4 => brush(0),
        5 => Object::Brush(None, None),
        6 => pen(0xff_ffff),
        7 => pen(0),
        8 => Object::Pen {
            style: 5,
            width: 0,
            colour: 0,
        },
        10 | 11 | 16 => font(-13, true),
        12 | 13 | 14 | 17 => font(-12, false),
        15 => Object::Palette,
        18 => brush(0xff_ffff),
        19 => pen(0),
        // The system colours' brushes.
        n @ 0x100..=0x11f => brush(sys_colour(n as u32 - 0x100)),
        _ => return None,
    })
}

/// GetSysColor's colours, as pixels: a light Windows with the desktop's
/// accent. (Programs mix them with black and white of their own.)
pub fn sys_colour(i: u32) -> u32 {
    let accent = || {
        static ACCENT: OnceLock<u32> = OnceLock::new();
        *ACCENT.get_or_init(|| crate::theme::saved().accent & 0xff_ffff)
    };
    match i {
        0 | 11 => 0xc8_c8_c8,
        1 | 12 => 0xab_ab_ab,
        2 | 10 | 13 | 26 | 27 => accent(),
        3 | 28 => 0xbf_cd_db,
        4 | 15 | 30 => 0xf0_f0_f0,
        5 => 0xff_ff_ff,
        6 => 0x65_65_65,
        7 | 8 | 9 | 18 | 19 | 23 => 0,
        14 => 0xff_ff_ff,
        16 => 0xa0_a0_a0,
        17 => 0x6d_6d_6d,
        20 => 0xff_ff_ff,
        21 => 0x69_69_69,
        22 => 0xe3_e3_e3,
        24 => 0xff_ff_e1,
        29 => accent(),
        _ => 0xf0_f0_f0,
    }
}

pub fn spec(height: i32, weight: i32, mono: bool, face: &str) -> FontSpec {
    // A height of letters if negative, of whole lines if positive.
    let px = match height {
        0 => 12,
        h if h < 0 => -h,
        h => (h * 100 + 58) / 117,
    };
    FontSpec {
        px: px.clamp(4, 400) as u16,
        height,
        weight,
        italic: false,
        underline: false,
        strike: false,
        mono,
        face: face.into(),
    }
}

fn is_mono(face: &str, pitch: u8) -> bool {
    let f = face.to_lowercase();
    [
        "courier",
        "consol",
        "mono",
        "fixed",
        "terminal",
        "cascadia code",
    ]
    .iter()
    .any(|m| f.contains(m))
        || pitch & 3 == 1
}

/// The letters: plain, bold, and of one width.
pub struct Faces([Option<Font>; 4]);

impl Faces {
    pub const fn new() -> Faces {
        Faces([None, None, None, None])
    }
    pub fn get(&mut self, s: &FontSpec) -> &mut Font {
        let bold = s.weight >= 600;
        let i = s.mono as usize * 2 + bold as usize;
        self.0[i].get_or_insert_with(|| {
            let name = [
                "DejaVuSans",
                "DejaVuSans-Bold",
                "DejaVuSansMono",
                "DejaVuSansMono-Bold",
            ][i];
            let load = |n: &str| {
                [
                    "/usr/share/fonts/truetype/dejavu",
                    "/usr/share/fonts/TTF",
                    "/usr/share/fonts/dejavu",
                ]
                .iter()
                .find_map(|d| Font::load(&format!("{d}/{n}.ttf")))
            };
            load(name)
                .or_else(|| load(&name.replace("-Bold", "")))
                .unwrap_or_else(|| Font::pixel(bold))
        })
    }
}

/// A line's height above and below where the letters stand.
pub fn heights(s: &FontSpec) -> (i32, i32) {
    let p = s.px as i32;
    ((p * 93 + 50) / 100, (p * 24 + 50) / 100)
}

/// Rows of pixels on a target, with a raster operation.
pub struct Rows<'a> {
    pub w: i32,
    pub px: &'a mut [u32],
    pub clip: Rect,
    pub rop: i32,
}

impl Rows<'_> {
    pub fn span(&mut self, x0: i32, x1: i32, y: i32, c: u32) {
        let k = self.clip;
        if y < k.y || y >= k.y + k.h {
            return;
        }
        let (x0, x1) = (x0.max(k.x), x1.min(k.x + k.w));
        if x0 >= x1 {
            return;
        }
        let row = (y * self.w) as usize;
        let line = &mut self.px[row + x0 as usize..row + x1 as usize];
        if self.rop == 13 {
            line.fill(0xff00_0000 | c);
            return;
        }
        for d in line {
            *d = 0xff00_0000 | mix(self.rop, *d, c);
        }
    }

    pub fn fill(&mut self, r: Rect, c: u32) {
        for y in r.y.max(self.clip.y)..(r.y + r.h).min(self.clip.y + self.clip.h) {
            self.span(r.x, r.x + r.w, y, c);
        }
    }

    pub fn brush(&mut self, r: Rect, b: &Paint) {
        match b {
            Paint::None => {}
            Paint::Solid(c) => self.fill(r, *c),
            Paint::Pattern(..) => {
                let Some(r) = r.intersect(&self.clip) else {
                    return;
                };
                for y in r.y..r.y + r.h {
                    for x in r.x..r.x + r.w {
                        self.span(x, x + 1, y, b.at(x, y));
                    }
                }
            }
        }
    }

    /// Every pixel of a line but its last, as GDI draws them.
    pub fn line(&mut self, a: (i32, i32), b: (i32, i32), p: &PenOf) {
        if p.style == 5 {
            return;
        }
        if p.width > 1 {
            return self.thick(a, b, p);
        }
        let (dx, dy) = ((b.0 - a.0).abs(), (b.1 - a.1).abs());
        let n = dx.max(dy);
        if a.1 == b.1 && p.style == 0 {
            let (x0, x1) = if b.0 >= a.0 {
                (a.0, b.0)
            } else {
                (b.0 + 1, a.0 + 1)
            };
            return self.span(x0, x1, a.1, p.colour);
        }
        let (sx, sy) = ((b.0 - a.0).signum(), (b.1 - a.1).signum());
        let (mut x, mut y, mut e) = (a.0, a.1, dx - dy);
        for i in 0..n {
            if p.on(i) {
                self.span(x, x + 1, y, p.colour);
            }
            let e2 = 2 * e;
            if e2 > -dy {
                e -= dy;
                x += sx;
            }
            if e2 < dx {
                e += dx;
                y += sy;
            }
        }
    }

    fn thick(&mut self, a: (i32, i32), b: (i32, i32), p: &PenOf) {
        let w = p.width as f32 / 2.0;
        let (ax, ay, bx, by) = (a.0 as f32, a.1 as f32, b.0 as f32, b.1 as f32);
        let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
        if len > 0.0 {
            let (nx, ny) = ((ay - by) / len * w, (bx - ax) / len * w);
            let q = [
                (ax + nx, ay + ny),
                (bx + nx, by + ny),
                (bx - nx, by - ny),
                (ax - nx, ay - ny),
            ];
            self.polygon(&q, &Paint::Solid(p.colour), true);
        }
        for (x, y) in [a, b] {
            let r = Rect::new(x - p.width / 2, y - p.width / 2, p.width, p.width);
            self.ellipse(r, &Paint::Solid(p.colour));
        }
    }

    pub fn polygon(&mut self, pts: &[(f32, f32)], b: &Paint, winding: bool) {
        if matches!(b, Paint::None) || pts.len() < 3 {
            return;
        }
        let k = self.clip;
        let low = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor() as i32;
        let high = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as i32;
        let mut cuts: Vec<(f32, i32)> = Vec::new();
        for y in low.max(k.y)..high.min(k.y + k.h) {
            let at = y as f32 + 0.5;
            cuts.clear();
            for i in 0..pts.len() {
                let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
                if (p.1 <= at) != (q.1 <= at) {
                    let x = p.0 + (at - p.1) / (q.1 - p.1) * (q.0 - p.0);
                    cuts.push((x, if p.1 < q.1 { 1 } else { -1 }));
                }
            }
            cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut n = 0;
            for w in cuts.windows(2) {
                n += if winding { w[0].1 } else { 1 };
                if if winding { n != 0 } else { n % 2 != 0 } {
                    let (x0, x1) = ((w[0].0 + 0.5).floor() as i32, (w[1].0 + 0.5).floor() as i32);
                    self.brush(Rect::new(x0, y, x1 - x0, 1), b);
                }
            }
        }
    }

    pub fn ellipse(&mut self, r: Rect, b: &Paint) {
        for y in r.y.max(self.clip.y)..(r.y + r.h).min(self.clip.y + self.clip.h) {
            if let Some((x0, x1)) = chord(&r, y) {
                self.brush(Rect::new(x0, y, x1 - x0, 1), b);
            }
        }
    }

    /// The edge of an ellipse, `w` wide.
    pub fn ring(&mut self, r: Rect, p: &PenOf) {
        if p.style == 5 {
            return;
        }
        let w = p.width.max(1);
        let inner = r.grow(-w);
        for y in r.y..r.y + r.h {
            let Some((x0, x1)) = chord(&r, y) else {
                continue;
            };
            match (inner.w > 0 && inner.h > 0)
                .then(|| chord(&inner, y))
                .flatten()
            {
                Some((a, b)) if a > x0 && b < x1 => {
                    self.span(x0, a, y, p.colour);
                    self.span(b, x1, y, p.colour);
                }
                Some((a, b)) => {
                    self.span(x0, a.max(x0 + 1), y, p.colour);
                    self.span(b.min(x1 - 1), x1, y, p.colour);
                }
                None => self.span(x0, x1, y, p.colour),
            }
        }
    }
}

/// An ellipse's row `y`.
fn chord(r: &Rect, y: i32) -> Option<(i32, i32)> {
    let (rx, ry) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    let dy = (y as f32 + 0.5 - r.y as f32 - ry) / ry;
    let k = 1.0 - dy * dy;
    (k > 0.0).then(|| {
        let half = rx * k.sqrt();
        let c = r.x as f32 + rx;
        ((c - half).round() as i32, (c + half).round() as i32)
    })
}

/// The binary raster operations, by Windows' numbers.
fn mix(rop: i32, d: u32, p: u32) -> u32 {
    0xff_ffff
        & match rop {
            1 => 0,
            2 => !(d | p),
            3 => d & !p,
            4 => !p,
            5 => p & !d,
            6 => !d,
            7 => d ^ p,
            8 => !(d & p),
            9 => d & p,
            10 => !(d ^ p),
            11 => d,
            12 => d | !p,
            14 => p | !d,
            15 => d | p,
            16 => 0xff_ffff,
            _ => p,
        }
}

pub struct PenOf {
    pub style: u32,
    pub width: i32,
    pub colour: u32,
}

impl PenOf {
    pub fn solid(colour: u32) -> PenOf {
        PenOf {
            style: 0,
            width: 1,
            colour,
        }
    }
    fn on(&self, i: i32) -> bool {
        match self.style {
            1 => i % 24 < 18,
            2 => i % 6 < 3,
            3 => matches!(i % 24, 0..9 | 15..18),
            4 => matches!(i % 24, 0..9 | 12..15 | 18..21),
            _ => true,
        }
    }
}

pub enum Paint {
    None,
    Solid(u32),
    Pattern(i32, i32, Vec<u32>),
}

impl Paint {
    fn at(&self, x: i32, y: i32) -> u32 {
        match self {
            Paint::Solid(c) => *c,
            Paint::Pattern(w, h, p) => p[(y.rem_euclid(*h) * w + x.rem_euclid(*w)) as usize],
            Paint::None => 0,
        }
    }
}

impl Gui {
    pub fn object(&self, h: u64) -> Option<Object> {
        self.objects.get(&h).cloned().or_else(|| stock_object(h))
    }
    pub fn add(&mut self, o: Object) -> u64 {
        self.next_object += 4;
        let h = 0x0100_0000 + self.next_object;
        self.objects.insert(h, o);
        h
    }
    pub fn font_of(&self, h: u64) -> FontSpec {
        match self.object(h) {
            Some(Object::Font(f)) => f,
            _ => spec(-12, 400, false, "MS Shell Dlg"),
        }
    }
    fn pen_of(&self, dc: &Dc) -> PenOf {
        match self.object(dc.pen) {
            Some(Object::Pen {
                style,
                width,
                colour,
            }) => PenOf {
                style: style & 15,
                width: dc.sx(width).abs().max(1),
                colour: if dc.pen == stock(19) {
                    dc.pen_colour
                } else {
                    colour
                },
            },
            _ => PenOf::solid(0),
        }
    }
    pub fn paint_of(&self, dc: &Dc, brush: u64) -> Paint {
        if brush == stock(18) {
            return Paint::Solid(dc.brush_colour);
        }
        // A colour's number and one, in place of a brush.
        if (1..32).contains(&brush) {
            return Paint::Solid(sys_colour(brush as u32 - 1));
        }
        match self.object(brush) {
            Some(Object::Brush(_, Some((w, h, p)))) => Paint::Pattern(w, h, p),
            Some(Object::Brush(Some(c), _)) => Paint::Solid(c),
            _ => Paint::None,
        }
    }

    /// Lets `f` draw on what `dc` is of, once for each piece of it that
    /// may be drawn on.
    pub fn draw(&mut self, h: u64, mut f: impl FnMut(&mut Rows, &Dc, &mut Faces)) -> Bool {
        let Some(dc) = self.dcs.get(&h).cloned() else {
            return 0;
        };
        let area = dc.area();
        let (w, hh, mut px) = match dc.target {
            Target::Window(t) => match self.tops.get_mut(&t) {
                Some(t) => {
                    t.dirty = true;
                    (t.w, t.h, std::mem::take(&mut t.px))
                }
                None => return 0,
            },
            Target::Memory => match self.objects.get_mut(&dc.bitmap) {
                Some(Object::Bitmap(b)) => {
                    let px = match &b.dib {
                        Some((p, d)) => unsafe { d.load(*p) },
                        None => std::mem::take(&mut b.px),
                    };
                    (b.w, b.h, px)
                }
                _ => return 0,
            },
        };
        let mut faces = std::mem::replace(&mut self.faces, Faces::new());
        for r in area {
            if let Some(clip) = r.intersect(&Rect::new(0, 0, w, hh)) {
                let mut rows = Rows {
                    w,
                    px: &mut px,
                    clip,
                    rop: dc.rop,
                };
                f(&mut rows, &dc, &mut faces);
            }
        }
        self.faces = faces;
        match dc.target {
            Target::Window(t) => {
                if let Some(t) = self.tops.get_mut(&t) {
                    t.px = px;
                }
            }
            Target::Memory => {
                if let Some(Object::Bitmap(b)) = self.objects.get_mut(&dc.bitmap) {
                    match &b.dib {
                        Some((p, d)) => unsafe { d.store(*p, &px) },
                        None => {
                            if b.mono {
                                for p in &mut px {
                                    let light = (*p & 0xff) + (*p >> 8 & 0xff) + (*p >> 16 & 0xff);
                                    *p = if light > 382 {
                                        0xffff_ffff
                                    } else {
                                        0xff00_0000
                                    };
                                }
                            }
                            b.px = px;
                        }
                    }
                }
            }
        }
        1
    }

    /// A copy of what is at `r` of a DC, in its target's coordinates; and
    /// whether it has two colours only.
    fn pixels(&self, h: u64, r: Rect) -> Option<(Vec<u32>, bool)> {
        let dc = self.dcs.get(&h)?;
        let loaded;
        let (w, hh, px, mono) = match dc.target {
            Target::Window(t) => {
                let t = self.tops.get(&t)?;
                (t.w, t.h, &t.px, false)
            }
            Target::Memory => match self.objects.get(&dc.bitmap)? {
                Object::Bitmap(b) => match &b.dib {
                    Some((p, d)) => {
                        loaded = unsafe { d.load(*p) };
                        (b.w, b.h, &loaded, false)
                    }
                    None => (b.w, b.h, &b.px, b.mono),
                },
                _ => return None,
            },
        };
        let mut out = vec![0; (r.w.max(0) * r.h.max(0)) as usize];
        if let Some(i) = r.intersect(&Rect::new(0, 0, w, hh)) {
            for y in i.y..i.y + i.h {
                let from = (y * w + i.x) as usize;
                let to = ((y - r.y) * r.w + i.x - r.x) as usize;
                out[to..to + i.w as usize].copy_from_slice(&px[from..from + i.w as usize]);
            }
        }
        Some((out, mono))
    }

    pub fn text_width(&mut self, f: &FontSpec, s: &str) -> i32 {
        self.faces.get(f).width(s, f.px)
    }

    /// Draws a line of text with its top left corner at (`x`, `y`) of the
    /// target.
    pub fn text(
        &mut self,
        h: u64,
        f: &FontSpec,
        x: i32,
        y: i32,
        s: &str,
        ink: u32,
        cut: Option<Rect>,
    ) {
        let (up, down) = heights(f);
        self.draw(h, |r, _, faces| {
            let clip = match cut {
                Some(c) => match c.intersect(&r.clip) {
                    Some(c) => c,
                    None => return,
                },
                None => r.clip,
            };
            let font = faces.get(f);
            let high = r.px.len() as i32 / r.w.max(1);
            let w = {
                let mut c = Canvas::new(r.w, high, r.px);
                c.clip = clip;
                c.text(font, f.px, x, y + up, s, 0xff00_0000 | ink);
                if f.underline || f.strike {
                    font.width(s, f.px)
                } else {
                    0
                }
            };
            let mut line = Rows {
                w: r.w,
                px: r.px,
                clip,
                rop: 13,
            };
            if f.underline {
                line.fill(Rect::new(x, y + up + (down / 3).max(1), w, 1), ink);
            }
            if f.strike {
                line.fill(Rect::new(x, y + up * 2 / 3, w, 1), ink);
            }
        });
    }

    /// Copies pixels to a DC, stretched, with a ternary raster operation.
    fn blit(
        &mut self,
        h: u64,
        to: Rect,
        flip: (bool, bool),
        src: Option<(&[u32], i32, i32)>,
        rop: u32,
        mono: bool,
    ) -> Bool {
        let Some(dc) = self.dcs.get(&h).cloned() else {
            return 0;
        };
        let paint = self.paint_of(&dc, dc.brush);
        let code = (rop >> 16) as u8;
        self.draw(h, |r, dc, _| {
            let Some(v) = to.intersect(&r.clip) else {
                return;
            };
            for y in v.y..v.y + v.h {
                let row = (y * r.w) as usize;
                let ty = if flip.1 {
                    to.y + to.h - 1 - y
                } else {
                    y - to.y
                };
                for x in v.x..v.x + v.w {
                    let d = &mut r.px[row + x as usize];
                    let s = match src {
                        Some((px, sw, sh)) => {
                            let tx = if flip.0 {
                                to.x + to.w - 1 - x
                            } else {
                                x - to.x
                            };
                            let sx = if sw == to.w {
                                tx
                            } else {
                                (tx as i64 * sw as i64 / to.w as i64) as i32
                            };
                            let sy = if sh == to.h {
                                ty
                            } else {
                                (ty as i64 * sh as i64 / to.h as i64) as i32
                            };
                            let c = px[(sy * sw + sx) as usize];
                            if mono {
                                if c & 1 != 0 { dc.paper } else { dc.ink }
                            } else {
                                c
                            }
                        }
                        None => 0,
                    };
                    *d = if code == 0xcc {
                        s | 0xff00_0000
                    } else {
                        ternary(code, paint.at(x, y), s, *d) | 0xff00_0000
                    };
                }
            }
        })
    }

    /// Draws premultiplied pixels over what is there.
    pub fn lay(&mut self, h: u64, to: Rect, px: &[u32], w: i32, hh: i32) {
        self.draw(h, |r, _, _| {
            let Some(v) = to.intersect(&r.clip) else {
                return;
            };
            for y in v.y..v.y + v.h {
                for x in v.x..v.x + v.w {
                    let (sx, sy) = ((x - to.x) * w / to.w, (y - to.y) * hh / to.h);
                    let d = &mut r.px[(y * r.w + x) as usize];
                    *d = over(*d, px[(sy * w + sx) as usize]);
                }
            }
        });
    }
}

/// Any of the 256 ternary operations, bit by bit.
fn ternary(code: u8, p: u32, s: u32, d: u32) -> u32 {
    match code {
        0xf0 => return p,
        0x88 => return s & d,
        0xee => return s | d,
        0x66 => return s ^ d,
        0x5a => return p ^ d,
        0x55 => return !d,
        0x00 => return 0,
        0xff => return u32::MAX,
        _ => {}
    }
    (0..8)
        .filter(|i| code >> i & 1 != 0)
        .map(|i| {
            let b = |v: u32, k: u32| if i >> k & 1 != 0 { v } else { !v };
            b(p, 2) & b(s, 1) & b(d, 0)
        })
        .fold(0, |a, b| a | b)
}

/// A curve as short lines: part of an ellipse from one angle on.
fn arc(r: &Rect, from: f32, by: f32) -> Vec<(f32, f32)> {
    let n = ((r.w.max(r.h) as f32).sqrt() * by.abs())
        .ceil()
        .clamp(8.0, 720.0) as i32;
    let (rx, ry) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    (0..=n)
        .map(|i| {
            let a = from + by * i as f32 / n as f32;
            (
                r.x as f32 + rx + rx * a.cos(),
                r.y as f32 + ry - ry * a.sin(),
            )
        })
        .collect()
}

/// The points of an arc between the rays through two points, the way the
/// clock does not go.
fn between(r: &Rect, a: (i32, i32), b: (i32, i32)) -> Vec<(f32, f32)> {
    let c = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
    let angle = |p: (i32, i32)| {
        let (x, y) = (
            (p.0 as f32 - c.0) / r.w as f32,
            (c.1 - p.1 as f32) / r.h as f32,
        );
        y.atan2(x)
    };
    let (from, to) = (angle(a), angle(b));
    let mut by = to - from;
    if by <= 0.0 {
        by += std::f32::consts::TAU;
    }
    arc(r, from, by)
}

fn whole(p: &[(f32, f32)]) -> Vec<(i32, i32)> {
    p.iter()
        .map(|p| (p.0.round() as i32, p.1.round() as i32))
        .collect()
}

fn exact(p: &[(i32, i32)]) -> Vec<(f32, f32)> {
    p.iter().map(|p| (p.0 as f32, p.1 as f32)).collect()
}

unsafe fn points(p: *const [i32; 2], n: i32) -> Vec<(i32, i32)> {
    (0..n.max(0) as usize)
        .map(|i| ((*p.add(i))[0], (*p.add(i))[1]))
        .collect()
}

/// A closed shape: filled with the brush, its edge drawn with the pen.
fn shape(g: &mut Gui, h: u64, pts: Vec<(i32, i32)>, edge: bool) -> Bool {
    let Some(dc) = g.dcs.get(&h) else { return 0 };
    let (pen, paint) = (g.pen_of(dc), g.paint_of(dc, dc.brush));
    g.draw(h, |r, dc, _| {
        r.polygon(&exact(&pts), &paint, dc.winding);
        for i in 0..if edge { pts.len() } else { 0 } {
            r.line(pts[i], pts[(i + 1) % pts.len()], &pen);
        }
    })
}

fn stroke(g: &mut Gui, h: u64, pts: &[(i32, i32)]) -> Bool {
    let Some(dc) = g.dcs.get(&h) else { return 0 };
    let pen = g.pen_of(dc);
    g.draw(h, |r, _, _| {
        for w in pts.windows(2) {
            r.line(w[0], w[1], &pen);
        }
    })
}

fn bezier(p: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut out = vec![p[0]];
    for k in p[1..].chunks_exact(3) {
        let a = out[out.len() - 1];
        for i in 1..=24 {
            let t = i as f32 / 24.0;
            let u = 1.0 - t;
            let f = |a: i32, b: i32, c: i32, d: i32| {
                (u * u * u * a as f32
                    + 3.0 * u * u * t * b as f32
                    + 3.0 * u * t * t * c as f32
                    + t * t * t * d as f32)
                    .round() as i32
            };
            out.push((
                f(a.0, k[0].0, k[1].0, k[2].0),
                f(a.1, k[0].1, k[1].1, k[2].1),
            ));
        }
    }
    out
}

/// TextOut's work, with the DC's alignment, background and position.
fn text_out(h: u64, x: i32, y: i32, s: &str, cut: Option<Rect>, dx: Option<&[i32]>) -> Bool {
    gui(|g| {
        let Some(dc) = g.dcs.get(&h).cloned() else {
            return 0;
        };
        let mut f = g.font_of(dc.font);
        f.px = (dc.sy(f.px as i32).unsigned_abs() as u16).max(1);
        let w = match dx {
            Some(d) => d.iter().sum(),
            None => g.text_width(&f, s),
        };
        let (up, down) = heights(&f);
        let (x, y) = if dc.align & 1 != 0 { dc.pos } else { (x, y) };
        let (mut px, mut py) = dc.point(x, y);
        match dc.align & 6 {
            6 => px -= w / 2,
            2 => px -= w,
            _ => {}
        }
        match dc.align & 24 {
            24 => py -= up,
            8 => py -= up + down,
            _ => {}
        }
        if dc.opaque {
            let back = dc.paper;
            g.draw(h, |r, _, _| {
                r.rop = 13;
                let mut b = Rect::new(px, py, w, up + down);
                if let Some(c) = cut {
                    match b.intersect(&c) {
                        Some(c) => b = c,
                        None => return,
                    }
                }
                r.fill(b, back);
            });
        }
        match dx {
            None => g.text(h, &f, px, py, s, dc.ink, cut),
            Some(d) => {
                // Each letter where the program says.
                let mut at = px;
                for (c, d) in s.chars().zip(d) {
                    g.text(h, &f, at, py, c.encode_utf8(&mut [0; 4]), dc.ink, cut);
                    at += d;
                }
            }
        }
        if dc.align & 1 != 0
            && let Some(dc) = g.dcs.get_mut(&h)
        {
            dc.pos.0 += w;
        }
        1
    })
}

/// DrawText's lines: what fits is broken at spaces if asked.
fn lines(g: &mut Gui, f: &FontSpec, s: &str, width: i32, flags: u32) -> Vec<String> {
    if flags & 0x20 != 0 {
        return vec![s.replace(['\r', '\n'], " ")];
    }
    let mut out = Vec::new();
    for l in s.split('\n') {
        let l = l.trim_end_matches('\r');
        if flags & 0x10 == 0 {
            out.push(l.into());
            continue;
        }
        let mut line = String::new();
        for w in l.split_inclusive(' ') {
            let longer = format!("{line}{w}");
            if !line.is_empty() && g.text_width(f, longer.trim_end()) > width {
                out.push(line.trim_end().into());
                line = w.into();
            } else {
                line = longer;
            }
        }
        out.push(line);
    }
    out
}

/// DrawText. `r` is left, top, right, bottom; the height of the text.
pub fn draw_text(h: u64, s: &str, r: &mut [i32; 4], flags: u32) -> i32 {
    gui(|g| {
        let Some(dc) = g.dcs.get(&h).cloned() else {
            return 0;
        };
        let f = g.font_of(dc.font);
        let (up, down) = heights(&f);
        let high = up + down;
        // `&` underlines the letter after it, and is not shown.
        let (s, mark) = if flags & 0x800 == 0 {
            unmark(s)
        } else {
            (s.into(), None)
        };
        let s = if flags & 0x40 != 0 {
            s.replace('\t', "        ")
        } else {
            s
        };
        let mut all = lines(g, &f, &s, r[2] - r[0], flags);
        if flags & 0x4_8000 != 0 {
            for l in &mut all {
                if g.text_width(&f, l) > r[2] - r[0] {
                    while !l.is_empty() && g.text_width(&f, &format!("{l}...")) > r[2] - r[0] {
                        l.pop();
                    }
                    l.push_str("...");
                }
            }
        }
        let total = high * all.len() as i32;
        if flags & 0x400 != 0 {
            let w = all.iter().map(|l| g.text_width(&f, l)).max().unwrap_or(0);
            (r[2], r[3]) = (r[0] + w, r[1] + total);
            return total;
        }
        let mut y = match flags {
            f if f & 0x20 != 0 && f & 4 != 0 => r[1] + (r[3] - r[1] - high) / 2,
            f if f & 0x20 != 0 && f & 8 != 0 => r[3] - high,
            _ => r[1],
        };
        let cut = (flags & 0x100 == 0).then(|| dc.rect(r[0], r[1], r[2], r[3]));
        for (i, l) in all.iter().enumerate() {
            let w = g.text_width(&f, l);
            let x = match flags & 3 {
                1 => r[0] + (r[2] - r[0] - w) / 2,
                2 => r[2] - w,
                _ => r[0],
            };
            let (px, py) = dc.point(x, y);
            if dc.opaque {
                let back = dc.paper;
                g.draw(h, |r, _, _| {
                    let b = Rect::new(px, py, w, high);
                    if let Some(b) = cut.map_or(Some(b), |c| b.intersect(&c)) {
                        r.fill(b, back);
                    }
                });
            }
            g.text(h, &f, px, py, l, dc.ink, cut);
            if let Some(m) = mark.filter(|_| i == 0 && flags & 0x10_0000 == 0) {
                let before: String = l.chars().take(m).collect();
                let c: String = l.chars().skip(m).take(1).collect();
                let (a, w) = (g.text_width(&f, &before), g.text_width(&f, &c));
                g.draw(h, |r, _, _| {
                    r.fill(Rect::new(px + a, py + up + 1, w, 1), dc.ink)
                });
            }
            y += high;
        }
        total
    })
}

/// A label without its `&`, and which letter that was before.
pub fn unmark(s: &str) -> (String, Option<usize>) {
    let (mut out, mut mark) = (String::new(), None);
    let mut c = s.chars();
    while let Some(x) = c.next() {
        if x != '&' {
            out.push(x);
            continue;
        }
        match c.next() {
            Some('&') => out.push('&'),
            Some(x) => {
                mark = Some(out.chars().count());
                out.push(x);
            }
            None => {}
        }
    }
    (out, mark)
}

/// What TEXTMETRIC holds, before the letters' range.
fn metrics(g: &mut Gui, f: &FontSpec) -> [i32; 11] {
    let (up, down) = heights(f);
    let wide = g.text_width(f, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz");
    let most = g.text_width(f, "W");
    let avg = if f.mono { most } else { (wide + 26) / 52 };
    [
        up + down,
        up,
        down,
        up + down - f.px as i32,
        0,
        avg,
        most,
        f.weight,
        0,
        96,
        96,
    ]
}

unsafe fn give_metrics(h: u64, to: *mut u8, wide: bool) -> Bool {
    gui(|g| {
        let Some(dc) = g.dcs.get(&h) else { return 0 };
        let f = g.font_of(dc.font);
        let m = metrics(g, &f);
        *(to as *mut [i32; 11]) = m;
        let rest = [
            f.italic as u8,
            f.underline as u8,
            f.strike as u8,
            // TMPF_FIXED_PITCH means the opposite of its name.
            if f.mono { 0x36 } else { 0x27 },
            0,
        ];
        if wide {
            *(to.add(44) as *mut [u16; 4]) = [32, 0xfffd, 31, 32];
            std::ptr::copy_nonoverlapping(rest.as_ptr(), to.add(52), 5);
        } else {
            *(to.add(44) as *mut [u8; 4]) = [32, 255, 31, 32];
            std::ptr::copy_nonoverlapping(rest.as_ptr(), to.add(48), 5);
        }
        1
    })
}

/// A font from LOGFONT's numbers and name.
fn make_font(h: i32, weight: i32, style: [u8; 3], pitch: u8, face: &str) -> u64 {
    let mut f = spec(h, weight, is_mono(face, pitch), face);
    (f.italic, f.underline, f.strike) = (style[0] != 0, style[1] != 0, style[2] != 0);
    gui(|g| g.add(Object::Font(f)))
}

fn make_bitmap(w: i32, h: i32, mono: bool, px: Option<Vec<u32>>) -> u64 {
    let n = w.max(0) as usize * h.max(0) as usize;
    if n > 1 << 28 {
        return 0;
    }
    let px = px.unwrap_or_else(|| vec![0xff00_0000; n]);
    gui(|g| {
        g.add(Object::Bitmap(Bitmap {
            w,
            h,
            px,
            mono,
            dib: None,
        }))
    })
}

/// A bitmap in a resource or a file's memory (without its file header).
pub unsafe fn from_dib(p: *const u8) -> u64 {
    let (d, at) = Dib::parse(p, false);
    let px = d.load(p as u64 + at as u64);
    make_bitmap(d.w, d.h, false, Some(px))
}

fn copy(to: u64, r: [i32; 4], from: u64, s: [i32; 4], rop: u32) -> Bool {
    gui(|g| {
        let Some(dc) = g.dcs.get(&to) else { return 0 };
        let whole = dc.rect(r[0], r[1], r[0] + r[2], r[1] + r[3]);
        let uses = (rop >> 16 ^ rop >> 18) & 0x33 != 0;
        if !uses || from == 0 {
            return g.blit(to, whole, (false, false), None, rop, false);
        }
        let Some(sdc) = g.dcs.get(&from) else {
            return 0;
        };
        let sr = sdc.rect(s[0], s[1], s[0] + s[2], s[1] + s[3]);
        let paper = sdc.paper;
        let Some((mut px, mono)) = g.pixels(from, sr) else {
            return 0;
        };
        let dc = &g.dcs[&to];
        // Colours on a mask: what is the background's is white.
        let mask = matches!((dc.target, g.objects.get(&dc.bitmap)), (Target::Memory, Some(Object::Bitmap(b))) if b.mono);
        if mask && !mono {
            for p in &mut px {
                *p = if *p & 0xff_ffff == paper {
                    0xffff_ffff
                } else {
                    0xff00_0000
                };
            }
        }
        let flip = ((r[2] < 0) != (s[2] < 0), (r[3] < 0) != (s[3] < 0));
        g.blit(to, whole, flip, Some((&px, sr.w, sr.h)), rop, mono && !mask)
    })
}

unsafe fn dib_to(
    h: u64,
    r: [i32; 4],
    s: [i32; 4],
    bits: u64,
    info: *const u8,
    use_: u32,
    rop: u32,
) -> i32 {
    let (d, _) = Dib::parse(info, use_ == 1);
    let px = d.load(bits);
    // The source's corner counts from the bottom of one stored upwards.
    let sy = if d.up { d.h - s[1] - s[3] } else { s[1] };
    let mut cut = vec![0; (s[2].max(0) * s[3].max(0)) as usize];
    for y in 0..s[3] {
        for x in 0..s[2] {
            let (fx, fy) = (s[0] + x, sy + y);
            if (0..d.w).contains(&fx) && (0..d.h).contains(&fy) {
                cut[(y * s[2] + x) as usize] = px[(fy * d.w + fx) as usize];
            }
        }
    }
    gui(|g| {
        let Some(dc) = g.dcs.get(&h) else { return 0 };
        let to = dc.rect(r[0], r[1], r[0] + r[2], r[1] + r[3]);
        let flip = (r[2] < 0, r[3] < 0);
        g.blit(h, to, flip, Some((&cut, s[2], s[3])), rop, false);
        d.h
    })
}

/// Changes a DC and gives back what was there.
fn change<T: Default>(h: u64, f: impl FnOnce(&mut Dc) -> T) -> T {
    gui(|g| g.dcs.get_mut(&h).map(f).unwrap_or_default())
}

fn region(h: u64) -> Option<Region> {
    gui(|g| match g.objects.get(&h) {
        Some(Object::Region(r)) => Some(r.clone()),
        _ => None,
    })
}

fn kind_of(r: &Region) -> i32 {
    1 + (!r.is_empty()) as i32 + (r.len() > 1) as i32
}

unsafe fn log_font(p: *const u8, wide_: bool) -> u64 {
    let i = p as *const i32;
    let face = if wide_ {
        wide(p.add(28) as _)
    } else {
        narrow(p.add(28))
    };
    let style = [*p.add(20), *p.add(21), *p.add(22)];
    make_font(*i, *i.add(4), style, *p.add(27), &face)
}

unsafe fn describe(h: u64, n: i32, to: *mut u8, wide_: bool) -> i32 {
    let mut b = Room::<104>::new();
    let (len, p) = match gui(|g| g.object(h)) {
        Some(Object::Bitmap(m)) => {
            let bits = match &m.dib {
                Some((_, d)) => d.bits,
                None if m.mono => 1,
                None => 32,
            };
            let i = b.as_mut_ptr() as *mut i32;
            (*i.add(1), *i.add(2)) = (m.w, m.h);
            *i.add(3) = ((m.w * bits as i32 + 31) / 32) * 4;
            *(i.add(4) as *mut [u16; 2]) = [1, bits as u16];
            if let Some((p, d)) = &m.dib {
                *(b.as_mut_ptr().add(24) as *mut u64) = *p;
                if n >= 104 {
                    // DIBSECTION: the header, too.
                    let i = b.as_mut_ptr().add(32) as *mut i32;
                    (*i, *i.add(1), *i.add(2)) = (40, m.w, if d.up { m.h } else { -m.h });
                    *(i.add(3) as *mut [u16; 2]) = [1, bits as u16];
                    *i.add(5) = d.size() as i32;
                }
            }
            (if n >= 104 { 104 } else { 32 }, b.as_ptr())
        }
        Some(Object::Font(f)) => {
            let i = b.as_mut_ptr() as *mut i32;
            (*i, *i.add(4)) = (f.height, f.weight);
            (b[20], b[21], b[22]) = (f.italic as u8, f.underline as u8, f.strike as u8);
            b[27] = if f.mono { 0x31 } else { 0x22 };
            if wide_ {
                cut_wide(&f.face, b.as_mut_ptr().add(28) as _, 32);
            } else {
                let c = f.face.as_bytes();
                b[28..28 + c.len().min(31)].copy_from_slice(&c[..c.len().min(31)]);
            }
            (if wide_ { 92 } else { 60 }, b.as_ptr())
        }
        Some(Object::Pen {
            style,
            width,
            colour: c,
        }) => {
            *(b.as_mut_ptr() as *mut [u32; 4]) = [style, width as u32, 0, colour(c)];
            (16, b.as_ptr())
        }
        Some(Object::Brush(c, _)) => {
            *(b.as_mut_ptr() as *mut [u32; 2]) = [c.is_none() as u32, colour(c.unwrap_or(0))];
            (16, b.as_ptr())
        }
        _ => return 0,
    };
    if !to.is_null() {
        std::ptr::copy_nonoverlapping(p, to, (n.max(0) as usize).min(len));
    }
    len as i32
}

unsafe fn row_of(p: *const i32, n: usize) -> Option<Vec<i32>> {
    (!p.is_null()).then(|| std::slice::from_raw_parts(p, n).to_vec())
}

unsafe fn ext_text(
    h: u64,
    x: i32,
    y: i32,
    f: u32,
    r: *const [i32; 4],
    s: &str,
    dx: *const i32,
) -> Bool {
    let cut = (!r.is_null())
        .then(|| {
            gui(|g| {
                g.dcs
                    .get(&h)
                    .map(|d| d.rect((*r)[0], (*r)[1], (*r)[2], (*r)[3]))
            })
        })
        .flatten();
    if f & 2 != 0
        && let Some(c) = cut
    {
        gui(|g| {
            let paper = g.dcs[&h].paper;
            g.draw(h, |r, _, _| r.fill(c, paper))
        });
    }
    if s.is_empty() {
        return 1;
    }
    let dx = row_of(dx, s.encode_utf16().count());
    let was = change(h, |d| {
        let was = d.opaque;
        d.opaque &= f & 2 == 0;
        was
    });
    let ok = text_out(h, x, y, s, cut.filter(|_| f & 4 != 0), dx.as_deref());
    change(h, |d| d.opaque = was);
    ok
}

fn extent(h: u64, s: &str) -> (i32, i32) {
    gui(|g| {
        let Some(dc) = g.dcs.get(&h) else {
            return (0, 0);
        };
        let f = g.font_of(dc.font);
        let (up, down) = heights(&f);
        (g.text_width(&f, s), up + down)
    })
}

api! { table;
    fn CreateCompatibleDC(_h: u64) -> u64 {
        gui(|g| {
            let mut d = Dc::new(Target::Memory, 0, (0, 0), vec![Rect::new(0, 0, 1, 1)]);
            d.bitmap = g.one_pixel();
            g.new_dc(d)
        })
    }
    fn CreateDCW(_d: u64, _n: u64, _p: u64, _m: u64) -> u64 { CreateCompatibleDC(0) }
    fn CreateDCA(_d: u64, _n: u64, _p: u64, _m: u64) -> u64 { CreateCompatibleDC(0) }
    fn DeleteDC(h: u64) -> Bool { gui(|g| g.dcs.remove(&h).is_some()) as Bool }
    fn SaveDC(h: u64) -> i32 {
        change(h, |d| {
            let mut c = d.clone();
            c.saved.clear();
            d.saved.push(c);
            d.saved.len() as i32
        })
    }
    fn RestoreDC(h: u64, n: i32) -> Bool {
        change(h, |d| {
            let at = if n < 0 { d.saved.len() as i32 + n } else { n - 1 };
            if at < 0 || at as usize >= d.saved.len() {
                return 0;
            }
            let mut list = std::mem::take(&mut d.saved);
            *d = list[at as usize].clone();
            list.truncate(at as usize);
            d.saved = list;
            1
        })
    }
    fn SelectObject(h: u64, o: u64) -> u64 {
        gui(|g| {
            let Some(what) = g.object(o) else { return 0 };
            let Some(d) = g.dcs.get_mut(&h) else { return 0 };
            match what {
                Object::Pen { .. } => std::mem::replace(&mut d.pen, o),
                Object::Brush(..) => std::mem::replace(&mut d.brush, o),
                Object::Font(_) => std::mem::replace(&mut d.font, o),
                Object::Bitmap(b) => {
                    d.visible = vec![Rect::new(0, 0, b.w, b.h)];
                    std::mem::replace(&mut d.bitmap, o)
                }
                Object::Region(r) => {
                    let at = d.at;
                    d.clip = Some(r.iter().map(|r| Rect::new(r.x + at.0, r.y + at.1, r.w, r.h)).collect());
                    kind_of(&r) as u64
                }
                Object::Palette => o,
            }
        })
    }
    fn DeleteObject(o: u64) -> Bool { gui(|g| g.objects.remove(&o)); 1 }
    fn GetStockObject(i: i32) -> u64 { stock(i as u32) }
    fn GetCurrentObject(h: u64, kind: u32) -> u64 {
        change(h, |d| match kind { 1 => d.pen, 2 => d.brush, 6 => d.font, 7 => d.bitmap, _ => 0 })
    }
    fn GetObjectType(o: u64) -> u32 {
        gui(|g| match g.object(o) {
            Some(Object::Pen { .. }) => 1,
            Some(Object::Brush(..)) => 2,
            Some(Object::Palette) => 5,
            Some(Object::Font(_)) => 6,
            Some(Object::Bitmap(_)) => 7,
            Some(Object::Region(_)) => 8,
            None => match g.dcs.get(&o) { Some(d) if d.target == Target::Memory => 10, Some(_) => 3, None => 0 },
        })
    }
    fn GetObjectW(o: u64, n: i32, to: *mut u8) -> i32 { describe(o, n, to, true) }
    fn GetObjectA(o: u64, n: i32, to: *mut u8) -> i32 { describe(o, n, to, false) }
    fn CreatePen(style: i32, width: i32, c: u32) -> u64 {
        gui(|g| g.add(Object::Pen { style: style as u32, width, colour: colour(c) }))
    }
    fn CreatePenIndirect(p: *const u32) -> u64 { CreatePen(*p as i32, *p.add(1) as i32, *p.add(3)) }
    fn ExtCreatePen(style: u32, width: u32, b: *const u32, _n: u32, _s: u64) -> u64 { CreatePen(style as i32 & 15, width as i32, *b.add(1)) }
    fn CreateSolidBrush(c: u32) -> u64 { gui(|g| g.add(Object::Brush(Some(colour(c)), None))) }
    fn CreateBrushIndirect(p: *const u32) -> u64 {
        if *p == 1 { gui(|g| g.add(Object::Brush(None, None))) } else { CreateSolidBrush(*p.add(1)) }
    }
    fn CreateHatchBrush(kind: i32, c: u32) -> u64 {
        let ink = colour(c);
        let px = (0..64).map(|i| {
            let (x, y) = (i % 8, i / 8);
            let on = match kind { 0 => y == 4, 1 => x == 4, 2 => x == y, 3 => x + y == 7, 4 => x == 4 || y == 4, _ => x == y || x + y == 7 };
            if on { ink } else { 0xff_ffff }
        }).collect();
        gui(|g| g.add(Object::Brush(Some(ink), Some((8, 8, px)))))
    }
    fn CreatePatternBrush(b: u64) -> u64 {
        gui(|g| match g.object(b) {
            Some(Object::Bitmap(b)) if b.w > 0 && b.h > 0 => {
                let px = match &b.dib { Some((p, d)) => d.load(*p), None => b.px };
                let px: Vec<u32> = px.iter().map(|p| p & 0xff_ffff).collect();
                g.add(Object::Brush(None, Some((b.w, b.h, px))))
            }
            _ => 0,
        })
    }
    fn SetTextColor(h: u64, c: u32) -> u32 { colour(change(h, |d| std::mem::replace(&mut d.ink, colour(c)))) }
    fn GetTextColor(h: u64) -> u32 { colour(change(h, |d| d.ink)) }
    fn SetBkColor(h: u64, c: u32) -> u32 { colour(change(h, |d| std::mem::replace(&mut d.paper, colour(c)))) }
    fn GetBkColor(h: u64) -> u32 { colour(change(h, |d| d.paper)) }
    fn SetBkMode(h: u64, m: i32) -> i32 { 1 + change(h, |d| std::mem::replace(&mut d.opaque, m == 2)) as i32 }
    fn GetBkMode(h: u64) -> i32 { 1 + change(h, |d| d.opaque) as i32 }
    fn SetDCBrushColor(h: u64, c: u32) -> u32 { colour(change(h, |d| std::mem::replace(&mut d.brush_colour, colour(c)))) }
    fn SetDCPenColor(h: u64, c: u32) -> u32 { colour(change(h, |d| std::mem::replace(&mut d.pen_colour, colour(c)))) }
    fn SetTextAlign(h: u64, a: u32) -> u32 { change(h, |d| std::mem::replace(&mut d.align, a)) }
    fn GetTextAlign(h: u64) -> u32 { change(h, |d| d.align) }
    fn SetROP2(h: u64, r: i32) -> i32 { change(h, |d| std::mem::replace(&mut d.rop, r)) }
    fn GetROP2(h: u64) -> i32 { change(h, |d| d.rop) }
    fn SetPolyFillMode(h: u64, m: i32) -> i32 { 1 + change(h, |d| std::mem::replace(&mut d.winding, m == 2)) as i32 }
    fn SetStretchBltMode(h: u64, m: i32) -> i32 { change(h, |d| std::mem::replace(&mut d.stretch, m)) }
    fn SetBrushOrgEx(_h: u64, _x: i32, _y: i32, _p: u64) -> Bool { 1 }
    fn SetTextCharacterExtra(_h: u64, _n: i32) -> i32 { 0 }
    fn SetGraphicsMode(_h: u64, _m: i32) -> i32 { 1 }
    fn SetLayout(_h: u64, _l: u32) -> u32 { 0 }
    fn SetMapMode(h: u64, m: i32) -> i32 {
        change(h, |d| {
            // How many of the program's units are 96 pixels, one inch.
            (d.wext, d.vext) = match m {
                2 => ((254, -254), (96, 96)),
                3 => ((2540, -2540), (96, 96)),
                4 => ((100, -100), (96, 96)),
                5 => ((1000, -1000), (96, 96)),
                6 => ((1440, -1440), (96, 96)),
                1 => ((1, 1), (1, 1)),
                _ => (d.wext, d.vext),
            };
            std::mem::replace(&mut d.mode, m)
        })
    }
    fn GetMapMode(h: u64) -> i32 { change(h, |d| d.mode) }
    fn SetWindowOrgEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool { let o = change(h, |d| std::mem::replace(&mut d.worg, (x, y))); if !p.is_null() { *p = o; } 1 }
    fn SetViewportOrgEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool { let o = change(h, |d| std::mem::replace(&mut d.vorg, (x, y))); if !p.is_null() { *p = o; } 1 }
    fn OffsetViewportOrgEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool {
        let o = change(h, |d| { let o = d.vorg; d.vorg = (o.0 + x, o.1 + y); o });
        if !p.is_null() { *p = o; }
        1
    }
    fn SetWindowExtEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool {
        let o = change(h, |d| if d.mode >= 7 && x != 0 && y != 0 { std::mem::replace(&mut d.wext, (x, y)) } else { d.wext });
        if !p.is_null() { *p = o; }
        1
    }
    fn SetViewportExtEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool {
        let o = change(h, |d| if d.mode >= 7 && x != 0 && y != 0 { std::mem::replace(&mut d.vext, (x, y)) } else { d.vext });
        if !p.is_null() { *p = o; }
        1
    }
    fn GetViewportOrgEx(h: u64, p: *mut (i32, i32)) -> Bool { *p = change(h, |d| d.vorg); 1 }
    fn GetWindowOrgEx(h: u64, p: *mut (i32, i32)) -> Bool { *p = change(h, |d| d.worg); 1 }
    fn LPtoDP(h: u64, p: *mut (i32, i32), n: i32) -> Bool {
        change(h, |d| for i in 0..n as usize {
            let q = d.point((*p.add(i)).0, (*p.add(i)).1);
            *p.add(i) = (q.0 - d.at.0, q.1 - d.at.1);
        });
        1
    }
    fn DPtoLP(h: u64, p: *mut (i32, i32), n: i32) -> Bool {
        change(h, |d| for i in 0..n as usize { *p.add(i) = d.back((*p.add(i)).0 + d.at.0, (*p.add(i)).1 + d.at.1); });
        1
    }
    fn GetDeviceCaps(h: u64, i: i32) -> i32 {
        let (w, hh) = user::screen();
        match i {
            2 => 1,
            4 => w * 254 / 960,
            6 => hh * 254 / 960,
            8 | 118 => w,
            10 | 117 => hh,
            12 => 32,
            14 => 1,
            24 => -1,
            38 => 0x7e99,
            88 | 90 => 96,
            116 => 60,
            _ => { let _ = h; 0 }
        }
    }

    fn MoveToEx(h: u64, x: i32, y: i32, p: *mut (i32, i32)) -> Bool {
        let o = change(h, |d| std::mem::replace(&mut d.pos, (x, y)));
        if !p.is_null() { *p = o; }
        1
    }
    fn GetCurrentPositionEx(h: u64, p: *mut (i32, i32)) -> Bool { *p = change(h, |d| d.pos); 1 }
    fn LineTo(h: u64, x: i32, y: i32) -> Bool {
        let ends = change(h, |d| { let a = std::mem::replace(&mut d.pos, (x, y)); [d.point(a.0, a.1), d.point(x, y)] });
        gui(|g| stroke(g, h, &ends))
    }
    fn Polyline(h: u64, p: *const [i32; 2], n: i32) -> Bool {
        let q = points(p, n);
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return 0 };
            let q: Vec<_> = q.iter().map(|p| d.point(p.0, p.1)).collect();
            stroke(g, h, &q)
        })
    }
    fn PolylineTo(h: u64, p: *const [i32; 2], n: i32) -> Bool {
        for q in points(p, n) { LineTo(h, q.0, q.1); }
        1
    }
    fn PolyBezier(h: u64, p: *const [i32; 2], n: u32) -> Bool {
        let q = points(p, n as i32);
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return 0 };
            let q: Vec<_> = q.iter().map(|p| d.point(p.0, p.1)).collect();
            if q.len() < 4 { 0 } else { stroke(g, h, &bezier(&q)) }
        })
    }
    fn Polygon(h: u64, p: *const [i32; 2], n: i32) -> Bool {
        let q = points(p, n);
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return 0 };
            let q: Vec<_> = q.iter().map(|p| d.point(p.0, p.1)).collect();
            shape(g, h, q, true)
        })
    }
    fn PolyPolygon(h: u64, p: *const [i32; 2], n: *const i32, k: i32) -> Bool {
        let mut at = p;
        for i in 0..k as usize {
            Polygon(h, at, *n.add(i));
            at = at.add(*n.add(i) as usize);
        }
        1
    }
    fn Rectangle(h: u64, l: i32, t: i32, r: i32, b: i32) -> Bool {
        gui(|g| {
            let Some(dc) = g.dcs.get(&h) else { return 0 };
            let q = dc.rect(l, t, r, b);
            let (pen, paint) = (g.pen_of(dc), g.paint_of(dc, dc.brush));
            g.draw(h, |rows, _, _| {
                rows.brush(q, &paint);
                if pen.style != 5 {
                    let w = pen.width;
                    let o = if w > 1 { q.grow(w / 2) } else { q };
                    for e in [
                        Rect::new(o.x, o.y, o.w, w),
                        Rect::new(o.x, o.y + o.h - w, o.w, w),
                        Rect::new(o.x, o.y + w, w, o.h - 2 * w),
                        Rect::new(o.x + o.w - w, o.y + w, w, o.h - 2 * w),
                    ] {
                        rows.fill(e, pen.colour);
                    }
                }
            })
        })
    }
    fn RoundRect(h: u64, l: i32, t: i32, r: i32, b: i32, w: i32, k: i32) -> Bool {
        gui(|g| {
            let Some(dc) = g.dcs.get(&h) else { return 0 };
            let q = dc.rect(l, t, r - 1, b - 1);
            let (w, k) = (dc.sx(w).abs().min(q.w), dc.sy(k).abs().min(q.h));
            let half = std::f32::consts::FRAC_PI_2;
            let mut pts = Vec::new();
            for (i, (x, y)) in [(q.x + q.w - w, q.y), (q.x, q.y), (q.x, q.y + q.h - k), (q.x + q.w - w, q.y + q.h - k)].into_iter().enumerate() {
                pts.extend(whole(&arc(&Rect::new(x, y, w, k), half * i as f32, half)));
            }
            shape(g, h, pts, true)
        })
    }
    fn Ellipse(h: u64, l: i32, t: i32, r: i32, b: i32) -> Bool {
        gui(|g| {
            let Some(dc) = g.dcs.get(&h) else { return 0 };
            let q = dc.rect(l, t, r, b);
            let (pen, paint) = (g.pen_of(dc), g.paint_of(dc, dc.brush));
            g.draw(h, |rows, _, _| { rows.ellipse(q, &paint); rows.ring(q, &pen); })
        })
    }
    fn Arc(h: u64, l: i32, t: i32, r: i32, b: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> Bool {
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return 0 };
            let p = between(&d.rect(l, t, r - 1, b - 1), d.point(x0, y0), d.point(x1, y1));
            stroke(g, h, &whole(&p))
        })
    }
    fn Pie(h: u64, l: i32, t: i32, r: i32, b: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> Bool {
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return 0 };
            let q = d.rect(l, t, r - 1, b - 1);
            let mut p = whole(&between(&q, d.point(x0, y0), d.point(x1, y1)));
            p.push((q.x + q.w / 2, q.y + q.h / 2));
            shape(g, h, p, true)
        })
    }
    fn Chord(h: u64, l: i32, t: i32, r: i32, b: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> Bool {
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return 0 };
            let p = between(&d.rect(l, t, r - 1, b - 1), d.point(x0, y0), d.point(x1, y1));
            shape(g, h, whole(&p), true)
        })
    }
    fn SetPixel(h: u64, x: i32, y: i32, c: u32) -> u32 { SetPixelV(h, x, y, c); c }
    fn SetPixelV(h: u64, x: i32, y: i32, c: u32) -> Bool {
        gui(|g| g.draw(h, |r, d, _| {
            let p = d.point(x, y);
            r.span(p.0, p.0 + 1, p.1, colour(c));
        }))
    }
    fn GetPixel(h: u64, x: i32, y: i32) -> u32 {
        gui(|g| {
            let Some(d) = g.dcs.get(&h) else { return u32::MAX };
            let p = d.point(x, y);
            if !d.area().iter().any(|r| r.contains(p.0, p.1)) {
                return u32::MAX;
            }
            g.pixels(h, Rect::new(p.0, p.1, 1, 1)).map_or(u32::MAX, |v| colour(v.0[0] & 0xff_ffff))
        })
    }
    fn ExtFloodFill(h: u64, x: i32, y: i32, c: u32, kind: u32) -> Bool {
        gui(|g| {
            let Some(dc) = g.dcs.get(&h) else { return 0 };
            let paint = g.paint_of(dc, dc.brush);
            let p = dc.point(x, y);
            let c = colour(c);
            let all = bounds(&dc.area());
            g.draw(h, |r, _, _| {
                if !r.clip.contains(p.0, p.1) { return; }
                let k = all.intersect(&r.clip).unwrap_or(r.clip);
                let fits = |v: u32| (v & 0xff_ffff == c) == (kind == 1);
                let mut seen = vec![false; (k.w * k.h) as usize];
                let mut todo = vec![p];
                while let Some((x, y)) = todo.pop() {
                    if !k.contains(x, y) { continue; }
                    let i = ((y - k.y) * k.w + x - k.x) as usize;
                    if seen[i] || !fits(r.px[(y * r.w + x) as usize]) { continue; }
                    seen[i] = true;
                    r.span(x, x + 1, y, paint.at(x, y));
                    todo.extend([(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)]);
                }
            })
        })
    }
    fn FloodFill(h: u64, x: i32, y: i32, c: u32) -> Bool { ExtFloodFill(h, x, y, c, 0) }
    fn FillRect(h: u64, r: *const [i32; 4], b: u64) -> i32 {
        let q = *r;
        gui(|g| {
            let Some(dc) = g.dcs.get(&h) else { return 0 };
            let (to, paint) = (dc.rect(q[0], q[1], q[2], q[3]), g.paint_of(dc, b));
            g.draw(h, |rows, _, _| { rows.rop = 13; if q[2] > q[0] && q[3] > q[1] { rows.brush(to, &paint) } })
        })
    }
    fn FrameRect(h: u64, r: *const [i32; 4], b: u64) -> i32 {
        let q = *r;
        for e in [[q[0], q[1], q[2], q[1] + 1], [q[0], q[3] - 1, q[2], q[3]], [q[0], q[1], q[0] + 1, q[3]], [q[2] - 1, q[1], q[2], q[3]]] {
            FillRect(h, &e, b);
        }
        1
    }
    fn InvertRect(h: u64, r: *const [i32; 4]) -> Bool { let q = *r; PatBlt(h, q[0], q[1], q[2] - q[0], q[3] - q[1], 0x550009) }
    fn DrawFocusRect(h: u64, r: *const [i32; 4]) -> Bool {
        let q = *r;
        gui(|g| g.draw(h, |rows, d, _| {
            let q = d.rect(q[0], q[1], q[2], q[3]);
            rows.rop = 6;
            for x in (q.x..q.x + q.w).step_by(2) { rows.span(x, x + 1, q.y, 0); rows.span(x, x + 1, q.y + q.h - 1, 0); }
            for y in (q.y + 1..q.y + q.h - 1).step_by(2) { rows.span(q.x, q.x + 1, y, 0); rows.span(q.x + q.w - 1, q.x + q.w, y, 0); }
        }))
    }
    fn PatBlt(h: u64, x: i32, y: i32, w: i32, k: i32, rop: u32) -> Bool { copy(h, [x, y, w, k], 0, [0; 4], rop) }
    fn BitBlt(h: u64, x: i32, y: i32, w: i32, k: i32, s: u64, sx: i32, sy: i32, rop: u32) -> Bool { copy(h, [x, y, w, k], s, [sx, sy, w, k], rop) }
    fn StretchBlt(h: u64, x: i32, y: i32, w: i32, k: i32, s: u64, sx: i32, sy: i32, sw: i32, sh: i32, rop: u32) -> Bool {
        copy(h, [x, y, w, k], s, [sx, sy, sw, sh], rop)
    }
    fn GdiAlphaBlend(h: u64, x: i32, y: i32, w: i32, k: i32, s: u64, sx: i32, sy: i32, sw: i32, sh: i32, f: u32) -> Bool {
        gui(|g| {
            let (Some(d), Some(sd)) = (g.dcs.get(&h), g.dcs.get(&s)) else { return 0 };
            let (to, from) = (d.rect(x, y, x + w, y + k), sd.rect(sx, sy, sx + sw, sy + sh));
            let Some((mut px, _)) = g.pixels(s, from) else { return 0 };
            let all = f >> 16 & 0xff;
            for p in &mut px {
                let a = if f >> 24 & 1 != 0 { *p } else { *p | 0xff00_0000 };
                let c = |i: u32| ((a >> i & 0xff) * all / 255) << i;
                *p = c(24) | c(16) | c(8) | c(0);
            }
            if to.w > 0 && to.h > 0 { g.lay(h, to, &px, from.w, from.h); }
            1
        })
    }
    fn AlphaBlend(h: u64, x: i32, y: i32, w: i32, k: i32, s: u64, sx: i32, sy: i32, sw: i32, sh: i32, f: u32) -> Bool {
        GdiAlphaBlend(h, x, y, w, k, s, sx, sy, sw, sh, f)
    }
    fn GdiTransparentBlt(h: u64, x: i32, y: i32, w: i32, k: i32, s: u64, sx: i32, sy: i32, sw: i32, sh: i32, c: u32) -> Bool {
        gui(|g| {
            let (Some(d), Some(sd)) = (g.dcs.get(&h), g.dcs.get(&s)) else { return 0 };
            let (to, from) = (d.rect(x, y, x + w, y + k), sd.rect(sx, sy, sx + sw, sy + sh));
            let Some((mut px, _)) = g.pixels(s, from) else { return 0 };
            for p in &mut px {
                *p = if *p & 0xff_ffff == colour(c) { 0 } else { *p | 0xff00_0000 };
            }
            if to.w > 0 && to.h > 0 { g.lay(h, to, &px, from.w, from.h); }
            1
        })
    }
    fn TransparentBlt(h: u64, x: i32, y: i32, w: i32, k: i32, s: u64, sx: i32, sy: i32, sw: i32, sh: i32, c: u32) -> Bool {
        GdiTransparentBlt(h, x, y, w, k, s, sx, sy, sw, sh, c)
    }
    fn GradientFill(h: u64, v: *const [i32; 4], _n: u32, m: *const u32, k: u32, mode: u32) -> Bool {
        // TRIVERTEX: x, y, then four 16-bit colours.
        let read = |i: u32| {
            let t = *v.add(i as usize);
            ((t[0], t[1]), [t[2] as u32 >> 8 & 0xff, t[2] as u32 >> 24, t[3] as u32 >> 8 & 0xff])
        };
        if mode > 1 { return 0; }
        for i in 0..k as usize {
            let (a, b) = (read(*m.add(2 * i)), read(*m.add(2 * i + 1)));
            gui(|g| g.draw(h, |r, d, _| {
                let q = d.rect(a.0.0, a.0.1, b.0.0, b.0.1);
                let n = if mode == 0 { q.w } else { q.h };
                for j in 0..n {
                    let c = |i: usize| ((a.1[i] as i32 * (n - j) + b.1[i] as i32 * j) / n) as u32;
                    let c = c(0) << 16 | c(1) << 8 | c(2);
                    r.fill(if mode == 0 { Rect::new(q.x + j, q.y, 1, q.h) } else { Rect::new(q.x, q.y + j, q.w, 1) }, c);
                }
            }));
        }
        1
    }

    fn CreateCompatibleBitmap(h: u64, w: i32, k: i32) -> u64 {
        let mono = gui(|g| matches!(g.dcs.get(&h), Some(d) if d.target == Target::Memory && matches!(g.objects.get(&d.bitmap), Some(Object::Bitmap(b)) if b.mono && b.w > 1)));
        make_bitmap(w.max(1), k.max(1), mono, None)
    }
    fn CreateDiscardableBitmap(h: u64, w: i32, k: i32) -> u64 { CreateCompatibleBitmap(h, w, k) }
    fn CreateBitmap(w: i32, h: i32, _p: u32, bits: u32, from: *const u8) -> u64 {
        let px = (!from.is_null()).then(|| {
            let row = ((w as usize * bits as usize).div_ceil(16)) * 2;
            let d = Dib { w, h: 1, up: false, bits, masks: masks(bits), colours: vec![0, 0xff_ffff], runs: 0 };
            (0..h as usize).flat_map(|y| d.load(from as u64 + (y * row) as u64)).collect()
        });
        make_bitmap(w, h, bits == 1, px)
    }
    fn CreateBitmapIndirect(p: *const i32) -> u64 {
        CreateBitmap(*p.add(1), *p.add(2), 1, *p.add(4) as u32 >> 16, *(p.add(6) as *const u64) as _)
    }
    fn CreateDIBSection(_h: u64, info: *const u8, use_: u32, bits: *mut u64, _s: u64, _o: u32) -> u64 {
        let (d, _) = Dib::parse(info, use_ == 1);
        let p = kernel::heap(0, d.size().max(4), true);
        if !bits.is_null() {
            *bits = p;
        }
        gui(|g| g.add(Object::Bitmap(Bitmap { w: d.w, h: d.h, px: Vec::new(), mono: false, dib: Some((p, d)) })))
    }
    fn CreateDIBitmap(_h: u64, head: *const u8, f: u32, bits: u64, info: *const u8, use_: u32) -> u64 {
        if f & 4 == 0 {
            let i = head as *const i32;
            return make_bitmap(*i.add(1), (*i.add(2)).abs(), false, None);
        }
        let (d, _) = Dib::parse(info, use_ == 1);
        make_bitmap(d.w, d.h, false, Some(d.load(bits)))
    }
    fn SetDIBits(_h: u64, b: u64, from: u32, n: u32, bits: u64, info: *const u8, use_: u32) -> i32 {
        let (mut d, _) = Dib::parse(info, use_ == 1);
        let all = d.h;
        d.h = n as i32;
        let px = d.load(bits);
        gui(|g| {
            let Some(Object::Bitmap(m)) = g.objects.get_mut(&b) else { return 0 };
            let mut own = match &m.dib { Some((p, d)) => d.load(*p), None => std::mem::take(&mut m.px) };
            let top = if d.up { all - from as i32 - n as i32 } else { from as i32 };
            for y in 0..n as i32 {
                for x in 0..d.w.min(m.w) {
                    if (0..m.h).contains(&(top + y)) {
                        own[((top + y) * m.w + x) as usize] = px[(y * d.w + x) as usize];
                    }
                }
            }
            match &m.dib { Some((p, d)) => d.store(*p, &own), None => m.px = own }
            n as i32
        })
    }
    fn GetDIBits(_h: u64, b: u64, from: u32, n: u32, bits: u64, info: *mut u8, use_: u32) -> i32 {
        gui(|g| {
            let Some(Object::Bitmap(m)) = g.object(b) else { return 0 };
            let i = info as *mut i32;
            if *(info.add(14) as *const u16) == 0 {
                (*i.add(1), *i.add(2)) = (m.w, m.h);
                *(info.add(12) as *mut [u16; 2]) = [1, 32];
                (*i.add(4), *i.add(5)) = (0, m.w * m.h * 4);
                return m.h;
            }
            let (mut d, _) = Dib::parse(info, use_ == 1);
            *i.add(5) = d.size() as i32;
            if bits == 0 {
                return m.h;
            }
            let px = match &m.dib { Some((p, d)) => d.load(*p), None => m.px };
            let all = d.h;
            d.h = n as i32;
            let top = if d.up { all - from as i32 - n as i32 } else { from as i32 };
            let mut cut = vec![0; (d.w * d.h) as usize];
            for y in 0..d.h {
                for x in 0..d.w.min(m.w) {
                    if (0..m.h).contains(&(top + y)) {
                        cut[(y * d.w + x) as usize] = px[((top + y) * m.w + x) as usize];
                    }
                }
            }
            d.store(bits, &cut);
            n as i32
        })
    }
    fn SetDIBitsToDevice(h: u64, x: i32, y: i32, w: u32, k: u32, sx: i32, sy: i32, _f: u32, _n: u32, bits: u64, info: *const u8, use_: u32) -> i32 {
        dib_to(h, [x, y, w as i32, k as i32], [sx, sy, w as i32, k as i32], bits, info, use_, 0xcc0020)
    }
    fn StretchDIBits(h: u64, x: i32, y: i32, w: i32, k: i32, sx: i32, sy: i32, sw: i32, sh: i32, bits: u64, info: *const u8, use_: u32, rop: u32) -> i32 {
        dib_to(h, [x, y, w, k], [sx, sy, sw, sh], bits, info, use_, rop)
    }
    fn SetDIBColorTable(h: u64, from: u32, n: u32, p: *const u32) -> u32 {
        gui(|g| {
            let b = g.dcs.get(&h).map_or(0, |d| d.bitmap);
            let Some(Object::Bitmap(Bitmap { dib: Some((_, d)), .. })) = g.objects.get_mut(&b) else { return 0 };
            d.colours.resize(d.colours.len().max((from + n) as usize), 0);
            for i in 0..n as usize { d.colours[from as usize + i] = *p.add(i) & 0xff_ffff; }
            n
        })
    }
    fn GdiFlush() -> Bool { 1 }
    fn GdiSetBatchLimit(_n: u32) -> u32 { 1 }

    fn CreateFontIndirectW(p: *const u8) -> u64 { log_font(p, true) }
    fn CreateFontIndirectA(p: *const u8) -> u64 { log_font(p, false) }
    fn CreateFontW(h: i32, _w: i32, _e: i32, _o: i32, weight: i32, i: u32, u: u32, s: u32, _c: u32, _p: u32, _k: u32, _q: u32, pitch: u32, face: *const u16) -> u64 {
        make_font(h, weight, [i as u8, u as u8, s as u8], pitch as u8, &wide(face))
    }
    fn CreateFontA(h: i32, _w: i32, _e: i32, _o: i32, weight: i32, i: u32, u: u32, s: u32, _c: u32, _p: u32, _k: u32, _q: u32, pitch: u32, face: *const u8) -> u64 {
        make_font(h, weight, [i as u8, u as u8, s as u8], pitch as u8, &narrow(face))
    }
    fn GetTextMetricsW(h: u64, to: *mut u8) -> Bool { give_metrics(h, to, true) }
    fn GetTextMetricsA(h: u64, to: *mut u8) -> Bool { give_metrics(h, to, false) }
    fn GetTextFaceW(h: u64, n: i32, to: *mut u16) -> i32 {
        let f = gui(|g| g.dcs.get(&h).map(|d| g.font_of(d.font).face)).unwrap_or_default();
        if to.is_null() { f.len() as i32 + 1 } else { cut_wide(&f, to, n as usize) }
    }
    fn GetTextExtentPoint32W(h: u64, s: *const u16, n: i32, to: *mut (i32, i32)) -> Bool { *to = extent(h, &wide_n(s, n as usize)); 1 }
    fn GetTextExtentPoint32A(h: u64, s: *const u8, n: i32, to: *mut (i32, i32)) -> Bool { *to = extent(h, &String::from_utf8_lossy(part(s, n as usize))); 1 }
    fn GetTextExtentPointW(h: u64, s: *const u16, n: i32, to: *mut (i32, i32)) -> Bool { GetTextExtentPoint32W(h, s, n, to) }
    fn GetTextExtentPointA(h: u64, s: *const u8, n: i32, to: *mut (i32, i32)) -> Bool { GetTextExtentPoint32A(h, s, n, to) }
    fn GetTextExtentExPointW(h: u64, s: *const u16, n: i32, most: i32, fit: *mut i32, dx: *mut i32, to: *mut (i32, i32)) -> Bool {
        let all = wide_n(s, n as usize);
        let (mut at, mut fits, mut i) = (String::new(), 0, 0);
        for c in all.chars() {
            at.push(c);
            let w = extent(h, &at).0;
            for _ in 0..c.len_utf16() {
                if !dx.is_null() { *dx.add(i) = w; }
                i += 1;
            }
            if w <= most { fits = i as i32; }
        }
        if !fit.is_null() { *fit = fits; }
        *to = extent(h, &all);
        1
    }
    fn GetCharWidth32W(h: u64, a: u32, b: u32, to: *mut i32) -> Bool {
        for c in a..=b { *to.add((c - a) as usize) = extent(h, &char::from_u32(c).unwrap_or(' ').to_string()).0; }
        1
    }
    fn GetCharWidth32A(h: u64, a: u32, b: u32, to: *mut i32) -> Bool { GetCharWidth32W(h, a, b, to) }
    fn GetCharWidthW(h: u64, a: u32, b: u32, to: *mut i32) -> Bool { GetCharWidth32W(h, a, b, to) }
    fn GetCharWidthA(h: u64, a: u32, b: u32, to: *mut i32) -> Bool { GetCharWidth32W(h, a, b, to) }
    fn GetCharABCWidthsW(h: u64, a: u32, b: u32, to: *mut [i32; 3]) -> Bool {
        for c in a..=b { *to.add((c - a) as usize) = [0, extent(h, &char::from_u32(c).unwrap_or(' ').to_string()).0, 0]; }
        1
    }
    fn TextOutW(h: u64, x: i32, y: i32, s: *const u16, n: i32) -> Bool { text_out(h, x, y, &wide_n(s, n as usize), None, None) }
    fn TextOutA(h: u64, x: i32, y: i32, s: *const u8, n: i32) -> Bool { text_out(h, x, y, &String::from_utf8_lossy(part(s, n as usize)), None, None) }
    fn ExtTextOutW(h: u64, x: i32, y: i32, f: u32, r: *const [i32; 4], s: *const u16, n: u32, dx: *const i32) -> Bool {
        let t = if s.is_null() || f & 0x10 != 0 { String::new() } else { wide_n(s, n as usize) };
        ext_text(h, x, y, f, r, &t, dx)
    }
    fn ExtTextOutA(h: u64, x: i32, y: i32, f: u32, r: *const [i32; 4], s: *const u8, n: u32, dx: *const i32) -> Bool {
        ext_text(h, x, y, f, r, &String::from_utf8_lossy(part(s, n as usize)), dx)
    }
    fn DrawTextW(h: u64, s: *const u16, n: i32, r: *mut [i32; 4], f: u32) -> i32 { draw_text(h, &if n < 0 { wide(s) } else { wide_n(s, n as usize) }, &mut *r, f) }
    fn DrawTextA(h: u64, s: *const u8, n: i32, r: *mut [i32; 4], f: u32) -> i32 {
        draw_text(h, &if n < 0 { narrow(s) } else { String::from_utf8_lossy(part(s, n as usize)).into() }, &mut *r, f)
    }
    fn DrawTextExW(h: u64, s: *const u16, n: i32, r: *mut [i32; 4], f: u32, _p: u64) -> i32 { DrawTextW(h, s, n, r, f) }
    fn EnumFontFamiliesExW(h: u64, _p: u64, f: u64, l: i64, _g: u32) -> i32 {
        let call: unsafe extern "win64" fn(*const u8, *const u8, u32, i64) -> i32 = std::mem::transmute(f);
        let mut r = 1;
        for (name, pitch) in [("Arial", 0x22u8), ("Courier New", 0x31)] {
            let mut lf = Room::<348>::new();
            *(lf.as_mut_ptr() as *mut i32) = -12;
            *(lf.as_mut_ptr().add(16) as *mut i32) = 400;
            lf[27] = pitch;
            put_wide(name, lf.as_mut_ptr().add(28) as _, 32);
            put_wide(name, lf.as_mut_ptr().add(92) as _, 64);
            let mut tm = Room::<76>::new();
            give_metrics(h, tm.as_mut_ptr(), true);
            r = call(lf.as_ptr(), tm.as_ptr(), 4, l);
            if r == 0 { break; }
        }
        r
    }
    fn AddFontResourceExW(_n: u64, _f: u32, _r: u64) -> i32 { 0 }

    fn CreateRectRgn(l: i32, t: i32, r: i32, b: i32) -> u64 {
        let q = Rect::new(l.min(r), t.min(b), (r - l).abs(), (b - t).abs());
        gui(|g| g.add(Object::Region(if q.w > 0 && q.h > 0 { vec![q] } else { vec![] })))
    }
    fn CreateRectRgnIndirect(r: *const [i32; 4]) -> u64 { CreateRectRgn((*r)[0], (*r)[1], (*r)[2], (*r)[3]) }
    fn CreateRoundRectRgn(l: i32, t: i32, r: i32, b: i32, _w: i32, _h: i32) -> u64 { CreateRectRgn(l, t, r, b) }
    fn CreateEllipticRgn(l: i32, t: i32, r: i32, b: i32) -> u64 {
        let q = Rect::new(l, t, r - l, b - t);
        let rows = (t..b).filter_map(|y| chord(&q, y).map(|(a, b)| Rect::new(a, y, b - a, 1))).filter(|r| r.w > 0).collect();
        gui(|g| g.add(Object::Region(rows)))
    }
    fn SetRectRgn(h: u64, l: i32, t: i32, r: i32, b: i32) -> Bool {
        gui(|g| g.objects.insert(h, Object::Region(vec![Rect::new(l, t, r - l, b - t)])));
        1
    }
    fn CombineRgn(to: u64, a: u64, b: u64, how: i32) -> i32 {
        let (a, b) = (region(a).unwrap_or_default(), region(b).unwrap_or_default());
        let less = |a: Region, b: &Region| b.iter().fold(a, without);
        let r = match how {
            1 => within(&a, &b),
            2 => [less(a, &b), b].concat(),
            3 => [less(a.clone(), &b), less(b, &a)].concat(),
            4 => less(a, &b),
            _ => a,
        };
        let k = kind_of(&r);
        gui(|g| g.objects.insert(to, Object::Region(r)));
        k
    }
    fn OffsetRgn(h: u64, x: i32, y: i32) -> i32 {
        gui(|g| match g.objects.get_mut(&h) {
            Some(Object::Region(r)) => {
                r.iter_mut().for_each(|r| (r.x, r.y) = (r.x + x, r.y + y));
                kind_of(r)
            }
            _ => 0,
        })
    }
    fn GetRgnBox(h: u64, to: *mut [i32; 4]) -> i32 {
        let r = region(h).unwrap_or_default();
        let b = bounds(&r);
        *to = [b.x, b.y, b.x + b.w, b.y + b.h];
        kind_of(&r)
    }
    fn PtInRegion(h: u64, x: i32, y: i32) -> Bool { region(h).is_some_and(|r| r.iter().any(|r| r.contains(x, y))) as Bool }
    fn FillRgn(h: u64, r: u64, b: u64) -> Bool {
        for q in region(r).unwrap_or_default() { FillRect(h, &[q.x, q.y, q.x + q.w, q.y + q.h], b); }
        1
    }
    fn PaintRgn(h: u64, r: u64) -> Bool { let b = change(h, |d| d.brush); FillRgn(h, r, b) }
    fn SelectClipRgn(h: u64, r: u64) -> i32 { ExtSelectClipRgn(h, r, 5) }
    fn ExtSelectClipRgn(h: u64, r: u64, how: i32) -> i32 {
        if r == 0 {
            change(h, |d| d.clip = None);
            return 2;
        }
        let r = region(r).unwrap_or_default();
        change(h, |d| {
            let r: Region = r.iter().map(|r| Rect::new(r.x + d.at.0, r.y + d.at.1, r.w, r.h)).collect();
            d.clip = Some(match (how, d.clip.take()) {
                (1, Some(c)) => within(&c, &r),
                (4, c) => r.iter().fold(c.unwrap_or(d.visible.clone()), without),
                (_, _) => r,
            });
            d.clip.as_ref().map_or(0, kind_of)
        })
    }
    fn IntersectClipRect(h: u64, l: i32, t: i32, r: i32, b: i32) -> i32 {
        change(h, |d| {
            let q = vec![d.rect(l, t, r, b)];
            d.clip = Some(match d.clip.take() { Some(c) => within(&c, &q), None => q });
            2
        })
    }
    fn ExcludeClipRect(h: u64, l: i32, t: i32, r: i32, b: i32) -> i32 {
        change(h, |d| {
            let q = d.rect(l, t, r, b);
            d.clip = Some(without(d.clip.take().unwrap_or(d.visible.clone()), &q));
            2
        })
    }
    fn GetClipBox(h: u64, to: *mut [i32; 4]) -> i32 {
        change(h, |d| {
            let a = d.area();
            let b = bounds(&a);
            let ((l, t), (r, m)) = (d.back(b.x, b.y), d.back(b.x + b.w, b.y + b.h));
            *to = [l, t, r, m];
            kind_of(&a)
        })
    }
    fn RectVisible(h: u64, r: *const [i32; 4]) -> Bool {
        let q = *r;
        change(h, |d| { let q = d.rect(q[0], q[1], q[2], q[3]); d.area().iter().any(|a| a.intersect(&q).is_some()) as Bool })
    }
    fn PtVisible(h: u64, x: i32, y: i32) -> Bool { change(h, |d| { let p = d.point(x, y); d.area().iter().any(|a| a.contains(p.0, p.1)) as Bool }) }
    fn CreatePalette(_p: u64) -> u64 { gui(|g| g.add(Object::Palette)) }
    fn SelectPalette(_h: u64, p: u64, _b: Bool) -> u64 { p }
    fn RealizePalette(_h: u64) -> u32 { 0 }
    fn GetNearestColor(_h: u64, c: u32) -> u32 { c & 0xff_ffff }
    fn GetSysColor(i: i32) -> u32 { colour(sys_colour(i as u32)) }
    fn GetSysColorBrush(i: i32) -> u64 { stock(0x100 + i as u32) }
    fn CreateMetaFileW(_n: u64) -> u64 { 0 }
    fn ChoosePixelFormat(_h: u64, _p: u64) -> i32 { 0 }
    fn SetPixelFormat(_h: u64, _i: i32, _p: u64) -> Bool { 0 }
    fn SwapBuffers(_h: u64) -> Bool { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions() {
        let r = without(vec![Rect::new(0, 0, 10, 10)], &Rect::new(3, 3, 4, 4));
        assert_eq!(r.iter().map(|r| r.w * r.h).sum::<i32>(), 100 - 16);
        assert_eq!(bounds(&r), Rect::new(0, 0, 10, 10));
        assert!(within(&r, &vec![Rect::new(4, 4, 2, 2)]).is_empty());
    }

    #[test]
    fn operations() {
        assert_eq!(ternary(0xcc, 1, 0xabcd, 7), 0xabcd);
        assert_eq!(ternary(0xc0, 0xff, 0xf0f, 7), 0xf);
        assert_eq!(unmark("&File && more"), ("File & more".into(), Some(0)));
    }
}
