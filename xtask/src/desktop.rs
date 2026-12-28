//! SegOS's desktop on the root disk: `segdesk` (userland/segdesk), the
//! Wayland compositor and shell in Rust, built statically linked so it
//! needs nothing else on the disk (also `segterm`, its terminal: the same
//! program under another name), and its launcher's list of programs; and
//! the account programs (userland/segauth): login, su, sudo, passwd,
//! adduser and deluser, one set-user-ID binary.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The launcher's entries: name | command | comment.
const APPS: &str = "\
# SegOS launcher: name | command | comment
Terminal | segterm | A command line
Firefox | firefox | Web browser
Files | segfiles | Folders and files
Text Editor | segedit | Write plain text
Image Viewer | segview | Look at pictures
Calculator | segcalc | Work out sums
System Monitor | segmonitor | What runs and how busy it is
Settings | segsettings | Look, sound, network, users
Update SegOS | segterm -e /usr/bin/segos-update --ask | Install the newest version
";

/// Adds a Windows program for the tests, if this computer can link one.
pub fn add_windows(dest: &Path) -> Result<(), String> {
    let root = super::root();
    let linker = Command::new("x86_64-w64-mingw32-gcc")
        .arg("--version")
        .output();
    if !linker.is_ok_and(|o| o.status.success()) {
        eprintln!("xtask: no x86_64-w64-mingw32-gcc: the Windows test program is left out");
        return Ok(());
    }
    let target = "x86_64-pc-windows-gnu";
    let target_dir = root.join("target/wintest");
    let ok = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(&root)
        .args(["build", "-q", "-p", "wintest", "--release"])
        .args(["--target", target, "--target-dir"])
        .arg(&target_dir)
        .env("CARGO_PROFILE_RELEASE_STRIP", "true")
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?
        .success();
    if !ok {
        return Err("building the Windows test program failed".into());
    }
    let bin = target_dir.join(target).join("release/wintest.exe");
    let to = dest.join("wintest.exe");
    std::fs::copy(&bin, to).map_err(|e| format!("{}: {e}", bin.display()))?;
    Ok(())
}

/// Builds packages with the compiler's `flags` in `target/PLACE`; the
/// directory the programs are in.
fn build(packages: &[&str], place: &str, flags: &str) -> Result<PathBuf, String> {
    const TARGET: &str = "x86_64-unknown-linux-gnu";
    let root = super::root();
    let target_dir = root.join("target").join(place);
    let ok = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(&root)
        .args(["build", "-q", "--release"])
        .args(packages.iter().flat_map(|p| ["-p", p]))
        .args(["--target", TARGET, "--target-dir"])
        .arg(&target_dir)
        .env("RUSTFLAGS", flags)
        // Nine tenths of the programs would be what debuggers read.
        .env("CARGO_PROFILE_RELEASE_STRIP", "true")
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?
        .success();
    if !ok {
        return Err(format!("building {} failed", packages.join(", ")));
    }
    Ok(target_dir.join(TARGET).join("release"))
}

/// Builds SegOS's programs, and puts them into the directory `dest`.
pub fn programs(dest: &Path) -> Result<(), String> {
    const STATIC: &str = "-C target-feature=+crt-static";
    let bin = build(&["segdesk", "segauth", "segupdate"], "segdesk", STATIC)?.join("segdesk");
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    std::fs::copy(&bin, dest.join("segdesk")).map_err(|e| format!("{}: {e}", bin.display()))?;
    // This one loads the system's OpenGL: it cannot be linked statically.
    let copy = build(&["segcopy"], "segcopy", "")?.join("segcopy");
    std::fs::copy(&copy, dest.join("segcopy")).map_err(|e| format!("{}: {e}", copy.display()))?;
    // The desktop's programs are the same one under other names.
    for name in [
        "segterm",
        "segfiles",
        "segedit",
        "segview",
        "segarchive",
        "segcalc",
        "segmonitor",
        "segsettings",
        "segbar",
        "segshot",
        "segwin",
        "segopen",
        "segos-files",
        "segshare",
        "seginstall",
        "segos-gamemode",
        "segos-session",
        "segos-theme",
        "segos-hardware",
    ] {
        let link = dest.join(name);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("segdesk", &link).map_err(|e| e.to_string())?;
    }
    let bin = bin.with_file_name("segauth");
    let auth = dest.join("segauth");
    std::fs::copy(&bin, &auth).map_err(|e| format!("{}: {e}", bin.display()))?;
    std::fs::set_permissions(&auth, PermissionsExt::from_mode(0o4755))
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn add(tree: &Path) -> Result<(), String> {
    let dest = tree.join("usr/bin");
    programs(&dest)?;
    let bin = super::root().join("target/segdesk/x86_64-unknown-linux-gnu/release/segos-update");
    std::fs::copy(&bin, dest.join("segos-update"))
        .map_err(|e| format!("{}: {e}", bin.display()))?;
    crate::firmware::add_names(tree)?;
    // Artix Linux's packages (see artix.rs).
    std::fs::create_dir_all(tree.join("usr/local/artix")).map_err(|e| e.to_string())?;
    for name in ["pacman", "pacman-key", "artix"] {
        let link = dest.join(name);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("segauth", &link).map_err(|e| e.to_string())?;
    }
    // In place of BusyBox's, which it would need that bit for.
    for name in ["login", "su", "sudo", "passwd", "adduser", "deluser"] {
        for (dir, target) in [("bin", "/usr/bin/segauth"), ("usr/bin", "segauth")] {
            let link = tree.join(dir).join(name);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).map_err(|e| e.to_string())?;
        }
    }
    let etc = tree.join("etc/segdesk");
    std::fs::create_dir_all(&etc).map_err(|e| e.to_string())?;
    std::fs::write(etc.join("apps"), APPS).map_err(|e| e.to_string())?;
    Ok(())
}
