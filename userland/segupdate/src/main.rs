//! `segos-update`: installs the newest SegOS over this one (see lib.rs).

use segupdate::apply::Target;
use std::ffi::CString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const USAGE: &str = "\
usage: segos-update [--check] [--apps] [--from URL|DIRECTORY]
  --check   only say whether there is an update (anyone may)
  --apps    then update the programs installed with pacman too
  --from    where to look for it (instead of /etc/segos/update.url)
  --ask     as a program of the desktop: asks about the programs, and waits
            at the end
  --resume  finish an update that was interrupted (done at every start)
  --root DIRECTORY, --boot DIRECTORY
            update the system there, not the running one";

/// Where the running system's boot partition is mounted meanwhile.
const BOOT: &str = "/run/segos-boot";

unsafe extern "C" {
    fn mount(src: *const i8, to: *const i8, ty: *const i8, flags: u64, data: *const u8) -> i32;
    fn umount2(to: *const i8, flags: i32) -> i32;
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

/// The boot partition of the running system: on the root's disk, the last
/// EFI system partition before the root's. Others there are other
/// systems'.
fn boot_partition() -> Option<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    let root = mounts.lines().find_map(|l| {
        let mut w = l.split(' ');
        let (dev, at) = (w.next()?, w.next()?);
        (at == "/").then(|| dev.to_string())
    })?;
    let stem = root.trim_end_matches(|c: char| c.is_ascii_digit());
    let number: usize = root[stem.len()..].parse().ok()?;
    // "/dev/nvme0n1p2" is on "/dev/nvme0n1", "/dev/sda2" on "/dev/sda".
    let disk = match stem.strip_suffix('p') {
        Some(d) if d.ends_with(|c: char| c.is_ascii_digit()) => d,
        _ => stem,
    };
    let mut table = vec![0u8; 34 * 512];
    std::fs::File::open(disk)
        .ok()?
        .read_exact(&mut table)
        .ok()?;
    boot_before(&table, number).map(|n| format!("{stem}{n}"))
}

/// The number of the last EFI system partition before partition `root`, in
/// a disk's first 34 sectors.
fn boot_before(table: &[u8], root: usize) -> Option<usize> {
    const ESP: [u8; 16] = [
        0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9,
        0x3b,
    ];
    let entries = table.get(1024..)?.as_chunks::<128>().0;
    let first = |e: &[u8; 128]| u64::from_le_bytes(e[32..40].try_into().unwrap());
    let root = first(entries.get(root.checked_sub(1)?)?);
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e[..16] == ESP && first(e) < root)
        .max_by_key(|(_, e)| first(e))
        .map(|(i, _)| i + 1)
}

/// The boot partition, mounted until this is dropped.
struct Boot;

impl Boot {
    fn mount() -> io::Result<Boot> {
        let no = |e: String| io::Error::other(format!("the boot partition: {e}"));
        let part = boot_partition().ok_or(no("not found".into()))?;
        std::fs::create_dir_all(BOOT)?;
        let (from, to, ty) = (c(&part), c(BOOT), c("vfat"));
        let r = unsafe {
            mount(
                from.as_ptr().cast(),
                to.as_ptr().cast(),
                ty.as_ptr().cast(),
                0,
                std::ptr::null(),
            )
        };
        if r != 0 {
            return Err(no(format!("{part}: {}", io::Error::last_os_error())));
        }
        let b = Boot;
        if !Path::new(BOOT).join("boot/segkernel").exists() {
            return Err(no(format!("{part} is not SegOS's")));
        }
        Ok(b)
    }
}

impl Drop for Boot {
    fn drop(&mut self) {
        unsafe { umount2(c(BOOT).as_ptr().cast(), 0) };
    }
}

/// A directory of this process's own, gone when it is dropped.
struct Temp(PathBuf);

