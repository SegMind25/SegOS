//! What the quick panel and the settings turn: the volume, the screen's
//! light, Wi-Fi and Bluetooth. A thread asks and tells the programs that
//! know (PipeWire's wpctl, NetworkManager's nmcli, BlueZ's bluetoothctl),
//! so the desktop never waits for them.

use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SINK: &str = "@DEFAULT_AUDIO_SINK@";

#[derive(Clone, Default, Debug, PartialEq)]
pub struct State {
    /// 0 to 1, if there is a sound card.
    pub volume: Option<f32>,
    pub muted: bool,
    pub light: Option<f32>,
    /// Whether it is on, if there is a card for it.
    pub wifi: Option<bool>,
    /// The network it is in.
    pub ssid: Option<String>,
    pub cable: bool,
    pub bluetooth: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Look,
    Volume(f32),
    Muted(bool),
    Light(f32),
    Wifi(bool),
    Bluetooth(bool),
}

/// What a command printed, or None if it failed.
pub fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// "Volume: 0.45 [MUTED]"
fn volume_of(s: &str) -> Option<(f32, bool)> {
    let v = s.split_whitespace().nth(1)?.parse::<f32>().ok()?;
    Some((v.min(1.0), s.contains("MUTED")))
}

/// The volume, and whether it is off.
pub fn volume() -> Option<(f32, bool)> {
    if let Some(s) = output("wpctl", &["get-volume", SINK]) {
        return volume_of(&s);
    }
    let s = output("amixer", &["sget", "Master"])?;
    let (a, b) = s.split_once("%]")?;
    let v: f32 = a.rsplit('[').next()?.parse().ok()?;
    Some((v / 100.0, b.contains("[off]")))
}

pub fn set_volume(v: f32) {
    let level = format!("{:.2}", v.clamp(0.0, 1.0));
    if output("wpctl", &["set-volume", SINK, &level]).is_none() {
        let level = format!("{:.0}%", v * 100.0);
        output("amixer", &["-q", "sset", "Master", &level]);
    }
}

pub fn set_muted(on: bool) {
    if output("wpctl", &["set-mute", SINK, if on { "1" } else { "0" }]).is_none() {
        let to = if on { "mute" } else { "unmute" };
        output("amixer", &["-q", "sset", "Master", to]);
    }
}

