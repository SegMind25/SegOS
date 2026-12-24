//! Starts Linux, for SegOS's Linux edition. Linux is a UEFI program
//! itself: this reads it from the partition it was loaded from, gives it
//! its command line and its initramfs, and starts it.
//!
//! `\linux\vmlinuz`    the kernel
//! `\linux\cmdline`    its command line
//! `\linux\*-ucode.img`, `\linux\initramfs`
//!                     what Linux gets as one initramfs, in this order
//! `\linux\menu`       if it is there: ask which system to start

#![no_std]
#![no_main]

#[allow(dead_code)]
#[path = "../../../boot/src/console.rs"]
mod console;
#[allow(dead_code)]
#[path = "../../../boot/src/efi.rs"]
mod efi;
#[path = "../../../boot/src/menu.rs"]
mod menu;

use core::ffi::c_void;
use core::ptr::null_mut;

/// The files that make the initramfs: Linux takes the processor's
/// microcode from the front of it.
const INITRD: [&str; 3] = [
    "\\linux\\intel-ucode.img",
    "\\linux\\amd-ucode.img",
    "\\linux\\initramfs",
];

/// ASCII as a NUL-terminated array of the firmware's 16-bit characters.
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

struct Error {
    what: &'static str,
    status: efi::Status,
}

fn check(status: efi::Status, what: &'static str) -> Result<(), Error> {
    match status {
        efi::SUCCESS => Ok(()),
        status => Err(Error { what, status }),
    }
}

/// # Safety
/// Called by the firmware with its image handle and system table.
#[unsafe(no_mangle)]
pub unsafe extern "efiapi" fn efi_main(
    image: efi::Handle,
    st: *mut efi::SystemTable,
) -> efi::Status {
    console::serial_init();
    // SAFETY: the firmware passes a valid system table, whose boot services
    // are there until Linux ends them.
    let st = unsafe { &*st };
    let bs = unsafe { &*st.boot_services };
    console::set_con_out(st.con_out);
    info!(
        "SegOS Linux edition {}",
        include_str!("../../VERSION").trim_ascii()
    );
    let Err(e) = start(image, st, bs);
    info!(
        "cannot start Linux: {}: {} ({:#x})",
        e.what,
        efi::status_name(e.status),
        e.status
    );
    if e.status == SECURITY_VIOLATION || e.status == ACCESS_DENIED {
        info!("Secure Boot refuses it: turn Secure Boot off in the firmware's settings");
    }
    // SAFETY: Linux did not start, so the boot services are still there.
    unsafe { (bs.stall)(10_000_000) };
    e.status
}

const ACCESS_DENIED: efi::Status = 1 << 63 | 15;
const SECURITY_VIOLATION: efi::Status = 1 << 63 | 26;

fn start(
    image: efi::Handle,
    st: &efi::SystemTable,
    bs: &efi::BootServices,
) -> Result<core::convert::Infallible, Error> {
    // SAFETY: all pointers are to what the firmware made or to this
    // program's own memory, which stays until Linux has started.
    unsafe {
        let me: *mut efi::LoadedImage = protocol(bs, image, &efi::LOADED_IMAGE_GUID, "no image")?;
        let device = (*me).device_handle;
        let what = "the boot partition cannot be read";
        let fs: *mut efi::SimpleFileSystem =
            protocol(bs, device, &efi::SIMPLE_FILE_SYSTEM_GUID, what)?;
        let mut root = null_mut();
        check(((*fs).open_volume)(fs, &mut root), what)?;

        // On a disk with other systems.
        if File::open(root, "\\linux\\menu").is_some() {
            menu::show(st, bs);
        }

        let kernel = File::open(root, "\\linux\\vmlinuz").ok_or(Error {
            what: "\\linux\\vmlinuz",
            status: efi::NOT_FOUND,
        })?;
        let kernel = read(bs, &[Some(kernel)])?;
        let initrd = read(bs, &INITRD.map(|f| File::open(root, f)))?;
        let line = read(bs, &[File::open(root, "\\linux\\cmdline")])?;

        // The kernel, from memory; it is on the same device.
        let mut linux = null_mut();
        check(
            (bs.load_image)(
                false,
                image,
                (*me).file_path,
                kernel.data,
                kernel.len,
                &mut linux,
            ),
            "the firmware does not take the kernel",
        )?;
        let loaded: *mut efi::LoadedImage =
            protocol(bs, linux, &efi::LOADED_IMAGE_GUID, "no kernel")?;
        // Its command line, in the firmware's 16-bit characters.
        let options = pool(bs, line.len * 2 + 2)?.cast::<u16>();
        let mut n = 0;
        for i in 0..line.len {
            let c = line.data.add(i).read();
            if c != b'\n' {
                options.add(n).write(c as u16);
                n += 1;
            }
        }
        options.add(n).write(0);
        (*loaded).load_options = options.cast();
        (*loaded).load_options_size = (n * 2 + 2) as u32;

        // Linux asks the device of this name for its initramfs.
        let offer = pool(bs, size_of::<Offer>())?.cast::<Offer>();
        offer.write(Offer {
            load_file: give,
            data: initrd.data,
            len: initrd.len,
        });
        let mut handle = null_mut();
        for (guid, interface) in [
            (&efi::DEVICE_PATH_GUID, (&raw const PATH).cast()),
            (&LOAD_FILE2_GUID, offer.cast_const().cast::<c_void>()),
        ] {
            check(
                (bs.install_protocol_interface)(&mut handle, guid, 0, interface),
                "cannot offer the initramfs",
            )?;
        }
        // It does not come back, unless it refuses to start.
        let status = (bs.start_image)(linux, null_mut(), null_mut());
        Err(Error {
            what: "the kernel came back",
            status,
        })
    }
}

