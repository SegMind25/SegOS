//! The laptop's battery, for the panel (`/sys/class/power_supply`).

use std::fs::read_to_string;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Charge {
    pub percent: u32,
    pub charging: bool,
}

/// The first battery there is, read every ten seconds.
pub struct Battery {
    looked: Option<Instant>,
    now: Option<Charge>,
}

impl Battery {
    pub const fn new() -> Battery {
        Battery {
            looked: None,
            now: None,
        }
    }

    /// Reads it again if it is time; whether it changed.
    pub fn look(&mut self) -> bool {
        // (The kernel may find it only after the desktop has started.)
        let wait = Duration::from_secs(10);
        if self.looked.is_some_and(|t| t.elapsed() < wait) {
            return false;
        }
        self.looked = Some(Instant::now());
        let new = charge();
        std::mem::replace(&mut self.now, new) != new
    }

    pub fn now(&self) -> Option<Charge> {
        self.now
    }
}

/// The first battery's charge, now.
pub fn charge() -> Option<Charge> {
    // By name: that of the machine, not of a mouse or a headset, which
    // say so.
    let own = |d: &std::path::PathBuf| {
        let is = |f: &str, what: &str| read_to_string(d.join(f)).is_ok_and(|s| s.trim() == what);
        is("type", "Battery") && !is("scope", "Device")
    };
    let all = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut all: Vec<_> = all.flatten().map(|e| e.path()).filter(own).collect();
    all.sort();
    all.iter().find_map(|d| read(d.to_str()?))
}

fn read(dir: &str) -> Option<Charge> {
    let get = |f: &str| read_to_string(format!("{dir}/{f}")).ok();
    let percent = get("capacity")?.trim().parse().ok()?;
    let status = get("status")?;
    Some(Charge {
        percent,
        charging: matches!(status.trim(), "Charging" | "Full" | "Not charging"),
    })
}
