//! The kernel's modules: which there are, what each needs, and which
//! devices each is for, from the lists `depmod` makes.

use std::collections::{BTreeMap, BTreeSet};

/// `/usr/lib/modules/*/modules.dep` and `modules.alias`, or a part of them.
#[derive(Default)]
pub struct Modules {
    /// Their files, by name, and the names of what goes before each.
    pub by_name: BTreeMap<String, (String, Vec<String>)>,
    /// Patterns of devices' names, and the module for them.
    pub aliases: Vec<(String, String)>,
}

/// A module's name, from its file's: `a/nvme-core.ko.zst` is nvme_core.
pub fn name(file: &str) -> String {
    let base = file.rsplit('/').next().unwrap_or(file);
    let base = base.split(".ko").next().unwrap_or(base);
    base.replace('-', "_")
}

impl Modules {
    /// (`soft` is `modules.softdep`: what helps a module if it is there.)
    pub fn read(dep: &str, alias: &str, soft: &str) -> Modules {
        let mut m = Modules::default();
        for line in dep.lines() {
            let Some((file, needs)) = line.split_once(':') else {
                continue;
            };
            // The last of them needs none of the others: that goes first.
            let needs = needs.split_whitespace().rev().map(name).collect();
            m.by_name.insert(name(file), (file.to_string(), needs));
        }
        for line in soft.lines() {
            let mut words = line.split_whitespace().skip(1);
            let Some(who) = words.next().map(name) else {
                continue;
            };
            let before = words.skip_while(|w| *w != "pre:").skip(1);
            let more: Vec<String> = before.take_while(|w| *w != "post:").map(name).collect();
            let more: Vec<String> = more
                .into_iter()
                .filter(|n| m.by_name.contains_key(n))
                .collect();
            if let Some((_, needs)) = m.by_name.get_mut(&who) {
                needs.splice(0..0, more);
            }
        }
        for line in alias.lines() {
            let mut words = line.split_whitespace().skip(1);
            if let (Some(pattern), Some(who)) = (words.next(), words.next()) {
                m.aliases.push((pattern.into(), name(who)));
            }
        }
        m
    }

    /// The part that has `wanted`, and what those need.
    pub fn with(&self, wanted: impl Iterator<Item = String>) -> Modules {
        let mut names = BTreeSet::new();
        let mut todo: Vec<String> = wanted.collect();
        while let Some(n) = todo.pop() {
            if let Some((_, needs)) = self.by_name.get(&n)
                && names.insert(n)
            {
                todo.extend(needs.iter().cloned());
            }
        }
        let has = |n: &String| names.contains(n);
        let part = self.by_name.iter().filter(|(n, _)| has(n));
        Modules {
            by_name: part.map(|(n, v)| (n.clone(), v.clone())).collect(),
            aliases: self
                .aliases
                .iter()
                .filter(|(_, n)| has(n))
                .cloned()
                .collect(),
        }
    }

    /// The lists again, as `read` takes them.
    pub fn write(&self) -> (String, String) {
        let mut dep = String::new();
        for (file, needs) in self.by_name.values() {
            let files = needs.iter().rev().filter_map(|n| self.by_name.get(n));
            let files: Vec<&str> = files.map(|(f, _)| f.as_str()).collect();
            dep.push_str(&format!("{file}: {}\n", files.join(" ")));
        }
        let line = |(p, n): &(String, String)| format!("alias {p} {n}\n");
        (dep, self.aliases.iter().map(line).collect())
    }

    /// The modules for a device that says it is `alias`.
    pub fn for_device<'a>(&'a self, alias: &'a str) -> impl Iterator<Item = &'a str> {
        let fits = move |(p, _): &&(String, String)| fits(p.as_bytes(), alias.as_bytes());
        self.aliases.iter().filter(fits).map(|(_, n)| n.as_str())
    }
}

/// Whether `s` is what the pattern says: `*`, `?` and `[a-z]` as in file
/// names.
fn fits(pattern: &[u8], s: &[u8]) -> bool {
    let (mut p, mut i) = (0, 0);
    // The last `*`, and where what it stands for ends.
    let mut star = None;
    loop {
        let step = match (pattern.get(p), s.get(i)) {
            (None, None) => return true,
            (Some(b'*'), _) => {
                star = Some((p, i));
                p += 1;
                continue;
            }
            (Some(b'?'), Some(_)) => Some(1),
            (Some(b'['), Some(c)) => pattern[p..].iter().position(|b| *b == b']').filter(|n| {
                let set = &pattern[p + 1..p + n];
                (0..set.len()).any(|k| match set[k..] {
                    [a, b'-', b, ..] => (a..=b).contains(c),
                    [a, ..] => a == *c,
                    [] => false,
                })
            }),
            (Some(a), Some(b)) if a == b => Some(1),
            _ => None,
        };
        match (step, &mut star) {
            (Some(1), _) => (p, i) = (p + 1, i + 1),
            (Some(n), _) => (p, i) = (p + n + 1, i + 1),
            (None, Some((at, end))) if *end < s.len() => {
                *end += 1;
                (p, i) = (*at + 1, *end);
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        let yes = |p: &str, s: &str| assert!(fits(p.as_bytes(), s.as_bytes()), "{p} {s}");
        let no = |p: &str, s: &str| assert!(!fits(p.as_bytes(), s.as_bytes()), "{p} {s}");
        yes(
            "pci:v*d*sv*sd*bc01sc08i02*",
            "pci:v0000144Dd0000A808sv0000144Dsd0000A801bc01sc08i02",
        );
        no(
            "pci:v*d*sv*sd*bc01sc08i02*",
            "pci:v0000144Dd0000A808sv0000144Dsd0000A801bc01sc06i01",
        );
        yes("usb:v0951p16[0-9A]?*", "usb:v0951p16A3d");
        no("usb:v0951p16[0-9]?*", "usb:v0951p16A3d");
        yes("*", "");
        no("a", "");
        no("", "a");
    }

    #[test]
    fn lists() {
        let dep = "kernel/a/nvme.ko.zst: kernel/a/nvme-core.ko.zst kernel/b/auth.ko.zst\n\
            kernel/a/nvme-core.ko.zst: kernel/b/auth.ko.zst\nkernel/b/auth.ko.zst:\n\
            kernel/c/crc.ko.zst:\nkernel/c/other.ko.zst:\n";
        let alias = "# x\nalias pci:v*bc01* nvme\nalias pci:v*bc02* other\n";
        let m = Modules::read(dep, alias, "softdep nvme pre: crc gone post: other\n");
        let part = m.with(["nvme".to_string()].into_iter());
        let names: Vec<&String> = part.by_name.keys().collect();
        assert_eq!(names, ["auth", "crc", "nvme", "nvme_core"]);
        assert_eq!(part.aliases.len(), 1);
        assert_eq!(part.by_name["nvme"].1, ["crc", "auth", "nvme_core"]);
        let (dep, alias) = part.write();
        let again = Modules::read(&dep, &alias, "");
        assert_eq!(again.by_name, part.by_name);
        assert_eq!(again.for_device("pci:v1bc01").collect::<Vec<_>>(), ["nvme"]);
    }
}
