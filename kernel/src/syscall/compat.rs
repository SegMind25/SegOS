//! 32-bit Linux programs' system calls: i386's numbers, five or six
//! arguments of 32 bits, and structures whose `long`s and pointers have
//! 32 bits too.
//!
//! Most calls are the 64-bit ones under another number ([`same`]). For
//! the others, what an argument points to is written once more in 64-bit
//! shape to pages of the program's that it cannot see (above 4 GiB), the
//! 64-bit call is made on that, and what comes back is put into the
//! program's own structure. The newer calls with 64-bit times ("time64")
//! have 64-bit shape already.

use super::{Ctx, dispatch as native};
use crate::abi::{Errno, KResult, Stat};
use crate::hal::gdt::{TLS_COUNT, TLS_FIRST};
use crate::hal::idt::TrapFrame;
use crate::mm::vm::AddressSpace;
use crate::proc::UserThread;
use crate::proc::signal32::info32;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

pub const EXECVE: u64 = 11;
const SIGRETURN: u64 = 119;
const RT_SIGRETURN: u64 = 173;

pub fn is_sigreturn(nr: u64) -> bool {
    matches!(nr, SIGRETURN | RT_SIGRETURN)
}

/// Bytes of 64-bit structures one call can need.
const SCRATCH: u64 = 256 << 10;
const IOV_MAX: u64 = 1024;
/// Longest control data of a message.
const CONTROL_MAX: u64 = 32 << 10;

/// The call in progress.
struct Call<'a> {
    ctx: &'a Ctx,
    frame: &'a mut TrapFrame,
    /// The scratch pages, and how much of them is taken.
    at: u64,
    taken: u64,
}

/// The number of the 64-bit call that takes the same arguments.
fn same(nr: u64) -> Option<u64> {
    Some(match nr {
        1 => 60,
        2 => 57,
        3 => 0,
        4 => 1,
        5 => 2,
        6 => 3,
        8 => 85,
        9 => 86,
        10 => 87,
        12 => 80,
        14 => 133,
        15 => 90,
        20 => 39,
        21 => 165,
        27 => 37,
        29 => 34,
        33 => 21,
        36 => 162,
        37 => 62,
        38 => 82,
        39 => 83,
        40 => 84,
        41 => 32,
        42 => 22,
        45 => 12,
        52 => 166,
        57 => 109,
        60 => 95,
        61 => 161,
        63 => 33,
        64 => 110,
        65 => 111,
        66 => 112,
        74 => 170,
        83 => 88,
        85 => 89,
        88 => 169,
        91 => 11,
        94 => 91,
        96 => 140,
        97 => 141,
        103 => 103,
        118 => 74,
        121 => 171,
        122 => 63,
        125 => 10,
        132 => 121,
        133 => 81,
        143 => 73,
        144 => 26,
        147 => 124,
        148 => 75,
        150..=153 => nr - 1,
        154..=157 => nr - 12,
        158 => 24,
        159 => 146,
        160 => 147,
        163 => 25,
        168 => 7,
        // (Masks are 64 bits in both.)
        175 => 14,
        176 => 127,
        179 => 130,
        183 => 79,
        184 => 125,
        185 => 126,
        190 => 58,
        // The ids with 32 bits, and those with 16: what is read back of
        // them is cut by the caller.
        198 => 94,
        199 | 24 => 102,
        200 | 47 => 104,
        201 | 49 => 107,
        202 | 50 => 108,
        203 | 70 => 113,
        204 | 71 => 114,
        205 => 115,
        206 => 116,
        207 => 93,
        208 => 117,
        209 => 118,
        210 => 119,
        211 => 120,
        212 => 92,
        213 | 23 => 105,
        214 | 46 => 106,
        215 => 122,
        216 => 123,
        16 => 94,
        95 => 93,
        182 => 92,
        217 => 155,
        218 => 27,
        219 => 28,
        220 => 217,
        224 => 186,
        226..=237 => nr - 38,

        238 => 200,
        239 => 40,
        241 => 203,
        242 => 204,
        252 => 231,
        254 => 213,
        255 => 233,
        256 => 232,
        258 => 218,
        262 => 225,
        263 => 226,
        270 => 234,
        272 => 221,
        274 => 237,
        275 => 239,
        276 => 238,
        289 => 251,
        290 => 252,
        291 => 253,
        292 => 254,
        293 => 255,
        295 => 257,
        296 => 258,
        297 => 259,
        298 => 260,
        301 => 263,
        302 => 264,
        303 => 265,
        304 => 266,
        305 => 267,
        306 => 268,
        307 => 269,
        310 => 272,
        313 => 275,
        315 => 276,
        318 => 309,
        319 => 281,
        321 => 282,
        322 => 283,
        323 => 284,
        327 => 289,
        328 => 290,
        329 => 291,
        330 => 292,
        331 => 293,
        332 => 294,
        338 => 300,
        340 => 302,
        344 => 162,
        346 => 308,
        351 => 314,
        352 => 315,
        353 => 316,
        355 => 318,
        356 => 319,
        359 => 41,
        360 => 53,
        361 => 49,
        362 => 42,
        363 => 50,
        364 => 288,
        367 => 51,
        368 => 52,
        369 => 44,
        371 => 45,
        373 => 48,
        375 => 324,
        377 => 326,
        383 => 332,
        393 => 64,
        395 => 29,
        397 => 30,
        398 => 67,
        399 => 68,
        // 64-bit times.
        403 => 228,
        406 => 229,
        408 => 224,
        410 => 287,
        423 => 148,
        // The same numbers everywhere.
        424..=427 | 434..=437 | 439 | 441 | 442 | 444..=446 | 449 | 452 => nr,
        _ => return None,
    })
}

