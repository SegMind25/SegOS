//! segbar: SegOS's light Plasma. KWin, which is Plasma's own, does the
//! windows; this is everything around them in one small program in place of
//! Plasma's shell: the wallpaper, the taskbar with its menu, the tray, quick
//! settings, a calendar, notifications, and pictures of the screen.
//!
//!     segbar            the shell, in a session of KWin's
//!     segbar --keep     the same, started again if it fails (see session.rs)
//!     segbar --icons    all programs, and whether their pictures are found
//!     segbar --do WHAT  tells the one that runs: menu, up, down, mute, mic
//!     segshot [--screen | --window] [--out FILE]   a picture of the screen

mod copied;
mod draw;
pub mod shot;
mod tray;

use crate::apps;
use crate::battery::Battery;
use crate::buffers::Buffers;
use crate::desk::App;
use crate::image::Image;
use crate::knobs::{Do, Knobs};
use crate::notes::Notes;
use crate::pictures::Pictures;
use crate::segterm::Wl;
use crate::sharp::{Scale, Sharp};
use crate::sys::{self, POLLIN, PollFd};
use crate::theme;
use crate::ui::{Field, Key, Ui, key_of};
use crate::wire::{Args, Event, messages};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The taskbar's height.
const PANEL: i32 = 44;

/// A window's states, as KWin has them.
const ACTIVE: u32 = 1;
const MINIMIZED: u32 = 2;
const CALLS: u32 = 0x80;
const NOT_IN_BAR: u32 = 0x1000;

/// What a surface is for.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// On the screen of this name in Wayland's registry.
    Wall(u32),
    Panel,
    Popup,
    Notes,
    /// How loud it is, for a moment.
    Sign,
}

struct Pane {
    kind: Kind,
    surface: u32,
    layer: u32,
    w: i32,
    h: i32,
    bufs: Buffers,
    scale: Scale,
    /// KWin has said how large it is.
    ready: bool,
    dirty: bool,
    frame: u32,
}

/// What is open over the windows.
enum Popup {
    Menu {
        find: Field,
        at: usize,
        off: i32,
    },
    Quick,
    /// Months away from this one.
    Calendar(i32),
    /// A program's in the taskbar: its windows, or what can be done.
    Task {
        id: String,
        x: i32,
        all: bool,
    },
    /// A tray's, and which of its lines are open.
    Tray {
        item: tray::Item,
        x: i32,
        into: Vec<i32>,
    },
    /// A part of the screen is chosen, from this corner.
    Shot {
        of: Arc<Image>,
        from: Option<(i32, i32)>,
    },
}

struct Win {
    id: u32,
    title: String,
    app: String,
    state: u32,
    /// The picture that it has itself, and what KDE's icons call it.
    own: Arc<Mutex<Option<Arc<Image>>>>,
    icon: String,
}

