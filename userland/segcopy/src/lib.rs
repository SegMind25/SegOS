//! What the desktop and `segcopy` say to each other.

/// The modifier of buffers whose program did not tell it.
pub const NOT_TOLD: u64 = 0x00ff_ffff_ffff_ffff;

/// Words of a message to the process: what to do, the buffer's number,
/// its width, height, offset, stride, format, and the modifier's halves.
pub const WORDS: usize = 9;
pub const ADD: u32 = 1;
pub const COPY: u32 = 2;
pub const DROP: u32 = 3;
