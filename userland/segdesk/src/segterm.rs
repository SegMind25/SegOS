//! segterm: the desktop's terminal. A Wayland client (shared-memory
//! buffers in an xdg toplevel the desktop decorates) around a
//! pseudo-terminal whose other side runs the user's shell; `term` keeps
//! the screen.
//!
//!     segterm [-e COMMAND...]

use crate::buffers::Buffers;
use crate::clip::{self, Clip};
use crate::font::Font;
use crate::gfx::{Canvas, Rect, lerp};
use crate::sharp::{Scale, Sharp};
use crate::sys::{self, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};
use crate::term::{self, Place, Term};
use crate::wire::{Args, Event, messages};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const PX: u16 = 15;
const PAD: i32 = 6;
const FG: u32 = 0xd7dae0;
const BG: u32 = 0x1b1e24;
const CURSOR: u32 = 0x3daee9;

const TIOCSWINSZ: u64 = 0x5414;
const TIOCSCTTY: u64 = 0x540e;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;
const O_NOCTTY: i32 = 0o400;
const O_NONBLOCK: i32 = 0o4000;
/// Two clicks within this time, and this near, are a double one.
const DOUBLE: Duration = Duration::from_millis(400);

const MONO: &str = "DejaVuSansMono";
const MONO_BOLD: &str = "DejaVuSansMono-Bold";

unsafe extern "C" {
    fn setsid() -> i32;
}

/// The Wayland connection.
pub(crate) struct Wl {
    pub(crate) sock: UnixStream,
    pub(crate) next: u32,
    pub(crate) out: Vec<u8>,
    pub(crate) inbuf: Vec<u8>,
    pub(crate) fds: Vec<i32>,
}

impl Wl {
    pub(crate) fn connect() -> io::Result<Wl> {
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or("/run/user/0".into());
        let name = std::env::var("WAYLAND_DISPLAY").unwrap_or("wayland-0".into());
        let path = if name.starts_with('/') {
            name
        } else {
            format!("{dir}/{name}")
        };
        Ok(Wl {
            sock: UnixStream::connect(path)?,
            next: 2,
            out: Vec::new(),
            inbuf: Vec::new(),
            fds: Vec::new(),
        })
    }
    pub(crate) fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }
    pub(crate) fn send(&mut self, e: Event) {
        self.out.extend_from_slice(&e.finish());
    }
    pub(crate) fn flush(&mut self, fds: &[i32]) -> io::Result<()> {
        let fd = self.sock.as_raw_fd();
        let mut at = 0;
        let mut first = true;
        while at < self.out.len() {
            let pass: &[i32] = if first { fds } else { &[] };
            match sys::send_with_fds(fd, &self.out[at..], pass) {
                Ok(n) => {
                    at += n;
                    first = false;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let mut p = [PollFd {
                        fd,
                        events: 4, // POLLOUT
                        revents: 0,
                    }];
                    sys::wait(&mut p, 1000)?;
                }
                Err(e) => return Err(e),
            }
        }
        self.out.clear();
        Ok(())
    }
    /// Reads what arrived; Ok(false) when the desktop went away.
    pub(crate) fn read(&mut self) -> io::Result<bool> {
        let mut buf = [0u8; 8192];
        match sys::recv_with_fds(self.sock.as_raw_fd(), &mut buf, &mut self.fds) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.inbuf.extend_from_slice(&buf[..n]);
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(true),
            Err(e) => Err(e),
        }
    }
}

#[derive(Default)]
struct Ids {
    registry: u32,
    compositor: u32,
    shm: u32,
    wm: u32,
    seat: u32,
    surface: u32,
    xsurface: u32,
    toplevel: u32,
    keyboard: u32,
    pointer: u32,
    frame: u32,
    sync: u32,
    frames: u32,
}

