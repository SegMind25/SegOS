//! Intel's graphics in PCs with their processors (the crate `intelgpu` has
//! what is said to them). This is the hardware's side of it: programs'
//! batches run one after another, in the order they came, and one that
//! does not end costs its program's context and nothing else. The
//! screen stays the firmware's: programs draw into memory.
//!
//! A processor that stops the whole PC cannot be helped by a driver. So
//! that this happens once at most, the firmware keeps a note while the
//! graphics are new to this PC (see [`Trust`]).

use super::msi::Irq;
use super::pci;
use crate::drm::sync::Fence;
use crate::mm::{frame, phys_to_virt};
use crate::sync::{Mutex, Once, SpinLock};
use crate::task::wait::WaitQueue;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use intelgpu::{Chip, Engine, Error, Topology};

pub type Space = intelgpu::Space<Card>;

pub const PCI: pci::Driver = pci::Driver {
    name: "i915",
    takes: |d| chip(d).is_some(),
    start,
};

fn chip(d: &pci::Device) -> Option<Chip> {
    (d.vendor == 0x8086 && d.class == 0x03).then_some(())?;
    intelgpu::find(d.device)
}

#[cfg(not(feature = "gpu-model"))]
pub use hardware::Card;
#[cfg(feature = "gpu-model")]
pub use software::Card;

/// The device itself.
#[cfg(not(feature = "gpu-model"))]
mod hardware {
    use super::*;
    use crate::drivers::pci::Bar;
    use crate::mm::paging::map_device;

    pub struct Card {
        /// Where the registers are.
        regs: u64,
        /// The global translation table, and the entries it has.
        ggtt: u64,
        pub ggtt_pages: u32,
    }

    /// The registers this looks at are at the start of the first BAR; its
    /// second half is the table.
    const REGISTERS: u64 = 2 << 20;

    impl Card {
        pub fn new(d: &pci::Device) -> Result<Card, &'static str> {
            let Some(Bar::Memory { addr, size }) = d.bars[0] else {
                return Err("no registers");
            };
            if size < 2 * REGISTERS {
                return Err("too few registers");
            }
            d.enable();
            let regs = map_device(addr, REGISTERS).map_err(|_| "cannot map the registers")?;
            // How much of it the firmware has set up: 2, 4 or 8 MiB.
            let bytes = match d.addr.read16(0x50) >> 6 & 3 {
                0 => return Err("the firmware gave it no translation table"),
                n => (1u64 << n) << 20,
            };
            let bytes = bytes.min(size / 2);
            let ggtt = map_device(addr + size / 2, bytes).map_err(|_| "cannot map the table")?;
            let ggtt_pages = (bytes / 8) as u32;
            Ok(Card {
                regs,
                ggtt,
                ggtt_pages,
            })
        }

        pub fn after_write(&self) {}
    }

    impl intelgpu::Host for Card {
        fn read(&self, reg: u32) -> u32 {
            assert!((reg as u64) < REGISTERS);
            unsafe { ((self.regs + reg as u64) as *const u32).read_volatile() }
        }
        fn write(&self, reg: u32, value: u32) {
            assert!((reg as u64) < REGISTERS);
            unsafe { ((self.regs + reg as u64) as *mut u32).write_volatile(value) }
        }
        fn set_ggtt(&self, page: u32, entry: u64) {
            assert!(page < self.ggtt_pages);
            unsafe { ((self.ggtt + page as u64 * 8) as *mut u64).write_volatile(entry) }
        }
        fn alloc(&self) -> Option<u64> {
            frame::alloc_zeroed()
        }
        fn free(&self, page: u64) {
            frame::free(page)
        }
        fn at(&self, page: u64) -> *mut u32 {
            phys_to_virt(page).cast()
        }
        fn now_us(&self) -> u64 {
            crate::time::monotonic_ns() / 1000
        }
    }
}

