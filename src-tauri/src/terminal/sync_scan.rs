// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where DEC 2026 synchronized-update blocks (`ESC[?2026h` ... `ESC[?2026l`)
//! begin and end in the bytes the reader is gathering, so a visible session's
//! reader does not cut a message inside one.
//!
//! A renderer that paints while a block is half sent shows half a frame. The
//! webview holds back its own paint while the mode is set, but only once it has
//! seen the opener; a message that ends between the opener and the closer
//! leaves that to a timer, and a program that does not use the mode at all gets
//! no such protection. The reader therefore holds an open block for a short,
//! bounded time (`SYNC_MAX_HOLD`), sending whatever finished before it.
//!
//! Only the plain form `ESC [ ? 2026 h|l` is recognised, which is what agent
//! terminals write. A combined `ESC[?1;2026h` is not seen and is gathered as
//! before.
use std::time::{Duration, Instant};

/// How long an open block is waited for. A frame is written in microseconds;
/// this is for a producer that stalls between its opener and its closer, and
/// the bound that keeps a program that dies with the mode set (or never closes
/// it) from delaying everything it prints afterwards.
pub(super) const SYNC_MAX_HOLD: Duration = Duration::from_millis(50);

/// `ESC [ ? 2 0 2 6`, the part the opener and the closer share.
const PREFIX: &[u8] = b"\x1b[?2026";

pub(super) struct SyncScan {
    /// Bytes of `PREFIX` matched at the end of what has been fed, so a marker
    /// split across two reads is still found.
    matched: usize,
    open: bool,
    opened_at: Instant,
    /// The hold ran out for this block: it is not waited for again, until the
    /// program opens another.
    gave_up: bool,
    /// Offset, in the bytes gathered and not yet sent, just past the last
    /// closer. Everything before it is whole frames.
    closed_at: usize,
}

