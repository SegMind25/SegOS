//! USB network cards: Ethernet adapters, and phones that share their
//! connection (tethering).
//!
//! They speak one of three protocols. CDC-ECM sends every frame as a
//! transfer of its own; CDC-NCM (newer adapters and phones) puts frames
//! into a block with a table; RNDIS (most Android phones) puts a header
//! before each and has a dialogue of its own to start with. A device may
//! have more than one configuration; the first that has one of these is
//! used.
//!
//! Frames move without waiting: transfers are always queued to receive
//! into, and frames to send wait in a list for the controller's thread,
//! because the network stack sends with spin locks held. A card is given
//! to the network stack once that is up, and taken back when the device is
//! pulled out.

use super::xhci::{self, EP_BULK_IN, EP_BULK_OUT, EpSetup, Place, Ring, Xhci};
use crate::mm::{frame, phys_to_virt};
use crate::net::iface::{self, Iface, NetDevice};
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// A transfer is a page at most, and the device is told so.
const PAGE: usize = 4096;
const RX_BUFFERS: usize = 48;
const TX_BUFFERS: usize = 32;
/// Frames waiting to be sent or to be taken by the network stack; more
/// are dropped, as a full queue does.
const QUEUE: usize = 256;
const LONGEST_FRAME: usize = 1514;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Protocol {
    Ecm,
    Ncm,
    Rndis,
}

/// What a configuration descriptor says about a network card.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Card {
    protocol: Protocol,
    /// The configuration's value.
    config: u8,
    control: u8,
    data: u8,
    /// The data interface's setting that has the endpoints.
    setting: u8,
    /// (address, max packet size)
    input: (u8, u16),
    output: (u8, u16),
    /// The string descriptor with the card's address.
    mac_string: u8,
}

/// The network card in a configuration, if it has one.
pub(super) fn find(conf: &[u8]) -> Option<Card> {
    let mut card: Option<Card> = None;
    // The interface descriptor the others belong to: number, setting, class.
    let (mut number, mut setting, mut class) = (0, 0, 0);
    let mut i = 0;
    while let Some(d) = conf.get(i..) {
        let Some(d) = d.first().and_then(|&len| d.get(..len as usize)) else {
            break;
        };
        if d.len() < 2 {
            break;
        }
        i += d.len();
        match (d[1], d.len()) {
            (4, 9..) => {
                (number, setting, class) = (d[2], d[3], d[5]);
                let protocol = match (d[5], d[6], d[7]) {
                    (2, 6, _) => Protocol::Ecm,
                    (2, 0xd, _) => Protocol::Ncm,
                    (2, 2, 0xff) | (0xe0, 1, 3) | (0xef, 4, 1) => Protocol::Rndis,
                    _ => continue,
                };
                if card.is_none() {
                    card = Some(Card {
                        protocol,
                        config: *conf.get(5)?,
                        control: number,
                        data: number.wrapping_add(1),
                        setting: 0,
                        input: (0, 0),
                        output: (0, 0),
                        mac_string: 0,
                    });
                }
            }
            // Class-specific: the union (which interface has the data) and
            // the Ethernet descriptor.
            (0x24, n) => {
                if let Some(c) = card.as_mut().filter(|c| c.control == number) {
                    match d.get(2) {
                        Some(6) if n >= 5 => c.data = d[4],
                        Some(0xf) if n >= 4 => c.mac_string = d[3],
                        _ => {}
                    }
                }
            }
            (5, 7..) if class == 0xa => {
                let bulk = d[3] & 3 == 2;
                let packet = u16::from_le_bytes([d[4], d[5]]) & 0x7ff;
                if let Some(c) = card.as_mut().filter(|c| c.data == number && bulk) {
                    let end = if d[2] & 0x80 != 0 {
                        &mut c.input
                    } else {
                        &mut c.output
                    };
                    if end.0 == 0 {
                        *end = (d[2], packet);
                        c.setting = setting;
                    }
                }
            }
            _ => {}
        }
    }
    card.filter(|c| c.input.1 > 0 && c.output.1 > 0)
}

fn le16(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Where the frame goes in an NCM block: what comes before it is the
/// block's header (12 bytes) and the table.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    table: usize,
    frame: usize,
}

