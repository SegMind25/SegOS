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
use crate::{artix, cargo, desktop, fat, gpt, random_bytes, release, root, status};
use segsign::ed25519;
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
    // Which cards are in it (Steam asks too), and what holds a file.
    "pciutils",
    "usbutils",
    "lsof",
    // The clock: a wrong one makes signatures and sign-ins fail.
    "chrony-dinit",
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
    // (What builds programs of the AUR is 430 MB: segos-get fetches it when
    // somebody wants one.)
    "openssl",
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
    // X11 programs, which Steam and almost all games are: the X server they
    // are made with, and a full-screen home for games.
    "xorg-xwayland",
    "xorg-xrandr",
    "gamescope",
    "ntsync-autoload",
    "vulkan-tools",
    // The network, Bluetooth and sound.
    // (iwd does NetworkManager's Wi-Fi: it needs its own service.)
    "networkmanager-dinit",
    "iwd-dinit",
    "wireless-regdb",
    "bluez-dinit",
    "bluez-utils",
    "pipewire-alsa",
    "pipewire-jack",
    "pipewire-pulse",
    "wireplumber",
    "lib32-libpulse",
    // What programs expect of a desktop: opening links and files in each
    // other, the user's folders, notifications, light and dark, icons.
    "xdg-utils",
    "xdg-user-dirs",
    "xdg-desktop-portal",
    "xdg-desktop-portal-gtk",
    "dconf",
    "gsettings-desktop-schemas",
    "adwaita-icon-theme",
    "gnome-themes-extra",
    "hicolor-icon-theme",
    "librsvg",
    "libnotify",
    "xkeyboard-config",
    "zenity",
    // Programs.
    "ttf-dejavu",
    "ttf-liberation",
    "noto-fonts",
    "noto-fonts-emoji",
    "firefox",
    "steam",
    "gamemode",
    "lib32-gamemode",
    // For making the disc.
    "squashfs-tools",
];

/// The desktop, for our package and with it for the disc. (None of KDE's
/// programs that SegOS has one of its own for: terminal, editor, pictures,
/// archives, calculator, monitor, screenshots. They are a tenth of the size.)
const PLASMA: &[&str] = &[
    "plasma-desktop",
    "plasma-workspace",
    "kwin",
    "plasma-nm",
    "plasma-pa",
    "powerdevil",
    "power-profiles-daemon-dinit",
    "bluedevil",
    "kscreen",
    "kde-gtk-config",
    "breeze-gtk",
    "polkit-kde-agent",
    "xdg-desktop-portal-kde",
    "dolphin",
    "kio-admin",
    "7zip",
    // (With our logo: linux/rootfs/etc/xdg/fastfetch.)
    "fastfetch",
    "ffmpegthumbs",
];

/// What our package needs, so that systems that are updated get it too.
/// (Nothing that needs a kernel: on the disc ours comes before linux-zen, and
/// pacman would choose another one.)
const NEEDS: &[&str] = &[
    "chrony-dinit",
    "curl",
    "dbus-dinit",
    "elogind-dinit",
    "gamescope",
    "git",
    "iwd-dinit",
    "libarchive",
    "libnotify",
    "librsvg",
    "networkmanager-dinit",
    "noto-fonts",
    "openssl",
    "pacman-contrib",
    "pciutils",
    "pipewire-alsa",
    "pipewire-jack",
    "pipewire-pulse",
    // (Lets sound go before busy programs.)
    "rtkit",
    "sof-firmware",
    "ttf-liberation",
    "vulkan-tools",
    "wireplumber",
    "wl-clipboard",
    // Where programs save their accounts, behind the login password.
    "gnome-keyring",
    "xdg-desktop-portal",
    "xdg-desktop-portal-gtk",
    "xdg-user-dirs",
    "xdg-utils",
    "xkeyboard-config",
    "xorg-xrandr",
    "xorg-xwayland",
    "zenity",
];

const OURS: &str = "segos-linux";

