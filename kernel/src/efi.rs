//! The firmware's runtime services: its variables, which hold among other
//! things the list of systems the computer can start (`Boot0001`, …,
//! `BootOrder`).
//!
//! The services are called at their physical addresses, through a table
//! that still has segboot's identity map, one call at a time and with
//! interrupts off. SetVirtualAddressMap, where firmware is known to go
//! wrong, is never called. Nothing here runs before someone looks at
//! `/sys/firmware/efi/efivars`.

use crate::abi::{Errno, KResult};
use crate::hal::fpu::State;
use crate::hal::x86;
use crate::mm::{PAGE_SIZE, paging, phys_to_virt};
use crate::sync::SpinLock;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const SUCCESS: u64 = 0;
const ERROR: u64 = 1 << 63;

/// "IBI SYST" and "RUNTSERV".
const SYSTEM_TABLE: u64 = 0x5453_5953_2049_4249;
const RUNTIME_TABLE: u64 = 0x5652_4553_544e_5552;
/// Where the system table points to the runtime services, and where those
/// have the functions used here.
const RUNTIME_SERVICES: u64 = 0x58;
const GET_VARIABLE: u64 = 0x48;
const GET_NEXT_VARIABLE_NAME: u64 = 0x50;
const SET_VARIABLE: u64 = 0x58;

/// Most bytes of a variable, or of its name.
pub const MOST_DATA: usize = 5 * PAGE_SIZE as usize;
const MOST_NAME: usize = 1024;

pub type Guid = [u8; 16];

/// What the firmware reads and writes: it gets physical addresses, so this
/// lies in the kernel's image, which is one piece of physical memory.
#[repr(C, align(4096))]
struct Exchange {
    data: [u8; MOST_DATA],
    name: [u16; MOST_NAME],
    guid: Guid,
    attributes: u32,
    size: u64,
}

struct Services {
    pml4: u64,
    /// Physical address of the runtime services table.
    table: u64,
}

static EXCHANGE: SpinLock<Exchange> = SpinLock::new(Exchange {
    data: [0; MOST_DATA],
    name: [0; MOST_NAME],
    guid: [0; 16],
    attributes: 0,
    size: 0,
});
static PML4: AtomicU64 = AtomicU64::new(0);
static TABLE: AtomicU64 = AtomicU64::new(0);

/// Remembers the firmware's tables. Called while the kernel's table still
/// has the identity map.
pub fn init(system_table: u64) {
    let read = |phys: u64| {
        // SAFETY: only called for addresses segboot's direct map covers.
        unsafe { phys_to_virt(phys).cast::<u64>().read_unaligned() }
    };
    let known = |phys: u64| phys != 0 && paging::translate(phys_to_virt(phys) as u64).is_some();
    if !known(system_table) || read(system_table) != SYSTEM_TABLE {
        return;
    }
    let runtime = read(system_table + RUNTIME_SERVICES);
    if !known(runtime) || read(runtime) != RUNTIME_TABLE {
        crate::warn!("efi: no runtime services");
        return;
    }
    let Some(pml4) = paging::new_identity_pml4() else {
        return;
    };
    TABLE.store(runtime, Ordering::Relaxed);
    PML4.store(pml4, Ordering::Release);
}

fn services() -> Option<Services> {
    let pml4 = PML4.load(Ordering::Acquire);
    (pml4 != 0).then(|| Services {
        pml4,
        table: TABLE.load(Ordering::Relaxed),
    })
}

pub fn available() -> bool {
    services().is_some()
}

fn phys<T>(p: *const T) -> u64 {
    paging::translate(p as u64).expect("efi: buffer not mapped")
}

impl Services {
    /// Calls the function at `offset` of the services' table.
    fn call(&self, offset: u64, args: [u64; 5]) -> KResult<()> {
        type Function = unsafe extern "efiapi" fn(u64, u64, u64, u64, u64) -> u64;
        // SAFETY: the table was checked by `init`.
        let f = unsafe { phys_to_virt(self.table + offset).cast::<u64>().read() };
        if f == 0 {
            return Err(Errno::ENOSYS);
        }
        let new = State::initial();
        let mut fpu = new.clone();
        let status = x86::without_interrupts(|| {
            // The firmware may use the FPU, which holds the thread's state.
            fpu.save();
            new.load();
            let old = x86::read_cr3();
            // SAFETY: the table has the kernel's half, with this code and
            // its stack, and the firmware's memory where it expects it. The
            // function is the firmware's, with arguments as UEFI has them.
            let status = unsafe {
                x86::write_cr3(self.pml4);
                let f = core::mem::transmute::<u64, Function>(f);
                let status = f(args[0], args[1], args[2], args[3], args[4]);
                x86::write_cr3(old);
                status
            };
            fpu.load();
            status
        });
        match status {
            SUCCESS => Ok(()),
            _ if status & ERROR == 0 => Ok(()), // a warning
            _ => Err(match status & !ERROR {
                2 => Errno::EINVAL,
                3 => Errno::ENOSYS,
                5 => Errno::EFBIG, // a buffer too small
                8 => Errno::EROFS,
                9 => Errno::ENOSPC,
                14 => Errno::ENOENT,
                15 | 26 => Errno::EACCES,
                _ => Errno::EIO,
            }),
        }
    }
}

