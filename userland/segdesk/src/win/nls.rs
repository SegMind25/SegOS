//! Text: code pages (all are UTF-8 here), capitals, comparing, locales.

use super::*;

const EN_US: u32 = 0x409;

/// UTF-16 of `n` bytes at `p` (all to the zero, and it, if negative).
unsafe fn given(p: *const u8, n: i32) -> Vec<u16> {
    let b = if n < 0 {
        std::slice::from_raw_parts(p, bytes(p).len() + 1)
    } else {
        std::slice::from_raw_parts(p, n as usize)
    };
    String::from_utf8_lossy(b).encode_utf16().collect()
}

unsafe fn units<'a>(p: *const u16, n: i32) -> &'a [u16] {
    let n = if n < 0 {
        (0..).take_while(|&i| *p.add(i) != 0).count() + 1
    } else {
        n as usize
    };
    std::slice::from_raw_parts(p, n)
}

unsafe fn give<T: Copy>(v: &[T], to: *mut T, room: i32) -> i32 {
    if room == 0 {
        return v.len() as i32;
    }
    if (room as usize) < v.len() {
        set_error(122);
        return 0;
    }
    std::ptr::copy_nonoverlapping(v.as_ptr(), to, v.len());
    v.len() as i32
}

pub fn upper(c: u16) -> u16 {
    let mut b = [0; 2];
    char::from_u32(c as u32)
        .and_then(|c| c.to_uppercase().next())
        .filter(|c| c.len_utf16() == 1)
        .map_or(c, |c| c.encode_utf16(&mut b)[0])
}

pub fn lower(c: u16) -> u16 {
    let mut b = [0; 2];
    char::from_u32(c as u32)
        .and_then(|c| c.to_lowercase().next())
        .filter(|c| c.len_utf16() == 1)
        .map_or(c, |c| c.encode_utf16(&mut b)[0])
}

unsafe fn map_string(f: u32, p: *const u16, n: i32, to: *mut u16, room: i32) -> i32 {
    let s = units(p, n);
    if f & 0x400 != 0 {
        // A key to sort by: here the text itself, in capitals.
        let b: Vec<u8> = s
            .iter()
            .flat_map(|&c| upper(c).to_be_bytes())
            .chain([0])
            .collect();
        return give(&b, to as *mut u8, room);
    }
    let v: Vec<u16> = match f & 0x300 {
        0x100 => s.iter().map(|&c| lower(c)).collect(),
        0x200 => s.iter().map(|&c| upper(c)).collect(),
        _ => s.to_vec(),
    };
    give(&v, to, room)
}

/// 1, 2 or 3: less, equal, greater.
unsafe fn compare(a: *const u16, n: i32, b: *const u16, m: i32, fold: bool) -> i32 {
    let text = |p, n| {
        let s: &[u16] = units(p, n);
        let s = s.strip_suffix(&[0]).unwrap_or(s);
        String::from_utf16_lossy(s)
    };
    let (a, b) = (text(a, n), text(b, m));
    let r = if fold {
        a.to_lowercase().cmp(&b.to_lowercase())
    } else {
        // Letters first by which they are, then small before large.
        let k = a.to_lowercase().cmp(&b.to_lowercase());
        k.then(b.cmp(&a))
    };
    r as i32 + 2
}

fn info(kind: u32) -> Option<String> {
    Some(
        match kind & 0xffff {
            0x1 => "0409",
            0x2 | 0x1001 | 0x72 => "English (United States)",
            0x3 => "ENU",
            0x4 => "English",
            0x6 | 0x1002 => "United States",
            0x59 => "en",
            0x5a => "US",
            0x5c => "en-US",
            0xe => ".",
            0xf => ",",
            0xc => ",",
            0x10 => "3;0",
            0x14 => "$",
            0x1d => "/",
            0x1e => ":",
            0x1f => "yyyy-MM-dd",
            0x20 => "dddd, MMMM d, yyyy",
            0x1003 => "HH:mm:ss",
            0x1004 | 0xb => "65001",
            0x28 => "AM",
            0x29 => "PM",
            0x51 => "-",
            0x50 => "",
            _ => return None,
        }
        .into(),
    )
}

