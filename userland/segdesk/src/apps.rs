//! The launcher's programs: `/etc/segdesk/apps` (lines of
//! `name | command | comment`), or a built-in list.

use crate::desk::App;

pub fn load() -> Vec<App> {
    let text = std::fs::read_to_string("/etc/segdesk/apps").unwrap_or_default();
    let apps: Vec<App> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split('|').map(str::trim);
            let name = f.next()?.to_string();
            let cmd = f.next()?.to_string();
            let comment = f.next().unwrap_or("").to_string();
            Some(App { name, cmd, comment })
        })
        .collect();
    if !apps.is_empty() {
        return apps;
    }
    [
        ("Terminal", "segterm", "A command line"),
        ("Firefox", "firefox", "Web browser"),
        ("Text Editor", "weston-editor", "Write plain text"),
        ("Flower", "weston-flower", "A drawing demo"),
        ("Smoke", "weston-smoke", "Move the pointer through smoke"),
        ("Colours", "weston-simple-shm", "Shared-memory animation"),
    ]
    .iter()
    .map(|(n, c, d)| App {
        name: n.to_string(),
        cmd: c.to_string(),
        comment: d.to_string(),
    })
    .collect()
}
