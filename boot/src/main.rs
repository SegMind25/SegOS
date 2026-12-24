//! segboot: the SegOS UEFI bootloader.
//!
//! Loads `\boot\segkernel` (an ELF64 executable) and, if present,
//! `\boot\initramfs` from the partition segboot itself was loaded from,
//! checks their signatures if Secure Boot is on, builds the page tables described in the `bootinfo` crate, exits boot
//! services and jumps to the kernel.

#![no_std]
#![no_main]

mod console;
mod efi;
mod elf;
mod mem;
mod menu;
mod paging;

use bootinfo::{
    BootFrom, BootInfo, Framebuffer, HHDM_OFFSET, MAGIC, MemoryRegion, PixelFormat, VERSION,
};
use core::arch::asm;
use core::ffi::c_void;
use core::fmt;
use core::ptr::null_mut;
use paging::{PAGE, PageTables};

const KERNEL_PATH_STR: &str = "\\boot\\segkernel";
static KERNEL_PATH: [u16; KERNEL_PATH_STR.len() + 1] = ucs2(KERNEL_PATH_STR);
const INITRAMFS_PATH_STR: &str = "\\boot\\initramfs";
static INITRAMFS_PATH: [u16; INITRAMFS_PATH_STR.len() + 1] = ucs2(INITRAMFS_PATH_STR);

const MENU_PATH_STR: &str = "\\boot\\menu";
static MENU_PATH: [u16; MENU_PATH_STR.len() + 1] = ucs2(MENU_PATH_STR);

const SECURE_BOOT_STR: &str = "SecureBoot";
static SECURE_BOOT: [u16; SECURE_BOOT_STR.len() + 1] = ucs2(SECURE_BOOT_STR);

/// The key the kernel and the initramfs are signed with (`cargo xtask`
/// sets it), in hexadecimal.
const KEY: Option<&str> = option_env!("SEGOS_BOOT_PUBLIC");

const STACK_SIZE: u64 = 64 * 1024;
const GIB: u64 = 1 << 30;
/// Read files in pieces this large (some firmware dislikes huge reads).
const READ_CHUNK: usize = 1 << 20;

/// ASCII string to a NUL-terminated UCS-2 array.
const fn ucs2<const N: usize>(s: &str) -> [u16; N] {
    let b = s.as_bytes();
    let mut out = [0u16; N];
    let mut i = 0;
    while i < b.len() {
        out[i] = b[i] as u16;
        i += 1;
    }
    out
}

/// A boot failure: what went wrong (and with which file), plus the
/// firmware's status if any.
struct Error {
    file: Option<&'static str>,
    msg: &'static str,
    status: Option<efi::Status>,
}

impl Error {
    fn new(msg: &'static str) -> Self {
        Error {
            file: None,
            msg,
            status: None,
        }
    }

    fn file(self, name: &'static str) -> Self {
        Error {
            file: Some(name),
            ..self
        }
    }
}

impl From<&'static str> for Error {
    fn from(msg: &'static str) -> Self {
        Error::new(msg)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(file) = self.file {
            write!(f, "{file}: ")?;
        }
        f.write_str(self.msg)?;
        if let Some(s) = self.status {
            write!(f, ": {} ({s:#x})", efi::status_name(s))?;
        }
        Ok(())
    }
}

/// Turns an EFI status into a `Result`, attaching `msg` on failure.
fn check(s: efi::Status, msg: &'static str) -> Result<(), Error> {
    if s == efi::SUCCESS {
        Ok(())
    } else {
        Err(Error {
            file: None,
            msg,
            status: Some(s),
        })
    }
}

#[unsafe(no_mangle)]
/// # Safety
/// Called by the firmware with its image handle and system table.
pub unsafe extern "efiapi" fn efi_main(
    image: efi::Handle,
    st: *mut efi::SystemTable,
) -> efi::Status {
    console::serial_init();
    // SAFETY: the firmware passes a valid system table.
    let st = unsafe { &*st };
    console::set_con_out(st.con_out);
    info!("SegOS bootloader {}", env!("CARGO_PKG_VERSION"));
    let Err(e) = boot(image, st);
    info!("error: {e}");
    info!("cannot boot SegOS; returning to the firmware in 10 seconds");
    // SAFETY: boot services are still active on every error path of boot().
    unsafe { ((*st.boot_services).stall)(10_000_000) };
    e.status.unwrap_or(efi::LOAD_ERROR)
}

