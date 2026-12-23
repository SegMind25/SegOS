//! Exceptions: unwinding the stack by the tables in the program's
//! images, for C's `__try`, and for C++ and Rust as MinGW builds them.

use super::pe::image_of;
use super::*;
use std::arch::naked_asm;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*, fence};

/// CONTEXT, by its parts' places.
#[repr(C, align(16))]
#[derive(Clone)]
pub struct Context(pub [u64; 154]);

// Register n is at 0x78 + 8n: rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8...
const REGS: usize = 15;
const RSP: usize = REGS + 4;
const RIP: usize = 31;
const XMM: usize = 0x1a0 / 8;

#[repr(C)]
pub struct Record {
    pub code: u32,
    pub flags: u32,
    next: u64,
    at: u64,
    pub n: u32,
    _pad: u32,
    pub info: [u64; 15],
}

#[repr(C)]
pub struct Dispatch {
    pub pc: u64,
    pub base: u64,
    pub entry: u64,
    frame: u64,
    target: u64,
    pub context: *mut Context,
    handler: u64,
    pub data: u64,
    history: u64,
    scope: u64,
}

impl Record {
    pub fn new(code: u32, at: u64) -> Record {
        Record {
            code,
            flags: 1,
            next: 0,
            at,
            n: 0,
            _pad: 0,
            info: [0; 15],
        }
    }
}

type Handler = unsafe extern "win64" fn(*mut Record, u64, *mut Context, *mut Dispatch) -> i32;

macro_rules! save {
    () => {
        "mov [rax+0x78], rax; mov [rax+0x80], rcx; mov [rax+0x88], rdx; mov [rax+0x90], rbx
         mov [rax+0xa0], rbp; mov [rax+0xa8], rsi; mov [rax+0xb0], rdi; mov [rax+0xb8], r8
         mov [rax+0xc0], r9; mov [rax+0xc8], r10; mov [rax+0xd0], r11; mov [rax+0xd8], r12
         mov [rax+0xe0], r13; mov [rax+0xe8], r14; mov [rax+0xf0], r15
         movups [rax+0x200], xmm6; movups [rax+0x210], xmm7; movups [rax+0x220], xmm8
         movups [rax+0x230], xmm9; movups [rax+0x240], xmm10; movups [rax+0x250], xmm11
         movups [rax+0x260], xmm12; movups [rax+0x270], xmm13; movups [rax+0x280], xmm14
         movups [rax+0x290], xmm15
         stmxcsr [rax+0x34]; mov dword ptr [rax+0x30], 0x10000b"
    };
}

#[unsafe(naked)]
unsafe extern "win64" fn RtlCaptureContext(_to: *mut Context) {
    naked_asm!(
        "mov rax, rcx",
        save!(),
        "lea rdx, [rsp+8]; mov [rax+0x98], rdx; mov rdx, [rsp]; mov [rax+0xf8], rdx; ret"
    )
}

/// Goes on at a context: does not return.
#[unsafe(naked)]
unsafe extern "win64" fn RtlRestoreContext(_c: *mut Context, _r: u64) {
    naked_asm!(
        "mov rax, [rcx+0x98]; sub rax, 8; mov rdx, [rcx+0xf8]; mov [rax], rdx; mov [rcx+0x98], rax
         movups xmm6, [rcx+0x200]; movups xmm7, [rcx+0x210]; movups xmm8, [rcx+0x220]
         movups xmm9, [rcx+0x230]; movups xmm10, [rcx+0x240]; movups xmm11, [rcx+0x250]
         movups xmm12, [rcx+0x260]; movups xmm13, [rcx+0x270]; movups xmm14, [rcx+0x280]
         movups xmm15, [rcx+0x290]
         mov rax, [rcx+0x78]; mov rdx, [rcx+0x88]; mov rbx, [rcx+0x90]; mov rbp, [rcx+0xa0]
         mov rsi, [rcx+0xa8]; mov rdi, [rcx+0xb0]; mov r8, [rcx+0xb8]; mov r9, [rcx+0xc0]
         mov r10, [rcx+0xc8]; mov r11, [rcx+0xd0]; mov r12, [rcx+0xd8]; mov r13, [rcx+0xe0]
         mov r14, [rcx+0xe8]; mov r15, [rcx+0xf0]
         mov rsp, [rcx+0x98]; mov rcx, [rcx+0x80]; ret"
    )
}

