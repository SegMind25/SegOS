//! Time: uptime from the TSC (nanoseconds), wall-clock time from the RTC
//! read at boot, and sleeping threads, woken by their CPU's timer.
//!
//! The TSC frequency is measured against the PIT at boot (in
//! `apic::calibrate_10ms`). Modern CPUs keep the TSC constant-rate and in
//! step across cores; older ones would need the HPET instead.

use crate::abi::KResult;
use crate::sync::SpinLock;
use crate::task::Task;
use crate::task::wait::WaitQueue;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

/// Nanoseconds of timer ticks so far (the clock before the TSC is
/// calibrated; ticks change length with the tick rate).
static TICKS: AtomicU64 = AtomicU64::new(0);
static TSC_HZ: AtomicU64 = AtomicU64::new(0);
static TSC_BOOT: AtomicU64 = AtomicU64::new(0);
/// Unix time (seconds) at the moment `TSC_BOOT` was taken.
static REALTIME_BOOT: AtomicU64 = AtomicU64::new(0);

pub const NS_PER_SEC: u64 = 1_000_000_000;

/// What the monotonic clock leaves out: the time spent suspended.
static SLEPT: AtomicU64 = AtomicU64::new(0);
/// The monotonic time while suspended (it stands still); 0 otherwise.
static FROZEN_AT: AtomicU64 = AtomicU64::new(0);

/// Sleeping threads and when to wake them, soonest first: a tree, so that
/// adding, removing and finding the next one cost O(log n). Each CPU has
/// those that went to sleep on it, and its timer goes off for them.
static TIMERS: [SpinLock<Timers>; QUEUES] = [const { SpinLock::new(Timers::new()) }; QUEUES];
const QUEUES: usize = 64;

/// A moment, and a number that makes it one timer's only.
type Key = (u64, u64);

struct Timers {
    monotonic: BTreeMap<Key, Arc<Task>>,
    /// On the clock that goes on in suspend.
    boot: BTreeMap<Key, Arc<Task>>,
}

impl Timers {
    const fn new() -> Self {
        Self {
            monotonic: BTreeMap::new(),
            boot: BTreeMap::new(),
        }
    }
    fn of(&mut self, boot: bool) -> &mut BTreeMap<Key, Arc<Task>> {
        if boot {
            &mut self.boot
        } else {
            &mut self.monotonic
        }
    }
}

fn timers(cpu: u32) -> &'static SpinLock<Timers> {
    &TIMERS[cpu as usize % QUEUES]
}

static POLLS: AtomicU64 = AtomicU64::new(0);

/// Called by the bootstrap CPU's timer interrupt.
pub fn tick() {
    TICKS.fetch_add(NS_PER_SEC / crate::hal::apic::tick_hz(), Ordering::Relaxed);
    // About ten times a second, whatever the rate.
    let polls = boot_ns() / (NS_PER_SEC / 10);
    if POLLS.swap(polls, Ordering::Relaxed) != polls {
        crate::power::poll();
    }
    if crate::power::asleep() {
        // The other CPUs' timers stand still.
        for cpu in 1..QUEUES as u32 {
            expire(cpu);
        }
    }
}

/// Wakes the threads whose time has come among those of `cpu`; whether
/// there was one.
pub fn expire(cpu: u32) -> bool {
    let mut any = false;
    for (boot, now) in [(false, monotonic_ns()), (true, boot_ns())] {
        loop {
            let task = {
                let mut t = timers(cpu).lock();
                let t = t.of(boot);
                match t.first_key_value() {
                    Some((k, _)) if k.0 <= now => t.pop_first().unwrap().1,
                    _ => break,
                }
            };
            crate::task::kick(&task);
            any = true;
        }
    }
    any
}

/// When the next of the threads of `cpu` is to wake, on the boot clock.
pub fn next_timer(cpu: u32) -> u64 {
    let t = timers(cpu).lock();
    let first = |m: &BTreeMap<Key, Arc<Task>>| m.first_key_value().map_or(u64::MAX, |(k, _)| k.0);
    let monotonic = match first(&t.monotonic) {
        // (That clock may stand still.)
        u64::MAX => u64::MAX,
        _ if FROZEN_AT.load(Ordering::Acquire) != 0 => u64::MAX,
        at => at.saturating_add(SLEPT.load(Ordering::Acquire)),
    };
    first(&t.boot).min(monotonic)
}

/// Wakes the calling thread at `deadline` (monotonic ns) if it is asleep
/// then; the caller sleeps on some wait queue meanwhile.
pub fn wake_at(deadline: u64) -> TimerGuard {
    set_timer(deadline, false)
}

