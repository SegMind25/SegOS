//! `segdesk --greeter`: the display manager of an installed SegOS. As
//! root, it shows the login screen, then runs the desktop as the user who
//! logged in; when that ends (Log out) the login screen is back.
//!
//! The session gets the keyboard and the mouse as open files, which the
//! greeter revokes when it ends: a user may not open them, so nothing
//! left running can read what the next one types.

use crate::desk::Desk;
use crate::drm::Screen;
use crate::input::{Devices, SESSION_FDS};
use crate::lock::{Choice, Lock};
use crate::sys;
use segauth::User;
use std::io;
use std::os::unix::fs::{DirBuilderExt, chown};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

pub fn main() -> io::Result<()> {
    if segauth::caller() != 0 {
        return Err(io::Error::other("the login screen is started by root"));
    }
    let mut last: Option<String> = None;
    loop {
        let mut devices = Devices::open();
        match greet(&mut devices, last.as_deref())? {
            Some(Choice::PowerOff) => sys::halt(false),
            Some(Choice::Restart) => sys::halt(true),
            Some(Choice::Login(u)) => {
                println!("segdesk: {} logs in", u.name);
                match session(&u, &devices) {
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
    let mut screen = Screen::open("/dev/dri/card0")?;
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
fn session(u: &User, devices: &Devices) -> io::Result<std::process::ExitStatus> {
    let runtime = runtime_dir(u)?;
    let fds = devices.fds();
    let list: Vec<String> = fds.iter().map(|f| f.to_string()).collect();
    let groups = segauth::groups("", u);
    let (uid, gid, home) = (u.uid, u.gid, u.home.clone());
    // A login shell, so that /etc/profile and ~/.profile count.
    let mut c = Command::new(&u.shell);
    c.arg("-l")
        .arg("-c")
        .arg("exec /usr/bin/segdesk > \"$XDG_RUNTIME_DIR/segdesk.log\" 2>&1")
        .env_clear()
        .envs(segauth::environment(u))
        .env("XDG_RUNTIME_DIR", runtime)
        .env(SESSION_FDS, list.join(","))
        .stdin(Stdio::null())
        .current_dir("/");
    let start = move || {
        sys::new_session()?;
        for &fd in &fds {
            sys::set_cloexec(fd, false)?;
        }
        segauth::become_ids(uid, gid, &groups)?;
        // As the user, who may be the only one allowed in.
        let _ = std::env::set_current_dir(&home);
        Ok(())
    };
    // Only system calls, on what was made before the fork (and this
    // process has one thread).
    unsafe { c.pre_exec(start) };
    c.status()
}
