//! One way to open anything (`segopen FILE`, and a double click in Files):
//! a program of Linux or Windows, a package of another system, a document.
//!
//! What a file is, its content says, not its name. What opens a document,
//! the installed programs say themselves (their `.desktop` files), after
//! the desktop's own.

mod package;

use crate::ui;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A program that starts by itself: Linux's or an AppImage.
    Program,
    Script,
    /// A Windows program: with windows of its own, or for the terminal.
    Windows,
    WindowsConsole,
    /// Known, and why it cannot be opened.
    Not(&'static str),
    Package(package::Format),
    Text,
    Other,
}

/// How much of a file [`kind`] wants to see.
const HEAD: usize = 4096;

/// What a file is, from its beginning.
fn kind(b: &[u8]) -> Kind {
    let at = |n: usize| {
        b.get(n..n + 4)
            .map(|b| u32::from_le_bytes(*b.first_chunk().unwrap()))
    };
    if let Some(f) = package::format(b) {
        return Kind::Package(f);
    }
    if b.starts_with(b"\x7fELF") {
        // (Type 1 is a part of a program, not one.)
        return if b.get(16) == Some(&1) {
            Kind::Other
        } else {
            Kind::Program
        };
    }
    if b.starts_with(b"#!") {
        return Kind::Script;
    }
    if b.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        return Kind::Not("SegOS cannot open Windows installers (MSI) and old Office files yet.");
    }
    if b.starts_with(b"MZ")
        && let Some(pe) = at(60).map(|p| p as usize)
        && b.get(pe..pe + 4) == Some(b"PE\0\0")
    {
        return windows(&b[pe + 4..]);
    }
    if b.starts_with(b"MZ") {
        return Kind::Not("This is a program for DOS, which SegOS cannot run.");
    }
    // (A character may be cut at the end.)
    let text = match std::str::from_utf8(b) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    if text && !b.contains(&0) {
        Kind::Text
    } else {
        Kind::Other
    }
}

/// A Windows program, from its headers after "PE".
fn windows(h: &[u8]) -> Kind {
    let word = |n: usize| {
        h.get(n..n + 2)
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    };
    match word(0) {
        0x8664 => {}
        0x14c => return Kind::Not("This is a 32-bit Windows program. SegOS runs 64-bit ones."),
        _ => return Kind::Not("This Windows program is for another kind of processor."),
    }
    if word(18) & 0x2000 != 0 {
        return Kind::Other; // a DLL
    }
    // The headers for 64 bits, and in them the 15th directory: .NET's.
    let optional = 20;
    let net = optional + 112 + 14 * 8;
    if word(net) != 0 || word(net + 2) != 0 {
        return Kind::Not("This program needs .NET, which SegOS does not have.");
    }
    match word(optional + 68) {
        3 => Kind::WindowsConsole,
        _ => Kind::Windows,
    }
}

fn look(p: &Path) -> io::Result<Kind> {
    // (These begin as any compressed file does.)
    if p.is_file() && p.to_string_lossy().contains(".pkg.tar") {
        return Ok(Kind::Package(package::Format::Pacman));
    }
    let mut b = Vec::new();
    fs::File::open(p)?.take(HEAD as u64).read_to_end(&mut b)?;
    Ok(kind(&b))
}

/// Downloaded programs come without the permission to run them.
fn allow(p: &Path) -> io::Result<()> {
    let mode = fs::metadata(p)?.permissions().mode();
    if mode & 0o100 == 0 {
        fs::set_permissions(p, fs::Permissions::from_mode(mode | 0o100))?;
    }
    Ok(())
}

/// Opens `p`; an error is a sentence for the user. What belongs in a
/// terminal runs in this program's own if it has one (`here`), or gets a
/// window.
pub fn open(p: &Path, here: bool) -> Result<(), String> {
    let say = |e: io::Error| format!("It cannot be opened: {e}");
    let p = p.canonicalize().map_err(say)?;
    let file = p.as_os_str();
    if p.is_dir() {
        return ui::start(ui::files(), &[file]).map_err(say);
    }
    let terminal = |args: &[&OsStr]| {
        if here {
            let s = Command::new(args[0]).args(&args[1..]).status();
            return s.map(|_| ()).map_err(say);
        }
        let args: Vec<&OsStr> = [OsStr::new("-e")].iter().chain(args).copied().collect();
        ui::start("segterm", &args).map_err(say)
    };
    match look(&p).map_err(say)? {
        Kind::Program => {
            allow(&p).map_err(say)?;
            ui::start(&p, &[]).map_err(say)
        }
        Kind::Script => {
            allow(&p).map_err(say)?;
            terminal(&[file])
        }
        Kind::Windows => ui::start("segwin", &[file]).map_err(say),
        Kind::WindowsConsole => terminal(&["segwin".as_ref(), file]),
        Kind::Package(_) if here => package::install(&p),
        Kind::Package(_) => terminal(&["segopen".as_ref(), "--wait".as_ref(), file]),
        Kind::Not(why) => Err(why.into()),
        k => {
            let c = document(&p, k).ok_or("No program that is installed opens this file.")?;
            let args: Vec<&OsStr> = c[1..].iter().map(AsRef::as_ref).collect();
            ui::start(&c[0], &args).map_err(|e| format!("{}: {e}", c[0]))
        }
    }
}

