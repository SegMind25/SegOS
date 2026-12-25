//! USB: the xHCI host controller (every PC since about 2012; QEMU's
//! `qemu-xhci`), hubs, HID keyboards, mice and tablets, and mass
//! storage (`usb_storage.rs`), and network cards (`usb_net.rs`).
//!
//! The controller is taken from the firmware (USB legacy support),
//! reset, and given a device context array, a command ring and one event
//! ring. Each connected root port is reset; its device gets a slot and an
//! address, its configuration descriptor is read and the device is set
//! up by class. A hub has its ports powered and reset one by one and the
//! devices behind it are addressed through its route string, to any
//! depth. A HID interface in the boot protocol gets its interrupt IN
//! endpoint configured; a kernel thread keeps a transfer queued on each
//! such endpoint and handles the reports: keys become set-1 scan codes
//! for the PS/2 keyboard's path (evdev and the console), mouse reports
//! go to the evdev mouse. A mass storage interface (SCSI over Bulk-Only
//! Transport) gets its two bulk endpoints and becomes a disk.
//!
//! No interrupts: a thread per controller polls its event ring, and looks
//! at its ports and its hubs' for devices that come and go. A device may
//! come late at the start too: a USB 3 port takes its time after the
//! controller's reset.

use super::hid::Pointer;
use super::pci::{self, Bar};
use super::usb_list;
use super::usb_net::{self, Link};
use crate::mm::{frame, paging, phys_to_virt};
use crate::sync::{Mutex, SpinLock};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

// TRB types.
const NORMAL: u32 = 1;
const SETUP: u32 = 2;
const DATA: u32 = 3;
const STATUS: u32 = 4;
const LINK: u32 = 6;
const ENABLE_SLOT: u32 = 9;
const DISABLE_SLOT: u32 = 10;
const ADDRESS_DEVICE: u32 = 11;
const CONFIGURE_ENDPOINT: u32 = 12;
const EVALUATE_CONTEXT: u32 = 13;
const RESET_ENDPOINT: u32 = 14;
const SET_TR_DEQUEUE: u32 = 16;
const TRANSFER_EVENT: u32 = 32;
const COMMAND_COMPLETION: u32 = 33;

pub(super) const SUCCESS: u32 = 1;
const STALL: u32 = 6;
pub(super) const SHORT_PACKET: u32 = 13;

/// Endpoint types in an endpoint context.
pub(super) const EP_BULK_OUT: u32 = 2;
pub(super) const EP_INTERRUPT_IN: u32 = 7;
pub(super) const EP_BULK_IN: u32 = 6;

/// xHCI port speeds.
const FULL: u32 = 1;
const LOW: u32 = 2;
const HIGH: u32 = 3;
const SUPER: u32 = 4;

/// A ring of TRBs in one page (the last is a link back to the start).
pub(super) struct Ring {
    phys: u64,
    index: usize,
    cycle: u32,
}

const RING_TRBS: usize = 256;

impl Ring {
    pub(super) fn new() -> Option<Ring> {
        let phys = frame::alloc_zeroed()?;
        let r = Ring {
            phys,
            index: 0,
            cycle: 1,
        };
        // The link TRB, with Toggle Cycle.
        r.store(RING_TRBS - 1, phys, 0, LINK << 10 | 1 << 1);
        Some(r)
    }

    fn store(&self, i: usize, param: u64, status: u32, control: u32) {
        let t = unsafe { (phys_to_virt(self.phys) as *mut u32).add(i * 4) };
        unsafe {
            write_volatile(t, param as u32);
            write_volatile(t.add(1), (param >> 32) as u32);
            write_volatile(t.add(2), status);
            core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
            write_volatile(t.add(3), control);
        }
    }

    /// Queues a TRB (the cycle bit is added); returns its address.
    fn push(&mut self, param: u64, status: u32, control: u32) -> u64 {
        let at = self.phys + self.index as u64 * 16;
        self.store(self.index, param, status, control | self.cycle);
        self.index += 1;
        if self.index == RING_TRBS - 1 {
            // Hand the link TRB over with the current cycle (keeping the
            // chain bit of the TRB before it), then toggle.
            self.store(
                RING_TRBS - 1,
                self.phys,
                0,
                LINK << 10 | 1 << 1 | (control & 1 << 4) | self.cycle,
            );
            self.index = 0;
            self.cycle ^= 1;
        }
        at
    }

    /// Queues a transfer of its own, which reports when it is done.
    pub(super) fn transfer(&mut self, buf: u64, len: usize) -> u64 {
        self.push(buf, len as u32, NORMAL << 10 | 1 << 5 | 1 << 2)
    }

    /// Where the controller should continue (after a stall).
    fn dequeue(&self) -> u64 {
        (self.phys + self.index as u64 * 16) | self.cycle as u64
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Keyboard,
    Mouse,
    /// Not a boot protocol device: its report descriptor says how it
    /// reports (the USB tablets virtual machines have for a mouse).
    Pointer(Pointer),
}

/// A HID device, with its interrupt IN endpoint.
struct Hid {
    slot: u32,
    dci: u32,
    kind: Kind,
    ring: Ring,
    buf: u64,
    mps: u32,
    /// The last keyboard report (modifiers and keys), or mouse buttons.
    last: [u8; 8],
    /// The endpoint's address (0x81...), and failures since it last worked:
    /// it is stopped until `mend` starts it again.
    addr: u8,
    stopped: bool,
    failures: u32,
}

impl Drop for Hid {
    fn drop(&mut self) {
        frame::free(self.buf);
    }
}

/// Where a device is: its root port, route string and speed.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub root_port: u32,
    pub route: u32,
    depth: u32,
    speed: u32,
    /// For a low- or full-speed device somewhere behind a high-speed hub:
    /// that hub's slot and port.
    tt: Option<(u32, u32)>,
}

/// A hub, and what is on its ports.
struct Hub {
    slot: u32,
    place: Place,
    ports: u32,
    /// A bit for each port with a device that was looked at.
    seen: u32,
}

/// How often a device that does not answer is tried.
const TRIES: u8 = 3;

/// What `configure` sets up: endpoint number with direction (0x81...),
/// type, max packet size, interval exponent, and its ring.
pub(super) struct EpSetup<'a> {
    pub addr: u8,
    pub ty: u32,
    pub mps: u32,
    pub exp: u32,
    pub ring: &'a Ring,
}

pub(super) struct Xhci {
    op: u64,
    db: u64,
    rt: u64,
    ctx64: bool,
    ports: u32,
    dcbaa: u64,
    cmd: Ring,
    events: u64,
    ev_index: usize,
    ev_cycle: u32,
    ep0: Vec<(u32, Ring)>,
    hids: Vec<Hid>,
    hubs: Vec<Hub>,
    nets: Vec<Link>,
    /// Every device with a slot, and where it is.
    devices: Vec<(u32, Place)>,
    /// For each root port: how often the device on it was tried (TRIES:
    /// it is set up or was given up); 0: nothing is there.
    tried: Vec<u8>,
    /// The controller itself, for the disks on it.
    me: Weak<Mutex<Xhci>>,
    /// Input context page (reused for every command).
    input: u64,
}

