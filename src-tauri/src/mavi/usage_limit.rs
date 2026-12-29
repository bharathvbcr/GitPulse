// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! When a thread that hit its usage limit may go on, and what it keeps for
//! that. Nothing is sent by itself unless the person turned that on in Settings
//! or asked for it on the thread.
//!
//! Only a limit the agent reports in a structured event, with the time it
//! resets, counts. What it writes is never read for one.

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What is sent once the limit has reset.
pub(super) const TEXT: &str = "Continue from where you left off.";
/// Whom the timeline says that turn is from.
pub(super) const ORIGIN: &str = "auto_resume";
/// The most turns in a row that are sent this way without one ending well.
pub(super) const MAX_TRIES: u32 = 3;
/// How often a thread looks whether its time has come.
pub(super) const LOOK_EVERY: Duration = Duration::from_millis(500);

/// A limit that resets later than this is left to the person.
const LONGEST_WAIT_MS: u64 = 6 * 60 * 60 * 1000;
/// How long after the reset the turn is sent.
const AFTER_RESET_MS: u64 = 60 * 1000;
/// How far apart two threads are continued.
const APART_MS: u64 = 30 * 1000;
/// Later than this, as after the computer slept, nothing is sent.
const TOO_LATE_MS: u64 = 30 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Plan {
    At(u64),
    No(Reason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    NoResetTime,
    AlreadyReset,
    TooFar,
    TriesUsed,
}

/// Whether and when a thread is continued, given when its limit resets.
pub(super) fn plan(resets_at_ms: Option<u64>, now_ms: u64, tries: u32) -> Plan {
    let Some(resets) = resets_at_ms else {
        return Plan::No(Reason::NoResetTime);
    };
    if resets <= now_ms {
        return Plan::No(Reason::AlreadyReset);
    }
    if resets - now_ms > LONGEST_WAIT_MS {
        return Plan::No(Reason::TooFar);
    }
    if tries >= MAX_TRIES {
        return Plan::No(Reason::TriesUsed);
    }
    Plan::At(resets + AFTER_RESET_MS)
}

pub(super) fn too_late(at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(at_ms) > TOO_LATE_MS
}

/// The first time from `at_ms` on that is [`APART_MS`] from every booked one.
fn spaced(booked: &mut Vec<u64>, at_ms: u64, now_ms: u64) -> u64 {
    booked.retain(|taken| taken + APART_MS > now_ms);
    booked.sort_unstable();
    let mut at = at_ms;
    for taken in booked.iter() {
        if at < taken + APART_MS && *taken < at + APART_MS {
            at = taken + APART_MS;
        }
    }
    booked.push(at);
    at
}

/// [`spaced`] among every thread of this process: they usually share one limit.
pub(super) fn book(at_ms: u64, now_ms: u64) -> u64 {
    static BOOKED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut booked = BOOKED.lock().unwrap_or_else(|p| p.into_inner());
    spaced(&mut booked, at_ms, now_ms)
}

/// The turn a thread will send itself, as the page shows it.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct MaviResume {
    pub at_ms: u64,
    /// Which try this will be, from 1.
    pub attempt: u32,
    pub max: u32,
}

/// The turn a thread waits to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Waiting {
    pub at_ms: u64,
    /// The person asked for this one; it does not need the setting.
    pub once: bool,
    /// Its time came and it is on its way.
    pub sending: bool,
}

/// What one thread keeps about its usage limit.
#[derive(Debug, Default)]
pub(super) struct Limit {
    /// The limit reported in the running turn, with its reset time if it said.
    hit: Option<Option<u64>>,
    /// The last turn failed at a limit that resets then, soon enough to wait.
    resets_at_ms: Option<u64>,
    waiting: Option<Waiting>,
    tries: u32,
    /// Changes whenever what is waited for does, so a send under way can tell,
    /// without the thread's lock, that it was called off.
    token: Arc<AtomicU64>,
}

impl Limit {
    pub(super) fn reported(&mut self, resets_at_ms: Option<u64>) {
        self.hit = Some(resets_at_ms);
    }

    pub(super) fn lifted(&mut self) {
        self.hit = None;
    }

    pub(super) fn resets_at_ms(&self) -> Option<u64> {
        self.resets_at_ms
    }

    pub(super) fn waiting(&self) -> Option<Waiting> {
        self.waiting
    }

    pub(super) fn tries(&self) -> u32 {
        self.tries
    }

