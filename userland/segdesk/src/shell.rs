//! The shell: the panel along the bottom (launcher, one
//! button per window, clock), the launcher menu, window title bars, and
//! what the mouse and keyboard do. How they look is in `look.rs`.

use crate::desk::*;
use crate::gfx::{Canvas, Rect};
use crate::icons::Icon;
use crate::input::{self, BTN_LEFT, Event as InEvent, key};
use crate::wire::Event;
use std::time::Instant;

pub const PANEL: i32 = 46;
pub const TITLE: i32 = 32;
const MENU_W: i32 = 620;
const ITEM_H: i32 = 46;
pub const MENU_HEAD: i32 = 72;
pub const MENU_FOOT: i32 = 46;
const TASK_W: i32 = 210;

/// The ways out at the launcher's foot.
pub const LEAVE: [(Icon, &str); 4] = [
    (Icon::Moon, "Sleep"),
    (Icon::Reload, "Restart"),
    (Icon::Power, "Shut down"),
    (Icon::Leave, "Log out"),
];

impl Desk {
    /// Reads the launcher's list again if pacman has changed it.
    fn look_for_apps(&mut self) {
        let stamp = crate::apps::stamp();
        if stamp != self.apps_stamp {
            self.apps_stamp = stamp;
            self.apps = crate::apps::load();
        }
    }

