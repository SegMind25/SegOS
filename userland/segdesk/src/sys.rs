//! The few C library calls std does not wrap: ioctl, mmap, poll, and
//! sendmsg/recvmsg with file descriptors attached.

use std::io;
use std::os::raw::{c_int, c_ulong, c_void};

pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const MAP_SHARED: c_int = 1;
pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;
pub const POLLERR: i16 = 8;
pub const POLLHUP: i16 = 0x10;
const SOL_SOCKET: c_int = 1;
const SCM_RIGHTS: c_int = 1;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_NOSIGNAL: c_int = 0x4000;
const MSG_CMSG_CLOEXEC: c_int = 0x4000_0000;

#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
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
    iovlen: usize,
    control: *mut c_void,
    controllen: usize,
    flags: c_int,
}

unsafe extern "C" {
    fn ioctl(fd: c_int, req: c_ulong, arg: *mut c_void) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn poll(fds: *mut PollFd, n: c_ulong, timeout: c_int) -> c_int;
    fn sendmsg(fd: c_int, msg: *const MsgHdr, flags: c_int) -> isize;
    fn recvmsg(fd: c_int, msg: *mut MsgHdr, flags: c_int) -> isize;
    fn memfd_create(name: *const u8, flags: u32) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn getuid() -> u32;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, len: *mut u32)
    -> c_int;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn shmat(id: c_int, addr: *const c_void, flags: c_int) -> *mut c_void;
    fn shmdt(addr: *const c_void) -> c_int;
    fn shmctl(id: c_int, cmd: c_int, buf: *mut c_void) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, arg: c_int) -> c_int;
    fn setsid() -> c_int;
    fn setrlimit(what: c_int, limit: *const [u64; 2]) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn prctl(what: c_int, arg: c_ulong) -> c_int;
    fn sync();
    fn clock_gettime(clock: c_int, t: *mut [i64; 2]) -> c_int;
    fn syscall(nr: std::ffi::c_long, ...) -> std::ffi::c_long;
    fn reboot(cmd: c_int) -> c_int;
}

fn check(r: isize) -> io::Result<usize> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r as usize)
    }
}

/// `_IOWR(type, nr, size)`, and friends.
pub const fn iowr(ty: u8, nr: u8, size: usize) -> c_ulong {
    (3 << 30) | ((size as c_ulong) << 16) | ((ty as c_ulong) << 8) | nr as c_ulong
}
pub const fn ior(ty: u8, nr: u8, size: usize) -> c_ulong {
    2 << 30 | (size as c_ulong) << 16 | (ty as c_ulong) << 8 | nr as c_ulong
}
pub const fn iow(ty: u8, nr: u8, size: usize) -> c_ulong {
    (1 << 30) | ((size as c_ulong) << 16) | ((ty as c_ulong) << 8) | nr as c_ulong
}

/// An ioctl whose argument is the bytes of `arg`, read back after.
pub fn ioctl_bytes(fd: c_int, req: c_ulong, arg: &mut [u8]) -> io::Result<()> {
    check(unsafe { ioctl(fd, req, arg.as_mut_ptr().cast()) } as isize).map(|_| ())
}

pub fn ioctl_int(fd: c_int, req: c_ulong, v: c_ulong) -> io::Result<()> {
    check(unsafe { ioctl(fd, req, v as *mut c_void) } as isize).map(|_| ())
}

/// Wakes all who sleep on a word of shared memory.
pub fn wake_all(word: &std::sync::atomic::AtomicI32) {
    const FUTEX: std::ffi::c_long = 202;
    unsafe { syscall(FUTEX, word.as_ptr(), 1, i32::MAX, 0, 0, 0) };
}

/// The clock that never jumps, in microseconds.
pub fn monotonic_micros() -> u64 {
    let mut t = [0i64; 2];
    unsafe { clock_gettime(1, &mut t) };
    t[0] as u64 * 1_000_000 + t[1] as u64 / 1000
}

/// Says that the processor starts, or stops, reading dma-buf `fd`.
pub fn dmabuf_sync(fd: c_int, start: bool) -> io::Result<()> {
    let flags: u64 = if start { 1 } else { 1 | 4 };
    ioctl_bytes(fd, iow(b'b', 0, 8), &mut flags.to_ne_bytes())
}

