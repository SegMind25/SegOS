//! The password hash glibc's crypt(3) makes with SHA-512
//! (`$6$salt$...`), as /etc/shadow holds it on Linux.

pub use segsign::sha512::sha512;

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
