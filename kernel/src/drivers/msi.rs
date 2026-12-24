//! MSI-X and MSI: devices interrupting the CPU with a message instead of a wire.
//!
//! A driver takes a vector here, points one of its device's MSI-X table
//! entries at this CPU's local APIC with that vector, and then sleeps in
//! [`Irq::wait`] instead of polling: the interrupt wakes it. Every wait
//! also re-checks on a short timer, so a lost interrupt costs a few
//! milliseconds, never a hang.

use super::pci::{Bar, Device};
use crate::sync::Once;
use crate::task::wait::WaitQueue;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Vectors handed out to devices: 0x40..0x40 + COUNT.
pub const FIRST_VECTOR: u8 = 0x40;
const COUNT: usize = 64;

pub struct Irq {
    queue: WaitQueue,
    count: AtomicU64,
    /// Another interrupt whose waiters this one wakes too.
    also: Once<&'static Irq>,
}

#[allow(clippy::declare_interior_mutable_const)]
const NEW: Irq = Irq {
    queue: WaitQueue::new(),
    count: AtomicU64::new(0),
    also: Once::new(),
};
static IRQS: [Irq; COUNT] = [NEW; COUNT];
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Called from the interrupt handler for vectors in our range.
pub fn irq(vector: u8) {
    if let Some(i) = IRQS.get((vector - FIRST_VECTOR) as usize) {
        i.notify();
    }
    crate::hal::apic::eoi();
}

pub fn is_ours(vector: u64) -> bool {
    (FIRST_VECTOR as u64..FIRST_VECTOR as u64 + COUNT as u64).contains(&vector)
}

impl Irq {
    /// Wakes the waiters as the interrupt would (software events).
    pub fn notify(&self) {
        self.count.fetch_add(1, Ordering::Release);
        self.queue.wake_all();
        if let Some(also) = self.also.get() {
            also.count.fetch_add(1, Ordering::Release);
            also.queue.wake_all();
        }
    }

    /// From now on, wakes `other`'s waiters as well.
    pub fn pass_on(&self, other: &'static Irq) {
        self.also.call_once(|| other);
    }

    /// Sleeps until `done()` holds; re-checks every 10 ms and gives up
    /// (returns false) after `timeout_ms`.
    pub fn wait(&self, mut done: impl FnMut() -> bool, timeout_ms: u64) -> bool {
        let give_up = crate::time::monotonic_ns() + timeout_ms * 1_000_000;
        loop {
            // Counted before the look: an interrupt after it is not lost.
            let seen = self.count.load(Ordering::Acquire);
            if done() {
                return true;
            }
            let now = crate::time::monotonic_ns();
            if now >= give_up {
                return false;
            }
            let recheck = (now + 10_000_000).min(give_up);
            let _timer = crate::time::wake_at(recheck);
            self.queue.wait_until(|| {
                self.count.load(Ordering::Acquire) != seen || crate::time::monotonic_ns() >= recheck
            });
        }
    }
}

/// An interrupt no device raises: only [`Irq::notify`] wakes it.
pub fn soft() -> Option<&'static Irq> {
    let index = NEXT.fetch_add(1, Ordering::Relaxed);
    IRQS.get(index)
}

/// Enables MSI-X entry `entry` of `dev` to send a fresh vector to this
/// CPU. Returns the interrupt to wait on, or None (no MSI-X, or none left).
pub fn enable(dev: &Device, entry: u16) -> Option<&'static Irq> {
    let cap = *dev.capabilities(0x11).first()?;
    let control = dev.addr.read16(cap + 2);
    if entry > control & 0x7ff {
        return None;
    }
    let table = dev.addr.read32(cap + 4);
    let Bar::Memory { addr, size } = dev.bar((table & 7) as u8)? else {
        return None;
    };
    let offset = (table & !7) as u64;
    if offset + (entry as u64 + 1) * 16 > size {
        return None;
    }
    let index = NEXT.fetch_add(1, Ordering::Relaxed);
    if index >= COUNT {
        return None;
    }
    let vector = FIRST_VECTOR + index as u8;
    let base = crate::mm::paging::map_device(addr + offset + entry as u64 * 16, 16).ok()?;
    let apic_id = crate::hal::apic::id();
    unsafe {
        let e = base as *mut u32;
        e.write_volatile(0xfee0_0000 | apic_id << 12); // message address
        e.add(1).write_volatile(0);
        e.add(2).write_volatile(vector as u32); // message data: the vector
        e.add(3).write_volatile(0); // unmasked
    }
    // MSI-X on, function mask off; legacy INTx stays disabled.
    dev.addr.write16(cap + 2, (control | 1 << 15) & !(1 << 14));
    Some(&IRQS[index])
}

/// Enables plain MSI (one message for the whole device), which older
/// devices and those in the chipset have. None as for [`enable`].
pub fn enable_msi(dev: &Device) -> Option<&'static Irq> {
    let cap = *dev.capabilities(0x05).first()?;
    let control = dev.addr.read16(cap + 2);
    let index = NEXT.fetch_add(1, Ordering::Relaxed);
    if index >= COUNT {
        return None;
    }
    let is64 = control & 1 << 7 != 0;
    dev.addr
        .write32(cap + 4, 0xfee0_0000 | crate::hal::apic::id() << 12);
    if is64 {
        dev.addr.write32(cap + 8, 0);
    }
    let data = if is64 { cap + 12 } else { cap + 8 };
    dev.addr.write16(data, FIRST_VECTOR as u16 + index as u16);
    // On, with one message (bits 4 to 6).
    dev.addr.write16(cap + 2, control & !(7 << 4) | 1);
    Some(&IRQS[index])
}