/// Port status bits written back as they are: power, the link state and
/// the indicators; everything else acts when a 1 is written.
const PORT_KEEP: u32 = 0x0e00_c3e0 | 1 << 9;

fn r32(a: u64) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn w32(a: u64, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
fn w64(a: u64, v: u64) {
    w32(a, v as u32);
    w32(a + 4, (v >> 32) as u32);
}

fn wait_for(mut cond: impl FnMut() -> bool, ms: u32) -> bool {
    for _ in 0..ms {
        if cond() {
            return true;
        }
        crate::time::sleep_ms(1);
    }
    cond()
}

/// An event TRB: (param, status, control).
type Event = (u64, u32, u32);

/// The DCI (device context index) of endpoint address `addr`.
pub(super) fn dci_of(addr: u8) -> u32 {
    (addr & 0xf) as u32 * 2 + (addr >> 7) as u32
}

/// A standard GET_DESCRIPTOR request.
fn get_descriptor(ty: u16, index: u8, len: u16) -> [u8; 8] {
    [0x80, 6, index, ty as u8, 0, 0, len as u8, (len >> 8) as u8]
}

/// Words of a slot context: the last endpoint in use, and where the device
/// is.
fn slot_words(place: Place, last: u32, hub_ports: Option<u32>) -> [u32; 3] {
    [
        last << 27 | (hub_ports.is_some() as u32) << 26 | place.speed << 20 | place.route,
        place.root_port << 16 | hub_ports.unwrap_or(0) << 24,
        place.tt.map_or(0, |(slot, port)| slot | port << 8),
    ]
}

impl Xhci {
    /// For what keeps using the controller.
    pub(super) fn handle_to(&self) -> Weak<Mutex<Xhci>> {
        self.me.clone()
    }

    fn ctx_size(&self) -> usize {
        if self.ctx64 { 64 } else { 32 }
    }

    /// The next event, if one is waiting.
    fn next_event(&mut self) -> Option<Event> {
        let t = unsafe { (phys_to_virt(self.events) as *const u32).add(self.ev_index * 4) };
        let control = unsafe { read_volatile(t.add(3)) };
        if control & 1 != self.ev_cycle {
            return None;
        }
        let ev = unsafe {
            (
                read_volatile(t) as u64 | (read_volatile(t.add(1)) as u64) << 32,
                read_volatile(t.add(2)),
                control,
            )
        };
        self.ev_index += 1;
        if self.ev_index == RING_TRBS {
            self.ev_index = 0;
            self.ev_cycle ^= 1;
        }
        // Tell the controller how far we read (and clear Event Handler Busy).
        w64(
            self.rt + 0x20 + 0x18,
            (self.events + self.ev_index as u64 * 16) | 1 << 3,
        );
        Some(ev)
    }

    /// Waits for an event `want` accepts (others are handled meanwhile).
    fn wait_matching(&mut self, want: impl Fn(&Event) -> bool, ms: u32) -> Option<Event> {
        for _ in 0..ms * 4 {
            while let Some(ev) = self.next_event() {
                if want(&ev) {
                    return Some(ev);
                }
                self.handle(ev);
            }
            crate::time::sleep_ns(250_000);
        }
        None
    }

    fn command(&mut self, param: u64, control: u32) -> Option<Event> {
        self.cmd.push(param, 0, control);
        w32(self.db, 0);
        let ev = self.wait_matching(|e| (e.2 >> 10) & 0x3f == COMMAND_COMPLETION, 500)?;
        (ev.1 >> 24 == SUCCESS).then_some(ev)
    }

    /// Waits for the transfer event of slot `slot`, endpoint `dci`.
    fn wait_transfer(&mut self, slot: u32, dci: u32, ms: u32) -> Option<Event> {
        self.wait_matching(
            |e| {
                (e.2 >> 10) & 0x3f == TRANSFER_EVENT
                    && e.2 >> 24 == slot
                    && (e.2 >> 16) & 0x1f == dci
            },
            ms,
        )
    }

    /// A control transfer on slot `slot`'s endpoint 0: `data` is sent
    /// (OUT) or filled (IN, up to its length). Returns the bytes moved.
    pub(super) fn control(&mut self, slot: u32, setup: [u8; 8], data: &mut [u8]) -> Option<usize> {
        let len = data.len().min(4096);
        let input = setup[0] & 0x80 != 0;
        let buf = frame::alloc_zeroed()?;
        if !input && len > 0 {
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), phys_to_virt(buf), len) };
        }
        let ring = &mut self.ep0.iter_mut().find(|(s, _)| *s == slot)?.1;
        let trt = if len == 0 {
            0
        } else if input {
            3
        } else {
            2
        };
        let mut setup = setup;
        setup[6..8].copy_from_slice(&(len as u16).to_le_bytes());
        ring.push(
            u64::from_le_bytes(setup),
            8,
            SETUP << 10 | 1 << 6 | trt << 16,
        );
        if len > 0 {
            ring.push(buf, len as u32, DATA << 10 | (input as u32) << 16);
        }
        let status_in = len == 0 || !input;
        ring.push(0, 0, STATUS << 10 | 1 << 5 | (status_in as u32) << 16);
        w32(self.db + slot as u64 * 4, 1);
        let ev = self.wait_transfer(slot, 1, 1000);
        let out = ev.and_then(|ev| {
            let code = ev.1 >> 24;
            (code == SUCCESS || code == SHORT_PACKET).then(|| {
                let moved = len - ((ev.1 & 0xff_ffff) as usize).min(len);
                let moved = if code == SUCCESS { len } else { moved };
                if input {
                    unsafe {
                        core::ptr::copy_nonoverlapping(phys_to_virt(buf), data.as_mut_ptr(), len)
                    };
                }
                moved
            })
        });
        if ev.is_some_and(|e| e.1 >> 24 == STALL) {
            // A stalled control endpoint recovers by itself at the next
            // SETUP on real devices; the controller needs the reset.
            self.recover(slot, 1);
        }
        frame::free(buf);
        out
    }

    /// A control request without data (or with data to send).
    pub(super) fn request(&mut self, slot: u32, setup: [u8; 8]) -> bool {
        self.control(slot, setup, &mut []).is_some()
    }

    /// After a stall: reset the endpoint and move its dequeue pointer
    /// past what was queued.
    fn recover(&mut self, slot: u32, dci: u32) {
        let _ = self.command(0, RESET_ENDPOINT << 10 | dci << 16 | slot << 24);
        let deq = if dci == 1 {
            self.ep0
                .iter()
                .find(|(s, _)| *s == slot)
                .map(|(_, r)| r.dequeue())
        } else {
            None
        };
        if let Some(d) = deq {
            let _ = self.command(d, SET_TR_DEQUEUE << 10 | dci << 16 | slot << 24);
        }
    }

    /// Resets the endpoint after a stall and points it at `ring`'s next
    /// free TRB.
    pub(super) fn recover_ring(&mut self, slot: u32, dci: u32, ring: &Ring) {
        let _ = self.command(0, RESET_ENDPOINT << 10 | dci << 16 | slot << 24);
        let _ = self.command(
            ring.dequeue(),
            SET_TR_DEQUEUE << 10 | dci << 16 | slot << 24,
        );
    }

    /// Tells the controller that an endpoint's ring has more.
    pub(super) fn ring_bell(&self, slot: u32, dci: u32) {
        w32(self.db + slot as u64 * 4, dci);
    }

    /// CLEAR_FEATURE(ENDPOINT_HALT) for endpoint `addr` (0x81...): the
    /// device's side of recovering from a stall.
    pub(super) fn clear_halt(&mut self, slot: u32, addr: u8) -> bool {
        self.request(slot, [0x02, 0x01, 0, 0, addr, 0, 0, 0])
    }

    /// A bulk transfer of `len` bytes to or from the physical pages
    /// `pages` (one TRB per page, chained). Returns the bytes moved, or
    /// the completion code of a failure.
    pub(super) fn bulk(
        &mut self,
        slot: u32,
        dci: u32,
        ring: &mut Ring,
        pages: &[u64],
        len: usize,
    ) -> Result<usize, u32> {
        let mut left = len;
        // (TRB address, bytes) of each TRB of the transfer.
        let mut trbs: Vec<(u64, usize)> = Vec::new();
        let n = pages.len().min(len.div_ceil(4096).max(1));
        for (i, &p) in pages.iter().take(n).enumerate() {
            let part = left.min(4096);
            left -= part;
            let end = i + 1 == n;
            let flags = if end { 1 << 5 } else { 1 << 4 };
            let td_size = ((n - 1 - i).min(31) as u32) << 17;
            // ISP: a short packet ends the transfer with an event.
            let at = ring.push(p, part as u32 | td_size, NORMAL << 10 | 1 << 2 | flags);
            trbs.push((at, part));
        }
        w32(self.db + slot as u64 * 4, dci);
        let Some(ev) = self.wait_transfer(slot, dci, 5000) else {
            return Err(0);
        };
        match ev.1 >> 24 {
            SUCCESS => Ok(len),
            SHORT_PACKET => {
                let k = trbs
                    .iter()
                    .position(|t| t.0 == ev.0)
                    .unwrap_or(trbs.len() - 1);
                // The rest of the TD is skipped; its last TRB still
                // reports (IOC).
                if k + 1 < trbs.len() {
                    let _ = self.wait_transfer(slot, dci, 20);
                }
                let before: usize = trbs[..k].iter().map(|t| t.1).sum();
                let residue = (ev.1 & 0xff_ffff) as usize;
                Ok(before + trbs[k].1.saturating_sub(residue))
            }
            STALL => {
                self.recover_ring(slot, dci, ring);
                Err(STALL)
            }
            c => Err(c),
        }
    }

    /// Gives a device behind `place` a slot and an address. Returns the
    /// slot.
    fn address(&mut self, place: Place) -> Option<u32> {
        let ev = self.command(0, ENABLE_SLOT << 10)?;
        let slot = ev.2 >> 24;
        self.devices.push((slot, place));
        let (Some(ring), Some(out)) = (Ring::new(), frame::alloc_zeroed()) else {
            return None;
        };
        unsafe {
            write_volatile(
                (phys_to_virt(self.dcbaa) as *mut u64).add(slot as usize),
                out,
            )
        };
        let cs = self.ctx_size();
        let ictx = phys_to_virt(self.input) as *mut u32;
        let mps0 = match place.speed {
            LOW => 8,
            FULL => 64,
            HIGH => 64,
            _ => 512,
        };
        unsafe {
            core::ptr::write_bytes(ictx as *mut u8, 0, 4096);
            write_volatile(ictx.add(1), 0b11); // add slot and EP0
            let slotc = ictx.add(cs / 4);
            for (i, w) in slot_words(place, 1, None).into_iter().enumerate() {
                write_volatile(slotc.add(i), w);
            }
            let ep0 = ictx.add(2 * cs / 4);
            write_volatile(ep0.add(1), mps0 << 16 | 4 << 3 | 3 << 1);
            write_volatile(ep0.add(2), ring.phys as u32 | 1);
            write_volatile(ep0.add(3), (ring.phys >> 32) as u32);
            write_volatile(ep0.add(4), 8);
        }
        self.ep0.push((slot, ring));
        if self
            .command(self.input, ADDRESS_DEVICE << 10 | slot << 24)
            .is_none()
        {
            self.forget(slot);
            return None;
        }
        // The device may take 2 ms to listen to its new address.
        crate::time::sleep_ms(3);
        Some(slot)
    }

    /// Tells the controller the packet size of endpoint 0, which a
    /// full-speed device says in its descriptor's first 8 bytes.
    fn set_mps0(&mut self, slot: u32, mps: u32) {
        let cs = self.ctx_size();
        let ictx = phys_to_virt(self.input) as *mut u32;
        unsafe {
            core::ptr::write_bytes(ictx as *mut u8, 0, 4096);
            write_volatile(ictx.add(1), 0b10);
            write_volatile(ictx.add(2 * cs / 4 + 1), mps << 16 | 4 << 3 | 3 << 1);
        }
        let _ = self.command(self.input, EVALUATE_CONTEXT << 10 | slot << 24);
    }

    /// Lets go of a device that is gone, or that does not work.
    fn forget(&mut self, slot: u32) {
        let _ = self.command(0, DISABLE_SLOT << 10 | slot << 24);
        self.devices.retain(|(s, _)| *s != slot);
        usb_list::remove((self.op, slot));
        self.ep0.retain(|(s, _)| *s != slot);
        self.hubs.retain(|h| h.slot != slot);
        for h in self.hids.iter().filter(|h| h.slot == slot) {
            h.release();
        }
        self.hids.retain(|h| h.slot != slot);
        self.nets.retain(|n| n.slot != slot);
        super::usb_storage::lost(&self.me, slot);
        // Its context page stays: a controller that did not answer may
        // still write to it.
    }

    /// Lets go of every device at or behind `place`.
    fn forget_from(&mut self, place: Place) {
        let mask = (1u32 << (4 * place.depth)) - 1;
        let gone: Vec<u32> = self
            .devices
            .iter()
            .filter(|(_, p)| {
                p.root_port == place.root_port
                    && p.depth >= place.depth
                    && p.route & mask == place.route
            })
            .map(|(s, _)| *s)
            .collect();
        // The farthest first.
        for slot in gone.into_iter().rev() {
            self.forget(slot);
        }
    }

    /// Configures endpoints `eps` of the device in `slot` (and marks it
    /// a hub with `hub_ports`).
    pub(super) fn configure(
        &mut self,
        slot: u32,
        place: Place,
        eps: &[EpSetup],
        hub_ports: Option<u32>,
    ) -> bool {
        let cs = self.ctx_size();
        let ictx = phys_to_virt(self.input) as *mut u32;
        let last = eps.iter().map(|e| dci_of(e.addr)).max().unwrap_or(1);
        let mut add = 1u32;
        for e in eps {
            add |= 1 << dci_of(e.addr);
        }
        unsafe {
            core::ptr::write_bytes(ictx as *mut u8, 0, 4096);
            write_volatile(ictx.add(1), add);
            let slotc = ictx.add(cs / 4);
            for (i, w) in slot_words(place, last, hub_ports).into_iter().enumerate() {
                write_volatile(slotc.add(i), w);
            }
            for e in eps {
                let dci = dci_of(e.addr) as usize;
                let ep = ictx.add((dci + 1) * cs / 4);
                write_volatile(ep, e.exp << 16);
                write_volatile(ep.add(1), e.mps << 16 | e.ty << 3 | 3 << 1);
                write_volatile(ep.add(2), e.ring.phys as u32 | 1);
                write_volatile(ep.add(3), (e.ring.phys >> 32) as u32);
                let avg = if e.ty == EP_INTERRUPT_IN { e.mps } else { 3072 };
                let esit = if e.ty == EP_INTERRUPT_IN { e.mps } else { 0 };
                write_volatile(ep.add(4), esit << 16 | avg);
            }
        }
        self.command(self.input, CONFIGURE_ENDPOINT << 10 | slot << 24)
            .is_some()
    }

    /// Looks at root port `p` (1-based): sets up a device that came, and
    /// forgets one that left.
    fn look_at_root(&mut self, p: u32) {
        const CONNECT_CHANGE: u32 = 1 << 17;
        let portsc = self.op + 0x400 + 0x10 * (p as u64 - 1);
        let sc = r32(portsc);
        let tried = self.tried[p as usize - 1];
        let there = sc & 1 != 0;
        if tried > 0 && (!there || sc & CONNECT_CHANGE != 0) {
            // It left (and may be back, or be another by now).
            w32(portsc, (sc & PORT_KEEP) | CONNECT_CHANGE);
            self.tried[p as usize - 1] = 0;
            let place = Place {
                root_port: p,
                route: 0,
                depth: 0,
                speed: 0,
                tt: None,
            };
            self.forget_from(place);
            return;
        }
        if !there || tried >= TRIES {
            return;
        }
        self.tried[p as usize - 1] = tried + 1;
        if self.attach_root(p) {
            self.tried[p as usize - 1] = TRIES;
        } else if tried + 1 == TRIES {
            crate::warn!("usb: port {p}: the device does not answer");
        }
    }

    /// Resets root port `p` and sets up the device on it; whether it
    /// answers.
    fn attach_root(&mut self, p: u32) -> bool {
        let portsc = self.op + 0x400 + 0x10 * (p as u64 - 1);
        // The plug may still be on its way in.
        crate::time::sleep_ms(50);
        // Keep power on; leave the change bits alone; ask for a reset.
        w32(portsc, (r32(portsc) & PORT_KEEP) | 1 << 4);
        if !wait_for(|| r32(portsc) & 1 << 21 != 0, 300) {
            return false;
        }
        let sc = r32(portsc);
        w32(portsc, (sc & PORT_KEEP) | 0x7f << 17);
        if sc & 1 << 1 == 0 {
            return false;
        }
        crate::time::sleep_ms(10);
        let place = Place {
            root_port: p,
            route: 0,
            depth: 0,
            speed: (sc >> 10) & 0xf,
            tt: None,
        };
        self.attach(place)
    }

    /// Sets up the device that was just reset at `place`.
    fn attach(&mut self, place: Place) -> bool {
        let Some(slot) = self.address(place) else {
            return false;
        };
        if !self.probe(slot, place) {
            self.forget(slot);
            return false;
        }
        true
    }

    /// Reads the device's configuration and sets it up by class; whether
    /// it answers.
    fn probe(&mut self, slot: u32, place: Place) -> bool {
        if place.speed == FULL {
            let mut start = [0u8; 8];
            if self
                .control(slot, get_descriptor(1, 0, 8), &mut start)
                .is_none()
            {
                return false;
            }
            if matches!(start[7], 8 | 16 | 32) {
                self.set_mps0(slot, start[7] as u32);
            }
        }
        let mut dev = [0u8; 18];
        if self
            .control(slot, get_descriptor(1, 0, 18), &mut dev)
            .is_none()
        {
            return false;
        }
        let Some(conf) = self.configuration(slot, 0) else {
            return false;
        };
        let value = conf.get(5).copied().unwrap_or(1);
        let ifaces = interfaces(&conf);
        let at = (self.op, slot);
        usb_list::add(usb_list::Entry {
            at,
            root_port: place.root_port,
            depth: place.depth,
            speed: match place.speed {
                FULL => "12",
                LOW => "1.5",
                HIGH => "480",
                _ => "5000",
            },
            device: dev,
            interfaces: ifaces
                .iter()
                .map(|i| [i.number, i.class, i.subclass, i.protocol])
                .collect(),
            driver: None,
        });
        let Some(first) = ifaces.first() else {
            return true;
        };
        // SET_CONFIGURATION, once it is known what for.
        let set = [0, 9, value, 0, 0, 0, 0, 0];
        if dev[4] == 9 || first.class == 9 {
            self.request(slot, set);
            usb_list::driven(at, "hub");
            self.setup_hub(slot, place);
            return true;
        }
        if let Some(card) = self.find_net(slot, &conf, dev[17]) {
            if let Some(link) = usb_net::attach(self, slot, place, &card) {
                crate::info!(
                    "usb: port {} route {:#x}: network card (slot {slot})",
                    place.root_port,
                    place.route
                );
                self.nets.push(link);
                usb_list::driven(at, "usbnet");
            }
            return true;
        }
        if let Some(i) = ifaces
            .iter()
            .find(|i| i.class == 8 && i.subclass == 6 && i.protocol == 0x50)
        {
            self.request(slot, set);
            usb_list::driven(at, "usb-storage");
            super::usb_storage::attach(self, slot, place, &i.endpoints);
            return true;
        }
        // A device can be several: a keyboard and a mouse share a wireless
        // receiver.
        let mut hids: Vec<(&Interface, Kind)> = Vec::new();
        for i in ifaces.iter().filter(|i| i.class == 3) {
            let kind = match (i.subclass, i.protocol) {
                (1, 1) => Some(Kind::Keyboard),
                (1, 2) => Some(Kind::Mouse),
                _ => {
                    // GET_DESCRIPTOR (report) of the interface.
                    let mut d = [0u8; 1024];
                    let n = self.control(slot, [0x81, 6, 0, 0x22, i.number, 0, 0, 4], &mut d);
                    n.and_then(|n| Pointer::parse(&d[..n])).map(Kind::Pointer)
                }
            };
            if let Some(k) = kind {
                hids.push((i, k));
            }
        }
        if !hids.is_empty() {
            self.request(slot, set);
            usb_list::driven(at, "usbhid");
            self.setup_hids(slot, place, &hids);
            return true;
        }
        crate::info!(
            "usb: port {} route {:#x}: device {:04x}:{:04x} class {:02x}/{:02x}/{:02x}: no driver",
            place.root_port,
            place.route,
            u16::from_le_bytes([dev[8], dev[9]]),
            u16::from_le_bytes([dev[10], dev[11]]),
            first.class,
            first.subclass,
            first.protocol
        );
        true
    }

    /// The configuration descriptor with this index, and what belongs to it.
    fn configuration(&mut self, slot: u32, index: u8) -> Option<Vec<u8>> {
        let mut head = [0u8; 9];
        self.control(slot, get_descriptor(2, index, 9), &mut head)?;
        let total = (u16::from_le_bytes([head[2], head[3]]) as usize).min(4096);
        let mut conf = alloc::vec![0u8; total];
        let n = self.control(slot, get_descriptor(2, index, total as u16), &mut conf)?;
        conf.truncate(n);
        Some(conf)
    }

    /// The network card in one of the device's `count` configurations, of
    /// which `first` is the first.
    fn find_net(&mut self, slot: u32, first: &[u8], count: u8) -> Option<usb_net::Card> {
        let found = usb_net::find(first);
        // QEMU's card speaks two protocols, one in each configuration: the
        // tests have two cards, and use the last one's other.
        let other = cfg!(feature = "ktest") && !self.nets.is_empty();
        if found.is_some() && !other {
            return found;
        }
        (1..count.min(8))
            .find_map(|i| usb_net::find(&self.configuration(slot, i)?))
            .or(found)
    }

    /// Sets up the HID interfaces of the device in `slot`, all in one
    /// command to the controller.
    fn setup_hids(&mut self, slot: u32, place: Place, ifaces: &[(&Interface, Kind)]) {
        let mut hids: Vec<(Hid, u32)> = Vec::new();
        for (i, kind) in ifaces {
            let Some(&(addr, _, mps, interval)) = i
                .endpoints
                .iter()
                .find(|(a, attr, _, _)| a & 0x80 != 0 && attr & 3 == 3)
            else {
                continue;
            };
            if !matches!(kind, Kind::Pointer(_)) {
                self.request(slot, [0x21, 0x0b, 0, 0, i.number, 0, 0, 0]); // SET_PROTOCOL boot
            }
            self.request(slot, [0x21, 0x0a, 0, 0, i.number, 0, 0, 0]); // SET_IDLE
            let (Some(ring), Some(buf)) = (Ring::new(), frame::alloc_zeroed()) else {
                return;
            };
            // Interval as a power of two of 125 µs units.
            let exp = match place.speed {
                LOW | FULL => (31 - ((interval.max(1) as u32) * 8).leading_zeros()).clamp(3, 10),
                _ => (interval.clamp(1, 16) - 1) as u32,
            };
            let hid = Hid {
                slot,
                dci: dci_of(addr),
                kind: *kind,
                ring,
                buf,
                mps: (mps as u32).clamp(1, 1024),
                last: [0; 8],
                addr,
                stopped: false,
                failures: 0,
            };
            hids.push((hid, exp));
        }
        let eps: Vec<EpSetup> = hids
            .iter()
            .map(|(h, exp)| EpSetup {
                addr: h.addr,
                ty: EP_INTERRUPT_IN,
                mps: h.mps,
                exp: *exp,
                ring: &h.ring,
            })
            .collect();
        if eps.is_empty() || !self.configure(slot, place, &eps, None) {
            return;
        }
        drop(eps);
        for (mut h, _) in hids {
            crate::info!(
                "usb: port {} route {:#x}: {} (slot {slot}, endpoint {})",
                place.root_port,
                place.route,
                match h.kind {
                    Kind::Keyboard => "keyboard",
                    Kind::Pointer(p) if p.absolute() => "tablet",
                    _ => "mouse",
                },
                h.addr & 0xf
            );
            if matches!(h.kind, Kind::Pointer(p) if p.absolute()) {
                crate::input::has_tablet();
            }
            self.queue(&mut h);
            self.hids.push(h);
        }
    }

    /// A hub: its ports are powered; each device found is reset and
    /// addressed behind it (route string: one nibble per tier).
    fn setup_hub(&mut self, slot: u32, place: Place) {
        // Class-specific GET_DESCRIPTOR: a USB 3 hub's has its own type.
        let usb3 = place.speed >= SUPER;
        let ty = if usb3 { 0x2a } else { 0x29 };
        let mut desc = [0u8; 12];
        let len = if usb3 { 12 } else { 9 };
        if self
            .control(slot, [0xa0, 6, 0, ty, 0, 0, 0, 0], &mut desc[..len])
            .is_none()
        {
            return;
        }
        let ports = (desc[2] as u32).min(15);
        let power_wait = (desc[5] as u32 * 2).max(20);
        self.configure(slot, place, &[], Some(ports));
        if usb3 {
            // SET_HUB_DEPTH: which nibble of a route is this hub's.
            self.request(slot, [0x20, 12, place.depth as u8, 0, 0, 0, 0, 0]);
        }
        crate::info!(
            "usb: port {} route {:#x}: hub with {ports} ports",
            place.root_port,
            place.route
        );
        if place.depth >= 5 {
            return;
        }
        for port in 1..=ports {
            // SET_FEATURE(PORT_POWER).
            self.request(slot, [0x23, 3, 8, 0, port as u8, 0, 0, 0]);
        }
        crate::time::sleep_ms(power_wait.min(500) as u64);
        self.hubs.push(Hub {
            slot,
            place,
            ports,
            seen: 0,
        });
        self.look_at_hub(slot);
    }

    /// Looks at the ports of the hub in `slot` for devices that came and
    /// went.
    fn look_at_hub(&mut self, slot: u32) {
        let find = |x: &Self| x.hubs.iter().position(|h| h.slot == slot);
        let Some(hub) = find(self) else {
            return;
        };
        let (place, ports) = (self.hubs[hub].place, self.hubs[hub].ports);
        for port in 1..=ports {
            // (The hub itself may be forgotten meanwhile.)
            let Some(hub) = find(self) else {
                return;
            };
            let Some((st, ch)) = self.hub_port(slot, port) else {
                return;
            };
            let bit = 1 << port;
            let child = Place {
                root_port: place.root_port,
                route: place.route | port << (4 * place.depth),
                depth: place.depth + 1,
                speed: 0,
                tt: None,
            };
            if self.hubs[hub].seen & bit != 0 && (st & 1 == 0 || ch & 1 != 0) {
                self.hubs[hub].seen &= !bit;
                // CLEAR_FEATURE(C_PORT_CONNECTION).
                self.request(slot, [0x23, 1, 16, 0, port as u8, 0, 0, 0]);
                self.forget_from(child);
                continue;
            }
            if st & 1 == 0 || self.hubs[hub].seen & bit != 0 {
                continue;
            }
            self.hubs[hub].seen |= bit;
            self.attach_behind(slot, place, port, child);
        }
    }

    /// A hub's port: its status and what changed.
    fn hub_port(&mut self, slot: u32, port: u32) -> Option<(u16, u16)> {
        let mut s = [0u8; 4];
        self.control(slot, [0xa3, 0, 0, 0, port as u8, 0, 4, 0], &mut s)?;
        Some((
            u16::from_le_bytes([s[0], s[1]]),
            u16::from_le_bytes([s[2], s[3]]),
        ))
    }

    /// Resets port `port` of the hub in `slot` (at `place`) and sets up
    /// the device there, which will be at `child`.
    fn attach_behind(&mut self, slot: u32, place: Place, port: u32, mut child: Place) {
        // SET_FEATURE(PORT_RESET), then wait for C_PORT_RESET.
        self.request(slot, [0x23, 3, 4, 0, port as u8, 0, 0, 0]);
        let mut done = None;
        for _ in 0..50 {
            crate::time::sleep_ms(10);
            if let Some((st, ch)) = self.hub_port(slot, port)
                && ch & 1 << 4 != 0
            {
                done = Some(st);
                break;
            }
        }
        // CLEAR_FEATURE(C_PORT_RESET) and C_PORT_CONNECTION.
        self.request(slot, [0x23, 1, 20, 0, port as u8, 0, 0, 0]);
        self.request(slot, [0x23, 1, 16, 0, port as u8, 0, 0, 0]);
        let Some(st) = done.filter(|st| st & 1 << 1 != 0) else {
            return;
        };
        crate::time::sleep_ms(10);
        child.speed = if place.speed >= SUPER {
            SUPER
        } else if st & 1 << 9 != 0 {
            LOW
        } else if st & 1 << 10 != 0 {
            HIGH
        } else {
            FULL
        };
        // Low- and full-speed devices behind a high-speed hub go through
        // its transaction translator, however many hubs are in between.
        if child.speed == LOW || child.speed == FULL {
            child.tt = if place.speed == HIGH {
                Some((slot, port))
            } else {
                place.tt
            };
        }
        self.attach(child);
    }

    /// Looks at every port, and starts what stopped again.
    fn look_around(&mut self) {
        for p in 1..=self.ports {
            self.look_at_root(p);
        }
        let hubs: Vec<u32> = self.hubs.iter().map(|h| h.slot).collect();
        for slot in hubs {
            self.look_at_hub(slot);
        }
        while let Some(i) = self.nets.iter().position(Link::needs_mending) {
            let mut n = self.nets.swap_remove(i);
            n.mend(self);
            self.nets.push(n);
        }
        for _ in 0..self.hids.len() {
            // One at a time: the commands' waits handle others' reports.
            let Some(i) = self.hids.iter().position(|h| h.stopped) else {
                break;
            };
            let mut h = self.hids.swap_remove(i);
            h.stopped = false;
            self.clear_halt(h.slot, h.addr);
            self.recover_ring(h.slot, h.dci, &h.ring);
            self.queue(&mut h);
            self.hids.push(h);
        }
    }

    fn queue(&self, h: &mut Hid) {
        h.ring.push(h.buf, h.mps, NORMAL << 10 | 1 << 5 | 1 << 2);
        w32(self.db + h.slot as u64 * 4, h.dci);
    }

    /// Has the network cards send what waits; whether any had something.
    fn pump_nets(&mut self) -> bool {
        let mut nets = core::mem::take(&mut self.nets);
        let mut sent = false;
        for n in &mut nets {
            sent |= n.pump(self);
        }
        self.nets = nets;
        sent
    }

    /// An event outside a wait: HID reports and network frames.
    fn handle(&mut self, ev: Event) {
        if (ev.2 >> 10) & 0x3f != TRANSFER_EVENT {
            return;
        }
        let (slot, dci) = (ev.2 >> 24, (ev.2 >> 16) & 0x1f);
        if let Some(n) = self.nets.iter_mut().find(|n| n.owns(slot, dci)) {
            n.done(dci, ev.0, ev.1 >> 24, (ev.1 & 0xff_ffff) as usize);
            return;
        }
        let Some(i) = self
            .hids
            .iter()
            .position(|h| h.slot == slot && h.dci == dci)
        else {
            return;
        };
        let mut h = self.hids.swap_remove(i);
        let code = ev.1 >> 24;
        const MOST_FAILURES: u32 = 10;
        if code != SUCCESS && code != SHORT_PACKET {
            // The endpoint halts. Not for ever tried again: the device may
            // have been pulled out, which its port says later.
            h.failures += 1;
            h.stopped = h.failures <= MOST_FAILURES;
            self.hids.push(h);
            return;
        }
        h.failures = 0;
        {
            let n = (h.mps - (ev.1 & 0xff_ffff).min(h.mps)).min(64) as usize;
            let mut report = [0u8; 64];
            unsafe { core::ptr::copy_nonoverlapping(phys_to_virt(h.buf), report.as_mut_ptr(), n) };
            match h.kind {
                Kind::Keyboard => keyboard_report(&mut h.last, report[..8].try_into().unwrap()),
                Kind::Mouse => {
                    let buttons = report[0] & 7;
                    let changed = buttons ^ h.last[0];
                    h.last[0] = buttons;
                    let (dx, dy) = (report[1] as i8 as i32, report[2] as i8 as i32);
                    let wheel = if n > 3 { report[3] as i8 as i32 } else { 0 };
                    crate::input::mouse(dx, -dy, -wheel, buttons, changed);
                }
                Kind::Pointer(p) => {
                    if let Some(m) = p.read(&report[..n]) {
                        let changed = m.buttons ^ h.last[0];
                        h.last[0] = m.buttons;
                        if m.absolute {
                            crate::input::tablet(m.x, m.y, m.wheel, m.buttons, changed);
                        } else {
                            crate::input::mouse(m.x, -m.y, -m.wheel, m.buttons, changed);
                        }
                    }
                }
            }
        }
        self.queue(&mut h);
        self.hids.push(h);
    }
}

