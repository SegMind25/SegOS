//! segfiles: SegOS's file manager. Tabs, each with one folder or two beside
//! each other; places and disks at the left, what is chosen at the right;
//! lists and pictures, a search, a trash (`~/.local/share/Trash`, as on other
//! desktops), and Control+Z.
//!
//!     segfiles [FOLDER | --select FILE...]

mod draw;
mod drives;
mod glance;
mod menu;
mod ops;
mod pane;

use crate::icons::Icon;
use crate::pictures::Pictures;
use crate::ui::{self, App, Field, Ui, code};
use drives::Drive;
use glance::{Asked, Thumbs};
use menu::{Act, Menu};
pub(crate) use ops::trash;
use ops::{Undo, Work};
use pane::{Pane, Sort, View};
use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// So many things can be taken back.
const BACK: usize = 50;

enum Dialog {
    Rename(PathBuf, Field),
    /// A new folder, or an empty file.
    New(bool, Field),
    /// Remove these for good.
    Erase(Vec<PathBuf>),
    EmptyTrash,
    /// The window is to be closed while something is being done.
    Leave,
    Say(String, String),
}

/// How something ended, and how to take it back.
type End = (Result<(), String>, Option<Undo>);
type Doing = Box<dyn FnOnce(&Work) -> End + Send>;

/// Something that is done on a thread of its own.
struct Job {
    what: String,
    work: Arc<Work>,
    end: Arc<Mutex<Option<End>>>,
}

struct Tab {
    /// One, or two.
    panes: Vec<Pane>,
    /// Which of them the keys are for.
    on: usize,
}

/// The mouse went down on a file, and may carry it.
struct Drag {
    from: (i32, i32),
    moving: bool,
    /// Let go without moving, only this one is chosen.
    single: Option<usize>,
}

struct Files {
    tabs: Vec<Tab>,
    tab: usize,
    view: View,
    /// Folders that the user put at the side.
    pins: Vec<PathBuf>,
    drives: Vec<Drive>,
    looked: Instant,
    /// The path is typed, or what to look for.
    typing: Option<Field>,
    finding: Option<Field>,
    dialog: Option<Dialog>,
    menu: Option<Menu>,
    job: Option<Job>,
    waiting: VecDeque<(String, Doing)>,
    /// The disk that is shown as soon as it is mounted.
    enter: Option<String>,
    leaving: bool,
    back: Vec<Undo>,
    drag: Option<Drag>,
    /// Files are chosen with a box from here, in what the pane shows.
    band: Option<(usize, i32, i32)>,
    /// Where what is carried would go now.
    target: Option<PathBuf>,
    /// These were cut, and are shown pale.
    cut: HashSet<PathBuf>,
    /// The first letters of a name, as typed.
    typed: (String, Instant),
    side: i32,
    /// Something to draw came from another thread.
    news: Arc<AtomicBool>,
    thumbs: Thumbs,
    /// The icon theme's pictures, beside KDE's programs.
    pictures: Option<Pictures>,
    asked: Asked,
}

pub fn main(args: &[String]) {
    let mut start = Vec::new();
    let mut select = false;
    let mut rest = args.iter().skip(1);
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--select" => select = true,
            "--snapshot" => _ = rest.next(),
            a if a.starts_with("--") => {}
            a if a.starts_with("file://") => start.extend(ops::from_list(a)),
            a => start.push(PathBuf::from(a)),
        }
    }
    for d in ["Documents", "Downloads", "Music", "Pictures"] {
        let _ = fs::create_dir(ui::home().join(d));
    }
    let (view, pins) = settings(&fs::read_to_string(settings_file()).unwrap_or_default());
    let first = start.first().cloned().unwrap_or_else(ui::home);
    let first = std::path::absolute(&first).unwrap_or(first);
    // (Of a file, its folder is shown.)
    let at = match first.parent() {
        Some(p) if select || first.is_file() => p.to_path_buf(),
        _ => first.canonicalize().unwrap_or(first.clone()),
    };
    let mut pane = Pane::new(at, &view);
    pane.choose(&start);
    let news: Arc<AtomicBool> = Arc::default();
    let wake = news.clone();
    let mut f = Files {
        tabs: vec![Tab {
            panes: vec![pane],
            on: 0,
        }],
        tab: 0,
        view,
        pins,
        drives: drives::all(),
        looked: Instant::now(),
        typing: None,
        finding: None,
        dialog: None,
        menu: None,
        job: None,
        waiting: VecDeque::new(),
        enter: None,
        leaving: false,
        back: Vec::new(),
        drag: None,
        band: None,
        target: None,
        cut: HashSet::new(),
        typed: (String::new(), Instant::now()),
        side: 0,
        thumbs: Thumbs::new(news.clone()),
        news,
        pictures: crate::theme::beside_kde()
            .then(|| Pictures::from(56, move || wake.store(true, Relaxed))),
        asked: Asked::default(),
    };
    ui::run("segfiles", args, 1000, 620, &mut f);
}

