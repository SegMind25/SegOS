//! Pictures of the screen, or of one window, for programs that share or
//! record it (ext-image-copy-capture). xdg-desktop-portal-wlr asks for them
//! for browsers and the like, after `segshare` has asked the user.
//!
//! A program names what it wants a picture of (a source), opens a session
//! for it, and has a buffer of its own memory filled again and again: each
//! time when something is new.

use crate::desk::{Cid, Desk, Kind, SKey};
use crate::gfx::{Canvas, Rect};
use crate::proto::{SHM_ARGB, SHM_XRGB};
use crate::sys::Map;
use crate::wire::{Args, Event};

/// A session: one program's pictures of one thing.
pub struct Capture {
    c: Cid,
    id: u32,
    /// The window, or the whole screen.
    of: Option<SKey>,
    pointer: bool,
    size: (i32, i32),
    /// The picture it waits for: the frame and its buffer.
    frame: Option<(u32, u32)>,
    asked: bool,
    /// What it was sent last.
    seen: Option<Seen>,
}

/// How many times the screen was drawn, and where the pointer was.
type Seen = (u64, (i32, i32));

/// Why there is no picture.
const UNKNOWN: u32 = 0;
const WRONG_BUFFER: u32 = 1;
const STOPPED: u32 = 2;

impl Desk {
    /// Whether some program is shown the screen or a window now.
    pub fn shared(&self) -> bool {
        self.captures.iter().any(|c| c.seen.is_some())
    }

