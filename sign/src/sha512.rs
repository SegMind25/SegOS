//! SHA-512.

const K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

fn block(h: &mut [u64; 8], b: &[u8]) {
    let mut w = [0u64; 80];
    for (i, c) in b.chunks_exact(8).enumerate() {
        w[i] = u64::from_be_bytes(c.try_into().unwrap());
    }
    for i in 16..80 {
        let (a, e) = (w[i - 15], w[i - 2]);
        let s0 = a.rotate_right(1) ^ a.rotate_right(8) ^ (a >> 7);
        let s1 = e.rotate_right(19) ^ e.rotate_right(61) ^ (e >> 6);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let mut v = *h;
    for i in 0..80 {
        let [a, b, c, d, e, f, g, hh] = v;
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add((e & f) ^ (!e & g))
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
        v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
    }
    for (x, y) in h.iter_mut().zip(v) {
        *x = x.wrapping_add(y);
    }
}

/// The digest of `parts`, one after the other.
pub fn sha512_of(parts: &[&[u8]]) -> [u8; 64] {
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];
    // What does not fill a block yet.
    let mut buf = [0u8; 128];
    let mut held = 0;
    let mut len = 0u128;
    for mut p in parts.iter().copied() {
        len += p.len() as u128;
        if held > 0 {
            let n = p.len().min(128 - held);
            buf[held..held + n].copy_from_slice(&p[..n]);
            held += n;
            p = &p[n..];
            if held < 128 {
                continue;
            }
            block(&mut h, &buf);
        }
        let mut whole = p.chunks_exact(128);
        for b in &mut whole {
            block(&mut h, b);
        }
        let rest = whole.remainder();
        buf[..rest.len()].copy_from_slice(rest);
        held = rest.len();
    }
    buf[held] = 0x80;
    buf[held + 1..].fill(0);
    if held >= 112 {
        block(&mut h, &buf);
        buf.fill(0);
    }
    buf[112..].copy_from_slice(&(len * 8).to_be_bytes());
    block(&mut h, &buf);
    let mut out = [0u8; 64];
    for (o, x) in out.chunks_exact_mut(8).zip(h) {
        o.copy_from_slice(&x.to_be_bytes());
    }
    out
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    sha512_of(&[data])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest() {
        let hex = |d: [u8; 64]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert!(hex(sha512(b"abc")).starts_with("ddaf35a193617abacc417349ae204131"));
        assert!(hex(sha512(b"")).starts_with("cf83e1357eefb8bdf1542850d66d8007"));
        // 200 times `a`, as sha512sum has it.
        assert!(hex(sha512(&[b'a'; 200])).starts_with("4b11459c33f52a22ee8236782714c150"));
    }

    #[test]
    fn in_parts() {
        let data: Vec<u8> = (0..700u32).map(|i| (i * 7) as u8).collect();
        for len in [0, 1, 111, 112, 127, 128, 129, 240, 256, 700] {
            let d = &data[..len];
            for cut in [0, 1, 100, 127, 128, 200, 256] {
                let (a, b) = d.split_at(cut.min(len));
                let (b, c) = b.split_at(b.len() / 3);
                assert_eq!(sha512_of(&[a, b, c]), sha512(d));
            }
        }
    }
}
