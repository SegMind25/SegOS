//! Tells of a newer SegOS: a thread asks `segos-update --check` now and
//! then, and the panel shows a button while there is one.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What the button starts.
pub const UPDATE: &str = "segterm -e /usr/bin/segos-update --ask";

/// Whether there is one; None if it could not be found out.
fn there_is() -> Option<bool> {
    let o = Command::new("/usr/bin/segos-update")
        .arg("--check")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| says_so(&String::from_utf8_lossy(&o.stdout)))
}

fn says_so(text: &str) -> bool {
    // SegOS's own words, or packages of Artix's: "mesa 1:26.1-1 -> 1:26.2-1".
    let package = |l: &str| l.split(' ').nth(2) == Some("->");
    text.contains(" is there; this is ")
        || text.contains("not finished")
        || text.lines().any(package)
}

/// The Linux edition always can: most of it is Artix's packages.
fn can_update() -> bool {
    ["/etc/segos/update.pub", "/usr/lib/segos/update"]
        .iter()
        .any(|p| Path::new(p).exists())
}

/// Starts looking, if this SegOS can be updated: it is installed and has
/// the key its updates are signed with. Tells `say` after each look.
fn look(mut say: impl FnMut(bool) + Send + 'static) {
    if Path::new("/etc/segos-live").exists() || !can_update() {
        return;
    }
    std::thread::spawn(move || {
        // Not while the desktop and the network start.
        let mut wait = 60;
        loop {
            std::thread::sleep(Duration::from_secs(wait));
            wait = match there_is() {
                Some(yes) => {
                    say(yes);
                    // Soon again if there is one: it may get installed.
                    if yes { 15 * 60 } else { 6 * 3600 }
                }
                None => 30 * 60,
            };
        }
    });
}

/// Keeps `new` as it is.
pub fn watch(new: &Arc<AtomicBool>) {
    let new = new.clone();
    look(move |yes| new.store(yes, Ordering::Relaxed));
}

/// Calls `tell` when there are updates where there were none.
pub fn when_new(tell: impl Fn() + Send + 'static) {
    let mut before = false;
    look(move |yes| {
        if yes && !before {
            tell();
        }
        before = yes;
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_the_updater_says() {
        assert!(super::says_so("mesa 1:26.1.0-1 -> 1:26.2.0-1\n"));
        assert!(super::says_so("SegOS version 5 is there; this is 4\n"));
        assert!(!super::says_so("SegOS is up to date (version 5)\n"));
    }
}
