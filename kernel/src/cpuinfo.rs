//! What the processors are, as Linux tells it in `/proc/cpuinfo` and
//! `/sys/devices/system/cpu`: all of it from the processors themselves
//! (CPUID). Programs choose their fastest code by it, and how many threads
//! they start.

use crate::hal::x86::cpuid;
use crate::hal::{microcode, percpu};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

#[derive(Clone, Copy)]
enum Reg {
    A,
    B,
    C,
    D,
}

/// Linux's names for the bits of (leaf, subleaf, register), from bit 0;
/// `-` for one without a name.
const FLAGS: &[(u32, u32, Reg, &str)] = &[
    (
        1,
        0,
        Reg::D,
        "fpu vme de pse tsc msr pae mce cx8 apic - sep mtrr pge mca cmov pat pse36 pn clflush - dts \
         acpi mmx fxsr sse sse2 ss ht tm ia64 pbe",
    ),
    (
        0x8000_0001,
        0,
        Reg::D,
        "- - - - - - - - - - - syscall - - - - - - - mp nx - mmxext - - fxsr_opt pdpe1gb rdtscp - lm \
         3dnowext 3dnow",
    ),
    (
        1,
        0,
        Reg::C,
        "pni pclmulqdq dtes64 monitor ds_cpl vmx smx est tm2 ssse3 cid sdbg fma cx16 xtpr pdcm - pcid \
         dca sse4_1 sse4_2 x2apic movbe popcnt tsc_deadline_timer aes xsave - avx f16c rdrand \
         hypervisor",
    ),
    (
        0x8000_0001,
        0,
        Reg::C,
        "lahf_lm cmp_legacy svm extapic cr8_legacy abm sse4a misalignsse 3dnowprefetch osvw ibs xop \
         skinit wdt - lwp fma4 tce - nodeid_msr - tbm topoext perfctr_core perfctr_nb - bpext ptsc \
         perfctr_llc mwaitx",
    ),
    (
        6,
        0,
        Reg::A,
        "dtherm ida arat - pln - pts hwp hwp_notify hwp_act_window hwp_epp hwp_pkg_req",
    ),
    (
        7,
        0,
        Reg::B,
        "fsgsbase tsc_adjust sgx bmi1 hle avx2 - smep bmi2 erms invpcid rtm cqm - mpx rdt_a avx512f \
         avx512dq rdseed adx smap avx512ifma - clflushopt clwb intel_pt avx512pf avx512er avx512cd \
         sha_ni avx512bw avx512vl",
    ),
    (
        7,
        0,
        Reg::C,
        "- avx512vbmi umip pku ospke waitpkg avx512_vbmi2 - gfni vaes vpclmulqdq avx512_vnni \
         avx512_bitalg tme avx512_vpopcntdq - la57 - - - - - rdpid - bus_lock_detect cldemote - \
         movdiri movdir64b enqcmd",
    ),
    (
        7,
        0,
        Reg::D,
        "- - avx512_4vnniw avx512_4fmaps fsrm - - - avx512_vp2intersect - md_clear - - - serialize - \
         tsxldtrk pconfig arch_lbr - - - amx_bf16 avx512_fp16 amx_tile amx_int8 - - flush_l1d \
         arch_capabilities",
    ),
    (7, 1, Reg::A, "- - - - avx_vnni avx512_bf16"),
    (13, 1, Reg::A, "xsaveopt xsavec xgetbv1 xsaves"),
    (
        0x8000_0008,
        0,
        Reg::B,
        "clzero irperf xsaveerptr - rdpru - - - - wbnoinvd",
    ),
    (
        0x8000_0007,
        0,
        Reg::D,
        "- - - - - - - hw_pstate constant_tsc cpb",
    ),
];

/// Whether this processor answers to `leaf`.
fn has(leaf: u32) -> bool {
    cpuid(leaf & 0x8000_0000, 0).0 >= leaf
}

