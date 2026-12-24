//! Gets pictures out of the graphics card's memory. The processor can
//! read some cards' buffers itself, others only slowly, and of some it
//! sees nothing: then the card has to copy them. A process of its own does
//! that with OpenGL, so that the driver's memory and its faults stay
//! there. It is started when a program shows its first such picture.

use crate::sys::{self, Map, POLLIN, PollFd};
use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The modifier of buffers whose program did not tell it.
pub const NOT_TOLD: u64 = 0x00ff_ffff_ffff_ffff;

/// Words of a message to the process: what to do, the buffer's number,
/// its width, height, offset, stride, format, and the modifier's halves.
const WORDS: usize = 9;
const ADD: u32 = 1;
const COPY: u32 = 2;
const DROP: u32 = 3;

/// A buffer of the card's.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub fd: RawFd,
    pub w: i32,
    pub h: i32,
    pub offset: usize,
    pub stride: usize,
    pub format: u32,
    pub modifier: u64,
    /// The buffer as the processor sees it, if it can.
    pub map: Option<&'a Map>,
}

/// Where a buffer's copies go: rows of `w` pixels without gaps.
pub struct Slot {
    id: u32,
    pub map: Map,
    dead: Rc<RefCell<Vec<u32>>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.dead.borrow_mut().push(self.id);
    }
}

enum State {
    Idle,
    /// Started; whether it can do it is not known yet.
    Starting(Child, UnixStream, Duration),
    Works(Child, UnixStream),
    /// The processor reads the buffers itself: there is no other way, or
    /// it was seen to be right and as fast.
    Off,
}

pub struct Copier {
    node: Option<PathBuf>,
    state: State,
    next: u32,
    dead: Rc<RefCell<Vec<u32>>>,
    /// Whether the processor sees what the card draws was found out.
    settled: bool,
}

impl Copier {
    pub fn new(node: Option<PathBuf>) -> Copier {
        Copier {
            state: if node.is_some() {
                State::Idle
            } else {
                State::Off
            },
            node,
            next: 1,
            dead: Rc::default(),
            settled: false,
        }
    }

    /// Starts the process if it was not: it takes a moment to be ready.
    /// (By that name it is found after an update replaced the file, too.)
    pub fn start(&mut self) {
        let (State::Idle, Some(node)) = (&self.state, &self.node) else {
            return;
        };
        let begin = || -> io::Result<State> {
            let (ours, theirs) = UnixStream::pair()?;
            sys::set_cloexec(theirs.as_raw_fd(), false)?;
            let mut c = Command::new("/proc/self/exe");
            c.arg("--copier").arg(node);
            c.arg(theirs.as_raw_fd().to_string());
            Ok(State::Starting(c.spawn()?, ours, Duration::from_secs(2)))
        };
        self.state = begin().unwrap_or_else(|e| {
            eprintln!("segdesk: copying with the graphics card: {e}");
            State::Off
        });
    }

