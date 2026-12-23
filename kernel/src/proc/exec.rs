//! `execve`: replacing a process's program.
//!
//! Everything that can fail (finding the file, `#!` interpreters, loading
//! the ELF, building the stack) happens in a fresh address space first;
//! only then is the process changed, so a failed `execve` returns an error
//! to an untouched program.

use super::{Process, UserThread, cred, elf, initial_frame, signal};
use crate::abi::{Errno, KResult};
use crate::fs::{self, FileType, Inode};
use crate::hal::gdt::Segments;
use crate::hal::idt::TrapFrame;
use crate::hal::x86;
use crate::mm::vm::AddressSpace;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

/// A program ready to run.
pub struct Prepared {
    pub mm: Arc<AddressSpace>,
    pub entry: u64,
    pub rsp: u64,
    /// The executable's canonical absolute path.
    pub exe: String,
    pub file: Arc<dyn Inode>,
    /// The path the program was started by (its name comes from this, as
    /// on Linux: `execve("/proc/self/exe")` makes a process named "exe").
    pub invoked: String,
    pub argv: Vec<String>,
    /// `SEGOS_STRACE` from the environment (see `Process::trace`).
    pub trace: Option<u32>,
    /// The credentials the program runs with.
    pub creds: cred::Creds,
    pub caps: cred::Caps,
}

const S_ISUID: u32 = 0o4000;
const S_ISGID: u32 = 0o2000;

/// The credentials a thread `t` (None: the kernel starting `/init`) has
/// after executing `file`: set-user-ID and set-group-ID bits apply unless
/// no_new_privs is set or the file's owner or group is not mapped in the
/// thread's user namespace; the saved and file-system ids follow the
/// effective ones; the capabilities are recomputed. Also AT_UID, AT_EUID,
/// AT_GID, AT_EGID (as the thread's namespace sees them) and AT_SECURE.
fn exec_creds(
    t: Option<&UserThread>,
    file: &dyn Inode,
) -> (cred::Creds, cred::Caps, [u32; 4], bool) {
    let Some(t) = t else {
        return (cred::Creds::root(), cred::Caps::full(), [0; 4], false);
    };
    use super::ns::Ids;
    let old = t.creds.lock().clone();
    let caps = *t.caps.lock();
    let ns = t.process.user_ns.lock().clone();
    let mut new = old.clone();
    let (fuid, fgid) = file.owner();
    let mode = file.perm();
    let mapped = ns.inside(Ids::Uid, fuid).is_some() && ns.inside(Ids::Gid, fgid).is_some();
    if mapped && !t.no_new_privs.load(Ordering::Relaxed) {
        if mode & S_ISUID != 0 {
            new.euid = fuid;
        }
        if mode & (S_ISGID | 0o010) == S_ISGID | 0o010 {
            new.egid = fgid;
        }
    }
    (new.suid, new.fsuid) = (new.euid, new.euid);
    (new.sgid, new.fsgid) = (new.egid, new.egid);
    let (caps, secure) = caps.after_exec(old.uid, old.gid, &new, cred::root_uid(&ns));
    let aux = [
        ns.view(Ids::Uid, new.uid),
        ns.view(Ids::Uid, new.euid),
        ns.view(Ids::Gid, new.gid),
        ns.view(Ids::Gid, new.egid),
    ];
    (new, caps, aux, secure)
}

/// Interpreters may themselves be scripts this many times (Linux: 4).
const MAX_INTERP_DEPTH: usize = 4;
/// Longest `#!` line read (Linux: BINPRM_BUF_SIZE).
const MAX_SHEBANG: usize = 256;

/// `len` bytes of a file from `off`, or as many as it has. Through the page
/// cache, where a program's own pages will be needed anyway.
pub(super) fn read_some(inode: &Arc<dyn Inode>, off: u64, len: usize) -> KResult<Vec<u8>> {
    let left = inode.size().saturating_sub(off);
    let mut bytes = alloc::vec![0u8; len.min(left as usize)];
    let mut got = 0;
    while got < bytes.len() {
        match fs::pagecache::read_at(inode, off + got as u64, &mut bytes[got..])? {
            0 => break,
            n => got += n,
        }
    }
    bytes.truncate(got);
    Ok(bytes)
}

