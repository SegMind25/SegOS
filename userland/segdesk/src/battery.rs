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
        // (Where there was none at the start, there will be none.)
        let wait = Duration::from_secs(if self.now.is_some() { 10 } else { 3600 });
        if self.looked.is_some_and(|t| t.elapsed() < wait) {
            return false;
        }
        self.looked = Some(Instant::now());
        let new = read("/sys/class/power_supply/BAT0");
        std::mem::replace(&mut self.now, new) != new
    }

    pub fn now(&self) -> Option<Charge> {
        self.now
    }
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
