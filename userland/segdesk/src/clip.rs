//! The clipboard as a program sees it: text copied to and pasted from
//! other windows over the desktop's data device.

use crate::segterm::Wl;
use crate::sys::{self, POLLIN, PollFd};
use crate::wire::{Args, Event};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};

const TYPES: [&str; 4] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "TEXT",
];
/// Files, for file managers: a list of addresses, and whether they are to
/// move, which each desktop tells in its own way.
const LIST: &str = "text/uri-list";
const GNOME: &str = "x-special/gnome-copied-files";
const KDE: &str = "application/x-kde-cutselection";
/// More text than this is not pasted.
const MOST: usize = 64 << 20;

#[derive(Default)]
pub struct Clip {
    /// The data device manager, once it is bound.
    pub manager: u32,
    device: u32,
    source: u32,
    /// What this program copied, while it is the clipboard.
    text: String,
    /// The same as files' addresses, and whether they move.
    files: Option<(String, bool)>,
    /// The types each offer names.
    offers: HashMap<u32, Vec<String>>,
    selection: u32,
    pub marked: Marked,
}

/// The second clipboard: what the mouse selected last, which the middle
/// button pastes (zwp_primary_selection_v1).
#[derive(Default)]
pub struct Marked {
    /// Its manager, once it is bound.
    pub manager: u32,
    device: u32,
    source: u32,
    text: String,
    offers: HashMap<u32, Vec<String>>,
    selection: u32,
}

/// What this needs from a desktop's list, by its name there.
pub const MARKED: &str = "zwp_primary_selection_device_manager_v1";

impl Marked {
    fn event(&mut self, wl: &mut Wl, obj: u32, op: u16, a: &mut Args) -> bool {
        if obj == self.device {
            let id = a.u32();
            if op == 0 {
                self.offers.insert(id, Vec::new());
            } else {
                self.selection = id;
                self.offers.retain(|&o, _| {
                    if o != id {
                        wl.send(Event::new(o, 1));
                    }
                    o == id
                });
            }
        } else if obj == self.source {
            if op == 1 {
                wl.send(Event::new(obj, 1));
                self.source = 0;
            } else if !wl.fds.is_empty() {
                give(wl.fds.remove(0), self.text.clone());
            }
        } else if let Some(types) = self.offers.get_mut(&obj) {
            types.extend(a.string());
        } else {
            return false;
        }
        true
    }

    /// Makes `text` what the middle button pastes.
    pub fn put(&mut self, wl: &mut Wl, serial: u32, text: String) {
        if self.device == 0 || text.is_empty() {
            return;
        }
        let old = std::mem::replace(&mut self.source, wl.id());
        self.text = text;
        wl.send(Event::new(self.manager, 0).u32(self.source));
        for t in &TYPES {
            wl.send(Event::new(self.source, 0).string(t));
        }
        wl.send(Event::new(self.device, 0).u32(self.source).u32(serial));
        if old != 0 {
            wl.send(Event::new(old, 1));
        }
    }
}

/// Writes what was asked for, in a thread: the reader may be slow, or be us.
fn give(to: i32, text: String) {
    // SAFETY: just received, nobody else's.
    let mut f = unsafe { File::from_raw_fd(to) };
    std::thread::spawn(move || f.write_all(text.as_bytes()));
}

impl Clip {
    /// Joins the seat's clipboard.
    pub fn start(&mut self, wl: &mut Wl, seat: u32) {
        if self.manager != 0 && self.device == 0 && seat != 0 {
            self.device = wl.id();
            wl.send(Event::new(self.manager, 1).u32(self.device).u32(seat));
        }
        let m = &mut self.marked;
        if m.manager != 0 && m.device == 0 && seat != 0 {
            m.device = wl.id();
            wl.send(Event::new(m.manager, 1).u32(m.device).u32(seat));
        }
    }

    /// Handles an event if it is the clipboard's.
    pub fn event(&mut self, wl: &mut Wl, obj: u32, op: u16, a: &mut Args) -> bool {
        if obj == 0 {
            return false;
        }
        if self.marked.event(wl, obj, op, a) {
            return true;
        }
        if obj == self.device {
            match op {
                0 => {
                    self.offers.insert(a.u32(), Vec::new());
                }
                5 => {
                    self.selection = a.u32();
                    let old: Vec<u32> = self
                        .offers
                        .keys()
                        .copied()
                        .filter(|&o| o != self.selection)
                        .collect();
                    for o in old {
                        self.offers.remove(&o);
                        wl.send(Event::new(o, 2));
                    }
                }
                _ => {}
            }
        } else if obj == self.source {
            match op {
                1 if !wl.fds.is_empty() => {
                    let text = self.said(&a.string().unwrap_or_default());
                    give(wl.fds.remove(0), text);
                }
                2 => {
                    wl.send(Event::new(obj, 1));
                    self.source = 0;
                    self.text.clear();
                    self.files = None;
                }
                _ => {}
            }
        } else if let Some(types) = self.offers.get_mut(&obj) {
            if op == 0 {
                types.extend(a.string());
            }
        } else {
            return false;
        }
        true
    }

