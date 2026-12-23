//! Brings a system to a signed list: works out what differs, downloads
//! that, and only when all of it is here and checked puts it in place,
//! file by file with rename(2). If the machine stops in the middle, the
//! next start finishes (`segos-update --resume`).

use crate::{Data, Entry, INSTALLED, Kind, MANIFEST, Manifest, PACK, SIGNATURE, hash};
use segsign::ed25519;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, lchown, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The downloads, below the root.
const STAGE: &str = "var/lib/segos/update";
/// In it once everything is downloaded.
const READY: &str = "ready";
/// Unneeded bytes that are cheaper to download than another request.
const GAP: u64 = 256 << 10;
/// The most to ask for at once.
const REQUEST: u64 = 64 << 20;

fn err<T>(what: impl Into<String>) -> io::Result<T> {
    Err(io::Error::other(what.into()))
}

fn at<T>(p: &Path, r: io::Result<T>) -> io::Result<T> {
    r.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))
}

/// Files people change, which an update leaves as they are.
fn settings(path: &str) -> bool {
    ["etc/", "root/", "var/"]
        .iter()
        .any(|d| path.starts_with(d))
}

/// Bytes `from` (to `to`, if given) of `name` at `base`, a URL or a
/// directory. `whole` is the length of all of it, if known.
fn fetch(base: &str, name: &str, range: Option<(u64, u64)>, tmp: &Path) -> io::Result<Vec<u8>> {
    if base.starts_with('/') {
        let path = Path::new(base).join(name);
        let mut f = at(&path, File::open(&path))?;
        let mut out = Vec::new();
        if let Some((from, to)) = range {
            io::Seek::seek(&mut f, io::SeekFrom::Start(from))?;
            f.take(to - from).read_to_end(&mut out)?;
        } else {
            f.read_to_end(&mut out)?;
        }
        return Ok(out);
    }
    if !base.starts_with("https://") {
        return err(format!("{base}: updates come from https:// or a directory"));
    }
    let url = format!("{}/{name}", base.trim_end_matches('/'));
    let mut c = Command::new("curl");
    c.args(["-fsSL", "--proto", "=https", "--retry", "3", "-o"])
        .arg(tmp);
    if let Some((from, to)) = range {
        c.args(["-r", &format!("{from}-{}", to - 1)]);
    }
    let ok = c.arg(&url).status()?.success();
    let data = if ok { fs::read(tmp) } else { Ok(Vec::new()) };
    let _ = fs::remove_file(tmp);
    if !ok {
        return err(format!("cannot download {url}"));
    }
    let mut data = data?;
    if let Some((from, to)) = range
        && data.len() as u64 > to - from
    {
        // A server that does not do parts sent all of it.
        data = data
            .get(from as usize..to as usize)
            .unwrap_or_default()
            .to_vec();
    }
    Ok(data)
}

pub struct Target {
    /// The system's root directory.
    pub root: PathBuf,
    /// The mounted boot partition.
    pub boot: Option<PathBuf>,
}

/// What to do to get from one list to the other.
#[derive(Default)]
struct Plan<'a> {
    dirs: Vec<(&'a str, &'a Entry)>,
    links: Vec<(&'a str, &'a str)>,
    /// Path, contents, owner and mode, and whether the user's own version
    /// stays and this one goes next to it.
    files: Vec<(&'a str, &'a Data, &'a Entry, bool)>,
    boot: Vec<(&'a str, &'a Data)>,
    remove: Vec<&'a str>,
    /// Files of SegOS's where there is a directory now.
    clear: Vec<&'a str>,
    /// Files whose contents are right and whose mode or owner is not.
    modes: Vec<(&'a str, &'a Entry)>,
}

/// Whether the file at `p` holds `d`.
fn holds(p: &Path, d: &Data) -> bool {
    p.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == d.size)
        && fs::read(p).is_ok_and(|b| hash(&b) == d.hash)
}

fn staged(stage: &Path, path: &str) -> PathBuf {
    stage.join(&hash(path.as_bytes())[..40])
}

