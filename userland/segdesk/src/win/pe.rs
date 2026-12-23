//! Loads Windows programs and libraries (the PE32+ format).

use super::*;
use std::collections::BTreeMap;
use std::os::unix::fs::FileExt;
use std::sync::{Mutex, MutexGuard};

pub struct Image {
    pub base: u64,
    pub size: u64,
    pub entry: u64,
    pub stack: usize,
    pub path: PathBuf,
    /// (address, size) of the exports, resources, exception and TLS tables.
    exports: (u64, u32),
    pub resources: (u64, u32),
    pub unwind: (u64, u32),
    tls: u64,
}

#[derive(Clone)]
pub struct Started {
    pub entry: u64,
    pub stack: usize,
}

/// What a thread's static TLS starts as, for each image that has any.
#[derive(Clone)]
pub struct Tls {
    pub data: Vec<u8>,
    pub callbacks: Vec<u64>,
    pub base: u64,
}

pub static TLS: Mutex<Vec<Tls>> = Mutex::new(Vec::new());
static IMAGES: Mutex<BTreeMap<u64, &'static Image>> = Mutex::new(BTreeMap::new());

fn images() -> MutexGuard<'static, BTreeMap<u64, &'static Image>> {
    IMAGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The image `at` is in.
pub fn image_of(at: u64) -> Option<&'static Image> {
    let all = images();
    let (_, i) = all.range(..=at).next_back()?;
    (at < i.base + i.size).then_some(*i)
}

/// The program itself: the first image loaded.
static MAIN: OnceLock<&'static Image> = OnceLock::new();

pub fn program() -> &'static Image {
    MAIN.get().expect("no program")
}

unsafe fn rd<T: Copy>(at: u64) -> T {
    (at as *const T).read_unaligned()
}

unsafe fn wr<T>(at: u64, v: T) {
    (at as *mut T).write_unaligned(v)
}

