//! The core protocol's requests.

use super::draw::{self, Fill, Gc, Image, Pic, Target};
use super::region::Region;
use super::*;
use crate::font::{Font, Glyph};

const NAMES: &str = "CreateWindow ChangeWindowAttributes GetWindowAttributes DestroyWindow \
DestroySubwindows ChangeSaveSet ReparentWindow MapWindow MapSubwindows UnmapWindow \
UnmapSubwindows ConfigureWindow CirculateWindow GetGeometry QueryTree InternAtom GetAtomName \
ChangeProperty DeleteProperty GetProperty ListProperties SetSelectionOwner GetSelectionOwner \
ConvertSelection SendEvent GrabPointer UngrabPointer GrabButton UngrabButton \
ChangeActivePointerGrab GrabKeyboard UngrabKeyboard GrabKey UngrabKey AllowEvents GrabServer \
UngrabServer QueryPointer GetMotionEvents TranslateCoordinates WarpPointer SetInputFocus \
GetInputFocus QueryKeymap OpenFont CloseFont QueryFont QueryTextExtents ListFonts \
ListFontsWithInfo SetFontPath GetFontPath CreatePixmap FreePixmap CreateGC ChangeGC CopyGC \
SetDashes SetClipRectangles FreeGC ClearArea CopyArea CopyPlane PolyPoint PolyLine PolySegment \
PolyRectangle PolyArc FillPoly PolyFillRectangle PolyFillArc PutImage GetImage PolyText8 \
PolyText16 ImageText8 ImageText16 CreateColormap FreeColormap CopyColormapAndFree \
InstallColormap UninstallColormap ListInstalledColormaps AllocColor AllocNamedColor \
AllocColorCells AllocColorPlanes FreeColors StoreColors StoreNamedColor QueryColors \
LookupColor CreateCursor CreateGlyphCursor FreeCursor RecolorCursor QueryBestSize";

pub fn name(op: u8) -> String {
    if op >= 128 {
        return ext::NAMES
            .get(op as usize - 128)
            .map_or(format!("extension {op}"), |n| n.0.into());
    }
    let n = NAMES.split(' ').nth((op as usize).wrapping_sub(1));
    n.map_or(format!("request {op}"), |n| n.into())
}

/// A font of the server's own drawing: programs of old ask for them.
pub struct CoreFont {
    font: RefCell<Font>,
    pub px: u16,
    pub ascent: i32,
    pub descent: i32,
    /// The cell of fixed fonts.
    cell: Option<i32>,
    glyphs: RefCell<HashMap<u16, Rc<Glyph>>>,
    pub cursors: bool,
    name: String,
}

impl CoreFont {
    fn open(name: &str) -> Option<CoreFont> {
        let lower = name.to_lowercase();
        let parts: Vec<&str> = lower.split('-').collect();
        let (mut px, mut bold, mut mono) = (13, lower.contains("bold"), true);
        if parts.len() == 15 {
            // Pixels, or tenths of a point at 96 dots an inch.
            let points = parts[8].parse::<u16>().unwrap_or(0) / 10 * 4 / 3;
            px = parts[7].parse().ok().filter(|&p| p > 0).unwrap_or(points);
            bold = parts[3] == "bold" || parts[3] == "demibold";
            let family = parts[2];
            mono = matches!(parts[11], "m" | "c")
                || ["fixed", "courier", "terminal", "clean", "lucidatypewriter"].contains(&family);
            if family == "nil" || lower.contains("jisx") || lower.contains("ksc") {
                return None;
            }
        } else if let Some((w, h)) = lower.trim_end_matches("bold").split_once('x')
            && w.parse::<u16>().is_ok()
        {
            px = h.parse().ok()?;
        } else if !matches!(&*lower, "fixed" | "variable" | "cursor") && !lower.contains('*') {
            return None;
        }
        let px = if px == 0 { 13 } else { px.clamp(6, 200) };
        let file = match (mono, bold) {
            (true, false) => "DejaVuSansMono",
            (true, true) => "DejaVuSansMono-Bold",
            (false, false) => "DejaVuSans",
            (false, true) => "DejaVuSans-Bold",
        };
        let font = Font::named(file);
        let mut font = font.unwrap_or_else(|| Font::pixel(bold));
        // Fonts are named by the height of a line, ours by the em's.
        let em = (px as f32 / 1.17).round().max(5.0) as u16;
        let cell = mono.then(|| font.glyph('m', em).advance.round() as i32);
        let descent = (px as f32 * 0.21).round() as i32;
        Some(CoreFont {
            font: RefCell::new(font),
            px: em,
            ascent: px as i32 - descent,
            descent,
            cell,
            glyphs: RefCell::default(),
            cursors: lower == "cursor",
            name: name.into(),
        })
    }

    fn glyph(&self, c: u16) -> Rc<Glyph> {
        if let Some(g) = self.glyphs.borrow().get(&c) {
            return g.clone();
        }
        let ch = char::from_u32(c as u32).unwrap_or(' ');
        let ch = if ch < ' ' { ' ' } else { ch };
        let mut g = self.font.borrow_mut().glyph(ch, self.px);
        g.advance = self.cell.map_or(g.advance.round(), |c| c as f32);
        // Black or white: there is nothing between in these fonts.
        g.alpha.iter_mut().for_each(|a| *a = (*a >= 110) as u8);
        let g = Rc::new(g);
        self.glyphs.borrow_mut().insert(c, g.clone());
        g
    }

    /// Left and right edge, width, ascent and descent, as the protocol
    /// has them.
    fn metrics(&self, c: u16) -> [i32; 5] {
        let g = self.glyph(c);
        if self.cell.is_some() {
            return [
                0,
                g.advance as i32,
                g.advance as i32,
                self.ascent,
                self.descent,
            ];
        }
        let (left, right) = (g.left, g.left + g.w as i32);
        [left, right, g.advance as i32, g.top, g.h as i32 - g.top]
    }

    fn write(m: [i32; 5], o: &mut Out) {
        for v in m {
            o.i16(v);
        }
        o.u16(0);
    }

    pub fn width(&self, text: &[u16]) -> i32 {
        text.iter().map(|c| self.glyph(*c).advance as i32).sum()
    }
}

/// Text as character codes: a byte each, or two with the high one first.
fn codes(b: &[u8], wide: bool) -> Vec<u16> {
    if wide {
        b.as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect()
    } else {
        b.iter().map(|b| *b as u16).collect()
    }
}

/// Bytes in a row of a picture as the protocol has it.
pub fn stride(w: i32, depth: u8) -> usize {
    match depth {
        1 => (w as usize).div_ceil(32) * 4,
        2..=8 => (w as usize).next_multiple_of(4),
        9..=16 => (w as usize * 2).next_multiple_of(4),
        _ => w as usize * 4,
    }
}

/// A pixel of such a picture.
pub fn pixel(b: &[u8], stride: usize, depth: u8, x: i32, y: i32) -> u32 {
    let (row, x) = (y as usize * stride, x as usize);
    match depth {
        1 => b.get(row + x / 8).map_or(0, |v| (v >> (x % 8) & 1) as u32),
        2..=8 => b.get(row + x).map_or(0, |v| *v as u32),
        9..=16 => b
            .get(row + x * 2..row + x * 2 + 2)
            .map_or(0, |v| u16::from_le_bytes([v[0], v[1]]) as u32),
        _ => b
            .get(row + x * 4..row + x * 4 + 4)
            .map_or(0, |v| u32::from_le_bytes(v.try_into().unwrap())),
    }
}

