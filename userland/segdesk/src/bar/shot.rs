//! Pictures of the screen, as KWin gives them to programs that may
//! (org.kde.KWin.ScreenShot2): the desktop's file for this one says so.

use crate::bus::{self, Any, Body, Bus, Call, Reader};
use crate::image::Image;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Instant;

const NAME: &str = "org.kde.KWin.ScreenShot2";

/// The bus of the session.
pub fn bus_socket() -> Option<String> {
    let all = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok()?;
    let path = all
        .split([',', ';'])
        .find_map(|p| p.strip_prefix("unix:path="))?;
    Some(path.into())
}

/// What is on the screen now; `window` is only the one in use.
pub fn take(window: bool) -> io::Result<Image> {
    let socket = bus_socket().ok_or(bus::other("there is no session's bus"))?;
    let mut bus = Bus::open(&socket)?;
    let hello = Call {
        to: "org.freedesktop.DBus",
        path: "/org/freedesktop/DBus",
        interface: "org.freedesktop.DBus",
        name: "Hello",
        signature: "",
    };
    bus.stream
        .write_all(&bus::message(1, &hello, &Body::default()))?;
    // (The picture comes through one of these, all at once: it is read
    // while KWin writes.)
    let (ours, theirs) = UnixStream::pair()?;
    let reader = std::thread::spawn(move || {
        let mut px = Vec::new();
        let mut ours = ours;
        ours.read_to_end(&mut px).map(|_| px)
    });
    let mut b = Body::default();
    // The options: every pixel of an enlarged screen, too.
    let mut o = Body::default();
    o.text("native-resolution");
    o.signature("b");
    o.align(4);
    o.u32(1);
    b.u32(o.0.len() as u32);
    b.align(8);
    b.0.extend(&o.0);
    b.align(4);
    b.u32(0); // the file that comes along
    let c = Call {
        to: NAME,
        path: "/org/kde/KWin/ScreenShot2",
        interface: NAME,
        name: if window {
            "CaptureActiveWindow"
        } else {
            "CaptureActiveScreen"
        },
        signature: "a{sv}h",
    };
    let m = bus::with_file(&bus::message(2, &c, &b));
    let fd = theirs.into_raw_fd();
    let sent = crate::sys::send_with_fds(bus.stream.as_raw_fd(), &m, &[fd]);
    crate::sys::close_fd(fd);
    sent?;
    bus.until = Instant::now() + bus::PATIENCE;
    let about = loop {
        let m = bus.next()?;
        let Some((h, body)) = bus::open(&m) else {
            continue;
        };
        if h.answers != 2 {
            continue;
        }
        let said = Reader::new(body).all(&h.signature).unwrap_or_default();
        let first = said.into_iter().next();
        if h.kind == bus::ERROR {
            let why = first.as_ref().and_then(Any::text).unwrap_or("KWin refuses");
            return Err(bus::other(why));
        }
        break first.ok_or(bus::other("KWin says nothing"))?;
    };
    let px = reader.join().map_err(|_| bus::other("no picture"))??;
    picture(&about, &px)
        .ok_or_else(|| bus::other(format!("a picture of a kind that is not known: {about:?}")))
}

/// The picture from its bytes: four a pixel, in rows of `stride`.
fn picture(about: &Any, px: &[u8]) -> Option<Image> {
    let n = |k: &str| about.get(k)?.number().and_then(|n| i32::try_from(n).ok());
    let (w, h, stride) = (n("width")?, n("height")?, n("stride")?);
    // QImage's RGB32, ARGB32 and the same premultiplied have blue first; its
    // RGBX8888, RGBA8888 and that premultiplied red (what cards draw in).
    let pixel = match n("format")? {
        4..=6 => |p: &[u8]| u32::from_le_bytes([p[0], p[1], p[2], 255]),
        16..=18 => |p: &[u8]| u32::from_le_bytes([p[2], p[1], p[0], 255]),
        _ => return None,
    };
    if w < 1 || h < 1 || stride < w * 4 {
        return None;
    }
    let mut out = Vec::with_capacity((w * h) as usize);
    for row in px.chunks(stride as usize).take(h as usize) {
        let row = row.get(..w as usize * 4)?;
        out.extend(row.as_chunks::<4>().0.iter().map(|c| pixel(c)));
    }
    (out.len() == (w * h) as usize).then_some(Image { w, h, px: out })
}

/// As a file: a PNG, or the plainest kind there is.
pub fn file(i: &Image, ppm: bool) -> Vec<u8> {
    if !ppm {
        return crate::png::encode(i.w as u32, i.h as u32, &i.px);
    }
    let mut out = format!("P6\n{} {}\n255\n", i.w, i.h).into_bytes();
    out.extend(
        i.px.iter()
            .flat_map(|p| p.to_be_bytes().into_iter().skip(1)),
    );
    out
}

/// Saves it to the user's Pictures, and copies it; returns its name.
pub fn keep(i: &Image) -> io::Result<String> {
    let png = file(i, false);
    let dir = crate::ui::home().join("Pictures");
    std::fs::create_dir_all(&dir)?;
    let secs = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
    let name = |n: u32| match n {
        0 => dir.join(format!("Screenshot-{secs}.png")),
        n => dir.join(format!("Screenshot-{secs}-{n}.png")),
    };
    let file = (0..).map(name).find(|f| !f.exists()).unwrap_or(name(0));
    std::fs::write(&file, &png)?;
    // (It stays to give it to those who paste.)
    let copy = Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(Stdio::piped())
        .spawn();
    if let Ok(mut c) = copy {
        if let Some(mut to) = c.stdin.take() {
            let _ = to.write_all(&png);
        }
        let _ = c.wait();
    }
    Ok(file.display().to_string())
}

/// A part of a picture.
pub fn part(i: &Image, r: crate::gfx::Rect) -> Option<Image> {
    let r = r.intersect(&crate::gfx::Rect::new(0, 0, i.w, i.h))?;
    let mut px = Vec::with_capacity((r.w * r.h) as usize);
    for y in r.y..r.y + r.h {
        let at = (y * i.w + r.x) as usize;
        px.extend_from_slice(&i.px[at..at + r.w as usize]);
    }
    Some(Image { w: r.w, h: r.h, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_with_room_behind_them() {
        let n = |k: &str, v| Any::List(vec![Any::Text(k.into()), Any::Number(v)]);
        let about = |f| {
            Any::List(vec![
                n("width", 1),
                n("height", 2),
                n("stride", 8),
                n("format", f),
            ])
        };
        let px = [1, 2, 3, 0, 9, 9, 9, 9, 4, 5, 6, 0, 9, 9, 9, 9];
        let i = picture(&about(6), &px).unwrap();
        assert_eq!(i.px, [0xff03_0201, 0xff06_0504]);
        let red_first = picture(&about(16), &px).unwrap();
        assert_eq!(red_first.px, [0xff01_0203, 0xff04_0506]);
        assert!(picture(&about(30), &px).is_none());
        assert!(picture(&about(6), &px[..8]).is_none());
        let p = part(&i, crate::gfx::Rect::new(0, 1, 9, 9)).unwrap();
        assert_eq!((p.w, p.h, p.px[0]), (1, 1, 0xff06_0504));
    }
}
