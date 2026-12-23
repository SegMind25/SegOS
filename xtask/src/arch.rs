//! Arch Linux on SegOS: pacman, makepkg and yay (Phase 8).
//!
//! `target/arch.img` is a second disk (raw ext4, no partition table) with
//! Arch's official bootstrap root, pinned and checked against its SHA-256.
//! The shell session mounts it, `chroot`s into it and uses it as an Arch
//! user would: `pacman-key --init` and `--populate`, `pacman -Syu
//! base-devel git` from a mirror on the build machine, a user with sudo,
//! `makepkg -si` of `yay-bin` cloned from an AUR on the build machine,
//! then `yay -S` of a package built from source there.
//!
//! Nothing in the guest reaches the internet. [`prepare`] downloads, once,
//! into `target/cache/arch`: the bootstrap tarball, the `core` and `extra`
//! databases of an Arch mirror, and the packages a `pacman -Syu base-devel
//! git` needs that the bootstrap lacks or has older (found by reading the
//! databases' dependencies). The HTTPS test server (`nettest.rs`) serves
//! them as `https://segos-host:18443/arch/$repo/os/$arch`, the databases
//! unchanged, so pacman checks the packages' signatures against
//! archlinux-keyring as it would against any mirror. The AUR is files:
//! git repositories served the "dumb" way, and the RPC's answer for its
//! two packages, `yay-bin` (yay 13.1.0, built here with Go from the module
//! proxy: it loads libalpm at run time, so no Arch headers are needed) and
//! `segos-hello` (a C program `makepkg` compiles with gcc).
//!
//! Without the network or the tools (curl, tar with zstd, mke2fs, debugfs,
//! git; Go 1.26 or a Go that can fetch it for yay), or with
//! `SEGOS_NO_ARCH=1`, there is no Arch disk and the session skips its
//! steps (and the yay steps without Go).

use crate::root;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const BOOTSTRAP: &str = "2026.12.01";
const BOOTSTRAP_SHA256: &str = "9aae9261f3cbbbec396f73ca0173834f0f451e33679ad753f1a80a0dec7eeb0c";
const DEFAULT_MIRROR: &str = "https://geo.mirror.pkgbuild.com";
/// Asked for what that does not give.
const SECOND_MIRROR: &str = "https://mirrors.dotsrc.org/archlinux";
/// What the session installs with pacman.
const INSTALL: &[&str] = &["base-devel", "git"];
pub const YAY_VERSION: &str = "13.1.0";
/// The Go toolchain yay's go.mod asks for (fetched by `go` if older).
const GO_TOOLCHAIN: &str = "go1.26.0";
/// Where the chroot is mounted in the guest.
pub const MOUNT: &str = "/mnt/arch";

fn cache() -> PathBuf {
    root().join("target/cache/arch")
}

pub fn have(cmd: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {cmd}")])
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run {:?}: {e}", cmd.get_program()))?;
    if !out.status.success() {
        return Err(format!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn sha256(file: &Path) -> Option<String> {
    let out = Command::new("sha256sum").arg(file).output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string()
    })
}

/// Downloads `url` to `to` (through a temporary name) unless it is there.
pub fn fetch(url: &str, to: &Path) -> Result<(), String> {
    if to.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
    let part = to.with_extension("part");
    let get = |url: &str| {
        Command::new("curl")
            .args(["-fsSL", "--retry", "4", "--retry-all-errors", "-o"])
            .arg(&part)
            .arg(url)
            .status()
            .is_ok_and(|s| s.success())
    };
    let second = url
        .strip_prefix(DEFAULT_MIRROR)
        .map(|path| format!("{SECOND_MIRROR}{path}"));
    if !get(url) && !second.is_some_and(|u| get(&u)) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("cannot download {url}"));
    }
    std::fs::rename(&part, to).map_err(|e| e.to_string())
}

fn mirror() -> String {
    std::env::var("SEGOS_ARCH_MIRROR").unwrap_or_else(|_| DEFAULT_MIRROR.into())
}

