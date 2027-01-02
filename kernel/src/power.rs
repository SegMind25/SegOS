//! Suspend and the power button.
//!
//! Suspend is "s2idle" (Linux's name; `freeze`, or `mem`, written to
//! `/sys/power/state`): every program stops where it would return to user
//! mode, the screen goes dark, the clocks but the wall's stand still, and
//! the CPUs stay in their deepest idle state, one of them waking ten
//! times a second to look at the keyboard. A key, a mouse button, the
//! power button or the alarm (`/sys/class/rtc/rtc0/wakealarm`) ends it.
//!
//! ACPI's S3 turns the devices off too, the display with them; bringing a
//! PC's display back takes a driver for its GPU, which SegOS does not
//! have, so it is not offered.

use crate::abi::{Errno, KResult};
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use crate::{drm, hal, time};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// From the moment programs stop until something wakes the machine.
static ASLEEP: AtomicBool = AtomicBool::new(false);
static WAKE: WaitQueue = WaitQueue::new();
/// One suspend at a time.
static BUSY: AtomicBool = AtomicBool::new(false);
static WHY: SpinLock<&'static str> = SpinLock::new("");
/// When to wake, in Unix seconds; 0: never.
static ALARM: AtomicU64 = AtomicU64::new(0);

pub fn asleep() -> bool {
    ASLEEP.load(Ordering::Acquire)
}

/// Something happened that ends a suspend (from interrupt handlers too).
pub fn wake(why: &'static str) {
    if ASLEEP.load(Ordering::Relaxed) {
        let mut w = WHY.lock();
        if ASLEEP.swap(false, Ordering::AcqRel) {
            *w = why;
        }
        drop(w);
        WAKE.wake_all();
    }
}

/// Holds a program about to return to user mode while the machine sleeps.
pub fn on_return_to_user() {
    if asleep() {
        WAKE.wait_until(|| !asleep());
    }
}

/// Suspends the machine; returns when it is awake again.
pub fn suspend() -> KResult<()> {
    if BUSY.swap(true, Ordering::Acquire) {
        return Err(Errno::EBUSY);
    }
    crate::info!("power: suspending");
    crate::fs::pagecache::sync_all();
    crate::block::sync_all();
    drm::blank(true);
    let before = time::boot_ns();
    time::freeze();
    hal::apic::slow_tick(true);
    ASLEEP.store(true, Ordering::Release);
    WAKE.wait_until(|| !asleep());
    hal::apic::slow_tick(false);
    time::thaw();
    // (Their timers are set by the clock, which goes on by now.)
    hal::apic::wake_others();
    let slept = time::boot_ns() - before;
    crate::fs::event::after_sleep(slept);
    crate::proc::itimer::after_sleep();
    drm::blank(false);
    let why = *WHY.lock();
    crate::info!(
        "power: awake after {}.{} s ({why})",
        slept / time::NS_PER_SEC,
        slept % time::NS_PER_SEC / 100_000_000
    );
    BUSY.store(false, Ordering::Release);
    Ok(())
}

/// From the bootstrap CPU's tick, about ten times a second: the alarm and
/// the power button.
pub fn poll() {
    let at = ALARM.load(Ordering::Relaxed);
    if at != 0 && time::realtime_ns() / time::NS_PER_SEC >= at {
        ALARM.store(0, Ordering::Relaxed);
        wake("alarm");
    }
    if hal::acpi::power_button() {
        if asleep() {
            wake("power button");
        } else {
            power_button();
        }
    }
}

/// The power button is a key for whoever has the keyboard (the desktop,
/// the login screen); on the bare console it turns the machine off.
fn power_button() {
    const KEY_POWER: u16 = 116;
    if crate::input::console_gets_keys() {
        crate::task::spawn_named("poweroff", || {
            crate::info!("power: the power button was pressed: turning off");
            crate::fs::pagecache::sync_all();
            crate::block::sync_all();
            crate::drivers::i915::shut_down();
            hal::acpi::power_off();
        });
        return;
    }
    crate::input::key(KEY_POWER, true);
    crate::input::key(KEY_POWER, false);
}

pub fn states() -> String {
    "freeze mem\n".into()
}

/// A write to `/sys/power/state`.
pub fn set_state(text: &str) -> KResult<()> {
    match text {
        "freeze" | "mem" => suspend(),
        _ => Err(Errno::EINVAL),
    }
}

pub fn alarm() -> String {
    match ALARM.load(Ordering::Relaxed) {
        0 => String::new(),
        at => format!("{at}\n"),
    }
}

/// A write to `wakealarm`: Unix seconds, `+N` for N seconds from now, 0
/// for none. As on Linux, one that is set has to be cleared first.
pub fn set_alarm(text: &str) -> KResult<()> {
    let (relative, digits) = match text.strip_prefix('+') {
        Some(d) => (true, d),
        None => (false, text),
    };
    let n: u64 = digits.parse().map_err(|_| Errno::EINVAL)?;
    let now = time::realtime_ns() / time::NS_PER_SEC;
    let at = if relative { now.saturating_add(n) } else { n };
    if at <= now {
        ALARM.store(0, Ordering::Relaxed);
        return Ok(());
    }
    ALARM
        .compare_exchange(0, at, Ordering::Relaxed, Ordering::Relaxed)
        .map(|_| ())
        .map_err(|_| Errno::EBUSY)
}
