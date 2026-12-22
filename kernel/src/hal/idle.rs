//! What a CPU does with nothing to run: `hlt`, or, where the CPU has
//! MWAIT, a deeper sleep state (C-state) that saves more power and takes
//! longer to wake from.
//!
//! CPUID says which states MWAIT reaches (Intel's reach C6 and deeper;
//! AMD's only C1, the deeper ones need the firmware's AML). The local
//! APIC's timer stops in the deep ones unless the CPU has ARAT, and with
//! it the scheduler's tick.

use super::x86;
use crate::sync::Once;

#[derive(Clone, Copy)]
struct States {
    /// MWAIT hints: for a short wait, and the deepest.
    short: u32,
    deepest: u32,
}

static STATES: Once<Option<States>> = Once::new();

/// The deepest state's hint among those CPUID leaf 5's EDX counts, up to
/// state `most`.
fn hint(edx: u32, most: u32) -> u32 {
    let n = (1..=most).rev().find(|n| edx >> (4 * n) & 0xf != 0);
    n.map_or(0, |n| (n - 1) << 4)
}

fn states() -> Option<States> {
    *STATES.call_once(|| {
        let mwait = x86::cpuid(1, 0).2 & (1 << 3) != 0;
        if !mwait || x86::cpuid(0, 0).0 < 6 {
            return None;
        }
        let (_, _, ecx, edx) = x86::cpuid(5, 0);
        // The extensions leaf 5 enumerates, and a timer that keeps going.
        let arat = x86::cpuid(6, 0).0 & (1 << 2) != 0;
        if ecx & 1 == 0 || !arat {
            return None;
        }
        let s = States {
            // C6 at most: ready again within a tenth of a millisecond.
            short: hint(edx, 3),
            deepest: hint(edx, 7),
        };
        crate::info!(
            "cpu: idle states: MWAIT {:#x}, {:#x} in suspend",
            s.short,
            s.deepest
        );
        Some(s)
    })
}

/// Waits for an interrupt; call with interrupts off, after finding
/// nothing to do. `long`: no hurry to be back (the machine is suspended).
pub fn wait(long: bool) {
    // Gaming mode wants the CPUs awake at once.
    let Some(s) = states().filter(|_| long || !crate::gaming::enabled()) else {
        x86::enable_interrupts_and_halt();
        return;
    };
    let line = 0u64;
    let hint = if long { s.deepest } else { s.short };
    unsafe {
        core::arch::asm!("monitor", in("rax") &line, in("ecx") 0, in("edx") 0,
            options(nostack, preserves_flags));
        // As `sti; hlt`: an interrupt between the two still ends the wait.
        core::arch::asm!("sti", "mwait", in("eax") hint, in("ecx") 0, options(nostack));
    }
}

#[cfg(feature = "ktest")]
pub fn check_hints() {
    // An Intel laptop's leaf 5: C1 (two substates), C3, C6 to C10.
    assert_eq!(hint(0x1111_1120, 3), 0x20);
    assert_eq!(hint(0x1111_1120, 7), 0x60);
    assert_eq!(hint(0x0000_0010, 7), 0);
    assert_eq!(hint(0, 7), 0);
}
