//! segsettings: the desktop's settings: its look, sound, network, users,
//! power, the clock, and what computer this is.

use crate::gfx::{Rect, rgb};
use crate::hardware::{Item, everything};
use crate::icons::Icon;
use crate::theme::{self, THEMES};
use crate::ui::{self, App, Look, Ui, size_text};
use std::process::Command;
use std::time::{Duration, Instant};

const SIDE: i32 = 180;
const PICTURE: (i32, i32) = (150, 94);

const PAGES: [(Icon, &str); 8] = [
    (Icon::Palette, "Appearance"),
    (Icon::Sound, "Sound"),
    (Icon::Network, "Network"),
    (Icon::User, "Users"),
    (Icon::Power, "Power"),
    (Icon::Clock, "Date and time"),
    (Icon::Monitor, "Hardware"),
    (Icon::Info, "About"),
];

/// What a command printed, or None if it failed.
fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd).args(args).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn read(f: &str) -> String {
    std::fs::read_to_string(f)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The volume (0 to 1), if there is a sound card.
fn volume() -> Option<f32> {
    let s = output("amixer", &["sget", "Master"])?;
    let (a, _) = s.split_once("%]")?;
    Some(a.rsplit('[').next()?.parse::<f32>().ok()? / 100.0)
}

/// Each network device: its name, its state and its addresses.
fn network() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for l in output("ip", &["-o", "addr"]).unwrap_or_default().lines() {
        let v: Vec<&str> = l.split_whitespace().collect();
        let name = v.get(1).unwrap_or(&"").trim_end_matches(':').to_string();
        if name.is_empty() || name == "lo" {
            continue;
        }
        if !out.iter().any(|(n, _)| *n == name) {
            out.push((name.clone(), String::new()));
        }
        if let Some(i) = v.iter().position(|w| w.starts_with("inet"))
            && let Some(a) = v.get(i + 1)
            && let Some((_, s)) = out.iter_mut().find(|(n, _)| *n == name)
        {
            if !s.is_empty() {
                s.push_str(", ");
            }
            s.push_str(a);
        }
    }
    out
}

struct Facts {
    volume: Option<f32>,
    network: Vec<(String, String)>,
    names: String,
    about: Vec<(&'static str, String)>,
    gaming: bool,
}

impl Facts {
    fn read() -> Facts {
        let os = read("/etc/os-release");
        let os = |k: &str| {
            os.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .map(|v| v.trim_matches('"').to_string())
                .unwrap_or_default()
        };
        let cpu = read("/proc/cpuinfo");
        let disk = crate::monitor::disk_space("/".as_ref()).map_or(String::new(), |(all, free)| {
            format!("{}, {} free", size_text(all), size_text(free))
        });
        let gpu = if std::path::Path::new("/dev/dri/renderD128").exists() {
            "Drawn by the graphics card"
        } else {
            "Drawn by the processor"
        };
        Facts {
            volume: volume(),
            network: network(),
            names: read("/etc/resolv.conf")
                .lines()
                .filter_map(|l| l.strip_prefix("nameserver"))
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(", "),
            about: vec![
                ("Version", format!("{} {}", os("NAME"), os("VERSION_ID"))),
                ("Kernel", read("/proc/sys/kernel/osrelease")),
                ("Computer", read("/proc/sys/kernel/hostname")),
                ("Processor", crate::hardware::processor(&cpu)),
                ("Memory", size_text(crate::monitor::memory("MemTotal"))),
                ("Disk", disk),
                ("3D graphics", gpu.into()),
            ],
            gaming: read("/proc/sys/kernel/segos_gaming") == "1",
        }
    }
}

struct Settings {
    page: usize,
    pictures: Vec<Vec<u32>>,
    /// What is in this computer, once somebody asks.
    devices: Option<Vec<Item>>,
    facts: Facts,
    looked: Instant,
    off: i32,
    say: Option<String>,
}

pub fn main(args: &[String]) {
    let page = args
        .iter()
        .position(|a| a == "--page")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| {
            PAGES
                .iter()
                .position(|x| x.1.to_lowercase().starts_with(&p.to_lowercase()))
        });
    let mut s = Settings {
        page: page.unwrap_or(0),
        devices: None,
        pictures: THEMES
            .iter()
            .map(|t| theme::wallpaper(t, PICTURE.0, PICTURE.1))
            .collect(),
        facts: Facts::read(),
        looked: Instant::now(),
        off: 0,
        say: None,
    };
    ui::run("segsettings", args, 760, 520, &mut s);
}

/// Where a page's next thing goes.
struct Column {
    x: i32,
    y: i32,
    w: i32,
}

impl Column {
    /// A box with a name, a line under it, and room for a control at its
    /// right; returns where that starts.
    fn line(&mut self, ui: &mut Ui, name: &str, text: &str, room: i32) -> Rect {
        let r = Rect::new(self.x, self.y, self.w, 58);
        self.y += 58 + 12;
        ui.card(r);
        let t = ui.t;
        let w = r.w - 32 - room;
        ui.strong(Rect::new(r.x + 16, r.y + 9, w, 20), 13, name, t.text);
        ui.label(Rect::new(r.x + 16, r.y + 30, w, 18), 11, text, t.dim);
        Rect::new(r.x + r.w - 16 - room, r.y, room, r.h)
    }

