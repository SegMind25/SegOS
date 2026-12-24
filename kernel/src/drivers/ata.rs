//! ATA disks and ATAPI (CD/DVD) drives, whatever they are connected to:
//! AHCI (`ahci`) and IDE (`ide`) controllers move the commands ([`Link`]),
//! this is what they mean. Disks become `sda`, `sdb`, …, drives read-only
//! `sr0`, `sr1`, … through SCSI READ(10) in PACKET commands.

use crate::abi::{Errno, KResult};
use crate::block::{self, BlockDevice, SECTOR_SIZE};
use crate::mm::{PAGE_SIZE, phys_to_virt};
use crate::sync::Mutex;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};

/// Linux's SCSI disk major (SATA disks go through libata's SCSI layer).
const MAJOR: u32 = 8;
static NEXT_DISK: AtomicU32 = AtomicU32::new(0);

/// Most data pages one command carries (128 KiB, 256 sectors).
pub const MAX_PAGES: usize = 32;
pub const PAGE: usize = PAGE_SIZE as usize;
pub const COMMAND_TIMEOUT_MS: u64 = 30_000;

// ATA commands.
pub const ATA_IDENTIFY: u8 = 0xec;
pub const ATA_READ_DMA: u8 = 0xc8;
pub const ATA_WRITE_DMA: u8 = 0xca;
pub const ATA_READ_DMA_EXT: u8 = 0x25;
pub const ATA_WRITE_DMA_EXT: u8 = 0x35;
pub const ATA_FLUSH_CACHE: u8 = 0xe7;
pub const ATA_FLUSH_CACHE_EXT: u8 = 0xea;
pub const ATA_PACKET: u8 = 0xa0;

// SCSI commands for ATAPI (CD/DVD) drives.
const SCSI_TEST_UNIT_READY: u8 = 0x00;
const SCSI_READ_CAPACITY: u8 = 0x25;
const SCSI_READ_10: u8 = 0x28;
/// Linux's SCSI CD-ROM major (`sr0`, `sr1`, …).
const CDROM_MAJOR: u32 = 11;
static NEXT_CDROM: AtomicU32 = AtomicU32::new(0);
/// A CD's block.
const CD_BLOCK: usize = 2048;

/// Polls `done` until it holds or `timeout_ms` passes, yielding the CPU
/// now and then.
pub fn poll(timeout_ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = crate::time::uptime_ms() + timeout_ms;
    let mut spins: u64 = 0;
    loop {
        if done() {
            return true;
        }
        spins += 1;
        if spins.is_multiple_of(1024) {
            if crate::time::uptime_ms() > deadline {
                return done();
            }
            crate::task::yield_now();
        }
        core::hint::spin_loop();
    }
}

/// A way to one device: one command at a time.
pub trait Link: Send + 'static {
    /// Of the driver, for the log.
    const NAME: &'static str;
    /// Gives the device `cmd` with `lba` and `count`, and moves `bytes` of
    /// [`pages`](Self::pages) (to the device if `write`).
    fn command(&mut self, cmd: u8, lba: u64, count: u16, bytes: usize, write: bool) -> KResult<()>;
    /// Gives it the SCSI command `cdb` and reads `bytes` into the pages.
    fn packet(&mut self, cdb: &[u8; 12], bytes: usize) -> KResult<()>;
    /// The memory the data goes through (physical addresses).
    fn pages(&self) -> &[u64; MAX_PAGES];
}

/// Whether `cmd` has addresses of 48 bits.
pub fn is_lba48(cmd: u8) -> bool {
    matches!(
        cmd,
        ATA_READ_DMA_EXT | ATA_WRITE_DMA_EXT | ATA_FLUSH_CACHE_EXT
    )
}

/// The device register for `cmd`, without which of a cable's two it is.
pub fn device(cmd: u8, lba: u64) -> u8 {
    if is_lba48(cmd) {
        0x40
    } else if cmd == ATA_IDENTIFY || cmd == ATA_FLUSH_CACHE {
        0
    } else {
        0x40 | ((lba >> 24) & 0xf) as u8
    }
}

struct Disk<L: Link> {
    name: String,
    sectors: u64,
    lba48: bool,
    minor: u32,
    rdev: u64,
    port: Mutex<L>,
}