/// A package database entry: `%KEY%` sections of `desc`.
pub type Desc = BTreeMap<String, Vec<String>>;

fn parse_desc(text: &str) -> Desc {
    let mut out = Desc::new();
    let mut key = None;
    for line in text.lines() {
        if line.len() > 2 && line.starts_with('%') && line.ends_with('%') {
            let k = line[1..line.len() - 1].to_string();
            out.insert(k.clone(), Vec::new());
            key = Some(k);
        } else if !line.is_empty()
            && let Some(k) = &key
        {
            out.get_mut(k).unwrap().push(line.to_string());
        }
    }
    out
}

pub fn first<'a>(d: &'a Desc, key: &str) -> &'a str {
    d.get(key)
        .and_then(|v| v.first())
        .map(String::as_str)
        .unwrap_or("")
}

/// A dependency's name, without its version constraint.
pub fn dep_name(dep: &str) -> &str {
    dep.split(['<', '>', '=']).next().unwrap_or(dep)
}

/// Every `desc` of a sync database (a gzipped tar), by package name.
pub fn read_db(db: &Path) -> Result<BTreeMap<String, Desc>, String> {
    let dir = db.with_extension("d");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    run(Command::new("tar").arg("-xzf").arg(db).arg("-C").arg(&dir))?;
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let p = e.map_err(|e| e.to_string())?.path().join("desc");
        if let Ok(text) = std::fs::read_to_string(&p) {
            let d = parse_desc(&text);
            out.insert(first(&d, "NAME").to_string(), d);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(out)
}

/// The package files (`<repo>/os/x86_64/<file>`) a `pacman -Syu` of
/// [`INSTALL`] needs on top of the bootstrap at `tree`.
fn needed(repo: &Path, tree: &Path) -> Result<Vec<String>, String> {
    let mut pkgs: BTreeMap<String, (String, Desc)> = BTreeMap::new();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in ["core", "extra"] {
        for (name, d) in read_db(&repo.join(format!("{r}/os/x86_64/{r}.db")))? {
            for g in d.get("GROUPS").into_iter().flatten() {
                groups.entry(g.clone()).or_default().push(name.clone());
            }
            pkgs.entry(name).or_insert((r.to_string(), d));
        }
    }
    let mut provides: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, (_, d)) in &pkgs {
        provides.entry(name.clone()).or_default().push(name.clone());
        for p in d.get("PROVIDES").into_iter().flatten() {
            provides
                .entry(dep_name(p).to_string())
                .or_default()
                .push(name.clone());
        }
    }
    // What the bootstrap has, and at which version.
    let mut installed: BTreeMap<String, String> = BTreeMap::new();
    let local = tree.join("var/lib/pacman/local");
    for e in std::fs::read_dir(&local).map_err(|e| format!("{}: {e}", local.display()))? {
        let p = e.map_err(|e| e.to_string())?.path().join("desc");
        if let Ok(text) = std::fs::read_to_string(&p) {
            let d = parse_desc(&text);
            let version = first(&d, "VERSION").to_string();
            for p in d.get("PROVIDES").into_iter().flatten() {
                installed
                    .entry(dep_name(p).to_string())
                    .or_insert(version.clone());
            }
            installed.insert(first(&d, "NAME").to_string(), version);
        }
    }
    let mut need = BTreeSet::new();
    // The upgrade: installed packages the databases have newer.
    for (name, version) in &installed {
        if let Some((_, d)) = pkgs.get(name)
            && first(d, "VERSION") != version
        {
            need.insert(name.clone());
        }
    }
    let targets: BTreeSet<String> = INSTALL
        .iter()
        .flat_map(|w| {
            groups
                .get(*w)
                .cloned()
                .unwrap_or_else(|| vec![w.to_string()])
        })
        .collect();
    // The targets, the upgrades, and what they depend on that is missing.
    let mut todo: Vec<String> = targets.iter().chain(need.iter()).cloned().collect();
    let mut seen = BTreeSet::new();
    while let Some(dep) = todo.pop() {
        let n = dep_name(&dep).to_string();
        if !seen.insert(n.clone()) {
            continue;
        }
        if installed.contains_key(&n) && !targets.contains(&n) && !need.contains(&n) {
            continue;
        }
        let Some(cands) = provides.get(&n) else {
            return Err(format!("arch: no package provides {n}"));
        };
        let p = if pkgs.contains_key(&n) {
            n.clone()
        } else {
            cands[0].clone()
        };
        if let Some((_, d)) = pkgs.get(&p) {
            todo.extend(d.get("DEPENDS").into_iter().flatten().cloned());
        }
        need.insert(p);
    }
    Ok(need
        .iter()
        .filter_map(|p| pkgs.get(p))
        .map(|(r, d)| format!("{r}/os/x86_64/{}", first(d, "FILENAME")))
        .collect())
}