/// A button of the taskbar.
struct Task {
    /// The program, or what its windows call themselves.
    id: String,
    app: Option<usize>,
    windows: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Leave {
    Out,
    Restart,
    Off,
}

#[derive(Default)]
struct Ids {
    registry: u32,
    compositor: u32,
    shm: u32,
    seat: u32,
    shell: u32,
    windows: u32,
    shapes: u32,
    keyboard: u32,
    pointer: u32,
    sync: u32,
}

struct Bar {
    wl: Wl,
    ids: Ids,
    sharp: Sharp,
    ui: Option<Ui>,
    stamp: theme::Stamp,
    panes: Vec<Pane>,
    /// The screens: their names in the registry, and objects.
    screens: Vec<(u32, u32)>,
    popup: Option<Popup>,
    windows: Vec<Win>,
    apps: Vec<App>,
    apps_stamp: Option<std::time::SystemTime>,
    pins: Vec<String>,
    pictures: Pictures,
    wake: Arc<dyn Fn() + Send + Sync>,
    notes: Notes,
    tray: tray::Tray,
    knobs: Knobs,
    battery: Battery,
    updates: Arc<AtomicBool>,
    /// Where the pointer is.
    over: u32,
    at: (i32, i32),
    mods: u32,
    repeat: Option<(u32, Instant)>,
    rate: (i32, i32),
    wheel: f64,
    middle: bool,
    sign: Option<Instant>,
    leaving: Option<(Leave, Instant, bool)>,
    show_desktop: bool,
    minute: u64,
    /// Only for one picture of the screen.
    shot: bool,
    quit: bool,
}

pub fn main(args: &[String]) {
    let has = |w: &str| args.iter().any(|a| a == w);
    if args[0].ends_with("segshot") {
        return picture(args);
    }
    if let Some(i) = args.iter().position(|a| a == "--do") {
        let what = args.get(i + 1).map_or("menu", |s| s.as_str());
        let sent = UnixStream::connect(socket()).and_then(|mut s| s.write_all(what.as_bytes()));
        if let Err(e) = sent {
            eprintln!("segbar: {e}");
            std::process::exit(1);
        }
        return;
    }
    if has("--icons") {
        let (all, shelf) = (apps::load(), crate::pictures::Shelf::make());
        for a in all {
            let i = crate::pictures::load(&shelf, &a.icon, 48);
            let said = if i.is_some() { "OK" } else { "NONE" };
            println!("{said:5}{} ({})", a.name, a.icon);
        }
        return;
    }
    if has("--keep") {
        return keep();
    }
    let code = match run(None) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("segbar: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn picture(args: &[String]) {
    let has = |w: &str| args.iter().any(|a| a == w);
    let done = shot::take(has("--window")).and_then(|i| {
        let out = args.iter().position(|a| a == "--out");
        if let Some(f) = out.and_then(|o| args.get(o + 1)) {
            return std::fs::write(f, shot::file(&i, f.ends_with(".ppm")));
        }
        if has("--screen") || has("--window") {
            return keep_shot(&i);
        }
        run(Some(Arc::new(i)))
    });
    if let Err(e) = done {
        eprintln!("segshot: {e}");
        std::process::exit(1);
    }
}

/// Saves a picture and tells of it.
fn keep_shot(i: &Image) -> io::Result<()> {
    let name = shot::keep(i)?;
    println!("{name}");
    let told = Command::new("notify-send")
        .args(["--app-name=Screenshot", &format!("--icon={name}")])
        .args(["Screenshot saved and copied", &name])
        .status();
    told.map(|_| ())
}

fn socket() -> String {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or("/run".into());
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or("wayland-0".into());
    format!("{dir}/segbar-{}", display.replace('/', "-"))
}

/// Programs that KDE starts with its session and that are of use here too;
/// its others belong to its shell.
const OF_KDE: [&str; 2] = ["polkit-kde-authentication-agent-1", "powerdevil"];

/// Whether what the system has started with a session is started here.
fn starts(name: &str, text: &str) -> bool {
    let e = apps::entry(text);
    let get = |k: &str| e.get(k).copied().unwrap_or("");
    let lists = |k: &str| get(k).split(';').any(|d| d == "KDE");
    if get("Hidden") == "true" || get("Exec").is_empty() {
        return false;
    }
    let kde = lists("OnlyShowIn")
        || get("Exec").contains("kde")
        || e.contains_key("X-KDE-autostart-phase");
    match kde {
        true => OF_KDE.contains(&name),
        false => !e.contains_key("OnlyShowIn") && !lists("NotShowIn") && !name.starts_with("baloo"),
    }
}

/// Starts what starts with a session: the user's own first, which can
/// replace the system's.
fn autostart() {
    let own = crate::ui::home().join(".config/autostart");
    let mut seen = Vec::new();
    for (dir, all) in [(own, true), ("/etc/xdg/autostart".into(), false)] {
        for f in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".desktop") else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(f.path()) else {
                continue;
            };
            if seen.contains(&name) {
                continue;
            }
            seen.push(name.clone());
            let e = apps::entry(&text);
            let on = e.get("Hidden") != Some(&"true");
            if (all && on || !all && starts(id, &text))
                && let Some(cmd) = apps::command(&text)
            {
                start(&cmd);
            }
        }
    }
}

/// Runs a command line on its own.
fn start(cmd: &str) {
    let mut c = Command::new("/bin/sh");
    c.args(["-c", &format!("exec {cmd}")])
        .current_dir(crate::ui::home())
        .stdin(Stdio::null());
    // SAFETY: one system call, which touches no memory.
    unsafe { c.pre_exec(sys::new_session) };
    match c.spawn() {
        Ok(mut c) => {
            std::thread::spawn(move || c.wait());
        }
        Err(e) => eprintln!("segbar: {cmd}: {e}"),
    }
}

/// Old programs (Wine's, for one) know only X11's tray. KDE has what brings
/// their pictures into the new one; it is started once there is an X11
/// program, since it would have the X server started for it alone.
fn old_tray() {
    let mut quick = 0;
    while quick < 5 {
        std::thread::sleep(Duration::from_secs(3));
        if !runs("Xwayland") {
            continue;
        }
        let from = Instant::now();
        let mut c = Command::new("xembedsniproxy");
        // SAFETY: one system call, which touches no memory.
        unsafe { c.pre_exec(sys::die_with_parent) };
        if let Err(e) = c.stdin(Stdio::null()).status() {
            return eprintln!("segbar: the tray of old programs: {e}");
        }
        quick = if from.elapsed().as_secs() < 20 {
            quick + 1
        } else {
            0
        };
    }
}

/// Whether the user has a program of this name running.
fn runs(name: &str) -> bool {
    let me = segauth::caller();
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter(|p| p.file_name().as_encoded_bytes()[0].is_ascii_digit())
        .filter(|p| p.metadata().is_ok_and(|m| m.uid() == me))
        .any(|p| std::fs::read_to_string(p.path().join("comm")).is_ok_and(|c| c.trim() == name))
}