fn set_timer(deadline: u64, boot: bool) -> TimerGuard {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let key = (deadline, NEXT.fetch_add(1, Ordering::Relaxed));
    let task = crate::task::current();
    crate::hal::x86::without_interrupts(|| {
        let cpu = crate::hal::percpu::this_cpu();
        timers(cpu.index).lock().of(boot).insert(key, task);
        let slept = if boot {
            0
        } else {
            SLEPT.load(Ordering::Acquire)
        };
        crate::hal::apic::arm_for(cpu, deadline.saturating_add(slept));
        TimerGuard {
            cpu: cpu.index,
            boot,
            key,
        }
    })
}

/// Removes the timer `wake_at` set, if it has not fired.
pub struct TimerGuard {
    cpu: u32,
    boot: bool,
    key: Key,
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        let task = timers(self.cpu).lock().of(self.boot).remove(&self.key);
        drop(task); // (Not with the lock held: it may be the last.)
    }
}

/// Sleeps until `deadline` (monotonic ns). With `interruptible`, a signal
/// ends the sleep early with `ERESTARTSYS`.
pub fn sleep_until(deadline: u64, interruptible: bool) -> KResult<()> {
    static NOBODY: WaitQueue = WaitQueue::new();
    if monotonic_ns() >= deadline {
        return Ok(());
    }
    let _timer = wake_at(deadline);
    let done = || monotonic_ns() >= deadline;
    if interruptible {
        NOBODY.wait_interruptible(done)
    } else {
        NOBODY.wait_until(done);
        Ok(())
    }
}

pub(crate) fn set_tsc_hz(hz: u64, now: u64) {
    TSC_HZ.store(hz.max(1), Ordering::Relaxed);
    TSC_BOOT.store(now, Ordering::Relaxed);
    REALTIME_BOOT.store(crate::hal::rtc::unix_time(), Ordering::Relaxed);
}

/// Nanoseconds since the clock was calibrated (early in boot), without
/// the time spent suspended.
pub fn monotonic_ns() -> u64 {
    match FROZEN_AT.load(Ordering::Acquire) {
        0 => boot_ns().saturating_sub(SLEPT.load(Ordering::Acquire)),
        t => t,
    }
}

/// The TSC's frequency, its value at the start of the clocks, and Unix
/// time (ns) then.
pub fn calibration() -> (u64, u64, u64) {
    (
        TSC_HZ.load(Ordering::Relaxed),
        TSC_BOOT.load(Ordering::Relaxed),
        REALTIME_BOOT.load(Ordering::Relaxed) * NS_PER_SEC,
    )
}

/// Stops the monotonic clock, for a suspend.
pub fn freeze() {
    if let Some(d) = crate::vdso::data() {
        d.frozen.store(1, Ordering::SeqCst);
    }
    FROZEN_AT.store(monotonic_ns().max(1), Ordering::Release);
}

/// Lets it go on from where it stopped.
pub fn thaw() {
    let at = FROZEN_AT.load(Ordering::Relaxed);
    let slept = boot_ns().saturating_sub(at);
    SLEPT.store(slept, Ordering::Release);
    FROZEN_AT.store(0, Ordering::Release);
    if let Some(d) = crate::vdso::data() {
        d.slept.store(slept, Ordering::SeqCst);
        d.frozen.store(0, Ordering::SeqCst);
    }
}

/// Nanoseconds since the clock was calibrated, the time suspended too.
pub fn boot_ns() -> u64 {
    let hz = TSC_HZ.load(Ordering::Relaxed);
    if hz == 0 {
        return TICKS.load(Ordering::Relaxed);
    }
    let delta = crate::hal::x86::rdtsc().saturating_sub(TSC_BOOT.load(Ordering::Relaxed));
    (delta as u128 * NS_PER_SEC as u128 / hz as u128) as u64
}

/// Nanoseconds since 1970-01-01 UTC.
pub fn realtime_ns() -> u64 {
    REALTIME_BOOT.load(Ordering::Relaxed) * NS_PER_SEC + boot_ns()
}

pub fn uptime_ms() -> u64 {
    monotonic_ns() / 1_000_000
}

pub fn tsc_hz() -> u64 {
    TSC_HZ.load(Ordering::Relaxed)
}

/// Sleeps at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    sleep_ns(ms * 1_000_000)
}

/// Sleeps at least `ns` nanoseconds.
/// The kernel's own threads (the one that reads the USB keyboard, say) go
/// on doing so while the machine is suspended.
pub fn sleep_ns(ns: u64) {
    if crate::task::current().user().is_none() {
        static NOBODY: WaitQueue = WaitQueue::new();
        let deadline = boot_ns().saturating_add(ns);
        let _timer = set_timer(deadline, true);
        NOBODY.wait_until(|| boot_ns() >= deadline);
        return;
    }
    let _ = sleep_until(monotonic_ns().saturating_add(ns), false);
}
