//! A full-screen window's pictures go to the screen as they are, when
//! nothing else is to be seen: a game's frames are then neither copied nor
//! drawn again, by the processor or the graphics card.
//!
//! The buffer of such a picture is its program's again only once another
//! one is on the screen.

use crate::copier::Source;
use crate::desk::{Buffer, Desk, Role, SKey};
use crate::drm::{Fb, Importer};
use crate::gfx::Rect;
use crate::proto::SHM_XRGB;
use crate::wire::Event;
use std::rc::Rc;

/// A program's buffer that is on the screen, or will be.
pub struct Held {
    c: u32,
    id: u32,
    buf: Buffer,
    fb: Rc<Fb>,
}

#[derive(Default)]
pub struct Direct {
    /// Makes buffers ones the screen can show; None if it cannot.
    pub importer: Option<Importer>,
    /// The window whose last picture goes to the screen as it is. (Its
    /// surface does not have that picture.)
    next: Option<(SKey, Rc<Held>)>,
    /// That picture was not given to the screen yet.
    new: bool,
    /// What the screen shows, and what it changes to.
    shown: Option<Rc<Held>>,
    coming: Option<Rc<Held>>,
    /// It was said that this works.
    said: bool,
}

impl Desk {
    /// Whether there is nothing on the screen but this window's picture.
    fn alone(&self, k: SKey) -> bool {
        let front = self.wins.iter().rev().find(|w| !w.minimized);
        let screen = Rect::new(0, 0, self.w, self.h);
        front.is_some_and(|w| w.key == k)
            && self.origin(k) == Some((0, 0))
            && self.surface(k).is_some_and(|s| {
                let whole = Rect::new(0, 0, s.w, s.h) == screen;
                s.full && whole && s.children.is_empty() && s.role == Role::Toplevel
            })
            && self.panel() == 0
            && self.lock.is_none()
            && self.pops.is_empty()
            && self.carried.is_none()
            && self.captures.is_empty()
            && self.level.is_none()
            && self.drop_rect().is_none()
            && !(self.menu_open || self.quick || self.texts || self.sleep)
            && self.banners().is_empty()
    }

    /// The picture that a commit of `k` brings, if it can go to the screen
    /// as it is.
    fn whole_screen(&self, k: SKey) -> Option<Rc<Held>> {
        let importer = self.direct.importer.as_ref()?;
        let cl = self.clients.get(&k.c)?;
        let s = cl.surfaces.get(&k.s)?;
        let id = s.attach??;
        let buf = cl.buffers.get(&id)?;
        let mut pool = buf.pool.borrow_mut();
        let (format, modifier) = pool.gpu?;
        // (The first one of a new size is drawn: much depends on it.)
        if (buf.w, buf.h) != (self.w, self.h)
            || buf.format != SHM_XRGB
            || !s.view_next.whole(buf.w, buf.h)
            || !self.alone(k)
        {
            return None;
        }
        let from = Source {
            fd: pool.fd,
            w: buf.w,
            h: buf.h,
            offset: buf.offset,
            stride: buf.stride,
            format,
            modifier,
            map: None,
        };
        let fb = pool.fb.get_or_insert_with(|| importer(&from).map(Rc::new));
        let fb = fb.clone()?;
        drop(pool);
        // One that is still held is given back once.
        let d = &self.direct;
        let next = d.next.as_ref().map(|n| &n.1);
        let mut held = [next, d.shown.as_ref(), d.coming.as_ref()]
            .into_iter()
            .flatten();
        let same = held.find(|h| h.c == k.c && h.id == id && Rc::ptr_eq(&h.buf.pool, &buf.pool));
        Some(same.cloned().unwrap_or_else(|| {
            Rc::new(Held {
                c: k.c,
                id,
                buf: buf.clone(),
                fb,
            })
        }))
    }

    /// Takes a commit's picture for the screen. False: it is to be copied,
    /// like others.
    pub fn commit_direct(&mut self, k: SKey) -> bool {
        let ours = self.direct.next.as_ref().is_some_and(|n| n.0 == k);
        let Some(s) = self.surface(k) else {
            return false;
        };
        if s.attach.is_none() {
            // Nothing new to show. But what it says of the picture now
            // may not fit any more.
            if ours && s.view_next != s.view {
                self.land();
            }
            return false;
        }
        let Some(held) = self.whole_screen(k) else {
            if ours {
                // (The new picture is copied right after this.)
                let old = self.direct.next.take();
                self.give_back(old.map(|n| n.1));
                self.dirty = true;
            }
            return false;
        };
        if let Some(s) = self.surface_mut(k) {
            s.attach = None;
            s.view = s.view_next;
            s.raw = Default::default();
            if let Some(i) = s.input_next.take() {
                s.input = i;
            }
            let pending = std::mem::take(&mut s.frames_pending);
            s.frames.extend(pending);
        }
        let old = self.direct.next.replace((k, held));
        self.direct.new = true;
        self.give_back(old.map(|n| n.1));
        true
    }

