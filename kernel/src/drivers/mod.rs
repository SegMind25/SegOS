//! Device drivers. Each speaks to one kind of hardware and hands what it
//! gets to the rest of the kernel (input to the terminal, for now).

pub mod ac97;
pub mod ahci;
pub mod ata;
pub mod audio;
pub mod e1000;
pub mod hda;
pub mod hid;
pub mod i915;
pub mod ide;
pub mod msi;
pub mod nvme;
pub mod pci;
pub mod ps2kbd;
pub mod realtek;
pub mod usb_list;
pub mod usb_net;
pub mod usb_storage;
pub mod virtio_blk;
pub mod virtio_gpu;
pub mod virtio_net;
pub mod xhci;

/// The drivers of PCI devices, in the order they start: disks first, and
/// USB's network cards before the others. A new driver needs a line here.
const DRIVERS: [pci::Driver; 12] = [
    virtio_blk::PCI,
    nvme::PCI,
    ahci::PCI,
    ide::PCI,
    hda::PCI,
    ac97::PCI,
    xhci::PCI,
    virtio_gpu::PCI,
    i915::PCI,
    virtio_net::PCI,
    e1000::PCI,
    realtek::PCI,
];

/// Finds the devices and starts their drivers.
pub fn start() {
    pci::init();
    crate::battery::init();
    pci::start(&DRIVERS);
    xhci::look_around();
}

/// Interrupt vectors of the devices routed through the I/O APIC.
pub const KEYBOARD_VECTOR: u8 = 0x21;
pub const SERIAL_VECTOR: u8 = 0x24;
pub const MOUSE_VECTOR: u8 = 0x2c;

/// Sets up input devices and routes their interrupts to this CPU.
pub fn init(rsdp: u64) {
    crate::hal::ioapic::init(rsdp);
    let me = crate::hal::apic::id();
    if ps2kbd::init() && crate::hal::ioapic::route_isa(1, KEYBOARD_VECTOR, me) {
        crate::info!("keyboard: PS/2");
        if ps2kbd::MOUSE_PRESENT.load(core::sync::atomic::Ordering::Relaxed)
            && crate::hal::ioapic::route_isa(12, MOUSE_VECTOR, me)
        {
            crate::info!("mouse: PS/2");
        }
    }
    if crate::hal::ioapic::route_isa(4, SERIAL_VECTOR, me) {
        crate::hal::serial::enable_rx_interrupt();
    }
    crate::tty::init();
}
