//! Intel High Definition Audio: the controller in every PC since 2004
//! (and QEMU's `intel-hda`/`ich9-intel-hda`), with its codecs.
//!
//! The controller is reset, its command ring (CORB) and response ring
//! (RIRB) set up, and every codec's audio function group configured:
//! widgets powered up, amplifiers unmuted, output pins enabled (with
//! EAPD), every output converter (DAC) listening to stream 1, and one
//! input converter (ADC) connected to the microphone and sending stream 2.
//! Two streams, one out and one in, each go round a cyclic buffer of
//! [`RING`] bytes and interrupt after every [`PERIOD`]; `sound.rs` mixes
//! what programs play into the one and hands out what the other recorded.

use super::msi::Irq;
use super::pci::{self, Bar};
use crate::mm::{PAGE_SIZE, frame, paging, phys_to_virt};
use crate::sync::SpinLock;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

const GCAP: u64 = 0x00;
const GCTL: u64 = 0x08;
const STATESTS: u64 = 0x0e;
const INTCTL: u64 = 0x20;
const CORBLBASE: u64 = 0x40;
const CORBUBASE: u64 = 0x44;
const CORBWP: u64 = 0x48;
const CORBRP: u64 = 0x4a;
const CORBCTL: u64 = 0x4c;
const CORBSIZE: u64 = 0x4e;
const RIRBLBASE: u64 = 0x50;
const RIRBUBASE: u64 = 0x54;
const RIRBWP: u64 = 0x58;
const RINTCNT: u64 = 0x5a;
const RIRBCTL: u64 = 0x5c;
const RIRBSTS: u64 = 0x5d;
const RIRBSIZE: u64 = 0x5e;

// Stream descriptor registers (from the descriptor's base).
const SD_CTL: u64 = 0x00;
const SD_STS: u64 = 0x03;
const SD_LPIB: u64 = 0x04;
const SD_CBL: u64 = 0x08;
const SD_LVI: u64 = 0x0c;
const SD_FMT: u64 = 0x12;
const SD_BDPL: u64 = 0x18;
const SD_BDPU: u64 = 0x1c;

/// 48 kHz, 16 bits, 2 channels.
const FORMAT: u16 = 0x0011;
/// Bytes in a stream's cyclic buffer, and between its interrupts.
pub const RING: usize = 64 << 10;
pub const PERIOD: usize = 1024;

/// The two streams; the converters know them by tag, 1 and 2.
#[derive(Clone, Copy, PartialEq)]
pub enum Dir {
    Out = 0,
    In = 1,
}

/// A stream descriptor and its cyclic buffer.
struct Stream {
    /// The descriptor's register base, and its bit in INTCTL.
    sd: u64,
    bit: u32,
    bdl: u64,
    pages: Vec<u64>,
}

pub struct Hda {
    mmio: u64,
    corb: u64,
    rirb: u64,
    corb_wp: u16,
    rirb_rp: u16,
    /// Out and In; the latter's descriptor may be missing.
    streams: [Option<Stream>; 2],
    dacs: usize,
    /// The codec whose ADC records, if one does.
    adc: Option<u32>,
    pub irq: Option<&'static Irq>,
    pub vendor: u32,
    pub base: u64,
}

static HDA: SpinLock<Option<Hda>> = SpinLock::new(None);

pub fn present() -> bool {
    HDA.lock().is_some()
}

/// Whether there is a microphone or a line input.
pub fn records() -> bool {
    HDA.lock().as_ref().is_some_and(|h| h.adc.is_some())
}

/// Runs `f` on the controller, if there is one.
pub fn with<R>(f: impl FnOnce(&mut Hda) -> R) -> Option<R> {
    HDA.lock().as_mut().map(f)
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..1000 {
        if cond() {
            return true;
        }
        crate::time::sleep_ms(1);
    }
    false
}

