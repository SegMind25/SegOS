//! The C library Windows programs use: msvcrt, and ucrt under its many
//! names.

use super::kernel::{self, Tm};
use super::printf::{self, Args, Source, format8, format16};
use super::sync::lock;
use super::*;
use std::arch::naked_asm;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};

unsafe extern "C" {
    fn isatty(fd: i32) -> i32;
    fn qsort(p: *mut u8, n: usize, size: usize, f: extern "C" fn(*const u8, *const u8) -> i32);
}

pub fn is_tty(fd: i32) -> bool {
    unsafe { isatty(fd) == 1 }
}

/// An open FILE.
struct Stream {
    file: Option<File>,
    fd: i32,
    out: Vec<u8>,
    inp: Vec<u8>,
    at: usize,
    /// Written at once (stderr), at each line (a terminal), or when full.
    each: u8,
    text: bool,
    append: bool,
    eof: bool,
    error: bool,
}

const FILES: usize = 256;
/// What a program sees of its FILEs: only their addresses matter.
static mut SHOWN: [[u64; 6]; FILES] = [[0; 6]; FILES];
static STREAMS: Mutex<Vec<Option<Arc<Mutex<Stream>>>>> = Mutex::new(Vec::new());

fn standard(fd: i32) -> Stream {
    let file = unsafe {
        let n = syscall(32, fd as i64);
        (n >= 0).then(|| File::from_raw_fd(n as i32))
    };
    let each = match fd {
        2 => 0,
        _ if is_tty(fd) => 1,
        _ => 2,
    };
    Stream {
        file,
        fd,
        out: Vec::new(),
        inp: Vec::new(),
        at: 0,
        each,
        text: true,
        append: false,
        eof: false,
        error: false,
    }
}

fn shown(i: usize) -> u64 {
    &raw const SHOWN as u64 + 48 * i as u64
}

fn stream(p: u64) -> Option<Arc<Mutex<Stream>>> {
    let i = (p.checked_sub(&raw const SHOWN as u64)? / 48) as usize;
    let mut all = lock(&STREAMS);
    if all.is_empty() {
        all.extend((0..3).map(|fd| Some(Arc::new(Mutex::new(standard(fd))))));
    }
    all.get(i)?.clone()
}

fn add(s: Stream) -> u64 {
    stream(shown(0));
    let mut all = lock(&STREAMS);
    let i = match all.iter().position(|s| s.is_none()) {
        Some(i) => i,
        None if all.len() < FILES => {
            all.push(None);
            all.len() - 1
        }
        None => return 0,
    };
    all[i] = Some(Arc::new(Mutex::new(s)));
    shown(i)
}

impl Stream {
    fn flush(&mut self) -> bool {
        let out = std::mem::take(&mut self.out);
        if out.is_empty() {
            return true;
        }
        let Some(f) = &mut self.file else {
            return false;
        };
        if self.append && self.fd > 2 {
            let _ = f.seek(SeekFrom::End(0));
        }
        let ok = f.write_all(&out).is_ok();
        self.error |= !ok;
        ok
    }

    fn write(&mut self, b: &[u8]) -> bool {
        if self.at < self.inp.len() {
            // It was read ahead: go back to where the program is.
            let back = (self.inp.len() - self.at) as i64;
            if let Some(f) = &mut self.file {
                let _ = f.seek(SeekFrom::Current(-back));
            }
        }
        self.inp.clear();
        self.at = 0;
        self.out.extend_from_slice(b);
        match self.each {
            0 => self.flush(),
            1 if b.contains(&b'\n') => self.flush(),
            _ if self.out.len() >= 65536 => self.flush(),
            _ => true,
        }
    }

    fn fill(&mut self) -> bool {
        self.flush();
        if self.fd == 0 {
            flush_standard();
        }
        let mut b = vec![0; 65536];
        let n = self.file.as_mut().map_or(Ok(0), |f| f.read(&mut b));
        match n {
            Ok(0) => self.eof = true,
            Ok(n) => {
                b.truncate(n);
                (self.inp, self.at) = (b, 0);
                return true;
            }
            Err(_) => self.error = true,
        }
        false
    }

    fn peek(&mut self) -> Option<u8> {
        if self.at >= self.inp.len() && !self.fill() {
            return None;
        }
        self.inp.get(self.at).copied()
    }

    fn seek(&mut self, to: SeekFrom) -> bool {
        self.flush();
        let to = match to {
            SeekFrom::Current(n) => SeekFrom::Current(n - (self.inp.len() - self.at) as i64),
            t => t,
        };
        self.inp.clear();
        (self.at, self.eof) = (0, false);
        self.file.as_mut().is_some_and(|f| f.seek(to).is_ok())
    }

    fn tell(&mut self) -> i64 {
        self.flush();
        let at = self.file.as_mut().and_then(|f| f.stream_position().ok());
        at.map_or(-1, |a| a as i64 - (self.inp.len() - self.at) as i64)
    }
}

impl Source for Stream {
    fn get(&mut self) -> Option<u8> {
        loop {
            let c = self.peek()?;
            self.at += 1;
            // A line of a Windows text file ends with two bytes.
            if c == b'\r' && self.text && self.peek() == Some(b'\n') {
                continue;
            }
            return Some(c);
        }
    }

    fn unget(&mut self, c: u8) {
        if self.at > 0 {
            self.at -= 1;
            self.inp[self.at] = c;
        } else {
            self.inp.insert(0, c);
        }
        self.eof = false;
    }
}

pub fn flush_all() {
    let all: Vec<_> = lock(&STREAMS).iter().flatten().cloned().collect();
    for s in all {
        if let Ok(mut s) = s.try_lock() {
            s.flush();
        }
    }
}

/// What printf holds goes out before what is written past it.
pub fn flush_standard() {
    let all: Vec<_> = lock(&STREAMS).iter().take(3).flatten().cloned().collect();
    for s in all {
        if let Ok(mut s) = s.try_lock() {
            s.flush();
        }
    }
}

fn put(p: u64, b: &[u8]) -> bool {
    stream(p).is_some_and(|s| lock(&s).write(b))
}

fn open(name: &str, mode: &str) -> u64 {
    let mut o = File::options();
    let plus = mode.contains('+');
    match mode.as_bytes().first() {
        Some(b'r') => o.read(true).write(plus),
        Some(b'w') => o.write(true).create(true).truncate(true).read(plus),
        Some(b'a') => o.append(true).create(true).read(plus),
        _ => {
            set_errno(22);
            return 0;
        }
    };
    if mode.contains('x') {
        o.create_new(true);
    }
    match o.open(to_path(name)) {
        Ok(f) => add(Stream {
            fd: f.as_raw_fd(),
            file: Some(f),
            each: 2,
            text: !mode.contains('b'),
            append: mode.starts_with('a'),
            ..standard(-1)
        }),
        Err(e) => {
            set_errno(e.raw_os_error().unwrap_or(5));
            fail(e);
            0
        }
    }
}

thread_local! {
    static ERRNO: Cell<i32> = const { Cell::new(0) };
    static TOKEN: Cell<u64> = const { Cell::new(0) };
    static TIME: Cell<[i32; 9]> = const { Cell::new([0; 9]) };
    static SEED: Cell<u32> = const { Cell::new(1) };
    static ORDER: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static TEXT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn set_errno(e: i32) {
    ERRNO.with(|c| c.set(e));
}

/// Text that stays until this thread's next.
fn text(s: String) -> *mut u8 {
    TEXT.with(|t| {
        let mut t = t.borrow_mut();
        *t = s.into_bytes();
        t.push(0);
        t.as_mut_ptr()
    })
}

/// A program's own functions to run at its end, the last first.
static AT_EXIT: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn run_at_exit() {
    // The list is free while one runs: it may add others.
    let next = || lock(&AT_EXIT).pop();
    while let Some(f) = next() {
        unsafe { std::mem::transmute::<u64, unsafe extern "win64" fn()>(f)() };
    }
}

fn leave(code: i32) -> ! {
    run_at_exit();
    flush_all();
    std::process::exit(code)
}

/// The program's arguments and environment as C wants them.
struct Given {
    argv: Vec<u64>,
    wargv: Vec<u64>,
    env: Vec<u64>,
    wenv: Vec<u64>,
}

static GIVEN: OnceLock<Given> = OnceLock::new();
static POINTERS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn given() -> &'static Given {
    GIVEN.get_or_init(|| {
        let env: Vec<String> = std::env::vars_os()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        let a = |v: &[String]| -> Vec<u64> {
            v.iter()
                .map(|s| {
                    Box::leak([s.as_bytes(), &[0]].concat().into_boxed_slice()).as_ptr() as u64
                })
                .chain([0])
                .collect()
        };
        let w = |v: &[String]| -> Vec<u64> {
            v.iter()
                .map(|s| Box::leak(utf16(s).into_boxed_slice()).as_ptr() as u64)
                .chain([0])
                .collect()
        };
        let args = &start().args;
        let g = Given {
            argv: a(args),
            wargv: w(args),
            env: a(&env),
            wenv: w(&env),
        };
        for (p, v) in POINTERS.iter().zip([&g.argv, &g.wargv, &g.env, &g.wenv]) {
            p.store(v.as_ptr() as u64, Relaxed);
        }
        g
    })
}

