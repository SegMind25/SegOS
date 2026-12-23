//! Menus: bars along the top of windows, and lists that open over them.

use super::gdi::{Dc, Rows, Target, heights, spec, sys_colour, unmark};
use super::user::{self, Gui, MENU, WM_COMMAND, gui, send};
use super::way::{self, Raw, Top};
use super::*;
use crate::gfx::Rect;

#[derive(Clone, Default)]
pub struct Item {
    pub id: u64,
    pub text: String,
    /// MFT_ bits: 0x800 a line, 0x100 drawn by the program, 0x200 a dot.
    pub kind: u32,
    /// MFS_ bits: 3 grey, 8 checked, 0x1000 the default.
    pub state: u32,
    pub sub: u64,
    pub data: u64,
    pub bitmap: u64,
}

impl Item {
    fn line(&self) -> bool {
        self.kind & 0x800 != 0
    }
    fn grey(&self) -> bool {
        self.state & 3 != 0
    }
}

#[derive(Clone, Default)]
pub struct Menu {
    pub items: Vec<Item>,
}

/// A menu from a resource (its handle), or 0.
pub unsafe fn load(g: &mut Gui, module: u64, name: u64) -> u64 {
    match res::find(module, 4, name) {
        Some((p, _)) => parse(g, p as *const u16),
        None => 0,
    }
}

unsafe fn parse(g: &mut Gui, p: *const u16) -> u64 {
    let mut at = p.add(2 + *p.add(1) as usize / 2);
    if *p == 1 {
        at = p.add(4 + (*p.add(1) as usize - 4) / 2);
        return newer(g, &mut at);
    }
    older(g, &mut at)
}

unsafe fn text(at: &mut *const u16) -> String {
    let s = wide(*at);
    while **at != 0 {
        *at = at.add(1);
    }
    *at = at.add(1);
    s
}

unsafe fn older(g: &mut Gui, at: &mut *const u16) -> u64 {
    let mut m = Menu::default();
    loop {
        let f = **at as u32;
        *at = at.add(1);
        let mut i = Item::default();
        if f & 0x10 == 0 {
            i.id = **at as u64;
            *at = at.add(1);
        }
        i.text = text(at);
        if f & 0x10 != 0 {
            i.sub = older(g, at);
        }
        i.kind = f & 0x920;
        i.state = f & 0xb;
        if i.text.is_empty() && i.id == 0 && i.sub == 0 {
            i.kind |= 0x800;
        }
        m.items.push(i);
        if f & 0x80 != 0 {
            return keep(g, m);
        }
    }
}

unsafe fn newer(g: &mut Gui, at: &mut *const u16) -> u64 {
    let mut m = Menu::default();
    loop {
        // Each begins on four bytes.
        *at = ((*at as u64 + 3) & !3) as *const u16;
        let d = *at as *const u32;
        let (kind, state, id) = (*d, *d.add(1), *d.add(2));
        let f = *(*at).add(6);
        *at = at.add(7);
        let t = text(at);
        let mut i = Item {
            id: id as u64,
            text: t,
            kind,
            state,
            ..Item::default()
        };
        if f & 1 != 0 {
            *at = ((*at as u64 + 3) & !3) as *const u16;
            *at = at.add(2);
            i.sub = newer(g, at);
        }
        m.items.push(i);
        if f & 0x80 != 0 {
            return keep(g, m);
        }
    }
}

fn keep(g: &mut Gui, m: Menu) -> u64 {
    let h = g.handle();
    g.menus.insert(h, m);
    h
}

fn letters() -> super::gdi::FontSpec {
    spec(-12, 400, false, "Segoe UI")
}

/// The places of a menu bar's titles, from the window's left edge.
fn titles(g: &mut Gui, m: u64) -> Vec<(i32, i32)> {
    let f = letters();
    let items = g.menus.get(&m).map_or(Vec::new(), |m| m.items.clone());
    let mut x = 2;
    items
        .iter()
        .map(|i| {
            let w = g.text_width(&f, &unmark(title(i)).0) + 16;
            x += w;
            (x - w, w)
        })
        .collect()
}

