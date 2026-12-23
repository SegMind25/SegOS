//! Artix Linux's packages next to SegOS's own programs.
//!
//! `/artix` holds a small Artix Linux: pacman and what it needs. `pacman`
//! in SegOS's Terminal is the one in there. The programs it installs get
//! links in [`LINKS`], first in everybody's PATH, that lead to this
//! program too: it runs them with `/artix` as their root directory, as
//! the user who called, and with SegOS's /home, /tmp, /dev, /proc, /sys,
//! /run and /mnt in it. So they see the user's files, and the desktop, as
//! any other program does.
//!
//! This part of the binary is set-user-ID root for one thing: entering
//! `/artix`, which only root can write to. What runs there runs as the
//! caller.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::raw::{c_char, c_int, c_ulong};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

pub const ROOT: &str = "/artix";
/// What SegOS knows of the installed programs.
const KNOWN: &str = "/usr/local/artix";
/// Links to them.
pub const LINKS: &str = "/usr/local/artix/bin";
/// The installed programs with windows, for the desktop's launcher.
const APPS: &str = "/usr/local/artix/apps";
/// The packages the disc came with, which get no links: a line for each.
const BASE: &str = "/artix/usr/share/segos/base";
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/bin";
/// SegOS's directories that are in `/artix` too.
const SHARED: [&str; 7] = ["proc", "sys", "dev", "run", "tmp", "home", "mnt"];
const FONTS: &str = "/usr/share/fonts/truetype";
/// Never links: SegOS's own, which know its accounts.
const OURS: [&str; 11] = [
    "segauth",
    "login",
    "su",
    "sudo",
    "passwd",
    "adduser",
    "deluser",
    "pacman",
    "pacman-key",
    "artix",
    "init",
];

unsafe extern "C" {
    fn mount(
        from: *const c_char,
        to: *const c_char,
        kind: *const c_char,
        flags: c_ulong,
        data: *const c_char,
    ) -> c_int;
    fn umount(dir: *const c_char) -> c_int;
    fn chroot(dir: *const c_char) -> c_int;
    fn signal(sig: c_int, handler: usize) -> usize;
    fn umask(mask: u32) -> u32;
    fn flock(fd: c_int, op: c_int) -> c_int;
}

fn say(e: &str) -> ! {
    eprintln!("artix: {e}");
    std::process::exit(1)
}