fn settings_file() -> PathBuf {
    ui::home().join(".config/segdesk/files")
}

/// How folders are shown, and the user's own places, from the settings' file.
fn settings(text: &str) -> (View, Vec<PathBuf>) {
    let has = |l: &str| text.lines().any(|x| x == l);
    let view = View {
        sort: match () {
            _ if has("sort size") => Sort::Size,
            _ if has("sort date") => Sort::Date,
            _ => Sort::Name,
        },
        reverse: has("reverse"),
        hidden: has("hidden"),
        grid: has("pictures"),
        preview: !has("no preview"),
    };
    let pins = text.lines().filter_map(|l| l.strip_prefix("place "));
    (view, pins.map(ops::decoded).collect())
}

fn settings_text(v: &View, pins: &[PathBuf]) -> String {
    let lines = [
        (v.sort == Sort::Size, "sort size"),
        (v.sort == Sort::Date, "sort date"),
        (v.reverse, "reverse"),
        (v.hidden, "hidden"),
        (v.grid, "pictures"),
        (!v.preview, "no preview"),
    ];
    let lines = lines.iter().filter(|l| l.0).map(|l| format!("{}\n", l.1));
    let pins = pins.iter().map(|p| format!("place {}\n", ops::coded(p)));
    lines.chain(pins).collect()
}

/// What opens a file, by its name.
pub(crate) fn kind(name: &str) -> Icon {
    let ext = name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "ppm" => Icon::Image,
        "htm" | "html" | "pdf" | "svg" | "gif" | "webp" => Icon::Globe,
        "wav" | "mp3" | "ogg" | "flac" => Icon::Music,
        _ if crate::archive::stem(name).is_some() => Icon::Archive,
        _ => Icon::File,
    }
}

/// Year, month, day, hour and minute of `t`, local time.
pub(crate) fn date(t: SystemTime) -> (i64, i64, i64, i64, i64) {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        + crate::theme::offset() * 60;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let day = doy - (153 * mp + 2) / 5 + 1;
    let s = secs.rem_euclid(86_400);
    (
        yoe + era * 400 + (m <= 2) as i64,
        m,
        day,
        s / 3600,
        s % 3600 / 60,
    )
}

fn date_text(t: SystemTime) -> String {
    let (y, m, d, h, min) = date(t);
    format!("{y}-{m:02}-{d:02} {h:02}:{min:02}")
}

impl Files {
    fn pane(&mut self) -> &mut Pane {
        let t = &mut self.tabs[self.tab];
        &mut t.panes[t.on]
    }

    fn here(&self) -> &Pane {
        let t = &self.tabs[self.tab];
        &t.panes[t.on]
    }

    fn go(&mut self, to: PathBuf) {
        (self.typing, self.finding) = (None, None);
        let v = self.view.clone();
        self.pane().go(to, true, &v);
    }

    fn step(&mut self, by: i32) {
        (self.typing, self.finding) = (None, None);
        let v = self.view.clone();
        self.pane().step(by, &v);
    }

    fn up(&mut self) {
        if let Some(p) = self.here().at.parent() {
            self.go(p.to_path_buf());
        }
    }

