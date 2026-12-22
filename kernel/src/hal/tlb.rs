//! Keeping every CPU's TLB true to the page tables.
//!
//! The threads of one process run on several CPUs at once, each caching
//! translations of its own. Whoever takes a page (or a right to it) away
//! must have all of them forget it before the frame goes to someone else:
//! [`flush`] interrupts the CPUs that have the address space loaded and
//! waits until each has flushed.
//!
//! A CPU notes the table in `user_table` before it loads it. Either the
//! flusher sees the note, or that CPU loads the table (which flushes) after
//! the entries changed.

use super::percpu::{self, PerCpu, this_cpu};
use super::{apic, x86};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering, fence};

/// Set once every CPU that runs has its per-CPU block.
static UP: AtomicBool = AtomicBool::new(false);

pub fn all_cpus_up() {
    UP.store(true, Ordering::Release);
}

/// Loads an address space on this CPU. Interrupts are off.
pub fn load(pml4: u64) {
    this_cpu().user_table.store(pml4, Ordering::SeqCst);
    unsafe { x86::write_cr3(pml4) };
}

/// Makes every CPU forget what it cached of `pml4`: one page, or all of
/// the user half. Call after changing the entries, before freeing frames
/// they pointed to, and with no spinlock held.
pub fn flush(pml4: u64, page: Option<u64>) {
    fence(Ordering::SeqCst);
    let mut asked: Vec<(&'static PerCpu, u64)> = Vec::new();
    x86::without_interrupts(|| {
        // This CPU too: the thread may have moved here since it changed
        // the entries.
        if x86::read_cr3() & !0xfff == pml4 {
            match page {
                Some(virt) => unsafe { x86::invlpg(virt) },
                None => unsafe { x86::write_cr3(pml4) },
            }
        }
        let me = this_cpu().index;
        percpu::for_each(|cpu| {
            if cpu.index != me && cpu.user_table.load(Ordering::SeqCst) == pml4 {
                let ticket = cpu.tlb_asked.fetch_add(1, Ordering::SeqCst) + 1;
                asked.push((cpu, ticket));
            }
        });
        for (cpu, _) in &asked {
            apic::send_ipi(cpu.lapic_id, apic::TLB_VECTOR);
        }
    });
    for (cpu, ticket) in asked {
        while cpu.tlb_done.load(Ordering::Acquire) < ticket {
            // Its CPU may be waiting for this one.
            answer();
            core::hint::spin_loop();
        }
    }
}

/// Does what other CPUs' `flush` asked of this one: from the interrupt,
/// and wherever this CPU spins with interrupts off.
pub fn answer() {
    if !UP.load(Ordering::Acquire) {
        return;
    }
    x86::without_interrupts(|| {
        let cpu = this_cpu();
        let asked = cpu.tlb_asked.load(Ordering::SeqCst);
        if cpu.tlb_done.load(Ordering::Relaxed) != asked {
            unsafe { x86::write_cr3(x86::read_cr3()) };
            cpu.tlb_done.store(asked, Ordering::Release);
        }
    });
}
