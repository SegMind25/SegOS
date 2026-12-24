//! A graphics processor in software: the registers a driver uses, the
//! translation tables, and the engine's reading of commands. It does what
//! commands do to memory and registers and draws nothing. What it finds
//! wrong it writes down and stops at, as the hardware would.

use crate::{Host, PAGE, regs, ring};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Commands it takes in one go before it calls a batch endless.
const MOST: usize = 4_000_000;
const DEPTH: usize = 3;

pub struct Model {
    regs: BTreeMap<u32, u32>,
    ggtt: BTreeMap<u32, u64>,
    submit: Vec<u32>,
    events: u32,
    /// How to reach a page of memory; None: there is no such.
    at: fn(u64) -> Option<*mut u32>,
    clock: u64,
    /// What was wrong.
    pub trouble: Option<String>,
    /// Commands read, batches run and drawings asked for.
    pub commands: u64,
    pub batches: u64,
    pub drawings: u64,
}

unsafe impl Send for Model {}

/// Where an address is meant.
#[derive(Clone, Copy)]
enum Memory {
    Global,
    /// In the space with this root.
    Of(u64),
}

type Did<T> = Result<T, String>;

impl Model {
    /// `clocks`: what the clock register says; `fuses`: the first of
    /// [`regs::FUSE2`] and [`regs::EU_DISABLE`].
    pub fn new(at: fn(u64) -> Option<*mut u32>) -> Model {
        let mut m = Model {
            regs: BTreeMap::new(),
            ggtt: BTreeMap::new(),
            submit: Vec::new(),
            events: 0,
            at,
            clock: 0,
            trouble: None,
            commands: 0,
            batches: 0,
            drawings: 0,
        };
        // An HD 5500: one slice of three subslices, one unit off in each
        // of two, as many are; 300 to 900 MHz.
        m.regs.insert(regs::FUSE2, 1 << 25);
        m.regs.insert(regs::EU_DISABLE[0], 0x00_0101);
        m.regs.insert(regs::RP_CAPABLE, 6 << 16 | 12 << 8 | 18);
        m
    }

    pub fn read(&mut self, reg: u32) -> u32 {
        let awake = self.reg(regs::FORCEWAKE) & 1 == 1;
        match reg {
            regs::FORCEWAKE_ACK => self.reg(regs::FORCEWAKE) & 1,
            regs::RP_CAPABLE => self.reg(reg),
            // Asleep, all of the graphics part reads as 0.
            0x2000..0x4_0000 if !awake => 0,
            regs::EVENTS_POINTER => self.events | self.reg(reg) & 0x700,
            regs::MODE => {
                let v = self.reg(reg);
                v | if v & regs::MODE_STOP != 0 {
                    regs::MODE_IDLE
                } else {
                    0
                }
            }
            regs::RESET_READY => (self.reg(reg) & 1) << 1 | self.reg(reg),
            regs::TIMESTAMP => {
                self.clock += 100;
                self.clock as u32
            }
            _ => self.reg(reg),
        }
    }

    fn reg(&self, reg: u32) -> u32 {
        self.regs.get(&reg).copied().unwrap_or(0)
    }

    fn set(&mut self, reg: u32, v: u32) {
        const MASKED: [u32; 15] = [
            regs::FORCEWAKE,
            regs::MODE,
            regs::RESET_READY,
            regs::RING_MODE,
            regs::CONTEXT_CONTROL,
            regs::PSMI,
            regs::INSTPM,
            regs::CACHE_MODE_0,
            regs::CACHE_MODE_1,
            regs::GT_MODE,
            regs::HDC_CHICKEN0,
            regs::HALF_SLICE_CHICKEN3,
            regs::ROW_CHICKEN,
            regs::ROW_CHICKEN2,
            regs::EVENTS_POINTER,
        ];
        let v = if MASKED.contains(&reg) {
            self.reg(reg) & !(v >> 16) | v & v >> 16
        } else {
            v
        };
        self.regs.insert(reg, v);
    }

    pub fn write(&mut self, reg: u32, v: u32) {
        match reg {
            regs::RESET => {
                self.events = regs::EVENTS_LEN - 1;
                self.trouble = None;
                self.submit.clear();
                self.regs.retain(|r, _| !(0x2000..0x2800).contains(r));
            }
            regs::SUBMIT => {
                self.submit.push(v);
                if self.submit.len() == 4 {
                    let s = core::mem::take(&mut self.submit);
                    if let Err(e) = self.start(&s) {
                        self.trouble = Some(e);
                    }
                }
            }
            regs::EVENTS_POINTER => {
                if v >> 16 & 7 == 7 {
                    self.events = v & 7;
                }
                self.set(reg, v);
            }
            r if r == regs::IRQ_GT + 8 => {
                let now = self.reg(r);
                self.regs.insert(r, now & !v);
            }
            _ => self.set(reg, v),
        }
    }

