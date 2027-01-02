// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files a pull request changes: one file at a time, in one column or two,
//! with comments on its lines.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    actions, div, list, prelude::*, px, uniform_list, AnyElement, App, Context, Entity,
    EventEmitter, FocusHandle, Focusable, HighlightStyle, ListAlignment,
    ListHorizontalSizingBehavior, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, Role,
    ScrollStrategy, SharedString, StyledText, Subscription, UniformListScrollHandle, Window,
};
use waylode_gpui_views::diff::word_diff::{compute_word_diff, SegmentKind};
use waylode_gpui_views::kit::format::{bytes, plural, short_hash};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, disclosure, empty, icon_button, notice, segment, segments,
    tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{bind, Icon, TextField, Theme};

use super::desk::{field_text, hear, pick, press, select, Desk, Link, Seat, Word};
use super::parts::{churn, column, line};
use super::thread::ThreadCard;
use crate::model::comments::ReviewComment;
use crate::model::diff::{
    annotation_tone, annotations_by_path, context_lines, file_lines, line_range, paired_row,
    step_unviewed, worst_tone, Expanded, FileModel, FileStatus, PatchFile, Row, RowKind, Side,
    SplitRow, EXPAND_STEP,
};
use crate::model::drafts::{line_key, Drafts};
use crate::model::text::{failure, unseen_in};
use crate::model::viewed::Viewed;
use crate::wire::{
    CheckRunAnnotation, DiffJumpTarget, PullRequestCommit, PullRequestFileContent,
    PullRequestReviewThread,
};

actions!(
    waylode_github_patch,
    [
        /// The next line of the diff.
        RowDown,
        /// The line before.
        RowUp,
        /// Takes the next line into the comment.
        ExtendDown,
        /// Takes the line before into the comment.
        ExtendUp,
        /// Writes a comment on the current line.
        CommentHere,
        /// Closes the comment that is being written.
        CloseNote
    ]
);

const ROWS: &str = "PatchRows";
const NOTE: &str = "PatchNote";
const ROW_HEIGHT: f32 = 20.;
const PANE_HEIGHT: f32 = 480.;

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        ROWS,
        vec![
            ("down", Box::new(RowDown)),
            ("j", Box::new(RowDown)),
            ("up", Box::new(RowUp)),
            ("k", Box::new(RowUp)),
            ("shift-down", Box::new(ExtendDown)),
            ("shift-up", Box::new(ExtendUp)),
            ("enter", Box::new(CommentHere)),
            ("c", Box::new(CommentHere)),
        ],
    );
    bind(cx, NOTE, vec![("escape", Box::new(CloseNote))]);
}

/// Some of the commits rather than all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub base: String,
    pub head: String,
    pub label: String,
    pub one_commit: bool,
}

/// What the view around this one tells it to show.
#[derive(Clone, Default, PartialEq)]
pub struct Shown {
    /// The commit and pull request that comments belong to.
    pub scope: String,
    /// The commit the files are of, for more of their lines.
    pub at: String,
    pub files: Rc<Vec<PatchFile>>,
    /// The files whose diff is being read, and why one could not be.
    pub reading: BTreeSet<String>,
    pub failed: BTreeMap<String, String>,
    /// The diff was cut: its whole size, when that is known.
    pub cut: Option<Option<u64>>,
    pub comments: Vec<ReviewComment>,
    /// Lines can be commented on now.
    pub can_comment: bool,
    pub threads: Vec<(PullRequestReviewThread, Entity<ThreadCard>)>,
    /// `None` while files of some commits only are shown.
    pub viewed: Option<Viewed>,
    pub commits: Vec<PullRequestCommit>,
    pub commits_cut: bool,
    pub span: Option<Span>,
    pub span_reading: bool,
    pub annotations: Vec<CheckRunAnnotation>,
}

#[derive(Clone, Debug)]
pub enum PatchWord {
    Add(ReviewComment),
    Remove(String),
    Viewed {
        path: String,
        viewed: bool,
        sha: String,
    },
    LoadFile(String),
    Show(Option<Span>),
}

/// The lines a comment is being written on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Anchor {
    path: String,
    start: u64,
    end: u64,
    /// The line it began at; a range grows from here.
    from: u64,
    hunk: usize,
    side: Side,
    snippet: String,
}

#[derive(Clone, Copy)]
struct Drag {
    line: u64,
    hunk: usize,
    side: Side,
    moved: bool,
}

pub struct PatchView {
    desk: Desk<Self>,
    shown: Shown,
    picked: Option<String>,
    split: bool,
    wrap: bool,
    filter: Entity<TextField>,
    files_scroll: UniformListScrollHandle,
    scroll: UniformListScrollHandle,
    /// The rows while long lines wrap.
    wrapped: ListState,
    rows: FocusHandle,
    cursor: usize,
    model: Option<(String, Rc<FileModel>)>,
    /// The changed parts of a row, worked out when it is first drawn.
    changed: HashMap<usize, Rc<Vec<Range<usize>>>>,
    content: HashMap<String, Rc<Vec<String>>>,
    expanded: HashMap<String, Expanded>,
    expanding: Option<(String, usize)>,
    expand_problem: Option<String>,
    blob: Option<(String, PullRequestFileContent, Rc<Vec<String>>)>,
    blob_reading: bool,
    blob_problem: Option<String>,
    /// Rises when other files are shown, so an answer about the old ones is
    /// dropped.
    epoch: u64,
    jump: Option<DiffJumpTarget>,
    jumped: Option<DiffJumpTarget>,
    jump_notice: Option<String>,
    from: Option<String>,
    to: Option<String>,
    anchor: Option<Anchor>,
    /// The draft that was last in step with the note.
    settled: Option<String>,
    drag: Option<Drag>,
    note: Entity<TextField>,
    _heard: [Subscription; 2],
}

impl EventEmitter<Word> for PatchView {}
impl EventEmitter<PatchWord> for PatchView {}

impl Seat for PatchView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

