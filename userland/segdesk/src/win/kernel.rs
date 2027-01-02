//! kernel32 and its like: files, memory, processes, time, the console.

use super::pe;
use super::sync::{self, FileObject, Object, State, Waitable, handle, lock};
use super::*;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::fs::{File, Metadata};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// The one heap: the C library's.
pub const HEAP: u64 = 0x5e60_0000;

unsafe extern "C" {
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(p: *mut c_void);
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn malloc_usable_size(p: *mut u8) -> usize;
    fn isatty(fd: i32) -> i32;
    fn ioctl(fd: i32, req: u64, p: *mut c_void) -> i32;
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Tm {
    pub f: [i32; 9],
    pub off: i64,
    pub zone: u64,
}

/// `t` as local time.
pub fn local(t: i64) -> Tm {
    let at = t + crate::theme::offset() * 60;
    civil(at)
}

/// The date and time `t` seconds after 1970 began.
pub fn civil(t: i64) -> Tm {
    let (days, s) = (t.div_euclid(86400), t.rem_euclid(86400) as i32);
    let (y, m, d) = date(days);
    let first = days_to(y, 1, 1);
    Tm {
        f: [
            s % 60,
            s / 60 % 60,
            s / 3600,
            d as i32,
            m as i32 - 1,
            y as i32 - 1900,
            (days + 4).rem_euclid(7) as i32,
            (days - first) as i32,
            0,
        ],
        ..Tm::default()
    }
}

fn date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        yoe + era * 400 + (m <= 2) as i64,
        m,
        doy - (153 * mp + 2) / 5 + 1,
    )
}

pub fn days_to(y: i64, m: i64, d: i64) -> i64 {
    let y = y - (m <= 2) as i64;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Seconds from 1601 to 1970.
const EPOCH: i64 = 11_644_473_600;

pub fn file_time(t: SystemTime) -> u64 {
    let d = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() + EPOCH as u64) * 10_000_000 + d.subsec_nanos() as u64 / 100
}

fn unix_time(s: i64, ns: i64) -> u64 {
    ((s + EPOCH) * 10_000_000 + ns / 100).max(0) as u64
}

/// SYSTEMTIME of a file time.
fn system_time(t: u64) -> [u16; 8] {
    let c = civil((t / 10_000_000) as i64 - EPOCH).f;
    [
        (c[5] + 1900) as u16,
        c[4] as u16 + 1,
        c[6] as u16,
        c[3] as u16,
        c[2] as u16,
        c[1] as u16,
        c[0] as u16,
        (t / 10_000 % 1000) as u16,
    ]
}

fn zone() -> i64 {
    crate::theme::offset() * 60 * 10_000_000
}

fn now() -> u64 {
    file_time(SystemTime::now())
}

/// Nanoseconds since the machine started, about.
fn ticks() -> u64 {
    static START: OnceLock<(Instant, u64)> = OnceLock::new();
    let (at, up) = START.get_or_init(|| {
        let s = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
        let up = s.split(' ').next().and_then(|s| s.parse::<f64>().ok());
        (Instant::now(), (up.unwrap_or(1.0) * 1e9) as u64)
    });
    up + at.elapsed().as_nanos() as u64
}

/// Time since the start of the machine, and the time: in 100 ns.
pub fn times() -> (u64, u64) {
    (ticks() / 100, now())
}

/// A file FindFirstFile found.
#[derive(Clone)]
pub struct Found {
    name: String,
    meta: Metadata,
}

fn attributes(m: &Metadata, name: &str) -> u32 {
    let mut a = 0;
    if m.is_dir() {
        a |= 0x10;
    }
    if m.mode() & 0o222 == 0 {
        a |= 1;
    }
    if m.file_type().is_symlink() {
        a |= 0x400;
    }
    if name.starts_with('.') && name != "." && name != ".." {
        a |= 2;
    }
    if a & 0x10 == 0 {
        a |= 0x20;
    }
    a
}

pub fn matches(pattern: &str, name: &str) -> bool {
    let low = |s: &str| s.to_lowercase().chars().collect::<Vec<_>>();
    fits(&low(pattern), &low(name))
}

/// Whether `name` fits a pattern of `*` and `?`, capitals aside.
fn fits(pattern: &[char], name: &[char]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            fits(&pattern[1..], name) || !name.is_empty() && fits(pattern, &name[1..])
        }
        (Some('?'), Some(_)) => fits(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) => {
            p.to_lowercase().eq(n.to_lowercase()) && fits(&pattern[1..], &name[1..])
        }
        _ => false,
    }
}

fn find(pattern: &str) -> Option<VecDeque<Found>> {
    let (dir, name) = match pattern.rfind(['\\', '/', ':']) {
        Some(i) => pattern.split_at(i + 1),
        None => (".", pattern),
    };
    let mut list = VecDeque::new();
    if !name.contains(['*', '?']) {
        let p = to_path(pattern);
        let meta = p.symlink_metadata().map_err(fail).ok()?;
        let name = p.file_name()?.to_string_lossy().into_owned();
        list.push_back(Found { name, meta });
        return Some(list);
    }
    let dir = to_path(dir);
    // `*.*` means every file, with a dot in its name or without.
    let p: Vec<char> = if name == "*.*" { "*" } else { name }.chars().collect();
    let mut add = |name: String, path: PathBuf| {
        let c: Vec<char> = name.chars().collect();
        if fits(&p, &c)
            && let Ok(meta) = path.symlink_metadata()
        {
            list.push_back(Found { name, meta });
        }
    };
    add(".".into(), dir.clone());
    add("..".into(), dir.join(".."));
    let entries = std::fs::read_dir(&dir).map_err(fail).ok()?;
    let mut all: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
    all.sort();
    for n in all {
        add(n.to_string_lossy().into_owned(), dir.join(&n));
    }
    if list.is_empty() {
        set_error(2);
        return None;
    }
    Some(list)
}

/// WIN32_FIND_DATA, in either kind of text.
unsafe fn give_found(f: &Found, to: *mut u8, wide: bool) {
    std::ptr::write_bytes(to, 0, if wide { 592 } else { 320 });
    stat_head(&f.meta, &f.name, to);
    *(to.add(28) as *mut u32) = (f.meta.len() >> 32) as u32;
    *(to.add(32) as *mut u32) = f.meta.len() as u32;
    if wide {
        cut_wide(&f.name, to.add(44) as _, 260);
    } else {
        let n = f.name.as_bytes();
        put_bytes(&n[..n.len().min(259)], to.add(44), 260);
    }
}

/// Attributes and the three times, as many structures begin.
unsafe fn stat_head(m: &Metadata, name: &str, to: *mut u8) {
    let t = to as *mut u32;
    *t = attributes(m, name);
    for (i, (s, ns)) in [
        (m.ctime(), m.ctime_nsec()),
        (m.atime(), m.atime_nsec()),
        (m.mtime(), m.mtime_nsec()),
    ]
    .into_iter()
    .enumerate()
    {
        (t.add(1 + 2 * i) as *mut u64).write_unaligned(unix_time(s, ns));
    }
}

const BAD: u64 = u64::MAX;

fn open(name: &str, access: u32, how: u32, flags: u32) -> u64 {
    let path = to_path(name);
    let read = access & 0x8000_0000 != 0 || access & 0x1000_0000 != 0 || access & 1 != 0;
    let append = access & 6 == 4 && access & 0x5000_0000 == 0;
    let write = access & 0x5000_0000 != 0 || access & 6 != 0;
    let had = path.metadata();
    let mut o = File::options();
    let dir = had.as_ref().is_ok_and(|m| m.is_dir());
    if dir {
        if flags & 0x0200_0000 == 0 {
            set_error(5);
            return BAD;
        }
        o.read(true);
    } else {
        // Asked for neither: only what kind of file it is.
        o.read(read || !write).write(write);
        match how {
            1 => _ = o.write(true).create_new(true),
            2 => _ = o.write(true).create(true).truncate(true),
            4 => _ = o.write(write).create(write),
            5 => _ = o.write(true).truncate(true),
            _ => {}
        }
        if how == 4 && !write && had.is_err() {
            _ = File::create(&path);
        }
    }
    if flags & 0x0020_0000 != 0 && path.is_symlink() {
        // The link itself.
        o.custom_flags(0x20_0000 | 0x2_0000); // O_PATH | O_NOFOLLOW
    }
    let r = o.open(&path);
    // Only what it is was asked of a file nobody may read.
    let r = match r {
        Err(e) if !read && !write && e.raw_os_error() == Some(13) => {
            o.custom_flags(0x20_0000).open(&path)
        }
        r => r,
    };
    let file = match r {
        Ok(f) => f,
        Err(e) => {
            fail(e);
            if last_error() == 183 {
                set_error(80);
            }
            return BAD;
        }
    };
    set_error(if matches!(how, 2 | 4) && had.is_ok() {
        183
    } else {
        0
    });
    handle(Object::File(Arc::new(FileObject {
        file,
        path: std::path::absolute(&path).unwrap_or(path),
        delete: Mutex::new(flags & 0x0400_0000 != 0),
        append,
    })))
}

/// The three standard handles; 0 is not made yet.
static STANDARD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn standard(i: usize) -> u64 {
    let h = STANDARD[i].load(Acquire);
    if h != 0 {
        return h;
    }
    let file = unsafe {
        let fd = syscall(32, i as i64); // dup
        if fd < 0 {
            return 0;
        }
        File::from_raw_fd(fd as i32)
    };
    let new = handle(Object::File(Arc::new(FileObject {
        file,
        path: PathBuf::new(),
        delete: Mutex::new(false),
        append: true,
    })));
    match STANDARD[i].compare_exchange(0, new, AcqRel, Acquire) {
        Ok(_) => new,
        Err(h) => h,
    }
}

