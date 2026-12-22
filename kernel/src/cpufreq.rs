//! CPU frequency: on CPUs that choose it themselves within limits the
//! system gives them (Intel's HWP, since Skylake; AMD's CPPC with MSRs,
//! since Zen 3), those limits and how far to favour speed over power.
//! `/sys/devices/system/cpu/cpu*/cpufreq` shows and sets them, with the
//! names Linux's drivers for the same CPUs use. Older CPUs, and virtual
//! machines, stay at the frequency the firmware or the host chose.
//!
//! Each CPU has registers of its own: a CPU applies a new policy, and
//! measures its frequency, in its timer interrupt.

use crate::abi::{Errno, KResult};
use crate::hal::{percpu, x86};
use crate::sync::Once;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// Whether the request holds the energy preference.
    Intel {
        epp: bool,
    },
    Amd,
}

const HWP_ENABLE: u32 = 0x770;
const HWP_CAPABILITIES: u32 = 0x771;
const HWP_REQUEST: u32 = 0x774;
const CPPC_CAPABILITIES: u32 = 0xc001_02b0;
const CPPC_ENABLE: u32 = 0xc001_02b1;
const CPPC_REQUEST: u32 = 0xc001_02b3;
const MPERF: u32 = 0xe7;
const APERF: u32 = 0xe8;

/// Energy preferences: 0 is all speed, 255 all saving.
const EPP_PERFORMANCE: u8 = 0;
const EPP_BALANCED: u8 = 0x80;

struct Cpu {
    /// What the hardware can do, in its own units (about 100 MHz each on
    /// Intel): lowest, base (the TSC's frequency), highest.
    levels: (u8, u8, u8),
    applied: AtomicU64,
    aperf: AtomicU64,
    mperf: AtomicU64,
    khz: AtomicU32,
}

struct State {
    kind: Kind,
    cpus: Vec<Once<Cpu>>,
}

static STATE: Once<Option<State>> = Once::new();
/// Bumped when the policy changes.
static POLICY: AtomicU64 = AtomicU64::new(1);
static PERFORMANCE: AtomicBool = AtomicBool::new(false);
/// The user's limits in kHz.
static MIN_KHZ: AtomicU32 = AtomicU32::new(0);
static MAX_KHZ: AtomicU32 = AtomicU32::new(u32::MAX);

fn detect() -> Option<Kind> {
    let (most, b, c, d) = x86::cpuid(0, 0);
    let (_, _, c1, _) = x86::cpuid(1, 0);
    // A hypervisor's CPU: the frequency is the host's business. And
    // without APERF and MPERF there is nothing to measure with.
    if c1 & (1 << 31) != 0 || most < 6 || x86::cpuid(6, 0).2 & 1 == 0 {
        return None;
    }
    match (b, d, c) {
        // "GenuineIntel"
        (0x756e_6547, 0x4965_6e69, 0x6c65_746e) => {
            let eax = x86::cpuid(6, 0).0;
            (eax & (1 << 7) != 0).then_some(Kind::Intel {
                epp: eax & (1 << 10) != 0,
            })
        }
        // "AuthenticAMD"
        (0x6874_7541, 0x6974_6e65, 0x444d_4163) => {
            let has = x86::cpuid(0x8000_0000, 0).0 >= 0x8000_0008
                && x86::cpuid(0x8000_0008, 0).1 & (1 << 27) != 0;
            has.then_some(Kind::Amd)
        }
        _ => None,
    }
}

/// Finds out what the CPU can do; after the other CPUs came up.
pub fn init() {
    STATE.call_once(|| {
        let kind = detect();
        match kind {
            Some(k) => crate::info!("cpufreq: {}", driver(k)),
            None => crate::info!("cpufreq: the frequency is not ours to choose"),
        }
        kind.map(|kind| State {
            kind,
            cpus: (0..percpu::count()).map(|_| Once::new()).collect(),
        })
    });
}

fn driver(kind: Kind) -> &'static str {
    match kind {
        Kind::Intel { .. } => "intel_pstate",
        Kind::Amd => "amd-pstate-epp",
    }
}

