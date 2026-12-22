//! Timers a process can set.
//!
//! `alarm` and `setitimer(ITIMER_REAL)`: SIGALRM after a delay, once or
//! periodically. And the POSIX interval timers, `timer_create`,
//! `timer_settime`, `timer_gettime`, `timer_getoverrun` and
//! `timer_delete`: a timer armed on a clock (the wall clock or the
//! monotonic one), expiring once or periodically, whose signal each
//! expiry sends is the one its `struct sigevent` asks for: to the
//! process (`SIGEV_SIGNAL`), to one thread (`SIGEV_THREAD_ID`), or none
//! at all (`SIGEV_NONE`).
//!
//! Linux does not queue a second signal while the first is still
//! pending: the expiry becomes an overrun instead, which the handler
//! sees as `si_overrun` and `timer_getoverrun` reports.
//!
//! Each family has its own kernel thread that sleeps until the earliest
//! deadline. `timer_t` is the timer's id shifted left, so it is never
//! null; ids are never reused, so a stale one cannot reach a newer
//! timer.

use super::Process;
use super::UserThread;
use super::signal::{self, SigInfo};
use crate::abi::{Errno, KResult};
use crate::sync::{Once, SpinLock};
use crate::task::Task;
use crate::task::wait::WaitQueue;
use crate::time;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

struct Timer {
    pid: u32,
    process: Weak<Process>,
    deadline: u64,
    interval: u64,
}

static TIMERS: SpinLock<Vec<Timer>> = SpinLock::new(Vec::new());
static CHANGED: AtomicU64 = AtomicU64::new(0);
static WAKE: WaitQueue = WaitQueue::new();
static THREAD: Once<()> = Once::new();

/// (time left, interval) of `p`'s timer, in ns; (0, 0) if none.
pub fn get(p: &Process) -> (u64, u64) {
    let now = crate::time::monotonic_ns();
    TIMERS
        .lock()
        .iter()
        .find(|t| t.pid == p.pid)
        .map_or((0, 0), |t| {
            (t.deadline.saturating_sub(now).max(1), t.interval)
        })
}

/// Sets `p`'s timer (`value` 0 disarms); returns the old (left, interval).
pub fn set(p: &Arc<Process>, value: u64, interval: u64) -> (u64, u64) {
    THREAD.call_once(|| {
        crate::task::spawn_named("itimer", run);
    });
    let old = get(p);
    let mut t = TIMERS.lock();
    t.retain(|x| x.pid != p.pid && x.process.strong_count() > 0);
    if value > 0 {
        t.push(Timer {
            pid: p.pid,
            process: Arc::downgrade(p),
            deadline: crate::time::monotonic_ns() + value,
            interval,
        });
    }
    drop(t);
    CHANGED.fetch_add(1, Ordering::Release);
    WAKE.wake_all();
    old
}

fn run() {
    loop {
        // Before looking: a timer set after that must not be slept through.
        let seen = CHANGED.load(Ordering::Acquire);
        let now = crate::time::monotonic_ns();
        let mut due = Vec::new();
        let mut next = now + 1_000_000_000;
        TIMERS.lock().retain_mut(|t| {
            if t.process.strong_count() == 0 {
                return false;
            }
            if t.deadline <= now {
                due.push(t.process.clone());
                if t.interval == 0 {
                    return false;
                }
                t.deadline = now + t.interval;
            }
            next = next.min(t.deadline);
            true
        });
        for p in due.into_iter().filter_map(|w| w.upgrade()) {
            super::signal::send(&p, super::signo::SIGALRM, super::signal::SigInfo::kernel());
        }
        let _timer = crate::time::wake_at(next);
        WAKE.wait_until(|| {
            CHANGED.load(Ordering::Acquire) != seen || crate::time::monotonic_ns() >= next
        });
    }
}

// ------------------------------------------------------ POSIX timers

/// `sigev_notify` values.
const SIGEV_SIGNAL: i32 = 0;
const SIGEV_NONE: i32 = 1;
const SIGEV_THREAD: i32 = 2;
const SIGEV_THREAD_ID: i32 = 4;

/// `TIMER_ABSTIME`.
const ABSTIME: u32 = 1;

/// A timer, and how its expiry reaches the program.
struct PosixTimer {
    id: u32,
    process: Weak<Process>,
    /// SIGEV_THREAD_ID: the thread; otherwise the process's.
    thread: Option<Weak<Task>>,
    signo: i32,
    sival: u64,
    /// SIGEV_NONE: no signal, only `timer_gettime`.
    silent: bool,
    /// The wall clock rather than the monotonic one.
    realtime: bool,
    /// Next expiry in ns on the timer's clock, if armed.
    deadline: Option<u64>,
    interval: u64,
    /// The overruns of the signal delivered last.
    overruns: u32,
}

static PTIMERS: SpinLock<Vec<PosixTimer>> = SpinLock::new(Vec::new());
static PNEXT_ID: AtomicU32 = AtomicU32::new(1);
static PCHANGED: AtomicU64 = AtomicU64::new(0);
static PWAKE: WaitQueue = WaitQueue::new();
static PTHREAD: Once<()> = Once::new();

