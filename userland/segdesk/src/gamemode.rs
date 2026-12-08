//! segos-gamemode: switches SegOS's gaming mode (see the kernel's
//! gaming.rs), like Feral's GameMode on other systems.
//!
//!     segos-gamemode on | off | status
//!     segos-gamemode run COMMAND...   on while COMMAND runs

use std::process::Command;

const SWITCH: &str = "/proc/sys/kernel/segos_gaming";

fn set(on: bool) -> std::io::Result<()> {
    std::fs::write(SWITCH, if on { "1\n" } else { "0\n" })
}

fn status() -> bool {
    std::fs::read_to_string(SWITCH).is_ok_and(|s| s.trim() == "1")
}

pub fn main(args: &[String]) {
    let fail = |e: std::io::Error| -> ! {
        eprintln!("segos-gamemode: {SWITCH}: {e}");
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