    fn button(&mut self, ui: &mut Ui, name: &str, text: &str, label: &str) -> bool {
        let r = self.line(ui, name, text, 120);
        ui.button(Rect::new(r.x, r.y + 14, r.w, 30), label, Look::Plain)
    }
}

impl Settings {
    fn terminal(&mut self, command: &[&str]) {
        let args: Vec<&std::ffi::OsStr> = std::iter::once("-e")
            .chain(command.iter().copied())
            .map(|s| s.as_ref())
            .collect();
        if let Err(e) = ui::start("segterm", &args) {
            self.say = Some(e.to_string());
        }
    }

    fn appearance(&mut self, ui: &mut Ui, c: &mut Column) {
        let t = ui.t;
        let (pw, ph) = PICTURE;
        let across = (c.w / (pw + 18)).max(1);
        for (i, th) in THEMES.iter().enumerate() {
            let x = c.x + (i as i32 % across) * (pw + 18);
            let y = c.y + (i as i32 / across) * (ph + 42);
            let r = Rect::new(x, y, pw, ph);
            let on = th.id == t.id;
            if on || ui.over(r) {
                let col = if on { t.accent } else { t.dim };
                let rad = if t.pixel { 0 } else { 5 };
                ui.canvas().round_rect(r.grow(4), rad, rgb(col));
            }
            let mut cv = ui.canvas();
            cv.blit(&self.pictures[i], pw, ph, pw, x, y, true);
            // A small panel and window in its colours.
            cv.fill(Rect::new(x, y + ph - 10, pw, 10), rgb(th.panel));
            cv.fill(Rect::new(x + 3, y + ph - 7, 4, 4), rgb(th.accent));
            cv.fill(Rect::new(x + 40, y + 24, 70, 10), rgb(th.title.0));
            cv.fill(Rect::new(x + 40, y + 34, 70, 34), rgb(th.content));
            cv.fill(Rect::new(x + 103, y + 27, 4, 4), rgb(th.close));
            let name = Rect::new(x, y + ph + 6, pw, 22);
            ui.label_centre(name, 12, th.name, if on { t.text } else { t.dim });
            if ui.clicked(r)
                && let Err(e) = theme::save(th)
            {
                self.say = Some(e.to_string());
            }
        }
        c.y += ((THEMES.len() as i32 + across - 1) / across) * (ph + 42);
    }

    fn sound(&mut self, ui: &mut Ui, c: &mut Column) {
        let Some(mut v) = self.facts.volume else {
            c.line(ui, "No sound card", "SegOS found none it can use.", 0);
            return;
        };
        let text = format!("{:.0} %", v * 100.0);
        let r = c.line(ui, "Volume", &text, 260);
        let moved = ui.slider(5, Rect::new(r.x, r.y + 18, r.w, 22), &mut v);
        if moved && self.facts.volume != Some(v) {
            self.facts.volume = Some(v);
            let level = format!("{:.0}%", v * 100.0);
            let _ = output("amixer", &["-q", "sset", "Master", &level]);
        }
    }

    fn network(&mut self, ui: &mut Ui, c: &mut Column) {
        if self.facts.network.is_empty() {
            c.line(ui, "No network card", "SegOS found none it can use.", 0);
        }
        for (name, addr) in self.facts.network.clone() {
            let text = if addr.is_empty() {
                "No address yet"
            } else {
                &addr
            };
            c.line(ui, &format!("Cable ({name})"), text, 0);
        }
        if !self.facts.names.is_empty() {
            c.line(ui, "Name servers", &self.facts.names.clone(), 0);
        }
    }

    fn users(&mut self, ui: &mut Ui, c: &mut Column) {
        let me = segauth::by_uid("", segauth::caller());
        let name = me.as_ref().map_or("root".to_string(), |u| u.name.clone());
        if c.button(ui, &name, "You", "Password...") {
            self.terminal(&["passwd"]);
        }
        for u in segauth::people("") {
            if u.name != name {
                c.line(ui, &u.name, "Can log in", 0);
            }
        }
        let text = "Needs an administrator's password.";
        if c.button(ui, "Another user", text, "Add...") {
            let ask = "printf 'Name of the new user: '; read n && sudo adduser \"$n\"; \
                       printf 'Press Enter to close.'; read x";
            self.terminal(&["sh", "-c", ask]);
        }
    }

