//! segx: an X11 server for the programs that do not speak Wayland. Each
//! of their windows is a window of SegOS's desktop: segx is a program of
//! the desktop's like any other, and to X11 programs the server and the
//! window manager in one. The desktop starts it when the first of them
//! connects.
//!
//!     segx [--fd N]... [--display N] [--screen WxH]
//!
//! (With `--screen`: without a desktop, to try it on another Linux.)

mod atoms;
mod draw;
mod ext;
mod glx;
mod input;
mod present;
mod region;
mod render;
mod req;
mod way;
mod xkb;

use crate::gfx::Rect;
use crate::sys::{self, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};
use atoms::Atoms;
use draw::{Gc, Image, Pic, Target};
use region::Region;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub type Xid = u32;
/// A client's number: its ids begin at `number << 21`. 0 is the server.
pub type Cid = u32;

pub const ROOT: Xid = 0x100;
pub const COLORMAP: Xid = 0x20;
pub const VISUAL: u32 = 0x21;
pub const VISUAL_ARGB: u32 = 0x22;
/// The server's own window: the window manager's mark, and the owner of
/// what other programs copied.
pub const OWN: Xid = 0x101;

/// Event masks.
pub mod mask {
    pub const KEY_PRESS: u32 = 1;
    pub const KEY_RELEASE: u32 = 2;
    pub const BUTTON_PRESS: u32 = 4;
    pub const BUTTON_RELEASE: u32 = 8;
    pub const ENTER: u32 = 0x10;
    pub const LEAVE: u32 = 0x20;
    pub const MOTION: u32 = 0x40;
    pub const BUTTON_MOTION: u32 = 0x2000;
    pub const EXPOSURE: u32 = 0x8000;
    pub const VISIBILITY: u32 = 0x1_0000;
    pub const STRUCTURE: u32 = 0x2_0000;
    pub const SUBSTRUCTURE: u32 = 0x8_0000;
    pub const REDIRECT: u32 = 0x10_0000;
    pub const FOCUS: u32 = 0x20_0000;
    pub const PROPERTY: u32 = 0x40_0000;
}

/// What a request can fail with: the error's code and the value it names.
pub type Fail = (u8, u32);
pub type Res<T = ()> = Result<T, Fail>;

pub mod err {
    pub const REQUEST: u8 = 1;
    pub const VALUE: u8 = 2;
    pub const WINDOW: u8 = 3;
    pub const PIXMAP: u8 = 4;
    pub const ATOM: u8 = 5;
    pub const CURSOR: u8 = 6;
    pub const FONT: u8 = 7;
    pub const MATCH: u8 = 8;
    pub const DRAWABLE: u8 = 9;
    pub const ACCESS: u8 = 10;
    pub const ALLOC: u8 = 11;
    pub const GC: u8 = 13;
    pub const ID: u8 = 14;
}

/// Reads a request's fields; what is missing is 0.
pub struct In<'a> {
    pub b: &'a [u8],
    pub at: usize,
}

impl<'a> In<'a> {
    pub fn new(b: &'a [u8]) -> In<'a> {
        In { b, at: 0 }
    }
    pub fn u8(&mut self) -> u8 {
        self.at += 1;
        self.b.get(self.at - 1).copied().unwrap_or(0)
    }
    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.u8(), self.u8()])
    }
    pub fn i16(&mut self) -> i32 {
        self.u16() as i16 as i32
    }
    pub fn u32(&mut self) -> u32 {
        self.u16() as u32 | (self.u16() as u32) << 16
    }
    pub fn i32(&mut self) -> i32 {
        self.u32() as i32
    }
    /// 16.16 fixed point.
    pub fn fixed(&mut self) -> f64 {
        self.i32() as f64 / 65536.0
    }
    pub fn skip(&mut self, n: usize) -> &mut Self {
        self.at += n;
        self
    }
    pub fn rest(&self) -> &'a [u8] {
        self.b.get(self.at..).unwrap_or(&[])
    }
    pub fn left(&self) -> usize {
        self.rest().len()
    }
    pub fn bytes(&mut self, n: usize) -> &'a [u8] {
        let r = self.rest();
        self.at += n;
        r.get(..n).unwrap_or(r)
    }
    pub fn pad(&mut self) {
        self.at = self.at.next_multiple_of(4);
    }
    pub fn text(&mut self, n: usize) -> String {
        String::from_utf8_lossy(self.bytes(n)).into_owned()
    }
    pub fn rects(&mut self) -> Vec<Rect> {
        let mut v = Vec::with_capacity(self.left() / 8);
        while self.left() >= 8 {
            let (x, y) = (self.i16(), self.i16());
            v.push(Rect::new(x, y, self.u16() as i32, self.u16() as i32));
        }
        v
    }
}

/// Builds replies and events.
#[derive(Default)]
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn i16(&mut self, v: i32) -> &mut Self {
        self.u16(v.clamp(-32768, 65535) as u16)
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    /// Zeros.
    pub fn zero(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    pub fn pad(&mut self) -> &mut Self {
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }
    pub fn rect(&mut self, r: &Rect) -> &mut Self {
        self.i16(r.x).i16(r.y).i16(r.w).i16(r.h)
    }
}

pub struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    infds: Vec<RawFd>,
    out: Vec<u8>,
    outfds: Vec<RawFd>,
    seq: u32,
    ready: bool,
    pub gone: bool,
    /// Held keys repeat as presses only (XKB's "detectable").
    pub plain_repeat: bool,
    /// Its requests wait for something another program does.
    pub waits: Option<Wait>,
}

/// What holds a client's requests back.
pub enum Wait {
    Fence(Vec<Xid>),
    /// A counter reaching a value.
    Counter(Xid, i64),
}

