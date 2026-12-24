//! Gives each processor its maker's update (see the `microcode` crate),
//! from the file segboot found for it. First thing on each: an update can
//! change what CPUID says.

use super::x86;
use bootinfo::BootInfo;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use microcode::{Cpu, Maker, Update};

/// Intel's: the socket's number in bits 50 to 52.
const PLATFORM_ID: u32 = 0x17;
/// Both makers': the revision of what runs.
const REVISION: u32 = 0x8b;
const LOAD_INTEL: u32 = 0x79;
const LOAD_AMD: u32 = 0xc001_0020;
/// Updates start at such an address.
const ALIGN: usize = 16;
/// More than any update has.
const ROOM: usize = 1 << 20;

/// The update, aligned. Every processor of a PC takes the same.
#[repr(C, align(4096))]
struct Copy([u8; ROOM]);
static mut COPY: Copy = Copy([0; ROOM]);
static LENGTH: AtomicU32 = AtomicU32::new(0);
/// What the first one said before and after, for the log.
static BEFORE: AtomicU32 = AtomicU32::new(0);
static OFFERED: AtomicU32 = AtomicU32::new(0);

/// Whether this is a virtual machine: its processor is its host's to
/// update, and not every hypervisor knows the registers for it.
fn virtual_machine() -> bool {
    x86::cpuid(1, 0).2 & (1 << 31) != 0
}

/// The revision this processor runs; 0 if it cannot be known.
pub fn revision() -> u32 {
    let Some(cpu) = Cpu::this().filter(|_| !virtual_machine()) else {
        return 0;
    };
    // SAFETY: both makers' processors with `syscall` have this register.
    unsafe {
        match cpu.maker {
            Maker::Intel => {
                x86::wrmsr(REVISION, 0);
                let _ = x86::cpuid(1, 0);
                (x86::rdmsr(REVISION) >> 32) as u32
            }
            Maker::Amd => x86::rdmsr(REVISION) as u32,
        }
    }
}

/// On the first processor, the others not started.
pub fn init(boot: &BootInfo) {
    let Some(cpu) = Cpu::this() else { return };
    let now = revision();
    BEFORE.store(now, Relaxed);
    let platform = match cpu.maker {
        // SAFETY: every Intel processor of 64 bits has it.
        Maker::Intel if !virtual_machine() => (unsafe { x86::rdmsr(PLATFORM_ID) } >> 50) as u32 & 7,
        _ => 0,
    };
    let Some(Update { revision, data }) = cpu.update(boot.microcode(), platform) else {
        return;
    };
    OFFERED.store(revision, Relaxed);
    if data.len() > ROOM {
        return;
    }
    // SAFETY: nobody else runs yet.
    unsafe {
        let to = (&raw mut COPY).cast::<u8>();
        debug_assert!((to as usize).is_multiple_of(ALIGN));
        core::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
    }
    LENGTH.store(data.len() as u32, Relaxed);
    update_this_cpu();
}

/// Loads the update, if this processor has an older one. (Two that share a
/// core share it: the second finds it done.)
pub fn update_this_cpu() {
    let Some(cpu) = Cpu::this() else { return };
    if LENGTH.load(Relaxed) == 0 || virtual_machine() || revision() >= OFFERED.load(Relaxed) {
        return;
    }
    let msr = match cpu.maker {
        Maker::Intel => LOAD_INTEL,
        Maker::Amd => LOAD_AMD,
    };
    // SAFETY: a whole update for this very processor, aligned and mapped;
    // the processor checks it once more and ignores a bad one.
    unsafe { x86::wrmsr(msr, (&raw const COPY) as u64) };
}

pub fn log() {
    if Cpu::this().is_none() {
        return;
    }
    let (before, now) = (BEFORE.load(Relaxed), revision());
    match OFFERED.load(Relaxed) {
        n if virtual_machine() => {
            crate::info!("cpu: microcode is the host's (the boot partition has {n:#x})")
        }
        _ if now != before => crate::info!("cpu: microcode {before:#x} updated to {now:#x}"),
        0 => crate::info!("cpu: microcode {now:#x}, no update for it on the boot partition"),
        n if n > now => crate::info!("cpu: microcode {now:#x}, not updated to {n:#x}"),
        _ => crate::info!("cpu: microcode {now:#x}, up to date"),
    }
}
