//! Gets pictures out of the graphics card's memory. The processor can
//! read some cards' buffers itself, others only slowly, and of some it
//! sees nothing: then the card has to copy them. A program of its own,
//! `segcopy`, does that with OpenGL, so that the driver's memory and its faults stay
//! there. It is started when a program shows its first such picture.

use crate::sys::{self, Map, POLLIN, PollFd};
use segcopy::{ADD, COPY, DROP, KNOW, MAKE, STRETCH, WORDS};
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// A buffer of the card's.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub fd: RawFd,
    pub w: i32,
    pub h: i32,
    pub offset: usize,
    pub stride: usize,
    pub format: u32,
    pub modifier: u64,
    /// The buffer as the processor sees it, if it can.
    pub map: Option<&'a Map>,
}

/// Where a buffer's copies go: rows of `w` pixels without gaps.
pub struct Slot {
    id: u32,
    pub map: Map,
    dead: Rc<RefCell<Vec<u32>>>,
}

/// A buffer the card's process knows, to draw from or into.
pub struct Known {
    id: u32,
    dead: Rc<RefCell<Vec<u32>>>,
}

impl Drop for Known {
    fn drop(&mut self) {
        self.dead.borrow_mut().push(self.id);
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.dead.borrow_mut().push(self.id);
    }
}

enum State {
    Idle,
    /// Started; whether it can do it is not known yet.
    Starting(Child, UnixStream, Duration),
    Works(Child, UnixStream),
    /// The processor reads the buffers itself: there is no other way.
    Off,
}

pub struct Copier {
    node: Option<PathBuf>,
    state: State,
    next: u32,
    dead: Rc<RefCell<Vec<u32>>>,
    /// Whether the processor sees what the card draws was found out.
    settled: bool,
    /// It does, and as fast: it reads those whose layout is told itself.
    direct: bool,
}

impl Copier {
    pub fn new(node: Option<PathBuf>) -> Copier {
        Copier {
            state: if node.is_some() {
                State::Idle
            } else {
                State::Off
            },
            node,
            next: 1,
            dead: Rc::default(),
            settled: false,
            direct: false,
        }
    }

    /// Whether the card may be able to copy.
    pub fn on(&self) -> bool {
        !matches!(self.state, State::Off)
    }

    /// Starts the process if it was not: it takes a moment to be ready.
    pub fn start(&mut self) {
        let (State::Idle, Some(node)) = (&self.state, &self.node) else {
            return;
        };
        let begin = || -> io::Result<State> {
            let (ours, theirs) = UnixStream::pair()?;
            sys::set_cloexec(theirs.as_raw_fd(), false)?;
            let mut c = Command::new(std::env::current_exe()?.with_file_name("segcopy"));
            c.arg(node);
            c.arg(theirs.as_raw_fd().to_string());
            Ok(State::Starting(c.spawn()?, ours, Duration::from_secs(2)))
        };
        self.state = begin().unwrap_or_else(|e| {
            eprintln!("segdesk: copying with the graphics card: {e}");
            State::Off
        });
    }

    /// Tells the card's process of a buffer, for `stretch`.
    pub fn know(&mut self, s: &Source) -> Option<Known> {
        let State::Works(_, sock) = &self.state else {
            return None;
        };
        let id = self.next;
        self.next += 1;
        tell(sock, about(KNOW, id, s), &[s.fd]).ok()?;
        Some(Known {
            id,
            dead: self.dead.clone(),
        })
    }

