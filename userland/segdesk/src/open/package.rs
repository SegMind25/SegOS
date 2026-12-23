//! Packages of other systems, installed with pacman like Artix's own: a
//! `.deb` or `.rpm` is repacked with its files where Artix has them.
//!
//! What else it needs is found without a list of names: its programs name
//! the libraries they load, Debian's packages of libraries are named after
//! those, and pacman knows which package has a file.
//!
//! The scripts a package would run while it is installed are not run: they
//! are written for the other system.

use super::output;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Deb,
    Rpm,
    /// Arch's and Artix's own.
    Pacman,
}

pub fn format(b: &[u8]) -> Option<Format> {
    if b.starts_with(b"!<arch>\ndebian-binary") {
        return Some(Format::Deb);
    }
    if b.starts_with(&[0xed, 0xab, 0xee, 0xdb]) {
        return Some(Format::Rpm);
    }
    None
}

/// What a package says of itself.
#[derive(Default)]
struct About {
    name: String,
    version: String,
    text: String,
    needs: Vec<String>,
}

/// A directory of our own in /tmp, which programs in `/artix` see too.
struct Temp(PathBuf);

impl Temp {
    fn new() -> std::io::Result<Temp> {
        use std::os::unix::fs::DirBuilderExt;
        let p = PathBuf::from(format!("/tmp/segopen-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&p)?;
        Ok(Temp(p))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        // (Packages may have directories that nobody may write to.)
        let _ = Command::new("chmod")
            .args(["-R", "u+rwx"])
            .arg(&self.0)
            .status();
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn artix(program: &str) -> Command {
    let mut c = Command::new("artix");
    c.arg(program);
    c
}

pub fn install(p: &Path) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let p = p.canonicalize().map_err(io)?;
    let mut head = Vec::new();
    let f = fs::File::open(&p).map_err(io)?;
    f.take(256).read_to_end(&mut head).map_err(io)?;
    let format = format(&head).unwrap_or(Format::Pacman);
    let temp = Temp::new().map_err(io)?;
    // Where `/artix` sees it, whatever the directory it is in.
    let copy = temp.0.join("package");
    fs::copy(&p, &copy).map_err(io)?;
    if format == Format::Pacman {
        return pacman(&["-U".as_ref(), copy.as_ref()]);
    }
    println!("Looking into the package ...");
    let (about, data) = match format {
        Format::Deb => deb(&temp.0, &copy)?,
        _ => (rpm(&head).ok_or("not an RPM package")?, copy),
    };
    if about.name.is_empty() || about.version.is_empty() {
        return Err("the package does not tell its name".into());
    }
    println!("{} {}: {}", about.name, about.version, about.text);

    let files = temp.0.join("files");
    fs::create_dir(&files).map_err(io)?;
    output(artix("bsdtar").arg("-C").arg(&files).arg("-xf").arg(&data))?;
    println!("Looking for what it needs ...");
    let needs = needs(&about, &files)?;
    for n in &needs {
        println!("  {n}");
    }

    let info = info(&about, &needs, size(&files));
    fs::write(temp.0.join(".PKGINFO"), info).map_err(io)?;
    let out = temp.0.join(format!("{}.pkg.tar.zst", about.name));
    let mut c = artix("bsdtar");
    c.args(["--zstd", "--uid", "0", "--gid", "0"]);
    c.args(["--uname", "root", "--gname", "root"]);
    for (from, to) in PLACES {
        c.args(["-s", &format!("#^\\./{from}#{to}#")]);
    }
    c.arg("-cf")
        .arg(&out)
        .arg("-C")
        .arg(&temp.0)
        .arg(".PKGINFO");
    let mut from = std::ffi::OsString::from("@");
    from.push(&data);
    output(c.arg(from))?;
    pacman(&["-U".as_ref(), out.as_ref()])
}

/// Where Artix has what other systems have elsewhere, as bsdtar changes
/// names (the first that fits; the last takes off the "./").
const PLACES: [(&str, &str); 6] = [
    ("\\(usr/\\)\\{0,1\\}lib/x86_64-linux-gnu/", "usr/lib/"),
    ("\\(usr/\\)\\{0,1\\}lib64/", "usr/lib/"),
    ("lib/", "usr/lib/"),
    ("\\(usr/\\)\\{0,1\\}sbin/", "usr/bin/"),
    ("\\(bin\\|usr/games\\)/", "usr/bin/"),
    ("", ""),
];

fn pacman(args: &[&std::ffi::OsStr]) -> Result<(), String> {
    println!("\nInstalling it needs your password.");
    let s = Command::new("sudo").arg("pacman").args(args).status();
    match s {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => {
            Err("pacman did not install it (is all else up to date? segos-update --apps)".into())
        }
        Err(e) => Err(format!("sudo: {e}")),
    }
}

/// A `.deb`'s control file, and the archive with its files.
fn deb(temp: &Path, p: &Path) -> Result<(About, PathBuf), String> {
    let parts = temp.join("parts");
    fs::create_dir(&parts).map_err(|e| e.to_string())?;
    output(artix("bsdtar").arg("-C").arg(&parts).arg("-xf").arg(p))?;
    let find = |start: &str| {
        let all = fs::read_dir(&parts).ok()?.flatten().map(|e| e.path());
        let is = |p: &PathBuf| {
            p.file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(start.as_bytes()))
        };
        all.into_iter().find(is)
    };
    let (Some(control), Some(data)) = (find("control.tar"), find("data.tar")) else {
        return Err("a .deb without files".into());
    };
    let text = output(
        artix("bsdtar")
            .arg("-xOf")
            .arg(control)
            .args(["--include", "*control"]),
    )?;
    let about = control_file(&text);
    if !matches!(field(&text, "Architecture"), Some("amd64" | "all")) {
        return Err("it is for another kind of processor".into());
    }
    Ok((about, data))
}

/// A field of a control file.
fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = text.lines();
    lines.find_map(|l| Some(l.strip_prefix(name)?.strip_prefix(':')?.trim()))
}

fn control_file(text: &str) -> About {
    let get = |name| field(text, name).unwrap_or_default();
    let all = [get("Pre-Depends"), get("Depends")].join(",");
    let needs = all.split(',').map(|n| n.trim().to_string());
    About {
        name: get("Package").into(),
        version: get("Version").into(),
        text: get("Description").into(),
        needs: needs.filter(|n| !n.is_empty()).collect(),
    }
}

/// An RPM's name and version, from its first bytes: "name-1.2-3".
fn rpm(head: &[u8]) -> Option<About> {
    let name = head.get(10..76)?.split(|&b| b == 0).next()?;
    let mut parts = std::str::from_utf8(name).ok()?.rsplitn(3, '-');
    let (release, version, name) = (parts.next()?, parts.next()?, parts.next()?);
    Some(About {
        name: name.into(),
        version: format!("{version}_{release}"),
        ..About::default()
    })
}

fn info(a: &About, needs: &BTreeSet<String>, size: u64) -> String {
    let good = |s: &str| {
        let ok = |c: char| {
            if c.is_ascii_alphanumeric() || "._+:~".contains(c) {
                c
            } else {
                '_'
            }
        };
        s.chars().map(ok).collect::<String>()
    };
    let name = a.name.to_lowercase();
    // (Its own name shows that it is not Artix's.)
    let mut s = format!(
        "pkgname = {name}-foreign\npkgbase = {name}-foreign\npkgver = {}-1\npkgdesc = {}\n\
         url = https://segos\nbuilddate = 1\npackager = segopen\nsize = {size}\narch = x86_64\n\
         provides = {name}\nconflict = {name}\n",
        good(&a.version),
        a.text,
    );
    for n in needs {
        s += &format!("depend = {n}\n");
    }
    s
}

fn walk(dir: &Path, f: &mut impl FnMut(&Path, &fs::Metadata)) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&e.path(), f);
        } else {
            f(&e.path(), &m);
        }
    }
}