/// A file read from the boot partition into pool memory (`LoaderData`,
/// which the kernel sees as `BootloaderReclaimable`).
struct FileData {
    data: *mut u8,
    len: usize,
}

/// A file segboot reads: its UCS-2 path and its name for messages.
struct BootFile<'a> {
    path: &'a [u16],
    name: &'static str,
    /// The name its signature is for: the last part of its path.
    signed: &'a str,
}

const KERNEL_FILE: BootFile = BootFile {
    path: &KERNEL_PATH,
    name: "\\boot\\segkernel",
    signed: "segkernel",
};
const INITRAMFS_FILE: BootFile = BootFile {
    path: &INITRAMFS_PATH,
    name: "\\boot\\initramfs",
    signed: "initramfs",
};

/// The installer makes it where other systems may be on the computer:
/// segboot then asks which to start.
const MENU_FILE: BootFile = BootFile {
    path: &MENU_PATH,
    name: "\\boot\\menu",
    signed: "menu",
};

/// Where the processors' microcode updates are, one file for each.
const MICROCODE_STR: &str = "\\boot\\ucode\\";
static MICROCODE: [u16; MICROCODE_STR.len() + 1] = ucs2(MICROCODE_STR);

/// This processor's updates, if the boot partition has them. SegOS starts
/// without them too: whatever is wrong with the file, it goes on.
fn microcode(bs: &efi::BootServices, root: *mut efi::File, secure_boot: bool) -> Option<FileData> {
    let (name, len) = microcode::Cpu::this()?.file();
    let name = name.get(..len)?;
    let mut path = [0u16; MICROCODE_STR.len() + microcode::NAME + 1];
    path[..MICROCODE_STR.len()].copy_from_slice(&MICROCODE[..MICROCODE_STR.len()]);
    for (to, &c) in path[MICROCODE_STR.len()..].iter_mut().zip(name) {
        *to = c as u16;
    }
    let file = BootFile {
        path: &path,
        name: "the processor's microcode",
        signed: core::str::from_utf8(name).ok()?,
    };
    let found = read_file(bs, root, &file).and_then(|f| {
        let Some(mut data) = f else { return Ok(None) };
        check_signature(&file, &mut data, secure_boot)?;
        Ok(Some(data))
    });
    match found {
        Ok(Some(f)) => {
            info!("microcode {}: {} KiB", file.signed, f.len.div_ceil(1024));
            Some(f)
        }
        Ok(None) => None,
        Err(e) => {
            info!("{e}: starting without it");
            None
        }
    }
}

/// Whether the firmware checks what it starts.
fn secure_boot(st: &efi::SystemTable) -> bool {
    let mut on = 0u8;
    let mut size = 1;
    // SAFETY: valid runtime services, a NUL-terminated name and a buffer
    // of `size` bytes.
    let s = unsafe {
        ((*st.runtime_services).get_variable)(
            SECURE_BOOT.as_ptr(),
            &efi::GLOBAL_VARIABLE_GUID,
            null_mut(),
            &mut size,
            (&raw mut on).cast(),
        )
    };
    s == efi::SUCCESS && on == 1
}

