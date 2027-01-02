// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The conflicts of one file with their choices, and the file they make. The
//! working tree and a proposal both edit through this.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    actions, div, prelude::*, px, uniform_list, AnyElement, App, Context, Div, Entity, FontWeight,
    HighlightStyle, Hsla, KeyDownEvent, ListHorizontalSizingBehavior, Role, ScrollStrategy,
    SharedString, Stateful, StyledText, Subscription, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, code, disclosure, icon_button, meter, notice, row_id, segment,
    tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{icon, Icon, Load, TextField, TextFieldEvent, Theme};

use super::compare::{rows, Marked};
use super::model::{chunks, next_conflict, resolution_label, unresolved, Choice};
use crate::backend::Host;
use crate::text::{count, head};
use crate::ui::{button_if, copy, on_press, Asks};
use crate::wire::{ConflictChunk, ConflictDocument, FileSegment};

actions!(
    work,
    [
        NextConflict,
        PreviousConflict,
        NextOpen,
        PreviousOpen,
        Save,
        UndoChoice,
        RedoChoice
    ]
);

pub const KEYS: &str = "WorkConflicts";
const LINE: f32 = 18.;
/// A longer line is cut on screen: laying it out costs all of it.
const MAX_SHOWN: usize = 4000;

pub fn bind_keys(cx: &mut App) {
    waylode_gpui_views::kit::bind(
        cx,
        KEYS,
        vec![
            ("alt-down", Box::new(NextConflict)),
            ("alt-up", Box::new(PreviousConflict)),
            ("alt-shift-down", Box::new(NextOpen)),
            ("alt-shift-up", Box::new(PreviousOpen)),
            ("secondary-s", Box::new(Save)),
            ("secondary-z", Box::new(UndoChoice)),
            ("secondary-shift-z", Box::new(RedoChoice)),
        ],
    );
}

/// Text by lines, of which only those in sight are drawn.
pub struct Source {
    pub text: String,
    lines: Vec<SharedString>,
    longest: usize,
    is_cut: bool,
}

impl Source {
    pub fn new(text: String) -> Arc<Self> {
        let body = text.strip_suffix('\n').unwrap_or(&text);
        let mut is_cut = false;
        let lines: Vec<SharedString> = body
            .split('\n')
            .map(|line| {
                let line = line.strip_suffix('\r').unwrap_or(line);
                let shown = if line.len() > MAX_SHOWN {
                    head(line, MAX_SHOWN)
                } else {
                    line.into()
                };
                is_cut |= shown.len() < line.len();
                shown.replace('\t', "    ").into()
            })
            .collect();
        let longest = (0..lines.len())
            .max_by_key(|at| lines[*at].len())
            .unwrap_or(0);
        Arc::new(Self {
            text,
            lines,
            longest,
            is_cut,
        })
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }
}

/// `source` in a box of at most `most` pixels. The arrow keys scroll it.
pub fn source_view(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    source: &Arc<Source>,
    most: f32,
    window: &mut Window,
    cx: &mut App,
    theme: &Theme,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let handle = window.use_keyed_state(id.clone(), cx, |_, _| UniformListScrollHandle::new());
    let handle = handle.read(cx).clone();
    let (lines, last) = (source.clone(), source.line_count().saturating_sub(1));
    let room = (source.line_count() as f32 * LINE + 2.).min(most);
    let ink = theme.muted;
    let digits = source.line_count().to_string().len() as f32;
    let list = uniform_list(
        SharedString::from(format!("{id}-lines")),
        source.line_count(),
        move |range: Range<usize>, _, _| {
            let row = |at: usize| {
                div()
                    .flex()
                    .h(px(LINE))
                    .child(number(Some(at), digits, ink))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .pr(px(12.))
                            .child(lines.lines[at].clone()),
                    )
            };
            range.map(row).collect::<Vec<_>>()
        },
    )
    .with_width_from_item(Some(source.longest))
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .track_scroll(&handle)
    .size_full();
    let over = theme.accent;
    let name = id.clone();
    div()
        .id(id)
        .debug_selector(move || name.to_string())
        .role(Role::Group)
        .aria_label(label.into())
        .tab_index(0)
        .border_1()
        .border_color(theme.border)
        .focus_visible(move |style| style.border_color(over))
        .rounded(px(5.))
        .overflow_hidden()
        .h(px(room))
        .w_full()
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .line_height(px(LINE))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            let at = handle.logical_scroll_top_index();
            let page = (room / LINE) as usize;
            let to = match event.keystroke.key.as_str() {
                "down" => at + 1,
                "up" => at.saturating_sub(1),
                "pagedown" => at + page,
                "pageup" => at.saturating_sub(page),
                "home" => 0,
                "end" => last,
                _ => return,
            };
            handle.scroll_to_item_strict(to.min(last), ScrollStrategy::Top);
            cx.stop_propagation();
            window.refresh();
        })
        .child(list)
}