thread_local! {
    static LAST_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Pipes of which only one end was opened yet: the other one.
static OTHER_ENDS: Mutex<BTreeMap<u64, File>> = Mutex::new(BTreeMap::new());

/// A handle to a pipe's end.
fn nameless(file: File) -> u64 {
    handle(Object::File(Arc::new(FileObject {
        file,
        path: PathBuf::new(),
        delete: Mutex::new(false),
        append: false,
    })))
}

const PENDING: u64 = 0x103;

/// Where OVERLAPPED says to read or write.
unsafe fn place(o: *const u8) -> Option<u64> {
    (!o.is_null()).then(|| (o.add(16) as *const u64).read_unaligned())
}

unsafe fn finished(o: *mut u8, n: usize) {
    if !o.is_null() {
        *(o.add(8) as *mut u64) = n as u64;
        tell(o, 0);
    }
}

/// Says in OVERLAPPED how it ended, and wakes who waits for that.
unsafe fn tell(o: *mut u8, status: u64) {
    AtomicU64::from_ptr(o as *mut u64).store(status, Release);
    let event = *(o.add(24) as *const u64) & !1;
    if event != 0 {
        sync::SetEvent(event);
    }
}

/// Whether a read from a pipe would wait now.
fn empty_pipe(f: &sync::FileObject) -> bool {
    let mut p = [f.file.as_raw_fd() as u32 as u64 | 1 << 32];
    let r = unsafe { syscall(7, p.as_mut_ptr(), 1i64, 0i64) };
    f.path.as_os_str().is_empty() && r == 0
}

unsafe fn read_file(h: u64, p: *mut u8, n: u32, got: *mut u32, o: *mut u8) -> Bool {
    if !got.is_null() {
        *got = 0;
    }
    let Some(f) = sync::file(h) else { return 0 };
    if !o.is_null() && empty_pipe(&f) {
        // Goes on without the program, which asks for the end later.
        *(o as *mut u64) = PENDING;
        let (o, p) = (o as u64, p as u64);
        std::thread::spawn(move || {
            let r = (&f.file).read(part_mut(p as _, n as usize));
            *((o + 8) as *mut u64) = *r.as_ref().unwrap_or(&0) as u64;
            tell(
                o as _,
                if r.is_ok_and(|n| n > 0) {
                    0
                } else {
                    0xc000_014b
                },
            );
        });
        set_error(997);
        return 0;
    }
    let b = part_mut(p, n as usize);
    let r = loop {
        let r = match place(o) {
            Some(at) if f.file.metadata().is_ok_and(|m| m.is_file()) => f.file.read_at(b, at),
            _ => (&f.file).read(b),
        };
        if !r
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::Interrupted)
        {
            break r;
        }
    };
    match r {
        Ok(k) => {
            LAST_READ.set(k as u64);
            if !got.is_null() {
                *got = k as u32;
            }
            finished(o, k);
            if k == 0 && n > 0 && !o.is_null() {
                set_error(38);
                return 0;
            }
            1
        }
        Err(e) => fail(e),
    }
}

unsafe fn write_file(h: u64, p: *const u8, n: u32, put: *mut u32, o: *mut u8) -> Bool {
    if !put.is_null() {
        *put = 0;
    }
    let Some(f) = sync::file(h) else { return 0 };
    if f.path.as_os_str().is_empty() {
        crt::flush_standard();
    }
    let b = part(p, n as usize);
    let r = match place(o) {
        Some(at) if at != u64::MAX && f.file.metadata().is_ok_and(|m| m.is_file()) => {
            f.file.write_all_at(b, at)
        }
        _ => {
            if f.append && !f.path.as_os_str().is_empty() {
                let _ = std::io::Seek::seek(&mut &f.file, std::io::SeekFrom::End(0));
            }
            (&f.file).write_all(b)
        }
    };
    match r {
        Ok(()) => {
            if !put.is_null() {
                *put = n;
            }
            finished(o, n as usize);
            1
        }
        Err(e) => fail(e),
    }
}

fn seek(h: u64, by: i64, how: u32) -> Option<u64> {
    use std::io::{Seek, SeekFrom::*};
    let f = sync::file(h)?;
    let to = match how {
        0 => Start(by.max(0) as u64),
        1 => Current(by),
        _ => End(by),
    };
    (&f.file).seek(to).map_err(fail).ok()
}

/// (from, to, protection) of the memory mapped around `at`, or the gap.
fn region(at: u64) -> (u64, u64, Option<u32>) {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut end = 0;
    for l in maps.lines() {
        let mut w = l.split_whitespace();
        let Some((a, b)) = w.next().and_then(|r| r.split_once('-')) else {
            continue;
        };
        let n = |s| u64::from_str_radix(s, 16).unwrap_or(0);
        let (a, b) = (n(a), n(b));
        if at < a {
            return (end, a, None);
        }
        if at < b {
            let p = w.next().unwrap_or("").as_bytes();
            let bits = (p[0] == b'r') as u32 | ((p[1] == b'w') as u32) << 1;
            return (a, b, Some(page(bits | ((p[2] == b'x') as u32) << 2)));
        }
        end = b;
    }
    (end, 0x7fff_ffff_0000, None)
}

/// Windows' name for Linux's protection bits, and back.
fn page(prot: u32) -> u32 {
    match prot {
        0 => 1,
        1 => 2,
        2 | 3 => 4,
        4 => 0x10,
        5 => 0x20,
        _ => 0x40,
    }
}

fn prot(page: u32) -> i32 {
    match page & 0xff {
        1 => 0,
        2 => 1,
        4 | 8 => 3,
        0x10 => 4,
        0x20 => 5,
        0x40 | 0x80 => 7,
        _ => 0,
    }
}

/// What VirtualAlloc gave out: address and size. `true`: a file's.
static GIVEN: Mutex<std::collections::BTreeMap<u64, (u64, bool)>> =
    Mutex::new(std::collections::BTreeMap::new());

unsafe fn allocate(at: u64, size: usize, kind: u32, p: u32) -> u64 {
    if size == 0 {
        set_error(87);
        return 0;
    }
    if kind & 0x80000 != 0 {
        return at; // MEM_RESET
    }
    let (from, end) = (at & !0xfff, (at + size as u64 + 0xfff) & !0xfff);
    if kind & 0x2000 == 0 && at != 0 {
        // Reserved before: now usable.
        if mprotect(from as _, (end - from) as usize, prot(p)) != 0 {
            set_error(487);
            return 0;
        }
        return from;
    }
    let commit = kind & 0x1000 != 0;
    let bits = if commit { prot(p) } else { 0 };
    let len = (end - from) as usize;
    match pe::reserve(at & !0xffff, len, bits) {
        Some(a) => {
            lock(&GIVEN).insert(a, (len as u64, false));
            a
        }
        None => {
            set_error(if at != 0 { 487 } else { 8 });
            0
        }
    }
}

fn environment() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    // What Windows programs look for, from what is here.
    for name in [
        "USERPROFILE",
        "TEMP",
        "TMP",
        "APPDATA",
        "LOCALAPPDATA",
        "USERNAME",
        "OS",
    ] {
        if !v.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
            && let Some(x) = variable(name)
        {
            v.push((name.into(), x));
        }
    }
    v
}

pub fn variable(name: &str) -> Option<String> {
    let have = std::env::vars_os()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.to_string_lossy().into_owned());
    let home = crate::ui::home();
    have.or_else(|| {
        Some(match name.to_ascii_uppercase().as_str() {
            "USERPROFILE" => from_path(&home),
            "TEMP" | "TMP" => from_path(&std::env::temp_dir()),
            "APPDATA" => from_path(&home.join(".config")),
            "LOCALAPPDATA" => from_path(&home.join(".local/share")),
            "USERNAME" => std::env::var("USER").unwrap_or("root".into()),
            "OS" => "Windows_NT".into(),
            "SYSTEMROOT" | "WINDIR" => r"C:\Windows".into(),
            _ => return None,
        })
    })
}

fn set_variable(name: &str, value: Option<String>) -> Bool {
    if name.is_empty() || name.contains('=') {
        set_error(87);
        return 0;
    }
    unsafe {
        match value {
            Some(v) => std::env::set_var(name, v),
            None => std::env::remove_var(name),
        }
    }
    1
}

/// The size of a terminal, in columns and rows.
fn window(fd: i32) -> Option<(i16, i16)> {
    let mut w = [0u16; 4];
    let ok = unsafe { ioctl(fd, 0x5413, w.as_mut_ptr() as _) } == 0;
    (ok && w[1] > 0).then_some((w[1] as i16, w[0] as i16))
}

fn terminal(h: u64) -> Option<i32> {
    let f = sync::file(h)?;
    let fd = f.file.as_raw_fd();
    if unsafe { isatty(fd) } == 1 {
        Some(fd)
    } else {
        set_error(6);
        None
    }
}

/// The console's modes programs set: kept and given back.
static MODES: [AtomicU64; 2] = [AtomicU64::new(0x1f7), AtomicU64::new(7)];

fn message(id: u32) -> String {
    let os = match id {
        0 => return "The operation completed successfully.".into(),
        2 => 2,
        3 => 20,
        5 => 13,
        6 => 9,
        8 => 12,
        32 => 16,
        87 => 22,
        109 => 32,
        112 => 28,
        145 => 39,
        80 | 183 => 17,
        1460 | 258 => 110,
        _ => return format!("Windows error {id}."),
    };
    let s = std::io::Error::from_raw_os_error(os).to_string();
    let s = s.split(" (os error").next().unwrap_or("");
    format!("{s}.")
}

/// Starts a program: a Windows one through this one, or one of SegOS's own.
unsafe fn create(app: String, line: String, dir: String, start: *const u8, out: *mut u64) -> Bool {
    use std::process::{Command, Stdio};
    let args = split_line(&line);
    let name = if app.is_empty() {
        args.first().cloned().unwrap_or_default()
    } else {
        app
    };
    let mut path = to_path(&name);
    if !path.is_file() {
        let exe = to_path(&format!("{name}.exe"));
        let beside = pe::program().path.with_file_name(&*exe);
        if let Some(p) = [exe, beside].into_iter().find(|p| p.is_file()) {
            path = p;
        } else if name.contains(['\\', '/']) {
            set_error(2);
            return 0;
        }
    }
    let windows = File::open(&path).is_ok_and(|f| {
        let mut b = [0; 2];
        f.read_exact_at(&mut b, 0).is_ok() && &b == b"MZ"
    });
    let mut c = if windows {
        let mut c = Command::new("/proc/self/exe");
        std::os::unix::process::CommandExt::arg0(&mut c, "segwin").arg(&path);
        c
    } else {
        Command::new(&path)
    };
    c.args(args.iter().skip(1));
    if !dir.is_empty() {
        c.current_dir(to_path(&dir));
    }
    if !start.is_null() && *(start.add(60) as *const u32) & 0x100 != 0 {
        // STARTF_USESTDHANDLES
        let io = |i: usize| match sync::object(*(start.add(80 + 8 * i) as *const u64)) {
            Some(Object::File(f)) => f.file.try_clone().map_or(Stdio::null(), Stdio::from),
            _ => Stdio::null(),
        };
        c.stdin(io(0)).stdout(io(1)).stderr(io(2));
    }
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let id = child.id();
    let w = Waitable::new(State::Ended(None), id);
    let end = w.clone();
    std::thread::spawn(move || {
        use std::os::unix::process::ExitStatusExt;
        let s = child.wait();
        let code = s.map_or(1, |s| s.code().or(s.signal()).unwrap_or(1));
        end.end(code as u32);
    });
    *out = handle(Object::Wait(w.clone()));
    *out.add(1) = handle(Object::Wait(w));
    *(out.add(2) as *mut [u32; 2]) = [id, id];
    1
}

