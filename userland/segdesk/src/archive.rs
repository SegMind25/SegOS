//! segarchive: zip, tar, 7z, rar and other archives. Shows what is in one
//! and unpacks it into a folder beside it; makes one of files (as the file
//! manager's button does). libarchive's `bsdtar`, that pacman needs too,
//! does the reading and writing.
//!
//!     segarchive ARCHIVE
//!     segarchive --make NAME.zip FILE...

use crate::gfx::Rect;
use crate::icons::Icon;
use crate::ui::{self, App, Look, Ui, code};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BAR: i32 = 50;
const ROW: i32 = 24;
const ENDS: [&str; 14] = [
    ".zip", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.zst", ".tar.bz2", ".tbz2", ".7z",
    ".rar", ".cpio", ".jar", ".iso",
];

/// The name without an archive's ending; None if it is no archive's.
pub fn stem(name: &str) -> Option<&str> {
    let low = name.to_ascii_lowercase();
    // (".tar.gz" before ".gz": the longest.)
    let ends = ENDS.iter().filter(|e| low.ends_with(*e));
    let n = ends.map(|e| e.len()).max()?;
    // (Letters outside ASCII keep their length in small ones.)
    name.get(..name.len() - n).filter(|s| !s.is_empty())
}

fn run(args: &[&OsStr], dir: Option<&Path>) -> Result<String, String> {
    let mut c = Command::new("bsdtar");
    if let Some(d) = dir {
        c.current_dir(d);
    }
    let o = c
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("bsdtar: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&o.stderr);
    let last = said.lines().rev().find(|l| !l.contains("Error exit"));
    let last = last.unwrap_or("bsdtar did not say why");
    Err(last.trim_start_matches("bsdtar: ").to_string())
}

/// `name` in `dir`, or `name (2)` and so on if there is one.
fn free(dir: &Path, name: &str, end: &str) -> PathBuf {
    let mut p = dir.join(format!("{name}{end}"));
    let mut n = 2;
    while p.symlink_metadata().is_ok() {
        p = dir.join(format!("{name} ({n}){end}"));
        n += 1;
    }
    p
}

/// Unpacks into a new folder beside it, whose path it returns.
pub fn unpack(p: &Path) -> Result<PathBuf, String> {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    let dir = p.parent().unwrap_or(Path::new("/"));
    let to = free(dir, stem(&name).unwrap_or("Archive"), "");
    std::fs::create_dir(&to).map_err(|e| e.to_string())?;
    // (bsdtar refuses names that lead out of the folder.)
    let r = run(
        &["-xf".as_ref(), p.as_os_str(), "-C".as_ref(), to.as_os_str()],
        None,
    );
    if let Err(e) = r {
        // Only if nothing at all came out of it.
        let _ = std::fs::remove_dir(&to);
        return Err(e);
    }
    Ok(to)
}

/// Packs `files`, all of one folder, into a new archive there; its path.
pub fn pack(files: &[PathBuf], end: &str) -> Result<PathBuf, String> {
    let first = files.first().ok_or("nothing to pack")?;
    let dir = first.parent().unwrap_or(Path::new("/"));
    let name = match files {
        [one] => one.file_stem().unwrap_or_default().to_string_lossy(),
        _ => "Archive".into(),
    };
    let to = free(dir, &name, end);
    let names: Vec<PathBuf> = files
        .iter()
        .filter_map(|f| f.file_name())
        // (Not to be taken for an option.)
        .map(|n| Path::new(".").join(n))
        .collect();
    let mut args: Vec<&OsStr> = vec!["-acf".as_ref(), to.as_os_str()];
    args.extend(names.iter().map(|n| n.as_os_str()));
    if let Err(e) = run(&args, Some(dir)) {
        let _ = std::fs::remove_file(&to);
        return Err(e);
    }
    Ok(to)
}

type Job<T> = Arc<Mutex<Option<Result<T, String>>>>;

fn start<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Job<T> {
    let job: Job<T> = Arc::default();
    let j = job.clone();
    std::thread::spawn(move || {
        let r = f();
        *j.lock().unwrap() = Some(r);
    });
    job
}

fn done<T>(job: &mut Option<Job<T>>) -> Option<Result<T, String>> {
    let r = job.as_ref()?.lock().unwrap().take()?;
    *job = None;
    Some(r)
}

struct Archive {
    file: PathBuf,
    names: Vec<String>,
    reading: Option<Job<String>>,
    unpacking: Option<Job<PathBuf>>,
    say: String,
    off: i32,
}

pub fn main(args: &[String]) {
    if args.get(1).is_some_and(|a| a == "--make") && args.len() > 3 {
        let files: Vec<PathBuf> = args[3..]
            .iter()
            .filter_map(|f| Path::new(f).canonicalize().ok())
            .collect();
        let end = args[2].rfind('.').map_or(".zip", |i| &args[2][i..]);
        match pack(&files, end) {
            Ok(p) => println!("{}", p.display()),
            Err(e) => {
                eprintln!("segarchive: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let file = args.get(1).filter(|a| !a.starts_with("--"));
    let mut a = Archive {
        file: PathBuf::new(),
        names: Vec::new(),
        reading: None,
        unpacking: None,
        say: String::new(),
        off: 0,
    };
    match file.map(|f| Path::new(f).canonicalize()) {
        Some(Ok(f)) => {
            a.file = f.clone();
            a.reading = Some(start(move || run(&["-tf".as_ref(), f.as_os_str()], None)));
        }
        Some(Err(e)) => a.say = e.to_string(),
        None => a.say = "Open an archive from Files, or pack files there.".into(),
    }
    ui::run("segarchive", args, 620, 460, &mut a);
}

impl App for Archive {
    fn every(&self) -> Option<Duration> {
        let busy = self.reading.is_some() || self.unpacking.is_some();
        busy.then_some(Duration::from_millis(150))
    }

    fn frame(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let name = self.file.file_name().unwrap_or_default().to_string_lossy();
        ui.title = match name.is_empty() {
            true => "Archives".into(),
            false => name.into_owned(),
        };
        match done(&mut self.reading) {
            Some(Ok(list)) => {
                let names = list.lines().map(|n| n.trim_start_matches("./"));
                self.names = names.map(String::from).collect();
                self.names.sort();
            }
            Some(Err(e)) => self.say = e,
            None => {}
        }
        match done(&mut self.unpacking) {
            Some(Ok(to)) => {
                self.say = format!("It is in {}", to.display());
                let _ = ui::start(ui::files(), &[to.as_os_str()]);
            }
            Some(Err(e)) => self.say = format!("It cannot be unpacked: {e}"),
            None => {}
        }
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        ui.fill(Rect::new(0, 0, ui.w, BAR), ui.side());
        let busy = self.unpacking.is_some();
        let text = match (busy, self.reading.is_some(), self.say.is_empty()) {
            (true, ..) => "Unpacking...".into(),
            (_, true, _) => "Reading...".into(),
            (_, _, false) => self.say.clone(),
            _ => format!("{} files and folders", self.names.len()),
        };
        ui.label(Rect::new(16, 0, ui.w - 170, BAR), 13, &text, t.text);
        let r = Rect::new(ui.w - 142, 9, 130, 32);
        if !self.names.is_empty() {
            let look = if busy { Look::Plain } else { Look::Main };
            if (ui.button(r, "Unpack here", look) || ui.pressed(code::ENTER)) && !busy {
                let f = self.file.clone();
                self.say.clear();
                self.unpacking = Some(start(move || unpack(&f)));
            }
        }
        let area = Rect::new(0, BAR, ui.w, ui.h - BAR);
        ui.clip = area;
        let first = (self.off / ROW).max(0) as usize;
        for (i, n) in self.names.iter().enumerate().skip(first) {
            let y = area.y + 6 + ROW * i as i32 - self.off;
            if y > ui.h {
                break;
            }
            let dir = n.ends_with('/');
            let icon = if dir {
                Icon::Folder
            } else {
                crate::files::kind(n)
            };
            let ink = if dir { t.accent } else { t.dim };
            ui.icon(icon, 26, y + ROW / 2, 16, ink);
            ui.label(Rect::new(44, y, ui.w - 70, ROW), 12, n, t.text);
        }
        let len = ROW * self.names.len() as i32 + 12;
        ui.scroll(100, area, len, &mut self.off);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(stem("a.tar.gz"), Some("a"));
        assert_eq!(stem("My Files.ZIP"), Some("My Files"));
        assert_eq!(stem("a.txt"), None);
        assert_eq!(stem(".zip"), None);
    }

    #[test]
    fn there_and_back() {
        if Command::new("bsdtar").arg("--version").output().is_err() {
            return;
        }
        let d = std::env::temp_dir().join(format!("segarchive-{}", std::process::id()));
        std::fs::create_dir_all(d.join("-x")).unwrap();
        std::fs::write(d.join("-x/a.txt"), "hello").unwrap();
        for end in [".zip", ".tar.gz", ".tar.zst"] {
            let p = pack(&[d.join("-x")], end).unwrap();
            let to = unpack(&p).unwrap();
            assert_eq!(std::fs::read(to.join("-x/a.txt")).unwrap(), b"hello");
        }
        std::fs::write(d.join("bad.zip"), "no archive").unwrap();
        assert!(unpack(&d.join("bad.zip")).is_err());
        assert!(!d.join("bad").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
