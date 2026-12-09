//! The shell: wallpaper, the panel along the bottom (launcher, one
//! button per window, clock), the launcher menu, window title bars, and
//! what the mouse and keyboard do.

use crate::desk::*;
use crate::gfx::{Canvas, Rect, lerp, over, rgb, rgba};
use crate::input::{self, BTN_LEFT, Event as InEvent, key};
use crate::wire::Event;
use std::time::Instant;

pub const PANEL: i32 = 46;
pub const TITLE: i32 = 32;
const ACCENT: u32 = 0x3d_ae_e9;
const PANEL_BG: u32 = 0x1b_1e_24;
const MENU_W: i32 = 380;
const ITEM_H: i32 = 46;
const MENU_HEAD: i32 = 72;
const MENU_FOOT: i32 = 46;
const TASK_W: i32 = 210;

/// The desktop background: a deep blue-violet gradient with two soft
/// glows, computed once.
pub fn wallpaper(w: i32, h: i32) -> Vec<u32> {
    let mut px = vec![0u32; (w * h).max(0) as usize];
    let (wf, hf) = (w as f32, h as f32);
    let glows = [
        (wf * 0.78, hf * 0.22, wf * 0.55, (0x5a, 0x3c, 0xc8), 0.55),
        (wf * 0.15, hf * 0.85, wf * 0.50, (0x1f, 0x8f, 0xd6), 0.45),
    ];
    for y in 0..h {
        for x in 0..w {
            let t = ((x as f32 / wf) * 0.35 + (y as f32 / hf) * 0.65).clamp(0.0, 1.0);
            let base = lerp(0x0e_15_2e, 0x16_0f_2a, (t * 256.0) as u32);
            let (mut r, mut g, mut b) = (
                (base >> 16 & 0xff) as f32,
                (base >> 8 & 0xff) as f32,
                (base & 0xff) as f32,
            );
            for &(cx, cy, rad, (gr, gg, gb), k) in &glows {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() / rad;
                let f = (1.0 - d).max(0.0);
                let f = f * f * k;
                r += (gr as f32 - r) * f;
                g += (gg as f32 - g) * f;
                b += (gb as f32 - b) * f;
            }
            // A faint diagonal ribbon of light.
            let band = ((x as f32 * 0.6 - y as f32) / hf * 3.0 + 0.4)
                .sin()
                .max(0.0)
                .powi(12)
                * 0.10;
            r += (255.0 - r) * band;
            g += (255.0 - g) * band;
            b += (255.0 - b) * band;
            px[(y * w + x) as usize] = rgb((r as u32) << 16 | (g as u32) << 8 | b as u32);
        }
    }
    px
}

/// A colour for an app's icon, from its name.
fn tint(name: &str) -> u32 {
    const COLOURS: [u32; 6] = [
        0x3d_ae_e9, 0x9b_59_b6, 0x27_ae_60, 0xe6_7e_22, 0xe7_4c_3c, 0x16_a0_85,
    ];
    let h = name
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    COLOURS[(h % COLOURS.len() as u32) as usize]
}

fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map_or("?".into(), |c| c.to_uppercase().to_string())
}

impl Desk {
    fn task_rects(&self) -> Vec<(usize, Rect)> {
        let shown: Vec<usize> = (0..self.wins.len()).collect();
        let left = PANEL + 6;
        let right = self.w - 120;
        let n = shown.len().max(1) as i32;
        let tw = ((right - left) / n).min(TASK_W);
        shown
            .into_iter()
            .enumerate()
            .map(|(i, wi)| {
                (
                    wi,
                    Rect::new(left + i as i32 * tw, self.h - PANEL + 5, tw - 6, PANEL - 10),
                )
            })
            .collect()
    }

    fn menu_rect(&self) -> Rect {
        let h = MENU_HEAD + ITEM_H * self.apps.len() as i32 + MENU_FOOT + 12;
        Rect::new(6, self.h - PANEL - 6 - h, MENU_W, h)
    }

    fn menu_item_rect(&self, i: usize) -> Rect {
        let m = self.menu_rect();
        Rect::new(
            m.x + 8,
            m.y + MENU_HEAD + i as i32 * ITEM_H,
            m.w - 16,
            ITEM_H - 4,
        )
    }

    fn leave_rect(&self) -> Rect {
        let m = self.menu_rect();
        Rect::new(m.x + m.w - 118, m.y + m.h - MENU_FOOT, 110, MENU_FOOT - 10)
    }