unsafe fn full_path(name: &str, to: *mut u16, room: usize, part: *mut *mut u16) -> u32 {
    let name = if name.starts_with(r"\\?\") {
        name.to_string()
    } else {
        let p = std::path::absolute(to_path(name)).unwrap_or_default();
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::ParentDir => _ = out.pop(),
                c => out.push(c),
            }
        }
        let end = name.ends_with(['\\', '/']) && out.components().count() > 1;
        from_path(&out) + if end { "\\" } else { "" }
    };
    let n = put_wide(&name, to, room);
    if !part.is_null() && (n as usize) < room {
        let at = name.rfind('\\').map_or(0, |i| i + 1);
        let units = name[..at].encode_utf16().count();
        *part = if at < name.len() {
            to.add(units)
        } else {
            std::ptr::null_mut()
        };
    }
    n
}

fn information(f: &FileObject) -> Option<Metadata> {
    f.file.metadata().map_err(fail).ok()
}

/// Whether PE files, the only modules, hold `at`.
fn module(name: &str) -> u64 {
    if name.is_empty() {
        return pe::program().base;
    }
    let short = to_path(name)
        .file_name()
        .map_or(String::new(), |n| n.to_string_lossy().to_lowercase());
    if builtin(&short) {
        return pe::HERE;
    }
    match pe::loaded(&short) {
        Some(b) => b,
        None => {
            set_error(126);
            0
        }
    }
}

fn load(name: &str) -> u64 {
    pe::library(name, pe::program()).unwrap_or_else(|| {
        set_error(126);
        0
    })
}

fn module_path(m: u64) -> String {
    match pe::image_of(if m == 0 { pe::program().base } else { m }) {
        Some(i) => from_path(&i.path),
        None => r"C:\Windows\System32\kernel32.dll".into(),
    }
}

unsafe fn system_info(to: *mut u32) {
    let n = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::ptr::write_bytes(to, 0, 12);
    *to = 9;
    *to.add(1) = 4096;
    let q = to as *mut u64;
    (*q.add(1), *q.add(2)) = (0x10000, 0x7fff_fffe_ffff);
    *q.add(3) = u64::MAX >> (64 - n.min(64));
    (*to.add(8), *to.add(9), *to.add(10)) = (n as u32, 8664, 0x10000);
}

unsafe fn version(to: *mut u32) {
    (*to.add(1), *to.add(2), *to.add(3), *to.add(4)) = (10, 0, 19045, 2);
    *(to.add(5) as *mut u16) = 0;
}

const HANDLE_MODULE: u32 = 4;

pub unsafe fn heap_size(p: u64) -> usize {
    malloc_usable_size(p as _)
}

pub unsafe fn heap(old: u64, n: usize, zero: bool) -> u64 {
    if old == 0 {
        return calloc(1, n.max(1)) as u64;
    }
    let had = malloc_usable_size(old as _);
    let p = realloc(old as _, n.max(1)).cast::<u8>();
    if !p.is_null() && zero && n > had {
        std::ptr::write_bytes(p.add(had), 0, n - had);
    }
    p as u64
}

pub unsafe fn heap_free(p: u64) {
    free(p as _);
}

