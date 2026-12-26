//! A TrueType rasteriser: enough of the format for DejaVu Sans (`cmap`
//! format 4 and 12, simple and composite `glyf` outlines), drawn with
//! exact area coverage. No hinting and no kerning.

use std::cell::RefCell;
use std::collections::HashMap;

pub struct Font {
    data: Vec<u8>,
    units: f32,
    loca_long: bool,
    glyphs: u16,
    loca: usize,
    glyf: usize,
    hmtx: usize,
    hmetrics: u16,
    cmap: Cmap,
    cache: HashMap<(char, u16), Glyph>,
    /// A pixel font (SegOS's 8x16 bitmap glyphs, scaled by whole
    /// pixels) in place of the outlines; `Some(true)` is its bold.
    pixel: Option<bool>,
}

enum Cmap {
    Format4(usize),
    Format12(usize),
}

/// A rendered glyph: coverage per pixel, placed relative to the pen.
#[derive(Clone)]
pub struct Glyph {
    pub w: usize,
    pub h: usize,
    /// Pixels from the pen to the bitmap's left edge, and from the
    /// baseline up to its top.
    pub left: i32,
    pub top: i32,
    pub advance: f32,
    pub alpha: Vec<u8>,
}

fn u16_at(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2)
        .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}
fn i16_at(d: &[u8], o: usize) -> i16 {
    u16_at(d, o) as i16
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4)
        .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[derive(Clone, Copy)]
struct Pt {
    x: f32,
    y: f32,
    on: bool,
}

impl Font {
    pub fn load(path: &str) -> Option<Font> {
        Font::parse(std::fs::read(path).ok()?)
    }

    /// The font of this name (`DejaVuSans-Bold`), from where a system may
    /// keep it.
    pub fn named(name: &str) -> Option<Font> {
        const PLACES: [&str; 5] = ["truetype/dejavu", "TTF", "dejavu", "truetype", "noto"];
        PLACES
            .iter()
            .find_map(|d| Font::load(&format!("/usr/share/fonts/{d}/{name}.ttf")))
    }

    pub fn parse(data: Vec<u8>) -> Option<Font> {
        let n = u16_at(&data, 4) as usize;
        let mut tables = HashMap::new();
        for i in 0..n {
            let rec = 12 + 16 * i;
            let tag = data.get(rec..rec + 4)?;
            tables.insert(
                [tag[0], tag[1], tag[2], tag[3]],
                u32_at(&data, rec + 8) as usize,
            );
        }
        let t = |name: &[u8; 4]| tables.get(name).copied();
        let head = t(b"head")?;
        let hhea = t(b"hhea")?;
        let units = u16_at(&data, head + 18) as f32;
        let cmap_at = t(b"cmap")?;
        let mut cmap = None;
        for i in 0..u16_at(&data, cmap_at + 2) as usize {
            let rec = cmap_at + 4 + 8 * i;
            let (plat, enc) = (u16_at(&data, rec), u16_at(&data, rec + 2));
            let sub = cmap_at + u32_at(&data, rec + 4) as usize;
            match (plat, enc, u16_at(&data, sub)) {
                (3, 10, 12) | (0, 4, 12) => cmap = Some(Cmap::Format12(sub)),
                (3, 1, 4) | (0, 3, 4) if cmap.is_none() => cmap = Some(Cmap::Format4(sub)),
                _ => {}
            }
        }
        Some(Font {
            units,
            loca_long: i16_at(&data, head + 50) != 0,
            glyphs: u16_at(&data, t(b"maxp")? + 4),
            loca: t(b"loca")?,
            glyf: t(b"glyf")?,
            hmtx: t(b"hmtx")?,
            hmetrics: u16_at(&data, hhea + 34),
            cmap: cmap?,
            data,
            cache: HashMap::new(),
            pixel: None,
        })
    }

    /// The pixel-art font: SegOS's 8x16 console glyphs, grown by whole
    /// pixels so they stay crisp; `bold` doubles each stroke.
    pub fn pixel(bold: bool) -> Font {
        Font {
            data: Vec::new(),
            units: 1.0,
            loca_long: false,
            glyphs: 0,
            loca: 0,
            glyf: 0,
            hmtx: 0,
            hmetrics: 0,
            cmap: Cmap::Format4(0),
            cache: HashMap::new(),
            pixel: Some(bold),
        }
    }

