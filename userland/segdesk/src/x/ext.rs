//! The protocol's extensions: which there are, and what they answer.
//! (The input extension, the keyboard's and GLX have their own files.)

use super::draw::{Image, Pic};
use super::region::Region;
use super::render::{self, Cover, Format, Mask, Paint, Source};
use super::*;

/// Name, first event, first error. The first one's requests are 128.
pub const NAMES: [(&str, u8, u8); 20] = [
    ("BIG-REQUESTS", 0, 0),
    ("MIT-SHM", SHM_EVENT, 128),
    ("XFIXES", XFIXES_EVENT, 140),
    ("RENDER", 0, RENDER_ERROR),
    ("DAMAGE", DAMAGE_EVENT, 152),
    ("RANDR", RANDR_EVENT, 147),
    ("XINERAMA", 0, 0),
    ("SHAPE", SHAPE_EVENT, 0),
    ("SYNC", 83, 134),
    ("Composite", 0, 0),
    ("XC-MISC", 0, 0),
    ("Generic Event Extension", 0, 0),
    ("XInputExtension", 66, 129),
    ("XKEYBOARD", XKB_EVENT, 137),
    ("XTEST", 0, 0),
    ("MIT-SCREEN-SAVER", 92, 0),
    ("DPMS", 0, 0),
    ("GLX", 95, GLX_ERROR),
    // With a graphics card only: they stay last.
    ("DRI3", 0, 0),
    ("Present", 0, 0),
];

pub const XI: u8 = 128 + 12;
pub const XFIXES_EVENT: u8 = 87;
pub const XKB_EVENT: u8 = 85;
pub const GLX_ERROR: u8 = 158;
const SHM_EVENT: u8 = 65;
const DAMAGE_EVENT: u8 = 91;
const RANDR_EVENT: u8 = 89;
const SHAPE_EVENT: u8 = 64;
const RENDER_ERROR: u8 = 142;

/// The longest request, in words of four bytes.
pub const MAX_REQUEST: usize = 0x40_0000;

const CRTC: u32 = 0x40;
const OUTPUT: u32 = 0x41;
const MODE: u32 = 0x42;

/// Shared memory: by number, or by a file.
pub enum Segment {
    Shm(RefCell<sys::Shared>),
    File(RefCell<sys::Map>),
}

impl Segment {
    fn with<T>(&self, f: impl FnOnce(&[u8]) -> T) -> T {
        match self {
            Segment::Shm(s) => f(s.borrow().bytes()),
            Segment::File(m) => f(m.borrow().bytes()),
        }
    }
    fn write(&self, at: usize, data: &[u8]) -> bool {
        let put = |b: &mut [u8]| {
            let to = at.checked_add(data.len()).and_then(|e| b.get_mut(at..e));
            to.map(|t| t.copy_from_slice(data)).is_some()
        };
        match self {
            Segment::Shm(s) => put(s.borrow_mut().bytes_mut()),
            Segment::File(m) => put(m.borrow_mut().bytes_mut()),
        }
    }
}

pub struct Fence {
    pub on: bool,
    /// The same, where the program sees it itself.
    pub shared: Option<present::SharedFence>,
}

impl Fence {
    pub fn is_on(&self) -> bool {
        self.shared.as_ref().map_or(self.on, |s| s.on())
    }
    pub fn set(&mut self, on: bool) {
        self.on = on;
        match &self.shared {
            Some(s) if on => s.trigger(),
            Some(s) => s.reset(),
            None => {}
        }
    }
}

/// The extensions there are.
pub fn offered(s: &Server) -> &'static [(&'static str, u8, u8)] {
    let n = NAMES.len();
    &NAMES[..if s.has_card() { n } else { n - 2 }]
}

/// A picture of RENDER: something to draw from, or a drawable to draw
/// on.
#[derive(Clone)]
pub struct Picture {
    drawable: Xid,
    /// The pixmap it is of: it lives on when its id is freed.
    pixmap: Option<Pic>,
    format: Format,
    paint: Option<Paint>,
    repeat: u8,
    transform: Option<[f64; 9]>,
    smooth: bool,
    clip: Option<Region>,
    origin: (i32, i32),
    inferiors: bool,
    each: bool,
    hard: bool,
}

impl Picture {
    fn of(drawable: Xid, format: Format, paint: Option<Paint>) -> Picture {
        Picture {
            drawable,
            pixmap: None,
            format,
            paint,
            repeat: 0,
            transform: None,
            smooth: false,
            clip: None,
            origin: (0, 0),
            inferiors: false,
            each: false,
            hard: false,
        }
    }
}

struct Glyph {
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    /// Coverage, or a picture with one for each colour.
    cover: Vec<u8>,
    pic: Option<Source>,
}

pub struct Glyphs {
    format: Format,
    all: HashMap<u32, Rc<Glyph>>,
}

fn version(o: &mut Out, major: u32, minor: u32) {
    o.u32(major).u32(minor);
}

/// Red, green, blue and alpha as a pixel.
fn colour(r: &mut In) -> [u16; 4] {
    [r.u16(), r.u16(), r.u16(), r.u16()]
}

fn argb([r, g, b, a]: [u16; 4]) -> u32 {
    let v = |c: u16| (c >> 8) as u32;
    v(a) << 24 | v(r) << 16 | v(g) << 8 | v(b)
}

fn stops(r: &mut In) -> Vec<(f64, [f32; 4])> {
    let n = r.u32().min(4096);
    let at: Vec<f64> = (0..n).map(|_| r.fixed()).collect();
    at.into_iter()
        .map(|t| (t, colour(r).map(|c| c as f32 / 65535.0)))
        .collect()
}

