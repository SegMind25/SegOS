//! How the file manager's window looks, and what is clicked in it.

use super::pane::{Entry, Pane, Sort};
use super::*;
use crate::gfx::{Rect, lerp, rgba};
use crate::ui::{Look, size_text};

const TABS: i32 = 34;
const BAR: i32 = 44;
const SIDE: i32 = 186;
const FOOT: i32 = 28;
const HEAD: i32 = 28;
const ROW: i32 = 30;
/// One of those shown as pictures.
const CELL: (i32, i32) = (116, 116);
const PICTURE: i32 = 68;
const PREVIEW: i32 = 250;

/// What was done in a folder's part of the window.
enum Did {
    Open(PathBuf),
    Tab(PathBuf),
    Menu,
}

/// What the icon themes call the picture for a file.
fn picture(e: &Entry) -> &'static str {
    if e.dir {
        if e.path.parent() == Some(&ui::home()) {
            return match e.name.as_str() {
                "Documents" => "folder-documents",
                "Downloads" => "folder-download",
                "Music" => "folder-music",
                "Pictures" => "folder-pictures",
                "Videos" => "folder-videos",
                "Desktop" => "user-desktop",
                _ => "folder",
            };
        }
        return "folder";
    }
    let name = e.name.to_ascii_lowercase();
    match kind(&name) {
        Icon::Archive => return "application-x-archive",
        Icon::Music => return "audio-x-generic",
        Icon::Image => return "image-x-generic",
        _ => {}
    }
    match name.rsplit_once('.').map_or("", |n| n.1) {
        "pdf" => "application-pdf",
        "htm" | "html" => "text-html",
        "svg" | "gif" | "webp" | "avif" => "image-x-generic",
        "mp4" | "mkv" | "webm" | "avi" | "mov" => "video-x-generic",
        "opus" | "m4a" | "aac" => "audio-x-generic",
        "doc" | "docx" | "odt" | "rtf" => "x-office-document",
        "xls" | "xlsx" | "ods" | "csv" => "x-office-spreadsheet",
        "ppt" | "pptx" | "odp" => "x-office-presentation",
        "iso" | "img" => "application-x-cd-image",
        "sh" | "py" | "js" | "rs" | "c" | "cpp" | "h" => "text-x-script",
        "exe" | "msi" | "appimage" => "application-x-executable",
        "deb" | "rpm" => "package-x-generic",
        "ttf" | "otf" => "font-x-generic",
        "txt" | "md" | "log" | "conf" | "toml" | "json" | "xml" | "yaml" | "yml" | "ini" => {
            "text-x-generic"
        }
        _ => "unknown",
    }
}

fn middle(r: Rect, w: i32, h: i32) -> Rect {
    Rect::new(r.x + (r.w - w) / 2, r.y + (r.h - h) / 2, w, h)
}

impl Files {
    pub fn draw(&mut self, ui: &mut Ui) {
        ui.title = title(&self.here().at);
        let masked = (self.dialog.is_some() || self.menu.is_some()).then(|| ui.mask());
        if masked.is_some() {
            (self.drag, self.band) = (None, None);
        } else if ui.side_click != 0 {
            self.step(std::mem::take(&mut ui.side_click));
        }
        self.target = None;
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        ui.fill(Rect::new(0, 0, ui.w, TABS + BAR), ui.side());
        self.tabs(ui);
        self.bar(ui);
        self.places(ui);
        let about = self.view.preview && ui.w - SIDE - PREVIEW > 380;
        let right = ui.w - if about { PREVIEW } else { 0 };
        let area = Rect::new(SIDE, TABS + BAR, right - SIDE, ui.h - TABS - BAR - FOOT);
        let n = self.tabs[self.tab].panes.len() as i32;
        for i in 0..n {
            let w = area.w / n;
            self.folder(ui, i as usize, Rect::new(area.x + w * i, area.y, w, area.h));
            if i > 0 {
                let c = ui.face();
                ui.fill(Rect::new(area.x + w * i, area.y, 1, area.h), c);
            }
        }
        if about {
            self.about(ui, Rect::new(right, area.y, PREVIEW, area.h));
        }
        self.foot(ui);
        self.carry(ui);
        let Some(m) = masked else {
            return self.keys(ui);
        };
        ui.unmask(m);
        if let Some(mut m) = self.menu.take() {
            let again = ui.rclick;
            let (over, act) = m.draw(ui);
            if !over {
                self.menu = Some(m);
            } else if let Some(a) = act {
                // (The click is not one on what is behind it.)
                ui.click = 0;
                self.act(a, ui);
            } else if again {
                // Another click of the right button: the next menu.
                self.draw(ui);
            }
            return;
        }
        self.dialogs(ui);
    }

