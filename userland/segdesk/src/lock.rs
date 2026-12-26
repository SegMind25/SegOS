//! The screen that asks for a password: the login screen an installed
//! system starts with, and what covers a session after Super+L.

use crate::font::Font;
use crate::gfx::{Canvas, Rect, rgb, rgba};
use crate::look::{bevel, icon, mark, outline};
use crate::sessions::{self, Session};
use crate::theme::{P_INK, P_WHITE, Theme};
use segauth::{Secret, User};
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

const CARD_W: i32 = 400;
const ROW_H: i32 = 52;
/// People shown at once; the arrow keys move the list.
const ROWS: usize = 5;
const HELPER: &str = "/usr/bin/segauth";
const WRONG: &str = "That is not the password.";

/// What was chosen on the login screen.
pub enum Choice {
    /// Who, their password, and the desktop, if one was chosen here.
    Login(User, Option<String>, String),
    PowerOff,
    Restart,
}

pub enum Step {
    Idle,
    /// Look again soon.
    Waiting,
    /// As Waiting, with something new to draw.
    Changed,
    /// The right password: the session goes on.
    Open,
    /// See `choice`.
    Chosen,
}

#[derive(Clone, Copy)]
enum Hit {
    User(usize),
    Enter,
    PowerOff,
    Restart,
    Sleep,
    Desktop,
}

pub struct Lock {
    /// The login screen rather than a locked session.
    pub greeter: bool,
    pub choice: Option<Choice>,
    /// "Sleep" was clicked.
    pub sleep: bool,
    users: Vec<User>,
    sel: usize,
    typed: String,
    message: &'static str,
    /// No typing before this, after a wrong password.
    until: Option<Instant>,
    /// The program checking the password (a user cannot read the hashes).
    check: Option<Child>,
    hits: Vec<(Rect, Hit)>,
    /// The desktops there are, and which was clicked here.
    desktops: Vec<Session>,
    desktop: Option<usize>,
}

impl Lock {
    fn new(greeter: bool, users: Vec<User>) -> Lock {
        Lock {
            greeter,
            choice: None,
            sleep: false,
            users,
            sel: 0,
            typed: String::new(),
            message: "",
            until: None,
            check: None,
            hits: Vec::new(),
            desktops: Vec::new(),
            desktop: None,
        }
    }

    /// The login screen, with everybody who has an account; `last`, who
    /// was here before, is chosen.
    pub fn greeter(last: Option<&str>) -> Lock {
        let mut users = segauth::people("");
        if users.is_empty() {
            users.extend(segauth::by_uid("", 0));
        }
        let mut l = Lock::new(true, users);
        l.desktops = sessions::all();
        l.sel = l
            .users
            .iter()
            .position(|u| Some(u.name.as_str()) == last)
            .unwrap_or(0);
        l
    }

    /// Locks this session, if its user has a password to open it with.
    pub fn session() -> Option<Lock> {
        let u = segauth::by_uid("", segauth::caller())?;
        // Root sees its own; for others the helper answers, and an
        // account it cannot check must not be locked for good.
        if u.uid == 0 {
            if !matches!(segauth::secret("", &u.name), Secret::Hash(_)) {
                return None;
            }
        } else if !std::path::Path::new(HELPER).exists() {
            return None;
        }
        Some(Lock::new(false, vec![u]))
    }

    fn busy(&self) -> bool {
        self.until.is_some() || self.check.is_some()
    }

    fn select(&mut self, i: usize) {
        if i != self.sel {
            self.sel = i;
            self.typed.clear();
            self.message = "";
            self.desktop = None;
        }
    }

    /// The desktop that who is chosen gets.
    fn desktop_now(&self) -> usize {
        let theirs = || {
            let u = self.users.get(self.sel)?;
            let id = sessions::chosen(&u.home);
            self.desktops.iter().position(|d| d.id == id)
        };
        self.desktop.or_else(theirs).unwrap_or(0)
    }

    /// Says something under the password.
    pub fn say(&mut self, message: &'static str) {
        self.message = message;
    }

    pub fn key(&mut self, code: u16, mods: u32) {
        use crate::input::key;
        if self.busy() {
            return;
        }
        let n = self.users.len();
        match code {
            key::ENTER | 96 => self.enter(),
            key::ESC => self.typed.clear(),
            key::BACKSPACE => {
                self.typed.pop();
            }
            key::UP if n > 1 => self.select((self.sel + n - 1) % n),
            key::DOWN | key::TAB if n > 1 => self.select((self.sel + 1) % n),
            _ => {
                if let Some(c) = crate::segterm::key_char(code as u32, mods)
                    && self.typed.len() < 256
                {
                    self.typed.push(c);
                    self.message = "";
                }
            }
        }
    }

