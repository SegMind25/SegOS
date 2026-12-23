//! segfiles: the file manager. A folder's files in a list, places beside
//! it; copying, moving, renaming, new folders, and a trash
//! (`~/.local/share/Trash`, as on other desktops).
//!
//!     segfiles [FOLDER]

use crate::gfx::Rect;
use crate::icons::Icon;
use crate::ui::{self, App, Field, Look, Ui, code, size_text};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const SIDE: i32 = 170;
const BAR: i32 = 46;
const FOOT: i32 = 28;
const ROW: i32 = 30;

struct Entry {
    name: String,
    dir: bool,
    link: bool,
    size: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Size,
    Date,
}

enum Dialog {
    Rename(String, Field),
    NewFolder(Field),
    /// Remove these for good.
    Erase(Vec<PathBuf>),
    EmptyTrash,
    Say(String, String),
}

/// Work done on a thread of its own: what it is, and how it ended.
type Job = Arc<Mutex<Option<Result<(), String>>>>;

struct Files {
    at: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    entries: Vec<Entry>,
    problem: Option<String>,
    stamp: Option<SystemTime>,
    selected: Vec<String>,
    /// The entry the arrow keys move from.
    cursor: usize,
    /// The cursor moved: scroll to it.
    follow: bool,
    off: i32,
    sort: Sort,
    reverse: bool,
    hidden: bool,
    path: Field,
    /// Files to paste, and whether they are moved.
    held: (Vec<PathBuf>, bool),
    dialog: Option<Dialog>,
    job: Option<(String, Job)>,
}

pub fn main(args: &[String]) {
    let start = args
        .get(1)
        .filter(|a| !a.starts_with("--"))
        .map_or_else(ui::home, PathBuf::from);
    for d in ["Documents", "Downloads", "Music", "Pictures"] {
        let _ = fs::create_dir(ui::home().join(d));
    }
    let mut f = Files {
        at: PathBuf::new(),
        back: Vec::new(),
        forward: Vec::new(),
        entries: Vec::new(),
        problem: None,
        stamp: None,
        selected: Vec::new(),
        cursor: 0,
        follow: false,
        off: 0,
        sort: Sort::Name,
        reverse: false,
        hidden: false,
        path: Field::default(),
        held: (Vec::new(), false),
        dialog: None,
        job: None,
    };
    f.go(start.canonicalize().unwrap_or(start), false);
    ui::run("segfiles", args, 820, 520, &mut f);
}

pub(crate) fn trash() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map_or_else(|| ui::home().join(".local/share"), PathBuf::from)
        .join("Trash")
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
        _ => Icon::File,
    }
}

/// `name`, or `name (2)` and so on if `dir` has one.
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    let mut p = dir.join(name);
    let mut n = 2;
    while p.symlink_metadata().is_ok() {
        p = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    p
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = from.symlink_metadata()?;
    if meta.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)
    } else if meta.is_dir() {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        fs::set_permissions(to, meta.permissions())
    } else if meta.is_file() {
        fs::copy(from, to).map(|_| ())
    } else {
        Err(io::Error::other("neither a file nor a folder"))
    }
}

fn erase(p: &Path) -> io::Result<()> {
    if p.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

fn move_tree(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        // Another file system.
        Err(e) if e.raw_os_error() == Some(18) => {
            copy_tree(from, to)?;
            erase(from)
        }
        r => r,
    }
}

/// Copies or moves `list` into `dir`.
fn put(list: &[PathBuf], dir: &Path, moved: bool) -> Result<(), String> {
    for from in list {
        let name = from.file_name().unwrap_or(OsStr::new("file"));
        let say = |e: io::Error| format!("{}: {e}", from.display());
        if dir.starts_with(from) {
            return Err(format!("{} cannot go into itself", name.to_string_lossy()));
        }
        if moved && from.parent() == Some(dir) {
            continue;
        }
        let to = free_name(dir, &name.to_string_lossy());
        let r = if moved {
            move_tree(from, &to)
        } else {
            copy_tree(from, &to)
        };
        r.map_err(say)?;
    }
    Ok(())
}

