//! printf's and scanf's formats, over 8-bit and 16-bit text.

use super::*;

/// The arguments: Windows gives each 8 bytes, whatever its type.
pub struct Args(pub *const u64);

impl Args {
    unsafe fn next(&mut self) -> u64 {
        let v = *self.0;
        self.0 = self.0.add(1);
        v
    }
}

#[derive(Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    prec: Option<usize>,
}

impl Spec {
    /// Puts `sign` and `body` out at the width.
    fn put(&self, out: &mut Vec<u32>, sign: &str, body: &[u32], zero: bool) {
        let len = sign.len() + body.len();
        let pad = self.width.saturating_sub(len);
        let units = |s: &str| s.bytes().map(u32::from).collect::<Vec<_>>();
        if !self.left && !zero {
            out.extend(std::iter::repeat_n(32, pad));
        }
        out.extend(units(sign));
        if !self.left && zero {
            out.extend(std::iter::repeat_n(48, pad));
        }
        out.extend(body);
        if self.left {
            out.extend(std::iter::repeat_n(32, pad));
        }
    }
}

fn exponent(v: f64, prec: usize) -> String {
    let s = format!("{v:.prec$e}");
    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
    let e: i32 = e.parse().unwrap_or(0);
    format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

fn float(v: f64, kind: char, s: &Spec) -> String {
    let prec = s.prec.unwrap_or(6);
    let mut t = match kind.to_ascii_lowercase() {
        _ if v.is_nan() => "nan".into(),
        _ if v.is_infinite() => "inf".into(),
        'f' => format!("{v:.prec$}"),
        'e' => exponent(v, prec),
        'a' => {
            // 0x1.HEXp+N
            let b = v.to_bits();
            let (e, m) = ((b >> 52 & 0x7ff) as i32, b & ((1 << 52) - 1));
            let hex = format!("{m:013x}");
            let hex = hex.trim_end_matches('0');
            let dot = if hex.is_empty() { "" } else { "." };
            let (lead, e) = match (e, m) {
                (0, 0) => (0, 0),
                (0, _) => (0, -1022),
                _ => (1, e - 1023),
            };
            format!("0x{lead}{dot}{hex}p{e:+}")
        }
        _ => {
            let p = prec.max(1);
            let x: i32 = if v == 0.0 {
                0
            } else {
                let s = format!("{:.*e}", p - 1, v);
                s.split_once('e').map_or(0, |e| e.1.parse().unwrap_or(0))
            };
            let t = if x < -4 || x >= p as i32 {
                exponent(v, p - 1)
            } else {
                format!("{:.*}", (p as i32 - 1 - x).max(0) as usize, v)
            };
            if s.alt || !t.contains('.') {
                t
            } else {
                let (m, e) = t
                    .split_once('e')
                    .map_or((t.as_str(), None), |(m, e)| (m, Some(e)));
                let m = m.trim_end_matches('0').trim_end_matches('.');
                e.map_or(m.into(), |e| format!("{m}e{e}"))
            }
        }
    };
    if s.alt && prec == 0 && !t.contains('.') {
        t.push('.');
    }
    if kind.is_ascii_uppercase() {
        t = t.to_uppercase();
    }
    t
}

/// Formats: `f` and what is returned are bytes, or UTF-16 units if `wide`.
pub unsafe fn format(f: &[u32], wide: bool, a: &mut Args) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let mut i = 0;
    let at = |i: usize| f.get(i).copied().and_then(char::from_u32).unwrap_or('\0');
    while i < f.len() {
        if at(i) != '%' {
            out.push(f[i]);
            i += 1;
            continue;
        }
        i += 1;
        let mut s = Spec::default();
        loop {
            match at(i) {
                '-' => s.left = true,
                '+' => s.plus = true,
                ' ' => s.space = true,
                '#' => s.alt = true,
                '0' => s.zero = true,
                _ => break,
            }
            i += 1;
        }
        let mut number = |i: &mut usize| {
            if at(*i) == '*' {
                *i += 1;
                return a.next() as i32;
            }
            let mut n = 0i32;
            while let Some(d) = at(*i).to_digit(10) {
                n = n.saturating_mul(10).saturating_add(d as i32);
                *i += 1;
            }
            n
        };
        let w = number(&mut i);
        s.left |= w < 0;
        s.width = w.unsigned_abs().min(1 << 20) as usize;
        if at(i) == '.' {
            i += 1;
            s.prec = usize::try_from(number(&mut i)).ok().map(|p| p.min(1 << 20));
        }
        // How large the argument is, in bytes; and whether l or h was said.
        let (mut size, mut long, mut short) = (4, false, false);
        loop {
            match at(i) {
                'h' if short => size = 1,
                'h' => (short, size) = (true, 2),
                'l' if long => size = 8,
                'l' | 'w' => long = true,
                'L' => {}
                'j' | 'z' | 't' => size = 8,
                'I' if at(i + 1) == '6' && at(i + 2) == '4' => {
                    size = 8;
                    i += 2;
                }
                'I' if at(i + 1) == '3' && at(i + 2) == '2' => i += 2,
                'I' => size = 8,
                _ => break,
            }
            i += 1;
        }
        let c = at(i);
        i += 1;
        match c {
            'd' | 'i' | 'u' | 'x' | 'X' | 'o' | 'p' | 'b' => {
                let v = a.next();
                if c == 'p' {
                    (size, s.prec) = (8, Some(16));
                }
                let signed = c == 'd' || c == 'i';
                let (neg, v) = match (signed, size) {
                    (true, 1) => ((v as i8) < 0, (v as i8).unsigned_abs() as u64),
                    (true, 2) => ((v as i16) < 0, (v as i16).unsigned_abs() as u64),
                    (true, 4) => ((v as i32) < 0, (v as i32).unsigned_abs() as u64),
                    (true, _) => ((v as i64) < 0, (v as i64).unsigned_abs()),
                    (_, 1) => (false, v as u8 as u64),
                    (_, 2) => (false, v as u16 as u64),
                    (_, 4) => (false, v as u32 as u64),
                    _ => (false, v),
                };
                let mut t = match c {
                    'x' => format!("{v:x}"),
                    'X' | 'p' => format!("{v:X}"),
                    'o' => format!("{v:o}"),
                    'b' => format!("{v:b}"),
                    _ => v.to_string(),
                };
                if let Some(p) = s.prec {
                    if p == 0 && v == 0 {
                        t.clear();
                    }
                    t = "0".repeat(p.saturating_sub(t.len())) + &t;
                }
                let sign = match c {
                    _ if neg => "-",
                    _ if signed && s.plus => "+",
                    _ if signed && s.space => " ",
                    'x' if s.alt && v != 0 => "0x",
                    'X' if s.alt && v != 0 => "0X",
                    'o' if s.alt && !t.starts_with('0') => "0",
                    _ => "",
                };
                let body: Vec<u32> = t.bytes().map(u32::from).collect();
                s.put(&mut out, sign, &body, s.zero && s.prec.is_none());
            }
            'f' | 'F' | 'e' | 'E' | 'g' | 'G' | 'a' | 'A' => {
                let v = f64::from_bits(a.next());
                let t = float(v.abs(), c, &s);
                let sign = match () {
                    _ if v.is_sign_negative() && !v.is_nan() => "-",
                    _ if s.plus => "+",
                    _ if s.space => " ",
                    _ => "",
                };
                let body: Vec<u32> = t.bytes().map(u32::from).collect();
                s.put(&mut out, sign, &body, s.zero && v.is_finite());
            }
            'c' | 'C' => {
                let v = a.next() as u32;
                let big = (wide != (c == 'C')) && !short || long;
                let body = match (big, wide) {
                    (true, false) => {
                        let t = String::from_utf16_lossy(&[v as u16]);
                        t.bytes().map(u32::from).collect()
                    }
                    (true, true) => vec![v & 0xffff],
                    _ => vec![v & 0xff],
                };
                s.put(&mut out, "", &body, false);
            }
            's' | 'S' => {
                let p = a.next();
                let big = (wide != (c == 'S')) && !short || long;
                let most = s.prec.unwrap_or(usize::MAX);
                let body: Vec<u32> = if p == 0 {
                    "(null)".bytes().map(u32::from).take(most).collect()
                } else if big {
                    let p = p as *const u16;
                    let n = (0..most).take_while(|&i| *p.add(i) != 0).count();
                    if wide {
                        (0..n).map(|i| *p.add(i) as u32).collect()
                    } else {
                        wide_n(p, n).bytes().map(u32::from).take(most).collect()
                    }
                } else {
                    let p = p as *const u8;
                    let n = (0..most).take_while(|&i| *p.add(i) != 0).count();
                    let b = std::slice::from_raw_parts(p, n);
                    if wide {
                        let t = String::from_utf8_lossy(b);
                        t.encode_utf16().map(u32::from).collect()
                    } else {
                        b.iter().map(|&b| b as u32).collect()
                    }
                };
                s.put(&mut out, "", &body, false);
            }
            'n' => *(a.next() as *mut i32) = out.len() as i32,
            '\0' => {}
            c => out.push(c as u32),
        }
    }
    out
}

