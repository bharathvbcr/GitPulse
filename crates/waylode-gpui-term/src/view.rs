//! GPUI `TerminalView`: owns `TerminalState`, optional `PtydClient` connection,
//! manual IME (`EntityInputHandler`), baseline AccessKit metadata, mouse/wheel
//! interaction, find bar, and live telemetry.

use crate::a11y::TerminalA11yMetadata;
use crate::element::TerminalElement;
use crate::metrics::BenchTelemetry;
use crate::ptyd_client::{PtyEvent, PtydClient};
use crate::scroll_feel::WheelEventInput;
use crate::state::TerminalState;
use gpui::{
    div, point, prelude::*, px, rgb, size, AccessibleAction, App, Bounds, ClipboardItem, Context,
    CursorStyle, EntityInputHandler, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollDelta, ScrollEvent,
    SharedString, UTF16Selection, Window,
};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

/// Interactive GPUI terminal pane view.
pub struct TerminalView {
    focus_handle: FocusHandle,
    session_id: String,
    state: TerminalState,
    #[cfg(unix)]
    ptyd: Option<Arc<PtydClient>>,
    telemetry: BenchTelemetry,
    font_size: f32,
    last_bounds: Option<Bounds<Pixels>>,
    last_cell_width: Pixels,
    last_cell_height: Pixels,
    is_dragging: bool,
    ime_buffer: String,
    ime_marked: Option<Range<usize>>,
    find_query: String,
    find_case_sensitive: bool,
}

impl TerminalView {
    /// Creates a new `TerminalView`, optionally attached to a live `waylode-ptyd` client.
    pub fn new(
        session_id: String,
        state: TerminalState,
        #[cfg(unix)] ptyd: Option<Arc<PtydClient>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        #[cfg(unix)]
        if ptyd.is_some() {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                let keep_running = this
                    .update(cx, |view, cx| {
                        view.poll_ptyd(cx);
                        view.ptyd.as_ref().is_some_and(|c| !c.is_closed())
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            })
            .detach();
        }
        Self {
            focus_handle,
            session_id,
            state,
            #[cfg(unix)]
            ptyd,
            telemetry: BenchTelemetry::new(),
            font_size: 13.0,
            last_bounds: None,
            last_cell_width: px(8.0),
            last_cell_height: px(18.0),
            is_dragging: false,
            ime_buffer: String::new(),
            ime_marked: None,
            find_query: String::new(),
            find_case_sensitive: false,
        }
    }

