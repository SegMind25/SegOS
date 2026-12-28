//! The menu of the right mouse button.

use super::drives::Drive;
use super::pane::Pane;
use super::{Files, ops};
use crate::gfx::Rect;
use crate::icons::Icon;
use crate::ui::{Ui, code};
use std::path::PathBuf;

/// What can be done with the chosen files, or with the folder.
#[derive(Clone)]
pub enum Act {
    Open,
    OpenTab,
    /// In the folder that holds what was found.
    Show,
    /// With this program.
    With(Vec<String>),
    Cut,
    Copy,
    Paste,
    CopyPath,
    Rename,
    Delete,
    /// For good.
    Erase,
    Restore,
    Pack,
    Unpack,
    Terminal,
    NewFolder,
    NewFile,
    Pin,
    Unpin(PathBuf),
    Preview,
    Hidden,
    Undo,
    All,
    /// To the folder beside this one: moved, or copied.
    Across(bool),
    EmptyTrash,
    Mount(String),
    Remove(Drive),
}

/// A line of it: a picture, words, a key; None is a gap.
type Line = Option<(Icon, String, &'static str, Act)>;

pub struct Menu {
    at: (i32, i32),
    lines: Vec<Line>,
    on: Option<usize>,
}

const LINE: i32 = 28;
const GAP: i32 = 9;
const WIDE: i32 = 270;

impl Menu {
    pub fn new(at: (i32, i32), lines: Vec<Line>) -> Menu {
        let on = None;
        Menu { at, lines, on }
    }

    /// Draws it; whether it is over, and what was chosen.
    pub fn draw(&mut self, ui: &mut Ui) -> (bool, Option<Act>) {
        let tall = |l: &Line| if l.is_some() { LINE } else { GAP };
        let h = 12 + self.lines.iter().map(tall).sum::<i32>();
        let x = self.at.0.min(ui.w - WIDE - 6).max(4);
        let y = self.at.1.min(ui.h - h - 6).max(4);
        let r = Rect::new(x, y, WIDE, h);
        ui.canvas().shadow(r, 10, 90);
        ui.card(r);
        let t = ui.t;
        let mut hit = None;
        let mut y = r.y + 6;
        let n = self.lines.len();
        for (d, by) in [(code::DOWN, 1), (code::UP, n - 1)] {
            if ui.pressed(d) {
                let from = self.on.unwrap_or(if by == 1 { n - 1 } else { 0 });
                self.on = (1..=n)
                    .map(|k| (from + by * k) % n)
                    .find(|&i| self.lines[i].is_some());
            }
        }
        for (i, l) in self.lines.iter().enumerate() {
            let line = Rect::new(r.x + 5, y, WIDE - 10, tall(l));
            y += line.h;
            let Some((icon, text, key, act)) = l else {
                let c = ui.face();
                ui.fill(Rect::new(line.x + 6, line.y + 4, line.w - 12, 1), c);
                continue;
            };
            if ui.row(line, self.on == Some(i)) {
                hit = Some(act.clone());
            }
            ui.icon(*icon, line.x + 16, line.y + LINE / 2, 15, t.dim);
            let w = line.w - 34;
            let words = Rect::new(line.x + 34, line.y, w - 64, LINE);
            ui.label(words, 13, text, t.text);
            ui.label_right(Rect::new(line.x + 34, line.y, w - 10, LINE), 11, key, t.dim);
        }
        if (ui.pressed(code::ENTER) || ui.pressed(code::KPENTER))
            && let Some(Some(l)) = self.on.and_then(|i| self.lines.get(i))
        {
            hit = Some(l.3.clone());
        }
        let away = (ui.click > 0 || ui.rclick) && !ui.over(r);
        (hit.is_some() || away || ui.pressed(code::ESC), hit)
    }
}

fn line(icon: Icon, text: &str, key: &'static str, act: Act) -> Line {
    Some((icon, text.into(), key, act))
}

/// Of a disk at the side.
pub fn of_drive(at: (i32, i32), d: &Drive) -> Option<Menu> {
    if d.dev.is_empty() {
        return None;
    }
    let l = match d.at {
        None => line(Icon::Disk, "Open the disk", "", Act::Mount(d.dev.clone())),
        Some(_) => line(
            Icon::Eject,
            "Make it safe to take away",
            "",
            Act::Remove(d.clone()),
        ),
    };
    Some(Menu::new(at, vec![l]))
}

pub fn of_place(at: (i32, i32), p: PathBuf) -> Menu {
    let l = line(Icon::Minus, "Take it off this list", "", Act::Unpin(p));
    Menu::new(at, vec![l])
}

impl Files {
    /// For the chosen files, or for the folder if none is.
    pub fn menu_here(&self, at: (i32, i32)) -> Menu {
        let p: &Pane = self.here();
        let list = p.list();
        let gone = self.in_trash();
        let mut l = Vec::new();
        if list.is_empty() {
            if gone {
                l.push(line(Icon::Trash, "Empty the trash", "", Act::EmptyTrash));
            } else {
                l.push(line(
                    Icon::Folder,
                    "New folder",
                    "Ctrl+Shift+N",
                    Act::NewFolder,
                ));
                l.push(line(Icon::File, "New file", "", Act::NewFile));
                l.push(line(Icon::Paste, "Paste", "Ctrl+V", Act::Paste));
                l.push(None);
                l.push(line(Icon::Terminal, "Terminal here", "", Act::Terminal));
                l.push(line(Icon::Plus, "Keep it at the side", "", Act::Pin));
                l.push(line(Icon::Copy, "Copy its path", "", Act::CopyPath));
            }
            l.push(None);
            if !self.back.is_empty() {
                l.push(line(
                    Icon::Rotate,
                    "Take the last thing back",
                    "Ctrl+Z",
                    Act::Undo,
                ));
            }
            l.push(line(Icon::Fit, "Choose all", "Ctrl+A", Act::All));
            let text = match self.view.hidden {
                true => "Do not show hidden files",
                false => "Show hidden files",
            };
            l.push(line(Icon::Search, text, "Ctrl+H", Act::Hidden));
            return Menu::new(at, l);
        }
        if gone {
            l.push(line(Icon::Rotate, "Put it back", "", Act::Restore));
            l.push(line(Icon::Trash, "Delete for good", "Del", Act::Erase));
            return Menu::new(at, l);
        }
        l.push(line(Icon::Forward, "Open", "Enter", Act::Open));
        if list.iter().any(|p| p.is_dir()) {
            l.push(line(Icon::Plus, "Open in a new tab", "", Act::OpenTab));
        }
        if let [one] = &list[..] {
            for (name, command) in crate::open::choices(one).into_iter().take(5) {
                let text = format!("Open with {name}");
                l.push(line(Icon::Forward, &text, "", Act::With(command)));
            }
        }
        if p.searched().is_some() {
            l.push(line(Icon::Folder, "Show in its folder", "", Act::Show));
        }
        l.push(None);
        l.push(line(Icon::Cut, "Cut", "Ctrl+X", Act::Cut));
        l.push(line(Icon::Copy, "Copy", "Ctrl+C", Act::Copy));
        l.push(line(Icon::Copy, "Copy the path", "", Act::CopyPath));
        if self.tabs[self.tab].panes.len() == 2 {
            l.push(line(
                Icon::Split,
                "Copy to the other side",
                "",
                Act::Across(false),
            ));
            l.push(line(
                Icon::Split,
                "Move to the other side",
                "",
                Act::Across(true),
            ));
        }
        l.push(None);
        if list.len() == 1 {
            l.push(line(Icon::Edit, "Rename", "F2", Act::Rename));
        }
        let packed = |p: &PathBuf| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            !p.is_dir() && crate::archive::stem(&name).is_some()
        };
        if list.iter().all(packed) {
            l.push(line(Icon::Archive, "Unpack here", "", Act::Unpack));
        } else if p.searched().is_none() {
            l.push(line(Icon::Archive, "Pack into a .zip", "", Act::Pack));
        }
        if list.iter().all(|p| p.is_dir()) {
            l.push(line(Icon::Plus, "Keep it at the side", "", Act::Pin));
        }
        l.push(None);
        l.push(line(Icon::Trash, "Move to the trash", "Del", Act::Delete));
        if !list.iter().all(|p| ops::same_disk(p, &crate::ui::home())) {
            // (Moving large files from a stick to the trash takes long.)
            l.push(line(
                Icon::Trash,
                "Delete for good",
                "Shift+Del",
                Act::Erase,
            ));
        }
        if !self.view.preview {
            l.push(line(Icon::Info, "What is this?", "Space", Act::Preview));
        }
        Menu::new(at, l)
    }
}
