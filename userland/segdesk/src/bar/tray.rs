//! The small pictures of programs that run without a window (Steam,
//! Discord), by KDE's protocol for them: StatusNotifierItem, and their menus
//! by com.canonical.dbusmenu. And the keyboard's layout, which KWin tells on
//! the same bus.

use crate::bus::{self, Any, Body, Bus, Call, Head, Reader};
use crate::image::{Image, scale};
use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const KEYS: (&str, &str, &str) = ("org.kde.keyboard", "/Layouts", "org.kde.KeyboardLayouts");
/// Pictures are this large.
pub const SIZE: i32 = 22;

/// One program's.
#[derive(Clone, Default)]
pub struct Item {
    /// Who on the bus, and which of theirs.
    pub service: String,
    pub path: String,
    pub title: String,
    /// The picture's name, or itself.
    pub icon: String,
    /// (And the same for enlarged screens.)
    pub picture: Option<[Arc<Image>; 2]>,
    pub menu: String,
    /// A click opens the menu, too.
    pub only_menu: bool,
    pub hidden: bool,
}

/// A line of a menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub id: i32,
    pub label: String,
    pub on: bool,
    pub ticked: bool,
    pub rule: bool,
    pub more: Vec<Line>,
}

/// What an answer that is waited for is about.
enum Asked {
    Item(String, String),
    Menu(String),
    Layouts,
    Layout,
}

#[derive(Default)]
struct Inside {
    items: Vec<Item>,
    /// The menu that was asked for last, once it is there.
    menu: Option<(String, Vec<Line>)>,
    layouts: Vec<String>,
    layout: usize,
    asked: HashMap<u32, Asked>,
    serial: u32,
    out: Option<UnixStream>,
}

#[derive(Clone, Default)]
pub struct Tray(Arc<Mutex<Inside>>);

