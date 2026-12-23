//! Ed25519 signatures (RFC 8032), made and checked. Written for clarity:
//! it is not constant-time, so make signatures on a computer of your own.

use crate::sha512::{sha512, sha512_of};

/// A number mod 2^255 - 19, in four 64-bit limbs, not always reduced.
#[derive(Clone, Copy)]
struct Fe([u64; 4]);

const P: [u64; 4] = [
    0xffff_ffff_ffff_ffed,
    u64::MAX,
    u64::MAX,
    0x7fff_ffff_ffff_ffff,
];
/// The order of the base point.
const L: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0,
    0x1000_0000_0000_0000,
];

/// a + b, and the carry.
fn add4(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    let mut r = [0; 4];
    let mut c = false;
    for i in 0..4 {
        let (s, c1) = a[i].overflowing_add(b[i]);
        let (s, c2) = s.overflowing_add(c as u64);
        (r[i], c) = (s, c1 | c2);
    }
    (r, c)
}

/// a - b, and the borrow.
fn sub4(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    let mut r = [0; 4];
    let mut c = false;
    for i in 0..4 {
        let (s, c1) = a[i].overflowing_sub(b[i]);
        let (s, c2) = s.overflowing_sub(c as u64);
        (r[i], c) = (s, c1 | c2);
    }
    (r, c)
}

fn mul4(a: &[u64; 4], b: &[u64; 4]) -> [u64; 8] {
    let mut r = [0u64; 8];
    for i in 0..4 {
        let mut c = 0u128;
        for j in 0..4 {
            c += r[i + j] as u128 + a[i] as u128 * b[j] as u128;
            r[i + j] = c as u64;
            c >>= 64;
        }
        r[i + 4] = c as u64;
    }
    r
}

fn from_le(b: &[u8]) -> [u64; 4] {
    core::array::from_fn(|i| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap()))
}

fn to_le(v: &[u64; 4]) -> [u8; 32] {
    let mut out = [0; 32];
    for (i, l) in v.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&l.to_le_bytes());
    }
    out
}

/// A 512-bit number mod L.
fn mod_l(v: &[u64; 8]) -> [u64; 4] {
    let mut r = [0u64; 4];
    for bit in (0..512).rev() {
        // r < L < 2^253: doubling cannot overflow.
        r = add4(&r, &r).0;
        r[0] |= v[bit / 64] >> (bit % 64) & 1;
        let (less, borrow) = sub4(&r, &L);
        if !borrow {
            r = less;
        }
    }
    r
}

fn hash_mod_l(parts: &[&[u8]]) -> [u64; 4] {
    let h = sha512_of(parts);
    let mut wide = [0; 8];
    wide[..4].copy_from_slice(&from_le(&h[..32]));
    wide[4..].copy_from_slice(&from_le(&h[32..]));
    mod_l(&wide)
}

impl Fe {
    const ZERO: Fe = Fe([0; 4]);
    const ONE: Fe = Fe([1, 0, 0, 0]);

    fn small(n: u64) -> Fe {
        Fe([n, 0, 0, 0])
    }
    fn add(self, o: Fe) -> Fe {
        // 2^256 = 38 (mod p).
        let (mut r, mut c) = add4(&self.0, &o.0);
        while c {
            (r, c) = add4(&r, &[38, 0, 0, 0]);
        }
        Fe(r)
    }
    fn sub(self, o: Fe) -> Fe {
        let (mut r, mut c) = sub4(&self.0, &o.0);
        while c {
            (r, c) = sub4(&r, &[38, 0, 0, 0]);
        }
        Fe(r)
    }
    fn mul(self, o: Fe) -> Fe {
        let w = mul4(&self.0, &o.0);
        let mut r = [0u64; 4];
        let mut c = 0u128;
        for i in 0..4 {
            c += w[i] as u128 + w[i + 4] as u128 * 38;
            r[i] = c as u64;
            c >>= 64;
        }
        Fe(r).add(Fe::small(c as u64 * 38))
    }
    fn square(self) -> Fe {
        self.mul(self)
    }
    fn neg(self) -> Fe {
        Fe::ZERO.sub(self)
    }
    fn pow(self, e: &[u64; 4]) -> Fe {
        let mut r = Fe::ONE;
        for bit in (0..256).rev() {
            r = r.square();
            if e[bit / 64] >> (bit % 64) & 1 != 0 {
                r = r.mul(self);
            }
        }
        r
    }
    fn invert(self) -> Fe {
        self.pow(&sub4(&P, &[2, 0, 0, 0]).0)
    }
    /// The one number below p.
    fn reduced(self) -> [u64; 4] {
        let mut r = self.0;
        loop {
            let (less, borrow) = sub4(&r, &P);
            if borrow {
                return r;
            }
            r = less;
        }
    }
    fn same(self, o: Fe) -> bool {
        self.reduced() == o.reduced()
    }
    fn odd(self) -> bool {
        self.reduced()[0] & 1 != 0
    }
}

