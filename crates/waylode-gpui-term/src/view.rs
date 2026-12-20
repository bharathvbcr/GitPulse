// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GPUI `View` and `Element` for the Stage 1 standalone terminal pane.
//!
//! Wires:
//! - Custom `TerminalGridElement` implementing `gpui::Element` with cell painting,
//!   wide-glyph rendering, selection & find-match highlighting, cursor painting,
//!   and baseline AccessKit accessibility (`a11y_role` / `write_a11y_info`).
//! - Manual `gpui::EntityInputHandler` on `TerminalPaneView` for OS IME composition
//!   (preedit marking, range replacement, commit forwarding to PTY).
//! - Wheel/trackpad scrollback navigation with bottom-pin guard and in-pane Find Bar.

use std::future::Future;
use std::ops::Range;
use std::panic::Location;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::{Duration, Instant};

use gpui::accesskit::{Node as A11yNode, Role as A11yRole};
use gpui::{
    div, fill, hsla, point, px, rgb, size, App, Bounds, Context, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, FontStyle, FontWeight,
    GlobalElementId, Hsla, InspectorElementId, InteractiveElement, IntoElement, KeyDownEvent,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, Rgba, ScrollDelta, ScrollEvent, SharedString, StrikethroughStyle, Style, Styled,
    Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window,
};

use crate::terminal::{
    GridPoint, HighlightKind, RgbColor, SelectionRange, StyledViewportSnapshot, TerminalPaneState,
    DEFAULT_BG, SEARCH_HIGHLIGHT_LIMIT,
};

/// Callback invoked whenever the GPUI view emits bytes to write to the PTY
/// (typed input, committed IME text, or terminal query replies).
pub type PtyWriteCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Callback invoked whenever the terminal viewport grid dimensions change
/// and need to be forwarded to `waylode-ptyd`.
pub type PtyResizeCallback = Arc<dyn Fn(u16, u16) + Send + Sync>;

/// Default debounce window (milliseconds) for forwarding rapid window-drag
/// resize events to `waylode-ptyd`.
pub const PTY_RESIZE_DEBOUNCE_MS: u64 = 50;

/// Converts viewport pixel bounds and cell metrics into `(rows, cols)`.
///
/// Returns `None` when bounds are non-positive, non-finite, or smaller than one cell
/// (preventing spurious 0x0 or 1x1 resizes before initial layout settles).
pub fn bounds_to_grid_size(
    width_px: f32,
    height_px: f32,
    cell_width_px: u32,
    cell_height_px: u32,
) -> Option<(usize, usize)> {
    if !width_px.is_finite()
        || !height_px.is_finite()
        || width_px <= 0.0
        || height_px <= 0.0
        || cell_width_px == 0
        || cell_height_px == 0
    {
        return None;
    }
    let cols = (width_px / cell_width_px as f32).floor() as usize;
    let rows = (height_px / cell_height_px as f32).floor() as usize;
    if rows == 0 || cols == 0 {
        return None;
    }
    Some((rows.min(u16::MAX as usize), cols.min(u16::MAX as usize)))
}

/// Decision returned by [`ResizeController::on_bounds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeDecision {
    /// True when `(rows, cols)` changed and `TerminalPaneState::resize` must run.
    pub resize_grid: bool,
    /// `Some((rows, cols))` when the PTY resize callback should be invoked immediately.
    pub notify_pty: Option<(u16, u16)>,
    /// True when a newer size is buffered inside the debounce window and needs a trailing flush.
    pub schedule_flush: bool,
}

/// Guards `prepaint` against redundant resizes with identical dimensions and
/// applies leading+trailing debouncing so rapid window drags do not flood `waylode-ptyd`.
#[derive(Debug, Clone)]
pub struct ResizeController {
    last_grid_size: Option<(usize, usize)>,
    last_pty_sent: Option<(u16, u16)>,
    last_pty_sent_at: Option<Instant>,
    pending_pty_size: Option<(u16, u16)>,
    debounce: Duration,
}