    /// Requests of the capture protocols; Err ends the client.
    pub fn capture_request(
        &mut self,
        c: Cid,
        obj: u32,
        kind: Kind,
        op: u16,
        a: &mut Args,
    ) -> Result<(), String> {
        let at = |d: &Desk, id| d.captures.iter().position(|s| (s.c, s.id) == (c, id));
        match (kind, op) {
            (Kind::OutputSources, 0) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Source(None), 1);
            }
            (Kind::WindowSources, 0) => {
                let (id, window) = (a.u32(), a.u32());
                let Some(Kind::WindowHandle(k)) = self.kind_of(c, window) else {
                    return Err("no such window".into());
                };
                self.add_obj(c, id, Kind::Source(Some(k)), 1);
            }
            (Kind::Captures, 0) => {
                let (id, source, options) = (a.u32(), a.u32(), a.u32());
                let Some(Kind::Source(of)) = self.kind_of(c, source) else {
                    return Err("no such source".into());
                };
                self.add_obj(c, id, Kind::Capture, 1);
                self.captures.push(Capture {
                    c,
                    id,
                    of,
                    pointer: options & 1 != 0,
                    size: (0, 0),
                    frame: None,
                    asked: false,
                    seen: None,
                });
                let i = self.captures.len() - 1;
                self.capture_size(i);
            }
            // The pointer alone: it is never on what is captured.
            (Kind::Captures, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::PointerCapture, 1);
            }
            (Kind::PointerCapture, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Capture, 1);
                self.send(c, Event::new(id, 5));
            }
            (Kind::Capture, 0) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Frame(obj), 1);
                match at(self, obj) {
                    Some(i) if self.captures[i].frame.is_some() => {
                        return Err("one picture at a time".into());
                    }
                    Some(i) => self.captures[i].frame = Some((id, 0)),
                    None => {}
                }
            }
            (Kind::Capture, _) => {
                self.captures.retain(|s| (s.c, s.id) != (c, obj));
                self.dirty = true;
                self.remove_obj(c, obj);
            }
            (Kind::Frame(s), 0) => {
                if let Some(i) = at(self, s)
                    && self.captures[i].frame.is_some_and(|f| f.0 == obj)
                {
                    (self.captures[i].frame, self.captures[i].asked) = (None, false);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Frame(s), 1) => {
                let buffer = a.u32();
                if let Some(i) = at(self, s) {
                    self.captures[i].frame = Some((obj, buffer));
                }
            }
            // (It gets the whole picture each time.)
            (Kind::Frame(_), 2) => {}
            (Kind::Frame(s), 3) => match at(self, s) {
                Some(i) if self.captures[i].frame.is_some_and(|f| f.1 != 0) => {
                    self.captures[i].asked = true;
                }
                Some(_) => return Err("a picture without a buffer".into()),
                None => self.send(c, Event::new(obj, 4).u32(STOPPED)),
            },
            // It wants to hear of no more windows.
            (Kind::Windows, 0) => {
                self.send(c, Event::new(obj, 1));
                if let Some(o) = self.clients.get_mut(&c).and_then(|x| x.objs.get_mut(&obj)) {
                    o.kind = Kind::WindowsStopped;
                }
            }
            _ => self.remove_obj(c, obj),
        }
        Ok(())
    }

    fn kind_of(&self, c: Cid, id: u32) -> Option<Kind> {
        Some(self.clients.get(&c)?.objs.get(&id)?.kind)
    }

    /// Tells a session how large its buffers must be, if that is new.
    fn capture_size(&mut self, i: usize) {
        let s = &self.captures[i];
        let size = match s.of {
            None => (self.w, self.h),
            Some(k) => {
                let g = self.surface(k).map_or(Rect::default(), |s| s.geo());
                (g.w.max(1), g.h.max(1))
            }
        };
        if s.size == size {
            return;
        }
        let (c, id) = (s.c, s.id);
        self.captures[i].size = size;
        let (w, h) = (size.0 as u32, size.1 as u32);
        self.send(c, Event::new(id, 0).u32(w).u32(h));
        self.send(c, Event::new(id, 1).u32(SHM_XRGB));
        self.send(c, Event::new(id, 1).u32(SHM_ARGB));
        self.send(c, Event::new(id, 4));
    }

    /// Fills the buffers of those who wait, if there is something new.
    pub fn feed_captures(&mut self) {
        let now = (self.drawn, (self.px as i32, self.py as i32));
        for i in 0..self.captures.len() {
            self.capture_size(i);
            let s = &self.captures[i];
            let new = match s.seen {
                Some(seen) if s.pointer => seen != now,
                Some(seen) => seen.0 != now.0,
                None => true,
            };
            // Behind the lock, only the lock is to be seen.
            let hidden = s.of.is_some() && self.lock.is_some();
            let (true, true, false, Some((frame, buffer))) = (s.asked, new, hidden, s.frame) else {
                continue;
            };
            let (c, size) = (s.c, s.size);
            let first = s.seen.is_none();
            let done = self.capture(i, buffer);
            let s = &mut self.captures[i];
            (s.frame, s.asked) = (None, false);
            if let Err(why) = done {
                self.send(c, Event::new(frame, 4).u32(why));
                continue;
            }
            s.seen = Some(now);
            // The bar says that somebody watches.
            self.dirty |= first;
            let t = std::time::Duration::from_millis(self.now_ms() as u64);
            let all = Event::new(frame, 1).i32(0).i32(0).i32(size.0).i32(size.1);
            self.send(c, Event::new(frame, 0).u32(0));
            self.send(c, all);
            let time = Event::new(frame, 2).u32(0).u32(t.as_secs() as u32);
            self.send(c, time.u32(t.subsec_nanos()));
            self.send(c, Event::new(frame, 3));
        }
    }

    /// Draws what session `i` is of into its program's buffer.
    fn capture(&mut self, i: usize, buffer: u32) -> Result<(), u32> {
        let s = &self.captures[i];
        let (w, h) = s.size;
        let cl = self.clients.get(&s.c).ok_or(UNKNOWN)?;
        let b = cl.buffers.get(&buffer).ok_or(WRONG_BUFFER)?;
        let pool = b.pool.borrow();
        let bytes = (w * 4) as usize;
        let len = b.offset + (h as usize - 1) * b.stride + bytes;
        if (b.w, b.h) != (w, h)
            || b.stride < bytes
            || pool.gpu.is_some()
            || pool.map.as_ref().is_none_or(|m| m.bytes().len() < len)
        {
            return Err(WRONG_BUFFER);
        }
        let mut px;
        let from = match s.of {
            None => (0, 0),
            Some(k) => {
                let (x, y) = self.origin(k).ok_or(UNKNOWN)?;
                let g = self.surface(k).ok_or(UNKNOWN)?.geo();
                (x + g.x, y + g.y)
            }
        };
        let pointer = s.pointer.then(|| self.pointer_image());
        let whole = s.of.is_none() && pointer.is_none();
        let picture = if whole {
            &self.frame
        } else {
            px = match s.of {
                None => self.frame.clone(),
                Some(_) => vec![0xff00_0000; (w * h) as usize],
            };
            let mut cv = Canvas::new(w, h, &mut px);
            if let Some(k) = s.of {
                self.draw_tree_from(&mut cv, k, from);
                // Its menus.
                for p in self.pops.iter().filter(|p| self.window_of(p.key) == k) {
                    self.draw_tree_from(&mut cv, p.key, from);
                }
            }
            if let Some((image, (hx, hy))) = pointer {
                let x = self.px as i32 - hx - from.0;
                let y = self.py as i32 - hy - from.1;
                cv.blit(&image, 64, 64, 64, x, y, false);
            }
            &px
        };
        let mut map = Map::new(pool.fd, len, 0, true).map_err(|_| UNKNOWN)?;
        let to = map.bytes_mut();
        for (y, row) in picture
            .chunks_exact(w as usize)
            .take(h as usize)
            .enumerate()
        {
            let at = b.offset + y * b.stride;
            for (d, p) in to[at..at + bytes]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(row)
            {
                d.copy_from_slice(&p.to_ne_bytes());
            }
        }
        Ok(())
    }

    /// The window that a popup belongs to.
    fn window_of(&self, mut k: SKey) -> SKey {
        for _ in 0..16 {
            k = self.root(k);
            match self.pops.iter().find(|p| p.key == k) {
                Some(p) => k = p.parent,
                None => break,
            }
        }
        k
    }

    /// Tells a program's new list of the windows that there are.
    pub fn list_windows(&mut self, c: Cid, list: u32) {
        for k in self.wins.iter().map(|w| w.key).collect::<Vec<_>>() {
            self.list_window(c, list, k);
        }
    }

    fn list_window(&mut self, c: Cid, list: u32, k: SKey) {
        let id = self.server_id(c);
        self.add_obj(c, id, Kind::WindowHandle(k), 1);
        self.send(c, Event::new(list, 0).u32(id));
        let opened = self.win_index(k).map_or(0, |i| self.wins[i].opened);
        let name = format!("segdesk-{}-{}-{opened}", k.c, k.s);
        self.send(c, Event::new(id, 4).string(&name));
        self.tell_window(c, id, k);
    }

    fn tell_window(&mut self, c: Cid, id: u32, k: SKey) {
        let Some(s) = self.surface(k) else { return };
        let (title, app) = (s.title.clone(), s.app_id.clone());
        self.send(c, Event::new(id, 2).string(&title));
        self.send(c, Event::new(id, 3).string(&app));
        self.send(c, Event::new(id, 1));
    }

    /// Every client's objects that `is` picks.
    fn all_objs(&self, is: impl Fn(Kind) -> bool) -> Vec<(Cid, u32)> {
        let of = |cl: &crate::desk::Client| {
            let ids = cl.objs.iter().filter(|(_, o)| is(o.kind));
            ids.map(|(&id, _)| (cl.id, id)).collect::<Vec<_>>()
        };
        self.clients.values().flat_map(of).collect()
    }

    /// A window is there, has another name, or has gone.
    pub fn window_opened(&mut self, k: SKey) {
        for (c, list) in self.all_objs(|o| o == Kind::Windows) {
            self.list_window(c, list, k);
        }
    }

    pub fn window_named(&mut self, k: SKey) {
        for (c, id) in self.all_objs(|o| o == Kind::WindowHandle(k)) {
            self.tell_window(c, id, k);
        }
    }

    pub fn window_gone(&mut self, k: SKey) {
        for (c, id) in self.all_objs(|o| o == Kind::WindowHandle(k)) {
            self.send(c, Event::new(id, 0));
        }
        let of = |s: &mut Capture| s.of == Some(k);
        for s in self.captures.extract_if(.., of).collect::<Vec<_>>() {
            if let Some((frame, _)) = s.frame.filter(|_| s.asked) {
                self.send(s.c, Event::new(frame, 4).u32(STOPPED));
            }
            self.send(s.c, Event::new(s.id, 5));
        }
    }

    pub fn forget_captures(&mut self, c: Cid) {
        self.captures.retain(|s| s.c != c);
    }
}
