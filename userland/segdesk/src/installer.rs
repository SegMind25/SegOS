//! seginstall: puts SegOS on a computer's disk, from the live disc.
//!
//! A Wayland client in the desktop, laid out like other systems'
//! installers: steps down the left, a page on the right, Back and Next at
//! the bottom. Welcome, the disk, who uses the computer, gaming mode, a
//! summary, then the work with a progress bar, and a restart.
//!
//! SegOS goes on a whole disk, or into the free space of one that has
//! other systems: those keep their partitions, and the computer asks at
//! each start which system to start (segboot's menu).
//!
//! The work (`install`): the live disc's two partitions (an EFI system
//! partition and the root) are copied to where they will be, and entered
//! in the disk's partition table (see disk.rs) once they are there. The
//! ext4 is grown to fill its partition; then the new root is mounted and
//! set up (computer name, user, desktop at start, gaming mode, no
//! installer), and the firmware told to start it.
//!
//!     seginstall                     the installer, in the desktop
//!     seginstall --list              where it could install: a disk
//!                                    (/dev/sda), the free space of one
//!                                    (/dev/sda:free)
//!     seginstall --auto WHERE [NAME] install without asking: a user "user"
//!                                    with the password in the
//!                                    environment's SEGINSTALL_PASSWORD

use crate::buffers::Buffers;
use crate::disk::{self, ALIGN, Contents, SECTOR, Table};
use crate::font::Font;
use crate::gfx::{Canvas, Rect};
use crate::live::{self, Live};
use crate::segterm::{Wl, key_char};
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
const SANS: &str = "DejaVuSans";
const SANS_BOLD: &str = "DejaVuSans-Bold";

const STEPS: [&str; 9] = [
    "Welcome",
    "Hardware",
    "Disk",
    "Your computer",
    "Gaming",
    "Appearance",
    "Summary",
    "Installing",
    "Finished",
];

/// The pages, by their place in STEPS.
const HARDWARE: usize = 1;
const DISK: usize = 2;
const ACCOUNT: usize = 3;
const GAMING: usize = 4;
const LOOK: usize = 5;
const SUMMARY: usize = 6;
const INSTALLING: usize = 7;
const FINISHED: usize = 8;
/// How much of the Hardware page's list fits.
const PARTS_SHOWN: usize = 7;
/// The password's place in the account page's boxes; its repetition
/// follows.
const CITY: usize = 2;
const USER: usize = 3;
const PASSWORD: usize = 4;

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

/// Free space must have room for this much more than the system itself.
const SPARE: u64 = 1 << 30;

// ---------------------------------------------------------------- disks

#[derive(Clone)]
pub struct Disk {
    pub name: String,
    pub bytes: u64,
    pub contents: Contents,
}

/// Somewhere SegOS can go.
#[derive(Clone)]
pub struct Place {
    pub disk: Disk,
    /// The free space to use, its first and last sector; None: all of the
    /// disk.
    pub free: Option<(u64, u64)>,
}

impl Place {
    fn name(&self) -> String {
        let more = if self.free.is_some() { ":free" } else { "" };
        format!("/dev/{}{more}", self.disk.name)
    }

    fn bytes(&self) -> u64 {
        self.free
            .map_or(self.disk.bytes, |(a, b)| (b + 1 - a) * SECTOR)
    }

    /// What would be lost.
    fn erases(&self) -> Option<String> {
        match self.free {
            Some(_) => None,
            None => self.disk.contents.text(),
        }
    }
}

/// The disk the running system came from (the live disc), from the root
/// mount's device: `sr0p2` -> `sr0`, `sda2` -> `sda`.
fn source_disk() -> Option<String> {
    if let Some(live) = Live::find() {
        return Some(live.disk);
    }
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
fn disks() -> Vec<Disk> {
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
        let looked = File::open(format!("/dev/{name}")).and_then(|mut f| {
            let sectors = disk::sectors(&f)?;
            Ok((sectors * SECTOR, Contents::of(&mut f, sectors)?))
        });
        match looked {
            Ok((bytes, contents)) => v.push(Disk {
                name: name.into(),
                bytes,
                contents,
            }),
            // An empty card reader, or a disk that is broken.
            Err(e) => eprintln!("seginstall: /dev/{name}: {e}"),
        }
    }
    v
}

