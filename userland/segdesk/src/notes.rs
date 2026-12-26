//! What programs want to tell (org.freedesktop.Notifications on the
//! session's bus): shown at the top right for a while, and kept in the
//! quick panel until it is read.

use crate::bus::{self, Any, Body, Bus, Call, Reader, Value};
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// The same for programs in a box of their own (Flatpak), which ask the
/// portal: it passes theirs on to who has this name.
const BOXED: &str = "org.freedesktop.impl.portal.desktop.segos";
const BOXED_PATH: &str = "/org/freedesktop/portal/desktop";
const BOXED_KIND: &str = "org.freedesktop.impl.portal.Notification";
/// The oldest are forgotten.
const MOST: usize = 30;
const SHOWN: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u32,
    pub app: String,
    /// The program's icon, by name.
    pub icon: String,
    pub title: String,
    pub text: String,
    /// Hour and minute.
    pub at: (u64, u64),
    /// A click on it means something to its program.
    pub action: bool,
    /// Until when it is on the screen; None for as long as it stays.
    pub until: Option<Instant>,
    /// It is on the screen, not only in the list.
    pub up: bool,
}

/// A note's program, that one's own name for it, and what a click does.
struct Boxed {
    note: u32,
    app: String,
    name: String,
    action: Option<String>,
}

#[derive(Default)]
struct Inside {
    notes: Vec<Note>,
    last: u32,
    /// Do not show any.
    quiet: bool,
    /// Those that came through the portal.
    boxed: Vec<Boxed>,
    bus: Option<UnixStream>,
    serial: u32,
}

#[derive(Clone, Default)]
pub struct Notes(Arc<Mutex<Inside>>);

/// A program's text without its markup (`<b>`, `&amp;`), on one line.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            _ if tag => {}
            c if c.is_whitespace() => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            c => out.push(c),
        }
    }
    for (a, b) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ] {
        out = out.replace(a, b);
    }
    out.trim().chars().take(400).collect()
}

impl Notes {
    /// Starts to listen; `wake` is called when something is to be drawn.
    pub fn watch(&self, socket: String, wake: impl Fn() + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || {
            // (The bus was started just now.)
            for _ in 0..100 {
                if UnixStream::connect(&socket).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if let Err(e) = me.serve(&socket, &wake) {
                eprintln!("segdesk: notifications: {e}");
            }
        });
    }

    /// All of them, the newest first.
    pub fn all(&self) -> Vec<Note> {
        let mut v = self.0.lock().unwrap().notes.clone();
        v.reverse();
        v
    }

    pub fn quiet(&self) -> bool {
        self.0.lock().unwrap().quiet
    }

    pub fn set_quiet(&self, on: bool) {
        let mut i = self.0.lock().unwrap();
        i.quiet = on;
        if on {
            i.notes.iter_mut().for_each(|n| n.up = false);
        }
    }

    /// Takes those off the screen whose time is over; true if any was.
    pub fn tick(&self) -> bool {
        let now = Instant::now();
        let mut some = false;
        for n in &mut self.0.lock().unwrap().notes {
            if n.up && n.until.is_some_and(|t| t <= now) {
                n.up = false;
                some = true;
            }
        }
        some
    }

    /// One of the desktop's own.
    pub fn say(&self, app: &str, title: &str, text: &str) {
        self.add(
            0,
            Note {
                id: 0,
                app: app.into(),
                icon: String::new(),
                title: title.into(),
                text: text.into(),
                at: (0, 0),
                action: false,
                until: Some(Instant::now() + SHOWN),
                up: true,
            },
        );
    }

    fn add(&self, instead: u32, mut n: Note) -> u32 {
        let (h, m, _) = crate::shell::clock();
        n.at = (h, m);
        let mut i = self.0.lock().unwrap();
        n.up &= !i.quiet;
        if instead != 0
            && let Some(old) = i.notes.iter_mut().find(|o| o.id == instead)
        {
            n.id = instead;
            *old = n;
            return instead;
        }
        i.last = i.last.wrapping_add(1).max(1);
        n.id = i.last;
        i.notes.push(n);
        if i.notes.len() > MOST {
            i.notes.remove(0);
        }
        i.last
    }

    /// Forgets one that was clicked, and tells its program so.
    pub fn click(&self, id: u32) {
        let action = {
            let i = self.0.lock().unwrap();
            i.notes.iter().any(|n| n.id == id && n.action)
        };
        if action {
            let mut b = Body::default();
            b.u32(id);
            b.text("default");
            match self.boxed_click(id) {
                Some(b) => self.send(|n| {
                    let c = Call {
                        to: "",
                        path: BOXED_PATH,
                        interface: BOXED_KIND,
                        name: "ActionInvoked",
                        signature: "sssav",
                    };
                    bus::any(bus::SIGNAL, n, &c, None, &b)
                }),
                None => self.signal("ActionInvoked", "us", &b),
            }
        }
        self.end(id, 2);
    }

