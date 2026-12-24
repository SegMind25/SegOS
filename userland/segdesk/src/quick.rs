//! What the shell shows over the windows: the quick panel (network,
//! sound, light and notifications), the menus of a right click, the
//! notifications, the clipboard's last texts, and the choice of a part of
//! the screen for a picture.

use crate::desk::*;
use crate::font::Font;
use crate::gfx::{Canvas, Rect, rgb, rgba};
use crate::icons::{self, Icon};
use crate::input::BTN_LEFT;
use crate::knobs::Do;
use crate::layout;
use crate::lock::plate;
use crate::look::{bevel, outline};
use crate::notes::Note;
use crate::shell::PANEL;
use std::time::{Duration, Instant};

const WIDTH: i32 = 372;
const PAD: i32 = 14;
const TILE_H: i32 = 52;
const SLIDER_H: i32 = 42;
const NOTE_H: i32 = 58;
/// So many notifications fit in the panel, and on the screen.
const NOTES: usize = 4;
const BANNERS: usize = 3;
pub const START_TIME: Duration = Duration::from_secs(12);
pub const LEVEL_TIME: Duration = Duration::from_millis(1500);

/// A thing to click in the quick panel.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Settings,
    Lock,
    Wifi,
    Bluetooth,
    Mode,
    Quiet,
    Keys,
    Shot,
    Mute,
    Volume,
    MicMute,
    Mic,
    Light,
    Clear,
    Note(u32),
    /// One of the clipboard's last texts.
    Text(usize),
}

/// What an entry of a right click's menu does.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Run(String),
    Pin(String),
    Unpin(String),
    Close(SKey),
    Minimize(SKey),
    Maximize(SKey),
    Mode,
}

pub struct Choices {
    pub x: i32,
    pub y: i32,
    pub items: Vec<(Icon, String, Choice)>,
}

const CHOICE_W: i32 = 220;
const CHOICE_H: i32 = 34;

impl Desk {
    /// The quick panel, and what can be clicked in it.
    pub(crate) fn quick_parts(&self) -> (Rect, Vec<(Rect, Act)>) {
        let now = self.knobs.now();
        let sliders: Vec<(Act, bool)> = vec![
            (Act::Volume, now.volume.is_some()),
            (Act::Mic, now.mic.is_some()),
            (Act::Light, now.light.is_some()),
        ];
        let sliders = sliders.into_iter().filter(|s| s.1);
        let notes = self.notes.all();
        let shown = notes.len().min(NOTES) as i32;
        let n = sliders.clone().count() as i32;
        let h = 52 + 3 * (TILE_H + 8) + n * SLIDER_H + 38 + shown.max(1) * NOTE_H + 6;
        let h = h.min(self.h - PANEL - 16);
        let all = Rect::new(self.w - WIDTH - 8, self.h - PANEL - 8 - h, WIDTH, h);
        let mut out = vec![
            (Rect::new(all.x + all.w - 46, all.y + 10, 34, 34), Act::Lock),
            (
                Rect::new(all.x + all.w - 86, all.y + 10, 34, 34),
                Act::Settings,
            ),
        ];
        let w = (WIDTH - 2 * PAD - 8) / 2;
        let tiles = [
            Act::Wifi,
            Act::Bluetooth,
            Act::Mode,
            Act::Quiet,
            Act::Keys,
            Act::Shot,
        ];
        let mut y = all.y + 52;
        for (i, t) in tiles.into_iter().enumerate() {
            let (col, row) = (i as i32 % 2, i as i32 / 2);
            let r = Rect::new(
                all.x + PAD + col * (w + 8),
                y + row * (TILE_H + 8),
                w,
                TILE_H,
            );
            out.push((r, t));
        }
        y += 3 * (TILE_H + 8);
        for (act, _) in sliders {
            let sign = match act {
                Act::Volume => Some(Act::Mute),
                Act::Mic => Some(Act::MicMute),
                _ => None,
            };
            out.extend(sign.map(|s| (Rect::new(all.x + PAD, y + 4, 34, 34), s)));
            let r = Rect::new(all.x + PAD + 44, y + 10, WIDTH - 2 * PAD - 94, 22);
            out.push((r, act));
            y += SLIDER_H;
        }
        if shown > 0 {
            let r = Rect::new(all.x + all.w - PAD - 64, y + 6, 64, 26);
            out.push((r, Act::Clear));
        }
        y += 38;
        for note in notes.iter().take(NOTES) {
            let r = Rect::new(all.x + PAD, y, WIDTH - 2 * PAD, NOTE_H - 6);
            if r.y + r.h < all.y + all.h {
                out.push((r, Act::Note(note.id)));
            }
            y += NOTE_H;
        }
        (all, out)
    }

