//! SegOS's Linux edition, apart from SegOS itself: `target/segos-linux.iso`,
//! the Linux kernel and Artix Linux's packages with SegOS's desktop.
//!
//! What is SegOS's own in it is one package, `segos-linux`: the desktop
//! and its programs, the boot loader (linux/boot), the start of the system
//! (linux/init) and settings (linux/rootfs). Artix's pacman installs it and
//! the packages below into an empty directory (linux.sh, as root), and
//! checks the signature of each of Artix's.
//!
//! The disc is laid out like SegOS's (iso.rs); its second partition is a
//! squashfs. The kernel is told that partition's GUID, so that it finds
//! this very disc among others.

use crate::arch::{Desc, run};
use crate::install::Machine;
use crate::iso as disc;
use crate::{artix, cargo, desktop, fat, gpt, random_bytes, root, status};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What is on the disc, and all that these need.
const PACKAGES: &[&str] = &[
    // The system.
    "bash-completion",
    "btrfs-progs",
    "ca-certificates",
    "curl",
    "dbus-dinit",
    "dinit",
    "dinit-rc",
    "dosfstools",
    "e2fsprogs",
    "elogind-dinit",
    "esysusers",
    "etmpfiles",
    "findutils",
    "gawk",
    "grep",
    "gzip",
    "hwdata",
    "iputils",
    "iproute2",
    "kmod",
    "less",
    "nano",
    "pacman",
    "pacman-contrib",
    "libseccomp",
    "artix-keyring",
    "artix-mirrorlist",
    "polkit",
    "procps-ng",
    "sed",
    "shadow",
    "sudo",
    "tar",
    "udev",
    "unzip",
    "util-linux",
    "which",
    // The kernel, and what devices' own processors run.
    "linux-zen",
    "linux-firmware",
    "sof-firmware",
    "alsa-ucm-conf",
    "intel-ucode",
    "amd-ucode",
    // Graphics, for 64- and 32-bit programs.
    "mesa",
    "vulkan-icd-loader",
    "vulkan-intel",
    "vulkan-radeon",
    "vulkan-nouveau",
    "lib32-mesa",
    "lib32-vulkan-icd-loader",
    "lib32-vulkan-intel",
    "lib32-vulkan-radeon",
    "lib32-vulkan-nouveau",
    // The network, Bluetooth and sound.
    "networkmanager-dinit",
    "iwd",
    "bluez-dinit",
    "bluez-utils",
    "pipewire-alsa",
    "pipewire-jack",
    "pipewire-pulse",
    "wireplumber",
    "lib32-libpulse",
    // Programs.
    "ttf-dejavu",
    "firefox",
    "steam",
    "gamemode",
    "lib32-gamemode",
    // For making the disc.
    "squashfs-tools",
];

const OURS: &str = "segos-linux";

/// The boot partition on the disc: a kernel, its drivers, microcode.
const START_MIB: u64 = 128;

fn work() -> PathBuf {
    root().join("target/linux")
}

fn write(path: &Path, data: impl AsRef<[u8]>) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))
}

