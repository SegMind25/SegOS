//! `/init`: the first program Linux runs.
//!
//! The kernel's command line says where the system is:
//!
//! - `segos.root=GUID`: an installed one, on the partition with this GUID
//!   (its file system in `segos.fs`, ext4 if not said);
//! - `segos.live=GUID`: a live one, a squashfs in the partition with this
//!   GUID on a USB stick or a DVD. What is written goes to memory.

use crate::modules::Modules;
use crate::sys::{self, MOVE, NODEV, NOEXEC, NOSUID, RDONLY};
use crate::{cpio, gpt, ventoy};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const LISTS: &str = "/modules";
const ROOT: &str = "/root";
/// How long a disk may take to come (USB sticks and disks that spin up).
const PATIENCE: Duration = Duration::from_secs(90);

pub fn main() -> ! {
    let e = match run() {
        Ok(never) => match never {},
        Err(e) => e,
    };
    say(&format!("cannot start SegOS: {e}"));
    say("Turn the computer off with its power button, and try again.");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// On the screen, and in the kernel's log.
fn say(text: &str) {
    println!("segos: {text}");
    if let Ok(mut f) = File::options().write(true).open("/dev/kmsg") {
        let _ = writeln!(f, "segos: {text}");
    }
}

fn run() -> Result<std::convert::Infallible, String> {
    for (kind, at, flags) in [
        ("proc", "/proc", NOSUID | NODEV | NOEXEC),
        ("sysfs", "/sys", NOSUID | NODEV | NOEXEC),
        ("devtmpfs", "/dev", NOSUID),
        ("tmpfs", "/run", NOSUID | NODEV),
    ] {
        let _ = fs::create_dir_all(at);
        // (The kernel may have mounted /dev itself.)
        if let Err(e) = sys::mount_at(kind, at, kind, flags, "")
            && at != "/dev"
        {
            return Err(format!("{at}: {e}"));
        }
    }
    let line = fs::read_to_string("/proc/cmdline").map_err(|e| e.to_string())?;
    let option = |name: &str| {
        let mut words = line.split_whitespace();
        words.find_map(|w| w.strip_prefix(name)?.strip_prefix('='))
    };
    let mut loader = Loader::new()?;
    fs::create_dir_all(ROOT).map_err(|e| e.to_string())?;
    if let Some(guid) = option("segos.root") {
        installed(&mut loader, guid, option("segos.fs").unwrap_or("ext4"))?;
    } else if let Some(guid) = option("segos.live") {
        live(&mut loader, guid)?;
    } else {
        return Err("the kernel's command line has no segos.root and no segos.live".into());
    }
    switch(option("init").unwrap_or("/usr/bin/init"))
}

/// Loads modules, each once, after what it needs.
struct Loader {
    modules: Modules,
    done: BTreeSet<String>,
}

impl Loader {
    fn new() -> Result<Loader, String> {
        let read = |what: &str| {
            let path = format!("{LISTS}/{what}");
            fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))
        };
        Ok(Loader {
            modules: Modules::read(&read("dep")?, &read("alias")?, ""),
            done: BTreeSet::new(),
        })
    }

    fn load(&mut self, name: &str) {
        // One that is not there is in the kernel itself.
        let Some((file, needs)) = self.modules.by_name.get(name).cloned() else {
            return;
        };
        if !self.done.insert(name.to_string()) {
            return;
        }
        for n in &needs {
            self.load(n);
        }
        let path = format!("{LISTS}/{file}");
        let r = File::open(&path).and_then(|f| sys::load_module(&f, !file.ends_with(".ko")));
        // There already, or its device is not (ENODEV): not worth a word.
        if let Err(e) = r
            && !matches!(e.raw_os_error(), Some(17 | 19))
        {
            say(&format!("module {name}: {e}"));
        }
    }

    /// Those for the devices there are now: a bus that one of them starts
    /// can show more, for the next time.
    fn look(&mut self) {
        let mut names = BTreeSet::new();
        devices(Path::new("/sys/devices"), 0, &mut |alias| {
            let new = self.modules.for_device(alias);
            names.extend(new.filter(|n| !self.done.contains(*n)).map(String::from));
        });
        for n in names {
            self.load(&n);
        }
    }
}

/// What each device under `dir` says it is.
fn devices(dir: &Path, depth: u32, f: &mut impl FnMut(&str)) {
    if let Ok(alias) = fs::read_to_string(dir.join("modalias")) {
        f(alias.trim());
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        // (Symbolic links lead back up.)
        if depth < 24 && e.file_type().is_ok_and(|t| t.is_dir()) {
            devices(&e.path(), depth + 1, f);
        }
    }
}

