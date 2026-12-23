//! Credentials: each thread's user and group ids (real, effective,
//! saved and file-system, and the supplementary groups) and its
//! capability sets (effective, permitted, inheritable, bounding and
//! ambient), as Linux keeps them in `struct cred`.
//!
//! Ids are kernel ids (what the initial user namespace sees); a user
//! namespace's maps translate them for the processes inside. A thread
//! has a capability in its own user namespace when the capability is in
//! its effective set, and all of them in a namespace below its own that
//! its effective uid owns. Changing uids from or to root (uid 0 of the
//! thread's namespace) drops or raises capabilities by Linux's rules;
//! execve applies set-user-ID and set-group-ID bits and recomputes the
//! sets as Linux does for files without file capabilities.

use super::UserThread;
use super::ns::{Ids, UserNs};
use alloc::sync::Arc;

/// Linux 6.x's highest capability number (CAP_CHECKPOINT_RESTORE).
pub const CAP_LAST_CAP: u32 = 40;
pub const CAP_FULL: u64 = (1 << (CAP_LAST_CAP + 1)) - 1;

pub const CAP_CHOWN: u32 = 0;
pub const CAP_DAC_OVERRIDE: u32 = 1;
pub const CAP_DAC_READ_SEARCH: u32 = 2;
pub const CAP_FOWNER: u32 = 3;
pub const CAP_FSETID: u32 = 4;
pub const CAP_KILL: u32 = 5;
pub const CAP_SETGID: u32 = 6;
pub const CAP_SETUID: u32 = 7;
pub const CAP_SETPCAP: u32 = 8;
pub const CAP_LINUX_IMMUTABLE: u32 = 9;
pub const CAP_MKNOD: u32 = 27;
pub const CAP_MAC_OVERRIDE: u32 = 32;
pub const CAP_IPC_OWNER: u32 = 15;
pub const CAP_SYS_CHROOT: u32 = 18;
pub const CAP_SYS_ADMIN: u32 = 21;
pub const CAP_SYS_RESOURCE: u32 = 24;

pub const fn bit(cap: u32) -> u64 {
    1 << cap
}

/// The capabilities that follow the file-system uid (Linux's
/// CAP_FS_MASK).
pub const CAP_FS_MASK: u64 = bit(CAP_CHOWN)
    | bit(CAP_DAC_OVERRIDE)
    | bit(CAP_DAC_READ_SEARCH)
    | bit(CAP_FOWNER)
    | bit(CAP_FSETID)
    | bit(CAP_LINUX_IMMUTABLE)
    | bit(CAP_MKNOD)
    | bit(CAP_MAC_OVERRIDE);

/// securebits.
pub const SECURE_NOROOT: u32 = 1 << 0;
pub const SECURE_NO_SETUID_FIXUP: u32 = 1 << 2;
pub const SECURE_KEEP_CAPS: u32 = 1 << 4;

/// A thread's ids, as kernel ids.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Creds {
    pub uid: u32,
    pub euid: u32,
    pub suid: u32,
    pub fsuid: u32,
    pub gid: u32,
    pub egid: u32,
    pub sgid: u32,
    pub fsgid: u32,
    /// Supplementary groups, sorted.
    pub groups: Arc<[u32]>,
}

impl Creds {
    /// The first process's: root.
    pub fn root() -> Creds {
        Creds::of(0, 0)
    }

    /// Every id `uid` and `gid`, no supplementary groups.
    pub fn of(uid: u32, gid: u32) -> Creds {
        Creds {
            uid,
            euid: uid,
            suid: uid,
            fsuid: uid,
            gid,
            egid: gid,
            sgid: gid,
            fsgid: gid,
            groups: Arc::from([]),
        }
    }

    /// Whether the file-system gid or a supplementary group is `gid`.
    pub fn in_group(&self, gid: u32) -> bool {
        self.fsgid == gid || self.groups.binary_search(&gid).is_ok()
    }

    /// Whether the effective gid or a supplementary group is `gid`
    /// (chown's and chmod's test).
    pub fn in_egroup(&self, gid: u32) -> bool {
        self.egid == gid || self.groups.binary_search(&gid).is_ok()
    }

    /// The ids access(2) checks with: the real ones.
    pub fn real(&self) -> Creds {
        Creds {
            fsuid: self.uid,
            fsgid: self.gid,
            ..self.clone()
        }
    }
}

