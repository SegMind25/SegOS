//! cgroup v2: the unified hierarchy, mounted as `cgroup2`.
//!
//! Every process belongs to one cgroup (the root at first; `fork` keeps
//! the parent's). A directory is a cgroup: `mkdir` makes one, `rmdir`
//! removes an empty one, and writing a pid to `cgroup.procs` moves that
//! process. The interface files follow Linux's rules: controllers are
//! offered by the parent (`cgroup.controllers`) and handed down with
//! `cgroup.subtree_control` ("+pids -memory"); a cgroup other than the
//! root holds processes or hands down controllers, never both (EBUSY);
//! `cgroup.events` says whether any process is in the subtree.
//!
//! Controllers: `pids` is enforced (`fork`, `clone` and new threads fail
//! with EAGAIN once a cgroup or an ancestor holds `pids.max` tasks, and
//! `pids.events` counts it).
//!
//! `cpu.max` and `memory.max` are enforced where a thread returns to user
//! mode ([`on_return_to_user`]), when it holds nothing of the kernel's. The
//! CPU time it used since the last time is charged to its cgroup and the
//! ones above; at the quota it sleeps until the period ends (what went
//! over is owed in the next one). `cpu.weight` is kept, and does nothing:
//! the scheduler shares the CPUs evenly.
//!
//! Memory is what the processes have mapped, a shared page in shares
//! (`memory.current`); files in tmpfs and the page cache are not in it.
//! Past `memory.max` the largest process is killed (all of them with
//! `memory.oom.group`), as there is no swap to make room with. Past
//! `memory.high` threads that take more memory are slowed down.
//! To not add everything up on every page fault, a cgroup remembers how
//! many pages it is still from its limit; new pages count down from there.
//!
//! `cgroup.freeze` stops threads at the same place.
//!
//! A cgroup namespace has a root cgroup: `/proc/<pid>/cgroup` and new
//! cgroup2 mounts are relative to it.

use super::{FileType, Inode};
use crate::abi::{Errno, KResult};
use crate::proc::{self, Process};
use crate::sync::{Mutex, SpinLock};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};

/// `st_dev` of cgroup2 files.
pub const DEV_CGROUP: u64 = 0x1b;
/// statfs's f_type.
pub const CGROUP2_SUPER_MAGIC: u64 = 0x6367_7270;

const CPU: u32 = 1;
const MEMORY: u32 = 2;
const PIDS: u32 = 4;
const CONTROLLERS: [(u32, &str); 3] = [(CPU, "cpu"), (MEMORY, "memory"), (PIDS, "pids")];

const MAX: u64 = u64::MAX;

pub struct Cgroup {
    pub name: String,
    parent: Option<Arc<Cgroup>>,
    children: SpinLock<BTreeMap<String, Arc<Cgroup>>>,
    /// Controllers handed down to the children.
    subtree: AtomicU32,
    ino: u64,
    owner: SpinLock<(u32, u32)>,
    pids_max: AtomicU64,
    pids_events: AtomicU64,
    memory_max: AtomicU64,
    memory_high: AtomicU64,
    memory_low: AtomicU64,
    memory_min: AtomicU64,
    /// New pages until memory has to be added up again.
    memory_left: AtomicI64,
    /// memory.events: high, max, oom, oom_kill.
    memory_events: [AtomicU64; 4],
    memory_oom_group: AtomicBool,
    /// cpu.max: quota (MAX: none) and period, in microseconds.
    cpu_max: SpinLock<(u64, u64)>,
    /// CPU time used, in ns.
    cpu_ns: AtomicU64,
    period: SpinLock<Period>,
    freeze: AtomicBool,
    cpu_weight: AtomicU64,
    max_descendants: AtomicU64,
    max_depth: AtomicU64,
    removed: AtomicBool,
}

/// The state of `cpu.max`.
#[derive(Default)]
struct Period {
    /// Monotonic ns.
    start: u64,
    used: u64,
    /// For cpu.stat: periods with a limit, those in which it was reached,
    /// and how long threads slept for it.
    count: u64,
    throttled: u64,
    throttled_ns: u64,
    reached: bool,
}

const HIGH: usize = 0;
const REACHED_MAX: usize = 1;
const OOM: usize = 2;
const OOM_KILL: usize = 3;

static ROOT: SpinLock<Option<Arc<Cgroup>>> = SpinLock::new(None);

/// The root of the hierarchy.
pub fn root() -> Arc<Cgroup> {
    ROOT.lock()
        .get_or_insert_with(|| Cgroup::new(String::new(), None))
        .clone()
}

