//! Dialogs: from templates, message boxes, choosing files.

use super::controls::info;
use super::gdi::{self, heights, spec};
use super::user::{self, *};
use super::*;

/// A control of a dialog that is to be made.
struct Part {
    class: String,
    text: String,
    style: u32,
    ex: u32,
    r: [i32; 4],
    id: u64,
    /// The address of what the program put with it.
    extra: u64,
}

struct Template {
    style: u32,
    ex: u32,
    r: [i32; 4],
    title: String,
    class: String,
    menu: u64,
    font: Option<(i32, i32, String)>,
    parts: Vec<Part>,
    /// Sizes are in pixels, not in letters.
    exact: bool,
}

/// Reads a string, or the number in its place.
unsafe fn name(p: &mut *const u16) -> Result<String, u16> {
    match **p {
        0 => {
            *p = p.add(1);
            Ok(String::new())
        }
        0xffff => {
            let n = *p.add(1);
            *p = p.add(2);
            Err(n)
        }
        _ => {
            let s = wide(*p);
            while **p != 0 {
                *p = p.add(1);
            }
            *p = p.add(1);
            Ok(s)
        }
    }
}

unsafe fn parse(at: *const u16) -> Template {
    let ex = *at == 1 && *at.add(1) == 0xffff;
    let long = |p: *const u16| (p as *const u32).read_unaligned();
    let four = |p: *const u16| [0, 1, 2, 3].map(|i| *p.add(i) as i16 as i32);
    let mut p = if ex { at.add(4) } else { at };
    let (style, exs) = if ex {
        (long(p.add(2)), long(p))
    } else {
        (long(p), long(p.add(2)))
    };
    let n = *p.add(4);
    let r = four(p.add(5));
    p = p.add(9);
    let menu = match name(&mut p) {
        Err(n) => n as u64,
        Ok(s) if s.is_empty() => 0,
        Ok(s) => utf16(&s).leak().as_ptr() as u64,
    };
    let class = name(&mut p).unwrap_or_default();
    let title = name(&mut p).unwrap_or_default();
    let font = (style & 0x40 != 0).then(|| {
        let size = *p as i16 as i32;
        let weight = if ex { *p.add(1) as i32 } else { 400 };
        p = p.add(if ex { 3 } else { 1 });
        (size, weight, name(&mut p).unwrap_or_default())
    });
    let mut parts = Vec::new();
    for _ in 0..n {
        p = ((p as u64 + 3) & !3) as *const u16;
        if ex {
            p = p.add(2);
        }
        let (s, x) = if ex {
            (long(p.add(2)), long(p))
        } else {
            (long(p), long(p.add(2)))
        };
        let r = four(p.add(4));
        let id = if ex {
            long(p.add(8)) as u64
        } else {
            *p.add(8) as u64
        };
        p = p.add(if ex { 10 } else { 9 });
        let class = name(&mut p).unwrap_or_else(|n| {
            let k = [
                "Button",
                "Edit",
                "Static",
                "ListBox",
                "ScrollBar",
                "ComboBox",
            ];
            k.get((n as usize).wrapping_sub(0x80))
                .unwrap_or(&"Static")
                .to_string()
        });
        let text = name(&mut p).unwrap_or_else(|n| format!("#{n}"));
        let extra = *p as usize;
        parts.push(Part {
            class,
            text,
            style: s,
            ex: x,
            r,
            id,
            extra: if extra > 0 { p as u64 } else { 0 },
        });
        p = p.add(1 + extra.div_ceil(2));
    }
    Template {
        style,
        ex: exs,
        r,
        title,
        class,
        menu,
        font,
        parts,
        exact: false,
    }
}