/// An item's text without the key that does the same.
fn title(i: &Item) -> &str {
    i.text.split('\t').next().unwrap_or("")
}

pub fn draw_bar(g: &mut Gui, dc: u64, h: u64, open: Option<usize>) {
    let m = g.wins[&h].menu;
    let r = g.place(h, false);
    let places = titles(g, m);
    let items = g.menus.get(&m).map_or(Vec::new(), |m| m.items.clone());
    g.draw(dc, |p, _, _| {
        p.fill(Rect::new(r.x, r.y, r.w, MENU), 0xf7_f7_f7)
    });
    for (i, (x, w)) in places.into_iter().enumerate() {
        if open == Some(i) {
            let back = Rect::new(r.x + x, r.y + 1, w, MENU - 2);
            g.draw(dc, |p, _, _| p.fill(back, 0xd8_e4_f4));
        }
        let ink = if items[i].grey() { 0x9a_9a_9a } else { 0 };
        let t = unmark(title(&items[i])).0;
        g.text(dc, &letters(), r.x + x + 8, r.y + 4, &t, ink, None);
    }
}

/// A list that is open.
struct Open {
    key: u64,
    menu: u64,
    rows: Vec<(i32, i32)>,
    on: Option<usize>,
}

const ROW: i32 = 22;

fn draw_list(g: &mut Gui, o: &Open) {
    let Some(m) = g.menus.get(&o.menu).cloned() else {
        return;
    };
    let Some((w, h)) = g.tops.get(&o.key).map(|t| (t.w, t.h)) else {
        return;
    };
    let all = Rect::new(0, 0, w, h);
    let dc = g.new_dc(Dc::new(Target::Window(o.key), 0, (0, 0), vec![all]));
    g.draw(dc, |p, _, _| {
        p.fill(all, 0xb8_b8_b8);
        p.fill(all.grow(-1), 0xfb_fb_fb);
    });
    let f = letters();
    for (i, (item, &(y, h))) in m.items.iter().zip(&o.rows).enumerate() {
        if item.line() {
            g.draw(dc, |p, _, _| {
                p.fill(Rect::new(30, y + h / 2, w - 34, 1), 0xd8_d8_d8)
            });
            continue;
        }
        let on = o.on == Some(i);
        let ink = match (on, item.grey()) {
            (_, true) => 0x9a_9a_9a,
            (true, _) => 0xff_ff_ff,
            _ => 0,
        };
        let back = if item.grey() {
            0xe8_e8_e8
        } else {
            sys_colour(13)
        };
        g.draw(dc, |p, _, _| {
            if on {
                p.fill(Rect::new(3, y, w - 6, h), back);
            }
            if item.state & 8 != 0 {
                if item.kind & 0x200 != 0 {
                    p.ellipse(Rect::new(12, y + 8, 7, 7), &super::gdi::Paint::Solid(ink));
                } else {
                    tick(p, 11, y + 7, ink);
                }
            }
            if item.sub != 0 {
                for i in 0..4 {
                    p.fill(Rect::new(w - 13 + i, y + 7 + i, 1, 7 - 2 * i), ink);
                }
            }
        });
        let (left, right) = item.text.split_once('\t').unwrap_or((&item.text, ""));
        let mut font = f.clone();
        if item.state & 0x1000 != 0 {
            font.weight = 700;
        }
        let ty = y + (h - heights(&f).0 - heights(&f).1) / 2;
        g.text(dc, &font, 30, ty, &unmark(left).0, ink, None);
        if !right.is_empty() {
            let rw = g.text_width(&f, right);
            g.text(dc, &f, w - 22 - rw, ty, right, ink, None);
        }
    }
    g.dcs.remove(&dc);
}

/// A check mark, 9 by 8.
pub fn tick(p: &mut Rows, x: i32, y: i32, c: u32) {
    for i in 0..3 {
        p.fill(Rect::new(x + i, y + 3 + i, 1, 3), c);
    }
    for i in 0..6 {
        p.fill(Rect::new(x + 3 + i, y + 4 - i + 1, 1, 3), c);
    }
}

