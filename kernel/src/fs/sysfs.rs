//! `/sys`: what programs read at start-up, generated once at boot: CPU
//! counts (for `sysconf(_SC_NPROCESSORS_ONLN)`, `os.cpu_count()`), and
//! the display and input devices laid out as udev expects them (device
//! directories with `uevent` and `dev`, `subsystem` links, `/sys/class`
//! and `/sys/dev/char` links), so libudev, libinput and Wayland
//! compositors find `/dev/dri/card0` and `/dev/input/event*`.

use super::{FileType, Inode};
use crate::abi::{Errno, KResult};
use crate::drivers::pci;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// Builds the tree (read-only files on a tmpfs).
pub fn create() -> Arc<dyn Inode> {
    let root = super::tmpfs::Dir::new_root(0o555);
    let cpus = crate::hal::percpu::count();
    let range = if cpus > 1 {
        format!("0-{}\n", cpus - 1)
    } else {
        "0\n".into()
    };
    let mut dir = root.clone();
    for part in ["devices", "system", "cpu"] {
        dir = dir.create(part, FileType::Directory, 0o755).expect("sysfs");
    }
    for name in ["online", "possible", "present"] {
        let f = dir.create(name, FileType::Regular, 0o444).expect("sysfs");
        let _ = f.write_at(0, range.as_bytes());
    }
    for i in 0..cpus {
        let _ = dir.create(&format!("cpu{i}"), FileType::Directory, 0o755);
    }
    for (path, text) in crate::cpuinfo::files() {
        put(&root, &format!("devices/system/cpu/{path}"), &text);
    }
    if crate::cpufreq::available() {
        for i in 0..cpus {
            for file in crate::cpufreq::FILES {
                attr(
                    &root,
                    &format!("devices/system/cpu/cpu{i}/cpufreq/{file}"),
                    move || crate::cpufreq::show(i, file),
                    move |t| crate::cpufreq::store(file, t),
                );
            }
        }
    }
    for part in ["kernel", "fs", "block", "class", "bus", "dev"] {
        let _ = root.create(part, FileType::Directory, 0o755);
    }
    // Where cgroup2 is mounted.
    mkdir(&root, "fs/cgroup");
    devices(&root);
    power(&root);
    {
        let mut roots = ROOTS.lock();
        supplies(&root);
        roots.push(Arc::downgrade(&root));
    }
    if crate::efi::available() {
        let efi = mkdir(&root, "firmware/efi");
        let _ = efi.insert("efivars", super::efivars::root(&efi));
        put(&root, "firmware/efi/fw_platform_size", "64\n");
    }
    root
}

type Store = Box<dyn Fn(&str) -> KResult<()> + Send + Sync>;

/// A file made when it is read and acted on when it is written.
struct Attr {
    ino: u64,
    show: Box<dyn Fn() -> String + Send + Sync>,
    store: Store,
}

impl Inode for Attr {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o644
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let text = (self.show)();
        let rest = text.as_bytes().get(off as usize..).unwrap_or(&[]);
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
    fn write_at(&self, off: u64, data: &[u8]) -> KResult<usize> {
        if off == 0 {
            let text = core::str::from_utf8(data).map_err(|_| Errno::EINVAL)?;
            (self.store)(text.trim())?;
        }
        Ok(data.len())
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Ok(())
    }
}

fn attr(
    root: &Arc<dyn Inode>,
    path: &str,
    show: impl Fn() -> String + Send + Sync + 'static,
    store: impl Fn(&str) -> KResult<()> + Send + Sync + 'static,
) {
    let (show, store) = (Box::new(show), Box::new(store));
    let (dir, name) = path.rsplit_once('/').unwrap();
    let ino = super::new_ino();
    let _ = mkdir(root, dir).insert(name, Arc::new(Attr { ino, show, store }));
}

/// Suspend and its alarm (see power.rs).
fn power(root: &Arc<dyn Inode>) {
    use crate::power;
    attr(root, "power/state", power::states, power::set_state);
    // The only kind of `mem` there is.
    attr(
        root,
        "power/mem_sleep",
        || "[s2idle]\n".into(),
        |t| {
            if t == "s2idle" {
                Ok(())
            } else {
                Err(Errno::EINVAL)
            }
        },
    );
    let rtc = "platform/rtc_cmos/rtc/rtc0";
    device(root, rtc, "rtc", None, "");
    put(root, &format!("devices/{rtc}/name"), "rtc_cmos\n");
    attr(
        root,
        &format!("devices/{rtc}/wakealarm"),
        power::alarm,
        power::set_alarm,
    );
}

/// The trees there are.
static ROOTS: SpinLock<Vec<Weak<dyn Inode>>> = SpinLock::new(Vec::new());

/// The batteries are known now: puts them into the trees made before.
pub fn add_supplies() {
    let mut roots = ROOTS.lock();
    roots.retain(|r| r.strong_count() > 0);
    roots
        .iter()
        .filter_map(Weak::upgrade)
        .for_each(|r| supplies(&r));
}

