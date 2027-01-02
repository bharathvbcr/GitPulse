// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Draws the sidebar: a filter, the branch tabs, and one list of changed files,
//! branches and tags of which only the rows in sight are made.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    div, point, prelude::*, px, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, KeyBinding, Pixels, Role, ScrollHandle, SharedString, Stateful,
    Window,
};

use super::model::{
    age, count_in, flatten, group, leaf_name, Branch, Change, Filter, Folds, Row, Section, Tab, Tag,
};
use crate::explorer::filter_input::{FilterChanged, FilterInput};
use crate::explorer::text::{CODE_FONT, UI_FONT};
use crate::explorer::theme::Palette;

const WIDTH: Pixels = px(300.);
const ROW: f32 = 26.;
/// A branch has a second line.
const BRANCH_ROW: f32 = 40.;
/// Rows made above and below those in sight.
const OVERSCAN: f32 = 240.;
const INDENT: f32 = 12.;

/// A list that may not be there yet, or not at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Read<T> {
    #[default]
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Read<Vec<T>> {
    fn list(&self) -> &[T] {
        match self {
            Self::Ready(list) => list,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidebarState {
    pub changes: Read<Vec<Change>>,
    pub branches: Read<Vec<Branch>>,
    pub tags: Read<Vec<Tag>>,
    /// There are older tags than those listed.
    pub tags_truncated: bool,
}

/// How much each branch changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Churn {
    /// Lines added and deleted, by branch name.
    pub sizes: HashMap<String, (usize, usize)>,
    /// Whether every branch was reached. If not, ask again.
    pub is_all: bool,
}

/// What a person asked for. The view changes nothing in the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    OpenChange { path: String, staged: bool },
    SelectRef { name: String },
    SetPinned { name: String, pinned: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(no_json)]
pub enum SidebarCommand {
    Next,
    Previous,
    First,
    Last,
    Open,
    Close,
    Choose,
    Pin,
    Filter,
}

/// Binds the list's keys.
pub fn bind_keys(cx: &mut App) {
    let keys = [
        ("down", SidebarCommand::Next),
        ("up", SidebarCommand::Previous),
        ("home", SidebarCommand::First),
        ("end", SidebarCommand::Last),
        ("right", SidebarCommand::Open),
        ("left", SidebarCommand::Close),
        ("enter", SidebarCommand::Choose),
        ("space", SidebarCommand::Choose),
        ("p", SidebarCommand::Pin),
        ("/", SidebarCommand::Filter),
    ];
    cx.bind_keys(keys.map(|(key, command)| KeyBinding::new(key, command, Some("Sidebar"))));
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    Files {
        staged: bool,
        count: usize,
        of: usize,
        open: bool,
    },
    Change {
        staged: bool,
        change: usize,
    },
    Ref(Row),
    Note {
        id: &'static str,
        text: String,
        is_error: bool,
    },
}

pub struct SidebarView {
    state: SidebarState,
    pinned: BTreeSet<String>,
    folds: Folds,
    tab: Tab,
    filter: Entity<FilterInput>,
    sections: Vec<Section>,
    lines: Vec<Line>,
    /// What each line is called, made with it: a line holds places in the
    /// lists it was made from, which are not those of the next read.
    keys: Vec<String>,
    /// Where each line starts, and at the end, how tall they are together.
    tops: Vec<f32>,
    /// By [`Self::name`], so they stay on their row when others come and go.
    cursor: Option<String>,
    chosen: Option<String>,
    /// The branch tips whose sizes were asked for.
    measured: Vec<(String, String)>,
    scroll: ScrollHandle,
    chips: ScrollHandle,
    focus: FocusHandle,
}

impl EventEmitter<SidebarEvent> for SidebarView {}

impl Focusable for SidebarView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn now() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0., |time| time.as_secs_f64())
}

fn files_id(staged: bool) -> &'static str {
    if staged {
        "files:staged"
    } else {
        "files:unstaged"
    }
}