    fn tabs(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let n = self.tabs.len() as i32;
        let w = ((ui.w - 60) / n).clamp(60, 200);
        let mut did = None;
        for i in 0..self.tabs.len() {
            let r = Rect::new(8 + (w + 4) * i as i32, 5, w, TABS - 7);
            let at = {
                let t = &self.tabs[i];
                t.panes[t.on].at.clone()
            };
            let on = i == self.tab;
            let cross = Rect::new(r.x + r.w - 24, r.y + 4, 19, 19);
            if ui.row(r, on) && !ui.over(cross) {
                did = Some((i, false));
            }
            if ui.mclick && ui.over(r) {
                did = Some((i, true));
            }
            self.lands(ui, r, &at);
            ui.icon(Icon::Folder, r.x + 15, r.y + r.h / 2, 14, t.accent);
            let ink = if on { t.text } else { t.dim };
            ui.label(
                Rect::new(r.x + 28, r.y, r.w - 54, r.h),
                12,
                &title(&at),
                ink,
            );
            if (on || ui.over(r)) && ui.icon_button(cross, Icon::Cross, Look::Flat, true) {
                did = Some((i, true));
            }
        }
        let r = Rect::new(12 + (w + 4) * n, 6, 24, 24);
        if ui.icon_button(r, Icon::Plus, Look::Flat, true) {
            self.new_tab(self.here().at.clone());
        }
        match did {
            Some((i, true)) => self.close_tab(i, ui),
            Some((i, false)) if i != self.tab => self.choose_tab(i),
            _ => {}
        }
    }

    pub fn type_path(&mut self, ui: &mut Ui) {
        let mut f = Field::new(&self.here().at.to_string_lossy());
        f.all = true;
        self.typing = Some(f);
        self.finding = None;
        ui.focus = 1;
    }

    pub fn start_search(&mut self, ui: &mut Ui) {
        self.typing = None;
        self.finding = Some(Field::new(self.here().searched().unwrap_or("")));
        ui.focus = 3;
    }

    fn bar(&mut self, ui: &mut Ui) {
        let y = TABS + 6;
        let b = |x: i32| Rect::new(x, y, 30, 30);
        let p = self.here();
        let (back, forward) = (!p.back.is_empty(), !p.forward.is_empty());
        let (some, up) = (!p.chosen.is_empty(), p.at.parent().is_some());
        if ui.icon_button(b(8), Icon::Back, Look::Flat, back) {
            self.step(-1);
        }
        if ui.icon_button(b(40), Icon::Forward, Look::Flat, forward) {
            self.step(1);
        }
        if ui.icon_button(b(72), Icon::Up, Look::Flat, up) {
            self.up();
        }
        let gone = self.in_trash();
        let two = self.tabs[self.tab].panes.len() == 2;
        // From the right: how it is shown, then what is done.
        let look = if self.view.grid {
            Icon::List
        } else {
            Icon::Grid
        };
        let tools = [
            (Icon::Panel, true, self.view.preview),
            (Icon::Split, true, two),
            (look, true, false),
            (Icon::Search, true, self.finding.is_some()),
            (Icon::Trash, some, false),
            (Icon::Paste, !gone, false),
            (Icon::Copy, some, false),
            (Icon::Cut, some, false),
            (Icon::Plus, !gone, false),
        ];
        let mut x = ui.w - 8;
        for (i, (icon, on, held)) in tools.into_iter().enumerate() {
            x -= if i == 4 { 42 } else { 32 };
            let r = Rect::new(x, y, 30, 30);
            if held {
                ui.row(r, true);
            }
            if !ui.icon_button(r, icon, Look::Flat, on) {
                continue;
            }
            match icon {
                Icon::Panel => self.act(Act::Preview, ui),
                Icon::Split => self.split(),
                Icon::Search if self.finding.is_some() => self.stop_search(ui),
                Icon::Search => self.start_search(ui),
                Icon::Trash => self.act(Act::Delete, ui),
                Icon::Paste => self.act(Act::Paste, ui),
                Icon::Copy => self.act(Act::Copy, ui),
                Icon::Cut => self.act(Act::Cut, ui),
                Icon::Plus => self.act(Act::NewFolder, ui),
                _ => {
                    self.view.grid = !self.view.grid;
                    self.viewed();
                }
            }
        }
        let r = Rect::new(110, y, x - 120, 30);
        if let Some(mut f) = self.finding.take() {
            let was = f.text.clone();
            ui.field(3, r, &mut f, "Look for names in this folder and all in it");
            if ui.focus == 3 && ui.pressed(code::ESC) {
                return self.stop_search(ui);
            }
            if f.text != was {
                let v = self.view.clone();
                self.pane().find(&f.text, &v);
            }
            // (Down goes on with what was found.)
            self.finding = Some(f);
        } else if let Some(mut f) = self.typing.take() {
            if ui.field(1, r, &mut f, "") {
                ui.focus = 0;
                let p = match f.text.strip_prefix('~') {
                    Some(rest) => ui::home().join(rest.trim_start_matches('/')),
                    None => self.here().at.join(&f.text),
                };
                if p.is_dir() {
                    self.go(p);
                } else if p.exists() {
                    self.open(&p);
                } else {
                    self.say("There is no such folder", f.text);
                }
            } else if ui.focus == 1 && !ui.pressed(code::ESC) {
                self.typing = Some(f);
            } else {
                ui.focus = 0;
            }
        } else {
            self.crumbs(ui, r);
        }
    }