/// Parses a `#!interpreter [arg]` line.
fn shebang(bytes: &[u8]) -> Option<(String, Option<String>)> {
    let line = bytes.strip_prefix(b"#!")?;
    let end = line
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(line.len())
        .min(MAX_SHEBANG);
    let line = core::str::from_utf8(&line[..end]).ok()?.trim();
    let (interp, arg) = match line.split_once([' ', '\t']) {
        Some((i, a)) => (i, Some(a.trim().to_string()).filter(|a| !a.is_empty())),
        None => (line, None),
    };
    (!interp.is_empty()).then(|| (interp.to_string(), arg))
}

/// What runs Windows' programs.
const WINDOWS: &str = "/usr/bin/segwin";

/// Whether a file is a Windows program ("MZ", and "PE" where that says).
fn for_windows(inode: &Arc<dyn Inode>, start: &[u8]) -> bool {
    start.starts_with(b"MZ")
        && start.get(0x3c..0x40).is_some_and(|at| {
            let at = u32::from_le_bytes([at[0], at[1], at[2], at[3]]);
            read_some(inode, at as u64, 4).is_ok_and(|b| b == b"PE\0\0")
        })
}

/// fanotify for a file execve opens: the permission marks' verdict on
/// FAN_OPEN_PERM and FAN_OPEN_EXEC_PERM, then FAN_OPEN and FAN_OPEN_EXEC.
fn exec_open(
    cwd: &Arc<dyn Inode>,
    path: &str,
    inode: &Arc<dyn Inode>,
    canonical: &str,
) -> KResult<()> {
    use fs::event::{self, fan_mask::*};
    if !event::watching() {
        return Ok(());
    }
    let dir = fs::lookup_parent(cwd, path).ok().map(|(d, _)| d);
    let object = event::FanObject {
        inode: inode.clone(),
        path: Some(canonical.to_string()),
    };
    event::fanotify_permission(&object, dir.as_ref(), FAN_OPEN_PERM | FAN_OPEN_EXEC_PERM)?;
    event::fanotify_event(&object, dir.as_ref(), FAN_OPEN | FAN_OPEN_EXEC);
    Ok(())
}

/// Finds and loads the program at `path` (from `cwd`), following `#!`,
/// for thread `who` (None: the kernel starting `/init`).
pub fn prepare(
    who: Option<&UserThread>,
    cwd: &Arc<dyn Inode>,
    path: &str,
    mut argv: Vec<String>,
    envp: Vec<String>,
) -> KResult<Prepared> {
    let execfn = path.to_string();
    let mut path = path.to_string();
    for _ in 0..=MAX_INTERP_DEPTH {
        let (inode, canonical) = fs::resolve(cwd, &path, true)?;
        match inode.file_type() {
            FileType::Regular => {}
            FileType::Directory => return Err(Errno::EACCES),
            _ => return Err(Errno::EACCES),
        }
        if inode.perm() & 0o111 == 0 {
            return Err(Errno::EACCES);
        }
        fs::perm::permission(&*inode, fs::perm::MAY_EXEC)?;
        super::landlock::check_file(&canonical, super::landlock::EXECUTE)?;
        exec_open(cwd, &path, &inode, &canonical)?;
        let bytes = read_some(&inode, 0, MAX_SHEBANG)?;
        let windows = for_windows(&inode, &bytes) && fs::lookup(&fs::root(), WINDOWS).is_ok();
        let by = if windows {
            Some((WINDOWS.to_string(), None))
        } else {
            shebang(&bytes)
        };
        if let Some((interp, arg)) = by {
            // argv becomes: interpreter [arg] script original-args...
            let mut new = alloc::vec![interp.clone()];
            new.extend(arg);
            new.push(path.clone());
            new.extend(argv.into_iter().skip(1));
            argv = new;
            path = interp;
            continue;
        }
        let mm = AddressSpace::new()?;
        let mut image = elf::load(&mm, &inode, &canonical)?;
        if let Some(interp) = image.interp.take() {
            // The dynamic linker: found from the root, a regular file.
            let ld = fs::lookup(&fs::root(), &interp).map_err(|e| match e {
                Errno::ENOENT => Errno::ENOENT,
                _ => Errno::ELIBBAD,
            })?;
            if ld.file_type() != FileType::Regular {
                return Err(Errno::ELIBBAD);
            }
            fs::perm::permission(&*ld, fs::perm::MAY_EXEC)?;
            exec_open(&fs::root(), &interp, &ld, &interp)?;
            let (base, entry) = elf::load_interp(&mm, &ld, &interp)?;
            image.interp_base = base;
            image.start = entry;
        }
        mm.init_brk(image.end);
        let argv_refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
        let envp_refs: Vec<&str> = envp.iter().map(|s| s.as_str()).collect();
        let (creds, caps, aux, secure) = exec_creds(who, &*inode);
        let rsp = elf::build_stack(&mm, &image, &execfn, &argv_refs, &envp_refs, aux, secure)?;
        return Ok(Prepared {
            creds,
            caps,
            mm,
            entry: image.start,
            rsp,
            exe: canonical,
            file: inode,
            invoked: execfn,
            argv,
            trace: envp
                .iter()
                .find_map(|e| e.strip_prefix("SEGOS_STRACE="))
                .and_then(|v| v.parse().ok()),
        });
    }
    Err(Errno::ELOOP)
}

