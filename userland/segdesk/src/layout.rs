//! Keyboard layouts: which keys type what. Programs get them as XKB
//! keymaps from the desktop; SegOS's own, the login screen and X11's
//! server read the tables here (made from xkeyboard-config's).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Layout {
    /// As XKB calls it.
    pub id: &'static str,
    pub name: &'static str,
    /// What `KEYS` type alone, with Shift, and with AltGr (a space there:
    /// nothing of its own). Accents that wait for a letter stand alone.
    pub keys: [&'static str; 3],
}

/// The keys of the tables' columns: Linux's codes, first and last.
const KEYS: [(u32, u32); 5] = [(2, 13), (16, 27), (30, 41), (43, 53), (86, 86)];

pub const ALL: [Layout; 9] = [
    Layout {
        id: "us",
        name: "English (US)",
        keys: [
            "1234567890-=qwertyuiop[]asdfghjkl;'`\\zxcvbnm,./<",
            "!@#$%^&*()_+QWERTYUIOP{}ASDFGHJKL:\"~|ZXCVBNM<>?>",
            "                                               |",
        ],
    },
    Layout {
        id: "gb",
        name: "English (UK)",
        keys: [
            "1234567890-=qwertyuiop[]asdfghjkl;'`#zxcvbnm,./\\",
            "!\"£$%^&*()_+QWERTYUIOP{}ASDFGHJKL:@¬~ZXCVBNM<>?|",
            "¹²³€½¾{[]}\\¸@ſ ¶ŧ←↓→øþ¨~æßðđŋħ ĸł´^|`«»¢„“”µ•· |",
        ],
    },
    Layout {
        id: "fr",
        name: "French",
        keys: [
            "&é\"'(-è_çà)=azertyuiop^$qsdfghjklmù²*wxcvbn,;:!<",
            "1234567890°+AZERTYUIOP¨£QSDFGHJKLM%~µWXCVBN?./§>",
            "¹~#{[|`\\^@]}æ«€¶ŧ←↓→øþ¨¤@ßðđŋħ ĸłµ^¬`ł»¢„“”´•· |",
        ],
    },
    Layout {
        id: "be",
        name: "Belgian",
        keys: [
            "&é\"'(§è!çà)-azertyuiop^$qsdfghjklmù²µwxcvbn,;:=<",
            "1234567890°_AZERTYUIOP¨*QSDFGHJKLM%³£WXCVBN?./+>",
            "|@#¼½^{[{}\\¸@ſ€¶ŧ←↓→œþ[]æßðđŋħ ĸł´´¬`«»¢„“”¸•·~\\",
        ],
    },
    Layout {
        id: "ch",
        name: "Swiss",
        keys: [
            "1234567890'^qwertzuiopü¨asdfghjklöä§$yxcvbnm,.-<",
            "+\"*ç%&/()=?`QWERTZUIOPè!ASDFGHJKLéà°£YXCVBNM;:_>",
            "|@#¼½¬|¢]}´~@ſ€¶ŧ←↓→œþ[]æßðđŋħ ĸł´{¬}«»¢„“”µ•· \\",
        ],
    },
    Layout {
        id: "de",
        name: "German",
        keys: [
            "1234567890ß´qwertzuiopü+asdfghjklöä^#yxcvbnm,.-<",
            "!\"§$%&/()=?`QWERTZUIOPÜ*ASDFGHJKLÖÄ°'YXCVBNM;:_>",
            "¹²³¼½¬{[]}\\¸@ſ€¶ŧ←↓→øþ¨~æſðđŋħ ĸł ^′’»«¢„“”µ·…–|",
        ],
    },
    Layout {
        id: "es",
        name: "Spanish",
        keys: [
            "1234567890'¡qwertyuiop`+asdfghjklñ´ºçzxcvbnm,.-<",
            "!\"·$%&/()=?¿QWERTYUIOP^*ASDFGHJKLÑ¨ªÇZXCVBNM;:_>",
            "|@#~½¬{[]}\\¸@ſ€¶ŧ←↓→øþ[]æßðđŋħ ĸł~{\\}«»¢„“”µ•· |",
        ],
    },
    Layout {
        id: "it",
        name: "Italian",
        keys: [
            "1234567890'ìqwertyuiopè+asdfghjklòà\\ùzxcvbnm,.-<",
            "!\"£$%&/()=?^QWERTYUIOPé*ASDFGHJKLç°|§ZXCVBNM;:_>",
            "¹²³¼½¬{[]}`~@ſ€¶ŧ←↓→øþ[]æßðđŋħ ĸł@#¬`«»¢“”ñµ´·¯«",
        ],
    },
    Layout {
        id: "ara",
        name: "Arabic",
        keys: [
            "1234567890-=\u{636}\u{635}\u{62b}\u{642}\u{641}\u{63a}\u{639}\u{647}\u{62e}\u{62d}\u{62c}\u{62f}\u{634}\u{633}\u{64a}\u{628}\u{644}\u{627}\u{62a}\u{646}\u{645}\u{643}\u{637}\u{630}\\\u{626}\u{621}\u{624}\u{631}\u{fefb}\u{649}\u{629}\u{648}\u{632}\u{638}|",
            "!@#$%^&*)(_+\u{64e}\u{64b}\u{64f}\u{64c}\u{fef9}\u{625}`÷×\u{61b}<>\u{650}\u{64d}][\u{fef7}\u{623}\u{640}\u{60c}/:\"\u{651}|~\u{652}}{\u{fef5}\u{622}',.\u{61f}\u{2026}",
            "\u{661}\u{662}\u{663}\u{664}\u{665}\u{666}\u{667}\u{668}\u{669}\u{660}\u{2013}\u{2260}    \u{6a4}     \u{686}    \u{67e} \u{671} \u{66b} \u{6af}\u{27e9}\u{66a}\u{27e8}»«   \u{670} \u{66c}\u{698}\u{66d}¦",
        ],
    },
];

