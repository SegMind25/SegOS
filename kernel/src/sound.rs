//! Sound: Linux's ALSA interface on the HD Audio controller
//! (`drivers/audio.rs`), as libasound (and so `aplay`, Firefox, ...) uses
//! it: `/dev/snd/controlC0` (card and PCM information, the volume
//! controls), `/dev/snd/pcmC0D0p` for playback and `pcmC0D0c` for capture,
//! both interleaved S16_LE, stereo, 48 kHz.
//!
//! Each PCM has eight subdevices, as cards that mix in hardware have, so
//! several programs play or record at once; the mixing is done here. A
//! subdevice has its own buffer, which the program fills with
//! WRITEI_FRAMES or maps. The controller goes round a ring of its own:
//! a kernel thread, woken by its interrupts, keeps that filled a few
//! hundredths of a second ahead with the sum of what plays, and copies what
//! was recorded to everyone recording. The volume controls are applied
//! there too, the same on every codec.
//!
//! `/dev/snd/timer` ticks with a PCM's periods.
//!
//! Status and control (hw_ptr, state; appl_ptr, avail_min) live in pages
//! that programs map; SYNC_PTR does the same without mapping them.

use crate::abi::{Errno, KResult};
use crate::drivers::audio::{self, Dir, PERIOD, RING};
use crate::fs::{FileType, Inode, new_ino, poll};
use crate::mm::vm::AddressSpace;
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

const RATE: u32 = 48000;
const CHANNELS: u32 = 2;
const FRAME: u64 = 4;
const PCM_VERSION: u32 = 0x0002_000f;
const CTL_VERSION: u32 = 0x0002_0008;
/// Subdevices in each direction.
const SUBS: usize = 8;
/// What is mixed at a time, in frames: one period of the controller.
const CHUNK: u64 = PERIOD as u64 / FRAME;
/// The most a subdevice's buffer may hold.
const MAX_BUFFER: u64 = (1 << 20) / FRAME;

// States.
const OPEN: i32 = 0;
const SETUP: i32 = 1;
const PREPARED: i32 = 2;
const RUNNING: i32 = 3;
const XRUN: i32 = 4;
const DRAINING: i32 = 5;
const PAUSED: i32 = 6;

// hw_params: masks 0..=2, intervals 8..=19.
const ACCESS: usize = 0;
const FORMAT: usize = 1;
const SUBFORMAT: usize = 2;
const SAMPLE_BITS: usize = 8;
const FRAME_BITS: usize = 9;
const CHANNELS_P: usize = 10;
const RATE_P: usize = 11;
const PERIOD_TIME: usize = 12;
const PERIOD_SIZE: usize = 13;
const PERIOD_BYTES: usize = 14;
const PERIODS: usize = 15;
const BUFFER_TIME: usize = 16;
const BUFFER_SIZE: usize = 17;
const BUFFER_BYTES: usize = 18;
const ACCESS_MMAP_INTERLEAVED: u32 = 0;
const ACCESS_RW_INTERLEAVED: u32 = 3;
const FORMAT_S16_LE: u32 = 2;
/// SNDRV_PCM_INFO_*: MMAP, MMAP_VALID, BATCH (the position moves a chunk at
/// a time), INTERLEAVED, BLOCK_TRANSFER, PAUSE.
const INFO: u32 = 0x1 | 0x2 | 0x10 | 0x100 | 0x10000 | 0x80000;

/// One open subdevice.
struct Sub {
    dir: Dir,
    state: i32,
    buffer_size: u64,
    period_size: u64,
    boundary: u64,
    hw_ptr: u64,
    start_threshold: u64,
    stop_threshold: u64,
    silence_size: u64,
    trigger_ns: u64,
    /// Where in the ring its last sound ends (frames since the start).
    end: u64,
    pages: Vec<u64>,
    /// struct snd_pcm_mmap_status, for programs to read; and struct
    /// snd_pcm_mmap_control, which they write.
    status: u64,
    control: u64,
}

impl Drop for Sub {
    fn drop(&mut self) {
        for &p in self.pages.iter().chain([&self.status, &self.control]) {
            frame::free(p);
        }
    }
}

impl Sub {
    fn new(dir: Dir) -> Option<Sub> {
        let status = frame::alloc_zeroed()?;
        let Some(control) = frame::alloc_zeroed() else {
            frame::free(status);
            return None;
        };
        Some(Sub {
            dir,
            state: OPEN,
            buffer_size: 0,
            period_size: 0,
            boundary: 0,
            hw_ptr: 0,
            start_threshold: 1,
            stop_threshold: 0,
            silence_size: 0,
            trigger_ns: 0,
            end: 0,
            pages: Vec::new(),
            status,
            control,
        })
    }

    fn shared(&self, i: usize) -> *mut u64 {
        // (Two words of the control page.)
        unsafe { (phys_to_virt(self.control) as *mut u64).add(i) }
    }

    fn appl_ptr(&self) -> u64 {
        unsafe { read_volatile(self.shared(0)) % self.boundary.max(1) }
    }

    fn set_appl_ptr(&self, v: u64) {
        unsafe { write_volatile(self.shared(0), v % self.boundary.max(1)) }
    }

    fn avail_min(&self) -> u64 {
        unsafe { read_volatile(self.shared(1)) }.max(1)
    }

    fn set_avail_min(&self, v: u64) {
        unsafe { write_volatile(self.shared(1), v.max(1)) }
    }

    /// Shows state and position in the status page.
    fn publish(&self) {
        let now = crate::time::monotonic_ns();
        let p = phys_to_virt(self.status) as *mut u64;
        unsafe {
            write_volatile(p.add(1), self.hw_ptr);
            write_volatile(p.add(2), now / 1_000_000_000);
            write_volatile(p.add(3), now % 1_000_000_000);
            write_volatile(p as *mut i32, self.state);
        }
    }

    /// Frames written and not yet played, or recorded and not yet read.
    /// (Negative or more than the buffer when the program is late.)
    fn filled(&self) -> i64 {
        let (ahead, behind) = match self.dir {
            Dir::Out => (self.appl_ptr(), self.hw_ptr),
            Dir::In => (self.hw_ptr, self.appl_ptr()),
        };
        let (d, b) = (ahead as i64 - behind as i64, self.boundary as i64);
        if d > b / 2 {
            d - b
        } else if d < -b / 2 {
            d + b
        } else {
            d
        }
    }

    /// What the program can write, or read.
    fn avail(&self) -> u64 {
        match self.dir {
            Dir::Out => (self.buffer_size as i64 - self.filled()).max(0) as u64,
            Dir::In => self.filled().max(0) as u64,
        }
    }

    /// Whether it goes on without the program (stop_threshold at the
    /// boundary): what is in the buffer plays again and again.
    fn free_running(&self) -> bool {
        self.stop_threshold >= self.boundary
    }

    fn runs(&self) -> bool {
        matches!(self.state, RUNNING | DRAINING)
    }