    pub fn set_ggtt(&mut self, page: u32, entry: u64) {
        self.ggtt.insert(page, entry);
    }

    /// Whether it wants to send an interrupt.
    pub fn interrupts(&self) -> bool {
        let r = |n| self.reg(regs::IRQ_GT + n);
        self.reg(regs::IRQ_MASTER) >> 31 == 1 && r(8) & r(12) & !r(4) != 0
    }

    fn interrupt(&mut self, bits: u32) {
        let r = regs::IRQ_GT + 8;
        let now = self.reg(r);
        self.regs.insert(r, now | bits);
    }

    fn word(&self, page: u64, at: u64) -> Did<*mut u32> {
        let p = (self.at)(page & !(PAGE - 1))
            .ok_or_else(|| alloc::format!("no memory at {page:#x}"))?;
        Ok(unsafe { p.add((at % PAGE) as usize / 4) })
    }

    /// The physical address of `va`, and whether it can be written.
    fn walk(&self, memory: Memory, va: u64) -> Did<(u64, bool)> {
        const ADDRESS: u64 = (1 << 48) - PAGE;
        match memory {
            Memory::Global => {
                let entry = self.ggtt.get(&((va >> 12) as u32)).copied().unwrap_or(0);
                if entry & 1 == 0 {
                    return Err(alloc::format!("GGTT fault at {va:#x}"));
                }
                Ok((entry & ADDRESS, true))
            }
            Memory::Of(root) => {
                let mut table = root;
                let mut writable = true;
                for level in (0..4).rev() {
                    let index = va >> (12 + 9 * level) & 511;
                    let slot = self.word(table, index * 8)?.cast::<u64>();
                    let entry = unsafe { slot.read_volatile() };
                    if entry & 1 == 0 {
                        return Err(alloc::format!("fault at {va:#x}, level {level}"));
                    }
                    writable &= entry & 2 != 0;
                    table = entry & ADDRESS;
                }
                Ok((table, writable))
            }
        }
    }

    fn load(&self, memory: Memory, va: u64) -> Did<u32> {
        let (page, _) = self.walk(memory, va)?;
        Ok(unsafe { self.word(page, va)?.read_volatile() })
    }

    fn store(&self, memory: Memory, va: u64, v: u32) -> Did<()> {
        let (page, writable) = self.walk(memory, va)?;
        // (What goes to a page for nothing is dropped.)
        if writable {
            unsafe { self.word(page, va)?.write_volatile(v) };
        }
        Ok(())
    }

    /// Runs the contexts of two descriptors, the second given first.
    fn start(&mut self, s: &[u32]) -> Did<()> {
        if self.trouble.is_some() {
            return Ok(()); // stopped: only a reset helps
        }
        if self.reg(regs::RING_MODE) & regs::RING_MODE_LISTS == 0 {
            return Err("not set to run lists".into());
        }
        if self.reg(regs::MODE) & regs::MODE_STOP != 0 {
            return Err("the engine is stopped".into());
        }
        if s[0] != 0 || s[1] != 0 {
            return Err("two contexts at once: not in this model".into());
        }
        let (id, desc) = (s[2], s[3]);
        if desc & 1 == 0 {
            return Err("a descriptor that is not valid".into());
        }
        self.event(1 << 0, id);
        self.context(desc)?;
        self.event(1 << 4 | regs::EVENT_IDLE, id);
        self.interrupt(regs::IRQ_SWITCH);
        Ok(())
    }

    fn event(&mut self, what: u32, id: u32) {
        self.events = (self.events + 1) % regs::EVENTS_LEN;
        self.regs.insert(regs::EVENTS + 8 * self.events, what);
        self.regs.insert(regs::EVENTS + 8 * self.events + 4, id);
    }