/// The local mirror (`target/cache/arch/repo`), its databases and the
/// packages [`needed`] by the session.
fn mirror_repo(tree: &Path) -> Result<PathBuf, String> {
    let repo = cache().join("repo");
    for r in ["core", "extra"] {
        fetch(
            &format!("{}/{r}/os/x86_64/{r}.db", mirror()),
            &repo.join(format!("{r}/os/x86_64/{r}.db")),
        )?;
    }
    let files = needed(&repo, tree)?;
    // The packages and their detached signatures (pacman fetches a
    // package's .sig when the database does not carry it).
    for f in &files {
        fetch(&format!("{}/{f}", mirror()), &repo.join(f))?;
        let sig = format!("{f}.sig");
        fetch(&format!("{}/{sig}", mirror()), &repo.join(&sig))?;
    }
    Ok(repo)
}

/// Extracts the bootstrap into `tree` (its one directory is the root).
pub fn extract(tarball: &Path, tree: &Path) -> Result<(), String> {
    if tree.exists() {
        // Read-only directories (dr-xr-xr-x) first need write permission.
        let _ = Command::new("chmod")
            .arg("-R")
            .arg("u+w")
            .arg(tree)
            .status();
        std::fs::remove_dir_all(tree).map_err(|e| format!("{}: {e}", tree.display()))?;
    }
    std::fs::create_dir_all(tree).map_err(|e| e.to_string())?;
    run(Command::new("tar")
        // The bootstrap has read-only directories (cadir is dr-xr-xr-x)
        // whose files come after them: restore the modes when extraction
        // ends, as a non-root user cannot write into them earlier.
        .args(["--delay-directory-restore", "--zstd", "-xpf"])
        .arg(tarball)
        .arg("-C")
        .arg(tree)
        .args([
            "--strip-components=1",
            "--numeric-owner",
            "--warning=no-unknown-keyword",
        ]))?;
    Ok(())
}

