//! How the shell's surfaces look, and what a click on their parts does.

use super::{ACTIVE, Bar, CALLS, Kind, Leave, MINIMIZED, Popup, Task, shot, tray};
use crate::gfx::{Rect, dev, lerp, rgb, rgba};
use crate::icons::Icon;
use crate::image::Image;
use crate::knobs::Do;
use crate::look;
use crate::ui::{Look, Ui, code};
use crate::{shell, theme};

/// A notification's size.
pub const NOTE: (i32, i32) = (350, 76);
/// The menu's field, which has the keyboard.
pub const FIND: u32 = 7;

const TASK: i32 = 46;
const MENU: (i32, i32) = (620, 560);
const COLUMNS: i32 = 5;
const CELL: (i32, i32) = (116, 96);
const QUICK: i32 = 372;

/// A box over the windows, with a soft shadow.
fn sheet(ui: &mut Ui, r: Rect) {
    let t = ui.t;
    let mut c = ui.canvas();
    c.shadow(r, 10, 60);
    c.round_rect(r.grow(1), 11, rgba(t.text, 40));
    c.round_rect(r, 10, rgb(t.menu));
}

/// A picture as large as `size` at most, around this point.
fn image(ui: &mut Ui, i: &Image, cx: i32, cy: i32, size: i32) {
    let (size, most) = (dev(size, ui.k), i.w.max(i.h).max(1));
    let smaller =
        (most != size).then(|| crate::image::scale(i, i.w * size / most, i.h * size / most));
    let i = smaller.as_ref().unwrap_or(i);
    let own = |v: i32| (v as f32 / ui.k).round() as i32;
    let (x, y) = (cx - own(i.w) / 2, cy - own(i.h) / 2);
    ui.canvas().blit(&i.px, i.w, i.h, i.w, x, y, false);
}

/// Days from 1970 on of a day, and which day of the week the month begins
/// with (0 is Monday), and how long it is.
fn month(year: i64, month: i64) -> (i64, i64) {
    let days = |y: i64, m: i64| {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * ((m + 9) % 12) + 2) / 5;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    };
    let first = days(year, month);
    let next = match month {
        12 => days(year + 1, 1),
        m => days(year, m + 1),
    };
    ((first + 3).rem_euclid(7), next - first)
}

/// Today: the year, month and day, here.
fn today() -> (i64, i64, i64) {
    let secs = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |d| d.as_secs() as i64);
    let mut left = (secs + theme::offset() * 60).div_euclid(86_400);
    let mut y = 1970;
    let long = |y: i64| 365 + (y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)) as i64;
    while left >= long(y) {
        left -= long(y);
        y += 1;
    }
    let mut m = 1;
    while left >= month(y, m).1 {
        left -= month(y, m).1;
        m += 1;
    }
    (y, m, left + 1)
}

impl Bar {
    /// A program's picture, that of its window, or a letter until one is there.
    fn app_icon(&self, ui: &mut Ui, app: Option<usize>, id: &str, cx: i32, cy: i32, size: i32) {
        let a = app.and_then(|a| self.apps.get(a));
        let get = |name: &str| self.pictures.get(name, dev(size, ui.k));
        let of_window = || {
            let mine = |w: &&super::Win| match app {
                Some(_) => crate::apps::of_window(&self.apps, &w.app) == app,
                None => w.app == id,
            };
            let mut all = self.windows.iter().filter(mine);
            all.find_map(|w| w.own.lock().unwrap().clone().or_else(|| get(&w.icon)))
        };
        let found = match a {
            Some(a) => get(&a.icon).or_else(of_window),
            None => of_window().or_else(|| get(&crate::apps::icon_of_id(id))),
        };
        match found {
            Some(i) => image(ui, &i, cx, cy, size),
            None => {
                let t = ui.t;
                let mut f = std::mem::replace(&mut ui.bold, crate::font::Font::pixel(false));
                let name = a.map_or(id, |a| &a.name);
                look::icon(&mut ui.canvas(), t, &mut f, cx, cy, size, name);
                ui.bold = f;
            }
        }
    }

    // ---- the taskbar ----

    pub(super) fn panel(&mut self, ui: &mut Ui) {
        let (t, w, h) = (ui.t, ui.w, ui.h);
        let all = Rect::new(0, 0, w, h);
        ui.fill(all, t.panel);
        ui.canvas().fill(Rect::new(0, 0, w, 1), rgba(t.text, 30));
        let menu = matches!(self.popup, Some(Popup::Menu { .. }));
        let r = Rect::new(4, 4, 44, h - 8);
        if ui.row(r, menu) {
            match menu {
                true => self.close(),
                false => self.open_menu(),
            }
        }
        look::mark(&mut ui.canvas(), t, r.x + r.w / 2, r.y + r.h / 2, t.panel);
        let left = self.corner(ui);
        let mut x = 54;
        for k in self.tasks() {
            if x + TASK > left {
                break;
            }
            self.task(ui, &k, x);
            x += TASK + 2;
        }
        // (A click beside everything closes what is open.)
        if ui.click > 0 && ui.mx > x && ui.mx < left && self.popup.is_some() {
            self.close();
        }
    }

