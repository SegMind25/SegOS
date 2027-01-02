//! The scheduler: round-robin over one shared run queue, preemptive, with
//! real-time (SCHED_FIFO/SCHED_RR) threads ahead of the rest and
//! SCHED_IDLE ones behind.
//!
//! Each CPU runs its current task until it blocks, exits, yields, or the
//! timer interrupt preempts it (every tick, 1/HZ s). A per-CPU idle task
//! runs when the queue is empty. Per-CPU queues with work stealing and
//! priorities come when there is load to measure them with.
//!
//! Switching: `switch_context` saves the callee-saved registers on the old
//! stack, stores its stack pointer, loads the new one and returns into the
//! new task. It hands the previous task to the new side, which marks it
//! off-CPU (`finish_switch`); only then does another CPU pick it.

use super::{State, Task};
use crate::hal::percpu::{self, this_cpu};
use crate::hal::x86;
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The ready tasks, by class: real-time (SCHED_FIFO and SCHED_RR, the
/// highest priority first), normal, and SCHED_IDLE (only when nothing
/// else is ready).
struct Queues {
    rt: VecDeque<Arc<Task>>,
    normal: VecDeque<Arc<Task>>,
    idle: VecDeque<Arc<Task>>,
    /// Real-time picks in a row while normal tasks waited: after 19 the
    /// next pick is a normal task, so real-time threads get at most 95%
    /// of the CPU, as Linux's sched_rt_runtime_us does by default.
    rt_streak: u32,
}

static RUN_QUEUE: SpinLock<Queues> = SpinLock::new(Queues {
    rt: VecDeque::new(),
    normal: VecDeque::new(),
    idle: VecDeque::new(),
    rt_streak: 0,
});

/// How many tasks are in it, to look without taking the lock.
static QUEUED: AtomicUsize = AtomicUsize::new(0);
/// How many CPUs with nothing to do look out for work, awake.
static LOOKING: AtomicUsize = AtomicUsize::new(0);
/// For how long they do, and how short a sleep must have been for it.
const LOOK_NS: u64 = 50_000;
const SHORT_NS: u64 = 200_000;

/// A thread that goes to sleep this soon after it woke another, so many
/// times in a row, will do so again. Once it did not, it must show it some
/// times more: few if the other waited little, many if it waited for a tick.
const SOON_NS: u64 = 50_000;
const SURE: i32 = 2;
const DOUBT: i32 = -4;
const NO_MORE: i32 = -64;

const SCHED_FIFO: u64 = 1;
const SCHED_RR: u64 = 2;
const SCHED_IDLE: u64 = 5;

/// A task's real-time priority (1..=99), 0 for a normal one, or -1 for
/// SCHED_IDLE.
fn rt_priority(t: &Task) -> i32 {
    let Some(u) = t.user() else { return 0 };
    let v = u.sched.load(Ordering::Relaxed);
    match v & 0xff {
        SCHED_FIFO | SCHED_RR => (v >> 32) as i32,
        SCHED_IDLE => -1,
        _ => 0,
    }
}

impl Queues {
    fn push(&mut self, t: Arc<Task>) {
        match rt_priority(&t) {
            p if p > 0 => self.rt.push_back(t),
            0 => self.normal.push_back(t),
            _ => self.idle.push_back(t),
        }
        QUEUED.store(self.len(), Ordering::Relaxed);
    }

    fn pop(&mut self, cur: &Arc<Task>) -> Option<Arc<Task>> {
        let t = self.take(cur);
        QUEUED.store(self.len(), Ordering::Relaxed);
        t
    }

    /// The next task to run on the CPU whose task is `cur`. One woken so
    /// soon that another CPU is still switching away from it is left
    /// alone: waiting for that CPU here would hang both if it had picked
    /// `cur` meanwhile.
    fn take(&mut self, cur: &Arc<Task>) -> Option<Arc<Task>> {
        let free = |t: &Arc<Task>| Arc::ptr_eq(t, cur) || !t.on_cpu.load(Ordering::Acquire);
        let first = |q: &mut VecDeque<Arc<Task>>| q.iter().position(free).and_then(|i| q.remove(i));
        if self.rt_streak < 19 || self.normal.is_empty() {
            // The first of the highest priority (FIFO among equals).
            let (mut best, mut at) = (0, None);
            for (i, t) in self.rt.iter().enumerate() {
                let p = rt_priority(t);
                if p > best && free(t) {
                    (best, at) = (p, Some(i));
                }
            }
            if let Some(at) = at {
                self.rt_streak += 1;
                return self.rt.remove(at);
            }
        }
        self.rt_streak = 0;
        first(&mut self.normal).or_else(|| first(&mut self.idle))
    }

    fn len(&self) -> usize {
        self.rt.len() + self.normal.len() + self.idle.len()
    }
}

core::arch::global_asm!(
    ".section .text",
    // rdi: where to save the old rsp, rsi: new rsp, rdx: previous task
    ".global switch_context",
    "switch_context:",
    "    push rbp",
    "    push rbx",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov [rdi], rsp",
    "    mov rsp, rsi",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop rbx",
    "    pop rbp",
    "    mov rax, rdx",
    "    ret",
    // First run of a user thread: rax holds the previous task; rsp points
    // at the thread's saved user registers (a TrapFrame).
    ".global user_trampoline",
    "user_trampoline:",
    "    mov rdi, rax",
    "    call user_task_start",
    "    jmp trap_return",
    // First run of a new task: rax holds the previous task.
    ".global task_trampoline",
    "task_trampoline:",
    "    mov rdi, rax",
    "    and rsp, -16",
    "    call task_start",
    "    ud2",
);

unsafe extern "C" {
    fn switch_context(save: *mut u64, load: u64, prev: *const ()) -> *const ();
    fn task_trampoline();
    fn user_trampoline();
}

/// The stack of a user thread that has never run: its user registers at
/// the top (where traps from user mode put them), and below them a switch
/// frame returning into `user_trampoline`, which leaves through the trap
/// exit path to user mode.
pub(super) fn initial_user_stack(top: u64, frame: &crate::hal::idt::TrapFrame) -> u64 {
    let frame_at = top - size_of::<crate::hal::idt::TrapFrame>() as u64;
    debug_assert!(frame_at.is_multiple_of(16));
    let rsp = frame_at - 7 * 8;
    unsafe {
        (frame_at as *mut crate::hal::idt::TrapFrame).write(*frame);
        let slots = rsp as *mut u64;
        for i in 0..6 {
            slots.add(i).write(0);
        }
        slots.add(6).write(user_trampoline as *const () as u64);
    }
    rsp
}

#[unsafe(no_mangle)]
extern "C" fn user_task_start(prev: *const Task) {
    finish_switch(prev);
    // A traced fork's child stops before its first instruction.
    crate::proc::ptrace::on_thread_start();
}

/// The stack of a task that has never run: six zeroed callee-saved
/// registers (rbp = 0 ends backtraces) and a return into the trampoline.
pub(super) fn initial_stack(top: u64) -> u64 {
    let rsp = top - 8 * 8;
    unsafe {
        let slots = rsp as *mut u64;
        for i in 0..6 {
            slots.add(i).write(0);
        }
        slots.add(6).write(task_trampoline as *const () as u64);
        slots.add(7).write(0);
    }
    rsp
}

/// Makes the code running on this CPU its idle task. Call once per CPU,
/// interrupts disabled.
pub fn init_cpu() {
    let cpu = this_cpu();
    let idle = Arc::new(Task::boot("idle"));
    idle.last_cpu.store(cpu.index, Ordering::Relaxed);
    cpu.idle.call_once(|| idle.clone());
    unsafe { *cpu.current.get() = Some(idle) };
    if cpu.index == 0 {
        RUN_QUEUE.lock().normal.reserve(64);
    }
}

/// Runs the idle loop forever: sleep until an interrupt, then look for work.
/// With work queued that `schedule` could not take yet, do not sleep.
/// An idle CPU has no tick: `make_ready` wakes it.
pub fn idle_loop() -> ! {
    // While the machine is suspended only the bootstrap CPU's timer runs.
    let mut stopped = false;
    let index = this_cpu().index;
    let mut short = false;
    loop {
        if short && look_out() {
            schedule();
            continue;
        }
        x86::disable_interrupts();
        let asleep = crate::power::asleep();
        if index != 0 && asleep != stopped {
            if asleep {
                crate::hal::apic::stop_timer();
            } else {
                crate::hal::apic::restart_timer();
            }
            stopped = asleep;
        }
        percpu::set_idling(index, true);
        if RUN_QUEUE.lock().len() == 0 {
            if !stopped {
                crate::hal::apic::idle_tick();
            }
            let since = crate::time::boot_ns();
            crate::hal::idle::wait(asleep);
            percpu::set_idling(index, false);
            short = !asleep && crate::time::boot_ns() - since < SHORT_NS;
        } else {
            percpu::set_idling(index, false);
            x86::enable_interrupts();
            core::hint::spin_loop();
        }
        schedule();
    }
}

/// Threads that answer each other leave a CPU idle for some microseconds
/// at a time. To wake it costs more than that, so after a short sleep it
/// looks out for work a little before the next. Whether some came.
fn look_out() -> bool {
    LOOKING.fetch_add(1, Ordering::SeqCst);
    let until = crate::time::boot_ns() + LOOK_NS;
    let found = loop {
        if QUEUED.load(Ordering::Relaxed) != 0 {
            break true;
        }
        if crate::time::boot_ns() >= until {
            break false;
        }
        core::hint::spin_loop();
    };
    // (Work queued for us just now is found by the look before the sleep.)
    LOOKING.fetch_sub(1, Ordering::SeqCst);
    found
}

pub fn spawn(f: impl FnOnce() + Send + 'static) -> Arc<Task> {
    super::spawn_named("kthread", f)
}

pub(super) fn spawn_task(task: Task) -> Arc<Task> {
    let task = Arc::new(task);
    make_ready(task.clone());
    task
}

pub fn current() -> Arc<Task> {
    x86::without_interrupts(|| unsafe {
        (*this_cpu().current.get())
            .clone()
            .expect("scheduler not running on this CPU")
    })
}

/// Calls `f` with the running task, which cannot go away meanwhile: `f` runs
/// on its stack. Cheaper than [`current`], which counts a reference.
pub fn with_current<R>(f: impl FnOnce(&Task) -> R) -> R {
    let me = x86::without_interrupts(|| unsafe {
        let me = (*this_cpu().current.get()).as_ref();
        Arc::as_ptr(me.expect("scheduler not running on this CPU"))
    });
    f(unsafe { &*me })
}

/// The running task is about to end: the one it wakes now can have this CPU.
pub fn ending() {
    with_current(|me| {
        me.woke_at.store(0, Ordering::Relaxed);
        me.hands_over.store(SURE, Ordering::Relaxed);
    });
}

/// The running task, if the scheduler runs on this CPU yet.
pub fn try_current() -> Option<Arc<Task>> {
    x86::without_interrupts(|| unsafe { (*this_cpu().current.get()).clone() })
}

/// Puts a blocked or new task on the run queue, and wakes a CPU for it if
/// one sleeps, unless enough of them look out for work. But when the thread
/// that woke it always sleeps right afterwards, this CPU keeps it: it is
/// free for it sooner than any other.
pub(crate) fn make_ready(task: Arc<Task>) {
    let Some(task) = hand_over(task) else { return };
    let last = task.last_cpu.load(Ordering::Relaxed);
    let queued = {
        let mut q = RUN_QUEUE.lock();
        q.push(task);
        q.len()
    };
    if LOOKING.load(Ordering::SeqCst) < queued {
        percpu::wake_idle(last, queued);
    }
}

/// Keeps `task` for this CPU if the thread that runs here is about to leave
/// it, and nobody else waits; otherwise gives it back. If the thread does
/// not sleep after all, `schedule` or `settle` puts it on the queue.
fn hand_over(task: Arc<Task>) -> Option<Arc<Task>> {
    x86::without_interrupts(|| {
        let cpu = this_cpu();
        let handed = unsafe { &mut *cpu.handed.get() };
        let Some(me) = (unsafe { (*cpu.current.get()).as_ref() }) else {
            return Some(task);
        };
        if cpu.in_interrupt() || Arc::ptr_eq(me, cpu.idle.get().unwrap()) {
            return Some(task);
        }
        if me.woke_at.load(Ordering::Relaxed) == 0 {
            me.woke_at.store(crate::time::boot_ns(), Ordering::Relaxed);
        }
        if me.hands_over.load(Ordering::Relaxed) < SURE
            || handed.is_some()
            || QUEUED.load(Ordering::Relaxed) != 0
            || rt_priority(&task) != 0
        {
            return Some(task);
        }
        *handed = Some(task);
        None
    })
}

/// Learns from what `me`, which woke another (`handed`: and kept it
/// waiting), does now.
fn learn(me: &Task, sleeps: bool, handed: bool) {
    let woke = me.woke_at.swap(0, Ordering::Relaxed);
    if woke == 0 {
        return;
    }
    let took = crate::time::boot_ns() - woke;
    let sure = me.hands_over.load(Ordering::Relaxed);
    let sure = match took < SOON_NS {
        true if sleeps => (sure + 1).min(SURE),
        // (A tick came between: that says nothing.)
        true => return,
        false if handed && took > 20 * SOON_NS => NO_MORE,
        false if handed => DOUBT,
        false => sure.min(0),
    };
    me.hands_over.store(sure, Ordering::Relaxed);
}

/// The end of a system call, interrupts off: a task kept for this CPU too
/// long goes to the others.
#[inline]
pub fn settle() {
    let handed = unsafe { &mut *this_cpu().handed.get() };
    if handed.is_some() {
        give_up(handed);
    }
}

#[cold]
fn give_up(handed: &mut Option<Arc<Task>>) {
    with_current(|me| {
        if crate::time::boot_ns() - me.woke_at.load(Ordering::Relaxed) >= SOON_NS {
            learn(me, false, true);
            handed.take().into_iter().for_each(make_ready);
        }
    });
}

/// Called from the timer interrupt.
pub fn preempt() {
    if unsafe { (*this_cpu().current.get()).is_some() } {
        schedule();
    }
}

/// Gives the CPU to the next ready task (or keeps the current one if
/// nothing else is ready and it can still run).
pub fn schedule() {
    let irq = x86::interrupts_enabled();
    x86::disable_interrupts();
    let cpu = this_cpu();
    let slot = unsafe { &mut *cpu.current.get() };
    let cur = slot.as_ref().expect("scheduler not running on this CPU");
    let idle = cpu.idle.get().unwrap();
    let cur_is_idle = Arc::ptr_eq(cur, idle);
    // The slice the running user thread just finished belongs to it and
    // to its process.
    let now = crate::time::monotonic_ns();
    let ran = now.saturating_sub(cpu.slice_ns.swap(now, Ordering::Relaxed));
    if cur.user().is_some() {
        cpu.user_ns.fetch_add(ran, Ordering::Relaxed);
    } else if !cur_is_idle {
        cpu.kernel_ns.fetch_add(ran, Ordering::Relaxed);
    }
    if let Some(u) = cur.user() {
        u.end_slice(now);
    }

    let handed = unsafe { (*cpu.handed.get()).take() };
    let was_handed = handed.is_some();
    learn(cur, cur.state() != State::Running, was_handed);
    let next = {
        let mut q = RUN_QUEUE.lock();
        if !cur_is_idle && cur.cas_state(State::Running, State::Ready) {
            q.push(cur.clone());
        }
        match handed {
            Some(t) if q.len() == 0 && !t.on_cpu.load(Ordering::Acquire) => t,
            other => {
                other.into_iter().for_each(|t| q.push(t));
                // (A blocked or dead task cannot continue; a woken one is
                // Ready and in the queue.)
                q.pop(cur).unwrap_or_else(|| idle.clone())
            }
        }
    };
    let queued = QUEUED.load(Ordering::Relaxed);
    if was_handed && queued > 0 {
        percpu::wake_idle(cpu.index, queued);
    }

    if Arc::ptr_eq(&next, cur) {
        if !cur_is_idle {
            cur.set_state(State::Running);
        }
        if let Some(u) = cur.user() {
            u.run_start_ns.store(now, Ordering::Relaxed);
        }
        drop(next);
        if irq {
            x86::enable_interrupts();
        }
        return;
    }

    // No other CPU runs it (`pop`) or can pick it now.
    next.on_cpu.store(true, Ordering::Relaxed);
    if !Arc::ptr_eq(&next, idle) {
        next.set_state(State::Running);
    }
    if let Some(u) = next.user() {
        u.run_start_ns.store(now, Ordering::Relaxed);
    }
    next.last_cpu.store(cpu.index, Ordering::Relaxed);
    let next_rsp = unsafe { *next.rsp.get() };

    if cur_is_idle {
        // (It may come from the interrupt that ended the sleep.)
        percpu::set_idling(cpu.index, false);
        crate::hal::apic::busy_tick();
    }
    // Address space, user kernel stack, FS/GS bases, FPU registers.
    crate::proc::switch_hook(cur, &next);
    let prev = slot.replace(next).unwrap();
    let save = prev.rsp.get();
    // No owned Arc may live across the switch: a dead task never comes back
    // to drop it.
    let prev = Arc::into_raw(prev);
    let prev = unsafe { switch_context(save, next_rsp, prev.cast()) }.cast::<Task>();
    finish_switch(prev);
    if irq {
        x86::enable_interrupts();
    }
}

/// First thing on the new side of a switch.
fn finish_switch(prev: *const Task) {
    let prev = unsafe { Arc::from_raw(prev) };
    prev.on_cpu.store(false, Ordering::Release);
    // Dropping the last reference to a dead task frees its stack: safe, we
    // are on another stack now.
}

#[unsafe(no_mangle)]
extern "C" fn task_start(prev: *const Task) -> ! {
    finish_switch(prev);
    let entry = {
        let me = current();
        unsafe { (*me.entry.get()).take() }
    };
    x86::enable_interrupts();
    if let Some(f) = entry {
        f();
    }
    exit()
}

/// Ends the current task.
pub fn exit() -> ! {
    x86::disable_interrupts();
    {
        let me = unsafe { (*this_cpu().current.get()).as_ref().unwrap() };
        me.set_state(State::Dead);
        me.exited.wake_all();
    }
    schedule();
    unreachable!("a dead task was scheduled again");
}

pub fn online_cpus() -> usize {
    percpu::count()
}
