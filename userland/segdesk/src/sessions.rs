//! The desktops one can log in to: those that packages bring (Plasma, Xfce,
//! Sway...), each a `.desktop` file. The Linux edition's is SegOS Light, with
//! the whole Plasma beside it; SegOS's own is that of the edition with SegOS's kernel, and only here where there
//! are neither. The login screen
//! starts the one that a user chose, there or in the settings.

use crate::apps::entry;
use std::path::{Path, PathBuf};

pub const OWN: &str = "segos";

/// KDE's whole desktop.
const PLASMA: &str = "plasma";

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub exec: String,
    /// It draws on an X server, not by itself.
    pub x11: bool,
}

const PLACES: [(&str, bool); 2] = [
    ("/usr/share/wayland-sessions", false),
    ("/usr/share/xsessions", true),
];

/// One of them that can be added, with `segos-desktop`.
pub struct Offer {
    /// What `segos-desktop` calls it.
    pub id: &'static str,
    pub name: &'static str,
    pub text: &'static str,
    /// Its `.desktop` files begin with this.
    pub file: &'static str,
}

pub const OFFERS: [Offer; 7] = [
    Offer {
        id: "cosmic",
        name: "COSMIC",
        text: "A whole desktop written in Rust, much like Plasma. About 800 MB.",
        file: "cosmic",
    },
    Offer {
        id: "hyprland",
        name: "Hyprland",
        text: "Windows in tiles, with smooth movement. About 500 MB.",
        file: "hyprland",
    },
    Offer {
        id: "niri",
        name: "niri",
        text: "Tiles in a row that scrolls, written in Rust. About 400 MB.",
        file: "niri",
    },
    Offer {
        id: "xfce",
        name: "Xfce",
        text: "Simple and light, for older computers too. About 400 MB.",
        file: "xfce",
    },
    Offer {
        id: "lxqt",
        name: "LXQt",
        text: "The lightest of the usual ones. About 300 MB.",
        file: "lxqt",
    },
    Offer {
        id: "gnome",
        name: "GNOME",
        text: "One thing at a time, for touch pads. About 1.5 GB.",
        file: "gnome",
    },
    Offer {
        id: "sway",
        name: "Sway",
        text: "Windows in tiles, all with the keyboard. About 200 MB.",
        file: "sway",
    },
];

fn read(id: &str, text: &str, x11: bool) -> Option<Session> {
    let e = entry(text);
    let get = |k: &str| e.get(k).copied().unwrap_or("");
    let hidden = |k: &str| get(k).eq_ignore_ascii_case("true");
    let good = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if hidden("Hidden") || hidden("NoDisplay") || get("Exec").is_empty() || !good {
        return None;
    }
    let name = match get("Name") {
        "" => id,
        n => n,
    };
    Some(Session {
        id: id.into(),
        name: name.into(),
        exec: get("Exec").into(),
        x11,
    })
}

/// All that are here, the usual one first.
pub fn all() -> Vec<Session> {
    let mut out = vec![Session {
        id: OWN.into(),
        name: "SegOS".into(),
        exec: String::new(),
        x11: false,
    }];
    for (dir, x11) in PLACES {
        // (X11's need a server.)
        if x11 && !Path::new("/usr/bin/startx").exists() {
            continue;
        }
        let mut here: Vec<Session> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|f| {
                let name = f.file_name().into_string().ok()?;
                let id = name.strip_suffix(".desktop")?;
                read(id, &std::fs::read_to_string(f.path()).ok()?, x11)
            })
            .collect();
        here.sort_by(|a, b| a.name.cmp(&b.name));
        for s in here {
            if !out.iter().any(|o| o.id == s.id) {
                out.push(s);
            }
        }
    }
    usual_first(out)
}

/// SegOS Light goes before the others, and then Plasma; they replace SegOS's
/// own.
fn usual_first(mut all: Vec<Session>) -> Vec<Session> {
    for id in [PLASMA, LIGHT] {
        if let Some(i) = all.iter().position(|s| s.id == id) {
            let mut s = all.remove(i);
            if id == PLASMA {
                s.name = "KDE Plasma".into();
            }
            all.retain(|s| s.id != OWN);
            all.insert(0, s);
        }
    }
    all
}

fn file(home: &str) -> PathBuf {
    Path::new(home).join(".config/segdesk/session")
}

/// The one that the user with this home chose; the usual one if they did
/// not, or if it is gone.
pub fn chosen(home: &str) -> String {
    let all = all();
    let id = wanted(home);
    let known = all.iter().find(|s| s.id == id).unwrap_or(&all[0]);
    known.id.clone()
}

fn wanted(home: &str) -> String {
    // (Only compared with the names there are, whatever the file is.)
    let text = std::fs::read_to_string(file(home)).unwrap_or_default();
    match text.trim() {
        "" => OWN.into(),
        id => id.chars().take(80).collect(),
    }
}

pub fn choose(home: &str, id: &str) -> std::io::Result<()> {
    let f = file(home);
    std::fs::create_dir_all(f.parent().unwrap_or(Path::new("/")))?;
    std::fs::write(f, format!("{id}\n"))
}

/// KWin with our own taskbar (see session.rs).
pub const LIGHT: &str = "segos-light";
/// What only that one has: keys, and services it goes without. (The bus
/// looks here too, so it is set before that starts.)
pub const LIGHT_DATA: &str = "/usr/share/segos/light:/usr/local/share:/usr/share";

impl Session {
    /// The shell's command that starts it, in a login shell of the user.
    pub fn command(&self) -> String {
        const LOG: &str = "> \"$XDG_RUNTIME_DIR/desktop.log\" 2>&1";
        const LAYOUTS: &str = "/usr/lib/segos/layouts";
        // (Sound, and Plasma's settings.)
        const AROUND: &str = "/usr/bin/segos-session";
        let quoted = self.exec.replace('\'', "'\\''");
        match (self.id.as_str(), self.x11) {
            (OWN, _) => "exec /usr/bin/segdesk > \"$XDG_RUNTIME_DIR/segdesk.log\" 2>&1".to_string(),
            (_, false) => {
                format!(
                    "exec dbus-run-session -- /bin/sh -c \
                     '[ ! -r {LAYOUTS} ] || . {LAYOUTS}; exec {AROUND} {quoted}' {LOG}"
                )
            }
            // (startx takes the bus along itself.)
            (_, true) => format!(
                "exec startx /bin/sh -c 'exec dbus-run-session -- {AROUND} {quoted}' -- :9 vt7 -keeptty {LOG}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions() {
        let t = "[Desktop Entry]\nName=Xfce Session\nExec=startxfce4\nType=Application\n";
        let s = read("xfce", t, true).unwrap();
        assert_eq!(s.name, "Xfce Session");
        assert!(s.command().contains("startxfce4' -- :9 vt7"));
        assert_eq!(read("a b", t, false), None);
        assert_eq!(read("x", &format!("{t}Hidden=true\n"), false), None);
        let plasma = Session {
            id: "plasma".into(),
            ..s.clone()
        };
        let own = Session {
            id: OWN.into(),
            ..s.clone()
        };
        let ids = |v| usual_first(v).into_iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(
            ids(vec![own.clone(), s.clone(), plasma.clone()]),
            ["plasma", "xfce"]
        );
        let light = Session {
            id: LIGHT.into(),
            ..s.clone()
        };
        assert_eq!(
            ids(vec![own.clone(), plasma, light, s.clone()]),
            [LIGHT, "plasma", "xfce"]
        );
        assert_eq!(ids(vec![own, s]), [OWN, "xfce"]);
        assert_eq!(chosen("/nowhere"), OWN);
    }
}
