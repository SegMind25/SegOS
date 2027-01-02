//! `cargo xtask`: builds segboot, the kernel and the userland programs,
//! writes a bootable GPT disk image, runs it in QEMU.
//!
//! Only the Rust standard library is used: the GPT, FAT32 and cpio writers
//! are in `gpt.rs`, `fat.rs` and `cpio.rs`. The userland programs are
//! ordinary Linux programs, built with musl-gcc exactly as a Linux user
//! would build them. Running needs qemu-system-x86_64 and OVMF.

mod arch;
mod artix;
mod bench;
mod cpio;
mod desktop;
mod fat;
mod firefox;
mod firmware;
mod glibc;
mod gpt;
mod install;
mod iso;
mod linux;
mod nettest;
mod release;
mod secureboot;
mod userland;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

const USAGE: &str = "\
usage: cargo xtask <command> [options]

commands:
  build     build segboot and the kernel
  image     build and write a bootable disk image (target/segos.img)
  iso       build the live and install disc (target/segos.iso): boots as
            a CD/DVD or written to a USB stick, runs the desktop and the
            installer
  linux-iso  build the disc of the edition on the Linux kernel, with Artix
            Linux's packages (target/segos-linux.iso; takes root)
  linux-update  build what that edition updates itself from (needs
            SEGOS_UPDATE_KEY)
  test-linux build that disc, start it in QEMU, install from it, and start
            what it installed
  run       build the image and boot it in QEMU (serial on this terminal)
  test      check the userland tests on this Linux machine, boot the kernel
            test suite in QEMU, then boot SegOS and type commands into its
            shell over the serial port; fail if anything fails
  bench [kernel|linux]  start both systems in QEMU, or one, and measure them
            (target/bench.txt; with --release)
  release   build the disc, and next to it in target/release-files what
            installed systems update from (needs SEGOS_UPDATE_KEY)
  key FILE  make the secret key that signs updates
  boot-key FILE  make the secret key and certificate for Secure Boot
  test-install  build the disc, install from it on an empty disk in QEMU,
            check the result with e2fsck, boot it and update it
  test-secure-boot  boot on firmware with Secure Boot on, which must
            start what is signed and refuse what is changed

options:
  --release        optimised build
  --headless       no QEMU window (run)
  --kernel <ELF>   put this in the image instead of building segkernel

environment:
  OVMF      path to OVMF.fd (default: where Ubuntu or Arch puts it)
  MUSL_GCC  the musl C compiler (default musl-gcc)
  BUSYBOX   a statically linked x86-64 busybox (default: Ubuntu's
            busybox-static, downloaded with apt-get into target/busybox)
  SEGOS_REUSE_ROOTFS  keep target/rootfs.img from the last build (kernel work)
  SEGOS_NO_FIREFOX    leave Firefox off the root disk
  SEGOS_NO_ARTIX      leave Artix Linux's pacman off (making it takes root)
  SEGOS_NO_FIRMWARE   leave the processors' microcode updates and the names
                      of PCI devices off (they come with apt-get)
  SEGOS_UPDATE_KEY    the secret key's file: the images trust updates that
                      it signed (without it they cannot update)
  SEGOS_BOOT_KEY      the Secure Boot key's file: signs the bootloader, the
                      kernel and the initramfs
  SEGOS_VERSION       the version, a number (default: the commit's date)
  XTASK_SKIP_HOST     skip `test`'s cross-check on this Linux machine
  XTASK_SKIP_GPU      skip `test`'s virtio-gpu session (QEMU without it)
  XTASK_ONLY          skip `test`'s kernel tests and run only the shell
                      session's commands containing this text, or the
                      session with Intel's graphics (intel); or, for
                      `test-install`, only its part next to Windows
                      (windows) or without a serial port (laptop)

The image is a GPT disk with one FAT32 EFI system partition holding
segboot, the kernel and the initramfs (userland/ built with musl); write it
to a USB stick with e.g. `dd if=target/segos.img of=/dev/sdX bs=4M`.
";

/// isa-debug-exit maps the kernel's success code 0x10 to (0x10 << 1) | 1.
const QEMU_TEST_SUCCESS: i32 = 33;
/// UEFI firmware in one file, as Ubuntu and as Arch package it.
const OVMF_PATHS: [&str; 3] = [
    "/usr/share/ovmf/OVMF.fd",
    "/usr/share/edk2/x64/OVMF.4m.fd",
    "/usr/share/edk2/x64/OVMF.fd",
];
const TEST_TIMEOUT: Duration = Duration::from_secs(300);

/// Disk layout: 1 MiB before the ESP (GPT, alignment), 64 MiB ESP, 1 MiB
/// after it (backup GPT).
const ESP_FIRST_LBA: u64 = 2048;
const ESP_SECTORS: u64 = 64 * 1024 * 1024 / gpt::SECTOR;
const DISK_SECTORS: u64 = ESP_FIRST_LBA + ESP_SECTORS + 2048;

/// The kernels there are: the one people get, the one that tests itself, and
/// the one with Intel's graphics in software.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kernel {
    Normal,
    Tests,
    GpuModel,
}

impl Kernel {
    /// Its feature, and the directory it is built in: switching features
    /// must not rebuild the normal kernel.
    fn feature(self) -> Option<(&'static str, &'static str)> {
        match self {
            Kernel::Normal => None,
            Kernel::Tests => Some(("ktest", "target/ktest")),
            Kernel::GpuModel => Some(("gpu-model", "target/gpu-model")),
        }
    }

    fn image(self) -> &'static str {
        match self {
            Kernel::Normal => "segos.img",
            Kernel::Tests => "segos-test.img",
            Kernel::GpuModel => "segos-gpu.img",
        }
    }
}

struct Opts {
    release: bool,
    headless: bool,
    kernel: Option<PathBuf>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprint!("{USAGE}");
        return ExitCode::FAILURE;
    };
    if let ("key", [_, file]) = (cmd.as_str(), &args[..]) {
        return match release::new_key(Path::new(file)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("xtask: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let ("boot-key", [_, file]) = (cmd.as_str(), &args[..]) {
        return match secureboot::new_key(Path::new(file)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("xtask: {e}");
                ExitCode::FAILURE
            }
        };
    }
    // (`bench` may have the system's name after it.)
    let which = args
        .get(1)
        .filter(|a| cmd == "bench" && !a.starts_with('-'));
    let result = parse_opts(&args[1 + which.is_some() as usize..]).and_then(|opts| match cmd.as_str() {
        "build" => build_all(&opts, Kernel::Normal).map(|_| ()),
        "image" => image(&opts, Kernel::Normal).map(|img| println!("{}", img.display())),
        "iso" => iso(&opts).map(|iso| println!("{}", iso.display())),
        "test-linux" => linux::iso().and_then(|iso| linux::test(&iso)),
        "linux-update" => linux::update(),
        "linux-iso" => linux::iso().map(|iso| println!("{}", iso.display())),
        "test-install" => release::test_key().and_then(|key| {
            release::use_key(&key);
            iso(&opts).and_then(|iso| install::test(&iso, &opts))
        }),
        "bench" => bench::run(&opts, which.map(String::as_str)),
        "test-secure-boot" => secureboot::test(&opts),
        "release" => release(&opts).map(|dir| println!("{}", dir.display())),
        "run" => image(&opts, Kernel::Normal).and_then(|img| run(&img, &opts)),
        "test" => userland::build()
            .and_then(|u| {
                // XTASK_SKIP_HOST: skip the cross-check against this Linux
                // machine and go straight to SegOS. For build machines whose
                // kernel or resource limits differ from the ones the
                // .expected files were made on (e.g. io_uring clamped by
                // RLIMIT_MEMLOCK, or a newer /proc namespace layout).
                if std::env::var_os("XTASK_SKIP_HOST").is_some() {
                    println!(
                        "xtask: XTASK_SKIP_HOST is set, skipping the host check of the userland tests"
                    );
                    Ok(())
                } else {
                    userland::check_on_host(&u)
                }
            })
            .and_then(|()| image(&opts, Kernel::Tests))
            // XTASK_ONLY=<text>: no kernel tests, and only the shell
            // session's commands that contain <text> (for debugging one).
            .and_then(|img| match std::env::var_os("XTASK_ONLY") {
                Some(_) => Ok(()),
                None => test(&img),
            })
            .and_then(|()| image(&opts, Kernel::Normal))
            // XTASK_SKIP_GPU: skip the virtio-gpu check when the host's
            // QEMU has no virtio-gpu device (some builds leave it out).
            .and_then(|img| {
                if std::env::var_os("XTASK_ONLY").is_some_and(|o| o == "intel") {
                    Ok(img)
                } else if std::env::var_os("XTASK_SKIP_GPU").is_some() {
                    println!("xtask: XTASK_SKIP_GPU is set, skipping the virtio-gpu session");
                    Ok(img)
                } else {
                    gpu_session(&img)?;
                    gl_session(&img).map(|()| img)
                }
            })
            .and_then(|img| intel_session(&opts).map(|()| img))
            .and_then(|img| match std::env::var_os("XTASK_ONLY") {
                Some(only) if only == "intel" => Ok(()),
                _ => shell_session(&img),
            }),
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut opts = Opts {
        release: false,
        headless: false,
        kernel: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--release" => opts.release = true,
            "--headless" => opts.headless = true,
            "--kernel" => {
                let p = it.next().ok_or("--kernel needs a path")?;
                opts.kernel = Some(PathBuf::from(p));
            }
            other => return Err(format!("unknown option `{other}`\n\n{USAGE}")),
        }
    }
    Ok(opts)
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn status(cmd: &mut Command) -> Result<(), String> {
    let s = cmd
        .status()
        .map_err(|e| format!("cannot run {:?}: {e}", cmd.get_program()))?;
    if s.success() {
        Ok(())
    } else {
        Err(format!("{cmd:?} failed: {s}"))
    }
}

fn cargo() -> Command {
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(root());
    // The images are made of what is in target/, wherever else the caller
    // has cargo build.
    cmd.env_remove("CARGO_TARGET_DIR");
    cmd
}

fn profile(opts: &Opts) -> &'static str {
    if opts.release { "release" } else { "debug" }
}

fn build_bootloader(opts: &Opts) -> Result<PathBuf, String> {
    let mut cmd = cargo();
    cmd.args([
        "build",
        "--package",
        "segboot",
        "--target",
        "x86_64-unknown-uefi",
    ]);
    if opts.release {
        cmd.arg("--release");
    }
    match secureboot::public()? {
        Some(key) => cmd.env("SEGOS_BOOT_PUBLIC", key),
        None => cmd.env_remove("SEGOS_BOOT_PUBLIC"),
    };
    status(&mut cmd)?;
    Ok(root()
        .join("target/x86_64-unknown-uefi")
        .join(profile(opts))
        .join("segboot.efi"))
}

fn build_kernel(opts: &Opts, which: Kernel) -> Result<PathBuf, String> {
    if let Some(k) = &opts.kernel {
        return Ok(k.clone());
    }
    let mut cmd = cargo();
    cmd.args([
        "build",
        "--package",
        "segkernel",
        "--target",
        "x86_64-unknown-none",
    ]);
    if opts.release {
        cmd.arg("--release");
    }
    if let Some((feature, dir)) = which.feature() {
        cmd.args(["--features", feature, "--target-dir", dir]);
    }
    status(&mut cmd)?;
    let dir = which.feature().map_or("target", |f| f.1);
    Ok(root()
        .join(dir)
        .join("x86_64-unknown-none")
        .join(profile(opts))
        .join("segkernel"))
}

/// Builds segboot and the kernel; returns (bootloader, kernel).
fn build_all(opts: &Opts, which: Kernel) -> Result<(PathBuf, PathBuf), String> {
    Ok((build_bootloader(opts)?, build_kernel(opts, which)?))
}

fn random_bytes<const N: usize>() -> [u8; N] {
    // RandomState is seeded from the OS's random source.
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(0);
        chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
    }
    out
}

fn read(p: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))
}

