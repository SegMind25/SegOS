//! Batteries and the charger, for `/sys/class/power_supply`: what the
//! firmware's own programs (AML, run by the `aml` crate) say of them. A
//! thread loads the tables at start-up if there may be a battery, and asks
//! again every ten seconds; the files show what it last heard.
//!
//! The devices' `_INI` methods are not run. The laptop's embedded
//! controller is told (`_REG`) that its registers may be used.

use crate::hal::{acpi, x86};
use crate::mm::paging;
use crate::sync::SpinLock;
use crate::time;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use aml::{Aml, Error, Hardware, Value};
use core::sync::atomic::{AtomicBool, Ordering};

/// What is known of a battery; amounts in mW and mWh, or mA and mAh.
#[derive(Clone, Default)]
pub struct Battery {
    pub amperes: bool,
    pub design: u64,
    pub full: u64,
    pub design_mv: u64,
    pub model: String,
    pub serial: String,
    pub technology: String,
    pub maker: String,
    /// Bits of `_BST`: 1 discharging, 2 charging.
    pub state: u64,
    pub rate: u64,
    pub left: u64,
    pub mv: u64,
}

#[derive(Clone, Default)]
pub struct Supplies {
    pub batteries: Vec<Battery>,
    /// Whether the charger is plugged in; None if nothing tells.
    pub charger: Option<bool>,
}

static NOW: SpinLock<Option<Supplies>> = SpinLock::new(None);
static LOOKED: AtomicBool = AtomicBool::new(false);

/// What was last heard; None if this computer has neither.
pub fn now() -> Option<Supplies> {
    NOW.lock().clone()
}

/// Waits (not for ever) until it is known what there is.
pub fn wait_until_known() {
    let until = time::monotonic_ns() + 3_000_000_000;
    while !LOOKED.load(Ordering::Acquire) && time::monotonic_ns() < until {
        time::sleep_ms(5);
    }
}

/// `n`, unless it is ACPI's "unknown".
fn known(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Int(n)) if *n as u32 != !0 => *n & 0xffff_ffff,
        _ => 0,
    }
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::Str(s)) => s.trim().chars().filter(|c| !c.is_control()).collect(),
        _ => String::new(),
    }
}

impl Battery {
    /// What does not change, from `_BIX` or the older `_BIF`.
    fn info(aml: &mut Aml<Pc>, device: &str) -> Option<Battery> {
        // `_BIX` has its version first and more numbers before the names.
        for (name, first, names) in [("_BIX", 1, 16), ("_BIF", 0, 9)] {
            let path = format!("{device}.{name}");
            if !aml.has(&path) {
                continue;
            }
            let Ok(Value::Pkg(l)) = aml.eval(&path, &[]) else {
                continue;
            };
            let number = |i: usize| known(l.get(first + i));
            let (design, full) = (number(1), number(2));
            return Some(Battery {
                amperes: number(0) == 1,
                design,
                full: if full == 0 { design } else { full },
                design_mv: number(4),
                model: text(l.get(names)),
                serial: text(l.get(names + 1)),
                technology: text(l.get(names + 2)),
                maker: text(l.get(names + 3)),
                ..Battery::default()
            });
        }
        None
    }

    fn update(&mut self, aml: &mut Aml<Pc>, device: &str) {
        if let Ok(Value::Pkg(l)) = aml.eval(&format!("{device}._BST"), &[]) {
            self.state = known(l.first());
            self.rate = known(l.get(1));
            self.left = known(l.get(2));
            self.mv = known(l.get(3));
        }
    }

    /// How full it is, in percent.
    pub fn percent(&self) -> u64 {
        (self.left * 100 + self.full / 2)
            .checked_div(self.full)
            .map_or(0, |p| p.min(100))
    }

    pub fn status(&self) -> &'static str {
        match self.state & 3 {
            1 => "Discharging",
            2 => "Charging",
            _ if self.percent() >= 97 => "Full",
            _ => "Not charging",
        }
    }
}

