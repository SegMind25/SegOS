//! What files look like from outside: small pictures of pictures, and what is
//! told of the one that is chosen. Threads of their own read them, and what
//! nobody waits for any more is left out.

use super::ops;
use crate::icons::Icon;
use crate::image::{Image, read, scale};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

/// Larger files are not read for a small picture of them.
const LARGEST: u64 = 40 << 20;
/// So many dots of small pictures are kept (48 MB).
const KEPT: usize = 12 << 20;

type Key = (PathBuf, Option<SystemTime>, i32);

#[derive(Default)]
struct Shelf {
    /// None for one that is asked for, or that cannot be made.
    found: HashMap<Key, Option<Arc<Image>>>,
    todo: Vec<Key>,
    dots: usize,
}

pub struct Thumbs(Arc<(Mutex<Shelf>, Condvar)>);

impl Thumbs {
    pub fn new(news: Arc<AtomicBool>) -> Thumbs {
        let all: Arc<(Mutex<Shelf>, Condvar)> = Arc::default();
        let own = all.clone();
        std::thread::spawn(move || {
            loop {
                let mut s = own.0.lock().unwrap();
                // The last one asked for is what is looked at now.
                let key = loop {
                    match s.todo.pop() {
                        Some(k) => break k,
                        None => s = own.1.wait(s).unwrap(),
                    }
                };
                drop(s);
                // (A broken picture is only not shown.)
                let made = std::panic::catch_unwind(|| small(&key.0, key.2));
                let Ok(Some(i)) = made else { continue };
                let mut s = own.0.lock().unwrap();
                if s.dots > KEPT {
                    s.found.retain(|_, i| i.is_none());
                    s.dots = 0;
                }
                s.dots += i.px.len();
                s.found.insert(key, Some(Arc::new(i)));
                news.store(true, Relaxed);
            }
        });
        Thumbs(all)
    }

    /// The picture in this file, no larger than `size`, if it is made yet.
    pub fn get(&self, p: &Path, time: Option<SystemTime>, size: i32) -> Option<Arc<Image>> {
        let key = (p.to_path_buf(), time, size);
        let mut s = self.0.0.lock().unwrap();
        if let Some(i) = s.found.get(&key) {
            return i.clone();
        }
        s.found.insert(key.clone(), None);
        s.todo.push(key);
        // Those that were scrolled past long ago are asked for again if they
        // come back.
        if s.todo.len() > 300 {
            let old: Vec<Key> = s.todo.drain(..100).collect();
            for k in old {
                s.found.remove(&k);
            }
        }
        self.0.1.notify_one();
        None
    }
}

fn small(p: &Path, size: i32) -> Option<Image> {
    let meta = std::fs::metadata(p).ok()?;
    if !meta.is_file() || meta.len() > LARGEST {
        return None;
    }
    let whole = read(&std::fs::read(p).ok()?)?;
    let most = whole.w.max(whole.h).max(1);
    if most <= size {
        return Some(whole);
    }
    Some(scale(&whole, whole.w * size / most, whole.h * size / most))
}