/// Our package, as pacman takes it.
fn package() -> Result<PathBuf, String> {
    let work = work();
    let tree = work.join("package");
    let _ = std::fs::remove_dir_all(&tree);
    std::fs::create_dir_all(&tree).map_err(|e| e.to_string())?;
    run(Command::new("cp")
        .arg("-a")
        .arg(root().join("linux/rootfs/."))
        .arg(&tree))?;
    let bin = tree.join("usr/bin");
    desktop::programs(&bin)?;

    let target = work.join("build");
    for (package, triple) in [
        ("seglinux-boot", "x86_64-unknown-uefi"),
        ("seglinux-init", "x86_64-unknown-linux-musl"),
    ] {
        status(
            cargo()
                .args(["build", "-q", "--release", "-p", package])
                .args(["--target", triple, "--target-dir"])
                .arg(&target)
                .env("CARGO_PROFILE_RELEASE_STRIP", "true"),
        )?;
    }
    let boot = std::fs::read(target.join("x86_64-unknown-uefi/release/seglinux-boot.efi"));
    write(
        &tree.join("usr/share/segos/BOOTX64.EFI"),
        boot.map_err(|e| e.to_string())?,
    )?;
    let init = target.join("x86_64-unknown-linux-musl/release/seglinux-init");
    std::fs::copy(init, bin.join("segos-initramfs")).map_err(|e| e.to_string())?;

    let version = include_str!("../../linux/VERSION").trim();
    let mut info = format!(
        "pkgname = segos-linux\npkgbase = segos-linux\npkgver = {version}-1\n\
         pkgdesc = SegOS's desktop, boot loader and settings\n\
         url = https://seglinux.vercel.app\nbuilddate = 0\npackager = SegOS\n\
         size = 0\narch = x86_64\nlicense = MIT OR Apache-2.0\n\
         provides = initramfs\n"
    );
    // Settings that people may have changed are kept.
    for f in ["apps", "start"] {
        info.push_str(&format!("backup = etc/segdesk/{f}\n"));
    }
    write(&tree.join(".PKGINFO"), info)?;
    // (The build's umask is not the system's.)
    run(Command::new("chmod").args(["-R", "go=rX,u+w"]).arg(&tree))?;
    for (path, mode) in [
        ("usr/bin/segauth", 0o4755),
        ("etc/sudoers.d", 0o750),
        ("etc/sudoers.d/segos", 0o440),
    ] {
        let mode = PermissionsExt::from_mode(mode);
        std::fs::set_permissions(tree.join(path), mode).map_err(|e| e.to_string())?;
    }
    let out = work.join("segos-linux.pkg.tar.zst");
    run(Command::new("tar")
        .args(["--owner=0", "--group=0", "--numeric-owner", "--sort=name"])
        .args(["--zstd", "-cf"])
        .arg(&out)
        .arg("-C")
        .arg(&tree)
        .args([".PKGINFO", "etc", "usr"]))?;
    Ok(out)
}

/// `target/segos-linux.iso`.
pub fn iso() -> Result<PathBuf, String> {
    let work = work();
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let our = package()?;
    let packages = artix::packages()?;
    let mut packages = packages;
    // It makes the initramfs: none of Artix's makers of one is needed.
    let mut ours = Desc::new();
    ours.insert("PROVIDES".into(), vec!["initramfs".into()]);
    packages.insert(OURS.into(), ("", ours));
    let all = [PACKAGES, artix::BASE, &[OURS]].concat();
    let mut files = artix::with_dependencies(&packages, &all)?;
    files.remove(OURS);
    artix::download(&files)?;
    let tools = artix::with_dependencies(&packages, &[artix::BASE, &["squashfs-tools"]].concat())?;
    let system = work.join("system");
    artix::unpack(&tools, &system)?;
    // Small takes long: SEGOS_QUICK is for trying things.
    let level = match std::env::var_os("SEGOS_QUICK") {
        Some(_) => "3",
        None => "19",
    };
    let script = root().join("xtask/src/linux.sh");
    let repo = artix::repo();
    let names: Vec<&Path> = PACKAGES.iter().map(Path::new).collect();
    let paths = [&*script, &*system, &*repo, &*our, Path::new(level)];
    let log = artix::as_root(
        &[
            "unshare",
            "--mount",
            "--pid",
            "--fork",
            "--kill-child",
            "sh",
        ],
        &[&paths[..], &names].concat(),
    )?;
    let _ = std::fs::write(work.join("system.log"), log);

    // The boot partition, with the GUID of the other.
    let guids = [0; 3].map(|_: u8| gpt::random_guid(random_bytes()));
    let line = format!(
        "segos.live={} quiet loglevel=3 console=ttyS0,115200 console=tty0\n",
        gpt::text(&guids[2])
    );
    let start = system.join("start");
    let mut files = vec![
        (
            "EFI/BOOT/BOOTX64.EFI".to_string(),
            super::read(&start.join("BOOTX64.EFI"))?,
        ),
        ("linux/cmdline".to_string(), line.into_bytes()),
    ];
    for e in std::fs::read_dir(start.join("linux")).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let name = format!("linux/{}", e.file_name().to_string_lossy());
        files.push((name, super::read(&e.path())?));
    }
    let mut esp = vec![0u8; (START_MIB << 20) as usize];
    fat::format(&mut esp, 0, u32::from_le_bytes(random_bytes()), &files)?;
    let image = work.join("start.img");
    write(&image, &esp)?;
    let squash = system.join("root.sqfs");
    let len = std::fs::metadata(&squash).map_err(|e| e.to_string())?.len();
    let out = root().join("target/segos-linux.iso");
    disc::write(
        &out,
        (&image, 0, START_MIB << 20),
        (&squash, 0, len),
        guids,
        README,
    )?;
    artix::as_root(&["rm", "-rf", "--one-file-system"], &[&system])?;
    let len = std::fs::metadata(&out).map_err(|e| e.to_string())?.len();
    println!("xtask: the Linux edition's disc has {} MB", len / 1_000_000);
    if len >= 2 << 30 {
        return Err("GitHub's releases take files of less than 2 GiB".into());
    }
    Ok(out)
}

