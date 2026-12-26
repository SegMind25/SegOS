//! D-Bus as far as the desktop speaks it: messages put together and read,
//! over the system's bus (for the login service) and the session's (for
//! notifications).

use crate::sys::{self, POLLIN, PollFd};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

pub const PATIENCE: Duration = Duration::from_secs(10);

pub const CALL: u8 = 1;
pub const RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

/// The parts of a D-Bus message, put together.
#[derive(Default)]
pub struct Body(pub Vec<u8>);

impl Body {
    pub fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }
    pub fn u32(&mut self, v: u32) {
        self.align(4);
        self.0.extend(v.to_le_bytes());
    }
    /// A string, or an object path.
    pub fn text(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }
    pub fn signature(&mut self, s: &str) {
        self.0.push(s.len() as u8);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }
}

pub struct Call<'a> {
    pub to: &'a str,
    pub path: &'a str,
    pub interface: &'a str,
    pub name: &'a str,
    pub signature: &'a str,
}

/// A method call as bytes.
pub fn message(serial: u32, c: &Call, body: &Body) -> Vec<u8> {
    any(CALL, serial, c, None, body)
}

/// The same message, saying that a file comes with it.
pub fn with_file(m: &[u8]) -> Vec<u8> {
    let len = u32_at(m, 12).unwrap_or(0) as usize;
    let end = (16 + len).next_multiple_of(8);
    let mut head = Body(m[..16 + len].to_vec());
    head.align(8);
    head.0.push(9);
    head.signature("u");
    head.u32(1);
    let len = (head.0.len() - 16) as u32;
    head.0[12..16].copy_from_slice(&len.to_le_bytes());
    head.align(8);
    head.0.extend(&m[end..]);
    head.0
}

/// The answer that a call failed.
pub fn error(serial: u32, c: &Call, answers: u32, body: &Body) -> Vec<u8> {
    const NAME: &str = "org.freedesktop.DBus.Error.UnknownMethod";
    put(ERROR, serial, c, Some(answers), NAME, body)
}

/// A message of kind `kind`, an answer to the call `answers` if to any.
pub fn any(kind: u8, serial: u32, c: &Call, answers: Option<u32>, body: &Body) -> Vec<u8> {
    put(kind, serial, c, answers, "", body)
}

fn put(kind: u8, serial: u32, c: &Call, answers: Option<u32>, error: &str, body: &Body) -> Vec<u8> {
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
    field(4, "s", error);
    field(6, "s", c.to);
    field(8, "g", c.signature);
    if let Some(n) = answers {
        fields.align(8);
        fields.0.push(5);
        fields.signature("u");
        fields.u32(n);
    }
    let mut m = Body(vec![b'l', kind, 0, 1]);
    m.u32(body.0.len() as u32);
    m.u32(serial);
    m.u32(fields.0.len() as u32);
    m.0.extend(fields.0);
    m.align(8);
    m.0.extend(&body.0);
    m.0
}

pub fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// A message's length, once its first 16 bytes are there.
pub fn length(b: &[u8]) -> Option<usize> {
    let (body, fields) = (u32_at(b, 4)? as usize, u32_at(b, 12)? as usize);
    Some((16 + fields).next_multiple_of(8) + body)
}

pub fn other(s: impl Into<String>) -> io::Error {
    io::Error::other(s.into())
}

pub struct Bus {
    pub stream: UnixStream,
    got: Vec<u8>,
    pub fds: Vec<OwnedFd>,
    pub until: Instant,
}