impl Hid {
    /// What it held down is not any more.
    fn release(&self) {
        let mut last = self.last;
        match self.kind {
            Kind::Keyboard => keyboard_report(&mut last, &[0; 8]),
            _ if last[0] != 0 => crate::input::mouse(0, 0, 0, 0, last[0]),
            _ => {}
        }
    }
}

/// An interface of a configuration descriptor: its number, class and
/// endpoints (address, attributes, max packet size, interval).
pub(super) struct Interface {
    number: u8,
    class: u8,
    subclass: u8,
    protocol: u8,
    pub endpoints: Vec<(u8, u8, u16, u8)>,
}

/// The interfaces (alternate setting 0) of a configuration descriptor.
fn interfaces(conf: &[u8]) -> Vec<Interface> {
    let mut out: Vec<Interface> = Vec::new();
    let mut i = 0;
    let mut current_alt0 = false;
    while i + 2 <= conf.len() {
        let (len, ty) = (conf[i] as usize, conf[i + 1]);
        if len < 2 || i + len > conf.len() {
            break;
        }
        match ty {
            4 if len >= 9 => {
                current_alt0 = conf[i + 3] == 0;
                if current_alt0 {
                    out.push(Interface {
                        number: conf[i + 2],
                        class: conf[i + 5],
                        subclass: conf[i + 6],
                        protocol: conf[i + 7],
                        endpoints: Vec::new(),
                    });
                }
            }
            5 if len >= 7 && current_alt0 => {
                if let Some(last) = out.last_mut() {
                    last.endpoints.push((
                        conf[i + 2],
                        conf[i + 3],
                        u16::from_le_bytes([conf[i + 4], conf[i + 5]]) & 0x7ff,
                        conf[i + 6],
                    ));
                }
            }
            _ => {}
        }
        i += len;
    }
    out
}