/// A processor in software in its place, for the tests. (pci.rs shows a
/// device of QEMU's that does nothing here as an HD 5500.)
#[cfg(feature = "gpu-model")]
mod software {
    use super::*;
    use crate::mm::PAGE_SIZE;
    use intelgpu::model::{Model, ModelHost};

    pub struct Card {
        model: SpinLock<Model>,
        pub ggtt_pages: u32,
    }

    impl Card {
        pub fn new(_: &pci::Device) -> Result<Card, &'static str> {
            let at = |page| {
                let there = page / PAGE_SIZE < frame::total_count();
                (page != 0 && there).then(|| phys_to_virt(page).cast())
            };
            Ok(Card {
                model: SpinLock::new(Model::new(at)),
                ggtt_pages: 1 << 20,
            })
        }

        /// What it found wrong, and its interrupt.
        pub fn after_write(&self) {
            let (trouble, interrupts) = {
                let mut m = self.model.lock();
                let what = m.trouble.as_ref().filter(|t| !t.starts_with("said: "));
                let what = what.cloned();
                if let Some(t) = &what {
                    m.trouble = Some(alloc::format!("said: {t}"));
                }
                (what, m.interrupts())
            };
            if let Some(t) = trouble {
                crate::warn!("i915 model: wrong: {t}");
            }
            if let Some(gpu) = GPU.get().filter(|_| interrupts) {
                gpu.irq.notify();
            }
        }

        pub fn counts(&self) -> (u64, u64, u64) {
            let m = self.model.lock();
            (m.commands, m.batches, m.drawings)
        }
    }

    impl ModelHost for Card {
        fn with<T>(&self, f: impl FnOnce(&mut Model) -> T) -> T {
            f(&mut self.model.lock())
        }
        fn alloc(&self) -> Option<u64> {
            frame::alloc_zeroed()
        }
        fn free(&self, page: u64) {
            frame::free(page)
        }
        fn at(&self, page: u64) -> *mut u32 {
            phys_to_virt(page).cast()
        }
        fn now_us(&self) -> u64 {
            crate::time::monotonic_ns() / 1000
        }
    }
}

static CARD: Once<Card> = Once::new();
static GPU: Once<Gpu> = Once::new();

/// The graphics processor, while it works.
pub fn gpu() -> Option<&'static Gpu> {
    GPU.get().filter(|g| !g.dead.load(Ordering::Relaxed))
}

fn start(d: &pci::Device) -> Result<(), &'static str> {
    let chip = chip(d).ok_or("not one of these")?;
    if CARD.get().is_some() {
        return Err("one is enough");
    }
    let trust = Trust::look();
    if trust == Trust::Off {
        return Err("3D is off (`segos-hardware --3d on` turns it on)");
    }
    let card = Card::new(d)?;
    let card = CARD.call_once(|| card);
    if trust == Trust::New {
        Trust::Trying.note();
    }
    let engine = Engine::new(card, chip, card.ggtt_pages).map_err(reason)?;
    let topology = engine.topology();
    let irq = super::msi::enable_msi(d)
        .or_else(super::msi::soft)
        .ok_or("no interrupt left")?;
    let (low, high) = engine.clocks();
    let gpu = GPU.call_once(|| Gpu {
        device: d.clone(),
        chip,
        topology,
        run: Mutex::new(Run {
            engine,
            now: None,
            looks: 0,
            place: [0; 4],
        }),
        queue: SpinLock::new(VecDeque::new()),
        busy: AtomicBool::new(false),
        work: WaitQueue::new(),
        irq,
        dead: AtomicBool::new(false),
        resets: AtomicU32::new(0),
        batches: AtomicU64::new(0),
        trust: SpinLock::new(trust),
    });
    crate::task::spawn_named("i915", || gpu.serve());
    if let Err(e) = gpu.check() {
        gpu.dead.store(true, Ordering::Relaxed);
        return Err(e);
    }
    crate::info!(
        "i915: {}, {} units, {low} to {high} MHz: programs can draw with it",
        chip.name,
        topology.total()
    );
    // (It answers, and nothing of a program's has run yet.)
    if trust == Trust::New {
        *gpu.trust.lock() = Trust::Starts;
        Trust::Starts.note();
    }
    crate::drm::new_render_node();
    Ok(())
}

