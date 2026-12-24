//! AHCI: SATA disks behind a standard SATA host controller.
//!
//! Every implemented port with a disk or a CD/DVD drive attached (link up,
//! by its signature) becomes one of `ata`'s. Each port gets one page holding
//! its command list, received-FIS area and the single command table we
//! use: one command at a time (slot 0), completion polled, data through
//! bounce pages, one PRDT entry per page. Port multipliers are skipped.

use super::ata::{self, ATA_PACKET, COMMAND_TIMEOUT_MS, Link, MAX_PAGES, PAGE, poll};
use super::pci::{self, Bar};
use crate::abi::{Errno, KResult};
use crate::mm::{frame, paging, phys_to_virt};
use alloc::format;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

// HBA registers.
const HBA_CAP: usize = 0x00;
const HBA_GHC: usize = 0x04;
const HBA_IS: usize = 0x08;
const HBA_PI: usize = 0x0c;
const HBA_VS: usize = 0x10;
const HBA_CAP2: usize = 0x24;
const HBA_BOHC: usize = 0x28;

const CAP_S64A: u32 = 1 << 31;
const GHC_AE: u32 = 1 << 31;
const GHC_IE: u32 = 1 << 1;
const CAP2_BOH: u32 = 1;
const BOHC_BOS: u32 = 1;
const BOHC_OOS: u32 = 2;

// Port registers (offsets inside a port's 0x80 bytes).
const PX_CLB: usize = 0x00;
const PX_FB: usize = 0x08;
const PX_IS: usize = 0x10;
const PX_IE: usize = 0x14;
const PX_CMD: usize = 0x18;
const PX_TFD: usize = 0x20;
const PX_SIG: usize = 0x24;
const PX_SSTS: usize = 0x28;
const PX_SERR: usize = 0x30;
const PX_CI: usize = 0x38;

const CMD_ST: u32 = 1 << 0;
const CMD_SUD: u32 = 1 << 1;
const CMD_POD: u32 = 1 << 2;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;

const IS_TFES: u32 = 1 << 30;
const TFD_ERR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;

const SIG_ATA: u32 = 0x0000_0101;
const SIG_ATAPI: u32 = 0xeb14_0101;

// Layout of a port's page.
const CMD_LIST: u64 = 0;
const RECEIVED_FIS: u64 = 1024;
const CMD_TABLE: u64 = 2048;

#[derive(Clone, Copy)]
struct Mmio(u64);

impl Mmio {
    fn r32(self, off: usize) -> u32 {
        unsafe { read_volatile((self.0 + off as u64) as *const u32) }
    }
    fn w32(self, off: usize, v: u32) {
        unsafe { write_volatile((self.0 + off as u64) as *mut u32, v) }
    }
}

/// One port's registers and memory; behind the disk's mutex.
struct Port {
    regs: Mmio,
    /// Command list, received FIS and command table (see the layout above).
    mem: u64,
    data: [u64; MAX_PAGES],
}

impl Port {
    /// Stops the command engine and FIS receive.
    fn stop(&self) -> bool {
        let r = self.regs;
        r.w32(PX_CMD, r.r32(PX_CMD) & !CMD_ST);
        let ok = poll(500, || r.r32(PX_CMD) & CMD_CR == 0);
        r.w32(PX_CMD, r.r32(PX_CMD) & !CMD_FRE);
        ok & poll(500, || r.r32(PX_CMD) & CMD_FR == 0)
    }

    /// Points the port at our memory and starts FIS receive and commands.
    fn start(&self) -> bool {
        let r = self.regs;
        let clb = self.mem + CMD_LIST;
        let fb = self.mem + RECEIVED_FIS;
        r.w32(PX_CLB, clb as u32);
        r.w32(PX_CLB + 4, (clb >> 32) as u32);
        r.w32(PX_FB, fb as u32);
        r.w32(PX_FB + 4, (fb >> 32) as u32);
        r.w32(PX_SERR, !0);
        r.w32(PX_IS, !0);
        r.w32(PX_IE, 0);
        r.w32(PX_CMD, r.r32(PX_CMD) | CMD_FRE | CMD_SUD | CMD_POD);
        if !poll(500, || r.r32(PX_CMD) & CMD_FR != 0) {
            // Some HBAs only show FR once a FIS arrived; carry on.
        }
        if !poll(1000, || r.r32(PX_TFD) & (TFD_BSY | TFD_DRQ) == 0) {
            return false;
        }
        r.w32(PX_CMD, r.r32(PX_CMD) | CMD_ST);
        true
    }

