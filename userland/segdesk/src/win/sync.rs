//! Handles, threads, and everything threads wait for.

use super::pe::{self, Image};
use super::*;
use std::collections::VecDeque;
use std::fs::File;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Something that can be waited for.
pub enum State {
    Event {
        set: bool,
        manual: bool,
    },
    Semaphore {
        count: i32,
        most: i32,
    },
    Mutex {
        owner: u32,
        depth: u32,
    },
    Timer {
        due: Option<Instant>,
        every: Duration,
        manual: bool,
    },
    /// A thread or a process: its exit code once it has ended.
    Ended(Option<u32>),
    Port(VecDeque<[u64; 3]>),
}

pub struct Waitable {
    pub state: Mutex<State>,
    /// The thread's or process's id.
    pub id: u32,
}

impl Waitable {
    pub fn new(state: State, id: u32) -> Arc<Waitable> {
        Arc::new(Waitable {
            state: Mutex::new(state),
            id,
        })
    }

    /// Takes it, if it is there to be taken.
    fn take(&self, really: bool) -> bool {
        match &mut *lock(&self.state) {
            State::Event { set, manual } => {
                let was = *set;
                *set &= *manual || !really;
                was
            }
            State::Semaphore { count, .. } => {
                let was = *count > 0;
                *count -= (was && really) as i32;
                was
            }
            State::Mutex { owner, depth } => {
                let me = thread_id();
                let free = *depth == 0 || *owner == me;
                if free && really {
                    (*owner, *depth) = (me, *depth + 1);
                }
                free
            }
            State::Timer { due, every, manual } => {
                let now = Instant::now();
                let ready = due.is_some_and(|d| d <= now);
                if ready && really {
                    if !every.is_zero() {
                        *due = Some(now + *every);
                    } else if !*manual {
                        *due = None;
                    }
                }
                ready
            }
            State::Ended(code) => code.is_some(),
            State::Port(q) => !q.is_empty(),
        }
    }

    pub fn end(&self, code: u32) {
        *lock(&self.state) = State::Ended(Some(code));
        changed();
    }

    pub fn exit_code(&self) -> Option<u32> {
        match *lock(&self.state) {
            State::Ended(c) => c,
            _ => None,
        }
    }
}

/// Counts the changes to anything waited for.
static CHANGES: Mutex<u64> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();

pub fn changed() {
    *lock(&CHANGES) += 1;
    CHANGED.notify_all();
}

/// Waits for one of `list` (its place), or for all of it.
pub fn wait(list: &[Arc<Waitable>], all: bool, ms: u32) -> Option<usize> {
    let end = (ms != u32::MAX).then(|| Instant::now() + Duration::from_millis(ms as u64));
    loop {
        let seen = *lock(&CHANGES);
        if all {
            if list.iter().all(|w| w.take(false)) {
                list.iter().for_each(|w| _ = w.take(true));
                return Some(0);
            }
        } else if let Some(i) = list.iter().position(|w| w.take(true)) {
            return Some(i);
        }
        let due = list.iter().filter_map(|w| match *lock(&w.state) {
            State::Timer { due, .. } => due,
            _ => None,
        });
        let until = due.chain(end).min();
        let now = Instant::now();
        if end.is_some_and(|e| e <= now) {
            return None;
        }
        let g = lock(&CHANGES);
        if *g != seen {
            continue;
        }
        match until {
            Some(t) => drop(CHANGED.wait_timeout(g, t.saturating_duration_since(now))),
            None => drop(CHANGED.wait(g)),
        }
    }
}

pub struct FileObject {
    pub file: File,
    pub path: PathBuf,
    /// Deleted when it is closed.
    pub delete: Mutex<bool>,
    pub append: bool,
}

impl Drop for FileObject {
    fn drop(&mut self) {
        if *lock(&self.delete) {
            let gone = std::fs::remove_file(&self.path);
            if gone.is_err() {
                let _ = std::fs::remove_dir(&self.path);
            }
        }
    }
}

