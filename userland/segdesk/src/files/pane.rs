//! One folder as it is shown: its files in their order, which of them are
//! chosen, where it was before, and what a search in it finds.

use super::ops;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// A search ends when it has found so many.
const MOST: usize = 5000;

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub dir: bool,
    pub link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Entry {
    pub fn new(path: PathBuf) -> Entry {
        let own = path.symlink_metadata().ok();
        let link = own.as_ref().is_some_and(|m| m.is_symlink());
        // (A link that leads nowhere is told of itself.)
        let meta = fs::metadata(&path).ok().or(own);
        Entry {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            link,
            dir: meta.as_ref().is_some_and(|m| m.is_dir()),
            size: meta.as_ref().map_or(0, |m| m.len()),
            modified: meta.and_then(|m| m.modified().ok()),
            path,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sort {
    Name,
    Size,
    Date,
}

/// How folders are shown: the same for all.
#[derive(Clone, PartialEq, Debug)]
pub struct View {
    pub sort: Sort,
    pub reverse: bool,
    pub hidden: bool,
    pub grid: bool,
    pub preview: bool,
}

struct Search {
    text: String,
    found: Arc<Mutex<Vec<Entry>>>,
    stop: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

#[derive(Default)]
pub struct Pane {
    pub at: PathBuf,
    pub back: Vec<PathBuf>,
    pub forward: Vec<PathBuf>,
    pub entries: Vec<Entry>,
    pub problem: Option<String>,
    stamp: Option<SystemTime>,
    pub chosen: HashSet<PathBuf>,
    /// The entry the arrow keys move from, and the one Shift chooses from.
    pub cursor: usize,
    pub anchor: usize,
    /// The cursor moved: scroll to it.
    pub follow: bool,
    pub off: i32,
    search: Option<Search>,
    /// As last drawn: how many are beside each other, and on a page.
    pub cols: usize,
    pub page: usize,
}

/// `a2` before `a10`, and `B` beside `b`.
pub fn compare(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let number = |i: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(d) = i.next_if(char::is_ascii_digit) {
                        s.push(d);
                    }
                    let short = s.trim_start_matches('0');
                    (short.len(), short.to_string())
                };
                match number(&mut x).cmp(&number(&mut y)) {
                    Ordering::Equal => {}
                    o => return o,
                }
            }
            (Some(p), Some(q)) => {
                match p.to_lowercase().cmp(q.to_lowercase()) {
                    Ordering::Equal => {}
                    o => return o,
                }
                x.next();
                y.next();
            }
            // The same but for capital letters or noughts: a fixed order.
            (None, None) => return a.cmp(b),
            (p, q) => return p.is_some().cmp(&q.is_some()),
        }
    }
}

impl Pane {
    pub fn new(at: PathBuf, v: &View) -> Pane {
        let mut p = Pane::default();
        p.go(at, false, v);
        p
    }

    pub fn go(&mut self, to: PathBuf, remember: bool, v: &View) {
        let from = std::mem::replace(&mut self.at, to);
        self.search = None;
        (self.off, self.cursor, self.anchor) = (0, 0, 0);
        self.chosen.clear();
        self.read(v);
        if remember && from != self.at {
            // From a folder up, the one that it came from is chosen.
            if from.parent() == Some(&*self.at) {
                self.choose(std::slice::from_ref(&from));
            }
            self.back.push(from);
            self.forward.clear();
        }
    }

    /// Goes back (-1) or forward (1) in what was shown before.
    pub fn step(&mut self, by: i32, v: &View) {
        let list = if by < 0 {
            &mut self.back
        } else {
            &mut self.forward
        };
        let Some(to) = list.pop() else { return };
        let from = self.at.clone();
        let list = if by < 0 {
            &mut self.forward
        } else {
            &mut self.back
        };
        list.push(from.clone());
        self.go(to, false, v);
        self.choose(&[from]);
    }

    fn time(&self) -> Option<SystemTime> {
        fs::metadata(&self.at).ok()?.modified().ok()
    }

    /// Whether the folder has changed since it was read.
    pub fn changed(&self) -> bool {
        self.time() != self.stamp
    }

    pub fn read(&mut self, v: &View) {
        self.stamp = self.time();
        self.problem = None;
        if self.search.is_none() {
            self.entries.clear();
            match fs::read_dir(&self.at) {
                Err(e) => self.problem = Some(e.to_string()),
                Ok(list) => {
                    let all = list.flatten().map(|e| e.path());
                    let shown = all.map(Entry::new);
                    let own = |e: &Entry| v.hidden || !e.name.starts_with('.');
                    self.entries.extend(shown.filter(own));
                }
            }
        } else {
            self.entries.retain(|e| ops::exists(&e.path));
        }
        self.order(v);
        if !self.chosen.is_empty() {
            let here: HashSet<&PathBuf> = self.entries.iter().map(|e| &e.path).collect();
            self.chosen.retain(|s| here.contains(s));
        }
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
        self.anchor = self.anchor.min(self.cursor);
    }

    pub fn order(&mut self, v: &View) {
        self.entries.sort_by(|a, b| {
            let by_name = || compare(&a.name, &b.name).then_with(|| a.path.cmp(&b.path));
            let o = match v.sort {
                Sort::Name => by_name(),
                Sort::Size => a.size.cmp(&b.size).then_with(by_name),
                Sort::Date => a.modified.cmp(&b.modified).then_with(by_name),
            };
            let o = if v.reverse { o.reverse() } else { o };
            b.dir.cmp(&a.dir).then(o)
        });
    }

