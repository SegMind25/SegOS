//! AC '97 audio: the sound of PCs before Intel HD Audio, and what
//! VirtualBox gives a virtual machine if nobody chooses another.
//!
//! The controller has a box of registers for each stream, which goes round
//! a list of 32 buffers, here the parts of one cyclic buffer. It stops
//! after the "last valid" one, so that is kept just behind it. There are no
//! message-signalled interrupts: the mixer looks where it is instead.

use super::audio::{self, Card, Dir, RING};
use super::msi::Irq;
use super::pci::{self, Bar};
use crate::hal::x86::{inb, inl, inw, outb, outl, outw};
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use alloc::vec::Vec;

// The codec's registers (the first BAR).
const RESET: u16 = 0x00;
const MASTER: u16 = 0x02;
const HEADPHONE: u16 = 0x04;
const MICROPHONE: u16 = 0x0e;
const PCM_OUT: u16 = 0x18;
const RECORD_FROM: u16 = 0x1a;
const RECORD_GAIN: u16 = 0x1c;
const ID: u16 = 0x7c;

// A stream's registers (from its box in the second BAR).
const BUFFERS: u16 = 0x00;
const CURRENT: u16 = 0x04;
const LAST: u16 = 0x05;
const STATUS: u16 = 0x06;
const LEFT: u16 = 0x08;
const CONTROL: u16 = 0x0b;

// The controller's own.
const GLOBAL_CONTROL: u16 = 0x2c;
const GLOBAL_STATUS: u16 = 0x30;

const ENTRIES: usize = 32;
const PART: usize = RING / ENTRIES;

struct Stream {
    ports: u16,
    list: u64,
    pages: Vec<u64>,
}

struct Ac97 {
    mixer: u16,
    streams: [Stream; 2],
}

/// Waits a tenth of a second at most.
fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if cond() {
            return true;
        }
        crate::time::sleep_ms(1);
    }
    false
}

impl Stream {
    fn new(ports: u16) -> Option<Stream> {
        // Its addresses have 32 bits.
        let page = || frame::alloc_below(1 << 32);
        let s = Stream {
            ports,
            list: page()?,
            pages: (0..RING / PAGE_SIZE as usize)
                .map(|_| page())
                .collect::<Option<_>>()?,
        };
        let list = phys_to_virt(s.list).cast::<u32>();
        for i in 0..ENTRIES {
            let at = i * PART;
            let p = s.pages[at / PAGE_SIZE as usize] + at as u64 % PAGE_SIZE;
            // SAFETY: the list's page is ours, and holds 512 such entries.
            unsafe {
                list.add(2 * i).write_volatile(p as u32);
                // In samples (of one channel).
                list.add(2 * i + 1).write_volatile(PART as u32 / 2);
            }
        }
        Some(s)
    }

    fn stop(&self) {
        // SAFETY: the ports are this stream's.
        unsafe { outb(self.ports + CONTROL, 0) };
    }

    fn start(&self) {
        for &p in &self.pages {
            // SAFETY: the pages are the stream's.
            unsafe { core::ptr::write_bytes(phys_to_virt(p), 0, PAGE_SIZE as usize) };
        }
        self.stop();
        let ports = self.ports;
        // SAFETY: as above.
        unsafe {
            outb(ports + CONTROL, 1 << 1);
            for _ in 0..10_000 {
                if inb(ports + CONTROL) & 1 << 1 == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            outl(ports + BUFFERS, self.list as u32);
            outb(ports + LAST, ENTRIES as u8 - 1);
            outw(ports + STATUS, 0x1c);
            outb(ports + CONTROL, 1);
        }
    }

    fn position(&self) -> usize {
        // The entry and what is left of it have to belong together.
        let read = || unsafe { (inb(self.ports + CURRENT), inw(self.ports + LEFT)) };
        let mut now = read();
        for _ in 0..4 {
            let again = read();
            if again.0 == now.0 {
                break;
            }
            now = again;
        }
        let (entry, left) = (now.0 as usize % ENTRIES, now.1 as usize * 2);
        // SAFETY: as above.
        unsafe { outb(self.ports + LAST, ((entry + ENTRIES - 1) % ENTRIES) as u8) };
        (entry * PART + PART.saturating_sub(left)) % RING
    }
}

impl Card for Ac97 {
    fn name(&self) -> (&'static str, &'static str) {
        ("Intel AC97", "AC97")
    }
    fn base(&self) -> u64 {
        self.mixer as u64
    }
    fn irq(&self) -> Option<&'static Irq> {
        None
    }
    fn records(&self) -> bool {
        true
    }
    fn start(&mut self, dir: Dir) {
        self.streams[dir as usize].start();
    }
    fn stop(&mut self, dir: Dir) {
        self.streams[dir as usize].stop();
    }
    fn acknowledge(&mut self) -> bool {
        false
    }
    fn position(&mut self, dir: Dir) -> usize {
        self.streams[dir as usize].position()
    }
    fn pages(&self, dir: Dir) -> &[u64] {
        &self.streams[dir as usize].pages
    }
}

fn start(d: &pci::Device) -> Result<(), &'static str> {
    let ports = |n| match d.bar(n) {
        Some(Bar::Io { port, .. }) => Ok(port),
        _ => Err("no I/O ports"),
    };
    let (mixer, bus) = (ports(0)?, ports(1)?);
    d.enable();
    // SAFETY: the ports are the device's.
    let id = unsafe {
        // Out of (cold) reset, without interrupts; the codec takes a moment.
        outl(bus + GLOBAL_CONTROL, 1 << 1);
        if !wait_for(|| inl(bus + GLOBAL_STATUS) & 1 << 8 != 0) {
            return Err("its codec does not answer");
        }
        outw(mixer + RESET, 0);
        // Volumes: 0 is the loudest of the outputs that only turn down, and
        // 0x08 as it comes in for the others.
        for (register, volume) in [
            (MASTER, 0),
            (HEADPHONE, 0),
            (PCM_OUT, 0x0808),
            (MICROPHONE, 0x0008),
            (RECORD_FROM, 0),
            (RECORD_GAIN, 0),
        ] {
            outw(mixer + register, volume);
        }
        (inw(mixer + ID) as u32) << 16 | inw(mixer + ID + 2) as u32
    };
    let stream = |at| Stream::new(bus + at).ok_or("out of memory");
    crate::info!("ac97: {:04x}:{:04x}, codec {id:08x}", d.vendor, d.device);
    audio::add(Ac97 {
        mixer,
        streams: [stream(0x10)?, stream(0x00)?],
    });
    Ok(())
}

pub const PCI: pci::Driver = pci::Driver {
    name: "ac97",
    // (Others' controllers of this class have other registers.)
    takes: |d| d.vendor == 0x8086 && d.class == 0x04 && d.subclass == 0x01,
    start: |d| {
        if audio::present() {
            return Ok(());
        }
        start(d)
    },
};
