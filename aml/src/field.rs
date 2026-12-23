//! Fields: bits of the registers and memory the firmware's programs use.

use crate::value::{Object, Source, Value};
use crate::{Aml, Error, Hardware, Res, join, parent};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// How a field is reached: accesses of `width` bytes, `count` of them from
/// the one numbered `first`; the field starts at bit `skip` of that.
struct Way {
    width: u64,
    first: u64,
    count: u64,
    skip: u64,
}

fn way(bit: u64, len: u64, access: u8) -> Way {
    let width = match access & 15 {
        2 => 2,
        3 => 4,
        4 => 8,
        // Any: the smallest that has all of it at once.
        0 => [1u64, 2, 4]
            .into_iter()
            .find(|w| bit / (8 * w) == (bit + len.max(1) - 1) / (8 * w))
            .unwrap_or(1),
        _ => 1,
    };
    let first = bit / (8 * width);
    let last = (bit + len.max(1) - 1) / (8 * width);
    Way {
        width,
        first,
        count: last - first + 1,
        skip: bit - first * 8 * width,
    }
}

impl<H: Hardware> Aml<H> {
    fn field(&self, path: &str) -> Res<(Source, u64, u64, u8)> {
        match self.names.get(path) {
            Some(Object::Field {
                from,
                bit,
                len,
                flags,
            }) if *len <= 1 << 16 => Ok((from.clone(), *bit, *len, *flags)),
            _ => Err(Error::Type),
        }
    }

    pub(crate) fn read_field(&mut self, path: &str) -> Res<Value> {
        let (from, bit, len, flags) = self.field(path)?;
        let w = way(bit, len, flags);
        let mut bytes = Vec::new();
        for i in 0..w.count {
            let v = self.unit(&from, (w.first + i) * w.width, w.width, None)?;
            bytes.extend_from_slice(&v.to_le_bytes()[..w.width as usize]);
        }
        Ok(self.bits(&bytes, w.skip as usize, len as usize))
    }

    pub(crate) fn write_field(&mut self, path: &str, v: &Value) -> Res<()> {
        let (from, bit, len, flags) = self.field(path)?;
        let w = way(bit, len, flags);
        let new = v.as_buf(true)?;
        for i in 0..w.count {
            let at = (w.first + i) * w.width;
            let bits = 8 * w.width;
            // Which bits of this access are the field's.
            let mine = |b: u64| (i * bits + b).checked_sub(w.skip).filter(|&n| n < len);
            let all = (0..bits).all(|b| mine(b).is_some());
            let mut value = match flags >> 5 & 3 {
                _ if all => 0,
                0 => self.unit(&from, at, w.width, None)?,
                1 => !0,
                _ => 0,
            };
            for b in 0..bits {
                if let Some(n) = mine(b) {
                    let on = new
                        .get(n as usize / 8)
                        .is_some_and(|v| v >> (n % 8) & 1 != 0);
                    value = value & !(1 << b) | (on as u64) << b;
                }
            }
            if bits < 64 {
                value &= (1 << bits) - 1;
            }
            self.unit(&from, at, w.width, Some(value))?;
        }
        Ok(())
    }

    /// One access at byte `at`: reads, or writes `value`.
    fn unit(&mut self, from: &Source, at: u64, width: u64, value: Option<u64>) -> Res<u64> {
        // (Fields may be reached through other fields.)
        self.steps = self.steps.checked_sub(1).ok_or(Error::Runaway)?;
        let find = |s: &Self, scope: &str, name: &str| {
            s.find(scope, name)
                .ok_or_else(|| Error::NotFound(join(scope, name)))
        };
        match from {
            Source::Region { at: scope, region } => {
                let region = find(self, scope, region)?;
                self.region(&region, at, width, value)
            }
            Source::Bank {
                at: scope,
                region,
                bank,
                value: which,
            } => {
                let bank = find(self, scope, bank)?;
                self.nested(|s| s.write_field(&bank, &Value::Int(*which)))?;
                let region = find(self, scope, region)?;
                self.region(&region, at, width, value)
            }
            Source::Index {
                at: scope,
                index,
                data,
            } => {
                let (index, data) = (find(self, scope, index)?, find(self, scope, data)?);
                self.nested(|s| s.write_field(&index, &Value::Int(at)))?;
                match value {
                    None => self.nested(|s| s.read_field(&data))?.as_int(),
                    Some(v) => self
                        .nested(|s| s.write_field(&data, &Value::Int(v)))
                        .map(|()| 0),
                }
            }
        }
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= crate::DEPTH {
            return Err(Error::Runaway);
        }
        self.depth += 8;
        let r = f(self);
        self.depth -= 8;
        r
    }

    fn region(&mut self, path: &str, at: u64, width: u64, value: Option<u64>) -> Res<u64> {
        let Some(&Object::Region { space, offset, len }) = self.names.get(path) else {
            return Err(Error::Type);
        };
        if at
            .checked_add(width)
            .is_none_or(|end| end > len.next_multiple_of(8))
        {
            return Err(Error::Hardware);
        }
        let mut addr = offset.wrapping_add(at);
        if space == 2 {
            addr = self.pci_device(path)? | addr & 0xffff;
        }
        match value {
            None => self.hw.read(space, addr, width as u8),
            Some(v) => self.hw.write(space, addr, width as u8, v).map(|()| 0),
        }
    }

    /// The PCI device a region at `path` is in, as [`Hardware::read`] has
    /// it. Bridges on the way are not followed: such a device cannot be
    /// reached.
    fn pci_device(&mut self, path: &str) -> Res<u64> {
        let mut scopes = vec![];
        let mut p = path;
        while let Some(up) = parent(p) {
            p = up;
            scopes.push(String::from(p));
        }
        let number = |s: &mut Self, scope: &str, name: &str| {
            let p = join(scope, name);
            if s.has(&p) {
                let v = s.nested(|s| s.evaluate(&p, Vec::new()));
                v.and_then(|v| v.as_int()).ok()
            } else {
                None
            }
        };
        let mut found = None;
        for s in &scopes {
            let root = join(s, "_BBN");
            let host = self.has(&root) || s.ends_with("PCI0");
            if host {
                let bus = number(self, s, "_BBN").unwrap_or(0);
                let device: u64 = found.ok_or(Error::Hardware)?;
                return Ok(bus << 24 | (device >> 16 & 31) << 19 | (device & 7) << 16);
            }
            if let Some(a) = number(self, s, "_ADR") {
                if found.is_some() {
                    return Err(Error::Hardware);
                }
                found = Some(a);
            }
        }
        Err(Error::Hardware)
    }
}