impl Cgroup {
    fn new(name: String, parent: Option<Arc<Cgroup>>) -> Arc<Cgroup> {
        Arc::new(Cgroup {
            name,
            parent,
            children: SpinLock::new(BTreeMap::new()),
            subtree: AtomicU32::new(0),
            ino: super::new_ino(),
            owner: SpinLock::new((0, 0)),
            pids_max: AtomicU64::new(MAX),
            pids_events: AtomicU64::new(0),
            memory_max: AtomicU64::new(MAX),
            memory_high: AtomicU64::new(MAX),
            memory_low: AtomicU64::new(0),
            memory_min: AtomicU64::new(0),
            memory_left: AtomicI64::new(0),
            memory_events: [const { AtomicU64::new(0) }; 4],
            memory_oom_group: AtomicBool::new(false),
            cpu_max: SpinLock::new((MAX, 100_000)),
            cpu_ns: AtomicU64::new(0),
            period: SpinLock::new(Period::default()),
            freeze: AtomicBool::new(false),
            cpu_weight: AtomicU64::new(100),
            max_descendants: AtomicU64::new(MAX),
            max_depth: AtomicU64::new(MAX),
            removed: AtomicBool::new(false),
        })
    }

    fn is_root(&self) -> bool {
        self.parent.is_none()
    }

    fn depth(&self) -> u64 {
        self.parent.as_ref().map_or(0, |p| p.depth() + 1)
    }

    /// The path from the root, "/" for the root itself.
    pub fn path(&self) -> String {
        match &self.parent {
            None => "/".into(),
            Some(p) if p.is_root() => format!("/{}", self.name),
            Some(p) => format!("{}/{}", p.path(), self.name),
        }
    }

    /// The path as seen from `base` (a cgroup namespace's root): Linux
    /// shows `/..` steps for cgroups outside it.
    pub fn path_from(self: &Arc<Self>, base: &Arc<Cgroup>) -> String {
        let mine = self.path();
        let theirs = base.path();
        if theirs == "/" {
            return mine;
        }
        if mine == theirs {
            return "/".into();
        }
        if let Some(rest) = mine.strip_prefix(&theirs)
            && rest.starts_with('/')
        {
            return rest.into();
        }
        // Up from the base to the common ancestor, then down.
        let a: Vec<&str> = theirs.split('/').filter(|s| !s.is_empty()).collect();
        let b: Vec<&str> = mine.split('/').filter(|s| !s.is_empty()).collect();
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let mut out = String::new();
        for _ in common..a.len() {
            out.push_str("/..");
        }
        for s in &b[common..] {
            out.push('/');
            out.push_str(s);
        }
        if out.is_empty() { "/".into() } else { out }
    }

    /// Whether `self` is `other` or below it.
    fn within(self: &Arc<Self>, other: &Arc<Cgroup>) -> bool {
        let mut c = Some(self.clone());
        while let Some(x) = c {
            if Arc::ptr_eq(&x, other) {
                return true;
            }
            c = x.parent.clone();
        }
        false
    }

    /// Controllers available here: the parent's subtree_control (all of
    /// them at the root).
    fn controllers(&self) -> u32 {
        match &self.parent {
            None => CPU | MEMORY | PIDS,
            Some(p) => p.subtree.load(Ordering::Relaxed),
        }
    }

    fn descendants(&self) -> u64 {
        self.children
            .lock()
            .values()
            .map(|c| 1 + c.descendants())
            .sum()
    }
}

/// The cgroup of process `p`.
pub fn of(p: &Process) -> Arc<Cgroup> {
    p.cgroup.lock().clone()
}

/// Processes in `cg` itself.
fn members(cg: &Arc<Cgroup>) -> Vec<Arc<Process>> {
    proc::all()
        .into_iter()
        .filter(|p| p.exit_status().is_none() && Arc::ptr_eq(&of(p), cg))
        .collect()
}

/// Live processes in `cg` or below.
fn subtree_members(cg: &Arc<Cgroup>) -> Vec<Arc<Process>> {
    proc::all()
        .into_iter()
        .filter(|p| p.exit_status().is_none() && of(p).within(cg))
        .collect()
}

fn tasks_in(cg: &Arc<Cgroup>) -> u64 {
    subtree_members(cg)
        .iter()
        .map(|p| p.thread_count() as u64)
        .sum()
}