fn number(at: Option<usize>, digits: f32, ink: Hsla) -> Div {
    let text = at.map_or(String::new(), |at| (at + 1).to_string());
    let width = px(digits.max(2.) * 8. + 14.);
    div()
        .w(width)
        .flex_none()
        .pr(px(10.))
        .text_right()
        .text_color(ink)
        .child(text)
}

/// What is open in the list of conflicts.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Context,
    Ancestor,
    Custom,
}

type Rows = Rc<Vec<(Marked, Marked)>>;

/// How a conflict is compared: by word, or as two long texts.
#[derive(Clone)]
enum Compared {
    Words(Rows),
    Plain(Arc<Source>, Arc<Source>),
}

#[derive(Default)]
pub struct Blocks {
    document: Option<ConflictDocument>,
    custom: BTreeMap<usize, String>,
    pub active: Option<usize>,
    toggled: HashSet<(Part, usize)>,
    fields: HashMap<usize, (Entity<TextField>, Subscription)>,
    compared: HashMap<usize, Compared>,
    sources: HashMap<(Part, usize), Arc<Source>>,
    pub preview: Load<Arc<Source>>,
    turn: Turn,
    /// The result takes the whole page.
    pub expanded: bool,
}

/// What a view around the conflicts does with them.
pub trait Edits: Asks {
    fn blocks(&mut self) -> &mut Blocks;
    fn host(&self) -> &Host;
    /// Why nothing may be chosen now.
    fn locked(&self) -> Option<&'static str>;
    fn choose(&mut self, at: usize, choice: Choice, window: &mut Window, cx: &mut Context<Self>);
    fn write(&mut self, at: usize, text: String, window: &mut Window, cx: &mut Context<Self>);
    fn resolve_all(
        &mut self,
        choice: Choice,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    /// Scrolls to one segment of the document.
    fn reveal(&mut self, segment: usize, cx: &mut Context<Self>);
}

impl Blocks {
    /// Shows another file. Nothing that was open stays open.
    pub fn show(&mut self, document: Option<ConflictDocument>) {
        self.turn.next();
        *self = Self {
            turn: std::mem::take(&mut self.turn),
            document,
            ..Default::default()
        };
        let choices = self.choices();
        let open = choices
            .iter()
            .position(|choice| *choice == Choice::Unresolved);
        self.active = open.or((!choices.is_empty()).then_some(0));
    }

    /// Takes the choices of the same file, for instance after an undo.
    pub fn set(&mut self, choices: &[Choice], custom: &BTreeMap<usize, String>, cx: &mut App) {
        for segment in self
            .document
            .iter_mut()
            .flat_map(|document| &mut document.segments)
        {
            if let FileSegment::Conflict(chunk) = segment {
                chunk.resolution = choices.get(chunk.chunk_index).cloned().unwrap_or_default();
            }
        }
        self.custom.clone_from(custom);
        for (at, (field, _)) in &self.fields {
            let text = custom
                .get(at)
                .map_or(String::new(), |text| text.replace("\r\n", "\n"));
            if field.read(cx).text() != text {
                field.update(cx, |field, cx| field.set_text(&text, cx));
            }
        }
    }

    pub fn document(&self) -> Option<&ConflictDocument> {
        self.document.as_ref()
    }

    pub fn choices(&self) -> Vec<Choice> {
        let all = self.document.iter().flat_map(chunks);
        all.map(|chunk| chunk.resolution.clone()).collect()
    }

