//! SegOS's updates.
//!
//! A release is three files on a web server: `segos.manifest`, the list of
//! every file of the system with its SHA-512; `segos.manifest.sig`, an
//! Ed25519 signature of it; and `segos.pack`, the files one after another,
//! each compressed by itself. An installed system keeps the list it was
//! installed from, so it knows which files changed, and asks the server
//! for only those parts of the pack.

pub mod apply;
pub mod ed25519;
pub mod inflate;
pub mod pack;

use std::collections::BTreeMap;

pub const MANIFEST: &str = "segos.manifest";
pub const SIGNATURE: &str = "segos.manifest.sig";
pub const PACK: &str = "segos.pack";
/// Where an installed system keeps its list.
pub const INSTALLED: &str = "var/lib/segos/manifest";
/// The public key updates must be signed with, in hexadecimal.
pub const KEY: &str = "etc/segos/update.pub";
/// The address updates come from.
pub const URL: &str = "etc/segos/update.url";

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Dir,
    /// Its target.
    Link(String),
    File(Data),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Data {
    pub size: u64,
    pub hash: String,
    /// Where it is in the pack, and how long there; as long as `size`
    /// means not compressed.
    pub at: u64,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub kind: Kind,
}

#[derive(Default, Debug, PartialEq)]
pub struct Manifest {
    pub version: u64,
    pub pack_len: u64,
    /// By path, without the leading slash.
    pub root: BTreeMap<String, Entry>,
    /// The boot partition's files.
    pub boot: BTreeMap<String, Data>,
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| (b as char).to_digit(16);
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.as_bytes()
        .chunks(2)
        .map(|c| Some((digit(c[0])? * 16 + digit(c[1])?) as u8))
        .collect()
}

pub fn hash(data: &[u8]) -> String {
    to_hex(&segauth::sha512::sha512(data))
}

/// Whether `p` stays below the directory it is joined to.
fn good_path(p: &str) -> bool {
    !p.is_empty()
        && !p.contains(['\n', '\t', '\0'])
        && p.split('/').all(|c| !matches!(c, "" | "." | ".."))
}

impl Manifest {
    pub fn text(&self) -> String {
        let mut s = format!(
            "segos-update 1\nversion {}\npack {}\n",
            self.version, self.pack_len
        );
        let data = |d: &Data| format!("{} {} {} {}", d.size, d.hash, d.at, d.len);
        for (p, e) in &self.root {
            let who = format!("{:o} {} {}", e.mode, e.uid, e.gid);
            s += &match &e.kind {
                Kind::Dir => format!("dir {who}\t{p}\n"),
                Kind::Link(to) => format!("link {who}\t{p}\t{to}\n"),
                Kind::File(d) => format!("file {who} {}\t{p}\n", data(d)),
            };
        }
        for (p, d) in &self.boot {
            s += &format!("boot {}\t{p}\n", data(d));
        }
        s
    }

    pub fn parse(text: &str) -> Option<Manifest> {
        let mut m = Manifest::default();
        let mut lines = text.lines();
        if lines.next()? != "segos-update 1" {
            return None;
        }
        m.version = lines.next()?.strip_prefix("version ")?.parse().ok()?;
        m.pack_len = lines.next()?.strip_prefix("pack ")?.parse().ok()?;
        for line in lines {
            let mut parts = line.split('\t');
            let words: Vec<&str> = parts.next()?.split(' ').collect();
            let path = parts.next().filter(|p| good_path(p))?.to_string();
            let data = |w: &[&str]| {
                let [size, hash, at, len] = w else {
                    return None;
                };
                let d = Data {
                    size: size.parse().ok()?,
                    hash: hash.to_string(),
                    at: at.parse().ok()?,
                    len: len.parse().ok()?,
                };
                let end = d.at.checked_add(d.len)?;
                (d.hash.len() == 128 && end <= m.pack_len).then_some(d)
            };
            if words[0] == "boot" {
                m.boot.insert(path, data(&words[1..])?);
                continue;
            }
            let [kind, mode, uid, gid, rest @ ..] = &words[..] else {
                return None;
            };
            let kind = match *kind {
                "dir" => Kind::Dir,
                "link" => Kind::Link(parts.next()?.into()),
                "file" => Kind::File(data(rest)?),
                _ => return None,
            };
            let e = Entry {
                mode: u32::from_str_radix(mode, 8).ok()? & 0o7777,
                uid: uid.parse().ok()?,
                gid: gid.parse().ok()?,
                kind,
            };
            m.root.insert(path, e);
        }
        Some(m)
    }
}
