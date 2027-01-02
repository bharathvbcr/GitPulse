// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! JSON as a tree that folds.

use std::collections::HashSet;
use std::ops::Range;

use gpui::{
    div, prelude::*, px, uniform_list, App, ClipboardItem, Context, EventEmitter, FocusHandle,
    Focusable, Role, ScrollStrategy, Stateful, UniformListScrollHandle, Window,
};
use waylode_gpui_views::explorer::theme::TokenKind;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, caption, loading, notice, toolbar, Tone};
use waylode_gpui_views::kit::{icon, Icon, Theme};

use super::ask;
use super::keys::{ViewKey, ViewerEvent};
use crate::model::grouped;
use crate::model::json_tree::{
    parse, position_of, JsonDocument, JsonKind, Key, MAX_BAD_LINES, MAX_NODES,
};

const MAX_INDENT: usize = 24;
const MAX_SHOWN_CHARS: usize = 300;

pub struct JsonView {
    name: String,
    /// The file is one value for each line, which allows less than JSON here does.
    lines: bool,
    document: Option<JsonDocument>,
    closed: HashSet<usize>,
    rows: Vec<usize>,
    /// The node the cursor is on.
    cursor: usize,
    turn: Turn,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<ViewerEvent> for JsonView {}

impl Focusable for JsonView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl JsonView {
    pub fn new(name: String, lines: bool, text: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            name,
            lines,
            document: None,
            closed: HashSet::new(),
            rows: Vec::new(),
            cursor: 0,
            turn: Turn::default(),
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
        };
        this.set_text(text, cx);
        this
    }

    pub fn rows(&self) -> &[usize] {
        &self.rows
    }

    pub fn document(&self) -> Option<&JsonDocument> {
        self.document.as_ref()
    }

    /// Reads the text again and keeps what was folded.
    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        let lines = self.lines;
        ask(
            cx,
            move || parse(&text, lines),
            move |this, document, cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                this.closed = match &this.document {
                    Some(before) => document.carry_closed(before, &this.closed),
                    None => document.first_closed(),
                };
                this.cursor = this.cursor.min(document.nodes.len().saturating_sub(1));
                this.document = Some(document);
                this.lay_out(cx);
            },
        );
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        if let Some(document) = &self.document {
            self.rows = document.visible(&self.closed);
            // A fold may have hidden the cursor: it goes to the fold.
            while !self.rows.is_empty() && self.rows.binary_search(&self.cursor).is_err() {
                self.cursor = document.nodes[self.cursor].parent.unwrap_or(0);
            }
        }
        cx.notify();
    }

    fn go_to(&mut self, row: usize, cx: &mut Context<Self>) {
        self.cursor = self.rows[row];
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn toggle(&mut self, node: usize, cx: &mut Context<Self>) {
        let can_open = |it: &JsonDocument| it.nodes[node].can_open();
        if self.document.as_ref().is_some_and(can_open) {
            if !self.closed.remove(&node) {
                self.closed.insert(node);
            }
            self.lay_out(cx);
        }
    }

    fn show_in_source(&mut self, cx: &mut Context<Self>) {
        if let Some(document) = &self.document {
            let start = document.nodes[self.cursor].start;
            let (line, column) = position_of(&document.text, start);
            cx.emit(ViewerEvent::GoTo {
                line,
                column: Some(column),
            });
        }
    }

    fn key(&mut self, key: &ViewKey, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(document), Some(last)) = (&self.document, self.rows.len().checked_sub(1)) else {
            return;
        };
        let at = self.rows.binary_search(&self.cursor).unwrap_or(0);
        let node = &document.nodes[self.cursor];
        let is_closed = self.closed.contains(&self.cursor);
        match key {
            ViewKey::Up => self.go_to(at.saturating_sub(1), cx),
            ViewKey::Down => self.go_to((at + 1).min(last), cx),
            ViewKey::PageUp => self.go_to(at.saturating_sub(20), cx),
            ViewKey::PageDown => self.go_to((at + 20).min(last), cx),
            ViewKey::Home | ViewKey::First => self.go_to(0, cx),
            ViewKey::End | ViewKey::Last => self.go_to(last, cx),
            ViewKey::Right if node.can_open() && is_closed => self.toggle(self.cursor, cx),
            ViewKey::Right if node.can_open() => self.go_to((at + 1).min(last), cx),
            ViewKey::Left if node.can_open() && !is_closed => self.toggle(self.cursor, cx),
            ViewKey::Left => {
                let parent = node.parent.and_then(|it| self.rows.binary_search(&it).ok());
                if let Some(row) = parent {
                    self.go_to(row, cx);
                }
            }
            ViewKey::Enter => self.toggle(self.cursor, cx),
            ViewKey::Copy => self.copy(false, cx),
            _ => {}
        }
    }

    fn copy(&self, path: bool, cx: &mut Context<Self>) {
        if let Some(document) = &self.document {
            let text = if path {
                document.path(self.cursor)
            } else {
                document.value(self.cursor)
            };
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<gpui::Div>> {
        let theme = Theme::of(window, cx);
        let Some(document) = &self.document else {
            return Vec::new();
        };
        range
            .filter_map(|row| self.rows.get(row).copied())
            .map(|index| {
                let node = &document.nodes[index];
                let can_open = node.can_open();
                let is_closed = self.closed.contains(&index);
                let here = index == self.cursor;
                let key = node.key.as_ref().map(|key| match key {
                    Key::Name(name) if name.chars().count() > 200 => {
                        name.chars().take(200).chain(['…']).collect()
                    }
                    Key::Name(name) => name.clone(),
                    Key::Index(at) => at.to_string(),
                });
                let summary = document.summary(index, MAX_SHOWN_CHARS);
                let ink = match node.kind {
                    JsonKind::String => theme.token(TokenKind::String),
                    JsonKind::Number => theme.token(TokenKind::Number),
                    JsonKind::Boolean | JsonKind::Null => theme.token(TokenKind::Keyword),
                    _ => theme.muted,
                };
                let words = match &key {
                    Some(key) => format!("{key}: {summary}"),
                    None => summary.clone(),
                };
                let hover = theme.hover;
                div()
                    .id(("json", index))
                    .debug_selector(move || format!("json-{index}"))
                    .role(Role::TreeItem)
                    .aria_label(words)
                    .aria_level(node.depth + 1)
                    .aria_selected(here)
                    .when(can_open, |this| this.aria_expanded(!is_closed))
                    .when(here, |this| {
                        this.aria_active_descendant().bg(theme.selection)
                    })
                    .when(!here, |this| this.hover(move |style| style.bg(hover)))
                    .h(theme.row_height())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .pl(px(12. + node.depth.min(MAX_INDENT) as f32 * 16.))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let focus = this.focus.clone();
                        window.focus(&focus, cx);
                        this.cursor = index;
                        this.toggle(index, cx);
                        cx.notify();
                    }))
                    .child(div().w(px(12.)).flex_none().children(can_open.then(|| {
                        let shape = if is_closed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        };
                        icon(shape, px(12.), theme.muted)
                    })))
                    .children(key.map(|it| {
                        div()
                            .flex_none()
                            .text_color(theme.token(TokenKind::Type))
                            .child(format!("{it}:"))
                    }))
                    .child(div().flex_none().text_color(ink).child(summary))
            })
            .collect()
    }
}

