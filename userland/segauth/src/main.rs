//! SegOS's account programs, one set-user-ID binary under several names
//! (in place of BusyBox's, which SegOS ships without that bit):
//!
//!     login                      on the console: name, password, shell
//!     su [-] [USER] [-c CMD]     a shell (or CMD) as USER (root)
//!     sudo [-u USER] [-S] [-i | CMD...]
//!                                CMD as root, for members of `wheel`,
//!                                after their own password
//!     passwd [-l] [USER]         changes a password (root: -l locks it)
//!     adduser [-a] USER [NAME]   (root) a new account; -a: may use sudo
//!     deluser USER               (root) removes it; its home stays
//!     pacman, artix, ...         Artix Linux's programs (see artix.rs)
//!     segauth check              is the line on stdin the caller's
//!                                password? (the desktop's lock screen)

use segauth::{ADMIN, DELAY, MIN_PASSWORD, Secret, User, tty};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// The programs that are in here.
const OWN: [&str; 7] = [
    "segauth", "login", "su", "sudo", "passwd", "adduser", "deluser",
];

fn main() {
    // Under any other name (a link in /usr/local/artix/bin): that program.
    let mut all = std::env::args_os();
    let name = all.next().unwrap_or_default();
    let name = name.to_string_lossy();
    let name = name.rsplit('/').next().unwrap_or("");
    if !OWN.contains(&name.trim_start_matches('-')) {
        segauth::artix::main(name, &all.collect::<Vec<_>>());
    }
    segauth::harden();
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut name = args
        .first()
        .map_or("", |a| a.rsplit('/').next().unwrap_or(a));
    let mut rest = args.get(1..).unwrap_or(&[]);
    if name.trim_start_matches('-') == "segauth" {
        let Some(n) = rest.first() else {
            die(
                "segauth",
                "usage: segauth login|su|sudo|passwd|adduser|deluser|check|suspend|poweroff|restart ...",
            );
        };
        name = n;
        rest = &rest[1..];
    }
    match name.trim_start_matches('-') {
        "login" => login(),
        "su" => su(rest),
        "sudo" => sudo(rest),
        "passwd" => passwd(rest),
        "adduser" => adduser(rest),
        "deluser" => deluser(rest),
        "check" => check(),
        "suspend" => suspend(),
        "poweroff" => halt(false),
        "restart" => halt(true),
        n => die("segauth", &format!("no program {n:?} here")),
    }
}

fn die(who: &str, why: &str) -> ! {
    eprintln!("{who}: {why}");
    std::process::exit(1)
}

fn me(who: &str) -> User {
    segauth::by_uid("", segauth::caller()).unwrap_or_else(|| die(who, "you are not in /etc/passwd"))
}

fn need_root(who: &str) {
    if segauth::caller() != 0 {
        die(who, "only root may do this (try sudo)");
    }
}

/// Asks for `u`'s password on the terminal; ends the program after three
/// wrong ones.
fn authenticate(who: &str, u: &User, prompt: &str) {
    match segauth::secret("", &u.name) {
        Secret::Open => return,
        Secret::Locked => {
            std::thread::sleep(DELAY);
            die(
                who,
                &format!("{}'s account has no password to log in with", u.name),
            );
        }
        Secret::Hash(_) => {}
    }
    for _ in 0..3 {
        let Ok(Some(p)) = tty::password(prompt) else {
            die(who, "no password");
        };
        if segauth::check("", &u.name, &p) {
            return;
        }
        std::thread::sleep(DELAY);
        eprintln!("{who}: that is not the password");
    }
    std::process::exit(1)
}

/// What a new session keeps of the caller's environment: the terminal's
/// type and the language, if they look like that.
fn kept() -> Vec<(&'static str, String)> {
    ["TERM", "COLORTERM", "LANG"]
        .into_iter()
        .filter_map(|k| Some((k, std::env::var(k).ok()?)))
        .filter(|(_, v)| {
            v.len() < 64
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.+@".contains(c))
        })
        .collect()
}

