// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A whole patch, file under file, with comments between its lines. Ported
//! from `UnifiedPatchView.svelte`; a pull request or a checkpoint shows one.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, list, prelude::*, px, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, KeyDownEvent, ListAlignment, ListState, MouseButton, MouseMoveEvent, Role,
    SharedString, Window,
};
use waylode_gpui_views::explorer::backend::HighlightSpan;
use waylode_gpui_views::explorer::text::{colours_by_line, LineColours};
use waylode_gpui_views::explorer::theme::TokenKind;
use waylode_gpui_views::kit::format::{bytes, plural};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, disabled_button, disclosure, empty, icon_button, notice, Tone,
};
use waylode_gpui_views::kit::{Dialog, Icon, Prefs, TextField, TextFieldEvent, Theme};

use super::parts::{ask, code_text, keep_focus, resplice, Marks};
use crate::backend::ChangesBackend;
use crate::model::document::language_key;
use crate::model::drafts::{draft_key, Drafts};
use crate::model::review_comments::{NewComment, ReviewComment, Side};
use crate::model::unified_patch::{
    format_line_range, line_number, line_range, range_snippet, split_unified_patch, PatchFile,
    PatchFileStatus, PatchLine, PatchLineKind,
};
use crate::model::Question;

type CodeRows = Vec<Option<(usize, usize)>>;

const FIRST_LINES: usize = 400;
const MORE_LINES: usize = 400;
const MAX_LINES: usize = 2_000;

/// What a [`PatchView`] shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Patch {
    pub text: String,
    /// The files, when the host has them already; else `text` is split.
    pub files: Option<Vec<PatchFile>>,
    pub truncated: bool,
    /// Something in it was taken out because it looked like a secret.
    pub redacted: bool,
    pub total_bytes: Option<u64>,
    /// Said when there is no textual change.
    pub empty: &'static str,
    /// All files are open at first when there are no more than this.
    pub open_up_to: usize,
    /// What drafts and comments belong to. Without one no comment can be made.
    pub comment_scope: Option<String>,
}

impl Default for Patch {
    fn default() -> Self {
        Self {
            text: String::new(),
            files: None,
            truncated: false,
            redacted: false,
            total_bytes: None,
            empty: "No textual changes in this diff.",
            open_up_to: 6,
            comment_scope: None,
        }
    }
}

/// How much of one file the host has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileState {
    pub missing: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub truncated: bool,
    pub total_bytes: Option<u64>,
}

/// Where a review conversation stands. The host draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchThread {
    pub id: String,
    pub path: String,
    pub old_side: bool,
    pub line: Option<u32>,
    pub outdated: bool,
    pub resolved: bool,
}