    /// Chooses these, if they are here, and shows the first.
    pub fn choose(&mut self, list: &[PathBuf]) {
        let here = |e: &Entry| list.contains(&e.path);
        let Some(i) = self.entries.iter().position(here) else {
            return;
        };
        self.chosen = self
            .entries
            .iter()
            .filter(|e| here(e))
            .map(|e| e.path.clone())
            .collect();
        (self.cursor, self.anchor, self.follow) = (i, i, true);
    }

    /// A click, or a key, came to entry `i`: alone, with Control (it is added,
    /// or taken away), or with Shift (all from the last one to it).
    pub fn pick(&mut self, i: usize, control: bool, shift: bool) {
        let Some(e) = self.entries.get(i) else { return };
        if shift {
            let (a, b) = (self.anchor.min(i), self.anchor.max(i));
            if !control {
                self.chosen.clear();
            }
            let all = self.entries.iter().take(b + 1).skip(a);
            self.chosen.extend(all.map(|e| e.path.clone()));
        } else {
            if !control {
                self.chosen.clear();
            }
            if !(control && self.chosen.remove(&e.path)) {
                self.chosen.insert(e.path.clone());
            }
            self.anchor = i;
        }
        self.cursor = i;
    }

    /// The chosen ones as they stand in the list.
    pub fn list(&self) -> Vec<PathBuf> {
        let all = self.entries.iter().map(|e| &e.path);
        all.filter(|p| self.chosen.contains(*p)).cloned().collect()
    }

    /// The search's text, if there is one.
    pub fn searched(&self) -> Option<&str> {
        self.search.as_ref().map(|s| &*s.text)
    }

    pub fn searching(&self) -> bool {
        self.search.as_ref().is_some_and(|s| !s.over.load(Relaxed))
    }

    /// Looks for files with `text` in their names in this folder and all in
    /// it; an empty one ends that.
    pub fn find(&mut self, text: &str, v: &View) {
        self.search = None;
        self.off = 0;
        self.chosen.clear();
        if text.is_empty() {
            return self.read(v);
        }
        self.entries.clear();
        self.problem = None;
        let s = Search {
            text: text.into(),
            found: Arc::default(),
            stop: Arc::default(),
            over: Arc::default(),
        };
        let (found, stop, over) = (s.found.clone(), s.stop.clone(), s.over.clone());
        let (at, text, hidden) = (self.at.clone(), text.to_lowercase(), v.hidden);
        std::thread::spawn(move || {
            walk(&at, &text, hidden, &found, &stop);
            over.store(true, Relaxed);
        });
        self.search = Some(s);
    }

    /// Takes what the search has found since; whether it was anything.
    pub fn take(&mut self, v: &View) -> bool {
        let Some(s) = &self.search else { return false };
        let new = std::mem::take(&mut *s.found.lock().unwrap());
        if new.is_empty() {
            return false;
        }
        self.entries.extend(new);
        self.order(v);
        true
    }
}

/// The nearest folders first.
fn walk(at: &Path, text: &str, hidden: bool, found: &Mutex<Vec<Entry>>, stop: &AtomicBool) {
    let mut todo = std::collections::VecDeque::from([at.to_path_buf()]);
    let mut n = 0;
    while let Some(d) = todo.pop_front() {
        // (The kernel's own are no files, and have no end.)
        if ["/proc", "/sys", "/dev"].iter().any(|k| d == Path::new(k)) && d != at {
            continue;
        }
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            if stop.load(Relaxed) || n >= MOST {
                return;
            }
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with('.') && !hidden {
                continue;
            }
            if name.contains(text) {
                let one = Entry::new(e.path());
                found.lock().unwrap().push(one);
                n += 1;
            }
            // (Not through links, which can lead back.)
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push_back(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: View = View {
        sort: Sort::Name,
        reverse: false,
        hidden: false,
        grid: false,
        preview: false,
    };

    fn names(p: &Pane) -> Vec<&str> {
        p.entries.iter().map(|e| &*e.name).collect()
    }

    #[test]
    fn a_folder() {
        let d = std::env::temp_dir().join(format!("segfiles-pane-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("sub/deep")).unwrap();
        for f in ["a10", "a2", "B", ".h", "sub/deep/A2b"] {
            fs::write(d.join(f), f).unwrap();
        }
        let mut p = Pane::new(d.clone(), &VIEW);
        assert_eq!(names(&p), ["sub", "a2", "a10", "B"]);
        p.pick(1, false, false);
        p.pick(3, false, true);
        assert_eq!(p.list().len(), 3);
        p.pick(2, true, false);
        assert_eq!(p.list(), [d.join("a2"), d.join("B")]);

        p.go(d.join("sub"), true, &VIEW);
        p.step(-1, &VIEW);
        assert_eq!((&p.at, p.list()), (&d, vec![d.join("sub")]));
        p.step(1, &VIEW);
        assert_eq!(p.at, d.join("sub"));
        p.go(d.clone(), true, &VIEW);

        p.find("A2", &VIEW);
        while p.searching() {
            std::thread::yield_now();
        }
        p.take(&VIEW);
        assert_eq!(names(&p), ["a2", "A2b"]);
        p.find("", &VIEW);
        assert_eq!(p.entries.len(), 4);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn numbers_in_names() {
        let mut l = ["x10", "x9", "X1", "x", "x 1", "x09"];
        l.sort_by(|a, b| compare(a, b));
        assert_eq!(l, ["x", "x 1", "X1", "x09", "x9", "x10"]);
    }
}