/// The names of what this processor can do and the kernel lets it.
fn flags() -> String {
    let mut s = String::new();
    for &(leaf, sub, reg, names) in FLAGS {
        if !has(leaf) || (leaf == 7 && cpuid(7, 0).0 < sub) {
            continue;
        }
        let (a, b, c, d) = cpuid(leaf, sub);
        let bits = match reg {
            Reg::A => a,
            Reg::B => b,
            Reg::C => c,
            Reg::D => d,
        };
        for (i, name) in names.split_whitespace().enumerate() {
            if name != "-" && bits & 1 << i != 0 && allowed(name) {
                let _ = write!(s, "{}{name}", if s.is_empty() { "" } else { " " });
            }
        }
    }
    s
}

/// Of the vector units, those whose registers the kernel keeps for each
/// program; without that they fault.
fn allowed(name: &str) -> bool {
    let parts = crate::hal::fpu::parts();
    match name {
        n if n.starts_with("amx_") => false,
        // The kernel leaves these off.
        "pku" | "xsaves" | "mpx" | "fsgsbase" | "umip" | "la57" => false,
        n if n.starts_with("avx512") => parts & 1 << 5 != 0,
        n if n.starts_with("avx") => parts & 1 << 2 != 0,
        "fma" | "f16c" | "xop" | "fma4" | "vaes" | "vpclmulqdq" => parts & 1 << 2 != 0,
        "xsave" | "xsaveopt" | "xsavec" | "xgetbv1" => parts != 0,
        _ => true,
    }
}

/// Text of registers.
fn text(regs: &[u32]) -> String {
    let bytes: Vec<u8> = regs.iter().flat_map(|r| r.to_le_bytes()).collect();
    String::from_utf8_lossy(&bytes)
        .trim_matches(char::from(0))
        .trim()
        .to_string()
}

fn vendor() -> String {
    let (_, b, c, d) = cpuid(0, 0);
    text(&[b, d, c])
}

pub fn brand() -> String {
    if !has(0x8000_0004) {
        return vendor();
    }
    let regs: Vec<u32> = (0x8000_0002u32..=0x8000_0004)
        .flat_map(|leaf| <[u32; 4]>::from(cpuid(leaf, 0)))
        .collect();
    text(&regs)
}

/// How a processor's number (its APIC's) is made: the lowest bits say
/// which thread of a core it is, those above which core of a package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shifts {
    core: u32,
    package: u32,
}

fn shifts() -> Shifts {
    // The newer leaf has the same in its first two levels, and more.
    for leaf in [0x1f, 0xb] {
        if !has(leaf) || cpuid(leaf, 0).1 == 0 {
            continue;
        }
        let mut s = Shifts {
            core: 0,
            package: 0,
        };
        for sub in 0..8 {
            let (a, _, c, _) = cpuid(leaf, sub);
            match c >> 8 & 0xff {
                0 => break,
                1 => s.core = a & 0x1f,
                _ => {}
            }
            s.package = a & 0x1f;
        }
        return s;
    }
    let bits = |n: u32| n.next_power_of_two().trailing_zeros();
    // How many numbers a package has, and cores.
    let (_, b, _, d) = cpuid(1, 0);
    let threads = if d & 1 << 28 != 0 { b >> 16 & 0xff } else { 1 }.max(1);
    let cores = if vendor() == "AuthenticAMD" && has(0x8000_0008) {
        (cpuid(0x8000_0008, 0).2 & 0xff) + 1
    } else if has(4) {
        (cpuid(4, 0).0 >> 26) + 1
    } else {
        1
    };
    Shifts {
        core: bits(threads).saturating_sub(bits(cores)),
        package: bits(threads),
    }
}

/// Where a processor is.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
    apic: u32,
    package: u32,
    core: u32,
}

impl Place {
    fn of(apic: u32, s: Shifts) -> Place {
        Place {
            apic,
            package: apic >> s.package,
            core: (apic & ((1 << s.package) - 1)) >> s.core,
        }
    }
}

