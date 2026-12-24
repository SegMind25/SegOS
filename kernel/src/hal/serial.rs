//! 16550 UART on COM1: the first output that works and the last that fails.
//!
//! Most PCs have none any more. Its registers then read as anything, "not
//! ready" for ever or "a byte is here" for ever: [`init`] looks whether it
//! is there, and nothing here waits without an end.

use super::x86;
use crate::sync::SpinLock;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

const COM1: u16 = 0x3f8;
/// Whether there is one.
static PRESENT: AtomicBool = AtomicBool::new(false);
/// Whether it did not take the last byte (nobody reads at the other end):
/// what is written then gets lost until it takes one again.
static STUCK: AtomicBool = AtomicBool::new(false);
/// How often to look whether it takes the next byte: longer than a byte
/// takes at the slowest speed.
const PATIENCE: u32 = 1_000_000;

pub struct Serial {
    base: u16,
}

impl Serial {
    const fn new(base: u16) -> Self {
        Self { base }
    }

    fn out(&self, offset: u16, value: u8) {
        unsafe { x86::outb(self.base + offset, value) }
    }

    fn input(&self, offset: u16) -> u8 {
        unsafe { x86::inb(self.base + offset) }
    }

    /// The register that is only memory keeps what is put there.
    fn is_there(&self) -> bool {
        [0x5a, 0xa5].iter().all(|&v| {
            self.out(7, v);
            self.input(7) == v
        })
    }

    fn init(&mut self) {
        if !self.is_there() {
            return;
        }
        PRESENT.store(true, Relaxed);
        self.out(1, 0x00); // no interrupts
        self.out(3, 0x80); // DLAB on
        self.out(0, 0x01); // divisor 1: 115200 baud
        self.out(1, 0x00);
        self.out(3, 0x03); // 8N1, DLAB off
        self.out(2, 0xc7); // FIFO on, cleared, 14-byte threshold
        self.out(4, 0x0b); // DTR, RTS, OUT2
    }

    pub fn write_byte(&mut self, byte: u8) {
        if !PRESENT.load(Relaxed) {
            return;
        }
        let stuck = STUCK.load(Relaxed);
        for _ in 0..if stuck { 1 } else { PATIENCE } {
            if self.input(5) & 0x20 != 0 {
                self.out(0, byte);
                if stuck {
                    STUCK.store(false, Relaxed);
                }
                return;
            }
            core::hint::spin_loop();
        }
        STUCK.store(true, Relaxed);
    }
}

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
        Ok(())
    }
}

pub static SERIAL: SpinLock<Serial> = SpinLock::new(Serial::new(COM1));

pub fn init() {
    SERIAL.lock().init();
}

/// Writes without waiting for the lock: used by the panic handler, where the
/// lock may be held by the code that panicked.
pub fn write_unlocked(args: fmt::Arguments) {
    let mut serial = Serial::new(COM1);
    let _ = fmt::Write::write_fmt(&mut serial, args);
}

/// Interrupts when bytes arrive (they go to the console terminal).
pub fn enable_rx_interrupt() {
    if !PRESENT.load(Relaxed) {
        return;
    }
    let s = SERIAL.lock();
    // Drain anything that arrived before.
    for _ in 0..PATIENCE {
        if s.input(5) & 1 == 0 {
            break;
        }
        s.input(0);
    }
    s.out(1, 0x01);
}

/// Serial interrupt: hands received bytes to the console terminal.
pub fn irq() {
    if !PRESENT.load(Relaxed) {
        return;
    }
    let mut buf = [0u8; 64];
    let mut n = 0;
    {
        let s = SERIAL.lock();
        while n < buf.len() && s.input(5) & 1 != 0 {
            buf[n] = s.input(0);
            n += 1;
        }
    }
    if n > 0 {
        crate::tty::console().input_bytes(&buf[..n]);
    }
}
