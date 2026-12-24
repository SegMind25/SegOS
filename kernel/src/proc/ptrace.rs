//! `ptrace`: a process (the tracer) stops, inspects and steers threads of
//! other processes (its tracees), as debuggers and `strace` do.
//!
//! A traced thread has a [`Link`] to its tracer. It stops (a
//! *ptrace-stop*) instead of acting on a signal, at system call entry and
//! exit when the tracer asked for that (`PTRACE_SYSCALL`), after one
//! instruction (`PTRACE_SINGLESTEP`, the trap flag), and at the events the
//! tracer's options select (fork, vfork, clone, exec, exit). While it is
//! stopped its registers are the user frame at the top of its kernel
//! stack, its FPU state is saved in its [`UserThread`], and the tracer
//! reads and changes both, and its memory. The tracer learns about stops
//! from `wait4` (with or without WUNTRACED, as on Linux) and SIGCHLD.
//!
//! Tracers are processes here (Linux ties a tracee to one thread of the
//! tracer; any thread of it may then use the tracee).

use super::signal::{self, SigInfo, signo};
use super::{Process, UserThread};
use crate::abi::{Errno, KResult};
use crate::hal::fpu;
use crate::hal::idt::TrapFrame;
use crate::sync::SpinLock;
use crate::task::Task;
use crate::task::wait::WaitQueue;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Requests (`linux/ptrace.h`).
pub mod req {
    pub const TRACEME: i64 = 0;
    pub const PEEKTEXT: i64 = 1;
    pub const PEEKDATA: i64 = 2;
    pub const PEEKUSER: i64 = 3;
    pub const POKETEXT: i64 = 4;
    pub const POKEDATA: i64 = 5;
    pub const POKEUSER: i64 = 6;
    pub const CONT: i64 = 7;
    pub const KILL: i64 = 8;
    pub const SINGLESTEP: i64 = 9;
    pub const GETREGS: i64 = 12;
    pub const SETREGS: i64 = 13;
    pub const GETFPREGS: i64 = 14;
    pub const SETFPREGS: i64 = 15;
    pub const ATTACH: i64 = 16;
    pub const DETACH: i64 = 17;
    pub const SYSCALL: i64 = 24;
    pub const SETOPTIONS: i64 = 0x4200;
    pub const GETEVENTMSG: i64 = 0x4201;
    pub const GETSIGINFO: i64 = 0x4202;
    pub const SETSIGINFO: i64 = 0x4203;
    pub const GETREGSET: i64 = 0x4204;
    pub const SETREGSET: i64 = 0x4205;
    pub const SEIZE: i64 = 0x4206;
    pub const INTERRUPT: i64 = 0x4207;
    pub const LISTEN: i64 = 0x4208;
    pub const GETSIGMASK: i64 = 0x420a;
    pub const SETSIGMASK: i64 = 0x420b;
    pub const GET_SYSCALL_INFO: i64 = 0x420e;
}

pub const O_TRACESYSGOOD: u32 = 1;
pub const O_TRACEFORK: u32 = 2;
pub const O_TRACEVFORK: u32 = 4;
pub const O_TRACECLONE: u32 = 8;
pub const O_TRACEEXEC: u32 = 0x10;
pub const O_TRACEVFORKDONE: u32 = 0x20;
pub const O_TRACEEXIT: u32 = 0x40;
pub const O_TRACESECCOMP: u32 = 0x80;
pub const O_EXITKILL: u32 = 0x10_0000;
pub const O_SUSPEND_SECCOMP: u32 = 0x20_0000;
const O_MASK: u32 = 0xff | O_EXITKILL | O_SUSPEND_SECCOMP;

pub const EVENT_FORK: i32 = 1;
pub const EVENT_VFORK: i32 = 2;
pub const EVENT_CLONE: i32 = 3;
pub const EVENT_EXEC: i32 = 4;
pub const EVENT_VFORK_DONE: i32 = 5;
pub const EVENT_EXIT: i32 = 6;
pub const EVENT_STOP: i32 = 128;

/// The trap flag: one instruction, then a debug exception.
const TF: u64 = 0x100;
/// RFLAGS bits a tracer may change (Linux's FLAG_MASK).
const FLAG_MASK: u64 = 0x0004_0dd5 | 0x4000;

/// What kind of stop a thread is in (`PTRACE_GET_SYSCALL_INFO`, LISTEN).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Signal,
    Group,
    SyscallEntry,
    SyscallExit,
    Event,
}