/// Cuts what a thread and its memory no longer need: its scratch pages.
pub fn free_scratch(u: &UserThread, mm: &AddressSpace) {
    let at = u.scratch32.swap(0, Ordering::Relaxed);
    if at != 0 {
        let _ = mm.unmap(at, SCRATCH);
    }
}

/// `struct user_desc`: puts the descriptor it describes in `tls`, by the
/// number it gives or (-1) the first free one, which is written back.
pub fn set_descriptor(mm: &AddressSpace, at: u64, tls: &mut [u64; TLS_COUNT]) -> KResult<()> {
    let [entry, base, limit, bits]: [u32; 4] = [
        mm.read(at)?,
        mm.read(at + 4)?,
        mm.read(at + 8)?,
        mm.read(at + 12)?,
    ];
    let i = if entry == u32::MAX {
        let free = tls.iter().position(|&d| d == 0).ok_or(Errno::ESRCH)?;
        mm.write(at, &((TLS_FIRST + free) as u32))?;
        free
    } else {
        (entry as usize)
            .checked_sub(TLS_FIRST)
            .filter(|&i| i < TLS_COUNT)
            .ok_or(Errno::EINVAL)?
    };
    let bit = |n: u32| (bits >> n & 1) as u64;
    // What says "none": no base, no limit, read-only, not present.
    if base == 0 && limit == 0 && (bits & 0x7e == 0x28 || bits == 0) {
        tls[i] = 0;
        return Ok(());
    }
    // Data for ring 3, and with 32 bits or 16.
    if bits >> 1 & 3 > 1 {
        return Err(Errno::EINVAL);
    }
    let (base, limit) = (base as u64, limit as u64);
    // Accessed, writable, expand down; data; DPL 3; present.
    let kind = 1 | (1 - bit(3)) << 1 | (bit(1) << 2) | 1 << 4 | 3 << 5 | (1 - bit(5)) << 7;
    let size = bit(6) | bit(0) << 2 | bit(4) << 3;
    tls[i] = limit & 0xffff
        | (base & 0xff_ffff) << 16
        | kind << 40
        | (limit >> 16 & 0xf) << 48
        | size << 52
        | (base >> 24) << 56;
    Ok(())
}

pub fn dispatch(ctx: &Ctx, frame: &mut TrapFrame, nr: u64, a: [u64; 6]) -> KResult<u64> {
    if let Some(to) = same(nr) {
        return native(ctx, frame, to, a);
    }
    let mut c = Call {
        ctx,
        frame,
        at: 0,
        taken: 0,
    };
    c.special(nr, a)
}

fn signed(v: u64) -> u64 {
    v as u32 as i32 as i64 as u64
}

/// A 64-bit number in two registers.
fn wide(low: u64, high: u64) -> u64 {
    low | high << 32
}

