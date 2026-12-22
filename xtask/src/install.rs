//! `cargo xtask test-install`: the install disc, end to end. QEMU boots
//! `target/segos.iso` from a CD drive next to an empty disk, `seginstall
//! --auto` installs on it, Linux's e2fsck checks the new root file
//! system, and the disk then boots on its own.

use crate::{gpt, qemu_base, root, status};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Much larger than the disc's root file system, which must grow into it.
const DISK_BYTES: u64 = 8 << 30;
const HOSTNAME: &str = "segos-box";

/// A running machine, with its serial port's shell.
struct Machine {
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
        let mut child = qemu_base()
            .args(args)
            .args(["-display", "none"])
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
    fn wait(&mut self, want: &str, secs: u64) -> Result<String, String> {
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

    fn power_off(mut self) -> Result<(), String> {
        let _ = self.stdin.write_all(b"poweroff -f\n");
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

pub fn test(iso: &Path) -> Result<(), String> {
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
    let log = m.run(
        &format!(
            "seginstall --auto \"$(seginstall --list | cut -f1)\" {HOSTNAME}; echo \"INSTALL=$?\""
        ),
        "\nINSTALL=",
        1200,
    )?;
    if !log.contains("SEGINSTALL-OK") {
        return Err(format!("seginstall failed:\n{log}"));
    }
    m.power_off()?;

    // Linux's opinion of the file system SegOS copied, grew and set up.
    let (first, last) = root_partition(&disk)?;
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
    println!("xtask: install: e2fsck finds the installed root file system clean");

    let mut m = Machine::start(&["-drive".into(), drive])?;
    m.wait(&format!("root@{HOSTNAME}:~# "), 300)?;
    println!("xtask: install: the installed disk boots on its own");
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
    println!(
        "xtask: install: the root file system has {kb} KB of its {} KB partition",
        part_bytes / 1024
    );
    m.power_off()?;
    let _ = std::fs::remove_file(&disk);
    Ok(())
}
