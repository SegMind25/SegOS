//! Pictures and the core protocol's drawing. Every depth has one word a
//! pixel here; only the protocol's images are packed.

use super::region::Region;
use crate::gfx::Rect;
use std::cell::RefCell;
use std::rc::Rc;

pub struct Image {
    pub w: i32,
    pub h: i32,
    pub depth: u8,
    pub px: Vec<u32>,
    /// What changed since it was last shown.
    pub dirty: Option<Rect>,
    /// The graphics card's buffer it is of; `px` is then a copy.
    pub card: Option<super::present::Dma>,
}

pub type Pic = Rc<RefCell<Image>>;

impl Image {
    pub fn new(w: i32, h: i32, depth: u8) -> Image {
        Image {
            w,
            h,
            depth,
            px: vec![0; (w.max(0) as usize) * (h.max(0) as usize)],
            dirty: None,
            card: None,
        }
    }
    pub fn shared(w: i32, h: i32, depth: u8) -> Pic {
        Rc::new(RefCell::new(Image::new(w, h, depth)))
    }
    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        self.px[(y * self.w + x) as usize]
    }
    /// A row's pixels from x to x + n, all of them inside.
    pub fn row(&mut self, x: i32, y: i32, n: i32) -> &mut [u32] {
        let at = (y * self.w + x) as usize;
        &mut self.px[at..at + n as usize]
    }
    pub fn touch(&mut self, r: Rect) {
        self.dirty = Some(self.dirty.map_or(r, |d| d.union(&r)));
    }
}

pub fn mask_of(depth: u8) -> u32 {
    if depth >= 32 { !0 } else { (1 << depth) - 1 }
}

/// Where drawing goes: a picture, where the drawable is on it, and the
/// part of the picture that is the drawable's to draw on.
#[derive(Clone)]
pub struct Target {
    pub img: Pic,
    pub x: i32,
    pub y: i32,
    pub clip: Rc<Region>,
}

#[derive(Clone)]
pub enum Fill {
    Solid(u32),
    /// A picture repeated from this point of the drawable.
    Tile(Pic, i32, i32),
    /// Where the picture has ones, the foreground; else the background,
    /// if there is one.
    Stipple(Pic, i32, i32, u32, Option<u32>),
}

/// A graphics context.
#[derive(Clone)]
pub struct Gc {
    pub function: u8,
    pub plane_mask: u32,
    pub fg: u32,
    pub bg: u32,
    pub line_width: i32,
    pub line_style: u8,
    pub cap: u8,
    pub join: u8,
    pub fill_style: u8,
    pub even_odd: bool,
    pub tile: Option<Pic>,
    pub stipple: Option<Pic>,
    pub ts: (i32, i32),
    pub font: u32,
    pub inferiors: bool,
    pub exposures: bool,
    pub clip_origin: (i32, i32),
    pub clip: Option<Region>,
    pub dash_offset: i32,
    pub dashes: Vec<u8>,
    pub arc_pie: bool,
}

impl Gc {
    pub fn new() -> Gc {
        Gc {
            function: 3,
            plane_mask: !0,
            fg: 0,
            bg: 1,
            line_width: 0,
            line_style: 0,
            cap: 1,
            join: 0,
            fill_style: 0,
            even_odd: true,
            tile: None,
            stipple: None,
            ts: (0, 0),
            font: 0,
            inferiors: false,
            exposures: true,
            clip_origin: (0, 0),
            clip: None,
            dash_offset: 0,
            dashes: vec![4, 4],
            arc_pie: true,
        }
    }

    pub fn fill(&self) -> Fill {
        let (x, y) = self.ts;
        match (self.fill_style, &self.tile, &self.stipple) {
            (1, Some(t), _) => Fill::Tile(t.clone(), x, y),
            (2, _, Some(s)) => Fill::Stipple(s.clone(), x, y, self.fg, None),
            (3, _, Some(s)) => Fill::Stipple(s.clone(), x, y, self.fg, Some(self.bg)),
            _ => Fill::Solid(self.fg),
        }
    }

