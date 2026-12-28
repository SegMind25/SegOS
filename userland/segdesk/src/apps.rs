//! The launcher's programs: those of `/etc/segdesk/apps` (and, for ones
//! installed with pacman on SegOS's own kernel, `/usr/local/artix/apps`;
//! lines of `name | command | comment`), and every program that brings a
//! `.desktop` file, as all packages of graphical programs do. Also which
//! of them are pinned to the panel.

use crate::desk::App;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const LISTS: [&str; 2] = ["/etc/segdesk/apps", "/usr/local/artix/apps"];

/// Where `.desktop` files are, the user's own first: the first of a name
/// counts.
fn places() -> Vec<PathBuf> {
    let set = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let home = set("HOME").unwrap_or("/root".into());
    let own = set("XDG_DATA_HOME").unwrap_or(format!("{home}/.local/share"));
    let shared = set("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into());
    let mut all = vec![own.clone(), format!("{own}/flatpak/exports/share")];
    all.extend(shared.split(':').map(String::from));
    all.push("/var/lib/flatpak/exports/share".into());
    all.into_iter()
        .map(|d| Path::new(&d).join("applications"))
        .collect()
}

/// When programs were last installed or removed.
pub fn stamp() -> Option<SystemTime> {
    let mut all: Vec<PathBuf> = LISTS.iter().map(Into::into).collect();
    all.extend(places());
    all.iter()
        .filter_map(|f| std::fs::metadata(f).ok()?.modified().ok())
        .max()
}

/// The `[Desktop Entry]` part of a `.desktop` file.
pub(crate) fn entry(text: &str) -> HashMap<&str, &str> {
    let mut on = false;
    let mut out = HashMap::new();
    for l in text.lines().map(str::trim) {
        if l.starts_with('[') {
            on = l == "[Desktop Entry]";
        } else if on
            && !l.starts_with('#')
            && let Some((k, v)) = l.split_once('=')
        {
            out.entry(k.trim_end()).or_insert(v.trim_start());
        }
    }
    out
}

/// The words of an `Exec` line, without the places for files.
fn words(exec: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let (mut word, mut some, mut quoted) = (String::new(), false, false);
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => word.extend(chars.next()),
            '%' => match chars.next() {
                Some('%') => word.push('%'),
                // Files, addresses, the icon, the name: none to give.
                _ => continue,
            },
            c if c.is_whitespace() && !quoted => {
                if some {
                    out.push(std::mem::take(&mut word));
                }
                some = false;
                continue;
            }
            c => word.push(c),
        }
        some = true;
    }
    if some {
        out.push(word);
    }
    out
}