    /// The title bar of window `i`, and its close, maximize and minimize
    /// buttons.
    fn title_rects(&self, i: usize) -> Option<(Rect, Rect, Rect, Rect)> {
        let win = &self.wins[i];
        if !self.decorated(win.key) {
            return None;
        }
        let g = self.surface(win.key)?.geo();
        let bar = Rect::new(win.x, win.y - TITLE, g.w, TITLE);
        let b = |n: i32| Rect::new(bar.x + bar.w - 30 * n - 4, bar.y + 4, 26, TITLE - 8);
        Some((bar, b(1), b(2), b(3)))
    }

    /// Draws everything into `self.frame`.
    pub fn compose(&mut self) {
        let mut frame = std::mem::take(&mut self.frame);
        frame.copy_from_slice(&self.wallpaper);
        let mut font = self.font.take();
        let mut bold = self.bold.take();
        {
            let mut cv = Canvas::new(self.w, self.h, &mut frame);
            for i in 0..self.wins.len() {
                if !self.wins[i].minimized {
                    self.draw_window(&mut cv, i, font.as_mut(), bold.as_mut());
                }
            }
            for i in 0..self.pops.len() {
                let k = self.pops[i].key;
                self.draw_tree(&mut cv, k);
            }
            self.draw_panel(&mut cv, font.as_mut(), bold.as_mut());
            if self.menu_open {
                self.draw_menu(&mut cv, font.as_mut(), bold.as_mut());
            }
        }
        self.font = font;
        self.bold = bold;
        self.frame = frame;
        self.dirty = false;
    }

    /// A surface and its subsurfaces.
    fn draw_tree(&self, cv: &mut Canvas, k: SKey) {
        let (Some(s), Some((ox, oy))) = (self.surface(k), self.origin(k)) else {
            return;
        };
        if s.w > 0 {
            cv.blit(&s.pix, s.w, s.h, s.w, ox, oy, s.opaque);
        }
        for &ch in &s.children {
            self.draw_tree(cv, SKey { c: k.c, s: ch });
        }
    }