    fn task(&mut self, ui: &mut Ui, k: &Task, x: i32) {
        let t = ui.t;
        let r = Rect::new(x, 4, TASK, ui.h - 8);
        let state = k.windows.iter().fold(0, |s, &i| {
            let w = self.windows[i].state;
            s | w & (ACTIVE | CALLS) | (!w & MINIMIZED)
        });
        let active = state & ACTIVE != 0;
        if active {
            ui.canvas().round_rect(r, 6, rgba(t.accent, 60));
        }
        let hit = ui.row(r, false);
        self.app_icon(ui, k.app, &k.id, x + TASK / 2, ui.h / 2 - 1, 28);
        if !k.windows.is_empty() {
            let wide = if active { 24 } else { 10 };
            let ink = if state & CALLS != 0 {
                t.close
            } else {
                t.accent
            };
            let ink = if active || state & CALLS != 0 {
                ink
            } else {
                t.dim
            };
            let line = Rect::new(x + (TASK - wide) / 2, ui.h - 7, wide, 3);
            ui.canvas().round_rect(line, 1, rgb(ink));
        }
        if hit {
            self.close_other();
            self.click_task(k, x);
        } else if ui.over(r) && ui.rclick {
            self.close_other();
            let id = k.id.clone();
            self.open(Popup::Task { id, x, all: true });
        } else if ui.over(r) && self.middle {
            if let Some(a) = k.app {
                self.start_app(a);
            }
        } else if ui.over(r) && ui.wheel != 0 && k.windows.len() > 1 {
            let at = k
                .windows
                .iter()
                .position(|&i| self.windows[i].state & ACTIVE != 0);
            let n = k.windows.len() as i32;
            let next = (at.map_or(0, |a| a as i32 + ui.wheel.signum())).rem_euclid(n);
            self.raise(k.windows[next as usize]);
        }
    }

    fn close_other(&mut self) {
        if self.popup.is_some() {
            self.close();
        }
    }