    /// How many screen pixels a font pixel covers at size `px`.
    pub fn dots(&self) -> bool {
        self.pixel.is_some()
    }

    pub fn pixel_scale(px: u16) -> usize {
        (px as usize + 6) / 14
    }

    /// A character the pixel font has no picture of, from DejaVu's fixed
    /// width one: the same width, and no grey pixels either.
    fn other_glyph(c: char, px: u16, bold: bool) -> Option<Glyph> {
        thread_local!(static OTHER: RefCell<Option<Option<Font>>> = const { RefCell::new(None) });
        let has = |c| matches!(c, ' '..='~' | '\u{a0}' | '\u{b7}' | '\u{2010}'..='\u{2015}' | '\u{2018}' | '\u{2019}' | '\u{201c}' | '\u{201d}' | '\u{2022}' | '\u{2026}' | '\u{2212}');
        if has(c) {
            return None;
        }
        let cell = (crate::pixfont::WIDTH * Font::pixel_scale(px).max(1)) as f32;
        OTHER.with_borrow_mut(|f| {
            let load = || Font::named("DejaVuSansMono");
            let f = f.get_or_insert_with(load).as_mut()?;
            if f.glyph_index(c) == 0 {
                return None;
            }
            // Its characters are 0.602 of its size wide.
            let mut g = f.glyph(c, (cell / 0.602) as u16);
            let ink = if bold { 70 } else { 110 };
            for a in &mut g.alpha {
                *a = if *a > ink { 255 } else { 0 };
            }
            g.advance = cell;
            Some(g)
        })
    }