/// Opens a list at a place of its parent (a window or another list).
fn open(owner: u64, menu: u64, parent: u64, x: i32, y: i32, index: usize) -> Open {
    send(owner, 0x117, menu, index as i64);
    gui(|g| {
        let f = letters();
        let m = g.menus.get(&menu).cloned().unwrap_or_default();
        let (mut w, mut k, mut at) = (0, 0, 3);
        let mut rows = Vec::new();
        for i in &m.items {
            let (l, r) = i.text.split_once('\t').unwrap_or((&i.text, ""));
            w = w.max(g.text_width(&f, &unmark(l).0));
            k = k.max(g.text_width(&f, r));
            let h = if i.line() { 7 } else { ROW };
            rows.push((at, h));
            at += h;
        }
        let key = g.handle();
        let w = 30 + w + if k > 0 { 24 + k } else { 0 } + 24;
        g.tops.insert(key, Top::new(w, at + 3, sync::thread_id()));
        let o = Open {
            key,
            menu,
            rows,
            on: None,
        };
        draw_list(g, &o);
        way::popup(g, key, parent, x, y);
        o
    })
}

fn shut(o: &Open) {
    gui(|g| {
        way::hide(g, o.key);
        g.tops.remove(&o.key);
    });
}

/// The desktop closed a list that nothing waits on any more.
pub fn closed(key: u64) {
    gui(|g| {
        way::hide(g, key);
        g.tops.remove(&key);
    });
}

/// Where a menu that is open came from.
struct Bar {
    window: u64,
    on: usize,
}

fn show_bar(b: &Bar, on: Option<usize>) {
    gui(|g| {
        if g.wins.contains_key(&b.window) {
            let dc = g.window_dc(b.window, false, true);
            draw_bar(g, dc, b.window, on);
            g.dcs.remove(&dc);
        }
    });
}

