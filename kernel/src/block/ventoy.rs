//! Started from Ventoy: the ISO file on its USB stick, as a disk.
//!
//! Ventoy keeps the disc as a file on the stick's own partition (exFAT,
//! usually) and starts the disc's boot loader from it. Once the firmware is
//! gone the disc's partitions are nowhere: the stick has Ventoy's. Ventoy
//! says where the file is, though, in the firmware variable `VentoyOsParam`:
//! which disk (its size, and bytes of its first sector) and which of that
//! disk's sectors hold the file, in order. [`find`] makes a read-only disk of
//! those sectors, `loop0`, whose partitions are the disc's.
//!
//! The layout is Ventoy's `ventoy_os_param` (512 bytes, packed) and
//! `ventoy_image_location`, which it leaves in runtime services memory.

use super::BlockDevice;
use crate::abi::{Errno, KResult};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

/// Ventoy's GUID, 77772020-2e77-6576-6e74-6f792e6e6574 ("ntoy.net"), as
/// the bytes of an EFI GUID: the vendor of its variable and the start of its
/// data.
const GUID: crate::efi::Guid = [
    0x20, 0x20, 0x77, 0x77, 0x77, 0x2e, 0x76, 0x65, 0x6e, 0x74, 0x6f, 0x79, 0x2e, 0x6e, 0x65, 0x74,
];
const PARAM_SIZE: usize = 512;
/// Linux's loop devices.
const MAJOR: u32 = 7;
pub const NAME: &str = "loop0";

/// Where the file is, as Ventoy said.
pub struct Param {
    disk_guid: [u8; 16],
    disk_signature: [u8; 4],
    disk_size: u64,
    image_size: u64,
    /// (first byte in the file, bytes, first byte on the disk).
    regions: Vec<(u64, u64, u64)>,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// Ventoy's description of the file this system was started from, if it
/// was.
pub fn param() -> Option<Param> {
    let (_, p) = crate::efi::get("VentoyOsParam", &GUID).ok()?;
    if p.len() < PARAM_SIZE || p[..16] != GUID {
        return None;
    }
    // All 512 bytes add up to 0 (mod 256).
    if p[..PARAM_SIZE].iter().fold(0u8, |s, &b| s.wrapping_add(b)) != 0 {
        crate::warn!("ventoy: VentoyOsParam has a wrong checksum");
        return None;
    }
    let location = u64_at(&p, 437);
    let location_len = u32_at(&p, 445) as usize;
    if location == 0 || location_len < 28 {
        crate::warn!("ventoy: no image location");
        return None;
    }
    // In runtime services memory, which nothing else uses.
    // SAFETY: Ventoy allocated `location_len` bytes there as runtime
    // services data, which the kernel leaves alone and maps directly.
    let loc =
        unsafe { core::slice::from_raw_parts(crate::mm::phys_to_virt(location), location_len) };
    if loc[..16] != GUID {
        crate::warn!("ventoy: the image location is not Ventoy's");
        return None;
    }
    let image_sector = u64::from(u32_at(loc, 16));
    let disk_sector = u64::from(u32_at(loc, 20));
    let count = u32_at(loc, 24) as usize;
    if image_sector == 0 || disk_sector == 0 || location_len < 28 + 16 * count {
        crate::warn!("ventoy: the image location is damaged");
        return None;
    }
    let regions = (0..count)
        .map(|i| {
            let r = &loc[28 + 16 * i..];
            let sectors = u64::from(u32_at(r, 0));
            let first = u64::from(u32_at(r, 4));
            let disk = u64_at(r, 8);
            (
                first * image_sector,
                sectors * image_sector,
                disk * disk_sector,
            )
        })
        .collect();
    Some(Param {
        disk_guid: p[17..33].try_into().unwrap(),
        disk_signature: p[481..485].try_into().unwrap(),
        disk_size: u64_at(&p, 33),
        image_size: u64_at(&p, 429),
        regions,
    })
}

/// The disk Ventoy is on: its size, and the 16 bytes at 0x180 and the MBR
/// signature at 0x1b8 of its first sector, are the ones Ventoy gave.
fn stick(p: &Param) -> Option<Arc<dyn BlockDevice>> {
    super::all().into_iter().find(|d| {
        if d.part().is_some() || d.size_bytes() != p.disk_size {
            return false;
        }
        let mut first = [0u8; 512];
        d.read_sectors(0, &mut first).is_ok()
            && first[0x180..0x190] == p.disk_guid
            && first[0x1b8..0x1bc] == p.disk_signature
    })
}

/// The file, read through the stick.
struct Image {
    stick: Arc<dyn BlockDevice>,
    size: u64,
    regions: Vec<(u64, u64, u64)>,
}

impl BlockDevice for Image {
    fn name(&self) -> &str {
        NAME
    }

    fn sector_count(&self) -> u64 {
        self.size / super::SECTOR_SIZE as u64
    }

    fn read_sectors(&self, lba: u64, buf: &mut [u8]) -> KResult<()> {
        let mut at = lba * super::SECTOR_SIZE as u64;
        let mut done = 0;
        while done < buf.len() {
            let &(first, len, disk) = self
                .regions
                .iter()
                .find(|&&(first, len, _)| first <= at && at < first + len)
                .ok_or(Errno::EIO)?;
            let n = ((first + len - at) as usize).min(buf.len() - done);
            super::read_bytes(
                self.stick.as_ref(),
                disk + (at - first),
                &mut buf[done..done + n],
            )?;
            done += n;
            at += n as u64;
        }
        Ok(())
    }

    fn write_sectors(&self, _lba: u64, _data: &[u8]) -> KResult<()> {
        Err(Errno::EROFS)
    }

    fn read_only(&self) -> bool {
        true
    }

    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(MAJOR, 0)
    }
}

/// If Ventoy started this system: waits for its stick (a USB stick may take
/// a few seconds to answer) and adds the file on it as `loop0`, with the
/// disc's partitions. Returns whether it did.
pub fn find() -> bool {
    let Some(p) = param() else {
        return false;
    };
    crate::info!(
        "ventoy: started from a file of {} MiB, in {} piece(s)",
        p.image_size >> 20,
        p.regions.len()
    );
    let mut stick_dev = stick(&p);
    for _ in 0..150 {
        if stick_dev.is_some() {
            break;
        }
        crate::time::sleep_ms(100);
        stick_dev = stick(&p);
    }
    let Some(stick_dev) = stick_dev else {
        crate::warn!("ventoy: the stick the file is on was not found");
        return false;
    };
    // A file in pieces that do not cover it would read wrong.
    let mut covered = vec![false; p.regions.len()];
    let mut at = 0;
    while let Some(i) = p.regions.iter().position(|&(first, _, _)| first == at) {
        if covered[i] {
            break;
        }
        covered[i] = true;
        at += p.regions[i].1;
    }
    if at < p.image_size {
        crate::warn!(
            "ventoy: the file's pieces cover {at} of its {} bytes",
            p.image_size
        );
        return false;
    }
    crate::info!("ventoy: the file is on {}", stick_dev.name());
    let image = Image {
        stick: stick_dev,
        size: p.image_size & !(super::SECTOR_SIZE as u64 - 1),
        regions: p.regions,
    };
    super::register_disk(Arc::new(image), MAJOR, 0);
    true
}