    pub(crate) fn task_rects(&self) -> Vec<(usize, Rect)> {
        let mut shown: Vec<usize> = (0..self.wins.len()).collect();
        shown.sort_by_key(|&i| self.wins[i].opened);
        let left = PANEL + 6;
        let right = self.update_rect().map_or(self.status_left(), |r| r.x - 6);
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

    /// The button that tells of a newer SegOS, left of the clock.
    pub(crate) fn update_rect(&self) -> Option<Rect> {
        let there = self.news.load(std::sync::atomic::Ordering::Relaxed);
        let x = self.status_left() - 96;
        there.then(|| Rect::new(x, self.h - PANEL + 5, 92, PANEL - 10))
    }

    /// Where the battery and the clock begin.
    pub(crate) fn status_left(&self) -> i32 {
        self.w
            - if self.battery.now().is_some() {
                192
            } else {
                120
            }
    }

    /// The launcher's programs that match what was typed in it.
    pub(crate) fn menu_apps(&self) -> Vec<usize> {
        let find = self.menu_find.to_lowercase();
        let hit = |s: &str| s.to_lowercase().contains(&find);
        (0..self.apps.len())
            .filter(|&i| hit(&self.apps[i].name) || hit(&self.apps[i].comment))
            .collect()
    }

    pub(crate) fn menu_rect(&self) -> Rect {
        let rows = (self.apps.len() as i32 + 1) / 2;
        let h = MENU_HEAD + ITEM_H * rows + MENU_FOOT + 12;
        let w = MENU_W.min(self.w - 12);
        Rect::new(6, self.h - PANEL - 6 - h, w, h)
    }

    /// The place of the launcher's `i`th entry: two to a row.
    pub(crate) fn menu_item_rect(&self, i: usize) -> Rect {
        let m = self.menu_rect();
        let w = (m.w - 16) / 2;
        Rect::new(
            m.x + 8 + (i as i32 % 2) * w,
            m.y + MENU_HEAD + i as i32 / 2 * ITEM_H,
            w - 4,
            ITEM_H - 4,
        )
    }

    /// The launcher's theme button, then `LEAVE`'s.
    pub(crate) fn foot_rect(&self, i: usize) -> Rect {
        let m = self.menu_rect();
        let theme = 150;
        let w = (m.w - 16 - theme) / LEAVE.len() as i32;
        let y = m.y + m.h - MENU_FOOT;
        match i {
            0 => Rect::new(m.x + 8, y, theme - 4, MENU_FOOT - 10),
            _ => Rect::new(
                m.x + 8 + theme + w * (i as i32 - 1),
                y,
                w - 4,
                MENU_FOOT - 10,
            ),
        }
    }

    /// Whether a window has one size only, as dialogs do.
    fn fixed(&self, k: SKey) -> bool {
        self.surface(k)
            .is_some_and(|s| s.limits[0].0 > 0 && s.limits[0] == s.limits[1])
    }

    /// The title bar of window `i`, and its close, maximize and minimize
    /// buttons.
    pub(crate) fn title_rects(&self, i: usize) -> Option<(Rect, Rect, Rect, Rect)> {
        let win = &self.wins[i];
        if !self.decorated(win.key) {
            return None;
        }
        let g = self.surface(win.key)?.geo();
        let bar = Rect::new(win.x, win.y - TITLE, g.w, TITLE);
        let b = |n: i32| Rect::new(bar.x + bar.w - 30 * n - 4, bar.y + 4, 26, TITLE - 8);
        if self.fixed(win.key) {
            // Only to be closed.
            let none = Rect::new(bar.x, bar.y, 0, 0);
            return Some((bar, b(1), none, none));
        }
        Some((bar, b(1), b(2), b(3)))
    }

    /// Draws what changed into `self.frame`, and says which rows of it
    /// that is.
    pub fn compose(&mut self) -> (i32, i32) {
        let screen = Rect::new(0, 0, self.w, self.h);
        let damage = self.damage.take();
        let clip = if self.dirty || self.lock.is_some() {
            screen
        } else {
            match damage.and_then(|d| d.intersect(&screen)) {
                Some(c) => c,
                None => return (0, 0),
            }
        };
        let mut frame = std::mem::take(&mut self.frame);
        for y in clip.y..clip.y + clip.h {
            let at = (y * self.w + clip.x) as usize..(y * self.w + clip.x + clip.w) as usize;
            frame[at.clone()].copy_from_slice(&self.wallpaper[at]);
        }
        let mut font = self.font.take();
        let mut bold = self.bold.take();
        if let Some(l) = &mut self.lock {
            let mut cv = Canvas::new(self.w, self.h, &mut frame);
            l.draw(&mut cv, self.theme, font.as_mut(), bold.as_mut());
        } else {
            let mut cv = Canvas::new(self.w, self.h, &mut frame);
            cv.clip = clip;
            for i in 0..self.wins.len() {
                if !self.wins[i].minimized {
                    self.draw_window(&mut cv, i, font.as_mut(), bold.as_mut());
                }
            }
            if let Some(r) = self.drop_rect() {
                self.draw_drop(&mut cv, r);
            }
            for i in 0..self.pops.len() {
                let k = self.pops[i].key;
                self.draw_tree(&mut cv, k);
            }
            if self.panel() > 0 {
                self.draw_panel(&mut cv, font.as_mut(), bold.as_mut());
            }
            if self.menu_open {
                self.draw_menu(&mut cv, font.as_mut(), bold.as_mut());
            }
        }
        self.font = font;
        self.bold = bold;
        self.frame = frame;
        self.dirty = false;
        (clip.y, clip.y + clip.h)
    }

    /// A surface and its subsurfaces.
    pub(crate) fn draw_tree(&self, cv: &mut Canvas, k: SKey) {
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
        // The installer cannot be made smaller, and what it needs on a
        // small screen (800x600) is its buttons, bottom right.
        let installer = self.surface(k).is_some_and(|s| s.app_id == "seginstall");
        let (x, y) = if installer && (self.w < g.w || area_h - deco < g.h) {
            (x.min(self.w - g.w), y.min(area_h - g.h))
        } else {
            (x, y)
        };
        let opened = self.wins.iter().map(|w| w.opened + 1).max().unwrap_or(0);
        // One that starts maximized has most of the screen when restored.
        let saved = self.surface(k).is_some_and(|s| s.start_max).then_some((
            self.w / 8,
            area_h / 8 + deco,
            self.w * 3 / 4,
            area_h * 3 / 4,
        ));
        let full = self.surface(k).is_some_and(|s| s.full);
        // Its size when it no longer has the whole screen is its own.
        let before = full.then_some((x, y, 0, 0));
        let (x, y) = if full {
            (0, 0)
        } else if saved.is_some() {
            (0, deco)
        } else {
            (x, y)
        };
        self.wins.push(Win {
            key: k,
            x,
            y,
            minimized: false,
            opened,
            snap: saved.map(|_| Snap::Full),
            saved,
            before,
            anchor: (None, None),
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
                moved: false,
                to: None,
                edges: 0,
                from: (0, 0),
                asked: (0, 0),
            });
        }
    }

