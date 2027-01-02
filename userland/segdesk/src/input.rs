//! Keyboard, mouse and tablet, from evdev (`/dev/input/event*`). The devices are
//! grabbed, so key presses do not also reach the text console.

use crate::pad::Pad;
use crate::sys::{self, iow};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
/// A tablet's largest coordinate.
pub const ABS_MAX: i32 = 32767;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_WHEEL: u16 = 8;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
/// The buttons of joysticks and game controllers start here, and those that
/// say what touches a tablet or touchpad.
const BTN_JOYSTICK: u16 = 0x120;
pub const BTN_TOOLS: u16 = 0x140;
const TOOL_PEN: u16 = 0x140;
pub const TOOL_FINGER: u16 = 0x145;
pub const BTN_TOUCH: u16 = 0x14a;

/// The environment variable with a session's input devices: their file
/// descriptors, separated by commas.
pub const SESSION_FDS: &str = "SEGDESK_INPUT_FDS";
/// The one with a socket, on which those plugged in later come.
pub const SESSION_MORE: &str = "SEGDESK_INPUT_MORE";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub ty: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub fn new(ty: u16, code: u16, value: i32) -> Event {
        Event { ty, code, value }
    }
}

/// A device, and what is made of its events.
struct Device {
    file: File,
    kind: Kind,
}

enum Kind {
    /// A keyboard or a mouse: as it says.
    Plain,
    /// It says where on the screen: a tablet, or a touch screen.
    Screen {
        x: Axis,
        y: Axis,
    },
    Pad(Box<Pad>),
}

/// The bits a device answers a question with.
fn bits(f: &File, what: u8) -> Option<[u8; 96]> {
    let mut b = [0u8; 96];
    let ask = sys::ior(b'E', what, b.len());
    sys::ioctl_bytes(f.as_raw_fd(), ask, &mut b).ok()?;
    Some(b)
}

fn has(b: &[u8; 96], bit: u16) -> bool {
    b[bit as usize / 8] >> (bit % 8) & 1 == 1
}

impl Device {
    /// None if the desktop has no use for it: games read their
    /// controllers themselves.
    fn new(file: File) -> Option<Device> {
        const KEYS: u8 = 0x20 + EV_KEY as u8;
        const MOVES: u8 = 0x20 + EV_REL as u8;
        const PLACES: u8 = 0x20 + EV_ABS as u8;
        const LETTER_A: u16 = 30;
        let (Some(keys), Some(rel)) = (bits(&file, KEYS), bits(&file, MOVES)) else {
            let kind = Kind::Plain;
            return Some(Device { file, kind });
        };
        let abs = bits(&file, PLACES).unwrap_or([0; 96]);
        let axis = |code| Axis::of(&file, code);
        let kind = if has(&abs, ABS_X) && has(&keys, TOOL_FINGER) && !has(&keys, TOOL_PEN) {
            Kind::Pad(Box::new(Pad::new(axis(ABS_X)?, axis(ABS_Y)?)))
        } else if has(&abs, ABS_X) && (has(&keys, BTN_TOUCH) || has(&keys, BTN_LEFT)) {
            let (x, y) = (axis(ABS_X)?, axis(ABS_Y)?);
            Kind::Screen { x, y }
        } else if (BTN_JOYSTICK..BTN_TOOLS).any(|k| has(&keys, k)) && !has(&keys, LETTER_A) {
            return None;
        } else if (1..=0xffu16).any(|k| has(&keys, k)) || has(&rel, REL_X) {
            Kind::Plain
        } else {
            return None;
        };
        Some(Device { file, kind })
    }
}

/// How often to look for new devices.
const AGAIN: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Devices {
    all: Vec<Device>,
    /// Names in /dev/input that have been looked at.
    seen: BTreeSet<String>,
    /// When /dev/input is looked at again; None for a session, that is
    /// sent its devices.
    next: Option<Instant>,
    /// Where a login manager sends those that come later.
    more: Option<UnixStream>,
}

impl Devices {
    pub fn open() -> Devices {
        let mut d = Devices::default();
        d.look();
        d.next = Some(Instant::now() + AGAIN);
        d
    }

    /// Looks for new devices, when it is time.
    pub fn look_again(&mut self) {
        if self.next.is_some_and(|t| t <= Instant::now()) {
            self.look();
            self.next = Some(Instant::now() + AGAIN);
        }
    }