impl Hda {
    fn r8(&self, off: u64) -> u8 {
        unsafe { read_volatile((self.mmio + off) as *const u8) }
    }
    fn r16(&self, off: u64) -> u16 {
        unsafe { read_volatile((self.mmio + off) as *const u16) }
    }
    fn r32(&self, off: u64) -> u32 {
        unsafe { read_volatile((self.mmio + off) as *const u32) }
    }
    fn w8(&self, off: u64, v: u8) {
        unsafe { write_volatile((self.mmio + off) as *mut u8, v) }
    }
    fn w16(&self, off: u64, v: u16) {
        unsafe { write_volatile((self.mmio + off) as *mut u16, v) }
    }
    fn w32(&self, off: u64, v: u32) {
        unsafe { write_volatile((self.mmio + off) as *mut u32, v) }
    }

    /// Sends a verb to a codec and returns its response.
    fn verb(&mut self, cad: u32, nid: u32, verb: u32) -> Option<u32> {
        let cmd = cad << 28 | nid << 20 | verb;
        // Acknowledge earlier responses: the controller stops after
        // RINTCNT of them until RIRBSTS is cleared.
        self.w8(RIRBSTS, 0x05);
        self.corb_wp = (self.corb_wp + 1) % 256;
        unsafe {
            write_volatile(
                (phys_to_virt(self.corb) as *mut u32).add(self.corb_wp as usize),
                cmd,
            )
        };
        self.w16(CORBWP, self.corb_wp);
        let want = (self.rirb_rp + 1) % 256;
        let mmio = self.mmio;
        let ok =
            wait_for(|| unsafe { read_volatile((mmio + RIRBWP) as *const u16) } & 0xff == want);
        if !ok {
            return None;
        }
        self.rirb_rp = want;
        let resp =
            unsafe { read_volatile((phys_to_virt(self.rirb) as *const u64).add(want as usize)) };
        Some(resp as u32)
    }

    fn param(&mut self, cad: u32, nid: u32, p: u32) -> u32 {
        self.verb(cad, nid, 0xf00 << 8 | p).unwrap_or(0)
    }

    /// Sets up one codec's audio function groups.
    fn configure_codec(&mut self, cad: u32) {
        if self.vendor == 0 {
            self.vendor = self.param(cad, 0, 0x00);
        }
        let groups = self.param(cad, 0, 0x04);
        let (first, count) = ((groups >> 16) & 0xff, groups & 0xff);
        for fg in first..first + count {
            if self.param(cad, fg, 0x05) & 0xff != 1 {
                continue; // not an audio function group
            }
            self.verb(cad, fg, 0x705 << 8); // D0
            let nodes = self.param(cad, fg, 0x04);
            let (start, n) = ((nodes >> 16) & 0xff, nodes & 0xff);
            for nid in start..start + n {
                let caps = self.param(cad, nid, 0x09);
                let ty = (caps >> 20) & 0xf;
                self.verb(cad, nid, 0x705 << 8);
                // Output amplifier: unmuted, at its 0 dB step.
                if caps & 1 << 2 != 0 {
                    let amp = self.param(cad, nid, 0x12);
                    let gain = amp & 0x7f;
                    self.verb(cad, nid, 0x3 << 16 | 0xb000 | gain);
                }
                // Input amplifiers (mixers): every input unmuted.
                if caps & 1 << 1 != 0 && ty == 2 {
                    let inputs = self.param(cad, nid, 0x0e) & 0x7f;
                    let gain = self.param(cad, nid, 0x0d) & 0x7f;
                    for i in 0..inputs.min(16) {
                        self.verb(cad, nid, 0x3 << 16 | 0x7000 | i << 8 | gain);
                    }
                }
                match ty {
                    0 => {
                        // An output converter: stream 1, channel 0.
                        self.verb(cad, nid, 0x706 << 8 | 1 << 4);
                        self.verb(cad, nid, 0x2 << 16 | FORMAT as u32);
                        self.dacs += 1;
                    }
                    4 => {
                        let pin = self.param(cad, nid, 0x0c);
                        if pin & 1 << 4 != 0 {
                            // Output enabled (and headphone drive if able).
                            let hp = if pin & 1 << 3 != 0 { 0x80 } else { 0 };
                            self.verb(cad, nid, 0x707 << 8 | 0x40 | hp);
                            if pin & 1 << 16 != 0 {
                                self.verb(cad, nid, 0x70c << 8 | 0x02);
                            }
                        }
                    }
                    _ => {}
                }
            }
            for nid in start..start + n {
                let ty = (self.param(cad, nid, 0x09) >> 20) & 0xf;
                if ty == 1 && self.adc.is_none() && self.connect_input(cad, nid) {
                    self.adc = Some(cad);
                }
            }
        }
    }