fn pointer(i: usize) -> u64 {
    given();
    &POINTERS[i] as *const AtomicU64 as u64
}

static ARGC: OnceLock<i32> = OnceLock::new();

fn argc() -> &'static i32 {
    ARGC.get_or_init(|| start().args.len() as i32)
}

unsafe fn chars<'a>(p: *const u16) -> &'a [u16] {
    let n = (0..).take_while(|&i| *p.add(i) != 0).count();
    std::slice::from_raw_parts(p, n)
}

/// strftime.
fn time_text(f: &str, t: &[i32; 9]) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let day = DAYS[t[6].rem_euclid(7) as usize];
    let month = MONTHS[t[4].rem_euclid(12) as usize];
    let h12 = (t[2] + 11) % 12 + 1;
    let half = if t[2] < 12 { "AM" } else { "PM" };
    let mut out = String::new();
    let mut c = f.chars();
    while let Some(x) = c.next() {
        if x != '%' {
            out.push(x);
            continue;
        }
        let x = c.next().filter(|&x| x != '#').or_else(|| c.next());
        let s = match x {
            Some('Y') => (t[5] + 1900).to_string(),
            Some('y') => format!("{:02}", t[5] % 100),
            Some('m') => format!("{:02}", t[4] + 1),
            Some('d') => format!("{:02}", t[3]),
            Some('e') => format!("{:2}", t[3]),
            Some('H') => format!("{:02}", t[2]),
            Some('I') => format!("{h12:02}"),
            Some('M') => format!("{:02}", t[1]),
            Some('S') => format!("{:02}", t[0]),
            Some('p') => half.into(),
            Some('A') => day.into(),
            Some('a') => day[..3].into(),
            Some('B') => month.into(),
            Some('b' | 'h') => month[..3].into(),
            Some('j') => format!("{:03}", t[7] + 1),
            Some('w') => t[6].to_string(),
            Some('F') => time_text("%Y-%m-%d", t),
            Some('T' | 'X') => time_text("%H:%M:%S", t),
            Some('R') => time_text("%H:%M", t),
            Some('D' | 'x') => time_text("%m/%d/%y", t),
            Some('c') => time_text("%a %b %e %H:%M:%S %Y", t),
            Some('n') => "\n".into(),
            Some('t') => "\t".into(),
            Some('%') => "%".into(),
            Some('Z') => "UTC".into(),
            Some('z') => {
                let o = crate::theme::offset();
                format!(
                    "{}{:02}{:02}",
                    if o < 0 { '-' } else { '+' },
                    o.abs() / 60,
                    o.abs() % 60
                )
            }
            _ => String::new(),
        };
        out.push_str(&s);
    }
    out
}

fn seconds(t: &mut [i32; 9], zone: i64) -> i64 {
    let (y, m) = (
        t[5] as i64 + 1900 + (t[4] as i64).div_euclid(12),
        (t[4] as i64).rem_euclid(12),
    );
    let days = kernel::days_to(y, m + 1, 1) + t[3] as i64 - 1;
    let s = days * 86400 + t[2] as i64 * 3600 + t[1] as i64 * 60 + t[0] as i64;
    *t = kernel::civil(s).f;
    s - zone
}

extern "C" fn by_order(a: *const u8, b: *const u8) -> i32 {
    let (f, ctx) = ORDER.with(|o| o.get());
    unsafe {
        if ctx != 0 {
            let f: unsafe extern "win64" fn(u64, *const u8, *const u8) -> i32 =
                std::mem::transmute(f);
            return f(ctx, a, b);
        }
        std::mem::transmute::<u64, unsafe extern "win64" fn(*const u8, *const u8) -> i32>(f)(a, b)
    }
}

unsafe fn read_line(p: u64, room: usize) -> Option<Vec<u8>> {
    let s = stream(p)?;
    let mut s = lock(&s);
    let mut v = Vec::new();
    while v.len() < room {
        let Some(c) = s.get() else { break };
        v.push(c);
        if c == b'\n' {
            break;
        }
    }
    (!v.is_empty()).then_some(v)
}

/// Puts formatted text in a buffer; negative if it does not fit.
unsafe fn give(v: &[u8], to: *mut u8, room: usize) -> i32 {
    if to.is_null() || room == 0 {
        return v.len() as i32;
    }
    let n = v.len().min(room - 1);
    std::ptr::copy_nonoverlapping(v.as_ptr(), to, n);
    *to.add(n) = 0;
    v.len() as i32
}

unsafe fn give16(v: &[u16], to: *mut u16, room: usize) -> i32 {
    if to.is_null() || room == 0 {
        return v.len() as i32;
    }
    let n = v.len().min(room - 1);
    std::ptr::copy_nonoverlapping(v.as_ptr(), to, n);
    *to.add(n) = 0;
    v.len() as i32
}

unsafe fn put16(p: u64, v: &[u16]) -> i32 {
    put(p, String::from_utf16_lossy(v).as_bytes());
    v.len() as i32
}

unsafe fn scan_file(p: u64, f: *const u8, a: *const u64) -> i32 {
    let Some(s) = stream(p) else { return -1 };
    printf::scan(&mut *lock(&s), bytes(f), &mut Args(a))
}

/// `memcmp` as the difference of the first bytes that differ.
fn differ(a: impl Iterator<Item = u8>, mut b: impl Iterator<Item = u8>) -> i32 {
    for x in a {
        let y = b.next().unwrap_or(0);
        if x != y {
            return x as i32 - y as i32;
        }
        if x == 0 {
            break;
        }
    }
    0
}

unsafe fn from(p: *const u8) -> impl Iterator<Item = u8> {
    (0..).map(move |i| *p.add(i))
}

unsafe fn from16(p: *const u16) -> impl Iterator<Item = u16> {
    (0..).map(move |i| *p.add(i))
}

fn differ16(a: impl Iterator<Item = u16>, mut b: impl Iterator<Item = u16>) -> i32 {
    for x in a {
        let y = b.next().unwrap_or(0);
        if x != y {
            return if x < y { -1 } else { 1 };
        }
        if x == 0 {
            break;
        }
    }
    0
}

unsafe fn end(p: u64, to: *mut u64, used: usize) {
    if !to.is_null() {
        *to = p + used as u64;
    }
}

unsafe fn number16(p: *const u16, to: *mut u64, base: i32) -> i128 {
    let s: Vec<u8> = chars(p).iter().map(|&c| c.min(255) as u8).collect();
    let (v, n) = printf::integer(&s, base as u32);
    end(p as u64, to, 2 * n);
    v
}

fn time_of(t: i64, zone: bool) -> *mut i32 {
    let tm: Tm = if zone {
        kernel::local(t)
    } else {
        kernel::civil(t)
    };
    TIME.with(|c| {
        c.set(tm.f);
        c.as_ptr() as *mut i32
    })
}

static ONE_CHAR: [u8; 2] = *b".\0";

/// `struct lconv`, as in the C locale.
#[allow(dead_code)] // the program reads it
pub struct Lconv(pub [u64; 10], pub [i8; 14]);
unsafe impl Sync for Lconv {}

fn lconv() -> &'static Lconv {
    static L: OnceLock<Lconv> = OnceLock::new();
    L.get_or_init(|| {
        let empty = &ONE_CHAR[1] as *const u8 as u64;
        let mut p = [empty; 10];
        p[0] = ONE_CHAR.as_ptr() as u64;
        Lconv(p, [127; 14])
    })
}

static MODE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