fn posix_start() {
    PTHREAD.call_once(|| {
        crate::task::spawn_named("ptimer", posix_run);
    });
}

/// After a suspend: timers on the wall clock may be due.
pub fn after_sleep() {
    posix_wake();
}

fn posix_wake() {
    PCHANGED.fetch_add(1, Ordering::Release);
    PWAKE.wake_all();
}

/// The timer's clock, now.
fn now(realtime: bool) -> u64 {
    if realtime {
        time::realtime_ns()
    } else {
        time::monotonic_ns()
    }
}

/// Whether `timerid` names a timer of the caller's process, and its id.
fn own(timers: &[PosixTimer], id: u32, p: &Arc<Process>) -> Option<()> {
    timers
        .iter()
        .find(|t| t.id == id && t.process.upgrade().is_some_and(|q| Arc::ptr_eq(&q, p)))
        .map(|_| ())
}

/// `timer_create`: a new timer for `p`, as `sigevent` says (None: SIGALRM
/// to the process). Returns the `timer_t`.
pub fn posix_create(thread: &UserThread, clock: u32, event: Option<[u64; 8]>) -> KResult<u64> {
    let realtime = match clock {
        // CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_BOOTTIME.
        0 => true,
        1 | 7 => false,
        _ => return Err(Errno::EINVAL),
    };
    // struct sigevent: sigev_value, sigev_signo, sigev_notify, then the
    // union holding SIGEV_THREAD_ID's thread id.
    let (sival, signo, notify, tid) = match event {
        None => (0, signal::signo::SIGALRM, SIGEV_SIGNAL, 0),
        Some(w) => (
            w[0],
            w[1] as u32 as i32,
            (w[1] >> 32) as u32 as i32,
            w[2] as u32 as i32,
        ),
    };
    let good_signo = (1..=signal::NSIG as i32).contains(&signo);
    let (signo, silent, target) = match notify {
        SIGEV_NONE => (0, true, None),
        // SIGEV_THREAD is the C library's to build (it starts a thread
        // and uses SIGEV_SIGNAL itself); the kernel, as Linux's does,
        // treats the request as a signal.
        SIGEV_SIGNAL | SIGEV_THREAD => {
            if !good_signo {
                return Err(Errno::EINVAL);
            }
            (signo, false, None)
        }
        SIGEV_THREAD_ID => {
            if !good_signo {
                return Err(Errno::EINVAL);
            }
            let t = thread
                .process
                .threads()
                .into_iter()
                .find(|t| t.user().is_some_and(|u| u.ns_tid as i32 == tid))
                .ok_or(Errno::EINVAL)?;
            (signo, false, Some(Arc::downgrade(&t)))
        }
        _ => return Err(Errno::EINVAL),
    };
    let id = PNEXT_ID.fetch_add(1, Ordering::Relaxed);
    let timerid = (id as u64) << 3;
    posix_start();
    let mut timers = PTIMERS.lock();
    timers.retain(|t| t.process.strong_count() > 0);
    timers.push(PosixTimer {
        id,
        process: Arc::downgrade(&thread.process),
        thread: target,
        signo,
        sival,
        silent,
        realtime,
        deadline: None,
        interval: 0,
        overruns: 0,
    });
    drop(timers);
    posix_wake();
    Ok(timerid)
}

/// `timer_settime`: arms `timerid` (a zero `value` disarms it) and returns
/// the old (time left, interval). `ABSTIME` reads `value` on the timer's
/// clock rather than as a delay.
pub fn posix_set(
    p: &Arc<Process>,
    timerid: u64,
    flags: u32,
    value: u64,
    interval: u64,
) -> KResult<(u64, u64)> {
    if timerid & 7 != 0 || timerid >> 3 > u32::MAX as u64 {
        return Err(Errno::EINVAL);
    }
    let id = (timerid >> 3) as u32;
    let mut timers = PTIMERS.lock();
    if own(&timers, id, p).is_none() {
        return Err(Errno::EINVAL);
    }
    let t = timers.iter_mut().find(|t| t.id == id).unwrap();
    let now = now(t.realtime);
    let old = t
        .deadline
        .map_or((0, 0), |d| (d.saturating_sub(now).max(1), t.interval));
    if value == 0 {
        // Disarmed: the interval goes with it, as on Linux.
        t.deadline = None;
        t.interval = 0;
    } else {
        t.interval = interval;
        t.deadline = Some(if flags & ABSTIME != 0 {
            value
        } else {
            now.saturating_add(value)
        });
    }
    drop(timers);
    posix_wake();
    Ok(old)
}