impl ResizeController {
    pub fn new(initial_rows: usize, initial_cols: usize, debounce: Duration) -> Self {
        let initial_pty = (
            initial_rows.min(u16::MAX as usize) as u16,
            initial_cols.min(u16::MAX as usize) as u16,
        );
        Self {
            last_grid_size: Some((initial_rows, initial_cols)),
            last_pty_sent: Some(initial_pty),
            last_pty_sent_at: None,
            pending_pty_size: None,
            debounce,
        }
    }

    pub fn debounce_duration(&self) -> Duration {
        self.debounce
    }

    /// Evaluates newly measured `(rows, cols)` at timestamp `now`.
    pub fn on_bounds(&mut self, rows: usize, cols: usize, now: Instant) -> ResizeDecision {
        let grid_changed = self.last_grid_size != Some((rows, cols));
        if grid_changed {
            self.last_grid_size = Some((rows, cols));
            let target = (
                rows.min(u16::MAX as usize) as u16,
                cols.min(u16::MAX as usize) as u16,
            );
            self.pending_pty_size = Some(target);
        }

        let Some(target) = self.pending_pty_size else {
            return ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: None,
                schedule_flush: false,
            };
        };

        if self.last_pty_sent == Some(target) {
            self.pending_pty_size = None;
            return ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: None,
                schedule_flush: false,
            };
        }

        let can_send_now = self
            .last_pty_sent_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.debounce);
        if can_send_now {
            self.last_pty_sent = Some(target);
            self.last_pty_sent_at = Some(now);
            self.pending_pty_size = None;
            ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: Some(target),
                schedule_flush: false,
            }
        } else {
            ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: None,
                schedule_flush: true,
            }
        }
    }

    /// Flushes any buffered PTY resize once the debounce interval has elapsed.
    pub fn flush_pending(&mut self, now: Instant) -> Option<(u16, u16)> {
        let target = self.pending_pty_size?;
        if self.last_pty_sent == Some(target) {
            self.pending_pty_size = None;
            return None;
        }
        let can_send = self
            .last_pty_sent_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.debounce);
        if !can_send {
            return None;
        }
        self.last_pty_sent = Some(target);
        self.last_pty_sent_at = Some(now);
        self.pending_pty_size = None;
        Some(target)
    }
}

fn rgb_to_hsla(c: RgbColor) -> Hsla {
    Hsla::from(Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: 1.0,
    })
}

/// Encodes a GPUI keystroke into raw PTY input bytes.
///
/// GPUI 0.3.0 leaves `key_char` as `None` for Control-modified keys on macOS
/// and Linux, so `Ctrl+a..=z` is mapped explicitly to control bytes `0x01..=0x1a`
/// (e.g., `Ctrl+C` -> `0x03` to interrupt foreground processes).
pub fn encode_key_to_pty(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    platform: bool,
) -> Option<Vec<u8>> {
    match key {
        "enter" => Some(b"\r".to_vec()),
        "backspace" => Some(b"\x7f".to_vec()),
        "tab" => Some(b"\t".to_vec()),
        "escape" => Some(b"\x1b".to_vec()),
        "up" => Some(b"\x1b[A".to_vec()),
        "down" => Some(b"\x1b[B".to_vec()),
        "right" => Some(b"\x1b[C".to_vec()),
        "left" => Some(b"\x1b[D".to_vec()),
        k if control && !platform && !alt && k.len() == 1 => {
            let byte = k.as_bytes()[0].to_ascii_lowercase();
            if byte.is_ascii_lowercase() {
                Some(vec![byte - b'a' + 1])
            } else {
                key_char.map(|s| s.as_bytes().to_vec())
            }
        }
        _ => key_char.map(|s| s.as_bytes().to_vec()),
    }
}

/// Coalesced cross-thread wake signal used by the `waylode-ptyd` reader thread
/// to notify the GPUI foreground view loop whenever new PTY output or session
/// status arrives.
#[derive(Debug, Default)]
pub struct RepaintSignal {
    dirty: AtomicBool,
    closed: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl RepaintSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Marks the terminal state dirty and wakes the GPUI foreground task if waiting.
    /// Repeated calls before the next repaint coalesce into a single wakeup.
    pub fn notify(&self) {
        self.dirty.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().unwrap_or_else(|p| p.into_inner()).take() {
            waker.wake();
        }
    }

