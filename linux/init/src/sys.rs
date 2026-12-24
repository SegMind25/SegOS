//! Linux's system calls that Rust's library does not offer.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Error};
use std::os::fd::AsRawFd;
use std::os::raw::{c_char, c_int, c_ulong, c_void};

pub const RDONLY: c_ulong = 1;
pub const NOSUID: c_ulong = 2;
pub const NODEV: c_ulong = 4;
pub const NOEXEC: c_ulong = 8;
pub const MOVE: c_ulong = 0x2000;

unsafe extern "C" {
    fn mount(
        src: *const c_char,
        to: *const c_char,
        kind: *const c_char,
        flags: c_ulong,
        data: *const c_void,
    ) -> c_int;
    fn syscall(number: i64, ...) -> i64;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

fn check(r: i64) -> io::Result<i64> {
    if r < 0 {
        return Err(Error::last_os_error());
    }
    Ok(r)
}

fn c(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| Error::from(io::ErrorKind::InvalidInput))
}

pub fn mount_at(src: &str, to: &str, kind: &str, flags: c_ulong, data: &str) -> io::Result<()> {
    let (src, to, kind, data) = (c(src)?, c(to)?, c(kind)?, c(data)?);
    // SAFETY: strings that end, and live through the call.
    let r = unsafe {
        mount(
            src.as_ptr(),
            to.as_ptr(),
            kind.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    };
    check(r as i64).map(drop)
}

/// Gives the kernel a module, compressed as it is on the disk.
pub fn load_module(file: &File, compressed: bool) -> io::Result<()> {
    const FINIT_MODULE: i64 = 313;
    const COMPRESSED: c_int = 4;
    let flags = if compressed { COMPRESSED } else { 0 };
    // SAFETY: an open file, and no parameters.
    let r = unsafe { syscall(FINIT_MODULE, file.as_raw_fd(), c"".as_ptr(), flags) };
    check(r).map(drop)
}

/// A loop device for `len` bytes of `disk` from `offset` on, to read.
pub fn loop_device(disk: &File, offset: u64, len: u64) -> io::Result<String> {
    const GET_FREE: c_ulong = 0x4c82;
    const CONFIGURE: c_ulong = 0x4c0a;
    const READ_ONLY: u32 = 1;
    const AUTOCLEAR: u32 = 4;
    /// `struct loop_config`: the file, the block size, `loop_info64`, and
    /// eight words that are 0.
    #[repr(C)]
    struct Config {
        fd: u32,
        block_size: u32,
        ids: [u64; 3],
        offset: u64,
        limit: u64,
        number: u32,
        encrypt: u32,
        key_size: u32,
        flags: u32,
        names: [u8; 160],
        init: [u64; 2],
        reserved: [u64; 8],
    }
    const { assert!(size_of::<Config>() == 304) };
    let control = File::options()
        .read(true)
        .write(true)
        .open("/dev/loop-control")?;
    // SAFETY: an open file; the call takes no argument.
    let n = check(unsafe { ioctl(control.as_raw_fd(), GET_FREE) } as i64)?;
    let path = format!("/dev/loop{n}");
    let device = File::open(&path)?;
    let config = Config {
        fd: disk.as_raw_fd() as u32,
        block_size: 0,
        ids: [0; 3],
        offset,
        limit: len,
        number: 0,
        encrypt: 0,
        key_size: 0,
        flags: READ_ONLY | AUTOCLEAR,
        names: [0; 160],
        init: [0; 2],
        reserved: [0; 8],
    };
    // SAFETY: the layout that this call takes.
    check(unsafe { ioctl(device.as_raw_fd(), CONFIGURE, &raw const config) } as i64)?;
    // It would clear itself when the last file of it closes: the mount
    // that follows keeps it.
    std::mem::forget(device);
    Ok(path)
}
