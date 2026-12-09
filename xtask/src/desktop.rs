//! SegOS's desktop on the root disk: `segdesk` (userland/segdesk), the
//! Wayland compositor and shell in Rust, built statically linked so it
//! needs nothing else on the disk (also `segterm`, its terminal: the same
//! program under another name), and its launcher's list of programs.

use std::path::Path;
use std::process::Command;

/// The launcher's entries: name | command | comment.
const APPS: &str = "\
# SegOS launcher: name | command | comment
Terminal | segterm | A command line
Firefox | firefox | Web browser
Text Editor | weston-editor | Write plain text
Flower | weston-flower | A drawing demo
Smoke | weston-smoke | Move the pointer through smoke
Colours | weston-simple-shm | Shared-memory animation
";

pub fn add(tree: &Path) -> Result<(), String> {
    let root = super::root();
    let target_dir = root.join("target/segdesk");
    let ok = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(&root)
        .args(["build", "-q", "-p", "segdesk", "--release"])
        .args(["--target", "x86_64-unknown-linux-gnu", "--target-dir"])
        .arg(&target_dir)
        .env("RUSTFLAGS", "-C target-feature=+crt-static")
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?
        .success();
    if !ok {
        return Err("building segdesk failed".into());
    }
    let bin = target_dir.join("x86_64-unknown-linux-gnu/release/segdesk");
    let dest = tree.join("usr/bin");
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    std::fs::copy(&bin, dest.join("segdesk")).map_err(|e| format!("{}: {e}", bin.display()))?;
    // The terminal, the installer, the gaming switch and the theme
    // switch are the same program under other names.
    for name in ["segterm", "seginstall", "segos-gamemode", "segos-theme"] {
        let link = dest.join(name);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("segdesk", &link).map_err(|e| e.to_string())?;
    }
    let etc = tree.join("etc/segdesk");
    std::fs::create_dir_all(&etc).map_err(|e| e.to_string())?;
    std::fs::write(etc.join("apps"), APPS).map_err(|e| e.to_string())?;
    Ok(())
}
