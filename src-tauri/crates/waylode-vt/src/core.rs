// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `VtCore`: the engine, its parser and the counters the attach cut needs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

use crate::wrapper::{Guard, Shadow};

/// Fewest columns the engine is ever given. One column made `Term::resize`
/// allocate without bound under fuzzing (bake-off REPORT, fuzz section).
pub const MIN_COLUMNS: usize = 2;
/// Fewest rows the engine is ever given.
pub const MIN_ROWS: usize = 1;
/// Maximum number of OSC 52 clipboard-write payloads retained in [`Listener`].
/// When full, the oldest entry is evicted so callers that never drain the queue
/// cannot accumulate unbounded memory.
pub const MAX_CLIPBOARD_QUEUE_LEN: usize = 16;
/// Maximum decoded UTF-8 byte length accepted for a single OSC 52 clipboard write (1 MiB).
pub const MAX_CLIPBOARD_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Which of the wrapper's corrections are active. All on by default; the
/// differential test turns them off to compare against the raw engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    /// Keep the continuation flag of a soft-wrapped row when its last cell is overwritten.
    pub keep_wrap_flag: bool,
    /// `ESC[2J` on the primary screen clears in place instead of pushing rows into scrollback.
    pub ed2_in_place: bool,
    /// SGR 21 selects double underline (ECMA-48, xterm) instead of cancelling bold.
    pub sgr21_double_underline: bool,
    /// `ESC[1J` with the cursor on row 1 also clears row 0 (the engine's off-by-one skips it).
    pub ed1_first_row: bool,
    /// LF, VT, FF, IND, NEL, RI, IL, DL, ICH, DCH and ECH end a pending wrap, as in xterm and
    /// xterm.js.
    pub end_pending_wrap: bool,
    /// DCH never deletes more cells than lie at or right of the cursor.
    pub dch_clamp_count: bool,
    /// DEC Private Mode 2027 Unicode 15+ grapheme clustering and DECRQM/DECRPM support.
    pub grapheme_clustering: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            keep_wrap_flag: true,
            ed2_in_place: true,
            sgr21_double_underline: true,
            ed1_first_row: true,
            end_pending_wrap: true,
            dch_clamp_count: true,
            grapheme_clustering: true,
        }
    }
}

impl Switches {
    /// Every correction off: the wrapper then behaves as the raw engine.
    pub fn none() -> Self {
        Self {
            keep_wrap_flag: false,
            ed2_in_place: false,
            sgr21_double_underline: false,
            ed1_first_row: false,
            end_pending_wrap: false,
            dch_clamp_count: false,
            grapheme_clustering: false,
        }
    }
}

#[derive(Default)]
struct ListenerState {
    title: Mutex<Option<String>>,
    clipboard_writes: Mutex<VecDeque<String>>,
    dropped: AtomicU64,
}