impl Layout {
    /// From the device's NTB parameters.
    fn new(p: &[u8]) -> Layout {
        let get = |at| le16(p, at).unwrap_or(0);
        let align = get(24).clamp(4, 512);
        let table = 12usize.next_multiple_of(align);
        // The rule is about what follows the frame's own header.
        let (divisor, rest) = (get(20).clamp(1, 512), get(22));
        let first = table + 16;
        let frame = (first..first + divisor)
            .find(|at| (at + 14) % divisor == rest % divisor)
            .unwrap_or(first);
        Layout { table, frame }
    }
}

/// How frames are put into transfers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wrap {
    Plain,
    Ncm(Layout),
    Rndis,
}

impl Wrap {
    /// The transfer that sends `frame`, put into `out`; its length. `seq`
    /// counts the transfers.
    fn pack(self, frame: &[u8], seq: u16, out: &mut [u8]) -> usize {
        let at = match self {
            Wrap::Plain => 0,
            Wrap::Ncm(l) => l.frame,
            Wrap::Rndis => 44,
        };
        let len = at + frame.len();
        out[..at].fill(0);
        out[at..len].copy_from_slice(frame);
        let mut put = |at: usize, b: &[u8]| out[at..at + b.len()].copy_from_slice(b);
        let half = |v: usize| (v as u16).to_le_bytes();
        let word = |v: usize| (v as u32).to_le_bytes();
        match self {
            Wrap::Plain => {}
            Wrap::Ncm(l) => {
                put(0, b"NCMH");
                put(4, &half(12));
                put(6, &seq.to_le_bytes());
                put(8, &half(len));
                put(10, &half(l.table));
                put(l.table, b"NCM0");
                put(l.table + 4, &half(16));
                put(l.table + 8, &half(l.frame));
                put(l.table + 10, &half(frame.len()));
            }
            Wrap::Rndis => {
                put(0, &word(1));
                put(4, &word(len));
                put(8, &word(36));
                put(12, &word(frame.len()));
            }
        }
        len
    }

    /// Hands the frames of a received transfer to `f`.
    fn unpack(self, b: &[u8], f: impl FnMut(&[u8])) {
        // (None: the transfer ends too early, or is not what it should be.)
        let _ = self.try_unpack(b, f);
    }

    fn try_unpack(self, b: &[u8], mut f: impl FnMut(&[u8])) -> Option<()> {
        match self {
            Wrap::Plain => f(b),
            Wrap::Rndis => {
                let mut b = b;
                while le32(b, 0)? == 1 {
                    let len = le32(b, 4)?;
                    let at = le32(b, 8)?.checked_add(8)?;
                    f(b.get(at..at.checked_add(le32(b, 12)?)?)?);
                    b = b.get(len.max(44)..)?;
                }
            }
            Wrap::Ncm(_) => {
                if b.get(..4)? != b"NCMH" {
                    return None;
                }
                let mut table = le16(b, 10)?;
                // (A table that names itself as the next has an end too.)
                for _ in 0..16 {
                    if table == 0 {
                        break;
                    }
                    let t = b.get(table..)?;
                    let t = t.get(..le16(t, 4)?)?;
                    // With a checksum behind each frame, or without.
                    let tail = match t.get(..4)? {
                        b"NCM0" => 0,
                        b"NCM1" => 4,
                        _ => return None,
                    };
                    for e in t.get(8..)?.as_chunks::<4>().0 {
                        let (at, len) = (le16(e, 0)?, le16(e, 2)?);
                        if at == 0 || len <= tail {
                            break;
                        }
                        f(b.get(at..at + len - tail)?);
                    }
                    table = le16(t, 6)?;
                }
            }
        }
        Some(())
    }
}

/// The card as the network stack sees it.
pub struct UsbNet {
    mac: [u8; 6],
    protocol: Protocol,
    tx: SpinLock<VecDeque<Vec<u8>>>,
    rx: SpinLock<VecDeque<Vec<u8>>>,
    /// Pulled out.
    gone: AtomicBool,
}

impl NetDevice for UsbNet {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn send(&self, frame: &[u8]) {
        let mut tx = self.tx.lock();
        if frame.len() <= LONGEST_FRAME && tx.len() < QUEUE && !self.gone.load(Ordering::Relaxed) {
            tx.push_back(frame.to_vec());
        }
    }

    fn recv(&self) -> Option<Vec<u8>> {
        self.rx.lock().pop_front()
    }