/// Follows the mouse and keys until something is chosen (its number) or
/// the menu is left.
unsafe fn track(owner: u64, first: Open, mut from: Option<Bar>, keyed: bool) -> Option<u64> {
    let mut lists = vec![first];
    let items = |m: u64| gui(|g| g.menus.get(&m).map_or(Vec::new(), |m| m.items.clone()));
    let step = |o: &mut Open, by: i32| {
        let l = items(o.menu);
        let n = l.len() as i32;
        let mut i = o.on.map_or(if by > 0 { -1 } else { n }, |i| i as i32);
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            if !l[i as usize].line() {
                o.on = Some(i as usize);
                break;
            }
        }
        gui(|g| draw_list(g, o));
    };
    if keyed {
        step(&mut lists[0], 1);
    }
    let mut chosen = None;
    'menu: loop {
        let mut turn = 0;
        let mut pick = None;
        match user::next_raw(1000) {
            Some(Raw::Motion(key, x, y)) => {
                if let Some(d) = lists.iter().position(|o| o.key == key) {
                    let o = &mut lists[d];
                    let on = o.rows.iter().position(|(ry, h)| (*ry..ry + h).contains(&y));
                    let l = items(o.menu);
                    let on = on.filter(|&i| !l[i].line());
                    if on != o.on {
                        o.on = on;
                        gui(|g| draw_list(g, &lists[d]));
                        for o in lists.drain(d + 1..).rev() {
                            shut(&o);
                        }
                        if let Some(i) = on
                            && l[i].sub != 0
                            && !l[i].grey()
                        {
                            let (w, ry) = (
                                gui(|g| g.tops.get(&key).map_or(0, |t| t.w)),
                                lists[d].rows[i].0,
                            );
                            lists.push(open(owner, l[i].sub, key, w - 4, ry - 3, i));
                        }
                    }
                } else if let Some(b) = &mut from
                    && key == b.window
                    && (0..MENU).contains(&y)
                {
                    let p = gui(|g| {
                        let m = g.wins.get(&b.window).map_or(0, |w| w.menu);
                        titles(g, m)
                    });
                    if let Some(i) = p.iter().position(|(tx, w)| (*tx..tx + w).contains(&x))
                        && i != b.on
                    {
                        turn = i as i32 - b.on as i32;
                    }
                }
            }
            Some(Raw::Leave(key)) => {
                // Off the last list: nothing on it is meant.
                if let Some(o) = lists.last_mut().filter(|o| o.key == key) {
                    o.on = None;
                    gui(|g| draw_list(g, o));
                }
            }
            Some(Raw::Button(key, _, down)) => {
                gui(|g| g.keys[1] = if down { 0x81 } else { 0 });
                if let Some(o) = lists.iter().find(|o| o.key == key) {
                    if !down {
                        pick = o.on.map(|i| (o.menu, i));
                    }
                } else if down {
                    break 'menu;
                }
            }
            Some(Raw::Key(code, true, _)) => {
                let last = lists.len() - 1;
                match code {
                    1 => {
                        if last == 0 {
                            break 'menu;
                        }
                        shut(&lists.pop().unwrap());
                    }
                    103 => step(&mut lists[last], -1),
                    108 => step(&mut lists[last], 1),
                    105 if last > 0 => shut(&lists.pop().unwrap()),
                    105 => turn = -1,
                    106 | 28 | 96 | 57 => {
                        let o = &lists[last];
                        let on = o.on.map(|i| (items(o.menu)[i].clone(), i));
                        match on {
                            Some((it, i)) if it.sub != 0 && !it.grey() => {
                                let w = gui(|g| g.tops.get(&o.key).map_or(0, |t| t.w));
                                let mut n = open(owner, it.sub, o.key, w - 4, o.rows[i].0 - 3, i);
                                step(&mut n, 1);
                                lists.push(n);
                            }
                            _ if code == 106 => turn = 1,
                            Some((_, i)) => pick = Some((o.menu, i)),
                            None => {}
                        }
                    }
                    56 | 100 => break 'menu,
                    c => {
                        let b = crate::segterm::key_bytes(c, 0, false);
                        let o = &lists[last];
                        let l = items(o.menu);
                        let i = l
                            .iter()
                            .position(|i| mark(&i.text) == b.first().map(|b| *b as char));
                        if let Some(i) = i {
                            pick = Some((o.menu, i));
                        }
                    }
                }
            }
            Some(Raw::Focus(k, false))
                if lists.iter().all(|o| o.key != k) && k != owner_top(owner) =>
            {
                break 'menu;
            }
            Some(Raw::Done(key)) if lists.iter().any(|o| o.key == key) => break 'menu,
            Some(r @ (Raw::Size(..) | Raw::Close(_))) => {
                gui(|g| g.queue_raw(owner_top(owner), r));
                break 'menu;
            }
            _ => {}
        }
        if let Some((m, i)) = pick {
            let it = items(m)[i].clone();
            if it.sub != 0 && !it.grey() {
                let o = lists.iter_mut().find(|o| o.menu == m).unwrap();
                o.on = Some(i);
                let (key, ry) = (o.key, o.rows[i].0);
                gui(|g| draw_list(g, lists.iter().find(|o| o.menu == m).unwrap()));
                if !lists.iter().any(|o| o.menu == it.sub) {
                    let w = gui(|g| g.tops.get(&key).map_or(0, |t| t.w));
                    lists.push(open(owner, it.sub, key, w - 4, ry - 3, i));
                }
            } else if !it.grey() && !it.line() {
                chosen = Some(it.id);
                break 'menu;
            }
        }
        if turn != 0
            && let Some(b) = &mut from
        {
            for o in lists.drain(..).rev() {
                shut(&o);
            }
            let (l, places) = gui(|g| {
                let m = g.wins.get(&b.window).map_or(0, |w| w.menu);
                (
                    g.menus.get(&m).map_or(Vec::new(), |m| m.items.clone()),
                    titles(g, m),
                )
            });
            let n = l.len() as i32;
            let mut i = b.on as i32;
            for _ in 0..n {
                i = (i + turn).rem_euclid(n);
                turn = turn.signum();
                if l[i as usize].sub != 0 {
                    break;
                }
            }
            b.on = i as usize;
            show_bar(b, Some(b.on));
            lists.push(open(
                owner,
                l[b.on].sub,
                b.window,
                places[b.on].0,
                MENU,
                b.on,
            ));
        }
    }
    for o in lists.drain(..).rev() {
        shut(&o);
    }
    if let Some(b) = from {
        show_bar(&b, None);
    }
    chosen
}

