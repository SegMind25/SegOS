//! Reads pictures: PNG, JPEG (baseline and progressive), BMP and PPM,
//! into premultiplied 0xAARRGGBB pixels.

use segupdate::inflate::inflate;

pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

/// Pictures larger than this many pixels are refused.
const MOST: usize = 1 << 27;

fn be16(d: &[u8], o: usize) -> Option<usize> {
    let b = d.get(o..o + 2)?;
    Some((b[0] as usize) << 8 | b[1] as usize)
}
fn be32(d: &[u8], o: usize) -> Option<usize> {
    Some(be16(d, o)? << 16 | be16(d, o + 2)?)
}
fn le(d: &[u8], o: usize, n: usize) -> Option<usize> {
    let b = d.get(o..o + n)?;
    Some(b.iter().rev().fold(0, |v, &x| v << 8 | x as usize))
}

fn pixel(r: u8, g: u8, b: u8, a: u8) -> u32 {
    crate::gfx::rgba((r as u32) << 16 | (g as u32) << 8 | b as u32, a)
}

pub fn read(d: &[u8]) -> Option<Image> {
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(d)
    } else if d.starts_with(&[0xff, 0xd8]) {
        jpeg(d)
    } else if d.starts_with(b"BM") {
        bmp(d)
    } else if d.starts_with(b"P6") {
        ppm(d)
    } else if d.starts_with(b"/* XPM */") {
        xpm(std::str::from_utf8(d).ok()?)
    } else {
        None
    }
}

fn size(w: usize, h: usize) -> Option<usize> {
    w.checked_mul(h).filter(|n| (1..=MOST).contains(n))
}

/// Old X11 programs' icons: lines of C, with letters for the colours.
fn xpm(d: &str) -> Option<Image> {
    let mut lines = d.split('"').skip(1).step_by(2);
    let mut head = lines.next()?.split_whitespace().map(|n| n.parse::<usize>());
    let mut number = || head.next()?.ok();
    let (w, h, n, wide) = (number()?, number()?, number()?, number()?);
    let all = size(w, h).filter(|_| (1..=8).contains(&wide))?;
    let mut inks = std::collections::HashMap::new();
    for _ in 0..n {
        let (key, said) = lines.next()?.split_at_checked(wide)?;
        let mut words = said.split_whitespace();
        // (For screens with colours; "m" and "g" are for others.)
        words.by_ref().find(|w| *w == "c")?;
        inks.insert(key, ink(words.next()?));
    }
    // (The picture's size is only believed as far as there are lines.)
    let mut px = Vec::new();
    for _ in 0..h {
        let mut left = lines.next()?;
        for _ in 0..w {
            let (key, rest) = left.split_at_checked(wide)?;
            px.push(*inks.get(key)?);
            left = rest;
        }
    }
    (px.len() == all).then_some(Image {
        w: w as i32,
        h: h as i32,
        px,
    })
}

/// A colour of XPM: #RGB with 1 to 4 digits each, or one of the usual names.
fn ink(s: &str) -> u32 {
    let low = s.to_lowercase();
    if let Some(d) = low.strip_prefix('#')
        && matches!(d.len(), 3 | 6 | 9 | 12)
        && d.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let n = d.len() / 3;
        let part = |i: usize| {
            let p = &d[i * n..(i + 1) * n];
            let two = if n == 1 { p.repeat(2) } else { p[..2].into() };
            u8::from_str_radix(&two, 16).unwrap_or(0)
        };
        return pixel(part(0), part(1), part(2), 255);
    }
    0xff00_0000
        | match low.as_str() {
            "none" | "transparent" => return 0,
            "white" => 0xff_ffff,
            "red" => 0xff_0000,
            "green" => 0x00_ff00,
            "blue" => 0x00_00ff,
            "yellow" => 0xff_ff00,
            "cyan" => 0x00_ffff,
            "magenta" => 0xff_00ff,
            "navy" | "navyblue" => 0x00_0080,
            "orange" => 0xff_a500,
            "brown" => 0xa5_2a2a,
            "gray" | "grey" => 0xbe_bebe,
            "lightgray" | "lightgrey" => 0xd3_d3d3,
            "darkgray" | "darkgrey" => 0xa9_a9a9,
            // gray0 to gray100
            g => {
                let n = g.trim_start_matches("gray").trim_start_matches("grey");
                let n = if n == g {
                    0
                } else {
                    n.parse().unwrap_or(0).min(100)
                };
                (n * 255 / 100) * 0x01_0101
            }
        }
}