    /// Calls `f` with the pieces of the buffer from frame `at` for `frames`.
    fn pieces(&self, at: u64, frames: u64, mut f: impl FnMut(*mut u8, usize)) {
        let size = self.buffer_size * FRAME;
        let (mut at, mut left) = (at % self.buffer_size * FRAME, frames * FRAME);
        while left > 0 {
            let within = at % PAGE_SIZE;
            let n = left.min(PAGE_SIZE - within).min(size - at);
            let page = phys_to_virt(self.pages[(at / PAGE_SIZE) as usize]);
            f(page.wrapping_add(within as usize), n as usize);
            at = (at + n) % size;
            left -= n;
        }
    }

    fn store(&self, at: u64, data: &[u8]) {
        let mut done = 0;
        self.pieces(at, data.len() as u64 / FRAME, |p, n| {
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), p, n) };
            done += n;
        });
    }

    fn load(&self, at: u64, data: &mut [u8]) {
        let mut done = 0;
        self.pieces(at, data.len() as u64 / FRAME, |p, n| {
            unsafe { core::ptr::copy_nonoverlapping(p, data[done..].as_mut_ptr(), n) };
            done += n;
        });
    }

    fn advance(&mut self, frames: u64) {
        self.hw_ptr = (self.hw_ptr + frames) % self.boundary;
        if self.state == RUNNING && self.avail() >= self.stop_threshold {
            self.state = XRUN;
        }
    }

    fn prepare(&mut self) -> KResult<()> {
        if self.state == OPEN {
            return Err(Errno::EBADFD);
        }
        self.hw_ptr = 0;
        self.set_appl_ptr(0);
        self.state = PREPARED;
        self.publish();
        Ok(())
    }
}

/// One direction of the controller.
struct Ring {
    runs: bool,
    /// Its position at the last look (bytes), and all frames since it began.
    at: usize,
    clock: u64,
    /// Up to where it is filled, and how far ahead of `clock` that is kept
    /// (more after being late).
    mixed: u64,
    ahead: u64,
    subs: [Option<Sub>; SUBS],
}

const NEW_RING: Ring = Ring {
    runs: false,
    at: 0,
    clock: 0,
    mixed: 0,
    ahead: 4 * CHUNK,
    subs: [const { None }; SUBS],
};

static RINGS: SpinLock<[Ring; 2]> = SpinLock::new([NEW_RING; 2]);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static WAIT: WaitQueue = WaitQueue::new();
/// The mixer thread waits here while nothing plays or records.
static WORK: WaitQueue = WaitQueue::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Tells sleeping programs to look again.
fn changed() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    WAIT.wake_all();
    crate::fs::poll_notify();
}

impl Ring {
    fn sub(&mut self, i: usize) -> &mut Sub {
        self.subs[i].as_mut().expect("an open subdevice")
    }

    /// Follows the controller; returns how far it went.
    fn follow(&mut self, dir: Dir) -> u64 {
        let at = audio::with(|h| h.position(dir)).unwrap_or(0) & !(FRAME as usize - 1);
        let bytes = (at + RING - self.at) % RING;
        self.at = at;
        self.clock += bytes as u64 / FRAME;
        bytes as u64 / FRAME
    }

    /// The ring's memory from frame `at` (since the start), `frames` long
    /// at most: what lies in one page.
    fn piece(dir: Dir, at: u64, frames: u64) -> (*mut u8, u64) {
        let off = at * FRAME % RING as u64;
        let n = (frames * FRAME).min(PAGE_SIZE - off % PAGE_SIZE);
        let page = audio::with(|h| h.pages(dir)[(off / PAGE_SIZE) as usize]).unwrap_or(0);
        (
            phys_to_virt(page).wrapping_add((off % PAGE_SIZE) as usize),
            n / FRAME,
        )
    }

    fn play(&mut self) {
        let active = self.subs.iter().flatten().any(|s| s.runs());
        if !self.runs {
            if !active {
                return;
            }
            audio::with(|h| h.start(Dir::Out));
            self.runs = true;
            self.at = 0;
            self.clock = 0;
            self.mixed = self.ahead; // silence
            return;
        }
        // Silence behind it, in case we are late the next time round.
        let from = self.clock;
        self.follow(Dir::Out);
        let mut at = from;
        while at < self.clock {
            let (p, n) = Self::piece(Dir::Out, at, self.clock - at);
            unsafe { core::ptr::write_bytes(p, 0, (n * FRAME) as usize) };
            at += n;
        }
        if self.mixed < self.clock && active {
            self.ahead = (self.ahead * 2).min(RING as u64 / FRAME / 2);
            self.mixed = (self.clock + self.ahead).next_multiple_of(CHUNK);
        }
        while self.mixed < self.clock + self.ahead && self.subs.iter().flatten().any(|s| s.runs()) {
            self.mix();
        }
        for s in self.subs.iter_mut().flatten() {
            if s.state == DRAINING && s.filled() <= 0 && self.clock >= s.end {
                s.state = SETUP;
            }
        }
        if self.clock >= self.mixed && !self.subs.iter().flatten().any(|s| s.runs()) {
            audio::with(|h| h.stop(Dir::Out));
            self.runs = false;
        }
    }

    /// Adds up the next chunk of everything that plays.
    fn mix(&mut self) {
        let mut sum = [0i32; 2 * CHUNK as usize];
        let mut data = [0u8; (CHUNK * FRAME) as usize];
        for s in self.subs.iter_mut().flatten().filter(|s| s.runs()) {
            let n = if s.free_running() && s.state == RUNNING {
                CHUNK
            } else {
                CHUNK.min(s.filled().max(0) as u64)
            };
            if n > 0 {
                let part = &mut data[..(n * FRAME) as usize];
                s.load(s.hw_ptr, part);
                for (x, b) in sum.iter_mut().zip(part.as_chunks::<2>().0.iter()) {
                    *x += i16::from_le_bytes([b[0], b[1]]) as i32;
                }
                if s.silence_size > 0 {
                    s.pieces(s.hw_ptr, n, |p, n| unsafe {
                        core::ptr::write_bytes(p, 0, n)
                    });
                }
                s.end = self.mixed + n;
            }
            s.advance(n);
        }
        let gain = gains(PLAYBACK);
        for (i, x) in sum.iter().enumerate() {
            let v = ((*x as i64 * gain[i % 2]) >> 16).clamp(-32768, 32767) as i16;
            data[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
        }
        let mut done = 0;
        while done < CHUNK {
            let (p, n) = Self::piece(Dir::Out, self.mixed + done, CHUNK - done);
            let from = &data[(done * FRAME) as usize..];
            unsafe { core::ptr::copy_nonoverlapping(from.as_ptr(), p, (n * FRAME) as usize) };
            done += n;
        }
        self.mixed += CHUNK;
    }

    fn record(&mut self) {
        if !self.runs {
            if self.subs.iter().flatten().any(|s| s.state == RUNNING) {
                audio::with(|h| h.start(Dir::In));
                self.runs = true;
                self.at = 0;
                self.clock = 0;
            }
            return;
        }
        let gain = gains(CAPTURE);
        let mut at = self.clock;
        self.follow(Dir::In);
        while at < self.clock {
            let (p, n) = Self::piece(Dir::In, at, (self.clock - at).min(CHUNK));
            let mut data = [0u8; (CHUNK * FRAME) as usize];
            let data = &mut data[..(n * FRAME) as usize];
            unsafe { core::ptr::copy_nonoverlapping(p, data.as_mut_ptr(), data.len()) };
            for (i, b) in data.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let v = (i16::from_le_bytes([b[0], b[1]]) as i64 * gain[i % 2]) >> 16;
                b.copy_from_slice(&(v as i16).to_le_bytes());
            }
            for s in self.subs.iter_mut().flatten() {
                if s.state == RUNNING {
                    s.store(s.hw_ptr, data);
                    s.advance(n);
                }
            }
            at += n;
        }
        if !self.subs.iter().flatten().any(|s| s.state == RUNNING) {
            audio::with(|h| h.stop(Dir::In));
            self.runs = false;
        }
    }