/// How wide and high a dialog's units are: 4 and 8 of them are a letter.
fn units(h: u64) -> (i32, i32) {
    let f = info(h).handle;
    gui(|g| {
        let f = g.font_of(f);
        let w = g.text_width(&f, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz");
        let (a, b) = heights(&f);
        ((w + 26) / 52, a + b)
    })
}

unsafe fn open(t: Template, instance: u64, parent: u64, f: u64, param: i64) -> u64 {
    let font = match &t.font {
        Some((size, weight, face)) if *size != 0x7fff => {
            let px = -(size * 96 + 36) / 72;
            gui(|g| g.add(gdi::Object::Font(spec(px, *weight, false, face))))
        }
        _ => gdi::stock(17),
    };
    let (bx, by) = gui(|g| {
        let f = g.font_of(font);
        let w = g.text_width(&f, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz");
        let (a, b) = heights(&f);
        ((w + 26) / 52, a + b)
    });
    let scale = |r: [i32; 4]| {
        if t.exact {
            r
        } else {
            // Edges are rounded, not widths: what touches still does.
            let (x, y) = (|v: i32| (v * bx + 2) / 4, |v: i32| (v * by + 4) / 8);
            [
                x(r[0]),
                y(r[1]),
                x(r[0] + r[2]) - x(r[0]),
                y(r[1] + r[3]) - y(r[1]),
            ]
        }
    };
    let menu = if t.menu != 0 {
        menu::LoadMenuW(instance, t.menu)
    } else {
        0
    };
    let mut r = scale(t.r);
    let inner = t.style & WS_CHILD != 0;
    if !inner {
        let o = user::on_screen(gui(|g| g.top_of(parent)), false);
        r[3] += if menu != 0 { MENU } else { 0 };
        (r[0], r[1]) = (o.x + (o.w - r[2]) / 2, o.y + (o.h - r[3]) / 2);
    }
    let class = if t.class.is_empty() {
        "#32770"
    } else {
        &t.class
    };
    let h = create(
        New {
            ex: t.ex,
            class,
            text: &t.title,
            style: t.style & !WS_VISIBLE,
            rect: r,
            parent,
            menu,
            instance,
            param: 0,
        },
        true,
    );
    if h == 0 {
        return 0;
    }
    gui(|g| {
        if let Some(w) = g.wins.get_mut(&h) {
            w.font = font;
            if w.extra.len() < 30 {
                w.extra.resize(30, 0);
            }
            w.extra[8..16].copy_from_slice(&f.to_ne_bytes());
        }
    });
    for p in &t.parts {
        let c = create(
            New {
                ex: p.ex | 4,
                class: &p.class,
                text: &p.text,
                style: p.style | WS_CHILD,
                rect: scale(p.r),
                parent: h,
                menu: p.id,
                instance,
                param: p.extra,
            },
            true,
        );
        if c == 0 {
            if t.style & 0x10 != 0 {
                continue; // DS_NOFAILCREATE
            }
            destroy(h);
            return 0;
        }
        send(c, WM_SETFONT, font, 0);
    }
    // The first that takes the keyboard gets it, unless the program chose.
    let first = next_stop(h, 0, 1);
    if send(h, WM_INITDIALOG, first, param) != 0 && gui(|g| g.wins.contains_key(&h)) {
        let first = next_stop(h, 0, 1);
        gui(|g| {
            if let Some(w) = g.wins.get_mut(&h) {
                w.last_focus = first;
            }
        });
        if !inner {
            choose(first);
        }
    } else {
        gui(|g| {
            let f = g.focus;
            if g.top_of(f) == h
                && let Some(w) = g.wins.get_mut(&h)
            {
                w.last_focus = f;
            }
        });
    }
    h
}

/// Gives a control the keyboard, its text chosen if it is a field.
fn choose(h: u64) {
    if h == 0 {
        return;
    }
    if send(h, WM_GETDLGCODE, 0, 0) & 8 != 0 {
        send(h, 0xb1, 0, -1);
    }
    focus(h);
}

/// All controls of a dialog in order, those in inner dialogs too.
fn stops(h: u64) -> Vec<u64> {
    let list = gui(|g| g.wins.get(&h).map_or(Vec::new(), |w| w.children.clone()));
    list.into_iter()
        .flat_map(|c| {
            let inner = gui(|g| g.wins.get(&c).is_some_and(|w| w.ex & 0x1_0000 != 0));
            if inner { stops(c) } else { vec![c] }
        })
        .collect()
}

fn next_stop(h: u64, from: u64, by: i32) -> u64 {
    let l = stops(h);
    let n = l.len() as i32;
    let at = l
        .iter()
        .position(|&c| c == from)
        .map_or(if by > 0 { -1 } else { n }, |i| i as i32);
    gui(|g| {
        (1..=n)
            .map(|k| l[(at + by * k).rem_euclid(n) as usize])
            .find(|c| {
                g.wins[c].style & (0x1_0000 | WS_VISIBLE | WS_DISABLED) == 0x1_0000 | WS_VISIBLE
            })
            .unwrap_or(0)
    })
}

/// The controls of a group: from one with WS_GROUP to before the next.
pub fn group(h: u64) -> Vec<u64> {
    gui(|g| {
        let p = g.wins.get(&h).map_or(0, |w| w.parent);
        let Some(p) = g.wins.get(&p) else {
            return vec![h];
        };
        let l = &p.children;
        let at = l.iter().position(|&c| c == h).unwrap_or(0);
        let starts = |i: usize| g.wins[&l[i]].style & 0x2_0000 != 0;
        let from = (0..=at).rev().find(|&i| starts(i)).unwrap_or(0);
        let to = (at + 1..l.len()).find(|&i| starts(i)).unwrap_or(l.len());
        l[from..to].to_vec()
    })
}

/// Runs a dialog until it is ended.
unsafe fn run(h: u64, parent: u64) -> i64 {
    if h == 0 {
        return -1;
    }
    let owner = gui(|g| g.top_of(parent));
    let was = owner != 0 && EnableWindow(owner, 0) == 0;
    let done = |h: u64| gui(|g| g.wins.get(&h).map(|w| w.result));
    if done(h) == Some(None) {
        user::show(h, true);
    }
    let r = loop {
        match done(h) {
            None => break -1,
            Some(Some(r)) => break r,
            Some(None) => {}
        }
        let m = get(0, 0, 0);
        if m.id == WM_QUIT {
            PostQuitMessage(m.w as i32);
            break -1;
        }
        if IsDialogMessageW(h, &m) == 0 {
            TranslateMessage(&m);
            dispatch(&m, true);
        }
    };
    if was {
        EnableWindow(owner, 1);
    }
    destroy(h);
    r
}

fn proc_of(h: u64) -> u64 {
    gui(|g| {
        let e = &g.wins.get(&h)?.extra;
        Some(u64::from_ne_bytes(e.get(8..16)?.try_into().ok()?))
    })
    .unwrap_or(0)
}

fn default_id(h: u64) -> u64 {
    let r = send(h, 0x400, 0, 0);
    if r >> 16 == 0x534b {
        r as u64 & 0xffff
    } else {
        1
    }
}

/// What DefDlgProc does when the dialog's own procedure does not.
unsafe fn plain(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_ERASEBKGND => {
            let b = send(h, 0x136, w, h as i64) as u64;
            let r = gui(|g| g.place(h, true));
            gdi::FillRect(w, &[0, 0, r.w, r.h], b);
            1
        }
        WM_CLOSE => {
            let c = GetDlgItem(h, 2);
            if c == 0 || IsWindowEnabled(c) != 0 {
                PostMessageW(h, WM_COMMAND, 2, c as i64);
            }
            0
        }
        WM_SETFOCUS => {
            let f = gui(|g| g.wins.get(&h).map_or(0, |w| w.last_focus));
            let ok = f != h && gui(|g| g.wins.contains_key(&f));
            choose(if ok { f } else { next_stop(h, 0, 1) });
            0
        }
        // DM_GETDEFID, DM_SETDEFID.
        0x400 => {
            let l = stops(h);
            gui(|g| {
                let d = l.iter().find(|c| {
                    let w = &g.wins[c];
                    w.class.name == "Button" && w.style & 15 == 1
                });
                d.map_or(0, |d| 0x534b_0000 | g.wins[d].id as i64 & 0xffff)
            })
        }
        0x401 => {
            for c in stops(h) {
                let b = info(c);
                let button = gui(|g| g.wins[&c].class.name == "Button");
                if button && b.style & 15 < 2 {
                    send(c, 0xf4, (b.style & 0xfff0 | (b.id == w) as u32) as u64, 1);
                }
            }
            1
        }
        0x28 => {
            choose(match (l as u16, w) {
                (0, 0) => next_stop(h, gui(|g| g.focus), 1),
                (0, _) => next_stop(h, gui(|g| g.focus), -1),
                _ => w,
            });
            0
        }
        _ => default(h, id, w, l),
    }
}

/// A key a dialog takes for itself: whether it did.
unsafe fn key(h: u64, m: &Msg) -> bool {
    let code = send(m.window, WM_GETDLGCODE, m.w, 0);
    let shift = gui(|g| g.keys[0x10] & 0x80 != 0);
    let now = gui(|g| g.focus);
    if m.id == WM_KEYDOWN {
        if code & 4 != 0 {
            return false;
        }
        match m.w {
            9 if code & 2 == 0 => choose(next_stop(h, now, if shift { -1 } else { 1 })),
            0x25..=0x28 if code & 1 == 0 => {
                let l = group(now);
                let at = l.iter().position(|&c| c == now).unwrap_or(0) as i32;
                let by = if m.w < 0x27 { -1 } else { 1 };
                let n = l.len() as i32;
                let to = (1..n)
                    .map(|k| l[(at + by * k).rem_euclid(n) as usize])
                    .find(|&c| {
                        gui(|g| g.wins[&c].style & (WS_VISIBLE | WS_DISABLED) == WS_VISIBLE)
                            && send(c, WM_GETDLGCODE, 0, 0) & 0x100 == 0
                    });
                if let Some(c) = to {
                    let radio = send(c, WM_GETDLGCODE, 0, 0) & 0x40 != 0;
                    choose(c);
                    if radio {
                        send(c, 0xf5, 0, 0);
                    }
                }
            }
            0xd => {
                if code & 0x1_0000 != 0 {
                    return false;
                }
                // The button with the keyboard, or the default one.
                let b = info(now);
                let button = gui(|g| g.wins.get(&now).is_some_and(|w| w.class.name == "Button"))
                    && matches!(b.style & 15, 0 | 1 | 11);
                let id = if button { b.id } else { default_id(h) };
                let c = GetDlgItem(h, id as i32);
                if c == 0 || IsWindowEnabled(c) != 0 {
                    send(h, WM_COMMAND, id & 0xffff, c as i64);
                }
            }
            0x1b => {
                let c = GetDlgItem(h, 2);
                if c == 0 || IsWindowEnabled(c) != 0 {
                    send(h, WM_COMMAND, 2, c as i64);
                }
            }
            _ => return false,
        }
        return true;
    }
    // A letter, with Alt or where nothing takes text: the control with it.
    if m.id == WM_SYSCHAR || m.id == WM_CHAR && code & 0x84 == 0 {
        let Some(c) = char::from_u32(m.w as u32).map(|c| c.to_ascii_lowercase()) else {
            return false;
        };
        let l = stops(h);
        for (i, &s) in l.iter().enumerate() {
            let t = info(s);
            let still = gui(|g| g.wins[&s].class.name == "Static");
            if t.style & WS_VISIBLE == 0 || !t.on || still && t.style & 0x80 != 0 {
                continue;
            }
            let (text, mark) = gdi::unmark(&t.text);
            if mark
                .and_then(|m| text.chars().nth(m))
                .map(|c| c.to_ascii_lowercase())
                != Some(c)
            {
                continue;
            }
            let kind = send(s, WM_GETDLGCODE, 0, 0);
            if kind & 0x100 != 0 {
                // A label or frame: the control after it.
                let n = l[i + 1..].iter().copied().find(|c| {
                    gui(|g| {
                        g.wins[c].style & (0x1_0000 | WS_DISABLED | WS_VISIBLE)
                            == 0x1_0000 | WS_VISIBLE
                    })
                });
                choose(n.unwrap_or(0));
            } else {
                choose(s);
                if kind & 0x2000 != 0 {
                    send(s, 0xf5, 0, 0);
                }
            }
            return true;
        }
    }
    false
}

/// The program's part of a dialog, given the template's address.
unsafe fn find(m: u64, n: u64) -> Option<Template> {
    let t = res::find(m, 5, n).map(|(p, _)| parse(p as _));
    if t.is_none() {
        set_error(1813);
    }
    t
}

fn part(class: &str, text: &str, style: u32, r: [i32; 4], id: u64) -> Part {
    Part {
        class: class.into(),
        text: text.into(),
        style: style | WS_VISIBLE,
        ex: if class == "Edit" || class == "ListBox" {
            0x200
        } else {
            0
        },
        r,
        id,
        extra: 0,
    }
}

fn template(title: &str, w: i32, h: i32, parts: Vec<Part>) -> Template {
    Template {
        style: 0x80c8_0000,
        ex: 0,
        r: [0, 0, w, h],
        title: title.into(),
        class: String::new(),
        menu: 0,
        font: Some((9, 400, "Segoe UI".into())),
        parts,
        exact: true,
    }
}

unsafe extern "win64" fn answer(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_INITDIALOG => {
            let (icon, first) = (*(l as *const u64), *(l as *const u64).add(1));
            if icon != 0 {
                send(GetDlgItem(h, 0x4000), 0x170, icon, 0);
            }
            send(h, 0x401, first, 0);
            choose(GetDlgItem(h, first as i32));
            0
        }
        WM_COMMAND if w >> 16 == 0 => {
            // Closing means Cancel, or OK if there is nothing else.
            let id = w & 0xffff;
            let have = |i| GetDlgItem(h, i) != 0;
            if have(id as i32) || id == 2 && !have(2) && have(1) && !have(4) {
                EndDialog(h, if have(id as i32) { id } else { 1 } as i64);
            }
            1
        }
        _ => 0,
    }
}

