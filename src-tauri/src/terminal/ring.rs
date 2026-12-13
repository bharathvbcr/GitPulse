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

/// Bytes a ring keeps.
pub const RING_BYTES: usize = OUTPUT_WINDOW;

/// Target `VecDeque` capacity an attached, quiet session compacts back toward.
pub(super) const RING_IDLE_TARGET_BYTES: usize = 64 * 1024;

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
    pub(super) fn arm(&self, session: &str, tap: Arc<dyn Tap>) {
        self.armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.to_owned(), tap);
    }

    /// A spawn that failed before its ring was made leaves nothing armed.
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

    /// No PTY resize happened after `offset`: every byte from `offset` onward
    /// was drawn at the current size.
    pub(super) fn no_resize_since(&self, offset: u64) -> bool {
        self.changed_at.load(Ordering::Acquire) <= offset
    }

    /// Monotonic total bytes pushed to the ring so far, readable without the
    /// ring's lock.
    #[cfg(unix)]
    pub(super) fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }
}

pub(super) struct Ring {
    mark: Arc<SizeMark>,
    bytes: VecDeque<u8>,
    capacity: usize,
    /// Every byte ever appended, kept or not.
    written: u64,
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
    /// `bytes` is everything the session has printed since it started (or since
    /// the caller's `since_offset` when `delta` is true): no byte was dropped
    /// in the gap, so a screen rebuilt from it is the screen the program drew.
    pub complete: bool,
    /// The ring's monotonic total-bytes counter (`Ring::written`) at the end
    /// of this replay.
    pub written: u64,
    /// True when the caller supplied a `since_offset` that fell within the
    /// bytes currently retained in the ring, so `bytes` contains only the
    /// unseen tail after `since_offset`.
    pub delta: bool,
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
            bytes: VecDeque::with_capacity(capacity.min(RING_IDLE_TARGET_BYTES)),
            capacity,
            written: 0,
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

    /// Keeps `data`, dropping the oldest bytes past the capacity.
    pub(super) fn push(&mut self, data: &[u8]) {
        if let Some(tap) = &self.tap {
            tap.chunk(data);
        }
        self.written = self.written.saturating_add(data.len() as u64);
        self.mark.written.store(self.written, Ordering::Release);
        let data = &data[data.len().saturating_sub(self.capacity)..];
        let overflow = (self.bytes.len() + data.len()).saturating_sub(self.capacity);
        self.bytes.drain(..overflow);
        self.bytes.extend(data);
    }

    /// Where the PTY's size changes are recorded against this ring's output.
    pub(super) fn size_mark(&self) -> Arc<SizeMark> {
        self.mark.clone()
    }

    /// The session's view went away. A second call while it is still away
    /// changes nothing: the first is when output began to go unseen.
    pub(super) fn detached(&mut self) {
        self.detached_at.get_or_insert(self.written);
    }

    /// A view takes the session over: what it is shown first. Views attach
    /// through [`Self::attached_since`]; the ring tests pin this form.
    #[cfg(test)]
    pub(super) fn attached(&mut self) -> Replay {
        self.attached_since(None)
    }

    /// A view takes the session over, optionally resuming from a persisted
    /// snapshot taken at `since_offset`. When `since_offset` falls within the
    /// bytes currently retained in the ring (`[ring_start, self.written]`),
    /// only the unseen tail after `since_offset` is returned (`delta: true`).
    /// When `since_offset` fell behind the ring (`since_offset < ring_start`),
    /// the full ring tail is returned with `delta: false` and the gap reported
    /// in `lost_while_detached`.
    pub(super) fn attached_since(&mut self, since_offset: Option<u64>) -> Replay {
        let produced = self
            .detached_at
            .take()
            .map_or(0, |at| self.written.saturating_sub(at));
        let ring_len = self.bytes.len() as u64;
        let ring_start = self.written.saturating_sub(ring_len);
        let detached_lost = produced.saturating_sub(ring_len);

        if let Some(offset) = since_offset {
            if offset >= ring_start && offset <= self.written {
                let skip = (offset - ring_start) as usize;
                return Replay {
                    bytes: self.bytes.iter().skip(skip).copied().collect(),
                    lost_while_detached: 0,
                    complete: true,
                    written: self.written,
                    delta: true,
                };
            }
            if offset < ring_start {
                let gap = ring_start - offset;
                return Replay {
                    bytes: self.bytes.iter().copied().collect(),
                    lost_while_detached: detached_lost.max(gap),
                    complete: false,
                    written: self.written,
                    delta: false,
                };
            }
            // `offset > self.written`: stale/invalid offset (e.g. reused id);
            // fall through to full ring replay.
        }

        Replay {
            bytes: self.bytes.iter().copied().collect(),
            lost_while_detached: detached_lost,
            complete: self.written == ring_len,
            written: self.written,
            delta: false,
        }
    }