impl SyncScan {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            matched: 0,
            open: false,
            opened_at: now,
            gave_up: false,
            closed_at: 0,
        }
    }

    /// Reads `data`, which starts `base` bytes into the gathered output.
    pub(super) fn feed(&mut self, data: &[u8], base: usize, now: Instant) {
        // Position of the byte after `PREFIX` is the one that says h or l.
        for (i, &byte) in data.iter().enumerate() {
            if self.matched == PREFIX.len() {
                self.matched = 0;
                match byte {
                    b'h' => {
                        // A new block, waited for from its own start: the
                        // last one closed, was given up on, or ran out its
                        // bound without `holding` being asked (a hidden
                        // session's reader does not ask).
                        if !self.open
                            || self.gave_up
                            || now.saturating_duration_since(self.opened_at) >= SYNC_MAX_HOLD
                        {
                            self.opened_at = now;
                            self.gave_up = false;
                        }
                        self.open = true;
                        continue;
                    }
                    b'l' => {
                        self.open = false;
                        self.gave_up = false;
                        self.closed_at = base + i + 1;
                        continue;
                    }
                    _ => {}
                }
            }
            if byte == PREFIX[self.matched] {
                self.matched += 1;
            } else {
                self.matched = usize::from(byte == PREFIX[0]);
            }
        }
    }

    /// Whether an open block is being waited for. Ends the wait, for good
    /// until the next opener, once `SYNC_MAX_HOLD` has passed.
    pub(super) fn holding(&mut self, now: Instant) -> bool {
        if !self.open || self.gave_up {
            return false;
        }
        if now.saturating_duration_since(self.opened_at) >= SYNC_MAX_HOLD {
            self.gave_up = true;
            return false;
        }
        true
    }

    /// How much of the `filled` gathered bytes may be sent now: all of them,
    /// or only the whole frames before the open block.
    pub(super) fn sendable(&mut self, filled: usize, now: Instant) -> usize {
        if self.holding(now) {
            self.closed_at.min(filled)
        } else {
            filled
        }
    }

    /// How much longer the open block is waited for.
    pub(super) fn hold_remaining(&self, now: Instant) -> Duration {
        SYNC_MAX_HOLD.saturating_sub(now.saturating_duration_since(self.opened_at))
    }

    /// `cut` of the gathered bytes were sent.
    pub(super) fn consumed(&mut self, cut: usize) {
        self.closed_at = self.closed_at.saturating_sub(cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: &[u8] = b"\x1b[?2026h\x1b[Hhello\x1b[?2026l";

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    /// The defect this guards: a marker cut by a read boundary was not seen,
    /// and a block was cut in two. Every split point of a frame is tried.
    #[test]
    fn a_marker_split_across_reads_is_still_found() {
        let t0 = Instant::now();
        for split in 0..=FRAME.len() {
            let mut scan = SyncScan::new(t0);
            scan.feed(&FRAME[..split], 0, t0);
            scan.feed(&FRAME[split..], split, t0);
            assert!(!scan.holding(t0), "split at {split}: closed again");
            assert_eq!(scan.closed_at, FRAME.len(), "split at {split}");
        }
    }

    #[test]
    fn an_open_block_holds_back_everything_after_the_last_whole_frame() {
        let t0 = Instant::now();
        let mut scan = SyncScan::new(t0);
        let mut gathered = FRAME.to_vec();
        gathered.extend_from_slice(b"\x1b[?2026h\x1b[Hhalf a fra");
        scan.feed(&gathered, 0, t0);
        assert!(scan.holding(t0));
        assert_eq!(scan.sendable(gathered.len(), t0), FRAME.len());
        // The rest of the frame arrives: everything is whole.
        let rest = b"me\x1b[?2026l";
        scan.feed(rest, gathered.len(), t0);
        let total = gathered.len() + rest.len();
        assert_eq!(scan.sendable(total, t0), total);
    }

    #[test]
    fn nothing_is_held_without_an_opener() {
        let t0 = Instant::now();
        let mut scan = SyncScan::new(t0);
        scan.feed(b"plain \x1b[2J output \x1b[?25l \x1b[?2025h", 0, t0);
        assert!(!scan.holding(t0));
        assert_eq!(scan.sendable(30, t0), 30);
    }

    /// A program that dies (or forgets) with the mode set must not delay
    /// every later byte: the wait ends at the bound and stays ended.
    #[test]
    fn the_wait_for_a_closer_is_bounded_and_not_repeated() {
        let t0 = Instant::now();
        let mut scan = SyncScan::new(t0);
        scan.feed(b"\x1b[?2026hstuck", 0, t0);
        assert!(scan.holding(ms(t0, 49)));
        assert_eq!(scan.hold_remaining(ms(t0, 49)), Duration::from_millis(1));
        assert!(!scan.holding(ms(t0, 50)), "the bound is 50 ms");
        // More output while the mode is still set is not waited for.
        scan.feed(b"echo", 13, ms(t0, 60));
        assert!(!scan.holding(ms(t0, 61)));
        assert_eq!(scan.sendable(17, ms(t0, 61)), 17);
        // A new opener is a new block, waited for from its own start.
        scan.feed(b"\x1b[?2026h", 17, ms(t0, 100));
        assert!(scan.holding(ms(t0, 120)));
        assert!(!scan.holding(ms(t0, 150)));
    }

    /// The defect: `opened_at` was reset only when the scan was closed or had
    /// given up, so a block whose bound ran out with nobody asking `holding`
    /// left the next opener inheriting the stale start and not waited for.
    #[test]
    fn an_opener_after_an_unasked_expiry_gets_its_own_bound() {
        let t0 = Instant::now();
        let mut scan = SyncScan::new(t0);
        scan.feed(b"\x1b[?2026hstuck", 0, t0);
        // 100 ms on, no `holding` call in between; the program opens again.
        scan.feed(b"\x1b[?2026h", 13, ms(t0, 100));
        assert!(scan.holding(ms(t0, 120)), "the new block is waited for");
        assert!(!scan.holding(ms(t0, 150)), "and only for its own 50 ms");
    }

    #[test]
    fn sent_bytes_move_the_last_closer_back() {
        let t0 = Instant::now();
        let mut scan = SyncScan::new(t0);
        scan.feed(FRAME, 0, t0);
        scan.consumed(FRAME.len());
        scan.feed(b"\x1b[?2026hpartial", 0, t0);
        assert_eq!(scan.sendable(15, t0), 0, "nothing whole is left to send");
    }
}