/// MessageBox.
pub fn message(parent: u64, text: &str, title: &str, f: u32) -> i32 {
    if !way::possible() {
        eprintln!("{title}: {text}");
        return 1;
    }
    let buttons: &[(u64, &str)] = match f & 15 {
        1 => &[(1, "OK"), (2, "Cancel")],
        2 => &[(3, "&Abort"), (4, "&Retry"), (5, "&Ignore")],
        3 => &[(6, "&Yes"), (7, "&No"), (2, "Cancel")],
        4 => &[(6, "&Yes"), (7, "&No")],
        5 => &[(4, "&Retry"), (2, "Cancel")],
        6 => &[(2, "Cancel"), (10, "&Try Again"), (11, "&Continue")],
        _ => &[(1, "OK")],
    };
    let sign = match f & 0xf0 {
        0x10 => 32513,
        0x20 => 32514,
        0x30 => 32515,
        0x40 => 32516,
        _ => 0,
    };
    let font = spec(-12, 400, false, "Segoe UI");
    let fh = gui(|g| g.add(gdi::Object::Font(font)));
    let mut r = [0, 0, 420, 0];
    unsafe {
        let dc = gdi::CreateCompatibleDC(0);
        gdi::SelectObject(dc, fh);
        gdi::draw_text(dc, text, &mut r, 0xc10);
        gdi::DeleteDC(dc);
        gdi::DeleteObject(fh);
    }
    let left = if sign != 0 { 60 } else { 16 };
    let n = buttons.len() as i32;
    let w = (left + r[2] + 20).max(n * 96 + 24).max(180);
    let high = r[3].max(if sign != 0 { 32 } else { 0 });
    let h = 20 + high + 20 + 44;
    let mut parts = Vec::new();
    if sign != 0 {
        parts.push(part("Static", "", 3, [16, 20, 32, 32], 0x4000));
    }
    let y = 20 + (high - r[3]) / 2;
    parts.push(part(
        "Static",
        text,
        0x80,
        [left, y, r[2] + 4, r[3]],
        0xffff,
    ));
    for (i, (id, t)) in buttons.iter().enumerate() {
        let x = w - (n - i as i32) * 96;
        parts.push(part("Button", t, 0x1_0000, [x, h - 38, 84, 27], *id));
    }
    let first = buttons[(f as usize >> 8 & 3).min(buttons.len() - 1)].0;
    unsafe {
        let icon = if sign != 0 {
            res::LoadIconW(0, sign)
        } else {
            0
        };
        let give = [icon, first];
        let title = if title.is_empty() { "Error" } else { title };
        let d = open(
            template(title, w, h, parts),
            0,
            parent,
            answer as *const () as u64,
            give.as_ptr() as i64,
        );
        run(d, parent) as i32
    }
}