impl SidebarView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| FilterInput::new("Filter files and branches", cx));
        cx.subscribe(&filter, |this, _, _: &FilterChanged, cx| {
            this.rebuild(cx);
            this.scroll.set_offset(point(px(0.), px(0.)));
        })
        .detach();
        let mut this = Self {
            state: SidebarState::default(),
            pinned: BTreeSet::new(),
            folds: Folds::default(),
            tab: Tab::All,
            filter,
            sections: Vec::new(),
            lines: Vec::new(),
            keys: Vec::new(),
            tops: Vec::new(),
            cursor: None,
            chosen: None,
            measured: Vec::new(),
            scroll: ScrollHandle::new(),
            chips: ScrollHandle::new(),
            focus: cx.focus_handle().tab_stop(true),
        };
        this.rebuild(cx);
        this
    }

    pub fn state(&self) -> &SidebarState {
        &self.state
    }

    pub fn filter(&self) -> &Entity<FilterInput> {
        &self.filter
    }

    /// Draws a new read. The row at the top stays there, and a branch that has
    /// not moved keeps the size it was measured at.
    pub fn set_state(&mut self, mut state: SidebarState, cx: &mut Context<Self>) {
        if let Read::Ready(branches) = &mut state.branches {
            let old = self.state.branches.list().iter();
            let old: HashMap<_, _> = old.map(|b| ((&b.name, &b.tip), b.churn)).collect();
            for branch in branches.iter_mut().filter(|b| b.churn.is_none()) {
                let known = old.get(&(&branch.name, &branch.tip));
                branch.churn = known.copied().flatten();
            }
        }
        if state != self.state {
            self.state = state;
            self.rebuild(cx);
        }
    }

    fn tips(&self) -> Vec<(String, String)> {
        let branches = self.state.branches.list().iter();
        branches.map(|b| (b.name.clone(), b.tip.clone())).collect()
    }

    /// Whether a branch moved since the sizes were read.
    pub fn needs_churn(&self) -> bool {
        self.measured != self.tips()
    }

    /// Shows the sizes. Until all are in, [`Self::needs_churn`] stays true.
    pub fn set_churn(&mut self, read: Result<Churn, String>, cx: &mut Context<Self>) {
        // A failed read leaves the sizes out. The next one tries again.
        let Ok(Churn { sizes, is_all }) = read else {
            return;
        };
        if let Read::Ready(branches) = &mut self.state.branches {
            for branch in branches {
                branch.churn = sizes.get(&branch.name).copied().or(branch.churn);
            }
        }
        if is_all {
            self.measured = self.tips();
        }
        cx.notify();
    }

    pub fn set_pinned(&mut self, name: &str, pinned: bool, cx: &mut Context<Self>) {
        if pinned {
            self.pinned.insert(name.to_string());
        } else {
            self.pinned.remove(name);
        }
        self.rebuild(cx);
    }

    /// Makes the rows again, with the one at the top where it was.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let offset = f32::from(-self.scroll.offset().y);
        let top = self.line_at(offset);
        let anchor = self.keys.get(top).cloned();
        let within = offset - self.tops.get(top).copied().unwrap_or(0.);

        let filter = Filter::new(self.filter.read(cx).text(), self.tab);
        let (branches, tags) = (self.state.branches.list(), self.state.tags.list());
        self.sections = group(branches, tags, &self.pinned);
        let shown = filter.apply(&self.sections, branches, tags, now());
        let mut lines = self.file_lines(&filter);
        let rows = flatten(&shown, &self.folds).into_iter().map(Line::Ref);
        lines.extend(rows);
        lines.extend(self.notes(&filter, shown.is_empty()));

        let mut y = 0.;
        self.tops = lines
            .iter()
            .map(|line| {
                let top = y;
                y += match line {
                    Line::Ref(Row::Branch { .. }) => BRANCH_ROW,
                    _ => ROW,
                };
                top
            })
            .collect();
        self.tops.push(y);
        self.keys = lines.iter().map(|line| self.name(line)).collect();
        self.lines = lines;
        if let Some(key) = anchor.filter(|_| offset > 0.) {
            if let Some(at) = self.keys.iter().position(|other| *other == key) {
                let y = px(-(self.tops[at] + within));
                self.scroll.set_offset(point(px(0.), y));
            }
        }
        cx.notify();
    }

    fn file_lines(&self, filter: &Filter) -> Vec<Line> {
        let changes = self.state.changes.list();
        let mut lines = Vec::new();
        for staged in [true, false] {
            let is_on = |change: &Change| {
                if staged {
                    change.is_staged
                } else {
                    change.has_unstaged()
                }
            };
            let on_side: Vec<usize> = (0..changes.len())
                .filter(|at| is_on(&changes[*at]))
                .collect();
            if on_side.is_empty() {
                continue;
            }
            let of = on_side.len();
            let shown = on_side
                .into_iter()
                .filter(|at| filter.takes_path(&changes[*at].path));
            let shown: Vec<usize> = shown.collect();
            let open = self.folds.is_open(files_id(staged));
            let count = shown.len();
            lines.push(Line::Files {
                staged,
                count,
                of,
                open,
            });
            if open {
                let shown = shown.into_iter();
                lines.extend(shown.map(|change| Line::Change { staged, change }));
            }
        }
        lines
    }

    /// What is missing, and why: an empty list says nothing by itself.
    fn notes(&self, filter: &Filter, no_refs: bool) -> Vec<Line> {
        let note = |id, text: &str| Line::Note {
            id,
            text: text.to_string(),
            is_error: false,
        };
        let mut notes = Vec::new();
        match &self.state.changes {
            Read::Loading => notes.push(note("files-loading", "Reading changed files\u{2026}")),
            Read::Ready(files) if files.is_empty() => {
                notes.push(note("files-none", "No changed files"));
            }
            _ => {}
        }
        match &self.state.branches {
            Read::Loading => notes.push(note("refs-loading", "Reading branches\u{2026}")),
            Read::Ready(_) if no_refs => {
                let text = if filter.is_empty() {
                    "No branches yet"
                } else {
                    "No branches match"
                };
                notes.push(note("refs-none", text));
            }
            _ => {}
        }
        if self.state.tags_truncated {
            notes.push(note("tags-cut", "Older tags are not listed"));
        }
        let failures = [
            (
                "files-failed",
                "Changed files",
                error_of(&self.state.changes),
            ),
            ("refs-failed", "Branches", error_of(&self.state.branches)),
            ("tags-failed", "Tags", error_of(&self.state.tags)),
        ];
        for (id, what, error) in failures {
            if let Some(error) = error {
                notes.push(Line::Note {
                    id,
                    text: format!("{what} could not be read: {error}"),
                    is_error: true,
                });
            }
        }
        notes
    }

    /// Names a line, whatever else is in the list.
    fn name(&self, line: &Line) -> String {
        match line {
            Line::Files { staged, .. } => files_id(*staged).to_string(),
            Line::Change { staged, change } => {
                format!(
                    "{}/{}",
                    files_id(*staged),
                    self.state.changes.list()[*change].path
                )
            }
            Line::Ref(Row::Section { id, .. } | Row::Folder { id, .. }) => format!("at {id}"),
            Line::Ref(Row::Branch {
                section, branch, ..
            }) => format!("{section} {}", self.state.branches.list()[*branch].name),
            Line::Ref(Row::Tag { tag }) => format!("tag {}", self.state.tags.list()[*tag].name),
            Line::Note { id, .. } => (*id).to_string(),
        }
    }

    /// The line that `y` of the list is in.
    fn line_at(&self, y: f32) -> usize {
        self.tops.partition_point(|top| *top <= y).saturating_sub(1)
    }

    fn cursor_at(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        self.keys.iter().position(|key| key == cursor)
    }

    fn move_to(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(key) = self.keys.get(at) else {
            return;
        };
        self.cursor = Some(key.clone());
        let view = f32::from(self.scroll.bounds().size.height);
        let (top, bottom) = (self.tops[at], self.tops[at + 1]);
        let y = f32::from(-self.scroll.offset().y);
        let y = y.min(top).max(bottom - view);
        self.scroll.set_offset(point(px(0.), px(-y)));
        cx.notify();
    }

    fn fold(&mut self, at: usize, open: Option<bool>, cx: &mut Context<Self>) -> bool {
        let (id, is_open) = match &self.lines[at] {
            Line::Files { staged, open, .. } => (files_id(*staged).to_string(), *open),
            Line::Ref(Row::Section { id, open, .. } | Row::Folder { id, open, .. }) => {
                (id.clone(), *open)
            }
            _ => return false,
        };
        let open = open.unwrap_or(!is_open);
        if open == is_open {
            return false;
        }
        self.folds.set(&id, open);
        self.rebuild(cx);
        true
    }

    /// Does what a click on a row does.
    fn choose(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(line) = self.lines.get(at) else {
            return;
        };
        let key = self.keys[at].clone();
        self.cursor = Some(key.clone());
        let event = match line {
            Line::Change { staged, change } => SidebarEvent::OpenChange {
                path: self.state.changes.list()[*change].path.clone(),
                staged: *staged,
            },
            Line::Ref(Row::Branch { branch, .. }) => SidebarEvent::SelectRef {
                name: self.state.branches.list()[*branch].name.clone(),
            },
            Line::Ref(Row::Tag { tag }) => SidebarEvent::SelectRef {
                name: self.state.tags.list()[*tag].name.clone(),
            },
            _ => {
                self.fold(at, None, cx);
                return;
            }
        };
        self.chosen = Some(key);
        cx.emit(event);
        cx.notify();
    }

    fn run(&mut self, command: &SidebarCommand, window: &mut Window, cx: &mut Context<Self>) {
        if *command == SidebarCommand::Filter {
            return window.focus(&self.filter.focus_handle(cx), cx);
        }
        let Some(last) = self.lines.len().checked_sub(1) else {
            return;
        };
        let cursor = self.cursor_at();
        let at = cursor.unwrap_or(0);
        match command {
            SidebarCommand::Next => self.move_to(cursor.map_or(0, |at| (at + 1).min(last)), cx),
            SidebarCommand::Previous => self.move_to(at.saturating_sub(1), cx),
            SidebarCommand::First => self.move_to(0, cx),
            SidebarCommand::Last => self.move_to(last, cx),
            SidebarCommand::Open => {
                self.fold(at, Some(true), cx);
            }
            SidebarCommand::Close => {
                // From inside a part, out to its head.
                if !self.fold(at, Some(false), cx) {
                    self.move_to(self.head_of(at), cx);
                }
            }
            SidebarCommand::Choose => self.choose(at, cx),
            SidebarCommand::Pin => {
                if let Line::Ref(Row::Branch { branch, .. }) = &self.lines[at] {
                    let name = self.state.branches.list()[*branch].name.clone();
                    let pinned = !self.pinned.contains(&name);
                    cx.emit(SidebarEvent::SetPinned { name, pinned });
                }
            }
            SidebarCommand::Filter => {}
        }
    }

    /// The nearest line above that this one is under.
    fn head_of(&self, at: usize) -> usize {
        let depth = |line: &Line| match line {
            Line::Files { .. } | Line::Ref(Row::Section { .. }) => 0,
            Line::Ref(Row::Folder { depth, .. } | Row::Branch { depth, .. }) => depth + 1,
            Line::Change { .. } | Line::Ref(Row::Tag { .. }) => 1,
            Line::Note { .. } => 0,
        };
        let own = depth(&self.lines[at]);
        let above = (0..at).rev().find(|above| depth(&self.lines[*above]) < own);
        above.unwrap_or(at)
    }

    /// How far down the list is scrolled. The handle can hold more than there
    /// is, after a hard flick or when rows go: the box takes that back only once
    /// the rows are made, and rows made for the raw value are out of sight.
    fn scrolled(&self) -> f32 {
        let total = self.tops.last().copied().unwrap_or(0.);
        let view = f32::from(self.scroll.bounds().size.height);
        let y = f32::from(-self.scroll.offset().y);
        y.min(total - view).max(0.)
    }

    /// The lines to make for a window this tall, which the list cannot outgrow.
    fn in_sight(&self, height: f32) -> Range<usize> {
        let y = self.scrolled();
        let first = self.line_at((y - OVERSCAN).max(0.));
        let end = self.line_at(y + height + OVERSCAN) + 1;
        first..end.min(self.lines.len())
    }

    fn draw_line(&self, at: usize, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let line = &self.lines[at];
        let key = self.keys[at].clone();
        let is_cursor = self.cursor.as_ref() == Some(&key);
        let is_chosen = self.chosen.as_ref() == Some(&key);
        let hover = palette.hover;
        let row = div()
            .id(SharedString::from(key))
            .debug_selector(move || format!("sidebar-row-{at}"))
            .role(Role::TreeItem)
            .absolute()
            .top(px(self.tops[at]))
            .left_0()
            .right_0()
            .h(px(self.tops[at + 1] - self.tops[at]))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .when(is_chosen, |this| this.bg(palette.selection))
            .when(is_cursor, |this| {
                this.aria_active_descendant()
                    .border_1()
                    .border_color(palette.accent)
                    .rounded(px(4.))
            });
        if let Line::Note { text, is_error, .. } = line {
            let color = if *is_error {
                palette.danger
            } else {
                palette.muted
            };
            return row
                .aria_label(text.clone())
                .text_color(color)
                .child(div().min_w_0().truncate().child(text.clone()))
                .into_any_element();
        }
        let row = row
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.choose(at, cx);
            }));
        match line {
            Line::Files {
                staged,
                count,
                of,
                open,
            } => {
                let name = if *staged { "Staged" } else { "Changes" };
                let count = if count == of {
                    count.to_string()
                } else {
                    format!("{count} of {of}")
                };
                head(row, name, &count, *open, 0, palette)
            }
            Line::Change { staged, change } => {
                let change = &self.state.changes.list()[*change];
                draw_change(row, change, *staged, palette)
            }
            Line::Ref(Row::Section {
                label, count, open, ..
            }) => head(row, label, &count.to_string(), *open, 0, palette),
            Line::Ref(Row::Folder {
                depth,
                label,
                count,
                open,
                ..
            }) => head(row, label, &count.to_string(), *open, depth + 1, palette),
            Line::Ref(Row::Branch { depth, branch, .. }) => {
                let branch = &self.state.branches.list()[*branch];
                let is_pinned = self.pinned.contains(&branch.name);
                draw_branch(row, branch, *depth, is_pinned, palette)
            }
            Line::Ref(Row::Tag { tag }) => {
                let tag = &self.state.tags.list()[*tag];
                let ahead = tag.ahead_of_base.filter(|ahead| *ahead > 0);
                row.aria_label(tag.name.clone())
                    .pl(px(8. + INDENT))
                    .child(div().flex_1().min_w_0().truncate().child(tag.name.clone()))
                    .children(ahead.map(|ahead| mark(format!("+{ahead}"), palette.muted)))
            }
            Line::Note { .. } => row,
        }
        .into_any_element()
    }

    fn draw_tabs(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now();
        let tabs = [
            (Tab::All, "All"),
            (Tab::Local, "Local"),
            (Tab::Remote, "Remote"),
            (Tab::Pinned, "Pinned"),
            (Tab::Active, "Active"),
            (Tab::Stale, "Stale"),
        ];
        let branches = self.state.branches.list();
        let hover = palette.hover;
        let drawn = tabs
            .into_iter()
            .enumerate()
            .filter_map(|(at, (tab, name))| {
                let count = count_in(tab, branches, &self.pinned, now);
                let is_on = self.tab == tab;
                if tab == Tab::Pinned && count == 0 && !is_on {
                    return None;
                }
                let label = if tab == Tab::All {
                    name.to_string()
                } else {
                    format!("{name} ({count})")
                };
                Some(
                    div()
                        .id(("sidebar-tab", at))
                        .debug_selector(move || format!("sidebar-tab-{at}"))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .aria_selected(is_on)
                        .flex_none()
                        .px(px(7.))
                        .py(px(1.))
                        .rounded_full()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(if is_on { palette.accent } else { palette.muted })
                        .when(is_on, |this| this.bg(palette.selection))
                        .hover(move |style| style.bg(hover))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tab = tab;
                            this.rebuild(cx);
                            this.scroll.set_offset(point(px(0.), px(0.)));
                        })),
                )
            });
        div()
            .id("sidebar-tabs")
            .flex()
            .flex_none()
            .gap(px(2.))
            .px(px(6.))
            .pb(px(4.))
            .overflow_x_scroll()
            .track_scroll(&self.chips)
            .children(drawn.collect::<Vec<_>>())
    }
}

