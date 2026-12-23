//! The registry, random numbers, folders, and starting other things:
//! advapi32, bcrypt, shell32, ole32, shlwapi.

use super::sync::{Object, handle, lock, object};
use super::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Every value of the registry: `KEY\\PATH` and name to type and bytes. It
/// is a text file in the user's home.
type Registry = BTreeMap<(String, String), (u32, Vec<u8>)>;

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn registry_file() -> PathBuf {
    crate::ui::home().join(".config/segwin/registry")
}

/// One line a value: key, name, type and bytes in hex, tabs between.
fn read_registry() -> Registry {
    let text = std::fs::read_to_string(registry_file()).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut p = l.split('\t');
            let (k, n) = (p.next()?.to_string(), p.next()?.to_string());
            let kind = p.next()?.parse().ok()?;
            let hex = p.next().unwrap_or("");
            let b = (0..hex.len() / 2)
                .filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
                .collect();
            Some(((k, n), (kind, b)))
        })
        .collect()
}

fn registry<R>(f: impl FnOnce(&mut Registry) -> (R, bool)) -> R {
    let mut r = lock(&REGISTRY);
    let r = r.get_or_insert_with(read_registry);
    let (v, changed) = f(r);
    if changed {
        let mut out = String::new();
        for ((k, n), (kind, b)) in r.iter() {
            let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
            out += &format!("{k}\t{n}\t{kind}\t{hex}\n");
        }
        let file = registry_file();
        if let Some(d) = file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(file, out);
    }
    v
}

fn key(h: u64, sub: &str) -> Option<String> {
    let base = match h as u32 {
        0x8000_0000 => "hkcr".to_string(),
        0x8000_0001 => "hkcu".into(),
        0x8000_0002 => "hklm".into(),
        0x8000_0003 => "hku".into(),
        0x8000_0005 => "hkcc".into(),
        _ => match object(h)? {
            Object::Key(k) => k.to_string(),
            _ => return None,
        },
    };
    let sub = sub.trim_matches('\\').to_lowercase().replace('\t', " ");
    Some(if sub.is_empty() {
        base
    } else {
        format!("{base}\\{sub}")
    })
}

/// A key is there if it, or one in it, has a value.
fn there(r: &Registry, k: &str) -> bool {
    let inside = format!("{k}\\");
    r.keys().any(|(x, _)| x == k || x.starts_with(&inside))
}

unsafe fn open(h: u64, sub: &str, make: bool, to: *mut u64, did: *mut u32) -> i32 {
    let Some(k) = key(h, sub) else { return 6 };
    let had = registry(|r| {
        let had = there(r, &k);
        if !had && make {
            // An empty name with no type marks a key without values.
            r.insert((k.clone(), String::new()), (u32::MAX, Vec::new()));
        }
        (had, !had && make)
    });
    if !had && !make {
        return 2;
    }
    if !did.is_null() {
        *did = 1 + had as u32;
    }
    *to = handle(Object::Key(Arc::new(k)));
    0
}

unsafe fn query(h: u64, sub: &str, name: &str, kind: *mut u32, to: *mut u8, n: *mut u32) -> i32 {
    let Some(k) = key(h, sub) else { return 6 };
    let found = registry(|r| (r.get(&(k, name.to_lowercase())).cloned(), false));
    let Some((t, b)) = found.filter(|v| v.0 != u32::MAX) else {
        return 2;
    };
    if !kind.is_null() {
        *kind = t;
    }
    if n.is_null() {
        return 0;
    }
    let room = std::mem::replace(&mut *n, b.len() as u32);
    if to.is_null() {
        return 0;
    }
    if (room as usize) < b.len() {
        return 234;
    }
    std::ptr::copy_nonoverlapping(b.as_ptr(), to, b.len());
    0
}

fn set(h: u64, name: &str, kind: u32, b: &[u8]) -> i32 {
    let Some(k) = key(h, "") else { return 6 };
    let name = name.to_lowercase().replace('\t', " ");
    registry(|r| (r.insert((k, name), (kind, b.to_vec())), true));
    0
}

fn random(p: *mut u8, n: usize) {
    let mut at = 0;
    while at < n {
        let k = unsafe { syscall(318, p.wrapping_add(at), (n - at).min(256), 0i64) };
        if k <= 0 {
            break;
        }
        at += k as usize;
    }
}

fn user() -> String {
    kernel::variable("USERNAME").unwrap_or_default()
}

/// A folder of the user's, by its CSIDL number.
/// A folder as the shell names it: here, one item that holds its path.
pub fn id_list(p: &Path) -> u64 {
    let mut w = utf16(&from_path(p));
    w.insert(0, 2 * w.len() as u16 + 2);
    w.push(0);
    unsafe {
        let to = kernel::heap(0, 2 * w.len(), false);
        std::ptr::copy_nonoverlapping(w.as_ptr(), to as *mut u16, w.len());
        to
    }
}

