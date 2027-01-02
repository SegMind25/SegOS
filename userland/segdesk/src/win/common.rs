//! comctl32's controls: status bars, progress, sliders, up-downs, tool
//! bars, tabs, lists with columns, and trees.

use super::controls::*;
use super::gdi::heights;
use super::user::*;
use super::*;
use crate::gfx::Rect;

pub fn classes() -> Vec<(&'static str, Control, u32)> {
    vec![
        ("msctls_statusbar32", status, 0),
        ("msctls_progress32", progress, 0),
        ("msctls_trackbar32", slider, 0),
        ("msctls_updown32", updown, 0),
        ("ToolbarWindow32", toolbar, 0),
        ("SysTabControl32", tabs, 0),
        ("SysListView32", list_view, 0),
        ("SysTreeView32", tree, 0),
        ("SysHeader32", nothing, 0),
        ("tooltips_class32", nothing, 0),
        ("ReBarWindow32", rebar, 0),
        ("ComboBoxEx32", combo_ex, 0),
        ("SysLink", link, 0),
    ]
}

/// WM_NOTIFY with nothing but its head, or with more after it.
fn notify(h: u64, code: i32, more: &[u64]) -> i64 {
    let (p, id) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.parent, w.id)));
    let mut n = vec![h, id, code as u32 as u64];
    n.extend(more);
    send(p, WM_NOTIFY, id, n.as_ptr() as i64)
}

/// What all of these do alike.
unsafe fn usual(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_SETFONT => {
            set_font(h, w);
            0
        }
        WM_GETFONT => info(h).handle as i64,
        WM_ERASEBKGND => 1,
        WM_ENABLE | WM_SETFOCUS | WM_KILLFOCUS => {
            redraw(h);
            0
        }
        WM_GETDLGCODE => 0x81,
        _ => default(h, id, w, l),
    }
}

unsafe extern "win64" fn nothing(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let i = info(h);
            fill(dc, Rect::new(0, 0, i.w, i.h), 0xf0_f0_f0);
        }),
        _ => usual(h, id, w, l),
    }
}

/// A label with links in it: <a>…</a>.
unsafe extern "win64" fn link(h: u64, id: u32, w: u64, l: i64) -> i64 {
    match id {
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let i = info(h);
            let (back, _) = behind(h, dc, 0x138);
            fill(dc, Rect::new(0, 0, i.w, i.h), back);
            let mut t = String::new();
            let mut tag = false;
            for c in i.text.chars() {
                match c {
                    '<' => tag = true,
                    '>' => tag = false,
                    c if !tag => t.push(c),
                    _ => {}
                }
            }
            let ink = if i.text.contains("<a") { accent() } else { 0 };
            words(dc, &i.font, Rect::new(0, 0, i.w, i.h), &t, ink, 0x810);
        }),
        WM_LBUTTONUP => {
            let i = info(h);
            // NMLINK: which link, and where it leads.
            let mut n = vec![0u64; 2 + 12 + 521];
            if let Some(u) = i
                .text
                .split("href=\"")
                .nth(1)
                .and_then(|u| u.split('"').next())
            {
                let to = (n.as_mut_ptr() as *mut u8).add(8 + 16 + 96);
                cut_wide(u, to as _, 2083);
            }
            notify(h, -2, &n);
            0
        }
        _ => usual(h, id, w, l),
    }
}

#[derive(Default)]
struct Status {
    parts: Vec<(i32, String)>,
    simple: Option<String>,
}

unsafe extern "win64" fn status(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let part_at = |k: usize| {
        let i = info(h);
        state(h, |s: &mut Status| {
            let from = if k == 0 {
                0
            } else {
                s.parts.get(k - 1).map_or(0, |p| p.0)
            };
            let to = s
                .parts
                .get(k)
                .map_or(i.w, |p| if p.0 < 0 { i.w } else { p.0 });
            Rect::new(from, 2, to - from, i.h - 2)
        })
    };
    match id {
        WM_CREATE => {
            let t = info(h).text;
            state(h, |s: &mut Status| s.parts = vec![(-1, t)]);
            status(h, WM_SIZE, 0, 0)
        }
        WM_SIZE => {
            // Along the bottom of its parent.
            let i = info(h);
            let (a, b) = heights(&i.font);
            let p = gui(|g| g.place(i.parent, true));
            let k = a + b + 8;
            let was = gui(|g| g.wins[&h].rect);
            let to = Rect::new(0, p.h - k, p.w, k);
            if was != to {
                move_to(h, Some((to.x, to.y)), Some((to.w, to.h)), true);
            }
            0
        }
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let i = info(h);
            fill(dc, Rect::new(0, 0, i.w, i.h), 0xf0_f0_f0);
            fill(dc, Rect::new(0, 0, i.w, 1), 0xd7_d7_d7);
            let (parts, simple) = state(h, |s: &mut Status| (s.parts.clone(), s.simple.clone()));
            if let Some(t) = simple {
                words(dc, &i.font, Rect::new(5, 2, i.w - 8, i.h - 2), &t, 0, 0x824);
                return;
            }
            for (k, (_, t)) in parts.iter().enumerate() {
                let r = part_at(k);
                if k > 0 {
                    fill(dc, Rect::new(r.x, 4, 1, i.h - 7), 0xd7_d7_d7);
                }
                let side = t.chars().take_while(|c| *c == '\t').count().min(2);
                let f = 0x824 | side as u32;
                words(
                    dc,
                    &i.font,
                    Rect::new(r.x + 5, r.y, r.w - 8, r.h),
                    t.trim_start_matches('\t'),
                    0,
                    f,
                );
            }
        }),
        WM_SETTEXT | 0x401 | 0x40b => {
            let t = if l == 0 {
                String::new()
            } else if id == 0x401 {
                narrow(l as _)
            } else {
                wide(l as _)
            };
            let k = if id == WM_SETTEXT {
                0
            } else {
                w as usize & 0xff
            };
            let same = state(h, |s: &mut Status| {
                if k == 255 {
                    s.simple = Some(t);
                    return false;
                }
                match s.parts.get_mut(k) {
                    Some(p) if p.1 != t => {
                        p.1 = t;
                        false
                    }
                    _ => true,
                }
            });
            if !same {
                redraw(h);
            }
            1
        }
        0x402 | 0x40d => {
            let t = state(h, |s: &mut Status| {
                s.parts.get(w as usize & 0xff).map(|p| p.1.clone())
            })
            .unwrap_or_default();
            cut_wide(&t, l as _, 4096) as i64
        }
        0x403 | 0x40c => state(h, |s: &mut Status| {
            s.parts
                .get(w as usize & 0xff)
                .map_or(0, |p| p.1.encode_utf16().count() as i64)
        }),
        0x404 => {
            state(h, |s: &mut Status| {
                // (Windows has 256 parts at most.)
                s.parts.resize((w as usize).min(256), (-1, String::new()));
                for (k, part) in s.parts.iter_mut().enumerate() {
                    part.0 = *(l as *const i32).add(k);
                }
            });
            redraw(h);
            1
        }
        0x406 => state(h, |s: &mut Status| s.parts.len() as i64),
        0x407 => {
            *(l as *mut [i32; 3]) = [0, 0, 1];
            1
        }
        0x409 => {
            state(h, |s: &mut Status| s.simple = (w != 0).then(String::new));
            redraw(h);
            0
        }
        0x40a => {
            let r = part_at(w as usize);
            *(l as *mut [i32; 4]) = [r.x, r.y, r.x + r.w, r.y + r.h];
            1
        }
        _ => usual(h, id, w, l),
    }
}

/// A value between two others: progress, sliders, up-downs.
struct Range {
    min: i32,
    max: i32,
    pos: i32,
    step: i32,
    page: i32,
    buddy: u64,
    held: i32,
}

impl Default for Range {
    fn default() -> Range {
        Range {
            min: 0,
            max: 100,
            pos: 0,
            step: 10,
            page: 20,
            buddy: 0,
            held: 0,
        }
    }
}

impl Range {
    fn set(&mut self, v: i32) -> i32 {
        let (a, b) = (self.min.min(self.max), self.min.max(self.max));
        std::mem::replace(&mut self.pos, v.clamp(a, b))
    }
}

unsafe extern "win64" fn progress(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let r = match id {
        WM_PAINT => {
            return paint(h, w, |dc| {
                let i = info(h);
                let (at, all) = state(h, |s: &mut Range| (s.pos - s.min, (s.max - s.min).max(1)));
                let q = Rect::new(0, 0, i.w, i.h);
                fill(dc, q, 0xe6_e6_e6);
                if i.style & 4 != 0 {
                    let n = (i.h as i64 * at as i64 / all as i64) as i32;
                    fill(dc, Rect::new(0, i.h - n, i.w, n), accent());
                } else {
                    fill(
                        dc,
                        Rect::new(0, 0, (i.w as i64 * at as i64 / all as i64) as i32, i.h),
                        accent(),
                    );
                }
                frame(dc, q, 0xbc_bc_bc);
            });
        }
        0x401 | 0x406 => state(h, |s: &mut Range| {
            (s.min, s.max) = if id == 0x406 {
                (w as i32, l as i32)
            } else {
                ((l & 0xffff) as i32, (l >> 16 & 0xffff) as i32)
            };
            s.set(s.pos);
            0
        }),
        0x402 => state(h, |s: &mut Range| s.set(w as i32)),
        0x403 => state(h, |s: &mut Range| s.set(s.pos + w as i32)),
        0x404 => state(h, |s: &mut Range| std::mem::replace(&mut s.step, w as i32)),
        0x405 => state(h, |s: &mut Range| {
            let to = if s.pos >= s.max {
                s.min
            } else {
                s.pos + s.step
            };
            s.set(to)
        }),
        0x407 => return state(h, |s: &mut Range| if w != 0 { s.min } else { s.max }) as i64,
        0x408 => return state(h, |s: &mut Range| s.pos) as i64,
        _ => return usual(h, id, w, l),
    };
    redraw(h);
    r as i64
}

unsafe extern "win64" fn slider(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let i = info(h);
    let up = i.style & 2 != 0;
    let long = if up { i.h } else { i.w };
    let to_x = |s: &Range| {
        8 + ((s.pos - s.min) as i64 * (long - 16) as i64 / (s.max - s.min).max(1) as i64) as i32
    };
    let tell = |code: u64| {
        let p = state(h, |s: &mut Range| s.pos);
        let at = if code == 5 || code == 4 {
            (p as u64 & 0xffff) << 16
        } else {
            0
        };
        send(
            i.parent,
            if up { WM_VSCROLL } else { WM_HSCROLL },
            code | at,
            h as i64,
        );
        redraw(h);
    };
    let to_mouse = |l: i64| {
        let (x, y) = at(l);
        let x = if up { y } else { x };
        state(h, |s: &mut Range| {
            let v = ((x - 8) as i64 * (s.max - s.min) as i64 + (long - 16) as i64 / 2)
                .div_euclid((long - 16).max(1) as i64);
            s.set(s.min + v as i32) != s.pos
        })
    };
    match id {
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let (back, _) = behind(h, dc, 0x138);
            fill(dc, Rect::new(0, 0, i.w, i.h), back);
            let x = state(h, |s: &mut Range| to_x(s));
            let c = if i.on { accent() } else { LINE };
            if up {
                fill(dc, Rect::new(i.w / 2 - 2, 8, 4, i.h - 16), 0xc8_c8_c8);
                round(dc, Rect::new(i.w / 2 - 10, x - 5, 20, 10), c, c);
            } else {
                let y = (i.h / 2).min(16);
                fill(dc, Rect::new(8, y - 2, i.w - 16, 4), 0xc8_c8_c8);
                round(dc, Rect::new(x - 5, y - 10, 10, 20), c, c);
            }
            if i.focus {
                gdi::DrawFocusRect(dc, &[0, 0, i.w, i.h]);
            }
        }),
        WM_LBUTTONDOWN => {
            focus(h);
            gui(|g| g.capture = h);
            state(h, |s: &mut Range| s.held = 1);
            to_mouse(l);
            tell(5);
            0
        }
        WM_MOUSEMOVE => {
            if state(h, |s: &mut Range| s.held) != 0 && to_mouse(l) {
                tell(5);
            }
            0
        }
        WM_LBUTTONUP => {
            if state(h, |s: &mut Range| std::mem::take(&mut s.held)) != 0 {
                gui(|g| g.capture = 0);
                tell(4);
                tell(8);
            }
            0
        }
        WM_KEYDOWN | WM_MOUSEWHEEL => {
            let (step, page) = state(h, |s: &mut Range| (1.max(s.step / 10), s.page));
            let (by, code) = match (id, w) {
                (WM_MOUSEWHEEL, _) => (((w >> 16) as i16 as i32).signum() * step, 1),
                (_, 0x25 | 0x26) => (-step, 0),
                (_, 0x27 | 0x28) => (step, 1),
                (_, 0x21) => (-page, 2),
                (_, 0x22) => (page, 3),
                (_, 0x24) => (i32::MIN / 2, 6),
                (_, 0x23) => (i32::MAX / 2, 7),
                _ => return default(h, id, w, l),
            };
            state(h, |s: &mut Range| s.set(s.pos.saturating_add(by)));
            tell(code);
            tell(8);
            0
        }
        0x400 => state(h, |s: &mut Range| s.pos) as i64,
        0x401 => state(h, |s: &mut Range| s.min) as i64,
        0x402 => state(h, |s: &mut Range| s.max) as i64,
        0x405 => {
            state(h, |s: &mut Range| s.set(l as i32));
            redraw(h);
            0
        }
        0x406..=0x408 => {
            state(h, |s: &mut Range| {
                match id {
                    0x406 => (s.min, s.max) = ((l as i16) as i32, (l >> 16) as i16 as i32),
                    0x407 => s.min = l as i32,
                    _ => s.max = l as i32,
                }
                s.set(s.pos);
            });
            redraw(h);
            0
        }
        0x415 => state(h, |s: &mut Range| std::mem::replace(&mut s.page, l as i32)) as i64,
        0x416 => state(h, |s: &mut Range| s.page) as i64,
        WM_GETDLGCODE => 1,
        _ => usual(h, id, w, l),
    }
}