    fn new_tab(&mut self, at: PathBuf) {
        let pane = Pane::new(at, &self.view);
        let tab = Tab {
            panes: vec![pane],
            on: 0,
        };
        self.tabs.insert(self.tab + 1, tab);
        self.choose_tab(self.tab + 1);
    }

    fn choose_tab(&mut self, i: usize) {
        (self.typing, self.finding, self.band, self.drag) = (None, None, None, None);
        self.tab = i.min(self.tabs.len() - 1);
        self.read();
    }

    /// Closes a tab; with the last one the window.
    fn close_tab(&mut self, i: usize, ui: &mut Ui) {
        if self.tabs.len() == 1 {
            ui.quit |= self.closing();
            return;
        }
        self.tabs.remove(i);
        self.choose_tab(self.tab - (i < self.tab || self.tab == self.tabs.len()) as usize);
    }

    /// One folder more beside this one, or no longer.
    fn split(&mut self) {
        let at = self.here().at.clone();
        let t = &mut self.tabs[self.tab];
        if t.panes.len() == 2 {
            t.panes.remove(1 - t.on);
            t.on = 0;
        } else {
            t.panes.push(Pane::new(at, &self.view));
            t.on = 1;
        }
    }

    /// Reads the folders that are seen again.
    fn read(&mut self) {
        for p in &mut self.tabs[self.tab].panes {
            p.read(&self.view);
        }
    }

    /// The way of showing folders was changed: that stays.
    fn viewed(&mut self) {
        self.read();
        self.save();
    }

    fn save(&mut self) {
        let f = settings_file();
        let _ = fs::create_dir_all(f.parent().unwrap_or(Path::new("/")));
        if let Err(e) = fs::write(f, settings_text(&self.view, &self.pins)) {
            self.say("The settings cannot be kept", e);
        }
    }

    fn say(&mut self, title: &str, text: impl ToString) {
        self.dialog = Some(Dialog::Say(title.into(), text.to_string()));
    }

    fn open(&mut self, p: &Path) {
        if p.is_dir() {
            return self.go(p.to_path_buf());
        }
        if let Err(e) = crate::open::open(p, false) {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            self.say("This cannot be opened", format!("{name}: {e}"));
        }
    }

    fn open_chosen(&mut self) {
        let list = self.here().list();
        match &list[..] {
            [one] => self.open(&one.clone()),
            // (Many folders do not all fit into this one's place.)
            all => {
                for p in all {
                    if !p.is_dir() {
                        self.open(p);
                    }
                }
            }
        }
    }

    fn in_trash(&self) -> bool {
        self.here().at.starts_with(trash())
    }

    /// Does this, after what is being done now.
    fn work(&mut self, what: &str, f: impl FnOnce(&Work) -> End + Send + 'static) {
        self.waiting.push_back((what.into(), Box::new(f)));
        self.next();
    }

