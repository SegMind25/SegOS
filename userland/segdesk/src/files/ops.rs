//! What is done with files: copying, moving, the trash, and taking such a
//! thing back. All of it can take long and is done on another thread, which
//! tells how far it is and stops when it is asked to.

use crate::ui;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::SystemTime;

/// How far something is, in bytes.
#[derive(Default)]
pub struct Work {
    pub done: AtomicU64,
    /// 0 while it is not known.
    pub total: AtomicU64,
    pub stop: AtomicBool,
}

impl Work {
    fn go_on(&self) -> io::Result<()> {
        match self.stop.load(Relaxed) {
            true => Err(io::Error::other(STOPPED)),
            false => Ok(()),
        }
    }
}

/// What an error says if the user wanted it.
pub const STOPPED: &str = "stopped";

/// How to take something back.
#[derive(Debug, Clone, PartialEq)]
pub enum Undo {
    /// These were moved: from where, and to where.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// These were put into the trash: from where, and where they are in it.
    Trashed(Vec<(PathBuf, PathBuf)>),
    /// These were made, as copies.
    Made(Vec<PathBuf>),
}

pub fn trash() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map_or_else(|| ui::home().join(".local/share"), PathBuf::from)
        .join("Trash")
}

pub fn exists(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

/// `name`, or `name (2)` and so on if `dir` has one.
pub fn free_name(dir: &Path, name: &OsStr) -> PathBuf {
    let mut p = dir.join(name);
    // The end stays: `a (2).tar.gz`, `a (2).txt`; `.config (2)`.
    let whole = name.as_bytes();
    let text = name.to_string_lossy();
    let stem = match crate::archive::stem(&text) {
        Some(s) => s.len(),
        None => match whole.iter().rposition(|&b| b == b'.') {
            Some(i) if i > 0 => i,
            _ => whole.len(),
        },
    };
    let (stem, end) = whole.split_at(stem.min(whole.len()));
    let mut n = 2;
    while exists(&p) {
        let new = [stem, format!(" ({n})").as_bytes(), end].concat();
        p = dir.join(std::ffi::OsString::from_vec(new));
        n += 1;
    }
    p
}

/// The bytes of all files in `p`, and how many there are.
pub fn measure(p: &Path, stop: &AtomicBool) -> (u64, u64) {
    let Ok(meta) = p.symlink_metadata() else {
        return (0, 0);
    };
    if !meta.is_dir() {
        return (if meta.is_file() { meta.len() } else { 0 }, 1);
    }
    let mut sum = (0, 0);
    for e in fs::read_dir(p).into_iter().flatten().flatten() {
        if stop.load(Relaxed) {
            break;
        }
        let (size, n) = measure(&e.path(), stop);
        sum = (sum.0 + size, sum.1 + n);
    }
    sum
}

fn copy_file(from: &Path, to: &Path, meta: &fs::Metadata, w: &Work) -> io::Result<()> {
    let mut a = fs::File::open(from)?;
    // (Until all of it is there, nobody else reads it.)
    let mut b = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    let mut buf = vec![0; 1 << 20];
    loop {
        w.go_on()?;
        let n = match a.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        b.write_all(&buf[..n])?;
        w.done.fetch_add(n as u64, Relaxed);
    }
    // (FAT has neither: that is no reason to fail.)
    let _ = b.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777));
    if let Ok(t) = meta.modified() {
        let _ = b.set_modified(t);
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, w: &Work) -> io::Result<()> {
    w.go_on()?;
    let meta = from.symlink_metadata()?;
    if meta.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)
    } else if meta.is_dir() {
        fs::DirBuilder::new().mode(0o700).create(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()), w)?;
        }
        let _ = fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o777));
        Ok(())
    } else if meta.is_file() {
        copy_file(from, to, &meta, w)
    } else {
        Err(io::Error::other("neither a file nor a folder"))
    }
}

/// Copies to a name that nothing has; of a copy that fails nothing is left.
fn copy(from: &Path, to: &Path, w: &Work) -> io::Result<()> {
    if exists(to) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    copy_tree(from, to, w).inspect_err(|_| {
        let _ = erase(to);
    })
}

pub fn erase(p: &Path) -> io::Result<()> {
    if p.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

/// Moves to a name that nothing has.
fn shift(from: &Path, to: &Path, w: &Work) -> io::Result<()> {
    if exists(to) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    match fs::rename(from, to) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy(from, to, w)?;
            erase(from)
        }
        r => r,
    }
}

/// Whether both are on one disk, where moving takes no time.
pub fn same_disk(a: &Path, b: &Path) -> bool {
    let dev = |p: &Path| p.symlink_metadata().map(|m| m.dev()).ok();
    dev(a).is_some() && dev(a) == dev(b)
}