/// HID usage (0x04..=0x81) -> set-1 scan code (0xE000 | code: behind 0xE0).
const USAGE: [u16; 0x82] = {
    let mut t = [0u16; 0x82];
    let letters = [
        0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
    ];
    let mut i = 0;
    while i < 26 {
        t[4 + i] = letters[i];
        i += 1;
    }
    let mut d = 0;
    while d < 10 {
        t[0x1e + d] = 2 + d as u16; // 1..9, 0
        d += 1;
    }
    let rest: [(usize, u16); 58] = [
        (0x28, 0x1c),
        (0x29, 0x01),
        (0x2a, 0x0e),
        (0x2b, 0x0f),
        (0x2c, 0x39),
        (0x2d, 0x0c),
        (0x2e, 0x0d),
        (0x2f, 0x1a),
        (0x30, 0x1b),
        (0x31, 0x2b),
        (0x32, 0x2b),
        (0x33, 0x27),
        (0x34, 0x28),
        (0x35, 0x29),
        (0x36, 0x33),
        (0x37, 0x34),
        (0x38, 0x35),
        (0x39, 0x3a),
        (0x3a, 0x3b),
        (0x3b, 0x3c),
        (0x3c, 0x3d),
        (0x3d, 0x3e),
        (0x3e, 0x3f),
        (0x3f, 0x40),
        (0x40, 0x41),
        (0x41, 0x42),
        (0x42, 0x43),
        (0x43, 0x44),
        (0x44, 0x57),
        (0x45, 0x58),
        (0x46, 0xe037),
        (0x47, 0x46),
        (0x48, 0xe046),
        (0x49, 0xe052),
        (0x4a, 0xe047),
        (0x4b, 0xe049),
        (0x4c, 0xe053),
        (0x4d, 0xe04f),
        (0x4e, 0xe051),
        (0x4f, 0xe04d),
        (0x50, 0xe04b),
        (0x51, 0xe050),
        (0x52, 0xe048),
        (0x53, 0x45),
        (0x54, 0xe035),
        (0x55, 0x37),
        (0x56, 0x4a),
        (0x57, 0x4e),
        (0x58, 0xe01c),
        (0x59, 0x4f),
        (0x5a, 0x50),
        (0x5b, 0x51),
        (0x62, 0x52),
        (0x64, 0x56),
        (0x65, 0xe05d),
        (0x7f, 0xe020),
        (0x80, 0xe030),
        (0x81, 0xe02e),
    ];
    let mut r = 0;
    while r < rest.len() {
        t[rest[r].0] = rest[r].1;
        r += 1;
    }
    t[0x5c] = 0x4b;
    t[0x5d] = 0x4c;
    t[0x5e] = 0x4d;
    t[0x5f] = 0x47;
    t[0x60] = 0x48;
    t[0x61] = 0x49;
    t[0x63] = 0x53;
    t
};

