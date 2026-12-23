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

pub struct Canvas<'a> {
    pub w: i32,
    pub h: i32,
    pub px: &'a mut [u32],
    /// Drawing outside this is skipped.
    pub clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(w: i32, h: i32, px: &'a mut [u32]) -> Canvas<'a> {
        Canvas {
            w,
            h,
            px,
            clip: Rect::new(0, 0, w, h),
        }
    }

    fn visible(&self, r: Rect) -> Option<Rect> {
        r.intersect(&self.clip)?
            .intersect(&Rect::new(0, 0, self.w, self.h))
    }

    pub fn fill(&mut self, r: Rect, color: u32) {
        let Some(v) = self.visible(r) else { return };
        for y in v.y..v.y + v.h {
            let row = (y * self.w) as usize;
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
        let rad = rad.min(r.w / 2).min(r.h / 2).max(0);
        if rad == 0 {
            return self.fill(r, color);
        }
        let Some(v) = self.visible(r) else { return };
        let rf = rad as f32;
        for y in v.y..v.y + v.h {
            let ly = y - r.y;
            let row = (y * self.w) as usize;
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
        let Some(v) = self.visible(r) else { return };
        for y in v.y..v.y + v.h {
            let t = ((y - r.y) * 256 / r.h.max(1)) as u32;
            let c = lerp(top, bottom, t);
            let row = (y * self.w) as usize;
            self.px[row + v.x as usize..row + (v.x + v.w) as usize].fill(c);
        }
    }

    /// Copies `src` (`sw` x `sh`, `stride` pixels a row) to (`dx`, `dy`);
    /// `opaque` ignores its alpha (XRGB8888).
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
        let Some(v) = self.visible(Rect::new(dx, dy, sw, sh)) else {
            return;
        };
        for y in v.y..v.y + v.h {
            let srow = ((y - dy) * stride + (v.x - dx)) as usize;
            let drow = (y * self.w + v.x) as usize;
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
        let mut pen = x as f32;
        for c in text.chars() {
            let g = font.glyph(c, px);
            let gx = pen.round() as i32 + g.left;
            let gy = y - g.top;
            if let Some(v) = self.visible(Rect::new(gx, gy, g.w as i32, g.h as i32)) {
                for yy in v.y..v.y + v.h {
                    for xx in v.x..v.x + v.w {
                        let k = g.alpha[((yy - gy) as usize) * g.w + (xx - gx) as usize] as u32;
                        if k > 0 {
                            let p = &mut self.px[(yy * self.w + xx) as usize];
                            *p = over(*p, scale(color, k));
                        }
                    }
                }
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
                    let p = &mut self.px[(y * self.w + x) as usize];
                    *p = over(*p, scale(color, k));
                }
            }
        }
    }

    /// A line `w` pixels wide from (`x0`, `y0`) to (`x1`, `y1`).
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, color: u32) {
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
                    let p = &mut self.px[(y * self.w + x) as usize];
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
