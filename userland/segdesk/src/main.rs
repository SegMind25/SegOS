//! segdesk: SegOS's desktop. One small process is the Wayland
//! compositor, the window manager and the shell (panel, launcher, task
//! buttons, clock); programs run as ordinary Wayland clients.
//!
//!     segdesk [--socket NAME] [--log] [--run CMD]...
//!     segdesk --headless 1280x800 ...   (no screen, for tests)
//!     segdesk --greeter   (as root: the login screen, then the session)
//!     segdesk --snapshot FILE.png [WxH]   (draw the shell, no screen)
//!     segterm [-e COMMAND...]   (or segdesk --term: the terminal)
//!     segfiles, segedit, segview, segcalc, segmonitor, segsettings
//!     seginstall [--list | --auto WHERE [NAME]]   (the installer)
//!     segos-gamemode on | off | status | run COMMAND...
//!     segos-hardware [--all]   (what is in this computer)
//!     segos-theme [list | next | NAME]   (pixel, segos, ubuntu, ...)

mod accounts;
mod apps;
mod archive;
mod bar;
mod battery;
mod buffers;
mod bus;
mod calc;
mod capture;
mod clip;
mod copier;
mod desk;
mod direct;
mod disk;
mod drm;
mod edit;
mod files;
mod font;
mod gamemode;
mod gfx;
mod greeter;
mod hardware;
mod held;
mod iconify;
mod icons;
mod image;
mod input;
mod installer;
mod knobs;
mod layout;
mod live;
mod lock;
mod logind;
mod look;
mod manager;
mod monitor;
mod news;
mod notes;
mod open;
mod pad;
mod pictures;
#[path = "../../../kernel/src/font.rs"]
mod pixfont;
mod plasma;
mod png;
mod proto;
mod quick;
mod radio;
mod segterm;
mod session;
mod sessions;
mod settings;
mod share;
mod sharp;
mod shell;
mod sys;
mod term;
mod theme;
mod ui;
mod view;
mod win;
mod wire;
mod x;
mod zones;

