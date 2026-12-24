//! A context: the state of a program's drawing, which the processor loads
//! before it runs the program's ring and saves afterwards.

use crate::null_state;
use crate::ring::{self, Ring, pipe};
use crate::space::Space;
use crate::{Error, Host, PAGE, Page, regs};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// Where every space has the batch that sets the first state: near the end,
/// where Mesa puts nothing.
const FIRST_BATCH: u64 = (1 << crate::SPACE_BITS) - 16 * PAGE;
/// A place to write to in the context's first page.
const SCRATCH: u32 = 0x34 * 4;
/// Registers start in the second page.
const REGISTERS: usize = 1;

// Where the values of registers are in that page.
const HEAD: usize = 0x05;
const TAIL: usize = 0x07;
const START: usize = 0x09;
const CTL: usize = 0x0b;
const SWITCH_BATCH: usize = 0x1b;
const SWITCH_BATCH_AT: usize = 0x1d;
const ROOT_HIGH: usize = 0x31;
const ROOT_LOW: usize = 0x33;

pub struct Context<H: Host> {
    pub(crate) state: Vec<Page<H>>,
    pub(crate) ring: Ring<H>,
    /// Their places in the GGTT, given by the engine.
    pub(crate) state_at: u32,
    pub(crate) ring_at: u32,
    pub(crate) id: u32,
    pub space: Arc<Space<H>>,
    /// It has run its first batch.
    started: bool,
    /// It was running when the processor stopped answering: its state is
    /// lost.
    pub(crate) lost: bool,
}

impl<H: Host> Context<H> {
    /// The pages the processor saves the render engine's state to.
    const STATE_PAGES: usize = 20;

    pub(crate) fn new(host: &'static H, space: Arc<Space<H>>) -> Result<Self, Error> {
        Ok(Context {
            state: Page::many(host, Self::STATE_PAGES)?,
            ring: Ring::new(host)?,
            state_at: 0,
            ring_at: 0,
            id: 0,
            space,
            started: false,
            lost: false,
        })
    }

    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// The registers to load the first time. The processor overwrites them
    /// with what it saves, in the same places.
    pub(crate) fn fill(&self, switch_batch: (u32, usize)) {
        const INHIBIT_RESTORE: u32 = 1 << 0;
        const RESTREAMER: u32 = 1 << 1;
        const INHIBIT_SAVE: u32 = 1 << 2;
        const INHIBIT_SYNC_SWITCH: u32 = 1 << 3;
        const FIRST: [u32; 14] = [
            0x244, 0x34, 0x30, 0x38, 0x3c, 0x168, 0x140, 0x110, 0x11c, 0x114, 0x118, 0x1c0, 0x1c4,
            0x1c8,
        ];
        const SECOND: [u32; 9] = [
            0x3a8, 0x28c, 0x288, 0x284, 0x280, 0x27c, 0x278, 0x274, 0x270,
        ];
        let page = &self.state[REGISTERS];
        let block = |at: usize, list: &[u32], posted: u32| {
            page.set(at, ring::load_imm(list.len()) | posted);
            for (i, reg) in list.iter().enumerate() {
                page.set(at + 1 + 2 * i, regs::RENDER + reg);
            }
        };
        block(1, &FIRST, ring::LOAD_POSTED);
        block(0x21, &SECOND, ring::LOAD_POSTED);
        block(0x41, &[0xc8], 0);
        page.set(0x44, ring::BATCH_END);

        let control =
            regs::on(INHIBIT_SYNC_SWITCH | INHIBIT_RESTORE) | regs::off(INHIBIT_SAVE | RESTREAMER);
        page.set(3, control);
        page.set(START, self.ring_at);
        page.set(HEAD, 0);
        page.set(CTL, (Ring::<H>::BYTES - PAGE as u32) | 1);
        let root = self.space.root();
        page.set(ROOT_HIGH, (root >> 32) as u32);
        page.set(ROOT_LOW, root as u32);
        // Commands to run whenever it is loaded, counted in cache lines,
        // and where in the loading.
        let (at, words) = switch_batch;
        page.set(SWITCH_BATCH, at | (words / 16) as u32);
        page.set(SWITCH_BATCH_AT, 0x17 << 6);
    }

