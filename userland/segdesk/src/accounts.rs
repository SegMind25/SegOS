//! The accounts that programs have saved (browsers, Discord, KDE's
//! programs), as the session's keyring has them: any that speaks
//! org.freedesktop.secrets. It opened with the login password.

use crate::bus::{self, Any, Body, Bus, Call, Reader};
use std::io::{self, Write};
use std::time::Instant;

const NAME: &str = "org.freedesktop.secrets";
const SERVICE: &str = "/org/freedesktop/secrets";

pub struct Account {
    path: String,
    pub name: String,
    /// The program's own words for it.
    pub detail: String,
}

struct Keyring {
    bus: Bus,
    serial: u32,
}

impl Keyring {
    fn open() -> io::Result<Keyring> {
        let socket = crate::bar::shot::bus_socket().ok_or(bus::other("no session's bus"))?;
        let mut k = Keyring {
            bus: Bus::open(&socket)?,
            serial: 0,
        };
        let c = Call {
            to: "org.freedesktop.DBus",
            path: "/org/freedesktop/DBus",
            interface: "org.freedesktop.DBus",
            name: "Hello",
            signature: "",
        };
        k.call(&c, &Body::default())?;
        Ok(k)
    }

    fn call(&mut self, c: &Call, body: &Body) -> io::Result<Vec<Any>> {
        self.serial += 1;
        self.bus
            .stream
            .write_all(&bus::message(self.serial, c, body))?;
        self.bus.until = Instant::now() + bus::PATIENCE;
        loop {
            let m = self.bus.next()?;
            let Some((h, body)) = bus::open(&m) else {
                continue;
            };
            if h.answers != self.serial {
                continue;
            }
            let said = Reader::new(body).all(&h.signature).unwrap_or_default();
            if h.kind == bus::ERROR {
                let why = said.first().and_then(Any::text);
                return Err(bus::other(why.unwrap_or("the keyring refuses")));
            }
            return Ok(said);
        }
    }

    /// Calls `name` of the part `of` at `path`.
    fn ask(
        &mut self,
        path: &str,
        of: &str,
        name: &str,
        signature: &str,
        body: &Body,
    ) -> io::Result<Vec<Any>> {
        let c = Call {
            to: NAME,
            path,
            interface: of,
            name,
            signature,
        };
        self.call(&c, body)
    }
}

/// What an item's properties say of it.
fn account(path: &str, about: &Any) -> Account {
    let words: Vec<&str> = about
        .get("Attributes")
        .map_or(&[][..], Any::list)
        .iter()
        .filter(|p| {
            !matches!(
                p.list().first().and_then(Any::text),
                Some("xdg:schema" | "type")
            )
        })
        .filter_map(|p| p.list().get(1)?.text())
        .filter(|w| !w.is_empty())
        .collect();
    let label = about.get("Label").and_then(Any::text).unwrap_or("");
    Account {
        path: path.into(),
        name: if label.is_empty() { "Unnamed" } else { label }.into(),
        detail: words.join(" \u{b7} "),
    }
}

/// All that are saved, by name, and how many more are locked.
pub fn all() -> io::Result<(Vec<Account>, usize)> {
    let mut k = Keyring::open()?;
    let mut none = Body::default();
    none.u32(0);
    none.align(8);
    let of = "org.freedesktop.Secret.Service";
    let found = k.ask(SERVICE, of, "SearchItems", "a{ss}", &none)?;
    let paths = |i: usize| found.get(i).map_or(&[][..], Any::list);
    let mut out = Vec::new();
    for path in paths(0).iter().filter_map(Any::text) {
        let mut b = Body::default();
        b.text("org.freedesktop.Secret.Item");
        let of = "org.freedesktop.DBus.Properties";
        // (One may go while they are read.)
        if let Ok(said) = k.ask(path, of, "GetAll", "s", &b)
            && let Some(about) = said.first()
        {
            out.push(account(path, about));
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok((out, paths(1).len()))
}

/// The password that is saved there.
pub fn secret(a: &Account) -> io::Result<String> {
    let mut k = Keyring::open()?;
    let mut b = Body::default();
    b.text("plain");
    b.signature("s");
    b.text("");
    let of = "org.freedesktop.Secret.Service";
    let said = k.ask(SERVICE, of, "OpenSession", "sv", &b)?;
    let session = said.get(1).and_then(Any::text).unwrap_or("/").to_string();
    let mut b = Body::default();
    b.text(&session);
    let of = "org.freedesktop.Secret.Item";
    let said = k.ask(&a.path, of, "GetSecret", "o", &b)?;
    // Its session, nothing, the secret and its kind.
    match said.first().and_then(|s| s.list().get(2)) {
        Some(Any::Bytes(b)) => Ok(match std::str::from_utf8(b) {
            Ok(s) if !s.contains(char::is_control) => s.into(),
            _ => format!("({} bytes that are no text)", b.len()),
        }),
        _ => Err(bus::other("the keyring has no password there")),
    }
}

pub fn forget(a: &Account) -> io::Result<()> {
    let of = "org.freedesktop.Secret.Item";
    Keyring::open()?
        .ask(&a.path, of, "Delete", "", &Body::default())
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_account_is_called() {
        let t = |s: &str| Any::Text(s.into());
        let pair = |k: &str, v: Any| Any::List(vec![t(k), v]);
        let words = Any::List(vec![
            pair("xdg:schema", t("org.qt.keychain")),
            pair("application", t("brave")),
            pair("user", t("")),
        ]);
        let about = Any::List(vec![
            pair("Label", t("Brave Safe Storage")),
            pair("Attributes", words),
        ]);
        let a = account("/x", &about);
        assert_eq!(a.name, "Brave Safe Storage");
        assert_eq!(a.detail, "brave");
        assert_eq!(account("/x", &Any::List(vec![])).name, "Unnamed");
    }
}
