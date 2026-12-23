//! `/proc`: generated files describing the system and its processes, in
//! Linux's formats (programs such as `ps`, `free` and `uptime` parse them).
//!
//! Files are generated afresh on every read, so they always describe the
//! present. `/proc/self` points at the reading process; BusyBox runs its
//! applets by executing `/proc/self/exe`.

use super::{FileType, Inode, Place, path_of};
use crate::abi::{Errno, KResult};
use crate::mm::vm::StartInfo;
use crate::proc::ns::{Ids, PidNs, UserNs};
use crate::proc::{self, Process, RunState};
use crate::task::Task;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::Ordering;

/// Inode numbers: fixed per object, so `stat` and `getcwd` see the same
/// inode every time.
const INO_BASE: u64 = 0xf000_0000_0000_0000;

fn ino_of(pid: u32, item: u64) -> u64 {
    INO_BASE | (pid as u64) << 16 | item
}

/// Owner of the entry numbered `ino`: a process's entries belong to its
/// effective uid and gid, the rest to root.
fn owner_of(ino: u64) -> (u32, u32) {
    let pid = ((ino & !INO_BASE) >> 16) as u32;
    if pid == 0 {
        return (0, 0);
    }
    proc::lookup(pid)
        .and_then(|p| {
            p.threads().first().and_then(|t| {
                t.user().map(|u| {
                    let c = u.creds.lock();
                    (c.euid, c.egid)
                })
            })
        })
        .unwrap_or((0, 0))
}

type Gen = Box<dyn Fn() -> Vec<u8> + Send + Sync>;

/// A read-only file whose contents `gen` produces.
struct GenFile {
    ino: u64,
    perm: u32,
    generate: Gen,
    parent: Weak<dyn Inode>,
}

impl Inode for GenFile {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        super::DEV_PROC
    }
    fn perm(&self) -> u32 {
        self.perm
    }
    fn owner(&self) -> (u32, u32) {
        owner_of(self.ino())
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.parent.upgrade()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let data = (self.generate)();
        let off = (off as usize).min(data.len());
        let n = buf.len().min(data.len() - off);
        buf[..n].copy_from_slice(&data[off..off + n]);
        Ok(n)
    }
    fn write_at(&self, _off: u64, _data: &[u8]) -> KResult<usize> {
        Err(Errno::EACCES)
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Err(Errno::EACCES)
    }
}

type Writer = Box<dyn Fn(u64, &[u8]) -> KResult<usize> + Send + Sync>;

/// A file whose contents `gen` produces and whose writes `write` takes
/// (`uid_map`, `gid_map`, `setgroups`).
struct RwFile {
    ino: u64,
    generate: Gen,
    write: Writer,
    parent: Weak<dyn Inode>,
}

impl Inode for RwFile {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        super::DEV_PROC
    }
    fn perm(&self) -> u32 {
        0o644
    }
    fn owner(&self) -> (u32, u32) {
        owner_of(self.ino())
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.parent.upgrade()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let data = (self.generate)();
        let off = (off as usize).min(data.len());
        let n = buf.len().min(data.len() - off);
        buf[..n].copy_from_slice(&data[off..off + n]);
        Ok(n)
    }
    fn write_at(&self, off: u64, data: &[u8]) -> KResult<usize> {
        (self.write)(off, data)
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Ok(())
    }
}

/// The user namespace of the process making the call.
fn caller_user_ns() -> KResult<Arc<UserNs>> {
    crate::task::current()
        .user()
        .map(|u| u.process.user_ns.lock().clone())
        .ok_or(Errno::EPERM)
}

/// `/proc/<pid>/uid_map` or `gid_map`.
fn id_map(pid: u32, which: Ids, ino: u64, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    Arc::new(RwFile {
        ino,
        generate: Box::new(move || {
            let (Ok(p), Ok(reader)) = (process(pid), caller_user_ns()) else {
                return Vec::new();
            };
            let ns = p.user_ns.lock().clone();
            ns.show_map(which, &reader).into_bytes()
        }),
        write: Box::new(move |off, data| {
            let ns = process(pid)?.user_ns.lock().clone();
            let t = crate::task::current();
            let u = t.user().ok_or(Errno::EPERM)?;
            let c = u.creds.lock().clone();
            let cap = match which {
                Ids::Uid => crate::proc::cred::CAP_SETUID,
                Ids::Gid => crate::proc::cred::CAP_SETGID,
            };
            let privileged = ns
                .parent
                .as_ref()
                .is_some_and(|parent| crate::proc::cred::ns_capable(u, parent, cap));
            ns.write_map(
                which,
                off,
                data,
                &caller_user_ns()?,
                (c.euid, c.egid),
                privileged,
            )
        }),
        parent: Arc::downgrade(parent),
    })
}

/// `/proc/<pid>/setgroups`.
fn setgroups_file(pid: u32, ino: u64, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    Arc::new(RwFile {
        ino,
        generate: Box::new(move || {
            process(pid)
                .map(|p| p.user_ns.lock().show_setgroups().into_bytes())
                .unwrap_or_default()
        }),
        write: Box::new(move |off, data| {
            let ns = process(pid)?.user_ns.lock().clone();
            ns.write_setgroups(off, data, &caller_user_ns()?)
        }),
        parent: Arc::downgrade(parent),
    })
}

/// `/proc/<pid>/oom_score_adj`: how much sooner or later than others the
/// process should go when memory runs out, from -1000 to 1000.
fn oom_file(pid: u32, ino: u64, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    Arc::new(RwFile {
        ino,
        generate: Box::new(move || {
            let adj = process(pid).map(|p| p.oom_adj.lock().0);
            adj.map(|a| format!("{a}\n").into_bytes())
                .unwrap_or_default()
        }),
        write: Box::new(move |_, data| {
            use crate::proc::cred::{CAP_SYS_RESOURCE, capable};
            let text = core::str::from_utf8(data).map_err(|_| Errno::EINVAL)?;
            let to: i32 = text.trim().parse().map_err(|_| Errno::EINVAL)?;
            if !(-1000..=1000).contains(&to) {
                return Err(Errno::EINVAL);
            }
            let me = crate::task::current();
            let may = me.user().is_some_and(|u| capable(u, CAP_SYS_RESOURCE));
            let p = process(pid)?;
            let mut adj = p.oom_adj.lock();
            if to < adj.1 && !may {
                return Err(Errno::EACCES);
            }
            *adj = (to, if may { to } else { adj.1 });
            Ok(data.len())
        }),
        parent: Arc::downgrade(parent),
    })
}

