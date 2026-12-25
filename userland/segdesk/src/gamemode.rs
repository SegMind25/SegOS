//! segos-gamemode: switches SegOS's gaming mode (see the kernel's
//! gaming.rs), like Feral's GameMode on other systems. On the Linux
//! kernel: the processors' speed does not go down between frames. Where the
//! graphics are Intel's, in the processor, both share the power there is, and
//! games mostly wait for the graphics: there the processors only get faster
//! sooner, and do not take it all.
//!
//!     segos-gamemode on | off | status
//!     segos-gamemode run COMMAND...   on while COMMAND runs

use std::process::Command;

const SWITCH: &str = "/proc/sys/kernel/segos_gaming";

/// That it is on, for computers whose governor does not tell.
const ON: &str = "/run/segos-gaming";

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

/// Whether the only graphics are in an Intel processor.
fn shared_power() -> bool {
    let all = std::fs::read_dir("/sys/class/drm").into_iter().flatten();
    let nodes: Vec<_> = (all.flatten().map(|e| e.path()))
        .filter(|p| (p.file_name()).is_some_and(|n| n.to_string_lossy().starts_with("renderD")))
        .collect();
    // (Intel's own are at this place; its cards are elsewhere.)
    let inside = |p: &std::path::PathBuf| {
        std::fs::canonicalize(p.join("device")).is_ok_and(|d| d.ends_with("0000:00:02.0"))
    };
    !nodes.is_empty() && nodes.iter().all(|p| crate::drm::intel(p) && inside(p))
}

fn set(on: bool) -> std::io::Result<()> {
    if !own_kernel() {
        let shared = shared_power();
        for g in governors() {
            let can = g.with_file_name("scaling_available_governors");
            let can = std::fs::read_to_string(can).unwrap_or_default();
            let usual = ["schedutil", "powersave"];
            let which = if on && !shared {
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
            // (Not every processor has it.)
            let hint = g.with_file_name("energy_performance_preference");
            if shared && hint.exists() {
                let which = if on {
                    "balance_performance"
                } else {
                    "balance_power"
                };
                let _ = std::fs::write(hint, which);
            }
        }
        if on {
            std::fs::write(ON, "")?;
        } else {
            let _ = std::fs::remove_file(ON);
        }
        return Ok(());
    }
    std::fs::write(SWITCH, if on { "1\n" } else { "0\n" })
}

pub fn status() -> bool {
    if !own_kernel() {
        if std::path::Path::new(ON).exists() {
            return true;
        }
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
