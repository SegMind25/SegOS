//! The computer's disks and sticks, for the side bar: what the kernel and udev
//! tell of them. UDisks mounts and removes them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq)]
pub struct Drive {
    pub name: String,
    /// `/dev/sda1`
    pub dev: String,
    /// Where its files are, once it is mounted.
    pub at: Option<PathBuf>,
    /// Bytes: all, and free ones.
    pub space: Option<(u64, u64)>,
    /// It can be taken away.
    pub loose: bool,
}

/// In /proc/mounts, a space in a path is `\040`.
fn plain(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .and_then(|o| std::str::from_utf8(o).ok());
        match octal.and_then(|o| u8::from_str_radix(o, 8).ok()) {
            Some(v) if b[i] == b'\\' => {
                out.push(v);
                i += 4;
            }
            _ => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The places where `dev` is mounted, from /proc/mounts.
fn places(mounts: &str, dev: &str) -> Vec<PathBuf> {
    let of = |l: &str| {
        let mut w = l.split(' ');
        let (what, at) = (w.next()?, w.next()?);
        (what == dev).then(|| PathBuf::from(plain(at)))
    };
    mounts.lines().filter_map(of).collect()
}

/// What udev knows of a disk: `E:ID_FS_LABEL=Stick`.
fn told<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|l| l.strip_prefix("E:")?.strip_prefix(key)?.strip_prefix('='))
        .filter(|v| !v.is_empty())
}

/// A partition from which computers start holds nothing of the user's.
const START: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

/// What is to be shown of a disk that udev says this of; its name.
fn shown(udev: &str, bytes: u64) -> Option<String> {
    if told(udev, "ID_FS_USAGE") != Some("filesystem")
        || told(udev, "ID_PART_ENTRY_TYPE") == Some(START)
        || told(udev, "UDISKS_IGNORE") == Some("1")
    {
        return None;
    }
    let label = told(udev, "ID_FS_LABEL").map(String::from);
    Some(label.unwrap_or_else(|| format!("{} disk", crate::ui::size_text(bytes))))
}

pub fn all() -> Vec<Drive> {
    let space = |p: &Path| crate::monitor::disk_space(p);
    let mut out = vec![Drive {
        name: "System".into(),
        dev: String::new(),
        at: Some("/".into()),
        space: space(Path::new("/")),
        loose: false,
    }];
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    let mounts = read("/proc/mounts".into());
    let blocks = std::fs::read_dir("/sys/class/block").into_iter().flatten();
    let mut names: Vec<_> = blocks.flatten().map(|b| b.file_name()).collect();
    names.sort();
    for name in names.iter().filter_map(|n| n.to_str()) {
        if ["loop", "zram", "ram"].iter().any(|k| name.starts_with(k)) {
            continue;
        }
        let sys = Path::new("/sys/class/block").join(name);
        let udev = read(format!("/run/udev/data/b{}", read(sys.join("dev")).trim()).into());
        let bytes = read(sys.join("size")).trim().parse().unwrap_or(0) * 512;
        let Some(label) = shown(&udev, bytes) else {
            continue;
        };
        let dev = format!("/dev/{name}");
        let at = places(&mounts, &dev);
        // (The system's own are not other places: `/`, `/home`, `/boot`.)
        let own = |p: &PathBuf| {
            ["/", "/home", "/boot", "/efi"]
                .iter()
                .any(|o| p == Path::new(o))
                || p.starts_with("/run/live")
        };
        if at.iter().any(own) {
            continue;
        }
        let whole = sys.canonicalize().ok();
        let whole = whole
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.join("removable"));
        let flag = |p: PathBuf| read(p).trim() == "1";
        let loose = told(&udev, "ID_BUS") == Some("usb")
            || flag(sys.join("removable"))
            || whole.is_some_and(flag);
        out.push(Drive {
            name: label,
            dev,
            space: at.first().and_then(|p| space(p)),
            at: at.into_iter().next(),
            loose,
        });
    }
    out
}

fn udisks(what: &str, dev: &str) -> Result<String, String> {
    let out = Command::new("udisksctl")
        .args([what, "-b", dev])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("udisksctl: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    // (Behind the errors' names comes what it is.)
    let last = text.trim().lines().last().unwrap_or("It did not work");
    Err(last.rsplit(": ").next().unwrap_or(last).to_string())
}

/// Makes a disk's files reachable.
pub fn mount(dev: &str) -> Result<(), String> {
    udisks("mount", dev).map(|_| ())
}

/// Writes all that is not on it yet, so that it can be taken away.
pub fn remove(d: &Drive) -> Result<(), String> {
    udisks("unmount", &d.dev)?;
    if d.loose {
        // (Not all can be turned off, and it is safe by now.)
        let _ = udisks("power-off", &d.dev);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_told() {
        let mounts = "/dev/sda1 / ext4 rw 0 0\n/dev/sdb1 /run/media/u/My\\040Stick vfat rw 0 0\n";
        assert_eq!(
            places(mounts, "/dev/sdb1"),
            [PathBuf::from("/run/media/u/My Stick")]
        );
        let stick = "S:disk/by-id/x\nE:ID_BUS=usb\nE:ID_FS_LABEL=My_Stick\nE:ID_FS_LABEL_ENC=a\n\
                     E:ID_FS_USAGE=filesystem\n";
        assert_eq!(shown(stick, 0).as_deref(), Some("My_Stick"));
        let start = format!("E:ID_FS_USAGE=filesystem\nE:ID_PART_ENTRY_TYPE={START}\n");
        assert_eq!(shown(&start, 0), None);
        assert_eq!(shown("E:ID_FS_USAGE=crypto\n", 0), None);
        let none = shown("E:ID_FS_USAGE=filesystem\n", 250_000_000_000);
        assert_eq!(none.as_deref(), Some("250 GB disk"));
    }
}