/// `/proc/<pid>/ns`: links naming the process's namespaces. Following
/// one reaches the namespace file itself (as a "magic" link does), which
/// `setns` takes.
fn ns_dir(pid: u32, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    use super::nsfs::{Ns, NsFile};
    GenDir::create(ino_of(pid, 0x23), Arc::downgrade(parent), move |_| {
        let entry = |name: &str, item: u64, f: fn(&Process) -> KResult<Ns>| {
            let ns = process(pid).and_then(|p| f(&p));
            let target = ns.as_ref().map(Ns::link_text).map_err(|e| *e);
            let l: Arc<dyn Inode> = Arc::new(Link {
                ino: ino_of(pid, item),
                target: Box::new(move || target.clone()),
                to: ns.ok().map(|ns| Place {
                    inode: NsFile::create(ns),
                    mnt: 0,
                }),
            });
            (String::from(name), l)
        };
        alloc::vec![
            entry("cgroup", 0x2c, |p| Ok(Ns::Cgroup(
                p.cgroup_ns.lock().clone()
            ))),
            entry("ipc", 0x2b, |p| Ok(Ns::Ipc(p.ipc_ns.lock().clone()))),
            entry("mnt", 0x28, |p| Ok(Ns::Mnt(p.mnt_ns.lock().clone()))),
            entry("net", 0x27, |p| Ok(Ns::Net(p.net_ns.lock().clone()))),
            entry("pid", 0x24, |p| Ok(Ns::Pid(p.pid_ns.clone()))),
            // Unreadable until the namespace's init exists.
            entry("pid_for_children", 0x25, |p| {
                let ns = p.child_pid_ns.lock().clone();
                if ns.reaper() == 0 {
                    return Err(Errno::ENOENT);
                }
                Ok(Ns::Pid(ns))
            }),
            entry("user", 0x26, |p| Ok(Ns::User(p.user_ns.lock().clone()))),
            entry("uts", 0x2a, |p| Ok(Ns::Uts(p.uts_ns.lock().clone()))),
        ]
    })
}

/// A symbolic link whose target `target` computes.
struct Link {
    ino: u64,
    target: Box<dyn Fn() -> KResult<String> + Send + Sync>,
    /// What a lookup through the link reaches whatever its name, as with
    /// Linux's "magic links": for `/proc/<pid>/fd/<n>` the open file itself
    /// (a memfd, a deleted file), for `cwd` and `root` the directory.
    to: Option<Place>,
}

impl Inode for Link {
    fn file_type(&self) -> FileType {
        FileType::Symlink
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        super::DEV_PROC
    }
    fn perm(&self) -> u32 {
        0o777
    }
    fn owner(&self) -> (u32, u32) {
        owner_of(self.ino())
    }
    fn readlink(&self) -> KResult<String> {
        (self.target)()
    }
    fn magic_target(&self) -> Option<Place> {
        self.to.clone()
    }
}

type Entries = Vec<(String, Arc<dyn Inode>)>;
type Lister = Box<dyn Fn(&Arc<dyn Inode>) -> Entries + Send + Sync>;

/// A directory whose entries `list` produces (given the directory itself).
struct GenDir {
    ino: u64,
    parent: Weak<dyn Inode>,
    me: Weak<GenDir>,
    list: Lister,
}

impl GenDir {
    fn create(
        ino: u64,
        parent: Weak<dyn Inode>,
        list: impl Fn(&Arc<dyn Inode>) -> Vec<(String, Arc<dyn Inode>)> + Send + Sync + 'static,
    ) -> Arc<dyn Inode> {
        Arc::new_cyclic(|me: &Weak<GenDir>| GenDir {
            ino,
            parent,
            me: me.clone(),
            list: Box::new(list),
        })
    }

    fn me(&self) -> Arc<dyn Inode> {
        self.me.upgrade().unwrap()
    }
}

impl Inode for GenDir {
    fn file_type(&self) -> FileType {
        FileType::Directory
    }
    /// "." and ".." and the directories in it: Chromium counts its threads
    /// by the links of /proc/self/task.
    fn nlink(&self) -> u64 {
        let list = (self.list)(&self.me());
        let dirs = list
            .iter()
            .filter(|(_, i)| i.file_type() == FileType::Directory);
        2 + dirs.count() as u64
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        super::DEV_PROC
    }
    fn perm(&self) -> u32 {
        0o555
    }
    fn owner(&self) -> (u32, u32) {
        owner_of(self.ino())
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.parent.upgrade()
    }
    fn lookup(&self, name: &str) -> KResult<Arc<dyn Inode>> {
        (self.list)(&self.me())
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, i)| i)
            .ok_or(Errno::ENOENT)
    }
    fn entries(&self) -> KResult<Vec<(String, Arc<dyn Inode>)>> {
        Ok((self.list)(&self.me()))
    }
    fn create(&self, _name: &str, _ty: FileType, _perm: u32) -> KResult<Arc<dyn Inode>> {
        Err(Errno::EACCES)
    }
    fn remove(&self, _name: &str, _dir: bool) -> KResult<()> {
        Err(Errno::EACCES)
    }
    fn writable_dir(&self) -> bool {
        false
    }
}

fn file(
    ino: u64,
    parent: &Arc<dyn Inode>,
    generate: impl Fn() -> String + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    Arc::new(GenFile {
        ino,
        perm: 0o444,
        generate: Box::new(move || generate().into_bytes()),
        parent: Arc::downgrade(parent),
    })
}

fn link(ino: u64, target: impl Fn() -> KResult<String> + Send + Sync + 'static) -> Arc<dyn Inode> {
    Arc::new(Link {
        ino,
        target: Box::new(target),
        to: None,
    })
}

/// `/proc/<pid>/cwd` and `root`: links that lead straight to a directory
/// of the process's, for those who may trace it (others: EACCES).
fn dir_link(pid: u32, ino: u64, get: fn(&Process) -> KResult<Place>) -> Arc<dyn Inode> {
    let dir = process(pid).and_then(|p| {
        let task = crate::task::current();
        let me = task.user().ok_or(Errno::EACCES)?;
        if me.process.pid != pid && !crate::proc::ptrace::may_trace(me, &p) {
            return Err(Errno::EACCES);
        }
        get(&p)
    });
    let target = dir.clone();
    Arc::new(Link {
        ino,
        target: Box::new(move || target.as_ref().map(Place::path).map_err(|e| *e)),
        to: dir.ok(),
    })
}