/// Records the window title and drops everything that would write to, or ask
/// something of, the PTY (DESIGN 4b, replies rule for M2-M4: the attached
/// xterm.js is the one answerer).
#[derive(Clone, Default)]
pub struct Listener {
    state: Arc<ListenerState>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Listener {
    /// The last title set, or `None` after a title reset.
    pub fn title(&self) -> Option<String> {
        lock(&self.state.title).clone()
    }

    /// How many reply-producing events (PtyWrite, colour/size/clipboard requests) were dropped.
    pub fn dropped_requests(&self) -> u64 {
        self.state.dropped.load(Ordering::Relaxed)
    }

    /// Drains all captured OSC 52 clipboard-write payloads in FIFO order.
    pub fn drain_clipboard_writes(&self) -> Vec<String> {
        let mut queue = lock(&self.state.clipboard_writes);
        queue.drain(..).collect()
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => *lock(&self.state.title) = Some(title),
            Event::ResetTitle => *lock(&self.state.title) = None,
            Event::ClipboardStore(_, text) => {
                if !text.is_empty()
                    && text.len() <= MAX_CLIPBOARD_PAYLOAD_BYTES
                    && !text.contains('\0')
                {
                    let mut queue = lock(&self.state.clipboard_writes);
                    while queue.len() >= MAX_CLIPBOARD_QUEUE_LEN {
                        queue.pop_front();
                    }
                    queue.push_back(text);
                }
            }
            Event::PtyWrite(_)
            | Event::ColorRequest(..)
            | Event::TextAreaSizeRequest(..)
            | Event::ClipboardLoad(..) => {
                self.state.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Event::MouseCursorDirty
            | Event::CursorBlinkingChange
            | Event::Wakeup
            | Event::Bell
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}

struct Size {
    rows: usize,
    cols: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// An engine instance: grid, parser and byte counters.
pub struct VtCore {
    term: Term<Listener>,
    processor: Processor<StdSyncHandler>,
    listener: Listener,
    switches: Switches,
    shadow: Shadow,
    fed: u64,
}

impl VtCore {
    /// A core with every wrapper correction on.
    pub fn new(rows: usize, cols: usize, scrollback: usize) -> Self {
        Self::with_switches(rows, cols, scrollback, Switches::default())
    }

    /// A core with an explicit set of corrections. Rows and columns are clamped
    /// to [`MIN_ROWS`] and [`MIN_COLUMNS`].
    pub fn with_switches(rows: usize, cols: usize, scrollback: usize, switches: Switches) -> Self {
        let listener = Listener::default();
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        let size = Size {
            rows: rows.max(MIN_ROWS),
            cols: cols.max(MIN_COLUMNS),
        };
        Self {
            term: Term::new(config, &size, listener.clone()),
            processor: Processor::new(),
            listener,
            switches,
            shadow: Shadow::with_mode_2027(size.rows, switches.grapheme_clustering),
            fed: 0,
        }
    }

    /// Parse `bytes`. Bytes inside an open synchronized update are held until
    /// its ESU or `stop_sync`, so they count in [`fed`](Self::fed) but not in
    /// [`applied`](Self::applied).
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut guard = Guard::new(
            &mut self.term,
            self.switches,
            &mut self.shadow,
            &self.listener,
        );
        self.processor.advance(&mut guard, bytes);
        self.fed += bytes.len() as u64;
    }

    /// Resize, clamped to at least [`MIN_ROWS`] x [`MIN_COLUMNS`].
    pub fn resize(&mut self, rows: usize, cols: usize) {
        let size = Size {
            rows: rows.max(MIN_ROWS),
            cols: cols.max(MIN_COLUMNS),
        };
        let unchanged = size.rows == self.term.screen_lines() && size.cols == self.term.columns();
        self.term.resize(size);
        if !unchanged {
            // The engine puts the scrolling region back to the whole screen on a real resize
            // and reflows lines, invalidating prior line coordinates.
            self.shadow.reset(self.term.screen_lines());
            self.shadow.bump_history_reset_epoch();
        }
    }

    /// Bytes handed to [`feed`](Self::feed) so far.
    pub fn fed(&self) -> u64 {
        self.fed
    }

    /// Bytes consumed by the parser: `fed` minus the held synchronized-update bytes.
    ///
    /// A trailing partial escape or UTF-8 sequence counts as applied (the parser has taken
    /// it and keeps it internally); whether the parser is in its ground state at this offset
    /// is a separate question, answered by the attach-cut probe in M4. The opening BSU is
    /// consumed and counts as applied; a BSU that follows an ESU in the same chunk is
    /// held, so `applied` then sits before it.
    pub fn applied(&self) -> u64 {
        self.fed - self.processor.sync_bytes_count() as u64
    }

    /// When the open synchronized update must be closed, if one is open.
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.processor.sync_timeout().sync_timeout()
    }

    /// Apply the held synchronized-update bytes now and close the update.
    /// Does nothing when none is open.
    pub fn stop_sync(&mut self) {
        if self.sync_deadline().is_none() {
            return;
        }
        let mut guard = Guard::new(
            &mut self.term,
            self.switches,
            &mut self.shadow,
            &self.listener,
        );
        self.processor.stop_sync(&mut guard);
    }

    /// Close the open synchronized update if its deadline is at or before `now`.
    /// Returns whether it did. The caller's timer supplies `now`.
    pub fn expire_sync(&mut self, now: Instant) -> bool {
        match self.sync_deadline() {
            Some(deadline) if deadline <= now => {
                self.stop_sync();
                true
            }
            _ => false,
        }
    }

    /// Monotonic count of rows pushed into primary-screen scrollback across
    /// wraps, linefeeds, `scroll_up`, and top-row `delete_lines`.
    ///
    /// Continues increasing even after `term().history_size()` reaches the
    /// configured scrollback cap so callers can compute exact scroll deltas
    /// and stable absolute line indices in O(1).
    pub fn total_scrolled_lines(&self) -> u64 {
        self.shadow.total_scrolled_lines()
    }

    /// Monotonic epoch incremented whenever scrollback is cleared or reflowed
    /// (`ED 3` / `ClearMode::Saved`, `RIS` / `reset_state`, or a dimension-changing `resize`).
    pub fn history_reset_epoch(&self) -> u64 {
        self.shadow.history_reset_epoch()
    }

    /// The engine, for readers.
    pub fn term(&self) -> &Term<Listener> {
        &self.term
    }

    /// History plus screen as logical lines: see [`logical_lines`](crate::logical_lines).
    /// Bytes held inside an open synchronized update are not in the grid yet and so not here.
    pub fn logical_lines(&self) -> Vec<String> {
        crate::extract::logical_lines(&self.term)
    }

    /// The last window title, or `None` before one is set or after a reset.
    pub fn title(&self) -> Option<String> {
        self.listener.title()
    }

    /// Reply-producing requests dropped so far.
    pub fn dropped_requests(&self) -> u64 {
        self.listener.dropped_requests()
    }

    /// Drains all captured OSC 52 clipboard-write payloads in FIFO order.
    ///
    /// Existing headless callers that never drain this queue remain bounded by
    /// [`MAX_CLIPBOARD_QUEUE_LEN`].
    pub fn drain_clipboard_writes(&self) -> Vec<String> {
        self.listener.drain_clipboard_writes()
    }

    /// The active switches.
    pub fn switches(&self) -> Switches {
        self.switches
    }

    /// Whether DEC Private Mode 2027 (Unicode grapheme clustering) is currently active.
    pub fn grapheme_clustering(&self) -> bool {
        self.switches.grapheme_clustering && self.shadow.mode_2027()
    }

    /// Formats the `DECRPM` reply for DEC Private Mode 2027 (`?2027`).
    pub fn decrpm_mode_2027(&self) -> &'static str {
        if !self.switches.grapheme_clustering {
            "\x1b[?2027;0$y"
        } else if self.shadow.mode_2027() {
            "\x1b[?2027;1$y"
        } else {
            "\x1b[?2027;2$y"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<VtCore>();
    }

    #[test]
    fn total_scrolled_lines_tracks_primary_scrolls_past_scrollback_cap() {
        let mut core = VtCore::new(4, 10, 5);
        assert_eq!(core.total_scrolled_lines(), 0);
        assert_eq!(core.history_reset_epoch(), 0);

        // 3 linefeeds move cursor from row 0 to row 3 without scrolling.
        core.feed(b"a\r\nb\r\nc\r\nd");
        assert_eq!(core.total_scrolled_lines(), 0);
        assert_eq!(core.term().history_size(), 0);

        // 10 more linefeeds push 10 rows; history_size caps at 5, counter keeps advancing.
        for i in 0..10 {
            core.feed(format!("\r\nline-{i}").as_bytes());
        }
        assert_eq!(core.term().history_size(), 5);
        assert_eq!(core.total_scrolled_lines(), 10);

        // Soft-wrap on the last row scrolls 1 more line into primary scrollback.
        core.feed(b"\r\n0123456789X");
        assert_eq!(core.total_scrolled_lines(), 12);

        // CSI 2 S (scroll_up 2) scrolls 2 more lines.
        core.feed(b"\x1b[2S");
        assert_eq!(core.total_scrolled_lines(), 14);

        // CSI 99 S clamps to region height (4).
        core.feed(b"\x1b[99S");
        assert_eq!(core.total_scrolled_lines(), 18);

        // Sub-region starting at row 2 (1-based CSI 2;4r) does NOT push into scrollback.
        core.feed(b"\x1b[2;4r\x1b[4;1H\n\n\x1b[2S");
        assert_eq!(core.total_scrolled_lines(), 18);

        // Reset region to top-anchored sub-region (CSI 1;3r): scrolls push into scrollback.
        core.feed(b"\x1b[1;3r\x1b[3;1H\n\x1b[2S");
        assert_eq!(core.total_scrolled_lines(), 21);

        // Alternate screen scrolls never increment primary scrollback counter.
        core.feed(b"\x1b[?1049h\x1b[4;1H\n\n\x1b[2S\x1b[?1049l");
        assert_eq!(core.total_scrolled_lines(), 21);
    }

    #[test]
    fn history_reset_epoch_increments_on_ed3_ris_and_real_resize() {
        let mut core = VtCore::new(4, 10, 10);
        for i in 0..8 {
            core.feed(format!("r{i}\r\n").as_bytes());
        }
        assert_eq!(core.history_reset_epoch(), 0);
        let scrolled_before = core.total_scrolled_lines();
        assert!(scrolled_before > 0);

        // No-op resize does not bump epoch.
        core.resize(4, 10);
        assert_eq!(core.history_reset_epoch(), 0);

        // Real resize bumps epoch.
        core.resize(5, 12);
        assert_eq!(core.history_reset_epoch(), 1);

        // ED 3 (ClearMode::Saved) bumps epoch without decreasing total_scrolled_lines.
        core.feed(b"\x1b[3J");
        assert_eq!(core.history_reset_epoch(), 2);
        assert_eq!(core.term().history_size(), 0);
        assert_eq!(core.total_scrolled_lines(), scrolled_before);

        // RIS (reset_state) bumps epoch without decreasing total_scrolled_lines.
        core.feed(b"\x1bc");
        assert_eq!(core.history_reset_epoch(), 3);
        assert_eq!(core.total_scrolled_lines(), scrolled_before);
    }
}
