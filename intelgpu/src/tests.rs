use crate::model::{Model, ModelHost};
use crate::{Chip, Context, Engine, Error, Host, PAGE, Space, find, regs, ring};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Memory: pages of the test's own, by their addresses.
struct Machine {
    model: Mutex<Model>,
    pages: AtomicUsize,
    /// Pages it may still take.
    left: AtomicUsize,
    time: AtomicU64,
}

fn page() -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(PAGE as usize, PAGE as usize).unwrap()
}

impl ModelHost for Machine {
    fn with<T>(&self, f: impl FnOnce(&mut Model) -> T) -> T {
        f(&mut self.model.lock().unwrap())
    }
    fn alloc(&self) -> Option<u64> {
        let take = |left: usize| left.checked_sub(1);
        self.left
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, take)
            .ok()?;
        self.pages.fetch_add(1, Ordering::Relaxed);
        Some(unsafe { std::alloc::alloc_zeroed(page()) } as u64)
    }
    fn free(&self, p: u64) {
        self.pages.fetch_sub(1, Ordering::Relaxed);
        self.left.fetch_add(1, Ordering::Relaxed);
        unsafe { std::alloc::dealloc(p as *mut u8, page()) };
    }
    fn at(&self, p: u64) -> *mut u32 {
        p as *mut u32
    }
    fn now_us(&self) -> u64 {
        self.time.fetch_add(1, Ordering::Relaxed)
    }
}

const GGTT: u32 = 1 << 20;

fn machine() -> &'static Machine {
    std::boxed::Box::leak(std::boxed::Box::new(Machine {
        model: Mutex::new(Model::new(|p| (p != 0).then_some(p as *mut u32))),
        pages: AtomicUsize::new(0),
        left: AtomicUsize::new(100_000),
        time: AtomicU64::new(0),
    }))
}

fn chip() -> Chip {
    find(0x1616).unwrap()
}

fn engine(m: &'static Machine) -> Engine<Machine> {
    Engine::new(m, chip(), GGTT).unwrap()
}

fn context(e: &mut Engine<Machine>) -> Context<Machine> {
    let space = e.space().unwrap();
    e.context(space).unwrap()
}

/// A page with a batch, mapped at `va`.
fn batch(m: &Machine, space: &Space<Machine>, va: u64, words: &[u32]) -> u64 {
    let p = Host::alloc(m).unwrap();
    for (i, &w) in words.iter().enumerate() {
        unsafe { Host::at(m, p).add(i).write(w) };
    }
    space.map(va, &[p]).unwrap();
    p
}

fn store(va: u64, value: u32) -> [u32; 5] {
    [
        0x1000_0002,
        va as u32,
        (va >> 32) as u32,
        value,
        0x0500_0000,
    ]
}

fn read(m: &Machine, p: u64, i: usize) -> u32 {
    unsafe { Host::at(m, p).add(i).read() }
}

#[test]
fn chips() {
    assert_eq!(find(0x1616).unwrap().gt, 2);
    assert_eq!(find(0x1602).unwrap().gt, 1);
    assert_eq!(find(0x1626).unwrap().gt, 3);
    // Haswell, Skylake, a network card.
    for other in [0x0a16, 0x1916, 0x1533, 0x1617, 0x1656] {
        assert_eq!(find(other), None);
    }
}

#[test]
fn topology() {
    let m = machine();
    let e = engine(m);
    let t = e.topology();
    assert_eq!((t.slices, t.subslices, t.total()), (1, 7, 22));
    assert_eq!(t.units[0], [0xfe, 0xfe, 0xff]);
    assert_eq!(e.clocks(), (300, 900));
    // The second slice's units lie over two registers.
    m.with(|m| {
        m.write(regs::FUSE2, 0b11 << 25 | 1 << 21);
        m.write(regs::EU_DISABLE[0], 0x8000_0000);
        m.write(regs::EU_DISABLE[1], 0x0000_0102);
    });
    let t = crate::Topology::read(m);
    assert_eq!((t.slices, t.subslices), (0b11, 0b110));
    assert_eq!(t.units, [[0, 0xff, 0xff], [0, 0xfd, 0xfe], [0; 3]]);
}

#[test]
fn space_maps() {
    let m = machine();
    let e = engine(m);
    let before = m.pages.load(Ordering::Relaxed);
    let s = e.space().unwrap();
    let pages: Vec<u64> = (0..1030).map(|_| Host::alloc(m).unwrap()).collect();
    // Over the ends of two tables.
    let va = 0x7f12_3450_0000 - 5 * PAGE;
    s.map(va, &pages).unwrap();
    for (i, p) in pages.iter().enumerate() {
        assert_eq!(s.translate(va + i as u64 * PAGE + 8), Some(p + 8));
    }
    assert_eq!(s.translate(va - 1), None);
    assert_eq!(s.translate(va + 1030 * PAGE), None);
    s.unmap(va + PAGE, 1);
    assert_eq!(s.translate(va), Some(pages[0]));
    assert_eq!(s.translate(va + PAGE), None);
    s.unmap(0x1000, 10);
    assert_eq!(s.map(0x1001, &pages[..1]), Err(Error::BadAddress));
    assert_eq!(s.map((1 << 48) - PAGE, &pages[..2]), Err(Error::BadAddress));
    assert_eq!(s.map(u64::MAX - 4095, &pages[..2]), Err(Error::BadAddress));
    drop(s);
    assert_eq!(m.pages.load(Ordering::Relaxed), before + 1030);
}

