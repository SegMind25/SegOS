//! `segos-session COMMAND`: around every desktop that is not SegOS's own.
//!
//! Artix has no service manager for users: what other systems start with a
//! session, nobody starts here. This does, and starts it again if it ends:
//! PipeWire (all sound, and the microphone) with its two companions. It also
//! has Plasma begin as SegOS wants it: light, in the chosen look and with
//! the chosen keyboard layouts. These are only defaults, in a folder that
//! Plasma reads after the user's own: whatever is changed in its settings
//! counts. And it tells of updates.

use crate::{layout, news, sys, theme};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// All that makes sound, in the order it is needed.
const SOUND: [&str; 3] = ["pipewire", "wireplumber", "pipewire-pulse"];

/// The settings that are the same on every computer.
const SETTINGS: &str = "/usr/share/segos/plasma";

/// Runs `program` for as long as the session lasts.
fn keep(program: &'static str) {
    let mut wait = 1;
    loop {
        let start = Instant::now();
        let mut c = Command::new(program);
        c.stdin(Stdio::null());
        // SAFETY: one system call, which touches no memory.
        unsafe { c.pre_exec(sys::die_with_parent) };
        match c.status() {
            Ok(s) => eprintln!("segos-session: {program} ended ({s})"),
            Err(e) => {
                eprintln!("segos-session: {program}: {e}");
                return;
            }
        }
        wait = match start.elapsed() > Duration::from_secs(60) {
            true => 1,
            false => (wait * 2).min(60),
        };
        std::thread::sleep(Duration::from_secs(wait));
    }
}

