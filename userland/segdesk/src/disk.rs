//! Disks as the installer sees them: what is on one, where there is room,
//! the partition table (GPT), and the firmware's list of what it starts.
//!
//! A partition table with other systems in it is only ever added to: the
//! entries that are there keep every byte, and their partitions are not
//! written to.

use crate::sys;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;

pub const SECTOR: u64 = 512;
/// Partitions start at whole MiB.
pub const ALIGN: u64 = 2048;
const BLKSSZGET: u64 = 0x1268;
const BLKGETSIZE64: u64 = 0x8008_1272;
const ENTRY: usize = 128;
const HEADER: usize = 92;
/// The kernel has device numbers for this many partitions of a disk.
const MOST_PARTITIONS: usize = 15;

pub type Guid = [u8; 16];

pub const ESP_TYPE: Guid = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];
pub const LINUX_FS_TYPE: Guid = [
    0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];
/// "Microsoft reserved": a disk Windows was installed on has one.
const MICROSOFT_RESERVED: Guid = [
    0x16, 0xe3, 0xc9, 0xe3, 0x5c, 0x0b, 0xb8, 0x4d, 0x81, 0x7d, 0xf9, 0x2d, 0xf0, 0x02, 0x15, 0xae,
];

fn other(s: impl Into<String>) -> io::Error {
    io::Error::other(s.into())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

pub fn random_guid() -> io::Result<Guid> {
    let mut g = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut g)?;
    g[7] = (g[7] & 0x0f) | 0x40;
    g[8] = (g[8] & 0x3f) | 0x80;
    Ok(g)
}

/// As people write it: the first three numbers are stored with their last
/// byte first.
pub fn guid_text(g: &Guid) -> String {
    const ORDER: [usize; 16] = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut text = String::new();
    for (i, at) in ORDER.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        text.push_str(&format!("{:02x}", g[at]));
    }
    text
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn read_at(disk: &mut File, lba: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0; len];
    disk.seek(SeekFrom::Start(lba * SECTOR))?;
    disk.read_exact(&mut b)?;
    Ok(b)
}

fn write_at(disk: &mut File, lba: u64, data: &[u8]) -> io::Result<()> {
    disk.seek(SeekFrom::Start(lba * SECTOR))?;
    disk.write_all(data)
}

/// The size of the disk open as `disk`, in sectors. One with larger blocks
/// is an error: its partition table is laid out another way.
pub fn sectors(disk: &File) -> io::Result<u64> {
    let mut block = [0u8; 4];
    sys::ioctl_bytes(disk.as_raw_fd(), BLKSSZGET, &mut block)?;
    if u32::from_le_bytes(block) as u64 != SECTOR {
        return Err(other("a disk with 4096-byte sectors"));
    }
    let mut size = [0u8; 8];
    sys::ioctl_bytes(disk.as_raw_fd(), BLKGETSIZE64, &mut size)?;
    Ok(u64::from_le_bytes(size) / SECTOR)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Partition {
    pub ty: Guid,
    pub guid: Guid,
    pub first: u64,
    /// Inclusive.
    pub last: u64,
}

/// A partition to add.
pub struct New<'a> {
    pub ty: Guid,
    pub first: u64,
    pub last: u64,
    pub name: &'a str,
}

/// A GPT, both copies of it read and found good.
#[derive(Clone)]
pub struct Table {
    header: Vec<u8>,
    backup: Vec<u8>,
    array: Vec<u8>,
}

impl Table {
    /// Reads the table of a disk of `sectors` sectors. One with anything
    /// amiss is an error: it is not for an installer to repair.
    pub fn read(disk: &mut File, sectors: u64) -> io::Result<Table> {
        let header = read_at(disk, 1, SECTOR as usize)?;
        Self::check(&header, 1, sectors)?;
        let place = u64_at(&header, 32);
        if place != sectors - 1 {
            return Err(other("the partition table does not cover the whole disk"));
        }
        let backup = read_at(disk, place, SECTOR as usize)?;
        Self::check(&backup, place, sectors)?;
        let len = u32_at(&header, 80) as usize * ENTRY;
        let array = read_at(disk, u64_at(&header, 72), len)?;
        let second = read_at(disk, u64_at(&backup, 72), len)?;
        if crc32(&array) != u32_at(&header, 88)
            || array != second
            || header[40..72] != backup[40..72]
        {
            return Err(other("the two copies of the partition table differ"));
        }
        Ok(Table {
            header,
            backup,
            array,
        })
    }