/// An entry's owner and permission bits, from the tarball's listing.
pub struct Owner {
    pub path: String,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

/// The permission bits of a tar listing mode string (`drwxr-xr-x`).
fn parse_mode(text: &str) -> u32 {
    let b = text.as_bytes();
    let kind = match b.first() {
        Some(b'-') => 0o100000,
        Some(b'd') => 0o040000,
        Some(b'l') => 0o120000,
        Some(b'c') => 0o020000,
        Some(b'b') => 0o060000,
        Some(b'p') => 0o010000,
        Some(b's') => 0o140000,
        _ => 0,
    };
    let mut mode = kind;
    for i in 1..=9 {
        if b.get(i).is_some_and(|&c| c != b'-') {
            mode |= 1 << (9 - i);
        }
    }
    if matches!(b.get(3), Some(b's' | b'S')) {
        mode |= 0o4000;
    }
    if matches!(b.get(6), Some(b's' | b'S')) {
        mode |= 0o2000;
    }
    if matches!(b.get(9), Some(b't' | b'T')) {
        mode |= 0o1000;
    }
    mode
}

/// The owners and modes the tarball gives its files, for a build that
/// could not give them (not running as root). `top` is its directory
/// that is the root.
pub fn owners(tarball: &Path, top: &str) -> Result<Vec<Owner>, String> {
    let list = run(Command::new("tar")
        .args(["--zstd", "-tvf"])
        .arg(tarball)
        .args(["--numeric-owner", "--warning=no-unknown-keyword"]))?;
    let mut out = Vec::new();
    for line in list.lines() {
        let mut f = line.split_whitespace();
        let (Some(mode), Some(ids), Some(_size), Some(_date), Some(_time)) =
            (f.next(), f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        // A second name of a file that has its owner and mode already; the
        // list does not say which type of file it is.
        if mode.starts_with('h') {
            continue;
        }
        let name: Vec<&str> = f.collect();
        let mut name = name.join(" ");
        for sep in [" -> ", " link to "] {
            if let Some(i) = name.find(sep) {
                name.truncate(i);
            }
        }
        let Some(rel) = name.strip_prefix(top) else {
            continue;
        };
        let rel = rel.trim_end_matches('/');
        let Some((u, g)) = ids.split_once('/') else {
            continue;
        };
        let (Ok(u), Ok(g)) = (u.parse(), g.parse()) else {
            continue;
        };
        out.push(Owner {
            path: if rel.is_empty() {
                "/".into()
            } else {
                rel.into()
            },
            uid: u,
            gid: g,
            mode: parse_mode(mode),
        });
    }
    Ok(out)
}

/// The session knows the disk by its `/version`, which not every bootstrap
/// has inside its root.
fn write_version(tree: &Path) -> Result<(), String> {
    let file = tree.join("version");
    if file.exists() {
        return Ok(());
    }
    println!("xtask: the Arch bootstrap has no /version: writing {BOOTSTRAP}");
    std::fs::write(&file, format!("{BOOTSTRAP}\n")).map_err(|e| format!("{}: {e}", file.display()))
}

/// What the guest needs in the tree: the mirror on the build machine, its
/// certificate, and the build machine's name.
fn configure(tree: &Path, ca: &[u8]) -> Result<(), String> {
    let w = |p: &str, data: &[u8]| -> Result<(), String> {
        let p = tree.join(p);
        let _ = Command::new("chmod").arg("u+w").arg(&p).status();
        std::fs::write(&p, data).map_err(|e| format!("{}: {e}", p.display()))
    };
    w(
        "etc/pacman.d/mirrorlist",
        format!(
            "# The build machine (see xtask/src/arch.rs).\nServer = https://segos-host:{}/arch/$repo/os/$arch\n",
            crate::nettest::HTTPS_PORT
        )
        .as_bytes(),
    )?;
    w("etc/hosts", b"127.0.0.1\tlocalhost\n10.0.2.2\tsegos-host\n")?;
    w("etc/resolv.conf", b"nameserver 10.0.2.3\n")?;
    // Trusted as `trust anchor --store` would: in the anchors, from which
    // every upgrade of ca-certificates makes the bundle again, and in the
    // bundle as it is until then.
    w(
        "etc/ca-certificates/trust-source/anchors/segos-host.crt",
        ca,
    )?;
    let bundle = "etc/ca-certificates/extracted/tls-ca-bundle.pem";
    let mut pem = std::fs::read(tree.join(bundle)).map_err(|e| e.to_string())?;
    pem.extend_from_slice(ca);
    w(bundle, &pem)?;
    let _ = Command::new("chmod")
        .arg("0444")
        .arg(tree.join(bundle))
        .status();
    Ok(())
}

/// yay, built from its module with Go (cached in `target/cache/arch`).
fn yay() -> Option<PathBuf> {
    let bin = cache().join(format!("yay-{YAY_VERSION}"));
    if bin.exists() {
        return Some(bin);
    }
    if !have("go") {
        return None;
    }
    let go = |args: &[&str]| {
        let mut c = Command::new("go");
        c.args(args)
            .env("GOTOOLCHAIN", format!("{GO_TOOLCHAIN}+auto"))
            .env("CGO_ENABLED", "0")
            .env("GOFLAGS", "-mod=readonly");
        c
    };
    let module = format!("github.com/Jguer/yay/v13@v{YAY_VERSION}");
    let info = run(&mut go(&["mod", "download", "-json", &module])).ok()?;
    // {"Dir": "..."}: the module's source, read-only in the module cache.
    let dir = info
        .split("\"Dir\": \"")
        .nth(1)?
        .split('"')
        .next()?
        .to_string();
    let ldflags = format!("-s -w -X main.yayVersion={YAY_VERSION}");
    let ok = go(&["build", "-trimpath", "-ldflags", &ldflags, "-o"])
        .arg(&bin)
        .arg(".")
        .current_dir(&dir)
        .status()
        .is_ok_and(|s| s.success());
    ok.then_some(bin)
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run(Command::new("git")
        .args(["-c", "user.name=SegOS", "-c", "user.email=segos@localhost"])
        .args(["-c", "init.defaultBranch=master"])
        .args(args)
        .current_dir(dir))
}

/// One AUR package: its files committed to a repository, served bare
/// as `<aur>/<name>.git`.
fn aur_repo(aur: &Path, name: &str, files: &[(&str, String)]) -> Result<(), String> {
    let src = aur.join("src").join(name);
    let _ = std::fs::remove_dir_all(&src);
    std::fs::create_dir_all(&src).map_err(|e| e.to_string())?;
    for (f, text) in files {
        std::fs::write(src.join(f), text).map_err(|e| e.to_string())?;
    }
    git(&src, &["init", "-q", "."])?;
    git(&src, &["add", "-A"])?;
    git(&src, &["commit", "-q", "-m", name])?;
    let bare = aur.join(format!("{name}.git"));
    let _ = std::fs::remove_dir_all(&bare);
    git(
        aur,
        &[
            "clone",
            "-q",
            "--bare",
            src.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    )?;
    git(&bare, &["update-server-info"])?;
    Ok(())
}

/// A `.SRCINFO` (what `makepkg --printsrcinfo` writes) for a package
/// whose fields are given in order.
fn srcinfo(name: &str, fields: &[(&str, &str)]) -> String {
    let mut s = format!("pkgbase = {name}\n");
    for (k, v) in fields {
        s.push_str(&format!("\t{k} = {v}\n"));
    }
    s.push_str(&format!("\npkgname = {name}\n"));
    s
}

/// The AUR on the build machine (`<www>/aur`): `yay-bin` and
/// `segos-hello`, and the RPC's answer (`/aur/rpc`, whatever the query).
fn aur(www: &Path, yay: &Path) -> Result<(), String> {
    let aur = www.join("aur");
    let _ = std::fs::remove_dir_all(&aur);
    std::fs::create_dir_all(aur.join("files")).map_err(|e| e.to_string())?;
    let base = format!("https://segos-host:{}/aur", crate::nettest::HTTPS_PORT);
    // yay-bin: the release tarball layout, the binary in a directory.
    let stage = cache().join("yay-stage");
    let top = format!("yay_{YAY_VERSION}_x86_64");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(stage.join(&top)).map_err(|e| e.to_string())?;
    std::fs::copy(yay, stage.join(&top).join("yay")).map_err(|e| e.to_string())?;
    let tarball = aur.join(format!("files/{top}.tar.gz"));
    run(Command::new("tar")
        .args(["--owner=0", "--group=0", "--mtime=2026-12-01", "-czf"])
        .arg(&tarball)
        .arg("-C")
        .arg(&stage)
        .arg(&top))?;
    let sum = sha256(&tarball).ok_or("cannot hash the yay tarball")?;
    let source = format!("{base}/files/{top}.tar.gz");
    let desc = "Yet another yogurt. Pacman wrapper and AUR helper written in go. Pre-compiled.";
    let pkgbuild = format!(
        "# yay {YAY_VERSION}, built from github.com/Jguer/yay for SegOS's tests.\n\
         pkgname=yay-bin\npkgver={YAY_VERSION}\npkgrel=1\npkgdesc=\"{desc}\"\n\
         arch=('x86_64')\nurl=\"https://github.com/Jguer/yay\"\nlicense=('GPL-3.0-or-later')\n\
         depends=('pacman>6.1' 'git')\noptdepends=('sudo')\nprovides=('yay')\nconflicts=('yay')\n\
         source=(\"{source}\")\nsha256sums=('{sum}')\n\n\
         package() {{\n  install -Dm755 \"${{srcdir}}/{top}/yay\" \"${{pkgdir}}/usr/bin/yay\"\n}}\n"
    );
    let info = srcinfo(
        "yay-bin",
        &[
            ("pkgdesc", desc),
            ("pkgver", YAY_VERSION),
            ("pkgrel", "1"),
            ("url", "https://github.com/Jguer/yay"),
            ("arch", "x86_64"),
            ("license", "GPL-3.0-or-later"),
            ("depends", "pacman>6.1"),
            ("depends", "git"),
            ("optdepends", "sudo"),
            ("provides", "yay"),
            ("conflicts", "yay"),
            ("source", &source),
            ("sha256sums", &sum),
        ],
    );
    aur_repo(
        &aur,
        "yay-bin",
        &[("PKGBUILD", pkgbuild), (".SRCINFO", info)],
    )?;
    // segos-hello: built from source by makepkg.
    let hello = "#include <stdio.h>\nint main(void) { printf(\"HELLO-FROM-THE-AUR-%d\\n\", 6 * 7); return 0; }\n";
    let hello_path = cache().join("hello.c");
    std::fs::write(&hello_path, hello).map_err(|e| e.to_string())?;
    let hello_sum = sha256(&hello_path).ok_or("cannot hash hello.c")?;
    let hdesc = "SegOS's AUR test package: a C program built by makepkg";
    let pkgbuild = format!(
        "pkgname=segos-hello\npkgver=1.0\npkgrel=1\npkgdesc=\"{hdesc}\"\narch=('x86_64')\n\
         url=\"https://segos.invalid\"\nlicense=('MIT')\ndepends=('glibc')\n\
         source=('hello.c')\nsha256sums=('{hello_sum}')\n\n\
         build() {{\n  gcc $CFLAGS $LDFLAGS -o segos-hello hello.c\n}}\n\n\
         package() {{\n  install -Dm755 segos-hello \"${{pkgdir}}/usr/bin/segos-hello\"\n}}\n"
    );
    let info = srcinfo(
        "segos-hello",
        &[
            ("pkgdesc", hdesc),
            ("pkgver", "1.0"),
            ("pkgrel", "1"),
            ("url", "https://segos.invalid"),
            ("arch", "x86_64"),
            ("license", "MIT"),
            ("depends", "glibc"),
            ("source", "hello.c"),
            ("sha256sums", &hello_sum),
        ],
    );
    aur_repo(
        &aur,
        "segos-hello",
        &[
            ("PKGBUILD", pkgbuild),
            (".SRCINFO", info),
            ("hello.c", hello.to_string()),
        ],
    )?;
    // The RPC (v5 "multiinfo"): both packages, whatever was asked.
    let entry = |id: u32, name: &str, version: &str, desc: &str, deps: &[&str]| {
        let deps: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
        format!(
            "{{\"ID\":{id},\"Name\":\"{name}\",\"PackageBaseID\":{id},\"PackageBase\":\"{name}\",\
             \"Version\":\"{version}\",\"Description\":\"{desc}\",\"URL\":null,\"NumVotes\":1,\
             \"Popularity\":0.1,\"OutOfDate\":null,\"Maintainer\":\"segos\",\"Submitter\":\"segos\",\
             \"FirstSubmitted\":1764547200,\"LastModified\":1764547200,\
             \"URLPath\":\"/cgit/aur.git/snapshot/{name}.tar.gz\",\"Depends\":[{}],\
             \"License\":[\"MIT\"],\"Keywords\":[]}}",
            deps.join(",")
        )
    };
    let rpc = format!(
        "{{\"version\":5,\"type\":\"multiinfo\",\"resultcount\":2,\"results\":[{},{}]}}",
        entry(1, "segos-hello", "1.0-1", hdesc, &["glibc"]),
        entry(
            2,
            "yay-bin",
            &format!("{YAY_VERSION}-1"),
            desc,
            &["pacman>6.1", "git"]
        ),
    );
    std::fs::write(aur.join("rpc"), rpc).map_err(|e| e.to_string())?;
    Ok(())
}

/// What the session has: whether yay could be built.
pub struct Arch {
    pub yay: bool,
}

/// Builds `target/arch.img` and puts the mirror and the AUR in the test
/// server's directory `www` (`ca` is the server's certificate).
pub fn prepare(www: &Path, ca: &[u8]) -> Result<Option<Arch>, String> {
    if std::env::var_os("SEGOS_NO_ARCH").is_some() {
        return Ok(None);
    }
    for tool in [
        "curl",
        "tar",
        "zstd",
        "mke2fs",
        "debugfs",
        "git",
        "sha256sum",
    ] {
        if !have(tool) {
            eprintln!("xtask: no {tool}: no Arch Linux disk (pacman and yay steps skipped)");
            return Ok(None);
        }
    }
    let tarball = cache().join(format!("archlinux-bootstrap-{BOOTSTRAP}-x86_64.tar.zst"));
    if let Err(e) = fetch(
        &format!(
            "{}/iso/{BOOTSTRAP}/archlinux-bootstrap-{BOOTSTRAP}-x86_64.tar.zst",
            mirror()
        ),
        &tarball,
    ) {
        eprintln!("xtask: {e}: no Arch Linux disk (pacman and yay steps skipped)");
        return Ok(None);
    }
    if sha256(&tarball).as_deref() != Some(BOOTSTRAP_SHA256) {
        let _ = std::fs::remove_file(&tarball);
        return Err(format!("{} has the wrong SHA-256", tarball.display()));
    }
    let tree = root().join("target/arch/tree");
    extract(&tarball, &tree)?;
    write_version(&tree)?;
    configure(&tree, ca)?;
    let repo = match mirror_repo(&tree) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("xtask: {e}: no Arch Linux disk (pacman and yay steps skipped)");
            return Ok(None);
        }
    };
    let link = www.join("arch");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&repo, &link).map_err(|e| e.to_string())?;
    let yay = yay();
    match &yay {
        Some(bin) => aur(www, bin)?,
        None => eprintln!("xtask: no Go to build yay with: the yay steps are skipped"),
    }
    // Unprivileged, an unreadable file (for example dbus-daemon-launch-helper
    // is ---s--x---) cannot be copied by mke2fs. Make it readable for the
    // copy, then restore the mode and owner in the image (debugfs edits the
    // image's inodes).
    let uid = run(Command::new("id").arg("-u"))?;
    let unprivileged = uid.trim() != "0";
    let entries = if unprivileged {
        Some(owners(&tarball, "root.x86_64")?)
    } else {
        None
    };
    if let Some(entries) = &entries {
        for e in entries {
            if e.mode & 0o170000 == 0o100000 && e.mode & 0o400 == 0 && e.path != "/" {
                let p = tree.join(e.path.trim_start_matches('/'));
                let meta = std::fs::symlink_metadata(&p)
                    .map_err(|err| format!("{}: {err}", p.display()))?;
                if meta.file_type().is_file() {
                    let mut perm = meta.permissions();
                    perm.set_mode(perm.mode() | 0o400);
                    std::fs::set_permissions(&p, perm)
                        .map_err(|err| format!("{}: {err}", p.display()))?;
                }
            }
        }
    }
    // Room for base-devel and git, and the builds.
    let image = root().join("target/arch.img");
    let _ = std::fs::remove_file(&image);
    run(Command::new("mke2fs")
        .args(["-q", "-F", "-t", "ext4", "-L", "arch", "-d"])
        .arg(&tree)
        .arg(&image)
        .arg("3G"))?;
    if let Some(entries) = &entries {
        let mut script = String::new();
        for e in entries {
            let path = &e.path;
            script.push_str(&format!(
                "sif \"{path}\" uid {}\nsif \"{path}\" gid {}\n",
                e.uid, e.gid
            ));
            if e.mode & 0o170000 == 0o100000 && e.mode & 0o400 == 0 && path != "/" {
                script.push_str(&format!("sif \"{path}\" mode 0{:o}\n", e.mode));
            }
        }
        let file = cache().join("owners.debugfs");
        std::fs::write(&file, script).map_err(|e| e.to_string())?;
        run(Command::new("debugfs")
            .args(["-w", "-f"])
            .arg(&file)
            .arg(&image)
            .stderr(Stdio::null()))?;
    }
    Ok(Some(Arch { yay: yay.is_some() }))
}