fn ppm(d: &[u8]) -> Option<Image> {
    let mut at = 2;
    let mut number = || {
        loop {
            match d.get(at)? {
                b'#' => at += d[at..].iter().position(|&b| b == b'\n')?,
                b if b.is_ascii_whitespace() => at += 1,
                _ => break,
            }
        }
        let n = d[at..].iter().take_while(|b| b.is_ascii_digit()).count();
        at += n;
        std::str::from_utf8(&d[at - n..at])
            .ok()?
            .parse::<usize>()
            .ok()
    };
    let (w, h, max) = (number()?, number()?, number()?);
    let data = d.get(at + 1..)?;
    let n = size(w, h)?;
    if max != 255 || data.len() < n * 3 {
        return None;
    }
    let px = data[..n * 3]
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| pixel(c[0], c[1], c[2], 255))
        .collect();
    Some(Image {
        w: w as i32,
        h: h as i32,
        px,
    })
}

fn bmp(d: &[u8]) -> Option<Image> {
    let start = le(d, 10, 4)?;
    let head = le(d, 14, 4)?;
    let w = le(d, 18, 4)?;
    let h = le(d, 22, 4)? as u32 as i32;
    let bits = le(d, 28, 2)?;
    let packed = le(d, 30, 4)?;
    let (down, h) = (h < 0, h.unsigned_abs() as usize);
    let n = size(w, h)?;
    if !(packed == 0 || packed == 3 && bits == 32) || !matches!(bits, 8 | 24 | 32) {
        return None;
    }
    let stride = (w * bits).div_ceil(32) * 4;
    let mut px = Vec::with_capacity(n);
    for y in 0..h {
        let row = if down { y } else { h - 1 - y };
        let at = start + row * stride;
        let line = d.get(at..at + w * bits / 8)?;
        for c in line.chunks_exact(bits / 8) {
            let c = if bits == 8 {
                d.get(14 + head + 4 * c[0] as usize..)?.get(..3)?
            } else {
                c
            };
            px.push(pixel(c[2], c[1], c[0], 255));
        }
    }
    Some(Image {
        w: w as i32,
        h: h as i32,
        px,
    })
}

