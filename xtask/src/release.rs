//! What a release has besides the disc: the signed list and the pack of
//! files that `segos-update` (userland/segupdate) updates installed
//! systems from, and the key that signs them.

use segsign::ed25519;
use segupdate::{KEY, MANIFEST, PACK, SIGNATURE};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The secret key's file, 64 hexadecimal digits: whoever has it can
/// change every SegOS that trusts it. It is never in the repository.
const KEY_VAR: &str = "SEGOS_UPDATE_KEY";

/// The version, a number that grows: the commit's date and time, or
/// SEGOS_VERSION.
pub fn version() -> Result<u64, String> {
    if let Ok(v) = std::env::var("SEGOS_VERSION") {
        return v
            .parse()
            .map_err(|_| format!("SEGOS_VERSION={v}: not a number"));
    }
    let o = Command::new("git")
        .current_dir(super::root())
        .args(["log", "-1", "--format=%cd", "--date=format:%Y%m%d%H%M"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let v = String::from_utf8_lossy(&o.stdout).trim().parse();
    // Not a git checkout.
    Ok(v.unwrap_or(1))
}

fn read_key(p: &Path) -> Result<[u8; 32], String> {
    let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
    segupdate::from_hex(text.trim())
        .and_then(|k| k.try_into().ok())
        .ok_or(format!("{}: not an update key", p.display()))
}

/// The key the images trust, if there is one.
pub fn key() -> Result<Option<[u8; 32]>, String> {
    std::env::var_os(KEY_VAR)
        .map(|p| read_key(Path::new(&p)))
        .transpose()
}

/// `cargo xtask key FILE`: makes a new secret key.
pub fn new_key(p: &Path) -> Result<(), String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    let mut k = [0; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut k))
        .map_err(|e| format!("/dev/urandom: {e}"))?;
    // Not over another key.
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)
        .map_err(err)?;
    writeln!(f, "{}", segupdate::to_hex(&k)).map_err(err)?;
    println!(
        "{}: keep it safe and secret; build releases with {KEY_VAR}={}",
        p.display(),
        p.display()
    );
    Ok(())
}

/// The system's name and version, and the key its updates are signed
/// with, in the root file system's tree.
pub fn mark(tree: &Path, version: u64, key: Option<&[u8; 32]>) -> Result<(), String> {
    let put = |p: &str, text: String| {
        let p = tree.join(p);
        let dir = p.parent().unwrap();
        std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&p, text))
            .map_err(|e| format!("{}: {e}", p.display()))
    };
    put(
        "usr/lib/os-release",
        format!(
            "NAME=SegOS\nID=segos\nPRETTY_NAME=\"SegOS {version}\"\nVERSION_ID={version}\n\
             HOME_URL=https://github.com/SegMind25/SegOS\n"
        ),
    )?;
    let link = tree.join("etc/os-release");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink("../usr/lib/os-release", &link)
        .map_err(|e| format!("{}: {e}", link.display()))?;
    let public = tree.join(KEY);
    match key {
        Some(k) => put(KEY, format!("{}\n", segupdate::to_hex(&ed25519::public(k)))),
        None => {
            let _ = std::fs::remove_file(public);
            Ok(())
        }
    }
}

/// Puts the list of the system's files in its tree, which updates start
/// from.
pub fn list(tree: &Path, version: u64) -> Result<(), String> {
    let m = segupdate::pack::make(tree, &[] as &[(&str, Vec<u8>)], version, None)
        .map_err(|e| e.to_string())?;
    let p = tree.join(segupdate::INSTALLED);
    std::fs::create_dir_all(p.parent().unwrap())
        .and_then(|()| std::fs::write(&p, m.text()))
        .map_err(|e| format!("{}: {e}", p.display()))
}

/// Writes the update to this `tree` and these boot files into `out`.
pub fn write(
    tree: &Path,
    boot: &[(String, Vec<u8>)],
    version: u64,
    key: &[u8; 32],
    level: &str,
    out: &Path,
) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", out.display());
    std::fs::create_dir_all(out).map_err(err)?;
    let f = std::fs::File::create(out.join(PACK)).map_err(err)?;
    let mut f = std::io::BufWriter::new(f);
    let m = segupdate::pack::make(tree, boot, version, Some((&mut f, level))).map_err(err)?;
    f.flush().map_err(err)?;
    let text = m.text();
    let sig = ed25519::sign(key, text.as_bytes());
    std::fs::write(out.join(SIGNATURE), sig).map_err(err)?;
    std::fs::write(out.join(MANIFEST), text).map_err(err)?;
    println!(
        "xtask: update to version {version}: {} files, {} MB",
        m.root.len() + m.boot.len(),
        m.pack_len / 1_000_000
    );
    Ok(())
}

/// The key the tests' updates are signed with, made here.
pub fn test_key() -> Result<PathBuf, String> {
    let p = super::root().join("target/update-test.key");
    if !p.exists() {
        new_key(&p)?;
    }
    Ok(p)
}

pub fn use_key(p: &Path) {
    // SAFETY: called first thing, before any thread is started.
    unsafe { std::env::set_var(KEY_VAR, p) }
}
