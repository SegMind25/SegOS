//! Wait queues: threads sleep here until another thread wakes them.
//!
//! A sleeping thread can also be woken by [`super::kick`] (a signal, a
//! timer): it then re-checks its condition, and removes itself from the
//! queue before deciding what to do, so no stale entry is ever left
//! behind to swallow another thread's wake-up.

use super::{State, Task, sched};
use crate::abi::{Errno, KResult};
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{Ordering, fence};

pub struct WaitQueue {
    /// Who sleeps, and the keys (bits) that wake it.
    waiters: SpinLock<VecDeque<(Arc<Task>, u64)>>,
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            waiters: SpinLock::new(VecDeque::new()),
        }
    }

    /// Sleeps until `cond` is true. `cond` is checked under the queue lock,
    /// and wakers take the same lock, so a wake-up cannot be lost between
    /// the check and going to sleep.
    pub fn wait_until(&self, mut cond: impl FnMut() -> bool) {
        let _ = self.wait(&mut cond, false, u64::MAX);
    }

    /// Like [`wait_until`](Self::wait_until), but a signal for the calling
    /// thread ends the wait with `ERESTARTSYS` (the system call is then
    /// restarted or fails with `EINTR`, see `proc::signal`).
    pub fn wait_interruptible(&self, mut cond: impl FnMut() -> bool) -> KResult<()> {
        self.wait(&mut cond, true, u64::MAX)
    }

    /// Like [`wait_interruptible`](Self::wait_interruptible), woken by
    /// [`wake_keys`](Self::wake_keys) only for a key in `keys`.
    pub fn wait_keys(&self, keys: u64, mut cond: impl FnMut() -> bool) -> KResult<()> {
        self.wait(&mut cond, true, keys)
    }

    fn wait(&self, cond: &mut dyn FnMut() -> bool, interruptible: bool, keys: u64) -> KResult<()> {
        let me = sched::current();
        loop {
            let mut q = self.waiters.lock();
            // Blocked *before* looking at the condition: a waker or kick
            // that comes after the check then finds us Blocked and wakes
            // us. The fence pairs with the one in signal sending.
            me.set_state(State::Blocked);
            fence(Ordering::SeqCst);
            let result = if cond() {
                Some(Ok(()))
            } else if interruptible && crate::proc::signal::pending() {
                Some(Err(Errno::ERESTARTSYS))
            } else if interruptible && limit_passed(&me) {
                Some(Err(Errno::EAGAIN))
            } else {
                None
            };
            if let Some(r) = result {
                if !me.cas_state(State::Blocked, State::Running) {
                    // Kicked meanwhile: we are on the run queue already;
                    // let the scheduler take us off it.
                    drop(q);
                    sched::schedule();
                }
                return r;
            }
            q.push_back((me.clone(), keys));
            drop(q);
            sched::schedule();
            self.forget(&me);
        }
    }

    /// Removes `me` if a kick (not a wake) ended the sleep.
    fn forget(&self, me: &Arc<Task>) {
        self.waiters.lock().retain(|(t, _)| !Arc::ptr_eq(t, me));
    }

    pub fn wake_one(&self) {
        let mut q = self.waiters.lock();
        while let Some((t, _)) = q.pop_front() {
            if wake(t) {
                return;
            }
        }
    }

    pub fn wake_all(&self) {
        let mut q = self.waiters.lock();
        while let Some((t, _)) = q.pop_front() {
            wake(t);
        }
    }

    /// Wakes the threads that wait for one of `keys`.
    pub fn wake_keys(&self, keys: u64) {
        self.waiters.lock().retain(|(t, k)| {
            if k & keys != 0 {
                wake(t.clone());
            }
            k & keys == 0
        });
    }
}

fn wake(t: Arc<Task>) -> bool {
    if t.cas_state(State::Blocked, State::Ready) {
        sched::make_ready(t);
        true
    } else {
        false
    }
}

fn limit_passed(me: &Task) -> bool {
    let limit = me.wait_limit.load(Ordering::Relaxed);
    limit != 0 && crate::time::monotonic_ns() >= limit
}

/// Runs `f`, whose interruptible waits end with EAGAIN `ns` from now
/// (0: they have no limit). As on Linux, a signal then gives EINTR and
/// the call is not restarted, or the time would start anew.
pub fn with_limit<T>(ns: u64, f: impl FnOnce() -> KResult<T>) -> KResult<T> {
    if ns == 0 {
        return f();
    }
    let me = sched::current();
    let limit = crate::time::monotonic_ns().saturating_add(ns);
    me.wait_limit.store(limit, Ordering::Relaxed);
    let timer = crate::time::wake_at(limit);
    let r = f();
    drop(timer);
    me.wait_limit.store(0, Ordering::Relaxed);
    match r {
        Err(Errno::ERESTARTSYS) => Err(Errno::EINTR),
        r => r,
    }
}

/// Makes a blocked task runnable without going through its wait queue: it
/// wakes, re-checks why it slept, and sleeps again if nothing changed.
pub fn kick(t: &Arc<Task>) {
    wake(t.clone());
}

/// A one-shot event: `vfork` waits for the child to exec or exit.
#[derive(Default)]
pub struct Completion {
    done: core::sync::atomic::AtomicBool,
    queue: WaitQueue,
}

impl Completion {
    pub fn complete(&self) {
        self.done.store(true, Ordering::Release);
        self.queue.wake_all();
    }

    pub fn wait(&self) {
        self.queue.wait_until(|| self.done.load(Ordering::Acquire));
    }
}
