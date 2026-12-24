//! The screen, through DRM/KMS: the first connected connector's preferred
//! mode, one dumb buffer shown on its CRTC (repainted with DIRTYFB after
//! each frame), and a hardware cursor.

use crate::sys::{self, Map, iowr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GETRESOURCES: u8 = 0xa0;
const GETCONNECTOR: u8 = 0xa7;
const GETENCODER: u8 = 0xa6;
const SETCRTC: u8 = 0xa2;
const CURSOR: u8 = 0xa3;
const ADDFB: u8 = 0xae;
const DIRTYFB: u8 = 0xb1;
const CREATE_DUMB: u8 = 0xb2;
const MAP_DUMB: u8 = 0xb3;
const HANDLE_TO_FD: u8 = 0x2d;
const MODEINFO: usize = 68;

pub struct Screen {
    file: File,
    pub w: i32,
    pub h: i32,
    fb: u32,
    map: Map,
    pitch: usize,
    crtc: u32,
    cursor: Option<(u32, Map, usize)>,
    /// The point in the cursor's image that points.
    hot: (i32, i32),
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_ne_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_ne_bytes());
}
fn get32(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap())
}
fn get16(b: &[u8], o: usize) -> u16 {
    u16::from_ne_bytes(b[o..o + 2].try_into().unwrap())
}

/// What is in /dev/dri under names that start like this, in order.
fn nodes(start: &str) -> Vec<PathBuf> {
    let all = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten();
    let named = |p: &PathBuf| {
        let name = p.file_name().and_then(|n| n.to_str());
        name.is_some_and(|n| n.starts_with(start))
    };
    let mut all: Vec<PathBuf> = all.map(|e| e.path()).filter(named).collect();
    all.sort();
    all
}

/// The graphics card programs draw with: the one the screen is on, if it
/// can, else the first that can.
pub fn render_node() -> Option<PathBuf> {
    // (Its nodes are in one directory of /sys.)
    let of_screen = || {
        let card = nodes("card").into_iter().find(|c| connected(c))?;
        let drm = format!("/sys/class/drm/{}/device/drm", card.file_name()?.to_str()?);
        let mut all = std::fs::read_dir(drm).ok()?.flatten();
        let node = all.find(|e| e.file_name().to_string_lossy().starts_with("renderD"))?;
        let node = PathBuf::from("/dev/dri").join(node.file_name());
        node.exists().then_some(node)
    };
    of_screen().or_else(|| nodes("renderD").into_iter().next())
}

/// Whether the processor can read what this graphics card draws, as the
/// desktop does: some drivers (for virtual machines) do not let it.
pub fn readable(node: &Path) -> bool {
    let of = |n: &Path| {
        let name = n.file_name()?.to_str()?;
        std::fs::canonicalize(format!("/sys/class/drm/{name}/device")).ok()
    };
    let cards = nodes("card").into_iter();
    let mut card = cards.filter(|c| of(c).is_some() && of(c) == of(node));
    let look = |card: PathBuf| -> io::Result<()> {
        let file = OpenOptions::new().read(true).write(true).open(card)?;
        let (handle, _map, pitch) = dumb(file.as_raw_fd(), 64, 64)?;
        let mut p = [0u8; 12];
        put32(&mut p, 0, handle);
        put32(&mut p, 4, 0o2_000_002); // DRM_CLOEXEC | DRM_RDWR
        let nr = iowr(b'd', HANDLE_TO_FD, p.len());
        sys::ioctl_bytes(file.as_raw_fd(), nr, &mut p)?;
        let fd = get32(&p, 8) as i32;
        let map = Map::new(fd, pitch * 64, 0, false);
        sys::close_fd(fd);
        map.map(|_| ())
    };
    card.next().is_none_or(|c| look(c).is_ok())
}

/// The node programs draw with that has this device number.
pub fn node_of(dev: u64) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let is = |p: &PathBuf| std::fs::metadata(p).is_ok_and(|m| m.rdev() == dev);
    nodes("renderD").into_iter().find(is)
}

/// Whether /sys says that a screen is connected to this card.
fn connected(card: &Path) -> bool {
    let Some(name) = card.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let all = std::fs::read_dir(format!("/sys/class/drm/{name}"));
    all.into_iter().flatten().flatten().any(|e| {
        e.file_name().to_string_lossy().starts_with(name)
            && std::fs::read_to_string(e.path().join("status"))
                .is_ok_and(|s| s.trim() == "connected")
    })
}