/// What the file window works with.
struct Files {
    /// A folder is asked for.
    folder: bool,
    dir: PathBuf,
    /// Each kind's patterns.
    kinds: Vec<Vec<String>>,
    save: bool,
    ask: bool,
    must: bool,
    ext: String,
    got: Option<PathBuf>,
    kind: usize,
}

fn fits(name: &str, patterns: &[String]) -> bool {
    patterns.is_empty() || patterns.iter().any(|p| kernel::matches(p, name))
}

unsafe fn show_folder(h: u64, f: &Files) {
    let list = GetDlgItem(h, 100);
    send(list, 0x184, 0, 0);
    SetWindowTextW(GetDlgItem(h, 101), utf16(&from_path(&f.dir)).as_ptr());
    let mut v: Vec<(bool, String)> = std::fs::read_dir(&f.dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            (
                !e.path().is_dir(),
                e.file_name().to_string_lossy().into_owned(),
            )
        })
        .filter(|(file, n)| {
            !(*file && f.folder)
                && !n.starts_with('.')
                && (!file || fits(n, f.kinds.get(f.kind).map_or(&[], |k| k)))
        })
        .collect();
    v.sort_by_key(|(file, n)| (*file, n.to_lowercase()));
    if f.dir.parent().is_some() {
        v.insert(0, (false, "..".into()));
    }
    for (file, n) in v {
        send_text(list, 0x180, 0, &if file { n } else { format!("{n}\\") });
    }
}