api! { table;
    fn malloc(n: usize) -> u64 { kernel::heap(0, n, false) }
    fn calloc(a: usize, b: usize) -> u64 { a.checked_mul(b).map_or(0, |n| kernel::heap(0, n, true)) }
    fn realloc(p: u64, n: usize) -> u64 {
        if n == 0 && p != 0 {
            kernel::heap_free(p);
            return 0;
        }
        kernel::heap(p, n, false)
    }
    fn free(p: u64) { kernel::heap_free(p) }
    fn _msize(p: u64) -> usize { kernel::heap_size(p) }
    fn _aligned_malloc(n: usize, a: usize) -> u64 {
        // The true address is kept before the aligned one.
        let a = a.max(16);
        let p = kernel::heap(0, n + a + 8, false);
        if p == 0 {
            return 0;
        }
        let at = (p + 8 + a as u64 - 1) & !(a as u64 - 1);
        *((at - 8) as *mut u64) = p;
        at
    }
    fn _aligned_free(p: u64) {
        if p != 0 {
            kernel::heap_free(*((p - 8) as *const u64));
        }
    }

    fn exit(code: i32) { leave(code) }
    fn _exit(code: i32) { flush_all(); std::process::exit(code) }
    fn _Exit(code: i32) { flush_all(); std::process::exit(code) }
    fn quick_exit(code: i32) { flush_all(); std::process::exit(code) }
    fn abort() { stop("it gave up (abort)") }
    fn terminate() { stop("it gave up (terminate)") }
    fn _amsg_exit(n: i32) { stop(&format!("C runtime error {n}")) }
    fn _cexit() { run_at_exit(); flush_all(); }
    fn _c_exit() { flush_all(); }
    fn _assert(what: *const u8, file: *const u8, line: u32) {
        stop(&format!("assertion failed: {}, {} line {line}", narrow(what), narrow(file)))
    }
    fn _wassert(what: *const u16, file: *const u16, line: u32) {
        stop(&format!("assertion failed: {}, {} line {line}", wide(what), wide(file)))
    }
    fn _invalid_parameter_noinfo() {}
    fn _invalid_parameter_noinfo_noreturn() { stop("a wrong argument to a C function") }
    fn __dllonexit(f: u64, _a: u64, _b: u64) -> u64 { _onexit(f) }
    fn _onexit(f: u64) -> u64 { lock(&AT_EXIT).push(f); f }
    fn atexit(f: u64) -> i32 { lock(&AT_EXIT).push(f); 0 }
    fn _crt_atexit(f: u64) -> i32 { lock(&AT_EXIT).push(f); 0 }
    fn _crt_at_quick_exit(_f: u64) -> i32 { 0 }
    fn _initialize_onexit_table(p: *mut [u64; 3]) -> i32 { *p = [0; 3]; 0 }
    fn _register_onexit_function(_p: u64, f: u64) -> i32 { lock(&AT_EXIT).push(f); 0 }
    fn _execute_onexit_table(_p: u64) -> i32 { run_at_exit(); 0 }
    fn _initterm(a: *const u64, b: *const u64) {
        let mut a = a;
        while a < b {
            if *a != 0 {
                std::mem::transmute::<u64, unsafe extern "win64" fn()>(*a)();
            }
            a = a.add(1);
        }
    }
    fn _initterm_e(a: *const u64, b: *const u64) -> i32 {
        let mut a = a;
        while a < b {
            if *a != 0 {
                let r = std::mem::transmute::<u64, unsafe extern "win64" fn() -> i32>(*a)();
                if r != 0 {
                    return r;
                }
            }
            a = a.add(1);
        }
        0
    }
    fn __getmainargs(n: *mut i32, a: *mut u64, e: *mut u64, _w: i32, _s: u64) -> i32 {
        (*n, *a, *e) = (*argc(), given().argv.as_ptr() as u64, given().env.as_ptr() as u64);
        0
    }
    fn __wgetmainargs(n: *mut i32, a: *mut u64, e: *mut u64, _w: i32, _s: u64) -> i32 {
        (*n, *a, *e) = (*argc(), given().wargv.as_ptr() as u64, given().wenv.as_ptr() as u64);
        0
    }
    fn __p___argc() -> *const i32 { argc() }
    fn __p___argv() -> u64 { pointer(0) }
    fn __p___wargv() -> u64 { pointer(1) }
    fn __p__environ() -> u64 { pointer(2) }
    fn __p__wenviron() -> u64 { pointer(3) }
    fn _get_initial_narrow_environment() -> *const u64 { given().env.as_ptr() }
    fn _get_initial_wide_environment() -> *const u64 { given().wenv.as_ptr() }
    fn _configure_narrow_argv(_m: i32) -> i32 { 0 }
    fn _configure_wide_argv(_m: i32) -> i32 { 0 }
    fn _initialize_narrow_environment() -> i32 { 0 }
    fn _initialize_wide_environment() -> i32 { 0 }
    fn _get_wide_winmain_command_line() -> *const u16 { kernel::GetCommandLineW() }
    fn _get_narrow_winmain_command_line() -> *const u8 { kernel::GetCommandLineA() }
    fn __p__commode() -> *const AtomicU64 { &MODE[0] }
    fn __p__fmode() -> *const AtomicU64 { &MODE[1] }
    fn _set_fmode(_m: i32) -> i32 { 0 }
    fn _set_new_mode(_m: i32) -> i32 { 0 }
    fn _set_app_type(_t: i32) {}
    fn __set_app_type(_t: i32) {}
    fn __setusermatherr(_f: u64) {}
    fn _configthreadlocale(_m: i32) -> i32 { 0 }
    fn _seh_filter_exe(_c: u32, _p: u64) -> i32 { 0 }
    fn _XcptFilter(_c: u32, _p: u64) -> i32 { 0 }
    fn _set_invalid_parameter_handler(_f: u64) -> u64 { 0 }
    fn _set_abort_behavior(_a: u32, _b: u32) -> u32 { 0 }
    fn _set_error_mode(_m: i32) -> i32 { 0 }
    fn _controlfp(_n: u32, _m: u32) -> u32 { 0x9001f }
    fn _controlfp_s(to: *mut u32, _n: u32, _m: u32) -> i32 { if !to.is_null() { *to = 0x9001f; } 0 }
    fn _fpreset() {}
    fn signal(_s: i32, _f: u64) -> u64 { 0 }
    fn raise(s: i32) -> i32 { if s == 22 { abort() } 0 }
    fn _errno() -> *mut i32 { ERRNO.with(|c| c.as_ptr()) }
    fn _get_errno(to: *mut i32) -> i32 { *to = ERRNO.with(|c| c.get()); 0 }
    fn _set_errno(e: i32) -> i32 { set_errno(e); 0 }
    fn __doserrno() -> *mut i32 { ERRNO.with(|c| c.as_ptr()) }
    fn strerror(e: i32) -> *mut u8 {
        let s = std::io::Error::from_raw_os_error(e).to_string();
        text(s.split(" (os error").next().unwrap_or("").into())
    }
    fn perror(p: *const u8) {
        let e = narrow(strerror(ERRNO.with(|c| c.get())));
        put(shown(2), format!("{}: {e}\n", narrow(p)).as_bytes());
    }
    fn getenv(n: *const u8) -> *mut u8 {
        kernel::variable(&narrow(n)).map_or(std::ptr::null_mut(), |v| {
            Box::leak([v.as_bytes(), &[0]].concat().into_boxed_slice()).as_mut_ptr()
        })
    }
    fn _wgetenv(n: *const u16) -> *mut u16 {
        kernel::variable(&wide(n)).map_or(std::ptr::null_mut(), |v| Box::leak(utf16(&v).into_boxed_slice()).as_mut_ptr())
    }
    fn _putenv(s: *const u8) -> i32 {
        let s = narrow(s);
        let Some((k, v)) = s.split_once('=') else { return -1 };
        kernel::SetEnvironmentVariableA([k.as_bytes(), &[0]].concat().as_ptr(), [v.as_bytes(), &[0]].concat().as_ptr()) - 1
    }
    fn system(c: *const u8) -> i32 {
        flush_all();
        if c.is_null() {
            return 1;
        }
        let c = narrow(c);
        let c = match c.trim() {
            // What nearly every console program ends with.
            "pause" => "printf 'Press Enter to continue . . . '; read x".to_string(),
            "cls" => "clear".into(),
            _ => c.replace('\\', "/"),
        };
        std::process::Command::new("sh").arg("-c").arg(c).status().map_or(-1, |s| s.code().unwrap_or(-1))
    }
    fn _lock(_n: i32) {}
    fn _unlock(_n: i32) {}
    fn _lock_file(_p: u64) {}
    fn _unlock_file(_p: u64) {}
    fn ___lc_codepage_func() -> u32 { 65001 }
    fn ___mb_cur_max_func() -> i32 { 4 }
    fn setlocale(_c: i32, _n: u64) -> *const u8 { c"C".as_ptr() as _ }
    fn _wsetlocale(_c: i32, _n: u64) -> *const u16 { [67u16, 0].as_ptr() }
    fn localeconv() -> *const Lconv { lconv() }
    fn _getpid() -> i32 { std::process::id() as i32 }

    fn __iob_func() -> u64 { shown(0) }
    fn __acrt_iob_func(i: u32) -> u64 { shown(i as usize) }
    fn fopen(n: *const u8, m: *const u8) -> u64 { open(&narrow(n), &narrow(m)) }
    fn _fsopen(n: *const u8, m: *const u8, _s: i32) -> u64 { open(&narrow(n), &narrow(m)) }
    fn _wfopen(n: *const u16, m: *const u16) -> u64 { open(&wide(n), &wide(m)) }
    fn fopen_s(to: *mut u64, n: *const u8, m: *const u8) -> i32 {
        *to = fopen(n, m);
        if *to == 0 { ERRNO.with(|c| c.get()) } else { 0 }
    }
    fn _wfopen_s(to: *mut u64, n: *const u16, m: *const u16) -> i32 {
        *to = _wfopen(n, m);
        if *to == 0 { ERRNO.with(|c| c.get()) } else { 0 }
    }
    fn fclose(p: u64) -> i32 {
        let Some(s) = stream(p) else { return -1 };
        let ok = lock(&s).flush();
        let i = ((p - &raw const SHOWN as u64) / 48) as usize;
        if i > 2 {
            lock(&STREAMS)[i] = None;
        }
        if ok { 0 } else { -1 }
    }
    fn fflush(p: u64) -> i32 {
        if p == 0 {
            flush_all();
            return 0;
        }
        stream(p).map_or(-1, |s| lock(&s).flush() as i32 - 1)
    }
    fn fread(to: *mut u8, size: usize, n: usize, p: u64) -> usize {
        let Some(s) = stream(p) else { return 0 };
        let mut s = lock(&s);
        let all = size * n;
        let mut got = 0;
        while got < all {
            let Some(c) = s.get() else { break };
            *to.add(got) = c;
            got += 1;
        }
        got.checked_div(size).unwrap_or(0)
    }
    fn fwrite(q: *const u8, size: usize, n: usize, p: u64) -> usize {
        if size * n == 0 {
            return 0;
        }
        if put(p, std::slice::from_raw_parts(q, size * n)) { n } else { 0 }
    }
    fn fputs(q: *const u8, p: u64) -> i32 { put(p, bytes(q)) as i32 - 1 }
    fn fputws(q: *const u16, p: u64) -> i32 { put(p, wide(q).as_bytes()) as i32 - 1 }
    fn puts(q: *const u8) -> i32 { put(shown(1), &[bytes(q), b"\n"].concat()) as i32 - 1 }
    fn _putws(q: *const u16) -> i32 { put(shown(1), (wide(q) + "\n").as_bytes()) as i32 - 1 }
    fn fputc(c: i32, p: u64) -> i32 { if put(p, &[c as u8]) { c & 0xff } else { -1 } }
    fn putc(c: i32, p: u64) -> i32 { fputc(c, p) }
    fn putchar(c: i32) -> i32 { fputc(c, shown(1)) }
    fn fputwc(c: u16, p: u64) -> u16 { put(p, String::from_utf16_lossy(&[c]).as_bytes()); c }
    fn putwchar(c: u16) -> u16 { fputwc(c, shown(1)) }
    fn fgetc(p: u64) -> i32 { stream(p).and_then(|s| lock(&s).get()).map_or(-1, |c| c as i32) }
    fn getc(p: u64) -> i32 { fgetc(p) }
    fn getchar() -> i32 { fgetc(shown(0)) }
    fn _getch() -> i32 { fgetc(shown(0)) }
    fn _kbhit() -> i32 { 0 }
    fn ungetc(c: i32, p: u64) -> i32 {
        if c >= 0 && let Some(s) = stream(p) {
            lock(&s).unget(c as u8);
            return c;
        }
        -1
    }
    fn fgets(to: *mut u8, n: i32, p: u64) -> *mut u8 {
        match read_line(p, n.max(1) as usize - 1) {
            Some(v) => { give(&v, to, n as usize); to }
            None => std::ptr::null_mut(),
        }
    }
    fn fgetws(to: *mut u16, n: i32, p: u64) -> *mut u16 {
        match read_line(p, n.max(1) as usize - 1) {
            Some(v) => { cut_wide(&String::from_utf8_lossy(&v), to, n as usize); to }
            None => std::ptr::null_mut(),
        }
    }
    fn gets(to: *mut u8) -> *mut u8 {
        match read_line(shown(0), 1 << 20) {
            Some(v) => { give(v.strip_suffix(b"\n").unwrap_or(&v), to, 1 << 20); to }
            None => std::ptr::null_mut(),
        }
    }
    fn gets_s(to: *mut u8, n: usize) -> *mut u8 {
        match read_line(shown(0), n) {
            Some(v) => { give(v.strip_suffix(b"\n").unwrap_or(&v), to, n); to }
            None => std::ptr::null_mut(),
        }
    }
    fn feof(p: u64) -> i32 { stream(p).map_or(0, |s| lock(&s).eof as i32) }
    fn ferror(p: u64) -> i32 { stream(p).map_or(0, |s| lock(&s).error as i32) }
    fn clearerr(p: u64) { if let Some(s) = stream(p) { let mut s = lock(&s); (s.eof, s.error) = (false, false); } }
    fn fseek(p: u64, by: i32, how: i32) -> i32 { _fseeki64(p, by as i64, how) }
    fn _fseeki64(p: u64, by: i64, how: i32) -> i32 {
        let to = match how {
            0 => SeekFrom::Start(by.max(0) as u64),
            1 => SeekFrom::Current(by),
            _ => SeekFrom::End(by),
        };
        stream(p).map_or(-1, |s| lock(&s).seek(to) as i32 - 1)
    }
    fn ftell(p: u64) -> i32 { _ftelli64(p) as i32 }
    fn _ftelli64(p: u64) -> i64 { stream(p).map_or(-1, |s| lock(&s).tell()) }
    fn fgetpos(p: u64, to: *mut i64) -> i32 { *to = _ftelli64(p); (*to < 0) as i32 }
    fn fsetpos(p: u64, at: *const i64) -> i32 { _fseeki64(p, *at, 0) }
    fn rewind(p: u64) { _fseeki64(p, 0, 0); clearerr(p) }
    fn setvbuf(p: u64, _b: u64, m: i32, _n: usize) -> i32 {
        if let Some(s) = stream(p) {
            lock(&s).each = match m { 4 => 0, 0x40 => 1, _ => 2 };
        }
        0
    }
    fn setbuf(p: u64, b: u64) { setvbuf(p, b, if b == 0 { 4 } else { 0 }, 0); }
    fn _fileno(p: u64) -> i32 { stream(p).map_or(-1, |s| lock(&s).fd) }
    fn fileno(p: u64) -> i32 { _fileno(p) }
    fn _isatty(fd: i32) -> i32 { isatty(fd) }
    fn _setmode(_fd: i32, _m: i32) -> i32 { 0x4000 }
    fn _get_osfhandle(fd: i32) -> i64 {
        match fd {
            0..=2 => kernel::GetStdHandle((-10 - fd) as u32) as i64,
            _ => -1,
        }
    }
    fn remove(n: *const u8) -> i32 { done(std::fs::remove_file(to_path(&narrow(n)))) - 1 }
    fn _unlink(n: *const u8) -> i32 { remove(n) }
    fn _wremove(n: *const u16) -> i32 { done(std::fs::remove_file(to_path(&wide(n)))) - 1 }
    fn _wunlink(n: *const u16) -> i32 { _wremove(n) }
    fn rename(a: *const u8, b: *const u8) -> i32 {
        done(std::fs::rename(to_path(&narrow(a)), to_path(&narrow(b)))) - 1
    }
    fn _mkdir(n: *const u8) -> i32 { done(std::fs::create_dir(to_path(&narrow(n)))) - 1 }
    fn _rmdir(n: *const u8) -> i32 { done(std::fs::remove_dir(to_path(&narrow(n)))) - 1 }
    fn _chdir(n: *const u8) -> i32 { done(std::env::set_current_dir(to_path(&narrow(n)))) - 1 }
    fn _getcwd(to: *mut u8, n: i32) -> *mut u8 {
        let d = from_path(&std::env::current_dir().unwrap_or_default());
        let to = if to.is_null() { kernel::heap(0, d.len() + 1, false) as *mut u8 } else { to };
        give(d.as_bytes(), to, (n as usize).max(d.len() + 1));
        to
    }
    fn _access(n: *const u8, m: i32) -> i32 {
        let p = [to_path(&narrow(n)).as_os_str().as_encoded_bytes(), &[0]].concat();
        syscall(21, p.as_ptr(), m as i64) as i32
    }
    fn tmpfile() -> u64 {
        let fd = syscall(319, c"tmpfile".as_ptr(), 1i64);
        if fd < 0 {
            return 0;
        }
        add(Stream { file: Some(File::from_raw_fd(fd as i32)), each: 2, text: false, ..standard(-1) })
    }
    fn _open(n: *const u8, f: i32, _m: i32) -> i32 {
        let mut o = File::options();
        o.read(f & 3 != 1).write(f & 3 != 0).append(f & 8 != 0);
        o.create(f & 0x100 != 0 && f & 3 != 0).truncate(f & 0x200 != 0 && f & 3 != 0);
        match o.open(to_path(&narrow(n))) {
            Ok(f) => f.into_raw_fd(),
            Err(e) => { set_errno(e.raw_os_error().unwrap_or(5)); -1 }
        }
    }
    fn _close(fd: i32) -> i32 { syscall(3, fd as i64) as i32 }
    fn _read(fd: i32, to: u64, n: u32) -> i32 { syscall(0, fd as i64, to, n as u64) as i32 }
    fn _write(fd: i32, p: u64, n: u32) -> i32 { flush_standard(); syscall(1, fd as i64, p, n as u64) as i32 }
    fn _lseeki64(fd: i32, by: i64, how: i32) -> i64 { syscall(8, fd as i64, by, how as i64) }

    fn __stdio_common_vfprintf(_o: u64, p: u64, f: *const u8, _l: u64, a: *const u64) -> i32 {
        let v = format8(f, &mut Args(a));
        if put(p, &v) { v.len() as i32 } else { -1 }
    }
    fn __stdio_common_vfwprintf(_o: u64, p: u64, f: *const u16, _l: u64, a: *const u64) -> i32 {
        put16(p, &format16(f, &mut Args(a)))
    }
    fn __stdio_common_vsprintf(o: u64, to: *mut u8, n: usize, f: *const u8, _l: u64, a: *const u64) -> i32 {
        let v = format8(f, &mut Args(a));
        let r = give(&v, to, n);
        // Only standard snprintf says how much there would have been.
        if o & 2 == 0 && n != 0 && v.len() >= n { -1 } else { r }
    }
    fn __stdio_common_vsnprintf_s(_o: u64, to: *mut u8, n: usize, _c: usize, f: *const u8, _l: u64, a: *const u64) -> i32 {
        let v = format8(f, &mut Args(a));
        let r = give(&v, to, n);
        if v.len() >= n { -1 } else { r }
    }
    fn __stdio_common_vsprintf_s(_o: u64, to: *mut u8, n: usize, f: *const u8, _l: u64, a: *const u64) -> i32 {
        give(&format8(f, &mut Args(a)), to, n)
    }
    fn __stdio_common_vswprintf(_o: u64, to: *mut u16, n: usize, f: *const u16, _l: u64, a: *const u64) -> i32 {
        let v = format16(f, &mut Args(a));
        let r = give16(&v, to, n);
        if n != 0 && v.len() >= n { -1 } else { r }
    }
    fn __stdio_common_vswprintf_s(_o: u64, to: *mut u16, n: usize, f: *const u16, _l: u64, a: *const u64) -> i32 {
        give16(&format16(f, &mut Args(a)), to, n)
    }
    fn __stdio_common_vsscanf(_o: u64, s: *const u8, n: usize, f: *const u8, _l: u64, a: *const u64) -> i32 {
        let b = bytes(s);
        printf::scan(&mut (&b[..b.len().min(n)], 0), bytes(f), &mut Args(a))
    }
    fn __stdio_common_vfscanf(_o: u64, p: u64, f: *const u8, _l: u64, a: *const u64) -> i32 { scan_file(p, f, a) }
    fn vprintf(f: *const u8, a: *const u64) -> i32 { __stdio_common_vfprintf(0, shown(1), f, 0, a) }
    fn vfprintf(p: u64, f: *const u8, a: *const u64) -> i32 { __stdio_common_vfprintf(0, p, f, 0, a) }
    fn vfwprintf(p: u64, f: *const u16, a: *const u64) -> i32 { __stdio_common_vfwprintf(0, p, f, 0, a) }
    fn vwprintf(f: *const u16, a: *const u64) -> i32 { __stdio_common_vfwprintf(0, shown(1), f, 0, a) }
    fn vsprintf(to: *mut u8, f: *const u8, a: *const u64) -> i32 { give(&format8(f, &mut Args(a)), to, usize::MAX) }
    fn vsnprintf(to: *mut u8, n: usize, f: *const u8, a: *const u64) -> i32 { give(&format8(f, &mut Args(a)), to, n) }
    fn _vsnprintf(to: *mut u8, n: usize, f: *const u8, a: *const u64) -> i32 { __stdio_common_vsprintf(0, to, n, f, 0, a) }
    fn _vsnwprintf(to: *mut u16, n: usize, f: *const u16, a: *const u64) -> i32 { __stdio_common_vswprintf(0, to, n, f, 0, a) }
    fn vswprintf_s(to: *mut u16, n: usize, f: *const u16, a: *const u64) -> i32 { give16(&format16(f, &mut Args(a)), to, n) }
    fn wvsprintfW(to: *mut u16, f: *const u16, a: *const u64) -> i32 { give16(&format16(f, &mut Args(a)), to, 1025) }
    fn wvsprintfA(to: *mut u8, f: *const u8, a: *const u64) -> i32 { give(&format8(f, &mut Args(a)), to, 1025) }

    fn memcpy(to: *mut u8, p: *const u8, n: usize) -> *mut u8 { std::ptr::copy(p, to, n); to }
    fn memmove(to: *mut u8, p: *const u8, n: usize) -> *mut u8 { std::ptr::copy(p, to, n); to }
    fn memcpy_s(to: *mut u8, room: usize, p: *const u8, n: usize) -> i32 { std::ptr::copy(p, to, n.min(room)); 0 }
    fn memset(to: *mut u8, c: i32, n: usize) -> *mut u8 { std::ptr::write_bytes(to, c as u8, n); to }
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
        part(a, n).cmp(part(b, n)) as i32
    }
    fn memchr(p: *const u8, c: i32, n: usize) -> *const u8 {
        (0..n).map(|i| p.add(i)).find(|&q| *q == c as u8).unwrap_or(std::ptr::null())
    }
    fn strlen(p: *const u8) -> usize { bytes(p).len() }
    fn strnlen(p: *const u8, n: usize) -> usize { from(p).take(n).take_while(|&c| c != 0).count() }
    fn strcpy(to: *mut u8, p: *const u8) -> *mut u8 { std::ptr::copy(p, to, bytes(p).len() + 1); to }
    fn strcpy_s(to: *mut u8, n: usize, p: *const u8) -> i32 { give(bytes(p), to, n); 0 }
    fn strcat(to: *mut u8, p: *const u8) -> *mut u8 { strcpy(to.add(bytes(to).len()), p); to }
    fn strcat_s(to: *mut u8, n: usize, p: *const u8) -> i32 { let l = bytes(to).len(); give(bytes(p), to.add(l), n - l); 0 }
    fn strncpy(to: *mut u8, p: *const u8, n: usize) -> *mut u8 {
        let l = strnlen(p, n);
        std::ptr::copy(p, to, l);
        std::ptr::write_bytes(to.add(l), 0, n - l);
        to
    }
    fn strncpy_s(to: *mut u8, room: usize, p: *const u8, n: usize) -> i32 {
        let l = strnlen(p, n);
        give(std::slice::from_raw_parts(p, l), to, room);
        0
    }
    fn strncat(to: *mut u8, p: *const u8, n: usize) -> *mut u8 {
        let l = strnlen(p, n);
        give(std::slice::from_raw_parts(p, l), to.add(bytes(to).len()), l + 1);
        to
    }
    fn strcmp(a: *const u8, b: *const u8) -> i32 { differ(from(a), from(b)) }
    fn strcoll(a: *const u8, b: *const u8) -> i32 { differ(from(a), from(b)) }
    fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32 { differ(from(a).take(n), from(b)) }
    fn _stricmp(a: *const u8, b: *const u8) -> i32 {
        differ(from(a).map(|c| c.to_ascii_lowercase()), from(b).map(|c| c.to_ascii_lowercase()))
    }
    fn stricmp(a: *const u8, b: *const u8) -> i32 { _stricmp(a, b) }
    fn _strnicmp(a: *const u8, b: *const u8, n: usize) -> i32 {
        differ(from(a).take(n).map(|c| c.to_ascii_lowercase()), from(b).map(|c| c.to_ascii_lowercase()))
    }
    fn strchr(p: *const u8, c: i32) -> *const u8 {
        (0..=bytes(p).len()).map(|i| p.add(i)).find(|&q| *q == c as u8).unwrap_or(std::ptr::null())
    }
    fn strrchr(p: *const u8, c: i32) -> *const u8 {
        (0..=bytes(p).len()).rev().map(|i| p.add(i)).find(|&q| *q == c as u8).unwrap_or(std::ptr::null())
    }
    fn strstr(p: *const u8, q: *const u8) -> *const u8 {
        let (a, b) = (bytes(p), bytes(q));
        if b.is_empty() {
            return p;
        }
        a.windows(b.len()).position(|w| w == b).map_or(std::ptr::null(), |i| p.add(i))
    }
    fn strspn(p: *const u8, set: *const u8) -> usize { bytes(p).iter().take_while(|c| bytes(set).contains(c)).count() }
    fn strcspn(p: *const u8, set: *const u8) -> usize { bytes(p).iter().take_while(|c| !bytes(set).contains(c)).count() }
    fn strpbrk(p: *const u8, set: *const u8) -> *const u8 {
        let n = strcspn(p, set);
        if *p.add(n) == 0 { std::ptr::null() } else { p.add(n) }
    }
    fn strtok(p: *mut u8, set: *const u8) -> *mut u8 {
        let mut at = TOKEN.with(|t| t.get()) as *mut u8;
        let r = strtok_s(p, set, &mut at);
        TOKEN.with(|t| t.set(at as u64));
        r
    }
    fn strtok_s(p: *mut u8, set: *const u8, at: *mut *mut u8) -> *mut u8 {
        let p = if p.is_null() { *at } else { p };
        if p.is_null() {
            return p;
        }
        let p = p.add(strspn(p, set));
        if *p == 0 {
            *at = std::ptr::null_mut();
            return std::ptr::null_mut();
        }
        let e = p.add(strcspn(p, set));
        *at = if *e == 0 { e } else { *e = 0; e.add(1) };
        p
    }
    fn _strdup(p: *const u8) -> *mut u8 { strcpy(kernel::heap(0, bytes(p).len() + 1, false) as _, p) }
    fn strdup(p: *const u8) -> *mut u8 { _strdup(p) }
    fn _strlwr(p: *mut u8) -> *mut u8 { (0..bytes(p).len()).for_each(|i| *p.add(i) = (*p.add(i)).to_ascii_lowercase()); p }
    fn _strupr(p: *mut u8) -> *mut u8 { (0..bytes(p).len()).for_each(|i| *p.add(i) = (*p.add(i)).to_ascii_uppercase()); p }
    fn wcslen(p: *const u16) -> usize { chars(p).len() }
    fn wcsnlen(p: *const u16, n: usize) -> usize { from16(p).take(n).take_while(|&c| c != 0).count() }
    fn wcscpy(to: *mut u16, p: *const u16) -> *mut u16 { std::ptr::copy(p, to, chars(p).len() + 1); to }
    fn wcscpy_s(to: *mut u16, n: usize, p: *const u16) -> i32 { give16(chars(p), to, n); 0 }
    fn wcscat(to: *mut u16, p: *const u16) -> *mut u16 { wcscpy(to.add(chars(to).len()), p); to }
    fn wcscat_s(to: *mut u16, n: usize, p: *const u16) -> i32 { let l = chars(to).len(); give16(chars(p), to.add(l), n - l); 0 }
    fn wcsncpy(to: *mut u16, p: *const u16, n: usize) -> *mut u16 {
        let l = wcsnlen(p, n);
        std::ptr::copy(p, to, l);
        std::ptr::write_bytes(to.add(l), 0, n - l);
        to
    }
    fn wcscmp(a: *const u16, b: *const u16) -> i32 { differ16(from16(a), from16(b)) }
    fn wcsncmp(a: *const u16, b: *const u16, n: usize) -> i32 { differ16(from16(a).take(n), from16(b)) }
    fn _wcsicmp(a: *const u16, b: *const u16) -> i32 { differ16(from16(a).map(nls::lower), from16(b).map(nls::lower)) }
    fn _wcsnicmp(a: *const u16, b: *const u16, n: usize) -> i32 {
        differ16(from16(a).take(n).map(nls::lower), from16(b).map(nls::lower))
    }
    fn wcschr(p: *const u16, c: u16) -> *const u16 {
        (0..=chars(p).len()).map(|i| p.add(i)).find(|&q| *q == c).unwrap_or(std::ptr::null())
    }
    fn wcsrchr(p: *const u16, c: u16) -> *const u16 {
        (0..=chars(p).len()).rev().map(|i| p.add(i)).find(|&q| *q == c).unwrap_or(std::ptr::null())
    }
    fn wcsstr(p: *const u16, q: *const u16) -> *const u16 {
        let (a, b) = (chars(p), chars(q));
        if b.is_empty() {
            return p;
        }
        a.windows(b.len()).position(|w| w == b).map_or(std::ptr::null(), |i| p.add(i))
    }
    fn _wcsdup(p: *const u16) -> *mut u16 { wcscpy(kernel::heap(0, 2 * chars(p).len() + 2, false) as _, p) }
    fn mbstowcs(to: *mut u16, p: *const u8, n: usize) -> usize {
        let w = utf16(&narrow(p));
        if !to.is_null() {
            std::ptr::copy_nonoverlapping(w.as_ptr(), to, w.len().min(n));
        }
        w.len() - 1
    }
    fn wcstombs(to: *mut u8, p: *const u16, n: usize) -> usize {
        let s = wide(p);
        if !to.is_null() {
            std::ptr::copy_nonoverlapping([s.as_bytes(), &[0]].concat().as_ptr(), to, (s.len() + 1).min(n));
        }
        s.len()
    }
    fn isalpha(c: i32) -> i32 { (c as u8).is_ascii_alphabetic() as i32 }
    fn isdigit(c: i32) -> i32 { (c as u8).is_ascii_digit() as i32 }
    fn isalnum(c: i32) -> i32 { (c as u8).is_ascii_alphanumeric() as i32 }
    fn isspace(c: i32) -> i32 { matches!(c, 9..=13 | 32) as i32 }
    fn isupper(c: i32) -> i32 { (c as u8).is_ascii_uppercase() as i32 }
    fn islower(c: i32) -> i32 { (c as u8).is_ascii_lowercase() as i32 }
    fn isxdigit(c: i32) -> i32 { (c as u8).is_ascii_hexdigit() as i32 }
    fn ispunct(c: i32) -> i32 { (c as u8).is_ascii_punctuation() as i32 }
    fn isprint(c: i32) -> i32 { matches!(c, 32..=126) as i32 }
    fn isgraph(c: i32) -> i32 { matches!(c, 33..=126) as i32 }
    fn iscntrl(c: i32) -> i32 { matches!(c, 0..=31 | 127) as i32 }
    fn tolower(c: i32) -> i32 { if (65..=90).contains(&c) { c + 32 } else { c } }
    fn toupper(c: i32) -> i32 { if (97..=122).contains(&c) { c - 32 } else { c } }
    fn towlower(c: u16) -> u16 { nls::lower(c) }
    fn towupper(c: u16) -> u16 { nls::upper(c) }
    fn iswspace(c: u16) -> i32 { char::from_u32(c as u32).is_some_and(|c| c.is_whitespace()) as i32 }
    fn iswdigit(c: u16) -> i32 { (48..=57).contains(&c) as i32 }
    fn iswalpha(c: u16) -> i32 { char::from_u32(c as u32).is_some_and(|c| c.is_alphabetic()) as i32 }
    fn iswalnum(c: u16) -> i32 { char::from_u32(c as u32).is_some_and(|c| c.is_alphanumeric()) as i32 }
    fn atoi(p: *const u8) -> i32 { printf::integer(bytes(p), 10).0 as i32 }
    fn atol(p: *const u8) -> i32 { printf::integer(bytes(p), 10).0 as i32 }
    fn atoll(p: *const u8) -> i64 { printf::integer(bytes(p), 10).0 as i64 }
    fn _atoi64(p: *const u8) -> i64 { printf::integer(bytes(p), 10).0 as i64 }
    fn atof(p: *const u8) -> f64 { printf::real(bytes(p)).0 }
    fn strtod(p: *const u8, to: *mut u64) -> f64 { let (v, n) = printf::real(bytes(p)); end(p as u64, to, n); v }
    fn strtof(p: *const u8, to: *mut u64) -> f32 { strtod(p, to) as f32 }
    fn strtol(p: *const u8, to: *mut u64, b: i32) -> i32 {
        let (v, n) = printf::integer(bytes(p), b as u32);
        end(p as u64, to, n);
        if v != v.clamp(i32::MIN as i128, i32::MAX as i128) { set_errno(34); }
        v.clamp(i32::MIN as i128, i32::MAX as i128) as i32
    }
    fn strtoul(p: *const u8, to: *mut u64, b: i32) -> u32 {
        let (v, n) = printf::integer(bytes(p), b as u32);
        end(p as u64, to, n);
        if v > u32::MAX as i128 { set_errno(34); }
        v.min(u32::MAX as i128) as u32
    }
    fn _strtoi64(p: *const u8, to: *mut u64, b: i32) -> i64 {
        let (v, n) = printf::integer(bytes(p), b as u32);
        end(p as u64, to, n);
        if v != v.clamp(i64::MIN as i128, i64::MAX as i128) { set_errno(34); }
        v.clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }
    fn _strtoui64(p: *const u8, to: *mut u64, b: i32) -> u64 {
        let (v, n) = printf::integer(bytes(p), b as u32);
        end(p as u64, to, n);
        if v > u64::MAX as i128 { set_errno(34); }
        v.min(u64::MAX as i128) as u64
    }
    fn strtoll(p: *const u8, to: *mut u64, b: i32) -> i64 { _strtoi64(p, to, b) }
    fn strtoull(p: *const u8, to: *mut u64, b: i32) -> u64 { _strtoui64(p, to, b) }
    fn wcstol(p: *const u16, to: *mut u64, b: i32) -> i32 { number16(p, to, b) as i32 }
    fn wcstoul(p: *const u16, to: *mut u64, b: i32) -> u32 { number16(p, to, b) as u32 }
    fn _wtoi(p: *const u16) -> i32 { number16(p, std::ptr::null_mut(), 10) as i32 }
    fn _wtof(p: *const u16) -> f64 { printf::real(wide(p).as_bytes()).0 }
    fn _itoa(v: i32, to: *mut u8, b: i32) -> *mut u8 {
        let s = match b {
            16 => format!("{:x}", v as u32),
            8 => format!("{:o}", v as u32),
            2 => format!("{:b}", v as u32),
            _ => v.to_string(),
        };
        give(s.as_bytes(), to, usize::MAX);
        to
    }
    fn itoa(v: i32, to: *mut u8, b: i32) -> *mut u8 { _itoa(v, to, b) }
    fn _itow(v: i32, to: *mut u16, b: i32) -> *mut u16 {
        let mut s = [0u8; 40];
        _itoa(v, s.as_mut_ptr(), b);
        cut_wide(&narrow(s.as_ptr()), to, 40);
        to
    }
    fn abs(v: i32) -> i32 { v.wrapping_abs() }
    fn labs(v: i32) -> i32 { v.wrapping_abs() }
    fn llabs(v: i64) -> i64 { v.wrapping_abs() }
    fn div(a: i32, b: i32) -> u64 { (a / b) as u32 as u64 | ((a % b) as u32 as u64) << 32 }
    fn rand() -> i32 {
        let s = SEED.with(|c| c.get()).wrapping_mul(214_013).wrapping_add(2_531_011);
        SEED.with(|c| c.set(s));
        (s >> 16 & 0x7fff) as i32
    }
    fn srand(n: u32) { SEED.with(|c| c.set(n)); }
    fn rand_s(to: *mut u32) -> i32 { syscall(318, to, 4u64, 0u64); 0 }
    fn qsort_s(p: *mut u8, n: usize, size: usize, f: u64, ctx: u64) {
        let old = ORDER.with(|o| o.replace((f, ctx)));
        super::crt::sort(p, n, size);
        ORDER.with(|o| o.set(old));
    }
    fn bsearch(k: *const u8, p: *const u8, n: usize, size: usize, f: u64) -> *const u8 {
        let f: unsafe extern "win64" fn(*const u8, *const u8) -> i32 = std::mem::transmute(f);
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let q = p.add(mid * size);
            match f(k, q) {
                0 => return q,
                c if c < 0 => hi = mid,
                _ => lo = mid + 1,
            }
        }
        std::ptr::null()
    }

    fn _time64(to: *mut i64) -> i64 {
        let t = kernel::unix_now();
        if !to.is_null() {
            *to = t;
        }
        t
    }
    fn time(to: *mut i64) -> i64 { _time64(to) }
    fn _localtime64(t: *const i64) -> *mut i32 { time_of(*t, true) }
    fn _gmtime64(t: *const i64) -> *mut i32 { time_of(*t, false) }
    fn localtime(t: *const i64) -> *mut i32 { time_of(*t, true) }
    fn gmtime(t: *const i64) -> *mut i32 { time_of(*t, false) }
    fn _localtime64_s(to: *mut [i32; 9], t: *const i64) -> i32 { *to = kernel::local(*t).f; 0 }
    fn _gmtime64_s(to: *mut [i32; 9], t: *const i64) -> i32 { *to = kernel::civil(*t).f; 0 }
    fn _mktime64(t: *mut [i32; 9]) -> i64 { seconds(&mut *t, crate::theme::offset() * 60) }
    fn mktime(t: *mut [i32; 9]) -> i64 { seconds(&mut *t, crate::theme::offset() * 60) }
    fn _mkgmtime64(t: *mut [i32; 9]) -> i64 { seconds(&mut *t, 0) }
    fn _difftime64(a: i64, b: i64) -> f64 { (a - b) as f64 }
    fn difftime(a: i64, b: i64) -> f64 { (a - b) as f64 }
    fn strftime(to: *mut u8, n: usize, f: *const u8, t: *const [i32; 9]) -> usize {
        let s = time_text(&narrow(f), &*t);
        if s.len() >= n {
            return 0;
        }
        give(s.as_bytes(), to, n) as usize
    }
    fn wcsftime(to: *mut u16, n: usize, f: *const u16, t: *const [i32; 9]) -> usize {
        cut_wide(&time_text(&wide(f), &*t), to, n) as usize
    }
    fn asctime(t: *const [i32; 9]) -> *mut u8 { text(time_text("%a %b %e %H:%M:%S %Y\n", &*t)) }
    fn _ctime64(t: *const i64) -> *mut u8 { text(time_text("%a %b %e %H:%M:%S %Y\n", &kernel::local(*t).f)) }
    fn ctime(t: *const i64) -> *mut u8 { _ctime64(t) }
    fn _tzset() {}
    fn clock() -> i32 {
        let mut t = [0i64; 2];
        syscall(228, 2i64, t.as_mut_ptr());
        (t[0] * 1000 + t[1] / 1_000_000) as i32
    }
    fn __current_exception() -> *mut u64 { ERRNO.with(|c| c.as_ptr() as *mut u64) }
    fn _ismbblead(_c: u32) -> i32 { 0 }
    fn _purecall() -> i32 { stop("it called a function that does not exist (pure virtual)") }
}