struct App {
    wl: Wl,
    ids: Ids,
    term: Term,
    pty: File,
    child: Child,
    font: Font,
    bold: Font,
    cw: i32,
    ch: i32,
    base: i32,
    /// The window's size, and the one the desktop asked for.
    w: i32,
    h: i32,
    want: Option<(i32, i32)>,
    configured: bool,
    bufs: Buffers,
    sharp: Sharp,
    scale: Scale,
    dirty: bool,
    focused: bool,
    mods: u32,
    repeat: Option<(u32, Instant)>,
    repeat_rate: (i32, i32),
    wheel: f64,
    clip: Clip,
    serial: u32,
    /// The pointer, in the window.
    at: (i32, i32),
    /// What the mouse selected: from where it was pressed to where it is,
    /// each a piece (a letter's place, a word, a line).
    sel: Option<[[Place; 2]; 2]>,
    /// The selected text: a selection goes when a program writes over it.
    chosen: String,
    selecting: bool,
    /// The last press, and how many came right after each other.
    pressed: (Instant, (i32, i32), u32),
    /// What the program has not taken yet.
    typed: Vec<u8>,
    done: bool,
}

pub fn main(args: &[String]) {
    if let Err(e) = run(args) {
        eprintln!("segterm: {e}");
        std::process::exit(1);
    }
}

fn shell_command(args: &[String]) -> Command {
    if let Some(i) = args.iter().position(|a| a == "-e")
        && i + 1 < args.len()
    {
        let mut c = Command::new(&args[i + 1]);
        c.args(&args[i + 2..]);
        return c;
    }
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| std::path::Path::new(s).exists())
        .or_else(|| {
            ["/bin/bash", "/bin/sh"]
                .into_iter()
                .find(|s| std::path::Path::new(s).exists())
                .map(String::from)
        })
        .unwrap_or("/bin/sh".into());
    let mut c = Command::new(&shell);
    c.arg("-l");
    c
}

