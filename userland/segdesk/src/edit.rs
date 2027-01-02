//! segedit: the text editor. Lines are numbered, long ones scroll, and
//! every change can be undone.
//!
//!     segedit [FILE]

use crate::gfx::{Rect, rgba};
use crate::icons::Icon;
use crate::ui::{self, App, Field, Key, Look, Ui, code};
use std::path::PathBuf;

const BAR: i32 = 46;
const FOOT: i32 = 26;
const PX: u16 = 14;
const LINE: i32 = 20;
const TAB: usize = 4;

/// Line and column, in characters.
type Pos = (usize, usize);

/// A change: the text at `at` was `old` and is `new`.
struct Change {
    at: Pos,
    old: String,
    new: String,
    before: Pos,
    id: u64,
}

/// The text and the cursor in it, without a window.
pub struct Text {
    lines: Vec<String>,
    cur: Pos,
    /// The other end of what is selected.
    mark: Option<Pos>,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// The column up and down keep to.
    want: usize,
    /// Changes made so far; the next is not joined to the last one.
    made: u64,
    apart: bool,
}

fn byte(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map_or(s.len(), |(b, _)| b)
}
fn chars(s: &str) -> usize {
    s.chars().count()
}

impl Text {
    pub fn new(text: &str) -> Text {
        Text {
            lines: text.split('\n').map(String::from).collect(),
            cur: (0, 0),
            mark: None,
            undo: Vec::new(),
            redo: Vec::new(),
            want: 0,
            made: 0,
            apart: false,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// The selection, first end first.
    fn range(&self) -> Option<(Pos, Pos)> {
        let m = self.mark.filter(|m| *m != self.cur)?;
        Some((m.min(self.cur), m.max(self.cur)))
    }

    fn slice(&self, a: Pos, b: Pos) -> String {
        if a.0 == b.0 {
            let l = &self.lines[a.0];
            return l[byte(l, a.1)..byte(l, b.1)].into();
        }
        let first = &self.lines[a.0];
        let last = &self.lines[b.0];
        let mut s = first[byte(first, a.1)..].to_string();
        for l in &self.lines[a.0 + 1..b.0] {
            s.push('\n');
            s.push_str(l);
        }
        s.push('\n');
        s.push_str(&last[..byte(last, b.1)]);
        s
    }

    fn selected(&self) -> String {
        self.range()
            .map_or(String::new(), |(a, b)| self.slice(a, b))
    }

    /// Where `s` ends when it starts at `at`.
    fn end(at: Pos, s: &str) -> Pos {
        match s.rsplit_once('\n') {
            None => (at.0, at.1 + chars(s)),
            Some((head, last)) => (at.0 + 1 + head.matches('\n').count(), chars(last)),
        }
    }

    /// Puts `new` in place of `old` at `at`.
    fn swap(&mut self, at: Pos, old: &str, new: &str) {
        let end = Text::end(at, old);
        let (a, b) = (&self.lines[at.0], &self.lines[end.0]);
        let head = a[..byte(a, at.1)].to_string();
        let tail = b[byte(b, end.1)..].to_string();
        let whole = format!("{head}{new}{tail}");
        let lines: Vec<String> = whole.split('\n').map(String::from).collect();
        self.lines.splice(at.0..=end.0, lines);
        self.cur = Text::end(at, new);
        self.mark = None;
        self.want = self.cur.1;
    }

    /// Puts `new` in place of the text from `a` to `b`.
    fn replace(&mut self, a: Pos, b: Pos, new: &str) {
        let old = self.slice(a, b);
        if old.is_empty() && new.is_empty() {
            return;
        }
        let before = self.cur;
        self.swap(a, &old, new);
        self.redo.clear();
        // Letters typed one after another are one change, up to a space.
        if let Some(last) = self.undo.last_mut()
            && !std::mem::take(&mut self.apart)
            && old.is_empty()
            && last.old.is_empty()
            && Text::end(last.at, &last.new) == a
            && !new.contains(['\n', ' '])
            && !last.new.contains('\n')
            && chars(new) == 1
        {
            last.new.push_str(new);
            return;
        }
        self.made += 1;
        self.undo.push(Change {
            at: a,
            old,
            new: new.into(),
            before,
            id: self.made,
        });
    }

    /// Which change the text is at.
    fn state(&self) -> u64 {
        self.undo.last().map_or(0, |c| c.id)
    }

    pub fn insert(&mut self, s: &str) {
        let (a, b) = self.range().unwrap_or((self.cur, self.cur));
        self.replace(a, b, s);
    }

    pub fn undo(&mut self) {
        if let Some(c) = self.undo.pop() {
            self.swap(c.at, &c.new, &c.old);
            self.cur = c.before;
            self.redo.push(c);
        }
    }

    pub fn redo(&mut self) {
        if let Some(c) = self.redo.pop() {
            self.swap(c.at, &c.old, &c.new);
            self.undo.push(c);
        }
    }

    fn left(&self, p: Pos) -> Pos {
        if p.1 > 0 {
            (p.0, p.1 - 1)
        } else if p.0 > 0 {
            (p.0 - 1, chars(&self.lines[p.0 - 1]))
        } else {
            p
        }
    }

    fn right(&self, p: Pos) -> Pos {
        if p.1 < chars(&self.lines[p.0]) {
            (p.0, p.1 + 1)
        } else if p.0 + 1 < self.lines.len() {
            (p.0 + 1, 0)
        } else {
            p
        }
    }

    fn at(&self, p: Pos) -> Option<char> {
        self.lines[p.0].chars().nth(p.1)
    }

    /// The start of the next (or this) word in direction `back`.
    fn word(&self, mut p: Pos, back: bool) -> Pos {
        let is = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        loop {
            let n = if back { self.left(p) } else { self.right(p) };
            if n == p {
                return p;
            }
            let (here, before) = if back {
                (self.at(n), (n.1 > 0).then(|| self.left(n)))
            } else {
                (self.at(n), Some(p).filter(|p| p.0 == n.0))
            };
            p = n;
            if is(here) && !before.is_some_and(|b| is(self.at(b))) {
                return p;
            }
        }
    }

    fn up_down(&self, by: isize) -> Pos {
        let l = self.cur.0.saturating_add_signed(by);
        let l = l.min(self.lines.len() - 1);
        (l, self.want.min(chars(&self.lines[l])))
    }

    fn move_to(&mut self, p: Pos, select: bool) {
        if !select {
            self.mark = None;
        } else if self.mark.is_none() {
            self.mark = Some(self.cur);
        }
        self.cur = p;
    }

    /// Takes an editing or cursor key; false if it is neither.
    pub fn key(&mut self, k: &Key, page: usize) -> bool {
        let up = matches!(
            k.code,
            code::UP | code::DOWN | code::PAGEUP | code::PAGEDOWN
        );
        let c = self.cur;
        let to = match k.code {
            code::LEFT if k.ctrl => self.word(c, true),
            code::RIGHT if k.ctrl => self.word(c, false),
            code::LEFT => match self.range().filter(|_| !k.shift) {
                Some((a, _)) => a,
                None => self.left(c),
            },
            code::RIGHT => match self.range().filter(|_| !k.shift) {
                Some((_, b)) => b,
                None => self.right(c),
            },
            code::UP => self.up_down(-1),
            code::DOWN => self.up_down(1),
            code::PAGEUP => self.up_down(-(page as isize)),
            code::PAGEDOWN => self.up_down(page as isize),
            code::HOME if k.ctrl => (0, 0),
            code::HOME => {
                // The first letter, or the very start.
                let l = &self.lines[c.0];
                let first = chars(l) - chars(l.trim_start());
                (c.0, if c.1 == first { 0 } else { first })
            }
            code::END if k.ctrl => {
                let l = self.lines.len() - 1;
                (l, chars(&self.lines[l]))
            }
            code::END => (c.0, chars(&self.lines[c.0])),
            code::BACKSPACE | code::DELETE => {
                let (a, b) = self.range().unwrap_or_else(|| {
                    let o = match (k.code == code::BACKSPACE, k.ctrl) {
                        (true, false) => self.left(c),
                        (true, true) => self.word(c, true),
                        (false, false) => self.right(c),
                        (false, true) => self.word(c, false),
                    };
                    (c.min(o), c.max(o))
                });
                self.replace(a, b, "");
                return true;
            }
            code::ENTER | code::KPENTER => {
                // The new line starts where this one does.
                let l = &self.lines[c.0];
                let lead: String = l
                    .chars()
                    .take(c.1)
                    .take_while(|c| c.is_whitespace())
                    .collect();
                self.insert(&format!("\n{lead}"));
                return true;
            }
            code::TAB if !k.ctrl => {
                self.insert("\t");
                return true;
            }
            _ => {
                let Some(ch) = k.ch.filter(|_| !k.ctrl && !k.alt) else {
                    return false;
                };
                self.insert(ch.encode_utf8(&mut [0; 4]));
                return true;
            }
        };
        self.move_to(to, k.shift);
        if !up {
            self.want = self.cur.1;
        }
        true
    }

    /// Selects the next `what` after the cursor; false if there is none.
    pub fn find(&mut self, what: &str) -> bool {
        let what = what.to_lowercase();
        let n = self.lines.len();
        if what.is_empty() {
            return false;
        }
        for i in 0..=n {
            let l = (self.cur.0 + i) % n;
            let line = self.lines[l].to_lowercase();
            let from = if i == 0 { byte(&line, self.cur.1) } else { 0 };
            if let Some(b) = line[from..].find(&what) {
                let col = chars(&line[..from + b]);
                self.mark = Some((l, col));
                self.cur = (l, col + chars(&what));
                self.want = self.cur.1;
                return true;
            }
        }
        false
    }
}

/// How wide the first `col` characters of `s` are, in cells.
fn cells(s: &str, col: usize) -> usize {
    s.chars().take(col).fold(0, |x, c| {
        if c == '\t' {
            (x / TAB + 1) * TAB
        } else {
            x + 1
        }
    })
}

/// The character of `s` at cell `x`.
fn col_at(s: &str, x: usize) -> usize {
    let n = chars(s);
    (0..n).find(|&i| cells(s, i + 1) > x).unwrap_or(n)
}

#[derive(PartialEq)]
enum Then {
    Nothing,
    Close,
    New,
}

struct Edit {
    text: Text,
    file: Option<PathBuf>,
    /// The change the saved file is at.
    saved: u64,
    windows: bool,
    /// It began with a byte order mark, as Windows programs write.
    mark: bool,
    x: i32,
    y: i32,
    follow: bool,
    find: Option<Field>,
    /// The name to save under is being asked for.
    name: Option<Field>,
    ask: bool,
    then: Then,
    say: Option<(String, String)>,
    quit: bool,
}

pub fn main(args: &[String]) {
    let file = args.get(1).filter(|a| !a.starts_with("--"));
    let mut e = Edit {
        text: Text::new(""),
        file: None,
        saved: 0,
        windows: false,
        mark: false,
        x: 0,
        y: 0,
        follow: true,
        find: None,
        name: None,
        ask: false,
        then: Then::Nothing,
        say: None,
        quit: false,
    };
    if let Some(f) = file {
        e.open(PathBuf::from(f));
    }
    ui::run("segedit", args, 760, 540, &mut e);
}

impl Edit {
    fn open(&mut self, f: PathBuf) {
        match std::fs::read(&f) {
            Ok(b) => match String::from_utf8(b) {
                Ok(s) => {
                    self.mark = s.starts_with('\u{feff}');
                    let s = s.trim_start_matches('\u{feff}');
                    self.windows = s.contains("\r\n");
                    self.text = Text::new(&s.replace("\r\n", "\n"));
                    self.file = Some(f);
                }
                Err(_) => {
                    let name = f.display().to_string();
                    self.say = Some(("This is not a text file".into(), name));
                }
            },
            // A name that is not there yet is a new file.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.file = Some(f),
            Err(e) => self.say = Some(("The file cannot be read".into(), e.to_string())),
        }
    }

    fn changed(&self) -> bool {
        self.text.state() != self.saved
    }

    fn save(&mut self) {
        let Some(f) = self.file.clone() else {
            let dir = ui::home().join("Documents");
            let dir = if dir.is_dir() { dir } else { ui::home() };
            self.name = Some(Field::new(&dir.join("untitled.txt").to_string_lossy()));
            return;
        };
        let mut s = self.text.text();
        if self.windows {
            s = s.replace('\n', "\r\n");
        }
        if self.mark {
            s.insert(0, '\u{feff}');
        }
        match std::fs::write(&f, s) {
            Ok(()) => {
                // What is typed next is a change of its own.
                self.saved = self.text.state();
                self.text.apart = true;
                self.go_on();
            }
            Err(e) => {
                self.then = Then::Nothing;
                self.say = Some(("The file cannot be saved".into(), e.to_string()));
            }
        }
    }

    /// What was waiting for the text to be saved, or thrown away.
    fn go_on(&mut self) {
        match std::mem::replace(&mut self.then, Then::Nothing) {
            Then::Close => self.quit = true,
            Then::New => {
                self.text = Text::new("");
                self.file = None;
                self.saved = 0;
                self.windows = false;
                self.mark = false;
                self.follow = true;
            }
            Then::Nothing => {}
        }
    }

    fn after(&mut self, then: Then) {
        self.then = then;
        if self.changed() {
            self.ask = true;
        } else {
            self.go_on();
        }
    }

    fn copy(&mut self, ui: &mut Ui, cut: bool) {
        let s = self.text.selected();
        if !s.is_empty() {
            ui.copied = Some(s);
            if cut {
                self.text.insert("");
            }
        }
    }

    fn bar(&mut self, ui: &mut Ui) {
        ui.fill(Rect::new(0, 0, ui.w, BAR), ui.side());
        let b = |i: i32| Rect::new(10 + 34 * i, 8, 30, 30);
        if ui.icon_button(b(0), Icon::File, Look::Flat, true) || ui.ctrl('n') {
            self.after(Then::New);
        }
        if ui.icon_button(b(1), Icon::Save, Look::Flat, true) || ui.ctrl('s') {
            self.save();
        }
        let some = self.text.range().is_some();
        if ui.icon_button(b(3), Icon::Cut, Look::Flat, some) || ui.ctrl('x') {
            self.copy(ui, true);
            self.follow = true;
        }
        if ui.icon_button(b(4), Icon::Copy, Look::Flat, some) || ui.ctrl('c') {
            self.copy(ui, false);
        }
        if ui.icon_button(b(5), Icon::Back, Look::Flat, !self.text.undo.is_empty()) || ui.ctrl('z')
        {
            self.text.undo();
            self.follow = true;
        }
        if ui.icon_button(b(6), Icon::Forward, Look::Flat, !self.text.redo.is_empty())
            || ui.ctrl('y')
        {
            self.text.redo();
            self.follow = true;
        }
        let find = ui.icon_button(b(8), Icon::Search, Look::Flat, true);
        if find || ui.ctrl('f') {
            let s = self.text.selected();
            let s = if s.contains('\n') { "" } else { &s };
            self.find = Some(Field::chosen(s));
            ui.focus = 1;
        }
        if let Some(mut f) = self.find.take() {
            let r = Rect::new(10 + 34 * 9 + 6, 8, (ui.w - 340).clamp(80, 260), 30);
            if ui.field(1, r, &mut f, "Find") {
                if !self.text.find(&f.text) {
                    self.say = Some(("Not found".into(), f.text.clone()));
                }
                self.follow = true;
            }
            if !(ui.focus == 1 && ui.pressed(code::ESC)) {
                self.find = Some(f);
            } else {
                ui.focus = 0;
            }
        }
    }

    fn page(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let area = Rect::new(0, BAR, ui.w, ui.h - BAR - FOOT);
        let cw = ui.mono.glyph('M', PX).advance.max(1.0);
        let px = |cell: usize| (cell as f32 * cw).round() as i32;
        let digits = self.text.lines.len().to_string().len().max(3);
        let gutter = px(digits) + 22;
        let r = Rect::new(gutter, BAR, ui.w - gutter, area.h);
        if ui.focus == 0 {
            if let Some(p) = ui.pasted.take() {
                self.text.insert(&p.replace("\r\n", "\n"));
                self.follow = true;
            }
            if ui.ctrl('a') {
                self.text.mark = Some((0, 0));
                let l = self.text.lines.len() - 1;
                self.text.cur = (l, chars(&self.text.lines[l]));
            }
            let page = (area.h / LINE - 1).max(1) as usize;
            for k in std::mem::take(&mut ui.keys) {
                if self.text.key(&k, page) {
                    self.follow = true;
                }
            }
        }
        // The mouse puts the cursor, and selects.
        let bar = Rect::new(ui.w - 12, r.y, 12, r.h);
        let there = |s: &Edit, ui: &Ui| {
            let l = ((ui.my - r.y - 6 + s.y).max(0) / LINE) as usize;
            let l = l.min(s.text.lines.len() - 1);
            let x = ((ui.mx - r.x + s.x) as f32 / cw).round().max(0.0) as usize;
            (l, col_at(&s.text.lines[l], x))
        };
        if ui.mclick && ui.over(area) && !ui.over(bar) {
            // (It is pasted there in the next frame.)
            ui.focus = 0;
            self.text.move_to(there(self, ui), false);
            ui.want_marked = true;
        } else if ui.held == 7 && !ui.down {
            ui.marked = Some(self.text.selected());
        }
        if ui.clicked(area) && !ui.over(bar) {
            ui.focus = 0;
            ui.held = 7;
            let p = there(self, ui);
            self.text.move_to(p, false);
            self.text.want = p.1;
            if ui.click == 2 {
                ui.held = 0;
                let a = self.text.word(self.text.right(p), true);
                let l = &self.text.lines[a.0];
                let is = |c: &char| c.is_alphanumeric() || *c == '_';
                let n = l.chars().skip(a.1).take_while(is).count();
                if a.0 == p.0 && n > 0 {
                    self.text.mark = Some(a);
                    self.text.cur = (a.0, a.1 + n);
                }
            }
        } else if ui.held == 7 && ui.down && ui.mx >= 0 {
            let p = there(self, ui);
            if p != self.text.cur {
                self.text.move_to(p, true);
                self.follow = true;
            }
        }
        let widest = self.text.lines.iter().map(|l| l.len()).max().unwrap_or(0);
        if std::mem::take(&mut self.follow) {
            let y = LINE * self.text.cur.0 as i32;
            self.y = self.y.clamp((y + LINE + 12 - r.h).max(0), y);
            let x = px(cells(&self.text.lines[self.text.cur.0], self.text.cur.1));
            self.x = self.x.clamp((x + 40 - r.w).max(0), x);
        }
        self.x = self.x.clamp(0, (px(widest) + 60 - r.w).max(0));
        let sel = self.text.range();
        let first = (self.y / LINE).max(0) as usize;
        let last = (first + (area.h / LINE) as usize + 2).min(self.text.lines.len());
        for l in first..last {
            let y = area.y + 6 + LINE * l as i32 - self.y;
            let line = &self.text.lines[l];
            ui.clip = area;
            let on = l == self.text.cur.0;
            let num = Rect::new(0, y, gutter - 12, LINE);
            ui.label_right(
                num,
                11,
                &(l + 1).to_string(),
                if on { t.text } else { t.dim },
            );
            ui.clip = r;
            if on && sel.is_none() {
                ui.canvas()
                    .fill(Rect::new(r.x, y, r.w, LINE), rgba(t.text, 12));
            }
            if let Some((a, b)) = sel
                && a.0 <= l
                && l <= b.0
            {
                let x0 = if a.0 == l { px(cells(line, a.1)) } else { 0 };
                let x1 = if b.0 == l {
                    px(cells(line, b.1))
                } else {
                    px(cells(line, usize::MAX) + 1)
                };
                let m = Rect::new(r.x + x0 - self.x, y, x1 - x0, LINE);
                ui.canvas().fill(m, rgba(t.accent, 100));
            }
            let mut c = crate::gfx::Canvas::scaled(ui.w, ui.h, ui.k, &mut ui.px);
            c.clip = r;
            let mut x = 0;
            for ch in line.chars() {
                if ch == '\t' {
                    x = (x / TAB + 1) * TAB;
                    continue;
                }
                let at = r.x + px(x) - self.x;
                x += 1;
                if at > r.x + r.w {
                    break;
                }
                if at + 20 > r.x && ch != ' ' {
                    let s = ch.encode_utf8(&mut [0; 4]).to_string();
                    let ink = crate::gfx::rgb(t.text);
                    c.text(&mut ui.mono, PX, at, y + 15, &s, ink);
                }
            }
            if on && ui.focus == 0 {
                let x = r.x + px(cells(line, self.text.cur.1)) - self.x;
                ui.fill(Rect::new(x, y + 1, 2, LINE - 2), t.accent);
            }
        }
        ui.clip = area;
        let len = LINE * self.text.lines.len() as i32 + 12;
        ui.scroll(100, area, len, &mut self.y);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
    }

    fn dialogs(&mut self, ui: &mut Ui) {
        if let Some((title, text)) = &self.say {
            if ui.ask(title, text, &[("OK", Look::Main)]).is_some() {
                self.say = None;
            }
        } else if let Some(mut f) = self.name.take() {
            let w = 420.min(ui.w - 20);
            let r = Rect::new((ui.w - w) / 2 + 20, (ui.h - 124) / 2 + 44, w - 40, 30);
            let keys = std::mem::take(&mut ui.keys);
            let b = [("Cancel", Look::Plain), ("Save", Look::Main)];
            let a = ui.ask("Save as", " ", &b);
            ui.keys = keys;
            ui.focus = 2;
            let entered = ui.field(2, r, &mut f, "");
            if ui.pressed(code::ESC) || a == Some(0) {
                self.then = Then::Nothing;
                ui.focus = 0;
            } else if entered || a == Some(1) {
                ui.focus = 0;
                self.file = Some(PathBuf::from(&f.text));
                self.save();
                if self.say.is_some() {
                    self.file = None;
                }
            } else {
                self.name = Some(f);
            }
        } else if self.ask {
            let b = [
                ("Cancel", Look::Plain),
                ("Don't save", Look::Danger),
                ("Save", Look::Main),
            ];
            let text = "What you changed is lost if you do not save it.";
            if let Some(a) = ui.ask("Save the changes?", text, &b) {
                self.ask = false;
                match a {
                    0 => self.then = Then::Nothing,
                    1 => self.go_on(),
                    _ => self.save(),
                }
            }
        }
    }
}

impl App for Edit {
    fn frame(&mut self, ui: &mut Ui) {
        let name = self.file.as_ref().and_then(|f| f.file_name());
        let name = name.map_or("Untitled".into(), |n| n.to_string_lossy());
        let star = if self.changed() { "*" } else { "" };
        ui.title = format!("{star}{name} - Text Editor");
        let covered = self.say.is_some() || self.name.is_some() || self.ask;
        let masked = covered.then(|| ui.mask());
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        self.bar(ui);
        self.page(ui);
        let t = ui.t;
        let foot = Rect::new(0, ui.h - FOOT, ui.w, FOOT);
        ui.fill(foot, ui.side());
        let at = Rect::new(12, foot.y, foot.w - 24, FOOT);
        let path = self
            .file
            .as_ref()
            .map_or("Not saved yet".into(), |f| f.display().to_string());
        ui.label(Rect::new(at.x, at.y, at.w - 150, at.h), 11, &path, t.dim);
        let (l, c) = self.text.cur;
        let s = format!("Line {}, column {}", l + 1, c + 1);
        ui.label_right(at, 11, &s, t.dim);
        if let Some(m) = masked {
            ui.unmask(m);
            self.dialogs(ui);
        }
        ui.quit |= self.quit;
    }

    fn closing(&mut self) -> bool {
        self.after(Then::Close);
        self.quit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: u32) -> Key {
        Key {
            code,
            ctrl: false,
            shift: false,
            alt: false,
            ch: None,
        }
    }

    #[test]
    fn edits_and_undoes() {
        let mut t = Text::new("one two\n  three");
        t.key(&k(code::DOWN), 9);
        t.key(&k(code::END), 9);
        t.key(&k(code::ENTER), 9);
        for c in ["f", "o", "u", "r"] {
            t.insert(c);
        }
        assert_eq!(t.text(), "one two\n  three\n  four");
        t.undo();
        assert_eq!(t.text(), "one two\n  three\n  ");
        t.redo();
        assert_eq!(t.text(), "one two\n  three\n  four");
        // Select over two lines and replace.
        t.move_to((0, 4), false);
        t.move_to((1, 4), true);
        assert_eq!(t.selected(), "two\n  th");
        t.insert("X");
        assert_eq!(t.text(), "one Xree\n  four");
        t.undo();
        assert_eq!(t.text(), "one two\n  three\n  four");
        t.move_to((0, 0), false);
        assert!(t.find("THREE"));
        assert_eq!((t.mark, t.cur), (Some((1, 2)), (1, 7)));
        t.key(&k(code::BACKSPACE), 9);
        assert_eq!(t.lines[1], "  ");
        assert!(!t.find("five"));
    }

    #[test]
    fn words_and_tabs() {
        let t = Text::new("ab  cd\nef");
        assert_eq!(t.word((0, 0), false), (0, 4));
        assert_eq!(t.word((0, 4), false), (1, 0));
        assert_eq!(t.word((1, 0), true), (0, 4));
        assert_eq!(cells("\tab", 2), 5);
        assert_eq!(col_at("\tab", 4), 1);
        assert_eq!(col_at("\tab", 9), 3);
    }
}