#[unsafe(naked)]
pub unsafe extern "win64" fn RaiseException(_code: u32, _flags: u32, _n: u32, _args: *const u64) {
    naked_asm!(
        "sub rsp, 0x508; lea rax, [rsp+0x30]",
        save!(),
        "lea r10, [rsp+0x510]; mov [rax+0x98], r10; mov r10, [rsp+0x508]; mov [rax+0xf8], r10
         mov [rsp+0x20], rax; call {f}; add rsp, 0x508; ret",
        f = sym raise
    )
}

#[unsafe(naked)]
pub unsafe extern "win64" fn RtlUnwindEx(
    _f: u64,
    _ip: u64,
    _r: *mut Record,
    _v: u64,
    _c: u64,
    _h: u64,
) {
    naked_asm!(
        "sub rsp, 0x508; lea rax, [rsp+0x30]",
        save!(),
        "lea r10, [rsp+0x510]; mov [rax+0x98], r10; mov r10, [rsp+0x508]; mov [rax+0xf8], r10
         mov [rsp+0x20], rax; call {f}; ud2",
        f = sym unwind_to
    )
}

unsafe fn rd<T: Copy>(at: u64) -> T {
    (at as *const T).read_unaligned()
}

/// The unwind table's entry for `pc`, and its image's base.
unsafe fn entry(pc: u64) -> Option<(u64, u64)> {
    let i = image_of(pc)?;
    let (table, len) = i.unwind;
    let rva = (pc - i.base) as u32;
    let (mut lo, mut hi) = (0, len as u64 / 12);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let e = table + 12 * mid;
        if rva < rd::<u32>(e) {
            hi = mid;
        } else if rva >= rd::<u32>(e + 4) {
            lo = mid + 1;
        } else {
            return Some((e, i.base));
        }
    }
    None
}

/// Undoes one function's frame. Its handler (of `kind` 1 or 2) and that
/// one's data, and the frame.
unsafe fn unwind(kind: u8, base: u64, pc: u64, mut e: u64, c: &mut Context) -> (u64, u64, u64) {
    let mut into = pc - base - rd::<u32>(e) as u64;
    let r = |n: u8| REGS + n as usize;
    let mut frame = None;
    let mut found = None;
    loop {
        let info = base + rd::<u32>(e + 8) as u64;
        let (flags, prolog) = (rd::<u8>(info) >> 3, rd::<u8>(info + 1) as u64);
        let n = rd::<u8>(info + 2) as u64;
        let fp = rd::<u8>(info + 3);
        let code = |i: u64| rd::<u16>(info + 4 + 2 * i);
        let set = |i: u64| code(i) >> 8 & 0xf == 3 && (code(i) & 0xff) as u64 <= into;
        let first = frame.is_none();
        let f = *frame.get_or_insert_with(|| {
            if fp & 0xf != 0 && (into >= prolog || (0..n).any(set)) {
                c.0[r(fp & 0xf)].wrapping_sub((fp >> 4) as u64 * 16)
            } else {
                c.0[RSP]
            }
        });
        let after = info + 4 + 2 * ((n + 1) & !1);
        if first && flags & kind != 0 && into >= prolog {
            found = Some((base + rd::<u32>(after) as u64, after + 4));
        }
        let mut i = 0;
        while i < n {
            let (k, from) = (code(i), i);
            let (at, op, x) = ((k & 0xff) as u64, k >> 8 & 0xf, (k >> 12) as u8);
            let wide = |i: u64| code(i + 1) as u64 | (code(i + 2) as u64) << 16;
            i += match op {
                1 => 2 + (x != 0) as u64,
                4 | 8 => 2,
                5 | 9 => 3,
                _ => 1,
            };
            if at > into {
                continue;
            }
            match op {
                0 => {
                    c.0[r(x)] = rd(c.0[RSP]);
                    c.0[RSP] += 8;
                }
                1 if x == 0 => c.0[RSP] += code(from + 1) as u64 * 8,
                1 => c.0[RSP] += wide(from),
                2 => c.0[RSP] += x as u64 * 8 + 8,
                3 => c.0[RSP] = c.0[r(fp & 0xf)].wrapping_sub((fp >> 4) as u64 * 16),
                4 => c.0[r(x)] = rd(f + code(from + 1) as u64 * 8),
                5 => c.0[r(x)] = rd(f + wide(from)),
                8 | 9 => {
                    let at = if op == 8 {
                        code(from + 1) as u64 * 16
                    } else {
                        wide(from)
                    };
                    let to = XMM + 2 * x as usize;
                    (c.0[to], c.0[to + 1]) = (rd(f + at), rd(f + at + 8));
                }
                10 => {
                    let sp = c.0[RSP] + x as u64 * 8;
                    (c.0[RIP], c.0[RSP]) = (rd(sp), rd(sp + 24));
                    let (h, d) = found.unwrap_or_default();
                    return (h, d, f);
                }
                _ => {}
            }
        }
        if flags & 4 == 0 {
            break;
        }
        // The rest of the frame is another entry's.
        e = after;
        into = u64::MAX;
    }
    c.0[RIP] = rd(c.0[RSP]);
    c.0[RSP] += 8;
    let (h, d) = found.unwrap_or_default();
    (h, d, frame.unwrap_or(0))
}