fn le16(b: &[u8], at: usize) -> usize {
    b.get(at..at + 2)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

fn le32(b: &[u8], at: usize) -> usize {
    b.get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

pub fn load(path: &Path) -> Result<Started, String> {
    let i = map(path)?;
    let _ = MAIN.set(i);
    Ok(Started {
        entry: i.entry,
        stack: i.stack,
    })
}

const PRIVATE: i32 = 2;
const ANON: i32 = 0x20;
const FIXED_NOREPLACE: i32 = 0x100000;

/// Memory at `want`, or anywhere (64 KiB aligned) if that is taken.
pub fn reserve(want: u64, len: usize, prot: i32) -> Option<u64> {
    let fits = |p: *mut std::ffi::c_void| (p as isize != -1).then_some(p as u64);
    let flags = PRIVATE | ANON | 0x4000; // MAP_NORESERVE
    unsafe {
        if want != 0 {
            let p = mmap(want as _, len, prot, flags | FIXED_NOREPLACE, -1, 0);
            if let Some(p) = fits(p) {
                if p == want {
                    return Some(p);
                }
                munmap(p as _, len);
            }
            return None;
        }
        let all = len + 0x10000;
        let p = fits(mmap(std::ptr::null_mut(), all, prot, flags, -1, 0))?;
        let at = (p + 0xffff) & !0xffff;
        let end = at + ((len as u64 + 0xfff) & !0xfff);
        if at > p {
            munmap(p as _, (at - p) as usize);
        }
        if p + all as u64 > end {
            munmap(end as _, (p + all as u64 - end) as usize);
        }
        Some(at)
    }
}

fn map(path: &Path) -> Result<&'static Image, String> {
    let name = path.display();
    let f = std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
    let mut h = vec![0u8; 4096];
    let n = f.read_at(&mut h, 0).map_err(|e| format!("{name}: {e}"))?;
    h.truncate(n);
    let pe = le32(&h, 60);
    if !h.starts_with(b"MZ") || h.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err(format!("{name} is no Windows program"));
    }
    if le16(&h, pe + 4) != 0x8664 || le16(&h, pe + 24) != 0x20b {
        return Err("only 64-bit (x86-64) Windows programs run on SegOS".into());
    }
    let sections = le16(&h, pe + 6);
    let table = pe + 24 + le16(&h, pe + 20);
    let o = pe + 24;
    let need = table + 40 * sections;
    if need > h.len() {
        h.resize(need, 0);
        f.read_exact_at(&mut h, 0).map_err(|e| e.to_string())?;
    }
    let want = le32(&h, o + 24) as u64 | (le32(&h, o + 28) as u64) << 32;
    let size = (le32(&h, o + 56) + 0xfff) & !0xfff;
    let headers = le32(&h, o + 60).min(size);
    let dirs = le32(&h, o + 108).min(16);
    let dir = |i: usize| {
        if i >= dirs {
            return (0, 0);
        }
        (le32(&h, o + 112 + 8 * i), le32(&h, o + 116 + 8 * i) as u32)
    };
    let relocs = dir(5);
    let moves = relocs.1 > 0;
    let base = reserve(want, size, 3)
        .or_else(|| if moves { reserve(0, size, 3) } else { None })
        .ok_or(format!("{name}: no room for it in memory"))?;
    let read = |at: usize, len: usize, to: usize| {
        if to.checked_add(len).is_none_or(|e| e > size) {
            return Err(format!("{name}: a section lies outside of it"));
        }
        let b = unsafe { std::slice::from_raw_parts_mut((base + to as u64) as *mut u8, len) };
        let mut n = 0;
        while n < len {
            match f.read_at(&mut b[n..], (at + n) as u64) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) => return Err(format!("{name}: {e}")),
            }
        }
        Ok(())
    };
    read(0, headers, 0)?;
    let mut prots = Vec::new();
    for i in 0..sections {
        let s = table + 40 * i;
        let (vsize, va) = (le32(&h, s + 8), le32(&h, s + 12));
        let (raw, at) = (le32(&h, s + 16), le32(&h, s + 20));
        let len = if vsize == 0 { raw } else { raw.min(vsize) };
        if len > 0 {
            read(at, len, va)?;
        }
        prots.push((va, vsize.max(raw), le32(&h, s + 36) as u32));
    }
    if base != want {
        unsafe { relocate(base, base.wrapping_sub(want), relocs, size) };
    }
    let entry = le32(&h, o + 16) as u64;
    let at = |d: (usize, u32)| {
        let fits = d.1 > 0 && d.0 + d.1 as usize <= size;
        if fits {
            (base + d.0 as u64, d.1)
        } else {
            (0, 0)
        }
    };
    let image: &'static Image = Box::leak(Box::new(Image {
        base,
        size: size as u64,
        entry: if entry == 0 { 0 } else { base + entry },
        stack: le32(&h, o + 72),
        path: path.to_path_buf(),
        exports: at(dir(0)),
        resources: at(dir(2)),
        unwind: at(dir(3)),
        tls: at(dir(9)).0,
    }));
    images().insert(base, image);
    unsafe {
        imports(image, dir(1), false)?;
        imports(image, dir(13), true)?;
        for (va, len, flags) in prots {
            let prot = (flags >> 30 & 1) | (flags >> 31) << 1 | (flags >> 29 & 1) << 2;
            let from = va & !0xfff;
            let len = (va + len + 0xfff - from) & !0xfff;
            // Data that is also written by the loader stays writable.
            mprotect((base + from as u64) as _, len, prot.max(1) as i32);
        }
        if image.tls != 0 {
            tls(image);
        }
    }
    Ok(image)
}

unsafe fn relocate(base: u64, delta: u64, d: (usize, u32), size: usize) {
    let (mut at, end) = (d.0, d.0 + d.1 as usize);
    while at + 8 <= end.min(size) {
        let page: u32 = rd(base + at as u64);
        let len: u32 = rd(base + at as u64 + 4);
        if len < 8 {
            break;
        }
        for i in 0..(len as u64 - 8) / 2 {
            let e: u16 = rd(base + at as u64 + 8 + 2 * i);
            let p = base + page as u64 + (e & 0xfff) as u64;
            if e >> 12 == 10 && p + 8 <= base + size as u64 {
                wr(p, rd::<u64>(p).wrapping_add(delta));
            }
        }
        at += len as usize;
    }
}

