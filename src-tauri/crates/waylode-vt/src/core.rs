//! `VtCore`: the engine, its parser and the counters the attach cut needs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Direction, Point, Side};
use alacritty_terminal::selection::Selection;
use alacritty_terminal::term::search::{Match, RegexSearch};
use alacritty_terminal::term::{Config, RenderableContent, Term, TermDamage};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

use crate::wrapper::{Guard, Shadow};

/// Fewest columns the engine is ever given. One column made `Term::resize`
/// allocate without bound under fuzzing (bake-off REPORT, fuzz section).
pub const MIN_COLUMNS: usize = 2;
/// Fewest rows the engine is ever given.
pub const MIN_ROWS: usize = 1;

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
        }
    }
}

#[derive(Default)]
struct ListenerState {
    title: Mutex<Option<String>>,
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
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => *lock(&self.state.title) = Some(title),
            Event::ResetTitle => *lock(&self.state.title) = None,
            Event::PtyWrite(_)
            | Event::ColorRequest(..)
            | Event::TextAreaSizeRequest(..)
            | Event::ClipboardLoad(..) => {
                self.state.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Event::MouseCursorDirty
            | Event::ClipboardStore(..)
            | Event::CursorBlinkingChange
            | Event::Wakeup
            | Event::Bell
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}

/// Buffers every [`Event`] emitted by the engine so interactive callers can
/// drain and answer PTY queries, clipboard requests, bell, and title updates
/// on their own schedule instead of dropping them as [`Listener`] does.
#[derive(Clone, Default, Debug)]
pub struct EventQueue {
    events: Arc<Mutex<Vec<Event>>>,
}

impl EventQueue {
    /// Creates an empty event queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Drains all buffered events in arrival order.
    pub fn drain_events(&self) -> Vec<Event> {
        std::mem::take(&mut *lock(&self.events))
    }
}

impl EventListener for EventQueue {
    fn send_event(&self, event: Event) {
        lock(&self.events).push(event);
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

/// An engine instance: grid, parser, event listener, and byte counters.
///
/// Defaults to [`Listener`] so passive headless callers continue to drop
/// reply-producing events without specifying a type parameter.
pub struct VtCore<L: EventListener = Listener> {
    term: Term<L>,
    processor: Processor<StdSyncHandler>,
    listener: L,
    switches: Switches,
    shadow: Shadow,
    fed: u64,
}

impl VtCore<Listener> {
    /// A core with every wrapper correction on.
    pub fn new(rows: usize, cols: usize, scrollback: usize) -> Self {
        Self::with_switches(rows, cols, scrollback, Switches::default())
    }

    /// A core with an explicit set of corrections. Rows and columns are clamped
    /// to [`MIN_ROWS`] and [`MIN_COLUMNS`].
    pub fn with_switches(rows: usize, cols: usize, scrollback: usize, switches: Switches) -> Self {
        Self::with_listener(rows, cols, scrollback, switches, Listener::default())
    }

    /// The last window title, or `None` before one is set or after a reset.
    pub fn title(&self) -> Option<String> {
        self.listener.title()
    }

    /// Reply-producing requests dropped so far.
    pub fn dropped_requests(&self) -> u64 {
        self.listener.dropped_requests()
    }
}

impl<L: EventListener> VtCore<L> {
    /// A core with a custom [`EventListener`], scrollback depth, and wrapper
    /// corrections. Rows and columns are clamped to [`MIN_ROWS`] and [`MIN_COLUMNS`].
    pub fn with_listener(
        rows: usize,
        cols: usize,
        scrollback: usize,
        switches: Switches,
        listener: L,
    ) -> Self
    where
        L: Clone,
    {
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        Self::with_config_and_listener(rows, cols, config, switches, listener)
    }

    /// A core with an explicit engine [`Config`] (for options such as `osc52`
    /// and `kitty_keyboard`), custom [`EventListener`], and wrapper corrections.
    /// Rows and columns are clamped to [`MIN_ROWS`] and [`MIN_COLUMNS`].
    pub fn with_config_and_listener(
        rows: usize,
        cols: usize,
        config: Config,
        switches: Switches,
        listener: L,
    ) -> Self
    where
        L: Clone,
    {
        let size = Size {
            rows: rows.max(MIN_ROWS),
            cols: cols.max(MIN_COLUMNS),
        };
        Self {
            term: Term::new(config, &size, listener.clone()),
            processor: Processor::new(),
            listener,
            switches,
            shadow: Shadow::new(size.rows),
            fed: 0,
        }
    }

    /// Parse `bytes`. Bytes inside an open synchronized update are held until
    /// its ESU or `stop_sync`, so they count in [`fed`](Self::fed) but not in
    /// [`applied`](Self::applied).
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut guard = Guard::new(&mut self.term, self.switches, &mut self.shadow);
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
            // The engine puts the scrolling region back to the whole screen on a real resize.
            self.shadow.reset(self.term.screen_lines());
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
        let mut guard = Guard::new(&mut self.term, self.switches, &mut self.shadow);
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

    /// The engine, for readers.
    pub fn term(&self) -> &Term<L> {
        &self.term
    }

    /// The attached event listener, allowing callers to inspect or drain events.
    pub fn listener(&self) -> &L {
        &self.listener
    }

    /// History plus screen as logical lines: see [`logical_lines`](crate::logical_lines).
    /// Bytes held inside an open synchronized update are not in the grid yet and so not here.
    pub fn logical_lines(&self) -> Vec<String> {
        crate::extract::logical_lines(&self.term)
    }

    /// The active switches.
    pub fn switches(&self) -> Switches {
        self.switches
    }

    /// Scroll the viewport through scrollback history.
    pub fn scroll_display(&mut self, scroll: Scroll) {
        self.term.scroll_display(scroll);
    }

    /// Scroll the viewport so `point` is visible.
    pub fn scroll_to_point(&mut self, point: Point) {
        self.term.scroll_to_point(point);
    }

    /// Number of lines the viewport is currently scrolled back into history.
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// Number of lines currently stored in scrollback history.
    pub fn history_size(&self) -> usize {
        self.term.history_size()
    }

    /// Replace or clear the active terminal selection.
    pub fn set_selection(&mut self, selection: Option<Selection>) {
        self.term.selection = selection;
    }

    /// Extend the active selection to `point` and `side`; no-op if no selection is active.
    pub fn update_selection(&mut self, point: Point, side: Side) {
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    /// Clear the active selection.
    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// Extract the currently selected text, if any.
    pub fn selection_to_string(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// Extract the text between `start` and `end` (inclusive).
    pub fn bounds_to_string(&self, start: Point, end: Point) -> String {
        self.term.bounds_to_string(start, end)
    }

    /// Find the next regex match from `origin` in `direction`, wrapping around
    /// the grid unless bounded by `max_lines`.
    pub fn search_next(
        &self,
        regex: &mut RegexSearch,
        origin: Point,
        direction: Direction,
        side: Side,
        max_lines: Option<usize>,
    ) -> Option<Match> {
        self.term
            .search_next(regex, origin, direction, side, max_lines)
    }

    /// Find the next regex match to the left of `start`, bounded by `end`.
    pub fn regex_search_left(
        &self,
        regex: &mut RegexSearch,
        start: Point,
        end: Point,
    ) -> Option<Match> {
        self.term.regex_search_left(regex, start, end)
    }

    /// Find the next regex match to the right of `start`, bounded by `end`.
    pub fn regex_search_right(
        &self,
        regex: &mut RegexSearch,
        start: Point,
        end: Point,
    ) -> Option<Match> {
        self.term.regex_search_right(regex, start, end)
    }

    /// Find the left semantic word boundary starting from `point`.
    pub fn semantic_search_left(&self, point: Point) -> Point {
        self.term.semantic_search_left(point)
    }

    /// Find the right semantic word boundary starting from `point`.
    pub fn semantic_search_right(&self, point: Point) -> Point {
        self.term.semantic_search_right(point)
    }

    /// Snapshot of visible grid cells, cursor, selection, colors, and mode for rendering.
    pub fn renderable_content(&self) -> RenderableContent<'_> {
        self.term.renderable_content()
    }

    /// Collect damage since the last [`reset_damage`](Self::reset_damage).
    ///
    /// Returns [`TermDamage::Full`] whenever an in-place ED 2 intercept cleared
    /// the primary screen outside `Term::clear_screen`.
    #[must_use]
    pub fn damage(&mut self) -> TermDamage<'_> {
        if self.shadow.force_full_damage() {
            // Keep the engine's internal cursor-damage tracking in sync before returning full.
            let _ = self.term.damage();
            return TermDamage::Full;
        }
        self.term.damage()
    }

    /// Clear accumulated damage, including any pending full-damage flag from `ed2_in_place`.
    pub fn reset_damage(&mut self) {
        self.shadow.clear_full_damage();
        self.term.reset_damage();
    }

    /// Update terminal focus state (controls hollow vs filled cursor rendering).
    pub fn set_focused(&mut self, focused: bool) {
        self.term.is_focused = focused;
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
    fn generic_core_is_send_when_listener_is_send() {
        fn assert_send<T: Send>() {}
        fn assert_generic_send<L: EventListener + Send>() {
            assert_send::<VtCore<L>>();
        }
        assert_send::<VtCore<EventQueue>>();
        assert_generic_send::<EventQueue>();
    }
}
