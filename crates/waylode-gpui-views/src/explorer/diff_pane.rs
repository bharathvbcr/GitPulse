// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Side-by-side change since HEAD.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, App, Context, FocusHandle, Focusable,
    HighlightStyle, Pixels, Role, ScrollEvent, ScrollStrategy, SharedString, StyledText, Task,
    UniformListScrollHandle, Window,
};
use waylode_explorer::split_diff::{SplitDiff, SplitRowKind, WordDiff};

use super::backend::{ExplorerBackend, FileChange};
use super::code_line::{CodeLine, Gutter, FONT_SIZE, LINE_HEIGHT};
use super::editor::number_line;
use super::text::{text_runs, Decoration, DrawnLine, CODE_FONT};
use super::theme::Palette;
use super::ui::{banner, button, placeholder};

#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_explorer, no_json)]
pub enum DiffCommand {
    NextChange,
    PreviousChange,
}

/// One patch: what is staged, or what is not.
struct Section {
    title: SharedString,
    diff: SplitDiff,
    truncated: Option<String>,
    /// Changed words per row, filled as rows come into view.
    words: Vec<Option<WordDiff>>,
}

#[derive(Clone, Copy)]
enum Line {
    Title(usize),
    Row(usize, usize),
}

enum State {
    Loading,
    Failed(String),
    Ready(Vec<Section>),
}

pub struct DiffPane {
    path: String,
    backend: Arc<dyn ExplorerBackend>,
    state: State,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Both sides scroll sideways together.
    shift: Pixels,
    /// The change last jumped to, as a line of the list.
    current: Option<usize>,
    load: Option<Task<()>>,
}

fn sections(change: FileChange) -> Vec<Section> {
    let sides = [
        ("Staged changes", change.staged),
        ("Unstaged changes", change.unstaged),
    ];
    sides
        .into_iter()
        .filter(|(_, patch)| !patch.text.is_empty() || patch.truncated.is_some())
        .map(|(title, patch)| {
            let diff = SplitDiff::parse(patch.text);
            Section {
                title: title.into(),
                words: vec![None; diff.rows().len()],
                diff,
                truncated: patch.truncated,
            }
        })
        .collect()
}