    /// Compacts `VecDeque` capacity back toward [`RING_IDLE_TARGET_BYTES`] when
    /// an attached session stays quiet, keeping the newest bytes for replay.
    /// Does nothing while detached so unseen output is never discarded.
    // Called from the Unix reader thread only.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) fn shrink_if_idle(&mut self) -> bool {
        if self.detached_at.is_some() {
            return false;
        }
        let target = self.capacity.min(RING_IDLE_TARGET_BYTES);
        if self.bytes.capacity() <= target {
            return false;
        }
        let drop_oldest = self.bytes.len().saturating_sub(target);
        if drop_oldest > 0 {
            self.bytes.drain(..drop_oldest);
        }
        self.bytes.shrink_to(target);
        true
    }

    /// Read-only copy of the ring's buffered bytes without mutating attach state
    /// (used for lazy in-process screen hydration on non-Unix targets).
    #[cfg_attr(unix, allow(dead_code))]
    pub(super) fn snapshot_bytes(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }

    /// Current allocated capacity of the underlying buffer (for tests).
    #[cfg(test)]
    pub(super) fn allocated_capacity(&self) -> usize {
        self.bytes.capacity()
    }

    /// Every byte ever appended, kept or not.
    #[cfg_attr(not(test), allow(dead_code))]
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
    fn idle_shrink_compacts_attached_ring_and_preserves_replay_correctness() {
        let mut ring = Ring::with_capacity(RING_BYTES);
        // Fill past the 64 KiB idle target to force VecDeque capacity growth.
        let burst: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        ring.push(&burst);
        let peak_cap = ring.allocated_capacity();
        assert!(
            peak_cap >= 256 * 1024,
            "expected ring capacity to grow for 256 KiB burst, got {peak_cap}"
        );

        // While detached, idle shrink must not discard unseen output.
        ring.detached();
        assert!(!ring.shrink_if_idle());
        assert_eq!(ring.allocated_capacity(), peak_cap);

        // Once attached and quiet, idle shrink compacts back toward 64 KiB
        // while keeping the newest tail bytes in order.
        let _ = ring.attached();
        assert!(ring.shrink_if_idle());
        assert!(
            ring.allocated_capacity() <= RING_IDLE_TARGET_BYTES * 2,
            "expected ring capacity to compact toward 64 KiB, got {}",
            ring.allocated_capacity()
        );
        // A second shrink when already compacted is a no-op (or already at target).
        let replay = ring.attached();
        assert_eq!(replay.bytes.len(), RING_IDLE_TARGET_BYTES);
        assert_eq!(replay.bytes, &burst[burst.len() - RING_IDLE_TARGET_BYTES..]);
        assert!(
            !replay.complete,
            "dropped oldest bytes during idle compaction"
        );
        assert_eq!(replay.lost_while_detached, 0);
    }

    #[test]
    fn attached_since_replays_only_unseen_delta_when_offset_is_inside_ring() {
        let mut ring = Ring::with_capacity(8);
        ring.push(b"0123456789"); // written = 10, ring holds "23456789" [2..10)
        ring.detached();
        ring.push(b"ab"); // written = 12, ring holds "456789ab" [4..12)

        // Exact end offset: 0 delta bytes, complete, no loss.
        let at_end = ring.attached_since(Some(12));
        assert_eq!(at_end.bytes, b"");
        assert!(at_end.delta);
        assert!(at_end.complete);
        assert_eq!(at_end.lost_while_detached, 0);
        assert_eq!(at_end.written, 12);

        // Offset inside ring (10): replays only "ab".
        let mid = ring.attached_since(Some(10));
        assert_eq!(mid.bytes, b"ab");
        assert!(mid.delta);
        assert!(mid.complete);
        assert_eq!(mid.lost_while_detached, 0);
        assert_eq!(mid.written, 12);

        // Offset at exact ring_start (4): replays full ring as valid delta.
        let at_start = ring.attached_since(Some(4));
        assert_eq!(at_start.bytes, b"456789ab");
        assert!(at_start.delta);
        assert!(at_start.complete);
        assert_eq!(at_start.lost_while_detached, 0);
    }

    #[test]
    fn attached_since_detects_gap_and_falls_back_to_full_ring_when_offset_evicted() {
        let mut ring = Ring::with_capacity(8);
        ring.push(b"0123456789"); // written = 10
        ring.detached();
        ring.push(b"abcdefghij"); // written = 20, ring holds "cdefghij" [12..20)

        // Snapshot was at offset 10, which is < ring_start (12): gap of 2 bytes.
        let replay = ring.attached_since(Some(10));
        assert_eq!(replay.bytes, b"cdefghij");
        assert!(!replay.delta);
        assert!(!replay.complete);
        assert_eq!(replay.lost_while_detached, 2);
        assert_eq!(replay.written, 20);
    }

    #[test]
    fn attached_since_ignores_future_offset_and_falls_back_to_full_ring() {
        let mut ring = Ring::with_capacity(8);
        ring.push(b"hello");
        let replay = ring.attached_since(Some(999));
        assert_eq!(replay.bytes, b"hello");
        assert!(!replay.delta);
        assert!(replay.complete);
        assert_eq!(replay.lost_while_detached, 0);
        assert_eq!(replay.written, 5);
    }

    #[test]
    fn size_mark_tracks_resizes_relative_to_offset() {
        let mut ring = Ring::with_capacity(16);
        let mark = ring.size_mark();
        ring.push(b"hello"); // written = 5
        mark.note_resize(); // changed_at = 5
        ring.push(b"world"); // written = 10
        assert!(!mark.all_drawn_at_current_size());
        assert!(mark.no_resize_since(5));
        assert!(mark.no_resize_since(10));
        assert!(!mark.no_resize_since(4));
    }
}
