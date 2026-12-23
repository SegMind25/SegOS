//! Realtek's wired network cards, which most PCs that have no Intel one
//! have: the RTL8168, 8111 and 8411 (gigabit), 8101, 8102, 8105, 8106 and
//! 8107 (100 megabit; the same device, 8136), the PCI cards 8169 and 8110,
//! and the 8139C+.
//!
//! All have the 8139C+'s way of working: a receive and a transmit ring of
//! 16-byte descriptors that say who owns them. No offloads. The PHY
//! negotiates its link by itself with what it holds at power-up; Realtek's
//! corrections to it (which Linux loads) are not there.
//!
//! Tested on the 8139C+ QEMU emulates, not on the others.

use super::e1000::{pause, wait};
use super::msi::Irq;
use super::pci::{self, Bar};
use crate::mm::{frame, paging, phys_to_virt};
use crate::net::iface::NetDevice;
use crate::sync::SpinLock;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

const REALTEK: u16 = 0x10ec;

mod reg {
    /// The MAC address, six bytes.
    pub const ID: usize = 0x00;
    /// Which multicast groups to receive, 64 bits.
    pub const MULTICAST: usize = 0x08;
    pub const TX_RING: usize = 0x20;
    pub const COMMAND: usize = 0x37;
    /// Where the 8139C+ is told that there is something to send...
    pub const POLL_8139: usize = 0xd9;
    /// ... and where the others are.
    pub const POLL: usize = 0x38;
    pub const INTERRUPT_MASK: usize = 0x3c;
    pub const INTERRUPTS: usize = 0x3e;
    pub const TX_CONFIG: usize = 0x40;
    pub const RX_CONFIG: usize = 0x44;
    pub const LOCK: usize = 0x50;
    pub const PHY: usize = 0x60;
    pub const PHY_POWER: usize = 0x6f;
    pub const EXTENDED_DATA: usize = 0x70;
    pub const EXTENDED: usize = 0x74;
    pub const OCP: usize = 0xb0;
    pub const PHY_OCP: usize = 0xb8;
    /// Which processor (the driver's or the card's own) has the card.
    pub const OWNER: usize = 0xd3;
    pub const RX_MAX: usize = 0xda;
    pub const PLUS_COMMAND: usize = 0xe0;
    pub const MITIGATE: usize = 0xe2;
    pub const RX_RING: usize = 0xe4;
    pub const TX_MAX: usize = 0xec;
    pub const MISC: usize = 0xf0;
}

const RESET: u8 = 0x10;
const RX_ON: u8 = 0x08;
const TX_ON: u8 = 0x04;
const UNLOCK: u8 = 0xc0;
/// Received, received badly, out of descriptors, link, out of room.
const WANTED: u16 = 0x01 | 0x02 | 0x10 | 0x20 | 0x40;

// The first word of a descriptor.
const OWN: u32 = 1 << 31; // the card's
const END: u32 = 1 << 30; // the ring's last
const WHOLE: u32 = 3 << 28; // first and last part of a frame

/// Descriptors in a ring: the 8139C+ takes 64 at most, the others 1024.
const RING: usize = 256;
const RING_8139: usize = 64;
const BUFFER: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Family {
    /// 8139C+.
    Plus,
    /// The PCI cards 8169 and 8110.
    Pci,
    /// PCI Express.
    Express,
    /// The same from the 8168G and 8107 on: they start with the receiver
    /// shut and the card's own processor in charge.
    Late,
}

#[derive(Clone, Copy)]
struct Regs(u64);

impl Regs {
    fn read<T>(self, r: usize) -> T {
        unsafe { read_volatile((self.0 + r as u64) as *const T) }
    }
    fn write<T>(self, r: usize, v: T) {
        unsafe { write_volatile((self.0 + r as u64) as *mut T, v) }
    }
    fn write64(self, r: usize, v: u64) {
        // (The high half first, as Realtek asks.)
        self.write(r + 4, (v >> 32) as u32);
        self.write(r, v as u32);
    }
}