    /// The right end: the tray, what is on, the clock. Returns where it
    /// begins.
    fn corner(&mut self, ui: &mut Ui) -> i32 {
        let (t, h) = (ui.t, ui.h);
        let mid = h / 2;
        // Shows the windows, or what is under them.
        let r = Rect::new(ui.w - 10, 0, 10, h);
        if ui.over(r) {
            ui.canvas().fill(r, rgba(t.text, 40));
        }
        ui.canvas()
            .fill(Rect::new(r.x, 10, 1, h - 20), rgba(t.text, 50));
        if ui.clicked(r) && self.ids.windows != 0 {
            use crate::wire::Event;
            let on = !self.show_desktop as u32;
            self.wl.send(Event::new(self.ids.windows, 0).u32(on));
        }
        let (hour, minute, day) = shell::clock();
        let time = format!("{hour:02}:{minute:02}");
        let wide = ui.font.width(&day, 11).max(ui.bold.width(&time, 14)) + 20;
        let mut x = r.x - wide - 2;
        let open = matches!(self.popup, Some(Popup::Calendar(_)));
        let r = Rect::new(x, 4, wide, h - 8);
        if ui.row(r, open) {
            self.close_other();
            if !open {
                self.open(Popup::Calendar(0));
            }
        }
        let (a, b) = (ui.bold.width(&time, 14), ui.font.width(&day, 11));
        ui.strong(
            Rect::new(x + (wide - a) / 2, 6, a + 2, 17),
            14,
            &time,
            t.text,
        );
        ui.label(
            Rect::new(x + (wide - b) / 2, 23, b + 2, 14),
            11,
            &day,
            t.dim,
        );

        // What is on: one button for the quick settings.
        let k = self.knobs.now();
        let mut signs = Vec::new();
        if self.notes.quiet() {
            signs.push((Icon::Moon, t.text));
        }
        match (&k.ssid, k.cable, k.wifi) {
            (Some(_), _, _) => signs.push((Icon::Wifi, t.text)),
            (_, true, _) => signs.push((Icon::Network, t.text)),
            (_, _, Some(_)) => signs.push((Icon::Wifi, lerp(t.panel, t.text, 90) & 0xff_ffff)),
            _ => {}
        }
        if k.bluetooth == Some(true) {
            signs.push((Icon::Bluetooth, t.text));
        }
        signs.push(match k.muted || k.volume.is_none() {
            true => (Icon::Muted, t.dim),
            false => (Icon::Sound, t.text),
        });
        let charge = self.battery.now().map(|c| {
            let sign = if c.charging { "+" } else { "" };
            (
                format!("{}%{sign}", c.percent),
                c.percent <= 15 && !c.charging,
            )
        });
        let text = charge.as_ref().map_or(0, |c| ui.font.width(&c.0, 12) + 6);
        let wide = signs.len() as i32 * 24 + text + 12;
        x -= wide + 2;
        let open = matches!(self.popup, Some(Popup::Quick));
        let r = Rect::new(x, 4, wide, h - 8);
        if ui.row(r, open) {
            self.close_other();
            if !open {
                self.knobs.go(Do::Look);
                self.open(Popup::Quick);
            }
        } else if ui.over(r) && ui.wheel != 0 {
            self.told(if ui.wheel < 0 { "up" } else { "down" });
        }
        let mut at = x + 18;
        for (i, ink) in signs {
            ui.icon(i, at, mid, 16, ink);
            at += 24;
        }
        if let Some((c, low)) = charge {
            let ink = if low { t.close } else { t.text };
            ui.label(Rect::new(at - 8, 0, text, h), 12, &c, ink);
        }
        if let Some(l) = self.tray.layout() {
            x -= 34;
            let r = Rect::new(x, 4, 32, h - 8);
            if ui.row(r, false) {
                self.tray.next_layout();
            }
            ui.label_centre(r, 12, &l.to_uppercase(), t.text);
        }
        for item in self.tray.items().into_iter().rev().take(12) {
            x -= 32;
            let r = Rect::new(x, 4, 30, h - 8);
            let open = matches!(&self.popup, Some(Popup::Tray { item: i, .. }) if i.service == item.service);
            let hit = ui.row(r, open);
            let drawn = match &item.picture {
                Some([p, fine]) => Some(if ui.k > 1.0 { fine } else { p }.clone()),
                None => self.pictures.get(&item.icon, dev(tray::SIZE, ui.k)),
            };
            match drawn {
                Some(p) => image(ui, &p, x + 15, mid, tray::SIZE),
                None => self.app_icon(ui, None, &item.title, x + 15, mid, tray::SIZE),
            }
            let menu = ui.over(r) && ui.rclick || hit && item.only_menu;
            if menu && !item.menu.is_empty() {
                self.close_other();
                if !open {
                    self.tray.ask_menu(&item);
                    let into = Vec::new();
                    self.open(Popup::Tray { item, x, into });
                }
            } else if hit || menu {
                self.close_other();
                // (The taskbar is at the bottom of a screen.)
                let wall = |p: &&super::Pane| matches!(p.kind, Kind::Wall(_));
                let up = self.panes.iter().find(wall).map_or(0, |p| p.h - ui.h);
                self.tray.click(&item, ui.mx, up + ui.my, menu);
            }
        }
        if self.update_there() {
            x -= 34;
            let r = Rect::new(x, 4, 32, h - 8);
            ui.canvas().round_rect(r, 6, rgb(t.accent));
            ui.icon(Icon::Update, x + 16, mid, 18, t.on_accent());
            if ui.clicked(r) {
                super::start(crate::news::UPDATE);
            }
        }
        x - 6
    }

    // ---- what is open over the windows ----

    pub(super) fn popup(&mut self, ui: &mut Ui) {
        let Some(mut p) = self.popup.take() else {
            return;
        };
        // (Where it is, and whether it stays.)
        let (r, stays) = match &mut p {
            Popup::Menu { find, at, off } => self.menu(ui, find, at, off),
            Popup::Quick => self.quick(ui),
            Popup::Calendar(away) => (self.calendar(ui, away), true),
            Popup::Task { id, x, all } => self.task_menu(ui, id, *x, *all),
            Popup::Tray { item, x, into } => self.tray_menu(ui, item, *x, into),
            Popup::Shot { of, from } => (Rect::new(0, 0, ui.w, ui.h), self.cut(ui, of, from)),
        };
        let beside = (ui.click > 0 || ui.rclick) && !ui.over(r);
        if !stays || beside || ui.pressed(code::ESC) {
            self.close();
        } else if self.popup.is_none() {
            self.popup = Some(p);
        }
    }

