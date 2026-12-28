//! `segos-files [FOLDER]`: opens the file manager that the user chose, for
//! keys and menus; `segos-files --answer` starts it for programs that want to
//! show a file in its folder (D-Bus's org.freedesktop.FileManager1).
//!
//! The choice is where all desktops look for it: `inode/directory` in
//! `mimeapps.list`, the user's own before the system's.

use crate::bus::{self, Body, Bus, Call, Reader};
use crate::ui;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub struct Manager {
    /// The name of its .desktop file, without the ending.
    pub id: &'static str,
    pub name: &'static str,
    pub text: &'static str,
    program: &'static str,
    /// What makes it answer other programs without a window.
    waits: Option<&'static str>,
}

/// The first is the usual one.
pub const ALL: [Manager; 2] = [
    Manager {
        id: "segfiles",
        name: "SegOS Files",
        text: "The usual one: tabs, two panes, previews; light, in Rust",
        program: "/usr/bin/segfiles",
        waits: None,
    },
    Manager {
        id: "org.kde.dolphin",
        name: "Dolphin",
        text: "KDE's, with network folders and add-ons",
        program: "/usr/bin/dolphin",
        waits: Some("--daemon"),
    },
];

const KIND: &str = "inode/directory";
const SECTION: &str = "[Default Applications]";
const SYSTEM: &str = "/etc/xdg/mimeapps.list";

fn own() -> PathBuf {
    let dir = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty());
    dir.map_or_else(|| ui::home().join(".config"), PathBuf::from)
        .join("mimeapps.list")
}

/// The program for files of this kind in a `mimeapps.list`.
pub fn named<'a>(text: &'a str, of: &str) -> Option<&'a str> {
    let mut inside = false;
    for l in text.lines().map(str::trim) {
        if l.starts_with('[') {
            inside = l == SECTION;
        } else if inside
            && let Some((kind, ids)) = l.split_once('=')
            && kind.trim() == of
        {
            let id = ids.split(';').next()?.trim();
            return Some(id.strip_suffix(".desktop").unwrap_or(id));
        }
    }
    None
}

/// The same list with `id` as the program for folders.
fn with(text: &str, id: &str) -> String {
    let line = format!("{KIND}={id}.desktop");
    let mut out: Vec<&str> = Vec::new();
    let mut inside = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == SECTION;
        }
        if !(inside && t.split_once('=').is_some_and(|(k, _)| k.trim() == KIND)) {
            out.push(l);
        }
    }
    match out.iter().position(|l| l.trim() == SECTION) {
        Some(i) => out.insert(i + 1, &line),
        None => out.extend([SECTION, &line]),
    }
    out.join("\n") + "\n"
}

/// The chosen program's id, which can be one that is not in `ALL`.
pub fn chosen() -> String {
    for f in [own(), SYSTEM.into()] {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        if let Some(id) = named(&text, KIND) {
            return id.into();
        }
    }
    ALL[0].id.into()
}

pub fn choose(id: &str) -> std::io::Result<()> {
    let f = own();
    if let Some(dir) = f.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let was = match std::fs::read_to_string(&f) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        r => r.unwrap_or_default(),
    };
    let before = chosen();
    std::fs::write(f, with(&was, id))?;
    crate::apps::swap_pin(&before, id)
}

pub fn here(m: &Manager) -> bool {
    Path::new(m.program).exists()
}

/// Answers programs that want to show files in their folders, by SegOS's own
/// file manager. It is started when one asks, and ends when none does any more.
fn answer() -> std::io::Result<()> {
    let socket = crate::bar::shot::bus_socket().ok_or(bus::other("there is no session's bus"))?;
    let mut bus = Bus::open(&socket)?;
    let mut serial = 0;
    let call = |name| Call {
        to: "org.freedesktop.DBus",
        path: "/org/freedesktop/DBus",
        interface: "org.freedesktop.DBus",
        name,
        signature: if name == "Hello" { "" } else { "su" },
    };
    let mut name = Body::default();
    name.text("org.freedesktop.FileManager1");
    name.u32(4);
    for (what, body) in [("Hello", &Body::default()), ("RequestName", &name)] {
        serial += 1;
        bus.stream
            .write_all(&bus::message(serial, &call(what), body))?;
    }
    loop {
        bus.until = Instant::now() + Duration::from_secs(20);
        let m = match bus.next() {
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Ok(()),
            m => m?,
        };
        let Some((h, body)) = bus::open(&m).filter(|m| m.0.kind == bus::CALL) else {
            continue;
        };
        let said = Reader::new(body).all(&h.signature).unwrap_or_default();
        let list = said.first().map(|l| l.list()).unwrap_or_default();
        let list: Vec<&str> = list.iter().filter_map(|a| a.text()).collect();
        let args: Vec<&str> = match h.name.as_str() {
            "ShowFolders" => list,
            "ShowItems" | "ShowItemProperties" => [&["--select"], &list[..]].concat(),
            _ => Vec::new(),
        };
        if args.iter().any(|a| a.starts_with("file://")) {
            let args: Vec<&std::ffi::OsStr> = args.iter().map(AsRef::as_ref).collect();
            ui::start("/usr/bin/segfiles", &args)?;
        }
        serial += 1;
        let to = Call {
            to: &h.sender,
            path: "",
            interface: "",
            name: "",
            signature: "",
        };
        let m = bus::any(bus::RETURN, serial, &to, Some(h.serial), &Body::default());
        bus.stream.write_all(&m)?;
    }
}

pub fn main(args: &[String]) {
    let id = chosen();
    let known = ALL.iter().find(|m| m.id == id && here(m));
    let mut c;
    if args.get(1).is_some_and(|a| a == "--answer") {
        let Some(waits) = known.and_then(|m| m.waits) else {
            // (Also for one that is not known, which may not answer.)
            if let Err(e) = answer() {
                eprintln!("segos-files: {e}");
                std::process::exit(1);
            }
            return;
        };
        c = Command::new(known.map_or("", |m| m.program));
        c.arg(waits);
    } else {
        let folder = args.get(1).map_or_else(ui::home, PathBuf::from);
        c = match known {
            Some(m) => Command::new(m.program),
            // Another one, which only the desktop knows how to start.
            None => Command::new("xdg-open"),
        };
        c.arg(folder);
    }
    let e = c.exec();
    eprintln!("segos-files: {}: {e}", c.get_program().display());
    std::process::exit(127);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice() {
        let system = include_str!("../../../linux/rootfs/etc/xdg/mimeapps.list");
        assert_eq!(named(system, KIND), Some(ALL[0].id));
        let was = "[Added Associations]\ninode/directory=a.desktop;\n\n\
                   [Default Applications]\ntext/plain=b.desktop\n\
                   inode/directory = org.kde.dolphin.desktop;x.desktop\n";
        assert_eq!(named(was, KIND), Some("org.kde.dolphin"));
        let now = with(was, "segfiles");
        assert_eq!(named(&now, KIND), Some("segfiles"));
        // The rest stays.
        assert!(now.contains("inode/directory=a.desktop;\n"));
        assert!(now.contains("text/plain=b.desktop\n"));
        assert_eq!(now.matches(KIND).count(), 2);
        let new = with("", "segfiles");
        assert_eq!(
            new,
            format!("{SECTION}\ninode/directory=segfiles.desktop\n")
        );
        assert_eq!(named("", KIND), None);
    }
}
