//! Intel's gigabit network cards: the 8254x (e1000; also what VirtualBox
//! and VMware give a virtual machine), the 8257x and the network part of
//! Intel's chipsets (e1000e: I217, I218, I219), and the 82576, I350, I210
//! and I211 (igb).
//!
//! All of them still understand the first generation's registers, and all
//! but the last group are given its descriptors too (those get the
//! "advanced" ones): one receive and one transmit ring, no offloads. The MAC address is the one the card (or the
//! firmware) loaded into the first receive address register. The PHY
//! negotiates its link by itself; it is told to start if it does not.
//!
//! Tested on what QEMU emulates (82540EM, 82574L, 82576), not on the
//! chipset parts.

use super::msi::Irq;
use super::pci::{self, Bar};
use crate::mm::{frame, paging, phys_to_virt};
use crate::net::iface::NetDevice;
use crate::sync::SpinLock;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

const INTEL: u16 = 0x8086;

mod reg {
    pub const CTRL: usize = 0x0;
    pub const STATUS: usize = 0x8;
    pub const MDIC: usize = 0x20;
    pub const ICR: usize = 0xc0;
    pub const IMS: usize = 0xd0;
    pub const IMC: usize = 0xd8;
    pub const RCTL: usize = 0x100;
    pub const TCTL: usize = 0x400;
    pub const TIPG: usize = 0x410;
    pub const EXTCNF_CTRL: usize = 0xf00;
    pub const RX: usize = 0x2800;
    pub const TX: usize = 0x3800;
    // From RX or TX.
    pub const BASE_LOW: usize = 0x0;
    pub const BASE_HIGH: usize = 0x4;
    pub const LENGTH: usize = 0x8;
    pub const HEAD: usize = 0x10;
    pub const TAIL: usize = 0x18;
    pub const SPLIT: usize = 0xc;
    pub const DCTL: usize = 0x28;
    pub const IVAR: usize = 0x1700;
    pub const RAL: usize = 0x5400;
    pub const RAH: usize = 0x5404;
}

const CTRL_FD: u32 = 1; // full duplex
const CTRL_SLU: u32 = 1 << 6; // set link up
const CTRL_RST: u32 = 1 << 26;
const RAH_VALID: u32 = 1 << 31;
/// Receive timer, descriptors running out, overrun, link change.
const INTERRUPTS: u32 = 1 << 7 | 1 << 4 | 1 << 6 | 1 << 2;

const DONE: u8 = 1;
const END_OF_PACKET: u8 = 2;
/// End of packet, insert the checksum of the frame, report when done
/// (the same bits in both formats).
const TX_COMMAND: u8 = 1 | 2 | 8;

/// Descriptors in a ring: one page of them.
const RING: usize = 256;
/// Received frames are at most this long (a buffer's size).
const BUFFER: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    /// PCI and PCI-X cards.
    E1000,
    /// PCI Express cards.
    E1000e,
    /// The part in the chipset, whose PHY it shares with the firmware.
    Pch,
    /// Several queues; each has to be switched on.
    Igb,
}