/// What is told of the chosen files.
#[derive(Default, Clone)]
pub struct About {
    pub facts: Vec<(&'static str, String)>,
    /// How a text begins.
    pub text: Vec<String>,
}

/// Finds out about files, one after the other's question.
#[derive(Default)]
pub struct Asked {
    of: Vec<PathBuf>,
    time: Option<SystemTime>,
    stop: Arc<AtomicBool>,
    found: Arc<Mutex<About>>,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Asked {
    /// What is known by now of `list`, whose first was changed at `time`.
    pub fn about(
        &mut self,
        list: &[PathBuf],
        time: Option<SystemTime>,
        news: &Arc<AtomicBool>,
    ) -> About {
        if self.of != list || self.time != time {
            // (The one before is stopped by this.)
            *self = Asked::default();
            (self.of, self.time) = (list.to_vec(), time);
            let (list, news) = (list.to_vec(), news.clone());
            let (stop, found) = (self.stop.clone(), self.found.clone());
            std::thread::spawn(move || {
                let tell = |a: &About| {
                    *found.lock().unwrap() = a.clone();
                    news.store(true, Relaxed);
                };
                look(&list, &stop, &tell);
            });
        }
        self.found.lock().unwrap().clone()
    }
}

fn look(list: &[PathBuf], stop: &AtomicBool, tell: &dyn Fn(&About)) {
    let mut a = About::default();
    if let [p] = list {
        let Ok(meta) = p.symlink_metadata() else {
            return;
        };
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        if let Ok(to) = std::fs::read_link(p) {
            a.facts.push(("Leads to", to.display().to_string()));
        }
        if meta.is_file() {
            a.facts.push(("Size", crate::ui::size_text(meta.len())));
            if super::kind(&name) == Icon::File {
                a.text = beginning(p);
            }
        }
        if let Ok(t) = meta.modified() {
            a.facts.push(("Changed", super::date_text(t)));
        }
        let owner = owner(meta.uid()).unwrap_or(meta.uid().to_string());
        a.facts.push(("Owner", owner));
        a.facts.push(("Rights", rights(meta.mode())));
        if let Some(from) = ops::origin(p).filter(|_| p.starts_with(ops::trash())) {
            a.facts.push(("Was", from.display().to_string()));
        }
        if !meta.is_dir() {
            return tell(&a);
        }
    }
    tell(&a);
    // (This can take long: the rest is there before.)
    let sums = list.iter().map(|p| ops::measure(p, stop));
    let (size, n) = sums.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    if !stop.load(Relaxed) {
        let files = if n == 1 { "file" } else { "files" };
        let text = format!("{} in {n} {files}", crate::ui::size_text(size));
        a.facts.insert(0, ("Size", text));
        tell(&a);
    }
}

/// The first lines of a file, if it is a text.
fn beginning(p: &Path) -> Vec<String> {
    let mut d = Vec::new();
    let Ok(f) = std::fs::File::open(p) else {
        return Vec::new();
    };
    let _ = f.take(6000).read_to_end(&mut d);
    // (The last letter may be cut in two.)
    let text = match std::str::from_utf8(&d) {
        Ok(t) => t,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&d[..e.valid_up_to()]).unwrap_or("")
        }
        Err(_) => "",
    };
    if text.contains('\0') {
        return Vec::new();
    }
    let line = |l: &str| l.replace('\t', "    ").chars().take(120).collect();
    text.lines().take(60).map(line).collect()
}

fn owner(id: u32) -> Option<String> {
    let all = std::fs::read_to_string("/etc/passwd").ok()?;
    all.lines().find_map(|l| {
        let w: Vec<&str> = l.split(':').collect();
        (w.get(2)?.parse() == Ok(id)).then(|| w[0].to_string())
    })
}

/// `rwxr-xr-x`
fn rights(mode: u32) -> String {
    (0..9)
        .map(|i| match mode >> (8 - i) & 1 {
            0 => '-',
            _ => ['r', 'w', 'x'][i as usize % 3],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn told_of_a_text() {
        assert_eq!(rights(0o100754), "rwxr-xr--");
        let f = std::env::temp_dir().join(format!("segfiles-glance-{}", std::process::id()));
        std::fs::write(&f, "one\n\ttwo\n").unwrap();
        let said = Mutex::new(About::default());
        look(std::slice::from_ref(&f), &AtomicBool::new(false), &|a| {
            *said.lock().unwrap() = a.clone()
        });
        let a = said.into_inner().unwrap();
        assert_eq!(a.facts[0], ("Size", "9 B".to_string()));
        assert_eq!(a.text, ["one", "    two"]);
        std::fs::write(&f, b"\x7fELF\0\xff").unwrap();
        assert!(beginning(&f).is_empty());
        std::fs::remove_file(&f).unwrap();
    }
}
