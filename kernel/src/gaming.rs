//! Gaming mode: the system's low-latency profile, switched with
//! `/proc/sys/kernel/segos_gaming` (or `segos-gamemode on|off`).
//!
//! On, the timer runs at 1000 Hz instead of 100 Hz: sleeps, timers and
//! futex timeouts wake within a millisecond instead of ten, and a woken
//! real-time thread (SCHED_FIFO/SCHED_RR, which games' audio and render
//! threads ask for) preempts normal ones that much sooner. The scheduler
//! always runs real-time threads first; `futex_waitv` serves Proton's
//! fsync either way.

use core::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn set(on: bool) {
    ON.store(on, Ordering::Relaxed);
    let hz = if on {
        crate::hal::apic::FAST_HZ
    } else {
        crate::hal::apic::HZ
    };
    crate::hal::apic::set_tick_hz(hz);
    crate::cpufreq::refresh();
    crate::info!(
        "gaming mode {}: {} Hz timer",
        if on { "on" } else { "off" },
        hz
    );
}