fn places() -> Vec<Place> {
    let s = shifts();
    percpu::all()
        .iter()
        .map(|c| Place::of(c.lapic_id, s))
        .collect()
}

/// `/proc/cpuinfo`.
pub fn text_file() -> String {
    let (signature, b, _, _) = cpuid(1, 0);
    // The makers count alike: the extended numbers are added on.
    let base = signature >> 8 & 0xf;
    let family = base
        + if base == 15 {
            signature >> 20 & 0xff
        } else {
            0
        };
    let high = if base == 6 || base == 15 {
        signature >> 16 & 0xf
    } else {
        0
    };
    let model = signature >> 4 & 0xf | high << 4;
    let line = (b >> 8 & 0xff) * 8;
    let (physical, linear) = match has(0x8000_0008) {
        true => (
            cpuid(0x8000_0008, 0).0 & 0xff,
            cpuid(0x8000_0008, 0).0 >> 8 & 0xff,
        ),
        false => (36, 48),
    };
    let (vendor, brand, flags) = (vendor(), brand(), flags());
    let revision = microcode::revision();
    let last = caches().last().map_or(0, |c| c.kib);
    let tsc = crate::time::tsc_hz();
    let places = places();
    let mut s = String::new();
    for (cpu, p) in places.iter().enumerate() {
        let khz = crate::cpufreq::current_khz(cpu as _).map_or(tsc / 1000, |k| k as u64);
        let same = places.iter().filter(|o| o.package == p.package);
        let mut cores: Vec<u32> = same.clone().map(|o| o.core).collect();
        cores.sort_unstable();
        cores.dedup();
        let _ = write!(
            s,
            "processor\t: {cpu}\nvendor_id\t: {vendor}\ncpu family\t: {family}\nmodel\t\t: {model}\n\
             model name\t: {brand}\nstepping\t: {}\nmicrocode\t: {revision:#x}\ncpu MHz\t\t: {}.{:03}\n\
             cache size\t: {last} KB\nphysical id\t: {}\nsiblings\t: {}\ncore id\t\t: {}\ncpu cores\t: {}\n\
             apicid\t\t: {apic}\ninitial apicid\t: {apic}\nfpu\t\t: yes\nfpu_exception\t: yes\n\
             cpuid level\t: {}\nwp\t\t: yes\nflags\t\t: {flags}\nbugs\t\t:\nbogomips\t: {}.{:02}\n\
             clflush size\t: {line}\ncache_alignment\t: {line}\n\
             address sizes\t: {physical} bits physical, {linear} bits virtual\npower management:\n\n",
            signature & 0xf,
            khz / 1000,
            khz % 1000,
            p.package,
            same.count(),
            p.core,
            cores.len(),
            cpuid(0, 0).0,
            tsc / 500_000,
            tsc / 5_000 % 100,
            apic = p.apic,
        );
    }
    s
}

struct Cache {
    level: u32,
    kind: &'static str,
    kib: u32,
    line: u32,
    ways: u32,
    sets: u32,
    /// Processors whose numbers are the same above these bits share it.
    shift: u32,
}

/// This processor's caches, the biggest last.
fn caches() -> Vec<Cache> {
    // The makers' leaves are alike, but not in one place.
    let leaf = if vendor() == "AuthenticAMD" {
        0x8000_001d
    } else {
        4
    };
    let mut all = Vec::new();
    for sub in (0..16).take_while(|_| has(leaf)) {
        let (a, b, c, _) = cpuid(leaf, sub);
        let kind = match a & 0x1f {
            1 => "Data",
            2 => "Instruction",
            3 => "Unified",
            _ => break,
        };
        let line = (b & 0xfff) + 1;
        let ways = (b >> 22) + 1;
        let sets = c + 1;
        let bytes = line as u64 * ((b >> 12 & 0x3ff) + 1) as u64 * ways as u64 * sets as u64;
        all.push(Cache {
            level: a >> 5 & 7,
            kind,
            kib: (bytes >> 10) as u32,
            line,
            ways,
            sets,
            shift: ((a >> 14 & 0xfff) + 1).next_power_of_two().trailing_zeros(),
        });
    }
    all
}