impl Bus {
    /// Joins the bus at this socket.
    pub fn open(socket: &str) -> io::Result<Bus> {
        let mut stream = UnixStream::connect(socket)?;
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
    pub fn next(&mut self) -> io::Result<Vec<u8>> {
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

/// What a message holds, read in order.
pub struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, at: 0 }
    }
    pub fn align(&mut self, to: usize) {
        self.at = self.at.next_multiple_of(to);
    }
    fn byte(&mut self) -> Option<u8> {
        self.at += 1;
        self.b.get(self.at - 1).copied()
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.align(4);
        self.at += 4;
        u32_at(self.b, self.at - 4)
    }
    /// The next `n` bytes, as far as they are there.
    pub fn rest(&mut self, n: usize) -> &'a [u8] {
        let end = self.at.saturating_add(n).min(self.b.len());
        let s = self.b.get(self.at..end).unwrap_or_default();
        self.at = end;
        s
    }
    pub fn more(&self) -> bool {
        self.at < self.b.len()
    }
    fn some(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    /// A string, or an object path.
    pub fn text(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        let s = String::from_utf8_lossy(self.some(n)?).into_owned();
        self.at += 1;
        Some(s)
    }
    pub fn signature(&mut self) -> Option<String> {
        let n = self.byte()? as usize;
        let s = String::from_utf8_lossy(self.some(n)?).into_owned();
        self.at += 1;
        Some(s)
    }
    pub fn texts(&mut self) -> Option<Vec<String>> {
        let end = self.u32()? as usize + self.at;
        let mut out = Vec::new();
        while self.at < end {
            out.push(self.text()?);
        }
        Some(out)
    }
    /// A variant that holds a text or a number; others end the reading.
    pub fn value(&mut self) -> Option<Value> {
        Some(match self.signature()?.as_str() {
            "s" | "o" => Value::Text(self.text()?),
            "u" | "i" | "b" => Value::Number(self.u32()?),
            "y" => Value::Number(self.byte()? as u32),
            _ => return None,
        })
    }
}

/// Any value there is, whatever its kind; a variant is what it holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Any {
    Text(String),
    Number(i64),
    Bytes(Vec<u8>),
    /// An array's or a structure's; a dictionary's are pairs.
    List(Vec<Any>),
}

