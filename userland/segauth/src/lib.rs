//! SegOS's accounts: /etc/passwd, /etc/group and /etc/shadow (Linux's
//! files, with `$6$` SHA-512 password hashes), and becoming a user.
//!
//! The functions that read or change the files take the root directory
//! they are in: "" for the running system, or where the installer
//! mounted the new one.

pub mod artix;
pub mod sha512;
pub mod tty;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::raw::{c_int, c_ulong};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// Members of this group may use sudo.
pub const ADMIN: &str = "wheel";
/// The shortest password a user may choose.
pub const MIN_PASSWORD: usize = 6;
/// How long a wrong password costs.
pub const DELAY: std::time::Duration = std::time::Duration::from_secs(2);

unsafe extern "C" {
    fn getuid() -> u32;
    fn setgroups(n: usize, list: *const u32) -> c_int;
    fn setresuid(r: u32, e: u32, s: u32) -> c_int;
    fn setresgid(r: u32, e: u32, s: u32) -> c_int;
    fn flock(fd: c_int, op: c_int) -> c_int;
    fn sysconf(name: c_int) -> i64;
    fn close_range(first: u32, last: u32, flags: c_int) -> c_int;
    fn signal(sig: c_int, handler: usize) -> usize;
    fn umask(mask: u32) -> u32;
    fn setrlimit(which: c_int, limit: *const [c_ulong; 2]) -> c_int;
}

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub full_name: String,
    pub home: String,
    pub shell: String,
}

/// What /etc/shadow says about a user's password.
#[derive(Debug, PartialEq)]
pub enum Secret {
    /// No password is asked for.
    Open,
    /// No password works.
    Locked,
    Hash(String),
}

/// The caller's real uid.
pub fn caller() -> u32 {
    unsafe { getuid() }
}

fn read(root: &str, file: &str) -> io::Result<String> {
    std::fs::read_to_string(format!("{root}/etc/{file}"))
}

fn parse_user(line: &str) -> Option<User> {
    let f: Vec<&str> = line.split(':').collect();
    let [name, _, uid, gid, gecos, home, shell] = f[..] else {
        return None;
    };
    if name.is_empty() {
        return None;
    }
    let or = |s: &str, d: &str| if s.is_empty() { d } else { s }.to_string();
    Some(User {
        name: name.into(),
        uid: uid.parse().ok()?,
        gid: gid.parse().ok()?,
        full_name: gecos.split(',').next().unwrap_or("").into(),
        home: or(home, "/"),
        shell: or(shell, "/bin/sh"),
    })
}

pub fn users(root: &str) -> Vec<User> {
    read(root, "passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(parse_user)
        .collect()
}

pub fn by_name(root: &str, name: &str) -> Option<User> {
    users(root).into_iter().find(|u| u.name == name)
}

pub fn by_uid(root: &str, uid: u32) -> Option<User> {
    users(root).into_iter().find(|u| u.uid == uid)
}

/// The people who may log in: uids from 1000, as Linux's tools give
/// them, without the reserved ones at the top.
pub fn people(root: &str) -> Vec<User> {
    let mut v = users(root);
    v.retain(|u| (1000..60000).contains(&u.uid));
    v
}

/// The user's groups: its own, and those that list it.
pub fn groups(root: &str, u: &User) -> Vec<u32> {
    let mut v = vec![u.gid];
    for line in read(root, "group").unwrap_or_default().lines() {
        let f: Vec<&str> = line.split(':').collect();
        if let [_, _, gid, members] = f[..]
            && members.split(',').any(|m| m == u.name)
            && let Ok(g) = gid.parse()
            && !v.contains(&g)
        {
            v.push(g);
        }
    }
    v
}

/// The number of the group named `name`.
pub fn group(root: &str, name: &str) -> Option<u32> {
    let text = read(root, "group").ok()?;
    text.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next() == Some(name)).then(|| f.nth(1)?.parse().ok())?
    })
}

/// Whether the user is in the group named `group`.
pub fn is_member(root: &str, u: &User, group: &str) -> bool {
    let text = read(root, "group").unwrap_or_default();
    let gid = text.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next() == Some(group)).then(|| f.nth(1)?.parse::<u32>().ok())?
    });
    gid.is_some_and(|g| groups(root, u).contains(&g))
}

fn parse_secret(s: &str) -> Secret {
    match s {
        "" => Secret::Open,
        s if s.starts_with('$') => Secret::Hash(s.into()),
        _ => Secret::Locked,
    }
}

