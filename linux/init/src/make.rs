//! `segos-initramfs [KERNEL...]`: puts kernels where the boot loader finds
//! them, each with the drivers that reaching the system takes. pacman runs
//! it whenever a kernel comes or goes.
//!
//! `/boot` is the partition the computer starts from.

use crate::cpio;
use crate::modules::{self, Modules};
use crate::start::{self, LISTS};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const KERNELS: &str = "/usr/lib/modules";
const TO: &str = "/boot/linux";
const PROGRAM: &str = "/usr/bin/segos-initramfs";
/// Where the drivers are that a disk may need, whatever it hangs on.
const DRIVERS: [&str; 17] = [
    "ata",
    "block",
    "cdrom",
    "firmware",
    "hv",
    "message",
    "mmc",
    "nvme",
    "pci",
    "phy",
    "scsi",
    "ufs",
    "usb/dwc3",
    "usb/host",
    "usb/storage",
    "usb/typec",
    "virtio",
];
/// (exFAT and NTFS, and efivarfs: a live system that Ventoy started is a
/// file on its stick, see ventoy.rs.)
const FILE_SYSTEMS: [&str; 9] = [
    "btrfs", "efivarfs", "exfat", "ext4", "f2fs", "nls", "ntfs3", "squashfs", "xfs",
];
const MORE: [&str; 3] = ["loop", "overlay", "vmd"];

pub fn main(args: &[String]) -> io::Result<()> {
    let mut kernels: Vec<PathBuf> = match args {
        [] => fs::read_dir(KERNELS)?.flatten().map(|e| e.path()).collect(),
        names => names.iter().map(|n| Path::new(KERNELS).join(n)).collect(),
    };
    // What pacman leaves of one that is gone has no kernel in it.
    kernels.retain(|k| k.join("vmlinuz").exists());
    // The one installed last is the one that starts.
    kernels.sort_by_key(|k| {
        fs::metadata(k.join("vmlinuz"))
            .and_then(|m| m.modified())
            .ok()
    });
    let kernel = kernels
        .last()
        .ok_or_else(|| io::Error::other(format!("no kernel in {KERNELS}")))?;
    fs::create_dir_all(TO)?;
    let initramfs = archive(kernel)?;
    // The two go together: written first, then put in place.
    let (a, b) = (format!("{TO}/vmlinuz.new"), format!("{TO}/initramfs.new"));
    fs::copy(kernel.join("vmlinuz"), &a)?;
    fs::write(&b, &initramfs)?;
    for f in [&a, &b] {
        File::open(f)?.sync_all()?;
    }
    fs::rename(a, format!("{TO}/vmlinuz"))?;
    fs::rename(b, format!("{TO}/initramfs"))?;
    // The processors' microcode, that packages put next to them.
    for f in ["intel-ucode.img", "amd-ucode.img"] {
        let from = format!("/boot/{f}");
        if Path::new(&from).exists() {
            fs::copy(from, format!("{TO}/{f}"))?;
        }
    }
    let name = kernel.file_name().unwrap_or_default().to_string_lossy();
    let mb = initramfs.len() / 1_000_000;
    writeln!(
        io::stdout(),
        "segos-initramfs: Linux {name}, {mb} MB of drivers"
    )
}

/// The initramfs for a kernel.
fn archive(kernel: &Path) -> io::Result<Vec<u8>> {
    let read = |f: &str| fs::read_to_string(kernel.join(f));
    let soft = read("modules.softdep").unwrap_or_default();
    let all = Modules::read(&read("modules.dep")?, &read("modules.alias")?, &soft);
    let mut names = Vec::new();
    for (n, (file, _)) in &all.by_name {
        if wanted(file) {
            names.push(n.clone());
        }
    }
    let part = all.with(names.into_iter());
    // (There is no /proc while a system is being installed.)
    let me = fs::read("/proc/self/exe").or_else(|_| fs::read(PROGRAM))?;
    let mut files = vec![start::entry("/init".into(), 0o755, me)];
    for (file, _) in part.by_name.values() {
        let path = Path::new(LISTS).join(file);
        files.push(start::entry(path, 0o644, fs::read(kernel.join(file))?));
    }
    let (dep, alias) = part.write();
    for (name, text) in [("dep", dep), ("alias", alias)] {
        let path = Path::new(LISTS).join(name);
        files.push(start::entry(path, 0o644, text.into()));
    }
    Ok(cpio::write(&files, &["proc", "sys", "dev", "run"]))
}

fn wanted(file: &str) -> bool {
    let inside = |dir: String| file.starts_with(&dir);
    DRIVERS
        .iter()
        .any(|d| inside(format!("kernel/drivers/{d}/")))
        || FILE_SYSTEMS
            .iter()
            .any(|d| inside(format!("kernel/fs/{d}/")))
        || MORE.contains(&modules::name(file).as_str())
}

#[cfg(test)]
mod tests {
    use super::wanted;

    #[test]
    fn drivers() {
        assert!(wanted("kernel/drivers/nvme/host/nvme.ko.zst"));
        assert!(wanted("kernel/fs/overlayfs/overlay.ko.zst"));
        assert!(!wanted(
            "kernel/drivers/net/ethernet/intel/e1000e/e1000e.ko.zst"
        ));
    }
}
