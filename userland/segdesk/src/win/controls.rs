//! Windows' own controls: buttons, labels, lists, combo boxes, scroll
//! bars. (Text fields are in `edit.rs`, comctl32's in `common.rs`.)

use super::gdi::{self, FontSpec, Paint, heights, sys_colour, unmark};
use super::menu::tick;
use super::sync::lock;
use super::user::{self, *};
use super::way::{self, Raw, Top};
use super::*;
use crate::gfx::Rect;
use std::any::Any;
use std::sync::Mutex;

type States = HashMap<u64, Box<dyn Any + Send>>;
static STATES: Mutex<Option<States>> = Mutex::new(None);

/// Works on what a control remembers. Must not send messages.
pub fn state<T: Any + Default + Send, R>(h: u64, f: impl FnOnce(&mut T) -> R) -> R {
    let mut s = lock(&STATES);
    let m = s.get_or_insert_with(HashMap::new);
    let b = m.entry(h).or_insert_with(|| Box::new(T::default()));
    if !b.is::<T>() {
        *b = Box::new(T::default());
    }
    f(b.downcast_mut().unwrap())
}

pub fn forget(h: u64) {
    if let Some(s) = lock(&STATES).as_mut() {
        s.remove(&h);
    }
}

pub type Control = unsafe extern "win64" fn(u64, u32, u64, i64) -> i64;

fn all() -> Vec<(&'static str, Control, u32)> {
    let mut v: Vec<(&str, Control, u32)> = vec![
        ("Button", button, 0),
        ("Static", label, 0),
        ("ListBox", list_box, 0),
        ("ComboBox", combo, 0),
        ("ScrollBar", scroll_bar, 0),
        ("Edit", edit::edit, 0),
        ("RichEdit20W", edit::edit, 0),
        ("RICHEDIT50W", edit::edit, 0),
        ("#32770", dialog::DefDlgProcW, 30),
    ];
    v.extend(common::classes());
    v
}

pub fn classes() -> Vec<Class> {
    all()
        .into_iter()
        .map(|(name, f, extra)| Class {
            name: name.into(),
            style: 8,
            proc: f as usize as u64,
            extra: extra as usize,
            brush: 0,
            menu: 0,
            icon: 0,
            cursor: 0,
            instance: 0,
            wide: true,
        })
        .collect()
}

/// Whether a window procedure is one of these (they take wide text).
pub fn is_proc(p: u64) -> bool {
    all().iter().any(|(_, f, _)| *f as usize as u64 == p)
}

pub fn named(w: &Win, n: &str) -> bool {
    w.class.name.eq_ignore_ascii_case(n)
}

pub fn is_bar(w: &Win) -> bool {
    named(w, "ScrollBar")
}

/// A frame round other controls: what is behind it shows.
pub fn glass(w: &Win) -> bool {
    named(w, "Button") && w.style & 15 == 7 || w.ex & 0x20 != 0
}

/// The mouse goes through it.
pub fn see_through(w: &Win) -> bool {
    glass(w) || named(w, "Static") && w.style & 0x100 == 0
}

/// What most controls need to know of themselves.
pub struct Info {
    pub style: u32,
    pub parent: u64,
    pub id: u64,
    pub font: FontSpec,
    pub handle: u64,
    pub text: String,
    pub w: i32,
    pub h: i32,
    pub on: bool,
    pub focus: bool,
}

pub fn info(h: u64) -> Info {
    gui(|g| {
        let r = g.place(h, true);
        let focus = g.focus == h;
        let Some(w) = g.wins.get(&h) else {
            return Info {
                style: 0,
                parent: 0,
                id: 0,
                font: gdi::spec(-12, 400, false, ""),
                handle: 0,
                text: String::new(),
                w: 0,
                h: 0,
                on: false,
                focus: false,
            };
        };
        Info {
            style: w.style,
            parent: w.parent,
            id: w.id,
            font: g.font_of(w.font),
            handle: w.font,
            text: w.text.clone(),
            w: r.w,
            h: r.h,
            on: w.style & WS_DISABLED == 0,
            focus,
        }
    })
}

/// WM_COMMAND to the parent.
pub fn command(h: u64, code: u32) -> i64 {
    let (p, id) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.parent, w.id)));
    send(p, WM_COMMAND, id & 0xffff | (code as u64) << 16, h as i64)
}

pub fn redraw(h: u64) {
    gui(|g| g.dirty(h, None, false));
}

pub fn fill(dc: u64, r: Rect, c: u32) {
    gui(|g| {
        g.draw(dc, |p, d, _| {
            p.fill(Rect::new(r.x + d.at.0, r.y + d.at.1, r.w, r.h), c)
        });
    });
}

pub fn frame(dc: u64, r: Rect, c: u32) {
    gui(|g| {
        g.draw(dc, |p, d, _| {
            let r = Rect::new(r.x + d.at.0, r.y + d.at.1, r.w, r.h);
            for q in gdi::without(vec![r], &r.grow(-1)) {
                p.fill(q, c);
            }
        });
    });
}

/// Text in a rectangle, with DrawText's flags and no background.
pub fn words(dc: u64, f: &FontSpec, r: Rect, s: &str, ink: u32, flags: u32) -> i32 {
    let h = gui(|g| g.add(gdi::Object::Font(f.clone())));
    let mut q = [r.x, r.y, r.x + r.w, r.y + r.h];
    gui(|g| {
        if let Some(d) = g.dcs.get_mut(&dc) {
            (d.font, d.ink, d.opaque) = (h, ink, false);
        }
    });
    let n = gdi::draw_text(dc, s, &mut q, flags);
    gui(|g| g.objects.remove(&h));
    n
}

/// Paints a control: `f` gets the DC.
pub unsafe fn paint(h: u64, given: u64, f: impl FnOnce(u64)) -> i64 {
    if given != 0 {
        f(given);
        return 0;
    }
    let mut p = Room::<72>::new();
    let dc = begin_paint(h, p.as_mut_ptr());
    if dc != 0 {
        f(dc);
        end_paint(h, dc);
    }
    0
}

/// The colour behind a control, as its parent wants it: WM_CTLCOLOR….
pub fn behind(h: u64, dc: u64, id: u32) -> (u32, u32) {
    let p = gui(|g| g.wins.get(&h).map_or(0, |w| w.parent));
    let b = send(p, id, dc, h as i64) as u64;
    gui(|g| {
        let Some(d) = g.dcs.get(&dc).cloned() else {
            return (0xf0_f0_f0, 0);
        };
        let c = match g.paint_of(&d, b) {
            Paint::Solid(c) => c,
            Paint::Pattern(_, _, p) => p[0] & 0xff_ffff,
            Paint::None => d.paper,
        };
        (c, d.ink)
    })
}

pub const GREY: u32 = 0x9a_9a_9a;
pub const LINE: u32 = 0xad_ad_ad;

pub fn at(l: i64) -> (i32, i32) {
    (l as i16 as i32, (l >> 16) as i16 as i32)
}

pub fn accent() -> u32 {
    sys_colour(13)
}

/// A child window of a control or dialog.
pub fn child(
    class: &str,
    text: &str,
    style: u32,
    ex: u32,
    r: [i32; 4],
    parent: u64,
    id: u64,
) -> u64 {
    let n = New {
        ex: ex | 4,
        class,
        text,
        style: style | WS_CHILD,
        rect: r,
        parent,
        menu: id,
        instance: 0,
        param: 0,
    };
    unsafe { create(n, true) }
}