    fn context(&mut self, desc: u32) -> Did<()> {
        let status = (desc & !0xfff) as u64;
        let page = status + PAGE;
        // The page of registers is itself a batch: loads and an end.
        let mut at = page;
        let mut tail_at = None;
        let mut high = 0;
        let mut root = 0;
        let mut switch = (0, 0);
        loop {
            let c = self.load(Memory::Global, at)?;
            at += 4;
            if c == ring::NOOP {
                if at > page + 0x200 {
                    return Err("a context without registers".into());
                }
                continue;
            }
            if c == ring::BATCH_END {
                break;
            }
            if c & 0xff80_0000 != ring::LOAD_IMM {
                return Err(alloc::format!("{c:#x} in a context"));
            }
            for _ in 0..(c & 0xff).div_ceil(2) {
                let reg = self.load(Memory::Global, at)?;
                let v = self.load(Memory::Global, at + 4)?;
                match reg - regs::RENDER {
                    0x30 => tail_at = Some(at + 4),
                    0x274 => high = v,
                    0x270 => root = (high as u64) << 32 | v as u64,
                    0x1c4 => switch = (v & !0x3f, v & 0x3f),
                    _ => {}
                }
                self.set(reg, v);
                at += 8;
            }
        }
        if tail_at.is_none() || root == 0 {
            return Err("a context without a ring or a space".into());
        }
        let mut run = Run {
            space: Memory::Of(root),
            status,
            left: MOST,
        };
        if switch.1 != 0 {
            let from = switch.0 as u64;
            self.commands(&mut run, Memory::Global, from, from + switch.1 as u64 * 64)?;
        }
        let ctl = self.reg(regs::RING_CTL);
        if ctl & 1 == 0 {
            return Err("a ring that is off".into());
        }
        let size = (ctl & 0x1f_f000) + PAGE as u32;
        let start = self.reg(regs::RING_START) as u64;
        let (head, tail) = (self.reg(regs::RING_HEAD), self.reg(regs::RING_TAIL));
        if !tail.is_multiple_of(8) || tail >= size || head >= size {
            return Err(alloc::format!("a ring from {head:#x} to {tail:#x}"));
        }
        if tail < head {
            self.commands(
                &mut run,
                Memory::Global,
                start + head as u64,
                start + size as u64,
            )?;
            self.commands(&mut run, Memory::Global, start, start + tail as u64)?;
        } else {
            self.commands(
                &mut run,
                Memory::Global,
                start + head as u64,
                start + tail as u64,
            )?;
        }
        // Saves: the head has come to the tail.
        self.store(Memory::Global, page + 5 * 4, tail)
    }