const README: &str = "SegOS Linux edition: live and install disc\r\n\
\r\n\
Boot this disc (or a USB stick it was written to with dd) on a UEFI PC.\r\n\
\r\n\
EFI.IMG   the EFI system partition (FAT): boot loader, Linux, drivers\r\n\
ROOT.IMG  the system (squashfs)\r\n";

/// The disc in QEMU: it starts, SegOS's desktop runs on it, it installs on
/// an empty disk, and that starts on its own.
pub fn test(iso: &Path) -> Result<(), String> {
    const PASSWORD: &str = "correct horse";
    let disk = root().join("target/linux/disk.img");
    let _ = std::fs::remove_file(&disk);
    std::fs::File::create(&disk)
        .and_then(|f| f.set_len(16 << 30))
        .map_err(|e| e.to_string())?;
    let machine = |more: &[String]| {
        let mut args: Vec<String> = ["-m", "3G", "-vga", "none", "-device", "virtio-gpu-pci"]
            .map(String::from)
            .into();
        args.push("-drive".into());
        args.push(format!("if=virtio,format=raw,file={}", disk.display()));
        args.extend_from_slice(more);
        Machine::start(&args)
    };
    // The desktop, everything that starts with the system, and the network.
    let look = |m: &mut Machine| {
        m.run(
            "PS1=; stty -echo cols 200; echo READY-$((6*7))",
            "READY-42",
            30,
        )?;
        m.run(
            "for i in $(seq 60); do grep -h 'segdesk: .* on ' $XDG_RUNTIME_DIR/segdesk.log && \
             pidof wireplumber && break; sleep 1; done",
            "wayland-1",
            90,
        )?;
        m.run(
            "loginctl show-session --property=Active $(loginctl list-sessions --no-legend | \
             awk '/seat0/ { print $1; exit }')",
            "Active=yes",
            30,
        )?;
        m.run(
            "sudo dinitctl list | grep X; echo FAILED-$(sudo dinitctl list | grep -c X)",
            "FAILED-0",
            60,
        )?;
        m.run("ping -c 1 -W 10 10.0.2.2", " 0% packet loss", 30)
    };

    let cd = ["-cdrom".to_string(), iso.display().to_string()];
    let mut m = machine(&cd)?;
    m.wait("(automatic login)", 300)?;
    m.wait("$", 60)?;
    look(&mut m)?;
    m.run(
        &format!("sudo SEGINSTALL_PASSWORD='{PASSWORD}' seginstall --auto /dev/vda segos-box"),
        "100% SegOS is installed",
        1200,
    )?;
    m.power_off("sudo shutdown -p")?;

    let mut m = machine(&[])?;
    m.wait("segos-box login: ", 300)?;
    m.send("user")?;
    m.wait("Password: ", 30)?;
    m.send(PASSWORD)?;
    m.wait("$", 30)?;
    m.run(
        "PS1=; stty -echo cols 200; echo READY-$((6*7))",
        "READY-42",
        30,
    )?;
    // Nothing of the live system, and what a new kernel needs.
    m.run(
        "ls /etc/segos-live /etc/segdesk/autologin /home/segos /etc/sudoers.d/segos-live 2>&1 | \
         grep -c 'No such'",
        "4",
        30,
    )?;
    m.run("findmnt -no FSTYPE,OPTIONS /", "ext4 rw", 30)?;
    m.send("sudo -v")?;
    m.wait("password for user: ", 30)?;
    m.send(PASSWORD)?;
    m.run("sudo segos-initramfs; echo MADE-$?", "MADE-0", 120)?;
    m.power_off("sudo shutdown -p")?;
    let _ = std::fs::remove_file(&disk);
    println!("xtask: the Linux edition starts, installs and starts again");
    Ok(())
}
