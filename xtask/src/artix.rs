//! `/artix` on the disc: Artix Linux's pacman and what it needs, so that
//! `pacman -S` works in SegOS's Terminal (userland/segauth/src/artix.rs is
//! the other half).
//!
//! The packages come once from an Artix mirror into `target/cache/artix`.
//! pacman itself, out of them, installs them into an empty directory and
//! checks each one's signature by Artix's packagers, whose master keys are
//! known by their fingerprints here. That takes root (`chroot`): run by
//! somebody else, it is asked of `sudo`.
//!
//! `SEGOS_NO_ARTIX=1` leaves it off.

use crate::arch::{Desc, dep_name, extract, fetch, first, have, owners, read_db, run, sha256};
use crate::root;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Two of Artix's own list. The second is asked for what the first does
/// not give.
const MIRRORS: [&str; 2] = [
    "https://mirrors.dotsrc.org/artix-linux/repos",
    "https://mirror1.artixlinux.org/repos",
];
const REPOS: [&str; 4] = ["system", "world", "galaxy", "lib32"];
/// The fingerprints of Artix's master keys: `artix-trusted` in
/// artix-keyring. When Artix changes them the build stops here, for
/// somebody to look at the new ones.
const MASTER_KEYS_SHA256: &str = "26e54d22b151d9bf1ee283f8255fc693414a656834ff00e3228599c17c7fba8f";
/// What is on the disc.
pub const BASE: &[&str] = &[
    "pacman",
    // pacman needs it, and does not say so.
    "libseccomp",
    "artix-keyring",
    "artix-mirrorlist",
    "filesystem",
    "bash",
    "coreutils",
    "findutils",
    "gawk",
    "grep",
    "sed",
    "shadow",
    // Many packages' scripts call it (Steam's, dpkg, makepkg).
    "tar",
    "gzip",
    "esysusers",
    "etmpfiles",
];
/// What the tests install.
pub const EXTRA: &[&str] = &["htop", "tree", "lib32-glibc"];

pub fn cache() -> PathBuf {
    root().join("target/cache/artix")
}

/// The mirror on this machine.
pub fn repo() -> PathBuf {
    cache().join("repo")
}