fn reason(e: Error) -> &'static str {
    match e {
        Error::NoAnswer(what) => what,
        Error::OutOfMemory => "out of memory",
        Error::NoSpace => "its translation table is too small",
        Error::Busy => "it is busy",
        Error::BadAddress => "a bad address",
    }
}

/// How far this PC's graphics have proved themselves, as a variable of the
/// firmware's, the one place that outlives a PC that stops. A PC that was
/// `Trying` when it stopped starts without 3D the next time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trust {
    /// Nothing known: no variable.
    New,
    /// It starts, and runs a batch of this driver's; no program's yet.
    Starts,
    Trying,
    Works,
    Off,
}

impl Trust {
    const NAME: &str = "SegosGraphics";
    /// 5e605036-1915-4d5a-8c5e-5e6057d3d3d3
    const GUID: crate::efi::Guid = [
        0x36, 0x50, 0x60, 0x5e, 0x15, 0x19, 0x5a, 0x4d, 0x8c, 0x5e, 0x5e, 0x60, 0x57, 0xd3, 0xd3,
        0xd3,
    ];
    /// Batches of programs, and seconds, after which it is trusted.
    const BATCHES: u64 = 500;
    const SECONDS: u64 = 20;

    fn look() -> Trust {
        let text = match crate::efi::get(Self::NAME, &Self::GUID) {
            Ok((_, text)) => text,
            Err(_) => return Trust::New,
        };
        match &text[..] {
            b"works" => Trust::Works,
            b"starts" => Trust::Starts,
            b"off" => Trust::Off,
            b"trying" => {
                crate::warn!("i915: the PC stopped while 3D was tried; it starts without");
                Trust::Off.note();
                Trust::Off
            }
            _ => Trust::New,
        }
    }

    fn note(self) {
        let text: &[u8] = match self {
            Trust::New => b"",
            Trust::Starts => b"starts",
            Trust::Trying => b"trying",
            Trust::Works => b"works",
            Trust::Off => b"off",
        };
        // Kept, and there while the system runs.
        const ATTRIBUTES: u32 = 7;
        if crate::efi::available() {
            let _ = crate::efi::set(Self::NAME, &Self::GUID, ATTRIBUTES, text);
        }
    }
}

/// A program's context, and an engine's place in it.
pub struct Context {
    /// None after it has been given back.
    inner: Mutex<Option<intelgpu::Context<Card>>>,
    /// Its batch did not end: it runs no more.
    pub lost: AtomicBool,
}

impl Drop for Context {
    fn drop(&mut self) {
        if let (Some(c), Some(gpu)) = (self.inner.get_mut().take(), GPU.get()) {
            gpu.run.lock().engine.end(c);
        }
    }
}

/// A batch to run.
pub struct Job {
    pub context: Arc<Context>,
    /// Where it starts in the context's space.
    pub batch: u64,
    pub fence: Arc<Fence>,
    /// What it uses, kept until it is done.
    pub keep: Vec<Arc<dyn Any + Send + Sync>>,
}

struct Run {
    engine: Engine<Card>,
    now: Option<Job>,
    /// How often the running one was looked at, and where it was.
    looks: u32,
    place: [u32; 4],
}

pub struct Gpu {
    pub device: pci::Device,
    pub chip: Chip,
    pub topology: Topology,
    run: Mutex<Run>,
    queue: SpinLock<VecDeque<Job>>,
    busy: AtomicBool,
    /// Wakes its thread when there is something to do.
    work: WaitQueue,
    irq: &'static Irq,
    /// It has failed too often, or does not come back from a reset.
    dead: AtomicBool,
    pub resets: AtomicU32,
    batches: AtomicU64,
    trust: SpinLock<Trust>,
}