/// `/proc`, a child of `root`, showing the processes of PID namespace
/// `ns` (the mounter's), numbered as they are there.
pub fn root(root: &Arc<dyn Inode>, ns: Arc<PidNs>) -> Arc<dyn Inode> {
    GenDir::create(INO_BASE | 1, Arc::downgrade(root), move |me| {
        let self_ns = ns.clone();
        let mut v: Vec<(String, Arc<dyn Inode>)> = alloc::vec![
            (
                "self".into(),
                link(INO_BASE | 2, move || {
                    let t = crate::task::current();
                    let nr = t.user().map_or(0, |u| self_ns.nr(u.process.pid));
                    if nr == 0 {
                        return Err(Errno::ENOENT);
                    }
                    Ok(nr.to_string())
                })
            ),
            ("meminfo".into(), file(INO_BASE | 3, me, meminfo)),
            ("uptime".into(), file(INO_BASE | 4, me, uptime)),
            ("loadavg".into(), file(INO_BASE | 5, me, loadavg)),
            ("mounts".into(), file(INO_BASE | 6, me, mounts)),
            ("cpuinfo".into(), file(INO_BASE | 7, me, cpuinfo)),
            ("version".into(), file(INO_BASE | 8, me, version)),
            (
                "segos-gaps".into(),
                file(INO_BASE | 42, me, crate::gaps::report)
            ),
            (
                "filesystems".into(),
                file(INO_BASE | 9, me, || {
                    "nodev\ttmpfs\nnodev\tproc\nnodev\tdevtmpfs\n".into()
                })
            ),
            ("stat".into(), file(INO_BASE | 10, me, stat)),
            ("cmdline".into(), file(INO_BASE | 11, me, || "\n".into())),
            (
                "partitions".into(),
                file(INO_BASE | 40, me, crate::block::proc_partitions)
            ),
            (
                "net".into(),
                GenDir::create(INO_BASE | 12, Arc::downgrade(me), |net| {
                    alloc::vec![
                        (
                            "dev".into(),
                            file(INO_BASE | 13, net, crate::net::iface::proc_dev)
                        ),
                        (
                            "route".into(),
                            file(INO_BASE | 14, net, crate::net::iface::proc_route)
                        ),
                        (
                            "tcp".into(),
                            file(INO_BASE | 15, net, || crate::net::tcp::proc_tcp(false))
                        ),
                        (
                            "tcp6".into(),
                            file(INO_BASE | 43, net, || crate::net::tcp::proc_tcp(true))
                        ),
                        (
                            "if_inet6".into(),
                            file(INO_BASE | 44, net, crate::net::ip6::proc_if_inet6)
                        ),
                        (
                            "pnp".into(),
                            file(INO_BASE | 16, net, crate::net::iface::proc_pnp)
                        ),
                    ]
                })
            ),
            ("sys".into(), sys_dir(me)),
            ("sysvipc".into(), sysvipc_dir(me)),
        ];
        for p in proc::all() {
            let nr = ns.nr(p.pid);
            if nr != 0 {
                v.push((nr.to_string(), pid_dir(p.pid, me, ns.clone())));
            }
        }
        v
    })
}

/// `/proc/sys`: the `kernel` settings programs read (host and domain
/// names, release, SysV shared memory limits), and inotify's limits.
fn sys_dir(proc_dir: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    GenDir::create(INO_BASE | 17, Arc::downgrade(proc_dir), |sys| {
        alloc::vec![
            ("fs".into(), sys_fs_dir(sys)),
            (
                "kernel".into(),
                GenDir::create(INO_BASE | 18, Arc::downgrade(sys), |k| {
                    use crate::ipc::msg::{MSGMAX, MSGMNB, MSGMNI};
                    use crate::ipc::sem::{SEMMNI, SEMMNS, SEMMSL, SEMOPM};
                    use crate::ipc::{SHMALL, SHMMAX, SHMMNI};
                    alloc::vec![
                        ("hostname".into(), uts_file(INO_BASE | 19, k, false)),
                        ("segos_gaming".into(), gaming_file(INO_BASE | 41, k)),
                        ("domainname".into(), uts_file(INO_BASE | 20, k, true)),
                        (
                            "osrelease".into(),
                            file(INO_BASE | 21, k, || format!(
                                "6.6.0-segos-{}\n",
                                crate::VERSION
                            ))
                        ),
                        ("ostype".into(), file(INO_BASE | 22, k, || "Linux\n".into())),
                        (
                            "shmmax".into(),
                            file(INO_BASE | 23, k, || format!("{SHMMAX}\n"))
                        ),
                        (
                            "shmall".into(),
                            file(INO_BASE | 24, k, || format!("{SHMALL}\n"))
                        ),
                        (
                            "shmmni".into(),
                            file(INO_BASE | 25, k, || format!("{SHMMNI}\n"))
                        ),
                        (
                            "sem".into(),
                            file(INO_BASE | 28, k, || format!(
                                "{SEMMSL}\t{SEMMNS}\t{SEMOPM}\t{SEMMNI}\n"
                            ))
                        ),
                        (
                            "msgmax".into(),
                            file(INO_BASE | 29, k, || format!("{MSGMAX}\n"))
                        ),
                        (
                            "msgmnb".into(),
                            file(INO_BASE | 30, k, || format!("{MSGMNB}\n"))
                        ),
                        (
                            "cap_last_cap".into(),
                            file(INO_BASE | 34, k, || format!(
                                "{}\n",
                                crate::proc::cred::CAP_LAST_CAP
                            ))
                        ),
                        (
                            "overflowuid".into(),
                            file(INO_BASE | 45, k, || "65534\n".into())
                        ),
                        (
                            "overflowgid".into(),
                            file(INO_BASE | 46, k, || "65534\n".into())
                        ),
                        (
                            "msgmni".into(),
                            file(INO_BASE | 31, k, || format!("{MSGMNI}\n"))
                        ),
                    ]
                })
            )
        ]
    })
}

