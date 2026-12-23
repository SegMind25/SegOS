//! Resources a program carries: icons, bitmaps, texts, key tables.

use super::gdi::{self, Object};
use super::user::{Icon, Msg, WM_COMMAND, WM_KEYDOWN, WM_SYSKEYDOWN, gui, send};
use super::*;
use crate::gfx::Rect;

/// A resource of a module, by its kind; the program's if it is 0.
pub unsafe fn find(module: u64, kind: u64, name: u64) -> Option<(u64, u32)> {
    let i = if module == 0 {
        pe::program()
    } else {
        pe::image_of(module)?
    };
    pe::resource(i, kind, name)
}

/// A name that is a number or text; the text made wide if it is not.
pub unsafe fn named<R>(n: u64, wide_: bool, f: impl FnOnce(u64) -> R) -> R {
    if n < 65536 || wide_ {
        return f(n);
    }
    let s = utf16(&narrow(n as _));
    f(s.as_ptr() as u64)
}

pub unsafe fn string(module: u64, id: u32) -> Option<&'static [u16]> {
    let (at, len) = find(module, 6, (id / 16 + 1) as u64)?;
    let mut p = at as *const u16;
    let end = (at + len as u64) as *const u16;
    for _ in 0..id % 16 {
        if p >= end {
            return None;
        }
        p = p.add(1 + p.read_unaligned() as usize);
    }
    (p < end).then(|| std::slice::from_raw_parts(p.add(1), p.read_unaligned() as usize))
}

/// An icon's or a cursor's pixels: a bitmap of twice the height, colours
/// over a mask.
unsafe fn icon_at(p: *const u8, len: usize, hot: (i32, i32)) -> Option<Icon> {
    if len < 40 || (p as *const u32).read_unaligned() != 40 {
        let i = crate::image::read(std::slice::from_raw_parts(p, len))?;
        return Some(Icon {
            w: i.w,
            h: i.h,
            px: i.px,
            hot,
        });
    }
    let (mut d, at) = gdi::Dib::parse(p, false);
    d.h /= 2;
    if d.w <= 0 || d.h <= 0 || d.w > 512 || d.h > 512 {
        return None;
    }
    let mut px = d.load(p as u64 + at as u64);
    let mask = gdi::Dib {
        bits: 1,
        colours: vec![0, 0xff_ffff],
        ..d.clone()
    };
    let m = mask.load(p as u64 + (at + d.size()) as u64);
    let alpha = d.bits == 32 && px.iter().any(|p| p >> 24 != 0);
    for (p, m) in px.iter_mut().zip(m) {
        *p = if alpha {
            let a = *p >> 24;
            let c = |i: u32| ((*p >> i & 0xff) * a / 255) << i;
            a << 24 | c(16) | c(8) | c(0)
        } else if m & 1 != 0 {
            0
        } else {
            *p | 0xff00_0000
        };
    }
    Some(Icon {
        w: d.w,
        h: d.h,
        px,
        hot,
    })
}

/// The one of a group closest to `want` pixels wide.
unsafe fn from_group(module: u64, name: u64, want: i32, cursor: bool) -> Option<Icon> {
    let (g, len) = find(module, if cursor { 12 } else { 14 }, name)?;
    let n = *((g + 4) as *const u16) as usize;
    let mut list: Vec<(i32, i32, u16)> = (0..n.min((len as usize - 6) / 14))
        .map(|i| {
            let e = (g + 6 + 14 * i as u64) as *const u8;
            let w = if cursor {
                *(e as *const u16) as i32
            } else {
                *e as i32
            };
            let w = if w == 0 { 256 } else { w };
            let bits = *(e.add(6) as *const u16) as i32;
            // Larger ones shrink better than smaller ones grow.
            let off = if w >= want { w - want } else { 4 * (want - w) };
            (off, -bits, (e.add(12) as *const u16).read_unaligned())
        })
        .collect();
    list.sort();
    list.into_iter().find_map(|(_, _, id)| {
        let (p, len) = find(module, if cursor { 1 } else { 3 }, id as u64)?;
        let p = p as *const u8;
        if cursor {
            let h = p as *const [u16; 2];
            return icon_at(p.add(4), len as usize - 4, ((*h)[0] as i32, (*h)[1] as i32));
        }
        icon_at(p, len as usize, (0, 0))
    })
}

fn keep(i: Icon) -> u64 {
    gui(|g| {
        let h = g.handle();
        g.icons.insert(h, i);
        h
    })
}

