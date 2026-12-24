//! Installing the Linux edition. Its live system is a squashfs, with what
//! was written since in memory on top (linux/init): the disk gets file
//! systems of its own, made for its size, and a copy of the files.

use crate::disk::Guid;
use std::io;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Where linux/init mounts the live system's files, as they came.
const FILES: &str = "/run/live/system";
/// The EFI system partition: kernels, their drivers and microcode, for a
/// few of them.
pub const BOOT_BYTES: u64 = 1 << 30;

pub struct Live {
    /// The disk it runs from.
    pub disk: String,
    /// What its files take when they are not compressed.
    pub bytes: u64,
}

impl Live {
    /// None on a system that is no live one of this kind.
    pub fn find() -> Option<Live> {
        let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
        let device = mounts.lines().find_map(|l| {
            let mut f = l.split(' ');
            let (device, at) = (f.next()?, f.next()?);
            (at == FILES).then(|| device.strip_prefix("/dev/"))?
        })?;
        let behind = format!("/sys/block/{device}/loop/backing_file");
        let behind = std::fs::read_to_string(behind).ok()?;
        // (The build writes it down: counting takes long.)
        let about = std::fs::read_to_string("/etc/segos-live").ok()?;
        let bytes = about.lines().find_map(|l| l.strip_prefix("bytes "))?;
        Some(Live {
            disk: behind.trim().trim_start_matches("/dev/").into(),
            bytes: bytes.trim().parse().ok()?,
        })
    }

    /// What it takes on a disk, with a file system around it.
    pub fn root_bytes(&self) -> u64 {
        self.bytes + self.bytes / 8 + (256 << 20)
    }

    /// Copies the files to `to`; tells how much of them is there.
    pub fn copy(&self, to: &str, mut tell: impl FnMut(f32)) -> io::Result<()> {
        let before = used(to)?;
        let mut child = Command::new("cp")
            .args(["-a", &format!("{FILES}/."), to])
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        while child.try_wait()?.is_none() {
            std::thread::sleep(Duration::from_millis(500));
            let done = used(to)?.saturating_sub(before);
            tell((done as f32 / self.bytes as f32).min(1.0));
        }
        finish("cp", child.wait_with_output()?)
    }
}

/// Bytes in use on the file system `at` is on.
fn used(at: &str) -> io::Result<u64> {
    unsafe extern "C" {
        fn statvfs(path: *const u8, buf: *mut u64) -> i32;
    }
    // unsigned longs: block size, fragment size, blocks, free ones, ...
    let mut b = [0u64; 32];
    let path = [at.as_bytes(), b"\0"].concat();
    // SAFETY: larger than a struct statvfs (112 bytes).
    match unsafe { statvfs(path.as_ptr(), b.as_mut_ptr()) } {
        0 => Ok((b[2] - b[3]) * b[1]),
        _ => Err(io::Error::last_os_error()),
    }
}

fn finish(what: &str, out: std::process::Output) -> io::Result<()> {
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let text = text.lines().next().unwrap_or("it failed");
    Err(io::Error::other(format!("{what}: {text}")))
}

pub fn run(program: &str, args: &[&str]) -> io::Result<()> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| io::Error::other(format!("{program}: {e}")))?;
    finish(program, out)
}

/// Has the new system at `t` make its own keys, which pacman checks
/// packages with, and gives it a number of its own.
pub fn keyring(t: &str) -> io::Result<()> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let id = id.replace('-', "");
    std::fs::write(format!("{t}/etc/machine-id"), id)?;
    const MAKE: &str = "mount --bind /dev \"$1/dev\" && mount -t proc proc \"$1/proc\" && \
        mount -t tmpfs tmpfs \"$1/run\" && chroot \"$1\" /usr/lib/segos/keyring; made=$?; \
        umount \"$1/run\"; umount \"$1/proc\"; umount \"$1/dev\"; exit $made";
    run("sh", &["-c", MAKE, "sh", t])
}

/// The new system, whose files are at `t`: how it starts, and nothing of
/// the live one.
pub fn configure(t: &str, boot: &Guid, root: &Guid) -> io::Result<()> {
    let [boot, root] = [boot, root].map(crate::disk::guid_text);
    std::fs::write(
        format!("{t}/etc/fstab"),
        format!(
            "# What is mounted at the start.\n\
             PARTUUID={root} / ext4 rw,noatime 0 1\n\
             PARTUUID={boot} /boot vfat rw,noatime,umask=0077 0 2\n"
        ),
    )?;
    // The user of the live system, who may do everything.
    let auto = format!("{t}/etc/segdesk/autologin");
    if let Ok(name) = std::fs::read_to_string(&auto) {
        let name = name.trim();
        segauth::remove_user(t, name)?;
        if segauth::valid_name(name) {
            let _ = std::fs::remove_dir_all(format!("{t}/home/{name}"));
        }
        std::fs::remove_file(auto)?;
    }
    let _ = std::fs::remove_file(format!("{t}/etc/sudoers.d/segos-live"));
    // The boot partition.
    let dir = format!("{t}/boot/EFI/BOOT");
    std::fs::create_dir_all(&dir)?;
    std::fs::copy(
        format!("{t}/usr/share/segos/BOOTX64.EFI"),
        format!("{dir}/BOOTX64.EFI"),
    )?;
    run("chroot", &[t, "/usr/bin/segos-initramfs"])?;
    // A computer with a serial port keeps its console there too.
    let used = std::fs::read_to_string("/proc/consoles").unwrap_or_default();
    let line = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let consoles: String = line
        .split_whitespace()
        .filter(|w| {
            let name = w.strip_prefix("console=").unwrap_or("-");
            let name = name.split(',').next().unwrap_or(name);
            used.lines().any(|l| l.split(' ').next() == Some(name)) || name == "tty0"
        })
        .map(|w| format!(" {w}"))
        .collect();
    std::fs::write(
        format!("{t}/boot/linux/cmdline"),
        format!("segos.root={root} quiet loglevel=3{consoles}\n"),
    )?;
    // With this file the start asks which system, where there are others.
    std::fs::write(
        format!("{t}/boot/linux/menu"),
        "asks which system to start\n",
    )
}

/// Runs `work` while the firmware's variables may be written to: Artix
/// mounts them read-only.
pub fn with_variables<T>(work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    const VARIABLES: &str = "/sys/firmware/efi/efivars";
    let again = |how: &str| {
        let how = format!("remount,{how}");
        run("mount", &["-o", &how, VARIABLES])
    };
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let locked = mounts.lines().any(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        f.get(1) == Some(&VARIABLES) && f.get(3).is_some_and(|o| o.split(',').any(|o| o == "ro"))
    });
    if !locked {
        return work();
    }
    again("rw")?;
    let done = work();
    let _ = again("ro");
    done
}
