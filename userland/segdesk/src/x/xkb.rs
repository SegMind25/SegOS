//! The keyboard: one with 105 keys and the desktop's layout. Told
//! to programs the old way (a table of symbols) and by the XKEYBOARD
//! extension.

use super::*;

/// Key codes are Linux's and 8.
pub const MIN: u8 = 8;
pub const MAX: u8 = 255;

#[derive(Default)]
pub struct Keyboard {
    /// Who wants to know of new keyboards and states, and for which
    /// parts.
    states: Vec<(Cid, u16)>,
    /// And of keys that mean something else.
    maps: Vec<(Cid, u16)>,
}

/// The others: Linux's code and the symbol.
const OTHERS: &[(u8, u32)] = &[
    (1, 0xff1b),
    (14, 0xff08),
    (15, 0xff09),
    (28, 0xff0d),
    (29, 0xffe3),
    (42, 0xffe1),
    (54, 0xffe2),
    (56, 0xffe9),
    (57, 0x20),
    (58, 0xffe5),
    (59, 0xffbe),
    (60, 0xffbf),
    (61, 0xffc0),
    (62, 0xffc1),
    (63, 0xffc2),
    (64, 0xffc3),
    (65, 0xffc4),
    (66, 0xffc5),
    (67, 0xffc6),
    (68, 0xffc7),
    (69, 0xff7f),
    (70, 0xff14),
    (87, 0xffc8),
    (88, 0xffc9),
    (96, 0xff8d),
    (97, 0xffe4),
    (98, 0xffaf),
    (99, 0xff61),
    (100, 0xffea),
    (55, 0xffaa),
    (74, 0xffad),
    (78, 0xffab),
    (102, 0xff50),
    (103, 0xff52),
    (104, 0xff55),
    (105, 0xff51),
    (106, 0xff53),
    (107, 0xff57),
    (108, 0xff54),
    (109, 0xff56),
    (110, 0xff63),
    (111, 0xffff),
    (113, 0x1008_ff12),
    (114, 0x1008_ff11),
    (115, 0x1008_ff13),
    (119, 0xff13),
    (125, 0xffeb),
    (126, 0xffec),
    (127, 0xff67),
    (163, 0x1008_ff17),
    (164, 0x1008_ff14),
    (165, 0x1008_ff16),
    (166, 0x1008_ff15),
];

/// The number pad: without and with NumLock.
const PAD: [(u8, u32, u32); 11] = [
    (71, 0xff95, 0xffb7),
    (72, 0xff97, 0xffb8),
    (73, 0xff9a, 0xffb9),
    (75, 0xff96, 0xffb4),
    (76, 0xff9d, 0xffb5),
    (77, 0xff98, 0xffb6),
    (79, 0xff9c, 0xffb1),
    (80, 0xff99, 0xffb2),
    (81, 0xff9b, 0xffb3),
    (82, 0xff9e, 0xffb0),
    (83, 0xff9f, 0xffae),
];

/// The symbol for a character.
fn symbol(c: char) -> u32 {
    match c as u32 {
        0 => 0,
        c @ (0x20..=0x7e | 0xa0..=0xff) => c,
        c => 0x100_0000 | c,
    }
}

/// A key code's symbols: plain, with Shift, with AltGr.
pub fn symbols(code: u8) -> (u32, u32, u32) {
    let Some(k) = code.checked_sub(8) else {
        return (0, 0, 0);
    };
    let [a, b, c] = crate::layout::now().row(k as u32);
    if a != '\0' {
        return (symbol(a), symbol(b), symbol(c));
    }
    if let Some((_, a, b)) = PAD.iter().find(|p| p.0 == k) {
        return (*a, *b, 0);
    }
    match (k, OTHERS.iter().find(|p| p.0 == k)) {
        (15, _) => (0xff09, 0xfe20, 0),
        // The right Alt key chooses the third.
        (100, _) if crate::layout::now().alt_gr() => (0xfe03, 0, 0),
        (_, Some((_, s))) => (*s, 0, 0),
        _ => (0, 0, 0),
    }
}

/// The eight modifiers' keys.
const MODS: [&[u8]; 8] = [
    &[42, 54],
    &[58],
    &[29, 97],
    &[56],
    &[69],
    &[],
    &[125, 126],
    &[100],
];

