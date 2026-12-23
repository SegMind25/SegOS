//! Time: uptime from the TSC (nanoseconds), wall-clock time from the RTC
//! read at boot, the scheduler tick, and sleeping threads woken by it.
//!
//! The TSC frequency is measured against the PIT at boot (in
//! `apic::calibrate_10ms`). Modern CPUs keep the TSC constant-rate and in
//! step across cores; older ones would need the HPET instead.

use crate::abi::KResult;
use crate::sync::SpinLock;
use crate::task::Task;
use crate::task::wait::WaitQueue;
use alloc::sync::Arc;
use alloc::vec::Vec;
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

/// Sleeping threads and when to wake them (a list: there are few).
static TIMERS: SpinLock<Vec<Timer>> = SpinLock::new(Vec::new());

struct Timer {
    deadline: u64,
    /// On the clock that goes on in suspend.
    boot: bool,
    task: Arc<Task>,
}

static POLLS: AtomicU64 = AtomicU64::new(0);

/// Called by the bootstrap CPU's timer interrupt.
pub fn tick() {
    TICKS.fetch_add(NS_PER_SEC / crate::hal::apic::tick_hz(), Ordering::Relaxed);
    let (now, boot) = (monotonic_ns(), boot_ns());
    // About ten times a second, whatever the rate.
    let polls = boot / (NS_PER_SEC / 10);
    if POLLS.swap(polls, Ordering::Relaxed) != polls {
        crate::power::poll();
    }
    let mut due = Vec::new();
    {
        let mut timers = TIMERS.lock();
        let mut i = 0;
        while i < timers.len() {
            if timers[i].deadline <= if timers[i].boot { boot } else { now } {
                due.push(timers.swap_remove(i).task);
            } else {
                i += 1;
            }
        }
    }
    for t in due {
        crate::task::kick(&t);
    }
}

/// Wakes the calling thread at `deadline` (monotonic ns) if it is asleep
/// then; the caller sleeps on some wait queue meanwhile.
pub fn wake_at(deadline: u64) -> TimerGuard {
    set_timer(deadline, false)
}

fn set_timer(deadline: u64, boot: bool) -> TimerGuard {
    let task = crate::task::current();
    TIMERS.lock().push(Timer {
        deadline,
        boot,
        task: task.clone(),
    });
    TimerGuard(task)
}

/// Removes the timer `wake_at` set, if it has not fired.
pub struct TimerGuard(Arc<Task>);

impl Drop for TimerGuard {
    fn drop(&mut self) {
        TIMERS.lock().retain(|t| !Arc::ptr_eq(&t.task, &self.0));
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

/// Sleeps at least `ns` nanoseconds (to the next timer tick after it).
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