impl DiffPane {
    pub fn new(
        path: impl Into<String>,
        backend: Arc<dyn ExplorerBackend>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            path: path.into(),
            backend,
            state: State::Loading,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            shift: Pixels::ZERO,
            current: None,
            load: None,
        };
        this.reload(cx);
        this
    }

    /// Asks again. What is shown stays until the answer is in, and a newer
    /// request drops an older one.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (backend, path) = (self.backend.clone(), self.path.clone());
        self.load = Some(cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move { backend.change_since_head(&path).map(sections) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.state = match answer {
                    Ok(sections) => State::Ready(sections),
                    Err(message) => State::Failed(message),
                };
                this.current = None;
                cx.notify();
            });
        }));
    }

    fn sections(&self) -> &[Section] {
        match &self.state {
            State::Ready(sections) => sections,
            _ => &[],
        }
    }

    /// Titles only tell two patches apart; a single one needs none.
    fn title_lines(&self) -> usize {
        usize::from(self.sections().len() > 1)
    }

    pub fn line_count(&self) -> usize {
        let titles = self.title_lines();
        self.sections()
            .iter()
            .map(|section| section.diff.rows().len() + titles)
            .sum()
    }

    fn line(&self, mut index: usize) -> Option<Line> {
        let titles = self.title_lines();
        for (at, section) in self.sections().iter().enumerate() {
            let rows = section.diff.rows().len();
            if index < titles {
                return Some(Line::Title(at));
            }
            if index < rows + titles {
                return Some(Line::Row(at, index - titles));
            }
            index -= rows + titles;
        }
        None
    }

    /// The first list line of a section's rows.
    fn section_start(&self, section: usize) -> usize {
        let titles = self.title_lines();
        self.sections()[..section]
            .iter()
            .map(|section| section.diff.rows().len() + titles)
            .sum::<usize>()
            + titles
    }

    /// The list line of the change after or before the current one.
    fn find_change(&self, forward: bool) -> Option<usize> {
        let count = self.sections().len();
        let (section, row) = match self.current.and_then(|line| self.line(line)) {
            Some(Line::Row(section, row)) => (section, Some(row)),
            _ if forward => (0, None),
            _ => return None,
        };
        if let Some(row) = row {
            if let Some(row) = self.sections()[section].diff.next_change(row, forward) {
                return Some(self.section_start(section) + row);
            }
        }
        // On to the first or last change of a neighbouring section.
        let first_change = |at: usize| {
            let rows = self.sections()[at].diff.rows();
            let mut found = rows.iter().position(|row| row.kind.is_change());
            while let (false, Some(row)) = (forward, found) {
                match self.sections()[at].diff.next_change(row, true) {
                    Some(next) if next > row => found = Some(next),
                    _ => break,
                }
            }
            found.map(|row| self.section_start(at) + row)
        };
        if forward {
            let from = if row.is_some() { section + 1 } else { section };
            (from..count).find_map(first_change)
        } else {
            (0..section).rev().find_map(first_change)
        }
    }

    fn run(&mut self, command: &DiffCommand, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(line) = self.find_change(*command == DiffCommand::NextChange) {
            self.current = Some(line);
            self.scroll.scroll_to_item(line, ScrollStrategy::Center);
            cx.notify();
        }
    }

    pub fn current_change(&self) -> Option<usize> {
        self.current
    }

    /// Finds the changed words of the rows about to be drawn. A frame has a
    /// budget; what it leaves out is asked for again in the next one.
    fn find_words(&mut self, range: Range<usize>, window: &mut Window) {
        let mut wanted: Vec<(usize, Range<usize>)> = Vec::new();
        for line in range {
            if let Some(Line::Row(section, row)) = self.line(line) {
                if self.sections()[section].words[row].is_some() {
                    continue;
                }
                match wanted.last_mut() {
                    Some((at, rows)) if *at == section => rows.end = row + 1,
                    _ => wanted.push((section, row..row + 1)),
                }
            }
        }
        let State::Ready(sections) = &mut self.state else {
            return;
        };
        for (at, rows) in wanted {
            let section = &mut sections[at];
            let found = section.diff.word_diffs(rows.clone());
            let progressed = !found.rows.is_empty();
            for (row, words) in found.rows {
                section.words[row] = Some(words);
            }
            if found.skipped > 0 && progressed {
                window.request_animation_frame();
            } else {
                for words in &mut section.words[rows] {
                    words.get_or_insert_with(|| WordDiff {
                        left: Vec::new(),
                        right: Vec::new(),
                    });
                }
            }
        }
    }

    fn draw(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.find_words(range.clone(), window);
        let palette = Palette::of(window);
        range
            .filter_map(|line| Some((line, self.line(line)?)))
            .map(|(at, line)| match line {
                Line::Title(section) => div()
                    .h(LINE_HEIGHT)
                    .px(px(10.))
                    .bg(palette.surface)
                    .text_color(palette.text)
                    .child(self.sections()[section].title.clone())
                    .into_any_element(),
                Line::Row(section, row) => {
                    self.draw_row(section, row, self.current == Some(at), &palette, window, cx)
                }
            })
            .collect()
    }

    fn draw_row(
        &self,
        section: usize,
        row: usize,
        current: bool,
        palette: &Palette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> AnyElement {
        let section = &self.sections()[section];
        let split = section.diff.rows()[row];
        let widest = section
            .diff
            .lines()
            .iter()
            .rev()
            .find_map(|line| line.new_no.or(line.old_no))
            .unwrap_or(0);
        let gutter = FONT_SIZE * 0.62 * widest.to_string().len().max(3) as f32 + px(12.);
        if split.kind.is_span() {
            let text = split
                .left
                .or(split.right)
                .map_or("", |line| section.diff.raw(line));
            let drawn = DrawnLine::new(text).text;
            let style = HighlightStyle::color(if split.kind == SplitRowKind::HunkHeader {
                palette.info
            } else {
                palette.muted
            });
            let length = drawn.len();
            return div()
                .h(LINE_HEIGHT)
                .px(px(10.))
                .bg(palette.surface)
                .overflow_hidden()
                .whitespace_nowrap()
                .child(StyledText::new(drawn).with_highlights([(0..length, style)]))
                .into_any_element();
        }
        let words = section.words[row].as_ref();
        let side = |line: Option<usize>, new_side: bool| {
            let Some(at) = line else {
                return div().flex_1().h(LINE_HEIGHT).bg(palette.surface);
            };
            let source = &section.diff.lines()[at];
            let changed = split.kind != SplitRowKind::Context;
            let (line_tint, word_tint) = if new_side {
                (palette.added, palette.added_word)
            } else {
                (palette.removed, palette.removed_word)
            };
            let decoration = Decoration {
                tinted: words
                    .map(|words| {
                        if new_side {
                            words.right.clone()
                        } else {
                            words.left.clone()
                        }
                    })
                    .unwrap_or_default(),
                tint: Some(word_tint),
                ..Decoration::default()
            };
            let mut drawn = DrawnLine::new(section.diff.text(at));
            if source.no_newline {
                drawn.text.push_str("  (no newline at end of file)");
            }
            let runs = text_runs(&drawn, &[], &decoration, palette);
            let shaped =
                window
                    .text_system()
                    .shape_line(drawn.text.clone().into(), FONT_SIZE, &runs, None);
            let number = if new_side {
                source.new_no
            } else {
                source.old_no
            };
            div().flex_1().min_w_0().overflow_hidden().child(CodeLine {
                gutter: Some(Gutter {
                    number: number_line(number.unwrap_or(0) as usize, palette.muted, window),
                    width: gutter,
                    strip: None,
                    strip_width: Pixels::ZERO,
                    finding: None,
                    background: palette.bg,
                }),
                background: changed.then_some(line_tint),
                shift: self.shift,
                fill: true,
                ..CodeLine::new(shaped)
            })
        };
        div()
            .h(LINE_HEIGHT)
            .w_full()
            .flex()
            .when(current, |this| this.bg(palette.selection))
            .child(side(split.left, false))
            .child(div().w(px(1.)).flex_none().h_full().bg(palette.border))
            .child(side(split.right, true))
            .into_any_element()
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(LINE_HEIGHT).x;
        if delta == Pixels::ZERO {
            return;
        }
        let longest = self
            .sections()
            .iter()
            .flat_map(|section| {
                section
                    .diff
                    .lines()
                    .iter()
                    .enumerate()
                    .map(move |l| (section, l.0))
            })
            .map(|(section, line)| section.diff.text(line).len())
            .max()
            .unwrap_or(0)
            .min(super::text::MAX_DRAWN_LINE_BYTES);
        let limit = FONT_SIZE * 0.62 * longest as f32;
        self.shift = (self.shift - delta).clamp(Pixels::ZERO, limit);
        cx.notify();
    }
}

