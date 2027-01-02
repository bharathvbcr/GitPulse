// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The bytes of a file, in hexadecimal and as text.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, uniform_list, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Role, ScrollStrategy, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, disabled_button, empty, icon_button, segment, segments, toolbar, Tone,
};
use waylode_gpui_views::kit::{Icon, TextField, TextFieldEvent, Theme};

use super::keys::{ViewKey, ViewerEvent};
use crate::model::grouped;
use crate::model::hex::{
    ascii, find, inspect, offset_label, parse_bytes, parse_offset, MAX_MATCHES, ROW_BYTES,
};
use crate::model::line_search::step_match;

pub struct HexView {
    bytes: Arc<Vec<u8>>,
    name: String,
    cursor: usize,
    offset: Entity<TextField>,
    query: Entity<TextField>,
    /// The query is bytes, such as `4D 5A`, and not text.
    as_hex: bool,
    found: Vec<usize>,
    cut: bool,
    current: Option<usize>,
    needle_len: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<ViewerEvent> for HexView {}

impl Focusable for HexView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl HexView {
    pub fn new(bytes: Arc<Vec<u8>>, name: String, cx: &mut Context<Self>) -> Self {
        let offset = cx.new(|cx| {
            TextField::new("hex-offset", "Go to offset, in hexadecimal", cx)
                .placeholder("Offset, such as 1F0")
        });
        cx.subscribe(&offset, |this, _, event, cx| match event {
            TextFieldEvent::Submitted => this.jump(cx),
            _ => cx.notify(),
        })
        .detach();
        let query = cx.new(|cx| {
            TextField::new("hex-query", "Find", cx).placeholder("Find bytes, such as 4D 5A")
        });
        cx.subscribe(&query, |this, _, event, cx| match event {
            TextFieldEvent::Changed => this.search(cx),
            TextFieldEvent::Submitted => this.step(false, cx),
            TextFieldEvent::Blurred => {}
        })
        .detach();
        Self {
            bytes,
            name,
            cursor: 0,
            offset,
            query,
            as_hex: true,
            found: Vec::new(),
            cut: false,
            current: None,
            needle_len: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    fn go_to(&mut self, at: usize, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        self.cursor = at.min(self.bytes.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.cursor / ROW_BYTES, strategy);
        cx.notify();
    }

    fn typed_offset(&self, cx: &App) -> Option<usize> {
        parse_offset(&self.offset.read(cx).text(), self.bytes.len())
    }

    fn jump(&mut self, cx: &mut Context<Self>) {
        if let Some(at) = self.typed_offset(cx) {
            self.go_to(at, ScrollStrategy::Center, cx);
        }
        cx.notify();
    }

    fn needle(&self, cx: &App) -> Option<Vec<u8>> {
        let text = self.query.read(cx).text();
        if self.as_hex {
            parse_bytes(&text)
        } else {
            (!text.is_empty()).then(|| text.into_bytes())
        }
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let needle = self.needle(cx).unwrap_or_default();
        (self.found, self.cut) = find(&self.bytes, &needle, MAX_MATCHES);
        self.needle_len = needle.len();
        self.current = None;
        cx.notify();
    }

    fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        let next = match self.current {
            Some(at) => step_match(at, self.found.len(), back),
            // The first step goes on from where the cursor is.
            None => {
                let after = self.found.iter().position(|&it| it >= self.cursor);
                after.or((!self.found.is_empty()).then_some(0))
            }
        };
        self.current = next;
        if let Some(at) = next {
            self.go_to(self.found[at], ScrollStrategy::Center, cx);
        }
    }

    fn status(&self, cx: &App) -> String {
        if self.query.read(cx).is_empty() {
            return String::new();
        }
        if self.needle(cx).is_none() {
            return "Not bytes in hexadecimal".into();
        }
        let more = if self.cut { "+" } else { "" };
        match (self.found.len(), self.current) {
            (0, _) => "No matches".into(),
            (count, Some(at)) => format!("{} of {}{more}", grouped(at + 1), grouped(count)),
            (1, None) => "1 match".into(),
            (count, None) => format!("{}{more} matches", grouped(count)),
        }
    }

    fn key(&mut self, key: &ViewKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.bytes.len().checked_sub(1) else {
            return;
        };
        let at = self.cursor;
        let page = ROW_BYTES * 16;
        let to = match key {
            ViewKey::Left => at.saturating_sub(1),
            ViewKey::Right => at + 1,
            ViewKey::Up => at.checked_sub(ROW_BYTES).unwrap_or(at),
            ViewKey::Down if at + ROW_BYTES <= last => at + ROW_BYTES,
            ViewKey::PageUp => at.saturating_sub(page),
            ViewKey::PageDown => at + page,
            ViewKey::Home => at - at % ROW_BYTES,
            ViewKey::End => at - at % ROW_BYTES + ROW_BYTES - 1,
            ViewKey::First => 0,
            ViewKey::Last => last,
            ViewKey::Find => {
                let focus = self.query.focus_handle(cx);
                window.focus(&focus, cx);
                return;
            }
            _ => return,
        };
        self.go_to(to, ScrollStrategy::Nearest, cx);
    }

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Div> {
        let theme = Theme::of(window, cx);
        let marked = self.current.map(|at| self.found[at]);
        let marked = marked.map_or(0..0, |at| at..at + self.needle_len);
        range
            .map(|row| {
                let start = row * ROW_BYTES;
                let cell = |at: usize, text: String, wide: f32, cx: &mut Context<Self>| {
                    div()
                        .id(("byte", at * 2 + usize::from(wide < 12.)))
                        .w(px(wide))
                        .flex_none()
                        .text_center()
                        .when(marked.contains(&at), |this| {
                            this.bg(theme.warn.opacity(0.35))
                        })
                        .when(at == self.cursor, |this| {
                            this.bg(theme.accent).text_color(theme.on_accent)
                        })
                        .child(text)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let focus = this.focus.clone();
                            window.focus(&focus, cx);
                            this.go_to(at, ScrollStrategy::Nearest, cx);
                        }))
                };
                let here = start..(start + ROW_BYTES).min(self.bytes.len());
                div()
                    .h(theme.row_height())
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w(px(86.))
                            .flex_none()
                            .text_color(theme.muted)
                            .child(offset_label(start)),
                    )
                    .child(
                        div()
                            .w(px(24. * ROW_BYTES as f32 + 12.))
                            .flex_none()
                            .flex()
                            .children(
                                here.clone()
                                    .map(|at| cell(at, format!("{:02X}", self.bytes[at]), 24., cx)),
                            ),
                    )
                    .children(here.map(|at| cell(at, ascii(self.bytes[at]).to_string(), 9., cx)))
            })
            .collect()
    }

    fn draw_inspector(&self, theme: &Theme) -> impl IntoElement {
        let at = self.cursor;
        let cell = |text: String| div().w(px(190.)).flex_none().truncate().child(text);
        let past = || "Past the end".to_string();
        let words = format!(
            "Offset 0x{} ({}), byte 0x{:02X}",
            offset_label(at),
            grouped(at),
            self.bytes[at]
        );
        div()
            .id("hex-inspector")
            .debug_selector(|| "hex-inspector".into())
            .role(Role::Group)
            .aria_label(words.clone())
            .flex_none()
            .p(px(8.))
            .border_t_1()
            .border_color(theme.border)
            .font_family(CODE_FONT)
            .text_size(TEXT_META)
            .child(words)
            .child(
                div()
                    .flex()
                    .text_color(theme.muted)
                    .child(div().w(px(70.)).child("Type"))
                    .child(cell("Little-endian".into()))
                    .child(cell("Big-endian".into())),
            )
            .children(inspect(&self.bytes, at).into_iter().map(|it| {
                div()
                    .flex()
                    .child(div().w(px(70.)).text_color(theme.muted).child(it.label))
                    .child(cell(it.little.unwrap_or_else(past)))
                    .child(cell(it.big.unwrap_or_else(past)))
            }))
    }
}

