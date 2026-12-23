//! segwin: runs 64-bit Windows programs as SegOS programs.
//!
//! No Wine and no emulation: `pe.rs` maps the program into memory as
//! Windows would and joins its calls to the functions here, which are
//! ordinary Rust over std and Linux's system calls. A program's windows
//! are the desktop's own (`user.rs`), its files are the ones everybody
//! sees (`C:\` is `/`), and its console is the terminal it was started in.
//! The kernel starts `/usr/bin/segwin` for a file that begins like a
//! Windows program, so `./program.exe` just runs.
//!
//! Only what is written here exists. A program that needs more is told so
//! when it calls it, by name.

#![allow(non_snake_case, unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]
#![allow(clippy::too_many_arguments, clippy::not_unsafe_ptr_arg_deref)]

/// Defines functions with Windows' calling convention and a table of them.
macro_rules! api {
    ($tab:ident; $(fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $b:block)*) => {
        $(#[allow(clippy::duplicate_underscore_argument)]
          pub unsafe extern "win64" fn $n($($a: $t),*) $(-> $r)? $b)*
        pub fn $tab() -> Vec<(&'static str, usize)> {
            vec![$((stringify!($n), $n as *const () as usize)),*]
        }
    };
}

mod advapi;
mod common;
mod controls;
mod crt;
mod cxx;
mod dialog;
mod edit;
mod extra;
mod gdi;
mod kernel;
mod menu;
mod net;
mod nls;
mod pe;
mod printf;
mod res;
mod seh;
mod sync;
mod user;
mod way;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub type Bool = i32;

unsafe extern "C" {
    fn syscall(n: i64, ...) -> i64;
    fn mmap(
        at: *mut std::ffi::c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        off: i64,
    ) -> *mut std::ffi::c_void;
    fn munmap(at: *mut std::ffi::c_void, len: usize) -> i32;
    fn mprotect(at: *mut u8, len: usize, prot: i32) -> i32;
}

/// What the program was started as.
pub struct Start {
    pub exe: PathBuf,
    /// The program's command line, quoted as Windows does.
    pub line: String,
    pub args: Vec<String>,
}

static START: OnceLock<Start> = OnceLock::new();

pub fn start() -> &'static Start {
    START.get().expect("the program is not started yet")
}

thread_local! {
    static LAST_ERROR: Cell<u32> = const { Cell::new(0) };
    /// Where Windows keeps it, which Go programs read themselves; 0 in a
    /// thread that is not the program's.
    static ERROR_PLACE: Cell<u64> = const { Cell::new(0) };
}

/// The thread's block is at `teb` from now on.
pub fn keep_errors(teb: u64) {
    ERROR_PLACE.with(|p| p.set(if teb == 0 { 0 } else { teb + 0x68 }));
}

pub fn set_error(e: u32) {
    match ERROR_PLACE.with(|p| p.get()) {
        0 => LAST_ERROR.with(|l| l.set(e)),
        p => unsafe { *(p as *mut u32) = e },
    }
}

pub fn last_error() -> u32 {
    match ERROR_PLACE.with(|p| p.get()) {
        0 => LAST_ERROR.with(|l| l.get()),
        p => unsafe { *(p as *const u32) },
    }
}

/// `n` bytes at `p`, which may be nowhere if there are none.
/// Room for one of Windows' structures: on sixteen bytes, as they expect.
#[repr(align(16))]
pub struct Room<const N: usize>(pub [u8; N]);

impl<const N: usize> Room<N> {
    pub fn new() -> Self {
        Room([0; N])
    }
}

impl<const N: usize> std::ops::Deref for Room<N> {
    type Target = [u8; N];
    fn deref(&self) -> &[u8; N] {
        &self.0
    }
}

impl<const N: usize> std::ops::DerefMut for Room<N> {
    fn deref_mut(&mut self) -> &mut [u8; N] {
        &mut self.0
    }
}

pub unsafe fn part<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 || p.is_null() {
        return &[];
    }
    std::slice::from_raw_parts(p, n)
}

pub unsafe fn part_mut<'a>(p: *mut u8, n: usize) -> &'a mut [u8] {
    if n == 0 || p.is_null() {
        return &mut [];
    }
    std::slice::from_raw_parts_mut(p, n)
}

/// Windows' number for an error of the kernel's.
pub fn win_error(e: &std::io::Error) -> u32 {
    match e.raw_os_error().unwrap_or(0) {
        1 | 13 | 30 | 21 => 5, // access denied
        2 => 2,
        20 => 3, // path not found
        9 => 6,  // bad handle
        12 => 8,
        17 => 183, // already exists
        18 => 17,
        22 => 87,
        24 => 4,
        28 => 112, // disk full
        32 => 109, // broken pipe
        36 => 206,
        39 => 145, // directory not empty
        _ => 31,
    }
}

/// Notes an error of the kernel's as the program's last; 0 for false.
pub fn fail(e: std::io::Error) -> i32 {
    set_error(win_error(&e));
    0
}