    fn rx_pending(&self) -> bool {
        !self.rx.lock().is_empty()
    }

    fn irq(&self) -> Option<&'static super::msi::Irq> {
        None
    }

    fn name(&self) -> &str {
        match self.protocol {
            Protocol::Ecm => "USB, CDC-ECM",
            Protocol::Ncm => "USB, CDC-NCM",
            Protocol::Rndis => "USB, RNDIS",
        }
    }
}

/// A card as its controller sees it: the two bulk endpoints.
pub(super) struct Link {
    pub slot: u32,
    in_dci: u32,
    out_dci: u32,
    in_addr: u8,
    out_addr: u8,
    in_ring: Ring,
    out_ring: Ring,
    out_packet: usize,
    wrap: Wrap,
    seq: u16,
    /// Buffers queued, with the address of their TRB.
    receiving: VecDeque<(u64, u64)>,
    sending: VecDeque<(u64, u64)>,
    /// Buffers to receive or send with next.
    empty: Vec<u64>,
    spare: Vec<u64>,
    /// Which endpoints halted (receiving, sending); `mend` starts them
    /// again.
    halted: [bool; 2],
    failures: u32,
    /// It keeps failing: probably pulled out, which its port says later.
    given_up: bool,
    card: Arc<UsbNet>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.card.gone.store(true, Ordering::Relaxed);
        let queued = self.receiving.iter().chain(&self.sending).map(|(_, b)| b);
        for &b in queued.chain(&self.empty).chain(&self.spare) {
            frame::free(b);
        }
    }
}

impl Link {
    pub fn owns(&self, slot: u32, dci: u32) -> bool {
        self.slot == slot && (dci == self.in_dci || dci == self.out_dci)
    }

    /// Queues what can be queued. Whether there was anything to send.
    pub fn pump(&mut self, x: &Xhci) -> bool {
        if !self.halted[0] && !self.empty.is_empty() {
            while let Some(b) = self.empty.pop() {
                let trb = self.in_ring.transfer(b, PAGE);
                self.receiving.push_back((trb, b));
            }
            x.ring_bell(self.slot, self.in_dci);
        }
        if self.halted[1] {
            return false;
        }
        let mut sent = false;
        while let Some(b) = self.spare.pop() {
            let Some(f) = self.card.tx.lock().pop_front() else {
                self.spare.push(b);
                break;
            };
            // SAFETY: a page of this link's that is not queued.
            let page = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(b), PAGE) };
            let mut len = self.wrap.pack(&f, self.seq, page);
            self.seq = self.seq.wrapping_add(1);
            // A transfer ends with a packet that is not full: an empty
            // one, or here a byte more, which the headers' lengths leave
            // out.
            let full = len.is_multiple_of(self.out_packet);
            if full && self.wrap != Wrap::Plain {
                page[len] = 0;
                len += 1;
            }
            let mut trb = self.out_ring.transfer(b, len);
            if full && self.wrap == Wrap::Plain {
                trb = self.out_ring.transfer(b, 0);
            }
            self.sending.push_back((trb, b));
            sent = true;
        }
        if sent {
            x.ring_bell(self.slot, self.out_dci);
        }
        sent
    }

    /// A transfer is done: `trb` with completion `code`, `left` bytes of
    /// it not used.
    pub fn done(&mut self, dci: u32, trb: u64, code: u32, left: usize) {
        const MOST_FAILURES: u32 = 10;
        if code != xhci::SUCCESS && code != xhci::SHORT_PACKET {
            self.failures += 1;
            self.halted[(dci == self.out_dci) as usize] = true;
            self.given_up = self.failures > MOST_FAILURES;
            return;
        }
        self.failures = 0;
        if dci == self.out_dci {
            // In order: whatever was queued before it is done too.
            if let Some(n) = self.sending.iter().position(|s| s.0 == trb) {
                self.spare.extend(self.sending.drain(..=n).map(|s| s.1));
            }
            return;
        }
        let Some(n) = self.receiving.iter().position(|r| r.0 == trb) else {
            return;
        };
        let Some((_, b)) = self.receiving.remove(n) else {
            return;
        };
        let len = PAGE - left.min(PAGE);
        // SAFETY: the page is this link's, and the controller is done with it.
        let page = unsafe { core::slice::from_raw_parts(phys_to_virt(b), len) };
        let mut rx = self.card.rx.lock();
        self.wrap.unpack(page, |f| {
            if rx.len() < QUEUE && f.len() >= 14 {
                rx.push_back(f.to_vec());
            }
        });
        drop(rx);
        self.empty.push(b);
        iface::wake();
    }

    pub fn needs_mending(&self) -> bool {
        self.halted != [false; 2] && !self.given_up
    }

    /// Starts halted endpoints again after a failure.
    pub fn mend(&mut self, x: &mut Xhci) {
        if self.halted[0] {
            x.recover_ring(self.slot, self.in_dci, &self.in_ring);
            x.clear_halt(self.slot, self.in_addr);
            self.empty.extend(self.receiving.drain(..).map(|r| r.1));
        }
        if self.halted[1] {
            x.recover_ring(self.slot, self.out_dci, &self.out_ring);
            x.clear_halt(self.slot, self.out_addr);
            self.spare.extend(self.sending.drain(..).map(|s| s.1));
        }
        self.halted = [false; 2];
    }
}