impl Target {
    pub fn installed(&self) -> io::Result<Manifest> {
        let p = self.root.join(INSTALLED);
        let text = at(&p, fs::read_to_string(&p))?;
        Manifest::parse(&text).ok_or(io::Error::other(format!("{}: damaged", p.display())))
    }

    fn stage(&self) -> PathBuf {
        self.root.join(STAGE)
    }

    /// The list at `base`, if `key` signed it; `dir` is for downloads,
    /// if not the update's own.
    pub fn offered(
        &self,
        base: &str,
        key: &[u8; 32],
        dir: Option<&Path>,
    ) -> io::Result<(Manifest, String)> {
        let stage = dir.map_or_else(|| self.stage(), Path::to_path_buf);
        at(&stage, fs::create_dir_all(&stage))?;
        let tmp = stage.join("download");
        let text = fetch(base, MANIFEST, None, &tmp)?;
        let sig = fetch(base, SIGNATURE, None, &tmp)?;
        let good = <[u8; 64]>::try_from(sig).is_ok_and(|s| ed25519::verify(key, &text, &s));
        if !good {
            return err("the update is not signed with SegOS's key: nothing was changed");
        }
        let text = String::from_utf8(text).map_err(io::Error::other)?;
        match Manifest::parse(&text) {
            Some(m) => Ok((m, text)),
            None => err("this update needs a newer segos-update"),
        }
    }

    fn plan<'a>(&self, old: &'a Manifest, new: &'a Manifest) -> io::Result<Plan<'a>> {
        let mut plan = Plan::default();
        for (path, e) in &new.root {
            let p = self.root.join(path);
            let was = old.root.get(path);
            let now = p.symlink_metadata().ok();
            // Something of another kind: only what SegOS put there goes.
            let dir_now = now.as_ref().is_some_and(|m| m.is_dir());
            if now.is_some() && dir_now != (e.kind == Kind::Dir) {
                let through = e.kind == Kind::Dir && p.is_dir();
                if through {
                    continue;
                }
                if e.kind == Kind::Dir && was.is_some_and(|w| w.kind != Kind::Dir) {
                    plan.clear.push(path);
                    plan.dirs.push((path, e));
                    continue;
                }
                return err(format!("{}: something else is in the way", p.display()));
            }
            match &e.kind {
                Kind::Dir => {
                    if now.is_none() {
                        plan.dirs.push((path, e));
                    }
                }
                Kind::Link(to) => {
                    let same = fs::read_link(&p).is_ok_and(|l| l == Path::new(to));
                    let theirs = settings(path) && was.is_some_and(|w| w == e);
                    if !same && !theirs {
                        plan.links.push((path, to));
                    }
                }
                Kind::File(d) => {
                    let before = match was.map(|w| &w.kind) {
                        Some(Kind::File(b)) => Some(b),
                        _ => None,
                    };
                    let unchanged = before.is_some_and(|b| b.hash == d.hash);
                    if settings(path) {
                        // Changed or deleted here: it stays that way.
                        if unchanged || holds(&p, d) {
                            continue;
                        }
                        let theirs = match (&now, before) {
                            (None, Some(_)) => continue,
                            (Some(_), Some(b)) => !holds(&p, b),
                            (Some(_), None) => true,
                            (None, None) => false,
                        };
                        plan.files.push((path, d, e, theirs));
                        continue;
                    }
                    let right = match &now {
                        // Not read again: that takes a while for 1 GB.
                        Some(m) if unchanged => m.is_file() && m.len() == d.size,
                        Some(_) => holds(&p, d),
                        None => false,
                    };
                    if !right {
                        plan.files.push((path, d, e, false));
                    } else if now.is_some_and(|m| {
                        (m.mode() & 0o7777, m.uid(), m.gid()) != (e.mode, e.uid, e.gid)
                    }) {
                        plan.modes.push((path, e));
                    }
                }
            }
        }
        // Children before their directories.
        for (path, e) in old.root.iter().rev() {
            if new.root.contains_key(path) {
                continue;
            }
            let p = self.root.join(path);
            let ours = match &e.kind {
                Kind::File(d) if settings(path) => holds(&p, d),
                _ => p.symlink_metadata().is_ok(),
            };
            if ours {
                plan.remove.push(path);
            }
        }
        if let Some(boot) = &self.boot {
            for (path, d) in &new.boot {
                if !holds(&boot.join(path), d) {
                    plan.boot.push((path, d));
                }
            }
        }
        Ok(plan)
    }

