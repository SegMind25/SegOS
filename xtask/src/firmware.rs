//! What makers of hardware and people who collect their names give away,
//! out of Ubuntu's packages (apt-get checks their signatures): microcode
//! updates of Intel's and AMD's processors for the boot partition, and the
//! names of PCI and USB devices.
//!
//! Without apt-get SegOS is built without them; `SEGOS_NO_FIRMWARE=1`
//! leaves them off too.

use crate::arch::{have, run};
use crate::{read, root};
use std::path::{Path, PathBuf};
use std::process::Command;

const PACKAGES: [&str; 4] = ["intel-microcode", "amd64-microcode", "pci.ids", "usb.ids"];
const NAMES: &str = "usr/share/misc";

/// The packages' files, downloaded once.
fn unpacked() -> Result<Option<PathBuf>, String> {
    let dir = root().join("target/cache/firmware");
    let files = dir.join("files");
    if std::env::var_os("SEGOS_NO_FIRMWARE").is_some() {
        return Ok(None);
    }
    if files.exists() {
        return Ok(Some(files));
    }
    if !have("apt-get") || !have("dpkg-deb") {
        println!("xtask: no apt-get: no microcode updates and names of devices");
        return Ok(None);
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut get = Command::new("apt-get");
    get.args(["-o", "Acquire::Retries=3", "download"])
        .args(PACKAGES)
        .current_dir(&dir);
    run(&mut get)?;
    let part = dir.join("part");
    for f in list(&dir)?.iter().filter(|f| has_end(f, "deb")) {
        run(Command::new("dpkg-deb").arg("-x").arg(f).arg(&part))?;
    }
    std::fs::rename(&part, &files).map_err(|e| e.to_string())?;
    Ok(Some(files))
}

fn has_end(f: &Path, end: &str) -> bool {
    f.extension().is_some_and(|e| e == end)
}

fn list(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    Ok(v)
}

/// The boot partition's `boot/ucode/NAME`, by the names that the
/// `microcode` crate asks for.
pub fn microcode() -> Result<Vec<(String, Vec<u8>)>, String> {
    let Some(files) = unpacked()? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    // (Distributions have moved /lib into /usr/lib, package by package.)
    for lib in ["lib/firmware", "usr/lib/firmware"] {
        for dir in ["intel-ucode", "amd-ucode"].map(|d| files.join(lib).join(d)) {
            if !dir.exists() {
                continue;
            }
            for f in list(&dir)? {
                let data = read(&f)?;
                for name in names(&f) {
                    out.push((format!("boot/ucode/{name}"), data.clone()));
                }
            }
        }
    }
    if out.is_empty() {
        return Err("the microcode packages have no updates where they were".into());
    }
    out.sort();
    Ok(out)
}

/// The processors a file is for: Intel's have their names already
/// (`06-3d-04`), one of AMD's is for a family, or the first four.
fn names(f: &Path) -> Vec<String> {
    let Some(stem) = f.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let intel = stem.len() == 8 && stem.split('-').all(|p| p.len() == 2);
    match stem.strip_prefix("microcode_amd") {
        _ if intel => vec![stem.into()],
        Some("") => ["10h", "11h", "12h", "14h"]
            .map(|n| format!("amd-{n}"))
            .to_vec(),
        Some(family) if has_end(f, "bin") => family
            .strip_prefix("_fam")
            .map(|n| format!("amd-{n}"))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Puts the lists of devices' names into the system at `tree`.
pub fn add_names(tree: &Path) -> Result<(), String> {
    let Some(files) = unpacked()? else {
        return Ok(());
    };
    let to = tree.join(NAMES);
    let err = |e: std::io::Error| format!("{}: {e}", to.display());
    std::fs::create_dir_all(&to).map_err(err)?;
    for list in ["pci.ids", "usb.ids"] {
        std::fs::copy(files.join(NAMES).join(list), to.join(list)).map_err(err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_kernel_asks_for() {
        let of = |f: &str| names(Path::new(f)).join(" ");
        assert_eq!(of("intel-ucode/06-3d-04"), "06-3d-04");
        assert_eq!(of("intel-ucode/06-3d-04.initramfs"), "06-3d-04");
        assert_eq!(of("amd-ucode/microcode_amd_fam17h.bin"), "amd-17h");
        assert_eq!(
            of("amd-ucode/microcode_amd.bin"),
            "amd-10h amd-11h amd-12h amd-14h"
        );
        assert_eq!(of("amd-ucode/microcode_amd_fam17h.bin.asc"), "");
        assert_eq!(of("amd-ucode/README"), "");
    }
}