/// The live disc, and its two partitions' (first, last) sectors.
fn source() -> io::Result<(File, [(u64, u64); 2])> {
    let name = source_disk().ok_or(io::Error::other("cannot tell which disk is the live disc"))?;
    let mut f = File::open(format!("/dev/{name}"))?;
    let sectors = disk::sectors(&f)?;
    let parts = live_partitions(&mut f, sectors)?;
    Ok((f, parts))
}

/// Sectors the boot partition and the root take on a disk, at least.
fn sizes() -> io::Result<[u64; 2]> {
    let sizes = match Live::find() {
        Some(live) => [live::BOOT_BYTES, live.root_bytes()].map(|b| b / SECTOR),
        None => source()?.1.map(|(a, b)| b + 1 - a),
    };
    Ok(sizes.map(|s| s.next_multiple_of(ALIGN)))
}

/// Where SegOS can go: free space first, which costs nobody anything.
fn places() -> Vec<Place> {
    let system = sizes().map_or(0, |s| s.iter().sum::<u64>() * SECTOR);
    let (mut free, mut whole) = (Vec::new(), Vec::new());
    for disk in disks() {
        if let Contents::Table(t) = &disk.contents
            && let Some(gap) = t.free()
        {
            let place = Place {
                disk: disk.clone(),
                free: Some(gap),
            };
            if place.bytes() >= system + SPARE {
                free.push(place);
            }
        }
        if disk.bytes > system {
            whole.push(Place { disk, free: None });
        }
    }
    free.extend(whole);
    free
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

/// (first LBA, last LBA) of the live disc's two partitions.
fn live_partitions(disk: &mut File, sectors: u64) -> io::Result<[(u64, u64); 2]> {
    // A disc's table is for the disc; on a larger USB stick its second
    // copy is not at the end, so only the first is looked at.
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
    let parts = [entry(0), entry(1)];
    if parts.iter().any(|&(a, b)| a == 0 || b < a || b >= sectors) {
        return Err(io::Error::other("the live disc's partitions are damaged"));
    }
    Ok(parts)
}

// -------------------------------------------------------------- install

#[derive(Clone)]
pub struct Choices {
    pub place: Place,
    pub full_name: String,
    pub user: String,
    pub password: String,
    pub hostname: String,
    /// The time zone, if a place was named.
    pub zone: Option<String>,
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
    /// The firmware starts SegOS by itself from now on.
    pub starts: bool,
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
    let live = Live::find();
    let [esp_sectors, root_sectors] = sizes()?;

    report(p, 0.01, "Looking at the disk");
    let path = format!("/dev/{}", ch.place.disk.name);
    let mut dst = OpenOptions::new().read(true).write(true).open(&path)?;
    let sectors = disk::sectors(&dst)?;
    // The table as it is now, which is as it was when the choice was made.
    let mut gone = Vec::new();
    let (mut table, first, last) = match ch.place.free {
        Some((first, last)) => {
            let t = Table::read(&mut dst, sectors)?;
            if t.free() != Some((first, last)) {
                return Err(io::Error::other(format!(
                    "{path} has changed: start the installer again"
                )));
            }
            (t, first, last)
        }
        None => {
            if let Ok(t) = Table::read(&mut dst, sectors) {
                gone.extend(t.partitions().iter().map(|(_, p)| p.guid));
            }
            let t = Table::new(sectors)?;
            let (first, last) = t.free().ok_or(io::Error::other("no room on the disk"))?;
            (t, first, last)
        }
    };
    let root_first = first + esp_sectors;
    if last < root_first + root_sectors {
        return Err(io::Error::other(format!(
            "{} is too small: SegOS needs {} MB",
            ch.place.name(),
            ((esp_sectors + root_sectors) * SECTOR) >> 20
        )));
    }
    if live.is_none() {
        copy_partitions(&mut dst, [first, root_first], p)?;
    }
    // (SegOS's own kernel's edition has copied everything by now.)
    let far = if live.is_none() { 0.93 } else { 0.02 };
    report(p, far, "Writing the partition table");
    if ch.place.free.is_none() {
        disk::write_protective_mbr(&mut dst, sectors)?;
    }
    let new = [
        disk::New {
            ty: disk::ESP_TYPE,
            first,
            last: first + esp_sectors - 1,
            name: "SegOS boot",
        },
        disk::New {
            ty: disk::LINUX_FS_TYPE,
            first: root_first,
            last,
            name: "SegOS",
        },
    ];
    let [(boot_n, boot), (root_n, root)] = table.add(&mut dst, &new)?[..] else {
        return Err(io::Error::other("no partitions"));
    };
    sys::ioctl_int(dst.as_raw_fd(), BLKRRPART, 0)?;
    drop(dst);

    let sep = if path.ends_with(|c: char| c.is_ascii_digit()) {
        "p"
    } else {
        ""
    };
    let part = |n: usize| format!("{path}{sep}{n}");
    match &live {
        None => {
            grow(&part(root_n), p)?;
            at_mount(&part(root_n), "ext4", |t| configure(t, ch))?;
            // segboot asks which system to start if it finds this file (and
            // another system).
            at_mount(&part(boot_n), "vfat", |t| {
                std::fs::write(
                    format!("{t}/boot/menu"),
                    "segboot asks which system to start\n",
                )
            })?;
        }
        Some(live) => {
            report(p, 0.03, "Making the file systems");
            live::run("mkfs.fat", &["-F", "32", "-n", "SEGOS", &part(boot_n)])?;
            live::run(
                "mke2fs",
                &["-qF", "-t", "ext4", "-L", "SegOS", &part(root_n)],
            )?;
            at_mount(&part(root_n), "ext4", |t| {
                // The boot partition first: some of the files are for it.
                let at = format!("{t}/boot");
                std::fs::create_dir_all(&at)?;
                mount_at(&part(boot_n), &at, "vfat", |_| {
                    live.copy(t, |done| {
                        report(p, 0.05 + 0.88 * done, "Copying the system");
                    })?;
                    report(p, 0.94, "Setting up the new system");
                    live::configure(t, &boot.guid, &root.guid)
                })?;
                configure(t, ch)?;
                report(p, 0.97, "Making the keys that packages are checked with");
                // Its first start does that if it cannot be done here.
                if let Err(e) = live::keyring(t) {
                    eprintln!("seginstall: pacman's keys: {e}");
                }
                Ok(())
            })?;
        }
    }
    // Not being able to is no failure: the user picks the disk in the
    // firmware's own menu.
    match live::with_variables(|| disk::start_first(boot_n, &boot, &gone)) {
        Ok(()) => p.lock().unwrap().starts = true,
        Err(e) => eprintln!("seginstall: the firmware's list of systems: {e}"),
    }
    report(p, 1.0, "SegOS is installed");
    p.lock().unwrap().done = true;
    Ok(())
}

/// Copies the live disc's two partitions to where they start on `dst`.
fn copy_partitions(dst: &mut File, to: [u64; 2], p: &Shared) -> io::Result<()> {
    let (mut src, parts) = source()?;
    let what = [
        ((0.02, 0.06), "Copying the boot files"),
        ((0.06, 0.92), "Copying the system"),
    ];
    for (((first, last), to), (part, what)) in parts.into_iter().zip(to).zip(what) {
        let len = (last + 1 - first) * SECTOR;
        copy(
            &mut src,
            first * SECTOR,
            dst,
            to * SECTOR,
            len,
            p,
            part,
            what,
        )?;
    }
    dst.sync_all()
}

/// Mounts `part`, runs `work` on where it is, and unmounts it.
fn at_mount(part: &str, ty: &str, work: impl FnOnce(&str) -> io::Result<()>) -> io::Result<()> {
    mount_at(part, "/tmp/seginstall-target", ty, work)
}

fn mount_at(
    part: &str,
    target: &str,
    ty: &str,
    work: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<()> {
    std::fs::create_dir_all(target)?;
    let r = unsafe {
        mount(
            c(part).as_ptr(),
            c(target).as_ptr(),
            c(ty).as_ptr(),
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
    let done = work(target);
    unsafe {
        sync();
        umount2(c(target).as_ptr(), 0);
        sync();
    }
    done
}

/// Grows the copied root file system (the size of the disc's) to fill its
/// partition, with e2fsprogs' resize2fs, before it is first mounted. A
/// disc without that program installs a system of the disc's size.
fn grow(part: &str, p: &Shared) -> io::Result<()> {
    const RESIZE2FS: &str = "/usr/sbin/resize2fs";
    if std::path::Path::new(RESIZE2FS).exists() {
        report(p, 0.94, "Using all of the space");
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
    if let Some(z) = &ch.zone {
        crate::zones::install(t, z)?;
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
    frame: u32,
    sync: u32,
    frames: u32,
}

/// A button or other clickable thing on the page drawn last.
#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Back,
    Next,
    Place(usize),
    Confirm,
    Field(usize),
    Toggle,
    Theme(usize),
}

struct App {
    wl: Wl,
    ids: Ids,
    font: Font,
    bold: Font,
    bufs: Buffers,
    configured: bool,
    dirty: bool,
    done: bool,
    mods: u32,
    pointer: (i32, i32),
    hits: Vec<(Rect, Hit)>,

    page: usize,
    /// What the computer has, for the Hardware page.
    parts: Vec<crate::hardware::Item>,
    /// The first of them that is shown.
    first: usize,
    places: Vec<Place>,
    place: usize,
    /// Yes to losing what is on the disk.
    confirmed: bool,
    /// Your name, computer name, city, user name, password, and that again.
    fields: [String; 6],
    /// Where the city may be.
    zones: Vec<crate::zones::Place>,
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
        for p in places() {
            let erases = p.erases().map(|e| format!("\terases: {e}"));
            println!(
                "{}\t{}{}",
                p.name(),
                size_text(p.bytes()),
                erases.unwrap_or_default()
            );
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--auto") {
        let name = args.get(i + 1);
        let Some(place) = name.and_then(|n| places().into_iter().find(|p| p.name() == *n)) else {
            eprintln!("seginstall: no such place (see seginstall --list)");
            std::process::exit(1);
        };
        let password = std::env::var("SEGINSTALL_PASSWORD").unwrap_or_default();
        if password.is_empty() {
            eprintln!("seginstall: --auto needs the user's password in SEGINSTALL_PASSWORD");
            std::process::exit(1);
        }
        let ch = Choices {
            password,
            place,
            full_name: "SegOS User".into(),
            user: "user".into(),
            hostname: args.get(i + 2).cloned().unwrap_or("segos-pc".into()),
            zone: None,
            gaming: true,
            theme: crate::theme::THEMES[0].id,
        };
        let p = Shared::default();
        match install(&ch, &p) {
            Ok(()) => {
                let starts = p.lock().unwrap().starts;
                println!("SEGINSTALL-OK{}", if starts { " STARTS" } else { "" });
            }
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
    let font = Font::named(SANS).ok_or(io::Error::other("no font"))?;
    let bold = Font::named(SANS_BOLD).unwrap_or_else(|| Font::named(SANS).unwrap());
    let mut app = App {
        wl: Wl::connect()?,
        ids: Ids::default(),
        font,
        bold,
        bufs: Buffers::default(),
        configured: false,
        dirty: true,
        done: false,
        mods: 0,
        pointer: (-1, -1),
        hits: Vec::new(),
        page: 0,
        parts: Vec::new(),
        first: 0,
        places: places(),
        place: 0,
        confirmed: false,
        fields: [
            String::new(),
            "segos-pc".into(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ],
        zones: crate::zones::all(),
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
        if self.ids.frames != 0 {
            let frame = wl.id();
            let new = Event::new(self.ids.frames, 1);
            wl.send(new.u32(frame).u32(self.ids.toplevel));
            wl.send(Event::new(frame, 1).u32(2));
        }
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
                "zxdg_decoration_manager_v1" => self.ids.frames = self.bind(name, &iface, 1),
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
                        crate::layout::from_keymap(self.wl.fds.remove(0));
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
                4 => {
                    let (_time, axis, by) = (a.u32(), a.u32(), a.i32());
                    if axis == 0 && self.page == HARDWARE {
                        self.scroll(by.signum());
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        } else if op == 0 {
            self.bufs.released(obj);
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
            Hit::Place(i) => self.choose(i),
            Hit::Confirm => self.confirmed = !self.confirmed,
            Hit::Field(i) => self.field = i,
            Hit::Toggle => self.gaming = !self.gaming,
            Hit::Theme(i) => self.theme = i,
        }
        self.dirty = true;
    }

    fn can_go_on(&self) -> bool {
        match self.page {
            DISK => !self.places.is_empty(),
            SUMMARY => self.confirmed || self.places[self.place].erases().is_none(),
            ACCOUNT => self.account_problem().is_none(),
            INSTALLING => false,
            _ => true,
        }
    }

    /// The time zone of the city that was typed.
    fn zone(&self) -> Option<String> {
        let hits = crate::zones::find(&self.zones, &self.fields[CITY]);
        hits.first().map(|p| p.zone.clone())
    }

    /// What keeps the account page from being complete.
    fn account_problem(&self) -> Option<&'static str> {
        let [_, host, city, user, password, again] = &self.fields;
        if host.is_empty() || host.starts_with('-') {
            Some("The computer needs a name that starts with a letter or digit.")
        } else if !city.trim().is_empty() && !self.zones.is_empty() && self.zone().is_none() {
            Some("SegOS does not know that city: try a bigger one, or the country.")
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

    fn choose(&mut self, i: usize) {
        if i != self.place && i < self.places.len() {
            self.place = i;
            self.confirmed = false;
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
            0 => {
                // (Now: USB devices take a moment after the start.)
                self.parts = crate::hardware::everything(false);
                self.first = 0;
                self.page += 1;
            }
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
            place: self.places[self.place].clone(),
            full_name: self.fields[0].clone(),
            user: self.fields[USER].clone(),
            password: self.fields[PASSWORD].clone(),
            hostname: self.fields[1].clone(),
            zone: self.zone(),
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
            HARDWARE => match key {
                UP => self.scroll(-1),
                DOWN => self.scroll(1),
                _ => {}
            },
            DISK => match key {
                UP => self.choose(self.place.saturating_sub(1)),
                DOWN => self.choose(self.place + 1),
                _ => {}
            },
            ACCOUNT => match key {
                TAB | DOWN => self.field = (self.field + 1) % self.fields.len(),
                UP => self.field = (self.field + self.fields.len() - 1) % self.fields.len(),
                BACKSPACE => {
                    self.fields[self.field].pop();
                    if self.field == USER {
                        self.user_edited = true;
                    }
                    self.derive_user();
                }
                _ => {
                    if let Some(ch) = key_char(key, self.mods) {
                        let ok = match self.field {
                            0 | CITY | PASSWORD.. => true,
                            _ => ch.is_ascii_alphanumeric() || ch == '-',
                        };
                        let most = if self.field >= PASSWORD { 128 } else { 32 };
                        if ok && self.fields[self.field].len() < most {
                            let ch = if matches!(self.field, 0 | CITY | PASSWORD..) {
                                ch
                            } else {
                                ch.to_ascii_lowercase()
                            };
                            self.fields[self.field].push(ch);
                            if self.field == USER {
                                self.user_edited = true;
                            }
                            self.derive_user();
                        }
                    }
                }
            },
            GAMING if key == SPACE => self.gaming = !self.gaming,
            SUMMARY if key == SPACE => self.confirmed = !self.confirmed,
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
            self.fields[USER] = self.fields[0]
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
            if self.dirty && self.configured && self.ids.frame == 0 {
                self.draw()?;
            }
        }
        Ok(())
    }

    fn draw(&mut self) -> io::Result<()> {
        let mut bufs = std::mem::take(&mut self.bufs);
        let buffer = match bufs.take(&mut self.wl, self.ids.shm, W, H) {
            Ok(Some(b)) => {
                self.paint(&mut Canvas::new(W, H, b.px()));
                Some(b.id)
            }
            Ok(None) => None, // it draws when one comes back
            Err(e) => return Err(e),
        };
        self.bufs = bufs;
        let Some(buffer) = buffer else {
            return Ok(());
        };
        let s = self.ids.surface;
        self.ids.frame = self.wl.id();
        let frame = self.ids.frame;
        self.wl.send(Event::new(s, 1).u32(buffer).i32(0).i32(0));
        self.wl.send(Event::new(s, 2).i32(0).i32(0).i32(W).i32(H));
        self.wl.send(Event::new(s, 3).u32(frame));
        self.wl.send(Event::new(s, 6));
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
            let y = 122 + i as i32 * 42;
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
            if crate::gamemode::own_kernel() {
                "SegOS 0.1 · from-scratch Rust kernel"
            } else {
                "SegOS \u{b7} built on Artix Linux"
            },
            0x7f8893,
        );

        let x = SIDE + 44;
        let width = W - x - 44;
        match self.page {
            0 => self.welcome(c, x, width),
            HARDWARE => self.hardware_page(c, x, width),
            DISK => self.disk_page(c, x, width),
            ACCOUNT => self.account(c, x, width),
            GAMING => self.gaming_page(c, x, width),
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
            match !crate::gamemode::own_kernel() {
                true => "SegOS is a light Linux system, built on Artix Linux, with KDE Plasma made light by programs in Rust.",
                false => "SegOS is an operating system with its own kernel, written from scratch in Rust, that runs Linux programs unchanged.",
            },
            INK,
        );
        y += 14;
        for (head, text) in [
            match !crate::gamemode::own_kernel() {
                true => (
                    "KDE Plasma",
                    "the desktop, with everything a computer needs",
                ),
                false => (
                    "SegDesk",
                    "a light desktop with a panel, launcher and terminal",
                ),
            },
            (
                "Applications",
                if crate::gamemode::own_kernel() {
                    "Firefox, LibreOffice and the Ubuntu userland"
                } else {
                    "Firefox, Steam, and all that Artix Linux has"
                },
            ),
            (
                "Gaming mode",
                if crate::gamemode::own_kernel() {
                    "1000 Hz timer, real-time threads, futex_waitv for Proton"
                } else {
                    "processors at full speed, more room in memory"
                },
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
            "Installing takes a few minutes. Nothing changes before you press Install now at the end.",
            MUTED,
        );
    }

    /// `s`, cut to `width` where it is longer.
    fn fit(&mut self, s: &str, px: u16, width: i32) -> String {
        let mut s = s.to_string();
        if self.font.width(&s, px) <= width {
            return s;
        }
        while !s.is_empty() && self.font.width(&format!("{s}\u{2026}"), px) > width {
            s.pop();
        }
        format!("{}\u{2026}", s.trim_end())
    }

    /// Moves the list on the Hardware page.
    fn scroll(&mut self, by: i32) {
        let last = self.parts.len().saturating_sub(PARTS_SHOWN);
        self.first = self.first.saturating_add_signed(by as isize).min(last);
    }

    /// What is in this computer and what of it works: before anything is
    /// written to its disk.
    fn hardware_page(&mut self, c: &mut Canvas, x: i32, width: i32) {
        const ROW: i32 = 42;
        self.title(
            c,
            x,
            "This computer",
            "What SegOS found. Its drivers are built in: there are none to add.",
        );
        let (mut y, count) = (134, self.parts.len());
        let shown: Vec<_> = self
            .parts
            .iter()
            .skip(self.first)
            .take(PARTS_SHOWN)
            .cloned()
            .collect();
        for i in &shown {
            let dot = if i.works { 0x27ae60 } else { 0xf0a030 };
            c.circle(x as f32 + 6.0, y as f32 + 14.0, 5.0, dot | 0xff00_0000);
            let name = self.fit(&i.name, 14, width - 146);
            self.t(c, true, 13, x + 22, y + 19, i.kind, MUTED);
            self.t(c, false, 14, x + 130, y + 14, &name, INK);
            let state = match i.detail.as_str() {
                "" => i.state.clone(),
                d => format!("{} \u{b7} {d}", i.state),
            };
            self.t(c, false, 12, x + 130, y + 31, &state, MUTED);
            y += ROW;
        }
        if count > PARTS_SHOWN {
            // Where in the list this is.
            let (h, n) = (ROW * PARTS_SHOWN as i32, count as i32);
            let r = Rect::new(x + width - 6, 134, 6, h);
            c.round_rect(r, 3, 0xdde0e4 | 0xff00_0000);
            let (at, len) = (h * self.first as i32 / n, h * PARTS_SHOWN as i32 / n);
            let r = Rect::new(r.x, r.y + at, 6, len);
            c.round_rect(r, 3, 0x9aa3ad | 0xff00_0000);
        }
        let more = if count > PARTS_SHOWN {
            "Scroll or press the down arrow for more. "
        } else {
            ""
        };
        let note = "Orange: SegOS has no driver for it yet, and installing does not change that.";
        self.para(c, 12, x, 476, width, &format!("{more}{note}"), MUTED);
    }

    fn disk_page(&mut self, c: &mut Canvas, x: i32, width: i32) {
        const SHOWN: usize = 4;
        self.title(
            c,
            x,
            "Where should SegOS go?",
            "Next to what is on a disk, or on all of it.",
        );
        if self.places.is_empty() {
            let y = self.para(
                c,
                15,
                x,
                160,
                width,
                "No disk with enough room was found. SegOS needs one of at least 4 GB.",
                DANGER,
            );
            self.para(
                c,
                14,
                x,
                y + 10,
                width,
                "If this computer has a disk, its storage may be set to RAID, Intel RST or VMD, which SegOS does not know yet; it needs AHCI or NVMe. Do not change that setting on a computer with Windows without reading up on it first: Windows may not start afterwards.",
                MUTED,
            );
            return;
        }
        let from = (self.place + 1).saturating_sub(SHOWN);
        for (row, i) in (from..self.places.len()).take(SHOWN).enumerate() {
            let p = self.places[i].clone();
            let d = &p.disk;
            let r = Rect::new(x, 146 + row as i32 * 84, width, 72);
            let sel = i == self.place;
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
            let size = size_text(p.bytes());
            let (head, text, color) = match (p.free, d.contents.text()) {
                (Some(_), what) => (
                    format!("Free space on the {kind} — {size}"),
                    format!("{}  ·  keeps {}", d.name, what.unwrap_or_default()),
                    0x1e8449,
                ),
                (None, None) => (
                    format!("{kind} — {size}"),
                    format!("{}  ·  empty", d.name),
                    MUTED,
                ),
                (None, Some(what)) => (
                    format!("All of the {kind} — {size}"),
                    format!("{}  ·  erases {what}", d.name),
                    DANGER,
                ),
            };
            self.t(c, true, 16, r.x + 80, r.y + 31, &head, INK);
            self.t(c, false, 13, r.x + 80, r.y + 54, &text, color);
            self.hits.push((r, Hit::Place(i)));
        }
        // How to have both, where that is not on offer.
        let shown = self.places.len().min(SHOWN) as i32;
        let none_free = self.places.iter().all(|p| p.free.is_none());
        if none_free && shown < 4 && self.places.iter().any(|p| p.erases().is_some()) {
            let y = self.para(
                c,
                13,
                x,
                146 + shown * 84 + 18,
                width,
                "To keep Windows and have SegOS too, make free space first: in Windows, open Disk Management, right-click C:, choose Shrink Volume and give it 20000 MB or more. Leave that space empty and start this installer again.",
                MUTED,
            );
            self.para(
                c,
                13,
                x,
                y + 8,
                width,
                "Next to Linux it is the same, with a program such as GParted.",
                MUTED,
            );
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
        let half = (width - 16) / 2;
        self.field(c, x, 240, half, 1, "Computer name", "segos-pc");
        let label = match self.zone() {
            Some(z) => {
                let day = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs()) as i64 / 60;
                let at = (day + crate::zones::offset(&z)).rem_euclid(1440);
                format!("{z}, {:02}:{:02}", at / 60, at % 60)
            }
            None => "Nearest big city".into(),
        };
        let label = self.fit(&label, 14, half);
        self.field(c, x + half + 16, 240, half, CITY, &label, "for the clock");
        self.field(c, x, 320, width, USER, "User name", "ada");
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
            Some(p) if !self.fields[USER].is_empty() => p,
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
        let own = [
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
        ];
        let linux = [
            (
                "Full speed",
                "the processors do not slow down between frames",
            ),
            ("Room for games", "8 GB of swap, large maps"),
            ("GameMode", "games that ask for Feral's GameMode get it"),
        ];
        let on_own = crate::gamemode::own_kernel();
        for (head, text) in if on_own { own } else { linux } {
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
            "Space turns the switch on or off. Gaming mode costs a little more power.",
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
        let p = self.places[self.place].clone();
        let mut y = 160;
        let rows = [
            (
                "Disk",
                match p.free {
                    Some(_) => format!("free space on {}", p.disk.name),
                    None => format!("all of {}", p.disk.name),
                },
            ),
            (
                "Partitions",
                format!(
                    "a small one to start from, SegOS ({})",
                    size_text(p.bytes())
                ),
            ),
            ("Computer name", self.fields[1].clone()),
            (
                "User",
                if self.fields[0].is_empty() {
                    self.fields[USER].clone()
                } else {
                    format!("{} ({})", self.fields[0], self.fields[USER])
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
        let Some(lost) = p.erases() else {
            c.round_rect(r, 8, 0xd5f0df | 0xff00_0000);
            c.fill(Rect::new(r.x, r.y, 4, r.h), 0x27ae60 | 0xff00_0000);
            let head = match p.free {
                Some(_) => "What is on the disk stays as it is.",
                None => "The disk is empty: nothing is lost.",
            };
            self.t(c, true, 14, r.x + 18, r.y + 24, head, 0x1e8449);
            self.t(
                c,
                false,
                13,
                r.x + 18,
                r.y + 44,
                "Press Install now to start, or Back to change something.",
                INK,
            );
            return;
        };
        c.round_rect(r, 8, 0xf6d5d9 | 0xff00_0000);
        c.fill(Rect::new(r.x, r.y, 4, r.h), DANGER | 0xff00_0000);
        // The box to tick first.
        let tick = Rect::new(r.x + 18, r.y + 18, 20, 20);
        c.round_rect(tick, 4, DANGER | 0xff00_0000);
        if self.confirmed {
            let (tx, ty) = (tick.x as f32, tick.y as f32);
            c.line(tx + 4.0, ty + 10.0, tx + 9.0, ty + 15.0, 2.5, 0xffff_ffff);
            c.line(tx + 9.0, ty + 15.0, tx + 16.0, ty + 5.0, 2.5, 0xffff_ffff);
        } else {
            c.round_rect(tick.grow(-2), 3, 0xffff_ffff);
        }
        self.t(
            c,
            true,
            14,
            r.x + 52,
            r.y + 24,
            &format!("Yes, erase everything on {} for good.", p.disk.name),
            DANGER,
        );
        self.t(
            c,
            false,
            13,
            r.x + 52,
            r.y + 44,
            &format!("On it now: {lost}. Click here or press Space."),
            INK,
        );
        self.hits.push((r, Hit::Confirm));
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
        if !self.progress.lock().unwrap().starts {
            self.para(
                c,
                14,
                x,
                310,
                width,
                "This computer's firmware did not let SegOS put itself first. If something else starts, open the computer's boot menu (often F12, F11, F9 or Esc right after switching on) and choose the disk SegOS is on.",
                MUTED,
            );
        } else if self.places[self.place].free.is_some() {
            self.para(
                c,
                14,
                x,
                310,
                width,
                "With another system on this computer, each start asks which one you want. SegOS starts by itself after 5 seconds.",
                MUTED,
            );
        }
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