    /// What the program in a box is told of a click on `id`.
    fn boxed_click(&self, id: u32) -> Option<Body> {
        let i = self.0.lock().unwrap();
        let x = i.boxed.iter().find(|x| x.note == id)?;
        let mut b = Body::default();
        b.text(&x.app);
        b.text(&x.name);
        b.text(x.action.as_deref().unwrap_or(""));
        b.u32(0);
        Some(b)
    }

    /// The note that a program in a box calls `name`, taken off the list.
    fn unbox(&self, app: &str, name: &str) -> u32 {
        let mut i = self.0.lock().unwrap();
        let at = i.boxed.iter().position(|x| x.app == app && x.name == name);
        at.map_or(0, |at| i.boxed.remove(at).note)
    }

    /// One from the portal: AddNotification's program, name and the rest.
    fn add_boxed(&self, said: &[Any]) -> Option<()> {
        let (app, name, about) = (said.first()?.text()?, said.get(1)?.text()?, said.get(2)?);
        let word = |k: &str| about.get(k).and_then(Any::text);
        let action = word("default-action").map(str::to_string);
        let urgent = word("priority") == Some("urgent");
        let note = Note {
            id: 0,
            app: app.rsplit('.').next()?.into(),
            icon: app.into(),
            title: plain(word("title").unwrap_or("")),
            text: plain(word("body").unwrap_or("")),
            at: (0, 0),
            action: action.is_some(),
            until: (!urgent).then(|| Instant::now() + SHOWN),
            up: true,
        };
        let instead = self.unbox(app, name);
        let there = self.0.lock().unwrap().notes.iter().any(|n| n.id == instead);
        let id = self.add(if there { instead } else { 0 }, note);
        let mut i = self.0.lock().unwrap();
        i.boxed.push(Boxed {
            note: id,
            app: app.into(),
            name: name.into(),
            action,
        });
        if i.boxed.len() > MOST {
            i.boxed.remove(0);
        }
        Some(())
    }

    /// Forgets one that the user does not want.
    pub fn dismiss(&self, id: u32) {
        self.end(id, 2);
    }

    pub fn clear(&self) {
        for n in self.all() {
            self.end(n.id, 2);
        }
    }

    /// Forgets one: 2 the user has, 3 its program has.
    fn end(&self, id: u32, why: u32) {
        let there = {
            let mut i = self.0.lock().unwrap();
            let n = i.notes.len();
            i.notes.retain(|o| o.id != id);
            i.notes.len() != n
        };
        if there {
            let mut b = Body::default();
            b.u32(id);
            b.u32(why);
            self.signal("NotificationClosed", "uu", &b);
        }
    }

    fn signal(&self, name: &str, signature: &str, b: &Body) {
        let c = Call {
            to: "",
            path: PATH,
            interface: NAME,
            name,
            signature,
        };
        self.send(|n| bus::any(bus::SIGNAL, n, &c, None, b));
    }

    fn send(&self, m: impl FnOnce(u32) -> Vec<u8>) {
        let mut i = self.0.lock().unwrap();
        i.serial += 1;
        let m = m(i.serial + 100);
        if let Some(s) = &mut i.bus {
            let _ = s.write_all(&m);
        }
    }

    fn serve(&self, socket: &str, wake: &dyn Fn()) -> io::Result<()> {
        let mut bus = Bus::open(socket)?;
        let call = |name, signature| Call {
            to: "org.freedesktop.DBus",
            path: "/org/freedesktop/DBus",
            interface: "org.freedesktop.DBus",
            name,
            signature,
        };
        let mut b = Body::default();
        b.text(NAME);
        // (Not in a queue behind another one.)
        b.u32(4);
        let hello = bus::message(1, &call("Hello", ""), &Body::default());
        bus.stream.write_all(&hello)?;
        let ask = bus::message(2, &call("RequestName", "su"), &b);
        bus.stream.write_all(&ask)?;
        let mut b = Body::default();
        b.text(BOXED);
        b.u32(4);
        let ask = bus::message(3, &call("RequestName", "su"), &b);
        bus.stream.write_all(&ask)?;
        self.0.lock().unwrap().bus = Some(bus.stream.try_clone()?);
        loop {
            bus.until = Instant::now() + Duration::from_secs(3600);
            let m = match bus.next() {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                m => m?,
            };
            let Some((h, body)) = bus::open(&m) else {
                continue;
            };
            if h.kind == bus::ERROR && h.answers == 2 {
                return Err(bus::other("another program shows them"));
            }
            if h.kind == bus::CALL {
                self.answer(&h, body);
                wake();
            }
        }
    }