/// The session: programs that start with it, and the shell for as long as
/// the user stays.
fn keep() {
    let _ = Command::new("dbus-update-activation-environment")
        .arg("--all")
        .status();
    std::thread::spawn(|| {
        // (After the tray is there, which some look for only once.)
        std::thread::sleep(Duration::from_secs(2));
        autostart();
    });
    std::thread::spawn(old_tray);
    let own = std::env::current_exe().unwrap_or("/usr/bin/segdesk".into());
    let mut quick = 0;
    while quick < 5 {
        let from = Instant::now();
        let mut c = Command::new(&own);
        c.arg0("segbar");
        // SAFETY: one system call, which touches no memory.
        unsafe { c.pre_exec(sys::die_with_parent) };
        match c.status() {
            Ok(s) if s.success() => return,
            s => eprintln!("segbar: it ended ({s:?})"),
        }
        quick = if from.elapsed().as_secs() < 20 {
            quick + 1
        } else {
            0
        };
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn run(shot: Option<Arc<Image>>) -> io::Result<()> {
    let (mut bell, waker) = UnixStream::pair()?;
    bell.set_nonblocking(true)?;
    waker.set_nonblocking(true)?;
    let wake = || {
        let w = waker.try_clone();
        move || {
            if let Ok(mut w) = w.as_ref() {
                let _ = w.write_all(&[1]);
            }
        }
    };
    let only = shot.is_some();
    if !only {
        copied::watch();
    }
    let mut ui = Ui::new(8, 8);
    ui.dress(true);
    let list = if only { Vec::new() } else { apps::load() };
    let mut b = Bar {
        wl: Wl::connect()?,
        ids: Ids::default(),
        sharp: Sharp::default(),
        ui: Some(ui),
        stamp: theme::stamp(),
        panes: Vec::new(),
        screens: Vec::new(),
        popup: None,
        windows: Vec::new(),
        pins: apps::pins(&list),
        apps: list,
        apps_stamp: apps::stamp(),
        pictures: Pictures::new(wake()),
        wake: Arc::new(wake()),
        notes: Notes::default(),
        tray: tray::Tray::default(),
        knobs: if only {
            Knobs::none()
        } else {
            Knobs::new(wake())
        },
        battery: Battery::new(),
        updates: Arc::default(),
        over: 0,
        at: (0, 0),
        mods: 0,
        repeat: None,
        rate: (25, 400),
        wheel: 0.0,
        middle: false,
        sign: None,
        leaving: None,
        show_desktop: false,
        minute: 0,
        shot: only,
        quit: false,
    };
    b.join()?;
    let mut asks = None;
    if let Some(of) = shot {
        b.open(Popup::Shot { of, from: None });
    } else {
        if let Some(s) = shot::bus_socket() {
            b.notes.watch(s.clone(), wake());
            b.tray.watch(s, wake());
        }
        crate::news::watch(&b.updates);
        let _ = std::fs::remove_file(socket());
        let l = UnixListener::bind(socket())?;
        l.set_nonblocking(true)?;
        asks = Some(l);
        b.pane(Kind::Panel);
        // (The windows that are there already, before the first picture.)
        println!("segbar: here");
    }
    let mut looked = Instant::now();
    while !b.quit {
        b.show()?;
        b.wl.flush(&[])?;
        let mut p = vec![b.wl.sock.as_raw_fd(), bell.as_raw_fd()];
        p.extend(asks.as_ref().map(|a| a.as_raw_fd()));
        let mut p: Vec<PollFd> = p
            .into_iter()
            .map(|fd| PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            })
            .collect();
        let mut wait = 1500;
        if let Some((_, at)) = b.repeat {
            wait = at.saturating_duration_since(Instant::now()).as_millis() as i32 + 1;
        }
        sys::wait(&mut p, wait.min(1500))?;
        if p[0].revents != 0 {
            b.read()?;
        }
        if p[1].revents != 0 {
            let mut all = [0; 64];
            while bell.read(&mut all).is_ok_and(|n| n == all.len()) {}
            b.again();
        }
        while let Some(Ok((s, _))) = asks.as_ref().map(|a| a.accept()) {
            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
            let mut what = String::new();
            if s.take(64).read_to_string(&mut what).is_ok() {
                b.told(what.trim());
            }
        }
        if let Some((code, at)) = b.repeat
            && Instant::now() >= at
        {
            b.press(code);
            let gap = 1000 / b.rate.0.max(1) as u64;
            b.repeat = b
                .repeat
                .map(|_| (code, Instant::now() + Duration::from_millis(gap)));
        }
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            b.tick();
        }
    }
    let _ = std::fs::remove_file(socket()).is_ok_and(|_| only);
    b.wl.flush(&[])
}

impl Bar {
    fn join(&mut self) -> io::Result<()> {
        self.ids.registry = self.wl.id();
        self.ids.sync = self.wl.id();
        self.wl.send(Event::new(1, 1).u32(self.ids.registry));
        self.wl.send(Event::new(1, 0).u32(self.ids.sync));
        self.wl.flush(&[])?;
        while self.ids.sync != 0 && !self.quit {
            let mut p = [PollFd {
                fd: self.wl.sock.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            }];
            sys::wait(&mut p, -1)?;
            self.read()?;
        }
        if self.ids.compositor == 0 || self.ids.shm == 0 || self.ids.shell == 0 {
            return Err(io::Error::other("this desktop has no place for a taskbar"));
        }
        if self.ids.windows == 0 && !self.shot {
            eprintln!("segbar: KWin does not tell of windows");
        }
        Ok(())
    }