struct Ring {
    descs: u64,
    bufs: Vec<u64>,
    /// The next descriptor to look at (receive) or to fill (transmit).
    next: usize,
}

impl Ring {
    fn new(size: usize) -> Option<Ring> {
        let descs = frame::alloc_zeroed()?;
        let mut bufs = Vec::with_capacity(size);
        for _ in 0..size / 2 {
            let page = frame::alloc_zeroed()?;
            bufs.extend([page, page + BUFFER as u64]);
        }
        Some(Ring {
            descs,
            bufs,
            next: 0,
        })
    }

    fn after(&self, i: usize) -> usize {
        (i + 1) % self.bufs.len()
    }

    fn desc(&self, i: usize) -> *mut u32 {
        phys_to_virt(self.descs + i as u64 * 16).cast()
    }

    fn status(&self, i: usize) -> u32 {
        let v = unsafe { read_volatile(self.desc(i)) };
        fence(Ordering::SeqCst);
        v
    }

    /// Gives descriptor `i`, with a buffer of `len` bytes, to the card.
    fn give(&self, i: usize, len: usize, flags: u32) {
        let d = self.desc(i);
        let end = if self.after(i) == 0 { END } else { 0 };
        unsafe {
            write_volatile(d.add(1), 0);
            write_volatile(d.add(2).cast::<u64>(), self.bufs[i]);
            fence(Ordering::SeqCst);
            write_volatile(d, OWN | end | flags | len as u32);
        }
        fence(Ordering::SeqCst);
    }
}

struct Realtek {
    regs: Regs,
    family: Family,
    mac: [u8; 6],
    rx: SpinLock<Ring>,
    tx: SpinLock<Ring>,
    irq: Option<&'static Irq>,
}

impl NetDevice for Realtek {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn send(&self, frame: &[u8]) {
        if frame.len() > BUFFER {
            return;
        }
        let mut tx = self.tx.lock();
        let i = tx.next;
        if tx.status(i) & OWN != 0 {
            return; // the card is behind (or has no link): drop
        }
        // Not every one of them fills short frames up.
        let len = frame.len().max(60);
        let to: *mut u8 = phys_to_virt(tx.bufs[i]);
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), to, frame.len());
            core::ptr::write_bytes(to.add(frame.len()), 0, len - frame.len());
        }
        tx.give(i, len, WHOLE);
        tx.next = tx.after(i);
        let poll = match self.family {
            Family::Plus => reg::POLL_8139,
            _ => reg::POLL,
        };
        self.regs.write(poll, 0x40u8);
    }

    fn recv(&self) -> Option<Vec<u8>> {
        let mut rx = self.rx.lock();
        loop {
            let i = rx.next;
            let status = rx.status(i);
            if status & OWN != 0 {
                return None;
            }
            let (bad, mask) = match self.family {
                Family::Plus => (1 << 20, 0x1fff),
                _ => (1 << 21, 0x3fff),
            };
            // (With the checksum of the frame, four bytes.)
            let len = (status & mask) as usize;
            let good = status & WHOLE == WHOLE && status & bad == 0;
            let frame = (good && (18..=BUFFER).contains(&len)).then(|| {
                let from: *mut u8 = phys_to_virt(rx.bufs[i]);
                unsafe { core::slice::from_raw_parts(from, len - 4) }.to_vec()
            });
            rx.give(i, BUFFER, 0);
            rx.next = rx.after(i);
            if frame.is_some() {
                return frame;
            }
        }
    }

    fn rx_pending(&self) -> bool {
        if self.irq.is_some() {
            // Clearing the causes lets the card interrupt again; what
            // comes after it is seen below or interrupts.
            let causes = self.regs.read::<u16>(reg::INTERRUPTS);
            self.regs.write(reg::INTERRUPTS, causes);
        }
        let rx = self.rx.lock();
        rx.status(rx.next) & OWN == 0
    }

    fn irq(&self) -> Option<&'static Irq> {
        self.irq
    }

    fn name(&self) -> &str {
        "realtek"
    }
}

