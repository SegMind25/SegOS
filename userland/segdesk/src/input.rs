//! Keyboard, mouse and tablet, from evdev (`/dev/input/event*`). The devices are
//! grabbed, so key presses do not also reach the text console.

use crate::sys::{self, iow};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};

pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
/// A tablet's largest coordinate.
pub const ABS_MAX: i32 = 32767;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_WHEEL: u16 = 8;
pub const BTN_LEFT: u16 = 0x110;

/// The environment variable with a session's input devices: their file
/// descriptors, separated by commas.
pub const SESSION_FDS: &str = "SEGDESK_INPUT_FDS";

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub ty: u16,
    pub code: u16,
    pub value: i32,
}

pub struct Devices {
    files: Vec<File>,
}

impl Devices {
    pub fn open() -> Devices {
        let mut files = Vec::new();
        for i in 0..32 {
            let Ok(f) = File::open(format!("/dev/input/event{i}")) else {
                continue;
            };
            // EVIOCGRAB
            let _ = sys::ioctl_int(f.as_raw_fd(), iow(b'E', 0x90, 4), 1);
            files.push(f);
        }
        Devices { files }
    }

    /// The devices a login manager opened for this session, from the
    /// environment it gave: a user may not open them, and it takes them
    /// back when the session ends. Programs started later get none.
    pub fn from_session() -> Option<Devices> {
        let list = std::env::var(SESSION_FDS).ok()?;
        let files: Vec<File> = list
            .split(',')
            .filter_map(|n| n.parse::<RawFd>().ok())
            .filter(|&fd| fd > 2 && sys::set_cloexec(fd, true).is_ok())
            .map(|fd| unsafe { File::from_raw_fd(fd) })
            .collect();
        // Nothing else runs yet that could read the environment.
        unsafe { std::env::remove_var(SESSION_FDS) };
        (!files.is_empty()).then_some(Devices { files })
    }

    /// Takes the devices back from whoever still has them open.
    pub fn revoke(self) {
        for f in &self.files {
            // EVIOCREVOKE
            let _ = sys::ioctl_int(f.as_raw_fd(), iow(b'E', 0x91, 4), 0);
        }
    }

    pub fn fds(&self) -> Vec<RawFd> {
        self.files.iter().map(|f| f.as_raw_fd()).collect()
    }

    /// The events waiting on device `fd`.
    pub fn read(&mut self, fd: RawFd) -> io::Result<Vec<Event>> {
        let Some(f) = self.files.iter_mut().find(|f| f.as_raw_fd() == fd) else {
            return Ok(Vec::new());
        };
        let mut buf = [0u8; 24 * 64];
        let n = f.read(&mut buf)?;
        Ok(buf[..n - n % 24]
            .chunks_exact(24)
            .map(|e| Event {
                ty: u16::from_ne_bytes([e[16], e[17]]),
                code: u16::from_ne_bytes([e[18], e[19]]),
                value: i32::from_ne_bytes([e[20], e[21], e[22], e[23]]),
            })
            .collect())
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
    pub const E: u16 = 18;
    pub const T: u16 = 20;
    pub const PRINT: u16 = 99;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const LEFTSHIFT: u16 = 42;
    pub const RIGHTSHIFT: u16 = 54;
    pub const LEFTALT: u16 = 56;
    pub const CAPSLOCK: u16 = 58;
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
/// usual xkb masks: Shift 1, Lock 2, Control 4, Mod1 8, Mod4 64).
#[derive(Default, Clone, Copy, PartialEq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps: bool,
}

impl Mods {
    /// Updates for key `code` going down (`down`); true if it changed.
    pub fn update(&mut self, code: u16, down: bool) -> bool {
        let before = *self;
        match code {
            key::LEFTSHIFT | key::RIGHTSHIFT => self.shift = down,
            key::LEFTCTRL | key::RIGHTCTRL => self.ctrl = down,
            key::LEFTALT | key::RIGHTALT => self.alt = down,
            key::LEFTMETA | key::RIGHTMETA => self.logo = down,
            key::CAPSLOCK if down => self.caps = !self.caps,
            _ => {}
        }
        *self != before
    }
    pub fn depressed(&self) -> u32 {
        (self.shift as u32)
            | (self.ctrl as u32) << 2
            | (self.alt as u32) << 3
            | (self.logo as u32) << 6
    }
    pub fn locked(&self) -> u32 {
        (self.caps as u32) << 1
    }
}