/// Sorts with C's qsort and the program's function.
pub unsafe fn sort(p: *mut u8, n: usize, size: usize) {
    qsort(p, n, size, by_order);
}

macro_rules! maths {
    ($($n:ident($($a:ident),*) = $e:expr;)*) => {
        api! { maths64; $(fn $n($($a: f64),*) -> f64 { $e })* }
    };
}

maths! {
    sqrt(x) = x.sqrt();
    sin(x) = x.sin();
    cos(x) = x.cos();
    tan(x) = x.tan();
    asin(x) = x.asin();
    acos(x) = x.acos();
    atan(x) = x.atan();
    atan2(y, x) = y.atan2(x);
    sinh(x) = x.sinh();
    cosh(x) = x.cosh();
    tanh(x) = x.tanh();
    exp(x) = x.exp();
    exp2(x) = x.exp2();
    expm1(x) = x.exp_m1();
    log(x) = x.ln();
    log2(x) = x.log2();
    log10(x) = x.log10();
    log1p(x) = x.ln_1p();
    pow(x, y) = x.powf(y);
    fmod(x, y) = x % y;
    floor(x) = x.floor();
    ceil(x) = x.ceil();
    trunc(x) = x.trunc();
    round(x) = x.round();
    rint(x) = x.round_ties_even();
    nearbyint(x) = x.round_ties_even();
    fabs(x) = x.abs();
    cbrt(x) = x.cbrt();
    hypot(x, y) = x.hypot(y);
    _hypot(x, y) = x.hypot(y);
    fmax(x, y) = x.max(y);
    fmin(x, y) = x.min(y);
    copysign(x, y) = x.copysign(y);
    fma(x, y, z) = x.mul_add(y, z);
}

