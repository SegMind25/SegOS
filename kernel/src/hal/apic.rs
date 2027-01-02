//! Local APIC: per-CPU interrupt controller and timer.
//!
//! Every CPU sees its own local APIC at the same physical address, so one
//! mapping serves all of them. Its timer is set for one moment at a time
//! ([`arm`]): the next tick, [`HZ`] of which a second drive preemption, or
//! the end of a sleep before that. A CPU with nothing to do has no ticks.
//! The timer's frequency is unknown, so the bootstrap CPU measures it once
//! against the legacy PIT.

use super::percpu::PerCpu;
use super::x86;
use crate::time::NS_PER_SEC;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub const TIMER_VECTOR: u8 = 0x20;
/// Another CPU changed page tables loaded here (see `tlb`).
pub const TLB_VECTOR: u8 = 0xf0;
/// Nothing but a reason to stop idling.
pub const WAKE_VECTOR: u8 = 0xf1;
pub const SPURIOUS_VECTOR: u8 = 0xff;
/// Timer interrupts per second, per CPU, at boot; also the clock tick
/// programs see (`AT_CLKTCK`, `times`), which never changes.
pub const HZ: u64 = 100;
/// The tick rate gaming mode switches to: timers and sleeps wake within
/// a millisecond, and real-time threads preempt others that soon.
pub const FAST_HZ: u64 = 1000;

const MMIO_VIRT: u64 = 0xffff_e000_0000_0000;

const REG_ID: u32 = 0x20;
const REG_TPR: u32 = 0x80;
const REG_EOI: u32 = 0xb0;
const REG_SVR: u32 = 0xf0;
const REG_ICR_LOW: u32 = 0x300;
const REG_ICR_HIGH: u32 = 0x310;
const REG_LVT_TIMER: u32 = 0x320;
const REG_TIMER_INIT: u32 = 0x380;
const REG_TIMER_CURRENT: u32 = 0x390;
const REG_TIMER_DIVIDE: u32 = 0x3e0;

const LVT_MASKED: u32 = 1 << 16;
const DIVIDE_BY_16: u32 = 0x3;

static BASE: AtomicU64 = AtomicU64::new(0);
/// Timer counts per 10 ms (the measurement).
static PER_10MS: AtomicU32 = AtomicU32::new(0);
/// The tick rate now (see `set_tick_hz`).
static TICK_HZ: AtomicU64 = AtomicU64::new(HZ);
/// When the bootstrap CPU is to look at the power button, the alarm and the
/// battery again. A tick puts it off and nothing else: a thread that wakes
/// every few milliseconds would do so for ever.
static LOOK_AT: AtomicU64 = AtomicU64::new(0);
/// While the machine is suspended.
static SLOW: AtomicBool = AtomicBool::new(false);

/// The timer's rate now.
pub fn tick_hz() -> u64 {
    TICK_HZ.load(Ordering::Relaxed)
}

/// Changes every CPU's ticks to `hz` a second (each CPU takes the new rate
/// at its next tick).
pub fn set_tick_hz(hz: u64) {
    TICK_HZ.store(hz.clamp(HZ, 2000), Ordering::Relaxed);
}

/// While the machine is suspended: ten ticks a second, on the bootstrap
/// CPU alone (the others stop their timers when they idle). False: as
/// before.
pub fn slow_tick(on: bool) {
    SLOW.store(on, Ordering::Relaxed);
}

/// The tick `cpu` must have whatever it does.
fn look_at(cpu: &PerCpu) -> u64 {
    if cpu.index == 0 {
        LOOK_AT.load(Ordering::Relaxed)
    } else {
        u64::MAX
    }
}

/// Nanoseconds from one tick to the next. The bootstrap CPU has some when
/// idle too, to look at the power button and the battery.
fn period(idle: bool) -> u64 {
    if idle || SLOW.load(Ordering::Relaxed) {
        NS_PER_SEC / 10
    } else {
        NS_PER_SEC / tick_hz()
    }
}