/// How long until a running batch is looked at, how often it may be found
/// in the same place, and how often at all.
const LOOK_MS: u64 = 500;
const SAME_PLACE: u32 = 4;
const LOOKS: u32 = 60;
/// Resets until it is left alone.
const RESETS: u32 = 16;

impl Gpu {
    pub fn space(&self) -> Result<Arc<Space>, Error> {
        self.run.lock().engine.space()
    }

    pub fn context(&self, space: Arc<Space>) -> Result<Context, Error> {
        let c = self.run.lock().engine.context(space)?;
        Ok(Context {
            inner: Mutex::new(Some(c)),
            lost: AtomicBool::new(false),
        })
    }

    pub fn submit(&self, job: Job) {
        if self.dead.load(Ordering::Relaxed) {
            job.fence.finish(false);
            return;
        }
        self.progress_of_trust();
        self.queue.lock().push_back(job);
        self.pump();
        #[cfg(feature = "gpu-model")]
        self.count();
        if self.busy.load(Ordering::Acquire) {
            self.work.wake_all();
        }
    }

    fn progress_of_trust(&self) {
        static FIRST: AtomicU64 = AtomicU64::new(0);
        let now = crate::time::monotonic_ns();
        let n = self.batches.fetch_add(1, Ordering::Relaxed) + 1;
        let next = {
            let mut trust = self.trust.lock();
            let long = Trust::SECONDS * 1_000_000_000;
            let next = match *trust {
                Trust::Starts => {
                    FIRST.store(now, Ordering::Relaxed);
                    Trust::Trying
                }
                Trust::Trying
                    if n > Trust::BATCHES && now - FIRST.load(Ordering::Relaxed) > long =>
                {
                    Trust::Works
                }
                _ => return,
            };
            *trust = next;
            next
        };
        next.note();
    }

    /// Takes note of what has finished and starts the next.
    fn pump(&self) {
        let mut finished = Vec::new();
        {
            let mut run = self.run.lock();
            loop {
                if run.now.is_some() {
                    if !run.engine.idle() {
                        break;
                    }
                    finished.extend(run.now.take().map(|j| (j, true)));
                }
                let Some(job) = self.queue.lock().pop_front() else {
                    break;
                };
                let r = {
                    let mut c = job.context.inner.lock();
                    match c.as_mut().filter(|c| !c.is_lost()) {
                        Some(c) => run.engine.run(c, job.batch).is_ok(),
                        None => false,
                    }
                };
                if !r {
                    finished.push((job, false));
                    continue;
                }
                (run.looks, run.place) = (0, [0; 4]);
                run.now = Some(job);
                CARD.get().inspect(|c| c.after_write());
            }
            self.busy.store(run.now.is_some(), Ordering::Release);
        }
        // Outside the lock: the end of a job can be that of its context.
        for (job, well) in finished {
            job.fence.finish(well);
        }
    }

    /// Its thread: waits for the interrupts, and looks after what runs.
    fn serve(&self) {
        let busy = || self.busy.load(Ordering::Acquire);
        loop {
            self.work.wait_until(busy);
            self.run.lock().engine.hurry(true);
            loop {
                let ended = self.irq.wait(
                    || {
                        self.run.lock().engine.acknowledge();
                        self.pump();
                        !busy()
                    },
                    LOOK_MS,
                );
                if !ended {
                    self.look();
                    continue;
                }
                // More comes soon, as a rule.
                if !self.irq.wait(busy, 300) {
                    break;
                }
            }
            self.run.lock().engine.hurry(false);
        }
    }