/// Takes the signature off a file's end; with Secure Boot, it must be good.
fn check_signature(file: &BootFile, data: &mut FileData, secure_boot: bool) -> Result<(), Error> {
    // SAFETY: read_whole filled `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(data.data, data.len) };
    let (contents, signature) = segsign::boot::split(bytes);
    data.len = contents.len();
    if !secure_boot {
        return Ok(());
    }
    let signature = signature.ok_or(Error::new("is not signed").file(file.name))?;
    let mut key = [0u8; 32];
    let digits = KEY.ok_or("this bootloader was built without a Secure Boot key")?;
    for (k, pair) in key.iter_mut().zip(digits.as_bytes().chunks(2)) {
        let digit = |i: usize| pair.get(i).and_then(|&d| (d as char).to_digit(16));
        *k = (digit(0).zip(digit(1)))
            .map(|(a, b)| (a * 16 + b) as u8)
            .ok_or("this bootloader has a bad Secure Boot key")?;
    }
    if !segsign::boot::good(&key, file.signed, contents, signature) {
        return Err(Error::new("the signature is wrong").file(file.name));
    }
    Ok(())
}

fn protocol<T>(
    bs: &efi::BootServices,
    handle: efi::Handle,
    guid: &efi::Guid,
    what: &'static str,
) -> Result<*mut T, Error> {
    let mut p: *mut c_void = null_mut();
    // SAFETY: valid handle, GUID and out pointer.
    check(unsafe { (bs.handle_protocol)(handle, guid, &mut p) }, what)?;
    Ok(p.cast())
}

/// Where segboot was loaded from, by its device's path.
fn boot_device(bs: &efi::BootServices, image: efi::Handle) -> (BootFrom, [u8; 16]) {
    const MEDIA: u8 = 4;
    const HARD_DRIVE: u8 = 1;
    const CDROM: u8 = 2;
    const END: u8 = 0x7f;
    let unknown = (BootFrom::Unknown, [0; 16]);
    let node = protocol::<efi::LoadedImage>(bs, image, &efi::LOADED_IMAGE_GUID, "").and_then(|l| {
        // SAFETY: the firmware returned a valid protocol interface.
        let device = unsafe { (*l).device_handle };
        protocol::<efi::DevicePathNode>(bs, device, &efi::DEVICE_PATH_GUID, "")
    });
    let Ok(mut node) = node else {
        return unknown;
    };
    // A path has a few nodes; one without an end is not followed forever.
    for _ in 0..64 {
        // SAFETY: the firmware's path is made of nodes of their lengths,
        // and an end node.
        unsafe {
            let head = node.read_unaligned();
            let len = u16::from_le_bytes(head.length) as usize;
            match (head.ty, head.subtype) {
                // Partition number, start, size, signature, the partition
                // table's kind (2: GPT), the signature's (2: a GUID).
                (MEDIA, HARD_DRIVE) if len >= 42 => {
                    let b = node.cast::<u8>();
                    if b.add(40).read() != 2 || b.add(41).read() != 2 {
                        return unknown;
                    }
                    let guid = b.add(24).cast::<[u8; 16]>().read_unaligned();
                    return (BootFrom::Partition, guid);
                }
                (MEDIA, CDROM) => return (BootFrom::Disc, [0; 16]),
                (END, _) => break,
                _ if len < 4 => break,
                _ => node = node.byte_add(len),
            }
        }
    }
    unknown
}

/// The root directory of the partition segboot was loaded from.
fn open_boot_volume(bs: &efi::BootServices, image: efi::Handle) -> Result<*mut efi::File, Error> {
    let loaded: *mut efi::LoadedImage = protocol(
        bs,
        image,
        &efi::LOADED_IMAGE_GUID,
        "cannot get the loaded image protocol",
    )?;
    // SAFETY: the firmware returned a valid protocol interface.
    let device = unsafe { (*loaded).device_handle };
    let fs: *mut efi::SimpleFileSystem = protocol(
        bs,
        device,
        &efi::SIMPLE_FILE_SYSTEM_GUID,
        "the boot partition has no file system the firmware can read",
    )?;
    let mut root: *mut efi::File = null_mut();
    // SAFETY: valid protocol interface and out pointer.
    check(
        unsafe { ((*fs).open_volume)(fs, &mut root) },
        "cannot open the boot partition",
    )?;
    Ok(root)
}

