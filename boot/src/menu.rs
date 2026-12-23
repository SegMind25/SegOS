//! The question which system to start, on a computer that also has
//! others: Windows, or Linux.
//!
//! Another system is not loaded from here: the firmware is asked to start it at
//! the next start (its BootNext variable), and the computer restarts. The
//! TPM then sees its usual start, and Windows's BitLocker does not ask for its
//! recovery key.

use crate::{console, efi, info, ucs2};
use core::ffi::c_void;
use core::ptr::null_mut;

/// How long to wait for a key before SegOS starts.
const SECONDS: usize = 5;
const TICK_MS: usize = 50;

const ORDER_STR: &str = "BootOrder";
static ORDER: [u16; ORDER_STR.len() + 1] = ucs2(ORDER_STR);
const NEXT_STR: &str = "BootNext";
static NEXT: [u16; NEXT_STR.len() + 1] = ucs2(NEXT_STR);

/// Reads the firmware variable `name` (with its NUL) into `buf`; its
/// length, or 0.
fn variable(st: &efi::SystemTable, name: &[u16], buf: &mut [u8]) -> usize {
    let mut size = buf.len();
    // SAFETY: valid runtime services, a NUL-terminated name and a buffer
    // of `size` bytes.
    let s = unsafe {
        ((*st.runtime_services).get_variable)(
            name.as_ptr(),
            &efi::GLOBAL_VARIABLE_GUID,
            null_mut(),
            &mut size,
            buf.as_mut_ptr().cast::<c_void>(),
        )
    };
    if s == efi::SUCCESS { size } else { 0 }
}

/// "Boot0004", as UCS-2 with its NUL.
fn entry_name(n: u16) -> [u16; 9] {
    let mut name = [0u16; 9];
    for (to, b) in name.iter_mut().zip(b"Boot") {
        *to = *b as u16;
    }
    for i in 0..4 {
        name[4 + i] = b"0123456789ABCDEF"[(n >> (12 - 4 * i)) as usize & 15] as u16;
    }
    name
}

/// Most systems listed besides SegOS.
const MOST: usize = 8;
/// The longest name shown.
const NAME: usize = 32;

/// Another system, from the firmware's list.
#[derive(Clone, Copy)]
struct System {
    /// Its entry's number.
    entry: u16,
    name: [u8; NAME],
    len: usize,
}

impl System {
    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.len]).unwrap_or("?")
    }
}

/// Whether two texts, the first of UCS-2 characters, are the same but for
/// capitals.
fn same(a: &[[u8; 2]], b: &str) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.bytes())
            .all(|(x, y)| x[1] == 0 && x[0].eq_ignore_ascii_case(&y))
}

/// A system's entry has the partition and the file of its loader: a hard
/// drive node and a file path node, after the attributes (32 bits), the
/// path's length (16) and the name. Entries the firmware made up itself
/// name a device only, or the file any disk may be started from; so does
/// SegOS's.
fn system(entry: u16, option: &[u8]) -> Option<System> {
    let active = option.first()? & 1 != 0;
    let chars = option.get(6..)?.as_chunks::<2>().0;
    let end = chars.iter().position(|c| *c == [0, 0])?;
    let title = &chars[..end];
    let mut path = option.get(6 + 2 * (end + 1)..)?;
    let (mut drive, mut file) = (false, false);
    while let [ty, sub, a, b, ..] = *path {
        let len = u16::from_le_bytes([a, b]) as usize;
        if len < 4 || ty == 0x7f {
            break;
        }
        match (ty, sub) {
            (4, 1) => drive = true,
            (4, 4) => {
                let f = path.get(4..len)?.as_chunks::<2>().0;
                let end = f.iter().position(|c| *c == [0, 0]).unwrap_or(f.len());
                file = !same(&f[..end], "\\EFI\\BOOT\\BOOTX64.EFI");
            }
            _ => {}
        }
        path = path.get(len..)?;
    }
    if !(active && drive && file) || title.is_empty() {
        return None;
    }
    let mut s = System {
        entry,
        name: [0; NAME],
        len: 0,
    };
    let title = if same(title, "Windows Boot Manager") {
        &title[..7]
    } else {
        title
    };
    for c in title.iter().take(NAME) {
        let plain = c[1] == 0 && (0x20..0x7f).contains(&c[0]);
        s.name[s.len] = if plain { c[0] } else { b'?' };
        s.len += 1;
    }
    Some(s)
}