pub fn done(r: std::io::Result<()>) -> Bool {
    r.map_or_else(fail, |()| 1)
}

/// The UTF-16 text at `p`, to its zero.
pub unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let n = (0..).take_while(|&i| *p.add(i) != 0).count();
    wide_n(p, n)
}

pub unsafe fn wide_n(p: *const u16, n: usize) -> String {
    if p.is_null() || n == 0 {
        return String::new();
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

/// The text of bytes at `p`, to its zero.
pub unsafe fn narrow(p: *const u8) -> String {
    String::from_utf8_lossy(bytes(p)).into_owned()
}

pub unsafe fn bytes<'a>(p: *const u8) -> &'a [u8] {
    if p.is_null() {
        return &[];
    }
    let n = (0..).take_while(|&i| *p.add(i) != 0).count();
    std::slice::from_raw_parts(p, n)
}

pub fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Puts `s` into a buffer of `room` units, as most calls do: the length
/// without the zero, or the room needed with it if there is too little.
pub unsafe fn put_wide(s: &str, to: *mut u16, room: usize) -> u32 {
    let w = utf16(s);
    if to.is_null() || room < w.len() {
        return w.len() as u32;
    }
    std::ptr::copy_nonoverlapping(w.as_ptr(), to, w.len());
    w.len() as u32 - 1
}

/// As much of `s` as fits, always ended; the length.
pub unsafe fn cut_wide(s: &str, to: *mut u16, room: usize) -> i32 {
    if to.is_null() || room == 0 {
        return 0;
    }
    let w: Vec<u16> = s.encode_utf16().take(room - 1).chain([0]).collect();
    std::ptr::copy_nonoverlapping(w.as_ptr(), to, w.len());
    w.len() as i32 - 1
}

pub unsafe fn put_bytes(s: &[u8], to: *mut u8, room: usize) -> u32 {
    if to.is_null() || room < s.len() + 1 {
        return s.len() as u32 + 1;
    }
    std::ptr::copy_nonoverlapping(s.as_ptr(), to, s.len());
    *to.add(s.len()) = 0;
    s.len() as u32
}

/// The file a Windows path names: `C:\` and `\` are `/`. Capitals do not
/// matter, so if there is none of exactly this name, one that differs in
/// them is meant.
pub fn to_path(s: &str) -> PathBuf {
    let s = s
        .strip_prefix(r"\\?\UNC\")
        .or(s.strip_prefix(r"\\?\"))
        .or(s.strip_prefix(r"\\.\"))
        .unwrap_or(s);
    match s.to_ascii_uppercase().as_str() {
        "NUL" => return "/dev/null".into(),
        "CONIN$" | "CONOUT$" | "CON" => return "/dev/tty".into(),
        _ => {}
    }
    let b = s.as_bytes();
    let rest = if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        &s[2..]
    } else {
        s
    };
    let p = PathBuf::from(rest.replace('\\', "/"));
    if p.symlink_metadata().is_ok() {
        return p;
    }
    let mut out = PathBuf::new();
    for part in p.components() {
        let next = out.join(part);
        if next.symlink_metadata().is_ok() {
            out = next;
            continue;
        }
        let want = part.as_os_str().to_string_lossy().to_lowercase();
        let dir = if out.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &out
        };
        let same = std::fs::read_dir(dir).ok().and_then(|d| {
            d.flatten()
                .map(|e| e.file_name())
                .find(|n| n.to_string_lossy().to_lowercase() == want)
        });
        out = same.map_or(next, |n| out.join(n));
    }
    out
}

/// How Windows writes the path `p`.
pub fn from_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    if p.is_absolute() { format!("C:{s}") } else { s }
}

/// Every function there is, by name.
fn functions() -> &'static HashMap<&'static str, usize> {
    static ALL: OnceLock<HashMap<&str, usize>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: HashMap<&str, usize> = [
            kernel::table(),
            kernel::more(),
            sync::table(),
            nls::table(),
            seh::table(),
            cxx::table(),
            crt::table(),
            crt::maths(),
            crt::variadic(),
            advapi::table(),
            net::table(),
            gdi::table(),
            user::table(),
            controls::table(),
            common::table(),
            dialog::table(),
            menu::table(),
            res::table(),
            extra::answers(),
            extra::table(),
        ]
        .concat()
        .into_iter()
        .collect();
        for n in seh::CALL_BACK.split_whitespace() {
            if let Some(f) = all.get_mut(n) {
                *f = seh::bridge(*f);
            }
        }
        all
    })
}

pub fn function(name: &str) -> Option<usize> {
    functions().get(name).copied()
}

/// The libraries that are here (as one).
pub fn builtin(dll: &str) -> bool {
    const HERE: [&str; 52] = [
        "kernel32",
        "kernelbase",
        "ntdll",
        "msvcrt",
        "ucrtbase",
        "user32",
        "gdi32",
        "advapi32",
        "shell32",
        "comctl32",
        "comdlg32",
        "bcrypt",
        "bcryptprimitives",
        "userenv",
        "winmm",
        "ole32",
        "oleaut32",
        "shlwapi",
        "version",
        "vcruntime140",
        "uxtheme",
        "dwmapi",
        "imm32",
        "psapi",
        "powrprof",
        "cryptbase",
        "msimg32",
        "setupapi",
        "shcore",
        "ws2_32",
        "combase",
        "wsock32",
        "dbghelp",
        "netapi32",
        "wininet",
        "crypt32",
        "wintrust",
        "sensapi",
        "mpr",
        "winspool.drv",
        "propsys",
        "urlmon",
        "iphlpapi",
        "vcruntime140_1",
        "cfgmgr32",
        "oleacc",
        "rpcrt4",
        "secur32",
        "wtsapi32",
        "winhttp",
        "ncrypt",
        "gdiplus",
    ];
    let d = dll.to_ascii_lowercase();
    let d = d.strip_suffix(".dll").unwrap_or(&d);
    HERE.contains(&d) || d.starts_with("api-ms-win-") || d.starts_with("ext-ms-")
}

/// Ends the program with a word on why.
pub fn stop(why: &str) -> ! {
    let name = START
        .get()
        .and_then(|s| s.exe.file_name())
        .map_or("segwin".into(), |n| n.to_string_lossy());
    eprintln!("{name}: {why}");
    // Started from the desktop, nobody would see that.
    if START.get().is_some() && std::env::var_os("WAYLAND_DISPLAY").is_some() && !crt::is_tty(2) {
        controls::tell(&name, why);
    }
    crt::flush_all();
    std::process::exit(3);
}

/// Quotes arguments so that a program parses them back the same.
fn command_line(args: &[String]) -> String {
    let quote = |a: &String| {
        if !a.is_empty() && !a.contains([' ', '\t', '"']) {
            return a.clone();
        }
        let mut s = String::from("\"");
        let mut slashes = 0;
        for c in a.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    s.push_str(&"\\".repeat(slashes + 1));
                    slashes = 0;
                }
                _ => slashes = 0,
            }
            s.push(c);
        }
        s.push_str(&"\\".repeat(slashes));
        s.push('"');
        s
    };
    args.iter().map(quote).collect::<Vec<_>>().join(" ")
}