    fn draw_window(
        &self,
        cv: &mut Canvas,
        i: usize,
        font: Option<&mut crate::font::Font>,
        bold: Option<&mut crate::font::Font>,
    ) {
        let win = &self.wins[i];
        let Some(s) = self.surface(win.key) else {
            return;
        };
        let g = s.geo();
        let active = self.focus == Some(win.key);
        if let Some((bar, close, max, min)) = self.title_rects(i) {
            let frame = Rect::new(bar.x, bar.y, bar.w, bar.h + g.h);
            cv.shadow(
                frame,
                if active { 14 } else { 8 },
                if active { 120 } else { 80 },
            );
            cv.round_rect(frame.grow(1), 9, rgba(0x00_00_00, 90));
            let (top, bottom) = if active {
                (0x2f_34_3f, 0x29_2d_37)
            } else {
                (0x25_29_31, 0x22_25_2c)
            };
            let mut c = Canvas::new(cv.w, cv.h, cv.px);
            c.clip = Rect::new(bar.x, bar.y, bar.w, bar.h + 8);
            c.round_rect(Rect::new(bar.x, bar.y, bar.w, bar.h + 8), 8, rgb(top));
            c.clip = Rect::new(bar.x, bar.y + bar.h / 2, bar.w, bar.h / 2);
            c.vgradient(
                Rect::new(bar.x, bar.y + bar.h / 2, bar.w, bar.h / 2),
                top,
                bottom,
            );
            if active {
                cv.fill(Rect::new(bar.x + 8, bar.y, bar.w - 16, 2), rgb(ACCENT));
            }
            // Title, centred in the space left of the buttons.
            if let Some(f) = bold {
                let title = if s.title.is_empty() {
                    "Window"
                } else {
                    s.title.as_str()
                };
                let room = bar.w - 3 * 30 - 24;
                let tw = f.width(title, 13).min(room);
                let tx = bar.x + ((bar.w - 90 - tw) / 2).max(12);
                let col = if active {
                    rgb(0xe8_ea_ee)
                } else {
                    rgb(0x9a_a0_a8)
                };
                cv.text_fit(f, 13, tx, bar.y + 21, title, room, col);
            }
            for (r, which) in [(min, 0), (max, 1), (close, 2)] {
                let hover = match self.hover {
                    Hover::Close(k) if which == 2 => k == win.key,
                    Hover::Maximize(k) if which == 1 => k == win.key,
                    Hover::Minimize(k) if which == 0 => k == win.key,
                    _ => false,
                };
                let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
                if hover {
                    let col = if which == 2 {
                        rgb(0xe8_4a_5f)
                    } else {
                        rgba(0xff_ff_ff, 40)
                    };
                    cv.circle(cx, cy, 11.0, col);
                }
                let ink = if active || hover {
                    rgb(0xe8_ea_ee)
                } else {
                    rgb(0x8a_90_98)
                };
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
            let _ = font;
            // The content's backdrop, for clients slow to draw.
            cv.fill(Rect::new(win.x, win.y, g.w, g.h), rgb(0x20_23_29));
        } else if !matches!(s.geometry, Some(g) if g.x > 0 || g.y > 0) {
            cv.shadow(Rect::new(win.x, win.y, g.w, g.h), 10, 90);
        }
        self.draw_tree(cv, win.key);
    }

    fn draw_panel(
        &self,
        cv: &mut Canvas,
        font: Option<&mut crate::font::Font>,
        bold: Option<&mut crate::font::Font>,
    ) {
        let y = self.h - PANEL;
        cv.fill(Rect::new(0, y, self.w, PANEL), rgba(PANEL_BG, 238));
        cv.fill(Rect::new(0, y, self.w, 1), rgba(0xff_ff_ff, 22));
        // The launcher: the SegOS mark, a ring with a slash of light.
        let lr = Rect::new(4, y + 4, PANEL - 8, PANEL - 8);
        if self.menu_open || self.hover == Hover::Launcher {
            cv.round_rect(
                lr,
                8,
                rgba(0xff_ff_ff, if self.menu_open { 40 } else { 24 }),
            );
        }
        let (cx, cy) = (
            lr.x as f32 + lr.w as f32 / 2.0,
            lr.y as f32 + lr.h as f32 / 2.0,
        );
        cv.circle(cx, cy, 13.0, rgb(ACCENT));
        cv.circle(cx, cy, 8.5, rgb(PANEL_BG));
        cv.circle(cx, cy, 4.0, rgb(0xff_ff_ff));
        cv.line(
            cx - 10.0,
            cy + 10.0,
            cx + 10.0,
            cy - 10.0,
            2.4,
            rgb(PANEL_BG),
        );
        // Tasks.
        let mut font = font;
        for (wi, r) in self.task_rects() {
            let win = &self.wins[wi];
            let Some(s) = self.surface(win.key) else {
                continue;
            };
            let active = self.focus == Some(win.key) && !win.minimized;
            let hover = self.hover == Hover::Task(wi);
            if active {
                cv.round_rect(r, 6, rgba(0xff_ff_ff, 34));
                cv.fill(Rect::new(r.x + 6, r.y + r.h - 3, r.w - 12, 3), rgb(ACCENT));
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
            cv.circle(
                r.x as f32 + 18.0,
                r.y as f32 + r.h as f32 / 2.0,
                11.0,
                rgb(tint(name)),
            );
            if let Some(f) = font.as_deref_mut() {
                let ini = initial(name);
                let iw = f.width(&ini, 12);
                cv.text(
                    f,
                    12,
                    r.x + 18 - iw / 2,
                    r.y + r.h / 2 + 5,
                    &ini,
                    rgb(0xff_ff_ff),
                );
                let title = if s.title.is_empty() {
                    "Window"
                } else {
                    s.title.as_str()
                };
                let col = if win.minimized {
                    rgb(0x8a_90_98)
                } else {
                    rgb(0xe0_e3_e8)
                };
                cv.text_fit(f, 12, r.x + 36, r.y + r.h / 2 + 5, title, r.w - 44, col);
            }
        }
        // The clock.
        let (hh, mm, date) = clock();
        if let Some(f) = bold {
            let t = format!("{hh:02}:{mm:02}");
            let tw = f.width(&t, 15);
            cv.text(f, 15, self.w - 64 - tw / 2, y + 21, &t, rgb(0xf0_f2_f5));
        }
        if let Some(f) = font {
            let dw = f.width(&date, 10);
            cv.text(f, 10, self.w - 64 - dw / 2, y + 37, &date, rgb(0xa0_a6_ae));
        }
    }

    fn draw_menu(
        &self,
        cv: &mut Canvas,
        font: Option<&mut crate::font::Font>,
        bold: Option<&mut crate::font::Font>,
    ) {
        let m = self.menu_rect();
        cv.shadow(m, 16, 140);
        cv.round_rect(m, 12, rgba(0x23_27_2f, 248));
        cv.round_rect(
            Rect::new(m.x, m.y, m.w, MENU_HEAD - 8),
            12,
            rgba(ACCENT, 40),
        );
        cv.fill(
            Rect::new(m.x, m.y + MENU_HEAD - 20, m.w, 12),
            rgba(0x23_27_2f, 248),
        );
        cv.circle(m.x as f32 + 36.0, m.y as f32 + 32.0, 20.0, rgb(ACCENT));
        let mut font = font;
        if let Some(f) = bold {
            let rw = f.width("R", 18);
            cv.text(f, 18, m.x + 36 - rw / 2, m.y + 39, "R", rgb(0xff_ff_ff));
            cv.text(f, 15, m.x + 68, m.y + 29, "root", rgb(0xf0_f2_f5));
        }
        if let Some(f) = font.as_deref_mut() {
            cv.text(f, 11, m.x + 68, m.y + 47, "SegOS desktop", rgb(0xa0_a6_ae));
        }
        for (i, app) in self.apps.iter().enumerate() {
            let r = self.menu_item_rect(i);
            if self.hover == Hover::MenuItem(i) || self.menu == Some(i) {
                cv.round_rect(r, 8, rgba(ACCENT, 70));
            }
            cv.circle(
                r.x as f32 + 22.0,
                r.y as f32 + r.h as f32 / 2.0,
                15.0,
                rgb(tint(&app.name)),
            );
            if let Some(f) = font.as_deref_mut() {
                let ini = initial(&app.name);
                let iw = f.width(&ini, 14);
                cv.text(
                    f,
                    14,
                    r.x + 22 - iw / 2,
                    r.y + r.h / 2 + 5,
                    &ini,
                    rgb(0xff_ff_ff),
                );
                cv.text_fit(
                    f,
                    13,
                    r.x + 48,
                    r.y + 18,
                    &app.name,
                    r.w - 56,
                    rgb(0xf0_f2_f5),
                );
                cv.text_fit(
                    f,
                    10,
                    r.x + 48,
                    r.y + 34,
                    &app.comment,
                    r.w - 56,
                    rgb(0x9a_a0_a8),
                );
            }
        }
        let foot = Rect::new(m.x, m.y + m.h - MENU_FOOT - 6, m.w, 1);
        cv.fill(foot, rgba(0xff_ff_ff, 20));
        let lr = self.leave_rect();
        if self.hover == Hover::MenuLeave {
            cv.round_rect(lr, 8, rgba(0xe8_4a_5f, 90));
        }
        let (cx, cy) = (lr.x as f32 + 20.0, lr.y as f32 + lr.h as f32 / 2.0);
        cv.circle(cx, cy, 7.0, rgb(0xe0_e3_e8));
        cv.circle(
            cx,
            cy,
            5.4,
            if self.hover == Hover::MenuLeave {
                rgb(0x8a_3a_48)
            } else {
                rgb(0x23_27_2f)
            },
        );
        cv.line(cx, cy - 8.0, cx, cy, 1.8, rgb(0xe0_e3_e8));
        if let Some(f) = font {
            cv.text(
                f,
                12,
                lr.x + 36,
                lr.y + lr.h / 2 + 5,
                "Log out",
                rgb(0xe0_e3_e8),
            );
        }
    }

    /// Answers the frame callbacks of what was just drawn.
    pub fn frame_done(&mut self) {
        let t = self.now_ms();
        let mut sends = Vec::new();
        for cl in self.clients.values_mut() {
            for s in cl.surfaces.values_mut() {
                for id in s.frames.drain(..) {
                    sends.push((cl.id, id));
                }
            }
        }
        for (c, id) in sends {
            self.send(c, Event::new(id, 0).u32(t));
            self.delete_id(c, id);
        }
    }

    pub fn map_window(&mut self, k: SKey) {
        let g = self
            .surface(k)
            .map(|s| s.geo())
            .unwrap_or(Rect::new(0, 0, 0, 0));
        let n = self.wins.len() as i32;
        let deco = if self.decorated(k) { TITLE } else { 0 };
        let area_h = self.h - PANEL;
        let x = ((self.w - g.w) / 2 + (n % 6) * 28 - 70).clamp(0, (self.w - g.w).max(0));
        let y = ((area_h - g.h) / 2 + (n % 6) * 28 - 40).clamp(deco, (area_h - g.h).max(deco));
        self.wins.push(Win {
            key: k,
            x,
            y,
            minimized: false,
            saved: None,
        });
        self.focus_window(Some(k));
        self.dirty = true;
    }

    pub fn unmap(&mut self, k: SKey) {
        let Some(i) = self.win_index(k) else { return };
        self.wins.remove(i);
        if self.drag.is_some_and(|d| d.key == k) {
            self.drag = None;
        }
        if self.focus == Some(k) {
            self.focus = None;
            let next = self.wins.iter().rev().find(|w| !w.minimized).map(|w| w.key);
            self.focus_window(next);
        }
        self.dirty = true;
    }

    pub fn begin_move(&mut self, k: SKey) {
        if let Some(i) = self.win_index(k) {
            let w = &self.wins[i];
            self.drag = Some(Drag {
                key: k,
                dx: self.px as i32 - w.x,
                dy: self.py as i32 - w.y,
            });
        }
    }

    pub fn maximize(&mut self, k: SKey, on: bool) {
        let Some(i) = self.win_index(k) else { return };
        let deco = if self.decorated(k) { TITLE } else { 0 };
        let g = self
            .surface(k)
            .map(|s| s.geo())
            .unwrap_or(Rect::new(0, 0, 0, 0));
        let win = &mut self.wins[i];
        let (w, h) = if on {
            if win.saved.is_none() {
                win.saved = Some((win.x, win.y, g.w, g.h));
            }
            win.x = 0;
            win.y = deco;
            (self.w, self.h - PANEL - deco)
        } else {
            match win.saved.take() {
                Some((x, y, w, h)) => {
                    win.x = x;
                    win.y = y;
                    (w, h)
                }
                None => return,
            }
        };
        self.configure(k, w, h);
        self.dirty = true;
    }

    pub fn minimize(&mut self, k: SKey) {
        if let Some(i) = self.win_index(k) {
            self.wins[i].minimized = true;
            if self.focus == Some(k) {
                let next = self.wins.iter().rev().find(|w| !w.minimized).map(|w| w.key);
                self.focus_window(next);
            }
            self.dirty = true;
        }
    }

    /// Raises `k` and gives it the keyboard.
    pub fn focus_window(&mut self, k: Option<SKey>) {
        if let Some(k) = k
            && let Some(i) = self.win_index(k)
        {
            let w = self.wins.remove(i);
            self.wins.push(Win {
                minimized: false,
                ..w
            });
        }
        if self.focus == k {
            return;
        }
        let old = self.focus;
        self.focus = k;
        let serial = self.next_serial();
        if let Some(o) = old {
            let kbs = self
                .clients
                .get(&o.c)
                .map(|c| c.keyboards.clone())
                .unwrap_or_default();
            for kb in kbs {
                self.send(o.c, Event::new(kb, 2).u32(serial).u32(o.s));
            }
            self.reconfigure(o);
        }
        if let Some(n) = k {
            let kbs = self
                .clients
                .get(&n.c)
                .map(|c| c.keyboards.clone())
                .unwrap_or_default();
            let m = self.mods;
            for kb in kbs {
                self.send(n.c, Event::new(kb, 1).u32(serial).u32(n.s).array(&[]));
                self.send(
                    n.c,
                    Event::new(kb, 4)
                        .u32(serial)
                        .u32(m.depressed())
                        .u32(0)
                        .u32(m.locked())
                        .u32(0),
                );
            }
            self.reconfigure(n);
        }
        self.dirty = true;
    }

    /// Sends a window its current size again (its activated state changed).
    fn reconfigure(&mut self, k: SKey) {
        if self.win_index(k).is_none() {
            return;
        }
        let g = self
            .surface(k)
            .map(|s| s.geo())
            .unwrap_or(Rect::new(0, 0, 0, 0));
        self.configure(k, g.w, g.h);
    }

    /// The surface under the pointer and the point on it.
    fn surface_at(&self, x: i32, y: i32) -> Option<(SKey, f64, f64)> {
        for p in self.pops.iter().rev() {
            if let (Some(s), Some((ox, oy))) = (self.surface(p.key), self.origin(p.key))
                && Rect::new(ox, oy, s.w, s.h).contains(x, y)
            {
                return Some((p.key, self.px - ox as f64, self.py - oy as f64));
            }
        }
        for w in self.wins.iter().rev().filter(|w| !w.minimized) {
            let (Some(s), Some((ox, oy))) = (self.surface(w.key), self.origin(w.key)) else {
                continue;
            };
            if s.geo().contains(x - ox, y - oy)
                || Rect::new(ox, oy, s.w, s.h).contains(x, y) && self.decorated(w.key)
            {
                return Some((w.key, self.px - ox as f64, self.py - oy as f64));
            }
        }
        None
    }

    fn window_at(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.wins.len()).rev().find(|&i| {
            let w = &self.wins[i];
            if w.minimized {
                return false;
            }
            let g = self
                .surface(w.key)
                .map(|s| s.geo())
                .unwrap_or(Rect::new(0, 0, 0, 0));
            let top = if self.decorated(w.key) { TITLE } else { 0 };
            Rect::new(w.x, w.y - top, g.w, g.h + top).contains(x, y)
        })
    }

    fn pointer_target(&mut self, target: Option<(SKey, f64, f64)>) {
        let t = self.now_ms();
        let new = target.map(|t| t.0);
        if new != self.ptr_focus {
            let serial = self.next_serial();
            if let Some(o) = self.ptr_focus {
                let ptrs = self
                    .clients
                    .get(&o.c)
                    .map(|c| c.pointers.clone())
                    .unwrap_or_default();
                for p in ptrs {
                    self.send(o.c, Event::new(p, 1).u32(serial).u32(o.s));
                    self.pointer_frame(o.c, p);
                }
            }
            if let Some((k, sx, sy)) = target {
                let ptrs = self
                    .clients
                    .get(&k.c)
                    .map(|c| c.pointers.clone())
                    .unwrap_or_default();
                for p in ptrs {
                    self.send(
                        k.c,
                        Event::new(p, 0).u32(serial).u32(k.s).fixed(sx).fixed(sy),
                    );
                    self.pointer_frame(k.c, p);
                }
            }
            self.ptr_focus = new;
        } else if let Some((k, sx, sy)) = target {
            let ptrs = self
                .clients
                .get(&k.c)
                .map(|c| c.pointers.clone())
                .unwrap_or_default();
            for p in ptrs {
                self.send(k.c, Event::new(p, 2).u32(t).fixed(sx).fixed(sy));
                self.pointer_frame(k.c, p);
            }
        }
    }

    fn pointer_frame(&mut self, c: Cid, p: u32) {
        if self.clients.get(&c).is_some_and(|cl| cl.ver(p) >= 5) {
            self.send(c, Event::new(p, 5));
        }
    }

    fn update_hover(&mut self) {
        let (x, y) = (self.px as i32, self.py as i32);
        let mut h = Hover::Nothing;
        if self.menu_open && self.menu_rect().contains(x, y) {
            h = (0..self.apps.len())
                .find(|&i| self.menu_item_rect(i).contains(x, y))
                .map_or(Hover::Nothing, Hover::MenuItem);
            if self.leave_rect().contains(x, y) {
                h = Hover::MenuLeave;
            }
        } else if y >= self.h - PANEL {
            if x < PANEL {
                h = Hover::Launcher;
            } else if let Some((wi, _)) = self
                .task_rects()
                .into_iter()
                .find(|(_, r)| r.contains(x, y))
            {
                h = Hover::Task(wi);
            } else if x > self.w - 120 {
                h = Hover::Clock;
            }
        } else if let Some(i) = self.window_at(x, y)
            && let Some((_, close, max, min)) = self.title_rects(i)
        {
            let k = self.wins[i].key;
            if close.contains(x, y) {
                h = Hover::Close(k);
            } else if max.contains(x, y) {
                h = Hover::Maximize(k);
            } else if min.contains(x, y) {
                h = Hover::Minimize(k);
            }
        }
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
    }

    pub fn pointer_motion(&mut self, dx: f64, dy: f64) {
        self.px = (self.px + dx).clamp(0.0, (self.w - 1) as f64);
        self.py = (self.py + dy).clamp(0.0, (self.h - 1) as f64);
        if let Some(d) = self.drag {
            if let Some(i) = self.win_index(d.key) {
                let top = if self.decorated(d.key) { TITLE } else { 0 };
                let w = &mut self.wins[i];
                w.x = self.px as i32 - d.dx;
                w.y = (self.py as i32 - d.dy).max(top);
                self.dirty = true;
            }
            return;
        }
        self.update_hover();
        let (x, y) = (self.px as i32, self.py as i32);
        let over_shell = y >= self.h - PANEL || self.menu_open && self.menu_rect().contains(x, y);
        let target = if over_shell {
            None
        } else {
            self.surface_at(x, y)
        };
        // Only the content area: the title bar belongs to the shell.
        let target = target.filter(|&(k, sx, sy)| {
            self.surface(k)
                .is_some_and(|s| Rect::new(0, 0, s.w, s.h).contains(sx as i32, sy as i32))
        });
        self.pointer_target(target);
    }

    pub fn pointer_button(&mut self, button: u16, down: bool) {
        let (x, y) = (self.px as i32, self.py as i32);
        if !down && self.drag.is_some() && button == BTN_LEFT {
            self.drag = None;
            return;
        }
        // The shell first: menu, panel, title bars.
        if self.menu_open {
            if down && button == BTN_LEFT {
                match self.hover {
                    Hover::MenuItem(i) => {
                        let cmd = self.apps[i].cmd.clone();
                        self.spawn(&cmd);
                        self.menu_open = false;
                    }
                    Hover::MenuLeave => self.quit = true,
                    Hover::Launcher => self.menu_open = false,
                    _ if !self.menu_rect().contains(x, y) => self.menu_open = false,
                    _ => {}
                }
                self.dirty = true;
            }
            return;
        }
        if y >= self.h - PANEL {
            if down && button == BTN_LEFT {
                match self.hover {
                    Hover::Launcher => {
                        self.menu_open = true;
                        self.menu = None;
                    }
                    Hover::Task(i) => {
                        let k = self.wins[i].key;
                        if self.focus == Some(k) && !self.wins[i].minimized {
                            self.minimize(k);
                        } else {
                            self.focus_window(Some(k));
                        }
                    }
                    _ => {}
                }
                self.dirty = true;
            }
            return;
        }
        // A click outside the popups closes them.
        if down && !self.pops.is_empty() {
            let inside = self.pops.iter().any(|p| {
                matches!((self.surface(p.key), self.origin(p.key)), (Some(s), Some((ox, oy))) if Rect::new(ox, oy, s.w, s.h).contains(x, y))
            });
            if !inside {
                self.dismiss_popups();
                return;
            }
        }
        if let Some(i) = self.window_at(x, y) {
            let k = self.wins[i].key;
            if down
                && button == BTN_LEFT
                && let Some((bar, close, max, min)) = self.title_rects(i)
                && bar.contains(x, y)
            {
                if close.contains(x, y) {
                    self.close(k);
                } else if max.contains(x, y) {
                    let on = self.wins[i].saved.is_none();
                    self.maximize(k, on);
                } else if min.contains(x, y) {
                    self.minimize(k);
                } else {
                    let double = self
                        .last_click
                        .is_some_and(|(t, lk)| lk == k && t.elapsed().as_millis() < 400);
                    self.last_click = Some((Instant::now(), k));
                    self.focus_window(Some(k));
                    if double {
                        let on = self.wins.last().is_some_and(|w| w.saved.is_none());
                        self.maximize(k, on);
                    } else {
                        self.begin_move(k);
                    }
                }
                return;
            }
            if down && self.focus != Some(k) {
                self.focus_window(Some(k));
            }
        } else if down {
            self.focus_window(None);
        }
        // Then the client under the pointer.
        if let Some(t) = self.ptr_focus {
            let serial = self.next_serial();
            let time = self.now_ms();
            let ptrs = self
                .clients
                .get(&t.c)
                .map(|c| c.pointers.clone())
                .unwrap_or_default();
            for p in ptrs {
                self.send(
                    t.c,
                    Event::new(p, 3)
                        .u32(serial)
                        .u32(time)
                        .u32(button as u32)
                        .u32(down as u32),
                );
                self.pointer_frame(t.c, p);
            }
        }
    }

    pub fn pointer_wheel(&mut self, v: i32) {
        if let Some(t) = self.ptr_focus {
            let time = self.now_ms();
            let ptrs = self
                .clients
                .get(&t.c)
                .map(|c| c.pointers.clone())
                .unwrap_or_default();
            for p in ptrs {
                self.send(
                    t.c,
                    Event::new(p, 4).u32(time).u32(0).fixed(-10.0 * v as f64),
                );
                self.pointer_frame(t.c, p);
            }
        }
    }

    fn dismiss_popups(&mut self) {
        let pops: Vec<SKey> = self.pops.iter().map(|p| p.key).collect();
        for k in pops.into_iter().rev() {
            if let Some(id) = self.surface(k).map(|s| s.popup) {
                self.send(k.c, Event::new(id, 1));
            }
        }
        self.dirty = true;
    }

    fn close(&mut self, k: SKey) {
        if let Some(t) = self.surface(k).map(|s| s.toplevel) {
            self.send(k.c, Event::new(t, 1));
        }
    }

    pub fn key(&mut self, code: u16, down: bool) {
        let mods_changed = self.mods.update(code, down);
        // The shell's own keys.
        if down {
            let m = self.mods;
            if code == key::BACKSPACE && m.ctrl && m.alt {
                self.quit = true;
                return;
            }
            if self.menu_open {
                let n = self.apps.len();
                match code {
                    key::ESC => self.menu_open = false,
                    key::DOWN => self.menu = Some(self.menu.map_or(0, |i| (i + 1) % n.max(1))),
                    key::UP => {
                        self.menu = Some(
                            self.menu
                                .map_or(n.saturating_sub(1), |i| (i + n - 1) % n.max(1)),
                        )
                    }
                    key::ENTER => {
                        if let Some(i) = self.menu {
                            let cmd = self.apps[i].cmd.clone();
                            self.spawn(&cmd);
                            self.menu_open = false;
                        }
                    }
                    _ => {}
                }
                self.dirty = true;
                return;
            }
            if code == key::TAB && m.alt {
                if self.wins.len() > 1 {
                    let k = self.wins[0].key;
                    self.focus_window(Some(k));
                }
                return;
            }
            if code == key::F4 && m.alt {
                if let Some(k) = self.focus {
                    self.close(k);
                }
                return;
            }
        } else if (code == key::LEFTMETA || code == key::RIGHTMETA)
            && !self.keys_down.iter().any(|&k| k != code as u32)
        {
            // The logo key alone opens the launcher, its first entry
            // chosen for Enter.
            self.menu_open = !self.menu_open;
            self.menu = Some(0);
            self.dirty = true;
        }
        if down {
            self.keys_down.push(code as u32);
        } else {
            self.keys_down.retain(|&k| k != code as u32);
        }
        let Some(f) = self.focus else { return };
        let serial = self.next_serial();
        let time = self.now_ms();
        let m = self.mods;
        let kbs = self
            .clients
            .get(&f.c)
            .map(|c| c.keyboards.clone())
            .unwrap_or_default();
        for kb in kbs {
            self.send(
                f.c,
                Event::new(kb, 3)
                    .u32(serial)
                    .u32(time)
                    .u32(code as u32)
                    .u32(down as u32),
            );
            if mods_changed {
                self.send(
                    f.c,
                    Event::new(kb, 4)
                        .u32(serial)
                        .u32(m.depressed())
                        .u32(0)
                        .u32(m.locked())
                        .u32(0),
                );
            }
        }
    }

    pub fn input(&mut self, ev: InEvent) {
        match (ev.ty, ev.code) {
            (input::EV_REL, input::REL_X) => self.pointer_motion(ev.value as f64, 0.0),
            (input::EV_REL, input::REL_Y) => self.pointer_motion(0.0, ev.value as f64),
            (input::EV_REL, input::REL_WHEEL) => self.pointer_wheel(ev.value),
            (input::EV_KEY, c) if (0x110..0x118).contains(&c) => {
                self.pointer_button(c, ev.value != 0)
            }
            (input::EV_KEY, c) if ev.value != 2 => self.key(c, ev.value != 0),
            _ => {}
        }
    }
}

/// Hours, minutes and a short date (UTC, or TZ offset in hours if
/// SEGDESK_TZ is set).
fn clock() -> (u64, u64, String) {
    let offset: i64 = std::env::var("SEGDESK_TZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        + offset * 3600;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u64;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let wd = DAYS[days.rem_euclid(7) as usize];
    (
        rem / 3600,
        rem % 3600 / 60,
        format!("{wd} {d} {}", MONTHS[(m - 1) as usize]),
    )
}

/// The arrow cursor, 64x64 premultiplied ARGB.
pub fn cursor_image() -> Vec<u32> {
    let mut px = vec![0u32; 64 * 64];
    // An outlined arrow: points of the outline polygon.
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
