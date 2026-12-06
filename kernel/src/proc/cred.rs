//! Capabilities: each thread's effective, permitted, inheritable,
//! bounding and ambient sets, as Linux keeps them.
//!
//! Every process runs as kernel uid 0, so ids never decide anything;
//! capabilities do. A thread has a capability in its own user namespace
//! when the capability is in its effective set; in a namespace below its
//! own it has all of them (it, or someone with its uid, created it).
//! Entering a user namespace (clone or unshare with CLONE_NEWUSER,
//! setns) gives the full set; execve recomputes the sets as Linux does
//! for root, or clears them when uid 0 is not mapped in the namespace.

use super::UserThread;
use super::ns::{Ids, UserNs};
use alloc::sync::Arc;

/// Linux 6.x's highest capability number (CAP_CHECKPOINT_RESTORE).
pub const CAP_LAST_CAP: u32 = 40;
pub const CAP_FULL: u64 = (1 << (CAP_LAST_CAP + 1)) - 1;

pub const CAP_CHOWN: u32 = 0;
pub const CAP_SETPCAP: u32 = 8;
pub const CAP_IPC_OWNER: u32 = 15;
pub const CAP_SYS_CHROOT: u32 = 18;
pub const CAP_SYS_ADMIN: u32 = 21;

pub const fn bit(cap: u32) -> u64 {
    1 << cap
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

    /// The sets after execve of a file without file capabilities, by a
    /// thread that is root in its user namespace (`root`) or not.
    pub fn after_exec(&self, root: bool) -> Caps {
        let mut new = *self;
        new.permitted = if root {
            self.bounding | self.inheritable
        } else {
            0
        } | self.ambient;
        new.effective = if root { new.permitted } else { self.ambient };
        new.keepcaps = false;
        new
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

/// Whether thread `t` has capability `cap` in user namespace `ns`.
pub fn ns_capable(t: &UserThread, ns: &Arc<UserNs>, cap: u32) -> bool {
    let mine = t.process.user_ns.lock().clone();
    if Arc::ptr_eq(&mine, ns) {
        return t.caps.lock().has(cap);
    }
    mine.is_ancestor_of(ns)
}

/// Whether thread `t` has `cap` in its own user namespace.
pub fn capable(t: &UserThread, cap: u32) -> bool {
    t.caps.lock().has(cap)
}

/// Whether uid 0 of `ns` is the kernel uid every process has (so a
/// process there is root, for execve's rules).
pub fn is_root_in(ns: &UserNs) -> bool {
    ns.to_kernel(Ids::Uid, 0) == Some(0)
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
        assert_eq!(some.after_exec(true).effective, CAP_FULL | bit(2));
        assert_eq!(some.after_exec(false).permitted, 0);
        let mut amb = some;
        amb.ambient = bit(2);
        assert_eq!(amb.after_exec(false).effective, bit(2));
        // Dropping the inheritable bit drops the ambient one.
        assert_eq!(amb.set(bit(1), bit(1) | bit(2), 0).unwrap().ambient, 0);
    }
}