#[test]
fn runs_batches() {
    let m = machine();
    let mut e = engine(m);
    let mut c = context(&mut e);
    let target = batch(m, &c.space, 0x9000_0000_0000, &[]);
    // So many that the ring goes round.
    for i in 1..500u32 {
        let va = 0x10_0000 + (i as u64) * PAGE;
        batch(
            m,
            &c.space,
            va,
            &store(0x9000_0000_0000 + 4 * (i % 1024) as u64, i),
        );
        assert_eq!(e.run(&mut c, va), Ok(i));
        assert!(e.idle(), "batch {i}: {:?}", m.with(|m| m.trouble.clone()));
        assert_eq!(e.finished(), i);
        assert_eq!(read(m, target, i as usize % 1024), i);
        assert!(m.with(|m| m.interrupts()));
        e.acknowledge();
        assert!(!m.with(|m| m.interrupts()));
    }
    // The first state was set once, and its drawing done.
    assert_eq!(m.with(|m| (m.batches, m.drawings)), (500, 1));
}

#[test]
fn contexts_are_apart() {
    let m = machine();
    let mut e = engine(m);
    let mut cs: Vec<_> = (0..3).map(|_| context(&mut e)).collect();
    let mut targets = Vec::new();
    for (i, c) in cs.iter_mut().enumerate() {
        targets.push(batch(m, &c.space, 0x5000, &[]));
        batch(m, &c.space, 0x1000, &store(0x5000, 100 + i as u32));
    }
    for c in &mut cs {
        e.run(c, 0x1000).unwrap();
        assert!(e.idle());
    }
    for (i, &t) in targets.iter().enumerate() {
        assert_eq!(read(m, t, 0), 100 + i as u32);
    }
    // Two of the same space see the same.
    let space: Arc<_> = cs[0].space.clone();
    let mut twin = e.context(space).unwrap();
    batch(m, &twin.space, 0x2000, &store(0x5000, 7));
    e.run(&mut twin, 0x2000).unwrap();
    assert_eq!(read(m, targets[0], 0), 7);
}

#[test]
fn stray_writes_go_nowhere() {
    let m = machine();
    let mut e = engine(m);
    let mut c = context(&mut e);
    batch(m, &c.space, 0x1000, &store(0x1234_5678_9000, 1));
    e.run(&mut c, 0x1000).unwrap();
    assert!(e.idle());
    // An empty address: reads as nothing to do, and never ends.
    let mut c = context(&mut e);
    e.run(&mut c, 0x7000).unwrap();
    assert!(!e.idle());
}

#[test]
fn a_hang_costs_only_its_context() {
    let m = machine();
    let mut e = engine(m);
    let mut good = context(&mut e);
    let mut bad = context(&mut e);
    let target = batch(m, &good.space, 0x5000, &[]);
    batch(m, &good.space, 0x1000, &store(0x5000, 1));
    batch(m, &good.space, 0x2000, &store(0x5000, 2));
    batch(m, &bad.space, 0x1000, &[0x8000_0000]);
    e.run(&mut good, 0x1000).unwrap();
    assert!(e.idle());
    e.run(&mut bad, 0x1000).unwrap();
    assert!(!e.idle());
    assert_eq!(e.run(&mut good, 0x2000), Err(Error::Busy));
    assert!(e.describe().contains("batch 1 of 2"), "{}", e.describe());
    e.reset().unwrap();
    e.lose(&mut bad);
    assert!(bad.is_lost() && !good.is_lost());
    assert!(e.idle());
    assert_eq!(e.run(&mut good, 0x2000), Ok(3));
    assert!(e.idle());
    assert_eq!(read(m, target, 0), 2);
}

#[test]
fn gives_everything_back() {
    let m = machine();
    let mut e = engine(m);
    let before = m.pages.load(Ordering::Relaxed);
    for _ in 0..2000 {
        let c = context(&mut e);
        e.end(c);
    }
    assert_eq!(m.pages.load(Ordering::Relaxed), before);
    // Without memory it says so, and loses none.
    for n in 0..28 {
        m.left.store(n, Ordering::Relaxed);
        let made = e.space().and_then(|s| e.context(s));
        assert_eq!(made.err(), Some(Error::OutOfMemory));
        assert_eq!(m.left.load(Ordering::Relaxed), n);
    }
    m.left.store(1000, Ordering::Relaxed);
    drop(e);
    assert_eq!(m.pages.load(Ordering::Relaxed), 0);
}

#[test]
fn a_processor_that_does_not_answer() {
    struct Dead;
    impl Host for Dead {
        fn read(&self, _: u32) -> u32 {
            !0
        }
        fn write(&self, _: u32, _: u32) {}
        fn set_ggtt(&self, _: u32, _: u64) {}
        fn alloc(&self) -> Option<u64> {
            Some(unsafe { std::alloc::alloc_zeroed(page()) } as u64)
        }
        fn free(&self, p: u64) {
            unsafe { std::alloc::dealloc(p as *mut u8, page()) };
        }
        fn at(&self, p: u64) -> *mut u32 {
            p as *mut u32
        }
        fn now_us(&self) -> u64 {
            static T: AtomicU64 = AtomicU64::new(0);
            T.fetch_add(100, Ordering::Relaxed)
        }
    }
    assert!(matches!(
        Engine::new(&Dead, chip(), GGTT),
        Err(Error::NoAnswer(_))
    ));
}

#[test]
fn commands_are_the_ones_mesa_makes() {
    assert_eq!(ring::load_imm(1), 0x1100_0001);
    assert_eq!(ring::BATCH_START | ring::BATCH_USER, 0x1880_0101);
    assert_eq!(ring::PIPE_CONTROL, 0x7a00_0004);
    assert_eq!(ring::BATCH_END, 0x0500_0000);
}
