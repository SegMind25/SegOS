//! `segdesk --greeter`: the display manager of an installed SegOS. As
//! root, it shows the login screen, then runs the desktop as the user who
//! logged in; when that ends (Log out) the login screen is back.
//!
//! The session gets the keyboard and the mouse as open files, which the
//! greeter revokes when it ends: a user may not open them, so nothing
//! left running can read what the next one types.

use crate::desk::Desk;
use crate::drm::Screen;
use crate::input::{Devices, SESSION_FDS, SESSION_MORE};
use crate::lock::{Choice, Lock};
use crate::{logind, sys};
use segauth::User;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, chown};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Whoever sits at the machine may use its sound, screen, graphics card and
/// game controllers: groups that these belong to, where there are any.
const SEAT: [&str; 4] = ["audio", "video", "render", "games"];

/// Names who is logged in at the start without being asked (a live system).
const AUTOLOGIN: &str = "/etc/segdesk/autologin";

/// Linux's virtual terminal for the desktop, as on other systems.
const TERMINAL: u32 = 7;

/// Takes the console's text off the screen, where Linux has one.
fn quiet_console() {
    const VT_ACTIVATE: u64 = 0x5606;
    const KDSETMODE: u64 = 0x4b3a;
    if let Ok(tty) = std::fs::File::open(format!("/dev/tty{TERMINAL}")) {
        let _ = sys::ioctl_int(tty.as_raw_fd(), VT_ACTIVATE, TERMINAL as u64);
        let _ = sys::ioctl_int(tty.as_raw_fd(), KDSETMODE, 1);
        // The mode lasts while it is open.
        std::mem::forget(tty);
    }
}

pub fn main() -> io::Result<()> {
    if segauth::caller() != 0 {
        return Err(io::Error::other("the login screen is started by root"));
    }
    quiet_console();
    let mut last: Option<String> = None;
    let mut auto = std::fs::read_to_string(AUTOLOGIN)
        .ok()
        .and_then(|n| segauth::by_name("", n.trim()));
    loop {
        let mut devices = Devices::open();
        let choice = match auto.take() {
            Some(u) => Some(Choice::Login(u)),
            None => greet(&mut devices, last.as_deref())?,
        };
        match choice {
            Some(Choice::PowerOff) => sys::halt(false),
            Some(Choice::Restart) => sys::halt(true),
            Some(Choice::Login(u)) => {
                println!("segdesk: {} logs in", u.name);
                match session(&u, &mut devices) {
                    Ok(s) => println!("segdesk: {}'s session ended ({s})", u.name),
                    Err(e) => eprintln!("segdesk: {}'s session: {e}", u.name),
                }
                last = Some(u.name);
            }
            None => {}
        }
        devices.revoke();
    }
}

fn greet(devices: &mut Devices, last: Option<&str>) -> io::Result<Option<Choice>> {
    let mut screen = Screen::find()?;
    let mut d = Desk::new(screen.w, screen.h);
    d.lock = Some(Lock::greeter(last));
    let (image, at) = d.pointer_image();
    let _ = screen.set_cursor(&image, at);
    screen.move_cursor(d.px as i32, d.py as i32);
    println!("segdesk: the login screen, {}x{}", screen.w, screen.h);
    crate::serve(&mut d, &mut screen, devices, None)?;
    Ok(d.lock.and_then(|l| l.choice))
}

/// `u`'s own directory in /run, for sockets.
fn runtime_dir(u: &User) -> io::Result<String> {
    let path = format!("/run/user/{}", u.uid);
    std::fs::create_dir_all("/run/user")?;
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => chown(&path, Some(u.uid), Some(u.gid))?,
    }
    Ok(path)
}

/// Runs the desktop as `u` until it ends.
fn session(u: &User, devices: &mut Devices) -> io::Result<std::process::ExitStatus> {
    // (With a login service, that makes it.)
    let runtime = match logind::exists() {
        true => format!("/run/user/{}", u.uid),
        false => runtime_dir(u)?,
    };
    let who = u.clone();
    // Those plugged in later are sent.
    let (ours, theirs) = UnixStream::pair()?;
    let more = theirs.as_raw_fd();
    let fds = devices.devices();
    let list: Vec<String> = fds.iter().map(|f| f.to_string()).collect();
    let mut groups = segauth::groups("", u);
    groups.extend(SEAT.iter().filter_map(|g| segauth::group("", g)));
    let (uid, gid, home) = (u.uid, u.gid, u.home.clone());
    // A login shell, so that /etc/profile and ~/.profile count.
    let mut c = Command::new(&u.shell);
    c.arg("-l")
        .arg("-c")
        .arg("exec /usr/bin/segdesk > \"$XDG_RUNTIME_DIR/segdesk.log\" 2>&1")
        .env_clear()
        .envs(segauth::environment(u))
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_SEAT", "seat0")
        .env("XDG_SESSION_CLASS", "user")
        .env("XDG_CURRENT_DESKTOP", "SegOS")
        .env(SESSION_FDS, list.join(","))
        .env(SESSION_MORE, more.to_string())
        .stdin(Stdio::null())
        .current_dir("/");
    let start = move || {
        sys::new_session()?;
        if logind::exists() {
            match logind::session(uid, TERMINAL) {
                // The greeter keeps it, and closes it at the end.
                Ok(open) => {
                    sys::send_with_fds(more, b"s", &[open.as_raw_fd()])?;
                }
                Err(e) => {
                    eprintln!("segdesk: the login service: {e}");
                    runtime_dir(&who)?;
                }
            }
        }
        sys::session_limits();
        for &fd in fds.iter().chain([&more]) {
            sys::set_cloexec(fd, false)?;
        }
        segauth::become_ids(uid, gid, &groups)?;
        // As the user, who may be the only one allowed in.
        let _ = std::env::set_current_dir(&home);
        Ok(())
    };
    // This process has one thread, so the fork may do anything.
    unsafe { c.pre_exec(start) };
    let mut child = c.spawn()?;
    drop(theirs);
    let mut kept = Vec::new();
    let _ = sys::recv_with_fds(ours.as_raw_fd(), &mut [0u8; 1], &mut kept);
    // SAFETY: just received, nobody else's.
    let _kept: Vec<OwnedFd> = kept
        .into_iter()
        .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
        .collect();
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(s);
        }
        std::thread::sleep(Duration::from_secs(1));
        for fd in devices.look() {
            let _ = sys::send_with_fds(ours.as_raw_fd(), b"d", &[fd]);
        }
    }
}