/// Sets this CPU's timer for what comes first: its next tick, or the end
/// of a sleep that began here. Interrupts are off.
pub fn arm(cpu: &PerCpu) {
    let mut at = cpu.next_tick.load(Ordering::Relaxed);
    // (Suspended, the slow ticks are soon enough.)
    if !SLOW.load(Ordering::Relaxed) {
        at = at.min(crate::time::next_timer(cpu.index));
    }
    cpu.armed.store(at, Ordering::Relaxed);
    let counts = if at == u64::MAX {
        0 // off
    } else {
        let ns = at
            .saturating_sub(crate::time::boot_ns())
            .min(30 * NS_PER_SEC);
        let per = PER_10MS.load(Ordering::Relaxed) as u64;
        // (Rounded up, not to be there a little too early.)
        (ns * per / 10_000_000 + 1).min(u32::MAX as u64) as u32
    };
    write(REG_TIMER_INIT, counts);
}

/// A sleep that ends at `at` began on this CPU. Interrupts are off.
pub fn arm_for(cpu: &PerCpu, at: u64) {
    if at < cpu.armed.load(Ordering::Relaxed) {
        arm(cpu);
    }
}

/// From the timer interrupt: whether a tick is due, and then when the next
/// one is.
pub fn tick_due(cpu: &PerCpu) -> bool {
    let now = crate::time::boot_ns();
    let due = cpu.next_tick.load(Ordering::Relaxed);
    if now < due {
        return false;
    }
    cpu.ticks.fetch_add(1, Ordering::Relaxed);
    // In step with the last one, unless that was long ago.
    if cpu.index == 0 {
        LOOK_AT.store(now + period(true), Ordering::Relaxed);
    }
    let idle = cpu.is_idle();
    let next = (due + period(idle)).max(now + period(idle) / 2);
    cpu.next_tick.store(next, Ordering::Relaxed);
    true
}

/// This CPU goes to sleep with nothing to do. Interrupts are off.
pub fn idle_tick() {
    let cpu = super::percpu::this_cpu();
    let next = look_at(cpu);
    cpu.next_tick.store(next, Ordering::Relaxed);
    // (Coming too early once costs less than setting it each time.)
    arm_for(cpu, next);
}

/// This CPU has something to do again. Interrupts are off.
pub fn busy_tick() {
    let cpu = super::percpu::this_cpu();
    let next = (crate::time::boot_ns() + period(false)).min(look_at(cpu));
    cpu.next_tick.store(next, Ordering::Relaxed);
    // (It may have been stopped for a suspend.)
    if cpu.armed.load(Ordering::Relaxed) == u64::MAX && !SLOW.load(Ordering::Relaxed) {
        write(REG_LVT_TIMER, TIMER_VECTOR as u32);
    }
    arm_for(cpu, next);
}

/// Stops this CPU's timer. Interrupts are off.
pub fn stop_timer() {
    write(REG_LVT_TIMER, LVT_MASKED);
    let cpu = super::percpu::this_cpu();
    cpu.armed.store(u64::MAX, Ordering::Relaxed);
}

/// Starts it again, at the rate of now.
pub fn restart_timer() {
    start_timer();
}

/// Has every other CPU look for work.
pub fn wake_others() {
    x86::without_interrupts(|| {
        let me = super::percpu::this_cpu().index;
        super::percpu::for_each(|c| {
            if c.index != me {
                send_ipi(c.lapic_id, WAKE_VECTOR);
            }
        });
    });
}

fn read(reg: u32) -> u32 {
    unsafe { ((BASE.load(Ordering::Relaxed) + reg as u64) as *const u32).read_volatile() }
}

fn write(reg: u32, value: u32) {
    unsafe { ((BASE.load(Ordering::Relaxed) + reg as u64) as *mut u32).write_volatile(value) }
}

pub fn id() -> u32 {
    read(REG_ID) >> 24
}

pub fn eoi() {
    write(REG_EOI, 0);
}

fn enable_this_cpu() {
    unsafe {
        x86::wrmsr(
            x86::msr::APIC_BASE,
            x86::rdmsr(x86::msr::APIC_BASE) | (1 << 11),
        )
    };
    write(REG_TPR, 0);
    write(REG_SVR, 0x100 | SPURIOUS_VECTOR as u32);
}