    /// The nodes a widget takes its input from.
    fn connections(&mut self, cad: u32, nid: u32) -> Vec<u32> {
        let n = self.param(cad, nid, 0x0e);
        let long = n & 0x80 != 0;
        let (bits, each) = if long { (16, 2) } else { (8, 4) };
        let mut list: Vec<u32> = Vec::new();
        for i in 0..n & 0x7f {
            let word = self.verb(cad, nid, 0xf02 << 8 | (i - i % each));
            let e = word.unwrap_or(0) >> (i % each * bits) & ((1 << bits) - 1);
            let top = 1 << (bits - 1);
            let node = e & (top - 1);
            match list.last() {
                // The top bit: everything from the last one to here.
                Some(&from) if e & top != 0 => list.extend(from + 1..=node),
                _ => list.push(node),
            }
        }
        list
    }

    /// The best input pin that `nid` can listen to: how good it is and
    /// which connection leads there from each node on the way.
    fn find_input(&mut self, cad: u32, nid: u32, depth: u32) -> Option<(u32, Vec<(u32, u32)>)> {
        let ty = (self.param(cad, nid, 0x09) >> 20) & 0xf;
        if ty == 4 {
            if self.param(cad, nid, 0x0c) & 1 << 5 == 0 {
                return None; // not an input
            }
            let config = self.verb(cad, nid, 0xf1c << 8).unwrap_or(0);
            let score = match (config >> 30, config >> 20 & 0xf) {
                (1, _) => return None, // nothing is wired to it
                (2, 0xa) => 4,         // the built-in microphone
                (_, 0xa) => 3,         // a microphone's socket
                (_, 0x8) => 2,         // line in
                _ => 1,
            };
            return Some((score, alloc::vec![(nid, u32::MAX)]));
        }
        if depth == 0 {
            return None;
        }
        let mut best: Option<(u32, Vec<(u32, u32)>)> = None;
        for (i, from) in self.connections(cad, nid).into_iter().enumerate() {
            if let Some((score, mut way)) = self.find_input(cad, from, depth - 1)
                && best.as_ref().is_none_or(|b| score > b.0)
            {
                way.push((nid, i as u32));
                best = Some((score, way));
            }
        }
        best
    }

    /// Lets input converter `adc` record from the best input there is.
    fn connect_input(&mut self, cad: u32, adc: u32) -> bool {
        let Some((_, way)) = self.find_input(cad, adc, 4) else {
            return false;
        };
        for (nid, input) in way {
            if input == u32::MAX {
                // The pin: input on, with 80% bias voltage for a microphone.
                let vref = self.param(cad, nid, 0x0c) >> 8 & 1 << 4 != 0;
                self.verb(cad, nid, 0x707 << 8 | 0x20 | if vref { 4 } else { 0 });
                continue;
            }
            let caps = self.param(cad, nid, 0x09);
            if caps >> 20 & 0xf != 2 {
                self.verb(cad, nid, 0x701 << 8 | input); // a mixer has no choice
            }
            if caps & 1 << 1 != 0 {
                let gain = self.param(cad, nid, 0x0d) & 0x7f;
                self.verb(cad, nid, 0x3 << 16 | 0x7000 | input << 8 | gain);
            }
        }
        self.verb(cad, adc, 0x706 << 8 | 2 << 4);
        self.verb(cad, adc, 0x2 << 16 | FORMAT as u32);
        true
    }