fn png(d: &[u8]) -> Option<Image> {
    let (w, h) = (be32(d, 16)?, be32(d, 20)?);
    let n = size(w, h)?;
    let (depth, colour, laced) = (*d.get(24)? as usize, *d.get(25)?, *d.get(28)?);
    let parts = match colour {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    if !matches!(depth, 1 | 2 | 4 | 8 | 16) || laced > 1 {
        return None;
    }
    let (mut data, mut palette, mut clear) = (Vec::new(), &[][..], &[][..]);
    let mut at = 8;
    while let (Some(len), Some(name)) = (be32(d, at), d.get(at + 4..at + 8)) {
        // A file cut short still shows what it has.
        let body = d.get(at + 8..(at + 8 + len).min(d.len()))?;
        match name {
            b"IDAT" => data.extend_from_slice(body),
            b"PLTE" => palette = body,
            b"tRNS" => clear = body,
            b"IEND" => break,
            _ => {}
        }
        at += 12 + len;
    }
    // Interlaced pictures are seven smaller ones.
    let passes: &[(usize, usize, usize, usize)] = if laced == 1 {
        &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
    } else {
        &[(0, 0, 1, 1)]
    };
    let bits = parts * depth;
    let dims = |&(x0, y0, dx, dy): &(usize, usize, usize, usize)| {
        let pw = w.saturating_sub(x0).div_ceil(dx);
        let ph = h.saturating_sub(y0).div_ceil(dy);
        (pw, if pw == 0 { 0 } else { ph })
    };
    let total = passes
        .iter()
        .map(dims)
        .map(|(pw, ph)| ph * ((pw * bits).div_ceil(8) + 1))
        .sum();
    let mut raw = inflate(data.get(2..)?, total)?;
    let bpp = bits.div_ceil(8);
    let mut px = vec![0; n];
    let mut at = 0;
    for p in passes {
        let (pw, ph) = dims(p);
        let len = (pw * bits).div_ceil(8);
        for y in 0..ph {
            let (above, line) = raw.split_at_mut(at);
            let above = if y > 0 { &above[at - len..] } else { &[] };
            let filter = line[0];
            let line = &mut line[1..=len];
            for i in 0..len {
                let a = if i >= bpp { line[i - bpp] } else { 0 };
                let b = above.get(i).copied().unwrap_or(0);
                let c = if i >= bpp {
                    above.get(i - bpp).copied().unwrap_or(0)
                } else {
                    0
                };
                let guess = match filter {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((a as u16 + b as u16) / 2) as u8,
                    _ => {
                        let v = a as i32 + b as i32 - c as i32;
                        let far = |x: u8| (v - x as i32).abs();
                        if far(a) <= far(b) && far(a) <= far(c) {
                            a
                        } else if far(b) <= far(c) {
                            b
                        } else {
                            c
                        }
                    }
                };
                line[i] = line[i].wrapping_add(guess);
            }
            for x in 0..pw {
                // Sample `s` as it is stored, and as 8 bits.
                let get = |s: usize| -> usize {
                    let bit = (x * parts + s) * depth;
                    match depth {
                        16 => (line[bit / 8] as usize) << 8 | line[bit / 8 + 1] as usize,
                        8 => line[bit / 8] as usize,
                        _ => {
                            let v = line[bit / 8] as usize >> (8 - depth - bit % 8);
                            v & ((1 << depth) - 1)
                        }
                    }
                };
                let full = (1usize << depth) - 1;
                let eight = |s: usize| (get(s) * 255 / full) as u8;
                let is_clear = |s: usize| be16(clear, 2 * s) == Some(get(s));
                let v = match colour {
                    3 => {
                        let i = get(0);
                        let c = palette.get(3 * i..3 * i + 3).unwrap_or(&[0; 3]);
                        let a = clear.get(i).copied().unwrap_or(255);
                        pixel(c[0], c[1], c[2], a)
                    }
                    0 | 4 => {
                        let g = eight(0);
                        let a = match colour {
                            4 => eight(1),
                            _ if is_clear(0) => 0,
                            _ => 255,
                        };
                        pixel(g, g, g, a)
                    }
                    _ => {
                        let a = match colour {
                            6 => eight(3),
                            _ if (0..3).all(is_clear) => 0,
                            _ => 255,
                        };
                        pixel(eight(0), eight(1), eight(2), a)
                    }
                };
                px[(p.1 + y * p.3) * w + p.0 + x * p.2] = v;
            }
            at += len + 1;
        }
    }
    Some(Image {
        w: w as i32,
        h: h as i32,
        px,
    })
}

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// A Huffman table: how many codes of each length, and their values.
#[derive(Default, Clone)]
struct Table {
    counts: [u8; 16],
    values: Vec<u8>,
}

/// The bits of a scan, with 0xff 0x00 as a plain 0xff.
struct Scan<'a> {
    d: &'a [u8],
    at: usize,
    hold: u32,
    count: u32,
}

