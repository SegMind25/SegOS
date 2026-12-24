//! What is in this computer, and whether SegOS has a driver for it: for
//! any of them, from /sys and the names people collected (`pci.ids`).
//!
//!     segos-hardware [--all]
//!     segos-hardware --3d on|off      from the next start

use std::path::Path;

const DEVICES: &str = "/sys/bus/pci/devices";
const USB_DEVICES: &str = "/proc/bus/usb/devices";
/// Where systems have the lists of names.
const NAMES: [&str; 3] = [
    "/usr/share/misc",
    "/usr/share/hwdata",
    "/artix/usr/share/hwdata",
];

/// The list of names called `file` (`pci.ids`, `usb.ids`), if there is one.
fn names(file: &str) -> String {
    NAMES
        .iter()
        .find_map(|d| std::fs::read(Path::new(d).join(file)).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// A part of the computer, in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub kind: &'static str,
    pub name: String,
    /// More about it: its number, its place.
    pub detail: String,
    pub works: bool,
    pub state: String,
}

/// What people call a kind of device, by its class and subclass; none for
/// the insides of a computer that nobody asks about.
fn kind(class: u8, sub: u8) -> Option<&'static str> {
    Some(match (class, sub) {
        (0x03, _) => "Graphics",
        (0x02, 0x80) | (0x0d, 0x20 | 0x21) => "Wi-Fi",
        (0x0d, 0x11) => "Bluetooth",
        (0x02, _) => "Network",
        (0x01, _) => "Disks",
        (0x04, 0x00) => "Video",
        (0x04, _) => "Sound",
        (0x0c, 0x03) => "USB",
        (0x08, 0x05) => "Memory cards",
        (0x12, _) => "Accelerator",
        (0xff, _) => "Other",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    /// Its place, `0000:00:02.0`.
    slot: String,
    class: (u8, u8),
    vendor: u16,
    device: u16,
    name: String,
    driver: Option<String>,
}

impl Device {
    fn kind(&self) -> &'static str {
        kind(self.class.0, self.class.1).unwrap_or("Inside")
    }

    /// Whether it does its work, and what to say of that.
    fn state(&self) -> (bool, String) {
        match &self.driver {
            Some(d) => (true, format!("Works (driver: {d})")),
            None if self.class.0 == 0x03 => {
                (false, "Shows the picture; no 3D driver yet".to_string())
            }
            None if kind(self.class.0, self.class.1).is_none() => (true, "Needs none".to_string()),
            None => (false, "No driver yet".to_string()),
        }
    }

    fn ids(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor, self.device)
    }
}

/// The maker's and the device's name in the text of a `pci.ids`: a line
/// `8086  Intel Corporation`, and below it `\t1616  HD Graphics 5500`.
fn name(list: &str, vendor: u16, device: u16) -> Option<String> {
    let (v, d) = (format!("{vendor:04x}  "), format!("\t{device:04x}  "));
    let mut lines = list.lines().skip_while(|l| !l.starts_with(&v));
    let maker = short(lines.next()?.strip_prefix(&v)?);
    let device = lines
        .take_while(|l| l.is_empty() || l.starts_with(['\t', '#']))
        .find_map(|l| l.strip_prefix(&d));
    Some(match device {
        Some(d) => format!("{maker} {}", d.trim()),
        None => maker.to_string(),
    })
}

/// A maker's name without what it is by law.
fn short(maker: &str) -> &str {
    let mut m = maker.trim();
    // `Advanced Micro Devices, Inc. [AMD/ATI]`: the short one is there.
    if let Some((_, s)) = m.rsplit_once('[') {
        return s.trim_end_matches(']');
    }
    const ENDS: [&str; 9] = [
        "Corporation",
        "Corp.",
        "Co.",
        "Ltd.",
        "Inc.",
        "Inc",
        "Limited",
        "Semiconductor",
        "Technology",
    ];
    while let Some(rest) = ENDS.iter().find_map(|e| m.strip_suffix(e)) {
        let rest = rest.trim_end_matches([' ', ',']);
        if rest.is_empty() {
            break;
        }
        m = rest;
    }
    m
}

