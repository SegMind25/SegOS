//! Kernel log: `error!`, `warn!`, `info!`, `debug!` print to the serial
//! port and the screen console with a level prefix, and are kept for
//! `dmesg` (syslog(2)).

use crate::sync::SpinLock;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

static MAX_LEVEL: AtomicU8 = AtomicU8::new(if cfg!(debug_assertions) {
    Level::Debug
} else {
    Level::Info
} as u8);

pub fn set_max_level(level: Level) {
    MAX_LEVEL.store(level as u8, Ordering::Relaxed);
}

/// Bytes of the log kept: the newest.
pub const KEPT: usize = 128 << 10;

/// The log as syslog(2) gives it: a line per message, `<6>[    1.234567] `
/// before its text.
struct Kept {
    text: [u8; KEPT],
    /// Bytes ever written, and of them those that were cleared.
    end: usize,
    cleared: usize,
}

static LOG: SpinLock<Kept> = SpinLock::new(Kept {
    text: [0; KEPT],
    end: 0,
    cleared: 0,
});

impl Write for Kept {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            self.text[self.end % KEPT] = b;
            self.end += 1;
        }
        Ok(())
    }
}

/// The newest whole lines of the log, `most` bytes at most.
pub fn kept(most: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(most.min(KEPT));
    let log = LOG.lock();
    let start = log.cleared.max(log.end - log.end.min(most).min(KEPT));
    let mut whole = start == log.cleared;
    for i in start..log.end {
        let b = log.text[i % KEPT];
        if whole {
            out.push(b);
        }
        whole |= b == b'\n';
    }
    out
}

/// Forgets the log so far, for `kept`.
pub fn clear() {
    let mut log = LOG.lock();
    log.cleared = log.end;
}

pub fn log(level: Level, args: core::fmt::Arguments) {
    if level as u8 > MAX_LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let tag = match level {
        Level::Error => "error",
        Level::Warn => "warn ",
        Level::Info => "info ",
        Level::Debug => "debug",
    };
    // Linux's levels: 3 is an error, 4 a warning, 6 information, 7 debug.
    let linux = match level {
        Level::Error => 3,
        Level::Warn => 4,
        Level::Info => 6,
        Level::Debug => 7,
    };
    let us = crate::time::monotonic_ns() / 1000;
    let (s, us) = (us / 1_000_000, us % 1_000_000);
    let _ = writeln!(LOG.lock(), "<{linux}>[{s:>5}.{us:06}] {args}");
    crate::console::print(format_args!("[{tag}] {args}\n"));
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::klog::log($crate::klog::Level::Error, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::klog::log($crate::klog::Level::Warn, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::klog::log($crate::klog::Level::Info, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { $crate::klog::log($crate::klog::Level::Debug, format_args!($($arg)*)) };
}