fn image(opts: &Opts, which: Kernel) -> Result<PathBuf, String> {
    let (bootloader, kernel) = build_all(opts, which)?;
    let files = boot_files(&bootloader, &kernel)?;
    let path = root().join("target").join(which.image());
    let disk = disk_image(&files)?;
    std::fs::write(&path, disk).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

/// The kernel as it goes on disks: its debug information, five times its
/// size, stays in target/ (updates need room for two kernels).
fn without_debug_info(kernel: &Path) -> Result<Vec<u8>, String> {
    let out = root().join("target/segkernel.stripped");
    status(
        Command::new("objcopy")
            .arg("--strip-debug")
            .arg(kernel)
            .arg(&out),
    )?;
    read(&out)
}

/// The boot partition's files; builds the root disk too.
fn boot_files(bootloader: &Path, kernel: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let u = userland::build()?;
    if std::env::var_os("SEGOS_REUSE_ROOTFS").is_none()
        || !root().join("target/rootfs.img").exists()
    {
        root_disk(&u)?;
    }
    boot_partition(&u, bootloader, without_debug_info(kernel)?)
}

/// The boot partition's files, signed if there is a key.
fn boot_partition(
    u: &userland::Userland,
    bootloader: &Path,
    kernel: Vec<u8>,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files = vec![
        ("EFI/BOOT/BOOTX64.EFI".to_string(), read(bootloader)?),
        ("boot/segkernel".to_string(), kernel),
        ("boot/initramfs".to_string(), userland::initramfs(u)?),
    ];
    files.extend(firmware::microcode()?);
    secureboot::sign(&mut files)?;
    Ok(files)
}

/// `target/release-files`: the disc and the update of the same system.
fn release(opts: &Opts) -> Result<PathBuf, String> {
    let key = release::key()?.ok_or("release needs SEGOS_UPDATE_KEY (see `cargo xtask key`)")?;
    let opts = &Opts {
        release: true,
        headless: opts.headless,
        kernel: opts.kernel.clone(),
    };
    let disc = iso(opts)?;
    let out = root().join("target/release-files");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    write_update(opts, release::version()?, &key, "-9", b"", &out)?;
    let to = out.join("segos.iso");
    std::fs::rename(&disc, &to).map_err(|e| format!("{}: {e}", to.display()))?;
    let sums = Command::new("sha256sum")
        .current_dir(&out)
        .args([
            "segos.iso",
            "segos.manifest",
            "segos.manifest.sig",
            "segos.pack",
        ])
        .output()
        .map_err(|e| format!("cannot run sha256sum: {e}"))?;
    std::fs::write(out.join("SHA256SUMS"), sums.stdout).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The update to the system built last, into `out`. `kernel_end` goes
/// after the kernel, which tests make a different one with.
fn write_update(
    opts: &Opts,
    version: u64,
    key: &[u8; 32],
    level: &str,
    kernel_end: &[u8],
    out: &Path,
) -> Result<(), String> {
    let (bootloader, kernel) = build_all(opts, Kernel::Normal)?;
    let u = userland::build()?;
    let kernel = [&without_debug_info(&kernel)?, kernel_end].concat();
    let boot = boot_partition(&u, &bootloader, kernel)?;
    let tree = root().join("target/rootfs");
    release::write(&tree, &boot, version, key, level, out)
}

/// A GPT disk with one EFI system partition holding `files`.
fn disk_image(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let sector = gpt::SECTOR as usize;
    let mut disk = vec![0u8; DISK_SECTORS as usize * sector];
    let esp = ESP_FIRST_LBA as usize * sector..(ESP_FIRST_LBA + ESP_SECTORS) as usize * sector;
    let volume_id = u32::from_le_bytes(random_bytes());
    fat::format(&mut disk[esp], ESP_FIRST_LBA as u32, volume_id, files)?;
    gpt::write(
        &mut disk,
        gpt::random_guid(random_bytes()),
        &[gpt::Partition {
            type_guid: gpt::ESP_TYPE,
            guid: gpt::random_guid(random_bytes()),
            first_lba: ESP_FIRST_LBA,
            last_lba: ESP_FIRST_LBA + ESP_SECTORS - 1,
            name: "EFI System Partition",
        }],
    )?;
    Ok(disk)
}

/// Linux file system data partition type 0FC63DAF-8483-4772-8E79-3D69D8477DE4.
const LINUX_FS_TYPE: [u8; 16] = [
    0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];
const ROOT_FIRST_LBA: u64 = 2048;

/// `target/rootfs.img`: a GPT disk with one ext4 partition holding the full
/// root file system (the same tree as the initramfs). The ext4 is made by
/// e2fsprogs' mke2fs, so SegOS's reader is checked against the real format.
fn root_disk(u: &userland::Userland) -> Result<PathBuf, String> {
    let target = root().join("target");
    let tree = target.join("rootfs");
    userland::tree(u, &tree)?;
    desktop::add(&tree)?;
    let firefox_libs = firefox::add(&tree)?;
    // The gap sweep (a shell session step): many programs, then the
    // kernel's list of what they asked for and did not get.
    let sweep = tree.join("usr/share/segos-test/gapsweep.sh");
    std::fs::create_dir_all(sweep.parent().unwrap())
        .map_err(|e| format!("{}: {e}", sweep.display()))?;
    std::fs::write(&sweep, include_str!("gapsweep.sh"))
        .map_err(|e| format!("{}: {e}", sweep.display()))?;
    desktop::add_windows(sweep.parent().unwrap())?;
    let copied = glibc::add(&tree, &firefox_libs)?;
    glibc::host_fonts(&tree)?;
    release::mark(&tree, release::version()?, release::key()?.as_ref())?;
    artix::add(&tree)?;
    // Arch Linux's disk needs the test server (its mirror and AUR).
    let _ = std::fs::remove_file(target.join("arch.img"));
    if nettest::prepare(&tree)? {
        artix::serve(&nettest::www())?;
        arch::prepare(&nettest::www(), &nettest::cert()?)?;
    }
    if copied > 0 {
        eprintln!("xtask: root disk: {copied} files of Ubuntu's glibc userland");
    }
    let part = target.join("rootfs.ext4");
    // Room for what the tests write.
    let root_sectors = make_ext4(&tree, &part, 480)?;
    let fs = read(&part)?;
    let sector = gpt::SECTOR as usize;
    let mut disk = vec![0u8; (ROOT_FIRST_LBA + root_sectors + 2048) as usize * sector];
    let start = ROOT_FIRST_LBA as usize * sector;
    disk[start..start + fs.len()].copy_from_slice(&fs);
    gpt::write(
        &mut disk,
        gpt::random_guid(random_bytes()),
        &[gpt::Partition {
            type_guid: LINUX_FS_TYPE,
            guid: gpt::random_guid(random_bytes()),
            first_lba: ROOT_FIRST_LBA,
            last_lba: ROOT_FIRST_LBA + root_sectors - 1,
            name: "SegOS root",
        }],
    )?;
    let path = target.join("rootfs.img");
    std::fs::write(&path, disk).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let _ = std::fs::remove_file(&part);
    Ok(path)
}

/// Makes the ext4 image `out` holding `tree`, with room for its files,
/// ext4's own structures and `spare_mib` more; returns its size in
/// sectors.
fn make_ext4(tree: &Path, out: &Path, spare_mib: u64) -> Result<u64, String> {
    // Its structures are the inodes, a sixtieth of it, and the journal.
    let mib = (glibc::tree_size(tree) / (1 << 20)) * 26 / 25 + 64 + spare_mib;
    let sectors = mib * 1024 * 1024 / gpt::SECTOR;
    let _ = std::fs::remove_file(out);
    status(
        Command::new("mke2fs")
            .args(["-q", "-F", "-t", "ext4", "-L", "segos-root", "-d"])
            .arg(tree)
            .arg(out)
            .arg(format!("{}k", sectors * gpt::SECTOR / 1024)),
    )?;
    own_by_root(tree, out)?;
    Ok(sectors)
}

/// Built without root, the tree's files belong to the builder, and mke2fs
/// copies that; on SegOS they are root's (Firefox, for one, does not start
/// with a home that is not its user's). debugfs edits the image's inodes.
fn own_by_root(tree: &Path, ext4: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    fn walk(dir: &Path, at: &str, script: &mut String) -> std::io::Result<()> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            // Has others' files too: see artix.rs.
            if at.is_empty() && e.file_name() == "artix" {
                continue;
            }
            let meta = e.path().symlink_metadata()?;
            let path = format!("{at}/{}", e.file_name().to_string_lossy());
            for (field, id) in [("uid", meta.uid()), ("gid", meta.gid())] {
                if id != 0 {
                    script.push_str(&format!("sif \"{path}\" {field} 0\n"));
                }
            }
            if meta.is_dir() {
                walk(&e.path(), &path, script)?;
            }
        }
        Ok(())
    }
    let mut script = String::from("sif / uid 0\nsif / gid 0\n");
    walk(tree, "", &mut script).map_err(|e| format!("{}: {e}", tree.display()))?;
    script.push_str(&artix::owners_script(tree)?);
    let file = root().join("target/owners.debugfs");
    std::fs::write(&file, script).map_err(|e| e.to_string())?;
    status(
        Command::new("debugfs")
            .args(["-w", "-f"])
            .arg(&file)
            .arg(ext4)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
}

/// `target/segos.iso`: the live and install disc (see iso.rs). Its root
/// file system is the root disk's tree marked as live (/etc/segos-live:
/// /init starts the desktop and the installer) with the installer in
/// the launcher.
fn iso(opts: &Opts) -> Result<PathBuf, String> {
    let img = image(opts, Kernel::Normal)?;
    let target = root().join("target");
    let tree = target.join("rootfs");
    release::list(&tree, release::version()?)?;
    let live = tree.join("etc/segos-live");
    let apps = tree.join("etc/segdesk/apps");
    let normal_apps = std::fs::read_to_string(&apps).map_err(|e| e.to_string())?;
    std::fs::write(&live, "SegOS live system\n").map_err(|e| e.to_string())?;
    std::fs::write(
        &apps,
        format!(
            "{}Install SegOS | seginstall | Put SegOS on this computer's disk\n",
            normal_apps
        ),
    )
    .map_err(|e| e.to_string())?;
    let ext4 = target.join("live.ext4");
    // Room for what the live session writes before /tmp and /run hold it.
    let made = make_ext4(&tree, &ext4, 96);
    let _ = std::fs::remove_file(&live);
    std::fs::write(&apps, normal_apps).map_err(|e| e.to_string())?;
    made?;
    let root_len = std::fs::metadata(&ext4).map_err(|e| e.to_string())?.len();
    let out = target.join("segos.iso");
    iso::write(
        &out,
        (&img, ESP_FIRST_LBA * gpt::SECTOR, ESP_SECTORS * gpt::SECTOR),
        (&ext4, 0, root_len),
        [
            gpt::random_guid(random_bytes()),
            gpt::random_guid(random_bytes()),
            gpt::random_guid(random_bytes()),
        ],
        iso::README,
    )?;
    let _ = std::fs::remove_file(&ext4);
    let len = std::fs::metadata(&out).map_err(|e| e.to_string())?.len();
    println!("xtask: the disc has {} MB", len / 1_000_000);
    if len >= 2 << 30 {
        eprintln!("xtask: WARNING: GitHub's releases take files of less than 2 GiB");
    }
    Ok(out)
}

/// QEMU with the machine every session uses, without disks or devices
/// but the network card.
/// The firmware's file.
fn firmware_image() -> String {
    std::env::var("OVMF").unwrap_or_else(|_| {
        let known = OVMF_PATHS.iter().find(|p| Path::new(p).exists());
        known.unwrap_or(&OVMF_PATHS[0]).to_string()
    })
}

fn qemu_base() -> Command {
    let ovmf = firmware_image();
    // No PS/2 controller (as on most new PCs): keys and the mouse come
    // through USB.
    qemu_with(&["-M", "q35,i8042=off", "-bios", &ovmf].map(String::from))
}

/// [`qemu_base`] with another `firmware` (and board, and serial port).
fn qemu_with(firmware: &[String]) -> Command {
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.args(firmware)
        .args(["-m", "2G", "-smp", "4", "-no-reboot"])
        // A virtio network card on QEMU's user network (NAT; DHCP; the
        // build machine is 10.0.2.2).
        // No option ROM: the firmware would try to boot from the network.
        .args(["-netdev", "user,id=net0"])
        .args(["-device", "virtio-net-pci,netdev=net0,romfile="]);
    if !firmware.iter().any(|a| a == "-serial") {
        cmd.args(["-serial", "stdio"]);
    }
    cmd
}

fn qemu(img: &Path) -> Command {
    let mut cmd = qemu_base();
    cmd.arg("-drive")
        .arg(format!("format=raw,file={}", img.display()));
    // An HD Audio card whose output QEMU records (the shell session
    // checks what `aplay` played) and whose input is a tone.
    cmd.args(sound_card());
    if let Some(config) = audio_input() {
        cmd.env("ALSA_CONFIG_PATH", config);
    }
    // A USB controller with a keyboard and a mouse (the shell session
    // types on the keyboard through QMP).
    cmd.args(["-device", "qemu-xhci,id=xhci"])
        .args(["-device", "usb-kbd,bus=xhci.0,id=ukbd"])
        .args(["-device", "usb-mouse,bus=xhci.0,id=umouse"])
        // Virtual machine managers give this one for a mouse.
        .args(["-device", "usb-tablet,bus=xhci.0,port=4,id=utablet"]);
    // A QMP socket, for screendumps of what SegOS shows.
    let qmp = qmp_socket();
    let _ = std::fs::remove_file(&qmp);
    cmd.arg("-qmp")
        .arg(format!("unix:{},server,nowait", qmp.display()));
    let rootfs = root().join("target/rootfs.img");
    if rootfs.exists() {
        cmd.arg("-drive")
            .arg(format!(
                "format=raw,if=none,id=root,file={}",
                rootfs.display()
            ))
            .args(["-device", "virtio-blk-pci,drive=root"]);
    }
    // Arch Linux's root, the second virtio disk (/dev/vdb), for the shell
    // session (see arch.rs).
    let arch = root().join("target/arch-run.img");
    if arch.exists() && img.file_name().is_some_and(|n| n == "segos.img") {
        cmd.arg("-drive")
            .arg(format!(
                "format=raw,if=none,id=arch,file={}",
                arch.display()
            ))
            .args(["-device", "virtio-blk-pci,drive=arch"]);
    }
    // A USB stick behind a USB hub, for the shell session (/dev/sdX).
    let stick = root().join("target/usbstick.img");
    if stick.exists() && img.file_name().is_some_and(|n| n == "segos.img") {
        cmd.arg("-drive")
            .arg(format!(
                "format=raw,if=none,id=stick,file={}",
                stick.display()
            ))
            .args(["-device", "usb-hub,bus=xhci.0,port=3,id=uhub"])
            .args(["-device", "usb-storage,bus=xhci.0,port=3.2,drive=stick"]);
    }
    if have_kvm() {
        cmd.args(["-enable-kvm", "-cpu", "host"]);
    } else {
        // All that QEMU can: AVX too, as today's PCs have. (Firmware that
        // turns five levels of page tables on is not among them.)
        cmd.args(["-cpu", "max,la57=off"]);
    }
    cmd
}

/// Whether KVM can be used (CI runners often have /dev/kvm without
/// permission).
fn have_kvm() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .is_ok()
}