    fn check(h: &[u8], at: u64, sectors: u64) -> io::Result<()> {
        if &h[..8] != b"EFI PART" {
            return Err(other("no partition table"));
        }
        let len = u32_at(h, 12) as usize;
        if !(HEADER..=SECTOR as usize).contains(&len) {
            return Err(other("a damaged partition table"));
        }
        let mut copy = h[..len].to_vec();
        copy[16..20].fill(0);
        let (count, size) = (u32_at(h, 80) as usize, u32_at(h, 84) as usize);
        let array = u64_at(h, 72);
        let array_end = array.saturating_add((count * ENTRY).div_ceil(SECTOR as usize) as u64);
        if crc32(&copy) != u32_at(h, 16)
            || u64_at(h, 24) != at
            || size != ENTRY
            || !(4..=1024).contains(&count)
            || !count.is_multiple_of(4)
            || array_end > sectors
            || u64_at(h, 48) >= sectors
        {
            return Err(other("a damaged or unusual partition table"));
        }
        Ok(())
    }

    /// The partitions: number (from 1) and what the table says of them.
    pub fn partitions(&self) -> Vec<(usize, Partition)> {
        self.array
            .chunks(ENTRY)
            .enumerate()
            .filter(|(_, e)| e[..16] != [0; 16])
            .map(|(i, e)| {
                let p = Partition {
                    ty: e[..16].try_into().unwrap(),
                    guid: e[16..32].try_into().unwrap(),
                    first: u64_at(e, 32),
                    last: u64_at(e, 40),
                };
                (i + 1, p)
            })
            .collect()
    }

    /// The largest piece of the disk that is no partition's, from its
    /// first sector to its last, of whole MiB.
    pub fn free(&self) -> Option<(u64, u64)> {
        let mut used: Vec<(u64, u64)> = self
            .partitions()
            .iter()
            .map(|(_, p)| (p.first, p.last.max(p.first)))
            .collect();
        used.sort();
        let end = u64_at(&self.header, 48) + 1;
        used.push((end, end));
        let mut at = u64_at(&self.header, 40);
        let mut best: Option<(u64, u64)> = None;
        for (first, last) in used {
            let from = at.next_multiple_of(ALIGN);
            let to = first.min(end) / ALIGN * ALIGN;
            if to > from && best.is_none_or(|(a, b)| to - from > b + 1 - a) {
                best = Some((from, to - 1));
            }
            at = at.max(last.saturating_add(1));
        }
        best
    }

    /// Puts partitions in free places of the table and writes it, the
    /// copy at the disk's end first: one of the two is good at any time.
    /// Returns their numbers and entries.
    pub fn add(&mut self, disk: &mut File, new: &[New]) -> io::Result<Vec<(usize, Partition)>> {
        let mut array = self.array.clone();
        let mut out = Vec::new();
        let there = self.partitions();
        for n in new {
            if there
                .iter()
                .any(|(_, p)| n.first <= p.last && p.first <= n.last)
                || n.first < u64_at(&self.header, 40)
                || n.last > u64_at(&self.header, 48)
            {
                return Err(other("there is no room for that partition"));
            }
            let i = (0..(array.len() / ENTRY).min(MOST_PARTITIONS))
                .find(|i| array[i * ENTRY..][..16] == [0; 16])
                .ok_or(other("the disk has too many partitions"))?;
            let e = &mut array[i * ENTRY..][..ENTRY];
            let p = Partition {
                ty: n.ty,
                guid: random_guid()?,
                first: n.first,
                last: n.last,
            };
            e.fill(0);
            e[..16].copy_from_slice(&p.ty);
            e[16..32].copy_from_slice(&p.guid);
            e[32..40].copy_from_slice(&p.first.to_le_bytes());
            e[40..48].copy_from_slice(&p.last.to_le_bytes());
            for (j, c) in n.name.encode_utf16().take(36).enumerate() {
                e[56 + j * 2..58 + j * 2].copy_from_slice(&c.to_le_bytes());
            }
            out.push((i + 1, p));
        }
        self.array = array;
        let crc = crc32(&self.array);
        for h in [&mut self.backup, &mut self.header] {
            let len = u32_at(h, 12) as usize;
            h[88..92].copy_from_slice(&crc.to_le_bytes());
            h[16..20].fill(0);
            let own = crc32(&h[..len]);
            h[16..20].copy_from_slice(&own.to_le_bytes());
            write_at(disk, u64_at(h, 72), &self.array)?;
            write_at(disk, u64_at(h, 24), h)?;
            disk.sync_all()?;
        }
        Ok(out)
    }

