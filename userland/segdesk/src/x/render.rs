//! The RENDER extension's arithmetic: pictures with an alpha channel
//! put on one another, through masks and transformations. Colours are
//! premultiplied by their alpha.

use super::draw::{Image, Pic, Target, mask_of};
use crate::gfx::Rect;

/// Where a source's pixels come from.
#[derive(Clone)]
pub enum Paint {
    /// A picture, where the drawable is on it, and its size; whether it
    /// has alpha, or is alpha only (8 or 1 bits).
    Pixels(Pic, Rect, Format),
    Solid(u32),
    Linear([f64; 4], Vec<(f64, [f32; 4])>),
    /// Centre and radius of the inner and the outer circle.
    Radial([f64; 6], Vec<(f64, [f32; 4])>),
    /// Centre and angle.
    Conical([f64; 3], Vec<(f64, [f32; 4])>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Argb,
    Rgb,
    A8,
    A1,
}

impl Format {
    /// The ids the server gives them.
    pub fn of(id: u32) -> Option<Format> {
        Some(match id {
            0x31 => Format::A1,
            0x32 => Format::A8,
            0x33 => Format::Rgb,
            0x34 => Format::Argb,
            _ => return None,
        })
    }
    pub fn depth(self) -> u8 {
        match self {
            Format::Argb => 32,
            Format::Rgb => 24,
            Format::A8 => 8,
            Format::A1 => 1,
        }
    }
    pub fn read(self, v: u32) -> u32 {
        match self {
            Format::Argb => v,
            Format::Rgb => v | 0xff00_0000,
            Format::A8 => v << 24,
            Format::A1 => {
                if v & 1 != 0 {
                    0xff00_0000
                } else {
                    0
                }
            }
        }
    }
    fn write(self, v: u32) -> u32 {
        match self {
            Format::Argb => v,
            Format::Rgb => v & 0xff_ffff,
            Format::A8 => v >> 24,
            Format::A1 => v >> 31,
        }
    }
}

#[derive(Clone)]
pub struct Source {
    pub paint: Paint,
    /// 0 none, 1 repeat, 2 pad, 3 reflect.
    pub repeat: u8,
    pub transform: Option<[f64; 9]>,
    pub smooth: bool,
}

fn wrap(v: i32, n: i32, repeat: u8) -> Option<i32> {
    if (0..n).contains(&v) {
        return Some(v);
    }
    match repeat {
        1 => Some(v.rem_euclid(n)),
        2 => Some(v.clamp(0, n - 1)),
        3 => {
            let m = v.rem_euclid(2 * n);
            Some(if m < n { m } else { 2 * n - 1 - m })
        }
        _ => None,
    }
}

fn ramp(stops: &[(f64, [f32; 4])], t: f64, repeat: u8) -> u32 {
    let t = match repeat {
        0 if !(0.0..=1.0).contains(&t) => return 0,
        1 => t.rem_euclid(1.0),
        3 => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
        _ => t.clamp(0.0, 1.0),
    };
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return 0;
    };
    let i = stops.partition_point(|s| s.0 <= t);
    let c = if i == 0 {
        first.1
    } else if i == stops.len() {
        last.1
    } else {
        let (a, b) = (&stops[i - 1], &stops[i]);
        let k = ((t - a.0) / (b.0 - a.0).max(1e-9)) as f32;
        std::array::from_fn(|j| a.1[j] + (b.1[j] - a.1[j]) * k)
    };
    pack(c)
}

/// Red, green, blue and alpha up to 1, not premultiplied, as a pixel.
fn pack([r, g, b, a]: [f32; 4]) -> u32 {
    let v = |c: f32| (c * a * 255.0 + 0.5) as u32 & 0xff;
    ((a * 255.0 + 0.5) as u32) << 24 | v(r) << 16 | v(g) << 8 | v(b)
}

impl Source {
    pub fn solid(v: u32) -> Source {
        Source {
            paint: Paint::Solid(v),
            repeat: 1,
            transform: None,
            smooth: false,
        }
    }

