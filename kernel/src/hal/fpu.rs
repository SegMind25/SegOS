//! The registers for numbers with a point and for vectors: x87, SSE, AVX
//! and what came after. The kernel uses none of them itself, so a program's
//! stay in the processor until another one runs.
//!
//! Which there are, and how much memory they take, the processor says
//! (CPUID leaf 13). One without `xsave` has x87 and SSE.

use super::x86;
use crate::abi::KResult;
use crate::mm::vm::AddressSpace;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// What `fxsave` writes: x87 and SSE.
pub const LEGACY: usize = 512;
/// Behind it, with `xsave`: which parts there are, and 56 bytes of 0.
const HEADER: usize = 64;
const MXCSR: usize = 24;
/// Bytes of the first part that the processor leaves to the system: Linux
/// says there what a signal frame has.
const SOFTWARE: usize = 464;
const MAGIC1: u32 = 0x4650_5853;
const MAGIC2: u32 = 0x4650_5845;

mod part {
    pub const X87: u64 = 1 << 0;
    pub const SSE: u64 = 1 << 1;
    pub const AVX: u64 = 1 << 2;
    /// Mask registers, the upper halves of the first 16, the next 16.
    pub const AVX512: u64 = 0b111 << 5;
}

/// The parts programs may use (XCR0); 0 without `xsave`.
static PARTS: AtomicU64 = AtomicU64::new(0);
/// The bytes they take.
static SIZE: AtomicUsize = AtomicUsize::new(LEGACY);
static MXCSR_MASK: AtomicU32 = AtomicU32::new(0xffbf);

/// Makes all that this processor has (and the kernel knows) usable.
pub fn init_this_cpu() {
    unsafe {
        let cr0 = x86::read_cr0();
        x86::write_cr0((cr0 | x86::cr0::MP) & !(x86::cr0::EM | x86::cr0::TS));
        asm!("fninit", options(nomem, nostack));
    }
    let most = x86::cpuid(0, 0).0;
    if most < 13 || x86::cpuid(1, 0).2 & (1 << 26) == 0 {
        return;
    }
    let (lo, _, _, hi) = x86::cpuid(13, 0);
    let parts = usable((hi as u64) << 32 | lo as u64);
    unsafe {
        x86::write_cr4(x86::read_cr4() | x86::cr4::OSXSAVE);
        asm!("xsetbv", in("ecx") 0, in("eax") parts as u32, in("edx") (parts >> 32) as u32,
             options(nomem, nostack, preserves_flags));
    }
    // The size is of what is on now.
    SIZE.store(x86::cpuid(13, 0).1 as usize, Relaxed);
    PARTS.store(parts, Relaxed);
}

/// Of the parts a processor has, those to turn on: AVX-512 is three that
/// need each other and AVX.
fn usable(has: u64) -> u64 {
    let mut on = part::X87 | part::SSE;
    if has & part::AVX != 0 {
        on |= part::AVX;
        if has & part::AVX512 == part::AVX512 {
            on |= part::AVX512;
        }
    }
    on
}

/// Once, when there is a heap.
pub fn init() {
    let mut s = State::initial();
    s.save();
    match s.u32_at(28) {
        0 => {}
        mask => MXCSR_MASK.store(mask, Relaxed),
    }
    let has = |p| {
        if parts() & p != 0 {
            "on"
        } else {
            "not available"
        }
    };
    crate::info!(
        "cpu: AVX {}, AVX-512 {}, {} bytes for each thread",
        has(part::AVX),
        has(part::AVX512),
        size()
    );
}

pub fn parts() -> u64 {
    PARTS.load(Relaxed)
}

pub fn size() -> usize {
    SIZE.load(Relaxed)
}

/// The most that a signal frame takes for them.
pub fn frame_size() -> usize {
    size() + 4
}

/// `xsave` wants its memory at a multiple of 64.
#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Block([u8; 64]);

/// A thread's registers, in memory.
#[derive(Clone)]
pub struct State(Vec<Block>);

