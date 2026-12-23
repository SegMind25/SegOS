//! HID report descriptors, as far as a pointer needs them: where a
//! report has its buttons, position (absolute, as the USB tablets of
//! virtual machines report it, or relative) and wheel.

/// A value in a report.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Field {
    /// Bits from the start of the report (its id included).
    at: usize,
    bits: usize,
    min: i32,
    max: i32,
    relative: bool,
}

impl Field {
    fn read(&self, report: &[u8]) -> Option<i32> {
        let mut v = 0u32;
        for i in 0..self.bits {
            let b = self.at + i;
            v |= ((*report.get(b / 8)? >> (b % 8) & 1) as u32) << i;
        }
        if self.min < 0 && self.bits < 32 && v >> (self.bits - 1) & 1 != 0 {
            v |= u32::MAX << self.bits;
        }
        Some(v as i32)
    }
}

/// How a pointer's reports are laid out.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Pointer {
    /// The report's id, its first byte, if the device uses ids.
    id: Option<u8>,
    /// The first button; the others follow it, a bit each.
    buttons: Field,
    count: usize,
    x: Field,
    y: Field,
    wheel: Option<Field>,
}

/// The largest absolute position [`Pointer::read`] gives.
pub const ABS_MAX: i32 = 32767;

/// What a report says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub absolute: bool,
    pub x: i32,
    pub y: i32,
    /// Away from the user is positive.
    pub wheel: i32,
    pub buttons: u8,
}

impl Pointer {
    /// The pointer a report descriptor describes, if it is one.
    pub fn parse(d: &[u8]) -> Option<Pointer> {
        let (mut page, mut min, mut max, mut size, mut count) = (0u32, 0, 0, 0usize, 0usize);
        let mut id = None;
        let mut usages = [0u32; 16];
        let mut n = 0;
        // Bits each report has so far (by its id).
        let mut used = [0usize; 256];
        let mut found = [(None, Pointer::default()); 4];
        let mut i = 0;
        while i < d.len() {
            let head = d[i];
            if head == 0xfe {
                // A long item.
                i += 3 + *d.get(i + 1)? as usize;
                continue;
            }
            let len = [0, 1, 2, 4][(head & 3) as usize];
            let b = d.get(i + 1..i + 1 + len)?;
            i += 1 + len;
            let raw = b.iter().rev().fold(0u32, |v, &b| v << 8 | b as u32);
            let signed = match len {
                1 => raw as u8 as i8 as i32,
                2 => raw as u16 as i16 as i32,
                _ => raw as i32,
            };
            match head & 0xfc {
                0x04 => page = raw,
                0x14 => min = signed,
                // (Often written without room for the sign.)
                0x24 => max = if min >= 0 { raw as i32 } else { signed },
                0x74 => size = (raw as usize).min(32),
                0x94 => count = (raw as usize).min(1024),
                0x84 => id = Some(raw as u8),
                0x08 if n < usages.len() => {
                    usages[n] = if len == 4 { raw } else { page << 16 | raw };
                    n += 1;
                }
                // Usage Minimum: buttons are given as a range.
                0x18 if n < usages.len() => {
                    usages[n] = if len == 4 { raw } else { page << 16 | raw };
                    n += 1;
                }
                0x80 => {
                    let start = if id.is_some() { 8 } else { 0 };
                    let used = &mut used[id.unwrap_or(0) as usize];
                    let slot = found
                        .iter_mut()
                        .find(|(k, p)| k.is_none() || p.id == id)
                        .map(|(k, p)| {
                            *k = Some(());
                            p.id = id;
                            p
                        });
                    if let Some(p) = slot
                        && raw & 1 == 0
                    {
                        let field = |k: usize| Field {
                            at: start + *used + k * size,
                            bits: size,
                            min,
                            max,
                            relative: raw & 4 != 0,
                        };
                        if usages[0] >> 16 == 9 && size == 1 {
                            p.buttons = field(0);
                            p.count = count;
                        }
                        for (k, &u) in usages[..n.min(count)].iter().enumerate() {
                            match u {
                                0x1_0030 => p.x = field(k),
                                0x1_0031 => p.y = field(k),
                                0x1_0038 => p.wheel = Some(field(k)),
                                _ => {}
                            }
                        }
                    }
                    *used += size * count;
                    n = 0;
                    usages[0] = 0;
                }
                // Other main items end the list of usages too.
                0x90 | 0xb0 | 0xa0 | 0xc0 => {
                    n = 0;
                    usages[0] = 0;
                }
                _ => {}
            }
        }
        found
            .iter()
            .map(|(_, p)| *p)
            .find(|p| p.x.bits > 0 && p.y.bits > 0 && p.count > 0)
    }