fn qmp_socket() -> PathBuf {
    root().join("target/qmp.sock")
}

/// Runs one QMP command (a JSON object) and waits for its answer.
fn qmp(command: &str) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    let err = |e: std::io::Error| format!("QMP: {e}");
    let sock = std::os::unix::net::UnixStream::connect(qmp_socket()).map_err(err)?;
    sock.set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(err)?;
    let mut w = sock.try_clone().map_err(err)?;
    let mut r = BufReader::new(sock);
    // Reads until the answer to the last command (skipping events).
    let answer = |r: &mut BufReader<std::os::unix::net::UnixStream>| -> Result<String, String> {
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).map_err(err)? == 0 {
                return Err("QMP: QEMU closed the socket".into());
            }
            if line.contains("\"return\"") || line.contains("\"QMP\"") {
                return Ok(line);
            }
            if line.contains("\"error\"") {
                return Err(format!("QMP: {}", line.trim()));
            }
        }
    };
    answer(&mut r)?; // the greeting
    w.write_all(b"{\"execute\":\"qmp_capabilities\"}\n")
        .map_err(err)?;
    answer(&mut r)?;
    w.write_all(format!("{command}\n").as_bytes())
        .map_err(err)?;
    answer(&mut r)?;
    Ok(())
}

/// Asks QEMU over QMP to write what the screen shows to `file` (a PPM).
fn screendump(file: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(file);
    let path = file
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    qmp(&format!(
        "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{path}\"}}}}"
    ))
}

/// Puts the last screendump in the log, as a PNG in base64: a failure on
/// a machine nobody can look at explains itself.
fn show_screen() {
    const TO_PNG: &str = "import base64,struct,sys,zlib
d=open(sys.argv[1],'rb').read()
p=d.split(None,4)[:4]; w,h=int(p[1]),int(p[2]); b=d[-w*h*3:]
r=b''.join(b'\\0'+b''.join(b[(y*w+x)*3:(y*w+x)*3+3] for x in range(0,w,2)) for y in range(0,h,2))
c=lambda t,v: struct.pack('>I',len(v))+t+v+struct.pack('>I',zlib.crc32(t+v))
i=struct.pack('>IIBBBBB',(w+1)//2,(h+1)//2,8,2,0,0,0)
print(base64.b64encode(b'\\x89PNG\\r\\n\\x1a\\n'+c(b'IHDR',i)+c(b'IDAT',zlib.compress(r,9))+c(b'IEND',b'')).decode())";
    println!("xtask: the screen, a PNG in base64:");
    let _ = Command::new("python3")
        .args(["-c", TO_PNG])
        .arg(root().join("target/screen.ppm"))
        .status();
}

/// A binary PPM (P6, maxval 255): (width, height, RGB bytes).
fn parse_ppm(data: &[u8]) -> Result<(usize, usize, &[u8]), String> {
    let mut at = 0;
    let mut fields = Vec::new();
    while fields.len() < 4 {
        while at < data.len() && (data[at].is_ascii_whitespace() || data[at] == b'#') {
            if data[at] == b'#' {
                while at < data.len() && data[at] != b'\n' {
                    at += 1;
                }
            } else {
                at += 1;
            }
        }
        let start = at;
        while at < data.len() && !data[at].is_ascii_whitespace() {
            at += 1;
        }
        if start == at {
            return Err("truncated PPM header".into());
        }
        fields.push(String::from_utf8_lossy(&data[start..at]).into_owned());
    }
    at += 1; // the one whitespace byte before the pixels
    let num = |s: &str| {
        s.parse::<usize>()
            .map_err(|_| format!("bad PPM field `{s}`"))
    };
    if fields[0] != "P6" || num(&fields[3])? != 255 {
        return Err(format!("not a P6 PPM with maxval 255: {fields:?}"));
    }
    let (w, h) = (num(&fields[1])?, num(&fields[2])?);
    let pixels = data
        .get(at..at + w * h * 3)
        .ok_or("PPM shorter than its size")?;
    Ok((w, h, pixels))
}

/// A QMP screendump: (width, height) and the colour at each of `at`
/// (x and y as fractions of the size).
/// The shell session played one second of a 440 Hz tone: QEMU's
/// recording must hold it (about 48000 loud frames whose zero crossings
/// give 440 Hz).
/// QEMU's options for an HD Audio card with a microphone that hears a tone
/// (see `audio_input`, whose file it needs in ALSA_CONFIG_PATH), or without
/// one where QEMU has no ALSA.
fn sound_card() -> Vec<String> {
    let _ = std::fs::remove_file(root().join("target/audio.wav"));
    let audio = match audio_input() {
        Some(_) => {
            let one = "try-poll=off,frequency=48000,channels=2,format=s16";
            let side = |dir: &str| {
                one.split(',')
                    .fold(format!(",{dir}.dev=segos-{dir}"), |s, o| {
                        format!("{s},{dir}.{o}")
                    })
            };
            format!("alsa,id=snd0{}{}", side("in"), side("out"))
        }
        None => format!(
            "wav,id=snd0,path={},out.frequency=48000,out.channels=2,out.format=s16",
            root().join("target/audio.wav").display()
        ),
    };
    let codec = if audio.starts_with("alsa") {
        "hda-duplex,audiodev=snd0"
    } else {
        "hda-output,audiodev=snd0"
    };
    ["-audiodev", &audio, "-device", "ich9-intel-hda"]
        .into_iter()
        .chain(["-device", codec])
        .map(String::from)
        .collect()
}

/// A configuration for libasound, on which QEMU's sound then runs: its
/// output goes to `target/audio.wav`, its input is a 1000 Hz tone from
/// `target/tone.raw`. None where QEMU has no ALSA.
fn audio_input() -> Option<PathBuf> {
    static CONFIG: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let lib = Path::new("/usr/lib/x86_64-linux-gnu");
            if !lib.join("qemu/audio-alsa.so").exists() || !lib.join("libasound.so.2").exists() {
                return None;
            }
            let target = root().join("target");
            let mut tone = Vec::new();
            for i in 0..48000 {
                let x = (i as f64 * 1000.0 / 48000.0 * std::f64::consts::TAU).sin();
                let v = ((x * 8000.0) as i16).to_le_bytes();
                tone.extend_from_slice(&[v[0], v[1], v[0], v[1]]);
            }
            std::fs::write(target.join("tone.raw"), tone.repeat(30)).ok()?;
            let config = target.join("asound.conf");
            std::fs::write(
                &config,
                format!(
                    "pcm.segos-in {{ type file slave.pcm {{ type null }} file /dev/null infile \"{0}/tone.raw\" format raw }}\n\
                     pcm.segos-out {{ type file slave.pcm {{ type null }} file \"{0}/audio.wav\" format wav }}\n",
                    target.display()
                ),
            )
            .ok()?;
            Some(config)
        })
        .clone()
}

/// How strong frequency `hz` is in `samples` (its amplitude).
fn amplitude(samples: &[i16], hz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &x) in samples.iter().enumerate() {
        let a = i as f64 * hz / 48000.0 * std::f64::consts::TAU;
        re += x as f64 * a.cos();
        im += x as f64 * a.sin();
    }
    2.0 * f64::hypot(re, im) / samples.len() as f64
}

/// What the card played: 1 s of 440 Hz, then that together with 660 Hz
/// from a second program, then 440 Hz again (for the timer).
fn check_tone() -> Result<(), String> {
    let data = read(&root().join("target/audio.wav"))?;
    let Some(at) = data.windows(4).position(|w| w == b"data") else {
        return Err("audio.wav: no data chunk".into());
    };
    let samples: Vec<i16> = data[at + 8..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|f| i16::from_le_bytes([f[0], f[1]]))
        .collect();
    // Sounds, with at least 10 ms of silence between them.
    let mut sounds: Vec<(usize, usize)> = Vec::new();
    for (i, _) in samples
        .iter()
        .enumerate()
        .filter(|(_, x)| x.unsigned_abs() > 300)
    {
        match sounds.last_mut() {
            Some((_, end)) if i - *end < 480 => *end = i,
            _ => sounds.push((i, i)),
        }
    }
    let mut ok = sounds.len() == 3;
    for (i, &(from, to)) in sounds.iter().enumerate() {
        let secs = (to - from) as f64 / 48000.0;
        // (The middle, where both programs play.)
        let middle = &samples[from + (to - from) / 4..][..((to - from) / 2).min(12000)];
        let (a, b) = (amplitude(middle, 440.0), amplitude(middle, 660.0));
        println!("xtask: sound: {secs:.2} s of 440 Hz at {a:.0} and 660 Hz at {b:.0}");
        ok &= (0.98..=1.4).contains(&secs) && (11000.0..13000.0).contains(&a);
        ok &= if i == 1 {
            (11000.0..13000.0).contains(&b)
        } else {
            secs < 1.02 && b < 500.0
        };
    }
    if !ok {
        return Err(format!(
            "sound: expected 1 s of 440 Hz, then 440 and 660 Hz together, then 440 Hz, at 12000 each; \
             {} sounds in {} frames",
            sounds.len(),
            samples.len()
        ));
    }
    Ok(())
}

fn screen(at: &[(f64, f64)]) -> Result<(usize, usize, Vec<&'static str>), String> {
    let file = root().join("target/screen.ppm");
    screendump(&file)?;
    let data = read(&file)?;
    let (w, h, px) = parse_ppm(&data)?;
    let colours = at
        .iter()
        .map(|&(fx, fy)| {
            let (x, y) = ((w as f64 * fx) as usize, (h as f64 * fy) as usize);
            let i = (y * w + x) * 3;
            match [px[i], px[i + 1], px[i + 2]] {
                [r, g, b] if r > 200 && g < 50 && b < 50 => "red",
                [r, g, b] if g > 180 && r < 50 && b < 50 => "green",
                [r, g, b] if b > 200 && r < 50 && g < 50 => "blue",
                _ => "other",
            }
        })
        .collect();
    Ok((w, h, colours))
}

/// A QMP screendump's (width, height), number of distinct colours, and
/// the share of the screen the commonest colour covers.
fn screen_colours() -> Result<(usize, usize, usize, f64), String> {
    let file = root().join("target/screen.ppm");
    screendump(&file)?;
    let data = read(&file)?;
    let (w, h, px) = parse_ppm(&data)?;
    let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
    for p in px.as_chunks::<3>().0 {
        *counts.entry([p[0], p[1], p[2]]).or_default() += 1;
    }
    let top = counts.values().copied().max().unwrap_or(0);
    Ok((w, h, counts.len(), top as f64 / (w * h).max(1) as f64))
}

/// Types `text` on the keyboard (the machine's only one is USB), key by key.
fn type_usb(text: &str) -> Result<(), String> {
    for c in text.chars() {
        let (key, shift) = match c {
            'a'..='z' | '0'..='9' => (c.to_string(), false),
            'A'..='Z' => (c.to_ascii_lowercase().to_string(), true),
            ' ' => ("spc".into(), false),
            '-' => ("minus".into(), false),
            '\n' => ("ret".into(), false),
            '$' => ("4".into(), true),
            '(' => ("9".into(), true),
            ')' => ("0".into(), true),
            '*' => ("8".into(), true),
            '/' => ("slash".into(), false),
            '.' => ("dot".into(), false),
            '>' => ("dot".into(), true),
            _ => return Err(format!("cannot type {c:?}")),
        };
        let q = |k: &str| format!("{{\"type\":\"qcode\",\"data\":\"{k}\"}}");
        let keys = if shift {
            format!("{},{}", q("shift"), q(&key))
        } else {
            q(&key)
        };
        qmp(&format!(
            "{{\"execute\":\"send-key\",\"arguments\":{{\"keys\":[{keys}]}}}}"
        ))?;
        std::thread::sleep(Duration::from_millis(60));
    }
    Ok(())
}

/// Presses and releases a key (a QEMU "qcode", e.g. "esc") over QMP.
fn send_key(qcode: &str) -> Result<(), String> {
    qmp(&format!(
        "{{\"execute\":\"send-key\",\"arguments\":{{\"keys\":[{{\"type\":\"qcode\",\"data\":\"{qcode}\"}}]}}}}"
    ))
}

/// Presses keys together (e.g. ctrl, alt and backspace).
fn send_keys(qcodes: &[&str]) -> Result<(), String> {
    let keys: Vec<String> = qcodes
        .iter()
        .map(|q| format!("{{\"type\":\"qcode\",\"data\":\"{q}\"}}"))
        .collect();
    qmp(&format!(
        "{{\"execute\":\"send-key\",\"arguments\":{{\"keys\":[{}]}}}}",
        keys.join(",")
    ))
}