pub unsafe fn format8(f: *const u8, a: &mut Args) -> Vec<u8> {
    let f: Vec<u32> = bytes(f).iter().map(|&b| b as u32).collect();
    format(&f, false, a).into_iter().map(|c| c as u8).collect()
}

pub unsafe fn format16(f: *const u16, a: &mut Args) -> Vec<u16> {
    let f: Vec<u32> = (0..)
        .map(|i| *f.add(i) as u32)
        .take_while(|&c| c != 0)
        .collect();
    format(&f, true, a).into_iter().map(|c| c as u16).collect()
}

/// Where scanf reads: the next byte, and one put back.
pub trait Source {
    fn get(&mut self) -> Option<u8>;
    fn unget(&mut self, c: u8);
}

impl Source for (&[u8], usize) {
    fn get(&mut self) -> Option<u8> {
        self.1 += 1;
        self.0.get(self.1 - 1).copied()
    }
    fn unget(&mut self, _: u8) {
        self.1 -= 1;
    }
}

pub unsafe fn scan(src: &mut dyn Source, f: &[u8], a: &mut Args) -> i32 {
    let (mut i, mut done, mut read) = (0, 0, 0);
    let at = |i: usize| f.get(i).copied().unwrap_or(0);
    // Takes bytes while `ok`, at most `most`.
    fn take(
        src: &mut dyn Source,
        most: usize,
        read: &mut i32,
        ok: &mut dyn FnMut(&[u8], u8) -> bool,
    ) -> Vec<u8> {
        let mut v = Vec::new();
        while v.len() < most {
            let Some(c) = src.get() else { break };
            if !ok(&v, c) {
                src.unget(c);
                break;
            }
            v.push(c);
            *read += 1;
        }
        v
    }
    while i < f.len() {
        let c = f[i];
        i += 1;
        if c.is_ascii_whitespace() {
            take(src, usize::MAX, &mut read, &mut |_, c| {
                c.is_ascii_whitespace()
            });
            continue;
        }
        if c != b'%' || at(i) == b'%' {
            i += (c == b'%') as usize;
            match src.get() {
                Some(g) if g == c => read += 1,
                Some(g) => {
                    src.unget(g);
                    return done;
                }
                None => return if done == 0 { -1 } else { done },
            }
            continue;
        }
        let skip = at(i) == b'*';
        i += skip as usize;
        let mut most = 0usize;
        while at(i).is_ascii_digit() {
            most = most * 10 + (at(i) - b'0') as usize;
            i += 1;
        }
        let mut size = 4;
        loop {
            match at(i) {
                b'h' => size /= 2,
                b'l' if size == 8 || at(i + 1) == b'l' => size = 8,
                b'l' => size = 5,
                b'j' | b'z' | b't' | b'L' => size = 8,
                b'I' => {
                    size = 8;
                    i += if at(i + 1) == b'6' { 2 } else { 0 };
                }
                _ => break,
            }
            i += 1;
        }
        let kind = at(i);
        i += 1;
        if !matches!(kind, b'c' | b'[' | b'n') {
            take(src, usize::MAX, &mut read, &mut |_, c| {
                c.is_ascii_whitespace()
            });
        }
        let room = if most == 0 { usize::MAX } else { most };
        let v = match kind {
            b'n' => {
                *(a.next() as *mut i32) = read;
                continue;
            }
            b's' => take(src, room, &mut read, &mut |_, c| !c.is_ascii_whitespace()),
            b'c' => take(src, most.max(1), &mut read, &mut |_, _| true),
            b'[' => {
                let not = at(i) == b'^';
                i += not as usize;
                let from = i;
                i += 1;
                while i < f.len() && f[i] != b']' {
                    i += 1;
                }
                let set = &f[from..i.min(f.len())];
                i += 1;
                let has = |c: u8| {
                    set.contains(&c)
                        || set
                            .windows(3)
                            .any(|w| w[1] == b'-' && (w[0]..=w[2]).contains(&c))
                };
                take(src, room, &mut read, &mut |_, c| has(c) != not)
            }
            b'f' | b'e' | b'g' | b'E' | b'G' | b'a' => {
                take(src, room, &mut read, &mut |v, c| match c {
                    b'0'..=b'9' => true,
                    b'+' | b'-' => v.is_empty() || matches!(v.last(), Some(b'e' | b'E')),
                    b'.' => !v.contains(&b'.') && !v.contains(&b'e'),
                    b'e' | b'E' => !v.is_empty() && !v.contains(&b'e') && !v.contains(&b'E'),
                    _ => false,
                })
            }
            _ => {
                let hex = matches!(kind, b'x' | b'X' | b'p');
                take(src, room, &mut read, &mut |v, c| match c {
                    b'+' | b'-' => v.is_empty(),
                    b'x' | b'X' if hex || kind == b'i' => v.ends_with(b"0") && v.len() < 3,
                    c if hex || kind == b'i' && v.len() > 1 => c.is_ascii_hexdigit(),
                    c => c.is_ascii_digit(),
                })
            }
        };
        if v.is_empty() {
            let end = src.get().map(|c| src.unget(c)).is_none();
            return if done == 0 && end { -1 } else { done };
        }
        if skip {
            continue;
        }
        let to = a.next();
        match kind {
            b's' | b'[' => {
                std::ptr::copy_nonoverlapping(v.as_ptr(), to as *mut u8, v.len());
                *((to as *mut u8).add(v.len())) = 0;
            }
            b'c' => std::ptr::copy_nonoverlapping(v.as_ptr(), to as *mut u8, v.len()),
            b'f' | b'e' | b'g' | b'E' | b'G' | b'a' => {
                let t = String::from_utf8_lossy(&v);
                let Ok(x) = t.trim_start_matches('+').parse::<f64>() else {
                    return done;
                };
                if size == 4 {
                    *(to as *mut f32) = x as f32;
                } else {
                    *(to as *mut f64) = x;
                }
            }
            _ => {
                let base = match kind {
                    b'x' | b'X' | b'p' => 16,
                    b'o' => 8,
                    b'i' => 0,
                    _ => 10,
                };
                let (x, used) = integer(&v, base);
                if used == 0 {
                    return done;
                }
                match size {
                    1 => *(to as *mut u8) = x as u8,
                    2 => *(to as *mut u16) = x as u16,
                    8 => *(to as *mut u64) = x as u64,
                    _ if kind == b'p' => *(to as *mut u64) = x as u64,
                    _ => *(to as *mut u32) = x as u32,
                }
            }
        }
        done += 1;
    }
    done
}