/// Takes a command line apart again.
pub fn split_line(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    let mut slashes = 0;
    for c in line.chars() {
        match c {
            '\\' => {
                slashes += 1;
                any = true;
                continue;
            }
            '"' => {
                cur.push_str(&"\\".repeat(slashes / 2));
                if slashes % 2 == 1 {
                    cur.push('"');
                } else {
                    quoted = !quoted;
                }
                any = true;
            }
            ' ' | '\t' if !quoted => {
                cur.push_str(&"\\".repeat(slashes));
                if any {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            _ => {
                cur.push_str(&"\\".repeat(slashes));
                cur.push(c);
                any = true;
            }
        }
        slashes = 0;
    }
    cur.push_str(&"\\".repeat(slashes));
    if any {
        out.push(cur);
    }
    out
}

pub fn main(args: &[String]) {
    let args = args.get(1..).unwrap_or(&[]);
    let Some(file) = args.first() else {
        eprintln!("usage: segwin PROGRAM.exe [ARGUMENT...]\nruns a 64-bit Windows program");
        std::process::exit(2);
    };
    let exe = match std::fs::canonicalize(file) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("segwin: {file}: {e}");
            std::process::exit(127);
        }
    };
    let mut list = vec![from_path(&exe)];
    list.extend_from_slice(&args[1..]);
    let _ = START.set(Start {
        exe: exe.clone(),
        line: command_line(&list),
        args: list,
    });
    let image = match pe::load(&exe) {
        Ok(i) => i,
        Err(e) => stop(&e),
    };
    // On a thread with a stack as large as Windows programs may ask for.
    let run = std::thread::Builder::new()
        .stack_size(image.stack.clamp(8 << 20, 256 << 20))
        .spawn(move || unsafe { sync::enter_program(image.entry) });
    let code = run.ok().and_then(|t| t.join().ok()).unwrap_or(3);
    crt::flush_all();
    std::process::exit(code as i32);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        let v = ["a", "b c", "", "q\"x", r"end\", r"sp ace\"].map(String::from);
        assert_eq!(split_line(&command_line(&v)), v);
        assert_eq!(split_line(r#"a\\\"b "c d"e"#), [r#"a\"b"#, "c de"]);
    }

    #[test]
    fn paths() {
        assert_eq!(to_path(r"C:\usr"), Path::new("/usr"));
        assert_eq!(to_path(r"c:\USR\Bin"), Path::new("/usr/bin"));
        assert_eq!(from_path(Path::new("/tmp/a")), r"C:\tmp\a");
    }
}