/// A word as the shell takes it.
fn quote(w: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:+,@".contains(c);
    if !w.is_empty() && w.chars().all(plain) {
        w.into()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// The program a command line starts, without its directory.
fn program(cmd: &str) -> String {
    let own = |w: &&String| !w.contains('=') && *w != "env" && *w != "sudo";
    let all = words(cmd);
    let first = all.iter().find(own).map_or("", |s| s.as_str());
    first.rsplit('/').next().unwrap_or("").to_lowercase()
}

fn there(program: &str) -> bool {
    if program.starts_with('/') {
        return Path::new(program).exists();
    }
    let path = std::env::var("PATH").unwrap_or("/usr/local/bin:/usr/bin:/bin".into());
    path.split(':').any(|d| Path::new(d).join(program).exists())
}

/// For those who write programs; they come along with what others need.
const TOOLS: [&str; 10] = [
    "assistant",
    "designer",
    "linguist",
    "lstopo",
    "qdbusviewer",
    "qv4l2",
    "qvidcap",
    "vim",
    "vkcube",
    "vkcubepp",
];

/// A program from its `.desktop` file, unless it does not want to be seen.
fn read(id: &str, text: &str, lang: &str) -> Option<App> {
    let e = entry(text);
    let get = |k: &str| e.get(k).copied().unwrap_or("");
    let yes = |k: &str| get(k).eq_ignore_ascii_case("true");
    if get("Type") != "Application" || yes("NoDisplay") || yes("Hidden") {
        return None;
    }
    // (SegOS Light is KDE to programs, and those for KDE run in it.)
    let here = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let ours = |d: &str| d == "SegOS" || !d.is_empty() && here.split(':').any(|h| h == d);
    let lists = |k: &str| get(k).split(';').any(ours);
    if e.contains_key("OnlyShowIn") && !lists("OnlyShowIn") || lists("NotShowIn") {
        return None;
    }
    let needs = get("TryExec");
    if !needs.is_empty() && !there(needs) {
        return None;
    }
    let mut cmd: Vec<String> = words(get("Exec")).iter().map(|w| quote(w)).collect();
    if cmd.is_empty() {
        return None;
    }
    if yes("Terminal") {
        cmd.splice(0..0, ["segterm".into(), "-e".into()]);
    }
    // In the user's language, if it says it in that.
    let said = |k: &str| {
        let short = lang.split('_').next().unwrap_or("");
        [lang, short]
            .iter()
            .filter(|l| !l.is_empty())
            .find_map(|l| e.get(format!("{k}[{l}]").as_str()))
            .copied()
            .unwrap_or(get(k))
            .to_string()
    };
    let comment = match said("Comment") {
        c if c.is_empty() => said("GenericName"),
        c => c,
    };
    Some(App {
        name: Some(said("Name")).filter(|n| !n.is_empty())?,
        cmd: cmd.join(" "),
        comment,
        words: format!("{};{};{id}", said("GenericName"), said("Keywords")),
        icon: get("Icon").into(),
        class: get("StartupWMClass").to_lowercase(),
        id: id.into(),
    })
}

/// The command line of a `.desktop` file, without places for files.
pub(crate) fn command(text: &str) -> Option<String> {
    let e = entry(text);
    let needs = e.get("TryExec").copied().unwrap_or("");
    let all: Vec<String> = words(e.get("Exec")?).iter().map(|w| quote(w)).collect();
    (!all.is_empty() && (needs.is_empty() || there(needs))).then(|| all.join(" "))
}

/// One of a line of a list.
fn plain(name: &str, cmd: &str, comment: &str) -> App {
    App {
        name: name.into(),
        cmd: cmd.into(),
        comment: comment.into(),
        words: String::new(),
        icon: String::new(),
        class: String::new(),
        id: name.to_lowercase().replace(' ', "-"),
    }
}

fn installed() -> Vec<App> {
    let lang = std::env::var("LC_ALL").or(std::env::var("LANG"));
    let lang = lang.unwrap_or_default();
    let lang = lang.split(['.', '@']).next().unwrap_or("").to_string();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in places() {
        let mut dirs = vec![(dir, String::new())];
        while let Some((dir, before)) = dirs.pop() {
            for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                let Some(id) = name.strip_suffix(".desktop") else {
                    if f.path().is_dir() && before.len() < 100 {
                        dirs.push((f.path(), format!("{before}{name}-")));
                    }
                    continue;
                };
                let id = format!("{before}{id}");
                if seen.insert(id.clone())
                    && !TOOLS.contains(&id.as_str())
                    && let Ok(text) = std::fs::read(f.path())
                    && let Some(a) = read(&id, &String::from_utf8_lossy(&text), &lang)
                {
                    out.push(a);
                }
            }
        }
    }
    out
}

pub fn load() -> Vec<App> {
    let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
    let mut apps: Vec<App> = Vec::new();
    for l in LISTS.map(read).concat().lines() {
        let mut f = l.split('|').map(str::trim);
        if !l.trim_start().starts_with('#')
            && let (Some(name), Some(cmd)) = (f.next(), f.next())
        {
            apps.push(plain(name, cmd, f.next().unwrap_or("")));
        }
    }
    if apps.is_empty() {
        apps = [
            ("Terminal", "segterm", "A command line"),
            ("Firefox", "firefox", "Web browser"),
            ("Files", "segfiles", "Folders and files"),
            ("Text Editor", "segedit", "Write plain text"),
        ]
        .map(|(n, c, d)| plain(n, c, d))
        .into();
    }
    for a in installed() {
        // One of ours in the list has its place and words; the file knows
        // its icon.
        let same = |b: &&mut App| {
            b.cmd == a.cmd || b.cmd == program(&a.cmd) && !b.cmd.contains(' ') && !in_terminal(&a)
        };
        match apps.iter_mut().find(same) {
            Some(b) if b.icon.is_empty() => {
                (b.icon, b.class, b.words) = (a.icon, a.class, a.words);
                b.id = a.id;
            }
            Some(_) => {}
            None => apps.push(a),
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// Whether it runs in a terminal, whose window it is then.
fn in_terminal(a: &App) -> bool {
    a.cmd.starts_with("segterm -e ")
}

/// Whether name `a` is `b` and more words.
fn longer(a: &str, b: &str) -> bool {
    a.strip_prefix(b).is_some_and(|r| r.starts_with('-'))
}

/// The program a window belongs to, by the id it gives itself.
pub fn of_window(apps: &[App], id: &str) -> Option<usize> {
    let id = id.to_lowercase();
    if id.is_empty() {
        return None;
    }
    let by = |f: &dyn Fn(&App) -> bool| apps.iter().position(f);
    by(&|a| a.id.to_lowercase() == id)
        .or_else(|| by(&|a| a.class == id))
        .or_else(|| by(&|a| program(&a.cmd) == id && !in_terminal(a)))
        // org.gnome.Calculator, of "gnome-calculator"'s.
        .or_else(|| by(&|a| a.id.to_lowercase().rsplit('.').next() == id.rsplit('.').next()))
        // chromium-browser, of "chromium"'s.
        .or_else(|| by(&|a| a.id.len() > 3 && longer(&id, &a.id.to_lowercase())))
        .or_else(|| by(&|a| id.len() > 3 && longer(&a.id.to_lowercase(), &id)))
}

/// What the icon of a program without a `.desktop` file may be called.
pub fn icon_of_id(id: &str) -> String {
    match id.strip_prefix("steam_app_") {
        Some(n) => format!("steam_icon_{n}"),
        None => id.into(),
    }
}

fn pins_file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join(".config/segdesk/pins"))
}

/// The pinned programs' ids, in order.
pub fn pins(apps: &[App]) -> Vec<String> {
    let file = pins_file().and_then(|f| std::fs::read_to_string(f).ok());
    if let Some(text) = file {
        return text.lines().map(|l| l.trim().into()).collect();
    }
    // At first, what most look for.
    // (The installer is only on the live system.)
    let files = match crate::ui::files() {
        "segfiles" => "segfiles".into(),
        _ => crate::manager::chosen(),
    };
    ["seginstall", &files, "firefox", "steam", "segterm"]
        .iter()
        .filter_map(|p| {
            let is = |a: &&App| a.cmd == *p || a.id == *p;
            Some(apps.iter().find(is)?.id.clone())
        })
        .collect()
}

/// Puts `new` where `old` was pinned, if the user chose their own pins.
pub fn swap_pin(old: &str, new: &str) -> std::io::Result<()> {
    let file = pins_file().and_then(|f| std::fs::read_to_string(f).ok());
    let Some(text) = file else { return Ok(()) };
    match swapped(&text, old, new) {
        Some(pins) => save_pins(&pins),
        None => Ok(()),
    }
}

fn swapped(text: &str, old: &str, new: &str) -> Option<Vec<String>> {
    let mut pins: Vec<String> = text.lines().map(|l| l.trim().into()).collect();
    if pins.iter().any(|p| p == new) {
        return None;
    }
    *pins.iter_mut().find(|p| *p == old)? = new.into();
    Some(pins)
}

pub fn save_pins(pins: &[String]) -> std::io::Result<()> {
    let file = pins_file().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/")))?;
    std::fs::write(
        file,
        pins.iter().map(|p| format!("{p}\n")).collect::<String>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BRAVE: &str = "[Desktop Entry]\nVersion=1.0\nName=Brave\nName[fr]=Brave (fr)\n\
        GenericName=Web Browser\nExec=/usr/bin/brave \"--a b\" %U\nTerminal=false\n\
        Icon=brave-desktop\nType=Application\nStartupWMClass=Brave-browser\n\
        [Desktop Action new-window]\nName=New Window\nExec=/usr/bin/brave --new\n";

    #[test]
    fn a_pin_changes_place() {
        let s = |t, a, b| swapped(t, a, b).map(|p| p.join(" "));
        assert_eq!(s("a\nb\nc\n", "b", "x").as_deref(), Some("a x c"));
        assert_eq!(s("a\nb\n", "b", "a"), None);
        assert_eq!(s("a\n", "b", "c"), None);
    }

    #[test]
    fn windows_find_their_program() {
        let app = |id: &str| App {
            id: id.into(),
            ..plain(id, id, "")
        };
        let apps = [app("brave-browser"), app("chromium"), app("steam")];
        assert_eq!(of_window(&apps, "Brave-browser"), Some(0));
        assert_eq!(of_window(&apps, "chromium-browser"), Some(1));
        assert_eq!(of_window(&apps, "brave"), Some(0));
        // A game is not Steam.
        assert_eq!(of_window(&apps, "steam_app_570"), None);
        assert_eq!(icon_of_id("steam_app_570"), "steam_icon_570");
    }

    #[test]
    fn desktop_files() {
        let a = read("brave-browser", BRAVE, "").unwrap();
        assert_eq!(
            (a.name.as_str(), a.icon.as_str()),
            ("Brave", "brave-desktop")
        );
        assert_eq!(a.cmd, "/usr/bin/brave '--a b'");
        assert_eq!(a.comment, "Web Browser");
        assert_eq!(read("b", BRAVE, "fr_FR").unwrap().name, "Brave (fr)");
        let hidden = BRAVE.replace("Terminal=false", "NoDisplay=true");
        assert!(read("b", &hidden, "").is_none());
        let term = BRAVE.replace("Terminal=false", "Terminal=true");
        assert!(read("b", &term, "").unwrap().cmd.starts_with("segterm -e "));
        let kde = BRAVE.replace("Version=1.0", "OnlyShowIn=KDE;");
        assert!(read("b", &kde, "").is_none());
    }

    #[test]
    fn exec_lines() {
        assert_eq!(words("a  \"b \\\"c\" %f 100%%"), ["a", "b \"c", "100%"]);
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(program("env A=1 /usr/lib/x/Vesktop --y"), "vesktop");
    }

    #[test]
    fn windows_belong_to_programs() {
        let apps = [
            read("brave-browser", BRAVE, "").unwrap(),
            plain("Files", "segfiles", ""),
        ];
        assert_eq!(of_window(&apps, "brave-browser"), Some(0));
        assert_eq!(of_window(&apps, "Brave-browser"), Some(0));
        assert_eq!(of_window(&apps, "segfiles"), Some(1));
        assert_eq!(of_window(&apps, "xterm"), None);
    }
}