    /// Has the card make a buffer for `stretch` to draw into: it, its file
    /// and its stride.
    pub fn make(&mut self, w: i32, h: i32) -> Option<(Known, RawFd, usize)> {
        let State::Works(_, sock) = &self.state else {
            return None;
        };
        let id = self.next;
        self.next += 1;
        tell(sock, [MAKE, id, w as u32, h as u32, 0, 0, 0, 0, 0], &[]).ok()?;
        let mut p = [PollFd {
            fd: sock.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        let (mut said, mut fds) = ([0; 5], Vec::new());
        let come = sys::wait(&mut p, 2000).is_ok_and(|n| n > 0);
        let n = come.then(|| sys::recv_with_fds(sock.as_raw_fd(), &mut said, &mut fds));
        let known = Known {
            id,
            dead: self.dead.clone(),
        };
        match (n, fds.pop()) {
            (Some(Ok(5)), Some(fd)) if said[0] == 1 => {
                let stride = u32::from_ne_bytes([said[1], said[2], said[3], said[4]]);
                Some((known, fd, stride as usize))
            }
            (Some(Ok(5)), None) => None,
            // Its answers cannot be told apart any more.
            _ => {
                self.stop();
                None
            }
        }
    }

    /// Has the card draw one buffer into all of the other. False if it
    /// does not.
    pub fn stretch(&mut self, from: &Known, to: &Known) -> bool {
        let State::Works(_, sock) = &self.state else {
            return false;
        };
        let dead = std::mem::take(&mut *self.dead.borrow_mut());
        for id in dead {
            let _ = tell(sock, [DROP, id, 0, 0, 0, 0, 0, 0, 0], &[]);
        }
        let done = tell(sock, [STRETCH, from.id, to.id, 0, 0, 0, 0, 0, 0], &[])
            .and_then(|_| answer(sock, Duration::from_secs(2)));
        done.unwrap_or_else(|e| {
            eprintln!("segdesk: copying with the graphics card: {e}");
            self.stop();
            false
        })
    }

    fn stop(&mut self) {
        if let State::Starting(mut c, ..) | State::Works(mut c, _) =
            std::mem::replace(&mut self.state, State::Off)
        {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Has the card copy a buffer into its slot, which is made the first
    /// time. False: the processor is to read the buffer itself.
    pub fn fetch(&mut self, slot: &mut Option<Slot>, s: &Source) -> bool {
        if self.direct && s.modifier == 0 {
            return false;
        }
        self.start();
        if let State::Starting(_, sock, patience) = &mut self.state {
            // The first picture waits for it a little; later ones do not,
            // so that a slow driver does not stop the desktop.
            let mut p = [PollFd {
                fd: sock.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            }];
            let most = std::mem::take(patience).as_millis() as i32;
            if !sys::wait(&mut p, most).is_ok_and(|n| n > 0) {
                return false;
            }
            let ready = answer(sock, Duration::from_secs(1)).unwrap_or(false);
            match std::mem::replace(&mut self.state, State::Off) {
                State::Starting(c, sock, _) if ready => {
                    say("the card copies the programs' pictures");
                    self.state = State::Works(c, sock);
                }
                State::Starting(mut c, ..) => {
                    say("the card cannot copy pictures; the processor reads them");
                    let _ = c.kill();
                    let _ = c.wait();
                }
                _ => {}
            }
        }
        let State::Works(_, sock) = &self.state else {
            return false;
        };
        // What the processor sees, before the card copies: that may bring
        // the picture over for the processor as well.
        let told = s.modifier == 0 && !self.settled;
        let own = slot.as_ref().filter(|_| told).and_then(|slot| {
            let began = Instant::now();
            let read = read(s)?;
            Some((read, began.elapsed(), slot.map.bytes().to_vec()))
        });
        let began = Instant::now();
        let dead = std::mem::take(&mut *self.dead.borrow_mut());
        for id in dead {
            let _ = tell(sock, [DROP, id, 0, 0, 0, 0, 0, 0, 0], &[]);
        }
        let done = (|| -> io::Result<bool> {
            if slot.is_none() {
                let len = s.w as usize * s.h as usize * 4;
                let fd = sys::memfd(len)?;
                let id = self.next;
                self.next += 1;
                let map = Map::new(fd, len, 0, false);
                let sent = tell(sock, about(ADD, id, s), &[s.fd, fd]);
                sys::close_fd(fd);
                sent?;
                let dead = self.dead.clone();
                *slot = Some(Slot {
                    id,
                    map: map?,
                    dead,
                });
            }
            let id = slot.as_ref().map_or(0, |s| s.id);
            tell(sock, [COPY, id, 0, 0, 0, 0, 0, 0, 0], &[])?;
            answer(sock, Duration::from_secs(2))
        })();
        match done {
            Ok(true) => {}
            // Only this buffer: the others are still copied.
            Ok(false) => return false,
            Err(e) => {
                eprintln!("segdesk: copying with the graphics card: {e}");
                self.stop();
                return false;
            }
        }
        // Is there a need for it? A picture tells that is another than the
        // last one in this buffer.
        let took = began.elapsed();
        if let (Some(slot), Some((read, needed, last))) = (&slot, own)
            && !same(slot.map.bytes(), &last)
        {
            self.settled = true;
            let right = same(slot.map.bytes(), &read);
            say(&format!(
                "the processor sees {} picture; it needs {needed:?}, the card {took:?}",
                if right { "the same" } else { "another" }
            ));
            self.direct = right && needed <= took;
        }
        true
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A message about a new buffer.
fn about(what: u32, id: u32, s: &Source) -> [u32; WORDS] {
    [
        what,
        id,
        s.w as u32,
        s.h as u32,
        s.offset as u32,
        s.stride as u32,
        s.format,
        s.modifier as u32,
        (s.modifier >> 32) as u32,
    ]
}

fn say(what: &str) {
    eprintln!("segdesk: {what}");
}

/// A buffer's pixels as the processor sees them.
fn read(s: &Source) -> Option<Vec<u8>> {
    let line = s.w as usize * 4;
    let mut out = Vec::with_capacity(line * s.h as usize);
    let _ = sys::dmabuf_sync(s.fd, true);
    let rows = s.map?.bytes().get(s.offset..)?.chunks(s.stride);
    for r in rows.take(s.h as usize) {
        out.extend_from_slice(r.get(..line)?);
    }
    let _ = sys::dmabuf_sync(s.fd, false);
    Some(out)
}

/// Whether two pictures are the same. (The fourth byte is not a colour
/// where there is no alpha.)
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut all = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter());
    a.len() == b.len() && all.all(|(a, b)| a[..3] == b[..3])
}

fn tell(mut sock: &UnixStream, words: [u32; WORDS], fds: &[RawFd]) -> io::Result<()> {
    let data: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let n = sys::send_with_fds(sock.as_raw_fd(), &data, fds)?;
    sock.write_all(&data[n..])
}

/// Waits for the process to say whether it did what it was told.
fn answer(mut sock: &UnixStream, most: Duration) -> io::Result<bool> {
    let mut b = [0u8; 1];
    let _ = sock.set_read_timeout(Some(most));
    sock.read_exact(&mut b)?;
    Ok(b[0] == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_read_without_their_gaps() {
        // Two rows of two pixels, 12 bytes apart, after 4 bytes.
        let fd = sys::memfd(4096).unwrap();
        let mut map = Map::new(fd, 4096, 0, true).unwrap();
        for (i, b) in map.bytes_mut()[4..28].iter_mut().enumerate() {
            *b = i as u8;
        }
        let from = Source {
            fd,
            w: 2,
            h: 2,
            offset: 4,
            stride: 12,
            format: 0,
            modifier: 0,
            map: Some(&map),
        };
        let got = read(&from).unwrap();
        assert_eq!(
            got,
            [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]
        );
        let mut other = got.clone();
        other[3] = 99;
        assert!(same(&got, &other));
        other[4] = 99;
        assert!(!same(&got, &other));
        sys::close_fd(fd);
    }
}