    /// Takes the devices that have come since the last look; gives their
    /// descriptors.
    pub fn look(&mut self) -> Vec<RawFd> {
        let mut new = Vec::new();
        let mut there = BTreeSet::new();
        for e in std::fs::read_dir("/dev/input")
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("event") {
                continue;
            }
            if self.seen.contains(&name) {
                there.insert(name);
                continue;
            }
            // (One that cannot be opened yet is tried again.)
            // (Written to for the lights only.)
            let both = File::options().read(true).write(true).open(e.path());
            let Ok(f) = both.or_else(|_| File::open(e.path())) else {
                continue;
            };
            there.insert(name);
            if let Some(d) = Device::new(f) {
                let fd = d.file.as_raw_fd();
                // EVIOCGRAB
                let _ = sys::ioctl_int(fd, iow(b'E', 0x90, 4), 1);
                self.all.push(d);
                new.push(fd);
            }
        }
        self.seen = there;
        new
    }

    /// The devices a login manager opened for this session, from the
    /// environment it gave: a user may not open them, and it takes them
    /// back when the session ends. Programs started later get none.
    pub fn from_session() -> Option<Devices> {
        let fds = |name| {
            let list = std::env::var(name).unwrap_or_default();
            // Nothing else runs yet that could read the environment.
            unsafe { std::env::remove_var(name) };
            let ours = |n: &str| n.parse::<RawFd>().ok().filter(|&fd| fd > 2);
            let all: Vec<RawFd> = list.split(',').filter_map(ours).collect();
            all.into_iter()
                .filter(|&fd| sys::set_cloexec(fd, true).is_ok())
        };
        let mut d = Devices::default();
        for fd in fds(SESSION_FDS) {
            // SAFETY: ours alone, from the login manager.
            d.add(unsafe { File::from_raw_fd(fd) });
        }
        // SAFETY: as above.
        d.more = fds(SESSION_MORE)
            .next()
            .map(|fd| unsafe { UnixStream::from_raw_fd(fd) });
        (!d.all.is_empty() || d.more.is_some()).then_some(d)
    }

    fn add(&mut self, f: File) {
        self.all.extend(Device::new(f));
    }

    /// Takes the devices back from whoever still has them open.
    pub fn revoke(&mut self) {
        for d in std::mem::take(&mut self.all) {
            // EVIOCREVOKE
            let _ = sys::ioctl_int(d.file.as_raw_fd(), iow(b'E', 0x91, 4), 0);
        }
    }

    pub fn fds(&self) -> Vec<RawFd> {
        let more = self.more.iter().map(|m| m.as_raw_fd());
        self.devices().into_iter().chain(more).collect()
    }

    pub fn devices(&self) -> Vec<RawFd> {
        self.all.iter().map(|d| d.file.as_raw_fd()).collect()
    }

    /// Turns the keyboards' lights for Num Lock and Caps Lock on and off:
    /// the kernel leaves them to who has grabbed the keyboard.
    pub fn lights(&mut self, num: bool, caps: bool) {
        const EV_LED: u16 = 0x11;
        for d in &mut self.all {
            if !matches!(d.kind, Kind::Plain) {
                continue;
            }
            let mut b = Vec::new();
            for (ty, code, on) in [(EV_LED, 0u16, num), (EV_LED, 1, caps), (0, 0, false)] {
                b.extend([0u8; 16]);
                b.extend(ty.to_ne_bytes());
                b.extend(code.to_ne_bytes());
                b.extend((on as i32).to_ne_bytes());
            }
            // (Mice have none, and say so.)
            let _ = d.file.write(&b);
        }
    }

    /// The events waiting on device `fd`. One that is gone is forgotten.
    pub fn read(&mut self, fd: RawFd) -> Vec<Event> {
        if self.more.as_ref().is_some_and(|m| m.as_raw_fd() == fd) {
            let mut fds = Vec::new();
            match sys::recv_with_fds(fd, &mut [0u8; 16], &mut fds) {
                Ok(0) | Err(_) if fds.is_empty() => self.more = None,
                _ => {}
            }
            for fd in fds {
                // SAFETY: just received, nobody else's.
                self.add(unsafe { File::from_raw_fd(fd) });
            }
            return Vec::new();
        }
        let Some(i) = self.all.iter().position(|d| d.file.as_raw_fd() == fd) else {
            return Vec::new();
        };
        let mut buf = [0u8; 24 * 64];
        let n = match self.all[i].file.read(&mut buf) {
            Ok(n) if n > 0 => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Vec::new(),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Vec::new(),
            _ => {
                self.all.remove(i);
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for e in buf[..n - n % 24].as_chunks::<24>().0.iter() {
            let long = |o: usize| i64::from_ne_bytes(e[o..o + 8].try_into().unwrap());
            let ms = long(0) * 1000 + long(8) / 1000;
            let ev = Event::new(
                u16::from_ne_bytes([e[16], e[17]]),
                u16::from_ne_bytes([e[18], e[19]]),
                i32::from_ne_bytes([e[20], e[21], e[22], e[23]]),
            );
            match &mut self.all[i].kind {
                Kind::Plain => out.push(ev),
                Kind::Screen { x, y } => out.extend(on_screen(ev, x, y)),
                Kind::Pad(p) => p.event(ev, ms, &mut out),
            }
        }
        out
    }
}

/// What a tablet or touch screen says, as a tablet with `ABS_MAX`, whose
/// button is the finger.
fn on_screen(ev: Event, x: &Axis, y: &Axis) -> Option<Event> {
    let place = |a: &Axis| Event {
        value: (a.part(ev.value) * ABS_MAX as f64) as i32,
        ..ev
    };
    match (ev.ty, ev.code) {
        (EV_ABS, ABS_X) => Some(place(x)),
        (EV_ABS, ABS_Y) => Some(place(y)),
        (EV_ABS, _) => None,
        (EV_KEY, BTN_TOUCH) => Some(Event::new(EV_KEY, BTN_LEFT, ev.value)),
        (EV_KEY, k) if k >= BTN_TOOLS => None,
        _ => Some(ev),
    }
}

/// One direction of an absolute device: its smallest and largest value,
/// and how many there are in a millimetre.
#[derive(Clone, Copy)]
pub struct Axis {
    min: i32,
    max: i32,
    pub per_mm: f64,
}

impl Axis {
    fn of(f: &File, code: u16) -> Option<Axis> {
        // EVIOCGABS: value, minimum, maximum, fuzz, flat, resolution.
        let mut b = [0u8; 24];
        let ask = sys::ior(b'E', 0x40 + code as u8, b.len());
        sys::ioctl_bytes(f.as_raw_fd(), ask, &mut b).ok()?;
        let n = |i: usize| i32::from_ne_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
        Some(Axis::new(n(1), n(2), n(5)))
    }

    pub fn new(min: i32, max: i32, per_mm: i32) -> Axis {
        let max = max.max(min.saturating_add(1));
        // One that does not say is as large as most.
        const USUAL_MM: f64 = 90.0;
        let per_mm = match per_mm {
            n if n > 0 => n as f64,
            _ => (max as f64 - min as f64) / USUAL_MM,
        };
        Axis { min, max, per_mm }
    }

    /// How far along `v` is, from 0 to 1.
    fn part(&self, v: i32) -> f64 {
        let (v, min, max) = (v as f64, self.min as f64, self.max as f64);
        ((v - min) / (max - min)).clamp(0.0, 1.0)
    }
}

/// Linux key codes the shell itself uses.
pub mod key {
    pub const ESC: u16 = 1;
    pub const TAB: u16 = 15;
    pub const ENTER: u16 = 28;
    pub const LEFTCTRL: u16 = 29;
    pub const L: u16 = 38;
    pub const D: u16 = 32;
    pub const M: u16 = 50;
    pub const E: u16 = 18;
    pub const T: u16 = 20;
    pub const S: u16 = 31;
    pub const V: u16 = 47;
    pub const SPACE: u16 = 57;
    pub const PRINT: u16 = 99;
    pub const MUTE: u16 = 113;
    pub const MIC_MUTE: u16 = 248;
    pub const QUIETER: u16 = 114;
    pub const LOUDER: u16 = 115;
    pub const DARKER: u16 = 224;
    pub const BRIGHTER: u16 = 225;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const LEFTSHIFT: u16 = 42;
    pub const RIGHTSHIFT: u16 = 54;
    pub const LEFTALT: u16 = 56;
    pub const CAPSLOCK: u16 = 58;
    pub const NUMLOCK: u16 = 69;
    pub const F4: u16 = 62;
    pub const RIGHTCTRL: u16 = 97;
    pub const RIGHTALT: u16 = 100;
    pub const UP: u16 = 103;
    pub const DOWN: u16 = 108;
    pub const BACKSPACE: u16 = 14;
    pub const POWER: u16 = 116;
    pub const LEFTMETA: u16 = 125;
    pub const RIGHTMETA: u16 = 126;
}

/// Modifier state, as Wayland's wl_keyboard.modifiers reports it (the
/// usual xkb masks: Shift 1, Lock 2, Control 4, Mod1 8, Mod2 (Num Lock) 16,
/// Mod4 64, Mod5 (AltGr) 128).
#[derive(Clone, Copy, PartialEq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps: bool,
    pub num: bool,
    /// The right Alt key, where a layout has signs on it.
    pub alt_gr: bool,
}