/// Modifier bits (LCtrl, LShift, LAlt, LGUI, RCtrl, RShift, RAlt, RGUI).
const MODIFIERS: [u16; 8] = [0x1d, 0x2a, 0x38, 0xe05b, 0xe01d, 0x36, 0xe038, 0xe05c];

fn send(code: u16, down: bool) {
    if code & 0xe000 == 0xe000 {
        super::ps2kbd::scancode(0xe0);
    }
    let b = (code & 0x7f) as u8;
    super::ps2kbd::scancode(if down { b } else { b | 0x80 });
}

/// A boot keyboard report: modifiers and up to six keys held. Keys
/// released first, then pressed, as scan codes.
fn keyboard_report(last: &mut [u8; 8], r: &[u8; 8]) {
    if r[2] == 1 {
        return; // phantom state (too many keys)
    }
    for (bit, &code) in MODIFIERS.iter().enumerate() {
        let (was, is) = (last[0] >> bit & 1, r[0] >> bit & 1);
        if was != is {
            send(code, is == 1);
        }
    }
    for &k in &last[2..8] {
        if k >= 4 && (k as usize) < USAGE.len() && !r[2..8].contains(&k) && USAGE[k as usize] != 0 {
            send(USAGE[k as usize], false);
        }
    }
    for &k in &r[2..8] {
        if k >= 4
            && (k as usize) < USAGE.len()
            && !last[2..8].contains(&k)
            && USAGE[k as usize] != 0
        {
            send(USAGE[k as usize], true);
        }
    }
    *last = *r;
}

