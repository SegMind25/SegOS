//! USB mass storage: SCSI commands over Bulk-Only Transport, the class
//! of USB sticks and card readers.
//!
//! Each command is a Command Block Wrapper (31 bytes) on the bulk OUT
//! endpoint, then the data on bulk IN or OUT, then a Command Status
//! Wrapper (13 bytes) on bulk IN. The disk answers INQUIRY, TEST UNIT
//! READY, READ CAPACITY, MODE SENSE, READ(10), WRITE(10) and
//! SYNCHRONIZE CACHE; it becomes `/dev/sdX` (Linux's SCSI disk numbers,
//! 16 minors each) with its partitions. After a stall the endpoint is
//! reset on both sides (the controller's ring and the device's halt).

use super::xhci::{self, EP_BULK_IN, EP_BULK_OUT, EpSetup, Place, Ring, Xhci};
use crate::abi::{Errno, KResult};
use crate::block::{self, BlockDevice};
use crate::mm::{frame, phys_to_virt};
use crate::sync::{Mutex, SpinLock};
use alloc::format;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

const MAJOR: u32 = 8;
/// Sectors per command (64 KiB).
const MAX_SECTORS: usize = 128;

/// The device's bulk endpoints and their rings.
struct Endpoints {
    out_ring: Ring,
    in_ring: Ring,
    tag: u32,
}

/// Where commands go.
#[derive(Clone, Copy)]
struct Target {
    slot: u32,
    lun: u8,
    out_dci: u32,
    in_dci: u32,
    out_addr: u8,
    in_addr: u8,
}

pub struct UsbDisk {
    name: String,
    target: Target,
    sectors: u64,
    read_only: bool,
    rdev: u64,
    eps: Mutex<Endpoints>,
    controller: Weak<Mutex<Xhci>>,
    /// Pulled out.
    gone: AtomicBool,
}

/// Disks found while the controller was at work, registered after
/// (registering reads the partition table, which needs the controller).
static FOUND: SpinLock<Vec<(Arc<UsbDisk>, u32)>> = SpinLock::new(Vec::new());
/// Disks in use, and the names of those that went, to be taken out of the
/// system the same way.
static DISKS: SpinLock<Vec<Arc<UsbDisk>>> = SpinLock::new(Vec::new());
static LOST: SpinLock<Vec<String>> = SpinLock::new(Vec::new());

/// Pages for a transfer of `len` bytes.
struct Pages(Vec<u64>);

impl Pages {
    fn new(len: usize) -> KResult<Pages> {
        let mut v = Pages(Vec::new());
        for _ in 0..len.div_ceil(4096).max(1) {
            v.0.push(frame::alloc_zeroed().ok_or(Errno::ENOMEM)?);
        }
        Ok(v)
    }

    fn write(&self, data: &[u8]) {
        for (i, chunk) in data.chunks(4096).enumerate() {
            unsafe {
                core::ptr::copy_nonoverlapping(chunk.as_ptr(), phys_to_virt(self.0[i]), chunk.len())
            };
        }
    }

    fn read(&self, out: &mut [u8]) {
        for (i, chunk) in out.chunks_mut(4096).enumerate() {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    phys_to_virt(self.0[i]),
                    chunk.as_mut_ptr(),
                    chunk.len(),
                )
            };
        }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        for &p in &self.0 {
            frame::free(p);
        }
    }
}

/// Data direction of a command.
enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