    /// Downloads what `new` needs; nothing outside the stage changes.
    pub fn download(&self, base: &str, new: &Manifest, text: &str) -> io::Result<()> {
        let old = self.installed()?;
        let plan = self.plan(&old, new)?;
        let stage = self.stage();
        let tmp = stage.join("download");
        let mut want: Vec<(&Data, PathBuf)> = Vec::new();
        for (path, d, ..) in &plan.files {
            want.push((d, staged(&stage, path)));
        }
        for (path, d) in &plan.boot {
            want.push((d, staged(&stage, &format!("boot:{path}"))));
        }
        // What an earlier try downloaded.
        want.retain(|(d, to)| !holds(to, d));
        want.sort_by_key(|(d, _)| d.at);
        let total: u64 = want.iter().map(|(d, _)| d.len).sum();
        println!(
            "{} of {} files are new: {:.1} MB to download",
            want.len(),
            new.root.len() + new.boot.len(),
            total as f64 / 1e6
        );
        let mut done = 0;
        let mut i = 0;
        while i < want.len() {
            let from = want[i].0.at;
            let mut to = from + want[i].0.len;
            let mut j = i + 1;
            while let Some((d, _)) = want.get(j) {
                let end = to.max(d.at + d.len);
                if d.at > to + GAP || end - from > REQUEST {
                    break;
                }
                to = end;
                j += 1;
            }
            let part = if to > from {
                fetch(base, PACK, Some((from, to)), &tmp)?
            } else {
                Vec::new()
            };
            for (d, path) in &want[i..j] {
                let start = (d.at - from) as usize;
                let z = part.get(start..start + d.len as usize);
                let data = z.and_then(|z| match d.len == d.size {
                    true => Some(z.to_vec()),
                    false => crate::inflate::inflate(z, d.size as usize),
                });
                let Some(data) = data.filter(|b| hash(b) == d.hash) else {
                    return err("the download is damaged: nothing was changed; try again");
                };
                at(path, fs::write(path, data))?;
                done += d.len;
            }
            println!("{:3} %", (done * 100).checked_div(total).unwrap_or(100));
            i = j;
        }
        let list = stage.join("manifest");
        at(&list, fs::write(&list, text))?;
        sync();
        fs::write(stage.join(READY), "")?;
        sync();
        Ok(())
    }

    /// Whether a finished download waits to be put in place.
    pub fn ready(&self) -> bool {
        self.stage().join(READY).exists()
    }

    /// Writes the boot files next to the ones they replace: (where it is,
    /// where it goes).
    fn write_boot(&self, plan: &Plan) -> io::Result<Vec<(PathBuf, PathBuf)>> {
        let Some(boot) = &self.boot else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for (path, d) in &plan.boot {
            let data = fs::read(staged(&self.stage(), &format!("boot:{path}")))?;
            let p = boot.join(path);
            let tmp = p.with_extension("new");
            if let Some(dir) = p.parent() {
                at(dir, fs::create_dir_all(dir))?;
            }
            let written =
                File::create(&tmp).and_then(|mut f| f.write_all(&data).and_then(|_| f.sync_all()));
            out.push((tmp.clone(), p));
            if written.is_err() || !holds(&tmp, d) {
                for (tmp, _) in out {
                    let _ = fs::remove_file(tmp);
                }
                at(&tmp, written)?;
                return err(format!("{}: did not arrive on the disk", tmp.display()));
            }
        }
        Ok(out)
    }