unsafe extern "win64" fn files(h: u64, id: u32, w: u64, l: i64) -> i64 {
    if id == WM_INITDIALOG {
        SetWindowLongPtrW(h, -21, l);
        show_folder(h, &*(l as *const Files));
        return 1;
    }
    let p = GetWindowLongPtrW(h, -21) as *mut Files;
    if id != WM_COMMAND || p.is_null() {
        return 0;
    }
    let f = &mut *p;
    let chosen = || {
        let list = GetDlgItem(h, 100);
        let k = send(list, 0x188, 0, 0);
        let mut b = vec![0u16; 1024];
        (k >= 0).then(|| {
            send(list, 0x189, k as u64, b.as_mut_ptr() as i64);
            wide(b.as_ptr())
        })
    };
    let name = GetDlgItem(h, 102);
    match (w & 0xffff, w >> 16) {
        (100, 1) => {
            if let Some(n) = chosen().filter(|n| !n.ends_with('\\')) {
                send_text(name, WM_SETTEXT, 0, &n);
            }
        }
        (103, 1) => {
            f.kind = send(GetDlgItem(h, 103), 0x147, 0, 0).max(0) as usize;
            show_folder(h, f);
        }
        (2, _) => _ = EndDialog(h, 0),
        (1, _) | (100, 2) => {
            let mut b = vec![0u16; 4096];
            GetWindowTextW(name, b.as_mut_ptr(), 4096);
            let mut t = wide(b.as_ptr()).trim().trim_matches('"').to_string();
            let listed = w & 0xffff == 100 || gui(|g| g.focus) == GetDlgItem(h, 100);
            if listed && let Some(n) = chosen().filter(|n| n.ends_with('\\')) {
                t = n;
            }
            if t.is_empty() {
                if f.folder {
                    f.got = Some(f.dir.clone());
                    EndDialog(h, 1);
                }
                return 1;
            }
            if t.contains('*') {
                f.kinds = vec![vec![t]];
                f.kind = 0;
                show_folder(h, f);
                return 1;
            }
            let mut to = match t.trim_end_matches('\\') {
                ".." => f.dir.parent().unwrap_or(&f.dir).to_path_buf(),
                s if s.contains(':') || s.starts_with('\\') || s.is_empty() => to_path(&t),
                s if s.starts_with('/') => PathBuf::from(s),
                s => f.dir.join(s.replace('\\', "/")),
            };
            if to.is_dir() {
                f.dir = to;
                send_text(name, WM_SETTEXT, 0, "");
                show_folder(h, f);
                return 1;
            }
            if to.extension().is_none() && !f.ext.is_empty() && !to.exists() {
                to.set_extension(&f.ext);
            }
            let shown = from_path(&to);
            if !f.save && f.must && !to.exists() {
                message(
                    h,
                    &format!("{shown}\nThis file does not exist."),
                    "Open",
                    0x30,
                );
                return 1;
            }
            if f.save && !to.parent().is_some_and(|p| p.is_dir()) {
                message(
                    h,
                    &format!("{shown}\nThis folder does not exist."),
                    "Save As",
                    0x30,
                );
                return 1;
            }
            if f.save
                && f.ask
                && to.exists()
                && message(
                    h,
                    &format!("{shown} already exists.\nDo you want to replace it?"),
                    "Save As",
                    0x134,
                ) != 6
            {
                return 1;
            }
            f.got = Some(to);
            EndDialog(h, 1);
        }
        _ => return 0,
    }
    1
}