    fn stop(&mut self) {
        if let State::Starting(mut c, ..) | State::Works(mut c, _) =
            std::mem::replace(&mut self.state, State::Off)
        {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Has the card copy a buffer into its slot, which is made the first
    /// time. False: the processor is to read the buffer itself.
    pub fn fetch(&mut self, slot: &mut Option<Slot>, s: &Source) -> bool {
        self.start();
        if let State::Starting(_, sock, patience) = &mut self.state {
            // The first picture waits for it a little; later ones do not,
            // so that a slow driver does not stop the desktop.
            let mut p = [PollFd {
                fd: sock.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            }];
            let most = std::mem::take(patience).as_millis() as i32;
            if !sys::wait(&mut p, most).is_ok_and(|n| n > 0) {
                return false;
            }
            let ready = answer(sock, Duration::from_secs(1));
            match std::mem::replace(&mut self.state, State::Off) {
                State::Starting(c, sock, _) if ready => {
                    say("the card copies the programs' pictures");
                    self.state = State::Works(c, sock);
                }
                State::Starting(mut c, ..) => {
                    say("the card cannot copy pictures; the processor reads them");
                    let _ = c.kill();
                    let _ = c.wait();
                }
                _ => {}
            }
        }
        let State::Works(_, sock) = &self.state else {
            return false;
        };
        // What the processor sees, before the card copies: that may bring
        // the picture over for the processor as well.
        let told = s.modifier != NOT_TOLD && !self.settled;
        let own = slot.as_ref().filter(|_| told).and_then(|slot| {
            let began = Instant::now();
            let read = read(s)?;
            Some((read, began.elapsed(), slot.map.bytes().to_vec()))
        });
        let began = Instant::now();
        let dead = std::mem::take(&mut *self.dead.borrow_mut());
        for id in dead {
            let _ = tell(sock, [DROP, id, 0, 0, 0, 0, 0, 0, 0], &[]);
        }
        let done = (|| -> io::Result<()> {
            if slot.is_none() {
                let len = s.w as usize * s.h as usize * 4;
                let fd = sys::memfd(len)?;
                let id = self.next;
                self.next += 1;
                let what = [
                    ADD,
                    id,
                    s.w as u32,
                    s.h as u32,
                    s.offset as u32,
                    s.stride as u32,
                    s.format,
                    s.modifier as u32,
                    (s.modifier >> 32) as u32,
                ];
                let map = Map::new(fd, len, 0, false);
                let sent = tell(sock, what, &[s.fd, fd]);
                sys::close_fd(fd);
                sent?;
                let dead = self.dead.clone();
                *slot = Some(Slot {
                    id,
                    map: map?,
                    dead,
                });
            }
            let id = slot.as_ref().map_or(0, |s| s.id);
            tell(sock, [COPY, id, 0, 0, 0, 0, 0, 0, 0], &[])?;
            match answer(sock, Duration::from_secs(2)) {
                true => Ok(()),
                false => Err(io::Error::other("the card did not copy a picture")),
            }
        })();
        if let Err(e) = done {
            eprintln!("segdesk: copying with the graphics card: {e}");
            self.stop();
            return false;
        }
        // Is there a need for it? A picture tells that is another than the
        // last one in this buffer.
        let took = began.elapsed();
        if let (Some(slot), Some((read, needed, last))) = (&slot, own)
            && !same(slot.map.bytes(), &last)
        {
            self.settled = true;
            let right = same(slot.map.bytes(), &read);
            say(&format!(
                "the processor sees {} picture; it needs {needed:?}, the card {took:?}",
                if right { "the same" } else { "another" }
            ));
            if right && needed <= took {
                self.stop();
            }
        }
        true
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        self.stop();
    }
}

fn say(what: &str) {
    eprintln!("segdesk: {what}");
}

/// A buffer's pixels as the processor sees them.
fn read(s: &Source) -> Option<Vec<u8>> {
    let line = s.w as usize * 4;
    let mut out = Vec::with_capacity(line * s.h as usize);
    let _ = sys::dmabuf_sync(s.fd, true);
    let rows = s.map?.bytes().get(s.offset..)?.chunks(s.stride);
    for r in rows.take(s.h as usize) {
        out.extend_from_slice(r.get(..line)?);
    }
    let _ = sys::dmabuf_sync(s.fd, false);
    Some(out)
}

/// Whether two pictures are the same. (The fourth byte is not a colour
/// where there is no alpha.)
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut all = a.chunks_exact(4).zip(b.chunks_exact(4));
    a.len() == b.len() && all.all(|(a, b)| a[..3] == b[..3])
}

fn tell(mut sock: &UnixStream, words: [u32; WORDS], fds: &[RawFd]) -> io::Result<()> {
    let data: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let n = sys::send_with_fds(sock.as_raw_fd(), &data, fds)?;
    sock.write_all(&data[n..])
}

/// Waits for the process to say that it did what it was told.
fn answer(mut sock: &UnixStream, most: Duration) -> bool {
    let mut b = [0u8; 1];
    let _ = sock.set_read_timeout(Some(most));
    sock.read_exact(&mut b).is_ok() && b[0] == 1
}

// ---- The process -----------------------------------------------------------

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}

type Ptr = *mut c_void;

/// The functions of the system's OpenGL that are needed: its library is
/// only there where a graphics driver is, so it is not linked to.
macro_rules! functions {
    ($($name:ident: fn($($arg:ty),*) -> $ret:ty;)*) => {
        #[allow(non_snake_case)]
        struct Gl { $($name: unsafe extern "C" fn($($arg),*) -> $ret,)* }
        impl Gl {
            fn find(get: &dyn Fn(&CStr) -> Ptr) -> io::Result<Gl> {
                Ok(Gl { $($name: {
                    let name = concat!(stringify!($name), "\0");
                    let p = get(CStr::from_bytes_with_nul(name.as_bytes()).unwrap());
                    if p.is_null() {
                        return Err(io::Error::other(concat!("no ", stringify!($name))));
                    }
                    // The name says what it is.
                    unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),*) -> $ret>(p) }
                },)* })
            }
        }
    };
}

