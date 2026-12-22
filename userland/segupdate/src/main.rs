//! `segos-update`: installs the newest SegOS over this one (see lib.rs).

use segupdate::apply::Target;
use std::ffi::CString;
use std::io;
use std::path::{Path, PathBuf};

const USAGE: &str = "\
usage: segos-update [--check] [--from URL|DIRECTORY]
  --check   only say whether there is an update
  --from    where to look for it (instead of /etc/segos/update.url)
  --ask     as a program of the desktop: gets root with sudo, and waits at
            the end
  --resume  finish an update that was interrupted (done at every start)
  --root DIRECTORY, --boot DIRECTORY
            update the system there, not the running one";

/// Where the running system's boot partition is mounted meanwhile.
const BOOT: &str = "/run/segos-boot";

unsafe extern "C" {
    fn mount(src: *const i8, to: *const i8, ty: *const i8, flags: u64, data: *const u8) -> i32;
    fn umount2(to: *const i8, flags: i32) -> i32;
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

/// The partition the installer put before the root's.
fn boot_partition() -> Option<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    let root = mounts.lines().find_map(|l| {
        let mut w = l.split(' ');
        let (dev, at) = (w.next()?, w.next()?);
        (at == "/").then(|| dev.to_string())
    })?;
    Some(format!("{}1", root.strip_suffix('2')?))
}

/// The boot partition, mounted until this is dropped.
struct Boot;

impl Boot {
    fn mount() -> io::Result<Boot> {
        let no = |e: String| io::Error::other(format!("the boot partition: {e}"));
        let part = boot_partition().ok_or(no("not found".into()))?;
        std::fs::create_dir_all(BOOT)?;
        let (from, to, ty) = (c(&part), c(BOOT), c("vfat"));
        let r = unsafe {
            mount(
                from.as_ptr().cast(),
                to.as_ptr().cast(),
                ty.as_ptr().cast(),
                0,
                std::ptr::null(),
            )
        };
        if r != 0 {
            return Err(no(format!("{part}: {}", io::Error::last_os_error())));
        }
        let b = Boot;
        if !Path::new(BOOT).join("boot/segkernel").exists() {
            return Err(no(format!("{part} is not SegOS's")));
        }
        Ok(b)
    }
}

impl Drop for Boot {
    fn drop(&mut self) {
        unsafe { umount2(c(BOOT).as_ptr().cast(), 0) };
    }
}

fn run() -> io::Result<()> {
    let (mut check, mut resume) = (false, false);
    let (mut from, mut root, mut boot) = (None, PathBuf::from("/"), None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(io::Error::other(USAGE));
        match a.as_str() {
            "--check" => check = true,
            "--resume" => resume = true,
            "--from" => from = Some(value()?),
            "--root" => root = value()?.into(),
            "--boot" => boot = Some(PathBuf::from(value()?)),
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    let here = root == Path::new("/");
    if here && segauth::caller() != 0 {
        return Err(io::Error::other("only root may do this (try sudo)"));
    }
    if here && Path::new("/etc/segos-live").exists() {
        return Err(io::Error::other(
            "this is the live disc: install SegOS first",
        ));
    }
    let mut target = Target { root, boot };
    if resume && !target.ready() {
        return Ok(());
    }
    if !target.ready() {
        let read = |p: &str, what: &str| {
            std::fs::read_to_string(target.root.join(p))
                .map(|s| s.trim().to_string())
                .map_err(|e| io::Error::other(format!("{what} (/{p}: {e})")))
        };
        let key = read(segupdate::KEY, "this SegOS was built without an update key")?;
        let key = segupdate::from_hex(&key).and_then(|k| <[u8; 32]>::try_from(k).ok());
        let key = key.ok_or(io::Error::other(format!("/{}: damaged", segupdate::KEY)))?;
        let from = match from {
            Some(f) => f,
            None => read(segupdate::URL, "no address for updates")?,
        };
        let now = target.installed()?.version;
        let (new, text) = target.offered(&from, &key)?;
        if new.version <= now {
            println!("SegOS is up to date (version {now})");
            return Ok(());
        }
        println!("SegOS version {} is there; this is {now}", new.version);
        if check {
            return Ok(());
        }
        let _mounted = if here && target.boot.is_none() {
            target.boot = Some(BOOT.into());
            Some(Boot::mount()?)
        } else {
            None
        };
        target.download(&from, &new, &text)?;
        return install(&target);
    }
    if check {
        println!("an update is downloaded and not finished: run segos-update");
        return Ok(());
    }
    println!("finishing the interrupted update");
    let _mounted = if here && target.boot.is_none() {
        target.boot = Some(BOOT.into());
        Some(Boot::mount()?)
    } else {
        None
    };
    install(&target)
}

fn install(target: &Target) -> io::Result<()> {
    println!("installing: do not turn the computer off");
    let v = target.install()?;
    println!("SegOS is now version {v}: restart to use it");
    Ok(())
}

/// In a terminal window of its own: sudo asks for the password, and the
/// window stays until its text is read.
fn ask() {
    println!("SegOS looks for a newer version of itself.\n");
    let r = std::process::Command::new("/usr/bin/sudo")
        .arg("/usr/bin/segos-update")
        .status();
    if let Err(e) = r {
        eprintln!("sudo: {e}");
    }
    println!("\nPress Enter to close this window.");
    let _ = io::stdin().read_line(&mut String::new());
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--ask") {
        return ask();
    }
    if let Err(e) = run() {
        eprintln!("segos-update: {e}");
        std::process::exit(1);
    }
}
