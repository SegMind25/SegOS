//! What the desktop and `segcopy` say to each other.

/// The modifier of buffers whose program did not tell it.
pub const NOT_TOLD: u64 = 0x00ff_ffff_ffff_ffff;

/// Words of a message to the process: what to do, the buffer's number,
/// its width, height, offset, stride, format, and the modifier's halves.
pub const WORDS: usize = 9;
pub const ADD: u32 = 1;
pub const COPY: u32 = 2;
pub const DROP: u32 = 3;
/// Like `ADD`, for a buffer that is only drawn from or into: no copies.
pub const KNOW: u32 = 4;
/// Draws the buffer with the first number into all of that with the second.
/// (The card does so later: whoever shows it waits for that.)
pub const STRETCH: u32 = 5;
/// Makes a buffer (its number, width and height) that the screen can show and
/// the card draws into. Answered with a 1, its stride and the buffer.
pub const MAKE: u32 = 6;