unsafe extern "win64" fn updown(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let i = info(h);
    let show = || {
        let (b, v) = state(h, |s: &mut Range| (s.buddy, s.pos));
        if b != 0 && i.style & 2 != 0 {
            send_text(b, WM_SETTEXT, 0, &v.to_string());
        }
    };
    let read = || {
        let b = state(h, |s: &mut Range| s.buddy);
        if b != 0 && i.style & 2 != 0 {
            let mut t = [0u16; 32];
            GetWindowTextW(b, t.as_mut_ptr(), 32);
            if let Ok(v) = wide(t.as_ptr()).trim().parse() {
                state(h, |s: &mut Range| s.set(v));
            }
        }
    };
    let turn = |by: i32| {
        read();
        let (pos, up) = state(h, |s: &mut Range| {
            (s.pos, if s.max < s.min { -by } else { by })
        });
        // NMUPDOWN: the program may refuse.
        if notify(h, -722, &[pos as u32 as u64 | (up as u32 as u64) << 32]) != 0 {
            return;
        }
        state(h, |s: &mut Range| {
            let to = pos + up;
            let (a, b) = (s.min.min(s.max), s.min.max(s.max));
            let to = if i.style & 1 != 0 && to > b {
                a
            } else if i.style & 1 != 0 && to < a {
                b
            } else {
                to
            };
            s.set(to)
        });
        show();
        let p = state(h, |s: &mut Range| s.pos);
        send(
            i.parent,
            if i.style & 0x40 != 0 {
                WM_HSCROLL
            } else {
                WM_VSCROLL
            },
            4 | (p as u64 & 0xffff) << 16,
            h as i64,
        );
    };
    let fit = |b: u64| {
        if i.style & 4 == 0 || b == 0 {
            return;
        }
        // At the right of its field, which gives it the room.
        let r = gui(|g| g.wins.get(&b).map(|w| w.rect));
        if let Some(r) = r {
            move_to(b, None, Some((r.w - 17, r.h)), true);
            move_to(h, Some((r.x + r.w - 17, r.y)), Some((17, r.h)), true);
        }
    };
    match id {
        WM_CREATE => {
            state(h, |s: &mut Range| (s.min, s.max) = (100, 0));
            if i.style & 0x10 != 0 {
                let b = gui(|g| {
                    let l = &g.wins[&i.parent].children;
                    let n = l.iter().position(|&c| c == h).unwrap_or(0);
                    n.checked_sub(1).map_or(0, |n| l[n])
                });
                state(h, |s: &mut Range| s.buddy = b);
                fit(b);
            }
            0
        }
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let m = i.h / 2;
            round(dc, Rect::new(0, 0, i.w, m), 0xfd_fd_fd, LINE);
            round(dc, Rect::new(0, m, i.w, i.h - m), 0xfd_fd_fd, LINE);
            for k in 0..3 {
                fill(
                    dc,
                    Rect::new(i.w / 2 - k, m / 2 - 1 + k, 2 * k + 1, 1),
                    0x40_40_40,
                );
                fill(
                    dc,
                    Rect::new(i.w / 2 - k, m + (i.h - m) / 2 + 1 - k, 2 * k + 1, 1),
                    0x40_40_40,
                );
            }
        }),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let by = if at(l).1 < i.h / 2 { 1 } else { -1 };
            gui(|g| g.capture = h);
            state(h, |s: &mut Range| s.held = by);
            turn(by);
            SetTimer(h, 1, 350, 0);
            0
        }
        WM_TIMER => {
            let by = state(h, |s: &mut Range| s.held);
            if by != 0 {
                turn(by);
                SetTimer(h, 1, 50, 0);
            }
            0
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            state(h, |s: &mut Range| s.held = 0);
            KillTimer(h, 1);
            gui(|g| {
                if g.capture == h {
                    g.capture = 0;
                }
            });
            0
        }
        0x465 | 0x46f => {
            state(h, |s: &mut Range| {
                (s.max, s.min) = if id == 0x465 {
                    ((l as i16) as i32, (l >> 16) as i16 as i32)
                } else {
                    (l as i32, w as i32)
                };
            });
            0
        }
        0x467 | 0x471 => {
            let v = if id == 0x467 {
                l as i16 as i32
            } else {
                l as i32
            };
            let was = state(h, |s: &mut Range| s.set(v));
            show();
            was as i64
        }
        0x468 | 0x472 => {
            read();
            let v = state(h, |s: &mut Range| s.pos) as i64;
            if id == 0x468 { v & 0xffff } else { v }
        }
        0x469 => {
            let was = state(h, |s: &mut Range| std::mem::replace(&mut s.buddy, w));
            fit(w);
            was as i64
        }
        0x46a => state(h, |s: &mut Range| s.buddy) as i64,
        0x405 => {
            *(l as *mut u32) = 1;
            1
        }
        _ => usual(h, id, w, l),
    }
}

/// Pictures of one size: what tool bars, lists and trees show.
#[derive(Default, Clone)]
struct Pictures {
    w: i32,
    h: i32,
    list: Vec<Vec<u32>>,
}

fn pictures<R>(i: u64, f: impl FnOnce(&mut Pictures) -> R) -> R {
    // (Kept as a window's state is: the numbers are never the same.)
    state(i, f)
}

fn picture(dc: u64, i: u64, n: i32, x: i32, y: i32) {
    if i == 0 || n < 0 {
        return;
    }
    let Some((px, w, h)) = pictures(i, |p| p.list.get(n as usize).map(|x| (x.clone(), p.w, p.h)))
    else {
        return;
    };
    gui(|g| {
        let Some(d) = g.dcs.get(&dc) else { return };
        let r = d.rect(x, y, x + w, y + h);
        g.lay(dc, r, &px, w, h);
    });
}

/// Cuts a bitmap into pictures; `mask` is the colour that is not drawn,
/// or a bitmap whose white is not.
unsafe fn add_strip(i: u64, bitmap: u64, mask: Result<u64, u32>) -> i32 {
    let read = |h: u64| {
        gui(|g| match g.object(h) {
            Some(gdi::Object::Bitmap(b)) => {
                let alpha = b.dib.as_ref().is_some_and(|d| d.1.bits == 32);
                let px = match &b.dib {
                    Some((p, d)) => d.load(*p),
                    None => b.px,
                };
                Some((b.w, b.h, px, alpha))
            }
            _ => None,
        })
    };
    let Some((w, h, mut px, _)) = read(bitmap) else {
        return -1;
    };
    let alpha = px.iter().any(|p| !matches!(p >> 24, 0 | 255));
    if alpha {
        for p in &mut px {
            let a = *p >> 24;
            let c = |i: u32| ((*p >> i & 0xff) * a / 255) << i;
            *p = a << 24 | c(16) | c(8) | c(0);
        }
    } else {
        let m = match mask {
            Ok(m) => read(m).map(|m| m.2),
            Err(_) => None,
        };
        // CLR_DEFAULT: the colour of the first corner.
        let key = match mask {
            Err(0xff00_0000) => Some(px[0] & 0xff_ffff),
            Err(u32::MAX) | Ok(_) => None,
            Err(c) => Some(gdi::colour(c)),
        };
        for (k, p) in px.iter_mut().enumerate() {
            let off = m
                .as_ref()
                .is_some_and(|m| m.get(k).is_some_and(|m| m & 1 != 0))
                || key == Some(*p & 0xff_ffff);
            *p = if off { 0 } else { *p | 0xff00_0000 };
        }
    }
    pictures(i, |p| {
        let first = p.list.len() as i32;
        for k in 0..w / p.w.max(1) {
            let one = (0..p.w * p.h).map(|j| {
                let (x, y) = (k * p.w + j % p.w, j / p.w);
                if y < h { px[(y * w + x) as usize] } else { 0 }
            });
            p.list.push(one.collect());
        }
        first
    })
}

#[derive(Clone, Default)]
struct Tool {
    image: i32,
    id: i32,
    state: u8,
    style: u8,
    data: u64,
    text: String,
    wide: i32,
}

#[derive(Default)]
struct Tools {
    list: Vec<Tool>,
    images: u64,
    own: u64,
    size: (i32, i32),
    bitmap: (i32, i32),
    hot: Option<usize>,
    down: Option<usize>,
    strings: Vec<String>,
}

fn tool_places(h: u64) -> Vec<Rect> {
    let i = info(h);
    let list = state(h, |t: &mut Tools| (t.list.clone(), t.size, t.bitmap));
    let ((tools, size, bm), mut x) = (list, 0);
    let (up, low) = heights(&i.font);
    tools
        .iter()
        .map(|t| {
            if t.state & 8 != 0 {
                return Rect::new(x, 0, 0, 0);
            }
            let text = if t.text.is_empty() {
                0
            } else {
                gui(|g| g.text_width(&i.font, &gdi::unmark(&t.text).0))
            };
            let list = i.style & 0x1000 != 0;
            let w = match () {
                _ if t.style & 1 != 0 => {
                    if t.image > 0 {
                        t.image
                    } else {
                        8
                    }
                }
                _ if t.wide > 0 => t.wide,
                _ if text == 0 => size.0.max(bm.0 + 7),
                _ if list => bm.0 + text + 14,
                _ => (text + 10).max(size.0).max(bm.0 + 7),
            } + if t.style & 8 != 0 { 12 } else { 0 };
            let k = size
                .1
                .max(bm.1 + 6 + if text > 0 && !list { up + low } else { 0 });
            x += w;
            Rect::new(x - w, 1, w, k)
        })
        .collect()
}

unsafe fn tool_fit(h: u64) {
    let i = info(h);
    if i.style & 0x44 == 0x44 || i.style & 8 != 0 {
        return redraw(h);
    }
    let k = tool_places(h).iter().map(|r| r.h).max().unwrap_or(22) + 4;
    let p = gui(|g| g.place(i.parent, true));
    if i.style & 3 == 1 || i.style & 3 == 0 {
        move_to(h, Some((0, 0)), Some((p.w, k)), true);
    } else if i.style & 3 == 3 {
        move_to(h, Some((0, p.h - k)), Some((p.w, k)), true);
    }
    redraw(h);
}