    /// Tells its program that a buffer is free, if nothing needs it.
    fn give_back(&mut self, h: Option<Rc<Held>>) {
        let Some(Ok(h)) = h.map(Rc::try_unwrap) else {
            return;
        };
        // (Its number may be another buffer's by now.)
        let buffers = self.clients.get(&h.c).map(|c| &c.buffers);
        if buffers
            .and_then(|b| b.get(&h.id))
            .is_some_and(|b| Rc::ptr_eq(&b.pool, &h.buf.pool))
        {
            self.send(h.c, Event::new(h.id, 0));
        }
    }

    /// The picture is the desktop's to draw again: its window gets it.
    pub fn land(&mut self) {
        let Some((k, h)) = self.direct.next.take() else {
            return;
        };
        if let Some(s) = (self.clients.get_mut(&k.c)).and_then(|c| c.surfaces.get_mut(&k.s)) {
            crate::proto::copy_buffer(&h.buf, s, &mut self.copier);
        }
        self.dirty = true;
        self.give_back(Some(h));
    }

    /// Whether the desktop need not be drawn, since a window's own picture
    /// is all there is to see.
    pub fn undrawn(&mut self) -> bool {
        let Some((k, _)) = self.direct.next else {
            return false;
        };
        if !self.alone(k) {
            self.land();
            return false;
        }
        (self.dirty, self.damage) = (false, None);
        true
    }

    /// Gives the screen the window's new picture, if there is one.
    pub fn show_direct(&mut self, show: impl FnOnce(&Fb) -> bool) {
        let Some((_, h)) = self.direct.next.as_ref().filter(|_| self.direct.new) else {
            return;
        };
        self.direct.new = false;
        let h = h.clone();
        if !show(&h.fb) {
            // It will not take the next one either.
            self.direct.importer = None;
            drop(h);
            self.land();
            return;
        }
        if !std::mem::replace(&mut self.direct.said, true) {
            eprintln!("segdesk: a full-screen program's pictures go straight to the screen");
        }
        self.direct.coming = Some(h);
    }

    /// The screen shows what it was given last: the one before is free.
    pub fn screen_changed(&mut self) {
        let old = std::mem::replace(&mut self.direct.shown, self.direct.coming.take());
        self.give_back(old);
    }

    /// Whether a window's picture waits for the screen.
    pub fn direct_waits(&self) -> bool {
        self.direct.next.is_some() && self.direct.new
    }