fn folder(n: u32) -> PathBuf {
    let home = crate::ui::home();
    match n & 0xff {
        0x05 | 0x0c => home.join("Documents"),
        0x0d => home.join("Music"),
        0x0e => home.join("Videos"),
        0x27 => home.join("Pictures"),
        0x1a => home.join(".config"),
        0x1c => home.join(".local/share"),
        0x23 => "/var/lib".into(),
        0x24 | 0x25 => "/Windows".into(),
        0x26 | 0x2a => "/opt".into(),
        _ => home,
    }
}

/// Opens a file, folder or address with SegOS's program for it.
fn show(what: &str) -> bool {
    use crate::ui::start;
    let web = ["http://", "https://", "mailto:"];
    if web.iter().any(|w| what.starts_with(w)) {
        return start("firefox", &[what.as_ref()]).is_ok();
    }
    let p = to_path(what);
    let ext = p
        .extension()
        .map_or(String::new(), |e| e.to_string_lossy().to_lowercase());
    let with = match ext.as_str() {
        _ if p.is_dir() => "segfiles",
        "exe" => "segwin",
        "png" | "jpg" | "jpeg" | "bmp" | "ppm" => "segview",
        "html" | "htm" | "pdf" | "svg" => "firefox",
        _ => "segedit",
    };
    p.exists() && start(with, &[p.as_os_str()]).is_ok()
}