/// The one in use in this process.
static NOW: AtomicUsize = AtomicUsize::new(0);

pub fn now() -> &'static Layout {
    &ALL[NOW.load(Ordering::Relaxed)]
}

pub fn index(id: &str) -> Option<usize> {
    ALL.iter().position(|l| l.id == id.trim())
}

pub fn set(i: usize) {
    NOW.store(i.min(ALL.len() - 1), Ordering::Relaxed);
}

impl Layout {
    /// What key `code` types at `level` (0 alone, 1 Shift, 2 AltGr).
    fn at(&self, code: u32, level: usize) -> Option<char> {
        let mut before = 0;
        for (a, b) in KEYS {
            if (a..=b).contains(&code) {
                let i = (before + code - a) as usize;
                return self.keys[level].chars().nth(i);
            }
            before += b - a + 1;
        }
        None
    }

    /// Its letters are not Latin: shortcuts mean the American ones.
    pub fn foreign(&self) -> bool {
        self.at(30, 0).is_some_and(|c| c > '\u{24f}')
    }

    /// The right Alt key is AltGr.
    pub fn alt_gr(&self) -> bool {
        self.id != "us"
    }

    /// Key `code`'s three characters; a null for none.
    pub fn row(&self, code: u32) -> [char; 3] {
        [0, 1, 2].map(|l| match self.at(code, l) {
            Some(' ') | None => '\0',
            Some(c) => c,
        })
    }