pub struct Prop {
    pub atom: u32,
    pub kind: u32,
    pub format: u8,
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub enum Back {
    None,
    Parent,
    Pixel(u32),
    Pic(Pic),
}

pub struct Window {
    pub parent: Xid,
    /// From the lowest to the topmost.
    pub children: Vec<Xid>,
    /// The outer corner, in the parent.
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub border: i32,
    pub border_px: u32,
    pub depth: u8,
    pub visual: u32,
    pub input_only: bool,
    pub back: Back,
    pub bit_gravity: u8,
    pub win_gravity: u8,
    pub backing: u8,
    pub save_under: bool,
    pub no_redirect: bool,
    pub colormap: Xid,
    pub cursor: Xid,
    pub mapped: bool,
    pub masks: Vec<(Cid, u32)>,
    pub stop: u32,
    pub xi: Vec<(Cid, u16, u32)>,
    pub props: Vec<Prop>,
    pub shape: Option<Region>,
    pub shape_input: Option<Region>,
    pub shape_events: Vec<Cid>,
    pub grabs: Vec<input::Passive>,
    /// What it, and the windows in it, look like: top-level windows have
    /// one while they are on the screen.
    pub img: Option<Pic>,
}

impl Window {
    /// Its place in the parent with the border.
    fn outer(&self) -> Rect {
        let b = 2 * self.border;
        Rect::new(self.x, self.y, self.w + b, self.h + b)
    }
}

pub struct Damage {
    pub client: Cid,
    pub drawable: Xid,
    pub level: u8,
    pub region: Region,
}

pub enum Thing {
    Window(Box<Window>),
    Pixmap(Pic),
    Gc(Box<Gc>),
    Font(Rc<req::CoreFont>),
    Cursor(Rc<way::Cursor>),
    Colormap,
    Picture(Box<ext::Picture>),
    Glyphs(Rc<RefCell<ext::Glyphs>>),
    Region(Region),
    Shm(Rc<ext::Segment>),
    Damage(Damage),
    Counter(i64),
    Fence(ext::Fence),
    /// Of GLX: a context, or a drawable's other name.
    Context(glx::Context),
    Alias(Xid),
    Other,
}

pub struct Server {
    pub w: i32,
    pub h: i32,
    pub start: Instant,
    pub clients: BTreeMap<Cid, Client>,
    pub things: HashMap<Xid, Thing>,
    pub atoms: Atoms,
    /// The owner's window and client, and since when.
    pub selections: HashMap<u32, (Xid, Cid, u32)>,
    pub selection_events: Vec<(Cid, Xid, u32, u32)>,
    pub input: input::Input,
    pub keys: xkb::Keyboard,
    /// What can be drawn on of each window, with its children's part and
    /// without, on its top-level window's picture; until windows change.
    clips: RefCell<HashMap<(Xid, bool), Rc<Region>>>,
    pub way: Option<way::Way>,
    pub damages: HashSet<Xid>,
    /// Top-level windows whose picture may have changed.
    pub drawn: HashSet<Xid>,
    /// Those who want to know of new screen sizes.
    pub randr: Vec<(Cid, Xid)>,
    /// Those who want to know what became of the pictures they present:
    /// their name for it, the window, and what they ask for.
    pub presents: Vec<(Xid, Cid, Xid, u32)>,
    /// Presented pictures that wait, and those the desktop has.
    flips: Vec<present::Flip>,
    lent: Vec<present::Lent>,
    /// Gets pictures out of the graphics card's memory.
    copier: Rc<RefCell<crate::copier::Copier>>,
    fonts: HashMap<String, Rc<req::CoreFont>>,
    nothing: Pic,
    log: bool,
}

/// Xwayland, the X server that programs and games are made and tried with,
/// and what makes its windows ordinary ones of the desktop.
const XWAYLAND: [&str; 2] = ["/usr/bin/xwayland-satellite", "/usr/bin/Xwayland"];

/// The desktop's side: the sockets of X11 programs, for which a server is
/// started when one connects: Xwayland, or segx where there is none.
pub struct Door {
    listeners: Vec<UnixListener>,
    /// What DISPLAY is for programs.
    pub display: String,
    server: Option<std::process::Child>,
    /// Xwayland is here, and was not seen to fail.
    real: bool,
    /// When the server was started, and how often it ended at once.
    since: Instant,
    ended: u32,
    /// Hears when a program's own minimize button is clicked.
    pub iconify: Option<crate::iconify::Listener>,
}

impl Door {
    /// The first display that is free.
    pub fn open() -> std::io::Result<Door> {
        let mut last = std::io::Error::other("no display is free");
        for n in 0..32 {
            match listen(&n.to_string()) {
                Ok(listeners) => {
                    return Ok(Door {
                        listeners,
                        display: format!(":{n}"),
                        server: None,
                        real: XWAYLAND.iter().all(|p| std::path::Path::new(p).exists())
                            && std::env::var_os("SEGDESK_SEGX").is_none(),
                        since: Instant::now(),
                        ended: 0,
                        iconify: None,
                    });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// What to wait on: nothing while the server takes the calls itself.
    pub fn fds(&self) -> Vec<RawFd> {
        if self.server.is_some() {
            return Vec::new();
        }
        self.listeners.iter().map(|l| l.as_raw_fd()).collect()
    }

    pub fn start(&mut self, socket: &str, runtime: &str) -> std::io::Result<()> {
        let mut c = match self.real {
            true => std::process::Command::new(XWAYLAND[0]),
            false => std::process::Command::new("/proc/self/exe"),
        };
        c.arg(if self.real { &self.display } else { "--segx" });
        for l in &self.listeners {
            sys::set_cloexec(l.as_raw_fd(), false)?;
            let name = if self.real { "-listenfd" } else { "--fd" };
            c.args([name, &l.as_raw_fd().to_string()]);
        }
        eprintln!(
            "segdesk: X11 programs run on {}",
            if self.real { "Xwayland" } else { "segx" }
        );
        self.since = Instant::now();
        if self.real {
            // (It repeats all that Xwayland says of each start.)
            c.env("RUST_LOG", "warn,xwayland_process=error");
        }
        c.env("WAYLAND_DISPLAY", socket)
            .env("XDG_RUNTIME_DIR", runtime);
        let child = c.spawn();
        for l in &self.listeners {
            sys::set_cloexec(l.as_raw_fd(), true)?;
        }
        self.server = Some(child?);
        // (The connection waits until the server takes it.)
        self.iconify = match self.real {
            true => crate::iconify::Listener::connect(&self.display)
                .inspect_err(|e| eprintln!("segdesk: X11 programs' minimize buttons: {e}"))
                .ok(),
            false => None,
        };
        Ok(())
    }

    pub fn reap(&mut self) {
        let gone = |s: &mut std::process::Child| !matches!(s.try_wait(), Ok(None));
        if self.server.take_if(gone).is_none() {
            return;
        }
        self.iconify = None;
        if !self.real {
            return;
        }
        // Twice at once: it does not work here, and segx may.
        let quick = self.since.elapsed() < Duration::from_secs(5);
        self.ended = if quick { self.ended + 1 } else { 0 };
        if self.ended >= 2 {
            eprintln!("segdesk: Xwayland does not run: X11 programs get segx");
            self.real = false;
        }
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        if let Some(mut s) = self.server.take() {
            let _ = s.kill();
            let _ = s.wait();
        }
        let n = self.display.trim_start_matches(':');
        let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{n}"));
    }
}

pub fn main(args: &[String]) {
    if let Err(e) = run(args) {
        eprintln!("segx: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> std::io::Result<()> {
    let opts = |name: &str| -> Vec<String> {
        let at = args.iter().enumerate().filter(|(_, a)| *a == name);
        at.filter_map(|(i, _)| args.get(i + 1).cloned()).collect()
    };
    let mut listeners = Vec::new();
    for fd in opts("--fd") {
        let fd: RawFd = fd.parse().map_err(std::io::Error::other)?;
        sys::set_cloexec(fd, true)?;
        listeners.push(unsafe { UnixListener::from_raw_fd(fd) });
    }
    if let Some(n) = opts("--display").first() {
        listeners.extend(listen(n)?);
    }
    for l in &listeners {
        l.set_nonblocking(true)?;
    }
    let size = opts("--screen");
    let size = size.first().and_then(|s| s.split_once('x'));
    let way = match size {
        Some(_) => None,
        None => Some(way::Way::connect()?),
    };
    let (w, h) = match (size, &way) {
        (Some((w, h)), _) => (w.parse().unwrap_or(1280), h.parse().unwrap_or(800)),
        (_, Some(way)) => way.screen,
        _ => (1280, 800),
    };
    let mut s = Server::new(w, h, way);
    s.log = args.iter().any(|a| a == "--log");
    s.serve(&listeners)
}

/// The sockets of display `n`: in /tmp, and the one without a file.
pub fn listen(n: &str) -> std::io::Result<Vec<UnixListener>> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::fs::PermissionsExt;
    let dir = "/tmp/.X11-unix";
    let _ = std::fs::create_dir(dir);
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777));
    let path = format!("{dir}/X{n}");
    if UnixStream::connect(&path).is_ok() {
        return Err(std::io::Error::other(format!("there is a display :{n}")));
    }
    let _ = std::fs::remove_file(&path);
    let mut all = vec![UnixListener::bind(&path)?];
    let name = std::os::unix::net::SocketAddr::from_abstract_name(&path)?;
    all.extend(UnixListener::bind_addr(&name));
    Ok(all)
}

/// The number a client's id belongs to.
pub fn owner(id: Xid) -> Cid {
    id >> 21
}

impl Server {
    pub fn new(w: i32, h: i32, way: Option<way::Way>) -> Server {
        let card = way.as_ref().and_then(|w| w.card.clone());
        let mut s = Server {
            w,
            h,
            start: Instant::now(),
            clients: BTreeMap::new(),
            things: HashMap::new(),
            atoms: Atoms::new(),
            selections: HashMap::new(),
            selection_events: Vec::new(),
            input: input::Input::new(w, h),
            keys: xkb::Keyboard::default(),
            clips: RefCell::default(),
            way,
            damages: HashSet::new(),
            drawn: HashSet::new(),
            randr: Vec::new(),
            presents: Vec::new(),
            flips: Vec::new(),
            lent: Vec::new(),
            copier: Rc::new(RefCell::new(crate::copier::Copier::new(card))),
            fonts: HashMap::new(),
            nothing: Image::shared(1, 1, 24),
            log: false,
        };
        let mut root = Window::new(0, Rect::new(0, 0, w, h), 24, VISUAL);
        root.mapped = true;
        root.children.push(OWN);
        s.things.insert(ROOT, Thing::Window(Box::new(root)));
        let mut own = Window::new(ROOT, Rect::new(-10, -10, 1, 1), 24, VISUAL);
        own.no_redirect = true;
        s.things.insert(OWN, Thing::Window(Box::new(own)));
        s.things.insert(COLORMAP, Thing::Colormap);
        s.manager_props();
        s
    }

    /// Milliseconds since the server began: the protocol's time.
    pub fn now(&self) -> u32 {
        (self.start.elapsed().as_millis() as u32).max(1)
    }

    fn serve(&mut self, listeners: &[UnixListener]) -> std::io::Result<()> {
        let mut idle = Instant::now();
        loop {
            // Without programs for a while the desktop does without segx
            // too: it has the sockets, and starts another.
            if self.way.is_some() {
                if !self.clients.is_empty() {
                    idle = Instant::now();
                } else if idle.elapsed() > Duration::from_secs(20) {
                    return Ok(());
                }
            }
            self.show();
            let mut fds: Vec<PollFd> = listeners
                .iter()
                .map(|l| l.as_raw_fd())
                .chain(self.way.as_ref().map(|w| w.fd()))
                .map(|fd| PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                })
                .collect();
            let first = fds.len();
            let ids: Vec<Cid> = self.clients.keys().copied().collect();
            for c in &ids {
                let cl = &self.clients[c];
                let held = cl.waits.is_some();
                fds.push(PollFd {
                    fd: cl.stream.as_raw_fd(),
                    events: if held { 0 } else { POLLIN }
                        | if cl.out.is_empty() { 0 } else { POLLOUT },
                    revents: 0,
                });
            }
            fds.extend(self.card_waits());
            let more = ids.iter().any(|c| self.has_request(*c));
            let timeout = if more { 0 } else { self.timeout() };
            sys::wait(&mut fds, timeout)?;
            for (i, l) in listeners.iter().enumerate() {
                if fds[i].revents & POLLIN != 0
                    && let Ok((stream, _)) = l.accept()
                    && sys::is_own(stream.as_raw_fd())
                {
                    self.new_client(stream)?;
                }
            }
            if self.way.is_some() && fds[first - 1].revents != 0 && !self.read_way()? {
                return Ok(());
            }
            self.tick();
            // Each its turn, and none for long.
            for (i, c) in ids.iter().enumerate() {
                let r = fds[first + i].revents;
                if r & POLLIN != 0 {
                    self.read_client(*c);
                } else if r & (POLLERR | POLLHUP) != 0
                    && let Some(cl) = self.clients.get_mut(c)
                {
                    cl.gone = true;
                }
                self.requests(*c);
            }
            for c in ids
                .iter()
                .copied()
                .chain(self.clients.keys().copied().collect::<Vec<_>>())
            {
                self.flush(c);
                if self.clients.get(&c).is_some_and(|cl| cl.gone) {
                    self.drop_client(c);
                }
            }
        }
    }

    fn new_client(&mut self, stream: UnixStream) -> std::io::Result<()> {
        stream.set_nonblocking(true)?;
        let Some(id) = (1..1023).find(|i| !self.clients.contains_key(i)) else {
            return Ok(());
        };
        self.clients.insert(
            id,
            Client {
                stream,
                inbuf: Vec::new(),
                infds: Vec::new(),
                out: Vec::new(),
                outfds: Vec::new(),
                seq: 0,
                ready: false,
                gone: false,
                plain_repeat: false,
                waits: None,
            },
        );
        Ok(())
    }

    fn read_client(&mut self, c: Cid) {
        let Some(cl) = self.clients.get_mut(&c) else {
            return;
        };
        let mut buf = [0u8; 65536];
        // (Not without end: what waits in the socket slows the program.)
        while cl.inbuf.len() < 1 << 20 || cl.inbuf.len() < request_len(&cl.inbuf).unwrap_or(0) {
            match sys::recv_with_fds(cl.stream.as_raw_fd(), &mut buf, &mut cl.infds) {
                Ok(0) => {
                    cl.gone = true;
                    break;
                }
                Ok(n) => cl.inbuf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    cl.gone = true;
                    break;
                }
            }
        }
    }

    fn has_request(&self, c: Cid) -> bool {
        let Some(cl) = self.clients.get(&c) else {
            return false;
        };
        if cl.waits.is_some() {
            return false;
        }
        cl.ready && request_len(&cl.inbuf).is_some_and(|n| n <= cl.inbuf.len())
    }

    /// Answers what a client asked, for a few milliseconds.
    fn requests(&mut self, c: Cid) {
        if self.clients.get(&c).is_some_and(|cl| !cl.ready) {
            return self.hello(c);
        }
        let began = Instant::now();
        let Some(cl) = self.clients.get_mut(&c) else {
            return;
        };
        let buf = std::mem::take(&mut cl.inbuf);
        let mut at = 0;
        for i in 0.. {
            if i % 16 == 15 && began.elapsed() > Duration::from_millis(8) {
                break;
            }
            let rest = &buf[at..];
            let Some(n) = request_len(rest).filter(|&n| n <= rest.len()) else {
                break;
            };
            let Some(cl) = self.clients.get_mut(&c) else {
                return;
            };
            if cl.waits.is_some() || cl.gone {
                break;
            }
            if n == 0 {
                cl.gone = true;
                break;
            }
            cl.seq += 1;
            let long = rest[2] == 0 && rest[3] == 0;
            let body = &rest[if long { 8 } else { 4 }..n];
            let (op, data) = (rest[0], rest[1]);
            if self.log {
                eprintln!("{c}: {} {data} ({n} bytes)", req::name(op));
            }
            if let Err((code, value)) = self.request(c, op, data, body) {
                self.error(c, code, value, op, data);
            }
            at += n;
        }
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.inbuf = buf;
            cl.inbuf.drain(..at);
        }
    }

