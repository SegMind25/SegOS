//! The settings' pages for Wi-Fi and Bluetooth: what is near, and joining
//! it. NetworkManager and BlueZ do the work, through nmcli and
//! bluetoothctl; a thread waits for them.

use crate::gfx::Rect;
use crate::knobs::{output, parts};
use crate::settings::Column;
use crate::ui::{Field, Look, Ui, code};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A Wi-Fi network near here.
#[derive(Clone, Debug, PartialEq)]
struct Network {
    ssid: String,
    /// 0 to 100.
    signal: u32,
    /// It wants a password; or more than that, as a school's does.
    locked: bool,
    company: bool,
    joined: bool,
    /// Its password is saved.
    known: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Device {
    address: String,
    name: String,
    paired: bool,
    connected: bool,
}

#[derive(Default)]
struct Near {
    /// Whether it is on; None without a card.
    wifi: Option<bool>,
    /// Why there is none, if that can be told.
    why: String,
    networks: Vec<Network>,
    bluetooth: Option<bool>,
    devices: Vec<Device>,
    /// What is being done, and how the last thing ended.
    busy: Option<String>,
    failed: Option<String>,
}

#[derive(Default)]
pub struct Radio {
    near: Arc<Mutex<Near>>,
    /// When was last looked, at Wi-Fi and at Bluetooth.
    looked: [Option<Instant>; 2],
    /// The network whose password is asked for.
    password: Option<(String, Field)>,
    show: bool,
}

/// The networks of `nmcli -t -f IN-USE,SIGNAL,SECURITY,SSID dev wifi`, the
/// strongest of each name.
fn networks_of(list: &str, known: &[String]) -> Vec<Network> {
    let mut out: Vec<Network> = Vec::new();
    for l in list.lines() {
        let p = parts(l);
        let [used, signal, security, ssid] = &p[..] else {
            continue;
        };
        if ssid.is_empty() {
            continue;
        }
        let new = Network {
            ssid: ssid.clone(),
            signal: signal.parse().unwrap_or(0),
            locked: !matches!(security.as_str(), "" | "--"),
            company: security.contains("802.1X"),
            joined: used == "*",
            known: known.contains(ssid),
        };
        match out.iter_mut().find(|n| n.ssid == new.ssid) {
            Some(n) => {
                n.joined |= new.joined;
                n.signal = n.signal.max(new.signal);
            }
            None => out.push(new),
        }
    }
    out.sort_by_key(|n| (!n.joined, !n.known, 100 - n.signal.min(100)));
    out
}

/// "Device AA:BB:CC:DD:EE:FF Its name" of bluetoothctl.
fn devices_of(list: &str) -> Vec<(String, String)> {
    let one = |l: &str| {
        let (address, name) = l.trim().strip_prefix("Device ")?.split_once(' ')?;
        // (One without a name says its address again.)
        let plain = name.replace('-', ":") == address;
        (!plain).then(|| (address.to_string(), name.to_string()))
    };
    list.lines().filter_map(one).collect()
}

fn bluetoothctl(args: &[&str]) -> String {
    let all = [&["8", "bluetoothctl"], args].concat();
    output("timeout", &all).unwrap_or_default()
}

fn why_no_wifi() -> String {
    let there = |f: &str| std::path::Path::new(f).exists();
    let radio = std::fs::read_dir("/sys/class/ieee80211");
    if output("nmcli", &["-v"]).is_none() {
        "NetworkManager is not here."
    } else if output("nmcli", &["-t", "-f", "RUNNING", "general"]).is_none() {
        "NetworkManager is not running."
    } else if radio.is_ok_and(|mut r| r.next().is_some()) {
        if there("/usr/lib/iwd/iwd") && output("pidof", &["iwd"]).is_none() {
            "There is a card, but its service (iwd) is not running."
        } else {
            "There is a card, but NetworkManager cannot use it yet."
        }
    } else {
        "This computer has no Wi-Fi card that Linux knows."
    }
    .into()
}

fn look_wifi(near: &Mutex<Near>) {
    let args = ["-t", "-f", "TYPE,STATE,CONNECTION", "device"];
    let devices = output("nmcli", &args).unwrap_or_default();
    let states: Vec<_> = devices.lines().map(parts).collect();
    let there = states.iter().any(|p| p[0] == "wifi");
    let on = output("nmcli", &["radio", "wifi"]).is_some_and(|o| o.trim() == "enabled");
    // Unavailable though it is on: its service is missing.
    let dead = |p: &Vec<String>| p[0] == "wifi" && p.get(1).is_some_and(|s| s == "unavailable");
    let works = there && !(on && states.iter().any(dead));
    let why = if works { String::new() } else { why_no_wifi() };
    let mut networks = Vec::new();
    if works && on {
        let known = output("nmcli", &["-t", "-f", "TYPE,NAME", "connection"]);
        let known: Vec<String> = known
            .unwrap_or_default()
            .lines()
            .map(parts)
            .filter(|p| p[0].contains("wireless"))
            .filter_map(|p| p.get(1).cloned())
            .collect();
        let fields = "IN-USE,SIGNAL,SECURITY,SSID";
        let list = output("nmcli", &["-t", "-f", fields, "device", "wifi", "list"]);
        networks = networks_of(&list.unwrap_or_default(), &known);
    }
    let mut n = near.lock().unwrap();
    (n.wifi, n.why, n.networks) = (works.then_some(on), why, networks);
}

fn look_bluetooth(near: &Mutex<Near>) {
    let on = crate::knobs::bluetooth();
    let mut devices = Vec::new();
    if on == Some(true) {
        // Looks around for a while.
        let _ = output(
            "timeout",
            &["8", "bluetoothctl", "--timeout", "5", "scan", "on"],
        );
        let paired = devices_of(&bluetoothctl(&["devices", "Paired"]));
        let connected = devices_of(&bluetoothctl(&["devices", "Connected"]));
        for d in devices_of(&bluetoothctl(&["devices"])) {
            devices.push(Device {
                paired: paired.contains(&d),
                connected: connected.contains(&d),
                address: d.0,
                name: d.1,
            });
        }
        devices.sort_by_key(|d| (!d.connected, !d.paired, d.name.to_lowercase()));
    }
    let mut n = near.lock().unwrap();
    (n.bluetooth, n.devices) = (on, devices);
}

/// Joins a network; the password goes in where no list of programs shows
/// it.
fn join(ssid: &str, password: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    let mut c = Command::new("nmcli");
    c.env("LC_ALL", "C");
    if password.is_some() {
        c.arg("--ask");
    }
    c.args(["--wait", "40", "device", "wifi", "connect", ssid]);
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let (Some(p), Some(mut i)) = (password, child.stdin.take()) {
        let _ = writeln!(i, "{p}");
    }
    let o = child.wait_with_output().map_err(|e| e.to_string())?;
    if o.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    // What it saved with a wrong password would be tried for ever.
    if password.is_some() {
        output("nmcli", &["connection", "delete", "id", ssid]);
    }
    Err(plainly(&said))
}

/// NetworkManager's words, in ours where they are known.
fn plainly(said: &str) -> String {
    let said = said.trim().trim_start_matches("Error: ");
    if said.contains("Secrets were required") || said.contains("(7)") {
        "The password is not right.".into()
    } else if said.contains("No network with SSID") {
        "The network is no longer in reach.".into()
    } else if said.is_empty() {
        "NetworkManager did not say why.".into()
    } else {
        said.into()
    }
}

impl Radio {
    /// Does `f` in a thread, and says `what` meanwhile; then looks again.
    fn work(&mut self, what: String, f: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let near = self.near.clone();
        near.lock().unwrap().busy = Some(what);
        std::thread::spawn(move || {
            let r = f();
            look_wifi(&near);
            let on = crate::knobs::bluetooth();
            let mut n = near.lock().unwrap();
            n.bluetooth = on;
            n.busy = None;
            n.failed = r.err();
        });
        self.looked[1] = None;
    }

