// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Markdown as native elements: comments, messages, notes and files.
//!
//! [`parse`] makes plain blocks once, when the text changes; [`render`] draws
//! them in each frame. HTML in the text is shown as its source, never run, and
//! a picture is a link: nothing is fetched because a text was opened.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnyElement, App, FontStyle, FontWeight, HighlightStyle, InteractiveText,
    Role, SharedString, StrikethroughStyle, StyledText, UnderlineStyle, Window,
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::theme::{Theme, CODE_FONT, TEXT_BODY, TEXT_HEAD, TEXT_LARGE, TEXT_TITLE};

/// Text longer than this is cut, and the document says so.
pub const MAX_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub struck: bool,
    pub code: bool,
}

/// Text on one or more lines, with what differs from plain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inline {
    pub text: String,
    pub styles: Vec<(Range<usize>, Style)>,
    pub links: Vec<(Range<usize>, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// `Some` for a task.
    pub done: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading(usize, Inline),
    Paragraph(Inline),
    Code {
        language: String,
        text: String,
    },
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Table {
        align: Vec<Side>,
        rows: Vec<Vec<Inline>>,
    },
    Rule,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Side {
    #[default]
    Left,
    Middle,
    Right,
}

/// What an open block is collecting.
enum Open {
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List(Option<u64>, Vec<Item>),
    Item(Option<bool>, Vec<Block>),
    Table(Vec<Side>, Vec<Vec<Inline>>),
}

#[derive(Default)]
struct Builder {
    open: Vec<Open>,
    inline: Inline,
    style: Style,
    link: Vec<(usize, String)>,
    code: Option<(String, String)>,
}

impl Builder {
    fn push(&mut self, block: Block) {
        match self.open.last_mut() {
            Some(Open::Root(list) | Open::Quote(list) | Open::Item(_, list)) => list.push(block),
            // Nothing but items and rows belongs directly in these.
            Some(Open::List(..) | Open::Table(..)) | None => {}
        }
    }

    /// Ends the words collected so far. Words directly in a list item have no
    /// paragraph of their own.
    fn flush(&mut self) -> Inline {
        self.link.clear();
        std::mem::take(&mut self.inline)
    }

    fn flush_paragraph(&mut self) {
        if !self.inline.text.trim().is_empty() {
            let inline = self.flush();
            self.push(Block::Paragraph(inline));
        } else {
            self.flush();
        }
    }

    fn text(&mut self, text: &str) {
        if let Some((_, code)) = &mut self.code {
            code.push_str(text);
            return;
        }
        let start = self.inline.text.len();
        self.inline.text.push_str(text);
        if self.style != Style::default() {
            let range = start..self.inline.text.len();
            self.inline.styles.push((range, self.style));
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::BlockQuote(_) => {
                self.flush_paragraph();
                self.open.push(Open::Quote(Vec::new()));
            }
            Tag::CodeBlock(kind) => {
                self.flush_paragraph();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((language, String::new()));
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.open.push(Open::List(start, Vec::new()));
            }
            Tag::Item => self.open.push(Open::Item(None, Vec::new())),
            Tag::Table(align) => {
                let side = |align: &Alignment| match align {
                    Alignment::Center => Side::Middle,
                    Alignment::Right => Side::Right,
                    Alignment::Left | Alignment::None => Side::Left,
                };
                let align = align.iter().map(side).collect();
                self.open.push(Open::Table(align, Vec::new()));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(Open::Table(_, rows)) = self.open.last_mut() {
                    rows.push(Vec::new());
                }
            }
            Tag::Emphasis => self.style.italic = true,
            Tag::Strong => self.style.bold = true,
            Tag::Strikethrough => self.style.struck = true,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                let at = self.inline.text.len();
                self.link.push((at, dest_url.to_string()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush_paragraph(),
            TagEnd::Heading(level) => {
                let inline = self.flush();
                let level = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                self.push(Block::Heading(level, inline));
            }
            TagEnd::CodeBlock => {
                if let Some((language, mut text)) = self.code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.push(Block::Code { language, text });
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush_paragraph();
                if let Some(Open::Quote(list)) = self.open.pop() {
                    self.push(Block::Quote(list));
                }
            }
            TagEnd::Item => {
                self.flush_paragraph();
                if let Some(Open::Item(done, blocks)) = self.open.pop() {
                    if let Some(Open::List(_, items)) = self.open.last_mut() {
                        items.push(Item { done, blocks });
                    }
                }
            }
            TagEnd::List(_) => {
                if let Some(Open::List(start, items)) = self.open.pop() {
                    self.push(Block::List { start, items });
                }
            }
            TagEnd::TableCell => {
                let inline = self.flush();
                if let Some(Open::Table(_, rows)) = self.open.last_mut() {
                    if let Some(row) = rows.last_mut() {
                        row.push(inline);
                    }
                }
            }
            TagEnd::Table => {
                if let Some(Open::Table(align, rows)) = self.open.pop() {
                    self.push(Block::Table { align, rows });
                }
            }
            TagEnd::Emphasis => self.style.italic = false,
            TagEnd::Strong => self.style.bold = false,
            TagEnd::Strikethrough => self.style.struck = false,
            TagEnd::Link | TagEnd::Image => {
                if let Some((from, url)) = self.link.pop() {
                    if self.inline.text.len() == from {
                        self.inline.text.push_str(&url);
                    }
                    let range = from..self.inline.text.len();
                    self.inline.links.push((range, url));
                }
            }
            _ => {}
        }
    }
}

/// The blocks of a text, and whether it was cut at [`MAX_BYTES`].
pub fn parse(text: &str) -> (Vec<Block>, bool) {
    let mut end = text.len().min(MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut builder = Builder {
        open: vec![Open::Root(Vec::new())],
        ..Builder::default()
    };
    for event in Parser::new_ext(&text[..end], options) {
        match event {
            Event::Start(tag) => builder.start(tag),
            Event::End(tag) => builder.end(tag),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => builder.text(&text),
            Event::Code(text) => {
                builder.style.code = true;
                builder.text(&text);
                builder.style.code = false;
            }
            Event::SoftBreak => builder.text(" "),
            Event::HardBreak => builder.text("\n"),
            Event::Rule => builder.push(Block::Rule),
            Event::TaskListMarker(done) => {
                if let Some(Open::Item(state, _)) = builder.open.last_mut() {
                    *state = Some(done);
                }
            }
            _ => {}
        }
    }
    builder.flush_paragraph();
    let blocks = match builder.open.into_iter().next() {
        Some(Open::Root(blocks)) => blocks,
        _ => Vec::new(),
    };
    (blocks, end < text.len())
}

/// Runs when a link is pressed, with its address.
pub type OnLink = Rc<dyn Fn(&str, &mut Window, &mut App)>;

struct Drawing<'a> {
    id: SharedString,
    theme: &'a Theme,
    on_link: OnLink,
    next: usize,
}

impl Drawing<'_> {
    fn inline(&mut self, inline: &Inline) -> AnyElement {
        self.next += 1;
        let mut marks: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        // Styles and links overlap, and a run has one style: cut at every edge.
        let mut edges: Vec<usize> = vec![0, inline.text.len()];
        for range in inline
            .styles
            .iter()
            .map(|(range, _)| range)
            .chain(inline.links.iter().map(|(range, _)| range))
        {
            edges.extend([range.start, range.end]);
        }
        edges.sort_unstable();
        edges.dedup();
        for pair in edges.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let covers = |range: &Range<usize>| range.start <= from && to <= range.end;
            let style = inline.styles.iter().find(|(range, _)| covers(range));
            let style = style.map(|(_, style)| *style).unwrap_or_default();
            let linked = inline.links.iter().any(|(range, _)| covers(range));
            if style == Style::default() && !linked {
                continue;
            }
            let mark = HighlightStyle {
                color: linked.then_some(self.theme.accent),
                font_weight: style.bold.then_some(FontWeight::BOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                background_color: style.code.then_some(self.theme.hover),
                underline: linked.then_some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(self.theme.accent.opacity(0.5)),
                    wavy: false,
                }),
                strikethrough: style.struck.then_some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                }),
                ..HighlightStyle::default()
            };
            marks.push((from..to, mark));
        }
        let code: Vec<(Range<usize>, SharedString)> = inline
            .styles
            .iter()
            .filter(|(_, style)| style.code)
            .map(|(range, _)| (range.clone(), CODE_FONT.into()))
            .collect();
        let text = StyledText::new(inline.text.clone())
            .with_highlights(marks)
            .with_font_family_overrides(code);
        if inline.links.is_empty() {
            return text.into_any_element();
        }
        let (ranges, urls): (Vec<_>, Vec<_>) = inline.links.iter().cloned().unzip();
        let on_link = self.on_link.clone();
        InteractiveText::new(
            SharedString::from(format!("{}-{}", self.id, self.next)),
            text,
        )
        .on_click(ranges, move |at, window, cx| on_link(&urls[at], window, cx))
        .into_any_element()
    }

    fn blocks(&mut self, blocks: &[Block]) -> Vec<AnyElement> {
        blocks.iter().map(|block| self.block(block)).collect()
    }

    fn block(&mut self, block: &Block) -> AnyElement {
        let theme = *self.theme;
        match block {
            Block::Heading(level, inline) => {
                let id = SharedString::from(format!("{}-h{}", self.id, self.next));
                div()
                    .id(id)
                    .role(Role::Heading)
                    .aria_level(*level)
                    .aria_label(inline.text.clone())
                    .mt(px(6.))
                    .text_size(match level {
                        1 => TEXT_LARGE,
                        2 => TEXT_HEAD,
                        3 => TEXT_TITLE,
                        _ => TEXT_BODY,
                    })
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.inline(inline))
                    .into_any_element()
            }
            Block::Paragraph(inline) => div().child(self.inline(inline)).into_any_element(),
            Block::Code { language, text } => {
                self.next += 1;
                let id = SharedString::from(format!("{}-code{}", self.id, self.next));
                let lines = text.split('\n').map(|line| {
                    let line = if line.is_empty() { " " } else { line };
                    div()
                        .whitespace_nowrap()
                        .child(SharedString::from(line.replace('\t', "    ")))
                });
                div()
                    .id(id)
                    .role(Role::Code)
                    .aria_label(if language.is_empty() {
                        text.clone()
                    } else {
                        format!("{language}: {text}")
                    })
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .p(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.bg)
                    .font_family(CODE_FONT)
                    .children(lines)
                    .into_any_element()
            }
            Block::Quote(blocks) => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pl(px(10.))
                .border_l_2()
                .border_color(theme.border)
                .text_color(theme.muted)
                .children(self.blocks(blocks))
                .into_any_element(),
            Block::List { start, items } => {
                let drawn = items.iter().enumerate().map(|(at, item)| {
                    let mark = match (item.done, start) {
                        (Some(true), _) => "\u{2611}".to_string(),
                        (Some(false), _) => "\u{2610}".to_string(),
                        (None, Some(first)) => format!("{}.", first + at as u64),
                        (None, None) => "\u{2022}".to_string(),
                    };
                    div()
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(14.))
                                .text_right()
                                .text_color(theme.muted)
                                .child(mark),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.))
                                .children(self.blocks(&item.blocks)),
                        )
                });
                let drawn: Vec<_> = drawn.collect();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .children(drawn)
                    .into_any_element()
            }
            Block::Table { align, rows } => {
                let drawn: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .map(|(at, row)| {
                        let cells: Vec<_> = row
                            .iter()
                            .enumerate()
                            .map(|(column, cell)| {
                                let side = align.get(column).copied().unwrap_or_default();
                                div()
                                    .flex_1()
                                    .min_w(px(60.))
                                    .px(px(8.))
                                    .py(px(3.))
                                    .when(side == Side::Middle, |this| this.text_center())
                                    .when(side == Side::Right, |this| this.text_right())
                                    .child(self.inline(cell))
                            })
                            .collect();
                        div()
                            .flex()
                            .when(at == 0, |this| {
                                this.font_weight(FontWeight::SEMIBOLD).bg(theme.hover)
                            })
                            .when(at > 0, |this| this.border_t_1().border_color(theme.border))
                            .children(cells)
                    })
                    .collect();
                div()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .children(drawn)
                    .into_any_element()
            }
            Block::Rule => div()
                .h(px(1.))
                .my(px(4.))
                .bg(theme.border)
                .into_any_element(),
        }
    }
}

