//! Sockets: ws2_32, over Linux's. A SOCKET is a handle like any file's.

use super::sync::{FileObject, Object, file, handle};
use super::*;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::{Arc, Mutex};

const BAD: u64 = u64::MAX;

fn error() -> i32 {
    set_error(match std::io::Error::last_os_error().raw_os_error() {
        Some(4) => 10004,
        Some(9 | 88) => 10038,
        Some(11 | 115) => 10035,
        Some(13 | 1) => 10013,
        Some(22) => 10022,
        Some(32 | 108) => 10058,
        Some(e @ 90..=99) => 10000 + e as u32 - 50,
        Some(e @ 100..=107) => 10000 + e as u32 - 50,
        Some(110) => 10060,
        Some(111) => 10061,
        Some(113) => 10065,
        Some(114) => 10037,
        _ => 10050,
    });
    -1
}

fn answer(r: i64) -> i32 {
    if r < 0 { error() } else { r as i32 }
}

fn fd(s: u64) -> i64 {
    match file(s) {
        Some(f) => f.file.as_raw_fd() as i64,
        None => -1,
    }
}

fn give(fd: i64) -> u64 {
    if fd < 0 {
        error();
        return BAD;
    }
    handle(Object::File(Arc::new(FileObject {
        file: unsafe { File::from_raw_fd(fd as i32) },
        path: PathBuf::new(),
        delete: Mutex::new(false),
        append: false,
    })))
}

/// IPv6's number is the one address family that differs.
fn family(f: u16, to_linux: bool) -> u16 {
    match (f, to_linux) {
        (23, true) => 10,
        (10, false) => 23,
        (f, _) => f,
    }
}

/// A socket address with Linux's family number.
unsafe fn address(p: *const u8, n: i32) -> [u8; 128] {
    let mut a = [0; 128];
    std::ptr::copy_nonoverlapping(p, a.as_mut_ptr(), n.clamp(0, 128) as usize);
    let f = family(u16::from_le_bytes([a[0], a[1]]), true);
    a[..2].copy_from_slice(&f.to_le_bytes());
    a
}

unsafe fn named(p: *mut u16) {
    if !p.is_null() {
        *p = family(*p, false);
    }
}

/// Windows' level and option as Linux's.
fn option(level: i32, name: i32) -> Option<(i64, i64)> {
    Some(match (level as u32, name) {
        (0xffff, n) => (
            1,
            match n {
                4 | -5 => 2, // SO_REUSEADDR
                8 => 9,
                0x20 => 6,
                0x80 => 13,
                0x1001 => 7,
                0x1002 => 8,
                0x1005 => 21,
                0x1006 => 20,
                0x1007 => 4,
                0x1008 => 3,
                _ => return None,
            },
        ),
        (6, 1) => (6, 1),
        (6, 3) => (6, 4),
        (6, 16) => (6, 6),
        (6, 17) => (6, 5),
        (0, 4) => (0, 2),
        (0, 10) => (0, 33),
        (41, 27) => (41, 26),
        (41, 4) => (41, 16),
        _ => return None,
    })
}

/// Milliseconds as `struct timeval`, for the two timeouts.
unsafe fn milliseconds(p: *const u8) -> [i64; 2] {
    let ms = (p as *const u32).read_unaligned() as i64;
    [ms / 1000, ms % 1000 * 1000]
}

/// One of select's sets: a count, then handles.
unsafe fn members(p: *mut u64) -> Vec<u64> {
    if p.is_null() {
        return Vec::new();
    }
    let n = (*(p as *const u32)).min(64) as usize;
    (0..n).map(|i| *p.add(1 + i)).collect()
}

fn look_up(name: &str, port: u16, f: i32, passive: bool) -> Option<Vec<std::net::SocketAddr>> {
    use std::net::ToSocketAddrs;
    let host = match name {
        "" if passive => "0.0.0.0",
        "" => "127.0.0.1",
        n => n,
    };
    let all = (host, port).to_socket_addrs().ok()?;
    let fits = |a: &std::net::SocketAddr| f == 0 || (f == 2) == a.is_ipv4();
    let mut v: Vec<_> = all.filter(fits).collect();
    v.dedup();
    (!v.is_empty()).then_some(v)
}

fn raw(a: &std::net::SocketAddr) -> Vec<u8> {
    let port = a.port().to_be_bytes();
    match a {
        std::net::SocketAddr::V4(a) => [&[2, 0], &port[..], &a.ip().octets(), &[0; 8]].concat(),
        std::net::SocketAddr::V6(a) => [
            &[23, 0],
            &port[..],
            &[0; 4],
            &a.ip().octets(),
            &a.scope_id().to_le_bytes(),
        ]
        .concat(),
    }
}