macro_rules! maths32 {
    ($($n:ident($($a:ident),*) = $e:expr;)*) => {
        api! { maths_f; $(fn $n($($a: f32),*) -> f32 { $e })* }
    };
}

maths32! {
    sqrtf(x) = x.sqrt();
    sinf(x) = x.sin();
    cosf(x) = x.cos();
    tanf(x) = x.tan();
    atanf(x) = x.atan();
    atan2f(y, x) = y.atan2(x);
    acosf(x) = x.acos();
    asinf(x) = x.asin();
    expf(x) = x.exp();
    logf(x) = x.ln();
    log2f(x) = x.log2();
    log10f(x) = x.log10();
    powf(x, y) = x.powf(y);
    fmodf(x, y) = x % y;
    floorf(x) = x.floor();
    ceilf(x) = x.ceil();
    truncf(x) = x.trunc();
    roundf(x) = x.round();
    fabsf(x) = x.abs();
}

api! { others;
    fn ldexp(x: f64, n: i32) -> f64 { x * 2f64.powi(n / 2) * 2f64.powi(n - n / 2) }
    fn frexp(x: f64, n: *mut i32) -> f64 {
        *n = 0;
        if x == 0.0 || !x.is_finite() {
            return x;
        }
        let e = x.abs().log2().floor() as i32 + 1;
        let m = ldexp(x, -e);
        *n = e + (m.abs() >= 1.0) as i32;
        if m.abs() >= 1.0 { m / 2.0 } else { m }
    }
    fn modf(x: f64, whole: *mut f64) -> f64 { *whole = x.trunc(); x - x.trunc() }
    fn _isnan(x: f64) -> i32 { x.is_nan() as i32 }
    fn _finite(x: f64) -> i32 { x.is_finite() as i32 }
    fn _dclass(x: f64) -> i16 { class(x) }
    fn _fdclass(x: f32) -> i16 { class(x as f64) }
    fn _dsign(x: f64) -> i32 { x.is_sign_negative() as i32 * 0x8000 }
    fn lround(x: f64) -> i32 { x.round() as i32 }
    fn lrint(x: f64) -> i32 { x.round_ties_even() as i32 }
    fn llround(x: f64) -> i64 { x.round() as i64 }
}