/// `/proc/sys/fs`. SegOS limits neither instances nor watches: Linux's
/// usual numbers, for programs that plan by them.
fn sys_fs_dir(sys: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    GenDir::create(INO_BASE | 47, Arc::downgrade(sys), |fs| {
        let inotify = GenDir::create(INO_BASE | 48, Arc::downgrade(fs), |me| {
            let one = |name: &str, ino: u64, n: usize| {
                let ino = INO_BASE | ino;
                (String::from(name), file(ino, me, move || format!("{n}\n")))
            };
            alloc::vec![
                one("max_queued_events", 49, super::event::INOTIFY_MAX_EVENTS),
                one("max_user_instances", 50, 1024),
                one("max_user_watches", 51, 524_288),
            ]
        });
        alloc::vec![("inotify".into(), inotify)]
    })
}

/// `/proc/sys/kernel/hostname` or `domainname`: the caller's UTS
/// namespace's name; a write sets it (up to a newline, at most 64 bytes),
/// with `sethostname`'s permission rule.
fn uts_file(ino: u64, parent: &Arc<dyn Inode>, domain: bool) -> Arc<dyn Inode> {
    Arc::new(RwFile {
        ino,
        generate: Box::new(move || {
            let n = crate::proc::ns::current_uts().names();
            let mut v = if domain { n.domainname } else { n.hostname };
            if let Some(i) = v.iter().position(|&b| b == 0) {
                v.truncate(i);
            }
            v.push(b'\n');
            v
        }),
        write: Box::new(move |off, data| {
            if off != 0 {
                return Ok(data.len());
            }
            let line = data.split(|&b| b == b'\n').next().unwrap_or(&[]);
            let name = &line[..line.len().min(crate::proc::ns::UTS_LEN)];
            crate::proc::ns::current_uts().set(domain, name, &caller_user_ns()?)?;
            Ok(data.len())
        }),
        parent: Arc::downgrade(parent),
    })
}

/// `/proc/sys/kernel/segos_gaming`: 1 while gaming mode is on (see
/// gaming.rs); root writes 1 or 0.
fn gaming_file(ino: u64, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    Arc::new(RwFile {
        ino,
        generate: Box::new(|| {
            if crate::gaming::enabled() {
                b"1\n".to_vec()
            } else {
                b"0\n".to_vec()
            }
        }),
        write: Box::new(|off, data| {
            if off != 0 {
                return Ok(data.len());
            }
            let t = crate::task::current();
            let u = t.user().ok_or(Errno::EPERM)?;
            if !crate::proc::cred::capable(u, crate::proc::cred::CAP_SYS_ADMIN) {
                return Err(Errno::EPERM);
            }
            match data.first() {
                Some(b'1') => crate::gaming::set(true),
                Some(b'0') => crate::gaming::set(false),
                _ => return Err(Errno::EINVAL),
            }
            Ok(data.len())
        }),
        parent: Arc::downgrade(parent),
    })
}

/// `/proc/sysvipc/shm`: the caller's IPC namespace's shared memory
/// segments, in Linux's columns (util-linux `ipcs` reads it).
fn sysvipc_dir(proc_dir: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    GenDir::create(INO_BASE | 26, Arc::downgrade(proc_dir), |d| {
        alloc::vec![
            ("shm".into(), file(INO_BASE | 27, d, sysvipc_shm)),
            ("sem".into(), file(INO_BASE | 32, d, sysvipc_sem)),
            ("msg".into(), file(INO_BASE | 33, d, sysvipc_msg)),
        ]
    })
}

fn sysvipc_shm() -> String {
    let mut out = String::from(
        "       key      shmid perms                  size  cpid  lpid nattch   uid   gid  cuid  cgid      atime      dtime      ctime                   rss                  swap\n",
    );
    let Some(p) = crate::task::current().user().map(|u| u.process.clone()) else {
        return out;
    };
    let ns = p.ipc_ns.lock().clone();
    let caller = crate::ipc::Caller::of(&p);
    let segments = ns.shm.lock().segments();
    for seg in segments {
        let st = crate::ipc::shm::stat(&seg, &caller, &p.pid_ns);
        let rss = seg.size.next_multiple_of(4096);
        let _ = writeln!(
            out,
            "{:10} {:10}  {:4o} {:21} {:5} {:5}  {:5} {:5} {:5} {:5} {:5} {:10} {:10} {:10} {:21} {:21}",
            st.perm.key,
            seg.id,
            st.perm.mode,
            st.segsz,
            st.cpid,
            st.lpid,
            st.nattch,
            st.perm.uid,
            st.perm.gid,
            st.perm.cuid,
            st.perm.cgid,
            st.atime,
            st.dtime,
            st.ctime,
            rss,
            0
        );
    }
    out
}

/// The caller's process, IPC namespace and IPC view, for /proc/sysvipc.
fn ipc_caller() -> Option<(
    Arc<Process>,
    Arc<crate::proc::ns::IpcNs>,
    crate::ipc::Caller,
)> {
    let p = crate::task::current().user().map(|u| u.process.clone())?;
    let ns = p.ipc_ns.lock().clone();
    let caller = crate::ipc::Caller::of(&p);
    Some((p, ns, caller))
}

/// `/proc/sysvipc/sem`, in Linux's columns.
fn sysvipc_sem() -> String {
    let mut out = String::from(
        "       key      semid perms      nsems   uid   gid  cuid  cgid      otime      ctime\n",
    );
    let Some((_, ns, caller)) = ipc_caller() else {
        return out;
    };
    let t = ns.sem.lock();
    for i in 0..=t.max_index() {
        let Ok(set) = t.at_index(i) else { continue };
        let st = crate::ipc::sem::stat(&set, &caller);
        let _ = writeln!(
            out,
            "{:10} {:10}  {:4o} {:10} {:5} {:5} {:5} {:5} {:10} {:10}",
            st.perm.key,
            set.id,
            st.perm.mode,
            st.nsems,
            st.perm.uid,
            st.perm.gid,
            st.perm.cuid,
            st.perm.cgid,
            st.otime,
            st.ctime
        );
    }
    out
}