/// The PCI devices below `dir`, those people ask about first.
fn read(dir: &Path, list: &str) -> Vec<Device> {
    let mut all: Vec<Device> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let number = |f: &str| {
                let text = std::fs::read_to_string(e.path().join(f)).ok()?;
                u32::from_str_radix(text.trim().strip_prefix("0x")?, 16).ok()
            };
            let class = number("class")?;
            let (vendor, device) = (number("vendor")? as u16, number("device")? as u16);
            let driver = std::fs::read_link(e.path().join("driver")).ok();
            Some(Device {
                slot: e.file_name().into_string().ok()?,
                class: ((class >> 16) as u8, (class >> 8) as u8),
                vendor,
                device,
                name: name(list, vendor, device).unwrap_or(format!("{vendor:04x}:{device:04x}")),
                driver: driver.and_then(|d| Some(d.file_name()?.to_str()?.to_string())),
            })
        })
        .collect();
    let place = |d: &Device| {
        const FIRST: [&str; 5] = ["Graphics", "Wi-Fi", "Network", "Sound", "Disks"];
        let at = FIRST.iter().position(|k| *k == d.kind());
        (d.kind() == "Inside", at.unwrap_or(FIRST.len()))
    };
    all.sort_by_key(|d| (place(d), d.kind(), d.slot.clone()));
    all
}

/// The devices of this computer that people ask about, or with `all` every
/// one.
fn devices(all: bool) -> Vec<Device> {
    let mut v = read(DEVICES.as_ref(), &names("pci.ids"));
    v.retain(|d| all || d.kind() != "Inside");
    v
}

/// What people call a USB device by an interface's class and protocol.
fn usb_kind(class: u8, protocol: u8) -> &'static str {
    match (class, protocol) {
        (0x03, 1) => "Keyboard",
        (0x03, 2) => "Mouse",
        (0x03, _) => "Input",
        (0x08, _) => "USB disk",
        (0x02 | 0x0a, _) => "Network",
        (0x01, _) => "Sound",
        (0x0e, _) => "Camera",
        (0x07, _) => "Printer",
        (0xe0, 1) => "Bluetooth",
        _ => "USB device",
    }
}

/// The USB devices in the text of /proc/bus/usb/devices: a paragraph each.
/// Hubs only with `all`.
fn usb(text: &str, list: &str, all: bool) -> Vec<Item> {
    let hex = |line: &str, key: &str| {
        let rest = line.split(key).nth(1)?.trim_start();
        let end = rest.find(|c: char| !c.is_ascii_hexdigit());
        u16::from_str_radix(&rest[..end.unwrap_or(rest.len())], 16).ok()
    };
    let one = |part: &str| {
        let ids = part.lines().find(|l| l.starts_with("P:"))?;
        let (v, d) = (hex(ids, "Vendor=")?, hex(ids, "ProdID=")?);
        let first = part.lines().find(|l| l.starts_with("I:"))?;
        let class = hex(first, "Cls=")? as u8;
        let hub = class == 9;
        if hub && !all {
            return None;
        }
        let driver = first.split("Driver=").nth(1)?.trim();
        let works = driver != "(none)";
        Some(Item {
            kind: if hub {
                "USB hub"
            } else {
                usb_kind(class, hex(first, "Prot=")? as u8)
            },
            name: name(list, v, d).unwrap_or(format!("{v:04x}:{d:04x}")),
            detail: format!("{v:04x}:{d:04x}"),
            works,
            state: if works {
                format!("Works (driver: {driver})")
            } else {
                "No driver yet".into()
            },
        })
    };
    text.split("\n\n").filter_map(one).collect()
}

/// The disk drives in the text of /proc/partitions: what is not a part of
/// another one there.
fn drives(text: &str) -> Vec<Item> {
    let all: Vec<(&str, u64)> = text
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.split_whitespace().skip(2);
            let blocks = f.next()?.parse().ok()?;
            Some((f.next()?, blocks))
        })
        .collect();
    let part = |n: &str| {
        all.iter().any(|(whole, _)| {
            n.strip_prefix(whole).is_some_and(|r| {
                let r = r.strip_prefix('p').unwrap_or(r);
                !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())
            })
        })
    };
    all.iter()
        .filter(|(n, blocks)| *blocks > 0 && !part(n))
        .map(|(n, blocks)| Item {
            kind: if n.starts_with("sr") { "Disc" } else { "Drive" },
            name: crate::ui::size_text(blocks * 1024),
            detail: format!("/dev/{n}"),
            works: true,
            state: "Works".into(),
        })
        .collect()
}

