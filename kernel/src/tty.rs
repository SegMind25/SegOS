//! The console terminal and its line discipline.
//!
//! Keyboard and serial input arrive here (from their interrupt handlers)
//! as bytes. In canonical mode (the default) the terminal collects a line
//! with editing (erase, kill, word erase), echoes it, and hands it to
//! `read` when Enter is pressed; `^D` ends input. In raw mode (what line
//! editors such as BusyBox's use) bytes go straight to `read`. `^C`, `^\`
//! and `^Z` send SIGINT, SIGQUIT and SIGTSTP to the foreground process
//! group. Settings are Linux's `struct termios`, changed with `ioctl`.

/// The terminal is in KD_GRAPHICS mode (a program draws the screen).
static KD_GRAPHICS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

use crate::abi::{Errno, KResult, Winsize};
use crate::fs::poll;
use crate::mm::vm::AddressSpace;
use crate::proc::{self, signal, signo};
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

// c_iflag
const ISTRIP: u32 = 0o40;
const INLCR: u32 = 0o100;
const IGNCR: u32 = 0o200;
const ICRNL: u32 = 0o400;
// c_lflag
const ISIG: u32 = 0o1;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const ECHONL: u32 = 0o100;
const NOFLSH: u32 = 0o200;
const ECHOCTL: u32 = 0o1000;
const IEXTEN: u32 = 0o100000;
// c_oflag
const OPOST: u32 = 0o1;
const ONLCR: u32 = 0o4;
// c_cc indices
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSUSP: usize = 10;
const VEOL: usize = 11;
const VWERASE: usize = 14;
const VEOL2: usize = 16;

/// The kernel's `struct termios2` (what TCGETS2/TCSETS2 transfer).
/// TCGETS/TCSETS transfer `struct termios`, the same without the speeds; C
/// libraries convert to their own larger struct.
#[derive(Clone, Copy)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
    /// Bits per second, which only the settings know of here.
    ispeed: u32,
    ospeed: u32,
}

const TERMIOS_SIZE: usize = 36;
const TERMIOS2_SIZE: usize = 44;

impl Termios {
    /// Linux's console defaults (`stty -a`: icrnl ixon opost onlcr, 38400
    /// cs8 cread hupcl, isig icanon echo echoe echok iexten echoctl echoke).
    const fn default() -> Self {
        Self {
            iflag: 0o2400, // ICRNL | IXON
            oflag: 0o5,    // OPOST | ONLCR
            cflag: 0o2277, // B38400 | CS8 | CREAD | HUPCL
            lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | 0o4000 | IEXTEN,
            line: 0,
            // INTR QUIT ERASE KILL EOF TIME MIN SWTC START STOP SUSP EOL
            // REPRINT DISCARD WERASE LNEXT EOL2
            cc: [
                3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0,
            ],
            ispeed: 38400,
            ospeed: 38400,
        }
    }