    fn pixel_glyph(c: char, px: u16, bold: bool) -> Glyph {
        let s = Font::pixel_scale(px).max(1);
        // Punctuation the 8x16 font lacks, as its nearest ASCII; an
        // ellipsis is drawn as three dots.
        let c = match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            '\u{00b7}' | '\u{2022}' => '.',
            '\u{00a0}' => ' ',
            c => c,
        };
        let mut dots = [0u8; crate::pixfont::HEIGHT];
        dots[12] = 0b1010_1000;
        let rows = if c == '\u{2026}' {
            &dots
        } else {
            crate::pixfont::glyph(c)
        };
        let (cw, ch) = (crate::pixfont::WIDTH, crate::pixfont::HEIGHT);
        let w = (cw + bold as usize) * s;
        let h = ch * s;
        let mut alpha = vec![0u8; w * h];
        for (ry, bits) in rows.iter().enumerate() {
            let b = *bits as u16;
            let bits = (if bold { b | b >> 1 } else { b }) << 1;
            for rx in 0..cw + bold as usize {
                if bits >> (8 - rx) & 1 == 0 {
                    continue;
                }
                for y in ry * s..(ry + 1) * s {
                    alpha[y * w + rx * s..y * w + (rx + 1) * s].fill(255);
                }
            }
        }
        Glyph {
            w,
            h,
            left: 0,
            // Row 12 sits on the baseline.
            top: 13 * s as i32,
            advance: (cw * s) as f32,
            alpha,
        }
    }

    fn glyph_index(&self, c: char) -> u16 {
        let c = c as u32;
        let d = &self.data;
        match self.cmap {
            Cmap::Format12(s) => {
                for i in 0..u32_at(d, s + 12) as usize {
                    let g = s + 16 + 12 * i;
                    let (start, end) = (u32_at(d, g), u32_at(d, g + 4));
                    if (start..=end).contains(&c) {
                        return (u32_at(d, g + 8) + c - start) as u16;
                    }
                }
                0
            }
            Cmap::Format4(s) => {
                if c > 0xffff {
                    return 0;
                }
                let segs = u16_at(d, s + 6) as usize / 2;
                let ends = s + 14;
                let starts = ends + 2 * segs + 2;
                let deltas = starts + 2 * segs;
                let offsets = deltas + 2 * segs;
                for i in 0..segs {
                    if c > u16_at(d, ends + 2 * i) as u32 {
                        continue;
                    }
                    let start = u16_at(d, starts + 2 * i) as u32;
                    if c < start {
                        return 0;
                    }
                    let delta = u16_at(d, deltas + 2 * i);
                    let ro = u16_at(d, offsets + 2 * i) as usize;
                    if ro == 0 {
                        return (c as u16).wrapping_add(delta);
                    }
                    let at = offsets + 2 * i + ro + 2 * (c - start) as usize;
                    let g = u16_at(d, at);
                    return if g == 0 { 0 } else { g.wrapping_add(delta) };
                }
                0
            }
        }
    }

    fn advance_units(&self, g: u16) -> f32 {
        let i = g.min(self.hmetrics.saturating_sub(1)) as usize;
        u16_at(&self.data, self.hmtx + 4 * i) as f32
    }

    fn glyph_range(&self, g: u16) -> Option<(usize, usize)> {
        if g >= self.glyphs {
            return None;
        }
        let g = g as usize;
        let (a, b) = if self.loca_long {
            (
                u32_at(&self.data, self.loca + 4 * g) as usize,
                u32_at(&self.data, self.loca + 4 * g + 4) as usize,
            )
        } else {
            (
                2 * u16_at(&self.data, self.loca + 2 * g) as usize,
                2 * u16_at(&self.data, self.loca + 2 * g + 2) as usize,
            )
        };
        (b > a).then_some((self.glyf + a, self.glyf + b))
    }

    /// The contours of glyph `g` in font units, transformed by `m`
    /// (a, b, c, d, dx, dy).
    fn outline(&self, g: u16, m: [f32; 6], out: &mut Vec<Vec<Pt>>, depth: u32) {
        let Some((at, end)) = self.glyph_range(g) else {
            return;
        };
        let d = &self.data[..end];
        let contours = i16_at(d, at);
        let tf = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if contours >= 0 {
            let n = contours as usize;
            let ends: Vec<usize> = (0..n)
                .map(|i| u16_at(d, at + 10 + 2 * i) as usize)
                .collect();
            let points = ends.last().map_or(0, |e| e + 1);
            let mut p = at + 10 + 2 * n;
            p += 2 + u16_at(d, p) as usize; // instructions
            let mut flags = Vec::with_capacity(points);
            while flags.len() < points && p < d.len() {
                let f = d[p];
                p += 1;
                flags.push(f);
                if f & 8 != 0 && p < d.len() {
                    let r = d[p];
                    p += 1;
                    for _ in 0..r {
                        flags.push(f);
                    }
                }
            }
            flags.truncate(points);
            let coord = |short: u8, same: u8, p: &mut usize| -> Vec<i32> {
                let mut v = 0i32;
                flags
                    .iter()
                    .map(|&f| {
                        if f & short != 0 {
                            let b = *d.get(*p).unwrap_or(&0) as i32;
                            *p += 1;
                            v += if f & same != 0 { b } else { -b };
                        } else if f & same == 0 {
                            v += i16_at(d, *p) as i32;
                            *p += 2;
                        }
                        v
                    })
                    .collect()
            };
            let xs = coord(2, 16, &mut p);
            let ys = coord(4, 32, &mut p);
            let mut start = 0;
            for &e in &ends {
                let pts = (start..=e.min(points.saturating_sub(1)))
                    .filter(|&i| i < xs.len() && i < ys.len())
                    .map(|i| {
                        let (x, y) = tf(xs[i] as f32, ys[i] as f32);
                        Pt {
                            x,
                            y,
                            on: flags[i] & 1 != 0,
                        }
                    })
                    .collect();
                out.push(pts);
                start = e + 1;
            }
        } else if depth < 8 {
            let mut p = at + 10;
            loop {
                let flags = u16_at(d, p);
                let comp = u16_at(d, p + 2);
                p += 4;
                let (dx, dy) = if flags & 1 != 0 {
                    let v = (i16_at(d, p) as f32, i16_at(d, p + 2) as f32);
                    p += 4;
                    v
                } else {
                    let v = (d[p] as i8 as f32, d[p + 1] as i8 as f32);
                    p += 2;
                    v
                };
                let f2 = |o: usize| i16_at(d, o) as f32 / 16384.0;
                let (a, b, c, dd) = if flags & 8 != 0 {
                    p += 2;
                    (f2(p - 2), 0.0, 0.0, f2(p - 2))
                } else if flags & 0x40 != 0 {
                    p += 4;
                    (f2(p - 4), 0.0, 0.0, f2(p - 2))
                } else if flags & 0x80 != 0 {
                    p += 8;
                    (f2(p - 8), f2(p - 6), f2(p - 4), f2(p - 2))
                } else {
                    (1.0, 0.0, 0.0, 1.0)
                };
                // (Point-matched components, without ARGS_ARE_XY_VALUES,
                // are placed at the origin.)
                let (dx, dy) = if flags & 2 != 0 { (dx, dy) } else { (0.0, 0.0) };
                let sub = [
                    m[0] * a + m[2] * b,
                    m[1] * a + m[3] * b,
                    m[0] * c + m[2] * dd,
                    m[1] * c + m[3] * dd,
                    m[0] * dx + m[2] * dy + m[4],
                    m[1] * dx + m[3] * dy + m[5],
                ];
                self.outline(comp, sub, out, depth + 1);
                if flags & 0x20 == 0 || p >= d.len() {
                    break;
                }
            }
        }
    }

    /// Glyph `c` at `px` pixels per em.
    pub fn glyph(&mut self, c: char, px: u16) -> Glyph {
        if let Some(g) = self.cache.get(&(c, px)) {
            return g.clone();
        }
        if let Some(bold) = self.pixel {
            let g = Font::other_glyph(c, px, bold).unwrap_or(Font::pixel_glyph(c, px, bold));
            self.cache.insert((c, px), g.clone());
            return g;
        }
        let gi = match (self.glyph_index(c), c) {
            // The wide forms of ASCII, which few fonts have.
            (0, '\u{ff01}'..='\u{ff5e}') => self.glyph_index((c as u32 - 0xfee0) as u8 as char),
            (g, _) => g,
        };
        let s = px as f32 / self.units;
        let mut contours = Vec::new();
        // Font units to pixels, y down.
        self.outline(gi, [s, 0.0, 0.0, -s, 0.0, 0.0], &mut contours, 0);
        let advance = self.advance_units(gi) * s;
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in contours.iter().flatten() {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        let g = if x0 > x1 {
            Glyph {
                w: 0,
                h: 0,
                left: 0,
                top: 0,
                advance,
                alpha: Vec::new(),
            }
        } else {
            let (left, top) = (x0.floor() as i32, y0.floor() as i32);
            let w = (x1.ceil() as i32 - left + 1) as usize;
            let h = (y1.ceil() as i32 - top + 1) as usize;
            let mut r = Raster::new(w, h);
            let (ox, oy) = (left as f32, top as f32);
            for c in &contours {
                for (a, b) in flatten(c) {
                    r.line(a.0 - ox, a.1 - oy, b.0 - ox, b.1 - oy);
                }
            }
            Glyph {
                w,
                h,
                left,
                top: -top,
                advance,
                alpha: r.coverage(),
            }
        };
        self.cache.insert((c, px), g.clone());
        g
    }

    /// Width of `text` in pixels at `px`.
    pub fn width(&mut self, text: &str, px: u16) -> i32 {
        text.chars()
            .map(|c| self.glyph(c, px).advance)
            .sum::<f32>()
            .round() as i32
    }
}