    fn stop_search(&mut self, ui: &mut Ui) {
        ui.focus = 0;
        self.finding = None;
        let v = self.view.clone();
        self.pane().find("", &v);
    }

    /// The folders that this one is in, to click on.
    fn crumbs(&mut self, ui: &mut Ui, r: Rect) {
        let t = ui.t;
        let c = ui.face();
        let rad = if t.pixel { 0 } else { t.radius.min(7) };
        ui.canvas().round_rect(r, rad, crate::gfx::rgb(c));
        let at = self.here().at.clone();
        let home = ui::home();
        let mut all: Vec<(String, PathBuf)> = Vec::new();
        for p in at.ancestors() {
            all.push((title(p), p.to_path_buf()));
            if p == home || p == trash().join("files") {
                break;
            }
        }
        // As many as there is room for, from the last.
        let mut w = 0;
        let mut n = 0;
        for (name, _) in &all {
            w += ui.font.width(name, 13).min(180) + 26;
            if n > 0 && w > r.w - 40 {
                break;
            }
            n += 1;
        }
        let mut x = r.x + 4;
        let mut to = None;
        for (i, (name, p)) in all.into_iter().take(n).rev().enumerate() {
            if i > 0 {
                ui.icon(Icon::Forward, x + 5, r.y + r.h / 2, 10, t.dim);
                x += 10;
            }
            let w = ui.font.width(&name, 13).min(180).min(r.x + r.w - x - 18);
            let b = Rect::new(x, r.y + 3, w + 14, r.h - 6);
            if ui.row(b, false) {
                to = Some(p.clone());
            }
            self.lands(ui, b, &p);
            let ink = if p == at { t.text } else { t.dim };
            ui.label(Rect::new(b.x + 7, b.y, w + 2, b.h), 13, &name, ink);
            x += b.w + 2;
        }
        match to {
            Some(p) if p != at => self.go(p),
            None if ui.clicked(r) => self.type_path(ui),
            _ => {}
        }
    }

    /// Marks `r` as where carried files go to `dir`, if the pointer is there.
    fn lands(&mut self, ui: &mut Ui, r: Rect, dir: &Path) {
        let moving = self.drag.as_ref().is_some_and(|d| d.moving);
        if moving && ui.over(r) && !self.here().chosen.contains(dir) {
            self.target = Some(dir.to_path_buf());
            let rad = if ui.t.pixel { 0 } else { ui.t.radius.min(7) };
            let c = rgba(ui.t.accent, 90);
            ui.canvas().round_rect(r, rad, c);
        }
    }