    fn to_bytes(self) -> [u8; TERMIOS2_SIZE] {
        let mut b = [0u8; TERMIOS2_SIZE];
        for (i, w) in [self.iflag, self.oflag, self.cflag, self.lflag]
            .iter()
            .enumerate()
        {
            b[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        b[16] = self.line;
        b[17..36].copy_from_slice(&self.cc);
        b[36..40].copy_from_slice(&self.ispeed.to_le_bytes());
        b[40..44].copy_from_slice(&self.ospeed.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8; TERMIOS2_SIZE]) -> Self {
        let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        let mut cc = [0u8; 19];
        cc.copy_from_slice(&b[17..36]);
        let mut t = Self {
            iflag: w(0),
            oflag: w(1),
            cflag: w(2),
            lflag: w(3),
            line: b[16],
            cc,
            ispeed: w(9),
            ospeed: w(10),
        };
        t.ospeed = baud(t.cflag, t.ospeed);
        // Input's own, if any (CIBAUD).
        t.ispeed = match t.cflag >> 16 & CBAUD {
            0 => t.ospeed,
            c => baud(c, t.ispeed),
        };
        t
    }
}

const CBAUD: u32 = 0o10017;

/// The speed `cflag` has a number for; with BOTHER, `given`.
fn baud(cflag: u32, given: u32) -> u32 {
    const BOTHER: u32 = 0o10000;
    const SPEEDS: [u32; 31] = [
        0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 57600,
        115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000, 1500000, 2000000,
        2500000, 3000000, 3500000, 4000000,
    ];
    match cflag & CBAUD {
        BOTHER => given,
        c if c & BOTHER != 0 => SPEEDS[(c & 0o17) as usize + 15],
        c => SPEEDS[c as usize],
    }
}

struct Input {
    /// The line being edited (canonical mode).
    edit: Vec<u8>,
    /// Completed lines waiting for `read` (canonical mode); an empty one is
    /// an end of file.
    lines: VecDeque<Vec<u8>>,
    /// Bytes for `read` in raw mode.
    raw: VecDeque<u8>,
}

impl Input {
    fn clear(&mut self) {
        self.edit.clear();
        self.lines.clear();
        self.raw.clear();
    }

    /// Entering or leaving canonical mode: what was typed and not read yet
    /// stays, in its order, a half-typed line included.
    fn switch(&mut self, canonical: bool) {
        if !canonical {
            self.raw.extend(self.lines.drain(..).flatten());
            self.raw.extend(core::mem::take(&mut self.edit));
        } else if !self.raw.is_empty() {
            self.lines.push_back(self.raw.drain(..).collect());
        }
    }
}

const MAX_INPUT: usize = 4096;

pub struct Tty {
    termios: SpinLock<Termios>,
    input: SpinLock<Input>,
    read_wait: WaitQueue,
    /// Foreground process group and owning session (0: none).
    fg_pgrp: AtomicU32,
    session: AtomicU32,
    winsize: SpinLock<Winsize>,
    /// Counts what may have made it ready ([`Inode::poll_generation`]).
    ///
    /// [`Inode::poll_generation`]: crate::fs::Inode::poll_generation
    pub(crate) generation: AtomicU64,
    /// The master side, for a pseudo-terminal's slave; none for the console.
    pub(crate) pty: Option<PtyState>,
}

/// Something changed for who polls: `side` is the terminal's `generation`
/// or its master's.
fn changed(side: &AtomicU64) {
    side.fetch_add(1, Ordering::Release);
    crate::fs::poll_notify();
}

/// What a pseudo-terminal adds: the output its master reads.
pub struct PtyState {
    pub index: u32,
    /// Output for the master (after OPOST processing).
    out: SpinLock<VecDeque<u8>>,
    /// Master readers and slave writers (waiting for room) wait here.
    out_wait: WaitQueue,
    /// As the terminal's, for the master.
    pub(crate) generation: AtomicU64,
    /// TIOCSPTLCK: the slave cannot be opened while locked.
    pub locked: AtomicBool,
    pub master_open: AtomicBool,
    /// Open slave files, and whether one ever was opened.
    slaves: AtomicU32,
    slave_seen: AtomicBool,
    /// The slave's owner (uid << 32 | gid: who opened the master) and mode.
    pub owner: AtomicU64,
    pub perm: AtomicU32,
}

/// Output a pty holds before slave writers wait for the master to read.
const PTY_BUF: usize = 64 * 1024;

static CONSOLE: crate::sync::Once<Arc<Tty>> = crate::sync::Once::new();

/// The system console: the screen and keyboard, and the serial port.
pub fn console() -> &'static Arc<Tty> {
    CONSOLE.call_once(|| Arc::new(Tty::new(None)))
}

/// Sets the window size from the screen console's character grid.
pub fn init() {
    let (cols, rows) = crate::console::size();
    let mut w = console().winsize.lock();
    w.cols = cols as u16;
    w.rows = rows as u16;
}

impl PtyState {
    pub fn new(index: u32) -> Self {
        let (uid, gid) = crate::fs::perm::fs_ids();
        Self {
            index,
            out: SpinLock::new(VecDeque::new()),
            out_wait: WaitQueue::new(),
            generation: AtomicU64::new(1),
            locked: AtomicBool::new(true),
            master_open: AtomicBool::new(true),
            slaves: AtomicU32::new(0),
            slave_seen: AtomicBool::new(false),
            owner: AtomicU64::new((uid as u64) << 32 | gid as u64),
            perm: AtomicU32::new(0o620),
        }
    }

