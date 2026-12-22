//! Conformance test: POSIX timers (timer_create, timer_settime,
//! timer_gettime, timer_getoverrun, timer_delete). `cargo xtask test`
//! builds it with rustc, runs it on Linux and on SegOS; both must print
//! timers.expected and exit with 0.
//!
//! The program is all Rust: every system call is made in inline
//! assembly, and the restorer the signal frame returns through is a
//! naked Rust function, so nothing here calls the C library.

use core::arch::{asm, naked_asm};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, Ordering};

const EINVAL: i32 = 22;
const EINTR: i32 = 4;

const SIGALRM: i32 = 14;
const SIGUSR1: i32 = 10;
const SIGUSR2: i32 = 12;
const CLOCK_MONOTONIC: i64 = 1;

/// `sigev_notify` values.
const SIGEV_SIGNAL: i32 = 0;
const SIGEV_NONE: i32 = 1;
const SIGEV_THREAD_ID: i32 = 4;

const SA_SIGINFO: u64 = 4;
const SA_RESTORER: u64 = 0x0400_0000;
const SIG_BLOCK: i64 = 0;
const SIG_SETMASK: i64 = 2;

static ERRNO: AtomicI32 = AtomicI32::new(0);
static FAILURES: AtomicU32 = AtomicU32::new(0);
static GOT_SIG: AtomicI32 = AtomicI32::new(0);
static GOT_CODE: AtomicI32 = AtomicI32::new(0);
static GOT_VAL: AtomicI32 = AtomicI32::new(0);
static GOT_SIVAL: AtomicI64 = AtomicI64::new(0);
static GOT_OVERRUN: AtomicI64 = AtomicI64::new(0);

fn errno() -> i32 {
    ERRNO.load(Ordering::Relaxed)
}

fn got_sig() -> i32 {
    GOT_SIG.load(Ordering::Relaxed)
}

fn got_code() -> i32 {
    GOT_CODE.load(Ordering::Relaxed)
}

fn got_val() -> i32 {
    GOT_VAL.load(Ordering::Relaxed)
}

fn got_sival() -> i64 {
    GOT_SIVAL.load(Ordering::Relaxed)
}

fn got_overrun() -> i64 {
    GOT_OVERRUN.load(Ordering::Relaxed)
}

/// One system call, in assembly: the number in RAX and the arguments
/// in the registers the kernel's ABI names.
fn raw(nr: i64, a: [i64; 6]) -> i64 {
    unsafe {
        let r;
        asm!(
            "syscall",
            inlateout("rax") nr => r,
            in("rdi") a[0],
            in("rsi") a[1],
            in("rdx") a[2],
            in("r10") a[3],
            in("r8") a[4],
            in("r9") a[5],
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack)
        );
        r
    }
}

/// As the C library's `syscall` wrapper: -1 and `errno` on failure.
fn sys(nr: i64, a: [i64; 6]) -> i64 {
    let r = raw(nr, a);
    if (-4095..=-1).contains(&r) {
        ERRNO.store((-r) as i32, Ordering::Relaxed);
        -1
    } else {
        r
    }
}

/// `rt_sigreturn`: what a handler returns to. It must not touch the
/// stack, which still holds the frame the kernel must see.
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    naked_asm!("mov rax, 15", "syscall")
}

/// A signal arrived. With SA_SIGINFO the kernel passes the number, a
/// pointer to its siginfo and one to the context. What a POSIX timer's
/// signal says: `si_code` at 8, `si_overrun` at 20, `si_value` at 24.
extern "C" fn handler(sig: i32, info: *const u8, _ctx: *const u8) {
    let at = |o: usize| unsafe { (info.add(o) as *const i32).read_unaligned() };
    let sival = unsafe { (info.add(24) as *const i64).read_unaligned() };
    GOT_SIG.store(sig, Ordering::Relaxed);
    GOT_CODE.store(at(8), Ordering::Relaxed);
    GOT_OVERRUN.store(at(20) as i64, Ordering::Relaxed);
    GOT_VAL.store(at(24), Ordering::Relaxed);
    GOT_SIVAL.store(sival, Ordering::Relaxed);
}