    fn places(&mut self, ui: &mut Ui) {
        let area = Rect::new(0, TABS + BAR, SIDE, ui.h - TABS - BAR);
        ui.fill(area, ui.side());
        let t = ui.t;
        let home = ui::home();
        let mut list = vec![
            (Icon::Home, "Home".to_string(), home.clone()),
            (Icon::File, "Documents".into(), home.join("Documents")),
            (Icon::Download, "Downloads".into(), home.join("Downloads")),
            (Icon::Music, "Music".into(), home.join("Music")),
            (Icon::Image, "Pictures".into(), home.join("Pictures")),
            (Icon::Trash, "Trash".into(), trash().join("files")),
        ];
        let own = list.len();
        list.extend(
            self.pins
                .iter()
                .map(|p| (Icon::Folder, title(p), p.clone())),
        );
        ui.clip = area;
        let at = self.here().at.clone();
        let mut y = area.y + 6 - self.side;
        let mut to = None;
        for (i, (icon, name, p)) in list.into_iter().enumerate() {
            if i == own {
                y += heading(ui, y, "Yours");
            }
            let r = Rect::new(8, y, SIDE - 16, 28);
            y += 30;
            if ui.nav(r, icon, &name, at == p) || ui.mclick && ui.over(r) {
                if icon == Icon::Trash {
                    let _ = fs::create_dir_all(&p);
                }
                to = Some(p.clone());
            }
            if ui.rclick && ui.over(r) && i >= own {
                self.menu = Some(menu::of_place((ui.mx, ui.my), p.clone()));
            }
            // (Into the trash goes what is put there with its note.)
            self.lands(ui, r, &p);
        }
        y += heading(ui, y, "Disks");
        for d in self.drives.clone() {
            let r = Rect::new(8, y, SIDE - 16, 40);
            y += 42;
            let on =
                d.at.as_ref()
                    .is_some_and(|a| at.starts_with(a) && (a != Path::new("/") || at == *a));
            let out = Rect::new(r.x + r.w - 26, r.y + 3, 22, 22);
            let loose = d.loose && d.at.is_some();
            let hit = ui.row(r, on) && !(loose && ui.over(out));
            if ui.rclick && ui.over(r) {
                self.menu = menu::of_drive((ui.mx, ui.my), &d);
            }
            let ink = if on || t.pixel { t.text } else { t.accent };
            ui.icon(Icon::Disk, r.x + 18, r.y + 14, 16, ink);
            let words = Rect::new(r.x + 36, r.y + 2, r.w - 66, 24);
            ui.label(
                words,
                13,
                &d.name,
                if d.at.is_some() { t.text } else { t.dim },
            );
            if let Some((all, free)) = d.space.filter(|s| s.0 > 0) {
                let line = Rect::new(r.x + 36, r.y + 29, r.w - 46, 4);
                let used = all.saturating_sub(free);
                let c = ui.face();
                ui.fill(line, c);
                let full = used as f64 / all as f64;
                let c = if full > 0.93 { t.close } else { t.accent };
                let w = (line.w as f64 * full) as i32;
                ui.fill(Rect::new(line.x, line.y, w.max(1), line.h), c);
            } else {
                let words = Rect::new(r.x + 36, r.y + 21, r.w - 46, 16);
                ui.label(words, 11, "Click to open", t.dim);
            }
            if loose && ui.icon_button(out, Icon::Eject, Look::Flat, true) {
                self.act(Act::Remove(d.clone()), ui);
            }
            match &d.at {
                Some(a) => {
                    self.lands(ui, r, a);
                    if hit {
                        to = Some(a.clone());
                    }
                }
                None if hit => self.act(Act::Mount(d.dev.clone()), ui),
                None => {}
            }
        }
        let len = y + self.side - area.y + 8;
        ui.scroll(101, area, len, &mut self.side);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
        if let Some(p) = to {
            ui.focus = 0;
            match ui.mclick || ui.control {
                true => self.new_tab(p),
                false => self.go(p),
            }
        }
    }

    /// One folder, as a list or as pictures.
    fn folder(&mut self, ui: &mut Ui, n: usize, area: Rect) {
        let t = ui.t;
        let two = self.tabs[self.tab].panes.len() == 2;
        if (ui.click > 0 || ui.rclick || ui.mclick) && ui.over(area) {
            self.tabs[self.tab].on = n;
        }
        let mut p = std::mem::take(&mut self.tabs[self.tab].panes[n]);
        if two {
            // Which of them it is, and which one the keys are for.
            let on = self.tabs[self.tab].on == n;
            let ink = if on { t.accent } else { ui.face() };
            ui.fill(Rect::new(area.x, area.y, area.w, 2), ink);
        }
        let (dx, sx) = (area.x + area.w - 142, area.x + area.w - 226);
        let wide = area.w > 420;
        let mut heads = vec![(
            Sort::Name,
            "Name",
            Rect::new(area.x + 46, area.y, 120, HEAD),
        )];
        if wide || self.view.grid {
            heads.push((Sort::Size, "Size", Rect::new(sx, area.y, 70, HEAD)));
            heads.push((Sort::Date, "Changed", Rect::new(dx, area.y, 130, HEAD)));
        }
        let mut sorted = false;
        for (s, name, r) in heads {
            let on = self.view.sort == s;
            let col = if on || ui.over(r) { t.text } else { t.dim };
            ui.label(r, 11, name, col);
            if on {
                // A small arrow for the order.
                let x = (r.x + ui.font.width(name, 11) + 10) as f32;
                let y = (r.y + r.h / 2) as f32;
                let d = if self.view.reverse { -2.0 } else { 2.0 };
                let ink = crate::gfx::rgb(col);
                let mut c = ui.canvas();
                c.line(x - 3.5, y - d + 0.5, x, y + d, 1.4, ink);
                c.line(x, y + d, x + 3.5, y - d + 0.5, 1.4, ink);
            }
            if ui.clicked(r) {
                self.view.reverse = on && !self.view.reverse;
                self.view.sort = s;
                sorted = true;
            }
        }
        let r = Rect::new(area.x, area.y + HEAD, area.w, area.h - HEAD);
        let did = self.entries(ui, n, &mut p, r, (wide, sx, dx));
        let at = p.at.clone();
        self.tabs[self.tab].panes[n] = p;
        if sorted {
            self.viewed();
        }
        if self.target.is_none()
            && (two || self.here().searched().is_some())
            && self.tabs[self.tab].on != n
        {
            self.lands(ui, r, &at);
        }
        match did {
            Some(Did::Open(p)) => self.open(&p),
            Some(Did::Tab(p)) => self.new_tab(p),
            Some(Did::Menu) => self.menu = Some(self.menu_here((ui.mx, ui.my))),
            None => {}
        }
    }

