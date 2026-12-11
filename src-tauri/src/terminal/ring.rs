//! The newest output of one session, kept whatever happens to its view.
//!
//! A view that takes a session over (`attach_session`) starts from an empty
//! screen. Until this, the only thing it could be shown was what the program
//! drew after a resize nudge: a full-screen program repaints on `SIGWINCH`, but
//! a shell prompt, `cargo test` or `tail -f` does not, and their tab came back
//! blank. Output read while no view held the session was dropped
//! (`Route::Hold`), so there was nothing else to show.
//!
//! The reader appends every chunk here before it routes it, held or not, and
//! `attach` sends the newest of it to the new view first.
//!
//! The ring is one output window (`flow::OUTPUT_WINDOW`) long. A replay is
//! paid for with the new view's credit, and that view acknowledges nothing
//! until `attach` has returned and its channel is bound to the session, so a
//! replay must fit inside one fresh window or it would wait out the stall
//! timeout and be shed. Keeping more than can be replayed is memory nothing
//! reads.

use super::flow::OUTPUT_WINDOW;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Bytes a focused ring keeps.
pub const RING_BYTES: usize = OUTPUT_WINDOW;

/// Bytes a detached or hidden ring keeps.
pub const BACKGROUND_RING_BYTES: usize = super::memory_governor::BACKGROUND_RING_BYTES;

/// Somewhere a session's every output chunk is also copied, before it is
/// routed and whatever the route: the terminal host's durable transcript
/// (`host::transcripts`). The ring is the one place that sees all of a
/// session's output, held, shed or delivered, so it is where a copy is taken.
///
/// `chunk` runs inside [`Ring::push`], which the reader calls with the ring's
/// lock held and while that lock is also held across a wait for the view's
/// credit. An implementation must therefore never block, and never wait on a
/// lock that anything holding the ring's lock could be waiting for.
pub(super) trait Tap: Send + Sync {
    fn chunk(&self, data: &[u8]);
}

/// Taps waiting for the session they were armed for to start. A registry owns
/// one; a session claims its tap when its ring is made, so the first byte it
/// prints is already copied, which arming after the spawn could not promise
/// (a program that prints and exits at once beats the arming).
#[derive(Default)]
pub(super) struct Taps {
    armed: Mutex<HashMap<String, Arc<dyn Tap>>>,
}

impl Taps {
    /// The next session started under `session` copies its output to `tap`.
    /// Its caller, the terminal host, is unix-only; the ring tests use it everywhere.
    #[cfg(any(unix, test))]
    pub(super) fn arm(&self, session: &str, tap: Arc<dyn Tap>) {
        self.armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.to_owned(), tap);
    }

    /// A spawn that failed before its ring was made leaves nothing armed.
    #[cfg(any(unix, test))]
    pub(super) fn disarm(&self, session: &str) {
        self.armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }

    fn claim(&self, session: &str) -> Option<Arc<dyn Tap>> {
        self.armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session)
    }
}

/// Where in a session's output its PTY last changed size.
///
/// The ring keeps no size history, but a replay can be trusted at the current
/// size when no byte in it was drawn at another one. That holds when the PTY
/// last changed size before the first byte was printed: every byte ever
/// printed, and so every byte the ring holds, came after. It is atomics and not
/// ring state because a resize must never wait on the ring's lock, which a
/// reader waiting for a view's credit keeps for as long as it waits.
#[derive(Default)]
pub(super) struct SizeMark {
    /// Every byte the ring has been given, kept or not (a copy of
    /// `Ring::written` that can be read without the ring's lock).
    written: AtomicU64,
    /// `written` when the PTY last changed size.
    changed_at: AtomicU64,
}

impl SizeMark {
    /// The PTY has just changed size: everything printed so far was drawn at
    /// the size it had.
    pub(super) fn note_resize(&self) {
        self.changed_at
            .store(self.written.load(Ordering::Acquire), Ordering::Release);
    }

    /// No byte printed so far was drawn at a size other than the current one.
    pub(super) fn all_drawn_at_current_size(&self) -> bool {
        self.changed_at.load(Ordering::Acquire) == 0
    }
}

pub(super) struct Ring {
    mark: Arc<SizeMark>,
    bytes: VecDeque<u8>,
    /// Capacity when the pane is focused/attached.
    focused_capacity: usize,
    /// Active capacity (shrinks to `BACKGROUND_RING_BYTES` when detached/hidden).
    capacity: usize,
    /// Every byte ever appended, kept or not.
    written: u64,
    /// True once any byte has ever been dropped due to capacity or shrinking.
    dropped_any: bool,
    /// `written` when the session's view last went away, while it is away.
    detached_at: Option<u64>,
    /// Where every appended chunk is also copied, when something armed one.
    tap: Option<Arc<dyn Tap>>,
}

/// What a view that takes a session over is shown first.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Replay {
    /// The newest bytes, oldest first.
    pub bytes: Vec<u8>,
    /// Bytes printed while no view held the session that are no longer kept.
    pub lost_while_detached: u64,
    /// `bytes` is everything the session has printed since it started: the
    /// ring never dropped a byte, so a screen rebuilt from it is the screen
    /// the program drew.
    pub complete: bool,
}