    /// Starts a stream at the beginning of its cyclic buffer (zeroed).
    pub fn start(&mut self, dir: Dir) {
        let Some(s) = &self.streams[dir as usize] else {
            return;
        };
        let ctl = s.sd + SD_CTL;
        self.w8(ctl, 0);
        // Reset it: a matter of microseconds.
        for bit in [1, 0] {
            self.w8(ctl, bit);
            let give_up = crate::time::monotonic_ns() + 1_000_000;
            while self.r8(ctl) & 1 != bit && crate::time::monotonic_ns() < give_up {
                core::hint::spin_loop();
            }
        }
        for &p in &s.pages {
            unsafe { core::ptr::write_bytes(phys_to_virt(p), 0, PAGE_SIZE as usize) };
        }
        self.w32(s.sd + SD_BDPL, s.bdl as u32);
        self.w32(s.sd + SD_BDPU, (s.bdl >> 32) as u32);
        self.w32(s.sd + SD_CBL, RING as u32);
        self.w16(s.sd + SD_LVI, (RING / PERIOD - 1) as u16);
        self.w16(s.sd + SD_FMT, FORMAT);
        // The stream's tag is in bits 20..24 of the 24-bit control register.
        self.w8(ctl + 2, (dir as u8 + 1) << 4);
        self.w32(INTCTL, self.r32(INTCTL) | 1 << 31 | s.bit);
        self.w8(ctl, 1 << 1 | 1 << 2); // run, interrupt on completion
    }

    pub fn stop(&mut self, dir: Dir) {
        if let Some(s) = &self.streams[dir as usize] {
            self.w8(s.sd + SD_CTL, 0);
            self.w8(s.sd + SD_STS, 0x1c);
        }
    }

    /// Acknowledges the streams' interrupts; returns whether there were any.
    pub fn acknowledge(&mut self) -> bool {
        let mut any = false;
        for s in self.streams.iter().flatten() {
            let sts = self.r8(s.sd + SD_STS) & 0x1c;
            if sts != 0 {
                self.w8(s.sd + SD_STS, sts);
                any = true;
            }
        }
        any
    }

    /// Where the controller is in a cyclic buffer (bytes).
    pub fn position(&self, dir: Dir) -> usize {
        let s = &self.streams[dir as usize];
        s.as_ref()
            .map_or(0, |s| self.r32(s.sd + SD_LPIB) as usize % RING)
    }

    /// The pages of a cyclic buffer.
    pub fn pages(&self, dir: Dir) -> &[u64] {
        self.streams[dir as usize]
            .as_ref()
            .map_or(&[], |s| &s.pages)
    }
}

/// A stream descriptor's buffer and the list that describes it.
fn new_stream(index: u64) -> Option<Stream> {
    let s = Stream {
        sd: 0x80 + index * 0x20,
        bit: 1 << index,
        bdl: frame::alloc_zeroed()?,
        pages: (0..RING / PAGE_SIZE as usize)
            .map(|_| frame::alloc_zeroed())
            .collect::<Option<_>>()?,
    };
    let bdl = phys_to_virt(s.bdl) as *mut u32;
    for i in 0..RING / PERIOD {
        let at = i * PERIOD;
        let p = s.pages[at / PAGE_SIZE as usize] + (at as u64 % PAGE_SIZE);
        unsafe {
            write_volatile(bdl.add(i * 4), p as u32);
            write_volatile(bdl.add(i * 4 + 1), (p >> 32) as u32);
            write_volatile(bdl.add(i * 4 + 2), PERIOD as u32);
            write_volatile(bdl.add(i * 4 + 3), 1); // interrupt when done
        }
    }
    Some(s)
}

