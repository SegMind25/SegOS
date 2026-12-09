//! Compatibility gaps: what programs asked for that SegOS does not do.
//!
//! Every unknown system call, and every ioctl, prctl option, fcntl command
//! or socket option that a known call turned down as unknown, is counted
//! here with the first program that asked. `/proc/segos-gaps` lists them,
//! so running many programs once shows everything still missing, instead
//! of finding each gap when one program fails.
//!
//! Some refusals are ordinary Linux answers (`ENOTTY` for a terminal ioctl
//! on a pipe, `EINVAL` for an option newer than the kernel): the list is
//! what to look at, not a list of bugs.

use alloc::collections::BTreeMap;
use alloc::string::String;
use core::fmt::Write;

use crate::abi::Errno;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Syscall,
    Ioctl,
    Prctl,
    Fcntl,
    Sockopt,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Syscall => "syscall",
            Kind::Ioctl => "ioctl",
            Kind::Prctl => "prctl",
            Kind::Fcntl => "fcntl",
            Kind::Sockopt => "sockopt",
        }
    }
}

struct Entry {
    count: u64,
    first: String,
}

/// Distinct gaps kept (the first ones; later ones are only counted).
const MAX: usize = 1024;

static GAPS: SpinLock<BTreeMap<(Kind, u64), Entry>> = SpinLock::new(BTreeMap::new());
static DROPPED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Counts one refusal of `key` (a call number, request or option).
pub fn note(kind: Kind, key: u64, program: &str) {
    let mut g = GAPS.lock();
    if let Some(e) = g.get_mut(&(kind, key)) {
        e.count += 1;
        return;
    }
    if g.len() >= MAX {
        DROPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        return;
    }
    g.insert(
        (kind, key),
        Entry {
            count: 1,
            first: program.into(),
        },
    );
}

/// Looks at a finished system call: notes it if the answer means "not
/// supported". `a` are its arguments.
pub fn check(nr: u64, a: [u64; 6], r: &Result<u64, Errno>, program: impl FnOnce() -> String) {
    let Err(e) = r else { return };
    let gap = match (nr, *e) {
        // The C libraries probe these and fall back (rseq, membarrier,
        // clone3): not gaps.
        (334 | 324 | 435, Errno::ENOSYS) => None,
        (_, Errno::ENOSYS) => Some((Kind::Syscall, nr)),
        // Terminal requests on files that are not terminals (isatty and
        // window-size probes): Linux answers ENOTTY as well.
        (16, Errno::ENOTTY) if (a[1] as u32) >> 8 & 0xff == b'T' as u32 => None,
        (16, Errno::ENOTTY | Errno::EINVAL) => Some((Kind::Ioctl, a[1] as u32 as u64)),
        (72, Errno::EINVAL) => Some((Kind::Fcntl, a[1] as u32 as u64)),
        (157, Errno::EINVAL) => Some((Kind::Prctl, a[0] as u32 as u64)),
        // setsockopt / getsockopt: level and option together.
        (54 | 55, Errno::ENOPROTOOPT) => Some((
            Kind::Sockopt,
            (a[1] as u32 as u64) << 32 | a[2] as u32 as u64,
        )),
        _ => None,
    };
    if let Some((kind, key)) = gap {
        note(kind, key, &program());
    }
}

/// `/proc/segos-gaps`: one line per gap, the most frequent first.
pub fn report() -> String {
    let g = GAPS.lock();
    let mut rows: alloc::vec::Vec<_> = g.iter().collect();
    rows.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(b.0)));
    let mut s = String::from("# kind\tkey\tcount\tfirst program\n");
    for ((kind, key), e) in rows {
        let key = match kind {
            Kind::Syscall | Kind::Prctl | Kind::Fcntl => alloc::format!("{key}"),
            Kind::Ioctl => alloc::format!("{key:#x}"),
            Kind::Sockopt => alloc::format!("{}/{}", key >> 32, key & 0xffff_ffff),
        };
        let _ = writeln!(s, "{}\t{key}\t{}\t{}", kind.name(), e.count, e.first);
    }
    let dropped = DROPPED.load(core::sync::atomic::Ordering::Relaxed);
    if dropped > 0 {
        let _ = writeln!(s, "# {dropped} more not kept");
    }
    s
}
