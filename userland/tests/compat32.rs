//! A 32-bit program: its system calls have i386's numbers and structures
//! with 32-bit longs and pointers. Everything here is the ordinary
//! standard library, or a call musl makes with its own i386 structures.

use std::arch::asm;
use std::ffi::{c_char, c_int, c_long, c_void};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant, SystemTime};

#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u32; 32],
    flags: c_int,
    restorer: usize,
}

#[repr(C)]
struct IoVec {
    base: *mut c_void,
    len: usize,
}

#[repr(C)]
struct MsgHdr {
    name: *mut c_void,
    namelen: u32,
    iov: *mut IoVec,
    iovlen: c_int,
    control: *mut c_void,
    controllen: u32,
    flags: c_int,
}

unsafe extern "C" {
    fn sigaction(sig: c_int, new: *const SigAction, old: *mut SigAction) -> c_int;
    fn raise(sig: c_int) -> c_int;
    fn sendmsg(fd: c_int, m: *const MsgHdr, flags: c_int) -> isize;
    fn recvmsg(fd: c_int, m: *mut MsgHdr, flags: c_int) -> isize;
    fn syscall(nr: c_long, ...) -> c_long;
    fn mmap(
        at: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn sigaltstack(new: *const [usize; 3], old: *mut [usize; 3]) -> c_int;
    fn getenv(name: *const c_char) -> *const c_char;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(code: c_int) -> !;
}

static GOT: AtomicU32 = AtomicU32::new(0);
static FROM: AtomicU32 = AtomicU32::new(0);

extern "C" fn plain(sig: c_int) {
    GOT.store(sig as u32, SeqCst);
}

extern "C" fn informed(sig: c_int, info: *const u32, context: *mut u32) {
    unsafe {
        GOT.store(sig as u32, SeqCst);
        FROM.store(*info.add(3), SeqCst); // si_pid or si_addr
        if sig == 11 {
            // Go on after the 2-byte instruction that failed.
            *context.add(5 + 14) += 2;
        }
    }
}

fn handle(sig: c_int, handler: usize, flags: c_int) {
    let act = SigAction {
        handler,
        mask: [0; 32],
        flags,
        restorer: 0,
    };
    assert_eq!(unsafe { sigaction(sig, &act, std::ptr::null_mut()) }, 0);
}

fn files() {
    let path = "/tmp/compat32";
    let mut f = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .unwrap();
    f.write_all(b"thirty-two").unwrap();
    // Offsets above 4 GiB need two registers.
    let far = 5 << 30;
    f.write_all_at(b"far", far).unwrap();
    assert_eq!(f.seek(SeekFrom::End(0)).unwrap(), far + 3);
    let mut b = [0; 3];
    f.read_exact_at(&mut b, far).unwrap();
    assert_eq!(&b, b"far");
    let m = f.metadata().unwrap();
    assert_eq!(
        (m.len(), m.nlink(), m.mode() & 0o170000),
        (far + 3, 1, 0o100000)
    );
    f.set_len(10).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"thirty-two");
    let old = SystemTime::now().duration_since(m.modified().unwrap());
    assert!(old.unwrap() < Duration::from_secs(60));
    std::fs::remove_file(path).unwrap();
    assert!(std::fs::read_dir("/dev").unwrap().count() > 3);
    println!("files: ok");
}

fn memory() {
    // More than half of what 32 bits reach, in pieces, all below 4 GiB.
    let mut all = Vec::new();
    for i in 0..40u32 {
        let p = unsafe { mmap(std::ptr::null_mut(), 64 << 20, 3, 0x22, -1, 0) };
        assert!(p as isize != -1, "mapping {i}");
        unsafe { *(p as *mut u32) = i };
        all.push(p as *const u32);
    }
    for (i, p) in all.iter().enumerate() {
        assert_eq!(unsafe { **p }, i as u32);
    }
    let v: Vec<u32> = (0..1_000_000).collect();
    assert_eq!(v.iter().map(|&x| x as u64).sum::<u64>(), 499_999_500_000);
    println!("memory: ok");
}

fn threads() {
    thread_local!(static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(7) });
    let n = AtomicU32::new(0);
    let lock = std::sync::Mutex::new(0u32);
    std::thread::scope(|s| {
        for i in 0..8 {
            let (n, lock) = (&n, &lock);
            s.spawn(move || {
                MINE.set(i);
                for _ in 0..2000 {
                    *lock.lock().unwrap() += 1;
                    n.fetch_add(1, SeqCst);
                }
                std::thread::yield_now();
                assert_eq!(MINE.get(), i);
            });
        }
    });
    assert_eq!(
        (n.load(SeqCst), *lock.lock().unwrap(), MINE.get()),
        (16000, 16000, 7)
    );
    println!("threads: ok");
}