/// A shared mapping of `len` bytes of `fd` at `off`.
pub struct Map {
    pub ptr: *mut u8,
    pub len: usize,
}

impl Map {
    pub fn new(fd: c_int, len: usize, off: i64, writable: bool) -> io::Result<Map> {
        let prot = if writable {
            PROT_READ | PROT_WRITE
        } else {
            PROT_READ
        };
        let p = unsafe { mmap(std::ptr::null_mut(), len, prot, MAP_SHARED, fd, off) };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Map { ptr: p.cast(), len })
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
    pub fn words_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast(), self.len / 4) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe { munmap(self.ptr.cast(), self.len) };
    }
}

/// Waits for `fds`; `timeout_ms` < 0 waits for ever.
pub fn wait(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
    let r = unsafe { poll(fds.as_mut_ptr(), fds.len() as c_ulong, timeout_ms) };
    if r < 0 {
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            return Ok(0);
        }
        return Err(e);
    }
    Ok(r as usize)
}

/// Reads what is there (without blocking) into `buf`, and the descriptors
/// that came with it into `fds`. Ok(0) is end of file.
pub fn recv_with_fds(fd: c_int, buf: &mut [u8], fds: &mut Vec<c_int>) -> io::Result<usize> {
    let mut iov = IoVec {
        base: buf.as_mut_ptr().cast(),
        len: buf.len(),
    };
    let mut control = [0u64; 32];
    let mut msg = MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: std::mem::size_of_val(&control),
        flags: 0,
    };
    let n = check(unsafe { recvmsg(fd, &mut msg, MSG_DONTWAIT | MSG_CMSG_CLOEXEC) })?;
    // Walk the control messages (cmsghdr: len, level, type, data).
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(control.as_ptr().cast(), msg.controllen.min(256)) };
    let mut at = 0;
    while at + 16 <= bytes.len() {
        let len = usize::from_ne_bytes(bytes[at..at + 8].try_into().unwrap());
        if len < 16 || at + len > bytes.len() {
            break;
        }
        let level = i32::from_ne_bytes(bytes[at + 8..at + 12].try_into().unwrap());
        let ty = i32::from_ne_bytes(bytes[at + 12..at + 16].try_into().unwrap());
        if level == SOL_SOCKET && ty == SCM_RIGHTS {
            for c in bytes[at + 16..at + len].chunks_exact(4) {
                fds.push(i32::from_ne_bytes(c.try_into().unwrap()));
            }
        }
        at += len.next_multiple_of(8);
    }
    Ok(n)
}

/// Sends `data` with `fds` attached; returns how much was sent.
pub fn send_with_fds(fd: c_int, data: &[u8], fds: &[c_int]) -> io::Result<usize> {
    let mut iov = IoVec {
        base: data.as_ptr() as *mut c_void,
        len: data.len(),
    };
    let mut control = [0u64; 32];
    let clen = if fds.is_empty() {
        0
    } else {
        let bytes: &mut [u8] =
            unsafe { std::slice::from_raw_parts_mut(control.as_mut_ptr().cast(), 256) };
        let len = 16 + 4 * fds.len();
        bytes[..8].copy_from_slice(&len.to_ne_bytes());
        bytes[8..12].copy_from_slice(&SOL_SOCKET.to_ne_bytes());
        bytes[12..16].copy_from_slice(&SCM_RIGHTS.to_ne_bytes());
        for (i, f) in fds.iter().enumerate() {
            bytes[16 + 4 * i..20 + 4 * i].copy_from_slice(&f.to_ne_bytes());
        }
        len.next_multiple_of(8)
    };
    let msg = MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &mut iov,
        iovlen: 1,
        control: if clen == 0 {
            std::ptr::null_mut()
        } else {
            control.as_mut_ptr().cast()
        },
        controllen: clen,
        flags: 0,
    };
    check(unsafe { sendmsg(fd, &msg, MSG_DONTWAIT | MSG_NOSIGNAL) })
}