    pub fn click(&mut self, x: i32, y: i32) {
        let hit = self
            .hits
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|h| h.1);
        match hit {
            Some(Hit::PowerOff) => self.choice = Some(Choice::PowerOff),
            Some(Hit::Restart) => self.choice = Some(Choice::Restart),
            Some(Hit::Sleep) => self.sleep = true,
            Some(Hit::Desktop) if !self.busy() => {
                self.desktop = Some((self.desktop_now() + 1) % self.desktops.len().max(1));
            }
            Some(Hit::User(i)) if !self.busy() => self.select(i),
            Some(Hit::Enter) if !self.busy() => self.enter(),
            _ => {}
        }
    }

    fn enter(&mut self) {
        let Some(u) = self.users.get(self.sel) else {
            return;
        };
        let typed = std::mem::take(&mut self.typed);
        if self.greeter {
            if segauth::check("", &u.name, &typed) {
                self.message = "";
                self.choice = Some(Choice::Login(
                    u.clone(),
                    self.desktop.map(|i| self.desktops[i].id.clone()),
                    typed,
                ));
            } else {
                self.until = Some(Instant::now() + segauth::DELAY);
            }
            return;
        }
        let started = Command::new(HELPER)
            .arg("check")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match started {
            Ok(mut c) => {
                if let Some(mut i) = c.stdin.take() {
                    let _ = i.write_all(format!("{typed}\n").as_bytes());
                }
                self.check = Some(c);
            }
            Err(_) => self.message = "The password cannot be checked.",
        }
    }

    /// Moves on what is under way.
    pub fn step(&mut self) -> Step {
        if self.choice.is_some() {
            return Step::Chosen;
        }
        if let Some(t) = self.until {
            if Instant::now() < t {
                return Step::Waiting;
            }
            self.until = None;
            self.message = WRONG;
            return Step::Changed;
        }
        let Some(c) = &mut self.check else {
            return Step::Idle;
        };
        match c.try_wait() {
            Ok(None) => Step::Waiting,
            Ok(Some(s)) if s.success() => Step::Open,
            _ => {
                self.check = None;
                self.message = WRONG;
                Step::Changed
            }
        }
    }

    pub fn draw(
        &mut self,
        cv: &mut Canvas,
        t: &Theme,
        font: Option<&mut Font>,
        bold: Option<&mut Font>,
    ) {
        self.hits.clear();
        let (Some(f), Some(b)) = (font, bold) else {
            return;
        };
        let (w, h) = (cv.w, cv.h);
        // The clock, above the card.
        let (hh, mm, date) = crate::shell::clock();
        let n = self.users.len().min(ROWS);
        let list = if n > 1 { n as i32 * ROW_H } else { 0 };
        let card_h = 250 + list;
        let card = Rect::new(
            (w - CARD_W) / 2,
            ((h - card_h) / 2 + 24).max(4),
            CARD_W,
            card_h,
        );
        if card.y > 110 {
            let time = format!("{hh:02}:{mm:02}");
            let tw = b.width(&time, 40);
            let y = card.y - 56;
            cv.text(b, 40, (w - tw) / 2 + 2, y + 2, &time, rgba(0, 140));
            cv.text(b, 40, (w - tw) / 2, y, &time, rgb(0xff_ff_ff));
            let dw = f.width(&date, 15);
            cv.text(f, 15, (w - dw) / 2 + 1, y + 27, &date, rgba(0, 140));
            cv.text(f, 15, (w - dw) / 2, y + 26, &date, rgb(0xff_ff_ff));
        }
        plate(cv, t, card);
        // The mark, and what this is.
        let cx = card.x + CARD_W / 2;
        mark(cv, t, cx, card.y + 38, t.menu);
        let one = self.users.get(self.sel);
        let head = match one {
            Some(u) if n == 1 => shown(u).to_string(),
            _ => "SegOS".into(),
        };
        let tw = b.width(&head, 18).min(CARD_W - 40);
        cv.text_fit(
            b,
            18,
            cx - tw / 2,
            card.y + 84,
            &head,
            CARD_W - 40,
            rgb(t.text),
        );
        let sub = if self.greeter {
            "Type your password to log in"
        } else {
            "Locked: type your password"
        };
        let tw = f.width(sub, 12);
        cv.text(f, 12, cx - tw / 2, card.y + 106, sub, rgb(t.dim));
        let mut y = card.y + 122;
        if n > 1 {
            let first = self.sel.saturating_sub(ROWS - 1);
            for i in first..(first + n).min(self.users.len()) {
                let u = &self.users[i];
                let r = Rect::new(card.x + 24, y, CARD_W - 48, ROW_H - 6);
                if i == self.sel {
                    if t.pixel {
                        bevel(cv, r, t.select, false);
                    } else {
                        cv.round_rect(r, 8, rgba(t.accent, 90));
                    }
                }
                icon(cv, t, b, r.x + 24, r.y + r.h / 2, 28, shown(u));
                cv.text_fit(b, 14, r.x + 50, r.y + 20, shown(u), r.w - 60, rgb(t.text));
                cv.text_fit(f, 11, r.x + 50, r.y + 37, &u.name, r.w - 60, rgb(t.dim));
                self.hits.push((r, Hit::User(i)));
                y += ROW_H;
            }
        }
        // The password: dots, the last ones when there are many.
        let r = Rect::new(card.x + 24, y + 6, CARD_W - 48 - 90, 38);
        if t.pixel {
            outline(cv, r.grow(2), 2, rgb(P_INK));
            cv.fill(r, rgb(P_WHITE));
        } else {
            cv.round_rect(r.grow(1), 6, rgb(t.accent));
            cv.round_rect(r, 6, rgb(0xff_ff_ff));
        }
        let dots = (self.typed.chars().count() as i32).min((r.w - 24) / 14);
        for i in 0..dots {
            let x = r.x + 12 + i * 14;
            if t.pixel {
                cv.fill(Rect::new(x, r.y + 15, 8, 8), rgb(P_INK));
            } else {
                cv.circle(x as f32 + 4.0, r.y as f32 + 19.0, 4.0, rgb(0x23_26_29));
            }
        }
        if !self.busy() {
            let x = r.x + 12 + dots * 14;
            cv.fill(Rect::new(x, r.y + 9, 2, 20), rgb(t.accent));
        }
        let go = Rect::new(r.x + r.w + 12, r.y, 78, r.h);
        let label = if self.greeter { "Log in" } else { "Unlock" };
        button(cv, t, b, go, label, t.accent);
        self.hits.push((go, Hit::Enter));
        let note = if self.busy() {
            "Checking…"
        } else {
            self.message
        };
        let tw = f.width(note, 13);
        let red = if self.busy() { t.dim } else { t.close };
        cv.text(f, 13, cx - tw / 2, r.y + 66, note, rgb(red));
        // The machine itself.
        if self.greeter {
            let off = Rect::new(w - 136, h - 54, 120, 38);
            let again = Rect::new(w - 268, h - 54, 120, 38);
            button(cv, t, b, off, "Shut down", t.panel);
            button(cv, t, b, again, "Restart", t.panel);
            self.hits.push((off, Hit::PowerOff));
            self.hits.push((again, Hit::Restart));
            let sleep = Rect::new(w - 400, h - 54, 120, 38);
            button(cv, t, b, sleep, "Sleep", t.panel);
            self.hits.push((sleep, Hit::Sleep));
            if self.desktops.len() > 1 {
                let name = &self.desktops[self.desktop_now()].name;
                let label = format!("Desktop: {name}");
                let r = Rect::new(16, h - 54, b.width(&label, 13) + 36, 38);
                button(cv, t, b, r, &label, t.panel);
                self.hits.push((r, Hit::Desktop));
            }
        }
    }
}

