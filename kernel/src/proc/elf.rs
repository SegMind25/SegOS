//! Loading ELF executables, and the initial stack Linux gives a program.
//!
//! `ET_EXEC` programs load at their link addresses and position-independent
//! `ET_DYN` ones at Linux's usual base. A dynamically linked program names
//! its dynamic linker in `PT_INTERP` (`/lib64/ld-linux-x86-64.so.2` for
//! glibc): the kernel loads that too, below the mmap area as Linux does,
//! starts it instead of the program, and tells it where the program is
//! through the auxiliary vector (`AT_PHDR`, `AT_ENTRY`, `AT_BASE`).

use super::exec::read_some;
use crate::abi::mman::{PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::abi::{Errno, KResult};
use crate::fs::Inode;
use crate::mm::PAGE_SIZE;
use crate::mm::vm::{self, AddressSpace, Kind};
use alloc::sync::Arc;
use alloc::vec::Vec;

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_386: u16 = 3;
const EM_X86_64: u16 = 62;
/// Where Linux puts a position-independent executable (2/3 of the
/// 47-bit user space, page aligned).
const PIE_BASE: u64 = 0x5555_5555_4000;
/// The same for a 32-bit one.
const PIE_BASE32: u64 = 0x5655_5000;

/// What the loader learned, for the auxiliary vector and `brk`.
pub struct Image {
    /// The program's entry point (AT_ENTRY).
    pub entry: u64,
    /// Where execution starts: the dynamic linker's entry, or `entry`.
    pub start: u64,
    /// Load address of the dynamic linker (AT_BASE), 0 if none.
    pub interp_base: u64,
    /// The `PT_INTERP` path, if the program has one.
    pub interp: Option<alloc::string::String>,
    pub phdr: u64,
    pub phent: u64,
    pub phnum: u64,
    /// End of the highest segment: where the heap starts.
    pub end: u64,
}

struct Phdr {
    ty: u32,
    flags: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
}

fn u16_at(b: &[u8], o: usize) -> KResult<u16> {
    b.get(o..o + 2)
        .map(|s| u16::from_le_bytes(s.try_into().unwrap()))
        .ok_or(Errno::ENOEXEC)
}

fn u32_at(b: &[u8], o: usize) -> KResult<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        .ok_or(Errno::ENOEXEC)
}