impl Tray {
    /// Starts to listen; `wake` is called when something has changed.
    pub fn watch(&self, socket: String, wake: impl Fn() + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = me.serve(&socket, &wake) {
                eprintln!("segbar: the tray: {e}");
            }
        });
    }

    pub fn items(&self) -> Vec<Item> {
        let i = self.0.lock().unwrap();
        i.items.iter().filter(|i| !i.hidden).cloned().collect()
    }

    /// The menu of `item`, if it has come.
    pub fn menu(&self, item: &Item) -> Option<Vec<Line>> {
        let i = self.0.lock().unwrap();
        let (of, lines) = i.menu.as_ref()?;
        (*of == item.service).then(|| lines.clone())
    }

    /// The layout in use, if there are several.
    pub fn layout(&self) -> Option<String> {
        let i = self.0.lock().unwrap();
        if i.layouts.len() < 2 {
            return None;
        }
        i.layouts.get(i.layout).cloned()
    }

    pub fn next_layout(&self) {
        let (to, path, interface) = KEYS;
        self.call(
            to,
            path,
            interface,
            "switchToNextLayout",
            "",
            &Body::default(),
            None,
        );
    }

    /// The item was clicked, at this place of the screen; with the right
    /// button (`other`) for a menu that the program shows itself.
    pub fn click(&self, item: &Item, x: i32, y: i32, other: bool) {
        let what = if other { "ContextMenu" } else { "Activate" };
        let mut b = Body::default();
        b.u32(x as u32);
        b.u32(y as u32);
        self.call(&item.service, &item.path, ITEM, what, "ii", &b, None);
    }

    pub fn ask_menu(&self, item: &Item) {
        self.0.lock().unwrap().menu = None;
        let mut b = Body::default();
        b.u32(0);
        // (Some programs only then put it together.)
        self.call(
            &item.service,
            &item.menu,
            MENU,
            "AboutToShow",
            "i",
            &b,
            None,
        );
        let mut b = Body::default();
        b.u32(0);
        b.u32(-1i32 as u32);
        b.u32(0);
        let what = Asked::Menu(item.service.clone());
        self.call(
            &item.service,
            &item.menu,
            MENU,
            "GetLayout",
            "iias",
            &b,
            Some(what),
        );
    }

    pub fn choose(&self, item: &Item, line: i32) {
        let mut b = Body::default();
        b.u32(line as u32);
        b.text("clicked");
        b.signature("s");
        b.text("");
        b.u32(0);
        self.call(&item.service, &item.menu, MENU, "Event", "isvu", &b, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn call(
        &self,
        to: &str,
        path: &str,
        interface: &str,
        name: &str,
        signature: &str,
        body: &Body,
        answer: Option<Asked>,
    ) {
        let c = Call {
            to,
            path,
            interface,
            name,
            signature,
        };
        let mut i = self.0.lock().unwrap();
        i.serial += 1;
        let n = i.serial;
        if let Some(a) = answer {
            i.asked.insert(n, a);
        }
        i.write(&bus::message(n, &c, body));
    }

    fn reply(&self, h: &Head, signature: &str, body: &Body) {
        let c = Call {
            to: &h.sender,
            path: "",
            interface: "",
            name: "",
            signature,
        };
        let mut i = self.0.lock().unwrap();
        i.serial += 1;
        let m = bus::any(bus::RETURN, i.serial, &c, Some(h.serial), body);
        i.write(&m);
    }

    fn serve(&self, socket: &str, wake: &dyn Fn()) -> io::Result<()> {
        let mut bus = Bus::open(socket)?;
        self.0.lock().unwrap().out = Some(bus.stream.try_clone()?);
        let none = Body::default();
        let on = |name: &str, signature: &str, b: &Body| {
            self.call(
                DBUS,
                "/org/freedesktop/DBus",
                DBUS,
                name,
                signature,
                b,
                None,
            );
        };
        on("Hello", "", &none);
        for rule in [
            format!("type='signal',interface='{ITEM}'"),
            format!("type='signal',interface='{}'", KEYS.2),
            format!("type='signal',sender='{DBUS}',member='NameOwnerChanged',arg2=''"),
        ] {
            let mut b = Body::default();
            b.text(&rule);
            on("AddMatch", "s", &b);
        }
        let mut b = Body::default();
        b.text(WATCHER);
        b.u32(4);
        on("RequestName", "su", &b);
        self.ask_layouts();
        loop {
            bus.until = Instant::now() + Duration::from_secs(3600);
            let m = match bus.next() {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                m => m?,
            };
            let Some((h, body)) = bus::open(&m) else {
                continue;
            };
            let said = Reader::new(body).all(&h.signature).unwrap_or_default();
            let changed = match h.kind {
                bus::CALL => self.asked(&h, &said),
                bus::RETURN | bus::ERROR => self.answered(&h, &said),
                _ => self.told(&h, &said),
            };
            if changed {
                wake();
            }
        }
    }

    fn ask_layouts(&self) {
        let (to, path, i) = KEYS;
        let none = Body::default();
        self.call(
            to,
            path,
            i,
            "getLayoutsList",
            "",
            &none,
            Some(Asked::Layouts),
        );
        self.call(to, path, i, "getLayout", "", &none, Some(Asked::Layout));
    }

    /// Somebody calls the watcher that this is.
    fn asked(&self, h: &Head, said: &[Any]) -> bool {
        let first = said.first().and_then(Any::text).unwrap_or("");
        let mut b = Body::default();
        match h.name.as_str() {
            "RegisterStatusNotifierItem" => {
                let (service, path) = whose(first, &h.sender);
                self.reply(h, "", &b);
                let new = {
                    let mut i = self.0.lock().unwrap();
                    let same = |o: &Item| o.service == service && o.path == path;
                    let new = !i.items.iter().any(same);
                    if new {
                        i.items.push(Item {
                            service: service.clone(),
                            path: path.clone(),
                            // (Not before it is known what it looks like.)
                            hidden: true,
                            ..Item::default()
                        });
                    }
                    new
                };
                if new {
                    b.text(&format!("{service}{path}"));
                    self.signal("StatusNotifierItemRegistered", &b);
                }
                self.look_at(&service, &path);
                false
            }
            "Get" if h.interface == PROPERTIES => {
                match said.get(1).and_then(Any::text) {
                    Some("IsStatusNotifierHostRegistered") => {
                        b.signature("b");
                        b.u32(1);
                    }
                    Some("ProtocolVersion") => {
                        b.signature("i");
                        b.u32(0);
                    }
                    _ => {
                        b.signature("as");
                        self.names(&mut b);
                    }
                }
                self.reply(h, "v", &b);
                false
            }
            "GetAll" if h.interface == PROPERTIES => {
                b.u32(0);
                b.align(8);
                let from = b.0.len();
                b.text("IsStatusNotifierHostRegistered");
                b.signature("b");
                b.u32(1);
                b.align(8);
                b.text("ProtocolVersion");
                b.signature("i");
                b.u32(0);
                b.align(8);
                b.text("RegisteredStatusNotifierItems");
                b.signature("as");
                self.names(&mut b);
                let len = (b.0.len() - from) as u32;
                b.0[..4].copy_from_slice(&len.to_le_bytes());
                self.reply(h, "a{sv}", &b);
                false
            }
            // RegisterStatusNotifierHost, Ping.
            _ => {
                self.reply(h, "", &b);
                false
            }
        }
    }

    /// The items' names, as an array.
    fn names(&self, b: &mut Body) {
        b.u32(0);
        let at = b.0.len();
        for i in &self.0.lock().unwrap().items {
            b.text(&format!("{}{}", i.service, i.path));
        }
        let len = (b.0.len() - at) as u32;
        b.0[at - 4..at].copy_from_slice(&len.to_le_bytes());
    }

    fn signal(&self, name: &str, body: &Body) {
        let c = Call {
            to: "",
            path: WATCHER_PATH,
            interface: WATCHER,
            name,
            signature: "s",
        };
        let mut i = self.0.lock().unwrap();
        i.serial += 1;
        let m = bus::any(bus::SIGNAL, i.serial, &c, None, body);
        i.write(&m);
    }

    fn look_at(&self, service: &str, path: &str) {
        let mut b = Body::default();
        b.text(ITEM);
        let what = Asked::Item(service.into(), path.into());
        self.call(service, path, PROPERTIES, "GetAll", "s", &b, Some(what));
    }

    fn answered(&self, h: &Head, said: &[Any]) -> bool {
        let mut i = self.0.lock().unwrap();
        let Some(what) = i.asked.remove(&h.answers) else {
            return false;
        };
        let good = h.kind == bus::RETURN;
        match what {
            Asked::Item(service, path) => {
                let Some(o) = i
                    .items
                    .iter_mut()
                    .find(|o| o.service == service && o.path == path)
                else {
                    return false;
                };
                if good && let Some(all) = said.first() {
                    fill(o, all);
                }
            }
            Asked::Menu(service) => {
                let lines = said
                    .get(1)
                    .filter(|_| good)
                    .map_or(Vec::new(), |l| line(l).more);
                i.menu = Some((service, lines));
            }
            Asked::Layouts if good => {
                let short = |l: &Any| Some(l.list().first()?.text()?.to_string());
                i.layouts = said
                    .first()
                    .map_or(&[][..], |l| l.list())
                    .iter()
                    .filter_map(short)
                    .collect();
            }
            Asked::Layout if good => {
                i.layout = said.first().and_then(Any::number).unwrap_or(0) as usize;
            }
            _ => return false,
        }
        true
    }

    fn told(&self, h: &Head, said: &[Any]) -> bool {
        match (h.interface.as_str(), h.name.as_str()) {
            (DBUS, "NameOwnerChanged") => {
                let text = |n: usize| said.get(n).and_then(Any::text).unwrap_or("");
                let (name, now) = (text(0), text(2));
                if !now.is_empty() {
                    return false;
                }
                let gone: Vec<Item> = {
                    let mut i = self.0.lock().unwrap();
                    let (gone, stay) = std::mem::take(&mut i.items)
                        .into_iter()
                        .partition(|o| o.service == name);
                    i.items = stay;
                    gone
                };
                for o in &gone {
                    let mut b = Body::default();
                    b.text(&format!("{}{}", o.service, o.path));
                    self.signal("StatusNotifierItemUnregistered", &b);
                }
                !gone.is_empty()
            }
            (i, "layoutChanged") if i == KEYS.2 => {
                let n = said.first().and_then(Any::number).unwrap_or(0);
                self.0.lock().unwrap().layout = n as usize;
                true
            }
            (i, _) if i == KEYS.2 => {
                self.ask_layouts();
                false
            }
            (ITEM, _) => {
                let which: Vec<(String, String)> = {
                    let i = self.0.lock().unwrap();
                    let of = |o: &&Item| o.path == h.path;
                    let all = i.items.iter().filter(of);
                    // (One that gave a name of its own is known by that.)
                    all.map(|o| (o.service.clone(), o.path.clone()))
                        .filter(|(s, _)| *s == h.sender || !s.starts_with(':'))
                        .collect()
                };
                for (s, p) in which {
                    self.look_at(&s, &p);
                }
                false
            }
            _ => false,
        }
    }
}

impl Inside {
    fn write(&mut self, m: &[u8]) {
        if let Some(s) = &mut self.out {
            let _ = s.write_all(m);
        }
    }
}

/// Who registers an item: programs give the name they have on the bus, the
/// item's path, or both.
fn whose(said: &str, sender: &str) -> (String, String) {
    match said.find('/') {
        Some(0) => (sender.into(), said.into()),
        Some(n) => (said[..n].into(), said[n..].into()),
        None => (said.into(), "/StatusNotifierItem".into()),
    }
}

/// What an item says of itself.
fn fill(o: &mut Item, all: &Any) {
    let text = |k: &str| all.get(k).and_then(Any::text).unwrap_or("").to_string();
    o.title = text("Title");
    if o.title.is_empty() {
        o.title = text("Id");
    }
    let calls = text("Status") == "NeedsAttention";
    let of = |k: &str| match calls {
        true => (format!("Attention{k}"), k.to_string()),
        false => (k.to_string(), k.to_string()),
    };
    let (first, usual) = of("IconName");
    o.icon = Some(text(&first))
        .filter(|t| !t.is_empty())
        .unwrap_or(text(&usual));
    let own = text("IconThemePath");
    if !own.is_empty() && !o.icon.starts_with('/') {
        let ends = [".png", ".svg", ""];
        let files = ends.map(|e| format!("{own}/{}{e}", o.icon));
        if let Some(f) = files.iter().find(|f| std::path::Path::new(f).is_file()) {
            o.icon = f.clone();
        }
    }
    let (first, usual) = of("IconPixmap");
    let picture = |k: &str| {
        all.get(k).and_then(|p| {
            let of = |size| pixmap(p, size).map(Arc::new);
            Some([of(SIZE)?, of(2 * SIZE)?])
        })
    };
    o.picture = picture(&first).or_else(|| picture(&usual));
    o.menu = text("Menu");
    if o.menu == "/" || o.menu == "/NO_DBUSMENU" {
        o.menu.clear();
    }
    o.only_menu = all.get("ItemIsMenu").and_then(Any::number) == Some(1);
    o.hidden = text("Status") == "Passive";
}

/// The best of an item's pictures: large enough, but not more.
fn pixmap(all: &Any, size: i32) -> Option<Image> {
    let mut sizes: Vec<(i32, i32, &Vec<u8>)> = all
        .list()
        .iter()
        .filter_map(|p| match p.list() {
            [Any::Number(w), Any::Number(h), Any::Bytes(b)] => {
                let good = (1..=1024).contains(w) && (1..=1024).contains(h);
                let whole = b.len() as i64 >= w * h * 4;
                (good && whole).then_some((*w as i32, *h as i32, b))
            }
            _ => None,
        })
        .collect();
    sizes.sort_by_key(|s| if s.0 >= size { s.0 } else { 10_000 - s.0 });
    let (w, h, b) = *sizes.first()?;
    let px = b
        .as_chunks::<4>()
        .0
        .iter()
        .take((w * h) as usize)
        .map(|p| crate::gfx::rgba(u32::from_be_bytes([0, p[1], p[2], p[3]]), p[0]))
        .collect();
    let most = w.max(h);
    let whole = Image { w, h, px };
    Some(scale(
        &whole,
        (w * size / most).max(1),
        (h * size / most).max(1),
    ))
}

/// A line of a menu with those under it: (ia{sv}av).
fn line(a: &Any) -> Line {
    let l = a.list();
    let none = Any::List(Vec::new());
    let p = l.get(1).unwrap_or(&none);
    let text = |k: &str| p.get(k).and_then(Any::text).unwrap_or("");
    let yes = |k: &str| p.get(k).and_then(Any::number) != Some(0);
    // (An underscore is before the letter that chooses it.)
    let label = text("label")
        .replace("__", "\0")
        .replace('_', "")
        .replace('\0', "_");
    let more = l.get(2).map_or(&[][..], |m| m.list());
    Line {
        id: l.first().and_then(Any::number).unwrap_or(0) as i32,
        label,
        on: yes("enabled"),
        ticked: p.get("toggle-state").and_then(Any::number) == Some(1),
        rule: text("type") == "separator",
        more: more
            .iter()
            .filter(|m| {
                let p = m.list().get(1);
                p.and_then(|p| p.get("visible")).and_then(Any::number) != Some(0)
            })
            .map(line)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Any {
        Any::Text(s.into())
    }
    fn dict(all: &[(&str, Any)]) -> Any {
        Any::List(
            all.iter()
                .map(|(k, v)| Any::List(vec![text(k), v.clone()]))
                .collect(),
        )
    }

    #[test]
    fn who_registers() {
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(whose("/org/a", ":1.7"), s(":1.7", "/org/a"));
        assert_eq!(whose(":1.9", ":1.7"), s(":1.9", "/StatusNotifierItem"));
        assert_eq!(whose(":1.9/x/y", ":1.7"), s(":1.9", "/x/y"));
    }

    #[test]
    fn menus() {
        let one =
            |id, p: &[(&str, Any)]| Any::List(vec![Any::Number(id), dict(p), Any::List(vec![])]);
        let all = Any::List(vec![
            Any::Number(0),
            dict(&[]),
            Any::List(vec![
                one(
                    1,
                    &[
                        ("label", text("_Library")),
                        ("toggle-state", Any::Number(1)),
                    ],
                ),
                one(2, &[("type", text("separator"))]),
                one(3, &[("label", text("No")), ("visible", Any::Number(0))]),
                one(4, &[("label", text("a__b")), ("enabled", Any::Number(0))]),
            ]),
        ]);
        let m = line(&all).more;
        assert_eq!(m.len(), 3);
        assert!(m[0].label == "Library" && m[0].ticked && m[0].on);
        assert!(m[1].rule && m[2].label == "a_b" && !m[2].on);
    }

    #[test]
    fn items() {
        let small = Any::List(vec![
            Any::Number(1),
            Any::Number(1),
            Any::Bytes(vec![255, 9, 8, 7]),
        ]);
        let all = dict(&[
            ("Id", text("steam")),
            ("Status", text("Active")),
            ("IconPixmap", Any::List(vec![small])),
            ("Menu", text("/M")),
        ]);
        let mut o = Item::default();
        fill(&mut o, &all);
        assert!(o.title == "steam" && !o.hidden && o.menu == "/M");
        assert_eq!(o.picture.unwrap()[0].px[0], 0xff09_0807);
    }
}