/// `struct addrinfo`s, in one piece of memory.
unsafe fn give_found(v: &[std::net::SocketAddr], kind: i32, proto: i32) -> u64 {
    let p = kernel::heap(0, v.len() * 80, true);
    for (i, a) in v.iter().enumerate() {
        let at = p + 80 * i as u64;
        let b = raw(a);
        std::ptr::copy_nonoverlapping(b.as_ptr(), (at + 48) as *mut u8, b.len());
        *(at as *mut [i32; 4]) = [0, b[0] as i32, if kind == 0 { 1 } else { kind }, proto];
        let q = at as *mut u64;
        (*q.add(2), *q.add(4)) = (b.len() as u64, at + 48);
        *q.add(5) = if i + 1 < v.len() { at + 80 } else { 0 };
    }
    p
}

unsafe fn found(host: String, service: String, hints: *const i32, to: *mut u64) -> i32 {
    let h = if hints.is_null() {
        [0; 4]
    } else {
        *(hints as *const [i32; 4])
    };
    let port = match service.as_str() {
        "" => 0,
        "http" => 80,
        "https" => 443,
        s => match s.parse() {
            Ok(p) => p,
            Err(_) => return 10109,
        },
    };
    match look_up(&host, port, h[1], h[0] & 1 != 0) {
        Some(v) => {
            *to = give_found(&v, h[2], h[3]);
            0
        }
        None => 11001,
    }
}

/// WSABUFs (a length, then a pointer) as Linux's iovecs.
unsafe fn buffers(p: *const u64, n: u32) -> Vec<[u64; 2]> {
    (0..n as usize)
        .map(|i| [*p.add(2 * i + 1), *p.add(2 * i) as u32 as u64])
        .collect()
}