functions! {
    eglGetPlatformDisplay: fn(u32, Ptr, *const isize) -> Ptr;
    eglInitialize: fn(Ptr, *mut i32, *mut i32) -> u32;
    eglBindAPI: fn(u32) -> u32;
    eglCreateContext: fn(Ptr, Ptr, Ptr, *const i32) -> Ptr;
    eglMakeCurrent: fn(Ptr, Ptr, Ptr, Ptr) -> u32;
    eglCreateImageKHR: fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr;
    eglDestroyImageKHR: fn(Ptr, Ptr) -> u32;
    glEGLImageTargetTexture2DOES: fn(u32, Ptr) -> ();
    glGetString: fn(u32) -> *const c_char;
    glGenTextures: fn(i32, *mut u32) -> ();
    glDeleteTextures: fn(i32, *const u32) -> ();
    glBindTexture: fn(u32, u32) -> ();
    glGenFramebuffers: fn(i32, *mut u32) -> ();
    glDeleteFramebuffers: fn(i32, *const u32) -> ();
    glBindFramebuffer: fn(u32, u32) -> ();
    glFramebufferTexture2D: fn(u32, u32, u32, u32, i32) -> ();
    glCheckFramebufferStatus: fn(u32) -> u32;
    glReadPixels: fn(i32, i32, i32, i32, u32, u32, *mut u8) -> ();
    glGetError: fn() -> u32;
}

const TEXTURE_2D: u32 = 0x0de1;
const FRAMEBUFFER: u32 = 0x8d40;
const COLOUR: u32 = 0x8ce0;

/// A buffer the process knows.
struct Known {
    id: u32,
    w: i32,
    h: i32,
    image: Ptr,
    texture: u32,
    frame: u32,
    to: Map,
}

struct Card {
    gl: Gl,
    display: Ptr,
    all: Vec<Known>,
}

