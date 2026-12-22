//! The shell: the panel along the bottom (launcher, one
//! button per window, clock), the launcher menu, window title bars, and
//! what the mouse and keyboard do. How they look is in `look.rs`.

use crate::desk::*;
use crate::gfx::{Canvas, Rect};
use crate::input::{self, BTN_LEFT, Event as InEvent, key};
use crate::wire::Event;
use std::time::Instant;

pub const PANEL: i32 = 46;
pub const TITLE: i32 = 32;
const MENU_W: i32 = 380;
const ITEM_H: i32 = 46;
pub const MENU_HEAD: i32 = 72;
pub const MENU_FOOT: i32 = 46;
const TASK_W: i32 = 210;

impl Desk {
    pub(crate) fn task_rects(&self) -> Vec<(usize, Rect)> {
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

    pub(crate) fn menu_rect(&self) -> Rect {
        let h = MENU_HEAD + ITEM_H * self.apps.len() as i32 + MENU_FOOT + 12;
        Rect::new(6, self.h - PANEL - 6 - h, MENU_W, h)
    }

    pub(crate) fn menu_item_rect(&self, i: usize) -> Rect {
        let m = self.menu_rect();
        Rect::new(
            m.x + 8,
            m.y + MENU_HEAD + i as i32 * ITEM_H,
            m.w - 16,
            ITEM_H - 4,
        )
    }

    pub(crate) fn leave_rect(&self) -> Rect {
        let m = self.menu_rect();
        Rect::new(m.x + m.w - 118, m.y + m.h - MENU_FOOT, 110, MENU_FOOT - 10)
    }

    /// The launcher's Sleep button, left of Log out.
    pub(crate) fn sleep_rect(&self) -> Rect {
        let r = self.leave_rect();
        Rect::new(r.x - 88, r.y, 82, r.h)
    }

    /// The launcher's theme button, left of Sleep.
    pub(crate) fn theme_rect(&self) -> Rect {
        let m = self.menu_rect();
        Rect::new(m.x + 8, m.y + m.h - MENU_FOOT, 160, MENU_FOOT - 10)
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
        Some((bar, b(1), b(2), b(3)))
    }

    /// Draws everything into `self.frame`.
    pub fn compose(&mut self) {
        let mut frame = std::mem::take(&mut self.frame);
        frame.copy_from_slice(&self.wallpaper);
        let mut font = self.font.take();
        let mut bold = self.bold.take();
        if let Some(l) = &mut self.lock {
            let mut cv = Canvas::new(self.w, self.h, &mut frame);
            l.draw(&mut cv, self.theme, font.as_mut(), bold.as_mut());
        } else {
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
            } else if self.sleep_rect().contains(x, y) {
                h = Hover::MenuSleep;
            } else if self.theme_rect().contains(x, y) {
                h = Hover::MenuTheme;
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
        if self.lock.is_some() {
            return;
        }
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
        if let Some(l) = &mut self.lock {
            if down && button == BTN_LEFT {
                l.click(x, y);
                self.sleep |= std::mem::take(&mut l.sleep);
                self.dirty = true;
            }
            return;
        }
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
                    Hover::MenuSleep => {
                        self.menu_open = false;
                        self.sleep();
                    }
                    Hover::MenuTheme => {
                        let t = crate::theme::next(self.theme);
                        let _ = crate::theme::save(t);
                        self.theme_stamp = crate::theme::stamp();
                        self.set_theme(t);
                    }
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
            if code == key::BACKSPACE
                && m.ctrl
                && m.alt
                && !self.lock.as_ref().is_some_and(|l| l.greeter)
            {
                self.quit = true;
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
        } else if self.lock.is_some() {
            return;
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
pub(crate) fn clock() -> (u64, u64, String) {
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

pub use crate::look::cursor_image;
