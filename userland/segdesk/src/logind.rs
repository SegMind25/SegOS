//! Tells the system's login service (logind's D-Bus interface, elogind's
//! too) that somebody has logged in. Other services ask it who sits at the
//! machine: that one may choose the network or suspend without a password.
//! It also makes the user's directory in /run/user. SegOS's own kernel has
//! no such service, and does without.

use crate::bus::{Body, Bus, Call, RETURN, message, other, u32_at};
use std::io::{self, Write};
use std::os::fd::OwnedFd;

const SOCKET: &str = "/run/dbus/system_bus_socket";
/// Makes this process the first of a session of `uid`'s at the screen, on
/// virtual terminal `vt`. The session lasts until what it gives is closed.
/// `kind` is "wayland" or "x11".
pub fn session(uid: u32, vt: u32, kind: &str, desktop: &str) -> io::Result<OwnedFd> {
    let mut bus = Bus::open(SOCKET)?;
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
    for s in ["segdesk", kind, "user", desktop, "seat0"] {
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
    use crate::bus::length;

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