    fn error(&mut self, c: Cid, code: u8, value: u32, op: u8, data: u8) {
        if self.log {
            eprintln!(
                "{c}: error {code} ({value:#x}) for {} {data}",
                req::name(op)
            );
        }
        let minor = if op >= 128 { data as u16 } else { 0 };
        let mut o = Out::default();
        o.u8(0)
            .u8(code)
            .u16(0)
            .u32(value)
            .u16(minor)
            .u8(op)
            .zero(21);
        self.send(c, o.0);
    }

    /// Sends an event or error, with the number of the last request.
    pub fn send(&mut self, c: Cid, mut ev: Vec<u8>) {
        if let Some(cl) = self.clients.get_mut(&c) {
            ev[2..4].copy_from_slice(&(cl.seq as u16).to_le_bytes());
            cl.out.extend_from_slice(&ev);
        }
    }

    /// Answers a request: `body` is all after the length.
    pub fn reply(&mut self, c: Cid, data: u8, mut body: Out) {
        let n = body.0.len().max(24).next_multiple_of(4);
        body.0.resize(n, 0);
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.out.extend_from_slice(&[1, data]);
            cl.out.extend_from_slice(&(cl.seq as u16).to_le_bytes());
            let words = (n as u32 - 24) / 4;
            cl.out.extend_from_slice(&words.to_le_bytes());
            cl.out.extend_from_slice(&body.0);
        }
    }