impl Exchange {
    fn set_name(&mut self, name: &str, guid: &Guid) -> KResult<()> {
        let mut n = 0;
        for c in name.encode_utf16() {
            if n + 1 >= MOST_NAME {
                return Err(Errno::ENAMETOOLONG);
            }
            self.name[n] = c;
            n += 1;
        }
        self.name[n] = 0;
        self.guid = *guid;
        Ok(())
    }
}

/// A variable's attributes and data.
pub fn get(name: &str, guid: &Guid) -> KResult<(u32, Vec<u8>)> {
    let s = services().ok_or(Errno::ENOSYS)?;
    let mut x = EXCHANGE.lock();
    x.set_name(name, guid)?;
    x.size = MOST_DATA as u64;
    s.call(
        GET_VARIABLE,
        [
            phys(&raw const x.name),
            phys(&raw const x.guid),
            phys(&raw const x.attributes),
            phys(&raw const x.size),
            phys(&raw const x.data),
        ],
    )?;
    // SAFETY: a valid field; the firmware changed it behind the compiler's
    // back.
    let (size, attributes) = unsafe {
        (
            (&raw const x.size).read_volatile(),
            (&raw const x.attributes).read_volatile(),
        )
    };
    let size = (size as usize).min(MOST_DATA);
    // SAFETY: as above, `size` bytes of the array.
    let data = unsafe { core::slice::from_raw_parts((&raw const x.data).cast::<u8>(), size) };
    Ok((attributes, data.to_vec()))
}

/// Makes or changes a variable; one without data is removed.
pub fn set(name: &str, guid: &Guid, attributes: u32, data: &[u8]) -> KResult<()> {
    let s = services().ok_or(Errno::ENOSYS)?;
    if data.len() > MOST_DATA {
        return Err(Errno::EFBIG);
    }
    let mut x = EXCHANGE.lock();
    x.set_name(name, guid)?;
    x.data[..data.len()].copy_from_slice(data);
    let r = s.call(
        SET_VARIABLE,
        [
            phys(&raw const x.name),
            phys(&raw const x.guid),
            attributes as u64,
            data.len() as u64,
            phys(&raw const x.data),
        ],
    );
    drop(x);
    crate::info!("efi: variable {name}: {} bytes: {r:?}", data.len());
    r
}

/// Every variable's name and vendor GUID.
pub fn names() -> KResult<Vec<(String, Guid)>> {
    let s = services().ok_or(Errno::ENOSYS)?;
    let mut x = EXCHANGE.lock();
    x.name[0] = 0;
    let mut out: Vec<(String, Guid)> = Vec::new();
    // Some firmware goes round in circles.
    for _ in 0..4096 {
        x.size = (MOST_NAME * 2) as u64;
        let r = s.call(
            GET_NEXT_VARIABLE_NAME,
            [
                phys(&raw const x.size),
                phys(&raw const x.name),
                phys(&raw const x.guid),
                0,
                0,
            ],
        );
        match r {
            Ok(()) => {}
            Err(Errno::ENOENT) => break,
            // What was found so far is worth more than nothing.
            Err(e) if out.is_empty() => return Err(e),
            Err(_) => break,
        }
        // SAFETY: valid fields the firmware has written.
        let (name, guid) = unsafe {
            (
                (&raw const x.name).read_volatile(),
                (&raw const x.guid).read_volatile(),
            )
        };
        let name = name.iter().copied().take_while(|&c| c != 0);
        let name: String = char::decode_utf16(name).map(|c| c.unwrap_or('?')).collect();
        let new = (name, guid);
        if out.contains(&new) {
            break;
        }
        out.push(new);
    }
    Ok(out)
}
