//! Decompresses deflate data (RFC 1951), as gzip makes it.

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    hold: u32,
    count: u32,
}

impl Bits<'_> {
    fn get(&mut self, n: u32) -> Option<u32> {
        while self.count < n {
            self.hold |= (*self.data.get(self.at)? as u32) << self.count;
            self.at += 1;
            self.count += 8;
        }
        let v = self.hold & ((1u32 << n) - 1);
        self.hold >>= n;
        self.count -= n;
        Some(v)
    }
}

/// A canonical Huffman code: how many codes of each length, and their
/// symbols in order.
struct Code {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> Code {
        let mut counts = [0; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut symbols: Vec<u16> = (0..lengths.len() as u16).collect();
        symbols.retain(|&s| lengths[s as usize] != 0);
        symbols.sort_by_key(|&s| (lengths[s as usize], s));
        Code { counts, symbols }
    }

    fn read(&self, b: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.get(1)? as i32;
            let n = self.counts[len] as i32;
            if code - first < n {
                return self.symbols.get((index + code - first) as usize).copied();
            }
            index += n;
            first = (first + n) << 1;
            code <<= 1;
        }
        None
    }
}

const LENGTH: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// The smallest distance of a distance symbol, and its extra bits.
fn distance(symbol: u16) -> Option<(u32, u32)> {
    match symbol {
        0..4 => Some((symbol as u32 + 1, 0)),
        4..30 => {
            let extra = symbol as u32 / 2 - 1;
            Some((((2 + symbol as u32 % 2) << extra) + 1, extra))
        }
        _ => None,
    }
}

/// `data` decompressed; None if it is damaged or not `size` bytes.
pub fn inflate(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut b = Bits {
        data,
        at: 0,
        hold: 0,
        count: 0,
    };
    let mut out = Vec::with_capacity(size);
    loop {
        let last = b.get(1)? != 0;
        match b.get(2)? {
            0 => {
                (b.hold, b.count) = (0, 0);
                let head = b.data.get(b.at..b.at + 4)?;
                let n = u16::from_le_bytes([head[0], head[1]]);
                if n != !u16::from_le_bytes([head[2], head[3]]) {
                    return None;
                }
                b.at += 4;
                out.extend_from_slice(b.data.get(b.at..b.at + n as usize)?);
                b.at += n as usize;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                block(&mut b, &mut out, size, &Code::new(&l), &Code::new(&[5; 30]))?;
            }
            2 => {
                let (nl, nd) = (b.get(5)? as usize + 257, b.get(5)? as usize + 1);
                let nc = b.get(4)? as usize + 4;
                let mut l = [0u8; 19];
                const ORDER: [u8; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                for &i in &ORDER[..nc] {
                    l[i as usize] = b.get(3)? as u8;
                }
                let code = Code::new(&l);
                let mut l: Vec<u8> = Vec::new();
                while l.len() < nl + nd {
                    let (v, n) = match code.read(&mut b)? {
                        s @ 0..16 => (s as u8, 1),
                        16 => (*l.last()?, 3 + b.get(2)?),
                        17 => (0, 3 + b.get(3)?),
                        _ => (0, 11 + b.get(7)?),
                    };
                    l.resize(l.len() + n as usize, v);
                }
                if l.len() != nl + nd {
                    return None;
                }
                let (a, d) = l.split_at(nl);
                block(&mut b, &mut out, size, &Code::new(a), &Code::new(d))?;
            }
            _ => return None,
        }
        if out.len() > size {
            return None;
        }
        if last {
            return (out.len() == size).then_some(out);
        }
    }
}

fn block(b: &mut Bits, out: &mut Vec<u8>, size: usize, lits: &Code, dists: &Code) -> Option<()> {
    loop {
        match lits.read(b)? {
            s @ 0..256 => out.push(s as u8),
            256 => return Some(()),
            s => {
                let (base, extra) = *LENGTH.get(s as usize - 257)?;
                let n = base as usize + b.get(extra as u32)? as usize;
                let (base, extra) = distance(dists.read(b)?)?;
                let back = (base + b.get(extra)?) as usize;
                let from = out.len().checked_sub(back)?;
                for i in from..from + n {
                    out.push(out[i]);
                }
            }
        }
        if out.len() > size {
            return None;
        }
    }
}

/// The deflate data in what `gzip -n` wrote.
pub fn in_gzip(data: &[u8]) -> Option<&[u8]> {
    let plain = data.starts_with(&[0x1f, 0x8b, 8, 0]);
    plain.then(|| data.get(10..data.len().checked_sub(8)?))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_gzip_does() {
        let mut x = 1u32;
        let mut noise = move || {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 16) as u8
        };
        let own = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        for data in [
            Vec::new(),
            b"SegOS".to_vec(),
            vec![7; 300_000],
            (0..200_000).map(|_| noise()).collect(),
            own,
        ] {
            for level in ["-1", "-9"] {
                let z = crate::pack::gzip(&data, level).unwrap();
                let z = in_gzip(&z).unwrap();
                assert!(inflate(z, data.len()).as_ref() == Some(&data));
                assert!(inflate(z, data.len() + 1).is_none());
                assert!(inflate(&z[..z.len() - 1], data.len()).is_none());
            }
        }
    }
}
