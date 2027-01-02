// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parts every view of this crate draws with.

use std::cell::Cell;
use std::ops::Range;

use gpui::{
    prelude::*, px, Context, Entity, FontWeight, HighlightStyle, ListState, SharedString,
    StyledText, UnderlineStyle, Window,
};
use waylode_gpui_views::explorer::text::DrawnLine;
use waylode_gpui_views::explorer::theme::TokenKind;
use waylode_gpui_views::kit::{Dialog, DialogAnswer, DialogSpec, Theme};

use crate::model::Question;

/// What is marked on a line of code, in bytes of the line.
#[derive(Default)]
pub struct Marks<'a> {
    pub colours: &'a [(Range<usize>, TokenKind)],
    /// The words that changed, when the line has a counterpart.
    pub words: Vec<Range<usize>>,
    pub added: bool,
    /// Where the search matched, and whether it is the current match.
    pub matches: Vec<(Range<usize>, bool)>,
    pub link: bool,
}

/// A line of code as it is drawn.
pub fn code_text(body: &str, marks: &Marks, theme: &Theme) -> (StyledText, DrawnLine) {
    let body = body.strip_suffix('\r').unwrap_or(body);
    let line = DrawnLine::new(body);
    let drawn = |range: &Range<usize>| {
        let range = line.to_drawn(range.start)..line.to_drawn(range.end);
        let fits = range.start < range.end
            && line.text.is_char_boundary(range.start)
            && line.text.is_char_boundary(range.end);
        fits.then_some(range)
    };
    let (ground, ink) = if marks.added {
        (theme.added_word, theme.ok)
    } else {
        (theme.removed_word, theme.danger)
    };
    let colours = marks.colours.iter().filter_map(|(range, kind)| {
        let style = HighlightStyle {
            color: Some(theme.token(*kind)),
            ..HighlightStyle::default()
        };
        Some((drawn(range)?, style))
    });
    let words = marks.words.iter().filter_map(|range| {
        let style = HighlightStyle {
            background_color: Some(ground),
            font_weight: Some(FontWeight::SEMIBOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(ink),
                wavy: false,
            }),
            ..HighlightStyle::default()
        };
        Some((drawn(range)?, style))
    });
    let matches = marks.matches.iter().filter_map(|(range, current)| {
        let style = HighlightStyle {
            background_color: Some(theme.warn.opacity(if *current { 1. } else { 0.3 })),
            color: current.then_some(theme.bg),
            ..HighlightStyle::default()
        };
        Some((drawn(range)?, style))
    });
    let all: Vec<_> = colours.chain(words).chain(matches).collect();
    // Later styles win where they overlap.
    let text = StyledText::new(SharedString::from(line.text.clone()))
        .with_highlights(gpui::combine_highlights(all, []));
    (text, line)
}

/// Draws a changed list again without losing the place in it: only the rows
/// that differ are measured anew.
pub fn resplice<T: PartialEq>(state: &ListState, old: &[T], new: &[T]) {
    if state.item_count() != old.len() {
        state.reset(new.len());
        return;
    }
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let rest = old.len().min(new.len()) - head;
    let tail = old.iter().rev().zip(new.iter().rev());
    let tail = tail.take(rest).take_while(|(a, b)| a == b).count();
    if old.len() != new.len() || head < new.len() {
        state.splice(head..old.len() - tail, new.len() - tail - head);
    }
}

/// Asks the question; the answer comes to `then` when it is yes. The caller
/// keeps the dialog and draws it last.
pub fn ask<V: 'static>(
    question: Question,
    window: &mut Window,
    cx: &mut Context<V>,
    close: fn(&mut V),
    then: impl FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Entity<Dialog> {
    let mut spec = DialogSpec::confirm(question.title, question.message, question.confirm);
    if question.destructive {
        spec = spec.destructive();
    }
    let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
    let then = Cell::new(Some(then));
    cx.subscribe_in(&dialog, window, move |this, _, answer, window, cx| {
        close(this);
        if let (DialogAnswer::Confirmed(_), Some(then)) = (answer, then.take()) {
            then(this, window, cx);
        }
        cx.notify();
    })
    .detach();
    dialog
}

pub use waylode_gpui_views::kit::drag::{keep_focus, Slider};
