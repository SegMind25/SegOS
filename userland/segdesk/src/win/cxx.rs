//! C++ exceptions for programs that take them from the system's library:
//! `throw`, finding the `catch` by the compiler's tables (both kinds), and
//! destroying what is left behind.

use super::seh::{Context, Dispatch, RaiseException, Record, RtlUnwindEx};
use super::*;
use std::cell::RefCell;

const THROWN: u32 = 0xe06d_7363;
/// Undone up to a frame: then the program (here, a catch block) goes on.
const CONSOLIDATE: u32 = 0x8000_0029;

unsafe fn rd<T: Copy>(at: u64) -> T {
    (at as *const T).read_unaligned()
}

/// What undoes one state of a function, leading to an outer one.
struct Undo {
    to: i32,
    action: u32,
    /// The object the action is for, by its place: directly or behind a
    /// pointer. Without one, the action is a piece of the function.
    object: Option<(u64, bool)>,
}

struct Catch {
    adjectives: u32,
    kind: u32,
    object: i64,
    handler: u32,
    /// Where to go on, if the block only says which.
    next: Vec<u64>,
}

struct Try {
    low: i32,
    high: i32,
    catch_high: i32,
    catches: Vec<Catch>,
}

/// What a function's tables say.
struct Function {
    undo: Vec<Undo>,
    tries: Vec<Try>,
    /// The state `pc` is in.
    state: i32,
    /// The frame of the whole function (a catch block has its own).
    frame: u64,
    /// Whether `pc` is in a catch block.
    inner: bool,
}

/// A number of one to five bytes: the lowest bits say how many.
unsafe fn number(p: &mut u64) -> u32 {
    let b: u8 = rd(*p);
    let (len, shift) = match b & 15 {
        x if x & 1 == 0 => (1, 1),
        x if x & 3 == 1 => (2, 2),
        x if x & 7 == 3 => (3, 3),
        7 => (4, 4),
        _ => {
            *p += 5;
            return rd(*p - 4);
        }
    };
    let v = (0..len).fold(0u32, |v, i| v | (rd::<u8>(*p + i) as u32) << (8 * i));
    *p += len;
    v >> shift
}

unsafe fn long(p: &mut u64) -> u32 {
    *p += 4;
    rd(*p - 4)
}

/// The older tables: plain structures.
unsafe fn plain(d: &Dispatch, frame: u64) -> Option<Function> {
    let b = d.base;
    let f = b + rd::<u32>(d.data) as u64;
    if rd::<u32>(f) & 0x1fff_ffff < 0x1993_0520 {
        return None;
    }
    let at = |i: u64| rd::<u32>(f + 4 * i) as u64;
    let undo = (0..at(1))
        .map(|i| Undo {
            to: rd(b + at(2) + 8 * i),
            action: rd(b + at(2) + 8 * i + 4),
            object: None,
        })
        .collect();
    let mut frames = Vec::new();
    let tries = (0..at(3))
        .map(|i| {
            let t = b + at(4) + 20 * i;
            let n: u32 = rd(t + 12);
            let list = b + rd::<u32>(t + 16) as u64;
            let catches = (0..n as u64)
                .map(|k| {
                    let c = list + 20 * k;
                    let handler = rd(c + 12);
                    frames.push((handler, rd::<u32>(c + 16)));
                    Catch {
                        adjectives: rd(c),
                        kind: rd(c + 4),
                        object: rd::<i32>(c + 8) as i64,
                        handler,
                        next: Vec::new(),
                    }
                })
                .collect();
            Try {
                low: rd(t),
                high: rd(t + 4),
                catch_high: rd(t + 8),
                catches,
            }
        })
        .collect();
    let pc = (d.pc - b) as u32;
    let map = b + at(6);
    let state = (0..at(5))
        .map(|i| rd::<(u32, i32)>(map + 8 * i))
        .take_while(|e| e.0 <= pc)
        .last();
    let begin: u32 = rd(d.entry);
    let own = frames.iter().find(|x| x.0 == begin);
    Some(Function {
        undo,
        tries,
        state: state.map_or(-1, |s| s.1),
        frame: own.map_or(frame, |x| rd(frame + x.1 as u64)),
        inner: own.is_some(),
    })
}