/// The command that opens a document.
fn document(p: &Path, kind: Kind) -> Option<Vec<String>> {
    use crate::icons::Icon;
    let name = p.file_name()?.to_str()?.to_lowercase();
    let own = match crate::files::kind(&name) {
        _ if crate::archive::stem(&name).is_some() => Some("segarchive"),
        Icon::Image => Some("segview"),
        Icon::Globe => Some("firefox"),
        Icon::Music if name.ends_with(".wav") => Some("aplay"),
        _ => None,
    };
    let file = p.to_str()?;
    let with = |program: &str| vec![program.to_string(), file.to_string()];
    chosen(&name, file)
        .or_else(|| own.map(with))
        .or_else(|| installed(&name, file))
        .or_else(|| (kind == Kind::Text).then(|| with("segedit")))
}

/// Where installed programs tell what they open: the user's own, those of
/// Flatpak, SegOS's and Artix's.
fn shares() -> Vec<PathBuf> {
    let own = ui::home().join(".local/share");
    let all = [
        "/var/lib/flatpak/exports/share",
        "/usr/local/share",
        "/usr/share",
        "/artix/usr/share",
    ];
    let mut out = vec![own.join("flatpak/exports/share"), own];
    out.extend(all.map(PathBuf::from));
    out
}

fn read_all(f: &str) -> String {
    let one = |d: PathBuf| fs::read_to_string(d.join(f)).unwrap_or_default();
    shares().into_iter().map(one).collect()
}

/// The first `.desktop` file with this name.
fn entry(id: &str) -> Option<String> {
    let f = format!("applications/{id}");
    shares()
        .iter()
        .find_map(|d| fs::read_to_string(d.join(&f)).ok())
}

/// The command of an installed program that says it opens such files.
fn installed(name: &str, file: &str) -> Option<Vec<String>> {
    let programs = read_all("applications/mimeinfo.cache");
    mimes(&read_all("mime/globs2"), name)
        .iter()
        .find_map(|mime| programs_for(&programs, mime).find_map(|id| command(&entry(id)?, file)))
}

/// The program that the user chose for such files, in KDE's settings or in
/// another program that lets one choose.
fn chosen(name: &str, file: &str) -> Option<Vec<String>> {
    let list = fs::read_to_string(ui::home().join(".config/mimeapps.list")).ok()?;
    mimes(&read_all("mime/globs2"), name)
        .iter()
        .find_map(|mime| {
            let id = crate::manager::named(&list, mime)?;
            command(&entry(&format!("{id}.desktop"))?, file)
        })
}

/// The programs that can open `p`: their names, and the commands for it.
pub fn choices(p: &Path) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let (Some(name), Some(file)) = (p.file_name().and_then(OsStr::to_str), p.to_str()) else {
        return out;
    };
    let mut types = match p.is_dir() {
        true => vec!["inode/directory".to_string()],
        false => mimes(&read_all("mime/globs2"), &name.to_lowercase()),
    };
    // All that is a text is one for an editor.
    if !p.is_dir() && matches!(look(p), Ok(Kind::Text | Kind::Script)) {
        types.push("text/plain".into());
    }
    let programs = read_all("applications/mimeinfo.cache");
    for id in types.iter().flat_map(|t| programs_for(&programs, t)) {
        let Some(text) = entry(id) else { continue };
        let Some(name) = text.lines().find_map(|l| l.strip_prefix("Name=")) else {
            continue;
        };
        // (Not this program again, for a folder.)
        if id != "segfiles.desktop"
            && !out.iter().any(|o| o.0 == name)
            && let Some(c) = command(&text, file)
        {
            out.push((name.into(), c));
        }
    }
    out
}

/// The types a file of this name has: lines `50:application/pdf:*.pdf`,
/// the surest first.
fn mimes(globs: &str, name: &str) -> Vec<String> {
    let mut found: Vec<(u32, usize, &str)> = globs
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let (weight, mime, glob) = (f.next()?.parse().ok()?, f.next()?, f.next()?);
            let hit = match glob.strip_prefix('*') {
                Some(end) => name.ends_with(&end.to_lowercase()),
                None => name == glob.to_lowercase(),
            };
            hit.then_some((weight, glob.len(), mime))
        })
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().map(|f| f.2.to_string()).collect()
}