/// Reads `file` from the boot volume; `Ok(None)` if it does not exist.
fn read_file(
    bs: &efi::BootServices,
    root: *mut efi::File,
    file: &BootFile,
) -> Result<Option<FileData>, Error> {
    let mut handle: *mut efi::File = null_mut();
    // SAFETY: valid directory handle, NUL-terminated path, out pointer.
    let s = unsafe {
        ((*root).open)(
            root,
            &mut handle,
            file.path.as_ptr(),
            efi::FILE_MODE_READ,
            0,
        )
    };
    if s == efi::NOT_FOUND {
        return Ok(None);
    }
    check(s, "cannot open the file").map_err(|e| e.file(file.name))?;
    // SAFETY: `handle` is an open file.
    let result = unsafe { read_whole(bs, handle) }.map_err(|e| e.file(file.name));
    // SAFETY: as above; closed exactly once.
    unsafe { ((*handle).close)(handle) };
    result.map(Some)
}

/// Reads an open file completely into pool memory.
unsafe fn read_whole(bs: &efi::BootServices, file: *mut efi::File) -> Result<FileData, Error> {
    let mut info = [0u64; 128];
    let mut size = core::mem::size_of_val(&info);
    // SAFETY: valid file and a buffer of `size` bytes.
    unsafe {
        check(
            ((*file).get_info)(
                file,
                &efi::FILE_INFO_GUID,
                &mut size,
                info.as_mut_ptr().cast(),
            ),
            "cannot get the file size",
        )?;
        let info = &*(info.as_ptr() as *const efi::FileInfo);
        if info.attribute & efi::FILE_DIRECTORY != 0 {
            return Err(Error::new("is a directory"));
        }
        let len = info.file_size as usize;
        if len == 0 {
            return Err(Error::new("is empty"));
        }
        let mut data: *mut u8 = null_mut();
        check(
            (bs.allocate_pool)(efi::LOADER_DATA, len, &mut data),
            "out of memory reading the file",
        )?;
        let mut done = 0;
        while done < len {
            let mut n = (len - done).min(READ_CHUNK);
            let s = ((*file).read)(file, &mut n, data.add(done).cast());
            if s != efi::SUCCESS || n == 0 {
                (bs.free_pool)(data);
                if s == efi::SUCCESS {
                    return Err(Error::new("unexpected end of file"));
                }
                return Err(Error {
                    file: None,
                    msg: "read error",
                    status: Some(s),
                });
            }
            done += n;
        }
        Ok(FileData { data, len })
    }
}

/// The kernel's segments, loaded into one physically contiguous block.
struct Kernel {
    phys: u64,
    virt: u64,
    pages: u64,
    entry: u64,
}

fn load_kernel(
    bs: *mut efi::BootServices,
    elf: &elf::Elf,
    pt: &mut PageTables,
) -> Result<Kernel, Error> {
    let lo = elf.segments().map(|s| s.vaddr).min().unwrap() & !(PAGE - 1);
    let hi = elf.segments().map(|s| s.vaddr + s.memsz).max().unwrap();
    let pages = (hi - lo).div_ceil(PAGE);
    let phys = mem::allocate_pages(bs, efi::ALLOCATE_ANY_PAGES, mem::RECLAIMABLE_TYPE, pages, 0)
        .map_err(|s| Error {
            file: None,
            msg: "out of memory for the kernel image",
            status: Some(s),
        })?;
    // SAFETY: freshly allocated, identity-mapped pages. Zeroing the whole
    // block also zeroes .bss and any gaps between segments.
    unsafe { core::ptr::write_bytes(phys as *mut u8, 0, (pages * PAGE) as usize) };
    for s in elf.segments() {
        let dst = phys + (s.vaddr - lo);
        let src = elf.bytes(&s);
        // SAFETY: `dst..dst + filesz` lies inside the block (filesz <= memsz).
        unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst as *mut u8, src.len()) };
        let first = s.vaddr & !(PAGE - 1);
        let mut v = first;
        while v < s.vaddr + s.memsz {
            pt.map_4k(
                v,
                phys + (v - lo),
                s.flags & elf::PF_W != 0,
                s.flags & elf::PF_X != 0,
            )?;
            v += PAGE;
        }
    }
    Ok(Kernel {
        phys,
        virt: lo,
        pages,
        entry: elf.entry,
    })
}

