//! GPUI `View` and `Element` for the Stage 1 standalone terminal pane.
//!
//! Wires:
//! - Custom `TerminalGridElement` implementing `gpui::Element` with cell painting,
//!   wide-glyph rendering, selection & find-match highlighting, cursor painting,
//!   and baseline AccessKit accessibility (`a11y_role` / `write_a11y_info`).
//! - Manual `gpui::EntityInputHandler` on `TerminalPaneView` for OS IME composition
//!   (preedit marking, range replacement, commit forwarding to PTY).
//! - Wheel/trackpad scrollback navigation with bottom-pin guard and in-pane Find Bar.

use std::ops::Range;
use std::panic::Location;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use gpui::accesskit::{Node as A11yNode, Role as A11yRole};
use gpui::{
    div, fill, hsla, point, px, rgb, size, App, Bounds, Context, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, KeyDownEvent, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, SharedString, Style, Styled, TextAlign, TextRun, UTF16Selection,
    Window,
};

use crate::terminal::{
    A11yTerminalSnapshot, GridPoint, SelectionRange, TerminalPaneState, SEARCH_HIGHLIGHT_LIMIT,
};

/// Callback invoked whenever the GPUI view emits bytes to write to the PTY
/// (typed input, committed IME text, or terminal query replies).
pub type PtyWriteCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Coalescing cross-thread wakeup signal used by the `waylode-ptyd` reader
/// thread to notify `TerminalPaneView` when new PTY bytes or session state
/// changes arrive.
#[derive(Debug, Default)]
pub struct PtyWakeSignal {
    state: Mutex<(u64, bool)>,
    condvar: Condvar,
}

impl PtyWakeSignal {
    /// Increments the generation counter and wakes a waiting GPUI background task.
    pub fn notify(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.0 = guard.0.wrapping_add(1);
        self.condvar.notify_one();
    }

    /// Marks the producer closed and wakes any waiting task so it can exit cleanly.
    pub fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.0 = guard.0.wrapping_add(1);
        guard.1 = true;
        self.condvar.notify_all();
    }

    /// Current generation counter.
    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).0
    }

    /// Blocks until the generation advances beyond `seen`, returning the new
    /// generation or `None` once closed and caught up.
    pub fn wait_for_change(&self, seen: u64) -> Option<u64> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        while guard.0 == seen && !guard.1 {
            guard = self.condvar.wait(guard).unwrap_or_else(|p| p.into_inner());
        }
        if guard.0 != seen {
            Some(guard.0)
        } else {
            None
        }
    }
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

/// GPUI view owning a `TerminalPaneState`, focus handle, and PTY write callback.
pub struct TerminalPaneView {
    state: Arc<Mutex<TerminalPaneState>>,
    focus_handle: FocusHandle,
    pty_write: PtyWriteCallback,
    drag_anchor: Option<GridPoint>,
    last_bounds: Bounds<Pixels>,
}

impl TerminalPaneView {
    pub fn new(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_wake_signal(state, pty_write, None, cx)
    }

    /// Creates a `TerminalPaneView` wired to an optional `PtyWakeSignal` so
    /// background `waylode-ptyd` reads wake GPUI to repaint immediately.
    pub fn new_with_wake_signal(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        wake_signal: Option<Arc<PtyWakeSignal>>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(signal) = wake_signal {
            cx.spawn(async move |this, cx| {
                let mut seen = 0u64;
                loop {
                    let wait_signal = Arc::clone(&signal);
                    let next = cx
                        .background_executor()
                        .spawn(async move { wait_signal.wait_for_change(seen) })
                        .await;
                    let Some(next_gen) = next else {
                        break;
                    };
                    seen = next_gen;
                    let alive = this
                        .update(cx, |_view, cx| {
                            cx.notify();
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            })
            .detach();
        }
        Self {
            state,
            focus_handle: cx.focus_handle(),
            pty_write,
            drag_anchor: None,
            last_bounds: Bounds::default(),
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
                        state.find_bar.find_previous();
                    } else {
                        state.find_bar.find_next();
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
    lines: Vec<String>,
    cursor: (usize, usize),
    cell_w: f32,
    cell_h: f32,
    ime_preedit: String,
    a11y: A11yTerminalSnapshot,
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
        self.view.update(cx, |view, _cx| {
            view.last_bounds = bounds;
        });
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        TerminalGridPrepaint {
            lines: state.visible_lines(),
            cursor: state.cursor_point(),
            cell_w: state.cell_width_px as f32,
            cell_h: state.cell_height_px as f32,
            ime_preedit: state.ime.preedit.clone(),
            a11y: state.a11y_snapshot(),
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
        // Register manual GPUI EntityInputHandler for IME composition.
        window.handle_input(
            &self.focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        // Background fill.
        window.paint_quad(fill(bounds, rgb(0x0d1117)));

        let font = window.text_style().font();
        let font_size = px(12.0);
        let fg = hsla(0.58, 0.25, 0.92, 1.0);

        for (row_idx, line) in prepaint.lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let origin = point(
                bounds.origin.x,
                bounds.origin.y + px(row_idx as f32 * prepaint.cell_h),
            );
            let run = TextRun {
                len: line.len(),
                font: font.clone(),
                color: fg,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(line.clone()),
                font_size,
                &[run],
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

        // Paint cursor block.
        let cursor_origin = point(
            bounds.origin.x + px(prepaint.cursor.1 as f32 * prepaint.cell_w),
            bounds.origin.y + px(prepaint.cursor.0 as f32 * prepaint.cell_h),
        );
        window.paint_quad(fill(
            Bounds::new(
                cursor_origin,
                size(px(prepaint.cell_w), px(prepaint.cell_h)),
            ),
            hsla(0.58, 0.90, 0.65, 0.75),
        ));

        // Paint active IME preedit underline at cursor if composing.
        if !prepaint.ime_preedit.is_empty() {
            let run = TextRun {
                len: prepaint.ime_preedit.len(),
                font,
                color: hsla(0.14, 0.95, 0.75, 1.0),
                background_color: Some(hsla(0.60, 0.30, 0.20, 0.90)),
                underline: None,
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

        // Record live paint-to-paint frame interval into OSC 7700 FrameProbe when active
        // and keep requesting animation frames until `frames-stop` ends the probe.
        let probe_running = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.frame_probe.record_paint_at(Instant::now())
        };
        if probe_running {
            window.request_animation_frame();
        }

        // Keep prepaint.a11y live for accessibility inspection.
        let _ = prepaint.a11y.cursor_row_1based;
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
    fn pty_wake_signal_coalesces_notifications_and_exits_on_close() {
        let signal = Arc::new(PtyWakeSignal::default());
        assert_eq!(signal.generation(), 0);

        // Multiple rapid notifications coalesce into a single wakeup with the latest generation.
        signal.notify();
        signal.notify();
        assert_eq!(signal.wait_for_change(0), Some(2));

        // Waiting from another thread wakes when notify() is called, then exits on close().
        let worker_signal = Arc::clone(&signal);
        let handle = std::thread::spawn(move || {
            let gen = worker_signal.wait_for_change(2);
            let done = worker_signal.wait_for_change(gen.unwrap_or(2));
            (gen, done)
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
        signal.notify();
        std::thread::sleep(std::time::Duration::from_millis(10));
        signal.close();
        let (gen, done) = handle.join().expect("worker joined");
        assert_eq!(gen, Some(3));
        // close() increments generation once more so final status update is delivered before exit.
        assert_eq!(done, Some(4));
        assert_eq!(signal.wait_for_change(4), None);
    }
}
