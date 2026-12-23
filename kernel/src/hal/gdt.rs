//! Global descriptor table and task state segment, one pair per CPU.
//!
//! Long mode barely uses segmentation, but the CPU still needs code/data
//! selectors, and a TSS for the interrupt stacks (IST) and, from Phase 2,
//! the ring-0 stack used when user code traps into the kernel.

use super::x86::{self, DescriptorPointer};
use alloc::boxed::Box;

// Order matters for `syscall`/`sysret` (Phase 2): kernel code, kernel data,
// then user data before user code.
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
pub const TSS: u16 = 0x28;
/// Code of 32-bit programs (their data segment is `USER_DATA`).
pub const USER_CODE32: u16 = 0x38 | 3;
/// Three descriptors each 32-bit thread fills in itself
/// (`set_thread_area`), for its thread-local storage. Linux's numbers.
pub const TLS_FIRST: usize = 12;
pub const TLS_COUNT: usize = 3;
const ENTRIES: usize = TLS_FIRST + TLS_COUNT;

/// IST slot (1-based in the IDT, 0-based here) for the double-fault
/// handler, so a kernel stack overflow still produces a readable report.
pub const DOUBLE_FAULT_IST: usize = 0;
const IST_STACK_SIZE: usize = 16 * 1024;

#[repr(C, packed(4))]
pub struct TaskStateSegment {
    _reserved0: u32,
    pub rsp: [u64; 3],
    _reserved1: u64,
    pub ist: [u64; 7],
    _reserved2: u64,
    _reserved3: u16,
    pub iomap_base: u16,
}

impl TaskStateSegment {
    const fn new() -> Self {
        Self {
            _reserved0: 0,
            rsp: [0; 3],
            _reserved1: 0,
            ist: [0; 7],
            _reserved2: 0,
            _reserved3: 0,
            iomap_base: size_of::<Self>() as u16, // no I/O permission bitmap
        }
    }
}

#[repr(C, align(16))]
struct Gdt([u64; ENTRIES]);

impl Gdt {
    fn new(tss: &'static TaskStateSegment) -> Self {
        let base = tss as *const _ as u64;
        let limit = (size_of::<TaskStateSegment>() - 1) as u64;
        let tss_low = (limit & 0xffff)
            | (base & 0xff_ffff) << 16
            | 0x89 << 40 // present, 64-bit TSS (available)
            | ((limit >> 16) & 0xf) << 48
            | ((base >> 24) & 0xff) << 56;
        Self([
            0,
            0x00af_9a00_0000_ffff, // kernel code: present, ring 0, executable, long mode
            0x00cf_9200_0000_ffff, // kernel data
            0x00cf_f200_0000_ffff, // user data, ring 3
            0x00af_fa00_0000_ffff, // user code, ring 3, long mode
            tss_low,
            base >> 32,
            0x00cf_fa00_0000_ffff, // user code, ring 3, 32-bit
            0,
            0,
            0,
            0,
            0, // the threads' own, from here on
            0,
            0,
        ])
    }
}

#[repr(align(16))]
struct Stack([u8; IST_STACK_SIZE]);

static mut BSP_DOUBLE_FAULT_STACK: Stack = Stack([0; IST_STACK_SIZE]);
static mut BSP_TSS: TaskStateSegment = TaskStateSegment::new();
static mut BSP_GDT: Gdt = Gdt([0; ENTRIES]);

/// Bootstrap CPU: static tables, usable before the heap exists.
pub fn init_bsp() {
    // SAFETY: runs once, on the BSP, before anything else uses these.
    unsafe {
        let tss = &raw mut BSP_TSS;
        (*tss).ist[DOUBLE_FAULT_IST] =
            (&raw const BSP_DOUBLE_FAULT_STACK) as u64 + IST_STACK_SIZE as u64;
        let gdt = &raw mut BSP_GDT;
        gdt.write(Gdt::new(&*tss));
        load(gdt);
    }
}

/// The bootstrap CPU's TSS.
pub fn bsp_tss() -> *mut TaskStateSegment {
    &raw mut BSP_TSS
}

/// Application processors: tables on the heap, never freed. Returns the
/// CPU's TSS.
pub fn init_ap() -> *mut TaskStateSegment {
    let stack = Box::leak(alloc::vec![0u8; IST_STACK_SIZE].into_boxed_slice());
    let mut tss = TaskStateSegment::new();
    tss.ist[DOUBLE_FAULT_IST] = stack.as_ptr() as u64 + IST_STACK_SIZE as u64;
    let tss: &'static mut TaskStateSegment = Box::leak(Box::new(tss));
    let ptr: *mut TaskStateSegment = tss;
    // SAFETY: the GDT only records the TSS address; the CPU and
    // PerCpu::set_kernel_stack access it through raw pointers.
    load(Box::into_raw(Box::new(Gdt::new(unsafe { &*ptr }))));
    ptr
}

fn load(gdt: *mut Gdt) {
    let ptr = DescriptorPointer {
        limit: (size_of::<Gdt>() - 1) as u16,
        base: gdt as u64,
    };
    unsafe {
        x86::lgdt(&ptr);
        x86::load_segments(KERNEL_CODE, KERNEL_DATA);
        x86::ltr(TSS);
    }
}

/// The selectors a thread has loaded and its own descriptors.
#[derive(Clone, Copy, Default)]
pub struct Segments {
    pub ds: u16,
    pub es: u16,
    pub fs: u16,
    pub gs: u16,
    pub tls: [u64; TLS_COUNT],
}

impl Segments {
    /// A 32-bit program's, when it starts.
    pub const START32: Self = Self {
        ds: USER_DATA,
        es: USER_DATA,
        fs: 0,
        gs: 0,
        tls: [0; TLS_COUNT],
    };

    /// Takes over the selectors in the registers (the program may have
    /// changed them at any time; the descriptors only the kernel does).
    pub fn read_selectors(&mut self) {
        (self.ds, self.es, self.fs, self.gs) = x86::data_selectors();
    }

    /// `selector` if loading it is sure to work, or 0.
    fn valid(&self, selector: u16) -> u16 {
        const PRESENT: u64 = 1 << 47;
        let index = (selector >> 3) as usize;
        let ok = selector & 7 == 3
            && match index.checked_sub(TLS_FIRST) {
                Some(i) => self.tls.get(i).is_some_and(|d| d & PRESENT != 0),
                None => matches!(selector, USER_DATA | USER_CODE | USER_CODE32),
            };
        if ok { selector } else { 0 }
    }

    /// Puts the descriptors in this CPU's table and the selectors in the
    /// registers. What FS and GS begin at comes from there, unless they
    /// are 0: the caller sets it then. Interrupts are off.
    /// Returns FS and GS as they are then.
    pub fn load(&self) -> (u16, u16) {
        let now = x86::data_selectors();
        if now == (0, 0, 0, 0) && (self.ds, self.es, self.fs, self.gs) == now {
            return (0, 0); // 64-bit programs
        }
        let table = x86::sgdt() as *mut u64;
        for (i, &d) in self.tls.iter().enumerate() {
            // SAFETY: this CPU's table, made by `load` with these entries.
            unsafe { table.add(TLS_FIRST + i).write_volatile(d) };
        }
        let v = |s| self.valid(s);
        // SAFETY: selectors of descriptors that are there, for ring 3.
        unsafe { x86::load_data_selectors(v(self.ds), v(self.es), v(self.fs), v(self.gs)) };
        (v(self.fs), v(self.gs))
    }
}