    /// Puts `fis` (and an ATAPI command) in slot 0 with one PRDT entry per
    /// bounce page and waits for it. `what` and `lba` only name it in
    /// errors.
    fn run(
        &mut self,
        fis_bytes: &[u8; 20],
        acmd: Option<&[u8; 12]>,
        bytes: usize,
        write: bool,
        what: u32,
        lba: u64,
    ) -> KResult<()> {
        let r = self.regs;
        let pages = bytes.div_ceil(PAGE);
        // Command header 0: FIS of 5 dwords, ATAPI and write flags, PRDT
        // length.
        let hdr = phys_to_virt(self.mem + CMD_LIST).cast::<u32>();
        let table = self.mem + CMD_TABLE;
        unsafe {
            write_volatile(
                hdr,
                5 | if acmd.is_some() { 1 << 5 } else { 0 }
                    | if write { 1 << 6 } else { 0 }
                    | (pages as u32) << 16,
            );
            write_volatile(hdr.add(1), 0);
            write_volatile(hdr.add(2), table as u32);
            write_volatile(hdr.add(3), (table >> 32) as u32);
        }
        // Register FIS, host to device, and the ATAPI command at 0x40.
        let fis = phys_to_virt(table);
        for (i, &b) in fis_bytes.iter().enumerate() {
            unsafe { write_volatile(fis.add(i), b) };
        }
        for i in 0..16 {
            let b = acmd.and_then(|c| c.get(i).copied()).unwrap_or(0);
            unsafe { write_volatile(fis.add(0x40 + i), b) };
        }
        // One PRDT entry per page.
        let prdt = unsafe { fis.add(0x80) }.cast::<u32>();
        let mut left = bytes;
        for (p, &addr) in self.data.iter().enumerate().take(pages) {
            let chunk = left.min(PAGE);
            unsafe {
                write_volatile(prdt.add(4 * p), addr as u32);
                write_volatile(prdt.add(4 * p + 1), (addr >> 32) as u32);
                write_volatile(prdt.add(4 * p + 2), 0);
                write_volatile(prdt.add(4 * p + 3), chunk as u32 - 1);
            }
            left -= chunk;
        }
        fence(Ordering::SeqCst);

        if !poll(COMMAND_TIMEOUT_MS, || {
            r.r32(PX_TFD) & (TFD_BSY | TFD_DRQ) == 0
        }) {
            self.recover();
            return Err(Errno::EIO);
        }
        r.w32(PX_IS, !0);
        r.w32(PX_CI, 1);
        let mut failed = false;
        let done = poll(COMMAND_TIMEOUT_MS, || {
            if r.r32(PX_IS) & IS_TFES != 0 {
                failed = true;
                return true;
            }
            r.r32(PX_CI) & 1 == 0
        });
        fence(Ordering::SeqCst);
        if !done || failed || r.r32(PX_TFD) & TFD_ERR != 0 {
            // ATAPI drives fail commands as part of normal operation (no
            // medium, a unit attention after reset).
            if what & 0x100 == 0 {
                crate::warn!(
                    "ahci: command {what:#x} at {lba} failed (TFD {:#x}, IS {:#x}{})",
                    r.r32(PX_TFD),
                    r.r32(PX_IS),
                    if done { "" } else { ", timed out" }
                );
            }
            self.recover();
            return Err(Errno::EIO);
        }
        Ok(())
    }

    /// Restarts the port after an error.
    fn recover(&self) {
        self.stop();
        self.start();
    }
}

impl Link for Port {
    const NAME: &'static str = "ahci";