impl Default for Ring {
    fn default() -> Self {
        Self::with_capacity(RING_BYTES)
    }
}

impl Ring {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            mark: Arc::default(),
            bytes: VecDeque::with_capacity(capacity.min(64 * 1024)),
            focused_capacity: capacity,
            capacity,
            written: 0,
            dropped_any: false,
            detached_at: None,
            tap: None,
        }
    }

    /// An empty ring for `session`, copying to whatever tap was armed for it.
    pub(super) fn for_session(taps: &Taps, session: &str) -> Self {
        Self {
            tap: taps.claim(session),
            ..Self::default()
        }
    }

    /// Adjusts the active ring capacity. When shrinking, oldest bytes past
    /// `new_capacity` are drained and `shrink_to_fit` releases unused heap.
    pub(super) fn set_capacity(&mut self, new_capacity: usize) {
        let shrinking = new_capacity < self.capacity;
        self.capacity = new_capacity;
        if self.bytes.len() > new_capacity {
            let overflow = self.bytes.len() - new_capacity;
            self.bytes.drain(..overflow);
            self.dropped_any = true;
        }
        if shrinking {
            self.bytes.shrink_to_fit();
        }
    }

    /// Applies a [`BufferTier`] from the centralized memory governor.
    pub(super) fn set_tier(&mut self, tier: super::memory_governor::BufferTier) {
        let target = match tier {
            super::memory_governor::BufferTier::Focused => self.focused_capacity,
            super::memory_governor::BufferTier::Background => {
                self.focused_capacity.min(BACKGROUND_RING_BYTES)
            }
        };
        self.set_capacity(target);
    }

    /// Keeps `data`, dropping the oldest bytes past the capacity.
    pub(super) fn push(&mut self, data: &[u8]) {
        if let Some(tap) = &self.tap {
            tap.chunk(data);
        }
        self.written = self.written.saturating_add(data.len() as u64);
        self.mark.written.store(self.written, Ordering::Release);
        let kept_tail = &data[data.len().saturating_sub(self.capacity)..];
        if kept_tail.len() < data.len() {
            self.dropped_any = true;
        }
        let overflow = (self.bytes.len() + kept_tail.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            self.bytes.drain(..overflow);
            self.dropped_any = true;
        }
        self.bytes.extend(kept_tail);
    }

    /// Where the PTY's size changes are recorded against this ring's output.
    pub(super) fn size_mark(&self) -> Arc<SizeMark> {
        self.mark.clone()
    }

    /// The session's view went away. A second call while it is still away
    /// changes nothing: the first is when output began to go unseen.
    /// Shrinks the ring to the background tier (64 KiB) to release heap.
    pub(super) fn detached(&mut self) {
        self.detached_at.get_or_insert(self.written);
        self.set_tier(super::memory_governor::BufferTier::Background);
    }

    /// A view takes the session over: what it is shown first.
    /// Restores the focused tier capacity (512 KiB).
    pub(super) fn attached(&mut self) -> Replay {
        let produced = self
            .detached_at
            .take()
            .map_or(0, |at| self.written.saturating_sub(at));
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        let lost_while_detached = produced.saturating_sub(bytes.len() as u64);
        let complete = !self.dropped_any;
        self.set_tier(super::memory_governor::BufferTier::Focused);
        Replay {
            bytes,
            lost_while_detached,
            complete,
        }
    }

    /// Active ring capacity in bytes (for tests).
    #[cfg(test)]
    pub(super) fn capacity_limit(&self) -> usize {
        self.capacity
    }

    /// Every byte ever appended, kept or not.
    #[cfg(test)]
    pub(super) fn written(&self) -> u64 {
        self.written
    }
}

/// What a view is told when output printed while it was away is gone.
pub(super) fn lost_notice(lost: u64) -> String {
    format!(
        "Output while detached was not kept: {} of it came before the last {} KiB shown here.",
        human_bytes(lost),
        RING_BYTES / 1024
    )
}