/// Becomes `u` and runs `cmd` with exactly the environment it was given.
fn run(who: &str, u: &User, mut cmd: Command) -> ! {
    let groups = segauth::groups("", u);
    if let Err(e) = segauth::become_ids(u.uid, u.gid, &groups) {
        die(who, &format!("cannot become {}: {e}", u.name));
    }
    let e = cmd.exec();
    eprintln!("{who}: {}: {e}", cmd.get_program().to_string_lossy());
    std::process::exit(if e.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

/// `u`'s shell as a login shell, in its home directory.
fn login_shell(who: &str, u: &User) -> ! {
    let groups = segauth::groups("", u);
    let mut cmd = Command::new(&u.shell);
    let base = u.shell.rsplit('/').next().unwrap_or("sh");
    cmd.arg0(format!("-{base}"))
        .env_clear()
        .envs(kept())
        .envs(segauth::environment(u));
    // The home as its owner sees it.
    if let Err(e) = segauth::become_ids(u.uid, u.gid, &groups) {
        die(who, &format!("cannot become {}: {e}", u.name));
    }
    if std::env::set_current_dir(&u.home).is_err() {
        eprintln!("{who}: no home directory {}", u.home);
        let _ = std::env::set_current_dir("/");
    }
    let e = cmd.exec();
    die(who, &format!("{}: {e}", u.shell))
}

fn login() -> ! {
    need_root("login");
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    // The terminal is root's again, whoever had it before.
    let terminal = |uid: u32, mode: u32| {
        let _ = std::os::unix::fs::fchown(std::io::stdin(), Some(uid), Some(0));
        let _ = std::fs::set_permissions("/proc/self/fd/0", std::fs::Permissions::from_mode(mode));
    };
    terminal(0, 0o600);
    loop {
        eprintln!();
        let name = match tty::line(&format!("{} login: ", host.trim())) {
            Ok(Some(n)) => n.trim().to_string(),
            _ => std::process::exit(1),
        };
        if name.is_empty() {
            continue;
        }
        let user = segauth::by_name("", &name);
        let open = user.is_some() && segauth::secret("", &name) == Secret::Open;
        // The same question and the same wait whether or not the name
        // exists.
        let ok = open
            || match tty::password("Password: ") {
                Ok(Some(p)) => segauth::check("", &name, &p),
                _ => continue,
            };
        if let (true, Some(u)) = (ok, user) {
            if let Ok(motd) = std::fs::read_to_string("/etc/motd") {
                print!("{motd}");
            }
            terminal(u.uid, 0o600);
            login_shell("login", &u);
        }
        std::thread::sleep(DELAY);
        eprintln!("Login incorrect");
    }
}

fn su(args: &[String]) -> ! {
    let (mut login, mut name, mut command) = (false, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-" | "-l" | "--login" => login = true,
            "-c" => {
                command = Some(it.next().unwrap_or_else(|| die("su", "-c needs a command")));
            }
            a if a.starts_with('-') => die("su", "usage: su [-] [USER] [-c COMMAND]"),
            a if name.is_none() => name = Some(a),
            _ => die("su", "usage: su [-] [USER] [-c COMMAND]"),
        }
    }
    let name = name.unwrap_or("root");
    let Some(u) = segauth::by_name("", name) else {
        die("su", &format!("no user {name}"));
    };
    if segauth::caller() != 0 {
        authenticate("su", &u, "Password: ");
    }
    if login && command.is_none() {
        login_shell("su", &u);
    }
    let mut cmd = Command::new(&u.shell);
    cmd.env_clear().envs(kept()).envs(segauth::environment(&u));
    if let Some(c) = command {
        cmd.arg("-c").arg(c);
    }
    if login {
        cmd.current_dir(&u.home);
    }
    run("su", &u, cmd)
}

/// The program `name` stands for, in the trusted path unless it says
/// where it is.
fn find(name: &str) -> Option<String> {
    if name.contains('/') {
        return Some(name.into());
    }
    segauth::PATH.split(':').find_map(|d| {
        let p = format!("{d}/{name}");
        let m = std::fs::metadata(&p).ok()?;
        (m.is_file() && m.permissions().mode() & 0o111 != 0).then_some(p)
    })
}

fn sudo(args: &[String]) -> ! {
    const USAGE: &str = "usage: sudo [-u USER] [-S] [-i | COMMAND...]";
    let (mut target, mut shell) = ("root", false);
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += 1;
        match a.as_str() {
            "-u" => {
                target = args.get(i).unwrap_or_else(|| die("sudo", USAGE));
                i += 1;
            }
            "-i" | "-s" => shell = true,
            // The password comes from the standard input anyway.
            "-S" => {}
            "--" => break,
            _ => die("sudo", USAGE),
        }
    }
    let command = &args[i..];
    if command.is_empty() != shell {
        die("sudo", USAGE);
    }
    let Some(u) = segauth::by_name("", target) else {
        die("sudo", &format!("no user {target}"));
    };
    let caller = me("sudo");
    if caller.uid != 0 {
        if !segauth::is_member("", &caller, ADMIN) {
            die(
                "sudo",
                &format!("{} is not in the group {ADMIN}", caller.name),
            );
        }
        let prompt = format!("[sudo] password for {}: ", caller.name);
        authenticate("sudo", &caller, &prompt);
    }
    if shell {
        login_shell("sudo", &u);
    }
    let Some(program) = find(&command[0]) else {
        eprintln!("sudo: {}: command not found", command[0]);
        std::process::exit(127);
    };
    let mut cmd = Command::new(program);
    cmd.arg0(&command[0])
        .args(&command[1..])
        .env_clear()
        .envs(kept())
        .envs(segauth::environment(&u))
        .env("SUDO_USER", &caller.name)
        .env("SUDO_UID", caller.uid.to_string())
        .env("SUDO_GID", caller.gid.to_string());
    run("sudo", &u, cmd)
}