    fn menu(
        &mut self,
        ui: &mut Ui,
        find: &mut crate::ui::Field,
        at: &mut usize,
        off: &mut i32,
    ) -> (Rect, bool) {
        let t = ui.t;
        let (w, h) = (MENU.0.min(ui.w - 16), MENU.1.min(ui.h - 16));
        let r = Rect::new(8, ui.h - h - 8, w, h);
        sheet(ui, r);
        let mut stays = true;
        let columns = COLUMNS.min((w - 24) / CELL.0).max(1);
        let list = Rect::new(r.x + 16, r.y + 66, columns * CELL.0, h - 66 - 60);
        // The arrows are for the list, the rest is typed.
        let before = find.text.clone();
        let mut go = 0i32;
        for (key, by) in [
            (code::DOWN, columns),
            (code::UP, -columns),
            (code::RIGHT, 1),
            (code::LEFT, -1),
            (code::TAB, 1),
        ] {
            if ui.pressed(key) {
                go = by;
            }
        }
        ui.focus = FIND;
        let field = Rect::new(r.x + 16, r.y + 16, w - 32, 36);
        let enter = ui.field(FIND, field, find, "Search programs");
        if find.text != before {
            (*at, *off) = (0, 0);
        }
        let all = self.found(&find.text);
        *at = (*at as i32 + go).clamp(0, (all.len() as i32 - 1).max(0)) as usize;
        let rows = (all.len() as i32 + columns - 1) / columns;
        let high = rows * CELL.1;
        if go != 0 {
            let y = *at as i32 / columns * CELL.1;
            *off = (*off).clamp((y + CELL.1 - list.h).max(0).min(y), y);
        }
        if ui.over(list) && ui.wheel != 0 {
            *off += ui.wheel * 48;
        }
        let bar = Rect::new(r.x + w - 16, list.y, 10, list.h);
        ui.scroll(70, bar, high, off);
        *off = (*off).clamp(0, (high - list.h).max(0));
        let mut start = enter.then_some(*at);
        ui.clip = list;
        for (n, &app) in all.iter().enumerate() {
            let (cx, cy) = (n as i32 % columns, n as i32 / columns);
            let c = Rect::new(
                list.x + cx * CELL.0 + 2,
                list.y + cy * CELL.1 - *off + 2,
                CELL.0 - 4,
                CELL.1 - 4,
            );
            if c.y > list.y + list.h || c.y + c.h < list.y {
                continue;
            }
            let chosen = n == *at && !find.text.is_empty() || go != 0 && n == *at;
            if ui.row(c, chosen) && ui.over(list) {
                start = Some(n);
            }
            if ui.over(c) && ui.over(list) && ui.rclick {
                let id = self.apps[app].id.clone();
                self.pin(&id);
            }
            self.app_icon(ui, Some(app), "", c.x + c.w / 2, c.y + 32, 44);
            let name = self.apps[app].name.clone();
            let text = Rect::new(c.x + 4, c.y + 62, c.w - 8, 20);
            ui.label_centre(text, 12, &name, t.text);
            if self.pins.contains(&self.apps[app].id) {
                ui.canvas().circle(
                    c.x as f32 + c.w as f32 - 10.0,
                    c.y as f32 + 10.0,
                    3.0,
                    rgb(t.accent),
                );
            }
        }
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
        if all.is_empty() {
            ui.label_centre(list, 14, "Nothing is called that", t.dim);
        }
        if let Some(&app) = start.and_then(|n| all.get(n)) {
            self.start_app(app);
            stays = false;
        }
        // The foot: who this is, and the ways out.
        let y = r.y + h - 50;
        ui.canvas()
            .fill(Rect::new(r.x, y - 2, w, 1), rgba(t.text, 30));
        let user = std::env::var("USER").unwrap_or_default();
        ui.icon(Icon::User, r.x + 28, y + 23, 18, t.accent);
        ui.strong(Rect::new(r.x + 46, y + 4, 110, 38), 13, &user, t.text);
        let mut x = r.x + w - 12;
        let ways = [
            (Icon::Power, "Shut down"),
            (Icon::Reload, "Restart"),
            (Icon::Leave, "Log out"),
            (Icon::Moon, "Sleep"),
            (Icon::Lock, "Lock"),
        ];
        for (n, (icon, name)) in ways.into_iter().enumerate() {
            let wide = ui.font.width(name, 12) + 36;
            x -= wide;
            let b = Rect::new(x, y + 7, wide - 4, 32);
            let hit = ui.row(b, false);
            ui.icon(icon, x + 15, y + 23, 15, t.text);
            ui.label(Rect::new(x + 27, b.y, wide, b.h), 12, name, t.text);
            if hit {
                stays = false;
                match n {
                    0 => self.leave(Leave::Off),
                    1 => self.leave(Leave::Restart),
                    2 => self.leave(Leave::Out),
                    3 => super::start("loginctl suspend"),
                    _ => self.lock(),
                }
            }
        }
        (r, stays)
    }

    /// The programs that what is typed finds, the best first.
    fn found(&self, text: &str) -> Vec<usize> {
        let text = text.trim().to_lowercase();
        let mut all: Vec<(u32, usize)> = self
            .apps
            .iter()
            .enumerate()
            .filter_map(|(i, a)| Some((rank(&text, &a.name, &a.words, &a.comment)?, i)))
            .collect();
        all.sort();
        all.into_iter().map(|a| a.1).collect()
    }