fn owner_top(h: u64) -> u64 {
    gui(|g| g.top_of(h))
}

/// The letter a title is chosen with.
fn mark(t: &str) -> Option<char> {
    let (s, m) = unmark(t);
    s.chars().nth(m?).map(|c| c.to_ascii_lowercase())
}

/// Opens title `i` of a window's bar.
unsafe fn drop_down(h: u64, i: usize, keyed: bool) {
    let (m, item, x) = gui(|g| {
        let m = g.wins.get(&h).map_or(0, |w| w.menu);
        let x = titles(g, m).get(i).map_or(0, |t| t.0);
        (m, g.menus.get(&m).and_then(|m| m.items.get(i).cloned()), x)
    });
    let Some(item) = item else { return };
    if item.grey() {
        return;
    }
    if item.sub == 0 {
        send(h, WM_COMMAND, item.id, 0);
        return;
    }
    send(h, 0x211, 0, 0);
    send(h, 0x116, m, 0);
    let b = Bar { window: h, on: i };
    show_bar(&b, Some(i));
    let o = open(h, item.sub, h, x, MENU, i);
    let got = track(h, o, Some(b), keyed);
    send(h, 0x212, 0, 0);
    if let Some(id) = got {
        gui(|g| g.post(h, WM_COMMAND, id & 0xffff, 0));
    }
}

/// A click on a window's menu bar.
pub unsafe fn bar(h: u64, x: i32) {
    let i = gui(|g| {
        let m = g.wins.get(&h).map_or(0, |w| w.menu);
        titles(g, m)
            .iter()
            .position(|(tx, w)| (*tx..tx + w).contains(&x))
    });
    if let Some(i) = i {
        drop_down(h, i, false);
    }
}

/// F10, or Alt with a letter.
pub unsafe fn keys(h: u64, c: Option<char>) {
    let i = gui(|g| {
        let m = g.menus.get(&g.wins.get(&h)?.menu)?;
        match c {
            None => Some(0),
            Some(c) => m
                .items
                .iter()
                .position(|i| mark(&i.text) == Some(c.to_ascii_lowercase())),
        }
    });
    if let Some(i) = i {
        drop_down(h, i, true);
    }
}

unsafe fn popup(m: u64, f: u32, x: i32, y: i32, h: u64) -> i32 {
    let (top, at) = gui(|g| {
        let t = g.top_of(h);
        (t, g.wins.get(&t).map_or((0, 0), |w| (w.rect.x, w.rect.y)))
    });
    send(h, 0x116, m, 0);
    let o = open(h, m, top, x - at.0, y - at.1, 0);
    let got = track(h, o, None, false);
    send(h, 0x125, m, 0);
    if f & 0x100 != 0 {
        return got.unwrap_or(0) as i32;
    }
    if let Some(id) = got {
        gui(|g| g.post(h, WM_COMMAND, id & 0xffff, 0));
    }
    1
}

/// Where an item is: by its number (looked for in all below) or place.
fn find(g: &Gui, m: u64, id: u64, place: bool) -> Option<(u64, usize)> {
    let l = g.menus.get(&m)?;
    if place {
        return (id < l.items.len() as u64).then_some((m, id as usize));
    }
    if let Some(i) = l.items.iter().position(|i| i.id == id && i.sub == 0) {
        return Some((m, i));
    }
    let below = l.items.iter().filter(|i| i.sub != 0);
    below.into_iter().find_map(|i| find(g, i.sub, id, false))
}