api! { table;
    fn WSAStartup(v: u16, to: *mut u8) -> i32 {
        std::ptr::write_bytes(to, 0, 408);
        *(to as *mut [u16; 2]) = [v, 0x202];
        0
    }
    fn WSACleanup() -> i32 { 0 }
    fn WSAGetLastError() -> i32 { last_error() as i32 }
    fn WSASetLastError(e: u32) { set_error(e) }
    fn socket(f: i32, kind: i32, proto: i32) -> u64 {
        give(syscall(41, family(f as u16, true) as i64, (kind | 0x80000) as i64, proto as i64))
    }
    fn WSASocketW(f: i32, kind: i32, proto: i32, _i: u64, _g: u32, _o: u32) -> u64 { socket(f, kind, proto) }
    fn WSASocketA(f: i32, kind: i32, proto: i32, _i: u64, _g: u32, _o: u32) -> u64 { socket(f, kind, proto) }
    fn closesocket(s: u64) -> i32 { if sync::close(s) { 0 } else { set_error(10038); -1 } }
    fn bind(s: u64, p: *const u8, n: i32) -> i32 {
        let a = address(p, n);
        answer(syscall(49, fd(s), a.as_ptr(), n as i64))
    }
    fn connect(s: u64, p: *const u8, n: i32) -> i32 {
        let a = address(p, n);
        answer(syscall(42, fd(s), a.as_ptr(), n as i64))
    }
    fn listen(s: u64, n: i32) -> i32 { answer(syscall(50, fd(s), n.min(4096) as i64)) }
    fn accept(s: u64, p: *mut u16, n: *mut i32) -> u64 {
        let r = syscall(288, fd(s), p, n, 0x80000i64);
        if r >= 0 {
            named(p);
        }
        give(r)
    }
    fn getsockname(s: u64, p: *mut u16, n: *mut i32) -> i32 {
        let r = syscall(51, fd(s), p, n);
        named(p);
        answer(r)
    }
    fn getpeername(s: u64, p: *mut u16, n: *mut i32) -> i32 {
        let r = syscall(52, fd(s), p, n);
        named(p);
        answer(r)
    }
    fn send(s: u64, p: *const u8, n: i32, f: i32) -> i32 { answer(syscall(44, fd(s), p, n as i64, (f & 5 | 0x4000) as i64, 0i64, 0i64)) }
    fn recv(s: u64, p: *mut u8, n: i32, f: i32) -> i32 {
        let all = if f & 8 != 0 { 0x100 } else { 0 };
        answer(syscall(45, fd(s), p, n as i64, (f & 3 | all) as i64, 0i64, 0i64))
    }
    fn sendto(s: u64, p: *const u8, n: i32, f: i32, to: *const u8, len: i32) -> i32 {
        if to.is_null() {
            return send(s, p, n, f);
        }
        let a = address(to, len);
        answer(syscall(44, fd(s), p, n as i64, (f & 5 | 0x4000) as i64, a.as_ptr(), len as i64))
    }
    fn recvfrom(s: u64, p: *mut u8, n: i32, f: i32, from: *mut u16, len: *mut i32) -> i32 {
        let r = syscall(45, fd(s), p, n as i64, (f & 3) as i64, from, len);
        if r >= 0 {
            named(from);
        }
        answer(r)
    }
    fn WSASend(s: u64, b: *const u64, n: u32, put: *mut u32, _f: u32, _o: u64, _c: u64) -> i32 {
        let v = buffers(b, n);
        let r = answer(syscall(20, fd(s), v.as_ptr(), n as i64));
        if r < 0 {
            return -1;
        }
        if !put.is_null() {
            *put = r as u32;
        }
        0
    }
    fn WSARecv(s: u64, b: *const u64, n: u32, got: *mut u32, _f: u64, _o: u64, _c: u64) -> i32 {
        let v = buffers(b, n);
        let r = answer(syscall(19, fd(s), v.as_ptr(), n as i64));
        if r < 0 {
            return -1;
        }
        if !got.is_null() {
            *got = r as u32;
        }
        0
    }
    fn shutdown(s: u64, how: i32) -> i32 { answer(syscall(48, fd(s), how as i64)) }
    fn setsockopt(s: u64, level: i32, name: i32, p: *const u8, n: i32) -> i32 {
        let Some((l, o)) = option(level, name) else { return 0 };
        if l == 1 && (o == 20 || o == 21) {
            let t = milliseconds(p);
            return answer(syscall(54, fd(s), l, o, t.as_ptr(), 16i64));
        }
        if n < 4 {
            let v = *p as i32;
            return answer(syscall(54, fd(s), l, o, &raw const v, 4i64));
        }
        answer(syscall(54, fd(s), l, o, p, n as i64))
    }
    fn getsockopt(s: u64, level: i32, name: i32, p: *mut u8, n: *mut i32) -> i32 {
        let Some((l, o)) = option(level, name) else { set_error(10042); return -1 };
        let r = answer(syscall(55, fd(s), l, o, p, n));
        if (l, o) == (1, 4) && r == 0 && *(p as *const i32) != 0 {
            // SO_ERROR: an error's own number.
            let old = last_error();
            *(p as *mut i32) = match *(p as *const i32) { 111 => 10061, 110 => 10060, e => 10000 + e - 50 };
            set_error(old);
        }
        r
    }
    fn ioctlsocket(s: u64, what: i32, p: *mut u32) -> i32 {
        match what as u32 {
            0x8004_667e => answer(syscall(16, fd(s), 0x5421i64, p)), // FIONBIO
            0x4004_667f => answer(syscall(16, fd(s), 0x541bi64, p)), // FIONREAD
            _ => { set_error(10022); -1 }
        }
    }
    fn WSAIoctl(_s: u64, _c: u32, _i: u64, _n: u32, _o: u64, _m: u32, _r: u64, _v: u64, _f: u64) -> i32 { set_error(10045); -1 }
    fn WSAEnumProtocolsW(_p: u64, _b: u64, n: *mut u32) -> i32 { *n = 0; 0 }
    fn WSAEnumProtocolsA(_p: u64, _b: u64, n: *mut u32) -> i32 { *n = 0; 0 }
    fn select(_n: i32, r: *mut u64, w: *mut u64, e: *mut u64, t: *const [i32; 2]) -> i32 {
        let sets = [(r, 1i16), (w, 4), (e, 2)];
        let mut polls: Vec<(i32, i16, i16)> = Vec::new();
        let lists = sets.map(|(p, _)| members(p));
        for (l, (_, ev)) in lists.iter().zip(sets) {
            polls.extend(l.iter().map(|&s| (fd(s) as i32, ev, 0)));
        }
        let mut raw: Vec<u64> = polls.iter().map(|p| p.0 as u32 as u64 | (p.1 as u64) << 32).collect();
        let ms = if t.is_null() { -1 } else { (*t)[0] as i64 * 1000 + (*t)[1] as i64 / 1000 };
        if syscall(7, raw.as_mut_ptr(), raw.len() as i64, ms) < 0 {
            return error();
        }
        let mut at = 0;
        let mut total = 0;
        for (l, (p, ev)) in lists.iter().zip(sets) {
            let mut n = 0;
            for &s in l {
                let got = (raw[at] >> 48) as i16;
                at += 1;
                if got & (ev | 0x18) != 0 && (ev != 2 || got & 0xa != 0) {
                    n += 1;
                    *p.add(n) = s;
                }
            }
            if !p.is_null() {
                *(p as *mut u32) = n as u32;
            }
            total += n as i32;
        }
        total
    }
    fn __WSAFDIsSet(s: u64, p: *mut u64) -> i32 { members(p).contains(&s) as i32 }
    fn WSAPoll(p: *mut u64, n: u32, ms: i32) -> i32 {
        // {SOCKET, events, revents}: 16 bytes each.
        let mut raw: Vec<u64> = (0..n as usize).map(|i| {
            let e = *p.add(2 * i + 1) as u16;
            let ev = (if e & 0x100 != 0 { 1 } else { 0 }) | (if e & 0x10 != 0 { 4 } else { 0 });
            fd(*p.add(2 * i)) as u32 as u64 | ev << 32
        }).collect();
        let r = syscall(7, raw.as_mut_ptr(), n as i64, ms as i64);
        for (i, v) in raw.iter().enumerate() {
            let got = (v >> 48) as u16;
            let mut e = 0u16;
            for (l, w) in [(1, 0x100), (4, 0x10), (8, 1), (0x10, 2)] {
                if got & l != 0 {
                    e |= w;
                }
            }
            *(p.add(2 * i + 1) as *mut u16).add(1) = e;
        }
        answer(r)
    }
    fn getaddrinfo(h: *const u8, s: *const u8, hints: *const i32, to: *mut u64) -> i32 { found(narrow(h), narrow(s), hints, to) }
    fn GetAddrInfoW(h: *const u16, s: *const u16, hints: *const i32, to: *mut u64) -> i32 { found(wide(h), wide(s), hints, to) }
    fn freeaddrinfo(p: u64) { kernel::heap_free(p) }
    fn FreeAddrInfoW(p: u64) { kernel::heap_free(p) }
    fn gethostname(to: *mut u8, n: i32) -> i32 {
        let s = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        put_bytes(s.trim().as_bytes(), to, n as usize);
        0
    }
    fn gethostbyname(n: *const u8) -> u64 {
        let Some(v) = look_up(&narrow(n), 0, 2, false) else { set_error(11001); return 0 };
        let std::net::SocketAddr::V4(a) = v[0] else { return 0 };
        // hostent, a list of one address, no aliases, and the address.
        let m = Box::leak(Box::new([0u64; 8]));
        let at = m.as_ptr() as u64;
        *m = [n as u64, at + 48, 2 | 4 << 16, at + 32, at + 56, 0, 0, u32::from_le_bytes(a.ip().octets()) as u64];
        at
    }
    fn htons(v: u16) -> u16 { v.to_be() }
    fn ntohs(v: u16) -> u16 { v.to_be() }
    fn htonl(v: u32) -> u32 { v.to_be() }
    fn ntohl(v: u32) -> u32 { v.to_be() }
    fn inet_addr(p: *const u8) -> u32 {
        narrow(p).parse::<std::net::Ipv4Addr>().map_or(u32::MAX, |a| u32::from_le_bytes(a.octets()))
    }
    fn inet_ntoa(a: u32) -> *const u8 {
        thread_local!(static T: Cell<[u8; 16]> = const { Cell::new([0; 16]) });
        let s = std::net::Ipv4Addr::from(a.to_le_bytes()).to_string();
        T.with(|t| {
            put_bytes(s.as_bytes(), t.as_ptr() as *mut u8, 16);
            t.as_ptr() as *const u8
        })
    }
    fn inet_ntop(f: i32, p: *const u8, to: *mut u8, n: usize) -> *mut u8 {
        let s = if f == 2 {
            std::net::Ipv4Addr::from(*(p as *const [u8; 4])).to_string()
        } else {
            std::net::Ipv6Addr::from(*(p as *const [u8; 16])).to_string()
        };
        put_bytes(s.as_bytes(), to, n);
        to
    }
    fn inet_pton(f: i32, p: *const u8, to: *mut u8) -> i32 {
        let s = narrow(p);
        if f == 2 {
            let Ok(a) = s.parse::<std::net::Ipv4Addr>() else { return 0 };
            *(to as *mut [u8; 4]) = a.octets();
        } else {
            let Ok(a) = s.parse::<std::net::Ipv6Addr>() else { return 0 };
            *(to as *mut [u8; 16]) = a.octets();
        }
        1
    }
}