    fn quick(&mut self, ui: &mut Ui) -> (Rect, bool) {
        let t = ui.t;
        let k = self.knobs.now();
        let notes = self.notes.all();
        let bars = [k.volume.is_some(), k.mic.is_some(), k.light.is_some()];
        let bars = bars.iter().filter(|b| **b).count() as i32;
        let listed = (notes.len() as i32).min((ui.h - 420).max(76) / 66);
        let h = (184 + bars * 44 + 44 + listed.max(1) * 66 + 8).min(ui.h - 16);
        let r = Rect::new(ui.w - QUICK - 8, ui.h - h - 8, QUICK, h);
        sheet(ui, r);
        let mut stays = true;
        let wifi = k
            .ssid
            .clone()
            .unwrap_or(if k.cable { "Cable" } else { "Wi-Fi" }.into());
        let net = match k.ssid.is_none() && k.cable {
            true => Icon::Network,
            false => Icon::Wifi,
        };
        let tiles = [
            (net, wifi, k.wifi.unwrap_or(k.cable)),
            (
                Icon::Bluetooth,
                "Bluetooth".into(),
                k.bluetooth == Some(true),
            ),
            (Icon::Moon, "Quiet".to_string(), self.notes.quiet()),
            (
                Icon::Sun,
                if t.light { "Light" } else { "Dark" }.into(),
                t.light,
            ),
            (Icon::Camera, "Screenshot".into(), false),
            (Icon::Settings, "Settings".into(), false),
        ];
        for (n, (icon, name, on)) in tiles.into_iter().enumerate() {
            let n = n as i32;
            let b = Rect::new(r.x + 14 + n % 3 * 116, r.y + 14 + n / 3 * 80, 110, 72);
            let face = if on { t.accent } else { t.select };
            let face = if ui.over(b) {
                lerp(face, t.text, 24)
            } else {
                face
            };
            let ink = if on { t.on_accent() } else { t.text };
            ui.canvas().round_rect(b, 9, rgb(face & 0xff_ffff));
            ui.icon(icon, b.x + b.w / 2, b.y + 25, 20, ink);
            ui.label_centre(Rect::new(b.x + 6, b.y + 44, b.w - 12, 18), 12, &name, ink);
            // (A right click is for more of it.)
            if ui.over(b) && ui.rclick && n < 2 {
                let page = ["network", "bluetooth"][n as usize];
                super::start(&format!("segsettings --page {page}"));
                stays = false;
            }
            if !ui.clicked(b) {
                continue;
            }
            match n {
                0 if k.wifi == Some(true) && k.ssid.is_none() => {
                    super::start("segsettings --page network");
                    stays = false;
                }
                0 => self.knobs.go(Do::Wifi(!on)),
                1 if k.bluetooth.is_some() => self.knobs.go(Do::Bluetooth(!on)),
                2 => self.notes.set_quiet(!on),
                3 => {
                    if let Err(e) = theme::save_light(!t.light) {
                        eprintln!("segbar: {e}");
                    }
                    std::thread::spawn(|| theme::tell(theme::saved()));
                }
                4 => {
                    // (When this is away.)
                    super::start("sh -c 'sleep 0.4; exec segshot'");
                    stays = false;
                }
                5 => {
                    super::start("sh -c 'systemsettings || segsettings'");
                    stays = false;
                }
                _ => {}
            }
        }
        let mut y = r.y + 182;
        let mut bar = |ui: &mut Ui, id: u32, icon, dead: bool, v: Option<f32>| {
            let mut v = v?;
            let i = Rect::new(r.x + 14, y, 36, 36);
            let sign = ui.row(i, false);
            let ink = if dead { t.dim } else { t.text };
            ui.icon(icon, i.x + 18, i.y + 18, 18, ink);
            let moved = ui.slider(id, Rect::new(r.x + 62, y, QUICK - 130, 36), &mut v);
            let text = format!("{:.0}%", v * 100.0);
            ui.label_right(Rect::new(r.x + QUICK - 60, y, 44, 36), 12, &text, ink);
            y += 44;
            Some((moved.then_some(v), sign))
        };
        let icon = if k.muted { Icon::Muted } else { Icon::Sound };
        if let Some((v, sign)) = bar(ui, 21, icon, k.muted, k.volume) {
            v.into_iter().for_each(|v| self.knobs.go(Do::Volume(v)));
            sign.then(|| self.knobs.go(Do::Muted(!k.muted)));
        }
        let icon = if k.mic_off { Icon::MicOff } else { Icon::Mic };
        if let Some((v, sign)) = bar(ui, 22, icon, k.mic_off, k.mic) {
            v.into_iter().for_each(|v| self.knobs.go(Do::Mic(v)));
            sign.then(|| self.knobs.go(Do::MicOff(!k.mic_off)));
        }
        if let Some((Some(v), _)) = bar(ui, 23, Icon::Sun, false, k.light) {
            self.knobs.go(Do::Light(v));
        }
        let head = Rect::new(r.x + 16, y + 6, 200, 28);
        ui.strong(head, 13, "Notifications", t.text);
        let clear = Rect::new(r.x + QUICK - 84, y + 6, 70, 28);
        if !notes.is_empty() && ui.button(clear, "Clear", Look::Flat) {
            self.notes.clear();
        }
        y += 40;
        if notes.is_empty() {
            let line = Rect::new(r.x, y, QUICK, 50);
            ui.label_centre(line, 12, "Nothing new", t.dim);
        }
        for n in notes.iter().take(listed as usize) {
            let b = Rect::new(r.x + 12, y, QUICK - 24, 60);
            self.one_note(ui, b, n);
            y += 66;
        }
        (r, stays)
    }