/// The newer tables: packed.
unsafe fn packed(d: &Dispatch, frame: u64) -> Function {
    let b = d.base;
    let mut p = b + rd::<u32>(d.data) as u64;
    let begin: u32 = rd(d.entry);
    let start = b + begin as u64;
    let head: u8 = rd(p);
    p += 1;
    if head & 4 != 0 {
        number(&mut p);
    }
    let undo_at = if head & 8 != 0 { long(&mut p) } else { 0 };
    let tries_at = if head & 16 != 0 { long(&mut p) } else { 0 };
    let mut ips = long(&mut p);
    if head & 2 != 0 {
        // One map for each part of the function.
        let mut q = b + ips as u64;
        ips = 0;
        for _ in 0..number(&mut q) {
            let (from, map) = (long(&mut q), long(&mut q));
            if from == begin {
                ips = map;
            }
        }
    }
    let inner = head & 1 != 0;
    let frame = if inner {
        rd(frame + number(&mut p) as u64)
    } else {
        frame
    };

    let (mut undo, mut places) = (Vec::new(), Vec::new());
    if undo_at != 0 {
        let mut q = b + undo_at as u64;
        for _ in 0..number(&mut q) {
            let here = q;
            let v = number(&mut q);
            let before = here - (v >> 2) as u64;
            let to = places
                .iter()
                .position(|&x| x == before)
                .map_or(-1, |i| i as i32);
            places.push(here);
            let kind = v & 3;
            let action = if kind != 0 { long(&mut q) } else { 0 };
            let object = matches!(kind, 1 | 2).then(|| (number(&mut q) as u64, kind == 2));
            undo.push(Undo { to, action, object });
        }
    }
    let mut tries = Vec::new();
    if tries_at != 0 {
        let mut q = b + tries_at as u64;
        for _ in 0..number(&mut q) {
            let [low, high, catch_high] = [0; 3].map(|_| number(&mut q) as i32);
            let mut c = b + long(&mut q) as u64;
            let catches = (0..number(&mut c))
                .map(|_| {
                    let h: u8 = rd(c);
                    c += 1;
                    let adjectives = if h & 1 != 0 { number(&mut c) } else { 0 };
                    let kind = if h & 2 != 0 { long(&mut c) } else { 0 };
                    let object = if h & 4 != 0 { number(&mut c) as i64 } else { 0 };
                    let handler = long(&mut c);
                    let next = (0..h >> 4 & 3)
                        .map(|_| {
                            if h & 8 != 0 {
                                b + long(&mut c) as u64
                            } else {
                                start + number(&mut c) as u64
                            }
                        })
                        .collect();
                    Catch {
                        adjectives,
                        kind,
                        object,
                        handler,
                        next,
                    }
                })
                .collect();
            tries.push(Try {
                low,
                high,
                catch_high,
                catches,
            });
        }
    }
    let mut state = -1;
    if ips != 0 {
        let mut q = b + ips as u64;
        let mut at = start;
        for _ in 0..number(&mut q) {
            at += number(&mut q) as u64;
            let s = number(&mut q) as i32 - 1;
            if at > d.pc {
                break;
            }
            state = s;
        }
    }
    Function {
        undo,
        tries,
        state,
        frame,
        inner,
    }
}

/// An exception that is being handled.
#[derive(Clone, Copy)]
struct Thrown {
    object: u64,
    info: u64,
    base: u64,
    /// The stack of the function whose catch block runs.
    frame: u64,
}

thread_local! {
    static HANDLED: RefCell<Vec<Thrown>> = const { RefCell::new(Vec::new()) };
    /// Of functions whose catch block runs: how far they were undone, and
    /// from which state the search went on.
    static HOW_FAR: RefCell<HashMap<u64, (Option<i32>, i32)>> = RefCell::new(HashMap::new());
}

/// Runs a piece of a function on the function's frame.
unsafe fn piece(f: u64, frame: u64) -> u64 {
    let f: unsafe extern "win64" fn(u64, u64) -> u64 = std::mem::transmute(f);
    f(f as usize as u64, frame)
}

/// Undoes a function's states down to `to`.
unsafe fn undo(f: &Function, base: u64, to: i32) {
    let step = |s: i32| f.undo.get(s as usize).map_or(-1, |u| u.to);
    let mut now = f.state;
    // Where it was undone to before, if that is on the way.
    let before = HOW_FAR.with_borrow(|h| h.get(&f.frame).and_then(|x| x.0));
    if let Some(b) = before {
        let mut s = now;
        while s > b && s >= 0 {
            s = step(s);
        }
        if s == b {
            now = b;
        }
    }
    while now > to && now >= 0 {
        let Some(u) = f.undo.get(now as usize) else {
            break;
        };
        now = u.to;
        HOW_FAR.with_borrow_mut(|h| h.entry(f.frame).or_insert((None, -1)).0 = Some(now));
        if u.action == 0 {
            continue;
        }
        let action = base + u.action as u64;
        match u.object {
            None => _ = piece(action, f.frame),
            Some((at, pointer)) => {
                let p = f.frame + at;
                let f: unsafe extern "win64" fn(u64) = std::mem::transmute(action);
                f(if pointer { rd(p) } else { p });
            }
        }
    }
    HOW_FAR.with_borrow_mut(|h| h.entry(f.frame).or_insert((None, -1)).0 = Some(now));
}