api! { table;
    fn GetLastError() -> u32 { last_error() }
    fn SetLastError(e: u32) { set_error(e) }
    fn RtlGetLastWin32Error() -> u32 { last_error() }
    fn SetErrorMode(_m: u32) -> u32 { 0 }
    fn GetErrorMode() -> u32 { 0 }
    fn SetThreadErrorMode(_m: u32, old: *mut u32) -> Bool { if !old.is_null() { *old = 0; } 1 }
    fn ExitProcess(code: u32) { crt::flush_all(); std::process::exit(code as i32) }
    fn TerminateProcess(h: u64, code: u32) -> Bool {
        if h == u64::MAX {
            crt::flush_all();
            std::process::exit(code as i32);
        }
        let Some(w) = sync::waitable(h) else { return 0 };
        (syscall(62, w.id as i64, 9i64) == 0) as Bool
    }
    fn GetCurrentProcess() -> u64 { u64::MAX }
    fn GetCurrentProcessId() -> u32 { std::process::id() }
    fn GetProcessId(h: u64) -> u32 {
        if h == u64::MAX { std::process::id() } else { sync::waitable(h).map_or(0, |w| w.id) }
    }
    fn GetExitCodeProcess(h: u64, code: *mut u32) -> Bool {
        let Some(w) = sync::waitable(h) else { return 0 };
        *code = w.exit_code().unwrap_or(259);
        1
    }
    fn GetProcessAffinityMask(_h: u64, a: *mut u64, b: *mut u64) -> Bool {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get());
        (*a, *b) = (u64::MAX >> (64 - n.min(64)), u64::MAX >> (64 - n.min(64)));
        1
    }
    fn GetPriorityClass(_h: u64) -> u32 { 0x20 }
    fn SetPriorityClass(_h: u64, _c: u32) -> Bool { 1 }
    fn GetProcessTimes(_h: u64, a: *mut u64, b: *mut u64, k: *mut u64, u: *mut u64) -> Bool {
        (*a, *b, *k) = (now(), 0, 0);
        let mut t = [0i64; 2];
        syscall(228, 2i64, t.as_mut_ptr()); // CLOCK_PROCESS_CPUTIME_ID
        *u = t[0] as u64 * 10_000_000 + t[1] as u64 / 100;
        1
    }
    fn CreateProcessW(app: *const u16, line: *const u16, _p: u64, _t: u64, _i: Bool, _f: u32, _e: u64, dir: *const u16, start: *const u8, out: *mut u64) -> Bool {
        create(wide(app), wide(line), wide(dir), start, out)
    }
    fn CreateProcessA(app: *const u8, line: *const u8, _p: u64, _t: u64, _i: Bool, _f: u32, _e: u64, dir: *const u8, start: *const u8, out: *mut u64) -> Bool {
        create(narrow(app), narrow(line), narrow(dir), start, out)
    }
    fn InitializeProcThreadAttributeList(p: u64, _n: u32, _f: u32, size: *mut usize) -> Bool {
        if p == 0 {
            *size = 64;
            set_error(122);
            return 0;
        }
        1
    }
    fn UpdateProcThreadAttribute(_l: u64, _f: u32, _a: u64, _v: u64, _s: usize, _p: u64, _r: u64) -> Bool { 1 }
    fn DeleteProcThreadAttributeList(_l: u64) {}
    fn GetCommandLineW() -> *const u16 {
        static LINE: OnceLock<Vec<u16>> = OnceLock::new();
        LINE.get_or_init(|| utf16(&start().line)).as_ptr()
    }
    fn GetCommandLineA() -> *const u8 {
        static LINE: OnceLock<Vec<u8>> = OnceLock::new();
        LINE.get_or_init(|| [start().line.as_bytes(), &[0]].concat()).as_ptr()
    }
    fn GetStartupInfoW(p: *mut u8) {
        std::ptr::write_bytes(p, 0, 104);
        *(p as *mut u32) = 104;
        *(p.add(64) as *mut u16) = 1;
    }
    fn GetStartupInfoA(p: *mut u8) { GetStartupInfoW(p) }
    fn GetEnvironmentVariableW(name: *const u16, to: *mut u16, room: u32) -> u32 {
        match variable(&wide(name)) {
            Some(v) => put_wide(&v, to, room as usize),
            None => { set_error(203); 0 }
        }
    }
    fn GetEnvironmentVariableA(name: *const u8, to: *mut u8, room: u32) -> u32 {
        match variable(&narrow(name)) {
            Some(v) => put_bytes(v.as_bytes(), to, room as usize),
            None => { set_error(203); 0 }
        }
    }
    fn SetEnvironmentVariableW(n: *const u16, v: *const u16) -> Bool {
        set_variable(&wide(n), (!v.is_null()).then(|| wide(v)))
    }
    fn SetEnvironmentVariableA(n: *const u8, v: *const u8) -> Bool {
        set_variable(&narrow(n), (!v.is_null()).then(|| narrow(v)))
    }
    fn GetEnvironmentStringsW() -> *mut u16 {
        let mut all: Vec<u16> = environment().iter().flat_map(|(k, v)| utf16(&format!("{k}={v}"))).collect();
        all.push(0);
        let p = heap(0, all.len() * 2, false) as *mut u16;
        std::ptr::copy_nonoverlapping(all.as_ptr(), p, all.len());
        p
    }
    fn FreeEnvironmentStringsW(p: u64) -> Bool { heap_free(p); 1 }
    fn ExpandEnvironmentStringsW(from: *const u16, to: *mut u16, room: u32) -> u32 {
        let s = wide(from);
        let mut out = String::new();
        let mut rest = s.as_str();
        while let Some((a, b)) = rest.split_once('%') {
            out.push_str(a);
            let var = b.split_once('%').and_then(|(n, r)| Some((variable(n)?, r)));
            match var {
                Some((v, r)) => { out.push_str(&v); rest = r; }
                None => { out.push('%'); rest = b; }
            }
        }
        out.push_str(rest);
        cut_wide(&out, to, room as usize);
        out.encode_utf16().count() as u32 + 1
    }

    fn GetProcessHeap() -> u64 { HEAP }
    fn HeapCreate(_f: u32, _a: usize, _b: usize) -> u64 { HEAP }
    fn HeapDestroy(_h: u64) -> Bool { 1 }
    fn HeapSetInformation(_h: u64, _c: u32, _p: u64, _n: usize) -> Bool { 1 }
    fn HeapAlloc(_h: u64, _f: u32, n: usize) -> u64 { heap(0, n, true) }
    fn RtlAllocateHeap(_h: u64, _f: u32, n: usize) -> u64 { heap(0, n, true) }
    fn HeapReAlloc(_h: u64, f: u32, p: u64, n: usize) -> u64 {
        if f & 0x10 != 0 {
            return if n <= heap_size(p) { p } else { 0 };
        }
        heap(p, n, f & 8 != 0)
    }
    fn HeapFree(_h: u64, _f: u32, p: u64) -> Bool { heap_free(p); 1 }
    fn RtlFreeHeap(_h: u64, _f: u32, p: u64) -> Bool { heap_free(p); 1 }
    fn HeapSize(_h: u64, _f: u32, p: u64) -> usize { heap_size(p) }
    fn HeapValidate(_h: u64, _f: u32, _p: u64) -> Bool { 1 }
    fn HeapCompact(_h: u64, _f: u32) -> usize { 1 << 20 }
    fn GlobalAlloc(_f: u32, n: usize) -> u64 { heap(0, n, true) }
    fn GlobalReAlloc(p: u64, n: usize, _f: u32) -> u64 { heap(p, n, true) }
    fn GlobalFree(p: u64) -> u64 { heap_free(p); 0 }
    fn GlobalLock(p: u64) -> u64 { p }
    fn GlobalUnlock(_p: u64) -> Bool { 1 }
    fn GlobalSize(p: u64) -> usize { heap_size(p) }
    fn GlobalHandle(p: u64) -> u64 { p }
    fn LocalAlloc(_f: u32, n: usize) -> u64 { heap(0, n, true) }
    fn LocalReAlloc(p: u64, n: usize, _f: u32) -> u64 { heap(p, n, true) }
    fn LocalFree(p: u64) -> u64 { heap_free(p); 0 }
    fn LocalLock(p: u64) -> u64 { p }
    fn LocalUnlock(_p: u64) -> Bool { 1 }
    fn LocalSize(p: u64) -> usize { heap_size(p) }

    fn VirtualAlloc(at: u64, size: usize, kind: u32, p: u32) -> u64 { allocate(at, size, kind, p) }
    fn VirtualAllocEx(_h: u64, at: u64, size: usize, kind: u32, p: u32) -> u64 { allocate(at, size, kind, p) }
    fn VirtualFree(at: u64, size: usize, kind: u32) -> Bool {
        if kind & 0x8000 != 0 {
            let Some((len, _)) = lock(&GIVEN).remove(&at) else { set_error(487); return 0 };
            munmap(at as _, len as usize);
            return 1;
        }
        // Given back, but still reserved: empty and out of reach.
        let from = at & !0xfff;
        let len = if size == 0 {
            lock(&GIVEN).get(&at).map_or(0, |g| g.0 as usize)
        } else {
            (((at + size as u64 + 0xfff) & !0xfff) - from) as usize
        };
        mmap(from as _, len, 0, 0x2 | 0x20 | 0x10 | 0x4000, -1, 0);
        1
    }
    fn VirtualProtect(at: u64, size: usize, p: u32, old: *mut u32) -> Bool {
        let (_, _, had) = region(at);
        let Some(had) = had else { set_error(487); return 0 };
        *old = had;
        let from = at & !0xfff;
        let len = ((at + size as u64 + 0xfff) & !0xfff) - from;
        if mprotect(from as _, len as usize, prot(p)) != 0 {
            return fail(std::io::Error::last_os_error());
        }
        1
    }
    fn VirtualQuery(at: u64, to: *mut u64, n: usize) -> usize {
        if n < 48 {
            return 0;
        }
        let (from, end, p) = region(at);
        let page_at = at & !0xfff;
        let base = pe::image_of(at).map(|i| (i.base, 0x100_0000u32));
        let given = || lock(&GIVEN).range(..=at).next_back()
            .filter(|(a, l)| at < **a + l.0).map(|(a, _)| (*a, 0x2_0000u32));
        let (base, kind) = base.or_else(given).unwrap_or((from, 0x2_0000));
        let state = match p {
            None => 0x10000u32, // free
            Some(1) => 0x2000,
            Some(_) => 0x1000,
        };
        *to = page_at;
        *to.add(1) = if p.is_some() { base } else { 0 };
        *to.add(2) = 4;
        *to.add(3) = end - page_at;
        *to.add(4) = state as u64 | (p.unwrap_or(1) as u64) << 32;
        *to.add(5) = if p.is_some() { kind as u64 } else { 0 };
        48
    }
    fn FlushInstructionCache(_h: u64, _p: u64, _n: usize) -> Bool { 1 }
    fn GlobalMemoryStatusEx(to: *mut u64) -> Bool {
        let all = crate::monitor::memory("MemTotal");
        let free = crate::monitor::memory("MemAvailable");
        *(to as *mut u32).add(1) = (100 - free * 100 / all.max(1)) as u32;
        for (i, v) in [all, free, all, free, 0x7fff_fffe_0000, 0x7fff_0000_0000, 0].into_iter().enumerate() {
            *to.add(1 + i) = v;
        }
        1
    }
    fn CreateFileMappingW(f: u64, _s: u64, _p: u32, hi: u32, lo: u32, _n: u64) -> u64 {
        let size = (hi as u64) << 32 | lo as u64;
        if f == BAD {
            let fd = syscall(319, c"segwin".as_ptr(), 1i64); // memfd_create
            if fd < 0 {
                fail(std::io::Error::last_os_error());
                return 0;
            }
            let file = File::from_raw_fd(fd as i32);
            if let Err(e) = file.set_len(size) {
                fail(e);
                return 0;
            }
            return handle(Object::Map(Arc::new(file), size));
        }
        let Some(o) = sync::file(f) else { return 0 };
        let len = o.file.metadata().map_or(0, |m| m.len());
        if size == 0 && len == 0 {
            set_error(1006);
            return 0;
        }
        if size > len && let Err(e) = o.file.set_len(size) {
            fail(e);
            return 0;
        }
        let Ok(file) = o.file.try_clone() else { return 0 };
        handle(Object::Map(Arc::new(file), if size == 0 { len } else { size }))
    }
    fn MapViewOfFile(m: u64, access: u32, hi: u32, lo: u32, n: usize) -> u64 {
        let Some(Object::Map(f, size)) = sync::object(m) else { set_error(6); return 0 };
        let at = (hi as u64) << 32 | lo as u64;
        let len = if n == 0 { size.saturating_sub(at) as usize } else { n };
        let copy = access & 1 != 0 && access & 4 == 0;
        let bits = if access & 3 != 0 { 3 } else { 1 };
        let p = mmap(std::ptr::null_mut(), len, bits, if copy { 2 } else { 1 }, f.as_raw_fd(), at as i64);
        if p as isize == -1 {
            fail(std::io::Error::last_os_error());
            return 0;
        }
        lock(&GIVEN).insert(p as u64, ((len as u64 + 0xfff) & !0xfff, true));
        p as u64
    }
    fn UnmapViewOfFile(p: u64) -> Bool {
        let Some((len, _)) = lock(&GIVEN).remove(&p) else { set_error(487); return 0 };
        munmap(p as _, len as usize);
        1
    }
    fn FlushViewOfFile(_p: u64, _n: usize) -> Bool { 1 }

    fn GetModuleHandleW(n: *const u16) -> u64 { module(&wide(n)) }
    fn GetModuleHandleA(n: *const u8) -> u64 { module(&narrow(n)) }
    fn GetModuleHandleExW(f: u32, n: u64, to: *mut u64) -> Bool {
        *to = if n != 0 && f & HANDLE_MODULE != 0 {
            pe::image_of(n).map_or(pe::HERE, |i| i.base)
        } else {
            module(&wide(n as _))
        };
        (*to != 0) as Bool
    }
    fn GetModuleHandleExA(f: u32, n: u64, to: *mut u64) -> Bool {
        if n != 0 && f & HANDLE_MODULE == 0 {
            let w = utf16(&narrow(n as _));
            return GetModuleHandleExW(f, w.as_ptr() as u64, to);
        }
        GetModuleHandleExW(f, n, to)
    }
    fn GetModuleFileNameW(m: u64, to: *mut u16, room: u32) -> u32 {
        let s = module_path(m);
        if s.encode_utf16().count() >= room as usize {
            set_error(122);
            cut_wide(&s, to, room as usize);
            return room;
        }
        set_error(0);
        put_wide(&s, to, room as usize)
    }
    fn GetModuleFileNameA(m: u64, to: *mut u8, room: u32) -> u32 {
        put_bytes(module_path(m).as_bytes(), to, room as usize).min(room)
    }
    fn LoadLibraryW(n: *const u16) -> u64 { load(&wide(n)) }
    fn LoadLibraryA(n: *const u8) -> u64 { load(&narrow(n)) }
    fn LoadLibraryExW(n: *const u16, _f: u64, _g: u32) -> u64 { load(&wide(n)) }
    fn LoadLibraryExA(n: *const u8, _f: u64, _g: u32) -> u64 { load(&narrow(n)) }
    fn FreeLibrary(_m: u64) -> Bool { 1 }
    fn DisableThreadLibraryCalls(_m: u64) -> Bool { 1 }
    fn SetDllDirectoryW(_p: u64) -> Bool { 1 }
    fn SetDefaultDllDirectories(_f: u32) -> Bool { 1 }
    fn GetProcAddress(m: u64, n: *const u8) -> u64 {
        let name = if (n as u64) < 65536 { format!("#{}", n as u64) } else { narrow(n) };
        let m = if m == 0 { pe::program().base } else { m };
        pe::find(m, &name).unwrap_or_else(|| {
            if std::env::var_os("SEGWIN_DEBUG").is_some() {
                eprintln!("segwin: no {name}");
            }
            set_error(127);
            0
        })
    }
    fn FindResourceW(m: u64, name: u64, kind: u64) -> u64 { FindResourceExW(m, kind, name, 0) }
    fn FindResourceExW(m: u64, kind: u64, name: u64, _l: u16) -> u64 {
        let i = pe::image_of(if m == 0 { pe::program().base } else { m });
        match i.and_then(|i| pe::resource(i, kind, name)) {
            Some((at, len)) => Box::leak(Box::new([at, len as u64])).as_ptr() as u64,
            None => { set_error(1814); 0 }
        }
    }
    fn LoadResource(_m: u64, r: *const u64) -> u64 { if r.is_null() { 0 } else { *r } }
    fn LockResource(p: u64) -> u64 { p }
    fn SizeofResource(_m: u64, r: *const u64) -> u32 { if r.is_null() { 0 } else { *r.add(1) as u32 } }
    fn FreeResource(_p: u64) -> Bool { 0 }

    fn GetSystemInfo(to: *mut u32) { system_info(to) }
    fn GetNativeSystemInfo(to: *mut u32) { system_info(to) }
    fn GetVersion() -> u32 { 19045 << 16 | 10 }
    fn GetVersionExW(to: *mut u32) -> Bool { version(to); 1 }
    fn GetVersionExA(to: *mut u32) -> Bool { version(to); 1 }
    fn RtlGetVersion(to: *mut u32) -> i32 { version(to); 0 }
    fn VerSetConditionMask(m: u64, _t: u32, _c: u8) -> u64 { m | 1 }
    fn VerifyVersionInfoW(_p: u64, _t: u32, _m: u64) -> Bool { 1 }
    fn IsProcessorFeaturePresent(f: u32) -> Bool { matches!(f, 2 | 3 | 6 | 8 | 10 | 12 | 13 | 14 | 23) as Bool }
    fn IsWow64Process(_h: u64, to: *mut Bool) -> Bool { *to = 0; 1 }
    fn IsDebuggerPresent() -> Bool { 0 }
    fn OutputDebugStringW(_p: u64) {}
    fn OutputDebugStringA(_p: u64) {}
    fn GetComputerNameW(to: *mut u16, n: *mut u32) -> Bool { GetComputerNameExW(0, to, n) }
    fn GetComputerNameExW(_k: u32, to: *mut u16, n: *mut u32) -> Bool {
        let s = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let room = *n;
        *n = put_wide(s.trim(), to, room as usize);
        if *n >= room {
            set_error(234);
            return 0;
        }
        1
    }
    fn FormatMessageW(f: u32, src: *const u16, id: u32, _l: u32, to: *mut u16, room: u32, _a: u64) -> u32 {
        let s = if f & 0x400 != 0 { wide(src) } else { message(id) + "\r\n" };
        if f & 0x100 != 0 {
            let w = utf16(&s);
            let p = heap(0, w.len() * 2, false);
            std::ptr::copy_nonoverlapping(w.as_ptr(), p as *mut u16, w.len());
            *(to as *mut u64) = p;
            return w.len() as u32 - 1;
        }
        cut_wide(&s, to, room as usize) as u32
    }
    fn FormatMessageA(f: u32, src: *const u8, id: u32, _l: u32, to: *mut u8, room: u32, _a: u64) -> u32 {
        let s = if f & 0x400 != 0 { narrow(src) } else { message(id) + "\r\n" };
        if f & 0x100 != 0 {
            let p = heap(0, s.len() + 1, false);
            *(to as *mut u64) = p;
            return put_bytes(s.as_bytes(), p as _, s.len() + 1);
        }
        put_bytes(&s.as_bytes()[..s.len().min(room.max(1) as usize - 1)], to, room as usize)
    }
    fn RtlGetCurrentPeb() -> u64 {
        let p: u64;
        std::arch::asm!("mov {}, gs:[0x60]", out(reg) p);
        p
    }
    fn IsThreadAFiber() -> Bool { 0 }
    fn AreFileApisANSI() -> Bool { 0 }
    fn EncodePointer(p: u64) -> u64 { p }
    fn DecodePointer(p: u64) -> u64 { p }
    fn MulDiv(a: i32, b: i32, c: i32) -> i32 {
        if c == 0 {
            return -1;
        }
        let (n, c) = (a as i64 * b as i64, c as i64);
        let half = if (n < 0) == (c < 0) { c / 2 } else { -(c / 2) };
        ((n + half) / c) as i32
    }
    fn WerSetFlags(_f: u32) -> i32 { 0 }
    fn WerGetFlags(_h: u64, f: *mut u32) -> i32 { *f = 0; 0 }

    fn GetSystemTimeAsFileTime(to: *mut u64) { to.write_unaligned(now()) }
    fn GetSystemTimePreciseAsFileTime(to: *mut u64) { to.write_unaligned(now()) }
    fn GetSystemTime(to: *mut [u16; 8]) { *to = system_time(now()) }
    fn GetLocalTime(to: *mut [u16; 8]) { *to = system_time((now() as i64 + zone()) as u64) }
    fn FileTimeToSystemTime(t: *const u64, to: *mut [u16; 8]) -> Bool { *to = system_time(t.read_unaligned()); 1 }
    fn SystemTimeToFileTime(t: *const [u16; 8], to: *mut u64) -> Bool {
        let t = (*t).map(|v| v as i64);
        let s = days_to(t[0], t[1], t[3]) * 86400 + t[4] * 3600 + t[5] * 60 + t[6];
        to.write_unaligned(unix_time(s, t[7] * 1_000_000));
        1
    }
    fn FileTimeToLocalFileTime(t: *const u64, to: *mut u64) -> Bool { to.write_unaligned((t.read_unaligned() as i64 + zone()) as u64); 1 }
    fn LocalFileTimeToFileTime(t: *const u64, to: *mut u64) -> Bool { to.write_unaligned((t.read_unaligned() as i64 - zone()) as u64); 1 }
    fn SystemTimeToTzSpecificLocalTime(_z: u64, t: *const [u16; 8], to: *mut [u16; 8]) -> Bool {
        let mut f = 0;
        SystemTimeToFileTime(t, &mut f);
        *to = system_time((f as i64 + zone()) as u64);
        1
    }
    fn CompareFileTime(a: *const u64, b: *const u64) -> i32 { a.read_unaligned().cmp(&b.read_unaligned()) as i32 }
    fn GetTimeZoneInformation(to: *mut i32) -> u32 {
        std::ptr::write_bytes(to as *mut u8, 0, 172);
        *to = -crate::theme::offset() as i32;
        0
    }
    fn QueryPerformanceCounter(to: *mut u64) -> Bool { *to = ticks() / 100; 1 }
    fn QueryPerformanceFrequency(to: *mut u64) -> Bool { *to = 10_000_000; 1 }
    fn GetTickCount() -> u32 { (ticks() / 1_000_000) as u32 }
    fn GetTickCount64() -> u64 { ticks() / 1_000_000 }
    fn timeGetTime() -> u32 { (ticks() / 1_000_000) as u32 }
    fn timeBeginPeriod(_n: u32) -> u32 { 0 }
    fn timeEndPeriod(_n: u32) -> u32 { 0 }
    fn QueryUnbiasedInterruptTime(to: *mut u64) -> Bool { *to = ticks() / 100; 1 }

    fn GetStdHandle(i: u32) -> u64 {
        match i as i32 {
            -10 => standard(0),
            -11 => standard(1),
            -12 => standard(2),
            _ => BAD,
        }
    }
    fn SetStdHandle(i: u32, h: u64) -> Bool {
        let Some(s) = STANDARD.get((-10i32).wrapping_sub(i as i32) as usize) else { return 0 };
        s.store(h, Release);
        1
    }
    fn AllocConsole() -> Bool { 1 }
    fn AttachConsole(_p: u32) -> Bool { 1 }
    fn FreeConsole() -> Bool { 1 }
    fn GetConsoleWindow() -> u64 { 0 }
    fn SetConsoleCtrlHandler(_f: u64, _on: Bool) -> Bool { 1 }
    fn GetConsoleMode(h: u64, to: *mut u32) -> Bool {
        let Some(_) = terminal(h) else { return 0 };
        *to = MODES[(h != standard(0)) as usize].load(Relaxed) as u32;
        1
    }
    fn SetConsoleMode(h: u64, m: u32) -> Bool {
        let Some(fd) = terminal(h) else { return 0 };
        let input = h == standard(0);
        MODES[!input as usize].store(m as u64, Relaxed);
        if input {
            // Echo and whole lines are the terminal's own.
            let mut t = [0u8; 60];
            if ioctl(fd, 0x5401, t.as_mut_ptr().cast()) == 0 {
                let f = t.as_mut_ptr().add(12) as *mut u32;
                let bit = |on: bool, f: u32, b: u32| if on { f | b } else { f & !b };
                *f = bit(m & 2 != 0, *f, 2);
                *f = bit(m & 4 != 0, *f, 8);
                ioctl(fd, 0x5402, t.as_mut_ptr().cast());
            }
        }
        1
    }
    fn SetConsoleTitleW(t: *const u16) -> Bool {
        if isatty(1) == 1 {
            print!("\x1b]0;{}\x07", wide(t));
            let _ = std::io::stdout().flush();
        }
        1
    }
    fn SetConsoleTextAttribute(h: u64, a: u16) -> Bool {
        let Some(_) = terminal(h) else { return 0 };
        // Windows' blue, green and red are Linux's red, green and blue.
        let c = |n: u16| (n & 1) << 2 | n & 2 | (n >> 2) & 1;
        let ink = c(a & 7) + if a & 8 != 0 { 90 } else { 30 };
        let paper = c(a >> 4 & 7) + if a & 0x80 != 0 { 100 } else { 40 };
        let s = if a == 7 { "\x1b[0m".into() } else if a & 0xf0 == 0 { format!("\x1b[0;{ink}m") } else { format!("\x1b[0;{ink};{paper}m") };
        write_file(h, s.as_ptr(), s.len() as u32, std::ptr::null_mut(), std::ptr::null_mut())
    }
    fn GetConsoleScreenBufferInfo(h: u64, to: *mut i16) -> Bool {
        let Some(fd) = terminal(h) else { return 0 };
        let (w, r) = window(fd).unwrap_or((80, 25));
        for (i, v) in [w, r, 0, 0, 7, 0, 0, w - 1, r - 1, w, r].into_iter().enumerate() {
            *to.add(i) = v;
        }
        1
    }
    fn SetConsoleCursorPosition(h: u64, at: u32) -> Bool {
        let Some(_) = terminal(h) else { return 0 };
        let s = format!("\x1b[{};{}H", (at >> 16) + 1, (at & 0xffff) + 1);
        write_file(h, s.as_ptr(), s.len() as u32, std::ptr::null_mut(), std::ptr::null_mut())
    }
    fn FillConsoleOutputCharacterW(h: u64, _c: u16, n: u32, _at: u32, to: *mut u32) -> Bool {
        *to = n;
        write_file(h, c"\x1b[2J".as_ptr() as _, 4, std::ptr::null_mut(), std::ptr::null_mut())
    }
    fn FillConsoleOutputAttribute(_h: u64, _a: u16, n: u32, _at: u32, to: *mut u32) -> Bool { *to = n; 1 }
    fn GetConsoleCursorInfo(_h: u64, to: *mut u32) -> Bool { (*to, *to.add(1)) = (25, 1); 1 }
    fn SetConsoleCursorInfo(h: u64, p: *const u32) -> Bool {
        let s: &[u8] = if *p.add(1) != 0 { b"\x1b[?25h" } else { b"\x1b[?25l" };
        write_file(h, s.as_ptr(), 6, std::ptr::null_mut(), std::ptr::null_mut())
    }
    fn WriteConsoleW(h: u64, p: *const u16, n: u32, put: *mut u32, _r: u64) -> Bool {
        let s = wide_n(p, n as usize);
        if !put.is_null() {
            *put = n;
        }
        write_file(h, s.as_ptr(), s.len() as u32, std::ptr::null_mut(), std::ptr::null_mut())
    }
    fn WriteConsoleA(h: u64, p: *const u8, n: u32, put: *mut u32, _r: u64) -> Bool {
        write_file(h, p, n, put, std::ptr::null_mut())
    }
    fn ReadConsoleW(h: u64, to: *mut u16, n: u32, got: *mut u32, _c: u64) -> Bool {
        // What of the last line did not fit.
        static LEFT: Mutex<VecDeque<u16>> = Mutex::new(VecDeque::new());
        let mut left = lock(&LEFT);
        *got = 0;
        if left.is_empty() {
            let mut b = [0u8; 4096];
            let mut k = 0;
            if read_file(h, b.as_mut_ptr(), 4096, &mut k, std::ptr::null_mut()) == 0 {
                return 0;
            }
            let s = String::from_utf8_lossy(&b[..k as usize]).replace('\n', "\r\n");
            left.extend(s.encode_utf16());
        }
        while *got < n && let Some(c) = left.pop_front() {
            *to.add(*got as usize) = c;
            *got += 1;
        }
        1
    }
    fn FlushConsoleInputBuffer(_h: u64) -> Bool { 1 }
    fn GetNumberOfConsoleInputEvents(_h: u64, n: *mut u32) -> Bool { *n = 0; 1 }
}