/// The parts of a line of `nmcli -t`: a colon in one has a \ before it.
pub fn parts(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ':' => out.push(String::new()),
            '\\' => out.last_mut().unwrap().extend(chars.next()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

/// Whether there is a Wi-Fi card, the network it is in, and a cable.
fn network_of(devices: &str) -> (bool, Option<String>, bool) {
    let (mut card, mut ssid, mut cable) = (false, None, false);
    for l in devices.lines() {
        let p = parts(l);
        let [kind, state, name] = &p[..] else {
            continue;
        };
        let on = state.starts_with("connected");
        match kind.as_str() {
            "wifi" => {
                card = true;
                if on {
                    ssid = Some(name.clone());
                }
            }
            "ethernet" => cable |= on,
            _ => {}
        }
    }
    (card, ssid, cable)
}

pub fn bluetooth() -> Option<bool> {
    // (It would wait for ever for a service that is not there.)
    let any = std::fs::read_dir("/sys/class/bluetooth").ok()?.next();
    any?.ok()?;
    let s = output("timeout", &["3", "bluetoothctl", "show"])?;
    s.contains("Controller").then(|| s.contains("Powered: yes"))
}

pub fn set_bluetooth(on: bool) {
    if on {
        output("rfkill", &["unblock", "bluetooth"]);
    }
    let to = if on { "on" } else { "off" };
    output("timeout", &["5", "bluetoothctl", "power", to]);
}

fn look() -> State {
    let mut s = State {
        light: crate::battery::light_now(),
        bluetooth: bluetooth(),
        ..State::default()
    };
    if let Some((v, muted)) = volume() {
        (s.volume, s.muted) = (Some(v), muted);
    }
    let args = ["-t", "-f", "TYPE,STATE,CONNECTION", "device"];
    if let Some(d) = output("nmcli", &args) {
        let (card, ssid, cable) = network_of(&d);
        (s.ssid, s.cable) = (ssid, cable);
        let on = output("nmcli", &["radio", "wifi"]);
        s.wifi = card.then(|| on.is_some_and(|o| o.trim() == "enabled"));
    }
    s
}

pub struct Knobs {
    now: Arc<Mutex<State>>,
    ask: Sender<Do>,
}

impl Knobs {
    /// `wake` is called when something has changed.
    pub fn new(wake: impl Fn() + Send + 'static) -> Knobs {
        let (ask, asked) = channel();
        let now = Arc::new(Mutex::new(State {
            light: crate::battery::light_now(),
            ..State::default()
        }));
        let to = now.clone();
        std::thread::spawn(move || work(&asked, &to, wake));
        Knobs { now, ask }
    }

    /// Without a thread: nothing is there (the login screen).
    pub fn none() -> Knobs {
        Knobs {
            now: Arc::default(),
            ask: channel().0,
        }
    }

    pub fn now(&self) -> State {
        self.now.lock().unwrap().clone()
    }

    /// Does it soon, and shows it as done at once.
    pub fn go(&self, what: Do) {
        let mut s = self.now.lock().unwrap();
        match what {
            Do::Look => {}
            Do::Volume(v) => (s.volume, s.muted) = (s.volume.map(|_| v), false),
            Do::Muted(m) => s.muted = m,
            Do::Light(v) => s.light = s.light.map(|_| v),
            Do::Wifi(on) => s.wifi = s.wifi.map(|_| on),
            Do::Bluetooth(on) => s.bluetooth = s.bluetooth.map(|_| on),
        }
        let _ = self.ask.send(what);
    }
}

fn work(asked: &Receiver<Do>, to: &Mutex<State>, wake: impl Fn()) {
    let mut next = Some(Do::Look);
    loop {
        // Of many turns of one knob only the last counts.
        let mut todo: Vec<Do> = next.take().into_iter().collect();
        while let Ok(d) = asked.try_recv() {
            todo.retain(|t| std::mem::discriminant(t) != std::mem::discriminant(&d));
            todo.push(d);
        }
        for d in todo {
            match d {
                Do::Look => {}
                Do::Volume(v) => {
                    set_volume(v);
                    set_muted(false);
                }
                Do::Muted(m) => set_muted(m),
                Do::Light(v) => {
                    if let Err(e) = crate::battery::set_light(v) {
                        eprintln!("segdesk: the screen's light: {e}");
                    }
                }
                Do::Wifi(on) => {
                    let to = if on { "on" } else { "off" };
                    output("nmcli", &["radio", "wifi", to]);
                }
                Do::Bluetooth(on) => set_bluetooth(on),
            }
        }
        next = asked.try_recv().ok();
        if next.is_some() {
            // Still being turned: what is shown is newer than an answer.
            continue;
        }
        let new = look();
        next = asked.try_recv().ok();
        if next.is_some() {
            continue;
        }
        let changed = {
            let mut now = to.lock().unwrap();
            let changed = *now != new;
            *now = new;
            changed
        };
        if changed {
            wake();
        }
        next = match asked.recv_timeout(Duration::from_secs(15)) {
            Ok(d) => Some(d),
            Err(RecvTimeoutError::Timeout) => Some(Do::Look),
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_programs_say() {
        assert_eq!(volume_of("Volume: 0.45\n"), Some((0.45, false)));
        assert_eq!(volume_of("Volume: 1.20 [MUTED]\n"), Some((1.0, true)));
        assert_eq!(parts(r"a\:b:c::"), ["a:b", "c", "", ""]);
        let d =
            "wifi:connected:Caf\\:e\nethernet:unavailable:\nloopback:connected (externally):lo\n";
        assert_eq!(network_of(d), (true, Some("Caf:e".into()), false));
        assert_eq!(
            network_of("ethernet:connected:Wired 1\n"),
            (false, None, true)
        );
    }
}