/// Before a new task (process or thread) in `cg`: EAGAIN if it or an
/// ancestor is at its `pids.max`.
pub fn charge_task(cg: &Arc<Cgroup>) -> KResult<()> {
    let mut c = Some(cg.clone());
    while let Some(x) = c {
        let max = x.pids_max.load(Ordering::Relaxed);
        if max != MAX && tasks_in(&x) >= max {
            x.pids_events.fetch_add(1, Ordering::Relaxed);
            return Err(Errno::EAGAIN);
        }
        c = x.parent.clone();
    }
    Ok(())
}

/// Moves process `p` into `to` (writing its pid to `cgroup.procs`).
fn migrate(p: &Arc<Process>, to: &Arc<Cgroup>) -> KResult<()> {
    if to.removed.load(Ordering::Relaxed) {
        return Err(Errno::ENOENT);
    }
    if !to.is_root() && to.subtree.load(Ordering::Relaxed) != 0 {
        return Err(Errno::EBUSY);
    }
    *p.cgroup.lock() = to.clone();
    // What it has counts here from now on.
    for x in up(to) {
        x.memory_left.store(0, Ordering::Relaxed);
    }
    Ok(())
}

/// `cg` and its ancestors.
fn up(cg: &Arc<Cgroup>) -> impl Iterator<Item = Arc<Cgroup>> {
    core::iter::successors(Some(cg.clone()), |c| c.parent.clone())
}

// ---- Enforcement ----------------------------------------------------------

/// Before the calling thread returns to user mode, interrupts on: charges
/// what it used, and holds it here while its cgroup is over a limit or
/// frozen. A fatal signal lets it go.
pub fn on_return_to_user() {
    crate::task::sched::with_current(|t| t.user().map(charge));
}

fn charge(u: &crate::proc::UserThread) {
    let ran = u.cpu_ns.load(Ordering::Relaxed);
    let charged = u.cgroup_cpu_ns.load(Ordering::Relaxed);
    let pages = u.try_mm().map_or(0, |mm| mm.take_new_pages());
    if ran == charged && pages == 0 {
        return;
    }
    let charged = u.cgroup_cpu_ns.swap(ran, Ordering::Relaxed);
    let cg = of(&u.process);
    if cg.is_root() {
        cg.cpu_ns
            .fetch_add(ran.saturating_sub(charged), Ordering::Relaxed);
        return;
    }
    let mut until = 0;
    for x in up(&cg) {
        until = until.max(x.charge_cpu(ran.saturating_sub(charged)));
    }
    for x in up(&cg) {
        if !x.charge_memory(pages) {
            return; // this process was killed
        }
    }
    if until != 0 {
        hold(|| crate::time::monotonic_ns() < until);
    }
    // (Asked again after each sleep: the process may have been moved.)
    let frozen = || up(&of(&u.process)).any(|x| x.freeze.load(Ordering::Relaxed));
    if frozen() {
        u.frozen.store(true, Ordering::Relaxed);
        hold(frozen);
        u.frozen.store(false, Ordering::Relaxed);
    }
}

/// The CPU time the exiting thread `u` has not been charged for.
pub fn on_thread_exit(u: &proc::UserThread) {
    let ran = u.cpu_time_ns();
    let charged = u.cgroup_cpu_ns.swap(ran, Ordering::Relaxed);
    for x in up(&of(&u.process)) {
        x.charge_cpu(ran.saturating_sub(charged));
    }
}

/// Sleeps while `cond` holds and the thread is not to be killed.
fn hold(cond: impl Fn() -> bool) {
    while cond() && !proc::signal::kill_pending() {
        let _ = crate::time::sleep_until(crate::time::monotonic_ns() + 5_000_000, false);
    }
}

/// One at a time decides whom to kill.
static KILLING: Mutex<()> = Mutex::new(());

impl Cgroup {
    /// Adds `ns` of CPU time; returns when the thread may go on (0: now).
    fn charge_cpu(&self, ns: u64) -> u64 {
        self.cpu_ns.fetch_add(ns, Ordering::Relaxed);
        let (quota, period) = *self.cpu_max.lock();
        if quota == MAX {
            return 0;
        }
        let (quota, period) = (quota * 1000, period * 1000);
        let now = crate::time::monotonic_ns();
        let mut p = self.period.lock();
        let over = now.saturating_sub(p.start) / period;
        if over > 0 {
            p.used = p.used.saturating_sub(quota.saturating_mul(over));
            p.start += over * period;
            p.count += 1;
            p.reached = false;
        }
        p.used += ns;
        if p.used < quota {
            return 0;
        }
        // Each period pays off one quota.
        let until = p.start + p.used / quota * period;
        if !p.reached {
            p.reached = true;
            p.throttled += 1;
        }
        p.throttled_ns += until.saturating_sub(now);
        until
    }