impl Render for JsonView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let Some(document) = &self.document else {
            return loading("json-loading", "Reading the file…", &theme, cx).into_any_element();
        };
        let act = |id: &'static str, label: &'static str| button(id, label, Tone::Neutral, &theme);
        let has_nodes = !document.nodes.is_empty();
        let bar = toolbar(&theme)
            .flex_wrap()
            .child(
                act("json-expand", "Expand all").on_click(cx.listener(|this, _, _, cx| {
                    this.closed.clear();
                    this.lay_out(cx);
                })),
            )
            .child(
                act("json-collapse", "Collapse all").on_click(cx.listener(|this, _, _, cx| {
                    let all = this.document.as_ref().map(JsonDocument::all_closed);
                    this.closed = all.unwrap_or_default();
                    this.cursor = 0;
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    this.lay_out(cx);
                })),
            )
            .when(has_nodes, |this| {
                let path = document.path(self.cursor);
                this.child(
                    div()
                        .id("json-path")
                        .debug_selector(|| "json-path".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(CODE_FONT)
                        .child(path),
                )
                .child(
                    act("json-copy-path", "Copy path")
                        .on_click(cx.listener(|this, _, _, cx| this.copy(true, cx))),
                )
                .child(
                    act("json-copy-value", "Copy value")
                        .on_click(cx.listener(|this, _, _, cx| this.copy(false, cx))),
                )
                .child(
                    act("json-source", "Show in source")
                        .on_click(cx.listener(|this, _, _, cx| this.show_in_source(cx))),
                )
            });
        let problems = (document.problem_count > 0).then(|| {
            let more = document.problem_count - document.problems.len();
            div()
                .id("json-problems")
                .debug_selector(|| "json-problems".into())
                .role(Role::Status)
                .flex()
                .flex_col()
                .flex_none()
                .max_h(px(160.))
                .overflow_y_scroll()
                .gap(px(3.))
                .p(px(8.))
                .bg(theme.tint(theme.danger))
                .children(document.problems.iter().enumerate().map(|(i, problem)| {
                    let (line, column) = (problem.line, problem.column);
                    let place = format!("Line {line}, column {column}");
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            waylode_gpui_views::kit::widgets::link(
                                format!("json-problem-{i}"),
                                place,
                                &theme,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.emit(ViewerEvent::GoTo {
                                        line,
                                        column: Some(column),
                                    });
                                },
                            )),
                        )
                        .child(format!("{}.", problem.message))
                }))
                .when(more > 0, |this| {
                    this.child(caption(
                        format!("And {} more problems.", grouped(more)),
                        &theme,
                    ))
                })
                .when(has_nodes, |this| {
                    this.child(caption("The tree shows what could be read.", &theme))
                })
        });
        let cut = document.truncated.then(|| {
            let text = if document.too_many_bad_lines {
                format!(
                    "Stopped after {} lines that couldn't be read. Later lines are not included.",
                    grouped(MAX_BAD_LINES)
                )
            } else {
                format!(
                    "Showing the first {} values. Counts and values after that are not included.",
                    grouped(MAX_NODES)
                )
            };
            notice("json-truncated", text, Tone::Warn, &theme)
        });
        let relaxed =
            (document.relaxed && self.name.to_lowercase().ends_with(".json")).then(|| {
                let text =
                    "This file has comments or trailing commas, which strict JSON does not allow.";
                notice("json-relaxed", text, Tone::Muted, &theme)
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(bar)
            .children(problems)
            .children(cut)
            .children(relaxed)
            .child(
                div()
                    .id("json-tree")
                    .debug_selector(|| "json-tree".into())
                    .key_context("FilesView")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(Self::key))
                    .role(Role::Tree)
                    .aria_label(format!("Contents of {}", self.name))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .child(
                        uniform_list("json-rows", self.rows.len(), cx.processor(Self::draw_rows))
                            .track_scroll(&self.scroll)
                            .with_horizontal_sizing_behavior(
                                gpui::ListHorizontalSizingBehavior::Unconstrained,
                            )
                            .flex_1(),
                    ),
            )
            .into_any_element()
    }
}