/// What of Artix's is not needed beside it: a maker of initramfs, and the
/// window in which KDE signs in to web accounts, which would bring a second
/// browser along (qt6-webengine, 280 MB). Who wants that installs signon-ui.
const PROVIDES: [&str; 2] = ["initramfs", "signon-ui"];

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
    // Plasma's looks are drawn by the desktop's own program.
    let share = tree.join("usr/share");
    run(Command::new(bin.join("segdesk"))
        .arg("--plasma")
        .arg(&share))?;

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
"
    );
    for p in PROVIDES {
        info.push_str(&format!("provides = {p}\n"));
    }
    for n in NEEDS.iter().chain(PLASMA) {
        info.push_str(&format!("depend = {n}\n"));
    }
    // Settings that people may have changed are kept.
    for f in ["segdesk/apps", "segdesk/start", "xdg/mimeapps.list"] {
        info.push_str(&format!("backup = etc/{f}\n"));
    }
    // The key that updates of SegOS itself are signed with.
    if let Some(k) = release::key()? {
        let der = [&DER[..], &ed25519::public(&k)].concat();
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            base64(&der)
        );
        write(&tree.join("usr/share/segos/update.pem"), pem)?;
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

/// What an Ed25519 public key begins with in OpenSSL's files.
const DER: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn base64(data: &[u8]) -> String {
    const SIGNS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (0..3).fold(0, |n, i| n << 8 | *c.get(i).unwrap_or(&0) as usize);
        for i in 0..4 {
            s.push(match i <= c.len() {
                true => SIGNS[n >> (18 - 6 * i) & 63] as char,
                false => '=',
            });
        }
    }
    s
}

/// `target/linux-update`: our package, and the signed list that names it,
/// which segos-update looks for.
pub fn update() -> Result<(), String> {
    let key = release::key()?.ok_or("linux-update needs SEGOS_UPDATE_KEY")?;
    let our = package()?;
    let data = super::read(&our)?;
    let version = format!("{}-1", include_str!("../../linux/VERSION").trim());
    let list = format!("{OURS} {version} {}\n", segupdate::hash(&data));
    let out = root().join("target/linux-update");
    let _ = std::fs::remove_dir_all(&out);
    write(&out.join("segos-linux.list"), &list)?;
    let sig = ed25519::sign(&key, list.as_bytes());
    write(&out.join("segos-linux.list.sig"), sig)?;
    let name = format!("segos-linux-{version}-x86_64.pkg.tar.zst");
    write(&out.join(name), data)?;
    println!("xtask: the update to {version} is in {}", out.display());
    Ok(())
}