fn family(device: u16) -> Option<Family> {
    Some(match device {
        // 82540 to 82547.
        0x1004 | 0x1008..=0x1019 | 0x101d | 0x101e | 0x1026..=0x1028 => Family::E1000,
        0x1075..=0x107c | 0x108a | 0x1099 | 0x10b5 => Family::E1000,
        // 82571, 82572, 82573, 82574, 82583.
        0x105e..=0x1060 | 0x107d..=0x107f | 0x108b | 0x108c | 0x109a => Family::E1000e,
        0x10a4 | 0x10a5 | 0x10b9 | 0x10bc | 0x10d3 | 0x10d5 | 0x10d9 | 0x10da => Family::E1000e,
        0x10f6 | 0x150c => Family::E1000e,
        // I217, I218.
        0x153a | 0x153b | 0x155a | 0x1559 | 0x15a0..=0x15a3 => Family::Pch,
        // I219, from the 100-series chipsets on.
        0x156f | 0x1570 | 0x15b7..=0x15be | 0x15d6..=0x15d8 | 0x15e3 => Family::Pch,
        0x15df..=0x15e2 | 0x0d4c..=0x0d4f | 0x0d53 | 0x0d55 => Family::Pch,
        0x15f4 | 0x15f5 | 0x15f9..=0x15fc | 0x1a1c..=0x1a1f => Family::Pch,
        0x0dc5..=0x0dc8 | 0x550a..=0x5511 | 0x57a0 | 0x57a1 => Family::Pch,
        // 82576, I350, I210, I211.
        0x10c9 | 0x10e6 | 0x10e7 | 0x10e8 | 0x1526 | 0x150a | 0x1518 | 0x150d => Family::Igb,
        0x1521..=0x1524 | 0x1533 | 0x1536..=0x1539 | 0x157b | 0x157c => Family::Igb,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct Regs(u64);

impl Regs {
    fn read(self, r: usize) -> u32 {
        unsafe { read_volatile((self.0 + r as u64) as *const u32) }
    }
    fn write(self, r: usize, v: u32) {
        unsafe { write_volatile((self.0 + r as u64) as *mut u32, v) }
    }
}

/// A ring of descriptors, 16 bytes each.
struct Ring {
    /// The igb family's format instead of the first one.
    advanced: bool,
    descs: u64,
    bufs: Vec<u64>,
    /// The next descriptor to look at (receive) or to fill (transmit).
    next: usize,
    /// Transmit: the oldest descriptor the card may still work on.
    oldest: usize,
}

impl Ring {
    /// `RING` descriptors, two buffers to a page.
    fn new(advanced: bool) -> Option<Self> {
        let descs = frame::alloc_zeroed()?;
        let mut bufs = Vec::with_capacity(RING);
        for _ in 0..RING / 2 {
            let page = frame::alloc_zeroed()?;
            bufs.extend([page, page + BUFFER as u64]);
        }
        Some(Ring {
            advanced,
            descs,
            bufs,
            next: 0,
            oldest: 0,
        })
    }

    fn desc(&self, i: usize) -> *mut u8 {
        phys_to_virt(self.descs + i as u64 * 16)
    }

    fn word(&self, i: usize, at: usize) -> u32 {
        let v = unsafe { read_volatile(self.desc(i).add(at).cast::<u32>()) };
        fence(Ordering::SeqCst);
        v
    }

    fn sent(&self, i: usize) -> bool {
        self.word(i, 12) as u8 & DONE != 0
    }

    fn received(&self, i: usize) -> bool {
        self.word(i, if self.advanced { 8 } else { 12 }) as u8 & DONE != 0
    }

    /// The length of the frame received in `i`, if it is a good one.
    fn frame_len(&self, i: usize) -> Option<usize> {
        let (a, b) = (self.word(i, 8), self.word(i, 12));
        // Errors: of the checksums (IP's and TCP's) the stack finds itself.
        let (len, status, bad) = if self.advanced {
            (b & 0xffff, a, a >> 24 & 0x9f)
        } else {
            (a & 0xffff, b, b >> 8 & 0x97)
        };
        let good = status as u8 & END_OF_PACKET != 0 && bad == 0 && len as usize <= BUFFER;
        good.then_some(len as usize)
    }

    fn write(&self, i: usize, a: u32, b: u32) {
        let d = self.desc(i);
        unsafe {
            write_volatile(d.cast::<u64>(), self.bufs[i]);
            write_volatile(d.add(8).cast::<u32>(), a);
            write_volatile(d.add(12).cast::<u32>(), b);
        }
        fence(Ordering::SeqCst);
    }

    /// Buffer `i` is there to receive.
    fn offer(&self, i: usize) {
        self.write(i, 0, 0);
    }

    /// Buffer `i` is a frame of `len` bytes to send.
    fn submit(&self, i: usize, len: usize) {
        let a = len as u32 | (TX_COMMAND as u32) << 24;
        if self.advanced {
            // A data descriptor, and the length of all the data.
            self.write(i, a | 3 << 20 | 1 << 29, (len as u32) << 14);
        } else {
            self.write(i, a, 0);
        }
    }

    /// Tells the card where the ring is; it is empty then.
    fn attach(&self, regs: Regs, at: usize) {
        regs.write(at + reg::BASE_LOW, self.descs as u32);
        regs.write(at + reg::BASE_HIGH, (self.descs >> 32) as u32);
        regs.write(at + reg::LENGTH, (RING * 16) as u32);
        regs.write(at + reg::HEAD, 0);
        regs.write(at + reg::TAIL, 0);
    }
}

pub struct E1000 {
    regs: Regs,
    mac: [u8; 6],
    rx: SpinLock<Ring>,
    tx: SpinLock<Ring>,
    irq: Option<&'static Irq>,
}

impl NetDevice for E1000 {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn send(&self, frame: &[u8]) {
        if frame.len() > BUFFER {
            return;
        }
        let mut tx = self.tx.lock();
        while tx.oldest != tx.next && tx.sent(tx.oldest) {
            tx.oldest = (tx.oldest + 1) % RING;
        }
        let i = tx.next;
        let after = (i + 1) % RING;
        if after == tx.oldest {
            return; // the card is behind (or has no link): drop
        }
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), phys_to_virt(tx.bufs[i]), frame.len());
        }
        tx.submit(i, frame.len());
        tx.next = after;
        self.regs.write(reg::TX + reg::TAIL, after as u32);
    }

    fn recv(&self) -> Option<Vec<u8>> {
        let mut rx = self.rx.lock();
        loop {
            let i = rx.next;
            if !rx.received(i) {
                return None;
            }
            let frame = rx.frame_len(i).map(|len| {
                unsafe { core::slice::from_raw_parts(phys_to_virt(rx.bufs[i]), len) }.to_vec()
            });
            rx.offer(i);
            // The descriptor before the tail is the last the card may use.
            self.regs.write(reg::RX + reg::TAIL, i as u32);
            rx.next = (i + 1) % RING;
            if frame.is_some() {
                return frame;
            }
        }
    }

    fn rx_pending(&self) -> bool {
        if self.irq.is_some() {
            // Reading the cause lets the card interrupt again; what comes
            // after it is seen below or interrupts.
            self.regs.read(reg::ICR);
        }
        let rx = self.rx.lock();
        rx.received(rx.next)
    }

    fn irq(&self) -> Option<&'static Irq> {
        self.irq
    }

    fn name(&self) -> &str {
        "e1000"
    }
}