fn signals() {
    handle(10, plain as *const () as usize, 0);
    let x = 1.5f64;
    unsafe { raise(10) };
    assert_eq!((GOT.load(SeqCst), x * 2.0), (10, 3.0));

    const SA_SIGINFO: c_int = 4;
    const SA_ONSTACK: c_int = 0x0800_0000;
    handle(12, informed as *const () as usize, SA_SIGINFO);
    unsafe { raise(12) };
    assert_eq!(
        (GOT.load(SeqCst), FROM.load(SeqCst)),
        (12, std::process::id())
    );

    // A fault, on a stack of its own, that the handler steps over.
    let stack = vec![0u8; 64 << 10].leak();
    let new = [stack.as_mut_ptr() as usize, 0, stack.len()];
    assert_eq!(unsafe { sigaltstack(&new, std::ptr::null_mut()) }, 0);
    handle(11, informed as *const () as usize, SA_SIGINFO | SA_ONSTACK);
    unsafe { asm!("mov eax, [ecx]", in("ecx") 0x1234, out("eax") _) };
    assert_eq!((GOT.load(SeqCst), FROM.load(SeqCst)), (11, 0x1234));

    // A timer (every 50 ms) ends a pause. By number: the library's times
    // are 64-bit ones.
    handle(14, plain as *const () as usize, 0);
    let every = [0 as c_long, 50_000, 0, 50_000];
    assert_eq!(unsafe { syscall(104, 0, every.as_ptr(), 0) }, 0);
    while GOT.load(SeqCst) != 14 {
        unsafe { asm!("int 0x80", inlateout("eax") 29 => _) };
    }
    let mut was = [0 as c_long; 4];
    let none = [0 as c_long; 4];
    assert_eq!(
        unsafe { syscall(104, 0, none.as_ptr(), was.as_mut_ptr()) },
        0
    );
    assert_eq!(was[1], 50_000);
    println!("signals: ok");
}

fn times() {
    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(120));
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(120) && took < Duration::from_secs(20));
    // clock_gettime of old, with 32-bit seconds.
    let mut t = [0i32; 2];
    assert_eq!(unsafe { syscall(265, 0, t.as_mut_ptr()) }, 0);
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    assert!((now.unwrap().as_secs() as i64 - t[0] as i64).abs() < 5);
    println!("times: ok");
}

fn descriptors() {
    // A file descriptor and some bytes through a socket.
    let (a, b) = UnixStream::pair().unwrap();
    let (mut from, to) = std::io::pipe().unwrap();
    let mut text = *b"hello";
    let mut control = [16u32, 1, 1, to.as_raw_fd() as u32];
    let mut iov = IoVec {
        base: text.as_mut_ptr().cast(),
        len: 5,
    };
    let mut m = MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: 16,
        flags: 0,
    };
    assert_eq!(unsafe { sendmsg(a.as_raw_fd(), &m, 0) }, 5);
    drop(to);
    text = [0; 5];
    control = [0; 4];
    m.controllen = 16;
    assert_eq!(unsafe { recvmsg(b.as_raw_fd(), &mut m, 0) }, 5);
    assert_eq!(
        (&text, &control[..3], m.controllen),
        (b"hello", &[16, 1, 1][..], 16)
    );
    let fd = control[3];
    assert_eq!(unsafe { syscall(4, fd, b"pipe".as_ptr(), 4) }, 4);
    assert_eq!(unsafe { syscall(6, fd) }, 0);
    let mut s = String::new();
    from.read_to_string(&mut s).unwrap();
    assert_eq!(s, "pipe");

    // TCP, with a time limit on reading.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (mut d, _) = l.accept().unwrap();
    c.write_all(b"tcp").unwrap();
    let mut b = [0; 3];
    d.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"tcp");
    d.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    assert!(d.read(&mut b).is_err());
    println!("descriptors: ok");
}

fn processes() {
    let pid = unsafe { fork() };
    if pid == 0 {
        unsafe { _exit(42) };
    }
    let mut status = 0;
    assert_eq!(unsafe { waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 42 << 8);
    // Another 32-bit program (this one), and a 64-bit one.
    let me = std::env::current_exe().unwrap();
    let out = std::process::Command::new(me)
        .arg("child")
        .env("COMPAT", "yes")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "child yes\n");
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", "echo $((1 << 40))"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"1099511627776\n");
    println!("processes: ok");
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("child") {
        let v = unsafe { std::ffi::CStr::from_ptr(getenv(c"COMPAT".as_ptr())) };
        println!("child {}", v.to_str().unwrap());
        return;
    }
    println!("pointers of {} bits", usize::BITS);
    files();
    memory();
    threads();
    signals();
    times();
    descriptors();
    processes();
}
