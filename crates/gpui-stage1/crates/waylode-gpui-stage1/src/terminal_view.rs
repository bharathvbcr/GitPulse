//! Standalone Stage 1 GPUI terminal pane connected to `waylode-vt`.
//!
//! Demonstrates:
//! - `waylode_vt::VtCore` driving terminal grid state, scrollback, search, and Unicode lines
//! - `gpui::EntityInputHandler` wiring with CJK preedit composition and Escape/Enter guards
//! - `TerminalGridElement` implementing `gpui::Element::a11y_synthetic_children` via
//!   `gpui::A11ySubtreeBuilder` for synthetic AccessKit line nodes and polite status updates

use std::ops::Range;
use std::panic::Location;

use gpui::accesskit::{Live, Node as AccessKitNode, Role};
use gpui::{
    A11ySubtreeBuilder, App, Bounds, Context, Element, ElementId, EntityInputHandler, FocusHandle,
    Focusable, GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, Render,
    SharedString, Style, UTF16Selection, Window, div, prelude::*, px, rgb,
};
use waylode_vt::VtCore;

use crate::ime_harness::{FindKeyAction, ImeTextBuffer, evaluate_find_key};

/// Find-bar state mirroring `TerminalSession.svelte`'s overlay search bar.
#[derive(Debug, Clone, Default)]
pub struct FindBarState {
    pub open: bool,
    pub case_sensitive: bool,
    pub ime: ImeTextBuffer,
    pub match_lines: Vec<usize>,
    pub active_match: Option<usize>,
}

impl FindBarState {
    pub fn query(&self) -> &str {
        &self.ime.content
    }
}

/// Standalone Stage 1 GPUI terminal pane backed by `waylode-vt::VtCore`.
pub struct TerminalPaneView {
    focus_handle: FocusHandle,
    vt: VtCore,
    find: FindBarState,
    terminal_ime: ImeTextBuffer,
    pending_pty_writes: Vec<Vec<u8>>,
    status_announcement: String,
    selection_range: Option<(usize, usize)>,
    scrollback_offset: usize,
}