    fn one_note(&mut self, ui: &mut Ui, r: Rect, n: &crate::notes::Note) {
        let t = ui.t;
        let face = if ui.over(r) { t.select } else { t.content };
        ui.canvas().round_rect(r, 8, rgb(face));
        let app = crate::apps::of_window(&self.apps, &n.icon)
            .or_else(|| self.apps.iter().position(|a| a.name == n.app));
        match app {
            Some(_) => self.app_icon(ui, app, "", r.x + 28, r.y + r.h / 2, 32),
            None => match self.pictures.get(&n.icon, dev(32, ui.k)) {
                Some(p) => image(ui, &p, r.x + 28, r.y + r.h / 2, 32),
                None => ui.icon(Icon::Bell, r.x + 28, r.y + r.h / 2, 22, t.accent),
            },
        }
        let w = r.w - 54 - 36;
        let top = r.y + r.h / 2 - 20;
        ui.strong(Rect::new(r.x + 54, top, w, 20), 13, &n.title, t.text);
        ui.label(Rect::new(r.x + 54, top + 20, w, 18), 12, &n.text, t.dim);
        let x = Rect::new(r.x + r.w - 32, r.y + 8, 24, 24);
        let gone = ui.row(x, false);
        let (cx, cy) = (x.x as f32 + 12.0, x.y as f32 + 12.0);
        let ink = rgb(t.dim);
        let mut c = ui.canvas();
        c.line(cx - 4.0, cy - 4.0, cx + 4.0, cy + 4.0, 1.6, ink);
        c.line(cx - 4.0, cy + 4.0, cx + 4.0, cy - 4.0, 1.6, ink);
        if gone {
            self.notes.dismiss(n.id);
        } else if ui.clicked(r) {
            self.notes.click(n.id);
        }
    }

    pub(super) fn notes(&mut self, ui: &mut Ui) {
        let up: Vec<_> = self
            .notes
            .all()
            .into_iter()
            .filter(|n| n.up)
            .take(4)
            .collect();
        let n = up.len();
        let mut y = ui.h - 4 - NOTE.1 - 6;
        for n in up {
            let r = Rect::new(12, y, NOTE.0, NOTE.1);
            sheet(ui, r);
            self.one_note(ui, r, &n);
            y -= NOTE.1 + 10;
        }
        if ui.click > 0 && self.notes.all().iter().filter(|n| n.up).count() != n {
            // (Drawn again as large as it is now.)
            self.again();
        }
    }

    pub(super) fn sign(&mut self, ui: &mut Ui) {
        let t = ui.t;
        sheet(ui, Rect::new(10, 6, ui.w - 20, 40));
        let k = self.knobs.now();
        let v = if k.muted {
            0.0
        } else {
            k.volume.unwrap_or(0.0)
        };
        let icon = if v == 0.0 { Icon::Muted } else { Icon::Sound };
        ui.icon(icon, 34, 26, 18, t.text);
        ui.meter(Rect::new(56, 23, ui.w - 116, 6), v.min(0.9));
        let text = format!("{:.0}%", v * 100.0);
        ui.label_right(Rect::new(ui.w - 56, 6, 38, 40), 12, &text, t.text);
    }

    fn calendar(&mut self, ui: &mut Ui, away: &mut i32) -> Rect {
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let t = ui.t;
        let r = Rect::new(ui.w - 308, ui.h - 338, 300, 330);
        sheet(ui, r);
        if ui.over(r) && ui.wheel != 0 {
            *away += ui.wheel.signum();
        }
        for (x, icon, by) in [(r.x + 214, Icon::Back, -1), (r.x + 252, Icon::Forward, 1)] {
            if ui.icon_button(Rect::new(x, r.y + 14, 32, 30), icon, Look::Flat, true) {
                *away += by;
            }
        }
        let (year, m, day) = today();
        let n = year * 12 + m - 1 + *away as i64;
        let (y, m) = (n.div_euclid(12), n.rem_euclid(12) + 1);
        let title = format!("{} {y}", MONTHS[(m - 1) as usize]);
        if ui.clicked(Rect::new(r.x, r.y, 200, 50)) {
            *away = 0;
        }
        ui.strong(Rect::new(r.x + 18, r.y + 14, 190, 30), 15, &title, t.text);
        let cell = |n: i64, row: i64| {
            Rect::new(r.x + 14 + n as i32 * 39, r.y + 56 + row as i32 * 37, 37, 34)
        };
        for (i, d) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
            .iter()
            .enumerate()
        {
            ui.label_centre(cell(i as i64, 0), 11, d, t.dim);
        }
        let (first, long) = month(y, m);
        for d in 1..=long {
            let at = first + d - 1;
            let c = cell(at % 7, at / 7 + 1);
            let now = *away == 0 && d == day;
            if now {
                ui.canvas().round_rect(c, 8, rgb(t.accent));
            }
            let ink = if now { t.on_accent() } else { t.text };
            ui.label_centre(c, 13, &d.to_string(), ink);
        }
        r
    }

