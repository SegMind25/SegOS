//! seginstall: puts SegOS on a computer's disk, from the live disc.
//!
//! A Wayland client in the desktop, laid out like other systems'
//! installers: steps down the left, a page on the right, Back and Next at
//! the bottom. Welcome, the disk, who uses the computer, gaming mode, a
//! summary, then the work with a progress bar, and a restart.
//!
//! The work (`install`): a new GPT on the chosen disk with an EFI system
//! partition and a root partition; the live disc's two partitions copied
//! into them (the same FAT and ext4 images the disc boots from), the ext4
//! grown to fill its partition; then the new root is mounted and set up
//! (computer name, user, desktop at start, gaming mode, no installer).
//!
//!     seginstall                     the installer, in the desktop
//!     seginstall --list              the disks it would offer
//!     seginstall --auto DISK [NAME]  install without asking: a user "user"
//!                                    with the password in the
//!                                    environment's SEGINSTALL_PASSWORD

use crate::font::Font;
use crate::gfx::{Canvas, Rect};
use crate::segterm::{Wl, key_bytes, memfd};
use crate::sys::{self, POLLIN, PollFd};
use crate::wire::{Args, Event, messages};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};

const W: i32 = 880;
/// A theme's picture on the Appearance page.
const PREVIEW_W: i32 = 124;
const PREVIEW_H: i32 = 78;
const H: i32 = 580;
const SIDE: i32 = 240;
const ACCENT: u32 = 0x3daee9;
const SIDE_BG: u32 = 0x1b1e24;
const PAGE_BG: u32 = 0xf4f5f7;
const INK: u32 = 0x232629;
const MUTED: u32 = 0x6c7380;
const DANGER: u32 = 0xda4453;
const SANS: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
const SANS_BOLD: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf";

const STEPS: [&str; 8] = [
    "Welcome",
    "Disk",
    "Your computer",
    "Gaming",
    "Appearance",
    "Summary",
    "Installing",
    "Finished",
];

/// Pages after the choices.
const LOOK: usize = 4;
const SUMMARY: usize = 5;
const INSTALLING: usize = 6;
const FINISHED: usize = 7;
/// The password's place in the account page's boxes; its repetition
/// follows.
const PASSWORD: usize = 3;

unsafe extern "C" {
    fn mount(
        src: *const u8,
        target: *const u8,
        fstype: *const u8,
        flags: u64,
        data: *const u8,
    ) -> i32;
    fn umount2(target: *const u8, flags: i32) -> i32;
    fn sync();
    fn reboot(cmd: i32) -> i32;
}

const BLKRRPART: u64 = 0x125f;
const BLKGETSIZE64: u64 = 0x8008_1272;
const SECTOR: u64 = 512;

// ---------------------------------------------------------------- disks

#[derive(Clone)]
pub struct Disk {
    pub name: String,
    pub bytes: u64,
}

/// The disk the running system came from (the live disc), from the root
/// mount's device: `sr0p2` -> `sr0`, `sda2` -> `sda`.
fn source_disk() -> Option<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    let dev = mounts.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let (src, at) = (f.next()?, f.next()?);
        (at == "/").then(|| src.to_string())
    })?;
    let name = dev.strip_prefix("/dev/")?;
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let base = match base.strip_suffix('p') {
        Some(b) if b.ends_with(|c: char| c.is_ascii_digit()) => b,
        _ => base,
    };
    Some(base.to_string())
}

/// Whole disks one can install on: SATA/SCSI/USB (`sdX`), virtio
/// (`vdX`) and NVMe (`nvmeXnY`) disks, not the live disc's.
pub fn disks() -> Vec<Disk> {
    let source = source_disk();
    let text = std::fs::read_to_string("/proc/partitions").unwrap_or_default();
    let mut v = Vec::new();
    for line in text.lines().skip(2) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() != 4 {
            continue;
        }
        let name = f[3];
        let whole = (name.starts_with("sd") || name.starts_with("vd"))
            && name[2..].chars().all(|c| c.is_ascii_lowercase())
            || name.starts_with("nvme") && !name.contains('p');
        if !whole || Some(name) == source.as_deref() {
            continue;
        }
        let bytes = f[2].parse::<u64>().unwrap_or(0) * 1024;
        v.push(Disk {
            name: name.into(),
            bytes,
        });
    }
    v
}

fn size_text(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

// ------------------------------------------------------------------ GPT

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

const ESP_TYPE: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];
const LINUX_FS_TYPE: [u8; 16] = [
    0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];

fn random_guid() -> [u8; 16] {
    let mut g = [0u8; 16];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut g);
    }
    g[7] = (g[7] & 0x0f) | 0x40;
    g[8] = (g[8] & 0x3f) | 0x80;
    g
}

/// (first LBA, last LBA) of partitions 1 and 2 in `disk`'s GPT.
fn read_gpt(disk: &mut File) -> io::Result<[(u64, u64); 2]> {
    let mut b = vec![0u8; 34 * SECTOR as usize];
    disk.seek(SeekFrom::Start(0))?;
    disk.read_exact(&mut b)?;
    if &b[512..520] != b"EFI PART" {
        return Err(io::Error::other("the live disc has no partition table"));
    }
    let entry = |i: usize| {
        let e = &b[1024 + i * 128..1024 + (i + 1) * 128];
        (
            u64::from_le_bytes(e[32..40].try_into().unwrap()),
            u64::from_le_bytes(e[40..48].try_into().unwrap()),
        )
    };
    Ok([entry(0), entry(1)])
}