api! { table;
    fn RegOpenKeyExW(h: u64, sub: *const u16, _o: u32, _a: u32, to: *mut u64) -> i32 {
        open(h, &wide(sub), false, to, std::ptr::null_mut())
    }
    fn RegOpenKeyExA(h: u64, sub: *const u8, _o: u32, _a: u32, to: *mut u64) -> i32 {
        open(h, &narrow(sub), false, to, std::ptr::null_mut())
    }
    fn RegCreateKeyExW(h: u64, sub: *const u16, _r: u32, _c: u64, _o: u32, _a: u32, _s: u64, to: *mut u64, did: *mut u32) -> i32 {
        open(h, &wide(sub), true, to, did)
    }
    fn RegCreateKeyExA(h: u64, sub: *const u8, _r: u32, _c: u64, _o: u32, _a: u32, _s: u64, to: *mut u64, did: *mut u32) -> i32 {
        open(h, &narrow(sub), true, to, did)
    }
    fn RegCloseKey(h: u64) -> i32 { sync::close(h); 0 }
    fn RegFlushKey(_h: u64) -> i32 { 0 }
    fn RegQueryValueExW(h: u64, n: *const u16, _r: u64, kind: *mut u32, to: *mut u8, len: *mut u32) -> i32 {
        query(h, "", &wide(n), kind, to, len)
    }
    fn RegGetValueW(h: u64, sub: *const u16, n: *const u16, _f: u32, kind: *mut u32, to: *mut u8, len: *mut u32) -> i32 {
        query(h, &wide(sub), &wide(n), kind, to, len)
    }
    fn RegQueryValueExA(h: u64, n: *const u8, _r: u64, kind: *mut u32, to: *mut u8, len: *mut u32) -> i32 {
        // Kept as UTF-16; given back as bytes.
        let (mut b, mut k, mut t) = (vec![0u8; 65536], 65536u32, 0u32);
        let e = query(h, "", &narrow(n), &mut t, b.as_mut_ptr(), &mut k);
        if e != 0 {
            return e;
        }
        b.truncate(k as usize);
        if matches!(t, 1 | 2 | 7) {
            let w: Vec<u16> = b.chunks(2).map(|c| c[0] as u16 | (*c.get(1).unwrap_or(&0) as u16) << 8).collect();
            b = String::from_utf16_lossy(&w).into_bytes();
        }
        if !kind.is_null() {
            *kind = t;
        }
        if len.is_null() {
            return 0;
        }
        let room = std::mem::replace(&mut *len, b.len() as u32);
        if to.is_null() {
            return 0;
        }
        if (room as usize) < b.len() {
            return 234;
        }
        std::ptr::copy_nonoverlapping(b.as_ptr(), to, b.len());
        0
    }
    fn RegSetValueExW(h: u64, n: *const u16, _r: u32, kind: u32, p: *const u8, len: u32) -> i32 {
        set(h, &wide(n), kind, part(p, len as usize))
    }
    fn RegSetValueExA(h: u64, n: *const u8, _r: u32, kind: u32, p: *const u8, len: u32) -> i32 {
        let b = part(p, len as usize);
        if matches!(kind, 1 | 2 | 7) {
            let s = String::from_utf8_lossy(b);
            let w: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            return set(h, &narrow(n), kind, &w);
        }
        set(h, &narrow(n), kind, b)
    }
    fn RegDeleteValueW(h: u64, n: *const u16) -> i32 {
        let Some(k) = key(h, "") else { return 6 };
        let n = wide(n).to_lowercase();
        registry(|r| {
            let had = r.remove(&(k.clone(), n)).is_some();
            if had && !there(r, &k) {
                r.insert((k, String::new()), (u32::MAX, Vec::new()));
            }
            (if had { 0 } else { 2 }, had)
        })
    }
    fn RegDeleteKeyW(h: u64, sub: *const u16) -> i32 {
        let Some(k) = key(h, &wide(sub)) else { return 6 };
        registry(|r| {
            let n = r.len();
            r.retain(|(x, _), _| *x != k);
            (if r.len() < n { 0 } else { 2 }, r.len() < n)
        })
    }
    fn RegDeleteTreeW(h: u64, sub: *const u16) -> i32 {
        let Some(k) = key(h, &if sub.is_null() { String::new() } else { wide(sub) }) else { return 6 };
        let inside = format!("{k}\\");
        registry(|r| {
            let n = r.len();
            r.retain(|(x, _), _| *x != k && !x.starts_with(&inside));
            (if r.len() < n { 0 } else { 2 }, r.len() < n)
        })
    }
    fn RegEnumKeyExW(h: u64, i: u32, to: *mut u16, n: *mut u32, _r: u64, _c: u64, _d: u64, _t: u64) -> i32 {
        let Some(k) = key(h, "") else { return 6 };
        let inside = format!("{k}\\");
        let list: std::collections::BTreeSet<String> = registry(|r| {
            let names = r.keys().filter_map(|(x, _)| x.strip_prefix(&inside)?.split('\\').next().map(String::from));
            (names.collect(), false)
        });
        let Some(name) = list.into_iter().nth(i as usize) else { return 259 };
        let len = put_wide(&name, to, *n as usize);
        if len >= *n {
            return 234;
        }
        *n = len;
        0
    }
    fn RegEnumKeyExA(h: u64, i: u32, to: *mut u8, n: *mut u32, _r: u64, _c: u64, _d: u64, _t: u64) -> i32 {
        let mut b = [0u16; 260];
        let mut len = 260;
        let r = RegEnumKeyExW(h, i, b.as_mut_ptr(), &mut len, 0, 0, 0, 0);
        if r == 0 {
            *n = put_bytes(wide(b.as_ptr()).as_bytes(), to, *n as usize);
        }
        r
    }
    fn RegEnumValueW(h: u64, i: u32, to: *mut u16, n: *mut u32, _r: u64, kind: *mut u32, p: *mut u8, len: *mut u32) -> i32 {
        let Some(k) = key(h, "") else { return 6 };
        let name = registry(|r| {
            let all = r.iter().filter(|((x, _), v)| *x == k && v.0 != u32::MAX);
            (all.map(|((_, n), _)| n.clone()).nth(i as usize), false)
        });
        let Some(name) = name else { return 259 };
        let l = put_wide(&name, to, *n as usize);
        if l >= *n {
            return 234;
        }
        *n = l;
        query(h, "", &name, kind, p, len)
    }
    fn GetUserNameW(to: *mut u16, n: *mut u32) -> Bool {
        let s = user();
        let ok = s.encode_utf16().count() < *n as usize;
        *n = put_wide(&s, to, *n as usize) + ok as u32;
        ok as Bool
    }
    fn GetUserNameA(to: *mut u8, n: *mut u32) -> Bool {
        let s = user();
        let ok = s.len() < *n as usize;
        *n = put_bytes(s.as_bytes(), to, *n as usize) + ok as u32;
        ok as Bool
    }
    fn SystemFunction036(p: *mut u8, n: u32) -> u8 { random(p, n as usize); 1 }
    fn ProcessPrng(p: *mut u8, n: usize) -> Bool { random(p, n); 1 }
    fn BCryptGenRandom(_a: u64, p: *mut u8, n: u32, _f: u32) -> i32 { random(p, n as usize); 0 }
    fn CryptAcquireContextW(to: *mut u64, _c: u64, _p: u64, _t: u32, _f: u32) -> Bool { *to = 1; 1 }
    fn CryptAcquireContextA(to: *mut u64, _c: u64, _p: u64, _t: u32, _f: u32) -> Bool { *to = 1; 1 }
    fn CryptGenRandom(_c: u64, n: u32, p: *mut u8) -> Bool { random(p, n as usize); 1 }
    fn CryptReleaseContext(_c: u64, _f: u32) -> Bool { 1 }

    fn GetUserProfileDirectoryW(_t: u64, to: *mut u16, n: *mut u32) -> Bool {
        let s = from_path(&crate::ui::home());
        let need = s.encode_utf16().count() as u32 + 1;
        let ok = !to.is_null() && *n >= need;
        if ok {
            put_wide(&s, to, *n as usize);
        } else {
            set_error(122);
        }
        *n = need;
        ok as Bool
    }
    fn OpenProcessToken(_p: u64, _a: u32, to: *mut u64) -> Bool { *to = handle(Object::Key(Arc::new("token".into()))); 1 }
    fn CommandLineToArgvW(line: *const u16, n: *mut i32) -> u64 {
        let all: Vec<Vec<u16>> = split_line(&wide(line)).iter().map(|s| utf16(s)).collect();
        *n = all.len() as i32;
        let head = 8 * (all.len() + 1);
        let p = kernel::heap(0, head + 2 * all.iter().map(Vec::len).sum::<usize>(), true);
        let mut at = p + head as u64;
        for (i, s) in all.iter().enumerate() {
            *(p as *mut u64).add(i) = at;
            std::ptr::copy_nonoverlapping(s.as_ptr(), at as *mut u16, s.len());
            at += 2 * s.len() as u64;
        }
        p
    }
    fn SHGetFolderPathW(_w: u64, n: u32, _t: u64, _f: u32, to: *mut u16) -> i32 { put_wide(&from_path(&folder(n)), to, 260); 0 }
    fn SHGetSpecialFolderPathW(_w: u64, to: *mut u16, n: u32, _c: Bool) -> Bool { put_wide(&from_path(&folder(n)), to, 260); 1 }
    fn SHGetSpecialFolderLocation(_w: u64, n: u32, to: *mut u64) -> i32 { *to = id_list(&folder(n)); 0 }
    fn SHGetFolderLocation(w: u64, n: u32, _t: u64, _f: u32, to: *mut u64) -> i32 { SHGetSpecialFolderLocation(w, n, to) }
    fn SHGetPathFromIDListW(p: *const u16, to: *mut u16) -> Bool { if p.is_null() { return 0; } put_wide(&wide(p.add(1)), to, 260); 1 }
    fn ILFree(p: u64) { CoTaskMemFree(p) }
    fn SHGetKnownFolderPath(id: *const u32, _f: u32, _t: u64, to: *mut u64) -> i32 {
        let p = folder(match *id {
            0x3eb6_85db => 0x1a,
            0xf1b3_2785 => 0x1c,
            0xfdd3_9ad0 => 0x05,
            0x4bd8_d571 => 0x0d,
            0x33e2_8130 => 0x27,
            0x5e6c_858f => 0x28,
            _ => 0x28,
        });
        let w = utf16(&from_path(&p));
        *to = kernel::heap(0, 2 * w.len(), false);
        std::ptr::copy_nonoverlapping(w.as_ptr(), *to as *mut u16, w.len());
        0
    }
    fn ShellExecuteW(_w: u64, _o: u64, file: *const u16, _a: u64, _d: u64, _s: i32) -> u64 { if show(&wide(file)) { 42 } else { 2 } }
    fn ShellExecuteA(_w: u64, _o: u64, file: *const u8, _a: u64, _d: u64, _s: i32) -> u64 { if show(&narrow(file)) { 42 } else { 2 } }
    fn DragAcceptFiles(_w: u64, _on: Bool) {}
    fn CoInitialize(_p: u64) -> i32 { 0 }
    fn CoInitializeEx(_p: u64, _f: u32) -> i32 { 0 }
    fn OleInitialize(_p: u64) -> i32 { 0 }
    fn CoUninitialize() {}
    fn OleUninitialize() {}
    fn CoTaskMemAlloc(n: usize) -> u64 { kernel::heap(0, n, false) }
    fn CoTaskMemFree(p: u64) { kernel::heap_free(p) }
    fn CoCreateInstance(_c: u64, _o: u64, _x: u32, _i: u64, to: *mut u64) -> i32 { *to = 0; 0x8004_0154u32 as i32 }
    fn PathFileExistsW(p: *const u16) -> Bool { to_path(&wide(p)).exists() as Bool }
    fn PathIsDirectoryW(p: *const u16) -> Bool { to_path(&wide(p)).is_dir() as Bool }
    fn PathFindFileNameW(p: *const u16) -> *const u16 {
        let s = wide(p);
        let at = s.rfind(['\\', '/']).map_or(0, |i| i + 1);
        p.add(s[..at].encode_utf16().count())
    }
    fn PathFindExtensionW(p: *const u16) -> *const u16 {
        let s = wide(p);
        let name = s.rfind(['\\', '/']).map_or(0, |i| i + 1);
        let at = s[name..].rfind('.').map_or(s.len(), |i| name + i);
        p.add(s[..at].encode_utf16().count())
    }
    fn PlaySoundW(_s: u64, _m: u64, _f: u32) -> Bool { 1 }
    fn Beep(_f: u32, _ms: u32) -> Bool { 1 }
}