/// The files of battery `i` as Linux names them, and what is in them.
pub fn files(b: &Battery) -> Vec<(&'static str, String)> {
    // (Linux counts in micro-units.)
    let micro = |n: u64| format!("{}", n * 1000);
    let mut v = alloc::vec![
        ("type", "Battery".to_string()),
        ("present", "1".into()),
        ("status", b.status().into()),
        ("capacity", b.percent().to_string()),
        ("model_name", b.model.clone()),
        ("serial_number", b.serial.clone()),
        ("manufacturer", b.maker.clone()),
        (
            "technology",
            match &*b.technology.to_uppercase() {
                t if t.starts_with("LI-P") || t.starts_with("LIP") => "Li-poly",
                t if t.starts_with("LI") => "Li-ion",
                t if t.starts_with("NIMH") => "NiMH",
                _ => "Unknown",
            }
            .into(),
        ),
        ("voltage_now", micro(b.mv)),
        ("voltage_min_design", micro(b.design_mv)),
    ];
    let names = if b.amperes {
        [
            "charge_now",
            "charge_full",
            "charge_full_design",
            "current_now",
        ]
    } else {
        [
            "energy_now",
            "energy_full",
            "energy_full_design",
            "power_now",
        ]
    };
    let numbers = [b.left, b.full, b.design, b.rate];
    v.extend(names.into_iter().zip(numbers.map(micro)));
    v
}

/// The machine, as the firmware's programs reach it.
struct Pc {
    /// Pages of memory mapped for them.
    pages: BTreeMap<u64, u64>,
    /// The embedded controller's command and data ports.
    ec: (u16, u16),
}

impl Pc {
    fn memory(&mut self, addr: u64) -> Result<u64, Error> {
        let page = addr & !0xfff;
        if addr >> 46 != 0 {
            return Err(Error::Hardware);
        }
        if let Some(v) = self.pages.get(&page) {
            return Ok(v + (addr - page));
        }
        let v = paging::map_device(page, 0x1000).map_err(|_| Error::Hardware)?;
        self.pages.insert(page, v);
        Ok(v + (addr - page))
    }

    /// Waits until the bits `mask` of the controller's status are `want`.
    fn ec_wait(&self, mask: u8, want: u8) -> Result<(), Error> {
        for i in 0..600 {
            if unsafe { x86::inb(self.ec.0) } & mask == want {
                return Ok(());
            }
            if i < 100 {
                // Mostly it takes some microseconds.
                core::hint::spin_loop();
            } else {
                time::sleep_ms(1);
            }
        }
        Err(Error::Hardware)
    }

    /// Sends a command (or, to the data port, a byte).
    fn ec_send(&self, port: u16, b: u8) -> Result<(), Error> {
        self.ec_wait(2, 0)?;
        unsafe { x86::outb(port, b) };
        Ok(())
    }

    fn ec_read(&self, addr: u8) -> Result<u8, Error> {
        self.ec_send(self.ec.0, 0x80)?;
        self.ec_send(self.ec.1, addr)?;
        self.ec_wait(1, 1)?;
        Ok(unsafe { x86::inb(self.ec.1) })
    }

    fn ec_write(&self, addr: u8, b: u8) -> Result<(), Error> {
        self.ec_send(self.ec.0, 0x81)?;
        self.ec_send(self.ec.1, addr)?;
        self.ec_send(self.ec.1, b)?;
        self.ec_wait(2, 0)
    }
}

fn pci(addr: u64) -> (crate::drivers::pci::Address, u8) {
    let a = crate::drivers::pci::Address {
        bus: (addr >> 24) as u8,
        dev: (addr >> 19) as u8 & 31,
        func: (addr >> 16) as u8 & 7,
    };
    (a, addr as u8)
}

impl Hardware for Pc {
    fn read(&mut self, space: u8, addr: u64, bytes: u8) -> Result<u64, Error> {
        match space {
            0 => {
                let v = self.memory(addr)?;
                Ok(unsafe {
                    match bytes {
                        1 => (v as *const u8).read_volatile() as u64,
                        2 => (v as *const u16).read_unaligned() as u64,
                        4 => (v as *const u32).read_unaligned() as u64,
                        _ => (v as *const u64).read_unaligned(),
                    }
                })
            }
            1 if addr >> 16 == 0 => Ok(unsafe {
                match bytes {
                    1 => x86::inb(addr as u16) as u64,
                    2 => x86::inw(addr as u16) as u64,
                    4 => x86::inl(addr as u16) as u64,
                    _ => return Err(Error::Hardware),
                }
            }),
            2 if addr & 0xff00 == 0 && bytes <= 4 => {
                let (a, off) = pci(addr);
                let v = a.read32(off & !3) as u64 >> ((off & 3) * 8);
                Ok(v & ((1 << (bytes * 8)) - 1))
            }
            3 => (0..bytes).try_fold(0, |v, i| {
                let b = self.ec_read((addr as u8).wrapping_add(i))?;
                Ok(v | (b as u64) << (8 * i))
            }),
            _ => Err(Error::Hardware),
        }
    }

