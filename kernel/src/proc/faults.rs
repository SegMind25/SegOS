//! Exceptions in user mode become signals for the program, as on Linux:
//! a page fault the address space cannot resolve is SIGSEGV, an invalid
//! instruction SIGILL, a division by zero SIGFPE.

use super::signal::{self, SigInfo, signo};
use crate::hal::idt::{TrapFrame, vector};
use crate::hal::x86;

/// si_code values (siginfo.h).
const SEGV_MAPERR: i32 = 1;
const SEGV_ACCERR: i32 = 2;
const ILL_ILLOPN: i32 = 2;
const FPE_INTDIV: i32 = 1;
const BUS_ADRALN: i32 = 1;
const SI_KERNEL: i32 = 0x80;

pub fn user_exception(frame: &mut TrapFrame) {
    // CR2 first: a page fault elsewhere would overwrite it once interrupts
    // are on and another thread runs.
    let cr2 = x86::read_cr2();
    x86::enable_interrupts();
    let task = super::current();
    let u = task.user().unwrap();
    u.orig_rax
        .store(u64::MAX, core::sync::atomic::Ordering::Relaxed);
    let (sig, info) = match frame.vector {
        vector::PAGE_FAULT => {
            let write = frame.error_code & 2 != 0;
            let exec = frame.error_code & 16 != 0;
            if u.mm().handle_fault(cr2, write, exec) {
                x86::disable_interrupts();
                return;
            }
            let code = if frame.error_code & 1 != 0 {
                SEGV_ACCERR
            } else {
                SEGV_MAPERR
            };
            (signo::SIGSEGV, SigInfo::fault(code, cr2))
        }
        vector::DIVIDE_ERROR => (signo::SIGFPE, SigInfo::fault(FPE_INTDIV, frame.rip)),
        16 | 19 => (signo::SIGFPE, SigInfo::fault(0, frame.rip)),
        vector::INVALID_OPCODE => (signo::SIGILL, SigInfo::fault(ILL_ILLOPN, frame.rip)),
        // int3: Linux sends it as a plain kernel signal (SI_KERNEL, no
        // address), which is what debuggers expect on x86.
        vector::BREAKPOINT => (signo::SIGTRAP, SigInfo::fault(SI_KERNEL, 0)),
        // A single step (the trap flag): DR6 says why.
        1 => {
            const TRAP_TRACE: i32 = 2;
            (signo::SIGTRAP, SigInfo::fault(TRAP_TRACE, frame.rip))
        }
        17 => (signo::SIGBUS, SigInfo::fault(BUS_ADRALN, frame.rip)),
        _ => (signo::SIGSEGV, SigInfo::fault(SI_KERNEL, 0)),
    };
    let p = &u.process;
    let handled = {
        let act = p.sigactions.lock()[sig as usize - 1];
        act.handler > signal::SIG_IGN
            && u.sig.mask.load(core::sync::atomic::Ordering::Relaxed) & (1 << (sig - 1)) == 0
    };
    if handled && sig == signo::SIGSEGV {
        static SHOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
        if SHOWN.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 20 {
            let place = u
                .mm()
                .regions()
                .into_iter()
                .find(|v| v.start <= frame.rip && frame.rip < v.end)
                .and_then(|v| {
                    v.file.map(|(_, off)| {
                        alloc::format!(
                            " ({}+{:#x})",
                            v.path.as_deref().unwrap_or("?"),
                            frame.rip - v.start + off
                        )
                    })
                })
                .unwrap_or_default();
            crate::debug!(
                "{}[{}]: SIGSEGV (handled) at rip {:#x}{place}, address {cr2:#x}, error {:#x}",
                p.name.lock().as_str(),
                p.pid,
                frame.rip,
                frame.error_code
            );
            if frame.vector == vector::PAGE_FAULT && cr2 < 0x1000 && frame.error_code & 2 != 0 {
                null_write_details(u, frame);
            }
        }
    }
    // A traced thread's trap goes to its tracer first: it is not (yet)
    // killed.
    let traced = u.ptrace.lock().is_some();
    if !handled && !traced {
        crate::info!(
            "{}[{}]: {} at rip {:#x}{} (vector {}, error {:#x}): killed by signal {}",
            p.name.lock().as_str(),
            p.pid,
            crate::hal::idt::exception_name(frame.vector),
            frame.rip,
            if frame.vector == vector::PAGE_FAULT {
                alloc::format!(", address {cr2:#x}")
            } else {
                alloc::string::String::new()
            },
            frame.vector,
            frame.error_code,
            sig
        );
    }
    signal::force(u, sig, info);
    drop(task);
    x86::disable_interrupts();
}

/// A write near address 0 is how programs crash on purpose (Firefox's
/// MOZ_CRASH stores its reason, then writes the source line to address
/// 0): the registers that carry them, the return address, and any text
/// they point to.
fn null_write_details(u: &super::UserThread, frame: &TrapFrame) {
    let mm = u.mm();
    let ret: u64 = mm.read(frame.rsp).unwrap_or(0);
    crate::debug!(
        "  rax {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x}, [rsp] {ret:#x}",
        frame.rax,
        frame.rcx,
        frame.rdx,
        frame.rsi,
        frame.rdi
    );
    for (name, v) in [
        ("rax", frame.rax),
        ("rcx", frame.rcx),
        ("rdx", frame.rdx),
        ("rdi", frame.rdi),
    ] {
        // A pointer to text, or a pointer to a pointer to text.
        for addr in [Some(v), mm.read::<u64>(v).ok()].into_iter().flatten() {
            let Ok(b) = mm.read::<[u8; 160]>(addr) else {
                continue;
            };
            let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            if n >= 6 && b[..n].iter().all(|&c| (0x20..0x7f).contains(&c)) {
                let text = core::str::from_utf8(&b[..n]).unwrap_or("");
                crate::debug!("  {name} -> \"{text}\"");
                break;
            }
        }
    }
}
