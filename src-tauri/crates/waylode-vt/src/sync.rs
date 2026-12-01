//! Synchronized-update (DEC 2026) timeout modelled as a flag.
//!
//! vte's `Processor::advance` consults `Timeout::pending_timeout` before every
//! chunk. If that answered from a clock, a timeout that lapsed while bytes were
//! buffered would make `advance` parse new bytes ahead of the buffered ones.
//! `FlagSync` therefore stays pending until `clear_timeout`, which vte calls
//! from `stop_sync`; the deadline is only recorded for the owner of the timer.

use std::time::{Duration, Instant};

use alacritty_terminal::vte::ansi::Timeout;

/// Pending flag plus the deadline the owner's timer should enforce.
#[derive(Debug, Default)]
pub struct FlagSync {
    deadline: Option<Instant>,
}

impl FlagSync {
    /// When the open synchronized update should be forced closed, if one is open.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
}

impl Timeout for FlagSync {
    fn set_timeout(&mut self, duration: Duration) {
        self.deadline = Some(Instant::now() + duration);
    }

    fn clear_timeout(&mut self) {
        self.deadline = None;
    }

    /// Never reads a clock: pending from `set_timeout` until `clear_timeout`.
    fn pending_timeout(&self) -> bool {
        self.deadline.is_some()
    }
}
