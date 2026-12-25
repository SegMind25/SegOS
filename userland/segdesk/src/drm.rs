//! The screen, through DRM/KMS: the first connected connector's preferred
//! mode, two dumb buffers of which one is shown while the other is drawn
//! into (they change places between two pictures of the screen; where the
//! driver cannot do that, one is repainted with DIRTYFB), and a hardware
//! cursor. A program's own buffer can be shown in their place (`Fb`).

use crate::copier::Source;
use crate::sys::{self, Map, iow, iowr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

const GETRESOURCES: u8 = 0xa0;
const GETCONNECTOR: u8 = 0xa7;
const GETENCODER: u8 = 0xa6;
const SETCRTC: u8 = 0xa2;
const CURSOR: u8 = 0xa3;
const ADDFB: u8 = 0xae;
const RMFB: u8 = 0xaf;
const PAGE_FLIP: u8 = 0xb0;
const DIRTYFB: u8 = 0xb1;
const ADDFB2: u8 = 0xb8;
const GEM_CLOSE: u8 = 0x09;
const FD_TO_HANDLE: u8 = 0x2e;
const CREATE_DUMB: u8 = 0xb2;
const MAP_DUMB: u8 = 0xb3;
const HANDLE_TO_FD: u8 = 0x2d;
const MODEINFO: usize = 68;

/// XRGB8888, which is what the screen shows.
const XR24: u32 = 0x3432_5258;
/// A flip that is not over by then never will be.
const LOST: Duration = Duration::from_millis(500);

/// A program's buffer as the screen can show it.
pub struct Fb {
    pub id: u32,
    file: Option<Rc<File>>,
}

impl Fb {
    /// None if the screen cannot show such a buffer.
    fn new(file: &Rc<File>, s: &Source) -> Option<Fb> {
        let fd = file.as_raw_fd();
        let mut p = [0u8; 12];
        put32(&mut p, 8, s.fd as u32);
        sys::ioctl_bytes(fd, iowr(b'd', FD_TO_HANDLE, 12), &mut p).ok()?;
        let handle = get32(&p, 0);
        let mut f = [0u8; 104];
        put32(&mut f, 4, s.w as u32);
        put32(&mut f, 8, s.h as u32);
        put32(&mut f, 12, XR24);
        put32(&mut f, 20, handle);
        put32(&mut f, 36, s.stride as u32);
        put32(&mut f, 52, s.offset as u32);
        if s.modifier != segcopy::NOT_TOLD {
            put32(&mut f, 16, 2); // DRM_MODE_FB_MODIFIERS
            put64(&mut f, 72, s.modifier);
        }
        let mut made = sys::ioctl_bytes(fd, iowr(b'd', ADDFB2, 104), &mut f);
        // Drivers that know no modifiers have rows, but not their name.
        if made.is_err() && s.modifier == 0 {
            put32(&mut f, 16, 0);
            made = sys::ioctl_bytes(fd, iowr(b'd', ADDFB2, 104), &mut f);
        }
        // (The framebuffer keeps the memory.)
        let mut c = [0u8; 8];
        put32(&mut c, 0, handle);
        let _ = sys::ioctl_bytes(fd, iow(b'd', GEM_CLOSE, 8), &mut c);
        if let Err(e) = made {
            eprintln!("segdesk: a program's pictures cannot go straight to the screen: {e}");
            return None;
        }
        Some(Fb {
            id: get32(&f, 0),
            file: Some(file.clone()),
        })
    }

    /// One of no screen, for tests.
    #[cfg(test)]
    pub fn none(id: u32) -> Fb {
        Fb { id, file: None }
    }
}

impl Drop for Fb {
    fn drop(&mut self) {
        if let Some(f) = &self.file {
            let mut id = self.id.to_ne_bytes();
            let _ = sys::ioctl_bytes(f.as_raw_fd(), iowr(b'd', RMFB, 4), &mut id);
        }
    }
}

/// Makes a program's buffer one that the screen can show.
pub type Importer = Box<dyn Fn(&Source) -> Option<Fb>>;

/// A buffer of the screen's own.
struct Page {
    fb: u32,
    map: Map,
    pitch: usize,
    /// The rows (from, to) in which it is not what was drawn last.
    stale: (i32, i32),
}

pub struct Screen {
    file: Rc<File>,
    pub w: i32,
    pub h: i32,
    /// The first is drawn into next. If there are two.
    pages: Vec<Page>,
    /// The framebuffer that is shown, or will be after the flip.
    on: u32,
    /// Since when a flip is under way.
    flip: Option<Instant>,
    /// The driver can flip, and says when it did.
    pub flips: bool,
    /// The time between two pictures of the screen.
    pub period: Duration,
    crtc: u32,
    connector: u32,
    mode: Vec<u8>,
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

/// A buffer as others can be given it.
fn exported(file: &File, handle: u32) -> io::Result<i32> {
    let mut p = [0u8; 12];
    put32(&mut p, 0, handle);
    put32(&mut p, 4, 0o2_000_002); // DRM_CLOEXEC | DRM_RDWR
    let nr = iowr(b'd', HANDLE_TO_FD, p.len());
    sys::ioctl_bytes(file.as_raw_fd(), nr, &mut p)?;
    Ok(get32(&p, 8) as i32)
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
        let fd = exported(&file, handle)?;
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
            pages: vec![Page {
                fb: 0,
                map: Map::new(fd, len, 0, true)?,
                pitch: w as usize * 4,
                stale: (0, 0),
            }],
            // SAFETY: just made, nobody else's.
            file: Rc::new(unsafe { File::from_raw_fd(fd) }),
            w,
            h,
            on: 0,
            flip: None,
            flips: false,
            period: Duration::from_millis(16),
            crtc: 0,
            connector: 0,
            mode: Vec::new(),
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
        let page = || -> io::Result<Page> {
            let (fb, map, pitch) = dumb_fb(fd, w, h)?;
            let stale = (0, h as i32);
            Ok(Page {
                fb,
                map,
                pitch,
                stale,
            })
        };
        let mut pages = vec![page()?];
        pages.extend(page());
        let mut screen = Screen {
            file: Rc::new(file),
            w: w as i32,
            h: h as i32,
            flips: pages.len() == 2,
            on: 0,
            flip: None,
            period: period(&mode),
            pages,
            crtc,
            connector: conn,
            mode,
            cursor: None,
            hot: (0, 0),
        };
        let first = screen.pages.len() - 1;
        screen.set(screen.pages[first].fb)?;
        Ok(screen)
    }

    /// Shows a framebuffer at once.
    fn set(&mut self, fb: u32) -> io::Result<()> {
        let mut conn_ids = [self.connector];
        let mut sc = [0u8; 36 + MODEINFO];
        put64(&mut sc, 0, conn_ids.as_mut_ptr() as u64);
        put32(&mut sc, 8, 1);
        put32(&mut sc, 12, self.crtc);
        put32(&mut sc, 16, fb);
        put32(&mut sc, 32, 1); // mode_valid
        sc[36..].copy_from_slice(&self.mode);
        self.ioctl(SETCRTC, &mut sc)?;
        self.on = fb;
        Ok(())
    }

    /// Shows a framebuffer from the screen's next picture on.
    fn flip_to(&mut self, fb: u32) -> io::Result<()> {
        let mut p = [0u8; 24];
        put32(&mut p, 0, self.crtc);
        put32(&mut p, 4, fb);
        put32(&mut p, 8, 1); // DRM_MODE_PAGE_FLIP_EVENT
        self.ioctl(PAGE_FLIP, &mut p)?;
        self.on = fb;
        self.flip = Some(Instant::now());
        Ok(())
    }

    /// Shows a program's buffer; false if that cannot be.
    pub fn show(&mut self, fb: &Fb) -> bool {
        match self.flip_to(fb.id) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("segdesk: showing a program's own picture: {e}");
                false
            }
        }
    }

    /// What makes programs' buffers ones that `show` takes.
    pub fn importer(&self) -> Option<Importer> {
        let file = self.file.clone();
        self.flips
            .then(|| Box::new(move |s: &Source| Fb::new(&file, s)) as Importer)
    }

    /// What to wait for (to be read) while a flip is under way.
    pub fn flipping(&self) -> Option<i32> {
        self.flip.map(|_| self.file.as_raw_fd())
    }

    /// Whether the last flip is over; `told`: there is something to read.
    pub fn flipped(&mut self, told: bool) -> bool {
        use std::io::Read;
        if told {
            let mut b = [0u8; 1024];
            let n = (&*self.file).read(&mut b).unwrap_or(0);
            let mut at = 0;
            while at + 8 <= n {
                if get32(&b, at) == 2 {
                    self.flip = None; // DRM_EVENT_FLIP_COMPLETE
                }
                at += (get32(&b, at + 4) as usize).max(8);
            }
        }
        // (One that was lost must not stop the desktop.)
        if self.flip.is_some_and(|t| t.elapsed() > LOST) {
            self.flip = None;
        }
        self.flip.is_none()
    }

    /// Copies rows `y0..y1` of `frame` (w*h pixels) to the screen. Not
    /// while a flip is under way.
    pub fn present(&mut self, frame: &[u32], y0: i32, y1: i32) {
        let (y0, y1) = (y0.max(0), y1.min(self.h));
        for p in &mut self.pages {
            p.stale = match p.stale {
                (a, b) if a < b => (a.min(y0), b.max(y1)),
                _ => (y0, y1),
            };
        }
        if self.flips {
            self.paint(0, frame);
            match self.flip_to(self.pages[0].fb) {
                Ok(()) => {
                    self.pages.swap(0, 1);
                    return;
                }
                // Somebody else has the screen for now.
                Err(e) if matches!(e.raw_os_error(), Some(1 | 13 | 16)) => {}
                Err(e) => {
                    eprintln!("segdesk: the screen's pictures cannot be flipped: {e}");
                    self.flips = false;
                }
            }
        }
        let last = self.pages.len() - 1;
        self.paint(last, frame);
        let fb = self.pages[last].fb;
        if self.on != fb {
            let _ = self.set(fb);
        }
        let clip = [0, y0 as u16, self.w as u16, y1 as u16];
        let mut d = [0u8; 24];
        put32(&mut d, 0, fb);
        put32(&mut d, 12, 1);
        put64(&mut d, 16, clip.as_ptr() as u64);
        let _ = self.ioctl(DIRTYFB, &mut d);
    }

    /// Brings one of the pages up to date.
    fn paint(&mut self, page: usize, frame: &[u32]) {
        let w = self.w as usize;
        let p = &mut self.pages[page];
        let stride = p.pitch / 4;
        let words = p.map.words_mut();
        for y in p.stale.0 as usize..p.stale.1.max(p.stale.0) as usize {
            words[y * stride..y * stride + w].copy_from_slice(&frame[y * w..(y + 1) * w]);
        }
        p.stale = (0, 0);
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

/// The time between two pictures of the screen in a mode: its clock in kHz
/// goes through all the pixels, those not seen too.
fn period(mode: &[u8]) -> Duration {
    let all = get16(mode, 10) as u64 * get16(mode, 20) as u64;
    match get32(mode, 0) as u64 {
        0 => Duration::from_millis(16),
        clock => Duration::from_micros((all * 1000 / clock).clamp(2_000, 50_000)),
    }
}

/// Whether the graphics card that programs draw with is one of Intel's.
pub fn intel(node: &Path) -> bool {
    let name = node.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let driver = std::fs::read_link(format!("/sys/class/drm/{name}/device/driver"));
    driver.is_ok_and(|d| d.ends_with("i915") || d.ends_with("xe"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_often_the_screen_shows_a_picture() {
        // 1920x1080 at 60 Hz: 148.5 MHz, 2200 by 1125 in all.
        let mut m = [0u8; MODEINFO];
        put32(&mut m, 0, 148_500);
        m[10..12].copy_from_slice(&2200u16.to_ne_bytes());
        m[20..22].copy_from_slice(&1125u16.to_ne_bytes());
        assert_eq!(period(&m), Duration::from_micros(16_666));
        assert_eq!(period(&[0; MODEINFO]), Duration::from_millis(16));
    }
}