impl<L: Link> Disk<L> {
    fn check(&self, lba: u64, len: usize) -> KResult<()> {
        if len == 0
            || !len.is_multiple_of(SECTOR_SIZE)
            || lba + (len / SECTOR_SIZE) as u64 > self.sectors
        {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    fn rw(&self, port: &mut L, lba: u64, bytes: usize, write: bool) -> KResult<()> {
        let count = (bytes / SECTOR_SIZE) as u16; // at most 256
        let cmd = match (self.lba48, write) {
            (true, false) => ATA_READ_DMA_EXT,
            (true, true) => ATA_WRITE_DMA_EXT,
            // LBA28: a count of 0 means 256 sectors.
            (false, false) => ATA_READ_DMA,
            (false, true) => ATA_WRITE_DMA,
        };
        port.command(cmd, lba, count, bytes, write)
    }
}

impl<L: Link> BlockDevice for Disk<L> {
    fn name(&self) -> &str {
        &self.name
    }
    fn sector_count(&self) -> u64 {
        self.sectors
    }
    fn rdev(&self) -> u64 {
        self.rdev
    }

    fn read_sectors(&self, lba: u64, buf: &mut [u8]) -> KResult<()> {
        self.check(lba, buf.len())?;
        let mut port = self.port.lock();
        for (i, chunk) in buf.chunks_mut(MAX_PAGES * PAGE).enumerate() {
            let sector = lba + (i * MAX_PAGES * PAGE / SECTOR_SIZE) as u64;
            self.rw(&mut port, sector, chunk.len(), false)?;
            for (p, part) in chunk.chunks_mut(PAGE).enumerate() {
                let src = phys_to_virt(port.pages()[p]);
                unsafe { core::ptr::copy_nonoverlapping(src, part.as_mut_ptr(), part.len()) };
            }
        }
        Ok(())
    }

    fn write_sectors(&self, lba: u64, data: &[u8]) -> KResult<()> {
        self.check(lba, data.len())?;
        let mut port = self.port.lock();
        for (i, chunk) in data.chunks(MAX_PAGES * PAGE).enumerate() {
            let sector = lba + (i * MAX_PAGES * PAGE / SECTOR_SIZE) as u64;
            for (p, part) in chunk.chunks(PAGE).enumerate() {
                let dst = phys_to_virt(port.pages()[p]);
                unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), dst, part.len()) };
            }
            self.rw(&mut port, sector, chunk.len(), true)?;
        }
        Ok(())
    }

    fn flush(&self) -> KResult<()> {
        let cmd = if self.lba48 {
            ATA_FLUSH_CACHE_EXT
        } else {
            ATA_FLUSH_CACHE
        };
        self.port.lock().command(cmd, 0, 0, 0, false)
    }
}

/// An ATAPI CD/DVD drive: `sr0`, read-only, with 2048-byte blocks shown
/// as 512-byte sectors (so a hybrid ISO's GPT, written for 512-byte
/// sectors, reads the same as on a USB stick).
struct Cdrom<L: Link> {
    name: String,
    /// In 512-byte sectors.
    sectors: u64,
    rdev: u64,
    port: Mutex<L>,
}

fn read10(lba: u32, blocks: u16) -> [u8; 12] {
    let l = lba.to_be_bytes();
    let n = blocks.to_be_bytes();
    [
        SCSI_READ_10,
        0,
        l[0],
        l[1],
        l[2],
        l[3],
        0,
        n[0],
        n[1],
        0,
        0,
        0,
    ]
}

impl<L: Link> BlockDevice for Cdrom<L> {
    fn name(&self) -> &str {
        &self.name
    }
    fn sector_count(&self) -> u64 {
        self.sectors
    }
    fn rdev(&self) -> u64 {
        self.rdev
    }
    fn read_only(&self) -> bool {
        true
    }

    fn read_sectors(&self, lba: u64, buf: &mut [u8]) -> KResult<()> {
        if buf.is_empty()
            || !buf.len().is_multiple_of(SECTOR_SIZE)
            || lba + (buf.len() / SECTOR_SIZE) as u64 > self.sectors
        {
            return Err(Errno::EIO);
        }
        let mut port = self.port.lock();
        let max_blocks = MAX_PAGES * PAGE / CD_BLOCK;
        let mut done = 0usize;
        while done < buf.len() {
            let byte = lba as usize * SECTOR_SIZE + done;
            let block = byte / CD_BLOCK;
            let skip = byte % CD_BLOCK;
            let want = buf.len() - done;
            let blocks = (skip + want).div_ceil(CD_BLOCK).min(max_blocks);
            let mut tries = 0;
            while port
                .packet(&read10(block as u32, blocks as u16), blocks * CD_BLOCK)
                .is_err()
            {
                tries += 1;
                if tries > 3 {
                    return Err(Errno::EIO);
                }
            }
            let n = (blocks * CD_BLOCK - skip).min(want);
            // Copy bytes [skip, skip + n) of the bounce pages.
            let mut copied = 0;
            while copied < n {
                let off = skip + copied;
                let page = off / PAGE;
                let in_page = off % PAGE;
                let len = (PAGE - in_page).min(n - copied);
                let src = unsafe { phys_to_virt(port.pages()[page]).add(in_page) };
                unsafe {
                    core::ptr::copy_nonoverlapping(src, buf[done + copied..].as_mut_ptr(), len)
                };
                copied += len;
            }
            done += n;
        }
        Ok(())
    }

    fn write_sectors(&self, _lba: u64, _data: &[u8]) -> KResult<()> {
        Err(Errno::EROFS)
    }