fn error_of<T>(read: &Read<T>) -> Option<&str> {
    match read {
        Read::Failed(error) => Some(error),
        _ => None,
    }
}

fn mark(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .text_size(px(10.))
        .text_color(color)
        .child(text.into())
}

fn sizes((added, deleted): (usize, usize), palette: &Palette) -> Vec<Div> {
    let added = (added > 0).then(|| mark(format!("+{added}"), palette.ok));
    let deleted = (deleted > 0).then(|| mark(format!("\u{2212}{deleted}"), palette.danger));
    added.into_iter().chain(deleted).collect()
}

fn head(
    row: Stateful<Div>,
    name: &str,
    count: &str,
    open: bool,
    depth: usize,
    palette: &Palette,
) -> Stateful<Div> {
    row.aria_label(format!("{name}, {count}"))
        .aria_expanded(open)
        .pl(px(8. + INDENT * depth as f32))
        .text_color(palette.muted)
        .when(depth == 0, |this| this.font_weight(FontWeight::SEMIBOLD))
        .child(if open { "\u{25be}" } else { "\u{25b8}" })
        .child(div().min_w_0().truncate().child(name.to_string()))
        .child(mark(count.to_string(), palette.muted))
}

fn draw_change(
    row: Stateful<Div>,
    change: &Change,
    staged: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let letter = change.letter(staged);
    let color = match letter {
        '!' | 'U' => palette.warn,
        'A' | '?' => palette.ok,
        'D' => palette.danger,
        _ => palette.info,
    };
    let (folder, name) = change
        .path
        .rsplit_once('/')
        .unwrap_or(("", change.path.as_str()));
    let size = if staged {
        change.staged
    } else {
        change.unstaged
    };
    let mut label = change.path.clone();
    if change.is_conflicted {
        label.push_str(", conflict");
    }
    if let Some(warning) = &change.warning {
        label.push_str(&format!(", {warning}"));
    }
    row.aria_label(label)
        .pl(px(8. + INDENT))
        .child(
            div()
                .flex_none()
                .w(px(10.))
                .font_family(CODE_FONT)
                .text_color(color)
                .child(letter.to_string()),
        )
        // The name is what must be readable; its folder gives way first.
        .child(
            div()
                .flex_none()
                .max_w(px(180.))
                .truncate()
                .when(change.is_conflicted, |this| this.text_color(palette.warn))
                .child(name.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(10.))
                .text_color(palette.muted)
                .child(folder.to_string()),
        )
        // Counts known to be too low say so.
        .children(
            change
                .warning
                .as_ref()
                .map(|_| mark("\u{2265}", palette.warn)),
        )
        .children(sizes(size, palette))
}