const NO_FRAMEBUFFER: Framebuffer = Framebuffer {
    address: 0,
    width: 0,
    height: 0,
    pitch: 0,
    bpp: 0,
    format: PixelFormat::Bgrx,
    _reserved: 0,
};

fn pixel_format(f: u32) -> Option<PixelFormat> {
    match f {
        efi::PIXEL_RGB_RESERVED_8BIT => Some(PixelFormat::Rgbx),
        efi::PIXEL_BGR_RESERVED_8BIT => Some(PixelFormat::Bgrx),
        // PixelBitMask and PixelBltOnly: no linear 32-bit framebuffer we
        // can describe.
        _ => None,
    }
}

/// The GOP framebuffer: the current mode if it is 32-bit RGBX/BGRX,
/// otherwise the largest mode that is.
fn framebuffer(bs: &efi::BootServices, st: &efi::SystemTable) -> (Framebuffer, u64) {
    let mut gop: *mut c_void = null_mut();
    // SAFETY: valid GUID and out pointers. Prefer the GOP on the console.
    let found = unsafe {
        (bs.handle_protocol)(st.console_out_handle, &efi::GRAPHICS_OUTPUT_GUID, &mut gop)
            == efi::SUCCESS
            || (bs.locate_protocol)(&efi::GRAPHICS_OUTPUT_GUID, null_mut(), &mut gop)
                == efi::SUCCESS
    };
    if !found || gop.is_null() {
        info!("no graphics output protocol: booting without a framebuffer");
        return (NO_FRAMEBUFFER, 0);
    }
    let gop = gop as *mut efi::GraphicsOutput;
    // SAFETY: the GOP interface and its mode structures are valid while boot
    // services are active.
    unsafe {
        let mode = (*gop).mode;
        if pixel_format((*(*mode).info).pixel_format).is_none() {
            let mut best: Option<(u32, u64)> = None;
            for m in 0..(*mode).max_mode {
                let mut size = 0;
                let mut info: *const efi::GraphicsModeInfo = core::ptr::null();
                if ((*gop).query_mode)(gop, m, &mut size, &mut info) != efi::SUCCESS {
                    continue;
                }
                let area =
                    (*info).horizontal_resolution as u64 * (*info).vertical_resolution as u64;
                if pixel_format((*info).pixel_format).is_some()
                    && best.is_none_or(|(_, a)| area > a)
                {
                    best = Some((m, area));
                }
                (bs.free_pool)(info as *mut u8);
            }
            if let Some((m, _)) = best {
                ((*gop).set_mode)(gop, m);
            }
        }
        let mode = (*gop).mode;
        let info = &*(*mode).info;
        let Some(format) = pixel_format(info.pixel_format) else {
            info!("graphics mode has no 32-bit linear framebuffer: booting without one");
            return (NO_FRAMEBUFFER, 0);
        };
        let pitch = info.pixels_per_scan_line * 4;
        let fb = Framebuffer {
            address: (*mode).frame_buffer_base,
            width: info.horizontal_resolution,
            height: info.vertical_resolution,
            pitch,
            bpp: 32,
            format,
            _reserved: 0,
        };
        let size = ((*mode).frame_buffer_size as u64).max(pitch as u64 * fb.height as u64);
        (fb, size)
    }
}

fn find_rsdp(st: &efi::SystemTable) -> u64 {
    if st.configuration_table.is_null() {
        return 0;
    }
    // SAFETY: the firmware provides `number_of_table_entries` entries.
    let tables =
        unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_table_entries) };
    let find = |g: efi::Guid| {
        tables
            .iter()
            .find(|t| t.vendor_guid == g)
            .map(|t| t.vendor_table as u64)
    };
    find(efi::ACPI_20_TABLE_GUID)
        .or_else(|| find(efi::ACPI_10_TABLE_GUID))
        .unwrap_or(0)
}