    /// Pixels (x, y) to (x + out.len(), y) of the source.
    fn row(&self, x: i32, y: i32, out: &mut [u32]) {
        match &self.paint {
            Paint::Solid(v) => out.fill(*v),
            Paint::Pixels(pic, r, f) => {
                let img = pic.borrow();
                let Some(m) = &self.transform else {
                    let Some(sy) = wrap(y, r.h, self.repeat) else {
                        return out.fill(0);
                    };
                    if x >= 0 && x + out.len() as i32 <= r.w && inside(&img, r, sy) {
                        let at = ((r.y + sy) * img.w + r.x + x) as usize;
                        for (o, p) in out.iter_mut().zip(&img.px[at..]) {
                            *o = f.read(*p);
                        }
                        return;
                    }
                    for (i, o) in out.iter_mut().enumerate() {
                        *o = wrap(x + i as i32, r.w, self.repeat)
                            .map_or(0, |sx| f.read(img.get(r.x + sx, r.y + sy)));
                    }
                    return;
                };
                let get = |sx: i32, sy: i32| match (
                    wrap(sx, r.w, self.repeat),
                    wrap(sy, r.h, self.repeat),
                ) {
                    (Some(sx), Some(sy)) => f.read(img.get(r.x + sx, r.y + sy)),
                    _ => 0,
                };
                for (i, o) in out.iter_mut().enumerate() {
                    let (u, v) = map(m, (x + i as i32) as f64 + 0.5, y as f64 + 0.5);
                    if !self.smooth {
                        // (Exactly between two, the one before.)
                        let near = |v: f64| (v - 1.0 / 65536.0).floor() as i32;
                        *o = get(near(u), near(v));
                        continue;
                    }
                    let (u, v) = (u - 0.5, v - 0.5);
                    let (x0, y0) = (u.floor(), v.floor());
                    let fx = ((u - x0) * 256.0) as u32;
                    let fy = ((v - y0) * 256.0) as u32;
                    let (x0, y0) = (x0 as i32, y0 as i32);
                    let top = mix(get(x0, y0), get(x0 + 1, y0), fx);
                    *o = if fy == 0 {
                        top
                    } else {
                        mix(top, mix(get(x0, y0 + 1), get(x0 + 1, y0 + 1), fx), fy)
                    };
                }
            }
            gradient => {
                for (i, o) in out.iter_mut().enumerate() {
                    let (mut u, mut v) = ((x + i as i32) as f64 + 0.5, y as f64 + 0.5);
                    if let Some(m) = &self.transform {
                        (u, v) = map(m, u, v);
                    }
                    *o = self.gradient(gradient, u, v);
                }
            }
        }
    }

    fn gradient(&self, g: &Paint, u: f64, v: f64) -> u32 {
        match g {
            Paint::Linear([x1, y1, x2, y2], stops) => {
                let (dx, dy) = (x2 - x1, y2 - y1);
                let l = dx * dx + dy * dy;
                if l == 0.0 {
                    return ramp(stops, 0.0, 2);
                }
                ramp(stops, ((u - x1) * dx + (v - y1) * dy) / l, self.repeat)
            }
            Paint::Radial([x1, y1, r1, x2, y2, r2], stops) => {
                // The larger t of the circles through the point.
                let (dx, dy, dr) = (x2 - x1, y2 - y1, r2 - r1);
                let (px, py) = (u - x1, v - y1);
                let a = dx * dx + dy * dy - dr * dr;
                let b = px * dx + py * dy + r1 * dr;
                let c = px * px + py * py - r1 * r1;
                let ok =
                    |t: f64| r1 + t * dr >= 0.0 && (self.repeat != 0 || (0.0..=1.0).contains(&t));
                if a.abs() < 1e-9 {
                    let t = if b == 0.0 { return 0 } else { c / (2.0 * b) };
                    return if ok(t) {
                        ramp(stops, t, self.repeat)
                    } else {
                        0
                    };
                }
                let d = b * b - a * c;
                if d < 0.0 {
                    return 0;
                }
                let d = d.sqrt();
                let (t0, t1) = ((b + d) / a, (b - d) / a);
                let (hi, lo) = (t0.max(t1), t0.min(t1));
                [hi, lo]
                    .into_iter()
                    .find(|&t| ok(t))
                    .map_or(0, |t| ramp(stops, t, self.repeat))
            }
            Paint::Conical([cx, cy, angle], stops) => {
                let a = (v - cy).atan2(u - cx) + angle.to_radians();
                let t = 1.0 - (a / std::f64::consts::TAU).rem_euclid(1.0);
                ramp(stops, t, self.repeat)
            }
            _ => 0,
        }
    }

    /// The same everywhere, if it is.
    fn flat(&self) -> Option<u32> {
        match &self.paint {
            Paint::Solid(v) => Some(*v),
            Paint::Pixels(p, r, f) if r.w == 1 && r.h == 1 && self.repeat != 0 => {
                Some(f.read(p.borrow().get(r.x, r.y)))
            }
            _ => None,
        }
    }

