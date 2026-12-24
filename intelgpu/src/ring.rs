//! Commands, as the processor reads them, and the ring buffer it reads
//! them from.

use crate::{Error, Host, PAGE, Page};
use alloc::vec::Vec;

const fn mi(op: u32, flags: u32) -> u32 {
    op << 23 | flags
}

pub const NOOP: u32 = 0;
pub const USER_INTERRUPT: u32 = mi(0x02, 0);
pub const ARBITRATE: u32 = mi(0x08, 0);
pub const BATCH_END: u32 = mi(0x0a, 0);
pub const LOAD_IMM: u32 = mi(0x22, 0);
pub const LOAD_POSTED: u32 = 1 << 12;
pub const STORE_REG: u32 = mi(0x24, 2);
pub const LOAD_MEM: u32 = mi(0x29, 2);
/// (Of the last two: the address is of the GGTT.)
pub const GLOBAL: u32 = 1 << 22;
pub const BATCH_START: u32 = mi(0x31, 1);
/// The batch is in the program's space, and may not do everything.
pub const BATCH_USER: u32 = 1 << 8;
pub const PIPE_CONTROL: u32 = 3 << 29 | 3 << 27 | 2 << 24 | 4;

/// [`LOAD_IMM`] of `n` registers.
pub const fn load_imm(n: usize) -> u32 {
    LOAD_IMM | (2 * n as u32 - 1)
}

/// What a PIPE_CONTROL does.
pub mod pipe {
    pub const DEPTH_FLUSH: u32 = 1 << 0;
    pub const STATE_INVALIDATE: u32 = 1 << 2;
    pub const CONSTANT_INVALIDATE: u32 = 1 << 3;
    pub const VERTEX_INVALIDATE: u32 = 1 << 4;
    pub const DATA_FLUSH: u32 = 1 << 5;
    pub const FLUSH: u32 = 1 << 7;
    pub const TEXTURE_INVALIDATE: u32 = 1 << 10;
    pub const CODE_INVALIDATE: u32 = 1 << 11;
    pub const TARGET_FLUSH: u32 = 1 << 12;
    pub const WRITE: u32 = 1 << 14;
    pub const TLB_INVALIDATE: u32 = 1 << 18;
    pub const STALL: u32 = 1 << 20;
    /// The address is an offset in the context's first page.
    pub const IN_STATUS: u32 = 1 << 21;
    pub const GLOBAL: u32 = 1 << 24;
    pub const FLUSH_L3: u32 = 1 << 27;

    /// What the caches hold is no longer true.
    pub const INVALIDATE: u32 = STALL
        | TLB_INVALIDATE
        | CODE_INVALIDATE
        | TEXTURE_INVALIDATE
        | VERTEX_INVALIDATE
        | CONSTANT_INVALIDATE
        | STATE_INVALIDATE
        | WRITE
        | IN_STATUS;
    /// What was drawn goes to memory.
    pub const FINISH: u32 = STALL | TLB_INVALIDATE | TARGET_FLUSH | DEPTH_FLUSH | DATA_FLUSH;
}

pub fn pipe_control(flags: u32, address: u32, value: u32) -> [u32; 6] {
    [PIPE_CONTROL, flags, address, 0, value, 0]
}

/// The ring of a context. It is empty whenever something is written: the
/// engine runs one batch at a time.
pub(crate) struct Ring<H: Host> {
    pub pages: Vec<Page<H>>,
    /// Where the next command goes, in bytes.
    pub tail: u32,
}

impl<H: Host> Ring<H> {
    const PAGES: usize = 4;
    pub const BYTES: u32 = Self::PAGES as u32 * PAGE as u32;

    pub fn new(host: &'static H) -> Result<Self, Error> {
        Ok(Ring {
            pages: Page::many(host, Self::PAGES)?,
            tail: 0,
        })
    }

    fn put(&mut self, word: u32) {
        let at = self.tail as usize / 4;
        self.pages[at / 1024].set(at % 1024, word);
        self.tail = (self.tail + 4) % Self::BYTES;
    }

    /// Writes commands that do not go over the ring's end; an even number,
    /// as the tail must be of 8 bytes.
    pub fn write(&mut self, commands: &[u32]) {
        let bytes = commands.len().next_multiple_of(2) as u32 * 4;
        assert!(bytes < Self::BYTES);
        if self.tail + bytes > Self::BYTES {
            while self.tail != 0 {
                self.put(NOOP);
            }
        }
        for &c in commands {
            self.put(c);
        }
        if commands.len() % 2 == 1 {
            self.put(NOOP);
        }
    }
}