    /// A new, empty table for a disk of `sectors` sectors, and the MBR that
    /// goes before it. Nothing is written until something is added.
    pub fn new(sectors: u64) -> io::Result<Table> {
        const ARRAY: u64 = 32;
        let last = sectors - 1;
        let array = vec![0u8; 128 * ENTRY];
        let guid = random_guid()?;
        let header = |me: u64, other: u64, array_lba: u64| {
            let mut h = vec![0u8; SECTOR as usize];
            h[..8].copy_from_slice(b"EFI PART");
            h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
            h[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
            h[24..32].copy_from_slice(&me.to_le_bytes());
            h[32..40].copy_from_slice(&other.to_le_bytes());
            h[40..48].copy_from_slice(&(2 + ARRAY).to_le_bytes());
            h[48..56].copy_from_slice(&(last - ARRAY - 1).to_le_bytes());
            h[56..72].copy_from_slice(&guid);
            h[72..80].copy_from_slice(&array_lba.to_le_bytes());
            h[80..84].copy_from_slice(&128u32.to_le_bytes());
            h[84..88].copy_from_slice(&(ENTRY as u32).to_le_bytes());
            h
        };
        Ok(Table {
            header: header(1, last, 2),
            backup: header(last, 1, last - ARRAY),
            array,
        })
    }
}

/// The MBR before a GPT: one partition of a type no old program knows.
pub fn write_protective_mbr(disk: &mut File, sectors: u64) -> io::Result<()> {
    let mut mbr = [0u8; SECTOR as usize];
    let len = (sectors - 1).min(u32::MAX as u64) as u32;
    let e = &mut mbr[446..462];
    e[1..4].copy_from_slice(&[0, 2, 0]);
    e[4] = 0xee;
    e[5..8].copy_from_slice(&[0xff, 0xff, 0xff]);
    e[8..12].copy_from_slice(&1u32.to_le_bytes());
    e[12..16].copy_from_slice(&len.to_le_bytes());
    mbr[510..].copy_from_slice(&[0x55, 0xaa]);
    write_at(disk, 0, &mbr)
}

/// What a disk has on it.
#[derive(Clone)]
pub enum Contents {
    Empty,
    Table(Table),
    /// Something that is not for the installer to change, only to erase:
    /// what it is, for people.
    Unknown(&'static str),
}

impl Contents {
    pub fn of(disk: &mut File, sectors: u64) -> io::Result<Contents> {
        let head = read_at(disk, 0, 68 * SECTOR as usize)?;
        let gpt = &head[512..520] == b"EFI PART";
        Ok(match Table::read(disk, sectors) {
            Ok(t) if t.partitions().is_empty() => Contents::Empty,
            Ok(t) => Contents::Table(t),
            Err(_) if gpt => Contents::Unknown("partitions that cannot be read"),
            Err(_) if head.iter().all(|&b| b == 0) => Contents::Empty,
            Err(_) if head[510..512] == [0x55, 0xaa] => {
                Contents::Unknown("an old partition table (MBR)")
            }
            Err(_) => Contents::Unknown("data of an unknown kind"),
        })
    }