unsafe extern "win64" fn toolbar(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let find = |id: u64| {
        state(h, |t: &mut Tools| {
            t.list.iter().position(|b| b.id == id as i32)
        })
    };
    let flag = |bit: u8, on: bool| {
        if let Some(k) = find(w) {
            state(h, |t: &mut Tools| {
                let s = &mut t.list[k].state;
                *s = if on { *s | bit } else { *s & !bit };
            });
            redraw(h);
        }
        1
    };
    let is = |bit: u8| {
        find(w).is_some_and(|k| state(h, |t: &mut Tools| t.list[k].state & bit != 0)) as i64
    };
    let hit = |l: i64| {
        let (x, y) = at(l);
        let k = tool_places(h).iter().position(|r| r.contains(x, y))?;
        state(h, |t: &mut Tools| {
            (t.list[k].style & 1 == 0 && t.list[k].state & 4 != 0).then_some(k)
        })
    };
    match id {
        WM_CREATE => {
            state(h, |t: &mut Tools| (t.size, t.bitmap) = ((23, 22), (16, 15)));
            0
        }
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let i = info(h);
            fill(dc, Rect::new(0, 0, i.w, i.h), 0xf5_f5_f5);
            let places = tool_places(h);
            let (list, images, hot, down) =
                state(h, |t: &mut Tools| (t.list.clone(), t.images, t.hot, t.down));
            for (k, (t, r)) in list.iter().zip(places).enumerate() {
                if t.state & 8 != 0 {
                    continue;
                }
                if t.style & 1 != 0 {
                    fill(
                        dc,
                        Rect::new(r.x + r.w / 2, r.y + 3, 1, r.h - 6),
                        0xd0_d0_d0,
                    );
                    continue;
                }
                let on = t.state & 4 != 0;
                let held = t.state & 3 != 0 || down == Some(k) && hot == Some(k);
                if held || hot == Some(k) && on {
                    round(
                        dc,
                        r,
                        if held { 0xcc_e4_f7 } else { 0xe5_f1_fb },
                        0x90_c0_e8,
                    );
                }
                let (iw, ih) = pictures(images, |p| (p.w, p.h));
                let ink = if on { 0 } else { GREY };
                if i.style & 0x1000 != 0 || t.text.is_empty() {
                    let x = if t.text.is_empty() {
                        r.x + (r.w - iw) / 2
                    } else {
                        r.x + 4
                    };
                    picture(dc, images, t.image, x, r.y + (r.h - ih) / 2);
                    let left = if t.image >= 0 && images != 0 {
                        iw + 8
                    } else {
                        6
                    };
                    words(
                        dc,
                        &i.font,
                        Rect::new(r.x + left, r.y, r.w - left, r.h),
                        &t.text,
                        ink,
                        0x24,
                    );
                } else {
                    picture(dc, images, t.image, r.x + (r.w - iw) / 2, r.y + 3);
                    words(
                        dc,
                        &i.font,
                        Rect::new(r.x, r.y + ih + 4, r.w, r.h - ih - 4),
                        &t.text,
                        ink,
                        0x21,
                    );
                }
                if !on {
                    // Pale: half of what is behind over it.
                    gui(|g| {
                        let Some(d) = g.dcs.get(&dc) else { return };
                        let q = d.rect(r.x + 1, r.y + 1, r.x + r.w - 1, r.y + r.h - 1);
                        g.lay(dc, q, &[0x907a_7a7a + 0x1010_1010], 1, 1);
                    });
                }
            }
        }),
        WM_SIZE | 0x421 => {
            if id == 0x421 {
                tool_fit(h);
            } else if info(h).style & 4 == 0 {
                let p = gui(|g| {
                    g.wins
                        .get(&h)
                        .map(|w| (g.place(w.parent, true).w, w.rect.w))
                });
                if p.is_some_and(|p| p.0 != p.1) {
                    tool_fit(h);
                }
            }
            0
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE => {
            let on = if id == WM_MOUSEMOVE { hit(l) } else { None };
            if id == WM_MOUSEMOVE {
                gui(|g| g.wins.get_mut(&h).map(|w| w.leave = true));
            }
            if state(h, |t: &mut Tools| std::mem::replace(&mut t.hot, on)) != on {
                redraw(h);
            }
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let Some(k) = hit(l) else { return 0 };
            let (t, r) = (
                state(h, |t: &mut Tools| t.list[k].clone()),
                tool_places(h)[k],
            );
            if t.style & 8 != 0 && (t.style & 0x80 != 0 || at(l).0 >= r.x + r.w - 12) {
                // A menu of its own: TBN_DROPDOWN.
                let more = [t.id as u64, 0, 0, 0, 0, 0, 0, 0, 0];
                notify(h, -710, &more);
                return 0;
            }
            gui(|g| g.capture = h);
            state(h, |t: &mut Tools| (t.down, t.hot) = (Some(k), Some(k)));
            redraw(h);
            0
        }
        WM_LBUTTONUP => {
            gui(|g| {
                if g.capture == h {
                    g.capture = 0;
                }
            });
            let down = state(h, |t: &mut Tools| t.down.take());
            redraw(h);
            if let Some(k) = down.filter(|k| hit(l) == Some(*k)) {
                let id = state(h, |t: &mut Tools| {
                    if t.list[k].style & 2 != 0 {
                        if t.list[k].style & 4 != 0 {
                            let from = (0..k)
                                .rev()
                                .take_while(|&i| t.list[i].style & 4 != 0)
                                .last()
                                .unwrap_or(k);
                            for i in from..t.list.len() {
                                if t.list[i].style & 4 == 0 {
                                    break;
                                }
                                t.list[i].state &= !1;
                            }
                            t.list[k].state |= 1;
                        } else {
                            t.list[k].state ^= 1;
                        }
                    }
                    t.list[k].id
                });
                send(info(h).parent, WM_COMMAND, id as u64 & 0xffff, h as i64);
            }
            0
        }
        0x401 => flag(4, l & 0xffff != 0),
        0x402 => flag(1, l & 0xffff != 0),
        0x403 => flag(2, l & 0xffff != 0),
        0x404 => flag(8, l & 0xffff != 0),
        0x409 => is(4),
        0x40a => is(1),
        0x40b => is(2),
        0x40c => is(8),
        0x411 => flag(0xff, false) | flag(l as u8, true),
        0x412 => find(w).map_or(-1, |k| state(h, |t: &mut Tools| t.list[k].state as i64)),
        0x413 => {
            // TB_ADDBITMAP: a module and a bitmap's number, or a bitmap.
            let p = l as *const u64;
            let b = if *p == 0 {
                *p.add(1)
            } else if *p == u64::MAX {
                0
            } else {
                res::LoadBitmapW(*p, *p.add(1))
            };
            let (own, size) = state(h, |t: &mut Tools| (t.own, t.bitmap));
            let own = if own == 0 {
                ImageList_Create(size.0, size.1, 0, 0, 0)
            } else {
                own
            };
            state(h, |t: &mut Tools| {
                t.own = own;
                if t.images == 0 {
                    t.images = own;
                }
            });
            if b == 0 {
                0
            } else {
                add_strip(own, b, Err(gdi::colour(0xc0_c0_c0))) as i64
            }
        }
        0x414 | 0x444 | 0x415 | 0x443 => {
            // TBBUTTON is 32 bytes.
            let (n, p) = if matches!(id, 0x415 | 0x443) {
                (1, l as *const u8)
            } else {
                (w as usize, l as *const u8)
            };
            for k in 0..n {
                let b = p.add(32 * k);
                let s = *(b.add(24) as *const u64);
                let wide_ = id >= 0x443;
                let t = Tool {
                    image: *(b as *const i32),
                    id: *(b.add(4) as *const i32),
                    state: *b.add(8),
                    style: *b.add(9),
                    data: *(b.add(16) as *const u64),
                    text: match s {
                        0 if state(h, |t: &mut Tools| t.strings.is_empty()) => String::new(),
                        s if s < 65536 => state(h, |t: &mut Tools| {
                            t.strings.get(s as usize).cloned().unwrap_or_default()
                        }),
                        u64::MAX => String::new(),
                        s if wide_ => wide(s as _),
                        s => narrow(s as _),
                    },
                    wide: 0,
                };
                state(h, |x: &mut Tools| {
                    let at = if matches!(id, 0x415 | 0x443) {
                        (w as usize).min(x.list.len())
                    } else {
                        x.list.len()
                    };
                    x.list.insert(at, t);
                });
            }
            tool_fit(h);
            1
        }
        0x416 => {
            state(h, |t: &mut Tools| {
                if (w as usize) < t.list.len() {
                    t.list.remove(w as usize);
                }
            });
            redraw(h);
            1
        }
        0x417 => state(h, |t: &mut Tools| {
            let Some(b) = t.list.get(w as usize) else {
                return 0;
            };
            let p = l as *mut u8;
            (*(p as *mut i32), *(p.add(4) as *mut i32)) = (b.image, b.id);
            (*p.add(8), *p.add(9)) = (b.state, b.style);
            *(p.add(16) as *mut u64) = b.data;
            1
        }),
        0x418 => state(h, |t: &mut Tools| t.list.len() as i64),
        0x419 => find(w).map_or(-1, |k| k as i64),
        0x41c | 0x44d => {
            // TB_ADDSTRING: a list that ends with two zeros.
            state(h, |t: &mut Tools| {
                let first = t.strings.len();
                if w == 0 && l != 0 {
                    let mut p = l as u64;
                    loop {
                        let s = if id == 0x44d {
                            wide(p as _)
                        } else {
                            narrow(p as _)
                        };
                        if s.is_empty() {
                            break;
                        }
                        p += if id == 0x44d {
                            2 * (s.encode_utf16().count() as u64 + 1)
                        } else {
                            s.len() as u64 + 1
                        };
                        t.strings.push(s);
                    }
                }
                first as i64
            })
        }
        0x41d | 0x433 => {
            let k = if id == 0x433 {
                find(w)
            } else {
                Some(w as usize)
            };
            let Some(r) = k.and_then(|k| tool_places(h).get(k).copied()) else {
                return 0;
            };
            *(l as *mut [i32; 4]) = [r.x, r.y, r.x + r.w, r.y + r.h];
            1
        }
        0x41e => 0,
        0x41f | 0x420 => {
            let v = ((l & 0xffff) as i32, (l >> 16 & 0xffff) as i32);
            state(h, |t: &mut Tools| {
                if id == 0x41f {
                    t.size = v
                } else {
                    t.bitmap = v
                }
            });
            tool_fit(h);
            1
        }
        0x430 => {
            let size = pictures(l as u64, |p| (p.w, p.h));
            let was = state(h, |t: &mut Tools| {
                t.bitmap = size;
                std::mem::replace(&mut t.images, l as u64)
            });
            tool_fit(h);
            was as i64
        }
        0x431 => state(h, |t: &mut Tools| t.images as i64),
        // TB_GETBUTTONSIZE, TB_GETMAXSIZE.
        0x43a | 0x453 => {
            let (size, bm) = state(h, |t: &mut Tools| (t.size, t.bitmap));
            let v = tool_places(h);
            let high = v.iter().map(|r| r.h).fold(size.1.max(bm.1 + 6), i32::max);
            if id == 0x453 {
                *(l as *mut (i32, i32)) = (v.last().map_or(0, |r| r.x + r.w), high);
                return 1;
            }
            (high as i64) << 16 | size.0.max(bm.0 + 7) as i64
        }
        0x440 | 0x442 => {
            // TBBUTTONINFO.
            let (p, k) = (l as *const u8, find(w));
            let Some(k) = k else { return 0 };
            let m = *(p.add(4) as *const u32);
            state(h, |t: &mut Tools| {
                let b = &mut t.list[k];
                if m & 1 != 0 {
                    b.image = *(p.add(12) as *const i32);
                }
                if m & 4 != 0 {
                    b.state = *p.add(16);
                }
                if m & 8 != 0 {
                    b.style = *p.add(17);
                }
                if m & 0x40 != 0 {
                    b.wide = *(p.add(18) as *const u16) as i32;
                }
                if m & 2 != 0 {
                    b.text = if id == 0x440 {
                        wide(*(p.add(32) as *const u64) as _)
                    } else {
                        narrow(*(p.add(32) as *const u64) as _)
                    };
                }
            });
            tool_fit(h);
            1
        }
        0x445 => hit(l).map_or(-1, |k| k as i64),
        WM_GETDLGCODE => 0x100,
        _ => usual(h, id, w, l),
    }
}

/// A combo box whose items have pictures: here it is a common one within.
#[derive(Default)]
struct Boxed {
    inner: u64,
    high: i32,
    busy: bool,
}

unsafe extern "win64" fn combo_ex(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let c = state(h, |b: &mut Boxed| b.inner);
    let p = l as *mut u8;
    match id {
        WM_CREATE => {
            let i = info(h);
            let c = child(
                "ComboBox",
                "",
                WS_VISIBLE | i.style & 0xfcf | 0x200,
                0,
                [0, 0, i.w, i.h],
                h,
                1,
            );
            state(h, |b: &mut Boxed| (b.inner, b.high) = (c, i.h.max(24)));
            combo_ex(h, WM_SIZE, 0, 0)
        }
        WM_SIZE => {
            if c != 0 {
                let i = info(h);
                let high = gui(|g| g.wins.get(&c).map_or(0, |w| w.rect.h));
                if i.h > high + 8 {
                    state(h, |b: &mut Boxed| b.high = i.h);
                    move_to(c, None, Some((i.w, i.h)), true);
                } else if i.w != info(c).w {
                    move_to(c, None, Some((i.w, high)), true);
                }
                let high = gui(|g| g.wins.get(&c).map_or(0, |w| w.rect.h));
                let own = gui(|g| g.wins.get(&h).map_or(i.h, |w| w.rect.h));
                if i.h != high && !state(h, |b: &mut Boxed| std::mem::replace(&mut b.busy, true)) {
                    move_to(h, None, Some((i.w, high + own - i.h)), true);
                    state(h, |b: &mut Boxed| b.busy = false);
                }
            }
            0
        }
        WM_COMMAND if l as u64 == c => {
            let own = gui(|g| g.wins.get(&h).map_or(0, |w| w.id));
            send(info(h).parent, id, w & 0xffff_0000 | own & 0xffff, h as i64)
        }
        // CBEM_INSERTITEM and CBEM_SETITEM, both kinds of text.
        0x401 | 0x40b | 0x405 | 0x40c => {
            let m = *(p as *const u32);
            let at = *(p.add(8) as *const i64);
            let t = *(p.add(16) as *const u64);
            let new = matches!(id, 0x401 | 0x40b);
            let mut k = at;
            if m & 1 != 0 && t != 0 && t != u64::MAX {
                let t = if id >= 0x40b {
                    wide(t as _)
                } else {
                    narrow(t as _)
                };
                if !new {
                    send(c, 0x144, at as u64, 0);
                }
                k = send_text(c, 0x14a, at as u64, &t);
            } else if new {
                k = send_text(c, 0x14a, at as u64, "");
            }
            if m & 0x20 != 0 {
                send(c, 0x151, k as u64, *(p.add(48) as *const i64));
            }
            if new { k } else { 1 }
        }
        0x404 | 0x40d => {
            let m = *(p as *const u32);
            let at = *(p.add(8) as *const i64) as u64;
            if m & 1 != 0 {
                let mut b = vec![0u16; send(c, 0x149, at, 0).max(0) as usize + 1];
                send(c, 0x148, at, b.as_mut_ptr() as i64);
                let t = wide(b.as_ptr());
                let (to, n) = (
                    *(p.add(16) as *const u64),
                    *(p.add(24) as *const i32) as usize,
                );
                if id == 0x40d {
                    cut_wide(&t, to as _, n);
                } else {
                    put_bytes(t.as_bytes(), to as _, n);
                }
            }
            if m & 0x20 != 0 {
                *(p.add(48) as *mut i64) = send(c, 0x150, at, 0);
            }
            1
        }
        0x406 => c as i64,
        0x407 => typed_in(c) as i64,
        0x140..=0x164 | WM_SETFONT | WM_SETTEXT | WM_GETTEXT | WM_GETTEXTLENGTH => {
            let r = send(c, id, w, l);
            if id == WM_SETFONT {
                combo_ex(h, WM_SIZE, 0, 0);
            }
            r
        }
        WM_KEYDOWN if w == 0xd => {
            // CBEN_ENDEDIT: changed, the item chosen, the text, and why
            // (Enter was pressed).
            let mut n = Room::<560>::new();
            let to = n.as_mut_ptr();
            let own = gui(|g| g.wins.get(&h).map_or(0, |w| w.id));
            *(to as *mut [u64; 3]) = [h, own, -806i32 as u32 as u64];
            *(to.add(24) as *mut [i32; 2]) = [1, -1];
            send(c, WM_GETTEXT, 260, to.add(32) as i64);
            *(to.add(552) as *mut u32) = 2;
            send(info(h).parent, WM_NOTIFY, own, to as i64)
        }
        WM_SETFOCUS => {
            SetFocus(c);
            0
        }
        _ => usual(h, id, w, l),
    }
}