/// The name to show for `u`.
pub fn shown(u: &User) -> &str {
    if u.full_name.is_empty() {
        &u.name
    } else {
        &u.full_name
    }
}

/// The card's background, as the launcher menu's.
pub(crate) fn plate(cv: &mut Canvas, t: &Theme, r: Rect) {
    if t.pixel {
        cv.fill(Rect::new(r.x + 8, r.y + 8, r.w, r.h), rgba(0, 110));
        outline(cv, r.grow(2), 2, rgb(P_INK));
        bevel(cv, r, t.menu, false);
    } else {
        cv.shadow(r, 16, 140);
        cv.round_rect(r, t.radius + 3, rgba(t.menu, 248));
    }
}

fn button(cv: &mut Canvas, t: &Theme, f: &mut Font, r: Rect, label: &str, face: u32) {
    let ink = if face == t.accent {
        t.on_accent()
    } else {
        t.text
    };
    if t.pixel {
        outline(cv, r.grow(2), 2, rgb(P_INK));
        bevel(cv, r, face, false);
    } else {
        cv.round_rect(r, 6, rgb(face));
    }
    let tw = f.width(label, 13);
    let y = r.y + r.h / 2 + if t.pixel { 6 } else { 5 };
    cv.text(f, 13, r.x + (r.w - tw) / 2, y, label, rgb(ink));
}
