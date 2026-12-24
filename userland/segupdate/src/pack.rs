//! Makes the list and the pack of a system tree, on the build machine.

use crate::{Data, Entry, Kind, Manifest, hash, inflate};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// What a running system makes for itself, or is made of test keys.
fn skipped(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    matches!(first, "dev" | "proc" | "sys" | "run" | "tmp" | "home") && path.contains('/')
        || path == "root/.ssh"
        // pacman's: `pacman -Syu` updates it.
        || first == "artix"
        || path == "etc/segos-test"
        || path == crate::INSTALLED
}

pub fn gzip(data: &[u8], level: &str) -> io::Result<Vec<u8>> {
    let mut c = Command::new("gzip")
        .args(["-nc", level])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = Vec::new();
    let (mut i, mut o) = (c.stdin.take().unwrap(), c.stdout.take().unwrap());
    std::thread::scope(|s| {
        s.spawn(move || i.write_all(data));
        o.read_to_end(&mut out)
    })?;
    match c.wait()?.success() {
        true => Ok(out),
        false => Err(io::Error::other("gzip failed")),
    }
}

/// `data` as it goes into the pack.
fn squeeze(data: &[u8], level: &str) -> io::Result<Vec<u8>> {
    let z = gzip(data, level)?;
    let z = inflate::in_gzip(&z).ok_or(io::Error::other("not gzip's output"))?;
    Ok(if z.len() < data.len() { z } else { data }.to_vec())
}

/// The list of `tree` (everything root's) and of the boot files, and, if
/// there is a `pack`, their contents in it, compressed as hard as gzip's
/// option in it says.
pub fn make(
    tree: &Path,
    boot: &[(impl AsRef<str> + Sync, Vec<u8>)],
    version: u64,
    mut pack: Option<(&mut dyn Write, &str)>,
) -> io::Result<Manifest> {
    let mut m = Manifest {
        version,
        ..Default::default()
    };
    let mut files = Vec::new();
    walk(tree, "", &mut m, &mut files)?;
    let sources: Vec<(String, bool)> = files
        .into_iter()
        .map(|p| (p, false))
        .chain(boot.iter().map(|(p, _)| (p.as_ref().to_string(), true)))
        .collect();
    let read = |(p, is_boot): &(String, bool)| match is_boot {
        false => std::fs::read(tree.join(p)),
        true => Ok(boot
            .iter()
            .find(|(b, _)| b.as_ref() == p)
            .unwrap()
            .1
            .clone()),
    };
    let level = pack.as_ref().map(|p| p.1);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut at = 0;
    for some in sources.chunks(workers * 8) {
        // In order, whoever is done first.
        let mut done: Vec<io::Result<(u64, String, Vec<u8>)>> = Vec::new();
        std::thread::scope(|s| {
            let part = some.len().div_ceil(workers);
            let threads: Vec<_> = some
                .chunks(part)
                .map(|c| {
                    s.spawn(move || {
                        let one = |src| {
                            let data = read(src)?;
                            let z = match level {
                                Some(l) => squeeze(&data, l)?,
                                None => Vec::new(),
                            };
                            Ok((data.len() as u64, hash(&data), z))
                        };
                        c.iter().map(one).collect::<Vec<_>>()
                    })
                })
                .collect();
            for t in threads {
                done.extend(t.join().expect("a packing thread"));
            }
        });
        for ((path, is_boot), r) in some.iter().zip(done) {
            let (size, hash, z) = r?;
            let len = z.len() as u64;
            if let Some((w, _)) = &mut pack {
                w.write_all(&z)?;
            }
            let d = Data {
                size,
                hash,
                at,
                len,
            };
            at += len;
            if *is_boot {
                m.boot.insert(path.clone(), d);
            } else if let Some(e) = m.root.get_mut(path) {
                e.kind = Kind::File(d);
            }
        }
    }
    m.pack_len = at;
    Ok(m)
}

fn walk(dir: &Path, at: &str, m: &mut Manifest, files: &mut Vec<String>) -> io::Result<()> {
    let mut names: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name();
        let name = name
            .to_str()
            .ok_or(io::Error::other(format!("{name:?}: not UTF-8")))?;
        let path = format!("{at}{name}");
        if skipped(&path) {
            continue;
        }
        if !crate::good_path(&path) {
            return Err(io::Error::other(format!("{path:?}: a name with a newline")));
        }
        let meta = e.path().symlink_metadata()?;
        let kind = if meta.is_dir() {
            Kind::Dir
        } else if meta.is_symlink() {
            let to = std::fs::read_link(e.path())?;
            Kind::Link(to.to_string_lossy().into_owned())
        } else if meta.is_file() {
            files.push(path.clone());
            // Filled in when it is read.
            Kind::Link(String::new())
        } else {
            continue;
        };
        let is_dir = kind == Kind::Dir;
        let entry = Entry {
            mode: meta.permissions().mode() & 0o7777,
            uid: 0,
            gid: 0,
            kind,
        };
        m.root.insert(path.clone(), entry);
        if is_dir {
            walk(&e.path(), &format!("{path}/"), m, files)?;
        }
    }
    Ok(())
}