    fn next(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some((what, f)) = self.waiting.pop_front() else {
            return;
        };
        let j = Job {
            what,
            work: Arc::default(),
            end: Arc::default(),
        };
        let (work, end, news) = (j.work.clone(), j.end.clone(), self.news.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&work)));
            let r = r.unwrap_or((Err("A fault in this program".into()), None));
            *end.lock().unwrap() = Some(r);
            news.store(true, Relaxed);
        });
        self.job = Some(j);
    }

    /// Looks whether the work has ended.
    fn ended(&mut self, ui: &mut Ui) {
        let end = self.job.as_ref().and_then(|j| j.end.lock().ok()?.take());
        let Some((r, undo)) = end else { return };
        self.job = None;
        self.drives = drives::all();
        self.read();
        match undo {
            Some(Undo::Moved(l)) if !l.is_empty() => {
                let to: Vec<PathBuf> = l.iter().map(|l| l.1.clone()).collect();
                self.pane().choose(&to);
                self.back.push(Undo::Moved(l));
            }
            Some(Undo::Made(l)) if !l.is_empty() => {
                self.pane().choose(&l);
                self.back.push(Undo::Made(l));
            }
            Some(Undo::Trashed(l)) if !l.is_empty() => self.back.push(Undo::Trashed(l)),
            _ => {}
        }
        if self.back.len() > BACK {
            self.back.remove(0);
        }
        match r {
            Err(e) if !e.ends_with(ops::STOPPED) => {
                self.enter = None;
                self.say("That did not work", e);
            }
            _ => {}
        }
        // (Other work may have been before it.)
        if let Some(dev) = &self.enter
            && let Some(at) =
                (self.drives.iter().find(|d| &d.dev == dev)).and_then(|d| d.at.clone())
        {
            self.enter = None;
            self.go(at);
        }
        if self.leaving {
            ui.quit = true;
        }
        self.next();
    }

    /// Copies or moves files into `dir`.
    fn put(&mut self, list: Vec<PathBuf>, dir: PathBuf, moved: bool) {
        let what = if moved { "Moving" } else { "Copying" };
        self.work(what, move |w| {
            let (undo, r) = ops::put(&list, &dir, moved, w);
            (r, Some(undo))
        });
    }

    fn take_back(&mut self) {
        if let Some(u) = self.back.pop() {
            self.work("Taking it back", move |w| (ops::take_back(&u, w), None));
        }
    }

    fn delete(&mut self, for_good: bool) {
        let list = self.here().list();
        if list.is_empty() {
            return;
        }
        if for_good || self.in_trash() {
            self.dialog = Some(Dialog::Erase(list));
            return;
        }
        self.work("Moving to the trash", move |w| {
            let (undo, r) = ops::discard_all(&list, w);
            (r, Some(undo))
        });
    }

    /// Files on the clipboard, for this window and other programs.
    fn copy(&mut self, ui: &mut Ui, cut: bool) {
        let list = self.here().list();
        if list.is_empty() {
            return;
        }
        let text: Vec<String> = list.iter().map(|p| p.display().to_string()).collect();
        ui.copied_files = Some((text.join("\n"), ops::to_list(&list), cut));
        self.cut = match cut {
            true => list.into_iter().collect(),
            false => HashSet::new(),
        };
    }

    fn paste(&mut self, list: &str, cut: bool) {
        let mut list = ops::from_list(list);
        // (What was cut and pasted before is no longer there.)
        list.retain(|p| ops::exists(p));
        self.cut.clear();
        if !list.is_empty() && !self.in_trash() {
            let dir = self.here().at.clone();
            self.put(list, dir, cut);
        }
    }

    fn rename(&mut self) {
        if let [p] = &self.here().list()[..] {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            let mut f = Field::new(&name);
            f.all = true;
            // Its end stays, unless that is changed too.
            let end = name.rsplit_once('.').filter(|(s, _)| !s.is_empty());
            if let Some((stem, _)) = end.filter(|_| !p.is_dir()) {
                f.cursor = stem.chars().count();
                f.most = Some(f.cursor);
            }
            self.dialog = Some(Dialog::Rename(p.clone(), f));
        }
    }

    fn new_one(&mut self, dir: bool) {
        let name = if dir { "New folder" } else { "New file.txt" };
        let name = ops::free_name(&self.here().at, OsStr::new(name));
        let name = name
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut f = Field::new(&name);
        f.all = true;
        self.dialog = Some(Dialog::New(dir, f));
    }

    fn act(&mut self, a: Act, ui: &mut Ui) {
        let list = self.here().list();
        let at = self.here().at.clone();
        match a {
            Act::Open => self.open_chosen(),
            Act::OpenTab => list
                .into_iter()
                .filter(|p| p.is_dir())
                .for_each(|p| self.new_tab(p)),
            Act::Show => {
                if let Some(d) = list.first().and_then(|p| p.parent()) {
                    self.go(d.to_path_buf());
                    self.pane().choose(&list);
                }
            }
            Act::With(c) => {
                let args: Vec<&OsStr> = c[1..].iter().map(AsRef::as_ref).collect();
                if let Err(e) = ui::start(&c[0], &args) {
                    self.say("This cannot be started", format!("{}: {e}", c[0]));
                }
            }
            Act::Cut => self.copy(ui, true),
            Act::Copy => self.copy(ui, false),
            Act::Paste => ui.want_files = true,
            Act::CopyPath => {
                let list = if list.is_empty() { vec![at] } else { list };
                let all: Vec<String> = list.iter().map(|p| p.display().to_string()).collect();
                ui.copied = Some(all.join("\n"));
            }
            Act::Rename => self.rename(),
            Act::Delete => self.delete(false),
            Act::Erase => self.delete(true),
            Act::Restore => {
                self.work("Restoring", move |w| (ops::restore(&list, w), None));
            }
            Act::Pack => self.work("Packing", move |_| {
                match crate::archive::pack(&list, ".zip") {
                    Ok(p) => (Ok(()), Some(Undo::Made(vec![p]))),
                    Err(e) => (Err(e), None),
                }
            }),
            Act::Unpack => self.work("Unpacking", move |_| {
                let mut made = Vec::new();
                for p in &list {
                    match crate::archive::unpack(p) {
                        Ok(d) => made.push(d),
                        Err(e) => return (Err(e), Some(Undo::Made(made))),
                    }
                }
                (Ok(()), Some(Undo::Made(made)))
            }),
            Act::Terminal => {
                let mut c = std::process::Command::new(ui::terminal());
                match c.current_dir(&at).spawn() {
                    Ok(mut c) => _ = std::thread::spawn(move || c.wait()),
                    Err(e) => self.say("The terminal cannot be started", e),
                }
            }
            Act::NewFolder => self.new_one(true),
            Act::NewFile => self.new_one(false),
            Act::Pin => {
                let list = if list.is_empty() { vec![at] } else { list };
                for p in list {
                    if p.is_dir() && !self.pins.contains(&p) {
                        self.pins.push(p);
                    }
                }
                self.save();
            }
            Act::Unpin(p) => {
                self.pins.retain(|x| *x != p);
                self.save();
            }
            Act::Preview => {
                self.view.preview = !self.view.preview;
                self.save();
            }
            Act::Hidden => {
                self.view.hidden = !self.view.hidden;
                self.viewed();
            }
            Act::Undo => self.take_back(),
            Act::All => {
                let p = self.pane();
                p.chosen = p.entries.iter().map(|e| e.path.clone()).collect();
            }
            Act::Across(moved) => {
                let t = &self.tabs[self.tab];
                if let Some(other) = t.panes.get(1 - t.on) {
                    let dir = other.at.clone();
                    self.put(list, dir, moved);
                }
            }
            Act::EmptyTrash => self.dialog = Some(Dialog::EmptyTrash),
            Act::Mount(dev) => {
                self.enter = Some(dev.clone());
                self.work("Opening the disk", move |_| (drives::mount(&dev), None));
            }
            Act::Remove(d) => {
                // (A folder that is seen would keep it.)
                let on = |p: &Pane| d.at.as_ref().is_some_and(|a| p.at.starts_with(a));
                let v = self.view.clone();
                for t in &mut self.tabs {
                    for p in t.panes.iter_mut().filter(|p| on(p)) {
                        p.go(ui::home(), false, &v);
                    }
                }
                self.work("Making it safe to take away", move |_| {
                    (drives::remove(&d), None)
                });
            }
        }
    }

    fn keys(&mut self, ui: &mut Ui) {
        if ui.focus != 0 {
            return;
        }
        // Those with Control first: the others take what is left.
        if let Some(k) = ui.key(|k| k.ctrl && k.code == code::TAB) {
            let n = self.tabs.len();
            self.choose_tab((self.tab + if k.shift { n - 1 } else { 1 }) % n);
        }
        let list = [
            ('c', Act::Copy),
            ('x', Act::Cut),
            ('v', Act::Paste),
            ('z', Act::Undo),
            ('a', Act::All),
            ('h', Act::Hidden),
        ];
        for (c, a) in list {
            if ui.ctrl(c) {
                self.act(a, ui);
            }
        }
        if let Some(k) = ui.key(|k| k.ctrl && k.ch.is_some_and(|c| c.eq_ignore_ascii_case(&'n'))) {
            let at = self.here().at.clone();
            match k.shift {
                true => self.new_one(true),
                false => _ = ui::start("segfiles", &[at.as_os_str()]),
            }
        }
        if ui.ctrl('t') {
            self.new_tab(self.here().at.clone());
        }
        if ui.ctrl('w') {
            self.close_tab(self.tab, ui);
        }
        if ui.ctrl('l') {
            self.type_path(ui);
        }
        if ui.ctrl('f') {
            self.start_search(ui);
        }
        for (c, grid) in [('1', false), ('2', true)] {
            if ui.ctrl(c) {
                self.view.grid = grid;
                self.viewed();
            }
        }
        // (They hold Alt: before the arrows without it.)
        if ui.key(|k| k.alt && k.code == code::UP).is_some() || ui.pressed(code::BACKSPACE) {
            self.up();
        }
        if ui.key(|k| k.alt && k.code == code::LEFT).is_some() {
            self.step(-1);
        }
        if ui.key(|k| k.alt && k.code == code::RIGHT).is_some() {
            self.step(1);
        }
        self.arrows(ui);
        if ui.pressed(code::ENTER) || ui.pressed(code::KPENTER) {
            self.open_chosen();
        }
        if let Some(k) = ui.key(|k| k.code == code::DELETE && !k.ctrl && !k.alt) {
            self.delete(k.shift);
        }
        if ui.pressed(code::F2) {
            self.rename();
        }
        if ui.pressed(F3) {
            self.split();
        }
        if ui.pressed(code::F5) {
            self.drives = drives::all();
            self.read();
        }
        if ui.pressed(code::TAB) {
            let t = &mut self.tabs[self.tab];
            t.on = (t.on + 1) % t.panes.len();
        }
        if ui.pressed(code::ESC) {
            let v = self.view.clone();
            if self.here().searched().is_some() {
                self.finding = None;
                self.pane().find("", &v);
            }
            self.pane().chosen.clear();
        }
        self.letters(ui);
    }

    fn arrows(&mut self, ui: &mut Ui) {
        let p = self.pane();
        let (n, c, cols) = (p.entries.len(), p.cursor, p.cols.max(1));
        let page = p.page.max(1) * cols;
        let none = p.chosen.is_empty();
        let mut list = vec![
            (code::DOWN, if none { c } else { c + cols }),
            (code::UP, if c >= cols { c - cols } else { c }),
            (code::PAGEDOWN, c + page),
            (code::PAGEUP, c.saturating_sub(page)),
            (code::HOME, 0),
            (code::END, n.saturating_sub(1)),
        ];
        if cols > 1 {
            list.push((code::LEFT, c.saturating_sub(1)));
            list.push((code::RIGHT, if none { c } else { c + 1 }));
        }
        for (k, i) in list {
            if let Some(k) = ui.key(|x| x.code == k && !x.ctrl && !x.alt)
                && n > 0
            {
                p.pick(i.min(n - 1), false, k.shift);
                p.follow = true;
                return;
            }
        }
    }

    /// Letters go to the next file that starts with them; the space bar, if
    /// it is not one of them, shows and hides what is told of files.
    fn letters(&mut self, ui: &mut Ui) {
        let key = ui.key(|k| !k.ctrl && !k.alt && k.ch.is_some_and(|c| !c.is_control()));
        let Some(ch) = key.and_then(|k| k.ch) else {
            return;
        };
        if self.typed.1.elapsed() > Duration::from_millis(900) {
            self.typed.0.clear();
        }
        if ch == ' ' && self.typed.0.is_empty() {
            return self.act(Act::Preview, ui);
        }
        self.typed.0.extend(ch.to_lowercase());
        self.typed.1 = Instant::now();
        let text = self.typed.0.clone();
        // The same letter again: the next one with it.
        let one = text.chars().all(|c| text.starts_with(c));
        let (text, next) = match one {
            true => (ch.to_lowercase().to_string(), 1),
            false => (text, 0),
        };
        let p = self.pane();
        let n = p.entries.len();
        let next = if p.chosen.is_empty() { 0 } else { next };
        let hit = (0..n)
            .map(|d| (p.cursor + next + d) % n)
            .find(|&i| p.entries[i].name.to_lowercase().starts_with(&text));
        if let Some(i) = hit {
            p.pick(i, false, false);
            p.follow = true;
        }
    }

    /// What a question was answered with.
    fn answered(&mut self, d: Dialog, a: usize, ui: &mut Ui) {
        if a == 0 {
            return;
        }
        let bad = |n: &str| n.is_empty() || n.contains('/') || n == "." || n == "..";
        match d {
            Dialog::Rename(_, f) | Dialog::New(_, f) if bad(&f.text) => {
                self.say("That is not a name", "It must not be empty or hold a /.");
            }
            Dialog::Rename(old, f) => {
                let to = old.with_file_name(&f.text);
                if to == old {
                    return;
                }
                let r = if ops::exists(&to) {
                    Err(io::Error::other("there is one of that name"))
                } else {
                    fs::rename(&old, &to)
                };
                self.read();
                match r {
                    Ok(()) => {
                        // (Among what was found, it is not read again.)
                        if self.here().searched().is_some() {
                            self.pane().entries.push(pane::Entry::new(to.clone()));
                        }
                        self.pane().choose(std::slice::from_ref(&to));
                        self.back.push(Undo::Moved(vec![(old, to)]));
                    }
                    Err(e) => self.say("It cannot be renamed", e),
                }
            }
            Dialog::New(dir, f) => {
                let p = self.here().at.join(&f.text);
                let r = match dir {
                    true => fs::create_dir(&p),
                    false => fs::File::create_new(&p).map(|_| ()),
                };
                self.read();
                match r {
                    Ok(()) => {
                        self.pane().choose(std::slice::from_ref(&p));
                        self.back.push(Undo::Made(vec![p]));
                    }
                    Err(e) => self.say("It cannot be made", e),
                }
            }
            Dialog::Erase(list) => {
                self.work("Deleting", move |w| (ops::erase_all(&list, w), None));
            }
            Dialog::EmptyTrash => {
                self.work("Emptying the trash", |w| (ops::empty_trash(w), None));
            }
            Dialog::Leave => {
                self.waiting.clear();
                match &self.job {
                    Some(j) => j.work.stop.store(true, Relaxed),
                    None => ui.quit = true,
                }
                self.leaving = true;
            }
            Dialog::Say(..) => {}
        }
    }
}