/// A contour's quadratic curves as line segments.
fn flatten(c: &[Pt]) -> Vec<((f32, f32), (f32, f32))> {
    let n = c.len();
    if n < 2 {
        return Vec::new();
    }
    // Start from an on-curve point (or the midpoint of two off ones).
    let first_on = c.iter().position(|p| p.on);
    let (start, rot) = match first_on {
        Some(i) => ((c[i].x, c[i].y), i),
        None => (((c[0].x + c[1].x) / 2.0, (c[0].y + c[1].y) / 2.0), 0),
    };
    let mut segs = Vec::new();
    let mut cur = start;
    let mut ctrl: Option<(f32, f32)> = None;
    let quad = |from: (f32, f32), ctl: (f32, f32), to: (f32, f32), segs: &mut Vec<_>| {
        let dd = ((from.0 - 2.0 * ctl.0 + to.0).abs() + (from.1 - 2.0 * ctl.1 + to.1).abs()).sqrt();
        let steps = (dd * 1.5).ceil().clamp(1.0, 16.0) as usize;
        let mut prev = from;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let p = (
                u * u * from.0 + 2.0 * u * t * ctl.0 + t * t * to.0,
                u * u * from.1 + 2.0 * u * t * ctl.1 + t * t * to.1,
            );
            segs.push((prev, p));
            prev = p;
        }
    };
    for k in 1..=n {
        let p = c[(rot + k) % n];
        let pp = (p.x, p.y);
        if p.on {
            match ctrl.take() {
                Some(ctl) => quad(cur, ctl, pp, &mut segs),
                None => segs.push((cur, pp)),
            }
            cur = pp;
        } else if let Some(ctl) = ctrl {
            let mid = ((ctl.0 + pp.0) / 2.0, (ctl.1 + pp.1) / 2.0);
            quad(cur, ctl, mid, &mut segs);
            cur = mid;
            ctrl = Some(pp);
        } else {
            ctrl = Some(pp);
        }
    }
    if first_on.is_none() || cur != start {
        match ctrl {
            Some(ctl) => quad(cur, ctl, start, &mut segs),
            None => segs.push((cur, start)),
        }
    }
    segs
}