    /// Every slave file was closed (after one was opened).
    fn slaves_gone(&self) -> bool {
        self.slave_seen.load(Ordering::Acquire) && self.slaves.load(Ordering::Acquire) == 0
    }

    pub fn slave_opened(&self) {
        self.slaves.fetch_add(1, Ordering::AcqRel);
        self.slave_seen.store(true, Ordering::Release);
    }

    pub fn slave_closed(&self) {
        self.slaves.fetch_sub(1, Ordering::AcqRel);
        self.out_wait.wake_all();
        changed(&self.generation);
    }
}

impl Tty {
    pub fn new(pty: Option<PtyState>) -> Self {
        Self {
            termios: SpinLock::new(Termios::default()),
            input: SpinLock::new(Input {
                edit: Vec::new(),
                lines: VecDeque::new(),
                raw: VecDeque::new(),
            }),
            read_wait: WaitQueue::new(),
            fg_pgrp: AtomicU32::new(0),
            session: AtomicU32::new(0),
            winsize: SpinLock::new(Winsize {
                rows: 25,
                cols: 80,
                xpixel: 0,
                ypixel: 0,
            }),
            generation: AtomicU64::new(1),
            pty,
        }
    }

    /// The device number (`st_rdev`, `/proc/<pid>/stat`'s tty_nr).
    pub fn rdev(&self) -> u64 {
        match &self.pty {
            None => crate::fs::dev::makedev(5, 1),
            Some(p) => crate::fs::dev::makedev(136, p.index),
        }
    }

    /// Output: the screen and serial port, or a pty's master.
    fn emit(&self, t: &Termios, bytes: &[u8]) {
        let Some(p) = &self.pty else {
            crate::console::write_bytes(bytes);
            return;
        };
        let mut out = p.out.lock();
        for &b in bytes {
            if b == b'\n' && t.oflag & (OPOST | ONLCR) == OPOST | ONLCR {
                out.push_back(b'\r');
            }
            out.push_back(b);
        }
        drop(out);
        p.out_wait.wake_all();
        changed(&p.generation);
    }

    /// How a byte echoes: control characters as `^X` with ECHOCTL.
    fn echo_char(t: &Termios, b: u8, echo: &mut Vec<u8>) {
        if t.lflag & ECHO == 0 {
            return;
        }
        if t.lflag & ECHOCTL != 0 && (b < 0x20 && b != b'\n' && b != b'\t' || b == 0x7f) {
            echo.extend([b'^', b ^ 0x40]);
        } else {
            echo.push(b);
        }
    }

    /// Erases one character on the screen (`\b \b`, twice for `^X` forms).
    fn echo_erase(t: &Termios, b: u8, echo: &mut Vec<u8>) {
        if t.lflag & ECHO == 0 || t.lflag & ECHOE == 0 {
            return;
        }
        let width = if t.lflag & ECHOCTL != 0 && (b < 0x20 && b != b'\t' || b == 0x7f) {
            2
        } else {
            1
        };
        for _ in 0..width {
            echo.extend(b"\x08 \x08");
        }
    }

    /// The master side of this pty was closed.
    fn hung_up(&self) -> bool {
        self.pty
            .as_ref()
            .is_some_and(|p| !p.master_open.load(Ordering::Acquire))
    }

    /// Bytes typed (keyboard) or received (serial). Called from interrupt
    /// handlers. A short sequence (a key, the console's cursor report)
    /// stays together, whatever another CPU puts in at the same time.
    pub fn input_bytes(&self, bytes: &[u8]) {
        for chunk in bytes.chunks(256) {
            let mut echo = Vec::new();
            let mut signals = Vec::new();
            let mut i = self.input.lock();
            // Under the input lock, as TCSETS changes them: no byte is
            // taken by the old settings after the new ones apply.
            let t = *self.termios.lock();
            for &b in chunk {
                Self::input_byte(&mut i, &t, b, &mut echo, &mut signals);
            }
            drop(i);
            if !echo.is_empty() {
                self.emit(&t, &echo);
            }
            for sig in signals {
                self.signal_fg(sig);
            }
        }
        self.read_wait.wake_all();
        changed(&self.generation);
    }

