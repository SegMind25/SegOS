//! What X11 programs ask when their own minimize button is clicked.
//!
//! Steam and others draw their title bars themselves. A click on their
//! minimize button is a message to the root window (WM_CHANGE_STATE), which
//! xwayland-satellite leaves unanswered. So the desktop listens for it, as a
//! small X11 client of its own: it learns the window's class, by which the
//! desktop knows the window. Nothing here waits.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;

const WM_CLASS: u32 = 67;
const ICONIC: u32 = 3;
const SUBSTRUCTURE_NOTIFY: u32 = 1 << 19;
/// More than any answer that is asked for here.
const MOST: usize = 1 << 20;

pub struct Listener {
    stream: UnixStream,
    /// What came and was not yet read to its end.
    buf: Vec<u8>,
    /// How many requests were sent (their numbers are 16 bits).
    sent: u16,
    set_up: bool,
    /// The number of WM_CHANGE_STATE, once the server said it.
    change_state: Option<u32>,
    /// Requests whose answer is a class.
    asked: HashMap<u16, ()>,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The class out of WM_CLASS (the program's name, 0, the class, 0), as
/// xwayland-satellite reads it.
fn class_of(value: &[u8]) -> Option<String> {
    let mut parts = value.split(|&b| b == 0).filter(|p| !p.is_empty());
    let name = parts.next()?;
    let class = parts.next().unwrap_or(name);
    Some(String::from_utf8_lossy(class).into_owned())
}

impl Listener {
    /// Connects to the X server of `display` (":0").
    pub fn connect(display: &str) -> io::Result<Listener> {
        let n = display.trim_start_matches(':');
        Listener::on(UnixStream::connect(format!("/tmp/.X11-unix/X{n}"))?)
    }

    fn on(stream: UnixStream) -> io::Result<Listener> {
        stream.set_nonblocking(true)?;
        let mut l = Listener {
            stream,
            buf: Vec::new(),
            sent: 0,
            set_up: false,
            change_state: None,
            asked: HashMap::new(),
        };
        let order = if cfg!(target_endian = "little") {
            b'l'
        } else {
            b'B'
        };
        let mut hello = vec![order, 0];
        for v in [11u16, 0, 0, 0, 0] {
            hello.extend(v.to_ne_bytes());
        }
        l.stream.write_all(&hello)?;
        Ok(l)
    }

    pub fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    /// Sends a request: its kind, its second byte and the rest.
    fn ask(&mut self, op: u8, second: u8, rest: &[u32]) -> io::Result<u16> {
        let mut m = vec![op, second];
        m.extend((rest.len() as u16 + 1).to_ne_bytes());
        rest.iter().for_each(|v| m.extend(v.to_ne_bytes()));
        self.stream.write_all(&m)?;
        self.sent = self.sent.wrapping_add(1);
        Ok(self.sent)
    }

    /// Reads what came: the classes of windows to be minimized. An error
    /// where the server is gone.
    pub fn read(&mut self) -> io::Result<Vec<String>> {
        let mut part = [0; 4096];
        loop {
            match self.stream.read(&mut part) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.buf.extend(&part[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let mut found = Vec::new();
        while let Some(len) = self.next_len()? {
            let m: Vec<u8> = self.buf.drain(..len).collect();
            if self.set_up {
                found.extend(self.message(&m)?);
            } else {
                self.start(&m)?;
            }
        }
        Ok(found)
    }

    /// How long the first message is, if all of it is here.
    fn next_len(&self) -> io::Result<Option<usize>> {
        let b = &self.buf;
        let len = if !self.set_up {
            if b.len() < 8 {
                return Ok(None);
            }
            8 + 4 * u16_at(b, 6) as usize
        } else if b.len() < 32 {
            return Ok(None);
        } else {
            // Answers and "generic" events can be longer.
            match b[0] & 0x7f {
                1 | 35 => 32 + 4 * u32_at(b, 4) as usize,
                _ => 32,
            }
        };
        if len > MOST {
            return Err(io::Error::other("an X11 message that is too long"));
        }
        Ok((b.len() >= len).then_some(len))
    }

    /// The server's first message: it has the root window's number.
    fn start(&mut self, m: &[u8]) -> io::Result<()> {
        let bad = || io::Error::other("the X server did not let the desktop in");
        if m[0] != 1 || m.len() < 40 {
            return Err(bad());
        }
        let vendor = (u16_at(m, 24) as usize).next_multiple_of(4);
        let at = 40 + vendor + 8 * m[29] as usize;
        if m.len() < at + 4 {
            return Err(bad());
        }
        let root = u32_at(m, at);
        self.set_up = true;
        // InternAtom, whose answer is the first; then the root's messages.
        let name = b"WM_CHANGE_STATE\0";
        let mut words = vec![u32::from_ne_bytes([15, 0, 0, 0])];
        if cfg!(target_endian = "big") {
            words[0] = 15 << 16;
        }
        words.extend(name.chunks(4).map(|c| u32_at(c, 0)));
        self.ask(16, 0, &words)?;
        self.ask(2, 0, &[root, 0x800, SUBSTRUCTURE_NOTIFY])?;
        Ok(())
    }

    fn message(&mut self, m: &[u8]) -> io::Result<Option<String>> {
        let number = u16_at(m, 2);
        match m[0] & 0x7f {
            0 => {
                // (The window may be gone already.)
                self.asked.remove(&number);
            }
            1 if number == 1 => self.change_state = Some(u32_at(m, 8)),
            1 if self.asked.remove(&number).is_some() => {
                let end = (32 + u32_at(m, 16) as usize).min(m.len());
                if m[1] == 8 {
                    return Ok(class_of(&m[32..end]));
                }
            }
            33 if m[1] == 32
                && Some(u32_at(m, 8)) == self.change_state
                && u32_at(m, 12) == ICONIC =>
            {
                let n = self.ask(20, 0, &[u32_at(m, 4), WM_CLASS, 0, 0, 64])?;
                self.asked.insert(n, ());
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimize_button_is_heard() {
        let (ours, mut server) = UnixStream::pair().unwrap();
        let mut l = Listener::on(ours).unwrap();
        let mut got = [0; 12];
        server.read_exact(&mut got).unwrap();
        assert_eq!(&got[2..4], &11u16.to_ne_bytes());
        // The first message: a vendor of 5 letters, one format, the root 77.
        let mut first = [0u8; 40 + 8 + 8 + 40];
        first[0] = 1;
        let words = (first.len() - 8) as u16 / 4;
        first[6..8].copy_from_slice(&words.to_ne_bytes());
        first[24..26].copy_from_slice(&5u16.to_ne_bytes());
        first[29] = 1;
        first[56..60].copy_from_slice(&77u32.to_ne_bytes());
        // (In two parts, as it may come.)
        server.write_all(&first[..50]).unwrap();
        assert!(l.read().unwrap().is_empty());
        server.write_all(&first[50..]).unwrap();
        assert!(l.read().unwrap().is_empty());
        let mut asked = [0; 24 + 16];
        server.read_exact(&mut asked).unwrap();
        assert_eq!((asked[0], &asked[8..23]), (16, &b"WM_CHANGE_STATE"[..]));
        assert_eq!((asked[24], u32_at(&asked, 28)), (2, 77));
        let mut m = [0u8; 32];
        (m[0], m[2]) = (1, 1);
        m[8..12].copy_from_slice(&300u32.to_ne_bytes());
        server.write_all(&m).unwrap();
        // The program's message, about its window 9.
        let mut m = [0u8; 32];
        (m[0], m[1]) = (33 | 0x80, 32);
        for (at, v) in [(4, 9u32), (8, 300), (12, ICONIC)] {
            m[at..at + 4].copy_from_slice(&v.to_ne_bytes());
        }
        server.write_all(&m).unwrap();
        assert!(l.read().unwrap().is_empty());
        let mut asked = [0; 24];
        server.read_exact(&mut asked).unwrap();
        assert_eq!((asked[0], u32_at(&asked, 4)), (20, 9));
        let mut m = [0u8; 32 + 16];
        (m[0], m[1]) = (1, 8);
        m[2..4].copy_from_slice(&3u16.to_ne_bytes());
        m[4..8].copy_from_slice(&4u32.to_ne_bytes());
        m[16..20].copy_from_slice(&12u32.to_ne_bytes());
        m[32..44].copy_from_slice(b"steam\0Steam\0");
        server.write_all(&m).unwrap();
        assert_eq!(l.read().unwrap(), ["Steam"]);
        drop(server);
        assert!(l.read().is_err());
    }
}