fn change<R>(m: u64, id: u64, place: bool, f: impl FnOnce(&mut Item) -> R) -> Option<R> {
    gui(|g| {
        let (m, i) = find(g, m, id, place)?;
        let r = f(&mut g.menus.get_mut(&m)?.items[i]);
        Some(r)
    })
}

unsafe fn of(f: u32, id: u64, t: u64, wide_: bool) -> Item {
    let mut i = Item {
        kind: f & 0x920,
        state: f & 0xb,
        ..Item::default()
    };
    if f & 0x10 != 0 {
        i.sub = id;
    } else {
        i.id = id;
    }
    if f & 4 != 0 {
        i.bitmap = t;
    } else if f & 0x100 != 0 {
        i.data = t;
    } else if t != 0 {
        i.text = if wide_ { wide(t as _) } else { narrow(t as _) };
    }
    i
}

fn insert(m: u64, id: u64, place: bool, item: Item) -> Bool {
    gui(|g| {
        let (m, at) = find(g, m, id, place).unwrap_or((m, usize::MAX));
        let Some(l) = g.menus.get_mut(&m) else {
            return 0;
        };
        l.items.insert(at.min(l.items.len()), item);
        1
    })
}

/// MENUITEMINFO into an item.
unsafe fn take(p: *const u8, i: &mut Item, wide_: bool) {
    let u = |o: usize| *(p.add(o) as *const u32);
    let q = |o: usize| *(p.add(o) as *const u64);
    let f = u(4);
    if f & 0x110 != 0 {
        i.kind = u(8);
    }
    if f & 1 != 0 {
        i.state = u(12);
    }
    if f & 2 != 0 {
        i.id = u(16) as u64;
    }
    if f & 4 != 0 {
        i.sub = q(24);
    }
    if f & 0x20 != 0 {
        i.data = q(48);
    }
    if f & 0x80 != 0 {
        i.bitmap = q(72);
    }
    if f & 0x50 != 0 && i.kind & 0x904 == 0 && q(56) != 0 {
        i.text = if wide_ {
            wide(q(56) as _)
        } else {
            narrow(q(56) as _)
        };
    }
}

unsafe fn give(p: *mut u8, i: &Item, wide_: bool) {
    let f = *(p.add(4) as *const u32);
    let u = |o: usize, v: u32| *(p.add(o) as *mut u32) = v;
    let q = |o: usize, v: u64| *(p.add(o) as *mut u64) = v;
    if f & 0x110 != 0 {
        u(8, i.kind);
    }
    if f & 1 != 0 {
        u(12, i.state);
    }
    if f & 2 != 0 {
        u(16, i.id as u32);
    }
    if f & 4 != 0 {
        q(24, i.sub);
    }
    if f & 0x20 != 0 {
        q(48, i.data);
    }
    if f & 0x80 != 0 {
        q(72, i.bitmap);
    }
    if f & 0x50 != 0 {
        let (to, room) = (
            *(p.add(56) as *const u64),
            *(p.add(64) as *const u32) as usize,
        );
        if to != 0 && room > 0 {
            if wide_ {
                cut_wide(&i.text, to as _, room);
            } else {
                let n = i.text.len().min(room - 1);
                put_bytes(&i.text.as_bytes()[..n], to as _, room);
            }
        }
        u(64, i.text.encode_utf16().count() as u32);
    }
}

fn redraw(h: u64) {
    gui(|g| {
        if let Some(w) = g.wins.get_mut(&h) {
            w.edge = true;
        }
    });
}

