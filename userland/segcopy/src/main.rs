//! `segcopy`: has the graphics card copy pictures out of its memory, for
//! the desktop (`userland/segdesk/src/copier.rs`), which cannot do it: it is
//! linked with all it needs, and OpenGL is a library to load.

#[path = "../../segdesk/src/sys.rs"]
#[allow(dead_code)] // (The desktop needs more of it.)
mod sys;

use segcopy::{ADD, COPY, NOT_TOLD, WORDS};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::{self, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use sys::{Map, POLLIN, PollFd};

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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("segdesk: copying with the graphics card: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> io::Result<()> {
    let [node, fd] = args else {
        return Err(io::Error::other("usage: segcopy NODE FD"));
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
                    // (Its copies are answered with no.)
                    if let Err(e) = r {
                        eprintln!("segdesk: copying with the graphics card: {e}");
                        card.forget(words[1]);
                    }
                }
                COPY => {
                    let done = card.copy(words[1]).is_ok();
                    sock.write_all(&[done as u8])?;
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
