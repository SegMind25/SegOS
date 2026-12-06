//! nsfs: the files `/proc/<pid>/ns/*` lead to. Opening one gives a
//! descriptor that names the namespace itself: `setns` joins it, its
//! inode number is the namespace's (`stat -L` compares namespaces), and
//! the NS_GET_* ioctls walk from it to its owner or parent.

use super::{File, FileType, Inode};
use crate::abi::{Errno, KResult};
use crate::mm::vm::AddressSpace;
use crate::proc::Process;
use crate::proc::clone_flags::*;
use crate::proc::ns::{CgroupNs, Ids, IpcNs, MntNs, NetNs, PidNs, UserNs, UtsNs};
use alloc::sync::Arc;

/// nsfs's device number (Linux mounts it early: `0:4`).
pub const DEV_NSFS: u64 = 0x4;

/// The ioctls on a namespace file (`linux/nsfs.h`).
const NS_GET_USERNS: u32 = 0xb701;
const NS_GET_PARENT: u32 = 0xb702;
const NS_GET_NSTYPE: u32 = 0xb703;
const NS_GET_OWNER_UID: u32 = 0xb704;

/// A namespace of any kind.
#[derive(Clone)]
pub enum Ns {
    User(Arc<UserNs>),
    Pid(Arc<PidNs>),
    Net(Arc<NetNs>),
    Mnt(Arc<MntNs>),
    Uts(Arc<UtsNs>),
    Ipc(Arc<IpcNs>),
    Cgroup(Arc<CgroupNs>),
}

impl Ns {
    pub fn ino(&self) -> u64 {
        match self {
            Ns::User(n) => n.ino,
            Ns::Pid(n) => n.ino,
            Ns::Net(n) => n.ino,
            Ns::Mnt(n) => n.ino,
            Ns::Uts(n) => n.ino,
            Ns::Ipc(n) => n.ino,
            Ns::Cgroup(n) => n.ino,
        }
    }

    /// The name `/proc/<pid>/ns` links show ("uts:[4026531838]").
    pub fn name(&self) -> &'static str {
        match self {
            Ns::User(_) => "user",
            Ns::Pid(_) => "pid",
            Ns::Net(_) => "net",
            Ns::Mnt(_) => "mnt",
            Ns::Uts(_) => "uts",
            Ns::Ipc(_) => "ipc",
            Ns::Cgroup(_) => "cgroup",
        }
    }

    /// Its CLONE_NEW* flag (setns's nstype, NS_GET_NSTYPE).
    pub fn flag(&self) -> u64 {
        match self {
            Ns::User(_) => CLONE_NEWUSER,
            Ns::Pid(_) => CLONE_NEWPID,
            Ns::Net(_) => CLONE_NEWNET,
            Ns::Mnt(_) => CLONE_NEWNS,
            Ns::Uts(_) => CLONE_NEWUTS,
            Ns::Ipc(_) => CLONE_NEWIPC,
            Ns::Cgroup(_) => CLONE_NEWCGROUP,
        }
    }

    /// The user namespace that owns it (for a user namespace, its
    /// parent; None for the initial one).
    pub fn owner(&self) -> Option<Arc<UserNs>> {
        Some(match self {
            Ns::User(n) => return n.parent.clone(),
            Ns::Pid(n) => n.owner.clone(),
            Ns::Net(n) => n.owner.clone(),
            Ns::Mnt(n) => n.owner.clone(),
            Ns::Uts(n) => n.owner.clone(),
            Ns::Ipc(n) => n.owner.clone(),
            Ns::Cgroup(n) => n.owner.clone(),
        })
    }

    pub fn link_text(&self) -> alloc::string::String {
        alloc::format!("{}:[{}]", self.name(), self.ino())
    }
}

/// Whether `ns` is `top` or below it.
pub fn pid_ns_within(top: &Arc<PidNs>, ns: &Arc<PidNs>) -> bool {
    let mut n = Some(ns.clone());
    while let Some(cur) = n {
        if Arc::ptr_eq(&cur, top) {
            return true;
        }
        n = cur.parent.clone();
    }
    false
}

/// An open namespace file.
pub struct NsFile {
    ns: Ns,
}

impl NsFile {
    pub fn create(ns: Ns) -> Arc<dyn Inode> {
        Arc::new(NsFile { ns })
    }

    pub fn ns(&self) -> &Ns {
        &self.ns
    }
}

/// The namespace behind an open file (EINVAL if it is not a namespace
/// file).
pub fn ns_of(inode: &Arc<dyn Inode>) -> KResult<Ns> {
    inode
        .as_any()
        .and_then(|a| a.downcast_ref::<NsFile>())
        .map(|f| f.ns.clone())
        .ok_or(Errno::EINVAL)
}

fn current_process() -> KResult<Arc<Process>> {
    crate::task::current()
        .user()
        .map(|u| u.process.clone())
        .ok_or(Errno::EINVAL)
}

/// A new close-on-exec descriptor for `ns` in the calling process.
fn open_ns(ns: Ns) -> KResult<u64> {
    let p = current_process()?;
    let f = File::new(NsFile::create(ns), crate::abi::open::O_RDONLY);
    let fd = p.files.lock().alloc(0, f, true)?;
    Ok(fd as u64)
}

impl Inode for NsFile {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ns.ino()
    }
    fn dev(&self) -> u64 {
        DEV_NSFS
    }
    fn perm(&self) -> u32 {
        0o444
    }
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn write_at(&self, _off: u64, _data: &[u8]) -> KResult<usize> {
        Err(Errno::EINVAL)
    }
    fn seekable(&self) -> bool {
        false
    }
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
    fn ioctl(&self, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        let p = current_process()?;
        let mine = p.user_ns.lock().clone();
        match req {
            NS_GET_NSTYPE => Ok(self.ns.flag()),
            // The owner, if it is the caller's user namespace or below
            // it (EPERM for one further up).
            NS_GET_USERNS => {
                let owner = self.ns.owner().ok_or(Errno::EPERM)?;
                if !mine.is_ancestor_of(&owner) {
                    return Err(Errno::EPERM);
                }
                open_ns(Ns::User(owner))
            }
            NS_GET_PARENT => match &self.ns {
                Ns::User(n) => {
                    let parent = n.parent.clone().ok_or(Errno::EPERM)?;
                    if !mine.is_ancestor_of(&parent) {
                        return Err(Errno::EPERM);
                    }
                    open_ns(Ns::User(parent))
                }
                Ns::Pid(n) => {
                    let parent = n.parent.clone().ok_or(Errno::EPERM)?;
                    if !pid_ns_within(&p.pid_ns, &parent) {
                        return Err(Errno::EPERM);
                    }
                    open_ns(Ns::Pid(parent))
                }
                _ => Err(Errno::EINVAL),
            },
            NS_GET_OWNER_UID => {
                let Ns::User(_) = &self.ns else {
                    return Err(Errno::EINVAL);
                };
                // Every process runs as kernel uid 0, so that is who
                // created it.
                mm.write(arg, &mine.view(Ids::Uid, 0))?;
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}