    /// Puts it in place. Doing it again after an interruption goes on.
    pub fn install(&self) -> io::Result<u64> {
        let stage = self.stage();
        let list = stage.join("manifest");
        let text = at(&list, fs::read_to_string(&list))?;
        let new = Manifest::parse(&text).ok_or(io::Error::other("the list is damaged"))?;
        let old = self.installed()?;
        let plan = self.plan(&old, &new)?;
        // The new kernel next to the old one: if there is no room for it,
        // nothing else has changed.
        let boot = self.write_boot(&plan)?;
        for path in &plan.clear {
            let p = self.root.join(path);
            at(&p, fs::remove_file(&p))?;
        }
        for (path, e) in &plan.dirs {
            let p = self.root.join(path);
            at(&p, fs::create_dir_all(&p))?;
            at(&p, own(&p, e))?;
        }
        for (path, d, e, theirs) in &plan.files {
            let from = staged(&stage, path);
            let to = match theirs {
                true => self.root.join(format!("{path}.new")),
                false => self.root.join(path),
            };
            if !from.exists() {
                // Put in place before an interruption, for `.new` files.
                if holds(&to, d) {
                    continue;
                }
                return err(format!("{}: missing from the download", to.display()));
            }
            at(&from, own(&from, e))?;
            at(&to, fs::rename(&from, &to))?;
            if *theirs {
                println!("/{path} was changed here: the new one is /{path}.new");
            }
        }
        for (path, to) in &plan.links {
            let p = self.root.join(path);
            let tmp = stage.join("link");
            let _ = fs::remove_file(&tmp);
            at(&p, symlink(to, &tmp).and_then(|_| fs::rename(&tmp, &p)))?;
        }
        for (path, e) in &plan.modes {
            let p = self.root.join(path);
            at(&p, own(&p, e))?;
        }
        for path in &plan.remove {
            let p = self.root.join(path);
            // A directory with something of the user's in it stays.
            let _ = match p.symlink_metadata() {
                Ok(m) if m.is_dir() => fs::remove_dir(&p),
                _ => fs::remove_file(&p),
            };
        }
        sync();
        // Last, the kernel, which the new system goes with.
        for (tmp, p) in boot {
            at(&p, fs::rename(&tmp, &p))?;
        }
        sync();
        let list = self.root.join(INSTALLED);
        let tmp = list.with_extension("new");
        at(&tmp, fs::write(&tmp, &text))?;
        sync();
        at(&list, fs::rename(&tmp, &list))?;
        at(&stage, fs::remove_dir_all(&stage))?;
        sync();
        Ok(new.version)
    }
}

/// The owner first: changing it clears the set-user-ID bit.
fn own(p: &Path, e: &Entry) -> io::Result<()> {
    lchown(p, Some(e.uid), Some(e.gid))?;
    fs::set_permissions(p, Permissions::from_mode(e.mode))
}