    fn read(&mut self) -> io::Result<()> {
        if !self.wl.read()? {
            return Err(io::Error::other("the desktop has ended"));
        }
        let (all, used) = messages(&self.wl.inbuf);
        self.wl.inbuf.drain(..used);
        for (obj, op, body) in all {
            self.event(obj, op, &body);
        }
        Ok(())
    }

    /// Everything that shows something of what threads know.
    fn again(&mut self) {
        for p in &mut self.panes {
            p.dirty |= !matches!(p.kind, Kind::Wall(_));
        }
        self.notes_pane();
    }

    fn dirty(&mut self, kind: Kind) {
        for p in &mut self.panes {
            p.dirty |= p.kind == kind;
        }
    }

    /// What the time brings, once a second.
    fn tick(&mut self) {
        if self.shot {
            return;
        }
        let secs = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
        if secs / 60 != self.minute {
            self.minute = secs / 60;
            self.knobs.go(Do::Look);
            self.dirty(Kind::Panel);
            self.new_apps();
        }
        // (SegOS Settings changes them with the file manager.)
        let pins = apps::pins(&self.apps);
        if pins != self.pins {
            self.pins = pins;
            self.dirty(Kind::Panel);
        }
        if self.battery.look() {
            self.dirty(Kind::Panel);
        }
        if self.notes.tick() {
            self.notes_pane();
        }
        if self.sign.is_some_and(|t| t.elapsed().as_millis() > 1400) {
            self.sign = None;
            self.drop_pane(Kind::Sign);
        }
        let stamp = theme::stamp();
        if stamp != self.stamp {
            self.stamp = stamp;
            if let Some(ui) = &mut self.ui {
                ui.dress(true);
            }
            for p in &mut self.panes {
                p.dirty = true;
            }
            // KDE's and other programs follow, whoever chose the look: one
            // after the other, so that the last choice stays.
            std::thread::spawn(|| {
                static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _turn = TURN.lock();
                theme::tell(theme::saved());
            });
        }
        self.leave_on();
    }

    // ---- surfaces ----

    fn pane(&mut self, kind: Kind) {
        self.drop_pane(kind);
        let (surface, layer) = (self.wl.id(), self.wl.id());
        let (compositor, shell) = (self.ids.compositor, self.ids.shell);
        // (KWin chooses the screen in use, except for a wallpaper's.)
        let screen = match kind {
            Kind::Wall(n) => self.screens.iter().find(|s| s.0 == n).map_or(0, |s| s.1),
            _ => 0,
        };
        let over = if self.shot { -1 } else { 0 };
        // Which layer, how large, on which edges (top 1, bottom 2, left 4,
        // right 8), what is kept free, whether it has the keyboard.
        let (at, w, h, edges, free, keys) = match kind {
            Kind::Wall(_) => (0, 0, 0, 15, -1, 0),
            Kind::Panel => (2, 0, PANEL, 14, PANEL, 0),
            Kind::Popup => (3, 0, 0, 15, over, 1),
            Kind::Notes => (3, draw::NOTE.0 + 24, self.notes_height(), 10, 0, 0),
            Kind::Sign => (3, 240, 56, 2, 0, 0),
        };
        let name = match kind {
            Kind::Wall(_) => "desktop",
            Kind::Panel => "dock",
            Kind::Notes => "notification",
            Kind::Sign => "on-screen-display",
            Kind::Popup => "popup",
        };
        self.wl.send(Event::new(compositor, 0).u32(surface));
        let e = Event::new(shell, 0).u32(layer).u32(surface).u32(screen);
        self.wl.send(e.u32(at).string(name));
        let scale = self.sharp.surface(&mut self.wl, surface);
        self.wl.send(Event::new(layer, 0).i32(w).i32(h));
        self.wl.send(Event::new(layer, 1).u32(edges));
        self.wl.send(Event::new(layer, 2).i32(free));
        if kind == Kind::Sign {
            self.wl
                .send(Event::new(layer, 3).i32(0).i32(0).i32(60).i32(0));
        }
        self.wl.send(Event::new(layer, 4).u32(keys));
        self.wl.send(Event::new(surface, 6));
        self.panes.push(Pane {
            kind,
            surface,
            layer,
            w,
            h,
            bufs: Buffers::through(matches!(kind, Kind::Popup | Kind::Notes | Kind::Sign)),
            scale,
            ready: false,
            dirty: true,
            frame: 0,
        });
    }

    fn drop_pane(&mut self, kind: Kind) {
        if let Some(i) = self.panes.iter().position(|p| p.kind == kind) {
            let mut p = self.panes.remove(i);
            if self.over == p.surface {
                self.over = 0;
            }
            self.wl.send(Event::new(p.layer, 7));
            p.scale.drop(&mut self.wl);
            self.wl.send(Event::new(p.surface, 0));
            p.bufs.clear(&mut self.wl);
        }
    }

    fn open(&mut self, p: Popup) {
        self.popup = Some(p);
        self.pane(Kind::Popup);
        self.dirty(Kind::Panel);
    }