/// The shell session's steps: (command, what it must print, seconds).
pub fn steps(a: &Arch) -> Vec<(String, String, u64)> {
    let m = MOUNT;
    let ch =
        |cmd: &str| format!("chroot {m} /usr/bin/env -i PATH=/usr/bin HOME=/root TERM=dumb {cmd}");
    let mut s = vec![
        (
            format!(
                "mkdir -p {m} && mount -t ext4 /dev/vdb {m} && for d in proc sys dev; do mount --bind /$d {m}/$d; done && mount -t tmpfs tmpfs {m}/tmp && echo ARCH-$(cat {m}/version || ls {m})"
            ),
            format!("ARCH-{BOOTSTRAP}"),
            120,
        ),
        // The keyring: gpg, gpg-agent's socket, mlock.
        (
            format!(
                "{} >/tmp/keys.log 2>&1 && {} >>/tmp/keys.log 2>&1; echo KEYRING-$?; tail -3 /tmp/keys.log",
                ch("pacman-key --init"),
                ch("pacman-key --populate archlinux")
            ),
            "KEYRING-0".into(),
            1800,
        ),
        // A full upgrade and base-devel: downloads in pacman's Landlock
        // sandbox as user alpm, signatures checked, hooks run.
        (
            format!(
                "{} >/tmp/pacman.log 2>&1; {} >/dev/null && echo PACMAN-$((40+2)); tail -5 /tmp/pacman.log",
                ch(&format!("pacman -Syu --noconfirm {}", INSTALL.join(" "))),
                ch("pacman -Q gcc git sudo fakeroot")
            ),
            "PACMAN-42".into(),
            2400,
        ),
    ];
    if a.yay {
        let aur = format!("https://segos-host:{}/aur", crate::nettest::HTTPS_PORT);
        s.push((
            format!(
                "{} && echo 'builder ALL=(ALL) NOPASSWD: ALL' > {m}/etc/sudoers.d/builder && echo USER-$(chroot {m} id -u builder)",
                ch("useradd -m builder")
            ),
            "USER-1000".into(),
            120,
        ));
        // As users install yay: clone it from the AUR, makepkg -si. (As
        // root yay warns about that before it says its version.)
        s.push((
            format!(
                "{} >/tmp/yaybin.log 2>&1; {} | grep -o '^yay v[0-9.]*'; tail -5 /tmp/yaybin.log",
                ch(&format!(
                    "su - builder -c 'git clone {aur}/yay-bin.git && cd yay-bin && makepkg -si --noconfirm'"
                )),
                ch("yay --version"),
            ),
            format!("yay v{YAY_VERSION}"),
            1200,
        ));
        // yay -S: the AUR's answer, git, makepkg (gcc, fakeroot), sudo
        // pacman -U.
        s.push((
            format!(
                "{} >/tmp/yay.log 2>&1; {}; tail -5 /tmp/yay.log",
                ch(&format!(
                    "su - builder -c 'yay -S --noconfirm --aururl {aur} --aurrpcurl \"{aur}/rpc?\" segos-hello'"
                )),
                ch("segos-hello"),
            ),
            "HELLO-FROM-THE-AUR-42".into(),
            1200,
        ));
    }
    s
}