/// Intel's chipsets of 2012 to 2014 have the USB 2 ports at an EHCI
/// controller until they are told to give them to the xHCI one.
fn take_ports_from_ehci(d: &pci::Device) {
    const INTEL: u16 = 0x8086;
    let ehci = |e: &pci::Device| {
        e.vendor == INTEL && e.class == 0x0c && e.subclass == 0x03 && e.prog_if == 0x20
    };
    if d.vendor != INTEL || !pci::devices().iter().any(ehci) {
        return;
    }
    // Which ports can be switched, and the switch: USB 3, then USB 2.
    for (mask, switch) in [(0xdc, 0xd8), (0xd4, 0xd0)] {
        let ports = d.addr.read32(mask);
        d.addr.write32(switch, ports);
    }
}

fn init_controller(d: &pci::Device) -> Option<Arc<Mutex<Xhci>>> {
    let Some(Bar::Memory { addr, size }) = d.bar(0) else {
        return None;
    };
    d.enable();
    take_ports_from_ehci(d);
    let base = paging::map_device(addr, size.max(0x10000)).ok()?;
    let caplen = r32(base) & 0xff;
    let hcs1 = r32(base + 4);
    let hcs2 = r32(base + 8);
    let hcc1 = r32(base + 0x10);
    let op = base + caplen as u64;
    // Take the controller from the firmware (USB legacy support).
    let mut cap = ((hcc1 >> 16) as u64) << 2;
    while cap != 0 {
        let c = base + cap;
        let v = r32(c);
        if v & 0xff == 1 {
            w32(c, v | 1 << 24);
            wait_for(|| r32(c) & 1 << 16 == 0, 1000);
            break;
        }
        let next = ((v >> 8) & 0xff) as u64;
        cap = if next == 0 { 0 } else { cap + (next << 2) };
    }
    // Stop, then reset.
    w32(op, r32(op) & !1);
    wait_for(|| r32(op + 4) & 1 != 0, 100);
    w32(op, 1 << 1);
    if !wait_for(|| r32(op) & 1 << 1 == 0 && r32(op + 4) & 1 << 11 == 0, 1000) {
        return None;
    }
    let slots = (hcs1 & 0xff).min(64);
    let ports = hcs1 >> 24;
    let x = Xhci {
        op,
        db: base + (r32(base + 0x14) & !3) as u64,
        rt: base + (r32(base + 0x18) & !0x1f) as u64,
        ctx64: hcc1 & 1 << 2 != 0,
        ports,
        dcbaa: frame::alloc_zeroed()?,
        cmd: Ring::new()?,
        events: frame::alloc_zeroed()?,
        ev_index: 0,
        ev_cycle: 1,
        ep0: Vec::new(),
        hids: Vec::new(),
        hubs: Vec::new(),
        nets: Vec::new(),
        devices: Vec::new(),
        tried: alloc::vec![0; ports as usize],
        me: Weak::new(),
        input: frame::alloc_zeroed()?,
    };
    w32(op + 0x38, slots);
    // Scratchpad buffers, if the controller wants any.
    let scratch = ((hcs2 >> 21) & 0x1f) << 5 | (hcs2 >> 27);
    if scratch > 0 {
        let array = frame::alloc_zeroed()?;
        for i in 0..scratch.min(512) as usize {
            let page = frame::alloc_zeroed()?;
            unsafe { write_volatile((phys_to_virt(array) as *mut u64).add(i), page) };
        }
        unsafe { write_volatile(phys_to_virt(x.dcbaa) as *mut u64, array) };
    }
    w64(op + 0x30, x.dcbaa);
    w64(op + 0x18, x.cmd.phys | 1);
    // One event ring segment.
    let erst = frame::alloc_zeroed()?;
    unsafe {
        let e = phys_to_virt(erst) as *mut u32;
        write_volatile(e, x.events as u32);
        write_volatile(e.add(1), (x.events >> 32) as u32);
        write_volatile(e.add(2), RING_TRBS as u32);
    }
    let ir = x.rt + 0x20;
    w32(ir + 0x08, 1);
    w64(ir + 0x18, x.events);
    w64(ir + 0x10, erst);
    w32(op, 1); // run
    if !wait_for(|| r32(op + 4) & 1 == 0, 100) {
        return None;
    }
    // Ports whose power can be switched may be off.
    if hcc1 & 1 << 3 != 0 {
        for p in 0..ports as u64 {
            let portsc = op + 0x400 + 0x10 * p;
            w32(portsc, r32(portsc) & PORT_KEEP | 1 << 9);
        }
    }
    let x = Arc::new(Mutex::new(x));
    x.lock().me = Arc::downgrade(&x);
    Some(x)
}