unsafe fn locale_info(kind: u32, to: *mut u16, room: i32) -> i32 {
    if kind & 0x2000_0000 != 0 {
        // As a number.
        let n = match kind & 0xffff {
            0x1004 | 0xb => 65001u32,
            0x1 => EN_US,
            _ => 0,
        };
        if room >= 2 {
            (to as *mut u32).write_unaligned(n);
        }
        return 2;
    }
    match info(kind) {
        Some(s) => give(&utf16(&s), to, room),
        None => {
            set_error(87);
            0
        }
    }
}

fn class(c: u16) -> u16 {
    let Some(c) = char::from_u32(c as u32) else {
        return 0;
    };
    let bits = [
        c.is_uppercase(),
        c.is_lowercase(),
        c.is_ascii_digit(),
        c.is_whitespace(),
        c.is_ascii_punctuation(),
        c.is_control(),
        c == ' ' || c == '\t',
        c.is_ascii_hexdigit(),
        c.is_alphabetic(),
    ];
    let b: u16 = bits.iter().enumerate().map(|(i, &b)| (b as u16) << i).sum();
    b | 0x200
}

api! { table;
    fn MultiByteToWideChar(_cp: u32, _f: u32, p: *const u8, n: i32, to: *mut u16, room: i32) -> i32 {
        if p.is_null() || n == 0 {
            set_error(87);
            return 0;
        }
        give(&given(p, n), to, room)
    }
    fn WideCharToMultiByte(_cp: u32, _f: u32, p: *const u16, n: i32, to: *mut u8, room: i32, _d: u64, used: *mut Bool) -> i32 {
        if p.is_null() || n == 0 {
            set_error(87);
            return 0;
        }
        if !used.is_null() {
            *used = 0;
        }
        give(String::from_utf16_lossy(units(p, n)).as_bytes(), to, room)
    }
    fn GetACP() -> u32 { 65001 }
    fn GetOEMCP() -> u32 { 65001 }
    fn GetConsoleCP() -> u32 { 65001 }
    fn GetConsoleOutputCP() -> u32 { 65001 }
    fn SetConsoleCP(_c: u32) -> Bool { 1 }
    fn SetConsoleOutputCP(_c: u32) -> Bool { 1 }
    fn IsValidCodePage(cp: u32) -> Bool { matches!(cp, 65001 | 437 | 1252 | 20127) as Bool }
    fn GetCPInfo(_cp: u32, to: *mut u8) -> Bool {
        std::ptr::write_bytes(to, 0, 20);
        *(to as *mut u32) = 4;
        *to.add(4) = b'?';
        1
    }
    fn IsDBCSLeadByte(_c: u8) -> Bool { 0 }
    fn IsDBCSLeadByteEx(_cp: u32, _c: u8) -> Bool { 0 }
    fn GetStringTypeW(kind: u32, p: *const u16, n: i32, to: *mut u16) -> Bool {
        for (i, &c) in units(p, n).iter().enumerate() {
            *to.add(i) = if kind == 1 { class(c) } else { 0 };
        }
        1
    }
    fn LCMapStringW(_l: u32, f: u32, p: *const u16, n: i32, to: *mut u16, room: i32) -> i32 {
        map_string(f, p, n, to, room)
    }
    fn LCMapStringEx(_l: u64, f: u32, p: *const u16, n: i32, to: *mut u16, room: i32, _a: u64, _b: u64, _c: u64) -> i32 {
        map_string(f, p, n, to, room)
    }
    fn CompareStringW(_l: u32, f: u32, a: *const u16, n: i32, b: *const u16, m: i32) -> i32 {
        compare(a, n, b, m, f & 1 != 0)
    }
    fn CompareStringEx(_l: u64, f: u32, a: *const u16, n: i32, b: *const u16, m: i32, _x: u64, _y: u64, _z: u64) -> i32 {
        compare(a, n, b, m, f & 1 != 0)
    }
    fn CompareStringOrdinal(a: *const u16, n: i32, b: *const u16, m: i32, fold: Bool) -> i32 {
        let key = |p, n| -> Vec<u16> {
            let s: &[u16] = units(p, n);
            let s = if n < 0 { &s[..s.len() - 1] } else { s };
            s.iter().map(|&c| if fold != 0 { upper(c) } else { c }).collect()
        };
        key(a, n).cmp(&key(b, m)) as i32 + 2
    }
    fn GetLocaleInfoW(_l: u32, kind: u32, to: *mut u16, room: i32) -> i32 { locale_info(kind, to, room) }
    fn GetLocaleInfoEx(_l: u64, kind: u32, to: *mut u16, room: i32) -> i32 { locale_info(kind, to, room) }
    fn GetUserDefaultLCID() -> u32 { EN_US }
    fn GetSystemDefaultLCID() -> u32 { EN_US }
    fn GetThreadLocale() -> u32 { EN_US }
    fn GetUserDefaultLangID() -> u16 { EN_US as u16 }
    fn GetUserDefaultUILanguage() -> u16 { EN_US as u16 }
    fn GetSystemDefaultLangID() -> u16 { EN_US as u16 }
    fn IsValidLocale(l: u32, _f: u32) -> Bool { (l == EN_US) as Bool }
    fn IsValidLocaleName(_l: u64) -> Bool { 1 }
    fn GetUserDefaultLocaleName(to: *mut u16, room: i32) -> i32 { give(&utf16("en-US"), to, room) }
    fn LocaleNameToLCID(_n: u64, _f: u32) -> u32 { EN_US }
    fn LCIDToLocaleName(_l: u32, to: *mut u16, room: i32, _f: u32) -> i32 { give(&utf16("en-US"), to, room) }
    fn EnumSystemLocalesW(_f: u64, _k: u32) -> Bool { 1 }
    fn lstrlenW(p: *const u16) -> i32 { if p.is_null() { 0 } else { units(p, -1).len() as i32 - 1 } }
    fn lstrlenA(p: *const u8) -> i32 { bytes(p).len() as i32 }
    fn lstrcpyW(to: *mut u16, p: *const u16) -> *mut u16 {
        let s = units(p, -1);
        std::ptr::copy(s.as_ptr(), to, s.len());
        to
    }
    fn lstrcatW(to: *mut u16, p: *const u16) -> *mut u16 { lstrcpyW(to.add(units(to, -1).len() - 1), p); to }
    fn lstrcpynW(to: *mut u16, p: *const u16, n: i32) -> *mut u16 { cut_wide(&wide(p), to, n.max(0) as usize); to }
    fn lstrcmpW(a: *const u16, b: *const u16) -> i32 { compare(a, -1, b, -1, false) - 2 }
    fn lstrcmpiW(a: *const u16, b: *const u16) -> i32 { compare(a, -1, b, -1, true) - 2 }
    fn lstrcmpiA(a: *const u8, b: *const u8) -> i32 {
        narrow(a).to_lowercase().cmp(&narrow(b).to_lowercase()) as i32
    }
    fn lstrcmpA(a: *const u8, b: *const u8) -> i32 { bytes(a).cmp(bytes(b)) as i32 }
    fn lstrcpyA(to: *mut u8, p: *const u8) -> *mut u8 { std::ptr::copy(p, to, bytes(p).len() + 1); to }
    fn lstrcatA(to: *mut u8, p: *const u8) -> *mut u8 { lstrcpyA(to.add(bytes(to).len()), p); to }
    fn CharUpperW(p: *mut u16) -> *mut u16 {
        if (p as u64) < 65536 {
            return upper(p as u64 as u16) as u64 as _;
        }
        (0..units(p, -1).len()).for_each(|i| *p.add(i) = upper(*p.add(i)));
        p
    }
    fn CharLowerW(p: *mut u16) -> *mut u16 {
        if (p as u64) < 65536 {
            return lower(p as u64 as u16) as u64 as _;
        }
        (0..units(p, -1).len()).for_each(|i| *p.add(i) = lower(*p.add(i)));
        p
    }
    fn CharNextW(p: *const u16) -> *const u16 { if *p == 0 { p } else { p.add(1) } }
    fn IsCharAlphaW(c: u16) -> Bool { (class(c) & 0x100 != 0) as Bool }
    fn IsCharAlphaNumericW(c: u16) -> Bool { (class(c) & 0x104 != 0) as Bool }
}