    /// Brings everything up to now.
    fn update(&mut self, dir: Dir) {
        match dir {
            Dir::Out => self.play(),
            Dir::In => self.record(),
        }
        for s in self.subs.iter().flatten() {
            s.publish();
        }
        if self.runs && !ACTIVE.swap(true, Ordering::Release) {
            WORK.wake_all();
        }
    }

    fn start(&mut self, dir: Dir, i: usize) {
        self.update(dir); // (What went by before is not its.)
        let s = self.sub(i);
        s.state = RUNNING;
        s.trigger_ns = crate::time::monotonic_ns();
        self.update(dir);
    }
}

/// The sound card's name and its driver's.
fn card_name() -> (&'static str, &'static str) {
    audio::with(|c| c.name()).unwrap_or_default()
}

/// The mixer thread.
fn mixer() {
    let irq = audio::with(|h| h.irq()).flatten();
    loop {
        WORK.wait_until(|| ACTIVE.load(Ordering::Acquire));
        // A period is 5.3 ms; without interrupts, look that often.
        let mut done = || audio::with(|h| h.acknowledge()).unwrap_or(false);
        match irq {
            Some(irq) => {
                irq.wait(&mut done, 6);
            }
            None => crate::time::sleep_ms(5),
        }
        let mut r = RINGS.lock();
        r[0].update(Dir::Out);
        r[1].update(Dir::In);
        ACTIVE.store(r.iter().any(|r| r.runs), Ordering::Release);
        drop(r);
        changed();
    }
}

/// Puts `/dev/snd/` into `dev` when there is a sound card.
pub fn populate(dev: &Arc<dyn Inode>) {
    if !audio::present() {
        return;
    }
    crate::task::spawn_named("sound", mixer);
    if let Ok(snd) = dev.create("snd", FileType::Directory, 0o755) {
        let mut nodes = vec![
            ("controlC0", 0),
            ("pcmC0D0p", PLAYBACK_MINOR),
            ("timer", TIMER_MINOR),
        ];
        if audio::records() {
            nodes.push(("pcmC0D0c", CAPTURE_MINOR));
        }
        for (name, minor) in nodes {
            let ino = new_ino();
            let _ = snd.insert(name, Arc::new(Node { ino, minor }));
        }
    }
}

const PLAYBACK_MINOR: u32 = 16;
const CAPTURE_MINOR: u32 = 24;
const TIMER_MINOR: u32 = 33;

/// A device file in `/dev/snd`.
struct Node {
    ino: u64,
    minor: u32,
}

impl Inode for Node {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(116, self.minor)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn open_fifo(&self, _flags: u32) -> Option<Arc<dyn Inode>> {
        if self.minor == 0 {
            return Some(Arc::new(Control {
                ino: self.ino,
                subscribed: AtomicBool::new(false),
                seen: SpinLock::new([0; 4]),
            }));
        }
        if self.minor == TIMER_MINOR {
            return Some(Arc::new(Timer {
                ino: self.ino,
                state: SpinLock::new(TimerState::default()),
            }));
        }
        Some(Arc::new(Pcm {
            ino: self.ino,
            dir: if self.minor == CAPTURE_MINOR {
                Dir::In
            } else {
                Dir::Out
            },
            sub: SpinLock::new(None),
        }))
    }
}

fn put_str(buf: &mut [u8], off: usize, len: usize, s: &str) {
    let n = s.len().min(len - 1);
    buf[off..off + n].copy_from_slice(&s.as_bytes()[..n]);
}

fn put32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn get32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn get64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

/// struct snd_pcm_info for subdevice `sub`.
fn pcm_info(size: usize, dir: Dir, sub: usize) -> Vec<u8> {
    let mut b = vec![0u8; size.max(288)];
    put32(&mut b, 4, sub as u32);
    put32(&mut b, 8, dir as u32);
    let (_, short) = card_name();
    put_str(&mut b, 16, 64, &alloc::format!("{short} Generic"));
    put_str(&mut b, 80, 80, &alloc::format!("{short} Generic Analog"));
    put_str(&mut b, 160, 32, &alloc::format!("subdevice #{sub}"));
    let free = |r: &Ring| r.subs.iter().filter(|s| s.is_none()).count();
    put32(&mut b, 200, SUBS as u32);
    put32(&mut b, 204, free(&RINGS.lock()[dir as usize]) as u32);
    b.truncate(size);
    b
}

fn ioctl_size(req: u32) -> usize {
    ((req >> 16) & 0x3fff) as usize
}

fn read_arg(mm: &AddressSpace, arg: u64, size: usize) -> KResult<Vec<u8>> {
    let mut b = vec![0u8; size];
    mm.copy_from(arg, &mut b)?;
    Ok(b)
}

// ---- The volume controls ----

/// Volumes run from 0 (silent) to 100 (as it is) in steps of half a dB.
const FULL: u32 = 100;

struct Element {
    name: &'static str,
    /// Volume, or switch.
    volume: bool,
    value: [AtomicU32; 2],
    changes: AtomicU64,
}

impl Element {
    const fn new(name: &'static str, volume: bool) -> Element {
        let v = if volume { FULL } else { 1 };
        Element {
            name,
            volume,
            value: [AtomicU32::new(v), AtomicU32::new(v)],
            changes: AtomicU64::new(0),
        }
    }

    fn get(&self, side: usize) -> u32 {
        self.value[side].load(Ordering::Relaxed)
    }
}

/// numid 1 to 4. (The capture ones only where there is an input.)
static ELEMENTS: [Element; 4] = [
    Element::new("Master Playback Volume", true),
    Element::new("Master Playback Switch", false),
    Element::new("Capture Volume", true),
    Element::new("Capture Switch", false),
];
/// The first element of each pair.
const PLAYBACK: usize = 0;
const CAPTURE: usize = 2;

fn elements() -> &'static [Element] {
    &ELEMENTS[..if audio::records() { 4 } else { 2 }]
}

/// What to multiply left and right with, in 65536ths.
fn gains(pair: usize) -> [i64; 2] {
    [0, 1].map(|side| {
        let volume = ELEMENTS[pair].get(side);
        if volume == 0 || ELEMENTS[pair + 1].get(side) == 0 {
            return 0;
        }
        // 61870 / 65536 is half a dB.
        (volume..FULL).fold(65536, |g, _| (g * 61870) >> 16)
    })
}