/// `/proc/sysvipc/msg`, in Linux's columns.
fn sysvipc_msg() -> String {
    let mut out = String::from(
        "       key      msqid perms      cbytes       qnum lspid lrpid   uid   gid  cuid  cgid      stime      rtime      ctime\n",
    );
    let Some((p, ns, caller)) = ipc_caller() else {
        return out;
    };
    let queues = ns.msg.lock().queues();
    for q in queues {
        let st = crate::ipc::msg::stat(&q, &caller, &p.pid_ns);
        let _ = writeln!(
            out,
            "{:10} {:10}  {:4o}  {:10} {:10} {:5} {:5} {:5} {:5} {:5} {:5} {:10} {:10} {:10}",
            st.perm.key,
            q.id,
            st.perm.mode,
            st.cbytes,
            st.qnum,
            st.lspid,
            st.lrpid,
            st.perm.uid,
            st.perm.gid,
            st.perm.cuid,
            st.perm.cgid,
            st.stime,
            st.rtime,
            st.ctime
        );
    }
    out
}

fn meminfo() -> String {
    let total = crate::mm::frame::total_count() * 4;
    let free = crate::mm::frame::free_count() * 4;
    format!(
        "MemTotal:       {total:8} kB\nMemFree:        {free:8} kB\nMemAvailable:   {free:8} kB\n\
         Buffers:               0 kB\nCached:                0 kB\nSwapCached:            0 kB\n\
         Active:                0 kB\nInactive:              0 kB\nSwapTotal:             0 kB\n\
         SwapFree:              0 kB\nShmem:                 0 kB\n"
    )
}

fn uptime() -> String {
    let ms = crate::time::boot_ns() / 1_000_000;
    let idle = ms * crate::hal::percpu::count() as u64;
    format!(
        "{}.{:02} {}.{:02}\n",
        ms / 1000,
        ms % 1000 / 10,
        idle / 1000,
        idle % 1000 / 10
    )
}

fn loadavg() -> String {
    let all = proc::all();
    let last = all.last().map_or(0, |p| p.pid);
    format!("0.00 0.00 0.00 1/{} {last}\n", all.len())
}

/// `/proc/mounts`: the reading process's mount table.
fn mounts() -> String {
    let task = crate::task::current();
    task.user()
        .map(|u| process_mounts(&u.process))
        .unwrap_or_default()
}

/// A path in the mount lists: blanks as octal, for they separate fields.
fn quoted(path: &str) -> String {
    let mut s = String::new();
    for c in path.chars() {
        match c {
            ' ' | '\t' | '\n' | '\\' => s.push_str(&format!("\\{:03o}", c as u32)),
            c => s.push(c),
        }
    }
    s
}

/// `/proc/<pid>/mounts`: the mounts that process sees.
fn process_mounts(p: &Process) -> String {
    let mut s = String::new();
    for (m, path) in super::mount::seen_by(p) {
        s.push_str(&format!(
            "{} {} {} {} 0 0\n",
            quoted(&m.source),
            quoted(&path),
            m.fstype,
            if m.read_only { "ro" } else { "rw" }
        ));
        if m.fstype == "rootfs" {
            // It has the kernel's own /proc in it.
            s.push_str("proc /proc proc rw,nosuid,nodev,noexec 0 0\n");
        }
    }
    s
}

/// `/proc/<pid>/mountinfo`: the same with each mount's id, the one it
/// sits in, its device, and which directory of its file system it shows.
fn process_mountinfo(p: &Process) -> String {
    let mut s = String::new();
    for (m, path) in super::mount::seen_by(p) {
        let dev = m.root.dev();
        let major = (dev >> 8) & 0xfff;
        let minor = (dev & 0xff) | ((dev >> 12) & 0xf_ff00);
        let sub = if m.sub.is_empty() { "/" } else { &m.sub };
        let ro = if m.read_only { "ro" } else { "rw" };
        s.push_str(&format!(
            "{} {} {major}:{minor} {} {} {ro} - {} {} {ro}\n",
            m.id,
            m.parent,
            quoted(sub),
            quoted(&path),
            m.fstype,
            quoted(&m.source),
        ));
    }
    s
}

fn version() -> String {
    format!(
        "Linux version 6.6.0-segos-{v} (SegOS {v}, a kernel written in Rust that speaks Linux) #1 SegOS {v}\n",
        v = crate::VERSION
    )
}

fn cpu_brand() -> String {
    let mut b = Vec::new();
    for leaf in 0x8000_0002u32..=0x8000_0004 {
        let (a, bx, c, d) = crate::hal::x86::cpuid(leaf, 0);
        for r in [a, bx, c, d] {
            b.extend_from_slice(&r.to_le_bytes());
        }
    }
    String::from_utf8_lossy(&b)
        .trim_matches(char::from(0))
        .trim()
        .to_string()
}

fn cpuinfo() -> String {
    let (_, b, c, d) = crate::hal::x86::cpuid(0, 0);
    let mut vendor = Vec::new();
    for r in [b, d, c] {
        vendor.extend_from_slice(&r.to_le_bytes());
    }
    let vendor = String::from_utf8_lossy(&vendor).into_owned();
    let mhz = crate::time::tsc_hz() / 1_000_000;
    let mut s = String::new();
    for cpu in 0..crate::hal::percpu::count() {
        let mhz = crate::cpufreq::current_khz(cpu).map_or(mhz, |k| k as u64 / 1000);
        let _ = write!(
            s,
            "processor\t: {cpu}\nvendor_id\t: {vendor}\nmodel name\t: {}\ncpu MHz\t\t: {mhz}.000\n\
             cpu cores\t: {}\nflags\t\t: fpu tsc msr pae cx8 apic sep cmov pat clflush mmx fxsr sse sse2 syscall nx lm\n\n",
            cpu_brand(),
            crate::hal::percpu::count()
        );
    }
    s
}

fn stat() -> String {
    let jiffies = crate::time::monotonic_ns() / 10_000_000;
    let boot = (crate::time::realtime_ns() - crate::time::boot_ns()) / crate::time::NS_PER_SEC;
    // User, system and idle time, of all processors and of each.
    let cpus: Vec<[u64; 3]> = crate::hal::percpu::all()
        .iter()
        .map(|c| {
            let user = c.user_ns.load(Ordering::Relaxed) / 10_000_000;
            let system = c.kernel_ns.load(Ordering::Relaxed) / 10_000_000;
            [user, system, jiffies.saturating_sub(user + system)]
        })
        .collect();
    let sum = |i: usize| cpus.iter().map(|c| c[i]).sum::<u64>();
    let mut s = format!("cpu  {} 0 {} {} 0 0 0 0 0 0\n", sum(0), sum(1), sum(2));
    for (i, [user, system, idle]) in cpus.iter().enumerate() {
        let _ = writeln!(s, "cpu{i} {user} 0 {system} {idle} 0 0 0 0 0 0");
    }
    let _ = write!(
        s,
        "intr 0\nctxt 0\nbtime {boot}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\n",
        proc::all().len()
    );
    s
}

