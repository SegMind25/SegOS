//! The vDSO: `clock_gettime`, `gettimeofday` and `time` without a system
//! call.
//!
//! Every program gets two pages: `[vvar]`, read-only, with what the clocks
//! are reckoned from, and `[vdso]`, the ELF image of vdso.s, whose functions
//! read the TSC and do the sum of [`crate::time::boot_ns`]. All programs
//! share the two frames; the C library finds them by `AT_SYSINFO_EHDR`.

use crate::abi::mman::{PROT_EXEC, PROT_READ};
use crate::abi::{Errno, KResult};
use crate::mm::vm::{AddressSpace, Kind};
use crate::mm::{PAGE_SIZE, frame, phys_to_virt};
use crate::sync::Once;
use core::sync::atomic::{AtomicU64, Ordering};

core::arch::global_asm!(include_str!("vdso.s"));

unsafe extern "C" {
    static vdso_image: u8;
    static vdso_image_end: u8;
}

/// What the image reads, at the start of the page before it.
#[repr(C)]
pub struct Data {
    /// The TSC's frequency; 0: ask the kernel.
    pub tsc_hz: AtomicU64,
    pub tsc_boot: AtomicU64,
    /// ns spent suspended.
    pub slept: AtomicU64,
    /// Not 0 while suspended: ask the kernel.
    pub frozen: AtomicU64,
    /// Unix time (ns) at `tsc_boot`.
    pub real_boot: AtomicU64,
}

/// The two frames: the data's and the image's.
static FRAMES: Once<[u64; 2]> = Once::new();

/// The data, once there is some.
pub fn data() -> Option<&'static Data> {
    FRAMES
        .get()
        .map(|f| unsafe { &*(phys_to_virt(f[0]) as *const Data) })
}

/// Makes the two pages, after the clock was calibrated.
pub fn init() {
    let (from, len) = unsafe {
        let start = &raw const vdso_image;
        (
            start,
            (&raw const vdso_image_end).offset_from(start) as usize,
        )
    };
    assert!(len <= PAGE_SIZE as usize);
    let (Some(data_page), Some(image)) = (frame::alloc_zeroed(), frame::alloc_zeroed()) else {
        return; // programs do without
    };
    unsafe { core::ptr::copy_nonoverlapping(from, phys_to_virt(image), len) };
    FRAMES.call_once(|| [data_page, image]);
    let d = data().unwrap();
    let (hz, boot, real) = crate::time::calibration();
    d.tsc_boot.store(boot, Ordering::Relaxed);
    d.real_boot.store(real, Ordering::Relaxed);
    d.tsc_hz.store(hz, Ordering::Release);
}

/// Maps the pages for a new program. Returns where the image is.
pub fn map(mm: &AddressSpace) -> KResult<u64> {
    let &[data_page, image] = FRAMES.get().ok_or(Errno::ENOENT)?;
    let at = mm.find_free(2 * PAGE_SIZE)?;
    mm.map(at, PAGE_SIZE, PROT_READ, Kind::Anon, false)?;
    mm.map_own(at, data_page, "[vvar]")?;
    let code = at + PAGE_SIZE;
    mm.map(code, PAGE_SIZE, PROT_READ | PROT_EXEC, Kind::Anon, false)?;
    mm.map_own(code, image, "[vdso]")?;
    Ok(code)
}