/// The element that a struct snd_ctl_elem_id means.
fn element(id: &[u8]) -> KResult<usize> {
    let numid = get32(id, 0) as usize;
    if numid != 0 {
        return (numid <= elements().len())
            .then_some(numid - 1)
            .ok_or(Errno::ENOENT);
    }
    let name = id[16..60].split(|&b| b == 0).next().unwrap_or(&[]);
    elements()
        .iter()
        .position(|e| get32(id, 4) == 2 && get32(id, 60) == 0 && e.name.as_bytes() == name)
        .ok_or(Errno::ENOENT)
}

fn put_id(b: &mut [u8], i: usize) {
    b[..64].fill(0);
    put32(b, 0, i as u32 + 1);
    put32(b, 4, 2); // SNDRV_CTL_ELEM_IFACE_MIXER
    put_str(b, 16, 44, ELEMENTS[i].name);
}

/// An open `/dev/snd/controlC0`.
struct Control {
    ino: u64,
    subscribed: AtomicBool,
    /// The changes to each element that were reported here.
    seen: SpinLock<[u64; 4]>,
}

impl Control {
    fn news(&self) -> Option<usize> {
        let seen = self.seen.lock();
        self.subscribed.load(Ordering::Relaxed).then_some(())?;
        (0..4).find(|&i| ELEMENTS[i].changes.load(Ordering::Relaxed) != seen[i])
    }

    /// SNDRV_CTL_IOCTL_ELEM_*: list, info, read, write.
    fn elem(&self, nr: u32, b: &mut [u8], arg: u64, mm: &AddressSpace) -> KResult<u64> {
        if nr == 0x10 {
            // struct snd_ctl_elem_list { offset, space, used, count, pids }
            let n = elements().len();
            let (from, space, to) = (get32(b, 0) as usize, get32(b, 4) as usize, get64(b, 16));
            let used = n.saturating_sub(from).min(space);
            for i in 0..used {
                let mut id = [0u8; 64];
                put_id(&mut id, from + i);
                mm.copy_to(to + 64 * i as u64, &id)?;
            }
            put32(b, 8, used as u32);
            put32(b, 12, n as u32);
            mm.copy_to(arg, b)?;
            return Ok(0);
        }
        let i = element(b)?;
        let e = &ELEMENTS[i];
        let max = if e.volume { FULL } else { 1 };
        let mut result = 0;
        match nr {
            0x11 => {
                // struct snd_ctl_elem_info
                b[64..].fill(0);
                put32(b, 64, if e.volume { 2 } else { 1 }); // INTEGER, BOOLEAN
                put32(b, 68, if e.volume { 0x13 } else { 0x3 }); // read, write, TLV
                put32(b, 72, 2);
                put32(b, 76, !0); // no owner
                put64(b, 88, max as u64);
            }
            0x12 => {
                // struct snd_ctl_elem_value: `long`s
                b[64..].fill(0);
                for side in 0..2 {
                    put64(b, 72 + 8 * side, e.get(side) as u64);
                }
            }
            _ => {
                let want = [0, 1].map(|side| get64(b, 72 + 8 * side));
                if want.iter().any(|&v| v > max as u64) {
                    return Err(Errno::EINVAL);
                }
                for (v, w) in e.value.iter().zip(want) {
                    result |= (v.swap(w as u32, Ordering::Relaxed) != w as u32) as u64;
                }
                if result != 0 {
                    e.changes.fetch_add(1, Ordering::Relaxed);
                    changed();
                }
            }
        }
        put_id(b, i);
        mm.copy_to(arg, b)?;
        Ok(result)
    }
}

impl Inode for Control {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(116, 0)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn poll(&self) -> u16 {
        if self.news().is_some() {
            poll::POLLIN
        } else {
            0
        }
    }
    fn poll_generation(&self) -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }
    /// struct snd_ctl_event { type, mask, id }: 72 bytes each.
    fn read_stream(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        if !self.subscribed.load(Ordering::Relaxed) {
            return Err(Errno::EBADFD);
        }
        if buf.len() < 72 {
            return Err(Errno::EINVAL);
        }
        if self.news().is_none() {
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            WAIT.wait_interruptible(|| self.news().is_some())?;
        }
        let mut n = 0;
        while n + 72 <= buf.len()
            && let Some(i) = self.news()
        {
            self.seen.lock()[i] = ELEMENTS[i].changes.load(Ordering::Relaxed);
            put32(buf, n, 0); // SNDRV_CTL_EVENT_ELEM
            put32(buf, n + 4, 1); // its value
            put_id(&mut buf[n + 8..n + 72], i);
            n += 72;
        }
        Ok(n)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        if (req >> 8) & 0xff != b'U' as u32 {
            return Err(Errno::ENOTTY);
        }
        let size = ioctl_size(req);
        match req & 0xff {
            0x00 => mm.write(arg, &CTL_VERSION)?,
            0x01 if size >= 248 => {
                // struct snd_ctl_card_info. The driver's name decides which
                // of libasound's configurations it gets; one for HDA-Intel
                // would mix a second time.
                let mut b = vec![0u8; size];
                let base = audio::with(|h| h.base()).unwrap_or(0);
                put_str(&mut b, 8, 16, "Intel");
                let (name, short) = card_name();
                put_str(&mut b, 24, 16, &alloc::format!("SegOS-{short}"));
                put_str(&mut b, 40, 32, name);
                put_str(&mut b, 72, 80, &alloc::format!("{name} at {base:#x}"));
                put_str(&mut b, 168, 80, &alloc::format!("{short} Generic"));
                mm.copy_to(arg, &b)?;
            }
            nr @ 0x10..=0x13 if size >= if nr == 0x10 { 24 } else { 144 } => {
                let mut b = read_arg(mm, arg, size)?;
                return self.elem(nr, &mut b, arg, mm);
            }
            0x14 | 0x15 => {} // ELEM_LOCK, ELEM_UNLOCK
            0x16 => {
                // SUBSCRIBE_EVENTS: on, off, or (-1) which?
                let want: i32 = mm.read(arg)?;
                if want < 0 {
                    mm.write(arg, &(self.subscribed.load(Ordering::Relaxed) as i32))?;
                    return Ok(0);
                }
                let now = [0, 1, 2, 3].map(|i: usize| ELEMENTS[i].changes.load(Ordering::Relaxed));
                *self.seen.lock() = now;
                self.subscribed.store(want != 0, Ordering::Relaxed);
            }
            0x1a => {
                // TLV_READ: { numid, length, data }: the scale in dB.
                let b = read_arg(mm, arg, 8)?;
                let e = ELEMENTS.get((get32(&b, 0) as usize).wrapping_sub(1));
                if !e.is_some_and(|e| e.volume) {
                    return Err(Errno::ENXIO);
                }
                if get32(&b, 4) < 16 {
                    return Err(Errno::ENOMEM);
                }
                // SNDRV_CTL_TLVT_DB_SCALE: from -50 dB in steps of 0.5, 0 is
                // silence.
                let mut tlv = [0u8; 16];
                put32(&mut tlv, 0, 1);
                put32(&mut tlv, 4, 8);
                put32(&mut tlv, 8, -5000i32 as u32);
                put32(&mut tlv, 12, 50 | 0x10000);
                mm.copy_to(arg + 8, &tlv)?;
            }
            // HWDEP_NEXT_DEVICE, RAWMIDI_NEXT_DEVICE: none.
            0x20 | 0x40 => mm.write(arg, &-1i32)?,
            0x30 => {
                // PCM_NEXT_DEVICE: device 0 after -1, then none.
                let cur: i32 = mm.read(arg)?;
                mm.write(arg, &(if cur < 0 { 0i32 } else { -1 }))?;
            }
            0x31 if size >= 12 => {
                let b = read_arg(mm, arg, size)?;
                let (dev, sub, stream) = (get32(&b, 0), get32(&b, 4) as usize, get32(&b, 8));
                if dev != 0 || sub >= SUBS {
                    return Err(Errno::ENXIO);
                }
                let dir = match stream {
                    0 => Dir::Out,
                    1 if audio::records() => Dir::In,
                    _ => return Err(Errno::ENOENT),
                };
                mm.copy_to(arg, &pcm_info(size, dir, sub))?;
            }
            0x32 => {
                // PCM_PREFER_SUBDEVICE: for this process's next open.
                let want: i32 = mm.read(arg)?;
                *PREFERRED.lock() = (pid(), want);
            }
            0xd1 => mm.write(arg, &0u32)?, // POWER_STATE: D0
            _ => return Err(Errno::ENOTTY),
        }
        Ok(0)
    }
}