/// Bootstrap CPU: map the APIC, enable it, measure and start the timer.
pub fn init_bsp() {
    let phys = unsafe { x86::rdmsr(x86::msr::APIC_BASE) } & 0xf_ffff_f000;
    crate::mm::paging::map_mmio(MMIO_VIRT, phys, 1).expect("cannot map the local APIC");
    BASE.store(MMIO_VIRT, Ordering::Relaxed);
    enable_this_cpu();

    let per_10ms = calibrate_10ms();
    PER_10MS.store(per_10ms, Ordering::Relaxed);
    crate::info!(
        "apic: id {}, timer {} MHz bus, {} Hz tick",
        id(),
        per_10ms as u64 * 16 * 100 / 1_000_000,
        HZ
    );
}

/// Application processors: the mapping already exists.
pub fn init_ap() {
    enable_this_cpu();
    start_timer();
}

/// Starts this CPU's ticks. Interrupts are off.
pub fn start_timer() {
    write(REG_TIMER_DIVIDE, DIVIDE_BY_16);
    write(REG_LVT_TIMER, TIMER_VECTOR as u32); // once, each time it is set
    let cpu = super::percpu::this_cpu();
    let next = crate::time::boot_ns() + period(false);
    cpu.next_tick.store(next, Ordering::Relaxed);
    arm(cpu);
}

const PIT_HZ: u64 = 1_193_182;

/// Starts PIT channel 2 counting down `ticks` (at most 65535, ~54 ms).
fn pit_start(ticks: u16) {
    unsafe {
        // Channel 2 gate on, speaker off; one-shot mode, binary.
        let g = x86::inb(0x61);
        x86::outb(0x61, (g & !0x02) | 0x01);
        x86::outb(0x43, 0b1011_0000);
        x86::outb(0x42, ticks as u8);
        x86::outb(0x42, (ticks >> 8) as u8);
        // Restart the count by toggling the gate.
        let g = x86::inb(0x61) & !0x01;
        x86::outb(0x61, g);
        x86::outb(0x61, g | 0x01);
    }
}

fn pit_wait() {
    while unsafe { x86::inb(0x61) } & 0x20 == 0 {
        core::hint::spin_loop();
    }
}

/// Busy-waits at least `us` microseconds (up to about 54 ms), using the PIT.
pub fn delay_us(us: u64) {
    pit_start((us * PIT_HZ / 1_000_000).clamp(1, 0xffff) as u16);
    pit_wait();
}

/// Counts the APIC timer makes in 10 ms, timed with PIT channel 2. The
/// TSC is measured over the same window (for `time`).
fn calibrate_10ms() -> u32 {
    pit_start((PIT_HZ / 100) as u16);
    write(REG_TIMER_DIVIDE, DIVIDE_BY_16);
    write(REG_LVT_TIMER, LVT_MASKED);
    write(REG_TIMER_INIT, u32::MAX);
    let tsc0 = x86::rdtsc();
    pit_wait();
    let tsc1 = x86::rdtsc();
    let elapsed = u32::MAX - read(REG_TIMER_CURRENT);
    write(REG_TIMER_INIT, 0);
    crate::time::set_tsc_hz((tsc1 - tsc0) * 100, tsc1);
    elapsed
}

fn wait_icr_idle() {
    while read(REG_ICR_LOW) & (1 << 12) != 0 {
        core::hint::spin_loop();
    }
}

/// Interrupts another CPU. Interrupts are off.
pub fn send_ipi(apic_id: u32, vector: u8) {
    wait_icr_idle();
    write(REG_ICR_HIGH, apic_id << 24);
    write(REG_ICR_LOW, 0x4000 | vector as u32); // fixed, level assert
}

/// INIT, then two STARTUP IPIs: the AP begins in real mode at
/// `vector * 4096` (the trampoline page).
pub fn start_ap(apic_id: u32, vector: u8) {
    write(REG_ICR_HIGH, apic_id << 24);
    write(REG_ICR_LOW, 0x4500); // INIT, level assert
    wait_icr_idle();
    delay_us(10_000);
    for _ in 0..2 {
        write(REG_ICR_HIGH, apic_id << 24);
        write(REG_ICR_LOW, 0x4600 | vector as u32); // STARTUP
        wait_icr_idle();
        delay_us(200);
    }
}
