//! `cargo xtask bench`: numbers of both systems, for comparing one month,
//! or one change, with the next. Each starts in QEMU, rests, and runs
//! `userland/bench/segbench.rs`. What is measured depends on this machine:
//! compare only numbers that were made on the same one.

use crate::install::Machine;
use crate::{Kernel, Opts, linux, root, userland};
use std::path::{Path, PathBuf};
use std::time::Instant;

const PROGRAM: &str = "sh -c 'cat /dev/vdb > /tmp/segbench && chmod +x /tmp/segbench'";

/// Measures the system `which` ("kernel": ours, "linux"), or both.
pub fn run(opts: &Opts, which: Option<&str>) -> Result<(), String> {
    let program = root().join("target/segbench");
    let src = root().join("userland/bench/segbench.rs");
    userland::compile_rust(&src, &program)?;
    let mut all = Vec::new();
    if which != Some("linux") {
        all.extend(own(opts, &program)?);
    }
    if which != Some("kernel") {
        all.extend(linux(&program)?);
    }
    let text: String = all.iter().map(|l| format!("{l}\n")).collect();
    let out = root().join("target/bench.txt");
    std::fs::write(&out, &text).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("{text}xtask: these are in {}", out.display());
    Ok(())
}

fn drive(file: &Path) -> Vec<String> {
    let file = file.display();
    let drive = format!("if=virtio,format=raw,file={file}");
    vec!["-drive".into(), drive]
}

fn mib(file: &Path) -> Result<f64, String> {
    let m = std::fs::metadata(file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(m.len() as f64 / 1048576.0)
}

fn own(opts: &Opts, program: &Path) -> Result<Vec<String>, String> {
    userland::build()?;
    let img = crate::image(opts, Kernel::Normal)?;
    let disk = root().join("target/rootfs.img");
    let mut args = vec![
        "-drive".to_string(),
        format!("format=raw,file={}", img.display()),
    ];
    args.extend(speed());
    args.extend(drive(&disk));
    args.extend(drive(program));
    let t = Instant::now();
    let mut m = Machine::start(&args)?;
    m.wait("root@segos:~# ", 300)?;
    let mut all = vec![format!("kernel/start {:.1} s", t.elapsed().as_secs_f64())];
    let elf = root().join("target/x86_64-unknown-none/release/segkernel");
    if elf.exists() {
        let size = crate::without_debug_info(&elf)?.len() as f64 / 1048576.0;
        all.push(format!("kernel/size {size:.2} MiB"));
    }
    measure(&mut m, "kernel", "", &mut all)?;
    Ok(all)
}

fn linux(program: &Path) -> Result<Vec<String>, String> {
    let iso: PathBuf = linux::iso()?;
    let mut args: Vec<String> = ["-m", "3G", "-vga", "none", "-device", "virtio-gpu-pci"]
        .map(String::from)
        .into();
    args.extend(speed());
    let spare = root().join("target/linux/bench.img");
    std::fs::File::create(&spare)
        .and_then(|f| f.set_len(1 << 20))
        .map_err(|e| e.to_string())?;
    args.extend(drive(&spare));
    args.extend(drive(program));
    args.extend(["-cdrom".to_string(), iso.display().to_string()]);
    let t = Instant::now();
    let mut m = Machine::start(&args)?;
    m.wait("(automatic login)", 300)?;
    m.wait("$", 60)?;
    m.run(
        "PS1=; stty -echo cols 200; echo READY-$((6*7))",
        "READY-42",
        30,
    )?;
    m.run(
        "for i in $(seq 1000); do pidof segbar > /dev/null && break; sleep 0.2; done; echo BAR-$((6*7))",
        "BAR-42",
        240,
    )?;
    let mut all = vec![
        format!("linux/disc {:.0} MiB", mib(&iso)?),
        format!("linux/start {:.1} s", t.elapsed().as_secs_f64()),
    ];
    let taken = linux::memory(&mut m, "")?;
    all.push(format!("linux/programs-memory {taken} MiB"));
    measure(&mut m, "linux", "sudo ", &mut all)?;
    Ok(all)
}

/// The real processor where that is possible: numbers of one that QEMU
/// imitates say little about speed.
fn speed() -> Vec<String> {
    let args: &[&str] = if crate::have_kvm() {
        &["-enable-kvm", "-cpu", "host"]
    } else {
        &["-cpu", "max,la57=off"]
    };
    args.iter().map(|s| s.to_string()).collect()
}

/// At rest first, then with the program.
fn measure(m: &mut Machine, name: &str, sudo: &str, all: &mut Vec<String>) -> Result<(), String> {
    m.run(&format!("{sudo}{PROGRAM}; echo COPIED-$?"), "COPIED-0", 60)?;
    // The part of the time that the processors did something, and the
    // memory that is not free for programs.
    let said = m.run(
        "sleep 20; s() { awk '/^cpu / { print $2+$3+$4+$7+$8, $2+$3+$4+$5+$6+$7+$8 }' /proc/stat; }; \
         i() { awk '/^intr/ { print $2 }' /proc/stat; }; \
         A=$(s); I=$(i); sleep 15; B=$(s); J=$(i); echo \"REST $A $B ${I:-0} ${J:-0} $(awk \
         '/^MemTotal/ { t = $2 } /^MemAvailable/ { print t - $2 }' /proc/meminfo) E\"ND",
        " END",
        90,
    )?;
    let line = said.rsplit("REST ").next().unwrap_or_default();
    let n: Vec<f64> = line.split_whitespace().flat_map(str::parse).collect();
    let [busy, time, busy2, time2, i1, i2, used] = n[..] else {
        return Err(format!("what it did at rest is not clear: {line}"));
    };
    let part = (busy2 - busy) / (time2 - time).max(1.0) * 100.0;
    all.push(format!("{name}/rest-busy {part:.2} %"));
    if i2 > i1 {
        let each = (i2 - i1) / 15.0;
        all.push(format!("{name}/rest-interrupts {each:.0} /s"));
    }
    all.push(format!("{name}/rest-memory {:.0} MiB", used / 1024.0));
    let said = m.run("/tmp/segbench /tmp", "BENCH-END", 600)?;
    for l in said.lines().map(str::trim) {
        let mut w = l.split(' ');
        if let (Some(_), Some(Ok(_)), Some(_), None) = (
            w.next(),
            w.next().map(str::parse::<f64>),
            w.next(),
            w.next(),
        ) {
            all.push(format!("{name}/{l}"));
        }
    }
    Ok(())
}