pub fn main(args: &[String]) {
    if let Err(e) = run(args) {
        eprintln!("segdesk: copying with the graphics card: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> io::Result<()> {
    let [node, fd] = args else {
        return Err(io::Error::other("--copier NODE FD"));
    };
    let fd: RawFd = fd.parse().map_err(io::Error::other)?;
    let mut sock = unsafe { UnixStream::from_raw_fd(fd) };
    let mut card = Card::open(node)?;
    sock.write_all(&[1])?;
    let (mut data, mut fds) = (Vec::new(), Vec::new());
    loop {
        let mut p = [PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        }];
        sys::wait(&mut p, -1)?;
        let mut buf = [0u8; 4096];
        match sys::recv_with_fds(fd, &mut buf, &mut fds) {
            Ok(0) => return Ok(()),
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
        while data.len() >= WORDS * 4 {
            let mut words = [0u32; WORDS];
            for (w, b) in words.iter_mut().zip(data.chunks_exact(4)) {
                *w = u32::from_ne_bytes(b.try_into().unwrap());
            }
            data.drain(..WORDS * 4);
            match words[0] {
                ADD if fds.len() >= 2 => {
                    let (from, to) = (fds.remove(0), fds.remove(0));
                    let r = card.add(&words, from, to);
                    sys::close_fd(from);
                    sys::close_fd(to);
                    r?;
                }
                COPY => {
                    card.copy(words[1])?;
                    sock.write_all(&[1])?;
                }
                _ => card.forget(words[1]),
            }
        }
    }
}

impl Card {
    fn open(node: &str) -> io::Result<Card> {
        let library = |name: &CStr| {
            let p = unsafe { dlopen(name.as_ptr(), 2) }; // RTLD_NOW
            let why = || io::Error::other(format!("no {}", name.to_string_lossy()));
            (!p.is_null()).then_some(p).ok_or_else(why)
        };
        let symbol = |l: Ptr, name: &CStr| unsafe { dlsym(l, name.as_ptr()) };
        let gbm = symbol(library(c"libgbm.so.1")?, c"gbm_create_device");
        let egl = library(c"libEGL.so.1")?;
        let find = symbol(egl, c"eglGetProcAddress");
        if gbm.is_null() || find.is_null() {
            return Err(io::Error::other("a library without its functions"));
        }
        type Gbm = unsafe extern "C" fn(c_int) -> Ptr;
        type Find = unsafe extern "C" fn(*const c_char) -> Ptr;
        let gbm = unsafe { std::mem::transmute::<Ptr, Gbm>(gbm) };
        let find = unsafe { std::mem::transmute::<Ptr, Find>(find) };
        let gl = Gl::find(&|name| unsafe { find(name.as_ptr()) })?;

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)?;
        // (The driver keeps it for as long as the process is there.)
        let device = unsafe { gbm(std::os::fd::IntoRawFd::into_raw_fd(file)) };
        let none = std::ptr::null_mut();
        const GBM: u32 = 0x31d7;
        const GLES: u32 = 0x30a0;
        let version = [0x3098, 2, 0x3038];
        let display = unsafe {
            let d = (gl.eglGetPlatformDisplay)(GBM, device, std::ptr::null());
            let (mut a, mut b) = (0, 0);
            if device.is_null()
                || (gl.eglInitialize)(d, &mut a, &mut b) == 0
                || (gl.eglBindAPI)(GLES) == 0
            {
                return Err(io::Error::other("the card has no OpenGL"));
            }
            let context = (gl.eglCreateContext)(d, none, none, version.as_ptr());
            if (gl.eglMakeCurrent)(d, none, none, context) == 0 {
                return Err(io::Error::other("no OpenGL context"));
            }
            d
        };
        // Drawn by the processor? Then it can as well read by itself.
        let name = unsafe { (gl.glGetString)(0x1f01) };
        if name.is_null() {
            return Err(io::Error::other("the card has no name"));
        }
        let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
        if ["llvmpipe", "softpipe"].iter().any(|n| name.starts_with(n)) {
            return Err(io::Error::other(format!("{name} is no card")));
        }
        Ok(Card {
            gl,
            display,
            all: Vec::new(),
        })
    }

    fn add(&mut self, m: &[u32; WORDS], from: RawFd, to: RawFd) -> io::Result<()> {
        let [_, id, w, h, offset, stride, format, low, high] = *m;
        let mut about = vec![
            0x3057,
            w as i32,
            0x3056,
            h as i32,
            0x3271,
            format as i32,
            0x3272,
            from,
            0x3273,
            offset as i32,
            0x3274,
            stride as i32,
        ];
        if (low as u64 | (high as u64) << 32) != NOT_TOLD {
            about.extend([0x3443, low as i32, 0x3444, high as i32]);
        }
        about.push(0x3038);
        const DMA_BUF: u32 = 0x3270;
        let none = std::ptr::null_mut();
        let gl = &self.gl;
        let map = Map::new(to, w as usize * h as usize * 4, 0, true)?;
        let (mut texture, mut frame) = (0, 0);
        let image = unsafe {
            let image = (gl.eglCreateImageKHR)(self.display, none, DMA_BUF, none, about.as_ptr());
            if image.is_null() {
                return Err(io::Error::other("the card does not know a buffer"));
            }
            (gl.glGenTextures)(1, &mut texture);
            (gl.glBindTexture)(TEXTURE_2D, texture);
            (gl.glEGLImageTargetTexture2DOES)(TEXTURE_2D, image);
            (gl.glGenFramebuffers)(1, &mut frame);
            (gl.glBindFramebuffer)(FRAMEBUFFER, frame);
            (gl.glFramebufferTexture2D)(FRAMEBUFFER, COLOUR, TEXTURE_2D, texture, 0);
            image
        };
        self.all.push(Known {
            id,
            w: w as i32,
            h: h as i32,
            image,
            texture,
            frame,
            to: map,
        });
        match unsafe { (gl.glCheckFramebufferStatus)(FRAMEBUFFER) } {
            0x8cd5 => Ok(()),
            s => Err(io::Error::other(format!(
                "a buffer is not to be read ({s:#x})"
            ))),
        }
    }

    fn copy(&mut self, id: u32) -> io::Result<()> {
        let k = self.all.iter_mut().find(|k| k.id == id);
        let k = k.ok_or_else(|| io::Error::other("an unknown buffer"))?;
        const BGRA: u32 = 0x80e1;
        const BYTES: u32 = 0x1401;
        let e = unsafe {
            (self.gl.glBindFramebuffer)(FRAMEBUFFER, k.frame);
            (self.gl.glReadPixels)(0, 0, k.w, k.h, BGRA, BYTES, k.to.bytes_mut().as_mut_ptr());
            (self.gl.glGetError)()
        };
        match e {
            0 => Ok(()),
            e => Err(io::Error::other(format!("OpenGL's error {e:#x}"))),
        }
    }

    fn forget(&mut self, id: u32) {
        let gl = &self.gl;
        for k in self.all.extract_if(.., |k| k.id == id) {
            unsafe {
                (gl.glDeleteFramebuffers)(1, &k.frame);
                (gl.glDeleteTextures)(1, &k.texture);
                (gl.eglDestroyImageKHR)(self.display, k.image);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_read_without_their_gaps() {
        // Two rows of two pixels, 12 bytes apart, after 4 bytes.
        let fd = sys::memfd(4096).unwrap();
        let mut map = Map::new(fd, 4096, 0, true).unwrap();
        for (i, b) in map.bytes_mut()[4..28].iter_mut().enumerate() {
            *b = i as u8;
        }
        let from = Source {
            fd,
            w: 2,
            h: 2,
            offset: 4,
            stride: 12,
            format: 0,
            modifier: 0,
            map: Some(&map),
        };
        let got = read(&from).unwrap();
        assert_eq!(
            got,
            [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]
        );
        let mut other = got.clone();
        other[3] = 99;
        assert!(same(&got, &other));
        other[4] = 99;
        assert!(!same(&got, &other));
        sys::close_fd(fd);
    }
}
