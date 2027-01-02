//! Signal frames of 32-bit programs, as Linux lays them out for i386.
//!
//! There are two: `struct sigframe` for a handler that takes the signal's
//! number and a `sigcontext`, and `struct rt_sigframe` for one that takes
//! (number, siginfo, ucontext) (SA_SIGINFO). The handler returns to the C
//! library's restorer, which calls `sigreturn` or `rt_sigreturn`.

use super::UserThread;
use super::signal::{AltStack, SigAction, SigInfo, signo};
use crate::abi::{Errno, KResult};
use crate::hal::gdt::{USER_CODE32, USER_DATA};
use crate::hal::idt::TrapFrame;
use crate::hal::{fpu, x86};
use crate::mm::vm::AddressSpace;
use alloc::vec::Vec;

const SA_SIGINFO: u64 = 4;

const CONTEXT: usize = 88;
/// The old FPU format and, behind it, the new one.
const FPU_OLD: u64 = 112;
const FPU: u64 = FPU_OLD + fpu::LEGACY as u64;
/// Return address, number, sigcontext, (unused) FPU state, the mask's
/// upper half, (unused) code.
const FRAME: u64 = 4 + 4 + CONTEXT as u64 + FPU + 4 + 8;
/// Return address, number, two pointers, siginfo, ucontext.
const RT_INFO: u64 = 16;
const RT_UC: u64 = RT_INFO + 128;
const UC_CONTEXT: u64 = 4 + 4 + 12;
const RT_FRAME: u64 = RT_UC + UC_CONTEXT + CONTEXT as u64 + 8;

/// `struct sigcontext_32`.
fn context(f: &TrapFrame, u: &UserThread, mask: u64, fpu: u64) -> [u8; CONTEXT] {
    let s = u.segments_now();
    let words = [
        s.gs as u64,
        s.fs as u64,
        s.es as u64,
        s.ds as u64,
        f.rdi,
        f.rsi,
        f.rbp,
        f.rsp,
        f.rbx,
        f.rdx,
        f.rcx,
        f.rax,
        f.vector.min(255),
        f.error_code,
        f.rip,
        f.cs,
        f.rflags,
        f.rsp,
        f.ss,
        fpu,
        mask,
        x86::read_cr2(),
    ];
    let mut b = [0u8; CONTEXT];
    for (to, w) in b.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        to.copy_from_slice(&(w as u32).to_le_bytes());
    }
    b
}

/// A `siginfo` as 32-bit programs have it, from the 64-bit one.
pub fn info32(full: &[u8; 128]) -> [u8; 128] {
    let sig = i32::from_le_bytes(full[0..4].try_into().unwrap());
    let code = i32::from_le_bytes(full[8..12].try_into().unwrap());
    let mut b = [0u8; 128];
    b[..12].copy_from_slice(&full[..12]);
    let fault = matches!(
        sig,
        signo::SIGSEGV | signo::SIGBUS | signo::SIGILL | signo::SIGFPE | signo::SIGTRAP
    );
    if code > 0 && fault {
        b[12..16].copy_from_slice(&full[16..20]); // si_addr
    } else if code > 0 && sig == signo::SIGSYS {
        b[12..16].copy_from_slice(&full[16..20]); // si_call_addr
        b[16..24].copy_from_slice(&full[24..32]); // si_syscall, si_arch
    } else {
        // Two numbers, then a status or a value.
        b[12..20].copy_from_slice(&full[16..24]);
        b[20..24].copy_from_slice(&full[24..28]);
    }
    b
}