impl State {
    /// What Linux gives a new program: the x87 control word 0x37f, MXCSR
    /// 0x1f80, everything else 0.
    pub fn initial() -> State {
        let mut s = State(vec![Block([0; 64]); size().div_ceil(64)]);
        s.bytes_mut()[..2].copy_from_slice(&0x37fu16.to_le_bytes());
        s.put_u32(MXCSR, 0x1f80);
        s
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: blocks are bytes, one after another.
        unsafe { core::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.0.len() * 64) }
    }

    /// All of it; the first [`LEGACY`] bytes are x87 and SSE.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: as above.
        let all =
            unsafe { core::slice::from_raw_parts(self.0.as_ptr().cast::<u8>(), self.0.len() * 64) };
        &all[..size()]
    }

    fn u32_at(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.bytes()[at..at + 4].try_into().unwrap())
    }

    fn put_u32(&mut self, at: usize, v: u32) {
        self.bytes_mut()[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// The processor's registers into `self`.
    pub fn save(&mut self) {
        let p = self.0.as_mut_ptr();
        // SAFETY: `size` bytes, aligned; the header was 0 or `xsave`'s.
        unsafe {
            if parts() != 0 {
                asm!("xsave64 [{}]", in(reg) p, in("eax") !0, in("edx") !0,
                     options(nostack, preserves_flags));
            } else {
                asm!("fxsave64 [{}]", in(reg) p, options(nostack, preserves_flags));
            }
        }
    }

    /// `self` into the processor's registers.
    pub fn load(&self) {
        let p = self.0.as_ptr();
        // SAFETY: as above, and `accept` let nothing in that the processor
        // refuses.
        unsafe {
            if parts() != 0 {
                asm!("xrstor64 [{}]", in(reg) p, in("eax") !0, in("edx") !0,
                     options(nostack, preserves_flags, readonly));
            } else {
                asm!("fxrstor64 [{}]", in(reg) p, options(nostack, preserves_flags, readonly));
            }
        }
    }

    /// Takes `new`, which a program may have made: x87 and SSE alone (the
    /// rest as in a new program), or everything. The processor would refuse
    /// what is not there or reserved, with a fault in the kernel.
    pub fn accept(&mut self, new: &[u8]) {
        let whole = parts() != 0 && new.len() >= size();
        let n = if whole { size() } else { LEGACY };
        let all = self.bytes_mut();
        all.fill(0);
        all[..n].copy_from_slice(&new[..n]);
        let mxcsr = self.u32_at(MXCSR) & MXCSR_MASK.load(Relaxed);
        self.put_u32(MXCSR, mxcsr);
        if parts() != 0 {
            let header = &mut self.bytes_mut()[LEGACY..LEGACY + HEADER];
            let has = if whole {
                u64::from_le_bytes(header[..8].try_into().unwrap()) & parts()
            } else {
                part::X87 | part::SSE
            };
            header.fill(0);
            header[..8].copy_from_slice(&has.to_le_bytes());
        }
    }

    /// All of it with other x87 and SSE registers.
    pub fn with_legacy(&self, new: &[u8]) -> Vec<u8> {
        let mut b = self.bytes().to_vec();
        b[..LEGACY].copy_from_slice(&new[..LEGACY]);
        if parts() != 0 {
            b[LEGACY] |= (part::X87 | part::SSE) as u8;
        }
        b
    }

    /// As a debugger gets it (`NT_X86_XSTATE`): with what is on.
    pub fn for_debugger(&self) -> Vec<u8> {
        let mut b = self.bytes().to_vec();
        b[SOFTWARE..SOFTWARE + 8].copy_from_slice(&parts().to_le_bytes());
        b
    }

    /// As a signal frame has it: Linux's marks tell that there is more than
    /// x87 and SSE. `before` bytes of the frame's FPU state are in front.
    pub fn for_signal(&self, before: usize) -> Vec<u8> {
        let mut b = self.bytes().to_vec();
        if parts() != 0 {
            let all = (before + size() + 4) as u32;
            let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
            put(SOFTWARE, &MAGIC1.to_le_bytes());
            put(SOFTWARE + 4, &all.to_le_bytes());
            put(SOFTWARE + 8, &parts().to_le_bytes());
            put(SOFTWARE + 16, &(size() as u32).to_le_bytes());
            b.extend_from_slice(&MAGIC2.to_le_bytes());
        }
        b
    }

    /// From a signal frame that a handler returns to, which may have
    /// changed it: without the marks, x87 and SSE.
    pub fn from_signal(mm: &AddressSpace, at: u64) -> KResult<State> {
        let mut b = vec![0u8; LEGACY];
        mm.copy_from(at, &mut b)?;
        let word = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let whole = parts() != 0
            && word(SOFTWARE) == MAGIC1
            && word(SOFTWARE + 16) as usize == size()
            && mm.read::<u32>(at + size() as u64).ok() == Some(MAGIC2);
        if whole {
            b.resize(size(), 0);
            mm.copy_from(at, &mut b)?;
        }
        let mut s = State::initial();
        s.accept(&b);
        Ok(s)
    }
}

#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;

    pub fn parts_that_need_each_other() {
        assert_eq!(usable(0b11), 0b11);
        assert_eq!(usable(0b111), 0b111);
        // MPX, protection keys and AMX stay off.
        assert_eq!(usable(0x602ff), 0xe7);
        assert_eq!(usable(0b0110_0111), 0b111);
        assert_eq!(usable(0b1110_0011), 0b11);
    }

    /// What a program makes up does not reach the processor.
    pub fn made_up_state() {
        let mut s = State::initial();
        s.accept(&vec![0xff; size()]);
        assert_eq!(s.u32_at(MXCSR) & !MXCSR_MASK.load(Relaxed), 0);
        if parts() != 0 {
            assert_eq!(s.u32_at(LEGACY) as u64, parts());
            assert!(
                s.bytes()[LEGACY + 8..LEGACY + HEADER]
                    .iter()
                    .all(|&b| b == 0)
            );
        }
        let old = {
            let mut s = State::initial();
            s.save();
            s
        };
        s.load();
        old.load();
    }
}