/// `name`'s password. A user the files do not have, or files that cannot
/// be read, are locked.
pub fn secret(root: &str, name: &str) -> Secret {
    let second = |text: &str| {
        text.lines().find_map(|l| {
            let mut f = l.split(':');
            (f.next() == Some(name)).then(|| f.next().unwrap_or("!").to_string())
        })
    };
    let Some(p) = read(root, "passwd").ok().and_then(|t| second(&t)) else {
        return Secret::Locked;
    };
    if p != "x" {
        return parse_secret(&p);
    }
    read(root, "shadow")
        .ok()
        .and_then(|t| second(&t))
        .map_or(Secret::Locked, |s| parse_secret(&s))
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// Asks Linux's own checker (of PAM), which knows all kinds of hashes:
/// passwd there writes yescrypt's, not ours. It is told on a pipe, with a
/// zero at the end.
fn by_system(name: &str, password: &str) -> bool {
    use std::process::{Command, Stdio};
    let run = || -> io::Result<bool> {
        let mut c = Command::new("/usr/bin/unix_chkpwd")
            .args([name, "nullok"])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut i) = c.stdin.take() {
            i.write_all(password.as_bytes())?;
            i.write_all(&[0])?;
        }
        Ok(c.wait()?.success())
    };
    !password.contains('\0') && run().unwrap_or(false)
}

/// Whether `password` is `name`'s. Takes as long for a user who does not
/// exist (or is locked) as for one who does.
pub fn check(root: &str, name: &str, password: &str) -> bool {
    match secret(root, name) {
        Secret::Open => true,
        Secret::Locked => {
            let _ = sha512::crypt(password.as_bytes(), "$6$................");
            false
        }
        Secret::Hash(h) if root.is_empty() && !h.starts_with("$6$") => by_system(name, password),
        Secret::Hash(h) => {
            sha512::crypt(password.as_bytes(), &h).is_some_and(|c| same(c.as_bytes(), h.as_bytes()))
        }
    }
}

/// The hash of `password` with a new salt.
pub fn hash(password: &str) -> io::Result<String> {
    let mut r = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut r)?;
    let salt: String = r
        .iter()
        .map(|b| sha512::DIGITS[(b & 63) as usize] as char)
        .collect();
    sha512::crypt(password.as_bytes(), &format!("$6${salt}"))
        .ok_or_else(|| io::Error::other("cannot hash the password"))
}

/// Holds /etc/.pwd.lock while the files change, as Linux's tools do.
struct Lock(#[allow(dead_code)] File);

impl Lock {
    fn take(root: &str) -> io::Result<Lock> {
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(format!("{root}/etc/.pwd.lock"))?;
        if unsafe { flock(f.as_raw_fd(), 2) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Lock(f))
    }
}

/// Puts `text` in place of /etc/`file`, whole or not at all.
fn replace(root: &str, file: &str, text: &str, mode: u32) -> io::Result<()> {
    let path = format!("{root}/etc/{file}");
    let new = format!("{path}+");
    let _ = std::fs::remove_file(&new);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&new)?;
    // Set-user-ID root leaves the group the caller's. (Only root may:
    // the unit tests run as anyone.)
    let _ = std::os::unix::fs::fchown(&f, Some(0), Some(0));
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    let written = f.write_all(text.as_bytes()).and_then(|()| f.sync_all());
    if let Err(e) = written.and_then(|()| std::fs::rename(&new, &path)) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    Ok(())
}

/// Days since 1970, for shadow's "last changed" field.
fn today() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400)
}

/// `text` (a shadow file) with `name`'s hash set to `h`.
fn shadow_with(text: &str, name: &str, h: &str, day: u64) -> String {
    let mut out = String::new();
    let mut found = false;
    for l in text.lines() {
        let f: Vec<&str> = l.split(':').collect();
        if f[0] == name && !found {
            found = true;
            let rest = if f.len() > 3 {
                f[3..].join(":")
            } else {
                "0:99999:7:::".into()
            };
            out.push_str(&format!("{name}:{h}:{day}:{rest}\n"));
        } else if !l.is_empty() {
            out.push_str(l);
            out.push('\n');
        }
    }
    if !found {
        out.push_str(&format!("{name}:{h}:{day}:0:99999:7:::\n"));
    }
    out
}

