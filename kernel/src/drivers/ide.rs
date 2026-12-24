//! IDE: what disks and CD/DVD drives were connected to before SATA. PCs
//! with UEFI hardly have it any more, but virtual machines do: VirtualBox
//! puts the CD drive there.
//!
//! A controller has two channels (cables) with two devices each. Commands
//! go through I/O ports; the controller moves the data itself (bus master
//! DMA) if it can, otherwise this does, word by word. One command at a
//! time on a channel, completion polled, data through bounce pages.

use super::ata::{self, ATA_IDENTIFY, ATA_PACKET, COMMAND_TIMEOUT_MS, Link, MAX_PAGES, PAGE, poll};
use super::pci::{self, Bar};
use crate::abi::{Errno, KResult};
use crate::hal::x86;
use crate::mm::{frame, phys_to_virt};
use crate::sync::Mutex;
use alloc::format;
use alloc::sync::Arc;
use core::ptr::write_volatile;
use core::sync::atomic::{Ordering, fence};

// Registers of a channel, from its first port.
const DATA: u16 = 0;
const FEATURES: u16 = 1;
const COUNT: u16 = 2;
const LBA_LOW: u16 = 3;
const LBA_MID: u16 = 4;
const LBA_HIGH: u16 = 5;
const DEVICE: u16 = 6;
const COMMAND: u16 = 7;
const STATUS: u16 = 7;

const BUSY: u8 = 1 << 7;
const FAULT: u8 = 1 << 5;
const REQUEST: u8 = 1 << 3;
const ERROR: u8 = 1 << 0;

/// The control register: no interrupts, a reset of both devices.
const NO_INTERRUPTS: u8 = 1 << 1;
const RESET: u8 = 1 << 2;

// The bus master's registers of a channel.
const BM_COMMAND: u16 = 0;
const BM_STATUS: u16 = 2;
const BM_TABLE: u16 = 4;
const BM_START: u8 = 1 << 0;
const BM_TO_MEMORY: u8 = 1 << 3;
const BM_ERROR: u8 = 1 << 1;
const BM_INTERRUPT: u8 = 1 << 2;

const ATA_IDENTIFY_PACKET: u8 = 0xa1;
// The commands without DMA for those with it.
const ATA_READ: u8 = 0x20;
const ATA_READ_EXT: u8 = 0x24;
const ATA_WRITE: u8 = 0x30;
const ATA_WRITE_EXT: u8 = 0x34;

struct Channel {
    ports: u16,
    control: u16,
    /// The bus master's registers, if there is one.
    master: Option<u16>,
    /// The table for it: one entry for each page.
    table: u64,
    pages: [u64; MAX_PAGES],
}

fn out(port: u16, v: u8) {
    // SAFETY: a port of this controller's.
    unsafe { x86::outb(port, v) }
}

fn inp(port: u16) -> u8 {
    // SAFETY: as above.
    unsafe { x86::inb(port) }
}

impl Channel {
    fn status(&self) -> u8 {
        // Reading the control port does not end an interrupt.
        inp(self.control)
    }

    /// 400 ns, in which the status may still be the one before.
    fn settle(&self) {
        for _ in 0..4 {
            self.status();
        }
    }

    /// Waits until the device is not busy; its status.
    fn idle(&self, timeout_ms: u64) -> KResult<u8> {
        let mut s = 0;
        let done = poll(timeout_ms, || {
            s = self.status();
            s & BUSY == 0
        });
        if done { Ok(s) } else { Err(Errno::EIO) }
    }

    fn select(&self, second: bool, device: u8) -> KResult<()> {
        self.idle(COMMAND_TIMEOUT_MS)?;
        out(self.ports + DEVICE, 0xa0 | device | (second as u8) << 4);
        self.settle();
        self.idle(COMMAND_TIMEOUT_MS)?;
        Ok(())
    }

    fn reset(&self) {
        out(self.control, NO_INTERRUPTS | RESET);
        crate::time::sleep_ms(1);
        out(self.control, NO_INTERRUPTS);
        crate::time::sleep_ms(5);
        let _ = self.idle(COMMAND_TIMEOUT_MS);
    }

