//! The installable SegOS image, `target/segos.iso`: one file that boots
//! both as a CD/DVD and when written to a USB stick.
//!
//! - As a CD, the firmware reads the ISO 9660 volume (ECMA-119) and its
//!   El Torito boot catalog, whose one entry (platform EFI, no emulation)
//!   is the EFI system partition's FAT image: OVMF and PCs boot
//!   `EFI/BOOT/BOOTX64.EFI` from it.
//! - As a disk, the first 32 KiB (the "system area" ISO 9660 leaves alone)
//!   hold a protective MBR and a GPT whose two partitions are the same
//!   bytes: partition 1 the FAT image, partition 2 the live root file
//!   system (ext4). SegOS shows a CD's 2048-byte blocks as 512-byte
//!   sectors, so on a CD it reads this same GPT and mounts the same root.
//!
//! The ISO 9660 directory lists the two images and a README, so the disc
//! also looks right on another system.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::gpt;

const BLOCK: u64 = 2048;
/// Blocks per MiB, where the images are aligned.
const MIB_BLOCKS: u64 = 512;

pub const README: &str = "SegOS live and install disc\r\n\
\r\n\
Boot this disc (or a USB stick it was written to with dd) on a UEFI PC.\r\n\
SegOS starts its desktop and the installer, Install SegOS.\r\n\
\r\n\
EFI.IMG   the EFI system partition (FAT): bootloader, kernel, initramfs\r\n\
ROOT.IMG  the root file system (ext4)\r\n";

fn both16(b: &mut [u8], v: u16) {
    b[0..2].copy_from_slice(&v.to_le_bytes());
    b[2..4].copy_from_slice(&v.to_be_bytes());
}

fn both32(b: &mut [u8], v: u32) {
    b[0..4].copy_from_slice(&v.to_le_bytes());
    b[4..8].copy_from_slice(&v.to_be_bytes());
}

/// A text field padded with spaces.
fn text(b: &mut [u8], s: &str) {
    b.fill(b' ');
    b[..s.len()].copy_from_slice(s.as_bytes());
}

/// The 7-byte recording date of directory records (fixed, so the image
/// is reproducible): 2026-01-01 00:00 UTC.
const DATE7: [u8; 7] = [126, 1, 1, 0, 0, 0, 0];
/// The 17-byte volume date.
const DATE17: &[u8; 17] = b"2026010100000000\0";

/// A directory record for `name` (`\0` is ".", `\x01` is "..").
fn record(name: &[u8], extent: u32, size: u32, dir: bool) -> Vec<u8> {
    let len = 33 + name.len() + (name.len() + 1) % 2;
    let mut r = vec![0u8; len];
    r[0] = len as u8;
    both32(&mut r[2..10], extent);
    both32(&mut r[10..18], size);
    r[18..25].copy_from_slice(&DATE7);
    r[25] = if dir { 2 } else { 0 };
    both16(&mut r[28..32], 1);
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r
}