fn get(file: &str) -> Result<PathBuf, String> {
    let to = repo().join(file);
    let mirror = std::env::var("SEGOS_ARTIX_MIRROR").ok();
    let all = mirror.as_deref().into_iter().chain(MIRRORS);
    let mut last = String::new();
    // Each has its own version of a file that changes: a package that one
    // no longer has, the other may.
    for m in all {
        match fetch(&format!("{m}/{file}"), &to) {
            Ok(()) => return Ok(to),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub type Packages = BTreeMap<String, (&'static str, Desc)>;

/// What there is in the repositories; of two with one name, the first's.
pub fn packages() -> Result<Packages, String> {
    let mut packages = BTreeMap::new();
    for r in REPOS {
        let db = get(&format!("{r}/os/x86_64/{r}.db"))?;
        for (name, d) in read_db(&db)? {
            packages.entry(name).or_insert((r, d));
        }
    }
    Ok(packages)
}

/// Has `all` done with the lists of packages as they are here; if that
/// fails, once more with the newest ones. The mirrors keep only each
/// package's newest version: with an old list, one that was never fetched
/// may be gone.
pub fn with_lists<T>(all: impl Fn(Packages) -> Result<T, String>) -> Result<T, String> {
    let e = match all(packages()?) {
        Ok(done) => return Ok(done),
        Err(e) => e,
    };
    println!("xtask: {e}: with the newest lists of packages");
    for r in REPOS {
        let _ = std::fs::remove_file(repo().join(format!("{r}/os/x86_64/{r}.db")));
    }
    all(packages()?)
}

/// `want` and all that it depends on, as files in the repositories.
pub fn with_dependencies(
    packages: &Packages,
    want: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    let place = |r: &str| REPOS.iter().position(|x| *x == r);
    let mut provided: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (name, (_, d)) in packages {
        for p in d.get("PROVIDES").into_iter().flatten() {
            provided.entry(dep_name(p)).or_default().push((name, p));
        }
    }
    for v in provided.values_mut() {
        v.sort_by_key(|(name, _)| place(packages[*name].0));
    }
    let mut out = BTreeMap::new();
    let mut todo: Vec<&str> = want.to_vec();
    let mut seen = BTreeSet::new();
    while let Some(dep) = todo.pop() {
        if !seen.insert(dep) {
            continue;
        }
        let mut name = dep_name(dep);
        if !packages.contains_key(name) {
            // One that is wanted anyway; else as pacman: the first that
            // has it in this version (`libz.so=1-64`, not `1-32`), without
            // a person to ask.
            let all = provided.get(name).map_or(&[][..], |v| v);
            let right = |p: &&(&str, &str)| !dep.contains(".so=") || p.1 == dep;
            name = all
                .iter()
                .find(|p| right(p) && want.contains(&p.0))
                .or_else(|| all.iter().find(right))
                .or(all.first())
                .ok_or_else(|| format!("Artix has no package {name}"))?
                .0;
        }
        let (r, d) = &packages[name];
        let file = format!("{r}/os/x86_64/{}", first(d, "FILENAME"));
        if out.insert(name.to_string(), file).is_none() {
            todo.extend(d.get("DEPENDS").into_iter().flatten().map(String::as_str));
        }
    }
    Ok(out)
}

/// Fetches packages and their signatures.
pub fn download(files: &BTreeMap<String, String>) -> Result<(), String> {
    println!("xtask: Artix: {} packages", files.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let list: Vec<&String> = files.values().collect();
    std::thread::scope(|s| {
        let one = || {
            while let Some(f) = list.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                get(f)?;
                get(&format!("{f}.sig"))?;
            }
            Ok::<(), String>(())
        };
        let threads: Vec<_> = (0..4).map(|_| s.spawn(one)).collect();
        threads.into_iter().try_for_each(|t| t.join().unwrap())
    })
}

/// A pacman to install packages with, in `work`/boot: the packages it
/// takes, unpacked by hand.
pub fn unpack(base: &BTreeMap<String, String>, work: &Path) -> Result<(), String> {
    as_root(&["rm", "-rf", "--one-file-system"], &[work])?;
    let boot = work.join("boot");
    std::fs::create_dir_all(&boot).map_err(|e| e.to_string())?;
    for f in base.values() {
        run(Command::new("tar")
            .args(["--zstd", "--warning=no-unknown-keyword", "-xf"])
            .arg(repo().join(f))
            .arg("-C")
            .arg(&boot)
            .args([
                "--exclude=.PKGINFO",
                "--exclude=.MTREE",
                "--exclude=.INSTALL",
            ])
            .args(["--exclude=.BUILDINFO"]))?;
    }
    let trusted = boot.join("usr/share/pacman/keyrings/artix-trusted");
    if sha256(&trusted).as_deref() != Some(MASTER_KEYS_SHA256) {
        return Err(format!(
            "Artix's master keys have changed: look at {} and put its SHA-256 into xtask/src/artix.rs",
            trusted.display()
        ));
    }
    Ok(())
}

/// Makes `target/cache/artix/artix.tar.zst`, unless it is there.
fn tarball() -> Result<PathBuf, String> {
    let out = cache().join("artix.tar.zst");
    if out.exists() {
        return Ok(out);
    }
    let base = with_lists(|packages| {
        let all: Vec<&str> = BASE.iter().chain(EXTRA).copied().collect();
        download(&with_dependencies(&packages, &all)?)?;
        with_dependencies(&packages, BASE)
    })?;
    let work = root().join("target/artix-build");
    unpack(&base, &work)?;
    let script = root().join("xtask/src/artix.sh");
    let unshare = [
        "unshare",
        "--mount",
        "--pid",
        "--fork",
        "--kill-child",
        "sh",
    ];
    let log = {
        let names: Vec<&Path> = BASE.iter().map(Path::new).collect();
        let repo = repo();
        as_root(
            &unshare,
            &[&[&*script, &*work, &*repo], &names[..]].concat(),
        )?
    };
    let _ = std::fs::write(cache().join("build.log"), log);
    let part = out.with_extension("part");
    let _ = std::fs::remove_file(&part);
    as_root(
        &["tar", "--numeric-owner", "--sort=name", "--zstd", "-cf"],
        &[&part, Path::new("-C"), &work.join("boot"), Path::new("new")],
    )?;
    as_root(&["chmod", "0644"], &[&part])?;
    as_root(&["rm", "-rf", "--one-file-system"], &[&work])?;
    std::fs::rename(&part, &out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn is_root() -> Result<bool, String> {
    Ok(run(Command::new("id").arg("-u"))?.trim() == "0")
}

/// Runs a command as root, with `sudo` (which must not ask) if need be.
pub fn as_root(command: &[&str], paths: &[&Path]) -> Result<String, String> {
    let mut c = if is_root()? {
        Command::new(command[0])
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(command[0]);
        c
    };
    run(c.args(&command[1..]).args(paths)).map_err(|e| {
        format!("building with pacman takes root (SEGOS_NO_ARTIX=1 leaves /artix off): {e}")
    })
}

/// Puts `/artix` into the root file system's `tree`.
pub fn add(tree: &Path) -> Result<(), String> {
    if std::env::var_os("SEGOS_NO_ARTIX").is_some() {
        return Ok(());
    }
    for tool in ["curl", "tar", "zstd", "sha256sum", "unshare"] {
        if !have(tool) {
            return Err(format!("no {tool} here to make /artix with"));
        }
    }
    let tarball = tarball()?;
    let dest = tree.join("artix");
    extract(&tarball, &dest)?;
    // For the build: everything readable and writable for who builds.
    run(Command::new("chmod").args(["-R", "u+rwX"]).arg(&dest))?;
    Ok(())
}

/// What debugfs has to put right in an image made of `tree`: the owners
/// and modes of `/artix`.
pub fn owners_script(tree: &Path) -> Result<String, String> {
    let mut script = String::new();
    if !tree.join("artix").exists() {
        return Ok(script);
    }
    for e in owners(&cache().join("artix.tar.zst"), "new")? {
        let path = format!("/artix{}", e.path.trim_end_matches('/'));
        script.push_str(&format!("sif \"{path}\" uid {}\n", e.uid));
        script.push_str(&format!("sif \"{path}\" gid {}\n", e.gid));
        if e.mode & 0o170000 != 0o120000 {
            script.push_str(&format!("sif \"{path}\" mode 0{:o}\n", e.mode));
        }
    }
    Ok(script)
}

/// Serves the mirror to the test's machines, as
/// `https://segos-host:18443/artix/$repo/os/$arch`.
pub fn serve(www: &Path) -> Result<(), String> {
    let link = www.join("artix");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(repo(), &link).map_err(|e| e.to_string())
}