fn run(img: &Path, opts: &Opts) -> Result<(), String> {
    let mut cmd = qemu(img);
    if opts.headless {
        cmd.args(["-display", "none"]);
    }
    status(&mut cmd)
}

/// A second USB controller with two network cards.
const USB_CARDS: [&str; 10] = [
    "-device",
    "qemu-xhci,id=xhci2",
    "-netdev",
    "user,id=net3,net=10.0.5.0/24",
    "-device",
    "usb-net,bus=xhci2.0,port=1,id=unet1,netdev=net3",
    "-netdev",
    "user,id=net4,net=10.0.6.0/24",
    "-device",
    "usb-net,bus=xhci2.0,port=2,id=unet2,netdev=net4",
];

fn test(img: &Path) -> Result<(), String> {
    let mut child = qemu(img)
        .args(USB_CARDS)
        .args(["-display", "none"])
        .args(["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"])
        .spawn()
        .map_err(|e| format!("cannot start QEMU: {e}"))?;
    let start = std::time::Instant::now();
    loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            return match s.code() {
                Some(QEMU_TEST_SUCCESS) => Ok(()),
                code => Err(format!("kernel tests failed (QEMU exit code {code:?})")),
            };
        }
        if start.elapsed() > TEST_TIMEOUT {
            let _ = child.kill();
            return Err(format!("kernel tests timed out after {TEST_TIMEOUT:?}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Where a session's QEMU writes its messages, for when it fails.
fn qemu_log() -> Result<std::fs::File, String> {
    std::fs::File::create(root().join("target/qemu.log")).map_err(|e| e.to_string())
}

fn qemu_said() -> String {
    std::fs::read_to_string(root().join("target/qemu.log")).unwrap_or_default()
}

/// Boots the normal image on a virtio-gpu (no VGA) and checks the
/// virtio-gpu driver: drmtest's picture reaches the screen (resources,
/// transfers, flushes), and its cursor goes to the device's cursor plane
/// (QEMU's `virtio_gpu_update_cursor` trace: shown, then hidden).
fn gpu_session(img: &Path) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    let trace = root().join("target/gpu-trace.log");
    let _ = std::fs::remove_file(&trace);
    let mut child = qemu(img)
        .args(["-vga", "none", "-device", "virtio-gpu-pci"])
        // (Ubuntu's QEMU traces through its log: -D names the file.)
        .args(["-trace", "virtio_gpu_update_cursor", "-D"])
        .arg(&trace)
        // XTASK_GPU_TRACE: more QEMU trace events, comma-separated.
        .args(
            std::env::var("XTASK_GPU_TRACE")
                .into_iter()
                .flat_map(|t| t.split(',').map(str::to_string).collect::<Vec<_>>())
                .flat_map(|e| ["-trace".to_string(), e]),
        )
        .args(["-display", "none"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(qemu_log()?)
        .spawn()
        .map_err(|e| format!("cannot start QEMU: {e}"))?;
    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut stdout = child.stdout.take().unwrap();
    let sink = output.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    let mut stdin = child.stdin.take().unwrap();
    let text = || String::from_utf8_lossy(&output.lock().unwrap()).into_owned();
    let wait_for = |needle: &str, secs: u64| -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            if text().contains(needle) {
                return true;
            }
            if reader.is_finished() {
                return false; // QEMU has ended
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    };
    let result = (|| {
        if !wait_for("root@segos:~# ", 180) {
            return Err("no shell prompt (within 180 s)".to_string());
        }
        if !text().contains("virtio-gpu: ") {
            return Err("the kernel did not find the virtio-gpu".into());
        }
        let mut send = |cmd: &str| {
            let _ = stdin.write_all(format!("{cmd}\n").as_bytes());
            let _ = stdin.flush();
        };
        let cursors = || {
            std::fs::read_to_string(&trace)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("virtio_gpu_update_cursor"))
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        send("drmtest --pause &");
        if !wait_for("DRMTEST-SHOWN", 60) {
            return Err("drmtest did not show its frame".into());
        }
        std::thread::sleep(Duration::from_millis(500));
        let got = screen(&[(0.25, 0.5), (0.75, 0.5)])?.2;
        if got != ["red", "blue"] {
            return Err(format!("the screen is {got:?}, not drmtest's red|blue"));
        }
        println!("xtask: virtio-gpu: drmtest's frame on the screen: {got:?}");
        let before = cursors().len();
        send("kill -USR1 $!");
        if !wait_for("DRMTEST-CURSOR", 60) {
            return Err("drmtest did not set its cursor".into());
        }
        std::thread::sleep(Duration::from_millis(500));
        let set = cursors();
        // QEMU: "scanout 0, x X, y Y, update|move, res 0xN".
        let Some(shown) = set[before..]
            .iter()
            .find(|l| l.contains("update") && !l.contains("res 0x0"))
        else {
            return Err(format!(
                "no cursor reached the device: {:?}",
                &set[before..]
            ));
        };
        println!("xtask: virtio-gpu: cursor plane: {}", shown.trim());
        let before = set.len();
        send("kill -USR1 $!");
        if !wait_for("DRMTEST-OK", 60) {
            return Err("drmtest did not finish".into());
        }
        std::thread::sleep(Duration::from_millis(500));
        let after = cursors();
        if !after[before..]
            .iter()
            .any(|l| l.contains("update, res 0x0"))
        {
            return Err(format!("the cursor was not hidden: {:?}", &after[before..]));
        }
        println!("xtask: virtio-gpu: cursor hidden");
        send("kill $!; poweroff -f");
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result.map_err(|e| {
        let log = text();
        let tail: String = log
            .chars()
            .rev()
            .take(2000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!(
            "virtio-gpu session: {e}\n--- serial output (end) ---\n{tail}\n--- QEMU ---\n{}",
            qemu_said()
        )
    })
}

/// Boots with a graphics card that draws in 3D and runs OpenGL programs on
/// the desktop, a Wayland and an X11 one: their drawing must reach the card.
fn gl_session(img: &Path) -> Result<(), String> {
    let has = Command::new("qemu-system-x86_64")
        .args(["-device", "help"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"virtio-vga-gl\""));
    if !has || std::env::var_os("SEGOS_NO_GLIBC").is_some() {
        println!("xtask: skipping the 3D session (no virtio-vga-gl in QEMU, or no Mesa)");
        return Ok(());
    }
    // QEMU 8.2 without KVM locks itself up in one start of some twenty: its
    // main thread waits for the processor to redraw the VGA screen, while
    // that waits for the main thread to reset the card. Such a QEMU does
    // not answer on its QMP socket either; when SegOS hangs, it does.
    for _ in 0..4 {
        if gl_boot(img)? {
            return Ok(());
        }
        println!("xtask: 3D session: QEMU itself hangs, starting it again");
    }
    Err("3D session: QEMU itself hung four times".into())
}

/// One start for [`gl_session`]; false if QEMU hangs.
fn gl_boot(img: &Path) -> Result<bool, String> {
    use std::io::Write;
    let trace = root().join("target/gl-trace.log");
    let serial = root().join("target/gl-serial.log");
    let _ = std::fs::remove_file(&trace);
    let file = std::fs::File::create(&serial).map_err(|e| e.to_string())?;
    let mut child = qemu(img)
        .args(["-vga", "none", "-device", "virtio-vga-gl"])
        // A window nobody sees.
        .env("SDL_VIDEODRIVER", "offscreen")
        .args(["-display", "sdl,gl=on"])
        .args(["-trace", "virtio_gpu_cmd_ctx_submit", "-D"])
        .arg(&trace)
        .stdin(std::process::Stdio::piped())
        .stdout(file)
        .stderr(qemu_log()?)
        .spawn()
        .map_err(|e| format!("cannot start QEMU: {e}"))?;
    let read =
        |f: &Path| String::from_utf8_lossy(&std::fs::read(f).unwrap_or_default()).into_owned();
    let mut wait = |secs: u64, ok: &dyn Fn() -> bool| {
        for _ in 0..secs * 5 {
            if ok() {
                return true;
            }
            if child.try_wait().is_ok_and(|s| s.is_some()) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    };
    let ready = wait(180, &|| read(&serial).contains("root@segos:~# "));
    if !ready
        && child.try_wait().is_ok_and(|s| s.is_none())
        && qmp("{\"execute\":\"query-status\"}").is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(false);
    }
    let submits = || read(&trace).matches("virtio_gpu_cmd_ctx_submit").count();
    let result = if ready {
        let mut stdin = child.stdin.take();
        let mut send = |line: &str| {
            if let Some(s) = &mut stdin {
                let _ = s.write_all(line.as_bytes());
            }
        };
        send("{ segdesk --run weston-simple-egl --run 'glxgears -info' & }\n");
        let wait = |ok: &dyn Fn() -> bool| {
            (0..180 * 5).any(|_| {
                std::thread::sleep(Duration::from_millis(200));
                ok()
            })
        };
        // Setting up takes a few; a picture each takes the rest. The X11
        // program says what draws for it, and how many pictures it made.
        let gears = || {
            let said = read(&serial);
            said.contains("= virgl") && said.contains("frames in")
        };
        if !wait(&|| submits() >= 150) {
            Err(format!("only {} pieces of 3D drawing came", submits()))
        } else if !wait(&gears) {
            Err("the X11 program did not draw with the graphics card".into())
        } else if !{
            // What is on the screen, from the desktop's own picture of it:
            // the faces of the three gears each have one colour. (The
            // files are not compressed.)
            send("kill $(pidof weston-simple-egl)\n");
            std::thread::sleep(Duration::from_secs(3));
            let print = "{\"type\":\"qcode\",\"data\":\"print\"}";
            let _ = qmp(&format!(
                "{{\"execute\":\"send-key\",\"arguments\":{{\"keys\":[{print}]}}}}"
            ));
            let shot = || read(&serial).contains("Screenshot-");
            wait(&shot) && {
                send(
                    "od -An -v -tx1 /root/Pictures/*.png | tr -d ' \\n' > /tmp/shot; \
                     for c in c11800 00c130 3030f2; do grep -q $c$c$c$c /tmp/shot && \
                     echo FACE-$((1+1)); done; echo LOOKED-$((1+1))\n",
                );
                wait(&|| read(&serial).contains("LOOKED-2"))
                    && read(&serial).matches("FACE-2").count() == 3
            }
        } {
            Err("the X11 program's gears are not on the screen".into())
        } else {
            println!(
                "xtask: 3D: OpenGL programs (Wayland's and X11's) draw with the graphics card, \
                 and the gears are on the screen"
            );
            Ok(())
        }
    } else {
        Err("no shell prompt".into())
    };
    let _ = child.kill();
    let _ = child.wait();
    result.map(|()| true).map_err(|e| {
        let log = read(&serial);
        let from = log.char_indices().rev().nth(2000).map_or(0, |c| c.0);
        format!(
            "3D session: {e}\n--- serial output (end) ---\n{}\n--- QEMU ---\n{}",
            &log[from..],
            qemu_said()
        )
    })
}

/// Boots a kernel that has an Intel graphics processor in software and runs
/// an OpenGL program on the desktop: Mesa's driver must find the processor,
/// and its batches must run to their ends.
fn intel_session(opts: &Opts) -> Result<(), String> {
    use std::io::Write;
    if std::env::var_os("SEGOS_NO_GLIBC").is_some()
        || std::env::var_os("XTASK_ONLY").is_some_and(|o| o != "intel")
    {
        println!("xtask: skipping the session with Intel's graphics");
        return Ok(());
    }
    let kernel = build_kernel(opts, Kernel::GpuModel)?;
    // (The root disk is the one of the sessions before.)
    let files = boot_partition(
        &userland::build()?,
        &build_bootloader(opts)?,
        without_debug_info(&kernel)?,
    )?;
    let img = root().join("target").join(Kernel::GpuModel.image());
    std::fs::write(&img, disk_image(&files)?).map_err(|e| e.to_string())?;
    let serial = root().join("target/intel-serial.log");
    let file = std::fs::File::create(&serial).map_err(|e| e.to_string())?;
    let mut child = qemu(&img)
        // The device that the software stands behind.
        .args(["-device", "edu", "-display", "none"])
        .stdin(std::process::Stdio::piped())
        .stdout(file)
        .stderr(qemu_log()?)
        .spawn()
        .map_err(|e| format!("cannot start QEMU: {e}"))?;
    let read = || String::from_utf8_lossy(&std::fs::read(&serial).unwrap_or_default()).into_owned();
    let mut keys = child.stdin.take();
    let mut wait = |secs: u64, needle: &str| {
        for _ in 0..secs * 5 {
            let said = read();
            if let Some(l) = said.lines().find(|l| l.contains("i915 model: wrong")) {
                return Err(l.to_string());
            }
            if said.contains(needle) {
                return Ok(());
            }
            if child.try_wait().is_ok_and(|s| s.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!("no `{needle}` within {secs} s"))
    };
    let result = (|| {
        wait(180, "root@segos:~# ")?;
        if !read().contains("programs can draw with it") {
            return Err("the kernel did not start the graphics".into());
        }
        if let Some(s) = &mut keys {
            let _ = s.write_all(b"segdesk --run weston-simple-egl\n");
        }
        // Setting up takes a few; a picture each takes the rest.
        wait(180, "i915 model: 100 batches of programs")
    })();
    let _ = child.kill();
    let _ = child.wait();
    match result {
        Ok(()) => {
            println!("xtask: Intel: Mesa's driver runs its batches on the model");
            Ok(())
        }
        Err(e) => {
            let log = read();
            let from = log.char_indices().rev().nth(3000).map_or(0, |c| c.0);
            Err(format!(
                "session with Intel's graphics: {e}\n--- serial output (end) ---\n{}\n--- QEMU ---\n{}",
                &log[from..],
                qemu_said()
            ))
        }
    }
}

/// Boots the normal image, waits for BusyBox's prompt on the serial port,
/// types commands as a user would and checks what they print, then powers
/// the machine off from the shell.
fn shell_session(img: &Path) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    // The session changes the Arch disk (pacman installs): it gets a copy.
    let arch_run = root().join("target/arch-run.img");
    let _ = std::fs::remove_file(&arch_run);
    let arch = root().join("target/arch.img");
    if arch.exists() {
        status(
            Command::new("cp")
                .arg("--sparse=always")
                .arg(&arch)
                .arg(&arch_run),
        )?;
    }
    // A 16 MiB USB stick whose first sector says what it is.
    let mut stick = vec![0u8; 16 << 20];
    stick[..16].copy_from_slice(b"SEGOS-USB-STICK!");
    let stick_path = root().join("target/usbstick.img");
    std::fs::write(&stick_path, stick)
        .map_err(|e| format!("cannot write {}: {e}", stick_path.display()))?;
    // Another, which is plugged in later.
    let late_path = root().join("target/usblate.img");
    let mut late = vec![0u8; 4 << 20];
    late[..16].copy_from_slice(b"SEGOS-LATE-STICK");
    std::fs::write(&late_path, late)
        .map_err(|e| format!("cannot write {}: {e}", late_path.display()))?;
    let mut child = qemu(img)
        .args(USB_CARDS)
        .arg("-drive")
        .arg(format!(
            "format=raw,if=none,id=late,file={}",
            late_path.display()
        ))
        // Two of Intel's cards, each on a network of its own.
        .args(["-netdev", "user,id=net1,net=10.0.3.0/24"])
        .args(["-device", "e1000e,netdev=net1,romfile="])
        .args(["-netdev", "user,id=net2,net=10.0.4.0/24"])
        .args(["-device", "igb,netdev=net2,romfile="])
        // A laptop's battery.
        .arg("-acpitable")
        .arg(format!(
            "file={}",
            root().join("xtask/src/battery.aml").display()
        ))
        // And a Realtek one.
        .args(["-netdev", "user,id=net5,net=10.0.7.0/24"])
        .args(["-device", "rtl8139,netdev=net5,romfile="])
        .args(["-display", "none"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(qemu_log()?)
        .spawn()
        .map_err(|e| format!("cannot start QEMU: {e}"))?;
    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut stdout = child.stdout.take().unwrap();
    let sink = output.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    let mut stdin = child.stdin.take().unwrap();
    let text = || String::from_utf8_lossy(&output.lock().unwrap()).into_owned();
    let fail = |what: String, child: &mut std::process::Child| {
        let _ = child.kill();
        let log = text();
        // All of it, for a closer look.
        let _ = std::fs::write(root().join("target/serial.log"), &log);
        let tail: String = log
            .chars()
            .rev()
            .take(3000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Err(format!(
            "shell session: {what}\n--- serial output (end) ---\n{tail}\n--- QEMU ---\n{}",
            qemu_said()
        ))
    };
    let wait_for = |needle: &str, from: usize, secs: u64| -> Option<usize> {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            let t = text();
            if let Some(i) = t.get(from..).and_then(|s| s.find(needle)) {
                return Some(from + i + needle.len());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    };
    const PROMPT: &str = "root@segos:~# ";
    let Some(mut at) = wait_for(PROMPT, 0, 120) else {
        return fail("no shell prompt within 120 s".into(), &mut child);
    };
    println!("xtask: shell session: prompt after boot");
    // (command, what its output must contain). Expected text never appears
    // in the command itself, so the echo cannot satisfy the check.
    let mut steps: Vec<(&str, &str)> = vec![
        ("echo SEGOS-$((6 * 7))-OK", "SEGOS-42-OK"),
        (
            "ls /tests | grep expected | wc -l | sed 's/^/COUNT=/'",
            "COUNT=27",
        ),
        ("hello | tr a-z A-Z", "HELLO, WORLD!"),
        ("cat /proc/self/comm | tr a-z A-Z", "CAT"),
        (
            "(sleep 0.2; echo late) & wait; echo JOBS-$?-DONE",
            "JOBS-0-DONE",
        ),
        (
            "cd /tmp && mkdir t && cd t && touch a b && ls | wc -l | sed 's/^/FILES=/'",
            "FILES=2",
        ),
    ];
    // Phase 5: Ubuntu's glibc programs, dynamically linked, unmodified
    // (when the build machine could provide them; see glibc.rs).
    let rootfs = root().join("target/rootfs/usr/bin");
    if rootfs.join("segos-hardware").exists() {
        steps.push((
            "segos-hardware | tr a-z A-Z | grep USB",
            "WORKS (DRIVER: USBHID)",
        ));
    }
    if rootfs.join("bash").exists() {
        steps.push((
            "bash -c 'a=(x y z); echo \"BASH-${#a[@]}-$((2**10))\"'",
            "BASH-3-1024",
        ));
        // GNU coreutils (BusyBox's applets would answer to bare names).
        steps.push(("/usr/bin/seq -s: 1 3", "1:2:3"));
    }
    // What is mounted in a second place keeps its first path, and leaves
    // upwards from there (weston finds the display through /sys).
    // (Said in one piece: the kernel's own lines come between two writes.)
    steps.push((
        "mkdir -p /tmp/b/s; mount --bind /sys /tmp/b/s; echo \"$( (cd /sys/class; echo \"BIND-$(/bin/pwd -P)\"; cd /sys/..; echo \"UP-$(/bin/pwd -P)\"; stat -f -c %T /tmp/b/s /dev) | tr '\\n' ' ')\"; umount /tmp/b/s",
        "BIND-/sys/class UP-/ sysfs tmpfs ",
    ));
    // SegOS's accounts: a new administrator is a normal user (the
    // password hashes are out of reach) whom sudo makes root after the
    // right password only; a changed password counts at once.
    if rootfs.join("segauth").exists() {
        steps.push((
            "printf 'engine\\nengine\\n' | /usr/bin/adduser -a ada Ada Lovelace > /tmp/a 2>&1; /usr/bin/su ada -c 'cat /etc/shadow; echo wrong | sudo id -u; echo engine | sudo id -u; id -u' > /tmp/a 2> /dev/null; echo \"ACCOUNT-$(tr '\\n' - < /tmp/a)\"",
            "ACCOUNT-0-1000-",
        ));
        steps.push((
            "/usr/bin/su ada -c \"printf 'engine\\nanalytic\\nanalytic\\n' | /usr/bin/passwd; echo engine | sudo id -u; echo analytic | sudo -u ada id -un; echo analytic | segauth check && echo yes\" 2> /dev/null | tail -n 2 | tr '\\n' - | sed 's/^/PASSWD-/'; /usr/bin/deluser ada; grep -c ada /etc/passwd /etc/shadow /etc/group | tr '\\n' ' '",
            "PASSWD-ada-yes-",
        ));
        // Suspend, until the alarm two or three seconds later: the time
        // asleep is in the wall clock and not in the monotonic one.
        steps.push((
            "sleep 1; echo +3 > /sys/class/rtc/rtc0/wakealarm; a=$(date +%s); segauth suspend; echo \"SUSPEND-$?-$(( $(date +%s) - a >= 2 ))-[$(cat /sys/class/rtc/rtc0/wakealarm)]\"",
            "SUSPEND-0-1-[]",
        ));
    }
    // A Windows program, run by its name like any other.
    let windows = root().join("target/rootfs/usr/share/segos-test/wintest.exe");
    if windows.exists() {
        steps.push((
            "/usr/share/segos-test/wintest.exe x 'y z'",
            "WINDOWS-3-true-7003000-true-[child a b]-7-x+y z",
        ));
        // It knows a console from a pipe and a file.
        steps.push((
            "W=/usr/share/segos-test/wintest.exe; printf TERMINAL-; $W terminal; $W terminal | cat; $W terminal > /tmp/term; cat /tmp/term; echo",
            "TERMINAL-true-false-false-",
        ));
    }
    if rootfs.join("python3").exists() {
        // A user's pseudo-terminals are the user's (one opens as they do).
        steps.push((
            "python3 -c 'import os,pty; os.setuid(1000); m,s=pty.openpty(); t=os.fstat(s); print(\"PTY\", t.st_uid, oct(t.st_mode & 0o777))'",
            "PTY 1000 0o620",
        ));
        steps.push((
            "python3 -c 'import json; print(\"PY-\" + json.dumps(sorted({3: 1, 1: 2})))'",
            "PY-[1, 3]",
        ));
        steps.push((
            "python3 -c 'import threading as t, concurrent.futures as f; e = f.ThreadPoolExecutor(8); print(\"THREADS-\" + str(sum(e.map(lambda x: x * x, range(100)))))'",
            "THREADS-328350",
        ));
    }
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    // Phase 6: networking, against servers on the build machine.
    let servers =
        if rootfs.join("curl").exists() && rootfs.join("ssh").exists() && nettest::available() {
            Some(nettest::start()?)
        } else {
            None
        };
    if let Some(s) = &servers {
        steps.push((
            "ip -4 addr show dev eth0 | grep -o 'inet [0-9.]*/[0-9]*' | tr a-z A-Z",
            "INET 10.0.2.15/24",
        ));
        steps.push((
            "ping -c 1 -W 5 10.0.2.2 | grep -c 'bytes from' | sed 's/^/PINGS=/'",
            "PINGS=1",
        ));
        steps.push((
            "for n in 3 4; do ping -c 1 -W 5 10.0.$n.2 | grep -c 'bytes from' | sed \"s/^/INTEL-$n=/\"; done | xargs",
            "INTEL-3=1 INTEL-4=1",
        ));
        steps.push((
            "for n in 5 6; do ping -c 1 -W 5 10.0.$n.2 | grep -c 'bytes from' | sed \"s/^/USBNET-$n=/\"; done | xargs",
            "USBNET-5=1 USBNET-6=1",
        ));
        steps.push((
            "dmesg | grep -o 'net: eth[0-9] (USB, [A-Z-]*)' | cut -d, -f2 | sort | xargs",
            "RNDIS) RNDIS)",
        ));
        steps.push((
            "cd /sys/class/power_supply && echo \"BATTERY-$(cat BAT0/capacity BAT0/status BAT0/model_name BAT0/energy_now AC/online | xargs)\"; cd - > /dev/null",
            "BATTERY-75 Discharging HS04 3000000 0",
        ));
        steps.push((
            "ping -c 1 -W 5 10.0.7.2 | grep -c 'bytes from' | sed 's/^/REALTEK=/'",
            "REALTEK=1",
        ));
        steps.push((
            leak(format!(
                "curl -sS --resolve segos-host:{0}:10.0.5.2 --cacert /etc/segos-test/ca.pem https://segos-host:{0}/big.bin | md5sum",
                nettest::HTTPS_PORT
            )),
            leak(s.big_md5.clone()),
        ));
        steps.push((
            leak(format!(
                "curl -sS --resolve segos-host:{0}:10.0.7.2 --cacert /etc/segos-test/ca.pem https://segos-host:{0}/big.bin | md5sum",
                nettest::HTTPS_PORT
            )),
            leak(s.big_md5.clone()),
        ));
        steps.push((
            leak(format!(
                "curl -sS --cacert /etc/segos-test/ca.pem https://segos-host:{}/hello.txt | tr a-z A-Z",
                nettest::HTTPS_PORT
            )),
            "HTTPS OVER SEGOS TCP",
        ));
        steps.push((
            leak(format!(
                "curl -sS --cacert /etc/segos-test/ca.pem https://segos-host:{}/big.bin | md5sum",
                nettest::HTTPS_PORT
            )),
            leak(s.big_md5.clone()),
        ));
        steps.push((
            leak(format!(
                "ssh -n -q -i /root/.ssh/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o BatchMode=yes -p {} {}@10.0.2.2 'echo SSH-$((40+2))'",
                nettest::SSH_PORT,
                s.user
            )),
            "SSH-42",
        ));
    }
    if rootfs.join("gcc").exists() {
        steps.push((
            "cd /tmp && printf 'int main(void){return 7*6;}' > g.c && gcc -O2 -o g g.c; ./g; echo GCC-$?",
            "GCC-42",
        ));
    }
    // Phase 8: a UTS namespace of its own (BusyBox's unshare and
    // hostname: the name changes inside only), and System V shared memory
    // through glibc (two attaches of one segment, from Python's ctypes).
    steps.push((
        "echo \"UTS-$(unshare -r -u sh -c 'hostname inner; hostname')-$(hostname)\"",
        "UTS-inner-segos",
    ));
    // Phase 8: fanotify permission events (an open, a read and an
    // execve waiting for a listener's answer; see fantest.c).
    steps.push(("fantest | grep -v '^ok'", "FANTEST-PASSED"));
    // Phase 8: real user and group ids, as only root can show them
    // (set-user-ID programs, capabilities across uid changes, sticky /tmp,
    // signals between users; see idtest.c).
    steps.push(("idtest | grep -v '^ok'", "IDTEST-PASSED"));
    // IPv6: an address from the router's announcement, neighbour discovery
    // and ICMPv6 with QEMU's network.
    steps.push((
        "ip -6 addr show dev eth0 | grep -o 'inet6 fec0:[0-9a-f:]*/64' | head -1 | cut -c1-12 | tr a-z A-Z; ping -6 -c 1 -W 5 fec0::2 | grep -c 'bytes from' | sed 's/^/PING6=/'",
        "PING6=1",
    ));
    // Phase 9: cgroup v2 at /sys/fs/cgroup: cgroups, moving processes,
    // the pids controller's limit, a cgroup namespace (see cgtest.c).
    steps.push(("cgtest | grep -v '^ok'", "CGTEST-PASSED"));
    // Gaming mode: the 1000 Hz timer on and off again (see gaming.rs).
    if root().join("target/rootfs/usr/bin/segos-gamemode").exists() {
        steps.push((
            "segos-gamemode on && sed 's/^/GAMING=/' /proc/sys/kernel/segos_gaming; segos-gamemode off; segos-gamemode",
            "GAMING=1",
        ));
    }
    // USB mass storage behind a USB hub: read the stick, write a sector
    // and read it back.
    steps.push((
        "for d in /dev/sd?; do [ \"$(head -c 16 $d)\" = SEGOS-USB-STICK! ] && S=$d; done; printf USB-WROTE | dd of=$S bs=512 seek=100 conv=notrunc 2>/dev/null; echo \"$(head -c 16 $S)-$(dd if=$S bs=512 skip=100 count=1 2>/dev/null | head -c 9)\"",
        "SEGOS-USB-STICK!-USB-WROTE",
    ));
    if rootfs.join("python3").exists() {
        steps.push((
            "python3 -c \"import ctypes as c; l=c.CDLL(None); l.shmat.restype=c.c_void_p; i=l.shmget(0,4096,0o1600); p=l.shmat(i,None,0); c.memmove(p,b'SYSV-42',8); q=l.shmat(i,None,0); s=c.string_at(q).decode(); l.shmdt(c.c_void_p(p)); l.shmdt(c.c_void_p(q)); print(s+'-'+str(l.shmctl(i,0,None)))\"",
            "SYSV-42-0",
        ));
    }
    // Phase 8: POSIX shared memory in /dev/shm, fontconfig, and a D-Bus
    // session bus answering a call.
    if rootfs.join("dbus-daemon").exists() {
        steps.push((
            "python3 -c \"from multiprocessing import shared_memory as s; m=s.SharedMemory(create=True,size=4096); m.buf[0]=42; n=s.SharedMemory(m.name); print('SHM-'+str(n.buf[0])); n.close(); m.close(); m.unlink()\"",
            "SHM-42",
        ));
        steps.push((
            "fc-match -f 'FONT-%{family}-%{fontformat}\\n' sans",
            "FONT-DejaVu Sans-TrueType",
        ));
        steps.push((
            "dbus-run-session -- dbus-send --session --print-reply --dest=org.freedesktop.DBus / org.freedesktop.DBus.ListNames 2>&1 | grep -c '\"org.freedesktop.DBus\"' | sed 's/^/DBUS-NAMES=/'",
            "DBUS-NAMES=1",
        ));
    }
    // Phase 9: Ubuntu's strace follows a program through ptrace (system
    // call stops, its registers and memory).
    if rootfs.join("strace").exists() {
        steps.push((
            "strace -qq -f -e trace=write,execve -o /tmp/st.txt /usr/bin/echo hi > /dev/null; grep -c -e '^[0-9]* *write(1, \"hi\\\\n\", 3) *= 3' -e 'execve(\"/usr/bin/echo\"' /tmp/st.txt | sed 's/^/STRACE-/'",
            "STRACE-2",
        ));
        // And a 32-bit one, whose calls have other numbers.
        steps.push((
            "COMPAT=yes strace -qq -o /tmp/st32.txt /tests/compat32 child > /dev/null; grep -c '^write(1, \"child yes.*= 10$' /tmp/st32.txt | sed 's/^/STRACE32-/'",
            "STRACE32-1",
        ));
    }
    // Phase 8: sound. A 440 Hz tone, one second, through ALSA's hw
    // device (libasound, the HD Audio driver); QEMU records it.
    let played_tone = rootfs.join("aplay").exists();
    if played_tone {
        steps.push((
            "python3 -c \"import wave,struct,math; [(w:=wave.open('/tmp/%d.wav'%hz,'wb'), w.setnchannels(2), w.setsampwidth(2), w.setframerate(48000), w.writeframes(b''.join(struct.pack('<hh',v,v) for v in (int(12000*math.sin(2*math.pi*hz*i/48000)) for i in range(48000)))), w.close()) for hz in (440,660)]\" && aplay -q -D hw:0,0 /tmp/440.wav; echo APLAY-$?",
            "APLAY-0",
        ));
        // Two programs at once, one through mapped buffers; and volume.
        steps.push((
            "sleep 0.2; aplay -q /tmp/440.wav & aplay -q -M /tmp/660.wav; echo MIXED-$?; wait; amixer sset Master 80% | grep -o '80%. .-10.00dB' | head -1; amixer -q sset Master 100%",
            "MIXED-0",
        ));
        // The timer that ticks with what plays; it is listened to first, as
        // slow machines may take longer than the sound.
        steps.push((
            "python3 -c \"import fcntl,os,struct,subprocess as p; f=os.open('/dev/snd/timer',os.O_RDONLY); fcntl.ioctl(f,0x40045402,struct.pack('i',1)); fcntl.ioctl(f,0x40345410,struct.pack('5i32x',3,-1,0,0,0)); fcntl.ioctl(f,0x54a0); a=p.Popen(['aplay','-q','-M','/tmp/440.wav']); b=os.read(f,32); print('TICK',struct.unpack('i',b[:4])[0],struct.unpack('I',b[24:28])[0]>0,a.wait())\"",
            "TICK 1 True 0",
        ));
        if audio_input().is_some() {
            steps.push((
                "arecord -q -M -d 1 -f S16_LE -r 48000 -c 2 /tmp/rec.wav; python3 -c \"import wave; w=wave.open('/tmp/rec.wav'); n=w.getnframes(); d=memoryview(w.readframes(n)).cast('h')[::2]; print('REC', n, round(sum((a<0)!=(b<0) for a,b in zip(d,d[1:]))/20)*10, max(d)//1000)\"",
                "REC 48000 1000 8",
            ));
        }
    }
    // Phase 8: Firefox, headless, renders a page to a PNG; Ubuntu's
    // python3 reads the colours back (see pngcheck.py). Slow without KVM.
    let firefox = root()
        .join("target/rootfs/opt/firefox/firefox-bin")
        .exists();
    let mut slow: Vec<(&str, &str)> = Vec::new();
    if firefox {
        slow.push((
            leak(format!(
                "HOME=/root MOZ_CRASHREPORTER_DISABLE=1 MOZ_DISABLE_AUTO_SAFE_MODE=1 firefox --headless --screenshot /tmp/ff.png file://{dir}/page.html > /tmp/ff.log 2>&1; python3 {dir}/pngcheck.py /tmp/ff.png 2>/dev/null || tail -c 4000 /tmp/ff.log",
                dir = firefox::TEST_DIR
            )),
            "top=red middle=red bottom=blue",
        ));
    }
    // Phase 8: LibreOffice Writer, headless, turns a text file into a PDF.
    if root()
        .join("target/rootfs/usr/lib/libreoffice/program/soffice.bin")
        .exists()
    {
        slow.push((
            "cd /tmp && echo 'SegOS writes with LibreOffice' > lo.txt && HOME=/root soffice --headless --convert-to pdf --outdir /tmp lo.txt > /tmp/lo.log 2>&1; head -c 5 /tmp/lo.pdf | sed 's/^%/LO-/'; echo; grep -v '^convert' /tmp/lo.log | head -c 3000",
            "LO-PDF-",
        ));
    }
    // The gap sweep: reports, does not judge (see gapsweep.sh).
    slow.push(("sh /usr/share/segos-test/gapsweep.sh 2>&1", "GAPSWEEP-END"));
    let mut slow: Vec<(&str, &str, u64)> = slow.into_iter().map(|(c, w)| (c, w, 900)).collect();
    // Phase 8: Arch Linux in a chroot: pacman's keyring, a full upgrade
    // and base-devel from the build machine's mirror, then makepkg and
    // yay from its AUR (see arch.rs).
    if servers.is_some() && root().join("target/arch-run.img").exists() {
        let a = arch::Arch {
            yay: nettest::www().join("aur/rpc").exists(),
        };
        for (c, w, secs) in arch::steps(&a) {
            slow.push((leak(c), leak(w), secs));
        }
    }
    let steps = steps.into_iter().map(|(c, w)| (c, w, 120));
    let only = std::env::var("XTASK_ONLY").ok();
    let picked = |s: &(&str, &str, u64)| only.as_deref().is_none_or(|o| s.0.contains(o));
    for (cmd, want, secs) in steps.chain(slow).filter(picked) {
        let _ = stdin.write_all(format!("{cmd}\n").as_bytes());
        let _ = stdin.flush();
        let Some(end) = wait_for(want, at, secs) else {
            return fail(format!("`{cmd}` did not print `{want}`"), &mut child);
        };
        at = end;
        println!("xtask: shell session: `{cmd}` -> {want}");
    }
    // Phase 7: a KMS program shows a red|blue frame (SETCRTC), then flips
    // to a green one (PAGE_FLIP); QEMU's screen is checked in both states,
    // and once more after it ends, when the console has the screen back.
    let send = |cmd: &str| {
        let mut w = &stdin;
        let _ = w.write_all(format!("{cmd}\n").as_bytes());
        let _ = w.flush();
    };
    // Phase 8: USB. A command typed on the USB keyboard (xHCI, HID boot
    // protocol) reaches the shell; the USB mouse's motion reaches evdev.
    if let Err(e) = type_usb("echo USB-$((6*7))\n") {
        return fail(format!("usb: {e}"), &mut child);
    }
    let Some(end) = wait_for("USB-42", at, 60) else {
        return fail(
            "usb: the line typed on the USB keyboard did not run".into(),
            &mut child,
        );
    };
    at = end;
    println!("xtask: shell session: USB keyboard: `echo USB-$((6*7))` -> USB-42");
    send(
        "(dd if=/dev/input/event1 bs=24 count=1 2>/dev/null | wc -c | sed 's/^/MOUSE-BYTES=/') & sleep 1; echo MOVE-$((3+3))",
    );
    let Some(end) = wait_for("MOVE-6", at, 30) else {
        return fail("usb: the mouse reader did not start".into(), &mut child);
    };
    at = end;
    if let Err(e) = qmp(
        "{\"execute\":\"input-send-event\",\"arguments\":{\"events\":[{\"type\":\"rel\",\"data\":{\"axis\":\"x\",\"value\":20}}]}}",
    ) {
        return fail(format!("usb: {e}"), &mut child);
    }
    let Some(end) = wait_for("MOUSE-BYTES=24", at, 30) else {
        return fail("usb: no evdev event from the USB mouse".into(), &mut child);
    };
    at = end;
    println!("xtask: shell session: USB mouse: motion -> one evdev event (24 bytes)");
    send(
        "(dd if=/dev/input/event2 bs=24 count=3 2>/dev/null | od -An -v -w24 -td2 -j16 | awk '{printf \"%s:%s:%s \", $1, $2, $3}' | sed 's/^/TABLET=/') & sleep 1; echo POINT-$((3+4))",
    );
    let Some(end) = wait_for("POINT-7", at, 30) else {
        return fail("usb: the tablet reader did not start".into(), &mut child);
    };
    at = end;
    if let Err(e) = qmp(
        "{\"execute\":\"input-send-event\",\"arguments\":{\"events\":[{\"type\":\"abs\",\"data\":{\"axis\":\"x\",\"value\":16384}},{\"type\":\"abs\",\"data\":{\"axis\":\"y\",\"value\":8192}}]}}",
    ) {
        return fail(format!("usb: {e}"), &mut child);
    }
    let Some(end) = wait_for("TABLET=3:0:16384 3:1:8192 0:0:0", at, 30) else {
        return fail("usb: no position from the USB tablet".into(), &mut child);
    };
    at = end;
    println!("xtask: shell session: USB tablet: evdev has where it points");
    // Devices that come and go: a stick, a keyboard, a network card.
    let id = "\"arguments\":{\"id\":";
    let add = "{\"execute\":\"device_add\",\"arguments\":{\"bus\":\"xhci2.0\",\"port\":";
    let stick = "head -c 16 /dev/sdc 2>/dev/null | grep -c LATE-STICK | sed 's/^/STICKS=/'";
    let wait_until = |what: &str, want: &str| {
        format!(
            "for i in $(seq 40); do [ \"$({what})\" = {want} ] && break; sleep 0.5; done; {what}"
        )
    };
    let cards = "grep -c eth /proc/net/dev | sed 's/^/CARDS=/'";
    let keyboards = "dmesg | grep -c 'usb:.*keyboard' | sed 's/^/KEYBOARDS=/'";
    for (command, look, want) in [
        (
            format!(
                "{add}\"3\",\"driver\":\"usb-storage\",\"drive\":\"late\",\"id\":\"ulate\"}}}}"
            ),
            wait_until(stick, "STICKS=1"),
            "STICKS=1",
        ),
        (
            format!("{{\"execute\":\"device_del\",{id}\"ulate\"}}}}"),
            wait_until(
                "ls /dev/sdc 2>/dev/null | wc -l | sed 's/^/LEFT=/'",
                "LEFT=0",
            ),
            "LEFT=0",
        ),
        (
            format!("{add}\"4\",\"driver\":\"usb-kbd\",\"id\":\"ukbd2\"}}}}"),
            wait_until(keyboards, "KEYBOARDS=2"),
            "KEYBOARDS=2",
        ),
        (
            format!("{{\"execute\":\"device_del\",{id}\"unet2\"}}}}"),
            wait_until(cards, "CARDS=5"),
            "CARDS=5",
        ),
        (
            format!("{add}\"2\",\"driver\":\"usb-net\",\"netdev\":\"net4\",\"id\":\"unet5\"}}}}"),
            wait_until(cards, "CARDS=6"),
            "CARDS=6",
        ),
    ] {
        if let Err(e) = qmp(&command) {
            return fail(format!("usb: {command}: {e}"), &mut child);
        }
        send(&look);
        let Some(end) = wait_for(&format!("\n{want}"), at, 60) else {
            return fail(format!("usb: after {command}: no {want}"), &mut child);
        };
        at = end;
        println!("xtask: shell session: USB: {command} -> {want}");
    }
    let check_screen = |what: &str, want: &[&str], child: &mut std::process::Child| {
        // The kernel copies to the screen at once; give QEMU's display a moment.
        std::thread::sleep(Duration::from_millis(500));
        let points = [(0.25, 0.5), (0.5, 0.5), (0.75, 0.5)];
        match screen(&points) {
            Ok((w, h, got)) if got == want => {
                println!("xtask: shell session: {what}: {w}x{h} screen is {got:?}");
                Ok(())
            }
            Ok((w, h, got)) => fail(
                format!(
                    "{what}: the {w}x{h} screen is {got:?} (left, centre, right), not {want:?}"
                ),
                child,
            ),
            Err(e) => fail(format!("{what}: screendump: {e}"), child),
        }
    };
    let cmd = "drmtest --pause &";
    send(cmd);
    let Some(end) = wait_for("DRMTEST-SHOWN", at, 60) else {
        return fail(format!("`{cmd}` did not print `DRMTEST-SHOWN`"), &mut child);
    };
    let log = text();
    for line in log[at..end].lines() {
        if let Some(i) = line.find("drm: ").or_else(|| line.find("evdev: ")) {
            println!("xtask: shell session:   {}", line[i..].trim_end());
        }
    }
    at = end;
    println!("xtask: shell session: `{cmd}` -> DRMTEST-SHOWN");
    // The centre column is the first of the right half.
    check_screen("SETCRTC", &["red", "blue", "blue"], &mut child)?;
    let cmd = "kill -USR1 $!";
    send(cmd);
    let Some(end) = wait_for("DRMTEST-CURSOR", at, 60) else {
        return fail(
            format!("`{cmd}` did not print `DRMTEST-CURSOR`"),
            &mut child,
        );
    };
    let log = text();
    for line in log[at..end].lines() {
        if let Some(i) = line.find("drm: ") {
            println!("xtask: shell session:   {}", line[i..].trim_end());
        }
    }
    at = end;
    println!("xtask: shell session: `{cmd}` -> DRMTEST-CURSOR");
    // The cursor is an opaque red 64x64 image centred on the screen, so
    // only the middle sample point is covered.
    check_screen("CURSOR", &["green", "red", "green"], &mut child)?;
    let cmd = "kill -USR1 $!";
    send(cmd);
    let Some(end) = wait_for("DRMTEST-OK ", at, 60) else {
        return fail(format!("`{cmd}` did not print `DRMTEST-OK`"), &mut child);
    };
    let log = text();
    for line in log[at..end].lines() {
        if let Some(i) = line.find("drm: ") {
            println!("xtask: shell session:   {}", line[i..].trim_end());
        }
    }
    at = end;
    let size: String = log[at..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    println!("xtask: shell session: `{cmd}` -> DRMTEST-OK {size}");
    check_screen("cursor hidden", &["green", "green", "green"], &mut child)?;
    let cmd = "kill $!; wait; echo KILLED-$((40 + 2))";
    send(cmd);
    if wait_for("KILLED-42", at, 60).is_none() {
        return fail(format!("`{cmd}` did not print `KILLED-42`"), &mut child);
    }
    println!("xtask: shell session: `{cmd}` -> KILLED-42");
    check_screen("console", &["other", "other", "other"], &mut child)?;
    // Phase 7 demo: Ubuntu's Wayland compositor on /dev/dri/card0 and
    // evdev, and a client drawing into it: the screen must show the
    // client's pattern, a key press (Esc) must reach the client, and the
    // console must come back when weston ends.
    if rootfs.join("weston").exists() {
        // Types `cmd`; returns where `want` ends in the output after `from`.
        let step =
            |cmd: &str, want: &str, from: usize, secs: u64, child: &mut std::process::Child| {
                send(cmd);
                match wait_for(want, from, secs) {
                    Some(end) => {
                        println!("xtask: shell session: `{cmd}` -> {want}");
                        Ok(end)
                    }
                    None => fail(format!("`{cmd}` did not print `{want}`"), child).map(|()| from),
                }
            };
        // XTASK_WESTON_ENV: more variables for weston (debugging), whose
        // stderr then goes to /tmp/weston.err.
        let weston_env = std::env::var("XTASK_WESTON_ENV").ok();
        let weston_cmd = format!(
            "XDG_RUNTIME_DIR=/run/user/0 LIBSEAT_BACKEND=noop {}weston --backend=drm --renderer=pixman --shell=kiosk --log=/tmp/weston.log {}& WESTON=$!; echo WESTON-$((1+1))",
            weston_env
                .as_ref()
                .map(|v| format!("{v} "))
                .unwrap_or_default(),
            if weston_env.is_some() {
                "2>/tmp/weston.err "
            } else {
                ""
            },
        );
        at = step(&weston_cmd, "WESTON-2", at, 30, &mut child)?;
        at = step(
            "for i in $(seq 240); do W=$(ls /run/user/0 | grep -v lock); [ -n \"$W\" ] && break; sleep 0.5; done; echo SOCKET-$W",
            "SOCKET-wayland-",
            at,
            150,
            &mut child,
        )?;
        at = step(
            "XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=$W weston-simple-shm & echo CLIENT-$((1+2))",
            "CLIENT-3",
            at,
            30,
            &mut child,
        )?;
        // The client fills the screen (kiosk shell) with a many-coloured
        // pattern; the console and an empty desktop have few colours.
        let start = std::time::Instant::now();
        loop {
            match screen_colours() {
                Ok((w, h, distinct, top)) if distinct >= 500 && top < 0.5 => {
                    println!(
                        "xtask: shell session: weston: the {w}x{h} screen shows the client ({distinct} colours, the commonest on {:.0}%)",
                        top * 100.0
                    );
                    break;
                }
                Ok((w, h, distinct, top)) if start.elapsed() > Duration::from_secs(120) => {
                    return fail(
                        format!(
                            "weston: the {w}x{h} screen has {distinct} colours, the commonest on {:.0}%: no client",
                            top * 100.0
                        ),
                        &mut child,
                    );
                }
                Ok(_) => std::thread::sleep(Duration::from_secs(1)),
                Err(e) => return fail(format!("weston: screendump: {e}"), &mut child),
            }
        }
        // Esc, through the PS/2 keyboard, evdev, libinput and weston:
        // weston-simple-shm quits on it.
        if let Err(e) = send_key("esc") {
            return fail(format!("weston: send-key: {e}"), &mut child);
        }
        let Some(end) = wait_for("simple-shm exiting", at, 60) else {
            return fail(
                "weston: weston-simple-shm did not quit on Esc".into(),
                &mut child,
            );
        };
        at = end;
        println!("xtask: shell session: weston: Esc -> simple-shm exiting");
        // weston (seat "noop") leaves the console's keyboard on, so the Esc
        // reached BusyBox's shell too, which takes it with the next 15
        // characters typed as an escape sequence when they come together
        // (slow machines). Type a marker until the shell answers it.
        let mut synced = false;
        for _ in 0..5 {
            send("echo SYNC-$((8*8))");
            if let Some(end) = wait_for("SYNC-64", at, 20) {
                at = end;
                synced = true;
                break;
            }
        }
        if !synced {
            return fail(
                "weston: the shell did not answer after Esc".into(),
                &mut child,
            );
        }
        // Phase 8 demo: Firefox as a Wayland client of weston, showing the
        // test page (red on top, blue below) full screen.
        if firefox {
            // Without KVM a frame can take longer than the 60th of a second
            // Firefox gives it: it then draws all the time, and what it does
            // when idle (loading the page) never comes. Ask for fewer.
            if !have_kvm() {
                at = step(
                    "echo 'pref(\"layout.frame_rate\", 5);' >> /opt/firefox/defaults/pref/segos.js; echo RATE-$((2+3))",
                    "RATE-5",
                    at,
                    30,
                    &mut child,
                )?;
            }
            at = step(
                &format!(
                    "XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=$W MOZ_ENABLE_WAYLAND=1 HOME=/root MOZ_CRASHREPORTER_DISABLE=1 MOZ_DISABLE_AUTO_SAFE_MODE=1 {}firefox --kiosk file://{}/page.html > /tmp/ffw.log 2>&1 & FF=$!; echo FIREFOX-$((2+2))",
                    // XTASK_FF_ENV: more variables for Firefox (debugging).
                    std::env::var("XTASK_FF_ENV")
                        .map(|v| v + " ")
                        .unwrap_or_default(),
                    firefox::TEST_DIR
                ),
                "FIREFOX-4",
                at,
                30,
                &mut child,
            )?;
            let start = std::time::Instant::now();
            // XTASK_DEBUG_FF: every two minutes, what each thread is doing
            // (its state and system call) and the screen, kept as
            // target/ff-<seconds>.ppm.
            let debug = std::env::var_os("XTASK_DEBUG_FF").is_some();
            let mut last_dump = start;
            // Firefox draws into a desynchronized subsurface; weston only
            // lists a subsurface's first buffer when it next repaints the
            // output, which the parent's commits normally cause. When
            // Firefox's toplevel finishes painting before the subsurface's
            // first frame (a matter of timing), nothing repaints, the
            // subsurface gets no frame callbacks, and after some seconds
            // Firefox believes it is occluded and stops for good. A pointer
            // motion schedules a repaint, as a person moving the mouse
            // would: a small one each second, before Firefox gives up.
            // (SegOS's own desktop repaints for a subsurface by itself.)
            let mut last_nudge = start;
            let mut nudge = 4;
            loop {
                if last_nudge.elapsed() > Duration::from_secs(1) {
                    last_nudge = std::time::Instant::now();
                    nudge = -nudge;
                    let _ = qmp(&format!(
                        "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{{\"type\":\"rel\",\"data\":{{\"axis\":\"x\",\"value\":{nudge}}}}}]}}}}"
                    ));
                }
                if debug && last_dump.elapsed() > Duration::from_secs(120) {
                    last_dump = std::time::Instant::now();
                    let _ = std::fs::copy(
                        root().join("target/screen.ppm"),
                        root().join(format!("target/ff-{}.ppm", start.elapsed().as_secs())),
                    );
                    send(
                        "for t in /proc/[0-9]*/task/*; do echo \"T $t $(cat $t/comm) $(cut -d' ' -f3 $t/stat) $(cat $t/syscall)\"; done 2>/dev/null | grep -v ' sh \\| ash \\| cat \\| cut '; grep -a 'xdg_\\|wl_surface\\|wl_display\\|zwp\\|wl_shm' /tmp/ffw.log | tail -25; tail -5 /tmp/ffw.log; tail -5 /tmp/weston.log",
                    );
                }
                match screen(&[(0.5, 0.3), (0.5, 0.85)]) {
                    Ok((w, h, got)) if got == ["red", "blue"] => {
                        println!(
                            "xtask: shell session: weston: Firefox shows the page on the {w}x{h} screen ({:.0} s)",
                            start.elapsed().as_secs_f64()
                        );
                        break;
                    }
                    Ok((w, h, got))
                        if start.elapsed() > Duration::from_secs(if debug { 400 } else { 900 }) =>
                    {
                        let _ = step(
                            "tail -20 /tmp/ffw.log; echo FFLOG-$((5+5))",
                            "FFLOG-10",
                            at,
                            20,
                            &mut child,
                        );
                        // The whole logs, onto the USB stick from its second
                        // MiB (target/usbstick.img, for a look afterwards).
                        if debug {
                            let _ = step(
                                "for d in /dev/sd?; do [ \"$(head -c 16 $d)\" = SEGOS-USB-STICK! ] && S=$d; done; for f in /tmp/ffw.log /tmp/weston.log /tmp/weston.err; do echo \"=== $f\"; cat $f; done 2>&1 | dd of=$S bs=65536 seek=16 conv=notrunc 2>/dev/null; sync; echo SAVED-$((6+6))",
                                "SAVED-12",
                                at,
                                120,
                                &mut child,
                            );
                        }
                        return fail(
                            format!(
                                "weston: the {w}x{h} screen is {got:?} (top, bottom), not Firefox's page"
                            ),
                            &mut child,
                        );
                    }
                    Ok(_) => std::thread::sleep(Duration::from_secs(2)),
                    Err(e) => return fail(format!("weston: screendump: {e}"), &mut child),
                }
            }
            at = step(
                "kill $FF; wait $FF; echo FIREFOX-ENDED-$((3+4))",
                "FIREFOX-ENDED-7",
                at,
                60,
                &mut child,
            )?;
        }
        step(
            "kill $WESTON; wait; grep -c 'caught signal 15' /tmp/weston.log | sed 's/^/WESTON-SIGNALS=/'",
            "WESTON-SIGNALS=1",
            at,
            60,
            &mut child,
        )?;
        match screen_colours() {
            Ok((w, h, distinct, top)) if distinct < 16 && top > 0.8 => {
                println!(
                    "xtask: shell session: weston ended: the {w}x{h} screen is the console again"
                );
            }
            Ok((w, h, distinct, top)) => {
                return fail(
                    format!(
                        "weston ended: the {w}x{h} screen has {distinct} colours, the commonest on {:.0}%: not the console",
                        top * 100.0
                    ),
                    &mut child,
                );
            }
            Err(e) => return fail(format!("weston ended: screendump: {e}"), &mut child),
        }
    }
    // SegOS's own desktop: segdesk with segterm in it. The screen must
    // show the desktop, a command typed on the USB keyboard must reach
    // the shell in the terminal (keys: evdev, segdesk, Wayland, segterm,
    // a pseudo-terminal), and Ctrl+Alt+Backspace must bring the console
    // back.
    if rootfs.join("segdesk").exists() {
        send(
            "segdesk --run 'segterm -e sh' > /tmp/segdesk.log 2>&1 & SD=$!; echo SEGDESK-$((3*3))",
        );
        let Some(end) = wait_for("SEGDESK-9", at, 30) else {
            return fail("segdesk did not start".into(), &mut child);
        };
        at = end;
        let start = std::time::Instant::now();
        loop {
            match screen_colours() {
                // The pixel theme keeps to a 16-colour palette (plus
                // shades); the console has fewer than 16.
                Ok((w, h, distinct, top)) if distinct >= 24 && top < 0.6 => {
                    println!(
                        "xtask: shell session: segdesk: the {w}x{h} screen shows the desktop ({distinct} colours)"
                    );
                    break;
                }
                Ok((w, h, distinct, _)) if start.elapsed() > Duration::from_secs(60) => {
                    return fail(
                        format!("segdesk: the {w}x{h} screen has {distinct} colours: no desktop"),
                        &mut child,
                    );
                }
                Ok(_) => std::thread::sleep(Duration::from_secs(1)),
                Err(e) => return fail(format!("segdesk: screendump: {e}"), &mut child),
            }
        }
        // segterm's window opens with the keyboard's focus.
        std::thread::sleep(Duration::from_secs(5));
        let mut typed = false;
        for _ in 0..3 {
            if let Err(e) = type_usb("echo TERM-$((6*7)) > /tmp/segterm.txt\n") {
                return fail(format!("segdesk: send-key: {e}"), &mut child);
            }
            send(
                "for i in $(seq 20); do [ -s /tmp/segterm.txt ] && break; sleep 0.5; done; cat /tmp/segterm.txt; echo TYPED-$((5*5))",
            );
            if let Some(end) = wait_for("TYPED-25", at, 30) {
                let got = text().get(at..end).unwrap_or("").to_string();
                at = end;
                if got.contains("TERM-42") {
                    typed = true;
                    break;
                }
            }
        }
        if !typed {
            send("cat /tmp/segdesk.log; echo SDLOG-$((2*9))");
            wait_for("SDLOG-18", at, 20);
            return fail(
                "segdesk: what was typed did not reach segterm's shell".into(),
                &mut child,
            );
        }
        println!("xtask: shell session: segdesk: typed in segterm -> TERM-42");
        // The desktop's programs have a session bus.
        if rootfs.join("dbus-daemon").exists() {
            if let Err(e) = type_usb("env > /tmp/env.txt\n") {
                return fail(format!("segdesk: send-key: {e}"), &mut child);
            }
            send(
                "for i in $(seq 20); do [ -s /tmp/env.txt ] && break; sleep 0.5; done; sleep 1; (export $(grep ^DBUS_SESSION /tmp/env.txt); dbus-send --session --print-reply --dest=org.freedesktop.DBus / org.freedesktop.DBus.GetId > /dev/null; echo SDBUS-$(($?+5))-${DBUS_SESSION_BUS_ADDRESS##*/})",
            );
            let Some(end) = wait_for("SDBUS-5-bus", at, 40) else {
                return fail("segdesk: its programs have no bus".into(), &mut child);
            };
            at = end;
            println!("xtask: shell session: segdesk: its programs' bus answers");
        }
        // A Windows program's window, next to the terminal's: green, and
        // it writes what is typed there up to a full stop.
        if windows.exists() {
            send(
                "(XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=wayland-1 /usr/share/segos-test/wintest.exe window /tmp/win.txt > /tmp/win.log 2>&1; echo $? > /tmp/win.st) & echo SDWINDOWS-$((4*4))",
            );
            let Some(end) = wait_for("SDWINDOWS-16", at, 30) else {
                return fail(
                    "segdesk: the Windows program did not start".into(),
                    &mut child,
                );
            };
            at = end;
            let start = std::time::Instant::now();
            loop {
                match screen(&[(0.5, 0.3), (0.5, 0.6)]) {
                    Ok((_, _, got)) if got == ["green", "green"] => break,
                    Ok((w, h, got)) if start.elapsed() > Duration::from_secs(60) => {
                        send("cat /tmp/win.log; echo WINLOG-$((6+6))");
                        wait_for("WINLOG-12", at, 20);
                        show_screen();
                        return fail(
                            format!("segdesk: the {w}x{h} screen is {got:?}, not a Windows window"),
                            &mut child,
                        );
                    }
                    Ok(_) => std::thread::sleep(Duration::from_secs(1)),
                    Err(e) => return fail(format!("segdesk: screendump: {e}"), &mut child),
                }
            }
            if let Err(e) = type_usb("Typed 7.") {
                return fail(format!("segdesk: send-key: {e}"), &mut child);
            }
            send(
                "for i in $(seq 60); do [ -s /tmp/win.st ] && break; sleep 0.5; done; echo \"WINDOW-$(cat /tmp/win.st)-$(cat /tmp/win.txt)-END\"",
            );
            let Some(end) = wait_for("WINDOW-0-Typed 7-END", at, 60) else {
                return fail(
                    "segdesk: the Windows program got other keys".into(),
                    &mut child,
                );
            };
            at = end;
            println!("xtask: shell session: segdesk: a Windows program's window -> Typed 7");
        }
        // An X11 program's window (Ubuntu's xterm): green, and what is
        // typed there reaches the shell in it.
        if rootfs.join("xterm").exists() {
            send(
                "(XDG_RUNTIME_DIR=/run/user/0 DISPLAY=:0 xterm -bg '#00ff00' -geometry 80x24 -e sh -c 'read a; echo \"X11-$a-END\" > /tmp/x11.txt' > /tmp/x11.log 2>&1; echo $? > /tmp/x11.st) & echo SDXTERM-$((4*4))",
            );
            let Some(end) = wait_for("SDXTERM-16", at, 30) else {
                return fail("segdesk: xterm did not start".into(), &mut child);
            };
            at = end;
            let start = std::time::Instant::now();
            loop {
                match screen(&[(0.5, 0.45), (0.5, 0.55)]) {
                    Ok((_, _, got)) if got == ["green", "green"] => break,
                    Ok((w, h, got)) if start.elapsed() > Duration::from_secs(60) => {
                        send("cat /tmp/x11.log; tail /tmp/segdesk.log; echo X11LOG-$((6+6))");
                        wait_for("X11LOG-12", at, 20);
                        show_screen();
                        return fail(
                            format!("segdesk: the {w}x{h} screen is {got:?}, not an X11 window"),
                            &mut child,
                        );
                    }
                    Ok(_) => std::thread::sleep(Duration::from_secs(1)),
                    Err(e) => return fail(format!("segdesk: screendump: {e}"), &mut child),
                }
            }
            if let Err(e) = type_usb("typed 8\n") {
                return fail(format!("segdesk: send-key: {e}"), &mut child);
            }
            send(
                "for i in $(seq 60); do [ -s /tmp/x11.st ] && break; sleep 0.5; done; echo \"XTERM-$(cat /tmp/x11.st)-$(cat /tmp/x11.txt)\"",
            );
            let Some(end) = wait_for("XTERM-0-X11-typed 8-END", at, 60) else {
                return fail("segdesk: the X11 program got other keys".into(), &mut child);
            };
            at = end;
            println!("xtask: shell session: segdesk: an X11 program's window -> typed 8");
        }
        // Phase 8 demo on SegOS's own desktop: Firefox as a client of
        // segdesk, full screen (maximised under the title bar), showing
        // the test page: red on top, blue below.
        if firefox {
            send(&format!(
                "XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=wayland-1 MOZ_ENABLE_WAYLAND=1 HOME=/root MOZ_CRASHREPORTER_DISABLE=1 MOZ_DISABLE_AUTO_SAFE_MODE=1 firefox --kiosk file://{}/page.html > /tmp/ffsd.log 2>&1 & FF=$!; echo SDFIREFOX-$((4*4))",
                firefox::TEST_DIR
            ));
            let Some(end) = wait_for("SDFIREFOX-16", at, 30) else {
                return fail("segdesk: Firefox did not start".into(), &mut child);
            };
            at = end;
            let start = std::time::Instant::now();
            loop {
                match screen(&[(0.5, 0.3), (0.5, 0.85)]) {
                    Ok((w, h, got)) if got == ["red", "blue"] => {
                        println!(
                            "xtask: shell session: segdesk: Firefox shows the page on the {w}x{h} screen ({:.0} s)",
                            start.elapsed().as_secs_f64()
                        );
                        break;
                    }
                    Ok((w, h, got)) if start.elapsed() > Duration::from_secs(900) => {
                        send(
                            "tail -20 /tmp/ffsd.log; tail -20 /tmp/segdesk.log; echo FFLOG-$((6+6))",
                        );
                        wait_for("FFLOG-12", at, 20);
                        show_screen();
                        return fail(
                            format!(
                                "segdesk: the {w}x{h} screen is {got:?} (top, bottom), not Firefox's page"
                            ),
                            &mut child,
                        );
                    }
                    Ok(_) => std::thread::sleep(Duration::from_secs(2)),
                    Err(e) => return fail(format!("segdesk: screendump: {e}"), &mut child),
                }
            }
            send("kill $FF; wait $FF; echo SDFIREFOX-ENDED-$((3*7))");
            let Some(end) = wait_for("SDFIREFOX-ENDED-21", at, 60) else {
                return fail("segdesk: Firefox did not end".into(), &mut child);
            };
            at = end;
        }
        if let Err(e) = send_keys(&["ctrl", "alt", "backspace"]) {
            return fail(format!("segdesk: send-key: {e}"), &mut child);
        }
        send("wait $SD; echo SEGDESK-ENDED-$?");
        if wait_for("SEGDESK-ENDED-0", at, 30).is_none() {
            return fail(
                "segdesk did not quit on Ctrl+Alt+Backspace".into(),
                &mut child,
            );
        }
        println!("xtask: shell session: segdesk: Ctrl+Alt+Backspace -> ended");
        match screen_colours() {
            Ok((w, h, distinct, top)) if distinct < 16 && top > 0.8 => {
                println!(
                    "xtask: shell session: segdesk ended: the {w}x{h} screen is the console again"
                );
            }
            Ok((w, h, distinct, _)) => {
                return fail(
                    format!(
                        "segdesk ended: the {w}x{h} screen has {distinct} colours: not the console"
                    ),
                    &mut child,
                );
            }
            Err(e) => return fail(format!("segdesk ended: screendump: {e}"), &mut child),
        }
    }
    let _ = stdin.write_all(b"poweroff -f\n");
    let _ = stdin.flush();
    let start = std::time::Instant::now();
    loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            if s.success() {
                // The whole serial output, kept on success too (the gap
                // sweep's report is in it).
                let _ = std::fs::write(root().join("target/serial.log"), text());
                println!("xtask: shell session: `poweroff -f` turned the machine off");
                if played_tone {
                    return check_tone();
                }
                return Ok(());
            }
            return fail(format!("QEMU ended with {s} after poweroff"), &mut child);
        }
        if start.elapsed() > Duration::from_secs(30) {
            return fail(
                "`poweroff -f` did not turn the machine off".into(),
                &mut child,
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
