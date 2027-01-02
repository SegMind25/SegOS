//! `cargo xtask test-install`: the install disc, end to end. QEMU boots
//! `target/segos.iso` from a CD drive next to an empty disk, `seginstall
//! --auto` installs on it, Linux's e2fsck checks the new root file
//! system, and the disk then boots on its own: its user logs in on the
//! console, and on the login screen, which starts their desktop. Then the
//! same next to another system (`next_to_windows`).

use crate::{Opts, artix, gpt, nettest, qemu_base, qemu_with, release, root, status};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Much larger than the disc's root file system, which must grow into it.
const DISK_BYTES: u64 = 8 << 30;
const HOSTNAME: &str = "segos-box";
const PASSWORD: &str = "correct horse";

/// A running machine, with its serial port's shell.
pub struct Machine {
    child: Child,
    stdin: ChildStdin,
    output: Arc<Mutex<Vec<u8>>>,
    /// Where in the output the next wait starts.
    at: usize,
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Machine {
    pub fn start(args: &[String]) -> Result<Machine, String> {
        Self::spawn(qemu_base(), args)
    }

    /// A machine with other firmware.
    pub fn start_with(firmware: &[String], args: &[String]) -> Result<Machine, String> {
        Self::spawn(qemu_with(firmware), args)
    }

    fn spawn(mut qemu: Command, args: &[String]) -> Result<Machine, String> {
        // (One with a 3D card needs a display, whose window nobody sees.)
        if !args.iter().any(|a| a == "-display") {
            qemu.args(["-display", "none"]);
        }
        if let Some(config) = crate::audio_input() {
            qemu.env("ALSA_CONFIG_PATH", config);
        }
        let mut child = qemu
            .args(args)
            .env("SDL_VIDEODRIVER", "offscreen")
            .args(["-device", "qemu-xhci,id=xhci"])
            .args(["-device", "usb-kbd,bus=xhci.0"])
            .args(["-device", "usb-mouse,bus=xhci.0"])
            // For the keyboard and the screen (see qmp in main.rs).
            .arg("-qmp")
            .arg(format!(
                "unix:{},server,nowait",
                crate::qmp_socket().display()
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start QEMU: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = output.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = stdout.read(&mut buf) {
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Ok(Machine {
            child,
            stdin,
            output,
            at: 0,
        })
    }

    /// Waits for `want`, `secs` seconds at most; what came before it.
    pub fn wait(&mut self, want: &str, secs: u64) -> Result<String, String> {
        let start = Instant::now();
        loop {
            let ended = self.child.try_wait().map_err(|e| e.to_string())?;
            let text = {
                let o = self.output.lock().unwrap();
                String::from_utf8_lossy(&o[self.at..]).into_owned()
            };
            if let Some(i) = text.find(want) {
                // In bytes of the output itself: `text` may be longer.
                let o = self.output.lock().unwrap();
                let found = o[self.at..]
                    .windows(want.len())
                    .position(|w| w == want.as_bytes())
                    .unwrap_or(0);
                self.at += found + want.len();
                return Ok(text[..i].to_string());
            }
            if ended.is_some() || start.elapsed() > Duration::from_secs(secs) {
                let tail: Vec<&str> = text.lines().rev().take(40).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!(
                    "`{want}` did not come within {secs} s\n--- serial output (end) ---\n{}",
                    tail.join("\n")
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Types a command and waits for `want`, which must not be in it.
    pub fn run(&mut self, cmd: &str, want: &str, secs: u64) -> Result<String, String> {
        self.stdin
            .write_all(format!("{cmd}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| e.to_string())?;
        let got = self.wait(want, secs)?;
        println!("xtask: install: `{cmd}` -> {want}");
        Ok(got)
    }

    /// Types a line, and nothing more.
    pub fn send(&mut self, line: &str) -> Result<(), String> {
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| e.to_string())
    }

    /// Waits for the machine to go off or restart (QEMU ends for both).
    fn wait_for_end(mut self, secs: u64) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            if self.child.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("the machine did not restart".into())
    }

    pub fn power_off(mut self, how: &str) -> Result<(), String> {
        let _ = self.stdin.write_all(format!("{how}\n").as_bytes());
        let _ = self.stdin.flush();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            if let Some(s) = self.child.try_wait().map_err(|e| e.to_string())? {
                return if s.success() {
                    Ok(())
                } else {
                    Err(format!("QEMU ended with {s}"))
                };
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let said = self.output.lock().unwrap();
        let said = String::from_utf8_lossy(&said[self.at.min(said.len())..]).into_owned();
        Err(format!(
            "`{how}` did not turn the machine off\n--- serial output (end) ---\n{said}"
        ))
    }
}

/// (first LBA, last LBA) of the disk's partition `n`.
fn partition(disk: &Path, n: u64) -> Result<(u64, u64), String> {
    let mut f = File::open(disk).map_err(|e| e.to_string())?;
    let mut e = [0u8; 128];
    f.seek(SeekFrom::Start(2 * gpt::SECTOR + (n - 1) * 128))
        .and_then(|_| f.read_exact(&mut e))
        .map_err(|e| e.to_string())?;
    let lba = |i: usize| u64::from_le_bytes(e[i..i + 8].try_into().unwrap());
    Ok((lba(32), lba(40)))
}

/// Types the password on the login screen, first a wrong one, and waits
/// for the user's own desktop. Then logs out, which must bring the login
/// screen back.
fn graphical_login(m: &mut Machine) -> Result<(), String> {
    let count = |m: &mut Machine, what: &str, want: &str, secs: u64| {
        m.run(
            &format!(
                "for i in $(seq {secs}); do n=$({what}); [ \"$n\" = {want} ] && break; sleep 1; done; echo \"COUNT=$n=\""
            ),
            &format!("\nCOUNT={want}="),
            secs * 2 + 30,
        )
        .map(|_| ())
    };
    let screens = "grep -c 'the login screen' /run/segdesk.log";
    count(m, screens, "1", 60)?;
    // The user's desktop: a segdesk that is not root's, with its socket.
    let desktop = "ps -o user,args | grep '^user .*segdesk$' | wc -l";
    std::thread::sleep(Duration::from_secs(2));
    crate::type_usb("wrong horse\n")?;
    std::thread::sleep(Duration::from_secs(5));
    count(m, desktop, "0", 5)?;
    crate::type_usb(&format!("{PASSWORD}\n"))?;
    count(m, desktop, "1", 60)?;
    count(m, "ls /run/user/1000 | grep -c 'wayland-1$'", "1", 30)?;
    println!("xtask: install: the login screen starts the user's desktop");
    // The user's terminal, from the launcher.
    crate::send_key("meta_l")?;
    std::thread::sleep(Duration::from_secs(1));
    crate::type_usb("terminal\n")?;
    std::thread::sleep(Duration::from_secs(3));
    crate::type_usb("ls -l $(tty) > /tmp/term.txt\n")?;
    let owned = "grep -c '^crw--w---- .* user .*/dev/pts/0$' /tmp/term.txt";
    count(m, owned, "1", 30)?;
    println!("xtask: install: a terminal opens, the user's own");
    // Locked, and open again with the right password only.
    let log = "/run/user/1000/segdesk.log";
    let locks = format!("grep -c 'segdesk: locked' {log}");
    let opens = format!("grep -c 'segdesk: unlocked' {log}");
    crate::send_keys(&["meta_l", "l"])?;
    count(m, &locks, "1", 30)?;
    crate::type_usb("wrong horse\n")?;
    std::thread::sleep(Duration::from_secs(5));
    count(m, &opens, "0", 1)?;
    crate::type_usb(&format!("{PASSWORD}\n"))?;
    count(m, &opens, "1", 30)?;
    println!("xtask: install: Super+L locks the desktop until the password is typed");
    // The power button suspends, locked; a key wakes the machine.
    crate::qmp("{\"execute\":\"system_powerdown\"}")?;
    m.wait("power: suspending", 30)?;
    std::thread::sleep(Duration::from_secs(3));
    crate::send_key("esc")?;
    m.wait("(key)", 30)?;
    count(m, &locks, "2", 30)?;
    crate::type_usb(&format!("{PASSWORD}\n"))?;
    count(m, &opens, "2", 30)?;
    println!("xtask: install: the power button suspends, a key wakes and the desktop is locked");
    crate::send_keys(&["ctrl", "alt", "backspace"])?;
    count(m, screens, "2", 60)?;
    count(m, desktop, "0", 5)?;
    println!("xtask: install: logging out brings the login screen back");
    Ok(())
}

/// Linux's opinion of the root file system on the disk SegOS wrote, in
/// partition `n`; that partition's size.
fn fsck(disk: &Path, n: u64) -> Result<u64, String> {
    let (first, last) = partition(disk, n)?;
    let part_bytes = (last + 1 - first) * gpt::SECTOR;
    let fs = root().join("target/install.ext4");
    let _ = std::fs::remove_file(&fs);
    status(
        Command::new("dd")
            .arg(format!("if={}", disk.display()))
            .arg(format!("of={}", fs.display()))
            .args(["bs=1M", "iflag=skip_bytes,count_bytes", "conv=sparse"])
            .arg(format!("skip={}", first * gpt::SECTOR))
            .arg(format!("count={part_bytes}"))
            .arg("status=none"),
    )?;
    let checked = status(Command::new("e2fsck").arg("-fn").arg(&fs));
    let _ = std::fs::remove_file(&fs);
    checked?;
    Ok(part_bytes)
}

/// Logs in on the console.
fn log_in(m: &mut Machine) -> Result<(), String> {
    m.send("user")?;
    m.wait("Password: ", 30)?;
    m.send(PASSWORD)?;
    m.wait(&format!("user@{HOSTNAME}:~$ "), 30)?;
    Ok(())
}

/// Artix Linux's packages, as a person has them from the Terminal: `sudo`
/// (or nothing, for root on the disc) comes before what needs root.
fn packages(m: &mut Machine, sudo: &str) -> Result<(), String> {
    if !root().join("target/rootfs/artix").exists() || !nettest::available() {
        println!("xtask: install: no Artix packages here: not tested");
        return Ok(());
    }
    // (sudo's question for the password ends without a new line.)
    // The mirror on this machine instead of Artix's.
    let mirror = format!(
        "Server = https://segos-host:{}/artix/$repo/os/$arch",
        nettest::HTTPS_PORT
    );
    m.run(
        &format!(
            "echo '{mirror}' > /tmp/mirror; cat > /tmp/mirror.sh <<'END'\ncp /tmp/mirror /artix/etc/pacman.d/mirrorlist\ncat /etc/segos-test/ca.pem >> /artix/etc/ca-certificates/extracted/tls-ca-bundle.pem\nEND\nartix true && {sudo} sh /tmp/mirror.sh; echo MIRROR-$?"
        ),
        "MIRROR-0",
        60,
    )?;
    m.run(
        &format!(
            "{sudo} pacman -S --noconfirm {}; echo PACMAN-$?",
            artix::EXTRA.join(" ")
        ),
        "PACMAN-0",
        900,
    )?;
    m.run(
        "htop --version | sed 's/ .*/-IS-THERE/'; tree --noreport ~ | head -n 1; artix /usr/lib32/libc.so.6 | head -n 1; pacman -Q tree | wc -l; grep ^Htop /usr/local/artix/apps; echo RAN-$?",
        "\nRAN-0",
        60,
    )
    .and_then(|said| {
        let home = said.contains("/root") || said.contains("/home/user");
        // (Run as a program, the 32-bit C library says its version.)
        let small = said.contains("GNU C Library");
        match home && small && said.contains("htop-IS-THERE") {
            true => Ok(()),
            false => Err(format!("the installed programs do not run:\n{said}")),
        }
    })?;
    m.run(
        &format!("{sudo} pacman -Rs --noconfirm tree; tree; echo GONE-$?"),
        "GONE-127",
        120,
    )?;
    println!("xtask: install: pacman installs, runs and removes Artix's packages");
    Ok(())
}

/// Updates the installed system over the network to one with a new version
/// number, kernel and files, and cuts the power in the middle.
fn update(disk: &Path, opts: &Opts) -> Result<(), String> {
    if !nettest::available() {
        println!("xtask: install: no server for updates here: not tested");
        return Ok(());
    }
    let key = release::key()?.ok_or("no key to sign the update with")?;
    let old = release::version()?;
    let new = old + 1;
    let tree = root().join("target/rootfs");
    let more = tree.join("usr/share/segos-test/new");
    let fewer = tree.join("usr/share/segos-test/gapsweep.sh");
    let kept = std::fs::read(&fewer).map_err(|e| e.to_string())?;
    let out = nettest::www().join("update");
    release::mark(&tree, new, Some(&key))?;
    let made = std::fs::write(&more, "new\n")
        .and_then(|()| std::fs::remove_file(&fewer))
        .map_err(|e| e.to_string())
        .and_then(|()| crate::write_update(opts, new, &key, "-1", b"new", &out));
    let _ = std::fs::remove_file(&more);
    let _ = std::fs::write(&fewer, kept);
    release::mark(&tree, old, Some(&key))?;
    made?;
    let _servers = nettest::start()?;

    let drive = format!("format=raw,file={}", disk.display());
    let args = ["-drive".to_string(), drive];
    let mut m = Machine::start(&args)?;
    m.wait(&format!("{HOSTNAME} login: "), 300)?;
    log_in(&mut m)?;
    let run = |more: &str| {
        format!(
            "echo '{PASSWORD}' | sudo sh -c 'CURL_CA_BUNDLE=/etc/segos-test/ca.pem segos-update {more}'"
        )
    };
    let from = format!("--from https://segos-host:{}/update", nettest::HTTPS_PORT);
    m.run(
        &run(&format!("{from} --check")),
        &format!("SegOS version {new} is there; this is {old}"),
        60,
    )?;
    // Looking for one is for everybody: the desktop does.
    m.run(
        &format!(
            "CURL_CA_BUNDLE=/etc/segos-test/ca.pem segos-update {from} --check | sed s/^/ANY-/"
        ),
        &format!("ANY-SegOS version {new} is there; this is {old}"),
        60,
    )?;
    // Two files without a name that are still open when the power goes: the
    // next start frees them, or e2fsck would complain below.
    m.run(
        "for i in 1 2; do (exec 9>gone$i; head -c 300000 /dev/zero >&9; rm gone$i; exec sleep 9999) & done; sleep 2; echo \"GONE=$(ls gone* 2>/dev/null | wc -l)\"",
        "\nGONE=0",
        30,
    )?;
    m.run(&run(&from), "installing: do not turn", 600)?;
    drop(m);
    println!("xtask: install: the power goes during the update");
    let mut m = Machine::start(&args)?;
    m.wait("finishing the interrupted update", 300)?;
    m.wait(&format!("SegOS is now version {new}"), 120)?;
    log_in(&mut m)?;
    m.power_off(&format!("echo '{PASSWORD}' | sudo poweroff -f"))?;
    fsck(disk, 2)?;

    let mut m = Machine::start(&args)?;
    m.wait(&format!("{HOSTNAME} login: "), 300)?;
    log_in(&mut m)?;
    m.run(
        "cd /usr/share/segos-test; echo \"NOW=$(. /etc/os-release; echo $VERSION_ID)-$(ls new gapsweep.sh 2>/dev/null)-$(id -un)\"",
        &format!("\nNOW={new}-new-user"),
        60,
    )?;
    m.run(&run(&from), "SegOS is up to date", 60)?;
    m.power_off(&format!("echo '{PASSWORD}' | sudo poweroff -f"))?;
    println!("xtask: install: the update is finished at the next start, and e2fsck finds it clean");
    let _ = std::fs::remove_dir_all(&out);
    Ok(())
}

pub fn test(iso: &Path, opts: &Opts) -> Result<(), String> {
    // XTASK_ONLY=windows: only the second half (for debugging it).
    // XTASK_ONLY=laptop: only the start on a PC without a serial port.
    match std::env::var("XTASK_ONLY").as_deref() {
        Ok("windows") => return next_to_windows(iso, opts),
        Ok("laptop") => return no_serial_port(iso),
        _ => {}
    }
    no_serial_port(iso)?;
    let disk = root().join("target/install.img");
    File::create(&disk)
        .and_then(|f| f.set_len(DISK_BYTES))
        .map_err(|e| format!("{}: {e}", disk.display()))?;
    let drive = format!("format=raw,file={}", disk.display());

    let mut m = Machine::start(&[
        "-cdrom".into(),
        iso.display().to_string(),
        "-drive".into(),
        drive.clone(),
        "-boot".into(),
        "d".into(),
    ])?;
    m.wait("root@segos:~# ", 300)?;
    println!("xtask: install: the disc boots to a shell");
    let servers = nettest::available().then(nettest::start).transpose()?;
    packages(&mut m, "")?;
    let log = m.run(
        &format!(
            "SEGINSTALL_PASSWORD='{PASSWORD}' seginstall --auto \"$(seginstall --list | cut -f1)\" {HOSTNAME}; echo \"INSTALL=$?\""
        ),
        "\nINSTALL=",
        1200,
    )?;
    if !log.contains("SEGINSTALL-OK") {
        return Err(format!("seginstall failed:\n{log}"));
    }
    m.power_off("poweroff -f")?;

    let part_bytes = fsck(&disk, 2)?;
    println!("xtask: install: e2fsck finds the installed root file system clean");

    let mut m = Machine::start(&["-drive".into(), drive])?;
    m.wait(&format!("{HOSTNAME} login: "), 300)?;
    println!("xtask: install: the installed disk boots on its own");
    // Root's account is locked, and a wrong password is one.
    for (name, password) in [("root", ""), ("user", "wrong horse")] {
        m.send(name)?;
        m.wait("Password: ", 30)?;
        m.send(password)?;
        m.wait("Login incorrect", 30)?;
        m.wait(" login: ", 30)?;
    }
    log_in(&mut m)?;
    println!("xtask: install: the user logs in on the console, with the right password only");
    m.run(
        &format!(
            "echo \"IDS=$(id -u)-$(echo '{PASSWORD}' | sudo id -u 2>/dev/null)-$(cat /etc/shadow 2>/dev/null | wc -c)-$(stat -c %a ~)\""
        ),
        "\nIDS=1000-0-0-700",
        60,
    )?;
    graphical_login(&mut m)?;
    m.run(
        "grep -c '^user:' /etc/passwd | sed 's/^/USERS=/'",
        "USERS=1",
        60,
    )?;
    // The root file system fills its partition: `df` leaves out ext4's
    // own structures, a few percent.
    m.run(
        "echo \"KB=$(df -k / | awk 'NR==2 {print $2}')=\"",
        "\nKB=",
        60,
    )?;
    let kb: u64 = m
        .wait("=", 10)?
        .trim()
        .parse()
        .map_err(|e| format!("df: {e}"))?;
    if kb * 1024 < part_bytes / 10 * 9 {
        return Err(format!(
            "the root file system has {kb} KB of a {} KB partition: it did not grow",
            part_bytes / 1024
        ));
    }
    packages(&mut m, &format!("echo '{PASSWORD}' | sudo"))?;
    drop(servers);
    println!(
        "xtask: install: the root file system has {kb} KB of its {} KB partition",
        part_bytes / 1024
    );
    m.power_off(&format!("echo '{PASSWORD}' | sudo poweroff -f"))?;
    update(&disk, opts)?;
    let _ = std::fs::remove_file(&disk);
    next_to_windows(iso, opts)
}

/// The disc in a machine as VirtualBox makes them, and with what laptops
/// lack: the CD-ROM drive on an IDE controller, a PS/2 keyboard and mouse,
/// a plain screen, three processors and no serial port. Nothing can be
/// asked there, so the screen has to tell: the desktop has many colours,
/// the console a handful.
fn no_serial_port(iso: &Path) -> Result<(), String> {
    let ovmf = crate::firmware_image();
    let recording = root().join("target/laptop.wav");
    let _ = std::fs::remove_file(&recording);
    let audio = format!(
        "wav,id=snd0,path={},out.frequency=48000",
        recording.display()
    );
    let mut m = Machine::start_with(
        &["-M", "pc", "-bios", &ovmf, "-serial", "none"].map(String::from),
        &["-cdrom", &iso.display().to_string()]
            .into_iter()
            .chain(["-smp", "3", "-vga", "std", "-audiodev", &audio])
            .chain(["-device", "AC97,audiodev=snd0"])
            .map(String::from)
            .collect::<Vec<_>>(),
    )?;
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(3));
        if let Some(end) = m.child.try_wait().map_err(|e| e.to_string())? {
            return Err(format!("no serial port: QEMU ended ({end})"));
        }
        let (w, h, colours, _) = crate::screen_colours()?;
        if colours > 1000 {
            println!(
                "xtask: install: without a serial port, from an IDE CD-ROM: the desktop after {} s ({w}x{h}, {colours} colours)",
                start.elapsed().as_secs()
            );
            break;
        }
        if start.elapsed() > Duration::from_secs(300) {
            crate::show_screen();
            return Err("no serial port: no desktop within 300 s".into());
        }
    }
    // Its sound card is the older kind: a tone from the terminal, first on
    // the left, then on the right.
    std::thread::sleep(Duration::from_secs(3));
    crate::send_key("meta_l")?;
    std::thread::sleep(Duration::from_secs(2));
    crate::type_usb("terminal\n")?;
    std::thread::sleep(Duration::from_secs(5));
    crate::type_usb("speaker-test -t sine -f 440 -c 2 -l 1\n")?;
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let played = std::fs::read(&recording).unwrap_or_default();
        let side = |n: usize| -> Vec<i16> {
            let frames = played
                .get(44..)
                .unwrap_or_default()
                .as_chunks::<4>()
                .0
                .iter();
            frames
                .map(|f| i16::from_le_bytes([f[2 * n], f[2 * n + 1]]))
                .skip_while(|x| x.unsigned_abs() < 300)
                .take(48000)
                .collect()
        };
        let sides = [side(0), side(1)];
        if sides.iter().all(|s| s.len() == 48000) {
            let [l, r] = sides.map(|s| crate::amplitude(&s, 440.0));
            println!("xtask: install: AC97 sound: 440 Hz at {l:.0} and {r:.0}");
            // (A gap or a wrong rate would make them weaker.)
            return if l > 15000.0 && r > 15000.0 {
                Ok(())
            } else {
                Err("AC97 sound: not the tone that was played".into())
            };
        }
        if start.elapsed() > Duration::from_secs(60) {
            crate::screen_colours()?; // (as it is now)
            crate::show_screen();
            return Err(format!("AC97 sound: {} bytes in 60 s", played.len()));
        }
    }
}

/// The firmware with variables that stay when the machine is off, as a
/// PC's do.
const FIRMWARE: &str = "/usr/share/OVMF/OVMF_CODE_4M.fd";
const VARIABLES: &str = "/usr/share/OVMF/OVMF_VARS_4M.fd";
/// What segboot says without a kernel: as Windows's loader on a partition
/// without one, that means "Windows was started".
const WINDOWS_STARTED: &str = "kernel not found";

/// A disk laid out as Windows does it: its EFI system partition, a
/// reserved one, C:, free space made by shrinking C:, and a recovery
/// partition at the end. SegOS installs into the free space; nothing else
/// may change, and both systems must start.
fn next_to_windows(iso: &Path, opts: &Opts) -> Result<(), String> {
    if !Path::new(FIRMWARE).exists() || !Path::new(VARIABLES).exists() {
        println!("xtask: install: no firmware with variables here: Windows's side not tested");
        return Ok(());
    }
    const MIB: u64 = (1 << 20) / gpt::SECTOR;
    let err = |e: std::io::Error| e.to_string();
    let target = root().join("target");
    let disk = target.join("install-windows.img");
    let mut f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&disk)
        .map_err(err)?;
    f.set_len(DISK_BYTES).map_err(err)?;
    let sectors = DISK_BYTES / gpt::SECTOR;
    let part = |type_guid, first: u64, mib: u64, name| gpt::Partition {
        type_guid,
        guid: gpt::random_guid(crate::random_bytes()),
        first_lba: first * MIB,
        last_lba: (first + mib) * MIB - 1,
        name,
    };
    // Microsoft's reserved, basic data and recovery partitions.
    const RESERVED: [u8; 16] = [
        0x16, 0xe3, 0xc9, 0xe3, 0x5c, 0x0b, 0xb8, 0x4d, 0x81, 0x7d, 0xf9, 0x2d, 0xf0, 0x02, 0x15,
        0xae,
    ];
    const BASIC: [u8; 16] = [
        0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
        0xc7,
    ];
    const RECOVERY: [u8; 16] = [
        0xa4, 0xbb, 0x94, 0xde, 0xd1, 0x06, 0x40, 0x4d, 0xa1, 0x6a, 0xbf, 0xd5, 0x01, 0x79, 0xd6,
        0xac,
    ];
    let end = sectors / MIB;
    let parts = [
        part(gpt::ESP_TYPE, 1, 64, "EFI system partition"),
        part(RESERVED, 65, 16, "Microsoft reserved partition"),
        part(BASIC, 81, 300, "Basic data partition"),
        part(RECOVERY, end - 101, 100, "Recovery"),
    ];
    let mut put = |at: u64, data: &[u8]| {
        f.seek(SeekFrom::Start(at))
            .and_then(|_| f.write_all(data))
            .map_err(err)
    };
    let mut done = Ok(());
    gpt::write_with(
        sectors,
        gpt::random_guid(crate::random_bytes()),
        &parts,
        |at, data| {
            if done.is_ok() {
                done = put(at as u64, data);
            }
        },
    )?;
    done?;
    let loader = crate::read(&crate::build_bootloader(opts)?)?;
    let mut esp = vec![0u8; (64 * MIB * gpt::SECTOR) as usize];
    crate::fat::format(
        &mut esp,
        MIB as u32,
        1,
        &[("EFI/Microsoft/Boot/bootmgfw.efi".into(), loader)],
    )?;
    put(MIB * gpt::SECTOR, &esp)?;
    drop(esp);
    // Something at every partition's edges, and all over C:.
    let noise = |seed: u64| -> Vec<u8> {
        let mut x = seed | 1;
        (0..1 << 17)
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .collect()
    };
    for mib in (65..381).step_by(7).chain([80, 380, end - 101, end - 2]) {
        put(mib * MIB * gpt::SECTOR, &noise(mib))?;
    }
    // What must be the same afterwards: all but the free space, the second
    // copy of the table, and what the first says beyond four entries.
    let before = others(&disk, end)?;

    let vars = target.join("install-vars.fd");
    std::fs::copy(VARIABLES, &vars).map_err(err)?;
    let flash = |file: &str, more: &str| format!("if=pflash,format=raw,file={file}{more}");
    let firmware = [
        "-M".into(),
        "q35,i8042=off".into(),
        "-drive".into(),
        flash(FIRMWARE, ",readonly=on"),
        "-drive".into(),
        flash(&vars.display().to_string(), ""),
    ];
    let drive = [
        "-drive".into(),
        format!("format=raw,file={}", disk.display()),
    ];
    // The disc is first in a new PC's list only if asked for.
    let disc = [
        "-drive".into(),
        format!(
            "if=none,id=cd,media=cdrom,format=raw,file={}",
            iso.display()
        ),
        "-device".into(),
        "ide-cd,drive=cd,bus=ide.2,bootindex=0".into(),
    ];
    let with_disc = [&drive[..], &disc[..]].concat();

    let mut m = Machine::start_with(&firmware, &with_disc)?;
    m.wait("root@segos:~# ", 300)?;
    // Windows's own entry, as its installer makes it, and a Linux's come
    // first.
    let esp = &parts[0];
    let octal = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("\\{b:03o}")).collect() };
    let utf16 = |s: &str| -> Vec<u8> {
        (s.encode_utf16().chain([0]))
            .flat_map(|c| c.to_le_bytes())
            .collect()
    };
    let option = |name: &str, loader: &str| -> Vec<u8> {
        let file = utf16(loader);
        let path = [
            &[4, 1, 42, 0, 1, 0, 0, 0][..],
            &esp.first_lba.to_le_bytes(),
            &(esp.last_lba + 1 - esp.first_lba).to_le_bytes(),
            &esp.guid,
            &[2, 2, 4, 4],
            &(file.len() as u16 + 4).to_le_bytes(),
            &file,
            &[0x7f, 0xff, 4, 0],
        ]
        .concat();
        [
            &[7, 0, 0, 0, 1, 0, 0, 0][..],
            &(path.len() as u16).to_le_bytes(),
            &utf16(name),
            &path,
        ]
        .concat()
    };
    let dir = "/sys/firmware/efi/efivars";
    let global = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
    let entries = [
        (
            "00AA",
            option(
                "Windows Boot Manager",
                "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
            ),
        ),
        ("00BB", option("ubuntu", "\\EFI\\ubuntu\\shimx64.efi")),
    ];
    for (n, option) in &entries {
        // In pieces: a terminal's line has an end.
        m.run("cd /tmp; rm -f option; echo READY-$?", "\nREADY-0", 30)?;
        for piece in option.chunks(100) {
            m.run(
                &format!("printf '{}' >> option; echo PIECE-$?", octal(piece)),
                "\nPIECE-0",
                30,
            )?;
        }
        m.run(
            &format!(
                "cat option > {dir}/Boot{n}-{global} && cmp option {dir}/Boot{n}-{global}; echo ENTRY-$?"
            ),
            "\nENTRY-0",
            30,
        )?;
    }
    m.run(
        &format!(
            "{{ printf '\\007\\000\\000\\000\\252\\000\\273\\000'; tail -c +5 {dir}/BootOrder-{global}; }} > order && cat order > {dir}/BootOrder-{global}; echo ORDER-$?"
        ),
        "\nORDER-0",
        30,
    )?;
    println!("xtask: install: the firmware's variables can be read and written");
    m.run("seginstall --list; echo LISTED", "\nLISTED", 60)
        .and_then(|said| {
            let free = said.lines().any(|l| l.starts_with("/dev/sda:free\t"));
            match free && said.contains("erases: Windows (4 partitions)") {
                true => Ok(()),
                false => Err(format!(
                    "seginstall does not see the disk for what it is:\n{said}"
                )),
            }
        })?;
    m.run(
        &format!(
            "SEGINSTALL_PASSWORD='{PASSWORD}' seginstall --auto /dev/sda:free {HOSTNAME}; echo \"INSTALL=$?\""
        ),
        "\nINSTALL=",
        1200,
    )
    .and_then(|log| match log.contains("SEGINSTALL-OK STARTS") {
        true => Ok(()),
        false => Err(format!("seginstall failed:\n{log}")),
    })?;
    m.power_off("poweroff -f")?;
    if others(&disk, end)? != before {
        return Err("installing next to Windows changed something of Windows's".into());
    }
    fsck(&disk, 6)?;
    println!("xtask: install: installed next to Windows, which kept every byte");

    // SegOS, after its question went unanswered.
    let mut m = Machine::start_with(&firmware, &drive)?;
    m.wait("Which system should start?", 120)?;
    let list = m.wait("Up and Down choose", 10)?;
    if !list.contains("SegOS") || !list.contains("Windows") || !list.contains("ubuntu") {
        return Err(format!("a system is missing from the question:\n{list}"));
    }
    m.wait(&format!("{HOSTNAME} login: "), 300)?;
    log_in(&mut m)?;
    m.power_off(&format!("echo '{PASSWORD}' | sudo poweroff -f"))?;
    println!("xtask: install: SegOS starts by itself after the question");

    // Windows, chosen: the computer restarts into it, this once.
    let mut m = Machine::start_with(&firmware, &drive)?;
    m.wait("Which system should start?", 120)?;
    std::thread::sleep(Duration::from_secs(1));
    crate::send_key("down")?;
    std::thread::sleep(Duration::from_secs(1));
    crate::send_key("ret")?;
    m.wait("restarting into Windows", 30)?;
    m.wait_for_end(60)?;
    let mut m = Machine::start_with(&firmware, &drive)?;
    let said = m.wait(WINDOWS_STARTED, 120)?;
    if said.contains("Which system") {
        return Err("SegOS's question came instead of Windows".into());
    }
    drop(m);
    println!("xtask: install: Windows starts when chosen");

    // The disc again, with SegOS on the disk: each starts its own root.
    let mut m = Machine::start_with(&firmware, &with_disc)?;
    m.wait("root@segos:~# ", 300)?;
    m.run(
        "ls /etc/segos-live /etc/segos-installed 2>/dev/null; seginstall --list | cut -f1; echo LIVE-$?",
        "\nLIVE-0",
        60,
    )
    .and_then(|said| {
        match said.contains("\n/etc/segos-live") && !said.contains("\n/etc/segos-installed") {
            true => Ok(()),
            false => Err(format!("the disc started the disk's system:\n{said}")),
        }
    })?;
    // Nor did it touch the other on the way.
    m.power_off("poweroff -f")?;
    println!("xtask: install: the disc still starts the disc's system");
    let _ = std::fs::remove_file(&disk);
    let _ = std::fs::remove_file(&vars);
    Ok(())
}

/// A checksum of the parts of `disk` (of `end` MiB) that are Windows's.
fn others(disk: &Path, end: u64) -> Result<Vec<u64>, String> {
    let mut f = File::open(disk).map_err(|e| e.to_string())?;
    let mib = 1u64 << 20;
    let mut sums = Vec::new();
    for (from, to) in [
        (0, 512),
        (1024, 1024 + 4 * 128),
        (mib, 381 * mib),
        ((end - 101) * mib, (end - 1) * mib),
    ] {
        f.seek(SeekFrom::Start(from)).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; (to - from).min(mib) as usize];
        let mut sum = 0xcbf2_9ce4_8422_2325u64;
        for _ in 0..(to - from) / buf.len() as u64 {
            f.read_exact(&mut buf).map_err(|e| e.to_string())?;
            for w in buf.as_chunks::<8>().0 {
                sum = (sum ^ u64::from_le_bytes(*w)).wrapping_mul(0x100_0000_01b3);
            }
        }
        sums.push(sum);
    }
    Ok(sums)
}