    fn signal_fg(&self, sig: i32) {
        let pg = self.fg_pgrp.load(Ordering::Relaxed);
        if pg != 0 {
            let _ = signal::send_to_group(pg, sig, signal::SigInfo::kernel());
        }
    }

    /// The line discipline: what `b` does to the input, what it echoes and
    /// which signals it sends.
    fn input_byte(
        i: &mut Input,
        t: &Termios,
        mut b: u8,
        echo: &mut Vec<u8>,
        signals: &mut Vec<i32>,
    ) {
        if t.iflag & ISTRIP != 0 {
            b &= 0x7f;
        }
        if b == b'\r' {
            if t.iflag & IGNCR != 0 {
                return;
            }
            if t.iflag & ICRNL != 0 {
                b = b'\n';
            }
        } else if b == b'\n' && t.iflag & INLCR != 0 {
            b = b'\r';
        }
        if t.lflag & ISIG != 0 {
            let sig = if b == t.cc[VINTR] {
                Some(signo::SIGINT)
            } else if b == t.cc[VQUIT] {
                Some(signo::SIGQUIT)
            } else if b == t.cc[VSUSP] {
                Some(signo::SIGTSTP)
            } else {
                None
            };
            if let Some(sig) = sig {
                if t.lflag & NOFLSH == 0 {
                    i.clear();
                }
                Self::echo_char(t, b, echo);
                if t.lflag & ECHO != 0 {
                    echo.push(b'\n');
                }
                signals.push(sig);
                return;
            }
        }
        if t.lflag & ICANON == 0 {
            if i.raw.len() < MAX_INPUT {
                i.raw.push_back(b);
            }
            Self::echo_char(t, b, echo);
            return;
        }
        let cc = &t.cc;
        if b == cc[VERASE] || b == 0x08 {
            // One character, UTF-8 continuation bytes included.
            while let Some(c) = i.edit.pop() {
                if c & 0xc0 != 0x80 {
                    Self::echo_erase(t, c, echo);
                    break;
                }
            }
        } else if b == cc[VWERASE] && t.lflag & IEXTEN != 0 {
            while i.edit.last() == Some(&b' ') {
                let c = i.edit.pop().unwrap();
                Self::echo_erase(t, c, echo);
            }
            while let Some(&c) = i.edit.last() {
                if c == b' ' {
                    break;
                }
                i.edit.pop();
                Self::echo_erase(t, c, echo);
            }
        } else if b == cc[VKILL] {
            while let Some(c) = i.edit.pop() {
                Self::echo_erase(t, c, echo);
            }
            if t.lflag & ECHOK != 0 && t.lflag & ECHOE == 0 {
                echo.push(b'\n');
            }
        } else if b == cc[VEOF] && cc[VEOF] != 0 {
            let line = core::mem::take(&mut i.edit);
            i.lines.push_back(line);
        } else if b == b'\n' || (b == cc[VEOL] && b != 0) || (b == cc[VEOL2] && b != 0) {
            let mut line = core::mem::take(&mut i.edit);
            line.push(b);
            i.lines.push_back(line);
            if t.lflag & (ECHO | ECHONL) != 0 {
                echo.push(b'\n');
            }
        } else if i.edit.len() < MAX_INPUT - 1 {
            i.edit.push(b);
            Self::echo_char(t, b, echo);
        }
    }

    fn readable(&self) -> bool {
        let i = self.input.lock();
        !i.lines.is_empty() || !i.raw.is_empty()
    }

