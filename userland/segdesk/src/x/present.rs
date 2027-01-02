//! DRI3 and Present: pictures the graphics card drew. A program hands
//! over its buffers once and then only says which one to show, and when.
//! One that fills a window goes to the desktop as it is; others are
//! copied into the window's picture.

use super::region::Region;
use super::*;
use crate::copier::{Copier, Slot, Source};
use crate::wire::Event;
use segcopy::NOT_TOLD;
use std::cell::Cell;
use std::sync::atomic::{AtomicI32, Ordering};

/// These extensions' names are the last two.
const PRESENT: u8 = 128 + 19;

const CONFIGURE: u32 = 1;
const COMPLETE: u32 = 2;
const IDLE: u32 = 4;

/// How a picture got on the screen, for the program.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Copy = 0,
    Flip = 1,
    /// A newer one was shown in its place.
    Skip = 2,
}

/// The one modifier: rows of pixels, one below the other, which the
/// processor and every card can read.
const LINEAR: u64 = 0;

/// A buffer of the graphics card's.
pub struct Dma {
    fd: RawFd,
    offset: u32,
    stride: u32,
    modifier: u64,
    map: RefCell<sys::Map>,
    slot: RefCell<Option<Slot>>,
    copier: Rc<RefCell<Copier>>,
    /// Its name with the desktop, once it was shown there.
    pub buffer: Cell<u32>,
    /// Where names go that are not needed any more.
    dead: Rc<RefCell<Vec<u32>>>,
}

impl Drop for Dma {
    fn drop(&mut self) {
        sys::close_fd(self.fd);
        if self.buffer.get() != 0 {
            self.dead.borrow_mut().push(self.buffer.get());
        }
    }
}

impl Dma {
    /// Whether the card finished what it draws there.
    fn ready(&self) -> bool {
        let mut p = [self.wait()];
        !matches!(sys::wait(&mut p, 0), Ok(0))
    }

    fn wait(&self) -> PollFd {
        PollFd {
            fd: self.fd,
            events: POLLIN,
            revents: 0,
        }
    }
}

/// A fence in memory the program shares: 1 when it is there, 0 when not,
/// -1 when not and somebody sleeps until it is.
pub struct SharedFence(sys::Map);