/// Copies `len` bytes at `from` in `src` to `to` in `out`.
fn copy(src: &mut File, from: u64, len: u64, out: &mut File, to: u64) -> std::io::Result<()> {
    src.seek(SeekFrom::Start(from))?;
    out.seek(SeekFrom::Start(to))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut left = len;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        src.read_exact(&mut buf[..n])?;
        out.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

/// Writes the ISO at `out` from the FAT image at `esp` (a byte range of
/// a file) and the ext4 image at `root`.
pub fn write(
    out: &Path,
    esp: (&Path, u64, u64),
    root: (&Path, u64, u64),
    guids: [[u8; 16]; 3],
    about: &str,
) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", out.display());
    let (esp_path, esp_off, esp_len) = esp;
    let (root_path, root_off, root_len) = root;

    // Where everything goes, in 2048-byte blocks.
    let pvd = 16u64;
    let catalog = 19u64;
    let path_l = 20u64;
    let path_m = 21u64;
    let root_dir = 22u64;
    let readme = 23u64;
    let esp_at = MIB_BLOCKS;
    let esp_blocks = esp_len.div_ceil(BLOCK);
    let root_at = (esp_at + esp_blocks).div_ceil(MIB_BLOCKS) * MIB_BLOCKS;
    let root_blocks = root_len.div_ceil(BLOCK);
    // 1 MiB after the root for the backup GPT.
    let total = (root_at + root_blocks).div_ceil(MIB_BLOCKS) * MIB_BLOCKS + MIB_BLOCKS;
    if root_len > u32::MAX as u64 {
        return Err("the root image is over 4 GiB (ISO 9660 file limit)".into());
    }

    let mut f = File::create(out).map_err(err)?;
    f.set_len(total * BLOCK).map_err(err)?;
    let at = |f: &mut File, block: u64, data: &[u8]| -> Result<(), String> {
        f.seek(SeekFrom::Start(block * BLOCK)).map_err(err)?;
        f.write_all(data).map_err(err)
    };

    // System area: the GPT (512-byte sectors).
    let per = BLOCK / gpt::SECTOR;
    let mut pieces: Vec<(usize, Vec<u8>)> = Vec::new();
    gpt::write_with(
        total * per,
        guids[0],
        &[
            gpt::Partition {
                type_guid: gpt::ESP_TYPE,
                guid: guids[1],
                first_lba: esp_at * per,
                last_lba: (esp_at + esp_blocks) * per - 1,
                name: "EFI System Partition",
            },
            gpt::Partition {
                type_guid: super::LINUX_FS_TYPE,
                guid: guids[2],
                first_lba: root_at * per,
                last_lba: (root_at + root_blocks) * per - 1,
                name: "SegOS live",
            },
        ],
        |off, data| pieces.push((off, data.to_vec())),
    )?;
    for (off, data) in pieces {
        f.seek(SeekFrom::Start(off as u64)).map_err(err)?;
        f.write_all(&data).map_err(err)?;
    }

    // The root directory: ".", "..", then the files in name order.
    let files: [(&[u8], u32, u32); 3] = [
        (b"EFI.IMG;1", esp_at as u32, esp_len as u32),
        (b"README.TXT;1", readme as u32, about.len() as u32),
        (b"ROOT.IMG;1", root_at as u32, root_len as u32),
    ];
    let mut dir = Vec::new();
    dir.extend(record(b"\0", root_dir as u32, BLOCK as u32, true));
    dir.extend(record(b"\x01", root_dir as u32, BLOCK as u32, true));
    for (name, extent, size) in files {
        dir.extend(record(name, extent, size, false));
    }
    dir.resize(BLOCK as usize, 0);

    // Primary volume descriptor.
    let mut v = vec![0u8; BLOCK as usize];
    v[0] = 1;
    v[1..6].copy_from_slice(b"CD001");
    v[6] = 1;
    text(&mut v[8..40], "");
    text(&mut v[40..72], "SEGOS");
    both32(&mut v[80..88], total as u32);
    both16(&mut v[120..124], 1);
    both16(&mut v[124..128], 1);
    both16(&mut v[128..132], BLOCK as u16);
    both32(&mut v[132..140], 10);
    v[140..144].copy_from_slice(&(path_l as u32).to_le_bytes());
    v[148..152].copy_from_slice(&(path_m as u32).to_be_bytes());
    let rr = record(b"\0", root_dir as u32, BLOCK as u32, true);
    v[156..156 + 34].copy_from_slice(&rr);
    text(&mut v[190..318], "SEGOS");
    text(&mut v[318..446], "SEGOS");
    text(&mut v[446..574], "SEGOS XTASK");
    text(&mut v[574..702], "SEGOS");
    text(&mut v[702..739], "");
    text(&mut v[739..776], "");
    text(&mut v[776..813], "");
    for d in [813, 830, 847, 864] {
        v[d..d + 17].copy_from_slice(DATE17);
    }
    v[864..881].copy_from_slice(b"0000000000000000\0"); // no effective date
    v[881] = 1;
    at(&mut f, pvd, &v)?;

    // El Torito boot record.
    let mut b = vec![0u8; BLOCK as usize];
    b[1..6].copy_from_slice(b"CD001");
    b[6] = 1;
    b[7..7 + 23].copy_from_slice(b"EL TORITO SPECIFICATION");
    b[71..75].copy_from_slice(&(catalog as u32).to_le_bytes());
    at(&mut f, pvd + 1, &b)?;

    // Set terminator.
    let mut t = vec![0u8; BLOCK as usize];
    t[0] = 255;
    t[1..6].copy_from_slice(b"CD001");
    t[6] = 1;
    at(&mut f, pvd + 2, &t)?;

    // Boot catalog: validation entry (platform EFI), then the default
    // entry: bootable, no emulation, the FAT image.
    let mut c = vec![0u8; BLOCK as usize];
    c[0] = 1;
    c[1] = 0xef;
    c[4..4 + 5].copy_from_slice(b"SEGOS");
    c[30] = 0x55;
    c[31] = 0xaa;
    let sum = c[..32].chunks(2).fold(0u16, |s, w| {
        s.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
    });
    c[28..30].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
    c[32] = 0x88;
    // Sector count in 512-byte units; 0 when it does not fit, which the
    // firmware reads as "up to the end of the image".
    let count = esp_len / 512;
    let count = if count > u16::MAX as u64 {
        0
    } else {
        count as u16
    };
    c[38..40].copy_from_slice(&count.to_le_bytes());
    c[40..44].copy_from_slice(&(esp_at as u32).to_le_bytes());
    at(&mut f, catalog, &c)?;

    // Path tables: just the root.
    let mut pl = vec![0u8; BLOCK as usize];
    pl[0] = 1;
    pl[2..6].copy_from_slice(&(root_dir as u32).to_le_bytes());
    pl[6..8].copy_from_slice(&1u16.to_le_bytes());
    at(&mut f, path_l, &pl)?;
    let mut pm = vec![0u8; BLOCK as usize];
    pm[0] = 1;
    pm[2..6].copy_from_slice(&(root_dir as u32).to_be_bytes());
    pm[6..8].copy_from_slice(&1u16.to_be_bytes());
    at(&mut f, path_m, &pm)?;

    at(&mut f, root_dir, &dir)?;
    at(&mut f, readme, about.as_bytes())?;

    let mut src = File::open(esp_path).map_err(|e| format!("{}: {e}", esp_path.display()))?;
    copy(&mut src, esp_off, esp_len, &mut f, esp_at * BLOCK).map_err(err)?;
    let mut src = File::open(root_path).map_err(|e| format!("{}: {e}", root_path.display()))?;
    copy(&mut src, root_off, root_len, &mut f, root_at * BLOCK).map_err(err)?;
    f.sync_all().map_err(err)
}