/// The process that asked for a subdevice, and which.
static PREFERRED: SpinLock<(u32, i32)> = SpinLock::new((0, -1));

// ---- PCM ----

/// An open PCM: it has a subdevice of its own.
struct Pcm {
    ino: u64,
    dir: Dir,
    sub: SpinLock<Option<usize>>,
}

impl Drop for Pcm {
    fn drop(&mut self) {
        if let Some(i) = *self.sub.lock() {
            RINGS.lock()[self.dir as usize].subs[i] = None;
        }
    }
}

/// An interval of hw_params: [min, max] with its flag bits.
#[derive(Clone, Copy, PartialEq)]
struct Iv {
    min: u64,
    max: u64,
}

impl Iv {
    fn read(b: &[u8], i: usize) -> Iv {
        let off = interval_off(i);
        let (mut min, mut max) = (get32(b, off) as u64, get32(b, off + 4) as u64);
        // (Times are not whole numbers of µs: between 5333 and 5334 is one.)
        let whole = i != PERIOD_TIME && i != BUFFER_TIME;
        let flags = if whole { get32(b, off + 8) } else { 0 };
        if flags & 1 != 0 {
            min += 1;
        }
        if flags & 2 != 0 && max > 0 {
            max -= 1;
        }
        Iv { min, max }
    }
    fn write(self, b: &mut [u8], i: usize) {
        let off = interval_off(i);
        put32(b, off, self.min.min(u32::MAX as u64) as u32);
        put32(b, off + 4, self.max.min(u32::MAX as u64) as u32);
        // integer, closed at both ends
        put32(b, off + 8, 1 << 2);
    }
    fn and(self, o: Iv) -> Iv {
        Iv {
            min: self.min.max(o.min),
            max: self.max.min(o.max),
        }
    }
    fn empty(self) -> bool {
        self.min > self.max
    }
}

fn interval_off(i: usize) -> usize {
    // flags, then 3 + 5 masks of 32 bytes, then 12-byte intervals.
    4 + 8 * 32 + (i - 8) * 12
}

fn mask_off(i: usize) -> usize {
    4 + i * 32
}

/// Refines hw_params `b` to what the PCM supports (SNDRV_PCM_IOCTL_HW_REFINE).
fn refine(b: &mut [u8]) -> KResult<()> {
    for (m, bits) in [
        (
            ACCESS,
            1 << ACCESS_MMAP_INTERLEAVED | 1 << ACCESS_RW_INTERLEAVED,
        ),
        (FORMAT, 1 << FORMAT_S16_LE),
        (SUBFORMAT, 1u32),
    ] {
        let off = mask_off(m);
        let word = get32(b, off) & bits;
        if word == 0 {
            return Err(Errno::EINVAL);
        }
        for w in 1..8 {
            put32(b, off + w * 4, 0);
        }
        put32(b, off, word);
    }
    let fixed = |v: u64| Iv { min: v, max: v };
    let mut iv: [Iv; 20] = [Iv {
        min: 0,
        max: u32::MAX as u64,
    }; 20];
    for (i, slot) in iv.iter_mut().enumerate().take(19).skip(8) {
        *slot = Iv::read(b, i);
    }
    let limits = [
        (SAMPLE_BITS, fixed(16)),
        (FRAME_BITS, fixed(32)),
        (CHANNELS_P, fixed(CHANNELS as u64)),
        (RATE_P, fixed(RATE as u64)),
        (
            PERIOD_SIZE,
            Iv {
                min: CHUNK,
                max: MAX_BUFFER / 2,
            },
        ),
        (PERIODS, Iv { min: 2, max: 64 }),
        (
            BUFFER_SIZE,
            Iv {
                min: 2 * CHUNK,
                max: MAX_BUFFER,
            },
        ),
    ];
    for (i, l) in limits {
        iv[i] = iv[i].and(l);
    }
    let us = |frames: u64| frames * 1_000_000 / RATE as u64;
    let frames_of = |t: u64| t * RATE as u64 / 1_000_000;
    for _ in 0..16 {
        let before = iv;
        let ps = iv[PERIOD_SIZE];
        let bs = iv[BUFFER_SIZE];
        let pe = iv[PERIODS];
        iv[PERIOD_BYTES] = iv[PERIOD_BYTES].and(Iv {
            min: ps.min * FRAME,
            max: ps.max * FRAME,
        });
        iv[BUFFER_BYTES] = iv[BUFFER_BYTES].and(Iv {
            min: bs.min * FRAME,
            max: bs.max * FRAME,
        });
        iv[PERIOD_SIZE] = iv[PERIOD_SIZE]
            .and(Iv {
                min: iv[PERIOD_BYTES].min.div_ceil(FRAME),
                max: iv[PERIOD_BYTES].max / FRAME,
            })
            .and(Iv {
                min: bs.min.div_ceil(pe.max.max(1)),
                max: bs.max / pe.min.max(1),
            })
            .and(Iv {
                min: frames_of(iv[PERIOD_TIME].min),
                max: frames_of(iv[PERIOD_TIME].max).max(1) + 1,
            });
        iv[BUFFER_SIZE] = iv[BUFFER_SIZE]
            .and(Iv {
                min: iv[BUFFER_BYTES].min.div_ceil(FRAME),
                max: iv[BUFFER_BYTES].max / FRAME,
            })
            .and(Iv {
                min: ps.min * pe.min,
                max: ps.max.saturating_mul(pe.max),
            })
            .and(Iv {
                min: frames_of(iv[BUFFER_TIME].min),
                max: frames_of(iv[BUFFER_TIME].max).max(1) + 1,
            });
        let (ps, bs) = (iv[PERIOD_SIZE], iv[BUFFER_SIZE]);
        iv[PERIODS] = iv[PERIODS].and(Iv {
            min: bs.min.div_ceil(ps.max.max(1)),
            max: bs.max / ps.min.max(1),
        });
        iv[PERIOD_TIME] = iv[PERIOD_TIME].and(Iv {
            min: us(ps.min),
            max: us(ps.max) + 1,
        });
        iv[BUFFER_TIME] = iv[BUFFER_TIME].and(Iv {
            min: us(bs.min),
            max: us(bs.max) + 1,
        });
        if iv.iter().skip(8).take(11).any(|i| i.empty()) {
            return Err(Errno::EINVAL);
        }
        if iv == before {
            break;
        }
    }
    for (i, v) in iv.iter().enumerate().take(19).skip(8) {
        v.write(b, i);
    }
    // Times are not whole numbers of µs: leave them open-ended.
    for i in [PERIOD_TIME, BUFFER_TIME] {
        put32(b, interval_off(i) + 8, 0);
    }
    let tail = 4 + 8 * 32 + 21 * 12;
    put32(b, tail, 0); // rmask
    put32(b, tail + 4, !0); // cmask: everything may have changed
    put32(b, tail + 8, INFO);
    put32(b, tail + 12, 16); // msbits
    put32(b, tail + 16, RATE); // rate_num
    put32(b, tail + 20, 1); // rate_den
    Ok(())
}

