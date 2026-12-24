//! What is copied and dragged between programs, from the desktop's side:
//! the clipboard outlives the program it was copied in and remembers the
//! last texts, and what is dragged is brought to the window under it.

use crate::desk::{Cid, Desk, Kind, SKey};
use crate::sys::{self, POLLIN, PollFd};
use crate::wire::Event;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::sync::{Arc, Mutex};

/// The desktop itself, where a client's number is asked for.
pub const DESK: Cid = 0;
/// No more than this is kept of what was copied.
const MOST: usize = 32 << 20;
/// How many texts are remembered, and how long one may be.
const TEXTS: usize = 20;
const LONG: usize = 64 << 10;

pub const TEXT: [&str; 4] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "TEXT",
];
const IMAGE: &str = "image/png";

/// Something copied: the types it is given as, and it.
#[derive(Clone)]
pub struct Copied {
    pub types: Vec<String>,
    pub data: Arc<Vec<u8>>,
    /// The client and source it came from.
    of: (Cid, u32),
}

#[derive(Default)]
pub struct Held {
    pub now: Option<Copied>,
    /// The last texts, the newest first.
    pub texts: Vec<String>,
}

pub type Shared = Arc<Mutex<Held>>;

/// Something on its way with the pointer.
#[derive(Clone, Debug)]
pub struct Carried {
    pub c: Cid,
    /// The data source; 0 for one that only means something to `c`.
    pub source: u32,
    pub icon: Option<SKey>,
    /// The window it is over, and the offer that was made to it.
    pub over: Option<SKey>,
    pub offer: u32,
    /// The window takes it, and how: 1 copy, 2 move, 4 ask.
    pub taken: bool,
    pub action: u32,
    /// What its program allows.
    pub allowed: u32,
}

impl Held {
    fn remember(&mut self, text: &str) {
        if text.trim().is_empty() || text.len() > LONG {
            return;
        }
        self.texts.retain(|t| t != text);
        self.texts.insert(0, text.into());
        self.texts.truncate(TEXTS);
    }
}

