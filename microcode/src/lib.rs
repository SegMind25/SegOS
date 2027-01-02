//! Processors' microcode updates: which file has a processor's, and which
//! of the updates in it is for it.
//!
//! Intel and AMD correct their processors' mistakes with these. A PC's
//! firmware brings some, often old ones. The files are the makers' own, as
//! every Linux system has them, one for each model (Intel) or family (AMD).
//! The processor itself checks its maker's signature on an update.
//!
//! segboot reads the file that [`Cpu::file`] names; the kernel gives each
//! processor what [`Cpu::update`] finds in it.

#![cfg_attr(not(test), no_std)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maker {
    Intel,
    Amd,
}

/// A processor, as an update is made for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub maker: Maker,
    /// CPUID leaf 1's EAX: family, model and stepping.
    pub signature: u32,
}

/// The longest name [`Cpu::file`] gives.
pub const NAME: usize = 8;

/// An update for one processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update<'a> {
    pub revision: u32,
    /// What the processor is given the address of.
    pub data: &'a [u8],
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let b = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(b.try_into().ok()?))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    let b = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(b.try_into().ok()?))
}

impl Cpu {
    /// From CPUID's leaf 0 (its EBX, EDX and ECX) and leaf 1 (its EAX).
    /// None of a maker whose updates nobody publishes.
    pub fn new(vendor: [u32; 3], signature: u32) -> Option<Cpu> {
        let mut name = [0u8; 12];
        for (to, r) in name.as_chunks_mut::<4>().0.iter_mut().zip(vendor) {
            to.copy_from_slice(&r.to_le_bytes());
        }
        let maker = match &name {
            b"GenuineIntel" => Maker::Intel,
            b"AuthenticAMD" => Maker::Amd,
            _ => return None,
        };
        Some(Cpu { maker, signature })
    }

    /// The processor this runs on.
    #[cfg(target_arch = "x86_64")]
    pub fn this() -> Option<Cpu> {
        use core::arch::x86_64::__cpuid;
        let r = __cpuid(0);
        Cpu::new([r.ebx, r.edx, r.ecx], __cpuid(1).eax)
    }

    pub fn family(&self) -> u32 {
        let base = self.signature >> 8 & 0xf;
        base + if base == 0xf {
            self.signature >> 20 & 0xff
        } else {
            0
        }
    }

    pub fn model(&self) -> u32 {
        let low = self.signature >> 4 & 0xf;
        // Intel's family 6 and everybody's from 15 on have more models.
        if matches!(self.signature >> 8 & 0xf, 6 | 0xf) {
            low | (self.signature >> 16 & 0xf) << 4
        } else {
            low
        }
    }

    pub fn stepping(&self) -> u32 {
        self.signature & 0xf
    }

    /// The file with its updates: `06-3d-04` (Intel: family, model and
    /// stepping) or `amd-17h` (AMD: the family). In ASCII, and its length.
    pub fn file(&self) -> ([u8; NAME], usize) {
        let hex = |n: u32| b"0123456789abcdef"[n as usize & 0xf];
        let (f, m) = (self.family(), self.model());
        match self.maker {
            Maker::Intel => {
                let s = self.stepping();
                let name = [
                    hex(f >> 4),
                    hex(f),
                    b'-',
                    hex(m >> 4),
                    hex(m),
                    b'-',
                    hex(s >> 4),
                    hex(s),
                ];
                (name, 8)
            }
            Maker::Amd => ([b'a', b'm', b'd', b'-', hex(f >> 4), hex(f), b'h', 0], 7),
        }
    }

    /// The newest update for it in `file`. `platform` is Intel's number of
    /// the kind of socket (0 to 7), which AMD does not have.
    pub fn update<'a>(&self, file: &'a [u8], platform: u32) -> Option<Update<'a>> {
        let mut best: Option<Update> = None;
        let mut better = |u: Update<'a>| {
            if best.is_none_or(|b| u.revision > b.revision) {
                best = Some(u);
            }
        };
        match self.maker {
            Maker::Intel => intel(file, self.signature, 1 << (platform & 7), &mut better),
            Maker::Amd => amd(file, self.signature, &mut better),
        };
        best
    }
}