    /// Itself, with a copy of its pixels if they are the target's too.
    fn apart(&self, t: &Target) -> Source {
        let mut s = self.clone();
        if let Some(v) = s.flat() {
            s.paint = Paint::Solid(v);
        }
        if let Paint::Pixels(p, r, _) = &mut s.paint
            && std::rc::Rc::ptr_eq(p, &t.img)
        {
            let from = p.borrow();
            let mut own = Image::new(r.w, r.h, from.depth);
            for y in 0..r.h {
                for x in 0..r.w {
                    own.px[(y * r.w + x) as usize] = from.get(r.x + x, r.y + y);
                }
            }
            drop(from);
            *p = std::rc::Rc::new(std::cell::RefCell::new(own));
            (r.x, r.y) = (0, 0);
        }
        s
    }
}

fn inside(img: &Image, r: &Rect, sy: i32) -> bool {
    r.x >= 0 && r.x + r.w <= img.w && r.y + sy >= 0 && r.y + sy < img.h
}

fn map(m: &[f64; 9], x: f64, y: f64) -> (f64, f64) {
    let u = m[0] * x + m[1] * y + m[2];
    let v = m[3] * x + m[4] * y + m[5];
    let w = m[6] * x + m[7] * y + m[8];
    if w == 1.0 || w == 0.0 {
        (u, v)
    } else {
        (u / w, v / w)
    }
}

/// a + (b - a) * t / 256, for each channel.
fn mix(a: u32, b: u32, t: u32) -> u32 {
    if a == b || t == 0 {
        return a;
    }
    let half = |a: u32, b: u32| {
        ((a & 0xff_00ff) * (256 - t) + (b & 0xff_00ff) * t + 0x80_0080) >> 8 & 0xff_00ff
    };
    half(a, b) | half(a >> 8, b >> 8) << 8
}

/// c * a / 255 for each channel.
pub fn scale(c: u32, a: u32) -> u32 {
    if a == 255 {
        return c;
    }
    let half = |v: u32| {
        let t = v * a + 0x80_0080;
        ((t + ((t >> 8) & 0xff_00ff)) >> 8) & 0xff_00ff
    };
    half(c & 0xff_00ff) | half(c >> 8 & 0xff_00ff) << 8
}

fn mul(a: u32, b: u32) -> u32 {
    let t = a * b + 0x80;
    (t + (t >> 8)) >> 8
}

/// Adds channels, up to 255 each.
fn add(a: u32, b: u32) -> u32 {
    let half = |a: u32, b: u32| {
        let t = a + b;
        let over = (t >> 8 & 0x01_0001) * 0xff;
        (t | over) & 0xff_00ff
    };
    half(a & 0xff_00ff, b & 0xff_00ff) | half(a >> 8 & 0xff_00ff, b >> 8 & 0xff_00ff) << 8
}

/// One pixel: `s` and the alpha that counts for each of its channels.
fn blend(op: u8, s: u32, sa: [u32; 4], d: u32) -> u32 {
    let da = d >> 24;
    if op >= 0x30 {
        return separable(op, s, d);
    }
    let mut out = 0;
    for (i, &sa) in sa.iter().enumerate() {
        let sh = i as u32 * 8;
        let (sc, dc) = (s >> sh & 0xff, d >> sh & 0xff);
        let (fa, fb) = match op {
            0 => (0, 0),
            1 => (255, 0),
            2 => (0, 255),
            3 => (255, 255 - sa),
            4 => (255 - da, 255),
            5 => (da, 0),
            6 => (0, sa),
            7 => (255 - da, 0),
            8 => (0, 255 - sa),
            9 => (da, 255 - sa),
            10 => (255 - da, sa),
            11 => (255 - da, 255 - sa),
            12 => (255, 255),
            13 => {
                let room = 255 - da;
                let f = if sa <= room { 255 } else { room * 255 / sa };
                (f, 255)
            }
            _ => (255, 255 - sa),
        };
        out |= (mul(sc, fa) + mul(dc, fb)).min(255) << sh;
    }
    out
}