    pub fn focus_handle_clone(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    pub fn state(&self) -> &TerminalState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut TerminalState {
        &mut self.state
    }

    pub fn telemetry(&self) -> &BenchTelemetry {
        &self.telemetry
    }

    /// Updates cached canvas geometry and records frame paint duration.
    pub fn record_layout_and_paint(
        &mut self,
        bounds: Bounds<Pixels>,
        cell_width: Pixels,
        cell_height: Pixels,
        paint_duration: Duration,
    ) {
        self.last_bounds = Some(bounds);
        self.last_cell_width = cell_width;
        self.last_cell_height = cell_height;
        self.telemetry.record_frame(paint_duration);

        // Resize VT + PTY if window pixel bounds map to a different grid size.
        let new_cols = ((bounds.size.width / cell_width).floor() as usize).max(2);
        let new_rows = ((bounds.size.height / cell_height).floor() as usize).max(1);
        if new_cols != self.state.cols() || new_rows != self.state.rows() {
            self.state.resize(new_rows, new_cols);
            #[cfg(unix)]
            if let Some(client) = &self.ptyd {
                let _ = client.resize(&self.session_id, new_rows as u16, new_cols as u16);
            }
        }
    }

    /// Drains any pending `waylode-ptyd` output frames into `waylode-vt` and sends `Ack`.
    pub fn poll_ptyd(&mut self, cx: &mut Context<Self>) {
        #[cfg(unix)]
        if let Some(client) = self.ptyd.clone() {
            let events = client.drain_events();
            let mut total_acked = 0usize;
            for ev in events {
                if let PtyEvent::Output { session, bytes, .. } = ev {
                    if session == self.session_id {
                        total_acked += bytes.len();
                        self.telemetry.add_bytes(bytes.len());
                        self.state.feed(&bytes);
                    }
                }
            }
            if total_acked > 0 {
                let _ = client.ack(&self.session_id, total_acked);
                cx.notify();
            }
        }
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        self.telemetry.mark_keystroke();
        #[cfg(unix)]
        if let Some(client) = &self.ptyd {
            let _ = client.write(&self.session_id, bytes);
        }
    }

    fn cell_for_position(&self, pos: Point<Pixels>) -> (usize, usize) {
        let Some(bounds) = self.last_bounds else {
            return (0, 0);
        };
        let rel_x = (pos.x - bounds.left()).max(px(0.0));
        let rel_y = (pos.y - bounds.top()).max(px(0.0));
        let col = ((rel_x / self.last_cell_width).floor() as usize)
            .min(self.state.cols().saturating_sub(1));
        let row = ((rel_y / self.last_cell_height).floor() as usize)
            .min(self.state.rows().saturating_sub(1));
        (row, col)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let (row, col) = self.cell_for_position(event.position);
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => 3,
        };
        self.is_dragging = button == 0;
        self.state.begin_mouse_selection(row, col, button);
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_dragging {
            return;
        }
        let (row, col) = self.cell_for_position(event.position);
        if let Some(copied) = self.state.update_mouse_selection(row, col) {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dragging {
            return;
        }
        self.is_dragging = false;
        if let Some(copied) = self.state.end_mouse_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
        }
        cx.notify();
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (delta_y, delta_mode) = match event.delta {
            ScrollDelta::Lines(pt) => (-f64::from(pt.y), crate::scroll_feel::DOM_DELTA_LINE),
            ScrollDelta::Pixels(pt) => (-f64::from(pt.y), 0u8),
        };
        let input = WheelEventInput {
            delta_y,
            delta_mode,
            wheel_delta_y: None,
            at_ms: 0.0,
        };
        self.state.handle_wheel(&input, true);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // Toggle find bar: Cmd+F on macOS, Ctrl+Shift+F elsewhere.
        if key.eq_ignore_ascii_case("f") && (mods.platform || (mods.control && mods.shift)) {
            let next_open = !self.state.is_find_open();
            self.state.set_find_open(next_open);
            cx.notify();
            return;
        }

        // Copy selection: Cmd+C or Ctrl+Shift+C.
        if key.eq_ignore_ascii_case("c") && (mods.platform || (mods.control && mods.shift)) {
            if let Some(text) = self.state.selected_text() {
                if !text.trim().is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            return;
        }

        if self.state.is_find_open() && key == "escape" {
            self.state.set_find_open(false);
            cx.notify();
            return;
        }

        // Forward standard control/navigation keys directly to waylode-ptyd.
        let encoded: Option<&[u8]> = match key {
            "enter" => Some(b"\r"),
            "backspace" => Some(b"\x7f"),
            "tab" => Some(b"\t"),
            "escape" => Some(b"\x1b"),
            "up" => Some(b"\x1b[A"),
            "down" => Some(b"\x1b[B"),
            "right" => Some(b"\x1b[C"),
            "left" => Some(b"\x1b[D"),
            _ => None,
        };
        if let Some(bytes) = encoded {
            self.send_bytes(bytes);
            return;
        }

        if mods.control && key.len() == 1 {
            let b = key.as_bytes()[0].to_ascii_lowercase();
            if b.is_ascii_lowercase() {
                let ctrl_byte = b - b'a' + 1;
                self.send_bytes(&[ctrl_byte]);
            }
        }
    }

    /// Builds current AccessKit metadata snapshot for the terminal view.
    pub fn a11y_metadata(&self) -> TerminalA11yMetadata {
        let (cursor_row, _) = self.state.cursor_pos();
        let active_line = self
            .state
            .physical_lines()
            .get(self.state.base_y() + cursor_row)
            .map(|s| s.trim_end().to_owned())
            .unwrap_or_default();
        TerminalA11yMetadata::from_state(
            &self.session_id,
            self.state.rows(),
            self.state.cols(),
            active_line,
            self.state.is_scrolled_back(),
            self.state.is_find_open(),
            self.state.search_state().summary(),
        )
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let utf8 = utf16_range_to_utf8(&self.ime_buffer, &range_utf16);
        actual_range.replace(utf8_range_to_utf16(&self.ime_buffer, &utf8));
        Some(self.ime_buffer[utf8].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.ime_buffer.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn set_selected_text_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_buffer.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime_marked
            .as_ref()
            .map(|r| utf8_range_to_utf16(&self.ime_buffer, r))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.ime_marked = None;
        self.ime_buffer.clear();
        self.state.set_ime_preedit(None);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked = None;
        self.ime_buffer.clear();
        self.state.set_ime_preedit(None);
        if !new_text.is_empty() {
            self.send_bytes(new_text.as_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_buffer = new_text.to_owned();
        if new_text.is_empty() {
            self.ime_marked = None;
            self.state.set_ime_preedit(None);
        } else {
            self.ime_marked = Some(0..new_text.len());
            self.state.set_ime_preedit(Some(new_text.to_owned()));
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (row, col) = self.state.cursor_pos();
        let origin = point(
            bounds.left() + self.last_cell_width * (col as f32),
            bounds.top() + self.last_cell_height * (row as f32),
        );
        Some(Bounds::new(
            origin,
            size(self.last_cell_width, self.last_cell_height),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_buffer.encode_utf16().count())
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a11y = self.a11y_metadata();
        let find_open = self.state.is_find_open();
        let scrolled_back = self.state.is_scrolled_back();
        let search_summary = a11y.search_summary.clone();
        let case_label = if self.find_case_sensitive { "Aa" } else { "aa" };
        let entity = cx.entity();

        div()
            .id("waylode-gpui-terminal-root")
            .role(Role::Application)
            .aria_label(SharedString::from(a11y.label.clone()))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x11111b))
            .text_color(rgb(0xcdd6f4))
            .when(find_open, |root| {
                root.child(
                    div()
                        .id("terminal-find-bar")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .bg(rgb(0x1e1e2e))
                        .border_b_1()
                        .border_color(rgb(0x313244))
                        .child(
                            div()
                                .id("find-query-label")
                                .role(Role::TextInput)
                                .aria_label(SharedString::from(format!(
                                    "Find in terminal: {}",
                                    self.find_query
                                )))
                                .child(format!("Find: {}", self.find_query)),
                        )
                        .child(
                            div()
                                .id("find-case-toggle")
                                .role(Role::Button)
                                .aria_label("Toggle case sensitivity")
                                .cursor_pointer()
                                .px_2()
                                .bg(rgb(0x313244))
                                .rounded_sm()
                                .on_a11y_action(AccessibleAction::Click, {
                                    let weak = cx.entity().downgrade();
                                    move |_, _, cx| {
                                        weak.update(cx, |this, cx| {
                                            this.find_case_sensitive = !this.find_case_sensitive;
                                            let q = this.find_query.clone();
                                            let cs = this.find_case_sensitive;
                                            this.state.run_search(&q, cs, 2);
                                            cx.notify();
                                        })
                                        .ok();
                                    }
                                })
                                .child(case_label),
                        )
                        .child(
                            div()
                                .id("find-summary")
                                .aria_label(SharedString::from(search_summary.clone()))
                                .child(search_summary.clone()),
                        ),
                )
            })
            .child(
                div()
                    .id("terminal-canvas")
                    .role(Role::TextInput)
                    .aria_label(SharedString::from(a11y.label))
                    .aria_description(SharedString::from(a11y.description))
                    .track_focus(&self.focus_handle)
                    .cursor(CursorStyle::IBeam)
                    .flex_1()
                    .w_full()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                    .on_scroll(cx.listener(Self::on_scroll_wheel))
                    .on_key_down(cx.listener(Self::on_key_down))
                    .child(TerminalElement::new(entity)),
            )
            .when(scrolled_back, |root| {
                root.child(
                    div()
                        .id("latest-output-button")
                        .role(Role::Button)
                        .aria_label("Jump to latest output")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .bg(rgb(0x89b4fa))
                        .text_color(rgb(0x11111b))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.scroll_to_bottom();
                            cx.notify();
                        }))
                        .child("Latest output"),
                )
            })
    }
}

fn utf16_offset_to_utf8(s: &str, utf16_offset: usize) -> usize {
    let mut utf8 = 0;
    let mut utf16 = 0;
    for ch in s.chars() {
        if utf16 >= utf16_offset {
            break;
        }
        utf16 += ch.len_utf16();
        utf8 += ch.len_utf8();
    }
    utf8
}

fn utf8_offset_to_utf16(s: &str, utf8_offset: usize) -> usize {
    let mut utf8 = 0;
    let mut utf16 = 0;
    for ch in s.chars() {
        if utf8 >= utf8_offset {
            break;
        }
        utf8 += ch.len_utf8();
        utf16 += ch.len_utf16();
    }
    utf16
}

fn utf16_range_to_utf8(s: &str, range: &Range<usize>) -> Range<usize> {
    utf16_offset_to_utf8(s, range.start)..utf16_offset_to_utf8(s, range.end)
}

fn utf8_range_to_utf16(s: &str, range: &Range<usize>) -> Range<usize> {
    utf8_offset_to_utf16(s, range.start)..utf8_offset_to_utf16(s, range.end)
}