/// The kernel's `struct sigaction` on x86-64: handler, flags, restorer
/// and an eight-byte mask.
#[repr(C)]
struct SigAction {
    handler: u64,
    flags: u64,
    restorer: u64,
    mask: u64,
}

/// `rt_sigaction`: `sig`'s handler, with siginfo and Rust's restorer.
fn catch(sig: i32) -> i64 {
    let handler: extern "C" fn(i32, *const u8, *const u8) = handler;
    let restorer: unsafe extern "C" fn() = restorer;
    let act = SigAction {
        handler: handler as usize as u64,
        flags: SA_SIGINFO | SA_RESTORER,
        restorer: restorer as usize as u64,
        mask: 0,
    };
    sys(13, [sig as i64, &act as *const SigAction as i64, 0, 8, 0, 0])
}

fn bit(sig: i32) -> u64 {
    1 << (sig - 1)
}

/// `rt_sigprocmask`, with the kernel's eight-byte mask.
fn set_mask(how: i64, set: *const u64, old: *mut u64) -> i64 {
    sys(14, [how, set as i64, old as i64, 8, 0, 0])
}

/// `rt_sigsuspend`: unblocks everything in `set` until a handler runs.
fn sigsuspend(set: &u64) -> i64 {
    sys(130, [set as *const u64 as i64, 8, 0, 0, 0, 0])
}

fn gettid() -> i64 {
    sys(186, [0; 6])
}

fn monotonic() -> [i64; 2] {
    let mut t = [0i64; 2];
    sys(228, [CLOCK_MONOTONIC, &mut t as *mut [i64; 2] as i64, 0, 0, 0, 0]);
    t
}

/// `nanosleep`, restarted when a handler interrupts it.
fn sleep_ms(ms: i64) {
    let mut t = [ms / 1000, (ms % 1000) * 1_000_000];
    loop {
        let mut rem = [0i64; 2];
        let r = raw(35, [&t as *const [i64; 2] as i64, &mut rem as *mut [i64; 2] as i64, 0, 0, 0, 0]);
        if r == 0 || r != -(EINTR as i64) {
            return;
        }
        t = rem;
    }
}

/// `struct sigevent`: sigev_value, sigev_signo, sigev_notify, and the
/// thread id SIGEV_THREAD_ID names, where the ABI puts them.
#[repr(C)]
#[derive(Default)]
struct SigEvent {
    sival: i64,
    signo: i32,
    notify: i32,
    tid: i32,
    _pad: [i32; 10],
}

/// `struct itimerspec`: the interval and the value, (seconds, ns) each.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct It {
    interval_s: i64,
    interval_ns: i64,
    value_s: i64,
    value_ns: i64,
}

/// `timer_create`. The kernel writes its id as its own four-byte
/// `timer_t` — the first timer a process makes gets id 0 — so nothing
/// here can require the id to be non-zero.
fn tcreate(clock: i64, ev: *const SigEvent, t: &mut u64) -> i64 {
    sys(222, [clock, ev as i64, t as *mut u64 as i64, 0, 0, 0])
}

fn tsettime(t: u64, flags: i64, new: &It, old: *mut It) -> i64 {
    sys(223, [t as i64, flags, new as *const It as i64, old as i64, 0, 0])
}

fn tgettime(t: u64, cur: &mut It) -> i64 {
    sys(224, [t as i64, cur as *mut It as i64, 0, 0, 0, 0])
}

fn toverrun(t: u64) -> i64 {
    sys(225, [t as i64, 0, 0, 0, 0, 0])
}

fn tdelete(t: u64) -> i64 {
    sys(226, [t as i64, 0, 0, 0, 0, 0])
}

macro_rules! check {
    ($cond:expr) => {{
        ERRNO.store(0, Ordering::Relaxed);
        if $cond {
            println!("ok   {}", stringify!($cond));
        } else {
            println!(
                "FAIL {} (line {}, errno {})",
                stringify!($cond),
                line!(),
                errno()
            );
            FAILURES.fetch_add(1, Ordering::Relaxed);
        }
    }};
}

fn section(name: &str) {
    println!("# {name}");
}

/// Arms `t` for `ms`, once.
/// Once, in `ms`.
fn after(ms: i64) -> It {
    It {
        value_ns: ms * 1_000_000,
        ..It::default()
    }
}