    /// In a few words; None if there is nothing.
    pub fn text(&self) -> Option<String> {
        match self {
            Contents::Empty => None,
            Contents::Unknown(what) => Some(what.to_string()),
            Contents::Table(t) => {
                let parts = t.partitions();
                let has = |ty: Guid| parts.iter().any(|(_, p)| p.ty == ty);
                let n = match parts.len() {
                    1 => "1 partition".into(),
                    n => format!("{n} partitions"),
                };
                Some(match (has(MICROSOFT_RESERVED), has(LINUX_FS_TYPE)) {
                    (true, true) => format!("Windows and Linux or SegOS ({n})"),
                    (true, false) => format!("Windows ({n})"),
                    (false, true) => format!("Linux or SegOS ({n})"),
                    (false, false) => n,
                })
            }
        }
    }
}

// ------------------------------------------- what the firmware starts

/// The firmware's variables, and the vendor GUID of those UEFI defines.
const EFIVARS: &str = "/sys/firmware/efi/efivars";
const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
/// Kept without power, readable at the start and from a running system.
const KEPT: [u8; 4] = [7, 0, 0, 0];
const LABEL: &str = "SegOS";
const LOADER: &str = "\\EFI\\BOOT\\BOOTX64.EFI";

fn variable(name: &str) -> String {
    format!("{EFIVARS}/{name}-{GLOBAL}")
}

fn read_variable(name: &str) -> io::Result<Vec<u8>> {
    let mut v = std::fs::read(variable(name))?;
    if v.len() < 4 {
        return Err(other("a variable without attributes"));
    }
    Ok(v.split_off(4))
}

fn write_variable(name: &str, data: &[u8]) -> io::Result<()> {
    std::fs::write(variable(name), [&KEPT[..], data].concat())
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(|c| c.to_le_bytes())
        .collect()
}

/// EFI_LOAD_OPTION: switched on, the name, and the path of the loader in
/// partition `number`.
fn load_option(number: usize, p: &Partition) -> Vec<u8> {
    let mut path = Vec::new();
    // Media, hard drive: the partition by its place and its GUID.
    path.extend([4, 1, 42, 0]);
    path.extend((number as u32).to_le_bytes());
    path.extend(p.first.to_le_bytes());
    path.extend((p.last + 1 - p.first).to_le_bytes());
    path.extend(p.guid);
    path.extend([2, 2]);
    // Media, file.
    let file = utf16(LOADER);
    path.extend([4, 4]);
    path.extend((file.len() as u16 + 4).to_le_bytes());
    path.extend(file);
    path.extend([0x7f, 0xff, 4, 0]);
    let mut o = 1u32.to_le_bytes().to_vec();
    o.extend((path.len() as u16).to_le_bytes());
    o.extend(utf16(LABEL));
    o.extend(path);
    o
}

/// The GUID of the partition a load option starts from.
fn partition_of(option: &[u8]) -> Option<Guid> {
    let name = option.get(6..)?.as_chunks::<2>().0;
    let end = 6 + 2 * (name.iter().position(|c| *c == [0, 0])? + 1);
    let mut path = option.get(end..)?;
    while let [ty, sub, a, b, ..] = *path {
        let len = u16::from_le_bytes([a, b]) as usize;
        if len < 4 || ty == 0x7f {
            return None;
        }
        if (ty, sub) == (4, 1) && len >= 42 {
            return path.get(24..40)?.try_into().ok();
        }
        path = path.get(len..)?;
    }
    None
}

/// The entries of the firmware's list, by number.
fn load_options() -> io::Result<Vec<(u16, Vec<u8>)>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(EFIVARS)? {
        let file = e?.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_suffix(&format!("-{GLOBAL}")) else {
            continue;
        };
        let digits = name.strip_prefix("Boot").filter(|d| d.len() == 4);
        if let Some(n) = digits.and_then(|d| u16::from_str_radix(d, 16).ok())
            && let Ok(data) = read_variable(name)
        {
            v.push((n, data));
        }
    }
    Ok(v)
}

fn order() -> Vec<u16> {
    let v = read_variable("BootOrder").unwrap_or_default();
    let pairs = v.as_chunks::<2>().0;
    pairs.iter().map(|&n| u16::from_le_bytes(n)).collect()
}

/// Puts SegOS, in partition `number`, first in the firmware's list, and
/// takes out what started from partitions that are `gone`.
pub fn start_first(number: usize, p: &Partition, gone: &[Guid]) -> io::Result<()> {
    let mut order = order();
    let mut there = Vec::new();
    for (n, option) in load_options()? {
        if partition_of(&option).is_some_and(|g| gone.contains(&g)) {
            order.retain(|&x| x != n);
            std::fs::remove_file(variable(&format!("Boot{n:04X}")))?;
        } else {
            there.push(n);
        }
    }
    let free = |n: &u16| !there.contains(n) && !order.contains(n);
    let n = (0..=u16::MAX)
        .find(free)
        .ok_or(other("the firmware's list is full"))?;
    let name = format!("Boot{n:04X}");
    let option = load_option(number, p);
    write_variable(&name, &option)?;
    // Some firmware says yes and does nothing.
    if read_variable(&name)? != option {
        return Err(other("the firmware did not keep the new entry"));
    }
    order.insert(0, n);
    let bytes: Vec<u8> = order.iter().flat_map(|n| n.to_le_bytes()).collect();
    write_variable("BootOrder", &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: u64 = 64 * ALIGN;

    /// A file for a disk, and it is gone afterwards.
    struct Disk(std::path::PathBuf, File);
    impl Disk {
        fn new(name: &str) -> Disk {
            let p = std::env::temp_dir().join(format!("segdisk-{}-{name}", std::process::id()));
            let f = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&p)
                .unwrap();
            f.set_len(SIZE * SECTOR).unwrap();
            Disk(p, f)
        }
        fn all(&mut self) -> Vec<u8> {
            read_at(&mut self.1, 0, (SIZE * SECTOR) as usize).unwrap()
        }
    }
    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn part(ty: Guid, first_mib: u64, mib: u64) -> New<'static> {
        New {
            ty,
            first: first_mib * ALIGN,
            last: (first_mib + mib) * ALIGN - 1,
            name: "a partition",
        }
    }

