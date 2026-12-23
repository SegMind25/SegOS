//! `/sys/firmware/efi/efivars`: the firmware's variables as files, as
//! Linux's efivarfs has them. A file is named `<name>-<vendor GUID>` and
//! holds the variable's attributes (32 bits) and its data; one `write` of
//! both changes it, and removing the file removes the variable.

use super::{FileType, Inode};
use crate::abi::{Errno, KResult};
use crate::efi::{self, Guid};
use alloc::format;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// Non-volatile, boot service and runtime access: what a new variable
/// without data yet is said to have.
const KEPT: u32 = 7;

struct Dir {
    me: Weak<Dir>,
    parent: Weak<dyn Inode>,
    ino: u64,
}

struct Variable {
    dir: Weak<Dir>,
    ino: u64,
    name: String,
    guid: Guid,
}

pub fn root(parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    Arc::new_cyclic(|me| Dir {
        me: me.clone(),
        parent: Arc::downgrade(parent),
        ino: super::new_ino(),
    })
}

fn guid_text(g: &Guid) -> String {
    let a = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let b = u16::from_le_bytes([g[4], g[5]]);
    let c = u16::from_le_bytes([g[6], g[7]]);
    let mut s = format!("{a:08x}-{b:04x}-{c:04x}-{:02x}{:02x}-", g[8], g[9]);
    for x in &g[10..] {
        s += &format!("{x:02x}");
    }
    s
}

/// The GUID of a text like the one `guid_text` makes.
fn guid(s: &str) -> Option<Guid> {
    const DASHES: [usize; 4] = [8, 13, 18, 23];
    let b = s.as_bytes();
    if b.len() != 36 {
        return None;
    }
    let mut digits = Vec::new();
    for (i, &c) in b.iter().enumerate() {
        if DASHES.contains(&i) {
            if c != b'-' {
                return None;
            }
        } else {
            digits.push((c as char).to_digit(16)? as u8);
        }
    }
    let mut g = [0u8; 16];
    for (x, d) in g.iter_mut().zip(digits.as_chunks::<2>().0) {
        *x = d[0] << 4 | d[1];
    }
    g[0..4].reverse();
    g[4..6].reverse();
    g[6..8].reverse();
    Some(g)
}

/// A file name's variable: "BootOrder-8be4df61-…".
fn split(file: &str) -> Option<(&str, Guid)> {
    let at = file.len().checked_sub(37)?;
    let (name, rest) = (file.get(..at)?, file.get(at..)?);
    let g = guid(rest.strip_prefix('-')?)?;
    (!name.is_empty()).then_some((name, g))
}

/// The same variable has the same number each time it is looked at.
fn ino(name: &str, guid: &Guid) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in name.as_bytes().iter().chain(guid) {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h | 1 << 63
}

impl Dir {
    fn file(&self, name: &str, guid: Guid) -> Arc<dyn Inode> {
        Arc::new(Variable {
            dir: self.me.clone(),
            ino: ino(name, &guid),
            name: name.into(),
            guid,
        })
    }
}

impl Inode for Dir {
    fn file_type(&self) -> FileType {
        FileType::Directory
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o755
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.parent.upgrade()
    }
    fn lookup(&self, file: &str) -> KResult<Arc<dyn Inode>> {
        let (name, guid) = split(file).ok_or(Errno::ENOENT)?;
        match efi::get(name, &guid) {
            // Too large to be read is there too.
            Ok(_) | Err(Errno::EFBIG) => Ok(self.file(name, guid)),
            Err(e) => Err(e),
        }
    }
    fn create(&self, file: &str, ty: FileType, _perm: u32) -> KResult<Arc<dyn Inode>> {
        if ty != FileType::Regular {
            return Err(Errno::EPERM);
        }
        let (name, guid) = split(file).ok_or(Errno::EINVAL)?;
        Ok(self.file(name, guid))
    }
    fn remove(&self, file: &str, dir: bool) -> KResult<()> {
        let (name, guid) = split(file).ok_or(Errno::ENOENT)?;
        if dir {
            return Err(Errno::ENOTDIR);
        }
        let (attributes, _) = efi::get(name, &guid)?;
        efi::set(name, &guid, attributes, &[])
    }
    fn entries(&self) -> KResult<Vec<(String, Arc<dyn Inode>)>> {
        let all = efi::names()?;
        Ok(all
            .into_iter()
            .filter(|(name, _)| !name.contains('/'))
            .map(|(name, guid)| {
                let file = format!("{name}-{}", guid_text(&guid));
                (file, self.file(&name, guid))
            })
            .collect())
    }
}

impl Variable {
    fn contents(&self) -> KResult<Vec<u8>> {
        let (attributes, data) = match efi::get(&self.name, &self.guid) {
            Err(Errno::ENOENT) => (KEPT, Vec::new()), // just made
            r => r?,
        };
        Ok([&attributes.to_le_bytes()[..], &data].concat())
    }
}

impl Inode for Variable {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o644
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.dir.upgrade().map(|d| d as Arc<dyn Inode>)
    }
    fn size(&self) -> u64 {
        self.contents().map_or(0, |c| c.len() as u64)
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let c = self.contents()?;
        let rest = c.get(off as usize..).unwrap_or(&[]);
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
    fn write_at(&self, _off: u64, data: &[u8]) -> KResult<usize> {
        let (attributes, value) = data.split_first_chunk().ok_or(Errno::EINVAL)?;
        efi::set(
            &self.name,
            &self.guid,
            u32::from_le_bytes(*attributes),
            value,
        )?;
        Ok(data.len())
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Ok(()) // the write replaces everything
    }
}

#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;

    pub fn names() {
        let file = "BootOrder-8be4df61-93ca-11d2-aa0d-00e098032b8c";
        let (name, g) = split(file).unwrap();
        assert_eq!(name, "BootOrder");
        assert_eq!(g[..8], [0x61, 0xdf, 0xe4, 0x8b, 0xca, 0x93, 0xd2, 0x11]);
        assert_eq!(format!("{name}-{}", guid_text(&g)), file);
        assert!(split("-8be4df61-93ca-11d2-aa0d-00e098032b8c").is_none());
        assert!(split("BootOrder").is_none());
        assert!(split("X-8be4df61-93ca-11d2-aa0d-00e098032b8é").is_none());
    }

    /// Reads, makes, changes and removes a variable of the firmware.
    pub fn variables() {
        let g: Guid = *b"SegOS's own test";
        let _ = efi::set("SegTest", &g, KEPT, &[]);
        assert_eq!(efi::get("SegTest", &g), Err(Errno::ENOENT));
        efi::set("SegTest", &g, KEPT, b"one").unwrap();
        efi::set("SegTest", &g, KEPT, b"three").unwrap();
        assert_eq!(efi::get("SegTest", &g), Ok((KEPT, b"three".to_vec())));
        let has = || efi::names().unwrap().contains(&("SegTest".into(), g));
        assert!(has());
        efi::set("SegTest", &g, KEPT, &[]).unwrap();
        assert!(!has());
    }
}
