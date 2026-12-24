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
/// Makes a laptop's screen a step brighter or darker, never dark.
pub fn light(brighter: bool) -> std::io::Result<()> {
    for e in std::fs::read_dir("/sys/class/backlight")? {
        let dir = e?.path();
        let read = |name: &str| -> std::io::Result<i64> {
            let text = std::fs::read_to_string(dir.join(name))?;
            text.trim().parse().map_err(std::io::Error::other)
        };
        let to = light_step(read("brightness")?, read("max_brightness")?, brighter);
        std::fs::write(dir.join("brightness"), to.to_string())?;
    }
    Ok(())
}

/// The next of twenty steps, no less than the first of them.
fn light_step(now: i64, most: i64, brighter: bool) -> i64 {
    let step = (most / 20).max(1);
    let to = if brighter { now + step } else { now - step };
    to.clamp(step, most.max(step))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_never_goes_dark() {
        assert_eq!(light_step(500, 1000, true), 550);
        assert_eq!(light_step(60, 1000, false), 50);
        assert_eq!(light_step(50, 1000, false), 50);
        assert_eq!(light_step(990, 1000, true), 1000);
        assert_eq!(light_step(1, 7, false), 1);
    }
}