/// The part of an object that a base class's name means.
unsafe fn part_of(p: u64, kind: u64) -> u64 {
    let [m, v, d]: [i32; 3] = rd(kind + 8);
    let mut to = p.wrapping_add_signed(m as i64);
    if v >= 0 {
        let table: u64 = rd(p + v as u64);
        to = to
            .wrapping_add_signed(v as i64 + rd::<i32>(table.wrapping_add_signed(d as i64)) as i64);
    }
    to
}

/// Whether a catch takes what was thrown, and as which of its types.
unsafe fn takes(c: &Catch, base: u64, t: &Thrown) -> Option<u64> {
    let name = |k: u64| bytes((k + 16) as _);
    let want = base + c.kind as u64;
    let all = c.kind == 0 || name(want).is_empty();
    let list = t.base + rd::<u32>(t.info + 12) as u64;
    let flags: u32 = rd(t.info);
    for i in 0..rd::<u32>(list) as u64 {
        let k = t.base + rd::<u32>(list + 4 + 4 * i) as u64;
        if all {
            return Some(k);
        }
        let have = t.base + rd::<u32>(k + 4) as u64;
        let fits = (have == want || name(have) == name(want))
            && (rd::<u32>(k) & 2 == 0 || c.adjectives & 8 != 0)
            && (flags & 1 == 0 || c.adjectives & 1 != 0)
            && (flags & 2 == 0 || c.adjectives & 2 != 0);
        if fits {
            return Some(k);
        }
    }
    None
}

/// Puts what was thrown where the catch block looks for it.
unsafe fn give(c: &Catch, base: u64, frame: u64, t: &Thrown, kind: u64) {
    if c.object == 0 || c.kind == 0 || bytes((base + c.kind as u64 + 16) as _).is_empty() {
        return;
    }
    let to = frame.wrapping_add_signed(c.object);
    let (flags, size): (u32, u32) = (rd(kind), rd(kind + 20));
    let copy: u32 = rd(kind + 24);
    if c.adjectives & 8 != 0 {
        *(to as *mut u64) = part_of(t.object, kind);
    } else if flags & 1 != 0 {
        std::ptr::copy(t.object as *const u8, to as *mut u8, size as usize);
        let p: u64 = if size == 8 { rd(to) } else { 0 };
        if p != 0 {
            *(to as *mut u64) = part_of(p, kind);
        }
    } else if copy == 0 {
        std::ptr::copy(
            part_of(t.object, kind) as *const u8,
            to as *mut u8,
            size as usize,
        );
    } else {
        let f: unsafe extern "win64" fn(u64, u64, u32) = std::mem::transmute(t.base + copy as u64);
        f(to, part_of(t.object, kind), 1);
    }
}

unsafe fn destroy(t: &Thrown) {
    let f: u32 = if t.info != 0 { rd(t.info + 4) } else { 0 };
    if f != 0 && t.object != 0 {
        let f: unsafe extern "win64" fn(u64) = std::mem::transmute(t.base + f as u64);
        f(t.object);
    }
}

/// The catch block that is to run once all below it is undone.
struct Found {
    thrown: Thrown,
    handler: u64,
    next: Vec<u64>,
    to: i32,
}

/// Runs a catch block. Returns where the function goes on.
unsafe extern "win64" fn run(r: *mut Record) -> u64 {
    let f = Box::from_raw((*r).info[1] as *mut Found);
    let t = f.thrown;
    // What was handled below here never ended: it was left by a throw.
    let left: Vec<Thrown> = HANDLED.with_borrow_mut(|h| {
        let n = h.iter().position(|x| x.frame < t.frame).unwrap_or(h.len());
        let left = h.split_off(n);
        h.push(t);
        left
    });
    for x in left.iter().filter(|x| x.object != t.object) {
        destroy(x);
    }
    let r = piece(f.handler, t.frame);
    HOW_FAR.with_borrow_mut(|h| h.remove(&t.frame));
    let (own, again) = HANDLED.with_borrow_mut(|h| {
        let own = h.pop();
        (own, h.iter().any(|x| x.object == t.object))
    });
    if let Some(own) = own.filter(|_| !again) {
        destroy(&own);
    }
    if f.next.is_empty() {
        r
    } else {
        f.next[(r as usize).min(f.next.len() - 1)]
    }
}