fn size(files: &Path) -> u64 {
    let mut n = 0;
    walk(files, &mut |_, m| n += m.len());
    n
}

/// Artix's packages that have what a package needs and is not there yet.
fn needs(about: &About, files: &Path) -> Result<BTreeSet<String>, String> {
    let (mut wanted, mut own) = (BTreeSet::new(), BTreeSet::new());
    walk(files, &mut |p, m| {
        own.insert(
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
        if m.is_file()
            && let Ok(b) = fs::read(p)
        {
            wanted.extend(libraries(&b).unwrap_or_default());
        }
    });
    wanted.retain(|l| !own.contains(l));
    let exact: BTreeSet<String> = wanted.iter().map(|l| escape(l)).collect();
    let (guessed, mut others) = (guesses(&about.needs), Vec::new());
    let mut patterns: Vec<String> = exact.into_iter().collect();
    for (name, pattern) in guessed {
        match pattern {
            Some(p) => patterns.push(p),
            None => others.push(escape(&name)),
        }
    }
    let mut found = BTreeSet::new();
    if !patterns.is_empty() {
        println!("(pacman fetches its lists, which needs your password.)");
        fetch_lists()?;
        let all = format!("^usr/lib/({})$", patterns.join("|"));
        // (It ends with an error if there is none.)
        let list = output(Command::new("pacman").args(["-Fx", "--machinereadable", &all]));
        found.extend(providers(&list.unwrap_or_default()));
    }
    if !others.is_empty() {
        let all = format!("^({})$", others.join("|"));
        let list = output(Command::new("pacman").args(["-Ssq", &all]));
        found.extend(list.unwrap_or_default().lines().map(String::from));
    }
    Ok(found)
}

/// Which package has which file, and, the first time, which packages there
/// are. (That list is not renewed here: packages of today next to older
/// ones may not fit. `segos-update --apps` renews all of them.)
fn fetch_lists() -> Result<(), String> {
    let first = !Path::new("/artix/var/lib/pacman/sync/system.db").exists();
    for (list, wanted) in [("-Sy", first), ("-Fy", true)] {
        let got = || Command::new("sudo").args(["pacman", list]).status();
        if wanted && !got().is_ok_and(|s| s.success()) {
            return Err("pacman could not fetch its lists".into());
        }
    }
    Ok(())
}

/// One package for each file of pacman's answer: lines of repository,
/// package, version and file, with zeros between.
fn providers(list: &str) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let rows = list.lines().filter_map(|l| {
        let mut f = l.split('\0').skip(1);
        Some((f.next()?, f.nth(1)?))
    });
    // The shorter name is the usual one ("mesa", not "mesa-git").
    let mut rows: Vec<(&str, &str)> = rows.collect();
    rows.sort_by_key(|r| (r.0.len(), r.0));
    let first = rows.into_iter().filter(|r| files.insert(r.1));
    first.map(|r| r.0.to_string()).collect()
}