/// Moves `p` to the trash, with a note of where it was.
fn discard(p: &Path) -> io::Result<()> {
    let (files, info) = (trash().join("files"), trash().join("info"));
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let name = p.file_name().unwrap_or(OsStr::new("file"));
    let to = free_name(&files, &name.to_string_lossy());
    let (y, m, d, h, min) = date(SystemTime::now());
    let note = format!(
        "[Trash Info]\nPath={}\nDeletionDate={y:04}-{m:02}-{d:02}T{h:02}:{min:02}:00\n",
        p.display()
    );
    let kept = to.file_name().unwrap_or(name).to_string_lossy();
    fs::write(info.join(format!("{kept}.trashinfo")), note)?;
    move_tree(p, &to)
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

/// Whether `p` looks like text.
fn is_text(p: &Path) -> bool {
    use std::io::Read;
    let mut b = [0u8; 4096];
    let n = fs::File::open(p)
        .and_then(|mut f| f.read(&mut b))
        .unwrap_or(0);
    // A character may be cut at the end.
    match std::str::from_utf8(&b[..n]) {
        Ok(s) => !s.contains('\0'),
        Err(e) => e.valid_up_to() + 4 > n && !b[..n].contains(&0),
    }
}

impl Files {
    fn go(&mut self, to: PathBuf, remember: bool) {
        if remember && to != self.at {
            self.back.push(std::mem::take(&mut self.at));
            self.forward.clear();
        }
        self.at = to;
        self.off = 0;
        self.cursor = 0;
        self.selected.clear();
        self.path = Field::new(&self.at.to_string_lossy());
        self.read();
    }

    fn stamp(&self) -> Option<SystemTime> {
        fs::metadata(&self.at).ok()?.modified().ok()
    }

    fn read(&mut self) {
        self.stamp = self.stamp();
        self.problem = None;
        self.entries.clear();
        match fs::read_dir(&self.at) {
            Err(e) => self.problem = Some(e.to_string()),
            Ok(list) => {
                for e in list.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') && !self.hidden {
                        continue;
                    }
                    let link = e.file_type().is_ok_and(|t| t.is_symlink());
                    let meta = fs::metadata(e.path()).or_else(|_| e.metadata()).ok();
                    self.entries.push(Entry {
                        name,
                        link,
                        dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                        size: meta.as_ref().map_or(0, |m| m.len()),
                        modified: meta.and_then(|m| m.modified().ok()),
                    });
                }
            }
        }
        self.order();
        let names: Vec<&String> = self.entries.iter().map(|e| &e.name).collect();
        self.selected.retain(|s| names.contains(&s));
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
    }

    fn order(&mut self) {
        let (sort, reverse) = (self.sort, self.reverse);
        self.entries.sort_by(|a, b| {
            let by_name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let o = match sort {
                Sort::Name => by_name,
                Sort::Size => a.size.cmp(&b.size).then(by_name),
                Sort::Date => a.modified.cmp(&b.modified).then(by_name),
            };
            b.dir
                .cmp(&a.dir)
                .then(if reverse { o.reverse() } else { o })
        });
    }

    fn say(&mut self, title: &str, text: impl ToString) {
        self.dialog = Some(Dialog::Say(title.into(), text.to_string()));
    }

    fn open(&mut self, i: usize) {
        let Some(e) = self.entries.get(i) else { return };
        let p = self.at.join(&e.name);
        if e.dir {
            return self.go(p, true);
        }
        // A program in one file, which is downloaded without the
        // permission to run it.
        if e.name.to_lowercase().ends_with(".appimage") {
            use std::os::unix::fs::PermissionsExt;
            let r = std::fs::metadata(&p).and_then(|m| {
                let mode = m.permissions().mode();
                if mode & 0o100 == 0 {
                    let more = std::fs::Permissions::from_mode(mode | 0o100);
                    std::fs::set_permissions(&p, more)?;
                }
                ui::start(&p, &[])
            });
            if let Err(err) = r {
                let name = e.name.clone();
                self.say("The program cannot be started", format!("{name}: {err}"));
            }
            return;
        }
        let program = match kind(&e.name) {
            Icon::Image => "segview",
            Icon::Globe => "firefox",
            Icon::Music if e.name.ends_with(".wav") => "aplay",
            _ if e.name.to_lowercase().ends_with(".exe") => "segwin",
            _ if is_text(&p) => "segedit",
            _ => return self.say("No program opens this file", e.name.clone()),
        };
        if let Err(e) = ui::start(program, &[p.as_os_str()]) {
            self.say("The file cannot be opened", format!("{program}: {e}"));
        }
    }

    fn chosen(&self) -> Vec<PathBuf> {
        self.selected.iter().map(|n| self.at.join(n)).collect()
    }

    fn in_trash(&self) -> bool {
        self.at.starts_with(trash())
    }

    fn work(&mut self, what: &str, f: impl FnOnce() -> Result<(), String> + Send + 'static) {
        if self.job.is_some() {
            return;
        }
        let job: Job = Arc::default();
        self.job = Some((what.into(), job.clone()));
        std::thread::spawn(move || {
            let r = f();
            *job.lock().unwrap() = Some(r);
        });
    }

    fn delete(&mut self) {
        let list = self.chosen();
        if list.is_empty() {
            return;
        }
        if self.in_trash() {
            self.dialog = Some(Dialog::Erase(list));
            return;
        }
        self.work("Moving to the trash", move || {
            list.iter()
                .try_for_each(|p| discard(p).map_err(|e| format!("{}: {e}", p.display())))
        });
    }

    fn hold(&mut self, moved: bool) {
        let list = self.chosen();
        if !list.is_empty() {
            self.held = (list, moved);
        }
    }

    fn paste(&mut self) {
        if self.held.0.is_empty() {
            return;
        }
        let (list, moved) = self.held.clone();
        if moved {
            self.held = (Vec::new(), false);
        }
        let dir = self.at.clone();
        let what = if moved { "Moving" } else { "Copying" };
        self.work(what, move || put(&list, &dir, moved));
    }

    fn rename(&mut self) {
        if let [name] = &self.selected[..] {
            let mut f = Field::new(name);
            f.all = true;
            self.dialog = Some(Dialog::Rename(name.clone(), f));
        }
    }

    fn pick(&mut self, i: usize, ui: &Ui, extend: bool) {
        let _ = ui;
        let Some(e) = self.entries.get(i) else { return };
        if extend {
            match self.selected.iter().position(|s| *s == e.name) {
                Some(k) => {
                    self.selected.remove(k);
                }
                None => self.selected.push(e.name.clone()),
            }
        } else {
            self.selected = vec![e.name.clone()];
        }
        self.cursor = i;
    }

    fn keys(&mut self, ui: &mut Ui) {
        if ui.focus != 0 {
            return;
        }
        let n = self.entries.len();
        let page = ((ui.h - BAR - FOOT - ROW) / ROW).max(1) as usize;
        let mut to = None;
        let c = self.cursor;
        let none = self.selected.is_empty();
        for (k, i) in [
            (code::DOWN, if none { 0 } else { c + 1 }),
            (code::UP, c.saturating_sub(1)),
            (code::PAGEDOWN, c + page),
            (code::PAGEUP, c.saturating_sub(page)),
            (code::HOME, 0),
            (code::END, n.saturating_sub(1)),
        ] {
            if ui.pressed(k) {
                to = Some(i);
            }
        }
        if let Some(i) = to
            && n > 0
        {
            self.pick(i.min(n - 1), ui, false);
            self.follow = true;
        }
        if ui.pressed(code::ENTER) && self.selected.len() == 1 {
            self.open(self.cursor);
        }
        let up = ui.key(|k| k.alt && k.code == code::UP).is_some();
        if (ui.pressed(code::BACKSPACE) || up)
            && let Some(p) = self.at.parent()
        {
            self.go(p.to_path_buf(), true);
        }
        if ui.pressed(code::DELETE) {
            self.delete();
        }
        if ui.pressed(code::F2) {
            self.rename();
        }
        if ui.pressed(code::F5) {
            self.read();
        }
        if ui.ctrl('h') {
            self.hidden = !self.hidden;
            self.read();
        }
        if ui.ctrl('a') {
            self.selected = self.entries.iter().map(|e| e.name.clone()).collect();
        }
        if ui.ctrl('c') {
            self.hold(false);
            let list: Vec<String> = self
                .chosen()
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            ui.copied = (!list.is_empty()).then(|| list.join("\n"));
        }
        if ui.ctrl('x') {
            self.hold(true);
        }
        if ui.ctrl('v') {
            self.paste();
        }
        if ui.ctrl('l') {
            ui.focus = 1;
            self.path.all = true;
        }
        // A letter goes to the next file that starts with it.
        if let Some(ch) = ui
            .key(|k| !k.ctrl && !k.alt && k.ch.is_some())
            .and_then(|k| k.ch)
        {
            let hit = (1..=n).map(|d| (c + d) % n.max(1)).find(|&i| {
                self.entries[i]
                    .name
                    .to_lowercase()
                    .starts_with(ch.to_ascii_lowercase())
            });
            if let Some(i) = hit {
                self.pick(i, ui, false);
                self.follow = true;
            }
        }
    }

    fn bar(&mut self, ui: &mut Ui) {
        let y = 8;
        let b = |x: i32| Rect::new(x, y, 30, 30);
        if ui.icon_button(b(10), Icon::Back, Look::Flat, !self.back.is_empty())
            && let Some(p) = self.back.pop()
        {
            self.forward.push(std::mem::take(&mut self.at));
            self.go(p, false);
        }
        if ui.icon_button(b(42), Icon::Forward, Look::Flat, !self.forward.is_empty())
            && let Some(p) = self.forward.pop()
        {
            self.back.push(std::mem::take(&mut self.at));
            self.go(p, false);
        }
        let up = self.at.parent().map(Path::to_path_buf);
        if ui.icon_button(b(74), Icon::Up, Look::Flat, up.is_some())
            && let Some(p) = up
        {
            self.go(p, true);
        }
        let some = !self.selected.is_empty();
        let right = ui.w - 10;
        let tools = [
            (Icon::Trash, some),
            (Icon::Paste, !self.held.0.is_empty()),
            (Icon::Copy, some),
            (Icon::Cut, some),
            (Icon::Plus, true),
        ];
        for (i, (icon, on)) in tools.into_iter().enumerate() {
            let r = b(right - 32 * (i as i32 + 1) + 2);
            if ui.icon_button(r, icon, Look::Flat, on) {
                match icon {
                    Icon::Trash => self.delete(),
                    Icon::Paste => self.paste(),
                    Icon::Copy => self.hold(false),
                    Icon::Cut => self.hold(true),
                    _ => {
                        self.dialog = Some(Dialog::NewFolder(Field {
                            all: true,
                            ..Field::new("New folder")
                        }))
                    }
                }
            }
        }
        let r = Rect::new(112, y, right - 32 * 5 - 120, 30);
        if ui.field(1, r, &mut self.path, "") {
            let p = match self.path.text.strip_prefix('~') {
                Some(rest) => ui::home().join(rest.trim_start_matches('/')),
                None => PathBuf::from(&self.path.text),
            };
            ui.focus = 0;
            if p.is_dir() {
                self.go(p, true);
            } else {
                let p = self.path.text.clone();
                self.say("There is no such folder", p);
            }
        }
        if ui.focus == 1 && ui.pressed(code::ESC) {
            ui.focus = 0;
            self.path = Field::new(&self.at.to_string_lossy());
        }
    }

    fn places(&mut self, ui: &mut Ui) {
        ui.fill(Rect::new(0, BAR, SIDE, ui.h - BAR), ui.side());
        let home = ui::home();
        let list = [
            (Icon::Home, "Home", home.clone()),
            (Icon::File, "Documents", home.join("Documents")),
            (Icon::Download, "Downloads", home.join("Downloads")),
            (Icon::Music, "Music", home.join("Music")),
            (Icon::Image, "Pictures", home.join("Pictures")),
            (Icon::Trash, "Trash", trash().join("files")),
            (Icon::Disk, "Computer", PathBuf::from("/")),
        ];
        for (i, (icon, name, p)) in list.into_iter().enumerate() {
            let r = Rect::new(8, BAR + 8 + 34 * i as i32, SIDE - 16, 30);
            if ui.nav(r, icon, name, self.at == p) {
                if name == "Trash" {
                    let _ = fs::create_dir_all(&p);
                }
                self.go(p, true);
            }
        }
        if self.in_trash() {
            let r = Rect::new(12, ui.h - 42, SIDE - 24, 30);
            if ui.button(r, "Empty the trash", Look::Plain) {
                self.dialog = Some(Dialog::EmptyTrash);
            }
        }
    }

    fn list(&mut self, ui: &mut Ui) {
        let area = Rect::new(SIDE, BAR, ui.w - SIDE, ui.h - BAR - FOOT);
        let t = ui.t;
        // The columns' names choose the order.
        let (dx, sx) = (ui.w - 150, ui.w - 240);
        let wide = area.w > 420;
        let mut heads = vec![(Sort::Name, "Name", Rect::new(SIDE + 46, BAR, 120, 28))];
        if wide {
            heads.push((Sort::Size, "Size", Rect::new(sx, BAR, 70, 28)));
            heads.push((Sort::Date, "Modified", Rect::new(dx, BAR, 130, 28)));
        }
        for (s, name, r) in heads {
            let on = self.sort == s;
            let col = if on || ui.over(r) { t.text } else { t.dim };
            let shown = match (on, self.reverse) {
                (true, false) => format!("{name} v"),
                (true, true) => format!("{name} ^"),
                _ => name.into(),
            };
            ui.label(r, 11, &shown, col);
            if ui.clicked(r) {
                self.reverse = on && !self.reverse;
                self.sort = s;
                self.order();
            }
        }
        let r = Rect::new(area.x, area.y + 28, area.w, area.h - 28);
        if let Some(p) = &self.problem {
            ui.label_centre(r, 13, p, t.dim);
            return;
        }
        if self.entries.is_empty() {
            let s = if self.in_trash() {
                "The trash is empty"
            } else {
                "This folder is empty"
            };
            ui.label_centre(r, 13, s, t.dim);
        }
        let len = ROW * self.entries.len() as i32 + 8;
        if std::mem::take(&mut self.follow) {
            let y = ROW * self.cursor as i32;
            self.off = self.off.clamp((y + ROW + 8 - r.h).max(0), y.max(0));
        }
        ui.clip = r;
        let bar = Rect::new(r.x + r.w - 12, r.y, 12, r.h);
        let mut hit = None;
        let first = (self.off / ROW).max(0) as usize;
        for i in first..self.entries.len() {
            let y = r.y + ROW * i as i32 - self.off;
            if y > r.y + r.h {
                break;
            }
            let e = &self.entries[i];
            let line = Rect::new(r.x + 8, y, r.w - 22, ROW - 2);
            let sel = self.selected.contains(&e.name);
            if ui.row(line, sel) && !ui.over(bar) {
                hit = Some(i);
            }
            let icon = if e.dir { Icon::Folder } else { kind(&e.name) };
            let col = if e.dir { t.accent } else { t.dim };
            let col = if sel { t.text } else { col };
            ui.icon(icon, line.x + 18, y + ROW / 2 - 1, 18, col);
            let end = if wide { sx } else { line.x + line.w };
            let name = Rect::new(line.x + 38, y, end - line.x - 46, ROW - 2);
            let shown = if e.link {
                format!("{} (link)", e.name)
            } else {
                e.name.clone()
            };
            ui.label(name, 13, &shown, t.text);
            if wide {
                if !e.dir {
                    ui.label(Rect::new(sx, y, 84, ROW - 2), 12, &size_text(e.size), t.dim);
                }
                if let Some(m) = e.modified {
                    let (yy, mm, dd, h, min) = date(m);
                    let s = format!("{yy}-{mm:02}-{dd:02} {h:02}:{min:02}");
                    ui.label(Rect::new(dx, y, 134, ROW - 2), 12, &s, t.dim);
                }
            }
        }
        if let Some(i) = hit {
            ui.focus = 0;
            if ui.click == 2 {
                self.open(i);
            } else {
                self.pick(i, ui, false);
            }
        } else if ui.clicked(r) && !ui.over(bar) {
            ui.focus = 0;
            self.selected.clear();
        }
        // The right button adds to, or takes from, what is chosen.
        if ui.rclick && ui.over(r) {
            let i = ((ui.my - r.y + self.off) / ROW).max(0) as usize;
            self.pick(i, ui, true);
        }
        ui.scroll(100, r, len, &mut self.off);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
    }

    fn foot(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let r = Rect::new(SIDE, ui.h - FOOT, ui.w - SIDE, FOOT);
        ui.fill(r, ui.side());
        let text = match (&self.job, self.selected.len()) {
            (Some((what, _)), _) => format!("{what}..."),
            (_, 0) => format!("{} items", self.entries.len()),
            (_, n) => {
                let size: u64 = self
                    .entries
                    .iter()
                    .filter(|e| !e.dir && self.selected.contains(&e.name))
                    .map(|e| e.size)
                    .sum();
                format!("{n} selected, {}", size_text(size))
            }
        };
        ui.label(Rect::new(r.x + 12, r.y, r.w - 180, r.h), 12, &text, t.dim);
        if let Some((_, free)) = crate::monitor::disk_space(&self.at) {
            let s = format!("{} free", size_text(free));
            ui.label_right(Rect::new(r.x, r.y, r.w - 12, r.h), 12, &s, t.dim);
        }
    }

    fn dialogs(&mut self, ui: &mut Ui) {
        let Some(mut d) = self.dialog.take() else {
            return;
        };
        let cancel = ("Cancel", Look::Plain);
        let answer = match &mut d {
            Dialog::Rename(_, f) | Dialog::NewFolder(f) => {
                let title = "Name";
                ui.focus = 2;
                // Room for the field under the title.
                let w = 420.min(ui.w - 20);
                let h = 124;
                let r = Rect::new((ui.w - w) / 2 + 20, (ui.h - h) / 2 + 44, w - 40, 30);
                let (mut entered, mut esc) = (false, false);
                let keys = std::mem::take(&mut ui.keys);
                let a = ui.ask(title, " ", &[cancel, ("OK", Look::Main)]);
                ui.keys = keys;
                entered |= ui.field(2, r, f, "");
                esc |= ui.pressed(code::ESC);
                if esc {
                    Some(0)
                } else if entered {
                    Some(1)
                } else {
                    a
                }
            }
            Dialog::Erase(list) => {
                let n = list.len();
                let text = format!("{n} items will be gone for good.");
                ui.ask("Delete?", &text, &[cancel, ("Delete", Look::Danger)])
            }
            Dialog::EmptyTrash => ui.ask(
                "Empty the trash?",
                "All that is in it will be gone for good.",
                &[cancel, ("Empty", Look::Danger)],
            ),
            Dialog::Say(title, text) => ui.ask(title, text, &[("OK", Look::Main)]),
        };
        let Some(a) = answer else {
            self.dialog = Some(d);
            return;
        };
        ui.focus = 0;
        if a == 0 {
            return;
        }
        let bad = |n: &str| n.is_empty() || n.contains('/') || n == "." || n == "..";
        match d {
            Dialog::Rename(_, f) | Dialog::NewFolder(f) if bad(&f.text) => {
                self.say("That is not a name", "It must not be empty or hold a /.");
            }
            Dialog::Rename(old, f) => {
                let to = self.at.join(&f.text);
                let r = if old != f.text && to.symlink_metadata().is_ok() {
                    Err(io::Error::other("there is one of that name"))
                } else {
                    fs::rename(self.at.join(&old), to)
                };
                match r {
                    Ok(()) => self.selected = vec![f.text],
                    Err(e) => self.say("It cannot be renamed", e),
                }
                self.read();
            }
            Dialog::NewFolder(f) => {
                match fs::create_dir(self.at.join(&f.text)) {
                    Ok(()) => self.selected = vec![f.text],
                    Err(e) => self.say("The folder cannot be made", e),
                }
                self.read();
            }
            Dialog::Erase(list) => self.work("Deleting", move || {
                list.iter().try_for_each(|p| {
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    let _ = fs::remove_file(trash().join(format!("info/{name}.trashinfo")));
                    erase(p).map_err(|e| format!("{}: {e}", p.display()))
                })
            }),
            Dialog::EmptyTrash => self.work("Emptying the trash", || {
                for d in ["files", "info"] {
                    let d = trash().join(d);
                    for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                        erase(&e.path()).map_err(|x| format!("{}: {x}", e.path().display()))?;
                    }
                }
                Ok(())
            }),
            Dialog::Say(..) => {}
        }
    }
}