    /// `pages` more are mapped. False if the calling process was killed
    /// for it.
    fn charge_memory(self: &Arc<Self>, pages: u64) -> bool {
        let max = self.memory_max.load(Ordering::Relaxed);
        let high = self.memory_high.load(Ordering::Relaxed);
        let n = pages as i64;
        if pages == 0
            || (max == MAX && high == MAX)
            || self.memory_left.fetch_sub(n, Ordering::Relaxed) > n
        {
            return true;
        }
        loop {
            if proc::signal::kill_pending() {
                return false;
            }
            let guard = KILLING.lock();
            let now = memory_current(self);
            if now <= max {
                let left = max.min(high.max(now)) - now;
                let slow = now > high;
                // Slowed down every 256 KiB.
                let left = if slow { (max - now).min(1 << 18) } else { left };
                self.memory_left
                    .store((left / 4096).min(i64::MAX as u64) as i64, Ordering::Relaxed);
                drop(guard);
                if slow {
                    self.memory_events[HIGH].fetch_add(1, Ordering::Relaxed);
                    let until = crate::time::monotonic_ns() + 50_000_000;
                    hold(|| crate::time::monotonic_ns() < until);
                }
                return true;
            }
            self.oom_kill(now, max);
            drop(guard);
            if !proc::signal::kill_pending() {
                let _ = crate::time::sleep_until(crate::time::monotonic_ns() + 5_000_000, false);
            }
        }
    }

    /// Kills the largest process of the subtree, unless one is dying.
    fn oom_kill(self: &Arc<Self>, now: u64, max: u64) {
        let mut all = subtree_members(self);
        if all.iter().any(|p| p.oom_killed.load(Ordering::Relaxed)) {
            return;
        }
        self.memory_events[REACHED_MAX].fetch_add(1, Ordering::Relaxed);
        self.memory_events[OOM].fetch_add(1, Ordering::Relaxed);
        if !self.memory_oom_group.load(Ordering::Relaxed) {
            let largest = all
                .iter()
                .max_by_key(|p| memory_of(core::slice::from_ref(p)))
                .cloned();
            all = largest.into_iter().collect();
        }
        for p in all {
            crate::info!(
                "cgroup {}: {} KiB used, {} allowed: killing {}[{}]",
                self.path(),
                now / 1024,
                max / 1024,
                p.name.lock().as_str(),
                p.pid
            );
            p.oom_killed.store(true, Ordering::Relaxed);
            for x in up(&of(&p)) {
                x.memory_events[OOM_KILL].fetch_add(1, Ordering::Relaxed);
            }
            let kill = proc::signal::SigInfo::fault(0x80, 0);
            proc::signal::send(&p, proc::signal::signo::SIGKILL, kill);
        }
    }

    /// The limits of `controllers` go when they are no longer handed down.
    fn forget_limits(&self, controllers: u32) {
        if controllers & CPU != 0 {
            *self.cpu_max.lock() = (MAX, 100_000);
            self.cpu_weight.store(100, Ordering::Relaxed);
        }
        if controllers & MEMORY != 0 {
            self.memory_max.store(MAX, Ordering::Relaxed);
            self.memory_high.store(MAX, Ordering::Relaxed);
            self.memory_low.store(0, Ordering::Relaxed);
            self.memory_min.store(0, Ordering::Relaxed);
            self.memory_oom_group.store(false, Ordering::Relaxed);
        }
        if controllers & PIDS != 0 {
            self.pids_max.store(MAX, Ordering::Relaxed);
        }
    }
}

/// Whether every thread in the subtree has stopped for `cgroup.freeze`
/// (asleep in the kernel is as good: it stops before user mode).
fn frozen(cg: &Arc<Cgroup>) -> bool {
    up(cg).any(|x| x.freeze.load(Ordering::Relaxed))
        && subtree_members(cg)
            .iter()
            .flat_map(|p| p.threads())
            .all(|t| {
                t.user().is_none_or(|u| u.frozen.load(Ordering::Relaxed))
                    || t.state() == crate::task::State::Blocked
            })
}

/// Memory the processes have mapped, in bytes: a page that others have too
/// counts in shares.
fn memory_of(processes: &[Arc<Process>]) -> u64 {
    let mut spaces: Vec<Arc<crate::mm::vm::AddressSpace>> = Vec::new();
    for p in processes {
        let mm = p
            .threads()
            .iter()
            .find_map(|t| t.user().and_then(|u| u.try_mm()));
        if let Some(mm) = mm
            && !spaces.iter().any(|s| Arc::ptr_eq(s, &mm))
        {
            spaces.push(mm);
        }
    }
    spaces.iter().map(|mm| mm.share_bytes()).sum()
}