#[derive(Clone, Copy)]
struct Stop {
    status: i32,
    reported: bool,
    kind: Kind,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Resume {
    #[default]
    Cont,
    Syscall,
    Step,
}

#[derive(Default)]
struct State {
    stop: Option<Stop>,
    resume: Resume,
    /// The signal the tracer passes on when it resumes (0: none).
    sig: i32,
    /// PTRACE_GETEVENTMSG.
    msg: u64,
    /// The signal of the current signal-delivery-stop.
    info: Option<(i32, SigInfo)>,
    /// The thread exited; the status, until the tracer's wait sees it.
    exited: Option<i32>,
    /// The tracer let go (detach, or it exited).
    detached: bool,
    /// The trap flag was set for PTRACE_SINGLESTEP.
    stepping: bool,
    /// LISTEN: stays stopped, but a new event may be reported.
    listening: bool,
}

/// The tie between a traced thread and its tracer.
pub struct Link {
    pub tracer: Weak<Process>,
    /// The tracee's tid (kernel numbering).
    pub tid: u32,
    thread: Weak<Task>,
    pub seized: bool,
    pub options: AtomicU32,
    /// A stop is wanted as soon as the thread can take one (a new child
    /// of a traced fork, or PTRACE_INTERRUPT).
    pub interrupt: AtomicBool,
    /// The first stop of an attached thread is SIGSTOP's (or, seized,
    /// PTRACE_EVENT_STOP's).
    start_sig: AtomicU32,
    st: SpinLock<State>,
    wake: WaitQueue,
}

impl Link {
    fn new(tracer: &Arc<Process>, task: &Arc<Task>, seized: bool, options: u32) -> Arc<Link> {
        Arc::new(Link {
            tracer: Arc::downgrade(tracer),
            tid: task.user().map_or(0, |u| u.tid),
            thread: Arc::downgrade(task),
            seized,
            options: AtomicU32::new(options),
            interrupt: AtomicBool::new(false),
            start_sig: AtomicU32::new(0),
            st: SpinLock::new(State::default()),
            wake: WaitQueue::new(),
        })
    }