/// WM_DRAWITEM's structure, sent to the parent.
#[allow(clippy::too_many_arguments)]
pub fn draw_item(h: u64, kind: u32, item: u32, action: u32, st: u32, dc: u64, r: Rect, data: i64) {
    let (p, id) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.parent, w.id)));
    let d: [u64; 8] = [
        kind as u64 | id << 32,
        item as u64 | (action as u64) << 32,
        st as u64,
        h,
        dc,
        r.x as u32 as u64 | (r.y as u64) << 32,
        (r.x + r.w) as u32 as u64 | ((r.y + r.h) as u64) << 32,
        data as u64,
    ];
    send(p, 0x2b, id, d.as_ptr() as i64);
}

/// How high the parent wants an item it draws.
fn measure(h: u64, kind: u32, item: u32, high: i32, data: i64) -> i32 {
    let (p, id) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.parent, w.id)));
    let mut m: [u64; 4] = [
        kind as u64 | id << 32,
        item as u64,
        high as u64,
        data as u64,
    ];
    send(p, 0x2c, id, m.as_mut_ptr() as i64);
    (m[2] as i32).clamp(1, 1000)
}

pub fn set_font(h: u64, f: u64) {
    gui(|g| {
        if let Some(w) = g.wins.get_mut(&h) {
            w.font = f;
        }
    });
    redraw(h);
}

/// WM_SETTEXT for a control that shows its text.
unsafe fn set_text(h: u64, l: i64) -> i64 {
    default(h, WM_SETTEXT, 0, l);
    gui(|g| g.dirty(h, None, true));
    1
}

#[derive(Default)]
struct Button {
    check: u32,
    down: bool,
    hot: bool,
    key: bool,
    image: u64,
}

pub fn round(dc: u64, r: Rect, back: u32, line: u32) {
    gui(|g| {
        g.draw(dc, |p, d, _| {
            let r = Rect::new(r.x + d.at.0, r.y + d.at.1, r.w, r.h);
            let hh = p.px.len() as i32 / p.w.max(1);
            let clip = p.clip;
            let mut c = crate::gfx::Canvas::new(p.w, hh, p.px);
            c.clip = clip;
            c.round_rect(r, 3, 0xff00_0000 | line);
            c.round_rect(r.grow(-1), 2, 0xff00_0000 | back);
        });
    });
}

fn draw_button(h: u64, dc: u64) {
    let i = info(h);
    let (check, down, hot, image) = state(h, |b: &mut Button| (b.check, b.down, b.hot, b.image));
    let all = Rect::new(0, 0, i.w, i.h);
    let kind = i.style & 15;
    let ink = if i.on { 0 } else { GREY };
    if kind == 11 {
        let st = down as u32 | (!i.on as u32) << 2 | (i.focus as u32) << 4;
        return draw_item(h, 4, 0, 1, st, dc, all, 0);
    }
    if kind == 7 {
        let (up, low) = heights(&i.font);
        let (back, ink) = behind(h, dc, 0x138);
        frame(
            dc,
            Rect::new(0, (up + low) / 2, i.w, i.h - (up + low) / 2),
            0xd0_d0_d0,
        );
        if !i.text.is_empty() {
            let t = unmark(&i.text).0;
            let w = gui(|g| g.text_width(&i.font, &t));
            fill(dc, Rect::new(7, 0, w + 4, up + low), back);
            words(
                dc,
                &i.font,
                Rect::new(9, 0, i.w - 16, up + low),
                &i.text,
                if i.on { ink } else { GREY },
                0x20,
            );
        }
        return;
    }
    let boxed = matches!(kind, 2..=6 | 9) && i.style & 0x1000 == 0;
    let wrap = if i.style & 0x2000 != 0 { 0x10 } else { 0x24 };
    if boxed {
        let (back, colour) = behind(h, dc, 0x138);
        fill(dc, all, back);
        let y = match i.style & 0xc00 {
            0x400 => 1,
            0x800 => i.h - 14,
            _ => (i.h - 13) / 2,
        };
        let right = i.style & 0x20 != 0;
        let x = if right { i.w - 13 } else { 0 };
        let on = check != 0;
        let edge = if !i.on {
            0xc0_c0_c0
        } else if on || hot {
            accent()
        } else {
            0x70_70_70
        };
        gui(|g| {
            g.draw(dc, |p, d, _| {
                let r = Rect::new(x + d.at.0, y + d.at.1, 13, 13);
                let radio = matches!(kind, 4 | 9);
                let inside = if on && i.on && !radio {
                    edge
                } else {
                    0xff_ffff
                };
                if radio {
                    p.ellipse(r, &Paint::Solid(edge));
                    p.ellipse(r.grow(-1), &Paint::Solid(inside));
                    if on {
                        p.ellipse(r.grow(-3), &Paint::Solid(edge));
                    }
                } else {
                    p.fill(r, edge);
                    p.fill(r.grow(-1), inside);
                    let ink = if i.on { 0xff_ffff } else { GREY };
                    match check {
                        1 => tick(p, r.x + 2, r.y + 2, ink),
                        2 => p.fill(r.grow(-4), ink),
                        _ => {}
                    }
                }
            });
        });
        let r = Rect::new(if right { 0 } else { 18 }, 0, i.w - 18, i.h);
        words(
            dc,
            &i.font,
            r,
            &i.text,
            if i.on { colour } else { GREY },
            wrap,
        );
        if i.focus {
            let w = gui(|g| g.text_width(&i.font, &unmark(&i.text).0)).min(i.w - 20);
            unsafe { gdi::DrawFocusRect(dc, &[r.x - 1, 0, r.x + w + 1, i.h]) };
        }
        return;
    }
    // One that is pressed in, or stays so.
    let pressed = down || check != 0;
    let line = match () {
        _ if !i.on => 0xcf_cf_cf,
        _ if kind == 1 || i.focus || hot => accent(),
        _ => LINE,
    };
    let back = match (i.on, pressed, hot) {
        (false, ..) => 0xf3_f3_f3,
        (_, true, _) => 0xcc_e4_f7,
        (_, _, true) => 0xe5_f1_fb,
        _ => 0xfd_fd_fd,
    };
    let (outer, _) = behind(h, dc, 0x135);
    fill(dc, all, outer);
    round(dc, all, back, line);
    if image != 0 && i.style & 0xc0 != 0 {
        let (w, k) = image_size(image);
        unsafe { draw_image(dc, image, (i.w - w) / 2, (i.h - k) / 2) };
        return;
    }
    let side = match i.style & 0x300 {
        0x100 => 0,
        0x200 => 2,
        _ => 1,
    };
    let r = Rect::new(4, 0, i.w - 8, i.h);
    if wrap == 0x10 {
        let mut q = [r.x, 0, r.x + r.w, i.h];
        gui(|g| {
            if let Some(d) = g.dcs.get_mut(&dc) {
                d.font = i.handle;
            }
        });
        let k = gdi::draw_text(dc, &i.text, &mut q, 0x410);
        words(
            dc,
            &i.font,
            Rect::new(r.x, (i.h - k) / 2, r.w, k),
            &i.text,
            ink,
            0x10 | side,
        );
    } else {
        words(dc, &i.font, r, &i.text, ink, wrap | side);
    }
    if i.focus {
        unsafe { gdi::DrawFocusRect(dc, &[3, 3, i.w - 3, i.h - 3]) };
    }
}

fn image_size(h: u64) -> (i32, i32) {
    gui(|g| match (g.icons.get(&h), g.object(h)) {
        (Some(i), _) => (i.w, i.h),
        (_, Some(gdi::Object::Bitmap(b))) => (b.w, b.h),
        _ => (0, 0),
    })
}