fn parse_limit(s: &str) -> KResult<u64> {
    let s = s.trim();
    if s == "max" {
        return Ok(MAX);
    }
    s.parse::<u64>().map_err(|_| Errno::EINVAL)
}

/// A limit in bytes, whole pages; "64M" is understood too.
fn parse_bytes(s: &str) -> KResult<u64> {
    let (digits, shift) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 10),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 20),
        Some(b'g' | b'G') => (&s[..s.len() - 1], 30),
        _ => (s, 0),
    };
    let n = parse_limit(digits)?;
    if n == MAX {
        return if shift == 0 {
            Ok(MAX)
        } else {
            Err(Errno::EINVAL)
        };
    }
    Ok(n.checked_mul(1 << shift).ok_or(Errno::EINVAL)? & !4095)
}

fn parse_switch(s: &str) -> KResult<bool> {
    match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(Errno::ERANGE),
    }
}

fn show_limit(v: u64) -> String {
    if v == MAX {
        "max\n".into()
    } else {
        format!("{v}\n")
    }
}

fn names(mask: u32) -> String {
    let v: Vec<&str> = CONTROLLERS
        .iter()
        .filter(|(b, _)| mask & b != 0)
        .map(|(_, n)| *n)
        .collect();
    let mut s = v.join(" ");
    s.push('\n');
    s
}

/// Memory of the processes in the subtree, in bytes.
fn memory_current(cg: &Arc<Cgroup>) -> u64 {
    memory_of(&subtree_members(cg))
}

/// The interface files of `cg`: name and whether it can be written.
fn files(cg: &Cgroup) -> Vec<(&'static str, bool)> {
    let mut v = alloc::vec![
        ("cgroup.controllers", false),
        ("cgroup.events", false),
        ("cgroup.freeze", true),
        ("cgroup.max.depth", true),
        ("cgroup.max.descendants", true),
        ("cgroup.procs", true),
        ("cgroup.stat", false),
        ("cgroup.subtree_control", true),
        ("cgroup.threads", true),
        ("cgroup.type", true),
    ];
    if cg.is_root() {
        v.extend([("cpu.stat", false), ("memory.stat", false)]);
        return v;
    }
    let on = cg.controllers();
    if on & CPU != 0 {
        v.extend([("cpu.max", true), ("cpu.stat", false), ("cpu.weight", true)]);
    } else {
        v.push(("cpu.stat", false));
    }
    if on & MEMORY != 0 {
        v.extend([
            ("memory.current", false),
            ("memory.events", false),
            ("memory.high", true),
            ("memory.low", true),
            ("memory.max", true),
            ("memory.min", true),
            ("memory.oom.group", true),
            ("memory.stat", false),
        ]);
    }
    if on & PIDS != 0 {
        v.extend([
            ("pids.current", false),
            ("pids.events", false),
            ("pids.max", true),
        ]);
    }
    v
}

/// The calling process's view: its cgroup namespace's root.
fn viewer_root() -> Arc<Cgroup> {
    crate::task::try_current()
        .and_then(|t| t.user().map(|u| u.process.cgroup_ns.lock().root.clone()))
        .unwrap_or_else(root)
}