fn escape(s: &str) -> String {
    let special = |c: char| "\\.+*?()[]{}|^$".contains(c);
    s.chars().fold(String::new(), |mut o, c| {
        if special(c) {
            o.push('\\');
        }
        o.push(c);
        o
    })
}

/// Debian's names of what a package needs, and for libraries a pattern of
/// their files: "libgtk-3-0t64" has "libgtk-3.so.0", "libnss3" has
/// "libnss3.so", "libasound2" has "libasound.so.2".
fn guesses(needs: &[String]) -> Vec<(String, Option<String>)> {
    let clean = |n: &str| {
        let n = n.split(['(', ':', '[', ' ']).next().unwrap_or_default();
        n.strip_suffix("t64").unwrap_or(n).to_string()
    };
    let names = needs
        .iter()
        .flat_map(|n| n.split('|').map(|n| clean(n.trim())));
    names
        .filter(|n| !n.is_empty())
        .map(|n| {
            let pattern = n.starts_with("lib").then(|| {
                let stem = n.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
                let version = &n[stem.len()..];
                let stem = stem.strip_suffix('-').unwrap_or(stem);
                if version.is_empty() {
                    return format!("{}\\.so", loose(&n));
                }
                format!(
                    "({}\\.so|{}\\.so\\.{})",
                    loose(&n),
                    loose(stem),
                    escape(version)
                )
            });
            (n, pattern)
        })
        .collect()
}

/// A pattern for a library's name as Debian has it, which writes small
/// letters, "-" for "_", and may leave out a "-" before a number.
fn loose(name: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    for c in name.chars() {
        match c {
            '-' => out += "[-_]",
            c if c.is_ascii_alphabetic() => {
                out += &format!("[{c}{}]", c.to_ascii_uppercase());
            }
            c if c.is_ascii_digit() && before.is_ascii_alphabetic() => {
                out += "-?";
                out.push(c);
            }
            c => out += &escape(&c.to_string()),
        }
        before = c;
    }
    out
}