    fn entries(
        &mut self,
        ui: &mut Ui,
        n: usize,
        p: &mut Pane,
        r: Rect,
        (wide, sx, dx): (bool, i32, i32),
    ) -> Option<Did> {
        let t = ui.t;
        if p.entries.is_empty() {
            let s = match (&p.problem, p.searched(), p.searching()) {
                (Some(e), ..) => e.as_str(),
                (_, Some(_), true) => "Looking...",
                (_, Some(_), _) => "Nothing has such a name",
                _ if p.at.starts_with(trash()) => "The trash is empty",
                _ => "This folder is empty",
            };
            ui.label_centre(r, 13, s, t.dim);
        }
        let grid = self.view.grid;
        let cols = if grid {
            ((r.w - 20) / CELL.0).max(1)
        } else {
            1
        };
        let tall = if grid { CELL.1 } else { ROW };
        let cell = if grid { (r.w - 20) / cols } else { r.w - 22 };
        (p.cols, p.page) = (cols as usize, (r.h / tall).max(1) as usize);
        let rows = (p.entries.len() as i32 + cols - 1) / cols;
        // (Room below for a click on the folder itself.)
        let len = tall * rows + 24;
        if std::mem::take(&mut p.follow) {
            let y = tall * (p.cursor as i32 / cols);
            p.off = p.off.clamp((y + tall + 8 - r.h).max(0), y.max(0));
        }
        ui.clip = r;
        let bar = Rect::new(r.x + r.w - 12, r.y, 12, r.h);
        let place = |i: i32, off: i32| {
            let (x, y) = (i % cols * cell, i / cols * tall);
            Rect::new(r.x + 8 + x, r.y + y - off, cell - grid as i32 * 6, tall - 2)
        };
        // The box: all that it touches.
        if let Some((_, x, y)) = self.band.filter(|b| b.0 == n) {
            let (a, b) = ((x, y - p.off), (ui.mx, ui.my.clamp(r.y, r.y + r.h)));
            let frame = Rect::new(
                a.0.min(b.0),
                a.1.min(b.1),
                (a.0 - b.0).abs(),
                (a.1 - b.1).abs(),
            );
            p.chosen.clear();
            for (i, e) in p.entries.iter().enumerate() {
                if place(i as i32, p.off).intersect(&frame).is_some() {
                    p.chosen.insert(e.path.clone());
                    p.cursor = i;
                }
            }
            if frame.w > 3 || frame.h > 3 {
                let c = rgba(t.accent, 60);
                ui.canvas().fill(frame, c);
            }
            if !ui.down {
                self.band = None;
            }
        }
        let mut hit = None;
        let mut land = None;
        let first = (p.off / tall).max(0) * cols;
        for i in first..p.entries.len() as i32 {
            let cell = place(i, p.off);
            if cell.y > r.y + r.h {
                break;
            }
            let e = &p.entries[i as usize];
            let sel = p.chosen.contains(&e.path);
            ui.row(cell, sel);
            if ui.over(cell) && !ui.over(bar) {
                hit = Some(i as usize);
            }
            if e.dir {
                land = land.or(ui.over(cell).then(|| (cell, e.path.clone())));
            }
            if grid {
                self.tile(ui, e, cell, sel);
            } else {
                let from = p
                    .searched()
                    .and_then(|_| e.path.parent()?.strip_prefix(&p.at).ok());
                self.line(ui, e, cell, (wide, sx, dx), from);
            }
        }
        if let Some((r, dir)) = land {
            self.lands(ui, r, &dir);
        }
        let mut did = None;
        if ui.over(r) && !ui.over(bar) {
            let mods = (ui.control, ui.shift);
            match hit {
                Some(i) => {
                    let path = p.entries[i].path.clone();
                    let sel = p.chosen.contains(&path);
                    if ui.click == 2 && mods == (false, false) {
                        self.drag = None;
                        did = Some(Did::Open(path));
                    } else if ui.click > 0 {
                        ui.focus = 0;
                        // (Several stay chosen until it is let go: they may
                        // be carried.)
                        let several = sel && mods == (false, false);
                        if !several {
                            p.pick(i, mods.0, mods.1);
                        }
                        self.drag = Some(Drag {
                            from: (ui.mx, ui.my),
                            moving: false,
                            single: several.then_some(i),
                        });
                    } else if ui.rclick {
                        ui.focus = 0;
                        if !sel {
                            p.pick(i, false, false);
                        }
                        did = Some(Did::Menu);
                    } else if ui.mclick && p.entries[i].dir {
                        did = Some(Did::Tab(path));
                    }
                }
                None if ui.click > 0 => {
                    ui.focus = 0;
                    p.chosen.clear();
                    self.band = Some((n, ui.mx, ui.my + p.off));
                }
                None if ui.rclick => {
                    p.chosen.clear();
                    did = Some(Did::Menu);
                }
                None => {}
            }
        }
        // Let go where it was taken.
        if !ui.down
            && self.tabs[self.tab].on == n
            && let Some(d) = self.drag.take_if(|d| !d.moving)
            && let Some(i) = d.single
        {
            p.pick(i, false, false);
        }
        ui.scroll(100 + 10 * (n as u32 + 1), r, len, &mut p.off);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
        did
    }