unsafe fn draw_image(dc: u64, h: u64, x: i32, y: i32) {
    if gui(|g| g.icons.contains_key(&h)) {
        res::draw(dc, x, y, h, 0, 0);
        return;
    }
    let (w, k) = image_size(h);
    let m = gdi::CreateCompatibleDC(dc);
    gdi::SelectObject(m, h);
    gdi::BitBlt(dc, x, y, w, k, m, 0, 0, 0xcc0020);
    gdi::DeleteDC(m);
}

/// What a click does to a button.
fn click(h: u64) {
    let style = gui(|g| g.wins.get(&h).map_or(0, |w| w.style));
    let check = state(h, |b: &mut Button| b.check);
    match style & 15 {
        3 => _ = send(h, 0xf1, (check == 0) as u64, 0),
        6 => _ = send(h, 0xf1, (check as u64 + 1) % 3, 0),
        9 => {
            for o in dialog::group(h) {
                let radio = gui(|g| {
                    g.wins
                        .get(&o)
                        .is_some_and(|w| named(w, "Button") && w.style & 15 == 9)
                });
                if o != h && radio {
                    send(o, 0xf1, 0, 0);
                }
            }
            send(h, 0xf1, 1, 0);
        }
        _ => {}
    }
    command(h, 0);
}

unsafe extern "win64" fn button(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_PAINT | 0x318 => paint(h, if id == WM_PAINT { 0 } else { w }, |dc| {
            draw_button(h, dc)
        }),
        WM_ERASEBKGND => 1,
        WM_SETTEXT => set_text(h, l),
        WM_SETFONT => {
            set_font(h, w);
            0
        }
        WM_GETFONT => info(h).handle as i64,
        WM_ENABLE => {
            redraw(h);
            0
        }
        WM_GETDLGCODE => match info(h).style & 15 {
            0 => 0x2020,
            1 => 0x2010,
            4 | 9 => 0x2040,
            7 => 0x100,
            _ => 0x2000,
        },
        0x84 if info(h).style & 15 == 7 => -1,
        WM_SETFOCUS | WM_KILLFOCUS => {
            state(h, |b: &mut Button| (b.down, b.key) = (false, false));
            let i = info(h);
            if id == WM_SETFOCUS && i.style & 15 == 9 && i.style & 0x4000 != 0 {
                command(h, 6);
            }
            redraw(h);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            focus(h);
            state(h, |b: &mut Button| b.down = true);
            gui(|g| g.capture = h);
            redraw(h);
            if id == WM_LBUTTONDBLCLK && info(h).style & 0x4000 != 0 {
                command(h, 5);
            }
            0
        }
        WM_MOUSEMOVE => {
            let i = info(h);
            let (x, y) = at(l);
            let inside = Rect::new(0, 0, i.w, i.h).contains(x, y);
            gui(|g| g.wins.get_mut(&h).map(|w| w.leave = true));
            let held = gui(|g| g.capture == h);
            let changed = state(h, |b: &mut Button| {
                let was = (b.down, b.hot);
                b.hot = inside;
                if held {
                    b.down = inside;
                }
                was != (b.down, b.hot)
            });
            if changed {
                redraw(h);
            }
            0
        }
        WM_MOUSELEAVE => {
            state(h, |b: &mut Button| b.hot = false);
            redraw(h);
            0
        }
        WM_LBUTTONUP => {
            let hit = gui(|g| std::mem::take(&mut g.capture)) == h;
            let down = state(h, |b: &mut Button| std::mem::take(&mut b.down));
            redraw(h);
            if hit && down {
                click(h);
            }
            0
        }
        WM_CAPTURECHANGED => {
            state(h, |b: &mut Button| b.down = false);
            redraw(h);
            0
        }
        WM_KEYDOWN if w == 0x20 => {
            state(h, |b: &mut Button| (b.down, b.key) = (true, true));
            redraw(h);
            0
        }
        WM_KEYUP if w == 0x20 => {
            let k = state(h, |b: &mut Button| {
                b.down = false;
                std::mem::take(&mut b.key)
            });
            redraw(h);
            if k {
                click(h);
            }
            0
        }
        0xf0 => state(h, |b: &mut Button| b.check) as i64,
        0xf1 => {
            let kind = info(h).style & 15;
            if kind != 0 && kind != 1 {
                state(h, |b: &mut Button| b.check = w as u32);
                if matches!(kind, 4 | 9) {
                    // Tab goes to the one that is chosen.
                    gui(|g| {
                        g.wins.get_mut(&h).map(|x| {
                            x.style = x.style & !0x1_0000 | if w != 0 { 0x1_0000 } else { 0 }
                        })
                    });
                }
            }
            redraw(h);
            0
        }
        0xf2 => {
            let f = gui(|g| g.focus == h);
            state(h, |b: &mut Button| {
                b.check | (b.down as u32) << 2 | (f as u32) << 3
            }) as i64
        }
        0xf3 => {
            state(h, |b: &mut Button| b.down = w != 0);
            redraw(h);
            0
        }
        0xf4 => {
            gui(|g| {
                g.wins
                    .get_mut(&h)
                    .map(|x| x.style = x.style & !0xffff | w as u32 & 0xffff)
            });
            redraw(h);
            0
        }
        0xf5 => {
            click(h);
            0
        }
        0xf6 => state(h, |b: &mut Button| b.image) as i64,
        0xf7 => {
            let was = state(h, |b: &mut Button| {
                std::mem::replace(&mut b.image, l as u64)
            });
            redraw(h);
            was as i64
        }
        // BCM_GETIDEALSIZE.
        0x1601 => {
            let i = info(h);
            let w = gui(|g| g.text_width(&i.font, &unmark(&i.text).0));
            let (up, low) = heights(&i.font);
            *(l as *mut [i32; 2]) = [w + 24, up + low + 10];
            1
        }
        _ => default(h, id, w, l),
    }
}

#[derive(Default)]
struct Label {
    image: u64,
}

fn draw_label(h: u64, dc: u64) {
    let i = info(h);
    let (back, ink) = behind(h, dc, 0x138);
    let all = Rect::new(0, 0, i.w, i.h);
    let kind = i.style & 0x1f;
    let image = state(h, |s: &mut Label| s.image);
    let c = |k| [0, 0x80_80_80, 0xff_ffff][k as usize % 3];
    match kind {
        4..=6 => return fill(dc, all, c(kind - 4)),
        7..=9 => {
            fill(dc, all, back);
            return frame(dc, all, c(kind - 7));
        }
        0x10 => return fill(dc, Rect::new(0, 0, i.w, 1), 0xc8_c8_c8),
        0x11 => return fill(dc, Rect::new(0, 0, 1, i.h), 0xc8_c8_c8),
        0x12 => {
            fill(dc, all, back);
            return frame(dc, all, 0xc8_c8_c8);
        }
        0xd => return draw_item(h, 5, 0, 1, 0, dc, all, 0),
        _ => {}
    }
    fill(dc, all, back);
    if matches!(kind, 3 | 0xe) {
        let (w, k) = image_size(image);
        let mid = i.style & 0x200 != 0;
        let (x, y) = if mid {
            ((i.w - w) / 2, (i.h - k) / 2)
        } else {
            (0, 0)
        };
        unsafe { draw_image(dc, image, x, y) };
        return;
    }
    let mut f = match kind {
        1 => 0x11,
        2 => 0x12,
        0xb | 0xc => 0,
        _ => 0x10,
    };
    if i.style & 0x200 != 0 {
        f = f & 3 | 0x24;
    }
    if i.style & 0x80 != 0 {
        f |= 0x800;
    }
    if i.style & 0xc000 != 0 {
        f = f & !0x10 | 0x8020;
    }
    words(
        dc,
        &i.font,
        all,
        &i.text,
        if i.on { ink } else { GREY },
        f | 0x40,
    );
}