    /// Looks around every now and then, while a page is open.
    fn look(&mut self, i: usize, f: fn(&Mutex<Near>)) {
        let pause = Duration::from_secs(12);
        if self.looked[i].is_none_or(|t| t.elapsed() > pause) {
            self.looked[i] = Some(Instant::now());
            let near = self.near.clone();
            std::thread::spawn(move || f(&near));
        }
    }

    fn says(&self, ui: &mut Ui, c: &mut Column) {
        let (busy, failed) = {
            let n = self.near.lock().unwrap();
            (n.busy.clone(), n.failed.clone())
        };
        if let Some(b) = busy {
            c.line(ui, &b, "One moment...", 0);
        } else if let Some(f) = failed {
            let r = c.line(ui, "That did not work", &f, 60);
            if ui.button(Rect::new(r.x, r.y + 14, r.w, 30), "OK", Look::Plain) {
                self.near.lock().unwrap().failed = None;
            }
        }
    }

    pub fn wifi(&mut self, ui: &mut Ui, c: &mut Column) {
        self.look(0, look_wifi);
        let (on, why, networks, busy) = {
            let n = self.near.lock().unwrap();
            (n.wifi, n.why.clone(), n.networks.clone(), n.busy.is_some())
        };
        let Some(on) = on else {
            let why = if why.is_empty() { "Looking..." } else { &why };
            c.line(ui, "Wi-Fi", why, 0);
            return;
        };
        let text = if on {
            "Looks for networks near here."
        } else {
            "Off"
        };
        let r = c.line(ui, "Wi-Fi", text, 42);
        if ui.toggle(r.x, r.y + 18, on) {
            let to = if on { "off" } else { "on" };
            self.near.lock().unwrap().wifi = Some(!on);
            self.work(format!("Turning Wi-Fi {to}"), move || {
                output("nmcli", &["radio", "wifi", to]);
                Ok(())
            });
        }
        self.says(ui, c);
        for n in &networks {
            let mut text = format!("Signal {} %", n.signal);
            text += if n.locked {
                ", has a password"
            } else {
                ", open to all"
            };
            if n.joined {
                text = format!("Connected. {text}");
            } else if n.known {
                text += ", known";
            }
            let r = c.line(ui, &n.ssid, &text, 210);
            let button = Rect::new(r.x + 110, r.y + 14, 100, 30);
            let forget = Rect::new(r.x, r.y + 14, 100, 30);
            let ssid = n.ssid.clone();
            if n.known && ui.button(forget, "Forget", Look::Flat) && !busy {
                self.work(format!("Forgetting {ssid}"), move || {
                    output("nmcli", &["connection", "delete", "id", &ssid]);
                    Ok(())
                });
                continue;
            }
            if n.joined {
                if ui.button(button, "Leave", Look::Plain) && !busy {
                    self.work(format!("Leaving {ssid}"), move || {
                        output("nmcli", &["connection", "down", "id", &ssid]);
                        Ok(())
                    });
                }
            } else if ui.button(button, "Connect", Look::Main) && !busy {
                if n.company {
                    // It wants a name, a certificate and more.
                    let _ = crate::ui::start("segterm", &["-e".as_ref(), "nmtui".as_ref()]);
                } else if n.locked && !n.known {
                    self.password = Some((ssid, Field::default()));
                } else {
                    self.work(format!("Connecting to {ssid}"), move || join(&ssid, None));
                }
            }
        }
        if on && networks.is_empty() {
            c.line(
                ui,
                "No network yet",
                "It takes a few seconds to find them.",
                0,
            );
        }
    }