impl TerminalPaneView {
    /// Creates a new Stage 1 terminal pane with `rows x cols` and `scrollback` history.
    pub fn new(rows: usize, cols: usize, scrollback: usize, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            vt: VtCore::new(rows, cols, scrollback),
            find: FindBarState::default(),
            terminal_ime: ImeTextBuffer::default(),
            pending_pty_writes: Vec::new(),
            status_announcement: "Terminal ready".to_string(),
            selection_range: None,
            scrollback_offset: 0,
        }
    }

    /// Feeds raw PTY output bytes (e.g. from `waylode-ptyd`) into `waylode-vt`.
    pub fn feed_pty_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.vt.feed(bytes);
        cx.notify();
    }

    /// Resizes the underlying `VtCore`.
    pub fn resize_grid(&mut self, rows: usize, cols: usize, cx: &mut Context<Self>) {
        self.vt.resize(rows, cols);
        cx.notify();
    }

    /// Returns logical lines (scrollback + active screen) from `waylode-vt`.
    pub fn logical_lines(&self) -> Vec<String> {
        self.vt.logical_lines()
    }

    /// Opens or closes the find bar.
    pub fn set_find_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.find.open = open;
        self.status_announcement = if open {
            "Find in terminal opened".to_string()
        } else {
            "Find in terminal closed".to_string()
        };
        cx.notify();
    }

    pub fn is_find_open(&self) -> bool {
        self.find.open
    }

    pub fn find_query(&self) -> &str {
        self.find.query()
    }

    pub fn find_match_count(&self) -> usize {
        self.find.match_lines.len()
    }

    pub fn is_ime_composing(&self) -> bool {
        if self.find.open {
            self.find.ime.is_composing()
        } else {
            self.terminal_ime.is_composing()
        }
    }

    /// Handles a find-bar keydown with the exact IME guard contract from
    /// `src/lib/keyboard/imeGuard.ts` and `TerminalSession.svelte:L2852-L2863`.
    pub fn handle_find_key(
        &mut self,
        key: &str,
        shift: bool,
        legacy_key_code: Option<u32>,
        cx: &mut Context<Self>,
    ) -> FindKeyAction {
        let action = evaluate_find_key(key, shift, self.find.ime.is_composing(), legacy_key_code);
        match action {
            FindKeyAction::SuppressedByIme | FindKeyAction::Ignore => {}
            FindKeyAction::CloseFind => {
                self.find.open = false;
                self.status_announcement = "Find in terminal closed".to_string();
                cx.notify();
            }
            FindKeyAction::RunFind { reverse } => {
                self.run_find(reverse, cx);
            }
        }
        action
    }

    /// Searches logical lines in `VtCore` for the current find query.
    pub fn run_find(&mut self, reverse: bool, cx: &mut Context<Self>) {
        let query = self.find.ime.content.clone();
        self.find.match_lines.clear();
        if !query.is_empty() {
            let needle = if self.find.case_sensitive {
                query.clone()
            } else {
                query.to_lowercase()
            };
            for (idx, line) in self.vt.logical_lines().iter().enumerate() {
                let hay = if self.find.case_sensitive {
                    line.clone()
                } else {
                    line.to_lowercase()
                };
                if hay.contains(&needle) {
                    self.find.match_lines.push(idx);
                }
            }
        }

        if self.find.match_lines.is_empty() {
            self.find.active_match = None;
            self.status_announcement = if query.is_empty() {
                "Find query cleared".to_string()
            } else {
                format!("No matches for {query}")
            };
        } else {
            let len = self.find.match_lines.len();
            let next = match self.find.active_match {
                None => {
                    if reverse {
                        len - 1
                    } else {
                        0
                    }
                }
                Some(cur) => {
                    if reverse {
                        (cur + len - 1) % len
                    } else {
                        (cur + 1) % len
                    }
                }
            };
            self.find.active_match = Some(next);
            self.status_announcement = format!("Match {} of {}", next + 1, len);
        }
        cx.notify();
    }

    /// Sets a logical line selection range `(start_line, end_line)`.
    pub fn set_selection(&mut self, range: Option<(usize, usize)>, cx: &mut Context<Self>) {
        self.selection_range = range;
        cx.notify();
    }

    /// Extracts selected logical lines joined by `\n`.
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection_range?;
        let lines = self.vt.logical_lines();
        if start > end || start >= lines.len() {
            return None;
        }
        let clamped_end = end.min(lines.len() - 1);
        Some(lines[start..=clamped_end].join("\n"))
    }

    /// Adjusts scrollback viewport offset.
    pub fn scroll_back(&mut self, lines: usize, cx: &mut Context<Self>) {
        let max_offset = self.vt.logical_lines().len().saturating_sub(1);
        self.scrollback_offset = (self.scrollback_offset + lines).min(max_offset);
        cx.notify();
    }

    /// Drains queued PTY input bytes committed via `EntityInputHandler`.
    pub fn drain_pty_writes(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_pty_writes)
    }

    pub fn status_announcement(&self) -> &str {
        &self.status_announcement
    }

    fn active_ime_mut(&mut self) -> &mut ImeTextBuffer {
        if self.find.open {
            &mut self.find.ime
        } else {
            &mut self.terminal_ime
        }
    }

    fn active_ime(&self) -> &ImeTextBuffer {
        if self.find.open {
            &self.find.ime
        } else {
            &self.terminal_ime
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
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, actual) = self.active_ime().text_for_range_utf16(range_utf16);
        actual_range.replace(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let ime = self.active_ime();
        Some(UTF16Selection {
            range: ime.range_to_utf16(&ime.selected_range),
            reversed: ime.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.active_ime().marked_text_range_utf16()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_ime_mut().unmark_text();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targeting_find = self.find.open;
        self.active_ime_mut()
            .replace_text_in_range(range_utf16, new_text);
        if !targeting_find && !new_text.is_empty() {
            self.pending_pty_writes.push(new_text.as_bytes().to_vec());
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_ime_mut().replace_and_mark_text_in_range(
            range_utf16,
            new_text,
            new_selected_range_utf16,
        );
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.active_ime().text_length_utf16())
    }
}

/// Custom GPUI `Element` rendering the terminal grid and emitting synthetic
/// AccessKit children via `A11ySubtreeBuilder`.
pub struct TerminalGridElement {
    id: ElementId,
    lines: Vec<String>,
    status_announcement: String,
}

impl TerminalGridElement {
    pub fn new(lines: Vec<String>, status_announcement: String) -> Self {
        Self {
            id: ElementId::Name(SharedString::from("waylode-stage1-terminal-grid")),
            lines,
            status_announcement,
        }
    }
}

impl Element for TerminalGridElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        style.size.width = px(640.0).into();
        style.size.height = px(360.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        // Stage 1 headless verification does not require GPU glyph atlas painting;
        // real GPU quad/text painting hooks in here when run with a platform window.
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Terminal)
    }

    fn write_a11y_info(&self, node: &mut AccessKitNode) {
        node.set_label("Waylode Stage 1 Terminal");
    }

    fn a11y_synthetic_children(
        &mut self,
        _prepaint: &mut Self::PrepaintState,
        builder: &mut A11ySubtreeBuilder,
    ) {
        // Record visible terminal lines as deterministic synthetic children.
        let line_count = self.lines.len();
        builder
            .parent_node()
            .set_description(format!("{line_count} logical lines"));

        for (index, line) in self.lines.iter().take(64).enumerate() {
            let child_id = builder.synthetic_node_id(("vt-line", index));
            let mut node = AccessKitNode::new(Role::TextRun);
            node.set_value(line.clone());
            builder.push_child(child_id, node);
        }

        // Mirror `TerminalSession.svelte:L3906` (`role="status" aria-live="polite"`).
        let status_id = builder.synthetic_node_id("terminal-status-announcer");
        let mut status_node = AccessKitNode::new(Role::Status);
        status_node.set_live(Live::Polite);
        status_node.set_label(self.status_announcement.clone());
        builder.push_child(status_id, status_node);
    }
}

impl Render for TerminalPaneView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let lines = self.vt.logical_lines();
        let mut root = div()
            .id("waylode-stage1-terminal-root")
            .role(Role::Application)
            .aria_label("Waylode Stage 1 GPUI Terminal")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x111318))
            .text_color(rgb(0xe5e9f0))
            .child(TerminalGridElement::new(
                lines,
                self.status_announcement.clone(),
            ));

        if self.find.open {
            // Models the editable find bar (`TerminalSession.svelte:L3955-L3964`).
            // Under gpui 0.3.0 (gpui#274), standard editable div/TextInput nodes do
            // not expose value, selection, or caret bounds to AccessKit automatically.
            root = root.child(
                div()
                    .id("waylode-stage1-find-bar")
                    .role(Role::Search)
                    .aria_label("Find in terminal")
                    .child(
                        div()
                            .id("waylode-stage1-find-input")
                            .focusable()
                            .role(Role::TextInput)
                            .aria_label("Find in terminal output")
                            .child(self.find.ime.content.clone()),
                    ),
            );
        }

        root
    }
}