fn sound(runtime: &str) {
    let socket = format!("{runtime}/pipewire-0");
    // (Another session of this user has it already.)
    if UnixStream::connect(&socket).is_ok() {
        return;
    }
    for p in SOUND {
        // One child each, and its thread stays: they are killed when it ends.
        std::thread::spawn(move || keep(p));
        if p == SOUND[0] {
            for _ in 0..50 {
                if UnixStream::connect(&socket).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// What is known of the computer, for how much Plasma may move.
struct Computer {
    memory: u64,
    processors: usize,
    card: bool,
    live: bool,
}

/// How long movements take: 1 is KDE's own speed, 0 is none.
fn speed(c: &Computer) -> &'static str {
    if !c.card || c.memory < 3 << 30 || c.processors < 2 {
        "0"
    } else {
        "0.5"
    }
}

/// Plasma's settings for this computer and this user: files and texts.
fn settings(c: &Computer, look: &str, layouts: &str) -> Vec<(&'static str, String)> {
    let mut all = vec![
        (
            "kdeglobals",
            format!(
                "[KDE]\nLookAndFeelPackage={look}\nAnimationDurationFactor={}\n",
                speed(c)
            ),
        ),
        (
            "kxkbrc",
            format!(
                "[Layout]\nUse=true\nLayoutList={layouts}\nResetOldOptions=true\n\
                 Options=grp:win_space_toggle\n"
            ),
        ),
    ];
    if c.live {
        // (Its user has no password to come back with.)
        let text = "[Daemon]\nAutolock=false\nLockOnResume=false\n";
        all.push(("kscreenlockerrc", text.into()));
    }
    all
}

fn plasma(c: &mut Command, runtime: &str, light: bool) -> std::io::Result<()> {
    let computer = Computer {
        memory: crate::monitor::memory("MemTotal"),
        processors: std::thread::available_parallelism().map_or(1, |n| n.get()),
        card: crate::drm::render_node().is_some(),
        live: Path::new("/etc/segos-live").exists(),
    };
    let layouts = layout::line(&layout::chosen()).trim().replace(' ', ",");
    let dir = format!("{runtime}/segos-plasma");
    std::fs::create_dir_all(&dir)?;
    let t = theme::saved();
    let look = theme::plasma_name(t);
    for (f, mut text) in settings(&computer, &look, &layouts) {
        if light && f == "kdeglobals" {
            text += &crate::plasma::globals(t);
        }
        std::fs::write(format!("{dir}/{f}"), text)?;
    }
    // The picture while it starts takes longer than the start. (A look brings
    // its own back over the defaults: only the user's own file counts.)
    let home = std::env::var("HOME").unwrap_or_default();
    let splash = format!("{home}/.config/ksplashrc");
    if !Path::new(&splash).exists() {
        let _ = std::fs::create_dir_all(format!("{home}/.config"));
        let _ = std::fs::write(splash, "[KSplash]\nEngine=none\nTheme=None\n");
    }
    let old = std::env::var("XDG_CONFIG_DIRS").unwrap_or_default();
    let old = if old.is_empty() { "/etc/xdg" } else { &old };
    // (Where a look that is chosen later is put: Plasma reads it by itself.)
    let mut dirs = format!("{dir}:{SETTINGS}:{old}");
    if light {
        let looks = format!("{home}/.config/kdedefaults");
        let package = std::fs::read_to_string(format!("{looks}/package"));
        if package.is_ok_and(|p| p.trim() != look) {
            // One from before the last choice.
            std::fs::write(format!("{looks}/kdeglobals"), crate::plasma::chosen(t))?;
        }
        dirs = format!("{looks}:{dirs}");
    }
    c.env("XDG_CONFIG_DIRS", dirs);
    // What answers programs that ask for a file or the screen: without
    // GTK's, which would be started beside KDE's.
    let which = if light { "light" } else { "plasma" };
    c.env(
        "XDG_DESKTOP_PORTAL_DIR",
        format!("/usr/share/segos/{which}/portals"),
    );
    Ok(())
}

/// SegOS's light Plasma: KWin with `segbar` in place of Plasma's shell. To
/// all programs it is KDE, so that they look and work as in Plasma.
fn light(c: &mut Command) {
    c.args([
        "--xwayland",
        "--exit-with-session",
        "/usr/bin/segbar --keep",
    ])
    .env("XDG_CURRENT_DESKTOP", "KDE")
    .env("XDG_SESSION_DESKTOP", "segos-light")
    .env("XDG_MENU_PREFIX", "plasma-")
    .env("KDE_FULL_SESSION", "true")
    .env("KDE_SESSION_VERSION", "6");
}

/// Shows a message with a button while there are updates.
fn updates() {
    news::when_new(|| {
        let ask = Command::new("notify-send")
            .args(["--app-name=SegOS", "--icon=system-software-update"])
            .args(["--action=now=Update now", "--expire-time=0"])
            .args(["Updates are ready", "For SegOS and its programs."])
            .stdin(Stdio::null())
            .output();
        if ask.is_ok_and(|o| o.stdout.starts_with(b"now")) {
            let mut c = Command::new("segterm");
            c.args(["-e", "/usr/bin/segos-update", "--ask"]);
            let _ = c.stdin(Stdio::null()).status();
        }
    });
}

pub fn main(args: &[String]) {
    if args.len() < 2 {
        eprintln!("usage: segos-session COMMAND...");
        std::process::exit(2);
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", segauth::caller()));
    sound(&runtime);
    let mut c = Command::new(&args[1]);
    c.args(&args[2..]);
    let is_light = args[1] == "kwin_wayland";
    let is_plasma = args.iter().any(|a| a.contains("startplasma"));
    if (is_plasma || is_light)
        && let Err(e) = plasma(&mut c, &runtime, is_light)
    {
        eprintln!("segos-session: Plasma's settings: {e}");
    }
    if is_light {
        light(&mut c);
    }
    if is_plasma {
        updates();
    }
    let code = match c.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("segos-session: {}: {e}", args[1]);
            127
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_computers_do_not_move_windows() {
        let mut c = Computer {
            memory: 8 << 30,
            processors: 4,
            card: true,
            live: false,
        };
        assert_eq!(speed(&c), "0.5");
        let all = settings(&c, "org.segos.pixel", "us,fr");
        assert!(all[0].1.contains("LookAndFeelPackage=org.segos.pixel\n"));
        assert!(all[1].1.contains("LayoutList=us,fr\n"));
        assert_eq!(all.len(), 2);
        c.memory = 2 << 30;
        c.live = true;
        assert_eq!(speed(&c), "0");
        assert_eq!(settings(&c, "x", "us").len(), 3);
    }
}