    pub fn read(&self, out: &mut [u8], nonblock: bool) -> KResult<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let t = *self.termios.lock();
        let canonical = t.lflag & ICANON != 0;
        let (vmin, vtime) = (t.cc[VMIN], t.cc[VTIME]);
        let deadline = (!canonical && vmin == 0 && vtime > 0)
            .then(|| crate::time::monotonic_ns() + vtime as u64 * 100_000_000);
        let _timer = deadline.map(crate::time::wake_at);
        loop {
            let hung_up = self.hung_up(); // (first, as in `master_read`)
            {
                let mut i = self.input.lock();
                if let Some(line) = i.lines.front_mut() {
                    if line.is_empty() {
                        i.lines.pop_front();
                        return Ok(0); // ^D: end of file
                    }
                    let n = out.len().min(line.len());
                    out[..n].copy_from_slice(&line[..n]);
                    line.drain(..n);
                    if line.is_empty() {
                        i.lines.pop_front();
                    }
                    return Ok(n);
                }
                if !i.raw.is_empty() {
                    let n = out.len().min(i.raw.len());
                    for (o, b) in out.iter_mut().zip(i.raw.drain(..n)) {
                        *o = b;
                    }
                    return Ok(n);
                }
            }
            if hung_up {
                return Ok(0);
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            if !canonical && vmin == 0 {
                match deadline {
                    None => return Ok(0),
                    Some(d) if crate::time::monotonic_ns() >= d => return Ok(0),
                    _ => {}
                }
            }
            self.read_wait.wait_interruptible(|| {
                self.readable()
                    || self.hung_up()
                    || deadline.is_some_and(|d| crate::time::monotonic_ns() >= d)
            })?;
        }
    }

    pub fn write(&self, data: &[u8], nonblock: bool) -> KResult<usize> {
        let Some(p) = &self.pty else {
            crate::console::write_bytes(data);
            return Ok(data.len());
        };
        let mut done = 0;
        while done < data.len() {
            if !p.master_open.load(Ordering::Acquire) {
                return if done > 0 { Ok(done) } else { Err(Errno::EIO) };
            }
            let room = PTY_BUF.saturating_sub(p.out.lock().len());
            if room == 0 {
                if done > 0 {
                    return Ok(done);
                }
                if nonblock {
                    return Err(Errno::EAGAIN);
                }
                p.out_wait.wait_interruptible(|| {
                    p.out.lock().len() < PTY_BUF || !p.master_open.load(Ordering::Acquire)
                })?;
                continue;
            }
            let n = room.min(data.len() - done);
            let t = *self.termios.lock();
            self.emit(&t, &data[done..done + n]);
            done += n;
        }
        Ok(done)
    }

    pub fn poll(&self) -> u16 {
        let mut ev = 0;
        if self.readable() {
            ev |= poll::POLLIN;
        }
        match &self.pty {
            None => ev |= poll::POLLOUT,
            Some(p) => {
                if !p.master_open.load(Ordering::Acquire) {
                    ev |= poll::POLLHUP | poll::POLLIN;
                } else if p.out.lock().len() < PTY_BUF {
                    ev |= poll::POLLOUT;
                }
            }
        }
        ev
    }