impl Temp {
    fn new() -> io::Result<Temp> {
        use std::os::unix::fs::DirBuilderExt;
        let p = std::env::temp_dir().join(format!("segos-update-{}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&p)?;
        Ok(Temp(p))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The same command with sudo, which asks for the password.
fn with_sudo() -> io::Result<()> {
    let s = std::process::Command::new("/usr/bin/sudo")
        .arg("/usr/bin/segos-update")
        .args(std::env::args_os().skip(1))
        .status()?;
    std::process::exit(s.code().unwrap_or(1));
}

/// Whether there are programs installed with pacman to update: it has its
/// list of packages once it was used.
fn has_apps() -> bool {
    Path::new("/artix/var/lib/pacman/sync/system.db").exists()
}

fn update_apps() -> io::Result<()> {
    if !has_apps() {
        println!("no programs were installed with pacman");
        return Ok(());
    }
    println!("\nupdating the programs installed with pacman");
    let s = std::process::Command::new("/usr/bin/pacman")
        .arg("-Syu")
        .status()?;
    if !s.success() {
        return Err(io::Error::other("pacman did not finish"));
    }
    Ok(())
}

fn run() -> io::Result<()> {
    let (mut check, mut resume, mut apps) = (false, false, false);
    let (mut from, mut root, mut boot) = (None, PathBuf::from("/"), None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(io::Error::other(USAGE));
        match a.as_str() {
            "--check" => check = true,
            "--resume" => resume = true,
            "--apps" => apps = true,
            "--from" => from = Some(value()?),
            "--root" => root = value()?.into(),
            "--boot" => boot = Some(PathBuf::from(value()?)),
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    let here = root == Path::new("/");
    if here && !check && segauth::caller() != 0 {
        return with_sudo();
    }
    if here && Path::new("/etc/segos-live").exists() {
        return Err(io::Error::other(
            "this is the live disc: install SegOS first",
        ));
    }
    let target = Target { root, boot };
    system(target, from, here, check, resume)?;
    if apps && here && !check {
        update_apps()?;
    }
    Ok(())
}

/// Updates (or with `check` only looks for an update of) SegOS itself.
fn system(
    mut target: Target,
    from: Option<String>,
    here: bool,
    check: bool,
    resume: bool,
) -> io::Result<()> {
    if resume && !target.ready() {
        return Ok(());
    }
    if !target.ready() {
        let read = |p: &str, what: &str| {
            std::fs::read_to_string(target.root.join(p))
                .map(|s| s.trim().to_string())
                .map_err(|e| io::Error::other(format!("{what} (/{p}: {e})")))
        };
        let key = read(segupdate::KEY, "this SegOS was built without an update key")?;
        let key = segupdate::from_hex(&key).and_then(|k| <[u8; 32]>::try_from(k).ok());
        let key = key.ok_or(io::Error::other(format!("/{}: damaged", segupdate::KEY)))?;
        let from = match from {
            Some(f) => f,
            None => read(segupdate::URL, "no address for updates")?,
        };
        let now = target.installed()?.version;
        let (new, text) = {
            let temp = check.then(Temp::new).transpose()?;
            target.offered(&from, &key, temp.as_ref().map(|t| t.0.as_path()))?
        };
        if new.version <= now {
            println!("SegOS is up to date (version {now})");
            return Ok(());
        }
        println!("SegOS version {} is there; this is {now}", new.version);
        if check {
            return Ok(());
        }
        let _mounted = if here && target.boot.is_none() {
            target.boot = Some(BOOT.into());
            Some(Boot::mount()?)
        } else {
            None
        };
        target.download(&from, &new, &text)?;
        return install(&target);
    }
    if check {
        println!("an update is downloaded and not finished: run segos-update");
        return Ok(());
    }
    println!("finishing the interrupted update");
    let _mounted = if here && target.boot.is_none() {
        target.boot = Some(BOOT.into());
        Some(Boot::mount()?)
    } else {
        None
    };
    install(&target)
}

fn install(target: &Target) -> io::Result<()> {
    println!("installing: do not turn the computer off");
    let v = target.install()?;
    println!("SegOS is now version {v}: restart to use it");
    Ok(())
}

/// In a terminal window of its own: sudo asks for the password, and the
/// window stays until its text is read.
fn ask() {
    println!("SegOS looks for a newer version of itself.\n");
    let mut c = std::process::Command::new("/usr/bin/sudo");
    c.arg("/usr/bin/segos-update");
    if has_apps() {
        println!("Update the programs installed with pacman too? [Y/n]");
        let mut say = String::new();
        let _ = io::stdin().read_line(&mut say);
        if !say.trim().to_lowercase().starts_with('n') {
            c.arg("--apps");
        }
    }
    let r = c.status();
    if let Err(e) = r {
        eprintln!("sudo: {e}");
    }
    println!("\nPress Enter to close this window.");
    let _ = io::stdin().read_line(&mut String::new());
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--ask") {
        return ask();
    }
    if let Err(e) = run() {
        eprintln!("segos-update: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn boot_partition_next_to_others() {
        let mut t = vec![0u8; 34 * 512];
        let mut put = |n: usize, esp: bool, first: u64| {
            let e = &mut t[1024 + (n - 1) * 128..][..128];
            if esp {
                e[..16].copy_from_slice(&[
                    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9,
                    0x3e, 0xc9, 0x3b,
                ]);
            } else {
                e[..16].fill(1);
            }
            e[32..40].copy_from_slice(&first.to_le_bytes());
        };
        put(1, true, 2048); // Windows's
        put(3, false, 10_000);
        put(2, true, 50_000); // SegOS's, in a number that was free
        put(5, false, 60_000);
        put(4, true, 90_000);
        assert_eq!(super::boot_before(&t, 5), Some(2));
        assert_eq!(super::boot_before(&t, 3), Some(1));
        assert_eq!(super::boot_before(&t, 0), None);
        assert_eq!(super::boot_before(&t, 999), None);
    }
}