/// Names the process after its new program.
pub fn set_identity(p: &Process, img: &Prepared) {
    let base = img.invoked.rsplit('/').next().unwrap_or(&img.invoked);
    let mut name = base.to_string();
    name.truncate(15);
    *p.name.lock() = name;
    *p.exe.lock() = img.exe.clone();
    let old = p.exe_file.lock().replace(img.file.clone());
    drop(old);
    *p.cmdline.lock() = img.argv.clone();
    if let Some(t) = img.trace {
        p.trace.store(t, core::sync::atomic::Ordering::Relaxed);
    }
}

/// `execve` for the calling thread: on success the thread returns to user
/// mode at the new program's entry point through `frame`.
pub fn execve(
    t: &UserThread,
    frame: &mut TrapFrame,
    path: &str,
    argv: Vec<String>,
    envp: Vec<String>,
) -> KResult<()> {
    let cwd = t.process.cwd();
    let img = prepare(Some(t), &cwd, path, argv, envp)?;

    // Point of no return.
    let old = t.replace_mm(img.mm.clone());
    drop(old);
    t.process.files.lock().close_on_exec();
    {
        // Handlers do not survive (their code is gone); ignored stays
        // ignored. The mask and pending signals are kept.
        let mut acts = t.process.sigactions.lock();
        for a in acts.iter_mut() {
            if a.handler != signal::SIG_IGN {
                *a = signal::SigAction::default();
            }
        }
    }
    *t.sig.altstack.lock() = super::signal::AltStack::NONE;
    t.fs_base.store(0, Ordering::Relaxed);
    t.gs_base.store(0, Ordering::Relaxed);
    t.clear_child_tid.store(0, Ordering::Relaxed);
    x86::without_interrupts(|| unsafe {
        x86::wrmsr(x86::msr::FS_BASE, 0);
        x86::wrmsr(x86::msr::KERNEL_GS_BASE, 0);
    });
    t.reset_fpu();
    let small = img.mm.is_32bit();
    t.set_segments(if small {
        Segments::START32
    } else {
        Segments::default()
    });
    t.scratch32.store(0, Ordering::Relaxed);
    t.robust_list.store(0, Ordering::Relaxed);
    *t.caps.lock() = img.caps;
    *t.creds.lock() = img.creds.clone();
    set_identity(&t.process, &img);
    t.release_vfork_parent();
    *frame = initial_frame(img.entry, img.rsp, small);
    Ok(())
}
