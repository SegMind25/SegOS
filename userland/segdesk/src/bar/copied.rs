//! What was copied stays when its program closes: Wayland has it only as
//! long as that. This looks at each thing that is copied, and offers it
//! itself once nobody else does (ext_data_control_v1).

use crate::segterm::Wl;
use crate::sys::{self, POLLIN, PollFd};
use crate::wire::{Args, Event, messages};
use std::io::{self, PipeReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The kinds that are kept, if a program has them.
const KINDS: [&str; 8] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "text/html",
    "text/uri-list",
    "x-special/gnome-copied-files",
    "application/x-kde-cutselection",
    "image/png",
];
/// With this, a program says that it is a password: never kept.
const SECRET: &str = "x-kde-passwordManagerHint";
/// What is offered here can be told from others' by this.
const OURS: &str = "application/x-segos-kept";
/// All kinds of one thing together.
const MOST: usize = 16 << 20;
const PATIENCE: Duration = Duration::from_secs(3);

type Kept = Vec<(&'static str, Arc<Vec<u8>>)>;

#[derive(Default)]
struct Ids {
    manager: u32,
    seat: u32,
    device: u32,
    source: u32,
}

/// Runs until the desktop ends.
pub fn watch() {
    std::thread::spawn(|| {
        if let Err(e) = run() {
            eprintln!("segbar: what is copied is not kept: {e}");
        }
    });
}

/// Which kinds of an offer are to be kept.
fn wanted(kinds: &[String]) -> Vec<&'static str> {
    if kinds.iter().any(|k| k == SECRET || k == OURS) {
        return Vec::new();
    }
    let there = |k: &&str| kinds.iter().any(|o| o == k);
    KINDS.into_iter().filter(there).collect()
}

/// All that comes through a pipe, unless it is too much or too slow.
pub(super) fn take(mut from: PipeReader, most: usize) -> Option<Vec<u8>> {
    let until = Instant::now() + PATIENCE;
    let mut out = Vec::new();
    let mut buf = [0; 65536];
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let mut p = [PollFd {
            fd: from.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        sys::wait(&mut p, left.as_millis() as i32).ok()?;
        if p[0].revents == 0 {
            return None;
        }
        match from.read(&mut buf).ok()? {
            0 => return Some(out),
            n if out.len() + n > most => return None,
            n => out.extend(&buf[..n]),
        }
    }
}

fn run() -> io::Result<()> {
    let mut wl = Wl::connect()?;
    let mut ids = Ids::default();
    wl.send(Event::new(1, 1).u32(2));
    wl.next = 3;
    wl.flush(&[])?;
    // Offers that came, with their kinds.
    let mut offers: Vec<(u32, Vec<String>)> = Vec::new();
    let mut kept = Kept::new();
    loop {
        // (Reading does not wait.)
        let mut p = [PollFd {
            fd: wl.sock.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        sys::wait(&mut p, -1)?;
        if !wl.read()? {
            return Ok(());
        }
        let (all, used) = messages(&wl.inbuf);
        wl.inbuf.drain(..used);
        for (obj, op, body) in all {
            let mut a = Args::new(&body);
            if obj == 1 && op == 0 {
                let (_, _, why) = (a.u32(), a.u32(), a.string());
                return Err(io::Error::other(why.unwrap_or_default()));
            } else if obj == 2 && op == 0 {
                let (name, kind) = (a.u32(), a.string().unwrap_or_default());
                let slot = match kind.as_str() {
                    "ext_data_control_manager_v1" => &mut ids.manager,
                    "wl_seat" if ids.seat == 0 => &mut ids.seat,
                    _ => continue,
                };
                *slot = wl.id();
                wl.send(Event::new(2, 0).u32(name).string(&kind).u32(1).u32(*slot));
                if ids.manager != 0 && ids.seat != 0 && ids.device == 0 {
                    ids.device = wl.id();
                    wl.send(Event::new(ids.manager, 1).u32(ids.device).u32(ids.seat));
                }
            } else if obj == ids.device && obj != 0 {
                let id = a.u32();
                match op {
                    0 => offers.push((id, Vec::new())),
                    1 if id == 0 => {
                        if !kept.is_empty() {
                            offer(&mut wl, &mut ids, &kept);
                        }
                    }
                    1 => {
                        let kinds = offers.iter().find(|o| o.0 == id);
                        let kinds = kinds.map(|o| wanted(&o.1)).unwrap_or_default();
                        let ours = offers
                            .iter()
                            .any(|o| o.0 == id && o.1.iter().any(|k| k == OURS));
                        if !ours {
                            kept = receive(&mut wl, id, &kinds)?;
                        }
                        done(&mut wl, &mut offers, id);
                    }
                    2 => return Ok(()),
                    3 if id != 0 => done(&mut wl, &mut offers, id),
                    _ => {}
                }
            } else if obj == ids.source && obj != 0 {
                if op == 1 {
                    wl.send(Event::new(obj, 1));
                    ids.source = 0;
                } else if !wl.fds.is_empty() {
                    // SAFETY: just received, nobody else's.
                    let to = unsafe { OwnedFd::from_raw_fd(wl.fds.remove(0)) };
                    let kind = a.string().unwrap_or_default();
                    if let Some((_, data)) = kept.iter().find(|k| k.0 == kind) {
                        let data = data.clone();
                        // (Whoever pastes may be slow.)
                        std::thread::spawn(move || std::fs::File::from(to).write_all(&data));
                    }
                }
            } else if let Some(o) = offers.iter_mut().find(|o| o.0 == obj) {
                o.1.extend(a.string());
            }
        }
        wl.flush(&[])?;
    }
}

/// An offer is over once it was looked at.
fn done(wl: &mut Wl, offers: &mut Vec<(u32, Vec<String>)>, id: u32) {
    wl.send(Event::new(id, 1));
    offers.retain(|o| o.0 != id);
}

fn receive(wl: &mut Wl, id: u32, kinds: &[&'static str]) -> io::Result<Kept> {
    let mut kept = Kept::new();
    let mut left = MOST;
    wl.flush(&[])?;
    for &kind in kinds {
        let (from, to) = io::pipe()?;
        wl.send(Event::new(id, 0).string(kind));
        wl.flush(&[to.as_raw_fd()])?;
        drop(to);
        let Some(data) = take(from, left) else {
            continue;
        };
        left -= data.len();
        kept.push((kind, Arc::new(data)));
    }
    Ok(kept)
}

/// Offers what was kept as if this were its program.
fn offer(wl: &mut Wl, ids: &mut Ids, kept: &Kept) {
    ids.source = wl.id();
    wl.send(Event::new(ids.manager, 0).u32(ids.source));
    for kind in kept.iter().map(|k| k.0).chain([OURS]) {
        wl.send(Event::new(ids.source, 0).string(kind));
    }
    wl.send(Event::new(ids.device, 0).u32(ids.source));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_not_kept() {
        let v = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(wanted(&v(&["TARGETS", "text/plain"])), ["text/plain"]);
        assert!(wanted(&v(&["text/plain", SECRET])).is_empty());
        assert!(wanted(&v(&["text/plain", OURS])).is_empty());
    }

    #[test]
    fn too_much_is_not_taken() {
        let through = |n: usize, most| {
            let (from, mut to) = io::pipe().unwrap();
            to.write_all(&vec![7; n]).unwrap();
            drop(to);
            take(from, most).map(|v| v.len())
        };
        assert_eq!(through(5000, 5000), Some(5000));
        assert_eq!(through(5001, 5000), None);
    }
}
