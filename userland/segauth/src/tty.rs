//! Asking questions on the terminal.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::raw::c_int;

/// glibc's `struct termios`: four flag words, then the rest.
type Termios = [u32; 15];
const LFLAG: usize = 3;
const ISIG: u32 = 1;
const ICANON: u32 = 2;
const ECHO: u32 = 8;
const TCSAFLUSH: c_int = 2;

unsafe extern "C" {
    fn tcgetattr(fd: c_int, t: *mut Termios) -> c_int;
    fn tcsetattr(fd: c_int, how: c_int, t: *const Termios) -> c_int;
    fn dup(fd: c_int) -> c_int;
}

/// One byte from the standard input: unbuffered, so what follows the line
/// is left for the program started next.
fn byte() -> io::Result<Option<u8>> {
    let fd = unsafe { dup(0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut f = unsafe { File::from_raw_fd(fd) };
    let mut b = [0u8];
    Ok((f.read(&mut b)? == 1).then_some(b[0]))
}

fn prompt(text: &str) {
    let mut e = io::stderr();
    let _ = e.write_all(text.as_bytes());
    let _ = e.flush();
}

/// A line from the standard input, None at its end.
pub fn line(text: &str) -> io::Result<Option<String>> {
    prompt(text);
    let mut v = Vec::new();
    loop {
        match byte()? {
            None if v.is_empty() => return Ok(None),
            None | Some(b'\n') => break,
            Some(b) if v.len() < 1024 => v.push(b),
            Some(_) => {}
        }
    }
    Ok(Some(
        String::from_utf8_lossy(&v).trim_end_matches('\r').into(),
    ))
}

struct Quiet(RawFd, Termios);

impl Drop for Quiet {
    fn drop(&mut self) {
        unsafe { tcsetattr(self.0, TCSAFLUSH, &self.1) };
    }
}

/// A password from the standard input, not shown when that is a
/// terminal; None when there is none (its end, or Ctrl+C or Ctrl+D).
pub fn password(text: &str) -> io::Result<Option<String>> {
    let fd = io::stdin().as_raw_fd();
    let mut old: Termios = [0; 15];
    if unsafe { tcgetattr(fd, &mut old) } != 0 {
        return line(text);
    }
    // One character at a time, and Ctrl+C as a character: the terminal is
    // always put back as it was.
    let mut new = old;
    new[LFLAG] &= !(ISIG | ICANON | ECHO);
    let quiet = Quiet(fd, old);
    unsafe { tcsetattr(fd, TCSAFLUSH, &new) };
    prompt(text);
    let mut v = Vec::new();
    let got = loop {
        match byte()? {
            Some(b'\n' | b'\r') => break true,
            None | Some(3) => break false,
            Some(4) if v.is_empty() => break false,
            Some(8 | 0x7f) => {
                // A whole character, not a byte of one.
                while v.pop().is_some_and(|b| b & 0xc0 == 0x80) {}
            }
            Some(0x15) => v.clear(),
            Some(b) if v.len() < 1024 => v.push(b),
            Some(_) => {}
        }
    };
    drop(quiet);
    prompt("\n");
    Ok(got.then(|| String::from_utf8_lossy(&v).into_owned()))
}