/// How often reports are looked for, and how often devices.
const POLL_MS: u64 = 4;
const LOOK_MS: u64 = 500;

/// Keeps a controller going: reports, frames, and devices that come and
/// go.
fn poll(x: Arc<Mutex<Xhci>>) {
    let (mut since, mut quiet) = (0, 0);
    loop {
        let ((listen, net), traffic) = {
            let mut x = x.lock();
            let mut traffic = false;
            while let Some(ev) = x.next_event() {
                traffic |= !x.nets.is_empty();
                x.handle(ev);
            }
            traffic |= x.pump_nets();
            let net = !x.nets.is_empty();
            ((net || !x.hids.is_empty(), net), traffic)
        };
        quiet = if traffic { 0 } else { quiet + 1 };
        let nap = match (listen, quiet) {
            // While a network card is in use, sooner.
            (true, 0..200) if net => 1,
            (true, _) => POLL_MS,
            // Nothing to listen to: the ports are all there is to look at.
            (false, _) => LOOK_MS / 2,
        };
        crate::time::sleep_ms(nap);
        since += nap;
        if since >= LOOK_MS {
            since = 0;
            x.lock().look_around();
            settle();
        }
    }
}

/// What was found or lost, once the controller is free for others.
pub(super) fn settle() {
    // One at a time: each controller has a thread that gets here, and two at
    // once would both give the network stack the same new card.
    static SETTLING: Mutex<()> = Mutex::new(());
    let _one = SETTLING.lock();
    super::usb_storage::settle();
    usb_net::settle();
}

/// Controllers that are started, until [`look_around`].
static STARTED: SpinLock<Vec<(pci::Device, Arc<Mutex<Xhci>>)>> = SpinLock::new(Vec::new());

pub const PCI: pci::Driver = pci::Driver {
    name: "xhci",
    takes: |d| d.kind() == (0x0c, 0x03, 0x30),
    start: |d| {
        let x = init_controller(d).ok_or("the controller did not start")?;
        STARTED.lock().push((d.clone(), x));
        Ok(())
    },
};

/// Finds what is plugged into the controllers, once all are started: their
/// ports take a moment to notice.
pub fn look_around() {
    let all = core::mem::take(&mut *STARTED.lock());
    if all.is_empty() {
        return;
    }
    crate::time::sleep_ms(50);
    for (d, x) in all {
        let (ports, hids) = {
            let mut x = x.lock();
            x.look_around();
            (x.ports, x.hids.len())
        };
        settle();
        crate::info!(
            "usb: xHCI {:04x}:{:04x}, {ports} ports, {hids} HID device(s)",
            d.vendor,
            d.device,
        );
        crate::task::spawn_named("usb", move || poll(x));
    }
}
