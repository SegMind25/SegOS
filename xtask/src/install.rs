//! `cargo xtask test-install`: the install disc, end to end. QEMU boots
//! `target/segos.iso` from a CD drive next to an empty disk, `seginstall
//! --auto` installs on it, Linux's e2fsck checks the new root file
//! system, and the disk then boots on its own: its user logs in on the
//! console, and on the login screen, which starts their desktop.

use crate::{Opts, gpt, nettest, qemu_base, qemu_with, release, root, status};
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
    fn start(args: &[String]) -> Result<Machine, String> {
        Self::spawn(qemu_base(), args)
    }

    /// A machine with other firmware.
    pub fn start_with(firmware: &[String], args: &[String]) -> Result<Machine, String> {
        Self::spawn(qemu_with(firmware), args)
    }

    fn spawn(mut qemu: Command, args: &[String]) -> Result<Machine, String> {
        let mut child = qemu
            .args(args)
            .args(["-display", "none"])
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
    fn run(&mut self, cmd: &str, want: &str, secs: u64) -> Result<String, String> {
        self.stdin
            .write_all(format!("{cmd}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| e.to_string())?;
        let got = self.wait(want, secs)?;
        println!("xtask: install: `{cmd}` -> {want}");
        Ok(got)
    }

    /// Types a line, and nothing more.
    fn send(&mut self, line: &str) -> Result<(), String> {
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| e.to_string())
    }

    fn power_off(mut self, how: &str) -> Result<(), String> {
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
        Err("`poweroff -f` did not turn the machine off".into())
    }
}

/// (first LBA, last LBA) of the disk's second partition, SegOS's root.
fn root_partition(disk: &Path) -> Result<(u64, u64), String> {
    let mut f = File::open(disk).map_err(|e| e.to_string())?;
    let mut e = [0u8; 128];
    f.seek(SeekFrom::Start(2 * gpt::SECTOR + 128))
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
    // The user's terminal, from the launcher (Terminal comes first).
    crate::send_key("meta_l")?;
    std::thread::sleep(Duration::from_secs(1));
    crate::type_usb("\n")?;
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

/// Linux's opinion of the root file system on the disk SegOS wrote; its
/// partition's size.
fn fsck(disk: &Path) -> Result<u64, String> {
    let (first, last) = root_partition(disk)?;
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
        &format!("{sudo} pacman -S --noconfirm htop tree; echo PACMAN-$?"),
        "PACMAN-0",
        900,
    )?;
    m.run(
        "htop --version | sed 's/ .*/-IS-THERE/'; tree --noreport ~ | head -n 1; pacman -Q tree | wc -l; grep ^Htop /usr/local/artix/apps; echo RAN-$?",
        "\nRAN-0",
        60,
    )
    .and_then(|said| {
        let home = said.contains("/root") || said.contains("/home/user");
        match home && said.contains("htop-IS-THERE") {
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
    fsck(disk)?;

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

    let part_bytes = fsck(&disk)?;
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
    Ok(())
}