fn process(pid: u32) -> KResult<Arc<Process>> {
    proc::lookup(pid).ok_or(Errno::ESRCH)
}

/// The state of `p`, with `t` running or asleep.
fn state_char(p: &Process, t: Option<Arc<Task>>) -> char {
    match p.state() {
        RunState::Zombie(_) => 'Z',
        RunState::Stopped { .. } => 'T',
        RunState::Running => match t.map(|t| t.state()) {
            Some(crate::task::State::Running) | Some(crate::task::State::Ready) => 'R',
            _ => 'S',
        },
    }
}

/// `stat` of a process, whose main thread is `t`.
fn pid_stat(p: &Process, t: Option<Arc<Task>>, ns: &PidNs) -> String {
    stat_line(p, t, p.cpu_time_ns(), ns)
}

/// `stat` of the thread `t` of `p`: with the time that it alone has run.
fn thread_stat(p: &Process, t: Option<Arc<Task>>, ns: &PidNs) -> String {
    let ran = t
        .as_ref()
        .and_then(|t| t.user().map(|u| u.cpu_time_ns()))
        .unwrap_or(0);
    stat_line(p, t, ran, ns)
}

fn stat_line(p: &Process, t: Option<Arc<Task>>, ran_ns: u64, ns: &PidNs) -> String {
    let start = p.start_ns / 10_000_000;
    let utime = ran_ns / 10_000_000;
    let tty = p.ctty.lock().as_ref().map_or(0, |t| t.rdev());
    let vsize: u64 = p
        .thread()
        .and_then(|t| t.user().map(|u| u.mm()))
        .map_or(0, |mm| mm.regions().iter().map(|v| v.end - v.start).sum());
    let rss = resident(p);
    format!(
        "{} ({}) {} {} {} {} {tty} -1 4194304 0 0 0 0 {utime} 0 0 0 20 0 {threads} 0 {start} {vsize} {rss} \
         18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
        ns.nr(p.pid),
        p.name.lock().as_str(),
        state_char(p, t),
        ns.nr(p.ppid.load(Ordering::Relaxed)),
        ns.nr(p.pgid()),
        ns.nr(p.sid()),
        threads = p.thread_count().max(1),
    )
}

/// Pages of `p` that are in memory.
fn resident(p: &Process) -> u64 {
    let mm = p.threads().iter().find_map(|t| t.user().map(|u| u.mm()));
    mm.map_or(0, |mm| mm.resident_pages())
}

fn pid_status(p: &Process, t: Option<Arc<Task>>, ns: &PidNs) -> String {
    let state = match state_char(p, t) {
        'R' => "R (running)",
        'T' => "T (stopped)",
        'Z' => "Z (zombie)",
        _ => "S (sleeping)",
    };
    // The main (oldest) thread's restrictions and capabilities.
    let (nnp, seccomp, caps, c) = p
        .threads()
        .first()
        .and_then(|t| {
            t.user().map(|u| {
                (
                    u.no_new_privs.load(Ordering::Relaxed) as u32,
                    u.seccomp_mode.load(Ordering::Relaxed),
                    *u.caps.lock(),
                    u.creds.lock().clone(),
                )
            })
        })
        .unwrap_or((
            0,
            0,
            crate::proc::cred::Caps::full(),
            crate::proc::cred::Creds::root(),
        ));
    // Ids as the reader's user namespace sees them.
    let users = caller_user_ns().unwrap_or_else(|_| UserNs::initial());
    let ids =
        |which: Ids, list: [u32; 4]| list.map(|id| users.view(which, id).to_string()).join("\t");
    let groups: String = c
        .groups
        .iter()
        .map(|&g| format!("{} ", users.view(Ids::Gid, g)))
        .collect();
    format!(
        "Name:\t{}\nUmask:\t{:04o}\nState:\t{state}\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{}\nTracerPid:\t{}\n\
         Uid:\t{}\nGid:\t{}\nGroups:\t{groups}\nVmRSS:\t{} kB\nThreads:\t{}\n\
         CapInh:\t{:016x}\nCapPrm:\t{:016x}\nCapEff:\t{:016x}\nCapBnd:\t{:016x}\n\
         CapAmb:\t{:016x}\nNoNewPrivs:\t{nnp}\nSeccomp:\t{seccomp}\n",
        p.name.lock().as_str(),
        p.fs().umask.load(Ordering::Relaxed),
        ns.nr(p.ppid.load(Ordering::Relaxed)),
        p.thread()
            .and_then(|t| t.user().map(crate::proc::ptrace::tracer_pid))
            .map_or(0, |t| if t == 0 { 0 } else { ns.nr(t) }),
        ids(Ids::Uid, [c.uid, c.euid, c.suid, c.fsuid]),
        ids(Ids::Gid, [c.gid, c.egid, c.sgid, c.fsgid]),
        resident(p) * 4,
        p.thread_count().max(1),
        caps.inheritable,
        caps.permitted,
        caps.effective,
        caps.bounding,
        caps.ambient,
        pid = ns.nr(p.pid),
    )
}