/// Joins the program's calls to functions here or in libraries beside it.
unsafe fn imports(image: &Image, d: (usize, u32), delayed: bool) -> Result<(), String> {
    if d.1 == 0 {
        return Ok(());
    }
    let base = image.base;
    let mut at = base + d.0 as u64;
    loop {
        let (names, name, slots) = if delayed {
            (rd::<u32>(at + 16), rd::<u32>(at + 4), rd::<u32>(at + 12))
        } else {
            (rd::<u32>(at), rd::<u32>(at + 12), rd::<u32>(at + 16))
        };
        at += if delayed { 32 } else { 20 };
        if name == 0 {
            return Ok(());
        }
        let dll = narrow((base + name as u64) as _);
        let module = library(&dll, image);
        if module.is_none() && !delayed {
            return Err(format!("it needs {dll}, which SegOS does not have"));
        }
        let names = if names != 0 { names } else { slots };
        for i in 0.. {
            let v: u64 = rd(base + names as u64 + 8 * i);
            if v == 0 {
                break;
            }
            let what = if v >> 63 == 1 {
                let n = v as u32 & 0xffff;
                match extra::by_number(&dll, n).filter(|_| module == Some(HERE)) {
                    Some(name) => name.into(),
                    None => format!("#{n}"),
                }
            } else {
                narrow((base + v + 2) as _)
            };
            let f = module.and_then(|m| find(m, &what));
            wr(
                base + slots as u64 + 8 * i,
                f.unwrap_or_else(|| missing(&dll, &what)),
            );
        }
    }
}

/// A module's handle: an image's address, or a number for what is here.
pub const HERE: u64 = 0x7ff0_0000;

/// The library called `dll`: ours, or one beside the program.
pub fn library(dll: &str, asked: &Image) -> Option<u64> {
    let file = to_path(dll);
    let name = file.file_name()?.to_string_lossy().to_lowercase();
    let same = |i: &&Image| {
        let f = i.path.file_name().map(|n| n.to_string_lossy());
        f.is_some_and(|f| {
            let f = f.to_lowercase();
            f == name || f.strip_suffix(".dll") == Some(&name)
        })
    };
    let there = images().values().copied().find(same);
    if let Some(i) = there {
        return Some(i.base);
    }
    if builtin(&name) {
        return Some(HERE);
    }
    let dirs = [
        file.parent().map(Path::to_path_buf),
        asked.path.parent().map(Path::to_path_buf),
        start().exe.parent().map(Path::to_path_buf),
    ];
    for d in dirs.into_iter().flatten() {
        for end in ["", ".dll"] {
            let f = to_path(&d.join(format!("{name}{end}")).to_string_lossy());
            if f.is_file()
                && let Ok(i) = map(&f)
            {
                if MAIN.get().is_some() {
                    unsafe { sync::attach_library(i) };
                } else {
                    LATER.lock().unwrap_or_else(|e| e.into_inner()).push(i);
                }
                return Some(i.base);
            }
        }
    }
    None
}

/// The image that was loaded from the file at `path`.
pub fn at_path(path: &Path) -> Option<&'static Image> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let path = real(path);
    images().values().copied().find(|i| real(&i.path) == path)
}

/// The address of the library file called `name`, if it is loaded.
pub fn loaded(name: &str) -> Option<u64> {
    let same = |i: &&'static Image| {
        let f = i.path.file_name().map(|n| n.to_string_lossy());
        f.is_some_and(|f| f.eq_ignore_ascii_case(name))
    };
    images().values().copied().find(same).map(|i| i.base)
}

/// Libraries the program itself needs: started before it.
pub static LATER: Mutex<Vec<&'static Image>> = Mutex::new(Vec::new());

/// The function called `name` (or `#number`) of a module.
pub fn find(module: u64, name: &str) -> Option<u64> {
    if module == HERE {
        return function(name).map(|f| f as u64);
    }
    let image = *images().get(&module)?;
    let (at, len) = image.exports;
    if at == 0 {
        return None;
    }
    unsafe {
        let base = image.base;
        let first: u32 = rd(at + 16);
        let count: u32 = rd(at + 20);
        let named: u32 = rd(at + 24);
        let (funcs, names, order): (u32, u32, u32) = (rd(at + 28), rd(at + 32), rd(at + 36));
        let index = if let Some(n) = name.strip_prefix('#') {
            n.parse::<u32>().ok()?.checked_sub(first)?
        } else {
            let i = (0..named as u64).find(|i| {
                let p: u32 = rd(base + names as u64 + 4 * i);
                bytes((base + p as u64) as _) == name.as_bytes()
            })?;
            rd::<u16>(base + order as u64 + 2 * i) as u32
        };
        if index >= count {
            return None;
        }
        let f = base + rd::<u32>(base + funcs as u64 + 4 * index as u64) as u64;
        if f == base {
            return None;
        }
        if f >= at && f < at + len as u64 {
            // Another library's function under this name.
            let to = narrow(f as _);
            let (dll, f) = to.rsplit_once('.')?;
            return find(library(dll, image)?, f);
        }
        Some(f)
    }
}