    fn close(&mut self) {
        self.popup = None;
        self.repeat = None;
        self.drop_pane(Kind::Popup);
        self.dirty(Kind::Panel);
        self.quit |= self.shot;
    }

    /// The notifications' surface is as large as they need, or not there.
    fn notes_pane(&mut self) {
        let h = self.notes_height();
        let now = self.panes.iter_mut().find(|p| p.kind == Kind::Notes);
        match now {
            _ if h == 0 => self.drop_pane(Kind::Notes),
            Some(p) if p.h == h => p.dirty = true,
            _ => self.pane(Kind::Notes),
        }
    }

    fn notes_height(&self) -> i32 {
        let n = self.notes.all().iter().filter(|n| n.up).count().min(4) as i32;
        if n == 0 {
            0
        } else {
            n * (draw::NOTE.1 + 10) + 14
        }
    }

    /// Draws one of them as it is with what was clicked and typed, which is
    /// done while it is drawn.
    fn draw(&mut self, i: usize) -> Option<Ui> {
        let p = self.panes.get(i)?;
        let (kind, w, h) = (p.kind, p.w, p.h);
        let on = self.over == p.surface;
        let mut ui = self.ui.take()?;
        ui.k = p.scale.k;
        let (bw, bh) = p.scale.size(w, h);
        ui.resize(w, h);
        (ui.mx, ui.my) = if on { self.at } else { (-1, -1) };
        match kind {
            Kind::Wall(_) => ui.px = theme::wallpaper(theme::saved(), bw, bh),
            Kind::Panel => self.panel(&mut ui),
            Kind::Popup => self.popup(&mut ui),
            Kind::Notes => self.notes(&mut ui),
            Kind::Sign => self.sign(&mut ui),
        }
        Some(ui)
    }

    /// Something was clicked or typed on this surface.
    fn act(&mut self, surface: u32) {
        let Some(i) = self.panes.iter().position(|p| p.surface == surface) else {
            return;
        };
        if !self.panes[i].ready {
            return;
        }
        let ui = self.draw(i);
        self.put_back(ui);
        if let Some(ui) = &mut self.ui {
            ui.one_shot_done();
        }
        self.middle = false;
        if let Some(p) = self.panes.iter_mut().find(|p| p.surface == surface) {
            p.dirty = true;
        }
    }

    fn put_back(&mut self, ui: Option<Ui>) {
        if let Some(mut ui) = ui {
            ui.px = Vec::new();
            self.ui = Some(ui);
        }
    }

    /// Hands KWin the pictures of all that has changed.
    fn show(&mut self) -> io::Result<()> {
        for i in 0..self.panes.len() {
            let p = &self.panes[i];
            if !p.dirty || !p.ready || p.frame != 0 {
                continue;
            }
            let Some(ui) = self.draw(i) else { continue };
            let p = &mut self.panes[i];
            let (w, h, s) = (p.w, p.h, p.surface);
            let (bw, bh) = p.scale.size(w, h);
            if let Some(b) = p.bufs.take(&mut self.wl, self.ids.shm, bw, bh)? {
                b.px()[..ui.px.len()].copy_from_slice(&ui.px);
                let id = b.id;
                p.frame = self.wl.id();
                p.dirty = false;
                p.scale.show(&mut self.wl, w, h);
                self.wl.send(Event::new(s, 1).u32(id).i32(0).i32(0));
                self.wl.send(Event::new(s, 2).i32(0).i32(0).i32(w).i32(h));
                self.wl.send(Event::new(s, 3).u32(p.frame));
                self.wl.send(Event::new(s, 6));
            }
            self.put_back(Some(ui));
        }
        Ok(())
    }

    // ---- what KWin says ----

    fn bind(&mut self, name: u32, interface: &str, version: u32) {
        let ids = &mut self.ids;
        let (slot, most) = match interface {
            "wl_compositor" => (&mut ids.compositor, 4),
            "wl_shm" => (&mut ids.shm, 1),
            "wl_seat" => (&mut ids.seat, 5),
            "wp_cursor_shape_manager_v1" => (&mut ids.shapes, 1),
            "zwlr_layer_shell_v1" => (&mut ids.shell, 4),
            "org_kde_plasma_window_management" if !self.shot => (&mut ids.windows, 16),
            "wl_output" if !self.shot => {
                self.screens.push((name, 0));
                (&mut self.screens.last_mut().unwrap().1, 1)
            }
            other => match self.sharp.slot(other) {
                Some(slot) => (slot, 1),
                None => return,
            },
        };
        if *slot != 0 {
            return;
        }
        *slot = self.wl.id();
        let e = Event::new(ids.registry, 0).u32(name).string(interface);
        self.wl.send(e.u32(version.min(most)).u32(*slot));
        if interface == "wl_output" {
            // (Its shell may only be bound after it.)
            if self.ids.sync == 0 {
                self.pane(Kind::Wall(name));
            }
        }
    }