/// What setuid, setreuid, setresuid, setfsuid (and the gid ones) do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetId {
    /// setuid(id)
    One(u32),
    /// setreuid(real, effective); u32::MAX leaves one alone.
    Re(u32, u32),
    /// setresuid(real, effective, saved)
    Res(u32, u32, u32),
    /// setfsuid(id)
    Fs(u32),
}

const KEEP: u32 = u32::MAX;

/// Linux's rules for changing one kind of ids (uids or gids): the new
/// (real, effective, saved, fs) ids, or None for EPERM. `privileged`:
/// CAP_SETUID (CAP_SETGID) in the thread's user namespace. setfsuid
/// never fails; an id it may not take leaves the fs id alone.
pub fn change_ids(old: [u32; 4], op: SetId, privileged: bool) -> Option<[u32; 4]> {
    let [r, e, s, fs] = old;
    let any = |id: u32| id == r || id == e || id == s;
    match op {
        SetId::One(id) => {
            if privileged {
                Some([id, id, id, id])
            } else if id == r || id == s {
                Some([r, id, s, id])
            } else {
                None
            }
        }
        SetId::Re(nr, ne) => {
            let mut new = old;
            if nr != KEEP {
                if !privileged && nr != r && nr != e {
                    return None;
                }
                new[0] = nr;
            }
            if ne != KEEP {
                if !privileged && !any(ne) {
                    return None;
                }
                new[1] = ne;
            }
            if nr != KEEP || (ne != KEEP && ne != r) {
                new[2] = new[1];
            }
            new[3] = new[1];
            Some(new)
        }
        SetId::Res(nr, ne, ns) => {
            if !privileged && [nr, ne, ns].iter().any(|&id| id != KEEP && !any(id)) {
                return None;
            }
            let pick = |n: u32, o: u32| if n == KEEP { o } else { n };
            let e2 = pick(ne, e);
            Some([pick(nr, r), e2, pick(ns, s), e2])
        }
        SetId::Fs(id) => {
            if privileged || any(id) || id == fs {
                Some([r, e, s, id])
            } else {
                Some(old)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caps {
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
    pub bounding: u64,
    pub ambient: u64,
    /// `prctl(PR_SET_KEEPCAPS)` and the securebits (kept, not acted on:
    /// uids never change here).
    pub keepcaps: bool,
    pub securebits: u32,
}

impl Caps {
    /// What the first process starts with, and what entering a user
    /// namespace gives.
    pub const fn full() -> Caps {
        Caps {
            effective: CAP_FULL,
            permitted: CAP_FULL,
            inheritable: 0,
            bounding: CAP_FULL,
            ambient: 0,
            keepcaps: false,
            securebits: 0,
        }
    }

    pub fn has(&self, cap: u32) -> bool {
        self.effective & bit(cap) != 0
    }

    /// The sets after execve of a file without file capabilities, and
    /// whether the exec is a secure one (AT_SECURE): `old_uid`/`old_gid`
    /// are the real ids before, `new` the ids after set-user-ID and
    /// set-group-ID bits were applied, `root` the kernel uid that is uid 0
    /// in the thread's user namespace (Linux's cap_bprm_creds_from_file).
    pub fn after_exec(
        &self,
        old_uid: u32,
        old_gid: u32,
        new: &Creds,
        root: Option<u32>,
    ) -> (Caps, bool) {
        let is = |id: u32| Some(id) == root;
        let mut out = *self;
        let mut permitted = 0;
        let mut effective = false;
        if self.securebits & SECURE_NOROOT == 0 {
            if is(new.euid) || is(new.uid) {
                permitted = self.bounding | self.inheritable;
            }
            effective = is(new.euid);
        }
        let setid = new.euid != old_uid || new.egid != old_gid;
        if setid {
            out.ambient = 0;
        }
        out.permitted = permitted | out.ambient;
        out.effective = if effective {
            out.permitted
        } else {
            out.ambient
        };
        out.keepcaps = false;
        out.securebits &= !SECURE_KEEP_CAPS;
        let grew = out.permitted & !out.ambient != 0;
        let secure = setid || (!is(new.uid) && (effective || grew));
        (out, secure)
    }

    /// After setuid, setreuid or setresuid changed the uids from `old` to
    /// `new` ([real, effective, saved, fs]): leaving root (every one of
    /// real, effective and saved no longer root) drops the permitted and
    /// effective sets unless keepcaps; the effective uid leaving root
    /// drops the effective set, becoming root again restores it.
    pub fn fix_setuid(&mut self, old: [u32; 4], new: [u32; 4], root: Option<u32>) {
        if self.securebits & SECURE_NO_SETUID_FIXUP != 0 {
            return;
        }
        let is = |id: u32| Some(id) == root;
        if old[..3].iter().any(|&id| is(id)) && !new[..3].iter().any(|&id| is(id)) {
            if !self.keepcaps && self.securebits & SECURE_KEEP_CAPS == 0 {
                self.permitted = 0;
                self.effective = 0;
            }
            self.ambient = 0;
        }
        if is(old[1]) && !is(new[1]) {
            self.effective = 0;
        }
        if !is(old[1]) && is(new[1]) {
            self.effective = self.permitted;
        }
    }

    /// After setfsuid: the file-system capabilities follow the fs uid.
    pub fn fix_setfsuid(&mut self, old_fs: u32, new_fs: u32, root: Option<u32>) {
        if self.securebits & SECURE_NO_SETUID_FIXUP != 0 {
            return;
        }
        let is = |id: u32| Some(id) == root;
        if is(old_fs) && !is(new_fs) {
            self.effective &= !CAP_FS_MASK;
        }
        if !is(old_fs) && is(new_fs) {
            self.effective |= self.permitted & CAP_FS_MASK;
        }
    }

    /// `capset`'s rules (EPERM when broken): the inheritable set may only
    /// gain capabilities that are permitted (or anything in the bounding
    /// set, with CAP_SETPCAP), the permitted set only shrinks, and the
    /// effective set stays within the permitted one. Ambient capabilities
    /// that are no longer both permitted and inheritable go.
    pub fn set(&self, effective: u64, permitted: u64, inheritable: u64) -> Option<Caps> {
        let capped = !self.has(CAP_SETPCAP);
        if (capped && inheritable & !(self.inheritable | self.permitted) != 0)
            || inheritable & !(self.inheritable | self.bounding) != 0
            || permitted & !self.permitted != 0
            || effective & !permitted != 0
        {
            return None;
        }
        Some(Caps {
            effective,
            permitted,
            inheritable,
            ambient: self.ambient & permitted & inheritable,
            ..*self
        })
    }
}

/// Whether thread `t` has capability `cap` in user namespace `ns`: in
/// its own namespace when `cap` is effective; in a namespace below, when
/// its effective uid owns the namespace (or one between) that its own
/// namespace is the parent of (Linux's cap_capable).
pub fn ns_capable(t: &UserThread, ns: &Arc<UserNs>, cap: u32) -> bool {
    let mine = t.process.user_ns.lock().clone();
    let euid = t.creds.lock().euid;
    let mut n = ns.clone();
    loop {
        if Arc::ptr_eq(&n, &mine) {
            return t.caps.lock().has(cap);
        }
        if n.level <= mine.level {
            return false;
        }
        let Some(parent) = n.parent.clone() else {
            return false;
        };
        if Arc::ptr_eq(&parent, &mine) && n.owner == euid {
            return true;
        }
        n = parent;
    }
}

/// Whether thread `t` has `cap` in its own user namespace.
pub fn capable(t: &UserThread, cap: u32) -> bool {
    t.caps.lock().has(cap)
}

/// The kernel uid that is root (uid 0) in `ns`, if one is mapped.
pub fn root_uid(ns: &UserNs) -> Option<u32> {
    ns.to_kernel(Ids::Uid, 0)
}

/// Whether thread `t` has `cap` over an inode owned by `uid`/`gid`:
/// the capability in its own namespace, and both ids mapped there
/// (Linux's capable_wrt_inode_uidgid).
pub fn capable_wrt(t: &UserThread, uid: u32, gid: u32, cap: u32) -> bool {
    let ns = t.process.user_ns.lock().clone();
    ns.inside(Ids::Uid, uid).is_some()
        && ns.inside(Ids::Gid, gid).is_some()
        && ns_capable(t, &ns, cap)
}

/// Whether thread `t` may send signal `sig` to process `p` (Linux's
/// check_kill_permission): its real or effective uid is the target's
/// real or saved uid, it has CAP_KILL over the target's user namespace,
/// or the signal is SIGCONT within its session.
pub fn may_signal(t: &UserThread, p: &super::Process, sig: i32) -> bool {
    if sig == super::signal::signo::SIGCONT && p.sid() == t.process.sid() {
        return true;
    }
    let Some(target) = p
        .threads()
        .first()
        .and_then(|th| th.user().map(|u| u.creds.lock().clone()))
    else {
        return true;
    };
    let me = t.creds.lock().clone();
    if [me.euid, me.uid]
        .iter()
        .any(|&id| id == target.suid || id == target.uid)
    {
        return true;
    }
    let ns = p.user_ns.lock().clone();
    ns_capable(t, &ns, CAP_KILL)
}

/// The calling thread's capability check (false off a user thread).
pub fn current_capable(ns: &Arc<UserNs>, cap: u32) -> bool {
    crate::task::try_current()
        .and_then(|t| t.user().map(|u| ns_capable(u, ns, cap)))
        .unwrap_or(true)
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::*;

    /// capset's subset rules and execve's recomputation.
    pub(crate) fn caps_rules() {
        let full = Caps::full();
        let none = full.set(0, 0, 0).unwrap();
        assert_eq!((none.effective, none.permitted), (0, 0));
        // Nothing comes back once dropped.
        assert_eq!(none.set(0, bit(CAP_CHOWN), 0), None);
        assert_eq!(none.set(0, 0, bit(CAP_CHOWN)), None);
        // Effective within permitted.
        assert_eq!(full.set(bit(1), 0, 0), None);
        let some = full.set(bit(1), bit(1) | bit(2), bit(2)).unwrap();
        let root = Creds::root();
        let user = Creds::of(1000, 1000);
        assert_eq!(
            some.after_exec(0, 0, &root, Some(0)).0.effective,
            CAP_FULL | bit(2)
        );
        assert_eq!(some.after_exec(1000, 1000, &user, Some(0)).0.permitted, 0);
        let mut amb = some;
        amb.ambient = bit(2);
        let (after, secure) = amb.after_exec(1000, 1000, &user, Some(0));
        assert_eq!((after.effective, secure), (bit(2), false));
        // A set-user-ID-root program run by a user: every capability,
        // no ambient ones, a secure exec.
        let suid = Creds {
            euid: 0,
            suid: 0,
            fsuid: 0,
            ..user.clone()
        };
        let (after, secure) = amb.after_exec(1000, 1000, &suid, Some(0));
        assert_eq!(
            (after.effective, after.ambient, secure),
            (CAP_FULL, 0, true)
        );
        // Leaving root drops everything; keepcaps keeps the permitted set.
        let mut c = full;
        c.fix_setuid([0; 4], [1000; 4], Some(0));
        assert_eq!((c.effective, c.permitted), (0, 0));
        let mut c = full;
        c.keepcaps = true;
        c.fix_setuid([0; 4], [1000; 4], Some(0));
        assert_eq!((c.effective, c.permitted), (0, CAP_FULL));
        // Only the effective uid leaving and coming back.
        let mut c = full;
        c.fix_setuid([0; 4], [0, 1000, 0, 1000], Some(0));
        assert_eq!(c.effective, 0);
        c.fix_setuid([0, 1000, 0, 1000], [0; 4], Some(0));
        assert_eq!(c.effective, CAP_FULL);
        let mut c = full;
        c.fix_setfsuid(0, 1000, Some(0));
        assert_eq!(c.effective, CAP_FULL & !CAP_FS_MASK);
        // The set-id rules.
        let u = [1000, 1000, 1000, 1000];
        assert_eq!(change_ids(u, SetId::One(0), false), None);
        assert_eq!(
            change_ids([1000, 0, 0, 0], SetId::One(1000), false),
            Some([1000, 1000, 0, 1000])
        );
        assert_eq!(change_ids([0; 4], SetId::One(1000), true), Some(u));
        assert_eq!(
            change_ids([1000, 0, 0, 0], SetId::Re(KEEP, 1000), false),
            Some([1000, 1000, 0, 1000])
        );
        assert_eq!(
            change_ids([1000, 0, 0, 0], SetId::Re(0, 1000), false),
            Some([0, 1000, 1000, 1000])
        );
        assert_eq!(change_ids(u, SetId::Res(KEEP, 0, KEEP), false), None);
        assert_eq!(change_ids(u, SetId::Fs(0), false), Some(u));
        assert_eq!(
            change_ids([1000, 0, 0, 0], SetId::Fs(0), false),
            Some([1000, 0, 0, 0])
        );
        // Dropping the inheritable bit drops the ambient one.
        assert_eq!(amb.set(bit(1), bit(1) | bit(2), 0).unwrap().ambient, 0);
    }
}