/// Asks `look` again and again, with the drivers of the devices that have
/// come meanwhile, until it finds something.
fn wait_for<T>(
    loader: &mut Loader,
    what: &str,
    mut look: impl FnMut() -> Option<T>,
) -> Result<T, String> {
    let start = Instant::now();
    let mut said = false;
    loop {
        loader.look();
        if let Some(found) = look() {
            return Ok(found);
        }
        if start.elapsed() > PATIENCE {
            let disks: Vec<String> = disks().collect();
            return Err(format!(
                "{what} is on none of the disks ({})",
                disks.join(", ")
            ));
        }
        if !said && start.elapsed() > Duration::from_secs(5) {
            said = true;
            say(&format!("waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The names of the whole disks.
pub fn disks() -> impl Iterator<Item = String> {
    let all = fs::read_dir("/sys/block").into_iter().flatten().flatten();
    all.map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !["loop", "ram", "zram"].iter().any(|p| n.starts_with(p)))
}

fn installed(loader: &mut Loader, guid: &str, kind: &str) -> Result<(), String> {
    let guid = guid.to_ascii_lowercase();
    let device = wait_for(loader, "SegOS", || {
        let parts = fs::read_dir("/sys/class/block").ok()?.flatten();
        for p in parts {
            let about = fs::read_to_string(p.path().join("uevent")).unwrap_or_default();
            if about
                .lines()
                .any(|l| l.strip_prefix("PARTUUID=") == Some(&guid))
            {
                return Some(format!("/dev/{}", p.file_name().to_string_lossy()));
            }
        }
        None
    })?;
    loader.load(kind);
    // The system checks it, then has it written to.
    sys::mount_at(&device, ROOT, kind, RDONLY, "").map_err(|e| format!("{device}: {e}"))
}

fn live(loader: &mut Loader, guid: &str) -> Result<(), String> {
    for m in ["loop", "squashfs", "overlay"] {
        loader.load(m);
    }
    loader.load("efivarfs");
    let (disk, (offset, len)) = match ventoy::param() {
        Some(p) => from_ventoy(loader, &p, guid)?,
        None => on_a_disk(loader, guid)?,
    };
    let error = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
    let device = sys::loop_device(&disk, offset, len).map_err(error("loop device"))?;
    for d in ["/run/live/system", "/run/live/new"] {
        fs::create_dir_all(d).map_err(error(d))?;
    }
    sys::mount_at(&device, "/run/live/system", "squashfs", RDONLY | NODEV, "")
        .map_err(error("the live system"))?;
    sys::mount_at("tmpfs", "/run/live/new", "tmpfs", 0, "mode=0755,size=75%")
        .map_err(error("memory"))?;
    for d in ["/run/live/new/files", "/run/live/new/work"] {
        fs::create_dir_all(d).map_err(error(d))?;
    }
    let layers =
        "lowerdir=/run/live/system,upperdir=/run/live/new/files,workdir=/run/live/new/work";
    sys::mount_at("overlay", ROOT, "overlay", 0, layers).map_err(error("overlay"))
}

/// Where the live system is: a disk (a USB stick or a DVD) and the place
/// in it of the partition with this GUID.
type Place = (File, (u64, u64));

/// The live system on one of the disks, where its GPT says.
fn on_a_disk(loader: &mut Loader, guid: &str) -> Result<Place, String> {
    let mut seen = BTreeSet::new();
    wait_for(loader, "the live system", || {
        for name in disks() {
            // (One without a disc in it, or that is busy, is asked again.)
            let Ok(mut f) = File::open(format!("/dev/{name}")) else {
                continue;
            };
            if seen.contains(&name) {
                continue;
            }
            match gpt::find(&mut f, guid) {
                Ok(Some(place)) => return Some((f, place)),
                Ok(None) => drop(seen.insert(name)),
                Err(_) => {}
            }
        }
        None
    })
}

/// Ventoy started this system: the live system is in the disc's file on
/// Ventoy's stick, where the disc's GPT says.
fn from_ventoy(loader: &mut Loader, p: &ventoy::Param, guid: &str) -> Result<Place, String> {
    say(&format!("started by Ventoy, from {}", p.path));
    for m in ["exfat", "ntfs3", "nls_utf8"] {
        loader.load(m);
    }
    let partition = wait_for(loader, "Ventoy's USB stick", || ventoy::partition(p))?;
    let mut file = ventoy::open(p, &partition).map_err(|e| format!("{}: {e}", p.path))?;
    match gpt::find(&mut file, guid) {
        Ok(Some(place)) => Ok((file, place)),
        Ok(None) => Err(format!("{} is not this SegOS disc", p.path)),
        Err(e) => Err(format!("{}: {e}", p.path)),
    }
}

/// Goes on as the system's own first program, in its root directory.
fn switch(init: &str) -> Result<std::convert::Infallible, String> {
    let error = |what: &str| {
        let what = what.to_string();
        move |e: io::Error| format!("{what}: {e}")
    };
    // The memory of the initramfs.
    let here = fs::metadata("/").map_err(error("/"))?.dev();
    for name in [LISTS, "/init"] {
        remove(Path::new(name), here);
    }
    for d in ["/dev", "/proc", "/sys", "/run"] {
        let to = format!("{ROOT}{d}");
        sys::mount_at(d, &to, "", MOVE, "").map_err(error(&to))?;
    }
    std::env::set_current_dir(ROOT).map_err(error(ROOT))?;
    sys::mount_at(".", "/", "", MOVE, "").map_err(error("the new root"))?;
    std::os::unix::fs::chroot(".").map_err(error("chroot"))?;
    std::env::set_current_dir("/").map_err(error("/"))?;
    let e = Command::new(init).env_clear().exec();
    Err(format!("{init}: {e}"))
}

fn remove(path: &Path, device: u64) {
    let Ok(m) = fs::symlink_metadata(path) else {
        return;
    };
    if m.dev() != device {
        return;
    }
    if m.is_dir() {
        for e in fs::read_dir(path).into_iter().flatten().flatten() {
            remove(&e.path(), device);
        }
        let _ = fs::remove_dir(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

/// An entry of the initramfs.
pub fn entry(path: PathBuf, mode: u32, data: Vec<u8>) -> cpio::Entry {
    cpio::Entry {
        path: path.to_string_lossy().trim_start_matches('/').into(),
        mode: cpio::MODE_FILE | mode,
        data,
    }
}
