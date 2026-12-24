//! The render engine: its start, one batch after another, and its reset.

use crate::chip::{Chip, Topology};
use crate::context::{Context, FirstBatch, switch_batch};
use crate::regs::{self, off, on};
use crate::space::{Nothing, Space};
use crate::{Error, Host, PAGE, Page, wait_for};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The part of the GGTT for contexts, in pages: its end, as the firmware's
/// screen is at its start.
const PLACES: u32 = 16 * 1024;
const ENTRY: u64 = 1;

/// Pages of the GGTT that are free.
struct Places {
    first: u32,
    used: Vec<bool>,
}

impl Places {
    fn take(&mut self, n: usize) -> Result<u32, Error> {
        let mut run = 0;
        for i in 0..self.used.len() {
            run = if self.used[i] { 0 } else { run + 1 };
            if run == n {
                self.used[i + 1 - n..=i].fill(true);
                return Ok(self.first + (i + 1 - n) as u32);
            }
        }
        Err(Error::NoSpace)
    }

    fn give(&mut self, page: u32, n: usize) {
        let at = (page - self.first) as usize;
        self.used[at..at + n].fill(false);
    }
}

pub struct Engine<H: Host> {
    host: &'static H,
    chip: Chip,
    topology: Topology,
    places: Places,
    nothing: Arc<Nothing<H>>,
    first_batch: FirstBatch<H>,
    /// For the processor's own notes; the number of the last batch it
    /// finished is in it too.
    status: Page<H>,
    status_at: u32,
    /// The commands of each switch, and a scratch place behind them.
    _switch: Page<H>,
    switch: (u32, usize),
    /// The number of the last batch given to it.
    last: u32,
    running: bool,
    /// It said that it has put the last context away.
    stopped: bool,
    /// Events read so far.
    events: u32,
    next_id: u32,
}

/// Where in the status page the number is, in words.
const NUMBER: usize = 0x100;
/// The switch's scratch, in words from its page's start.
const SWITCH_SCRATCH: usize = 512;

impl<H: Host> Engine<H> {
    /// Starts the processor. `ggtt_pages`: the entries its global table
    /// has.
    pub fn new(host: &'static H, chip: Chip, ggtt_pages: u32) -> Result<Self, Error> {
        if ggtt_pages < 2 * PLACES {
            return Err(Error::NoSpace);
        }
        let nothing = Arc::new(Nothing::new(host)?);
        let mut e = Engine {
            host,
            chip,
            topology: Topology::default(),
            places: Places {
                // (Nothing in the last page: the processor reads ahead.)
                first: ggtt_pages - PLACES,
                used: alloc::vec![false; PLACES as usize - 1],
            },
            nothing,
            first_batch: FirstBatch::new(host)?,
            status: Page::new(host)?,
            status_at: 0,
            _switch: Page::new(host)?,
            switch: (0, 0),
            last: 0,
            running: false,
            stopped: true,
            events: 0,
            next_id: 0,
        };
        e.wake()?;
        e.topology = Topology::read(host);
        if e.topology.total() == 0 {
            return Err(Error::NoAnswer("it has no execution units"));
        }
        for i in 0..PLACES {
            host.set_ggtt(e.places.first + i, e.nothing.page() | ENTRY);
        }
        e.status_at = e.place(&[e.status.phys])?;
        let at = e.place(&[e._switch.phys])?;
        let commands = switch_batch(at + SWITCH_SCRATCH as u32 * 4);
        for (i, &c) in commands.iter().enumerate() {
            e._switch.set(i, c);
        }
        e.switch = (at, commands.len());
        e.reset()?;
        Ok(e)
    }

    pub fn chip(&self) -> Chip {
        self.chip
    }

    pub fn topology(&self) -> Topology {
        self.topology
    }

    /// Puts pages into the GGTT; their address there.
    fn place(&mut self, pages: &[u64]) -> Result<u32, Error> {
        let first = self.places.take(pages.len())?;
        for (i, page) in pages.iter().enumerate() {
            self.host.set_ggtt(first + i as u32, page | ENTRY);
        }
        self.host.write(regs::GGTT_FLUSH, 1);
        Ok(first * PAGE as u32)
    }