#[derive(Clone)]
pub enum Object {
    File(Arc<FileObject>),
    /// A file mapping: the file (or none: memory), and its size.
    Map(Arc<File>, u64),
    Find(Arc<Mutex<VecDeque<kernel::Found>>>),
    Wait(Arc<Waitable>),
    Key(Arc<String>),
}

static HANDLES: Mutex<Option<HashMap<u64, Object>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(0x100);

pub fn handle(o: Object) -> u64 {
    let h = NEXT.fetch_add(4, Relaxed);
    lock(&HANDLES).get_or_insert_default().insert(h, o);
    h
}

pub fn object(h: u64) -> Option<Object> {
    let o = match h {
        0xffff_ffff_ffff_fffe => Some(Object::Wait(current())),
        _ => lock(&HANDLES).as_ref().and_then(|t| t.get(&h).cloned()),
    };
    if o.is_none() {
        set_error(6);
    }
    o
}

pub fn file(h: u64) -> Option<Arc<FileObject>> {
    match object(h) {
        Some(Object::File(f)) => Some(f),
        Some(_) => {
            set_error(6);
            None
        }
        None => None,
    }
}

pub fn waitable(h: u64) -> Option<Arc<Waitable>> {
    match object(h) {
        Some(Object::Wait(w)) => Some(w),
        _ => {
            set_error(6);
            None
        }
    }
}

pub fn close(h: u64) -> bool {
    lock(&HANDLES).as_mut().and_then(|t| t.remove(&h)).is_some()
}