/// Builds the frame below `top` and points the thread at the handler.
/// `alt` is what `uc_stack` says.
pub fn setup(
    u: &UserThread,
    frame: &mut TrapFrame,
    sig: i32,
    info: SigInfo,
    act: &SigAction,
    alt: &AltStack,
    old_mask: u64,
    top: u64,
) -> KResult<()> {
    let mm = u.mm();
    let mut now = fpu::State::initial();
    now.save();
    let new = now.for_signal(FPU_OLD as usize);
    // The new format's place is a multiple of 64.
    let new_at = top.checked_sub(new.len() as u64).ok_or(Errno::EFAULT)? & !63;
    let fpu = new_at.checked_sub(FPU_OLD).ok_or(Errno::EFAULT)?;
    let mut old = [0u8; FPU_OLD as usize];
    old[0..2].copy_from_slice(&new[0..2]); // control word
    old[4..6].copy_from_slice(&new[2..4]); // status word
    old[8..12].fill(0xff); // tags
    old[108..110].copy_from_slice(&new[2..4]); // status; magic 0: more follows
    mm.copy_to(fpu, &old)?;
    mm.copy_to(new_at, &new)?;

    let rt = act.flags & SA_SIGINFO != 0;
    let size = if rt { RT_FRAME } else { FRAME };
    // At the handler's entry, esp + 4 is 16-byte aligned.
    let sp = ((fpu.checked_sub(size).ok_or(Errno::EFAULT)? + 4) & !15) - 4;
    let context = context(frame, u, old_mask, fpu);
    let mut b: Vec<u8> = Vec::with_capacity(size as usize);
    let word = |b: &mut Vec<u8>, w: u64| b.extend_from_slice(&(w as u32).to_le_bytes());
    word(&mut b, act.restorer);
    word(&mut b, sig as u64);
    if rt {
        word(&mut b, sp + RT_INFO);
        word(&mut b, sp + RT_UC);
        b.extend_from_slice(&info32(&info.to_bytes(sig)));
        word(
            &mut b,
            (fpu::parts() != 0) as u64 * super::signal::UC_FP_XSTATE,
        ); // uc_flags
        word(&mut b, 0); // uc_link
        for w in alt.to_words(frame.rsp) {
            word(&mut b, w); // uc_stack
        }
        b.extend_from_slice(&context);
        b.extend_from_slice(&old_mask.to_le_bytes());
    } else {
        b.extend_from_slice(&context);
        b.resize(b.len() + FPU as usize, 0);
        word(&mut b, old_mask >> 32);
        b.resize(size as usize, 0);
    }
    debug_assert_eq!(b.len() as u64, size);
    mm.copy_to(sp, &b)?;

    frame.rip = act.handler;
    frame.rsp = sp;
    // (For handlers that take their arguments in registers.)
    frame.rax = sig as u64;
    (frame.rdx, frame.rcx) = if rt {
        (sp + RT_INFO, sp + RT_UC)
    } else {
        (0, 0)
    };
    frame.cs = USER_CODE32 as u64;
    frame.ss = USER_DATA as u64;
    let mut s = u.segments_now();
    (s.ds, s.es) = (USER_DATA, USER_DATA);
    u.set_segments(s);
    Ok(())
}

/// `sigreturn` and, with `rt`, `rt_sigreturn`: puts back the registers;
/// returns the signal mask that was.
pub fn restore(u: &UserThread, frame: &mut TrapFrame, rt: bool) -> KResult<u64> {
    let mm = u.mm();
    // The restorer of the first popped the number as well as its address.
    let sp = frame.rsp.wrapping_sub(if rt { 4 } else { 8 });
    let at = sp + if rt { RT_UC + UC_CONTEXT } else { 8 };
    let mut b = [0u8; CONTEXT];
    mm.copy_from(at, &mut b)?;
    let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()) as u64;
    let mask = if rt {
        let stack = sp + RT_UC + 8;
        let [a, f, s] =
            [mm.read(stack)?, mm.read(stack + 4)?, mm.read(stack + 8)?].map(|v: u32| v as u64);
        let _ = u.sig.altstack.lock().set([a, f, s], frame.rsp);
        mm.read(at + CONTEXT as u64)?
    } else {
        w(20) | (mm.read::<u32>(at + CONTEXT as u64 + FPU)? as u64) << 32
    };
    restore_fpu(&mm, w(19))?;
    frame.rdi = w(4);
    frame.rsi = w(5);
    frame.rbp = w(6);
    frame.rsp = w(7);
    frame.rbx = w(8);
    frame.rdx = w(9);
    frame.rcx = w(10);
    frame.rax = w(11);
    frame.rip = w(14);
    frame.rflags =
        (frame.rflags & !super::signal::FIX_EFLAGS) | (w(16) & super::signal::FIX_EFLAGS) | 0x202;
    let mut s = u.segments_now();
    (s.gs, s.fs) = (w(0) as u16, w(1) as u16);
    (s.es, s.ds) = (w(2) as u16, w(3) as u16);
    u.set_segments(s);
    Ok(mask)
}

fn restore_fpu(mm: &AddressSpace, at: u64) -> KResult<()> {
    if at == 0 {
        return Ok(());
    }
    fpu::State::from_signal(mm, at + FPU_OLD)?.load();
    Ok(())
}