/// `/proc/<pid>/maps`: the address space's regions, as Linux prints them.
fn pid_maps(p: &Process) -> String {
    use crate::abi::mman::{PROT_EXEC, PROT_READ, PROT_WRITE};
    use crate::mm::vm::Kind;
    let Some(mm) = p.threads().iter().find_map(|t| t.user().map(|u| u.mm())) else {
        return String::new();
    };
    let mut out = String::new();
    for v in mm.regions() {
        let bit = |b: u32, c: char| if v.prot & b != 0 { c } else { '-' };
        let (off, ino, name) = match (&v.file, v.kind) {
            (Some((f, off)), _) => (
                *off,
                f.ino(),
                v.path.as_deref().map(String::from).unwrap_or_default(),
            ),
            (None, Kind::Heap) => (0, 0, "[heap]".into()),
            (None, Kind::Stack) => (0, 0, "[stack]".into()),
            _ => (
                0,
                0,
                v.path.as_deref().map(String::from).unwrap_or_default(),
            ),
        };
        let line = format!(
            "{:08x}-{:08x} {}{}{}{} {off:08x} 00:00 {ino}",
            v.start,
            v.end,
            bit(PROT_READ, 'r'),
            bit(PROT_WRITE, 'w'),
            bit(PROT_EXEC, 'x'),
            if v.kind == Kind::Shared { 's' } else { 'p' },
        );
        if name.is_empty() {
            out.push_str(&line);
        } else {
            out.push_str(&format!("{line:<72} {name}"));
        }
        out.push('\n');
    }
    out
}

/// What `/proc/<pid>/fd/<n>` points to.
fn fd_target(f: &super::File) -> String {
    if f.inode.file_type() == FileType::Socket && f.path().is_none() {
        return format!("socket:[{}]", f.inode.ino());
    }
    if let Some(name) = f.inode.anon_name() {
        return format!("anon_inode:{name}");
    }
    match f.inode.file_type() {
        FileType::Fifo => format!("pipe:[{}]", f.inode.ino()),
        FileType::CharDevice if f.path().is_none() => {
            let rdev = f.inode.rdev();
            match rdev {
                0x501 => "/dev/console".into(),
                0x500 => "/dev/tty".into(),
                0x103 => "/dev/null".into(),
                0x502 => "/dev/ptmx".into(),
                _ if (rdev >> 8) & 0xfff == 136 => {
                    format!("/dev/pts/{}", (rdev & 0xff) | ((rdev >> 12) & !0xff))
                }
                _ => format!("/dev/char/{}:{}", (rdev >> 8) & 0xfff, rdev & 0xff),
            }
        }
        _ => f
            .path()
            .map(|p| String::from(&*p))
            .unwrap_or_else(|| path_of(&f.inode)),
    }
}

/// `/proc/<pid>` for the process with kernel id `pid`; ids in it are as
/// `ns` (the mount's PID namespace) numbers them.
fn pid_dir(pid: u32, parent: &Arc<dyn Inode>, ns: Arc<PidNs>) -> Arc<dyn Inode> {
    GenDir::create(ino_of(pid, 1), Arc::downgrade(parent), move |me| {
        let with =
            |f: fn(&Process) -> String| move || process(pid).map(|p| f(&p)).unwrap_or_default();
        let in_ns = |f: fn(&Process, Option<Arc<Task>>, &PidNs) -> String| {
            let ns = ns.clone();
            move || {
                process(pid)
                    .map(|p| f(&p, p.thread(), &ns))
                    .unwrap_or_default()
            }
        };
        alloc::vec![
            ("stat".into(), file(ino_of(pid, 2), me, in_ns(pid_stat))),
            ("status".into(), file(ino_of(pid, 3), me, in_ns(pid_status))),
            (
                "cmdline".into(),
                file(
                    ino_of(pid, 4),
                    me,
                    with(|p| {
                        let mut s = String::new();
                        for a in p.cmdline.lock().iter() {
                            s.push_str(a);
                            s.push('\0');
                        }
                        s
                    })
                )
            ),
            (
                "environ".into(),
                start_file(pid, ino_of(pid, 0x2e), me, |s| s.environ)
            ),
            (
                "auxv".into(),
                start_file(pid, ino_of(pid, 0x2f), me, |s| s.auxv)
            ),
            (
                "comm".into(),
                file(
                    ino_of(pid, 5),
                    me,
                    with(|p| format!("{}\n", p.name.lock().as_str()))
                )
            ),
            (
                "exe".into(),
                link(ino_of(pid, 6), move || Ok(process(pid)?.exe.lock().clone()))
            ),
            ("cwd".into(), dir_link(pid, ino_of(pid, 7), |p| Ok(p.cwd()))),
            (
                "root".into(),
                dir_link(pid, ino_of(pid, 0x3b), |p| {
                    Ok(p.root().unwrap_or_else(super::system_root))
                })
            ),
            ("fd".into(), fd_dir(pid, me)),
            ("task".into(), task_dir(pid, me, ns.clone())),
            ("maps".into(), file(ino_of(pid, 0x10), me, with(pid_maps))),
            (
                "mounts".into(),
                file(ino_of(pid, 0x29), me, with(process_mounts))
            ),
            (
                "mountinfo".into(),
                file(ino_of(pid, 0x3a), me, with(process_mountinfo))
            ),
            (
                "uid_map".into(),
                id_map(pid, Ids::Uid, ino_of(pid, 0x20), me)
            ),
            (
                "gid_map".into(),
                id_map(pid, Ids::Gid, ino_of(pid, 0x21), me)
            ),
            (
                "setgroups".into(),
                setgroups_file(pid, ino_of(pid, 0x22), me)
            ),
            ("oom_score_adj".into(), oom_file(pid, ino_of(pid, 0x3c), me)),
            ("ns".into(), ns_dir(pid, me)),
            ("fdinfo".into(), fdinfo_dir(pid, me)),
            // Its cgroup, as the reader's cgroup namespace sees it.
            (
                "cgroup".into(),
                file(
                    ino_of(pid, 0x2d),
                    me,
                    with(|p| {
                        let base = crate::task::current()
                            .user()
                            .map(|u| u.process.cgroup_ns.lock().root.clone())
                            .unwrap_or_else(crate::fs::cgroup::root);
                        format!("0::{}\n", crate::fs::cgroup::of(p).path_from(&base))
                    })
                )
            ),
        ]
    })
}

/// What the program found on its stack at the start, as it is now: for
/// its owner, and who may trace it.
fn start_file(
    pid: u32,
    ino: u64,
    parent: &Arc<dyn Inode>,
    which: fn(StartInfo) -> core::ops::Range<u64>,
) -> Arc<dyn Inode> {
    Arc::new(GenFile {
        ino,
        perm: 0o400,
        generate: Box::new(move || {
            let me = crate::task::current();
            let mm = process(pid)
                .ok()
                .filter(|p| {
                    me.user()
                        .is_some_and(|u| crate::proc::ptrace::may_trace(u, p))
                })
                .and_then(|p| p.thread().and_then(|t| t.user().and_then(|u| u.try_mm())));
            let Some(mm) = mm else {
                return Vec::new();
            };
            let at = which(mm.start_info());
            let mut data = alloc::vec![0; (at.end - at.start) as usize];
            match mm.copy_from(at.start, &mut data) {
                Ok(()) => data,
                Err(_) => Vec::new(),
            }
        }),
        parent: Arc::downgrade(parent),
    })
}