/// Waits up to `ms` for `done`.
pub(super) fn wait(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let until = crate::time::monotonic_ns() + ms * 1_000_000;
    while crate::time::monotonic_ns() < until {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    done()
}

pub(super) fn pause(ms: u64) {
    wait(ms, || false);
}

/// Asks the firmware of a chipset part for the PHY.
fn take_phy(regs: Regs) -> bool {
    let own = 1 << 5;
    regs.write(reg::EXTCNF_CTRL, regs.read(reg::EXTCNF_CTRL) | own);
    let got = wait(100, || regs.read(reg::EXTCNF_CTRL) & own != 0);
    if !got {
        give_phy(regs);
    }
    got
}

fn give_phy(regs: Regs) {
    regs.write(reg::EXTCNF_CTRL, regs.read(reg::EXTCNF_CTRL) & !(1 << 5));
}

/// Reads register `r` of PHY `phy`, or writes `value` to it.
fn phy(regs: Regs, phy: u32, r: u32, value: Option<u16>) -> Option<u16> {
    let (ready, error) = (1 << 28, 1 << 30);
    let command = match value {
        Some(v) => 1 << 26 | v as u32,
        None => 2 << 26,
    };
    regs.write(reg::MDIC, command | phy << 21 | r << 16);
    let mut got = 0;
    wait(2, || {
        got = regs.read(reg::MDIC);
        got & ready != 0
    });
    (got & (ready | error) == ready).then_some(got as u16)
}

/// Gets a link under way if there is none: wakes the PHY and has it
/// negotiate. The link comes up later.
fn start_link(regs: Regs, family: Family) {
    let up = || regs.read(reg::STATUS) & 1 << 1 != 0;
    if wait(20, up) || (family == Family::Pch && !take_phy(regs)) {
        return;
    }
    for address in [1, 2] {
        let id = phy(regs, address, 2, None);
        if id.is_some_and(|id| id != 0 && id != 0xffff) {
            // Its control register: negotiation on, start again.
            phy(regs, address, 0, Some(1 << 12 | 1 << 9));
            break;
        }
    }
    if family == Family::Pch {
        give_phy(regs);
    }
}

fn setup(d: &pci::Device, family: Family) -> Result<E1000, &'static str> {
    d.enable();
    let Some(Bar::Memory { addr, size }) = d.bar(0) else {
        return Err("no registers");
    };
    let regs = Regs(paging::map_device(addr, size).map_err(|_| "cannot map the registers")?);

    let (low, high) = (regs.read(reg::RAL), regs.read(reg::RAH));
    // Quiet first: no interrupts, no DMA, then the reset.
    regs.write(reg::IMC, !0);
    regs.write(reg::RCTL, 0);
    regs.write(reg::TCTL, 1 << 3);
    pause(10);
    // (The reset gives it back.)
    if family == Family::Pch && !take_phy(regs) {
        return Err("the firmware does not share the PHY");
    }
    regs.write(reg::CTRL, regs.read(reg::CTRL) | CTRL_RST);
    pause(20); // (registers must not be read right after it)
    if !wait(100, || regs.read(reg::CTRL) & CTRL_RST == 0) {
        return Err("the reset does not end");
    }
    regs.write(reg::IMC, !0);
    regs.read(reg::ICR);

    // The reset loads the address again, unless the firmware had set it.
    if high & RAH_VALID != 0 {
        regs.write(reg::RAL, low);
        regs.write(reg::RAH, high);
    }
    let (low, high) = (regs.read(reg::RAL), regs.read(reg::RAH));
    let (l, h) = (low.to_le_bytes(), high.to_le_bytes());
    let mac = [l[0], l[1], l[2], l[3], h[0], h[1]];
    if high & RAH_VALID == 0 || mac == [0; 6] || mac[0] & 1 != 0 {
        return Err("no MAC address");
    }

    let igb = family == Family::Igb;
    let rx = Ring::new(igb).ok_or("out of memory")?;
    let tx = Ring::new(igb).ok_or("out of memory")?;
    regs.write(reg::CTRL, regs.read(reg::CTRL) | CTRL_SLU | CTRL_FD);
    start_link(regs, family);

    tx.attach(regs, reg::TX);
    let control = regs.read(reg::TX + reg::DCTL);
    regs.write(
        reg::TX + reg::DCTL,
        match family {
            Family::Igb => control | 1 << 25,
            // Write finished descriptors back one by one, counted in
            // descriptors; bit 22 is to be set on these.
            Family::E1000e | Family::Pch => control & !0x003f_0000 | 0x0141_0000,
            Family::E1000 => control,
        },
    );
    // The gaps between frames the manuals give, for copper.
    regs.write(
        reg::TIPG,
        if family == Family::E1000 {
            10 | 8 << 10 | 6 << 20
        } else {
            8 | 8 << 10 | 6 << 20
        },
    );
    // On, short frames padded, collision threshold and distance.
    regs.write(reg::TCTL, 1 << 1 | 1 << 3 | 15 << 4 | 63 << 12);

    for i in 0..RING {
        rx.offer(i);
    }
    rx.attach(regs, reg::RX);
    if igb {
        // Advanced descriptors with one buffer of 2 KiB each; the first
        // queues interrupt.
        regs.write(reg::RX + reg::SPLIT, 1 << 25 | 2);
        regs.write(reg::IVAR, 0x8080);
        // (With the queue on before its tail moves.)
        let at = reg::RX + reg::DCTL;
        regs.write(at, regs.read(at) | 1 << 25);
        wait(10, || regs.read(at) & 1 << 25 != 0);
    }
    // On, all multicast, broadcast, 2 KiB buffers, without the checksum.
    regs.write(reg::RCTL, 1 << 1 | 1 << 4 | 1 << 15 | 1 << 26);
    regs.write(reg::RX + reg::TAIL, RING as u32 - 1);

    let irq = super::msi::enable_msi(d);
    if irq.is_some() {
        regs.write(reg::IMS, INTERRUPTS);
    }
    Ok(E1000 {
        regs,
        mac,
        rx: SpinLock::new(rx),
        tx: SpinLock::new(tx),
        irq,
    })
}

/// Finds Intel's network cards and gives them to the network stack.
pub fn init() {
    for d in pci::devices() {
        if d.vendor != INTEL || d.class != 2 {
            continue;
        }
        let Some(family) = family(d.device) else {
            continue;
        };
        match setup(&d, family) {
            Ok(dev) => {
                crate::net::iface::add_ethernet(Arc::new(dev));
            }
            Err(e) => crate::warn!("e1000 {:04x} at {:?}: {e}", d.device, d.addr),
        }
    }
}
