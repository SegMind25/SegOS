//! The ciphers against the examples that the standards print.

use wifi::crypto::*;

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let digits: Vec<u8> = s.bytes().filter(|b| *b != b' ').collect();
    let byte = |d: &[u8]| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap();
    let all: Vec<u8> = digits.chunks(2).map(byte).collect();
    all.try_into().unwrap()
}

/// FIPS 180, RFC 2202.
#[test]
fn hashes() {
    let abc = hex("a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(sha1(&[b"a", b"bc"]), abc);
    let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    assert_eq!(
        sha1(&[long]),
        hex("84983e441c3bd26ebaae4aa1f95129e5e54670f1")
    );
    let mac = hmac_sha1(b"Jefe", &[b"what do ya want ", b"for nothing?"]);
    assert_eq!(mac, hex("effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"));
    let mac = hmac_sha1(
        &[0xaa; 80],
        &[b"Test Using Larger Than Block-Size Key - Hash Key First"],
    );
    assert_eq!(mac, hex("aa4ae5e15272d00e95705637ce8a3b55ed402112"));
}

/// IEEE 802.11, annex M.4: keys from passwords.
#[test]
fn passwords() {
    let k = password_key(b"password", b"IEEE");
    assert_eq!(
        k,
        hex("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e")
    );
    let k = password_key(b"ThisIsAPassword", b"ThisIsASSID");
    assert_eq!(
        k,
        hex("0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af")
    );
}

/// FIPS 197, RFC 3394.
#[test]
fn aes() {
    let key = hex("000102030405060708090a0b0c0d0e0f");
    let plain = hex("00112233445566778899aabbccddeeff");
    let mut b = plain;
    Aes::new(&key).encrypt(&mut b);
    assert_eq!(b, hex("69c4e0d86a7b0430d8cdb78070b4c55a"));
    Aes::new(&key).decrypt(&mut b);
    assert_eq!(b, plain);
    let mut wrapped: [u8; 24] = hex("1fa68b0a8112b447 aef34bd8fb5a7b82 9d3e862371d2cfe5");
    assert_eq!(unwrap(&key, &wrapped).unwrap(), plain);
    wrapped[9] ^= 1;
    assert_eq!(unwrap(&key, &wrapped), None);
}

/// IEEE 802.11, annex M.6.4.
#[test]
fn ccmp() {
    let key = hex("c97c1f67ce371185514a8a19f2bdd52f");
    let header: [u8; 24] = hex("0848c32c0fd2e128a57c5030f1844408abaea5b8fcba8033");
    let data: [u8; 20] = hex("f8ba1a55d02f85ae967bb62fb6cda8eb7e78a050");
    let f = ccmp_seal(&key, 0, 0xb503_9776_e70c, &header, &data);
    let want: [u8; 36] =
        hex("0ce70020769703b5 f3d0a2fe9a3dbf2342a643e43246e80c3c04d019 7845ce0b16f97623");
    assert_eq!(f[24..], want);
    assert_eq!(ccmp_number(&f[24..]), Some((0, 0xb503_9776_e70c)));
    assert_eq!(ccmp_open(&key, &header, &f[24..]).unwrap(), data);
    let mut bad = f.clone();
    bad[40] ^= 1;
    assert_eq!(ccmp_open(&key, &header, &bad[24..]), None);
}