impl Any {
    pub fn text(&self) -> Option<&str> {
        match self {
            Any::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn number(&self) -> Option<i64> {
        match self {
            Any::Number(n) => Some(*n),
            _ => None,
        }
    }
    pub fn list(&self) -> &[Any] {
        match self {
            Any::List(l) => l,
            _ => &[],
        }
    }
    /// What a dictionary has under `key`.
    pub fn get(&self, key: &str) -> Option<&Any> {
        let pair = |p: &&Any| p.list().first().and_then(Any::text) == Some(key);
        self.list().iter().find(pair)?.list().get(1)
    }
}

/// How the values of a kind are aligned.
fn alignment(kind: u8) -> usize {
    match kind {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 4,
    }
}

impl Reader<'_> {
    /// Everything that a body with this signature holds.
    pub fn all(&mut self, signature: &str) -> Option<Vec<Any>> {
        let (s, mut at) = (signature.as_bytes(), 0);
        let mut out = Vec::new();
        while at < s.len() {
            out.push(self.any(s, &mut at, 0)?);
        }
        Some(out)
    }

    /// The value whose kind is at `at` in `s`, which goes past it.
    fn any(&mut self, s: &[u8], at: &mut usize, deep: u32) -> Option<Any> {
        let kind = *s.get(*at)?;
        *at += 1;
        if deep > 40 {
            return None;
        }
        self.align(alignment(kind));
        let mut whole = |n: usize| {
            let b = self.some(n)?;
            let mut all = [0; 8];
            all[..n].copy_from_slice(b);
            Some(u64::from_le_bytes(all))
        };
        Some(match kind {
            b'y' => Any::Number(whole(1)? as i64),
            b'n' => Any::Number(whole(2)? as i16 as i64),
            b'q' => Any::Number(whole(2)? as i64),
            b'i' => Any::Number(whole(4)? as i32 as i64),
            b'b' | b'u' | b'h' => Any::Number(whole(4)? as i64),
            b'x' | b't' => Any::Number(whole(8)? as i64),
            b'd' => Any::Number(f64::from_bits(whole(8)?) as i64),
            b's' | b'o' => Any::Text(self.text()?),
            b'g' => Any::Text(self.signature()?),
            b'v' => {
                let inner = self.signature()?;
                self.any(inner.as_bytes(), &mut 0, deep + 1)?
            }
            b'(' | b'{' => {
                let end = if kind == b'(' { b')' } else { b'}' };
                let mut l = Vec::new();
                while *s.get(*at)? != end {
                    l.push(self.any(s, at, deep + 1)?);
                }
                *at += 1;
                Any::List(l)
            }
            b'a' => {
                let len = self.u32()? as usize;
                let first = *s.get(*at)?;
                self.align(alignment(first));
                let end = self.at.checked_add(len).filter(|&e| e <= self.b.len())?;
                let start = *at;
                *at = after(s, start)?;
                if first == b'y' {
                    return Some(Any::Bytes(self.some(len)?.to_vec()));
                }
                let mut l = Vec::new();
                while self.at < end {
                    l.push(self.any(s, &mut start.clone(), deep + 1)?);
                }
                Any::List(l)
            }
            _ => return None,
        })
    }
}

/// Where the kind that begins at `at` ends.
fn after(s: &[u8], mut at: usize) -> Option<usize> {
    let mut open = 0;
    loop {
        match *s.get(at)? {
            b'a' => {
                at += 1;
                continue;
            }
            b'(' | b'{' => open += 1,
            b')' | b'}' => open -= 1,
            _ => {}
        }
        at += 1;
        if open <= 0 {
            return Some(at);
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Value {
    Text(String),
    Number(u32),
}

/// A message's head, as far as an answer needs it.
#[derive(Debug, Default)]
pub struct Head {
    pub kind: u8,
    pub serial: u32,
    pub path: String,
    pub interface: String,
    pub name: String,
    pub sender: String,
    pub answers: u32,
    /// What the body holds.
    pub signature: String,
}

/// A whole message's head and body (of little-endian machines only).
pub fn open(m: &[u8]) -> Option<(Head, &[u8])> {
    if m.first() != Some(&b'l') {
        return None;
    }
    let mut h = Head {
        kind: *m.get(1)?,
        serial: u32_at(m, 8)?,
        ..Head::default()
    };
    let end = 16 + u32_at(m, 12)? as usize;
    let mut r = Reader::new(m);
    r.at = 16;
    while r.at < end {
        r.align(8);
        let code = r.byte()?;
        if code == 8 {
            // The body's signature.
            r.signature()?;
            h.signature = r.signature()?;
            continue;
        }
        match (code, r.value()?) {
            (1, Value::Text(s)) => h.path = s,
            (2, Value::Text(s)) => h.interface = s,
            (3, Value::Text(s)) => h.name = s,
            (7, Value::Text(s)) => h.sender = s,
            (5, Value::Number(n)) => h.answers = n,
            _ => {}
        }
    }
    Some((h, m.get(end.next_multiple_of(8)..)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_any_kind() {
        // A tray's: a dictionary of variants, and pictures in one of them.
        let mut b = Body::default();
        b.u32(0);
        b.align(8);
        b.text("Title");
        b.signature("s");
        b.text("Steam");
        b.align(8);
        b.text("Pixmap");
        b.signature("a(iiay)");
        b.align(4);
        let at = b.0.len();
        b.u32(0);
        b.align(8);
        let from = b.0.len();
        b.u32(1);
        b.u32(1);
        b.u32(4);
        b.0.extend([255, 1, 2, 3]);
        let n = (b.0.len() - from) as u32;
        b.0[at..at + 4].copy_from_slice(&n.to_le_bytes());
        let n = (b.0.len() - 8) as u32;
        b.0[..4].copy_from_slice(&n.to_le_bytes());
        b.u32(-5i32 as u32);
        let all = Reader::new(&b.0).all("a{sv}i").unwrap();
        assert_eq!(all[0].get("Title").and_then(Any::text), Some("Steam"));
        let p = all[0].get("Pixmap").unwrap().list()[0].list();
        assert_eq!(p[2], Any::Bytes(vec![255, 1, 2, 3]));
        assert_eq!(all[1].number(), Some(-5));
        // What is cut off is not read.
        assert_eq!(Reader::new(&b.0[..30]).all("a{sv}i"), None);
    }

    #[test]
    fn written_and_read() {
        let c = Call {
            to: ":1.5",
            path: "/a/b",
            interface: "a.B",
            name: "Go",
            signature: "sas",
        };
        let mut b = Body::default();
        b.text("h\u{e9}");
        b.u32(16);
        b.text("one");
        b.text("two");
        let m = any(RETURN, 9, &c, Some(77), &b);
        assert_eq!(length(&m), Some(m.len()));
        let (h, body) = open(&m).unwrap();
        assert_eq!((h.kind, h.serial, h.answers), (RETURN, 9, 77));
        assert_eq!((h.path.as_str(), h.name.as_str()), ("/a/b", "Go"));
        let mut r = Reader::new(body);
        assert_eq!(r.text().unwrap(), "h\u{e9}");
        assert_eq!(r.texts().unwrap(), ["one", "two"]);
        assert_eq!(r.u32(), None);
    }
}