fn human_bytes(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0)),
        b if b >= 1024 => format!("{} KiB", b / 1024),
        b => format!("{b} bytes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_bytes_in_order() {
        let mut ring = Ring::with_capacity(8);
        ring.push(b"abc");
        ring.push(b"defgh");
        ring.push(b"ij");
        assert_eq!(ring.attached().bytes, b"cdefghij");
        assert_eq!(ring.written(), 10);
    }

    /// A replay is complete only while the ring has dropped nothing: exactly
    /// full is still whole, one byte past it is not, and it stays not.
    #[test]
    fn a_replay_is_complete_until_the_ring_first_drops_a_byte() {
        let mut ring = Ring::with_capacity(8);
        assert!(ring.attached().complete, "nothing printed is whole");
        ring.push(b"abcdefgh");
        assert!(ring.attached().complete, "exactly full drops nothing");
        ring.push(b"i");
        assert!(!ring.attached().complete);
        ring.push(b"j");
        assert!(!ring.attached().complete, "never whole again");
    }

    #[test]
    fn a_chunk_larger_than_the_ring_keeps_its_own_tail() {
        let mut ring = Ring::with_capacity(4);
        ring.push(b"xy");
        ring.push(b"0123456789");
        assert_eq!(ring.attached().bytes, b"6789");
    }

    #[test]
    fn only_output_printed_while_away_and_since_dropped_counts_as_lost() {
        let mut ring = Ring::with_capacity(8);
        ring.push(b"seen-by-view");
        // Never detached: nothing was lost, however much scrolled out.
        assert_eq!(ring.attached().lost_while_detached, 0);

        ring.detached();
        ring.push(b"12345");
        let replay = ring.attached();
        assert_eq!(replay.lost_while_detached, 0, "all five bytes are kept");
        assert_eq!(replay.bytes, b"iew12345");

        ring.detached();
        ring.push(b"abcdefghijkl");
        ring.detached(); // A second detach does not move the mark.
        let replay = ring.attached();
        assert_eq!(replay.bytes, b"efghijkl");
        assert_eq!(replay.lost_while_detached, 4);
        // Taken over once; the next attach starts a fresh count.
        assert_eq!(ring.attached().lost_while_detached, 0);
    }

    struct Copy(Mutex<Vec<u8>>);
    impl Tap for Copy {
        fn chunk(&self, data: &[u8]) {
            self.0.lock().unwrap().extend_from_slice(data);
        }
    }

    #[test]
    fn an_armed_tap_sees_every_byte_the_ring_drops_and_only_its_own_session_claims_it() {
        let taps = Taps::default();
        let copy = Arc::new(Copy(Mutex::default()));
        taps.arm("term-1-a", copy.clone());
        let mut other = Ring::for_session(&taps, "term-1-b");
        other.push(b"not copied");
        assert!(copy.0.lock().unwrap().is_empty());
        let mut ring = Ring::for_session(&taps, "term-1-a");
        // Past the capacity, and a chunk larger than the whole ring: the
        // ring keeps only the newest, the tap keeps everything.
        let big = vec![b'z'; RING_BYTES + 10];
        ring.push(b"first;");
        ring.push(&big);
        ring.push(b";last");
        let copied = copy.0.lock().unwrap().clone();
        assert_eq!(copied.len(), 6 + big.len() + 5);
        assert!(copied.starts_with(b"first;") && copied.ends_with(b";last"));
        assert_eq!(ring.attached().bytes.len(), RING_BYTES);
        // Claimed once: a second ring under the same name copies nothing.
        let mut again = Ring::for_session(&taps, "term-1-a");
        again.push(b"more");
        assert_eq!(copy.0.lock().unwrap().len(), copied.len());
    }

    #[test]
    fn a_disarmed_tap_is_never_claimed() {
        let taps = Taps::default();
        let copy = Arc::new(Copy(Mutex::default()));
        taps.arm("term-1-a", copy.clone());
        taps.disarm("term-1-a");
        Ring::for_session(&taps, "term-1-a").push(b"x");
        assert!(copy.0.lock().unwrap().is_empty());
    }

    #[test]
    fn the_ring_is_one_output_window() {
        assert_eq!(RING_BYTES, OUTPUT_WINDOW);
        assert!(lost_notice(3 * 1024 * 1024).contains("3.0 MiB"));
        assert!(lost_notice(2048).contains("2 KiB"));
    }

    #[test]
    fn detached_and_background_tiers_shrink_ring_to_64k_and_restore_on_attach() {
        let mut ring = Ring::default();
        assert_eq!(ring.capacity_limit(), RING_BYTES);
        // Fill 256 KiB while focused.
        let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        ring.push(&payload);
        assert_eq!(ring.bytes.len(), 256 * 1024);

        // Detaching shrinks to 64 KiB and calls shrink_to_fit.
        ring.detached();
        assert_eq!(ring.capacity_limit(), BACKGROUND_RING_BYTES);
        assert_eq!(ring.bytes.len(), BACKGROUND_RING_BYTES);
        assert!(
            ring.bytes.capacity() <= BACKGROUND_RING_BYTES + 4096,
            "shrink_to_fit should release excess buffer allocation, cap={}",
            ring.bytes.capacity()
        );
        // Keeps the newest 64 KiB tail.
        let kept: Vec<u8> = ring.bytes.iter().copied().collect();
        assert_eq!(kept, payload[payload.len() - BACKGROUND_RING_BYTES..]);

        // Writing 100 KiB while detached retains 64 KiB and reports 36 KiB lost.
        let detached_chunk = vec![b'd'; 100 * 1024];
        ring.push(&detached_chunk);
        let replay = ring.attached();
        assert_eq!(replay.bytes.len(), BACKGROUND_RING_BYTES);
        assert_eq!(replay.lost_while_detached, (36 * 1024) as u64);
        assert!(!replay.complete);
        // Re-attaching restores the 512 KiB focused capacity.
        assert_eq!(ring.capacity_limit(), RING_BYTES);
    }
}
