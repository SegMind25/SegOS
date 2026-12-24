//! What is on the USB ports, for `/proc/bus/usb/devices`: Linux's old list
//! of them (now in its debugfs), a paragraph of lines for each device.

use crate::sync::SpinLock;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// A device: where it is, what it says of itself, and who drives it.
pub struct Entry {
    /// Its controller (any number that no other one has) and slot.
    pub at: (u64, u32),
    pub root_port: u32,
    /// How many hubs lead to it.
    pub depth: u32,
    /// Megabits per second.
    pub speed: &'static str,
    /// The device descriptor.
    pub device: [u8; 18],
    /// Each interface's number, class, subclass and protocol.
    pub interfaces: Vec<[u8; 4]>,
    pub driver: Option<&'static str>,
}

static LIST: SpinLock<Vec<Entry>> = SpinLock::new(Vec::new());

pub fn add(e: Entry) {
    remove(e.at);
    LIST.lock().push(e);
}

pub fn remove(at: (u64, u32)) {
    LIST.lock().retain(|e| e.at != at);
}

/// The device's driver, once it has one.
pub fn driven(at: (u64, u32), by: &'static str) {
    if let Some(e) = LIST.lock().iter_mut().find(|e| e.at == at) {
        e.driver = Some(by);
    }
}

pub fn text() -> String {
    let list = LIST.lock();
    let mut buses: Vec<u64> = list.iter().map(|e| e.at.0).collect();
    buses.sort_unstable();
    buses.dedup();
    let mut s = String::new();
    for e in list.iter() {
        let bus = buses.partition_point(|b| *b < e.at.0) + 1;
        let d = &e.device;
        let word = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let (usb, rev) = (word(2), word(12));
        let _ = writeln!(
            s,
            "T:  Bus={bus:02} Lev={:02} Prnt=00 Port={:02} Cnt=00 Dev#={:3} Spd={} MxCh= 0",
            e.depth + 1,
            e.root_port - 1,
            e.at.1,
            e.speed
        );
        let _ = writeln!(
            s,
            "D:  Ver={:2x}.{:02x} Cls={:02x} Sub={:02x} Prot={:02x} MxPS={:2} #Cfgs={:3}",
            usb >> 8,
            usb & 0xff,
            d[4],
            d[5],
            d[6],
            d[7],
            d[17]
        );
        let _ = writeln!(
            s,
            "P:  Vendor={:04x} ProdID={:04x} Rev={:2x}.{:02x}",
            word(8),
            word(10),
            rev >> 8,
            rev & 0xff
        );
        for [number, class, sub, protocol] in &e.interfaces {
            let _ = writeln!(
                s,
                "I:* If#={number:2} Alt= 0 Cls={class:02x} Sub={sub:02x} Prot={protocol:02x} Driver={}",
                e.driver.unwrap_or("(none)")
            );
        }
        s.push('\n');
    }
    s
}