    /// Resizes `k` by `edges` until the button is let go.
    pub fn begin_resize(&mut self, k: SKey, edges: u32) {
        let (Some(i), Some(g)) = (self.win_index(k), self.surface(k).map(|s| s.geo())) else {
            return;
        };
        let w = &mut self.wins[i];
        if edges == 0 || w.snap == Some(Snap::Full) {
            return;
        }
        // One that filled a part of the screen has a size of its own now.
        (w.snap, w.saved) = (None, None);
        w.anchor = (
            (edges & 4 != 0).then_some(w.x + g.w),
            (edges & 1 != 0).then_some(w.y + g.h),
        );
        self.drag = Some(Drag {
            key: k,
            dx: self.px as i32,
            dy: self.py as i32,
            moved: true,
            to: None,
            edges,
            from: (g.w, g.h),
            asked: (g.w, g.h),
        });
    }

    /// Asks the window being resized for the size the pointer gives it.
    fn resize_drag(&mut self) {
        let Some(d) = self.drag.filter(|d| d.edges != 0) else {
            return;
        };
        let (mx, my) = (self.px as i32 - d.dx, self.py as i32 - d.dy);
        let grow = |less: u32, more: u32, by: i32| {
            if d.edges & less != 0 {
                -by
            } else if d.edges & more != 0 {
                by
            } else {
                0
            }
        };
        let want = (
            (d.from.0 + grow(4, 8, mx)).clamp(160, self.w),
            (d.from.1 + grow(1, 2, my)).clamp(80, self.h),
        );
        if want != d.asked {
            self.drag = Some(Drag { asked: want, ..d });
            self.configure(d.key, want.0, want.1);
        }
    }

    /// Keeps the edges a resize does not move where they were.
    pub fn keep_anchor(&mut self, k: SKey) {
        let (Some(i), Some(g)) = (self.win_index(k), self.surface(k).map(|s| s.geo())) else {
            return;
        };
        let w = &mut self.wins[i];
        if let Some(right) = w.anchor.0 {
            w.x = right - g.w;
        }
        if let Some(bottom) = w.anchor.1 {
            w.y = bottom - g.h;
        }
    }

    /// The edges of window `i` at (`x`, `y`), just outside it.
    fn edges_at(&self, i: usize, x: i32, y: i32) -> u32 {
        let w = &self.wins[i];
        if w.snap == Some(Snap::Full) || !self.decorated(w.key) {
            return 0;
        }
        let Some(g) = self.surface(w.key).map(|s| s.geo()) else {
            return 0;
        };
        let r = Rect::new(w.x, w.y - TITLE, g.w, g.h + TITLE);
        if r.contains(x, y) || !r.grow(GRIP).contains(x, y) {
            return 0;
        }
        // Near a corner both edges move.
        let near = 3 * GRIP;
        let edge = |on: bool, bit: u32| if on { bit } else { 0 };
        edge(y < r.y + near, 1)
            | edge(y >= r.y + r.h - near, 2)
            | edge(x < r.x + near, 4)
            | edge(x >= r.x + r.w - near, 8)
    }

    /// The place and size of `k`'s contents where it fills `snap`.
    fn snapped(&self, k: SKey, snap: Snap) -> Rect {
        let deco = if self.decorated(k) { TITLE } else { 0 };
        let r = snap.rect(self.w, self.h - PANEL);
        Rect::new(r.x, r.y + deco, r.w, r.h - deco)
    }

    /// Has a window on the screen fill a part of it, or gives it its own
    /// place back. Whatever comes of it, its program is sent a size: some
    /// (GTK's) draw nothing until they are.
    pub fn snap(&mut self, k: SKey, to: Option<Snap>) {
        let to = to.filter(|_| !self.fixed(k));
        let Some(i) = self.win_index(k) else { return };
        let Some((own, sent)) = self.surface(k).map(|s| (s.size_to_be(), s.sent)) else {
            return;
        };
        let place = to.map(|t| self.snapped(k, t));
        let win = &mut self.wins[i];
        win.anchor = (None, None);
        win.snap = to;
        let (w, h) = if let (Some(p), Some(t)) = (place, to) {
            if win.saved.is_none() {
                win.saved = Some((win.x, win.y, own.0, own.1));
            }
            (win.x, win.y) = (p.x, p.y);
            if t.right() {
                // One that takes less, or more, still ends at the edge.
                win.anchor.0 = Some(p.x + p.w);
            }
            (p.w, p.h)
        } else {
            match win.saved.take() {
                Some((x, y, w, h)) => {
                    (win.x, win.y) = (x, y);
                    (w, h)
                }
                // Restored already: the same again.
                None => sent,
            }
        };
        self.configure(k, w, h);
        self.dirty = true;
    }

