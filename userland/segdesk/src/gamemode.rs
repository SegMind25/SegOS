//! segos-gamemode: switches SegOS's gaming mode (see the kernel's
//! gaming.rs), like Feral's GameMode on other systems. On the Linux
//! kernel: the processors' speed does not go down between frames.
//!
//!     segos-gamemode on | off | status
//!     segos-gamemode run COMMAND...   on while COMMAND runs

use std::process::Command;

const SWITCH: &str = "/proc/sys/kernel/segos_gaming";

/// Whether this is SegOS's own kernel, with its own switch.
pub fn own_kernel() -> bool {
    std::path::Path::new(SWITCH).exists()
}

/// Linux's switch for each group of processors.
fn governors() -> Vec<std::path::PathBuf> {
    let all = std::fs::read_dir("/sys/devices/system/cpu/cpufreq");
    let mut all: Vec<_> = all
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("scaling_governor"))
        .filter(|p| p.exists())
        .collect();
    all.sort();
    all
}

fn set(on: bool) -> std::io::Result<()> {
    if !own_kernel() {
        for g in governors() {
            let can = g.with_file_name("scaling_available_governors");
            let can = std::fs::read_to_string(can).unwrap_or_default();
            let usual = ["schedutil", "powersave"];
            let which = if on {
                "performance"
            } else {
                // (With powersave, drivers that have no schedutil choose
                // the speed by themselves.)
                usual
                    .into_iter()
                    .find(|u| can.contains(u))
                    .unwrap_or("ondemand")
            };
            std::fs::write(&g, which)?;
        }
        return Ok(());
    }
    std::fs::write(SWITCH, if on { "1\n" } else { "0\n" })
}

pub fn status() -> bool {
    if !own_kernel() {
        let now = governors().into_iter().next();
        let now = now.and_then(|g| std::fs::read_to_string(g).ok());
        return now.is_some_and(|g| g.trim() == "performance");
    }
    std::fs::read_to_string(SWITCH).is_ok_and(|s| s.trim() == "1")
}

pub fn main(args: &[String]) {
    let fail = |e: std::io::Error| -> ! {
        eprintln!("segos-gamemode: {e}");
        std::process::exit(1)
    };
    match args.get(1).map(String::as_str) {
        Some("on") => set(true).unwrap_or_else(|e| fail(e)),
        Some("off") => set(false).unwrap_or_else(|e| fail(e)),
        Some("status") | None => {
            println!("gaming mode is {}", if status() { "on" } else { "off" })
        }
        Some("run") if args.len() > 2 => {
            let was = status();
            set(true).unwrap_or_else(|e| fail(e));
            let code = Command::new(&args[2])
                .args(&args[3..])
                .status()
                .map(|s| s.code().unwrap_or(1))
                .unwrap_or_else(|e| {
                    eprintln!("segos-gamemode: {}: {e}", args[2]);
                    127
                });
            if !was {
                let _ = set(false);
            }
            std::process::exit(code);
        }
        _ => {
            eprintln!("usage: segos-gamemode on | off | status | run COMMAND...");
            std::process::exit(2);
        }
    }
}