fn chosen(b: &mut [u8], i: usize, last: bool) -> u64 {
    let v = Iv::read(b, i);
    let x = if last { v.max } else { v.min };
    Iv { min: x, max: x }.write(b, i);
    x
}

impl Pcm {
    fn claim(&self) -> KResult<()> {
        let (who, want) = *PREFERRED.lock();
        let want = (who == pid() && want >= 0).then_some(want as usize);
        let new = Sub::new(self.dir).ok_or(Errno::ENOMEM)?;
        let subs = &mut RINGS.lock()[self.dir as usize].subs;
        let i = (0..SUBS)
            .find(|&i| subs[i].is_none() && want.is_none_or(|w| w == i))
            .ok_or(Errno::EBUSY)?;
        subs[i] = Some(new);
        *self.sub.lock() = Some(i);
        Ok(())
    }

    /// Runs `f` on the ring, brought up to now, and this subdevice's index.
    fn ring<R>(&self, f: impl FnOnce(&mut Ring, usize) -> KResult<R>) -> KResult<R> {
        let i = self.sub.lock().ok_or(Errno::EBADFD)?;
        let mut rings = RINGS.lock();
        let r = &mut rings[self.dir as usize];
        r.update(self.dir);
        let result = f(r, i);
        r.sub(i).publish();
        result
    }

    fn with<R>(&self, f: impl FnOnce(&mut Sub) -> KResult<R>) -> KResult<R> {
        self.ring(|r, i| f(r.sub(i)))
    }

    fn hw_params(&self, b: &mut [u8]) -> KResult<()> {
        refine(b)?;
        let access = mask_off(ACCESS);
        let first = get32(b, access) & get32(b, access).wrapping_neg();
        put32(b, access, first);
        let ps = chosen(b, PERIOD_SIZE, false);
        refine(b)?;
        let bs = chosen(b, BUFFER_SIZE, true);
        refine(b)?;
        let mut pages = Vec::new();
        for _ in 0..(bs * FRAME).div_ceil(PAGE_SIZE) {
            match frame::alloc_zeroed() {
                Some(p) => pages.push(p),
                None => {
                    pages.into_iter().for_each(frame::free);
                    return Err(Errno::ENOMEM);
                }
            }
        }
        let old = self.with(|s| {
            if !matches!(s.state, OPEN | SETUP | PREPARED) {
                return Ok(Err(core::mem::take(&mut pages)));
            }
            s.period_size = ps;
            s.buffer_size = bs;
            s.boundary = bs;
            while s.boundary * 2 <= (i64::MAX as u64) - bs {
                s.boundary *= 2;
            }
            s.set_avail_min(ps);
            s.start_threshold = 1;
            s.stop_threshold = bs;
            s.silence_size = 0;
            s.state = SETUP;
            s.hw_ptr = 0;
            s.set_appl_ptr(0);
            Ok(Ok(core::mem::replace(
                &mut s.pages,
                core::mem::take(&mut pages),
            )))
        })?;
        let (free, result) = match old {
            Ok(old) => (old, Ok(())),
            Err(new) => (new, Err(Errno::EBADFD)),
        };
        // (A program that still maps the old ones has its own references.)
        free.into_iter().for_each(frame::free);
        result
    }

    fn sw_params(&self, b: &mut [u8]) -> KResult<()> {
        self.with(|s| {
            if s.state == OPEN {
                return Err(Errno::EBADFD);
            }
            s.set_avail_min(get64(b, 16));
            s.start_threshold = get64(b, 32);
            s.stop_threshold = get64(b, 40);
            s.silence_size = get64(b, 56);
            put64(b, 64, s.boundary);
            Ok(())
        })
    }