/// The tids of `p`'s live threads.
fn tids(p: &Process) -> Vec<u32> {
    p.threads()
        .iter()
        .filter_map(|t| t.user().map(|u| u.tid))
        .collect()
}

/// `/proc/<pid>/task`: a directory per thread.
fn task_dir(pid: u32, parent: &Arc<dyn Inode>, ns: Arc<PidNs>) -> Arc<dyn Inode> {
    GenDir::create(ino_of(pid, 9), Arc::downgrade(parent), move |me| {
        let Ok(p) = process(pid) else {
            return Vec::new();
        };
        tids(&p)
            .into_iter()
            .filter(|&tid| ns.nr(tid) != 0)
            .map(|tid| (ns.nr(tid).to_string(), thread_dir(pid, tid, me, ns.clone())))
            .collect()
    })
}

/// `/proc/<pid>/task/<tid>`: the thread's stat, status and comm (the
/// process's, with the thread's id).
fn thread_dir(pid: u32, tid: u32, parent: &Arc<dyn Inode>, ns: Arc<PidNs>) -> Arc<dyn Inode> {
    GenDir::create(ino_of(tid, 10), Arc::downgrade(parent), move |me| {
        let alive = move || {
            process(pid)
                .ok()
                .filter(|p| tids(p).contains(&tid) || tid == pid)
        };
        let thread = move || crate::proc::find_thread(tid);
        let (nr_pid, nr_tid) = (ns.nr(pid), ns.nr(tid));
        let (ns1, ns2) = (ns.clone(), ns.clone());
        let replace_pid = move |text: String| {
            // The first field of stat, and the Pid: line of status.
            if let Some(rest) = text.strip_prefix(&format!("{nr_pid} (")) {
                format!("{nr_tid} ({rest}")
            } else {
                text.replace(
                    &format!("\nPid:\t{nr_pid}\n"),
                    &format!("\nPid:\t{nr_tid}\n"),
                )
            }
        };
        alloc::vec![
            (
                "stat".into(),
                file(ino_of(tid, 11), me, move || alive()
                    .map(|p| replace_pid(thread_stat(&p, thread(), &ns1)))
                    .unwrap_or_default())
            ),
            (
                "status".into(),
                file(ino_of(tid, 12), me, move || alive()
                    .map(|p| replace_pid(pid_status(&p, thread(), &ns2)))
                    .unwrap_or_default())
            ),
            (
                "comm".into(),
                file(ino_of(tid, 13), me, move || alive()
                    .map(|p| {
                        let own = crate::proc::find_thread(tid)
                            .and_then(|t| t.user().and_then(|u| u.comm.lock().clone()));
                        format!("{}\n", own.unwrap_or_else(|| p.name.lock().clone()))
                    })
                    .unwrap_or_default())
            ),
            (
                "syscall".into(),
                file(ino_of(tid, 14), me, move || crate::proc::find_thread(tid)
                    .and_then(|t| t.user().map(|u| crate::proc::ptrace::syscall_line(&t, u)))
                    .unwrap_or_default())
            ),
        ]
    })
}

/// `/proc/<pid>/fdinfo`: a file per descriptor. Once the process is
/// gone, every lookup in it fails with ESRCH (Chromium chroots its
/// sandbox into a dead process's fdinfo for an empty root).
struct FdInfoDir {
    pid: u32,
    parent: Weak<dyn Inode>,
    me: Weak<FdInfoDir>,
}

impl FdInfoDir {
    fn listing(&self) -> KResult<Entries> {
        let p = process(self.pid)?;
        if p.exit_status().is_some() {
            return Err(Errno::ESRCH);
        }
        let me: Arc<dyn Inode> = self.me.upgrade().ok_or(Errno::ESRCH)?;
        let fds = p.files.lock().list();
        Ok(fds
            .into_iter()
            .map(|(fd, f)| {
                let flags = *f.flags.lock();
                let pos = *f.offset.lock();
                let text = format!("pos:\t{pos}\nflags:\t0{flags:o}\nmnt_id:\t0\n");
                (
                    fd.to_string(),
                    file(ino_of(self.pid, 0x8000 + fd as u64), &me, move || {
                        text.clone()
                    }),
                )
            })
            .collect())
    }
}

impl Inode for FdInfoDir {
    fn file_type(&self) -> FileType {
        FileType::Directory
    }
    fn ino(&self) -> u64 {
        ino_of(self.pid, 0x28)
    }
    fn dev(&self) -> u64 {
        super::DEV_PROC
    }
    fn perm(&self) -> u32 {
        0o500
    }
    fn owner(&self) -> (u32, u32) {
        owner_of(self.ino())
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.parent.upgrade()
    }
    fn lookup(&self, name: &str) -> KResult<Arc<dyn Inode>> {
        self.listing()?
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, i)| i)
            .ok_or(Errno::ENOENT)
    }
    fn entries(&self) -> KResult<Vec<(String, Arc<dyn Inode>)>> {
        self.listing()
    }
}

fn fdinfo_dir(pid: u32, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    Arc::new_cyclic(|me| FdInfoDir {
        pid,
        parent: Arc::downgrade(parent),
        me: me.clone(),
    })
}

fn fd_dir(pid: u32, parent: &Arc<dyn Inode>) -> Arc<dyn Inode> {
    GenDir::create(ino_of(pid, 8), Arc::downgrade(parent), move |_| {
        let Ok(p) = process(pid) else {
            return Vec::new();
        };
        let fds = p.files.lock().list();
        fds.into_iter()
            .map(|(fd, f)| {
                let target = fd_target(&f);
                let l: Arc<dyn Inode> = Arc::new(Link {
                    ino: ino_of(pid, 0x100 + fd as u64),
                    target: Box::new(move || Ok(target.clone())),
                    to: Some(f.place()),
                });
                (fd.to_string(), l)
            })
            .collect()
    })
}
