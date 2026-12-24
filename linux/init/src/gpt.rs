//! Partitions, as a disk's GPT names them. (On a DVD Linux does not look
//! for any, so this does.)

use std::io::{self, Read, Seek, SeekFrom};

const SECTOR: u64 = 512;

/// Where the partition with this GUID is on `disk`: its first byte and its
/// length.
pub fn find(disk: &mut (impl Read + Seek), guid: &str) -> io::Result<Option<(u64, u64)>> {
    let mut head = [0u8; SECTOR as usize];
    disk.seek(SeekFrom::Start(SECTOR))?;
    disk.read_exact(&mut head)?;
    if &head[..8] != b"EFI PART" {
        return Ok(None);
    }
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let (count, size) = (u32_at(&head, 80).min(1024), u32_at(&head, 84) as usize);
    if !(128..=4096).contains(&size) {
        return Ok(None);
    }
    disk.seek(SeekFrom::Start(u64_at(&head, 72).saturating_mul(SECTOR)))?;
    let mut entry = vec![0u8; size];
    for _ in 0..count {
        disk.read_exact(&mut entry)?;
        let (first, last) = (u64_at(&entry, 32), u64_at(&entry, 40));
        if text(&entry[16..32]).eq_ignore_ascii_case(guid) && first <= last && last < 1 << 50 {
            return Ok(Some((first * SECTOR, (last + 1 - first) * SECTOR)));
        }
    }
    Ok(None)
}

/// A GUID as people write it: its first three numbers are stored with the
/// last byte first.
fn text(g: &[u8]) -> String {
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut s = String::new();
    for (i, o) in order.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push_str(&format!("{:02x}", g[*o]));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_partition() {
        let mut disk = vec![0u8; 4096];
        disk[512..520].copy_from_slice(b"EFI PART");
        disk[512 + 72] = 2;
        disk[512 + 80] = 4;
        disk[512 + 84] = 128;
        let e = 1024 + 128;
        for i in 0..16 {
            disk[e + 16 + i] = i as u8;
        }
        disk[e + 32] = 10;
        disk[e + 40] = 19;
        let mut d = io::Cursor::new(disk);
        let guid = "03020100-0504-0706-0809-0A0B0C0D0E0F";
        assert_eq!(find(&mut d, guid).unwrap(), Some((5120, 5120)));
        assert_eq!(find(&mut d, "none").unwrap(), None);
        assert_eq!(
            find(&mut io::Cursor::new(vec![0; 4096]), guid).unwrap(),
            None
        );
    }
}