    /// Moves the window that is dragged to the pointer.
    fn move_drag(&mut self) {
        let Some(mut d) = self.drag.filter(|d| d.edges == 0) else {
            return;
        };
        let Some(i) = self.win_index(d.key) else {
            return;
        };
        let (x, y) = (self.px as i32, self.py as i32);
        if !d.moved {
            let w = &self.wins[i];
            let still = (x - d.dx - w.x).abs() < 8 && (y - d.dy - w.y).abs() < 8;
            if w.snap.is_some() && still {
                return;
            }
            d.moved = true;
            if w.snap.is_some() {
                // It has its own size again, with the pointer as far along
                // its title bar as before.
                let wide = self.surface(d.key).map_or(1, |s| s.geo().w).max(1);
                let own = w.saved.map_or(wide, |s| s.2);
                d.dx = d.dx * own / wide;
                self.snap(d.key, None);
            }
        }
        let top = if self.decorated(d.key) { TITLE } else { 0 };
        let area = self.h - PANEL;
        d.to = Snap::at(x, y, self.w, area).filter(|_| !self.fixed(d.key));
        let w = &mut self.wins[i];
        w.anchor = (None, None);
        (w.x, w.y) = (x - d.dx, (y - d.dy).max(top));
        self.drag = Some(d);
        self.dirty = true;
    }

    /// The part of the screen the dragged window goes to if let go now.
    pub(crate) fn drop_rect(&self) -> Option<Rect> {
        let to = self.drag?.to?;
        Some(to.rect(self.w, self.h - PANEL))
    }

    /// The keys for the volume and the screen's light; false for others.
    fn media_key(&mut self, code: u16) -> bool {
        match code {
            key::MUTE => self.spawn("amixer -q sset Master toggle"),
            key::QUIETER => self.spawn("amixer -q sset Master 5%-"),
            key::LOUDER => self.spawn("amixer -q sset Master 5%+ unmute"),
            key::DARKER | key::BRIGHTER => {
                if let Err(e) = crate::battery::light(code == key::BRIGHTER) {
                    eprintln!("segdesk: the screen's light: {e}");
                }
            }
            _ => return false,
        }
        true
    }