unsafe extern "win64" fn label(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_CREATE => {
            let i = info(h);
            // "#12": the picture's number in the program.
            let n = i.text.strip_prefix('#').and_then(|t| t.parse().ok());
            let m = gui(|g| g.wins[&h].instance);
            let m = if m == 0 { pe::program().base } else { m };
            let image = match (i.style & 0x1f, n) {
                (3, Some(n)) => res::LoadIconW(m, n),
                (0xe, Some(n)) => res::LoadBitmapW(m, n),
                (3 | 0xe, None) if !i.text.is_empty() => {
                    let t = utf16(&i.text);
                    let t = t.as_ptr() as u64;
                    if i.style & 0x1f == 3 {
                        res::LoadIconW(m, t)
                    } else {
                        res::LoadBitmapW(m, t)
                    }
                }
                _ => 0,
            };
            if image != 0 {
                label(h, 0x172, 0, image as i64);
            }
            0
        }
        WM_PAINT | 0x318 => paint(h, if id == WM_PAINT { 0 } else { w }, |dc| {
            draw_label(h, dc)
        }),
        WM_ERASEBKGND => 1,
        WM_SETTEXT => set_text(h, l),
        WM_SETFONT => {
            set_font(h, w);
            0
        }
        WM_GETFONT => info(h).handle as i64,
        WM_ENABLE => {
            redraw(h);
            0
        }
        WM_GETDLGCODE => 0x100,
        WM_LBUTTONUP | WM_LBUTTONDBLCLK if info(h).style & 0x100 != 0 => {
            command(h, (id == WM_LBUTTONDBLCLK) as u32);
            0
        }
        0x171 | 0x173 => state(h, |s: &mut Label| s.image) as i64,
        0x170 | 0x172 => {
            let new = if id == 0x170 { w } else { l as u64 };
            let was = state(h, |s: &mut Label| std::mem::replace(&mut s.image, new));
            let (iw, ih) = image_size(new);
            let style = info(h).style;
            if iw > 0 && style & 0x840 == 0 && style & 0x200 == 0 {
                move_to(h, None, Some((iw, ih)), false);
            }
            redraw(h);
            was as i64
        }
        _ => default(h, id, w, l),
    }
}

/// The items of a list or a combo box.
#[derive(Default)]
pub struct Items {
    list: Vec<(String, i64, bool)>,
    on: i32,
    top: i32,
    row: i32,
    anchor: i32,
    /// A combo box's list: its height, and whether it is open.
    drop: i32,
    wide: i32,
    open: bool,
    inner: u64,
    limit: u64,
    typed: (String, u64),
}

/// Whether the items are the program's numbers, not texts.
pub fn raw_items(h: u64) -> bool {
    gui(|g| {
        g.wins.get(&h).is_some_and(|w| {
            let (draws, texts) = if named(w, "ListBox") {
                (0x30, 0x40)
            } else if named(w, "ComboBox") {
                (0x30, 0x200)
            } else {
                return false;
            };
            w.style & draws != 0 && w.style & texts == 0
        })
    })
}

unsafe fn item(h: u64, l: i64) -> (String, i64, bool) {
    if raw_items(h) {
        (String::new(), l, false)
    } else {
        (wide(l as _), 0, false)
    }
}

/// Messages both kinds of list have, by a list's numbers.
unsafe fn items(h: u64, id: u32, w: u64, l: i64, sort: bool) -> Option<i64> {
    let raw = raw_items(h);
    let i = w as i32;
    let find = |s: &Items, whole: bool| {
        let t = wide(l as _).to_lowercase();
        let n = s.list.len() as i32;
        (1..=n).map(|k| (i.max(-1) + k).rem_euclid(n)).find(|&k| {
            let x = s.list[k as usize].0.to_lowercase();
            if whole { x == t } else { x.starts_with(&t) }
        })
    };
    let r = match id {
        0x180 | 0x181 => {
            let new = item(h, l);
            state(h, |s: &mut Items| {
                let n = s.list.len();
                let at = match id {
                    0x181 if i >= 0 => (i as usize).min(n),
                    0x180 if sort && !raw => {
                        let k = new.0.to_lowercase();
                        s.list.partition_point(|x| x.0.to_lowercase() <= k)
                    }
                    _ => n,
                };
                s.list.insert(at, new);
                if at as i32 <= s.on && s.on >= 0 {
                    s.on += 1;
                }
                at as i64
            })
        }
        0x182 => state(h, |s: &mut Items| {
            if i < 0 || i as usize >= s.list.len() {
                return -1;
            }
            s.list.remove(i as usize);
            if s.on == i {
                s.on = -1;
            } else if s.on > i {
                s.on -= 1;
            }
            s.list.len() as i64
        }),
        0x184 => state(h, |s: &mut Items| {
            s.list.clear();
            (s.on, s.top, s.anchor) = (-1, 0, 0);
            0
        }),
        0x188 => state(h, |s: &mut Items| s.on as i64),
        0x189 => {
            let t = state(h, |s: &mut Items| {
                s.list.get(i as usize).map(|x| (x.0.clone(), x.1))
            });
            match t {
                None => -1,
                Some((_, d)) if raw => {
                    *(l as *mut i64) = d;
                    8
                }
                Some((t, _)) => cut_wide(&t, l as _, 1 << 20) as i64,
            }
        }
        0x18a => state(h, |s: &mut Items| {
            s.list
                .get(i as usize)
                .map_or(-1, |x| x.0.encode_utf16().count() as i64)
        }),
        0x18b => state(h, |s: &mut Items| s.list.len() as i64),
        0x18f => state(h, |s: &mut Items| find(s, false).unwrap_or(-1) as i64),
        0x1a2 => state(h, |s: &mut Items| find(s, true).unwrap_or(-1) as i64),
        0x199 => state(h, |s: &mut Items| {
            s.list.get(i as usize).map_or(-1, |x| x.1)
        }),
        0x19a => state(h, |s: &mut Items| {
            s.list.get_mut(i as usize).map_or(-1, |x| {
                x.1 = l;
                1
            })
        }),
        _ => return None,
    };
    Some(r)
}

fn list_rows(h: u64) -> i32 {
    let i = info(h);
    let row = state(h, |s: &mut Items| s.row).max(1);
    (i.h / row).max(1)
}

/// Sets the scroll bar to the items, and what is chosen into sight.
unsafe fn list_fit(h: u64, show_it: bool) {
    let rows = list_rows(h);
    let (n, top) = state(h, |s: &mut Items| {
        let n = s.list.len() as i32;
        if show_it && s.on >= 0 {
            if s.on < s.top {
                s.top = s.on;
            } else if s.on >= s.top + rows {
                s.top = s.on - rows + 1;
            }
        }
        s.top = s.top.clamp(0, (n - rows).max(0));
        (n, s.top)
    });
    if info(h).style & WS_VSCROLL != 0 || n > rows && gui(|g| g.wins[&h].class.name == "ListBox") {
        let wants = gui(|g| g.wins[&h].props.contains_key("bar"));
        if wants {
            SetScrollInfo(
                h,
                1,
                [28, 7, 0, (n - 1).max(0) as u32, rows as u32, top as u32, 0].as_ptr(),
                1,
            );
        }
    }
    redraw(h);
}

