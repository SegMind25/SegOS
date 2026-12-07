//! Landlock: unprivileged file-system sandboxing, Linux's ABI 3 (pacman
//! downloads in a Landlock sandbox and gives up when the kernel has none).
//!
//! `landlock_create_ruleset` makes a ruleset that "handles" some access
//! rights; `landlock_add_rule` allows some of them beneath a directory
//! (or on one file); `landlock_restrict_self` adds the ruleset, frozen, as
//! a layer of the calling thread's domain. From then on an access a layer
//! handles is allowed only where one of that layer's rules allows it, on
//! the object or on a directory above it; every layer must agree. Threads
//! inherit their creator's domain, `execve` keeps it, and nothing removes
//! a layer. Denials are EACCES, except that linking or renaming to another
//! directory without LANDLOCK_ACCESS_FS_REFER is EXDEV.
//!
//! Objects are named by their absolute paths in the whole system (as
//! [`fs::path_of`] finds them), so a rule for a directory covers what is
//! below it whatever the caller's root or working directory. Creation and
//! removal are checked on the directory changed, opens, `truncate` and
//! `execve` on the file.

use super::UserThread;
use crate::abi::{Errno, KResult};
use crate::fs::{self, FileType, Inode};
use crate::sync::SpinLock;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The ABI version `landlock_create_ruleset(NULL, 0, VERSION)` reports.
pub const ABI: u64 = 3;
pub const CREATE_RULESET_VERSION: u32 = 1;
pub const RULE_PATH_BENEATH: u32 = 1;

pub const EXECUTE: u64 = 1 << 0;
pub const WRITE_FILE: u64 = 1 << 1;
pub const READ_FILE: u64 = 1 << 2;
pub const READ_DIR: u64 = 1 << 3;
pub const REMOVE_DIR: u64 = 1 << 4;
pub const REMOVE_FILE: u64 = 1 << 5;
pub const MAKE_CHAR: u64 = 1 << 6;
pub const MAKE_DIR: u64 = 1 << 7;
pub const MAKE_REG: u64 = 1 << 8;
pub const MAKE_SOCK: u64 = 1 << 9;
pub const MAKE_FIFO: u64 = 1 << 10;
pub const MAKE_BLOCK: u64 = 1 << 11;
pub const MAKE_SYM: u64 = 1 << 12;
pub const REFER: u64 = 1 << 13;
pub const TRUNCATE: u64 = 1 << 14;
/// Every file-system right of ABI 3.
pub const FS_ALL: u64 = (1 << 15) - 1;
/// The rights a rule for a file (not a directory) may allow.
const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE;

#[derive(Clone)]
struct Rule {
    path: String,
    dir: bool,
    allowed: u64,
}

impl Rule {
    /// Whether the rule covers `path`: the object itself, or anything
    /// below a directory.
    fn covers(&self, path: &str) -> bool {
        if path == self.path {
            return true;
        }
        if !self.dir {
            return false;
        }
        if self.path == "/" {
            return true;
        }
        path.starts_with(&self.path) && path.as_bytes().get(self.path.len()) == Some(&b'/')
    }
}

/// A ruleset being built (behind a `[landlock-ruleset]` descriptor).
pub struct Ruleset {
    ino: u64,
    handled: u64,
    rules: SpinLock<Vec<Rule>>,
}

/// A thread's domain: the layers it was restricted by, oldest first.
pub struct Domain {
    layers: Vec<(u64, Vec<Rule>)>,
}

impl Domain {
    /// Whether every layer allows `access` on `path` (EACCES if not).
    fn check(&self, path: &str, access: u64) -> KResult<()> {
        for (handled, rules) in &self.layers {
            let need = access & handled;
            if need == 0 {
                continue;
            }
            let granted = rules
                .iter()
                .filter(|r| r.covers(path))
                .fold(0, |g, r| g | r.allowed);
            if need & !granted != 0 {
                return Err(Errno::EACCES);
            }
        }
        Ok(())
    }
}