    /// The keymap for programs.
    pub fn keymap(&self) -> String {
        // The American letters come first where there are none: programs
        // find shortcuts there.
        let symbols = if self.foreign() {
            format!("pc+us+{}:2+inet(evdev)", self.id)
        } else {
            format!("pc+{}+inet(evdev)", self.id)
        };
        format!(
            "xkb_keymap {{
    xkb_keycodes {{ include \"evdev+aliases(qwerty)\" }};
    xkb_types {{ include \"complete\" }};
    xkb_compat {{ include \"complete\" }};
    xkb_symbols {{ include \"{symbols}\" }};
    xkb_geometry {{ include \"pc(pc105)\" }};
}};\0"
        )
    }

    /// The group of the keymap that is used.
    pub fn group(&self) -> u32 {
        self.foreign() as u32
    }
}

/// The character key `code` types with the modifiers' mask (Shift 1, Caps
/// Lock 2, Control 4, AltGr 128).
pub fn typed(code: u32, mods: u32) -> Option<char> {
    let mut l = now();
    if mods & 0xc != 0 && l.foreign() {
        l = &ALL[0];
    }
    let shift = mods & 1 != 0;
    if mods & 128 != 0 {
        return l.at(code, 2).filter(|&c| c != ' ');
    }
    let c = l.at(code, shift as usize)?;
    let letter = l.at(code, 0).is_some_and(char::is_alphabetic);
    if mods & 2 == 0 || !letter {
        return Some(c);
    }
    // Caps Lock turns letters only.
    let mut other = if shift {
        c.to_lowercase().to_string()
    } else {
        c.to_uppercase().to_string()
    };
    if other.chars().count() != 1 {
        return Some(c);
    }
    other.pop()
}

/// The layouts of the keymap that a program was sent, a group each.
static GROUPS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Takes the layouts from the keymap a program was sent, and closes it.
pub fn from_keymap(fd: i32) {
    use std::io::{Read, Seek};
    use std::os::fd::FromRawFd;
    // SAFETY: just received, nobody else's.
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut text = Vec::new();
    // (Its place in the file is shared with all that were sent it.)
    let _ = f.rewind();
    // Other desktops write all of it out: the names come late.
    let _ = f.take(1 << 20).read_to_end(&mut text);
    let all = groups(&String::from_utf8_lossy(&text));
    // SegOS's own has the one in use last; others say which it is.
    set(all.last().copied().unwrap_or(0));
    if let Ok(mut g) = GROUPS.lock() {
        *g = all;
    }
}

/// The desktop says which group of the keymap is in use.
pub fn set_group(n: u32) {
    if let Ok(g) = GROUPS.lock()
        && let Some(&i) = g.get(n as usize)
    {
        set(i);
    }
}

/// The layouts that a keymap's symbols are named after: "pc+fr+us:2+inet..."
/// or, as libxkbcommon writes it, "pc_fr_us_2_inet...". American for those
/// that SegOS does not have.
fn groups(keymap: &str) -> Vec<usize> {
    let at = keymap.find("xkb_symbols").unwrap_or(0);
    let names = keymap[at..].split('"').nth(1).unwrap_or("");
    let mut out = Vec::new();
    for part in names.split(['+', '_', ':']).skip(1) {
        // (A group's number, after its name.)
        if part.parse::<u32>().is_ok() {
            continue;
        }
        if part.starts_with("inet") {
            break;
        }
        out.push(index(part.split('(').next().unwrap_or("")).unwrap_or(0));
    }
    out
}

fn own() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join(".config/segdesk/keyboard"))
}

const SYSTEM: &str = "/etc/segdesk/keyboard";

/// The chosen ones, the first in use at the start.
pub fn chosen() -> Vec<usize> {
    let read = |f: PathBuf| {
        let text = std::fs::read_to_string(f).ok()?;
        let mut v: Vec<usize> = text.split_whitespace().filter_map(index).collect();
        v.dedup();
        (!v.is_empty()).then_some(v)
    };
    let own = own().and_then(read);
    own.or_else(|| read(SYSTEM.into())).unwrap_or(vec![0])
}

/// Their names, as the file has them.
pub fn line(v: &[usize]) -> String {
    let all: Vec<&str> = v.iter().map(|&i| ALL[i].id).collect();
    all.join(" ") + "\n"
}

pub fn save(v: &[usize]) -> std::io::Result<()> {
    let own = own().filter(|_| segauth::caller() != 0);
    let file = own.unwrap_or(SYSTEM.into());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, line(v))
}

/// When the choice last changed.
pub fn stamp() -> Option<std::time::SystemTime> {
    let when = |f: PathBuf| std::fs::metadata(f).ok()?.modified().ok();
    own().and_then(when).or_else(|| when(SYSTEM.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables() {
        for l in &ALL {
            for k in l.keys {
                assert_eq!(k.chars().count(), 48, "{}", l.id);
            }
        }
        let l = |id: &str| &ALL[index(id).unwrap()];
        // Digits want Shift in France, and AltGr has the @.
        assert_eq!(l("fr").row(2), ['&', '1', '¹']);
        assert_eq!(l("fr").row(11), ['\u{e0}', '0', '@']);
        assert_eq!(l("de").row(21)[0], 'z');
        assert!(l("ara").foreign() && !l("es").foreign());
        assert!(l("ara").keymap().contains("pc+us+ara:2+"));
        assert_eq!(l("fr").group(), 0);
    }

    #[test]
    fn layouts_of_other_desktops() {
        let id = |k: &str| -> Vec<&str> { groups(k).iter().map(|&i| ALL[i].id).collect() };
        for l in &ALL {
            assert_eq!(id(&l.keymap()).last(), Some(&l.id));
        }
        let long = "x".repeat(9000);
        let k =
            |s: &str| format!("xkb_keycodes \"(unnamed)\" {{ {long} }};\nxkb_symbols \"{s}\" {{");
        assert_eq!(id(&k("pc+fr+us:2+inet(evdev)")), ["fr", "us"]);
        assert_eq!(id(&k("pc_fr_ara_2_inet(evdev)")), ["fr", "ara"]);
        assert_eq!(id(&k("pc_us(intl)_inet(evdev)")), ["us"]);
        assert_eq!(id(&k("pc_ru_de_2_inet(evdev)")), ["us", "de"]);
        assert!(groups("").is_empty());
    }
}