fn state() -> Option<&'static State> {
    STATE.get()?.as_ref()
}

fn byte(v: u64, i: u32) -> u8 {
    (v >> (8 * i)) as u8
}

/// (lowest, base, highest) out of the capabilities register.
fn levels(kind: Kind, caps: u64) -> (u8, u8, u8) {
    let (low, base, high) = match kind {
        Kind::Intel { .. } => (byte(caps, 3), byte(caps, 1), byte(caps, 0)),
        Kind::Amd => (byte(caps, 0), byte(caps, 2), byte(caps, 3)),
    };
    let high = high.max(1);
    (low.clamp(1, high), base.clamp(1, high), high)
}

/// The request register for levels `min` to `max`, from what it held.
fn request(kind: Kind, old: u64, min: u8, max: u8, epp: u8) -> u64 {
    // Desired level 0: the hardware chooses.
    match kind {
        Kind::Intel { epp: has } => {
            let keep = if has { !0xffff_ffff } else { !0xff_ffff };
            let epp = if has { (epp as u64) << 24 } else { 0 };
            old & keep | min as u64 | (max as u64) << 8 | epp
        }
        Kind::Amd => old & !0xffff_ffff | max as u64 | (min as u64) << 8 | (epp as u64) << 24,
    }
}

fn base_khz() -> u64 {
    crate::time::tsc_hz() / 1000
}

fn khz(levels: (u8, u8, u8), level: u8) -> u32 {
    (base_khz() * level as u64 / levels.1 as u64) as u32
}

fn level(levels: (u8, u8, u8), khz: u32) -> u8 {
    let l = khz as u64 * levels.1 as u64 / base_khz().max(1);
    l.clamp(levels.0 as u64, levels.2 as u64) as u8
}

/// From each CPU's timer interrupt.
pub fn tick(cpu: &percpu::PerCpu) {
    let Some(s) = state() else { return };
    let Some(slot) = s.cpus.get(cpu.index as usize) else {
        return;
    };
    // Safe: `detect` saw that the CPU has these registers.
    let me = slot.call_once(|| unsafe {
        let (enable, caps) = match s.kind {
            Kind::Intel { .. } => (HWP_ENABLE, HWP_CAPABILITIES),
            Kind::Amd => (CPPC_ENABLE, CPPC_CAPABILITIES),
        };
        x86::wrmsr(enable, 1);
        Cpu {
            levels: levels(s.kind, x86::rdmsr(caps)),
            applied: AtomicU64::new(0),
            aperf: AtomicU64::new(0),
            mperf: AtomicU64::new(0),
            khz: AtomicU32::new(0),
        }
    });
    let policy = POLICY.load(Ordering::Acquire);
    if me.applied.swap(policy, Ordering::Relaxed) != policy {
        let fast = PERFORMANCE.load(Ordering::Relaxed) || crate::gaming::enabled();
        let max = level(me.levels, MAX_KHZ.load(Ordering::Relaxed));
        let (min, epp) = if fast {
            (max, EPP_PERFORMANCE)
        } else {
            let min = level(me.levels, MIN_KHZ.load(Ordering::Relaxed));
            (min.min(max), EPP_BALANCED)
        };
        let reg = match s.kind {
            Kind::Intel { .. } => HWP_REQUEST,
            Kind::Amd => CPPC_REQUEST,
        };
        unsafe { x86::wrmsr(reg, request(s.kind, x86::rdmsr(reg), min, max, epp)) };
    }
    if cpu.ticks.load(Ordering::Relaxed).is_multiple_of(32) {
        let (a, m) = unsafe { (x86::rdmsr(APERF), x86::rdmsr(MPERF)) };
        let da = a.wrapping_sub(me.aperf.swap(a, Ordering::Relaxed));
        let dm = m.wrapping_sub(me.mperf.swap(m, Ordering::Relaxed));
        if dm != 0 {
            let now = base_khz() as u128 * da as u128 / dm as u128;
            me.khz.store(now as u32, Ordering::Relaxed);
        }
    }
}

