//! Tells the system's login service (logind's D-Bus interface, elogind's
//! too) that somebody has logged in. Other services ask it who sits at the
//! machine: that one may choose the network or suspend without a password.
//! It also makes the user's directory in /run/user. SegOS's own kernel has
//! no such service, and does without.

use crate::sys::{self, POLLIN, PollFd};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

const SOCKET: &str = "/run/dbus/system_bus_socket";
const PATIENCE: Duration = Duration::from_secs(10);

/// The parts of a D-Bus message, put together.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }
    fn u32(&mut self, v: u32) {
        self.align(4);
        self.0.extend(v.to_le_bytes());
    }
    /// A string, or an object path.
    fn text(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }
    fn signature(&mut self, s: &str) {
        self.0.push(s.len() as u8);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }
}

struct Call<'a> {
    to: &'a str,
    path: &'a str,
    interface: &'a str,
    name: &'a str,
    signature: &'a str,
}

/// A method call as bytes.
fn message(serial: u32, c: &Call, body: &Body) -> Vec<u8> {
    let mut fields = Body::default();
    let mut field = |code: u8, kind: &str, value: &str| {
        if !value.is_empty() {
            fields.align(8);
            fields.0.push(code);
            fields.signature(kind);
            match kind {
                "g" => fields.signature(value),
                _ => fields.text(value),
            }
        }
    };
    field(1, "o", c.path);
    field(2, "s", c.interface);
    field(3, "s", c.name);
    field(6, "s", c.to);
    field(8, "g", c.signature);
    let mut m = Body(vec![b'l', 1, 0, 1]);
    m.u32(body.0.len() as u32);
    m.u32(serial);
    m.u32(fields.0.len() as u32);
    m.0.extend(fields.0);
    m.align(8);
    m.0.extend(&body.0);
    m.0
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// A message's length, once its first 16 bytes are there.
fn length(b: &[u8]) -> Option<usize> {
    let (body, fields) = (u32_at(b, 4)? as usize, u32_at(b, 12)? as usize);
    Some((16 + fields).next_multiple_of(8) + body)
}

fn other(s: impl Into<String>) -> io::Error {
    io::Error::other(s.into())
}

struct Bus {
    stream: UnixStream,
    got: Vec<u8>,
    fds: Vec<OwnedFd>,
    until: Instant,
}

impl Bus {
    fn open() -> io::Result<Bus> {
        let mut stream = UnixStream::connect(SOCKET)?;
        stream.set_read_timeout(Some(PATIENCE))?;
        let uid: String = segauth::caller()
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        for (say, want) in [
            (format!("\0AUTH EXTERNAL {uid}\r\n"), "OK"),
            ("NEGOTIATE_UNIX_FD\r\n".into(), "AGREE_UNIX_FD"),
        ] {
            stream.write_all(say.as_bytes())?;
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n") {
                let mut b = [0];
                stream.read_exact(&mut b)?;
                line.push(b[0]);
            }
            if !line.starts_with(want.as_bytes()) {
                return Err(other("the system bus refuses"));
            }
        }
        stream.write_all(b"BEGIN\r\n")?;
        Ok(Bus {
            stream,
            got: Vec::new(),
            fds: Vec::new(),
            until: Instant::now() + PATIENCE,
        })
    }

    /// The next message.
    fn next(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(n) = length(&self.got)
                && self.got.len() >= n
            {
                let rest = self.got.split_off(n);
                return Ok(std::mem::replace(&mut self.got, rest));
            }
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let fd = self.stream.as_raw_fd();
            let mut wait = [PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            }];
            sys::wait(&mut wait, left.as_millis() as i32 + 1)?;
            if wait[0].revents == 0 {
                continue;
            }
            let (mut buf, mut fds) = ([0u8; 4096], Vec::new());
            let n = sys::recv_with_fds(fd, &mut buf, &mut fds)?;
            // SAFETY: just received, nobody else's.
            let fds = fds.into_iter().map(|f| unsafe { OwnedFd::from_raw_fd(f) });
            self.fds.extend(fds);
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.got.extend(&buf[..n]);
        }
    }
}

/// Makes this process the first of a session of `uid`'s at the screen, on
/// virtual terminal `vt`. The session lasts until what it gives is closed.
pub fn session(uid: u32, vt: u32) -> io::Result<OwnedFd> {
    let mut bus = Bus::open()?;
    let hello = Call {
        to: "org.freedesktop.DBus",
        path: "/org/freedesktop/DBus",
        interface: "org.freedesktop.DBus",
        name: "Hello",
        signature: "",
    };
    let create = Call {
        to: "org.freedesktop.login1",
        path: "/org/freedesktop/login1",
        interface: "org.freedesktop.login1.Manager",
        name: "CreateSession",
        signature: "uusssssussbssa(sv)",
    };
    let mut body = Body::default();
    body.u32(uid);
    body.u32(std::process::id());
    for s in ["segdesk", "wayland", "user", "SegOS", "seat0"] {
        body.text(s);
    }
    body.u32(vt);
    body.text(""); // the terminal
    body.text(""); // X11's display
    body.u32(0); // not from another machine
    body.text("");
    body.text("");
    body.u32(0); // no more properties
    body.align(8);
    const SERIAL: u32 = 2;
    bus.stream
        .write_all(&message(1, &hello, &Body::default()))?;
    bus.stream.write_all(&message(SERIAL, &create, &body))?;
    loop {
        let m = bus.next()?;
        let header = m.get(16..).unwrap_or_default();
        let fields = u32_at(&m, 12).unwrap_or(0) as usize;
        let header = &header[..fields.min(header.len())];
        // REPLY_SERIAL: field 5, of type u.
        let answers = [&[5, 1, b'u', 0][..], &SERIAL.to_le_bytes()].concat();
        if !header.chunks(8).any(|f| f == answers) {
            continue;
        }
        const RETURN: u8 = 2;
        if m[1] == RETURN {
            return bus.fds.pop().ok_or(other("no descriptor came"));
        }
        // An error begins with its text.
        let at = (16 + fields).next_multiple_of(8);
        let len = u32_at(&m, at).unwrap_or(0) as usize;
        let why = m.get(at + 4..at + 4 + len).unwrap_or_default();
        return Err(other(String::from_utf8_lossy(why)));
    }
}

/// Whether there is such a service.
pub fn exists() -> bool {
    std::path::Path::new(SOCKET).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_bytes() {
        let call = Call {
            to: "a.b",
            path: "/a",
            interface: "a.b",
            name: "C",
            signature: "us",
        };
        let mut body = Body::default();
        body.u32(7);
        body.text("hi");
        let m = message(3, &call, &body);
        assert_eq!(&m[..4], b"l\x01\0\x01");
        assert_eq!(u32_at(&m, 8), Some(3));
        assert_eq!(length(&m), Some(m.len()));
        // Each header field starts at a multiple of 8.
        assert_eq!(&m[16..27], b"\x01\x01o\0\x02\0\0\0/a\0");
        assert_eq!(m[32], 2);
        assert_eq!(&m[m.len() - 11..], b"\x07\0\0\0\x02\0\0\0hi\0");
    }
}