api! { more;
    fn CreateFileW(n: *const u16, access: u32, _s: u32, _p: u64, how: u32, flags: u32, _t: u64) -> u64 {
        open(&wide(n), access, how, flags)
    }
    fn CreateFileA(n: *const u8, access: u32, _s: u32, _p: u64, how: u32, flags: u32, _t: u64) -> u64 {
        open(&narrow(n), access, how, flags)
    }
    fn ReadFile(h: u64, p: *mut u8, n: u32, got: *mut u32, o: *mut u8) -> Bool { read_file(h, p, n, got, o) }
    fn WriteFile(h: u64, p: *const u8, n: u32, put: *mut u32, o: *mut u8) -> Bool { write_file(h, p, n, put, o) }
    fn NtReadFile(h: u64, _e: u64, _r: u64, _c: u64, io: *mut u64, p: *mut u8, n: u32, at: *const u64, _k: u64) -> u32 {
        let Some(f) = sync::file(h) else { return 0xc000_0008 };
        let b = part_mut(p, n as usize);
        let r = if at.is_null() { (&f.file).read(b) } else { f.file.read_at(b, *at) };
        match r {
            Ok(k) => {
                (*io, *io.add(1)) = (0, k as u64);
                if k == 0 && n > 0 { 0xc000_0011 } else { 0 }
            }
            Err(_) => 0xc000_0185,
        }
    }
    fn NtWriteFile(h: u64, _e: u64, _r: u64, _c: u64, io: *mut u64, p: *const u8, n: u32, at: *const u64, _k: u64) -> u32 {
        let mut o = [0u64; 4];
        if !at.is_null() {
            o[2] = *at;
        }
        let place = if at.is_null() { std::ptr::null_mut() } else { o.as_mut_ptr() as *mut u8 };
        if write_file(h, p, n, std::ptr::null_mut(), place) == 0 {
            return if last_error() == 109 { 0xc000_014b } else { 0xc000_0185 };
        }
        (*io, *io.add(1)) = (0, n as u64);
        0
    }
    fn NtQueryInformationFile(h: u64, io: *mut u64, p: *mut u8, n: u32, kind: u32) -> u32 {
        // By other numbers than GetFileInformationByHandleEx's.
        let ok = match kind {
            16 => {
                *(p as *mut u32) = 0x20; // each call waits for its end
                1
            }
            4 => GetFileInformationByHandleEx(h, 0, p, n),
            5 => GetFileInformationByHandleEx(h, 1, p, n),
            9 => GetFileInformationByHandleEx(h, 2, p, n),
            _ => return 0xc000_0003,
        };
        (*io, *io.add(1)) = (0, n as u64);
        if ok != 0 { 0 } else { 0xc000_0008 }
    }
    fn NtQueryVolumeInformationFile(h: u64, io: *mut u64, p: *mut u32, n: u32, kind: u32) -> u32 {
        // FileFsDeviceInformation: what kind of device, and its qualities.
        // (Programs tell a console by it.)
        if kind != 4 {
            return 0xc000_0003;
        }
        if n < 8 {
            return 0xc000_0004;
        }
        let mut mode = 0;
        *p = match GetFileType(h) {
            _ if GetConsoleMode(h, &mut mode) != 0 => 0x50,
            1 => 0x07, // a disk
            2 => 0x15, // such as NUL
            3 => 0x11, // a pipe
            _ => return 0xc000_0008,
        };
        *p.add(1) = 0;
        (*io, *io.add(1)) = (0, 8);
        0
    }
    fn NtOpenFile(to: *mut u64, access: u32, what: *const u64, io: *mut u64, share: u32, how: u32) -> u32 {
        NtCreateFile(to, access, what, io, 0, 0, share, 1, how, 0, 0)
    }
    fn NtCreateFile(to: *mut u64, access: u32, what: *const u64, io: *mut u64, _size: u64, _a: u32, _share: u32, new: u32, how: u32, _e: u64, _n: u32) -> u32 {
        // OBJECT_ATTRIBUTES: size, the folder to begin in, the name.
        let (root, n) = (*what.add(1), *what.add(2) as *const u64);
        let name = if n.is_null() { String::new() } else { wide_n(*n.add(1) as _, *(n as *const u16) as usize / 2) };
        if name == r"\Device\NamedPipe\" {
            *to = handle(Object::Key(Arc::new(name)));
            return 0;
        }
        if name.is_empty() && let Some(other) = lock(&OTHER_ENDS).remove(&root) {
            *to = nameless(other);
            return 0;
        }
        let name = match name.strip_prefix(r"\??\") {
            Some(n) => n.to_string(),
            None if root != 0 => {
                let Some(f) = sync::file(root) else { return 0xc000_0008 };
                format!("{}\\{name}", from_path(&f.path))
            }
            None => name,
        };
        let how_ = match new { 0 | 5 => 2, 2 => 1, 3 => 4, 4 => 5, _ => 3 };
        let flags = 0x0200_0000 | if how & 0x20_0000 != 0 { 0x0020_0000 } else { 0 } | if how & 0x1000 != 0 { 0x0400_0000 } else { 0 };
        if new == 2 && how & 1 != 0 && let Err(e) = std::fs::create_dir(to_path(&name)) {
            fail(e);
            return if last_error() == 183 { 0xc000_0035 } else { 0xc000_0022 };
        }
        let h = open(&name, access, if how & 1 != 0 { 3 } else { how_ }, flags);
        if h == BAD {
            return match last_error() { 2 => 0xc000_0034, 3 => 0xc000_003a, 5 => 0xc000_0022, 80 | 183 => 0xc000_0035, _ => 0xc000_0001 };
        }
        *to = h;
        if !io.is_null() { (*io, *io.add(1)) = (0, 1); }
        0
    }
    fn NtCreateNamedPipeFile(to: *mut u64, access: u32, _what: u64, io: *mut u64, _s: u32, _d: u32, _o: u32, _t: u32, _m: u32, _c: u32, _n: u32, _i: u32, _q: u32, _w: u64) -> u32 {
        let mut fds = [0i32; 2];
        if syscall(293, fds.as_mut_ptr(), 0x80000i64) != 0 { return 0xc000_009a; }
        let [r, w] = fds.map(|f| File::from_raw_fd(f));
        let (own, other) = if access & 0x8000_0000 != 0 { (r, w) } else { (w, r) };
        *to = nameless(own);
        lock(&OTHER_ENDS).insert(*to, other);
        (*io, *io.add(1)) = (0, 2);
        0
    }
    fn ReadFileEx(h: u64, p: *mut u8, n: u32, o: *mut u8, then: u64) -> Bool {
        if read_file(h, p, n, std::ptr::null_mut(), std::ptr::null_mut()) == 0 { return 0; }
        // Nothing read is the end.
        let k = LAST_READ.get();
        sync::later(then, [if k == 0 && n > 0 { 109 } else { 0 }, k, o as u64]);
        1
    }
    fn WriteFileEx(h: u64, p: *const u8, n: u32, o: *mut u8, then: u64) -> Bool {
        if write_file(h, p, n, std::ptr::null_mut(), std::ptr::null_mut()) == 0 { return 0; }
        sync::later(then, [0, n as u64, o as u64]);
        1
    }
    fn GetOverlappedResult(_h: u64, o: *mut u64, got: *mut u32, wait: Bool) -> Bool {
        loop {
            match AtomicU64::from_ptr(o).load(Acquire) {
                0 => {
                    *got = *o.add(1) as u32;
                    return 1;
                }
                PENDING if wait == 0 => { set_error(996); return 0; }
                PENDING => {
                    let event = *o.add(3) & !1;
                    if event != 0 { sync::WaitForSingleObject(event, 100); } else { sync::Sleep(1); }
                }
                s => { *got = 0; set_error(RtlNtStatusToDosError(s as u32)); return 0; }
            }
        }
    }
    fn CancelIo(_h: u64) -> Bool { 1 }
    fn RtlNtStatusToDosError(s: u32) -> u32 {
        match s {
            0 => 0,
            0xc000_0011 => 38,
            0xc000_0008 => 6,
            0xc000_014b => 109,
            0xc000_0034 => 2,
            0xc000_003a => 3,
            0xc000_0022 => 5,
            0xc000_0035 => 183,
            _ => 31,
        }
    }
    fn CreatePipe(r: *mut u64, w: *mut u64, _s: u64, _n: u32) -> Bool {
        let mut fds = [0i32; 2];
        if syscall(293, fds.as_mut_ptr(), 0x80000i64) != 0 {
            return fail(std::io::Error::last_os_error());
        }
        for (fd, to) in fds.into_iter().zip([r, w]) {
            *to = nameless(File::from_raw_fd(fd));
        }
        1
    }
    fn PeekNamedPipe(h: u64, _p: u64, _n: u32, _r: u64, avail: *mut u32, _l: u64) -> Bool {
        let Some(f) = sync::file(h) else { return 0 };
        let mut n = 0u32;
        ioctl(f.file.as_raw_fd(), 0x541b, &mut n as *mut u32 as _); // FIONREAD
        if !avail.is_null() {
            *avail = n;
        }
        1
    }
    fn GetFileType(h: u64) -> u32 {
        use std::os::unix::fs::FileTypeExt;
        let Some(m) = sync::file(h).and_then(|f| f.file.metadata().ok()) else { return 0 };
        let t = m.file_type();
        if t.is_char_device() { 2 } else if t.is_fifo() || t.is_socket() { 3 } else { 1 }
    }
    fn GetFileSizeEx(h: u64, to: *mut u64) -> Bool {
        let Some(m) = sync::file(h).and_then(|f| information(&f)) else { return 0 };
        *to = m.len();
        1
    }
    fn GetFileSize(h: u64, hi: *mut u32) -> u32 {
        let Some(m) = sync::file(h).and_then(|f| information(&f)) else { return u32::MAX };
        if !hi.is_null() {
            *hi = (m.len() >> 32) as u32;
        }
        set_error(0);
        m.len() as u32
    }
    fn SetFilePointerEx(h: u64, by: i64, to: *mut u64, how: u32) -> Bool {
        let Some(at) = seek(h, by, how) else { return 0 };
        if !to.is_null() {
            *to = at;
        }
        1
    }
    fn SetFilePointer(h: u64, lo: i32, hi: *mut i32, how: u32) -> u32 {
        let by = if hi.is_null() { lo as i64 } else { (*hi as i64) << 32 | lo as u32 as i64 };
        let Some(at) = seek(h, by, how) else { return u32::MAX };
        if !hi.is_null() {
            *hi = (at >> 32) as i32;
        }
        set_error(0);
        at as u32
    }
    fn SetEndOfFile(h: u64) -> Bool {
        let Some(at) = seek(h, 0, 1) else { return 0 };
        sync::file(h).map_or(0, |f| done(f.file.set_len(at)))
    }
    fn FlushFileBuffers(h: u64) -> Bool {
        let Some(f) = sync::file(h) else { return 0 };
        let _ = f.file.sync_all();
        1
    }
    fn SetFileCompletionNotificationModes(_h: u64, _f: u8) -> Bool { 1 }
    fn LockFile(_h: u64, _a: u32, _b: u32, _c: u32, _d: u32) -> Bool { 1 }
    fn UnlockFile(_h: u64, _a: u32, _b: u32, _c: u32, _d: u32) -> Bool { 1 }
    fn LockFileEx(h: u64, f: u32, _r: u32, _a: u32, _b: u32, _o: u64) -> Bool {
        let Some(o) = sync::file(h) else { return 0 };
        let how = ((f & 2) as i64 / 2 + 1) | if f & 1 != 0 { 4 } else { 0 };
        if syscall(73, o.file.as_raw_fd(), how) != 0 {
            set_error(33);
            return 0;
        }
        1
    }
    fn UnlockFileEx(h: u64, _r: u32, _a: u32, _b: u32, _o: u64) -> Bool {
        let Some(o) = sync::file(h) else { return 0 };
        (syscall(73, o.file.as_raw_fd(), 8i64) == 0) as Bool
    }
    fn GetFileInformationByHandle(h: u64, to: *mut u8) -> Bool {
        let Some(f) = sync::file(h) else { return 0 };
        let Some(m) = information(&f) else { return 0 };
        std::ptr::write_bytes(to, 0, 52);
        stat_head(&m, "", to);
        let t = to as *mut u32;
        for (i, v) in [m.dev() as u32, (m.len() >> 32) as u32, m.len() as u32, m.nlink() as u32, (m.ino() >> 32) as u32, m.ino() as u32].into_iter().enumerate() {
            *t.add(7 + i) = v;
        }
        1
    }
    fn GetFileInformationByHandleEx(h: u64, kind: u32, to: *mut u8, n: u32) -> Bool {
        let Some(f) = sync::file(h) else { return 0 };
        let Some(m) = information(&f) else { return 0 };
        let q = to as *mut u64;
        match kind {
            0 => {
                let mut b = [0u8; 28];
                stat_head(&m, "", b.as_mut_ptr());
                let t = |i: usize| (b.as_ptr().add(4 + 8 * i) as *const u64).read_unaligned();
                (*q, *q.add(1), *q.add(2), *q.add(3)) = (t(0), t(1), t(2), t(2));
                *(q.add(4) as *mut u32) = attributes(&m, "");
            }
            1 => {
                (*q, *q.add(1)) = (m.blocks() * 512, m.len());
                *(q.add(2) as *mut u32) = m.nlink() as u32;
                *to.add(20) = 0;
                *to.add(21) = m.is_dir() as u8;
            }
            2 => {
                let w: Vec<u16> = f.path.to_string_lossy().replace('/', "\\").encode_utf16().collect();
                if f.path.as_os_str().is_empty() || (n as usize) < 4 + 2 * w.len() {
                    set_error(234);
                    return 0;
                }
                *(to as *mut u32) = 2 * w.len() as u32;
                std::ptr::copy_nonoverlapping(w.as_ptr(), to.add(4) as *mut u16, w.len());
            }
            9 => *(to as *mut [u32; 2]) = [attributes(&m, ""), 0],
            10 | 11 | 14 | 15 => return entries(h, &f, kind, to, n as usize),
            18 => (*q, *q.add(1), *q.add(2)) = (m.dev(), m.ino(), 0),
            _ => { set_error(87); return 0; }
        }
        1
    }
    fn SetFileInformationByHandle(h: u64, kind: u32, p: *const u64, _n: u32) -> Bool {
        let Some(f) = sync::file(h) else { return 0 };
        match kind {
            0 => {} // times and attributes
            4 => *lock(&f.delete) = *(p as *const u8) != 0,
            21 => *lock(&f.delete) = *(p as *const u32) & 1 != 0,
            5 => {} // allocation
            6 => return done(f.file.set_len(*p)),
            _ => { set_error(87); return 0; }
        }
        1
    }
    fn SetFileTime(h: u64, _c: u64, a: *const u64, w: *const u64) -> Bool {
        let Some(f) = sync::file(h) else { return 0 };
        let at = |t: *const u64| {
            let t = t.read_unaligned();
            SystemTime::UNIX_EPOCH + Duration::from_nanos((t - EPOCH as u64 * 10_000_000) * 100)
        };
        let mut t = std::fs::FileTimes::new();
        if !a.is_null() {
            t = t.set_accessed(at(a));
        }
        if !w.is_null() {
            t = t.set_modified(at(w));
        }
        done(f.file.set_times(t))
    }
    fn GetFileTime(h: u64, c: *mut u64, a: *mut u64, w: *mut u64) -> Bool {
        let Some(m) = sync::file(h).and_then(|f| information(&f)) else { return 0 };
        for (to, s, ns) in [(c, m.ctime(), m.ctime_nsec()), (a, m.atime(), m.atime_nsec()), (w, m.mtime(), m.mtime_nsec())] {
            if !to.is_null() {
                to.write_unaligned(unix_time(s, ns));
            }
        }
        1
    }
    fn GetFinalPathNameByHandleW(h: u64, to: *mut u16, room: u32, _f: u32) -> u32 {
        let Some(f) = sync::file(h) else { return 0 };
        let p = std::fs::canonicalize(&f.path).unwrap_or(f.path.clone());
        put_wide(&format!(r"\\?\{}", from_path(&p)), to, room as usize)
    }
    fn GetFileAttributesW(n: *const u16) -> u32 {
        let p = to_path(&wide(n));
        match p.metadata() {
            Ok(m) => attributes(&m, &p.file_name().unwrap_or_default().to_string_lossy()),
            Err(e) => { fail(e); u32::MAX }
        }
    }
    fn GetFileAttributesA(n: *const u8) -> u32 { GetFileAttributesW(utf16(&narrow(n)).as_ptr()) }
    fn GetFileAttributesExW(n: *const u16, _k: u32, to: *mut u8) -> Bool {
        let p = to_path(&wide(n));
        match p.metadata() {
            Ok(m) => {
                stat_head(&m, &p.file_name().unwrap_or_default().to_string_lossy(), to);
                *(to.add(28) as *mut [u32; 2]) = [(m.len() >> 32) as u32, m.len() as u32];
                1
            }
            Err(e) => fail(e),
        }
    }
    fn SetFileAttributesW(n: *const u16, a: u32) -> Bool {
        use std::os::unix::fs::PermissionsExt;
        let p = to_path(&wide(n));
        done(p.metadata().and_then(|m| {
            let mode = if a & 1 != 0 { m.mode() & !0o222 } else { m.mode() | 0o200 };
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode))
        }))
    }
    fn FindFirstFileW(n: *const u16, to: *mut u8) -> u64 { FindFirstFileExW(n, 0, to, 0, 0, 0) }
    fn FindFirstFileExW(n: *const u16, _l: u32, to: *mut u8, _s: u32, _f: u64, _g: u32) -> u64 {
        let Some(mut list) = find(&wide(n)) else { return BAD };
        if let Some(f) = list.pop_front() {
            give_found(&f, to, true);
        }
        handle(Object::Find(Arc::new(Mutex::new(list))))
    }
    fn FindFirstFileA(n: *const u8, to: *mut u8) -> u64 {
        let Some(mut list) = find(&narrow(n)) else { return BAD };
        if let Some(f) = list.pop_front() {
            give_found(&f, to, false);
        }
        handle(Object::Find(Arc::new(Mutex::new(list))))
    }
    fn FindNextFileW(h: u64, to: *mut u8) -> Bool { next(h, to, true) }
    fn FindNextFileA(h: u64, to: *mut u8) -> Bool { next(h, to, false) }
    fn FindClose(h: u64) -> Bool { sync::close(h) as Bool }
    fn DeleteFileW(n: *const u16) -> Bool { done(std::fs::remove_file(to_path(&wide(n)))) }
    fn DeleteFileA(n: *const u8) -> Bool { done(std::fs::remove_file(to_path(&narrow(n)))) }
    fn CreateDirectoryW(n: *const u16, _s: u64) -> Bool { done(std::fs::create_dir(to_path(&wide(n)))) }
    fn CreateDirectoryA(n: *const u8, _s: u64) -> Bool { done(std::fs::create_dir(to_path(&narrow(n)))) }
    fn RemoveDirectoryW(n: *const u16) -> Bool { done(std::fs::remove_dir(to_path(&wide(n)))) }
    fn MoveFileW(a: *const u16, b: *const u16) -> Bool { MoveFileExW(a, b, 0) }
    fn MoveFileExW(a: *const u16, b: *const u16, f: u32) -> Bool {
        let (a, b) = (to_path(&wide(a)), to_path(&wide(b)));
        if f & 1 == 0 && b.symlink_metadata().is_ok() && a != b {
            set_error(183);
            return 0;
        }
        done(std::fs::rename(a, b))
    }
    fn CopyFileW(a: *const u16, b: *const u16, keep: Bool) -> Bool {
        let (a, b) = (to_path(&wide(a)), to_path(&wide(b)));
        if keep != 0 && b.exists() {
            set_error(80);
            return 0;
        }
        done(std::fs::copy(a, b).map(|_| ()))
    }
    fn CreateHardLinkW(new: *const u16, old: *const u16, _s: u64) -> Bool {
        done(std::fs::hard_link(to_path(&wide(old)), to_path(&wide(new))))
    }
    fn CreateSymbolicLinkW(new: *const u16, old: *const u16, _f: u32) -> u8 {
        done(std::os::unix::fs::symlink(to_path(&wide(old)), to_path(&wide(new)))) as u8
    }
    fn GetFullPathNameW(n: *const u16, room: u32, to: *mut u16, part: *mut *mut u16) -> u32 {
        full_path(&wide(n), to, room as usize, part)
    }
    fn GetFullPathNameA(n: *const u8, room: u32, to: *mut u8, _part: u64) -> u32 {
        let p = std::path::absolute(to_path(&narrow(n))).unwrap_or_default();
        put_bytes(from_path(&p).as_bytes(), to, room as usize)
    }
    fn GetLongPathNameW(n: *const u16, to: *mut u16, room: u32) -> u32 { put_wide(&wide(n), to, room as usize) }
    fn GetShortPathNameW(n: *const u16, to: *mut u16, room: u32) -> u32 { put_wide(&wide(n), to, room as usize) }
    fn GetCurrentDirectoryW(room: u32, to: *mut u16) -> u32 {
        put_wide(&from_path(&std::env::current_dir().unwrap_or("/".into())), to, room as usize)
    }
    fn GetCurrentDirectoryA(room: u32, to: *mut u8) -> u32 {
        put_bytes(from_path(&std::env::current_dir().unwrap_or("/".into())).as_bytes(), to, room as usize)
    }
    fn SetCurrentDirectoryW(n: *const u16) -> Bool { done(std::env::set_current_dir(to_path(&wide(n)))) }
    fn GetTempPathW(room: u32, to: *mut u16) -> u32 { put_wide(r"C:\tmp\", to, room as usize) }
    fn GetTempPath2W(room: u32, to: *mut u16) -> u32 { put_wide(r"C:\tmp\", to, room as usize) }
    fn GetTempPathA(room: u32, to: *mut u8) -> u32 { put_bytes(br"C:\tmp\", to, room as usize) }
    fn GetTempFileNameW(dir: *const u16, start: *const u16, n: u32, to: *mut u16) -> u32 {
        let (d, s) = (wide(dir), wide(start));
        let s: String = s.chars().take(3).collect();
        let first = if n != 0 { n } else { ticks() as u32 & 0xffff | 1 };
        for i in first..first + 65536 {
            let name = format!(r"{}\{s}{i:X}.tmp", d.trim_end_matches('\\'));
            if n != 0 || File::create_new(to_path(&name)).is_ok() {
                put_wide(&name, to, 260);
                return i;
            }
        }
        0
    }
    fn GetSystemDirectoryW(to: *mut u16, room: u32) -> u32 { put_wide(r"C:\Windows\System32", to, room as usize) }
    fn GetSystemDirectoryA(to: *mut u8, room: u32) -> u32 { put_bytes(br"C:\Windows\System32", to, room as usize) }
    fn GetWindowsDirectoryW(to: *mut u16, room: u32) -> u32 { put_wide(r"C:\Windows", to, room as usize) }
    fn GetDriveTypeW(_p: u64) -> u32 { 3 }
    fn GetLogicalDrives() -> u32 { 4 }
    fn GetLogicalDriveStringsW(room: u32, to: *mut u16) -> u32 {
        if room < 5 { return 5; }
        for (i, c) in [67, 58, 92, 0, 0].into_iter().enumerate() {
            *to.add(i) = c;
        }
        4
    }
    fn GetDiskFreeSpaceExW(n: *const u16, a: *mut u64, all: *mut u64, free: *mut u64) -> Bool {
        let p = if n.is_null() { PathBuf::from(".") } else { to_path(&wide(n)) };
        let Some((size, left)) = crate::monitor::disk_space(&p) else { return 0 };
        for (to, v) in [(a, left), (all, size), (free, left)] {
            if !to.is_null() {
                *to = v;
            }
        }
        1
    }
    fn GetVolumeInformationByHandleW(_h: u64, n: *mut u16, room: u32, serial: *mut u32, most: *mut u32, flags: *mut u32, fs: *mut u16, k: u32) -> Bool {
        GetVolumeInformationW(0, n, room, serial, most, flags, fs, k)
    }
    fn GetVolumePathNameW(_n: u64, to: *mut u16, room: u32) -> Bool { put_wide("C:\\", to, room as usize); 1 }
    fn GetVolumeInformationW(_r: u64, n: *mut u16, room: u32, serial: *mut u32, most: *mut u32, flags: *mut u32, fs: *mut u16, k: u32) -> Bool {
        cut_wide("SegOS", n, room as usize);
        cut_wide("NTFS", fs, k as usize);
        for (to, v) in [(serial, 0x5e60_5e60), (most, 255), (flags, 0x3)] {
            if !to.is_null() {
                *to = v;
            }
        }
        1
    }
}

/// Folders being read through a handle, and what of them is to come.
static READING: Mutex<Vec<(u64, VecDeque<Found>)>> = Mutex::new(Vec::new());

/// As many of a folder's entries as fit in `room` bytes.
unsafe fn entries(h: u64, f: &FileObject, kind: u32, to: *mut u8, room: usize) -> Bool {
    let mut all = lock(&READING);
    let had = all.iter().position(|r| r.0 == h);
    let at = match had {
        Some(i) if kind == 10 || kind == 14 => i,
        _ => {
            if let Some(i) = had {
                all.swap_remove(i);
            }
            let Some(list) = find(&format!("{}\\*", from_path(&f.path))) else {
                return 0;
            };
            all.push((h, list));
            all.len() - 1
        }
    };
    // With the file's number, or without.
    let head = if kind < 12 { 104 } else { 68 };
    let (mut from, mut last) = (0usize, None);
    while let Some(e) = all[at].1.front() {
        let name: Vec<u16> = e.name.encode_utf16().collect();
        let len = head + 2 * name.len();
        if from + len > room {
            if last.is_none() {
                set_error(234);
                return 0;
            }
            break;
        }
        let p = to.add(from);
        std::ptr::write_bytes(p, 0, head);
        let mut b = [0u8; 28];
        stat_head(&e.meta, &e.name, b.as_mut_ptr());
        let t = |i: usize| (b.as_ptr().add(4 + 8 * i) as *const u64).read_unaligned();
        *(p.add(8) as *mut [u64; 6]) =
            [t(0), t(1), t(2), t(2), e.meta.len(), e.meta.blocks() * 512];
        *(p.add(56) as *mut [u32; 2]) = [attributes(&e.meta, &e.name), 2 * name.len() as u32];
        if head == 104 {
            *(p.add(96) as *mut u64) = e.meta.ino();
        }
        std::ptr::copy_nonoverlapping(name.as_ptr(), p.add(head) as *mut u16, name.len());
        if let Some(l) = last {
            *(to.add(l) as *mut u32) = (from - l) as u32;
        }
        last = Some(from);
        from += (len + 7) & !7;
        all[at].1.pop_front();
    }
    if last.is_none() {
        all.swap_remove(at);
        set_error(18);
        return 0;
    }
    1
}

unsafe fn next(h: u64, to: *mut u8, wide: bool) -> Bool {
    let Some(Object::Find(l)) = sync::object(h) else {
        set_error(6);
        return 0;
    };
    match lock(&l).pop_front() {
        Some(f) => {
            give_found(&f, to, wide);
            1
        }
        None => {
            set_error(18);
            0
        }
    }
}

/// A handle that is closed is no longer read.
pub fn forget(h: u64) {
    lock(&READING).retain(|r| r.0 != h);
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
