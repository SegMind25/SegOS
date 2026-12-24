//! How the shell is drawn: window frames, the panel and the launcher
//! menu, in the current theme's style (smooth, or pixel art with bevels
//! and hard shadows).

use crate::desk::*;
use crate::font::Font;
use crate::gfx::{Canvas, Rect, over, rgb, rgba};
use crate::icons::{self, Icon};
use crate::shell::Tray;
use crate::shell::{LEAVE, MENU_FOOT, MENU_HEAD, PANEL};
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

/// The icon of the program called `name`: a picture, or its initial.
pub fn icon(cv: &mut Canvas, t: &Theme, f: &mut Font, cx: i32, cy: i32, size: i32, name: &str) {
    let r = Rect::new(cx - size / 2, cy - size / 2, size, size);
    let pic = icons::of_app(name);
    let face = tint(t, pic.map_or(name.into(), |p| format!("{p:?}")).as_str());
    if t.pixel {
        outline(cv, r.grow(P), P, rgb(P_INK));
        bevel(cv, r, face, false);
    } else {
        cv.round_rect(r, size * 2 / 7, rgb(face));
    }
    if let Some(p) = pic {
        let inner = if t.pixel { size - 6 } else { size * 5 / 8 };
        return icons::draw(cv, t.pixel, p, cx, cy, inner, 0xff_ff_ff);
    }
    let ini = initial(name);
    let px = if t.pixel {
        13
    } else {
        (size as u16 * 2 / 3).max(10)
    };
    let x = cx - f.width(&ini, px) / 2 + t.pixel as i32;
    let y = cy + if t.pixel { 7 } else { px as i32 * 5 / 14 };
    cv.text(f, px, x, y, &ini, rgb(0xff_ff_ff));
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

/// A title bar button's sign: 0 minimize, 1 maximize, 2 close, 3 restore.
fn sign(cv: &mut Canvas, pixel: bool, which: u8, cx: f32, cy: f32, ink: u32) {
    if pixel {
        let (x, y) = (cx as i32, cy as i32);
        match which {
            0 => cv.fill(Rect::new(x - 5, y + 2, 10, P), ink),
            1 => outline(cv, Rect::new(x - 5, y - 5, 10, 10), P, ink),
            // Two windows: restore.
            3 => {
                outline(cv, Rect::new(x - 5, y - 2, 8, 8), P, ink);
                cv.fill(Rect::new(x - 2, y - 5, 8, P), ink);
                cv.fill(Rect::new(x + 4, y - 5, P, 8), ink);
            }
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
        3 => {
            cv.line(cx - 5.0, cy - 2.5, cx, cy + 3.0, 1.6, ink);
            cv.line(cx, cy + 3.0, cx + 5.0, cy - 2.5, 1.6, ink);
        }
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
    /// Where the window that is dragged goes when it is let go.
    pub(crate) fn draw_drop(&self, cv: &mut Canvas, r: Rect) {
        let (t, r) = (self.theme, r.grow(-6));
        if t.pixel {
            cv.fill(r, rgba(t.accent, 70));
            outline(cv, r, 2 * P, rgb(t.accent));
        } else {
            cv.round_rect(r, t.radius, rgba(t.accent, 80));
        }
    }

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
            // (Those with a shadow of their own have room for it.)
            if !matches!(s.geometry, Some(g) if g.x > 0 || g.y > 0) && win.snap.is_none() {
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
            let none = Rect::new(0, 0, 0, 0);
            let within = cv.clip;
            let clip = |r: Rect| r.intersect(&within).unwrap_or(none);
            let mut c = Canvas::new(cv.w, cv.h, cv.px);
            c.clip = clip(Rect::new(bar.x, bar.y, bar.w, bar.h + 8));
            c.round_rect(
                Rect::new(bar.x, bar.y, bar.w, bar.h + 8),
                t.radius,
                rgb(top),
            );
            c.clip = clip(Rect::new(bar.x, bar.y + bar.h / 2, bar.w, bar.h / 2));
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
            if r.w == 0 {
                continue;
            }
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
            let full = which == 1 && win.snap == Some(Snap::Full);
            sign(cv, t.pixel, if full { 3 } else { which }, cx, cy, ink);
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
            cv.fill(Rect::new(0, y, self.w, 1), t.veil(22));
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
            cv.round_rect(lr, 8, t.veil(if self.menu_open { 40 } else { 24 }));
        }
        mark(
            cv,
            t,
            lr.x + lr.w / 2,
            lr.y + lr.h / 2 + if t.pixel { 1 } else { 0 },
            t.panel,
        );
        let mut font = font;
        // The pinned programs; a mark under those that run.
        for (i, r) in self.pin_rects() {
            let (Some(app), Some(f)) = (self.pinned(i), font.as_deref_mut()) else {
                continue;
            };
            let k = self.window_of_pin(i);
            let front = k.is_some() && k == self.focus;
            if t.pixel {
                let r = Rect::new(r.x, r.y + 2, r.w, r.h - 2);
                if self.hover == Hover::Pin(i) {
                    bevel(cv, r, t.select, false);
                }
            } else if self.hover == Hover::Pin(i) {
                cv.round_rect(r, 8, t.veil(24));
            }
            let a = &self.apps[app];
            let at = (r.x + r.w / 2, r.y + r.h / 2);
            self.draw_icon(cv, f, at, 26, &a.icon, &a.name);
            if k.is_some() {
                let w = if front { 18 } else { 6 };
                let mark = Rect::new(at.0 - w / 2, r.y + r.h - 2, w, 3);
                cv.fill(mark, rgb(if front { t.accent } else { t.dim }));
            }
        }
        if let Some((_, r)) = self.pin_rects().last() {
            cv.fill(Rect::new(r.x + r.w + 6, y + 12, 2, PANEL - 24), t.veil(50));
        }
        if let (Some(r), Some((_, icon, name))) = (self.starting_rect(), &self.starting)
            && let Some(f) = font.as_deref_mut()
        {
            self.draw_icon(cv, f, (r.x + 18, r.y + r.h / 2 + 1), 22, icon, name);
            let base = r.y + r.h / 2 + if t.pixel { 6 } else { 5 };
            let text = format!("{name} starts...");
            cv.text_fit(f, 12, r.x + 36, base, &text, r.w - 44, rgb(t.dim));
        }
        // One button per window.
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
                cv.round_rect(r, 6, t.veil(34));
                cv.fill(
                    Rect::new(r.x + 6, r.y + r.h - 3, r.w - 12, 3),
                    rgb(t.accent),
                );
            } else if hover {
                cv.round_rect(r, 6, t.veil(20));
            } else if !win.minimized {
                cv.fill(
                    Rect::new(r.x + r.w / 2 - 8, r.y + r.h - 3, 16, 3),
                    t.veil(90),
                );
            }
            let name = if s.app_id.is_empty() {
                &s.title
            } else {
                &s.app_id
            };
            if let Some(f) = font.as_deref_mut() {
                let app = self.app_of(win.key).map(|a| &self.apps[a]);
                // (Games and the like have an icon, but no .desktop file.)
                let guess = crate::apps::icon_of_id(&s.app_id);
                let own = app.map_or(guess.as_str(), |a| a.icon.as_str());
                let name = app.map_or(name, |a| &a.name);
                self.draw_icon(cv, f, (r.x + 18, r.y + r.h / 2 + 1), 22, own, name);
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
        // A newer SegOS.
        if let (Some(r), Some(f)) = (self.update_rect(), font.as_deref_mut()) {
            let lit = self.hover == Hover::Update;
            let col = if lit { lighten(t.accent, 30) } else { t.accent };
            if t.pixel {
                bevel(cv, Rect::new(r.x, r.y + 2, r.w, r.h - 2), col, false);
            } else {
                cv.round_rect(r, 6, rgb(col));
            }
            let text = "Update";
            let x = r.x + (r.w - f.width(text, 13)) / 2;
            cv.text(f, 13, x, r.y + r.h / 2 + 5, text, rgb(t.on_accent()));
        }
        // The tray, which opens the quick panel.
        if self.hover == Hover::Clock || self.quick {
            let r = Rect::new(
                self.status_left(),
                y + 6,
                self.w - 6 - self.status_left(),
                36,
            );
            if t.pixel {
                bevel(cv, r, t.select, self.quick);
            } else {
                cv.round_rect(r, 8, t.veil(24));
            }
        }
        let now = self.knobs.now();
        let mid = y + PANEL / 2 + 1;
        for (what, x) in self.tray() {
            let icon = match what {
                Tray::Battery => {
                    let (Some(c), Some(f)) = (self.battery.now(), font.as_deref_mut()) else {
                        continue;
                    };
                    let (x, y) = (x + 2, mid - 6);
                    let col = match c {
                        c if c.charging => 0x3f_b9_50,
                        c if c.percent <= 15 => 0xe5_48_4d,
                        _ => t.text,
                    };
                    outline(cv, Rect::new(x, y, 24, 12), 1, rgb(t.text));
                    cv.fill(Rect::new(x + 24, y + 4, 2, 4), rgb(t.text));
                    let w = (20 * c.percent.min(100) as i32 / 100).max(1);
                    cv.fill(Rect::new(x + 2, y + 2, w, 8), rgb(col));
                    let text = format!("{}%", c.percent);
                    cv.text(f, 11, x + 31, y + 10, &text, rgb(t.text));
                    continue;
                }
                Tray::Keys => {
                    let id = crate::layout::now().id;
                    let id = if id == "ara" { "ar" } else { id }.to_uppercase();
                    if let Some(f) = font.as_deref_mut() {
                        cv.text(f, 12, x + 6, mid + 5, &id, rgb(t.text));
                    }
                    continue;
                }
                Tray::Sound if now.muted || now.volume == Some(0.0) => Icon::Muted,
                Tray::Sound => Icon::Sound,
                Tray::Network if now.ssid.is_none() && now.cable => Icon::Network,
                Tray::Network => Icon::Wifi,
                Tray::Notes => Icon::Bell,
                Tray::Shared => Icon::Camera,
            };
            let off = match what {
                Tray::Network => now.ssid.is_none() && !now.cable,
                Tray::Notes => self.notes.quiet(),
                _ => false,
            };
            let ink = match what {
                Tray::Shared => t.close,
                _ if off => t.dim,
                _ => t.text,
            };
            icons::draw(cv, t.pixel, icon, x + 14, mid, 18, ink);
            if off {
                // Not connected, or not to disturb.
                let (cx, cy) = (x as f32 + 14.0, mid as f32);
                cv.line(cx - 8.0, cy + 8.0, cx + 8.0, cy - 8.0, 2.0, rgb(t.close));
            }
        }
        // The clock.
        let (hh, mm, date) = crate::shell::clock();
        if let Some(f) = bold {
            let s = format!("{hh:02}:{mm:02}");
            let tw = f.width(&s, 15);
            cv.text(f, 15, self.w - 60 - tw / 2, y + 21, &s, rgb(t.text));
        }
        if let Some(f) = font {
            let dw = f.width(&date, 10);
            cv.text(f, 10, self.w - 60 - dw / 2, y + 37, &date, rgb(t.dim));
        }
    }

    pub(crate) fn draw_menu(
        &self,
        cv: &mut Canvas,
        font: Option<&mut Font>,
        bold: Option<&mut Font>,
    ) {
        let (Some(font), Some(bold)) = (font, bold) else {
            return;
        };
        let t = self.theme;
        let m = self.menu_rect();
        crate::lock::plate(cv, t, m);
        // What is typed looks for a program.
        let r = Rect::new(m.x + 14, m.y + 14, m.w - 28, 38);
        if t.pixel {
            outline(cv, r.grow(P), P, rgb(P_INK));
            cv.fill(r, rgb(t.content));
        } else {
            cv.round_rect(r, 10, t.veil(18));
        }
        icons::draw(cv, t.pixel, Icon::Search, r.x + 20, r.y + 19, 18, t.dim);
        let (find, c) = if self.menu_find.is_empty() {
            ("Search for a program", t.dim)
        } else {
            (self.menu_find.as_str(), t.text)
        };
        let base = r.y + if t.pixel { 25 } else { 24 };
        cv.text_fit(font, 13, r.x + 40, base, find, r.w - 56, rgb(c));
        if !self.menu_find.is_empty() {
            let x = r.x + 42 + font.width(find, 13).min(r.w - 60);
            cv.fill(Rect::new(x, r.y + 10, 2, 18), rgb(t.accent));
        }
        let apps = self.menu_apps();
        if apps.is_empty() {
            let (x, y) = (m.x + 22, m.y + MENU_HEAD + 28);
            cv.text(font, 13, x, y, "No program is called that", rgb(t.dim));
        }
        for (i, app) in apps.iter().map(|&a| &self.apps[a]).enumerate() {
            let Some(r) = self.menu_item_rect(i) else {
                continue;
            };
            if self.hover == Hover::MenuItem(i) || self.menu == Some(i) {
                if t.pixel {
                    bevel(cv, r, t.select, false);
                } else {
                    cv.round_rect(r, t.radius.min(10), rgba(t.accent, 70));
                }
            }
            let at = (r.x + r.w / 2, r.y + 36);
            self.draw_icon(cv, bold, at, 44, &app.icon, &app.name);
            let w = font.width(&app.name, 12).min(r.w - 10);
            let x = r.x + (r.w - w) / 2;
            cv.text_fit(font, 12, x, r.y + 80, &app.name, r.w - 10, rgb(t.text));
        }
        if let Some(r) = self.menu_bar() {
            cv.round_rect(r, if t.pixel { 0 } else { 2 }, t.veil(90));
        }
        // Whose desktop it is, what the pointer is on, and the ways out.
        let y = m.y + m.h - MENU_FOOT;
        if t.pixel {
            cv.fill(Rect::new(m.x + P, y, m.w - 2 * P, P), rgb(P_INK));
        } else {
            cv.fill(Rect::new(m.x + 14, y, m.w - 28, 1), t.veil(26));
        }
        let first = self.user.chars().next().unwrap_or('?');
        let first = first.to_uppercase().to_string();
        let r = Rect::new(m.x + 16, y + 11, 32, 32);
        if t.pixel {
            outline(cv, r.grow(P), P, rgb(P_INK));
            bevel(cv, r, t.accent, false);
        } else {
            cv.circle(r.x as f32 + 16.0, r.y as f32 + 16.0, 16.0, rgb(t.accent));
        }
        let w = bold.width(&first, 14);
        let ink = rgb(t.on_accent());
        cv.text(bold, 14, r.x + 16 - w / 2, r.y + 22, &first, ink);
        let room = self.foot_rect(0).x - r.x - 56;
        cv.text_fit(bold, 13, r.x + 44, y + 25, &self.user, room, rgb(t.text));
        let hint = match self.hover {
            Hover::MenuItem(i) => apps.get(i).map(|&a| self.apps[a].comment.as_str()),
            Hover::MenuFoot(0) if t.light => Some("Dark mode"),
            Hover::MenuFoot(0) => Some("Light mode"),
            Hover::MenuFoot(i) => Some(LEAVE[i - 1].1),
            _ => None,
        };
        let hint = hint.filter(|h| !h.is_empty()).unwrap_or("SegOS desktop");
        cv.text_fit(font, 11, r.x + 44, y + 42, hint, room, rgb(t.dim));
        for i in 0..=LEAVE.len() {
            let r = self.foot_rect(i);
            let over = self.hover == Hover::MenuFoot(i);
            let danger = i >= 3;
            if over {
                let lit = if danger { t.close } else { t.accent };
                if t.pixel {
                    bevel(cv, r, if danger { lit } else { t.select }, false);
                } else {
                    cv.round_rect(r, 9, rgba(lit, 90));
                }
            }
            let icon = match i {
                // (The moon is sleep's.)
                0 => Icon::Sun,
                _ => LEAVE[i - 1].0,
            };
            let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
            icons::draw(cv, t.pixel, icon, cx, cy, 20, t.text);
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

/// The pointer's other shapes, by their numbers in the cursor-shape
/// protocol: its picture as `cursor_image`, and the point that points.
pub fn shape_image(shape: u32, pixel: bool) -> (Vec<u32>, (i32, i32)) {
    type Line = [f32; 4];
    const TEXT: &[Line] = &[
        [5.0, 2.0, 11.0, 2.0],
        [8.0, 2.0, 8.0, 18.0],
        [5.0, 18.0, 11.0, 18.0],
    ];
    const CROSS: &[Line] = &[[10.0, 1.0, 10.0, 19.0], [1.0, 10.0, 19.0, 10.0]];
    const WIDE: &[Line] = &[
        [2.0, 10.0, 20.0, 10.0],
        [2.0, 10.0, 6.0, 6.0],
        [2.0, 10.0, 6.0, 14.0],
        [20.0, 10.0, 16.0, 6.0],
        [20.0, 10.0, 16.0, 14.0],
    ];
    const FALLING: &[Line] = &[
        [3.0, 3.0, 17.0, 17.0],
        [3.0, 3.0, 9.0, 3.0],
        [3.0, 3.0, 3.0, 9.0],
        [17.0, 17.0, 11.0, 17.0],
        [17.0, 17.0, 17.0, 11.0],
    ];
    const MOVE: &[Line] = &[
        [11.0, 1.0, 11.0, 21.0],
        [1.0, 11.0, 21.0, 11.0],
        [11.0, 1.0, 8.0, 4.0],
        [11.0, 1.0, 14.0, 4.0],
        [11.0, 21.0, 8.0, 18.0],
        [11.0, 21.0, 14.0, 18.0],
        [1.0, 11.0, 4.0, 8.0],
        [1.0, 11.0, 4.0, 14.0],
        [21.0, 11.0, 18.0, 8.0],
        [21.0, 11.0, 18.0, 14.0],
    ];
    const HAND: &[Line] = &[
        [7.0, 2.0, 7.0, 14.0],
        [10.0, 8.0, 10.0, 14.0],
        [13.0, 9.0, 13.0, 14.0],
        [16.0, 10.0, 16.0, 16.0],
        [3.0, 11.0, 7.0, 16.0],
        [7.0, 14.0, 16.0, 14.0],
        [7.0, 16.0, 16.0, 16.0],
        [8.0, 18.0, 15.0, 18.0],
    ];
    const WAIT: &[Line] = &[
        [4.0, 2.0, 16.0, 2.0],
        [4.0, 20.0, 16.0, 20.0],
        [5.0, 2.0, 15.0, 20.0],
        [15.0, 2.0, 5.0, 20.0],
    ];
    const NO: &[Line] = &[
        [6.0, 2.0, 14.0, 2.0],
        [14.0, 2.0, 18.0, 6.0],
        [18.0, 6.0, 18.0, 14.0],
        [18.0, 14.0, 14.0, 18.0],
        [14.0, 18.0, 6.0, 18.0],
        [6.0, 18.0, 2.0, 14.0],
        [2.0, 14.0, 2.0, 6.0],
        [2.0, 6.0, 6.0, 2.0],
        [4.0, 4.0, 16.0, 16.0],
    ];
    // Lines; whether x and y change places, or x is mirrored; the point.
    let (lines, turn, mirror, hot) = match shape {
        4 | 16 | 17 => (HAND, false, false, (7, 2)),
        6 => (WAIT, false, false, (10, 11)),
        7 | 8 => (CROSS, false, false, (10, 10)),
        9 => (TEXT, false, false, (8, 10)),
        10 => (TEXT, true, false, (10, 8)),
        13 | 32 => (MOVE, false, false, (11, 11)),
        14 | 15 => (NO, false, false, (10, 10)),
        18 | 25 | 26 | 30 => (WIDE, false, false, (11, 10)),
        19 | 22 | 27 | 31 => (WIDE, true, false, (10, 11)),
        20 | 24 | 28 => (FALLING, false, true, (10, 10)),
        21 | 23 | 29 => (FALLING, false, false, (10, 10)),
        _ => return (cursor_image(pixel), (1, 1)),
    };
    let mut px = vec![0u32; 64 * 64];
    let far = |x: f32, y: f32| {
        let (x, y) = if turn { (y, x) } else { (x, y) };
        let x = if mirror { 20.0 - x } else { x };
        let from = |l: &Line| {
            let (dx, dy) = (l[2] - l[0], l[3] - l[1]);
            let t = ((x - l[0]) * dx + (y - l[1]) * dy) / (dx * dx + dy * dy);
            let t = t.clamp(0.0, 1.0);
            (x - l[0] - t * dx).hypot(y - l[1] - t * dy)
        };
        lines.iter().map(from).fold(f32::MAX, f32::min)
    };
    for y in 0..24 {
        for x in 0..24 {
            let d = far(x as f32, y as f32);
            let part = |r: f32| ((r - d + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
            let dark = rgba(0x1b_1e_24, part(1.9));
            px[y * 64 + x] = over(dark, rgba(0xff_ff_ff, part(0.8)));
        }
    }
    (px, hot)
}