    /// Signals that the PTY reader has exited so the foreground task can terminate.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().unwrap_or_else(|p| p.into_inner()).take() {
            waker.wake();
        }
    }

    /// Returns a future resolving to `true` when a repaint was requested or `false`
    /// once the signal is closed with no pending repaint.
    pub fn wait(self: &Arc<Self>) -> RepaintWaitFuture {
        RepaintWaitFuture {
            signal: Arc::clone(self),
        }
    }
}

/// Future returned by [`RepaintSignal::wait`].
pub struct RepaintWaitFuture {
    signal: Arc<RepaintSignal>,
}

impl Future for RepaintWaitFuture {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        if self.signal.dirty.swap(false, Ordering::AcqRel) {
            return Poll::Ready(true);
        }
        if self.signal.closed.load(Ordering::Acquire) {
            return Poll::Ready(false);
        }
        {
            let mut slot = self.signal.waker.lock().unwrap_or_else(|p| p.into_inner());
            *slot = Some(cx.waker().clone());
        }
        // Re-check after storing the waker to prevent lost wakeups.
        if self.signal.dirty.swap(false, Ordering::AcqRel) {
            return Poll::Ready(true);
        }
        if self.signal.closed.load(Ordering::Acquire) {
            return Poll::Ready(false);
        }
        Poll::Pending
    }
}

/// GPUI view owning a `TerminalPaneState`, focus handle, and PTY write/resize callbacks.
pub struct TerminalPaneView {
    state: Arc<Mutex<TerminalPaneState>>,
    focus_handle: FocusHandle,
    pty_write: PtyWriteCallback,
    pty_resize: PtyResizeCallback,
    resize_controller: ResizeController,
    pending_resize_flush: Option<Task<()>>,
    drag_anchor: Option<GridPoint>,
    last_bounds: Bounds<Pixels>,
}

impl TerminalPaneView {
    pub fn new(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_resize_and_repaint_signal(
            state,
            pty_write,
            Arc::new(|_rows: u16, _cols: u16| {}),
            None,
            false,
            cx,
        )
    }

    /// Creates a `TerminalPaneView` wired to a live PTY resize callback.
    pub fn with_resize(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        pty_resize: PtyResizeCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_resize_and_repaint_signal(state, pty_write, pty_resize, None, false, cx)
    }

    /// Creates a `TerminalPaneView` wired to an optional cross-thread [`RepaintSignal`]
    /// so incoming `waylode-ptyd` frames trigger live Metal/Vulkan window repaints.
    pub fn new_with_repaint_signal(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        repaint_signal: Option<Arc<RepaintSignal>>,
        exit_on_session_end: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_resize_and_repaint_signal(
            state,
            pty_write,
            Arc::new(|_rows: u16, _cols: u16| {}),
            repaint_signal,
            exit_on_session_end,
            cx,
        )
    }