/// `timer_gettime`: (time left, interval).
pub fn posix_get(p: &Arc<Process>, timerid: u64) -> KResult<(u64, u64)> {
    if timerid & 7 != 0 || timerid >> 3 > u32::MAX as u64 {
        return Err(Errno::EINVAL);
    }
    let id = (timerid >> 3) as u32;
    let timers = PTIMERS.lock();
    if own(&timers, id, p).is_none() {
        return Err(Errno::EINVAL);
    }
    let t = timers.iter().find(|t| t.id == id).unwrap();
    let now = now(t.realtime);
    Ok(t.deadline
        .map_or((0, 0), |d| (d.saturating_sub(now).max(1), t.interval)))
}

/// `timer_getoverrun`: the overruns of the signal delivered last.
pub fn posix_overrun(p: &Arc<Process>, timerid: u64) -> KResult<i64> {
    if timerid & 7 != 0 || timerid >> 3 > u32::MAX as u64 {
        return Err(Errno::EINVAL);
    }
    let id = (timerid >> 3) as u32;
    let timers = PTIMERS.lock();
    if own(&timers, id, p).is_none() {
        return Err(Errno::EINVAL);
    }
    Ok(timers.iter().find(|t| t.id == id).unwrap().overruns as i64)
}

/// `timer_delete`: the timer goes; a signal already pending stays.
pub fn posix_delete(p: &Arc<Process>, timerid: u64) -> KResult<()> {
    if timerid & 7 != 0 || timerid >> 3 > u32::MAX as u64 {
        return Err(Errno::EINVAL);
    }
    let id = (timerid >> 3) as u32;
    let mut timers = PTIMERS.lock();
    if own(&timers, id, p).is_none() {
        return Err(Errno::EINVAL);
    }
    timers.retain(|t| t.id != id);
    drop(timers);
    posix_wake();
    Ok(())
}

/// A signal of `p` was taken for delivery: the timer whose expirations it
/// swallows now reports that count.
pub fn posix_delivered(p: &Arc<Process>, sig: i32, info: &SigInfo) {
    const SI_TIMER: i32 = -2;
    if info.code != SI_TIMER {
        return;
    }
    let mut timers = PTIMERS.lock();
    for t in timers.iter_mut() {
        if !t.silent && t.signo == sig && t.process.upgrade().is_some_and(|q| Arc::ptr_eq(&q, p)) {
            t.overruns = (info.a >> 32) as u32;
        }
    }
}

/// One expiry to deliver, gathered under the timer table's lock and sent
/// after it.
struct Due {
    process: Weak<Process>,
    thread: Option<Arc<Task>>,
    signo: i32,
    sival: u64,
    id: u32,
}

/// The timer thread: sleeps until the earliest armed timer expires, then
/// counts its expirations and sends what it has to.
fn posix_run() {
    loop {
        // Before looking: a program often sets its timer again as soon as
        // the signal arrives, while the rest of this round still runs.
        let seen = PCHANGED.load(Ordering::Acquire);
        let mono = time::monotonic_ns();
        let mut due: Vec<Due> = Vec::new();
        let mut next: Option<u64> = None;
        {
            let mut timers = PTIMERS.lock();
            timers.retain(|t| t.process.strong_count() > 0);
            for t in timers.iter_mut() {
                let Some(d) = t.deadline else {
                    continue;
                };
                let clock_now = now(t.realtime);
                if d <= clock_now {
                    if !t.silent {
                        let target = t.thread.as_ref().and_then(|w| w.upgrade());
                        // SIGEV_THREAD_ID to a thread that is gone: the
                        // expiry is lost, as on Linux.
                        if t.thread.is_none() || target.is_some() {
                            due.push(Due {
                                process: t.process.clone(),
                                thread: target,
                                signo: t.signo,
                                sival: t.sival,
                                id: t.id,
                            });
                        }
                    }
                    t.deadline = match t.interval {
                        0 => None,
                        interval => {
                            // The next interval after now, not one per
                            // lost interval: a late wake-up counts as
                            // overruns.
                            let late = (clock_now - d) / interval + 1;
                            Some(d.saturating_add(interval.saturating_mul(late)))
                        }
                    };
                }
                if let Some(d) = t.deadline {
                    let at = if t.realtime {
                        d.saturating_sub(time::realtime_ns()).saturating_add(mono)
                    } else {
                        d
                    };
                    next = Some(next.map_or(at, |e: u64| e.min(at)));
                }
            }
        }
        for Due {
            process,
            thread,
            signo,
            sival,
            id,
        } in due
        {
            let Some(p) = process.upgrade() else {
                continue;
            };
            let info = SigInfo::timer(id, sival);
            match thread {
                Some(t) => {
                    if !t.user().is_some_and(|u| u.sig.q.bump_overrun(signo)) {
                        signal::send_thread(&t, signo, info);
                    }
                }
                None => {
                    if !p.shared_sig.bump_overrun(signo) {
                        signal::send(&p, signo, info);
                    }
                }
            }
        }
        let _timer = next.map(time::wake_at);
        PWAKE.wait_until(|| {
            PCHANGED.load(Ordering::Acquire) != seen
                || next.is_some_and(|d| time::monotonic_ns() >= d)
        });
    }
}