const F3: u32 = 61;

impl App for Files {
    fn every(&self) -> Option<Duration> {
        let busy = self.job.is_some() || self.here().searching();
        Some(Duration::from_millis(if busy { 150 } else { 500 }))
    }

    fn stale(&mut self) -> bool {
        let mut new = self.news.swap(false, Relaxed) || self.job.is_some();
        for p in &mut self.tabs[self.tab].panes {
            new |= p.searching() || p.take(&self.view);
            if p.changed() && p.searched().is_none() {
                p.read(&self.view);
                new = true;
            }
        }
        if self.looked.elapsed() > Duration::from_secs(3) {
            self.looked = Instant::now();
            let now = drives::all();
            new |= now != self.drives;
            self.drives = now;
        }
        new
    }

    fn closing(&mut self) -> bool {
        if self.job.is_none() {
            return true;
        }
        self.dialog = Some(Dialog::Leave);
        false
    }

    fn frame(&mut self, ui: &mut Ui) {
        self.ended(ui);
        for p in &mut self.tabs[self.tab].panes {
            p.take(&self.view);
        }
        if let Some((list, cut)) = ui.pasted_files.take() {
            self.paste(&list, cut);
        }
        self.draw(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        assert_eq!(date(t), (2026, 12, 31, 23, 59));
    }

    #[test]
    fn settings_stay() {
        let (v, pins) = settings("");
        assert!(v.preview && !v.grid && pins.is_empty());
        let v = View {
            sort: Sort::Date,
            reverse: true,
            hidden: true,
            grid: true,
            preview: false,
        };
        let pins = vec![PathBuf::from("/a b/ü")];
        assert_eq!(settings(&settings_text(&v, &pins)), (v, pins));
    }
}