impl Server {
    pub fn extension(&mut self, c: Cid, op: u8, data: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op - 128 {
            0 => {
                o.u32(MAX_REQUEST as u32 - 1);
                self.reply(c, 0, o);
            }
            1 => self.shm(c, op, data, r)?,
            2 => self.xfixes(c, data, r)?,
            3 => self.render(c, data, r)?,
            4 => self.damage(c, data, r)?,
            5 => self.randr(c, data, r)?,
            6 => {
                match data {
                    0 => {
                        o.u16(1).u16(1);
                    }
                    1 => {
                        o.u32(r.u32());
                    }
                    2 => {
                        o.u32(r.u32());
                    }
                    3 => {
                        o.u32(self.w as u32).u32(self.h as u32).u32(r.u32());
                    }
                    4 => {
                        o.u32(1);
                    }
                    _ => {
                        o.u32(1).zero(20);
                        o.rect(&Rect::new(0, 0, self.w, self.h));
                    }
                }
                self.reply(c, 1, o);
            }
            7 => self.shape(c, data, r)?,
            8 => self.sync(c, data, r)?,
            9 => match data {
                0 => {
                    version(&mut o, 0, 4);
                    self.reply(c, 0, o);
                }
                1..=4 | 8 => {}
                5 => {
                    let (id, win) = (r.u32(), r.u32());
                    let w = self.win(win)?;
                    let r = Region::rect(Rect::new(0, 0, w.w, w.h));
                    self.add(c, id, Thing::Region(r))?;
                }
                6 => {
                    let (win, id) = (r.u32(), r.u32());
                    let img = self.win(win)?.img.clone();
                    let img = img.ok_or((err::MATCH, win))?;
                    self.add(c, id, Thing::Pixmap(img))?;
                }
                _ => return Err((err::ACCESS, 0)),
            },
            10 => {
                let (from, n) = self.free_ids(c);
                match data {
                    0 => {
                        o.u16(1).u16(1);
                    }
                    1 => {
                        o.u32(from).u32(n);
                    }
                    _ => {
                        let n = n.min(r.u32()).min(4096);
                        o.u32(n).zero(20);
                        (0..n).for_each(|i| _ = o.u32(from + i));
                    }
                }
                self.reply(c, 0, o);
            }
            11 => {
                o.u16(1).u16(0);
                self.reply(c, 0, o);
            }
            12 => self.xi(c, data, r)?,
            13 => self.xkb(c, data, r)?,
            14 => match data {
                0 => {
                    o.u16(2);
                    self.reply(c, 2, o);
                }
                1 => {
                    self.reply(c, 1, o);
                }
                2 => {
                    let (kind, detail) = (r.u8(), r.u8());
                    r.skip(18);
                    let (x, y) = (r.i16(), r.i16());
                    match kind & 0x7f {
                        k @ (2 | 3) => self.key(detail, k == 2),
                        k @ (4 | 5) => self.button(detail as u32, k == 4),
                        6 => {
                            let (ox, oy) = (self.input.x, self.input.y);
                            let (x, y) = if detail != 0 {
                                (ox + x, oy + y)
                            } else {
                                (x, y)
                            };
                            self.raw_motion((x - ox) as f64, (y - oy) as f64);
                            self.point(x.clamp(0, self.w - 1), y.clamp(0, self.h - 1));
                        }
                        _ => {}
                    }
                }
                _ => {}
            },
            15 => match data {
                0 => {
                    o.u16(1).u16(1);
                    self.reply(c, 0, o);
                }
                1 => {
                    o.u32(0).u32(0).u32(0).u32(0).u8(0);
                    self.reply(c, 3, o);
                }
                _ => {}
            },
            16 => match data {
                0 => {
                    o.u16(1).u16(1);
                    self.reply(c, 0, o);
                }
                1 | 2 | 7 => self.reply(c, 0, o),
                _ => {}
            },
            17 => self.glx(c, data, r)?,
            18 if self.has_card() => self.dri3(c, data, r)?,
            19 if self.has_card() => self.present_request(c, data, r)?,
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    /// The longest run of ids a client has not used.
    fn free_ids(&self, c: Cid) -> (u32, u32) {
        let mut used: Vec<u32> = self.things.keys().copied().collect();
        used.retain(|i| owner(*i) == c);
        used.push((c + 1) << 21);
        used.sort_unstable();
        let mut best = (0, 0);
        let mut from = c << 21;
        for u in used {
            if u - from > best.1 {
                best = (from, u - from);
            }
            from = u + 1;
        }
        best
    }

    // ---- MIT-SHM

    fn segment(&self, id: Xid) -> Res<Rc<Segment>> {
        match self.things.get(&id) {
            Some(Thing::Shm(s)) => Ok(s.clone()),
            _ => Err((128, id)),
        }
    }

    fn shm(&mut self, c: Cid, major: u8, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            0 => {
                o.u16(1).u16(2).u16(0).u16(0).u8(2);
                self.reply(c, 0, o);
            }
            1 => {
                let (id, shmid) = (r.u32(), r.u32());
                let s = sys::Shared::attach(shmid as i32).map_err(|_| (err::ACCESS, shmid))?;
                self.add(c, id, Thing::Shm(Rc::new(Segment::Shm(RefCell::new(s)))))?;
            }
            2 => {
                let id = r.u32();
                self.segment(id)?;
                self.free(id);
            }
            3 => {
                let (d, g) = (r.u32(), r.u32());
                let (tw, th) = (r.u16() as i32, r.u16() as i32);
                let (sx, sy) = (r.u16() as i32, r.u16() as i32);
                let (w, h) = (r.u16() as i32, r.u16() as i32);
                let (x, y) = (r.i16(), r.i16());
                let (depth, format, tell) = (r.u8(), r.u8(), r.u8());
                r.skip(1);
                let (seg, at) = (r.u32(), r.u32());
                let s = self.segment(seg)?;
                let (t, gc) = self.pen(d, g)?;
                let (w, h) = (w.min(tw - sx), h.min(th - sy));
                if w > 0 && h > 0 {
                    // The picture's own place would be up and left.
                    let part = Region::rect(Rect::new(x + t.x, y + t.y, w, h));
                    let t = draw::Target {
                        clip: Rc::new(t.clip.intersect(&part)),
                        ..t
                    };
                    let all = Rect::new(x - sx, y - sy, tw, th);
                    s.with(|b| {
                        let b = b.get(at as usize..).unwrap_or(&[]);
                        req::put_image(&t, &gc, format, depth, 0, all, b);
                    });
                    self.drew(d);
                }
                if tell != 0 {
                    o.u8(SHM_EVENT).zero(3).u32(d).u16(3).u8(major).u8(0);
                    o.u32(seg).u32(at).zero(12);
                    self.send(c, o.0);
                }
            }
            4 => {
                let d = r.u32();
                let rect = Rect::new(r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
                let (planes, format) = (r.u32(), r.u8());
                r.skip(3);
                let (seg, at) = (r.u32(), r.u32());
                let s = self.segment(seg)?;
                self.settle(d);
                let mut px = Vec::new();
                self.get_image(d, rect, format, planes, &mut px)?;
                if !s.write(at as usize, &px) {
                    return Err((err::ACCESS, at));
                }
                let depth = self.size_of(d)?.2;
                o.u32(self.win(d).map_or(0, |w| w.visual))
                    .u32(px.len() as u32);
                self.reply(c, depth, o);
            }
            6 => {
                let id = r.u32();
                let fd = self.take_fd(c)?;
                let len = sys::file_len(fd);
                let map = sys::Map::new(fd, len, 0, true);
                sys::close_fd(fd);
                let map = map.map_err(|_| (err::ACCESS, id))?;
                let s = Segment::File(RefCell::new(map));
                self.add(c, id, Thing::Shm(Rc::new(s)))?;
            }
            7 => {
                let (id, len) = (r.u32(), r.u32() as usize);
                let fd = sys::memfd(len).map_err(|_| (err::ALLOC, 0))?;
                let map = sys::Map::new(fd, len, 0, true).map_err(|_| (err::ALLOC, 0))?;
                let s = Segment::File(RefCell::new(map));
                self.add(c, id, Thing::Shm(Rc::new(s)))?;
                self.pass(c, fd);
                self.reply(c, 1, o);
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    // ---- XFIXES

    fn region(&self, id: Xid) -> Res<&Region> {
        match self.things.get(&id) {
            Some(Thing::Region(r)) => Ok(r),
            _ => Err((140, id)), // BadRegion
        }
    }

    fn set_region(&mut self, id: Xid, v: Region) -> Res {
        self.region(id)?;
        self.things.insert(id, Thing::Region(v));
        Ok(())
    }

    /// A region by its id; 0 is none.
    fn maybe_region(&self, id: Xid) -> Res<Option<Region>> {
        Ok(if id == 0 {
            None
        } else {
            Some(self.region(id)?.clone())
        })
    }

    fn xfixes(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            0 => {
                version(&mut o, 5, 0);
                self.reply(c, 0, o);
            }
            2 => {
                let (win, atom, mask) = (r.u32(), r.u32(), r.u32());
                self.win(win)?;
                self.selection_events
                    .retain(|e| (e.0, e.1, e.2) != (c, win, atom));
                if mask != 0 {
                    self.selection_events.push((c, win, atom, mask));
                }
            }
            4 | 25 => {
                let cursor = self.cursor_now();
                let blank = Image::new(1, 1, 32);
                let (img, hot) = match cursor.as_deref() {
                    Some(way::Cursor::Image(i, hot)) => (i, *hot),
                    _ => (&blank, (0, 0)),
                };
                o.i16(self.input.x).i16(self.input.y).i16(img.w).i16(img.h);
                o.i16(hot.0).i16(hot.1).u32(1).zero(8);
                img.px.iter().for_each(|p| _ = o.u32(*p));
                self.reply(c, 0, o);
            }
            5 => {
                let id = r.u32();
                self.add(c, id, Thing::Region(Region::of(&r.rects())))?;
            }
            6 => {
                let (id, p) = (r.u32(), r.u32());
                let v = req::ones(&self.pixmap(p)?.borrow());
                self.add(c, id, Thing::Region(v))?;
            }
            7 => {
                let (id, win) = (r.u32(), r.u32());
                let w = self.win(win)?;
                let whole = Region::rect(Rect::new(0, 0, w.w, w.h));
                let v = w.shape.clone().unwrap_or(whole);
                self.add(c, id, Thing::Region(v))?;
            }
            8 => {
                let (id, gc) = (r.u32(), r.u32());
                let v = self.gc(gc)?.clip.clone().unwrap_or_default();
                self.add(c, id, Thing::Region(v))?;
            }
            9 => {
                let (id, p) = (r.u32(), r.u32());
                let v = self.picture(p)?.clip.clone().unwrap_or_default();
                self.add(c, id, Thing::Region(v))?;
            }
            10 => {
                let id = r.u32();
                self.region(id)?;
                self.free(id);
            }
            11 => {
                let id = r.u32();
                self.set_region(id, Region::of(&r.rects()))?;
            }
            12 => {
                let (from, to) = (r.u32(), r.u32());
                let v = self.region(from)?.clone();
                self.set_region(to, v)?;
            }
            13..=15 => {
                let (a, b, to) = (r.u32(), r.u32(), r.u32());
                let (mut a, b) = (self.region(a)?.clone(), self.region(b)?);
                match op {
                    13 => a.union(b),
                    14 => a = a.intersect(b),
                    _ => a.subtract(b),
                }
                self.set_region(to, a)?;
            }
            16 => {
                let from = r.u32();
                let rect = Rect::new(r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
                let to = r.u32();
                let mut v = Region::rect(rect);
                v.subtract(self.region(from)?);
                self.set_region(to, v)?;
            }
            17 => {
                let (id, x, y) = (r.u32(), r.i16(), r.i16());
                let v = self.region(id)?.clone().moved(x, y);
                self.set_region(id, v)?;
            }
            18 => {
                let (from, to) = (r.u32(), r.u32());
                let v = Region::rect(self.region(from)?.bounds());
                self.set_region(to, v)?;
            }
            19 => {
                let v = self.region(r.u32())?;
                o.rect(&v.bounds()).zero(16);
                for r in v.sorted() {
                    o.rect(&r);
                }
                self.reply(c, 0, o);
            }
            20 => {
                let (gc, id, x, y) = (r.u32(), r.u32(), r.i16(), r.i16());
                let clip = self.maybe_region(id)?;
                let mut g = self.gc(gc)?.clone();
                (g.clip, g.clip_origin) = (clip, (x, y));
                self.things.insert(gc, Thing::Gc(Box::new(g)));
            }
            21 => {
                let (win, kind) = (r.u32(), r.u8());
                r.skip(3);
                let (x, y, id) = (r.i16(), r.i16(), r.u32());
                let v = self.maybe_region(id)?.map(|v| v.moved(x, y));
                self.win(win)?;
                self.set_shape(win, kind, v);
            }
            22 => {
                let (p, id, x, y) = (r.u32(), r.u32(), r.i16(), r.i16());
                let clip = self.maybe_region(id)?;
                let p = self.picture_mut(p)?;
                (p.clip, p.origin) = (clip, (x, y));
            }
            24 => self.reply(c, 0, o),
            28 => {
                let (from, to) = (r.u32(), r.u32());
                let [left, right, top, bottom] = [r.u16(), r.u16(), r.u16(), r.u16()];
                let grow = |r: &Rect| {
                    let (l, t) = (left as i32, top as i32);
                    let (w, h) = (l + right as i32, t + bottom as i32);
                    Rect::new(r.x - l, r.y - t, r.w + w, r.h + h)
                };
                let all: Vec<Rect> = self.region(from)?.0.iter().map(grow).collect();
                self.set_region(to, Region::of(&all))?;
            }
            29 => {
                self.input.hidden.push(c);
                self.cursor_changed();
            }
            30 => {
                if let Some(i) = self.input.hidden.iter().position(|h| *h == c) {
                    self.input.hidden.remove(i);
                }
                self.cursor_changed();
            }
            1 | 3 | 23 | 26 | 27 | 31 | 32 => {}
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    // ---- SHAPE

    fn set_shape(&mut self, win: Xid, kind: u8, v: Option<Region>) {
        let apply = move |s: &mut Server| {
            if let Ok(w) = s.win_mut(win) {
                match kind {
                    0 => w.shape = v,
                    2 => w.shape_input = v,
                    _ => {}
                }
            }
        };
        match self.top_of(win) {
            Some(t) if kind == 0 => self.rearrange(t, apply),
            _ => apply(self),
        }
        let Ok(w) = self.win(win) else { return };
        let whole = Rect::new(0, 0, w.w, w.h);
        let s = if kind == 2 { &w.shape_input } else { &w.shape };
        let (bounds, shaped) = (s.as_ref().map_or(whole, |s| s.bounds()), s.is_some());
        let to = w.shape_events.clone();
        for c in to {
            let mut o = Out::default();
            o.u8(SHAPE_EVENT).u8(kind).u16(0).u32(win).rect(&bounds);
            o.u32(self.now()).u8(shaped as u8).zero(11);
            self.send(c, o.0);
        }
        self.shape_changed(win);
        self.look_under();
    }

    fn shape(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        let of = |w: &Window, kind: u8| {
            let whole = Region::rect(Rect::new(0, 0, w.w, w.h));
            let s = if kind == 2 { &w.shape_input } else { &w.shape };
            s.clone().unwrap_or(whole)
        };
        match op {
            0 => {
                o.u16(1).u16(1);
                self.reply(c, 0, o);
            }
            1..=3 => {
                let (how, kind) = (r.u8(), r.u8());
                let from = r.u8();
                r.skip(1);
                let (win, x, y) = (r.u32(), r.i16(), r.i16());
                let w = self.win(win)?;
                let old = of(w, kind);
                let new = match op {
                    1 => Some(Region::of(&r.rects())),
                    2 => match r.u32() {
                        0 => None,
                        p => Some(req::ones(&self.pixmap(p)?.borrow())),
                    },
                    _ => Some(of(self.win(r.u32())?, from)),
                };
                let Some(new) = new.map(|n| n.moved(x, y)) else {
                    self.set_shape(win, kind, None);
                    return Ok(());
                };
                let v = match how {
                    0 => new,
                    1 => {
                        let mut v = old;
                        v.union(&new);
                        v
                    }
                    2 => old.intersect(&new),
                    3 => {
                        let mut v = old;
                        v.subtract(&new);
                        v
                    }
                    _ => {
                        let mut v = new;
                        v.subtract(&old);
                        v
                    }
                };
                self.set_shape(win, kind, Some(v));
            }
            4 => {
                let kind = r.u8();
                r.skip(3);
                let (win, x, y) = (r.u32(), r.i16(), r.i16());
                let w = self.win(win)?;
                let s = if kind == 2 { &w.shape_input } else { &w.shape };
                if let Some(s) = s.clone() {
                    self.set_shape(win, kind, Some(s.moved(x, y)));
                }
            }
            5 => {
                let w = self.win(r.u32())?;
                let whole = Rect::new(0, 0, w.w, w.h);
                let b = w.shape.as_ref().map_or(whole, |s| s.bounds());
                o.u8(w.shape.is_some() as u8)
                    .u8(0)
                    .u16(0)
                    .rect(&b)
                    .rect(&whole);
                self.reply(c, 0, o);
            }
            6 => {
                let (win, on) = (r.u32(), r.u8());
                let w = self.win_mut(win)?;
                w.shape_events.retain(|e| *e != c);
                if on != 0 {
                    w.shape_events.push(c);
                }
            }
            7 => {
                let on = self.win(r.u32())?.shape_events.contains(&c);
                self.reply(c, on as u8, o);
            }
            8 => {
                let (win, kind) = (r.u32(), r.u8());
                let v = of(self.win(win)?, kind).sorted();
                o.u32(v.len() as u32).zero(20);
                v.iter().for_each(|r| _ = o.rect(r));
                self.reply(c, 0, o);
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    // ---- DAMAGE

    fn damage(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            0 => {
                version(&mut o, 1, 1);
                self.reply(c, 0, o);
            }
            1 => {
                let (id, drawable, level) = (r.u32(), r.u32(), r.u8());
                let (w, h, _) = self.size_of(drawable)?;
                let region = Region::default();
                self.add(
                    c,
                    id,
                    Thing::Damage(Damage {
                        client: c,
                        drawable,
                        level,
                        region,
                    }),
                )?;
                self.damages.insert(id);
                self.add_damage(id, Rect::new(0, 0, w, h));
            }
            2 => {
                let id = r.u32();
                self.free(id);
            }
            3 => {
                let (id, _repair, parts) = (r.u32(), r.u32(), r.u32());
                let Some(Thing::Damage(d)) = self.things.get_mut(&id) else {
                    return Err((152, id));
                };
                let had = std::mem::take(&mut d.region);
                if parts != 0 {
                    self.set_region(parts, had)?;
                }
            }
            4 => {
                let (d, region) = (r.u32(), r.u32());
                let b = self.region(region)?.bounds();
                self.tell_damage(d, b);
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    /// Part of a drawable was drawn on: tells those who watch it.
    pub fn tell_damage(&mut self, d: Xid, r: Rect) {
        for id in self.damages.clone() {
            let Some(Thing::Damage(m)) = self.things.get(&id) else {
                continue;
            };
            let on = m.drawable;
            if on == d {
                self.add_damage(id, r);
            } else if self.is_in(d, on) {
                let ((x, y), (px, py)) = (self.place(d), self.place(on));
                self.add_damage(id, Rect::new(r.x + x - px, r.y + y - py, r.w, r.h));
            }
        }
    }

    fn add_damage(&mut self, id: Xid, r: Rect) {
        let Some(Thing::Damage(m)) = self.things.get_mut(&id) else {
            return;
        };
        let news = m.region.is_empty();
        m.region.add(r);
        // At any level the whole is told once, until it is asked for.
        if !news && m.level != 0 {
            return;
        }
        let (c, d, level) = (m.client, m.drawable, m.level);
        let (w, h, _) = self.size_of(d).unwrap_or_default();
        let mut o = Out::default();
        o.u8(DAMAGE_EVENT).u8(level).u16(0).u32(d).u32(id);
        o.u32(self.now()).rect(&r).rect(&Rect::new(0, 0, w, h));
        self.send(c, o.0);
    }

    // ---- RANDR

    fn randr(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        let (w, h) = (self.w, self.h);
        let mm = |px: i32| (px * 254 / 960) as u32;
        match op {
            0 => {
                version(&mut o, 1, 5);
                self.reply(c, 0, o);
            }
            2 => {
                o.u32(1).u32(1).u32(ROOT).u16(0);
                self.reply(c, 3, o); // failed: the size is the desktop's
            }
            4 => {
                let (win, on) = (r.u32(), r.u16());
                self.win(win)?;
                self.randr.retain(|e| *e != (c, win));
                if on != 0 {
                    self.randr.push((c, win));
                }
            }
            5 => {
                o.u32(ROOT).u32(1).u32(1).u16(1).u16(0).u16(1).u16(60);
                o.u16(2).u16(0);
                o.i16(w).i16(h).u16(mm(w) as u16).u16(mm(h) as u16);
                o.u16(1).u16(60);
                self.reply(c, 1, o);
            }
            6 => {
                o.u16(320).u16(200).i16(w).i16(h);
                self.reply(c, 0, o);
            }
            8 | 25 => {
                let name = format!("{w}x{h}");
                o.u32(1).u32(1).u16(1).u16(1).u16(1).u16(name.len() as u16);
                o.zero(8).u32(CRTC).u32(OUTPUT);
                let clock = (w * h * 60) as u32;
                o.u32(MODE).i16(w).i16(h).u32(clock);
                o.i16(w).i16(w).i16(w).u16(0);
                o.i16(h).i16(h).i16(h).u16(name.len() as u16).u32(0);
                o.bytes(name.as_bytes()).pad();
                self.reply(c, 0, o);
            }
            9 => {
                let name = b"SegOS-1";
                o.u32(1).u32(CRTC).u32(mm(w)).u32(mm(h)).u8(0).u8(0);
                o.u16(1).u16(1).u16(1).u16(0).u16(name.len() as u16);
                o.u32(CRTC).u32(MODE).bytes(name).pad();
                self.reply(c, 0, o);
            }
            10 | 15 | 24 | 27 | 28 | 29 | 32 | 34 | 36 | 41 => self.reply(c, 0, o),
            11 => return Err((15, r.u32())),
            20 => {
                o.u32(1).i16(0).i16(0).i16(w).i16(h).u32(MODE);
                o.u16(1).u16(1).u16(1).u16(1).u32(OUTPUT).u32(OUTPUT);
                self.reply(c, 0, o);
            }
            // SetCrtcConfig: fine if it is what there is.
            21 => {
                let (_crtc, _a, _b) = (r.u32(), r.u32(), r.u32());
                let (_x, _y, mode) = (r.i16(), r.i16(), r.u32());
                o.u32(1);
                let status = if mode == MODE { 0 } else { 3 };
                self.reply(c, status, o);
            }
            22 => {
                o.u16(256);
                self.reply(c, 0, o);
            }
            23 => {
                o.u16(256).zero(22);
                for _ in 0..3 {
                    (0..256u16).for_each(|v| _ = o.u16(v * 257));
                }
                self.reply(c, 0, o);
            }
            31 => {
                o.u32(OUTPUT);
                self.reply(c, 0, o);
            }
            42 => {
                let name = self.atoms.id("SegOS-1");
                o.u32(1).u32(1).u32(1).zero(12);
                o.u32(name).u8(1).u8(1).u16(1).i16(0).i16(0).i16(w).i16(h);
                o.u32(mm(w)).u32(mm(h)).u32(OUTPUT);
                self.reply(c, 0, o);
            }
            _ => {}
        }
        Ok(())
    }

    /// The desktop has another size now.
    pub fn resize_screen(&mut self, w: i32, h: i32) {
        if (w, h) == (self.w, self.h) {
            return;
        }
        (self.w, self.h) = (w, h);
        if let Ok(root) = self.win_mut(ROOT) {
            (root.w, root.h) = (w, h);
        }
        let mut o = Out::default();
        o.u8(22).zero(3).u32(ROOT).u32(ROOT).u32(0);
        o.rect(&Rect::new(0, 0, w, h)).u16(0).zero(6);
        self.tell(ROOT, mask::STRUCTURE, o.0);
        let mm = |px: i32| px * 254 / 960;
        for (c, win) in self.randr.clone() {
            let mut o = Out::default();
            o.u8(RANDR_EVENT).u8(1).u16(0).u32(self.now()).u32(1);
            o.u32(ROOT).u32(win).u16(0).u16(0);
            o.i16(w).i16(h).i16(mm(w)).i16(mm(h));
            self.send(c, o.0);
        }
        self.manager_props();
    }

    // ---- SYNC

    fn sync(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        let long = |r: &mut In| (r.i32() as i64) << 32 | r.u32() as i64;
        match op {
            0 => {
                o.u8(3).u8(1);
                self.reply(c, 0, o);
            }
            1 => self.reply(c, 0, o),
            2 => {
                let (id, v) = (r.u32(), long(r));
                self.add(c, id, Thing::Counter(v))?;
            }
            3 | 4 => {
                let (id, v) = (r.u32(), long(r));
                let Some(Thing::Counter(n)) = self.things.get_mut(&id) else {
                    return Err((134, id));
                };
                *n = if op == 3 { v } else { n.wrapping_add(v) };
                self.wake();
            }
            5 => {
                let Some(Thing::Counter(n)) = self.things.get(&r.u32()) else {
                    return Err((134, 0));
                };
                o.u32((n >> 32) as u32).u32(*n as u32);
                self.reply(c, 0, o);
            }
            6 | 11 | 17 => {
                let id = r.u32();
                self.free(id);
                self.wake();
            }
            7 => {
                let (id, _kind, v) = (r.u32(), r.u32(), long(r));
                self.wait(c, Wait::Counter(id, v));
            }
            8 => {
                let id = r.u32();
                self.add(c, id, Thing::Other)?;
            }
            9 | 12 => {}
            10 => return Err((135, r.u32())),
            13 => self.reply(c, 0, o),
            14 => {
                let (_d, id, on) = (r.u32(), r.u32(), r.u8() != 0);
                self.add(c, id, Thing::Fence(Fence { on, shared: None }))?;
            }
            15 | 16 => {
                if let Some(Thing::Fence(f)) = self.things.get_mut(&r.u32()) {
                    f.set(op == 15);
                }
                self.wake();
            }
            18 => {
                let on = matches!(self.things.get(&r.u32()), Some(Thing::Fence(f)) if f.is_on());
                o.u8(on as u8);
                self.reply(c, 0, o);
            }
            19 => {
                let n = r.left() / 4;
                self.wait(c, Wait::Fence((0..n).map(|_| r.u32()).collect()));
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    fn over(&self, w: &Wait) -> bool {
        match w {
            Wait::Fence(l) => l.iter().any(|id| match self.things.get(id) {
                Some(Thing::Fence(f)) => f.is_on(),
                _ => true,
            }),
            Wait::Counter(id, v) => match self.things.get(id) {
                Some(Thing::Counter(n)) => n >= v,
                _ => true,
            },
        }
    }

    fn wait(&mut self, c: Cid, w: Wait) {
        if !self.over(&w)
            && let Some(cl) = self.clients.get_mut(&c)
        {
            cl.waits = Some(w);
        }
    }

    /// Lets those go on whose wait is over.
    pub fn wake(&mut self) {
        let done: Vec<Cid> = self
            .clients
            .iter()
            .filter(|(_, cl)| cl.waits.as_ref().is_some_and(|w| self.over(w)))
            .map(|(c, _)| *c)
            .collect();
        for c in done {
            if let Some(cl) = self.clients.get_mut(&c) {
                cl.waits = None;
            }
        }
    }

    // ---- RENDER

    fn picture(&self, id: Xid) -> Res<&Picture> {
        match self.things.get(&id) {
            Some(Thing::Picture(p)) => Ok(p),
            _ => Err((RENDER_ERROR + 1, id)),
        }
    }

    fn picture_mut(&mut self, id: Xid) -> Res<&mut Picture> {
        match self.things.get_mut(&id) {
            Some(Thing::Picture(p)) => Ok(p),
            _ => Err((RENDER_ERROR + 1, id)),
        }
    }

    /// A picture to draw from.
    fn source(&self, id: Xid) -> Res<Source> {
        let p = self.picture(id)?;
        let paint = match (&p.paint, &p.pixmap) {
            (Some(x), _) => x.clone(),
            (_, Some(img)) => {
                let r = img.borrow().rect();
                Paint::Pixels(img.clone(), r, p.format)
            }
            _ => {
                let (w, h, _) = self.size_of(p.drawable)?;
                let t = self.target(p.drawable, true)?;
                if t.clip.is_empty() {
                    Paint::Solid(0)
                } else {
                    Paint::Pixels(t.img, Rect::new(t.x, t.y, w, h), p.format)
                }
            }
        };
        Ok(Source {
            paint,
            repeat: p.repeat,
            transform: p.transform,
            smooth: p.smooth,
        })
    }

    /// One to draw on.
    fn canvas(&self, id: Xid) -> Res<(draw::Target, Format, Xid)> {
        let p = self.picture(id)?;
        if p.paint.is_some() {
            return Err((RENDER_ERROR + 1, id));
        }
        let mut t = match &p.pixmap {
            Some(img) => draw::Target::whole(img),
            None => self.target(p.drawable, p.inferiors)?,
        };
        if let Some(clip) = &p.clip {
            let own = clip.clone().moved(t.x + p.origin.0, t.y + p.origin.1);
            t.clip = Rc::new(t.clip.intersect(&own));
        }
        Ok((t, p.format, p.drawable))
    }

    fn picture_values(&mut self, p: &mut Picture, r: &mut In) -> Res {
        let m = r.u32();
        for bit in 0..13 {
            if m & 1 << bit == 0 {
                continue;
            }
            let v = r.u32();
            match bit {
                0 => p.repeat = v as u8,
                4 => p.origin.0 = v as i32,
                5 => p.origin.1 = v as i32,
                6 if v == 0 => p.clip = None,
                6 => p.clip = Some(req::ones(&self.pixmap(v)?.borrow())),
                8 => p.inferiors = v == 1,
                9 => p.hard = v == 1,
                12 => p.each = v != 0,
                _ => {}
            }
        }
        Ok(())
    }

    fn render(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            0 => {
                version(&mut o, 0, 11);
                self.reply(c, 0, o);
            }
            1 => {
                o.u32(4).u32(1).u32(6).u32(2).u32(1).u32(0);
                for id in 0x31..=0x34u32 {
                    let f = Format::of(id).unwrap();
                    o.u32(id).u8(1).u8(f.depth()).u16(0);
                    let rgb = matches!(f, Format::Argb | Format::Rgb);
                    let m = if rgb { 0xff } else { 0 };
                    let (red, green) = if rgb { (16, 8) } else { (0, 0) };
                    o.u16(red).u16(m).u16(green).u16(m).u16(0).u16(m);
                    let (at, alpha) = match f {
                        Format::Argb => (24, 0xff),
                        Format::Rgb => (0, 0),
                        Format::A8 => (0, 0xff),
                        Format::A1 => (0, 1),
                    };
                    o.u16(at).u16(alpha).u32(0);
                }
                o.u32(6).u32(0x33);
                for depth in [24, 32, 1, 4, 8, 16] {
                    let v = match depth {
                        24 => Some((VISUAL, 0x33)),
                        32 => Some((VISUAL_ARGB, 0x34)),
                        _ => None,
                    };
                    o.u8(depth).u8(0).u16(v.is_some() as u16).u32(0);
                    if let Some((v, f)) = v {
                        o.u32(v).u32(f);
                    }
                }
                o.u32(0);
                self.reply(c, 0, o);
            }
            2 => self.reply(c, 0, o),
            4 => {
                let (id, d, f) = (r.u32(), r.u32(), r.u32());
                let f = Format::of(f).ok_or((RENDER_ERROR, f))?;
                if self.size_of(d)?.2 != f.depth() {
                    return Err((err::MATCH, d));
                }
                let mut p = Picture::of(d, f, None);
                p.pixmap = self.pixmap(d).ok();
                self.picture_values(&mut p, r)?;
                self.add(c, id, Thing::Picture(Box::new(p)))?;
            }
            5 => {
                let id = r.u32();
                let mut p = self.picture(id)?.clone();
                self.picture_values(&mut p, r)?;
                self.things.insert(id, Thing::Picture(Box::new(p)));
            }
            6 => {
                let (id, x, y) = (r.u32(), r.i16(), r.i16());
                let p = self.picture_mut(id)?;
                p.origin = (x, y);
                p.clip = Some(Region::of(&r.rects()));
            }
            7 | 19 => {
                let id = r.u32();
                self.free(id);
            }
            8 => {
                let how = r.u8();
                r.skip(3);
                let (src, mask, dst) = (r.u32(), r.u32(), r.u32());
                let (sx, sy, mx, my) = (r.i16(), r.i16(), r.i16(), r.i16());
                let rect = Rect::new(r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
                let src = self.source(src)?;
                let (t, f, d) = self.canvas(dst)?;
                let m;
                let mask = if mask == 0 {
                    Mask::None
                } else {
                    m = self.source(mask)?;
                    Mask::Source(&m, self.picture(mask)?.each)
                };
                render::composite(&t, f, how, &src, &mask, (sx, sy), (mx, my), rect);
                self.drew(d);
            }
            10..=13 => self.traps(op, r)?,
            17 => {
                let (id, f) = (r.u32(), r.u32());
                let format = Format::of(f).ok_or((RENDER_ERROR, f))?;
                let g = Glyphs {
                    format,
                    all: HashMap::new(),
                };
                self.add(c, id, Thing::Glyphs(Rc::new(RefCell::new(g))))?;
            }
            18 => {
                let (id, old) = (r.u32(), r.u32());
                let g = self.glyph_set(old)?;
                self.add(c, id, Thing::Glyphs(g))?;
            }
            20 => {
                let set = self.glyph_set(r.u32())?;
                add_glyphs(&mut set.borrow_mut(), r);
            }
            22 => {
                let set = self.glyph_set(r.u32())?;
                while r.left() >= 4 {
                    set.borrow_mut().all.remove(&r.u32());
                }
            }
            23..=25 => self.glyphs(op, r)?,
            26 => {
                let how = r.u8();
                r.skip(3);
                let (dst, v) = (r.u32(), argb(colour(r)));
                let (t, f, d) = self.canvas(dst)?;
                let src = Source::solid(v);
                for rect in r.rects() {
                    render::composite(&t, f, how, &src, &Mask::None, (0, 0), (0, 0), rect);
                }
                self.drew(d);
            }
            27 => {
                let (id, src, x, y) = (r.u32(), r.u32(), r.u16(), r.u16());
                let p = self.picture(src)?;
                let (w, h) = match &p.pixmap {
                    Some(i) => (i.borrow().w, i.borrow().h),
                    None => (1, 1),
                };
                let img = Image::shared(w, h, 32);
                let all = Rect::new(0, 0, w, h);
                let t = draw::Target::whole(&img);
                let src = self.source(src)?;
                let none = Mask::None;
                render::composite(&t, Format::Argb, 1, &src, &none, (0, 0), (0, 0), all);
                let img = std::mem::replace(&mut *img.borrow_mut(), Image::new(1, 1, 32));
                let cursor = way::Cursor::Image(img, (x as i32, y as i32));
                self.add(c, id, Thing::Cursor(Rc::new(cursor)))?;
            }
            28 => {
                let id = r.u32();
                let m: [f64; 9] = std::array::from_fn(|_| r.fixed());
                let same = m == [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
                self.picture_mut(id)?.transform = (!same).then_some(m);
            }
            29 => {
                let names = ["nearest", "bilinear", "fast", "good", "best"];
                o.u32(0).u32(names.len() as u32).zero(16);
                for n in names {
                    o.u8(n.len() as u8).bytes(n.as_bytes());
                }
                self.reply(c, 0, o);
            }
            30 => {
                let (id, n) = (r.u32(), r.u16() as usize);
                r.skip(2);
                let name = r.text(n);
                self.picture_mut(id)?.smooth = !matches!(&*name, "nearest" | "fast");
            }
            // An animated cursor stays as its first picture.
            31 => {
                let (id, first) = (r.u32(), r.u32());
                let Some(Thing::Cursor(k)) = self.things.get(&first) else {
                    return Err((err::CURSOR, first));
                };
                let k = k.clone();
                self.add(c, id, Thing::Cursor(k))?;
            }
            32 => {}
            33 => {
                let (id, v) = (r.u32(), argb(colour(r)));
                let mut p = Picture::of(0, Format::Argb, Some(Paint::Solid(v)));
                p.repeat = 1;
                self.add(c, id, Thing::Picture(Box::new(p)))?;
            }
            34..=36 => {
                let id = r.u32();
                let mut f = || r.fixed();
                let paint = match op {
                    34 => Paint::Linear([f(), f(), f(), f()], stops(r)),
                    35 => {
                        let [x1, y1, x2, y2, r1, r2] = [f(), f(), f(), f(), f(), f()];
                        Paint::Radial([x1, y1, r1, x2, y2, r2], stops(r))
                    }
                    _ => Paint::Conical([f(), f(), f()], stops(r)),
                };
                let p = Picture::of(0, Format::Argb, Some(paint));
                self.add(c, id, Thing::Picture(Box::new(p)))?;
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    /// Trapezoids and triangles, with soft edges.
    fn traps(&mut self, op: u8, r: &mut In) -> Res {
        let how = r.u8();
        r.skip(3);
        let (src, dst, mask) = (r.u32(), r.u32(), r.u32());
        let (sx, sy) = (r.i16(), r.i16());
        let source = self.source(src)?;
        let (t, f, d) = self.canvas(dst)?;
        let hard = self.picture(dst)?.hard || mask == 0x31;
        let mut traps: Vec<[f64; 10]> = Vec::new();
        let mut corners: Vec<[(f64, f64); 3]> = Vec::new();
        if op == 10 {
            while r.left() >= 40 {
                traps.push(std::array::from_fn(|_| r.fixed()));
            }
        } else {
            let mut p = Vec::with_capacity(r.left() / 8);
            while r.left() >= 8 {
                p.push((r.fixed(), r.fixed()));
            }
            corners = match op {
                11 => p
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| [c[0], c[1], c[2]])
                    .collect(),
                12 => p.windows(3).map(|c| [c[0], c[1], c[2]]).collect(),
                _ => p.windows(2).skip(1).map(|c| [p[0], c[0], c[1]]).collect(),
            };
        }
        // Where all this is, and where the source begins.
        let (mut a, mut b) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
        let mut grow = |x: f64, y: f64| {
            a = (a.0.min(x), a.1.min(y));
            b = (b.0.max(x), b.1.max(y));
        };
        // Top, bottom, then two points of the left and the right side.
        let at = |x1: f64, y1: f64, x2: f64, y2: f64, y: f64| {
            if y1 == y2 {
                x1
            } else {
                x1 + (y - y1) * (x2 - x1) / (y2 - y1)
            }
        };
        for t in &traps {
            for y in [t[0], t[1]] {
                grow(at(t[2], t[3], t[4], t[5], y), y);
                grow(at(t[6], t[7], t[8], t[9], y), y);
            }
        }
        corners.iter().flatten().for_each(|p| grow(p.0, p.1));
        let first = match (traps.first(), corners.first()) {
            (Some(t), _) => (t[2], t[3]),
            (_, Some(c)) => c[0],
            _ => return Ok(()),
        };
        let first = (first.0.floor() as i32, first.1.floor() as i32);
        let (x, y) = (a.0.floor().max(-1e6) as i32, a.1.floor().max(-1e6) as i32);
        let (x2, y2) = (b.0.ceil().min(1e6) as i32, b.1.ceil().min(1e6) as i32);
        let clip = t.clip.bounds();
        let clip = Rect::new(clip.x - t.x, clip.y - t.y, clip.w, clip.h);
        let Some(rect) = Rect::new(x, y, x2 - x, y2 - y).intersect(&clip) else {
            return Ok(());
        };
        let mut cover = Cover::new(rect);
        cover.hard = hard;
        for t in &traps {
            cover.between(
                t[0],
                t[1],
                |y| at(t[2], t[3], t[4], t[5], y),
                |y| at(t[6], t[7], t[8], t[9], y),
            );
        }
        for c in corners {
            cover.triangle(c);
        }
        let bytes = cover.bytes();
        let from = (sx + rect.x - first.0, sy + rect.y - first.1);
        let mask = Mask::Bytes(&bytes, rect.w);
        render::composite(&t, f, how, &source, &mask, from, (0, 0), rect);
        self.drew(d);
        Ok(())
    }

    fn glyph_set(&self, id: Xid) -> Res<Rc<RefCell<Glyphs>>> {
        match self.things.get(&id) {
            Some(Thing::Glyphs(g)) => Ok(g.clone()),
            _ => Err((RENDER_ERROR + 3, id)),
        }
    }

    fn glyphs(&mut self, op: u8, r: &mut In) -> Res {
        let how = r.u8();
        r.skip(3);
        let (src, dst, _format, set) = (r.u32(), r.u32(), r.u32(), r.u32());
        let (sx, sy) = (r.i16(), r.i16());
        let source = self.source(src)?;
        let (t, f, d) = self.canvas(dst)?;
        let mut set = self.glyph_set(set)?;
        let (mut x, mut y) = (0, 0);
        let mut first = None;
        while r.left() >= 8 {
            let n = r.u8();
            r.skip(3);
            if n == 255 {
                set = self.glyph_set(r.u32())?;
                continue;
            }
            x += r.i16();
            y += r.i16();
            let from = *first.get_or_insert((x, y));
            let set = set.borrow();
            for _ in 0..n {
                let id = match op {
                    23 => r.u8() as u32,
                    24 => r.u16() as u32,
                    _ => r.u32(),
                };
                let Some(g) = set.all.get(&id) else { continue };
                let rect = Rect::new(x - g.x, y - g.y, g.w, g.h);
                let s = (sx + rect.x - from.0, sy + rect.y - from.1);
                let mask = match &g.pic {
                    Some(p) => Mask::Source(p, true),
                    None => Mask::Bytes(&g.cover, g.w),
                };
                render::composite(&t, f, how, &source, &mask, s, (0, 0), rect);
                x += g.dx;
                y += g.dy;
            }
            r.pad();
        }
        self.drew(d);
        Ok(())
    }
}

fn add_glyphs(set: &mut Glyphs, r: &mut In) {
    let n = r.u32();
    if n as usize > r.left() / 16 {
        return;
    }
    let ids: Vec<u32> = (0..n).map(|_| r.u32()).collect();
    let infos: Vec<[i32; 6]> = (0..n)
        .map(|_| {
            let (w, h) = (r.u16() as i32, r.u16() as i32);
            [w, h, r.i16(), r.i16(), r.i16(), r.i16()]
        })
        .collect();
    let depth = set.format.depth();
    for (id, [w, h, x, y, dx, dy]) in ids.into_iter().zip(infos) {
        let line = req::stride(w, depth);
        let b = r.bytes(line * h as usize);
        let mut g = Glyph {
            w,
            h,
            x,
            y,
            dx,
            dy,
            cover: Vec::new(),
            pic: None,
        };
        let all = (0..h).flat_map(|y| (0..w).map(move |x| (x, y)));
        let px = all.map(|(x, y)| req::pixel(b, line, depth, x, y));
        match set.format {
            Format::A8 => g.cover = px.map(|p| p as u8).collect(),
            Format::A1 => g.cover = px.map(|p| p as u8 * 255).collect(),
            _ if w > 0 && h > 0 => {
                let img: Pic = Image::shared(w, h, 32);
                img.borrow_mut().px = px.collect();
                let paint = Paint::Pixels(img, Rect::new(0, 0, w, h), Format::Argb);
                let mut s = Source::solid(0);
                (s.paint, s.repeat) = (paint, 0);
                g.pic = Some(s);
            }
            _ => {}
        }
        set.all.insert(id, Rc::new(g));
    }
}