/// The libraries a 64-bit ELF file names (DT_NEEDED).
fn libraries(b: &[u8]) -> Option<Vec<String>> {
    if !b.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let number = |at: usize, n: usize| {
        let b = b.get(at..at.checked_add(n)?)?;
        Some(b.iter().rev().fold(0, |v, &b| v << 8 | b as usize))
    };
    // The program headers: (type, offset in the file, address, length).
    let (at, size, count) = (number(32, 8)?, number(54, 2)?, number(56, 2)?);
    let mut parts = Vec::new();
    for i in 0..count {
        let h = at.checked_add(i * size)?;
        parts.push((
            number(h, 4)?,
            number(h + 8, 8)?,
            number(h + 16, 8)?,
            number(h + 32, 8)?,
        ));
    }
    let (_, dynamic, _, len) = *parts.iter().find(|p| p.0 == 2)?;
    let entries = (0..len / 16).map_while(|i| {
        let e = dynamic.checked_add(16 * i)?;
        Some((number(e, 8)?, number(e + 8, 8)?)).filter(|e| e.0 != 0)
    });
    let entries: Vec<(usize, usize)> = entries.collect();
    let strings = entries.iter().find(|e| e.0 == 5)?.1;
    let in_part =
        |p: &&(usize, usize, usize, usize)| p.0 == 1 && (p.2..p.2 + p.3).contains(&strings);
    let part = parts.iter().find(in_part)?;
    let strings = strings - part.2 + part.1;
    let name = |at: usize| {
        let s = b.get(strings.checked_add(at)?..)?;
        let s = s.split(|&b| b == 0).next()?;
        Some(String::from_utf8_lossy(s).into_owned())
    };
    Some(
        entries
            .iter()
            .filter(|e| e.0 == 1)
            .filter_map(|e| name(e.1))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_files() {
        let text = "Package: hello\nVersion: 2.10-3\nArchitecture: amd64\nDescription: greets\n more\n\
                    Depends: libc6 (>= 2.34), libgtk-3-0t64 | libgtk-3-0,\n";
        let a = control_file(text);
        assert_eq!(
            (&*a.name, &*a.version, &*a.text),
            ("hello", "2.10-3", "greets")
        );
        assert_eq!(a.needs, ["libc6 (>= 2.34)", "libgtk-3-0t64 | libgtk-3-0"]);
        let i = info(&a, &BTreeSet::from(["gtk3".into()]), 7);
        assert!(i.contains("pkgver = 2.10_3-1\n") && i.contains("depend = gtk3\n"));
        let mut head = vec![0; 96];
        head[10..28].copy_from_slice(b"foo-bar-1.2-3.fc40");
        let a = rpm(&head).unwrap();
        assert_eq!((&*a.name, &*a.version), ("foo-bar", "1.2_3.fc40"));
    }

    /// Debian's names lead to the libraries' (grep has the same patterns
    /// as pacman).
    #[test]
    fn debian_names() {
        for (name, file) in [
            ("libc6 (>= 2.34)", "libc.so.6"),
            ("libgtk-3-0t64 | x", "libgtk-3.so.0"),
            ("libasound2", "libasound.so.2"),
            ("libnss3", "libnss3.so"),
            ("libglib2.0-0", "libglib-2.0.so.0"),
            ("libatk-bridge2.0-0", "libatk-bridge-2.0.so.0"),
            ("libx11-6", "libX11.so.6"),
            ("libxss1", "libXss.so.1"),
            ("libstdc++6", "libstdc++.so.6"),
            ("libgcc-s1", "libgcc_s.so.1"),
            ("libatomic1", "libatomic.so.1"),
        ] {
            let g = guesses(&[name.into()]);
            let pattern = g[0].1.as_ref().unwrap();
            let s = Command::new("grep")
                .args(["-qE", &format!("^{pattern}$")])
                .stdin({
                    let p = std::env::temp_dir().join(format!("segopen-{file}"));
                    fs::write(&p, format!("{file}\n")).unwrap();
                    fs::File::open(p).unwrap()
                })
                .status();
            assert!(s.unwrap().success(), "{name}: {pattern}");
        }
        assert_eq!(guesses(&["xdg-utils".into()]), [("xdg-utils".into(), None)]);
    }

    #[test]
    fn which_packages() {
        let list = "world\0mesa-git\x001-1\0usr/lib/libgbm.so.1\nworld\0mesa\x001-1\0usr/lib/libgbm.so.1\n\
                    world\0nss\x003-1\0usr/lib/libnss3.so\n";
        assert_eq!(
            providers(list),
            BTreeSet::from(["mesa".into(), "nss".into()])
        );
    }

    #[test]
    fn needed_libraries() {
        // This test itself, and pieces of it.
        let b = fs::read("/proc/self/exe").unwrap();
        assert!(libraries(&b).unwrap().iter().any(|l| l == "libc.so.6"));
        for n in (0..b.len().min(20_000)).step_by(97) {
            libraries(&b[..n]);
        }
    }
}