fn read_file(cg: &Arc<Cgroup>, name: &str) -> KResult<String> {
    let viewer_ns =
        crate::task::try_current().and_then(|t| t.user().map(|u| u.process.pid_ns.clone()));
    let nr = |pid: u32| viewer_ns.as_ref().map_or(pid, |ns| ns.nr(pid));
    Ok(match name {
        "cgroup.controllers" => names(cg.controllers()),
        "cgroup.subtree_control" => names(cg.subtree.load(Ordering::Relaxed)),
        "cgroup.procs" => {
            let mut ids: Vec<u32> = members(cg).iter().map(|p| nr(p.pid)).collect();
            ids.retain(|&i| i != 0);
            ids.sort_unstable();
            ids.iter().map(|i| format!("{i}\n")).collect()
        }
        "cgroup.threads" => {
            let mut ids: Vec<u32> = members(cg)
                .iter()
                .flat_map(|p| p.threads())
                .filter_map(|t| t.user().map(|u| nr(u.tid)))
                .filter(|&i| i != 0)
                .collect();
            ids.sort_unstable();
            ids.iter().map(|i| format!("{i}\n")).collect()
        }
        "cgroup.type" => "domain\n".into(),
        "cgroup.events" => format!(
            "populated {}\nfrozen {}\n",
            (!subtree_members(cg).is_empty()) as u32,
            frozen(cg) as u32
        ),
        "cgroup.freeze" => format!("{}\n", cg.freeze.load(Ordering::Relaxed) as u32),
        "cgroup.max.depth" => show_limit(cg.max_depth.load(Ordering::Relaxed)),
        "cgroup.max.descendants" => show_limit(cg.max_descendants.load(Ordering::Relaxed)),
        "cgroup.stat" => format!(
            "nr_descendants {}\nnr_dying_descendants 0\n",
            cg.descendants()
        ),
        "cpu.stat" => {
            let us = cg.cpu_ns.load(Ordering::Relaxed) / 1000;
            let mut s = format!("usage_usec {us}\nuser_usec {us}\nsystem_usec 0\n");
            if !cg.is_root() && cg.controllers() & CPU != 0 {
                let p = cg.period.lock();
                s.push_str(&format!(
                    "nr_periods {}\nnr_throttled {}\nthrottled_usec {}\n",
                    p.count,
                    p.throttled,
                    p.throttled_ns / 1000
                ));
            }
            s
        }
        "cpu.max" => {
            let (q, p) = *cg.cpu_max.lock();
            if q == MAX {
                format!("max {p}\n")
            } else {
                format!("{q} {p}\n")
            }
        }
        "cpu.weight" => format!("{}\n", cg.cpu_weight.load(Ordering::Relaxed)),
        "memory.current" => format!("{}\n", memory_current(cg)),
        "memory.max" => show_limit(cg.memory_max.load(Ordering::Relaxed)),
        "memory.high" => show_limit(cg.memory_high.load(Ordering::Relaxed)),
        "memory.low" => format!("{}\n", cg.memory_low.load(Ordering::Relaxed)),
        "memory.min" => format!("{}\n", cg.memory_min.load(Ordering::Relaxed)),
        "memory.events" => {
            let n = |i: usize| cg.memory_events[i].load(Ordering::Relaxed);
            format!(
                "low 0\nhigh {}\nmax {}\noom {}\noom_kill {}\n",
                n(HIGH),
                n(REACHED_MAX),
                n(OOM),
                n(OOM_KILL)
            )
        }
        "memory.oom.group" => {
            format!("{}\n", cg.memory_oom_group.load(Ordering::Relaxed) as u32)
        }
        "memory.stat" => format!("anon {}\nfile 0\n", memory_current(cg)),
        "pids.current" => format!("{}\n", tasks_in(cg)),
        "pids.max" => show_limit(cg.pids_max.load(Ordering::Relaxed)),
        "pids.events" => format!("max {}\n", cg.pids_events.load(Ordering::Relaxed)),
        _ => return Err(Errno::ENOENT),
    })
}