    /// Reads commands from `at` until `end`, or the batch's own.
    fn commands(&mut self, run: &mut Run, memory: Memory, at: u64, end: u64) -> Did<()> {
        let (mut memory, mut at, mut end) = (memory, at, end);
        let mut back: Vec<(Memory, u64, u64)> = Vec::new();
        // The last ones, to say how it came to one it does not know.
        let mut past = [(0u64, 0u32); 4];
        while at < end {
            run.left -= 1;
            if run.left == 0 {
                return Err("a batch without an end".into());
            }
            self.commands += 1;
            let c = self.load(memory, at)?;
            let arg = |m: &Model, i: u64| m.load(memory, at + 4 * i);
            let address = |m: &Model, i| -> Did<u64> {
                Ok((arg(m, i)? & !3) as u64 | ((arg(m, i + 1)? & 0xffff) as u64) << 32)
            };
            let place = |global: bool| if global { Memory::Global } else { run.space };
            let op = c >> 23 & 0x3f;
            let len = match (c >> 29, op) {
                (0, 0..0x10) => 1,
                (0 | 2, _) => (c & 0xff) + 2,
                // PIPELINE_SELECT and 3DSTATE_VF_STATISTICS: a kind of its
                // own, without a length.
                (3, _) if c >> 27 & 3 == 1 => 1,
                (3, _) => (c & 0xff) + 2,
                _ => {
                    return Err(alloc::format!(
                        "command {c:#010x} at {at:#x}, after {past:x?}"
                    ));
                }
            } as u64;
            past.rotate_left(1);
            past[3] = (at, c);
            let next = at + 4 * len;
            match (c >> 29, op) {
                (0, 0x02) => self.interrupt(regs::IRQ_USER),
                (0, 0x0a) => match back.pop() {
                    Some(to) => {
                        (memory, at, end) = to;
                        continue;
                    }
                    None => return Ok(()),
                },
                (0, 0x00 | 0x05 | 0x08 | 0x0b..=0x0d) => {}
                (0, 0x1a) => {} // arithmetic
                (0, 0x1c) => {
                    // A wait: here nobody else could change the word.
                    let va = address(self, 2)?;
                    let there = self.load(place(c & ring::GLOBAL != 0), va)?;
                    let v = arg(self, 1)?;
                    let holds = match c >> 12 & 7 {
                        0 => there > v,
                        1 => there >= v,
                        2 => there < v,
                        3 => there <= v,
                        4 => there == v,
                        _ => there != v,
                    };
                    if !holds {
                        return Err(alloc::format!("waits for ever at {at:#x}"));
                    }
                }
                (0, 0x20) => {
                    let to = place(c & ring::GLOBAL != 0);
                    let va = address(self, 1)?;
                    for i in 0..len.saturating_sub(3) {
                        self.store(to, va + 4 * i, arg(self, 3 + i)?)?;
                    }
                }
                (0, 0x22) => {
                    for i in 0..(len - 1) / 2 {
                        let reg = arg(self, 1 + 2 * i)?;
                        let v = arg(self, 2 + 2 * i)?;
                        self.set(reg & 0x7f_fffc, v);
                    }
                }
                (0, 0x24) => {
                    let reg = arg(self, 1)?;
                    let v = self.read(reg);
                    self.store(place(c & ring::GLOBAL != 0), address(self, 2)?, v)?;
                }
                (0, 0x29) => {
                    let v = self.load(place(c & ring::GLOBAL != 0), address(self, 2)?)?;
                    let reg = arg(self, 1)?;
                    self.set(reg, v);
                }
                (0, 0x2a) => {
                    let v = self.read(arg(self, 1)?);
                    let reg = arg(self, 2)?;
                    self.set(reg, v);
                }
                (0, 0x2e) => {
                    let v = self.load(run.space, address(self, 3)?)?;
                    self.store(run.space, address(self, 1)?, v)?;
                }
                (0, 0x31) => {
                    let to = address(self, 1)?;
                    // The second level comes back to where it was started.
                    if matches!(memory, Memory::Global) || c & 1 << 22 != 0 {
                        if back.len() == DEPTH {
                            return Err("batches too deep".into());
                        }
                        back.push((memory, next, end));
                    }
                    memory = place(c & ring::BATCH_USER == 0);
                    self.batches += 1;
                    (at, end) = (to, u64::MAX);
                    continue;
                }
                (0, _) => return Err(alloc::format!("command {c:#010x} at {at:#x}")),
                (3, _) if c >> 16 == 0x7a00 => self.pipe(run, arg(self, 1)?, |i| arg(self, i))?,
                (3, _) if matches!(c >> 16, 0x7b00 | 0x7105) => self.drawings += 1,
                _ => {}
            }
            at = next;
        }
        Ok(())
    }

    fn pipe(&self, run: &Run, flags: u32, arg: impl Fn(u64) -> Did<u32>) -> Did<()> {
        use ring::pipe;
        let value = [arg(4)?, arg(5)?];
        let value = match flags >> 14 & 3 {
            0 => return Ok(()),
            1 => value,
            2 => [0; 2],
            _ => [self.clock as u32, (self.clock >> 32) as u32],
        };
        let mut va = (arg(2)? & !7) as u64 | ((arg(3)? & 0xffff) as u64) << 32;
        let memory = if flags & pipe::IN_STATUS != 0 {
            va += run.status;
            Memory::Global
        } else if flags & pipe::GLOBAL != 0 {
            Memory::Global
        } else {
            run.space
        };
        self.store(memory, va, value[0])?;
        self.store(memory, va + 4, value[1])
    }
}

/// What the context that runs has.
struct Run {
    space: Memory,
    status: u64,
    left: usize,
}

/// A host whose processor is a model: `with` gives the model.
pub trait ModelHost: Sync + 'static {
    fn with<T>(&self, f: impl FnOnce(&mut Model) -> T) -> T;
    fn alloc(&self) -> Option<u64>;
    fn free(&self, page: u64);
    fn at(&self, page: u64) -> *mut u32;
    fn now_us(&self) -> u64;
}

impl<T: ModelHost> Host for T {
    fn read(&self, reg: u32) -> u32 {
        self.with(|m| m.read(reg))
    }
    fn write(&self, reg: u32, value: u32) {
        self.with(|m| m.write(reg, value))
    }
    fn set_ggtt(&self, page: u32, entry: u64) {
        self.with(|m| m.set_ggtt(page, entry))
    }
    fn alloc(&self) -> Option<u64> {
        ModelHost::alloc(self)
    }
    fn free(&self, page: u64) {
        ModelHost::free(self, page)
    }
    fn at(&self, page: u64) -> *mut u32 {
        ModelHost::at(self, page)
    }
    fn now_us(&self) -> u64 {
        ModelHost::now_us(self)
    }
}