/// All that comes through `r`, unless it is too much or takes too long.
fn all_of(mut r: impl Read + AsRawFd) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = vec![0u8; 65536];
    loop {
        let mut p = [PollFd {
            fd: r.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        if sys::wait(&mut p, 5000).ok()? == 0 || data.len() > MOST {
            return None;
        }
        match r.read(&mut buf).ok()? {
            0 => return Some(data),
            n => data.extend_from_slice(&buf[..n]),
        }
    }
}

impl Desk {
    /// Takes a copy of what was just put on the clipboard.
    pub fn keep_selection(&mut self) {
        let Some((c, s)) = self.selection.filter(|s| s.0 != DESK) else {
            return;
        };
        let Some(types) = self.clients.get(&c).and_then(|cl| cl.sources.get(&s)) else {
            return;
        };
        let has = |t: &str| types.iter().any(|x| x == t);
        // A password manager says that it is a secret.
        if has("x-kde-passwordManagerHint") {
            self.held.lock().unwrap().now = None;
            return;
        }
        let text = TEXT.into_iter().find(|t| has(t));
        let Some(ty) = text.or(has(IMAGE).then_some(IMAGE)) else {
            return;
        };
        let Ok((r, w)) = std::io::pipe() else { return };
        let w = w.into_raw_fd();
        let Some(cl) = self.clients.get_mut(&c) else {
            return;
        };
        cl.send(Event::new(s, 1).string(ty));
        cl.outfds.push(w);
        cl.closefds.push(w);
        let held = self.held.clone();
        std::thread::spawn(move || {
            let Some(data) = all_of(r).filter(|d| !d.is_empty()) else {
                return;
            };
            let mut held = held.lock().unwrap();
            if text.is_some() {
                held.remember(&String::from_utf8_lossy(&data));
            }
            held.now = Some(Copied {
                types: match text {
                    Some(_) => TEXT.map(String::from).into(),
                    None => vec![IMAGE.into()],
                },
                data: Arc::new(data),
                of: (c, s),
            });
        });
    }

    /// The program whose copy the clipboard held is gone: the desktop has
    /// it, if it is what it kept.
    pub fn selection_lost(&mut self) {
        let of = self.selection;
        let held = self.held.lock().unwrap().now.as_ref().map(|n| n.of);
        self.selection = (of.is_some() && of == held).then_some((DESK, 0));
        if let Some(f) = self.focus {
            self.offer_selection(f.c);
        }
    }

    /// Puts something of the desktop's own on the clipboard.
    fn hold(&mut self, types: Vec<String>, data: Vec<u8>) {
        let copied = Copied {
            types,
            data: Arc::new(data),
            of: (DESK, 0),
        };
        // (Its last owner is told that it no longer is.)
        self.select(None);
        self.held.lock().unwrap().now = Some(copied);
        self.selection = Some((DESK, 0));
        if let Some(f) = self.focus {
            self.offer_selection(f.c);
        }
    }

    pub fn hold_text(&mut self, text: &str) {
        self.held.lock().unwrap().remember(text);
        self.hold(TEXT.map(String::from).into(), text.into());
    }

    pub fn hold_picture(&mut self, png: Vec<u8>) {
        self.hold(vec![IMAGE.into()], png);
    }

    /// Writes what the desktop holds to `fd`, and closes it.
    pub fn give(&self, fd: i32) {
        // SAFETY: just received from a client, nobody else's.
        let mut to = unsafe { File::from_raw_fd(fd) };
        let now = self.held.lock().unwrap().now.clone();
        if let Some(n) = now {
            // The reader may be slow.
            std::thread::spawn(move || to.write_all(&n.data));
        }
    }

    /// Client `c` starts to drag: its source, and the picture for it.
    pub fn carry(&mut self, c: Cid, source: u32, icon: u32) {
        // Only while a button is down on one of its windows.
        if self.pressed == 0 || !self.ptr_focus.is_some_and(|f| f.c == c) {
            if source != 0 {
                self.send(c, Event::new(source, 2));
            }
            return;
        }
        let allowed = self
            .clients
            .get(&c)
            .and_then(|cl| cl.source_actions.get(&source))
            .copied();
        // (Pointer events end with a leave; what follows is the drag.)
        self.leave_pointer();
        self.carried = Some(Carried {
            c,
            source,
            icon: (icon != 0).then_some(SKey { c, s: icon }),
            over: None,
            offer: 0,
            taken: false,
            action: 0,
            allowed: allowed.unwrap_or(1),
        });
        self.carry_on();
        self.dirty = true;
    }

    /// The pointer moved with what is dragged.
    pub fn carry_on(&mut self) {
        let Some(mut d) = self.carried.clone() else {
            return;
        };
        let at = self.under_pointer();
        // One that is only its own program's goes nowhere else.
        let at = at.filter(|a| d.source != 0 || a.0.c == d.c);
        let k = at.map(|a| a.0);
        let time = self.now_ms();
        if k != d.over {
            self.leave_carried(&d);
            (d.over, d.offer, d.taken, d.action) = (k, 0, false, 0);
            if let Some((k, x, y)) = at {
                let serial = self.next_serial();
                let types = self
                    .clients
                    .get(&d.c)
                    .and_then(|cl| cl.sources.get(&d.source))
                    .cloned()
                    .unwrap_or_default();
                for dev in self.data_devices(k.c) {
                    if d.source != 0 {
                        d.offer = self.server_id(k.c);
                        self.add_obj(k.c, d.offer, Kind::DataOffer(d.c, d.source), 3);
                        self.send(k.c, Event::new(dev, 0).u32(d.offer));
                        for t in &types {
                            self.send(k.c, Event::new(d.offer, 0).string(t));
                        }
                        self.send(k.c, Event::new(d.offer, 1).u32(d.allowed));
                    }
                    let enter = Event::new(dev, 1).u32(serial).u32(k.s);
                    self.send(k.c, enter.fixed(x).fixed(y).u32(d.offer));
                }
            }
        } else if let Some((k, x, y)) = at {
            for dev in self.data_devices(k.c) {
                self.send(k.c, Event::new(dev, 3).u32(time).fixed(x).fixed(y));
            }
        }
        if d.icon.is_some() {
            self.dirty = true;
        }
        self.carried = Some(d);
    }

    fn data_devices(&self, c: Cid) -> Vec<u32> {
        let cl = self.clients.get(&c);
        cl.map(|cl| cl.data_devices.clone()).unwrap_or_default()
    }

    fn leave_carried(&mut self, d: &Carried) {
        if let Some(k) = d.over {
            for dev in self.data_devices(k.c) {
                self.send(k.c, Event::new(dev, 2));
            }
        }
    }

    /// The window under it takes it, or not.
    pub fn carried_taken(&mut self, c: Cid, offer: u32, taken: bool, mime: Option<&str>) {
        let Some(d) = &mut self.carried else { return };
        if d.over.map(|k| k.c) != Some(c) || d.offer != offer {
            return;
        }
        d.taken = taken;
        let (to, source) = (d.c, d.source);
        // wl_data_source.target
        let e = Event::new(source, 0);
        let e = match mime {
            Some(m) => e.string(m),
            None => e.u32(0),
        };
        self.send(to, e);
    }

    /// What the window would do with it: the best that both want.
    pub fn carried_actions(&mut self, c: Cid, offer: u32, wants: u32, best: u32) {
        let Some(d) = &mut self.carried else { return };
        if d.over.map(|k| k.c) != Some(c) || d.offer != offer {
            return;
        }
        let both = wants & d.allowed;
        let new = if best != 0 && both & best != 0 {
            best
        } else {
            both & both.wrapping_neg()
        };
        if new != d.action {
            d.action = new;
            let (to, source) = (d.c, d.source);
            self.send(c, Event::new(offer, 2).u32(new));
            self.send(to, Event::new(source, 5).u32(new));
        }
    }

    /// The button went up: it is dropped here, or nothing comes of it.
    pub fn drop_carried(&mut self) {
        let Some(d) = self.carried.take() else {
            return;
        };
        self.dirty = true;
        // (Old programs know no actions: then what counts is `accept`.)
        let good = d.over.is_some() && (d.source == 0 || d.taken);
        if good && let Some(k) = d.over {
            for dev in self.data_devices(k.c) {
                self.send(k.c, Event::new(dev, 4));
                self.send(k.c, Event::new(dev, 2));
            }
            if d.source != 0 {
                self.send(d.c, Event::new(d.source, 3));
                self.dropped = Some((k.c, d.offer, d.c, d.source));
            }
        } else {
            self.leave_carried(&d);
            if d.source != 0 {
                self.send(d.c, Event::new(d.source, 2));
            }
        }
    }

    /// The window has all of what was dropped on it (`finish`), or wants
    /// no more of the offer.
    pub fn carried_done(&mut self, c: Cid, offer: u32, well: bool) {
        if let Some((tc, to, sc, source)) = self.dropped
            && (tc, to) == (c, offer)
        {
            self.dropped = None;
            self.send(sc, Event::new(source, if well { 4 } else { 2 }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::tests::Tester;
    use crate::input::BTN_LEFT;

    #[test]
    fn texts_are_remembered_once() {
        let mut h = Held::default();
        for t in ["a", "b", " ", "a"] {
            h.remember(t);
        }
        assert_eq!(h.texts, ["a", "b"]);
    }

    #[test]
    fn copied_text_outlives_its_program() {
        let mut t = Tester::new();
        t.window(300, 200, None);
        let (device, source) = (t.id(), t.id());
        t.ask(8, 1, &[device, 5]);
        t.ask(8, 0, &[source]);
        // "text/plain"
        let mime = Event::new(source, 0).string("text/plain").finish();
        t.d.request(1, source, 0, &mime[8..]).unwrap();
        t.ask(device, 1, &[source, 0]);
        // Its program is asked for it, and writes.
        let fd = t.d.clients.get_mut(&1).unwrap().outfds.pop().unwrap();
        t.d.clients.get_mut(&1).unwrap().closefds.clear();
        unsafe { File::from_raw_fd(fd) }.write_all(b"kept").unwrap();
        for _ in 0..200 {
            if t.d.held.lock().unwrap().now.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        t.ask(source, 1, &[]);
        assert_eq!(t.d.selection, Some((DESK, 0)));
        assert_eq!(t.d.held.lock().unwrap().texts, ["kept"]);
        // Another program reads it from the desktop.
        let (mut r, w) = std::io::pipe().unwrap();
        t.d.give(w.into_raw_fd());
        let mut s = String::new();
        r.read_to_string(&mut s).unwrap();
        assert_eq!(s, "kept");
    }

    #[test]
    fn dragged_and_dropped() {
        let mut t = Tester::new();
        let (k, _) = t.window(400, 300, None);
        let (pointer, device, source) = (t.id(), t.id(), t.id());
        t.ask(5, 0, &[pointer]);
        t.ask(8, 1, &[device, 5]);
        t.ask(8, 0, &[source]);
        t.ask(source, 2, &[3]);
        let (x, y) = (t.d.wins[0].x + 50, t.d.wins[0].y + 50);
        t.d.pointer_motion(x as f64 - t.d.px, y as f64 - t.d.py);
        t.d.pointer_button(BTN_LEFT, true);
        t.told();
        t.ask(device, 0, &[source, k.s, 0, 0]);
        let told = t.told();
        // The pointer leaves, and the drag enters with an offer.
        assert!(told.iter().any(|e| (e.0, e.1) == (pointer, 1)));
        let enter = told.iter().find(|e| (e.0, e.1) == (device, 1)).unwrap();
        let offer = enter.2[4];
        t.d.pointer_motion(5.0, 0.0);
        assert!(t.told().iter().any(|e| (e.0, e.1) == (device, 3)));
        t.ask(offer, 4, &[1, 1]);
        t.ask(offer, 0, &[0, 0]);
        // (A null type: it does not take it, and nothing is dropped.)
        assert!(!t.d.carried.as_ref().unwrap().taken);
        t.d.carried_taken(1, offer, true, Some("text/plain"));
        t.told();
        t.d.pointer_button(BTN_LEFT, false);
        let told = t.told();
        assert!(told.iter().any(|e| (e.0, e.1) == (device, 4)));
        assert!(told.iter().any(|e| (e.0, e.1) == (source, 3)));
        t.ask(offer, 3, &[]);
        assert!(t.told().iter().any(|e| (e.0, e.1) == (source, 4)));
        // The pointer works again.
        t.d.pointer_motion(5.0, 0.0);
        assert_eq!(t.d.ptr_focus, Some(k));
    }
}