    fn flush(&self) -> KResult<()> {
        Ok(())
    }
}

type Failed = (&'static str, &'static str);

/// Waits for the drive and reads its disc's capacity.
fn setup_cdrom<L: Link>(mut port: L, place: &str) -> Result<Cdrom<L>, Failed> {
    let no = |e| (L::NAME, e);
    // The first commands after reset report a unit attention: retry.
    let mut ready = false;
    for _ in 0..10 {
        let tur = [SCSI_TEST_UNIT_READY, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        if port.packet(&tur, 0).is_ok() {
            ready = true;
            break;
        }
        crate::time::sleep_ms(50);
    }
    if !ready {
        return Err(no("no medium"));
    }
    let cap = [SCSI_READ_CAPACITY, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    port.packet(&cap, 8)
        .map_err(|_| no("READ CAPACITY failed"))?;
    let c = phys_to_virt(port.pages()[0]) as *const u8;
    let b = unsafe { core::slice::from_raw_parts(c, 8) };
    let last = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
    let size = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as usize;
    if size != CD_BLOCK {
        return Err(no("blocks are not 2048 bytes"));
    }
    let n = NEXT_CDROM.fetch_add(1, Ordering::Relaxed);
    let name = format!("sr{n}");
    let sectors = (last + 1) * (CD_BLOCK / SECTOR_SIZE) as u64;
    crate::info!(
        "{}: {place}: {name}: CD/DVD, {} MiB",
        L::NAME,
        sectors >> 11
    );
    Ok(Cdrom {
        name,
        sectors,
        rdev: crate::fs::dev::makedev(CDROM_MAJOR, n),
        port: Mutex::new(port),
    })
}

/// An IDENTIFY DEVICE word.
fn word(id: *const u8, n: usize) -> u16 {
    unsafe { core::ptr::read_unaligned(id.add(2 * n).cast::<u16>()) }
}

fn setup_disk<L: Link>(mut port: L, place: &str) -> Result<Disk<L>, Failed> {
    let no = |e| (L::NAME, e);
    port.command(ATA_IDENTIFY, 0, 0, 512, false)
        .map_err(|_| no("IDENTIFY DEVICE failed"))?;
    let id = phys_to_virt(port.pages()[0]) as *const u8;
    if word(id, 49) & 1 << 9 == 0 {
        return Err(no("disk without LBA addressing"));
    }
    // Logical sectors larger than 512 bytes (word 106 bit 12): unsupported.
    let w106 = word(id, 106);
    if w106 & 0xc000 == 0x4000 && w106 & 1 << 12 != 0 {
        let words = word(id, 117) as u32 | (word(id, 118) as u32) << 16;
        if words != 256 {
            return Err(no("logical sectors are not 512 bytes"));
        }
    }
    let lba48 = word(id, 83) & 1 << 10 != 0;
    let sectors = if lba48 {
        (0..4).fold(0u64, |acc, k| acc | (word(id, 100 + k) as u64) << (16 * k))
    } else {
        word(id, 60) as u64 | (word(id, 61) as u64) << 16
    };
    if sectors == 0 {
        return Err(no("disk reports no sectors"));
    }
    let mut model = [0u8; 40];
    for k in 0..20 {
        let w = word(id, 27 + k);
        model[2 * k] = (w >> 8) as u8;
        model[2 * k + 1] = w as u8;
    }
    let model = core::str::from_utf8(&model).unwrap_or("?").trim();

    let n = NEXT_DISK.fetch_add(1, Ordering::Relaxed);
    let name = if n < 26 {
        format!("sd{}", (b'a' + n as u8) as char)
    } else {
        format!(
            "sd{}{}",
            (b'a' + (n / 26 - 1) as u8) as char,
            (b'a' + (n % 26) as u8) as char
        )
    };
    crate::info!(
        "{}: {place}: {name}: {model}{}",
        L::NAME,
        if lba48 { "" } else { " (LBA28)" }
    );
    Ok(Disk {
        name,
        sectors,
        lba48,
        minor: n * 16,
        rdev: crate::fs::dev::makedev(MAJOR, n * 16),
        port: Mutex::new(port),
    })
}

/// Identifies the disk behind `link` and makes it a block device.
pub fn add_disk(link: impl Link, place: &str) {
    match setup_disk(link, place) {
        Ok(disk) => {
            let minor = disk.minor;
            block::register_disk(Arc::new(disk), MAJOR, minor);
        }
        Err((name, e)) => crate::warn!("{name}: {place}: {e}"),
    }
}

/// The same for a CD/DVD drive with a disc in it.
pub fn add_cdrom(link: impl Link, place: &str) {
    match setup_cdrom(link, place) {
        Ok(cd) => {
            let minor = (cd.rdev & 0xff) as u32;
            block::register_disk(Arc::new(cd), CDROM_MAJOR, minor);
        }
        Err((name, e)) => crate::info!("{name}: {place}: CD/DVD drive: {e}"),
    }
}