    fn power(&mut self, ui: &mut Ui, c: &mut Column) {
        let r = c.line(
            ui,
            "Gaming mode",
            "Games come first: less waiting, more power used.",
            42,
        );
        let on = self.facts.gaming;
        if ui.toggle(r.x, r.y + 18, on) {
            let to = if on { "off" } else { "on" };
            let ok = Command::new("segos-gamemode").arg(to).output();
            if !ok.is_ok_and(|o| o.status.success()) {
                // Not for every user to set directly.
                self.terminal(&["sudo", "segos-gamemode", to]);
            }
            self.facts.gaming = !on;
        }
        for (name, text, label, what) in [
            (
                "Sleep",
                "A key or the power button wakes it.",
                "Sleep",
                "suspend",
            ),
            ("Restart", "Every program is closed.", "Restart", "restart"),
            (
                "Shut down",
                "Every program is closed.",
                "Shut down",
                "poweroff",
            ),
        ] {
            if c.button(ui, name, text, label)
                && let Err(e) = ui::start("/usr/bin/segauth", &[what.as_ref()])
            {
                self.say = Some(e.to_string());
            }
        }
    }

    fn time(&mut self, ui: &mut Ui, c: &mut Column) {
        let (h, m, date) = crate::shell::clock();
        c.line(ui, &format!("{h:02}:{m:02}"), &date, 0);
        let at = theme::offset();
        let text = format!(
            "UTC{}{}:{:02}",
            if at < 0 { "-" } else { "+" },
            at.abs() / 60,
            at.abs() % 60
        );
        let r = c.line(ui, "Time zone", &text, 80);
        let mut to = at;
        if ui.icon_button(
            Rect::new(r.x, r.y + 14, 34, 30),
            Icon::Minus,
            Look::Plain,
            at > -720,
        ) {
            to -= 30;
        }
        if ui.icon_button(
            Rect::new(r.x + 44, r.y + 14, 34, 30),
            Icon::Plus,
            Look::Plain,
            at < 840,
        ) {
            to += 30;
        }
        if to != at
            && let Err(e) = theme::save_offset(to)
        {
            self.say = Some(e.to_string());
        }
    }

    fn hardware(&mut self, ui: &mut Ui, c: &mut Column) {
        let t = ui.t;
        for i in self.devices.get_or_insert_with(|| everything(false)) {
            let what = match i.detail.as_str() {
                "" => i.kind.to_string(),
                d => format!("{} \u{b7} {d}", i.kind),
            };
            let r = c.line(ui, &i.name, &what, 250);
            let color = if i.works { t.text } else { t.dim };
            ui.label_right(Rect::new(r.x, r.y + 14, r.w, 30), 12, &i.state, color);
        }
    }

    fn about(&mut self, ui: &mut Ui, c: &mut Column) {
        let t = ui.t;
        let h = 26 * self.facts.about.len() as i32 + 24;
        let r = Rect::new(c.x, c.y, c.w, h);
        c.y += h + 12;
        ui.card(r);
        for (i, (k, v)) in self.facts.about.iter().enumerate() {
            let y = r.y + 12 + 26 * i as i32;
            ui.label(Rect::new(r.x + 16, y, 110, 26), 12, k, t.dim);
            ui.label(Rect::new(r.x + 130, y, r.w - 146, 26), 13, v, t.text);
        }
        let text = "Fetches the newest SegOS, checks it and installs it.";
        if c.button(ui, "Updates", text, "Look for one") {
            self.terminal(&["/usr/bin/segos-update", "--ask"]);
        }
    }
}

impl App for Settings {
    fn every(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }

    fn frame(&mut self, ui: &mut Ui) {
        ui.title = "Settings".into();
        // Other programs change these too.
        if self.looked.elapsed() > Duration::from_secs(5) && !ui.down {
            self.facts = Facts::read();
            self.looked = Instant::now();
        }
        let masked = self.say.is_some().then(|| ui.mask());
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        ui.fill(Rect::new(0, 0, SIDE, ui.h), ui.side());
        for (i, (icon, name)) in PAGES.iter().enumerate() {
            let r = Rect::new(8, 12 + 36 * i as i32, SIDE - 16, 32);
            if ui.nav(r, *icon, name, self.page == i) {
                self.page = i;
                self.off = 0;
            }
        }
        let area = Rect::new(SIDE, 0, ui.w - SIDE, ui.h);
        ui.clip = area;
        let mut c = Column {
            x: SIDE + 26,
            y: 64 - self.off,
            w: ui.w - SIDE - 52,
        };
        let t = ui.t;
        let title = Rect::new(c.x, 18 - self.off, c.w, 30);
        ui.strong(title, 20, PAGES[self.page].1, t.text);
        match self.page {
            0 => self.appearance(ui, &mut c),
            1 => self.sound(ui, &mut c),
            2 => self.network(ui, &mut c),
            3 => self.users(ui, &mut c),
            4 => self.power(ui, &mut c),
            5 => self.time(ui, &mut c),
            6 => self.hardware(ui, &mut c),
            _ => self.about(ui, &mut c),
        }
        let len = c.y + self.off + 14;
        ui.scroll(100, area, len, &mut self.off);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
        if let Some(m) = masked {
            ui.unmask(m);
            let s = self.say.clone().unwrap_or_default();
            if ui
                .ask("That did not work", &s, &[("OK", Look::Main)])
                .is_some()
            {
                self.say = None;
            }
        }
    }
}