/// A new pseudo-terminal running `cmd` on its slave side.
fn spawn(mut cmd: Command) -> io::Result<(File, Child)> {
    let master = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOCTTY | O_NONBLOCK)
        .open("/dev/ptmx")?;
    let mfd = master.as_raw_fd();
    sys::ioctl_bytes(mfd, TIOCSPTLCK, &mut 0i32.to_ne_bytes())?;
    let mut n = [0u8; 4];
    sys::ioctl_bytes(mfd, TIOCGPTN, &mut n)?;
    let name = format!("/dev/pts/{}", u32::from_ne_bytes(n));
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOCTTY)
        .open(&name)?;
    let home = std::env::var("HOME").unwrap_or("/root".into());
    cmd.stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .current_dir(home);
    unsafe {
        cmd.pre_exec(|| {
            setsid();
            sys::ioctl_int(0, TIOCSCTTY, 0)?;
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    Ok((master, child))
}

fn run(args: &[String]) -> io::Result<()> {
    // The pixel theme's bitmap font is monospaced too, and always here.
    let pixel = crate::theme::saved().pixel && !crate::theme::beside_kde();
    let (font, bold) = match Font::named(MONO) {
        Some(f) if !pixel => {
            let b = Font::named(MONO_BOLD).unwrap_or_else(|| Font::named(MONO).unwrap());
            (f, b)
        }
        _ => (Font::pixel(false), Font::pixel(true)),
    };
    let mut font = font;
    let cw = font.glyph('M', PX).advance.round() as i32;
    let ch = (PX as f32 * 1.25).round() as i32;
    let base = (PX as f32 * 0.95).round() as i32;
    let (cols, rows) = (90, 28);
    let wl = Wl::connect()?;
    let (pty, child) = spawn(shell_command(args))?;
    let mut app = App {
        wl,
        ids: Ids::default(),
        term: Term::new(cols, rows),
        pty,
        child,
        font,
        bold,
        cw,
        ch,
        base,
        w: cols as i32 * cw + 2 * PAD,
        h: rows as i32 * ch + 2 * PAD,
        want: None,
        configured: false,
        bufs: Buffers::default(),
        sharp: Sharp::default(),
        scale: Scale::default(),
        dirty: true,
        focused: false,
        mods: 0,
        repeat: None,
        repeat_rate: (25, 400),
        wheel: 0.0,
        clip: Clip::default(),
        serial: 0,
        at: (0, 0),
        sel: None,
        chosen: String::new(),
        selecting: false,
        pressed: (Instant::now(), (-99, 0), 0),
        typed: Vec::new(),
        done: false,
    };
    app.set_winsize();
    app.start()?;
    app.event_loop()
}

impl App {
    fn start(&mut self) -> io::Result<()> {
        let wl = &mut self.wl;
        self.ids.registry = wl.id();
        self.ids.sync = wl.id();
        wl.send(Event::new(1, 1).u32(self.ids.registry));
        wl.send(Event::new(1, 0).u32(self.ids.sync));
        wl.flush(&[])?;
        // The globals come before the sync's answer.
        while self.ids.sync != 0 {
            self.wait_events(-1)?;
        }
        if self.ids.compositor == 0 || self.ids.shm == 0 || self.ids.wm == 0 {
            return Err(io::Error::other("the desktop lacks a needed global"));
        }
        self.clip.start(&mut self.wl, self.ids.seat);
        let wl = &mut self.wl;
        self.ids.surface = wl.id();
        self.ids.xsurface = wl.id();
        self.ids.toplevel = wl.id();
        wl.send(Event::new(self.ids.compositor, 0).u32(self.ids.surface));
        wl.send(
            Event::new(self.ids.wm, 2)
                .u32(self.ids.xsurface)
                .u32(self.ids.surface),
        );
        wl.send(Event::new(self.ids.xsurface, 1).u32(self.ids.toplevel));
        self.scale = self.sharp.surface(wl, self.ids.surface);
        wl.send(Event::new(self.ids.toplevel, 2).string("Terminal"));
        wl.send(Event::new(self.ids.toplevel, 3).string("segterm"));
        if self.ids.frames != 0 {
            let frame = wl.id();
            let new = Event::new(self.ids.frames, 1);
            wl.send(new.u32(frame).u32(self.ids.toplevel));
            wl.send(Event::new(frame, 1).u32(2));
        }
        wl.send(Event::new(self.ids.surface, 6));
        wl.flush(&[])
    }

    fn set_winsize(&self) {
        let ws: [u16; 4] = [
            self.term.rows as u16,
            self.term.cols as u16,
            self.w as u16,
            self.h as u16,
        ];
        let mut b = [0u8; 8];
        for (i, v) in ws.iter().enumerate() {
            b[i * 2..i * 2 + 2].copy_from_slice(&v.to_ne_bytes());
        }
        let _ = sys::ioctl_bytes(self.pty.as_raw_fd(), TIOCSWINSZ, &mut b);
    }

    /// Reads and handles the desktop's events (waiting up to `timeout`).
    fn wait_events(&mut self, timeout: i32) -> io::Result<()> {
        let mut p = [PollFd {
            fd: self.wl.sock.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        sys::wait(&mut p, timeout)?;
        if p[0].revents != 0 {
            if !self.wl.read()? {
                self.done = true;
            }
            self.dispatch();
        }
        Ok(())
    }

    fn dispatch(&mut self) {
        let (msgs, used) = messages(&self.wl.inbuf);
        self.wl.inbuf.drain(..used);
        for (obj, op, body) in msgs {
            self.event(obj, op, &body);
        }
    }

    fn bind(&mut self, name: u32, iface: &str, ver: u32) -> u32 {
        let id = self.wl.id();
        self.wl.send(
            Event::new(self.ids.registry, 0)
                .u32(name)
                .string(iface)
                .u32(ver)
                .u32(id),
        );
        id
    }

    fn event(&mut self, obj: u32, op: u16, body: &[u8]) {
        let mut a = Args::new(body);
        if self.clip.event(&mut self.wl, obj, op, &mut a) {
            return;
        }
        if self.scale.event(obj, op, &mut a) {
            self.dirty = true;
            return;
        }
        let ids = &self.ids;
        if obj == 1 {
            if op == 0 {
                let (o, code) = (a.u32(), a.u32());
                eprintln!("segterm: protocol error on {o} ({code}): {:?}", a.string());
                self.done = true;
            }
        } else if obj == ids.registry && op == 0 {
            let (name, iface, ver) = (a.u32(), a.string().unwrap_or_default(), a.u32());
            match iface.as_str() {
                "wl_compositor" => self.ids.compositor = self.bind(name, &iface, ver.min(4)),
                "wl_shm" => self.ids.shm = self.bind(name, &iface, 1),
                "xdg_wm_base" => self.ids.wm = self.bind(name, &iface, ver.min(2)),
                "zxdg_decoration_manager_v1" => self.ids.frames = self.bind(name, &iface, 1),
                "wl_seat" if self.ids.seat == 0 => {
                    self.ids.seat = self.bind(name, &iface, ver.min(5))
                }
                "wl_data_device_manager" => self.clip.manager = self.bind(name, &iface, ver.min(3)),
                clip::MARKED => self.clip.marked.manager = self.bind(name, &iface, 1),
                other => {
                    if self.sharp.slot(other).is_some() {
                        let id = self.bind(name, &iface, 1);
                        self.sharp.slot(other).into_iter().for_each(|s| *s = id);
                    }
                }
            }
        } else if obj == ids.sync && op == 0 {
            self.ids.sync = 0;
        } else if obj == ids.frame && op == 0 {
            self.ids.frame = 0;
        } else if obj == ids.wm && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(self.ids.wm, 3).u32(serial));
        } else if obj == ids.xsurface && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(self.ids.xsurface, 4).u32(serial));
            self.configured = true;
            if let Some((w, h)) = self.want.take() {
                self.resize(w, h);
            }
            self.dirty = true;
        } else if obj == ids.toplevel {
            match op {
                0 => {
                    let (w, h) = (a.i32(), a.i32());
                    if w > 0 && h > 0 {
                        self.want = Some((w, h));
                    }
                }
                1 => self.done = true,
                _ => {}
            }
        } else if obj == ids.seat && op == 0 {
            let caps = a.u32();
            if caps & 2 != 0 && self.ids.keyboard == 0 {
                self.ids.keyboard = self.wl.id();
                let id = self.ids.keyboard;
                self.wl.send(Event::new(self.ids.seat, 1).u32(id));
            }
            if caps & 1 != 0 && self.ids.pointer == 0 {
                self.ids.pointer = self.wl.id();
                let id = self.ids.pointer;
                self.wl.send(Event::new(self.ids.seat, 0).u32(id));
            }
        } else if obj == ids.keyboard {
            match op {
                0 => {
                    if !self.wl.fds.is_empty() {
                        crate::layout::from_keymap(self.wl.fds.remove(0));
                    }
                }
                1 => {
                    self.focused = true;
                    self.dirty = true;
                }
                2 => {
                    self.focused = false;
                    self.repeat = None;
                    self.dirty = true;
                }
                3 => {
                    let (serial, _time, key, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                    self.serial = serial;
                    self.key(key, state == 1);
                }
                4 => {
                    let (_serial, dep, latched, locked) = (a.u32(), a.u32(), a.u32(), a.u32());
                    self.mods = dep | latched | locked;
                    crate::layout::set_group(a.u32());
                }
                5 => {
                    let (rate, delay) = (a.i32(), a.i32());
                    self.repeat_rate = (rate, delay);
                }
                _ => {}
            }
        } else if obj == ids.pointer && matches!(op, 0 | 2) {
            // Entered (serial, surface) or moved (time), then where to.
            let _ = (a.u32(), op == 0 && a.u32() != 0);
            self.at = (a.i32() >> 8, a.i32() >> 8);
            if self.selecting {
                // Above and below the window there may be more.
                if self.at.1 < 0 {
                    self.term.scroll_view(1);
                } else if self.at.1 >= self.h {
                    self.term.scroll_view(-1);
                }
                let to = self.piece();
                if let Some(s) = &mut self.sel {
                    s[1] = to;
                }
                self.dirty = true;
            }
        } else if obj == ids.pointer && op == 3 {
            let (serial, _time, button, state) = (a.u32(), a.u32(), a.u32(), a.u32());
            self.serial = serial;
            match (button, state) {
                (0x110, 1) => {
                    let (then, at, n) = self.pressed;
                    let near = (at.0 - self.at.0).abs() + (at.1 - self.at.1).abs() < 6;
                    let n = if near && then.elapsed() < DOUBLE {
                        n % 3 + 1
                    } else {
                        1
                    };
                    self.pressed = (Instant::now(), self.at, n);
                    // With Shift, the selection goes on to here.
                    let here = self.piece();
                    self.sel = match self.sel {
                        Some([a, _]) if self.mods & 1 != 0 => Some([a, here]),
                        _ => Some([here; 2]),
                    };
                    self.selecting = true;
                    self.dirty = true;
                }
                (0x110, _) => {
                    self.selecting = false;
                    self.chosen = self.selected();
                    if self.chosen.is_empty() {
                        self.sel = None;
                    }
                    let (wl, serial) = (&mut self.wl, self.serial);
                    self.clip.marked.put(wl, serial, self.chosen.clone());
                    self.dirty = true;
                }
                (0x112, 1) => {
                    let text = self.clip.paste_marked(&mut self.wl);
                    self.paste(text);
                }
                // The right button copies what is selected, else pastes.
                (0x111, 1) if self.sel.is_some() => {
                    self.copy();
                    self.sel = None;
                    self.dirty = true;
                }
                (0x111, 1) => {
                    let text = self.clip.paste(&mut self.wl);
                    self.paste(text);
                }
                _ => {}
            }
        } else if obj == ids.pointer && op == 4 {
            let (_time, axis) = (a.u32(), a.u32());
            let v = a.i32() as f64 / 256.0;
            if axis == 0 {
                self.wheel += v;
                let lines = (self.wheel / 10.0).trunc();
                if lines != 0.0 {
                    self.wheel -= lines * 10.0;
                    self.term.scroll_view(-(lines as isize) * 3);
                    self.dirty = true;
                }
            }
        } else if op == 0 {
            self.bufs.released(obj);
        }
    }

    fn resize(&mut self, w: i32, h: i32) {
        if (w, h) == (self.w, self.h) {
            return;
        }
        self.w = w;
        self.h = h;
        let cols = ((w - 2 * PAD) / self.cw).max(2) as usize;
        let rows = ((h - 2 * PAD) / self.ch).max(2) as usize;
        self.term.resize(cols, rows);
        // (The lines may be other ones now.)
        self.sel = None;
        self.set_winsize();
        self.dirty = true;
    }

    /// The cell under the pointer.
    fn cell(&self) -> (usize, usize) {
        let x = ((self.at.0 - PAD).max(0) + self.cw / 2) / self.cw;
        let y = (self.at.1 - PAD).max(0) / self.ch;
        (
            (x as usize).min(self.term.cols),
            (y as usize).min(self.term.rows - 1),
        )
    }

    /// What a click here selects: a place between letters, with the second
    /// click a word, with the third a line.
    fn piece(&self) -> [Place; 2] {
        let (x, y) = self.cell();
        let line = self.term.line_at(y);
        match self.pressed.2 {
            2 => {
                let x = (self.at.0 - PAD).max(0) / self.cw;
                let last = self.term.cols - 1;
                self.term.word(((x as usize).min(last), line))
            }
            3 => [(0, line), (self.term.cols, line)],
            _ => [(x, line); 2],
        }
    }

    /// The selection, its first place first.
    fn range(&self) -> Option<[Place; 2]> {
        let [a, b] = self.sel?;
        let order = |p: &Place| (p.1, p.0);
        let all = [a[0], a[1], b[0], b[1]];
        let first = all.into_iter().min_by_key(order)?;
        Some([first, all.into_iter().max_by_key(order)?])
    }

    fn selected(&self) -> String {
        let r = self.range().filter(|r| r[0] != r[1]);
        r.map_or(String::new(), |[a, b]| self.term.text(a, b))
    }

    fn copy(&mut self) {
        let text = self.selected();
        self.clip.copy(&mut self.wl, self.serial, text);
    }

    fn paste(&mut self, text: Option<String>) {
        let Some(s) = text else { return };
        // (Its Escape could end the bracket early, other control characters
        // are as keys that stop or end programs.)
        let s = s.replace("\r\n", "\r").replace('\n', "\r");
        let s: String = s
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\r' | '\t'))
            .collect();
        let s = if self.term.bracketed_paste {
            format!("\x1b[200~{s}\x1b[201~")
        } else {
            s
        };
        self.term.view = 0;
        self.write_pty(s.as_bytes());
    }

    /// What does not fit now goes later: a program that gets more than it
    /// takes may be waiting for us to read what it says.
    fn write_pty(&mut self, data: &[u8]) {
        self.typed.extend_from_slice(data);
        while !self.typed.is_empty() {
            match self.pty.write(&self.typed) {
                Ok(n) if n > 0 => {
                    self.typed.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                _ => self.typed.clear(),
            }
        }
    }

    fn key(&mut self, key: u32, down: bool) {
        if !down {
            if self.repeat.is_some_and(|(k, _)| k == key) {
                self.repeat = None;
            }
            return;
        }
        let shift = self.mods & 1 != 0;
        // Shift+PageUp/PageDown scroll back.
        if shift && (key == 104 || key == 109) {
            let page = (self.term.rows / 2) as isize;
            self.term.scroll_view(if key == 104 { page } else { -page });
            self.dirty = true;
            return;
        }
        // Control+Shift+C and V.
        if shift && self.mods & 4 != 0 && matches!(key, 46 | 47) {
            if key == 46 {
                self.copy();
            } else {
                let text = self.clip.paste(&mut self.wl);
                self.paste(text);
            }
            return;
        }
        // Control+Insert and Shift+Insert, as in other programs.
        if key == 110 && self.mods & 0xd == 4 {
            return self.copy();
        }
        if key == 110 && self.mods & 0xd == 1 {
            let text = self.clip.paste(&mut self.wl);
            return self.paste(text);
        }
        let bytes = key_bytes(key, self.mods, self.term.app_cursor);
        if bytes.is_empty() {
            return;
        }
        if self.term.view != 0 {
            self.term.view = 0;
            self.dirty = true;
        }
        self.write_pty(&bytes);
        if self.repeat_rate.0 > 0 {
            let delay = Duration::from_millis(self.repeat_rate.1.max(0) as u64);
            self.repeat = Some((key, Instant::now() + delay));
        }
    }

    fn event_loop(&mut self) -> io::Result<()> {
        let mut buf = vec![0u8; 65536];
        while !self.done {
            self.wl.flush(&[])?;
            let timeout = match self.repeat {
                Some((_, at)) => at
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(1000) as i32,
                None => -1,
            };
            let mut p = [
                PollFd {
                    fd: self.wl.sock.as_raw_fd(),
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: self.pty.as_raw_fd(),
                    events: if self.typed.is_empty() {
                        POLLIN
                    } else {
                        POLLIN | POLLOUT
                    },
                    revents: 0,
                },
            ];
            sys::wait(&mut p, timeout)?;
            if p[0].revents != 0 {
                if !self.wl.read()? {
                    break;
                }
                self.dispatch();
            }
            if p[1].revents & POLLIN != 0 {
                match self.pty.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        self.term.feed(&buf[..n]);
                        if self.sel.is_some() && !self.selecting && self.selected() != self.chosen {
                            self.sel = None;
                        }
                        let reply = std::mem::take(&mut self.term.reply);
                        if !reply.is_empty() {
                            self.write_pty(&reply);
                        }
                        if let Some(t) = self.term.title.take() {
                            let id = self.ids.toplevel;
                            self.wl.send(Event::new(id, 2).string(&t));
                        }
                        self.dirty = true;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    _ => break,
                }
            } else if p[1].revents & (POLLHUP | POLLERR) != 0 {
                break;
            }
            if p[1].revents & POLLOUT != 0 {
                self.write_pty(&[]);
            }
            if let Some((key, at)) = self.repeat
                && Instant::now() >= at
            {
                let bytes = key_bytes(key, self.mods, self.term.app_cursor);
                self.write_pty(&bytes);
                let every = 1000 / self.repeat_rate.0.max(1) as u64;
                self.repeat = Some((key, at + Duration::from_millis(every)));
            }
            if self.dirty && self.configured && self.ids.frame == 0 {
                self.draw()?;
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(())
    }

    fn draw(&mut self) -> io::Result<()> {
        let mut bufs = std::mem::take(&mut self.bufs);
        let (bw, bh) = self.scale.size(self.w, self.h);
        let buffer = match bufs.take(&mut self.wl, self.ids.shm, bw, bh) {
            Ok(Some(b)) => {
                self.paint(&mut Canvas::scaled(self.w, self.h, self.scale.k, b.px()));
                Some(b.id)
            }
            Ok(None) => None, // it draws when one comes back
            Err(e) => return Err(e),
        };
        self.bufs = bufs;
        let Some(buffer) = buffer else {
            return Ok(());
        };
        let s = self.ids.surface;
        self.ids.frame = self.wl.id();
        let frame = self.ids.frame;
        self.scale.show(&mut self.wl, self.w, self.h);
        self.wl.send(Event::new(s, 1).u32(buffer).i32(0).i32(0));
        self.wl
            .send(Event::new(s, 2).i32(0).i32(0).i32(self.w).i32(self.h));
        self.wl.send(Event::new(s, 3).u32(frame));
        self.wl.send(Event::new(s, 6));
        self.dirty = false;
        Ok(())
    }

    fn paint(&mut self, c: &mut Canvas) {
        c.fill(Rect::new(0, 0, c.w, c.h), BG | 0xff00_0000);
        let sel = self.range();
        let t = &self.term;
        let show_cursor = t.cursor_visible && t.view == 0;
        let mut s = [0u8; 4];
        for y in 0..t.rows {
            let py = PAD + y as i32 * self.ch;
            for x in 0..t.cols {
                let cell = t.shown(x, y);
                let px = PAD + x as i32 * self.cw;
                let mut fg = if cell.fg == term::DEFAULT {
                    FG
                } else {
                    cell.fg
                };
                if cell.attr & term::BOLD != 0 {
                    // Bold of the eight basic colours is their bright form.
                    for i in 0..8 {
                        if fg == term::palette(i) {
                            fg = term::palette(i + 8);
                        }
                    }
                }
                let mut bg = if cell.bg == term::DEFAULT {
                    BG
                } else {
                    cell.bg
                };
                if cell.attr & term::REVERSE != 0 {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.attr & term::DIM != 0 {
                    fg = lerp(fg, bg, 100);
                }
                if let Some([a, b]) = sel
                    && (t.line_at(y), x) >= (a.1, a.0)
                    && (t.line_at(y), x) < (b.1, b.0)
                {
                    bg = lerp(BG, CURSOR, 110) & 0xff_ffff;
                }
                let cursor_here = show_cursor && x == t.x && y == t.y;
                if cursor_here && self.focused {
                    bg = CURSOR;
                    fg = BG;
                }
                let r = Rect::new(px, py, self.cw, self.ch);
                if bg != BG {
                    c.fill(r, bg | 0xff00_0000);
                }
                if cursor_here && !self.focused {
                    outline(c, r, CURSOR);
                }
                if cell.ch != ' ' {
                    let f = if cell.attr & term::BOLD != 0 {
                        &mut self.bold
                    } else {
                        &mut self.font
                    };
                    c.text(
                        f,
                        PX,
                        px,
                        py + self.base,
                        cell.ch.encode_utf8(&mut s),
                        fg | 0xff00_0000,
                    );
                }
                if cell.attr & term::UNDERLINE != 0 {
                    c.fill(
                        Rect::new(px, py + self.base + 2, self.cw, 1),
                        fg | 0xff00_0000,
                    );
                }
            }
        }
        // Where the view is in the history, while scrolled back.
        if t.view > 0 {
            let total = (t.history.len() + t.rows) as i32;
            let track = c.h - 2 * PAD;
            let len = (track * t.rows as i32 / total).max(20);
            let pos =
                (track - len) * (t.history.len() - t.view) as i32 / t.history.len().max(1) as i32;
            c.round_rect(Rect::new(c.w - 5, PAD + pos, 3, len), 1, 0xb0ff_ffff);
        }
    }
}

fn outline(c: &mut Canvas, r: Rect, color: u32) {
    let color = color | 0xff00_0000;
    c.fill(Rect::new(r.x, r.y, r.w, 1), color);
    c.fill(Rect::new(r.x, r.y + r.h - 1, r.w, 1), color);
    c.fill(Rect::new(r.x, r.y, 1, r.h), color);
    c.fill(Rect::new(r.x + r.w - 1, r.y, 1, r.h), color);
}

/// The character a key types, if it types one.
pub(crate) fn key_char(key: u32, mods: u32) -> Option<char> {
    let bytes = key_bytes(key, mods & !0xc, false);
    let c = std::str::from_utf8(&bytes).ok()?.chars().next()?;
    (!c.is_control()).then_some(c)
}

/// The key that a keypad's key is without Num Lock: an arrow, Home, ...
pub(crate) fn keypad(key: u32, mods: u32) -> u32 {
    const PLAIN: [u32; 13] = [102, 103, 104, 74, 105, 0, 106, 78, 107, 108, 109, 110, 111];
    match key {
        71..=83 if mods & 16 == 0 => PLAIN[(key - 71) as usize],
        k => k,
    }
}

/// What a key sends, with the modifiers' mask (Shift 1, Caps Lock 2,
/// Control 4, Alt 8, Num Lock 16, AltGr 128).
pub(crate) fn key_bytes(key: u32, mods: u32, app_cursor: bool) -> Vec<u8> {
    let key = keypad(key, mods);
    let shift = mods & 1 != 0;
    let ctrl = mods & 4 != 0;
    let alt = mods & 8 != 0;
    let csi = |s: &str| format!("\x1b[{s}").into_bytes();
    let ss3 = |c: char| {
        if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    // Modified cursor keys: ESC [ 1 ; m X.
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let arrow = |c: char| {
        if m > 1 {
            csi(&format!("1;{m}{c}"))
        } else {
            ss3(c)
        }
    };
    let tilde = |n: u8| {
        if m > 1 {
            csi(&format!("{n};{m}~"))
        } else {
            csi(&format!("{n}~"))
        }
    };
    let mut out = match key {
        57 => {
            if ctrl {
                vec![0]
            } else {
                vec![b' ']
            }
        }
        14 if ctrl => vec![8],
        15 if shift => csi("Z"),
        103 => arrow('A'),
        108 => arrow('B'),
        106 => arrow('C'),
        105 => arrow('D'),
        102 => arrow('H'),
        107 => arrow('F'),
        110 => tilde(2),
        111 => tilde(3),
        104 => tilde(5),
        109 => tilde(6),
        59..=62 => {
            let c = (b'P' + (key - 59) as u8) as char;
            if m > 1 {
                csi(&format!("1;{m}{c}"))
            } else {
                format!("\x1bO{c}").into_bytes()
            }
        }
        63..=68 => tilde([15, 17, 18, 19, 20, 21][(key - 63) as usize]),
        87 => tilde(23),
        88 => tilde(24),
        96 => b"\r".to_vec(),
        98 => b"/".to_vec(),
        55 => b"*".to_vec(),
        74 => b"-".to_vec(),
        78 => b"+".to_vec(),
        // The keypad's digits and point.
        71..=83 => vec![b"789-456+1230."[(key - 71) as usize]],
        // Those that type nothing but these on every keyboard.
        1 => vec![0x1b],
        14 => vec![0x7f],
        15 => vec![b'\t'],
        28 => vec![b'\r'],
        k => match crate::layout::typed(k, mods) {
            Some(c) if ctrl => {
                // (AZERTY's digits have Shift: the key counts.)
                let c = match k {
                    2..=11 if !c.is_ascii_alphanumeric() && !"@[\\]^_-/?".contains(c) => {
                        b"1234567890"[(k - 2) as usize]
                    }
                    _ => c as u32 as u8,
                };
                vec![match c {
                    b'a'..=b'z' | b'A'..=b'Z' => c.to_ascii_lowercase() - b'a' + 1,
                    b'@' | b'2' | b' ' => 0,
                    b'[' | b'3' => 0x1b,
                    b'\\' | b'4' => 0x1c,
                    b']' | b'5' => 0x1d,
                    b'^' | b'6' => 0x1e,
                    b'_' | b'-' | b'7' => 0x1f,
                    b'/' => 0x1f,
                    b'8' | b'?' => 0x7f,
                    _ => c,
                }]
            }
            Some(c) => c.to_string().into_bytes(),
            None => Vec::new(),
        },
    };
    if alt && matches!(out[..], [_]) {
        out.insert(0, 0x1b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::key_bytes;

    #[test]
    fn keys() {
        assert_eq!(key_bytes(30, 0, false), b"a");
        assert_eq!(key_bytes(30, 1, false), b"A");
        assert_eq!(key_bytes(30, 2, false), b"A");
        assert_eq!(key_bytes(46, 4, false), b"\x03");
        assert_eq!(key_bytes(30, 8, false), b"\x1ba");
        assert_eq!(key_bytes(28, 0, false), b"\r");
        assert_eq!(key_bytes(14, 0, false), b"\x7f");
        assert_eq!(key_bytes(103, 0, false), b"\x1b[A");
        assert_eq!(key_bytes(103, 0, true), b"\x1bOA");
        assert_eq!(key_bytes(106, 4, false), b"\x1b[1;5C");
        assert_eq!(key_bytes(111, 0, false), b"\x1b[3~");
        assert_eq!(key_bytes(2, 1, false), b"!");
        assert_eq!(key_bytes(43, 0, false), b"\\");
        assert_eq!(key_bytes(41, 1, false), b"~");
        // The keypad, with Num Lock and without.
        assert_eq!(key_bytes(79, 16, false), b"1");
        assert_eq!(key_bytes(72, 0, false), b"\x1b[A");
    }
}