    /// What is copied, as the type `ty`.
    fn said(&self, ty: &str) -> String {
        match (&self.files, ty) {
            (Some((list, _)), LIST) => list.clone(),
            (Some((list, cut)), GNOME) => {
                let what = if *cut { "cut" } else { "copy" };
                format!("{what}\n{}", list.trim_end().replace("\r\n", "\n"))
            }
            (Some((_, cut)), KDE) => (*cut as u8).to_string(),
            _ => self.text.clone(),
        }
    }

    /// Makes `text` the clipboard; `serial` is of the key or click that
    /// asked for it.
    pub fn copy(&mut self, wl: &mut Wl, serial: u32, text: String) {
        self.put(wl, serial, text, None);
    }

    /// The same with files, whose addresses are in `list`.
    pub fn copy_files(&mut self, wl: &mut Wl, serial: u32, text: String, list: String, cut: bool) {
        self.put(wl, serial, text, Some((list, cut)));
    }

    fn put(&mut self, wl: &mut Wl, serial: u32, text: String, files: Option<(String, bool)>) {
        if self.device == 0 || text.is_empty() {
            return;
        }
        let old = self.source;
        self.source = wl.id();
        self.text = text;
        self.files = files;
        wl.send(Event::new(self.manager, 0).u32(self.source));
        let more = [LIST, GNOME, KDE];
        let more = more.iter().filter(|_| self.files.is_some());
        for t in more.chain(&TYPES) {
            wl.send(Event::new(self.source, 0).string(t));
        }
        wl.send(Event::new(self.device, 1).u32(self.source).u32(serial));
        if old != 0 {
            wl.send(Event::new(old, 1));
        }
    }

    /// Whether another program's text is in the clipboard.
    pub fn of_others(&self) -> bool {
        self.source == 0 && self.selection != 0
    }

    /// The clipboard's text.
    pub fn paste(&mut self, wl: &mut Wl) -> Option<String> {
        if self.source != 0 {
            return Some(self.text.clone());
        }
        self.read(wl, &TYPES)
    }

    /// What was selected last. Where the desktop has no such thing, the
    /// clipboard.
    pub fn paste_marked(&mut self, wl: &mut Wl) -> Option<String> {
        let m = &self.marked;
        if m.device == 0 {
            return self.paste(wl);
        }
        if m.source != 0 {
            return Some(m.text.clone());
        }
        fetch(wl, m.selection, 0, m.offers.get(&m.selection)?, &TYPES)
    }

    /// The clipboard's files: their addresses, and whether they are to move.
    pub fn paste_files(&mut self, wl: &mut Wl) -> Option<(String, bool)> {
        if self.source != 0 {
            return self.files.clone();
        }
        let list = self.read(wl, &[LIST])?;
        let gnome = self.read(wl, &[GNOME]);
        let cut = match gnome {
            Some(g) => g.starts_with("cut"),
            None => self.read(wl, &[KDE]).is_some_and(|k| k.starts_with('1')),
        };
        Some((list, cut))
    }

    /// Reads the clipboard of another program as the first of these types
    /// that it has.
    fn read(&mut self, wl: &mut Wl, wanted: &[&str]) -> Option<String> {
        let types = self.offers.get(&self.selection)?;
        fetch(wl, self.selection, 1, types, wanted)
    }
}

/// Reads an offer, by its request `op`, as the first of the types `wanted`
/// that it has.
fn fetch(wl: &mut Wl, offer: u32, op: u16, types: &[String], wanted: &[&str]) -> Option<String> {
    let ty = wanted.iter().find(|t| types.iter().any(|x| x == *t))?;
    let (mut r, w) = std::io::pipe().ok()?;
    wl.send(Event::new(offer, op).string(ty));
    wl.flush(&[w.as_raw_fd()]).ok()?;
    drop(w);
    let mut data = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let mut p = [PollFd {
            fd: r.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        if sys::wait(&mut p, 3000).ok()? == 0 || data.len() > MOST {
            break;
        }
        match r.read(&mut buf) {
            Ok(n) if n > 0 => data.extend_from_slice(&buf[..n]),
            _ => break,
        }
    }
    Some(String::from_utf8_lossy(&data).into_owned())
}