    /// Writes a picture of the screen to the user's Pictures.
    fn screenshot(&self) {
        let home = std::env::var("HOME").unwrap_or("/root".into());
        let dir = format!("{home}/Pictures");
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let file = format!("{dir}/Screenshot-{secs}.png");
        let png = crate::png::encode(self.w as u32, self.h as u32, &self.frame);
        match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, png)) {
            Ok(()) => println!("segdesk: {file}"),
            Err(e) => eprintln!("segdesk: {file}: {e}"),
        }
    }

    /// The size of a maximized window's contents.
    pub fn full_size(&self, k: SKey) -> (i32, i32) {
        if self.surface(k).is_some_and(|s| s.full) {
            return (self.w, self.h);
        }
        let deco = if self.decorated(k) { TITLE } else { 0 };
        (self.w, self.h - PANEL - deco)
    }

    /// How much of the screen the panel takes: nothing while a window in
    /// front has all of it.
    pub fn panel(&self) -> i32 {
        let front = self.wins.iter().rev().find(|w| !w.minimized);
        let full = front.and_then(|w| self.surface(w.key));
        if full.is_some_and(|s| s.full) && !self.menu_open {
            0
        } else {
            PANEL
        }
    }

    /// Gives a window the whole screen, or its place back.
    pub fn fullscreen(&mut self, k: SKey, on: bool) {
        let Some(s) = self.surface_mut(k) else { return };
        let (was, configured, sent) = (s.full, s.configured, s.sent);
        let g = s.geo();
        s.full = on;
        let Some(i) = self.win_index(k) else {
            if configured {
                let (w, h) = self.default_size(k);
                self.configure(k, w, h);
            }
            return;
        };
        let all = self.full_size(k);
        let part = self.wins[i].snap.map(|p| self.snapped(k, p));
        let win = &mut self.wins[i];
        win.anchor = (None, None);
        let (w, h) = if on {
            if !was {
                win.before = Some((win.x, win.y, g.w, g.h));
            }
            (win.x, win.y) = (0, 0);
            all
        } else {
            match (win.before.take(), part) {
                (Some(_), Some(p)) => {
                    (win.x, win.y) = (p.x, p.y);
                    (p.w, p.h)
                }
                (Some((x, y, w, h)), _) => {
                    (win.x, win.y) = (x, y);
                    (w, h)
                }
                _ => sent,
            }
        };
        self.configure(k, w, h);
        self.dirty = true;
    }

    /// Maximizes or restores a window.
    pub fn maximize(&mut self, k: SKey, on: bool) {
        if self.win_index(k).is_some() {
            return self.snap(k, on.then_some(Snap::Full));
        }
        let on = on && !self.fixed(k);
        let Some(s) = self.surface_mut(k) else { return };
        s.start_max = on;
        // Before its first commit it is sent no size.
        if s.configured {
            let (w, h) = self.default_size(k);
            self.configure(k, w, h);
        }
    }

    /// What the button in the title bar, and a double click on it, do.
    fn maximize_or_not(&mut self, k: SKey) {
        let is = self.win_index(k).and_then(|i| self.wins[i].snap);
        self.maximize(k, is != Some(Snap::Full));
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
        // Behind the lock screen nobody gets the keyboard.
        if self.focus == k || k.is_some() && self.lock.is_some() {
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
            if old.is_none_or(|o| o.c != n.c) {
                self.offer_selection(n.c);
            }
        }
        self.dirty = true;
    }

    /// Sends a window its current size again (its activated state changed).
    fn reconfigure(&mut self, k: SKey) {
        if self.win_index(k).is_none() {
            return;
        }
        let (w, h) = self.surface(k).map_or((0, 0), |s| s.size_to_be());
        self.configure(k, w, h);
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
            Rect::new(w.x, w.y - top, g.w, g.h + top).contains(x, y) || self.edges_at(i, x, y) != 0
        })
    }

    fn pointer_target(&mut self, target: Option<(SKey, f64, f64)>) {
        let t = self.now_ms();
        let new = target.map(|t| t.0);
        if new != self.ptr_focus {
            // Another window, another pointer: until it says which.
            self.held = 0;
            self.pointer = Pointer::Shape(1);
            self.cursor_changed = true;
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
            h = (0..self.menu_apps().len())
                .find(|&i| self.menu_item_rect(i).contains(x, y))
                .map_or(Hover::Nothing, Hover::MenuItem);
            if let Some(i) = (0..=LEAVE.len()).find(|&i| self.foot_rect(i).contains(x, y)) {
                h = Hover::MenuFoot(i);
            }
        } else if y >= self.h - self.panel() {
            if x < PANEL {
                h = Hover::Launcher;
            } else if let Some((wi, _)) = self
                .task_rects()
                .into_iter()
                .find(|(_, r)| r.contains(x, y))
            {
                h = Hover::Task(wi);
            } else if self.update_rect().is_some_and(|r| r.contains(x, y)) {
                h = Hover::Update;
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

    /// A program's choice of pointer: while it is over its window.
    pub fn set_pointer(&mut self, c: Cid, p: Pointer) {
        if self.ptr_focus.is_some_and(|f| f.c == c) && self.pointer != p {
            self.pointer = p;
            self.cursor_changed = true;
        }
    }

    /// The pointer's picture, 64x64, and the point in it that points.
    pub fn pointer_image(&self) -> (Vec<u32>, (i32, i32)) {
        let mut px = vec![0; 64 * 64];
        match self.pointer {
            Pointer::Shape(n) => crate::look::shape_image(n, self.theme.pixel),
            Pointer::Hidden => (px, (0, 0)),
            Pointer::Surface(k, x, y) => {
                if let Some(s) = self.surface(k) {
                    let w = s.w.min(64) as usize;
                    for r in 0..s.h.min(64) as usize {
                        let from = r * s.w as usize;
                        px[r * 64..r * 64 + w].copy_from_slice(&s.pix[from..from + w]);
                    }
                }
                (px, (x, y))
            }
        }
    }

    /// Lets the wishes for the pointer count that may count now: those
    /// of the window that has pointer and keyboard.
    pub fn check_constraints(&mut self) {
        let free = self.lock.is_none() && !self.menu_open && self.drag.is_none();
        for i in 0..self.constraints.len() {
            let l = &self.constraints[i];
            let k = SKey { c: l.c, s: l.s };
            let on = free
                && self.ptr_focus == Some(k)
                && self.focus.is_some_and(|f| f.c == l.c)
                && (l.on || !self.constraints.iter().any(|m| m.on));
            if on != l.on {
                let (c, id) = (l.c, l.id);
                self.constraints[i].on = on;
                self.send(c, Event::new(id, !on as u16));
            }
        }
    }

    pub fn end_constraint(&mut self, c: Cid, id: u32) {
        let mine = |l: &Constraint| (l.c, l.id) == (c, id);
        let Some(i) = self.constraints.iter().position(mine) else {
            return;
        };
        let l = self.constraints.remove(i);
        let origin = self.origin(SKey { c: l.c, s: l.s });
        if let (true, Some((x, y)), Some((ox, oy))) = (l.on, l.hint, origin) {
            self.px = (ox as f64 + x).clamp(0.0, (self.w - 1) as f64);
            self.py = (oy as f64 + y).clamp(0.0, (self.h - 1) as f64);
            self.cursor_changed = true;
        }
    }

    /// Tells how far the mouse moved, whatever the pointer does.
    fn relative_motion(&mut self, dx: f64, dy: f64) {
        let Some(f) = self.ptr_focus else { return };
        let Some(cl) = self.clients.get(&f.c) else {
            return;
        };
        let us = self.start.elapsed().as_micros() as u64;
        for r in cl.relatives.clone() {
            self.send(
                f.c,
                Event::new(r, 0)
                    .u32((us >> 32) as u32)
                    .u32(us as u32)
                    .fixed(dx)
                    .fixed(dy)
                    .fixed(dx)
                    .fixed(dy),
            );
        }
        let Some(cl) = self.clients.get(&f.c) else {
            return;
        };
        if self.constraints.iter().any(|l| l.on && !l.confine) && !cl.relatives.is_empty() {
            for p in cl.pointers.clone() {
                self.pointer_frame(f.c, p);
            }
        }
    }

    pub fn pointer_motion(&mut self, dx: f64, dy: f64) {
        if (dx, dy) != (0.0, 0.0) {
            self.relative_motion(dx, dy);
        }
        if self.constraints.iter().any(|l| l.on && !l.confine) {
            return;
        }
        let was = (self.px, self.py);
        self.px = (self.px + dx).clamp(0.0, (self.w - 1) as f64);
        self.py = (self.py + dy).clamp(0.0, (self.h - 1) as f64);
        if self.lock.is_some() {
            return;
        }
        if let Some(d) = self.drag {
            if d.edges != 0 {
                self.resize_drag();
            } else {
                self.move_drag();
            }
            return;
        }
        if self.constraints.iter().any(|l| l.on)
            && let Some(k) = self.ptr_focus
            && let (Some(s), Some((ox, oy))) = (self.surface(k), self.origin(k))
        {
            // Not out of its window.
            let g = s.geo();
            let (x, y) = ((ox + g.x) as f64, (oy + g.y) as f64);
            if g.w > 0 && g.h > 0 {
                self.px = self.px.clamp(x, x + (g.w - 1) as f64);
                self.py = self.py.clamp(y, y + (g.h - 1) as f64);
            } else {
                (self.px, self.py) = was;
            }
        }
        if self.held > 0
            && let Some(k) = self.ptr_focus
            && let Some((ox, oy)) = self.origin(k)
        {
            // What began in a window goes on there, outside it too.
            let at = (self.px - ox as f64, self.py - oy as f64);
            return self.pointer_target(Some((k, at.0, at.1)));
        }
        self.update_hover();
        let (x, y) = (self.px as i32, self.py as i32);
        let over_shell =
            y >= self.h - self.panel() || self.menu_open && self.menu_rect().contains(x, y);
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
        self.logo_alone = false;
        let (x, y) = (self.px as i32, self.py as i32);
        if let Some(l) = &mut self.lock {
            if down && button == BTN_LEFT {
                l.click(x, y);
                self.sleep |= std::mem::take(&mut l.sleep);
                self.dirty = true;
            }
            return;
        }
        if !down && self.drag.is_some() && button == BTN_LEFT {
            let d = self.drag.take();
            if d.is_some_and(|d| d.moved) {
                // (Not the first half of a double click.)
                self.last_click = None;
            }
            if let Some((k, to)) = d.and_then(|d| Some((d.key, d.to?))) {
                self.snap(k, Some(to));
            }
            // (The window's program saw the button go down, if it asked for
            // this: the pointer comes to it anew.)
            self.held = 0;
            self.pointer_target(None);
            self.pointer_motion(0.0, 0.0);
            return;
        }
        if self.held > 0 {
            return self.client_button(button, down);
        }
        // The shell first: menu, panel, title bars.
        if self.menu_open {
            if down && button == BTN_LEFT {
                match self.hover {
                    Hover::MenuItem(i) => self.menu_start(i),
                    Hover::MenuFoot(0) => {
                        let t = crate::theme::next(self.theme);
                        let _ = crate::theme::save(t);
                        self.theme_stamp = crate::theme::stamp();
                        self.set_theme(t);
                    }
                    Hover::MenuFoot(1) => {
                        self.menu_open = false;
                        self.sleep();
                    }
                    Hover::MenuFoot(i @ 2..=3) => {
                        self.menu_open = false;
                        let how = if i == 2 { "restart" } else { "poweroff" };
                        self.spawn(&format!("/usr/bin/segauth {how}"));
                    }
                    Hover::MenuFoot(_) => self.quit = true,
                    Hover::Launcher => self.menu_open = false,
                    _ if !self.menu_rect().contains(x, y) => self.menu_open = false,
                    Hover::Update => self.spawn(crate::news::UPDATE),
                    _ => {}
                }
                self.dirty = true;
            }
            return;
        }
        if y >= self.h - self.panel() {
            if down {
                self.dismiss_popups();
            }
            if down && button == BTN_LEFT {
                match self.hover {
                    Hover::Launcher => {
                        self.menu_open = true;
                        self.look_for_apps();
                        self.menu = None;
                        self.menu_find.clear();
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
        // A click on what is not their program's closes popups; its own
        // clicks it gets, and knows itself what they mean for its menus.
        // (Never is one lost: a button's tooltip is a popup too.)
        let theirs = |d: &Desk| {
            let over = d.ptr_focus.map(|f| f.c);
            d.pops.iter().any(|p| Some(p.key.c) != over)
        };
        if down && theirs(self) {
            self.dismiss_popups();
        }
        let pop = |k| self.pops.iter().any(|p| p.key == k);
        if self.ptr_focus.is_some_and(pop) {
            return self.client_button(button, down);
        }
        if let Some(i) = self.window_at(x, y) {
            let k = self.wins[i].key;
            let edges = self.edges_at(i, x, y);
            if edges != 0 {
                if down && button == BTN_LEFT {
                    self.focus_window(Some(k));
                    self.begin_resize(k, edges);
                }
                return;
            }
            if down
                && button == BTN_LEFT
                && let Some((bar, close, max, min)) = self.title_rects(i)
                && bar.contains(x, y)
            {
                if close.contains(x, y) {
                    self.close(k);
                } else if max.contains(x, y) {
                    self.maximize_or_not(k);
                } else if min.contains(x, y) {
                    self.minimize(k);
                } else {
                    let double = self
                        .last_click
                        .is_some_and(|(t, lk)| lk == k && t.elapsed().as_millis() < 400);
                    self.last_click = Some((Instant::now(), k));
                    self.focus_window(Some(k));
                    if double {
                        self.maximize_or_not(k);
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
        self.client_button(button, down);
    }

    /// A button for the client under the pointer.
    fn client_button(&mut self, button: u16, down: bool) {
        if let Some(t) = self.ptr_focus {
            let was = self.held;
            self.held = if down { was + 1 } else { was.saturating_sub(1) };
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
            if was > 0 && self.held == 0 {
                // Now it is where it is.
                self.pointer_motion(0.0, 0.0);
            }
        }
    }

    pub fn pointer_wheel(&mut self, v: i32) {
        if self.lock.is_some() {
            return;
        }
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
            self.logo_alone = matches!(code, key::LEFTMETA | key::RIGHTMETA);
            if code == key::BACKSPACE
                && m.ctrl
                && m.alt
                && !self.lock.as_ref().is_some_and(|l| l.greeter)
            {
                self.quit = true;
                return;
            }
            if self.media_key(code) {
                return;
            }
            if code == key::POWER {
                self.sleep();
                return;
            }
            if let Some(l) = &mut self.lock {
                l.key(code, m.depressed() | m.locked());
                self.dirty = true;
                return;
            }
            if code == key::L && m.logo && self.lock_session() {
                return;
            }
            if self.menu_open {
                let n = self.menu_apps().len().max(1);
                let at = self.menu;
                let go = |by: usize| Some(at.map_or(0, |i| (i + by) % n));
                match code {
                    key::ESC => self.menu_open = false,
                    key::RIGHT | key::TAB => self.menu = go(1),
                    key::LEFT => self.menu = go(n - 1),
                    key::DOWN => self.menu = go(2.min(n)),
                    key::UP => self.menu = go(n.saturating_sub(2)),
                    key::ENTER => self.menu_start(self.menu.unwrap_or(0)),
                    key::BACKSPACE => {
                        self.menu_find.pop();
                        self.menu = Some(0);
                    }
                    _ => {
                        let mods = m.depressed() | m.locked();
                        if let [c @ 0x20..0x7f] =
                            crate::segterm::key_bytes(code as u32, mods, false)[..]
                        {
                            self.menu_find.push(c as char);
                            self.menu = Some(0);
                        }
                    }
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
            if code == key::PRINT {
                self.screenshot();
                return;
            }
            if m.logo {
                let tiled = match (code, self.focus) {
                    (key::LEFT | key::RIGHT | key::UP | key::DOWN, Some(k)) => {
                        let from = self.win_index(k).and_then(|i| self.wins[i].snap);
                        self.snap(k, Snap::go(from, code));
                        true
                    }
                    (key::D, _) => {
                        for w in &mut self.wins {
                            w.minimized = true;
                        }
                        self.focus_window(None);
                        true
                    }
                    (key::E, _) => {
                        self.spawn("segfiles");
                        true
                    }
                    (key::T, _) => {
                        self.spawn("segterm");
                        true
                    }
                    _ => false,
                };
                if tiled {
                    self.dirty = true;
                    return;
                }
            }
            if code == key::F4 && m.alt {
                if let Some(k) = self.focus {
                    self.close(k);
                }
                return;
            }
        } else if self.lock.is_some() {
            return;
        } else if (code == key::LEFTMETA || code == key::RIGHTMETA) && self.logo_alone {
            // The logo key alone opens the launcher, its first entry
            // chosen for Enter.
            self.menu_open = !self.menu_open;
            self.look_for_apps();
            self.menu = Some(0);
            self.menu_find.clear();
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

    /// Starts the launcher's `i`th program shown.
    fn menu_start(&mut self, i: usize) {
        if let Some(&app) = self.menu_apps().get(i) {
            let cmd = self.apps[app].cmd.clone();
            self.spawn(&cmd);
            self.menu_open = false;
        }
    }

    /// Suspends the machine, the session locked.
    pub fn sleep(&mut self) {
        if self.lock.is_none() {
            self.lock_session();
        }
        self.sleep = true;
        self.dirty = true;
    }

    /// Covers the session until its user's password is typed. A user
    /// without one (the live disc's root) has no lock.
    fn lock_session(&mut self) -> bool {
        let Some(l) = crate::lock::Lock::session() else {
            return false;
        };
        self.pointer_target(None);
        self.focus_window(None);
        self.dismiss_popups();
        self.keys_down.clear();
        self.menu_open = false;
        self.drag = None;
        println!("segdesk: locked");
        self.lock = Some(l);
        self.dirty = true;
        true
    }

    /// Moves the lock screen on; true while it waits for an answer.
    pub fn check_lock(&mut self) -> bool {
        use crate::lock::Step;
        match self.lock.as_mut().map(|l| l.step()) {
            Some(Step::Waiting) => true,
            Some(Step::Changed) => {
                self.dirty = true;
                true
            }
            Some(Step::Open) => {
                println!("segdesk: unlocked");
                self.lock = None;
                self.dirty = true;
                let next = self.wins.iter().rev().find(|w| !w.minimized).map(|w| w.key);
                self.focus_window(next);
                false
            }
            Some(Step::Chosen) => {
                self.quit = true;
                false
            }
            _ => false,
        }
    }

    pub fn input(&mut self, ev: InEvent) {
        match (ev.ty, ev.code) {
            (input::EV_REL, input::REL_X) => self.pointer_motion(ev.value as f64, 0.0),
            (input::EV_REL, input::REL_Y) => self.pointer_motion(0.0, ev.value as f64),
            (input::EV_ABS, a @ 0..=1) => {
                let at = ev.value as f64 / input::ABS_MAX as f64;
                if a == 0 {
                    self.pointer_motion(at * (self.w - 1) as f64 - self.px, 0.0);
                } else {
                    self.pointer_motion(0.0, at * (self.h - 1) as f64 - self.py);
                }
            }
            (input::EV_REL, input::REL_WHEEL) => self.pointer_wheel(ev.value),
            (input::EV_KEY, c) if (0x110..0x118).contains(&c) => {
                self.pointer_button(c, ev.value != 0)
            }
            (input::EV_KEY, c) if ev.value != 2 => self.key(c, ev.value != 0),
            _ => {}
        }
    }
}

/// Hours, minutes and a short date, in the time zone of the settings.
pub(crate) fn clock() -> (u64, u64, String) {
    let offset = crate::theme::offset() * 60;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        + offset;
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