/// A function that is not here: calling it ends the program and says so.
fn missing(dll: &str, name: &str) -> u64 {
    extern "win64" fn called(what: &'static String) -> ! {
        stop(&format!("it needs {what}, which SegOS does not have"))
    }
    let what: &'static String = Box::leak(Box::new(format!("{name} of {dll}")));
    // sub rsp, 40; mov rcx, what; mov rax, called; call rax
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0x48, 0xb9];
    code.extend((what as *const String as u64).to_le_bytes());
    code.extend([0x48, 0xb8]);
    code.extend((called as *const () as u64).to_le_bytes());
    code.extend([0xff, 0xd0]);
    self::code(&code)
}

/// Keeps a few instructions (at most 32 bytes) where they can run.
pub fn code(code: &[u8]) -> u64 {
    static PAGE: Mutex<(u64, usize)> = Mutex::new((0, 0));
    let mut p = PAGE.lock().unwrap_or_else(|e| e.into_inner());
    if p.0 == 0 || p.1 + 32 > 65536 {
        *p = (reserve(0, 65536, 7).unwrap_or(0), 0);
    }
    if p.0 == 0 {
        return 0;
    }
    let at = p.0 + p.1 as u64;
    p.1 += 32;
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    at
}

unsafe fn tls(image: &Image) {
    let t = image.tls;
    let (from, to): (u64, u64) = (rd(t), rd(t + 8));
    let (slot, calls): (u64, u64) = (rd(t + 16), rd(t + 24));
    let zero: u32 = rd(t + 32);
    let mut data = Vec::new();
    if to > from {
        data.extend_from_slice(std::slice::from_raw_parts(
            from as *const u8,
            (to - from) as usize,
        ));
    }
    data.resize(data.len() + zero as usize, 0);
    let mut callbacks = Vec::new();
    if calls != 0 {
        callbacks = (0..)
            .map(|i| rd::<u64>(calls + 8 * i))
            .take_while(|&c| c != 0)
            .collect();
    }
    let mut all = TLS.lock().unwrap_or_else(|e| e.into_inner());
    if slot != 0 {
        wr(slot, all.len() as u32);
    }
    all.push(Tls {
        data,
        callbacks,
        base: image.base,
    });
}

/// The resource of `kind` and `name` (numbers, or strings' addresses) in
/// an image: where it is and how long.
pub unsafe fn resource(image: &Image, kind: u64, name: u64) -> Option<(u64, u32)> {
    let (root, _) = image.resources;
    if root == 0 {
        return None;
    }
    let enter = |dir: u64, want: Option<u64>| -> Option<u32> {
        let n = rd::<u16>(dir + 12) as u64 + rd::<u16>(dir + 14) as u64;
        (0..n)
            .map(|i| (rd::<u32>(dir + 16 + 8 * i), rd::<u32>(dir + 20 + 8 * i)))
            .find(|&(id, _)| match want {
                None => true,
                Some(w) if w < 65536 => id as u64 == w,
                Some(w) => {
                    if id >> 31 == 0 {
                        return false;
                    }
                    let s = root + (id & 0x7fff_ffff) as u64;
                    let have = wide_n((s + 2) as _, rd::<u16>(s) as usize);
                    have.eq_ignore_ascii_case(&wide(w as _))
                }
            })
            .map(|e| e.1)
    };
    let sub = |o: u32| root + (o & 0x7fff_ffff) as u64;
    let names = sub(enter(root, Some(kind))?);
    let langs = sub(enter(names, Some(name))?);
    let e = sub(enter(langs, None)?);
    Some((image.base + rd::<u32>(e) as u64, rd(e + 4)))
}