    /// The clipboard's last texts, by the pointer's corner of the screen.
    pub(crate) fn text_parts(&self) -> (Rect, Vec<(Rect, Act)>) {
        let n = self.held.lock().unwrap().texts.len().min(9) as i32;
        let h = 46 + n.max(1) * 36 + 10;
        let all = Rect::new((self.w - 460) / 2, (self.h - PANEL - h) / 2, 460, h);
        let out = (0..n).map(|i| {
            let r = Rect::new(all.x + 10, all.y + 46 + i * 36, all.w - 20, 32);
            (r, Act::Text(i as usize))
        });
        (all, out.collect())
    }

    pub(crate) fn choice_rect(&self) -> Rect {
        let Some(c) = &self.choices else {
            return Rect::new(0, 0, 0, 0);
        };
        let h = c.items.len() as i32 * CHOICE_H + 12;
        let x = c.x.min(self.w - CHOICE_W - 6).max(6);
        let y = if c.y + h > self.h - 6 { c.y - h } else { c.y };
        Rect::new(x, y.max(6), CHOICE_W, h)
    }

    fn choice_item(&self, i: usize) -> Rect {
        let r = self.choice_rect();
        Rect::new(r.x + 6, r.y + 6 + i as i32 * CHOICE_H, r.w - 12, CHOICE_H)
    }

    /// The notifications on the screen, and where.
    pub(crate) fn banners(&self) -> Vec<(Rect, Note)> {
        if self.quick || self.lock.is_some() {
            return Vec::new();
        }
        let up = self.notes.all().into_iter().filter(|n| n.up);
        up.take(BANNERS)
            .enumerate()
            .map(|(i, n)| {
                let r = Rect::new(self.w - 352, 14 + i as i32 * 88, 338, 76);
                (r, n)
            })
            .collect()
    }

    /// Whether the pointer is over something here, not over a window.
    pub(crate) fn over_quick(&self, x: i32, y: i32) -> bool {
        self.choices.is_some() && self.choice_rect().contains(x, y)
            || self.quick && self.quick_parts().0.contains(x, y)
            || self.texts && self.text_parts().0.contains(x, y)
            || self.banners().iter().any(|(r, _)| r.contains(x, y))
            || self.cutting.is_some()
    }

    pub(crate) fn quick_hover(&self, x: i32, y: i32) -> Option<Hover> {
        if let Some(c) = &self.choices {
            let i = (0..c.items.len()).find(|&i| self.choice_item(i).contains(x, y));
            return i.map(Hover::Choice);
        }
        let find = |v: Vec<(Rect, Act)>| {
            let hit = v.into_iter().find(|(r, _)| r.contains(x, y));
            hit.map(|(_, a)| Hover::Quick(a))
        };
        if self.texts {
            return find(self.text_parts().1);
        }
        if self.quick && self.quick_parts().0.contains(x, y) {
            return find(self.quick_parts().1).or(Some(Hover::Nothing));
        }
        let banner = self.banners().into_iter().find(|(r, _)| r.contains(x, y));
        banner.map(|(_, n)| Hover::Quick(Act::Note(n.id)))
    }

    /// Closes the menus and panels of this file.
    pub(crate) fn close_quick(&mut self) {
        self.choices = None;
        self.quick = false;
        self.texts = false;
        self.dirty = true;
    }