/// Sets `name`'s password hash (or `!`: locked) in /etc/shadow.
fn set_hash(root: &str, name: &str, h: &str) -> io::Result<()> {
    let old = match read(root, "shadow") {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    replace(root, "shadow", &shadow_with(&old, name, h, today()), 0o600)?;
    // A password kept in /etc/passwd itself would win: refer to shadow.
    let passwd = read(root, "passwd")?;
    let new: String = passwd
        .lines()
        .map(|l| {
            let mut f: Vec<&str> = l.split(':').collect();
            if f[0] == name && f.len() == 7 {
                f[1] = "x";
            }
            f.join(":") + "\n"
        })
        .collect();
    if new != passwd {
        replace(root, "passwd", &new, 0o644)?;
    }
    Ok(())
}

pub fn set_password(root: &str, name: &str, password: &str) -> io::Result<()> {
    let h = hash(password)?;
    let _lock = Lock::take(root)?;
    set_hash(root, name, &h)
}

/// No password opens `name`'s account (sudo still can, for root).
pub fn lock(root: &str, name: &str) -> io::Result<()> {
    let _lock = Lock::take(root)?;
    set_hash(root, name, "!")
}

/// A name both the files and a home directory can hold: a letter, then
/// letters, digits, `-` and `_`, 32 at most, in lower case.
pub fn valid_name(n: &str) -> bool {
    n.len() <= 32
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// `text` (a group file) with `user` in the group `group` (made with
/// `gid` if it is not there).
fn group_with(text: &str, group: &str, gid: u32, user: &str) -> String {
    let mut found = false;
    let mut out: String = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut f: Vec<String> = l.split(':').map(String::from).collect();
            if f[0] == group && f.len() == 4 {
                found = true;
                if !f[3].split(',').any(|m| m == user) {
                    if !f[3].is_empty() {
                        f[3].push(',');
                    }
                    f[3].push_str(user);
                }
            }
            f.join(":") + "\n"
        })
        .collect();
    if !found {
        out.push_str(&format!("{group}:x:{gid}:{user}\n"));
    }
    out
}

/// Adds a user with its own group and home directory; an `admin` may use
/// sudo. Without a password the account is locked until one is set.
pub fn add_user(
    root: &str,
    name: &str,
    full_name: &str,
    password: Option<&str>,
    admin: bool,
) -> io::Result<User> {
    if !valid_name(name) {
        return Err(io::Error::other(format!("{name:?} cannot be a user name")));
    }
    let h = password.map_or(Ok("!".into()), hash)?;
    let _lock = Lock::take(root)?;
    let passwd = read(root, "passwd")?;
    let group = read(root, "group").unwrap_or_default();
    let has =
        |text: &str, i: usize, what: &str| text.lines().any(|l| l.split(':').nth(i) == Some(what));
    if has(&passwd, 0, name) || has(&group, 0, name) {
        return Err(io::Error::other(format!("{name} exists already")));
    }
    let uid = (1000u32..60000)
        .find(|u| !has(&passwd, 2, &u.to_string()) && !has(&group, 2, &u.to_string()))
        .ok_or_else(|| io::Error::other("no user id is free"))?;
    let full: String = full_name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | ','))
        .collect();
    let u = User {
        name: name.into(),
        uid,
        gid: uid,
        full_name: full,
        home: format!("/home/{name}"),
        shell: if std::path::Path::new(&format!("{root}/bin/bash")).exists() {
            "/bin/bash".into()
        } else {
            "/bin/sh".into()
        },
    };
    let end = |t: &str| {
        if t.is_empty() || t.ends_with('\n') {
            ""
        } else {
            "\n"
        }
    };
    let mut group = format!("{group}{}{name}:x:{uid}:\n", end(&group));
    if admin {
        group = group_with(&group, ADMIN, 10, name);
    }
    // The hash first: with the user in /etc/passwd and no shadow line the
    // account is locked, never open.
    set_hash(root, name, &h)?;
    replace(root, "group", &group, 0o644)?;
    let line = format!(
        "{name}:x:{uid}:{uid}:{}:{}:{}\n",
        u.full_name, u.home, u.shell
    );
    replace(
        root,
        "passwd",
        &format!("{passwd}{}{line}", end(&passwd)),
        0o644,
    )?;
    let home = format!("{root}{}", u.home);
    std::fs::create_dir_all(format!("{root}/home"))?;
    match std::fs::create_dir(&home) {
        Ok(()) => {
            std::os::unix::fs::chown(&home, Some(uid), Some(uid))?;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
        }
        // Somebody's files: left as they are, for root to give away.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    Ok(u)
}