#[derive(Clone, Default)]
struct Band {
    style: u32,
    child: u64,
    min: (i32, i32),
    wide: i32,
    id: u32,
    data: u64,
    r: Rect,
}

/// Puts the bands of a rebar in rows, and the rebar along the top.
unsafe fn rebar_fit(h: u64) {
    let i = info(h);
    let free = i.style & 4 != 0;
    let wide = if free {
        i.w
    } else {
        gui(|g| g.place(i.parent, true)).w
    };
    let height = |b: &[Band]| {
        b.iter()
            .filter(|b| b.style & 8 == 0)
            .map(|b| b.r.y + b.r.h)
            .max()
            .unwrap_or(0)
    };
    let was = state(h, |b: &mut Vec<Band>| height(b));
    let list = state(h, |b: &mut Vec<Band>| {
        let on: Vec<usize> = (0..b.len()).filter(|&k| b[k].style & 8 == 0).collect();
        let (mut y, mut k) = (0, 0);
        while k < on.len() {
            let mut n = 1;
            let mut x = b[on[k]].wide.max(b[on[k]].min.0);
            while k + n < on.len() && b[on[k + n]].style & 1 == 0 {
                let w = b[on[k + n]].wide.max(b[on[k + n]].min.0);
                if x + w > wide {
                    break;
                }
                x += w;
                n += 1;
            }
            let high = on[k..k + n].iter().map(|&j| b[j].min.1).max().unwrap_or(0) + 4;
            let mut x = 0;
            for (q, &j) in on[k..k + n].iter().enumerate() {
                let w = if q + 1 == n {
                    wide - x
                } else {
                    b[j].wide.max(b[j].min.0)
                };
                b[j].r = Rect::new(x, y, w, high);
                x += w;
            }
            y += high;
            k += n;
        }
        b.clone()
    });
    let high = height(&list);
    for b in &list {
        if b.child != 0 {
            let grip = if b.style & 0x100 != 0 || list.len() < 2 {
                2
            } else {
                9
            };
            user::show(b.child, b.style & 8 == 0);
            move_to(
                b.child,
                Some((b.r.x + grip, b.r.y + 2)),
                Some((b.r.w - grip, b.r.h - 4)),
                true,
            );
        }
    }
    if i.style & 4 == 0 && (i.w, i.h) != (wide, high) {
        move_to(h, None, Some((wide, high)), true);
    }
    if was != high {
        notify(h, -831, &[]);
    }
    redraw(h);
}

unsafe extern "win64" fn rebar(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let p = l as *mut u8;
    let int = |o: usize| *(p.add(o) as *const i32);
    let read = |b: &mut Band| {
        let m = int(4);
        if m & 1 != 0 {
            b.style = int(8) as u32;
        }
        if m & 0x10 != 0 {
            b.child = *(p.add(40) as *const u64);
        }
        if m & 0x20 != 0 {
            b.min = (int(48), int(52));
        }
        if m & 0x40 != 0 {
            b.wide = int(56);
        }
        if m & 0x100 != 0 {
            b.id = int(72) as u32;
        }
        if m & 0x400 != 0 {
            b.data = *(p.add(96) as *const u64);
        }
    };
    let k = w as usize;
    match id {
        WM_PAINT | 0x318 => {
            return paint(h, w, |dc| {
                let i = info(h);
                fill(dc, Rect::new(0, 0, i.w, i.h), 0xf5_f5_f5);
                let list = state(h, |b: &mut Vec<Band>| b.clone());
                for b in list
                    .iter()
                    .filter(|b| b.style & 0x108 == 0 && list.len() > 1)
                {
                    fill(
                        dc,
                        Rect::new(b.r.x + 3, b.r.y + 5, 1, b.r.h - 10),
                        0xb8_b8_b8,
                    );
                }
            });
        }
        WM_NOTIFY | WM_COMMAND => return send(info(h).parent, id, w, l),
        WM_SIZE => rebar_fit(h),
        0x401 | 0x40a => {
            let mut b = Band::default();
            read(&mut b);
            if b.child != 0 {
                user::SetParent(b.child, h);
            }
            state(h, |v: &mut Vec<Band>| v.insert(k.min(v.len()), b));
            rebar_fit(h);
        }
        0x406 | 0x40b => {
            state(h, |v: &mut Vec<Band>| v.get_mut(k).map(read));
            rebar_fit(h);
        }
        0x402 => {
            state(h, |v: &mut Vec<Band>| (k < v.len()).then(|| v.remove(k)));
            rebar_fit(h);
        }
        0x409 => {
            let Some(r) = state(h, |v: &mut Vec<Band>| v.get(k).map(|b| b.r)) else {
                return 0;
            };
            *(l as *mut [i32; 4]) = [r.x, r.y, r.x + r.w, r.y + r.h];
        }
        0x40c => return state(h, |v: &mut Vec<Band>| v.len() as i64),
        0x40d => {
            return state(h, |v: &mut Vec<Band>| {
                let mut y: Vec<i32> = v.iter().map(|b| b.r.y).collect();
                y.dedup();
                y.len() as i64
            });
        }
        0x40e => return state(h, |v: &mut Vec<Band>| v.get(k).map_or(0, |b| b.r.h as i64)),
        0x410 => {
            return state(h, |v: &mut Vec<Band>| {
                v.iter()
                    .position(|b| b.id as u64 == w)
                    .map_or(-1, |k| k as i64)
            });
        }
        0x41b => {
            return state(h, |v: &mut Vec<Band>| {
                v.iter()
                    .filter(|b| b.style & 8 == 0)
                    .map(|b| b.r.y + b.r.h)
                    .max()
                    .unwrap_or(0) as i64
            });
        }
        0x41c | 0x41d => {
            let Some(b) = state(h, |v: &mut Vec<Band>| v.get(k).cloned()) else {
                return 0;
            };
            let put = |o: usize, v: i32| *(p.add(o) as *mut i32) = v;
            let m = int(4);
            if m & 1 != 0 {
                put(8, b.style as i32);
            }
            if m & 0x10 != 0 {
                *(p.add(40) as *mut u64) = b.child;
            }
            if m & 0x20 != 0 {
                put(48, b.min.0);
                put(52, b.min.1);
            }
            if m & 0x40 != 0 {
                put(56, b.r.w);
            }
            if m & 0x100 != 0 {
                put(72, b.id as i32);
            }
            if m & 0x400 != 0 {
                *(p.add(96) as *mut u64) = b.data;
            }
        }
        0x422 => *(l as *mut [i32; 4]) = [9, 2, 0, 2],
        0x423 => {
            state(h, |v: &mut Vec<Band>| {
                v.get_mut(k)
                    .map(|b| b.style = b.style & !8 | if l == 0 { 8 } else { 0 })
            });
            rebar_fit(h);
        }
        0x404 => {}
        _ => return usual(h, id, w, l),
    }
    1
}

#[derive(Default)]
struct Tabs {
    list: Vec<(String, i64)>,
    on: i32,
    size: (i32, i32),
    pad: Option<i32>,
}

fn tab_places(h: u64) -> Vec<Rect> {
    let i = info(h);
    let (list, size, pad) = state(h, |t: &mut Tabs| {
        (t.list.clone(), t.size, t.pad.unwrap_or(9))
    });
    let (up, low) = heights(&i.font);
    let mut x = 2;
    list.iter()
        .map(|(t, _)| {
            let w = gui(|g| g.text_width(&i.font, &gdi::unmark(t).0)) + 2 * pad;
            let w = if i.style & 0x400 != 0 && size.0 > 0 {
                size.0
            } else {
                w
            };
            x += w;
            Rect::new(x - w, 2, w, (up + low + 7).max(size.1))
        })
        .collect()
}

unsafe extern "win64" fn tabs(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let high = || {
        let (a, b) = heights(&info(h).font);
        (a + b + 7).max(state(h, |t: &mut Tabs| t.size.1)) + 2
    };
    let choose = |k: i32| {
        let n = state(h, |t: &mut Tabs| t.list.len() as i32);
        if (0..n).contains(&k) && state(h, |t: &mut Tabs| t.on) != k && notify(h, -552, &[]) == 0 {
            state(h, |t: &mut Tabs| t.on = k);
            redraw(h);
            notify(h, -551, &[]);
        }
    };
    match id {
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let i = info(h);
            let (back, _) = behind(h, dc, 0x138);
            fill(dc, Rect::new(0, 0, i.w, i.h), back);
            let y = high();
            fill(dc, Rect::new(0, y - 1, i.w, i.h - y + 1), 0xd9_d9_d9);
            fill(dc, Rect::new(1, y, i.w - 2, i.h - y - 1), 0xf0_f0_f0);
            let (list, on) = state(h, |t: &mut Tabs| (t.list.clone(), t.on));
            for (k, ((t, _), r)) in list.iter().zip(tab_places(h)).enumerate() {
                let lit = k as i32 == on;
                let q = if lit {
                    Rect::new(r.x - 2, 0, r.w + 4, y)
                } else {
                    r
                };
                fill(dc, q, 0xd9_d9_d9);
                fill(
                    dc,
                    Rect::new(q.x + 1, q.y + 1, q.w - 2, q.h - if lit { 1 } else { 2 }),
                    if lit { 0xf0_f0_f0 } else { 0xe4_e4_e4 },
                );
                if lit {
                    fill(dc, Rect::new(q.x, 0, q.w, 2), accent());
                }
                if i.style & 0x2000 != 0 {
                    draw_item(h, 101, k as u32, 1, lit as u32, dc, q, 0);
                    continue;
                }
                words(dc, &i.font, q, t, 0, 0x25);
            }
        }),
        WM_LBUTTONDOWN => {
            let (x, y) = at(l);
            if let Some(k) = tab_places(h).iter().position(|r| r.contains(x, y)) {
                choose(k as i32);
                focus(h);
            }
            0
        }
        WM_KEYDOWN if w == 0x25 || w == 0x27 => {
            choose(state(h, |t: &mut Tabs| t.on) + if w == 0x27 { 1 } else { -1 });
            0
        }
        // TCITEM: mask, state, mask of it, text, room, image, data.
        0x1307 | 0x133e | 0x1306 | 0x133d => {
            let p = l as *const u8;
            let m = *(p as *const u32);
            let s = *(p.add(16) as *const u64);
            let text = (m & 1 != 0 && s != 0).then(|| {
                if id >= 0x133d {
                    wide(s as _)
                } else {
                    narrow(s as _)
                }
            });
            let data = (m & 8 != 0).then(|| *(p.add(32) as *const i64));
            let r = state(h, |t: &mut Tabs| {
                if matches!(id, 0x1307 | 0x133e) {
                    let k = (w as usize).min(t.list.len());
                    t.list
                        .insert(k, (text.unwrap_or_default(), data.unwrap_or(0)));
                    return k as i64;
                }
                let Some(x) = t.list.get_mut(w as usize) else {
                    return 0;
                };
                if let Some(s) = text {
                    x.0 = s;
                }
                if let Some(d) = data {
                    x.1 = d;
                }
                1
            });
            redraw(h);
            r
        }
        0x1305 | 0x133c => state(h, |t: &mut Tabs| {
            let Some((s, d)) = t.list.get(w as usize) else {
                return 0;
            };
            let p = l as *mut u8;
            let m = *(p as *const u32);
            if m & 8 != 0 {
                *(p.add(32) as *mut i64) = *d;
            }
            if m & 1 != 0 && id == 0x133c {
                cut_wide(
                    s,
                    *(p.add(16) as *const u64) as _,
                    *(p.add(24) as *const i32) as usize,
                );
            }
            1
        }),
        0x1304 => state(h, |t: &mut Tabs| t.list.len() as i64),
        0x1308 | 0x1309 => {
            state(h, |t: &mut Tabs| {
                if id == 0x1309 {
                    t.list.clear();
                } else if (w as usize) < t.list.len() {
                    t.list.remove(w as usize);
                }
                t.on = t.on.min(t.list.len() as i32 - 1).max(0);
            });
            redraw(h);
            1
        }
        0x132c => 1,
        0x130d => {
            let p = l as *mut i32;
            let k = tab_places(h).iter().position(|r| r.contains(*p, *p.add(1)));
            *p.add(2) = if k.is_some() { 6 } else { 1 };
            k.map_or(-1, |k| k as i64)
        }
        // TCM_SETITEMSIZE, TCM_SETPADDING, TCM_SETMINTABWIDTH, tooltips.
        0x1329 | 0x132b | 0x1331 => {
            state(h, |t: &mut Tabs| match id {
                0x1329 => t.size = ((l & 0xffff) as i32, (l >> 16 & 0xffff) as i32),
                0x132b => t.pad = Some((l & 0xffff) as i32),
                _ => {}
            });
            redraw(h);
            0
        }
        0x130a => {
            let Some(r) = tab_places(h).get(w as usize).copied() else {
                return 0;
            };
            *(l as *mut [i32; 4]) = [r.x, r.y, r.x + r.w, r.y + r.h];
            1
        }
        0x130b | 0x132f => state(
            h,
            |t: &mut Tabs| if t.list.is_empty() { -1 } else { t.on as i64 },
        ),
        0x130c | 0x1330 => {
            let was = state(h, |t: &mut Tabs| std::mem::replace(&mut t.on, w as i32));
            redraw(h);
            was as i64
        }
        0x1328 => {
            let r = &mut *(l as *mut [i32; 4]);
            let y = high();
            if w != 0 {
                *r = [r[0] - 4, r[1] - y - 2, r[2] + 4, r[3] + 4];
            } else {
                *r = [r[0] + 4, r[1] + y + 2, r[2] - 4, r[3] - 4];
            }
            0
        }
        _ => usual(h, id, w, l),
    }
}