    /// A button went down or up; true if it was for something here.
    pub(crate) fn quick_button(&mut self, button: u16, down: bool) -> bool {
        let (x, y) = (self.px as i32, self.py as i32);
        if let Some(from) = self.cutting {
            if button != BTN_LEFT {
                self.cutting = None;
            } else if down {
                self.cutting = Some(Some((x, y)));
            } else if let Some(from) = from {
                self.cutting = None;
                self.cut(from, (x, y));
            }
            self.dirty = true;
            return true;
        }
        if !down {
            // (Up again, after what was clicked here.)
            return self.sliding.take().is_some() || self.over_quick(x, y);
        }
        if self.choices.is_some() {
            let hit = self.quick_hover(x, y);
            let c = self.choices.take();
            self.dirty = true;
            if let (Some(Hover::Choice(i)), Some(c)) = (hit, c) {
                self.choose(c.items[i].2.clone());
                return true;
            }
            // Elsewhere: only closed, but the panel and windows go on.
        }
        if self.texts {
            if let Some(Hover::Quick(Act::Text(i))) = self.quick_hover(x, y) {
                let text = self.held.lock().unwrap().texts.get(i).cloned();
                if let Some(t) = text {
                    self.hold_text(&t);
                }
            }
            self.close_quick();
            return true;
        }
        if self.quick && !self.quick_parts().0.contains(x, y) {
            self.quick = false;
            self.dirty = true;
            // (The clock opens it again otherwise.)
            return y >= self.h - self.panel() && self.hover == Hover::Clock;
        }
        match self.quick_hover(x, y) {
            Some(Hover::Quick(a)) if button == BTN_LEFT => {
                self.act(a);
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    fn act(&mut self, a: Act) {
        let now = self.knobs.now();
        match a {
            Act::Settings => {
                self.quick = false;
                self.spawn("segsettings");
            }
            Act::Lock => {
                self.quick = false;
                if !self.lock_session() {
                    let text = "There is no password to unlock it with.";
                    self.notes.say("SegOS", "The screen was not locked", text);
                }
            }
            // The sign turns it on and off, the rest opens its settings.
            Act::Wifi if self.on_sign(a) && now.wifi.is_some() => {
                self.knobs.go(Do::Wifi(now.wifi == Some(false)));
            }
            Act::Bluetooth if self.on_sign(a) && now.bluetooth.is_some() => {
                self.knobs.go(Do::Bluetooth(now.bluetooth == Some(false)));
            }
            Act::Wifi => {
                self.quick = false;
                self.spawn("segsettings --page network");
            }
            Act::Bluetooth => {
                self.quick = false;
                self.spawn("segsettings --page bluetooth");
            }
            Act::Mode => self.other_mode(),
            Act::Quiet => self.notes.set_quiet(!self.notes.quiet()),
            Act::Keys if self.layouts.len() > 1 => self.next_layout(),
            Act::Keys => {
                self.quick = false;
                self.spawn("segsettings --page keyboard");
            }
            Act::Shot => {
                self.quick = false;
                self.cutting = Some(None);
            }
            Act::Mute => self.knobs.go(Do::Muted(!now.muted)),
            Act::MicMute => self.knobs.go(Do::MicOff(!now.mic_off)),
            Act::Volume | Act::Mic | Act::Light => {
                self.sliding = Some(a);
                self.slide();
            }
            Act::Clear => self.notes.clear(),
            Act::Note(id) => self.notes.click(id),
            Act::Text(_) => {}
        }
        self.dirty = true;
    }

    /// Whether the pointer is on the sign of tile `a`.
    fn on_sign(&self, a: Act) -> bool {
        let parts = self.quick_parts().1;
        let r = parts.into_iter().find(|p| p.1 == a);
        r.is_some_and(|(r, _)| (self.px as i32) < r.x + 44)
    }

    /// Moves the held slider to the pointer.
    pub(crate) fn slide(&mut self) {
        let Some(a) = self.sliding else { return };
        let parts = self.quick_parts().1;
        let Some((r, _)) = parts.into_iter().find(|p| p.1 == a) else {
            return;
        };
        let v = ((self.px as i32 - r.x) as f32 / r.w as f32).clamp(0.0, 1.0);
        self.knobs.go(match a {
            Act::Volume => Do::Volume(v),
            Act::Mic => Do::Mic(v),
            _ => Do::Light(v.max(0.05)),
        });
        self.dirty = true;
    }

    /// The keys for the volume and the light.
    pub(crate) fn step(&mut self, a: Act, by: f32) {
        let now = self.knobs.now();
        match a {
            Act::Mute => self.knobs.go(Do::Muted(!now.muted)),
            Act::MicMute => self.knobs.go(Do::MicOff(!now.mic_off)),
            Act::Mic => {
                let v = now.mic.unwrap_or(0.4);
                self.knobs.go(Do::Mic((v + by).clamp(0.0, 1.0)));
            }
            Act::Volume => {
                // (Not known yet: it is asked for anew.)
                let v = now.volume.unwrap_or(0.4);
                self.knobs.go(Do::Volume((v + by).clamp(0.0, 1.0)));
            }
            _ => {
                let v = now.light.unwrap_or(0.5);
                self.knobs.go(Do::Light((v + by).clamp(0.05, 1.0)));
            }
        }
        self.level = Some((Instant::now(), a));
        self.dirty = true;
    }

    /// From dark to light, or back.
    pub(crate) fn other_mode(&mut self) {
        let light = !self.theme.light;
        if let Err(e) = crate::theme::save_light(light) {
            eprintln!("segdesk: the theme: {e}");
        }
        self.theme_stamp = crate::theme::stamp();
        if let Some(t) = crate::theme::by_id(self.theme.id, light) {
            self.set_theme(t);
        }
        self.tell_theme();
    }

    /// Opens the menu of a right click, if there is one for what is here.
    pub(crate) fn right_click(&mut self) -> bool {
        let (x, y) = (self.px as i32, self.py as i32);
        let mut items = Vec::new();
        let pin = |d: &Desk, app: usize| {
            let id = d.apps[app].id.clone();
            if d.pins.contains(&id) {
                (Icon::Minus, "Unpin".to_string(), Choice::Unpin(id))
            } else {
                (Icon::Plus, "Pin to the bar".to_string(), Choice::Pin(id))
            }
        };
        let open = |d: &Desk, app: usize| {
            let cmd = d.apps[app].cmd.clone();
            let name = format!("Open {}", d.apps[app].name);
            (Icon::Forward, name, Choice::Run(cmd))
        };
        let run = |icon, name: &str, cmd: &str| (icon, name.into(), Choice::Run(cmd.into()));
        match self.hover {
            Hover::MenuItem(i) if self.menu_open => {
                let Some(&app) = self.menu_apps().get(i) else {
                    return false;
                };
                items.extend([open(self, app), pin(self, app)]);
            }
            _ if self.menu_open => return false,
            Hover::Pin(i) => {
                let Some(app) = self.pinned(i) else {
                    return false;
                };
                items.extend([open(self, app), pin(self, app)]);
            }
            Hover::Task(i) => {
                let (k, full, down) = {
                    let w = &self.wins[i];
                    (w.key, w.snap == Some(Snap::Full), w.minimized)
                };
                if let Some(app) = self.app_of(k) {
                    items.extend([open(self, app), pin(self, app)]);
                }
                let name = if full { "Restore" } else { "Maximize" };
                items.push((Icon::Fit, name.into(), Choice::Maximize(k)));
                let name = if down { "Show" } else { "Minimize" };
                items.push((Icon::Minus, name.into(), Choice::Minimize(k)));
                items.push((Icon::Trash, "Close".into(), Choice::Close(k)));
            }
            _ if y >= self.h - self.panel() => {
                items.push(run(Icon::Monitor, "System monitor", "segmonitor"));
                items.push(run(Icon::Settings, "Settings", "segsettings"));
            }
            // The empty desktop.
            _ if self.nothing_at(x, y) => {
                let mode = if self.theme.light {
                    (Icon::Moon, "Dark mode".into(), Choice::Mode)
                } else {
                    (Icon::Sun, "Light mode".into(), Choice::Mode)
                };
                items.push(run(Icon::Terminal, "Terminal", "segterm"));
                items.push(run(Icon::Folder, "Files", "segfiles"));
                items.push(mode);
                items.push(run(
                    Icon::Palette,
                    "Change the look",
                    "segsettings --page appearance",
                ));
                items.push(run(Icon::Settings, "Settings", "segsettings"));
            }
            _ => return false,
        }
        self.choices = Some(Choices { x, y, items });
        self.dirty = true;
        true
    }

    fn choose(&mut self, c: Choice) {
        match c {
            Choice::Run(cmd) => {
                self.menu_open = false;
                self.spawn(&cmd);
            }
            Choice::Pin(id) => {
                self.pins.push(id);
                self.save_pins();
            }
            Choice::Unpin(id) => {
                self.pins.retain(|p| *p != id);
                self.save_pins();
            }
            Choice::Close(k) => self.close(k),
            Choice::Maximize(k) => {
                self.focus_window(Some(k));
                self.maximize_or_not(k);
            }
            Choice::Minimize(k) => {
                let down = self.win_index(k).is_some_and(|i| self.wins[i].minimized);
                if down {
                    self.focus_window(Some(k));
                } else {
                    self.minimize(k);
                }
            }
            Choice::Mode => self.other_mode(),
        }
        self.dirty = true;
    }

    fn save_pins(&self) {
        if let Err(e) = crate::apps::save_pins(&self.pins) {
            eprintln!("segdesk: the pins: {e}");
        }
    }

    /// Draws a program's own icon, or the desktop's for it.
    pub(crate) fn draw_icon(
        &self,
        cv: &mut Canvas,
        f: &mut Font,
        at: (i32, i32),
        size: i32,
        icon: &str,
        name: &str,
    ) {
        let own = self.pictures.as_ref().and_then(|p| p.get(icon, size));
        match own {
            Some(i) => {
                let (x, y) = (at.0 - i.w / 2, at.1 - i.h / 2);
                cv.blit(&i.px, i.w, i.h, i.w, x, y, false);
            }
            None => crate::look::icon(cv, self.theme, f, at.0, at.1, size, name),
        }
    }

    /// A box that can be clicked: pressed in or lit when `on`.
    fn tile(&self, cv: &mut Canvas, r: Rect, on: bool, over: bool) -> u32 {
        let t = self.theme;
        if t.pixel {
            let face = match (on, over) {
                (true, _) => t.accent,
                (false, true) => t.select,
                _ => t.panel,
            };
            outline(cv, r.grow(2), 2, rgb(crate::theme::P_INK));
            bevel(cv, r, face, on);
        } else {
            let face = if on {
                rgb(t.accent)
            } else {
                t.veil(if over { 34 } else { 18 })
            };
            cv.round_rect(r, 10, face);
        }
        if on { t.on_accent() } else { t.text }
    }

    fn bar(&self, cv: &mut Canvas, r: Rect, v: f32, dead: bool) {
        let t = self.theme;
        let fill = if dead { t.dim } else { t.accent };
        let to = (r.w as f32 * v.clamp(0.0, 1.0)) as i32;
        let mid = r.y + r.h / 2;
        if t.pixel {
            let track = Rect::new(r.x, mid - 5, r.w, 10);
            outline(cv, track.grow(2), 2, rgb(crate::theme::P_INK));
            cv.fill(track, rgb(t.content));
            cv.fill(Rect::new(r.x, mid - 5, to, 10), rgb(fill));
            let knob = Rect::new(r.x + to - 6, mid - 10, 12, 20);
            outline(cv, knob.grow(2), 2, rgb(crate::theme::P_INK));
            bevel(cv, knob, t.select, false);
        } else {
            cv.round_rect(Rect::new(r.x, mid - 3, r.w, 6), 3, t.veil(40));
            cv.round_rect(Rect::new(r.x, mid - 3, to.max(6), 6), 3, rgb(fill));
            cv.circle((r.x + to) as f32, mid as f32, 8.0, rgb(0xff_ff_ff));
            cv.circle((r.x + to) as f32, mid as f32, 5.0, rgb(fill));
        }
    }

    pub(crate) fn draw_quick(&self, cv: &mut Canvas, font: &mut Font, bold: &mut Font) {
        let t = self.theme;
        let words = |cv: &mut Canvas, f: &mut Font, size, x, y, s: &str, w, c| {
            cv.text_fit(f, size, x, y, s, w, rgb(c));
        };
        if self.quick {
            let (all, parts) = self.quick_parts();
            let now = self.knobs.now();
            plate(cv, t, all);
            let (h, m, date) = crate::shell::clock();
            let time = format!("{h:02}:{m:02}");
            cv.text(bold, 20, all.x + PAD, all.y + 34, &time, rgb(t.text));
            let x = all.x + PAD + bold.width(&time, 20) + 12;
            cv.text(font, 12, x, all.y + 32, &date, rgb(t.dim));
            let notes = self.notes.all();
            for (r, act) in &parts {
                let over = self.hover == Hover::Quick(*act);
                let on_off = |on: bool| if on { "On" } else { "Off" }.to_string();
                let tile = match act {
                    Act::Wifi => {
                        let (on, what) = match (&now.ssid, now.wifi, now.cable) {
                            (Some(s), ..) => (true, s.clone()),
                            (_, _, true) => (true, "Cable".into()),
                            (_, Some(true), _) => (false, "Not connected".into()),
                            (_, Some(false), _) => (false, "Off".into()),
                            _ => (false, "No Wi-Fi card".into()),
                        };
                        let wired = now.ssid.is_none() && now.cable;
                        let icon = if wired { Icon::Network } else { Icon::Wifi };
                        Some((icon, "Network", what, on))
                    }
                    Act::Bluetooth => {
                        let what = now.bluetooth.map_or("None here".into(), on_off);
                        let on = now.bluetooth == Some(true);
                        Some((Icon::Bluetooth, "Bluetooth", what, on))
                    }
                    Act::Mode => {
                        let what = on_off(!t.light);
                        Some((Icon::Moon, "Dark mode", what, !t.light))
                    }
                    Act::Quiet => {
                        let on = self.notes.quiet();
                        Some((Icon::Bell, "Do not disturb", on_off(on), on))
                    }
                    Act::Keys => {
                        let what = layout::now().name.to_string();
                        Some((Icon::Keyboard, "Keyboard", what, false))
                    }
                    Act::Shot => {
                        let what = "Part of the screen".to_string();
                        Some((Icon::Camera, "Screenshot", what, false))
                    }
                    _ => None,
                };
                if let Some((icon, name, what, on)) = tile {
                    let ink = self.tile(cv, *r, on, over);
                    icons::draw(cv, t.pixel, icon, r.x + 24, r.y + r.h / 2, 22, ink);
                    let w = r.w - 52;
                    words(cv, bold, 12, r.x + 46, r.y + 22, name, w, ink);
                    let ink = if on { ink } else { t.dim };
                    words(cv, font, 11, r.x + 46, r.y + 39, &what, w, ink);
                    continue;
                }
                match act {
                    Act::Settings | Act::Lock => {
                        let ink = self.tile(cv, *r, false, over);
                        let icon = match act {
                            Act::Lock => Icon::Lock,
                            _ => Icon::Settings,
                        };
                        let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
                        icons::draw(cv, t.pixel, icon, cx, cy, 18, ink);
                    }
                    Act::Mute | Act::MicMute => {
                        let icon = match act {
                            Act::MicMute if now.mic_off => Icon::MicOff,
                            Act::MicMute => Icon::Mic,
                            _ if now.muted || now.volume == Some(0.0) => Icon::Muted,
                            _ => Icon::Sound,
                        };
                        let ink = if over { t.accent } else { t.text };
                        let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
                        icons::draw(cv, t.pixel, icon, cx, cy, 22, ink);
                    }
                    Act::Volume | Act::Mic | Act::Light => {
                        let v = match act {
                            Act::Volume => now.volume,
                            Act::Mic => now.mic,
                            _ => now.light,
                        };
                        let v = v.unwrap_or(0.0);
                        if *act == Act::Light {
                            let at = (r.x - 27, r.y + r.h / 2);
                            icons::draw(cv, t.pixel, Icon::Sun, at.0, at.1, 22, t.text);
                        }
                        let dead = match act {
                            Act::Volume => now.muted,
                            Act::Mic => now.mic_off,
                            _ => false,
                        };
                        self.bar(cv, *r, v, dead);
                        let text = format!("{:.0}%", v * 100.0);
                        let x = all.x + all.w - PAD - font.width(&text, 11);
                        cv.text(font, 11, x, r.y + 15, &text, rgb(t.dim));
                    }
                    Act::Clear => {
                        let c = if over { t.accent } else { t.dim };
                        let x = r.x + r.w - font.width("Clear all", 11);
                        cv.text(font, 11, x, r.y + 17, "Clear all", rgb(c));
                    }
                    Act::Note(id) => {
                        if let Some(n) = notes.iter().find(|n| n.id == *id) {
                            self.tile(cv, *r, false, over);
                            self.note(cv, font, bold, *r, n);
                        }
                    }
                    _ => {}
                }
            }
            let shown = notes.len().min(NOTES) as i32;
            let y = all.y + all.h - 6 - shown.max(1) * NOTE_H;
            let x = all.x + PAD;
            cv.text(bold, 12, x, y - 14, "Notifications", rgb(t.text));
            if notes.is_empty() {
                cv.text(font, 11, x, y + 18, "Nothing new", rgb(t.dim));
            }
        }
        for (r, n) in self.banners() {
            plate(cv, t, r);
            self.note(cv, font, bold, r, &n);
        }
        if self.texts {
            let (all, parts) = self.text_parts();
            plate(cv, t, all);
            let (x, y) = (all.x + 16, all.y + 28);
            cv.text(bold, 13, x, y, "Copied before", rgb(t.text));
            let texts = self.held.lock().unwrap().texts.clone();
            if texts.is_empty() {
                let y = all.y + 66;
                cv.text(font, 12, x, y, "Nothing was copied yet", rgb(t.dim));
            }
            for (r, act) in parts {
                let Act::Text(i) = act else { continue };
                let ink = self.tile(cv, r, false, self.hover == Hover::Quick(act));
                let line: String = texts[i].split_whitespace().collect::<Vec<_>>().join(" ");
                let line: String = line.chars().take(120).collect();
                words(cv, font, 12, r.x + 10, r.y + 21, &line, r.w - 20, ink);
            }
        }
        if let Some((_, a)) = self.level {
            let now = self.knobs.now();
            let r = Rect::new((self.w - 280) / 2, self.h - PANEL - 90, 280, 56);
            plate(cv, t, r);
            let mic = matches!(a, Act::Mic | Act::MicMute);
            let off = match a {
                Act::Light => false,
                _ if mic => now.mic_off,
                _ => now.muted,
            };
            let (icon, v) = match a {
                _ if mic && off => (Icon::MicOff, now.mic),
                _ if mic => (Icon::Mic, now.mic),
                Act::Light => (Icon::Sun, now.light),
                _ if off => (Icon::Muted, now.volume),
                _ => (Icon::Sound, now.volume),
            };
            icons::draw(cv, t.pixel, icon, r.x + 30, r.y + r.h / 2, 24, t.text);
            let b = Rect::new(r.x + 60, r.y + 17, r.w - 82, 22);
            self.bar(cv, b, v.unwrap_or(0.0), off);
        }
        if let Some(c) = &self.choices {
            plate(cv, t, self.choice_rect());
            for (i, (icon, name, _)) in c.items.iter().enumerate() {
                let r = self.choice_item(i);
                if self.hover == Hover::Choice(i) {
                    if t.pixel {
                        bevel(cv, r, t.select, false);
                    } else {
                        cv.round_rect(r, 6, rgba(t.accent, 70));
                    }
                }
                let cy = r.y + r.h / 2;
                icons::draw(cv, t.pixel, *icon, r.x + 18, cy, 16, t.text);
                let base = cy + if t.pixel { 6 } else { 4 };
                words(cv, font, 12, r.x + 36, base, name, r.w - 42, t.text);
            }
        }
        if let Some(from) = self.cutting {
            let (x, y) = (self.px as i32, self.py as i32);
            let dark = rgba(0, 110);
            let cut = from.map(|f| between(f, (x, y)));
            let c = cut.unwrap_or(Rect::new(0, 0, 0, 0));
            cv.fill(Rect::new(0, 0, self.w, c.y), dark);
            cv.fill(Rect::new(0, c.y, c.x, c.h), dark);
            let right = c.x + c.w;
            cv.fill(Rect::new(right, c.y, self.w - right, c.h), dark);
            let below = c.y + c.h;
            cv.fill(Rect::new(0, below, self.w, self.h - below), dark);
            match cut {
                Some(c) => outline(cv, c.grow(2), 2, rgb(t.accent)),
                None => {
                    let s = "Drag over what the picture is to show. Escape: none.";
                    let w = font.width(s, 13);
                    cv.text(font, 13, (self.w - w) / 2, self.h / 2, s, rgb(0xff_ff_ff));
                }
            }
        }
    }

    /// A notification's words in `r`.
    fn note(&self, cv: &mut Canvas, font: &mut Font, bold: &mut Font, r: Rect, n: &Note) {
        let t = self.theme;
        let app = of_note(&self.apps, n);
        let (icon, name) = match app {
            Some(a) if n.icon.is_empty() => (a.icon.as_str(), a.name.as_str()),
            Some(a) => (n.icon.as_str(), a.name.as_str()),
            None => (n.icon.as_str(), n.app.as_str()),
        };
        self.draw_icon(cv, bold, (r.x + 28, r.y + r.h / 2), 32, icon, name);
        let (x, w) = (r.x + 54, r.w - 64);
        let time = format!("{:02}:{:02}", n.at.0, n.at.1);
        let tw = font.width(&time, 10);
        let mid = r.y + r.h / 2;
        cv.text(font, 10, r.x + r.w - 10 - tw, mid - 8, &time, rgb(t.dim));
        let room = w - tw - 8;
        cv.text_fit(bold, 12, x, mid - 6, &n.title, room, rgb(t.text));
        let text = if n.text.is_empty() { name } else { &n.text };
        cv.text_fit(font, 11, x, mid + 13, text, w, rgb(t.dim));
    }

    /// Puts a part of the screen in a file and on the clipboard.
    fn cut(&mut self, a: (i32, i32), b: (i32, i32)) {
        let r = between(a, b);
        if r.w < 4 || r.h < 4 {
            return;
        }
        // Without the shade that was over it.
        self.hover = Hover::Nothing;
        self.dirty = true;
        self.compose();
        self.save_picture(r);
        self.dirty = true;
    }

    /// Writes a part of the frame to the user's Pictures.
    pub(crate) fn save_picture(&mut self, r: Rect) {
        let screen = Rect::new(0, 0, self.w, self.h);
        let Some(r) = r.intersect(&screen) else {
            return;
        };
        let mut px = Vec::with_capacity((r.w * r.h) as usize);
        for y in r.y..r.y + r.h {
            let at = (y * self.w + r.x) as usize;
            px.extend_from_slice(&self.frame[at..at + r.w as usize]);
        }
        let png = crate::png::encode(r.w as u32, r.h as u32, &px);
        let dir = crate::ui::home().join("Pictures");
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut file = dir.join(format!("Screenshot-{secs}.png"));
        let mut n = 2;
        while file.exists() {
            file = dir.join(format!("Screenshot-{secs}-{n}.png"));
            n += 1;
        }
        let name = file.display().to_string();
        match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &png)) {
            Ok(()) => {
                println!("segdesk: {name}");
                self.hold_picture(png);
                let what = "Screenshot saved and copied";
                self.notes.say("Image Viewer", what, &name);
            }
            Err(e) => {
                eprintln!("segdesk: {name}: {e}");
                let what = "The screenshot was not saved";
                self.notes.say("SegOS", what, &e.to_string());
            }
        }
        self.dirty = true;
    }

    /// Whether only the wallpaper is there.
    fn nothing_at(&self, x: i32, y: i32) -> bool {
        self.window_at(x, y).is_none() && self.ptr_focus.is_none()
    }
}

/// The program a notification is from.
fn of_note<'a>(apps: &'a [App], n: &Note) -> Option<&'a App> {
    let name = n.app.to_lowercase();
    let by_name = apps.iter().find(|a| a.name.to_lowercase() == name);
    by_name.or_else(|| crate::apps::of_window(apps, &n.app).map(|i| &apps[i]))
}

fn between(a: (i32, i32), b: (i32, i32)) -> Rect {
    let (x, y) = (a.0.min(b.0), a.1.min(b.1));
    Rect::new(x, y, (a.0 - b.0).abs(), (a.1 - b.1).abs())
}