    /// The picture of a file, `size` large in the middle of `r`: its own if it
    /// is one, else the icon theme's, else SegOS's sign.
    fn sign(&self, ui: &mut Ui, e: &Entry, r: Rect, size: i32) {
        let dots = (size as f32 * ui.k).round() as i32;
        let pale = self.cut.contains(&e.path);
        let small = (kind(&e.name) == Icon::Image && !e.dir)
            .then(|| self.thumbs.get(&e.path, e.modified, dots))
            .flatten();
        let theme = || self.pictures.as_ref()?.get(picture(e), dots);
        if let Some(i) = small.or_else(theme) {
            let (w, h) = ((i.w as f32 / ui.k) as i32, (i.h as f32 / ui.k) as i32);
            let at = middle(r, w.max(1), h.max(1));
            ui.canvas().stretch(&i.px, i.w, i.h, at);
            if pale {
                let c = rgba(ui.bg(), 130);
                ui.canvas().fill(at, c);
            }
            return;
        }
        let icon = if e.dir { Icon::Folder } else { kind(&e.name) };
        let c = if e.dir { ui.t.accent } else { ui.t.dim };
        let c = if pale {
            lerp(ui.bg(), c, 110) & 0xff_ffff
        } else {
            c
        };
        ui.icon(icon, r.x + r.w / 2, r.y + r.h / 2, size * 4 / 5, c);
    }

    fn line(
        &self,
        ui: &mut Ui,
        e: &Entry,
        r: Rect,
        (wide, sx, dx): (bool, i32, i32),
        from: Option<&Path>,
    ) {
        let t = ui.t;
        self.sign(ui, e, Rect::new(r.x + 7, r.y, 24, r.h), 22);
        let end = if wide { sx } else { r.x + r.w };
        let name = Rect::new(r.x + 38, r.y, end - r.x - 46, r.h);
        let mut shown = e.name.clone();
        if e.link {
            shown += " (link)";
        }
        ui.label(name, 13, &shown, t.text);
        // Where something was found.
        if let Some(d) = from.filter(|d| !d.as_os_str().is_empty()) {
            let w = ui.font.width(&shown, 13) + 12;
            if w < name.w - 40 {
                let r = Rect::new(name.x + w, r.y, name.w - w, r.h);
                ui.label(r, 11, &format!("in {}", d.display()), t.dim);
            }
        }
        if wide {
            if !e.dir {
                ui.label(Rect::new(sx, r.y, 80, r.h), 12, &size_text(e.size), t.dim);
            }
            if let Some(m) = e.modified {
                ui.label(Rect::new(dx, r.y, 130, r.h), 12, &date_text(m), t.dim);
            }
        }
    }