unsafe fn choose_file(p: *mut u8, save: bool, wide_: bool) -> Bool {
    let q = |o: usize| *(p.add(o) as *const u64);
    let text = |a: u64| match (a, wide_) {
        (0, _) => String::new(),
        (_, true) => wide(a as _),
        _ => narrow(a as _),
    };
    // Pairs of a kind's name and patterns, until an empty one.
    let mut names = Vec::new();
    let mut kinds = Vec::new();
    let mut at = q(24);
    while at != 0 {
        let mut next = || {
            let s = text(at);
            at += if wide_ {
                2 * (s.encode_utf16().count() as u64 + 1)
            } else {
                bytes(at as _).len() as u64 + 1
            };
            s
        };
        let n = next();
        if n.is_empty() {
            break;
        }
        names.push(n);
        kinds.push(
            next()
                .split(';')
                .map(|s| s.trim().to_string())
                .filter(|s| s != "*.*")
                .collect(),
        );
    }
    let (file, room) = (q(48), *(p.add(56) as *const u32) as usize);
    let asked = to_path(&text(file));
    let start = text(q(80));
    let flags = *(p.add(96) as *const u32);
    let given = text(file);
    let dir = match () {
        _ if given.contains('\\') && asked.parent().is_some_and(|d| d.is_dir()) => {
            asked.parent().unwrap().to_path_buf()
        }
        _ if !start.is_empty() && to_path(&start).is_dir() => to_path(&start),
        _ => std::env::current_dir().unwrap_or("/".into()),
    };
    let shown = if given.is_empty() || given.contains('*') {
        String::new()
    } else {
        asked
            .file_name()
            .map_or(String::new(), |n| n.to_string_lossy().into_owned())
    };
    let mut f = Files {
        folder: false,
        dir,
        kinds,
        save,
        ask: flags & 2 != 0,
        must: flags & 0x1000 != 0,
        ext: text(q(104)),
        got: None,
        kind: (*(p.add(44) as *const u32)).saturating_sub(1) as usize,
    };
    let title = match text(q(88)) {
        t if !t.is_empty() => t,
        _ if save => "Save As".into(),
        _ => "Open".into(),
    };
    let parts = vec![
        part("Static", "&Name:", 0, [12, 330, 60, 20], 104),
        part("Edit", &shown, 0x1_0080, [74, 326, 330, 24], 102),
        part("Static", "", 0x4000, [12, 10, 490, 18], 101),
        part(
            "ListBox",
            "",
            0x1_0101 | WS_VSCROLL,
            [12, 32, 496, 286],
            100,
        ),
        part("Static", "&Type:", 0, [12, 362, 60, 20], 105),
        part("ComboBox", "", 0x1_0003, [74, 358, 330, 200], 103),
        part(
            "Button",
            if save { "&Save" } else { "&Open" },
            0x1_0001,
            [418, 325, 90, 26],
            1,
        ),
        part("Button", "Cancel", 0x1_0000, [418, 357, 90, 26], 2),
    ];
    let owner = q(8);
    let h = open(
        template(&title, 520, 396, parts),
        0,
        owner,
        files as *const () as u64,
        &mut f as *mut Files as i64,
    );
    let c = GetDlgItem(h, 103);
    for n in &names {
        send_text(c, 0x143, 0, n);
    }
    send(c, 0x14e, f.kind as u64, 0);
    if run(h, owner) != 1 {
        return 0;
    }
    let Some(got) = f.got else { return 0 };
    let t = from_path(&got);
    let tail = t.rsplit('\\').next().unwrap_or("").to_string();
    let put = |s: &str, to: u64, room: usize| match (to, wide_) {
        (0, _) => true,
        _ if room <= s.encode_utf16().count() => false,
        (_, true) => {
            put_wide(s, to as _, room);
            true
        }
        _ => {
            put_bytes(s.as_bytes(), to as _, room);
            true
        }
    };
    if !put(&t, file, room) {
        return 0;
    }
    put(&tail, q(64), *(p.add(72) as *const u32) as usize);
    let from = |s: &str| {
        if wide_ {
            s.encode_utf16().count()
        } else {
            s.len()
        }
    };
    *(p.add(44) as *mut u32) = f.kind as u32 + 1;
    *(p.add(100) as *mut u16) = (from(&t) - from(&tail)) as u16;
    *(p.add(102) as *mut u16) =
        tail.rfind('.')
            .map_or(0, |i| from(&t) - from(&tail) + from(&tail[..i]) + 1) as u16;
    1
}