/// Runs `name` (or, for "artix" itself, the command after it, or a shell)
/// in `/artix`.
pub fn main(name: &str, args: &[OsString]) -> ! {
    let uid = crate::caller();
    let mask = unsafe { umask(0o022) };
    if !Path::new(ROOT).join("usr/bin/pacman").exists() {
        say("this SegOS has no Artix packages: its disc came without /artix");
    }
    if let Err(e) = prepare(uid) {
        say(&format!("cannot set up {ROOT}: {e}"));
    }
    unsafe { umask(mask) };
    let (program, args): (OsString, &[OsString]) = match (name, args) {
        ("artix", []) => ("bash".into(), &[]),
        ("artix", [p, rest @ ..]) => (p.clone(), rest),
        _ => (name.into(), args),
    };
    let pacman = uid == 0 && program == "pacman";
    if pacman {
        if let Err(e) = first_time(args) {
            say(&e);
        }
        // Stays outside, to put the links right afterwards.
        let ended = inside(&program, args, 0).spawn().and_then(|mut child| {
            // Ctrl-C is for pacman.
            unsafe { signal(2, 1) };
            child.wait()
        });
        let code = match ended {
            Ok(s) => s.code().unwrap_or(1),
            Err(e) => say(&format!("pacman: {e}")),
        };
        if let Err(e) = refresh(Path::new(ROOT), Path::new("/")) {
            say(&format!("cannot make the links to the programs: {e}"));
        }
        std::process::exit(code);
    }
    let e = inside(&program, args, uid).exec();
    eprintln!("{}: {e}", program.to_string_lossy());
    std::process::exit(if e.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

/// A command that runs in `/artix` as `uid`, in the same directory if it
/// is there too.
fn inside(program: &OsStr, args: &[OsString], uid: u32) -> Command {
    let user = crate::by_uid("", uid);
    let groups = user.as_ref().map_or(vec![], |u| crate::groups("", u));
    let gid = user.as_ref().map(|u| u.gid);
    let home = user.map_or("/".into(), |u| u.home);
    let here = std::env::current_dir().unwrap_or("/".into());
    let mut cmd = Command::new(program);
    cmd.args(args).env("PATH", PATH);
    // The path is looked for by the new process, in its new root.
    let root = CString::new(ROOT).unwrap();
    unsafe {
        cmd.pre_exec(move || {
            if chroot(root.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            std::env::set_current_dir("/")?;
            match gid {
                Some(gid) => crate::become_ids(uid, gid, &groups)?,
                None => return Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            }
            // As the user now: their rights decide.
            if std::env::set_current_dir(&here).is_err() {
                let _ = std::env::set_current_dir(&home);
            }
            Ok(())
        });
    }
    cmd
}

fn mounted(from: &str, to: &str, kind: &str, flags: c_ulong, data: &str) -> io::Result<()> {
    let c = |s| CString::new(s).unwrap();
    let (from, to, kind, data) = (c(from), c(to), c(kind), c(data));
    let (f, t, k, d) = (from.as_ptr(), to.as_ptr(), kind.as_ptr(), data.as_ptr());
    match unsafe { mount(f, t, k, flags, d) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn bind(from: &str, to: &str) -> io::Result<()> {
    mounted(from, to, "", 0x5000, "") // MS_BIND | MS_REC
}

/// The live disc cannot be written to (a CD) or is nearly full (a USB
/// stick): `/artix` goes into memory, until the computer goes off.
fn into_memory() -> io::Result<()> {
    let info = std::fs::read_to_string("/proc/meminfo")?;
    let free = info
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|v| v.trim().trim_end_matches(" kB").parse::<u64>().ok())
        .unwrap_or(0);
    if free < 700 << 10 {
        return Err(io::Error::other(
            "on the live disc, installed programs are in memory, and this computer has too little \
             free (2 GB in all is enough to begin with): install SegOS on a disk for them",
        ));
    }
    eprintln!(
        "artix: this is the live disc: what you install is in memory, and gone at the end ..."
    );
    mounted("tmpfs", KNOWN, "tmpfs", 0, "mode=755")?;
    let copy = format!("{KNOWN}/root");
    let done = Command::new("/bin/cp").args(["-a", ROOT, &copy]).status();
    if !done.is_ok_and(|s| s.success()) {
        let to = CString::new(KNOWN).unwrap();
        unsafe { umount(to.as_ptr()) };
        return Err(io::Error::other("copying it into memory failed"));
    }
    bind(&copy, ROOT)
}

/// Mounts what is shared and tells Artix who the user is.
fn prepare(uid: u32) -> io::Result<()> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open("/run/artix.lock")?;
    if unsafe { flock(lock.as_raw_fd(), 2) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mounts = std::fs::read_to_string("/proc/mounts")?;
    if !mounts.lines().any(|l| l.split(' ').nth(1) == Some(ROOT)) {
        if Path::new("/etc/segos-live").exists() {
            into_memory()?;
        } else {
            // A mount of its own: pacman asks how much room there is on
            // the one that its root directory is.
            bind(ROOT, ROOT)?;
        }
    }
    let shared = SHARED
        .iter()
        .map(|d| (format!("/{d}"), format!("{ROOT}/{d}")))
        // SegOS's fonts, where fontconfig looks too: packages do not ask
        // for any, and there are programs that crash without.
        .chain([(FONTS.into(), format!("{ROOT}/usr/local/share/fonts/segos"))]);
    for (from, to) in shared {
        let Ok(a) = std::fs::metadata(&from) else {
            continue;
        };
        let _ = std::fs::create_dir_all(&to);
        let b = std::fs::metadata(&to)?;
        if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
            continue;
        }
        bind(&from, &to)?;
    }
    // D-Bus wants the computer to have a number of its own.
    let id = format!("{ROOT}/etc/machine-id");
    if std::fs::read(&id).map_or(true, |i| i.len() < 32) {
        let mut b = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
        let text: String = b.iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(&id, text + "\n")?;
    }
    for f in ["resolv.conf", "hosts", "localtime"] {
        let to = format!("{ROOT}/etc/{f}");
        if let Ok(new) = std::fs::read(format!("/etc/{f}"))
            && std::fs::read(&to).ok().as_ref() != Some(&new)
        {
            // Not through a link that a package made of it.
            let _ = std::fs::remove_file(&to);
            std::fs::write(&to, new)?;
        }
    }
    if uid != 0
        && let Some(u) = crate::by_uid("", uid)
        && crate::by_uid(ROOT, uid).as_ref().map(|o| &o.name) != Some(&u.name)
    {
        know(ROOT, &u)?;
    }
    Ok(())
}

/// Puts `u` into `root`'s account files, without a password.
fn know(root: &str, u: &crate::User) -> io::Result<()> {
    let _lock = crate::Lock::take(root)?;
    let without = |file: &str| -> String {
        let id = u.uid.to_string();
        crate::read(root, file)
            .unwrap_or_default()
            .lines()
            .filter(|l| {
                let mut f = l.split(':');
                f.next() != Some(&u.name) && f.nth(1) != Some(&id)
            })
            .map(|l| format!("{l}\n"))
            .collect()
    };
    let group = format!("{}{}:x:{}:\n", without("group"), u.name, u.gid);
    crate::replace(root, "group", &group, 0o644)?;
    let line = format!(
        "{}:x:{}:{}:{}:{}:/bin/bash\n",
        u.name, u.uid, u.gid, u.full_name, u.home
    );
    crate::replace(root, "passwd", &(without("passwd") + &line), 0o644)
}

/// What Artix's own installer would have done: a keyring of this
/// computer's, with Artix's packagers in it, and the list of packages.
fn first_time(args: &[OsString]) -> Result<(), String> {
    let run = |program: &str, args: &[&str]| {
        let args: Vec<OsString> = args.iter().map(|a| a.into()).collect();
        match inside(OsStr::new(program), &args, 0).output() {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(format!(
                "{program}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Err(format!("{program}: {e}")),
        }
    };
    let gets = |a: &&OsString| matches!(a.as_bytes(), [b'-', b'S' | b'U', ..]);
    let op = args.iter().find(gets);
    if op.is_none() {
        return Ok(());
    }
    let keys = format!("{ROOT}/etc/pacman.d/gnupg");
    let done = format!("{keys}/.segos-made");
    if !Path::new(&done).exists() {
        eprintln!("artix: making the keyring that checks the packages (only this once) ...");
        let _ = std::fs::remove_dir_all(&keys);
        run("pacman-key", &["--init"])?;
        run("pacman-key", &["--populate", "artix"])?;
        std::fs::write(&done, "").map_err(|e| format!("{done}: {e}"))?;
    }
    let asks = op.is_some_and(|a| a.as_bytes()[1] == b'S' && !a.as_bytes().contains(&b'y'));
    if asks
        && !Path::new(ROOT)
            .join("var/lib/pacman/sync/system.db")
            .exists()
    {
        eprintln!("artix: fetching the list of packages (pacman -Sy) ...");
        run("pacman", &["-Sy"])?;
    }
    Ok(())
}

/// The files of the packages in `root` that the disc did not come with.
fn added(root: &Path) -> io::Result<Vec<String>> {
    let base = std::fs::read_to_string(root.join(BASE.trim_start_matches("/artix/")))?;
    let base: BTreeSet<&str> = base.lines().collect();
    let mut out = Vec::new();
    for e in std::fs::read_dir(root.join("var/lib/pacman/local"))? {
        let dir = e?;
        // "name-version-release"
        let name = dir.file_name().to_string_lossy().into_owned();
        let mut parts = name.rsplitn(3, '-');
        let name = parts.nth(2).unwrap_or("");
        if name.is_empty() || base.contains(name) {
            continue;
        }
        let list = std::fs::read(dir.path().join("files")).unwrap_or_default();
        let list = String::from_utf8_lossy(&list).into_owned();
        out.extend(
            list.lines()
                .take_while(|l| *l != "%BACKUP%")
                .filter(|l| l.starts_with("usr/") && !l.ends_with('/'))
                .map(String::from),
        );
    }
    Ok(out)
}

/// Makes the links and the launcher's list anew, in SegOS's `system`.
fn refresh(root: &Path, system: &Path) -> io::Result<()> {
    let files = added(root)?;
    let bin = system.join(LINKS.trim_start_matches('/'));
    std::fs::create_dir_all(&bin)?;
    let want: BTreeSet<&str> = files
        .iter()
        .filter_map(|f| f.strip_prefix("usr/bin/"))
        .filter(|n| !n.contains('/') && !OURS.contains(n))
        .collect();
    for e in std::fs::read_dir(&bin)? {
        let e = e?;
        if !want.contains(&*e.file_name().to_string_lossy()) {
            std::fs::remove_file(e.path())?;
        }
    }
    for n in &want {
        match symlink("/usr/bin/segauth", bin.join(n)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    let mut apps = BTreeMap::new();
    for f in &files {
        if f.starts_with("usr/share/applications/")
            && f.ends_with(".desktop")
            && let Ok(text) = std::fs::read(root.join(f))
            && let Some((name, line)) = launcher(&String::from_utf8_lossy(&text))
        {
            apps.insert(name, line);
        }
    }
    let text: String = apps.into_values().collect();
    let apps = system.join(APPS.trim_start_matches('/'));
    let new = apps.with_extension("new");
    std::fs::write(&new, text)?;
    std::fs::rename(new, apps)
}

/// A .desktop file's program, as a line of the launcher's list.
fn launcher(text: &str) -> Option<(String, String)> {
    let mut lines = text.lines().skip_while(|l| l.trim() != "[Desktop Entry]");
    lines.next();
    let keys: BTreeMap<&str, &str> = lines
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let is = |k: &str| keys.get(k).is_some_and(|v| *v == "true");
    if keys.get("Type") != Some(&"Application") || is("NoDisplay") || is("Hidden") {
        return None;
    }
    let clean = |s: &str| s.replace('|', " ");
    // %f, %U and the like stand for files to open: none.
    let words: Vec<&str> = keys
        .get("Exec")?
        .split_whitespace()
        .filter(|w| !(w.len() == 2 && w.starts_with('%')))
        .collect();
    let mut cmd = words.join(" ");
    if cmd.is_empty() || cmd.contains('|') {
        return None;
    }
    if let Some(p) = cmd.strip_prefix("/usr/bin/") {
        cmd = p.into();
    }
    if is("Terminal") {
        cmd = format!("segterm -e {cmd}");
    }
    let name = clean(keys.get("Name")?);
    let comment = clean(keys.get("Comment").unwrap_or(&""));
    let line = format!("{name} | {cmd} | {comment}\n");
    Some((name, line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_launcher() {
        let top = std::env::temp_dir().join(format!("artix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        let root = top.join("artix");
        let put = |p: &str, t: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        put("usr/share/segos/base", "bash\ngcc-libs\n");
        put("var/lib/pacman/local/ALPM_DB_VERSION", "9\n");
        put(
            "var/lib/pacman/local/bash-5.3-1/files",
            "%FILES%\nusr/bin/bash\n",
        );
        let gimp = "%FILES%\nusr/\nusr/bin/\nusr/bin/gimp\nusr/bin/sudo\n\
                    usr/share/applications/gimp.desktop\n\n%BACKUP%\nusr/bin/no\t0\n";
        put("var/lib/pacman/local/gimp-3.0-1/files", gimp);
        put(
            "usr/share/applications/gimp.desktop",
            "[Desktop Entry]\nType=Application\nName=GIMP\nName[fr]=x\nExec=/usr/bin/gimp -n %U\n\
             Comment=Pictures\n[Desktop Action x]\nExec=no\n",
        );
        refresh(&root, &top).unwrap();
        let names = || -> Vec<String> {
            let mut v: Vec<_> = std::fs::read_dir(top.join("usr/local/artix/bin"))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(), ["gimp"]);
        let apps = || std::fs::read_to_string(top.join("usr/local/artix/apps")).unwrap();
        assert_eq!(apps(), "GIMP | gimp -n | Pictures\n");
        std::fs::remove_dir_all(root.join("var/lib/pacman/local/gimp-3.0-1")).unwrap();
        refresh(&root, &top).unwrap();
        assert!(names().is_empty() && apps().is_empty());
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn hidden_programs() {
        let e = "[Desktop Entry]\nType=Application\nName=A\nExec=a\n";
        assert!(launcher(e).is_some());
        assert_eq!(launcher(&format!("{e}NoDisplay=true\n")), None);
        assert_eq!(launcher("[Desktop Entry]\nType=Link\nName=A\n"), None);
        let t = launcher(&format!("{e}Terminal=true\n")).unwrap();
        assert_eq!(t.1, "A | segterm -e a | \n");
    }

    #[test]
    fn known_user() {
        let d = std::env::temp_dir().join(format!("artix-know-{}", std::process::id()));
        std::fs::create_dir_all(d.join("etc")).unwrap();
        std::fs::write(
            d.join("etc/passwd"),
            "root:x:0:0::/root:/bin/sh\nold:x:1000:1000::/:/x\n",
        )
        .unwrap();
        let d = d.to_str().unwrap();
        let mut u = crate::by_uid(d, 1000).unwrap();
        u.name = "ada".into();
        know(d, &u).unwrap();
        assert_eq!(crate::by_uid(d, 1000).unwrap().name, "ada");
        assert_eq!(crate::users(d).len(), 2);
        std::fs::remove_dir_all(d).unwrap();
    }
}