    fn write(&mut self, space: u8, addr: u64, bytes: u8, value: u64) -> Result<(), Error> {
        match space {
            0 => {
                let v = self.memory(addr)?;
                unsafe {
                    match bytes {
                        1 => (v as *mut u8).write_volatile(value as u8),
                        2 => (v as *mut u16).write_unaligned(value as u16),
                        4 => (v as *mut u32).write_unaligned(value as u32),
                        _ => (v as *mut u64).write_unaligned(value),
                    }
                }
                Ok(())
            }
            1 if addr >> 16 == 0 => {
                unsafe {
                    match bytes {
                        1 => x86::outb(addr as u16, value as u8),
                        2 => x86::outw(addr as u16, value as u16),
                        4 => x86::outl(addr as u16, value as u32),
                        _ => return Err(Error::Hardware),
                    }
                }
                Ok(())
            }
            3 => (0..bytes).try_for_each(|i| {
                self.ec_write((addr as u8).wrapping_add(i), (value >> (8 * i)) as u8)
            }),
            // Nothing a battery needs is written to PCI devices.
            _ => Err(Error::Hardware),
        }
    }

    fn sleep_ms(&mut self, ms: u64) {
        time::sleep_ms(ms.max(1));
    }
}

/// Reads the tables and finds the batteries; then keeps asking.
fn watch(blocks: Vec<Vec<u8>>) {
    let mut aml = Aml::new(Pc {
        pages: BTreeMap::new(),
        ec: acpi::embedded_controller(),
    });
    for b in &blocks {
        if let Err(e) = aml.load(b) {
            crate::warn!("battery: an ACPI table: {e:?}");
        }
    }
    for ec in aml.devices("PNP0C09") {
        // "Address space 3 can be used now."
        let _ = aml.eval(&format!("{ec}._REG"), &[Value::Int(3), Value::Int(1)]);
    }
    let mut found: Vec<(String, Battery)> = Vec::new();
    for device in aml.devices("PNP0C0A") {
        // Bit 4: there is a battery in the bay.
        let sta = aml.eval(&format!("{device}._STA"), &[]);
        if matches!(sta, Ok(Value::Int(n)) if n & 0x10 == 0) {
            continue;
        }
        if let Some(b) = Battery::info(&mut aml, &device) {
            found.push((device, b));
        }
    }
    let charger = aml.devices("ACPI0003").into_iter().next();
    let mut said = false;
    loop {
        for (device, b) in &mut found {
            b.update(&mut aml, device);
        }
        let plugged = charger.as_ref().and_then(|c| {
            let v = aml.eval(&format!("{c}._PSR"), &[]).ok()?;
            matches!(v, Value::Int(_)).then_some(v != Value::Int(0))
        });
        let batteries: Vec<Battery> = found.iter().map(|(_, b)| b.clone()).collect();
        if !said {
            said = true;
            for b in &batteries {
                crate::info!("battery: {} {}%, {}", b.model, b.percent(), b.status());
            }
        }
        let nothing = batteries.is_empty() && plugged.is_none();
        *NOW.lock() = (!nothing).then_some(Supplies {
            batteries,
            charger: plugged,
        });
        LOOKED.store(true, Ordering::Release);
        if nothing {
            return;
        }
        time::sleep_ms(10_000);
    }
}

/// Starts looking, if a table names a battery (as desktops' do not).
pub fn init() {
    let blocks = acpi::definition_blocks();
    // The compressed id PNP0C0A, and the id as text.
    let id = [0x41u8, 0xd0, 0x0c, 0x0a];
    let named =
        |b: &Vec<u8>| b.windows(4).any(|w| w == id) || b.windows(7).any(|w| w == b"PNP0C0A");
    if !blocks.iter().any(named) {
        LOOKED.store(true, Ordering::Release);
        return;
    }
    crate::task::spawn_named("battery", move || watch(blocks));
}