/// Takes `name` out of the files. Its home directory stays.
pub fn remove_user(root: &str, name: &str) -> io::Result<()> {
    let _lock = Lock::take(root)?;
    let without = |text: String| -> String {
        text.lines()
            .filter(|l| l.split(':').next() != Some(name))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    let passwd = read(root, "passwd")?;
    let new = without(passwd.clone());
    if new == passwd {
        return Err(io::Error::other(format!("no user {name}")));
    }
    replace(root, "passwd", &new, 0o644)?;
    if let Ok(s) = read(root, "shadow") {
        replace(root, "shadow", &without(s), 0o600)?;
    }
    let group: String = without(read(root, "group").unwrap_or_default())
        .lines()
        .map(|l| {
            let mut f: Vec<String> = l.split(':').map(String::from).collect();
            if f.len() == 4 {
                let left: Vec<&str> = f[3].split(',').filter(|m| *m != name).collect();
                f[3] = left.join(",");
            }
            f.join(":") + "\n"
        })
        .collect();
    replace(root, "group", &group, 0o644)
}

/// Becomes user `uid` for good: groups first, then the ids.
pub fn become_ids(uid: u32, gid: u32, groups: &[u32]) -> io::Result<()> {
    let ok = unsafe {
        setgroups(groups.len(), groups.as_ptr()) == 0
            && setresgid(gid, gid, gid) == 0
            && setresuid(uid, uid, uid) == 0
    };
    if ok {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The path a user's (or root's) programs are looked for in.
pub const PATH: &str = "/usr/local/artix/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The environment a session of `u` starts with.
pub fn environment(u: &User) -> Vec<(&'static str, String)> {
    vec![
        ("PATH", PATH.into()),
        ("HOME", u.home.clone()),
        ("USER", u.name.clone()),
        ("LOGNAME", u.name.clone()),
        ("SHELL", u.shell.clone()),
    ]
}

/// What a set-user-ID program does before anything else: undoes what its
/// caller may have prepared (open files, ignored signals, limits that
/// make writes fail half way).
pub fn harden() {
    unsafe {
        if close_range(3, u32::MAX, 0) != 0 {
            unsafe extern "C" {
                fn close(fd: c_int) -> c_int;
            }
            for fd in 3..sysconf(4).clamp(256, 65536) as c_int {
                close(fd);
            }
        }
        for sig in 1..32 {
            if sig != 9 && sig != 19 {
                signal(sig, 0);
            }
        }
        umask(0o022);
        // RLIMIT_CORE: no core file with a password in it.
        setrlimit(4, &[0, 0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> String {
        let d = std::env::temp_dir().join(format!("segauth-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("etc")).unwrap();
        let w = |f: &str, t: &str| std::fs::write(d.join("etc").join(f), t).unwrap();
        w("passwd", "root:x:0:0:root:/root:/bin/sh\n");
        w("group", "root:x:0:\n");
        d.to_str().unwrap().into()
    }

    #[test]
    fn names() {
        for n in ["ada", "_a", "a-1", "user_2"] {
            assert!(valid_name(n), "{n}");
        }
        for n in ["", "-a", "1a", "Ada", "a b", "a:b", "é", &"a".repeat(33)] {
            assert!(!valid_name(n), "{n}");
        }
    }

    #[test]
    fn accounts() {
        let r = dir("accounts");
        assert_eq!(secret(&r, "root"), Secret::Locked);
        lock(&r, "root").unwrap();
        // Adding needs a chown, which only root may do.
        if caller() != 0 {
            return;
        }
        let u = add_user(&r, "ada", "Ada: Love,lace", Some("engine"), true).unwrap();
        assert_eq!((u.uid, u.full_name.as_str()), (1000, "Ada Lovelace"));
        assert_eq!(by_name(&r, "ada"), Some(u.clone()));
        assert!(add_user(&r, "ada", "", None, false).is_err());
        assert!(add_user(&r, "root", "", None, false).is_err());
        assert!(check(&r, "ada", "engine"));
        assert!(!check(&r, "ada", "engine "));
        assert!(!check(&r, "ada", ""));
        assert!(!check(&r, "root", ""));
        assert!(!check(&r, "nobody", ""));
        assert!(is_member(&r, &u, ADMIN));
        assert_eq!(groups(&r, &u), [1000, 10]);
        let b = add_user(&r, "bob", "", None, true).unwrap();
        assert_eq!(b.uid, 1001);
        assert!(!check(&r, "bob", ""));
        set_password(&r, "bob", "builder").unwrap();
        assert!(check(&r, "bob", "builder"));
        assert!(check(&r, "ada", "engine"));
        assert_eq!(people(&r).len(), 2);
        remove_user(&r, "ada").unwrap();
        assert!(remove_user(&r, "ada").is_err());
        assert!(!check(&r, "ada", "engine"));
        assert_eq!(
            read(&r, "group").unwrap(),
            "root:x:0:\nwheel:x:10:bob\nbob:x:1001:\n"
        );
        let mode = std::fs::metadata(format!("{r}/etc/shadow"))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        std::fs::remove_dir_all(r).unwrap();
    }
}