api! { table;
    fn CreateDialogParamW(m: u64, n: u64, p: u64, f: u64, l: i64) -> u64 {
        let Some(t) = find(m, n) else { return 0 };
        let on = t.style & WS_VISIBLE != 0;
        let h = open(t, m, p, f, l);
        if on { user::show(h, true); }
        h
    }
    fn CreateDialogParamA(m: u64, n: u64, p: u64, f: u64, l: i64) -> u64 { res::named(n, false, |n| CreateDialogParamW(m, n, p, f, l)) }
    fn CreateDialogIndirectParamW(m: u64, t: *const u16, p: u64, f: u64, l: i64) -> u64 {
        let t = parse(t);
        let on = t.style & WS_VISIBLE != 0;
        let h = open(t, m, p, f, l);
        if on { user::show(h, true); }
        h
    }
    fn CreateDialogIndirectParamA(m: u64, t: *const u16, p: u64, f: u64, l: i64) -> u64 { CreateDialogIndirectParamW(m, t, p, f, l) }
    fn DialogBoxParamW(m: u64, n: u64, p: u64, f: u64, l: i64) -> i64 { let Some(t) = find(m, n) else { return -1 }; let h = open(t, m, p, f, l); run(h, p) }
    fn DialogBoxParamA(m: u64, n: u64, p: u64, f: u64, l: i64) -> i64 { res::named(n, false, |n| DialogBoxParamW(m, n, p, f, l)) }
    fn DialogBoxIndirectParamW(m: u64, t: *const u16, p: u64, f: u64, l: i64) -> i64 { let h = open(parse(t), m, p, f, l); run(h, p) }
    fn DialogBoxIndirectParamA(m: u64, t: *const u16, p: u64, f: u64, l: i64) -> i64 { DialogBoxIndirectParamW(m, t, p, f, l) }
    fn EndDialog(h: u64, r: i64) -> Bool {
        gui(|g| {
            let Some(w) = g.wins.get_mut(&h) else { return 0 };
            w.result = Some(r);
            // Its loop may be asleep.
            g.post(h, 0, 0, 0);
            1
        })
    }
    fn DefDlgProcW(h: u64, id: u32, w: u64, l: i64) -> i64 {
        let f = proc_of(h);
        let mut r = 0;
        if f != 0 {
            r = call(f, true, true, h, id, w, l);
        }
        if r != 0 {
            return match id {
                WM_INITDIALOG | 0x132..=0x138 | 0x2e | 0x2f | 0x37 | 0x39 => r,
                _ => GetWindowLongPtrW(h, 0),
            };
        }
        if gui(|g| g.wins.contains_key(&h)) { plain(h, id, w, l) } else { 0 }
    }
    fn DefDlgProcA(h: u64, id: u32, w: u64, l: i64) -> i64 { DefDlgProcW(h, id, w, l) }
    fn IsDialogMessageW(h: u64, m: *const Msg) -> Bool {
        let m = *m;
        if h == 0 || m.window != h && IsChild(h, m.window) == 0 { return 0; }
        if !key(h, &m) {
            TranslateMessage(&m);
            dispatch(&m, true);
        }
        1
    }
    fn IsDialogMessageA(h: u64, m: *const Msg) -> Bool { IsDialogMessageW(h, m) }
    fn GetDlgItem(h: u64, id: i32) -> u64 {
        gui(|g| g.wins.get(&h).and_then(|w| w.children.iter().copied().find(|c| g.wins[c].id as i32 == id))).unwrap_or(0)
    }
    fn GetDlgCtrlID(h: u64) -> i32 { gui(|g| g.wins.get(&h).map_or(0, |w| w.id as i32)) }
    fn SendDlgItemMessageW(h: u64, i: i32, id: u32, w: u64, l: i64) -> i64 { send_as(GetDlgItem(h, i), id, w, l, true) }
    fn SendDlgItemMessageA(h: u64, i: i32, id: u32, w: u64, l: i64) -> i64 { send_as(GetDlgItem(h, i), id, w, l, false) }
    fn SetDlgItemTextW(h: u64, i: i32, s: *const u16) -> Bool { SetWindowTextW(GetDlgItem(h, i), s) }
    fn SetDlgItemTextA(h: u64, i: i32, s: *const u8) -> Bool { SetWindowTextA(GetDlgItem(h, i), s) }
    fn GetDlgItemTextW(h: u64, i: i32, to: *mut u16, n: i32) -> u32 { GetWindowTextW(GetDlgItem(h, i), to, n) as u32 }
    fn GetDlgItemTextA(h: u64, i: i32, to: *mut u8, n: i32) -> u32 { GetWindowTextA(GetDlgItem(h, i), to, n) as u32 }
    fn SetDlgItemInt(h: u64, i: i32, v: u32, signed: Bool) -> Bool {
        let s = if signed != 0 { (v as i32).to_string() } else { v.to_string() };
        SetDlgItemTextW(h, i, utf16(&s).as_ptr())
    }
    fn GetDlgItemInt(h: u64, i: i32, ok: *mut Bool, signed: Bool) -> u32 {
        let mut b = [0u16; 64];
        GetDlgItemTextW(h, i, b.as_mut_ptr(), 64);
        let s = wide(b.as_ptr());
        let v = if signed != 0 { s.trim().parse::<i32>().ok().map(|v| v as u32) } else { s.trim().parse().ok() };
        if !ok.is_null() { *ok = v.is_some() as Bool; }
        v.unwrap_or(0)
    }
    fn CheckDlgButton(h: u64, i: i32, v: u32) -> Bool { send(GetDlgItem(h, i), 0xf1, v as u64, 0); 1 }
    fn IsDlgButtonChecked(h: u64, i: i32) -> u32 { send(GetDlgItem(h, i), 0xf0, 0, 0) as u32 }
    fn CheckRadioButton(h: u64, a: i32, b: i32, i: i32) -> Bool { for k in a..=b { CheckDlgButton(h, k, (k == i) as u32); } 1 }
    fn GetNextDlgTabItem(h: u64, c: u64, back: Bool) -> u64 { next_stop(h, c, if back != 0 { -1 } else { 1 }) }
    fn GetNextDlgGroupItem(_h: u64, c: u64, back: Bool) -> u64 {
        let l = group(c);
        let at = l.iter().position(|&x| x == c).unwrap_or(0) as i32;
        l[(at + if back != 0 { -1 } else { 1 }).rem_euclid(l.len() as i32) as usize]
    }
    fn MapDialogRect(h: u64, r: *mut [i32; 4]) -> Bool {
        let (x, y) = units(h);
        let q = *r;
        *r = [q[0] * x / 4, q[1] * y / 8, q[2] * x / 4, q[3] * y / 8];
        1
    }
    fn GetDialogBaseUnits() -> i32 { 7 | 14 << 16 }
    fn MessageBoxW(h: u64, t: *const u16, c: *const u16, f: u32) -> i32 { message(h, &if t.is_null() { String::new() } else { wide(t) }, &if c.is_null() { String::new() } else { wide(c) }, f) }
    fn MessageBoxA(h: u64, t: *const u8, c: *const u8, f: u32) -> i32 { message(h, &if t.is_null() { String::new() } else { narrow(t) }, &if c.is_null() { String::new() } else { narrow(c) }, f) }
    fn MessageBoxExW(h: u64, t: *const u16, c: *const u16, f: u32, _l: u16) -> i32 { MessageBoxW(h, t, c, f) }
    fn MessageBoxIndirectW(p: *const u64) -> i32 { MessageBoxW(*p.add(1), *p.add(3) as _, *p.add(4) as _, *p.add(5) as u32) }
    fn FatalAppExitW(_a: u32, t: *const u16) { message(0, &wide(t), "", 0x10); std::process::exit(3) }
    fn ShellAboutW(h: u64, t: *const u16, more: *const u16, _i: u64) -> i32 {
        let t = wide(t);
        let more = if more.is_null() { String::new() } else { wide(more) };
        message(h, &format!("{}\n{more}\n\nRunning on SegOS.", t.replace('#', "\n")), "About", 0x40);
        1
    }
    fn SHBrowseForFolderW(p: *const u64) -> u64 {
        let mut f = Files {
            folder: true,
            dir: crate::ui::home(),
            kinds: vec![],
            save: false,
            ask: false,
            must: true,
            ext: String::new(),
            got: None,
            kind: 0,
        };
        let title = if *p.add(3) == 0 { String::new() } else { wide(*p.add(3) as _) };
        let parts = vec![
            part("Static", &title, 0, [12, 8, 400, 18], 106),
            part("Static", "", 0x4000, [12, 28, 400, 18], 101),
            part("ListBox", "", 0x1_0101 | WS_VSCROLL, [12, 50, 406, 240], 100),
            part("Edit", "", 0x1_0080, [12, 300, 210, 24], 102),
            part("Button", "&Choose", 0x1_0001, [232, 299, 90, 26], 1),
            part("Button", "Cancel", 0x1_0000, [328, 299, 90, 26], 2),
        ];
        let h = open(template("Choose a Folder", 430, 338, parts), 0, *p, files as *const () as u64, &mut f as *mut Files as i64);
        if run(h, *p) != 1 { return 0; }
        f.got.map_or(0, |d| advapi::id_list(&d))
    }
    fn GetOpenFileNameW(p: *mut u8) -> Bool { choose_file(p, false, true) }
    fn GetOpenFileNameA(p: *mut u8) -> Bool { choose_file(p, false, false) }
    fn GetSaveFileNameW(p: *mut u8) -> Bool { choose_file(p, true, true) }
    fn GetSaveFileNameA(p: *mut u8) -> Bool { choose_file(p, true, false) }
    fn CommDlgExtendedError() -> u32 { 0 }
    fn ChooseFontW(_p: u64) -> Bool { 0 }
    fn ChooseColorW(_p: u64) -> Bool { 0 }
    fn PrintDlgW(_p: u64) -> Bool { 0 }
    fn PrintDlgExW(_p: u64) -> i32 { -1 }
    fn PageSetupDlgW(_p: u64) -> Bool { 0 }
    fn FindTextW(p: *const u64) -> u64 { find_text(p, false) }
    fn ReplaceTextW(p: *const u64) -> u64 { find_text(p, true) }
}