    fn unplace(&mut self, at: u32, n: usize) {
        let first = at / PAGE as u32;
        for i in 0..n as u32 {
            self.host.set_ggtt(first + i, self.nothing.page() | ENTRY);
        }
        self.host.write(regs::GGTT_FLUSH, 1);
        self.places.give(first, n);
    }

    /// Without this, its registers read as 0 when it sleeps.
    fn wake(&self) -> Result<(), Error> {
        self.host.write(regs::FORCEWAKE, off(0xffff));
        wait_for(self.host, regs::FORCEWAKE_ACK, 1, 0, 50_000);
        self.host.write(regs::FORCEWAKE, on(1));
        match wait_for(self.host, regs::FORCEWAKE_ACK, 1, 1, 50_000) {
            true => Ok(()),
            false => Err(Error::NoAnswer("it does not wake up")),
        }
    }

    /// Stops what runs, if something does, and starts over. The contexts
    /// stay, but for the state of the one that was running.
    pub fn reset(&mut self) -> Result<(), Error> {
        let h = self.host;
        h.write(regs::IRQ_MASTER, 0);
        // A reset in the middle of a batch can stop the whole PC: it is
        // asked to come to an end first, and to say when it has.
        h.write(regs::MODE, on(regs::MODE_STOP));
        wait_for(h, regs::MODE, regs::MODE_IDLE, regs::MODE_IDLE, 1000);
        const REQUEST: u32 = 1 << 0;
        const READY: u32 = 1 << 1;
        const BROKEN: u32 = 1 << 2;
        if h.read(regs::RESET_READY) & BROKEN != 0 {
            h.write(regs::RESET_READY, on(BROKEN));
            wait_for(h, regs::RESET_READY, BROKEN, 0, 1000);
        } else {
            h.write(regs::RESET_READY, on(REQUEST));
            wait_for(h, regs::RESET_READY, READY, READY, 1000);
        }
        // Twice: the first may be answered before all is still.
        let mut done = true;
        for _ in 0..2 {
            h.write(regs::RESET, regs::RESET_ALL);
            done &= wait_for(h, regs::RESET, regs::RESET_ALL, 0, 5000);
        }
        h.write(regs::RESET_READY, off(REQUEST));
        if !done {
            return Err(Error::NoAnswer("it does not come out of a reset"));
        }
        let settled = h.now_us() + 50;
        while h.now_us() < settled {
            core::hint::spin_loop();
        }
        self.wake()?;
        self.running = false;
        self.status.set(NUMBER, self.last);
        self.start()
    }

    fn start(&mut self) -> Result<(), Error> {
        let h = self.host;
        let set = |reg, bits| h.write(reg, h.read(reg) | bits);
        let clear = |reg, bits: u32| h.write(reg, h.read(reg) & !bits);

        // No sleeping: a switch of power states in the middle of a batch
        // needs more care than it saves.
        h.write(regs::RC_CONTROL, 0);

        // Errata of the graphics part (Broadwell's).
        set(regs::GAM_ECOCHK, 1 << 6);
        clear(regs::FF_THREAD_MODE, 1 << 19 | 1 << 15);
        h.write(regs::PSMI, on(1 << 12));
        set(regs::UCGCTL6, 1 << 14);
        set(regs::UCGCTL1, 1 << 16);
        let gating = h.read(regs::MISCCPCTL);
        h.write(regs::MISCCPCTL, gating & !1);
        let credits = h.read(regs::L3SQC1) & !(0x1f << 19 | 0x1f << 14);
        h.write(regs::L3SQC1, credits | 15 << 19 | 1 << 14);
        h.read(regs::L3SQC1);
        let settled = h.now_us() + 2;
        while h.now_us() < settled {
            core::hint::spin_loop();
        }
        h.write(regs::MISCCPCTL, gating);
        h.write(regs::L3_LRA, 0x67f1_427f);
        h.write(regs::GTT_CACHE, 0);

        // The kinds of caching: 0 and 4 are what the tables here use.
        const UNCACHED: u64 = 0;
        const COMBINED: u64 = 1;
        const THROUGH: u64 = 2;
        const BACK: u64 = 3;
        const LAST_CACHE: u64 = 1 << 2;
        const BOTH_CACHES: u64 = 2 << 2;
        let kinds = [
            BACK | LAST_CACHE,
            COMBINED | BOTH_CACHES,
            THROUGH | BOTH_CACHES,
            UNCACHED,
            BACK | BOTH_CACHES,
            BACK | BOTH_CACHES | 1 << 4,
            BACK | BOTH_CACHES | 2 << 4,
            BACK | BOTH_CACHES | 3 << 4,
        ];
        let pat = (0..8).fold(0, |pat, i| pat | kinds[i] << (8 * i));
        h.write(regs::PAT[0], pat as u32);
        h.write(regs::PAT[1], (pat >> 32) as u32);
        h.write(regs::GGTT_FLUSH, 1);

        // Interrupts: only the render engine's.
        for group in regs::IRQ_GROUPS {
            h.write(group + 4, !0);
            h.write(group + 12, 0);
            h.write(group + 8, !0);
            h.write(group + 8, !0);
        }
        let ours = regs::IRQ_USER | regs::IRQ_SWITCH | regs::IRQ_ERROR;
        h.write(regs::IRQ_GT + 4, !ours);
        h.write(regs::IRQ_GT + 12, ours);
        h.write(regs::IRQ_MASTER, regs::IRQ_MASTER_ON);

        // The engine, with lists of contexts to run.
        h.write(regs::STATUS_MASK, !0);
        h.write(regs::RING_MODE, on(regs::RING_MODE_LISTS));
        h.write(regs::MODE, off(regs::MODE_STOP));
        h.write(regs::STATUS_PAGE, self.status_at);
        h.read(regs::STATUS_PAGE);
        h.write(regs::ERROR_MASK, !0);
        h.write(regs::ERROR, !0);
        h.write(regs::ERROR_MASK, !1);
        let last = regs::EVENTS_LEN - 1;
        h.write(regs::EVENTS_POINTER, 0xffff << 16 | last << 8 | last);
        self.events = h.read(regs::EVENTS_POINTER) & 7;
        Ok(())
    }