/// The text as it is drawn, with the changed parts moved along: tabs become
/// spaces, and a character nobody can see is written out.
fn drawn(text: &str, changed: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let unseen: HashMap<usize, char> = unseen_in(text).into_iter().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = Vec::with_capacity(text.len() + 1);
    for (from, c) in text.char_indices() {
        at.resize(from + c.len_utf8(), out.len());
        if c == '\t' {
            out.push_str("    ");
        } else if unseen.contains_key(&from) {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    at.push(out.len());
    let moved = changed
        .iter()
        .filter_map(|range| {
            let (start, end) = (*at.get(range.start)?, *at.get(range.end)?);
            (start < end).then_some(start..end)
        })
        .collect();
    (out, moved)
}

fn compatible(a: Side, b: Side) -> bool {
    a.is_left() == b.is_left()
}

fn is_code(row: &Row) -> bool {
    matches!(row.kind, RowKind::Add | RowKind::Del | RowKind::Ctx)
}

fn status_word(status: FileStatus) -> Option<(&'static str, Tone)> {
    match status {
        FileStatus::Added => Some(("added", Tone::Ok)),
        FileStatus::Deleted => Some(("deleted", Tone::Danger)),
        FileStatus::Renamed => Some(("renamed", Tone::Info)),
        FileStatus::Binary => Some(("binary", Tone::Muted)),
        FileStatus::Modified => None,
    }
}

fn place(path: &str, start: u64, end: u64) -> String {
    if end > start {
        format!("{path}:{start}-{end}")
    } else {
        format!("{path}:{start}")
    }
}

impl PatchView {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextField::new("patch-filter", "Filter changed files", cx).placeholder("Filter files…")
        });
        let note = cx.new(|cx| {
            TextField::new("patch-note", "Review note", cx)
                .placeholder("Write a review comment…")
                .multiline(3, 12)
        });
        let heard = [
            hear(&filter, window, cx, |_: &mut Self, _, _| {}, |_, _, _| {}),
            hear(
                &note,
                window,
                cx,
                |this: &mut Self, text, _| this.keep_note(&text),
                |this, _, cx| this.add_comment(cx),
            ),
        ];
        Self {
            desk: Desk::new(link),
            shown: Shown::default(),
            picked: None,
            split: false,
            wrap: false,
            filter,
            files_scroll: UniformListScrollHandle::new(),
            scroll: UniformListScrollHandle::new(),
            wrapped: ListState::new(0, ListAlignment::Top, px(400.)),
            rows: cx.focus_handle().tab_stop(true),
            cursor: 0,
            model: None,
            changed: HashMap::new(),
            content: HashMap::new(),
            expanded: HashMap::new(),
            expanding: None,
            expand_problem: None,
            blob: None,
            blob_reading: false,
            blob_problem: None,
            epoch: 0,
            jump: None,
            jumped: None,
            jump_notice: None,
            from: None,
            to: None,
            anchor: None,
            settled: None,
            drag: None,
            note,
            _heard: heard,
        }
    }

    /// Takes what there is to show. Nothing is drawn again when it is the same.
    pub fn set(&mut self, shown: Shown, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        let other = self.shown.at != shown.at
            || self.shown.scope != shown.scope
            || self.shown.span != shown.span;
        if other {
            self.epoch += 1;
            self.content.clear();
            self.expanded.clear();
            self.expanding = None;
            self.expand_problem = None;
            self.blob = None;
            self.blob_reading = false;
            self.blob_problem = None;
        }
        if self.shown.scope != shown.scope {
            // The draft stays stored under the lines it was written on.
            self.forget_anchor(cx);
        }
        if other || !Rc::ptr_eq(&self.shown.files, &shown.files) {
            self.model = None;
        }
        self.shown = shown;
        self.try_jump(cx);
        cx.notify();
    }

    /// Goes to a line of the new file, once its diff is here.
    pub fn jump_to(&mut self, target: DiffJumpTarget, cx: &mut Context<Self>) {
        self.jump = Some(target);
        self.jump_notice = None;
        self.try_jump(cx);
        cx.notify();
    }

    fn end_jump(&mut self, notice: Option<String>) {
        self.jump = None;
        self.jump_notice = notice;
    }

    fn try_jump(&mut self, cx: &mut Context<Self>) {
        if self.shown.span.is_some() || self.shown.files.is_empty() {
            return;
        }
        let Some(target) = self.jump.clone() else {
            return;
        };
        let (path, line) = (&target.path, target.line);
        let files = self.shown.files.clone();
        let Some(file) = files.iter().find(|file| file.path == *path) else {
            self.end_jump(Some(format!("{path} is not among the files listed here.")));
            return;
        };
        if self.active().map(|file| &file.path) != Some(path) {
            self.filter.update(cx, |field, cx| field.set_text("", cx));
            self.select_file(path.clone(), cx);
        }
        if file.missing && !self.shown.failed.contains_key(path) {
            if !self.shown.reading.contains(path) {
                cx.emit(PatchWord::LoadFile(path.clone()));
            }
            return;
        }
        let row = self
            .model()
            .and_then(|model| model.row_of(line, self.split));
        let Some(row) = row else {
            self.end_jump(Some(format!(
                "This diff does not show line {line} of {path}."
            )));
            return;
        };
        self.reveal(row);
        self.cursor = row;
        self.jumped = Some(target);
        self.end_jump(None);
    }

    fn reveal(&self, row: usize) {
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        self.wrapped.scroll_to_reveal_item(row);
    }

    fn active(&self) -> Option<&PatchFile> {
        let files = &self.shown.files;
        let picked = self.picked.as_ref();
        picked
            .and_then(|path| files.iter().find(|file| file.path == *path))
            .or_else(|| files.first())
    }

    fn select_file(&mut self, path: String, cx: &mut Context<Self>) {
        let file = self.shown.files.iter().find(|file| file.path == path);
        let unread = file.is_some_and(|file| file.missing)
            && !self.shown.reading.contains(&path)
            && !self.shown.failed.contains_key(&path);
        if unread && self.shown.span.is_none() {
            cx.emit(PatchWord::LoadFile(path.clone()));
        }
        self.picked = Some(path);
        self.cursor = 0;
        self.jumped = None;
        self.jump_notice = None;
        self.expand_problem = None;
        self.blob_problem = None;
        self.model = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn model(&mut self) -> Option<Rc<FileModel>> {
        let file = self.active()?;
        if file.binary || file.hunks.is_empty() {
            return None;
        }
        if let Some((path, model)) = &self.model {
            if *path == file.path {
                return Some(model.clone());
            }
        }
        let path = file.path.clone();
        let content = self.content.get(&path).cloned();
        let none = Expanded::default();
        let expanded = self.expanded.get(&path).unwrap_or(&none);
        let content = content.as_ref().map(|lines| lines.as_slice());
        let model = Rc::new(FileModel::build(self.active()?, content, expanded));
        self.changed.clear();
        self.wrapped.reset(model.rows.len());
        self.model = Some((path, model.clone()));
        Some(model)
    }

    fn row_count(&self, model: &FileModel) -> usize {
        if self.split {
            model.split.len()
        } else {
            model.rows.len()
        }
    }

    fn lay_out(&mut self, split: bool, wrap: bool, cx: &mut Context<Self>) {
        (self.split, self.wrap) = (split, wrap);
        self.cursor = 0;
        if let Some(model) = self.model() {
            self.wrapped.reset(self.row_count(&model));
        }
        cx.notify();
    }

    fn expand(&mut self, hunk: usize, above: bool, cx: &mut Context<Self>) {
        let Some(file) = self.active() else { return };
        let (path, sha) = (file.path.clone(), file.sha.clone());
        if self.expanding.is_some() {
            return;
        }
        self.expand_problem = None;
        if self.content.contains_key(&path) {
            self.grow(&path, hunk, above);
            cx.notify();
            return;
        }
        self.expanding = Some((path.clone(), hunk));
        cx.notify();
        let (epoch, at, wanted) = (self.epoch, self.shown.at.clone(), path.clone());
        self.read(
            cx,
            move |link| {
                let sha = (!sha.is_empty()).then_some(sha.as_str());
                let content = link
                    .backend
                    .pr_file_content(&link.repo, &wanted, &at, sha)
                    .map_err(|why| failure("load", &wanted, &why))?;
                context_lines(&content)
            },
            move |this, lines, _| {
                if this.epoch != epoch {
                    return;
                }
                this.expanding = None;
                match lines {
                    Ok(lines) => {
                        this.content.insert(path.clone(), Rc::new(lines));
                        this.grow(&path, hunk, above);
                    }
                    Err(why) => this.expand_problem = Some(why),
                }
            },
        );
    }

    fn grow(&mut self, path: &str, hunk: usize, above: bool) {
        let (up, down) = self
            .expanded
            .entry(path.into())
            .or_default()
            .entry(hunk)
            .or_default();
        *(if above { up } else { down }) += EXPAND_STEP;
        self.model = None;
    }

    fn load_blob(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active() else { return };
        if self.blob_reading {
            return;
        }
        let (path, sha) = (file.path.clone(), file.sha.clone());
        self.blob_reading = true;
        self.blob_problem = None;
        cx.notify();
        let (epoch, at, wanted) = (self.epoch, self.shown.at.clone(), path.clone());
        self.read(
            cx,
            move |link| {
                let sha = (!sha.is_empty()).then_some(sha.as_str());
                link.backend
                    .pr_file_content(&link.repo, &wanted, &at, sha)
                    .map_err(|why| failure("load", &wanted, &why))
            },
            move |this, answer, _| {
                if this.epoch != epoch {
                    return;
                }
                this.blob_reading = false;
                match answer {
                    Ok(content) => {
                        let lines = Rc::new(file_lines(&content.content));
                        this.blob = Some((path, content, lines));
                    }
                    Err(why) => this.blob_problem = Some(why),
                }
            },
        );
    }

    // The comment that is being written.

    fn drafts(&self) -> Drafts {
        Drafts(self.desk.link.prefs.clone())
    }

    fn note_key(&self, anchor: &Anchor) -> String {
        line_key(
            &self.shown.scope,
            &anchor.path,
            anchor.side,
            anchor.start,
            anchor.end,
        )
    }

    fn keep_note(&mut self, text: &str) {
        let Some(anchor) = &self.anchor else { return };
        let key = self.note_key(anchor);
        if self.settled.as_ref() == Some(&key) {
            if let Some(warning) = self.drafts().set_note(&key, text) {
                self.expand_problem = Some(warning);
            }
        }
    }

    fn forget_anchor(&mut self, cx: &mut Context<Self>) {
        self.anchor = None;
        self.settled = None;
        self.drag = None;
        self.note.update(cx, |note, cx| note.set_text("", cx));
    }

    /// Puts the note and the stored draft of the lines it is on in step. A note
    /// that lands on another draft keeps both.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let Some(anchor) = self.anchor.clone() else {
            return;
        };
        let key = self.note_key(&anchor);
        if self.settled.as_ref() == Some(&key) {
            return;
        }
        let drafts = self.drafts();
        if let Some(before) = self.settled.take() {
            drafts.set_note(&before, "");
        }
        let (typed, stored) = (field_text(&self.note, cx), drafts.words(&key));
        let note = if typed.trim().is_empty() {
            stored
        } else if stored.is_empty() || stored == typed {
            typed
        } else {
            format!("{typed}\n\n{stored}")
        };
        self.settled = Some(key.clone());
        drafts.set_note(&key, &note);
        self.note.update(cx, |field, cx| field.set_text(&note, cx));
    }

    fn take_lines(&mut self, from: Drag, to: u64) {
        let Some(path) = self.active().map(|file| file.path.clone()) else {
            return;
        };
        let (start, end) = line_range(from.line, to);
        let model = self.model();
        let snippet = model.map_or_else(String::new, |m| m.snippet(from.side, start, end));
        self.anchor = Some(Anchor {
            path,
            start,
            end,
            from: from.line,
            hunk: from.hunk,
            side: from.side,
            snippet,
        });
    }

    fn place_of(row: &Row) -> Option<(u64, usize, Side)> {
        if !is_code(row) {
            return None;
        }
        let side = row.side();
        Some((row.line_on(side)?, row.hunk, side))
    }

    /// Starts a comment on a row, or with `extend` takes the lines up to it.
    fn comment_on(
        &mut self,
        row: usize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.shown.can_comment {
            return;
        }
        let Some(model) = self.model() else { return };
        let Some((line, hunk, side)) = model.rows.get(row).and_then(Self::place_of) else {
            return;
        };
        let path = self.active().map(|file| file.path.clone());
        let drag = Drag {
            line,
            hunk,
            side,
            moved: false,
        };
        let here = self
            .anchor
            .clone()
            .filter(|anchor| Some(&anchor.path) == path.as_ref());
        if let Some(anchor) = &here {
            if extend && anchor.hunk != hunk {
                return;
            }
            if extend && compatible(anchor.side, side) {
                let from = Drag {
                    line: anchor.from,
                    hunk,
                    side: anchor.side,
                    moved: false,
                };
                self.take_lines(from, line);
                self.settle(cx);
                cx.notify();
                return;
            }
            if anchor.side == side && anchor.start == line && anchor.end == line {
                self.focus_note(window, cx);
                return;
            }
        }
        let dirty = self.anchor.is_some() && !field_text(&self.note, cx).trim().is_empty();
        let scope = self.shown.scope.clone();
        self.discard(
            dirty,
            "Switch review comment?",
            "Discard your unsaved comment on the current line to comment on another line?",
            "Discard and switch",
            window,
            cx,
            move |this, window, cx| {
                if this.shown.scope != scope {
                    return;
                }
                this.drop_note(cx);
                this.take_lines(drag, line);
                this.settle(cx);
                this.focus_note(window, cx);
                cx.notify();
            },
        );
    }

    fn focus_note(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.note.focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn drop_note(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.settled.take() {
            self.drafts().set_note(&key, "");
        }
        self.forget_anchor(cx);
    }

    fn close_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dirty = !field_text(&self.note, cx).trim().is_empty();
        self.discard(
            dirty,
            "Discard review comment?",
            "Your unsaved review comment will be discarded.",
            "Discard comment",
            window,
            cx,
            |this, window, cx| {
                this.drop_note(cx);
                window.focus(&this.rows, cx);
                cx.notify();
            },
        );
    }

    fn add_comment(&mut self, cx: &mut Context<Self>) {
        let note = field_text(&self.note, cx).trim().to_string();
        if note.is_empty() || !self.shown.can_comment {
            return;
        }
        let Some(anchor) = self.anchor.clone() else {
            return;
        };
        cx.emit(PatchWord::Add(ReviewComment {
            file_path: anchor.path,
            start_line: anchor.start,
            end_line: anchor.end,
            side: anchor.side,
            snippet: anchor.snippet,
            note,
            ..ReviewComment::default()
        }));
        self.drop_note(cx);
        cx.notify();
    }

    fn drag_from(&mut self, row: usize) {
        let Some(model) = self.model() else { return };
        let place = model.rows.get(row).and_then(Self::place_of);
        self.drag = place
            .filter(|_| self.shown.can_comment)
            .map(|(line, hunk, side)| Drag {
                line,
                hunk,
                side,
                moved: false,
            });
    }

    fn drag_over(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag else { return };
        let Some(model) = self.model() else { return };
        let Some((line, hunk, side)) = model.rows.get(row).and_then(Self::place_of) else {
            return;
        };
        if hunk != drag.hunk || !compatible(drag.side, side) {
            return;
        }
        if !drag.moved {
            if line == drag.line {
                return;
            }
            let path = self.active().map(|file| file.path.clone());
            let same = self.anchor.as_ref().is_some_and(|anchor| {
                Some(&anchor.path) == path.as_ref()
                    && anchor.from == drag.line
                    && compatible(anchor.side, drag.side)
            });
            if self.anchor.is_some() && !same {
                // Words that were typed on other lines are not moved here.
                if !field_text(&self.note, cx).trim().is_empty() {
                    return;
                }
                self.drop_note(cx);
            }
            drag.moved = true;
            self.drag = Some(drag);
        }
        self.take_lines(drag, line);
        cx.notify();
    }

    fn end_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some_and(|drag| drag.moved) {
            self.settle(cx);
            self.focus_note(window, cx);
            cx.notify();
        }
    }

    fn move_cursor(
        &mut self,
        down: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model() else { return };
        let count = self.row_count(&model);
        let next = if down {
            (self.cursor + 1).min(count.saturating_sub(1))
        } else {
            self.cursor.saturating_sub(1)
        };
        if extend {
            if self.anchor.is_none() {
                self.comment_at_cursor(false, window, cx);
            }
            self.cursor = next;
            self.comment_at_cursor(true, window, cx);
            window.focus(&self.rows, cx);
        }
        self.cursor = next;
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        self.wrapped.scroll_to_reveal_item(next);
        cx.notify();
    }

    fn comment_at_cursor(&mut self, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.model() else { return };
        let row = if self.split {
            match model.split.get(self.cursor) {
                Some(SplitRow::Code { left, right }) => right.or(*left),
                _ => None,
            }
        } else {
            Some(self.cursor)
        };
        if let Some(row) = row {
            self.comment_on(row, extend, window, cx);
        }
    }

    // Drawing.

    fn parts(&mut self, model: &FileModel, row: usize) -> Rc<Vec<Range<usize>>> {
        if let Some(parts) = self.changed.get(&row) {
            return parts.clone();
        }
        let parts: Vec<Range<usize>> = paired_row(model, row)
            .map(|pair| {
                let (mine, other) = (&model.rows[row], &model.rows[pair]);
                let del = mine.kind == RowKind::Del;
                let (old, new) = if del { (mine, other) } else { (other, mine) };
                let (old, new) = compute_word_diff(&old.text, &new.text);
                (if del { old } else { new })
                    .into_iter()
                    .filter(|part| part.kind == SegmentKind::Changed)
                    .map(|part| part.range)
                    .collect()
            })
            .unwrap_or_default();
        let parts = Rc::new(parts);
        self.changed.insert(row, parts.clone());
        parts
    }

    fn selects(&self, path: &str, row: &Row) -> bool {
        let Some(anchor) = self.anchor.as_ref().filter(|a| a.path == path) else {
            return false;
        };
        Self::place_of(row).is_some_and(|(line, _, side)| {
            compatible(anchor.side, side) && (anchor.start..=anchor.end).contains(&line)
        })
    }

    /// The code of one row, its marks, and the button that comments on it.
    fn code(
        &mut self,
        model: &Rc<FileModel>,
        at: usize,
        both_numbers: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let row = model.rows[at].clone();
        let path = self.active().map_or(String::new(), |f| f.path.clone());
        let parts = self.parts(model, at);
        let (text, parts) = drawn(&row.text, &parts);
        let ink = match row.kind {
            RowKind::Add => Some(theme.ok),
            RowKind::Del => Some(theme.danger),
            _ => None,
        };
        let mark = HighlightStyle {
            background_color: ink.map(|ink| ink.opacity(0.35)),
            ..HighlightStyle::default()
        };
        let code = StyledText::new(SharedString::from(text))
            .with_highlights(parts.into_iter().map(|part| (part, mark)));
        let place = Self::place_of(&row);
        let can = place.is_some() && self.shown.can_comment;
        let commented = place.is_some_and(|(line, _, side)| {
            self.shown.span.is_none()
                && self.shown.comments.iter().any(|c| {
                    c.file_path == path
                        && compatible(c.side, side)
                        && (c.start_line..=c.end_line).contains(&line)
                })
        });
        let here: Vec<_> = self
            .shown
            .annotations
            .iter()
            .filter(|a| row.kind != RowKind::Del && a.path == path && row.new == Some(a.start_line))
            .cloned()
            .collect();
        let jumped = self
            .jumped
            .as_ref()
            .is_some_and(|t| t.path == path && row.kind != RowKind::Del && row.new == Some(t.line));
        let ground = if self.selects(&path, &row) {
            Some(theme.selection)
        } else if jumped {
            Some(theme.current_line)
        } else {
            ink.map(|ink| theme.tint(ink))
        };
        let number = |n: Option<u64>| {
            div()
                .flex_none()
                .w(px(40.))
                .pr(px(6.))
                .text_right()
                .text_color(theme.muted)
                .child(n.map_or(String::new(), |n| n.to_string()))
        };
        let wrap = self.wrap;
        let over = theme.accent;
        div()
            .flex()
            .min_h(px(ROW_HEIGHT))
            .min_w_full()
            .when_some(ground, |this, ground| this.bg(ground))
            .child(if can {
                let (line, ..) = place.unwrap_or_default();
                div()
                    .id(SharedString::from(format!("comment-{at}")))
                    .debug_selector(move || format!("comment-{at}"))
                    .role(Role::Button)
                    .aria_label(format!("Comment on {path}:{line}"))
                    .flex_none()
                    .w(px(16.))
                    .text_center()
                    .cursor_pointer()
                    .text_color(theme.muted.opacity(0.5))
                    .hover(move |style| style.text_color(over))
                    .tooltip(tip(format!("Add review comment at {path}:{line} (Shift-click or drag to select multiple lines)")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, _| {
                            if !event.modifiers.shift {
                                this.drag_from(at);
                            }
                        }),
                    )
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        let moved = this.drag.is_some_and(|drag| drag.moved);
                        if !moved {
                            this.drag = None;
                            this.comment_on(at, event.modifiers().shift, window, cx);
                        }
                    }))
                    .child("+")
                    .into_any_element()
            } else {
                div().flex_none().w(px(16.)).into_any_element()
            })
            .when(both_numbers, |this| this.child(number(row.old)))
            .child(number(if both_numbers || row.kind != RowKind::Del {
                row.new
            } else {
                row.old
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(12.))
                    .when_some(ink, |this, ink| this.text_color(ink))
                    .child(row.marker()),
            )
            .child(
                div()
                    .when(wrap, |this| this.flex_1().min_w_0())
                    .when(!wrap, |this| this.whitespace_nowrap())
                    .child(code),
            )
            .when(commented, |this| {
                this.child(div().pl(px(6.)).child(chip("commented", Tone::Info, theme)))
            })
            .when(!here.is_empty(), |this| {
                let label = match &here[..] {
                    [one] if one.annotation_level.is_empty() => "notice".to_string(),
                    [one] => one.annotation_level.clone(),
                    many => format!("{} annotations", many.len()),
                };
                let said: Vec<&str> = here
                    .iter()
                    .map(|a| if a.title.is_empty() { &*a.message } else { &*a.title })
                    .collect();
                this.child(
                    chip(label, worst_tone(&here), theme)
                        .ml(px(6.))
                        .id(SharedString::from(format!("annotation-{at}")))
                        .tooltip(tip(said.join("\n"))),
                )
            })
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag_over(at, cx);
                }
            }))
    }

    /// The line between two hunks, which can show more of the file.
    fn between(
        &self,
        model: &FileModel,
        at: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let row = &model.rows[at];
        let hunk = row.hunk;
        let place = model.hunks.get(hunk);
        let footer = row.kind == RowKind::Footer;
        let label = if row.text.is_empty() {
            "Expand remaining lines"
        } else {
            &row.text
        };
        let busy = self.expanding.is_some();
        let small = |id: String, label: &'static str, above: bool, cx: &mut Context<Self>| {
            press(
                id,
                label,
                Tone::Neutral,
                busy.then_some("More lines are being read"),
                theme,
                cx,
                move |this: &mut Self, _, cx| this.expand(hunk, above, cx),
            )
            .h(px(18.))
            .text_size(TEXT_MICRO)
        };
        let above = place.is_some_and(|p| p.can_expand_above) && !footer;
        let below = place.is_some_and(|p| p.can_expand_below);
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(ROW_HEIGHT))
            .px(px(8.))
            .bg(theme.surface)
            .text_color(theme.muted)
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(label.to_string()),
            )
            .children(
                above.then(|| small(format!("expand-above-{hunk}"), "Expand above", true, cx)),
            )
            .children(
                below.then(|| small(format!("expand-below-{hunk}"), "Expand below", false, cx)),
            )
    }

    fn draw_row(
        &mut self,
        model: &Rc<FileModel>,
        at: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.cursor == at;
        let row = if self.split {
            match model.split.get(at) {
                Some(SplitRow::Span(row)) => self.whole_row(model, *row, theme, cx),
                Some(SplitRow::Code { left, right }) => {
                    let (left, right) = (*left, *right);
                    let mut half = |side: Option<usize>, cx: &mut Context<Self>| {
                        div()
                            .w_1_2()
                            .overflow_hidden()
                            .children(side.map(|row| self.code(model, row, false, theme, cx)))
                    };
                    let left = half(left, cx);
                    let right = half(right, cx).border_l_1().border_color(theme.border);
                    div().flex().min_w_full().child(left).child(right)
                }
                None => div(),
            }
        } else {
            self.whole_row(model, at, theme, cx)
        };
        row.debug_selector(move || format!("patch-row-{at}"))
            .border_l_2()
            .border_color(if current {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .into_any_element()
    }

    fn whole_row(
        &mut self,
        model: &Rc<FileModel>,
        at: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        match model.rows[at].kind {
            RowKind::Header | RowKind::Footer => self.between(model, at, theme, cx),
            _ => self.code(model, at, !self.split, theme, cx),
        }
    }

    fn rows(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let model = self.model().filter(|model| !model.rows.is_empty())?;
        let count = self.row_count(&model);
        let height = (count as f32 * ROW_HEIGHT + 4.).min(PANE_HEIGHT);
        let body = if self.wrap {
            if self.wrapped.item_count() != count {
                self.wrapped.reset(count);
            }
            list(
                self.wrapped.clone(),
                cx.processor(|this, at: usize, window, cx| {
                    let theme = Theme::of(window, cx);
                    match this.model() {
                        Some(model) => this.draw_row(&model, at, &theme, cx),
                        None => div().into_any_element(),
                    }
                }),
            )
            .size_full()
            .into_any_element()
        } else {
            let widest = (0..count).max_by_key(|at| match model.split.get(*at) {
                _ if !self.split => model.rows[*at].text.len(),
                _ => 0,
            });
            uniform_list(
                "patch-lines",
                count,
                cx.processor(|this, range: Range<usize>, window, cx| {
                    let theme = Theme::of(window, cx);
                    let Some(model) = this.model() else {
                        return Vec::new();
                    };
                    let end = range.end.min(this.row_count(&model));
                    (range.start..end)
                        .map(|at| this.draw_row(&model, at, &theme, cx))
                        .collect()
                }),
            )
            .when(!self.split, |this| {
                this.with_width_from_item(widest)
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            })
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let ring = theme.accent;
        Some(
            div()
                .id("patch-rows")
                .debug_selector(|| "patch-rows".into())
                .key_context(ROWS)
                .track_focus(&self.rows)
                .role(Role::List)
                .aria_label("Lines of the diff")
                .h(px(height))
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .focus_visible(move |style| style.border_color(ring))
                .overflow_hidden()
                .font_family(CODE_FONT)
                .text_size(TEXT_META)
                .line_height(px(ROW_HEIGHT))
                .on_action(
                    cx.listener(|this, _: &RowDown, w, cx| this.move_cursor(true, false, w, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &RowUp, w, cx| this.move_cursor(false, false, w, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &ExtendDown, w, cx| this.move_cursor(true, true, w, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &ExtendUp, w, cx| this.move_cursor(false, true, w, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &CommentHere, w, cx| {
                        this.comment_at_cursor(false, w, cx)
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.end_drag(window, cx)),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.end_drag(window, cx)),
                )
                .child(body)
                .into_any_element(),
        )
    }

    fn toolbar(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let files = &self.shown.files;
        let added = files.iter().map(|file| file.additions).sum();
        let removed = files.iter().map(|file| file.deletions).sum();
        let (count, span) = (files.len(), self.shown.span.clone());
        let mut bar = line()
            .child(caption(plural(count, "file", "files"), theme))
            .child(churn(added, removed, theme));
        if let Some(viewed) = &self.shown.viewed {
            let done = files.iter().filter(|f| viewed.viewed.contains(&f.path));
            bar = bar.child(caption(format!("{}/{count} viewed", done.count()), theme));
        }
        bar = bar.child(div().flex_1());
        let off = self
            .shown
            .span_reading
            .then_some("The chosen commits are being read");
        if !self.shown.commits.is_empty() {
            let all = format!(
                "All commits ({}{})",
                self.shown.commits.len(),
                if self.shown.commits_cut { "+" } else { "" }
            );
            let now = span.as_ref().filter(|span| span.one_commit);
            let label = now.map_or(all.clone(), |span| span.label.chars().take(48).collect());
            bar = bar.child(select(
                "patch-commit",
                "Filter pull request by commit",
                label,
                off,
                theme,
                cx,
                move |this: &mut Self| {
                    let now = this.shown.span.as_ref().filter(|span| span.one_commit);
                    let first = pick(all.clone(), Some(now.is_none()), |_: &mut Self, _, cx| {
                        cx.emit(PatchWord::Show(None))
                    });
                    let rest = this.shown.commits.iter().map(|commit| {
                        let subject = match commit.message_subject.as_str() {
                            "" => "(no message)",
                            subject => subject,
                        };
                        let span = Span {
                            base: commit.parents.first().cloned().unwrap_or_default(),
                            head: commit.sha.clone(),
                            label: format!("{} {}", commit.short_sha, commit.message_subject),
                            one_commit: true,
                        };
                        let on = now.is_some_and(|now| now.head == commit.sha);
                        pick(
                            format!("{} · {subject}", commit.short_sha),
                            Some(on),
                            move |_: &mut Self, _, cx| cx.emit(PatchWord::Show(Some(span.clone()))),
                        )
                    });
                    std::iter::once(first).chain(rest).collect()
                },
            ));
        }
        if self.shown.commits.len() >= 2 {
            let end =
                |id: &'static str, name, unset: &'static str, to: bool, cx: &mut Context<Self>| {
                    let picked = if to { &self.to } else { &self.from };
                    let shown = picked.as_deref().map_or(unset, short_hash).to_string();
                    select(id, name, shown, off, theme, cx, move |this: &mut Self| {
                        let now = if to { &this.to } else { &this.from }.clone();
                        let commits = this.shown.commits.iter();
                        commits
                            .map(|commit| {
                                let sha = commit.sha.clone();
                                let on = now.as_ref() == Some(&sha);
                                pick(
                                    commit.short_sha.clone(),
                                    Some(on),
                                    move |this: &mut Self, _, cx| {
                                        *(if to { &mut this.to } else { &mut this.from }) =
                                            Some(sha.clone());
                                        cx.notify();
                                    },
                                )
                            })
                            .collect()
                    })
                };
            let from = end(
                "patch-from",
                "Incremental compare base commit",
                "From…",
                false,
                cx,
            );
            let to = end(
                "patch-to",
                "Incremental compare head commit",
                "To…",
                true,
                cx,
            );
            let ready = match (&self.from, &self.to) {
                (Some(from), Some(to)) if from != to => None,
                _ => Some("Choose two different commits"),
            };
            bar = bar
                .child(from)
                .child(caption("→", theme))
                .child(to)
                .child(press(
                    "patch-compare",
                    "Compare",
                    Tone::Neutral,
                    off.or(ready),
                    theme,
                    cx,
                    |this: &mut Self, _, cx| {
                        if let (Some(base), Some(head)) = (this.from.clone(), this.to.clone()) {
                            let label = format!("{}...{}", short_hash(&base), short_hash(&head));
                            cx.emit(PatchWord::Show(Some(Span {
                                base,
                                head,
                                label,
                                one_commit: false,
                            })));
                        }
                    },
                ));
        }
        let (split, wrap) = (self.split, self.wrap);
        bar = bar
            .child(
                segments("patch-layout", "Diff layout", theme)
                    .child(
                        segment("patch-unified", "Unified", !split, theme).on_click(
                            cx.listener(move |this, _, _, cx| this.lay_out(false, wrap, cx)),
                        ),
                    )
                    .child(
                        segment("patch-split", "Split", split, theme).on_click(
                            cx.listener(move |this, _, _, cx| this.lay_out(true, wrap, cx)),
                        ),
                    ),
            )
            .child(
                toggle_chip("patch-wrap", "Wrap", wrap, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.lay_out(split, !wrap, cx))),
            );
        if self.shown.viewed.is_some() && count > 1 {
            let step = |id: &'static str, label: &'static str, forward: bool| {
                button(id, label, Tone::Neutral, theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let current = this.active().map(|file| file.path.clone());
                        let viewed = this.shown.viewed.as_ref().map(|v| v.viewed.clone());
                        let (files, viewed) =
                            (this.shown.files.clone(), viewed.unwrap_or_default());
                        let next = step_unviewed(&files, current.as_deref(), &viewed, forward);
                        if let Some(next) = next {
                            this.files_scroll
                                .scroll_to_item(next, ScrollStrategy::Nearest);
                            this.select_file(files[next].path.clone(), cx);
                        }
                    },
                ))
            };
            bar = bar
                .child(step("patch-previous", "Prev unviewed", false))
                .child(step("patch-next", "Next unviewed", true));
        }
        bar
    }

    fn file_row(&mut self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.shown.files.get(at).cloned() else {
            return div().into_any_element();
        };
        let path = file.path.clone();
        let selected = self.active().is_some_and(|active| active.path == path);
        let threads: Vec<_> = self
            .shown
            .threads
            .iter()
            .filter(|(thread, _)| thread.path == path && !thread.is_outdated)
            .collect();
        let open = threads
            .iter()
            .filter(|(thread, _)| !thread.is_resolved)
            .count();
        let notes = self
            .shown
            .comments
            .iter()
            .filter(|c| c.file_path == path)
            .count();
        let found: Vec<_> = self
            .shown
            .annotations
            .iter()
            .filter(|a| self.shown.span.is_none() && a.path == path)
            .cloned()
            .collect();
        let viewed = self.shown.viewed.as_ref();
        let check = viewed.map(|viewed| {
            let on = viewed.viewed.contains(&path);
            let (path, sha) = (path.clone(), file.sha.clone());
            checkbox(
                format!("viewed-{at}"),
                format!("Viewed: {path}"),
                Some(on),
                theme,
            )
            .w(px(18.))
            .flex_none()
            .overflow_hidden()
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(PatchWord::Viewed {
                    path: path.clone(),
                    viewed: !on,
                    sha: sha.clone(),
                })
            }))
        });
        let changed = viewed.is_some_and(|viewed| viewed.changed.contains(&path));
        let over = theme.hover;
        let pressed = path.clone();
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(38.))
            .w_full()
            .px(px(4.))
            .when(selected, |this| this.bg(theme.selection))
            .children(check)
            .child(
                div()
                    .id(SharedString::from(format!("file-{at}")))
                    .debug_selector(move || format!("file-{at}"))
                    .role(Role::Button)
                    .aria_label(path.clone())
                    .aria_selected(selected)
                    .tab_index(0)
                    .flex_1()
                    .min_w_0()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible({
                        let ring = theme.accent;
                        move |style| style.border_color(ring)
                    })
                    .cursor_pointer()
                    .hover(move |style| style.bg(over))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.select_file(pressed.clone(), cx)),
                    )
                    .child(div().truncate().text_size(TEXT_META).child(path))
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .text_size(TEXT_MICRO)
                            .child(if file.binary {
                                caption("binary", theme)
                            } else {
                                churn(file.additions, file.deletions, theme)
                            })
                            .when(changed, |this| {
                                this.child(chip("changed", Tone::Warn, theme))
                            })
                            .when(!threads.is_empty(), |this| {
                                let tone = if open > 0 { Tone::Warn } else { Tone::Ok };
                                this.child(chip(format!("{}t", threads.len()), tone, theme))
                            })
                            .when(notes > 0, |this| {
                                this.child(chip(format!("{notes}n"), Tone::Info, theme))
                            })
                            .when(!found.is_empty(), |this| {
                                let tone = worst_tone(&found);
                                this.child(chip(format!("{}a", found.len()), tone, theme))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn rail(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let query = field_text(&self.filter, cx).trim().to_lowercase();
        let hits: Vec<usize> = self
            .shown
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| {
                let old = file.old_path.as_deref().unwrap_or_default();
                query.is_empty()
                    || file.path.to_lowercase().contains(&query)
                    || old.to_lowercase().contains(&query)
            })
            .map(|(at, _)| at)
            .collect();
        let none = hits.is_empty();
        let height = (hits.len() as f32 * 38.).clamp(38., PANE_HEIGHT);
        column()
            .w(px(230.))
            .flex_none()
            .child(self.filter.clone())
            .child(
                uniform_list(
                    "patch-files",
                    hits.len(),
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let theme = Theme::of(window, cx);
                        let rows = range.filter_map(|at| hits.get(at).copied());
                        rows.map(|at| this.file_row(at, &theme, cx)).collect()
                    }),
                )
                .track_scroll(&self.files_scroll)
                .h(px(height)),
            )
            .when(none, |this| {
                this.child(caption("No file matches the filter.", theme))
            })
    }

    /// A file whose lines GitHub left out.
    fn missing(&mut self, file: &PatchFile, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let path = &file.path;
        let reading = self.shown.reading.contains(path);
        let failed = self.shown.failed.get(path).cloned();
        let said = match &failed {
            Some(why) => why.clone(),
            None if reading => format!("Loading diff for {path}…"),
            None => format!(
                "GitHub omitted the inline patch for {path} (+{} / −{}).",
                file.additions, file.deletions
            ),
        };
        let tone = if failed.is_some() {
            Tone::Danger
        } else {
            Tone::Muted
        };
        let load = (!reading && self.shown.span.is_none()).then(|| {
            let (path, label) = (
                path.clone(),
                if failed.is_some() {
                    "Try again"
                } else {
                    "Load diff"
                },
            );
            button("patch-load", label, Tone::Neutral, theme).on_click(
                cx.listener(move |_, _, _, cx| cx.emit(PatchWord::LoadFile(path.clone()))),
            )
        });
        let label = if self.blob_reading {
            "Loading blob…"
        } else {
            "Load head content"
        };
        let blob = self.blob.clone().filter(|(at, ..)| at == path);
        column()
            .child(
                notice("patch-missing", said, tone, theme)
                    .children(load)
                    .child(press(
                        "patch-blob",
                        label,
                        Tone::Neutral,
                        self.blob_reading.then_some("The file is being read"),
                        theme,
                        cx,
                        |this: &mut Self, _, cx| this.load_blob(cx),
                    )),
            )
            .children(
                self.blob_problem
                    .clone()
                    .map(|why| notice("patch-blob-problem", why, Tone::Danger, theme)),
            )
            .children(blob.map(|(_, content, lines)| {
                if content.is_binary {
                    return caption(format!("Binary file ({}).", bytes(content.size)), theme);
                }
                let count = lines.len();
                column()
                    .when(content.truncated, |this| {
                        this.child(caption(
                            "Cut at 2 MB: the rest of the file is not shown.",
                            theme,
                        ))
                    })
                    .child(
                        uniform_list("patch-blob-lines", count, move |range, _, _| {
                            range
                                .map(|at| {
                                    div()
                                        .h(px(ROW_HEIGHT))
                                        .whitespace_nowrap()
                                        .child(drawn(&lines[at], &[]).0)
                                })
                                .collect()
                        })
                        .h(px((count as f32 * ROW_HEIGHT).min(PANE_HEIGHT)))
                        .font_family(CODE_FONT)
                        .text_size(TEXT_META),
                    )
            }))
    }

    fn file(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let Some(file) = self.active().cloned() else {
            return column();
        };
        let path = file.path.clone();
        let name = match &file.old_path {
            Some(old) if file.status == FileStatus::Renamed => format!("{old} → {path}"),
            _ => path.clone(),
        };
        let viewed = self.shown.viewed.as_ref().map(|v| v.viewed.contains(&path));
        let head = line()
            .child(
                div()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .child(name),
            )
            .children(status_word(file.status).map(|(word, tone)| chip(word, tone, theme)))
            .when(!file.sha.is_empty(), |this| {
                this.child(caption(short_hash(&file.sha).to_string(), theme))
            })
            .child(div().flex_1())
            .when(!file.binary, |this| {
                this.child(churn(file.additions, file.deletions, theme))
            })
            .children(viewed.map(|on| {
                let (path, sha) = (path.clone(), file.sha.clone());
                checkbox("patch-viewed", "Viewed", Some(on), theme)
                    .aria_label(format!("Mark {path} viewed"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PatchWord::Viewed {
                            path: path.clone(),
                            viewed: !on,
                            sha: sha.clone(),
                        })
                    }))
            }));
        let mut body = column()
            .flex_1()
            .child(head)
            .children(
                self.expand_problem
                    .clone()
                    .map(|why| notice("patch-problem", why, Tone::Danger, theme)),
            )
            .children(
                self.jump_notice
                    .clone()
                    .map(|why| notice("patch-jump", why, Tone::Info, theme)),
            );
        if let Some(size) = file.cut_of {
            let size = if size > 0 {
                format!(" (total size {})", bytes(size))
            } else {
                String::new()
            };
            body = body.child(caption(format!("This file's diff was cut{size}."), theme));
        }
        body = if file.missing {
            let missing = self.missing(&file, theme, cx);
            body.child(missing)
        } else if file.binary {
            body.child(caption("Binary file differs.", theme))
        } else {
            match self.rows(theme, cx) {
                Some(rows) => body.child(rows),
                None => body.child(caption("No line hunks (mode/rename change only).", theme)),
            }
        };
        if let Some(anchor) = self.anchor.clone().filter(|a| a.path == path) {
            let side = match anchor.side {
                Side::Old => "old",
                Side::New => "new",
                Side::Ctx => "ctx",
            };
            let named = place(&path, anchor.start, anchor.end);
            let off = if field_text(&self.note, cx).trim().is_empty() {
                Some("The comment is empty")
            } else if !self.shown.can_comment {
                Some("The files on screen cannot be commented on now")
            } else {
                None
            };
            body = body.child(
                column()
                    .key_context(NOTE)
                    .on_action(
                        cx.listener(|this, _: &CloseNote, window, cx| this.close_note(window, cx)),
                    )
                    .child(caption(format!("Comment on {named} ({side})"), theme))
                    .child(self.note.clone())
                    .child(
                        line()
                            .justify_end()
                            .child(
                                button("note-cancel", "Cancel", Tone::Neutral, theme).on_click(
                                    cx.listener(|this, _, window, cx| this.close_note(window, cx)),
                                ),
                            )
                            .child(press(
                                "note-add",
                                "Add comment",
                                Tone::Primary,
                                off,
                                theme,
                                cx,
                                |this: &mut Self, _, cx| this.add_comment(cx),
                            )),
                    ),
            );
        }
        if self.shown.span.is_none() {
            let found = annotations_by_path(&self.shown.annotations);
            for annotation in found.get(&path).into_iter().flatten() {
                body = body.child(annotation_card(annotation, theme));
            }
        }
        for (at, comment) in self.shown.comments.iter().enumerate() {
            if comment.file_path != path {
                continue;
            }
            let id = comment.id.clone();
            let named = place(&path, comment.start_line, comment.end_line);
            body = body.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .p(px(6.))
                    .rounded(px(6.))
                    .bg(theme.tint(theme.info))
                    .child(
                        column()
                            .flex_1()
                            .gap(px(2.))
                            .child(caption(named, theme))
                            .child(comment.note.clone()),
                    )
                    .child(
                        icon_button(
                            format!("note-remove-{at}"),
                            Icon::X,
                            "Remove review comment",
                            theme,
                        )
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(PatchWord::Remove(id.clone()))),
                        ),
                    ),
            );
        }
        let threads = self.shown.threads.iter();
        body.children(
            threads
                .filter(|(thread, _)| thread.path == path && !thread.is_outdated)
                .map(|(_, card)| card.clone()),
        )
    }
}