thread_local! {
    static CURRENT: std::cell::OnceCell<Arc<Waitable>> = const { std::cell::OnceCell::new() };
    static SLOTS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// What is to be called when the thread waits and lets it (APCs).
    static LATER: std::cell::RefCell<Vec<(u64, [u64; 3])>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn later(f: u64, args: [u64; 3]) {
    LATER.with_borrow_mut(|l| l.push((f, args)));
}

/// Calls them. Was there any?
unsafe fn called() -> bool {
    let list = LATER.take();
    for (f, [a, b, c]) in &list {
        let f: unsafe extern "win64" fn(u64, u64, u64) = std::mem::transmute(*f);
        f(*a, *b, *c);
    }
    !list.is_empty()
}

pub fn thread_id() -> u32 {
    unsafe { syscall(186) as u32 } // gettid
}

fn current() -> Arc<Waitable> {
    CURRENT.with(|c| {
        c.get_or_init(|| Waitable::new(State::Ended(None), thread_id()))
            .clone()
    })
}

/// What Windows keeps for each thread, where its programs look for it.
pub struct Block {
    teb: Box<[u64; 1024]>,
    /// Each image's static TLS, and the list of them.
    list: Box<[u64; 128]>,
    data: Vec<Vec<u128>>,
}

static PEB: AtomicU64 = AtomicU64::new(0);

fn peb() -> u64 {
    let p = PEB.load(Acquire);
    if p != 0 {
        return p;
    }
    let mut b = Box::new([0u64; 256]);
    b[2] = pe::program().base;
    b[6] = kernel::HEAP;
    // Loader data and process parameters some programs read: empty.
    b[3] = Box::leak(Box::new([0u64; 32])).as_ptr() as u64;
    b[4] = Box::leak(Box::new([0u64; 128])).as_ptr() as u64;
    let p = Box::leak(b).as_ptr() as u64;
    PEB.store(p, Release);
    p
}

impl Block {
    unsafe fn new() -> Block {
        let mut b = Block {
            teb: Box::new([0; 1024]),
            list: Box::new([0; 128]),
            data: Vec::new(),
        };
        b.tls();
        let (low, high) = stack();
        let me = b.teb.as_ptr() as u64;
        b.teb[1] = high;
        b.teb[2] = low;
        b.teb[6] = me;
        b.teb[8] = std::process::id() as u64;
        b.teb[9] = thread_id() as u64;
        b.teb[11] = b.list.as_ptr() as u64;
        b.teb[12] = peb();
        syscall(158, 0x1001i64, me); // arch_prctl(ARCH_SET_GS)
        keep_errors(me);
        b
    }

    /// Gives this thread its copy of each image's TLS it has none of.
    fn tls(&mut self) {
        let all = lock(&pe::TLS);
        for t in all.iter().skip(self.data.len()) {
            let mut v = vec![0u128; t.data.len().div_ceil(16) + 1];
            let to = v.as_mut_ptr() as *mut u8;
            unsafe { std::ptr::copy_nonoverlapping(t.data.as_ptr(), to, t.data.len()) };
            if let Some(slot) = self.list.get_mut(self.data.len()) {
                *slot = v.as_ptr() as u64;
            }
            self.data.push(v);
        }
    }
}

/// The lowest and highest address of this thread's stack.
fn stack() -> (u64, u64) {
    let here = &0u8 as *const u8 as u64;
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    for l in maps.lines() {
        let Some((a, b)) = l.split(' ').next().and_then(|r| r.split_once('-')) else {
            continue;
        };
        let n = |s| u64::from_str_radix(s, 16).unwrap_or(0);
        if (n(a)..n(b)).contains(&here) {
            return (n(a), n(b));
        }
    }
    (here - (1 << 20), here + (64 << 10))
}

type Attach = unsafe extern "win64" fn(u64, u32, u64) -> i32;

/// Calls every image's TLS callbacks.
unsafe fn callbacks(reason: u32) {
    let all = lock(&pe::TLS).clone();
    for t in all {
        for c in t.callbacks {
            std::mem::transmute::<u64, Attach>(c)(t.base, reason, 0);
        }
    }
}

thread_local! {
    static BLOCK: Cell<*mut Block> = const { Cell::new(std::ptr::null_mut()) };
}

unsafe fn begin(reason: u32) {
    let b = Box::into_raw(Box::new(Block::new()));
    BLOCK.with(|c| c.set(b));
    callbacks(reason);
}

fn finish() {
    unsafe {
        callbacks(3);
        let b = BLOCK.with(|c| c.replace(std::ptr::null_mut()));
        if !b.is_null() {
            keep_errors(0);
            syscall(158, 0x1001i64, 0u64);
            drop(Box::from_raw(b));
        }
    }
}

/// A library loaded while the program runs.
pub unsafe fn attach_library(i: &Image) {
    let b = BLOCK.with(|c| c.get());
    if !b.is_null() {
        (*b).tls();
    }
    if i.entry != 0 {
        std::mem::transmute::<u64, Attach>(i.entry)(i.base, 1, 0);
    }
}

pub unsafe fn enter_program(entry: u64) -> u32 {
    begin(1);
    current();
    let libraries = std::mem::take(&mut *lock(&pe::LATER));
    for l in libraries {
        attach_library(l);
    }
    // What the program does wrong ends it with a word on where.
    seh::catch_faults();
    std::mem::transmute::<u64, unsafe extern "win64" fn(u64) -> u32>(entry)(peb())
}

unsafe extern "C" {
    fn pthread_exit(v: *mut u8) -> !;
}

fn end_thread(code: u32) -> ! {
    finish();
    current().end(code);
    unsafe { pthread_exit(std::ptr::null_mut()) }
}

/// Starts a thread of the program's; its waitable.
pub unsafe fn thread(
    size: usize,
    start: u64,
    arg: u64,
    held: Option<Arc<Waitable>>,
) -> Option<Arc<Waitable>> {
    let (tell, told) = std::sync::mpsc::channel();
    let size = if size == 0 { pe::program().stack } else { size };
    let r = std::thread::Builder::new()
        .stack_size(size.clamp(1 << 20, 256 << 20))
        .spawn(move || {
            let _ = tell.send(current());
            if let Some(h) = held {
                wait(&[h], false, u32::MAX);
            }
            begin(2);
            let f: unsafe extern "win64" fn(u64) -> u32 = std::mem::transmute(start);
            let code = f(arg);
            finish();
            current().end(code);
        });
    r.map_err(fail).ok()?;
    told.recv().ok()
}

/// Futexes: waits while `a` is `v`; wakes `n`.
unsafe fn futex_wait(a: &AtomicI32, v: i32, ms: u32) -> bool {
    let t = [ms as i64 / 1000, ms as i64 % 1000 * 1_000_000];
    let t = if ms == u32::MAX {
        std::ptr::null()
    } else {
        t.as_ptr()
    };
    // (FUTEX_WAIT_PRIVATE; -1 may be a time-out.)
    syscall(202, a as *const AtomicI32, 128, v, t) == 0 || a.load(Relaxed) != v
}

unsafe fn futex_wake(a: &AtomicI32, n: i32) {
    syscall(202, a as *const AtomicI32, 129, n);
}

unsafe fn word<'a>(p: u64) -> &'a AtomicI32 {
    &*(p as *const AtomicI32)
}

// A critical section: the lock word at 8 (-1 free, 0 taken, 1 waited
// for), how deep its owner took it at 12, the owner at 16.
unsafe fn enter(p: u64, try_only: bool) -> bool {
    let (l, owner) = (word(p + 8), &*((p + 16) as *const AtomicU32));
    let depth = (p + 12) as *mut i32;
    let me = thread_id_fast();
    if owner.load(Relaxed) == me {
        *depth += 1;
        return true;
    }
    if l.compare_exchange(-1, 0, Acquire, Relaxed).is_err() {
        if try_only {
            return false;
        }
        while l.swap(1, Acquire) != -1 {
            futex_wait(l, 1, u32::MAX);
        }
    }
    owner.store(me, Relaxed);
    *depth = 1;
    true
}

unsafe fn leave(p: u64) {
    let depth = (p + 12) as *mut i32;
    *depth -= 1;
    if *depth == 0 {
        (*((p + 16) as *const AtomicU32)).store(0, Relaxed);
        let l = word(p + 8);
        if l.swap(-1, Release) == 1 {
            futex_wake(l, 1);
        }
    }
}

fn thread_id_fast() -> u32 {
    thread_local!(static ID: u32 = thread_id());
    ID.with(|i| *i)
}

unsafe fn init_section(p: u64) {
    std::ptr::write_bytes(p as *mut u8, 0, 40);
    word(p + 8).store(-1, Release);
}

// A slim lock: 0 free, -1 written, n read; how many wait is behind it.
unsafe fn slim(p: u64, write: bool, try_only: bool) -> bool {
    let (l, waits) = (word(p), word(p + 4));
    loop {
        let v = l.load(Relaxed);
        let to = match (write, v) {
            (true, 0) => -1,
            (false, 0..) => v + 1,
            _ if try_only => return false,
            _ => {
                waits.fetch_add(1, SeqCst);
                futex_wait(l, v, u32::MAX);
                waits.fetch_sub(1, SeqCst);
                continue;
            }
        };
        if l.compare_exchange(v, to, Acquire, Relaxed).is_ok() {
            return true;
        }
    }
}

unsafe fn slim_release(p: u64, write: bool) {
    let (l, waits) = (word(p), word(p + 4));
    let left = if write {
        l.store(0, SeqCst);
        0
    } else {
        l.fetch_sub(1, SeqCst) - 1
    };
    if left == 0 && waits.load(SeqCst) > 0 {
        futex_wake(l, i32::MAX);
    }
}

/// WaitOnAddress: threads that wait for a change at an address, by it.
static ADDRESSES: [(Mutex<()>, Condvar); 64] = [const { (Mutex::new(()), Condvar::new()) }; 64];

fn address(p: u64) -> &'static (Mutex<()>, Condvar) {
    &ADDRESSES[(p >> 3) as usize % 64]
}

