//! The sound card, whichever driver has it: two streams, one out and one
//! in, of 48 kHz, 16 bits and 2 channels, each going round a cyclic buffer
//! of [`RING`] bytes. `sound.rs` mixes what programs play into the one and
//! hands out what the other recorded.

use super::msi::Irq;
use crate::sync::SpinLock;
use alloc::boxed::Box;

/// Bytes in a stream's cyclic buffer, and at most between its interrupts.
pub const RING: usize = 64 << 10;
pub const PERIOD: usize = 1024;

#[derive(Clone, Copy, PartialEq)]
pub enum Dir {
    Out = 0,
    In = 1,
}

pub trait Card: Send {
    /// What it is called (`HDA Intel`), and the short name of its driver.
    fn name(&self) -> (&'static str, &'static str);
    /// Where its registers are.
    fn base(&self) -> u64;
    /// Its interrupt; without one, somebody looks every few milliseconds.
    fn irq(&self) -> Option<&'static Irq>;
    /// Whether there is a microphone or a line input.
    fn records(&self) -> bool;
    /// Starts a stream at the beginning of its cyclic buffer (zeroed).
    fn start(&mut self, dir: Dir);
    fn stop(&mut self, dir: Dir);
    /// Acknowledges the streams' interrupts; returns whether there were any.
    fn acknowledge(&mut self) -> bool;
    /// Where the card is in a cyclic buffer (bytes).
    fn position(&mut self, dir: Dir) -> usize;
    /// The pages of a cyclic buffer.
    fn pages(&self, dir: Dir) -> &[u64];
}

static CARD: SpinLock<Option<Box<dyn Card>>> = SpinLock::new(None);

pub fn present() -> bool {
    CARD.lock().is_some()
}

pub fn records() -> bool {
    CARD.lock().as_ref().is_some_and(|c| c.records())
}

/// Runs `f` on the card, if there is one.
pub fn with<R>(f: impl FnOnce(&mut dyn Card) -> R) -> Option<R> {
    let mut card = CARD.lock();
    card.as_mut().map(|c| f(c.as_mut()))
}

/// The first card with something to play on is the sound card.
pub fn add(card: impl Card + 'static) {
    CARD.lock().get_or_insert_with(|| Box::new(card));
}