    /// The segments that are drawn: an empty stretch between conflicts is not.
    pub fn segments(&self) -> Vec<usize> {
        let all = self
            .document
            .iter()
            .flat_map(|document| &document.segments)
            .enumerate();
        let seen =
            all.filter(|(_, one)| !matches!(one, FileSegment::Normal(text) if text.is_empty()));
        seen.map(|(at, _)| at).collect()
    }

    fn segment_of(&self, chunk: usize) -> Option<usize> {
        self.document
            .as_ref()?
            .segments
            .iter()
            .position(|one| matches!(one, FileSegment::Conflict(c) if c.chunk_index == chunk))
    }

    fn is_open(&self, part: Part, at: usize) -> bool {
        self.toggled.contains(&(part, at))
    }

    fn compared(&mut self, chunk: &ConflictChunk) -> Compared {
        let made = self.compared.entry(chunk.chunk_index).or_insert_with(|| {
            match rows(&chunk.ours_content, &chunk.theirs_content) {
                Some(rows) => Compared::Words(Rc::new(rows)),
                None => Compared::Plain(
                    Source::new(chunk.ours_content.clone()),
                    Source::new(chunk.theirs_content.clone()),
                ),
            }
        });
        made.clone()
    }

    fn source(&mut self, part: Part, at: usize, text: &str) -> Arc<Source> {
        let made = self.sources.entry((part, at));
        made.or_insert_with(|| Source::new(text.to_string()))
            .clone()
    }

    pub fn result(&mut self, text: String) {
        self.turn.next();
        self.preview = Load::Ready(Source::new(text));
    }

    pub fn no_result(&mut self) {
        self.turn.next();
        self.preview = Load::Idle;
    }
}

/// Asks the host for the file that the choices make. While somebody types it
/// waits for a pause first.
pub fn read_preview<V: Edits>(view: &mut V, typing: bool, window: &Window, cx: &mut Context<V>) {
    let backend = view.host().backend.clone();
    let blocks = view.blocks();
    let turn = blocks.turn.next();
    let Some(document) = blocks.document.clone() else {
        blocks.preview = Load::Idle;
        return;
    };
    blocks.preview = Load::Loading { last: None };
    cx.spawn_in(window, async move |this, cx| {
        if typing {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let current = this.update(cx, |view: &mut V, _| view.blocks().turn.is_current(turn));
            if !current.unwrap_or(false) {
                return;
            }
        }
        let read = cx
            .background_spawn(async move { backend.preview_conflict(&document).map(Source::new) });
        let answer = read.await;
        // An error here means that the view is gone.
        let _ = this.update(cx, |view, cx| {
            let blocks = view.blocks();
            if blocks.turn.is_current(turn) {
                blocks.preview.finish(answer);
                cx.notify();
            }
        });
    })
    .detach();
    cx.notify();
}

pub fn jump<V: Edits>(view: &mut V, forward: bool, open_only: bool, cx: &mut Context<V>) {
    let blocks = view.blocks();
    let to = next_conflict(&blocks.choices(), blocks.active, forward, open_only);
    let Some(to) = to else {
        return;
    };
    blocks.active = Some(to);
    blocks.expanded = false;
    if let Some(segment) = blocks.segment_of(to) {
        view.reveal(segment, cx);
    }
    cx.notify();
}

/// How far the file is, the way between its conflicts, and the history.
pub fn progress_bar<V: Edits>(
    view: &mut V,
    (can_undo, can_redo): (bool, bool),
    menu: impl Fn(&mut V, &gpui::ClickEvent, &mut Window, &mut Context<V>) + 'static,
    travel: fn(&mut V, bool, &mut Window, &mut Context<V>),
    theme: &Theme,
    cx: &mut Context<V>,
) -> Div {
    let locked = view.locked();
    let choices = view.blocks().choices();
    let (total, left) = (choices.len(), unresolved(&choices));
    let part = (total - left) as f32 / total.max(1) as f32;
    let none = (total == 0).then_some("This file has no conflict blocks.");
    let all_done = (left == 0).then_some("Every conflict has a choice.");
    let tone = if left == 0 { Tone::Ok } else { Tone::Primary };
    let go = |forward: bool, open: bool, cx: &mut Context<V>| {
        on_press(cx, move |view: &mut V, _, _, cx| {
            jump(view, forward, open, cx)
        })
    };
    let arrow =
        |id: &'static str, shape, label: &'static str, forward: bool, cx: &mut Context<V>| {
            match none {
                Some(_) => div().into_any_element(),
                None => icon_button(id, shape, label, theme)
                    .on_click(go(forward, false, cx))
                    .into_any_element(),
            }
        };
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .id("conflict-progress")
                .debug_selector(|| "conflict-progress".into())
                .role(Role::Status)
                .text_size(TEXT_META)
                .child(format!("{} / {total} resolved", total - left)),
        )
        .child(div().w(px(90.)).child(meter(
            "conflict-meter",
            "Conflicts resolved in this file",
            part,
            tone,
            theme,
        )))
        .child(arrow(
            "conflict-previous",
            Icon::ChevronUp,
            "Previous conflict",
            false,
            cx,
        ))
        .child(arrow(
            "conflict-next",
            Icon::ChevronDown,
            "Next conflict",
            true,
            cx,
        ))
        .child(button_if(
            "conflict-next-open",
            format!("Next unresolved {left}"),
            Tone::Neutral,
            all_done,
            theme,
            go(true, true, cx),
        ))
        .children(
            [
                ("conflict-undo", "Undo", false, can_undo),
                ("conflict-redo", "Redo", true, can_redo),
            ]
            .map(|(id, label, again, can)| {
                let blocked = locked.or((!can).then_some("There is nothing to go back to."));
                let press = cx.listener(move |view: &mut V, _: &gpui::ClickEvent, window, cx| {
                    travel(view, again, window, cx);
                });
                button_if(id, label, Tone::Neutral, blocked, theme, press)
            }),
        )
        .child(button_if(
            "conflict-all",
            "Resolve all\u{2026}",
            Tone::Neutral,
            locked.or(none),
            theme,
            cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                menu(view, event, window, cx)
            }),
        ))
}