/// A file in memory holding `data` (the keymap clients map).
pub fn memfd_with(data: &[u8]) -> io::Result<c_int> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    let fd = unsafe { memfd_create(c"segdesk-keymap".as_ptr().cast(), 1) }; // MFD_CLOEXEC
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(data)?;
    Ok(std::os::fd::IntoRawFd::into_raw_fd(f))
}

pub fn close_fd(fd: c_int) {
    unsafe { close(fd) };
}

/// Whether programs started from here do without `fd`.
pub fn set_cloexec(fd: c_int, on: bool) -> io::Result<()> {
    check(unsafe { fcntl(fd, 2, on as c_int) } as isize).map(|_| ())
}

/// Has Linux end this program when the thread that started it ends.
pub fn die_with_parent() -> io::Result<()> {
    // SAFETY: PR_SET_PDEATHSIG with SIGTERM: numbers only.
    match unsafe { prctl(1, 15) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Starts a new session, without a terminal.
pub fn new_session() -> io::Result<()> {
    check(unsafe { setsid() } as isize).map(|_| ())
}

/// Turns the machine off, or restarts it: asks every program to end,
/// waits a little and writes everything to the disk first.
pub fn halt(restart: bool) {
    // Where there is a service manager, it stops what runs in order.
    let how = if restart { "-r" } else { "-p" };
    let asked = std::process::Command::new("/usr/bin/shutdown")
        .arg(how)
        .status();
    if asked.is_ok_and(|s| s.success()) {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    unsafe {
        kill(-1, 15);
        std::thread::sleep(std::time::Duration::from_secs(1));
        sync();
        reboot(if restart { 0x0123_4567 } else { 0x4321_fedc });
    }
}

/// What a session's programs may ask for: sound and games want to run in
/// time (as real-time threads up to this priority, and nicer to them), and
/// Windows games open very many files at once.
pub fn session_limits() {
    const NOFILE: c_int = 7;
    const NICE: c_int = 13;
    const RTPRIO: c_int = 14;
    const FILES: [u64; 2] = [1024, 524_288];
    for (what, limit) in [(NOFILE, FILES), (NICE, [31; 2]), (RTPRIO, [20; 2])] {
        // (One that cannot be had is done without.)
        unsafe { setrlimit(what, &limit) };
    }
}

/// The desktop has its turn when it needs one, also while a game keeps all
/// processors busy; what it starts does not inherit that.
pub fn in_time() {
    const SETSCHEDULER: std::ffi::c_long = 144;
    const ROUND: c_int = 2;
    const NOT_CHILDREN: c_int = 0x4000_0000;
    let lowest: c_int = 1;
    // (Without the right to it, it goes on as it is.)
    unsafe { syscall(SETSCHEDULER, 0, ROUND | NOT_CHILDREN, &lowest) };
}

/// Memory shared by its System V number, as X11 programs do.
pub struct Shared {
    at: *mut c_void,
    len: usize,
}

impl Shared {
    pub fn attach(id: c_int) -> io::Result<Shared> {
        // shmid_ds: the size follows the 48 bytes of permissions.
        let mut ds = [0u64; 32];
        check(unsafe { shmctl(id, 2, ds.as_mut_ptr().cast()) } as isize)?;
        let at = unsafe { shmat(id, std::ptr::null(), 0) };
        if at as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Shared {
            at,
            len: ds[6] as usize,
        })
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.at.cast(), self.len) }
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.at.cast(), self.len) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        unsafe { shmdt(self.at) };
    }
}

/// A file in memory, of `len` zeros.
pub fn memfd(len: usize) -> io::Result<c_int> {
    let fd = unsafe { memfd_create(c"segx".as_ptr().cast(), 1) };
    check(fd as isize)?;
    check(unsafe { ftruncate(fd, len as i64) } as isize)?;
    Ok(fd)
}

/// How long the file behind `fd` is.
pub fn file_len(fd: c_int) -> usize {
    std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len() as usize)
}

/// Whether the program at the other end of a socket is the same user's,
/// or root's.
pub fn is_own(fd: c_int) -> bool {
    let mut cred = [0u32; 3]; // pid, uid, gid
    let mut len = 12;
    let r = unsafe { getsockopt(fd, 1, 17, cred.as_mut_ptr().cast(), &mut len) };
    r == 0 && (cred[1] == 0 || cred[1] == unsafe { getuid() })
}