    /// `src` on `dst` by the function and plane mask.
    pub fn mix(&self, dst: u32, src: u32) -> u32 {
        let v = raster(self.function, src, dst);
        (v & self.plane_mask) | (dst & !self.plane_mask)
    }

    fn plain(&self, depth: u8) -> bool {
        let m = mask_of(depth);
        self.function == 3 && self.plane_mask & m == m
    }
}

fn raster(f: u8, s: u32, d: u32) -> u32 {
    match f {
        0 => 0,
        1 => s & d,
        2 => s & !d,
        3 => s,
        4 => !s & d,
        5 => d,
        6 => s ^ d,
        7 => s | d,
        8 => !(s | d),
        9 => !(s ^ d),
        10 => !d,
        11 => s | !d,
        12 => !s,
        13 => !s | d,
        14 => !(s & d),
        _ => !0,
    }
}

impl Target {
    /// All of a picture.
    pub fn whole(img: &Pic) -> Target {
        Target {
            img: img.clone(),
            x: 0,
            y: 0,
            clip: Rc::new(Region::rect(img.borrow().rect())),
        }
    }

    /// The clip, with the context's own.
    pub fn clipped(&self, gc: &Gc) -> Target {
        let mut t = self.clone();
        if let Some(c) = &gc.clip {
            let (x, y) = (self.x + gc.clip_origin.0, self.y + gc.clip_origin.1);
            t.clip = Rc::new(self.clip.intersect(&c.clone().moved(x, y)));
        }
        t
    }

    /// Fills rectangles given in the drawable's coordinates.
    pub fn fill(&self, gc: &Gc, fill: &Fill, rects: &[Rect]) {
        let mut img = self.img.borrow_mut();
        let all = img.rect();
        let keep = mask_of(img.depth);
        let plain = gc.plain(img.depth);
        for r in rects {
            let r = Rect::new(r.x + self.x, r.y + self.y, r.w, r.h);
            for c in &self.clip.0 {
                let Some(r) = c.intersect(&r).and_then(|r| r.intersect(&all)) else {
                    continue;
                };
                img.touch(r);
                for y in r.y..r.y + r.h {
                    match fill {
                        Fill::Solid(v) if plain => img.row(r.x, y, r.w).fill(v & keep),
                        Fill::Solid(v) => {
                            for d in img.row(r.x, y, r.w) {
                                *d = gc.mix(*d, *v) & keep;
                            }
                        }
                        Fill::Tile(t, tx, ty) => {
                            let t = t.borrow();
                            let sy = (y - self.y - ty).rem_euclid(t.h);
                            let mut sx = (r.x - self.x - tx).rem_euclid(t.w);
                            for d in img.row(r.x, y, r.w) {
                                let s = t.px[(sy * t.w + sx) as usize];
                                *d = gc.mix(*d, s) & keep;
                                sx = if sx + 1 == t.w { 0 } else { sx + 1 };
                            }
                        }
                        Fill::Stipple(t, tx, ty, fg, bg) => {
                            let t = t.borrow();
                            let sy = (y - self.y - ty).rem_euclid(t.h);
                            let mut sx = (r.x - self.x - tx).rem_euclid(t.w);
                            for d in img.row(r.x, y, r.w) {
                                if t.px[(sy * t.w + sx) as usize] & 1 != 0 {
                                    *d = gc.mix(*d, *fg) & keep;
                                } else if let Some(bg) = bg {
                                    *d = gc.mix(*d, *bg) & keep;
                                }
                                sx = if sx + 1 == t.w { 0 } else { sx + 1 };
                            }
                        }
                    }
                }
            }
        }
    }

    /// Puts pixels: `src(x, y)` for those of `r` (the drawable's
    /// coordinates, counted from its corner).
    pub fn put(&self, gc: &Gc, r: Rect, src: impl Fn(i32, i32) -> u32) {
        let mut img = self.img.borrow_mut();
        let all = img.rect();
        let keep = mask_of(img.depth);
        let plain = gc.plain(img.depth);
        let r = Rect::new(r.x + self.x, r.y + self.y, r.w, r.h);
        for c in &self.clip.0 {
            let Some(p) = c.intersect(&r).and_then(|p| p.intersect(&all)) else {
                continue;
            };
            img.touch(p);
            for y in p.y..p.y + p.h {
                for (x, d) in (p.x - r.x..).zip(img.row(p.x, y, p.w)) {
                    let s = src(x, y - r.y);
                    *d = if plain { s } else { gc.mix(*d, s) } & keep;
                }
            }
        }
    }

