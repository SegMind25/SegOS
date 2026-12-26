//! Drawing into 32-bit pixel buffers (0xAARRGGBB, premultiplied alpha as
//! Wayland's ARGB8888 is): rectangles with rounded corners, gradients,
//! images and text.

use crate::font::Font;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
    /// The smallest one with both in it; an empty one adds nothing.
    pub fn union(&self, o: &Rect) -> Rect {
        if self.w <= 0 || self.h <= 0 {
            return *o;
        }
        if o.w <= 0 || o.h <= 0 {
            return *self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        let right = (self.x + self.w).max(o.x + o.w);
        let bottom = (self.y + self.h).max(o.y + o.h);
        Rect::new(x, y, right - x, bottom - y)
    }
    pub fn grow(&self, d: i32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2 * d, self.h + 2 * d)
    }
}

/// An opaque colour, or one with `alpha` (0..255), premultiplied.
pub const fn rgb(c: u32) -> u32 {
    0xff00_0000 | c
}
pub const fn rgba(c: u32, alpha: u8) -> u32 {
    let a = alpha as u32;
    let r = (c >> 16 & 0xff) * a / 255;
    let g = (c >> 8 & 0xff) * a / 255;
    let b = (c & 0xff) * a / 255;
    a << 24 | r << 16 | g << 8 | b
}

/// `src` over `dst`, both premultiplied.
#[inline]
pub fn over(dst: u32, src: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src;
    }
    if a == 0 {
        return dst;
    }
    let inv = 255 - a;
    let mix = |s: u32| -> u32 {
        let d = dst >> s & 0xff;
        let v = (src >> s & 0xff) + (d * inv + 127) / 255;
        v.min(255) << s
    };
    mix(24) | mix(16) | mix(8) | mix(0)
}

/// `color` scaled by coverage `k` (0..255).
#[inline]
fn scale(color: u32, k: u32) -> u32 {
    let ch = |s: u32| ((color >> s & 0xff) * k / 255) << s;
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// `v` of a program's pixels in the screen's, of which there are `k` to one.
pub fn dev(v: i32, k: f32) -> i32 {
    if k == 1.0 {
        v
    } else {
        (v as f32 * k).round() as i32
    }
}

pub struct Canvas<'a> {
    pub w: i32,
    pub h: i32,
    pub px: &'a mut [u32],
    /// Drawing outside this is skipped.
    pub clip: Rect,
    /// Pixels in `px` for one of those that all is measured in.
    k: f32,
    /// How many `px` has in a row, and rows.
    size: (i32, i32),
}

