//! SHA-1, HMAC, PBKDF2, AES-128 and CCMP: what WPA2 is made of.

use alloc::vec::Vec;

pub fn sha1(parts: &[&[u8]]) -> [u8; 20] {
    let mut h = [
        0x6745_2301u32,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let mut block = [0u8; 64];
    let (mut at, mut len) = (0, 0u64);
    for &b in parts.iter().copied().flatten() {
        block[at] = b;
        (at, len) = (at + 1, len + 1);
        if at == 64 {
            sha1_block(&mut h, &block);
            at = 0;
        }
    }
    block[at] = 0x80;
    block[at + 1..].fill(0);
    if at >= 56 {
        sha1_block(&mut h, &block);
        block.fill(0);
    }
    block[56..].copy_from_slice(&(len * 8).to_be_bytes());
    sha1_block(&mut h, &block);
    let mut out = [0; 20];
    for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        o.copy_from_slice(&w.to_be_bytes());
    }
    out
}

fn sha1_block(h: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for (w, b) in w.iter_mut().zip(block.as_chunks::<4>().0) {
        *w = u32::from_be_bytes(*b);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (i, w) in w.iter().enumerate() {
        let (f, k) = match i / 20 {
            0 => (b & c | !b & d, 0x5a82_7999),
            1 => (b ^ c ^ d, 0x6ed9_eba1),
            2 => (b & c | b & d | c & d, 0x8f1b_bcdcu32),
            _ => (b ^ c ^ d, 0xca62_c1d6),
        };
        let t = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(*w);
        (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
    }
    for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
        *h = h.wrapping_add(v);
    }
}

pub fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&sha1(&[key]));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let (inner, outer) = (k.map(|b| b ^ 0x36), k.map(|b| b ^ 0x5c));
    let all: Vec<&[u8]> = [&inner[..]]
        .into_iter()
        .chain(parts.iter().copied())
        .collect();
    sha1(&[&outer, &sha1(&all)])
}

/// The key of a network from its password and name (PBKDF2, 4096 rounds).
pub fn password_key(password: &[u8], ssid: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, part) in out.chunks_mut(20).enumerate() {
        let mut u = hmac_sha1(password, &[ssid, &(i as u32 + 1).to_be_bytes()]);
        let mut sum = u;
        for _ in 1..4096 {
            u = hmac_sha1(password, &[&u]);
            sum.iter_mut().zip(u).for_each(|(s, u)| *s ^= u);
        }
        part.copy_from_slice(&sum[..part.len()]);
    }
    out
}

/// 802.11's PRF: `N` bytes from a key, a label and data.
pub fn prf<const N: usize>(key: &[u8], label: &str, data: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    for (i, part) in out.chunks_mut(20).enumerate() {
        let h = hmac_sha1(key, &[label.as_bytes(), &[0], data, &[i as u8]]);
        part.copy_from_slice(&h[..part.len()]);
    }
    out
}

/// Compares without telling by the time it takes where they differ.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (a, b)| d | a ^ b) == 0
}

const fn times(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = a << 1 ^ if a & 0x80 != 0 { 0x1b } else { 0 };
        b >>= 1;
    }
    r
}

const SBOX: [u8; 256] = {
    let mut s = [0; 256];
    let mut i = 0;
    while i < 256 {
        // The inverse is the 254th power.
        let (mut inverse, mut k) = (1, 0);
        while k < 254 {
            inverse = times(inverse, i as u8);
            k += 1;
        }
        let v = inverse;
        s[i] = v ^ v.rotate_left(1) ^ v.rotate_left(2) ^ v.rotate_left(3) ^ v.rotate_left(4) ^ 0x63;
        i += 1;
    }
    s
};