    fn event(&mut self, obj: u32, op: u16, body: &[u8]) {
        let mut a = Args::new(body);
        let ids = &self.ids;
        if obj == 1 {
            if op == 0 {
                let (o, code) = (a.u32(), a.u32());
                eprintln!("segbar: protocol error on {o} ({code}): {:?}", a.string());
                self.quit = true;
            }
        } else if obj == ids.registry {
            let name = a.u32();
            if op == 0 {
                let interface = a.string().unwrap_or_default();
                self.bind(name, &interface, a.u32());
            } else if self.screens.iter().any(|s| s.0 == name) {
                self.drop_pane(Kind::Wall(name));
                self.screens.retain(|s| s.0 != name);
            }
        } else if obj == ids.sync {
            self.ids.sync = 0;
            for (name, _) in self.screens.clone() {
                self.pane(Kind::Wall(name));
            }
        } else if obj == ids.seat && op == 0 {
            let caps = a.u32();
            if caps & 2 != 0 && ids.keyboard == 0 {
                self.ids.keyboard = self.wl.id();
                self.wl
                    .send(Event::new(self.ids.seat, 1).u32(self.ids.keyboard));
            }
            if caps & 1 != 0 && self.ids.pointer == 0 {
                self.ids.pointer = self.wl.id();
                self.wl
                    .send(Event::new(self.ids.seat, 0).u32(self.ids.pointer));
            }
        } else if obj == ids.keyboard && obj != 0 {
            self.keyboard(op, &mut a);
        } else if obj == ids.pointer && obj != 0 {
            self.pointer(op, &mut a);
        } else if obj == ids.windows && obj != 0 {
            match op {
                0 => {
                    self.show_desktop = a.u32() == 1;
                    self.dirty(Kind::Panel);
                }
                4 => {
                    let (_, uuid) = (a.u32(), a.string().unwrap_or_default());
                    let id = self.wl.id();
                    let e = Event::new(self.ids.windows, 2).u32(id);
                    self.wl.send(e.string(&uuid));
                    self.windows.push(Win {
                        id,
                        title: String::new(),
                        app: String::new(),
                        state: NOT_IN_BAR,
                        own: Arc::default(),
                        icon: String::new(),
                    });
                }
                _ => {}
            }
        } else if let Some(i) = self.windows.iter().position(|w| w.id == obj) {
            let w = &mut self.windows[i];
            match op {
                0 => w.title = a.string().unwrap_or_default(),
                1 => w.app = a.string().unwrap_or_default(),
                2 => w.state = a.u32(),
                4 => w.icon = a.string().unwrap_or_default(),
                9 => self.ask_picture(i),
                5 => {
                    let id = self.windows.remove(i).id;
                    self.wl.send(Event::new(id, 7));
                }
                _ => return,
            }
            self.dirty(Kind::Panel);
            self.dirty(Kind::Popup);
        } else if let Some(p) = self.panes.iter_mut().find(|p| p.layer == obj) {
            match op {
                0 => {
                    let (serial, w, h) = (a.u32(), a.i32(), a.i32());
                    self.wl.send(Event::new(obj, 6).u32(serial));
                    if w > 0 && h > 0 {
                        (p.w, p.h) = (w.min(16_384), h.min(16_384));
                    }
                    (p.ready, p.dirty) = (true, true);
                }
                // Its screen is gone: the taskbar comes back on another.
                _ => {
                    let kind = p.kind;
                    self.drop_pane(kind);
                    match kind {
                        Kind::Panel => self.pane(kind),
                        Kind::Popup => self.close(),
                        _ => {}
                    }
                }
            }
        } else if let Some(p) = self.panes.iter_mut().find(|p| p.scale.is(obj)) {
            p.scale.event(obj, op, &mut a);
            p.dirty = true;
        } else if op == 0 {
            for p in &mut self.panes {
                if p.frame == obj {
                    p.frame = 0;
                }
                p.bufs.released(obj);
            }
        }
    }