impl<'a> Canvas<'a> {
    pub fn new(w: i32, h: i32, px: &'a mut [u32]) -> Canvas<'a> {
        Canvas::scaled(w, h, 1.0, px)
    }

    /// One with `k` times as many pixels both ways (see sharp.rs): what is
    /// drawn has the same size, and finer edges.
    pub fn scaled(w: i32, h: i32, k: f32, px: &'a mut [u32]) -> Canvas<'a> {
        Canvas {
            w,
            h,
            px,
            clip: Rect::new(0, 0, w, h),
            k,
            size: (dev(w, k), dev(h, k)),
        }
    }

    /// `r` in the pixels there are: neighbours stay neighbours, and what is
    /// thin does not vanish.
    fn dev(&self, r: Rect) -> Rect {
        if self.k == 1.0 {
            return r;
        }
        let (x, y) = (dev(r.x, self.k), dev(r.y, self.k));
        let long = |from: i32, at: i32, n: i32| {
            let l = dev(from + n, self.k) - at;
            if n > 0 { l.max(1) } else { l }
        };
        Rect::new(x, y, long(r.x, x, r.w), long(r.y, y, r.h))
    }

    /// The part of `r` (in the pixels there are) that is drawn.
    fn visible(&self, r: Rect) -> Option<Rect> {
        r.intersect(&self.dev(self.clip))?
            .intersect(&Rect::new(0, 0, self.size.0, self.size.1))
    }

    pub fn fill(&mut self, r: Rect, color: u32) {
        self.fill_dev(self.dev(r), color);
    }

    fn fill_dev(&mut self, r: Rect, color: u32) {
        let Some(v) = self.visible(r) else { return };
        for y in v.y..v.y + v.h {
            let row = (y * self.size.0) as usize;
            let line = &mut self.px[row + v.x as usize..row + (v.x + v.w) as usize];
            if color >> 24 == 255 {
                line.fill(color);
            } else {
                for p in line {
                    *p = over(*p, color);
                }
            }
        }
    }

    /// A rectangle with corners of radius `rad`, anti-aliased.
    pub fn round_rect(&mut self, r: Rect, rad: i32, color: u32) {
        let r = self.dev(r);
        let rad = dev(rad, self.k).min(r.w / 2).min(r.h / 2).max(0);
        if rad == 0 {
            return self.fill_dev(r, color);
        }
        let Some(v) = self.visible(r) else { return };
        let rf = rad as f32;
        for y in v.y..v.y + v.h {
            let ly = y - r.y;
            let row = (y * self.size.0) as usize;
            // Distance into the corner zone, for rows in the top or bottom band.
            let cy = if ly < rad {
                Some(rf - ly as f32 - 0.5)
            } else if ly >= r.h - rad {
                Some(ly as f32 + 0.5 - (r.h - rad) as f32)
            } else {
                None
            };
            for x in v.x..v.x + v.w {
                let lx = x - r.x;
                let k = match cy {
                    Some(dy) if lx < rad || lx >= r.w - rad => {
                        let dx = if lx < rad {
                            rf - lx as f32 - 0.5
                        } else {
                            lx as f32 + 0.5 - (r.w - rad) as f32
                        };
                        let d = (dx * dx + dy * dy).sqrt();
                        ((rf - d + 0.5).clamp(0.0, 1.0) * 255.0) as u32
                    }
                    _ => 255,
                };
                if k > 0 {
                    let p = &mut self.px[row + x as usize];
                    *p = over(*p, scale(color, k));
                }
            }
        }
    }

    /// A soft shadow around `r` (drawn under a window).
    pub fn shadow(&mut self, r: Rect, size: i32, strength: u8) {
        for i in (1..=size).rev() {
            let a = (strength as i32 * (size - i + 1) / (size * size / 2).max(1)).clamp(0, 255);
            self.round_rect(r.grow(i), 8 + i, rgba(0, a as u8));
        }
    }

    /// A vertical gradient from `top` to `bottom` (opaque colours).
    pub fn vgradient(&mut self, r: Rect, top: u32, bottom: u32) {
        let r = self.dev(r);
        let Some(v) = self.visible(r) else { return };
        for y in v.y..v.y + v.h {
            let t = ((y - r.y) * 256 / r.h.max(1)) as u32;
            let c = lerp(top, bottom, t);
            let row = (y * self.size.0) as usize;
            self.px[row + v.x as usize..row + (v.x + v.w) as usize].fill(c);
        }
    }

    /// Copies `src` (`sw` x `sh`, `stride` pixels a row) to (`dx`, `dy`);
    /// `opaque` ignores its alpha (XRGB8888). Its pixels are the screen's.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(
        &mut self,
        src: &[u32],
        sw: i32,
        sh: i32,
        stride: i32,
        dx: i32,
        dy: i32,
        opaque: bool,
    ) {
        let (dx, dy) = (dev(dx, self.k), dev(dy, self.k));
        let Some(v) = self.visible(Rect::new(dx, dy, sw, sh)) else {
            return;
        };
        for y in v.y..v.y + v.h {
            let srow = ((y - dy) * stride + (v.x - dx)) as usize;
            let drow = (y * self.size.0 + v.x) as usize;
            let (s, d) = (
                &src[srow..srow + v.w as usize],
                &mut self.px[drow..drow + v.w as usize],
            );
            if opaque {
                for (dp, sp) in d.iter_mut().zip(s) {
                    *dp = sp | 0xff00_0000;
                }
            } else {
                for (dp, sp) in d.iter_mut().zip(s) {
                    *dp = over(*dp, *sp);
                }
            }
        }
    }

    /// A picture of `sw` x `sh` pixels as large as `r`.
    pub fn stretch(&mut self, src: &[u32], sw: i32, sh: i32, r: Rect) {
        let r = self.dev(r);
        let Some(v) = self.visible(r) else { return };
        let from = |i: i32, n: i32, of: i32| (i as i64 * of as i64 / n as i64) as i32;
        for y in v.y..v.y + v.h {
            let row = from(y - r.y, r.h, sh) * sw;
            for x in v.x..v.x + v.w {
                let p = &mut self.px[(y * self.size.0 + x) as usize];
                *p = over(*p, src[(row + from(x - r.x, r.w, sw)) as usize]);
            }
        }
    }

    /// Draws `text` with its baseline at `y`, starting at `x`; returns the
    /// pen position after it.
    pub fn text(
        &mut self,
        font: &mut Font,
        px: u16,
        x: i32,
        y: i32,
        text: &str,
        color: u32,
    ) -> i32 {
        if self.k != 1.0 && font.dots() {
            return self.dots(font, px, x, y, text, color);
        }
        let (mut pen, y) = (x as f32 * self.k, dev(y, self.k));
        let px = dev(px as i32, self.k) as u16;
        for c in text.chars() {
            let g = font.glyph(c, px);
            let gx = pen.round() as i32 + g.left;
            let gy = y - g.top;
            if let Some(v) = self.visible(Rect::new(gx, gy, g.w as i32, g.h as i32)) {
                for yy in v.y..v.y + v.h {
                    for xx in v.x..v.x + v.w {
                        let k = g.alpha[((yy - gy) as usize) * g.w + (xx - gx) as usize] as u32;
                        if k > 0 {
                            let p = &mut self.px[(yy * self.size.0 + xx) as usize];
                            *p = over(*p, scale(color, k));
                        }
                    }
                }
            }
            pen += g.advance;
        }
        (pen / self.k).round() as i32
    }

    /// Text of the pixel theme's font, each of its dots enlarged.
    fn dots(&mut self, font: &mut Font, px: u16, x: i32, y: i32, text: &str, color: u32) -> i32 {
        let mut pen = x as f32;
        for c in text.chars() {
            let g = font.glyph(c, px);
            let (gx, gy) = (pen.round() as i32 + g.left, y - g.top);
            for (i, &a) in g.alpha.iter().enumerate().filter(|(_, a)| **a > 0) {
                let (dx, dy) = ((i % g.w) as i32, (i / g.w) as i32);
                self.fill(Rect::new(gx + dx, gy + dy, 1, 1), scale(color, a as u32));
            }
            pen += g.advance;
        }
        pen.round() as i32
    }

    /// `text` cut to `max` pixels, with an ellipsis if it did not fit.
    #[allow(clippy::too_many_arguments)]
    pub fn text_fit(
        &mut self,
        font: &mut Font,
        px: u16,
        x: i32,
        y: i32,
        text: &str,
        max: i32,
        color: u32,
    ) {
        if font.width(text, px) <= max {
            self.text(font, px, x, y, text, color);
            return;
        }
        let dots = font.width("…", px);
        let mut s = String::new();
        for c in text.chars() {
            s.push(c);
            if font.width(&s, px) + dots > max {
                s.pop();
                break;
            }
        }
        s.push('…');
        self.text(font, px, x, y, &s, color);
    }

    /// A filled circle of radius `r` centred on (`cx`, `cy`).
    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        let (cx, cy, r) = (cx * self.k, cy * self.k, r * self.k);
        let b = Rect::new(
            (cx - r) as i32 - 1,
            (cy - r) as i32 - 1,
            (2.0 * r) as i32 + 3,
            (2.0 * r) as i32 + 3,
        );
        let Some(v) = self.visible(b) else { return };
        for y in v.y..v.y + v.h {
            for x in v.x..v.x + v.w {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let k = ((r - d + 0.5).clamp(0.0, 1.0) * 255.0) as u32;
                if k > 0 {
                    let p = &mut self.px[(y * self.size.0 + x) as usize];
                    *p = over(*p, scale(color, k));
                }
            }
        }
    }