/// Draws a conversation; the flag asks for its place as well.
pub type DrawThread = Rc<dyn Fn(&PatchThread, bool, &mut Window, &mut App) -> AnyElement>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatchEvent {
    Comment(NewComment),
    RemoveComment(String),
    Viewed {
        path: String,
        on: bool,
    },
    /// The diff of this file is wanted.
    Load(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Unplaced,
    Thread { at: usize, placed: bool },
    File(usize),
    Note(usize, &'static str),
    Missing(usize),
    Cut(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    Comment(String),
    Composer,
    More(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Draft {
    file: usize,
    side: Side,
    /// The line the range is drawn from.
    anchor: u32,
    start: u32,
    end: u32,
    snippet: String,
}

struct Drag {
    file: usize,
    side: Side,
    line: u32,
    moved: bool,
}

pub struct PatchView {
    backend: Arc<dyn ChangesBackend>,
    patch: Patch,
    files: Vec<PatchFile>,
    states: HashMap<String, FileState>,
    open: HashMap<usize, bool>,
    limits: HashMap<usize, usize>,
    comments: Vec<ReviewComment>,
    viewed: Option<(HashSet<String>, HashSet<String>)>,
    threads: Vec<PatchThread>,
    draw_thread: Option<DrawThread>,
    unplaced_open: bool,
    colours: HashMap<(usize, usize, usize), LineColours>,
    coloured: HashSet<usize>,
    syntax: bool,
    filter: Entity<TextField>,
    items: Vec<Item>,
    list: ListState,
    drafts: Drafts,
    draft: Option<Draft>,
    note: Entity<TextField>,
    drag: Option<Drag>,
    /// The press that ended a drag is not a click as well.
    dragged: bool,
    dialog: Option<Entity<Dialog>>,
    focus: FocusHandle,
    turn: u64,
}

impl EventEmitter<PatchEvent> for PatchView {}

fn side_of(line: &PatchLine) -> Option<(Side, u32)> {
    let (side, number) = match line.kind {
        PatchLineKind::Del => (Side::Old, line.old_line),
        PatchLineKind::Add => (Side::New, line.new_line),
        PatchLineKind::Context => (Side::Ctx, line.new_line.or(line.old_line)),
        PatchLineKind::Meta => return None,
    };
    Some((side, number.filter(|number| *number > 0)?))
}

impl PatchView {
    pub fn new(
        backend: Arc<dyn ChangesBackend>,
        prefs: Arc<dyn Prefs>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        keep_focus(window, cx);
        let filter = cx.new(|cx| {
            TextField::new("patch-filter", "Filter changed files", cx).placeholder("Filter files…")
        });
        let note = cx.new(|cx| {
            TextField::new("patch-note", "Review note", cx)
                .placeholder("Write a review comment…")
                .multiline(2, 8)
        });
        cx.subscribe_in(&filter, window, |this, _, event, _, cx| {
            if *event == TextFieldEvent::Changed {
                this.lay_out(cx);
            }
        })
        .detach();
        cx.subscribe_in(&note, window, |this, _, event, window, cx| match event {
            TextFieldEvent::Changed => this.keep_draft(cx),
            TextFieldEvent::Submitted => this.submit(window, cx),
            _ => {}
        })
        .detach();
        Self {
            backend,
            patch: Patch::default(),
            files: Vec::new(),
            states: HashMap::new(),
            open: HashMap::new(),
            limits: HashMap::new(),
            comments: Vec::new(),
            viewed: None,
            threads: Vec::new(),
            draw_thread: None,
            unplaced_open: true,
            colours: HashMap::new(),
            coloured: HashSet::new(),
            syntax: true,
            filter,
            items: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            drafts: Drafts::open(prefs),
            draft: None,
            note,
            drag: None,
            dragged: false,
            dialog: None,
            focus: cx.focus_handle(),
            turn: 0,
        }
    }

    /// Shows another patch. Folding starts again unless the host names the
    /// files itself, because then it fills them in one by one.
    pub fn set_patch(&mut self, patch: Patch, cx: &mut Context<Self>) {
        if patch == self.patch {
            return;
        }
        if patch.comment_scope != self.patch.comment_scope {
            self.draft = None;
            self.note.update(cx, |note, cx| note.set_text("", cx));
        }
        self.files = match &patch.files {
            Some(files) => files.clone(),
            None => split_unified_patch(&patch.text),
        };
        if patch.files.is_none() {
            self.open.clear();
            self.limits.clear();
            self.filter.update(cx, |filter, cx| filter.set_text("", cx));
        }
        self.patch = patch;
        self.turn += 1;
        self.colours.clear();
        self.coloured.clear();
        self.lay_out(cx);
    }

    pub fn set_file_states(&mut self, states: HashMap<String, FileState>, cx: &mut Context<Self>) {
        self.states = states;
        self.lay_out(cx);
    }

    pub fn set_comments(&mut self, comments: Vec<ReviewComment>, cx: &mut Context<Self>) {
        self.comments = comments;
        self.lay_out(cx);
    }

    /// The files marked viewed, and those that changed after they were.
    pub fn set_viewed(
        &mut self,
        viewed: HashSet<String>,
        changed: HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        self.viewed = Some((viewed, changed));
        self.lay_out(cx);
    }

    pub fn set_threads(
        &mut self,
        threads: Vec<PatchThread>,
        draw: DrawThread,
        cx: &mut Context<Self>,
    ) {
        self.threads = threads;
        self.draw_thread = Some(draw);
        self.lay_out(cx);
    }

    pub fn set_syntax(&mut self, on: bool, cx: &mut Context<Self>) {
        self.syntax = on;
        self.lay_out(cx);
    }

    fn is_viewed(&self, path: &str) -> bool {
        self.viewed
            .as_ref()
            .is_some_and(|(viewed, _)| viewed.contains(path))
    }

    fn is_open(&self, file: usize) -> bool {
        if let Some(open) = self.open.get(&file) {
            return *open;
        }
        let path = &self.files[file].path;
        !self.is_viewed(path) && (self.files.len() <= self.patch.open_up_to || file < 2)
    }

    fn limit(&self, file: usize) -> usize {
        self.limits
            .get(&file)
            .copied()
            .unwrap_or(FIRST_LINES)
            .min(MAX_LINES)
    }

    /// Conversations on lines that are drawn, by line, and the rest.
    #[allow(clippy::type_complexity)]
    fn place_threads(&self) -> (HashMap<(usize, usize, usize), Vec<usize>>, Vec<usize>) {
        let mut wanted: HashMap<(&str, bool, u32), Vec<usize>> = HashMap::new();
        let mut rest = Vec::new();
        for (at, thread) in self.threads.iter().enumerate() {
            match thread.line.filter(|_| !thread.outdated) {
                Some(line) => wanted
                    .entry((&thread.path, thread.old_side, line))
                    .or_default()
                    .push(at),
                None => rest.push(at),
            }
        }
        let mut placed: HashMap<_, Vec<usize>> = HashMap::new();
        for (f, file) in self.files.iter().enumerate() {
            if wanted.is_empty() {
                break;
            }
            let mut drawn = 0;
            for (h, hunk) in file.hunks.iter().enumerate() {
                for (l, line) in hunk.lines.iter().enumerate() {
                    drawn += 1;
                    if drawn > self.limit(f) {
                        break;
                    }
                    let old = line.old_line.filter(|_| line.kind != PatchLineKind::Add);
                    let new = line.new_line.filter(|_| line.kind != PatchLineKind::Del);
                    for (old_side, number) in [(true, old), (false, new)] {
                        let Some(number) = number else { continue };
                        if let Some(here) = wanted.remove(&(file.path.as_str(), old_side, number)) {
                            placed.entry((f, h, l)).or_default().extend(here);
                        }
                    }
                }
            }
        }
        rest.extend(wanted.into_values().flatten());
        rest.sort_unstable();
        (placed, rest)
    }

    /// The row the composer stands under: the last one with the range's end.
    fn draft_row(&self) -> Option<(usize, usize, usize)> {
        let draft = self.draft.as_ref()?;
        let hunks = self.files.get(draft.file)?.hunks.iter().enumerate();
        hunks
            .flat_map(|(h, hunk)| {
                hunk.lines
                    .iter()
                    .enumerate()
                    .map(move |(l, line)| (h, l, line))
            })
            .rfind(|(_, _, line)| line_number(line, draft.side) == Some(draft.end))
            .map(|(h, l, _)| (draft.file, h, l))
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).text().trim().to_lowercase();
        let (placed, unplaced) = self.place_threads();
        let draft = self.draft_row();
        let mut items = Vec::new();
        if !unplaced.is_empty() {
            items.push(Item::Unplaced);
            if self.unplaced_open {
                items.extend(unplaced.iter().map(|at| Item::Thread {
                    at: *at,
                    placed: false,
                }));
            }
        }
        let mut wanted = Vec::new();
        for (f, file) in self.files.iter().enumerate() {
            let old = file.old_path.as_deref().unwrap_or_default();
            if ![file.path.as_str(), old]
                .iter()
                .any(|path| path.to_lowercase().contains(&query))
            {
                continue;
            }
            items.push(Item::File(f));
            if !self.is_open(f) {
                continue;
            }
            let state = self.states.get(&file.path);
            if state.is_some_and(|state| state.truncated) {
                items.push(Item::Cut(f));
            }
            if state.is_some_and(|state| state.missing) {
                items.push(Item::Missing(f));
                continue;
            }
            if file.binary {
                items.push(Item::Note(f, "Binary file differs."));
                continue;
            }
            if file.hunks.is_empty() {
                items.push(Item::Note(f, "No line hunks (mode/rename change only)."));
                continue;
            }
            wanted.push(f);
            let limit = self.limit(f);
            let mut drawn = 0;
            for (h, hunk) in file.hunks.iter().enumerate() {
                if drawn >= limit {
                    break;
                }
                items.push(Item::Hunk(f, h));
                for (l, line) in hunk.lines.iter().enumerate().take(limit - drawn) {
                    drawn += 1;
                    items.push(Item::Line(f, h, l));
                    let threads = placed.get(&(f, h, l)).into_iter().flatten();
                    items.extend(threads.map(|at| Item::Thread {
                        at: *at,
                        placed: true,
                    }));
                    if let Some((side, number)) = side_of(line) {
                        items.extend(
                            self.comments
                                .iter()
                                .filter(|comment| {
                                    comment.file_path == file.path
                                        && comment.end_line == number
                                        && comment.side.is_with(side)
                                })
                                .map(|comment| Item::Comment(comment.id.clone())),
                        );
                    }
                    if draft == Some((f, h, l)) {
                        items.push(Item::Composer);
                    }
                }
            }
            if file.line_count() > limit {
                items.push(Item::More(f));
            }
        }
        resplice(&self.list, &self.items, &items);
        self.items = items;
        if self.syntax {
            for file in wanted {
                self.colour(file, cx);
            }
        }
        cx.notify();
    }

    /// Asks for the colours of a file, both sides read whole.
    fn colour(&mut self, file: usize, cx: &mut Context<Self>) {
        if !self.coloured.insert(file) {
            return;
        }
        // The code of each side, and the hunk and line of each of its rows.
        let mut sides: [(String, CodeRows); 2] = Default::default();
        let lines = self.files[file]
            .hunks
            .iter()
            .enumerate()
            .flat_map(|(h, hunk)| {
                hunk.lines
                    .iter()
                    .enumerate()
                    .map(move |(l, line)| ((h, l), line))
            });
        for (at, line) in lines.take(MAX_LINES) {
            let mut put = |side: usize, own: bool| {
                sides[side].0.push_str(&line.text);
                sides[side].0.push('\n');
                sides[side].1.push(own.then_some(at));
            };
            match line.kind {
                PatchLineKind::Del => put(0, true),
                PatchLineKind::Add => put(1, true),
                PatchLineKind::Context => {
                    put(0, false);
                    put(1, true);
                }
                PatchLineKind::Meta => {}
            }
        }
        let backend = self.backend.clone();
        let language = language_key(&self.files[file].path).to_string();
        let read = cx.background_spawn(async move {
            let mut colours = Vec::new();
            for (code, rows) in sides {
                // No answer leaves the code in one colour, which is no loss.
                let Ok(spans) = backend.syntax_highlight(&language, &code) else {
                    continue;
                };
                let spans: Vec<_> = spans
                    .into_iter()
                    .map(|span| HighlightSpan {
                        start: span.start,
                        end: span.end,
                        kind: span.kind,
                    })
                    .collect();
                colours.extend(
                    rows.into_iter()
                        .zip(colours_by_line(&code, &spans))
                        .filter_map(|(at, line)| Some((at?, line))),
                );
            }
            colours
        });
        let turn = self.turn;
        cx.spawn(async move |this, cx| {
            let colours = read.await;
            this.update(cx, |this, cx| {
                if this.turn == turn {
                    this.colours.extend(
                        colours
                            .into_iter()
                            .map(|((h, l), line)| ((file, h, l), line)),
                    );
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn toggle_file(&mut self, file: usize, cx: &mut Context<Self>) {
        let opening = !self.is_open(file);
        self.open.insert(file, opening);
        let path = self.files[file].path.clone();
        let state = self.states.get(&path);
        let ask = state.is_some_and(|s| s.missing && !s.loading && s.error.is_none());
        self.lay_out(cx);
        if opening && ask {
            cx.emit(PatchEvent::Load(path));
        }
    }

    fn toggle_viewed(&mut self, file: usize, cx: &mut Context<Self>) {
        let path = self.files[file].path.clone();
        let on = !self.is_viewed(&path);
        if self.is_open(file) == on {
            self.toggle_file(file, cx);
        }
        cx.emit(PatchEvent::Viewed { path, on });
    }

    fn set_all(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open = (0..self.files.len()).map(|file| (file, open)).collect();
        self.lay_out(cx);
    }

    fn new_comment(&self, draft: &Draft, note: String) -> Option<NewComment> {
        Some(NewComment {
            scope_key: self.patch.comment_scope.clone()?,
            file_path: self.files.get(draft.file)?.path.clone(),
            start_line: draft.start,
            end_line: draft.end,
            side: draft.side,
            snippet: draft.snippet.clone(),
            note,
        })
    }

    fn key_of(&self, draft: &Draft) -> Option<String> {
        self.new_comment(draft, String::new())
            .map(|at| draft_key(&at))
    }

    fn keep_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.draft.as_ref().and_then(|draft| self.key_of(draft)) {
            let text = self.note.read(cx).text();
            // A draft that cannot be kept is still in the field.
            self.drafts.set(&key, &text).ok();
        }
        cx.notify();
    }

    fn forget_draft(&mut self) {
        if let Some(key) = self.draft.as_ref().and_then(|draft| self.key_of(draft)) {
            self.drafts.set(&key, "").ok();
        }
    }

    fn open_draft(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .key_of(&draft)
            .map(|key| self.drafts.get(&key).to_string());
        self.draft = Some(draft);
        let text = text.unwrap_or_default();
        self.note.update(cx, |note, cx| note.set_text(&text, cx));
        window.focus(&self.note.focus_handle(cx), cx);
        self.lay_out(cx);
    }

    /// Moves the other end of the range, keeping what was written.
    fn extend_to(&mut self, line: u32, cx: &mut Context<Self>) {
        let Some(mut draft) = self.draft.clone() else {
            return;
        };
        (draft.start, draft.end) = line_range(draft.anchor, line);
        let lines = self.files[draft.file].lines();
        draft.snippet = range_snippet(lines, draft.side, draft.start, draft.end);
        self.forget_draft();
        self.draft = Some(draft);
        self.keep_draft(cx);
        self.lay_out(cx);
    }

    fn press_comment(
        &mut self,
        at: (usize, usize, usize),
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.dragged) {
            return;
        }
        let (file, h, l) = at;
        let line = &self.files[file].hunks[h].lines[l];
        let Some((side, number)) = side_of(line) else {
            return;
        };
        if let Some(draft) = &self.draft {
            if extend && draft.file == file && draft.side.is_with(side) {
                return self.extend_to(number, cx);
            }
            if (draft.file, draft.start, draft.end) == (file, number, number) && draft.side == side
            {
                return;
            }
        }
        let sign = match line.kind {
            PatchLineKind::Add => '+',
            PatchLineKind::Del => '-',
            _ => ' ',
        };
        let next = Draft {
            file,
            side,
            anchor: number,
            start: number,
            end: number,
            snippet: format!("{sign} {}", line.text),
        };
        let written = self.draft.is_some() && !self.note.read(cx).text().trim().is_empty();
        if !written {
            return self.open_draft(next, window, cx);
        }
        let question = Question {
            title: "Switch review comment?".into(),
            message: "Discard your unsaved comment on the current line to comment on another line?"
                .into(),
            confirm: "Discard and switch".into(),
            destructive: true,
        };
        let close = |this: &mut Self| this.dialog = None;
        self.dialog = Some(ask(question, window, cx, close, move |this, window, cx| {
            this.forget_draft();
            this.open_draft(next, window, cx);
        }));
        cx.notify();
    }

    fn close_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        fn close(this: &mut PatchView, window: &mut Window, cx: &mut Context<PatchView>) {
            this.forget_draft();
            this.draft = None;
            this.note.update(cx, |note, cx| note.set_text("", cx));
            window.focus(&this.focus, cx);
            this.lay_out(cx);
        }
        if self.note.read(cx).text().trim().is_empty() {
            return close(self, window, cx);
        }
        let question = Question {
            title: "Discard review comment?".into(),
            message: "Your unsaved review comment will be discarded.".into(),
            confirm: "Discard comment".into(),
            destructive: true,
        };
        self.dialog = Some(ask(question, window, cx, |this| this.dialog = None, close));
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.note.read(cx).text().trim().to_string();
        let Some(draft) = self.draft.clone().filter(|_| !note.is_empty()) else {
            return;
        };
        let Some(comment) = self.new_comment(&draft, note) else {
            return;
        };
        self.forget_draft();
        self.draft = None;
        self.note.update(cx, |note, cx| note.set_text("", cx));
        window.focus(&self.focus, cx);
        self.lay_out(cx);
        cx.emit(PatchEvent::Comment(comment));
    }

    fn on_move(
        &mut self,
        at: (usize, usize, usize),
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let Some((side, number)) = side_of(&self.files[at.0].hunks[at.1].lines[at.2]) else {
            return;
        };
        let Some(drag) = &mut self.drag else { return };
        if drag.file != at.0 || !drag.side.is_with(side) || (number == drag.line && !drag.moved) {
            return;
        }
        let first = !std::mem::replace(&mut drag.moved, true);
        let (line, side) = (drag.line, drag.side);
        if first {
            self.forget_draft();
            self.draft = Some(Draft {
                file: at.0,
                side,
                anchor: line,
                start: line,
                end: line,
                snippet: String::new(),
            });
        }
        if self.draft.as_ref().is_some_and(|draft| {
            (draft.start, draft.end) != line_range(draft.anchor, number) || draft.snippet.is_empty()
        }) {
            self.extend_to(number, cx);
        }
    }

    fn end_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some_and(|drag| drag.moved) {
            self.dragged = true;
            window.focus(&self.note.focus_handle(cx), cx);
        }
    }

    fn render_item(
        &mut self,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(item) = self.items.get(at).cloned() else {
            return div().into_any_element();
        };
        match item {
            Item::Unplaced => {
                let (_, unplaced) = self.place_threads();
                let open = unplaced
                    .iter()
                    .filter(|at| !self.threads[**at].resolved)
                    .count();
                let label = format!(
                    "{} not on a line shown below ({open} unresolved)",
                    plural(unplaced.len(), "review thread", "review threads")
                );
                disclosure("patch-unplaced", label, self.unplaced_open, &theme)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.unplaced_open = !this.unplaced_open;
                        this.lay_out(cx);
                    }))
                    .into_any_element()
            }
            Item::Thread { at, placed } => {
                let draw = self.draw_thread.clone();
                div()
                    .px(px(12.))
                    .py(px(4.))
                    .children(draw.map(|draw| draw(&self.threads[at], !placed, window, cx)))
                    .into_any_element()
            }
            Item::File(file) => self.render_file(file, &theme, cx).into_any_element(),
            Item::Note(_, text) => div()
                .px(px(12.))
                .py(px(6.))
                .child(caption(text, &theme))
                .into_any_element(),
            Item::Cut(file) => {
                let state = self.states.get(&self.files[file].path);
                let size = state.and_then(|state| state.total_bytes);
                let size = size.map_or(String::new(), |size| {
                    format!(" (total size {})", bytes(size))
                });
                notice(
                    format!("patch-cut-{file}"),
                    format!("This file's diff was cut{size}. Open it on GitHub for the rest."),
                    Tone::Warn,
                    &theme,
                )
                .into_any_element()
            }
            Item::Missing(file) => self.render_missing(file, &theme, cx).into_any_element(),
            Item::Hunk(file, hunk) => div()
                .px(px(10.))
                .font_family(CODE_FONT)
                .text_size(TEXT_META)
                .bg(theme.hover)
                .text_color(theme.muted)
                .child(SharedString::from(
                    self.files[file].hunks[hunk].header.clone(),
                ))
                .into_any_element(),
            Item::Line(f, h, l) => self.render_line((f, h, l), &theme, cx),
            Item::Comment(id) => self.render_comment(&id, &theme, cx).into_any_element(),
            Item::Composer => self.render_composer(&theme, cx).into_any_element(),
            Item::More(file) => {
                let (shown, total) = (self.limit(file), self.files[file].line_count());
                let path = &self.files[file].path;
                let text = format!("Showing first {shown} of {total} lines in {path}");
                let row = div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(5.));
                if shown >= MAX_LINES {
                    let text = format!("{text} (capped at {MAX_LINES} lines)");
                    return row.child(caption(text, &theme)).into_any_element();
                }
                let next = MORE_LINES.min(MAX_LINES - shown).min(total - shown);
                row.child(caption(text, &theme))
                    .child(
                        button(
                            format!("patch-more-{file}"),
                            format!("Show {next} more"),
                            Tone::Neutral,
                            &theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.limits.insert(file, shown + MORE_LINES);
                            this.lay_out(cx);
                        })),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_file(&self, file: usize, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let of = &self.files[file];
        let name = match &of.old_path {
            Some(old) if of.status == PatchFileStatus::Renamed => format!("{old} → {}", of.path),
            _ => of.path.clone(),
        };
        let tone = match of.status {
            PatchFileStatus::Added => Tone::Ok,
            PatchFileStatus::Deleted => Tone::Danger,
            PatchFileStatus::Renamed => Tone::Info,
            _ => Tone::Neutral,
        };
        let notes = self
            .comments
            .iter()
            .filter(|c| c.file_path == of.path)
            .count();
        let threads: Vec<_> = self.threads.iter().filter(|t| t.path == of.path).collect();
        let open = threads.iter().filter(|thread| !thread.resolved).count();
        let changed = self
            .viewed
            .as_ref()
            .is_some_and(|(_, changed)| changed.contains(&of.path));
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(4.))
            .py(px(3.))
            .mt(px(6.))
            .border_1()
            .border_color(theme.border)
            .rounded(px(6.))
            .bg(theme.surface)
            .child(
                disclosure(
                    format!("patch-file-{file}"),
                    name,
                    self.is_open(file),
                    theme,
                )
                .flex_1()
                .min_w_0()
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_file(file, cx))),
            )
            .when(!threads.is_empty(), |this| {
                let tone = if open > 0 { Tone::Warn } else { Tone::Ok };
                this.child(chip(
                    plural(threads.len(), "thread", "threads"),
                    tone,
                    theme,
                ))
            })
            .when(notes > 0, |this| {
                this.child(chip(plural(notes, "note", "notes"), Tone::Info, theme))
            })
            .when(of.status != PatchFileStatus::Modified, |this| {
                this.child(chip(of.status.label(), tone, theme))
            })
            .when(!of.binary, |this| {
                this.child(churn(of.additions as u64, of.deletions as u64, theme))
            })
            .when(changed, |this| {
                this.child(
                    div()
                        .id(SharedString::from(format!("patch-changed-{file}")))
                        .tooltip(waylode_gpui_views::kit::widgets::tip(
                            "This file changed after you marked it viewed",
                        ))
                        .child(chip("changed since", Tone::Warn, theme)),
                )
            })
            .when(self.viewed.is_some(), |this| {
                this.child(
                    checkbox(
                        format!("patch-viewed-{file}"),
                        "Viewed",
                        Some(self.is_viewed(&of.path)),
                        theme,
                    )
                    .aria_label(format!("Viewed: {}", of.path))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_viewed(file, cx))),
                )
            })
    }

    fn render_missing(&self, file: usize, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let path = self.files[file].path.clone();
        let state = self.states.get(&path).cloned().unwrap_or_default();
        let (text, tone, again) = match &state.error {
            Some(why) => (why.clone(), Tone::Danger, "Try again"),
            None if state.loading => ("Loading this file's diff…".into(), Tone::Muted, ""),
            None => (
                "This file's diff is not loaded yet.".into(),
                Tone::Muted,
                "Load diff",
            ),
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(6.))
            .child(
                div()
                    .id(SharedString::from(format!("patch-missing-{file}")))
                    .role(if state.error.is_some() {
                        Role::Alert
                    } else {
                        Role::Status
                    })
                    .aria_label(text.clone())
                    .flex_1()
                    .min_w_0()
                    .text_color(tone.ink(theme))
                    .child(SharedString::from(text)),
            )
            .when(!again.is_empty(), |this| {
                this.child(
                    button(format!("patch-load-{file}"), again, Tone::Neutral, theme).on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(PatchEvent::Load(path.clone()))),
                    ),
                )
            })
    }

    fn render_line(
        &self,
        at: (usize, usize, usize),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (f, h, l) = at;
        let file = &self.files[f];
        let line = &file.hunks[h].lines[l];
        let place = side_of(line);
        let in_range = self
            .draft
            .as_ref()
            .zip(place)
            .is_some_and(|(draft, (side, number))| {
                draft.file == f
                    && draft.side.is_with(side)
                    && (draft.start..=draft.end).contains(&number)
            });
        let (sign, ground) = match line.kind {
            PatchLineKind::Add => ("+", theme.added),
            PatchLineKind::Del => ("-", theme.removed),
            PatchLineKind::Meta => ("\\", gpui::transparent_black()),
            PatchLineKind::Context => (" ", gpui::transparent_black()),
        };
        let none: &[(std::ops::Range<usize>, TokenKind)] = &[];
        let marks = Marks {
            colours: self
                .colours
                .get(&at)
                .filter(|_| self.syntax)
                .map_or(none, |colours| &colours[..]),
            ..Marks::default()
        };
        let (text, _) = code_text(&line.text, &marks, theme);
        let number = |number: Option<u32>| {
            div()
                .w(px(40.))
                .flex_none()
                .text_right()
                .text_color(theme.muted)
                .children(number.map(|number| number.to_string()))
        };
        let can = self.patch.comment_scope.is_some();
        let group = SharedString::from(format!("patch-line-{f}-{h}-{l}"));
        div()
            .id(group.clone())
            .debug_selector(move || format!("patch-line-{f}-{h}-{l}"))
            .group(group.clone())
            .flex()
            .w_full()
            .min_h(px(18.))
            .font_family(CODE_FONT)
            .text_size(TEXT_META)
            .bg(if in_range { theme.selection } else { ground })
            .when(line.kind == PatchLineKind::Meta, |this| {
                this.text_color(theme.muted).italic()
            })
            .on_mouse_move(cx.listener(move |this, event, _, cx| this.on_move(at, event, cx)))
            .child(div().w(px(18.)).flex_none().when_some(
                place.filter(|_| can),
                |this, (side, number)| {
                    let path = &file.path;
                    this.child(
                        icon_button(
                            format!("patch-comment-{f}-{h}-{l}"),
                            Icon::MessageSquarePlus,
                            format!("Comment on {path}:{number}"),
                            theme,
                        )
                        .size(px(16.))
                        .aria_description("Shift-click or drag to select multiple lines")
                        .opacity(0.)
                        .group_hover(group, |style| style.opacity(1.))
                        .focus_visible(|style| style.opacity(1.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, _, _| {
                                this.dragged = false;
                                this.drag = (!event.modifiers.shift).then_some(Drag {
                                    file: f,
                                    side,
                                    line: number,
                                    moved: false,
                                });
                            }),
                        )
                        .on_click(cx.listener(
                            move |this, event: &gpui::ClickEvent, window, cx| {
                                this.press_comment(at, event.modifiers().shift, window, cx);
                            },
                        )),
                    )
                },
            ))
            .child(number(line.old_line))
            .child(number(line.new_line))
            .child(div().w(px(18.)).flex_none().text_center().child(sign))
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element()
    }

    fn render_comment(&self, id: &str, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(comment) = self.comments.iter().find(|comment| comment.id == id) else {
            return div();
        };
        let place = format_line_range(&comment.file_path, comment.start_line, comment.end_line);
        let id = comment.id.clone();
        div()
            .flex()
            .gap(px(8.))
            .mx(px(16.))
            .my(px(4.))
            .p(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.accent)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(theme.accent).child(place))
                    .child(SharedString::from(comment.note.clone())),
            )
            .child(
                icon_button(
                    format!("patch-remove-{id}"),
                    Icon::Trash2,
                    "Remove review comment",
                    theme,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PatchEvent::RemoveComment(id.clone()));
                })),
            )
    }

    fn render_composer(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(draft) = &self.draft else {
            return div();
        };
        let place = format_line_range(&self.files[draft.file].path, draft.start, draft.end);
        let ready = !self.note.read(cx).text().trim().is_empty();
        div()
            .id("patch-composer")
            .debug_selector(|| "patch-composer".into())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_draft(window, cx);
                }
            }))
            .flex()
            .flex_col()
            .gap(px(6.))
            .mx(px(16.))
            .my(px(4.))
            .p(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.accent)
            .bg(theme.surface)
            .child(caption(format!("Comment on {place}"), theme))
            .child(self.note.clone())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        button("patch-cancel", "Cancel", Tone::Neutral, theme).on_click(
                            cx.listener(|this, _, window, cx| this.close_draft(window, cx)),
                        ),
                    )
                    .child(if ready {
                        button("patch-add", "Add comment", Tone::Primary, theme)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
                    } else {
                        disabled_button("patch-add", "Add comment", "write something first", theme)
                    }),
            )
            .pipe()
    }
}

