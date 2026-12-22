//! How the shell is drawn: window frames, the panel and the launcher
//! menu, in the current theme's style (smooth, or pixel art with bevels
//! and hard shadows).

use crate::desk::*;
use crate::font::Font;
use crate::gfx::{Canvas, Rect, over, rgb, rgba};
use crate::shell::{MENU_FOOT, MENU_HEAD, PANEL};
use crate::theme::{P_INK, P_SLATE, P_WHITE, Theme};

/// The size of one art pixel in the pixel theme's frames.
const P: i32 = 2;

/// A colour for an app's icon, from its name.
pub fn tint(t: &Theme, name: &str) -> u32 {
    let h = name
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    t.icons[(h % t.icons.len() as u32) as usize]
}

fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map_or("?".into(), |c| c.to_uppercase().to_string())
}

/// `c` lighter (towards white) by `k`/255.
fn lighten(c: u32, k: u32) -> u32 {
    let ch = |s: u32| {
        let v = c >> s & 0xff;
        (v + (255 - v) * k / 255) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// `c` darker by `k`/255.
fn darken(c: u32, k: u32) -> u32 {
    let ch = |s: u32| ((c >> s & 0xff) * (255 - k) / 255) << s;
    ch(16) | ch(8) | ch(0)
}

/// A rectangle's outline, `w` pixels thick.
pub fn outline(cv: &mut Canvas, r: Rect, w: i32, color: u32) {
    cv.fill(Rect::new(r.x, r.y, r.w, w), color);
    cv.fill(Rect::new(r.x, r.y + r.h - w, r.w, w), color);
    cv.fill(Rect::new(r.x, r.y, w, r.h), color);
    cv.fill(Rect::new(r.x + r.w - w, r.y, w, r.h), color);
}

/// A pixel-art box: a flat face with a light edge at the top left and a
/// dark one at the bottom right (the other way round when `sunken`).
pub fn bevel(cv: &mut Canvas, r: Rect, face: u32, sunken: bool) {
    let (hi, lo) = (rgb(lighten(face, 90)), rgb(darken(face, 110)));
    let (a, b) = if sunken { (lo, hi) } else { (hi, lo) };
    cv.fill(r, rgb(face));
    cv.fill(Rect::new(r.x, r.y, r.w, P), a);
    cv.fill(Rect::new(r.x, r.y, P, r.h), a);
    cv.fill(Rect::new(r.x, r.y + r.h - P, r.w, P), b);
    cv.fill(Rect::new(r.x + r.w - P, r.y, P, r.h), b);
}

/// A square icon with an initial, for a program called `name`.
pub fn icon(cv: &mut Canvas, t: &Theme, f: &mut Font, cx: i32, cy: i32, size: i32, name: &str) {
    let ini = initial(name);
    let px = if t.pixel {
        13
    } else {
        (size as u16 * 2 / 3).max(10)
    };
    if t.pixel {
        let r = Rect::new(cx - size / 2, cy - size / 2, size, size);
        outline(cv, r.grow(P), P, rgb(P_INK));
        bevel(cv, r, tint(t, name), false);
        let iw = f.width(&ini, px);
        cv.text(f, px, cx - iw / 2 + 1, cy + 7, &ini, rgb(P_WHITE));
    } else {
        cv.circle(cx as f32, cy as f32, size as f32 / 2.0, rgb(tint(t, name)));
        let iw = f.width(&ini, px);
        cv.text(
            f,
            px,
            cx - iw / 2,
            cy + px as i32 * 5 / 14,
            &ini,
            rgb(0xff_ff_ff),
        );
    }
}

/// The SegOS mark: a ring with a slash of light, smooth or in pixels.
pub fn mark(cv: &mut Canvas, t: &Theme, cx: i32, cy: i32, behind: u32) {
    if t.pixel {
        // An 11x11 pixel ring, each art pixel 3 screen pixels.
        let k = 3;
        for gy in 0..11 {
            for gx in 0..11 {
                let (dx, dy) = (gx as f32 - 5.0, gy as f32 - 5.0);
                let d = (dx * dx + dy * dy).sqrt();
                let slash = gx + gy == 10 || gx + gy == 11;
                let col = if (3.6..=5.6).contains(&d) && !slash {
                    Some(t.accent)
                } else if d <= 1.5 {
                    Some(P_WHITE)
                } else {
                    None
                };
                if let Some(c) = col {
                    cv.fill(Rect::new(cx - 16 + gx * k, cy - 16 + gy * k, k, k), rgb(c));
                }
            }
        }
        return;
    }
    let (fx, fy) = (cx as f32, cy as f32);
    cv.circle(fx, fy, 13.0, rgb(t.accent));
    cv.circle(fx, fy, 8.5, rgb(behind));
    cv.circle(fx, fy, 4.0, rgb(0xff_ff_ff));
    cv.line(fx - 10.0, fy + 10.0, fx + 10.0, fy - 10.0, 2.4, rgb(behind));
}

/// A title bar button's sign: 0 minimize, 1 maximize, 2 close.
fn sign(cv: &mut Canvas, pixel: bool, which: u8, cx: f32, cy: f32, ink: u32) {
    if pixel {
        let (x, y) = (cx as i32, cy as i32);
        match which {
            0 => cv.fill(Rect::new(x - 5, y + 2, 10, P), ink),
            1 => outline(cv, Rect::new(x - 5, y - 5, 10, 10), P, ink),
            _ => {
                for i in 0..5 {
                    cv.fill(Rect::new(x - 5 + 2 * i, y - 5 + 2 * i, P, P), ink);
                    cv.fill(Rect::new(x + 3 - 2 * i, y - 5 + 2 * i, P, P), ink);
                }
            }
        }
        return;
    }
    match which {
        0 => cv.line(cx - 5.0, cy + 3.0, cx + 5.0, cy + 3.0, 1.6, ink),
        1 => {
            cv.line(cx - 5.0, cy + 2.5, cx, cy - 3.0, 1.6, ink);
            cv.line(cx, cy - 3.0, cx + 5.0, cy + 2.5, 1.6, ink);
        }
        _ => {
            cv.line(cx - 4.5, cy - 4.5, cx + 4.5, cy + 4.5, 1.6, ink);
            cv.line(cx + 4.5, cy - 4.5, cx - 4.5, cy + 4.5, 1.6, ink);
        }
    }
}

impl Desk {
    pub(crate) fn draw_window(
        &self,
        cv: &mut Canvas,
        i: usize,
        _font: Option<&mut Font>,
        bold: Option<&mut Font>,
    ) {
        let t = self.theme;
        let win = &self.wins[i];
        let Some(s) = self.surface(win.key) else {
            return;
        };
        let g = s.geo();
        let active = self.focus == Some(win.key);
        let Some((bar, close, max, min)) = self.title_rects(i) else {
            if !matches!(s.geometry, Some(g) if g.x > 0 || g.y > 0) {
                if t.pixel {
                    cv.fill(Rect::new(win.x + 6, win.y + 6, g.w, g.h), rgba(0, 110));
                } else {
                    cv.shadow(Rect::new(win.x, win.y, g.w, g.h), 10, 90);
                }
            }
            self.draw_tree(cv, win.key);
            return;
        };
        let frame = Rect::new(bar.x, bar.y, bar.w, bar.h + g.h);
        let (top, bottom) = if active { t.title } else { t.title_idle };
        if t.pixel {
            // A hard shadow, a dark outline and a bevelled bar.
            let sh = if active { 8 } else { 5 };
            cv.fill(
                Rect::new(frame.x + sh, frame.y + sh, frame.w + P, frame.h + P),
                rgba(0, 110),
            );
            outline(cv, frame.grow(P), P, rgb(P_INK));
            bevel(cv, bar, top, false);
            cv.fill(Rect::new(bar.x, bar.y + bar.h - P, bar.w, P), rgb(P_INK));
            if active {
                // Grip stripes either side of the title, as on old desktops.
                for k in 0..4 {
                    let y = bar.y + 9 + k * 4;
                    cv.fill(Rect::new(bar.x + 8, y, bar.w - 3 * 30 - 16, P), rgb(bottom));
                }
            }
        } else {
            cv.shadow(
                frame,
                if active { 14 } else { 8 },
                if active { 120 } else { 80 },
            );
            cv.round_rect(frame.grow(1), t.radius, rgba(0x00_00_00, 90));
            let mut c = Canvas::new(cv.w, cv.h, cv.px);
            c.clip = Rect::new(bar.x, bar.y, bar.w, bar.h + 8);
            c.round_rect(
                Rect::new(bar.x, bar.y, bar.w, bar.h + 8),
                t.radius,
                rgb(top),
            );
            c.clip = Rect::new(bar.x, bar.y + bar.h / 2, bar.w, bar.h / 2);
            c.vgradient(
                Rect::new(bar.x, bar.y + bar.h / 2, bar.w, bar.h / 2),
                top,
                bottom,
            );
            if active {
                cv.fill(Rect::new(bar.x + 8, bar.y, bar.w - 16, 2), rgb(t.accent));
            }
        }
        // The title, centred in the space left of the buttons.
        if let Some(f) = bold {
            let title = if s.title.is_empty() {
                "Window"
            } else {
                s.title.as_str()
            };
            let room = bar.w - 3 * 30 - 24;
            let tw = f.width(title, 13).min(room);
            let tx = bar.x + ((bar.w - 90 - tw) / 2).max(12);
            let col = rgb(if active {
                t.title_text
            } else {
                t.title_text_idle
            });
            if t.pixel && active {
                // A plate behind the title, over the stripes.
                cv.fill(Rect::new(tx - 8, bar.y + 4, tw + 16, bar.h - 8), rgb(top));
            }
            let base = if t.pixel { bar.y + 23 } else { bar.y + 21 };
            cv.text_fit(f, 13, tx, base, title, room, col);
        }
        for (r, which) in [(min, 0u8), (max, 1), (close, 2)] {
            let hover = match self.hover {
                Hover::Close(k) if which == 2 => k == win.key,
                Hover::Maximize(k) if which == 1 => k == win.key,
                Hover::Minimize(k) if which == 0 => k == win.key,
                _ => false,
            };
            let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
            let ink = rgb(if active || hover {
                t.title_text
            } else {
                t.title_text_idle
            });
            if t.pixel {
                let b = Rect::new(cx as i32 - 10, cy as i32 - 10, 20, 20);
                let face = if hover && which == 2 {
                    t.close
                } else if hover {
                    t.accent
                } else {
                    bottom
                };
                outline(cv, b.grow(P), P, rgb(P_INK));
                bevel(cv, b, face, false);
            } else if hover {
                let col = if which == 2 {
                    rgb(t.close)
                } else {
                    rgba(0xff_ff_ff, 40)
                };
                cv.circle(cx, cy, 11.0, col);
            }
            sign(cv, t.pixel, which, cx, cy, ink);
        }
        // The content's backdrop, for clients slow to draw.
        cv.fill(Rect::new(win.x, win.y, g.w, g.h), rgb(t.content));
        self.draw_tree(cv, win.key);
    }

    pub(crate) fn draw_panel(
        &self,
        cv: &mut Canvas,
        font: Option<&mut Font>,
        bold: Option<&mut Font>,
    ) {
        let t = self.theme;
        let y = self.h - PANEL;
        if t.pixel {
            cv.fill(Rect::new(0, y, self.w, PANEL), rgb(t.panel));
            cv.fill(Rect::new(0, y, self.w, P), rgb(P_INK));
            cv.fill(Rect::new(0, y + P, self.w, P), rgb(P_SLATE));
        } else {
            cv.fill(Rect::new(0, y, self.w, PANEL), rgba(t.panel, t.panel_alpha));
            cv.fill(Rect::new(0, y, self.w, 1), rgba(0xff_ff_ff, 22));
        }
        // The launcher.
        let lr = Rect::new(4, y + 4, PANEL - 8, PANEL - 8);
        let lit = self.menu_open || self.hover == Hover::Launcher;
        if t.pixel {
            if lit {
                bevel(
                    cv,
                    Rect::new(lr.x, lr.y + 2, lr.w, lr.h - 2),
                    t.panel,
                    self.menu_open,
                );
            }
        } else if lit {
            cv.round_rect(
                lr,
                8,
                rgba(0xff_ff_ff, if self.menu_open { 40 } else { 24 }),
            );
        }
        mark(
            cv,
            t,
            lr.x + lr.w / 2,
            lr.y + lr.h / 2 + if t.pixel { 1 } else { 0 },
            t.panel,
        );
        // One button per window.
        let mut font = font;
        for (wi, r) in self.task_rects() {
            let win = &self.wins[wi];
            let Some(s) = self.surface(win.key) else {
                continue;
            };
            let active = self.focus == Some(win.key) && !win.minimized;
            let hover = self.hover == Hover::Task(wi);
            if t.pixel {
                let r = Rect::new(r.x, r.y + 2, r.w, r.h - 2);
                if active {
                    bevel(cv, r, darken(t.panel, 60), true);
                    cv.fill(
                        Rect::new(r.x + 6, r.y + r.h - 6, r.w - 12, P),
                        rgb(t.accent),
                    );
                } else if hover {
                    bevel(cv, r, lighten(t.panel, 30), false);
                } else if !win.minimized {
                    bevel(cv, r, t.panel, false);
                }
            } else if active {
                cv.round_rect(r, 6, rgba(0xff_ff_ff, 34));
                cv.fill(
                    Rect::new(r.x + 6, r.y + r.h - 3, r.w - 12, 3),
                    rgb(t.accent),
                );
            } else if hover {
                cv.round_rect(r, 6, rgba(0xff_ff_ff, 20));
            } else if !win.minimized {
                cv.fill(
                    Rect::new(r.x + r.w / 2 - 8, r.y + r.h - 3, 16, 3),
                    rgba(0xff_ff_ff, 90),
                );
            }
            let name = if s.app_id.is_empty() {
                &s.title
            } else {
                &s.app_id
            };
            if let Some(f) = font.as_deref_mut() {
                icon(cv, t, f, r.x + 18, r.y + r.h / 2 + 1, 22, name);
                let title = if s.title.is_empty() {
                    "Window"
                } else {
                    s.title.as_str()
                };
                let col = rgb(if win.minimized { t.dim } else { t.text });
                let base = r.y + r.h / 2 + if t.pixel { 6 } else { 5 };
                cv.text_fit(f, 12, r.x + 36, base, title, r.w - 44, col);
            }
        }
        // The clock.
        let (hh, mm, date) = crate::shell::clock();
        if let Some(f) = bold {
            let s = format!("{hh:02}:{mm:02}");
            let tw = f.width(&s, 15);
            cv.text(f, 15, self.w - 64 - tw / 2, y + 22, &s, rgb(t.text));
        }
        if let Some(f) = font {
            let dw = f.width(&date, 10);
            cv.text(f, 10, self.w - 64 - dw / 2, y + 39, &date, rgb(t.dim));
        }
    }

    pub(crate) fn draw_menu(
        &self,
        cv: &mut Canvas,
        font: Option<&mut Font>,
        bold: Option<&mut Font>,
    ) {
        let t = self.theme;
        let m = self.menu_rect();
        if t.pixel {
            cv.fill(Rect::new(m.x + 8, m.y + 8, m.w, m.h), rgba(0, 110));
            outline(cv, m.grow(P), P, rgb(P_INK));
            bevel(cv, m, t.menu, false);
            let head = Rect::new(m.x + P, m.y + P, m.w - 2 * P, MENU_HEAD - 12);
            bevel(cv, head, t.title.0, false);
        } else {
            cv.shadow(m, 16, 140);
            cv.round_rect(m, t.radius + 3, rgba(t.menu, 248));
            cv.round_rect(
                Rect::new(m.x, m.y, m.w, MENU_HEAD - 8),
                t.radius + 3,
                rgba(t.accent, 40),
            );
            cv.fill(
                Rect::new(m.x, m.y + MENU_HEAD - 20, m.w, 12),
                rgba(t.menu, 248),
            );
        }
        let mut font = font;
        if let Some(f) = bold {
            let first = self.user.chars().next().unwrap_or('?');
            let first = first.to_uppercase().to_string();
            if t.pixel {
                let r = Rect::new(m.x + 18, m.y + 14, 34, 34);
                outline(cv, r.grow(P), P, rgb(P_INK));
                bevel(cv, r, t.accent, false);
                let rw = f.width(&first, 13);
                cv.text(f, 13, r.x + 17 - rw / 2, r.y + 24, &first, rgb(P_WHITE));
            } else {
                cv.circle(m.x as f32 + 36.0, m.y as f32 + 32.0, 20.0, rgb(t.accent));
                let rw = f.width(&first, 18);
                cv.text(f, 18, m.x + 36 - rw / 2, m.y + 39, &first, rgb(0xff_ff_ff));
            }
            cv.text_fit(f, 15, m.x + 68, m.y + 29, &self.user, m.w - 80, rgb(t.text));
        }
        if let Some(f) = font.as_deref_mut() {
            cv.text(f, 11, m.x + 68, m.y + 47, "SegOS desktop", rgb(t.dim));
        }
        for (i, app) in self.apps.iter().enumerate() {
            let r = self.menu_item_rect(i);
            if self.hover == Hover::MenuItem(i) || self.menu == Some(i) {
                if t.pixel {
                    bevel(cv, r, t.title.0, false);
                } else {
                    cv.round_rect(r, (t.radius - 1).max(0), rgba(t.accent, 70));
                }
            }
            if let Some(f) = font.as_deref_mut() {
                icon(
                    cv,
                    t,
                    f,
                    r.x + 22,
                    r.y + r.h / 2,
                    if t.pixel { 26 } else { 30 },
                    &app.name,
                );
                cv.text_fit(f, 13, r.x + 48, r.y + 18, &app.name, r.w - 56, rgb(t.text));
                cv.text_fit(
                    f,
                    10,
                    r.x + 48,
                    r.y + 35,
                    &app.comment,
                    r.w - 56,
                    rgb(t.dim),
                );
            }
        }
        let foot = Rect::new(
            m.x + 6,
            m.y + m.h - MENU_FOOT - 6,
            m.w - 12,
            if t.pixel { P } else { 1 },
        );
        cv.fill(
            foot,
            if t.pixel {
                rgb(P_INK)
            } else {
                rgba(0xff_ff_ff, 20)
            },
        );
        // The theme button.
        let tr = self.theme_rect();
        let hover = self.hover == Hover::MenuTheme;
        if t.pixel {
            bevel(cv, tr, if hover { t.title.0 } else { t.menu }, false);
        } else if hover {
            cv.round_rect(tr, 8, rgba(t.accent, 70));
        }
        // A palette: three dots of the theme's colours.
        for (k, c) in t.icons.iter().take(3).enumerate() {
            let (x, y) = (tr.x + 12 + k as i32 * 9, tr.y + tr.h / 2);
            if t.pixel {
                cv.fill(Rect::new(x - 3, y - 3, 6, 6), rgb(*c));
            } else {
                cv.circle(x as f32, y as f32, 4.0, rgb(*c));
            }
        }
        // The sleep button: a moon.
        let sr = self.sleep_rect();
        let over = self.hover == Hover::MenuSleep;
        let back = if t.pixel {
            if over {
                bevel(cv, sr, t.title.0, false);
            }
            rgb(if over { t.title.0 } else { t.menu })
        } else {
            if over {
                cv.round_rect(sr, 8, rgba(t.accent, 70));
            }
            rgb(t.menu)
        };
        let (mx, my) = (sr.x + 16, sr.y + sr.h / 2);
        if t.pixel {
            cv.fill(Rect::new(mx - 6, my - 6, 12, 12), rgb(t.text));
            cv.fill(Rect::new(mx - 2, my - 6, 8, 8), back);
        } else {
            cv.circle(mx as f32, my as f32, 7.0, rgb(t.text));
            cv.circle(mx as f32 + 3.0, my as f32 - 2.0, 6.0, back);
        }
        // The leave button.
        let lr = self.leave_rect();
        let leave = self.hover == Hover::MenuLeave;
        if t.pixel {
            if leave {
                bevel(cv, lr, t.close, false);
            }
            let (cx, cy) = (lr.x + 18, lr.y + lr.h / 2);
            outline(cv, Rect::new(cx - 6, cy - 5, 12, 12), P, rgb(t.text));
            cv.fill(
                Rect::new(cx - 2, cy - 9, 4, 3),
                rgb(if leave { t.close } else { t.menu }),
            );
            cv.fill(Rect::new(cx - 1, cy - 9, P, 8), rgb(t.text));
        } else {
            if leave {
                cv.round_rect(lr, 8, rgba(t.close, 90));
            }
            let (cx, cy) = (lr.x as f32 + 20.0, lr.y as f32 + lr.h as f32 / 2.0);
            cv.circle(cx, cy, 7.0, rgb(t.text));
            cv.circle(
                cx,
                cy,
                5.4,
                if leave {
                    rgb(darken(t.close, 90))
                } else {
                    rgb(t.menu)
                },
            );
            cv.line(cx, cy - 8.0, cx, cy, 1.8, rgb(t.text));
        }
        if let Some(f) = font {
            let base = if t.pixel { 6 } else { 5 };
            cv.text_fit(
                f,
                12,
                tr.x + 44,
                tr.y + tr.h / 2 + base,
                &format!("Theme: {}", t.name),
                tr.w - 50,
                rgb(t.text),
            );
            let y = sr.y + sr.h / 2 + base;
            cv.text(f, 12, sr.x + 30, y, "Sleep", rgb(t.text));
            cv.text(
                f,
                12,
                lr.x + 36,
                lr.y + lr.h / 2 + base,
                "Log out",
                rgb(t.text),
            );
        }
    }
}

/// The pointer, 64x64 premultiplied ARGB: a smooth arrow, or one in
/// big pixels for the pixel theme.
pub fn cursor_image(pixel: bool) -> Vec<u32> {
    if pixel {
        const ART: [&str; 16] = [
            "X...........",
            "XX..........",
            "XoX.........",
            "XooX........",
            "XoooX.......",
            "XooooX......",
            "XoooooX.....",
            "XooooooX....",
            "XoooooooX...",
            "XooooooooX..",
            "XoooooXXXXX.",
            "XooXooX.....",
            "XoX.XooX....",
            "XX..XooX....",
            "X....XooX...",
            ".....XXXX...",
        ];
        let mut px = vec![0u32; 64 * 64];
        for (y, row) in ART.iter().enumerate() {
            for (x, c) in row.bytes().enumerate() {
                let col = match c {
                    b'X' => rgb(P_INK),
                    b'o' => rgb(P_WHITE),
                    _ => continue,
                };
                for yy in 0..2 {
                    for xx in 0..2 {
                        px[(y * 2 + yy) * 64 + x * 2 + xx] = col;
                    }
                }
            }
        }
        return px;
    }
    let mut px = vec![0u32; 64 * 64];
    let poly: [(f32, f32); 7] = [
        (1.0, 1.0),
        (1.0, 18.0),
        (5.5, 14.0),
        (9.0, 21.5),
        (12.0, 20.0),
        (8.5, 13.0),
        (14.0, 13.0),
    ];
    let inside = |x: f32, y: f32| {
        let mut c = false;
        let n = poly.len();
        for i in 0..n {
            let (a, b) = (poly[i], poly[(i + n - 1) % n]);
            if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                c = !c;
            }
        }
        c
    };
    for y in 0..24 {
        for x in 0..24 {
            // 4x4 supersampling for the fill and a one-pixel dark edge.
            let mut fill = 0;
            let mut edge = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let (fx, fy) = (
                        x as f32 + (sx as f32 + 0.5) / 4.0,
                        y as f32 + (sy as f32 + 0.5) / 4.0,
                    );
                    if inside(fx, fy) {
                        let near = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)]
                            .iter()
                            .any(|(dx, dy)| !inside(fx + dx * 1.1, fy + dy * 1.1));
                        if near {
                            edge += 1;
                        } else {
                            fill += 1;
                        }
                    }
                }
            }
            let white = rgba(0xff_ff_ff, (fill * 255 / 16) as u8);
            let dark = rgba(0x1b_1e_24, (edge * 255 / 16) as u8);
            px[y * 64 + x] = over(white, dark);
        }
    }
    px
}
