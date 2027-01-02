//! Per-CPU data, reached through the GS base register.

use super::gdt::TaskStateSegment;
use super::x86;
use crate::sync::Once;
use crate::task::Task;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[repr(C)]
pub struct PerCpu {
    /// Must stay first: `this_cpu` reads it from `gs:0`.
    self_ptr: *const PerCpu,
    /// Top of the running thread's kernel stack; the `syscall` entry
    /// switches to it (`gs:[KERNEL_RSP]`).
    pub(crate) kernel_rsp: UnsafeCell<u64>,
    /// The user stack pointer, saved by the `syscall` entry.
    pub(crate) user_rsp: UnsafeCell<u64>,
    /// This CPU's TSS: `rsp0` is the stack interrupts from ring 3 use.
    tss: *mut TaskStateSegment,
    pub index: u32,
    pub lapic_id: u32,
    pub ticks: AtomicU64,
    /// Interrupts of every kind, for /proc/stat.
    pub interrupts: AtomicU64,
    /// Time spent running programs and kernel threads, for /proc/stat.
    pub user_ns: AtomicU64,
    pub kernel_ns: AtomicU64,
    /// When the running task got the CPU.
    pub(crate) slice_ns: AtomicU64,
    /// Touched only by this CPU, with interrupts disabled.
    pub(crate) current: UnsafeCell<Option<Arc<Task>>>,
    pub(crate) idle: Once<Arc<Task>>,
    /// The page table loaded here, and the flushes other CPUs asked for
    /// and this one did (see `tlb`).
    pub(super) user_table: AtomicU64,
    pub(super) tlb_asked: AtomicU64,
    pub(super) tlb_done: AtomicU64,
    /// An interrupt is being handled.
    pub(super) in_interrupt: AtomicBool,
    /// A task the running thread woke and will leave this CPU to; no other
    /// CPU sees it. (Only this CPU uses it, interrupts off.)
    pub(crate) handed: UnsafeCell<Option<Arc<Task>>>,
    /// When the next tick is due, and when the timer was set to go off
    /// (boot clock; see `apic::arm`).
    pub(super) next_tick: AtomicU64,
    pub(super) armed: AtomicU64,
}

unsafe impl Sync for PerCpu {}

/// Which CPUs sleep with nothing to do, a bit for each, and how to call
/// them. (Those from the 65th on are left to find work at their tick.)
static IDLING: AtomicU64 = AtomicU64::new(0);
static LAPIC_IDS: [AtomicU32; 64] = [const { AtomicU32::new(0) }; 64];

/// This CPU found nothing to run and is about to sleep. Whoever queues
/// work afterwards sees that; what was queued before, this CPU must look
/// for once more.
pub fn set_idling(index: u32, on: bool) {
    let bit = 1u64.checked_shl(index).unwrap_or(0);
    if on {
        IDLING.fetch_or(bit, Ordering::SeqCst);
    } else {
        IDLING.fetch_and(!bit, Ordering::SeqCst);
    }
}

/// Notes that an interrupt is handled here, or no longer. (Interrupts are
/// off while it is.)
pub fn set_in_interrupt(on: bool) {
    this_cpu().in_interrupt.store(on, Ordering::Relaxed);
}

/// Wakes one sleeping CPU, if there is one: `first`, whose caches may
/// still have what the task needs, or else any. Call with `queued` tasks
/// in the queue. (The one this CPU's own interrupt came to looks after it
/// anyway, and needs no call.)
pub fn wake_idle(first: u32, queued: usize) {
    // (Suspended, the others sleep on.)
    let first = if crate::power::asleep() { 0 } else { first };
    x86::without_interrupts(|| {
        let me = 1u64.checked_shl(this_cpu().index).unwrap_or(0);
        if queued <= 1 && IDLING.load(Ordering::SeqCst) & me != 0 {
            return;
        }
        loop {
            let all = IDLING.load(Ordering::SeqCst) & !me;
            if all == 0 {
                return;
            }
            let bit = match 1u64.checked_shl(first) {
                Some(b) if all & b != 0 => b,
                _ => 1 << all.trailing_zeros(),
            };
            // Another may have called it meanwhile, for other work.
            if IDLING.fetch_and(!bit, Ordering::SeqCst) & bit != 0 {
                let id = LAPIC_IDS[bit.trailing_zeros() as usize].load(Ordering::Relaxed);
                super::apic::send_ipi(id, super::apic::WAKE_VECTOR);
                return;
            }
        }
    });
}