/// A new protective MBR and GPT on `disk` (of `sectors` sectors) with
/// `parts`: (type, first LBA, last LBA, name).
fn write_gpt(
    disk: &mut File,
    sectors: u64,
    parts: &[([u8; 16], u64, u64, &str)],
) -> io::Result<()> {
    let last = sectors - 1;
    let array_sectors = 32;
    let first_usable = 2 + array_sectors;
    let last_usable = sectors - 2 - array_sectors;
    let mut mbr = [0u8; 512];
    mbr[446 + 1..446 + 4].copy_from_slice(&[0, 2, 0]);
    mbr[446 + 4] = 0xee;
    mbr[446 + 5..446 + 8].copy_from_slice(&[0xff, 0xff, 0xff]);
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&(last.min(u32::MAX as u64) as u32).to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xaa;
    let mut array = vec![0u8; 128 * 128];
    for (i, (ty, first, end, name)) in parts.iter().enumerate() {
        let e = &mut array[i * 128..(i + 1) * 128];
        e[0..16].copy_from_slice(ty);
        e[16..32].copy_from_slice(&random_guid());
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&end.to_le_bytes());
        for (j, c) in name.encode_utf16().take(36).enumerate() {
            e[56 + j * 2..58 + j * 2].copy_from_slice(&c.to_le_bytes());
        }
    }
    let array_crc = crc32(&array);
    let disk_guid = random_guid();
    let header = |me: u64, other: u64, array_lba: u64| {
        let mut h = [0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&me.to_le_bytes());
        h[32..40].copy_from_slice(&other.to_le_bytes());
        h[40..48].copy_from_slice(&first_usable.to_le_bytes());
        h[48..56].copy_from_slice(&last_usable.to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&array_lba.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&array_crc.to_le_bytes());
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };
    let mut put = |lba: u64, data: &[u8]| -> io::Result<()> {
        disk.seek(SeekFrom::Start(lba * SECTOR))?;
        disk.write_all(data)
    };
    put(0, &mbr)?;
    put(1, &header(1, last, 2))?;
    put(2, &array)?;
    put(last - array_sectors, &array)?;
    put(last, &header(last, 1, last - array_sectors))?;
    Ok(())
}

// -------------------------------------------------------------- install

#[derive(Clone)]
pub struct Choices {
    pub disk: Disk,
    pub full_name: String,
    pub user: String,
    pub password: String,
    pub hostname: String,
    pub gaming: bool,
    /// The desktop theme's id.
    pub theme: &'static str,
}

#[derive(Default)]
pub struct Progress {
    pub fraction: f32,
    pub step: String,
    pub done: bool,
    pub error: Option<String>,
}

type Shared = Arc<Mutex<Progress>>;

fn report(p: &Shared, fraction: f32, step: &str) {
    let mut g = p.lock().unwrap();
    g.fraction = fraction;
    g.step = step.into();
    eprintln!("seginstall: {:3.0}% {step}", fraction * 100.0);
}

fn c(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

/// Copies `len` bytes from `src` at `from` to `dst` at `to`, moving the
/// progress from `p0` to `p1`.
#[allow(clippy::too_many_arguments)]
fn copy(
    src: &mut File,
    from: u64,
    dst: &mut File,
    to: u64,
    len: u64,
    p: &Shared,
    (p0, p1): (f32, f32),
    what: &str,
) -> io::Result<()> {
    src.seek(SeekFrom::Start(from))?;
    dst.seek(SeekFrom::Start(to))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    let mut last_shown = 0u64;
    while done < len {
        let n = (len - done).min(buf.len() as u64) as usize;
        src.read_exact(&mut buf[..n])?;
        dst.write_all(&buf[..n])?;
        done += n as u64;
        if done - last_shown >= 16 << 20 || done == len {
            last_shown = done;
            let f = p0 + (p1 - p0) * done as f32 / len as f32;
            report(
                p,
                f,
                &format!("{what} ({} of {} MB)", done >> 20, len >> 20),
            );
        }
    }
    Ok(())
}

pub fn install(ch: &Choices, p: &Shared) -> io::Result<()> {
    let src_name =
        source_disk().ok_or(io::Error::other("cannot tell which disk is the live disc"))?;
    let mut src = File::open(format!("/dev/{src_name}"))?;
    let [esp, root] = read_gpt(&mut src)?;
    let esp_sectors = esp.1 - esp.0 + 1;
    let root_sectors = root.1 - root.0 + 1;

    report(p, 0.01, "Partitioning the disk");
    let path = format!("/dev/{}", ch.disk.name);
    let mut dst = OpenOptions::new().read(true).write(true).open(&path)?;
    let mut size = [0u8; 8];
    sys::ioctl_bytes(dst.as_raw_fd(), BLKGETSIZE64, &mut size)?;
    let sectors = u64::from_le_bytes(size) / SECTOR;
    let esp_first = 2048;
    let root_first = (esp_first + esp_sectors).div_ceil(2048) * 2048;
    let root_last = sectors - 2 - 32 - 1;
    if root_last < root_first + root_sectors {
        return Err(io::Error::other(format!(
            "{path} is too small: SegOS needs {} MB",
            ((root_first + root_sectors + 2048) * SECTOR) >> 20
        )));
    }
    write_gpt(
        &mut dst,
        sectors,
        &[
            (
                ESP_TYPE,
                esp_first,
                esp_first + esp_sectors - 1,
                "EFI System Partition",
            ),
            (LINUX_FS_TYPE, root_first, root_last, "SegOS"),
        ],
    )?;
    copy(
        &mut src,
        esp.0 * SECTOR,
        &mut dst,
        esp_first * SECTOR,
        esp_sectors * SECTOR,
        p,
        (0.02, 0.06),
        "Copying the boot files",
    )?;
    copy(
        &mut src,
        root.0 * SECTOR,
        &mut dst,
        root_first * SECTOR,
        root_sectors * SECTOR,
        p,
        (0.06, 0.92),
        "Copying the system",
    )?;
    dst.sync_all()?;
    report(p, 0.93, "Reading the new partition table");
    sys::ioctl_int(dst.as_raw_fd(), BLKRRPART, 0)?;
    drop(dst);

    let part = if ch.disk.name.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{path}p2")
    } else {
        format!("{path}2")
    };
    grow(&part, p)?;
    let target = "/tmp/seginstall-target";
    std::fs::create_dir_all(target)?;
    let r = unsafe {
        mount(
            c(&part).as_ptr(),
            c(target).as_ptr(),
            c("ext4").as_ptr(),
            0,
            std::ptr::null(),
        )
    };
    if r != 0 {
        return Err(io::Error::other(format!(
            "cannot mount {part}: {}",
            io::Error::last_os_error()
        )));
    }
    let configured = configure(target, ch);
    unsafe {
        sync();
        umount2(c(target).as_ptr(), 0);
        sync();
    }
    configured?;
    report(p, 1.0, "SegOS is installed");
    p.lock().unwrap().done = true;
    Ok(())
}