    /// Whether a program waits to be told that its picture was shown.
    pub fn frames_wait(&self) -> bool {
        let Some((k, _)) = self.direct.next else {
            return false;
        };
        self.surface(k).is_some_and(|s| !s.frames.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::tests::Tester;
    use crate::desk::{FORMATS, Pool};
    use crate::sys::{self, Map};
    use std::cell::RefCell;

    const W: i32 = 1280;
    const H: i32 = 800;

    /// A buffer of the graphics card's, of one colour.
    fn buffer(t: &mut Tester, w: i32, h: i32, colour: u32) -> u32 {
        let len = (w * h * 4) as usize;
        let fd = sys::memfd(len).unwrap();
        let mut map = Map::new(fd, len, 0, true).unwrap();
        map.words_mut().fill(colour);
        let pool = Pool {
            map: Some(map),
            fd,
            gpu: Some((FORMATS[2].0, 0)),
            slot: None,
            fb: None,
        };
        let id = t.id();
        let b = Buffer {
            pool: Rc::new(RefCell::new(pool)),
            offset: 0,
            w,
            h,
            stride: w as usize * 4,
            format: SHM_XRGB,
        };
        t.d.clients.get_mut(&1).unwrap().buffers.insert(id, b);
        id
    }

    fn draw(t: &mut Tester, k: SKey, b: u32) {
        t.ask(k.s, 1, &[b, 0, 0]);
        t.ask(k.s, 6, &[]);
    }

    /// What was given to the screen, whose flip then ends.
    fn flip(t: &mut Tester) -> Option<u32> {
        let mut id = None;
        t.d.show_direct(|fb| {
            id = Some(fb.id);
            true
        });
        id
    }

    fn free(t: &mut Tester, of: &[u32]) -> Vec<u32> {
        let told = t.told();
        let all = told.iter().filter(|e| e.1 == 0 && of.contains(&e.0));
        all.map(|e| e.0).collect()
    }

    /// A window with the whole screen, whose pictures go there directly.
    fn game() -> (Tester, SKey, [u32; 3]) {
        let mut t = Tester::new();
        let (k, _) = t.window(300, 200, None);
        t.d.copier = crate::copier::Copier::new(None);
        t.d.fullscreen(k, true);
        let ids = std::cell::Cell::new(0);
        t.d.direct.importer = Some(Box::new(move |_| {
            ids.set(ids.get() + 1);
            Some(Fb::none(ids.get()))
        }));
        let all = [1, 2, 3].map(|c| buffer(&mut t, W, H, c));
        // The first is drawn, and its size known.
        draw(&mut t, k, all[0]);
        assert!(!t.d.undrawn());
        t.d.compose();
        assert_eq!(free(&mut t, &all), [all[0]]);
        (t, k, all)
    }

    #[test]
    fn a_games_pictures_go_to_the_screen_as_they_are() {
        let (mut t, k, [a, b, c]) = game();
        let all = [a, b, c];
        draw(&mut t, k, b);
        assert!(t.d.undrawn() && t.d.direct_waits());
        assert_eq!(t.d.surface(k).unwrap().pix[0], 1, "it was copied");
        assert_eq!(flip(&mut t), Some(1));
        assert!(!t.d.direct_waits());
        t.d.screen_changed();
        // Shown: it is not free before another one is.
        assert_eq!(free(&mut t, &all), []);
        draw(&mut t, k, c);
        assert_eq!(flip(&mut t), Some(2));
        assert_eq!(free(&mut t, &all), []);
        // Faster than the screen: one that was never shown is free at once.
        draw(&mut t, k, a);
        draw(&mut t, k, b);
        assert_eq!(free(&mut t, &all), [a]);
        t.d.screen_changed();
        // (b is held again, for the next picture.)
        assert_eq!(free(&mut t, &all), []);
        assert_eq!(flip(&mut t), Some(1));
        t.d.screen_changed();
        assert_eq!(free(&mut t, &all), [c]);
    }

    #[test]
    fn what_comes_over_a_game_is_seen() {
        let (mut t, k, [_, b, c]) = game();
        draw(&mut t, k, b);
        assert!(t.d.undrawn());
        flip(&mut t);
        t.d.screen_changed();
        // The menu: the desktop draws again, with the game's last picture.
        t.d.menu_open = true;
        assert!(!t.d.undrawn() && t.d.dirty);
        assert_eq!(t.d.surface(k).unwrap().pix[0], 2);
        t.d.compose();
        draw(&mut t, k, c);
        assert_eq!(free(&mut t, &[b, c]), [c]);
        assert!(!t.d.undrawn());
        // Its picture on the screen is free once the desktop's is there.
        t.d.screen_changed();
        assert_eq!(free(&mut t, &[b, c]), [b]);
        t.d.menu_open = false;
        draw(&mut t, k, b);
        assert!(t.d.undrawn());
        // A smaller window, and one whose program ends.
        let small = buffer(&mut t, 640, 480, 9);
        draw(&mut t, k, small);
        assert!(!t.d.undrawn());
        assert_eq!(t.d.surface(k).unwrap().w, 640);
        draw(&mut t, k, c);
        draw(&mut t, k, b);
        t.d.drop_client(1);
        assert!(!t.d.undrawn());
        t.d.compose();
        t.d.screen_changed();
    }

    #[test]
    fn a_screen_that_does_not_take_it() {
        let (mut t, k, [_, b, c]) = game();
        draw(&mut t, k, b);
        assert!(t.d.undrawn());
        t.d.show_direct(|_| false);
        assert!(!t.d.undrawn());
        assert_eq!(t.d.surface(k).unwrap().pix[0], 2);
        assert_eq!(free(&mut t, &[b, c]), [b]);
        draw(&mut t, k, c);
        assert_eq!(t.d.surface(k).unwrap().pix[0], 3);
    }
}