/// The icons Windows itself has, drawn here: a disc or triangle with a
/// sign in it.
fn system_icon(n: u64) -> Option<Icon> {
    let (back, sign) = match n {
        32513 => (0xc4_2b_1c, 'x'),
        32514 => (0x00_67_c0, '?'),
        32515 => (0xe8_a3_00, '!'),
        32516 => (0x00_67_c0, 'i'),
        32512 | 32517 | 32518 => (0x5a_6b_7b, ' '),
        _ => return None,
    };
    let s = 32;
    let mut px = vec![0u32; (s * s) as usize];
    let mut c = crate::gfx::Canvas::new(s, s, &mut px);
    let white = 0xffff_ffff;
    if sign == ' ' {
        c.round_rect(Rect::new(2, 4, 28, 24), 4, 0xff00_0000 | back);
        c.fill(Rect::new(5, 10, 22, 15), white);
    } else {
        c.circle(16.0, 16.0, 15.0, 0xff00_0000 | back);
        match sign {
            'x' => {
                c.line(10.5, 10.5, 21.5, 21.5, 3.0, white);
                c.line(21.5, 10.5, 10.5, 21.5, 3.0, white);
            }
            '!' | 'i' => {
                let (bar, dot) = if sign == '!' {
                    (7.0, 24.0)
                } else {
                    (14.0, 9.0)
                };
                c.line(16.0, bar + 1.0, 16.0, bar + 10.0, 3.0, white);
                c.circle(16.0, dot, 2.0, white);
            }
            _ => {
                c.line(11.5, 12.0, 14.0, 8.5, 3.0, white);
                c.line(14.0, 8.5, 18.5, 8.5, 3.0, white);
                c.line(18.5, 8.5, 20.5, 12.0, 3.0, white);
                c.line(20.5, 12.0, 16.0, 16.0, 3.0, white);
                c.line(16.0, 16.0, 16.0, 19.0, 3.0, white);
                c.circle(16.0, 24.0, 2.0, white);
            }
        }
    }
    Some(Icon {
        w: s,
        h: s,
        px,
        hot: (0, 0),
    })
}

unsafe fn load_icon(module: u64, name: u64, want: i32, cursor: bool) -> u64 {
    if module == 0 {
        if cursor {
            // The desktop draws the pointer; any handle will do.
            return 0x1_0003;
        }
        let i = system_icon(name);
        return i.map_or(0, keep);
    }
    let want = if want > 0 { want } else { 32 };
    match from_group(module, name, want, cursor) {
        Some(i) => keep(i),
        None => {
            set_error(1813);
            0
        }
    }
}

pub fn draw(dc: u64, x: i32, y: i32, icon: u64, w: i32, h: i32) -> Bool {
    gui(|g| {
        let Some(i) = g.icons.get(&icon).cloned() else {
            return 0;
        };
        let Some(d) = g.dcs.get(&dc) else { return 0 };
        let w = if w > 0 { w } else { i.w };
        let h = if h > 0 { h } else { i.h };
        let to = d.rect(x, y, x + w, y + h);
        if to.w > 0 && to.h > 0 {
            g.lay(dc, to, &i.px, i.w, i.h);
        }
        1
    })
}

/// A key table as it is stored: flags, key, command, nothing.
unsafe fn accelerate(h: u64, table: u64, m: &Msg) -> bool {
    if table == 0 || m.id != WM_KEYDOWN && m.id != WM_SYSKEYDOWN {
        return false;
    }
    let held = |k: usize| gui(|g| g.keys[k] & 0x80 != 0);
    let (shift, ctrl, alt) = (held(0x10), held(0x11), held(0x12));
    let mut p = table as *const [u16; 4];
    loop {
        let [f, key, id, _] = p.read_unaligned();
        let fits = if f & 1 != 0 {
            key as u64 == m.w && (f & 4 != 0, f & 8 != 0, f & 16 != 0) == (shift, ctrl, alt)
        } else {
            // A letter, or a control character for Ctrl with one.
            let k = m.w as u16;
            !alt && ctrl && key < 32 && key + 0x40 == k
                || alt == (f & 16 != 0) && !ctrl && (0x30..=0x5a).contains(&k) && {
                    let c = if shift { k } else { k | 0x20 };
                    key == if k < 0x3a { k } else { c }
                }
        };
        if fits {
            send(h, WM_COMMAND, id as u64 | 1 << 16, 0);
            return true;
        }
        if f & 0x80 != 0 {
            return false;
        }
        p = p.add(1);
    }
}