fn class(x: f64) -> i16 {
    match x.classify() {
        std::num::FpCategory::Nan => 2,
        std::num::FpCategory::Infinite => 1,
        std::num::FpCategory::Zero => 0,
        std::num::FpCategory::Subnormal => -2,
        std::num::FpCategory::Normal => -1,
    }
}

pub fn maths() -> Vec<(&'static str, usize)> {
    [maths64(), maths_f(), others()].concat()
}

/// Functions with as many arguments as the caller likes: these are put in
/// a row in memory, and the function here gets where.
macro_rules! variadic {
    ($($n:ident = $f:ident;)*) => {
        $(#[unsafe(naked)]
        unsafe extern "win64" fn $n() {
            naked_asm!(
                "mov [rsp+8], rcx; mov [rsp+16], rdx; mov [rsp+24], r8; mov [rsp+32], r9
                 lea rcx, [rsp+8]; sub rsp, 40; call {f}; add rsp, 40; ret",
                f = sym $f
            )
        })*
        pub fn variadic() -> Vec<(&'static str, usize)> {
            // (Variables, for the programs that take their address, too.)
            let vars = [
                ("_commode", &MODE[0] as *const AtomicU64 as usize),
                ("_fmode", &MODE[1] as *const AtomicU64 as usize),
                ("_acmdln", line_pointer(false)),
                ("_wcmdln", line_pointer(true)),
                ("__initenv", pointer(2) as usize),
                ("_environ", pointer(2) as usize),
                ("__argv", pointer(0) as usize),
                ("__argc", argc() as *const i32 as usize),
                ("qsort", plain_qsort as *const () as usize),
            ];
            let mut v = vec![$((stringify!($n), $n as *const () as usize)),*];
            v.extend(vars);
            v
        }
    };
}