    /// Reads the slave's output (the master side of a pty).
    pub fn master_read(&self, buf: &mut [u8], nonblock: bool) -> KResult<usize> {
        let p = self.pty.as_ref().ok_or(Errno::EIO)?;
        loop {
            // Before the look at the data: it may be written, and the other
            // side closed, between the two, and is not to be lost.
            let ended = p.slaves_gone();
            {
                let mut out = p.out.lock();
                if !out.is_empty() {
                    let n = buf.len().min(out.len());
                    for (o, b) in buf.iter_mut().zip(out.drain(..n)) {
                        *o = b;
                    }
                    drop(out);
                    p.out_wait.wake_all();
                    changed(&self.generation);
                    return Ok(n);
                }
            }
            if ended {
                return Err(Errno::EIO);
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            p.out_wait
                .wait_interruptible(|| !p.out.lock().is_empty() || p.slaves_gone())?;
        }
    }

    /// Typed input, written to the master.
    pub fn master_write(&self, data: &[u8]) -> KResult<usize> {
        self.input_bytes(data);
        Ok(data.len())
    }

    pub fn master_poll(&self) -> u16 {
        let Some(p) = &self.pty else { return 0 };
        let mut ev = poll::POLLOUT;
        let ended = p.slaves_gone(); // (first, as in `master_read`)
        if !p.out.lock().is_empty() {
            ev |= poll::POLLIN;
        }
        if ended {
            ev |= poll::POLLHUP;
        }
        ev
    }

    /// Bytes waiting for the master (FIONREAD on it).
    pub fn master_pending(&self) -> usize {
        self.pty.as_ref().map_or(0, |p| p.out.lock().len())
    }

    /// The master was closed: the slave side hangs up.
    pub fn master_closed(&self) {
        let Some(p) = &self.pty else { return };
        p.master_open.store(false, Ordering::Release);
        for pg in [
            self.fg_pgrp.load(Ordering::Relaxed),
            self.session.load(Ordering::Relaxed),
        ] {
            if pg != 0 {
                let _ = signal::send_to_group(pg, signo::SIGHUP, signal::SigInfo::kernel());
                let _ = signal::send_to_group(pg, signo::SIGCONT, signal::SigInfo::kernel());
            }
        }
        self.read_wait.wake_all();
        p.out_wait.wake_all();
        changed(&self.generation);
    }

    /// Makes this terminal the controlling terminal of `p`'s session.
    pub fn make_controlling(self: &Arc<Self>, p: &proc::Process) {
        self.session.store(p.sid(), Ordering::Relaxed);
        self.fg_pgrp.store(p.pgid(), Ordering::Relaxed);
        *p.ctty.lock() = Some(self.clone());
    }

    /// On open: a session leader without a terminal gets this one, unless
    /// O_NOCTTY.
    pub fn opened(self: &Arc<Self>, flags: u32) {
        if flags & crate::abi::open::O_NOCTTY != 0 {
            return;
        }
        let t = crate::task::current();
        if let Some(u) = t.user() {
            let p = &u.process;
            if p.sid() == p.pid
                && p.ctty.lock().is_none()
                && self.session.load(Ordering::Relaxed) == 0
            {
                self.make_controlling(p);
            }
        }
    }

    pub fn ioctl(self: &Arc<Self>, req: u32, arg: u64, mm: &AddressSpace) -> KResult<u64> {
        use crate::abi::ioctl::*;
        const TCSBRK: u32 = 0x5409;
        const TCXONC: u32 = 0x540a;
        const TCFLSH: u32 = 0x540b;
        const TIOCSCTTY: u32 = 0x540e;
        const FIONREAD: u32 = 0x541b;
        const TIOCNOTTY: u32 = 0x5422;
        const TIOCGSID: u32 = 0x5429;
        const KDGKBTYPE: u32 = 0x4b33;
        let me = crate::task::current();
        let process = me.user().map(|u| u.process.clone());
        match req {
            TCGETS | TCGETS2 => {
                let b = self.termios.lock().to_bytes();
                let size = if req == TCGETS2 {
                    TERMIOS2_SIZE
                } else {
                    TERMIOS_SIZE
                };
                mm.copy_to(arg, &b[..size])?;
                Ok(0)
            }
            TCSETS | TCSETSW | TCSETSF | TCSETS2 | TCSETSW2 | TCSETSF2 => {
                // (The older struct leaves the speeds as they are.)
                let mut b = self.termios.lock().to_bytes();
                let size = if matches!(req, TCSETS2 | TCSETSW2 | TCSETSF2) {
                    TERMIOS2_SIZE
                } else {
                    TERMIOS_SIZE
                };
                mm.copy_from(arg, &mut b[..size])?;
                let new = Termios::from_bytes(&b);
                // Both under the input lock, or a byte typed now would
                // overtake those before it.
                let mut i = self.input.lock();
                let old = core::mem::replace(&mut *self.termios.lock(), new);
                if matches!(req, TCSETSF | TCSETSF2) {
                    i.clear();
                } else if old.lflag & ICANON != new.lflag & ICANON {
                    i.switch(new.lflag & ICANON != 0);
                }
                drop(i);
                self.read_wait.wake_all();
                Ok(0)
            }
            TIOCGWINSZ => {
                mm.write(arg, &*self.winsize.lock())?;
                Ok(0)
            }
            TIOCSWINSZ => {
                let w: Winsize = mm.read(arg)?;
                *self.winsize.lock() = w;
                self.signal_fg(signo::SIGWINCH);
                Ok(0)
            }
            TIOCGPGRP => {
                mm.write(arg, &(self.fg_pgrp.load(Ordering::Relaxed) as i32))?;
                Ok(0)
            }
            TIOCSPGRP => {
                let pg: i32 = mm.read(arg)?;
                if pg <= 0 {
                    return Err(Errno::EINVAL);
                }
                if let Some(p) = &process
                    && p.sid() != self.session.load(Ordering::Relaxed)
                {
                    return Err(Errno::ENOTTY);
                }
                self.fg_pgrp.store(pg as u32, Ordering::Relaxed);
                Ok(0)
            }
            TIOCGSID => {
                let sid = self.session.load(Ordering::Relaxed);
                if sid == 0 {
                    return Err(Errno::ENOTTY);
                }
                mm.write(arg, &(sid as i32))?;
                Ok(0)
            }
            TIOCSCTTY => {
                let p = process.ok_or(Errno::EPERM)?;
                if p.sid() != p.pid {
                    return Err(Errno::EPERM);
                }
                self.make_controlling(&p);
                Ok(0)
            }
            TIOCNOTTY => {
                if let Some(p) = process {
                    *p.ctty.lock() = None;
                }
                Ok(0)
            }
            FIONREAD => {
                let i = self.input.lock();
                let n = i.lines.front().map_or(0, |l| l.len()) + i.raw.len();
                drop(i);
                mm.write(arg, &(n as i32))?;
                Ok(0)
            }
            TCFLSH => {
                if arg != 1 {
                    // TCIFLUSH or TCIOFLUSH
                    let mut i = self.input.lock();
                    i.clear();
                }
                Ok(0)
            }
            TCSBRK | TCXONC => Ok(0),
            KDGKBTYPE => {
                mm.write(arg, &2u8)?; // KB_101: a PC keyboard
                Ok(0)
            }
            // The virtual terminal: text or graphics, keyboard on or off.
            0x4b3a => {
                // KDSETMODE: KD_TEXT 0, KD_GRAPHICS 1
                let g = arg == 1;
                KD_GRAPHICS.store(g, Ordering::Relaxed);
                crate::console::set_graphics(g);
                Ok(0)
            }
            0x4b3b => {
                mm.write(arg, &(KD_GRAPHICS.load(Ordering::Relaxed) as i32))?;
                Ok(0)
            }
            0x4b44 => {
                // KDGKBMODE
                let off = crate::input::KEYBOARD_TAKEN.load(Ordering::Relaxed);
                mm.write(arg, &(if off { 4i32 } else { 3 }))?; // K_OFF / K_UNICODE
                Ok(0)
            }
            0x4b45 => {
                // KDSKBMODE: K_OFF (4) keeps keys from the terminal.
                crate::input::KEYBOARD_TAKEN.store(arg == 4, Ordering::Relaxed);
                Ok(0)
            }
            0x4b46 | 0x4b47 | 0x4b49 | 0x4b4a => Ok(0), // KDGKBMETA, KDSKBMETA, KDGKBLED, KDSKBLED... ignored
            0x5600 => {
                mm.write(arg, &1i32)?; // VT_OPENQRY: tty1
                Ok(0)
            }
            0x5601 => {
                mm.write(arg, &[0u8; 8])?; // VT_GETMODE: VT_AUTO
                Ok(0)
            }
            0x5602 | 0x5605 | 0x5606 | 0x5607 => Ok(0), // VT_SETMODE, RELDISP, ACTIVATE, WAITACTIVE
            0x5603 => {
                mm.write(arg, &[1u16, 0, 0b11])?; // VT_GETSTATE: tty1 active
                Ok(0)
            }
            _ => Err(Errno::EINVAL),
        }
    }
}