/// Colours by name: the common ones of X11's list.
fn named(name: &str) -> Option<u32> {
    let n = name
        .to_lowercase()
        .replace([' ', '_'], "")
        .replace("grey", "gray");
    if let Some(p) = n.strip_prefix("gray").and_then(|p| p.parse::<u32>().ok())
        && p <= 100
    {
        return Some((p * 255 + 50) / 100 * 0x01_0101);
    }
    if let Some(h) = n.strip_prefix('#') {
        let v = u32::from_str_radix(h, 16).ok()?;
        return match h.len() {
            3 => Some((v >> 8 & 15) << 20 | (v >> 4 & 15) << 12 | (v & 15) << 4),
            6 => Some(v),
            _ => None,
        };
    }
    const LIST: &str = "black 000000 white ffffff red ff0000 green 00ff00 blue 0000ff \
yellow ffff00 cyan 00ffff magenta ff00ff gray bebebe lightgray d3d3d3 darkgray a9a9a9 \
dimgray 696969 orange ffa500 brown a52a2a pink ffc0cb purple a020f0 navy 000080 \
navyblue 000080 maroon b03060 turquoise 40e0d0 violet ee82ee gold ffd700 tan d2b48c \
beige f5f5dc ivory fffff0 wheat f5deb3 salmon fa8072 coral ff7f50 tomato ff6347 \
khaki f0e68c plum dda0dd orchid da70d6 sienna a0522d firebrick b22222 chocolate d2691e \
steelblue 4682b4 skyblue 87ceeb lightblue add8e6 darkblue 00008b mediumblue 0000cd \
royalblue 4169e1 dodgerblue 1e90ff deepskyblue 00bfff cornflowerblue 6495ed \
slateblue 6a5acd slategray 708090 darkslategray 2f4f4f lightslategray 778899 \
forestgreen 228b22 seagreen 2e8b57 limegreen 32cd32 darkgreen 006400 palegreen 98fb98 \
lightgreen 90ee90 springgreen 00ff7f olivedrab 6b8e23 darkred 8b0000 indianred cd5c5c \
orangered ff4500 darkorange ff8c00 deeppink ff1493 hotpink ff69b4 lightpink ffb6c1 \
lightyellow ffffe0 lightcyan e0ffff aquamarine 7fffd4 azure f0ffff snow fffafa \
linen faf0e6 lavender e6e6fa mistyrose ffe4e1 gainsboro dcdcdc whitesmoke f5f5f5 \
ghostwhite f8f8ff antiquewhite faebd7 bisque ffe4c4 cornsilk fff8dc honeydew f0fff0 \
rosybrown bc8f8f goldenrod daa520 darkgoldenrod b8860b lightgoldenrod eedd82 \
darkviolet 9400d3 blueviolet 8a2be2 darkmagenta 8b008b darkcyan 008b8b \
cadetblue 5f9ea0 powderblue b0e0e6 burlywood deb887 sandybrown f4a460 peru cd853f \
cyan3 00cdcd green3 00cd00 red3 cd0000 yellow3 cdcd00 magenta3 cd00cd blue2 0000ee \
gray90 e5e5e5 lightsteelblue b0c4de thistle d8bfd8 greenyellow adff2f chartreuse 7fff00";
    let mut words = LIST.split_ascii_whitespace();
    while let (Some(w), Some(v)) = (words.next(), words.next()) {
        if w == n {
            return u32::from_str_radix(v, 16).ok();
        }
    }
    None
}

