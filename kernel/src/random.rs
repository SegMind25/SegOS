//! Random bytes for `getrandom`, `/dev/urandom`, `AT_RANDOM` and the
//! network's numbers.
//!
//! They come from ChaCha20 (RFC 8439) with a secret key. Every request
//! replaces the key with some of the cipher's own output, so that who
//! reads the memory later cannot tell what was given out before. Into the
//! key goes, once a second while somebody asks, whatever is hard to guess:
//! the CPU's own random numbers (RDSEED, RDRAND), the moments of
//! interrupts, and what programs write to `/dev/urandom`. None of them is
//! trusted alone: one that lies takes nothing away from the others.
//!
//! On a CPU without random numbers the first request measures for a moment
//! how long the same small work takes, which is never quite the same.

use crate::hal::x86;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicU64, Ordering};

type Key = [u32; 8];

struct State {
    key: Key,
    /// When something new last went into the key, on the boot clock; 0:
    /// never.
    fresh: u64,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    key: [0; 8],
    fresh: 0,
});

/// The moments of interrupts, since the key last took them.
static MOMENTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// One block of ChaCha20: 20 rounds over the constants, the key, and the
/// counter with its nonce.
fn block(key: &Key, counter: [u32; 4]) -> [u32; 16] {
    let mut s = [0u32; 16];
    // "expand 32-byte k"
    s[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
    s[4..12].copy_from_slice(key);
    s[12..].copy_from_slice(&counter);
    let start = s;
    let mut quarter = |a: usize, b: usize, c: usize, d: usize| {
        for (left, right) in [(16, 12), (8, 7)] {
            s[a] = s[a].wrapping_add(s[b]);
            s[d] = (s[d] ^ s[a]).rotate_left(left);
            s[c] = s[c].wrapping_add(s[d]);
            s[b] = (s[b] ^ s[c]).rotate_left(right);
        }
    };
    for _ in 0..10 {
        for i in 0..4 {
            quarter(i, 4 + i, 8 + i, 12 + i);
        }
        for i in 0..4 {
            quarter(i, 4 + (i + 1) % 4, 8 + (i + 2) % 4, 12 + (i + 3) % 4);
        }
    }
    for (s, start) in s.iter_mut().zip(start) {
        *s = s.wrapping_add(start);
    }
    s
}

/// The two halves of a block: a key, and something to give out.
fn halves(b: &[u32; 16]) -> (Key, Key) {
    (
        core::array::from_fn(|i| b[i]),
        core::array::from_fn(|i| b[8 + i]),
    )
}

/// Mixes `input` into `key`. Who knows the one but not the other knows
/// nothing of what comes out.
fn absorb(key: &mut Key, input: [u64; 4]) {
    for (i, v) in input.iter().enumerate() {
        key[2 * i] ^= *v as u32;
        key[2 * i + 1] ^= (*v >> 32) as u32;
    }
    *key = halves(&block(key, [0; 4])).0;
}

/// Gives the key what is hard to guess now.
fn refresh(s: &mut State) {
    let own = [(); 4].map(|()| x86::rdseed().or_else(x86::rdrand));
    absorb(&mut s.key, own.map(|v| v.unwrap_or_else(x86::rdtsc)));
    absorb(
        &mut s.key,
        core::array::from_fn(|i| MOMENTS[i].swap(0, Ordering::Relaxed)),
    );
    if s.fresh == 0 && own.contains(&None) {
        for _ in 0..256 {
            // (`absorb` is the small work.)
            absorb(&mut s.key, [(); 4].map(|()| x86::rdtsc()));
        }
    }
    s.fresh = crate::time::boot_ns().max(1);
}

/// An interrupt came, in whatever was at `rip`.
pub fn interrupt(rip: u64) {
    let now = x86::rdtsc();
    // (If two CPUs do this at once, one of them is lost: no harm.)
    let m = &MOMENTS[now as usize >> 4 & 3];
    let old = m.load(Ordering::Relaxed);
    m.store(
        (old.rotate_left(13) ^ now).wrapping_add(rip),
        Ordering::Relaxed,
    );
}

/// What a program wrote to `/dev/urandom`.
pub fn stir(data: &[u8]) {
    for part in data.chunks(32) {
        // (Taken each time: much data must not keep others waiting.)
        let mut s = STATE.lock();
        let mut b = [0u8; 32];
        b[..part.len()].copy_from_slice(part);
        let (words, _) = b.as_chunks::<8>();
        absorb(
            &mut s.key,
            core::array::from_fn(|i| u64::from_le_bytes(words[i])),
        );
    }
}

pub fn fill(buf: &mut [u8]) {
    let mine = {
        let mut s = STATE.lock();
        if s.fresh == 0 || crate::time::boot_ns().saturating_sub(s.fresh) > crate::time::NS_PER_SEC
        {
            refresh(&mut s);
        }
        let (next, mine) = halves(&block(&s.key, [0; 4]));
        s.key = next;
        mine
    };
    if buf.len() <= 32 {
        for (b, v) in buf.chunks_mut(4).zip(mine) {
            b.copy_from_slice(&v.to_le_bytes()[..b.len()]);
        }
        return;
    }
    // A key of this request's own, with nobody kept waiting.
    for (n, part) in buf.chunks_mut(64).enumerate() {
        let n = n as u64;
        let words = block(&mine, [n as u32, (n >> 32) as u32, 0, 0]);
        for (b, v) in part.chunks_mut(4).zip(words) {
            b.copy_from_slice(&v.to_le_bytes()[..b.len()]);
        }
    }
}

#[cfg(feature = "ktest")]
pub fn self_test() {
    // RFC 8439, 2.3.2.
    let key = core::array::from_fn(|i| 0x0302_0100 + 0x0404_0404 * i as u32);
    assert_eq!(
        block(&key, [1, 0x0900_0000, 0x4a00_0000, 0]),
        [
            0xe4e7_f110,
            0x1559_3bd1,
            0x1fdd_0f50,
            0xc471_20a3,
            0xc7f4_d1c7,
            0x0368_c033,
            0x9aaa_2204,
            0x4e6c_d4c3,
            0x4664_82d2,
            0x09aa_9f07,
            0x05d7_c214,
            0xa202_8bd9,
            0xd19c_12b5,
            0xb94e_16de,
            0xe883_d0cb,
            0x4e3c_50a2,
        ]
    );
    // Every byte of every length is filled, and never the same twice.
    for n in [1, 31, 32, 33, 64, 65, 200] {
        let mut any = [0u8; 200];
        let (mut a, mut b) = ([0u8; 200], [0u8; 200]);
        for _ in 0..40 {
            fill(&mut a[..n]);
            any.iter_mut().zip(a).for_each(|(o, a)| *o |= a);
        }
        assert!(any[..n].iter().all(|&b| b != 0) && any[n..].iter().all(|&b| b == 0));
        fill(&mut b[..n]);
        assert!(n < 31 || a[..n] != b[..n]);
    }
    // What goes into the key changes what comes out, and how often a bit
    // is set is about half.
    let (mut k, mut l) = (key, key);
    absorb(&mut k, [1, 0, 0, 0]);
    absorb(&mut l, [2, 0, 0, 0]);
    assert!(k != l && k != key);
    stir(b"something that is longer than one part of it");
    let mut many = alloc::vec![0u8; 100_000];
    fill(&mut many);
    let ones: u32 = many.iter().map(|b| b.count_ones()).sum();
    assert!((396_000..404_000).contains(&ones), "{ones} of 800000");
}