impl Inode for Ruleset {
    fn file_type(&self) -> FileType {
        FileType::Fifo
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        crate::fs::event::DEV_ANON
    }
    fn perm(&self) -> u32 {
        0o600
    }
    fn seekable(&self) -> bool {
        false
    }
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn write_at(&self, _off: u64, _data: &[u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn anon_name(&self) -> Option<&'static str> {
        Some("[landlock-ruleset]")
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}

/// A new ruleset handling `handled` (file-system rights; `net` and
/// `scoped` must be empty: this ABI has neither).
pub fn new_ruleset(handled: u64, net: u64, scoped: u64) -> KResult<Arc<Ruleset>> {
    if handled & !FS_ALL != 0 || net != 0 || scoped != 0 {
        return Err(Errno::EINVAL);
    }
    if handled == 0 {
        return Err(Errno::ENOMSG);
    }
    Ok(Arc::new(Ruleset {
        ino: fs::new_ino(),
        handled,
        rules: SpinLock::new(Vec::new()),
    }))
}

impl Ruleset {
    /// Allows `allowed` on `inode` (opened as `opened_path`, for a file)
    /// and below it.
    pub fn add_path(
        &self,
        inode: &Arc<dyn Inode>,
        opened_path: Option<&str>,
        allowed: u64,
    ) -> KResult<()> {
        if allowed == 0 {
            return Err(Errno::ENOMSG);
        }
        if allowed & !self.handled != 0 {
            return Err(Errno::EINVAL);
        }
        let dir = inode.file_type() == FileType::Directory;
        if !dir && allowed & !FILE_RIGHTS != 0 {
            return Err(Errno::EINVAL);
        }
        let path = if dir {
            fs::path_of(inode)
        } else {
            system_path(opened_path.ok_or(Errno::EBADF)?)?
        };
        self.rules.lock().push(Rule { path, dir, allowed });
        Ok(())
    }
}

/// The domain `t` runs in, with `ruleset` as its newest layer (at most 16,
/// as on Linux).
pub fn restrict(t: &UserThread, ruleset: &Ruleset) -> KResult<()> {
    let mut slot = t.landlock.lock();
    let mut layers = slot.as_ref().map(|d| d.layers.clone()).unwrap_or_default();
    if layers.len() >= 16 {
        return Err(Errno::E2BIG);
    }
    layers.push((ruleset.handled, ruleset.rules.lock().clone()));
    *slot = Some(Arc::new(Domain { layers }));
    Ok(())
}

/// The calling thread's domain, if it has one.
fn current() -> Option<Arc<Domain>> {
    crate::task::try_current().and_then(|t| t.user().and_then(|u| u.landlock.lock().clone()))
}

/// Whether the calling thread is sandboxed (checks are skipped if not).
pub fn active() -> bool {
    current().is_some()
}

/// The system-wide path of a canonical path as the caller sees it (from
/// its root): the directory's path found from the inode, then the name.
pub fn system_path(canonical: &str) -> KResult<String> {
    let (dir, name) = match canonical.rfind('/') {
        Some(i) => (&canonical[..i], &canonical[i + 1..]),
        None => ("", canonical),
    };
    let dir = if dir.is_empty() { "/" } else { dir };
    let (inode, _) = fs::resolve(&fs::root(), dir, true)?;
    let mut p = fs::path_of(&inode);
    if !name.is_empty() {
        if !p.ends_with('/') {
            p.push('/');
        }
        p.push_str(name);
    }
    Ok(p)
}

/// Checks `access` on a directory (creating or removing in it, listing).
pub fn check_dir(dir: &Arc<dyn Inode>, access: u64) -> KResult<()> {
    match current() {
        Some(d) => d.check(&fs::path_of(dir), access),
        None => Ok(()),
    }
}

/// Checks `access` on a file the caller named by its canonical path.
pub fn check_file(canonical: &str, access: u64) -> KResult<()> {
    match current() {
        Some(d) => d.check(&system_path(canonical)?, access),
        None => Ok(()),
    }
}

/// The right to make an object of type `ty` in a directory.
pub fn make_right(ty: FileType) -> u64 {
    match ty {
        FileType::Directory => MAKE_DIR,
        FileType::Symlink => MAKE_SYM,
        FileType::Fifo => MAKE_FIFO,
        FileType::Socket => MAKE_SOCK,
        FileType::CharDevice => MAKE_CHAR,
        FileType::BlockDevice => MAKE_BLOCK,
        _ => MAKE_REG,
    }
}

/// A new name for an object of type `ty` from directory `from` in
/// directory `to` (a rename when `rename`, which also removes it from
/// `from`; a hard link otherwise): REFER on both when they differ (EXDEV
/// without it).
pub fn check_move(
    from: &Arc<dyn Inode>,
    to: &Arc<dyn Inode>,
    ty: FileType,
    rename: bool,
) -> KResult<()> {
    let Some(d) = current() else { return Ok(()) };
    let (from_path, to_path) = (fs::path_of(from), fs::path_of(to));
    if rename {
        let remove = if ty == FileType::Directory {
            REMOVE_DIR
        } else {
            REMOVE_FILE
        };
        d.check(&from_path, remove)?;
    }
    d.check(&to_path, make_right(ty))?;
    if from_path != to_path {
        for p in [&from_path, &to_path] {
            d.check(p, REFER).map_err(|_| Errno::EXDEV)?;
        }
    }
    Ok(())
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::*;

    fn rule(path: &str, dir: bool, allowed: u64) -> Rule {
        Rule {
            path: path.into(),
            dir,
            allowed,
        }
    }

    pub fn rules() {
        let d = Domain {
            layers: alloc::vec![(
                WRITE_FILE | MAKE_REG | READ_FILE,
                alloc::vec![
                    rule("/", true, READ_FILE),
                    rule("/var/cache", true, WRITE_FILE | MAKE_REG | READ_FILE),
                    rule("/etc/one", false, WRITE_FILE),
                ],
            )],
        };
        assert!(d.check("/etc/passwd", READ_FILE).is_ok());
        assert_eq!(d.check("/etc/passwd", WRITE_FILE), Err(Errno::EACCES));
        assert!(d.check("/var/cache/x/y", WRITE_FILE).is_ok());
        assert!(d.check("/var/cache", MAKE_REG).is_ok());
        assert_eq!(d.check("/var/cached", MAKE_REG), Err(Errno::EACCES));
        assert!(d.check("/etc/one", WRITE_FILE).is_ok());
        assert_eq!(d.check("/etc/one/x", WRITE_FILE), Err(Errno::EACCES));
        // Rights the layer does not handle are not its business.
        assert!(d.check("/etc", REMOVE_DIR | EXECUTE).is_ok());
        // A second layer must agree too.
        let mut two = d.layers.clone();
        two.push((
            WRITE_FILE,
            alloc::vec![rule("/var/cache/x", true, WRITE_FILE)],
        ));
        let d2 = Domain { layers: two };
        assert!(d2.check("/var/cache/x/y", WRITE_FILE).is_ok());
        assert_eq!(d2.check("/var/cache/z", WRITE_FILE), Err(Errno::EACCES));
        assert_eq!(new_ruleset(0, 0, 0).err(), Some(Errno::ENOMSG));
        assert_eq!(new_ruleset(1 << 15, 0, 0).err(), Some(Errno::EINVAL));
    }
}