fn init_controller(d: &pci::Device) -> Option<Hda> {
    let Some(Bar::Memory { addr, size }) = d.bar(0) else {
        return None;
    };
    d.enable();
    let mmio = paging::map_device(addr, size.max(0x4000)).ok()?;
    let mut h = Hda {
        mmio,
        corb: frame::alloc_zeroed()?,
        rirb: frame::alloc_zeroed()?,
        corb_wp: 0,
        rirb_rp: 0,
        streams: [None, None],
        dacs: 0,
        adc: None,
        irq: super::msi::enable_msi(d),
        vendor: 0,
        base: addr,
    };
    // Reset: CRST low, then high; codecs announce themselves in STATESTS.
    h.w32(GCTL, h.r32(GCTL) & !1);
    if !wait_for(|| unsafe { read_volatile((mmio + GCTL) as *const u32) } & 1 == 0) {
        return None;
    }
    h.w32(GCTL, h.r32(GCTL) | 1);
    if !wait_for(|| unsafe { read_volatile((mmio + GCTL) as *const u32) } & 1 == 1) {
        return None;
    }
    crate::time::sleep_ms(2);
    let gcap = h.r16(GCAP) as u64;
    let (iss, oss) = ((gcap >> 8) & 0xf, (gcap >> 12) & 0xf);
    if oss == 0 {
        return None;
    }
    // Input descriptors come first, then the output ones.
    h.streams[Dir::Out as usize] = Some(new_stream(iss)?);
    if iss > 0 {
        h.streams[Dir::In as usize] = Some(new_stream(0)?);
    }
    // CORB and RIRB: 256 entries each.
    h.w8(CORBCTL, 0);
    h.w8(RIRBCTL, 0);
    h.w8(CORBSIZE, 0x2);
    h.w8(RIRBSIZE, 0x2);
    h.w32(CORBLBASE, h.corb as u32);
    h.w32(CORBUBASE, (h.corb >> 32) as u32);
    h.w32(RIRBLBASE, h.rirb as u32);
    h.w32(RIRBUBASE, (h.rirb >> 32) as u32);
    h.w16(CORBRP, 1 << 15);
    wait_for(|| unsafe { read_volatile((mmio + CORBRP) as *const u16) } & 1 << 15 != 0);
    h.w16(CORBRP, 0);
    wait_for(|| unsafe { read_volatile((mmio + CORBRP) as *const u16) } & 1 << 15 == 0);
    h.w16(CORBWP, 0);
    h.w16(RIRBWP, 1 << 15);
    h.w16(RINTCNT, 0xff);
    h.w8(CORBCTL, 1 << 1);
    h.w8(RIRBCTL, 1 << 1);
    let codecs = h.r16(STATESTS);
    for cad in 0..15 {
        if codecs & 1 << cad != 0 {
            h.configure_codec(cad);
        }
    }
    if h.dacs == 0 {
        return None;
    }
    if h.streams[Dir::In as usize].is_none() {
        h.adc = None;
    }
    Some(h)
}

/// Finds the first HD Audio controller (PCI class 04, subclass 03).
pub fn init() {
    for d in pci::devices() {
        if d.class != 0x04 || d.subclass != 0x03 {
            continue;
        }
        match init_controller(&d) {
            Some(h) => {
                crate::info!(
                    "hda: {:04x}:{:04x} at {:#x}, codec {:08x}, {} DAC(s), {}",
                    d.vendor,
                    d.device,
                    h.base,
                    h.vendor,
                    h.dacs,
                    if h.adc.is_some() {
                        "records"
                    } else {
                        "no input"
                    }
                );
                *HDA.lock() = Some(h);
                return;
            }
            None => crate::warn!("hda: {:04x}:{:04x}: no usable codec", d.vendor, d.device),
        }
    }
}
