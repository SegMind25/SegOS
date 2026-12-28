//! Programs' own icons, found by name in the icon themes and read by a
//! thread of their own: the desktop never waits for them.

use crate::image::{Image, read, scale};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
        Pictures::from(0, wake)
    }

    /// Pictures that were made for at least `least` pixels: themes' smaller
    /// ones are signs in one colour, for bars of KDE's own programs.
    pub fn from(least: i32, wake: impl Fn() + Send + 'static) -> Pictures {
        let (ask, asked) = channel::<Key>();
        let found = Found::default();
        let to = found.clone();
        std::thread::spawn(move || {
            let mut shelf = Shelf::default();
            for key in asked {
                // (Programs come, and another theme may be chosen.)
                if (shelf.made).is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
                    shelf = Shelf::make();
                    shelf.least = least;
                }
                // (A broken picture is only not shown.)
                let i = std::panic::catch_unwind(|| load(&shelf, &key.0, key.1));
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

/// Icons' names may end in these, in the order that is best.
const ENDS: [&str; 4] = ["png", "svg", "svgz", "xpm"];
/// Always looked through, after the user's own theme.
const THEMES: [&str; 3] = ["breeze", "hicolor", "Adwaita"];

/// A directory of a theme, with icons of one size.
struct Dir {
    at: PathBuf,
    /// 0 for those that are drawn, and fit all sizes.
    size: i32,
    /// Programs' own, not signs of another kind with the same name.
    apps: bool,
    symbols: bool,
}

/// Where icons are, found once in a while: each theme's directories.
#[derive(Default)]
pub struct Shelf {
    themes: Vec<Vec<Dir>>,
    loose: Vec<PathBuf>,
    made: Option<Instant>,
    least: i32,
}

/// The value of `key` in the part `[part]` of a file.
fn value(text: &str, part: &str, key: &str) -> Option<String> {
    let mut on = false;
    text.lines().map(str::trim).find_map(|l| {
        if l.starts_with('[') {
            on = l.trim_matches(['[', ']']) == part;
        }
        let (k, v) = l.split_once('=').filter(|_| on)?;
        (k.trim() == key && !v.trim().is_empty()).then(|| v.trim().to_string())
    })
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// The icon theme that is chosen in KDE's settings, or that the look has.
fn chosen() -> Option<String> {
    let own = std::env::var("XDG_CONFIG_HOME").unwrap_or(format!("{}/.config", home()));
    let all = std::env::var("XDG_CONFIG_DIRS").unwrap_or("/etc/xdg".into());
    let dirs = [own.clone(), format!("{own}/kdedefaults")].into_iter();
    dirs.chain(all.split(':').map(String::from)).find_map(|d| {
        let text = std::fs::read_to_string(format!("{d}/kdeglobals")).ok()?;
        value(&text, "Icons", "Theme")
    })
}

fn listed(dir: &Path) -> Vec<(String, PathBuf)> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
    all.filter_map(|f| Some((f.file_name().into_string().ok()?, f.path())))
        .filter(|(_, p)| p.is_dir())
        .collect()
}

/// The directories of the theme at `root`. Themes have them as 48x48/apps,
/// apps/48, 48x48@2/apps, scalable/apps...
fn dirs(root: &Path) -> Vec<Dir> {
    let mut out = Vec::new();
    for (a, first) in listed(root) {
        for (b, at) in listed(&first).into_iter().chain([(String::new(), first)]) {
            let number = |s: &str| {
                let n = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
                let twice = 1 + s.ends_with("@2x") as i32 + s.ends_with("@2") as i32;
                s[..n].parse::<i32>().ok().map(|n| n.min(4096) * twice)
            };
            let has = |w: &str| a == w || b == w;
            out.push(Dir {
                size: number(&a).or(number(&b)).unwrap_or(0),
                apps: has("apps"),
                symbols: has("symbolic"),
                at,
            });
        }
    }
    out
}

impl Shelf {
    pub fn make() -> Shelf {
        let data = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
        let own = [
            ".icons",
            ".local/share/icons",
            ".local/share/flatpak/exports/share/icons",
        ];
        let mut roots: Vec<PathBuf> = own.iter().map(|d| Path::new(&home()).join(d)).collect();
        let shared = data.split(':').filter(|d| d.starts_with('/'));
        let always = [
            "/usr/local/share",
            "/usr/share",
            "/var/lib/flatpak/exports/share",
        ];
        for d in shared.chain(always).map(|d| Path::new(d).join("icons")) {
            if !roots.contains(&d) {
                roots.push(d);
            }
        }
        // The chosen theme, those that it builds on, and the usual ones.
        let mut names: Vec<String> = chosen().into_iter().collect();
        let mut i = 0;
        while i < names.len() && names.len() < 20 {
            let index =
                |r: &PathBuf| std::fs::read_to_string(r.join(&names[i]).join("index.theme"));
            let text = roots.iter().find_map(|r| index(r).ok()).unwrap_or_default();
            let on = value(&text, "Icon Theme", "Inherits").unwrap_or_default();
            for n in on.split(',').map(str::trim) {
                if !n.is_empty() && !names.iter().any(|m| m == n) {
                    names.push(n.into());
                }
            }
            i += 1;
        }
        // (hicolor is where programs put their own: after the themes.)
        names.retain(|n| !THEMES.contains(&n.as_str()) || n == "breeze");
        names.extend(THEMES.map(String::from));
        let mut seen = std::collections::HashSet::new();
        names.retain(|n| !n.contains('/') && seen.insert(n.clone()));
        let themes = names
            .iter()
            .map(|n| roots.iter().flat_map(|r| dirs(&r.join(n))).collect())
            .collect();
        let mut loose = roots;
        loose.extend([
            "/usr/share/pixmaps".into(),
            "/usr/local/share/pixmaps".into(),
        ]);
        Shelf {
            themes,
            loose,
            made: Some(Instant::now()),
            least: 0,
        }
    }

    /// The files that may be the picture `name`, the best first.
    fn find(&self, name: &str, size: i32) -> Vec<PathBuf> {
        let size = size.max(self.least);
        let mut out = Vec::new();
        let ends = |d: &Path| {
            let all = ENDS.iter().map(|e| d.join(format!("{name}.{e}")));
            all.filter(|f| f.is_file()).collect::<Vec<_>>()
        };
        for t in &self.themes {
            let mut here: Vec<(bool, bool, i32, PathBuf)> = Vec::new();
            for d in t {
                // At least as large as it is shown, else drawn, else the
                // next smaller one.
                let fits = match d.size {
                    0 => 5000,
                    s if s >= size => s - size,
                    s => 10_000 - s,
                };
                let all = ends(&d.at).into_iter();
                here.extend(all.map(|f| (d.symbols, !d.apps, fits, f)));
            }
            here.sort();
            out.extend(here.into_iter().map(|h| h.3));
        }
        out.extend(self.loose.iter().flat_map(|d| ends(d)));
        out
    }
}

/// What a picture may be called, too: programs do not always name theirs as
/// the file is, nor themselves as their icon.
fn names(name: &str) -> Vec<String> {
    let mut name = name;
    if let Some((n, e)) = name.rsplit_once('.')
        && (ENDS.contains(&e) || e == "ico")
    {
        name = n;
    }
    let low = name.to_lowercase();
    let mut out = vec![name.to_string(), low.clone(), low.replace(' ', "-")];
    // org.gnome.Calculator
    if low.matches('.').count() >= 2 {
        out.extend(low.rsplit('.').next().map(String::from));
    }
    // "chromium-browser" is "chromium".
    let mut short = low.as_str();
    while let Some((s, _)) = short.rsplit_once('-').filter(|s| s.0.len() > 2) {
        out.push(s.into());
        short = s;
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|n| !n.is_empty() && !n.contains('/') && seen.insert(n.clone()));
    out
}

pub fn load(shelf: &Shelf, name: &str, size: i32) -> Option<Image> {
    let mut name = name;
    if name.starts_with('/') {
        if let Some(i) = open(Path::new(name), size) {
            return Some(i);
        }
        name = Path::new(name).file_name()?.to_str()?;
    }
    names(name)
        .iter()
        .find_map(|n| shelf.find(n, size).iter().find_map(|f| open(f, size)))
}

/// The picture in a file, whatever it is called.
fn open(file: &Path, size: i32) -> Option<Image> {
    let d = std::fs::read(file).ok()?;
    let whole = read(&d).or_else(|| read(&drawn(file, size)?))?;
    let most = whole.w.max(whole.h).max(1);
    let (w, h) = (whole.w * size / most, whole.h * size / most);
    Some(scale(&whole, w, h))
}

/// The largest picture among those that KWin sends of a window: Qt's way to
/// store icons, with PNGs in it. (None of one that it knows only by name.)
pub fn of_window(d: &[u8], size: i32) -> Option<Image> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut best: Option<Image> = None;
    let mut at = 0;
    while let Some(i) = d[at..].windows(8).position(|w| w == PNG) {
        at += i;
        if let Some(p) = read(&d[at..])
            && best.as_ref().is_none_or(|b| b.w < p.w)
        {
            best = Some(p);
        }
        at += 8;
    }
    let i = best?;
    let most = i.w.max(i.h).max(1);
    if most <= size {
        return Some(i);
    }
    Some(scale(&i, i.w * size / most, i.h * size / most))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_names() {
        assert_eq!(names("Foo.png"), ["Foo", "foo"]);
        assert_eq!(
            names("org.gnome.Calculator"),
            ["org.gnome.Calculator", "org.gnome.calculator", "calculator"]
        );
        assert_eq!(names("chromium-browser"), ["chromium-browser", "chromium"]);
        // (Numbers of versions are none of a file's kind.)
        assert_eq!(names("blender-4.2")[0], "blender-4.2");
    }

    #[test]
    fn themes_of_all_shapes() {
        let root = std::env::temp_dir().join(format!("segicons-{}", std::process::id()));
        let png = crate::png::encode(2, 2, &[0xffff_0000; 4]);
        for d in ["48x48/apps", "apps/22", "256x256@2/apps", "scalable/apps"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("a.png"), &png).unwrap();
        }
        let shelf = Shelf {
            themes: vec![dirs(&root)],
            ..Shelf::default()
        };
        let first = |size| {
            let f = shelf.find("a", size)[0].clone();
            f.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(first(22), "apps/22/a.png");
        assert_eq!(first(28), "48x48/apps/a.png");
        assert_eq!(first(66), "256x256@2/apps/a.png");
        let i = load(&shelf, "/gone/A.svg", 6).unwrap();
        assert_eq!((i.w, i.h, i.px[0]), (6, 6, 0xffff_0000));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn of_a_window() {
        let mut d = b"QPixmapIconEngine".to_vec();
        d.extend(crate::png::encode(1, 1, &[0xff00_0000]));
        d.extend([9; 7]);
        d.extend(crate::png::encode(4, 4, &[0xffff_ffff; 16]));
        let i = of_window(&d, 32).unwrap();
        assert_eq!((i.w, i.px[0]), (4, 0xffff_ffff));
        assert!(of_window(b"KIconEngine: wine", 32).is_none());
    }
}