    pub(super) fn token(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.token)
    }

    /// The token's value now.
    pub(super) fn round(&self) -> u64 {
        self.token.load(Ordering::Acquire)
    }

    pub(super) fn shown(&self) -> Option<MaviResume> {
        self.waiting.map(|waiting| MaviResume {
            at_ms: waiting.at_ms,
            attempt: self.tries + 1,
            max: MAX_TRIES,
        })
    }

    /// Waits until `at_ms`. A person's own request starts the count again.
    pub(super) fn wait_until(&mut self, at_ms: u64, once: bool) {
        if once {
            self.tries = 0;
        }
        self.set(Some(Waiting {
            at_ms,
            once,
            sending: false,
        }));
    }

    /// Marks what is waited for as on its way. It stays the same round.
    pub(super) fn sending(&mut self) {
        if let Some(waiting) = self.waiting.as_mut() {
            waiting.sending = true;
        }
    }

    pub(super) fn call_off(&mut self) {
        self.set(None);
    }

    /// The thread is over: nothing is left to continue.
    pub(super) fn clear(&mut self) {
        self.hit = None;
        self.resets_at_ms = None;
        self.call_off();
    }

    /// A turn begins. `ours` when it is the one waited for, `by_person` when the
    /// person sent it. Any other the host sent leaves the count as it is.
    pub(super) fn turn_began(&mut self, ours: bool, by_person: bool) {
        self.clear();
        if ours {
            self.tries += 1;
        } else if by_person {
            self.tries = 0;
        }
    }

    /// A turn ended. `failed` when it did and the thread may be continued.
    pub(super) fn turn_ended(&mut self, ok: bool, failed: bool, now_ms: u64) {
        let hit = self.hit.take();
        self.clear();
        if ok {
            self.tries = 0;
        }
        if failed {
            self.resets_at_ms = hit
                .flatten()
                .filter(|resets| matches!(plan(Some(*resets), now_ms, 0), Plan::At(_)));
        }
    }

    fn set(&mut self, waiting: Option<Waiting>) {
        self.waiting = waiting;
        self.token.fetch_add(1, Ordering::AcqRel);
    }

    #[cfg(all(test, unix))]
    pub(super) fn move_to(&mut self, at_ms: u64) {
        if let Some(waiting) = self.waiting.as_mut() {
            waiting.at_ms = at_ms;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;
    const HOUR: u64 = 60 * 60 * 1000;

    #[test]
    fn a_thread_is_continued_only_at_a_known_reset_that_is_near_and_not_forever() {
        assert_eq!(
            plan(Some(NOW + HOUR), NOW, 0),
            Plan::At(NOW + HOUR + 60_000)
        );
        assert_eq!(
            plan(Some(NOW + HOUR), NOW, MAX_TRIES - 1),
            Plan::At(NOW + HOUR + 60_000)
        );
        for (resets, tries, why) in [
            (None, 0, Reason::NoResetTime),
            (Some(NOW), 0, Reason::AlreadyReset),
            (Some(NOW - HOUR), 0, Reason::AlreadyReset),
            (Some(NOW + 7 * 24 * HOUR), 0, Reason::TooFar),
            (Some(NOW + HOUR), MAX_TRIES, Reason::TriesUsed),
        ] {
            assert_eq!(plan(resets, NOW, tries), Plan::No(why));
        }
        assert!(!too_late(NOW - HOUR / 2, NOW));
        assert!(too_late(NOW - HOUR, NOW));
        assert!(!too_late(NOW + HOUR, NOW));
    }

    #[test]
    fn threads_that_share_a_limit_are_continued_one_after_the_other() {
        let mut booked = Vec::new();
        assert_eq!(spaced(&mut booked, NOW, NOW), NOW);
        assert_eq!(spaced(&mut booked, NOW, NOW), NOW + 30_000);
        assert_eq!(spaced(&mut booked, NOW + 1, NOW), NOW + 60_000);
        assert_eq!(spaced(&mut booked, NOW + HOUR, NOW), NOW + HOUR);
        // One that comes earlier does not wait for a later one.
        assert_eq!(spaced(&mut booked, NOW + HOUR / 2, NOW), NOW + HOUR / 2);
        assert_eq!(
            spaced(&mut booked, NOW + HOUR, NOW + HOUR),
            NOW + HOUR + 30_000
        );
        assert_eq!(booked.len(), 2, "past times are forgotten");
    }

    #[test]
    fn only_a_failed_turn_at_a_limit_leaves_something_to_continue() {
        let resets = NOW + HOUR;
        let mut limit = Limit::default();
        limit.reported(Some(resets));
        limit.turn_ended(true, false, NOW);
        assert_eq!(limit.resets_at_ms(), None, "extra usage covered it");
        limit.turn_ended(false, true, NOW);
        assert_eq!(limit.resets_at_ms(), None, "it failed for another reason");
        limit.reported(Some(resets));
        limit.lifted();
        limit.turn_ended(false, true, NOW);
        assert_eq!(limit.resets_at_ms(), None);
        limit.reported(None);
        limit.turn_ended(false, true, NOW);
        assert_eq!(limit.resets_at_ms(), None);
        limit.reported(Some(resets));
        limit.turn_ended(false, true, NOW);
        assert_eq!(limit.resets_at_ms(), Some(resets));

        // The tries add up until a turn ends well or the person steps in.
        for tries in 1..=2 {
            limit.wait_until(resets, false);
            let round = limit.round();
            assert_eq!(limit.shown().map(|shown| shown.attempt), Some(tries));
            limit.sending();
            assert_eq!(limit.round(), round);
            limit.turn_began(true, false);
            assert_ne!(limit.round(), round);
            assert_eq!((limit.tries(), limit.waiting()), (tries, None));
        }
        limit.turn_ended(true, false, NOW);
        assert_eq!(limit.tries(), 0);
        limit.turn_began(true, false);
        // A result the host hands to the thread is neither.
        limit.turn_began(false, false);
        assert_eq!(limit.tries(), 1);
        limit.turn_began(false, true);
        assert_eq!(limit.tries(), 0);
    }
}