fn line_pointer(wide: bool) -> usize {
    static P: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let line = unsafe {
        if wide {
            kernel::GetCommandLineW() as u64
        } else {
            kernel::GetCommandLineA() as u64
        }
    };
    P[wide as usize].store(line, Relaxed);
    &P[wide as usize] as *const AtomicU64 as usize
}

unsafe extern "win64" fn plain_qsort(p: *mut u8, n: usize, size: usize, f: u64) {
    qsort_s(p, n, size, f, 0)
}

variadic! {
    printf = printf_;
    wprintf = wprintf_;
    fprintf = fprintf_;
    fwprintf = fwprintf_;
    sprintf = sprintf_;
    snprintf = snprintf_;
    _snprintf = old_snprintf;
    sprintf_s = snprintf_;
    swprintf_s = swprintf_;
    _snwprintf = swprintf_;
    swprintf = swprintf_;
    wsprintfW = wsprintf_wide;
    wsprintfA = sprintf_;
    scanf = scanf_;
    fscanf = fscanf_;
    sscanf = sscanf_;
    scanf_s = scanf_;
}

type V = *const u64;

unsafe extern "win64" fn printf_(a: V) -> i32 {
    vprintf(*a as _, a.add(1))
}
unsafe extern "win64" fn wprintf_(a: V) -> i32 {
    vwprintf(*a as _, a.add(1))
}
unsafe extern "win64" fn fprintf_(a: V) -> i32 {
    vfprintf(*a, *a.add(1) as _, a.add(2))
}
unsafe extern "win64" fn fwprintf_(a: V) -> i32 {
    vfwprintf(*a, *a.add(1) as _, a.add(2))
}
unsafe extern "win64" fn sprintf_(a: V) -> i32 {
    vsprintf(*a as _, *a.add(1) as _, a.add(2))
}
unsafe extern "win64" fn snprintf_(a: V) -> i32 {
    vsnprintf(*a as _, *a.add(1) as _, *a.add(2) as _, a.add(3))
}
unsafe extern "win64" fn old_snprintf(a: V) -> i32 {
    _vsnprintf(*a as _, *a.add(1) as _, *a.add(2) as _, a.add(3))
}
unsafe extern "win64" fn swprintf_(a: V) -> i32 {
    _vsnwprintf(*a as _, *a.add(1) as _, *a.add(2) as _, a.add(3))
}
unsafe extern "win64" fn wsprintf_wide(a: V) -> i32 {
    wvsprintfW(*a as _, *a.add(1) as _, a.add(2))
}
unsafe extern "win64" fn scanf_(a: V) -> i32 {
    scan_file(shown(0), *a as _, a.add(1))
}
unsafe extern "win64" fn fscanf_(a: V) -> i32 {
    scan_file(*a, *a.add(1) as _, a.add(2))
}
unsafe extern "win64" fn sscanf_(a: V) -> i32 {
    let b = bytes(*a as _);
    printf::scan(&mut (b, 0), bytes(*a.add(1) as _), &mut Args(a.add(2)))
}