/// Batteries and the charger (see battery.rs), if they are known.
fn supplies(root: &Arc<dyn Inode>) {
    use crate::battery;
    mkdir(root, "class/power_supply");
    let Some(now) = battery::now() else { return };
    let read_only = |_: &str| Err(Errno::EACCES);
    for (i, b) in now.batteries.iter().enumerate() {
        for (k, (name, _)) in battery::files(b).into_iter().enumerate() {
            let show = move || {
                let now = battery::now();
                let b = now.as_ref().and_then(|n| n.batteries.get(i));
                b.map_or(String::new(), |b| battery::files(b)[k].1.clone() + "\n")
            };
            let path = format!("devices/power_supply/BAT{i}/{name}");
            attr(root, &path, show, read_only);
        }
        let to = format!("../../devices/power_supply/BAT{i}");
        link(root, &format!("class/power_supply/BAT{i}"), &to);
    }
    if now.charger.is_some() {
        put(root, "devices/power_supply/AC/type", "Mains\n");
        let show = || {
            let on = battery::now().and_then(|n| n.charger) == Some(true);
            format!("{}\n", on as u8)
        };
        attr(root, "devices/power_supply/AC/online", show, read_only);
        let to = "../../devices/power_supply/AC";
        link(root, "class/power_supply/AC", to);
    }
}

fn mkdir(root: &Arc<dyn Inode>, path: &str) -> Arc<dyn Inode> {
    let mut d = root.clone();
    for p in path.split('/').filter(|p| !p.is_empty()) {
        d = match d.lookup(p) {
            Ok(x) => x,
            Err(_) => d.create(p, FileType::Directory, 0o755).expect("sysfs"),
        };
    }
    d
}

fn put(root: &Arc<dyn Inode>, path: &str, text: &str) {
    let (dir, name) = path.rsplit_once('/').unwrap();
    if let Ok(f) = mkdir(root, dir).create(name, FileType::Regular, 0o444) {
        let _ = f.write_at(0, text.as_bytes());
    }
}

fn link(root: &Arc<dyn Inode>, path: &str, target: &str) {
    let (dir, name) = path.rsplit_once('/').unwrap();
    let _ = mkdir(root, dir).symlink(name, target);
}

/// A device directory `dev` (under /sys/devices) of `subsystem`, with its
/// device node `(major, minor, name under /dev)` if it has one.
fn device(
    root: &Arc<dyn Inode>,
    dev: &str,
    subsystem: &str,
    node: Option<(u32, u32, &str)>,
    extra: &str,
) {
    let depth = dev.split('/').count() + 1; // "devices/" plus the path
    let up = "../".repeat(depth);
    let name = dev.rsplit('/').next().unwrap();
    let mut uevent = alloc::string::String::new();
    if let Some((ma, mi, n)) = node {
        uevent.push_str(&format!("MAJOR={ma}\nMINOR={mi}\nDEVNAME={n}\n"));
        put(root, &format!("devices/{dev}/dev"), &format!("{ma}:{mi}\n"));
        link(
            root,
            &format!("dev/char/{ma}:{mi}"),
            &format!("../../devices/{dev}"),
        );
    }
    uevent.push_str(extra);
    put(root, &format!("devices/{dev}/uevent"), &uevent);
    link(
        root,
        &format!("devices/{dev}/subsystem"),
        &format!("{up}class/{subsystem}"),
    );
    link(
        root,
        &format!("class/{subsystem}/{name}"),
        &format!("../../devices/{dev}"),
    );
}

/// A PCI device's first 256 bytes.
struct Config {
    ino: u64,
    addr: pci::Address,
}

impl Inode for Config {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn perm(&self) -> u32 {
        0o444
    }
    fn size(&self) -> u64 {
        256
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let n = 256u64.saturating_sub(off).min(buf.len() as u64) as usize;
        for (i, b) in buf[..n].iter_mut().enumerate() {
            *b = self.addr.read8(off as u8 + i as u8);
        }
        Ok(n)
    }
}

/// Where `d` is below /sys/devices: behind the bridges that lead to it.
fn pci_path(all: &[pci::Device], d: &pci::Device) -> String {
    let mut path = String::new();
    let mut at = d;
    // (As many bridges as there are buses, whatever they say.)
    for _ in 0..=u8::MAX {
        path.insert_str(0, &format!("/{}", at.slot()));
        let above = |b: &&pci::Device| b.bus_behind() == Some(at.addr.bus) && b.addr != at.addr;
        match all.iter().find(above) {
            Some(bridge) if at.addr.bus != 0 => at = bridge,
            _ => break,
        }
    }
    format!("pci0000:{:02x}{path}", at.addr.bus)
}