/// Arms `t` and waits for its signal, which is blocked until the wait: on a
/// busy machine it could come before a `pause()`, which then never ends.
fn fire(t: u64, flags: i64, it: &It) {
    let set = bit(SIGUSR1) | bit(SIGUSR2) | bit(SIGALRM);
    let mut old = 0u64;
    check!(set_mask(SIG_BLOCK, &set, &mut old) == 0);
    check!(tsettime(t, flags, it, null_mut()) == 0);
    check!(sigsuspend(&0) == -1 && errno() == EINTR);
    check!(set_mask(SIG_SETMASK, &old, null_mut()) == 0);
}

fn arm(t: u64, ms: i64) {
    check!(tsettime(t, 0, &after(ms), null_mut()) == 0);
}

fn main() {
    check!(catch(SIGUSR1) == 0);
    check!(catch(SIGUSR2) == 0);
    check!(catch(SIGALRM) == 0);

    let mut t: u64 = 0;
    let mut t2: u64 = 0;
    let mut ev: SigEvent;
    let mut it: It;
    let (mut old, mut cur) = (It::default(), It::default());
    let set: u64;
    let mut oldset = 0u64;

    section("timer_create: no sigevent means SIGALRM");
    check!(tcreate(CLOCK_MONOTONIC, null(), &mut t) == 0);
    check!(tgettime(t, &mut cur) == 0);
    check!(cur.value_s == 0);
    check!(cur.value_ns == 0);
    check!(cur.interval_ns == 0);
    fire(t, 0, &after(20));
    check!(got_sig() == SIGALRM);
    check!(got_code() == -2);
    check!(got_sival() == 0);
    check!(tgettime(t, &mut cur) == 0);
    check!(cur.value_ns == 0);
    check!(tdelete(t) == 0);

    section("timer_create: SIGEV_SIGNAL");
    ev = SigEvent {
        sival: 42,
        signo: SIGUSR1,
        notify: SIGEV_SIGNAL,
        ..Default::default()
    };
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t) == 0);
    fire(t, 0, &after(20));
    check!(got_sig() == SIGUSR1 && got_val() == 42 && got_code() == -2);

    section("overruns while the signal is blocked");
    set = bit(SIGUSR1);
    check!(set_mask(SIG_BLOCK, &set, &mut oldset) == 0);
    it = It {
        interval_ns: 10 * 1_000_000,
        value_ns: 10 * 1_000_000,
        ..It::default()
    };
    check!(tsettime(t, 0, &it, null_mut()) == 0);
    sleep_ms(150);
    // Not delivered yet: no overruns are reported.
    check!(toverrun(t) == 0);
    check!(tgettime(t, &mut cur) == 0);
    check!(cur.value_s > 0 || cur.value_ns > 0);
    check!(cur.interval_ns == 10 * 1_000_000);
    check!(sigsuspend(&0) == -1 && errno() == EINTR);
    check!(got_sig() == SIGUSR1);
    check!(got_overrun() >= 1);
    check!(toverrun(t) == got_overrun());
    // The next signal counts its own overruns.
    check!(set_mask(SIG_BLOCK, &set, null_mut()) == 0);
    sleep_ms(120);
    check!(sigsuspend(&0) == -1 && errno() == EINTR);
    check!(got_sig() == SIGUSR1 && got_overrun() >= 1);
    check!(toverrun(t) == got_overrun());
    check!(set_mask(SIG_SETMASK, &oldset, null_mut()) == 0);

    section("timer_settime: disarming");
    it = It::default();
    check!(tsettime(t, 0, &it, &mut old) == 0);
    check!(old.value_s > 0 || old.value_ns > 0);
    check!(old.interval_ns == 10 * 1_000_000);
    check!(tgettime(t, &mut cur) == 0);
    check!(cur.value_s == 0);
    check!(cur.value_ns == 0);
    GOT_SIG.store(0, Ordering::Relaxed);
    sleep_ms(60);
    check!(got_sig() == 0);

    section("timer_delete");
    check!(tdelete(t) == 0);
    check!(tdelete(t) == -1 && errno() == EINVAL);

    section("SIGEV_NONE: expiry without a signal");
    ev = SigEvent {
        notify: SIGEV_NONE,
        ..Default::default()
    };
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t) == 0);
    arm(t, 20);
    GOT_SIG.store(0, Ordering::Relaxed);
    sleep_ms(100);
    check!(got_sig() == 0);
    check!(tgettime(t, &mut cur) == 0);
    check!(cur.value_ns == 0);
    check!(tdelete(t) == 0);

    section("TIMER_ABSTIME");
    ev = SigEvent {
        sival: 7,
        signo: SIGUSR2,
        notify: SIGEV_SIGNAL,
        ..Default::default()
    };
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t) == 0);
    let mut ts = monotonic();
    ts[1] += 50 * 1_000_000;
    if ts[1] >= 1_000_000_000 {
        ts[0] += 1;
        ts[1] -= 1_000_000_000;
    }
    it = It {
        value_s: ts[0],
        value_ns: ts[1],
        ..It::default()
    };
    fire(t, 1, &it);
    check!(got_sig() == SIGUSR2 && got_val() == 7 && got_code() == -2);
    check!(tdelete(t) == 0);

    section("SIGEV_THREAD_ID");
    ev = SigEvent {
        sival: 5,
        signo: SIGUSR1,
        notify: SIGEV_THREAD_ID,
        tid: gettid() as i32,
        ..Default::default()
    };
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t) == 0);
    fire(t, 0, &after(20));
    check!(got_sig() == SIGUSR1 && got_val() == 5 && got_code() == -2);
    check!(tdelete(t) == 0);

    section("bad arguments");
    check!(tcreate(99, null(), &mut t2) == -1 && errno() == EINVAL);
    ev = SigEvent {
        signo: SIGUSR1,
        notify: SIGEV_SIGNAL,
        ..Default::default()
    };
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t2) == 0);
    check!(tdelete(t2) == 0);
    ev.signo = 0;
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t2) == -1 && errno() == EINVAL);
    ev.signo = 65;
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t2) == -1 && errno() == EINVAL);
    ev.signo = SIGUSR1;
    ev.notify = 99;
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t2) == -1 && errno() == EINVAL);
    ev.notify = SIGEV_THREAD_ID;
    ev.tid = 999999;
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t2) == -1 && errno() == EINVAL);
    ev = SigEvent {
        signo: SIGUSR1,
        notify: SIGEV_SIGNAL,
        ..Default::default()
    };
    check!(tcreate(CLOCK_MONOTONIC, &ev, &mut t2) == 0);
    it = It {
        value_ns: 20 * 1_000_000,
        ..It::default()
    };
    check!(tsettime(t2, 0, &it, null_mut()) == 0);
    it.value_ns = -1;
    check!(tsettime(t2, 0, &it, null_mut()) == -1 && errno() == EINVAL);
    it.value_ns = 1_000_000_000;
    check!(tsettime(t2, 0, &it, null_mut()) == -1 && errno() == EINVAL);
    check!(tsettime(0x1234, 0, &it, null_mut()) == -1 && errno() == EINVAL);
    check!(tgettime(0x1234, &mut cur) == -1 && errno() == EINVAL);
    check!(toverrun(0x1234) == -1 && errno() == EINVAL);
    check!(tdelete(0x1234) == -1 && errno() == EINVAL);
    check!(tdelete(t2) == 0);
    // The timer is gone: its id no longer works.
    check!(tgettime(t2, &mut cur) == -1 && errno() == EINVAL);

    section("many timers");
    // One process may hold more than one timer; each fires on its own.
    let mut ids = [0u64; 8];
    for i in 0..8 {
        ev = SigEvent {
            sival: i as i64,
            signo: SIGUSR1,
            notify: SIGEV_SIGNAL,
            ..Default::default()
        };
        check!(tcreate(CLOCK_MONOTONIC, &ev, &mut ids[i as usize]) == 0);
    }
    for i in 0..8 {
        fire(ids[i as usize], 0, &after(10));
        check!(got_sig() == SIGUSR1 && got_val() == i);
    }
    for i in 0..8 {
        check!(tdelete(ids[i as usize]) == 0);
    }

    let failures = FAILURES.load(Ordering::Relaxed);
    println!("{}", if failures == 0 { "PASSED" } else { "FAILED" });
    std::process::exit(failures as i32);
}