api! { table;
    fn CreateMenu() -> u64 { gui(|g| keep(g, Menu::default())) }
    fn CreatePopupMenu() -> u64 { CreateMenu() }
    fn LoadMenuW(m: u64, n: u64) -> u64 { gui(|g| load(g, m, n)) }
    fn LoadMenuA(m: u64, n: u64) -> u64 { res::named(n, false, |n| LoadMenuW(m, n)) }
    fn LoadMenuIndirectW(p: *const u16) -> u64 { gui(|g| parse(g, p)) }
    fn DestroyMenu(m: u64) -> Bool {
        fn end(g: &mut Gui, m: u64) -> bool {
            let Some(l) = g.menus.remove(&m) else { return false };
            for i in l.items { if i.sub != 0 { end(g, i.sub); } }
            true
        }
        gui(|g| end(g, m)) as Bool
    }
    fn IsMenu(m: u64) -> Bool { gui(|g| g.menus.contains_key(&m)) as Bool }
    fn GetMenu(h: u64) -> u64 { gui(|g| g.wins.get(&h).map_or(0, |w| w.menu)) }
    fn SetMenu(h: u64, m: u64) -> Bool {
        let was = gui(|g| g.wins.get_mut(&h).map_or(m, |w| std::mem::replace(&mut w.menu, m)));
        if (was == 0) != (m == 0) {
            gui(|g| g.dirty_all(h));
            user::send_size(h);
        }
        redraw(h);
        1
    }
    fn DrawMenuBar(h: u64) -> Bool { redraw(h); 1 }
    fn GetSystemMenu(_h: u64, _r: Bool) -> u64 { CreateMenu() }
    fn GetSubMenu(m: u64, i: i32) -> u64 { change(m, i as u64, true, |i| i.sub).unwrap_or(0) }
    fn GetMenuItemCount(m: u64) -> i32 { gui(|g| g.menus.get(&m).map_or(-1, |m| m.items.len() as i32)) }
    fn GetMenuItemID(m: u64, i: i32) -> u32 { change(m, i as u64, true, |i| if i.sub != 0 { u32::MAX } else { i.id as u32 }).unwrap_or(u32::MAX) }
    fn GetMenuState(m: u64, id: u32, f: u32) -> u32 {
        change(m, id as u64, f & 0x400 != 0, |i| {
            (i.state & 0xff | i.kind, i.sub)
        }).map_or(u32::MAX, |(f, sub)| if sub != 0 { f | 0x10 | (GetMenuItemCount(sub) as u32) << 8 } else { f })
    }
    fn GetMenuStringW(m: u64, id: u32, to: *mut u16, n: i32, f: u32) -> i32 {
        let Some(t) = change(m, id as u64, f & 0x400 != 0, |i| i.text.clone()) else { return 0 };
        if to.is_null() || n == 0 { t.encode_utf16().count() as i32 } else { cut_wide(&t, to, n as usize) }
    }
    fn AppendMenuW(m: u64, f: u32, id: u64, t: u64) -> Bool { insert(m, u64::MAX, true, of(f, id, t, true)) }
    fn AppendMenuA(m: u64, f: u32, id: u64, t: u64) -> Bool { insert(m, u64::MAX, true, of(f, id, t, false)) }
    fn InsertMenuW(m: u64, at: u32, f: u32, id: u64, t: u64) -> Bool { insert(m, at as u64, f & 0x400 != 0, of(f, id, t, true)) }
    fn InsertMenuA(m: u64, at: u32, f: u32, id: u64, t: u64) -> Bool { insert(m, at as u64, f & 0x400 != 0, of(f, id, t, false)) }
    fn ModifyMenuW(m: u64, at: u32, f: u32, id: u64, t: u64) -> Bool { let n = of(f, id, t, true); change(m, at as u64, f & 0x400 != 0, |i| *i = n).is_some() as Bool }
    fn ModifyMenuA(m: u64, at: u32, f: u32, id: u64, t: u64) -> Bool { let n = of(f, id, t, false); change(m, at as u64, f & 0x400 != 0, |i| *i = n).is_some() as Bool }
    fn InsertMenuItemW(m: u64, at: u32, place: Bool, p: *const u8) -> Bool { let mut i = Item::default(); take(p, &mut i, true); insert(m, at as u64, place != 0, i) }
    fn InsertMenuItemA(m: u64, at: u32, place: Bool, p: *const u8) -> Bool { let mut i = Item::default(); take(p, &mut i, false); insert(m, at as u64, place != 0, i) }
    fn SetMenuItemInfoW(m: u64, at: u32, place: Bool, p: *const u8) -> Bool { change(m, at as u64, place != 0, |i| take(p, i, true)).is_some() as Bool }
    fn SetMenuItemInfoA(m: u64, at: u32, place: Bool, p: *const u8) -> Bool { change(m, at as u64, place != 0, |i| take(p, i, false)).is_some() as Bool }
    fn GetMenuItemInfoW(m: u64, at: u32, place: Bool, p: *mut u8) -> Bool { change(m, at as u64, place != 0, |i| give(p, i, true)).is_some() as Bool }
    fn GetMenuItemInfoA(m: u64, at: u32, place: Bool, p: *mut u8) -> Bool { change(m, at as u64, place != 0, |i| give(p, i, false)).is_some() as Bool }
    fn DeleteMenu(m: u64, at: u32, f: u32) -> Bool {
        gui(|g| {
            let Some((m, i)) = find(g, m, at as u64, f & 0x400 != 0) else { return 0 };
            g.menus.get_mut(&m).map(|m| m.items.remove(i)).is_some() as Bool
        })
    }
    fn RemoveMenu(m: u64, at: u32, f: u32) -> Bool { DeleteMenu(m, at, f) }
    fn EnableMenuItem(m: u64, id: u32, f: u32) -> i32 {
        change(m, id as u64, f & 0x400 != 0, |i| { let was = i.state & 3; i.state = i.state & !3 | f & 3; was as i32 }).unwrap_or(-1)
    }
    fn CheckMenuItem(m: u64, id: u32, f: u32) -> u32 {
        change(m, id as u64, f & 0x400 != 0, |i| { let was = i.state & 8; i.state = i.state & !8 | f & 8; was }).unwrap_or(u32::MAX)
    }
    fn CheckMenuRadioItem(m: u64, a: u32, b: u32, id: u32, f: u32) -> Bool {
        for k in a..=b {
            change(m, k as u64, f & 0x400 != 0, |i| if k == id { i.state |= 8; i.kind |= 0x200; } else { i.state &= !8; });
        }
        1
    }
    fn SetMenuDefaultItem(m: u64, id: u32, place: u32) -> Bool { change(m, id as u64, place != 0, |i| i.state |= 0x1000).is_some() as Bool }
    fn GetMenuDefaultItem(_m: u64, _p: u32, _f: u32) -> u32 { u32::MAX }
    fn SetMenuInfo(_m: u64, _p: u64) -> Bool { 1 }
    fn GetMenuInfo(_m: u64, _p: u64) -> Bool { 0 }
    fn SetMenuItemBitmaps(_m: u64, _i: u32, _f: u32, _a: u64, _b: u64) -> Bool { 1 }
    fn HiliteMenuItem(_h: u64, _m: u64, _i: u32, _f: u32) -> Bool { 1 }
    fn GetMenuItemRect(h: u64, m: u64, i: u32, to: *mut [i32; 4]) -> Bool {
        let p = gui(|g| if g.wins.get(&h).is_some_and(|w| w.menu == m) { titles(g, m).get(i as usize).copied() } else { None });
        let Some((x, w)) = p else { return 0 };
        let r = user::on_screen(h, false);
        *to = [r.x + x, r.y, r.x + x + w, r.y + MENU - 1];
        1
    }
    fn GetMenuBarInfo(_h: u64, _o: i32, _i: i32, _p: u64) -> Bool { 0 }
    fn TrackPopupMenu(m: u64, f: u32, x: i32, y: i32, _r: i32, h: u64, _p: u64) -> Bool { popup(m, f, x, y, h) }
    fn TrackPopupMenuEx(m: u64, f: u32, x: i32, y: i32, h: u64, _p: u64) -> Bool { popup(m, f, x, y, h) }
    fn EndMenu() -> Bool { 1 }
}