/// Everything there is in this computer that people ask about; with `all`,
/// what is inside too.
pub fn everything(all: bool) -> Vec<Item> {
    let text = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
    let works = |kind, name: String, detail: &str| Item {
        kind,
        name,
        detail: detail.into(),
        works: true,
        state: "Works".into(),
    };
    let info = text("/proc/cpuinfo");
    let microcode = info
        .lines()
        .find_map(|l| l.strip_prefix("microcode\t: "))
        .filter(|v| *v != "0x0")
        .map(|v| format!("microcode {v}"));
    let memory = crate::ui::size_text(crate::monitor::memory("MemTotal"));
    let mut v = vec![
        works(
            "Processor",
            processor(&info),
            &microcode.unwrap_or_default(),
        ),
        works("Memory", memory, ""),
    ];
    if let Some((w, h)) = text("/sys/class/graphics/fb0/virtual_size")
        .trim()
        .split_once(',')
    {
        v.push(works("Screen", format!("{w} x {h}"), ""));
    }
    v.extend(devices(all).into_iter().map(|d| {
        let (works, state) = d.state();
        Item {
            kind: d.kind(),
            detail: d.ids(),
            name: d.name,
            works,
            state,
        }
    }));
    v.extend(drives(&text("/proc/partitions")));
    v.extend(usb(&text(USB_DEVICES), &names("usb.ids"), all));
    if let Some(c) = crate::battery::charge() {
        v.push(works("Battery", format!("{} %", c.percent), ""));
    }
    v
}

/// What /proc/cpuinfo says of the processors: their name, how many cores
/// and threads, and the newest vector instructions.
pub fn processor(info: &str) -> String {
    let get = |k: &str| {
        let l = info
            .lines()
            .find(|l| l.split(':').next().map(str::trim) == Some(k))?;
        Some(l.split_once(':')?.1.trim())
    };
    let threads = info.lines().filter(|l| l.starts_with("processor")).count();
    let mut packages: Vec<&str> = info
        .lines()
        .filter(|l| l.starts_with("physical id"))
        .collect();
    packages.sort_unstable();
    packages.dedup();
    let cores = get("cpu cores").and_then(|c| c.parse::<usize>().ok());
    let cores = cores.map_or(threads, |c| c * packages.len().max(1));
    let mut s = format!(
        "{} ({cores} cores, {threads} threads",
        get("model name").unwrap_or("?")
    );
    let flags = get("flags").unwrap_or("");
    let best = [("avx512f", "AVX-512"), ("avx2", "AVX2"), ("avx", "AVX")]
        .into_iter()
        .find(|(f, _)| flags.split(' ').any(|x| x == *f));
    if let Some((_, n)) = best {
        s.push_str(&format!(", {n}"));
    }
    s + ")"
}

/// Where the kernel's Intel graphics driver keeps whether it is trusted
/// (its `Trust`): a firmware variable, that outlives a PC that stops.
const GRAPHICS: &str =
    "/sys/firmware/efi/efivars/SegosGraphics-5e605036-1915-4d5a-8c5e-5e6057d3d3d3";