    /// Whether a question covers the window.
    pub fn asks(&self) -> bool {
        self.password.is_some()
    }

    /// Asks for a network's password; true while it does.
    pub fn ask(&mut self, ui: &mut Ui) -> bool {
        let Some((ssid, mut field)) = self.password.take() else {
            return false;
        };
        let t = ui.t;
        let r = Rect::new((ui.w - 420) / 2, (ui.h - 190) / 2, 420, 190);
        ui.canvas()
            .fill(Rect::new(0, 0, 4000, 4000), crate::gfx::rgba(0, 120));
        ui.card(r);
        let (x, w) = (r.x + 20, r.w - 40);
        let title = format!("Password of {ssid}");
        ui.strong(Rect::new(x, r.y + 14, w, 24), 15, &title, t.text);
        ui.focus = 700;
        // Dots, unless it is to be seen.
        let shown = Rect::new(x, r.y + 52, w, 34);
        if self.show {
            ui.field(700, shown, &mut field, "8 letters or more");
        } else {
            let mut dots = Field {
                text: "\u{2022}".repeat(field.text.chars().count()),
                ..field.clone()
            };
            // (The true one takes the keys.)
            let clip = std::mem::replace(&mut ui.clip, Rect::new(0, 0, 0, 0));
            ui.field(700, shown, &mut field, "");
            ui.clip = clip;
            dots.text = "\u{2022}".repeat(field.text.chars().count());
            (dots.cursor, dots.all) = (field.cursor, field.all);
            ui.field(700, shown, &mut dots, "8 letters or more");
        }
        if ui.toggle(x, r.y + 100, self.show) {
            self.show = !self.show;
        }
        ui.label(Rect::new(x + 54, r.y + 100, 200, 22), 12, "Show it", t.text);
        let enter = ui.pressed(code::ENTER) || ui.pressed(code::KPENTER);
        let ok = Rect::new(r.x + r.w - 124, r.y + 142, 104, 32);
        let no = Rect::new(r.x + r.w - 236, r.y + 142, 104, 32);
        if ui.pressed(code::ESC) || ui.button(no, "Cancel", Look::Plain) {
            return true;
        }
        let long = field.text.len() >= 8;
        let look = if long { Look::Main } else { Look::Plain };
        if (ui.button(ok, "Connect", look) || enter) && long {
            let password = field.text;
            self.work(format!("Connecting to {ssid}"), move || {
                join(&ssid, Some(&password))
            });
            return true;
        }
        self.password = Some((ssid, field));
        true
    }