fn write_file(cg: &Arc<Cgroup>, name: &str, data: &[u8]) -> KResult<usize> {
    let text = core::str::from_utf8(data).map_err(|_| Errno::EINVAL)?;
    let t = text.trim();
    match name {
        "cgroup.procs" | "cgroup.threads" => {
            let me = crate::task::current();
            let mp = &me.user().ok_or(Errno::EPERM)?.process;
            let pid: u32 = t.parse().map_err(|_| Errno::EINVAL)?;
            let target = if pid == 0 {
                mp.clone()
            } else {
                proc::lookup_in(mp, pid).ok_or(Errno::ESRCH)?
            };
            // Within the writer's cgroup namespace.
            if !cg.within(&mp.cgroup_ns.lock().root) {
                return Err(Errno::ENOENT);
            }
            migrate(&target, cg)?;
        }
        "cgroup.subtree_control" => {
            let mut on = cg.subtree.load(Ordering::Relaxed);
            for word in t.split_whitespace() {
                let (add, ctl) = match word.split_at(1) {
                    ("+", c) => (true, c),
                    ("-", c) => (false, c),
                    _ => return Err(Errno::EINVAL),
                };
                let bit = CONTROLLERS
                    .iter()
                    .find(|(_, n)| *n == ctl)
                    .map(|(b, _)| *b)
                    .ok_or(Errno::EINVAL)?;
                if add {
                    if cg.controllers() & bit == 0 {
                        return Err(Errno::ENOENT);
                    }
                    on |= bit;
                } else {
                    // Not while a child hands it down further.
                    if cg
                        .children
                        .lock()
                        .values()
                        .any(|c| c.subtree.load(Ordering::Relaxed) & bit != 0)
                    {
                        return Err(Errno::EBUSY);
                    }
                    on &= !bit;
                }
            }
            // No internal processes below the root.
            if !cg.is_root() && on != 0 && !members(cg).is_empty() {
                return Err(Errno::EBUSY);
            }
            let off = cg.subtree.swap(on, Ordering::Relaxed) & !on;
            for c in cg.children.lock().values() {
                c.forget_limits(off);
            }
        }
        "cgroup.type" => {
            if t != "domain" {
                return Err(Errno::EOPNOTSUPP);
            }
        }
        "cgroup.freeze" => {
            if cg.is_root() {
                return Err(Errno::EOPNOTSUPP);
            }
            cg.freeze.store(parse_switch(t)?, Ordering::Relaxed);
        }
        "cgroup.max.depth" => cg.max_depth.store(parse_limit(t)?, Ordering::Relaxed),
        "cgroup.max.descendants" => cg.max_descendants.store(parse_limit(t)?, Ordering::Relaxed),
        "pids.max" => cg.pids_max.store(parse_limit(t)?, Ordering::Relaxed),
        "memory.max" | "memory.high" => {
            let to = if name == "memory.max" {
                &cg.memory_max
            } else {
                &cg.memory_high
            };
            to.store(parse_bytes(t)?, Ordering::Relaxed);
            cg.memory_left.store(0, Ordering::Relaxed);
            // At once, if it is less than what is used.
            let max = cg.memory_max.load(Ordering::Relaxed);
            let guard = KILLING.lock();
            let now = memory_current(cg);
            if now > max {
                cg.oom_kill(now, max);
            }
            drop(guard);
        }
        "memory.oom.group" => cg
            .memory_oom_group
            .store(parse_switch(t)?, Ordering::Relaxed),
        "memory.low" => cg.memory_low.store(parse_bytes(t)?, Ordering::Relaxed),
        "memory.min" => cg.memory_min.store(parse_bytes(t)?, Ordering::Relaxed),
        "cpu.weight" => {
            let w: u64 = t.parse().map_err(|_| Errno::EINVAL)?;
            if !(1..=10000).contains(&w) {
                return Err(Errno::ERANGE);
            }
            cg.cpu_weight.store(w, Ordering::Relaxed);
        }
        "cpu.max" => {
            let mut it = t.split_whitespace();
            let q = parse_limit(it.next().ok_or(Errno::EINVAL)?)?;
            let mut cm = cg.cpu_max.lock();
            let p = match it.next() {
                Some(p) => p.parse().map_err(|_| Errno::EINVAL)?,
                None => cm.1,
            };
            // Periods of 1 ms to 1 s, quotas of 1 ms at least.
            if !(1000..=1_000_000).contains(&p) || q < 1000 || (q != MAX && q > MAX >> 20) {
                return Err(Errno::EINVAL);
            }
            {
                let mut now = cg.period.lock();
                now.start = crate::time::monotonic_ns();
                now.used = 0;
                now.reached = false;
            }
            *cm = (q, p);
        }
        _ => return Err(Errno::EACCES),
    }
    Ok(data.len())
}

/// A cgroup's directory.
struct Dir {
    cg: Arc<Cgroup>,
    me: Weak<Dir>,
}

/// One interface file of a cgroup.
struct File {
    cg: Arc<Cgroup>,
    name: &'static str,
    writable: bool,
    ino: u64,
}

fn dir(cg: Arc<Cgroup>) -> Arc<dyn Inode> {
    Arc::new_cyclic(|me: &Weak<Dir>| Dir { cg, me: me.clone() })
}

/// The root directory of a new cgroup2 mount: the mounter's cgroup
/// namespace root.
pub fn mount_root() -> Arc<dyn Inode> {
    dir(viewer_root())
}

fn file_ino(cg: &Cgroup, name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    (cg.ino << 20) ^ (h & 0xf_ffff) | 1 << 62
}