/// Changes bits of a register of the inner bus.
fn ocp(regs: Regs, r: u32, clear: u32, set: u32) {
    regs.write(reg::OCP, r << 15);
    let v = regs.read::<u32>(reg::OCP) & 0xffff;
    regs.write(reg::OCP, 1 << 31 | r << 15 | (v & !clear | set));
}

/// Writes an extended register.
fn extended(regs: Regs, r: u32, v: u32) {
    regs.write(reg::EXTENDED_DATA, v);
    regs.write(reg::EXTENDED, 1u32 << 31 | 0xf << 12 | r);
    wait(10, || regs.read::<u32>(reg::EXTENDED) & 1 << 31 == 0);
}

/// Takes a late card from its own processor, with the receiver shut.
fn take(regs: Regs) {
    let ready = || regs.read::<u8>(reg::OWNER) & 1 << 1 != 0;
    regs.write(reg::MISC, regs.read::<u32>(reg::MISC) | 1 << 19);
    regs.write(
        reg::COMMAND,
        regs.read::<u8>(reg::COMMAND) & !(RX_ON | TX_ON),
    );
    pause(2);
    regs.write(reg::OWNER, regs.read::<u8>(reg::OWNER) & !(1 << 7));
    ocp(regs, 0xe8de, 1 << 14, 0);
    wait(50, ready);
    ocp(regs, 0xe8de, 0, 1 << 15);
    wait(50, ready);
}

/// Wakes the PHY and has it negotiate; the link comes up later.
fn start_link(regs: Regs, family: Family) {
    let control = 1 << 12 | 1 << 9;
    match family {
        // Its PHY is on at power-up.
        Family::Plus => {}
        Family::Late => {
            regs.write(reg::PHY_POWER, regs.read::<u8>(reg::PHY_POWER) | 0xc0);
            regs.write(reg::PHY_OCP, 1u32 << 31 | 0xa400 << 15 | control);
            wait(5, || regs.read::<u32>(reg::PHY_OCP) & 1 << 31 == 0);
        }
        _ => {
            if family == Family::Express {
                regs.write(reg::PHY_POWER, regs.read::<u8>(reg::PHY_POWER) | 0x80);
            }
            // (Register 0 of the PHY.)
            regs.write(reg::PHY, 1u32 << 31 | control);
            wait(5, || regs.read::<u32>(reg::PHY) & 1 << 31 == 0);
        }
    }
}