#[derive(Clone, Default)]
struct Line {
    text: Vec<Option<String>>,
    image: i32,
    data: i64,
    state: u32,
}

#[derive(Default)]
struct Lines {
    list: Vec<Line>,
    /// How many there are, if the program keeps them (LVS_OWNERDATA).
    count: usize,
    columns: Vec<(String, i32, u32, i32)>,
    top: i32,
    left: i32,
    ex: u32,
    images: [u64; 3],
    mark: i32,
    sizing: Option<(usize, i32)>,
    back: Option<u32>,
    ink: Option<u32>,
}

const HEAD: i32 = 24;

impl Lines {
    fn n(&self) -> i32 {
        self.list.len() as i32
    }
}

struct View {
    head: i32,
    row: i32,
    rows: i32,
    wide: i32,
    n: i32,
}

fn view(h: u64) -> View {
    let i = info(h);
    let (up, low) = heights(&i.font);
    state(h, |s: &mut Lines| {
        let report = i.style & 3 == 1;
        let head = if report && i.style & 0x4000 == 0 {
            HEAD
        } else {
            0
        };
        let row = (up + low + 5).max(if s.images[1] != 0 { 19 } else { 0 });
        View {
            head,
            row,
            rows: ((i.h - head) / row).max(1),
            wide: if report {
                s.columns.iter().map(|c| c.1).sum()
            } else {
                i.w
            },
            n: s.n(),
        }
    })
}

unsafe fn lines_fit(h: u64) {
    let v = view(h);
    let i = info(h);
    let (top, left) = state(h, |s: &mut Lines| {
        s.top = s.top.clamp(0, (v.n - v.rows).max(0));
        s.left = s.left.clamp(0, (v.wide - i.w).max(0));
        (s.top, s.left)
    });
    SetScrollInfo(
        h,
        1,
        [
            28,
            7,
            0,
            (v.n - 1).max(0) as u32,
            v.rows as u32,
            top as u32,
            0,
        ]
        .as_ptr(),
        1,
    );
    SetScrollInfo(
        h,
        0,
        [
            28,
            7,
            0,
            (v.wide - 1).max(0) as u32,
            i.w.max(1) as u32,
            left as u32,
            0,
        ]
        .as_ptr(),
        1,
    );
    redraw(h);
}

/// An item's text: kept here, or asked for (LVN_GETDISPINFO).
unsafe fn cell(h: u64, k: i32, col: i32) -> (String, i32) {
    let (t, data, image) = state(h, |s: &mut Lines| {
        let l = s.list.get(k as usize).cloned().unwrap_or_default();
        (
            l.text
                .get(col as usize)
                .cloned()
                .unwrap_or((col == 0).then(String::new)),
            l.data,
            l.image,
        )
    });
    if let (Some(t), true) = (&t, image != -1 || col > 0) {
        return (t.clone(), image);
    }
    let mut b = [0u16; 512];
    // LVITEM: mask, item, column, state, mask, text, room, image, data.
    let mut it = [0u64; 11];
    let p = it.as_mut_ptr() as *mut i32;
    *p = 1 | if col == 0 { 2 } else { 0 } | 4;
    (*p.add(1), *p.add(2)) = (k, col);
    it[3] = b.as_mut_ptr() as u64;
    let p = it.as_mut_ptr() as *mut i32;
    (*p.add(8), *p.add(9)) = (512, image);
    it[5] = data as u64;
    let (parent, id) = gui(|g| g.wins.get(&h).map_or((0, 0), |w| (w.parent, w.id)));
    let mut n = [0u64; 14];
    n[..3].copy_from_slice(&[h, id, -177i32 as u32 as u64]);
    n[3..].copy_from_slice(&it);
    send(parent, WM_NOTIFY, id, n.as_mut_ptr() as i64);
    let s = match (t, n[6]) {
        (Some(t), _) => t,
        (_, 0) => String::new(),
        (_, p) => wide(p as _),
    };
    (s, *(n.as_ptr() as *const i32).add(6 + 9))
}

/// NMLISTVIEW, on a change of an item or a click.
fn line_note(h: u64, code: i32, k: i32, new: u32, old: u32, changed: u32) -> i64 {
    let data = state(h, |s: &mut Lines| {
        s.list.get(k.max(0) as usize).map_or(0, |l| l.data)
    });
    let two = |a: u32, b: u32| a as u64 | (b as u64) << 32;
    let (_, x, y) = gui(|g| g.mouse);
    notify(
        h,
        code,
        &[
            two(k as u32, 0),
            two(new, old),
            two(changed, x as u32),
            two(y as u32, 0),
            data as u64,
        ],
    )
}

fn line_state(h: u64, k: i32, st: u32, mask: u32) {
    let r = state(h, |s: &mut Lines| {
        let l = s.list.get_mut(k as usize)?;
        let was = l.state;
        l.state = was & !mask | st & mask;
        Some((was, l.state))
    });
    if let Some((was, now)) = r
        && was != now
    {
        line_note(h, -101, k, now, was, 8);
    }
}

unsafe fn lines_pick(h: u64, k: i32) {
    let v = view(h);
    let one = info(h).style & 4 != 0;
    let (shift, ctrl) = gui(|g| {
        (
            g.keys[0x10] & 0x80 != 0 && !one,
            g.keys[0x11] & 0x80 != 0 && !one,
        )
    });
    let (list, mark): (Vec<u32>, i32) = state(h, |s: &mut Lines| {
        (s.list.iter().map(|l| l.state).collect(), s.mark)
    });
    for (j, st) in list.iter().enumerate() {
        let j = j as i32;
        let sel = match () {
            _ if shift => (mark.min(k)..=mark.max(k)).contains(&j),
            _ if ctrl => (st & 2 != 0) != (j == k),
            _ => j == k,
        };
        let new = (j == k) as u32 | (sel as u32) << 1;
        if st & 3 != new {
            line_state(h, j, new, 3);
        }
    }
    state(h, |s: &mut Lines| {
        if !shift {
            s.mark = k;
        }
        if k < s.top {
            s.top = k;
        } else if k >= s.top + v.rows {
            s.top = k - v.rows + 1;
        }
    });
    lines_fit(h);
}

unsafe fn draw_lines(h: u64, dc: u64) {
    let i = info(h);
    let v = view(h);
    let (cols, top, left, ex, images, back, tint) = state(h, |s: &mut Lines| {
        (
            s.columns.clone(),
            s.top,
            s.left,
            s.ex,
            s.images[1],
            s.back,
            s.ink,
        )
    });
    let report = i.style & 3 == 1;
    let cols = if report {
        cols
    } else {
        vec![(String::new(), i.w, 0, 0)]
    };
    fill(dc, Rect::new(0, 0, i.w, i.h), back.unwrap_or(0xff_ffff));
    let iw = if images != 0 {
        pictures(images, |p| (p.w, p.h))
    } else {
        (0, 0)
    };
    for k in top..(top + v.rows + 1).min(v.n) {
        let y = v.head + (k - top) * v.row;
        let st = state(h, |s: &mut Lines| s.list[k as usize].state);
        let sel = st & 2 != 0 && (i.focus || i.style & 8 != 0);
        let full = ex & 0x20 != 0;
        if sel && full {
            fill(
                dc,
                Rect::new(0, y, i.w, v.row),
                if i.focus { accent() } else { 0xd9_d9_d9 },
            );
        }
        let mut x = -left;
        for (c, col) in cols.iter().enumerate() {
            let (t, image) = cell(h, k, c as i32);
            let mut r = Rect::new(x, y, col.1, v.row);
            x += col.1;
            if r.x + r.w < 0 || r.x > i.w {
                continue;
            }
            if c == 0 {
                if ex & 4 != 0 {
                    let on = st >> 12 & 15 == 2;
                    let q = Rect::new(r.x + 4, y + (v.row - 13) / 2, 13, 13);
                    fill(dc, q, if on { accent() } else { 0x80_80_80 });
                    fill(dc, q.grow(-1), if on { accent() } else { 0xff_ffff });
                    if on {
                        gui(|g| {
                            g.draw(dc, |p, d, _| {
                                super::menu::tick(p, q.x + 2 + d.at.0, q.y + 2 + d.at.1, 0xff_ffff)
                            })
                        });
                    }
                    (r.x, r.w) = (r.x + 19, r.w - 19);
                }
                if images != 0 {
                    picture(dc, images, image, r.x + 3, y + (v.row - iw.1) / 2);
                    (r.x, r.w) = (r.x + iw.0 + 3, r.w - iw.0 - 3);
                }
                if sel && !full {
                    let w = gui(|g| g.text_width(&i.font, &t)).min(r.w - 4);
                    fill(
                        dc,
                        Rect::new(r.x + 2, y, w + 5, v.row),
                        if i.focus { accent() } else { 0xd9_d9_d9 },
                    );
                }
            }
            let lit = sel && i.focus && (full || c == 0);
            let ink = if lit {
                0xff_ffff
            } else if i.on {
                tint.unwrap_or(0)
            } else {
                GREY
            };
            words(
                dc,
                &i.font,
                Rect::new(r.x + 5, r.y, r.w - 9, r.h),
                &t,
                ink,
                0x8824 | [0, 2, 1, 0][col.2 as usize & 3],
            );
        }
        if ex & 1 != 0 {
            fill(dc, Rect::new(0, y + v.row - 1, i.w, 1), 0xe5_e5_e5);
        }
    }
    if v.head > 0 {
        fill(dc, Rect::new(0, 0, i.w, HEAD), 0xff_ffff);
        fill(dc, Rect::new(0, HEAD - 1, i.w, 1), 0xe5_e5_e5);
        let mut x = -left;
        for c in &cols {
            words(
                dc,
                &i.font,
                Rect::new(x + 5, 0, c.1 - 9, HEAD),
                &c.0,
                0x40_40_40,
                0x8824 | [0, 2, 1, 0][c.2 as usize & 3],
            );
            x += c.1;
            fill(dc, Rect::new(x - 1, 3, 1, HEAD - 7), 0xe0_e0_e0);
        }
    }
}