impl Screen {
    /// The first card with a screen. Waits a little for one: drivers may
    /// still be starting.
    pub fn find() -> io::Result<Screen> {
        let since = Instant::now();
        loop {
            let mut why = io::Error::other("there is no graphics card");
            for card in nodes("card") {
                match Screen::open(&card) {
                    Ok(s) => return Ok(s),
                    Err(e) => why = io::Error::new(e.kind(), format!("{}: {e}", card.display())),
                }
            }
            if since.elapsed() > Duration::from_secs(10) {
                return Err(why);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// No screen: the desktop draws into memory, for tests on a computer
    /// whose screen is another desktop's, or that has none.
    pub fn without(w: i32, h: i32) -> io::Result<Screen> {
        use std::os::fd::FromRawFd;
        let len = (w * h * 4) as usize;
        let fd = sys::memfd(len)?;
        Ok(Screen {
            map: Map::new(fd, len, 0, true)?,
            // SAFETY: just made, nobody else's.
            file: unsafe { File::from_raw_fd(fd) },
            w,
            h,
            fb: 0,
            pitch: w as usize * 4,
            crtc: 0,
            cursor: None,
            hot: (0, 0),
        })
    }

    fn ioctl(&self, nr: u8, arg: &mut [u8]) -> io::Result<()> {
        sys::ioctl_bytes(self.file.as_raw_fd(), iowr(b'd', nr, arg.len()), arg)
    }

    fn open(path: &Path) -> io::Result<Screen> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();
        let call = |nr: u8, arg: &mut [u8]| sys::ioctl_bytes(fd, iowr(b'd', nr, arg.len()), arg);
        // The resources: CRTC and connector ids.
        let mut res = [0u8; 64];
        call(GETRESOURCES, &mut res)?;
        let (ncrtc, nconn) = (get32(&res, 36) as usize, get32(&res, 40) as usize);
        let mut crtcs = vec![0u32; ncrtc.max(1)];
        let mut conns = vec![0u32; nconn.max(1)];
        let mut res = [0u8; 64];
        put64(&mut res, 8, crtcs.as_mut_ptr() as u64);
        put64(&mut res, 16, conns.as_mut_ptr() as u64);
        put32(&mut res, 36, ncrtc as u32);
        put32(&mut res, 40, nconn as u32);
        call(GETRESOURCES, &mut res)?;
        // The first connected connector and its first (preferred) mode.
        let mut chosen = None;
        for &conn in &conns[..nconn] {
            let mut c = [0u8; 80];
            put32(&mut c, 48, conn);
            call(GETCONNECTOR, &mut c)?;
            let nmodes = get32(&c, 32) as usize;
            if get32(&c, 60) != 1 || nmodes == 0 {
                continue; // not connected
            }
            let mut modes = vec![0u8; nmodes * MODEINFO];
            let mut c2 = [0u8; 80];
            put64(&mut c2, 8, modes.as_mut_ptr() as u64);
            put32(&mut c2, 32, nmodes as u32);
            put32(&mut c2, 48, conn);
            call(GETCONNECTOR, &mut c2)?;
            let encoder = get32(&c2, 44);
            let mut crtc = crtcs[0];
            if encoder != 0 {
                let mut e = [0u8; 20];
                put32(&mut e, 0, encoder);
                if call(GETENCODER, &mut e).is_ok() && get32(&e, 8) != 0 {
                    crtc = get32(&e, 8);
                }
            }
            chosen = Some((conn, crtc, modes[..MODEINFO].to_vec()));
            break;
        }
        let (conn, crtc, mode) = chosen.ok_or_else(|| io::Error::other("no connected display"))?;
        let (w, h) = (get16(&mode, 4) as u32, get16(&mode, 14) as u32);
        let (fb, map, pitch) = dumb_fb(fd, w, h)?;
        let screen = Screen {
            file,
            w: w as i32,
            h: h as i32,
            fb,
            map,
            pitch,
            crtc,
            cursor: None,
            hot: (0, 0),
        };
        // Show it.
        let mut conn_ids = [conn];
        let mut sc = [0u8; 36 + MODEINFO];
        put64(&mut sc, 0, conn_ids.as_mut_ptr() as u64);
        put32(&mut sc, 8, 1);
        put32(&mut sc, 12, crtc);
        put32(&mut sc, 16, fb);
        put32(&mut sc, 32, 1); // mode_valid
        sc[36..].copy_from_slice(&mode);
        screen.ioctl(SETCRTC, &mut sc)?;
        Ok(screen)
    }

    /// Copies rows `y0..y1` of `frame` (w*h pixels) to the screen.
    pub fn present(&mut self, frame: &[u32], y0: i32, y1: i32) {
        let w = self.w as usize;
        let stride = self.pitch / 4;
        let words = self.map.words_mut();
        for y in y0.max(0) as usize..(y1.min(self.h)) as usize {
            words[y * stride..y * stride + w].copy_from_slice(&frame[y * w..(y + 1) * w]);
        }
        let clip = [0, y0.max(0) as u16, self.w as u16, y1.min(self.h) as u16];
        let mut d = [0u8; 24];
        put32(&mut d, 0, self.fb);
        put32(&mut d, 12, 1);
        put64(&mut d, 16, clip.as_ptr() as u64);
        let _ = self.ioctl(DIRTYFB, &mut d);
    }

    /// Sets the cursor image (64x64 ARGB, premultiplied).
    pub fn set_cursor(&mut self, image: &[u32], hot: (i32, i32)) -> io::Result<()> {
        let fd = self.file.as_raw_fd();
        self.hot = hot;
        let (handle, mut map, pitch) = match self.cursor.take() {
            Some(c) => c,
            None => dumb(fd, 64, 64)?,
        };
        let stride = pitch / 4;
        let words = map.words_mut();
        for y in 0..64 {
            words[y * stride..y * stride + 64].copy_from_slice(&image[y * 64..(y + 1) * 64]);
        }
        self.cursor = Some((handle, map, pitch));
        let mut c = [0u8; 28];
        put32(&mut c, 0, 1 | 2); // BO | MOVE
        put32(&mut c, 4, self.crtc);
        put32(&mut c, 16, 64);
        put32(&mut c, 20, 64);
        put32(&mut c, 24, handle);
        self.ioctl(CURSOR, &mut c)
    }

    pub fn move_cursor(&mut self, x: i32, y: i32) {
        if self.cursor.is_none() {
            return;
        }
        let mut c = [0u8; 28];
        put32(&mut c, 0, 2); // MOVE
        put32(&mut c, 4, self.crtc);
        put32(&mut c, 8, (x - self.hot.0) as u32);
        put32(&mut c, 12, (y - self.hot.1) as u32);
        let _ = self.ioctl(CURSOR, &mut c);
    }
}

/// A dumb buffer: its handle, a mapping of it, and its pitch.
fn dumb(fd: i32, w: u32, h: u32) -> io::Result<(u32, Map, usize)> {
    let mut c = [0u8; 32];
    put32(&mut c, 0, h);
    put32(&mut c, 4, w);
    put32(&mut c, 8, 32);
    sys::ioctl_bytes(fd, iowr(b'd', CREATE_DUMB, 32), &mut c)?;
    let (handle, pitch) = (get32(&c, 16), get32(&c, 20) as usize);
    let size = u64::from_ne_bytes(c[24..32].try_into().unwrap()) as usize;
    let mut m = [0u8; 16];
    put32(&mut m, 0, handle);
    sys::ioctl_bytes(fd, iowr(b'd', MAP_DUMB, 16), &mut m)?;
    let off = u64::from_ne_bytes(m[8..16].try_into().unwrap());
    let map = Map::new(fd, size, off as i64, true)?;
    Ok((handle, map, pitch))
}

/// A dumb buffer wrapped in a framebuffer (XRGB8888).
fn dumb_fb(fd: i32, w: u32, h: u32) -> io::Result<(u32, Map, usize)> {
    let (handle, map, pitch) = dumb(fd, w, h)?;
    let mut f = [0u8; 28];
    put32(&mut f, 4, w);
    put32(&mut f, 8, h);
    put32(&mut f, 12, pitch as u32);
    put32(&mut f, 16, 32);
    put32(&mut f, 20, 24);
    put32(&mut f, 24, handle);
    sys::ioctl_bytes(fd, iowr(b'd', ADDFB, 28), &mut f)?;
    Ok((get32(&f, 0), map, pitch))
}