impl Call<'_> {
    fn mm(&self) -> &AddressSpace {
        self.ctx.mm()
    }

    fn run(&mut self, nr: u64, a: &[u64]) -> KResult<u64> {
        let mut all = [0; 6];
        all[..a.len()].copy_from_slice(a);
        native(self.ctx, self.frame, nr, all)
    }

    /// `len` bytes in the scratch pages (not cleared).
    fn room(&mut self, len: u64) -> KResult<u64> {
        let u = self.ctx.thread();
        if self.at == 0 {
            self.at = u.scratch32.load(Ordering::Relaxed);
        }
        if self.at == 0 {
            self.at = self.mm().map_hidden(SCRATCH)?;
            u.scratch32.store(self.at, Ordering::Relaxed);
        }
        let len = len.next_multiple_of(16);
        if self.taken + len > SCRATCH {
            return Err(Errno::EINVAL);
        }
        self.taken += len;
        Ok(self.at + self.taken - len)
    }

    fn put(&mut self, b: &[u8]) -> KResult<u64> {
        let at = self.room(b.len() as u64)?;
        self.mm().copy_to(at, b)?;
        Ok(at)
    }

    fn put_words(&mut self, w: &[u64]) -> KResult<u64> {
        let b: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.put(&b)
    }

    fn words32(&self, at: u64, n: usize) -> KResult<Vec<u32>> {
        let mut b = vec![0u8; n * 4];
        self.mm().copy_from(at, &mut b)?;
        let word = |c: &[u8]| u32::from_le_bytes(c.try_into().unwrap());
        Ok(b.chunks_exact(4).map(word).collect())
    }

    fn words64(&self, at: u64, n: usize) -> KResult<Vec<u64>> {
        let mut b = vec![0u8; n * 8];
        self.mm().copy_from(at, &mut b)?;
        let word = |c: &[u8]| u64::from_le_bytes(c.try_into().unwrap());
        Ok(b.chunks_exact(8).map(word).collect())
    }

    fn write32(&self, at: u64, w: &[u32]) -> KResult<()> {
        let b: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.mm().copy_to(at, &b)
    }

    /// An array of `n` longs (a timespec, a timeval, an itimerval ...),
    /// made 64-bit; 0 stays 0.
    fn longs(&mut self, at: u64, n: usize) -> KResult<u64> {
        if at == 0 {
            return Ok(0);
        }
        let w = self.words32(at, n)?;
        let w: Vec<u64> = w.iter().map(|&w| w as i32 as i64 as u64).collect();
        self.put_words(&w)
    }

    /// Runs a call whose argument `i` is where it puts `n` longs.
    fn longs_out(&mut self, nr: u64, mut a: [u64; 6], i: usize, n: usize) -> KResult<u64> {
        let to = a[i];
        if to != 0 {
            a[i] = self.room(n as u64 * 8)?;
        }
        let r = self.run(nr, &a)?;
        self.back(a[i], to, n)?;
        Ok(r)
    }

    /// `n` longs from the scratch pages to the program.
    fn back(&self, from: u64, to: u64, n: usize) -> KResult<()> {
        if to == 0 {
            return Ok(());
        }
        let w: Vec<u32> = self.words64(from, n)?.iter().map(|&w| w as u32).collect();
        self.write32(to, &w)
    }

    /// `n` 64-bit `timespec`s of a 32-bit program: the upper half of the
    /// nanoseconds is padding there.
    fn time64(&mut self, at: u64, n: usize) -> KResult<u64> {
        if at == 0 {
            return Ok(0);
        }
        let mut w = self.words64(at, n * 2)?;
        w.iter_mut()
            .skip(1)
            .step_by(2)
            .for_each(|w| *w = signed(*w));
        self.put_words(&w)
    }

    fn iovec(&mut self, at: u64, n: u64) -> KResult<u64> {
        if n > IOV_MAX {
            return Err(Errno::EINVAL);
        }
        let w = self.words32(at, n as usize * 2)?;
        let w: Vec<u64> = w.iter().map(|&w| w as u64).collect();
        self.put_words(&w)
    }

    /// A `siginfo` that a call put in the scratch pages, to the program.
    fn info(&self, from: u64, to: u64) -> KResult<()> {
        let mut b = [0u8; 128];
        self.mm().copy_from(from, &mut b)?;
        self.mm().copy_to(to, &info32(&b))
    }

    fn special(&mut self, nr: u64, a: [u64; 6]) -> KResult<u64> {
        const O_CREAT_WRONLY_TRUNC: u64 = 0o1101;
        let [a0, a1, a2, a3, a4, a5] = a;
        match nr {
            7 => self.run(61, &[a0, a1, a2, 0]),
            8 => self.run(2, &[a0, O_CREAT_WRONLY_TRUNC, a1]),
            EXECVE => self.run(59, &a),
            13 => {
                let now = self.run(201, &[0])?;
                if a0 != 0 {
                    self.write32(a0, &[now as u32])?;
                }
                Ok(now)
            }
            19 => self.run(8, &[a0, signed(a1), a2]),
            30 => {
                let at = self.longs(a1, 2)?;
                self.run(132, &[a0, at])
            }
            34 => Ok(0), // nice
            43 => self.longs_out(100, a, 0, 4),
            54 => self.run(16, &a),
            55 | 221 => self.fcntl(a),
            67 => self.sigaction(a, true),
            72 => {
                let mask = self.put_words(&[a2])?;
                self.run(130, &[mask, 8])
            }
            73 => {
                let at = self.room(8)?;
                self.run(127, &[at, 8])?;
                self.back(at, a0, 1)?;
                Ok(0)
            }
            75 | 76 | 191 => self.rlimit(nr, a),
            77 => self.longs_out(98, a, 1, 18),
            78 => {
                let to = a0;
                let at = if to != 0 { self.room(16)? } else { 0 };
                self.run(96, &[at, a1])?;
                self.back(at, to, 2)?;
                Ok(0)
            }
            82 => {
                let w = self.words32(a0, 5)?;
                self.special(
                    142,
                    [0, 1, 2, 3, 4, 5].map(|i| *w.get(i).unwrap_or(&0) as u64),
                )
            }
            90 => {
                let w: Vec<u64> = self.words32(a0, 6)?.iter().map(|&w| w as u64).collect();
                self.run(9, &w)
            }
            92 => self.run(76, &[a0, signed(a1)]),
            93 => self.run(77, &[a0, signed(a1)]),
            99 => self.statfs(137, a0, a1, false),
            100 => self.statfs(138, a0, a1, false),
            268 => self.statfs(137, a0, a2, true),
            269 => self.statfs(138, a0, a2, true),
            102 => self.socketcall(a0, a1),
            104 => {
                let new = self.longs(a1, 4)?;
                self.longs_out(38, [a0, new, a2, 0, 0, 0], 2, 4)
            }
            105 => self.longs_out(36, a, 1, 4),
            106 => self.stat([4, a0, 0, 0], a1, false),
            107 => self.stat([6, a0, 0, 0], a1, false),
            108 => self.stat([5, a0, 0, 0], a1, false),
            195 => self.stat([4, a0, 0, 0], a1, true),
            196 => self.stat([6, a0, 0, 0], a1, true),
            197 => self.stat([5, a0, 0, 0], a1, true),
            300 => self.stat([262, a0, a1, a3], a2, true),
            114 => self.longs_out(61, a, 3, 18),
            116 => self.sysinfo(a0),
            117 => self.ipc(a),
            SIGRETURN | RT_SIGRETURN => {
                let u = self.ctx.thread();
                crate::proc::signal::sigreturn32(u, self.frame, nr == RT_SIGRETURN)
            }
            120 => self.run(56, &[a0, a1, a2, a4, a3]),
            126 => {
                // sigprocmask with a mask of 32 signals.
                let new = if a1 != 0 {
                    let low = self.words32(a1, 1)?[0];
                    self.put_words(&[low as u64])?
                } else {
                    0
                };
                let old = self.room(8)?;
                self.run(14, &[a0, new, old, 8])?;
                self.back(old, a2, 1)?;
                Ok(0)
            }
            136 => Ok(0), // personality: Linux's own
            138 => self.run(122, &a),
            139 => self.run(123, &a),
            140 => {
                let at = self.run(8, &[a0, wide(a2, a1), a4])?;
                self.mm().write(a3, &at)?;
                Ok(0)
            }
            142 => {
                let time = self.longs(a4, 2)?;
                let r = self.run(23, &[a0, a1, a2, a3, time])?;
                self.back(time, a4, 2)?;
                Ok(r)
            }
            145 | 146 => {
                let iov = self.iovec(a1, a2)?;
                self.run(nr - 126, &[a0, iov, a2])
            }
            333 | 334 => {
                let iov = self.iovec(a1, a2)?;
                self.run(nr - 38, &[a0, iov, a2, wide(a3, a4)])
            }
            161 => self.longs_out(148, a, 1, 2),
            162 => {
                let time = self.longs(a0, 2)?;
                self.longs_left(35, [time, a1, 0, 0, 0, 0], 1)
            }
            172 => self.prctl(a),
            174 => self.sigaction(a, false),
            177 | 421 => {
                let time = if nr == 177 {
                    self.longs(a2, 2)?
                } else {
                    self.time64(a2, 1)?
                };
                let at = self.room(128)?;
                let r = self.run(128, &[a0, at, time, a3])?;
                if a1 != 0 {
                    self.info(at, a1)?;
                }
                Ok(r)
            }
            180 | 181 => self.run(nr - 163, &[a0, a1, a2, wide(a3, a4)]),
            186 => {
                let new = self.longs(a0, 3)?;
                self.longs_out(131, [new, a1, 0, 0, 0, 0], 1, 3)
            }
            187 => {
                let off = self.longs(a2, 1)?;
                let r = self.run(40, &[a0, a1, off, a3])?;
                self.back(off, a2, 1)?;
                Ok(r)
            }
            192 => self.run(9, &[a0, a1, a2, a3, signed(a4), a5 << 12]),
            193 => self.run(76, &[a0, wide(a1, a2)]),
            194 => self.run(77, &[a0, wide(a1, a2)]),
            225 | 314 => Ok(0), // readahead, sync_file_range
            240 | 422 => {
                // The time is one only for the operations that wait; for
                // the others it is a count.
                let waits = matches!(a1 & 0x7f, 0 | 6 | 9 | 11 | 13);
                let time = match (waits, nr) {
                    (false, _) => a3,
                    (_, 240) => self.longs(a3, 2)?,
                    _ => self.time64(a3, 1)?,
                };
                self.run(202, &[a0, a1, a2, time, a4, a5])
            }
            243 => {
                let u = self.ctx.thread();
                let mut s = u.segments_now();
                set_descriptor(self.mm(), a0, &mut s.tls)?;
                u.set_segments(s);
                Ok(0)
            }
            244 => self.get_descriptor(a0),
            259 => {
                let event = if a1 != 0 {
                    let w = self.words32(a1, 4)?;
                    let mut b = [0u8; 64];
                    b[0..4].copy_from_slice(&w[0].to_le_bytes());
                    b[8..12].copy_from_slice(&w[1].to_le_bytes());
                    b[12..16].copy_from_slice(&w[2].to_le_bytes());
                    b[16..20].copy_from_slice(&w[3].to_le_bytes());
                    self.put(&b)?
                } else {
                    0
                };
                self.run(222, &[a0, event, a2])
            }
            260 | 325 => {
                let to = if nr == 260 { 223 } else { 286 };
                let new = self.longs(a2, 4)?;
                self.longs_out(to, [a0, a1, new, a3, 0, 0], 3, 4)
            }
            409 | 411 => {
                let to = if nr == 409 { 223 } else { 286 };
                let new = self.time64(a2, 2)?;
                self.run(to, &[a0, a1, new, a3])
            }
            261 => self.longs_out(224, a, 1, 4),
            326 => self.longs_out(287, a, 1, 4),
            265 => self.longs_out(228, a, 1, 2),
            266 => self.longs_out(229, a, 1, 2),
            267 => {
                let time = self.longs(a2, 2)?;
                self.longs_left(230, [a0, a1, time, a3, 0, 0], 3)
            }
            407 => {
                let time = self.time64(a2, 1)?;
                self.run(230, &[a0, a1, time, a3])
            }
            271 => {
                let times = self.longs(a1, 4)?;
                self.run(235, &[a0, times])
            }
            299 => {
                // futimesat(dir, path, timevals): microseconds.
                let times = if a2 != 0 {
                    let w = self.words32(a2, 4)?;
                    let ns = |us: u32| us as u64 * 1000;
                    self.put_words(&[w[0] as u64, ns(w[1]), w[2] as u64, ns(w[3])])?
                } else {
                    0
                };
                self.run(280, &[signed(a0), a1, times])
            }
            320 | 412 => {
                let times = if nr == 320 {
                    self.longs(a2, 4)?
                } else {
                    self.time64(a2, 2)?
                };
                self.run(280, &[a0, a1, times, a3])
            }
            284 => {
                let info = self.room(128)?;
                let usage = if a4 != 0 { self.room(144)? } else { 0 };
                let r = self.run(247, &[a0, a1, info, a3, usage])?;
                if a2 != 0 {
                    self.info(info, a2)?;
                }
                self.back(usage, a4, 18)?;
                Ok(r)
            }
            308 | 413 => {
                let time = if nr == 308 {
                    self.longs(a4, 2)?
                } else {
                    self.time64(a4, 1)?
                };
                let mask = if a5 != 0 {
                    let w = self.words32(a5, 2)?;
                    self.put_words(&[w[0] as u64, w[1] as u64])?
                } else {
                    0
                };
                self.run(270, &[a0, a1, a2, a3, time, mask])
            }
            309 | 414 => {
                let time = if nr == 309 {
                    self.longs(a2, 2)?
                } else {
                    self.time64(a2, 1)?
                };
                self.run(271, &[a0, a1, time, a3, a4])
            }
            311 => {
                if a1 != 12 {
                    return Err(Errno::EINVAL);
                }
                self.run(273, &[a0, 24])
            }
            324 => self.run(285, &[a0, a1, wide(a2, a3), wide(a4, a5)]),
            337 | 345 | 417 => self.messages(nr, a),
            354 => {
                let args = if a0 == 1 { self.filter(a2)? } else { a2 };
                self.run(317, &[a0, a1, args])
            }
            365 => self.getsockopt([a0, a1, a2, a3, a4]),
            366 => self.setsockopt([a0, a1, a2, a3, a4]),
            370 | 372 => self.message(nr == 372, a0, a1, a2),
            384 => Err(Errno::EINVAL), // arch_prctl
            394 => self.semctl(a0, a1, a2, a3),
            396 => self.shmctl(a0, a1),
            435 => Err(Errno::ENOSYS), // clone3: the C libraries go on
            _ => {
                let p = self.ctx.process();
                crate::debug!(
                    "{}[{}]: 32-bit system call {nr} is not implemented (ENOSYS)",
                    p.name.lock().as_str(),
                    p.pid
                );
                Err(Errno::ENOSYS)
            }
        }
    }

    /// Runs a sleep: what was left is argument `i`, written only if a
    /// signal ended it.
    fn longs_left(&mut self, nr: u64, mut a: [u64; 6], i: usize) -> KResult<u64> {
        let to = a[i];
        if to != 0 {
            a[i] = self.put_words(&[0, 0])?;
        }
        let r = self.run(nr, &a);
        if r.is_err() {
            self.back(a[i], to, 2)?;
        }
        r
    }

    fn fcntl(&mut self, mut a: [u64; 6]) -> KResult<u64> {
        // F_GETLK, F_SETLK, F_SETLKW with 32-bit offsets, with 64-bit
        // ones, and those of open files (always 64-bit).
        let (cmd, large) = match a[1] {
            5..=7 => (a[1], false),
            12..=14 => (a[1] - 7, true),
            36..=38 => (a[1], true),
            _ => return self.run(72, &a),
        };
        let at = a[2];
        let w = self.words32(at, if large { 6 } else { 4 })?;
        let (start, len, pid) = if large {
            let long = |i: usize| wide(w[i] as u64, w[i + 1] as u64);
            (long(1), long(3), w[5])
        } else {
            (signed(w[1] as u64), signed(w[2] as u64), w[3])
        };
        let lock = self.put_words(&[w[0] as u64, start, len, pid as u64])?;
        a[1] = cmd;
        a[2] = lock;
        let r = self.run(72, &a)?;
        if matches!(cmd, 5 | 36) {
            let g = self.words64(lock, 4)?;
            let kind = g[0] as u32;
            if large {
                let out = [
                    kind,
                    g[1] as u32,
                    (g[1] >> 32) as u32,
                    g[2] as u32,
                    (g[2] >> 32) as u32,
                    g[3] as u32,
                ];
                self.write32(at, &out)?;
            } else {
                self.write32(at, &[kind, g[1] as u32, g[2] as u32, g[3] as u32])?;
            }
        }
        Ok(r)
    }

    /// `rt_sigaction`, or `sigaction` with a mask of 32 signals.
    fn sigaction(&mut self, a: [u64; 6], old_kind: bool) -> KResult<u64> {
        let [sig, new, old, size, ..] = a;
        if !old_kind && size != 8 {
            return Err(Errno::EINVAL);
        }
        let new = if new != 0 {
            let w = self.words32(new, if old_kind { 4 } else { 5 })?;
            let w: Vec<u64> = w.iter().map(|&w| w as u64).collect();
            let (handler, flags, restorer, mask) = if old_kind {
                (w[0], w[2], w[3], w[1])
            } else {
                (w[0], w[1], w[2], wide(w[3], w[4]))
            };
            self.put_words(&[handler, flags, restorer, mask])?
        } else {
            0
        };
        let was = if old != 0 { self.room(32)? } else { 0 };
        self.run(13, &[sig, new, was, 8])?;
        if old != 0 {
            let w = self.words64(was, 4)?;
            let v = |i: usize| w[i] as u32;
            if old_kind {
                self.write32(old, &[v(0), v(3), v(1), v(2)])?;
            } else {
                self.write32(old, &[v(0), v(1), v(2), v(3), (w[3] >> 32) as u32])?;
            }
        }
        Ok(0)
    }

    fn rlimit(&mut self, nr: u64, a: [u64; 6]) -> KResult<u64> {
        let [which, at, ..] = a;
        let long = |w: u32| if w == u32::MAX { u64::MAX } else { w as u64 };
        if nr == 75 {
            let w = self.words32(at, 2)?;
            let new = self.put_words(&[long(w[0]), long(w[1])])?;
            return self.run(302, &[0, which, new, 0]);
        }
        let got = self.room(16)?;
        self.run(97, &[which, got])?;
        let most = if nr == 76 {
            i32::MAX as u64
        } else {
            u32::MAX as u64
        };
        let w: Vec<u32> = self
            .words64(got, 2)?
            .iter()
            .map(|&w| w.min(most) as u32)
            .collect();
        self.write32(at, &w)?;
        Ok(0)
    }

    fn statfs(&mut self, nr: u64, what: u64, to: u64, large: bool) -> KResult<u64> {
        let at = self.room(120)?;
        self.run(nr, &[what, at])?;
        let w = self.words64(at, 11)?;
        // Type, block size, five counts, the id, name length, fragment
        // size, flags.
        let id = [w[7] as u32, (w[7] >> 32) as u32];
        let mut out = vec![w[0] as u32, w[1] as u32];
        for &n in &w[2..7] {
            if large {
                out.extend([n as u32, (n >> 32) as u32]);
            } else {
                out.push(n.min(u32::MAX as u64) as u32);
            }
        }
        out.extend(id);
        out.extend([w[8] as u32, w[9] as u32, w[10] as u32, 0, 0, 0, 0]);
        self.write32(to, &out)?;
        Ok(0)
    }

    /// `call` is the 64-bit call and its arguments but for the buffer's
    /// address, which follows the path.
    fn stat(&mut self, call: [u64; 4], to: u64, large: bool) -> KResult<u64> {
        let at = self.room(size_of::<Stat>() as u64)?;
        let [nr, x, y, z] = call;
        if nr == 262 {
            self.run(nr, &[x, y, at, z])?;
        } else {
            self.run(nr, &[x, at])?;
        }
        let w = self.words64(at, 16)?;
        // dev, ino, nlink, mode and uid, gid, rdev, size, blksize, blocks,
        // three times.
        let (mode, uid, gid) = (w[3] as u32, (w[3] >> 32) as u32, w[4] as u32);
        let half = |v: u64| [v as u32, (v >> 32) as u32];
        let times = w[9..15].iter().map(|&t| t as u32);
        let mut out: Vec<u32> = Vec::with_capacity(24);
        if large {
            out.extend(half(w[0]));
            out.extend([0, w[1] as u32, mode, w[2] as u32, uid, gid]);
            out.extend(half(w[5]));
            out.push(0);
            out.extend(half(w[6]));
            out.push(w[7] as u32);
            out.extend(half(w[8]));
            out.extend(times);
            out.extend(half(w[1]));
        } else {
            if w[6] > i32::MAX as u64 {
                return Err(Errno::EOVERFLOW);
            }
            out.extend([w[0] as u32, w[1] as u32]);
            out.push(mode & 0xffff | (w[2] as u32) << 16);
            out.push(uid & 0xffff | gid << 16);
            out.extend([w[5], w[6], w[7], w[8]].map(|v| v as u32));
            out.extend(times);
            out.extend([0, 0]);
        }
        self.write32(to, &out)?;
        Ok(0)
    }

    fn sysinfo(&mut self, to: u64) -> KResult<u64> {
        let at = self.room(128)?;
        self.run(99, &[at])?;
        let w = self.words64(at, 14)?;
        // The amounts of memory in larger units, if they do not fit.
        let mut unit = (w[13] as u32).max(1) as u64;
        let most = w[4..10].iter().max().copied().unwrap_or(0);
        let mut shift = 0;
        while most >> shift > u32::MAX as u64 {
            shift += 12;
            unit <<= 12;
        }
        let mut out: Vec<u32> = w[..4].iter().map(|&v| v as u32).collect();
        out.extend(w[4..10].iter().map(|&v| (v >> shift) as u32));
        out.extend([w[10] as u32, 0, 0, unit as u32, 0, 0]);
        self.write32(to, &out)?;
        Ok(0)
    }

    fn get_descriptor(&mut self, at: u64) -> KResult<u64> {
        let entry = self.words32(at, 1)?[0];
        let s = self.ctx.thread().segments_now();
        let d = *(entry as usize)
            .checked_sub(TLS_FIRST)
            .and_then(|i| s.tls.get(i))
            .ok_or(Errno::EINVAL)?;
        let base = d >> 16 & 0xff_ffff | d >> 56 << 24;
        let limit = d & 0xffff | d >> 48 & 0xf << 16;
        let bit = |n: u32| (d >> n & 1) as u32;
        let bits = bit(54)
            | bit(42) << 1
            | (1 - bit(41)) << 3
            | bit(55) << 4
            | (1 - bit(47)) << 5
            | bit(52) << 6;
        self.write32(at, &[entry, base as u32, limit as u32, bits])?;
        Ok(0)
    }

    /// `struct sock_fprog`.
    fn filter(&mut self, at: u64) -> KResult<u64> {
        let w = self.words32(at, 2)?;
        self.put_words(&[w[0] as u64 & 0xffff, w[1] as u64])
    }

    fn prctl(&mut self, mut a: [u64; 6]) -> KResult<u64> {
        const PR_SET_SECCOMP: u64 = 22;
        if a[0] == PR_SET_SECCOMP && a[1] == 2 {
            a[2] = self.filter(a[2])?;
        }
        self.run(157, &a)
    }

    fn setsockopt(&mut self, a: [u64; 5]) -> KResult<u64> {
        let [fd, level, name, at, len] = a;
        // SO_RCVTIMEO and SO_SNDTIMEO, with short and with long times.
        match (level, name) {
            (1, 20 | 21) => {
                let time = self.longs(at, 2)?;
                self.run(54, &[fd, level, name, time, 16])
            }
            (1, 66 | 67) => self.run(54, &[fd, level, name - 46, at, len]),
            _ => self.run(54, &a),
        }
    }

    fn getsockopt(&mut self, a: [u64; 5]) -> KResult<u64> {
        let [fd, level, name, at, len] = a;
        if (level, name) != (1, 20) && (level, name) != (1, 21) {
            return self.run(55, &a);
        }
        if self.words32(len, 1)?[0] < 8 {
            return Err(Errno::EINVAL);
        }
        let time = self.room(16)?;
        let size = self.put(&16u32.to_le_bytes())?;
        self.run(55, &[fd, level, name, time, size])?;
        self.back(time, at, 2)?;
        self.write32(len, &[8])?;
        Ok(0)
    }

    /// `socketcall`: the arguments are in memory.
    fn socketcall(&mut self, call: u64, at: u64) -> KResult<u64> {
        let (nr, n) = match call {
            1 => (359, 3),
            2 => (361, 3),
            3 => (362, 3),
            4 => (363, 2),
            5 => (364, 3),
            6 => (367, 3),
            7 => (368, 3),
            8 => (360, 4),
            9 => (369, 4),
            10 => (371, 4),
            11 => (369, 6),
            12 => (371, 6),
            13 => (373, 2),
            14 => (366, 5),
            15 => (365, 5),
            16 => (370, 3),
            17 => (372, 3),
            18 => (364, 4),
            19 => (337, 5),
            20 => (345, 4),
            _ => return Err(Errno::EINVAL),
        };
        let mut a = [0; 6];
        for (to, w) in a.iter_mut().zip(self.words32(at, n)?) {
            *to = w as u64;
        }
        match same(nr) {
            Some(to) => self.run(to, &a),
            None => self.special(nr, a),
        }
    }

    /// `sendmsg` and `recvmsg`: the vector and the control data have
    /// another shape.
    fn message(&mut self, receive: bool, fd: u64, at: u64, flags: u64) -> KResult<u64> {
        const MSG_CTRUNC: u32 = 8;
        // name, namelen, iov, iovlen, control, controllen, flags
        let m = self.words32(at, 7)?;
        let (control, len) = (m[4] as u64, m[5] as u64);
        let iov = self.iovec(m[2] as u64, m[3] as u64)?;
        if len > CONTROL_MAX {
            return Err(Errno::ENOBUFS);
        }
        let mut has = (0, 0);
        if control != 0 && len > 0 {
            if receive {
                // Each header is 4 longer, and so may be the padding.
                let room = len * 2 + 16;
                has = (self.room(room)?, room);
            } else {
                let mut b = vec![0u8; len as usize];
                self.mm().copy_from(control, &mut b)?;
                let b = control64(&b)?;
                has = (self.put(&b)?, b.len() as u64);
            }
        }
        let header = [
            m[0] as u64,
            m[1] as u64,
            iov,
            m[3] as u64,
            has.0,
            has.1,
            m[6] as u64,
        ];
        let msg = self.put_words(&header)?;
        let nr = if receive { 47 } else { 46 };
        let r = self.run(nr, &[fd, msg, flags])?;
        if receive {
            let w = self.words64(msg, 7)?;
            let mut said = w[6] as u32;
            let mut b = vec![0u8; if has.0 != 0 { w[5] as usize } else { 0 }];
            self.mm().copy_from(has.0, &mut b)?;
            let (out, cut) = control32(&b, len as usize);
            if cut {
                said |= MSG_CTRUNC;
            }
            self.mm().copy_to(control, &out)?;
            self.write32(at + 4, &[w[1] as u32])?;
            self.write32(at + 20, &[out.len() as u32, said])?;
        }
        Ok(r)
    }

    /// `sendmmsg` and `recvmmsg`: one after the other.
    fn messages(&mut self, nr: u64, a: [u64; 6]) -> KResult<u64> {
        const EACH: u64 = 32;
        const MSG_WAITFORONE: u64 = 0x1_0000;
        const MSG_DONTWAIT: u64 = 0x40;
        let [fd, at, n, mut flags, ..] = a;
        let receive = nr != 345;
        let mut done = 0;
        while done < n.min(1024) {
            let one = at + done * EACH;
            self.taken = 0;
            match self.message(receive, fd, one, flags & !MSG_WAITFORONE) {
                Ok(len) => self.write32(one + 28, &[len as u32])?,
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
            done += 1;
            if flags & MSG_WAITFORONE != 0 {
                flags |= MSG_DONTWAIT;
            }
        }
        Ok(done)
    }

    /// `ipc`: System V's calls through one.
    fn ipc(&mut self, a: [u64; 6]) -> KResult<u64> {
        let [call, first, second, third, at, fifth] = a;
        match call & 0xffff {
            1 => self.run(65, &[first, at, second]),
            2 => self.run(64, &[first, second, third]),
            3 => {
                let arg = self.words32(at, 1)?[0];
                self.semctl(first, second, third, arg as u64)
            }
            4 => {
                let time = self.longs(fifth, 2)?;
                self.run(220, &[first, at, second, time])
            }
            13 => self.run(68, &[first, second]),
            21 => {
                let got = self.run(30, &[first, at, second])?;
                self.write32(third, &[got as u32])?;
                Ok(0)
            }
            22 => self.run(67, &[at]),
            23 => self.run(29, &[first, second, third]),
            24 => self.shmctl(first, second),
            _ => Err(Errno::ENOSYS),
        }
    }

    fn semctl(&mut self, id: u64, n: u64, cmd: u64, arg: u64) -> KResult<u64> {
        const IPC_64: u64 = 0x100;
        match cmd & !IPC_64 {
            // IPC_SET, IPC_STAT, IPC_INFO, SEM_STAT, SEM_INFO: other
            // structures.
            1..=3 | 18..=20 => Err(Errno::EINVAL),
            cmd => self.run(66, &[id, n, cmd, arg]),
        }
    }

    fn shmctl(&mut self, id: u64, cmd: u64) -> KResult<u64> {
        const IPC_64: u64 = 0x100;
        match cmd & !IPC_64 {
            // IPC_RMID, SHM_LOCK, SHM_UNLOCK.
            cmd @ (0 | 11 | 12) => self.run(31, &[id, cmd, 0]),
            _ => Err(Errno::EINVAL),
        }
    }
}

/// Control data for the kernel: headers of 16 bytes for those of 12, at
/// multiples of 8 instead of 4.
fn control64(b: &[u8]) -> KResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 12 <= b.len() {
        let len = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        if len < 12 || at + len > b.len() {
            return Err(Errno::EINVAL);
        }
        out.extend_from_slice(&(len as u64 + 4).to_le_bytes());
        out.extend_from_slice(&b[at + 4..at + len]);
        out.resize(out.len().next_multiple_of(8), 0);
        at += len.next_multiple_of(4);
    }
    Ok(out)
}

/// The way back, into `room` bytes; and whether that was too few.
fn control32(b: &[u8], room: usize) -> (Vec<u8>, bool) {
    let mut out: Vec<u8> = Vec::new();
    let mut at = 0;
    while at + 16 <= b.len() {
        let len = u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) as usize;
        if len < 16 || at + len > b.len() {
            break;
        }
        if out.len() + len - 4 > room {
            return (out, true);
        }
        out.extend_from_slice(&(len as u32 - 4).to_le_bytes());
        out.extend_from_slice(&b[at + 8..at + len]);
        out.resize(out.len().next_multiple_of(4).min(room), 0);
        at += len.next_multiple_of(8);
    }
    (out, false)
}