/// Every PCI device, with what Linux's PCI layer says of it: lspci,
/// libdrm, Mesa and Steam look here for what is in the computer.
fn pci_devices(root: &Arc<dyn Inode>, all: &[pci::Device]) {
    for d in all {
        let (a, slot) = (d.addr, d.slot());
        let path = pci_path(all, d);
        let class = (d.class as u32) << 16 | (d.subclass as u32) << 8 | d.prog_if as u32;
        let (sub_vendor, sub_device) = match d.bus_behind() {
            Some(_) => (0, 0),
            None => (a.read16(0x2c), a.read16(0x2e)),
        };
        let modalias = format!(
            "pci:v{:08X}d{:08X}sv{sub_vendor:08X}sd{sub_device:08X}bc{:02X}sc{:02X}i{:02X}",
            d.vendor, d.device, d.class, d.subclass, d.prog_if
        );
        // Start, end and what it is, of each BAR; Linux has a line for the
        // expansion ROM too.
        let mut resource = String::new();
        for bar in d.bars.into_iter().chain([None]) {
            let (start, size, flags) = match bar {
                Some(pci::Bar::Memory { addr, size }) => (addr, size, 0x200),
                Some(pci::Bar::Io { port, size }) => (port as u64, size as u64, 0x100),
                None => (0, 0, 0),
            };
            let end = start + size.saturating_sub(1);
            resource.push_str(&format!("{start:#018x} {end:#018x} {flags:#018x}\n"));
        }
        let driver = d.driver.map_or(String::new(), |n| format!("DRIVER={n}\n"));
        for (file, value) in [
            ("vendor", format!("{:#06x}\n", d.vendor)),
            ("device", format!("{:#06x}\n", d.device)),
            ("subsystem_vendor", format!("{sub_vendor:#06x}\n")),
            ("subsystem_device", format!("{sub_device:#06x}\n")),
            ("revision", format!("{:#04x}\n", a.read8(8))),
            ("class", format!("{class:#08x}\n")),
            ("irq", format!("{}\n", a.read8(0x3c))),
            ("modalias", format!("{modalias}\n")),
            ("resource", resource),
            (
                "uevent",
                format!(
                    "{driver}PCI_CLASS={class:X}\nPCI_ID={:04X}:{:04X}\nPCI_SUBSYS_ID={sub_vendor:04X}:{sub_device:04X}\nPCI_SLOT_NAME={slot}\nMODALIAS={modalias}\n",
                    d.vendor, d.device
                ),
            ),
        ] {
            put(root, &format!("devices/{path}/{file}"), &value);
        }
        let ino = super::new_ino();
        let config = Arc::new(Config { ino, addr: a });
        let _ = mkdir(root, &format!("devices/{path}")).insert("config", config);
        let up = "../".repeat(path.split('/').count() + 1);
        let bus = format!("{up}bus/pci");
        link(root, &format!("devices/{path}/subsystem"), &bus);
        let here = format!("../../../devices/{path}");
        link(root, &format!("bus/pci/devices/{slot}"), &here);
        if let Some(name) = d.driver {
            let to = format!("{bus}/drivers/{name}");
            link(root, &format!("devices/{path}/driver"), &to);
            let here = format!("../{here}");
            link(root, &format!("bus/pci/drivers/{name}/{slot}"), &here);
        }
    }
}

fn devices(root: &Arc<dyn Inode>) {
    let all = pci::devices();
    pci_devices(root, &all);
    if let Some(d) = crate::drm::device_3d() {
        // libdrm finds a card's nodes and Mesa its driver through the PCI
        // device.
        let pci = pci_path(&all, &d);
        for (name, minor) in [("card0", 0), ("renderD128", 128)] {
            let dev = format!("{pci}/drm/{name}");
            link(root, &format!("devices/{dev}/device"), "../..");
            let node = Some((226, minor, &*format!("dri/{name}")));
            device(root, &dev, "drm", node, "DEVTYPE=drm_minor\n");
        }
    } else if crate::drm::present() {
        put(
            root,
            "devices/platform/simple-framebuffer.0/uevent",
            "DRIVER=simple-framebuffer\n",
        );
        device(
            root,
            "platform/simple-framebuffer.0/drm/card0",
            "drm",
            Some((226, 0, "dri/card0")),
            "DEVTYPE=drm_minor\n",
        );
    }
    if let Some((w, h)) = crate::drm::size() {
        put(
            root,
            "class/graphics/fb0/virtual_size",
            &format!("{w},{h}\n"),
        );
    }
    for (i, name, ev) in crate::input::devices() {
        let serio = format!("platform/i8042/serio{i}");
        let input = format!("{serio}/input/input{i}");
        let keyboard = i == 0;
        put(root, &format!("devices/{input}/name"), &format!("{name}\n"));
        put(
            root,
            &format!("devices/{input}/phys"),
            &format!("isa0060/serio{i}/input0\n"),
        );
        put(
            root,
            &format!("devices/{input}/capabilities/ev"),
            &format!("{ev}\n"),
        );
        put(root, &format!("devices/{input}/id/bustype"), "0011\n");
        device(
            root,
            &input,
            "input",
            None,
            &format!(
                "PRODUCT=11/1/{}/ab41\nNAME=\"{name}\"\nPHYS=\"isa0060/serio{i}/input0\"\nPROP={}\nEV={ev}\n",
                if keyboard { 1 } else { 2 },
                if keyboard { 0 } else { 1 }
            ),
        );
        device(
            root,
            &format!("{input}/event{i}"),
            "input",
            Some((13, 64 + i, &format!("input/event{i}"))),
            "",
        );
    }
}
