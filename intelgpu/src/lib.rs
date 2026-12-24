//! Intel's graphics processors: what a driver has to say to them so that
//! they run the batches of commands Mesa makes. It covers a processor's
//! start and reset, the page tables of its programs, the contexts that hold
//! their state, and the ring buffers their batches are started from.
//!
//! The facts are from Intel's open source PRMs (Volume 2: registers and
//! commands, 5: memory views, 7: 3D pipeline) and Linux's i915.
//!
//! Nothing here knows of a kernel: a [`Host`] reaches the registers and
//! memory. The tests give it a processor in software (`model`).
#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod chip;
mod context;
mod engine;
#[cfg(any(test, feature = "model"))]
pub mod model;
mod null_state;
pub mod regs;
mod ring;
mod space;
#[cfg(test)]
mod tests;

pub use chip::{Chip, Topology, find};
pub use context::Context;
pub use engine::Engine;
pub use space::{SPACE_BITS, Space};

pub const PAGE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The processor does not answer.
    NoAnswer(&'static str),
    OutOfMemory,
    /// No place left in the processor's own address space.
    NoSpace,
    /// The processor has not finished its last batch.
    Busy,
    /// An address outside the space, or not of a page.
    BadAddress,
}

/// The way to the hardware and to memory.
pub trait Host: Sync + 'static {
    fn read(&self, reg: u32) -> u32;
    fn write(&self, reg: u32, value: u32);
    /// Writes an entry of the global translation table (GGTT).
    fn set_ggtt(&self, page: u32, entry: u64);
    /// A page of zeroed memory: its physical address.
    fn alloc(&self) -> Option<u64>;
    fn free(&self, page: u64);
    /// Where the page can be written.
    fn at(&self, page: u64) -> *mut u32;
    fn now_us(&self) -> u64;
}

/// Waits until the bits `mask` of `reg` are `value`.
fn wait_for<H: Host>(host: &H, reg: u32, mask: u32, value: u32, us: u64) -> bool {
    let end = host.now_us() + us;
    loop {
        if host.read(reg) & mask == value {
            return true;
        }
        if host.now_us() > end {
            return host.read(reg) & mask == value;
        }
        core::hint::spin_loop();
    }
}

/// A page of memory that the processor uses as well. Both see each other's
/// writes: they share the last cache.
struct Page<H: Host> {
    host: &'static H,
    phys: u64,
}

impl<H: Host> Page<H> {
    fn new(host: &'static H) -> Result<Self, Error> {
        let phys = host.alloc().ok_or(Error::OutOfMemory)?;
        Ok(Page { host, phys })
    }

    fn many(host: &'static H, n: usize) -> Result<alloc::vec::Vec<Self>, Error> {
        (0..n).map(|_| Page::new(host)).collect()
    }

    fn get(&self, word: usize) -> u32 {
        assert!(word < PAGE as usize / 4);
        unsafe { self.host.at(self.phys).add(word).read_volatile() }
    }

    fn set(&self, word: usize, value: u32) {
        assert!(word < PAGE as usize / 4);
        unsafe { self.host.at(self.phys).add(word).write_volatile(value) }
    }
}

impl<H: Host> Drop for Page<H> {
    fn drop(&mut self) {
        self.host.free(self.phys);
    }
}