/// An RNDIS message to the device, and its answer.
fn rndis(x: &mut Xhci, slot: u32, control: u8, ty: u32, body: &[u32]) -> Option<Vec<u8>> {
    // SEND_ENCAPSULATED_COMMAND.
    let mut m = Vec::new();
    for w in [ty, 4 * (body.len() as u32 + 3), ty].iter().chain(body) {
        m.extend_from_slice(&w.to_le_bytes());
    }
    x.control(slot, [0x21, 0, 0, 0, control, 0, 0, 0], &mut m)?;
    for _ in 0..50 {
        // GET_ENCAPSULATED_RESPONSE. The device may first send others, or
        // not be ready.
        let mut r = alloc::vec![0u8; 1024];
        if let Some(n) = x.control(slot, [0xa1, 1, 0, 0, control, 0, 0, 0], &mut r) {
            r.truncate(n);
            if le32(&r, 0) == Some((ty | 0x8000_0000) as usize) {
                return (le32(&r, 12) == Some(0)).then_some(r);
            }
        }
        crate::time::sleep_ms(10);
    }
    None
}

/// The dialogue that starts an RNDIS device; its address.
fn start_rndis(x: &mut Xhci, slot: u32, control: u8) -> Option<[u8; 6]> {
    const INITIALIZE: u32 = 2;
    const QUERY: u32 = 4;
    const SET: u32 = 5;
    const PERMANENT_ADDRESS: u32 = 0x0101_0101;
    const PACKET_FILTER: u32 = 0x0001_010e;
    // Version 1.0, and the longest transfer.
    rndis(x, slot, control, INITIALIZE, &[1, 0, PAGE as u32])?;
    let r = rndis(x, slot, control, QUERY, &[PERMANENT_ADDRESS, 0, 0, 0])?;
    let at = le32(&r, 20)?.checked_add(8)?;
    let mac = r.get(at..at.checked_add(6)?)?.try_into().ok()?;
    // Frames to this card, to groups and to all.
    rndis(x, slot, control, SET, &[PACKET_FILTER, 4, 20, 0, 0xf])?;
    Some(mac)
}

/// The address in a CDC device's string descriptor: 12 hex digits.
fn mac_string(x: &mut Xhci, slot: u32, index: u8) -> Option<[u8; 6]> {
    let mut d = [0u8; 26];
    // GET_DESCRIPTOR (string), in English.
    let n = x.control(slot, [0x80, 6, index, 3, 9, 4, 0, 0], &mut d)?;
    let mut mac = [0u8; 6];
    for (b, pair) in mac.iter_mut().zip(d.get(2..n)?.as_chunks::<4>().0) {
        let digit = |c: u8| (c as char).to_digit(16);
        *b = (digit(pair[0])? << 4 | digit(pair[2])?) as u8;
    }
    (n == d.len()).then_some(mac)
}