fn u64_at(b: &[u8], o: usize) -> KResult<u64> {
    b.get(o..o + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
        .ok_or(Errno::ENOEXEC)
}

fn prot(flags: u32) -> u32 {
    (if flags & PF_R != 0 { PROT_READ } else { 0 })
        | (if flags & PF_W != 0 { PROT_WRITE } else { 0 })
        | (if flags & PF_X != 0 { PROT_EXEC } else { 0 })
}

/// Maps every `PT_LOAD` segment of `file` at `bias`; returns the end of the
/// highest one. The pages come from the file's page cache as they are
/// first used, copy-on-write, so processes running one program share it;
/// only the end of the initialized data, which zeros follow, is copied.
fn map_segments(
    mm: &AddressSpace,
    file: &Arc<dyn Inode>,
    path: &str,
    phdrs: &[Phdr],
    bias: u64,
) -> KResult<u64> {
    let page_down = |a: u64| a & !(PAGE_SIZE - 1);
    let size = file.size();
    let path: Arc<str> = path.into();
    let mut prev_end = 0u64; // end (page aligned) of the last region mapped
    let mut prev_prot = 0u32;
    let mut end = 0u64;
    for p in phdrs.iter().filter(|p| p.ty == PT_LOAD && p.memsz > 0) {
        if p.filesz > p.memsz || p.offset.checked_add(p.filesz).is_none_or(|e| e > size) {
            return Err(Errno::ENOEXEC);
        }
        let start = p.vaddr.checked_add(bias).ok_or(Errno::ENOEXEC)?;
        let seg_end = start.checked_add(p.memsz).ok_or(Errno::ENOEXEC)?;
        if seg_end > vm::MMAP_END.min(mm.user_end()) || start < PAGE_SIZE {
            return Err(Errno::ENOEXEC);
        }
        let mut ps = page_down(start);
        let pe = seg_end.next_multiple_of(PAGE_SIZE);
        let pr = prot(p.flags);
        if ps < prev_end {
            // This segment starts in the last page of the previous one:
            // that page gets both segments' permissions.
            mm.protect(ps, PAGE_SIZE, prev_prot | pr)?;
            ps = prev_end;
        }
        // The pages `[ps, whole)` are the file's as they are.
        let data_end = start + p.filesz;
        let whole = if start % PAGE_SIZE != p.offset % PAGE_SIZE {
            ps
        } else if p.filesz == p.memsz {
            pe
        } else {
            page_down(data_end).max(ps)
        };
        if whole > ps {
            mm.map(ps, whole - ps, pr, Kind::Image, false)
                .map_err(|_| Errno::ENOEXEC)?;
            let off = p.offset - (start - page_down(start)) + (ps - page_down(start));
            mm.set_file(ps, file.clone(), off, Some(path.clone()));
        }
        if pe > whole {
            mm.map(whole, pe - whole, pr, Kind::Image, false)
                .map_err(|_| Errno::ENOEXEC)?;
        }
        // What the segment has in the other pages: before `ps`, in the
        // page it shares, and from `whole` on.
        for (a, b) in [
            (start, ps.min(data_end)),
            (whole.max(ps).max(start), data_end),
        ] {
            let mut a = a;
            while a < b {
                let n = (b - a).min(64 << 10) as usize;
                let data = read_some(file, p.offset + (a - start), n)?;
                if data.len() != n {
                    return Err(Errno::ENOEXEC);
                }
                mm.fill(a, &data)?;
                a += n as u64;
            }
        }
        prev_end = prev_end.max(pe);
        prev_prot = pr;
        end = end.max(seg_end);
    }
    if end == 0 {
        return Err(Errno::ENOEXEC);
    }
    Ok(end)
}

/// Loads the dynamic linker (an `ET_DYN` file) into the mmap area of `mm`;
/// returns its load address and entry point.
pub fn load_interp(mm: &AddressSpace, file: &Arc<dyn Inode>, path: &str) -> KResult<(u64, u64)> {
    let parsed = parse(file)?;
    if parsed.ty != ET_DYN || parsed.is_32bit != mm.is_32bit() {
        return Err(Errno::ELIBBAD);
    }
    let span = parsed
        .phdrs
        .iter()
        .filter(|p| p.ty == PT_LOAD)
        .map(|p| p.vaddr + p.memsz)
        .max()
        .ok_or(Errno::ELIBBAD)?
        .next_multiple_of(PAGE_SIZE);
    let base = mm.find_free(span)?;
    map_segments(mm, file, path, &parsed.phdrs, base)?;
    Ok((base, base + parsed.entry))
}

/// The ELF header fields and program headers of `file`.
fn parse(inode: &Arc<dyn Inode>) -> KResult<Parsed> {
    let file = &read_some(inode, 0, 64)?[..];
    if file.len() < 52 || &file[..4] != b"\x7fELF" {
        return Err(Errno::ENOEXEC);
    }
    // Little-endian, version 1; 64-bit x86-64 or 32-bit x86.
    let is_32bit = match (file[4], u16_at(file, 18)?) {
        (2, EM_X86_64) => false,
        (1, EM_386) => true,
        _ => return Err(Errno::ENOEXEC),
    };
    if file[5] != 1 || file[6] != 1 {
        return Err(Errno::ENOEXEC);
    }
    if is_32bit {
        return parse32(inode, file);
    }
    let ty = u16_at(file, 16)?;
    let entry = u64_at(file, 24)?;
    let phoff = u64_at(file, 32)?;
    let phentsize = u16_at(file, 54)? as usize;
    let phnum = u16_at(file, 56)? as usize;
    if phentsize < 56 || phnum == 0 || phnum > 128 {
        return Err(Errno::ENOEXEC);
    }
    let table = &read_some(inode, phoff, phnum * phentsize)?[..];
    let mut phdrs = Vec::with_capacity(phnum);
    for i in 0..phnum {
        let o = i * phentsize;
        phdrs.push(Phdr {
            ty: u32_at(table, o)?,
            flags: u32_at(table, o + 4)?,
            offset: u64_at(table, o + 8)?,
            vaddr: u64_at(table, o + 16)?,
            filesz: u64_at(table, o + 32)?,
            memsz: u64_at(table, o + 40)?,
        });
    }
    Ok(Parsed {
        ty,
        entry,
        phoff,
        phentsize,
        phnum,
        phdrs,
        is_32bit,
    })
}

/// The rest of [`parse`] for a 32-bit file.
fn parse32(inode: &Arc<dyn Inode>, file: &[u8]) -> KResult<Parsed> {
    let word = |b: &[u8], o| u32_at(b, o).map(u64::from);
    let phoff = word(file, 28)?;
    let phentsize = u16_at(file, 42)? as usize;
    let phnum = u16_at(file, 44)? as usize;
    if phentsize < 32 || phnum == 0 || phnum > 128 {
        return Err(Errno::ENOEXEC);
    }
    let table = &read_some(inode, phoff, phnum * phentsize)?[..];
    let phdrs = (0..phnum)
        .map(|i| {
            let o = i * phentsize;
            Ok(Phdr {
                ty: u32_at(table, o)?,
                offset: word(table, o + 4)?,
                vaddr: word(table, o + 8)?,
                filesz: word(table, o + 16)?,
                memsz: word(table, o + 20)?,
                flags: u32_at(table, o + 24)?,
            })
        })
        .collect::<KResult<Vec<_>>>()?;
    Ok(Parsed {
        ty: u16_at(file, 16)?,
        entry: word(file, 24)?,
        phoff,
        phentsize,
        phnum,
        phdrs,
        is_32bit: true,
    })
}

struct Parsed {
    is_32bit: bool,
    ty: u16,
    entry: u64,
    phoff: u64,
    phentsize: usize,
    phnum: usize,
    phdrs: Vec<Phdr>,
}

/// Maps the program's segments into `mm` (and its dynamic linker's, once
/// the caller has read it: see [`load_interp`]).
pub fn load(mm: &AddressSpace, file: &Arc<dyn Inode>, path: &str) -> KResult<Image> {
    let Parsed {
        ty,
        entry,
        phoff,
        phentsize,
        phnum,
        phdrs,
        is_32bit,
    } = parse(file)?;
    if is_32bit {
        mm.set_32bit();
    }
    let bias = match ty {
        ET_EXEC => 0,
        ET_DYN if is_32bit => PIE_BASE32,
        ET_DYN => PIE_BASE,
        _ => return Err(Errno::ENOEXEC),
    };

    let end = map_segments(mm, file, path, &phdrs, bias)?;
    let interp = match phdrs.iter().find(|p| p.ty == PT_INTERP) {
        Some(p) => {
            // (Linux's PATH_MAX.)
            if p.filesz > 4096 {
                return Err(Errno::ENOEXEC);
            }
            let raw = read_some(file, p.offset, p.filesz as usize)?;
            let path = raw.split(|&b| b == 0).next().unwrap_or(&[]);
            Some(alloc::string::String::from(
                core::str::from_utf8(path).map_err(|_| Errno::ENOEXEC)?,
            ))
        }
        None => None,
    };

    // Where the program headers are in memory, for AT_PHDR.
    let phdr = match phdrs.iter().find(|p| p.ty == PT_PHDR) {
        Some(p) => p.vaddr + bias,
        None => phdrs
            .iter()
            .find(|p| p.ty == PT_LOAD && p.offset <= phoff && phoff < p.offset + p.filesz)
            .map(|p| p.vaddr + bias + (phoff - p.offset))
            .unwrap_or(0),
    };
    Ok(Image {
        entry: entry + bias,
        start: entry + bias,
        interp_base: 0,
        interp,
        phdr,
        phent: phentsize as u64,
        phnum: phnum as u64,
        end,
    })
}

// Auxiliary vector keys (elf.h).
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_FLAGS: u64 = 8;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_PLATFORM: u64 = 15;
const AT_HWCAP: u64 = 16;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_HWCAP2: u64 = 26;
const AT_MINSIGSTKSZ: u64 = 51;
const AT_EXECFN: u64 = 31;
const AT_SYSINFO_EHDR: u64 = 33;

/// Maps the main thread's stack and writes what a Linux program finds on
/// it at `_start`, from `rsp` upwards: argc, argv[], NULL, envp[], NULL,
/// the auxiliary vector, then the strings. Returns `rsp` (16-byte aligned).
/// `ids` are AT_UID, AT_EUID, AT_GID and AT_EGID (as the program's user
/// namespace sees them), `secure` AT_SECURE.
pub fn build_stack(
    mm: &AddressSpace,
    image: &Image,
    path: &str,
    argv: &[&str],
    envp: &[&str],
    ids: [u32; 4],
    secure: bool,
) -> KResult<u64> {
    let bottom = mm.user_end() - vm::STACK_SIZE;
    mm.map(
        bottom,
        vm::STACK_SIZE,
        PROT_READ | PROT_WRITE,
        Kind::Stack,
        false,
    )?;

    let mut sp = mm.user_end();
    let push_bytes = |bytes: &[u8], sp: &mut u64| -> KResult<u64> {
        *sp -= bytes.len() as u64;
        mm.copy_to(*sp, bytes)?;
        Ok(*sp)
    };
    // Strings, with their NUL terminators; Linux puts the executable's
    // name highest.
    let cstr = |s: &str, sp: &mut u64| -> KResult<u64> {
        let mut v = Vec::with_capacity(s.len() + 1);
        v.extend_from_slice(s.as_bytes());
        v.push(0);
        push_bytes(&v, sp)
    };
    sp -= 8; // an empty word at the very top, as Linux leaves
    let execfn = cstr(path, &mut sp)?;
    let mut env_ptrs = Vec::with_capacity(envp.len());
    for e in envp.iter().rev() {
        env_ptrs.push(cstr(e, &mut sp)?);
    }
    env_ptrs.reverse();
    let mut arg_ptrs = Vec::with_capacity(argv.len());
    for a in argv.iter().rev() {
        arg_ptrs.push(cstr(a, &mut sp)?);
    }
    arg_ptrs.reverse();
    let small = mm.is_32bit();
    let platform = cstr(if small { "i686" } else { "x86_64" }, &mut sp)?;
    let mut random = [0u8; 16];
    crate::random::fill(&mut random);
    sp &= !15;
    sp -= 16;
    mm.copy_to(sp, &random)?;
    let random_at = sp;

    let hwcap = crate::hal::x86::cpuid(1, 0).3 as u64;
    // (Without one, 0: libraries then make system calls.)
    let vdso = if small {
        0
    } else {
        crate::vdso::map(mm).unwrap_or(0)
    };
    let auxv: [(u64, u64); 21] = [
        (AT_SYSINFO_EHDR, vdso),
        (AT_PHDR, image.phdr),
        (AT_PHENT, image.phent),
        (AT_PHNUM, image.phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_BASE, image.interp_base),
        (AT_FLAGS, 0),
        (AT_ENTRY, image.entry),
        (AT_UID, ids[0] as u64),
        (AT_EUID, ids[1] as u64),
        (AT_GID, ids[2] as u64),
        (AT_EGID, ids[3] as u64),
        (AT_PLATFORM, platform),
        (AT_HWCAP, hwcap),
        (AT_CLKTCK, crate::hal::apic::HZ),
        (AT_SECURE, secure as u64),
        (AT_RANDOM, random_at),
        (AT_HWCAP2, 0),
        (AT_MINSIGSTKSZ, super::signal::least_stack()),
        (AT_EXECFN, execfn),
        (AT_NULL, 0),
    ];
    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend(&arg_ptrs);
    words.push(0);
    words.extend(&env_ptrs);
    words.push(0);
    // A 32-bit C library takes one at 0 for one.
    let auxv = &auxv[(vdso == 0) as usize..];
    for &(k, v) in auxv {
        words.push(k);
        words.push(v);
    }
    // rsp must be 16-byte aligned with argc at [rsp].
    let size = if small { 4 } else { 8 };
    sp = (sp - words.len() as u64 * size) & !15;
    let bytes: Vec<u8> = if small {
        words
            .iter()
            .flat_map(|&w| (w as u32).to_le_bytes())
            .collect()
    } else {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    };
    mm.copy_to(sp, &bytes)?;
    let end = sp + bytes.len() as u64;
    mm.set_start_info(vm::StartInfo {
        environ: env_ptrs.first().copied().unwrap_or(execfn)..execfn,
        auxv: end - auxv.len() as u64 * 2 * size..end,
    });
    if sp < bottom + PAGE_SIZE {
        return Err(Errno::E2BIG);
    }
    Ok(sp)
}
