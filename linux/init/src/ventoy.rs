//! Started from Ventoy: the live disc is a file on Ventoy's USB stick.
//!
//! Ventoy keeps discs as files on the stick's own partition (exFAT, or
//! NTFS) and starts a disc's boot loader from its file. Linux then sees the
//! stick, with Ventoy's partitions, not the disc's. Ventoy says which file
//! it was in the firmware variable `VentoyOsParam` (its `ventoy_os_param`,
//! 512 bytes): the stick (its size, and bytes of its first sector), the
//! partition and the file's path. The live system is then in that file,
//! where the disc's own GPT says. (The SegOS kernel does the same in
//! kernel/src/block/ventoy.rs, from the sectors Ventoy lists instead.)

use crate::sys::{self, RDONLY};
use std::fs::{self, File};
use std::io::{self, Read};

const EFIVARS: &str = "/sys/firmware/efi/efivars";
/// `VentoyOsParam` with Ventoy's GUID, 77772020-2e77-6576-6e74-6f792e6e6574.
const VARIABLE: &str = "VentoyOsParam-77772020-2e77-6576-6e74-6f792e6e6574";
/// The GUID's bytes, as the variable's data starts with them.
const GUID: [u8; 16] = [
    0x20, 0x20, 0x77, 0x77, 0x77, 0x2e, 0x76, 0x65, 0x6e, 0x74, 0x6f, 0x79, 0x2e, 0x6e, 0x65, 0x74,
];
const SIZE: usize = 512;
const MOUNTED: &str = "/run/ventoy";

pub struct Param {
    disk_guid: [u8; 16],
    disk_signature: [u8; 4],
    disk_size: u64,
    part: u16,
    /// exFAT (0) or NTFS (1).
    kind: u16,
    pub path: String,
}

/// What Ventoy said, if it started this system.
pub fn param() -> Option<Param> {
    let _ = sys::mount_at("efivarfs", EFIVARS, "efivarfs", RDONLY, "");
    // The variable's attributes (4 bytes), then its data.
    let all = fs::read(format!("{EFIVARS}/{VARIABLE}")).ok()?;
    let p = all.get(4..4 + SIZE)?;
    if p[..16] != GUID || p.iter().fold(0u8, |s, &b| s.wrapping_add(b)) != 0 {
        return None;
    }
    let u16_at = |o: usize| u16::from_le_bytes([p[o], p[o + 1]]);
    let path = &p[45..429];
    let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
    Some(Param {
        disk_guid: p[17..33].try_into().ok()?,
        disk_signature: p[481..485].try_into().ok()?,
        disk_size: u64::from_le_bytes(p[33..41].try_into().ok()?),
        part: u16_at(41),
        kind: u16_at(43),
        path: String::from_utf8_lossy(&path[..end]).into_owned(),
    })
}

/// Ventoy's partition on its stick, once the stick is there: the disk whose
/// size and first sector are the ones Ventoy gave.
pub fn partition(p: &Param) -> Option<String> {
    for name in crate::start::disks() {
        let sectors = fs::read_to_string(format!("/sys/block/{name}/size")).unwrap_or_default();
        if sectors
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
            .saturating_mul(512)
            != p.disk_size
        {
            continue;
        }
        let mut first = [0u8; 512];
        let Ok(mut f) = File::open(format!("/dev/{name}")) else {
            continue;
        };
        if f.read_exact(&mut first).is_err()
            || first[0x180..0x190] != p.disk_guid
            || first[0x1b8..0x1bc] != p.disk_signature
        {
            continue;
        }
        let sep = if name.ends_with(|c: char| c.is_ascii_digit()) {
            "p"
        } else {
            ""
        };
        let part = format!("/dev/{name}{sep}{}", p.part);
        if fs::metadata(&part).is_ok() {
            return Some(part);
        }
    }
    None
}

/// The disc's file, from Ventoy's partition mounted read-only.
pub fn open(p: &Param, partition: &str) -> io::Result<File> {
    fs::create_dir_all(MOUNTED)?;
    let kinds: &[&str] = match p.kind {
        0 => &["exfat"],
        1 => &["ntfs3", "ntfs"],
        _ => &["exfat", "ntfs3", "vfat", "ext4", "xfs", "btrfs"],
    };
    let mut last = io::Error::other("no file system");
    for kind in kinds {
        match sys::mount_at(partition, MOUNTED, kind, RDONLY, "") {
            Ok(()) => return File::open(format!("{MOUNTED}/{}", p.path.trim_start_matches('/'))),
            Err(e) => last = e,
        }
    }
    Err(last)
}