/// What "Resolve all" offers for the blocks of one file.
pub fn all_choices() -> [(&'static str, Choice, bool); 5] {
    [
        ("Accept all current (ours)", Choice::AcceptOurs, false),
        ("Accept all incoming (theirs)", Choice::AcceptTheirs, false),
        ("Reset all choices", Choice::Unresolved, false),
        (
            "Replace every choice with current",
            Choice::AcceptOurs,
            true,
        ),
        (
            "Replace every choice with incoming",
            Choice::AcceptTheirs,
            true,
        ),
    ]
}

pub fn draw_segment<V: Edits>(
    view: &mut V,
    at: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::of(window, cx);
    let segment = view
        .blocks()
        .document
        .as_ref()
        .and_then(|d| d.segments.get(at))
        .cloned();
    match segment {
        Some(FileSegment::Conflict(chunk)) => draw_conflict(view, &chunk, &theme, window, cx),
        Some(FileSegment::Normal(text)) => {
            let blocks = view.blocks();
            let open = blocks.is_open(Part::Context, at);
            let label = format!(
                "Unchanged context \u{b7} {}",
                count(text.split('\n').count(), "line")
            );
            let source = open.then(|| blocks.source(Part::Context, at, &text));
            let id = row_id("conflict-context", at);
            let head =
                disclosure(id.clone(), label, open, &theme).on_click(toggle(Part::Context, at, cx));
            let text = source.map(|source| {
                source_view(
                    format!("{id}-text"),
                    "Unchanged context",
                    &source,
                    300.,
                    window,
                    cx,
                    &theme,
                )
            });
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(head)
                .children(text)
                .into_any_element()
        }
        None => div().into_any_element(),
    }
}

fn toggle<V: Edits>(
    part: Part,
    at: usize,
    cx: &mut Context<V>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static + use<V> {
    on_press(cx, move |view: &mut V, _, _, cx| {
        let toggled = &mut view.blocks().toggled;
        if !toggled.remove(&(part, at)) {
            toggled.insert((part, at));
        }
        cx.notify();
    })
}

fn draw_conflict<V: Edits>(
    view: &mut V,
    chunk: &ConflictChunk,
    theme: &Theme,
    window: &mut Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let at = chunk.chunk_index;
    let locked = view.locked();
    let is_open = chunk.resolution == Choice::Unresolved;
    let is_active = view.blocks().active == Some(at);
    let pick = |choice: Choice, cx: &mut Context<V>| {
        on_press(cx, move |view: &mut V, _, window, cx| {
            view.blocks().active = Some(at);
            view.choose(at, choice.clone(), window, cx);
        })
    };
    let reset = (!is_open && locked.is_none()).then(|| {
        let label = format!("Reset conflict {}", at + 1);
        icon_button(row_id("conflict-reset", at), Icon::RotateCcw, label, theme)
            .on_click(pick(Choice::Unresolved, cx))
    });
    let tone = if is_open { Tone::Warn } else { Tone::Ok };
    let title = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Conflict {}", at + 1)),
        )
        .child(
            caption(
                format!("Lines {}\u{2013}{}", chunk.start_line, chunk.end_line),
                theme,
            )
            .flex_1(),
        )
        .child(chip(resolution_label(&chunk.resolution), tone, theme))
        .children(reset);

    let compared = view.blocks().compared(chunk);
    let sides = [true, false].map(|ours| {
        let (who, label, lone, both) = if ours {
            (
                "Current \u{b7} ours",
                &chunk.ours_label,
                Choice::AcceptOurs,
                Choice::AcceptBothOursFirst,
            )
        } else {
            (
                "Incoming \u{b7} theirs",
                &chunk.theirs_label,
                Choice::AcceptTheirs,
                Choice::AcceptBothTheirsFirst,
            )
        };
        let side = if ours { "ours" } else { "theirs" };
        let ink = if ours { theme.accent } else { theme.info };
        let label = match label.as_str() {
            "" if ours => "HEAD",
            "" => "Incoming",
            label => label,
        };
        let actions = [
            (format!("conflict-{side}"), format!("Accept {side}"), lone),
            (
                format!("conflict-both-{side}"),
                format!("Both ({side} first)"),
                both,
            ),
        ]
        .map(|(id, label, choice)| {
            let id = row_id(&id, at);
            let on = chunk.resolution == choice;
            match locked {
                Some(why) => button_if(id, label, Tone::Neutral, Some(why), theme, |_, _, _| {}),
                None => toggle_chip(id, label, on, theme).on_click(pick(choice, cx)),
            }
        });
        let head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .text_color(ink)
                    .font_weight(FontWeight::MEDIUM)
                    .child(who),
            )
            .child(
                code(label.to_string())
                    .text_size(TEXT_MICRO)
                    .text_color(theme.muted)
                    .truncate(),
            );
        let actions = div().flex().flex_wrap().gap(px(5.)).children(actions);
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .flex_1()
            .min_w_0()
            .child(head)
            .child(actions)
    });
    let body = match compared {
        Compared::Words(rows) => draw_rows(chunk, &rows, theme),
        Compared::Plain(ours, theirs) => {
            let pane = |id: &str,
                        label: &str,
                        source: &Arc<Source>,
                        window: &mut Window,
                        cx: &mut Context<V>| {
                let note = format!("Complete plain text \u{b7} {}. Word highlighting is limited to smaller blocks.", count(source.line_count(), "line"));
                div()
                    .flex_1()
                    .min_w_0()
                    .child(source_view(
                        row_id(id, at),
                        label.to_string(),
                        source,
                        320.,
                        window,
                        cx,
                        theme,
                    ))
                    .child(caption(note, theme))
            };
            div()
                .flex()
                .gap(px(8.))
                .child(pane(
                    "conflict-ours-text",
                    "Current conflict source",
                    &ours,
                    window,
                    cx,
                ))
                .child(pane(
                    "conflict-theirs-text",
                    "Incoming conflict source",
                    &theirs,
                    window,
                    cx,
                ))
        }
    };

    let ancestor = chunk
        .base_content
        .as_ref()
        .or(chunk.stage_base.as_ref())
        .map(|text| {
            let blocks = view.blocks();
            let open = blocks.is_open(Part::Ancestor, at);
            let source =
                (open && !text.is_empty()).then(|| blocks.source(Part::Ancestor, at, text));
            div()
                .child(
                    disclosure(
                        row_id("conflict-ancestor", at),
                        "Common ancestor",
                        open,
                        theme,
                    )
                    .on_click(toggle(Part::Ancestor, at, cx)),
                )
                .when(open && text.is_empty(), |this| {
                    this.child(caption("(Empty ancestor)", theme))
                })
                .children(source.map(|source| {
                    let id = row_id("conflict-ancestor-text", at);
                    source_view(id, "Common ancestor", &source, 300., window, cx, theme)
                }))
        });

    let is_custom = matches!(chunk.resolution, Choice::Custom(_));
    let open = is_custom || view.blocks().is_open(Part::Custom, at);
    let custom = open.then(|| {
        let field = custom_field(view, chunk, window, cx);
        field.update(cx, |field, cx| field.set_read_only(locked.is_some(), cx));
        div().flex().flex_col().gap(px(5.)).child(field).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    caption(
                        "Empty content removes this block. Reset clears your choice.",
                        theme,
                    )
                    .flex_1(),
                )
                .child(button_if(
                    row_id("conflict-empty", at),
                    "Use empty resolution",
                    Tone::Neutral,
                    locked,
                    theme,
                    pick(Choice::Custom(String::new()), cx),
                )),
        )
    });
    let custom_head = disclosure(
        row_id("conflict-custom", at),
        "Custom resolution \u{b7} write the exact replacement",
        open,
        theme,
    );
    // With a custom choice the text is the choice, so it stays in sight.
    let custom_head = custom_head.when(!is_custom, |this| {
        this.on_click(toggle(Part::Custom, at, cx))
    });

    let name = row_id("conflict", at);
    card(theme)
        .id(name.clone())
        .debug_selector(move || name.to_string())
        .role(Role::Group)
        .aria_label(format!("Conflict {}", at + 1))
        .when(is_active, |this| this.border_color(theme.accent))
        .child(title)
        .child(div().flex().gap(px(8.)).children(sides))
        .child(body)
        .children(ancestor)
        .child(custom_head)
        .children(custom)
        .into_any_element()
}