impl Render for HexView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let typed = !self.offset.read(cx).text().trim().is_empty();
        let bad = typed && self.typed_offset(cx).is_none();
        let go = if typed && !bad {
            button("hex-go", "Go", Tone::Neutral, &theme)
                .on_click(cx.listener(|this, _, _, cx| this.jump(cx)))
        } else {
            disabled_button("hex-go", "Go", "type an offset in this file", &theme)
        };
        let kind = |id: &'static str, label: &'static str, hex: bool, cx: &mut Context<Self>| {
            segment(id, label, self.as_hex == hex, &theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.as_hex = hex;
                    let hint = if hex {
                        "Find bytes, such as 4D 5A"
                    } else {
                        "Find text"
                    };
                    this.query
                        .update(cx, |query, cx| query.set_placeholder(hint, cx));
                    this.search(cx);
                },
            ))
        };
        let kinds = segments("hex-kind", "Search as", &theme)
            .child(kind("hex-as-hex", "Hex", true, cx))
            .child(kind("hex-as-text", "Text", false, cx));
        let status = self.status(cx);
        let bar = toolbar(&theme)
            .flex_wrap()
            .child(div().w(px(160.)).child(self.offset.clone()))
            .child(go)
            .when(bad, |this| {
                this.child(caption("Not an offset in this file", &theme))
            })
            .child(div().w(px(200.)).child(self.query.clone()))
            .child(kinds)
            .child(
                icon_button("hex-previous", Icon::ChevronUp, "Previous match", &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
            )
            .child(
                icon_button("hex-next", Icon::ChevronDown, "Next match", &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
            )
            .child(
                div()
                    .id("hex-status")
                    .debug_selector(|| "hex-status".into())
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .child(caption(status, &theme)),
            );
        let body = div().size_full().flex().flex_col().min_h_0().child(bar);
        if self.bytes.is_empty() {
            return body
                .child(empty("hex-empty", "This file is empty.", "", &theme))
                .into_any_element();
        }
        let rows = self.bytes.len().div_ceil(ROW_BYTES);
        body.child(
            div()
                .id("hex-grid")
                .debug_selector(|| "hex-grid".into())
                .key_context("FilesView")
                .track_focus(&self.focus)
                .on_action(cx.listener(Self::key))
                .role(Role::Grid)
                .aria_label(format!("Bytes of {}", self.name))
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .px(px(10.))
                .font_family(CODE_FONT)
                .text_size(TEXT_META)
                .child(
                    uniform_list("hex-rows", rows, cx.processor(Self::draw_rows))
                        .track_scroll(&self.scroll)
                        .flex_1(),
                ),
        )
        .child(self.draw_inspector(&theme))
        .into_any_element()
    }
}