/// Grows the copied root file system (the size of the disc's) to fill its
/// partition, with e2fsprogs' resize2fs, before it is first mounted. A
/// disc without that program installs a system of the disc's size.
fn grow(part: &str, p: &Shared) -> io::Result<()> {
    const RESIZE2FS: &str = "/usr/sbin/resize2fs";
    if std::path::Path::new(RESIZE2FS).exists() {
        report(p, 0.94, "Using the whole disk");
        // -f: the copy is fresh, no e2fsck needs to have run on it.
        let out = std::process::Command::new(RESIZE2FS)
            .args(["-f", part])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "resize2fs {part}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    report(p, 0.97, "Setting up the new system");
    Ok(())
}

/// The new system's settings, in its root at `t`.
fn configure(t: &str, ch: &Choices) -> io::Result<()> {
    let etc = format!("{t}/etc");
    std::fs::write(format!("{etc}/hostname"), format!("{}\n", ch.hostname))?;
    // /etc/hosts: the new name resolves to this machine.
    let hosts = std::fs::read_to_string(format!("{etc}/hosts")).unwrap_or_default();
    if !hosts.contains(&ch.hostname) {
        std::fs::write(
            format!("{etc}/hosts"),
            format!("{hosts}127.0.1.1\t{}\n", ch.hostname),
        )?;
    }
    // Root has no password: the user, an administrator, has sudo.
    segauth::lock(t, "root")?;
    segauth::add_user(t, &ch.user, &ch.full_name, Some(&ch.password), true)?;
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    std::fs::set_permissions(format!("{t}/root"), private)?;
    // Not a live disc any more: the desktop at start, no installer.
    let _ = std::fs::remove_file(format!("{etc}/segos-live"));
    std::fs::write(
        format!("{etc}/segos-installed"),
        "installed by seginstall\n",
    )?;
    std::fs::write(format!("{etc}/segos-desktop"), "")?;
    if ch.gaming {
        std::fs::write(format!("{etc}/segos-gaming"), "")?;
    } else {
        let _ = std::fs::remove_file(format!("{etc}/segos-gaming"));
    }
    std::fs::create_dir_all(format!("{etc}/segdesk"))?;
    std::fs::write(format!("{etc}/segdesk/theme"), format!("{}\n", ch.theme))?;
    let apps = format!("{etc}/segdesk/apps");
    if let Ok(list) = std::fs::read_to_string(&apps) {
        let kept: String = list
            .lines()
            .filter(|l| !l.contains("seginstall"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&apps, kept)?;
    }
    Ok(())
}

// ------------------------------------------------------------------- UI

#[derive(Default)]
struct Ids {
    registry: u32,
    compositor: u32,
    shm: u32,
    wm: u32,
    seat: u32,
    surface: u32,
    xsurface: u32,
    toplevel: u32,
    keyboard: u32,
    pointer: u32,
    pool: u32,
    buffer: u32,
    frame: u32,
    sync: u32,
}

/// A button or other clickable thing on the page drawn last.
#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Back,
    Next,
    Disk(usize),
    Field(usize),
    Toggle,
    Theme(usize),
}

struct App {
    wl: Wl,
    ids: Ids,
    font: Font,
    bold: Font,
    map: Option<sys::Map>,
    configured: bool,
    busy: bool,
    dirty: bool,
    done: bool,
    mods: u32,
    pointer: (i32, i32),
    hits: Vec<(Rect, Hit)>,

    page: usize,
    disks: Vec<Disk>,
    disk: usize,
    /// Your name, computer name, user name, password, and that again.
    fields: [String; 5],
    field: usize,
    user_edited: bool,
    gaming: bool,
    /// The desktop's look, an index into the themes.
    theme: usize,
    /// Small pictures of each theme's wallpaper.
    previews: Vec<Vec<u32>>,
    progress: Shared,
}

pub fn main(args: &[String]) {
    if args.iter().any(|a| a == "--list") {
        for d in disks() {
            println!("/dev/{}\t{}", d.name, size_text(d.bytes));
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--auto") {
        let name = args
            .get(i + 1)
            .map(|s| s.trim_start_matches("/dev/").to_string());
        let Some(disk) = name.and_then(|n| disks().into_iter().find(|d| d.name == n)) else {
            eprintln!("seginstall: no such disk (see seginstall --list)");
            std::process::exit(1);
        };
        let password = std::env::var("SEGINSTALL_PASSWORD").unwrap_or_default();
        if password.is_empty() {
            eprintln!("seginstall: --auto needs the user's password in SEGINSTALL_PASSWORD");
            std::process::exit(1);
        }
        let ch = Choices {
            password,
            disk,
            full_name: "SegOS User".into(),
            user: "user".into(),
            hostname: args.get(i + 2).cloned().unwrap_or("segos-pc".into()),
            gaming: true,
            theme: crate::theme::THEMES[0].id,
        };
        let p = Shared::default();
        match install(&ch, &p) {
            Ok(()) => println!("SEGINSTALL-OK"),
            Err(e) => {
                eprintln!("seginstall: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(e) = run() {
        eprintln!("seginstall: {e}");
        std::process::exit(1);
    }
}

fn run() -> io::Result<()> {
    let font = Font::load(SANS).ok_or(io::Error::other("no font"))?;
    let bold = Font::load(SANS_BOLD).unwrap_or_else(|| Font::load(SANS).unwrap());
    let mut app = App {
        wl: Wl::connect()?,
        ids: Ids::default(),
        font,
        bold,
        map: None,
        configured: false,
        busy: false,
        dirty: true,
        done: false,
        mods: 0,
        pointer: (-1, -1),
        hits: Vec::new(),
        page: 0,
        disks: disks(),
        disk: 0,
        fields: [
            String::new(),
            "segos-pc".into(),
            String::new(),
            String::new(),
            String::new(),
        ],
        field: 0,
        user_edited: false,
        gaming: true,
        theme: 0,
        previews: crate::theme::THEMES
            .iter()
            .map(|t| crate::theme::wallpaper(t, PREVIEW_W, PREVIEW_H))
            .collect(),
        progress: Shared::default(),
    };
    app.start()?;
    app.event_loop()
}

impl App {
    fn start(&mut self) -> io::Result<()> {
        let wl = &mut self.wl;
        self.ids.registry = wl.id();
        self.ids.sync = wl.id();
        wl.send(Event::new(1, 1).u32(self.ids.registry));
        wl.send(Event::new(1, 0).u32(self.ids.sync));
        wl.flush(&[])?;
        while self.ids.sync != 0 && !self.done {
            self.wait(-1)?;
        }
        if self.ids.compositor == 0 || self.ids.shm == 0 || self.ids.wm == 0 {
            return Err(io::Error::other("the desktop lacks a needed global"));
        }
        let wl = &mut self.wl;
        self.ids.surface = wl.id();
        self.ids.xsurface = wl.id();
        self.ids.toplevel = wl.id();
        wl.send(Event::new(self.ids.compositor, 0).u32(self.ids.surface));
        wl.send(
            Event::new(self.ids.wm, 2)
                .u32(self.ids.xsurface)
                .u32(self.ids.surface),
        );
        wl.send(Event::new(self.ids.xsurface, 1).u32(self.ids.toplevel));
        wl.send(Event::new(self.ids.toplevel, 2).string("Install SegOS"));
        wl.send(Event::new(self.ids.toplevel, 3).string("seginstall"));
        // A fixed size: min = max.
        wl.send(Event::new(self.ids.toplevel, 7).i32(W).i32(H));
        wl.send(Event::new(self.ids.toplevel, 8).i32(W).i32(H));
        wl.send(Event::new(self.ids.surface, 6));
        wl.flush(&[])
    }

    fn wait(&mut self, timeout: i32) -> io::Result<()> {
        let mut p = [PollFd {
            fd: self.wl.sock.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        sys::wait(&mut p, timeout)?;
        if p[0].revents != 0 {
            if !self.wl.read()? {
                self.done = true;
            }
            let (msgs, used) = messages(&self.wl.inbuf);
            self.wl.inbuf.drain(..used);
            for (obj, op, body) in msgs {
                self.event(obj, op, &body);
            }
        }
        Ok(())
    }

    fn bind(&mut self, name: u32, iface: &str, ver: u32) -> u32 {
        let id = self.wl.id();
        self.wl.send(
            Event::new(self.ids.registry, 0)
                .u32(name)
                .string(iface)
                .u32(ver)
                .u32(id),
        );
        id
    }

    fn event(&mut self, obj: u32, op: u16, body: &[u8]) {
        let mut a = Args::new(body);
        let ids = &self.ids;
        if obj == 1 && op == 0 {
            let (o, code) = (a.u32(), a.u32());
            eprintln!(
                "seginstall: protocol error on {o} ({code}): {:?}",
                a.string()
            );
            self.done = true;
        } else if obj == ids.registry && op == 0 {
            let (name, iface, ver) = (a.u32(), a.string().unwrap_or_default(), a.u32());
            match iface.as_str() {
                "wl_compositor" => self.ids.compositor = self.bind(name, &iface, ver.min(4)),
                "wl_shm" => self.ids.shm = self.bind(name, &iface, 1),
                "xdg_wm_base" => self.ids.wm = self.bind(name, &iface, ver.min(2)),
                "wl_seat" if self.ids.seat == 0 => {
                    self.ids.seat = self.bind(name, &iface, ver.min(5))
                }
                _ => {}
            }
        } else if obj == ids.sync && op == 0 {
            self.ids.sync = 0;
        } else if obj == ids.frame && op == 0 {
            self.ids.frame = 0;
        } else if obj == ids.wm && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(self.ids.wm, 3).u32(serial));
        } else if obj == ids.xsurface && op == 0 {
            let serial = a.u32();
            self.wl.send(Event::new(self.ids.xsurface, 4).u32(serial));
            self.configured = true;
            self.dirty = true;
        } else if obj == ids.toplevel && op == 1 {
            // Close: not while the disk is being written.
            if self.page != INSTALLING {
                self.done = true;
            }
        } else if obj == ids.seat && op == 0 {
            let caps = a.u32();
            if caps & 2 != 0 && self.ids.keyboard == 0 {
                self.ids.keyboard = self.wl.id();
                let id = self.ids.keyboard;
                self.wl.send(Event::new(self.ids.seat, 1).u32(id));
            }
            if caps & 1 != 0 && self.ids.pointer == 0 {
                self.ids.pointer = self.wl.id();
                let id = self.ids.pointer;
                self.wl.send(Event::new(self.ids.seat, 0).u32(id));
            }
        } else if obj == ids.keyboard {
            match op {
                0 => {
                    if !self.wl.fds.is_empty() {
                        sys::close_fd(self.wl.fds.remove(0));
                    }
                }
                3 => {
                    let (_serial, _time, key, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                    if state == 1 {
                        self.key(key);
                    }
                }
                4 => {
                    let (_serial, dep, latched, locked) = (a.u32(), a.u32(), a.u32(), a.u32());
                    self.mods = dep | latched | locked;
                }
                _ => {}
            }
        } else if obj == ids.pointer {
            match op {
                0 => {
                    let (_serial, _surface) = (a.u32(), a.u32());
                    self.pointer = (a.i32() / 256, a.i32() / 256);
                }
                2 => {
                    let _time = a.u32();
                    self.pointer = (a.i32() / 256, a.i32() / 256);
                }
                3 => {
                    let (_serial, _time, button, state) = (a.u32(), a.u32(), a.u32(), a.u32());
                    if button == 0x110 && state == 1 {
                        self.click();
                    }
                }
                _ => {}
            }
        } else if obj == ids.buffer && op == 0 {
            self.busy = false;
        }
    }

    fn click(&mut self) {
        let (x, y) = self.pointer;
        let Some(&(_, hit)) = self.hits.iter().find(|(r, _)| r.contains(x, y)) else {
            return;
        };
        match hit {
            Hit::Back => self.back(),
            Hit::Next => self.next(),
            Hit::Disk(i) => self.disk = i,
            Hit::Field(i) => self.field = i,
            Hit::Toggle => self.gaming = !self.gaming,
            Hit::Theme(i) => self.theme = i,
        }
        self.dirty = true;
    }

    fn can_go_on(&self) -> bool {
        match self.page {
            1 => !self.disks.is_empty(),
            2 => self.account_problem().is_none(),
            INSTALLING => false,
            _ => true,
        }
    }

    /// What keeps the account page from being complete.
    fn account_problem(&self) -> Option<&'static str> {
        let [_, host, user, password, again] = &self.fields;
        if host.is_empty() || host.starts_with('-') {
            Some("The computer needs a name that starts with a letter or digit.")
        } else if !segauth::valid_name(user) {
            Some("The user name starts with a letter.")
        } else if segauth::by_name("", user).is_some() {
            Some("SegOS itself uses that user name: choose another.")
        } else if password.chars().count() < segauth::MIN_PASSWORD {
            Some("Choose a password of at least 6 characters.")
        } else if password != again {
            Some("Type the same password in both boxes.")
        } else {
            None
        }
    }

    fn back(&mut self) {
        if (1..INSTALLING).contains(&self.page) {
            self.page -= 1;
        }
    }

    fn next(&mut self) {
        if !self.can_go_on() {
            return;
        }
        match self.page {
            SUMMARY => self.begin(),
            FINISHED => unsafe {
                sync();
                reboot(0x0123_4567);
            },
            _ => self.page += 1,
        }
    }

    fn begin(&mut self) {
        self.page = INSTALLING;
        let ch = Choices {
            disk: self.disks[self.disk].clone(),
            full_name: self.fields[0].clone(),
            user: self.fields[2].clone(),
            password: self.fields[PASSWORD].clone(),
            hostname: self.fields[1].clone(),
            gaming: self.gaming,
            theme: crate::theme::THEMES[self.theme].id,
        };
        let p = self.progress.clone();
        std::thread::spawn(move || {
            if let Err(e) = install(&ch, &p) {
                eprintln!("seginstall: {e}");
                p.lock().unwrap().error = Some(e.to_string());
            }
        });
    }

    fn key(&mut self, key: u32) {
        const ESC: u32 = 1;
        const BACKSPACE: u32 = 14;
        const TAB: u32 = 15;
        const ENTER: u32 = 28;
        const SPACE: u32 = 57;
        const UP: u32 = 103;
        const DOWN: u32 = 108;
        const LEFT: u32 = 105;
        const RIGHT: u32 = 106;
        self.dirty = true;
        match key {
            ENTER => return self.next(),
            ESC => return self.back(),
            _ => {}
        }
        match self.page {
            1 => match key {
                UP if self.disk > 0 => self.disk -= 1,
                DOWN if self.disk + 1 < self.disks.len() => self.disk += 1,
                _ => {}
            },
            2 => match key {
                TAB | DOWN => self.field = (self.field + 1) % self.fields.len(),
                UP => self.field = (self.field + self.fields.len() - 1) % self.fields.len(),
                BACKSPACE => {
                    self.fields[self.field].pop();
                    if self.field == 2 {
                        self.user_edited = true;
                    }
                    self.derive_user();
                }
                _ => {
                    let bytes = key_bytes(key, self.mods, false);
                    if let [b] = bytes[..]
                        && (0x20..0x7f).contains(&b)
                    {
                        let ch = b as char;
                        let ok = match self.field {
                            0 | PASSWORD.. => true,
                            _ => ch.is_ascii_alphanumeric() || ch == '-',
                        };
                        let most = if self.field >= PASSWORD { 128 } else { 32 };
                        if ok && self.fields[self.field].len() < most {
                            let ch = if matches!(self.field, 0 | PASSWORD..) {
                                ch
                            } else {
                                ch.to_ascii_lowercase()
                            };
                            self.fields[self.field].push(ch);
                            if self.field == 2 {
                                self.user_edited = true;
                            }
                            self.derive_user();
                        }
                    }
                }
            },
            3 if key == SPACE => self.gaming = !self.gaming,
            LOOK => {
                let n = crate::theme::THEMES.len();
                match key {
                    UP | LEFT => self.theme = (self.theme + n - 1) % n,
                    DOWN | RIGHT | TAB => self.theme = (self.theme + 1) % n,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The user name follows the name typed, until edited by hand.
    fn derive_user(&mut self) {
        if !self.user_edited {
            self.fields[2] = self.fields[0]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect();
        }
    }

    fn event_loop(&mut self) -> io::Result<()> {
        let mut shown = (0.0f32, String::new(), false, false);
        while !self.done {
            self.wl.flush(&[])?;
            self.wait(if self.page == INSTALLING { 200 } else { -1 })?;
            if self.page == INSTALLING {
                let p = self.progress.lock().unwrap();
                let now = (p.fraction, p.step.clone(), p.done, p.error.is_some());
                if now != shown {
                    shown = now;
                    self.dirty = true;
                }
                if p.done {
                    drop(p);
                    self.page = FINISHED;
                }
            }
            if self.dirty && self.configured && !self.busy && self.ids.frame == 0 {
                self.draw()?;
            }
        }
        Ok(())
    }

    fn buffer(&mut self) -> io::Result<()> {
        if self.map.is_some() {
            return Ok(());
        }
        let len = (W * H * 4) as usize;
        let fd = memfd(len)?;
        let map = sys::Map::new(fd, len, 0, true)?;
        self.ids.pool = self.wl.id();
        self.ids.buffer = self.wl.id();
        let (pool, buffer, shm) = (self.ids.pool, self.ids.buffer, self.ids.shm);
        self.wl.send(Event::new(shm, 0).u32(pool).i32(len as i32));
        self.wl.flush(&[fd])?;
        sys::close_fd(fd);
        self.wl.send(
            Event::new(pool, 0)
                .u32(buffer)
                .i32(0)
                .i32(W)
                .i32(H)
                .i32(W * 4)
                .u32(1),
        );
        self.map = Some(map);
        Ok(())
    }

    fn draw(&mut self) -> io::Result<()> {
        self.buffer()?;
        let mut map = self.map.take().unwrap();
        {
            let mut c = Canvas::new(W, H, map.words_mut());
            self.paint(&mut c);
        }
        self.map = Some(map);
        let (s, buffer) = (self.ids.surface, self.ids.buffer);
        self.ids.frame = self.wl.id();
        let frame = self.ids.frame;
        self.wl.send(Event::new(s, 1).u32(buffer).i32(0).i32(0));
        self.wl.send(Event::new(s, 2).i32(0).i32(0).i32(W).i32(H));
        self.wl.send(Event::new(s, 3).u32(frame));
        self.wl.send(Event::new(s, 6));
        self.busy = true;
        self.dirty = false;
        Ok(())
    }

    /// Text in `px` pixels at (`x`, `y`) (the baseline), in the regular or
    /// bold face.
    #[allow(clippy::too_many_arguments)]
    fn t(
        &mut self,
        c: &mut Canvas,
        bold: bool,
        px: u16,
        x: i32,
        y: i32,
        s: &str,
        color: u32,
    ) -> i32 {
        let f = if bold { &mut self.bold } else { &mut self.font };
        c.text(f, px, x, y, s, color | 0xff00_0000)
    }

    /// Text wrapped to `width`; returns the y after it.
    #[allow(clippy::too_many_arguments)]
    fn para(
        &mut self,
        c: &mut Canvas,
        px: u16,
        x: i32,
        mut y: i32,
        width: i32,
        s: &str,
        color: u32,
    ) -> i32 {
        let mut line = String::new();
        for word in s.split(' ') {
            let trial = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if self.font.width(&trial, px) > width && !line.is_empty() {
                self.t(c, false, px, x, y, &line, color);
                y += px as i32 * 3 / 2;
                line = word.to_string();
            } else {
                line = trial;
            }
        }
        if !line.is_empty() {
            self.t(c, false, px, x, y, &line, color);
            y += px as i32 * 3 / 2;
        }
        y
    }

    fn button(
        &mut self,
        c: &mut Canvas,
        r: Rect,
        label: &str,
        primary: bool,
        enabled: bool,
        hit: Hit,
    ) {
        let (bg, fg, border) = match (primary, enabled) {
            (true, true) => (ACCENT, 0xffffff, ACCENT),
            (true, false) => (0xa9cfe6, 0xffffff, 0xa9cfe6),
            (false, _) => (0xffffff, INK, 0xc8ccd2),
        };
        c.round_rect(r, 6, border | 0xff00_0000);
        c.round_rect(r.grow(-1), 5, bg | 0xff00_0000);
        let w = self.bold.width(label, 14);
        self.t(
            c,
            true,
            14,
            r.x + (r.w - w) / 2,
            r.y + r.h / 2 + 5,
            label,
            fg,
        );
        if enabled {
            self.hits.push((r, hit));
        }
    }

    fn paint(&mut self, c: &mut Canvas) {
        self.hits.clear();
        c.fill(Rect::new(0, 0, W, H), PAGE_BG | 0xff00_0000);
        // The side bar: the name, then the steps.
        c.vgradient(
            Rect::new(0, 0, SIDE, H),
            SIDE_BG | 0xff00_0000,
            0x232a36 | 0xff00_0000,
        );
        c.circle(46.0, 50.0, 18.0, ACCENT | 0xff00_0000);
        c.circle(46.0, 50.0, 9.0, SIDE_BG | 0xff00_0000);
        self.t(c, true, 22, 74, 58, "SegOS", 0xffffff);
        self.t(c, false, 12, 76, 76, "Installer", 0x9aa3ad);
        for (i, name) in STEPS.iter().enumerate() {
            let y = 122 + i as i32 * 44;
            let (dot, color) = if i == self.page {
                c.fill(Rect::new(0, y - 6, 4, 36), ACCENT | 0xff00_0000);
                c.fill(Rect::new(4, y - 6, SIDE - 4, 36), 0x2c3440 | 0xff00_0000);
                (ACCENT, 0xffffff)
            } else if i < self.page {
                (0x27ae60, 0xc8ccd2)
            } else {
                (0x4d5560, 0x7f8893)
            };
            c.circle(34.0, y as f32 + 12.0, 9.0, dot | 0xff00_0000);
            if i < self.page {
                c.line(
                    29.0,
                    y as f32 + 12.0,
                    33.0,
                    y as f32 + 16.0,
                    2.0,
                    0xffffffff,
                );
                c.line(33.0, y as f32 + 16.0, 39.0, y as f32 + 8.0, 2.0, 0xffffffff);
            } else {
                let n = format!("{}", i + 1);
                let w = self.font.width(&n, 11);
                self.t(c, false, 11, 34 - w / 2, y + 16, &n, 0xffffff);
            }
            self.t(c, i == self.page, 15, 56, y + 17, name, color);
        }
        self.t(
            c,
            false,
            11,
            22,
            H - 22,
            "SegOS 0.1 · from-scratch Rust kernel",
            0x7f8893,
        );

        let x = SIDE + 44;
        let width = W - x - 44;
        match self.page {
            0 => self.welcome(c, x, width),
            1 => self.disk_page(c, x, width),
            2 => self.account(c, x, width),
            3 => self.gaming_page(c, x, width),
            LOOK => self.look_page(c, x, width),
            SUMMARY => self.summary(c, x, width),
            INSTALLING => self.installing(c, x, width),
            _ => self.finished(c, x, width),
        }

        // Back and Next.
        let by = H - 62;
        if (1..INSTALLING).contains(&self.page) {
            self.button(
                c,
                Rect::new(W - 300, by, 120, 38),
                "Back",
                false,
                true,
                Hit::Back,
            );
        }
        let label = match self.page {
            SUMMARY => "Install now",
            INSTALLING => "Installing…",
            FINISHED if self.progress.lock().unwrap().error.is_some() => "Restart",
            FINISHED => "Restart now",
            _ => "Next",
        };
        let enabled = self.can_go_on();
        self.button(
            c,
            Rect::new(W - 164, by, 128, 38),
            label,
            true,
            enabled,
            Hit::Next,
        );
    }

    fn title(&mut self, c: &mut Canvas, x: i32, s: &str, sub: &str) {
        self.t(c, true, 26, x, 76, s, INK);
        self.t(c, false, 14, x, 102, sub, MUTED);
        c.fill(Rect::new(x, 120, W - x - 44, 1), 0xdde0e4 | 0xff00_0000);
    }

    fn welcome(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(
            c,
            x,
            "Welcome to SegOS",
            "Let's put SegOS on this computer.",
        );
        let mut y = 156;
        y = self.para(
            c,
            15,
            x,
            y,
            width,
            "SegOS is an operating system with its own kernel, written from scratch in Rust, that runs Linux programs unchanged.",
            INK,
        );
        y += 14;
        for (head, text) in [
            (
                "SegDesk",
                "a light desktop with a panel, launcher and terminal",
            ),
            (
                "Applications",
                "Firefox, LibreOffice and the Ubuntu userland",
            ),
            (
                "Gaming mode",
                "1000 Hz timer, real-time threads, futex_waitv for Proton",
            ),
            ("Your data", "ext4 root, GPT disk, UEFI boot"),
        ] {
            c.circle(x as f32 + 6.0, y as f32 - 5.0, 4.0, ACCENT | 0xff00_0000);
            let e = self.t(c, true, 14, x + 20, y, head, INK);
            self.t(c, false, 14, e + 8, y, text, MUTED);
            y += 30;
        }
        y += 10;
        self.para(
            c,
            13,
            x,
            y,
            width,
            "Installing takes a few minutes. The disk you choose next will be erased.",
            MUTED,
        );
    }

    fn disk_page(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(
            c,
            x,
            "Where should SegOS go?",
            "Choose a disk. All of it will be used for SegOS.",
        );
        if self.disks.is_empty() {
            self.para(
                c,
                15,
                x,
                160,
                width,
                "No disk was found to install on. Attach a disk of at least 4 GB and start the installer again.",
                DANGER,
            );
            return;
        }
        for i in 0..self.disks.len().min(4) {
            let d = self.disks[i].clone();
            let r = Rect::new(x, 146 + i as i32 * 84, width, 72);
            let sel = i == self.disk;
            c.round_rect(r, 8, if sel { ACCENT } else { 0xd5d9de } | 0xff00_0000);
            c.round_rect(
                r.grow(if sel { -2 } else { -1 }),
                7,
                if sel { 0xeaf5fc } else { 0xffffff } | 0xff00_0000,
            );
            // A drive.
            let ic = Rect::new(r.x + 18, r.y + 18, 44, 36);
            c.round_rect(ic, 5, 0x5b6573 | 0xff00_0000);
            c.fill(
                Rect::new(ic.x + 6, ic.y + 26, 32, 2),
                0x9aa3ad | 0xff00_0000,
            );
            c.circle(
                ic.x as f32 + 34.0,
                ic.y as f32 + 10.0,
                3.0,
                0x27ae60 | 0xff00_0000,
            );
            let kind = if d.name.starts_with("nvme") {
                "NVMe disk"
            } else if d.name.starts_with("vd") {
                "Virtual disk"
            } else {
                "SATA or USB disk"
            };
            self.t(
                c,
                true,
                16,
                r.x + 80,
                r.y + 31,
                &format!("{kind} — {}", size_text(d.bytes)),
                INK,
            );
            self.t(
                c,
                false,
                13,
                r.x + 80,
                r.y + 54,
                &format!("/dev/{}  ·  everything on it will be erased", d.name),
                MUTED,
            );
            self.hits.push((r, Hit::Disk(i)));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn field(
        &mut self,
        c: &mut Canvas,
        x: i32,
        y: i32,
        width: i32,
        i: usize,
        label: &str,
        hint: &str,
    ) {
        self.t(c, true, 14, x, y, label, INK);
        let r = Rect::new(x, y + 10, width, 38);
        let focus = i == self.field;
        c.round_rect(r, 6, if focus { ACCENT } else { 0xc8ccd2 } | 0xff00_0000);
        c.round_rect(r.grow(if focus { -2 } else { -1 }), 5, 0xffff_ffff);
        let mut text = self.fields[i].clone();
        if i >= PASSWORD {
            // As many dots as fit.
            let one = self.font.width("•", 15).max(1);
            let most = ((r.w - 30) / one) as usize;
            text = "•".repeat(text.chars().count().min(most));
        }
        let end = if text.is_empty() && !focus {
            self.t(c, false, 15, r.x + 12, r.y + 25, hint, 0xa0a6ad)
        } else {
            self.t(c, false, 15, r.x + 12, r.y + 25, &text, INK)
        };
        if focus {
            c.fill(Rect::new(end + 1, r.y + 9, 2, 20), ACCENT | 0xff00_0000);
        }
        self.hits.push((r, Hit::Field(i)));
    }

    fn account(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(
            c,
            x,
            "Your computer",
            "Who will use it, and what is it called?",
        );
        self.field(c, x, 160, width, 0, "Your name", "e.g. Ada Lovelace");
        self.field(c, x, 240, width, 1, "Computer name", "segos-pc");
        self.field(c, x, 320, width, 2, "User name", "ada");
        let half = (width - 16) / 2;
        self.field(
            c,
            x,
            400,
            half,
            PASSWORD,
            "Password",
            "6 characters or more",
        );
        self.field(
            c,
            x + half + 16,
            400,
            half,
            PASSWORD + 1,
            "The same again",
            "",
        );
        let note = match self.account_problem() {
            Some(p) if !self.fields[2].is_empty() => p,
            _ => {
                "Tab moves between the boxes. You log in with the user name and password; sudo asks for it too."
            }
        };
        self.para(c, 13, x, 478, width, note, MUTED);
    }

    fn gaming_page(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(c, x, "Gaming", "SegOS can tune itself for games.");
        let r = Rect::new(x, 150, width, 84);
        c.round_rect(r, 8, 0xd5d9de | 0xff00_0000);
        c.round_rect(r.grow(-1), 7, 0xffff_ffff);
        self.t(
            c,
            true,
            16,
            r.x + 18,
            r.y + 34,
            "Turn on gaming mode at start-up",
            INK,
        );
        self.t(
            c,
            false,
            13,
            r.x + 18,
            r.y + 58,
            "segos-gamemode on|off switches it later",
            MUTED,
        );
        // A switch.
        let sw = Rect::new(r.x + r.w - 76, r.y + 26, 56, 30);
        c.round_rect(
            sw,
            15,
            if self.gaming { ACCENT } else { 0xb8bec6 } | 0xff00_0000,
        );
        let kx = if self.gaming { sw.x + 41 } else { sw.x + 15 };
        c.circle(kx as f32, sw.y as f32 + 15.0, 12.0, 0xffff_ffff);
        self.hits.push((r, Hit::Toggle));
        let mut y = 272;
        for (head, text) in [
            (
                "1000 Hz timer",
                "sleeps, timers and frame pacing wake within 1 ms, not 10",
            ),
            (
                "Real-time threads",
                "SCHED_FIFO and SCHED_RR run first (with a 5% reserve)",
            ),
            (
                "Proton's fsync",
                "futex_waitv waits on many Windows events at once",
            ),
        ] {
            c.circle(x as f32 + 6.0, y as f32 - 5.0, 4.0, 0x27ae60 | 0xff00_0000);
            let e = self.t(c, true, 14, x + 20, y, head, INK);
            self.t(c, false, 14, e + 8, y, text, MUTED);
            y += 30;
        }
        self.para(
            c,
            13,
            x,
            y + 10,
            width,
            "Space turns the switch on or off. Gaming mode costs a little more power: the CPUs wake ten times as often.",
            MUTED,
        );
    }

    fn look_page(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(
            c,
            x,
            "Appearance",
            "Pick a look for the desktop. You can change it any time.",
        );
        // Theme cards: four to a row, a picture of the wallpaper with the
        // theme's panel and accent below it.
        let cols = 4;
        let gap = (width - cols * PREVIEW_W) / (cols - 1);
        for (i, t) in crate::theme::THEMES.iter().enumerate() {
            let (col, row) = (i as i32 % cols, i as i32 / cols);
            let card = Rect::new(
                x + col * (PREVIEW_W + gap),
                152 + row * (PREVIEW_H + 44),
                PREVIEW_W,
                PREVIEW_H,
            );
            let sel = i == self.theme;
            if sel {
                c.round_rect(card.grow(4), 6, ACCENT | 0xff00_0000);
            } else {
                c.fill(card.grow(1), 0xc8ccd2 | 0xff00_0000);
            }
            c.blit(
                &self.previews[i],
                PREVIEW_W,
                PREVIEW_H,
                PREVIEW_W,
                card.x,
                card.y,
                true,
            );
            // A small panel and a window, in the theme's colours.
            let bar = Rect::new(card.x, card.y + card.h - 10, card.w, 10);
            c.fill(bar, t.panel | 0xff00_0000);
            c.fill(
                Rect::new(bar.x + 3, bar.y + 2, 6, 6),
                t.accent | 0xff00_0000,
            );
            let win = Rect::new(card.x + 24, card.y + 12, 76, 44);
            c.fill(Rect::new(win.x + 3, win.y + 3, win.w, win.h), 0x5a00_0000);
            c.fill(win, t.content | 0xff00_0000);
            c.fill(Rect::new(win.x, win.y, win.w, 10), t.title.0 | 0xff00_0000);
            c.fill(
                Rect::new(win.x + win.w - 8, win.y + 3, 4, 4),
                t.close | 0xff00_0000,
            );
            let label = if t.pixel { "Pixel art" } else { t.name };
            self.t(
                c,
                sel,
                13,
                card.x,
                card.y + card.h + 20,
                label,
                if sel { INK } else { MUTED },
            );
            self.hits.push((card.grow(4), Hit::Theme(i)));
        }
        self.t(
            c,
            false,
            12,
            x,
            H - 82,
            "Arrow keys or a click choose; segos-theme NAME changes it later.",
            MUTED,
        );
    }

    fn summary(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(
            c,
            x,
            "Ready to install",
            "Check what will happen. Nothing has changed yet.",
        );
        let d = self.disks[self.disk].clone();
        let mut y = 160;
        let rows = [
            ("Disk", format!("/dev/{} ({})", d.name, size_text(d.bytes))),
            (
                "Partitions",
                "EFI system (64 MB), SegOS root (ext4, the rest)".into(),
            ),
            ("Computer name", self.fields[1].clone()),
            (
                "User",
                if self.fields[0].is_empty() {
                    self.fields[2].clone()
                } else {
                    format!("{} ({})", self.fields[0], self.fields[2])
                },
            ),
            (
                "Gaming mode",
                if self.gaming { "on at start-up" } else { "off" }.into(),
            ),
            ("Appearance", crate::theme::THEMES[self.theme].name.into()),
        ];
        for (k, v) in rows {
            self.t(c, false, 14, x, y, k, MUTED);
            self.t(c, true, 14, x + 150, y, &v, INK);
            y += 34;
        }
        let r = Rect::new(x, y + 6, width, 56);
        c.round_rect(r, 8, 0xf6d5d9 | 0xff00_0000);
        c.fill(Rect::new(r.x, r.y, 4, r.h), DANGER | 0xff00_0000);
        self.t(
            c,
            true,
            14,
            r.x + 18,
            r.y + 24,
            &format!("Everything on /dev/{} will be erased.", d.name),
            DANGER,
        );
        self.t(
            c,
            false,
            13,
            r.x + 18,
            r.y + 44,
            "Press Install now to start, or Back to change something.",
            INK,
        );
    }

    fn installing(&mut self, c: &mut Canvas, x: i32, width: i32) {
        self.title(
            c,
            x,
            "Installing SegOS",
            "This takes a few minutes. Please keep the computer on.",
        );
        let (f, step, err) = {
            let p = self.progress.lock().unwrap();
            (p.fraction, p.step.clone(), p.error.clone())
        };
        let bar = Rect::new(x, 200, width, 14);
        c.round_rect(bar, 7, 0xdde0e4 | 0xff00_0000);
        let fill = ((width as f32) * f.clamp(0.0, 1.0)) as i32;
        if fill > 0 {
            c.round_rect(Rect::new(x, 200, fill.max(14), 14), 7, ACCENT | 0xff00_0000);
        }
        self.t(c, true, 15, x, 186, &format!("{:.0}%", f * 100.0), INK);
        self.t(c, false, 14, x, 244, &step, MUTED);
        if let Some(e) = err {
            self.para(
                c,
                14,
                x,
                290,
                width,
                &format!("The installation failed: {e}"),
                DANGER,
            );
        } else {
            let mut y = 300;
            for (head, text) in [
                (
                    "While you wait",
                    "SegOS's kernel is about 48 000 lines of Rust, written from scratch.",
                ),
                (
                    "",
                    "It speaks the Linux system call interface, so Ubuntu's programs run as they are.",
                ),
            ] {
                if !head.is_empty() {
                    self.t(c, true, 14, x, y, head, INK);
                    y += 24;
                }
                y = self.para(c, 14, x, y, width, text, MUTED);
            }
        }
    }

    fn finished(&mut self, c: &mut Canvas, x: i32, width: i32) {
        let err = self.progress.lock().unwrap().error.clone();
        if let Some(e) = err {
            self.title(c, x, "Installation failed", "SegOS was not installed.");
            self.para(c, 14, x, 160, width, &e, DANGER);
            return;
        }
        self.title(c, x, "All done", "SegOS is installed on this computer.");
        c.circle(x as f32 + 40.0, 210.0, 34.0, 0x27ae60 | 0xff00_0000);
        c.line(
            x as f32 + 24.0,
            210.0,
            x as f32 + 36.0,
            222.0,
            5.0,
            0xffffffff,
        );
        c.line(
            x as f32 + 36.0,
            222.0,
            x as f32 + 58.0,
            198.0,
            5.0,
            0xffffffff,
        );
        let host = self.fields[1].clone();
        self.para(
            c,
            15,
            x + 96,
            200,
            width - 96,
            &format!("Remove the installation disc, then restart: {host} asks for your password and starts the desktop."),
            INK,
        );
    }
}