/// `Stateful<Div>` in a plain one, for a function that returns either.
trait Pipe: IntoElement + Sized {
    fn pipe(self) -> Div {
        div().child(self)
    }
}
impl<T: IntoElement> Pipe for T {}

pub(super) fn churn(additions: u64, deletions: u64, theme: &Theme) -> Div {
    use waylode_gpui_views::kit::format::grouped;
    div()
        .flex()
        .flex_none()
        .gap(px(5.))
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .child(
            div()
                .text_color(theme.ok)
                .child(format!("+{}", grouped(additions))),
        )
        .child(
            div()
                .text_color(theme.danger)
                .child(format!("−{}", grouped(deletions))),
        )
}

impl Focusable for PatchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PatchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let patch = &self.patch;
        let total = self.files.len();
        let viewed = self
            .files
            .iter()
            .filter(|f| self.is_viewed(&f.path))
            .count();
        let additions: usize = self.files.iter().map(|file| file.additions).sum();
        let deletions: usize = self.files.iter().map(|file| file.deletions).sum();
        let cut = match patch.total_bytes.filter(|size| *size > 0) {
            Some(size) => format!("Diff preview truncated (total size {}).", bytes(size)),
            None => "Diff output exceeded the inline preview cap and was truncated.".into(),
        };
        let root = div()
            .id("patch")
            .debug_selector(|| "patch".into())
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .gap(px(6.))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.end_drag(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.end_drag(window, cx)),
            )
            .when(patch.redacted, |this| {
                this.child(notice(
                    "patch-redacted",
                    "Potential secrets/env values were redacted before rendering this diff.",
                    Tone::Warn,
                    &theme,
                ))
            })
            .when(patch.truncated, |this| {
                this.child(notice("patch-truncated", cut, Tone::Warn, &theme))
            });
        let root = if total == 0 && self.threads.is_empty() {
            root.child(empty("patch-empty", patch.empty, "", &theme))
        } else {
            root.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(caption(plural(total, "file", "files"), &theme))
                    .child(churn(additions as u64, deletions as u64, &theme))
                    .when(self.viewed.is_some(), |this| {
                        this.child(caption(format!("{viewed}/{total} viewed"), &theme))
                    })
                    .when(total > 1, |this| {
                        this.child(
                            button("patch-expand", "Expand all", Tone::Neutral, &theme)
                                .on_click(cx.listener(|this, _, _, cx| this.set_all(true, cx))),
                        )
                        .child(
                            button("patch-collapse", "Collapse all", Tone::Neutral, &theme)
                                .on_click(cx.listener(|this, _, _, cx| this.set_all(false, cx))),
                        )
                    }),
            )
            .when(total > 4, |this| this.child(self.filter.clone()))
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, at, window, cx| this.render_item(at, window, cx)),
                )
                .flex_1()
                .min_h_0(),
            )
        };
        root.children(self.dialog.clone())
    }
}