/// Intel's: updates one after another, each with a header of 48 bytes
/// (Intel's manual, volume 3, "Microcode Update Facilities"). What is
/// damaged ends the search.
fn intel<'a>(
    mut file: &'a [u8],
    signature: u32,
    platform: u32,
    found: &mut impl FnMut(Update<'a>),
) -> Option<()> {
    const HEADER: usize = 48;
    loop {
        let version = u32_at(file, 0)?;
        let revision = u32_at(file, 4)?;
        // Of the first processors with updates, 0: these sizes.
        let data = match u32_at(file, 28)? as usize {
            0 => 2000,
            n => n,
        };
        let total = match u32_at(file, 32)? as usize {
            0 => HEADER + 2000,
            n => n,
        };
        let one = file.get(..total)?;
        let body = one.get(HEADER..HEADER.checked_add(data)?)?;
        let sum = |b: &[u8]| {
            b.as_chunks::<4>()
                .0
                .iter()
                .fold(0u32, |s, w| s.wrapping_add(u32_at(w, 0).unwrap_or(0)))
        };
        if version != 1 || total % 4 != 0 || sum(one) != 0 {
            return None;
        }
        let fits = |at: usize, flags: usize| {
            Some(u32_at(one, at)? == signature && u32_at(one, flags)? & platform != 0)
        };
        // Behind the data, other processors it is for too: how many, a
        // checksum and 12 unused bytes, then signature, flags, checksum.
        let table = HEADER + data;
        let others = u32_at(one, table).unwrap_or(0) as usize;
        let other = (0..others.min(one.len() / 12)).any(|i| {
            let at = table + 20 + 12 * i;
            fits(at, at + 4) == Some(true)
        });
        if other || fits(12, 24)? {
            found(Update {
                revision,
                data: body,
            });
        }
        file = &file[total..];
    }
}