/// Signed-area accumulation: each edge adds its coverage to the cells it
/// crosses; a running sum along each row then gives the coverage.
struct Raster {
    w: usize,
    h: usize,
    acc: Vec<f32>,
}

impl Raster {
    fn new(w: usize, h: usize) -> Raster {
        Raster {
            w,
            h,
            acc: vec![0.0; w * h + 4],
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if (y0 - y1).abs() < 1e-6 {
            return;
        }
        let (dir, (x0, y0), (x1, y1)) = if y0 < y1 {
            (1.0, (x0, y0), (x1, y1))
        } else {
            (-1.0, (x1, y1), (x0, y0))
        };
        let dxdy = (x1 - x0) / (y1 - y0);
        let mut x = x0;
        let ystart = y0.max(0.0) as usize;
        if y0 < 0.0 {
            x -= y0 * dxdy;
        }
        let yend = (self.h).min(y1.ceil() as usize);
        for y in ystart..yend {
            let row = y * self.w;
            let dy = ((y + 1) as f32).min(y1) - (y as f32).max(y0);
            let xnext = x + dxdy * dy;
            let d = dy * dir;
            let (xa, xb) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let xa = xa.max(0.0);
            let xb = xb.max(0.0);
            let xaf = xa.floor();
            let xai = xaf as usize;
            let xbc = xb.ceil();
            let xbi = xbc as usize;
            let last = self.acc.len() - 1;
            let cell = move |i: usize| (row + i).min(last);
            if xbi <= xai + 1 {
                let xm = 0.5 * (x + xnext).max(0.0) - xaf;
                let i = cell(xai);
                self.acc[i] += d - d * xm;
                let i = cell(xai + 1);
                self.acc[i] += d * xm;
            } else {
                let s = (xb - xa).recip();
                let x0f = xa - xaf;
                let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                let x1f = xb - xbc + 1.0;
                let am = 0.5 * s * x1f * x1f;
                let i = cell(xai);
                self.acc[i] += d * a0;
                if xbi == xai + 2 {
                    let i = cell(xai + 1);
                    self.acc[i] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - x0f);
                    let i = cell(xai + 1);
                    self.acc[i] += d * (a1 - a0);
                    for xi in xai + 2..xbi - 1 {
                        let i = cell(xi);
                        self.acc[i] += d * s;
                    }
                    let a2 = a1 + (xbi - xai - 3) as f32 * s;
                    let i = cell(xbi - 1);
                    self.acc[i] += d * (1.0 - a2 - am);
                }
                let i = cell(xbi);
                self.acc[i] += d * am;
            }
            x = xnext;
        }
    }

    fn coverage(&self) -> Vec<u8> {
        let mut sum = 0.0f32;
        self.acc[..self.w * self.h]
            .iter()
            .map(|a| {
                sum += a;
                (sum.abs().min(1.0) * 255.0 + 0.5) as u8
            })
            .collect()
    }
}