/// Whether programs draw with the graphics card, from the next start.
fn set_3d(on: bool) -> std::io::Result<()> {
    if on {
        // Nothing known: it is tried again.
        return match std::fs::remove_file(GRAPHICS) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    // Its attributes first: kept, and there while the system runs.
    let mut data = 7u32.to_le_bytes().to_vec();
    data.extend(b"off");
    std::fs::write(GRAPHICS, data)
}

pub fn main(args: &[String]) {
    if let Some(i) = args.iter().position(|a| a == "--3d") {
        let on = match args.get(i + 1).map(String::as_str) {
            Some("on") => true,
            Some("off") => false,
            _ => {
                eprintln!("usage: segos-hardware [--all] | --3d on|off");
                std::process::exit(2);
            }
        };
        match set_3d(on) {
            Ok(()) => println!("3D is {} from the next start", args[i + 1]),
            Err(e) => {
                eprintln!("segos-hardware: {e} (try sudo)");
                std::process::exit(1);
            }
        }
        return;
    }
    for i in everything(args.iter().any(|a| a == "--all")) {
        let detail = match i.detail.as_str() {
            "" => String::new(),
            d => format!(" [{d}]"),
        };
        println!("{:<13}{}{detail}", i.kind, i.name);
        if i.state != "Works" {
            println!("{:<13}  {}", "", i.state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "# a comment\n\
        1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
        \t73bf  Navi 21 [Radeon RX 6800/6800 XT / 6900 XT]\n\
        10de  NVIDIA Corporation\n\
        \t2684  AD102 [GeForce RTX 4090]\n\
        \t\t10de 16f3  a board\n\
        10ec  Realtek Semiconductor Co., Ltd.\n\
        \tb723  RTL8723BE PCIe Wireless Network Adapter\n\
        8086  Intel Corporation\n\
        \t1616  HD Graphics 5500\n\
        C 03  Display controller\n";

    #[test]
    fn names_of_any_maker() {
        for (v, d, want) in [
            (0x8086, 0x1616, Some("Intel HD Graphics 5500")),
            (0x10de, 0x2684, Some("NVIDIA AD102 [GeForce RTX 4090]")),
            (
                0x1002,
                0x73bf,
                Some("AMD/ATI Navi 21 [Radeon RX 6800/6800 XT / 6900 XT]"),
            ),
            (
                0x10ec,
                0xb723,
                Some("Realtek RTL8723BE PCIe Wireless Network Adapter"),
            ),
            // Its maker is known; the next one's devices are not its.
            (0x1002, 0x2684, Some("AMD/ATI")),
            (0x1af4, 0x1050, None),
        ] {
            assert_eq!(name(LIST, v, d).as_deref(), want);
        }
    }

    #[test]
    fn devices_from_sys() {
        let dir = std::env::temp_dir().join(format!("segos-hardware-{}", std::process::id()));
        let put = |slot: &str, class: &str, v: &str, d: &str, driver: Option<&str>| {
            let p = dir.join(slot);
            std::fs::create_dir_all(&p).unwrap();
            for (f, t) in [("class", class), ("vendor", v), ("device", d)] {
                std::fs::write(p.join(f), format!("{t}\n")).unwrap();
            }
            if let Some(n) = driver {
                let to = format!("../../../bus/pci/drivers/{n}");
                std::os::unix::fs::symlink(to, p.join("driver")).unwrap();
            }
        };
        put("0000:00:00.0", "0x060000", "0x8086", "0x1604", None);
        put("0000:00:1f.2", "0x010601", "0x8086", "0x9c83", Some("ahci"));
        put("0000:00:02.0", "0x030000", "0x8086", "0x1616", None);
        put("0000:08:00.0", "0x028000", "0x10ec", "0xb723", None);
        let found = read(&dir, LIST);
        std::fs::remove_dir_all(&dir).unwrap();
        let said: Vec<_> = found
            .iter()
            .map(|d| (d.kind(), d.state().0, d.name.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                ("Graphics", false, "Intel HD Graphics 5500"),
                (
                    "Wi-Fi",
                    false,
                    "Realtek RTL8723BE PCIe Wireless Network Adapter"
                ),
                ("Disks", true, "Intel"),
                ("Inside", true, "Intel"),
            ]
        );
        assert_eq!(found[2].state().1, "Works (driver: ahci)");
    }

    #[test]
    fn a_processor_in_words() {
        let one = |n: u32| {
            format!(
                "processor\t: {n}\nmodel name\t: Some CPU\nphysical id\t: 0\ncpu cores\t: 2\n\
                 flags\t\t: sse2 avx avx2\n\n"
            )
        };
        let info: String = (0..4).map(one).collect();
        assert_eq!(processor(&info), "Some CPU (2 cores, 4 threads, AVX2)");
    }

    #[test]
    fn usb_devices() {
        let text = "T:  Bus=01 Lev=01 Prnt=00 Port=03 Cnt=00 Dev#=  2 Spd=12 MxCh= 0\n\
            D:  Ver= 2.00 Cls=00 Sub=00 Prot=00 MxPS= 8 #Cfgs=  1\n\
            P:  Vendor=046d ProdID=c52b Rev=12.10\n\
            I:* If#= 0 Alt= 0 Cls=03 Sub=01 Prot=01 Driver=usbhid\n\
            I:* If#= 1 Alt= 0 Cls=03 Sub=01 Prot=02 Driver=usbhid\n\n\
            T:  Bus=01 Lev=01\nP:  Vendor=05e3 ProdID=0608 Rev=1\n\
            I:* If#= 0 Alt= 0 Cls=09 Sub=00 Prot=00 Driver=hub\n\n\
            T:  Bus=01 Lev=02\nP:  Vendor=0bda ProdID=5776 Rev=1\n\
            I:* If#= 0 Alt= 0 Cls=0e Sub=01 Prot=00 Driver=(none)\n\n";
        let list = "046d  Logitech, Inc.\n\tc52b  Unifying Receiver\n";
        let said = |all| -> Vec<_> {
            usb(text, list, all)
                .into_iter()
                .map(|i| (i.kind, i.works, i.name))
                .collect()
        };
        let receiver = ("Keyboard", true, "Logitech Unifying Receiver".to_string());
        let camera = ("Camera", false, "0bda:5776".to_string());
        assert_eq!(said(false), [receiver.clone(), camera.clone()]);
        assert_eq!(said(true).len(), 3);
    }

    #[test]
    fn whole_drives() {
        let text = "major minor  #blocks  name\n\n   8 0 1000 sda\n   8 1 500 sda1\n\
            259 0 2000 nvme0n1\n 259 1 100 nvme0n1p1\n  11 0 900 sr0\n  8 16 0 sdb\n";
        let said: Vec<_> = drives(text)
            .into_iter()
            .map(|i| (i.kind, i.detail))
            .collect();
        let want = [("Drive", "sda"), ("Drive", "nvme0n1"), ("Disc", "sr0")];
        assert_eq!(said, want.map(|(k, n)| (k, format!("/dev/{n}"))));
    }
}