    /// A list of lines to choose from, over the taskbar at `x`.
    fn lines(
        &self,
        ui: &mut Ui,
        x: i32,
        wide: i32,
        all: &[(String, Mark)],
    ) -> (Rect, Option<usize>) {
        let t = ui.t;
        let high = |m: &Mark| if *m == Mark::Rule { 9 } else { 32 };
        let h: i32 = all.iter().map(|l| high(&l.1)).sum::<i32>() + 12;
        let x = x.clamp(8, (ui.w - wide - 8).max(8));
        let r = Rect::new(x, (ui.h - h - 6).max(8), wide, h);
        sheet(ui, r);
        let mut y = r.y + 6;
        let mut hit = None;
        for (i, (text, mark)) in all.iter().enumerate() {
            let line = Rect::new(x + 6, y, wide - 12, high(mark));
            y += line.h;
            if *mark == Mark::Rule {
                let r = Rect::new(line.x + 4, line.y + 4, line.w - 8, 1);
                ui.canvas().fill(r, rgba(t.text, 40));
                continue;
            }
            let on = *mark != Mark::Dead;
            if on && ui.row(line, *mark == Mark::Chosen) {
                hit = Some(i);
            }
            let ink = if on { t.text } else { t.dim };
            ui.label(Rect::new(x + 32, line.y, wide - 60, line.h), 13, text, ink);
            match mark {
                Mark::Ticked => {
                    ui.canvas()
                        .circle(x as f32 + 19.0, line.y as f32 + 16.0, 4.0, rgb(t.accent))
                }
                Mark::More => ui.icon(Icon::Forward, x + wide - 20, line.y + 16, 12, t.dim),
                _ => {}
            }
        }
        (r, hit)
    }

    fn task_menu(&mut self, ui: &mut Ui, id: &str, x: i32, all: bool) -> (Rect, bool) {
        let none = Rect::new(0, 0, 0, 0);
        let Some(k) = self.tasks().into_iter().find(|t| t.id == id) else {
            return (none, false);
        };
        let mut lines: Vec<(String, Mark)> = k
            .windows
            .iter()
            .map(|&i| {
                let w = &self.windows[i];
                let on = w.state & ACTIVE != 0;
                (w.title.clone(), if on { Mark::Chosen } else { Mark::Plain })
            })
            .collect();
        let windows = lines.len();
        let mut more = Vec::new();
        if all {
            if windows > 0 {
                lines.push((String::new(), Mark::Rule));
                more.push(0);
            }
            if let Some(a) = k.app {
                let name = &self.apps[a].name;
                lines.push((format!("Open {name}"), Mark::Plain));
                more.push(1);
                let pinned = self.pins.iter().any(|p| p == id);
                let text = if pinned {
                    "Unpin from the taskbar"
                } else {
                    "Pin to the taskbar"
                };
                lines.push((text.into(), Mark::Plain));
                more.push(2);
            }
            if windows > 0 {
                let text = if windows > 1 { "Close all" } else { "Close" };
                lines.push((text.into(), Mark::Plain));
                more.push(3);
            }
        }
        let (r, hit) = self.lines(ui, x, 280, &lines);
        let Some(hit) = hit else {
            return (r, true);
        };
        match k.windows.get(hit) {
            Some(&w) => self.raise(w),
            None => match more[hit - windows] {
                1 => self.start_app(k.app.unwrap_or(usize::MAX)),
                2 => self.pin(id),
                _ => k.windows.iter().for_each(|&w| self.close_window(w)),
            },
        }
        (r, false)
    }

