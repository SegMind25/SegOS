//! The pictures a window hands to the desktop. KWin keeps the one it shows
//! until it gets the next, so a window with a single one would wait for it
//! for ever: a window has as many as it needs, mostly two.

use crate::segterm::Wl;
use crate::sys;
use crate::wire::Event;
use std::io;

pub struct Buffer {
    map: sys::Map,
    w: i32,
    h: i32,
    pool: u32,
    pub id: u32,
    /// The desktop has it.
    busy: bool,
}

impl Buffer {
    pub fn px(&mut self) -> &mut [u32] {
        self.map.words_mut()
    }
    fn drop(&self, wl: &mut Wl) {
        wl.send(Event::new(self.id, 0));
        wl.send(Event::new(self.pool, 1));
    }
}

#[derive(Default)]
pub struct Buffers(Vec<Buffer>);

/// More than these are not made: then the desktop is far behind.
const MOST: usize = 4;

impl Buffers {
    pub fn has(&self, id: u32) -> bool {
        self.0.iter().any(|b| b.id == id)
    }

    /// The desktop gave back buffer `id`; whether it is one of these.
    pub fn released(&mut self, id: u32) -> bool {
        let b = self.0.iter_mut().find(|b| b.id == id);
        b.map(|b| b.busy = false).is_some()
    }

    /// A buffer of that size to draw into and hand over; none while the
    /// desktop has all of them.
    pub fn take(
        &mut self,
        wl: &mut Wl,
        shm: u32,
        w: i32,
        h: i32,
    ) -> io::Result<Option<&mut Buffer>> {
        // (Those of another size go, once the desktop is done with them.)
        self.0.retain(|b| {
            let keep = b.busy || (b.w, b.h) == (w, h);
            if !keep {
                b.drop(wl);
            }
            keep
        });
        let i = match self.0.iter().position(|b| !b.busy) {
            Some(i) => i,
            None if self.0.len() >= MOST => return Ok(None),
            None => {
                self.0.push(new(wl, shm, w, h)?);
                self.0.len() - 1
            }
        };
        self.0[i].busy = true;
        Ok(Some(&mut self.0[i]))
    }

    pub fn clear(&mut self, wl: &mut Wl) {
        for b in self.0.drain(..) {
            b.drop(wl);
        }
    }
}

fn new(wl: &mut Wl, shm: u32, w: i32, h: i32) -> io::Result<Buffer> {
    let len = (w * h * 4) as usize;
    let fd = sys::memfd(len)?;
    let map = sys::Map::new(fd, len, 0, true)?;
    let (pool, id) = (wl.id(), wl.id());
    wl.send(Event::new(shm, 0).u32(pool).i32(len as i32));
    wl.flush(&[fd])?;
    sys::close_fd(fd);
    let e = Event::new(pool, 0).u32(id).i32(0).i32(w).i32(h);
    wl.send(e.i32(w * 4).u32(1)); // XRGB8888
    Ok(Buffer {
        map,
        w,
        h,
        pool,
        id,
        busy: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_waits_for_the_one_shown() {
        let (sock, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut wl = Wl {
            sock,
            next: 10,
            out: Vec::new(),
            inbuf: Vec::new(),
            fds: Vec::new(),
        };
        let mut b = Buffers::default();
        let mut take = |b: &mut Buffers, w| b.take(&mut wl, 5, w, 4).unwrap().map(|b| b.id);
        let first = take(&mut b, 4).unwrap();
        // The desktop shows the first still, as KWin does.
        let second = take(&mut b, 4).unwrap();
        assert_ne!(first, second);
        assert!(b.released(first) && !b.released(999));
        assert_eq!(take(&mut b, 4), Some(first));
        // Another size: a new one, and the old go when they are back.
        let big = take(&mut b, 8).unwrap();
        assert!(b.released(first) && b.released(second) && b.released(big));
        assert_eq!(take(&mut b, 8), Some(big));
        assert!(!b.has(first) && !b.has(second));
        for _ in 0..3 {
            assert!(take(&mut b, 8).is_some());
        }
        assert_eq!(take(&mut b, 8), None);
    }
}