static CPUS: crate::sync::SpinLock<Vec<&'static PerCpu>> = crate::sync::SpinLock::new(Vec::new());

/// Offsets the `syscall` entry uses.
pub const KERNEL_RSP: usize = core::mem::offset_of!(PerCpu, kernel_rsp);
pub const USER_RSP: usize = core::mem::offset_of!(PerCpu, user_rsp);

/// Creates this CPU's block and points GS at it. `tss` is the TSS loaded
/// on this CPU.
pub fn init(index: u32, lapic_id: u32, tss: *mut TaskStateSegment) {
    let cpu: &'static mut PerCpu = Box::leak(Box::new(PerCpu {
        self_ptr: core::ptr::null(),
        kernel_rsp: UnsafeCell::new(0),
        user_rsp: UnsafeCell::new(0),
        tss,
        index,
        lapic_id,
        ticks: AtomicU64::new(0),
        interrupts: AtomicU64::new(0),
        user_ns: AtomicU64::new(0),
        kernel_ns: AtomicU64::new(0),
        slice_ns: AtomicU64::new(0),
        current: UnsafeCell::new(None),
        idle: Once::new(),
        user_table: AtomicU64::new(0),
        tlb_asked: AtomicU64::new(0),
        tlb_done: AtomicU64::new(0),
        in_interrupt: AtomicBool::new(false),
        handed: UnsafeCell::new(None),
        next_tick: AtomicU64::new(u64::MAX),
        armed: AtomicU64::new(u64::MAX),
    }));
    cpu.self_ptr = cpu;
    unsafe {
        x86::wrmsr(x86::msr::GS_BASE, cpu as *const PerCpu as u64);
        // The user's GS base, swapped in by `swapgs` on the way to ring 3.
        x86::wrmsr(x86::msr::KERNEL_GS_BASE, 0);
    }
    if let Some(id) = LAPIC_IDS.get(index as usize) {
        id.store(lapic_id, Ordering::Relaxed);
    }
    CPUS.lock().push(cpu);
}

impl PerCpu {
    pub fn in_interrupt(&self) -> bool {
        self.in_interrupt.load(Ordering::Relaxed)
    }

    /// Whether it runs nothing. For this CPU itself, interrupts off.
    pub(super) fn is_idle(&self) -> bool {
        let now = unsafe { (*self.current.get()).as_ref() };
        now.is_none_or(|t| self.idle.get().is_some_and(|i| Arc::ptr_eq(t, i)))
    }

    /// Sets the kernel stack that traps and system calls from user mode
    /// land on. Called on every switch to a user thread, interrupts off.
    pub fn set_kernel_stack(&self, top: u64) {
        unsafe {
            *self.kernel_rsp.get() = top;
            // The TSS is packed: rsp[0] is not 8-byte aligned.
            core::ptr::addr_of_mut!((*self.tss).rsp)
                .cast::<u64>()
                .write_unaligned(top);
        }
    }
}

pub fn this_cpu() -> &'static PerCpu {
    let ptr: *const PerCpu;
    unsafe {
        core::arch::asm!("mov {}, gs:[0]", out(reg) ptr, options(nostack, readonly, preserves_flags))
    };
    unsafe { &*ptr }
}

/// Calls `f` with each CPU's block, interrupts off.
pub fn for_each(f: impl FnMut(&'static PerCpu)) {
    CPUS.lock().iter().copied().for_each(f);
}

/// Every CPU's block, in index order.
pub fn all() -> Vec<&'static PerCpu> {
    let mut v = CPUS.lock().clone();
    v.sort_unstable_by_key(|c| c.index);
    v
}

pub fn count() -> usize {
    CPUS.lock().len()
}

/// Timer ticks each CPU has handled, in CPU index order.
pub fn ticks() -> Vec<(u32, u64)> {
    let mut v: Vec<_> = CPUS
        .lock()
        .iter()
        .map(|c| (c.index, c.ticks.load(Ordering::Relaxed)))
        .collect();
    v.sort_unstable();
    v
}
