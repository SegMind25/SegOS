//! The Wayland wire format: messages of 32-bit words (object id, then
//! size << 16 | opcode, then the arguments), strings and arrays
//! length-prefixed and padded to 4 bytes, file descriptors beside the
//! bytes as SCM_RIGHTS.

/// Reads one message's arguments.
pub struct Args<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Args<'a> {
    pub fn new(b: &'a [u8]) -> Args<'a> {
        Args { b, at: 0 }
    }
    pub fn u32(&mut self) -> u32 {
        let v = self
            .b
            .get(self.at..self.at + 4)
            .map_or(0, |s| u32::from_ne_bytes(s.try_into().unwrap()));
        self.at += 4;
        v
    }
    pub fn i32(&mut self) -> i32 {
        self.u32() as i32
    }
    /// A string, without its NUL; None for a null string.
    pub fn string(&mut self) -> Option<String> {
        let len = self.u32() as usize;
        if len == 0 {
            return None;
        }
        let s = self.b.get(self.at..self.at + len - 1).unwrap_or(&[]);
        self.at += len.next_multiple_of(4);
        Some(String::from_utf8_lossy(s).into_owned())
    }
}

/// Builds one event.
pub struct Event {
    buf: Vec<u8>,
}

impl Event {
    pub fn new(obj: u32, op: u16) -> Event {
        let mut buf = Vec::with_capacity(32);
        buf.extend_from_slice(&obj.to_ne_bytes());
        buf.extend_from_slice(&(op as u32).to_ne_bytes());
        Event { buf }
    }
    pub fn u32(mut self, v: u32) -> Event {
        self.buf.extend_from_slice(&v.to_ne_bytes());
        self
    }
    pub fn i32(self, v: i32) -> Event {
        self.u32(v as u32)
    }
    /// A 24.8 fixed-point number.
    pub fn fixed(self, v: f64) -> Event {
        self.i32((v * 256.0) as i32)
    }
    pub fn string(mut self, s: &str) -> Event {
        let len = s.len() + 1;
        self.buf.extend_from_slice(&(len as u32).to_ne_bytes());
        self.buf.extend_from_slice(s.as_bytes());
        self.buf
            .resize(self.buf.len() + len.next_multiple_of(4) - s.len(), 0);
        self
    }
    pub fn array(mut self, words: &[u32]) -> Event {
        self.buf
            .extend_from_slice(&((words.len() * 4) as u32).to_ne_bytes());
        for w in words {
            self.buf.extend_from_slice(&w.to_ne_bytes());
        }
        self
    }
    pub fn finish(mut self) -> Vec<u8> {
        let size = self.buf.len() as u32;
        let op = u32::from_ne_bytes(self.buf[4..8].try_into().unwrap());
        self.buf[4..8].copy_from_slice(&(size << 16 | op).to_ne_bytes());
        self.buf
    }
}

/// Splits whole messages off the front of `buf`: (object, opcode,
/// arguments) and how many bytes they took.
pub fn messages(buf: &[u8]) -> (Vec<(u32, u16, Vec<u8>)>, usize) {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= buf.len() {
        let obj = u32::from_ne_bytes(buf[at..at + 4].try_into().unwrap());
        let w = u32::from_ne_bytes(buf[at + 4..at + 8].try_into().unwrap());
        let size = (w >> 16) as usize;
        if size < 8 || at + size > buf.len() {
            break;
        }
        out.push((obj, (w & 0xffff) as u16, buf[at + 8..at + size].to_vec()));
        at += size;
    }
    (out, at)
}