impl Default for Mods {
    /// Num Lock is on: the keypad types digits until somebody turns it off.
    fn default() -> Mods {
        Mods {
            shift: false,
            ctrl: false,
            alt: false,
            logo: false,
            caps: false,
            num: true,
            alt_gr: false,
        }
    }
}

impl Mods {
    /// Updates for key `code` going down (`down`); true if it changed.
    pub fn update(&mut self, code: u16, down: bool) -> bool {
        let before = *self;
        match code {
            key::LEFTSHIFT | key::RIGHTSHIFT => self.shift = down,
            key::LEFTCTRL | key::RIGHTCTRL => self.ctrl = down,
            key::RIGHTALT if self.alt_gr || down && crate::layout::now().alt_gr() => {
                self.alt_gr = down;
            }
            key::LEFTALT | key::RIGHTALT => self.alt = down,
            key::LEFTMETA | key::RIGHTMETA => self.logo = down,
            key::CAPSLOCK if down => self.caps = !self.caps,
            key::NUMLOCK if down => self.num = !self.num,
            _ => {}
        }
        *self != before
    }
    pub fn depressed(&self) -> u32 {
        (self.shift as u32)
            | (self.ctrl as u32) << 2
            | (self.alt as u32) << 3
            | (self.logo as u32) << 6
            | (self.alt_gr as u32) << 7
    }
    pub fn locked(&self) -> u32 {
        (self.caps as u32) << 1 | (self.num as u32) << 4
    }
}