fn named(p: &Path) -> String {
    p.file_name()
        .unwrap_or(p.as_os_str())
        .to_string_lossy()
        .into()
}

/// Copies or moves `list` into `dir`. Also when it fails, it tells how to take
/// back what was done.
pub fn put(list: &[PathBuf], dir: &Path, moved: bool, w: &Work) -> (Undo, Result<(), String>) {
    let mut done = Vec::new();
    let r = put_each(list, dir, moved, w, &mut done);
    let undo = match moved {
        true => Undo::Moved(done),
        false => Undo::Made(done.into_iter().map(|d| d.1).collect()),
    };
    (undo, r)
}

fn put_each(
    list: &[PathBuf],
    dir: &Path,
    moved: bool,
    w: &Work,
    done: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), String> {
    let real = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", named(dir)))?;
    if !(moved && list.iter().all(|p| same_disk(p, dir))) {
        let total = list.iter().map(|p| measure(p, &w.stop).0).sum();
        w.total.store(total, Relaxed);
        let free = crate::monitor::disk_space(dir).map(|s| s.1);
        if free.is_some_and(|f| f < total) {
            return Err(format!(
                "It takes {}, and {} are free there.",
                ui::size_text(total),
                ui::size_text(free.unwrap_or(0))
            ));
        }
    }
    for from in list {
        let say = |e: io::Error| format!("{}: {e}", named(from));
        let is_dir = from.symlink_metadata().map_err(say)?.is_dir();
        if is_dir && real.starts_with(from.canonicalize().map_err(say)?) {
            return Err(format!("{} cannot go into itself", named(from)));
        }
        if moved
            && from
                .parent()
                .is_some_and(|p| p.canonicalize().is_ok_and(|p| p == real))
        {
            continue;
        }
        let to = free_name(dir, from.file_name().unwrap_or(OsStr::new("file")));
        if moved {
            shift(from, &to, w)
        } else {
            copy(from, &to, w)
        }
        .map_err(say)?;
        done.push((from.clone(), to));
    }
    Ok(())
}

/// A path as the trash's notes and the clipboard have it: all but the plainest
/// signs as `%20`.
pub fn coded(p: &Path) -> String {
    let mut s = String::new();
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

pub fn decoded(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let two = b
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match two.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) if b[i] == b'%' => {
                out.push(v);
                i += 3;
            }
            _ => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    std::ffi::OsString::from_vec(out).into()
}

/// The files in a list of addresses (`file:///home/...`, one in a line).
pub fn from_list(list: &str) -> Vec<PathBuf> {
    list.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("file://")?;
            // (A computer's name may stand before the path.)
            Some(decoded(&rest[rest.find('/')?..]))
        })
        .collect()
}

pub fn to_list(files: &[PathBuf]) -> String {
    let line = |p: &PathBuf| format!("file://{}\r\n", coded(p));
    files.iter().map(line).collect()
}

/// The note that tells where a thing in the trash was.
fn note(kept: &Path) -> PathBuf {
    let mut name = kept.file_name().unwrap_or_default().to_os_string();
    name.push(".trashinfo");
    trash().join("info").join(name)
}

/// Moves `p` to the trash, with a note of where it was; where it is then.
fn discard(p: &Path, w: &Work) -> io::Result<PathBuf> {
    let (files, info) = (trash().join("files"), trash().join("info"));
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let to = free_name(&files, p.file_name().unwrap_or(OsStr::new("file")));
    let (y, m, d, h, min) = super::date(SystemTime::now());
    let text = format!(
        "[Trash Info]\nPath={}\nDeletionDate={y:04}-{m:02}-{d:02}T{h:02}:{min:02}:00\n",
        coded(p)
    );
    fs::write(note(&to), text)?;
    if let Err(e) = shift(p, &to, w) {
        let _ = fs::remove_file(note(&to));
        return Err(e);
    }
    Ok(to)
}

pub fn discard_all(list: &[PathBuf], w: &Work) -> (Undo, Result<(), String>) {
    let mut done = Vec::new();
    let mut r = Ok(());
    for p in list {
        match discard(p, w) {
            Ok(to) => done.push((p.clone(), to)),
            Err(e) => {
                r = Err(format!("{}: {e}", named(p)));
                break;
            }
        }
    }
    (Undo::Trashed(done), r)
}

/// Where a thing in the trash was.
pub fn origin(kept: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(note(kept)).ok()?;
    let path = text.lines().find_map(|l| l.strip_prefix("Path="))?;
    let p = decoded(path);
    p.is_absolute().then_some(p)
}