    /// A line `w` pixels wide from (`x0`, `y0`) to (`x1`, `y1`).
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, color: u32) {
        let [x0, y0, x1, y1, w] = [x0, y0, x1, y1, w].map(|v| v * self.k);
        let b = Rect::new(
            x0.min(x1) as i32 - w as i32 - 1,
            y0.min(y1) as i32 - w as i32 - 1,
            (x0 - x1).abs() as i32 + 2 * w as i32 + 3,
            (y0 - y1).abs() as i32 + 2 * w as i32 + 3,
        );
        let Some(v) = self.visible(b) else { return };
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for y in v.y..v.y + v.h {
            for x in v.x..v.x + v.w {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0);
                let (qx, qy) = (x0 + t * dx, y0 + t * dy);
                let d = ((px - qx).powi(2) + (py - qy).powi(2)).sqrt();
                let k = ((w / 2.0 - d + 0.5).clamp(0.0, 1.0) * 255.0) as u32;
                if k > 0 {
                    let p = &mut self.px[(y * self.size.0 + x) as usize];
                    *p = over(*p, scale(color, k));
                }
            }
        }
    }
}

/// Between two opaque colours, `t` in 0..=256.
pub fn lerp(a: u32, b: u32, t: u32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = ((a >> s & 0xff) as i32, (b >> s & 0xff) as i32);
        ((x + (y - x) * t as i32 / 256) as u32 & 0xff) << s
    };
    0xff00_0000 | ch(16) | ch(8) | ch(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enlarged_it_has_the_same_shape() {
        let (w, h, k) = (40, 20, 1.5);
        let mut px = vec![0; (dev(w, k) * dev(h, k)) as usize];
        let mut c = Canvas::scaled(w, h, k, &mut px);
        // Two that touch leave no gap and do not overlap.
        c.fill(Rect::new(0, 0, 13, 20), rgb(1));
        c.fill(Rect::new(13, 0, 27, 20), rgb(2));
        c.fill(Rect::new(0, 7, 40, 1), rgb(3));
        assert!(px.iter().all(|p| *p != 0));
        assert_eq!((px[19], px[20]), (rgb(1), rgb(2)));
        let thin = px.iter().filter(|p| **p == rgb(3)).count();
        assert!(thin == 60 || thin == 120);
    }

    #[test]
    fn nothing_is_drawn_outside() {
        for k in [0.75, 1.0, 1.25, 1.7, 3.0] {
            let mut px = vec![0; (dev(31, k) * dev(17, k)) as usize];
            let mut c = Canvas::scaled(31, 17, k, &mut px);
            c.round_rect(Rect::new(-5, -5, 60, 60), 9, rgb(9));
            c.circle(30.0, 16.0, 12.0, rgb(9));
            c.line(-9.0, 3.0, 50.0, 40.0, 3.0, rgb(9));
            c.stretch(&[rgb(5); 6], 3, 2, Rect::new(20, 9, 30, 30));
            c.text(&mut Font::pixel(false), 13, 25, 12, "Wg", rgb(9));
            assert!(px[0] != 0);
        }
    }
}