/// The window to look for text with. FINDREPLACE is the program's, which
/// hears of each search by a message.
unsafe fn find_text(p: *const u64, both: bool) -> u64 {
    let text = |a: u64| if a == 0 { String::new() } else { wide(a as _) };
    let flags = *(p.add(3) as *const u32);
    let mut parts = vec![
        part("Static", "Fi&nd what:", 0, [12, 15, 86, 20], 10),
        part(
            "Edit",
            &text(*p.add(4)),
            0x1_0080,
            [100, 12, 210, 24],
            0x480,
        ),
        part("Button", "&Find Next", 0x1_0001, [324, 10, 96, 27], 1),
        part(
            "Button",
            "Cancel",
            0x1_0000,
            [324, if both { 100 } else { 42 }, 96, 27],
            2,
        ),
        part(
            "Button",
            "Match &case",
            0x1_0003,
            [12, if both { 106 } else { 78 }, 130, 20],
            0x411,
        ),
    ];
    if both {
        parts.push(part("Static", "Re&place with:", 0, [12, 47, 86, 20], 11));
        parts.push(part(
            "Edit",
            &text(*p.add(5)),
            0x1_0080,
            [100, 44, 210, 24],
            0x481,
        ));
        parts.push(part(
            "Button",
            "&Replace",
            0x1_0000,
            [324, 40, 96, 27],
            0x400,
        ));
        parts.push(part(
            "Button",
            "Replace &All",
            0x1_0000,
            [324, 70, 96, 27],
            0x401,
        ));
    } else {
        parts.push(part("Button", "&Up", 0x3_0009, [170, 78, 60, 20], 0x420));
        parts.push(part("Button", "&Down", 0x9, [240, 78, 70, 20], 0x421));
    }
    let t = template(
        if both { "Replace" } else { "Find" },
        432,
        if both { 138 } else { 108 },
        parts,
    );
    let h = open(t, 0, *p.add(1), finder as *const () as u64, p as i64);
    CheckRadioButton(h, 0x420, 0x421, if flags & 1 != 0 { 0x421 } else { 0x420 });
    CheckDlgButton(h, 0x411, flags >> 2 & 1);
    user::show(h, true);
    h
}

unsafe extern "win64" fn finder(h: u64, id: u32, w: u64, l: i64) -> i64 {
    if id == WM_INITDIALOG {
        SetWindowLongPtrW(h, 16, l);
        return 1;
    }
    let p = GetWindowLongPtrW(h, 16) as *mut u64;
    if id != WM_COMMAND || w >> 16 != 0 || p.is_null() {
        return 0;
    }
    let what = match w {
        1 => 8,
        0x400 => 0x10,
        0x401 => 0x20,
        2 => 0x40,
        _ => return 0,
    };
    let f = p.add(3) as *mut u32;
    let both = GetDlgItem(h, 0x481) != 0;
    let down = both || IsDlgButtonChecked(h, 0x421) != 0;
    *f = *f & !0x7d | what | down as u32 | IsDlgButtonChecked(h, 0x411) << 2;
    let room = *(p.add(6) as *const [u16; 2]);
    GetDlgItemTextW(h, 0x480, *p.add(4) as _, room[0] as i32);
    if both {
        GetDlgItemTextW(h, 0x481, *p.add(5) as _, room[1] as i32);
    }
    let m = user::atom("commdlg_FindReplace") as u32;
    send(*p.add(1), m, 0, p as i64);
    if what == 0x40 {
        destroy(h);
    }
    1
}