    fn tray_menu(
        &mut self,
        ui: &mut Ui,
        item: &tray::Item,
        x: i32,
        into: &mut Vec<i32>,
    ) -> (Rect, bool) {
        let Some(mut now) = self.tray.menu(item) else {
            // (It is on its way.)
            let wait = [(item.title.clone(), Mark::Dead)];
            return (self.lines(ui, x - 90, 220, &wait).0, true);
        };
        for id in into.iter() {
            now = now
                .into_iter()
                .find(|l| l.id == *id)
                .map_or(Vec::new(), |l| l.more);
        }
        let mut lines: Vec<(String, Mark)> = now
            .iter()
            .map(|l| {
                let mark = match l {
                    l if l.rule => Mark::Rule,
                    l if !l.on => Mark::Dead,
                    l if !l.more.is_empty() => Mark::More,
                    l if l.ticked => Mark::Ticked,
                    _ => Mark::Plain,
                };
                (l.label.clone(), mark)
            })
            .collect();
        let inside = !into.is_empty();
        if inside {
            lines.insert(0, ("Back".into(), Mark::Plain));
        }
        let most = (ui.h - 40) / 32;
        lines.truncate(most.max(1) as usize);
        let (r, hit) = self.lines(ui, x - 90, 240, &lines);
        let Some(hit) = hit else {
            return (r, true);
        };
        if inside && hit == 0 {
            into.pop();
            return (r, true);
        }
        let l = &now[hit - inside as usize];
        if l.more.is_empty() {
            self.tray.choose(item, l.id);
            return (r, false);
        }
        into.push(l.id);
        (r, true)
    }

    /// Choosing a part of a picture of the screen; whether it goes on.
    fn cut(&mut self, ui: &mut Ui, of: &Image, from: &mut Option<(i32, i32)>) -> bool {
        let whole = Rect::new(0, 0, ui.w, ui.h);
        let (w, h) = (dev(ui.w, ui.k), dev(ui.h, ui.k));
        let i = match (of.w, of.h) == (w, h) {
            true => None,
            // (A screen that is shown larger than it is.)
            false => Some(crate::image::scale(of, w, h)),
        };
        let shown = i.as_ref().unwrap_or(of);
        ui.canvas()
            .blit(&shown.px, shown.w, shown.h, shown.w, 0, 0, true);
        ui.canvas().fill(whole, rgba(0, 110));
        let (mx, my) = (ui.mx, ui.my);
        if ui.click > 0 {
            *from = Some((mx, my));
        }
        let mut keep = ui.pressed(code::ENTER).then_some(whole);
        if let Some((x, y)) = *from {
            let r = Rect::new(x.min(mx), y.min(my), (x - mx).abs(), (y - my).abs());
            let ink = rgb(ui.t.accent);
            let mut c = ui.canvas();
            c.clip = r;
            c.blit(&shown.px, shown.w, shown.h, shown.w, 0, 0, true);
            c.clip = whole;
            look::outline(&mut c, r.grow(2), 2, ink);
            if !ui.down {
                *from = None;
                keep = (r.w > 3 && r.h > 3).then_some(r);
            }
        } else {
            let b = Rect::new(ui.w / 2 - 210, 24, 420, 40);
            sheet(ui, b);
            let text = "Draw a box around what you want. Enter: all of it. Esc: leave";
            let ink = ui.t.text;
            ui.label_centre(b, 13, text, ink);
        }
        let Some(r) = keep else { return true };
        let up = |v: i32, of: i32, to: i32| (v as i64 * of as i64 / to.max(1) as i64) as i32;
        let r = Rect::new(
            up(r.x, of.w, ui.w),
            up(r.y, of.h, ui.h),
            up(r.w, of.w, ui.w).max(1),
            up(r.h, of.h, ui.h).max(1),
        );
        self.drop_pane(Kind::Popup);
        let _ = self.wl.flush(&[]);
        if let Some(p) = shot::part(of, r)
            && let Err(e) = super::keep_shot(&p)
        {
            eprintln!("segshot: {e}");
        }
        false
    }
}

/// What a line of a list has beside it.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Plain,
    Chosen,
    Ticked,
    More,
    Dead,
    Rule,
}

/// How well a program fits what was typed, the lower the better.
fn rank(text: &str, name: &str, words: &str, comment: &str) -> Option<u32> {
    if text.is_empty() {
        return Some(0);
    }
    let name = name.to_lowercase();
    if name.starts_with(text) {
        Some(0)
    } else if name.split([' ', '-']).any(|w| w.starts_with(text)) {
        Some(1)
    } else if name.contains(text) {
        Some(2)
    } else if words
        .to_lowercase()
        .split([';', ' '])
        .any(|w| w.starts_with(text))
    {
        Some(3)
    } else {
        comment.to_lowercase().contains(text).then_some(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months() {
        // 1 December 2026 is a Tuesday, 1 February 2024 a Thursday.
        assert_eq!(month(2026, 12), (1, 31));
        assert_eq!(month(2024, 2), (3, 29));
        assert_eq!(month(1970, 1), (3, 31));
        let (y, m, d) = today();
        assert!(y > 2025 && (1..=12).contains(&m) && (1..=31).contains(&d));
    }

    #[test]
    fn what_is_typed_finds() {
        assert_eq!(rank("fire", "Firefox", "", ""), Some(0));
        assert_eq!(rank("edit", "SegOS Editor", "", ""), Some(1));
        assert_eq!(rank("browser", "Firefox", "Web Browser;", ""), Some(3));
        assert_eq!(rank("xyz", "Firefox", "Web Browser;", "web"), None);
    }
}