    pub fn bluetooth(&mut self, ui: &mut Ui, c: &mut Column) {
        self.look(1, look_bluetooth);
        let (on, devices, busy) = {
            let n = self.near.lock().unwrap();
            (n.bluetooth, n.devices.clone(), n.busy.is_some())
        };
        let Some(on) = on else {
            let text = "None is found, or its service (bluetoothd) does not run.";
            c.line(ui, "Bluetooth", text, 0);
            return;
        };
        let text = "Have the other device wait to be paired.";
        let r = c.line(ui, "Bluetooth", if on { text } else { "Off" }, 42);
        if ui.toggle(r.x, r.y + 18, on) {
            self.near.lock().unwrap().bluetooth = Some(!on);
            let to = if on { "off" } else { "on" };
            self.work(format!("Turning Bluetooth {to}"), move || {
                crate::knobs::set_bluetooth(!on);
                Ok(())
            });
        }
        self.says(ui, c);
        for d in devices {
            let text = match (d.connected, d.paired) {
                (true, _) => "Connected",
                (_, true) => "Paired",
                _ => "New",
            };
            let r = c.line(ui, &d.name, text, 210);
            let button = Rect::new(r.x + 110, r.y + 14, 100, 30);
            let forget = Rect::new(r.x, r.y + 14, 100, 30);
            let (address, name) = (d.address.clone(), d.name.clone());
            if d.paired && ui.button(forget, "Forget", Look::Flat) && !busy {
                self.work(format!("Forgetting {name}"), move || {
                    bluetoothctl(&["remove", &address]);
                    Ok(())
                });
            } else if d.connected {
                if ui.button(button, "Disconnect", Look::Plain) && !busy {
                    self.work(format!("Leaving {name}"), move || {
                        bluetoothctl(&["disconnect", &address]);
                        Ok(())
                    });
                }
            } else if ui.button(button, "Connect", Look::Main) && !busy {
                let new = !d.paired;
                self.work(format!("Connecting to {name}"), move || pair(&address, new));
            }
        }
    }
}

fn pair(address: &str, new: bool) -> Result<(), String> {
    let run = |args: &[&str]| {
        let all = [&["30", "bluetoothctl"], args].concat();
        output("timeout", &all)
    };
    if new {
        let agent = ["--agent", "NoInputNoOutput", "pair", address];
        run(&agent).ok_or("It could not be paired. Is it waiting for that?")?;
        run(&["trust", address]);
    }
    match run(&["connect", address]) {
        Some(_) => Ok(()),
        None => Err("It does not answer.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks() {
        let list =
            "*:70:WPA2:Home\n :90:WPA2:Home\n :40::Caf\\:e\n :95:WPA2 802.1X:Uni\n :10:WPA1:\n";
        let n = networks_of(list, &["Home".into()]);
        assert_eq!(n.len(), 3);
        assert!(n[0].ssid == "Home" && n[0].joined && n[0].known && n[0].signal == 90);
        assert!(n[1].company && n[1].locked);
        assert!(n[2].ssid == "Caf:e" && !n[2].locked);
    }

    #[test]
    fn devices() {
        let l = "Device AA:BB:CC:DD:EE:FF AA-BB-CC-DD-EE-FF\nDevice 11:22:33:44:55:66 My Buds\n";
        let d = devices_of(l);
        assert_eq!(d, [("11:22:33:44:55:66".into(), "My Buds".into())]);
    }

    #[test]
    fn errors() {
        let e = "Error: Connection activation failed: (7) Secrets were required, but not provided.";
        assert_eq!(plainly(e), "The password is not right.");
    }
}