    /// Rows of 32-bit pixels, the way games send whole pictures.
    pub fn put_rows(&self, r: Rect, data: &[u8], stride: usize) {
        let mut img = self.img.borrow_mut();
        let all = img.rect();
        let keep = mask_of(img.depth);
        let r = Rect::new(r.x + self.x, r.y + self.y, r.w, r.h);
        for c in &self.clip.0 {
            let Some(p) = c.intersect(&r).and_then(|p| p.intersect(&all)) else {
                continue;
            };
            img.touch(p);
            for y in p.y..p.y + p.h {
                let at = (y - r.y) as usize * stride + (p.x - r.x) as usize * 4;
                let from = data.get(at..at + p.w as usize * 4).unwrap_or(&[]);
                let row = img.row(p.x, y, p.w);
                for (d, s) in row.iter_mut().zip(from.chunks_exact(4)) {
                    *d = u32::from_le_bytes(s.try_into().unwrap()) & keep;
                }
            }
        }
    }
}

/// Lines, as rectangles to fill.
pub fn lines(gc: &Gc, points: &[(i32, i32)]) -> Vec<Rect> {
    if gc.line_style != 0 {
        return dashed(gc, points, true);
    }
    let mut out = Vec::new();
    if gc.line_width <= 1 {
        for p in points.windows(2) {
            thin(p[0], p[1], &mut out);
        }
        if gc.cap != 0
            && let [.., a, b] = points
            && a == b
        {
            out.push(Rect::new(b.0, b.1, 1, 1));
        }
        return out;
    }
    let half = gc.line_width as f64 / 2.0;
    let mut spans = Region::default();
    let n = points.len();
    let closed = n > 2 && points[0] == points[n - 1];
    for (i, p) in points.windows(2).enumerate() {
        let (a, b) = (at(p[0]), at(p[1]));
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        if len == 0.0 {
            if gc.cap >= 2 {
                blob(gc, a, half, &mut spans);
            }
            continue;
        }
        let (ux, uy) = (dx / len * half, dy / len * half);
        let ends = !closed && (i == 0 || i == n - 2);
        // Projecting caps are the line made longer.
        let (mut a2, mut b2) = (a, b);
        if gc.cap == 3 && ends {
            if i == 0 {
                a2 = (a.0 - ux, a.1 - uy);
            }
            if i == n - 2 {
                b2 = (b.0 + ux, b.1 + uy);
            }
        }
        let quad = [
            (a2.0 - uy, a2.1 + ux),
            (b2.0 - uy, b2.1 + ux),
            (b2.0 + uy, b2.1 - ux),
            (a2.0 + uy, a2.1 - ux),
        ];
        for r in polygon(&quad, false) {
            spans.0.push(r);
        }
        if gc.cap == 2 && ends {
            for (at, first) in [(a, true), (b, false)] {
                if first == (i == 0) || n == 2 {
                    blob(gc, at, half, &mut spans);
                }
            }
        }
        // The corner to the next line.
        let next = points.get(i + 2).copied();
        let next = next.or((closed && i == n - 2).then(|| points[1]));
        if let Some(c) = next {
            corner(gc, a, b, at(c), half, &mut spans);
        }
    }
    unite(spans.0)
}

fn at(p: (i32, i32)) -> (f64, f64) {
    (p.0 as f64, p.1 as f64)
}

fn blob(gc: &Gc, c: (f64, f64), half: f64, out: &mut Region) {
    if gc.cap == 3 {
        let (x, y) = ((c.0 - half).round() as i32, (c.1 - half).round() as i32);
        out.0.push(Rect::new(x, y, gc.line_width, gc.line_width));
        return;
    }
    let ring: Vec<(f64, f64)> = (0..32)
        .map(|i| (i as f64 * std::f64::consts::TAU / 32.0).sin_cos())
        .map(|(s, k)| (c.0 + half * k, c.1 + half * s))
        .collect();
    out.0.extend(polygon(&ring, false));
}