    /// Commands that run the batch at `batch`, and then write `number` to
    /// `done` in the GGTT.
    pub(crate) fn write_batch(
        &mut self,
        batch: u64,
        done: u32,
        number: u32,
        errata: &[(u32, u32)],
    ) {
        let mut c: Vec<u32> = Vec::new();
        c.extend(ring::pipe_control(pipe::INVALIDATE, SCRATCH, 0));
        if !self.started {
            self.started = true;
            c.push(ring::load_imm(errata.len()));
            c.extend(errata.iter().flat_map(|&(reg, value)| [reg, value]));
            c.push(ring::NOOP);
            c.extend(ring::pipe_control(pipe::INVALIDATE, SCRATCH, 0));
            start_batch(&mut c, FIRST_BATCH);
        }
        start_batch(&mut c, batch);
        c.extend(ring::pipe_control(pipe::FINISH, 0, 0));
        // (The write apart from the flush: together they are not in order.)
        let write = pipe::FLUSH | pipe::STALL | pipe::WRITE | pipe::GLOBAL;
        c.extend(ring::pipe_control(write, done, number));
        c.extend([ring::USER_INTERRUPT, ring::ARBITRATE | 1]);
        self.ring.write(&c);
        self.state[REGISTERS].set(TAIL, self.ring.tail);
    }

    /// What the engine is given to run it.
    pub(crate) fn descriptor(&self) -> (u32, u32) {
        const VALID: u32 = 1 << 0;
        const RESTORE: u32 = 1 << 2;
        const SPACE_48: u32 = 3 << 3;
        const COHERENT: u32 = 1 << 5;
        const PRIVILEGE: u32 = 1 << 8;
        let low = self.state_at | VALID | RESTORE | SPACE_48 | COHERENT | PRIVILEGE;
        (low, self.id)
    }
}

fn start_batch(c: &mut Vec<u32>, at: u64) {
    c.extend([
        ring::ARBITRATE | 1,
        ring::BATCH_START | ring::BATCH_USER,
        at as u32,
        (at >> 32) as u32,
        ring::ARBITRATE,
        ring::NOOP,
    ]);
}

/// The batch that gives a context its first state.
pub(crate) struct FirstBatch<H: Host>(Page<H>);

impl<H: Host> FirstBatch<H> {
    pub fn new(host: &'static H) -> Result<Self, Error> {
        const _: () = assert!(null_state::WORDS <= PAGE as usize / 4);
        let page = Page::new(host)?;
        for (i, word) in null_state::BATCH {
            page.set(i as usize, word);
        }
        for i in null_state::ADDRESSES {
            let at = FIRST_BATCH + page.get(i) as u64;
            page.set(i, at as u32);
            page.set(i + 1, (at >> 32) as u32);
        }
        Ok(FirstBatch(page))
    }

    pub fn map(&self, space: &Space<H>) -> Result<(), Error> {
        space.map(FIRST_BATCH, &[self.0.phys])
    }
}

/// Commands the processor runs while it loads a context.
pub(crate) fn switch_batch(scratch: u32) -> Vec<u32> {
    const FLUSH_COHERENT: u32 = 0x4040_0000 | 1 << 21;
    let mut c = Vec::new();
    c.push(ring::ARBITRATE);
    // Writes the coherent lines of the L3 cache back.
    c.extend([ring::STORE_REG | ring::GLOBAL, regs::L3SQC4, scratch, 0]);
    c.extend([ring::load_imm(1), regs::L3SQC4, FLUSH_COHERENT]);
    c.extend(ring::pipe_control(pipe::STALL | pipe::DATA_FLUSH, 0, 0));
    c.extend([ring::LOAD_MEM | ring::GLOBAL, regs::L3SQC4, scratch, 0]);
    // Clears the memory that threads share.
    let clear = pipe::FLUSH_L3 | pipe::IN_STATUS | pipe::STALL | pipe::WRITE;
    c.extend(ring::pipe_control(clear, SCRATCH, 0));
    c.push(ring::ARBITRATE | 1);
    c.resize(c.len().next_multiple_of(16), ring::NOOP);
    c
}