impl Scan<'_> {
    /// Past the end (or a marker) come zeros.
    fn bit(&mut self) -> usize {
        if self.count == 0 {
            let b = match (self.d.get(self.at), self.d.get(self.at + 1)) {
                (Some(0xff), Some(0)) => {
                    self.at += 2;
                    0xff
                }
                (Some(0xff), _) | (None, _) => 0,
                (Some(&b), _) => {
                    self.at += 1;
                    b
                }
            };
            self.hold = b as u32;
            self.count = 8;
        }
        self.count -= 1;
        (self.hold >> self.count & 1) as usize
    }
    fn bits(&mut self, n: usize) -> i32 {
        (0..n).fold(0, |v, _| v << 1 | self.bit() as i32)
    }
    /// A number of `n` bits, those with a leading 0 negative.
    fn signed(&mut self, n: usize) -> i32 {
        let v = self.bits(n);
        if n > 0 && v < 1 << (n - 1) {
            v - (1 << n) + 1
        } else {
            v
        }
    }
    fn code(&mut self, t: &Table) -> Option<usize> {
        let (mut code, mut first, mut index) = (0usize, 0usize, 0usize);
        for &n in &t.counts {
            code |= self.bit();
            let n = n as usize;
            if code < first + n {
                return Some(*t.values.get(index + code - first)? as usize);
            }
            index += n;
            first = (first + n) << 1;
            code <<= 1;
        }
        None
    }
    /// Past the next restart marker.
    fn restart(&mut self) {
        self.count = 0;
        if let Some(i) = self.d.get(self.at..).and_then(|d| {
            d.windows(2)
                .position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xff))
        }) {
            self.at += i;
            if matches!(self.d[self.at + 1], 0xd0..=0xd7) {
                self.at += 2;
            }
        }
    }
}

struct Part {
    id: u8,
    /// Blocks across and down in each unit of the picture.
    hs: usize,
    vs: usize,
    quant: usize,
    /// Blocks in a row and rows, whole units.
    bw: usize,
    bh: usize,
    blocks: Vec<[i16; 64]>,
    dc: i32,
    tables: (usize, usize),
}