const UNSBOX: [u8; 256] = {
    let mut s = [0; 256];
    let mut i = 0;
    while i < 256 {
        s[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    s
};

type Block = [u8; 16];

fn xor(a: &mut Block, b: &[u8]) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
}

/// AES with a key of 128 bits.
pub struct Aes([Block; 11]);

impl Aes {
    pub fn new(key: &Block) -> Aes {
        let mut rounds = [*key; 11];
        let mut constant = 1;
        for r in 1..11 {
            let old = rounds[r - 1];
            let mut last = [old[13], old[14], old[15], old[12]].map(|b| SBOX[b as usize]);
            last[0] ^= constant;
            constant = times(constant, 2);
            for i in 0..16 {
                last[i % 4] ^= old[i];
                rounds[r][i] = last[i % 4];
            }
        }
        Aes(rounds)
    }

    pub fn encrypt(&self, b: &mut Block) {
        xor(b, &self.0[0]);
        for (r, key) in self.0.iter().enumerate().skip(1) {
            // Substitute and shift the rows.
            let s: Block = core::array::from_fn(|i| SBOX[b[(i + 4 * (i % 4)) % 16] as usize]);
            *b = if r == 10 { s } else { mix(&s, [2, 3, 1, 1]) };
            xor(b, key);
        }
    }

    pub fn decrypt(&self, b: &mut Block) {
        for (r, key) in self.0.iter().enumerate().skip(1).rev() {
            xor(b, key);
            let s = if r == 10 { *b } else { mix(b, [14, 11, 13, 9]) };
            *b = core::array::from_fn(|i| UNSBOX[s[(i + 12 * (i % 4)) % 16] as usize]);
        }
        xor(b, &self.0[0]);
    }
}

fn mix(s: &Block, by: [u8; 4]) -> Block {
    core::array::from_fn(|i| {
        (0..4).fold(0, |v, k| {
            v ^ times(s[i / 4 * 4 + k], by[(k + 4 - i % 4) % 4])
        })
    })
}

/// Unwraps keys (RFC 3394); None if they were changed on the way.
pub fn unwrap(key: &Block, data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 || !data.len().is_multiple_of(8) {
        return None;
    }
    let aes = Aes::new(key);
    let mut a: [u8; 8] = data[..8].try_into().unwrap();
    let mut r = data[8..].to_vec();
    let n = r.len() / 8;
    for t in (1..=6 * n).rev() {
        let i = (t - 1) % n * 8;
        let mut b = [0; 16];
        b[..8].copy_from_slice(&(u64::from_be_bytes(a) ^ t as u64).to_be_bytes());
        b[8..].copy_from_slice(&r[i..i + 8]);
        aes.decrypt(&mut b);
        a.copy_from_slice(&b[..8]);
        r[i..i + 8].copy_from_slice(&b[8..]);
    }
    same(&a, &[0xa6; 8]).then_some(r)
}

/// How much longer CCMP makes a frame: its header, and its check.
pub const CCMP_HEADER: usize = 8;
pub const CCMP_CHECK: usize = 8;

/// CCM's counter blocks and the check of `data`, for a frame that begins
/// with `header` and is the `number`th.
struct Ccm {
    aes: Aes,
    counter: Block,
    check: Block,
}

impl Ccm {
    fn new(key: &Block, header: &[u8], number: u64, len: usize) -> Ccm {
        // What repeating it or saving power changes is left out.
        let mut aad = header.to_vec();
        aad[0] &= 0x8f;
        aad[1] = aad[1] & 0xc7 | 0x40;
        aad[22] &= 0x0f;
        aad[23] = 0;
        let mut priority = 0;
        if header.len() == 26 {
            priority = header[24] & 15;
            (aad[24], aad[25]) = (priority, 0);
        }
        aad.drain(2..4); // the duration
        let mut nonce = [0; 16];
        nonce[1] = priority;
        nonce[2..8].copy_from_slice(&header[10..16]);
        nonce[8..14].copy_from_slice(&number.to_be_bytes()[2..]);

        let aes = Aes::new(key);
        let mut check = nonce;
        check[0] = 0x59;
        check[14..].copy_from_slice(&(len as u16).to_be_bytes());
        aes.encrypt(&mut check);
        aad.splice(0..0, (aad.len() as u16).to_be_bytes());
        nonce[0] = 1;
        let mut ccm = Ccm {
            aes,
            counter: nonce,
            check,
        };
        ccm.add(&aad);
        ccm
    }

    fn add(&mut self, data: &[u8]) {
        for part in data.chunks(16) {
            xor(&mut self.check, part);
            self.aes.encrypt(&mut self.check);
        }
    }

    /// Encrypts or decrypts block `i` (0 is the check's).
    fn turn(&self, i: usize, part: &mut [u8]) {
        let mut b = self.counter;
        b[14..].copy_from_slice(&(i as u16).to_be_bytes());
        self.aes.encrypt(&mut b);
        part.iter_mut().zip(b).for_each(|(p, b)| *p ^= b);
    }

    fn turn_all(&self, data: &mut [u8]) {
        for (i, part) in data.chunks_mut(16).enumerate() {
            self.turn(i + 1, part);
        }
    }

    fn finish(mut self) -> [u8; CCMP_CHECK] {
        let mut check = core::mem::take(&mut self.check);
        self.turn(0, &mut check);
        *check.first_chunk().unwrap()
    }
}

/// The frame `header` + `data`, encrypted as the `number`th with key `id`.
pub fn ccmp_seal(key: &Block, id: u8, number: u64, header: &[u8], data: &[u8]) -> Vec<u8> {
    let mut ccm = Ccm::new(key, header, number, data.len());
    let n = number.to_le_bytes();
    let mut out = header.to_vec();
    out[1] |= 0x40;
    out.extend([n[0], n[1], 0, 0x20 | id << 6, n[2], n[3], n[4], n[5]]);
    let at = out.len();
    out.extend_from_slice(data);
    ccm.add(data);
    ccm.turn_all(&mut out[at..]);
    out.extend(ccm.finish());
    out
}

/// Which key `body` (what follows a frame's header) is encrypted with, and
/// its number.
pub fn ccmp_number(body: &[u8]) -> Option<(u8, u64)> {
    let h: &[u8; CCMP_HEADER] = body.first_chunk()?;
    let n = [h[0], h[1], h[4], h[5], h[6], h[7], 0, 0];
    (h[3] & 0x20 != 0).then_some((h[3] >> 6, u64::from_le_bytes(n)))
}

/// Decrypts `body`; None if it is not as it was sent.
pub fn ccmp_open(key: &Block, header: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    let (_, number) = ccmp_number(body)?;
    let len = body.len().checked_sub(CCMP_HEADER + CCMP_CHECK)?;
    let (data, check) = body[CCMP_HEADER..].split_at(len);
    let mut ccm = Ccm::new(key, header, number, len);
    let mut data = data.to_vec();
    ccm.turn_all(&mut data);
    ccm.add(&data);
    same(&ccm.finish(), check).then_some(data)
}