/// Has every CPU look at the policy again (gaming mode changed).
pub fn refresh() {
    POLICY.fetch_add(1, Ordering::Release);
}

/// CPU `cpu`'s frequency of late, in kHz.
pub fn current_khz(cpu: usize) -> Option<u32> {
    let khz = state()?.cpus.get(cpu)?.get()?.khz.load(Ordering::Relaxed);
    (khz != 0).then_some(khz)
}

/// The files of a CPU's `cpufreq` directory.
pub const FILES: [&str; 9] = [
    "scaling_driver",
    "scaling_governor",
    "scaling_available_governors",
    "scaling_cur_freq",
    "scaling_min_freq",
    "scaling_max_freq",
    "cpuinfo_min_freq",
    "cpuinfo_max_freq",
    "affected_cpus",
];

pub fn available() -> bool {
    state().is_some()
}

pub fn show(cpu: usize, file: &str) -> String {
    let Some(s) = state() else {
        return String::new();
    };
    let l = s
        .cpus
        .get(cpu)
        .and_then(|c| c.get())
        .map_or((1, 1, 1), |c| c.levels);
    let bounds = (khz(l, l.0), khz(l, l.2));
    let n = match file {
        "scaling_driver" => return format!("{}\n", driver(s.kind)),
        "scaling_governor" if PERFORMANCE.load(Ordering::Relaxed) => {
            return "performance\n".into();
        }
        "scaling_governor" => return "powersave\n".into(),
        "scaling_available_governors" => return "performance powersave\n".into(),
        "scaling_cur_freq" => current_khz(cpu).unwrap_or(base_khz() as u32),
        "scaling_min_freq" => MIN_KHZ.load(Ordering::Relaxed).clamp(bounds.0, bounds.1),
        "scaling_max_freq" => MAX_KHZ.load(Ordering::Relaxed).clamp(bounds.0, bounds.1),
        "cpuinfo_min_freq" => bounds.0,
        "cpuinfo_max_freq" => bounds.1,
        _ => cpu as u32,
    };
    format!("{n}\n")
}

/// A write to one of them. The policy is one for all CPUs.
pub fn store(file: &str, text: &str) -> KResult<()> {
    let number = || text.parse::<u32>().map_err(|_| Errno::EINVAL);
    match (file, text) {
        ("scaling_governor", "performance") => PERFORMANCE.store(true, Ordering::Relaxed),
        ("scaling_governor", "powersave") => PERFORMANCE.store(false, Ordering::Relaxed),
        ("scaling_min_freq", _) => MIN_KHZ.store(number()?, Ordering::Relaxed),
        ("scaling_max_freq", _) => MAX_KHZ.store(number()?, Ordering::Relaxed),
        ("scaling_governor", _) => return Err(Errno::EINVAL),
        _ => return Err(Errno::EACCES),
    }
    refresh();
    Ok(())
}

#[cfg(feature = "ktest")]
pub fn check_registers() {
    // Highest 48, guaranteed 28, most efficient 10, lowest 4.
    let intel = Kind::Intel { epp: true };
    let l = levels(intel, 0x040a_1c30);
    assert_eq!(l, (4, 28, 48));
    assert_eq!(request(intel, 0xff << 32, 4, 48, 0x80), 0xff_8000_3004);
    let old = Kind::Intel { epp: false };
    assert_eq!(request(old, 0, 4, 48, 0x80), 0x3004);
    // AMD: lowest 15, lowest nonlinear 40, nominal 120, highest 166.
    let l = levels(Kind::Amd, 0xa678_280f);
    assert_eq!(l, (15, 120, 166));
    assert_eq!(request(Kind::Amd, 0, 15, 166, 0x80), 0x8000_0fa6);
    // Limits outside what the CPU can do are cut to it.
    assert_eq!((level(l, 0), level(l, u32::MAX)), (15, 166));
    assert_eq!(khz(l, 120) as u64, base_khz());
}