fn alloc_reclaimable(
    bs: *mut efi::BootServices,
    bytes: u64,
    what: &'static str,
) -> Result<u64, Error> {
    let pages = bytes.div_ceil(PAGE);
    let p = mem::allocate_pages(bs, efi::ALLOCATE_ANY_PAGES, mem::RECLAIMABLE_TYPE, pages, 0)
        .map_err(|s| Error {
            file: None,
            msg: what,
            status: Some(s),
        })?;
    // SAFETY: freshly allocated, identity-mapped pages.
    unsafe { core::ptr::write_bytes(p as *mut u8, 0, (pages * PAGE) as usize) };
    Ok(p)
}

fn boot(image: efi::Handle, st: &efi::SystemTable) -> Result<core::convert::Infallible, Error> {
    let bs_ptr = st.boot_services;
    // SAFETY: valid while boot services are active, i.e. for all of boot()
    // until ExitBootServices succeeds.
    let bs = unsafe { &*bs_ptr };
    // No firmware watchdog reset while we work.
    // SAFETY: plain boot service call.
    unsafe { (bs.set_watchdog_timer)(0, 0, 0, core::ptr::null()) };

    // SAFETY: reading CR4 has no side effects.
    let cr4: u64 = unsafe {
        let v;
        asm!("mov {}, cr4", out(reg) v, options(nomem, nostack));
        v
    };
    if cr4 & (1 << 12) != 0 {
        return Err(Error::new(
            "the firmware enabled 5-level paging, which segboot does not support",
        ));
    }

    let (boot_from, boot_partition) = boot_device(bs, image);
    let root = open_boot_volume(bs, image)?;
    if let Ok(Some(f)) = read_file(bs, root, &MENU_FILE) {
        // SAFETY: allocated by read_whole.
        unsafe { (bs.free_pool)(f.data) };
        menu::show(st, bs);
    }
    info!("loading {}", KERNEL_FILE.name);
    let file = read_file(bs, root, &KERNEL_FILE);
    let initramfs = match file {
        Ok(Some(_)) => {
            info!("loading {}", INITRAMFS_FILE.name);
            read_file(bs, root, &INITRAMFS_FILE)
        }
        _ => Ok(None),
    };
    let secure = secure_boot(st);
    let microcode = microcode(bs, root, secure);
    // SAFETY: the root directory was opened above and is closed once.
    unsafe { ((*root).close)(root) };
    let mut file = file?.ok_or(Error::new(
        "kernel not found: \\boot\\segkernel is missing from the boot partition",
    ))?;
    let mut initramfs = initramfs?;
    if secure {
        info!("Secure Boot is on: checking the signatures");
    }
    check_signature(&KERNEL_FILE, &mut file, secure)?;
    if let Some(f) = &mut initramfs {
        check_signature(&INITRAMFS_FILE, f, secure)?;
    }
    match &initramfs {
        Some(f) => info!("initramfs: {} KiB", f.len.div_ceil(1024)),
        None => info!("no \\boot\\initramfs: the kernel starts without one"),
    }
    // SAFETY: read_whole filled `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(file.data, file.len) };
    let elf = match elf::Elf::parse(bytes) {
        Ok(e) => e,
        Err(msg) => {
            info!("bad kernel ELF: {msg}");
            // SAFETY: allocated by read_whole.
            unsafe { (bs.free_pool)(file.data) };
            return Err(Error::new("\\boot\\segkernel is not a valid SegOS kernel"));
        }
    };

    let mut pt = PageTables::new(bs_ptr)?;
    let kernel = load_kernel(bs_ptr, &elf, &mut pt)?;
    // SAFETY: allocated by read_whole; the segments have been copied.
    unsafe { (bs.free_pool)(file.data) };
    info!(
        "kernel loaded: {} KiB at {:#x}, entry {:#x}",
        kernel.pages * 4,
        kernel.phys,
        kernel.entry
    );

    let (fb, fb_size) = framebuffer(bs, st);
    if fb.address != 0 {
        info!(
            "framebuffer {}x{} at {:#x}, pitch {}, {:?}",
            fb.width, fb.height, fb.address, fb.pitch, fb.format
        );
    }
    let rsdp = find_rsdp(st);
    if rsdp == 0 {
        info!("warning: no ACPI RSDP in the configuration table");
    }

    // Size the memory map buffers now, with room to spare: every allocation
    // from here on can split a map entry.
    let mut map_size = 0usize;
    let mut map_key = 0usize;
    let mut desc_size = 0usize;
    let mut desc_version = 0u32;
    // SAFETY: a zero-sized query only writes the out parameters.
    let s = unsafe {
        (bs.get_memory_map)(
            &mut map_size,
            null_mut(),
            &mut map_key,
            &mut desc_size,
            &mut desc_version,
        )
    };
    if s != efi::BUFFER_TOO_SMALL || desc_size < core::mem::size_of::<efi::MemoryDescriptor>() {
        return Err(Error {
            file: None,
            msg: "cannot query the memory map size",
            status: Some(s),
        });
    }
    let raw_cap = (map_size * 2 + 64 * desc_size) as u64;
    let raw_map = alloc_reclaimable(bs_ptr, raw_cap, "out of memory for the memory map")?;
    let regions_cap = raw_cap as usize / desc_size + 8;
    let regions_phys = alloc_reclaimable(
        bs_ptr,
        (regions_cap * core::mem::size_of::<MemoryRegion>()) as u64,
        "out of memory for the memory map",
    )?;
    let info_phys = alloc_reclaimable(
        bs_ptr,
        core::mem::size_of::<BootInfo>() as u64,
        "out of memory for the boot information",
    )?;
    let stack_phys = alloc_reclaimable(bs_ptr, STACK_SIZE, "out of memory for the kernel stack")?;

    // Highest address to direct-map and identity-map.
    let mut size = raw_cap as usize;
    // SAFETY: the buffer holds `size` bytes.
    check(
        unsafe {
            (bs.get_memory_map)(
                &mut size,
                raw_map as *mut efi::MemoryDescriptor,
                &mut map_key,
                &mut desc_size,
                &mut desc_version,
            )
        },
        "cannot read the memory map",
    )?;
    let top = mem::top_of_ram(raw_map, size, desc_size)
        .max(4 * GIB)
        .max(fb.address + fb_size)
        .next_multiple_of(GIB);
    let gib_pages = paging::has_gib_pages();
    pt.map_large(0, 0, top, true, gib_pages)?;
    pt.map_large(HHDM_OFFSET, 0, top, false, gib_pages)?;
    info!(
        "page tables at {:#x}: {} GiB mapped with {} pages, {} KiB of tables",
        pt.pml4,
        top / GIB,
        if gib_pages { "1 GiB" } else { "2 MiB" },
        pt.used * 4
    );

    let info = info_phys as *mut BootInfo;
    // SAFETY: a zeroed, page-sized, page-aligned allocation.
    unsafe {
        info.write(BootInfo {
            magic: MAGIC,
            version: VERSION,
            _reserved: 0,
            hhdm_offset: HHDM_OFFSET,
            kernel_phys_base: kernel.phys,
            kernel_virt_base: kernel.virt,
            memory_map: (HHDM_OFFSET + regions_phys) as *const MemoryRegion,
            memory_map_len: 0,
            framebuffer: fb,
            rsdp,
            initramfs: initramfs.as_ref().map_or(0, |f| f.data as u64),
            initramfs_len: initramfs.as_ref().map_or(0, |f| f.len as u64),
            boot_from,
            boot_partition,
            efi_system_table: st as *const efi::SystemTable as u64,
            microcode: microcode.as_ref().map_or(0, |f| f.data as u64),
            microcode_len: microcode.as_ref().map_or(0, |f| f.len as u64),
        })
    };

    info!("exiting boot services");
    console::drop_con_out();
    let mut tries = 0;
    loop {
        let mut size = raw_cap as usize;
        // SAFETY: the buffer holds `size` bytes. After a failed
        // ExitBootServices only GetMemoryMap and ExitBootServices are used.
        let s = unsafe {
            (bs.get_memory_map)(
                &mut size,
                raw_map as *mut efi::MemoryDescriptor,
                &mut map_key,
                &mut desc_size,
                &mut desc_version,
            )
        };
        if s != efi::SUCCESS {
            fatal(format_args!("cannot read the final memory map ({s:#x})"));
        }
        // SAFETY: the key belongs to the map just read.
        let s = unsafe { (bs.exit_boot_services)(image, map_key) };
        if s == efi::SUCCESS {
            map_size = size;
            break;
        }
        tries += 1;
        if s != efi::INVALID_PARAMETER || tries == 16 {
            fatal(format_args!("ExitBootServices failed ({s:#x})"));
        }
    }

    // Boot services are gone: from here on only COM1 works.
    let fb_range = if fb.address != 0 {
        (fb.address, fb.address + fb_size)
    } else {
        (0, 0)
    };
    // SAFETY: allocated above with room for `regions_cap` entries; every
    // entry is written before it is read.
    let out =
        unsafe { core::slice::from_raw_parts_mut(regions_phys as *mut MemoryRegion, regions_cap) };
    let kernel_range = (kernel.phys, kernel.phys + kernel.pages * PAGE);
    let len = match mem::convert(raw_map, map_size, desc_size, fb_range, kernel_range, out) {
        Ok(n) => n,
        Err(e) => fatal(format_args!("{e}")),
    };
    let usable: u64 = out[..len]
        .iter()
        .filter(|r| r.kind == bootinfo::MemoryKind::Usable)
        .map(|r| r.length)
        .sum();
    // SAFETY: written above.
    unsafe { (*info).memory_map_len = len as u64 };
    serial!(
        "boot services exited; {} memory regions, {} MiB usable",
        len,
        usable >> 20
    );
    serial!("jumping to the kernel at {:#x}", kernel.entry);

    // SAFETY: the page tables map the kernel, the direct map (holding the
    // new stack and BootInfo) and the identity map this code runs from.
    unsafe {
        jump(
            pt.pml4,
            HHDM_OFFSET + stack_phys + STACK_SIZE,
            kernel.entry,
            HHDM_OFFSET + info_phys,
        )
    }
}

