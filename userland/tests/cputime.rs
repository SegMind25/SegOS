//! Conformance test: CPU time. `clock_gettime` with the per-thread and
//! per-process CPU clocks, and `getrusage`. `cargo xtask test` builds it
//! with rustc, runs it on Linux and on SegOS; both must print
//! cputime.expected and exit with 0.
//!
//! Every system call is made in inline assembly, so nothing here calls
//! the C library.

use core::arch::asm;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

const EINVAL: i32 = 22;

const CLOCK_PROCESS_CPUTIME_ID: i64 = 2;
const CLOCK_THREAD_CPUTIME_ID: i64 = 3;
const CLOCK_MONOTONIC: i64 = 1;

const RUSAGE_CHILDREN: i64 = -1;
const RUSAGE_SELF: i64 = 0;
const RUSAGE_THREAD: i64 = 1;

static ERRNO: AtomicI32 = AtomicI32::new(0);
static FAILURES: AtomicU32 = AtomicU32::new(0);

fn errno() -> i32 {
    ERRNO.load(Ordering::Relaxed)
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

/// `struct timespec`: seconds and nanoseconds.
type Timespec = [i64; 2];

fn ns(t: &Timespec) -> i64 {
    t[0] * 1_000_000_000 + t[1]
}

fn clock_gettime(clock: i64, ts: &mut Timespec) -> i64 {
    sys(228, [clock, ts as *mut Timespec as i64, 0, 0, 0, 0])
}

fn clock_getres(clock: i64, ts: &mut Timespec) -> i64 {
    sys(229, [clock, ts as *mut Timespec as i64, 0, 0, 0, 0])
}

fn monotonic() -> Timespec {
    let mut t = [0i64; 2];
    clock_gettime(CLOCK_MONOTONIC, &mut t);
    t
}

/// `getrusage`: two timevals (utime, stime) and 14 longs.
fn getrusage(who: i64, ru: &mut [i64; 18]) -> i64 {
    sys(98, [who, ru as *mut [i64; 18] as i64, 0, 0, 0, 0])
}

fn ru_ns(ru: &[i64; 18]) -> i64 {
    (ru[0] + ru[2]) * 1_000_000_000 + (ru[1] + ru[3]) * 1000
}

/// Busy-wait for `ms` milliseconds of wall time, using CPU.
fn burn_ms(ms: i64) {
    let end = ns(&monotonic()) + ms * 1_000_000;
    while ns(&monotonic()) < end {
        core::hint::spin_loop();
    }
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

fn main() {
    let mut thread0: Timespec = [0; 2];
    let mut proc0: Timespec = [0; 2];
    let mut res: Timespec = [0; 2];

    section("clock_gettime: CPU clocks start at zero");
    check!(clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut thread0) == 0);
    check!(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut proc0) == 0);
    check!(thread0[0] == 0);
    check!(proc0[0] == 0);

    section("CPU time grows while the program runs");
    burn_ms(40);
    let mut thread1: Timespec = [0; 2];
    let mut proc1: Timespec = [0; 2];
    check!(clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut thread1) == 0);
    check!(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut proc1) == 0);
    check!(ns(&thread1) > ns(&thread0));
    check!(ns(&proc1) > ns(&proc0));
    check!(ns(&proc1) >= ns(&thread1));
    check!(ns(&thread1) >= 10_000_000);

    section("clock_getres");
    check!(clock_getres(CLOCK_THREAD_CPUTIME_ID, &mut res) == 0);
    check!(ns(&res) > 0);

    section("getrusage");
    let mut thread_ru = [0i64; 18];
    let mut self_ru = [0i64; 18];
    let mut child_ru = [0i64; 18];
    check!(getrusage(RUSAGE_THREAD, &mut thread_ru) == 0);
    check!(ru_ns(&thread_ru) > 0);
    check!(getrusage(RUSAGE_SELF, &mut self_ru) == 0);
    check!(ru_ns(&self_ru) >= ru_ns(&thread_ru));
    check!(getrusage(RUSAGE_CHILDREN, &mut child_ru) == 0);
    check!(ru_ns(&child_ru) == 0);

    section("bad arguments");
    check!(clock_gettime(99, &mut res) == -1 && errno() == EINVAL);
    check!(clock_getres(99, &mut res) == -1 && errno() == EINVAL);
    check!(getrusage(99, &mut res_placeholder()) == -1 && errno() == EINVAL);

    let failures = FAILURES.load(Ordering::Relaxed);
    println!("{}", if failures == 0 { "PASSED" } else { "FAILED" });
    std::process::exit(failures as i32);
}

/// A throwaway rusage buffer for the invalid-`who` call.
fn res_placeholder() -> [i64; 18] {
    [0i64; 18]
}