/// The other systems in the firmware's list, in its order.
fn systems(st: &efi::SystemTable, out: &mut [Option<System>; MOST]) -> usize {
    let mut order = [0u8; 256];
    let len = variable(st, &ORDER, &mut order);
    let mut n = 0;
    for &e in order[..len].as_chunks().0 {
        let e = u16::from_le_bytes(e);
        let mut option = [0u8; 1024];
        let len = variable(st, &entry_name(e), &mut option);
        if n < MOST
            && let Some(s) = system(e, &option[..len])
        {
            out[n] = Some(s);
            n += 1;
        }
    }
    n
}

/// `choice` 0 is SegOS, the others are `others` in their order.
fn draw(
    out: &efi::SimpleTextOutput,
    others: &[Option<System>],
    choice: usize,
    left: Option<usize>,
) {
    const NORMAL: usize = 0x07;
    const CHOSEN: usize = 0x30;
    const TOP: usize = 3;
    let p = (&raw const *out).cast_mut();
    let color = |c: usize| {
        // SAFETY: the console is valid while boot services are active.
        unsafe { (out.set_attribute)(p, c) };
    };
    let at = |row: usize| {
        // SAFETY: as above.
        unsafe { (out.set_cursor_position)(p, 4, row) };
    };
    at(TOP);
    console::con_print(format_args!("Which system should start?"));
    let names = others.iter().flatten().map(|s| s.name());
    for (i, name) in core::iter::once("SegOS").chain(names).enumerate() {
        at(TOP + 2 + i);
        color(if i == choice { CHOSEN } else { NORMAL });
        console::con_print(format_args!("  {name:<34}"));
        color(NORMAL);
    }
    at(TOP + 4 + others.len());
    match left {
        Some(s) => console::con_print(format_args!(
            "Up and Down choose, Enter starts. SegOS starts in {s} s. "
        )),
        None => console::con_print(format_args!(
            "Up and Down choose, Enter starts.                        "
        )),
    }
}

/// Asks, if there is another system to choose, and restarts into it if it
/// is chosen.
pub fn show(st: &efi::SystemTable, bs: &efi::BootServices) {
    let mut others = [None; MOST];
    let n = systems(st, &mut others);
    let others = &others[..n];
    if n == 0 || st.con_in.is_null() || st.con_out.is_null() {
        return;
    }
    // SAFETY: valid while boot services are active.
    let (out, keys) = unsafe { (&*st.con_out, st.con_in) };
    // SAFETY: as above.
    unsafe {
        (out.clear_screen)(st.con_out);
        // A key pressed for the firmware's own menu is not an answer.
        ((*keys).reset)(keys, false);
    }
    let mut choice = 0;
    let mut left = Some(SECONDS * 1000);
    draw(out, others, choice, Some(SECONDS));
    loop {
        let mut key = efi::InputKey::default();
        // SAFETY: a valid protocol and out pointer.
        if unsafe { ((*keys).read_key_stroke)(keys, &mut key) } == efi::SUCCESS {
            left = None;
            match (key.scan_code, key.unicode_char) {
                (efi::SCAN_UP, _) => choice = choice.saturating_sub(1),
                (efi::SCAN_DOWN, _) => choice = (choice + 1).min(n),
                (_, 13) => break,
                _ => {}
            }
            draw(out, others, choice, None);
            continue;
        }
        if let Some(ms) = left {
            if ms == 0 {
                break;
            }
            left = Some(ms - TICK_MS);
            if ms % 1000 == 0 {
                draw(out, others, choice, Some(ms / 1000));
            }
        }
        // SAFETY: plain boot service call.
        unsafe { (bs.stall)(TICK_MS * 1000) };
    }
    // SAFETY: as above.
    unsafe { (out.clear_screen)(st.con_out) };
    let Some(Some(other)) = choice.checked_sub(1).map(|i| others[i]) else {
        return;
    };
    info!("restarting into {}", other.name());
    let next = other.entry.to_le_bytes();
    // SAFETY: valid runtime services, a NUL-terminated name and two bytes.
    unsafe {
        let s = ((*st.runtime_services).set_variable)(
            NEXT.as_ptr(),
            &efi::GLOBAL_VARIABLE_GUID,
            efi::VARIABLE_KEPT,
            next.len(),
            next.as_ptr().cast(),
        );
        if s == efi::SUCCESS {
            ((*st.runtime_services).reset_system)(efi::RESET_COLD, 0, 0, core::ptr::null());
        }
        info!("the firmware does not let SegOS start it ({s:#x}): choose it in");
        info!("the computer's own boot menu. SegOS starts now.");
        (bs.stall)(5_000_000);
    }
}