    /// Tells the bus master where `bytes` go, and its registers.
    fn prepare(&self, bytes: usize, write: bool) -> Option<u16> {
        let master = self.master.filter(|_| bytes > 0)?;
        let table = phys_to_virt(self.table).cast::<u32>();
        let count = bytes.div_ceil(PAGE);
        for (i, &page) in self.pages.iter().enumerate().take(count) {
            let n = (bytes - i * PAGE).min(PAGE) as u32;
            let last = if i + 1 == count { 1 << 31 } else { 0 };
            // SAFETY: the table's page has room for them all.
            unsafe {
                write_volatile(table.add(2 * i), page as u32);
                write_volatile(table.add(2 * i + 1), n | last);
            }
        }
        fence(Ordering::SeqCst);
        out(master + BM_COMMAND, if write { 0 } else { BM_TO_MEMORY });
        out(master + BM_STATUS, BM_ERROR | BM_INTERRUPT);
        // SAFETY: as in `out`.
        unsafe { x86::outl(master + BM_TABLE, self.table as u32) };
        Some(master)
    }

    /// Lets the bus master move the data; waits for the device's end.
    fn run(&self, master: u16) -> KResult<()> {
        let way = inp(master + BM_COMMAND);
        out(master + BM_COMMAND, way | BM_START);
        self.settle();
        let done = self.idle(COMMAND_TIMEOUT_MS);
        // What is under way arrives before this ends.
        let bus = inp(master + BM_STATUS);
        out(master + BM_COMMAND, way);
        out(master + BM_STATUS, BM_ERROR | BM_INTERRUPT);
        fence(Ordering::SeqCst);
        let s = done?;
        inp(self.ports + STATUS);
        if s & (ERROR | FAULT | REQUEST) != 0 || bus & BM_ERROR != 0 {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    /// Moves `bytes` word by word, in as many pieces as the device makes.
    /// `size` tells a piece's.
    fn by_hand(&self, bytes: usize, write: bool, size: impl Fn() -> usize) -> KResult<()> {
        let mut at = 0;
        loop {
            self.settle();
            let s = self.idle(COMMAND_TIMEOUT_MS)?;
            if s & (ERROR | FAULT) != 0 {
                return Err(Errno::EIO);
            }
            if s & REQUEST == 0 {
                inp(self.ports + STATUS);
                return if at >= bytes { Ok(()) } else { Err(Errno::EIO) };
            }
            for _ in 0..size().div_ceil(2) {
                let word = (at < bytes).then(|| {
                    // SAFETY: inside the pages; `bytes` is even.
                    unsafe { phys_to_virt(self.pages[at / PAGE]).add(at % PAGE) }.cast::<u16>()
                });
                // SAFETY: as in `out`.
                unsafe {
                    if write {
                        let v = word.map_or(0, |w| w.read_volatile());
                        x86::outw(self.ports + DATA, v);
                    } else {
                        let v = x86::inw(self.ports + DATA);
                        if let Some(w) = word {
                            w.write_volatile(v);
                        }
                    }
                }
                at += 2;
            }
        }
    }

    fn command(
        &self,
        second: bool,
        cmd: u8,
        lba: u64,
        count: u16,
        bytes: usize,
        write: bool,
    ) -> KResult<()> {
        self.select(second, ata::device(cmd, lba))?;
        let identify = matches!(cmd, ATA_IDENTIFY | ATA_IDENTIFY_PACKET);
        let master = self.prepare(bytes, write).filter(|_| !identify);
        // With 48 bits, the upper halves go first.
        let halves: &[u32] = if ata::is_lba48(cmd) { &[8, 0] } else { &[0] };
        for &half in halves {
            out(self.ports + COUNT, (count >> half) as u8);
            out(self.ports + LBA_LOW, (lba >> (3 * half)) as u8);
            out(self.ports + LBA_MID, (lba >> (3 * half + 8)) as u8);
            out(self.ports + LBA_HIGH, (lba >> (3 * half + 16)) as u8);
        }
        let cmd = match cmd {
            _ if master.is_some() => cmd,
            ata::ATA_READ_DMA => ATA_READ,
            ata::ATA_READ_DMA_EXT => ATA_READ_EXT,
            ata::ATA_WRITE_DMA => ATA_WRITE,
            ata::ATA_WRITE_DMA_EXT => ATA_WRITE_EXT,
            other => other,
        };
        out(self.ports + COMMAND, cmd);
        match master {
            Some(m) => self.run(m),
            None => self.by_hand(bytes, write, || crate::block::SECTOR_SIZE),
        }
    }

    fn packet(&self, second: bool, cdb: &[u8; 12], bytes: usize) -> KResult<()> {
        self.select(second, 0)?;
        let master = self.prepare(bytes, false);
        out(self.ports + FEATURES, master.is_some() as u8);
        // The most that it hands over at once, by hand.
        let limit = bytes.min(0xf800) as u16;
        out(self.ports + LBA_MID, limit as u8);
        out(self.ports + LBA_HIGH, (limit >> 8) as u8);
        out(self.ports + COMMAND, ATA_PACKET);
        self.settle();
        let s = self.idle(COMMAND_TIMEOUT_MS)?;
        if s & (ERROR | FAULT) != 0 || s & REQUEST == 0 {
            return Err(Errno::EIO);
        }
        for w in cdb.as_chunks::<2>().0 {
            // SAFETY: as in `out`.
            unsafe { x86::outw(self.ports + DATA, u16::from_le_bytes(*w)) };
        }
        match master {
            Some(m) => self.run(m),
            None => self.by_hand(bytes, false, || {
                inp(self.ports + LBA_MID) as usize | (inp(self.ports + LBA_HIGH) as usize) << 8
            }),
        }
    }
}

/// A device: the first or second of a channel.
struct Device {
    channel: Arc<Mutex<Channel>>,
    second: bool,
    /// The channel's, which never change.
    pages: [u64; MAX_PAGES],
}

impl Device {
    fn with(&self, f: impl FnOnce(&Channel) -> KResult<()>) -> KResult<()> {
        let c = self.channel.lock();
        let r = f(&c);
        if r.is_err() && c.idle(0).is_err() {
            c.reset();
        }
        r
    }
}

impl Link for Device {
    const NAME: &'static str = "ide";

    fn command(&mut self, cmd: u8, lba: u64, count: u16, bytes: usize, write: bool) -> KResult<()> {
        self.with(|c| c.command(self.second, cmd, lba, count, bytes, write))
    }

    fn packet(&mut self, cdb: &[u8; 12], bytes: usize) -> KResult<()> {
        self.with(|c| c.packet(self.second, cdb, bytes))
    }

    fn pages(&self) -> &[u64; MAX_PAGES] {
        &self.pages
    }
}

fn setup(d: &pci::Device) -> Result<(), &'static str> {
    let port = |n| match d.bar(n) {
        Some(Bar::Io { port, .. }) => Some(port),
        _ => None,
    };
    let master = port(4).filter(|_| d.prog_if & 1 << 7 != 0);
    // A channel is where it always was, or where its BARs say.
    let old = [(0x1f0, 0x3f6), (0x170, 0x376)];
    let mut found = [None; 2];
    for n in 0..2u8 {
        let native = d.prog_if & 1 << (2 * n) != 0;
        found[n as usize] = if native {
            port(2 * n).zip(port(2 * n + 1).map(|p| p + 2))
        } else {
            Some(old[n as usize])
        };
    }
    d.enable();
    for (n, (ports, control)) in found
        .into_iter()
        .enumerate()
        .filter_map(|(n, f)| Some((n, f?)))
    {
        // Nothing there reads as all ones.
        if inp(control) == 0xff {
            continue;
        }
        let page = || frame::alloc_below(1 << 32).ok_or("out of memory");
        let mut pages = [0; MAX_PAGES];
        for p in &mut pages {
            *p = page()?;
        }
        let channel = Channel {
            ports,
            control,
            master: master.map(|m| m + 8 * n as u16),
            table: page()?,
            pages,
        };
        out(control, NO_INTERRUPTS);
        let channel = Arc::new(Mutex::new(channel));
        for second in [false, true] {
            let kind = {
                let c = channel.lock();
                // (Without a device nobody answers: not even "busy" ends.)
                let there = |cmd| {
                    c.command(second, cmd, 0, 0, crate::block::SECTOR_SIZE, false)
                        .is_ok()
                };
                match () {
                    _ if there(ATA_IDENTIFY) => Some(false),
                    _ if there(ATA_IDENTIFY_PACKET) => Some(true),
                    _ => None,
                }
            };
            let Some(cdrom) = kind else { continue };
            let device = Device {
                channel: channel.clone(),
                second,
                pages,
            };
            let place = format!("channel {n}, device {}", second as u8);
            if cdrom {
                ata::add_cdrom(device, &place);
            } else {
                ata::add_disk(device, &place);
            }
        }
    }
    Ok(())
}

pub const PCI: pci::Driver = pci::Driver {
    name: "ide",
    takes: |d| (d.class, d.subclass) == (0x01, 0x01),
    start: setup,
};