    /// Creates a `TerminalPaneView` wired to both a live PTY resize callback and an
    /// optional cross-thread [`RepaintSignal`] for live `waylode-ptyd` repaints.
    pub fn with_resize_and_repaint_signal(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        pty_resize: PtyResizeCallback,
        repaint_signal: Option<Arc<RepaintSignal>>,
        exit_on_session_end: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let (initial_rows, initial_cols) = {
            let st = state.lock().unwrap_or_else(|p| p.into_inner());
            (st.rows(), st.cols())
        };
        if let Some(signal) = repaint_signal {
            let state_for_task = Arc::clone(&state);
            cx.spawn(async move |this, cx| {
                while signal.wait().await {
                    let ended = state_for_task
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .session_ended;
                    if this.update(cx, |_view, cx| cx.notify()).is_err() {
                        break;
                    }
                    if exit_on_session_end && ended {
                        cx.update(|cx| cx.quit());
                        break;
                    }
                }
                if exit_on_session_end {
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        }
        Self {
            state,
            focus_handle: cx.focus_handle(),
            pty_write,
            pty_resize,
            resize_controller: ResizeController::new(
                initial_rows,
                initial_cols,
                Duration::from_millis(PTY_RESIZE_DEBOUNCE_MS),
            ),
            pending_resize_flush: None,
            drag_anchor: None,
            last_bounds: Bounds::default(),
        }
    }

    fn handle_bounds_resize(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.last_bounds = bounds;
        let (cell_w, cell_h) = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (st.cell_width_px, st.cell_height_px)
        };
        let Some((rows, cols)) = bounds_to_grid_size(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            cell_w,
            cell_h,
        ) else {
            return;
        };

        let decision = self.resize_controller.on_bounds(rows, cols, Instant::now());
        if decision.resize_grid {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.resize(rows, cols);
        }
        if let Some((pty_rows, pty_cols)) = decision.notify_pty {
            self.pending_resize_flush = None;
            (self.pty_resize)(pty_rows, pty_cols);
        } else if decision.schedule_flush && self.pending_resize_flush.is_none() {
            let delay = self.resize_controller.debounce_duration();
            self.pending_resize_flush = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |view, _cx| {
                    view.pending_resize_flush = None;
                    if let Some((pty_rows, pty_cols)) =
                        view.resize_controller.flush_pending(Instant::now())
                    {
                        (view.pty_resize)(pty_rows, pty_cols);
                    }
                });
            }));
        }
    }

    pub fn state(&self) -> Arc<Mutex<TerminalPaneState>> {
        Arc::clone(&self.state)
    }

    fn pixel_to_grid(&self, pos: Point<Pixels>) -> GridPoint {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let cell_w = f32::from(px(state.cell_width_px as f32)).max(1.0);
        let cell_h = f32::from(px(state.cell_height_px as f32)).max(1.0);
        let rel_x = (f32::from(pos.x - self.last_bounds.origin.x)).max(0.0);
        let rel_y = (f32::from(pos.y - self.last_bounds.origin.y)).max(0.0);
        let col = ((rel_x / cell_w) as usize).min(state.cols().saturating_sub(1));
        let screen_row = ((rel_y / cell_h) as usize).min(state.rows().saturating_sub(1));
        let offset = state.display_offset() as i32;
        GridPoint {
            line: (screen_row as i32) - offset,
            col,
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // Explicit Copy action: Cmd+C (macOS) or Ctrl+Shift+C (Linux/Windows).
        // Keeps automatic select-to-copy opt-in while allowing users to copy selections.
        if key.eq_ignore_ascii_case("c")
            && ((mods.platform && !mods.control) || (mods.control && mods.shift && !mods.platform))
        {
            let selected = {
                let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.selected_text()
            };
            if let Some(text) = selected.filter(|s| !s.is_empty()) {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            return;
        }

        // Toggle in-pane Find Bar with Cmd+F (macOS) or Ctrl+Shift+F.
        if key.eq_ignore_ascii_case("f") && (mods.platform || (mods.control && mods.shift)) {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.find_bar.open {
                state.find_bar.close();
            } else {
                state.find_bar.open();
            }
            cx.notify();
            return;
        }

        // Escape closes Find Bar if open.
        if key == "escape" {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.find_bar.open {
                state.find_bar.close();
                cx.notify();
                return;
            }
        }

        // When Find Bar is open, Enter / Shift+Enter navigate matches.
        {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.find_bar.open {
                if key == "enter" {
                    if mods.shift {
                        state.find_previous_match();
                    } else {
                        state.find_next_match();
                    }
                    cx.notify();
                    return;
                }
                if key == "backspace" {
                    let mut q = state.find_bar.query.clone();
                    q.pop();
                    state.find_bar.set_query(&q);
                    state.run_search();
                    cx.notify();
                    return;
                }
                if let Some(ch) = &event.keystroke.key_char {
                    let mut q = state.find_bar.query.clone();
                    q.push_str(ch);
                    state.find_bar.set_query(&q);
                    state.run_search();
                    cx.notify();
                    return;
                }
            }
        }

        // Ordinary terminal keystrokes -> PTY.
        let bytes = encode_key_to_pty(
            key,
            event.keystroke.key_char.as_deref(),
            mods.control,
            mods.alt,
            mods.platform,
        );

        if let Some(payload) = bytes {
            (self.pty_write)(&payload);
        }
    }

    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y.round() as isize,
            ScrollDelta::Pixels(delta) => {
                let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let cell_h = (state.cell_height_px as f32).max(1.0);
                (f32::from(delta.y) / cell_h).round() as isize
            }
        };
        if lines != 0 {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.scroll_lines(lines);
            cx.notify();
        }
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if event.button == MouseButton::Left {
            let pt = self.pixel_to_grid(event.position);
            self.drag_anchor = Some(pt);
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.select_to_copy.on_pointer_down(0);
            state.set_selection(Some(SelectionRange::ordered(pt, pt)));
            cx.notify();
        }
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(anchor) = self.drag_anchor {
            let cur = self.pixel_to_grid(event.position);
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.set_selection(Some(SelectionRange::ordered(anchor, cur)));
            let sel_text = state.selected_text();
            let _ = state
                .select_to_copy
                .on_selection_change(sel_text.as_deref());
            cx.notify();
        }
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left && self.drag_anchor.take().is_some() {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let sel_text = state.selected_text();
            if let Some(copied) = state.select_to_copy.on_pointer_up(sel_text.as_deref()) {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied));
            }
            cx.notify();
        }
    }
}