fn corner(gc: &Gc, a: (f64, f64), b: (f64, f64), c: (f64, f64), half: f64, out: &mut Region) {
    if gc.join == 1 {
        let round = Gc {
            cap: 2,
            ..gc.clone()
        };
        return blob(&round, b, half, out);
    }
    let unit = |p: (f64, f64), q: (f64, f64)| {
        let (x, y) = (q.0 - p.0, q.1 - p.1);
        let l = x.hypot(y);
        (l > 0.0).then(|| (x / l, y / l))
    };
    let (Some(u), Some(v)) = (unit(a, b), unit(b, c)) else {
        return;
    };
    let cross = u.0 * v.1 - u.1 * v.0;
    if cross.abs() < 1e-6 {
        return;
    }
    // On the outer side of the turn.
    let s = if cross > 0.0 { half } else { -half };
    let p = (b.0 + u.1 * s, b.1 - u.0 * s);
    let q = (b.0 + v.1 * s, b.1 - v.0 * s);
    let mut shape = vec![b, p];
    let cos = u.0 * v.0 + u.1 * v.1;
    // (A miter ends at 11 degrees.)
    if gc.join == 0 && cos > -0.9816 {
        let k = s * (1.0 - cos) / cross;
        shape.push((p.0 + u.0 * k, p.1 + u.1 * k));
    }
    shape.push(q);
    out.0.extend(polygon(&shape, false));
}

/// One pixel wide, by Bresenham, in runs.
fn thin(a: (i32, i32), b: (i32, i32), out: &mut Vec<Rect>) {
    let (dx, dy) = ((b.0 - a.0).abs(), (b.1 - a.1).abs());
    if dy == 0 {
        out.push(Rect::new(a.0.min(b.0), a.1, dx + 1, 1));
        return;
    }
    if dx == 0 {
        out.push(Rect::new(a.0, a.1.min(b.1), 1, dy + 1));
        return;
    }
    let (sx, sy) = ((b.0 - a.0).signum(), (b.1 - a.1).signum());
    let (mut x, mut y) = a;
    let mut err = dx - dy;
    // (Off the screen by far: not a point at a time for ever.)
    for _ in 0..=dx.max(dy).min(1 << 17) {
        match out.last_mut() {
            Some(r) if r.h == 1 && r.y == y && r.x + r.w == x => r.w += 1,
            _ => out.push(Rect::new(x, y, 1, 1)),
        }
        let e = 2 * err;
        if e > -dy {
            err -= dy;
            x += sx;
        }
        if e < dx {
            err += dx;
            y += sy;
        }
    }
}

/// The dashes that are drawn (`on`) or the gaps.
pub fn dashed(gc: &Gc, points: &[(i32, i32)], on: bool) -> Vec<Rect> {
    let total: i32 = gc.dashes.iter().map(|&d| d as i32).sum();
    if total <= 0 {
        return Vec::new();
    }
    let odd = gc.dashes.len() % 2 == 1;
    let whole = if odd { total * 2 } else { total };
    let mut pos = gc.dash_offset.rem_euclid(whole);
    let state = |pos: i32| {
        let mut left = pos % whole;
        for i in 0.. {
            let d = gc.dashes[i % gc.dashes.len()] as i32;
            if left < d {
                return i % 2 == 0;
            }
            left -= d;
        }
        true
    };
    let mut out = Vec::new();
    let w = gc.line_width.max(1);
    for p in points.windows(2) {
        let mut dots = Vec::new();
        thin(p[0], p[1], &mut dots);
        for r in dots {
            let backwards = p[1].0 < p[0].0 && r.h == 1;
            let upwards = p[1].1 < p[0].1 && r.w == 1;
            for i in 0..r.w.max(r.h) {
                let k = if (backwards && r.w > 1) || (upwards && r.h > 1) {
                    r.w.max(r.h) - 1 - i
                } else {
                    i
                };
                if state(pos) == on {
                    let (x, y) = if r.w >= r.h {
                        (r.x + k, r.y)
                    } else {
                        (r.x, r.y + k)
                    };
                    out.push(Rect::new(x - w / 2, y - w / 2, w, w));
                }
                pos += 1;
            }
        }
    }
    if w > 1 { unite(out) } else { out }
}