impl Inode for Dir {
    fn file_type(&self) -> FileType {
        FileType::Directory
    }
    fn ino(&self) -> u64 {
        self.cg.ino
    }
    fn dev(&self) -> u64 {
        DEV_CGROUP
    }
    fn perm(&self) -> u32 {
        0o755
    }
    fn owner(&self) -> (u32, u32) {
        *self.cg.owner.lock()
    }
    fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
        *self.cg.owner.lock() = (uid, gid);
        Ok(())
    }
    fn nlink(&self) -> u64 {
        2 + self.cg.children.lock().len() as u64
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        self.cg.parent.clone().map(dir)
    }
    fn lookup(&self, name: &str) -> KResult<Arc<dyn Inode>> {
        if let Some(c) = self.cg.children.lock().get(name) {
            return Ok(dir(c.clone()));
        }
        let (n, w) = files(&self.cg)
            .into_iter()
            .find(|(n, _)| *n == name)
            .ok_or(Errno::ENOENT)?;
        Ok(Arc::new(File {
            cg: self.cg.clone(),
            name: n,
            writable: w,
            ino: file_ino(&self.cg, n),
        }))
    }
    fn entries(&self) -> KResult<Vec<(String, Arc<dyn Inode>)>> {
        let mut v: Vec<(String, Arc<dyn Inode>)> = Vec::new();
        for (n, _) in files(&self.cg) {
            v.push((n.to_string(), self.lookup(n)?));
        }
        for (n, c) in self.cg.children.lock().iter() {
            v.push((n.clone(), dir(c.clone())));
        }
        Ok(v)
    }
    fn create(&self, name: &str, ty: FileType, _perm: u32) -> KResult<Arc<dyn Inode>> {
        if ty != FileType::Directory {
            return Err(Errno::EPERM);
        }
        if name.is_empty()
            || name.contains('/')
            || name.contains('.') && files(&self.cg).iter().any(|(n, _)| *n == name)
        {
            return Err(Errno::EINVAL);
        }
        if self.cg.removed.load(Ordering::Relaxed) {
            return Err(Errno::ENOENT);
        }
        // Limits on the hierarchy's shape, from every ancestor.
        let depth = self.cg.depth() + 1;
        let mut a = Some(self.cg.clone());
        while let Some(x) = a {
            let below = depth - x.depth();
            let md = x.max_depth.load(Ordering::Relaxed);
            let mx = x.max_descendants.load(Ordering::Relaxed);
            if (md != MAX && below > md) || (mx != MAX && x.descendants() >= mx) {
                return Err(Errno::EAGAIN);
            }
            a = x.parent.clone();
        }
        let mut kids = self.cg.children.lock();
        if kids.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        let c = Cgroup::new(name.into(), Some(self.cg.clone()));
        *c.owner.lock() = crate::task::try_current()
            .and_then(|t| {
                t.user().map(|u| {
                    let cr = u.creds.lock();
                    (cr.fsuid, cr.fsgid)
                })
            })
            .unwrap_or((0, 0));
        kids.insert(name.into(), c.clone());
        Ok(dir(c))
    }
    fn remove(&self, name: &str, is_dir: bool) -> KResult<()> {
        let mut kids = self.cg.children.lock();
        let Some(c) = kids.get(name).cloned() else {
            return Err(if files(&self.cg).iter().any(|(n, _)| *n == name) {
                Errno::EPERM
            } else {
                Errno::ENOENT
            });
        };
        if !is_dir {
            return Err(Errno::EISDIR);
        }
        if !c.children.lock().is_empty() || !subtree_members(&c).is_empty() {
            return Err(Errno::EBUSY);
        }
        c.removed.store(true, Ordering::Relaxed);
        kids.remove(name);
        Ok(())
    }
    fn is_empty_dir(&self) -> bool {
        self.cg.children.lock().is_empty()
    }
}

impl Inode for File {
    fn file_type(&self) -> FileType {
        FileType::Regular
    }
    fn ino(&self) -> u64 {
        self.ino
    }
    fn dev(&self) -> u64 {
        DEV_CGROUP
    }
    fn perm(&self) -> u32 {
        if self.writable { 0o644 } else { 0o444 }
    }
    fn owner(&self) -> (u32, u32) {
        *self.cg.owner.lock()
    }
    fn set_owner(&self, uid: u32, gid: u32) -> KResult<()> {
        *self.cg.owner.lock() = (uid, gid);
        Ok(())
    }
    fn parent(&self) -> Option<Arc<dyn Inode>> {
        Some(dir(self.cg.clone()))
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> KResult<usize> {
        let data = read_file(&self.cg, self.name)?;
        let data = data.as_bytes();
        let off = (off as usize).min(data.len());
        let n = buf.len().min(data.len() - off);
        buf[..n].copy_from_slice(&data[off..off + n]);
        Ok(n)
    }
    fn write_at(&self, _off: u64, data: &[u8]) -> KResult<usize> {
        if !self.writable {
            return Err(Errno::EACCES);
        }
        write_file(&self.cg, self.name, data)
    }
    fn truncate(&self, _len: u64) -> KResult<()> {
        Ok(())
    }
    fn seekable(&self) -> bool {
        true
    }
}