api! { table;
    fn LoadStringW(m: u64, id: u32, to: *mut u16, n: i32) -> i32 {
        let Some(s) = string(m, id) else { if n > 0 { *to = 0; } return 0 };
        if n == 0 {
            // Room for a pointer: to the text itself.
            *(to as *mut u64) = s.as_ptr() as u64;
            return s.len() as i32;
        }
        let k = s.len().min(n as usize - 1);
        std::ptr::copy_nonoverlapping(s.as_ptr(), to, k);
        *to.add(k) = 0;
        k as i32
    }
    fn LoadStringA(m: u64, id: u32, to: *mut u8, n: i32) -> i32 {
        if n <= 0 { return 0; }
        let s = string(m, id).map(String::from_utf16_lossy).unwrap_or_default();
        let k = s.len().min(n as usize - 1);
        std::ptr::copy_nonoverlapping(s.as_ptr(), to, k);
        *to.add(k) = 0;
        k as i32
    }
    fn LoadIconW(m: u64, n: u64) -> u64 { load_icon(m, n, 32, false) }
    fn LoadIconA(m: u64, n: u64) -> u64 { named(n, false, |n| load_icon(m, n, 32, false)) }
    fn LoadCursorW(m: u64, n: u64) -> u64 { load_icon(m, n, 32, true) }
    fn LoadCursorA(m: u64, n: u64) -> u64 { named(n, false, |n| load_icon(m, n, 32, true)) }
    fn LoadBitmapW(m: u64, n: u64) -> u64 { find(m, 2, n).map_or(0, |(p, _)| gdi::from_dib(p as _)) }
    fn LoadBitmapA(m: u64, n: u64) -> u64 { named(n, false, |n| LoadBitmapW(m, n)) }
    fn LoadImageW(m: u64, n: u64, kind: u32, w: i32, _h: i32, f: u32) -> u64 {
        if f & 0x10 != 0 {
            // From a file: a bitmap, or an icon.
            let Ok(b) = std::fs::read(to_path(&wide(n as _))) else { set_error(2); return 0 };
            if kind == 0 && b.len() > 54 && b.starts_with(b"BM") {
                return gdi::from_dib(b.as_ptr().add(14));
            }
            if kind != 0 && b.len() > 22 {
                let off = (b.as_ptr().add(18) as *const u32).read_unaligned() as usize;
                return b.get(off..).and_then(|p| icon_at(p.as_ptr(), p.len(), (0, 0))).map_or(0, keep);
            }
            return 0;
        }
        match kind { 0 => LoadBitmapW(m, n), 1 => load_icon(m, n, if w == 0 && f & 0x40 == 0 { 0 } else { w }, false), _ => load_icon(m, n, w, true) }
    }
    fn LoadImageA(m: u64, n: u64, kind: u32, w: i32, h: i32, f: u32) -> u64 { named(n, false, |n| LoadImageW(m, n, kind, w, h, f)) }
    fn LoadIconMetric(m: u64, n: u64, big: i32, to: *mut u64) -> i32 { *to = load_icon(m, n, if big == 0 { 16 } else { 32 }, false); 0 }
    fn CopyImage(h: u64, kind: u32, w: i32, k: i32, _f: u32) -> u64 {
        gui(|g| {
            if kind != 0 {
                let Some(i) = g.icons.get(&h).cloned() else { return h };
                let h = g.handle();
                g.icons.insert(h, i);
                return h;
            }
            let Some(Object::Bitmap(mut b)) = g.object(h) else { return 0 };
            if let Some((p, d)) = b.dib.take() { b.px = d.load(p); }
            let (w, k) = (if w > 0 { w } else { b.w }, if k > 0 { k } else { b.h });
            let px = (0..w * k).map(|i| b.px[((i / w * b.h / k) * b.w + i % w * b.w / w) as usize]).collect();
            (b.w, b.h, b.px) = (w, k, px);
            g.add(Object::Bitmap(b))
        })
    }
    fn CopyIcon(h: u64) -> u64 { CopyImage(h, 1, 0, 0, 0) }
    fn DestroyIcon(h: u64) -> Bool { gui(|g| g.icons.remove(&h)); 1 }
    fn DestroyCursor(_h: u64) -> Bool { 1 }
    fn LookupIconIdFromDirectoryEx(p: *const u8, _i: Bool, w: i32, _h: i32, _f: u32) -> i32 {
        let n = *(p.add(4) as *const u16) as usize;
        let want = if w > 0 { w } else { 32 };
        let e = (0..n).map(|i| p.add(6 + 14 * i)).min_by_key(|e| { let w = **e as i32; ((if w == 0 { 256 } else { w }) - want).abs() });
        e.map_or(0, |e| (e.add(12) as *const u16).read_unaligned() as i32)
    }
    fn CreateIconFromResourceEx(p: *const u8, n: u32, _i: Bool, _v: u32, _w: i32, _h: i32, _f: u32) -> u64 { icon_at(p, n as usize, (0, 0)).map_or(0, keep) }
    fn CreateIconFromResource(p: *const u8, n: u32, _i: Bool, _v: u32) -> u64 { icon_at(p, n as usize, (0, 0)).map_or(0, keep) }
    fn CreateIconIndirect(p: *const u64) -> u64 {
        // ICONINFO: is an icon, hot spot, mask, colours.
        let (mask, col) = (*p.add(2), *p.add(3));
        let hot = (*(p as *const i32).add(1), *(p as *const i32).add(2));
        let read = |g: &user::Gui, h: u64| match g.object(h) {
            Some(Object::Bitmap(b)) => { let px = match &b.dib { Some((p, d)) => d.load(*p), None => b.px }; Some((b.w, b.h, px, b.dib.is_some())) }
            _ => None,
        };
        let i = gui(|g| {
            let (w, h, mut px, dib) = read(g, if col != 0 { col } else { mask })?;
            let alpha = dib && px.iter().any(|p| p >> 24 != 0 && p >> 24 != 255);
            if let Some((_, _, m, _)) = read(g, mask) && !alpha {
                for (p, m) in px.iter_mut().zip(m) { *p = if m & 1 != 0 { 0 } else { *p | 0xff00_0000 }; }
            }
            Some(Icon { w, h, px, hot })
        });
        i.map_or(0, keep)
    }
    fn GetIconInfo(h: u64, to: *mut u64) -> Bool {
        gui(|g| {
            let Some(i) = g.icons.get(&h).cloned() else { return 0 };
            let bitmap = |px: Vec<u32>, mono| Object::Bitmap(gdi::Bitmap { w: i.w, h: i.h, px, mono, dib: None });
            let mask = i.px.iter().map(|p| if p >> 24 == 0 { 0xffff_ffff } else { 0xff00_0000 }).collect();
            *(to as *mut [i32; 3]) = [1, i.hot.0, i.hot.1];
            *to.add(2) = g.add(bitmap(mask, true));
            *to.add(3) = g.add(bitmap(i.px.clone(), false));
            1
        })
    }
    fn DrawIcon(dc: u64, x: i32, y: i32, i: u64) -> Bool { draw(dc, x, y, i, 0, 0) }
    fn DrawIconEx(dc: u64, x: i32, y: i32, i: u64, w: i32, h: i32, _s: u32, _b: u64, f: u32) -> Bool {
        let (w, h) = if f & 8 != 0 && w == 0 { (32, 32) } else { (w, h) };
        draw(dc, x, y, i, w, h)
    }
    fn ExtractIconW(m: u64, _f: u64, i: u32) -> u64 { load_icon(m, i as u64 + 1, 32, false) }
    fn ExtractIconExW(_f: u64, _i: i32, a: *mut u64, b: *mut u64, _n: u32) -> u32 {
        if !a.is_null() { *a = 0; }
        if !b.is_null() { *b = 0; }
        0
    }

    fn LoadAcceleratorsW(m: u64, n: u64) -> u64 { find(m, 9, n).map_or(0, |(p, _)| p) }
    fn LoadAcceleratorsA(m: u64, n: u64) -> u64 { named(n, false, |n| LoadAcceleratorsW(m, n)) }
    fn CreateAcceleratorTableW(p: *const u8, n: i32) -> u64 {
        // ACCEL is six bytes, without the mark of the last.
        let to = kernel::heap(0, 8 * n.max(1) as usize, true);
        for i in 0..n as usize {
            let a = (p.add(6 * i) as *const [u16; 3]).read_unaligned();
            let last = if i + 1 == n as usize { 0x80 } else { 0 };
            *(to as *mut [u16; 4]).add(i) = [a[0] & 0x7f | last, a[1], a[2], 0];
        }
        to
    }
    fn DestroyAcceleratorTable(_t: u64) -> Bool { 1 }
    fn TranslateAcceleratorW(h: u64, t: u64, m: *const Msg) -> i32 { accelerate(h, t, &*m) as i32 }
    fn TranslateAcceleratorA(h: u64, t: u64, m: *const Msg) -> i32 { accelerate(h, t, &*m) as i32 }
}