    /// READI_FRAMES and WRITEI_FRAMES: moves `frames` frames between the
    /// program's `buf` and the buffer; returns how many.
    fn transfer(&self, mm: &AddressSpace, buf: u64, frames: u64, nonblock: bool) -> KResult<u64> {
        let out = self.dir == Dir::Out;
        let mut done = 0u64;
        let mut data = Vec::new();
        while done < frames {
            let left = frames - done;
            let g = GENERATION.load(Ordering::Relaxed);
            // How much, and where?
            let step = self.ring(|r, i| {
                let s = r.sub(i);
                match s.state {
                    XRUN => return Err(Errno::EPIPE),
                    PREPARED if !out && frames >= s.start_threshold => r.start(Dir::In, i),
                    PREPARED | RUNNING | PAUSED => {}
                    DRAINING if !out && s.avail() > 0 => {}
                    DRAINING if !out => {
                        s.state = SETUP;
                        return Err(Errno::EPIPE);
                    }
                    _ => return Err(Errno::EBADFD),
                }
                let s = r.sub(i);
                Ok((
                    s.avail().min(left).min(s.buffer_size).min(4096),
                    s.appl_ptr(),
                ))
            });
            let moved = step.and_then(|(n, at)| {
                if n == 0 {
                    if nonblock {
                        return Err(Errno::EAGAIN);
                    }
                    WAIT.wait_interruptible(|| GENERATION.load(Ordering::Relaxed) != g)?;
                    return Ok(0);
                }
                // The program's memory may fault: not under the lock.
                data.resize((n * FRAME) as usize, 0);
                let user = buf + done * FRAME;
                if out {
                    mm.copy_from(user, &mut data)?;
                }
                self.ring(|r, i| {
                    let s = r.sub(i);
                    if s.appl_ptr() != at || s.pages.is_empty() {
                        return Ok(0); // another thread was faster
                    }
                    if out {
                        s.store(at, &data);
                    } else {
                        s.load(at, &mut data);
                    }
                    s.set_appl_ptr(at + n);
                    if out && s.state == PREPARED && s.filled() >= s.start_threshold as i64 {
                        r.start(Dir::Out, i);
                    }
                    Ok(n)
                })?;
                if !out {
                    mm.copy_to(user, &data)?;
                }
                Ok(n)
            });
            match moved {
                Ok(n) => done += n,
                Err(_) if done > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }

    fn drain(&self, nonblock: bool) -> KResult<()> {
        self.ring(|r, i| {
            let s = r.sub(i);
            let filled = s.filled() > 0;
            match s.state {
                OPEN => return Err(Errno::EBADFD),
                PAUSED if filled => s.state = DRAINING,
                PREPARED if filled && s.dir == Dir::Out => {
                    r.start(Dir::Out, i);
                    r.sub(i).state = DRAINING;
                }
                RUNNING if filled || s.dir == Dir::Out => s.state = DRAINING,
                DRAINING => {}
                _ => s.state = SETUP,
            }
            Ok(())
        })?;
        if self.dir == Dir::In {
            return Ok(());
        }
        loop {
            let g = GENERATION.load(Ordering::Relaxed);
            if self.with(|s| Ok(s.state != DRAINING))? {
                return Ok(());
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            WAIT.wait_interruptible(|| GENERATION.load(Ordering::Relaxed) != g)?;
        }
    }

    /// Frames until what is written now is heard, or was recorded.
    fn delay(r: &mut Ring, i: usize) -> i64 {
        let ahead = r.mixed.saturating_sub(r.clock) as i64;
        let s = r.sub(i);
        match s.dir {
            Dir::Out if s.runs() => s.filled() + ahead,
            _ => s.filled(),
        }
    }

    /// struct snd_pcm_status.
    fn status(&self, size: usize) -> KResult<Vec<u8>> {
        self.ring(|r, i| {
            let delay = Self::delay(r, i);
            let s = r.sub(i);
            let mut b = vec![0u8; size.max(80)];
            let now = crate::time::monotonic_ns();
            put32(&mut b, 0, s.state as u32);
            put64(&mut b, 8, s.trigger_ns / 1_000_000_000);
            put64(&mut b, 16, s.trigger_ns % 1_000_000_000);
            put64(&mut b, 24, now / 1_000_000_000);
            put64(&mut b, 32, now % 1_000_000_000);
            put64(&mut b, 40, s.appl_ptr());
            put64(&mut b, 48, s.hw_ptr);
            put64(&mut b, 56, delay as u64);
            put64(&mut b, 64, s.avail());
            put64(&mut b, 72, s.avail());
            b.truncate(size);
            Ok(b)
        })
    }

    /// SNDRV_PCM_IOCTL_SYNC_PTR: struct snd_pcm_sync_ptr.
    fn sync_ptr(&self, b: &mut [u8]) -> KResult<()> {
        let flags = get32(b, 0);
        self.with(|s| {
            // Take the program's (or give it ours).
            if flags & 2 == 0 {
                s.set_appl_ptr(get64(b, 72));
            }
            if flags & 4 == 0 {
                s.set_avail_min(get64(b, 80));
            }
            let now = crate::time::monotonic_ns();
            put32(b, 8, s.state as u32);
            put64(b, 16, s.hw_ptr);
            put64(b, 24, now / 1_000_000_000);
            put64(b, 32, now % 1_000_000_000);
            put64(b, 72, s.appl_ptr());
            put64(b, 80, s.avail_min());
            Ok(())
        })
    }

    /// REWIND and FORWARD: moves appl_ptr within what is allowed.
    fn move_appl(&self, frames: u64, back: bool) -> KResult<u64> {
        self.with(|s| {
            match s.state {
                PREPARED | RUNNING | PAUSED => {}
                XRUN => return Err(Errno::EPIPE),
                _ => return Err(Errno::EBADFD),
            }
            let room = if back {
                s.buffer_size.saturating_sub(s.avail())
            } else {
                s.avail()
            };
            let n = frames.min(room);
            let at = s.appl_ptr() + if back { s.boundary - n } else { n };
            s.set_appl_ptr(at);
            Ok(n)
        })
    }
}

impl Inode for Pcm {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        let minor = match self.dir {
            Dir::Out => PLAYBACK_MINOR,
            Dir::In => CAPTURE_MINOR,
        };
        crate::fs::dev::makedev(116, minor)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn opened(&self, _flags: u32) -> KResult<()> {
        self.claim()
    }
    fn poll(&self) -> u16 {
        let ready = match self.dir {
            Dir::Out => poll::POLLOUT,
            Dir::In => poll::POLLIN,
        };
        self.with(|s| {
            Ok(match s.state {
                PREPARED | RUNNING | PAUSED if s.avail() >= s.avail_min() => ready,
                PREPARED | RUNNING | PAUSED => 0,
                DRAINING if s.dir == Dir::Out => 0,
                DRAINING if s.avail() > 0 => ready,
                _ => ready | poll::POLLERR,
            })
        })
        .unwrap_or(poll::POLLERR)
    }
    fn poll_generation(&self) -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }
    fn mmap_frames(&self, off: u64, pages: u64) -> Option<KResult<Vec<u64>>> {
        Some(self.with(|s| {
            let all: &[u64] = match off {
                0x8000_0000 | 0x8200_0000 => &[s.status],
                0x8100_0000 | 0x8300_0000 => &[s.control],
                _ if s.state == OPEN && pages > 0 => return Err(Errno::EBADFD),
                _ => s.pages.get((off / PAGE_SIZE) as usize..).unwrap_or(&[]),
            };
            all.get(..pages as usize)
                .map(|p| p.to_vec())
                .ok_or(Errno::EINVAL)
        }))
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        self.ioctl_nb(req, arg, mm, false)
    }
    fn ioctl_nb(&self, req: u32, arg: u64, mm: &AddressSpace, nonblock: bool) -> KResult<u64> {
        if (req >> 8) & 0xff != b'A' as u32 {
            return Err(Errno::ENOTTY);
        }
        let size = ioctl_size(req);
        match req & 0xff {
            0x00 => mm.write(arg, &PCM_VERSION)?,
            0x01 => {
                let i = self.sub.lock().ok_or(Errno::EBADFD)?;
                mm.copy_to(arg, &pcm_info(size, self.dir, i))?;
            }
            0x02..=0x04 => {} // TSTAMP, TTSTAMP, USER_PVERSION
            nr @ (0x10 | 0x11) if size >= 4 + 8 * 32 + 21 * 12 + 24 => {
                let mut b = read_arg(mm, arg, size)?;
                if nr == 0x10 {
                    refine(&mut b)?;
                } else {
                    self.hw_params(&mut b)?;
                }
                mm.copy_to(arg, &b)?;
            }
            0x12 => {
                let old = self.with(|s| {
                    if !matches!(s.state, SETUP | PREPARED) {
                        return Err(Errno::EBADFD);
                    }
                    s.state = OPEN;
                    Ok(core::mem::take(&mut s.pages))
                })?;
                old.into_iter().for_each(frame::free);
            }
            0x13 if size >= 72 => {
                let mut b = read_arg(mm, arg, size)?;
                self.sw_params(&mut b)?;
                mm.copy_to(arg, &b)?;
            }
            0x20 | 0x24 => mm.copy_to(arg, &self.status(size)?)?,
            0x21 => {
                let delay = self.ring(|r, i| Ok(Self::delay(r, i)))?;
                mm.write(arg, &delay)?;
            }
            0x22 => self.with(|_| Ok(()))?,
            0x23 if size >= 88 => {
                let mut b = read_arg(mm, arg, size)?;
                self.sync_ptr(&mut b)?;
                mm.copy_to(arg, &b)?;
            }
            0x32 => {
                // CHANNEL_INFO: { channel, offset, first bit, step in bits }
                let mut b = read_arg(mm, arg, 24)?;
                let channel = get32(&b, 0);
                if channel >= CHANNELS {
                    return Err(Errno::EINVAL);
                }
                put64(&mut b, 8, 0);
                put32(&mut b, 16, channel * 16);
                put32(&mut b, 20, CHANNELS * 16);
                mm.copy_to(arg, &b)?;
            }
            0x40 => {
                self.with(|s| {
                    if s.runs() {
                        return Err(Errno::EBUSY);
                    }
                    s.prepare()
                })?;
                changed();
            }
            0x41 => self.with(|s| {
                s.set_appl_ptr(s.hw_ptr);
                Ok(())
            })?,
            0x42 => self.ring(|r, i| {
                let s = r.sub(i);
                if s.state != PREPARED {
                    return Err(Errno::EBADFD);
                }
                if s.dir == Dir::Out && s.filled() <= 0 && !s.free_running() {
                    return Err(Errno::EPIPE); // nothing to play
                }
                r.start(self.dir, i);
                Ok(())
            })?,
            0x43 => {
                self.with(|s| {
                    if s.state == OPEN {
                        return Err(Errno::EBADFD);
                    }
                    s.state = SETUP;
                    Ok(())
                })?;
                changed();
            }
            0x44 => self.drain(nonblock)?,
            0x45 => self.ring(|r, i| {
                let s = r.sub(i);
                match (s.state, arg != 0) {
                    (RUNNING, true) => s.state = PAUSED,
                    (PAUSED, false) => r.start(self.dir, i),
                    _ => return Err(Errno::EBADFD),
                }
                Ok(())
            })?,
            nr @ (0x46 | 0x49) => {
                let n: u64 = mm.read(arg)?;
                mm.write(arg, &self.move_appl(n, nr == 0x46)?)?;
            }
            nr @ (0x50 | 0x51) => {
                // struct snd_xferi { result, buf, frames }
                if (nr == 0x50) != (self.dir == Dir::Out) {
                    return Err(Errno::EINVAL);
                }
                let b = read_arg(mm, arg, 24)?;
                let n = self.transfer(mm, get64(&b, 8), get64(&b, 16), nonblock)?;
                mm.write(arg, &(n as i64))?;
            }
            _ => return Err(Errno::ENOTTY),
        }
        Ok(0)
    }
}

fn pid() -> u32 {
    crate::task::try_current()
        .and_then(|t| t.user().map(|u| u.process.pid))
        .unwrap_or(0)
}

// ---- The timer ----

/// An open `/dev/snd/timer`: it ticks with the periods of a PCM, for
/// programs that wait for those and not for room (PulseAudio).
struct Timer {
    ino: u64,
    state: SpinLock<TimerState>,
}

#[derive(Default)]
struct TimerState {
    /// Events with the time, instead of only numbers.
    timed: bool,
    /// The direction and subdevice it follows.
    of: Option<(usize, usize)>,
    running: bool,
    /// The periods that were gone when it was last read.
    seen: u64,
}

impl TimerState {
    /// How many periods have gone in what it follows.
    fn periods(&self) -> u64 {
        let Some((dir, i)) = self.of else { return 0 };
        let rings = RINGS.lock();
        rings[dir].subs[i]
            .as_ref()
            .and_then(|s| s.hw_ptr.checked_div(s.period_size))
            .unwrap_or(0)
    }

    /// The ticks to tell of. (A PCM that begins again counts from 0.)
    fn due(&self) -> u64 {
        let now = self.periods();
        match self.running {
            true if now < self.seen => now,
            true => now - self.seen,
            false => 0,
        }
    }
}

const TIMER_VERSION: u32 = 0x0002_0007;

impl Inode for Timer {
    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o666
    }
    fn rdev(&self) -> u64 {
        crate::fs::dev::makedev(116, TIMER_MINOR)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn poll(&self) -> u16 {
        if self.state.lock().due() > 0 {
            poll::POLLIN
        } else {
            0
        }
    }
    fn poll_generation(&self) -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }
    /// struct snd_timer_read { resolution, ticks }, or struct
    /// snd_timer_tread { event, time, value }.
    fn read_stream(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        let due = || self.state.lock().due() > 0;
        if !due() {
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            WAIT.wait_interruptible(due)?;
        }
        let mut t = self.state.lock();
        let ticks = t.due() as u32;
        let len = if t.timed { 32 } else { 8 };
        if buf.len() < len {
            return Err(Errno::EINVAL);
        }
        t.seen = t.periods();
        buf[..len].fill(0);
        if t.timed {
            let now = crate::time::monotonic_ns();
            put32(buf, 0, 1); // SNDRV_TIMER_EVENT_TICK
            put64(buf, 8, now / 1_000_000_000);
            put64(buf, 16, now % 1_000_000_000);
            put32(buf, 24, ticks);
        } else {
            put32(buf, 0, (1_000_000_000 / RATE as u64 * CHUNK) as u32);
            put32(buf, 4, ticks);
        }
        Ok(len)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        if (req >> 8) & 0xff != b'T' as u32 {
            return Err(Errno::ENOTTY);
        }
        let size = ioctl_size(req);
        let mut t = self.state.lock();
        match req & 0xff {
            0x00 => mm.write(arg, &TIMER_VERSION)?,
            // TREAD, with the time as this ABI has it anyway.
            0x02 | 0xa4 => t.timed = mm.read::<i32>(arg)? != 0,
            // SELECT: { class, its class, card, device, subdevice }.
            0x10 if size >= 20 => {
                let b = read_arg(mm, arg, 20)?;
                let sub = get32(&b, 16) as usize;
                // Class 3: a PCM's. Its subdevice, and the direction.
                let there = get32(&b, 0) == 3 && get32(&b, 8) == 0 && get32(&b, 12) == 0;
                if !there || sub >> 1 >= SUBS {
                    return Err(Errno::ENODEV);
                }
                *t = TimerState {
                    timed: t.timed,
                    of: Some((sub & 1, sub >> 1)),
                    ..TimerState::default()
                };
            }
            // INFO: { flags, card, id, name, -, resolution }.
            0x11 if size >= 168 => {
                let mut b = vec![0u8; size];
                put_str(&mut b, 8, 64, "PCM");
                put_str(&mut b, 72, 80, "PCM playback or capture");
                put64(&mut b, 160, 1_000_000_000 / RATE as u64 * CHUNK);
                mm.copy_to(arg, &b)?;
            }
            // PARAMS: every period is told of, whatever was asked for.
            0x12 => {
                mm.read::<u32>(arg)?;
            }
            0x14 if size >= 32 => {
                let mut b = vec![0u8; size];
                put32(&mut b, 28, t.due().min(1) as u32);
                mm.copy_to(arg, &b)?;
            }
            // START, STOP, CONTINUE, PAUSE.
            0xa0 | 0xa2 => {
                t.seen = t.periods();
                t.running = true;
            }
            0xa1 | 0xa3 => t.running = false,
            _ => return Err(Errno::ENOTTY),
        }
        Ok(0)
    }
}
