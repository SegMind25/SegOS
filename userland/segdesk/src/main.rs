//! segdesk: SegOS's desktop. One small process is the Wayland
//! compositor, the window manager and the shell (panel, launcher, task
//! buttons, clock); programs run as ordinary Wayland clients.
//!
//!     segdesk [--socket NAME] [--log] [--run CMD]...
//!     segdesk --snapshot FILE.png [WxH]   (draw the shell, no screen)
//!     segterm [-e COMMAND...]   (or segdesk --term: the terminal)
//!     seginstall [--list | --auto DISK [NAME]]   (the installer)
//!     segos-gamemode on | off | status | run COMMAND...
//!     segos-theme [list | next | NAME]   (pixel, segos, ubuntu, ...)

mod apps;
mod desk;
mod drm;
mod font;
mod gamemode;
mod gfx;
mod input;
mod installer;
mod look;
#[path = "../../../kernel/src/font.rs"]
mod pixfont;
mod png;
mod proto;
mod segterm;
mod shell;
mod sys;
mod term;
mod theme;
mod wire;

use desk::{Client, Desk};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};
use sys::{POLLERR, POLLHUP, POLLIN, PollFd};

/// The shortest time between two frames.
const FRAME: Duration = Duration::from_millis(16);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = args
        .first()
        .map_or("", |a| a.rsplit('/').next().unwrap_or(a));
    if name == "seginstall" || args.get(1).is_some_and(|a| a == "--install") {
        installer::main(&args);
        return;
    }
    if name == "segos-gamemode" {
        gamemode::main(&args);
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
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        let out = args.get(i + 1).cloned().unwrap_or("segdesk.png".into());
        let (w, h) = args
            .get(i + 2)
            .and_then(|s| s.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .unwrap_or((1280, 800));
        let theme = args
            .iter()
            .position(|a| a == "--theme")
            .and_then(|i| args.get(i + 1))
            .and_then(|n| theme::by_id(n));
        snapshot(&out, w, h, args.iter().any(|a| a == "--menu"), theme);
        return;
    }
    if let Err(e) = run(&args) {
        eprintln!("segdesk: {e}");
        std::process::exit(1);
    }
}

/// Draws the desktop with the menu open or not, to a PNG.
fn snapshot(out: &str, w: i32, h: i32, menu: bool, theme: Option<&'static theme::Theme>) {
    let mut d = Desk::new(w, h);
    if let Some(t) = theme {
        d.set_theme(t);
    }
    d.menu = menu.then_some(0);
    d.menu_open = menu;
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
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    std::fs::create_dir_all(&runtime)?;
    let socket = opt("--socket").unwrap_or_else(|| "wayland-1".into());
    let path = format!("{runtime}/{socket}");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;

    let mut screen = drm::Screen::open("/dev/dri/card0")?;
    let mut devices = input::Devices::open();
    let mut d = Desk::new(screen.w, screen.h);
    d.socket = socket.clone();
    d.runtime_dir = runtime.clone();
    d.log = args.iter().any(|a| a == "--log");
    let _ = screen.set_cursor(&shell::cursor_image(d.theme.pixel));
    screen.move_cursor(d.px as i32, d.py as i32);
    for (i, a) in args.iter().enumerate() {
        if a == "--run"
            && let Some(cmd) = args.get(i + 1)
        {
            d.spawn(cmd);
        }
    }
    println!("segdesk: {}x{} on {path}", screen.w, screen.h);

    let mut last_frame = Instant::now() - FRAME;
    let mut last_minute = u64::MAX;
    while !d.quit {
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
        if d.cursor_changed {
            d.cursor_changed = false;
            let _ = screen.set_cursor(&shell::cursor_image(d.theme.pixel));
        }
        let since = last_frame.elapsed();
        if d.dirty && since >= FRAME {
            d.compose();
            screen.present(&d.frame, 0, d.h);
            d.frame_done();
            last_frame = Instant::now();
        }
        flush_all(&mut d);
        let timeout = if d.dirty {
            FRAME.saturating_sub(last_frame.elapsed()).as_millis() as i32
        } else {
            1000
        };

        let mut fds = vec![PollFd {
            fd: listener.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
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
            fds.push(PollFd {
                fd: d.clients[c].fd(),
                events: POLLIN,
                revents: 0,
            });
        }
        sys::wait(&mut fds, timeout)?;

        if fds[0].revents & POLLIN != 0 {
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
                for ev in devices.read(fd).unwrap_or_default() {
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
        d.reap();
    }
    flush_all(&mut d);
    let _ = std::fs::remove_file(&path);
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