/// The blend modes of PDF that work a channel at a time.
fn separable(op: u8, s: u32, d: u32) -> u32 {
    let (sa, da) = ((s >> 24) as f32 / 255.0, (d >> 24) as f32 / 255.0);
    let mut out = (((sa + da - sa * da) * 255.0 + 0.5) as u32) << 24;
    for sh in [0, 8, 16] {
        let (sc, dc) = (
            (s >> sh & 0xff) as f32 / 255.0,
            (d >> sh & 0xff) as f32 / 255.0,
        );
        // Without the alpha.
        let cs = if sa > 0.0 { sc / sa } else { 0.0 };
        let cb = if da > 0.0 { dc / da } else { 0.0 };
        let screen = |a: f32, b: f32| a + b - a * b;
        let hard = |s: f32, b: f32| {
            if s <= 0.5 {
                b * 2.0 * s
            } else {
                screen(b, 2.0 * s - 1.0)
            }
        };
        let b = match op {
            0x30 => cs * cb,
            0x31 => screen(cs, cb),
            0x32 => hard(cb, cs),
            0x33 => cs.min(cb),
            0x34 => cs.max(cb),
            0x35 if cb == 0.0 => 0.0,
            0x35 if cs >= 1.0 => 1.0,
            0x35 => (cb / (1.0 - cs)).min(1.0),
            0x36 if cb >= 1.0 => 1.0,
            0x36 if cs <= 0.0 => 0.0,
            0x36 => 1.0 - ((1.0 - cb) / cs).min(1.0),
            0x37 => hard(cs, cb),
            0x38 if cs <= 0.5 => cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb),
            0x38 => {
                let g = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (g - cb)
            }
            0x39 => (cs - cb).abs(),
            0x3a => cs + cb - 2.0 * cs * cb,
            _ => cs,
        };
        let v = sc * (1.0 - da) + dc * (1.0 - sa) + sa * da * b;
        out |= ((v * 255.0 + 0.5) as u32).min(255) << sh;
    }
    out
}