fn draw_branch(
    row: Stateful<Div>,
    branch: &Branch,
    depth: usize,
    is_pinned: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let mut label = branch.name.clone();
    if branch.is_current {
        label.push_str(", checked out");
    }
    if branch.ahead > 0 {
        label.push_str(&format!(", {} ahead", branch.ahead));
    }
    if branch.behind > 0 {
        label.push_str(&format!(", {} behind", branch.behind));
    }
    if branch.upstream_gone {
        label.push_str(", upstream is gone");
    }
    let about = [age(branch.timestamp, now()), Some(branch.author.clone())];
    let about = about.into_iter().flatten().filter(|text| !text.is_empty());
    let mut about = about.collect::<Vec<_>>().join(" \u{b7} ");
    if !branch.summary.is_empty() {
        about.push_str(&format!(" \u{b7} {}", branch.summary));
    }
    let arrows = [
        (branch.ahead > 0).then(|| mark(format!("\u{2191}{}", branch.ahead), palette.ok)),
        (branch.behind > 0).then(|| mark(format!("\u{2193}{}", branch.behind), palette.warn)),
        branch.upstream_gone.then(|| mark("gone", palette.danger)),
        branch.is_default.then(|| mark("default", palette.muted)),
    ];
    let first = div()
        .flex()
        .items_center()
        .gap(px(5.))
        .when(branch.is_current, |this| {
            this.text_color(palette.accent)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .children(is_pinned.then(|| mark("\u{2605}", palette.warn)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(leaf_name(branch).to_string()),
        )
        .children(arrows.into_iter().flatten());
    let second = div()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(10.))
                .text_color(palette.muted)
                .child(about),
        )
        .children(sizes(branch.churn.unwrap_or_default(), palette));
    row.aria_label(label)
        .pl(px(8. + INDENT * (depth + 1) as f32))
        .child(div().flex_1().min_w_0().child(first).child(second))
}

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let height = f32::from(window.viewport_size().height);
        let rows = self.in_sight(height);
        let rows: Vec<_> = rows.map(|at| self.draw_line(at, &palette, cx)).collect();
        let total = self.tops.last().copied().unwrap_or(0.);
        div()
            .debug_selector(|| "sidebar".to_string())
            .w(WIDTH)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .text_color(palette.text)
            .text_size(px(12.))
            .font_family(UI_FONT)
            .child(div().flex_none().p(px(6.)).child(self.filter.clone()))
            .child(self.draw_tabs(&palette, cx))
            .child(
                div()
                    .id("sidebar-list")
                    .debug_selector(|| "sidebar-list".to_string())
                    .key_context("Sidebar")
                    .track_focus(&self.focus)
                    .role(Role::Tree)
                    .aria_label("Changed files and branches")
                    .on_action(cx.listener(Self::run))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().relative().w_full().h(px(total)).children(rows)),
            )
    }
}

#[cfg(test)]
impl SidebarView {
    pub(super) fn in_sight_count(&self) -> usize {
        self.in_sight(500.).len()
    }

    /// The row at the top of the list, and how far it is above it.
    pub(super) fn top_row_for_test(&self, _: Pixels) -> (String, f32) {
        let y = f32::from(-self.scroll.offset().y);
        let at = self.line_at(y);
        (self.keys[at].clone(), y - self.tops[at])
    }

    pub(super) fn notes_for_test(&self) -> Vec<String> {
        let notes = self.lines.iter().filter_map(|line| match line {
            Line::Note { text, .. } => Some(text.clone()),
            _ => None,
        });
        notes.collect()
    }
}