    fn answer(&self, h: &bus::Head, body: &[u8]) {
        let mut b = Body::default();
        let mut signature = "";
        let mut kind = bus::RETURN;
        match h.name.as_str() {
            "Notify" => {
                let id = notify(body).map(|(instead, n)| self.add(instead, n));
                b.u32(id.unwrap_or(0));
                signature = "u";
            }
            "AddNotification" => {
                let said = Reader::new(body).all(&h.signature).unwrap_or_default();
                let _ = self.add_boxed(&said);
            }
            "RemoveNotification" => {
                let mut r = Reader::new(body);
                if let (Some(app), Some(name)) = (r.text(), r.text()) {
                    self.end(self.unbox(&app, &name), 3);
                }
            }
            "CloseNotification" => {
                self.end(Reader::new(body).u32().unwrap_or(0), 3);
            }
            "GetCapabilities" => {
                let mut list = Body::default();
                for c in ["body", "actions", "persistence"] {
                    list.text(c);
                }
                b.u32(list.0.len() as u32);
                b.0.extend(list.0);
                signature = "as";
            }
            "GetServerInformation" => {
                for s in ["segdesk", "SegOS", env!("CARGO_PKG_VERSION"), "1.2"] {
                    b.text(s);
                }
                signature = "ssss";
            }
            "Ping" => {}
            _ => {
                kind = bus::ERROR;
                b.text("no such method");
                signature = "s";
            }
        }
        let c = Call {
            to: &h.sender,
            path: "",
            interface: "",
            name: "",
            signature,
        };
        // An error has a name, in a field of its own.
        self.send(|n| match kind {
            bus::ERROR => bus::error(n, &c, h.serial, &b),
            _ => bus::any(kind, n, &c, Some(h.serial), &b),
        });
    }
}

/// What `Notify` was called with: which it is instead of, and it.
fn notify(body: &[u8]) -> Option<(u32, Note)> {
    let mut r = Reader::new(body);
    let app = r.text()?;
    let instead = r.u32()?;
    let mut icon = r.text()?;
    let (title, text) = (plain(&r.text()?), plain(&r.text()?));
    let actions = r.texts()?;
    // The hints: how urgent it is, and whose. (One of a kind that is not
    // read ends them.)
    let mut urgent = false;
    let size = r.u32()?;
    let hints = size as usize;
    r.align(8);
    let all = r.rest(hints);
    let mut h = Reader::new(all);
    while h.more() {
        h.align(8);
        match (h.text(), h.value()) {
            (Some(k), Some(Value::Number(n))) if k == "urgency" => urgent = n == 2,
            (Some(k), Some(Value::Text(s))) if k == "desktop-entry" && icon.is_empty() => {
                icon = s;
            }
            (Some(_), Some(_)) => {}
            _ => break,
        }
    }
    let wait = r.u32().unwrap_or(u32::MAX) as i32;
    let until = match wait {
        0 => None,
        _ if urgent => None,
        w if w > 0 => Some(Duration::from_millis(w.clamp(2000, 30_000) as u64)),
        _ => Some(SHOWN),
    };
    let icon = icon.strip_prefix("file://").unwrap_or(&icon).to_string();
    let n = Note {
        id: 0,
        app,
        icon,
        title,
        text,
        at: (0, 0),
        action: actions.iter().step_by(2).any(|a| a == "default"),
        until: until.map(|d| Instant::now() + d),
        up: true,
    };
    Some((instead, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_goes() {
        assert_eq!(plain("<b>Hi</b>\n a &amp;lt; b"), "Hi a &lt; b");
    }

    #[test]
    fn kept_replaced_and_ended() {
        let n = Notes::default();
        n.say("a", "one", "");
        n.say("a", "two", "");
        let all = n.all();
        assert_eq!((all[0].title.as_str(), all.len()), ("two", 2));
        let again = Note {
            title: "2".into(),
            ..all[0].clone()
        };
        assert_eq!(n.add(all[0].id, again), all[0].id);
        assert_eq!(n.all().len(), 2);
        n.click(all[1].id);
        assert_eq!(n.all().len(), 1);
        n.set_quiet(true);
        n.say("a", "three", "");
        assert!(!n.all()[0].up);
    }

    #[test]
    fn those_of_programs_in_a_box() {
        let t = |s: &str| Any::Text(s.into());
        let pair = |k: &str, v: &str| Any::List(vec![t(k), t(v)]);
        let n = Notes::default();
        let about = |title| {
            Any::List(vec![
                pair("title", title),
                pair("default-action", "app.open"),
            ])
        };
        let say = |title| n.add_boxed(&[t("com.discordapp.Discord"), t("call"), about(title)]);
        assert!(say("One").is_some() && say("Two").is_some());
        let all = n.all();
        assert_eq!((all.len(), all[0].title.as_str()), (1, "Two"));
        assert_eq!(all[0].app, "Discord");
        assert!(n.boxed_click(all[0].id).is_some());
        let id = n.unbox("com.discordapp.Discord", "call");
        assert_eq!(id, all[0].id);
        assert_eq!(n.unbox("com.discordapp.Discord", "call"), 0);
    }
}