impl Focusable for TerminalPaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalPaneView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let utf16: Vec<u16> = state.ime.preedit.encode_utf16().collect();
        let start = range.start.min(utf16.len());
        let end = range.end.min(utf16.len());
        *adjusted_range = Some(start..end);
        String::from_utf16(&utf16[start..end]).ok()
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        Some(UTF16Selection {
            range: state.ime.selected_range_utf16.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.ime.marked_range_utf16.clone()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.ime.unmark();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let committed = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.ime.commit(text)
        };
        if !committed.is_empty() {
            (self.pty_write)(committed.as_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.ime.set_marked(new_text, new_selected_range);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (row, col) = state.cursor_point();
        let x = element_bounds.origin.x + px((col as u32 * state.cell_width_px) as f32);
        let y = element_bounds.origin.y + px((row as u32 * state.cell_height_px) as f32);
        Some(Bounds::new(
            point(x, y),
            size(
                px(state.cell_width_px as f32),
                px(state.cell_height_px as f32),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let grid_pt = self.pixel_to_grid(point);
        Some(grid_pt.col)
    }
}

impl Render for TerminalPaneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (find_open, find_summary, scrolled_back, session_status) = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let count = state.find_bar.matches.len();
            let active = state.find_bar.active_index.map(|i| i + 1).unwrap_or(0);
            let cap = if state.find_bar.truncated {
                format!("{SEARCH_HIGHLIGHT_LIMIT}+")
            } else {
                count.to_string()
            };
            let mode = if state.find_bar.case_sensitive {
                "Aa"
            } else {
                "aa"
            };
            let summary = format!("Find [{mode}]: {} ({active}/{cap})", state.find_bar.query);
            (
                state.find_bar.open,
                summary,
                state.is_scrolled_back(),
                state.session_status.clone(),
            )
        };

        let view_entity = cx.entity();
        let grid_element = TerminalGridElement {
            view: view_entity,
            state: Arc::clone(&self.state),
            focus_handle: self.focus_handle.clone(),
        };

        let mut root = div()
            .id("waylode-gpui-terminal-pane")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0d1117))
            .text_color(rgb(0xe6edf3))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up));

        if find_open {
            root = root.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x161b22))
                    .text_color(rgb(0xe6edf3))
                    .child(SharedString::from(find_summary)),
            );
        }

        if let Some(status) = session_status {
            root = root.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x3b1d1d))
                    .text_color(rgb(0xfca5a5))
                    .child(SharedString::from(status)),
            );
        }

        if scrolled_back {
            root = root.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x1f2937))
                    .text_color(rgb(0x93c5fd))
                    .child("Scrolled back (bottom-pin guard active)"),
            );
        }

        root.child(grid_element)
    }
}