/// Reads a whole number as strtol does; and how many bytes it took.
pub fn integer(s: &[u8], base: u32) -> (i128, usize) {
    let mut i = s.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let neg = s.get(i) == Some(&b'-');
    i += matches!(s.get(i), Some(b'-' | b'+')) as usize;
    let mut base = base;
    let hex = s.get(i) == Some(&b'0')
        && matches!(s.get(i + 1), Some(b'x' | b'X'))
        && s.get(i + 2).is_some_and(|c| c.is_ascii_hexdigit());
    if hex && (base == 0 || base == 16) {
        i += 2;
        base = 16;
    } else if base == 0 {
        base = if s.get(i) == Some(&b'0') { 8 } else { 10 };
    }
    let from = i;
    let mut v = 0i128;
    while let Some(d) = s
        .get(i)
        .and_then(|&c| (c as char).to_digit(base.clamp(2, 36)))
    {
        v = (v * base as i128 + d as i128).min(1 << 100);
        i += 1;
    }
    if i == from {
        return (0, 0);
    }
    (if neg { -v } else { v }, i)
}

/// Reads a number as strtod does; and how many bytes it took.
pub fn real(s: &[u8]) -> (f64, usize) {
    let start = s.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let mut end = start;
    let (mut best, mut v) = (0, 0.0);
    while end < s.len() && (s[end].is_ascii_alphanumeric() || b"+-.".contains(&s[end])) {
        end += 1;
        let t = std::str::from_utf8(&s[start..end]).unwrap_or("");
        if let Ok(x) = t.parse::<f64>() {
            (best, v) = (end, x);
        }
        if end - start > 400 {
            break;
        }
    }
    (v, best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let t = |f: &str, a: &[u64]| unsafe {
            let f: Vec<u8> = f.bytes().chain([0]).collect();
            String::from_utf8(format8(f.as_ptr(), &mut Args(a.as_ptr()))).unwrap()
        };
        let d = |v: f64| v.to_bits();
        assert_eq!(
            t("%d|%5d|%-5d|%05d", &[u64::MAX, 42, 42, 42]),
            "-1|   42|42   |00042"
        );
        assert_eq!(
            t("%x %#X %o %I64u", &[255, 255, 8, u64::MAX]),
            "ff 0XFF 10 18446744073709551615"
        );
        assert_eq!(
            t(
                "%.3f %e %g %g",
                &[d(3.24159), d(12345.678), d(0.0001), d(1e20)]
            ),
            "3.242 1.234568e+04 0.0001 1e+20"
        );
        assert_eq!(
            t(
                "%+.1f|%8.2f|%-8.2f|%08.2f",
                &[d(1.25), d(-2.5), d(2.5), d(-2.5)]
            ),
            "+1.2|   -2.50|2.50    |-0002.50"
        );
        assert_eq!(
            t("%c%%%.2s|%*d", &[65, c"hello".as_ptr() as u64, 4, 7]),
            "A%he|   7"
        );
        assert_eq!(
            t("%g %G %g", &[d(100000.0), d(1e-10), d(0.5)]),
            "100000 1E-10 0.5"
        );
    }

    #[test]
    fn scans() {
        let (mut n, mut x, mut s) = (0i32, 0f64, [0u8; 8]);
        let a = [&raw mut n as u64, &raw mut x as u64, s.as_mut_ptr() as u64];
        let mut src = (&b" 42 -1.5e1 word!"[..], 0);
        let got = unsafe { scan(&mut src, b"%d %lf %4s", &mut Args(a.as_ptr())) };
        assert_eq!((got, n, x, &s[..5]), (3, 42, -15.0, &b"word\0"[..]));
        assert_eq!(integer(b"0x1Fz", 0), (31, 4));
        assert_eq!(real(b" 2.5e3x"), (2500.0, 6));
    }
}