/// `LINUX_EFI_INITRD_MEDIA_GUID` as a device path: a vendor's media node,
/// and the end.
#[repr(C, packed)]
struct Path {
    ty: [u8; 2],
    len: u16,
    guid: efi::Guid,
    end: [u8; 4],
}

static PATH: Path = Path {
    ty: [4, 3],
    len: 20,
    guid: efi::Guid {
        a: 0x5568e427,
        b: 0x68fc,
        c: 0x4f3d,
        d: [0xac, 0x74, 0xca, 0x55, 0x52, 0x31, 0xcc, 0x68],
    },
    end: [0x7f, 0xff, 4, 0],
};

const LOAD_FILE2_GUID: efi::Guid = efi::Guid {
    a: 0x4006c0c1,
    b: 0xfcb3,
    c: 0x403e,
    d: [0x99, 0x6d, 0x4a, 0x6c, 0x87, 0x24, 0xe0, 0x6d],
};

/// EFI_LOAD_FILE2_PROTOCOL, and what it gives.
#[repr(C)]
struct Offer {
    load_file: unsafe extern "efiapi" fn(
        *const Offer,
        *const c_void,
        bool,
        *mut usize,
        *mut u8,
    ) -> efi::Status,
    data: *const u8,
    len: usize,
}

unsafe extern "efiapi" fn give(
    this: *const Offer,
    _path: *const c_void,
    boot_policy: bool,
    size: *mut usize,
    buffer: *mut u8,
) -> efi::Status {
    if boot_policy {
        return efi::UNSUPPORTED;
    }
    if this.is_null() || size.is_null() {
        return efi::INVALID_PARAMETER;
    }
    // SAFETY: Linux passes this interface, and a buffer of `size` bytes.
    unsafe {
        let len = (*this).len;
        let room = size.replace(len);
        if buffer.is_null() || room < len {
            return efi::BUFFER_TOO_SMALL;
        }
        buffer.copy_from_nonoverlapping((*this).data, len);
    }
    efi::SUCCESS
}

unsafe fn protocol<T>(
    bs: &efi::BootServices,
    handle: efi::Handle,
    guid: &efi::Guid,
    what: &'static str,
) -> Result<*mut T, Error> {
    let mut p = null_mut();
    // SAFETY: a valid handle, as the caller promises.
    check(unsafe { (bs.handle_protocol)(handle, guid, &mut p) }, what)?;
    Ok(p.cast())
}

/// Memory that stays.
fn pool(bs: &efi::BootServices, len: usize) -> Result<*mut u8, Error> {
    let mut p = null_mut();
    // SAFETY: a valid out pointer.
    let s = unsafe { (bs.allocate_pool)(efi::LOADER_DATA, len.max(1), &mut p) };
    check(s, "out of memory")?;
    Ok(p)
}

struct Data {
    data: *mut u8,
    len: usize,
}

struct File {
    file: *mut efi::File,
    len: usize,
}

impl File {
    /// None if there is no such file.
    unsafe fn open(root: *mut efi::File, path: &str) -> Option<File> {
        let mut name = [0u16; 64];
        for (to, c) in name[..63].iter_mut().zip(path.bytes()) {
            *to = c as u16;
        }
        let mut file = null_mut();
        let mut info = [0u64; 128];
        let mut size = size_of_val(&info);
        // SAFETY: an open directory, as the caller promises; a path that
        // ends, and a buffer of `size` bytes.
        unsafe {
            let s = ((*root).open)(root, &mut file, name.as_ptr(), efi::FILE_MODE_READ, 0);
            if s != efi::SUCCESS {
                return None;
            }
            let to = info.as_mut_ptr().cast();
            let s = ((*file).get_info)(file, &efi::FILE_INFO_GUID, &mut size, to);
            let len = (*info.as_ptr().cast::<efi::FileInfo>()).file_size as usize;
            (s == efi::SUCCESS).then_some(File { file, len })
        }
    }
}

/// The files that are there, one after another. (Parts of an initramfs
/// start at multiples of four.)
unsafe fn read(bs: &efi::BootServices, files: &[Option<File>]) -> Result<Data, Error> {
    /// Some firmware does not like to read much at once.
    const PIECE: usize = 1 << 20;
    let there = files.iter().flatten();
    let len = there.clone().map(|f| f.len.next_multiple_of(4)).sum();
    let data = pool(bs, len)?;
    let mut at = 0;
    // SAFETY: the buffer has room for all of them.
    unsafe {
        data.write_bytes(0, len);
        let mut end = 0;
        for f in there {
            let mut done = 0;
            while done < f.len {
                let mut n = (f.len - done).min(PIECE);
                let to = data.add(at + done).cast();
                check(
                    ((*f.file).read)(f.file, &mut n, to),
                    "a file cannot be read",
                )?;
                if n == 0 {
                    check(efi::LOAD_ERROR, "a file ends too early")?;
                }
                done += n;
            }
            ((*f.file).close)(f.file);
            end = at + f.len;
            at += f.len.next_multiple_of(4);
        }
        Ok(Data { data, len: end })
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    info!("panic: {info}");
    loop {
        core::hint::spin_loop();
    }
}