/// A mask's pixels, or none.
pub enum Mask<'a> {
    None,
    /// A picture's, and whether its channels count one by one.
    Source(&'a Source, bool),
    /// Coverage: `w` bytes a row.
    Bytes(&'a [u8], i32),
}

/// Puts `src` on the target's rectangle `r` (its drawable's coordinates).
/// (sx, sy) and (mx, my) are where in the source and the mask that is.
#[allow(clippy::too_many_arguments)]
pub fn composite(
    t: &Target,
    format: Format,
    op: u8,
    src: &Source,
    mask: &Mask,
    s: (i32, i32),
    m: (i32, i32),
    r: Rect,
) {
    let src = src.apart(t);
    let own;
    let mask = match mask {
        Mask::Source(p, each) => {
            own = p.apart(t);
            match (own.flat(), each) {
                (Some(v), false) if v >> 24 == 255 => &Mask::None,
                _ => &Mask::Source(&own, *each),
            }
        }
        m => m,
    };
    let mut img = t.img.borrow_mut();
    let all = img.rect();
    let keep = mask_of(img.depth);
    let r = Rect::new(r.x + t.x, r.y + t.y, r.w, r.h);
    let mut line = vec![0u32; r.w.clamp(0, all.w) as usize];
    let mut cover = line.clone();
    for c in &t.clip.0 {
        let Some(p) = c.intersect(&r).and_then(|p| p.intersect(&all)) else {
            continue;
        };
        img.touch(p);
        let n = p.w as usize;
        for y in p.y..p.y + p.h {
            let (ox, oy) = (p.x - r.x, y - r.y);
            src.row(s.0 + ox, s.1 + oy, &mut line[..n]);
            let mut each = false;
            let masked = match mask {
                Mask::None => false,
                Mask::Source(m2, e) => {
                    m2.row(m.0 + ox, m.1 + oy, &mut cover[..n]);
                    each = *e;
                    true
                }
                Mask::Bytes(b, w) => {
                    let at = (oy * w + ox) as usize;
                    for (o, a) in cover[..n].iter_mut().zip(&b[at..]) {
                        *o = (*a as u32) << 24;
                    }
                    true
                }
            };
            let row = img.row(p.x, y, p.w);
            for (i, d) in row.iter_mut().enumerate() {
                let mut s = line[i];
                let mut sa = [s >> 24; 4];
                if masked {
                    let k = cover[i];
                    if each {
                        let a = s >> 24;
                        sa = std::array::from_fn(|j| mul(a, k >> (j * 8) & 0xff));
                        s = (0..4).fold(0, |o, j| {
                            o | mul(s >> (j * 8) & 0xff, k >> (j * 8) & 0xff) << (j * 8)
                        });
                    } else {
                        s = scale(s, k >> 24);
                        sa = [s >> 24; 4];
                    }
                }
                let v = match op {
                    3 if s == 0 && !each => continue,
                    3 if s >> 24 == 255 && !each => s,
                    3 if !each => add(s, scale(format.read(*d), 255 - (s >> 24))),
                    12 => add(s, format.read(*d)),
                    1 if !masked => s,
                    _ => blend(op, s, sa, format.read(*d)),
                };
                *d = format.write(v) & keep;
            }
        }
    }
}

/// Coverage of shapes in a rectangle, a byte a pixel.
pub struct Cover {
    pub r: Rect,
    sum: Vec<f32>,
    pub hard: bool,
}

const SUB: i32 = 8;

impl Cover {
    pub fn new(r: Rect) -> Cover {
        Cover {
            r,
            sum: vec![0.0; (r.w * r.h) as usize],
            hard: false,
        }
    }

    /// Adds what is between two edges, given as functions of y, from
    /// `top` to `bottom`.
    pub fn between(
        &mut self,
        top: f64,
        bottom: f64,
        left: impl Fn(f64) -> f64,
        right: impl Fn(f64) -> f64,
    ) {
        let r = self.r;
        let y0 = (top.floor() as i32).max(r.y);
        let y1 = (bottom.ceil() as i32).min(r.y + r.h);
        for y in y0..y1 {
            let row = ((y - r.y) * r.w) as usize;
            for i in 0..SUB {
                let mid = y as f64 + (i as f64 + 0.5) / SUB as f64;
                if mid < top || mid >= bottom {
                    continue;
                }
                let a = (left(mid) - r.x as f64).clamp(0.0, r.w as f64) as f32;
                let b = (right(mid) - r.x as f64).clamp(0.0, r.w as f64) as f32;
                if b <= a {
                    continue;
                }
                let part = 1.0 / SUB as f32;
                let (first, last) = (a as usize, b as usize);
                let line = &mut self.sum[row..row + r.w as usize];
                if first == last {
                    line[first] += (b - a) * part;
                    continue;
                }
                line[first] += (first as f32 + 1.0 - a) * part;
                line[first + 1..last].iter_mut().for_each(|v| *v += part);
                if last < line.len() {
                    line[last] += (b - last as f32) * part;
                }
            }
        }
    }

    pub fn triangle(&mut self, p: [(f64, f64); 3]) {
        let top = p.iter().map(|p| p.1).fold(f64::MAX, f64::min);
        let bottom = p.iter().map(|p| p.1).fold(f64::MIN, f64::max);
        let crossings = move |y: f64| {
            let (mut a, mut b) = (f64::MAX, f64::MIN);
            for i in 0..3 {
                let (u, v) = (p[i], p[(i + 1) % 3]);
                let (u, v) = if u.1 < v.1 { (u, v) } else { (v, u) };
                if u.1 <= y && y < v.1 {
                    let x = u.0 + (y - u.1) * (v.0 - u.0) / (v.1 - u.1);
                    (a, b) = (a.min(x), b.max(x));
                }
            }
            (a, b)
        };
        self.between(top, bottom, |y| crossings(y).0, |y| crossings(y).1);
    }

    pub fn bytes(&self) -> Vec<u8> {
        let v = |&s: &f32| {
            if self.hard {
                if s >= 0.5 { 255 } else { 0 }
            } else {
                (s.min(1.0) * 255.0 + 0.5) as u8
            }
        };
        self.sum.iter().map(v).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::region::Region;
    use super::*;
    use std::rc::Rc;

    #[test]
    fn blending() {
        assert_eq!(scale(0xffff_ffff, 128), 0x8080_8080);
        assert_eq!(add(0x80ff_0010, 0x9001_0010), 0xffff_0020);
        // Half red over white.
        let s = 0x8080_0000;
        assert_eq!(blend(3, s, [0x80; 4], 0xffff_ffff), 0xffff_7f7f);
        assert_eq!(add(s, scale(0xffff_ffff, 0x7f)), blend(3, s, [0x80; 4], !0));
        assert_eq!(blend(0, s, [0x80; 4], !0), 0);
        // Multiply: with white nothing, with black all.
        assert_eq!(separable(0x30, !0, 0xff12_3456), 0xff12_3456);
        assert_eq!(separable(0x30, 0xff00_0000, 0xff12_3456), 0xff00_0000);
    }

    #[test]
    fn coverage() {
        let mut c = Cover::new(Rect::new(0, 0, 4, 2));
        c.between(0.5, 2.0, |_| 0.5, |_| 3.0);
        assert_eq!(c.bytes(), [64, 128, 128, 0, 128, 255, 255, 0]);
    }

    #[test]
    fn over_a_picture() {
        let img = Image::shared(4, 1, 24);
        let clip = Rc::new(Region::rect(Rect::new(1, 0, 2, 1)));
        let t = Target {
            img: img.clone(),
            x: 0,
            y: 0,
            clip,
        };
        let r = Rect::new(0, 0, 4, 1);
        let red = Source::solid(0xffff_0000);
        let all = (0, 0);
        composite(&t, Format::Rgb, 3, &red, &Mask::None, all, all, r);
        assert_eq!(img.borrow().px, [0, 0xff_0000, 0xff_0000, 0]);
    }
}