fn sync() {
    unsafe extern "C" {
        fn sync();
    }
    unsafe { sync() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn put(dir: &Path, path: &str, text: &str) {
        let p = dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    /// A release of `tree` in `out`.
    fn release(tree: &Path, out: &Path, version: u64, kernel: &str, key: &[u8; 32]) {
        fs::create_dir_all(out).unwrap();
        let mut f = File::create(out.join(PACK)).unwrap();
        let boot = [("boot/segkernel", kernel.as_bytes().to_vec())];
        let mut m = pack::make(tree, &boot, version, Some((&mut f, "-9"))).unwrap();
        // Tests may run as a normal user.
        let me = fs::metadata(tree).unwrap();
        for e in m.root.values_mut() {
            (e.uid, e.gid) = (me.uid(), me.gid());
        }
        let text = m.text();
        assert_eq!(Manifest::parse(&text).unwrap(), m);
        fs::write(out.join(SIGNATURE), ed25519::sign(key, text.as_bytes())).unwrap();
        fs::write(out.join(MANIFEST), text).unwrap();
    }

    #[test]
    fn updates_a_tree() {
        let tmp = Tmp(std::env::temp_dir().join(format!("segupdate-{}", std::process::id())));
        let dir = &tmp.0;
        let _ = fs::remove_dir_all(dir);
        let (tree, out, root) = (dir.join("tree"), dir.join("out"), dir.join("root"));
        let secret = [5; 32];
        let key = ed25519::public(&secret);
        for (p, t) in [
            ("usr/bin/a", "old a"),
            ("usr/bin/gone", "x"),
            ("usr/bin/turns", "x"),
            ("usr/lib/dir/gone", "x"),
            ("etc/plain", "1"),
            ("etc/mine", "1"),
            ("etc/deleted", "1"),
            ("etc/same", "1"),
        ] {
            put(&tree, p, t);
        }
        symlink("a", tree.join("usr/bin/l")).unwrap();
        release(&tree, &out, 1, "kernel 1", &secret);
        // Installed, then used.
        assert!(
            Command::new("cp")
                .arg("-a")
                .args([&tree, &root])
                .status()
                .unwrap()
                .success()
        );
        let list = fs::read_to_string(out.join(MANIFEST)).unwrap();
        put(&root, INSTALLED, &list);
        put(&root, "etc/mine", "mine");
        put(&root, "etc/same", "mine too");
        put(&root, "home/user/file", "precious");
        fs::remove_file(root.join("etc/deleted")).unwrap();
        // The next release.
        put(&tree, "usr/bin/a", &"new a ".repeat(1000));
        fs::set_permissions(tree.join("usr/bin/a"), Permissions::from_mode(0o4755)).unwrap();
        put(&tree, "etc/plain", "2");
        put(&tree, "etc/mine", "2");
        put(&tree, "etc/deleted", "2");
        put(&tree, "usr/share/new/file", "");
        fs::remove_file(tree.join("usr/bin/gone")).unwrap();
        fs::remove_file(tree.join("usr/bin/turns")).unwrap();
        put(&tree, "usr/bin/turns/into", "a directory");
        fs::remove_dir_all(tree.join("usr/lib")).unwrap();
        fs::remove_file(tree.join("usr/bin/l")).unwrap();
        symlink("../share", tree.join("usr/bin/l")).unwrap();
        release(&tree, &out, 2, "kernel 2", &secret);

        let boot = dir.join("boot");
        put(&boot, "boot/segkernel", "kernel 1");
        let t = Target {
            root: root.clone(),
            boot: Some(boot.clone()),
        };
        let base = out.to_str().unwrap();
        assert!(t.offered(base, &ed25519::public(&[6; 32]), None).is_err());
        let (m, text) = t.offered(base, &key, None).unwrap();
        // A damaged pack changes nothing.
        let good = fs::read(out.join(PACK)).unwrap();
        fs::write(out.join(PACK), vec![0; good.len()]).unwrap();
        assert!(t.download(base, &m, &text).is_err());
        assert!(!t.ready());
        fs::write(out.join(PACK), good).unwrap();
        t.download(base, &m, &text).unwrap();
        assert!(t.ready());
        let read = |p: &str| fs::read_to_string(root.join(p)).unwrap_or("(none)".into());
        assert_eq!(read("usr/bin/a"), "old a");
        // Interrupted after one file: the rest follows.
        let one = staged(&t.stage(), "etc/plain");
        fs::rename(one, root.join("etc/plain")).unwrap();
        assert_eq!(t.install().unwrap(), 2);
        assert!(!t.ready());
        assert_eq!(read("usr/bin/a"), "new a ".repeat(1000));
        let mode = fs::metadata(root.join("usr/bin/a")).unwrap().mode();
        assert_eq!(mode & 0o7777, 0o4755);
        for (p, want) in [
            ("usr/bin/gone", "(none)"),
            ("usr/bin/turns/into", "a directory"),
            ("usr/lib/dir/gone", "(none)"),
            ("usr/share/new/file", ""),
            ("etc/plain", "2"),
            ("etc/mine", "mine"),
            ("etc/mine.new", "2"),
            ("etc/same", "mine too"),
            ("etc/same.new", "(none)"),
            ("etc/deleted", "(none)"),
            ("home/user/file", "precious"),
        ] {
            assert_eq!(read(p), want, "{p}");
        }
        assert!(!root.join("usr/lib").exists());
        let link = fs::read_link(root.join("usr/bin/l")).unwrap();
        assert_eq!(link, Path::new("../share"));
        let kernel = fs::read_to_string(boot.join("boot/segkernel")).unwrap();
        assert_eq!(kernel, "kernel 2");
        assert_eq!(t.installed().unwrap().version, 2);
    }
}