impl Focusable for DiffPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let count = self.line_count();
        let (added, removed) = self
            .sections()
            .iter()
            .flat_map(|section| section.diff.files())
            .fold((0, 0), |(added, removed), file| {
                (added + file.added, removed + file.removed)
            });
        let truncated: Vec<SharedString> = self
            .sections()
            .iter()
            .filter_map(|section| {
                let reason = section.truncated.as_ref()?;
                Some(format!("{} are cut short: {reason}", section.title).into())
            })
            .collect();
        let body = match &self.state {
            State::Loading => placeholder("Loading changes\u{2026}", &palette).into_any_element(),
            State::Failed(message) => {
                placeholder(format!("Could not read the changes. {message}"), &palette)
                    .into_any_element()
            }
            State::Ready(_) if count == 0 => {
                placeholder("No changes since the last commit.", &palette).into_any_element()
            }
            State::Ready(_) => uniform_list("diff-lines", count, cx.processor(Self::draw))
                .track_scroll(&self.scroll)
                .flex_1()
                .font_family(CODE_FONT)
                .text_size(FONT_SIZE)
                .line_height(LINE_HEIGHT)
                .into_any_element(),
        };
        div()
            .id("diff-pane")
            .debug_selector(|| "diff-pane".to_string())
            .key_context("ExplorerDiff")
            .track_focus(&self.focus)
            .role(Role::Document)
            .aria_label(format!(
                "Changes in {}: {added} added, {removed} removed",
                self.path
            ))
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(Self::run))
            .on_scroll(cx.listener(Self::on_scroll))
            .when(count > 0, |this| {
                this.child(
                    banner("diff-toolbar", palette.muted, &palette)
                        .child("Before")
                        .child("\u{2192}")
                        .child("After")
                        .child(div().text_color(palette.ok).child(format!("+{added}")))
                        .child(
                            div()
                                .text_color(palette.danger)
                                .child(format!("\u{2212}{removed}")),
                        )
                        .child(div().flex_1())
                        .child(
                            button("diff-previous", "Previous change", &palette).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.run(&DiffCommand::PreviousChange, window, cx);
                                }),
                            ),
                        )
                        .child(
                            button("diff-next", "Next change", &palette).on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.run(&DiffCommand::NextChange, window, cx);
                                },
                            )),
                        ),
                )
            })
            .children(truncated.into_iter().map(|message| {
                banner("diff-truncated", palette.warn, &palette)
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .child(message)
            }))
            .child(body)
    }
}