    pub fn absolute(&self) -> bool {
        !self.x.relative
    }

    /// Reads a report (None: another one of the device's, or too short).
    pub fn read(&self, report: &[u8]) -> Option<Motion> {
        if self.id.is_some_and(|id| report.first() != Some(&id)) {
            return None;
        }
        let mut buttons = 0;
        for i in 0..self.count.min(3) {
            let at = self.buttons.at + i;
            buttons |= (*report.get(at / 8)? >> (at % 8) & 1) << i;
        }
        let place = |f: &Field| {
            let v = f.read(report)?;
            if f.relative {
                return Some(v);
            }
            let range = (f.max as i64 - f.min as i64).max(1);
            let v = (v as i64 - f.min as i64).clamp(0, range);
            Some((v * ABS_MAX as i64 / range) as i32)
        };
        Some(Motion {
            absolute: self.absolute(),
            x: place(&self.x)?,
            y: place(&self.y)?,
            wheel: self.wheel.and_then(|w| w.read(report)).unwrap_or(0),
            buttons,
        })
    }
}

#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;

    /// QEMU's `usb-tablet`, and a mouse whose reports have an id, 12-bit
    /// motion and a second collection (media keys) before it.
    pub fn descriptors() {
        const TABLET: &[u8] = &[
            0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01,
            0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01,
            0x75, 0x05, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xff,
            0x7f, 0x35, 0x00, 0x46, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02, 0x05, 0x01,
            0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0x00, 0x45, 0x00, 0x75, 0x08, 0x95, 0x01,
            0x81, 0x06, 0xc0, 0xc0,
        ];
        let t = Pointer::parse(TABLET).unwrap();
        assert!(t.absolute());
        assert_eq!(
            t.read(&[0b101, 0xff, 0x7f, 0x00, 0x40, 0xff]),
            Some(Motion {
                absolute: true,
                x: ABS_MAX,
                y: 0x4000,
                wheel: -1,
                buttons: 5,
            })
        );
        assert_eq!(t.read(&[0, 1]), None);
        const MOUSE: &[u8] = &[
            0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x01, 0x15, 0x00, 0x26, 0xff, 0x03, 0x19,
            0x00, 0x2a, 0xff, 0x03, 0x75, 0x10, 0x95, 0x01, 0x81, 0x00, 0xc0, 0x05, 0x01, 0x09,
            0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
            0x08, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x05, 0x01, 0x16,
            0x01, 0xf8, 0x26, 0xff, 0x07, 0x75, 0x0c, 0x95, 0x02, 0x09, 0x30, 0x09, 0x31, 0x81,
            0x06, 0xc0, 0xc0,
        ];
        let m = Pointer::parse(MOUSE).unwrap();
        assert!(!m.absolute());
        assert_eq!(m.read(&[1, 0, 0, 0, 0]), None);
        assert_eq!(
            m.read(&[2, 1, 0xfe, 0x2f, 0x00]),
            Some(Motion {
                absolute: false,
                x: -2,
                y: 2,
                wheel: 0,
                buttons: 1,
            })
        );
        // Neither a keyboard nor anything cut short is a pointer.
        assert_eq!(Pointer::parse(&TABLET[..40]), None);
        assert_eq!(Pointer::parse(&MOUSE[..24]), None);
    }
}