impl SharedFence {
    pub fn new(fd: RawFd) -> std::io::Result<SharedFence> {
        if sys::file_len(fd) < 4 {
            return Err(std::io::Error::other("no fence is in it"));
        }
        sys::Map::new(fd, 4, 0, true).map(SharedFence)
    }
    fn word(&self) -> &AtomicI32 {
        // (The map is at a page's beginning, and that long.)
        unsafe { &*self.0.ptr.cast::<AtomicI32>() }
    }
    pub fn on(&self) -> bool {
        self.word().load(Ordering::Acquire) == 1
    }
    pub fn trigger(&self) {
        if self.word().swap(1, Ordering::AcqRel) == -1 {
            sys::wake_all(self.word());
        }
    }
    pub fn reset(&self) {
        let _ = self
            .word()
            .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

/// A picture on its way to a window; without one, only the time is told.
pub struct Flip {
    client: Cid,
    window: Xid,
    pic: Option<Pic>,
    pixmap: Xid,
    serial: u32,
    /// The part that is new, on the picture; none is all of it.
    update: Option<Region>,
    at: (i32, i32),
    wait: Xid,
    idle: Xid,
    /// The frame it is for, and since when it waits.
    msc: u64,
    since: Instant,
}

/// A picture the desktop has.
pub struct Lent {
    buffer: u32,
    /// (It is kept until then.)
    pic: Pic,
    window: Xid,
    pixmap: Xid,
    serial: u32,
    idle: Xid,
}

/// The frame a picture is for, from the one the program asked for: that,
/// or the next that divides as it said. `now` is the current one.
fn aim(want: u64, now: u64, divisor: u64, remainder: u64, at_once: bool) -> u64 {
    if want > now {
        return want;
    }
    if divisor == 0 || now % divisor == remainder {
        return if at_once { now } else { now + 1 };
    }
    let next = now - now % divisor + remainder;
    if next <= now { next + divisor } else { next }
}

fn long(r: &mut In) -> u64 {
    r.u32() as u64 | (r.u32() as u64) << 32
}

impl Server {
    /// Whether programs may draw with the graphics card.
    pub fn has_card(&self) -> bool {
        self.way.as_ref().is_some_and(|w| w.card.is_some())
    }

    /// Microseconds, as the programs count them too.
    fn micros() -> u64 {
        sys::monotonic_micros()
    }

    /// Thousandths of frames in a second.
    fn rate(&self) -> u64 {
        self.way.as_ref().map_or(60_000, |w| w.rate.max(1000)) as u64
    }

    /// The current frame's number.
    fn msc(&self) -> u64 {
        (Self::micros() as u128 * self.rate() as u128 / 1_000_000_000) as u64
    }

    // ---- DRI3

    pub fn dri3(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            0 => {
                o.u32(1).u32(2);
                self.reply(c, 0, o);
            }
            // Open
            1 => {
                let card = self.way.as_ref().and_then(|w| w.card.as_ref());
                let card = card.ok_or((err::ALLOC, 0))?;
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(card);
                let fd = file.map_err(|_| (err::ACCESS, 0))?.into_raw_fd();
                self.pass(c, fd);
                self.reply(c, 1, o);
            }
            // PixmapFromBuffer
            2 => {
                let (id, _d, _size) = (r.u32(), r.u32(), r.u32());
                let (w, h) = (r.u16() as i32, r.u16() as i32);
                let (stride, depth, bits) = (r.u16() as u32, r.u8(), r.u8());
                let fd = self.take_fd(c)?;
                self.card_pixmap(c, id, fd, (w, h), (0, stride), (depth, bits), NOT_TOLD)?;
            }
            // FenceFromFD
            4 => {
                let (_d, id, on) = (r.u32(), r.u32(), r.u8() != 0);
                let fd = self.take_fd(c)?;
                let shared = SharedFence::new(fd);
                sys::close_fd(fd);
                let shared = shared.map_err(|_| (err::VALUE, id))?;
                if on {
                    shared.trigger();
                }
                let shared = Some(shared);
                self.add(c, id, Thing::Fence(ext::Fence { on, shared }))?;
            }
            // GetSupportedModifiers
            6 => {
                o.u32(1).u32(1).zero(16);
                for _ in 0..2 {
                    o.u32(LINEAR as u32).u32((LINEAR >> 32) as u32);
                }
                self.reply(c, 0, o);
            }
            // PixmapFromBuffers
            7 => {
                let (id, _window, planes) = (r.u32(), r.u32(), r.u8());
                r.skip(3);
                let (w, h) = (r.u16() as i32, r.u16() as i32);
                let (stride, offset) = (r.u32(), r.u32());
                r.skip(24);
                let (depth, bits) = (r.u8(), r.u8());
                r.skip(2);
                let modifier = long(r);
                let fd = self.take_fd(c)?;
                for _ in 1..planes {
                    let more = self.take_fd(c)?;
                    sys::close_fd(more);
                }
                let known = planes == 1 && [LINEAR, NOT_TOLD].contains(&modifier);
                if !known {
                    sys::close_fd(fd);
                    return Err((err::VALUE, id));
                }
                let (size, rows) = ((w, h), (offset, stride));
                self.card_pixmap(c, id, fd, size, rows, (depth, bits), modifier)?;
            }
            // BufferFromPixmap, FDFromFence, BuffersFromPixmap: for
            // programs that draw with what others drew.
            3 | 5 | 8 => return Err((err::MATCH, r.u32())),
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    /// Makes a pixmap of a buffer; `fd` is taken.
    #[allow(clippy::too_many_arguments)]
    fn card_pixmap(
        &mut self,
        c: Cid,
        id: Xid,
        fd: RawFd,
        (w, h): (i32, i32),
        (offset, stride): (u32, u32),
        (depth, bits): (u8, u8),
        modifier: u64,
    ) -> Res {
        let known = matches!(depth, 24 | 32) && bits == 32;
        let fits = w > 0 && h > 0 && stride as i64 >= w as i64 * 4 && stride % 4 == 0;
        let len = offset as usize + stride as usize * h as usize;
        let map = match known && fits && offset % 4 == 0 {
            true => sys::Map::new(fd, len, 0, true),
            false => Err(std::io::Error::other("not a picture")),
        };
        let Ok(map) = map else {
            sys::close_fd(fd);
            return Err((if known { err::ALLOC } else { err::MATCH }, id));
        };
        let dead = self.way.as_ref().map(|w| w.dead.clone());
        let mut img = Image::new(w, h, depth);
        img.card = Some(Dma {
            fd,
            offset,
            stride,
            modifier,
            map: RefCell::new(map),
            slot: RefCell::new(None),
            copier: self.copier.clone(),
            buffer: Cell::new(0),
            dead: dead.unwrap_or_default(),
        });
        self.add(c, id, Thing::Pixmap(Rc::new(RefCell::new(img))))
    }

    /// Before a drawable is read: brings what the graphics card drew
    /// there to where the server's own drawing is.
    pub fn settle(&mut self, id: Xid) {
        match self.things.get(&id) {
            Some(Thing::Pixmap(p)) => p.borrow_mut().load(),
            Some(Thing::Alias(d)) => self.settle(*d),
            Some(Thing::Window(w)) if w.parent == 0 => {
                for k in w.children.clone() {
                    self.settle(k);
                }
            }
            Some(Thing::Window(_)) => {
                if let Some(top) = self.top_of(id) {
                    self.undo_direct(top, None);
                }
            }
            _ => {}
        }
    }

    /// After a pixmap was drawn on: the graphics card is to see it.
    pub fn store(&mut self, id: Xid) {
        if let Some(Thing::Pixmap(p)) = self.things.get(&id) {
            p.borrow().store();
        }
    }

    /// The window's picture is the server's again: what the program
    /// showed, with what was drawn since at `drawn`.
    pub fn undo_direct(&mut self, top: Xid, drawn: Option<Rect>) {
        let Some(t) = self.way.as_mut().and_then(|w| w.tops.get_mut(&top)) else {
            return;
        };
        let Some(from) = t.direct.take() else { return };
        let Some(img) = self.win(top).ok().and_then(|w| w.img.clone()) else {
            return;
        };
        let mut from = from.borrow_mut();
        from.load();
        let mut img = img.borrow_mut();
        if (from.w, from.h) != (img.w, img.h) {
            return;
        }
        let mut keep = Region::rect(img.rect());
        if let Some(r) = drawn {
            keep.take(&r);
        }
        for r in &keep.0 {
            for y in r.y..r.y + r.h {
                img.row(r.x, y, r.w).copy_from_slice(from.row(r.x, y, r.w));
            }
        }
        let all = img.rect();
        img.touch(all);
        drop(img);
        self.drawn.insert(top);
    }

    // ---- Present

    pub fn present_request(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            0 => {
                o.u32(1).u32(2);
                self.reply(c, 0, o);
            }
            1 => {
                let (window, pixmap, serial) = (r.u32(), r.u32(), r.u32());
                let (_valid, update) = (r.u32(), r.u32());
                let at = (r.i16(), r.i16());
                let (_crtc, wait, idle, options) = (r.u32(), r.u32(), r.u32(), r.u32());
                r.skip(4);
                let (want, divisor, remainder) = (long(r), long(r), long(r));
                self.win(window)?;
                let pic = match self.things.get(&pixmap) {
                    Some(Thing::Pixmap(p)) => p.clone(),
                    _ => return Err((err::PIXMAP, pixmap)),
                };
                let update = match self.things.get(&update) {
                    Some(Thing::Region(u)) => Some(u.clone()),
                    _ => None,
                };
                let msc = aim(want, self.msc(), divisor, remainder, options & 1 != 0);
                // One for the same frame, or a later one, is not seen.
                let (old, rest) = std::mem::take(&mut self.flips)
                    .into_iter()
                    .partition(|f| f.window == window && f.pic.is_some() && f.msc >= msc);
                self.flips = rest;
                for f in old {
                    self.finish(f, Mode::Skip);
                }
                self.flips.push(Flip {
                    client: c,
                    window,
                    pic: Some(pic),
                    pixmap,
                    serial,
                    update,
                    at,
                    wait,
                    idle,
                    msc,
                    since: Instant::now(),
                });
                self.run_flips();
            }
            // NotifyMSC
            2 => {
                let (window, serial) = (r.u32(), r.u32());
                r.skip(4);
                let (want, divisor, remainder) = (long(r), long(r), long(r));
                self.win(window)?;
                self.flips.push(Flip {
                    client: c,
                    window,
                    pic: None,
                    pixmap: 0,
                    serial,
                    update: None,
                    at: (0, 0),
                    wait: 0,
                    idle: 0,
                    msc: aim(want, self.msc(), divisor, remainder, true),
                    since: Instant::now(),
                });
                self.run_flips();
            }
            // SelectInput
            3 => {
                let (id, window, mask) = (r.u32(), r.u32(), r.u32());
                self.presents.retain(|e| e.0 != id);
                if mask != 0 {
                    self.win(window)?;
                    self.presents.push((id, c, window, mask));
                }
            }
            // QueryCapabilities: pictures may be shown at once.
            4 => {
                o.u32(1);
                self.reply(c, 0, o);
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    /// Sends one of the extension's events to those who asked for it.
    fn tell_present(&mut self, window: Xid, mask: u32, detail: (u8, u8), rest: &[u8]) {
        let to: Vec<(Xid, Cid)> = self
            .presents
            .iter()
            .filter(|e| e.2 == window && e.3 & mask != 0)
            .map(|e| (e.0, e.1))
            .collect();
        for (id, c) in to {
            let words = (16 + rest.len() as u32 - 32) / 4;
            let mut o = Out::default();
            o.u8(35).u8(PRESENT).u16(0).u32(words);
            o.u16(mask.trailing_zeros() as u16)
                .u8(detail.0)
                .u8(detail.1);
            o.u32(id).bytes(rest);
            self.send(c, o.0);
        }
    }

    /// A window has another size: who presents to it needs new buffers.
    pub fn tell_present_size(&mut self, id: Xid, r: Rect) {
        let mut o = Out::default();
        o.u32(id).rect(&r).i16(0).i16(0);
        o.i16(r.w).i16(r.h).u32(0);
        self.tell_present(id, CONFIGURE, (0, 0), &o.0);
    }

    fn tell_idle(&mut self, window: Xid, serial: u32, pixmap: Xid, fence: Xid) {
        if let Some(Thing::Fence(f)) = self.things.get_mut(&fence) {
            f.set(true);
        }
        let mut o = Out::default();
        o.u32(window).u32(serial).u32(pixmap).u32(fence);
        self.tell_present(window, IDLE, (0, 0), &o.0);
    }

    /// The desktop does not need this buffer any more.
    pub fn returned(&mut self, buffer: u32) -> bool {
        let Some(i) = self.lent.iter().position(|l| l.buffer == buffer) else {
            return false;
        };
        let l = self.lent.remove(i);
        self.tell_idle(l.window, l.serial, l.pixmap, l.idle);
        drop(l.pic);
        true
    }

    /// Tells what became of a picture.
    fn finish(&mut self, f: Flip, mode: Mode) {
        let (kind, now) = (f.pic.is_none() as u8, Self::micros());
        let msc = self.msc().max(f.msc);
        let mut o = Out::default();
        o.u32(f.window).u32(f.serial);
        for v in [now, msc] {
            o.u32(v as u32).u32((v >> 32) as u32);
        }
        if f.pic.is_some() && mode != Mode::Flip {
            self.tell_idle(f.window, f.serial, f.pixmap, f.idle);
        }
        self.tell_present(f.window, COMPLETE, (kind, mode as u8), &o.0);
        self.wake();
    }

    /// Shows the pictures whose time has come.
    pub fn run_flips(&mut self) {
        let now = self.msc();
        let mut later = Vec::new();
        let mut all = std::mem::take(&mut self.flips).into_iter().peekable();
        while let Some(f) = all.next() {
            if self.win(f.window).is_err() || !self.clients.contains_key(&f.client) {
                continue;
            }
            let Some(pic) = f.pic.clone().filter(|_| f.msc <= now) else {
                match f.msc <= now {
                    true => self.finish(f, Mode::Copy),
                    false => later.push(f),
                }
                continue;
            };
            let fence = match self.things.get(&f.wait) {
                Some(Thing::Fence(x)) => x.is_on(),
                _ => true,
            };
            if !fence || pic.borrow().card.as_ref().is_some_and(|d| !d.ready()) {
                later.push(f);
                continue;
            }
            // (Late: the next one is due as well.)
            let next = all.peek();
            if next.is_some_and(|n| n.window == f.window && n.msc <= now && n.pic.is_some()) {
                self.finish(f, Mode::Skip);
                continue;
            }
            match self.show_flip(&f, &pic) {
                Some(mode) => self.finish(f, mode),
                // The desktop is busy with the last one; a window it does
                // not show does not hold the program up for ever.
                None if f.since.elapsed() > Duration::from_secs(1) => self.finish(f, Mode::Skip),
                None => later.push(f),
            }
        }
        self.flips = later;
    }

    /// How long until `run_flips` has something to do, in milliseconds;
    /// -1 is never.
    pub fn next_flip(&self) -> i32 {
        let fences = self.clients.values().any(|cl| match &cl.waits {
            Some(Wait::Fence(l)) => l.iter().any(|f| match self.things.get(f) {
                Some(Thing::Fence(f)) => f.shared.is_some(),
                _ => false,
            }),
            _ => false,
        });
        let (now, rate) = (Self::micros(), self.rate());
        let of = |f: &Flip| {
            let at = (f.msc as u128 * 1_000_000_000).div_ceil(rate as u128) as u64;
            match self.things.get(&f.wait) {
                Some(Thing::Fence(x)) if !x.is_on() => 1,
                // It waits for the desktop or the card, which wake us.
                _ if at <= now => 250,
                _ => (at - now).div_ceil(1000) as i32,
            }
        };
        let next = self.flips.iter().map(of).min();
        match (fences, next) {
            (true, _) => 1,
            (_, next) => next.unwrap_or(-1),
        }
    }

    /// The buffers the graphics card still draws, for which a picture
    /// waits.
    pub fn card_waits(&self) -> Vec<PollFd> {
        let now = self.msc();
        let due = self.flips.iter().filter(|f| f.msc <= now);
        due.filter_map(|f| {
            let pic = f.pic.as_ref()?.borrow();
            pic.card.as_ref().filter(|d| !d.ready()).map(|d| d.wait())
        })
        .collect()
    }

    /// Puts a picture on its window; None: not yet.
    fn show_flip(&mut self, f: &Flip, pic: &Pic) -> Option<Mode> {
        let Some(top) = self.top_of(f.window).filter(|_| self.viewable(f.window)) else {
            return Some(Mode::Skip);
        };
        if self.fills(f, pic, top) {
            return self.lend(f, pic, top);
        }
        self.undo_direct(top, None);
        pic.borrow_mut().load();
        let Ok(t) = self.target(f.window, false) else {
            return Some(Mode::Skip);
        };
        let from = pic.borrow();
        let at = (f.at.0 + t.x, f.at.1 + t.y);
        let mut news = t.clip.within(&Rect::new(at.0, at.1, from.w, from.h));
        if let Some(u) = &f.update {
            news = news.intersect(&u.clone().moved(at.0, at.1));
        }
        let mut to = t.img.borrow_mut();
        for r in &news.0 {
            for y in r.y..r.y + r.h {
                let at = ((y - at.1) * from.w + r.x - at.0) as usize;
                let row = &from.px[at..at + r.w as usize];
                to.row(r.x, y, r.w).copy_from_slice(row);
            }
            to.touch(*r);
        }
        drop(to);
        self.drew(f.window);
        Some(Mode::Copy)
    }

    /// Whether a picture is all there is to see of the desktop's window.
    fn fills(&self, f: &Flip, pic: &Pic, top: Xid) -> bool {
        let pic = pic.borrow();
        let (Some(_), Ok(w)) = (&pic.card, self.win(top)) else {
            return false;
        };
        let all = pic.rect();
        let same = w.img.as_ref().is_some_and(|i| {
            let i = i.borrow();
            (i.w, i.h, i.depth) == (pic.w, pic.h, pic.depth)
        });
        same && f.at == (0, 0)
            && w.shape.is_none()
            && self.place_on_top(f.window) == (0, 0)
            && self.clip(f.window, false).0 == [all]
    }

    /// Gives the buffer itself to the desktop.
    fn lend(&mut self, f: &Flip, pic: &Pic, top: Xid) -> Option<Mode> {
        let way = self.way.as_mut()?;
        let Some(t) = way.tops.get(&top) else {
            return Some(Mode::Skip);
        };
        if !t.configured || t.frame != 0 {
            return None;
        }
        let img = pic.borrow();
        let card = img.card.as_ref()?;
        if card.buffer.get() == 0 {
            card.buffer.set(way.name_buffer(&img, card));
        }
        let buffer = card.buffer.get();
        // (Shown again before it came back: it comes back once.)
        let again = self.lent.iter().position(|l| l.buffer == buffer);
        let again = again.map(|i| self.lent.remove(i));
        let frame = way.wl.id();
        let t = way.tops.get_mut(&top)?;
        (t.fresh, t.frame) = (false, frame);
        t.direct = Some(pic.clone());
        for b in &mut t.buffers {
            b.stale = Some(Rect::new(0, 0, b.w, b.h));
        }
        let r = f.update.as_ref().map(|u| u.bounds());
        let r = r.and_then(|r| r.intersect(&img.rect()));
        let r = r.unwrap_or(img.rect());
        let s = t.surface;
        for e in [
            Event::new(s, 1).u32(buffer).i32(0).i32(0),
            Event::new(s, 2).i32(r.x).i32(r.y).i32(r.w).i32(r.h),
            Event::new(s, 3).u32(frame),
            Event::new(s, 6),
        ] {
            way.wl.send(e);
        }
        drop(img);
        if let Some(i) = self.win(top).ok().and_then(|w| w.img.clone()) {
            i.borrow_mut().dirty = None;
        }
        if let Some(l) = again {
            self.tell_idle(l.window, l.serial, l.pixmap, l.idle);
        }
        self.lent.push(Lent {
            buffer,
            pic: pic.clone(),
            window: f.window,
            pixmap: f.pixmap,
            serial: f.serial,
            idle: f.idle,
        });
        if !self.damages.is_empty() {
            self.tell_damage(f.window, r);
        }
        Some(Mode::Flip)
    }
}

/// How a buffer's pixels are, for the card: with alpha or without.
fn format_of(depth: u8) -> u32 {
    if depth == 32 {
        0x3432_5241
    } else {
        0x3432_5258
    }
}

impl way::Way {
    /// Makes a buffer known to the desktop.
    fn name_buffer(&mut self, img: &Image, card: &Dma) -> u32 {
        let (params, id) = (self.wl.id(), self.wl.id());
        self.wl.send(Event::new(self.ids.dmabuf, 1).u32(params));
        self.wl.send(
            Event::new(params, 1)
                .u32(0)
                .u32(card.offset)
                .u32(card.stride)
                .u32((card.modifier >> 32) as u32)
                .u32(card.modifier as u32),
        );
        let _ = self.wl.flush(&[card.fd]);
        let format = format_of(img.depth);
        self.wl.send(
            Event::new(params, 3)
                .u32(id)
                .i32(img.w)
                .i32(img.h)
                .u32(format)
                .u32(0),
        );
        self.wl.send(Event::new(params, 0));
        id
    }
}

impl Image {
    /// Reads what the graphics card drew.
    fn load(&mut self) {
        let Some(card) = &self.card else { return };
        let map = card.map.borrow();
        let from = Source {
            fd: card.fd,
            w: self.w,
            h: self.h,
            offset: card.offset as usize,
            stride: card.stride as usize,
            format: format_of(self.depth),
            modifier: card.modifier,
            map: Some(&map),
        };
        let mut slot = card.slot.borrow_mut();
        if card.copier.borrow_mut().fetch(&mut slot, &from)
            && let Some(slot) = &*slot
        {
            for (d, p) in self
                .px
                .iter_mut()
                .zip(slot.map.bytes().as_chunks::<4>().0.iter())
            {
                *d = u32::from_ne_bytes([p[0], p[1], p[2], p[3]]);
            }
            return;
        }
        let _ = sys::dmabuf_sync(card.fd, true);
        let rows = map.bytes()[card.offset as usize..].chunks(card.stride as usize);
        let w = self.w as usize;
        for (to, from) in self.px.chunks_exact_mut(w).zip(rows) {
            for (d, p) in to.iter_mut().zip(from.as_chunks::<4>().0.iter()) {
                *d = u32::from_ne_bytes([p[0], p[1], p[2], p[3]]);
            }
        }
        let _ = sys::dmabuf_sync(card.fd, false);
    }

    /// Writes it where the graphics card sees it.
    fn store(&self) {
        let Some(card) = &self.card else { return };
        let _ = sys::dmabuf_sync(card.fd, true);
        let mut map = card.map.borrow_mut();
        let rows = map.bytes_mut()[card.offset as usize..].chunks_mut(card.stride as usize);
        for (from, to) in self.px.chunks_exact(self.w as usize).zip(rows) {
            for (d, p) in to.as_chunks_mut::<4>().0.iter_mut().zip(from) {
                d.copy_from_slice(&p.to_ne_bytes());
            }
        }
        let _ = sys::dmabuf_sync(card.fd, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_chosen_as_the_program_asked() {
        // A frame still to come; one that is over: the next, or now.
        assert_eq!(aim(20, 10, 0, 0, false), 20);
        assert_eq!(aim(5, 10, 0, 0, false), 11);
        assert_eq!(aim(0, 10, 0, 0, true), 10);
        // Every fourth, and the third of each four.
        assert_eq!(aim(0, 10, 4, 0, true), 12);
        assert_eq!(aim(0, 10, 4, 3, true), 11);
        assert_eq!(aim(0, 10, 4, 1, true), 13);
    }

    #[test]
    fn a_shared_fence_is_seen_by_both() {
        let fd = sys::memfd(4096).unwrap();
        let (a, b) = (SharedFence::new(fd).unwrap(), SharedFence::new(fd).unwrap());
        sys::close_fd(fd);
        assert!(!a.on());
        a.trigger();
        assert!(b.on());
        b.reset();
        assert!(!a.on());
        // Somebody sleeps on it.
        b.word().store(-1, Ordering::SeqCst);
        a.reset();
        assert!(!a.on());
        a.trigger();
        assert!(b.on());
    }
}