use desk::{Client, Desk};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::process::Command;
use std::time::Instant;
use sys::{POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = args
        .first()
        .map_or("", |a| a.rsplit('/').next().unwrap_or(a));
    let program = match name {
        "segfiles" => Some(files::main as fn(&[String])),
        "segedit" => Some(edit::main as _),
        "segview" => Some(view::main as _),
        "segarchive" => Some(archive::main as _),
        "segcalc" => Some(calc::main as _),
        "segmonitor" => Some(monitor::main as _),
        "segsettings" => Some(settings::main as _),
        "segbar" | "segshot" => Some(bar::main as _),
        "segwin" => Some(win::main as _),
        "segos-files" => Some(manager::main as _),
        "segopen" => Some(open::main as _),
        "segshare" => Some(share::main as _),
        _ => None,
    };
    if let Some(p) = program {
        p(&args);
        return;
    }
    if name == "seginstall" || args.get(1).is_some_and(|a| a == "--install") {
        installer::main(&args);
        return;
    }
    if name == "segos-session" {
        session::main(&args);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--plasma") {
        let dir = args.get(i + 1).map_or(".", |d| d.as_str());
        plasma::write(dir.as_ref()).expect("write");
        return;
    }
    if name == "segos-gamemode" {
        gamemode::main(&args);
        return;
    }
    if name == "segos-hardware" {
        hardware::main(&args);
        return;
    }
    if name == "segos-theme" {
        theme::main(&args);
        return;
    }
    if name == "segterm" || args.get(1).is_some_and(|a| a == "--term") {
        segterm::main(&args);
        return;
    }
    if name == "segx" || args.get(1).is_some_and(|a| a == "--segx") {
        x::main(&args);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        let out = args.get(i + 1).cloned().unwrap_or("segdesk.png".into());
        let (w, h) = args
            .get(i + 2)
            .and_then(|s| s.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .unwrap_or((1280, 800));
        let has = |o: &str| args.iter().any(|a| a == o);
        let theme = args
            .iter()
            .position(|a| a == "--theme")
            .and_then(|i| args.get(i + 1))
            .and_then(|n| theme::by_id(n, has("--light")));
        snapshot(&out, w, h, has("--menu"), has("--login"), theme);
        return;
    }
    let r = if args.iter().any(|a| a == "--greeter") {
        greeter::main()
    } else {
        run(&args)
    };
    if let Err(e) = r {
        eprintln!("segdesk: {e}");
        std::process::exit(1);
    }
}

/// Draws the desktop (with the menu open), or the login screen, to a PNG.
fn snapshot(
    out: &str,
    w: i32,
    h: i32,
    menu: bool,
    login: bool,
    theme: Option<&'static theme::Theme>,
) {
    let mut d = Desk::new(w, h);
    if let Some(t) = theme {
        d.set_theme(t);
    }
    d.menu = menu.then_some(0);
    d.menu_open = menu;
    d.lock = login.then(|| lock::Lock::greeter(None));
    d.compose();
    std::fs::write(out, png::encode(w as u32, h as u32, &d.frame)).expect("write");
}

fn run(args: &[String]) -> std::io::Result<()> {
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", segauth::caller()));
    std::fs::create_dir_all(&runtime)?;
    let socket = opt("--socket").unwrap_or_else(|| "wayland-1".into());
    let path = format!("{runtime}/{socket}");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;

    let size = opt("--headless").and_then(|s| {
        let (w, h) = s.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    let mut screen = match size {
        Some((w, h)) => drm::Screen::without(w, h)?,
        None => drm::Screen::find()?,
    };
    let mut devices = input::Devices::from_session().unwrap_or_else(input::Devices::open);
    let mut d = Desk::new(screen.w, screen.h);
    d.socket = socket.clone();
    d.runtime_dir = runtime.clone();
    d.log = args.iter().any(|a| a == "--log");
    match x::Door::open() {
        Ok(door) => {
            eprintln!("segdesk: X11 programs on {}", door.display);
            d.x11 = Some(door);
        }
        Err(e) => eprintln!("segdesk: X11 programs cannot run: {e}"),
    }
    // (After X11's sockets: what it starts itself must know of them.)
    d.start_bus();
    d.start_helpers();
    d.tell_theme();
    news::watch(&d.news);
    d.cursor_changed = true;
    for (i, a) in args.iter().enumerate() {
        if a == "--run"
            && let Some(cmd) = args.get(i + 1)
        {
            d.spawn(cmd);
        }
    }
    // What this system starts with the desktop.
    let start = std::fs::read_to_string("/etc/segdesk/start").unwrap_or_default();
    for l in start.lines().map(str::trim) {
        if !l.is_empty() && !l.starts_with('#') {
            d.spawn(l);
        }
    }
    println!("segdesk: {}x{} on {path}", screen.w, screen.h);

    let r = serve(&mut d, &mut screen, &mut devices, Some(&listener));
    d.stop_bus();
    let _ = std::fs::remove_file(&path);
    r
}

/// Draws the desktop and answers its input and clients until it quits.
fn serve(
    d: &mut Desk,
    screen: &mut drm::Screen,
    devices: &mut input::Devices,
    listener: Option<&UnixListener>,
) -> std::io::Result<()> {
    // The screen says when it can take the next picture. Those of virtual
    // machines say so at once: there the clock counts too.
    let frame = if screen.flips {
        screen.period * 3 / 4
    } else {
        screen.period
    };
    d.direct.importer = screen.importer();
    sys::in_time();
    let mut last_frame = Instant::now() - frame;
    let mut last_minute = u64::MAX;
    let mut lights = None;
    while !d.quit {
        let waiting = d.check_lock();
        if d.quit {
            break;
        }
        // Redraw when something changed, at most once per FRAME; and once
        // a minute for the clock.
        let minute = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_secs() / 60);
        if minute != last_minute {
            last_minute = minute;
            d.dirty = true;
        }
        d.check_theme();
        d.dirty |= d.battery.look();
        d.dirty |= d.notes.tick();
        if d.level
            .is_some_and(|(t, _)| t.elapsed() > quick::LEVEL_TIME)
        {
            d.level = None;
            d.dirty = true;
        }
        // (One that has no window, or whose window was there before.)
        if d.starting
            .as_ref()
            .is_some_and(|s| s.0.elapsed() > quick::START_TIME)
        {
            d.starting = None;
            d.dirty = true;
        }
        d.check_constraints();
        if d.cursor_changed {
            d.cursor_changed = false;
            let (image, at) = d.pointer_image();
            let _ = screen.set_cursor(&image, at);
            screen.move_cursor(d.px as i32, d.py as i32);
        }
        let ready = screen.flipping().is_none() && last_frame.elapsed() >= frame;
        if d.undrawn() {
            if ready && (d.direct_waits() || d.frames_wait()) {
                d.show_direct(|fb| screen.show(fb));
                d.frame_done();
                last_frame = Instant::now();
            }
        } else if (d.dirty || d.damage.is_some()) && ready {
            let (y0, y1) = d.compose();
            if y0 < y1 {
                screen.present(&d.frame, y0, y1);
                if screen.flipping().is_none() {
                    d.screen_changed();
                }
            }
            d.frame_done();
            last_frame = Instant::now();
            if std::mem::take(&mut d.sleep) {
                // It returns when the machine is awake again. The user's
                // desktop may not write to /sys itself.
                let _ = Command::new("/usr/bin/segauth").arg("suspend").status();
                d.dirty = true;
            }
        }
        d.feed_captures();
        flush_all(d);
        let due = d.dirty || d.damage.is_some() || d.direct_waits() || d.frames_wait();
        let timeout = if screen.flipping().is_some() {
            100
        } else if due {
            let left = frame.saturating_sub(last_frame.elapsed());
            left.as_micros().div_ceil(1000) as i32
        } else if waiting {
            50
        } else {
            1000
        };

        // Without a socket (the login screen): a descriptor poll skips.
        let mut fds = vec![PollFd {
            fd: listener.map_or(-1, |l| l.as_raw_fd()),
            events: POLLIN,
            revents: 0,
        }];
        devices.look_again();
        // (A keyboard may have come since.)
        let now = (d.mods.num, d.mods.caps, devices.devices());
        if lights.as_ref() != Some(&now) {
            devices.lights(now.0, now.1);
            lights = Some(now);
        }
        let input_fds = devices.fds();
        for &fd in &input_fds {
            fds.push(PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            });
        }
        let cids: Vec<u32> = d.clients.keys().copied().collect();
        for c in &cids {
            // One that has not read all it was sent is written to again
            // as soon as it has.
            let more = if d.clients[c].out.is_empty() {
                0
            } else {
                POLLOUT
            };
            let cl = &d.clients[c];
            let read = if cl.drawing.is_some() { 0 } else { POLLIN };
            fds.push(PollFd {
                fd: cl.fd(),
                events: read | more,
                revents: 0,
            });
        }
        // The pictures that the graphics card is drawing.
        let drawn = fds.len();
        let drawing: Vec<(u32, i32)> = (cids.iter())
            .filter_map(|&c| Some((c, d.clients[&c].drawing?)))
            .collect();
        fds.extend(drawing.iter().map(|&(_, fd)| PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        }));
        let x11 = fds.len();
        for fd in d.x11.iter().flat_map(|x| x.fds()) {
            fds.push(PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            });
        }
        let wake = fds.len();
        fds.push(PollFd {
            fd: d.wake.0.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        });
        let flip = fds.len();
        fds.push(PollFd {
            fd: screen.flipping().unwrap_or(-1),
            events: POLLIN,
            revents: 0,
        });
        let iconify = fds.len();
        fds.push(PollFd {
            fd: (d.x11.as_ref())
                .and_then(|x| x.iconify.as_ref())
                .map_or(-1, |l| l.fd()),
            events: POLLIN,
            revents: 0,
        });
        sys::wait(&mut fds, timeout)?;
        if fds[iconify].revents != 0 {
            d.iconify();
        }
        if screen.flipping().is_some() && screen.flipped(fds[flip].revents & POLLIN != 0) {
            d.screen_changed();
        }
        if fds[wake].revents & POLLIN != 0 {
            let _ = std::io::Read::read(&mut &d.wake.0, &mut [0; 256]);
            d.dirty = true;
        }
        if fds[x11..wake].iter().any(|f| f.revents & POLLIN != 0)
            && let Some(x) = &mut d.x11
            && let Err(e) = x.start(&d.socket, &d.runtime_dir)
        {
            eprintln!("segdesk: segx: {e}");
        }

        if fds[0].revents & POLLIN != 0
            && let Some(listener) = listener
        {
            while let Ok((stream, _)) = listener.accept() {
                let _ = stream.set_nonblocking(true);
                let id = d.next_cid;
                d.next_cid += 1;
                d.clients.insert(id, Client::new(id, stream));
            }
        }
        let (px, py) = (d.px as i32, d.py as i32);
        for (i, &fd) in input_fds.iter().enumerate() {
            if fds[1 + i].revents & POLLIN != 0 {
                for ev in devices.read(fd) {
                    d.input(ev);
                }
            }
        }
        if (d.px as i32, d.py as i32) != (px, py) {
            screen.move_cursor(d.px as i32, d.py as i32);
        }
        for (i, c) in cids.iter().enumerate() {
            let re = fds[1 + input_fds.len() + i].revents;
            if re & POLLIN != 0 && !d.read_client(*c)
                || re & (POLLERR | POLLHUP) != 0 && re & POLLIN == 0
            {
                d.drop_client(*c);
            }
        }
        for (i, &(c, _)) in drawing.iter().enumerate() {
            if fds[drawn + i].revents != 0 && d.clients.contains_key(&c) && !d.answer_client(c) {
                d.drop_client(c);
            }
        }
        d.reap();
    }
    flush_all(d);
    Ok(())
}

fn flush_all(d: &mut Desk) {
    let gone: Vec<u32> = d
        .clients
        .values_mut()
        .filter_map(|c| (!c.flush()).then_some(c.id))
        .collect();
    for c in gone {
        d.drop_client(c);
    }
}