/// Puts things from the trash back to where they were. If something new has
/// the name, it gets another one.
pub fn restore(list: &[PathBuf], w: &Work) -> Result<(), String> {
    for kept in list {
        let say = |e: io::Error| format!("{}: {e}", named(kept));
        let to =
            origin(kept).ok_or_else(|| format!("{}: nothing tells where it was", named(kept)))?;
        let dir = to.parent().unwrap_or(Path::new("/"));
        fs::create_dir_all(dir).map_err(say)?;
        let to = free_name(dir, to.file_name().unwrap_or(OsStr::new("file")));
        shift(kept, &to, w).map_err(say)?;
        let _ = fs::remove_file(note(kept));
    }
    Ok(())
}

/// Deletes for good, with the notes of what is in the trash.
pub fn erase_all(list: &[PathBuf], w: &Work) -> Result<(), String> {
    for p in list {
        w.go_on().map_err(|e| e.to_string())?;
        erase(p).map_err(|e| format!("{}: {e}", named(p)))?;
        if p.parent() == Some(&trash().join("files")) {
            let _ = fs::remove_file(note(p));
        }
    }
    Ok(())
}

pub fn empty_trash(w: &Work) -> Result<(), String> {
    for d in ["files", "info"] {
        let all = fs::read_dir(trash().join(d))
            .into_iter()
            .flatten()
            .flatten();
        let all: Vec<PathBuf> = all.map(|e| e.path()).collect();
        erase_all(&all, w)?;
    }
    Ok(())
}

pub fn take_back(u: &Undo, w: &Work) -> Result<(), String> {
    match u {
        Undo::Moved(list) => {
            for (from, to) in list.iter().rev() {
                shift(to, from, w).map_err(|e| format!("{}: {e}", named(from)))?;
            }
            Ok(())
        }
        Undo::Trashed(list) => {
            let kept: Vec<PathBuf> = list.iter().map(|l| l.1.clone()).collect();
            restore(&kept, w)
        }
        // (Something may have been written into them since.)
        Undo::Made(list) => discard_all(list, w).1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("segfiles-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copies_moves_and_takes_back() {
        let d = place("ops");
        let w = Work::default();
        fs::create_dir_all(d.join("a/sub")).unwrap();
        fs::write(d.join("a/sub/x.txt"), "hello").unwrap();
        std::os::unix::fs::symlink("x.txt", d.join("a/sub/l")).unwrap();
        let (undo, r) = put(&[d.join("a")], &d, false, &w);
        r.unwrap();
        assert_eq!(undo, Undo::Made(vec![d.join("a (2)")]));
        assert_eq!(fs::read(d.join("a (2)/sub/x.txt")).unwrap(), b"hello");
        let link = fs::read_link(d.join("a (2)/sub/l")).unwrap();
        assert_eq!(link, Path::new("x.txt"));
        assert_eq!((w.done.load(Relaxed), w.total.load(Relaxed)), (5, 5));

        let (undo, r) = put(&[d.join("a (2)/sub/x.txt")], &d, true, &w);
        r.unwrap();
        assert!(d.join("x.txt").exists() && !d.join("a (2)/sub/x.txt").exists());
        take_back(&undo, &w).unwrap();
        assert!(!d.join("x.txt").exists() && d.join("a (2)/sub/x.txt").exists());

        // Not into itself, also not by another way there.
        assert!(put(&[d.join("a")], &d.join("a/sub"), false, &w).1.is_err());
        std::os::unix::fs::symlink(d.join("a/sub"), d.join("way")).unwrap();
        assert!(put(&[d.join("a")], &d.join("way"), true, &w).1.is_err());
        assert!(d.join("a/sub/x.txt").exists());

        // What is stopped leaves nothing half done.
        w.stop.store(true, Relaxed);
        let r = put(&[d.join("a")], &d, false, &w).1;
        assert!(r.unwrap_err().ends_with(STOPPED) && !d.join("a (3)").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn names() {
        let d = place("names");
        for f in ["x.txt", "b.tar.gz", ".config"] {
            fs::write(d.join(f), "").unwrap();
        }
        let free = |n: &str| free_name(&d, n.as_ref());
        assert_eq!(free("x.txt"), d.join("x (2).txt"));
        assert_eq!(free("b.tar.gz"), d.join("b (2).tar.gz"));
        assert_eq!(free(".config"), d.join(".config (2)"));
        assert_eq!(free("new"), d.join("new"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn addresses() {
        let p = PathBuf::from("/home/é a%/100% (1).txt");
        assert_eq!(decoded(&coded(&p)), p);
        assert_eq!(coded(Path::new("/a b")), "/a%20b");
        assert_eq!(decoded("/50%"), Path::new("/50%"));
        assert_eq!(
            from_list(&to_list(&[p.clone(), "/x".into()])),
            [p, "/x".into()]
        );
        let others = "# x\nhttp://a/b\nfile://pc/tmp/a%20b\n";
        assert_eq!(from_list(others), [PathBuf::from("/tmp/a b")]);
    }
}