    /// Whether what runs gets on; if not, that is its end.
    fn look(&self) {
        let mut run = self.run.lock();
        if run.now.is_none() || run.engine.idle() {
            return;
        }
        let place = run.engine.progress();
        run.looks += 1;
        if place != run.place {
            run.place = place;
            if run.looks < LOOKS {
                return;
            }
        } else if run.looks < SAME_PLACE {
            return;
        }
        let Some(job) = run.now.take() else { return };
        crate::error!("i915: a batch does not end: {}", run.engine.describe());
        job.context.lost.store(true, Ordering::Relaxed);
        if let Some(c) = job.context.inner.lock().as_mut() {
            run.engine.lose(c);
        }
        let resets = self.resets.fetch_add(1, Ordering::Relaxed) + 1;
        let back = run.engine.reset();
        let mut ended = Vec::new();
        ended.push(job);
        if back.is_err() || resets >= RESETS {
            crate::error!("i915: {back:?} after {resets} resets: no more 3D until a restart");
            self.dead.store(true, Ordering::Relaxed);
            ended.extend(core::mem::take(&mut *self.queue.lock()));
        }
        drop(run);
        for job in ended {
            job.fence.finish(false);
        }
        self.pump();
    }

    /// Runs a batch of its own, which writes a number, before any program
    /// may use it.
    fn check(&self) -> Result<(), &'static str> {
        const BATCH: u64 = 0x10_0000;
        const NUMBER: u32 = 0x5e60_5000;
        let page = frame::alloc_zeroed().ok_or("out of memory")?;
        let result = (|| {
            let space = self.space()?;
            space.map(BATCH, &[page])?;
            let context = Arc::new(self.context(space)?);
            // MI_STORE_DATA_IMM behind the batch, MI_BATCH_BUFFER_END.
            let words = [0x1000_0002, BATCH as u32 + 0x800, 0, NUMBER, 0x0500_0000];
            for (i, w) in words.iter().enumerate() {
                unsafe { phys_to_virt(page).cast::<u32>().add(i).write_volatile(*w) };
            }
            let fence = Fence::new();
            let start = crate::time::monotonic_ns();
            self.queue.lock().push_back(Job {
                context: context.clone(),
                batch: BATCH,
                fence: fence.clone(),
                keep: Vec::new(),
            });
            self.pump();
            self.work.wake_all();
            let _ = fence.wait(Some(5_000_000_000));
            let there = unsafe { phys_to_virt(page).add(0x800).cast::<u32>().read_volatile() };
            let us = (crate::time::monotonic_ns() - start) / 1000;
            crate::debug!("i915: the first batch took {us} us");
            Ok::<_, Error>(there == NUMBER && !context.lost.load(Ordering::Relaxed))
        })();
        match result {
            Ok(true) => {
                frame::free(page);
                Ok(())
            }
            // (The page is lost: it could still be written to.)
            Ok(false) => Err("it does not run commands"),
            Err(e) => Err(reason(e)),
        }
    }

    /// Its clock, in ticks of `chip.timestamp_hz`.
    pub fn timestamp(&self) -> u64 {
        use intelgpu::{Host, regs};
        let Some(card) = CARD.get() else { return 0 };
        // The high half again, in case the low one ran over.
        loop {
            let high = card.read(regs::TIMESTAMP + 4);
            let low = card.read(regs::TIMESTAMP);
            if card.read(regs::TIMESTAMP + 4) == high {
                return (high as u64) << 32 | low as u64;
            }
        }
    }
}

/// The PC turns off or restarts in good order: it did not stop on its own.
pub fn shut_down() {
    let Some(gpu) = GPU.get() else { return };
    if *gpu.trust.lock() == Trust::Trying {
        Trust::Starts.note();
    }
}

#[cfg(feature = "gpu-model")]
impl Gpu {
    /// Says now and then how many batches have come, for the tests.
    fn count(&self) {
        let n = self.batches.load(Ordering::Relaxed);
        if let Some(card) = CARD.get().filter(|_| n.is_multiple_of(100)) {
            let (commands, _, drawings) = card.counts();
            crate::info!(
                "i915 model: {n} batches of programs, {commands} commands, {drawings} drawings"
            );
        }
    }
}