/// The protocol's own beginning: the card's address and how frames are
/// put into transfers.
fn start(x: &mut Xhci, slot: u32, c: &Card) -> Option<([u8; 6], Wrap)> {
    let found = match c.protocol {
        Protocol::Rndis => return Some((start_rndis(x, slot, c.control)?, Wrap::Rndis)),
        Protocol::Ecm => Wrap::Plain,
        Protocol::Ncm => {
            // GET_NTB_PARAMETERS and SET_NTB_INPUT_SIZE.
            let mut p = [0u8; 28];
            x.control(slot, [0xa1, 0x80, 0, 0, c.control, 0, 0, 0], &mut p)?;
            let mut size = (PAGE as u32).to_le_bytes();
            x.control(slot, [0x21, 0x86, 0, 0, c.control, 0, 0, 0], &mut size)?;
            Wrap::Ncm(Layout::new(&p))
        }
    };
    let mac = mac_string(x, slot, c.mac_string).unwrap_or_else(|| {
        let mut mac = [0u8; 6];
        crate::random::fill(&mut mac);
        mac[0] = (mac[0] & 0xfe) | 0x02; // unicast, locally administered
        mac
    });
    if c.setting != 0 {
        x.request(slot, [0x01, 11, c.setting, 0, c.data, 0, 0, 0]);
    }
    // SET_ETHERNET_PACKET_FILTER: frames to this card, to groups, to all.
    // (Not every device has one to set.)
    x.request(slot, [0x21, 0x43, 0xe, 0, c.control, 0, 0, 0]);
    Some((mac, found))
}

/// A card, and its interface once the network stack has it.
type Known = (Arc<UsbNet>, Option<Arc<Iface>>);

static CARDS: SpinLock<Vec<Known>> = SpinLock::new(Vec::new());

/// Sets up the network card in `slot`.
pub(super) fn attach(x: &mut Xhci, slot: u32, place: Place, c: &Card) -> Option<Link> {
    x.request(slot, [0, 9, c.config, 0, 0, 0, 0, 0]); // SET_CONFIGURATION
    let Some((mac, wrap)) = start(x, slot, c) else {
        crate::warn!("usb network: slot {slot}: {:?} did not start", c.protocol);
        return None;
    };
    let (in_ring, out_ring) = (Ring::new()?, Ring::new()?);
    let end = |(addr, packet): (u8, u16), ty, ring| EpSetup {
        addr,
        ty,
        mps: packet as u32,
        exp: 0,
        ring,
    };
    let eps = [
        end(c.output, EP_BULK_OUT, &out_ring),
        end(c.input, EP_BULK_IN, &in_ring),
    ];
    if !x.configure(slot, place, &eps, None) {
        crate::warn!("usb network: slot {slot}: endpoints not configured");
        return None;
    }
    let card = Arc::new(UsbNet {
        mac,
        protocol: c.protocol,
        tx: SpinLock::new(VecDeque::new()),
        rx: SpinLock::new(VecDeque::new()),
        gone: AtomicBool::new(false),
    });
    let mut link = Link {
        slot,
        in_dci: xhci::dci_of(c.input.0),
        out_dci: xhci::dci_of(c.output.0),
        in_addr: c.input.0,
        out_addr: c.output.0,
        in_ring,
        out_ring,
        out_packet: c.output.1 as usize,
        wrap,
        seq: 0,
        receiving: VecDeque::new(),
        sending: VecDeque::new(),
        empty: Vec::new(),
        spare: Vec::new(),
        halted: [false; 2],
        failures: 0,
        given_up: false,
        card: card.clone(),
    };
    for _ in 0..RX_BUFFERS {
        link.empty.push(frame::alloc_zeroed()?);
    }
    for _ in 0..TX_BUFFERS {
        link.spare.push(frame::alloc_zeroed()?);
    }
    link.pump(x);
    CARDS.lock().push((card, None));
    Some(link)
}

/// Gives new cards to the network stack and takes back those that are
/// gone.
pub fn settle() {
    let mut gone = Vec::new();
    CARDS.lock().retain_mut(|(c, f)| {
        let there = !c.gone.load(Ordering::Relaxed);
        if !there {
            gone.extend(f.take());
        }
        there
    });
    for f in gone {
        iface::remove(&f);
    }
    if !iface::started() {
        return;
    }
    let new: Vec<Arc<UsbNet>> = CARDS
        .lock()
        .iter()
        .filter(|(_, f)| f.is_none())
        .map(|(c, _)| c.clone())
        .collect();
    for c in new {
        let f = iface::add_ethernet(c.clone());
        if let Some(e) = CARDS.lock().iter_mut().find(|e| Arc::ptr_eq(&e.0, &c)) {
            e.1 = Some(f);
        }
    }
}