/// One SCSI command through Bulk-Only Transport.
fn command(x: &mut Xhci, t: Target, eps: &mut Endpoints, cb: &[u8], data: Data) -> KResult<()> {
    let (len, dir_in) = match &data {
        Data::None => (0, false),
        Data::In(b) => (b.len(), true),
        Data::Out(b) => (b.len(), false),
    };
    eps.tag = eps.tag.wrapping_add(1);
    let mut cbw = [0u8; 31];
    cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
    cbw[4..8].copy_from_slice(&eps.tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
    cbw[12] = if dir_in { 0x80 } else { 0 };
    cbw[13] = t.lun;
    cbw[14] = cb.len() as u8;
    cbw[15..15 + cb.len()].copy_from_slice(cb);
    let page = Pages::new(31)?;
    page.write(&cbw);
    if x.bulk(t.slot, t.out_dci, &mut eps.out_ring, &page.0, 31)
        .is_err()
    {
        x.clear_halt(t.slot, t.out_addr);
        return Err(Errno::EIO);
    }
    // A stalled data stage still ends with a status (BOT 6.7.2), so
    // the command goes on to read the CSW either way.
    let mut data_ok = true;
    if len > 0 {
        let buf = Pages::new(len)?;
        match data {
            Data::Out(b) => {
                buf.write(b);
                if x.bulk(t.slot, t.out_dci, &mut eps.out_ring, &buf.0, len)
                    .is_err()
                {
                    x.clear_halt(t.slot, t.out_addr);
                    data_ok = false;
                }
            }
            Data::In(b) => match x.bulk(t.slot, t.in_dci, &mut eps.in_ring, &buf.0, len) {
                Ok(_) => buf.read(b),
                Err(_) => {
                    x.clear_halt(t.slot, t.in_addr);
                    data_ok = false;
                }
            },
            Data::None => {}
        }
    }
    let csw_page = Pages::new(13)?;
    let mut got = x.bulk(t.slot, t.in_dci, &mut eps.in_ring, &csw_page.0, 13);
    if got.is_err() {
        x.clear_halt(t.slot, t.in_addr);
        got = x.bulk(t.slot, t.in_dci, &mut eps.in_ring, &csw_page.0, 13);
    }
    let mut csw = [0u8; 13];
    csw_page.read(&mut csw);
    let le = |i: usize| u32::from_le_bytes([csw[i], csw[i + 1], csw[i + 2], csw[i + 3]]);
    if data_ok && got == Ok(13) && le(0) == 0x5342_5355 && le(4) == eps.tag && csw[12] == 0 {
        Ok(())
    } else {
        Err(Errno::EIO)
    }
}

fn cdb10(op: u8, lba: u64, count: u16) -> [u8; 10] {
    let l = (lba as u32).to_be_bytes();
    let c = count.to_be_bytes();
    [op, 0, l[0], l[1], l[2], l[3], 0, c[0], c[1], 0]
}

impl UsbDisk {
    fn run(&self, cb: &[u8], data: Data) -> KResult<()> {
        if self.gone.load(Ordering::Relaxed) {
            return Err(Errno::EIO);
        }
        let controller = self.controller.upgrade().ok_or(Errno::EIO)?;
        let mut x = controller.lock();
        let mut eps = self.eps.lock();
        command(&mut x, self.target, &mut eps, cb, data)
    }

    fn check(&self, lba: u64, len: usize) -> KResult<()> {
        if lba + (len / 512) as u64 > self.sectors || lba > u32::MAX as u64 {
            return Err(Errno::EIO);
        }
        Ok(())
    }
}

impl BlockDevice for UsbDisk {
    fn name(&self) -> &str {
        &self.name
    }
    fn sector_count(&self) -> u64 {
        self.sectors
    }
    fn read_sectors(&self, lba: u64, buf: &mut [u8]) -> KResult<()> {
        self.check(lba, buf.len())?;
        for (i, chunk) in buf.chunks_mut(MAX_SECTORS * 512).enumerate() {
            let at = lba + (i * MAX_SECTORS) as u64;
            let n = (chunk.len() / 512) as u16;
            self.run(&cdb10(0x28, at, n), Data::In(chunk))?;
        }
        Ok(())
    }
    fn write_sectors(&self, lba: u64, data: &[u8]) -> KResult<()> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        self.check(lba, data.len())?;
        for (i, chunk) in data.chunks(MAX_SECTORS * 512).enumerate() {
            let at = lba + (i * MAX_SECTORS) as u64;
            let n = (chunk.len() / 512) as u16;
            self.run(&cdb10(0x2a, at, n), Data::Out(chunk))?;
        }
        Ok(())
    }
    fn flush(&self) -> KResult<()> {
        // Not every device knows SYNCHRONIZE CACHE; its failure is not
        // an error.
        let _ = self.run(&cdb10(0x35, 0, 0), Data::None);
        Ok(())
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn rdev(&self) -> u64 {
        self.rdev
    }
}

/// Sets up the mass storage interface of the device in `slot`, with
/// its endpoints (address, attributes, max packet size, interval).
pub(super) fn attach(x: &mut Xhci, slot: u32, place: Place, endpoints: &[(u8, u8, u16, u8)]) {
    let bulk = |dir_in: bool| {
        endpoints
            .iter()
            .find(|(a, attr, _, _)| attr & 3 == 2 && (a & 0x80 != 0) == dir_in)
            .copied()
    };
    let (Some(ein), Some(eout)) = (bulk(true), bulk(false)) else {
        return;
    };
    let (Some(in_ring), Some(out_ring)) = (Ring::new(), Ring::new()) else {
        return;
    };
    let eps_setup = [
        EpSetup {
            addr: eout.0,
            ty: EP_BULK_OUT,
            mps: eout.2 as u32 & 0x7ff,
            exp: 0,
            ring: &out_ring,
        },
        EpSetup {
            addr: ein.0,
            ty: EP_BULK_IN,
            mps: ein.2 as u32 & 0x7ff,
            exp: 0,
            ring: &in_ring,
        },
    ];
    if !x.configure(slot, place, &eps_setup, None) {
        crate::warn!("usb storage: slot {slot}: endpoints not configured");
        return;
    }
    let t = Target {
        slot,
        lun: 0,
        out_dci: xhci::dci_of(eout.0),
        in_dci: xhci::dci_of(ein.0),
        out_addr: eout.0,
        in_addr: ein.0,
    };
    let mut eps = Endpoints {
        out_ring,
        in_ring,
        tag: 0,
    };
    let mut inquiry = [0u8; 36];
    let cmd6 = |op: u8, b2: u8, len: u8| [op, 0, b2, 0, len, 0];
    if command(x, t, &mut eps, &cmd6(0x12, 0, 36), Data::In(&mut inquiry)).is_err() {
        crate::warn!("usb storage: slot {slot}: no answer to INQUIRY");
        return;
    }
    // A device may need a moment (and a TEST UNIT READY) to be ready.
    let mut cap = [0u8; 8];
    let mut ready = false;
    for _ in 0..100 {
        let _ = command(x, t, &mut eps, &[0; 6], Data::None);
        if command(x, t, &mut eps, &cdb10(0x25, 0, 0), Data::In(&mut cap)).is_ok() {
            ready = true;
            break;
        }
        // REQUEST SENSE: a card reader without a card says so; a disk that
        // still spins up gets the time.
        let mut sense = [0u8; 18];
        let _ = command(x, t, &mut eps, &cmd6(0x03, 0, 18), Data::In(&mut sense));
        if sense[12] == 0x3a {
            crate::info!("usb storage: slot {slot}: no medium");
            return;
        }
        crate::time::sleep_ms(50);
    }
    if !ready {
        crate::warn!("usb storage: slot {slot}: not ready");
        return;
    }
    let last = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64;
    let block_len = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
    if block_len != 512 {
        crate::warn!("usb storage: slot {slot}: {block_len}-byte blocks are not supported");
        return;
    }
    // MODE SENSE(6), all pages: the write-protect bit of its header.
    let mut mode = [0u8; 4];
    let read_only = command(x, t, &mut eps, &cmd6(0x1a, 0x3f, 4), Data::In(&mut mode)).is_ok()
        && mode[2] & 0x80 != 0;
    // The disk's name: the first free sdX.
    let mut taken: Vec<String> = FOUND.lock().iter().map(|(d, _)| d.name.clone()).collect();
    taken.extend(DISKS.lock().iter().map(|d| d.name.clone()));
    let free = |n: &u32| {
        let name = format!("sd{}", (b'a' + *n as u8) as char);
        block::find(&name).is_none() && !taken.contains(&name)
    };
    let Some(n) = (0..26u32).find(free) else {
        return;
    };
    let text = |b: &[u8]| String::from(String::from_utf8_lossy(b).trim());
    let disk = UsbDisk {
        name: format!("sd{}", (b'a' + n as u8) as char),
        target: t,
        sectors: last + 1,
        read_only,
        rdev: crate::fs::dev::makedev(MAJOR, n * 16),
        eps: Mutex::new(eps),
        controller: x.handle_to(),
        gone: AtomicBool::new(false),
    };
    crate::info!(
        "usb: port {} route {:#x}: storage \"{} {}\" as {} ({} MiB{})",
        place.root_port,
        place.route,
        text(&inquiry[8..16]),
        text(&inquiry[16..32]),
        disk.name,
        disk.sectors >> 11,
        if read_only { ", read-only" } else { "" }
    );
    FOUND.lock().push((Arc::new(disk), n * 16));
}

/// The device in `slot` of a controller is gone: if it was a disk, reads
/// and writes fail from now on.
pub(super) fn lost(controller: &Weak<Mutex<Xhci>>, slot: u32) {
    let is = |d: &Arc<UsbDisk>| d.target.slot == slot && d.controller.ptr_eq(controller);
    let mut lost = LOST.lock();
    let mut drop_from = |d: &Arc<UsbDisk>| {
        d.gone.store(true, Ordering::Relaxed);
        lost.push(d.name.clone());
    };
    DISKS
        .lock()
        .iter()
        .filter(|d| is(d))
        .for_each(&mut drop_from);
    FOUND.lock().retain(|(d, _)| !is(d));
}

/// Registers the disks found and takes out those lost (after the
/// controller has been let go of).
pub fn settle() {
    let lost = core::mem::take(&mut *LOST.lock());
    for name in lost {
        crate::info!("usb storage: {name} is gone");
        block::remove_disk(&name);
        DISKS.lock().retain(|d| d.name != name);
    }
    let found = core::mem::take(&mut *FOUND.lock());
    for (d, minor) in found {
        DISKS.lock().push(d.clone());
        block::register_disk(d, MAJOR, minor);
    }
}