/// Unrecoverable failure after boot services were (being) exited.
fn fatal(args: fmt::Arguments) -> ! {
    console::serial_print(format_args!("segboot: fatal: {args}\n"));
    halt()
}

fn halt() -> ! {
    loop {
        // SAFETY: stops the CPU.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// Switches to the new page tables and stack and calls the kernel entry.
unsafe fn jump(pml4: u64, stack_top: u64, entry: u64, info: u64) -> ! {
    // SAFETY: the caller guarantees the mappings described in bootinfo.
    unsafe {
        asm!("cli", options(nomem, nostack));
        // EFER.NXE before CR3: our tables use the NX bit.
        asm!(
            "rdmsr",
            "or eax, 1 << 11",
            "wrmsr",
            in("ecx") 0xc000_0080u32,
            out("eax") _,
            out("edx") _,
            options(nomem, nostack)
        );
        asm!(
            "mov cr3, {pml4}",
            "mov rax, cr0",
            "or rax, 1 << 16", // CR0.WP
            "mov cr0, rax",
            // rsp 16-byte aligned just before the call, as the SysV ABI
            // expects; the pushed return address is never used.
            "mov rsp, {stack}",
            "xor ebp, ebp",
            "call rsi",
            "2:",
            "cli",
            "hlt",
            "jmp 2b",
            pml4 = in(reg) pml4,
            stack = in(reg) stack_top,
            // Named: the compiler may pick rbp, which is cleared above.
            in("rsi") entry,
            in("rdi") info,
            // Scratch register (clobbering an input is fine: noreturn).
            in("rax") 0u64,
            options(noreturn)
        )
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    console::both_print(format_args!("segboot: panic: {info}\n"));
    halt()
}
