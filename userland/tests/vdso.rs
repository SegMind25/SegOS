//! Conformance test: the vDSO, by which programs read the clocks without
//! a system call. `cargo xtask test` builds it with rustc, runs it on
//! Linux and on SegOS; both must print vdso.expected and exit with 0.

use std::arch::asm;
use std::collections::BTreeMap;
use std::ffi::CStr;

type GetTime = extern "C" fn(i32, *mut [i64; 2]) -> i32;
type TimeOfDay = extern "C" fn(*mut [i64; 2], *mut [i32; 2]) -> i32;
type Time = extern "C" fn(*mut i64) -> i64;

const AT_SYSINFO_EHDR: u64 = 33;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;

unsafe fn read<T: Copy>(at: u64) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

fn syscall2(nr: i64, a: u64, b: u64) -> i64 {
    let r;
    unsafe {
        asm!("syscall", inlateout("rax") nr => r, in("rdi") a, in("rsi") b,
            out("rcx") _, out("r11") _)
    };
    r
}

/// The kernel's own answer, in ns.
fn kernel(clock: i32) -> i64 {
    let mut t = [0i64; 2];
    assert_eq!(syscall2(228, clock as u64, &raw mut t as u64), 0);
    t[0] * 1_000_000_000 + t[1]
}

/// The functions of the image at `base`, as the dynamic linker finds them.
fn functions(base: u64) -> BTreeMap<String, u64> {
    unsafe {
        let phdrs = base + read::<u64>(base + 32);
        let n = read::<u16>(base + 56) as u64;
        let header = |kind: u32| {
            (0..n)
                .map(|i| phdrs + i * 56)
                .find(|&p| read::<u32>(p) == kind)
                .unwrap()
        };
        let load = header(PT_LOAD);
        let bias = base
            .wrapping_add(read::<u64>(load + 8))
            .wrapping_sub(read(load + 16));
        let mut dynamic = bias.wrapping_add(read(header(PT_DYNAMIC) + 16));
        let (mut strings, mut symbols) = (0, 0);
        while read::<i64>(dynamic) != 0 {
            let v = bias.wrapping_add(read(dynamic + 8));
            match read::<i64>(dynamic) {
                DT_STRTAB => strings = v,
                DT_SYMTAB => symbols = v,
                _ => {}
            }
            dynamic += 16;
        }
        // The string table follows the symbols, in Linux's image and ours.
        let mut found = BTreeMap::new();
        let mut s = symbols + 24;
        while s + 24 <= strings && found.len() < 32 {
            let name = CStr::from_ptr((strings + read::<u32>(s) as u64) as *const _);
            let value = read::<u64>(s + 8);
            if name.to_bytes().starts_with(b"__vdso_") && value != 0 {
                found.insert(name.to_str().unwrap().into(), bias.wrapping_add(value));
            }
            s += 24;
        }
        found
    }
}

fn main() {
    let auxv = std::fs::read("/proc/self/auxv").unwrap();
    let word = |b: &[u8]| u64::from_ne_bytes(b.try_into().unwrap());
    let base = auxv
        .as_chunks::<16>().0.iter()
        .find(|e| word(&e[..8]) == AT_SYSINFO_EHDR)
        .map(|e| word(&e[8..]))
        .unwrap();
    println!(
        "an ELF image: {}",
        unsafe { read::<[u8; 4]>(base) } == *b"\x7fELF"
    );
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let line = maps.lines().find(|l| l.ends_with("[vdso]")).unwrap();
    println!("in maps: {}", line.starts_with(&format!("{base:x}-")));
    println!("executable, not writable: {}", line.contains(" r-xp "));

    let f = functions(base);
    let gettime: GetTime = unsafe { std::mem::transmute(f["__vdso_clock_gettime"]) };
    let timeofday: TimeOfDay = unsafe { std::mem::transmute(f["__vdso_gettimeofday"]) };
    let time: Time = unsafe { std::mem::transmute(f["__vdso_time"]) };
    let mut t = [0i64; 2];
    // Between two of the kernel's answers (the coarse clocks may lag).
    for (clock, lag) in [(0, 0), (1, 0), (4, 0), (7, 0), (5, 20), (6, 20)] {
        let ok = (0..1000).all(|_| {
            let before = kernel(clock);
            let r = gettime(clock, &mut t);
            let after = kernel(clock);
            let ns = t[0] * 1_000_000_000 + t[1];
            r == 0
                && (0..1_000_000_000).contains(&t[1])
                && (before - lag * 1_000_000..=after + lag * 1_000_000).contains(&ns)
        });
        println!("clock {clock} agrees with the kernel: {ok}");
    }
    for clock in [2, 3] {
        let before = kernel(clock);
        let r = gettime(clock, &mut t);
        let ns = t[0] * 1_000_000_000 + t[1];
        println!(
            "clock {clock}: {}",
            r == 0 && ns >= before && ns <= kernel(clock)
        );
    }
    println!("clock 99: {}", gettime(99, &mut t));

    let before = kernel(0) / 1000;
    let mut zone = [1i32; 2];
    println!("gettimeofday: {}", timeofday(&mut t, std::ptr::null_mut()));
    let us = t[0] * 1_000_000 + t[1];
    println!("agrees: {}", (before..=kernel(0) / 1000).contains(&us));
    println!("with a zone: {} {zone:?}", {
        let r = timeofday(&mut t, &mut zone);
        r
    });
    let before = kernel(5) / 1_000_000_000;
    let mut s = 0;
    let r = time(&mut s);
    println!(
        "time: {}",
        r == s && (before..=kernel(0) / 1_000_000_000).contains(&r)
    );

    // Never back, on whatever processor a thread runs.
    let threads: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(move || {
                let mut last = 0;
                (0..200_000).all(|_| {
                    let mut t = [0i64; 2];
                    gettime(1, &mut t);
                    let ns = t[0] * 1_000_000_000 + t[1];
                    let ok = ns >= last;
                    last = ns;
                    ok
                })
            })
        })
        .collect();
    println!(
        "monotonic in every thread: {}",
        threads.into_iter().all(|t| t.join().unwrap())
    );
}