/// Linux's two ways to write a set of processors: `0-1,4` and `13`.
fn set(cpus: &[usize]) -> (String, String) {
    let mut list = String::new();
    let mut at = 0;
    while at < cpus.len() {
        let mut end = at;
        while cpus.get(end + 1) == Some(&(cpus[end] + 1)) {
            end += 1;
        }
        let comma = if list.is_empty() { "" } else { "," };
        let _ = write!(list, "{comma}{}", cpus[at]);
        if end > at {
            let _ = write!(list, "-{}", cpus[end]);
        }
        at = end + 1;
    }
    let words = cpus.last().map_or(0, |l| l / 32) + 1;
    let mut mask = String::new();
    for w in (0..words).rev() {
        let bits = cpus
            .iter()
            .filter(|&&c| c / 32 == w)
            .fold(0u32, |m, c| m | 1 << (c % 32));
        let _ = match mask.is_empty() {
            true => write!(mask, "{bits:x}"),
            false => write!(mask, ",{bits:08x}"),
        };
    }
    (list, mask)
}

/// The files below `/sys/devices/system/cpu` about where the processors
/// are and what caches they share: (path, contents).
pub fn files() -> Vec<(String, String)> {
    let places = places();
    let caches = caches();
    let mut out = Vec::new();
    let with = |f: &dyn Fn(&Place) -> bool| -> (String, String) {
        let cpus: Vec<usize> = (0..places.len()).filter(|&i| f(&places[i])).collect();
        set(&cpus)
    };
    for (i, p) in places.iter().enumerate() {
        let package = with(&|o| o.package == p.package);
        let core = with(&|o| (o.package, o.core) == (p.package, p.core));
        let mut put = |name: &str, text: &str| {
            out.push((format!("cpu{i}/{name}"), format!("{text}\n")));
        };
        put("topology/physical_package_id", &p.package.to_string());
        put("topology/core_id", &p.core.to_string());
        for (name, (list, mask)) in [
            ("package_cpus", &package),
            ("core_siblings", &package),
            ("core_cpus", &core),
            ("thread_siblings", &core),
        ] {
            put(&format!("topology/{name}_list"), list);
            put(&format!("topology/{name}"), mask);
        }
        for (n, c) in caches.iter().enumerate() {
            let (list, mask) = with(&|o| o.apic >> c.shift == p.apic >> c.shift);
            for (name, text) in [
                ("level", c.level.to_string()),
                ("type", c.kind.into()),
                ("size", format!("{}K", c.kib)),
                ("coherency_line_size", c.line.to_string()),
                ("ways_of_associativity", c.ways.to_string()),
                ("number_of_sets", c.sets.to_string()),
                ("shared_cpu_list", list),
                ("shared_cpu_map", mask),
            ] {
                put(&format!("cache/index{n}/{name}"), &text);
            }
        }
    }
    out
}

#[cfg(feature = "ktest")]
pub mod tests {
    use super::*;

    pub fn sets_as_linux_writes_them() {
        for (cpus, list, mask) in [
            (&[0][..], "0", "1"),
            (&[0, 1, 2, 3], "0-3", "f"),
            (&[0, 2, 3, 8], "0,2-3,8", "10d"),
            (&[1, 33], "1,33", "2,00000002"),
        ] {
            assert_eq!(set(cpus), (list.into(), mask.into()));
        }
    }

    pub fn places_from_numbers() {
        // Two threads a core, up to eight cores a package.
        let s = Shifts {
            core: 1,
            package: 4,
        };
        let p = Place::of(0x1b, s);
        assert_eq!((p.package, p.core), (1, 5));
        // Each name is of a bit there is.
        for (_, _, _, names) in FLAGS {
            assert!(names.split_whitespace().count() <= 32);
        }
    }
}