    /// Passes a file descriptor with the reply that follows.
    pub fn pass(&mut self, c: Cid, fd: RawFd) {
        self.flush(c);
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.outfds.push(fd);
        }
    }

    pub fn take_fd(&mut self, c: Cid) -> Res<RawFd> {
        let cl = self.clients.get_mut(&c).ok_or((err::ALLOC, 0))?;
        if cl.infds.is_empty() {
            return Err((err::VALUE, 0));
        }
        Ok(cl.infds.remove(0))
    }

    fn flush(&mut self, c: Cid) {
        let Some(cl) = self.clients.get_mut(&c) else {
            return;
        };
        let mut at = 0;
        while at < cl.out.len() {
            match sys::send_with_fds(cl.stream.as_raw_fd(), &cl.out[at..], &cl.outfds) {
                Ok(n) => {
                    at += n;
                    for fd in cl.outfds.drain(..) {
                        sys::close_fd(fd);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    cl.gone = true;
                    return;
                }
            }
        }
        cl.out.drain(..at);
        // Somebody who never reads.
        if cl.out.len() > 64 << 20 {
            cl.gone = true;
        }
    }

    fn drop_client(&mut self, c: Cid) {
        self.input.drop_client(c);
        self.keys.forget(c);
        for (_, w) in self.windows_mut() {
            w.masks.retain(|m| m.0 != c);
            w.xi.retain(|m| m.0 != c);
            w.shape_events.retain(|m| *m != c);
            w.grabs.retain(|g| g.client != c);
        }
        self.selection_events.retain(|e| e.0 != c);
        self.randr.retain(|e| e.0 != c);
        self.presents.retain(|e| e.1 != c);
        let lost: Vec<u32> = self
            .selections
            .iter()
            .filter(|(_, o)| o.1 == c)
            .map(|(a, _)| *a)
            .collect();
        for a in lost {
            self.set_selection(a, 0, 0, 0);
        }
        // Its windows, the outer ones first, and then the rest.
        let mine: Vec<Xid> = self
            .things
            .iter()
            .filter(|(id, _)| owner(**id) == c)
            .map(|(id, _)| *id)
            .collect();
        for id in &mine {
            if matches!(self.things.get(id), Some(Thing::Window(_))) {
                self.destroy(*id);
            }
        }
        for id in mine {
            self.free(id);
        }
        if let Some(cl) = self.clients.remove(&c) {
            for fd in cl.infds.into_iter().chain(cl.outfds) {
                sys::close_fd(fd);
            }
        }
    }

    pub fn free(&mut self, id: Xid) {
        self.damages.remove(&id);
        self.things.remove(&id);
    }

    /// Keeps a new thing under a client's id.
    pub fn add(&mut self, c: Cid, id: Xid, t: Thing) -> Res {
        if owner(id) != c || self.things.contains_key(&id) {
            return Err((err::ID, id));
        }
        self.things.insert(id, t);
        Ok(())
    }

    // ---- windows

    pub fn win(&self, id: Xid) -> Res<&Window> {
        match self.things.get(&id) {
            Some(Thing::Window(w)) => Ok(w),
            _ => Err((err::WINDOW, id)),
        }
    }

    pub fn win_mut(&mut self, id: Xid) -> Res<&mut Window> {
        match self.things.get_mut(&id) {
            Some(Thing::Window(w)) => Ok(w),
            _ => Err((err::WINDOW, id)),
        }
    }

    fn windows_mut(&mut self) -> impl Iterator<Item = (&Xid, &mut Box<Window>)> {
        self.things.iter_mut().filter_map(|(i, t)| match t {
            Thing::Window(w) => Some((i, w)),
            _ => None,
        })
    }

    /// The top-level window that `id` is, or is in.
    pub fn top_of(&self, mut id: Xid) -> Option<Xid> {
        loop {
            let w = self.win(id).ok()?;
            match w.parent {
                0 => return None,
                ROOT => return Some(id),
                p => id = p,
            }
        }
    }

    /// Where the window's inside begins on the screen.
    pub fn place(&self, mut id: Xid) -> (i32, i32) {
        let (mut x, mut y) = (0, 0);
        while let Ok(w) = self.win(id) {
            x += w.x + w.border;
            y += w.y + w.border;
            id = w.parent;
        }
        (x, y)
    }

    /// Where it begins on its top-level window's picture.
    fn place_on_top(&self, id: Xid) -> (i32, i32) {
        let Some(top) = self.top_of(id).and_then(|t| self.win(t).ok()) else {
            return (0, 0);
        };
        let (x, y) = self.place(id);
        (x - top.x, y - top.y)
    }

    /// Whether it and all around it are mapped.
    pub fn viewable(&self, mut id: Xid) -> bool {
        while let Ok(w) = self.win(id) {
            if !w.mapped {
                return false;
            }
            if w.parent == 0 {
                return true;
            }
            id = w.parent;
        }
        false
    }

    /// The part of a window's inside that can be seen, on the picture of
    /// its top-level window; `whole` is with what its children cover.
    pub fn clip(&self, id: Xid, whole: bool) -> Rc<Region> {
        if let Some(r) = self.clips.borrow().get(&(id, whole)) {
            return r.clone();
        }
        let r = Rc::new(self.find_clip(id, whole));
        self.clips.borrow_mut().insert((id, whole), r.clone());
        r
    }

    fn find_clip(&self, id: Xid, whole: bool) -> Region {
        let Ok(w) = self.win(id) else {
            return Region::default();
        };
        if !w.mapped || w.input_only || w.parent == 0 {
            return Region::default();
        }
        let (x, y) = self.place_on_top(id);
        if whole {
            let mut r = self.outer_clip(id).within(&Rect::new(x, y, w.w, w.h));
            if let Some(s) = &w.shape {
                r = r.intersect(&s.clone().moved(x, y));
            }
            return r;
        }
        let mut r = (*self.clip(id, true)).clone();
        for &c in &w.children {
            if r.is_empty() {
                break;
            }
            self.cut_window(&mut r, c, x, y);
        }
        r
    }

    /// Takes a child of the window at (x, y) out of `r`.
    fn cut_window(&self, r: &mut Region, id: Xid, x: i32, y: i32) {
        let Ok(w) = self.win(id) else { return };
        if !w.mapped || w.input_only {
            return;
        }
        let o = w.outer();
        let o = Rect::new(o.x + x, o.y + y, o.w, o.h);
        match &w.shape {
            Some(s) => {
                let s = s.clone().moved(o.x + w.border, o.y + w.border);
                r.subtract(&s);
            }
            None => r.take(&o),
        }
    }

    /// As `clip`, with the window's border.
    fn outer_clip(&self, id: Xid) -> Region {
        let Ok(w) = self.win(id) else {
            return Region::default();
        };
        if w.parent == ROOT {
            return Region::rect(Rect::new(0, 0, w.w + 2 * w.border, w.h + 2 * w.border));
        }
        let (px, py) = self.place_on_top(w.parent);
        let o = w.outer();
        let o = Rect::new(o.x + px, o.y + py, o.w, o.h);
        let mut r = self.clip(w.parent, true).within(&o);
        let Ok(p) = self.win(w.parent) else { return r };
        for &s in p.children.iter().rev().take_while(|&&s| s != id) {
            self.cut_window(&mut r, s, px, py);
        }
        r
    }

    /// Where drawing on `id` goes.
    pub fn target(&self, id: Xid, inferiors: bool) -> Res<Target> {
        let none = |img: &Pic| Target {
            img: img.clone(),
            x: 0,
            y: 0,
            clip: Rc::default(),
        };
        match self.things.get(&id) {
            Some(Thing::Pixmap(p)) => Ok(Target::whole(p)),
            Some(Thing::Window(w)) if w.input_only => Err((err::MATCH, id)),
            Some(Thing::Window(_)) => {
                let img = self.top_of(id).and_then(|t| self.win(t).ok()?.img.clone());
                let (Some(img), true) = (img, self.viewable(id)) else {
                    return Ok(none(&self.nothing));
                };
                let (x, y) = self.place_on_top(id);
                let clip = self.clip(id, inferiors);
                Ok(Target { img, x, y, clip })
            }
            Some(Thing::Alias(d)) => self.target(*d, inferiors),
            _ => Err((err::DRAWABLE, id)),
        }
    }

    /// Notes that a drawable was drawn on.
    pub fn drew(&mut self, id: Xid) {
        if let Some(t) = self.top_of(id) {
            self.drawn.insert(t);
        }
    }

    /// Width, height and depth of a drawable.
    pub fn size_of(&self, id: Xid) -> Res<(i32, i32, u8)> {
        match self.things.get(&id) {
            Some(Thing::Pixmap(p)) => {
                let p = p.borrow();
                Ok((p.w, p.h, p.depth))
            }
            Some(Thing::Window(w)) => Ok((w.w, w.h, w.depth)),
            Some(Thing::Alias(d)) => self.size_of(*d),
            _ => Err((err::DRAWABLE, id)),
        }
    }

    /// The mapped windows of a top-level window's tree, outer ones first.
    fn tree(&self, id: Xid) -> Vec<Xid> {
        let mut out = Vec::new();
        let mut todo = vec![id];
        while let Some(id) = todo.pop() {
            let Ok(w) = self.win(id) else { continue };
            if w.mapped {
                out.push(id);
                todo.extend(w.children.iter().rev());
            }
        }
        out
    }

    /// Changes windows within the top-level window `top` with `f`: what
    /// moved is moved on the picture, and what newly shows is drawn as
    /// background and told of (Expose).
    pub fn rearrange(&mut self, top: Xid, f: impl FnOnce(&mut Server)) {
        let shown = |s: &Server| s.win(top).is_ok_and(|w| w.mapped && w.img.is_some());
        struct Was {
            at: (i32, i32),
            size: (i32, i32),
            clip: Rc<Region>,
        }
        let mut was: HashMap<Xid, Was> = HashMap::new();
        let mut before = None;
        if shown(self) {
            before = self.win(top).ok().and_then(|w| w.img.clone());
            for id in self.tree(top) {
                let Ok(w) = self.win(id) else { continue };
                if !w.input_only {
                    let own = Was {
                        at: self.place_on_top(id),
                        size: (w.w, w.h),
                        clip: self.clip(id, false),
                    };
                    was.insert(id, own);
                }
            }
        }
        f(self);
        self.clips.borrow_mut().clear();
        if !shown(self) {
            return;
        }
        let Some(img) = self.win(top).ok().and_then(|w| w.img.clone()) else {
            return;
        };
        let same = before.as_ref().is_some_and(|b| Rc::ptr_eq(b, &img));
        let tree = self.tree(top);
        let moved = |s: &Server, id: Xid| {
            let at = s.place_on_top(id);
            was.get(&id).is_some_and(|w| w.at != at)
        };
        // A copy only if something has to be moved.
        let old = match &before {
            Some(b) if !same => Some(b.clone()),
            Some(b) if tree.iter().any(|&id| moved(self, id)) => {
                let b = b.borrow();
                let mut i = Image::new(b.w, b.h, b.depth);
                i.px.copy_from_slice(&b.px);
                Some(Rc::new(RefCell::new(i)))
            }
            _ => None,
        };
        let mut events = Vec::new();
        for id in tree {
            let Ok(w) = self.win(id) else { continue };
            if w.input_only {
                continue;
            }
            let (gravity, size, border, px) = (w.bit_gravity, (w.w, w.h), w.border, w.border_px);
            let at = self.place_on_top(id);
            let now = self.clip(id, false);
            let mut fresh = (*now).clone();
            if let Some(o) = was.get(&id) {
                let grown = (size.0 - o.size.0, size.1 - o.size.1);
                if o.size == size || gravity != 0 {
                    // Which corner, or middle, its contents stay with.
                    let (gx, gy) = gravity_shift(gravity, grown);
                    let d = (at.0 + gx - o.at.0, at.1 + gy - o.at.1);
                    let kept = (*o.clip).clone().moved(d.0, d.1).intersect(&now);
                    if let Some(old) = &old {
                        copy(old, &img, &kept, d);
                    }
                    fresh.subtract(&kept);
                }
            }
            if border > 0 {
                let mut edge = self.outer_clip(id);
                edge.take(&Rect::new(at.0, at.1, size.0, size.1));
                let t = Target {
                    img: img.clone(),
                    x: 0,
                    y: 0,
                    clip: Rc::new(edge.clone()),
                };
                t.fill(&Gc::new(), &draw::Fill::Solid(px), &edge.0);
            }
            if fresh.is_empty() {
                continue;
            }
            self.paint_back(id, &fresh);
            events.push((id, fresh.moved(-at.0, -at.1)));
        }
        self.drawn.insert(top);
        for (id, region) in events {
            self.expose(id, &region);
        }
    }

    /// Draws a window's background where it shows newly: `r` is on the
    /// top-level window's picture.
    pub fn paint_back(&mut self, id: Xid, r: &Region) {
        let Ok(mut t) = self.target(id, true) else {
            return;
        };
        let (x, y) = (t.x, t.y);
        t.clip = Rc::new(r.clone());
        // The parent's background is where the parent's would be.
        let (mut from, mut ox, mut oy) = (id, 0, 0);
        let back = loop {
            let Ok(w) = self.win(from) else { return };
            match &w.back {
                Back::Parent if w.parent != ROOT => {
                    ox -= w.x + w.border;
                    oy -= w.y + w.border;
                    from = w.parent;
                }
                b => break b.clone(),
            }
        };
        let fill = match back {
            Back::Pixel(p) => draw::Fill::Solid(p),
            Back::Pic(p) => draw::Fill::Tile(p, ox, oy),
            _ => return,
        };
        let gc = Gc::new();
        let rects: Vec<Rect> =
            r.0.iter()
                .map(|r| Rect::new(r.x - x, r.y - y, r.w, r.h))
                .collect();
        t.fill(&gc, &fill, &rects);
        self.drew(id);
    }

    /// Tells of a region of the window that must be drawn.
    pub fn expose(&mut self, id: Xid, region: &Region) {
        let rects = region.sorted();
        for (i, r) in rects.iter().enumerate() {
            let mut o = Out::default();
            o.u8(12).zero(3).u32(id);
            o.rect(r).u16((rects.len() - 1 - i) as u16).zero(14);
            self.tell(id, mask::EXPOSURE, o.0);
        }
    }

    /// Sends an event to those who asked for one of `mask` on a window.
    pub fn tell(&mut self, id: Xid, mask: u32, ev: Vec<u8>) {
        let Ok(w) = self.win(id) else { return };
        let to: Vec<Cid> = w
            .masks
            .iter()
            .filter(|m| m.1 & mask != 0)
            .map(|m| m.0)
            .collect();
        for c in to {
            self.send(c, ev.clone());
        }
    }

    /// An event about a window, to those who watch it and those who
    /// watch its parent; `make` is given the window it is reported to.
    pub fn tell_structure(&mut self, id: Xid, make: impl Fn(Xid) -> Vec<u8>) {
        self.tell(id, mask::STRUCTURE, make(id));
        if let Ok(w) = self.win(id) {
            let p = w.parent;
            self.tell(p, mask::SUBSTRUCTURE, make(p));
        }
    }

    pub fn map(&mut self, id: Xid) {
        let Ok(w) = self.win(id) else { return };
        if w.mapped || w.parent == 0 {
            return;
        }
        let (top, no_redirect) = (w.parent == ROOT, w.no_redirect);
        if top {
            self.map_top(id);
        } else if let Some(t) = self.top_of(id) {
            self.rearrange(t, |s| {
                if let Ok(w) = s.win_mut(id) {
                    w.mapped = true;
                }
            });
        }
        self.tell_structure(id, |to| {
            let mut o = Out::default();
            o.u8(19).zero(3).u32(to).u32(id).u8(no_redirect as u8);
            o.zero(19);
            o.0
        });
        for w in self.tree(id) {
            if self.viewable(w) {
                let mut o = Out::default();
                o.u8(15).zero(3).u32(w).zero(24);
                self.tell(w, mask::VISIBILITY, o.0);
            }
        }
        self.look_under();
    }

    /// Shows a top-level window: with a new picture, all of it exposed.
    fn map_top(&mut self, id: Xid) {
        self.before_top(id);
        self.rearrange(id, |s| {
            if let Ok(w) = s.win_mut(id) {
                w.mapped = true;
                let (bw, bh) = (w.w + 2 * w.border, w.h + 2 * w.border);
                w.img = (!w.input_only).then(|| Image::shared(bw, bh, w.depth));
            }
        });
        self.show_top(id);
    }

    pub fn unmap(&mut self, id: Xid, by_configure: bool) {
        let Ok(w) = self.win(id) else { return };
        if !w.mapped || w.parent == 0 {
            return;
        }
        let top = w.parent == ROOT;
        let gone = self.tree(id);
        self.tell_structure(id, |to| {
            let mut o = Out::default();
            o.u8(18).zero(3).u32(to).u32(id).u8(by_configure as u8);
            o.zero(19);
            o.0
        });
        if top {
            if let Ok(w) = self.win_mut(id) {
                w.mapped = false;
                w.img = None;
            }
            self.clips.borrow_mut().clear();
            self.hide_top(id);
        } else if let Some(t) = self.top_of(id) {
            self.rearrange(t, |s| {
                if let Ok(w) = s.win_mut(id) {
                    w.mapped = false;
                }
            });
        }
        self.input_gone(&gone);
        self.look_under();
    }

    /// Destroys a window and those in it.
    pub fn destroy(&mut self, id: Xid) {
        let Ok(w) = self.win(id) else { return };
        if w.parent == 0 || id == OWN {
            return;
        }
        let parent = w.parent;
        self.unmap(id, false);
        let children = self.win(id).map(|w| w.children.clone()).unwrap_or_default();
        for c in children {
            self.destroy(c);
        }
        self.tell_structure(id, |to| {
            let mut o = Out::default();
            o.u8(17).zero(3).u32(to).u32(id).zero(20);
            o.0
        });
        if let Ok(p) = self.win_mut(parent) {
            p.children.retain(|c| *c != id);
        }
        if parent == ROOT {
            self.forget_top(id);
        }
        let lost: Vec<u32> = self
            .selections
            .iter()
            .filter(|(_, o)| o.0 == id)
            .map(|(a, _)| *a)
            .collect();
        for a in lost {
            self.set_selection(a, 0, 0, 0);
        }
        self.selection_events.retain(|e| e.1 != id);
        self.randr.retain(|e| e.1 != id);
        self.presents.retain(|e| e.2 != id);
        self.input_gone(&[id]);
        self.clips.borrow_mut().clear();
        self.things.remove(&id);
    }

    /// Moves and resizes a window (its outer corner, its inner size), and
    /// changes its border and its place among its siblings (`above`:
    /// Some(None) is on top of all, or below all with `low`).
    pub fn configure(&mut self, id: Xid, r: Rect, border: i32, order: Option<Order>) {
        let Ok(w) = self.win(id) else { return };
        let was = (Rect::new(w.x, w.y, w.w, w.h), w.border);
        let parent = w.parent;
        let mut kids = match self.win(parent) {
            Ok(p) => p.children.clone(),
            _ => return,
        };
        let old_kids = kids.clone();
        if let Some(o) = order {
            kids.retain(|k| *k != id);
            let at = match o {
                Order::Top => kids.len(),
                Order::Bottom => 0,
                Order::Above(s) => kids
                    .iter()
                    .position(|k| *k == s)
                    .map_or(kids.len(), |i| i + 1),
                Order::Below(s) => kids.iter().position(|k| *k == s).unwrap_or(0),
            };
            kids.insert(at, id);
        }
        if was == (r, border) && kids == old_kids {
            return;
        }
        let grown = (r.w - was.0.w, r.h - was.0.h);
        let apply = move |s: &mut Server| {
            if let Ok(p) = s.win_mut(parent) {
                p.children = kids;
            }
            let Ok(w) = s.win_mut(id) else { return };
            (w.x, w.y, w.w, w.h, w.border) = (r.x, r.y, r.w, r.h, border);
            let (bw, bh) = (r.w + 2 * border, r.h + 2 * border);
            if let Some(i) = &w.img {
                let i2 = i.borrow();
                if (i2.w, i2.h) != (bw, bh) {
                    let new = Image::shared(bw, bh, i2.depth);
                    drop(i2);
                    w.img = Some(new);
                }
            }
            // The children go with their corners.
            if grown != (0, 0) {
                for c in w.children.clone() {
                    if let Ok(c) = s.win_mut(c) {
                        let (dx, dy) = gravity_shift(c.win_gravity, grown);
                        c.x += dx;
                        c.y += dy;
                    }
                }
            }
        };
        match self.top_of(id) {
            Some(t) => {
                self.settle(t);
                self.rearrange(t, apply);
            }
            None => apply(self),
        }
        self.tell_configure(id, r, border);
        self.tell_present_size(id, r);
        if parent == ROOT {
            self.moved_top(id, grown != (0, 0));
        }
        self.look_under();
    }

    fn tell_configure(&mut self, id: Xid, r: Rect, border: i32) {
        let Ok(w) = self.win(id) else { return };
        let below = self.win(w.parent).ok().and_then(|p| {
            let i = p.children.iter().position(|k| *k == id)?;
            p.children.get(i.checked_sub(1)?).copied()
        });
        let no_redirect = w.no_redirect as u8;
        self.tell_structure(id, |to| {
            let mut o = Out::default();
            o.u8(22).zero(3).u32(to).u32(id).u32(below.unwrap_or(0));
            o.rect(&r).i16(border).u8(no_redirect).zero(5);
            o.0
        });
    }

    // ---- properties and selections

    pub fn prop(&self, id: Xid, name: &str) -> Option<&Prop> {
        let a = self.atoms.find(name)?;
        self.win(id).ok()?.props.iter().find(|p| p.atom == a)
    }

    /// A property's 32-bit values.
    pub fn prop32(&self, id: Xid, name: &str) -> Vec<u32> {
        let p = self.prop(id, name).filter(|p| p.format == 32);
        let word = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
        p.map(|p| p.data.chunks_exact(4).map(word).collect())
            .unwrap_or_default()
    }

    pub fn set_prop(&mut self, id: Xid, p: Prop) {
        let atom = p.atom;
        let Ok(w) = self.win_mut(id) else { return };
        match w.props.iter_mut().find(|q| q.atom == atom) {
            Some(q) => *q = p,
            None => w.props.push(p),
        }
        self.tell_prop(id, atom, false);
    }

    pub fn set_prop32(&mut self, id: Xid, name: &str, kind: &str, v: &[u32]) {
        let (atom, kind) = (self.atoms.id(name), self.atoms.id(kind));
        self.set_prop(
            id,
            Prop {
                atom,
                kind,
                format: 32,
                data: v.iter().flat_map(|v| v.to_le_bytes()).collect(),
            },
        );
    }

    pub fn tell_prop(&mut self, id: Xid, atom: u32, deleted: bool) {
        let mut o = Out::default();
        o.u8(28).zero(3).u32(id).u32(atom).u32(self.now());
        o.u8(deleted as u8).zero(15);
        self.tell(id, mask::PROPERTY, o.0);
        self.top_prop(id, atom);
    }

    /// Gives a selection to a window (0: to nobody).
    pub fn set_selection(&mut self, atom: u32, win: Xid, c: Cid, time: u32) {
        let old = if win == 0 {
            self.selections.remove(&atom)
        } else {
            self.selections.insert(atom, (win, c, time))
        };
        if let Some((w, oc, t)) = old
            && (oc != c || win == 0)
        {
            let mut o = Out::default();
            o.u8(29).zero(3).u32(t.max(time)).u32(w).u32(atom).zero(16);
            self.send(oc, o.0);
        }
        // XFIXES: 0 a new owner, 1 its window went, 2 its client did.
        let now = self.now();
        let how = if win != 0 { 0 } else { 2 };
        for (ec, ew, ea, mask) in self.selection_events.clone() {
            if ea == atom && mask & (1 << how) != 0 {
                let mut o = Out::default();
                o.u8(ext::XFIXES_EVENT).u8(how).u16(0).u32(ew).u32(win);
                o.u32(atom).u32(now).u32(time).zero(8);
                self.send(ec, o.0);
            }
        }
        self.selection_changed(atom, c);
    }
}