    fn windows(d: &mut Disk) -> Table {
        write_protective_mbr(&mut d.1, SIZE).unwrap();
        let mut t = Table::new(SIZE).unwrap();
        let basic = [7; 16];
        let parts = [
            part(ESP_TYPE, 1, 4),
            part(MICROSOFT_RESERVED, 5, 1),
            part(basic, 6, 20),
            part(basic, 60, 3),
        ];
        t.add(&mut d.1, &parts).unwrap();
        t
    }

    #[test]
    fn contents() {
        let mut d = Disk::new("contents");
        let of = |d: &mut Disk| Contents::of(&mut d.1, SIZE).unwrap();
        assert!(of(&mut d).text().is_none());
        write_at(&mut d.1, 0, &[1]).unwrap();
        assert!(matches!(of(&mut d), Contents::Unknown(_)));
        windows(&mut d);
        assert_eq!(of(&mut d).text().unwrap(), "Windows (4 partitions)");
        // One damaged byte in either copy, and it is not touched.
        for at in [2 * SECTOR + 40, (SIZE - 1) * SECTOR + 60] {
            let whole = d.all();
            let bad = [whole[at as usize] ^ 1];
            d.1.seek(SeekFrom::Start(at)).unwrap();
            d.1.write_all(&bad).unwrap();
            assert!(matches!(of(&mut d), Contents::Unknown(_)));
            write_at(&mut d.1, 0, &whole).unwrap();
        }
    }

    #[test]
    fn next_to_windows() {
        let mut d = Disk::new("next");
        let old = windows(&mut d);
        let before = d.all();
        assert_eq!(old.free(), Some((26 * ALIGN, 60 * ALIGN - 1)));

        let mut t = Table::read(&mut d.1, SIZE).unwrap();
        let there = t.partitions();
        // Not over what is there, not past the end.
        assert!(t.add(&mut d.1, &[part(LINUX_FS_TYPE, 25, 5)]).is_err());
        assert!(t.add(&mut d.1, &[part(LINUX_FS_TYPE, 60, 4)]).is_err());
        assert!(d.all() == before);

        let new = [part(ESP_TYPE, 26, 4), part(LINUX_FS_TYPE, 30, 30)];
        let added = t.add(&mut d.1, &new).unwrap();
        assert_eq!((added[0].0, added[1].0), (5, 6));
        let t = Table::read(&mut d.1, SIZE).unwrap();
        assert_eq!(t.partitions(), [there, added].concat());
        // Only the table changed: not the MBR, and nothing of a partition.
        let after = d.all();
        let mib = (ALIGN * SECTOR) as usize;
        assert!(before[..512] == after[..512]);
        assert!(before[mib..63 * mib] == after[mib..63 * mib]);
        assert!(before[2 * 512..2 * 512 + 4 * ENTRY] == after[2 * 512..2 * 512 + 4 * ENTRY]);
        // What is left is too small a piece to be whole MiB.
        assert_eq!(t.free(), None);
    }

    #[test]
    fn guids_as_text() {
        let g: Guid = std::array::from_fn(|i| i as u8);
        assert_eq!(guid_text(&g), "03020100-0504-0706-0809-0a0b0c0d0e0f");
    }

    #[test]
    fn free_place_in_the_table() {
        let mut d = Disk::new("gap");
        let mut t = windows(&mut d);
        // A partition deleted from the middle leaves its number free.
        t.array[ENTRY..2 * ENTRY].fill(0);
        t.array[2 * ENTRY..3 * ENTRY].fill(0);
        assert_eq!(t.free(), Some((5 * ALIGN, 60 * ALIGN - 1)));
        let new = [part(ESP_TYPE, 5, 4), part(LINUX_FS_TYPE, 9, 30)];
        let added = t.add(&mut d.1, &new).unwrap();
        assert_eq!((added[0].0, added[1].0), (2, 3));
    }

    #[test]
    fn options() {
        let p = Partition {
            ty: ESP_TYPE,
            guid: *b"0123456789abcdef",
            first: 2048,
            last: 4095,
        };
        let o = load_option(5, &p);
        assert_eq!(partition_of(&o), Some(p.guid));
        // The path's length is what is after the name.
        let len = u16::from_le_bytes([o[4], o[5]]) as usize;
        assert_eq!(o.len(), 6 + (LABEL.len() + 1) * 2 + len);
        assert_eq!(partition_of(&o[..40]), None);
        assert_eq!(partition_of(&[]), None);
    }
}
