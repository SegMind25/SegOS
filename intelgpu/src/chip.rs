//! Which processors these are, and how many execution units each has.

use crate::{Host, regs};

/// A processor this drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chip {
    pub name: &'static str,
    /// The generation of the graphics: 8 is Broadwell.
    pub generation: u8,
    /// The size (GT1 to GT3).
    pub gt: u8,
    /// Ticks a second of its time stamps.
    pub timestamp_hz: u32,
}

/// The processor with this PCI device ID (of Intel's).
pub fn find(device: u16) -> Option<Chip> {
    // Broadwell's are 16 GT-1 and then the kind of PC it is for: desktop,
    // laptop, server.
    if device >> 8 == 0x16 && matches!(device & 0xf, 0x2 | 0x6 | 0xa | 0xb | 0xd | 0xe) {
        let gt = (device >> 4 & 0xf) as u8 + 1;
        let name = match gt {
            1 => "Broadwell GT1",
            2 => "Broadwell GT2",
            3 => "Broadwell GT3",
            _ => return None,
        };
        return Some(Chip {
            name,
            generation: 8,
            gt,
            timestamp_hz: 12_500_000,
        });
    }
    None
}

/// The slices, subslices and execution units (EUs) that are not fused off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Topology {
    pub slices: u8,
    /// The same in each slice.
    pub subslices: u8,
    /// The units of each subslice of each slice.
    pub units: [[u8; Self::SUBSLICES]; Self::SLICES],
}

impl Topology {
    pub const SLICES: usize = 3;
    pub const SUBSLICES: usize = 3;
    pub const UNITS: usize = 8;

    pub fn read<H: Host>(host: &H) -> Topology {
        let fuse = host.read(regs::FUSE2);
        let slices = (fuse >> 25 & 0b111) as u8;
        let subslices = !(fuse >> 21) as u8 & 0b111;
        // 24 bits a slice, one after another in three registers.
        let off: [u128; 3] = regs::EU_DISABLE.map(|r| host.read(r) as u128);
        let off = off[0] | off[1] << 32 | off[2] << 64;
        let mut units = [[0; Self::SUBSLICES]; Self::SLICES];
        for (s, slice) in units.iter_mut().enumerate() {
            for (ss, unit) in slice.iter_mut().enumerate() {
                if slices >> s & 1 == 1 && subslices >> ss & 1 == 1 {
                    *unit = !(off >> (s * 24 + ss * 8)) as u8;
                }
            }
        }
        Topology {
            slices,
            subslices,
            units,
        }
    }

    pub fn total(&self) -> u32 {
        self.units.iter().flatten().map(|u| u.count_ones()).sum()
    }
}