    fn command(&mut self, cmd: u8, lba: u64, count: u16, bytes: usize, write: bool) -> KResult<()> {
        let bytes_fis: [u8; 20] = [
            0x27,
            0x80,
            cmd,
            0,
            lba as u8,
            (lba >> 8) as u8,
            (lba >> 16) as u8,
            ata::device(cmd, lba),
            (lba >> 24) as u8,
            (lba >> 32) as u8,
            (lba >> 40) as u8,
            0,
            count as u8,
            (count >> 8) as u8,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        self.run(&bytes_fis, None, bytes, write, cmd as u32, lba)
    }

    fn packet(&mut self, cdb: &[u8; 12], bytes: usize) -> KResult<()> {
        let limit = bytes.min(0xfffe) as u16;
        let fis: [u8; 20] = [
            0x27,
            0x80,
            ATA_PACKET,
            if bytes > 0 { 1 } else { 0 }, // features: DMA
            0,
            limit as u8,
            (limit >> 8) as u8,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        self.run(&fis, Some(cdb), bytes, false, 0x100 | cdb[0] as u32, 0)
    }

    fn pages(&self) -> &[u64; MAX_PAGES] {
        &self.data
    }
}

/// Allocates port `i`'s memory and starts its command engine.
fn new_port(abar: Mmio, i: usize, dma_limit: u64) -> Result<Port, &'static str> {
    let regs = Mmio(abar.0 + 0x100 + 0x80 * i as u64);
    let alloc = || {
        if dma_limit == 0 {
            frame::alloc_zeroed()
        } else {
            frame::alloc_below(dma_limit)
        }
    };
    let oom = "out of memory";
    let mem = alloc().ok_or(oom)?;
    let mut data = [0u64; MAX_PAGES];
    for p in data.iter_mut() {
        *p = alloc().ok_or(oom)?;
    }
    let port = Port { regs, mem, data };
    if !port.stop() {
        return Err("port engine does not stop");
    }
    if !port.start() {
        return Err("device stays busy");
    }
    Ok(port)
}

fn setup(d: &pci::Device) -> Result<(), &'static str> {
    let Some(Bar::Memory { addr, size }) = d.bar(5) else {
        return Err("BAR5 (ABAR) is not a memory BAR");
    };
    d.enable();
    let abar = Mmio(paging::map_device(addr, size.max(0x1100)).map_err(|_| "cannot map ABAR")?);

    // Take the controller from the firmware if it still claims it.
    if abar.r32(HBA_CAP2) & CAP2_BOH != 0 {
        abar.w32(HBA_BOHC, abar.r32(HBA_BOHC) | BOHC_OOS);
        poll(2000, || abar.r32(HBA_BOHC) & BOHC_BOS == 0);
    }
    abar.w32(HBA_GHC, (abar.r32(HBA_GHC) | GHC_AE) & !GHC_IE);
    abar.w32(HBA_IS, !0);

    let cap = abar.r32(HBA_CAP);
    let dma_limit = if cap & CAP_S64A == 0 { 1u64 << 32 } else { 0 };
    let vs = abar.r32(HBA_VS);
    let pi = abar.r32(HBA_PI);
    crate::debug!(
        "ahci at {:?}: AHCI {}.{}, ports {pi:#x}",
        d.addr,
        vs >> 16,
        (vs >> 8) & 0xff
    );

    for i in 0..32 {
        if pi & 1 << i == 0 {
            continue;
        }
        let regs = Mmio(abar.0 + 0x100 + 0x80 * i as u64);
        let ssts = regs.r32(PX_SSTS);
        // Device present and communication established, interface active.
        if ssts & 0xf != 3 || (ssts >> 8) & 0xf != 1 {
            continue;
        }
        let sig = regs.r32(PX_SIG);
        let add = match sig {
            SIG_ATA => ata::add_disk as fn(Port, &str),
            SIG_ATAPI => ata::add_cdrom,
            _ => {
                crate::debug!("ahci: port {i}: signature {sig:#x}, skipped");
                continue;
            }
        };
        match new_port(abar, i, dma_limit) {
            Ok(port) => add(port, &format!("port {i}")),
            Err(e) => crate::warn!("ahci: port {i}: {e}"),
        }
    }
    Ok(())
}

pub const PCI: pci::Driver = pci::Driver {
    name: "ahci",
    takes: |d| d.kind() == (0x01, 0x06, 0x01),
    start: setup,
};