/// Both sides line by line. A line wraps in its half, so both stay in step.
fn draw_rows(chunk: &ConflictChunk, rows: &Rows, theme: &Theme) -> Div {
    let counts = [
        (chunk.ours_content.as_str(), chunk.ours_crlf.len()),
        (chunk.theirs_content.as_str(), chunk.theirs_crlf.len()),
    ]
    .map(|(text, ends)| {
        if text.is_empty() && ends == 0 {
            0
        } else {
            text.split('\n').count()
        }
    });
    let inks = [theme.accent, theme.info];
    let digits = rows.len().to_string().len() as f32;
    let cell = |side: usize, at: usize, line: &Marked| {
        let ink = inks[side];
        let style = HighlightStyle {
            background_color: Some(ink.opacity(0.25)),
            ..Default::default()
        };
        let text = if at == 0 && counts[side] == 0 {
            div()
                .text_color(theme.muted)
                .child("(No content on this side)")
        } else {
            let marks = line.changed.iter().map(|range| (range.clone(), style));
            div().child(StyledText::new(line.text.clone()).with_highlights(marks))
        };
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .bg(ink.opacity(0.05))
            .child(number(
                (at < counts[side]).then_some(at),
                digits,
                theme.muted,
            ))
            .child(text.flex_1().min_w_0().pr(px(8.)))
    };
    div()
        .flex()
        .flex_col()
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .line_height(px(LINE))
        .children(rows.iter().enumerate().map(|(at, (ours, theirs))| {
            div()
                .flex()
                .gap(px(8.))
                .min_h(px(LINE))
                .child(cell(0, at, ours))
                .child(cell(1, at, theirs))
        }))
}