pub enum Order {
    Top,
    Bottom,
    Above(Xid),
    Below(Xid),
}

/// How far what is tied to a corner or side moves when its window grows.
fn gravity_shift(g: u8, grown: (i32, i32)) -> (i32, i32) {
    let part = |i: u8, d: i32| match i {
        0 => 0,
        1 => d / 2,
        _ => d,
    };
    match g {
        1..=9 => (part((g - 1) % 3, grown.0), part((g - 1) / 3, grown.1)),
        _ => (0, 0),
    }
}

/// Copies region `to` of a picture from another, `d` before it.
fn copy(from: &Pic, img: &Pic, to: &Region, d: (i32, i32)) {
    let (from, mut img) = (from.borrow(), img.borrow_mut());
    for r in &to.0 {
        let Some(r) = r.intersect(&img.rect()) else {
            continue;
        };
        img.touch(r);
        for y in r.y..r.y + r.h {
            let (sx, sy) = (r.x - d.0, y - d.1);
            if sy < 0 || sy >= from.h || sx < 0 || sx + r.w > from.w {
                continue;
            }
            let at = (sy * from.w + sx) as usize;
            img.row(r.x, y, r.w)
                .copy_from_slice(&from.px[at..at + r.w as usize]);
        }
    }
}

impl Window {
    pub fn new(parent: Xid, r: Rect, depth: u8, visual: u32) -> Window {
        Window {
            parent,
            children: Vec::new(),
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            border: 0,
            border_px: 0,
            depth,
            visual,
            input_only: false,
            back: Back::None,
            bit_gravity: 0,
            win_gravity: 1,
            backing: 0,
            save_under: false,
            no_redirect: false,
            colormap: COLORMAP,
            cursor: 0,
            mapped: false,
            masks: Vec::new(),
            stop: 0,
            xi: Vec::new(),
            props: Vec::new(),
            shape: None,
            shape_input: None,
            shape_events: Vec::new(),
            grabs: Vec::new(),
            img: None,
        }
    }
}

/// How long the request at the start of `b` is, if that can be told yet.
/// (0: nonsense.)
fn request_len(b: &[u8]) -> Option<usize> {
    let short = u16::from_le_bytes([*b.get(2)?, *b.get(3)?]) as usize;
    if short != 0 {
        return Some(short * 4);
    }
    let long = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
    Some(if (2..=ext::MAX_REQUEST).contains(&long) {
        long * 4
    } else {
        0
    })
}