pub(super) fn annotation_card(annotation: &CheckRunAnnotation, theme: &Theme) -> gpui::Div {
    let level = match annotation.annotation_level.as_str() {
        "" => "notice",
        level => level,
    };
    let named = match (annotation.start_line, annotation.end_line) {
        (0, _) => annotation.path.clone(),
        (start, end) => place(&annotation.path, start, end),
    };
    column()
        .gap(px(2.))
        .p(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .child(
            line()
                .child(chip(level.to_string(), annotation_tone(level), theme))
                .child(caption(named, theme))
                .child(annotation.title.clone()),
        )
        .when(!annotation.message.is_empty(), |this| {
            this.child(annotation.message.clone())
        })
}

impl Render for PatchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let known: BTreeSet<&String> = self.shown.files.iter().map(|f| &f.path).collect();
        let elsewhere: Vec<_> = self
            .shown
            .threads
            .iter()
            .filter(|(thread, _)| thread.is_outdated || !known.contains(&thread.path))
            .map(|(_, card)| card.clone())
            .collect();
        let hidden = self.desk.is_open("elsewhere-hidden");
        let cut = self.shown.cut.map(|size| match size {
            Some(size) if size > 0 => {
                format!("Diff preview truncated (total size {}).", bytes(size))
            }
            _ if self.shown.span.is_none() => {
                "Diff output exceeded the inline preview cap and was truncated.".into()
            }
            _ => "GitHub lists only the first files of this range.".into(),
        });
        let span = self.shown.span.clone().map(|span| {
            notice(
                "patch-span",
                format!("Showing range: {}", span.label),
                Tone::Info,
                &theme,
            )
            .child(
                button("patch-all", "Show full PR", Tone::Neutral, &theme)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PatchWord::Show(None)))),
            )
        });
        let nothing = self.shown.files.is_empty();
        let bar = self.toolbar(&theme, cx);
        let body = if nothing {
            empty(
                "patch-empty",
                "No textual file changes in this pull request.",
                "",
                &theme,
            )
            .into_any_element()
        } else {
            let rail = self.rail(&theme, cx);
            let file = self.file(&theme, cx);
            div()
                .flex()
                .gap(px(10.))
                .min_w_0()
                .child(rail)
                .child(file)
                .into_any_element()
        };
        column()
            .children(cut.map(|text| notice("patch-cut", text, Tone::Warn, &theme)))
            .when(!elsewhere.is_empty(), |this| {
                let count = elsewhere.len();
                let label = format!(
                    "{count} outdated or other-file review {}",
                    if count == 1 { "thread" } else { "threads" }
                );
                this.child(
                    disclosure("patch-elsewhere", label, !hidden, &theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.desk.toggle("elsewhere-hidden");
                            cx.notify();
                        },
                    )),
                )
                .when(!hidden, |this| this.children(elsewhere))
            })
            .child(bar)
            .children(span)
            .child(body)
            .children(self.desk.draw())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn drawn_text_has_no_hidden_characters_and_keeps_its_marks() {
        assert_eq!(drawn("\tab", &[1..2]), ("    ab".into(), vec![4..5]));
        let (text, marks) = drawn("a\u{202e}é", &[4..6]);
        assert_eq!(text, "a\\u{202e}é");
        assert_eq!(&text[marks[0].clone()], "é");
        assert_eq!(drawn("x", &[0..1]).1, vec![0..1]);
    }
}