    fn tile(&self, ui: &mut Ui, e: &Entry, r: Rect, sel: bool) {
        let t = ui.t;
        self.sign(ui, e, Rect::new(r.x, r.y + 6, r.w, PICTURE + 4), PICTURE);
        // The name in two lines; of a long one the end is cut.
        let w = r.w - 10;
        let mut cut = e.name.len();
        while cut > 0 && ui.font.width(&e.name[..cut], 12) > w {
            cut = e.name[..cut].char_indices().next_back().map_or(0, |c| c.0);
        }
        // (Better between words.)
        if cut < e.name.len()
            && let Some(s) = e.name[..cut]
                .rfind([' ', '-', '_'])
                .filter(|s| *s > cut / 2)
        {
            cut = s + 1;
        }
        let ink = if sel || !e.name.starts_with('.') {
            t.text
        } else {
            t.dim
        };
        let (a, b) = e.name.split_at(cut);
        let y = r.y + PICTURE + 12;
        ui.label_centre(Rect::new(r.x + 5, y, w, 16), 12, a, ink);
        ui.label_centre(Rect::new(r.x + 5, y + 15, w, 16), 12, b, ink);
    }

    /// What is told of the chosen files.
    fn about(&mut self, ui: &mut Ui, r: Rect) {
        let t = ui.t;
        ui.fill(r, ui.side());
        let p = self.here();
        let mut list = p.list();
        if list.is_empty() {
            list = vec![p.at.clone()];
        }
        // (Not the whole computer's size, for looking at its folder.)
        let one = match &list[..] {
            [p] => Some(Entry::new(p.clone())),
            _ => None,
        };
        let time = one.as_ref().and_then(|e| e.modified);
        let a = self.asked.about(&list, time, &self.news);
        let mut y = r.y + 12;
        let name = match &one {
            Some(e) => {
                let is = Rect::new(r.x + 12, y, r.w - 24, 170);
                let picture = kind(&e.name) == Icon::Image && !e.dir;
                self.sign(ui, e, is, if picture { 170 } else { 96 });
                title(&e.path)
            }
            None => {
                let is = Rect::new(r.x + 12, y, r.w - 24, 170);
                ui.icon(Icon::Copy, is.x + is.w / 2, is.y + 85, 72, t.accent);
                format!("{} chosen", list.len())
            }
        };
        y += 178;
        ui.strong(Rect::new(r.x + 14, y, r.w - 28, 22), 14, &name, t.text);
        y += 28;
        for (what, text) in &a.facts {
            ui.label(Rect::new(r.x + 14, y, 62, 20), 12, what, t.dim);
            ui.label(Rect::new(r.x + 76, y, r.w - 88, 20), 12, text, t.text);
            y += 21;
        }
        if a.text.is_empty() {
            return;
        }
        y += 8;
        let c = ui.bg();
        ui.fill(Rect::new(r.x + 8, y, r.w - 16, r.y + r.h - y - 8), c);
        let clip = Rect::new(r.x + 12, y + 4, r.w - 24, r.y + r.h - y - 16);
        if clip.h <= 0 {
            return;
        }
        ui.clip = clip;
        for l in &a.text {
            y += 14;
            let mut c = crate::gfx::Canvas::scaled(ui.w, ui.h, ui.k, &mut ui.px);
            c.clip = clip;
            let ink = crate::gfx::rgb(t.text);
            c.text_fit(&mut ui.mono, 11, clip.x, y, l, 4000, ink);
            if y > clip.y + clip.h {
                break;
            }
        }
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
    }

    fn foot(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let r = Rect::new(SIDE, ui.h - FOOT, ui.w - SIDE, FOOT);
        ui.fill(r, ui.side());
        if let Some(j) = &self.job {
            let (done, all) = (j.work.done.load(Relaxed), j.work.total.load(Relaxed));
            let more = match self.waiting.len() {
                0 => String::new(),
                n => format!(" (and {n} more)"),
            };
            let text = match all {
                0 => format!("{}...{more}", j.what),
                _ => format!(
                    "{}: {} of {}{more}",
                    j.what,
                    size_text(done),
                    size_text(all)
                ),
            };
            ui.label(Rect::new(r.x + 12, r.y, 300, r.h), 12, &text, t.text);
            let bar = Rect::new(r.x + 320, r.y + 11, (r.w - 420).max(20), 6);
            if all > 0 {
                ui.meter(bar, (done as f64 / all as f64) as f32);
            }
            let b = Rect::new(r.x + r.w - 80, r.y + 3, 70, r.h - 6);
            if ui.button(b, "Stop", Look::Plain) {
                j.work.stop.store(true, Relaxed);
            }
            return;
        }
        let p = self.here();
        let text = match p.chosen.len() {
            0 if p.searching() => format!("{} found, looking...", p.entries.len()),
            0 if p.searched().is_some() => format!("{} found", p.entries.len()),
            0 if p.entries.len() == 1 => "1 item".into(),
            0 => format!("{} items", p.entries.len()),
            n => {
                let some = p.entries.iter().filter(|e| p.chosen.contains(&e.path));
                let size: u64 = some.filter(|e| !e.dir).map(|e| e.size).sum();
                format!("{n} chosen, {}", size_text(size))
            }
        };
        ui.label(Rect::new(r.x + 12, r.y, r.w - 180, r.h), 12, &text, t.dim);
        if self.in_trash() {
            let b = Rect::new(r.x + r.w - 150, r.y + 3, 140, r.h - 6);
            if ui.button(b, "Empty the trash", Look::Plain) {
                self.dialog = Some(Dialog::EmptyTrash);
            }
        } else if let Some((_, free)) = crate::monitor::disk_space(&self.here().at) {
            let s = format!("{} free", size_text(free));
            ui.label_right(Rect::new(r.x, r.y, r.w - 12, r.h), 12, &s, t.dim);
        }
    }