fn draw_list(h: u64, dc: u64) {
    let i = info(h);
    let (back, ink) = behind(h, dc, 0x134);
    let (list, on, top, row) = state(h, |s: &mut Items| {
        let row = s.row.max(1);
        let k = (i.h / row + 2) as usize;
        let v: Vec<_> = s
            .list
            .iter()
            .skip(s.top as usize)
            .take(k)
            .cloned()
            .collect();
        (v, s.on, s.top, row)
    });
    let multi = i.style & 0x808 != 0;
    let mut y = 0;
    for (k, (t, data, sel)) in list.iter().enumerate() {
        let k = k as i32 + top;
        let r = Rect::new(0, y, i.w, row);
        y += row;
        if r.y >= i.h {
            break;
        }
        let lit = if multi { *sel } else { k == on };
        if i.style & 0x30 != 0 {
            let st = lit as u32 | (!i.on as u32) << 2 | ((k == on && i.focus) as u32) << 4;
            fill(dc, r, back);
            draw_item(h, 2, k as u32, 1, st, dc, r, *data);
            continue;
        }
        fill(dc, r, if lit { accent() } else { back });
        let c = match (i.on, lit) {
            (false, _) => GREY,
            (_, true) => 0xff_ffff,
            _ => ink,
        };
        words(dc, &i.font, Rect::new(4, r.y, 4000, row), t, c, 0x864);
        if multi && k == on && i.focus {
            unsafe { gdi::DrawFocusRect(dc, &[0, r.y, i.w, r.y + row]) };
        }
    }
    if y < i.h {
        fill(dc, Rect::new(0, y, i.w, i.h - y), back);
    }
}

unsafe fn row_height(h: u64, kind: u32) -> i32 {
    let i = info(h);
    let (up, low) = heights(&i.font);
    let own = up + low + 2;
    if i.style & 0x30 != 0 {
        measure(h, kind, 0, own, 0)
    } else {
        own
    }
}

/// Chooses an item as the user does.
unsafe fn list_pick(h: u64, to: i32, keyed: bool) {
    let style = info(h).style;
    let (shift, ctrl) = gui(|g| (g.keys[0x10] & 0x80 != 0, g.keys[0x11] & 0x80 != 0));
    let changed = state(h, |s: &mut Items| {
        let n = s.list.len() as i32;
        if n == 0 {
            return false;
        }
        let to = to.clamp(0, n - 1);
        let was = s.on;
        s.on = to;
        if style & 0x800 != 0 {
            if shift {
                let (a, b) = (s.anchor.min(to), s.anchor.max(to));
                for (k, x) in s.list.iter_mut().enumerate() {
                    x.2 = (a..=b).contains(&(k as i32));
                }
            } else if ctrl && !keyed {
                let x = &mut s.list[to as usize].2;
                *x = !*x;
                s.anchor = to;
            } else {
                for (k, x) in s.list.iter_mut().enumerate() {
                    x.2 = k as i32 == to;
                }
                s.anchor = to;
            }
            return true;
        }
        if style & 8 != 0 && !keyed {
            let x = &mut s.list[to as usize].2;
            *x = !*x;
            return true;
        }
        was != to
    });
    list_fit(h, true);
    if changed && style & 1 != 0 {
        command(h, 1);
    }
}