/// The modifier bit of a key code.
pub fn modifier(code: u8) -> u16 {
    if code == 108 && !crate::layout::now().alt_gr() {
        return 8;
    }
    let i = MODS.iter().position(|m| m.contains(&code.wrapping_sub(8)));
    i.map_or(0, |i| 1 << i)
}

/// Types of keys, by how the modifiers choose a level.
fn kind(code: u8) -> u8 {
    let (a, b, c) = symbols(code);
    let letter = |a| matches!(a, 0x61..=0x7a | 0xe0..=0xfe if a != 0xf7);
    if b == 0 {
        0
    } else if c != 0 {
        4 + letter(a) as u8
    } else if letter(a) {
        2
    } else if PAD.iter().any(|p| p.0 + 8 == code) {
        3
    } else {
        1
    }
}

const TYPES: [&str; 6] = [
    "ONE_LEVEL",
    "TWO_LEVEL",
    "ALPHABETIC",
    "KEYPAD",
    "THREE_LEVEL",
    "THREE_LEVEL_ALPHABETIC",
];
/// Each type's modifiers, how many levels it has, and the masks that give
/// one other than the first.
type Level = (u8, u8, &'static [(u8, u8)]);
const LEVELS: [Level; 6] = [
    (0, 1, &[]),
    (1, 2, &[(1, 1)]),
    (3, 2, &[(1, 1), (2, 1)]),
    (0x11, 2, &[(1, 1), (0x10, 1)]),
    (0x81, 3, &[(1, 1), (0x80, 2), (0x81, 2)]),
    (
        0x83,
        3,
        &[(1, 1), (2, 1), (0x80, 2), (0x81, 2), (0x82, 2), (0x83, 2)],
    ),
];
/// The virtual modifiers: NumLock, Alt, Meta and Super.
const VIRTUAL: [(&str, u8); 5] = [
    ("NumLock", 0x10),
    ("Alt", 8),
    ("Meta", 8),
    ("Super", 0x40),
    ("LevelThree", 0x80),
];
const VIRTUALS: u16 = (1 << VIRTUAL.len()) - 1;

/// Four letters for each key, as X.Org's "evdev" rules name them.
fn key_name(code: u8) -> [u8; 4] {
    const NAMES: &[(u8, &str)] = &[
        (1, "ESC"),
        (14, "BKSP"),
        (15, "TAB"),
        (28, "RTRN"),
        (29, "LCTL"),
        (41, "TLDE"),
        (42, "LFSH"),
        (43, "BKSL"),
        (54, "RTSH"),
        (55, "KPMU"),
        (56, "LALT"),
        (57, "SPCE"),
        (58, "CAPS"),
        (69, "NMLK"),
        (70, "SCLK"),
        (71, "KP7"),
        (72, "KP8"),
        (73, "KP9"),
        (74, "KPSU"),
        (75, "KP4"),
        (76, "KP5"),
        (77, "KP6"),
        (78, "KPAD"),
        (79, "KP1"),
        (80, "KP2"),
        (81, "KP3"),
        (82, "KP0"),
        (83, "KPDL"),
        (86, "LSGT"),
        (87, "FK11"),
        (88, "FK12"),
        (96, "KPEN"),
        (97, "RCTL"),
        (98, "KPDV"),
        (99, "PRSC"),
        (100, "RALT"),
        (102, "HOME"),
        (103, "UP"),
        (104, "PGUP"),
        (105, "LEFT"),
        (106, "RGHT"),
        (107, "END"),
        (108, "DOWN"),
        (109, "PGDN"),
        (110, "INS"),
        (111, "DELE"),
        (113, "MUTE"),
        (114, "VOL-"),
        (115, "VOL+"),
        (119, "PAUS"),
        (125, "LWIN"),
        (126, "RWIN"),
        (127, "COMP"),
    ];
    let k = code.wrapping_sub(8);
    let row = |first: u8, letter: char| format!("A{letter}{:02}", k - first + 1);
    let name = match k {
        2..=13 => row(2, 'E'),
        16..=27 => row(16, 'D'),
        30..=40 => row(30, 'C'),
        44..=53 => row(44, 'B'),
        59..=68 => format!("FK{:02}", k - 58),
        _ => match NAMES.iter().find(|n| n.0 == k) {
            Some(n) => n.1.into(),
            None => format!("I{code:03}"),
        },
    };
    let mut out = [0; 4];
    for (o, b) in out.iter_mut().zip(name.bytes()) {
        *o = b;
    }
    out
}

impl Keyboard {
    pub fn forget(&mut self, c: Cid) {
        self.states.retain(|s| s.0 != c);
        self.maps.retain(|s| s.0 != c);
    }
}

impl Server {
    /// The core protocol's table: how many symbols a key has, and they.
    pub fn key_table(&self, first: u8, n: u8) -> (u8, Vec<u32>) {
        let v = (0..n).flat_map(|i| {
            let (a, b, c) = symbols(first.saturating_add(i));
            [a, b, a, b, c, 0]
        });
        (6, v.collect())
    }

    /// Tells every program that keys mean something else now.
    pub fn tell_new_keys(&mut self) {
        let clients: Vec<Cid> = self.clients.keys().copied().collect();
        for c in clients {
            // MappingNotify: the modifiers' and the keys' symbols.
            for what in [0, 1] {
                let mut o = Out::default();
                o.u8(34).u8(0).u16(0).u8(what).u8(MIN).u8(MAX - MIN + 1);
                o.0.resize(32, 0);
                self.send(c, o.0);
            }
        }
        for (c, parts) in self.keys.maps.clone() {
            if parts == 0 {
                continue;
            }
            // XkbMapNotify: types, symbols and modifiers.
            let mut o = Out::default();
            o.u8(ext::XKB_EVENT)
                .u8(1)
                .u16(0)
                .u32(self.now())
                .u8(3)
                .u8(0);
            o.u16(7).u8(MIN).u8(MAX);
            o.u8(0).u8(TYPES.len() as u8);
            o.u8(MIN).u8(MAX - MIN + 1);
            o.0.resize(32, 0);
            self.send(c, o.0);
        }
    }

    pub fn modifier_table(&self) -> (u8, Vec<u8>) {
        let v = MODS
            .iter()
            .flat_map(|m| [0, 1].map(|i| m.get(i).map_or(0, |k| k + 8)));
        (2, v.collect())
    }

    /// Tells of new modifiers, for `parts` that changed.
    pub fn tell_xkb_state(&mut self, code: u8, press: bool) {
        for (c, parts) in self.keys.states.clone() {
            if parts & 0x1ff == 0 {
                continue;
            }
            let (base, locked) = (self.input.mods as u8, self.input.locked as u8);
            let mut o = Out::default();
            o.u8(ext::XKB_EVENT).u8(2).u16(0).u32(self.now()).u8(3);
            o.u8(base | locked).u8(base).u8(0).u8(locked);
            o.u8(0).i16(0).i16(0).u8(0).u8(base | locked);
            o.u8(base | locked).u8(base | locked).u8(base | locked);
            o.u8(base | locked).u16((self.input.buttons >> 8) << 8);
            o.u16(0x1ff).u8(code).u8(if press { 2 } else { 3 });
            o.zero(2);
            o.0.resize(32, 0);
            self.send(c, o.0);
        }
    }

    pub fn xkb(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            // UseExtension
            0 => {
                o.u16(1).u16(0);
                self.reply(c, 1, o);
            }
            // SelectEvents: new states and new maps are told.
            1 => {
                let (_dev, which, clear, all) = (r.u16(), r.u16(), r.u16(), r.u16());
                let (map, values) = (r.u16(), r.u16());
                if which & 2 != 0 {
                    self.keys.maps.retain(|s| s.0 != c);
                    if clear & 2 == 0 {
                        let parts = if all & 2 != 0 { 0xff } else { map & values };
                        self.keys.maps.push((c, parts));
                    }
                }
                self.keys.states.retain(|s| s.0 != c || which & 4 == 0);
                if which & 4 != 0 && clear & 4 == 0 {
                    let mut parts = 0;
                    if all & 4 != 0 {
                        parts = 0x3fff;
                    } else {
                        // Their details follow, in the events' order.
                        if which & 1 & !clear & !all != 0 {
                            r.skip(4);
                        }
                        let (_affect, on) = (r.u16(), r.u16());
                        parts |= on;
                    }
                    self.keys.states.push((c, parts));
                }
            }
            // Bell, LatchLockState
            3 | 5 => {}
            // GetState
            4 => {
                let (base, locked) = (self.input.mods as u8, self.input.locked as u8);
                o.u8(base | locked).u8(base).u8(0).u8(locked);
                o.u8(0).u8(0).i16(0).i16(0);
                o.u8(base | locked).u8(base | locked).u8(base | locked);
                o.u8(base | locked).u8(base | locked).u8(0);
                o.u16((self.input.buttons >> 8) << 8);
                self.reply(c, 3, o);
            }
            // GetControls
            6 => {
                o.u8(0).u8(1).u8(0).u8(0).u8(0).u8(0).u8(0).u8(0);
                o.u16(0).u16(0);
                o.u16(500).u16(33); // repeats after 500 ms, every 33
                o.zero(20); // slow, debounced, mouse keys, access options
                o.zero(12);
                o.u32(1); // enabled: keys repeat
                o.bytes(&[0xff; 32]);
                o.0.resize(84, 0);
                self.reply(c, 3, o);
            }
            // SetControls, SetMap, SetCompatMap, SetNames...
            7 | 9 | 11 | 14 | 16 | 18 | 20 | 25 => {}
            // GetMap
            8 => {
                let (_dev, full, partial) = (r.u16(), r.u16(), r.u16());
                self.xkb_map(c, full | partial);
            }
            // GetCompatMap
            10 => {
                o.u8(0).u8(0).u16(0).u16(0).u16(0);
                self.reply(c, 3, o);
            }
            // GetIndicatorState
            12 => {
                let on = (self.input.locked as u32 >> 1 & 1) | (self.input.locked as u32 >> 3 & 2);
                o.u32(on);
                self.reply(c, 3, o);
            }
            // GetIndicatorMap
            13 => {
                o.u32(0).u32(0).u8(0);
                self.reply(c, 3, o);
            }
            // GetNamedIndicator
            15 => {
                self.reply(c, 3, o);
            }
            // GetNames
            17 => {
                let (_dev, _) = (r.u16(), r.u16());
                let which = r.u32();
                self.xkb_names(c, which);
            }
            // PerClientFlags
            21 => {
                let (_dev, _) = (r.u16(), r.u16());
                let (change, value) = (r.u32(), r.u32());
                let mut on = 0;
                if let Some(cl) = self.clients.get_mut(&c) {
                    if change & 1 != 0 {
                        cl.plain_repeat = value & 1 != 0;
                    }
                    on = cl.plain_repeat as u32;
                }
                o.u32(1).u32(on).u32(0).u32(0);
                self.reply(c, 3, o);
            }
            // ListComponents
            22 => {
                self.reply(c, 3, o);
            }
            // GetKbdByName: this one only.
            23 => {
                o.u8(MIN).u8(MAX).u8(1).u8(0).u16(0).u16(0);
                self.reply(c, 3, o);
            }
            // GetDeviceInfo
            24 => {
                let name = b"Virtual core keyboard";
                o.u16(0).u16(0x1f).u16(0).u16(0).u8(0).u8(0).u8(0).u8(0);
                o.u8(1).u8(0).u16(0).u16(0);
                o.zero(2);
                let kind = self.atoms.id("KEYBOARD");
                o.u32(kind);
                o.u16(name.len() as u16).bytes(name).pad();
                self.reply(c, 3, o);
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    fn xkb_map(&mut self, c: Cid, want: u16) {
        let have = want & 0xff;
        let keys = (MAX - MIN) as u16 + 1;
        let mut o = Out::default();
        o.zero(2).u8(MIN).u8(MAX).u16(have);
        // Types.
        let on = |bit: u16| have & bit != 0;
        o.u8(0).u8(if on(1) { 6 } else { 0 }).u8(6);
        // Symbols.
        type One = (u8, [u32; 3]);
        let all: Vec<One> = (MIN..=MAX).map(|k| (kind(k), symbols(k).into())).collect();
        let width = |k: &One| LEVELS[k.0 as usize].1;
        let count = |k: &One| if k.1[0] == 0 { 0 } else { width(k) as u16 };
        let total: u16 = all.iter().map(count).sum();
        o.u8(MIN).u16(if on(2) { total } else { 0 });
        o.u8(if on(2) { keys as u8 } else { 0 });
        // Actions, behaviours, explicit parts: none.
        o.u8(MIN).u16(0).u8(if on(16) { keys as u8 } else { 0 });
        o.u8(MIN).u8(0).u8(0);
        o.u8(MIN).u8(0).u8(0);
        // The modifiers' keys, and the virtual ones'.
        let mods: Vec<(u8, u8)> = (MIN..=MAX)
            .map(|k| (k, modifier(k) as u8))
            .filter(|m| m.1 != 0)
            .collect();
        o.u8(MIN).u8(if on(4) { keys as u8 } else { 0 });
        o.u8(if on(4) { mods.len() as u8 } else { 0 });
        o.u8(MIN).u8(0).u8(0).u8(0);
        o.u16(if on(0x40) { VIRTUALS } else { 0 });
        if on(1) {
            for (m, n, levels) in LEVELS {
                o.u8(m).u8(m).u16(0).u8(n);
                o.u8(levels.len() as u8).u8(0).u8(0);
                for (mask, level) in levels {
                    o.u8(1).u8(*mask).u8(*level).u8(*mask).u16(0).u16(0);
                }
            }
        }
        if on(2) {
            for k in &all {
                let n = count(k);
                o.bytes(&[k.0; 4]);
                o.u8((n > 0) as u8).u8(width(k)).u16(n);
                for s in &k.1[..n as usize] {
                    o.u32(*s);
                }
            }
        }
        if on(16) {
            o.zero(keys as usize).pad();
        }
        if on(0x40) {
            o.bytes(&VIRTUAL.map(|v| v.1)).pad();
        }
        if on(4) {
            for (k, m) in mods {
                o.u8(k).u8(m);
            }
            o.pad();
        }
        self.reply(c, 3, o);
    }

    fn xkb_names(&mut self, c: Cid, want: u32) {
        // Keycodes 1, geometry 2, symbols 4, physical symbols 8, types
        // 16, compat 32, type names 64, level names 128, indicators
        // 256, key names 512, aliases 1024, virtual modifiers 2048,
        // groups 4096, radio groups 8192.
        let have = want & (1 | 4 | 8 | 16 | 32 | 64 | 128 | 512 | 2048 | 4096);
        let on = |bit: u32| have & bit != 0;
        let mut o = Out::default();
        o.u32(have).u8(MIN).u8(MAX);
        o.u8(TYPES.len() as u8).u8(on(4096) as u8);
        o.u16(if on(2048) { VIRTUALS } else { 0 });
        o.u8(MIN).u8(MAX - MIN + 1);
        o.u32(0).u8(0).u8(0);
        o.u16(if on(128) { 13 } else { 0 }).zero(4);
        let layout = crate::layout::now();
        let symbols = format!("pc+{}+inet(evdev)", layout.id);
        for (bit, name) in [
            (1, "evdev"),
            (4, symbols.as_str()),
            (8, symbols.as_str()),
            (16, "complete"),
            (32, "complete"),
        ] {
            if on(bit) {
                o.u32(self.atoms.id(name));
            }
        }
        if on(64) {
            for t in TYPES {
                o.u32(self.atoms.id(t));
            }
        }
        if on(128) {
            o.bytes(&LEVELS.map(|l| l.1)).pad();
            for n in [
                "Any", "Base", "Shift", "Base", "Caps", "Base", "Number", "Base", "Shift", "AltGr",
                "Base", "Shift", "AltGr",
            ] {
                o.u32(self.atoms.id(n));
            }
        }
        if on(2048) {
            for v in VIRTUAL {
                o.u32(self.atoms.id(v.0));
            }
        }
        if on(4096) {
            o.u32(self.atoms.id(layout.name));
        }
        if on(512) {
            for k in MIN..=MAX {
                o.bytes(&key_name(k));
            }
        }
        self.reply(c, 3, o);
    }
}

#[test]
fn keys() {
    assert_eq!(symbols(38), (0x61, 0x41, 0)); // A
    assert_eq!(symbols(10), (0x31, 0x21, 0)); // 1 !
    assert_eq!(symbols(49), (0x60, 0x7e, 0)); // ` ~
    assert_eq!(symbols(61), (0x2f, 0x3f, 0)); // / ?
    assert_eq!(symbols(36), (0xff0d, 0, 0));
    assert_eq!(modifier(50), 1);
    assert_eq!(&key_name(24), b"AD01");
    assert_eq!(kind(38), 2);
}