/// Lines `application/pdf=a.desktop;b.desktop;`.
fn programs_for<'a>(cache: &'a str, mime: &'a str) -> impl Iterator<Item = &'a str> {
    cache
        .lines()
        .filter_map(move |l| l.strip_prefix(mime)?.strip_prefix('='))
        .flat_map(|l| l.split(';').filter(|p| !p.is_empty() && !p.contains('/')))
}

/// The `Exec` line of a `.desktop` file, for one file.
fn command(desktop: &str, file: &str) -> Option<Vec<String>> {
    let exec = desktop.lines().find_map(|l| l.strip_prefix("Exec="))?;
    let words = exec.split_whitespace().map(|w| w.trim_matches('"'));
    let mut takes = false;
    let mut c: Vec<String> = words
        .filter_map(|w| match w {
            "%f" | "%F" | "%u" | "%U" => {
                takes = true;
                Some(file.to_string())
            }
            w if w.starts_with('%') => None,
            w => Some(w.to_string()),
        })
        .collect();
    // The program by its name: SegOS's PATH has those of `/artix`.
    let program = c.first()?.rsplit('/').next()?.to_string();
    c[0] = program;
    if !takes {
        c.push(file.into());
    }
    if desktop.lines().any(|l| l == "Terminal=true") {
        c.splice(0..0, ["segterm".to_string(), "-e".into()]);
    }
    Some(c)
}

const USAGE: &str = "\
usage: segopen FILE...
Opens or runs a file, whatever it is: programs of Linux and Windows,
AppImages, documents; packages (.deb, .rpm, .pkg.tar) are installed.";

pub fn main(args: &[String]) {
    // In a window made for this, which stays until it was read.
    let wait = args.get(1).is_some_and(|a| a == "--wait");
    let files = &args[1 + wait as usize..];
    if files.is_empty() || files[0].starts_with("--") {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let here = io::stdin().is_terminal();
    let mut failed = false;
    for f in files {
        if let Err(e) = open(Path::new(f), here) {
            eprintln!("segopen: {f}: {e}");
            failed = true;
        }
    }
    if wait {
        println!("\nPress Enter to close this window.");
        let _ = io::stdin().read_line(&mut String::new());
    }
    std::process::exit(failed as i32);
}

/// Runs a command to its end and has what it printed.
fn output(c: &mut Command) -> Result<String, String> {
    let name = c.get_program().to_string_lossy().into_owned();
    let o = c.output().map_err(|e| format!("{name}: {e}"))?;
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr);
        return Err(format!("{name}: {}", e.trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe(machine: u16, subsystem: u16, net: u8) -> Kind {
        let mut b = vec![0u8; 512];
        b[..2].copy_from_slice(b"MZ");
        b[60] = 128;
        b[128..132].copy_from_slice(b"PE\0\0");
        b[132..134].copy_from_slice(&machine.to_le_bytes());
        b[132 + 20 + 68] = subsystem as u8;
        b[132 + 20 + 112 + 14 * 8] = net;
        kind(&b)
    }

    #[test]
    fn what_files_are() {
        assert_eq!(pe(0x8664, 2, 0), Kind::Windows);
        assert_eq!(pe(0x8664, 3, 0), Kind::WindowsConsole);
        assert!(matches!(pe(0x14c, 2, 0), Kind::Not(w) if w.contains("32-bit")));
        assert!(matches!(pe(0x8664, 2, 1), Kind::Not(w) if w.contains(".NET")));
        assert_eq!(kind(b"#!/bin/sh\n"), Kind::Script);
        assert_eq!(kind("caf\u{e9}".as_bytes()), Kind::Text);
        assert_eq!(kind(&"caf\u{e9}".as_bytes()[..4]), Kind::Text);
        assert_eq!(kind(b"a\0b"), Kind::Other);
        let deb = b"!<arch>\ndebian-binary   ";
        assert_eq!(kind(deb), Kind::Package(package::Format::Deb));
        for n in 0..200 {
            kind(&b"MZ".repeat(100)[..n]);
        }
    }

    #[test]
    fn who_opens_documents() {
        let globs = "# x\n50:application/pdf:*.pdf\n50:application/gzip:*.gz\n\
                     50:application/x-compressed-tar:*.tar.gz\n";
        let tar = ["application/x-compressed-tar", "application/gzip"];
        assert_eq!(mimes(globs, "a.tar.gz"), tar);
        assert!(mimes(globs, "a.txt").is_empty());
        let cache = "[MIME Cache]\napplication/pdf=evince.desktop;b.desktop;\n";
        let p: Vec<&str> = programs_for(cache, "application/pdf").collect();
        assert_eq!(p, ["evince.desktop", "b.desktop"]);
        let text = "[Desktop Entry]\nExec=/usr/bin/evince --new %i %U\nExec=no\n";
        assert_eq!(command(text, "/a b").unwrap(), ["evince", "--new", "/a b"]);
        assert_eq!(command("Exec=x\n", "/f").unwrap(), ["x", "/f"]);
    }
}
