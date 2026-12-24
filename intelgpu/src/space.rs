//! A program's address space on the graphics processor: page tables of four
//! levels, as the CPU's are, and 48 bits of addresses. What is not mapped
//! reads as zeroes and swallows writes: the processor reads ahead, and a
//! missing page would stop it for good.

use crate::{Error, Host, PAGE, Page};
use alloc::sync::Arc;
use alloc::vec::Vec;

pub const SPACE_BITS: u32 = 48;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
/// Cached (entry 4 of [`crate::regs::PAT`]); a table's entry has no such
/// bit, and entry 0 is cached as well.
const CACHED: u64 = 1 << 7;
const ADDRESS: u64 = (1 << SPACE_BITS) - PAGE;
/// Tables on the way to a page, below the first.
const LEVELS: usize = 4;

/// What stands for all that is not mapped: an empty page, a table of it, a
/// table of that, and so on.
pub(crate) struct Nothing<H: Host> {
    pages: Vec<Page<H>>,
}

impl<H: Host> Nothing<H> {
    pub fn new(host: &'static H) -> Result<Self, Error> {
        let pages = Page::many(host, LEVELS)?;
        let nothing = Nothing { pages };
        for level in 1..LEVELS {
            fill(host, nothing.pages[level].phys, nothing.entry(level));
        }
        Ok(nothing)
    }

    /// The entry of a table of `level` (1: its entries are pages) that
    /// leads here.
    fn entry(&self, level: usize) -> u64 {
        let phys = self.pages[level - 1].phys;
        match level {
            1 => phys | PRESENT | CACHED,
            _ => phys | PRESENT | WRITABLE,
        }
    }

    pub fn page(&self) -> u64 {
        self.pages[0].phys
    }
}

fn fill<H: Host>(host: &H, table: u64, entry: u64) {
    for i in 0..512 {
        unsafe { host.at(table).cast::<u64>().add(i).write_volatile(entry) };
    }
}

pub struct Space<H: Host> {
    host: &'static H,
    nothing: Arc<Nothing<H>>,
    root: u64,
}

impl<H: Host> Space<H> {
    pub(crate) fn new(host: &'static H, nothing: Arc<Nothing<H>>) -> Result<Self, Error> {
        let root = host.alloc().ok_or(Error::OutOfMemory)?;
        fill(host, root, nothing.entry(LEVELS));
        Ok(Space {
            host,
            nothing,
            root,
        })
    }

    pub fn root(&self) -> u64 {
        self.root
    }

    fn slot(&self, table: u64, level: usize, va: u64) -> *mut u64 {
        let index = va >> (12 + 9 * (level - 1)) & 511;
        unsafe { self.host.at(table).cast::<u64>().add(index as usize) }
    }

    /// The entry for `va`, with the tables before it if `make`; None if
    /// they are not there.
    fn leaf(&self, va: u64, make: bool) -> Result<Option<*mut u64>, Error> {
        let mut table = self.root;
        for level in (2..=LEVELS).rev() {
            let slot = self.slot(table, level, va);
            let entry = unsafe { slot.read_volatile() };
            table = if entry != self.nothing.entry(level) {
                entry & ADDRESS
            } else if make {
                let new = self.host.alloc().ok_or(Error::OutOfMemory)?;
                fill(self.host, new, self.nothing.entry(level - 1));
                unsafe { slot.write_volatile(new | PRESENT | WRITABLE) };
                new
            } else {
                return Ok(None);
            };
        }
        Ok(Some(self.slot(table, 1, va)))
    }

    fn check(va: u64, pages: u64) -> Result<(), Error> {
        let end = pages
            .checked_mul(PAGE)
            .and_then(|len| va.checked_add(len))
            .ok_or(Error::BadAddress)?;
        if !va.is_multiple_of(PAGE) || end > 1 << SPACE_BITS {
            return Err(Error::BadAddress);
        }
        Ok(())
    }

    /// Puts pages at `va`.
    pub fn map(&self, va: u64, pages: &[u64]) -> Result<(), Error> {
        Self::check(va, pages.len() as u64)?;
        let mut leaf: Option<*mut u64> = None;
        for (i, page) in pages.iter().enumerate() {
            let at = va + i as u64 * PAGE;
            // A table's entries lie side by side.
            let slot = match leaf {
                Some(slot) if at >> 12 & 511 != 0 => unsafe { slot.add(1) },
                _ => self.leaf(at, true)?.ok_or(Error::OutOfMemory)?,
            };
            unsafe { slot.write_volatile(page | PRESENT | WRITABLE | CACHED) };
            leaf = Some(slot);
        }
        Ok(())
    }

    /// Takes them away. No batch that uses them may be running.
    pub fn unmap(&self, va: u64, pages: u64) {
        if Self::check(va, pages).is_err() {
            return;
        }
        for i in 0..pages {
            if let Ok(Some(slot)) = self.leaf(va + i * PAGE, false) {
                unsafe { slot.write_volatile(self.nothing.entry(1)) };
            }
        }
    }

    /// Where `va` leads, if something is mapped there.
    pub fn translate(&self, va: u64) -> Option<u64> {
        let slot = self.leaf(va & !(PAGE - 1), false).ok()??;
        let entry = unsafe { slot.read_volatile() };
        (entry != self.nothing.entry(1)).then_some(entry & ADDRESS | va & (PAGE - 1))
    }

    fn free(&self, table: u64, level: usize) {
        for i in (0..512).filter(|_| level > 1) {
            let entry = unsafe { self.host.at(table).cast::<u64>().add(i).read_volatile() };
            if entry != self.nothing.entry(level) {
                self.free(entry & ADDRESS, level - 1);
            }
        }
        self.host.free(table);
    }
}

impl<H: Host> Drop for Space<H> {
    fn drop(&mut self) {
        self.free(self.root, LEVELS);
    }
}