impl App for Files {
    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(if self.job.is_some() {
            150
        } else {
            1000
        }))
    }

    fn frame(&mut self, ui: &mut Ui) {
        ui.title = match self.at.file_name() {
            _ if self.at == trash().join("files") => "Trash".into(),
            Some(n) => n.to_string_lossy().into_owned(),
            None => "Computer".into(),
        };
        let done = self.job.as_ref().and_then(|(_, j)| j.lock().ok()?.take());
        if let Some(r) = done {
            self.job = None;
            self.read();
            if let Err(e) = r {
                self.say("That did not work", e);
            }
        } else if self.stamp() != self.stamp {
            self.read();
        }
        let masked = self.dialog.is_some().then(|| ui.mask());
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        ui.fill(Rect::new(0, 0, ui.w, BAR), ui.side());
        self.bar(ui);
        self.places(ui);
        self.list(ui);
        self.foot(ui);
        if masked.is_none() {
            self.keys(ui);
        }
        if let Some(m) = masked {
            ui.unmask(m);
            self.dialogs(ui);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_moves_and_names() {
        let d = std::env::temp_dir().join(format!("segfiles-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/sub")).unwrap();
        fs::write(d.join("a/sub/x.txt"), "hello").unwrap();
        std::os::unix::fs::symlink("x.txt", d.join("a/sub/l")).unwrap();
        put(&[d.join("a")], &d, false).unwrap();
        assert_eq!(fs::read(d.join("a (2)/sub/x.txt")).unwrap(), b"hello");
        assert_eq!(
            fs::read_link(d.join("a (2)/sub/l")).unwrap(),
            Path::new("x.txt")
        );
        put(&[d.join("a (2)/sub/x.txt")], &d, true).unwrap();
        assert!(!d.join("a (2)/sub/x.txt").exists());
        assert_eq!(free_name(&d, "x.txt"), d.join("x (2).txt"));
        assert!(put(&[d.join("a")], &d.join("a/sub"), false).is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn dates() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        assert_eq!(date(t), (2026, 12, 31, 23, 59));
    }
}