fn setup(d: &pci::Device) -> Result<Realtek, &'static str> {
    d.enable();
    let memory = |n| match d.bar(n) {
        Some(Bar::Memory { addr, size }) if size >= 256 => Some((addr, size)),
        _ => None,
    };
    let (addr, size) = memory(1).or_else(|| memory(2)).ok_or("no registers")?;
    let regs = Regs(paging::map_device(addr, size).map_err(|_| "cannot map the registers")?);

    // Awake (D0), and without the link's power saving, which loses
    // interrupts on several of them.
    if let Some(&cap) = d.capabilities(0x01).first() {
        d.addr.write16(cap + 4, d.addr.read16(cap + 4) & !3);
        pause(10);
    }
    if let Some(&cap) = d.capabilities(0x10).first() {
        d.addr.write16(cap + 0x10, d.addr.read16(cap + 0x10) & !3);
    }

    // The kind of chip is in the transmit configuration.
    let chip = regs.read::<u32>(reg::TX_CONFIG) >> 20 & 0xfcf;
    let family = match d.device {
        0x8139 => Family::Plus,
        0x8168 | 0x8136 | 0x8161 | 0x8162 if chip >= 0x4c0 => Family::Late,
        0x8168 | 0x8136 | 0x8161 | 0x8162 => Family::Express,
        _ => Family::Pci,
    };
    let mac: [u8; 6] = core::array::from_fn(|i| regs.read(reg::ID + i));
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err("no MAC address");
    }

    regs.write(reg::INTERRUPT_MASK, 0u16);
    regs.write(reg::INTERRUPTS, !0u16);
    if family == Family::Late {
        take(regs);
    }
    regs.write(reg::COMMAND, RESET);
    if !wait(100, || regs.read::<u8>(reg::COMMAND) & RESET == 0) {
        return Err("the reset does not end");
    }

    let size = match family {
        Family::Plus => RING_8139,
        _ => RING,
    };
    let rx = Ring::new(size).ok_or("out of memory")?;
    let tx = Ring::new(size).ok_or("out of memory")?;
    for i in 0..size {
        rx.give(i, BUFFER, 0);
    }
    // (The ring's end is told by the descriptor: a card that looks ahead
    // must not run past it.)
    unsafe { write_volatile(tx.desc(size - 1), END) };

    regs.write(reg::LOCK, UNLOCK);
    for half in [4, 0] {
        // In case the reset lost what the firmware had set; whole words.
        let b = |i: usize| mac.get(half + i).copied().unwrap_or(0);
        let word = u32::from_le_bytes([b(0), b(1), b(2), b(3)]);
        regs.write(reg::ID + half, word);
    }
    let old = regs.read::<u16>(reg::PLUS_COMMAND);
    regs.write(
        reg::PLUS_COMMAND,
        match family {
            // Both rings on.
            Family::Plus => 3,
            // Long PCI transfers.
            Family::Pci => old & 0x2003 | 1 << 3,
            // No checksums, no VLAN tags taken off.
            _ => old & 0x2003,
        },
    );
    if family != Family::Plus {
        regs.write(reg::MITIGATE, 0u16);
        regs.write(reg::RX_MAX, BUFFER as u16);
        regs.write(reg::TX_MAX, 0x3bu8);
    }
    if family == Family::Late {
        // How the card divides its memory.
        extended(regs, 0xc8, 0x08 << 16 | 0x10);
        extended(regs, 0xe8, 0x02 << 16 | 0x06);
        regs.write(reg::MISC, regs.read::<u32>(reg::MISC) & !(1 << 19));
    }
    regs.write64(reg::RX_RING, rx.descs);
    regs.write64(reg::TX_RING, tx.descs);

    regs.write(reg::COMMAND, RX_ON | TX_ON);
    // Longest bursts; ours, broadcast and all multicast.
    let accept = 7 << 8 | 1 << 1 | 1 << 2 | 1 << 3;
    regs.write::<u32>(
        reg::RX_CONFIG,
        match family {
            Family::Plus | Family::Pci => accept | 7 << 13,
            Family::Express => accept | 1 << 15,
            Family::Late => accept | 1 << 15 | 1 << 11,
        },
    );
    // The standard gap; late ones fill their memory by themselves.
    let auto = if family == Family::Late { 1 << 7 } else { 0 };
    regs.write::<u32>(reg::TX_CONFIG, 3 << 24 | 7 << 8 | auto);
    regs.write64(reg::MULTICAST, !0);
    regs.write(reg::LOCK, 0u8);
    start_link(regs, family);

    let irq = super::msi::enable_msi(d);
    if irq.is_some() {
        regs.write(reg::INTERRUPT_MASK, WANTED);
    }
    crate::info!("realtek: {:04x}, chip {chip:03x}", d.device);
    Ok(Realtek {
        regs,
        family,
        mac,
        rx: SpinLock::new(rx),
        tx: SpinLock::new(tx),
        irq,
    })
}

/// Finds Realtek's network cards and gives them to the network stack.
pub fn init() {
    for d in pci::devices() {
        let ours = match (d.vendor, d.device) {
            // (Older 8139s have the same number and no such rings.)
            (REALTEK, 0x8139) => d.addr.read8(0x08) >= 0x20,
            (REALTEK, 0x8136 | 0x8161 | 0x8162 | 0x8167 | 0x8168 | 0x8169) => true,
            _ => false,
        };
        if !ours || d.class != 2 {
            continue;
        }
        match setup(&d) {
            Ok(dev) => {
                crate::net::iface::add_ethernet(Arc::new(dev));
            }
            Err(e) => crate::warn!("realtek {:04x} at {:?}: {e}", d.device, d.addr),
        }
    }
}