/// Descriptors and frames, without a device (NCM has none in QEMU).
#[cfg(feature = "ktest")]
pub fn self_test() {
    // An NCM device: control interface 0, data interface 1 with its
    // endpoints in setting 1.
    let conf: &[&[u8]] = &[
        &[9, 2, 0, 0, 2, 3, 0, 0x80, 50],
        &[9, 4, 0, 0, 1, 2, 0xd, 0, 0],
        &[5, 0x24, 6, 0, 1],
        &[13, 0x24, 0xf, 7, 0, 0, 0, 0, 0xea, 5, 0, 0, 0],
        &[7, 5, 0x81, 3, 16, 0, 8],
        &[9, 4, 1, 0, 0, 0xa, 0, 1, 0],
        &[9, 4, 1, 1, 2, 0xa, 0, 1, 0],
        &[7, 5, 0x82, 2, 0, 2, 0],
        &[7, 5, 3, 2, 0, 2, 0],
    ];
    let conf = conf.concat();
    let expected = Card {
        protocol: Protocol::Ncm,
        config: 3,
        control: 0,
        data: 1,
        setting: 1,
        input: (0x82, 512),
        output: (3, 512),
        mac_string: 7,
    };
    let mut p = [0u8; 28];
    p[20] = 4;
    p[22] = 2;
    p[24] = 4;
    let layout = Layout::new(&p);
    let frame: Vec<u8> = (0..LONGEST_FRAME).map(|i| i as u8).collect();
    let mut page = [0u8; PAGE];
    let round = [Wrap::Plain, Wrap::Ncm(layout), Wrap::Rndis]
        .iter()
        .all(|w| {
            let n = w.pack(&frame, 9, &mut page);
            let mut got = Vec::new();
            w.unpack(&page[..n], |f| got.push(f.to_vec()));
            // Cut anywhere it must neither fail nor invent anything.
            let cut = (0..n).all(|k| {
                let mut ok = true;
                w.unpack(&page[..k], |f| ok &= f.len() <= k);
                ok
            });
            got == [frame.clone()] && cut
        });
    assert_eq!(find(&conf), Some(expected));
    assert!((0..conf.len()).all(|n| find(&conf[..n]).is_none()));
    let wanted = Layout {
        table: 12,
        frame: 28,
    };
    assert_eq!(layout, wanted);
    assert!(round);
}

/// Two cards, each with another protocol, get an address: DHCP goes both
/// ways.
#[cfg(feature = "ktest")]
pub fn both_protocols() {
    super::pci::init();
    super::pci::start(&[xhci::PCI]);
    xhci::look_around();
    let has = |p| {
        CARDS
            .lock()
            .iter()
            .any(|(c, f)| c.protocol == p && f.as_ref().is_some_and(|f| f.ip().is_some()))
    };
    let start = crate::time::monotonic_ns();
    while !(has(Protocol::Rndis) && has(Protocol::Ecm)) {
        let waited = crate::time::monotonic_ns() - start;
        assert!(waited < 30_000_000_000, "a card has no address");
        crate::time::sleep_ms(50);
    }
    no_card_twice();
}

/// Cards that several controllers' threads find at the same time get one
/// interface each.
fn no_card_twice() {
    use core::sync::atomic::AtomicUsize;
    static LEFT: AtomicUsize = AtomicUsize::new(0);
    let count = || iface::all().len();
    let before = count();
    for _ in 0..4 {
        let new: Vec<Arc<UsbNet>> = (0..6)
            .map(|n| {
                Arc::new(UsbNet {
                    mac: [2, 0, 0, 0, 0, n],
                    protocol: Protocol::Ecm,
                    tx: SpinLock::new(VecDeque::new()),
                    rx: SpinLock::new(VecDeque::new()),
                    gone: AtomicBool::new(false),
                })
            })
            .collect();
        CARDS.lock().extend(new.iter().map(|c| (c.clone(), None)));
        LEFT.store(4, Ordering::SeqCst);
        for _ in 0..4 {
            crate::task::spawn(|| {
                xhci::settle();
                LEFT.fetch_sub(1, Ordering::SeqCst);
            });
        }
        while LEFT.load(Ordering::SeqCst) > 0 {
            crate::time::sleep_ms(1);
        }
        assert_eq!(count(), before + new.len(), "a card was added twice");
        for c in &new {
            c.gone.store(true, Ordering::Relaxed);
        }
        xhci::settle();
        assert_eq!(count(), before);
    }
}