fn jpeg(d: &[u8]) -> Option<Image> {
    let mut quant = [[1u16; 64]; 4];
    let mut tables: [[Table; 4]; 2] = Default::default();
    let mut parts: Vec<Part> = Vec::new();
    let (mut w, mut h) = (0, 0);
    let (mut progressive, mut every) = (false, 0);
    let mut adobe = None;
    let mut at = 2;
    while at + 4 <= d.len() {
        if d[at] != 0xff || matches!(d[at + 1], 0 | 0xff | 0xd0..=0xd7) {
            at += 1;
            continue;
        }
        let marker = d[at + 1];
        if marker == 0xd9 {
            break;
        }
        let len = be16(d, at + 2)?;
        let Some(b) = d.get(at + 4..at + 2 + len) else {
            break;
        };
        at += 2 + len;
        match marker {
            0xdb => {
                let mut b = b;
                while let Some((&head, rest)) = b.split_first() {
                    let wide = head >> 4 != 0;
                    let n = if wide { 128 } else { 64 };
                    let v = rest.get(..n)?;
                    let q = quant.get_mut(head as usize & 15)?;
                    for i in 0..64 {
                        q[ZIGZAG[i] as usize] = if wide {
                            be16(v, 2 * i)? as u16
                        } else {
                            v[i] as u16
                        };
                    }
                    b = &rest[n..];
                }
            }
            0xc4 => {
                let mut b = b;
                while b.len() > 17 {
                    let counts: [u8; 16] = b[1..17].try_into().unwrap();
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let t = Table {
                        counts,
                        values: b.get(17..17 + n)?.to_vec(),
                    };
                    *tables
                        .get_mut(b[0] as usize >> 4)?
                        .get_mut(b[0] as usize & 15)? = t;
                    b = &b[17 + n..];
                }
            }
            0xdd => every = be16(b, 0)?,
            0xee if b.starts_with(b"Adobe") => adobe = b.get(11).copied(),
            0xc0..=0xc2 if parts.is_empty() => {
                progressive = marker == 0xc2;
                if b.first()? != &8 {
                    return None;
                }
                (h, w) = (be16(b, 1)?, be16(b, 3)?);
                size(w, h)?;
                let n = *b.get(5)? as usize;
                let list: Vec<&[u8]> = b.get(6..6 + 3 * n)?.chunks(3).collect();
                let hm = list.iter().map(|c| c[1] as usize >> 4).max()?;
                let vm = list.iter().map(|c| c[1] as usize & 15).max()?;
                for c in list {
                    let (hs, vs) = (c[1] as usize >> 4, c[1] as usize & 15);
                    if !(1..=4).contains(&hs) || !(1..=4).contains(&vs) || c[2] > 3 {
                        return None;
                    }
                    let bw = w.div_ceil(8 * hm) * hs;
                    let bh = h.div_ceil(8 * vm) * vs;
                    parts.push(Part {
                        id: c[0],
                        hs,
                        vs,
                        quant: c[2] as usize,
                        bw,
                        bh,
                        blocks: vec![[0; 64]; bw * bh],
                        dc: 0,
                        tables: (0, 0),
                    });
                }
            }
            // Arithmetic coding, lossless and the like.
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcf => return None,
            0xda => {
                at += scan(d, at, b, &mut parts, &tables, (w, h), progressive, every)?;
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(colours(&mut parts, &quant, w, h, adobe))
}

/// Decodes one scan's coefficients; returns how long its data was.
#[allow(clippy::too_many_arguments)]
fn scan(
    d: &[u8],
    at: usize,
    head: &[u8],
    parts: &mut [Part],
    tables: &[[Table; 4]; 2],
    (w, h): (usize, usize),
    progressive: bool,
    every: usize,
) -> Option<usize> {
    let n = *head.first()? as usize;
    let mut used = Vec::new();
    for c in head.get(1..1 + 2 * n)?.chunks(2) {
        let i = parts.iter().position(|p| p.id == c[0])?;
        parts[i].tables = (c[1] as usize >> 4 & 3, c[1] as usize & 3);
        used.push(i);
    }
    let tail = head.get(1 + 2 * n..4 + 2 * n)?;
    let (from, to) = if progressive {
        (tail[0] as usize, (tail[1] as usize).min(63))
    } else {
        (0, 63)
    };
    let (high, low) = if progressive {
        (tail[2] >> 4, tail[2] as usize & 15)
    } else {
        (0, 0)
    };
    let hm = parts.iter().map(|p| p.hs).max()?;
    let vm = parts.iter().map(|p| p.vs).max()?;
    let mut s = Scan {
        d,
        at,
        hold: 0,
        count: 0,
    };
    let alone = used.len() == 1;
    let (across, down) = if alone {
        // One part by itself has only the blocks the picture needs.
        let p = &parts[used[0]];
        (
            (w * p.hs).div_ceil(8 * hm).min(p.bw),
            (h * p.vs).div_ceil(8 * vm).min(p.bh),
        )
    } else {
        (w.div_ceil(8 * hm), h.div_ceil(8 * vm))
    };
    let mut run = 0; // blocks still without coefficients
    for unit in 0..across * down {
        if every > 0 && unit > 0 && unit % every == 0 {
            s.restart();
            run = 0;
            parts.iter_mut().for_each(|p| p.dc = 0);
        }
        let (ux, uy) = (unit % across, unit / across);
        for &i in &used {
            let p = &mut parts[i];
            let (hs, vs) = if alone { (1, 1) } else { (p.hs, p.vs) };
            for k in 0..hs * vs {
                let at = (uy * vs + k / hs) * p.bw + ux * hs + k % hs;
                let (dc, ac) = (&tables[0][p.tables.0], &tables[1][p.tables.1]);
                let b = p.blocks.get_mut(at)?;
                let mut z = from;
                if z == 0 {
                    if high == 0 {
                        let n = s.code(dc)?;
                        p.dc += s.signed(n.min(16));
                        b[0] = (p.dc << low) as i16;
                    } else if s.bit() == 1 {
                        b[0] |= 1 << low;
                    }
                    z = 1;
                }
                if to == 0 {
                    continue;
                }
                if high != 0 {
                    refine(&mut s, ac, b, z, to, low, &mut run)?;
                    continue;
                }
                if run > 0 {
                    run -= 1;
                    continue;
                }
                while z <= to {
                    let c = s.code(ac)?;
                    let (zeros, n) = (c >> 4, c & 15);
                    if n == 0 {
                        if zeros == 15 {
                            z += 16;
                            continue;
                        }
                        run = (1 << zeros) - 1 + s.bits(zeros) as usize;
                        break;
                    }
                    z += zeros;
                    let v = s.signed(n) << low;
                    *b.get_mut(*ZIGZAG.get(z)? as usize)? = v as i16;
                    z += 1;
                }
            }
        }
    }
    parts.iter_mut().for_each(|p| p.dc = 0);
    Some(s.at - at)
}

/// A progressive scan that adds one more bit to the coefficients.
fn refine(
    s: &mut Scan,
    ac: &Table,
    b: &mut [i16; 64],
    from: usize,
    to: usize,
    low: usize,
    run: &mut usize,
) -> Option<()> {
    let one = 1i16 << low;
    let more = |s: &mut Scan, v: &mut i16| {
        if s.bit() == 1 && *v & one == 0 {
            *v += if *v > 0 { one } else { -one };
        }
    };
    let mut z = from;
    if *run == 0 {
        while z <= to {
            let c = s.code(ac)?;
            let (mut zeros, n) = (c >> 4, c & 15);
            let mut new = 0;
            if n != 0 {
                new = if s.bit() == 1 { one } else { -one };
            } else if zeros < 15 {
                *run = (1 << zeros) + s.bits(zeros) as usize;
                break;
            }
            while z <= to {
                let v = &mut b[ZIGZAG[z] as usize];
                z += 1;
                if *v != 0 {
                    more(s, v);
                } else if zeros == 0 {
                    *v = new;
                    break;
                } else {
                    zeros -= 1;
                }
            }
        }
    }
    if *run > 0 {
        for &i in &ZIGZAG[z.min(to + 1)..=to] {
            if b[i as usize] != 0 {
                more(s, &mut b[i as usize]);
            }
        }
        *run -= 1;
    }
    Some(())
}

/// Turns coefficients into 8 x 8 samples.
fn idct(b: &[i16; 64], q: &[u16; 64], cos: &[[f32; 8]; 8]) -> [u8; 64] {
    let mut t = [0f32; 64];
    for v in 0..8 {
        for x in 0..8 {
            t[v * 8 + x] = (0..8)
                .filter(|u| b[v * 8 + u] != 0)
                .map(|u| (b[v * 8 + u] as i32 * q[v * 8 + u] as i32) as f32 * cos[x][u])
                .sum();
        }
    }
    std::array::from_fn(|i| {
        let (x, y) = (i % 8, i / 8);
        let s: f32 = (0..8).map(|v| t[v * 8 + x] * cos[y][v]).sum();
        (s / 4.0 + 128.5).clamp(0.0, 255.0) as u8
    })
}

fn colours(
    parts: &mut [Part],
    quant: &[[u16; 64]; 4],
    w: usize,
    h: usize,
    adobe: Option<u8>,
) -> Image {
    let cos: [[f32; 8]; 8] = std::array::from_fn(|x| {
        std::array::from_fn(|u| {
            let k = if u == 0 {
                std::f32::consts::FRAC_1_SQRT_2
            } else {
                1.0
            };
            k * ((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 16.0).cos()
        })
    });
    let hm = parts.iter().map(|p| p.hs).max().unwrap_or(1);
    let vm = parts.iter().map(|p| p.vs).max().unwrap_or(1);
    let planes: Vec<(Vec<u8>, usize, usize, usize)> = parts
        .iter_mut()
        .map(|p| {
            let stride = p.bw * 8;
            let mut out = vec![0u8; stride * p.bh * 8];
            for (i, b) in p.blocks.iter().enumerate() {
                let s = idct(b, &quant[p.quant], &cos);
                let at = i / p.bw * 8 * stride + i % p.bw * 8;
                for y in 0..8 {
                    out[at + y * stride..at + y * stride + 8].copy_from_slice(&s[y * 8..y * 8 + 8]);
                }
            }
            p.blocks = Vec::new();
            (out, stride, p.hs, p.vs)
        })
        .collect();
    // Three parts are YCbCr unless the file says that they are RGB.
    let plain = adobe == Some(0) || parts.iter().map(|p| p.id).eq(*b"RGB");
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let at = |i: usize| {
                let (d, stride, hs, vs) = &planes[i];
                d[y * vs / vm * stride + x * hs / hm]
            };
            let a = at(0);
            px.push(match planes.len() {
                1 | 2 => pixel(a, a, a, 255),
                n => {
                    let (b, c) = (at(1), at(2));
                    let (r, g, b) = if plain {
                        (a, b, c)
                    } else {
                        let (l, u, v) = (a as f32, b as f32 - 128.0, c as f32 - 128.0);
                        let k = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u8;
                        (
                            k(l + 1.402 * v),
                            k(l - 0.344_14 * u - 0.714_14 * v),
                            k(l + 1.772 * u),
                        )
                    };
                    if n == 3 {
                        pixel(r, g, b, 255)
                    } else {
                        // CMYK, stored the other way round by Adobe.
                        let k = at(3) as u32;
                        let m = |v: u8| (v as u32 * k / 255) as u8;
                        pixel(m(r), m(g), m(b), 255)
                    }
                }
            });
        }
    }
    Image {
        w: w as i32,
        h: h as i32,
        px,
    }
}

/// `src` scaled to `w` x `h`: averaged when smaller, plain when larger.
pub fn scale(src: &Image, w: i32, h: i32) -> Image {
    let (w, h) = (w.max(1), h.max(1));
    let mut px = Vec::with_capacity((w * h) as usize);
    let span = |i: i32, n: i32, of: i32| {
        let a = (i as i64 * of as i64 / n as i64) as i32;
        let b = ((i + 1) as i64 * of as i64 / n as i64) as i32;
        a..b.max(a + 1).min(of)
    };
    for y in 0..h {
        for x in 0..w {
            let mut s = [0u32; 4];
            let mut n = 0;
            for sy in span(y, h, src.h) {
                for sx in span(x, w, src.w) {
                    let p = src.px[(sy * src.w + sx) as usize];
                    for (k, v) in s.iter_mut().enumerate() {
                        *v += p >> (8 * k) & 0xff;
                    }
                    n += 1;
                }
            }
            px.push((0..4).fold(0, |v, k| v | (s[k] / n) << (8 * k)));
        }
    }
    Image { w, h, px }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_there_and_back() {
        let px: Vec<u32> = (0..40 * 30)
            .map(|i| 0xff00_0000 | (i * 7919) & 0xff_ffff)
            .collect();
        let i = read(&crate::png::encode(40, 30, &px)).unwrap();
        assert_eq!((i.w, i.h), (40, 30));
        assert!(i.px == px);
    }

    #[test]
    fn xpm_of_old_programs() {
        let t = "/* XPM */\nstatic char *a[] = {\n\"2 2 3 1\",\n\"  c None\",\n\
                 \". s x m white c #FF8000\",\"+ c gray50\",\n\" .\",\n\"+.\"};";
        let i = read(t.as_bytes()).unwrap();
        assert_eq!(i.px, [0, 0xffff_8000, 0xff7f_7f7f, 0xffff_8000]);
        assert!(read(t.replace("2 2 3", "2 9 3").as_bytes()).is_none());
        assert!(read(t.replace("2 2 3", "99999 99999 3").as_bytes()).is_none());
    }

    #[test]
    fn damaged_files_are_refused() {
        assert!(read(b"\x89PNG\r\n\x1a\n").is_none());
        assert!(read(&[0xff, 0xd8, 0xff, 0xda, 0, 2]).is_none());
        assert!(read(b"P6 3 3 255\n123").is_none());
        assert!(read(b"BM").is_none());
    }

    /// Pictures other programs made, if the environment names a folder
    /// of them: each FILE beside FILE.ppm, what it should decode to.
    #[test]
    fn samples() {
        let Some(dir) = std::env::var_os("SEGVIEW_SAMPLES") else {
            return;
        };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "ppm") {
                continue;
            }
            let got = read(&std::fs::read(&p).unwrap()).expect("decodes");
            let want = format!("{}.ppm", p.display());
            let want = read(&std::fs::read(want).unwrap()).unwrap();
            assert_eq!((got.w, got.h), (want.w, want.h), "{}", p.display());
            let far = got
                .px
                .iter()
                .zip(&want.px)
                .map(|(a, b)| {
                    (0..3)
                        .map(|k| (a >> (8 * k) & 0xff).abs_diff(b >> (8 * k) & 0xff))
                        .sum::<u32>() as f64
                })
                .sum::<f64>()
                / got.px.len() as f64;
            println!("{}: {far:.3}", p.display());
            assert!(far < 9.0, "{}: {far}", p.display());
        }
    }
}
