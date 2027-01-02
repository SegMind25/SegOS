//! Measures the system it runs on: how soon it answers, and how much it
//! moves. A line for each: NAME VALUE UNIT. It is an ordinary Linux
//! program, so that both of SegOS's systems run the same one
//! (`cargo xtask bench`).

use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn mmap(at: *mut c_void, n: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn munmap(at: *mut c_void, n: usize) -> i32;
    fn pipe(fds: *mut i32) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, how: i32) -> i32;
    fn _exit(code: i32) -> !;
    fn getppid() -> i32;
}

const MIB: usize = 1 << 20;

fn say(name: &str, value: f64, unit: &str) {
    println!("{name} {value:.2} {unit}");
}

/// The median, and what one of a hundred is above.
fn spread(name: &str, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    say(name, v[v.len() / 2], "us");
    say(&format!("{name}-worst1%"), v[v.len() * 99 / 100], "us");
}

fn us(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e6
}

fn a_pipe() -> (std::fs::File, std::fs::File) {
    let mut f = [0i32; 2];
    unsafe {
        assert_eq!(pipe(f.as_mut_ptr()), 0);
        (
            std::fs::File::from_raw_fd(f[0]),
            std::fs::File::from_raw_fd(f[1]),
        )
    }
}

/// One thread wakes another, which was asleep for a while, and hears back.
fn wake(n: usize) {
    let (mut here, mut to_us) = a_pipe();
    let (mut there, mut to_them) = a_pipe();
    std::thread::spawn(move || {
        let mut b = [0u8];
        while let Ok(1) = there.read(&mut b) {
            let _ = to_us.write_all(&b);
        }
    });
    let mut all = Vec::new();
    for i in 0..n {
        // (Not in step with any timer.)
        std::thread::sleep(Duration::from_micros(1000 + 377 * (i as u64 % 10)));
        let t = Instant::now();
        to_them.write_all(&[1]).unwrap();
        here.read_exact(&mut [0u8]).unwrap();
        all.push(us(t) / 2.0);
    }
    spread("wake-up", all);
}

/// How much later than asked for a sleep ends.
fn sleeps(n: usize) {
    let all = (0..n).map(|i| {
        let d = Duration::from_micros(1000 + 311 * (i as u64 % 10));
        let t = Instant::now();
        std::thread::sleep(d);
        us(t) - d.as_secs_f64() * 1e6
    });
    spread("sleep-late", all.collect());
}

/// New memory, a page at a time, by `threads` at once.
fn pages(threads: usize, mib: usize) -> f64 {
    let t = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| unsafe {
                let p = mmap(std::ptr::null_mut(), mib * MIB, 3, 0x22, -1, 0);
                assert!(p as isize != -1, "no memory");
                for i in (0..mib * MIB).step_by(4096) {
                    p.cast::<u8>().add(i).write_volatile(1);
                }
                munmap(p, mib * MIB);
            });
        }
    });
    (threads * mib * 256) as f64 / t.elapsed().as_secs_f64() / 1000.0
}

fn processes(n: usize) {
    let all = (0..n).map(|_| {
        let t = Instant::now();
        unsafe {
            let p = fork();
            if p == 0 {
                _exit(0);
            }
            waitpid(p, std::ptr::null_mut(), 0);
        }
        us(t)
    });
    spread("new-process", all.collect());
}

fn files(dir: &str) {
    let path = format!("{dir}/segbench.tmp");
    let data = vec![0x5au8; MIB];
    let n = 32;
    let t = Instant::now();
    let mut f = std::fs::File::create(&path).expect("no place for a file");
    for _ in 0..n {
        f.write_all(&data).unwrap();
    }
    drop(f);
    say("file-write", n as f64 / t.elapsed().as_secs_f64(), "MiB/s");
    let mut b = vec![0u8; MIB];
    let _ = std::fs::read(&path);
    let t = Instant::now();
    let mut f = std::fs::File::open(&path).unwrap();
    while f.read(&mut b).unwrap() > 0 {}
    say("file-read", n as f64 / t.elapsed().as_secs_f64(), "MiB/s");
    let t = Instant::now();
    let m = 2000;
    for _ in 0..m {
        let _ = std::fs::File::open(&path);
    }
    say("file-open", us(t) / m as f64, "us");
    let _ = std::fs::remove_file(&path);
}

/// Over the loopback network: how much, and how soon while that goes on.
fn network() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let _ = s.set_nodelay(true);
            std::thread::spawn(move || {
                let mut b = vec![0u8; 64 << 10];
                let mut first = [0u8];
                if s.read_exact(&mut first).is_err() {
                    return;
                }
                // 'e' answers each byte, others only take.
                while let Ok(n @ 1..) = s.read(&mut b) {
                    if first[0] == b'e' && s.write_all(&b[..n]).is_err() {
                        break;
                    }
                }
                let _ = s.write_all(b".");
            });
        }
    });
    let connect = |kind: u8| {
        let mut s = TcpStream::connect(at).unwrap();
        let _ = s.set_nodelay(true);
        s.write_all(&[kind]).unwrap();
        s
    };
    let echo = |name: &str, n: usize| {
        let mut s = connect(b'e');
        let all = (0..n).map(|_| {
            let t = Instant::now();
            s.write_all(&[1]).unwrap();
            s.read_exact(&mut [0u8]).unwrap();
            us(t)
        });
        spread(name, all.collect());
    };
    echo("network-answer", 300);
    static STOP: AtomicBool = AtomicBool::new(false);
    let sender = std::thread::spawn({
        let mut s = connect(b't');
        move || {
            let data = vec![7u8; 64 << 10];
            let (t, mut n) = (Instant::now(), 0);
            while !STOP.load(Relaxed) {
                n += s.write(&data).unwrap();
            }
            let _ = s.shutdown(std::net::Shutdown::Write);
            let _ = s.read(&mut [0u8]);
            n as f64 / MIB as f64 / t.elapsed().as_secs_f64()
        }
    });
    std::thread::sleep(Duration::from_millis(1500));
    echo("network-answer-busy", 100);
    STOP.store(true, Relaxed);
    say("network", sender.join().unwrap(), "MiB/s");
}

fn main() {
    let dir = std::env::args().nth(1).unwrap_or("/tmp".into());
    let t = Instant::now();
    let n = 200_000;
    for _ in 0..n {
        unsafe { getppid() };
    }
    say("system-call", us(t) * 1000.0 / n as f64, "ns");
    wake(300);
    sleeps(200);
    say("new-pages", pages(1, 64), "thousand/s");
    say("new-pages-4-threads", pages(4, 32), "thousand/s");
    processes(200);
    files(&dir);
    network();
    println!("BENCH-END");
}
