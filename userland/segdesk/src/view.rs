//! segview: the image viewer. Shows a picture and, with the arrow keys,
//! the others in its folder.
//!
//!     segview FILE

use crate::gfx::Rect;
use crate::icons::Icon;
use crate::image::{self, Image};
use crate::ui::{self, App, Look, Ui, code};
use std::path::PathBuf;

const BAR: i32 = 46;

struct View {
    file: PathBuf,
    others: Vec<PathBuf>,
    image: Option<Image>,
    problem: String,
    /// The picture as last drawn: at this size.
    shown: Option<Image>,
    /// Percent; None fits it to the window.
    zoom: Option<i32>,
    off: (i32, i32),
    grab: Option<(i32, i32)>,
}

pub fn main(args: &[String]) {
    let mut v = View {
        file: PathBuf::new(),
        others: Vec::new(),
        image: None,
        problem: String::new(),
        shown: None,
        zoom: None,
        off: (0, 0),
        grab: None,
    };
    let file = args.get(1).filter(|a| !a.starts_with("--"));
    let file = file.map_or_else(|| ui::home().join("Pictures"), PathBuf::from);
    let file = file.canonicalize().unwrap_or(file);
    let dir = if file.is_dir() {
        file.clone()
    } else {
        file.parent().map(PathBuf::from).unwrap_or_default()
    };
    let list = std::fs::read_dir(&dir).into_iter().flatten().flatten();
    v.others = list
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            crate::files::kind(&name) == Icon::Image
        })
        .collect();
    v.others.sort();
    let first = if file.is_dir() {
        v.others.first().cloned()
    } else {
        Some(file)
    };
    match first {
        Some(f) => v.open(f),
        None => v.problem = format!("There are no pictures in {}", dir.display()),
    }
    ui::run("segview", args, 860, 600, &mut v);
}

impl View {
    fn open(&mut self, f: PathBuf) {
        (self.shown, self.zoom, self.off) = (None, None, (0, 0));
        self.problem.clear();
        self.image = match std::fs::read(&f) {
            Ok(d) => {
                let i = image::read(&d);
                if i.is_none() {
                    self.problem = "This picture cannot be shown".into();
                }
                i
            }
            Err(e) => {
                self.problem = e.to_string();
                None
            }
        };
        self.file = f;
    }

    fn step(&mut self, by: isize) {
        let n = self.others.len() as isize;
        if n > 0 {
            let i = self.others.iter().position(|p| *p == self.file);
            let i = i.map_or(0, |i| (i as isize + by).rem_euclid(n));
            self.open(self.others[i as usize].clone());
        }
    }

    fn turn(&mut self) {
        if let Some(i) = &mut self.image {
            let (w, h) = (i.h, i.w);
            let px = (0..w * h)
                .map(|k| i.px[((i.h - 1 - k % w) * i.w + k / w) as usize])
                .collect();
            *i = Image { w, h, px };
            self.shown = None;
        }
    }
}

impl App for View {
    fn frame(&mut self, ui: &mut Ui) {
        let name = self.file.file_name().unwrap_or_default().to_string_lossy();
        ui.title = if name.is_empty() {
            "Image Viewer".into()
        } else {
            format!("{name} - Image Viewer")
        };
        let t = ui.t;
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        ui.fill(Rect::new(0, 0, ui.w, BAR), ui.side());
        let area = Rect::new(0, BAR, ui.w, ui.h - BAR);
        let (iw, ih) = self.image.as_ref().map_or((1, 1), |i| (i.w, i.h));
        let fit = (area.w * 100 / iw).min(area.h * 100 / ih).clamp(1, 100);
        let has = self.image.is_some();
        let b = |i: i32| Rect::new(10 + 34 * i, 8, 30, 30);
        let many = self.others.len() > 1;
        if ui.icon_button(b(0), Icon::Back, Look::Flat, many) || ui.pressed(code::LEFT) {
            self.step(-1);
        }
        if ui.icon_button(b(1), Icon::Forward, Look::Flat, many) || ui.pressed(code::RIGHT) {
            self.step(1);
        }
        let at = self.zoom.unwrap_or(fit);
        let mut to = None;
        let wheel = if ui.over(area) { ui.wheel } else { 0 };
        let typed = |ui: &mut Ui, s: &[char]| ui.key(|k| k.ch.is_some_and(|c| s.contains(&c)));
        if ui.icon_button(b(3), Icon::Minus, Look::Flat, has)
            || wheel > 0
            || typed(ui, &['-']).is_some()
        {
            to = Some((at * 4 / 5).max(5));
        }
        if ui.icon_button(b(4), Icon::Plus, Look::Flat, has)
            || wheel < 0
            || typed(ui, &['+', '=']).is_some()
        {
            to = Some((at * 5 / 4 + 1).min(800));
        }
        if ui.icon_button(b(5), Icon::Fit, Look::Flat, has) || typed(ui, &['0']).is_some() {
            (self.zoom, self.off, self.shown) = (None, (0, 0), None);
        }
        if ui.icon_button(b(6), Icon::Rotate, Look::Flat, has) || typed(ui, &['r']).is_some() {
            self.turn();
        }
        if let Some(z) = to.filter(|_| has) {
            let k = |v: i32| v * z / at.max(1);
            self.off = (k(self.off.0), k(self.off.1));
            self.zoom = Some(z);
            self.shown = None;
        }
        // Hold the picture to move it.
        if ui.clicked(area) {
            self.grab = Some((ui.mx - self.off.0, ui.my - self.off.1));
        }
        if let Some(g) = self.grab
            && ui.down
            && ui.mx >= 0
        {
            self.off = (ui.mx - g.0, ui.my - g.1);
        } else {
            self.grab = None;
        }
        if has {
            let s = format!("{iw} x {ih}, {at}%");
            ui.label_right(Rect::new(250, 0, ui.w - 262, BAR), 12, &s, t.dim);
        }
        let Some(img) = &self.image else {
            ui.label_centre(area, 13, &self.problem, t.dim);
            return;
        };
        let z = self.zoom.unwrap_or(fit);
        let (w, h) = ((iw * z / 100).max(1), (ih * z / 100).max(1));
        let room = |o: i32, size: i32, all: i32| {
            let most = ((size - all) / 2).max(0);
            o.clamp(-most, most)
        };
        self.off = (room(self.off.0, w, area.w), room(self.off.1, h, area.h));
        let x = area.x + (area.w - w) / 2 + self.off.0;
        let y = area.y + (area.h - h) / 2 + self.off.1;
        ui.clip = area;
        if z > 100 {
            // Only what is seen, pixel by pixel.
            let c = ui.canvas();
            for py in y.max(area.y)..(y + h).min(area.y + area.h) {
                for px in x.max(0)..(x + w).min(area.w) {
                    let (sx, sy) = ((px - x) * 100 / z, (py - y) * 100 / z);
                    let v = img.px[(sy.min(ih - 1) * iw + sx.min(iw - 1)) as usize];
                    let d = &mut c.px[(py * area.w + px) as usize];
                    *d = crate::gfx::over(*d, v);
                }
            }
        } else {
            if self.shown.as_ref().is_none_or(|s| (s.w, s.h) != (w, h)) {
                self.shown = Some(image::scale(img, w, h));
            }
            if let Some(s) = &self.shown {
                ui.canvas().blit(&s.px, w, h, w, x, y, false);
            }
        }
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
    }
}