/// A new password, typed twice.
fn new_password(who: &str, name: &str) -> String {
    let ask = |p: &str| match tty::password(p) {
        Ok(Some(p)) => p,
        _ => die(who, "no password: nothing changed"),
    };
    let p = ask(&format!("New password for {name}: "));
    if segauth::caller() != 0 && p.chars().count() < MIN_PASSWORD {
        let why = format!("a password needs {MIN_PASSWORD} characters: nothing changed");
        die(who, &why);
    }
    if p.is_empty() {
        die(who, "an empty password: nothing changed");
    }
    if ask("The same again: ") != p {
        die(who, "the two are not the same: nothing changed");
    }
    p
}

fn passwd(args: &[String]) {
    let caller = segauth::caller();
    let flag = args.first().filter(|a| a.starts_with('-'));
    let name = args.get(flag.is_some() as usize).cloned();
    let name = name.unwrap_or_else(|| me("passwd").name);
    let Some(u) = segauth::by_name("", &name) else {
        die("passwd", &format!("no user {name}"));
    };
    let done = match flag.map(String::as_str) {
        Some("-l") => {
            need_root("passwd");
            segauth::lock("", &name)
        }
        Some(_) => die("passwd", "usage: passwd [-l] [USER]"),
        None => {
            if caller != 0 {
                if u.uid != caller {
                    die("passwd", "only root may change another user's password");
                }
                authenticate("passwd", &u, "Current password: ");
            }
            let p = new_password("passwd", &name);
            segauth::set_password("", &name, &p)
        }
    };
    match done {
        Ok(()) => println!("passwd: {name}'s password is changed"),
        Err(e) => die("passwd", &format!("/etc/shadow: {e}")),
    }
}

fn adduser(args: &[String]) {
    need_root("adduser");
    let admin = args.first().is_some_and(|a| a == "-a");
    let args = &args[admin as usize..];
    let Some(name) = args.first().filter(|n| segauth::valid_name(n)) else {
        die(
            "adduser",
            "usage: adduser [-a] USER [FULL NAME] (USER: a to z, 0 to 9, - and _)",
        );
    };
    if segauth::by_name("", name).is_some() {
        die("adduser", &format!("{name} exists already"));
    }
    let password = new_password("adduser", name);
    match segauth::add_user("", name, &args[1..].join(" "), Some(&password), admin) {
        Ok(u) => println!("adduser: {name} (uid {}), home {}", u.uid, u.home),
        Err(e) => die("adduser", &e.to_string()),
    }
}

fn deluser(args: &[String]) {
    need_root("deluser");
    let [name] = args else {
        die("deluser", "usage: deluser USER");
    };
    match segauth::by_name("", name) {
        Some(u) if u.uid == 0 => die("deluser", "not root"),
        Some(u) => match segauth::remove_user("", name) {
            Ok(()) => println!("deluser: {name} is gone; {} stays", u.home),
            Err(e) => die("deluser", &e.to_string()),
        },
        None => die("deluser", &format!("no user {name}")),
    }
}

/// Suspends the machine, for whoever sits at it: the desktop, which runs
/// as its user, may not write to /sys.
fn suspend() {
    if let Err(e) = std::fs::write("/sys/power/state", "mem") {
        die("segauth", &format!("cannot suspend: {e}"));
    }
}

/// Turns the machine off, or restarts it, for whoever sits at it: asks
/// every program to end, waits a little and writes everything to the disk.
fn halt(restart: bool) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
        fn sync();
        fn reboot(cmd: i32) -> i32;
        fn setsid() -> i32;
        fn signal(sig: i32, handler: usize) -> usize;
    }
    // Where there is a service manager, it stops what runs in order.
    let how = if restart { "-r" } else { "-p" };
    let mut ask = std::process::Command::new("/usr/bin/shutdown");
    if ask.arg(how).env_clear().status().is_ok_and(|s| s.success()) {
        return;
    }
    unsafe {
        // Not ended itself by the end of the terminal it was typed in.
        setsid();
        signal(1, 1);
        signal(15, 1);
        kill(-1, 15);
        std::thread::sleep(std::time::Duration::from_secs(1));
        sync();
        reboot(if restart { 0x0123_4567 } else { 0x4321_fedc });
    }
    die("segauth", "the machine cannot be turned off");
}

fn check() {
    let u = me("segauth");
    let p = tty::line("").ok().flatten().unwrap_or_default();
    if !segauth::check("", &u.name, &p) {
        std::thread::sleep(DELAY);
        std::process::exit(1);
    }
}