/// Custom GPUI `Element` rendering the terminal grid and exposing baseline AccessKit metadata.
pub struct TerminalGridElement {
    view: Entity<TerminalPaneView>,
    state: Arc<Mutex<TerminalPaneState>>,
    focus_handle: FocusHandle,
}

pub struct TerminalGridPrepaint {
    snapshot: StyledViewportSnapshot,
    cell_w: f32,
    cell_h: f32,
    ime_preedit: String,
}

impl Element for TerminalGridElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalGridPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(SharedString::from("waylode-terminal-grid")))
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.view.update(cx, |view, cx| {
            view.handle_bounds_resize(bounds, cx);
        });
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        TerminalGridPrepaint {
            snapshot: state.styled_viewport_snapshot(),
            cell_w: state.cell_width_px as f32,
            cell_h: state.cell_height_px as f32,
            ime_preedit: state.ime.preedit.clone(),
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // 1. Register manual GPUI EntityInputHandler for IME composition.
        window.handle_input(
            &self.focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        // 2. Default viewport background fill.
        window.paint_quad(fill(bounds, rgb_to_hsla(DEFAULT_BG)));

        // 3. Per-cell non-default background quads (ANSI/256/truecolor/inverse fills).
        for (row_idx, row) in prepaint.snapshot.rows.iter().enumerate() {
            if row.bg_runs.is_empty() {
                continue;
            }
            let y = bounds.origin.y + px(row_idx as f32 * prepaint.cell_h);
            for bg_run in &row.bg_runs {
                let quad_origin = point(
                    bounds.origin.x + px(bg_run.start_col as f32 * prepaint.cell_w),
                    y,
                );
                let quad_size = size(
                    px(bg_run.col_len as f32 * prepaint.cell_w),
                    px(prepaint.cell_h),
                );
                window.paint_quad(fill(
                    Bounds::new(quad_origin, quad_size),
                    rgb_to_hsla(bg_run.color),
                ));
            }
        }

        // 4. Selection and search-match highlight quads (distinct colors per kind).
        for rect in &prepaint.snapshot.highlights {
            let color = match rect.kind {
                HighlightKind::SearchMatch => hsla(0.12, 0.85, 0.50, 0.30),
                HighlightKind::ActiveSearchMatch => hsla(0.08, 0.95, 0.55, 0.55),
                HighlightKind::Selection => hsla(0.58, 0.85, 0.55, 0.35),
            };
            let quad_origin = point(
                bounds.origin.x + px(rect.start_col as f32 * prepaint.cell_w),
                bounds.origin.y + px(rect.row as f32 * prepaint.cell_h),
            );
            let quad_size = size(
                px((rect.end_col - rect.start_col) as f32 * prepaint.cell_w),
                px(prepaint.cell_h),
            );
            window.paint_quad(fill(Bounds::new(quad_origin, quad_size), color));
        }

        // 5. Contiguous styled TextRun spans per row.
        let base_font = window.text_style().font();
        let font_size = px(12.0);
        let mut runs_buf: Vec<TextRun> = Vec::new();

        for (row_idx, row) in prepaint.snapshot.rows.iter().enumerate() {
            if row.text.is_empty() || row.spans.is_empty() {
                continue;
            }
            let origin = point(
                bounds.origin.x,
                bounds.origin.y + px(row_idx as f32 * prepaint.cell_h),
            );
            runs_buf.clear();
            for span in &row.spans {
                let fg = rgb_to_hsla(span.style.fg);
                let mut font = base_font.clone();
                if span.style.bold {
                    font.weight = FontWeight::BOLD;
                }
                if span.style.italic {
                    font.style = FontStyle::Italic;
                }
                let underline = span.style.underline.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(fg),
                    wavy: span.style.undercurl,
                });
                let strikethrough = span.style.strikeout.then_some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(fg),
                });
                runs_buf.push(TextRun {
                    len: span.byte_len(),
                    font,
                    color: fg,
                    background_color: None,
                    underline,
                    strikethrough,
                });
            }
            let shaped = window.text_system().shape_line(
                SharedString::from(row.text.clone()),
                font_size,
                &runs_buf,
                None,
            );
            let _ = shaped.paint(
                origin,
                px(prepaint.cell_h),
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        // 6. Paint cursor block when visible inside the current viewport.
        let cursor_screen_row = prepaint
            .snapshot
            .cursor
            .0
            .saturating_add(prepaint.snapshot.display_offset);
        let cursor_origin = point(
            bounds.origin.x + px(prepaint.snapshot.cursor.1 as f32 * prepaint.cell_w),
            bounds.origin.y + px(cursor_screen_row as f32 * prepaint.cell_h),
        );
        if cursor_screen_row < prepaint.snapshot.screen_rows {
            window.paint_quad(fill(
                Bounds::new(
                    cursor_origin,
                    size(px(prepaint.cell_w), px(prepaint.cell_h)),
                ),
                hsla(0.58, 0.90, 0.65, 0.75),
            ));
        }

        // 7. Paint active IME preedit underline at cursor if composing.
        if !prepaint.ime_preedit.is_empty() && cursor_screen_row < prepaint.snapshot.screen_rows {
            let preedit_color = hsla(0.14, 0.95, 0.75, 1.0);
            let run = TextRun {
                len: prepaint.ime_preedit.len(),
                font: base_font,
                color: preedit_color,
                background_color: Some(hsla(0.60, 0.30, 0.20, 0.90)),
                underline: Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(preedit_color),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(prepaint.ime_preedit.clone()),
                font_size,
                &[run],
                None,
            );
            let _ = shaped.paint(
                cursor_origin,
                px(prepaint.cell_h),
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        // 8. Record live paint-to-paint frame interval into OSC 7700 FrameProbe AFTER
        //    all styled spans, backgrounds, highlights, cursor, and IME preedit paint,
        //    and request the next vsync animation frame while probing so both idle
        //    calibration and active redraws populate real GPU paint intervals.
        let now = Instant::now();
        let probe_running = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.frame_probe.record_paint_at(now);
            state.frame_probe.is_running()
        };
        if probe_running {
            window.request_animation_frame();
        }

        // Keep prepaint.snapshot.a11y live for accessibility inspection.
        let _ = prepaint.snapshot.a11y.cursor_row_1based;
    }

    fn a11y_role(&self) -> Option<A11yRole> {
        Some(A11yRole::Terminal)
    }

    fn write_a11y_info(&self, node: &mut A11yNode) {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let snap = state.a11y_snapshot();
        node.set_label(snap.label);
        node.set_value(snap.visible_text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_key_to_pty_maps_ctrl_c_and_special_keys() {
        // GPUI leaves key_char as None for Ctrl+C on macOS and Linux.
        assert_eq!(
            encode_key_to_pty("c", None, true, false, false),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_key_to_pty("d", None, true, false, false),
            Some(vec![0x04])
        );
        assert_eq!(
            encode_key_to_pty("z", None, true, false, false),
            Some(vec![0x1a])
        );
        assert_eq!(
            encode_key_to_pty("enter", None, false, false, false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("a", Some("a"), false, false, false),
            Some(b"a".to_vec())
        );
    }

    #[test]
    fn bounds_to_grid_size_converts_pixels_and_rejects_degenerate_bounds() {
        assert_eq!(bounds_to_grid_size(640.0, 384.0, 8, 16), Some((24, 80)));
        // Fractional remainders floor cleanly to exact whole cells.
        assert_eq!(bounds_to_grid_size(647.9, 399.9, 8, 16), Some((24, 80)));
        assert_eq!(bounds_to_grid_size(800.0, 480.0, 8, 16), Some((30, 100)));
        // Degenerate or sub-cell bounds return None.
        assert_eq!(bounds_to_grid_size(0.0, 384.0, 8, 16), None);
        assert_eq!(bounds_to_grid_size(7.0, 384.0, 8, 16), None);
        assert_eq!(bounds_to_grid_size(640.0, 15.0, 8, 16), None);
        assert_eq!(bounds_to_grid_size(f32::NAN, 384.0, 8, 16), None);
        assert_eq!(bounds_to_grid_size(640.0, 384.0, 0, 16), None);
    }

    #[test]
    fn resize_controller_guards_identical_dimensions_and_debounces_rapid_drags() {
        let t0 = Instant::now();
        let mut ctrl = ResizeController::new(24, 80, Duration::from_millis(50));

        // Identical dimensions to initial size do not trigger grid or PTY resize.
        let d0 = ctrl.on_bounds(24, 80, t0);
        assert_eq!(
            d0,
            ResizeDecision {
                resize_grid: false,
                notify_pty: None,
                schedule_flush: false,
            }
        );

        // First real dimension change resizes grid and forwards to PTY immediately (leading edge).
        let d1 = ctrl.on_bounds(30, 100, t0 + Duration::from_millis(10));
        assert_eq!(
            d1,
            ResizeDecision {
                resize_grid: true,
                notify_pty: Some((30, 100)),
                schedule_flush: false,
            }
        );

        // Repeating 30x100 is a complete no-op.
        let d2 = ctrl.on_bounds(30, 100, t0 + Duration::from_millis(20));
        assert_eq!(
            d2,
            ResizeDecision {
                resize_grid: false,
                notify_pty: None,
                schedule_flush: false,
            }
        );

        // Rapid drag 15ms later updates local grid immediately but buffers PTY notify.
        let d3 = ctrl.on_bounds(32, 110, t0 + Duration::from_millis(25));
        assert_eq!(
            d3,
            ResizeDecision {
                resize_grid: true,
                notify_pty: None,
                schedule_flush: true,
            }
        );

        // Another rapid drag 10ms later overwrites buffered PTY target.
        let d4 = ctrl.on_bounds(35, 120, t0 + Duration::from_millis(35));
        assert_eq!(
            d4,
            ResizeDecision {
                resize_grid: true,
                notify_pty: None,
                schedule_flush: true,
            }
        );

        // Flushing before debounce elapses does nothing.
        assert_eq!(ctrl.flush_pending(t0 + Duration::from_millis(50)), None);

        // Flushing once debounce elapses emits only the latest settled size (35, 120).
        assert_eq!(
            ctrl.flush_pending(t0 + Duration::from_millis(65)),
            Some((35, 120))
        );
        // Subsequent flush has nothing pending.
        assert_eq!(ctrl.flush_pending(t0 + Duration::from_millis(120)), None);
    }

    #[test]
    fn repaint_signal_coalesces_and_wakes_across_threads() {
        use std::sync::atomic::AtomicUsize;
        use std::task::{RawWaker, RawWakerVTable};

        static WAKES: AtomicUsize = AtomicUsize::new(0);
        fn clone_waker(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        fn wake(_: *const ()) {
            WAKES.fetch_add(1, Ordering::SeqCst);
        }
        fn drop_waker(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, wake, wake, drop_waker);

        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = TaskContext::from_waker(&waker);

        let signal = RepaintSignal::new();
        // Multiple notifications coalesce into a single Ready(true).
        signal.notify();
        signal.notify();
        let mut fut = signal.wait();
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(true));

        // Next poll is Pending until another thread notifies.
        let mut fut2 = signal.wait();
        assert_eq!(Pin::new(&mut fut2).poll(&mut cx), Poll::Pending);

        let wakes_before = WAKES.load(Ordering::SeqCst);
        let bg = Arc::clone(&signal);
        std::thread::spawn(move || bg.notify()).join().unwrap();
        assert!(WAKES.load(Ordering::SeqCst) > wakes_before);
        assert_eq!(Pin::new(&mut fut2).poll(&mut cx), Poll::Ready(true));

        // Closing resolves wait() to false.
        signal.close();
        let mut fut3 = signal.wait();
        assert_eq!(Pin::new(&mut fut3).poll(&mut cx), Poll::Ready(false));
    }
}