/// `v` shifted right by `n` bits (1 to 63).
fn shr(v: &[u64; 4], n: u32) -> [u64; 4] {
    core::array::from_fn(|i| v[i] >> n | v.get(i + 1).map_or(0, |h| h << (64 - n)))
}

/// A point on the curve in extended coordinates.
#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

struct Curve {
    d: Fe,
    base: Point,
}

impl Curve {
    fn new() -> Curve {
        let d = Fe::small(121_665).neg().mul(Fe::small(121_666).invert());
        let y = Fe::small(4).mul(Fe::small(5).invert());
        let base = point(d, &to_le(&y.reduced())).expect("the base point");
        Curve { d, base }
    }

    fn add(&self, p: &Point, q: &Point) -> Point {
        let a = p.y.sub(p.x).mul(q.y.sub(q.x));
        let b = p.y.add(p.x).mul(q.y.add(q.x));
        let c = p.t.mul(q.t).mul(self.d.add(self.d));
        let d = p.z.mul(q.z.add(q.z));
        let (e, f, g, h) = (b.sub(a), d.sub(c), d.add(c), b.add(a));
        Point {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn mul(&self, n: &[u64; 4], p: &Point) -> Point {
        let mut r = Point {
            x: Fe::ZERO,
            y: Fe::ONE,
            z: Fe::ONE,
            t: Fe::ZERO,
        };
        for bit in (0..256).rev() {
            r = self.add(&r, &r);
            if n[bit / 64] >> (bit % 64) & 1 != 0 {
                r = self.add(&r, p);
            }
        }
        r
    }
}

fn encode(p: &Point) -> [u8; 32] {
    let z = p.z.invert();
    let mut out = to_le(&p.y.mul(z).reduced());
    out[31] |= (p.x.mul(z).odd() as u8) << 7;
    out
}

/// The point `b` encodes, if it does.
fn point(d: Fe, b: &[u8; 32]) -> Option<Point> {
    let odd = b[31] >> 7 != 0;
    let mut y = from_le(b);
    y[3] &= !(1 << 63);
    if sub4(&y, &P).1.eq(&false) {
        return None;
    }
    let y = Fe(y);
    // x^2 = (y^2 - 1) / (d y^2 + 1) = u / v
    let yy = y.square();
    let (u, v) = (yy.sub(Fe::ONE), yy.mul(d).add(Fe::ONE));
    let v3 = v.square().mul(v);
    let e = shr(&sub4(&P, &[5, 0, 0, 0]).0, 3);
    let mut x = u.mul(v3).mul(u.mul(v3.square()).mul(v).pow(&e));
    let check = v.mul(x.square());
    if !check.same(u) {
        if !check.same(u.neg()) {
            return None;
        }
        let quarter = shr(&sub4(&P, &[1, 0, 0, 0]).0, 2);
        x = x.mul(Fe::small(2).pow(&quarter));
    }
    if x.same(Fe::ZERO) && odd {
        return None;
    }
    if x.odd() != odd {
        x = x.neg();
    }
    Some(Point {
        x,
        y,
        z: Fe::ONE,
        t: x.mul(y),
    })
}

/// The secret scalar and the prefix of a secret key.
fn expand(secret: &[u8; 32]) -> ([u64; 4], [u8; 32]) {
    let h = sha512(secret);
    let mut a: [u8; 32] = h[..32].try_into().unwrap();
    a[0] &= 248;
    a[31] = a[31] & 127 | 64;
    (from_le(&a), h[32..].try_into().unwrap())
}

/// The public key of `secret` (any 32 random bytes).
pub fn public(secret: &[u8; 32]) -> [u8; 32] {
    let c = Curve::new();
    encode(&c.mul(&expand(secret).0, &c.base))
}

pub fn sign(secret: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let c = Curve::new();
    let (a, prefix) = expand(secret);
    let key = encode(&c.mul(&a, &c.base));
    let r = hash_mod_l(&[&prefix, message]);
    let big_r = encode(&c.mul(&r, &c.base));
    let k = hash_mod_l(&[&big_r, &key, message]);
    // s = r + k a (mod L)
    let mut wide = mul4(&k, &a);
    let mut carry = false;
    for (i, w) in wide.iter_mut().enumerate() {
        let add = r.get(i).copied().unwrap_or(0);
        let (s, c1) = w.overflowing_add(add);
        let (s, c2) = s.overflowing_add(carry as u64);
        (*w, carry) = (s, c1 | c2);
    }
    let mut out = [0; 64];
    out[..32].copy_from_slice(&big_r);
    out[32..].copy_from_slice(&to_le(&mod_l(&wide)));
    out
}

pub fn verify(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let c = Curve::new();
    let Some(a) = point(c.d, key) else {
        return false;
    };
    let r: [u8; 32] = signature[..32].try_into().unwrap();
    let s = from_le(&signature[32..]);
    if !sub4(&s, &L).1 {
        return false;
    }
    let k = hash_mod_l(&[&r, key, message]);
    // s B = R + k A, so R = s B - k A.
    let minus_a = Point {
        x: a.x.neg(),
        t: a.t.neg(),
        ..a
    };
    encode(&c.add(&c.mul(&s, &c.base), &c.mul(&k, &minus_a))) == r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        core::array::from_fn(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
    }

    /// Made with OpenSSL.
    #[test]
    fn as_openssl_does() {
        let secret = hex(SECRET);
        assert_eq!(public(&secret), hex(PUBLIC));
        let sig = hex(SIGNATURE);
        assert_eq!(sign(&secret, MESSAGE), sig);
        assert!(verify(&hex(PUBLIC), MESSAGE, &sig));
    }

    #[test]
    fn refuses_changes() {
        for n in 0..8u8 {
            let secret = [n * 31; 32];
            let key = public(&secret);
            let mut m = vec![n; n as usize * 50 + 1];
            let mut sig = sign(&secret, &m);
            assert!(verify(&key, &m, &sig));
            m[0] ^= 1;
            assert!(!verify(&key, &m, &sig));
            m[0] ^= 1;
            sig[n as usize * 8] ^= 4;
            assert!(!verify(&key, &m, &sig));
            sig[n as usize * 8] ^= 4;
            assert!(!verify(&public(&[99; 32]), &m, &sig));
            // The same s, plus L.
            let s = add4(&from_le(&sig[32..]), &L).0;
            sig[32..].copy_from_slice(&to_le(&s));
            assert!(!verify(&key, &m, &sig));
        }
    }

    const MESSAGE: &[u8] = b"segos-update 1\n";
    const SECRET: &str = "ccf9ea36d34608f9b2d1b3f86252da6e132612d3f8bac1603d26e16a747260b4";
    const PUBLIC: &str = "09b5f2ac25b80955b252d4ce954e67b753b788d26050b84c8b8ab4bcd278332e";
    const SIGNATURE: &str = "76fb737b5692fb1cde334681e7eca7b35bbab2d35696cf54e89fb624ea99726c90794c8abeaba06ff9aa58aaa2baadfe6eaa18aab314934863203e2aaf85e203";
}