/// Rectangles that may overlap, as rows that do not: so that functions
/// such as XOR draw each pixel once.
pub fn unite(rects: Vec<Rect>) -> Vec<Rect> {
    if rects.len() < 2 {
        return rects;
    }
    let mut rows: std::collections::BTreeMap<i32, Vec<(i32, i32)>> = Default::default();
    for r in rects {
        for y in r.y..r.y + r.h.min(1 << 16) {
            rows.entry(y).or_default().push((r.x, r.x + r.w));
        }
    }
    let mut out: Vec<Rect> = Vec::new();
    for (y, mut spans) in rows {
        spans.sort_unstable();
        let mut cur = spans[0];
        let mut emit = |s: (i32, i32)| out.push(Rect::new(s.0, y, s.1 - s.0, 1));
        for s in &spans[1..] {
            if s.0 <= cur.1 {
                cur.1 = cur.1.max(s.1);
            } else {
                emit(cur);
                cur = *s;
            }
        }
        emit(cur);
    }
    out
}

/// A polygon's pixels: those whose middle is inside, as rows.
pub fn polygon(points: &[(f64, f64)], even_odd: bool) -> Vec<Rect> {
    let mut out = Vec::new();
    if points.len() < 3 {
        return out;
    }
    let ys = points.iter().map(|p| p.1);
    let top = ys.clone().fold(f64::MAX, f64::min).max(-40000.0);
    let bottom = ys.fold(f64::MIN, f64::max).min(40000.0);
    let mut cross: Vec<(f64, i32)> = Vec::new();
    for y in (top - 0.5).ceil() as i32..=(bottom - 0.5).floor() as i32 + 1 {
        // The rule puts pixels' middles at whole coordinates.
        let mid = y as f64;
        cross.clear();
        for i in 0..points.len() {
            let (a, b) = (points[i], points[(i + 1) % points.len()]);
            let (lo, hi, dir) = if a.1 < b.1 { (a, b, 1) } else { (b, a, -1) };
            if lo.1 <= mid && mid < hi.1 {
                cross.push((lo.0 + (mid - lo.1) * (hi.0 - lo.0) / (hi.1 - lo.1), dir));
            }
        }
        cross.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut wind = 0;
        for i in 0..cross.len().saturating_sub(1) {
            wind += if even_odd { 1 } else { cross[i].1 };
            let inside = if even_odd { wind % 2 != 0 } else { wind != 0 };
            if inside {
                let (x0, x1) = (cross[i].0.ceil() as i32, cross[i + 1].0.ceil() as i32);
                if x1 > x0 {
                    match out.last_mut() {
                        Some(Rect {
                            x, y: ly, w, h: 1, ..
                        }) if *ly == y && *x + *w == x0 => *w += x1 - x0,
                        _ => out.push(Rect::new(x0, y, x1 - x0, 1)),
                    }
                }
            }
        }
    }
    out
}

/// Points on an arc: angles in 64ths of a degree from three o'clock,
/// counterclockwise.
pub fn arc_points(x: i32, y: i32, w: i32, h: i32, a1: i32, a2: i32) -> Vec<(f64, f64)> {
    let a2 = a2.clamp(-360 * 64, 360 * 64);
    let (rx, ry) = (w as f64 / 2.0, h as f64 / 2.0);
    let (cx, cy) = (x as f64 + rx, y as f64 + ry);
    let n = ((rx.max(ry) * (a2.abs() as f64 / 64.0).to_radians() / 2.0) as usize).clamp(8, 720);
    (0..=n)
        .map(|i| {
            let a = (a1 as f64 + a2 as f64 * i as f64 / n as f64) / 64.0;
            let (s, c) = a.to_radians().sin_cos();
            (cx + rx * c, cy - ry * s)
        })
        .collect()
}