/// AMD's: containers of a table, from signatures to numbers of 16 bits,
/// and updates with such a number.
fn amd<'a>(mut file: &'a [u8], signature: u32, found: &mut impl FnMut(Update<'a>)) -> Option<()> {
    const MAGIC: u32 = 0x0041_4d44;
    const TABLE: u32 = 0;
    const UPDATE: u32 = 1;
    let mut number = None;
    loop {
        if u32_at(file, 0)? == MAGIC {
            file = &file[4..];
            number = None;
        }
        let kind = u32_at(file, 0)?;
        let size = u32_at(file, 4)? as usize;
        let body = file.get(8..size.checked_add(8)?)?;
        match kind {
            TABLE => {
                number = body
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .find(|e| u32_at(&e[..], 0) == Some(signature))
                    .and_then(|e| u16_at(e, 12));
            }
            UPDATE => {
                if number.is_some() && u16_at(body, 24) == number {
                    found(Update {
                        revision: u32_at(body, 4)?,
                        data: body,
                    });
                }
            }
            _ => return None,
        }
        file = &file[8 + size..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTEL: [u32; 3] = [0x756e_6547, 0x4965_6e69, 0x6c65_746e];
    const AMD: [u32; 3] = [0x6874_7541, 0x6974_6e65, 0x444d_4163];

    fn name(c: Cpu) -> String {
        let (n, len) = c.file();
        String::from_utf8(n[..len].to_vec()).unwrap()
    }

    #[test]
    fn names_as_the_makers_name_them() {
        // A Core i3-5005U, a Core i9-9900K, a Pentium 4.
        for (sig, want) in [
            (0x306d4, "06-3d-04"),
            (0x906ed, "06-9e-0d"),
            (0xf29, "0f-02-09"),
        ] {
            assert_eq!(name(Cpu::new(INTEL, sig).unwrap()), want);
        }
        // Ryzens of Zen 2, Zen 4 and Zen 5; a Phenom II.
        for (sig, want) in [
            (0x870f10, "amd-17h"),
            (0xa60f12, "amd-19h"),
            (0xb40f40, "amd-1ah"),
            (0x100f42, "amd-10h"),
        ] {
            assert_eq!(name(Cpu::new(AMD, sig).unwrap()), want);
        }
        assert_eq!(Cpu::new([0; 3], 0x306d4), None);
    }

    fn put(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// An update of Intel's, with another signature it is for.
    fn made(sig: u32, flags: u32, rev: u32, other: Option<(u32, u32)>) -> Vec<u8> {
        let data = 64;
        let total = 48 + data + other.map_or(0, |_| 32);
        let mut b = vec![0u8; total];
        for (at, v) in [
            (0, 1),
            (4, rev),
            (12, sig),
            (20, 1),
            (24, flags),
            (28, data as u32),
            (32, total as u32),
        ] {
            put(&mut b, at, v);
        }
        b[48] = rev as u8;
        if let Some((s, f)) = other {
            put(&mut b, 48 + data, 1);
            put(&mut b, 48 + data + 20, s);
            put(&mut b, 48 + data + 24, f);
        }
        let sum = b
            .as_chunks::<4>()
            .0
            .iter()
            .fold(0u32, |s, w| s.wrapping_add(u32_at(w, 0).unwrap()));
        put(&mut b, 16, sum.wrapping_neg());
        b
    }

    #[test]
    fn intels_newest_for_this_processor_and_socket() {
        let file = [
            made(0x306d4, 0xc0, 0x20, None),
            made(0x306d4, 0xc0, 0x2f, None),
            made(0x306d4, 0x01, 0x99, None),
            made(0x40651, 0xff, 0x26, Some((0x306d3, 0x02))),
        ]
        .concat();
        let of = |sig, platform| {
            let u = Cpu::new(INTEL, sig).unwrap().update(&file, platform)?;
            assert_eq!((u.data.len(), u.data[0]), (64, u.revision as u8));
            Some(u.revision)
        };
        assert_eq!(of(0x306d4, 6), Some(0x2f));
        assert_eq!(of(0x306d4, 0), Some(0x99));
        assert_eq!(of(0x306d4, 3), None);
        assert_eq!(of(0x306d3, 1), Some(0x26));
        assert_eq!(of(0x306d3, 2), None);
        assert_eq!(of(0x906ed, 1), None);
    }

    #[test]
    fn damaged_files_give_nothing_and_do_not_crash() {
        let cpu = Cpu::new(INTEL, 0x306d4).unwrap();
        let mut file = made(0x306d4, 0xff, 5, None);
        file[60] ^= 1;
        assert_eq!(cpu.update(&file, 0), None);
        let amd = Cpu::new(AMD, 0x870f10).unwrap();
        for (cpu, file) in [
            (cpu, made(0x306d4, 0xff, 5, Some((1, 1)))),
            (amd, container()),
        ] {
            for end in 0..file.len() {
                assert_eq!(cpu.update(&file[..end], 0).filter(|_| end < 100), None);
            }
            for at in 0..file.len().min(200) {
                let mut f = file.clone();
                f[at] = 0xff;
                let _ = cpu.update(&f, 0);
            }
        }
    }

    /// A container of AMD's with one update for the Ryzen 0x870f10.
    fn container() -> Vec<u8> {
        let mut b = vec![0u8; 12 + 32 + 8 + 128];
        for (at, v) in [
            (0, 0x0041_4d44),
            (8, 32),
            (12, 0x870f10),
            (24, 0x8710),
            (44, 1),
            (48, 128),
            (56, 0x0870_1034),
            (76, 0x8710),
        ] {
            put(&mut b, at, v);
        }
        b
    }

    #[test]
    fn amds_by_the_table_of_its_own_container() {
        let cpu = Cpu::new(AMD, 0x870f10).unwrap();
        let mut other = container();
        put(&mut other, 12, 0x830f10);
        put(&mut other, 56, 0x0999_9999);
        let file = [other, container()].concat();
        let u = cpu.update(&file, 0).unwrap();
        assert_eq!((u.revision, u.data.len()), (0x0870_1034, 128));
        assert_eq!(Cpu::new(AMD, 0x800f11).unwrap().update(&file, 0), None);
    }

    /// Every file of a directory of the makers' (`MICROCODE_DIR`, as
    /// `cargo xtask` puts them on the disc) is found by its own name.
    #[test]
    fn the_makers_files() {
        let Some(dir) = std::env::var_os("MICROCODE_DIR") else {
            return;
        };
        let (mut intel, mut amd) = (0, 0);
        for f in std::fs::read_dir(dir).unwrap() {
            let f = f.unwrap();
            let want = f.file_name().into_string().unwrap();
            let b = std::fs::read(f.path()).unwrap();
            let found = if want.starts_with("amd-") {
                amd += 1;
                // The table's first processor of each container.
                let cpu = Cpu::new(AMD, u32_at(&b, 12).unwrap()).unwrap();
                (name(cpu), cpu.update(&b, 0).is_some())
            } else {
                intel += 1;
                let flags = u32_at(&b, 24).unwrap();
                let cpu = Cpu::new(INTEL, u32_at(&b, 12).unwrap()).unwrap();
                let u = cpu.update(&b, flags.trailing_zeros() & 7);
                (name(cpu), flags == 0 || u.is_some())
            };
            assert!(found.1, "{want}");
            if want.starts_with("amd-") {
                // (The families before 15h share one file.)
                assert!(found.0 == want || *want < *"amd-15h", "{want}: {}", found.0);
            }
        }
        assert!(intel > 50 && amd >= 5, "{intel} and {amd}");
    }
}