    /// Files that the mouse carries.
    fn carry(&mut self, ui: &mut Ui) {
        let Some(d) = &mut self.drag else { return };
        let far = (ui.mx - d.from.0).abs() + (ui.my - d.from.1).abs() > 8;
        d.moving |= far && ui.down;
        if !d.moving {
            return;
        }
        let list = self.here().list();
        if list.is_empty() {
            self.drag = None;
            return;
        }
        let to = self.target.clone();
        // On one disk they move, to another they are copied; Control copies.
        let moved = !ui.control
            && to
                .as_ref()
                .is_some_and(|t| list.iter().all(|p| ops::same_disk(p, t)));
        let bin = to.as_ref().is_some_and(|t| t.starts_with(trash()));
        if !ui.down {
            self.drag = None;
            match to {
                Some(_) if bin => self.act(Act::Delete, ui),
                Some(t) if !list.is_empty() => self.put(list, t, moved),
                _ => {}
            }
            return;
        }
        let what = match list.len() {
            1 => title(&list[0]),
            n => format!("{n} files"),
        };
        let text = match &to {
            Some(_) if bin => format!("{what} to the trash"),
            Some(t) if moved => format!("Move {what} to {}", title(t)),
            Some(t) => format!("Copy {what} to {}", title(t)),
            None => what,
        };
        let w = ui.font.width(&text, 12) + 20;
        let r = Rect::new((ui.mx + 14).min(ui.w - w - 4), ui.my + 10, w, 26);
        ui.card(r);
        let ink = ui.t.text;
        ui.label(Rect::new(r.x + 10, r.y, w, r.h), 12, &text, ink);
    }

    fn dialogs(&mut self, ui: &mut Ui) {
        let Some(mut d) = self.dialog.take() else {
            return;
        };
        let cancel = ("Cancel", Look::Plain);
        let answer = match &mut d {
            Dialog::Rename(_, f) | Dialog::New(_, f) => {
                ui.focus = 2;
                // Room for the field under the title.
                let w = 420.min(ui.w - 20);
                let r = Rect::new((ui.w - w) / 2 + 20, (ui.h - 124) / 2 + 44, w - 40, 30);
                let keys = std::mem::take(&mut ui.keys);
                let a = ui.ask("Name", " ", &[cancel, ("OK", Look::Main)]);
                ui.keys = keys;
                let entered = ui.field(2, r, f, "");
                match ui.pressed(code::ESC) {
                    true => Some(0),
                    false if entered => Some(1),
                    false => a,
                }
            }
            Dialog::Erase(list) => {
                let text = match &list[..] {
                    [p] => format!("{} will be gone for good.", title(p)),
                    _ => format!("{} files and folders will be gone for good.", list.len()),
                };
                ui.ask("Delete?", &text, &[cancel, ("Delete", Look::Danger)])
            }
            Dialog::EmptyTrash => ui.ask(
                "Empty the trash?",
                "All that is in it will be gone for good.",
                &[cancel, ("Empty", Look::Danger)],
            ),
            Dialog::Leave => ui.ask(
                "It is not finished",
                "Files are still being copied or moved.",
                &[("Go on", Look::Main), ("Stop and close", Look::Danger)],
            ),
            Dialog::Say(title, text) => ui.ask(title, text, &[("OK", Look::Main)]),
        };
        let Some(a) = answer else {
            self.dialog = Some(d);
            return;
        };
        ui.focus = 0;
        ui.click = 0;
        self.answered(d, a, ui);
    }
}

fn heading(ui: &mut Ui, y: i32, text: &str) -> i32 {
    let ink = ui.t.dim;
    ui.label(Rect::new(18, y + 6, SIDE - 30, 20), 11, text, ink);
    28
}

/// What a folder is called.
pub(super) fn title(p: &Path) -> String {
    match p.file_name() {
        _ if p == ui::home() => "Home".into(),
        _ if p == trash().join("files") => "Trash".into(),
        Some(n) => n.to_string_lossy().into_owned(),
        None => "System".into(),
    }
}