    fn opt(&self, o: u32) -> bool {
        self.options.load(Ordering::Relaxed) & o != 0
    }
}

/// The user frame of a thread (the top of its kernel stack: where both
/// the system call entry and traps from user mode put the registers).
fn frame_of(task: &Task) -> *mut TrapFrame {
    (task.kernel_stack_top() - size_of::<TrapFrame>() as u64) as *mut TrapFrame
}

/// `/proc/<pid>/task/<tid>/syscall`, as Linux writes it: the system
/// call a thread is in, its six arguments, stack pointer and
/// instruction pointer; `-1 sp pc` outside one, `running` for the
/// thread that reads it.
pub fn syscall_line(t: &Task, u: &UserThread) -> alloc::string::String {
    if crate::task::try_current().is_some_and(|c| core::ptr::eq(&*c, t)) {
        return alloc::string::String::from("running\n");
    }
    let f = unsafe { &*frame_of(t) };
    let nr = u.orig_rax.load(Ordering::Relaxed);
    if nr == u64::MAX {
        return alloc::format!("-1 {:#x} {:#x}\n", f.rsp, f.rip);
    }
    alloc::format!(
        "{nr} {:#x} {:#x} {:#x} {:#x} {:#x} {:#x} {:#x} {:#x}\n",
        f.rdi,
        f.rsi,
        f.rdx,
        f.r10,
        f.r8,
        f.r9,
        f.rsp,
        f.rip
    )
}

pub fn link(u: &UserThread) -> Option<Arc<Link>> {
    u.ptrace.lock().clone()
}

/// The tracer's pid, as `/proc/<pid>/status` shows it (0: none).
pub fn tracer_pid(u: &UserThread) -> u32 {
    link(u)
        .and_then(|l| l.tracer.upgrade())
        .map_or(0, |t| t.pid)
}

/// Whether the current thread has a stop to take before it returns to
/// user mode (a pending PTRACE_INTERRUPT): makes blocking waits end.
pub fn interrupt_pending(u: &UserThread) -> bool {
    u.ptrace
        .lock()
        .as_ref()
        .is_some_and(|l| l.interrupt.load(Ordering::Relaxed))
}

fn attach(tracer: &Arc<Process>, task: &Arc<Task>, l: Arc<Link>) {
    if let Some(u) = task.user() {
        *u.ptrace.lock() = Some(l.clone());
    }
    tracer.tracees.lock().push(l);
}

/// Unties `u` from its tracer (detach, or the tracer went away): it runs
/// on if it was stopped, without the trap flag.
fn untie(task: &Arc<Task>, l: &Arc<Link>, sig: i32) {
    if let Some(u) = task.user() {
        let mut p = u.ptrace.lock();
        if p.as_ref().is_some_and(|x| Arc::ptr_eq(x, l)) {
            *p = None;
        }
    }
    {
        let mut st = l.st.lock();
        st.detached = true;
        st.stop = None;
        st.resume = Resume::Cont;
        st.sig = sig;
    }
    l.wake.wake_all();
    crate::task::kick(task);
}

fn notify(tracer: &Arc<Process>, u: &UserThread, status: i32) {
    tracer.child_events.fetch_add(1, Ordering::Release);
    tracer.child_wait.wake_all();
    // CLD_TRAPPED, whatever SA_NOCLDSTOP says (Linux's ptrace_stop).
    let mut info = SigInfo::child_stopped(&u.process, (status >> 8) & 0x7f);
    info.code = 4;
    info.a = tracer.pid_ns.nr(u.tid) as u64;
    signal::send(tracer, signo::SIGCHLD, info);
}

/// Puts the current thread into a ptrace-stop with wait status `status`
/// until the tracer resumes it (or SIGKILL). Returns the signal the
/// tracer passed on (0: none).
fn stop(u: &UserThread, status: i32, kind: Kind) -> i32 {
    let Some(l) = link(u) else {
        return 0;
    };
    let Some(tracer) = l.tracer.upgrade() else {
        return 0;
    };
    if signal::kill_pending() {
        return 0;
    }
    {
        let mut st = l.st.lock();
        if st.detached {
            return 0;
        }
        st.stop = Some(Stop {
            status,
            reported: false,
            kind,
        });
        st.sig = 0;
        st.listening = false;
    }
    notify(&tracer, u, status);
    l.wake.wait_until(|| {
        let st = l.st.lock();
        st.stop.is_none() || st.detached
    } || signal::kill_pending());
    let task = crate::task::current();
    let frame = unsafe { &mut *frame_of(&task) };
    let mut st = l.st.lock();
    st.stop = None;
    // The trap flag follows how the tracer resumed.
    if st.resume == Resume::Step && !st.detached {
        frame.rflags |= TF;
        st.stepping = true;
    } else if st.stepping {
        frame.rflags &= !TF;
        st.stepping = false;
    }
    if signal::kill_pending() {
        return 0;
    }
    st.sig
}

/// A stop for event `event` (a PTRACE_O_TRACE* option the tracer set),
/// with `msg` for PTRACE_GETEVENTMSG.
fn event(u: &UserThread, l: &Link, event: i32, msg: u64) {
    l.st.lock().msg = msg;
    let sig = stop(u, ((signo::SIGTRAP | event << 8) << 8) | 0x7f, Kind::Event);
    if sig != 0 {
        signal::send_thread(&crate::task::current(), sig, SigInfo::kernel());
    }
}

/// Before returning to user mode, for the first time or after a signal
/// check: a stop the tracer asked for (a new traced thread's first stop,
/// PTRACE_INTERRUPT).
pub fn take_interrupt(u: &UserThread) {
    let Some(l) = link(u) else {
        return;
    };
    if !l.interrupt.swap(false, Ordering::Relaxed) {
        return;
    }
    let sig = match l.start_sig.swap(0, Ordering::Relaxed) {
        0 => signo::SIGTRAP,
        s => s as i32,
    };
    let status = if l.seized {
        ((sig | EVENT_STOP << 8) << 8) | 0x7f
    } else {
        (sig << 8) | 0x7f
    };
    let kind = if sig == signo::SIGTRAP {
        Kind::Event
    } else {
        Kind::Group
    };
    let pass = stop(u, status, kind);
    if pass != 0 {
        signal::send_thread(&crate::task::current(), pass, SigInfo::kernel());
    }
}

/// A new user thread is about to run for the first time.
pub fn on_thread_start() {
    let task = crate::task::current();
    if let Some(u) = task.user()
        && u.ptrace.lock().is_some()
    {
        crate::hal::x86::enable_interrupts();
        take_interrupt(u);
        crate::hal::x86::disable_interrupts();
    }
}

/// Signal-delivery-stop: the current thread is about to act on `sig`.
/// Returns the signal to act on instead (None: none at all).
pub fn signal_stop(u: &UserThread, sig: i32, info: SigInfo) -> Option<(i32, SigInfo)> {
    let Some(l) = link(u) else {
        return Some((sig, info));
    };
    if sig == signo::SIGKILL {
        return Some((sig, info));
    }
    l.st.lock().info = Some((sig, info));
    let pass = stop(u, (sig << 8) | 0x7f, Kind::Signal);
    let stored = l.st.lock().info.take();
    match pass {
        0 => None,
        s if s == sig => Some((s, stored.map_or(info, |(_, i)| i))),
        s => Some((s, SigInfo::user(l.tracer.upgrade().map_or(0, |t| t.pid)))),
    }
}

/// A stop signal's default action in a traced thread: a group-stop is a
/// ptrace-stop the tracer ends.
pub fn group_stop(u: &UserThread, sig: i32) -> bool {
    let Some(l) = link(u) else {
        return false;
    };
    let status = if l.seized {
        ((sig | EVENT_STOP << 8) << 8) | 0x7f
    } else {
        (sig << 8) | 0x7f
    };
    stop(u, status, Kind::Group);
    true
}

/// Whether the current thread stops at system calls.
pub fn syscall_traced(u: &UserThread) -> bool {
    u.ptrace
        .lock()
        .as_ref()
        .is_some_and(|l| l.st.lock().resume == Resume::Syscall)
}

/// Syscall-entry or -exit stop.
pub fn syscall_stop(u: &UserThread, entry: bool) {
    let Some(l) = link(u) else {
        return;
    };
    let good = if l.opt(O_TRACESYSGOOD) { 0x80 } else { 0 };
    let kind = if entry {
        Kind::SyscallEntry
    } else {
        Kind::SyscallExit
    };
    let sig = stop(u, ((signo::SIGTRAP | good) << 8) | 0x7f, kind);
    if sig != 0 {
        signal::send_thread(&crate::task::current(), sig, SigInfo::kernel());
    }
}

/// After a successful `execve`: PTRACE_EVENT_EXEC, or (traced the old
/// way) SIGTRAP. `old_tid` is the tid the caller had (in the tracer's
/// namespace, for the event message).
pub fn on_exec(u: &UserThread, old_tid: u32) {
    let Some(l) = link(u) else {
        return;
    };
    if l.opt(O_TRACEEXEC) {
        let msg = l.tracer.upgrade().map_or(old_tid, |t| t.pid_ns.nr(old_tid));
        event(u, &l, EVENT_EXEC, msg as u64);
    } else if !l.seized {
        signal::send_thread(&crate::task::current(), signo::SIGTRAP, SigInfo::kernel());
    }
}

/// The event a `clone` in a traced thread reports: its link, the event and
/// the event message.
pub type CloneEvent = (Arc<Link>, i32, u64);

/// `clone` made `child` (a thread or process), which has not run yet:
/// traced along if the tracer's options say so, starting with a stop. It
/// must be tied before it can run, or it may exit first and the tracer
/// wait for its stop for ever. Returns the event for [`on_clone`].
pub fn trace_child(
    u: &UserThread,
    child: &Arc<Task>,
    flags: u64,
    thread: bool,
) -> Option<CloneEvent> {
    use super::clone_flags::*;
    const CLONE_UNTRACED: u64 = 0x0080_0000;
    let l = link(u)?;
    let tracer = l.tracer.upgrade()?;
    let exit_sig = (flags & 0xff) as i32;
    let (ev, opt) = if flags & CLONE_VFORK != 0 {
        (EVENT_VFORK, O_TRACEVFORK)
    } else if !thread && exit_sig == signo::SIGCHLD {
        (EVENT_FORK, O_TRACEFORK)
    } else {
        (EVENT_CLONE, O_TRACECLONE)
    };
    if flags & CLONE_UNTRACED != 0 || !l.opt(opt) {
        return None;
    }
    let nl = Link::new(&tracer, child, l.seized, l.options.load(Ordering::Relaxed));
    // Seized, the stop is PTRACE_EVENT_STOP's, with SIGTRAP: strace takes
    // SIGSTOP for a group-stop, and leaves the child in it.
    if !l.seized {
        nl.start_sig.store(signo::SIGSTOP as u32, Ordering::Relaxed);
    }
    nl.interrupt.store(true, Ordering::Relaxed);
    attach(&tracer, child, nl);
    let msg = child.user().map_or(0, |c| tracer.pid_ns.nr(c.tid));
    Some((l, ev, msg as u64))
}

/// After the child of a `clone` was started: PTRACE_EVENT_FORK, VFORK or
/// CLONE in the caller.
pub fn on_clone(u: &UserThread, traced: Option<CloneEvent>) {
    if let Some((l, ev, msg)) = traced {
        event(u, &l, ev, msg);
    }
}

/// After a vfork child let its parent go.
pub fn on_vfork_done(u: &UserThread, child_tid: u32) {
    if let Some(l) = link(u)
        && l.opt(O_TRACEVFORKDONE)
    {
        let msg = l
            .tracer
            .upgrade()
            .map_or(child_tid, |t| t.pid_ns.nr(child_tid));
        event(u, &l, EVENT_VFORK_DONE, msg as u64);
    }
}

/// The current thread is exiting with `status`: PTRACE_EVENT_EXIT first
/// if asked for. Called before anything is torn down.
pub fn on_exit_start(u: &UserThread, status: i32) {
    if let Some(l) = link(u)
        && l.opt(O_TRACEEXIT)
    {
        event(u, &l, EVENT_EXIT, status as u32 as u64);
    }
}

/// The current thread has exited with wait status `status`. The tracer
/// learns of it from `wait4`, unless it is the parent and this is the
/// process's leader (the parent sees the zombie anyway).
pub fn on_exit(u: &UserThread, status: i32, leader_of_last: bool) {
    let Some(l) = u.ptrace.lock().take() else {
        return;
    };
    let Some(tracer) = l.tracer.upgrade() else {
        return;
    };
    let parent = u.process.ppid.load(Ordering::Relaxed) == tracer.pid;
    if parent && leader_of_last {
        tracer.tracees.lock().retain(|x| !Arc::ptr_eq(x, &l));
        return;
    }
    {
        let mut st = l.st.lock();
        st.stop = None;
        st.exited = Some(status);
    }
    tracer.child_events.fetch_add(1, Ordering::Release);
    tracer.child_wait.wake_all();
}

/// The tracer is exiting: its tracees run on (or die, with
/// PTRACE_O_EXITKILL).
pub fn tracer_exit(p: &Process) {
    let tracees = core::mem::take(&mut *p.tracees.lock());
    for l in tracees {
        if let Some(t) = l.thread.upgrade() {
            if l.opt(O_EXITKILL)
                && let Some(u) = t.user()
            {
                signal::send(&u.process, signo::SIGKILL, SigInfo::kernel());
            }
            untie(&t, &l, 0);
        }
    }
}

/// SIGKILL was sent to a traced thread: it leaves its stop.
pub fn kick(u: &UserThread) {
    if let Some(l) = link(u) {
        l.wake.wake_all();
    }
}

/// For `wait4` in tracer `me`: a stop or exit of a tracee matching
/// `matches` (by tid and process, None once its task is gone) not yet
/// reported. Returns (tid in the
/// caller's namespace, wait status), or whether any tracee matched. With
/// `peek` it can be waited for again.
pub fn wait_tracees(
    me: &Process,
    matches: &dyn Fn(u32, Option<&Process>) -> bool,
    peek: bool,
) -> Result<(u32, i32), bool> {
    let mut found = false;
    let mut list = me.tracees.lock();
    let mut gone = None;
    let mut out = None;
    for (i, l) in list.iter().enumerate() {
        let Some(t) = l.thread.upgrade() else {
            continue;
        };
        let Some(u) = t.user() else {
            continue;
        };
        if !matches(l.tid, Some(&u.process)) {
            continue;
        }
        found = true;
        let mut st = l.st.lock();
        if let Some(status) = st.exited {
            gone = (!peek).then_some(i);
            out = Some((me.pid_ns.nr(l.tid), status));
            break;
        }
        if let Some(s) = st.stop.as_mut()
            && !s.reported
        {
            s.reported = !peek;
            out = Some((me.pid_ns.nr(l.tid), s.status));
            break;
        }
    }
    // Exited tracees whose task is gone still report.
    if out.is_none() {
        for (i, l) in list.iter().enumerate() {
            if l.thread.strong_count() != 0 || !matches(l.tid, None) {
                continue;
            }
            let st = l.st.lock();
            if let Some(status) = st.exited {
                found = true;
                gone = (!peek).then_some(i);
                out = Some((me.pid_ns.nr(l.tid), status));
                break;
            }
        }
    }
    if let Some(i) = gone {
        list.remove(i);
    }
    out.ok_or(found)
}

/// user_regs_struct, in order.
const NREGS: usize = 27;

/// Gives a tracee x87 and SSE registers; the others stay.
fn set_legacy(u: &UserThread, new: &[u8]) {
    u.set_fpu_state(&u.fpu_state().with_legacy(new));
}

fn get_regs(t: &Task, u: &UserThread) -> [u64; NREGS] {
    let f = unsafe { &*frame_of(t) };
    [
        f.r15,
        f.r14,
        f.r13,
        f.r12,
        f.rbp,
        f.rbx,
        f.r11,
        f.r10,
        f.r9,
        f.r8,
        f.rax,
        f.rcx,
        f.rdx,
        f.rsi,
        f.rdi,
        u.orig_rax.load(Ordering::Relaxed),
        f.rip,
        f.cs,
        f.rflags,
        f.rsp,
        f.ss,
        u.fs_base.load(Ordering::Relaxed),
        u.gs_base.load(Ordering::Relaxed),
        0,
        0,
        0,
        0,
    ]
}

fn set_reg(t: &Task, u: &UserThread, i: usize, v: u64) -> KResult<()> {
    let f = unsafe { &mut *frame_of(t) };
    match i {
        0 => f.r15 = v,
        1 => f.r14 = v,
        2 => f.r13 = v,
        3 => f.r12 = v,
        4 => f.rbp = v,
        5 => f.rbx = v,
        6 => f.r11 = v,
        7 => f.r10 = v,
        8 => f.r9 = v,
        9 => f.r8 = v,
        10 => f.rax = v,
        11 => f.rcx = v,
        12 => f.rdx = v,
        13 => f.rsi = v,
        14 => f.rdi = v,
        15 => u.orig_rax.store(v, Ordering::Relaxed),
        16 => f.rip = v,
        18 => f.rflags = (f.rflags & !FLAG_MASK) | (v & FLAG_MASK) | 0x202,
        19 => f.rsp = v,
        21 | 22 => {
            if v >= crate::mm::vm::USER_END {
                return Err(Errno::EIO);
            }
            if i == 21 {
                u.fs_base.store(v, Ordering::Relaxed);
            } else {
                u.gs_base.store(v, Ordering::Relaxed);
            }
        }
        // CS, SS and the data segments stay the user ones.
        _ => {}
    }
    Ok(())
}

fn regs_bytes(r: &[u64; NREGS]) -> [u8; NREGS * 8] {
    let mut b = [0u8; NREGS * 8];
    for (i, v) in r.iter().enumerate() {
        b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    b
}

/// Where a 32-bit program's registers (`user_regs_struct` of i386: ebx,
/// ecx, edx, esi, edi, ebp, eax, ds, es, fs, gs, orig_eax, eip, cs, eflags,
/// esp, ss) are among the 64-bit ones.
const REGS32: [usize; 17] = [
    5,
    11,
    12,
    13,
    14,
    4,
    10,
    DATA_SEGMENT,
    DATA_SEGMENT,
    DATA_SEGMENT,
    DATA_SEGMENT,
    15,
    16,
    17,
    18,
    19,
    20,
];
/// One that is always the same.
const DATA_SEGMENT: usize = usize::MAX;

fn regs32_bytes(r: &[u64; NREGS]) -> [u8; REGS32.len() * 4] {
    let mut b = [0u8; REGS32.len() * 4];
    for (b, i) in b.as_chunks_mut::<4>().0.iter_mut().zip(REGS32) {
        let v = if i == DATA_SEGMENT { r[20] } else { r[i] };
        *b = (v as u32).to_le_bytes();
    }
    b
}

fn set_regs_from(t: &Task, u: &UserThread, b: &[u8]) -> KResult<()> {
    for i in 0..NREGS {
        let v = u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        set_reg(t, u, i, v)?;
    }
    Ok(())
}

/// The tracee `pid` (in the caller's namespace) of the calling process,
/// which must be in a ptrace-stop (unless `any`).
fn tracee(me: &Arc<Process>, pid: u32, any: bool) -> KResult<(Arc<Task>, Arc<Link>)> {
    let tid = me.pid_ns.kid(pid).ok_or(Errno::ESRCH)?;
    let l = me
        .tracees
        .lock()
        .iter()
        .find(|l| l.tid == tid && l.st.lock().exited.is_none())
        .cloned()
        .ok_or(Errno::ESRCH)?;
    let t = l.thread.upgrade().ok_or(Errno::ESRCH)?;
    if !any && l.st.lock().stop.is_none() {
        return Err(Errno::ESRCH);
    }
    Ok((t, l))
}

/// Whether `me` may trace process `p` (Linux's ptrace_may_access, with
/// Yama's scope 0): the same real, effective and saved ids, or
/// CAP_SYS_PTRACE over its user namespace.
pub(crate) fn may_trace(me: &UserThread, p: &Process) -> bool {
    const CAP_SYS_PTRACE: u32 = 19;
    let Some(target) = p
        .thread()
        .and_then(|t| t.user().map(|u| u.creds.lock().clone()))
    else {
        return false;
    };
    let c = me.creds.lock().clone();
    let same = [target.uid, target.euid, target.suid]
        .iter()
        .all(|&i| i == c.uid)
        && [target.gid, target.egid, target.sgid]
            .iter()
            .all(|&i| i == c.gid);
    same || super::cred::ns_capable(me, &p.user_ns.lock(), CAP_SYS_PTRACE)
}

/// `ptrace(request, pid, addr, data)` for the calling thread `me`.
pub fn ptrace(me: &UserThread, request: i64, pid: i32, addr: u64, data: u64) -> KResult<u64> {
    let mp = &me.process;
    let mm = me.mm();
    match request {
        req::TRACEME => {
            let parent = super::lookup(mp.ppid.load(Ordering::Relaxed)).ok_or(Errno::EPERM)?;
            let task = crate::task::current();
            if me.ptrace.lock().is_some() {
                return Err(Errno::EPERM);
            }
            let l = Link::new(&parent, &task, false, 0);
            attach(&parent, &task, l);
            return Ok(0);
        }
        req::ATTACH | req::SEIZE => {
            if pid <= 0 {
                return Err(Errno::ESRCH);
            }
            let tid = mp.pid_ns.kid(pid as u32).ok_or(Errno::ESRCH)?;
            let task = super::find_thread(tid).ok_or(Errno::ESRCH)?;
            let u = task.user().ok_or(Errno::ESRCH)?;
            if Arc::ptr_eq(&u.process, mp) || u.ptrace.lock().is_some() {
                return Err(Errno::EPERM);
            }
            if !may_trace(me, &u.process) {
                return Err(Errno::EPERM);
            }
            let seized = request == req::SEIZE;
            let options = if seized {
                if addr != 0 || data as u32 & !O_MASK != 0 {
                    return Err(Errno::EIO);
                }
                data as u32
            } else {
                0
            };
            let l = Link::new(mp, &task, seized, options);
            attach(mp, &task, l);
            if !seized {
                signal::send(&u.process, signo::SIGSTOP, SigInfo::kernel());
            }
            return Ok(0);
        }
        _ => {}
    }
    if pid <= 0 {
        return Err(Errno::ESRCH);
    }
    let pid = pid as u32;
    match request {
        req::KILL => {
            let (t, _) = tracee(mp, pid, true)?;
            if let Some(u) = t.user() {
                signal::send(&u.process, signo::SIGKILL, SigInfo::kernel());
            }
            return Ok(0);
        }
        req::INTERRUPT => {
            let (t, l) = tracee(mp, pid, true)?;
            if !l.seized {
                return Err(Errno::EIO);
            }
            if l.st.lock().stop.is_none() {
                l.interrupt.store(true, Ordering::Relaxed);
                core::sync::atomic::fence(Ordering::SeqCst);
                crate::task::kick(&t);
            }
            return Ok(0);
        }
        _ => {}
    }
    let (t, l) = tracee(mp, pid, false)?;
    let u = t.user().ok_or(Errno::ESRCH)?;
    let tmm = u.try_mm().ok_or(Errno::ESRCH)?;
    match request {
        req::PEEKTEXT | req::PEEKDATA => {
            let mut w = [0u8; 8];
            tmm.copy_from(addr, &mut w).map_err(|_| Errno::EIO)?;
            mm.copy_to(data, &w)?;
            Ok(0)
        }
        req::POKETEXT | req::POKEDATA => {
            tmm.fill(addr, &data.to_le_bytes())
                .map_err(|_| Errno::EIO)?;
            Ok(0)
        }
        req::PEEKUSER => {
            if !addr.is_multiple_of(8) || addr >= USER_SIZE {
                return Err(Errno::EIO);
            }
            let i = (addr / 8) as usize;
            let v = if i < NREGS { get_regs(&t, u)[i] } else { 0 };
            mm.write(data, &v)?;
            Ok(0)
        }
        req::POKEUSER => {
            if !addr.is_multiple_of(8) || addr >= USER_SIZE {
                return Err(Errno::EIO);
            }
            let i = (addr / 8) as usize;
            if i < NREGS {
                set_reg(&t, u, i, data)?;
            }
            // Debug registers (u_debugreg) are accepted and ignored.
            Ok(0)
        }
        req::GETREGS => {
            mm.copy_to(data, &regs_bytes(&get_regs(&t, u)))?;
            Ok(0)
        }
        req::SETREGS => {
            let mut b = [0u8; NREGS * 8];
            mm.copy_from(data, &mut b)?;
            set_regs_from(&t, u, &b)?;
            Ok(0)
        }
        req::GETFPREGS => {
            mm.copy_to(data, &u.fpu_state().bytes()[..fpu::LEGACY])?;
            Ok(0)
        }
        req::SETFPREGS => {
            let mut b = [0u8; 512];
            mm.copy_from(data, &mut b)?;
            set_legacy(u, &b);
            Ok(0)
        }
        req::GETREGSET | req::SETREGSET => {
            const NT_PRSTATUS: u64 = 1;
            const NT_PRFPREG: u64 = 2;
            const NT_X86_XSTATE: u64 = 0x202;
            let base: u64 = mm.read(data)?;
            let len: u64 = mm.read(data + 8)?;
            let set = request == req::SETREGSET;
            let n = match addr {
                // By the size of what it gets a debugger tells a 32-bit
                // program from others.
                NT_PRSTATUS if unsafe { &*frame_of(&t) }.is_32bit() => {
                    let n = (len as usize).min(REGS32.len() * 4);
                    let mut b = regs32_bytes(&get_regs(&t, u));
                    if set {
                        mm.copy_from(base, &mut b[..n])?;
                        for (b, i) in b.as_chunks::<4>().0.iter().zip(REGS32) {
                            if i != DATA_SEGMENT {
                                set_reg(&t, u, i, u32::from_le_bytes(*b) as u64)?;
                            }
                        }
                    } else {
                        mm.copy_to(base, &b[..n])?;
                    }
                    n
                }
                NT_PRSTATUS => {
                    let n = (len as usize).min(NREGS * 8);
                    if set {
                        let mut b = regs_bytes(&get_regs(&t, u));
                        mm.copy_from(base, &mut b[..n])?;
                        set_regs_from(&t, u, &b)?;
                    } else {
                        mm.copy_to(base, &regs_bytes(&get_regs(&t, u))[..n])?;
                    }
                    n
                }
                NT_PRFPREG => {
                    let n = (len as usize).min(512);
                    let mut b = u.fpu_state().bytes()[..fpu::LEGACY].to_vec();
                    if set {
                        mm.copy_from(base, &mut b[..n])?;
                        set_legacy(u, &b);
                    } else {
                        mm.copy_to(base, &b[..n])?;
                    }
                    n
                }
                NT_X86_XSTATE if fpu::parts() != 0 => {
                    let mut b = u.fpu_state().for_debugger();
                    let n = (len as usize).min(b.len());
                    if set {
                        mm.copy_from(base, &mut b[..n])?;
                        u.set_fpu_state(&b);
                    } else {
                        mm.copy_to(base, &b[..n])?;
                    }
                    n
                }
                _ => return Err(Errno::EINVAL),
            };
            mm.write(data + 8, &(n as u64))?;
            Ok(0)
        }
        req::SETOPTIONS => {
            if data as u32 & !O_MASK != 0 || data >> 32 != 0 {
                return Err(Errno::EINVAL);
            }
            l.options.store(data as u32, Ordering::Relaxed);
            Ok(0)
        }
        req::GETEVENTMSG => {
            let msg = l.st.lock().msg;
            mm.write(data, &msg)?;
            Ok(0)
        }
        req::GETSIGINFO => {
            let info = l.st.lock().info;
            let (sig, info) = info.ok_or(Errno::EINVAL)?;
            mm.copy_to(data, &info.to_bytes(sig))?;
            Ok(0)
        }
        req::SETSIGINFO => {
            let mut b = [0u8; 128];
            mm.copy_from(data, &mut b)?;
            let mut st = l.st.lock();
            let Some((sig, _)) = st.info else {
                return Err(Errno::EINVAL);
            };
            let w = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            let q = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            st.info = Some((
                sig,
                SigInfo {
                    errno: w(4),
                    code: w(8),
                    a: q(16),
                    b: q(24),
                },
            ));
            Ok(0)
        }
        req::GETSIGMASK => {
            if addr != 8 {
                return Err(Errno::EINVAL);
            }
            mm.write(data, &u.sig.mask.load(Ordering::Relaxed))?;
            Ok(0)
        }
        req::SETSIGMASK => {
            if addr != 8 {
                return Err(Errno::EINVAL);
            }
            let m: u64 = mm.read(data)?;
            u.sig.set_mask(m & !signal::UNBLOCKABLE);
            Ok(0)
        }
        req::GET_SYSCALL_INFO => {
            let kind = l.st.lock().stop.map(|s| s.kind);
            let r = get_regs(&t, u);
            let mut b = [0u8; 88];
            // A 32-bit program's code runs in another segment (CS).
            let compat = unsafe { &*frame_of(&t) }.is_32bit();
            // AUDIT_ARCH_I386 and AUDIT_ARCH_X86_64.
            let arch: u32 = if compat { 0x4000_0003 } else { 0xc000_003e };
            b[4..8].copy_from_slice(&arch.to_le_bytes());
            b[8..16].copy_from_slice(&r[16].to_le_bytes());
            b[16..24].copy_from_slice(&r[19].to_le_bytes());
            let n = match kind {
                Some(Kind::SyscallEntry) => {
                    b[0] = 1;
                    b[24..32].copy_from_slice(&r[15].to_le_bytes());
                    // rdi, rsi, rdx, r10, r8, r9; ebx, ecx, edx, esi, edi, ebp.
                    let regs = match compat {
                        true => [5usize, 11, 12, 13, 14, 4],
                        false => [14, 13, 12, 7, 9, 8],
                    };
                    for (k, reg) in regs.iter().enumerate() {
                        let v = if compat {
                            r[*reg] as u32 as u64
                        } else {
                            r[*reg]
                        };
                        b[32 + k * 8..40 + k * 8].copy_from_slice(&v.to_le_bytes());
                    }
                    80
                }
                Some(Kind::SyscallExit) => {
                    b[0] = 2;
                    let rv = if compat {
                        r[10] as i32 as i64
                    } else {
                        r[10] as i64
                    };
                    b[24..32].copy_from_slice(&rv.to_le_bytes());
                    b[32] = ((-4095..0).contains(&rv)) as u8;
                    33
                }
                _ => 24,
            };
            let n = n.min(addr as usize);
            mm.copy_to(data, &b[..n])?;
            Ok(n.max(24) as u64)
        }
        req::CONT | req::SYSCALL | req::SINGLESTEP | req::DETACH | req::LISTEN => {
            let sig = data as i32;
            if !(0..=signal::NSIG as i32).contains(&sig) {
                return Err(Errno::EIO);
            }
            if request == req::DETACH {
                mp.tracees.lock().retain(|x| !Arc::ptr_eq(x, &l));
                untie(&t, &l, sig);
                if sig != 0 {
                    signal::send_thread(&t, sig, SigInfo::kernel());
                }
                return Ok(0);
            }
            {
                let mut st = l.st.lock();
                if request == req::LISTEN {
                    if !l.seized {
                        return Err(Errno::EIO);
                    }
                    st.listening = true;
                    return Ok(0);
                }
                st.resume = match request {
                    req::SYSCALL => Resume::Syscall,
                    req::SINGLESTEP => Resume::Step,
                    _ => Resume::Cont,
                };
                st.sig = sig;
                st.stop = None;
            }
            l.wake.wake_all();
            crate::task::kick(&t);
            Ok(0)
        }
        _ => Err(Errno::EIO),
    }
}

/// sizeof(struct user) on x86-64.
const USER_SIZE: u64 = 928;

/// Tracees, for `/proc` and debugging.
pub fn tracee_tids(p: &Process) -> Vec<u32> {
    p.tracees.lock().iter().map(|l| l.tid).collect()
}