unsafe extern "win64" fn list_view(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let p = l as *mut u8;
    let int = |o: usize| *(p.add(o) as *const i32);
    let long = |o: usize| *(p.add(o) as *const u64);
    let text = |s: u64, wide_: bool| match (s, wide_) {
        (0, _) => Some(String::new()),
        (u64::MAX, _) => None,
        (s, true) => Some(wide(s as _)),
        (s, _) => Some(narrow(s as _)),
    };
    let line = |y: i32| {
        let v = view(h);
        let k = state(h, |s: &mut Lines| s.top) + (y - v.head).div_euclid(v.row);
        (y >= v.head && k < v.n).then_some(k)
    };
    match id {
        WM_CREATE => {
            state(h, |s: &mut Lines| s.mark = 0);
            0
        }
        WM_SIZE => {
            lines_fit(h);
            0
        }
        WM_PAINT | 0x318 => paint(h, w, |dc| draw_lines(h, dc)),
        WM_VSCROLL | WM_HSCROLL => {
            let v = view(h);
            let wide_ = info(h).w;
            state(h, |s: &mut Lines| {
                let (at, one, page) = if id == WM_VSCROLL {
                    (&mut s.top, 1, v.rows)
                } else {
                    (&mut s.left, 16, wide_)
                };
                match w & 0xffff {
                    0 => *at -= one,
                    1 => *at += one,
                    2 => *at -= page,
                    3 => *at += page,
                    4 | 5 => *at = gui(|g| g.wins[&h].scroll[(id == WM_VSCROLL) as usize].track),
                    6 => *at = 0,
                    7 => *at = i32::MAX / 2,
                    _ => {}
                }
            });
            lines_fit(h);
            0
        }
        WM_MOUSEWHEEL => {
            state(h, |s: &mut Lines| {
                s.top -= (w >> 16) as i16 as i32 * 3 / 120
            });
            lines_fit(h);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | 0x204 => {
            focus(h);
            let (x, y) = at(l);
            let v = view(h);
            if y < v.head {
                // A border between two columns, or a title.
                let hit = state(h, |s: &mut Lines| {
                    let mut e = -s.left;
                    for (k, c) in s.columns.iter().enumerate() {
                        e += c.1;
                        if (x - e).abs() < 5 {
                            s.sizing = Some((k, x - c.1));
                            return None;
                        }
                        if x < e {
                            return Some(k);
                        }
                    }
                    None
                });
                match hit {
                    Some(k) => {
                        _ = notify(h, -108, &[u32::MAX as u64 | (k as u64) << 32, 0, 0, 0, 0])
                    }
                    None => gui(|g| g.capture = h),
                }
                return 0;
            }
            match line(y) {
                Some(k) => {
                    let boxed = state(h, |s: &mut Lines| s.ex & 4 != 0);
                    if boxed && x < 19 && id != 0x204 {
                        let st = state(h, |s: &mut Lines| s.list[k as usize].state >> 12 & 15);
                        line_state(h, k, if st == 2 { 0x1000 } else { 0x2000 }, 0xf000);
                        redraw(h);
                        return 0;
                    }
                    let chosen = state(h, |s: &mut Lines| s.list[k as usize].state & 2 != 0);
                    if id != 0x204 || !chosen {
                        lines_pick(h, k);
                    }
                }
                None => {
                    for k in 0..v.n {
                        line_state(h, k, 0, 2);
                    }
                    redraw(h);
                }
            }
            let code = match id {
                WM_LBUTTONDOWN => -2,
                0x204 => -5,
                _ => -3,
            };
            line_note(h, code, line(y).unwrap_or(-1), 0, 0, 0);
            if let (WM_LBUTTONDBLCLK, Some(k)) = (id, line(y)) {
                line_note(h, -114, k, 0, 0, 0);
            }
            0
        }
        0x205 => {
            let c = gui(|g| g.cursor());
            send(info(h).parent, 0x7b, h, pack(c.0, c.1));
            0
        }
        WM_MOUSEMOVE => {
            if let Some((k, from)) = state(h, |s: &mut Lines| s.sizing) {
                state(h, |s: &mut Lines| s.columns[k].1 = (at(l).0 - from).max(8));
                lines_fit(h);
            }
            0
        }
        WM_LBUTTONUP => {
            if state(h, |s: &mut Lines| s.sizing.take()).is_some() {
                gui(|g| g.capture = 0);
            }
            0
        }
        WM_KEYDOWN => {
            let v = view(h);
            let on = state(h, |s: &mut Lines| {
                s.list
                    .iter()
                    .position(|l| l.state & 1 != 0)
                    .map_or(-1, |k| k as i32)
            });
            notify(h, -155, &[w & 0xffff]);
            let to = match w {
                0x26 => on - 1,
                0x28 => on + 1,
                0x21 => on - v.rows,
                0x22 => on + v.rows,
                0x24 => 0,
                0x23 => v.n - 1,
                0xd => {
                    return {
                        notify(h, -4, &[]);
                        line_note(h, -114, on, 0, 0, 0);
                        0
                    };
                }
                0x20 if state(h, |s: &mut Lines| s.ex & 4 != 0) && on >= 0 => {
                    let st = state(h, |s: &mut Lines| s.list[on as usize].state >> 12 & 15);
                    line_state(h, on, if st == 2 { 0x1000 } else { 0x2000 }, 0xf000);
                    redraw(h);
                    return 0;
                }
                _ => return default(h, id, w, l),
            };
            if v.n > 0 {
                lines_pick(h, to.clamp(0, v.n - 1));
            }
            0
        }
        0x1001 => {
            state(h, |s: &mut Lines| s.back = Some(gdi::colour(l as u32)));
            1
        }
        0x1024 => {
            state(h, |s: &mut Lines| s.ink = Some(gdi::colour(l as u32)));
            1
        }
        0x1002 => state(h, |s: &mut Lines| s.images[(w as usize).min(2)] as i64),
        0x1003 => {
            let was = state(h, |s: &mut Lines| {
                std::mem::replace(&mut s.images[(w as usize).min(2)], l as u64)
            });
            lines_fit(h);
            was as i64
        }
        0x1004 => state(h, |s: &mut Lines| s.n() as i64),
        // LVM_GETITEM, SETITEM, INSERTITEM, SETITEMTEXT, GETITEMTEXT.
        0x1005 | 0x104b | 0x102d | 0x1073 => {
            let m = if matches!(id, 0x102d | 0x1073) {
                1
            } else {
                int(0)
            };
            let k = if matches!(id, 0x102d | 0x1073) {
                w as i32
            } else {
                int(4)
            };
            if k < 0 || k >= state(h, |s: &mut Lines| s.n()) {
                return 0;
            }
            let mut n = 1;
            if m & 1 != 0 {
                let (t, _) = cell(h, k, int(8));
                let (to, room) = (long(24), int(32) as usize);
                if to != 0 && room > 0 {
                    n = if matches!(id, 0x104b | 0x1073) {
                        cut_wide(&t, to as _, room) as i64
                    } else {
                        let c = t.len().min(room - 1);
                        put_bytes(&t.as_bytes()[..c], to as _, room);
                        c as i64
                    };
                }
            }
            state(h, |s: &mut Lines| {
                let x = &s.list[k as usize];
                if m & 2 != 0 {
                    *(p.add(36) as *mut i32) = x.image;
                }
                if m & 4 != 0 {
                    *(p.add(40) as *mut i64) = x.data;
                }
                if m & 8 != 0 {
                    *(p.add(12) as *mut u32) = x.state & int(16) as u32;
                }
            });
            if matches!(id, 0x102d | 0x1073) { n } else { 1 }
        }
        0x1007 | 0x104d | 0x1006 | 0x104c | 0x102e | 0x1074 => {
            let wide_ = id >= 0x104c;
            let only = matches!(id, 0x102e | 0x1074);
            let new = matches!(id, 0x1007 | 0x104d);
            let (m, k, col) = (
                if only { 1 } else { int(0) },
                if only { w as i32 } else { int(4) },
                int(8).max(0) as usize,
            );
            let t = (m & 1 != 0).then(|| text(long(24), wide_));
            let (st, mask) = (int(12) as u32, int(16) as u32);
            let (image, data) = (int(36), *(p.add(40) as *const i64));
            let sort = info(h).style & 0x30;
            let at = state(h, |s: &mut Lines| {
                let k = if new {
                    let key = t.clone().flatten().unwrap_or_default().to_lowercase();
                    let k = match sort {
                        0x10 => s.list.partition_point(|x| {
                            x.text
                                .first()
                                .cloned()
                                .flatten()
                                .unwrap_or_default()
                                .to_lowercase()
                                <= key
                        }),
                        0x20 => s.list.partition_point(|x| {
                            x.text
                                .first()
                                .cloned()
                                .flatten()
                                .unwrap_or_default()
                                .to_lowercase()
                                >= key
                        }),
                        _ => (k.max(0) as usize).min(s.list.len()),
                    };
                    let state = if s.ex & 4 != 0 { 0x1000 } else { 0 };
                    s.list.insert(
                        k,
                        Line {
                            state,
                            ..Line::default()
                        },
                    );
                    k
                } else {
                    k as usize
                };
                let x = s.list.get_mut(k)?;
                if let Some(t) = t {
                    if x.text.len() <= col {
                        x.text.resize(col + 1, None);
                    }
                    x.text[col] = t;
                }
                if m & 2 != 0 && col == 0 {
                    x.image = image;
                }
                if m & 4 != 0 {
                    x.data = data;
                }
                Some(k)
            });
            let Some(at) = at else { return -(new as i64) };
            if m & 8 != 0 {
                line_state(h, at as i32, st, mask);
            }
            if new {
                lines_fit(h)
            } else {
                redraw(h)
            }
            if new { at as i64 } else { 1 }
        }
        0x1008 | 0x1009 => {
            if id == 0x1008 {
                line_note(h, -103, w as i32, 0, 0, 0);
            }
            state(h, |s: &mut Lines| {
                if id == 0x1009 {
                    s.list.clear();
                } else if (w as usize) < s.list.len() {
                    s.list.remove(w as usize);
                }
            });
            lines_fit(h);
            1
        }
        0x100c => state(h, |s: &mut Lines| {
            let want = l as u32 & 0xffff;
            let mask = want & 1 | (want >> 1 & 1) << 1;
            (w as i32 + 1..s.n())
                .find(|&k| mask == 0 || s.list[k as usize].state & mask == mask)
                .unwrap_or(-1) as i64
        }),
        0x100d | 0x1053 => {
            // LVFINDINFO: flags, text, data.
            let (f, s, d) = (int(0), long(8), long(16) as i64);
            let t = if f & 0xa != 0 {
                text(s, id == 0x1053).map(|t| t.to_lowercase())
            } else {
                None
            };
            state(h, |s: &mut Lines| {
                (w as i32 + 1..s.n())
                    .find(|&k| {
                        let x = &s.list[k as usize];
                        match &t {
                            None => x.data == d,
                            Some(t) => {
                                let n = x
                                    .text
                                    .first()
                                    .cloned()
                                    .flatten()
                                    .unwrap_or_default()
                                    .to_lowercase();
                                if f & 8 != 0 {
                                    n.starts_with(t)
                                } else {
                                    n == *t
                                }
                            }
                        }
                    })
                    .unwrap_or(-1) as i64
            })
        }
        0x100e => {
            let v = view(h);
            let (top, left) = state(h, |s: &mut Lines| (s.top, s.left));
            let y = v.head + (w as i32 - top) * v.row;
            *(l as *mut [i32; 4]) = [-left, y, v.wide - left, y + v.row];
            1
        }
        0x1012 | 0x1039 => {
            let (_, y) = (int(0), int(4));
            let k = line(y).unwrap_or(-1);
            *(p.add(12) as *mut i32) = k;
            *(p.add(8) as *mut u32) = if k < 0 { 1 } else { 4 };
            k as i64
        }
        0x1013 => {
            let v = view(h);
            state(h, |s: &mut Lines| {
                let k = w as i32;
                if k < s.top {
                    s.top = k
                } else if k >= s.top + v.rows {
                    s.top = k - v.rows + 1
                }
            });
            lines_fit(h);
            1
        }
        0x1014 => {
            let v = view(h);
            state(h, |s: &mut Lines| {
                s.left += w as i32;
                s.top += l as i32 / v.row;
            });
            lines_fit(h);
            1
        }
        0x1015 => {
            redraw(h);
            1
        }
        // Columns: mask, side, width, text, room, number.
        0x101b | 0x1061 | 0x101a | 0x1060 => {
            let (m, wide_) = (int(0), id >= 0x1060);
            state(h, |s: &mut Lines| {
                let k = w as usize;
                if matches!(id, 0x101b | 0x1061) {
                    let k = k.min(s.columns.len());
                    s.columns.insert(k, (String::new(), 80, 0, 0));
                }
                let k = k.min(s.columns.len().saturating_sub(1));
                let Some(c) = s.columns.get_mut(k) else {
                    return;
                };
                if m & 1 != 0 {
                    c.2 = int(4) as u32;
                }
                if m & 2 != 0 {
                    c.1 = int(8);
                }
                if m & 4 != 0 {
                    c.0 = text(long(16), wide_).unwrap_or_default();
                }
                if m & 8 != 0 {
                    c.3 = int(28);
                }
            });
            lines_fit(h);
            if matches!(id, 0x101b | 0x1061) {
                w as i64
            } else {
                1
            }
        }
        0x1019 | 0x105f => state(h, |s: &mut Lines| {
            let Some(c) = s.columns.get(w as usize) else {
                return 0;
            };
            let m = int(0);
            if m & 1 != 0 {
                *(p.add(4) as *mut u32) = c.2;
            }
            if m & 2 != 0 {
                *(p.add(8) as *mut i32) = c.1;
            }
            if m & 4 != 0 && id == 0x105f {
                cut_wide(&c.0, long(16) as _, int(24) as usize);
            }
            if m & 8 != 0 {
                *(p.add(28) as *mut i32) = c.3;
            }
            1
        }),
        0x101c => {
            state(h, |s: &mut Lines| {
                if (w as usize) < s.columns.len() {
                    s.columns.remove(w as usize);
                }
            });
            lines_fit(h);
            1
        }
        0x101d => state(h, |s: &mut Lines| {
            s.columns.get(w as usize).map_or(0, |c| c.1 as i64)
        }),
        0x101e => {
            let mut to = l as i16 as i32;
            if to < 0 {
                // As wide as the texts in it.
                let n = view(h).n.min(500);
                let f = info(h).font;
                let head = state(h, |s: &mut Lines| {
                    s.columns
                        .get(w as usize)
                        .map_or(String::new(), |c| c.0.clone())
                });
                let mut all: Vec<String> = (0..n).map(|k| cell(h, k, w as i32).0).collect();
                if to == -2 {
                    all.push(head);
                }
                let extra = if w == 0 && state(h, |s: &mut Lines| s.images[1]) != 0 {
                    34
                } else {
                    14
                };
                to = gui(|g| all.iter().map(|t| g.text_width(&f, t)).max().unwrap_or(40)) + extra;
            }
            state(h, |s: &mut Lines| {
                if let Some(c) = s.columns.get_mut(w as usize) {
                    c.1 = to;
                }
            });
            lines_fit(h);
            1
        }
        0x1027 => state(h, |s: &mut Lines| s.top as i64),
        0x1028 => view(h).rows as i64,
        0x102a => {
            state(h, |s: &mut Lines| s.top = w as i32);
            redraw(h);
            1
        }
        0x102b => {
            let (st, mask) = (int(12) as u32, int(16) as u32);
            let k = w as i32;
            if k == -1 {
                for k in 0..view(h).n {
                    line_state(h, k, st, mask);
                }
            } else {
                line_state(h, k, st, mask);
                if st & 2 != 0 {
                    state(h, |s: &mut Lines| s.mark = k);
                }
            }
            redraw(h);
            1
        }
        0x102c => state(h, |s: &mut Lines| {
            s.list
                .get(w as usize)
                .map_or(0, |x| (x.state & l as u32) as i64)
        }),
        0x102f => {
            state(h, |s: &mut Lines| {
                s.count = w as usize;
                if info(h).style & 0x1000 != 0 {
                    let blank = Line {
                        text: vec![None; s.columns.len().max(1)],
                        image: -1,
                        ..Line::default()
                    };
                    s.list.resize(w as usize, blank);
                }
            });
            lines_fit(h);
            1
        }
        // LVM_SORTITEMS, by what the program says of two items' data.
        0x1030 | 0x1051 => {
            let f: unsafe extern "win64" fn(i64, i64, i64) -> i32 = std::mem::transmute(l);
            let mut v = state(h, |s: &mut Lines| std::mem::take(&mut s.list));
            let mut o: Vec<usize> = (0..v.len()).collect();
            let key = |k: usize| if id == 0x1030 { v[k].data } else { k as i64 };
            o.sort_by(|a, b| f(key(*a), key(*b), w as i64).cmp(&0));
            let sorted = o.iter().map(|&k| std::mem::take(&mut v[k])).collect();
            state(h, |s: &mut Lines| s.list = sorted);
            redraw(h);
            1
        }
        0x1032 => state(h, |s: &mut Lines| {
            s.list.iter().filter(|x| x.state & 2 != 0).count() as i64
        }),
        0x1036 => {
            let was = state(h, |s: &mut Lines| {
                let m = if w == 0 { u32::MAX } else { w as u32 };
                let now = s.ex & !m | l as u32 & m;
                if now & 4 != 0 && s.ex & 4 == 0 {
                    s.list.iter_mut().for_each(|x| x.state |= 0x1000);
                }
                std::mem::replace(&mut s.ex, now)
            });
            redraw(h);
            was as i64
        }
        0x1037 => state(h, |s: &mut Lines| s.ex as i64),
        0x1042 => state(h, |s: &mut Lines| s.mark as i64),
        0x1043 => state(h, |s: &mut Lines| {
            std::mem::replace(&mut s.mark, l as i32) as i64
        }),
        _ => usual(h, id, w, l),
    }
}

#[derive(Clone, Default)]
struct Node {
    text: String,
    parent: u64,
    under: Vec<u64>,
    image: (i32, i32),
    data: i64,
    state: u32,
    /// It has some under it, which the program adds when it is opened.
    has: bool,
}

#[derive(Default)]
struct Tree {
    all: HashMap<u64, Node>,
    roots: Vec<u64>,
    next: u64,
    on: u64,
    top: i32,
    images: u64,
}

impl Tree {
    /// What shows, from top to bottom, and how deep each is.
    fn rows(&self) -> Vec<(u64, i32)> {
        let mut out = Vec::new();
        let mut todo: Vec<(u64, i32)> = self.roots.iter().rev().map(|&r| (r, 0)).collect();
        while let Some((k, d)) = todo.pop() {
            out.push((k, d));
            let n = &self.all[&k];
            if n.state & 0x20 != 0 {
                todo.extend(n.under.iter().rev().map(|&c| (c, d + 1)));
            }
        }
        out
    }
    fn remove(&mut self, k: u64) {
        if let Some(n) = self.all.remove(&k) {
            for c in n.under {
                self.remove(c);
            }
            match self.all.get_mut(&n.parent) {
                Some(p) => p.under.retain(|&c| c != k),
                None => self.roots.retain(|&c| c != k),
            }
        }
        if self.on == k {
            self.on = 0;
        }
    }
    fn near(&self, k: u64, by: i32) -> u64 {
        let p = self.all.get(&k).map_or(0, |n| n.parent);
        let l = self.all.get(&p).map_or(&self.roots, |p| &p.under);
        let at = l.iter().position(|&c| c == k).unwrap_or(0) as i32 + by;
        if at < 0 {
            0
        } else {
            l.get(at as usize).copied().unwrap_or(0)
        }
    }
}

const NODE: i32 = 20;

/// NMTREEVIEW: an action and two items, the old and the new.
fn tree_note(h: u64, code: i32, action: u32, old: u64, new: u64) -> i64 {
    let of = |k: u64| {
        let (st, d) = state(h, |t: &mut Tree| {
            t.all.get(&k).map_or((0, 0), |n| (n.state, n.data))
        });
        // TVITEM: mask, item, state, mask, text, room, images, children, data.
        [
            0x1c,
            k,
            st as u64 | (u32::MAX as u64) << 32,
            0,
            0,
            0,
            d as u64,
        ]
    };
    let (a, b) = (of(old), of(new));
    let mut v = vec![action as u64];
    v.extend(a);
    v.extend(b);
    v.push(0);
    notify(h, code, &v)
}

unsafe fn tree_fit(h: u64, sight: u64) {
    let page = info(h).h / NODE;
    let (n, top) = state(h, |t: &mut Tree| {
        let r = t.rows();
        if let Some(k) = r.iter().position(|r| r.0 == sight) {
            let k = k as i32;
            if k < t.top {
                t.top = k;
            } else if k >= t.top + page {
                t.top = k - page + 1;
            }
        }
        t.top = t.top.clamp(0, (r.len() as i32 - page).max(0));
        (r.len() as i32, t.top)
    });
    SetScrollInfo(
        h,
        1,
        [
            28,
            7,
            0,
            (n - 1).max(0) as u32,
            page.max(1) as u32,
            top as u32,
            0,
        ]
        .as_ptr(),
        1,
    );
    redraw(h);
}

unsafe fn tree_pick(h: u64, k: u64, how: u32) {
    let was = state(h, |t: &mut Tree| t.on);
    if was == k || tree_note(h, -450, how, was, k) != 0 {
        return;
    }
    state(h, |t: &mut Tree| {
        for (x, on) in [(was, false), (k, true)] {
            if let Some(n) = t.all.get_mut(&x) {
                n.state = n.state & !2 | (on as u32) << 1;
            }
        }
        t.on = k;
        // What it is in is opened.
        let mut p = t.all.get(&k).map_or(0, |n| n.parent);
        while let Some(n) = t.all.get_mut(&p) {
            n.state |= 0x20;
            p = n.parent;
        }
    });
    tree_fit(h, k);
    tree_note(h, -451, how, was, k);
}

unsafe fn tree_open(h: u64, k: u64, how: u32) -> bool {
    let Some((open, some)) = state(h, |t: &mut Tree| {
        t.all
            .get(&k)
            .map(|n| (n.state & 0x20 != 0, n.has || !n.under.is_empty()))
    }) else {
        return false;
    };
    let to = match how & 3 {
        1 => false,
        2 => true,
        _ => !open,
    };
    if to == open || !some {
        return false;
    }
    let act = if to { 2 } else { 1 };
    if tree_note(h, -454, act, 0, k) != 0 {
        return false;
    }
    state(h, |t: &mut Tree| {
        if let Some(n) = t.all.get_mut(&k) {
            n.state = n.state & !0x20 | if to { 0x60 } else { 0 };
        }
    });
    tree_fit(h, 0);
    tree_note(h, -455, act, 0, k);
    true
}

unsafe extern "win64" fn tree(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let hit = |l: i64| {
        let (x, y) = at(l);
        state(h, |t: &mut Tree| {
            let r = t.rows();
            let k = t.top + y.div_euclid(NODE);
            r.get(k.max(0) as usize).map(|&(k, d)| (k, x - 3 - d * 18))
        })
    };
    // TVITEM's fields, from its start.
    let read = |p: *const u8, n: &mut Node, wide_: bool| {
        let m = *(p as *const u32);
        let int = |o: usize| *(p.add(o) as *const i32);
        let s = *(p.add(24) as *const u64);
        if m & 1 != 0 && s != 0 && s != u64::MAX {
            n.text = if wide_ { wide(s as _) } else { narrow(s as _) };
        }
        if m & 2 != 0 {
            n.image.0 = int(36);
        }
        if m & 0x20 != 0 {
            n.image.1 = int(40);
        }
        if m & 8 != 0 {
            n.state = n.state & !(int(20) as u32) | int(16) as u32 & int(20) as u32;
        }
        if m & 0x40 != 0 {
            n.has = int(44) != 0;
        }
        if m & 4 != 0 {
            n.data = *(p.add(48) as *const i64);
        }
    };
    match id {
        WM_CREATE => 0,
        WM_SIZE => {
            tree_fit(h, 0);
            0
        }
        WM_PAINT | 0x318 => paint(h, w, |dc| {
            let i = info(h);
            fill(dc, Rect::new(0, 0, i.w, i.h), 0xff_ffff);
            let (rows, top, on, images) = state(h, |t: &mut Tree| {
                let r: Vec<_> = t
                    .rows()
                    .into_iter()
                    .skip(t.top as usize)
                    .take((i.h / NODE + 1) as usize)
                    .map(|(k, d)| (k, d, t.all[&k].clone()))
                    .collect();
                (r, t.top, t.on, t.images)
            });
            let _ = top;
            let iw = if images != 0 {
                pictures(images, |p| (p.w, p.h))
            } else {
                (0, 0)
            };
            for (j, (k, d, n)) in rows.iter().enumerate() {
                let y = j as i32 * NODE;
                let x = 3 + d * 18;
                if (n.has || !n.under.is_empty()) && i.style & 1 != 0 {
                    for q in 0..4 {
                        let r = if n.state & 0x20 != 0 {
                            Rect::new(x + 3 + q, y + 8 + q, 7 - 2 * q, 1)
                        } else {
                            Rect::new(x + 5 + q, y + 6 + q, 1, 7 - 2 * q)
                        };
                        fill(dc, r, 0x60_60_60);
                    }
                }
                let mut tx = x + 16;
                if images != 0 {
                    picture(
                        dc,
                        images,
                        if *k == on { n.image.1 } else { n.image.0 },
                        tx,
                        y + (NODE - iw.1) / 2,
                    );
                    tx += iw.0 + 4;
                }
                let tw = gui(|g| g.text_width(&i.font, &n.text));
                let lit = *k == on && (i.focus || i.style & 0x20 != 0);
                if lit {
                    fill(
                        dc,
                        Rect::new(tx, y + 1, tw + 6, NODE - 2),
                        if i.focus { accent() } else { 0xd9_d9_d9 },
                    );
                }
                let ink = if lit && i.focus {
                    0xff_ffff
                } else if i.on {
                    0
                } else {
                    GREY
                };
                words(
                    dc,
                    &i.font,
                    Rect::new(tx + 3, y, tw + 4, NODE),
                    &n.text,
                    ink,
                    0x824,
                );
            }
        }),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | 0x204 => {
            focus(h);
            if let Some((k, x)) = hit(l) {
                if (0..15).contains(&x) && id != 0x204 {
                    tree_open(h, k, 3);
                } else if x >= 0 {
                    tree_pick(h, k, 1);
                    let r = notify(
                        h,
                        match id {
                            WM_LBUTTONDOWN => -2,
                            0x204 => -5,
                            _ => -3,
                        },
                        &[],
                    );
                    if id == WM_LBUTTONDBLCLK && r == 0 {
                        tree_open(h, k, 3);
                    }
                }
            }
            0
        }
        0x205 => {
            let c = gui(|g| g.cursor());
            send(info(h).parent, 0x7b, h, pack(c.0, c.1));
            0
        }
        WM_VSCROLL | WM_MOUSEWHEEL => {
            let page = info(h).h / NODE;
            state(h, |t: &mut Tree| {
                if id == WM_MOUSEWHEEL {
                    t.top -= (w >> 16) as i16 as i32 * 3 / 120;
                    return;
                }
                match w & 0xffff {
                    0 => t.top -= 1,
                    1 => t.top += 1,
                    2 => t.top -= page,
                    3 => t.top += page,
                    4 | 5 => t.top = gui(|g| g.wins[&h].scroll[1].track),
                    _ => {}
                }
            });
            tree_fit(h, 0);
            0
        }
        WM_KEYDOWN => {
            let (rows, on) = state(h, |t: &mut Tree| (t.rows(), t.on));
            let k = rows.iter().position(|r| r.0 == on).unwrap_or(0) as i32;
            notify(h, -412, &[w & 0xffff]);
            let to = match w {
                0x26 => k - 1,
                0x28 => k + 1,
                0x24 => 0,
                0x23 => i32::MAX,
                0x25 => {
                    if !tree_open(h, on, 1) {
                        let p = state(h, |t: &mut Tree| t.all.get(&on).map_or(0, |n| n.parent));
                        if p != 0 {
                            tree_pick(h, p, 2);
                        }
                    }
                    return 0;
                }
                0x27 => {
                    if !tree_open(h, on, 2) {
                        let c = state(h, |t: &mut Tree| {
                            t.all.get(&on).and_then(|n| n.under.first().copied())
                        });
                        if let Some(c) = c {
                            tree_pick(h, c, 2);
                        }
                    }
                    return 0;
                }
                0xd => {
                    return {
                        notify(h, -4, &[]);
                        0
                    };
                }
                _ => return default(h, id, w, l),
            };
            if !rows.is_empty() {
                tree_pick(h, rows[to.clamp(0, rows.len() as i32 - 1) as usize].0, 2);
            }
            0
        }
        // TVM_INSERTITEM: parent, after which, the item.
        0x1100 | 0x1132 => {
            let p = l as *const u8;
            let parent = *(p as *const u64);
            let after = *(p.add(8) as *const u64);
            let mut n = Node::default();
            read(p.add(16), &mut n, id == 0x1132);
            let k = state(h, |t: &mut Tree| {
                t.next += 1;
                let k = t.next;
                let parent = if t.all.contains_key(&parent) {
                    parent
                } else {
                    0
                };
                n.parent = parent;
                let l = t.all.get(&parent).map_or(&t.roots, |p| &p.under);
                let at = match after as i64 as i32 {
                    -0xffff => 0,
                    -0xfffd => {
                        let key = n.text.to_lowercase();
                        l.iter()
                            .position(|c| t.all[c].text.to_lowercase() > key)
                            .unwrap_or(l.len())
                    }
                    _ => l
                        .iter()
                        .position(|&c| c == after)
                        .map_or(l.len(), |i| i + 1),
                };
                t.all.insert(k, n);
                match t.all.get_mut(&parent) {
                    Some(p) => p.under.insert(at, k),
                    None => t.roots.insert(at, k),
                }
                k
            });
            tree_fit(h, 0);
            k as i64
        }
        0x1101 => {
            state(h, |t: &mut Tree| {
                if l == 0 || l as i32 == -0x10000 {
                    t.all.clear();
                    t.roots.clear();
                    t.on = 0;
                } else {
                    t.remove(l as u64);
                }
            });
            tree_fit(h, 0);
            1
        }
        0x1102 => tree_open(h, l as u64, w as u32) as i64,
        0x1104 => {
            let i = info(h);
            let item = *(l as *const u64);
            let k = state(h, |t: &mut Tree| {
                t.rows()
                    .iter()
                    .position(|r| r.0 == item)
                    .map(|k| k as i32 - t.top)
            });
            let Some(k) = k else { return 0 };
            *(l as *mut [i32; 4]) = [0, k * NODE, i.w, (k + 1) * NODE];
            1
        }
        0x1105 => state(h, |t: &mut Tree| t.all.len() as i64),
        0x1108 => state(h, |t: &mut Tree| t.images as i64),
        0x1109 => {
            let was = state(h, |t: &mut Tree| std::mem::replace(&mut t.images, l as u64));
            redraw(h);
            was as i64
        }
        0x110a => state(h, |t: &mut Tree| {
            let k = l as u64;
            let v = match w {
                0 => t.roots.first().copied().unwrap_or(0),
                1 => t.near(k, 1),
                2 => t.near(k, -1),
                3 => t.all.get(&k).map_or(0, |n| n.parent),
                4 => t
                    .all
                    .get(&k)
                    .map_or(&t.roots, |n| &n.under)
                    .first()
                    .copied()
                    .unwrap_or(0),
                5 => t.rows().get(t.top as usize).map_or(0, |r| r.0),
                9 => t.on,
                _ => 0,
            };
            v as i64
        }),
        0x110b => {
            match w {
                5 => tree_fit(h, l as u64),
                _ => tree_pick(h, l as u64, 0),
            }
            1
        }
        0x110c | 0x113e => {
            let p = l as *mut u8;
            let k = *(p.add(8) as *const u64);
            state(h, |t: &mut Tree| {
                let Some(n) = t.all.get(&k) else { return 0 };
                let m = *(p as *const u32);
                let int = |o: usize, v: i32| *(p.add(o) as *mut i32) = v;
                if m & 1 != 0 {
                    let (to, room) = (
                        *(p.add(24) as *const u64),
                        *(p.add(32) as *const i32) as usize,
                    );
                    if to != 0 && room > 0 && id == 0x113e {
                        cut_wide(&n.text, to as _, room);
                    }
                }
                if m & 2 != 0 {
                    int(36, n.image.0);
                }
                if m & 0x20 != 0 {
                    int(40, n.image.1);
                }
                int(16, n.state as i32);
                if m & 0x40 != 0 {
                    int(44, (n.has || !n.under.is_empty()) as i32);
                }
                if m & 4 != 0 {
                    *(p.add(48) as *mut i64) = n.data;
                }
                1
            })
        }
        0x110d | 0x113f => {
            let p = l as *const u8;
            let k = *(p.add(8) as *const u64);
            state(h, |t: &mut Tree| {
                if let Some(n) = t.all.get_mut(&k) {
                    read(p, n, id == 0x113f);
                }
            });
            redraw(h);
            1
        }
        0x1111 => {
            let p = l as *mut i32;
            let r = hit(pack(*p, *p.add(1)));
            *(p.add(4) as *mut u64) = r.map_or(0, |r| r.0);
            *p.add(2) = match r {
                None => 1,
                Some((_, x)) if (0..15).contains(&x) => 0x10,
                Some((_, x)) if x < 0 => 8,
                _ => 4,
            };
            r.map_or(0, |r| r.0 as i64)
        }
        0x1114 => {
            tree_fit(h, l as u64);
            0
        }
        0x1127 => state(h, |t: &mut Tree| {
            t.all.get(&w).map_or(0, |n| (n.state & l as u32) as i64)
        }),
        _ => usual(h, id, w, l),
    }
}

api! { table;
    fn ImageList_Create(w: i32, h: i32, _f: u32, _n: i32, _g: i32) -> u64 {
        let i = gui(|g| g.handle());
        pictures(i, |p| (p.w, p.h) = (w, h));
        i
    }
    fn ImageList_Destroy(i: u64) -> Bool { forget(i); 1 }
    fn ImageList_GetImageCount(i: u64) -> i32 { pictures(i, |p| p.list.len() as i32) }
    fn ImageList_Add(i: u64, b: u64, m: u64) -> i32 { add_strip(i, b, if m != 0 { Ok(m) } else { Err(u32::MAX) }) }
    fn ImageList_AddMasked(i: u64, b: u64, c: u32) -> i32 { add_strip(i, b, Err(c)) }
    fn ImageList_ReplaceIcon(i: u64, at: i32, icon: u64) -> i32 {
        let Some(k) = gui(|g| g.icons.get(&icon).cloned()) else { return -1 };
        pictures(i, |p| {
            let px = (0..p.w * p.h).map(|j| k.px[((j / p.w * k.h / p.h) * k.w + j % p.w * k.w / p.w) as usize]).collect();
            if at >= 0 && (at as usize) < p.list.len() { p.list[at as usize] = px; return at; }
            p.list.push(px);
            p.list.len() as i32 - 1
        })
    }
    fn ImageList_AddIcon(i: u64, icon: u64) -> i32 { ImageList_ReplaceIcon(i, -1, icon) }
    fn ImageList_Remove(i: u64, at: i32) -> Bool { pictures(i, |p| if at < 0 { p.list.clear() } else if (at as usize) < p.list.len() { p.list.remove(at as usize); }); 1 }
    fn ImageList_SetImageCount(i: u64, n: u32) -> Bool { pictures(i, |p| { let k = (p.w * p.h) as usize; p.list.resize(n as usize, vec![0; k]); }); 1 }
    fn ImageList_Draw(i: u64, n: i32, dc: u64, x: i32, y: i32, _f: u32) -> Bool { picture(dc, i, n, x, y); 1 }
    fn ImageList_DrawEx(i: u64, n: i32, dc: u64, x: i32, y: i32, _w: i32, _h: i32, _b: u32, _g: u32, _f: u32) -> Bool { picture(dc, i, n, x, y); 1 }
    fn ImageList_GetIconSize(i: u64, w: *mut i32, h: *mut i32) -> Bool { (*w, *h) = pictures(i, |p| (p.w, p.h)); 1 }
    fn ImageList_SetBkColor(_i: u64, _c: u32) -> u32 { u32::MAX }
    fn ImageList_GetBkColor(_i: u64) -> u32 { u32::MAX }
    fn ImageList_GetIcon(i: u64, n: i32, _f: u32) -> u64 {
        let Some((px, w, h)) = pictures(i, |p| p.list.get(n as usize).map(|x| (x.clone(), p.w, p.h))) else { return 0 };
        gui(|g| { let k = g.handle(); g.icons.insert(k, Icon { w, h, px, hot: (0, 0) }); k })
    }
    fn ImageList_LoadImageW(m: u64, n: u64, w: i32, _g: i32, mask: u32, kind: u32, f: u32) -> u64 {
        let b = res::LoadImageW(m, n, kind, 0, 0, f);
        if b == 0 { return 0; }
        let h = gui(|g| match g.object(b) { Some(gdi::Object::Bitmap(b)) => b.h, _ => 16 });
        let i = ImageList_Create(w, h, 0, 0, 0);
        add_strip(i, b, Err(mask));
        i
    }
    fn CreateStatusWindowW(style: u32, t: *const u16, p: u64, id: u32) -> u64 { child("msctls_statusbar32", &if t.is_null() { String::new() } else { wide(t) }, style, 0, [0; 4], p, id as u64) }
    fn CreateToolbarEx(p: u64, style: u32, id: u32, _n: i32, m: u64, b: u64, tools: *const u8, count: i32, _x: i32, _y: i32, w: i32, h: i32, _s: u32) -> u64 {
        let t = child("ToolbarWindow32", "", style, 0, [0; 4], p, id as u64);
        toolbar(t, 0x420, 0, pack(w, h));
        if m != 0 || b != 0 { toolbar(t, 0x413, 1, [m, b].as_ptr() as i64); }
        toolbar(t, 0x414, count as u64, tools as i64);
        t
    }
    fn SetWindowSubclass(h: u64, f: u64, id: u64, data: u64) -> Bool {
        // The window's own procedure is kept for DefSubclassProc.
        let list = state(h ^ 1 << 63, |s: &mut Vec<(u64, u64, u64)>| {
            match s.iter_mut().find(|x| (x.0, x.1) == (f, id)) { Some(x) => x.2 = data, None => s.push((f, id, data)) }
            s.len()
        });
        if gui(|g| g.wins.get(&h).is_some_and(|w| w.proc != subclassed as *const () as u64)) && list > 0 {
            let old = SetWindowLongPtrW(h, -4, subclassed as *const () as i64);
            gui(|g| if let Some(w) = g.wins.get_mut(&h) { w.wide = true; w.props.insert("segwin.proc".into(), old as u64); });
        }
        1
    }
    fn GetWindowSubclass(h: u64, f: u64, id: u64, to: *mut u64) -> Bool {
        let d = state(h ^ 1 << 63, |s: &mut Vec<(u64, u64, u64)>| s.iter().find(|x| (x.0, x.1) == (f, id)).map(|x| x.2));
        if !to.is_null() { *to = d.unwrap_or(0); }
        d.is_some() as Bool
    }
    fn ImageList_SetIconSize(i: u64, w: i32, h: i32) -> Bool { pictures(i, |p| (p.w, p.h, p.list) = (w, h, Vec::new())); 1 }
    fn ImageList_GetImageInfo(i: u64, n: i32, to: *mut u8) -> Bool {
        std::ptr::write_bytes(to, 0, 40);
        let (w, h) = pictures(i, |p| (p.w, p.h));
        *(to.add(24) as *mut [i32; 4]) = [0, n * h, w, (n + 1) * h];
        1
    }
    fn RemoveWindowSubclass(h: u64, f: u64, id: u64) -> Bool { state(h ^ 1 << 63, |s: &mut Vec<(u64, u64, u64)>| s.retain(|x| (x.0, x.1) != (f, id))); 1 }
    fn DefSubclassProc(h: u64, id: u32, w: u64, l: i64) -> i64 {
        let next = DEPTH.with(|d| { let v = d.get(); d.set(v.wrapping_sub(1)); v });
        let r = subclass(h, id, w, l, next);
        DEPTH.with(|d| d.set(next));
        r
    }
    fn PropertySheetW(_p: u64) -> i64 { -1 }
}

thread_local! {
    /// How many of a window's subclass procedures are still to be called.
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

unsafe fn subclass(h: u64, id: u32, w: u64, l: i64, left: usize) -> i64 {
    let s = state(h ^ 1 << 63, |s: &mut Vec<(u64, u64, u64)>| {
        left.checked_sub(1).and_then(|k| s.get(k).copied())
    });
    match s {
        Some((f, sid, data)) => {
            let f: unsafe extern "win64" fn(u64, u32, u64, i64, u64, u64) -> i64 =
                std::mem::transmute(f);
            let was = DEPTH.with(|d| d.replace(left - 1));
            let r = f(h, id, w, l, sid, data);
            DEPTH.with(|d| d.set(was));
            r
        }
        None => {
            let old = gui(|g| {
                g.wins
                    .get(&h)
                    .and_then(|w| w.props.get("segwin.proc").copied())
            })
            .unwrap_or(0);
            call(old, true, true, h, id, w, l)
        }
    }
}

unsafe extern "win64" fn subclassed(h: u64, id: u32, w: u64, l: i64) -> i64 {
    let n = state(h ^ 1 << 63, |s: &mut Vec<(u64, u64, u64)>| s.len());
    let r = subclass(h, id, w, l, n);
    if id == WM_NCDESTROY {
        forget(h ^ 1 << 63);
    }
    r
}