impl Server {
    /// Greets a new client: byte order, versions, and then the server's
    /// description.
    pub fn hello(&mut self, c: Cid) {
        let Some(cl) = self.clients.get_mut(&c) else {
            return;
        };
        let b = &cl.inbuf;
        if b.len() < 12 {
            return;
        }
        let word = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as usize;
        let len = 12 + word(6).next_multiple_of(4) + word(8).next_multiple_of(4);
        if b[0] != b'l' {
            let why = b"only programs of this machine's byte order";
            let mut o = Out::default();
            // (In that order: lengths would be read wrong.)
            o.u8(0).u8(why.len() as u8).u16(11u16.swap_bytes()).u16(0);
            o.u16((why.len().div_ceil(4) as u16).swap_bytes());
            o.bytes(why).pad();
            cl.out.extend(o.0);
            cl.gone = true;
            return;
        }
        if b.len() < len {
            return;
        }
        cl.inbuf.drain(..len);
        cl.ready = true;
        let vendor = b"SegOS";
        let mut o = Out::default();
        o.u32(1).u32(c << 21).u32(0x1f_ffff).u32(256);
        o.u16(vendor.len() as u16).u16(0xffff).u8(1).u8(6);
        o.u8(0).u8(0).u8(32).u8(32).u8(xkb::MIN).u8(xkb::MAX).u32(0);
        o.bytes(vendor).pad();
        for (depth, bits) in [(1, 1), (4, 8), (8, 8), (16, 16), (24, 32), (32, 32)] {
            o.u8(depth).u8(bits).u8(32).zero(5);
        }
        let mm = |px: i32| px * 254 / 960;
        o.u32(ROOT).u32(COLORMAP).u32(0xff_ffff).u32(0);
        let masks = self
            .win(ROOT)
            .map_or(0, |w| w.masks.iter().fold(0, |a, m| a | m.1));
        o.u32(masks).i16(self.w).i16(self.h);
        o.i16(mm(self.w)).i16(mm(self.h)).u16(1).u16(1);
        o.u32(VISUAL).u8(0).u8(0).u8(24).u8(6);
        for depth in [24, 32, 1, 4, 8, 16] {
            let visual = match depth {
                24 => Some(VISUAL),
                32 => Some(VISUAL_ARGB),
                _ => None,
            };
            o.u8(depth).u8(0).u16(visual.is_some() as u16).u32(0);
            if let Some(v) = visual {
                o.u32(v).u8(4).u8(8).u16(256);
                o.u32(0xff_0000).u32(0xff00).u32(0xff).u32(0);
            }
        }
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.out.extend_from_slice(&[1, 0]);
            for v in [11u16, 0, (o.0.len() / 4) as u16] {
                cl.out.extend_from_slice(&v.to_le_bytes());
            }
            cl.out.extend(o.0);
        }
    }

    fn atom_ok(&self, a: u32) -> Res<u32> {
        self.atoms.name(a).map(|_| a).ok_or((err::ATOM, a))
    }

    pub fn gc(&self, id: Xid) -> Res<&Gc> {
        match self.things.get(&id) {
            Some(Thing::Gc(g)) => Ok(g),
            _ => Err((err::GC, id)),
        }
    }

    pub fn pixmap(&self, id: Xid) -> Res<Pic> {
        match self.things.get(&id) {
            Some(Thing::Pixmap(p)) => Ok(p.clone()),
            _ => Err((err::PIXMAP, id)),
        }
    }

    /// A drawable and a context: where to draw, and how.
    pub fn pen(&self, d: Xid, g: Xid) -> Res<(Target, Gc)> {
        let gc = self.gc(g)?.clone();
        let t = self.target(d, gc.inferiors)?.clipped(&gc);
        Ok((t, gc))
    }

    pub fn request(&mut self, c: Cid, op: u8, data: u8, b: &[u8]) -> Res {
        let mut r = In::new(b);
        let r = &mut r;
        let mut o = Out::default();
        match op {
            1 => self.create_window(c, data, r)?,
            2 => {
                let id = r.u32();
                self.win(id)?;
                self.set_attributes(c, id, r)?;
            }
            3 => {
                let id = r.u32();
                let w = self.win(id)?;
                let all = w.masks.iter().fold(0, |a, m| a | m.1);
                let mine = w.masks.iter().find(|m| m.0 == c).map_or(0, |m| m.1);
                let shown = match (w.mapped, self.viewable(id)) {
                    (false, _) => 0,
                    (_, false) => 1,
                    _ => 2,
                };
                o.u32(w.visual).u16(if w.input_only { 2 } else { 1 });
                o.u8(w.bit_gravity).u8(w.win_gravity).u32(!0).u32(0);
                o.u8(w.save_under as u8)
                    .u8(1)
                    .u8(shown)
                    .u8(w.no_redirect as u8);
                o.u32(w.colormap)
                    .u32(all)
                    .u32(mine)
                    .u16(w.stop as u16)
                    .u16(0);
                let backing = w.backing;
                self.reply(c, backing, o);
            }
            4 => {
                let id = r.u32();
                self.win(id)?;
                self.destroy(id);
            }
            5 => {
                let id = r.u32();
                for w in self.win(id)?.children.clone() {
                    self.destroy(w);
                }
            }
            6 => {}
            7 => self.reparent(r)?,
            8 => {
                let id = r.u32();
                self.win(id)?;
                self.map(id);
            }
            9 => {
                let id = r.u32();
                for w in self.win(id)?.children.clone().into_iter().rev() {
                    self.map(w);
                }
            }
            10 => {
                let id = r.u32();
                self.win(id)?;
                self.unmap(id, false);
            }
            11 => {
                let id = r.u32();
                for w in self.win(id)?.children.clone() {
                    self.unmap(w, false);
                }
            }
            12 => self.configure_request(r)?,
            13 => {
                let id = r.u32();
                let kids = self.win(id)?.children.clone();
                let (k, order) = if data == 0 {
                    (kids.first(), Order::Top)
                } else {
                    (kids.last(), Order::Bottom)
                };
                if let Some(&k) = k {
                    let w = self.win(k)?;
                    let (rect, border) = (Rect::new(w.x, w.y, w.w, w.h), w.border);
                    self.configure(k, rect, border, Some(order));
                }
            }
            14 => {
                let id = r.u32();
                let (w, h, depth) = self.size_of(id)?;
                let (x, y, border) = self.win(id).map_or((0, 0, 0), |w| (w.x, w.y, w.border));
                o.u32(ROOT).i16(x).i16(y).i16(w).i16(h).i16(border);
                self.reply(c, depth, o);
            }
            15 => {
                let w = self.win(r.u32())?;
                let kids: Vec<Xid> = w.children.iter().copied().filter(|k| *k != OWN).collect();
                o.u32(ROOT).u32(w.parent).u16(kids.len() as u16).zero(14);
                for k in kids {
                    o.u32(k);
                }
                self.reply(c, 0, o);
            }
            16 => {
                let n = r.u16() as usize;
                r.skip(2);
                let name = r.text(n);
                let id = if data != 0 {
                    self.atoms.find(&name).unwrap_or(0)
                } else {
                    self.atoms.id(&name)
                };
                o.u32(id);
                self.reply(c, 0, o);
            }
            17 => {
                let a = r.u32();
                let name = self.atoms.name(a).ok_or((err::ATOM, a))?;
                o.u16(name.len() as u16).zero(22).bytes(name.as_bytes());
                self.reply(c, 0, o);
            }
            18 => self.change_property(data, r)?,
            19 => {
                let (id, atom) = (r.u32(), r.u32());
                let w = self.win_mut(id)?;
                let n = w.props.len();
                w.props.retain(|p| p.atom != atom);
                if w.props.len() != n {
                    self.tell_prop(id, atom, true);
                }
            }
            20 => self.get_property(c, data != 0, r)?,
            21 => {
                let w = self.win(r.u32())?;
                o.u16(w.props.len() as u16).zero(22);
                for p in &w.props {
                    o.u32(p.atom);
                }
                self.reply(c, 0, o);
            }
            22 => {
                let (win, atom, time) = (r.u32(), r.u32(), r.u32());
                self.atom_ok(atom)?;
                if win != 0 {
                    self.win(win)?;
                }
                let since = self.selections.get(&atom).map_or(0, |s| s.2);
                let time = if time == 0 { self.now() } else { time };
                if time >= since {
                    self.set_selection(atom, win, c, time);
                }
            }
            23 => {
                let atom = self.atom_ok(r.u32())?;
                o.u32(self.selections.get(&atom).map_or(0, |s| s.0));
                self.reply(c, 0, o);
            }
            24 => {
                let (win, sel, target, prop, time) = (r.u32(), r.u32(), r.u32(), r.u32(), r.u32());
                self.win(win)?;
                self.convert(c, win, sel, target, prop, time);
            }
            25 => self.send_event(c, data != 0, r)?,
            26..=36 | 38..=44 => self.input_request(c, op, data, r)?,
            37 => {} // the server cannot be stopped for one program's sake
            45 => {
                let id = r.u32();
                let n = r.u16() as usize;
                r.skip(2);
                let name = r.text(n);
                let f = self.font(&name).ok_or((2 + 13, 0))?; // BadName
                self.add(c, id, Thing::Font(f))?;
            }
            46 => {
                let id = r.u32();
                self.free(id);
            }
            47 => {
                let id = r.u32();
                let f = self.font_of(id)?;
                font_info(&f, &mut o, true, &mut self.atoms);
                self.reply(c, 0, o);
            }
            48 => {
                let id = r.u32();
                let f = self.font_of(id)?;
                let mut text = codes(r.rest(), true);
                if data != 0 {
                    text.pop();
                }
                let w = f.width(&text);
                o.i16(f.ascent).i16(f.descent).i16(f.ascent).i16(f.descent);
                o.u32(w as u32).u32(0).u32(w as u32);
                self.reply(c, 0, o);
            }
            49 | 50 => {
                let (max, n) = (r.u16(), r.u16() as usize);
                let pattern = r.text(n);
                let names = matching(&pattern, max as usize);
                if op == 49 {
                    o.u16(names.len() as u16).zero(22);
                    for n in names {
                        o.u8(n.len() as u8).bytes(n.as_bytes());
                    }
                    self.reply(c, 0, o);
                } else {
                    let left = names.len();
                    for (i, n) in names.into_iter().enumerate() {
                        let Some(f) = self.font(&n) else { continue };
                        let mut o = Out::default();
                        font_info(&f, &mut o, false, &mut self.atoms);
                        o.bytes(n.as_bytes());
                        o.0[48..52].copy_from_slice(&((left - i) as u32).to_le_bytes());
                        self.reply(c, n.len() as u8, o);
                    }
                    o.zero(52);
                    self.reply(c, 0, o);
                }
            }
            51 => {}
            52 => {
                self.reply(c, 0, o);
            }
            53 => {
                let (id, _d, w, h) = (r.u32(), r.u32(), r.u16() as i32, r.u16() as i32);
                if w == 0 || h == 0 {
                    return Err((err::VALUE, 0));
                }
                if !matches!(data, 1 | 4 | 8 | 16 | 24 | 32) {
                    return Err((err::VALUE, data as u32));
                }
                self.add(c, id, Thing::Pixmap(Image::shared(w, h, data)))?;
            }
            54 | 60 | 79 | 95 => {
                let id = r.u32();
                if id != COLORMAP {
                    self.things.get(&id).ok_or((err::VALUE, id))?;
                    self.free(id);
                }
            }
            55 => {
                let (id, d) = (r.u32(), r.u32());
                self.size_of(d)?;
                let mut g = Gc::new();
                self.change_gc(&mut g, r)?;
                self.add(c, id, Thing::Gc(Box::new(g)))?;
            }
            56 => {
                let id = r.u32();
                let mut g = self.gc(id)?.clone();
                self.change_gc(&mut g, r)?;
                self.things.insert(id, Thing::Gc(Box::new(g)));
            }
            57 => {
                let (from, to, m) = (r.u32(), r.u32(), r.u32());
                let f = self.gc(from)?.clone();
                let mut t = self.gc(to)?.clone();
                copy_gc(&f, &mut t, m);
                self.things.insert(to, Thing::Gc(Box::new(t)));
            }
            58 => {
                let (id, off, n) = (r.u32(), r.u16(), r.u16() as usize);
                let mut g = self.gc(id)?.clone();
                g.dash_offset = off as i32;
                g.dashes = r.bytes(n).to_vec();
                if n == 0 || g.dashes.contains(&0) {
                    return Err((err::VALUE, 0));
                }
                self.things.insert(id, Thing::Gc(Box::new(g)));
            }
            59 => {
                let (id, x, y) = (r.u32(), r.i16(), r.i16());
                let mut g = self.gc(id)?.clone();
                g.clip_origin = (x, y);
                g.clip = Some(Region::of(&r.rects()));
                self.things.insert(id, Thing::Gc(Box::new(g)));
            }
            61 => {
                let id = r.u32();
                let (x, y, w, h) = (r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
                let win = self.win(id)?;
                let w = if w == 0 { win.w - x } else { w };
                let h = if h == 0 { win.h - y } else { h };
                let (ox, oy) = self.place_on_top(id);
                let part = Rect::new(x + ox, y + oy, w, h);
                let region = self.clip(id, false).within(&part);
                self.paint_back(id, &region);
                if data != 0 {
                    self.expose(id, &region.moved(-ox, -oy));
                }
            }
            62 | 63 => self.copy_area(c, op == 63, r)?,
            64..=71 => self.shapes(op, data, r)?,
            72 => {
                let (d, g) = (r.u32(), r.u32());
                let (w, h) = (r.u16() as i32, r.u16() as i32);
                let (x, y) = (r.i16(), r.i16());
                let (pad, depth) = (r.u8() as i32, r.u8());
                r.skip(2);
                let (t, gc) = self.pen(d, g)?;
                put_image(&t, &gc, data, depth, pad, Rect::new(x, y, w, h), r.rest());
                self.drew(d);
            }
            73 => {
                let d = r.u32();
                let rect = Rect::new(r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
                let planes = r.u32();
                let (depth, visual) = (self.size_of(d)?.2, self.win(d).map_or(0, |w| w.visual));
                let mut px = Vec::new();
                self.settle(d);
                self.get_image(d, rect, data, planes, &mut px)?;
                o.u32(visual).zero(20).bytes(&px);
                self.reply(c, depth, o);
            }
            74 | 75 => self.poly_text(op == 75, r)?,
            76 | 77 => {
                let (d, g, x, y) = (r.u32(), r.u32(), r.i16(), r.i16());
                let wide = op == 77;
                let n = data as usize * if wide { 2 } else { 1 };
                let text = codes(r.bytes(n), wide);
                let (t, gc) = self.pen(d, g)?;
                let f = self.font_of(gc.font)?;
                let solid = Gc {
                    function: 3,
                    fill_style: 0,
                    ..gc
                };
                let back = Rect::new(x, y - f.ascent, f.width(&text), f.ascent + f.descent);
                t.fill(&solid, &Fill::Solid(solid.bg), &[back]);
                draw_text(&t, &solid, &f, x, y, &text);
                self.drew(d);
            }
            78 => {
                let id = r.u32();
                self.add(c, id, Thing::Colormap)?;
            }
            80 => {
                let id = r.u32();
                self.add(c, id, Thing::Colormap)?;
            }
            81 | 82 => {}
            83 => {
                o.u16(1).zero(22).u32(COLORMAP);
                self.reply(c, 0, o);
            }
            84 => {
                let _map = r.u32();
                let rgb = [r.u16(), r.u16(), r.u16()].map(|v| v >> 8);
                for v in rgb {
                    o.u16(v * 257);
                }
                o.u16(0);
                o.u32((rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32);
                self.reply(c, 0, o);
            }
            85 | 92 => {
                let _map = r.u32();
                let n = r.u16() as usize;
                r.skip(2);
                let v = named(&r.text(n)).ok_or((15, 0))?;
                if op == 85 {
                    o.u32(v);
                }
                for _ in 0..2 {
                    for sh in [16, 8, 0] {
                        o.u16((v >> sh & 0xff) as u16 * 257);
                    }
                }
                self.reply(c, 0, o);
            }
            86 | 87 => return Err((err::ALLOC, 0)),
            88 => {}
            89 | 90 => return Err((err::ACCESS, 0)),
            91 => {
                let _map = r.u32();
                o.u16((r.left() / 4) as u16).zero(22);
                while r.left() >= 4 {
                    let v = r.u32();
                    for sh in [16, 8, 0] {
                        o.u16((v >> sh & 0xff) as u16 * 257);
                    }
                    o.u16(0);
                }
                self.reply(c, 0, o);
            }
            93 => {
                let (id, src, mask) = (r.u32(), r.u32(), r.u32());
                let fg = [r.u16(), r.u16(), r.u16()];
                let bg = [r.u16(), r.u16(), r.u16()];
                let hot = (r.u16() as i32, r.u16() as i32);
                let s = self.pixmap(src)?;
                let m = if mask != 0 {
                    Some(self.pixmap(mask)?)
                } else {
                    None
                };
                let (s, m) = (s.borrow(), m.as_ref().map(|m| m.borrow()));
                let mut img = Image::new(s.w, s.h, 32);
                for y in 0..s.h {
                    for x in 0..s.w {
                        if m.as_ref().is_none_or(|m| m.get(x, y) & 1 != 0) {
                            let v = if s.get(x, y) & 1 != 0 { fg } else { bg };
                            img.px[(y * s.w + x) as usize] = solid(v);
                        }
                    }
                }
                let cursor = way::Cursor::Image(img, hot);
                self.add(c, id, Thing::Cursor(Rc::new(cursor)))?;
            }
            94 => {
                let (id, font, _mask, glyph) = (r.u32(), r.u32(), r.u32(), r.u16());
                let (mask_glyph, fg) = (r.u16(), [r.u16(), r.u16(), r.u16()]);
                let bg = [r.u16(), r.u16(), r.u16()];
                let f = self.font_of(font)?;
                let cursor = if f.cursors {
                    way::Cursor::Named(glyph)
                } else {
                    let _ = mask_glyph;
                    glyph_cursor(&f, glyph, solid(fg), solid(bg))
                };
                self.add(c, id, Thing::Cursor(Rc::new(cursor)))?;
            }
            96 => {}
            97 => {
                let (_d, w, h) = (r.u32(), r.u16(), r.u16());
                o.u16(w).u16(h);
                self.reply(c, 0, o);
            }
            98 => {
                let n = r.u16() as usize;
                r.skip(2);
                let name = r.text(n);
                let i = ext::offered(self).iter().position(|e| e.0 == name);
                if let Some(i) = i {
                    let (_, event, error) = ext::NAMES[i];
                    o.u8(1).u8(128 + i as u8).u8(event).u8(error);
                }
                self.reply(c, 0, o);
            }
            99 => {
                for (n, ..) in ext::offered(self) {
                    if o.0.is_empty() {
                        o.zero(24);
                    }
                    o.u8(n.len() as u8).bytes(n.as_bytes());
                }
                self.reply(c, ext::offered(self).len() as u8, o);
            }
            100 | 102 | 105 | 107 | 109 | 111 | 112 | 113 | 115 | 104 => {}
            101 => {
                let (first, n) = (r.u8(), r.u8());
                let (each, syms) = self.key_table(first, n);
                o.zero(24);
                for s in syms {
                    o.u32(s);
                }
                self.reply(c, each, o);
            }
            103 => {
                o.u32(0).u8(0).u8(50).u16(400).u16(100).u16(0);
                o.bytes(&[0xff; 32]);
                self.reply(c, 1, o);
            }
            106 => {
                o.u16(2).u16(1).u16(4);
                self.reply(c, 0, o);
            }
            108 => {
                o.u16(0).u16(0).u8(0).u8(1);
                self.reply(c, 0, o);
            }
            110 => {
                self.reply(c, 0, o);
            }
            114 => {
                self.reply(c, 0, o);
            }
            116 | 118 => {
                self.reply(c, 0, o);
            }
            117 => {
                o.zero(24).bytes(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
                self.reply(c, 9, o);
            }
            119 => {
                let (each, keys) = self.modifier_table();
                o.zero(24).bytes(&keys);
                self.reply(c, each, o);
            }
            127 => {}
            128.. => return self.extension(c, op, data, r),
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    fn create_window(&mut self, c: Cid, depth: u8, r: &mut In) -> Res {
        let (id, parent) = (r.u32(), r.u32());
        let rect = Rect::new(r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
        let (border, class, visual) = (r.u16() as i32, r.u16(), r.u32());
        let p = self.win(parent)?;
        if rect.w == 0 || rect.h == 0 {
            return Err((err::VALUE, 0));
        }
        let input_only = class == 2 || (class == 0 && p.input_only);
        let depth = match (input_only, depth) {
            (true, _) => 0,
            (_, 0) => p.depth,
            (_, d) => d,
        };
        let visual = if visual == 0 { p.visual } else { visual };
        let fits = matches!((visual, depth), (VISUAL, 24) | (VISUAL_ARGB, 32));
        if !fits && !input_only {
            return Err((err::MATCH, visual));
        }
        let (colormap, own) = (p.colormap, p.depth == depth);
        let mut w = Window::new(parent, rect, depth, visual);
        w.border = if input_only { 0 } else { border };
        w.input_only = input_only;
        w.colormap = if own { colormap } else { COLORMAP };
        self.add(c, id, Thing::Window(Box::new(w)))?;
        self.win_mut(parent)?.children.push(id);
        if let Err(e) = self.set_attributes(c, id, r) {
            self.win_mut(parent)?.children.retain(|k| *k != id);
            self.things.remove(&id);
            return Err(e);
        }
        let no_redirect = self.win(id)?.no_redirect as u8;
        let mut o = Out::default();
        o.u8(16).zero(3).u32(parent).u32(id).rect(&rect);
        o.i16(border).u8(no_redirect).zero(9);
        self.tell(parent, mask::SUBSTRUCTURE, o.0);
        Ok(())
    }

    fn set_attributes(&mut self, c: Cid, id: Xid, r: &mut In) -> Res {
        let m = r.u32();
        for bit in 0..15 {
            if m & 1 << bit == 0 {
                continue;
            }
            let v = r.u32();
            let back = match (bit, v) {
                (0, 0) => Some(Back::None),
                (0, 1) => Some(Back::Parent),
                (0, p) => Some(Back::Pic(self.pixmap(p)?)),
                (1, p) => Some(Back::Pixel(p)),
                _ => None,
            };
            if bit == 11 && id == ROOT && v & mask::REDIRECT != 0 {
                // The window manager is here already.
                return Err((err::ACCESS, id));
            }
            let w = self.win_mut(id)?;
            match bit {
                0 | 1 => w.back = back.unwrap(),
                2 => w.border_px = 0,
                3 => w.border_px = v,
                4 => w.bit_gravity = v as u8,
                5 => w.win_gravity = v as u8,
                6 => w.backing = v as u8,
                9 => w.no_redirect = v != 0,
                10 => w.save_under = v != 0,
                11 => {
                    w.masks.retain(|k| k.0 != c);
                    if v != 0 {
                        w.masks.push((c, v));
                    }
                }
                12 => w.stop = v,
                13 => w.colormap = if v == 0 { COLORMAP } else { v },
                14 => {
                    w.cursor = v;
                    self.look_under();
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn reparent(&mut self, r: &mut In) -> Res {
        let (id, parent, x, y) = (r.u32(), r.u32(), r.i16(), r.i16());
        self.win(parent)?;
        let w = self.win(id)?;
        let (was, old) = (w.mapped, w.parent);
        let mut p = parent;
        while p != 0 {
            if p == id {
                return Err((err::MATCH, id));
            }
            p = self.win(p)?.parent;
        }
        if was {
            self.unmap(id, false);
        }
        if old == ROOT {
            self.forget_top(id);
        }
        self.win_mut(old)?.children.retain(|k| *k != id);
        self.win_mut(parent)?.children.push(id);
        let w = self.win_mut(id)?;
        (w.parent, w.x, w.y) = (parent, x, y);
        let no_redirect = w.no_redirect as u8;
        let make = |to: Xid| {
            let mut o = Out::default();
            o.u8(21).zero(3).u32(to).u32(id).u32(parent);
            o.i16(x).i16(y).u8(no_redirect).zero(11);
            o.0
        };
        self.tell_structure(id, make);
        self.tell(old, mask::SUBSTRUCTURE, make(old));
        if was {
            self.map(id);
        }
        Ok(())
    }

    fn configure_request(&mut self, r: &mut In) -> Res {
        let id = r.u32();
        let m = r.u16();
        r.skip(2);
        let w = self.win(id)?;
        if w.parent == 0 {
            return Ok(());
        }
        let mut rect = Rect::new(w.x, w.y, w.w, w.h);
        let mut border = w.border;
        let (mut sibling, mut mode) = (None, None);
        for bit in 0..7 {
            if m & 1 << bit == 0 {
                continue;
            }
            let v = r.u32();
            match bit {
                0 => rect.x = v as i16 as i32,
                1 => rect.y = v as i16 as i32,
                2 => rect.w = (v as u16 as i32).max(1),
                3 => rect.h = (v as u16 as i32).max(1),
                4 => border = v as u16 as i32,
                5 => sibling = Some(v),
                _ => mode = Some(v),
            }
        }
        let order = match (mode, sibling) {
            (Some(0 | 2 | 4), None) => Some(Order::Top),
            (Some(_), None) => Some(Order::Bottom),
            (Some(0 | 2 | 4), Some(s)) => Some(Order::Above(s)),
            (Some(_), Some(s)) => Some(Order::Below(s)),
            _ => None,
        };
        if w.parent == ROOT {
            rect = self.ask_top(id, rect);
        }
        self.configure(id, rect, border, order);
        Ok(())
    }

    fn change_property(&mut self, mode: u8, r: &mut In) -> Res {
        let (id, atom, kind) = (r.u32(), r.u32(), r.u32());
        let format = r.u8();
        r.skip(3);
        let n = r.u32() as usize;
        self.atom_ok(atom)?;
        self.atom_ok(kind)?;
        if !matches!(format, 8 | 16 | 32) {
            return Err((err::VALUE, format as u32));
        }
        let data = r.bytes(n.saturating_mul(format as usize / 8)).to_vec();
        let w = self.win_mut(id)?;
        let old = w.props.iter_mut().find(|p| p.atom == atom);
        match old {
            Some(p) if mode != 0 => {
                if p.kind != kind || p.format != format {
                    return Err((err::MATCH, atom));
                }
                if mode == 1 {
                    p.data.splice(..0, data);
                } else {
                    p.data.extend(data);
                }
            }
            Some(p) => (p.kind, p.format, p.data) = (kind, format, data),
            None => w.props.push(Prop {
                atom,
                kind,
                format,
                data,
            }),
        }
        self.tell_prop(id, atom, false);
        Ok(())
    }

    fn get_property(&mut self, c: Cid, delete: bool, r: &mut In) -> Res {
        let (id, atom, kind) = (r.u32(), r.u32(), r.u32());
        let (off, len) = (r.u32() as usize, r.u32() as usize);
        let mut o = Out::default();
        let w = self.win_mut(id)?;
        let Some(i) = w.props.iter().position(|p| p.atom == atom) else {
            self.reply(c, 0, o);
            return Ok(());
        };
        let p = &w.props[i];
        if kind != 0 && kind != p.kind {
            o.u32(p.kind).u32(p.data.len() as u32).u32(0);
            let f = p.format;
            self.reply(c, f, o);
            return Ok(());
        }
        let from = off.saturating_mul(4);
        if from > p.data.len() {
            return Err((err::VALUE, off as u32));
        }
        let to = p.data.len().min(from.saturating_add(len.saturating_mul(4)));
        let after = p.data.len() - to;
        let part = &p.data[from..to];
        let format = p.format;
        o.u32(p.kind).u32(after as u32);
        o.u32((part.len() / (format as usize / 8)) as u32);
        o.zero(12).bytes(part);
        let gone = delete && after == 0;
        if gone {
            w.props.remove(i);
        }
        self.reply(c, format, o);
        if gone {
            self.tell_prop(id, atom, true);
        }
        Ok(())
    }

    fn send_event(&mut self, _c: Cid, propagate: bool, r: &mut In) -> Res {
        let (to, m) = (r.u32(), r.u32());
        let mut ev = r.bytes(32).to_vec();
        ev.resize(32, 0);
        let kind = ev[0] & 0x7f;
        ev[0] |= 0x80;
        let mut id = match to {
            0 => self.input.under,
            1 => self.input.focus,
            w => w,
        };
        if id <= 1 {
            return Ok(());
        }
        self.win(id)?;
        // Requests to the window manager.
        if kind == 33 && id == ROOT {
            self.manager_message(&ev);
            return Ok(());
        }
        if m == 0 {
            // To who made the window.
            if id == OWN || id == ROOT {
                self.own_event(&ev);
            }
            self.send(owner(id), ev);
            return Ok(());
        }
        loop {
            let w = self.win(id)?;
            if w.masks.iter().any(|k| k.1 & m != 0) || !propagate || w.parent == 0 {
                break;
            }
            id = w.parent;
        }
        self.tell(id, m, ev);
        Ok(())
    }

    // ---- fonts

    fn font(&mut self, name: &str) -> Option<Rc<CoreFont>> {
        if let Some(f) = self.fonts.get(name) {
            return Some(f.clone());
        }
        let f = Rc::new(CoreFont::open(name)?);
        self.fonts.insert(name.into(), f.clone());
        Some(f)
    }

    /// A font by its id, or a context's (0: the usual one).
    fn font_of(&mut self, id: Xid) -> Res<Rc<CoreFont>> {
        match self.things.get(&id) {
            Some(Thing::Font(f)) => Ok(f.clone()),
            Some(Thing::Gc(g)) => {
                let id = g.font;
                self.font_of(id)
            }
            None if id == 0 => self.font("fixed").ok_or((err::FONT, 0)),
            _ => Err((err::FONT, id)),
        }
    }

    fn poly_text(&mut self, wide: bool, r: &mut In) -> Res {
        let (d, g, mut x, y) = (r.u32(), r.u32(), r.i16(), r.i16());
        let (t, gc) = self.pen(d, g)?;
        let mut f = self.font_of(gc.font)?;
        while r.left() >= 2 {
            let n = r.u8();
            if n == 255 {
                // A font, its id with the high byte first.
                let id = u32::from_be_bytes([r.u8(), r.u8(), r.u8(), r.u8()]);
                f = self.font_of(id)?;
                let mut g2 = self.gc(g)?.clone();
                g2.font = id;
                self.things.insert(g, Thing::Gc(Box::new(g2)));
                continue;
            }
            x += r.u8() as i8 as i32;
            let text = codes(r.bytes(n as usize * if wide { 2 } else { 1 }), wide);
            draw_text(&t, &gc, &f, x, y, &text);
            x += f.width(&text);
        }
        self.drew(d);
        Ok(())
    }

    // ---- drawing

    fn change_gc(&mut self, g: &mut Gc, r: &mut In) -> Res {
        let m = r.u32();
        for bit in 0..23 {
            if m & 1 << bit == 0 {
                continue;
            }
            let v = r.u32();
            match bit {
                0 => g.function = v as u8 & 15,
                1 => g.plane_mask = v,
                2 => g.fg = v,
                3 => g.bg = v,
                4 => g.line_width = v as u16 as i32,
                5 => g.line_style = v as u8,
                6 => g.cap = v as u8,
                7 => g.join = v as u8,
                8 => g.fill_style = v as u8,
                9 => g.even_odd = v == 0,
                10 => g.tile = Some(self.pixmap(v)?),
                11 => g.stipple = Some(self.pixmap(v)?),
                12 => g.ts.0 = v as i16 as i32,
                13 => g.ts.1 = v as i16 as i32,
                14 => g.font = v,
                15 => g.inferiors = v == 1,
                16 => g.exposures = v != 0,
                17 => g.clip_origin.0 = v as i16 as i32,
                18 => g.clip_origin.1 = v as i16 as i32,
                19 if v == 0 => g.clip = None,
                19 => g.clip = Some(ones(&self.pixmap(v)?.borrow())),
                20 => g.dash_offset = v as u16 as i32,
                21 => g.dashes = vec![v.max(1) as u8; 2],
                _ => g.arc_pie = v == 1,
            }
        }
        Ok(())
    }

    fn copy_area(&mut self, c: Cid, plane: bool, r: &mut In) -> Res {
        let (src, dst, g) = (r.u32(), r.u32(), r.u32());
        let (sx, sy, dx, dy) = (r.i16(), r.i16(), r.i16(), r.i16());
        let (w, h) = (r.u16() as i32, r.u16() as i32);
        let bit = if plane { r.u32() } else { 0 };
        self.settle(src);
        self.settle(dst);
        let (t, gc) = self.pen(dst, g)?;
        let from = self.target(src, true)?;
        let whole = {
            let (sw, sh, _) = self.size_of(src)?;
            Rect::new(0, 0, sw, sh)
        };
        // What there is to copy, in the destination's coordinates.
        let d = (dx - sx, dy - sy);
        let there = from
            .clip
            .as_ref()
            .clone()
            .moved(d.0 - from.x, d.1 - from.y)
            .within(&Rect::new(dx, dy, w, h));
        {
            // (From a copy: the two may be one picture.)
            let img = from.img.borrow();
            let b = there.bounds();
            let mut px = Vec::with_capacity((b.w * b.h) as usize);
            for y in b.y..b.y + b.h {
                for x in b.x..b.x + b.w {
                    px.push(img.get(x - d.0 + from.x, y - d.1 + from.y));
                }
            }
            drop(img);
            for r in &there.0 {
                let (ox, oy) = (r.x - b.x, r.y - b.y);
                t.put(&gc, *r, |x, y| {
                    let v = px[((y + oy) * b.w + x + ox) as usize];
                    match plane {
                        true if v & bit != 0 => gc.fg,
                        true => gc.bg,
                        _ => v,
                    }
                });
            }
        }
        // What was not there is background, and told of.
        let mut missing = Region::rect(Rect::new(dx, dy, w, h));
        missing.subtract(&there);
        let missing = missing.moved(t.x, t.y).intersect(&t.clip);
        if !missing.is_empty() && self.win(dst).is_ok() {
            self.paint_back(dst, &missing);
        }
        self.drew(dst);
        self.store(dst);
        let _ = whole;
        if gc.exposures {
            let op = if plane { 63 } else { 62 };
            let rects = missing.moved(-t.x, -t.y).sorted();
            if rects.is_empty() {
                let mut o = Out::default();
                o.u8(14).zero(3).u32(dst).u16(0).u8(op).zero(21);
                self.send(c, o.0);
            }
            for (i, r) in rects.iter().enumerate() {
                let mut o = Out::default();
                o.u8(13).zero(3).u32(dst).rect(r).u16(0);
                o.u16((rects.len() - 1 - i) as u16).u8(op).zero(11);
                self.send(c, o.0);
            }
        }
        Ok(())
    }

    fn shapes(&mut self, op: u8, data: u8, r: &mut In) -> Res {
        let (d, g) = (r.u32(), r.u32());
        let (t, gc) = self.pen(d, g)?;
        let fill = gc.fill();
        match op {
            // PolyPoint, PolyLine: from the origin, or the last point.
            64 | 65 => {
                let mut points = Vec::with_capacity(r.left() / 4);
                let mut last = (0, 0);
                while r.left() >= 4 {
                    let mut p = (r.i16(), r.i16());
                    if data == 1 && !points.is_empty() {
                        p = (last.0 + p.0, last.1 + p.1);
                    }
                    last = p;
                    points.push(p);
                }
                if op == 64 {
                    let dots: Vec<Rect> =
                        points.iter().map(|p| Rect::new(p.0, p.1, 1, 1)).collect();
                    t.fill(&gc, &fill, &dots);
                } else {
                    stroke(&t, &gc, &points);
                }
            }
            66 => {
                while r.left() >= 8 {
                    stroke(&t, &gc, &[(r.i16(), r.i16()), (r.i16(), r.i16())]);
                }
            }
            67 => {
                for a in r.rects() {
                    let (x, y, x2, y2) = (a.x, a.y, a.x + a.w, a.y + a.h);
                    stroke(&t, &gc, &[(x, y), (x2, y), (x2, y2), (x, y2), (x, y)]);
                }
            }
            68 | 71 => {
                while r.left() >= 12 {
                    let (x, y, w, h) = (r.i16(), r.i16(), r.u16() as i32, r.u16() as i32);
                    let (a1, a2) = (r.i16(), r.i16());
                    let mut p = draw::arc_points(x, y, w, h, a1, a2);
                    if op == 68 {
                        let p: Vec<(i32, i32)> = p
                            .iter()
                            .map(|p| (p.0.round() as i32, p.1.round() as i32))
                            .collect();
                        stroke(&t, &gc, &p);
                    } else {
                        if gc.arc_pie && a2.abs() < 360 * 64 {
                            p.push((x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0));
                        }
                        t.fill(&gc, &fill, &draw::polygon(&p, false));
                    }
                }
            }
            69 => {
                let (_shape, relative) = (r.u8(), r.u8());
                r.skip(2);
                let mut p: Vec<(f64, f64)> = Vec::new();
                while r.left() >= 4 {
                    let mut q = (r.i16() as f64, r.i16() as f64);
                    if relative == 1
                        && let Some(l) = p.last()
                    {
                        q = (q.0 + l.0, q.1 + l.1);
                    }
                    p.push(q);
                }
                t.fill(&gc, &fill, &draw::polygon(&p, gc.even_odd));
            }
            _ => t.fill(&gc, &fill, &r.rects()),
        }
        self.drew(d);
        Ok(())
    }

    /// The pixels of part of a drawable, as the protocol has them.
    pub fn get_image(&self, d: Xid, r: Rect, format: u8, planes: u32, out: &mut Vec<u8>) -> Res {
        let (w, h, depth) = self.size_of(d)?;
        if self
            .things
            .get(&d)
            .is_some_and(|t| matches!(t, Thing::Pixmap(_)))
            && Rect::new(0, 0, w, h).intersect(&r) != Some(r)
        {
            return Err((err::MATCH, d));
        }
        // The screen: the windows, one on another.
        let shot;
        let (img, ox, oy) = if d == ROOT {
            shot = self.screenshot();
            (shot.borrow(), 0, 0)
        } else {
            let t = self.target(d, true)?;
            shot = t.img.clone();
            (shot.borrow(), t.x, t.y)
        };
        let mut rows = |depth: u8, get: &dyn Fn(u32) -> u32| {
            let line = stride(r.w, depth);
            for y in 0..r.h {
                let start = out.len();
                out.resize(start + line, 0);
                for x in 0..r.w {
                    let v = get(img.get(r.x + ox + x, r.y + oy + y));
                    let x = x as usize;
                    match depth {
                        1 => out[start + x / 8] |= ((v & 1) as u8) << (x % 8),
                        2..=8 => out[start + x] = v as u8,
                        9..=16 => out[start + x * 2..start + x * 2 + 2]
                            .copy_from_slice(&(v as u16).to_le_bytes()),
                        _ => {
                            out[start + x * 4..start + x * 4 + 4].copy_from_slice(&v.to_le_bytes())
                        }
                    }
                }
            }
        };
        if format == 2 {
            rows(depth, &|v| v & planes);
        } else {
            for bit in (0..depth).rev().filter(|b| planes & 1 << b != 0) {
                rows(1, &|v| v >> bit);
            }
        }
        Ok(())
    }

    /// What the windows look like together.
    fn screenshot(&self) -> Pic {
        let all = Image::shared(self.w, self.h, 24);
        let gc = Gc::new();
        for &id in self.win(ROOT).iter().flat_map(|w| &w.children) {
            let Ok(w) = self.win(id) else { continue };
            let Some(img) = &w.img else { continue };
            let img = img.borrow();
            let t = Target {
                img: all.clone(),
                x: w.x,
                y: w.y,
                clip: Rc::new(Region::rect(Rect::new(0, 0, self.w, self.h))),
            };
            t.put(&gc, img.rect(), |x, y| img.get(x, y));
        }
        all
    }
}

fn solid(v: [u16; 3]) -> u32 {
    let [r, g, b] = v.map(|v| (v >> 8) as u32);
    0xff00_0000 | r << 16 | g << 8 | b
}

/// The region where a picture of one bit has ones.
pub fn ones(p: &Image) -> Region {
    let mut out: Vec<Rect> = Vec::new();
    // Rows that are alike become one rectangle.
    let mut open: Vec<Rect> = Vec::new();
    for y in 0..p.h {
        let mut runs = Vec::new();
        let mut x = 0;
        while x < p.w {
            if p.get(x, y) & 1 != 0 {
                let from = x;
                while x < p.w && p.get(x, y) & 1 != 0 {
                    x += 1;
                }
                runs.push(Rect::new(from, y, x - from, 1));
            }
            x += 1;
        }
        let like = runs.len() == open.len()
            && runs
                .iter()
                .zip(&open)
                .all(|(a, b)| a.x == b.x && a.w == b.w);
        if like {
            open.iter_mut().for_each(|r| r.h += 1);
        } else {
            out.append(&mut open);
            open = runs;
        }
    }
    out.append(&mut open);
    Region(out)
}

fn stroke(t: &Target, gc: &Gc, points: &[(i32, i32)]) {
    if gc.line_style == 2 {
        // The gaps are drawn too, in the background's colour.
        let back = Gc {
            fg: gc.bg,
            ..gc.clone()
        };
        t.fill(&back, &back.fill(), &draw::dashed(gc, points, false));
    }
    t.fill(gc, &gc.fill(), &draw::lines(gc, points));
}

fn draw_text(t: &Target, gc: &Gc, f: &CoreFont, x: i32, y: i32, text: &[u16]) {
    let mut x = x;
    let mut dots: Vec<Rect> = Vec::new();
    for c in text {
        let g = f.glyph(*c);
        for gy in 0..g.h {
            for gx in 0..g.w {
                if g.alpha[gy * g.w + gx] != 0 {
                    let (px, py) = (x + g.left + gx as i32, y - g.top + gy as i32);
                    match dots.last_mut() {
                        Some(r) if r.y == py && r.x + r.w == px => r.w += 1,
                        _ => dots.push(Rect::new(px, py, 1, 1)),
                    }
                }
            }
        }
        x += g.advance as i32;
    }
    t.fill(gc, &gc.fill(), &dots);
}

fn glyph_cursor(f: &CoreFont, c: u16, fg: u32, bg: u32) -> way::Cursor {
    let g = f.glyph(c);
    if g.w == 0 {
        return way::Cursor::Image(Image::new(1, 1, 32), (0, 0));
    }
    let (w, h) = (g.w as i32 + 2, g.h as i32 + 2);
    let mut img = Image::new(w, h, 32);
    let on = |x: i32, y: i32| {
        let inside = x >= 0 && y >= 0 && x < g.w as i32 && y < g.h as i32;
        inside && g.alpha[(y * g.w as i32 + x) as usize] != 0
    };
    for y in 0..h {
        for x in 0..w {
            let near = (-1..=1).any(|a| (-1..=1).any(|b| on(x - 1 + a, y - 1 + b)));
            img.px[(y * w + x) as usize] = match (on(x - 1, y - 1), near) {
                (true, _) => fg,
                (_, true) => bg,
                _ => 0,
            };
        }
    }
    way::Cursor::Image(img, (1 - g.left.min(1), g.top + 1))
}

/// The names of our fonts that fit a pattern with `*` and `?`.
fn matching(pattern: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let pattern = pattern.to_lowercase();
    for n in ["fixed", "cursor", "variable"] {
        if fits(&pattern, n) {
            out.push(n.to_string());
        }
    }
    for (family, spacing) in [("fixed", "c"), ("courier", "m"), ("helvetica", "p")] {
        for weight in ["medium", "bold"] {
            for px in [10, 12, 13, 14, 16, 18, 20, 24] {
                let maker = if family == "fixed" { "misc" } else { "adobe" };
                let n = format!(
                    "-{maker}-{family}-{weight}-r-normal--{px}-{}-75-75-{spacing}-{}-iso10646-1",
                    px * 10,
                    px * 6
                );
                let latin = n.replace("iso10646-1", "iso8859-1");
                out.extend([n, latin].into_iter().filter(|n| fits(&pattern, n)));
            }
        }
    }
    // Any other size is there too.
    if out.is_empty() && pattern.split('-').count() == 15 && CoreFont::open(&pattern).is_some() {
        out.push(pattern);
    }
    out.truncate(max);
    out
}

fn fits(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < n.len() {
        if i < p.len() && (p[i] == b'?' || p[i] == n[j]) && p[i] != b'*' {
            (i, j) = (i + 1, j + 1);
        } else if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            (i, j) = (si + 1, sj + 1);
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|b| *b == b'*')
}

/// A font's description, with each character's or not.
fn font_info(f: &CoreFont, o: &mut Out, each: bool, atoms: &mut Atoms) {
    let last = 255;
    let chars: Vec<[i32; 5]> = (0..=last).map(|c| f.metrics(c)).collect();
    let bound = |pick: fn(i32, i32) -> i32| {
        chars
            .iter()
            .skip(32)
            .copied()
            .reduce(|a, b| std::array::from_fn(|i| pick(a[i], b[i])))
            .unwrap_or([0; 5])
    };
    let props = [("FONT", None), ("PIXEL_SIZE", Some(f.px as u32))];
    CoreFont::write(bound(i32::min), o);
    o.zero(4);
    CoreFont::write(bound(i32::max), o);
    o.zero(4);
    o.u16(0).u16(last).u16(32).u16(props.len() as u16);
    o.u8(0).u8(0).u8(0).u8(1);
    o.i16(f.ascent).i16(f.descent);
    // (Fixed fonts need no list; then the bounds count for all.)
    let list = each && f.cell.is_none();
    o.u32(if list { chars.len() as u32 } else { 0 });
    for (n, v) in props {
        let v = v.unwrap_or_else(|| atoms.id(&f.name));
        o.u32(atoms.id(n)).u32(v);
    }
    if list {
        for m in chars {
            CoreFont::write(m, o);
        }
    }
}

fn copy_gc(f: &Gc, t: &mut Gc, m: u32) {
    let on = |bit: u32| m & 1 << bit != 0;
    macro_rules! take {
        ($($bit:literal $field:ident),*) => {
            $(if on($bit) { t.$field = f.$field.clone(); })*
        };
    }
    take!(0 function, 1 plane_mask, 2 fg, 3 bg, 4 line_width, 5 line_style, 6 cap, 7 join,
          8 fill_style, 9 even_odd, 10 tile, 11 stipple, 14 font, 15 inferiors, 16 exposures,
          19 clip, 20 dash_offset, 21 dashes, 22 arc_pie);
    if on(12) {
        t.ts.0 = f.ts.0;
    }
    if on(13) {
        t.ts.1 = f.ts.1;
    }
    if on(17) {
        t.clip_origin.0 = f.clip_origin.0;
    }
    if on(18) {
        t.clip_origin.1 = f.clip_origin.1;
    }
}

/// Draws a picture as the protocol has it: format 0 bitmap, 1 planes, 2
/// pixels.
pub fn put_image(t: &Target, gc: &Gc, format: u8, depth: u8, pad: i32, r: Rect, b: &[u8]) {
    if format == 2 {
        let line = stride(r.w, depth);
        if depth >= 24 && gc.function == 3 && gc.plane_mask & 0xff_ffff == 0xff_ffff {
            return t.put_rows(r, b, line);
        }
        return t.put(gc, r, |x, y| pixel(b, line, depth, x, y));
    }
    let line = stride(r.w + pad, 1);
    if format == 0 {
        return t.put(gc, r, |x, y| {
            if pixel(b, line, 1, x + pad, y) != 0 {
                gc.fg
            } else {
                gc.bg
            }
        });
    }
    let plane = line * r.h as usize;
    t.put(gc, r, |x, y| {
        (0..depth as usize).fold(0, |v, i| {
            v << 1 | pixel(b.get(i * plane..).unwrap_or(&[]), line, 1, x + pad, y)
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_and_colours() {
        assert!(fits(
            "-*-fixed-*-13-*",
            "-misc-fixed-medium-r-normal--13-120-75"
        ));
        assert!(!fits(
            "-*-fixed-*-13-*-x",
            "-misc-fixed-medium-r-normal--13-120"
        ));
        assert_eq!(named("Light Grey"), Some(0xd3d3d3));
        assert_eq!(named("#1a2b3c"), Some(0x1a2b3c));
        assert_eq!(named("gray100"), Some(0xffffff));
        assert_eq!(name(1), "CreateWindow");
        assert_eq!(name(97), "QueryBestSize");
    }
}
