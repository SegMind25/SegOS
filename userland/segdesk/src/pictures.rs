//! Programs' own icons, found by name in the icon themes and read by a
//! thread of their own: the desktop never waits for them.

use crate::image::{Image, read, scale};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

type Key = (String, i32);
/// None for one that is asked for, or not there.
type Found = Arc<Mutex<HashMap<Key, Option<Arc<Image>>>>>;

pub struct Pictures {
    found: Found,
    ask: Sender<Key>,
}

impl Pictures {
    /// `wake` is called when another one is there.
    pub fn new(wake: impl Fn() + Send + 'static) -> Pictures {
        let (ask, asked) = channel::<Key>();
        let found = Found::default();
        let to = found.clone();
        std::thread::spawn(move || {
            for key in asked {
                // (A broken picture is only not shown.)
                let i = std::panic::catch_unwind(|| load(&key.0, key.1));
                if let Ok(Some(i)) = i {
                    to.lock().unwrap().insert(key, Some(Arc::new(i)));
                    wake();
                }
            }
        });
        Pictures { found, ask }
    }

    /// The icon called `name`, `size` pixels square, if it is there yet.
    pub fn get(&self, name: &str, size: i32) -> Option<Arc<Image>> {
        if name.is_empty() {
            return None;
        }
        let key = (name.to_string(), size);
        let mut all = self.found.lock().unwrap();
        if let Some(i) = all.get(&key) {
            return i.clone();
        }
        all.insert(key.clone(), None);
        let _ = self.ask.send(key);
        None
    }

    /// Looks again for those that were not there.
    pub fn again(&self) {
        self.found.lock().unwrap().retain(|_, i| i.is_some());
    }
}

/// Where the picture called `name` may be, the best first.
fn places(name: &str, size: i32) -> Vec<PathBuf> {
    if name.starts_with('/') {
        return vec![name.into()];
    }
    let name = name.trim_end_matches(".png").trim_end_matches(".svg");
    let home = std::env::var("HOME").unwrap_or_default();
    let roots = [
        format!("{home}/.local/share"),
        format!("{home}/.local/share/flatpak/exports/share"),
        "/usr/local/share".into(),
        "/usr/share".into(),
        "/var/lib/flatpak/exports/share".into(),
    ];
    // At least as large as it is shown, and then the next smaller ones.
    let mut sizes = vec![16, 22, 24, 32, 48, 64, 96, 128, 256, 512];
    sizes.sort_by_key(|&s| if s >= size { s } else { 10_000 - s });
    let mut out = Vec::new();
    for theme in ["hicolor", "Adwaita", "breeze"] {
        for r in &roots {
            for s in &sizes {
                out.push(format!("{r}/icons/{theme}/{s}x{s}/apps/{name}.png"));
            }
            out.push(format!("{r}/icons/{theme}/scalable/apps/{name}.svg"));
        }
    }
    // (Breeze has them the other way round, and what KDE's programs name.)
    for kind in ["apps", "status", "devices", "actions", "categories"] {
        for s in [48, 64, 32, 24, 22, 16] {
            out.push(format!("/usr/share/icons/breeze/{kind}/{s}/{name}.svg"));
        }
    }
    for end in ["png", "svg"] {
        out.push(format!("/usr/share/pixmaps/{name}.{end}"));
    }
    out.into_iter().map(Into::into).collect()
}

fn load(name: &str, size: i32) -> Option<Image> {
    let file = places(name, size).into_iter().find(|f| f.exists())?;
    let whole = if file.extension().is_some_and(|e| e == "svg") {
        read(&drawn(&file, size)?)?
    } else {
        read(&std::fs::read(&file).ok()?)?
    };
    let most = whole.w.max(whole.h).max(1);
    let (w, h) = (whole.w * size / most, whole.h * size / most);
    Some(scale(&whole, w, h))
}

/// A drawing as a PNG: by librsvg's program, which GTK's programs bring.
fn drawn(file: &Path, size: i32) -> Option<Vec<u8>> {
    let size = size.to_string();
    let o = std::process::Command::new("rsvg-convert")
        .args(["-w", &size, "-h", &size, "-a", "-f", "png"])
        .arg(file)
        .output()
        .ok()?;
    o.status.success().then_some(o.stdout)
}