unsafe extern "win64" fn list_box(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let style = gui(|g| g.wins.get(&h).map_or(0, |w| w.style));
    if let Some(r) = items(h, id, w, l, style & 2 != 0) {
        if matches!(id, 0x180..=0x184) {
            list_fit(h, false);
        }
        return r;
    }
    match id {
        WM_CREATE => {
            state(h, |s: &mut Items| s.on = -1);
            gui(|g| {
                if let Some(x) = g.wins.get_mut(&h)
                    && style & WS_VSCROLL != 0
                {
                    x.props.insert("bar".into(), 1);
                }
            });
            let row = row_height(h, 2);
            state(h, |s: &mut Items| s.row = row);
            list_fit(h, false);
            0
        }
        WM_SETFONT => {
            set_font(h, w);
            if style & 0x30 == 0 {
                let row = row_height(h, 2);
                state(h, |s: &mut Items| s.row = row);
            }
            list_fit(h, false);
            0
        }
        WM_GETFONT => info(h).handle as i64,
        WM_SIZE => {
            list_fit(h, false);
            0
        }
        WM_PAINT | 0x318 => paint(h, if id == WM_PAINT { 0 } else { w }, |dc| draw_list(h, dc)),
        WM_ERASEBKGND => 1,
        WM_ENABLE => {
            redraw(h);
            0
        }
        WM_GETDLGCODE => 0x81,
        WM_SETFOCUS | WM_KILLFOCUS => {
            redraw(h);
            if style & 1 != 0 {
                command(h, if id == WM_SETFOCUS { 4 } else { 5 });
            }
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            focus(h);
            let (_, y) = at(l);
            let (n, k) = state(h, |s: &mut Items| {
                (s.list.len() as i32, s.top + y.div_euclid(s.row.max(1)))
            });
            if k < n {
                gui(|g| g.capture = h);
                list_pick(h, k, false);
                if id == WM_LBUTTONDBLCLK && style & 1 != 0 {
                    command(h, 2);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            if gui(|g| g.capture == h) && style & 8 == 0 {
                let (_, y) = at(l);
                let (k, on) = state(h, |s: &mut Items| {
                    (s.top + y.div_euclid(s.row.max(1)), s.on)
                });
                if k != on {
                    list_pick(h, k, false);
                }
            }
            0
        }
        WM_LBUTTONUP => {
            gui(|g| {
                if g.capture == h {
                    g.capture = 0;
                }
            });
            0
        }
        WM_MOUSEWHEEL => {
            let by = (w >> 16) as i16 as i32;
            state(h, |s: &mut Items| s.top -= by * 3 / 120);
            list_fit(h, false);
            0
        }
        WM_VSCROLL => {
            let page = list_rows(h);
            state(h, |s: &mut Items| match w & 0xffff {
                0 => s.top -= 1,
                1 => s.top += 1,
                2 => s.top -= page,
                3 => s.top += page,
                4 | 5 => s.top = (w >> 16 & 0xffff) as i32,
                6 => s.top = 0,
                7 => s.top = i32::MAX / 2,
                _ => {}
            });
            list_fit(h, false);
            0
        }
        WM_KEYDOWN => {
            let on = state(h, |s: &mut Items| s.on);
            let page = list_rows(h);
            let to = match w {
                0x26 | 0x25 => on - 1,
                0x28 | 0x27 => on + 1,
                0x21 => on - page,
                0x22 => on + page,
                0x24 => 0,
                0x23 => i32::MAX,
                0x20 if style & 8 != 0 => {
                    return {
                        list_pick(h, on, false);
                        0
                    };
                }
                _ => return default(h, id, w, l),
            };
            list_pick(h, to.max(0), true);
            0
        }
        WM_CHAR => {
            if let Some(k) = type_to(h, w) {
                list_pick(h, k, true);
            }
            0
        }
        // LB_SETSEL, for lists with several chosen.
        0x185 => {
            state(h, |s: &mut Items| {
                let n = s.list.len() as i64;
                for (k, x) in s.list.iter_mut().enumerate() {
                    if l == -1 || l as i32 as i64 == -1 || l == k as i64 {
                        x.2 = w != 0;
                    }
                }
                if (0..n).contains(&l) {
                    s.on = l as i32;
                }
            });
            redraw(h);
            0
        }
        0x186 => {
            let r = state(h, |s: &mut Items| {
                let i = w as i32;
                s.on = if i >= 0 && (i as usize) < s.list.len() {
                    i
                } else {
                    -1
                };
                s.on as i64
            });
            list_fit(h, true);
            r
        }
        0x187 => state(h, |s: &mut Items| {
            let multi = style & 0x808 != 0;
            let x = s.list.get(w as usize).map(|x| x.2);
            x.map_or(-1, |x| (if multi { x } else { s.on == w as i32 }) as i64)
        }),
        0x18c => {
            let k = items(h, 0x18f, w, l, false).unwrap_or(-1);
            if k >= 0 {
                list_box(h, 0x186, k as u64, 0);
            }
            k
        }
        0x18e => state(h, |s: &mut Items| s.top as i64),
        0x190 => state(h, |s: &mut Items| {
            s.list.iter().filter(|x| x.2).count() as i64
        }),
        0x191 => state(h, |s: &mut Items| {
            let v: Vec<i32> = (0..s.list.len())
                .filter(|&k| s.list[k].2)
                .map(|k| k as i32)
                .collect();
            let n = v.len().min(w as usize);
            for (k, x) in v[..n].iter().enumerate() {
                *(l as *mut i32).add(k) = *x;
            }
            n as i64
        }),
        0x197 => {
            state(h, |s: &mut Items| s.top = w as i32);
            list_fit(h, false);
            0
        }
        0x198 => {
            let i = info(h);
            let (top, row) = state(h, |s: &mut Items| (s.top, s.row));
            let y = (w as i32 - top) * row;
            *(l as *mut [i32; 4]) = [0, y, i.w, y + row];
            1
        }
        0x19b | 0x183 => {
            let (a, b, on) = if id == 0x19b {
                ((l & 0xffff) as usize, (l >> 16 & 0xffff) as usize, w != 0)
            } else {
                (
                    (w as usize).min(l as usize),
                    (w as usize).max(l as usize),
                    w as i64 <= l,
                )
            };
            state(h, |s: &mut Items| {
                s.list
                    .iter_mut()
                    .enumerate()
                    .filter(|(k, _)| (a..=b).contains(k))
                    .for_each(|(_, x)| x.2 = on)
            });
            redraw(h);
            0
        }
        0x19c => state(h, |s: &mut Items| {
            s.anchor = w as i32;
            0
        }),
        0x19d => state(h, |s: &mut Items| s.anchor as i64),
        0x19e => {
            state(h, |s: &mut Items| s.on = w as i32);
            list_fit(h, true);
            0
        }
        0x19f => state(h, |s: &mut Items| s.on as i64),
        0x1a0 => {
            state(h, |s: &mut Items| s.row = (l as i32).max(1));
            list_fit(h, false);
            0
        }
        0x1a1 => state(h, |s: &mut Items| s.row as i64),
        0x1a7 => {
            state(h, |s: &mut Items| {
                s.list.resize(w as usize, Default::default())
            });
            list_fit(h, false);
            0
        }
        0x1a9 => {
            let (_, y) = at(l);
            state(h, |s: &mut Items| {
                let k = s.top + y.div_euclid(s.row.max(1));
                if k < s.list.len() as i32 {
                    k as i64
                } else {
                    (s.list.len() as i64 - 1).max(0) | 0x1_0000
                }
            })
        }
        _ => default(h, id, w, l),
    }
}

/// Typing goes to the next item that begins so.
unsafe fn type_to(h: u64, c: u64) -> Option<i32> {
    let c = char::from_u32(c as u32).filter(|c| !c.is_control())?;
    let now = kernel::times().0 / 10_000;
    let (t, from) = state(h, |s: &mut Items| {
        if now - s.typed.1 > 1000 {
            s.typed.0.clear();
        }
        s.typed.0.push(c);
        s.typed.1 = now;
        let again = s.typed.0.len() > 1;
        (s.typed.0.clone(), if again { s.on - 1 } else { s.on })
    });
    let t = utf16(&t);
    let k = items(h, 0x18f, from as i64 as u64, t.as_ptr() as i64, false)?;
    (k >= 0).then_some(k as i32)
}

/// A combo box: is it one with a text field?
pub fn typed_in(h: u64) -> u64 {
    state(h, |s: &mut Items| s.inner)
}

unsafe fn combo_choose(h: u64, k: i32, tell: bool) {
    let t = state(h, |s: &mut Items| {
        s.on = if (k as usize) < s.list.len() { k } else { -1 };
        s.list.get(k as usize).map(|x| x.0.clone())
    });
    let e = typed_in(h);
    if tell {
        command(h, 9);
        command(h, 1);
    }
    if e != 0 {
        send_text(e, WM_SETTEXT, 0, &t.unwrap_or_default());
        send(e, 0xb1, 0, -1);
    }
    redraw(h);
}

fn draw_combo(h: u64, dc: u64) {
    let i = info(h);
    let all = Rect::new(0, 0, i.w, i.h);
    let (open, on, inner) = state(h, |s: &mut Items| {
        (
            s.open,
            s.list
                .get(s.on.max(0) as usize)
                .filter(|_| s.on >= 0)
                .cloned()
                .map(|x| (s.on, x)),
            s.inner,
        )
    });
    let (outer, _) = behind(h, dc, 0x135);
    fill(dc, all, outer);
    let line = if i.focus || open { accent() } else { LINE };
    round(dc, all, if i.on { 0xff_ffff } else { 0xf3_f3_f3 }, line);
    let ink = if i.on { 0x40_40_40 } else { GREY };
    for k in 0..4 {
        fill(
            dc,
            Rect::new(i.w - 14 + k, i.h / 2 - 2 + k, 7 - 2 * k, 1),
            ink,
        );
    }
    if inner == 0
        && let Some((k, (t, data, _))) = on
    {
        let r = Rect::new(3, 3, i.w - 22, i.h - 6);
        if i.style & 0x30 != 0 {
            let st = 0x1000 | (!i.on as u32) << 2;
            return draw_item(h, 3, k as u32, 1, st, dc, r, data);
        }
        words(
            dc,
            &i.font,
            Rect::new(6, 0, i.w - 24, i.h),
            &t,
            if i.on { 0 } else { GREY },
            0x8824,
        );
    }
}

/// Opens the list over the window, and waits for a choice.
unsafe fn combo_drop(h: u64) {
    command(h, 7);
    let i = info(h);
    let (n, row, drop, wide_) = state(h, |s: &mut Items| {
        (s.list.len() as i32, s.row.max(1), s.drop, s.wide)
    });
    let rows = n.clamp(1, (drop / row).clamp(5, 30));
    let (w, k) = (i.w.max(wide_), rows * row + 2);
    let bar = n > rows;
    let (key, top) = gui(|g| {
        let r = g.place(h, false);
        let top = g.top_of(h);
        let key = g.handle();
        g.tops.insert(key, Top::new(w, k, sync::thread_id()));
        way::popup(g, key, top, r.x, r.y + r.h);
        (key, top)
    });
    let mut on = state(h, |s: &mut Items| {
        s.open = true;
        s.on
    });
    let mut first = (on - rows / 2).clamp(0, (n - rows).max(0));
    redraw(h);
    let draw = |first: i32, on: i32| {
        let dc = gui(|g| {
            let all = Rect::new(0, 0, w, k);
            g.new_dc(gdi::Dc::new(gdi::Target::Window(key), 0, (0, 0), vec![all]))
        });
        fill(dc, Rect::new(0, 0, w, k), LINE);
        fill(dc, Rect::new(1, 1, w - 2, k - 2), 0xff_ffff);
        let list = state(h, |s: &mut Items| {
            s.list
                .iter()
                .skip(first as usize)
                .take(rows as usize)
                .cloned()
                .collect::<Vec<_>>()
        });
        for (j, (t, data, _)) in list.iter().enumerate() {
            let at = first + j as i32;
            let r = Rect::new(
                1,
                1 + j as i32 * row,
                w - 2 - if bar { BAR } else { 0 },
                row,
            );
            if i.style & 0x30 != 0 {
                draw_item(h, 3, at as u32, 1, (at == on) as u32, dc, r, *data);
                continue;
            }
            if at == on {
                fill(dc, r, accent());
            }
            words(
                dc,
                &i.font,
                Rect::new(6, r.y, r.w - 8, row),
                t,
                if at == on { 0xff_ffff } else { 0 },
                0x8824,
            );
        }
        gui(|g| {
            if bar {
                let s = Scroll {
                    min: 0,
                    max: n - 1,
                    page: rows,
                    pos: first,
                    track: 0,
                };
                draw_bar(g, dc, Rect::new(w - 1 - BAR, 1, BAR, k - 2), &s, true);
            }
            g.dcs.remove(&dc);
        });
    };
    draw(first, on);
    let mut got = None;
    let mut grip: Option<i32> = None;
    let mut over = 0;
    loop {
        let before = (first, on);
        match next_raw(1000) {
            Some(Raw::Motion(t, x, y)) => {
                gui(|g| g.mouse = (t, x, y));
                over = t;
                if let Some(at) = grip {
                    let s = Scroll {
                        min: 0,
                        max: n - 1,
                        page: rows,
                        pos: first,
                        track: 0,
                    };
                    if let Some((_, size)) = thumb(&s, k - 2) {
                        let room = (k - 2 - 2 * BAR - size).max(1);
                        first = ((y - 1 - at - BAR).clamp(0, room) * (n - rows) + room / 2) / room;
                    }
                } else if t == key && (!bar || x < w - BAR) {
                    on = (first + (y - 1).div_euclid(row)).clamp(0, n - 1);
                }
            }
            Some(Raw::Button(t, _, down)) => {
                gui(|g| g.keys[1] = if down { 0x81 } else { 0 });
                let (_, x, y) = gui(|g| g.mouse);
                let here = t == key && over == key;
                if here && bar && x >= w - BAR && down {
                    let s = Scroll {
                        min: 0,
                        max: n - 1,
                        page: rows,
                        pos: first,
                        track: 0,
                    };
                    let (at, size) = thumb(&s, k - 2).unwrap_or((0, 0));
                    match y - 1 {
                        y if y < BAR => first -= 1,
                        y if y >= k - 2 - BAR => first += 1,
                        y if y < at => first -= rows,
                        y if y >= at + size => first += rows,
                        y => grip = Some(y - at),
                    }
                } else if grip.take().is_some() || here && bar && x >= w - BAR {
                } else if here && !down {
                    got = Some(on);
                    break;
                } else if down && !here {
                    break;
                }
            }
            Some(Raw::Wheel(_, by, _)) => first += (by * 1.0).round() as i32,
            Some(Raw::Key(code, true, _)) => match code {
                1 => break,
                28 | 96 => {
                    got = Some(on);
                    break;
                }
                103 | 108 => {
                    on = (on + if code == 108 { 1 } else { -1 }).clamp(0, (n - 1).max(0));
                    if !(first..first + rows).contains(&on) {
                        first = if on < first { on } else { on - rows + 1 };
                    }
                }
                _ => {
                    // The rest is for the text field, without the list.
                    if typed_in(h) != 0 {
                        gui(|g| g.queue_raw(top, Raw::Key(code, true, false)));
                        break;
                    }
                }
            },
            Some(Raw::Done(t)) if t == key => break,
            Some(Raw::Focus(t, false)) if t != key && t != top => break,
            Some(r @ (Raw::Size(..) | Raw::Close(_))) => {
                gui(|g| g.queue_raw(top, r));
                break;
            }
            _ => {}
        }
        first = first.clamp(0, (n - rows).max(0));
        if (first, on) != before {
            draw(first, on);
        }
    }
    gui(|g| {
        way::hide(g, key);
        g.tops.remove(&key);
    });
    state(h, |s: &mut Items| s.open = false);
    redraw(h);
    match got {
        Some(k) if k >= 0 => combo_choose(h, k, true),
        _ => _ = command(h, 10),
    }
    command(h, 8);
}

unsafe fn combo_size(h: u64) {
    let i = info(h);
    let (up, low) = heights(&i.font);
    let high = up + low + 8;
    if i.h != high {
        move_to(h, None, Some((i.w, high)), true);
    }
    let e = typed_in(h);
    if e != 0 {
        move_to(e, Some((3, 3)), Some((i.w - 22, high - 6)), true);
    }
    redraw(h);
}

unsafe extern "win64" fn combo(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let style = gui(|g| g.wins.get(&h).map_or(0, |w| w.style));
    // A list's message for each of a combo box's.
    let same = match id {
        0x143 => 0x180,
        0x144 => 0x182,
        0x146 => 0x18b,
        0x147 => 0x188,
        0x148 => 0x189,
        0x149 => 0x18a,
        0x14a => 0x181,
        0x14b => 0x184,
        0x14c => 0x18f,
        0x150 => 0x199,
        0x151 => 0x19a,
        0x158 => 0x1a2,
        _ => 0,
    };
    if same != 0 {
        let r = items(h, same, w, l, style & 0x100 != 0).unwrap_or(-1);
        if id == 0x14b {
            combo_choose(h, -1, false);
        }
        redraw(h);
        return r;
    }
    match id {
        WM_CREATE => {
            let drop = info(h).h;
            let edit = style & 3 != 3;
            let e = if edit {
                child(
                    "Edit",
                    &info(h).text,
                    WS_VISIBLE | 0x80,
                    0,
                    [3, 3, 10, 10],
                    h,
                    1001,
                )
            } else {
                0
            };
            let row = row_height(h, 3).max(1);
            state(h, |s: &mut Items| {
                (s.on, s.inner, s.drop, s.row) = (-1, e, drop, row)
            });
            combo_size(h);
            0
        }
        WM_SIZE => {
            if state(h, |s: &mut Items| s.row) > 0 {
                let i = info(h);
                let (up, low) = heights(&i.font);
                // Set by the program: with room for the list.
                if i.h > up + low + 8 {
                    state(h, |s: &mut Items| s.drop = i.h);
                }
                combo_size(h);
            }
            0
        }
        WM_SETFONT => {
            set_font(h, w);
            if style & 0x30 == 0 {
                let row = row_height(h, 3);
                state(h, |s: &mut Items| s.row = row);
            }
            let e = typed_in(h);
            if e != 0 {
                send(e, WM_SETFONT, w, 0);
            }
            combo_size(h);
            0
        }
        WM_GETFONT => info(h).handle as i64,
        WM_PAINT | 0x318 => paint(h, if id == WM_PAINT { 0 } else { w }, |dc| {
            draw_combo(h, dc)
        }),
        WM_ERASEBKGND => 1,
        WM_ENABLE => {
            let e = typed_in(h);
            if e != 0 {
                EnableWindow(e, w as Bool);
            }
            redraw(h);
            0
        }
        WM_GETDLGCODE => 0x81,
        WM_SETFOCUS => {
            let e = typed_in(h);
            if e != 0 {
                focus(e);
            } else {
                command(h, 3);
            }
            redraw(h);
            0
        }
        WM_KILLFOCUS => {
            if typed_in(h) == 0 {
                command(h, 4);
            }
            redraw(h);
            0
        }
        WM_COMMAND if l as u64 == typed_in(h) && l != 0 => {
            match w >> 16 {
                0x100 => _ = command(h, 3),
                0x200 => _ = command(h, 4),
                0x300 => {
                    state(h, |s: &mut Items| s.on = -1);
                    command(h, 5);
                }
                0x400 => _ = command(h, 6),
                _ => {}
            }
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            focus(h);
            combo_drop(h);
            0
        }
        WM_MOUSEWHEEL | WM_KEYDOWN => {
            let (on, n) = state(h, |s: &mut Items| (s.on, s.list.len() as i32));
            let by = match (id, w) {
                (WM_MOUSEWHEEL, _) => -((w >> 16) as i16 as i32).signum(),
                (_, 0x26) => -1,
                (_, 0x28) if gui(|g| g.keys[0x12] & 0x80 != 0) => {
                    return {
                        combo_drop(h);
                        0
                    };
                }
                (_, 0x28) => 1,
                (_, 0x73) => {
                    return {
                        combo_drop(h);
                        0
                    };
                }
                (WM_KEYDOWN, 0xd) => {
                    let p = gui(|g| g.wins.get(&h).map_or(0, |w| w.parent));
                    let boxed = gui(|g| g.wins.get(&p).is_some_and(|w| named(w, "ComboBoxEx32")));
                    return if boxed { send(p, id, w, l) } else { 0 };
                }
                _ => return default(h, id, w, l),
            };
            let to = (on + by).clamp(0, (n - 1).max(0));
            if n > 0 && to != on {
                combo_choose(h, to, true);
            }
            0
        }
        WM_CHAR => {
            if let Some(k) = type_to(h, w) {
                combo_choose(h, k, true);
            }
            0
        }
        WM_SETTEXT | WM_GETTEXT | WM_GETTEXTLENGTH => {
            let e = typed_in(h);
            if e != 0 {
                return send(e, id, w, l);
            }
            let t = state(h, |s: &mut Items| {
                s.list
                    .get(s.on.max(0) as usize)
                    .filter(|_| s.on >= 0)
                    .map(|x| x.0.clone())
            })
            .unwrap_or_default();
            match id {
                WM_GETTEXT => cut_wide(&t, l as _, w as usize) as i64,
                WM_GETTEXTLENGTH => t.encode_utf16().count() as i64,
                _ => 0,
            }
        }
        0x140 => {
            let r = send(typed_in(h), 0xb0, 0, 0);
            for (p, v) in [(w, r & 0xffff), (l as u64, r >> 16 & 0xffff)] {
                if p != 0 {
                    *(p as *mut u32) = v as u32;
                }
            }
            r
        }
        0x141 => send(typed_in(h), 0xc5, w, 0),
        0x142 => send(
            typed_in(h),
            0xb1,
            l as u64 & 0xffff,
            (l >> 16) as i16 as i64,
        ),
        0x14d => {
            let k = items(h, 0x18f, w, l, false).unwrap_or(-1);
            if k >= 0 {
                combo_choose(h, k as i32, false);
            }
            k
        }
        0x14e => {
            combo_choose(h, w as i32, false);
            state(h, |s: &mut Items| s.on as i64)
        }
        0x14f => {
            if w != 0 && !state(h, |s: &mut Items| s.open) {
                combo_drop(h);
            }
            1
        }
        0x153 => {
            if w as i32 != -1 {
                state(h, |s: &mut Items| s.row = (l as i32).max(1));
            }
            0
        }
        0x154 => state(h, |s: &mut Items| s.row as i64),
        0x157 => state(h, |s: &mut Items| s.open as i64),
        0x15f => info(h).w.max(state(h, |s: &mut Items| s.wide)) as i64,
        0x160 => {
            state(h, |s: &mut Items| s.wide = w as i32);
            w as i64
        }
        0x15b => state(h, |s: &mut Items| s.limit as i64),
        _ => default(h, id, w, l),
    }
}

unsafe extern "win64" fn scroll_bar(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let i = info(h);
    let down = i.style & 1 != 0;
    let all = Rect::new(0, 0, i.w, i.h);
    match id {
        WM_PAINT => paint(h, 0, |dc| {
            gui(|g| {
                let Some(d) = g.dcs.get(&dc).map(|d| d.at) else {
                    return;
                };
                let s = g.wins[&h].scroll[down as usize];
                user::draw_bar(g, dc, Rect::new(d.0, d.1, i.w, i.h), &s, down);
            })
        }),
        WM_ERASEBKGND => 1,
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let r = gui(|g| g.place(h, true));
            let (x, y) = at(l);
            let what = if down { WM_VSCROLL } else { WM_HSCROLL };
            let _ = all;
            track_bar(h, i.parent, what, r, down, if down { y } else { x });
            0
        }
        0xe0 => SetScrollPos(h, 2, w as i32, l as Bool) as i64,
        0xe1 => GetScrollPos(h, 2) as i64,
        0xe2 => SetScrollRange(h, 2, w as i32, l as i32, 0) as i64,
        0xe9 => SetScrollInfo(h, 2, l as _, w as Bool) as i64,
        0xea => GetScrollInfo(h, 2, l as _) as i64,
        _ => default(h, id, w, l),
    }
}

/// A short message in a window of its own.
pub fn tell(title: &str, text: &str) {
    if way::possible() {
        dialog::message(0, text, title, 0x10);
    }
}

api! { table;
    fn InitCommonControls() {}
    fn InitCommonControlsEx(_p: u64) -> Bool { 1 }
    fn DrawFrameControl(dc: u64, r: *const [i32; 4], kind: u32, st: u32) -> Bool {
        let q = *r;
        let r = Rect::new(q[0], q[1], q[2] - q[0], q[3] - q[1]);
        let grey = st & 0x100 != 0;
        fill(dc, r, if st & 0x200 != 0 { 0xcc_e4_f7 } else { 0xfd_fd_fd });
        frame(dc, r, if grey { 0xcf_cf_cf } else { LINE });
        let ink = if grey { GREY } else { 0x40_40_40 };
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        if kind == 3 {
            for k in 0..4 {
                let q = match st & 3 {
                    0 => Rect::new(x - k, y - 2 + k, 2 * k + 1, 1),
                    1 => Rect::new(x - 3 + k, y - 2 + k, 7 - 2 * k, 1),
                    2 => Rect::new(x - 2 + k, y - k, 1, 2 * k + 1),
                    _ => Rect::new(x - 2 + k, y - 3 + k, 1, 7 - 2 * k),
                };
                fill(dc, q, ink);
            }
        } else if kind == 4 && st & 0x400 != 0 {
            gui(|g| g.draw(dc, |p, d, _| tick(p, x - 4 + d.at.0, y - 4 + d.at.1, ink)));
        }
        1
    }
    fn DrawEdge(dc: u64, r: *mut [i32; 4], kind: u32, f: u32) -> Bool {
        let q = *r;
        let c = if kind & 2 != 0 || kind & 8 != 0 { 0xa0_a0_a0 } else { 0xd0_d0_d0 };
        if f & 1 != 0 { fill(dc, Rect::new(q[0], q[1], 1, q[3] - q[1]), c); }
        if f & 2 != 0 { fill(dc, Rect::new(q[0], q[1], q[2] - q[0], 1), c); }
        if f & 4 != 0 { fill(dc, Rect::new(q[2] - 1, q[1], 1, q[3] - q[1]), c); }
        if f & 8 != 0 { fill(dc, Rect::new(q[0], q[3] - 1, q[2] - q[0], 1), c); }
        if f & 0x800 != 0 { fill(dc, Rect::new(q[0] + 1, q[1] + 1, q[2] - q[0] - 2, q[3] - q[1] - 2), 0xf0_f0_f0); }
        if f & 0x2000 != 0 { *r = [q[0] + 1, q[1] + 1, q[2] - 1, q[3] - 1]; }
        1
    }
}
