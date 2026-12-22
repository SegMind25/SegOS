//! SHA-512, and the password hash glibc's crypt(3) makes with it
//! (`$6$salt$...`), as /etc/shadow holds it on Linux.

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

pub fn sha512(data: &[u8]) -> [u8; 64] {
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
    let mut tail = data.chunks_exact(128);
    for b in &mut tail {
        block(&mut h, b);
    }
    let mut last = tail.remainder().to_vec();
    last.push(0x80);
    let full = if last.len() <= 112 { 128 } else { 256 };
    last.resize(full - 16, 0);
    last.extend_from_slice(&(data.len() as u128 * 8).to_be_bytes());
    for b in last.chunks_exact(128) {
        block(&mut h, b);
    }
    let mut out = [0u8; 64];
    for (o, x) in out.chunks_exact_mut(8).zip(h) {
        o.copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The digits of crypt's base 64.
pub const DIGITS: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

const ROUNDS: u32 = 5000;

/// crypt(3) of `password` with a `$6$[rounds=N$]salt[$...]` setting, or
/// None when it asks for another method.
pub fn crypt(password: &[u8], setting: &str) -> Option<String> {
    let mut rest = setting.strip_prefix("$6$")?;
    let mut rounds = ROUNDS;
    let mut prefix = String::from("$6$");
    if let Some(r) = rest.strip_prefix("rounds=") {
        let (n, after) = r.split_once('$')?;
        rounds = n.parse::<u64>().ok()?.clamp(1000, 999_999_999) as u32;
        prefix = format!("$6$rounds={rounds}$");
        rest = after;
    }
    let salt = rest.split('$').next()?.as_bytes();
    let salt = &salt[..salt.len().min(16)];
    let n = password.len();
    // `len` bytes of `d`, repeated.
    let stretch =
        |d: &[u8; 64], len: usize| -> Vec<u8> { d.iter().copied().cycle().take(len).collect() };

    let b = sha512(&[password, salt, password].concat());
    let mut a = [password, salt].concat();
    a.extend(stretch(&b, n));
    let mut bits = n;
    while bits > 0 {
        a.extend_from_slice(if bits & 1 != 0 { &b } else { password });
        bits >>= 1;
    }
    let mut c = sha512(&a);
    let p = stretch(&sha512(&password.repeat(n)), n);
    let s = stretch(&sha512(&salt.repeat(16 + c[0] as usize)), salt.len());
    for i in 0..rounds {
        let mut m = Vec::with_capacity(256);
        m.extend_from_slice(if i & 1 != 0 { &p } else { &c });
        if i % 3 != 0 {
            m.extend_from_slice(&s);
        }
        if i % 7 != 0 {
            m.extend_from_slice(&p);
        }
        m.extend_from_slice(if i & 1 != 0 { &c } else { &p });
        c = sha512(&m);
    }
    let mut out = prefix;
    out.push_str(std::str::from_utf8(salt).ok()?);
    out.push('$');
    let mut put = |mut v: u32, digits: usize| {
        for _ in 0..digits {
            out.push(DIGITS[(v & 63) as usize] as char);
            v >>= 6;
        }
    };
    // Three bytes at a time, in the order the reference code picks them:
    // each triple is the one before moved on by (22, 22, 22) places in a
    // rotating order.
    let (mut x, mut y, mut z) = (0usize, 21usize, 42usize);
    for _ in 0..21 {
        put((c[x] as u32) << 16 | (c[y] as u32) << 8 | c[z] as u32, 4);
        (x, y, z) = (y + 1, z + 1, x + 1);
    }
    put(c[63] as u32, 2);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest() {
        let hex = |d: [u8; 64]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert!(hex(sha512(b"abc")).starts_with("ddaf35a193617abacc417349ae204131"));
        assert!(hex(sha512(b"")).starts_with("cf83e1357eefb8bdf1542850d66d8007"));
        // Around the padding's edges: against each other's block counts.
        for n in [111, 112, 127, 128, 129, 240] {
            assert_ne!(sha512(&vec![0; n]), sha512(&vec![0; n + 1]));
        }
    }

    /// The test vectors of the SHA-crypt specification.
    #[test]
    fn vectors() {
        for (setting, password, want) in [
            (
                "$6$saltstring",
                "Hello world!",
                "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1",
            ),
            (
                "$6$rounds=10000$saltstringsaltstring",
                "Hello world!",
                "$6$rounds=10000$saltstringsaltst$OW1/O6BYHV6BcXZu8QVeXbDWra3Oeqh0sbHbbMCVNSnCM/UrjmM0Dp8vOuZeHBy/YTBmSK6H9qs/y3RnOaw5v.",
            ),
            (
                "$6$rounds=1400$anotherlongsaltstring",
                "a very much longer text to encrypt.  This one even stretches over morethan one line.",
                "$6$rounds=1400$anotherlongsalts$POfYwTEok97VWcjxIiSOjiykti.o/pQs.wPvMxQ6Fm7I6IoYN3CmLs66x9t0oSwbtEW7o7UmJEiDwGqd8p4ur1",
            ),
            (
                "$6$rounds=10$roundstoolow",
                "the minimum number is still observed",
                "$6$rounds=1000$roundstoolow$kUMsbe306n21p9R.FRkW3IGn.S9NPN0x50YhH1xhLsPuWGsUSklZt58jaTfF4ZEQpyUNGc0dqbpBYYBaHHrsX.",
            ),
        ] {
            assert_eq!(crypt(password.as_bytes(), setting).unwrap(), want);
        }
        assert_eq!(crypt(b"x", "$y$j9T$abc"), None);
    }
}