/// Undoes a frame without an entry: one that only called.
unsafe fn leaf(c: &mut Context) {
    c.0[RIP] = rd(c.0[RSP]);
    c.0[RSP] += 8;
}

/// What programs asked to be told of every exception, and the last resort.
static VECTORED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static LAST: AtomicU64 = AtomicU64::new(0);

type Filter = unsafe extern "win64" fn(*const [u64; 2]) -> i32;

unsafe extern "win64" fn raise(code: u32, flags: u32, n: u32, args: *const u64, c: *mut Context) {
    let mut r = Record {
        code,
        flags: flags & 1,
        next: 0,
        at: (*c).0[RIP],
        n: n.min(15),
        _pad: 0,
        info: [0; 15],
    };
    if !args.is_null() {
        for i in 0..r.n as usize {
            r.info[i] = *args.add(i);
        }
    }
    dispatch(&mut r, c);
}

thread_local! {
    /// Where the program was when it called a function here that calls it
    /// back: an exception may have to go up through both.
    static BRIDGES: std::cell::RefCell<Vec<Context>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// From a stack position in our own code to the program's next frame.
fn over(at: &mut Context) -> bool {
    BRIDGES.with_borrow(|v| match v.iter().rev().find(|b| b.0[RSP] > at.0[RSP]) {
        Some(b) => {
            *at = b.clone();
            true
        }
        None => false,
    })
}

unsafe extern "win64" fn enter(back: *mut u64, c: *mut Context) {
    let mut c = (*c).clone();
    (c.0[RSP], c.0[RIP]) = (back as u64 + 8, *back);
    BRIDGES.with_borrow_mut(|v| v.push(c));
    *back = returned as *const () as u64;
}

unsafe extern "win64" fn leave(sp: u64) -> u64 {
    BRIDGES.with_borrow_mut(|v| {
        loop {
            match v.pop() {
                Some(b) if b.0[RSP] == sp => return b.0[RIP],
                Some(_) => {}
                None => stop("its stack is damaged"),
            }
        }
    })
}

/// Before the function in rax: notes where it was called from.
#[unsafe(naked)]
unsafe extern "win64" fn noted() {
    naked_asm!(
        "sub rsp, 0x578; mov [rsp+0x518], rax; lea rax, [rsp+0x40]",
        save!(),
        "movups [rsp+0x520], xmm0; movups [rsp+0x530], xmm1; movups [rsp+0x540], xmm2
         movups [rsp+0x550], xmm3
         lea rcx, [rsp+0x578]; mov rdx, rax; call {enter}
         movups xmm0, [rsp+0x520]; movups xmm1, [rsp+0x530]; movups xmm2, [rsp+0x540]
         movups xmm3, [rsp+0x550]
         mov rcx, [rsp+0xc0]; mov rdx, [rsp+0xc8]; mov r8, [rsp+0xf8]; mov r9, [rsp+0x100]
         mov rax, [rsp+0x518]; add rsp, 0x578; jmp rax",
        enter = sym enter
    )
}

/// Where such a function returns to; it goes on to its caller.
#[unsafe(naked)]
unsafe extern "win64" fn returned() {
    naked_asm!(
        "mov rcx, rsp; sub rsp, 0x40; mov [rsp+0x20], rax; movups [rsp+0x30], xmm0
         call {leave}
         mov r11, rax; mov rax, [rsp+0x20]; movups xmm0, [rsp+0x30]; add rsp, 0x40; jmp r11",
        leave = sym leave
    )
}

/// The functions that call the program back.
pub const CALL_BACK: &str = "DispatchMessageW DispatchMessageA SendMessageW SendMessageA SendDlgItemMessageW \
    SendDlgItemMessageA SendMessageTimeoutW SendMessageTimeoutA CallWindowProcW CallWindowProcA DefWindowProcW \
    DefWindowProcA DefDlgProcW DefDlgProcA DefSubclassProc CreateWindowExW CreateWindowExA DestroyWindow SetWindowPos \
    MoveWindow ShowWindow UpdateWindow RedrawWindow SetFocus SetWindowTextW SetWindowTextA GetMessageW GetMessageA \
    PeekMessageW PeekMessageA DialogBoxParamW DialogBoxParamA DialogBoxIndirectParamW DialogBoxIndirectParamA \
    CreateDialogParamW CreateDialogParamA CreateDialogIndirectParamW CreateDialogIndirectParamA IsDialogMessageW \
    IsDialogMessageA TrackPopupMenu TrackPopupMenuEx MessageBoxW MessageBoxA EnumWindows EnumChildWindows \
    EnumThreadWindows EnumFontFamiliesExW EnumFontFamiliesW EndPaint BeginPaint InitOnceExecuteOnce qsort bsearch \
    _CxxThrowException SetActiveWindow SetForegroundWindow EnableWindow GetOpenFileNameW GetSaveFileNameW";

/// `f`, with its caller noted first.
pub fn bridge(f: usize) -> usize {
    // mov rax, f; mov r11, noted; jmp r11
    let mut code = vec![0x48, 0xb8];
    code.extend((f as u64).to_le_bytes());
    code.extend([0x49, 0xbb]);
    code.extend((noted as *const () as u64).to_le_bytes());
    code.extend([0x41, 0xff, 0xe3]);
    match pe::code(&code) {
        0 => f,
        at => at as usize,
    }
}

/// Finds who handles an exception. Returns if the program goes on where
/// it was.
unsafe fn dispatch(r: &mut Record, c: *mut Context) {
    // The handlers' own unwinding goes up past here.
    let sp = (*c).0[RSP];
    BRIDGES.with_borrow_mut(|v| v.push((*c).clone()));
    dispatch_to(r, c);
    BRIDGES.with_borrow_mut(|v| {
        if let Some(i) = v.iter().rposition(|b| b.0[RSP] == sp) {
            v.truncate(i);
        }
    });
}

unsafe fn dispatch_to(r: &mut Record, c: *mut Context) {
    let both = [r as *mut Record as u64, c as u64];
    let vectored = VECTORED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for f in vectored {
        if std::mem::transmute::<u64, Filter>(f)(&both) == -1 {
            return;
        }
    }
    let mut at = (*c).clone();
    let mut steps = 0;
    while steps < 100_000 {
        steps += 1;
        if image_of(at.0[RIP]).is_none() {
            if over(&mut at) {
                continue;
            }
            break;
        }
        let pc = at.0[RIP];
        let Some((e, base)) = entry(pc) else {
            leaf(&mut at);
            continue;
        };
        let mut before = at.clone();
        let (h, data, frame) = unwind(1, base, pc, e, &mut at);
        if h == 0 {
            continue;
        }
        let mut d = Dispatch {
            pc,
            base,
            entry: e,
            frame,
            target: 0,
            context: &mut before,
            handler: h,
            data,
            history: 0,
            scope: 0,
        };
        if std::mem::transmute::<u64, Handler>(h)(r, frame, c, &mut d) == 0 {
            return;
        }
    }
    let last = LAST.load(Relaxed);
    if last != 0 {
        match std::mem::transmute::<u64, Filter>(last)(&both) {
            -1 => return,
            1 => {
                crt::flush_all();
                std::process::exit(r.code as i32);
            }
            _ => {}
        }
    }
    let place = match image_of(r.at) {
        Some(i) => format!(
            "{}+{:#x}",
            i.path.file_name().unwrap_or_default().to_string_lossy(),
            r.at - i.base
        ),
        None => format!("{:#x}", r.at),
    };
    let what = match r.code {
        0xc000_0005 => format!("it used memory it does not have ({:#x})", r.info[1]),
        0xc000_0094 => "it divided by zero".into(),
        0xc000_001d => "it ran an instruction this computer does not have".into(),
        0xe06d_7363 | 0x2047_4343 => "an exception nobody handled".into(),
        c => format!("exception {c:#x}"),
    };
    stop(&format!("ended: {what}, at {place}"));
}

unsafe extern "win64" fn unwind_to(
    target: u64,
    ip: u64,
    r: *mut Record,
    value: u64,
    c: *mut Context,
) -> ! {
    let mut own = Record {
        code: 0xc000_0027,
        flags: 0,
        next: 0,
        at: (*c).0[RIP],
        n: 0,
        _pad: 0,
        info: [0; 15],
    };
    let r = if r.is_null() { &mut own } else { &mut *r };
    r.flags |= 2; // unwinding
    let mut at = (*c).clone();
    loop {
        let pc = at.0[RIP];
        if image_of(pc).is_none() {
            if over(&mut at) {
                continue;
            }
            stop("ended: its stack cannot be unwound");
        }
        let Some((e, base)) = entry(pc) else {
            leaf(&mut at);
            continue;
        };
        let mut before = at.clone();
        let (h, data, frame) = unwind(2, base, pc, e, &mut at);
        let here = target != 0 && frame == target;
        if here {
            r.flags |= 0x20;
        }
        if h != 0 {
            let mut d = Dispatch {
                pc,
                base,
                entry: e,
                frame,
                target: ip,
                context: &mut before,
                handler: h,
                data,
                history: 0,
                scope: 0,
            };
            std::mem::transmute::<u64, Handler>(h)(r, frame, c, &mut d);
        }
        if here {
            // What was called below this frame is over.
            let sp = before.0[RSP];
            BRIDGES.with_borrow_mut(|v| v.retain(|b| b.0[RSP] > sp));
            if r.code == 0x8000_0029 && r.n >= 1 {
                // The program says where to go on once all is undone.
                let f: unsafe extern "win64" fn(*mut Record) -> u64 =
                    std::mem::transmute(r.info[0]);
                BRIDGES.with_borrow_mut(|v| v.push(before.clone()));
                before.0[RIP] = f(r);
                BRIDGES.with_borrow_mut(|v| v.retain(|b| b.0[RSP] > sp));
            } else {
                before.0[RIP] = ip;
            }
            before.0[REGS] = value;
            RtlRestoreContext(&mut before, 0);
        }
    }
}

unsafe extern "C" {
    fn sigaction(sig: i32, new: *const [u64; 19], old: *mut [u64; 19]) -> i32;
}

/// Where Windows keeps the time for programs to read without a call. The
/// page is out of reach until one does; it is then kept up to date for a
/// while. (A program that never looks costs nothing.)
const CLOCK: u64 = 0x7ffe_0000;
static CLOCK_BUSY: AtomicBool = AtomicBool::new(false);
static CLOCK_RUNS: AtomicU32 = AtomicU32::new(0);

unsafe fn clock_write() {
    let (up, now) = kernel::times();
    let put = |at: u64, v: u64| {
        let p = (CLOCK + at) as *mut u32;
        // High part 2, low, high part 1: readers compare the high parts.
        p.add(2).write_volatile((v >> 32) as u32);
        fence(SeqCst);
        p.write_volatile(v as u32);
        fence(SeqCst);
        p.add(1).write_volatile((v >> 32) as u32);
    };
    put(8, up);
    put(0x14, now);
    put(0x320, up / 10_000);
    *(CLOCK as *mut u32) = (up / 10_000) as u32;
}

fn clock_lock() {
    while CLOCK_BUSY.swap(true, Acquire) {
        std::hint::spin_loop();
    }
}

/// Whether the fault at `at` was a first look at the clock: now it works.
unsafe fn clock(at: u64) -> bool {
    if at & !0xfff != CLOCK {
        return false;
    }
    clock_lock();
    mprotect(CLOCK as _, 4096, 3);
    clock_write();
    let sleeping = CLOCK_RUNS.swap(1, AcqRel) == 0;
    CLOCK_BUSY.store(false, Release);
    if sleeping {
        syscall(202, CLOCK_RUNS.as_ptr(), 129i64, 1i64); // FUTEX_WAKE
    }
    true
}

unsafe fn start_clock() {
    // Private, anonymous, at that place or not at all.
    let p = mmap(CLOCK as _, 4096, 3, 0x10_0022, -1, 0);
    if p as u64 != CLOCK {
        return;
    }
    *((CLOCK + 4) as *mut u32) = 1 << 24;
    *((CLOCK + 0x260) as *mut u32) = 19045;
    *((CLOCK + 0x26c) as *mut [u32; 2]) = [10, 0];
    for f in [2, 3, 6, 8, 10, 12, 13, 14, 23] {
        *((CLOCK + 0x274 + f) as *mut u8) = 1;
    }
    mprotect(p.cast(), 4096, 0);
    let run = || unsafe {
        loop {
            syscall(202, CLOCK_RUNS.as_ptr(), 128i64, 0i64, 0i64);
            if CLOCK_RUNS.load(Acquire) == 0 {
                continue;
            }
            for _ in 0..50 {
                std::thread::sleep(std::time::Duration::from_millis(1));
                clock_write();
            }
            clock_lock();
            mprotect(CLOCK as _, 4096, 0);
            CLOCK_RUNS.store(0, Release);
            CLOCK_BUSY.store(false, Release);
        }
    };
    let _ = std::thread::Builder::new().stack_size(64 << 10).spawn(run);
}

/// A fault becomes an exception of the program's.
unsafe extern "C" fn faulted(sig: i32, info: *const u64, u: *mut u64) {
    if sig == 11 && clock(*info.add(2)) {
        return;
    }
    // ucontext: gregs from word 5: r8-r15 rdi rsi rbp rbx rdx rax rcx rsp rip
    const FROM: [usize; 16] = [13, 14, 12, 11, 15, 10, 9, 8, 0, 1, 2, 3, 4, 5, 6, 7];
    let g = u.add(5);
    let mut c = Context([0; 154]);
    c.0[6] = 0x10_000b;
    for (i, f) in FROM.into_iter().enumerate() {
        c.0[REGS + i] = *g.add(f);
    }
    c.0[RIP] = *g.add(16);
    let fp = *g.add(23) as *const u64;
    if !fp.is_null() {
        for i in 0..32 {
            c.0[XMM + i] = fp.add(20 + i).read_unaligned();
        }
    }
    if image_of(c.0[RIP]).is_none() {
        // In here, for what the program gave: said as such.
        eprintln!(
            "segwin: fault {sig} at {:#x} (address {:#x}, stack {:x?})",
            c.0[RIP],
            *info.add(2),
            *(c.0[RSP] as *const [u64; 6])
        );
    }
    let write = *g.add(19) >> 1 & 1;
    let mut r = Record {
        code: match sig {
            8 => 0xc000_0094,
            4 => 0xc000_001d,
            5 => 0x8000_0003,
            _ => 0xc000_0005,
        },
        flags: 0,
        next: 0,
        at: c.0[RIP],
        n: if sig == 11 || sig == 7 { 2 } else { 0 },
        _pad: 0,
        info: [0; 15],
    };
    (r.info[0], r.info[1]) = (write, *info.add(2));
    dispatch(&mut r, &mut c);
    // Handled: on where the handler left it.
    for (i, f) in FROM.into_iter().enumerate() {
        *g.add(f) = c.0[REGS + i];
    }
    *g.add(16) = c.0[RIP];
}

pub fn catch_faults() {
    unsafe { start_clock() };
    let mut a = [0u64; 19];
    a[0] = faulted as *const () as u64;
    a[17] = 0x4000_0004; // SA_NODEFER | SA_SIGINFO
    for sig in [4, 5, 7, 8, 11] {
        unsafe { sigaction(sig, &a, std::ptr::null_mut()) };
    }
}

api! { some;
    fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, _h: u64) -> u64 {
        match entry(pc) {
            Some((e, b)) => {
                *base = b;
                e
            }
            None => {
                *base = image_of(pc).map_or(0, |i| i.base);
                0
            }
        }
    }
    fn RtlVirtualUnwind(kind: u32, base: u64, pc: u64, e: u64, c: *mut Context, data: *mut u64, frame: *mut u64, _p: u64) -> u64 {
        if e == 0 {
            leaf(&mut *c);
            return 0;
        }
        let (h, d, f) = unwind(kind as u8, base, pc, e, &mut *c);
        (*data, *frame) = (d, f);
        h
    }
    fn RtlPcToFileHeader(pc: u64, base: *mut u64) -> u64 {
        *base = image_of(pc).map_or(0, |i| i.base);
        *base
    }
    fn __C_specific_handler(r: *mut Record, frame: u64, c: *mut Context, d: *mut Dispatch) -> i32 {
        let (table, base) = ((*d).data, (*d).base);
        let pc = ((*d).pc - base) as u32;
        let n = rd::<u32>(table) as u64;
        for i in (*d).scope..n {
            let s = table + 4 + 16 * i;
            let [from, to, f, target]: [u32; 4] = rd(s);
            if !(from..to).contains(&pc) {
                continue;
            }
            if (*r).flags & 6 != 0 {
                if target == 0 {
                    // A __finally block.
                    (*d).scope = i + 1;
                    let f: unsafe extern "win64" fn(u8, u64) = std::mem::transmute(base + f as u64);
                    f(1, frame);
                } else if (*r).flags & 0x20 != 0 && base + target as u64 == (*d).target {
                    return 1;
                }
                continue;
            }
            if target == 0 {
                continue;
            }
            let both = [r as u64, c as u64];
            let v = if f == 1 {
                1
            } else {
                let f: unsafe extern "win64" fn(*const [u64; 2], u64) -> i32 = std::mem::transmute(base + f as u64);
                f(&both, frame)
            };
            if v < 0 {
                return 0;
            }
            if v > 0 {
                RtlUnwindEx(frame, base + target as u64, r, (*r).code as u64, (*d).context as u64, 0);
            }
        }
        1
    }
    fn AddVectoredExceptionHandler(first: u32, f: u64) -> u64 {
        let mut v = VECTORED.lock().unwrap_or_else(|e| e.into_inner());
        let at = if first != 0 { 0 } else { v.len() };
        v.insert(at, f);
        f
    }
    fn RemoveVectoredExceptionHandler(f: u64) -> u32 {
        VECTORED.lock().unwrap_or_else(|e| e.into_inner()).retain(|&x| x != f);
        1
    }
    fn AddVectoredContinueHandler(_first: u32, f: u64) -> u64 { f }
    fn SetUnhandledExceptionFilter(f: u64) -> u64 { LAST.swap(f, Relaxed) }
    fn UnhandledExceptionFilter(_p: u64) -> i32 { 1 }
    fn RaiseFailFastException(_r: u64, _c: u64, _f: u32) { stop("it ended itself (fail fast)") }
    fn RtlUnwind(f: u64, ip: u64, r: *mut Record, v: u64) { RtlUnwindEx(f, ip, r, v, 0, 0) }
    fn GetThreadContext(_h: u64, _c: u64) -> Bool { set_error(50); 0 }
    fn SetThreadContext(_h: u64, _c: u64) -> Bool { set_error(50); 0 }
}

pub fn table() -> Vec<(&'static str, usize)> {
    let mut v = some();
    v.extend([
        ("RtlCaptureContext", RtlCaptureContext as *const () as usize),
        ("RtlRestoreContext", RtlRestoreContext as *const () as usize),
        ("RaiseException", RaiseException as *const () as usize),
        ("RtlUnwindEx", RtlUnwindEx as *const () as usize),
    ]);
    v
}