fn wake_address(p: u64) {
    let (m, c) = address(p);
    drop(lock(m));
    c.notify_all();
}

/// Windows' times: 100 ns since 1601, negative for from now on.
fn when(t: i64) -> Instant {
    let wait = if t < 0 {
        Duration::from_nanos(t.unsigned_abs().saturating_mul(100))
    } else {
        let now = kernel::file_time(std::time::SystemTime::now()) as i64;
        Duration::from_nanos((t - now).max(0) as u64 * 100)
    };
    Instant::now() + wait
}

fn waited(r: Option<usize>) -> u32 {
    r.map_or(258, |i| i as u32)
}

fn new_event(manual: Bool, set: Bool) -> u64 {
    let (manual, set) = (manual != 0, set != 0);
    let s = State::Event { set, manual };
    handle(Object::Wait(Waitable::new(s, 0)))
}

fn new_mutex(own: Bool) -> u64 {
    let (owner, depth) = (thread_id(), (own != 0) as u32);
    let s = State::Mutex { owner, depth };
    handle(Object::Wait(Waitable::new(s, 0)))
}

fn new_semaphore(count: i32, most: i32) -> u64 {
    let s = State::Semaphore { count, most };
    handle(Object::Wait(Waitable::new(s, 0)))
}

fn new_timer(manual: bool) -> u64 {
    let s = State::Timer {
        due: None,
        every: Duration::ZERO,
        manual,
    };
    handle(Object::Wait(Waitable::new(s, 0)))
}