    /// The clocks it can run at, lowest and highest, in MHz.
    pub fn clocks(&self) -> (u32, u32) {
        let v = self.host.read(regs::RP_CAPABLE);
        ((v >> 16 & 0xff) * 50, (v & 0xff) * 50)
    }

    /// Asks for the highest clock, or the lowest.
    pub fn hurry(&self, on: bool) {
        let v = self.host.read(regs::RP_CAPABLE);
        let clock = if on { v & 0xff } else { v >> 16 & 0xff };
        if clock != 0 {
            self.host.write(regs::RP_CONTROL, regs::RP_CONTROL_ON);
            self.host.write(regs::RP_REQUEST, clock << 24);
        }
    }

    /// An address space for contexts.
    pub fn space(&self) -> Result<Arc<Space<H>>, Error> {
        let space = Space::new(self.host, self.nothing.clone())?;
        self.first_batch.map(&space)?;
        Ok(Arc::new(space))
    }

    pub fn context(&mut self, space: Arc<Space<H>>) -> Result<Context<H>, Error> {
        let mut c = Context::new(self.host, space)?;
        let pages = |p: &[Page<H>]| p.iter().map(|p| p.phys).collect::<Vec<_>>();
        c.state_at = self.place(&pages(&c.state))?;
        c.ring_at = match self.place(&pages(&c.ring.pages)) {
            Ok(at) => at,
            Err(e) => {
                self.unplace(c.state_at, c.state.len());
                return Err(e);
            }
        };
        // (Of 20 bits, and none is 0.)
        self.next_id = self.next_id % 0xf_fffe + 1;
        c.id = self.next_id;
        c.fill(self.switch);
        Ok(c)
    }

    /// Ends a context that is not running.
    pub fn end(&mut self, c: Context<H>) {
        self.unplace(c.state_at, c.state.len());
        self.unplace(c.ring_at, c.ring.pages.len());
    }

