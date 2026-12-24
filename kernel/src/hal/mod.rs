//! Hardware abstraction for x86-64. Most of the kernel's `unsafe` lives here.

pub mod acpi;
pub mod apic;
pub mod cpu;
pub mod fpu;
pub mod gdt;
pub mod idle;
pub mod idt;
pub mod ioapic;
pub mod microcode;
pub mod percpu;
pub mod rtc;
pub mod serial;
pub mod smp;
pub mod syscall;
pub mod tlb;
pub mod x86;

/// Brings the CPU into a known state: segments, TSS, exception handlers,
/// SSE for user code, `syscall`; legacy PIC masked (the APIC takes over).
pub fn init(boot: &bootinfo::BootInfo) {
    gdt::init_bsp();
    idt::init();
    microcode::init(boot);
    cpu::init_this_cpu();
    cpu::mask_legacy_pic();
}