    /// Has KWin send a window's own picture: games and Windows' programs often
    /// have no other.
    fn ask_picture(&mut self, i: usize) {
        let Ok((from, to)) = io::pipe() else { return };
        let (id, own) = (self.windows[i].id, self.windows[i].own.clone());
        // (The file goes with the first bytes that are sent.)
        let _ = self.wl.flush(&[]);
        self.wl.send(Event::new(id, 8));
        let _ = self.wl.flush(&[to.as_raw_fd()]);
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let data = copied::take(from, 32 << 20).unwrap_or_default();
            let new = std::panic::catch_unwind(|| crate::pictures::of_window(&data, 96));
            *own.lock().unwrap() = new.ok().flatten().map(Arc::new);
            wake();
        });
    }

    fn keyboard(&mut self, op: u16, a: &mut Args) {
        match op {
            0 if !self.wl.fds.is_empty() => crate::layout::from_keymap(self.wl.fds.remove(0)),
            2 => self.repeat = None,
            3 => {
                let (_serial, _time, code, down) = (a.u32(), a.u32(), a.u32(), a.u32() == 1);
                if down {
                    self.press(code);
                    // (Not the keys that only change others.)
                    let held = matches!(code, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126);
                    let delay = Duration::from_millis(self.rate.1.max(0) as u64);
                    let on = self.rate.0 > 0 && !held && self.popup.is_some();
                    self.repeat = on.then(|| (code, Instant::now() + delay));
                } else if self.repeat.is_some_and(|(k, _)| k == code) {
                    self.repeat = None;
                }
            }
            4 => {
                let (_serial, now, latched, locked) = (a.u32(), a.u32(), a.u32(), a.u32());
                self.mods = now | latched | locked;
                crate::layout::set_group(a.u32());
            }
            5 => self.rate = (a.i32(), a.i32()),
            _ => {}
        }
    }

    fn press(&mut self, code: u32) {
        let k: Key = key_of(code, self.mods);
        let popup = self.panes.iter().find(|p| p.kind == Kind::Popup);
        let Some(s) = popup.map(|p| p.surface) else {
            return;
        };
        if let Some(ui) = &mut self.ui {
            ui.keys.push(k);
        }
        self.act(s);
    }

    fn pointer(&mut self, op: u16, a: &mut Args) {
        let place = |a: &mut Args| (a.i32() >> 8, a.i32() >> 8);
        let mark = |b: &mut Bar| {
            let over = b.over;
            for p in &mut b.panes {
                p.dirty |= p.surface == over && !matches!(p.kind, Kind::Wall(_));
            }
        };
        match op {
            0 => {
                let (serial, surface) = (a.u32(), a.u32());
                self.over = surface;
                self.at = place(a);
                self.arrow(serial);
                mark(self);
            }
            1 => {
                mark(self);
                self.over = 0;
            }
            2 => {
                let _time = a.u32();
                self.at = place(a);
                mark(self);
            }
            3 => {
                let (_serial, _time, button, down) = (a.u32(), a.u32(), a.u32(), a.u32() == 1);
                let Some(ui) = &mut self.ui else { return };
                match (button, down) {
                    (0x110, true) => (ui.down, ui.click) = (true, 1),
                    (0x110, false) => ui.down = false,
                    (0x111, true) => ui.rclick = true,
                    (0x112, true) => self.middle = true,
                    _ => return,
                }
                self.act(self.over);
                if button == 0x110
                    && !down
                    && let Some(ui) = &mut self.ui
                {
                    ui.held = 0;
                }
            }
            4 => {
                let (_time, axis) = (a.u32(), a.u32());
                if axis == 0 {
                    self.wheel += a.i32() as f64 / 256.0;
                    let lines = (self.wheel / 10.0).trunc();
                    if lines != 0.0 {
                        self.wheel -= lines * 10.0;
                        if let Some(ui) = &mut self.ui {
                            ui.wheel = lines as i32;
                        }
                        self.act(self.over);
                    }
                }
            }
            _ => {}
        }
    }

    /// The usual arrow, of the pointer theme that KWin has.
    fn arrow(&mut self, serial: u32) {
        if self.ids.shapes != 0 {
            let shape = self.wl.id();
            let e = Event::new(self.ids.shapes, 1).u32(shape);
            self.wl.send(e.u32(self.ids.pointer));
            self.wl.send(Event::new(shape, 1).u32(serial).u32(1));
            self.wl.send(Event::new(shape, 0));
        }
    }

    // ---- what is done ----

    /// What `segbar --do` asks for: KWin's shortcuts.
    fn told(&mut self, what: &str) {
        let now = self.knobs.now();
        let v = now.volume.unwrap_or(0.0);
        let step = |v: f32, by: f32| ((v + by) * 20.0).round().clamp(0.0, 20.0) / 20.0;
        match what {
            "menu" => match self.popup {
                Some(_) => return self.close(),
                None => return self.open_menu(),
            },
            "quick" => return self.open(Popup::Quick),
            "up" => self.knobs.go(Do::Volume(step(v, 0.05))),
            "down" => self.knobs.go(Do::Volume(step(v, -0.05))),
            "mute" => self.knobs.go(Do::Muted(!now.muted)),
            "mic" => self.knobs.go(Do::MicOff(!now.mic_off)),
            "out" => return self.leave(Leave::Out),
            _ => return,
        }
        let first = self.sign.replace(Instant::now()).is_none();
        if first {
            self.pane(Kind::Sign);
        }
        self.again();
    }

    /// Programs that came or went since the last look.
    fn new_apps(&mut self) {
        let new = apps::stamp();
        if new != self.apps_stamp {
            self.apps_stamp = new;
            self.apps = apps::load();
            self.pictures.again();
        }
    }

    fn open_menu(&mut self) {
        self.new_apps();
        if let Some(ui) = &mut self.ui {
            ui.focus = draw::FIND;
        }
        self.open(Popup::Menu {
            find: Field::new(""),
            at: 0,
            off: 0,
        });
    }

    fn start_app(&mut self, app: usize) {
        if let Some(a) = self.apps.get(app) {
            start(&a.cmd);
        }
    }

    /// The buttons of the taskbar: the pinned programs, then others that
    /// have windows.
    fn tasks(&self) -> Vec<Task> {
        let by_id = |id: &String| self.apps.iter().position(|a| a.id == *id);
        let mut all: Vec<Task> = self
            .pins
            .iter()
            .filter_map(|p| {
                Some(Task {
                    id: p.clone(),
                    app: Some(by_id(p)?),
                    windows: Vec::new(),
                })
            })
            .collect();
        for (i, w) in self.windows.iter().enumerate() {
            if w.state & NOT_IN_BAR != 0 {
                continue;
            }
            let app = apps::of_window(&self.apps, &w.app);
            let id = app.map_or(w.app.clone(), |a| self.apps[a].id.clone());
            match all.iter_mut().find(|t| t.id == id) {
                Some(t) => t.windows.push(i),
                None => all.push(Task {
                    id,
                    app,
                    windows: vec![i],
                }),
            }
        }
        all
    }

    fn set_state(&mut self, window: usize, which: u32, on: bool) {
        if let Some(w) = self.windows.get(window) {
            let e = Event::new(w.id, 0).u32(which);
            self.wl.send(e.u32(if on { which } else { 0 }));
        }
    }

    fn raise(&mut self, window: usize) {
        self.set_state(window, MINIMIZED, false);
        self.set_state(window, ACTIVE, true);
    }

    fn close_window(&mut self, window: usize) {
        if let Some(w) = self.windows.get(window) {
            self.wl.send(Event::new(w.id, 4));
        }
    }

    /// A program's button was clicked.
    fn click_task(&mut self, t: &Task, x: i32) {
        let state = |i: usize| self.windows[i].state;
        match t.windows[..] {
            [] => {
                if let Some(a) = t.app {
                    self.start_app(a);
                }
            }
            [w] if state(w) & (ACTIVE | MINIMIZED) == ACTIVE => self.set_state(w, MINIMIZED, true),
            [w] => self.raise(w),
            _ => self.open(Popup::Task {
                id: t.id.clone(),
                x,
                all: false,
            }),
        }
    }

    fn pin(&mut self, id: &str) {
        match self.pins.iter().position(|p| p == id) {
            Some(i) => {
                self.pins.remove(i);
            }
            None => self.pins.push(id.into()),
        }
        if let Err(e) = apps::save_pins(&self.pins) {
            eprintln!("segbar: {e}");
        }
    }

    /// Ends the session, or the computer's work: programs are asked to
    /// close first, and may ask what is to be saved.
    fn leave(&mut self, how: Leave) {
        self.close();
        let again = self.leaving.is_some_and(|l| l.0 == how && l.2);
        for i in 0..self.windows.len() {
            if self.windows[i].state & NOT_IN_BAR == 0 && !again {
                self.close_window(i);
            }
        }
        self.leaving = Some((how, Instant::now(), again));
        self.leave_on();
    }

    fn leave_on(&mut self) {
        let Some((how, from, anyway)) = self.leaving else {
            return;
        };
        let open = |w: &&Win| w.state & NOT_IN_BAR == 0;
        let first = self.windows.iter().find(open).map(|w| w.title.clone());
        if let Some(title) = first.filter(|_| !anyway) {
            let long = from.elapsed().as_secs();
            if long == 9 || long == 10 {
                // Then it is done only if it is chosen again, soon.
                self.leaving = Some((how, Instant::now() - Duration::from_secs(11), false));
                let text =
                    format!("Close \"{title}\", or choose it again to leave without saving.");
                self.notes.say("SegOS", "A program is still open", &text);
                self.notes_pane();
            } else if (11..70).contains(&long) {
                self.leaving = Some((how, from, false));
            } else if long >= 70 {
                self.leaving = None;
            }
            return;
        }
        self.leaving = None;
        let what = match how {
            Leave::Out => {
                self.quit = true;
                return;
            }
            Leave::Restart => "reboot",
            Leave::Off => "poweroff",
        };
        let done = Command::new("loginctl").arg(what).status();
        if !done.is_ok_and(|s| s.success()) {
            let text = "The login service refuses. Log out, and choose it there.";
            self.notes.say("SegOS", "That did not work", text);
            self.notes_pane();
        }
    }

    fn lock(&mut self) {
        start("loginctl lock-session \"$XDG_SESSION_ID\" || loginctl lock-session");
    }

    fn update_there(&self) -> bool {
        self.updates.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_starts_with_the_session() {
        let file =
            |more: &str| format!("[Desktop Entry]\nType=Application\nExec=/usr/bin/x\n{more}\n");
        assert!(starts("steam", &file("")));
        assert!(starts("powerdevil", &file("OnlyShowIn=KDE;")));
        assert!(!starts("org.kde.plasmashell", &file("OnlyShowIn=KDE;")));
        assert!(!starts("kaccess", &file("X-KDE-autostart-phase=1")));
        assert!(!starts("x", &file("OnlyShowIn=GNOME;")));
        assert!(!starts("x", &file("NotShowIn=KDE;")));
        assert!(!starts("x", &file("Hidden=true")));
    }

    #[test]
    fn a_plain_look() {
        for t in theme::all(false).iter().chain(theme::all(true)) {
            let p = t.plain();
            assert!(!p.pixel && p.light == t.light && p.accent == t.accent);
            // The words stand out.
            let sum = |c: u32| (c >> 16 & 255) + (c >> 8 & 255) + (c & 255);
            assert!(sum(p.text).abs_diff(sum(p.menu)) > 350);
        }
    }
}