fn custom_field<V: Edits>(
    view: &mut V,
    chunk: &ConflictChunk,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<TextField> {
    let at = chunk.chunk_index;
    if let Some((field, _)) = view.blocks().fields.get(&at) {
        return field.clone();
    }
    let text = match view.blocks().custom.get(&at) {
        Some(text) => text.clone(),
        None => match &chunk.resolution {
            Choice::Custom(text) => text.clone(),
            _ => String::new(),
        },
    };
    let field = cx.new(|cx| {
        TextField::new(
            row_id("conflict-custom-text", at),
            format!("Custom resolution for conflict {}", at + 1),
            cx,
        )
        .placeholder("Type the exact content this conflict should resolve to\u{2026}")
        .multiline(4, 16)
        .monospace()
        .with_text(&text)
    });
    let listen = cx.subscribe_in(&field, window, move |view, field, event, window, cx| {
        if matches!(event, TextFieldEvent::Changed) {
            let text = field.read(cx).text();
            view.blocks().active = Some(at);
            view.write(at, text, window, cx);
        }
    });
    view.blocks().fields.insert(at, (field.clone(), listen));
    field
}

/// What is said around the result.
pub struct ResultNote {
    pub eyebrow: &'static str,
    pub title: String,
    pub about: String,
    pub left: String,
    pub right: String,
    /// Said for a result without text.
    pub empty: String,
}

pub fn result_pane<V: Edits>(
    view: &mut V,
    note: ResultNote,
    height: f32,
    retry: fn(&mut V, &mut Window, &mut Context<V>),
    window: &mut Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let theme = Theme::of(window, cx);
    let blocks = view.blocks();
    let expanded = blocks.expanded;
    let source = match &blocks.preview {
        Load::Ready(source) => Some(source.clone()),
        _ => None,
    };
    let text = match &blocks.preview {
        Load::Idle => None,
        Load::Loading { .. } => {
            Some(caption("Updating preview\u{2026}", &theme).into_any_element())
        }
        Load::Failed { message, .. } => {
            let text = format!("Couldn't update the preview. {message}");
            let again = button("result-retry", "Try again", Tone::Neutral, &theme)
                .on_click(cx.listener(move |view, _, window, cx| retry(view, window, cx)));
            let said = notice("result-failed", text, Tone::Danger, &theme);
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(said)
                    .child(again)
                    .into_any_element(),
            )
        }
        Load::Ready(source) if source.text.is_empty() => {
            let text = caption(note.empty.clone(), &theme);
            Some(
                text.id("result-empty")
                    .debug_selector(|| "result-empty".into())
                    .into_any_element(),
            )
        }
        Load::Ready(source) => {
            let source = source.clone();
            let view = source_view(
                "result-text",
                "Resolved file content",
                &source,
                height,
                window,
                cx,
                &theme,
            );
            Some(view.into_any_element())
        }
    };
    let cut = source.as_ref().is_some_and(|source| source.is_cut);
    card(&theme)
        .id("result")
        .debug_selector(|| "result".into())
        .role(Role::Region)
        .aria_label(note.title.clone())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon(Icon::FileText, px(14.), theme.muted))
                .child(caption(note.eyebrow, &theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(note.title),
                )
                .children(
                    source
                        .filter(|source| !source.text.is_empty())
                        .map(|source| {
                            icon_button("result-copy", Icon::Copy, "Copy the result", &theme)
                                .on_click(move |_, _, cx| copy(&source.text, cx))
                        }),
                )
                .child({
                    let (label, why) = if expanded {
                        ("Split view", "Show the conflicts again")
                    } else {
                        ("Expand", "Show only the result")
                    };
                    segment("result-expand", label, expanded, &theme)
                        .tooltip(tip(why))
                        .on_click(cx.listener(|view: &mut V, _, _, cx| {
                            let blocks = view.blocks();
                            blocks.expanded = !blocks.expanded;
                            cx.notify();
                        }))
                }),
        )
        .child(caption(note.about, &theme))
        .children(text)
        .when(cut, |this| {
            this.child(caption(
                "Very long lines are cut here. Copy the result for all of it.",
                &theme,
            ))
        })
        .child(
            div()
                .flex()
                .justify_between()
                .gap(px(8.))
                .child(caption(note.left, &theme))
                .child(caption(note.right, &theme)),
        )
        .into_any_element()
}