fn set_event(h: u64, to: bool) -> Bool {
    let Some(w) = waitable(h) else { return 0 };
    if let State::Event { set, .. } = &mut *lock(&w.state) {
        *set = to;
    }
    if to {
        changed();
    }
    1
}

/// Suspended threads not yet started: what each waits for.
static HELD: Mutex<Vec<(u32, Arc<Waitable>)>> = Mutex::new(Vec::new());

fn slot(i: u32, to: Option<u64>) -> u64 {
    SLOTS.with(|s| {
        let mut s = s.borrow_mut();
        let i = i as usize;
        if i >= 1088 {
            return 0;
        }
        if let Some(v) = to {
            if s.len() <= i {
                s.resize(i + 1, 0);
            }
            s[i] = v;
        }
        s.get(i).copied().unwrap_or(0)
    })
}

/// The next free TLS index.
static SLOT: AtomicU32 = AtomicU32::new(0);

fn new_slot() -> u32 {
    let i = SLOT.fetch_add(1, Relaxed);
    if i < 1088 { i } else { u32::MAX }
}

api! { table;
    fn CreateThread(_s: u64, size: usize, start: u64, arg: u64, flags: u32, id: *mut u32) -> u64 {
        let held = (flags & 4 != 0).then(|| {
            Waitable::new(State::Event { set: false, manual: true }, 0)
        });
        let Some(t) = thread(size, start, arg, held.clone()) else { return 0 };
        if let Some(h) = held {
            lock(&HELD).push((t.id, h));
        }
        if !id.is_null() {
            *id = t.id;
        }
        handle(Object::Wait(t))
    }
    fn _beginthreadex(s: u64, size: u32, start: u64, arg: u64, flags: u32, id: *mut u32) -> u64 {
        CreateThread(s, size as usize, start, arg, flags, id)
    }
    fn _beginthread(start: u64, size: u32, arg: u64) -> u64 {
        CreateThread(0, size as usize, start, arg, 0, std::ptr::null_mut())
    }
    fn _endthreadex(code: u32) { end_thread(code) }
    fn _endthread() { end_thread(0) }
    fn ExitThread(code: u32) { end_thread(code) }
    fn ResumeThread(h: u64) -> u32 {
        let Some(w) = waitable(h) else { return u32::MAX };
        let mut held = lock(&HELD);
        let Some(i) = held.iter().position(|x| x.0 == w.id) else { return 0 };
        let (_, gate) = held.swap_remove(i);
        *lock(&gate.state) = State::Event { set: true, manual: true };
        changed();
        1
    }
    fn SuspendThread(_h: u64) -> u32 { set_error(50); u32::MAX }
    fn TerminateThread(_h: u64, _code: u32) -> Bool { set_error(50); 0 }
    fn GetExitCodeThread(h: u64, code: *mut u32) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        *code = w.exit_code().unwrap_or(259);
        1
    }
    fn GetCurrentThreadId() -> u32 { thread_id_fast() }
    fn GetCurrentThread() -> u64 { -2i64 as u64 }
    fn GetThreadId(h: u64) -> u32 { waitable(h).map_or(0, |w| w.id) }
    fn SetThreadPriority(_h: u64, _p: i32) -> Bool { 1 }
    fn GetThreadPriority(_h: u64) -> i32 { 0 }
    fn SetThreadStackGuarantee(p: *mut u32) -> Bool { *p = 0; 1 }
    fn SetThreadDescription(_h: u64, _s: u64) -> i32 { 0 }
    fn SetThreadAffinityMask(_h: u64, m: u64) -> u64 { m }
    fn SetProcessPriorityBoost(_h: u64, _on: Bool) -> Bool { 1 }
    fn SwitchToThread() -> Bool { std::thread::yield_now(); 1 }
    fn Sleep(ms: u32) {
        if ms == 0 {
            return std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(ms as u64));
    }
    fn SleepEx(ms: u32, a: Bool) -> u32 { if a != 0 && called() { return 192; } Sleep(ms); 0 }

    fn CloseHandle(h: u64) -> Bool {
        kernel::forget(h);
        let ok = close(h) || h >= u64::MAX - 1;
        if !ok {
            set_error(6);
        }
        ok as Bool
    }
    fn DuplicateHandle(_p: u64, h: u64, _q: u64, to: *mut u64, _a: u32, _i: Bool, how: u32) -> Bool {
        let Some(o) = object(h) else { return 0 };
        if !to.is_null() {
            *to = handle(o);
        }
        if how & 1 != 0 {
            close(h);
        }
        1
    }
    fn GetHandleInformation(h: u64, flags: *mut u32) -> Bool {
        *flags = 0;
        object(h).is_some() as Bool
    }
    fn SetHandleInformation(h: u64, _m: u32, _f: u32) -> Bool { object(h).is_some() as Bool }

    fn WaitForSingleObject(h: u64, ms: u32) -> u32 {
        let Some(w) = waitable(h) else { return u32::MAX };
        waited(wait(&[w], false, ms))
    }
    fn WaitForSingleObjectEx(h: u64, ms: u32, a: Bool) -> u32 { if a != 0 && called() { return 192; } WaitForSingleObject(h, ms) }
    fn WaitForMultipleObjects(n: u32, h: *const u64, all: Bool, ms: u32) -> u32 {
        let list: Option<Vec<_>> = (0..n as usize).map(|i| waitable(*h.add(i))).collect();
        let Some(list) = list else { return u32::MAX };
        waited(wait(&list, all != 0, ms))
    }
    fn WaitForMultipleObjectsEx(n: u32, h: *const u64, all: Bool, ms: u32, a: Bool) -> u32 {
        if a != 0 && called() { return 192; }
        WaitForMultipleObjects(n, h, all, ms)
    }
    fn CreateEventW(_s: u64, manual: Bool, set: Bool, _n: u64) -> u64 { new_event(manual, set) }
    fn CreateEventA(_s: u64, manual: Bool, set: Bool, _n: u64) -> u64 { new_event(manual, set) }
    fn CreateEventExW(_s: u64, _n: u64, f: u32, _a: u32) -> u64 {
        new_event((f & 1) as Bool, (f & 2) as Bool)
    }
    fn SetEvent(h: u64) -> Bool { set_event(h, true) }
    fn ResetEvent(h: u64) -> Bool { set_event(h, false) }
    fn CreateMutexW(_s: u64, own: Bool, _n: u64) -> u64 { set_error(0); new_mutex(own) }
    fn CreateMutexA(_s: u64, own: Bool, _n: u64) -> u64 { set_error(0); new_mutex(own) }
    fn CreateMutexExW(_s: u64, _n: u64, f: u32, _a: u32) -> u64 { new_mutex(f as Bool & 1) }
    fn ReleaseMutex(h: u64) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        if let State::Mutex { owner, depth } = &mut *lock(&w.state) {
            if *depth == 0 || *owner != thread_id() {
                set_error(288);
                return 0;
            }
            *depth -= 1;
        }
        changed();
        1
    }
    fn CreateSemaphoreW(_s: u64, n: i32, most: i32, _n: u64) -> u64 { new_semaphore(n, most) }
    fn CreateSemaphoreA(_s: u64, n: i32, most: i32, _n: u64) -> u64 { new_semaphore(n, most) }
    fn CreateSemaphoreExW(_s: u64, n: i32, most: i32, _n: u64, _f: u32, _a: u32) -> u64 {
        new_semaphore(n, most)
    }
    fn ReleaseSemaphore(h: u64, n: i32, was: *mut i32) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        if let State::Semaphore { count, most } = &mut *lock(&w.state) {
            if n <= 0 || count.checked_add(n).is_none_or(|c| c > *most) {
                set_error(298);
                return 0;
            }
            if !was.is_null() {
                *was = *count;
            }
            *count += n;
        }
        changed();
        1
    }
    fn CreateWaitableTimerW(_s: u64, manual: Bool, _n: u64) -> u64 { new_timer(manual != 0) }
    fn CreateWaitableTimerA(_s: u64, manual: Bool, _n: u64) -> u64 { new_timer(manual != 0) }
    fn CreateWaitableTimerExW(_s: u64, _n: u64, f: u32, _a: u32) -> u64 { new_timer(f & 1 != 0) }
    fn SetWaitableTimer(h: u64, at: *const i64, ms: i32, _f: u64, _a: u64, _r: Bool) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        if let State::Timer { due, every, .. } = &mut *lock(&w.state) {
            *due = Some(when(*at));
            *every = Duration::from_millis(ms.max(0) as u64);
        }
        changed();
        1
    }
    fn CancelWaitableTimer(h: u64) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        if let State::Timer { due, .. } = &mut *lock(&w.state) {
            *due = None;
        }
        1
    }
    fn CreateIoCompletionPort(f: u64, port: u64, _key: u64, _n: u32) -> u64 {
        if f != u64::MAX {
            set_error(87);
            return 0;
        }
        if port != 0 {
            return port;
        }
        handle(Object::Wait(Waitable::new(State::Port(VecDeque::new()), 0)))
    }
    fn PostQueuedCompletionStatus(h: u64, n: u32, key: u64, o: u64) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        if let State::Port(q) = &mut *lock(&w.state) {
            q.push_back([key, o, n as u64]);
        }
        changed();
        1
    }
    fn GetQueuedCompletionStatusEx(h: u64, to: *mut u64, n: u32, got: *mut u32, ms: u32, _a: Bool) -> Bool {
        let Some(w) = waitable(h) else { return 0 };
        *got = 0;
        if wait(std::slice::from_ref(&w), false, ms).is_none() {
            set_error(258);
            return 0;
        }
        if let State::Port(q) = &mut *lock(&w.state) {
            for i in 0..n as usize {
                let Some([key, o, n]) = q.pop_front() else { break };
                let e = to.add(4 * i);
                (*e, *e.add(1), *e.add(2), *e.add(3)) = (key, o, 0, n);
                *got += 1;
            }
        }
        1
    }

    fn InitializeCriticalSection(p: u64) { init_section(p) }
    fn InitializeCriticalSectionAndSpinCount(p: u64, _n: u32) -> Bool { init_section(p); 1 }
    fn InitializeCriticalSectionEx(p: u64, _n: u32, _f: u32) -> Bool { init_section(p); 1 }
    fn DeleteCriticalSection(_p: u64) {}
    fn EnterCriticalSection(p: u64) { enter(p, false); }
    fn TryEnterCriticalSection(p: u64) -> Bool { enter(p, true) as Bool }
    fn LeaveCriticalSection(p: u64) { leave(p) }
    fn InitializeSRWLock(p: u64) { *(p as *mut u64) = 0; }
    fn AcquireSRWLockExclusive(p: u64) { slim(p, true, false); }
    fn AcquireSRWLockShared(p: u64) { slim(p, false, false); }
    fn TryAcquireSRWLockExclusive(p: u64) -> u8 { slim(p, true, true) as u8 }
    fn TryAcquireSRWLockShared(p: u64) -> u8 { slim(p, false, true) as u8 }
    fn ReleaseSRWLockExclusive(p: u64) { slim_release(p, true) }
    fn ReleaseSRWLockShared(p: u64) { slim_release(p, false) }
    fn InitializeConditionVariable(p: u64) { *(p as *mut u64) = 0; }
    fn SleepConditionVariableCS(p: u64, cs: u64, ms: u32) -> Bool {
        let seen = word(p).load(SeqCst);
        leave(cs);
        let ok = futex_wait(word(p), seen, ms);
        enter(cs, false);
        if !ok {
            set_error(1460);
        }
        ok as Bool
    }
    fn SleepConditionVariableSRW(p: u64, l: u64, ms: u32, f: u32) -> Bool {
        let seen = word(p).load(SeqCst);
        slim_release(l, f & 1 == 0);
        let ok = futex_wait(word(p), seen, ms);
        slim(l, f & 1 == 0, false);
        if !ok {
            set_error(1460);
        }
        ok as Bool
    }
    fn WakeConditionVariable(p: u64) {
        word(p).fetch_add(1, SeqCst);
        futex_wake(word(p), 1);
    }
    fn WakeAllConditionVariable(p: u64) {
        word(p).fetch_add(1, SeqCst);
        futex_wake(word(p), i32::MAX);
    }
    fn WaitOnAddress(p: *const u8, old: *const u8, n: usize, ms: u32) -> Bool {
        let (m, c) = address(p as u64);
        let g = lock(m);
        let same = match n {
            1 => (*(p as *const std::sync::atomic::AtomicU8)).load(SeqCst) == *old,
            2 => (*(p as *const std::sync::atomic::AtomicU16)).load(SeqCst) == *(old as *const u16),
            4 => (*(p as *const AtomicU32)).load(SeqCst) == *(old as *const u32),
            _ => (*(p as *const AtomicU64)).load(SeqCst) == *(old as *const u64),
        };
        if !same {
            return 1;
        }
        if ms == u32::MAX {
            drop(c.wait(g));
            return 1;
        }
        let r = c.wait_timeout(g, Duration::from_millis(ms as u64));
        if r.is_ok_and(|r| r.1.timed_out()) {
            set_error(1460);
            return 0;
        }
        1
    }
    fn WakeByAddressSingle(p: u64) { wake_address(p) }
    fn WakeByAddressAll(p: u64) { wake_address(p) }
    fn InitOnceExecuteOnce(p: u64, f: u64, arg: u64, out: *mut u64) -> Bool {
        let w = word(p);
        loop {
            match w.compare_exchange(0, 1, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(2) => return 1,
                Err(v) => _ = futex_wait(w, v, u32::MAX),
            }
        }
        let f: unsafe extern "win64" fn(u64, u64, *mut u64) -> Bool = std::mem::transmute(f);
        let ok = f(p, arg, out);
        w.store(if ok != 0 { 2 } else { 0 }, SeqCst);
        futex_wake(w, i32::MAX);
        ok
    }
    fn InitializeSListHead(p: u64) { std::ptr::write_bytes(p as *mut u8, 0, 16); }

    fn TlsAlloc() -> u32 { new_slot() }
    fn TlsFree(_i: u32) -> Bool { 1 }
    fn TlsGetValue(i: u32) -> u64 { set_error(0); slot(i, None) }
    fn TlsSetValue(i: u32, v: u64) -> Bool { slot(i, Some(v)); 1 }
    fn FlsAlloc(_f: u64) -> u32 { new_slot() }
    fn FlsFree(_i: u32) -> Bool { 1 }
    fn FlsGetValue(i: u32) -> u64 { set_error(0); slot(i, None) }
    fn FlsSetValue(i: u32, v: u64) -> Bool { slot(i, Some(v)); 1 }
}