    /// Runs the batch at `batch` in the context's space; the batch's
    /// number.
    pub fn run(&mut self, c: &mut Context<H>, batch: u64) -> Result<u32, Error> {
        if !self.idle() {
            return Err(Error::Busy);
        }
        self.last = self.last.wrapping_add(1);
        // Registers of the context that do not start as they should.
        let errata = [
            (regs::INSTPM, on(1 << 7)),
            (regs::MODE, on(1 << 14)),
            (regs::ROW_CHICKEN, on(1 << 8 | 1 << 5)),
            (regs::ROW_CHICKEN2, on(1 << 0)),
            (regs::HALF_SLICE_CHICKEN3, on(1 << 1)),
            (
                regs::HDC_CHICKEN0,
                on(1 << 11 | 1 << 5 | 1 << 4 | if self.chip.gt == 3 { 1 << 14 } else { 0 }),
            ),
            (regs::CACHE_MODE_0, off(1 << 2)),
            (regs::CACHE_MODE_1, on(1 << 6)),
            (regs::GT_MODE, off(1 << 7) | on(1 << 9)),
        ];
        let done = self.status_at + NUMBER as u32 * 4;
        c.write_batch(batch, done, self.last, &errata);
        let (low, high) = c.descriptor();
        // Two descriptors, the second (none) first.
        for word in [0, 0, high, low] {
            self.host.write(regs::SUBMIT, word);
        }
        self.running = true;
        self.stopped = false;
        Ok(self.last)
    }

    /// The number of the last batch it finished.
    pub fn finished(&self) -> u32 {
        self.status.get(NUMBER)
    }

    /// Whether it has finished all, and put the context's state away.
    pub fn idle(&mut self) -> bool {
        if !self.running {
            return true;
        }
        let to = self.host.read(regs::EVENTS_POINTER) & 7;
        while self.events != to && to < regs::EVENTS_LEN {
            self.events = (self.events + 1) % regs::EVENTS_LEN;
            let event = self.host.read(regs::EVENTS + 8 * self.events);
            self.stopped |= event & regs::EVENT_IDLE != 0;
        }
        self.host
            .write(regs::EVENTS_POINTER, 0x0700 << 16 | self.events << 8);
        self.running = !self.stopped || self.finished() != self.last;
        !self.running
    }

    /// Lets it send the next interrupt.
    pub fn acknowledge(&self) {
        self.host.write(regs::IRQ_MASTER, 0);
        let what = self.host.read(regs::IRQ_GT + 8);
        self.host.write(regs::IRQ_GT + 8, what);
        self.host.write(regs::IRQ_MASTER, regs::IRQ_MASTER_ON);
    }

    /// Where it is: another answer later means it is not stuck.
    pub fn progress(&self) -> [u32; 4] {
        [
            regs::ACTHD,
            regs::INSTDONE,
            regs::BATCH_NOW,
            regs::RING_HEAD,
        ]
        .map(|r| self.host.read(r))
    }

    /// Everything that says why it stopped.
    pub fn describe(&self) -> String {
        let r = |reg| self.host.read(reg);
        alloc::format!(
            "batch {} of {}, command {:#010x} at {:#x}:{:#010x}, ring {:#x}/{:#x} at {:#x}, \
             batch buffer {:#x}:{:#010x}, busy {:#010x}, errors {:#x}/{:#x}, \
             fault {:#x} ({:#x} {:#x}), run {:#x}, events {:#x}, irq {:#x}",
            self.finished(),
            self.last,
            r(regs::IPEHR),
            r(regs::ACTHD_HIGH),
            r(regs::ACTHD),
            r(regs::RING_HEAD),
            r(regs::RING_TAIL),
            r(regs::RING_START),
            r(regs::BATCH_NOW_HIGH),
            r(regs::BATCH_NOW),
            !r(regs::INSTDONE),
            r(regs::ERROR),
            r(regs::ERROR_NOW),
            r(regs::FAULT),
            r(regs::FAULT_DATA[0]),
            r(regs::FAULT_DATA[1]),
            r(regs::RUN_STATUS),
            r(regs::EVENTS_POINTER),
            r(regs::IRQ_GT + 8),
        )
    }

    /// The context's state was lost in a reset.
    pub fn lose(&self, c: &mut Context<H>) {
        c.lost = true;
    }
}

impl<H: Host> Drop for Engine<H> {
    /// It must not write to memory that is no longer its own.
    fn drop(&mut self) {
        let h = self.host;
        h.write(regs::IRQ_MASTER, 0);
        h.write(regs::MODE, on(regs::MODE_STOP));
        h.write(regs::RESET, regs::RESET_ALL);
        wait_for(h, regs::RESET, regs::RESET_ALL, 0, 5000);
        for i in 0..PLACES {
            h.set_ggtt(self.places.first + i, 0);
        }
        h.write(regs::GGTT_FLUSH, 1);
        h.write(regs::FORCEWAKE, off(1));
    }
}