/// Draws parsed blocks. `id` must be unique in the window; `on_link` decides
/// what to do with an address, which is somebody else's text.
pub fn render(
    id: impl Into<SharedString>,
    blocks: &[Block],
    theme: &Theme,
    on_link: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> gpui::Div {
    let mut drawing = Drawing {
        id: id.into(),
        theme,
        on_link: Rc::new(on_link),
        next: 0,
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .min_w_0()
        .children(drawing.blocks(blocks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Block {
        let (mut blocks, cut) = parse(text);
        assert!(!cut && blocks.len() == 1, "{blocks:?}");
        blocks.remove(0)
    }

    #[test]
    fn words_keep_their_styles_and_links() {
        let Block::Paragraph(inline) = one("a **b** `c` [d](https://e.f)") else {
            panic!("a paragraph");
        };
        assert_eq!(inline.text, "a b c d");
        assert_eq!(inline.styles.len(), 2);
        assert!(inline.styles[0].1.bold && inline.styles[1].1.code);
        assert_eq!(inline.links, [(6..7, "https://e.f".to_string())]);
    }

    #[test]
    fn lists_nest_and_tasks_keep_their_state() {
        let Block::List { start, items } = one("1. one\n   - [x] in\n   - [ ] out\n2. two") else {
            panic!("a list");
        };
        assert_eq!((start, items.len()), (Some(1), 2));
        let Block::List { items: inner, .. } = &items[0].blocks[1] else {
            panic!("a list inside {items:?}");
        };
        assert_eq!(inner[0].done, Some(true));
        assert_eq!(inner[1].done, Some(false));
    }

    #[test]
    fn html_is_text() {
        let Block::Paragraph(inline) = one("<script>alert(1)</script>") else {
            panic!("a paragraph");
        };
        assert!(inline.text.contains("<script>"));
    }

    #[test]
    fn tables_and_code_keep_their_shape() {
        let Block::Table { align, rows } = one("|a|b|\n|-|-:|\n|1|2|") else {
            panic!("a table");
        };
        assert_eq!(align, [Side::Left, Side::Right]);
        assert_eq!((rows.len(), rows[1][1].text.as_str()), (2, "2"));
        let code = one("```rust ignore\nfn a() {}\n\n```");
        let (language, text) = ("rust".to_string(), "fn a() {}\n".to_string());
        assert_eq!(code, Block::Code { language, text });
    }

    #[test]
    fn a_long_text_is_cut_and_says_so() {
        let (_, cut) = parse(&"\u{e9}".repeat(MAX_BYTES));
        assert!(cut);
    }
}