/// `target/segos-linux.iso`.
pub fn iso() -> Result<PathBuf, String> {
    let work = work();
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let our = package()?;
    let packages = artix::with_lists(|mut packages| {
        // It makes the initramfs: none of Artix's makers of one is needed.
        let mut ours = Desc::new();
        ours.insert("PROVIDES".into(), PROVIDES.map(String::from).into());
        for p in PROVIDES {
            packages.remove(p);
        }
        packages.insert(OURS.into(), ("", ours));
        let all = [PACKAGES, NEEDS, PLASMA, artix::BASE, &[OURS]].concat();
        let mut files = artix::with_dependencies(&packages, &all)?;
        files.remove(OURS);
        artix::download(&files)?;
        Ok(packages)
    })?;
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
    let names = PACKAGES.iter().chain(PLASMA).map(Path::new);
    let names: Vec<&Path> = names.collect();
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
    // (One for trying things is larger, and is not released.)
    if len >= 2 << 30 && level != "3" {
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

/// The test's password, and the one that it changes it to.
const PASSWORD: &str = "correct horse";
const NEW: &str = "battery staple 9";

/// The disc in QEMU: it starts, SegOS's desktop runs on it, it installs on
/// an empty disk, and that starts on its own.
pub fn test(iso: &Path) -> Result<(), String> {
    let disk = root().join("target/linux/disk.img");
    let _ = std::fs::remove_file(&disk);
    std::fs::File::create(&disk)
        .and_then(|f| f.set_len(24 << 30))
        .map_err(|e| e.to_string())?;
    let machine = |more: &[String]| {
        let mut args: Vec<String> = ["-m", "3G", "-vga", "none", "-device", "virtio-gpu-pci"]
            .map(String::from)
            .into();
        args.push("-drive".into());
        args.push(format!("if=virtio,format=raw,file={}", disk.display()));
        args.extend(crate::sound_card());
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
        light(m)?;
        accounts(m, true)?;
        sound(m)?;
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
        // Wi-Fi's service, the clock's, and what lists the cards.
        m.run(
            "pidof iwd >/dev/null && pidof chronyd >/dev/null && lspci | grep -q . && \
             echo SERVICES-$((6*7))",
            "SERVICES-42",
            30,
        )?;
        m.run("wc -c < /etc/machine-id", "33", 30)?;
        // What it says is in a file, not over the screen.
        m.run(
            "for i in $(seq 60); do pidof ModemManager > /dev/null && break; sleep 1; done; \
             echo MODEMS-$(sudo grep -c . /var/log/ModemManager.log > /dev/null; echo $(($? < 2)))",
            "MODEMS-1",
            90,
        )?;
        // pacman trusts Artix's packagers: it checks a package's signature.
        m.run(
            "for i in $(seq 150); do [ -e /etc/pacman.d/gnupg/segos-ready ] && break; sleep 2; \
             done; sudo pacman-key --list-keys 2>/dev/null | grep -c '\\[ *full *\\]' | \
             awk '{ print ($1 > 5) ? \"TRUST\" \"ED\" : \"NOT\" }'",
            "TRUSTED",
            330,
        )?;
        m.run("ping -c 1 -W 10 10.0.2.2", " 0% packet loss", 30)
    };

    let cd = ["-cdrom".to_string(), iso.display().to_string()];
    let mut m = machine(&cd)?;
    m.wait("(automatic login)", 300)?;
    m.wait("$", 60)?;
    look(&mut m)?;
    m.run(
        &format!(
            "sudo SEGINSTALL_PASSWORD='{PASSWORD}' seginstall --auto /dev/vda segos-box; \
             echo INSTALLED-$?"
        ),
        // (Not its 100 %: sudo swallows what is typed until it ends.)
        "INSTALLED-0",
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
    // 8 GB of swap, compressed memory first; and another amount, chosen
    // without a password, but nothing else.
    let swap = "awk '/^SwapTotal/ { printf \"SWAP-%.0f\\n\", $2 / 1048576 }' /proc/meminfo";
    m.run(swap, "SWAP-8", 30)?;
    m.run(
        "swapon --show=NAME --noheadings | tr '\\n' ' '; echo",
        "/swapfile",
        30,
    )?;
    m.run(
        "swapon --show=NAME --noheadings | tr '\\n' ' '; echo",
        "/dev/zram0",
        30,
    )?;
    m.run(
        "sudo -k; sudo -n /usr/lib/segos/memory set 5; echo SET-$?",
        "SET-0",
        60,
    )?;
    m.run(swap, "SWAP-5", 30)?;
    m.run(
        "sudo -n /usr/lib/segos/memory stop 2>/dev/null; echo OTHER-$?",
        "OTHER-1",
        30,
    )?;
    // The quick part of the swap is there after the change, too; and the
    // system's own check finds nothing wrong with what this machine has.
    m.run(
        "echo QUICK-$(grep -c zram0 /proc/swaps)-$(cat /sys/module/zswap/parameters/enabled)",
        "QUICK-1-N",
        30,
    )?;
    m.run(
        "segos-check > /tmp/check; grep -A2 BAD /tmp/check; \
         echo CHECK-$(grep -cE 'OK .*(ntsync|All that should|package needs|file is missing)' /tmp/check)",
        "CHECK-4",
        240,
    )?;
    // CVE-2026-136270: with an older glibc any program can become root. The
    // mended one has its loader take this variable away from such programs.
    let mended = m.run(
        "echo GLIBC-$(grep -c OUTPUT_CHARSET /usr/lib/ld-linux-x86-64.so.2)-$(\
         pacman -Q glibc | tr ' ' =) E\"ND\"",
        " END",
        30,
    )?;
    if mended.contains("GLIBC-0") {
        println!("::warning::Artix's glibc still has CVE-2026-136270: do not release this disc");
    }
    // Title bars that programs draw have all their buttons, and what Hyprland
    // and niri start with is here.
    m.run(
        "gsettings get org.gnome.desktop.wm.preferences button-layout",
        "minimize,maximize,close",
        30,
    )?;
    // What the system is, beside its own logo.
    m.run(
        "fastfetch --pipe false > /tmp/ff; echo LOGO-$(grep -c '38;2;255;122;61.*▄▄▄▄▄▄▄▄▄▄' /tmp/ff)-$(\
         grep -ac 'SegOS Linux' /tmp/ff)",
        "LOGO-3-1",
        60,
    )?;
    m.run(
        "echo OTHERS-$(ls /etc/xdg/hypr/hyprland.lua /etc/niri/config.kdl /etc/segdesk/waybar.* \
         /usr/lib/segos/around /usr/lib/segos/leave /usr/lib/segos/layouts | wc -l)",
        "OTHERS-7",
        30,
    )?;
    // Logging in as people do: with the password, on the screen. Then the
    // screen is locked, and the password opens it again.
    crate::type_usb(&format!("{PASSWORD}\n"))?;
    light(&mut m)?;
    m.run(
        "sleep 5; loginctl lock-session $(loginctl list-sessions --no-legend | \
         awk '/seat0/ { print $1; exit }'); \
         for i in $(seq 60); do pidof kscreenlocker_greet > /dev/null && break; sleep 1; done; \
         sleep 30; echo LOCKED-$(pidof kscreenlocker_greet | wc -w)",
        "LOCKED-1",
        120,
    )?;
    // Any key brings up the field, for ten seconds. KDE drops a password that
    // comes before its check has started, which these quick keys can manage:
    // then it is typed again, as a person would.
    let mut open = false;
    for _ in 0..3 {
        crate::send_key("shift")?;
        std::thread::sleep(std::time::Duration::from_secs(6));
        crate::send_keys(&["ctrl", "a"])?;
        crate::type_usb(&format!("{PASSWORD}\n"))?;
        let said = m.run(
            "for i in $(seq 20); do pidof kscreenlocker_greet > /dev/null || break; sleep 1; done; \
             echo OPEN-$(pidof kscreenlocker_greet | wc -w)-$(pidof -s segbar | wc -w)-SEEN-$((6*7))",
            "SEEN-42",
            60,
        )?;
        open = said.contains("OPEN-0-1");
        if open {
            break;
        }
    }
    if !open {
        return Err("the password does not open the locked screen".into());
    }
    windows(&mut m)?;
    // The clock's place, without a password, and only one that exists.
    m.run(
        "sudo -n /usr/lib/segos/zone set Asia/Dubai; echo ZONE$(date +%z)",
        "ZONE+0400",
        30,
    )?;
    m.run(
        "sudo -n /usr/lib/segos/zone set ../../../etc/shadow 2> /dev/null; echo NOZONE-$?",
        "NOZONE-2",
        30,
    )?;
    // Another password, in the way of all Linuxes: it opens the desktop and
    // the accounts that were saved with the old one. And the whole Plasma.
    accounts(&mut m, true)?;
    let takes = memory(&mut m, PASSWORD)?;
    light_works(&mut m)?;
    m.run(
        &format!("printf '{PASSWORD}\\n{NEW}\\n{NEW}\\n' | passwd; echo PASSWD-$?"),
        "PASSWD-0",
        60,
    )?;
    m.run(
        "mkdir -p ~/.config/segdesk; echo plasma > ~/.config/segdesk/session; \
         gdbus call --session -d org.kde.Shutdown -o /Shutdown -m org.kde.Shutdown.logout; \
         for i in $(seq 90); do pidof kwin_wayland > /dev/null || break; sleep 1; done; sleep 15; \
         echo OUT-$(pidof kwin_wayland | wc -w)",
        "OUT-0",
        150,
    )?;
    crate::type_usb(&format!("{NEW}\n"))?;
    plasma(&mut m)?;
    let whole = memory(&mut m, NEW)?;
    println!("xtask: Plasma takes {whole} MB of memory, the light one {takes} MB");
    if takes * 10 > whole * 8 {
        return Err("the light desktop is not light".into());
    }
    accounts(&mut m, false)?;
    windows(&mut m)?;
    m.run(
        &format!("echo '{NEW}' | sudo -S segos-initramfs; echo MADE-$?"),
        "MADE-0",
        120,
    )?;
    m.power_off("sudo shutdown -p")?;
    let _ = std::fs::remove_file(&disk);
    gears(iso)?;
    println!("xtask: the Linux edition starts, installs, starts again and draws in 3D");
    Ok(())
}

/// Waits for the desktop that has `shell`, and has the shell on the serial
/// port speak to it.
fn desktop(m: &mut Machine, shell: &str) -> Result<(), String> {
    let wait = format!(
        "for i in $(seq 240); do P=$(pidof -s {shell}) && [ -n \"$(tr '\\0' '\\n' < \
         /proc/$P/environ 2>/dev/null | grep ^DISPLAY=)\" ] && break; sleep 1; done; \
         while IFS= read -r l; do export \"$l\"; done < <(tr '\\0' '\\n' < /proc/$P/environ | \
         grep -E '^(WAYLAND_DISPLAY|DISPLAY|XAUTHORITY|DBUS_SESSION_BUS_ADDRESS|XDG_[A-Z_]*)='); \
         echo ON-$XDG_CURRENT_DESKTOP-$XDG_SESSION_DESKTOP"
    );
    m.run(&wait, "ON-KDE", 300).map(|_| ())
}

/// A program saves an account (`new`), and has it again, without a question:
/// it is behind the login password, and no file has it in plain words.
fn accounts(m: &mut Machine, new: bool) -> Result<(), String> {
    let save = "printf s3cret | timeout 20 secret-tool store --label=Test app segos-test; ";
    let ask = "echo SAVED-$(timeout 20 secret-tool lookup app segos-test)-$(cat \
               ~/.local/share/keyrings/* | grep -c s3cret)";
    let all = format!("{}{ask}", if new { save } else { "" });
    m.run(&all, "SAVED-s3cret-0", 60).map(|_| ())
}

/// The memory that all programs take, in MB: each one's own, and its part of
/// what several have. Only root is told of KWin's, which is much of it.
/// It is asked until it stays as it is: a desktop is not done with starting
/// when its first window shows.
pub fn memory(m: &mut Machine, password: &str) -> Result<u32, String> {
    let mut last = memory_now(m, password)?;
    for _ in 0..8 {
        let now = memory_now(m, password)?;
        if now.abs_diff(last) * 50 <= last {
            return Ok(now);
        }
        last = now;
    }
    Ok(last)
}

fn memory_now(m: &mut Machine, password: &str) -> Result<u32, String> {
    let said = m.run(
        &format!(
            "sleep 20; echo TAKES-$(echo '{password}' | sudo -S bash -c \
             'cat /proc/[0-9]*/smaps_rollup' 2>/dev/null | \
             awk '/^Pss:/ {{ s += $2 }} END {{ print int(s / 1024) }}')-MB"
        ),
        "-MB",
        90,
    )?;
    let n = said
        .rsplit("TAKES-")
        .next()
        .and_then(|s| s.split('-').next());
    n.and_then(|n| n.parse().ok())
        .ok_or(format!("how much memory is that? {said}"))
}

/// Waits for the usual desktop: the light one, with a taskbar of ours.
fn light(m: &mut Machine) -> Result<(), String> {
    desktop(m, "segbar")?;
    m.run(
        "echo LIGHT-$XDG_SESSION_DESKTOP-$(pidof plasmashell kactivitymanagerd \
         xdg-desktop-portal-gtk ksecretd | wc -w)",
        "LIGHT-segos-light-0",
        30,
    )?;
    // Programs of KDE and others are dark beside the dark taskbar.
    m.run(
        "echo LOOK-$(kreadconfig6 --group General --key ColorScheme)-$(gdbus call --session \
         -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop \
         -m org.freedesktop.portal.Settings.Read org.freedesktop.appearance color-scheme \
         | tr -dc '0-9 ' | awk '{ print $NF }')",
        "LOOK-SegosPixel-1",
        60,
    )?;
    // They follow a look that is chosen while they run, and back.
    for (mode, scheme, dark) in [("light", "SegosPixelLight", 2), ("dark", "SegosPixel", 1)] {
        m.run(
            &format!(
                "segos-theme {mode}; for i in $(seq 60); do \
                 L=$(kreadconfig6 --group General --key ColorScheme)-$(gdbus call --session \
                 -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop \
                 -m org.freedesktop.portal.Settings.Read org.freedesktop.appearance color-scheme \
                 | tr -dc '0-9 ' | awk '{{ print $NF }}'); \
                 [ $L = {scheme}-{dark} ] && break; sleep 1; done; echo NOW-$L"
            ),
            &format!("NOW-{scheme}-{dark}"),
            90,
        )?;
    }
    // What a browser asks for to show a download: our file manager answers.
    m.run(
        "echo hi > ~/shown.txt; gdbus call --session -d org.freedesktop.FileManager1 \
         -o /org/freedesktop/FileManager1 -m org.freedesktop.FileManager1.ShowItems \
         \"['file://$HOME/shown.txt']\" ''; sleep 2; \
         echo SHOWN-$(xdg-mime query default inode/directory)-$(pgrep -f 'segfiles --select' | wc -l); \
         pkill segfiles; rm ~/shown.txt",
        "SHOWN-segfiles.desktop-1",
        60,
    )?;
    // Every program in its menu has a picture.
    m.run(
        "segbar --icons | grep ^NONE; echo ICONS-$(segbar --icons | grep -c ^NONE)-$(( \
         $(segbar --icons | grep -c ^OK) > 15 ))",
        "ICONS-0-1",
        60,
    )
    .map(|_| ())
}

fn light_works(m: &mut Machine) -> Result<(), String> {
    // What was copied is still there when its program is not.
    m.run(
        "printf kept | wl-copy; sleep 3; pkill wl-copy; sleep 3; \
         echo PASTE-$(timeout 10 wl-paste -n)-$(pidof wl-copy | wc -w)",
        "PASTE-kept-0",
        60,
    )?;
    // The terminal pastes a lot of text, to a program that writes it back,
    // and nothing of it is lost.
    m.run(
        "seq -f 'line %05g of what is pasted at once' 4000 > /tmp/much; wl-copy < /tmp/much; \
         (segterm -e sh -c 'cat > /tmp/got' > /dev/null 2>&1 &); \
         for i in $(seq 30); do pidof segterm > /dev/null && break; sleep 1; done; \
         sleep 5; echo TERM-$(pidof segterm | wc -w)",
        "TERM-1",
        60,
    )?;
    crate::send_keys(&["ctrl", "shift", "v"])?;
    m.run(
        "for i in $(seq 60); do cmp -s /tmp/much /tmp/got && break; sleep 1; done; \
         cmp /tmp/much /tmp/got && echo MUCH-$((6*7)); pkill segterm; rm /tmp/much /tmp/got",
        "MUCH-42",
        90,
    )?;
    // While nothing happens, the taskbar does nothing (in hundredths of
    // seconds, of ten).
    m.run(
        "t() { for p in $(pidof segbar); do cat /proc/$p/stat; done | \
         awk '{ s += $14 + $15 } END { print s }'; }; A=$(t); sleep 10; B=$(t); \
         echo \"busy: $((B - A))\"; [ $((B - A)) -lt 50 ] && echo RESTS-$((6*7))",
        "RESTS-42",
        60,
    )?;
    // Its menu opens with its key, finds a program and starts it.
    crate::send_key("meta_l")?;
    std::thread::sleep(std::time::Duration::from_secs(5));
    crate::type_usb("calcu\n")?;
    m.run(
        "for i in $(seq 30); do pidof segcalc > /dev/null && break; sleep 1; done; \
         echo MENU-$(pidof segcalc | wc -w); pkill segcalc",
        "MENU-1",
        60,
    )
    .map(|_| ())
}

/// Waits for Plasma.
fn plasma(m: &mut Machine) -> Result<(), String> {
    desktop(m, "plasmashell")?;
    // The taskbar with its four programs, from SegOS's look.
    m.run(
        "for i in $(seq 60); do grep -q 'launchers=.*filemanager.*firefox.*steam.*segterm' \
         ~/.config/plasma-org.kde.plasma.desktop-appletsrc 2>/dev/null && break; sleep 1; done; \
         echo BAR-$(grep -c ^launchers= ~/.config/plasma-org.kde.plasma.desktop-appletsrc)-$(cat \
         ~/.config/kdedefaults/package)",
        "BAR-1-org.segos.",
        90,
    )?;
    Ok(())
}

/// Something is heard from the loudspeakers, and the microphone hears the
/// tone that the test's machine has for one.
fn sound(m: &mut Machine) -> Result<(), String> {
    m.run(
        "for i in $(seq 60); do wpctl inspect @DEFAULT_AUDIO_SINK@ 2>/dev/null | \
         grep -q 'alsa_output' && break; sleep 1; done; \
         timeout 30 pw-play /usr/share/sounds/ocean/stereo/bell.oga; echo PLAYED-$?",
        "PLAYED-0",
        120,
    )?;
    let heard = super::read(&root().join("target/audio.wav"))?;
    let samples = heard
        .get(44..)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter();
    let loudest = samples.map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs());
    let loudest = loudest.max().unwrap_or(0);
    println!("xtask: the loudspeakers' loudest: {loudest}");
    if loudest < 1000 {
        return Err("nothing was heard from the loudspeakers".into());
    }
    if crate::audio_input().is_some() {
        m.run(
            "timeout 6 pw-record --rate 48000 --channels 1 --format s16 /tmp/mic.wav; \
             od -An -v -w2 -td2 -j 9000 /tmp/mic.wav | awk '$1 > m { m = $1 } \
             END { print \"MIC-\" (m > 1000 ? \"HEARS\" : m) }'",
            "MIC-HEARS",
            60,
        )?;
    }
    Ok(())
}

/// SegOS's own windows go on answering in Plasma: every digit typed into the
/// calculator is another picture of it.
fn windows(m: &mut Machine) -> Result<(), String> {
    m.run(
        "{ segcalc > /dev/null 2>&1 & }; sleep 10; echo CALC-$(pidof segcalc | wc -w)",
        "CALC-1",
        60,
    )?;
    for n in 1..=4 {
        if n > 1 {
            crate::send_key("7")?;
        }
        let shot = format!(
            "sleep 3; timeout 60 segshot --window --out /tmp/calc{n}.ppm; \
             echo SHOT{n}-$(ls /tmp/calc{n}.ppm | wc -l)"
        );
        m.run(&shot, &format!("SHOT{n}-1"), 90)?;
    }
    m.run(
        "pkill segcalc; echo DIGITS-$(md5sum /tmp/calc?.ppm | cut -c1-32 | sort -u | wc -l)",
        "DIGITS-4",
        30,
    )?;
    Ok(())
}

/// Starts the disc with a 3D card, runs an OpenGL program there and looks
/// for what it draws in the desktop's own picture of the screen.
fn gears(iso: &Path) -> Result<(), String> {
    let program = ["glxgears.x86_64-linux-gnu", "glxgears"]
        .map(|n| Path::new("/usr/bin").join(n))
        .into_iter()
        .find(|p| p.exists())
        .ok_or("no glxgears (Ubuntu's package mesa-utils)")?;
    let args = [
        "-m",
        "3G",
        "-vga",
        "none",
        "-device",
        "virtio-vga-gl",
        "-display",
        "sdl,gl=on",
        "-cdrom",
        &iso.display().to_string(),
        "-drive",
        &format!(
            "if=virtio,format=raw,readonly=on,file={}",
            program.display()
        ),
    ]
    .map(String::from);
    let mut m = Machine::start(&args)?;
    m.wait("(automatic login)", 300)?;
    m.wait("$", 60)?;
    m.run(
        "PS1=; stty -echo cols 200; echo READY-$((6*7))",
        "READY-42",
        30,
    )?;
    light(&mut m)?;
    m.run(
        "sudo cat /dev/vda > /tmp/gears; chmod +x /tmp/gears; \
         { /tmp/gears -info > /tmp/said 2>&1 & }; \
         for i in $(seq 90); do grep -q 'frames in' /tmp/said && break; sleep 1; done; \
         grep -o '= virgl' /tmp/said",
        "= virgl",
        180,
    )?;
    // Two pictures of the screen, as the Print key makes them: the faces of
    // the gears each have one colour, and they turn.
    m.run(
        "for n in 1 2; do timeout 60 segshot --screen --out /tmp/shot$n.ppm; sleep 2; \
         done; echo SHOTS-$(ls /tmp/shot?.ppm | wc -l)",
        "SHOTS-2",
        150,
    )?;
    m.run(
        "for f in /tmp/shot?.ppm; do od -An -v -tx1 $f | tr -d ' \\n' > /tmp/shot; \
         for c in c11800 00c130 3030f2; do grep -c $c$c$c$c /tmp/shot; done; done | \
         tr -d '\\n' | sed 's/^/FACES-/'; echo",
        "FACES-111111",
        60,
    )?;
    m.run(
        "echo PICTURES-$(md5sum /tmp/shot?.ppm | cut -c1-32 | sort -u | wc -l)",
        "PICTURES-2",
        30,
    )?;
    m.power_off("sudo shutdown -p")
}