unsafe fn handle(r: *mut Record, frame: u64, d: *mut Dispatch, f: Function) -> i32 {
    let base = (*d).base;
    if (*r).flags & 0x66 != 0 {
        if (*r).flags & 0x20 != 0 && (*r).code == CONSOLIDATE {
            if (*r).info[0] == run as *const () as u64 {
                undo(&f, base, (*((*r).info[1] as *const Found)).to);
            }
            return 1;
        }
        let outer = f
            .tries
            .iter()
            .rev()
            .find(|t| f.state > t.high && f.state <= t.catch_high);
        undo(
            &f,
            base,
            if f.inner {
                outer.map_or(-1, |t| t.high)
            } else {
                -1
            },
        );
        if !f.inner {
            HOW_FAR.with_borrow_mut(|h| h.remove(&f.frame));
        }
        return 1;
    }
    if (*r).code != THROWN || (*r).n < 4 {
        return 1;
    }
    let mut t = Thrown {
        object: (*r).info[1],
        info: (*r).info[2],
        base: (*r).info[3],
        frame: f.frame,
    };
    if t.info == 0 {
        // `throw;`: the one that is being handled.
        let Some(last) = HANDLED.with_borrow(|h| h.last().copied()) else {
            stop("ended: it threw nothing");
        };
        t = Thrown {
            frame: f.frame,
            ..last
        };
    }
    let state = HOW_FAR.with_borrow_mut(|h| {
        let e = h.entry(f.frame).or_insert((None, -1));
        e.1 = e.1.max(f.state);
        e.1
    });
    for y in f.tries.iter().filter(|y| y.low <= state && state <= y.high) {
        for c in &y.catches {
            let Some(kind) = takes(c, base, &t) else {
                continue;
            };
            give(c, base, f.frame, &t, kind);
            let found = Box::new(Found {
                thrown: t,
                handler: base + c.handler as u64,
                next: c.next.clone(),
                to: y.low,
            });
            let mut own = Record::new(CONSOLIDATE, (*d).pc);
            own.n = 2;
            own.info[0] = run as *const () as u64;
            own.info[1] = Box::into_raw(found) as u64;
            RtlUnwindEx(frame, (*d).pc, &mut own, 0, (*d).context as u64, 0);
        }
    }
    1
}

/// std::exception's text: a pointer, and whether it is to be freed.
type What = (u64, u8);

api! { some;
    fn __CxxFrameHandler3(r: *mut Record, frame: u64, _c: *mut Context, d: *mut Dispatch) -> i32 {
        match plain(&*d, frame) { Some(f) => handle(r, frame, d, f), None => 1 }
    }
    fn __CxxFrameHandler(r: *mut Record, frame: u64, c: *mut Context, d: *mut Dispatch) -> i32 { __CxxFrameHandler3(r, frame, c, d) }
    fn __CxxFrameHandler4(r: *mut Record, frame: u64, _c: *mut Context, d: *mut Dispatch) -> i32 { let f = packed(&*d, frame); handle(r, frame, d, f) }
    fn _CxxThrowException(object: u64, info: u64) {
        let base = pe::image_of(info).map_or(0, |i| i.base);
        RaiseException(THROWN, 1, 4, [0x1993_0520, object, info, base].as_ptr());
    }
    fn __std_exception_copy(from: *const What, to: *mut What) {
        let p = (*from).0;
        if p == 0 || (*from).1 == 0 { *to = (p, 0); return; }
        let b = bytes(p as _);
        let n = kernel::heap(0, b.len() + 1, true);
        std::ptr::copy_nonoverlapping(b.as_ptr(), n as *mut u8, b.len());
        *to = (n, 1);
    }
    fn __std_exception_destroy(p: *mut What) { if (*p).1 != 0 { kernel::heap_free((*p).0); } *p = (0, 0); }
    fn __std_terminate() { stop("ended: an exception nobody handled") }
    fn __std_type_info_compare(a: u64, b: u64) -> i32 { bytes((a + 9) as _).cmp(bytes((b + 9) as _)) as i32 }
    fn __uncaught_exceptions() -> i32 { 0 }
    fn __uncaught_exception() -> u8 { 0 }
    fn __current_exception() -> *mut u64 { NOW.with(|n| n.as_ptr() as *mut u64) }
    fn __current_exception_context() -> *mut u64 { NOW.with(|n| (n.as_ptr() as *mut u64).add(1)) }
    fn set_terminate(_f: u64) -> u64 { 0 }
    fn _set_se_translator(_f: u64) -> u64 { 0 }
    fn _is_exception_typeof(_t: u64, _p: u64) -> i32 { 0 }
}

thread_local! {
    static NOW: std::cell::Cell<[u64; 2]> = const { std::cell::Cell::new([0; 2]) };
}

pub fn table() -> Vec<(&'static str, usize)> {
    unsafe extern "win64" fn nothing() {}
    static NAME: [u64; 2] = [0; 2];
    let mut v = some();
    v.extend([
        ("?terminate@@YAXXZ", __std_terminate as *const () as usize),
        ("??1type_info@@UEAA@XZ", nothing as *const () as usize),
        ("??_7type_info@@6B@", NAME.as_ptr() as usize),
    ]);
    v
}
