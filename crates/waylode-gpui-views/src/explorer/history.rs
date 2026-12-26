// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commits that changed one file, and the version chosen from them.
//!
//! The panel is the list with its Older and Newer buttons. The version is a
//! read-only document of its own, drawn where the editor was; the editor's
//! draft, undo and place are never touched. `selected` is what was asked for
//! and `shown` what has been read, so a slow read keeps the last version on
//! screen under its own name.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, uniform_list, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Pixels, Role, ScrollStrategy, SharedString, Subscription, Task,
    UniformListScrollHandle, Window,
};
use waylode_explorer::buffer::TextBuffer;
use waylode_explorer::margin::{date_time, nearest_line, short_age};

use super::backend::{ExplorerBackend, FileChangeKind, HistoryEntry, HistoryPage};
use super::document::{Document, Loaded};
use super::editor::{Beside, CodeEditor};
use super::margin::{Margin, Subject};
use super::margin_view::EditorEvent;
use super::settings::EditorSettings;
use super::theme::Palette;
use super::ui::button;

const ROW_HEIGHT: Pixels = px(42.);
/// Commits asked for at a time.
pub const PAGE: usize = 100;
/// Rows left below the view when the next page is asked for.
const LOAD_AHEAD: usize = 12;

const OLD_VERSION: &str = "this is an old version of the file.";

/// What a key does in the list of commits.
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_explorer, no_json)]
pub enum HistoryCommand {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Open,
    Close,
}

/// What the panel tells the explorer around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEvent {
    Close,
    Announce(String),
    OpenRevision { commit: String, path: String },
}

impl EventEmitter<HistoryEvent> for FileHistory {}

/// Where Older or Newer leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    To(usize),
    Current,
    /// To a commit past those read so far.
    Load,
}

/// `at` is the place of the chosen version among `count`, newest first: `None`
/// for the current file, and `Some(None)` for a version the list lacks.
fn step(at: Option<Option<usize>>, older: bool, count: usize, has_more: bool) -> Option<Step> {
    let next = match (at, older) {
        (None, false) => return None,
        (None, true) => 0,
        (Some(None | Some(0)), false) => return Some(Step::Current),
        (Some(None), true) => return None,
        (Some(Some(at)), false) => at - 1,
        (Some(Some(at)), true) => at + 1,
    };
    if next < count {
        Some(Step::To(next))
    } else {
        has_more.then_some(Step::Load)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// The file as it is now.
    Current,
    Commit(usize),
    /// Under the commit that gave the file its newer name.
    Rename(usize),
    /// Older commits exist past those read.
    More,
}

impl Row {
    /// Whether the arrow keys stop here.
    fn is_stop(self) -> bool {
        !matches!(self, Self::Rename(_))
    }
}

fn rows_of(entries: &[HistoryEntry], has_more: bool) -> Vec<Row> {
    let mut rows = vec![Row::Current];
    for (at, entry) in entries.iter().enumerate() {
        rows.push(Row::Commit(at));
        if entry.previous_path.is_some() {
            rows.push(Row::Rename(at));
        }
    }
    if has_more {
        rows.push(Row::More);
    }
    rows
}

enum ListState {
    Loading,
    Failed(String),
    Ready,
}

/// One version as it was read.
pub struct Version {
    pub entry: HistoryEntry,
    /// `None` when the commit deleted the file.
    pub file: Option<VersionFile>,
}

pub struct VersionFile {
    pub document: Entity<Document>,
    pub editor: Entity<CodeEditor>,
    _events: Subscription,
}

pub struct FileHistory {
    path: String,
    backend: Arc<dyn ExplorerBackend>,
    settings: Entity<EditorSettings>,
    /// The editor whose place a version opens at.
    current: Entity<CodeEditor>,

    state: ListState,
    entries: Vec<HistoryEntry>,
    rows: Vec<Row>,
    has_more: bool,
    shallow: bool,
    /// Every page of one list is asked from the commit the first one began at.
    revision: Option<String>,
    /// Reading older commits failed; those already read stay.
    more_error: Option<String>,
    /// The list could not be read again, so it may be out of date.
    stale: Option<String>,
    list: Option<Task<()>>,
    loading_more: bool,

    selected: Option<HistoryEntry>,
    shown: Option<Version>,
    version: Option<Task<()>>,
    /// Older was asked for past the end of what is read.
    step_when_read: bool,
    /// Why a request led nowhere.
    note: Option<String>,

    /// The row the arrow keys are on.
    cursor: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    now: i64,
}

pub fn short_id(commit: &str) -> &str {
    let end = commit
        .char_indices()
        .nth(7)
        .map_or(commit.len(), |(at, _)| at);
    &commit[..end]
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().cast_signed())
}

fn same_version(a: &HistoryEntry, b: &HistoryEntry) -> bool {
    a.commit == b.commit && a.path == b.path
}

impl FileHistory {
    pub fn new(
        current: Entity<CodeEditor>,
        settings: Entity<EditorSettings>,
        backend: Arc<dyn ExplorerBackend>,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = current.read(cx).document().read(cx).path().to_string();
        let mut this = Self {
            path,
            backend,
            settings,
            current,
            state: ListState::Loading,
            entries: Vec::new(),
            rows: Vec::new(),
            has_more: false,
            shallow: false,
            revision: None,
            more_error: None,
            stale: None,
            list: None,
            loading_more: false,
            selected: None,
            shown: None,
            version: None,
            step_when_read: false,
            note: None,
            cursor: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            now: now(),
        };
        this.reload(cx);
        this
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn selected(&self) -> Option<&HistoryEntry> {
        self.selected.as_ref()
    }

    /// The version to draw in the editor's place, while one is chosen.
    pub fn shown(&self) -> Option<&Version> {
        self.shown.as_ref().filter(|_| self.selected.is_some())
    }

    pub fn shown_editor(&self) -> Option<&Entity<CodeEditor>> {
        Some(&self.shown()?.file.as_ref()?.editor)
    }

    /// Why the list is missing, partial or out of date.
    pub fn problem(&self) -> Option<&str> {
        match &self.state {
            ListState::Failed(message) => Some(message),
            _ => self.stale.as_deref().or(self.more_error.as_deref()),
        }
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    // The list

    /// Reads the list again, as far as it was read. What is on screen stays
    /// until the answer is in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, ListState::Ready) {
            self.state = ListState::Loading;
        }
        self.loading_more = false;
        self.more_error = None;
        let wanted = self.entries.len().max(PAGE);
        self.ask(None, 0, wanted, cx);
    }

    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.loading_more || self.list.is_some() || !self.has_more {
            return;
        }
        self.loading_more = true;
        self.more_error = None;
        self.ask(self.revision.clone(), self.entries.len(), PAGE, cx);
    }

    /// Reads `wanted` entries after `skip`. Replacing the task drops the
    /// answer of an older request.
    fn ask(
        &mut self,
        revision: Option<String>,
        skip: usize,
        wanted: usize,
        cx: &mut Context<Self>,
    ) {
        let (backend, path) = (self.backend.clone(), self.path.clone());
        self.list = Some(cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move {
                    let mut all = HistoryPage {
                        revision,
                        has_more: true,
                        ..HistoryPage::default()
                    };
                    // A host may answer with less than it was asked for.
                    while all.has_more && all.entries.len() < wanted {
                        let read = all.entries.len();
                        let page = backend.history(
                            &path,
                            all.revision.as_deref(),
                            skip + read,
                            wanted - read,
                        )?;
                        if page.has_more && page.entries.is_empty() {
                            return Err("The history stopped short of its end.".to_string());
                        }
                        all.entries.extend(page.entries);
                        all.has_more = page.has_more;
                        all.shallow = page.shallow;
                        all.revision = all.revision.or(page.revision);
                    }
                    Ok(all)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.list = None;
                this.take_page(skip > 0, answer, cx);
            });
        }));
        cx.notify();
    }

    fn take_page(
        &mut self,
        is_more: bool,
        answer: Result<HistoryPage, String>,
        cx: &mut Context<Self>,
    ) {
        self.loading_more = false;
        let step_now = std::mem::take(&mut self.step_when_read);
        match answer {
            Ok(page) => {
                let kept = self.rows.get(self.cursor).copied();
                let on = match kept {
                    Some(Row::Commit(at)) if !is_more => self.entries.get(at).cloned(),
                    _ => None,
                };
                if is_more {
                    self.entries.extend(page.entries);
                } else {
                    self.entries = page.entries;
                    self.revision = page.revision;
                }
                self.has_more = page.has_more;
                self.shallow = page.shallow;
                self.stale = None;
                self.state = ListState::Ready;
                self.now = now();
                self.rows = rows_of(&self.entries, self.has_more);
                if let Some(entry) = on {
                    self.cursor = self.row_of(&entry).unwrap_or(0);
                }
                self.cursor = self.cursor.min(self.rows.len() - 1);
                if step_now {
                    self.step(true, cx);
                }
            }
            Err(message) if is_more => self.more_error = Some(message),
            Err(message) if matches!(self.state, ListState::Ready) => self.stale = Some(message),
            Err(message) => self.state = ListState::Failed(message),
        }
        cx.notify();
    }

    fn index_of(&self, entry: &HistoryEntry) -> Option<usize> {
        self.entries.iter().position(|it| same_version(it, entry))
    }

    fn row_of(&self, entry: &HistoryEntry) -> Option<usize> {
        let at = self.index_of(entry)?;
        self.rows.iter().position(|row| *row == Row::Commit(at))
    }

    // Versions

    fn next_step(&self, older: bool) -> Option<Step> {
        let at = self.selected.as_ref().map(|entry| self.index_of(entry));
        step(at, older, self.entries.len(), self.has_more)
    }

    fn can_step(&self, older: bool) -> bool {
        self.next_step(older).is_some() || (older && matches!(self.state, ListState::Loading))
    }

    pub fn step(&mut self, older: bool, cx: &mut Context<Self>) {
        self.step_when_read = false;
        if older && matches!(self.state, ListState::Loading) {
            self.step_when_read = true;
            return;
        }
        match self.next_step(older) {
            Some(Step::To(at)) => {
                let entry = self.entries[at].clone();
                self.select(entry, cx);
            }
            Some(Step::Current) => self.back_to_current(cx),
            Some(Step::Load) => {
                self.step_when_read = true;
                self.load_more(cx);
            }
            None => {
                let said = if older {
                    "There is no older version."
                } else {
                    "This is the current file."
                };
                cx.emit(HistoryEvent::Announce(said.to_string()));
            }
        }
    }

    pub fn back_to_current(&mut self, cx: &mut Context<Self>) {
        self.version = None;
        self.selected = None;
        self.shown = None;
        self.note = None;
        self.step_when_read = false;
        self.cursor = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub fn select(&mut self, entry: HistoryEntry, cx: &mut Context<Self>) {
        self.note = None;
        if let Some(row) = self.row_of(&entry) {
            self.cursor = row;
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.selected = Some(entry.clone());
        if entry.change == FileChangeKind::Deleted {
            self.version = None;
            self.shown = Some(Version { entry, file: None });
            cx.notify();
            return;
        }
        let backend = self.backend.clone();
        // A newer choice drops the answer of one still being read.
        self.version = Some(cx.spawn(async move |this, cx| {
            let (path, commit) = (entry.path.clone(), entry.commit.clone());
            let content = cx
                .background_spawn(async move { backend.read_at(&path, &commit) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let file = this.open_version(&entry, content, cx);
                this.shown = Some(Version {
                    entry,
                    file: Some(file),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_version(
        &mut self,
        entry: &HistoryEntry,
        content: Result<super::backend::FileContent, String>,
        cx: &mut Context<Self>,
    ) -> VersionFile {
        let backend = self.backend.clone();
        let document = cx.new(|cx| {
            let mut document = Document::version_of(&entry.path, backend.clone(), OLD_VERSION);
            let load = document.begin_load();
            let loaded = Loaded {
                content,
                preview: None,
            };
            document.finish_load(load, loaded, cx);
            document
        });
        let previous = entry.previous_path.clone().or(Some(entry.path.clone()));
        let subject = Subject::Version {
            path: entry.path.clone(),
            commit: entry.commit.clone(),
            previous_path: previous.filter(|_| entry.change != FileChangeKind::Added),
        };
        let settings = self.settings.clone();
        let margin =
            cx.new(|cx| Margin::new(subject, document.clone(), settings.clone(), backend, cx));
        let beside = Beside {
            settings,
            margin,
            guards: None,
        };
        let place = self.place_in(&document, cx);
        let editor = cx.new(|cx| {
            let mut editor = CodeEditor::new(document.clone(), beside, cx);
            editor.show_from(place, cx);
            editor
        });
        let _events = cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
            cx.emit(match event.clone() {
                EditorEvent::Announce(text) => HistoryEvent::Announce(text),
                EditorEvent::OpenRevision { commit, path } => {
                    HistoryEvent::OpenRevision { commit, path }
                }
            });
        });
        VersionFile {
            document,
            editor,
            _events,
        }
    }

    /// The line of a version that stands where the reader is in the last one,
    /// or in the current file.
    fn place_in(&self, version: &Entity<Document>, cx: &App) -> usize {
        let lines = |document: &Entity<Document>| -> Vec<String> {
            let text = document.read(cx).buffer().map(TextBuffer::text);
            let text = text.unwrap_or_default();
            text.split('\n').map(str::to_string).collect()
        };
        let from = self.shown_editor().unwrap_or(&self.current).read(cx);
        match from.top_line() {
            0 => 0,
            top => nearest_line(&lines(from.document()), &lines(version), top),
        }
    }

    /// Shows the file as `commit` has it at `path`: any commit, not only one
    /// that changed the file. What the file was then is what the last commit
    /// to change it had left.
    pub fn open_at(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        self.note = None;
        let known = self
            .entries
            .iter()
            .find(|entry| entry.commit == commit && entry.path == path);
        if let Some(entry) = known.cloned() {
            self.select(entry, cx);
            return;
        }
        let backend = self.backend.clone();
        self.version = Some(cx.spawn(async move |this, cx| {
            let place = format!("{path} at {}", short_id(&commit));
            let answer = cx
                .background_spawn(async move { backend.history(&path, Some(&commit), 0, 1) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match answer.map(|page| page.entries.into_iter().next()) {
                    Ok(Some(entry)) => this.select(entry, cx),
                    Ok(None) => this.note = Some(format!("No commit has {place}.")),
                    Err(message) => {
                        this.note = Some(format!("Couldn't read {place}: {message}"));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// "Version 3 of 40+": the plus says older commits are not read yet.
    fn label_of(&self, entry: &HistoryEntry) -> String {
        match self.index_of(entry) {
            Some(at) => format!(
                "Version {} of {}{}",
                at + 1,
                self.entries.len(),
                if self.has_more { "+" } else { "" }
            ),
            None => format!("Version {}", short_id(&entry.commit)),
        }
    }

    /// The line over an old version, so it is never taken for the file.
    pub fn banner_text(&self) -> Option<String> {
        let selected = self.selected.as_ref()?;
        let shown = self.shown().map(|version| &version.entry);
        let Some(entry) = shown.filter(|shown| same_version(shown, selected)) else {
            let label = self.label_of(selected).to_lowercase();
            return Some(format!("Opening {label}\u{2026}"));
        };
        let kind = if self.index_of(entry) == Some(0) {
            "Newest commit"
        } else {
            "Old version"
        };
        let summary = if entry.summary.is_empty() {
            "(no message)"
        } else {
            &entry.summary
        };
        Some(format!(
            "{kind}, read-only \u{b7} {} \u{b7} {} \u{b7} {summary}",
            date_time(entry.timestamp),
            short_id(&entry.commit)
        ))
    }

    // Keys

    pub fn run(&mut self, command: &HistoryCommand, _: &mut Window, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        let page = {
            let height = self.scroll.0.borrow().base_handle.bounds().size.height;
            ((height / ROW_HEIGHT) as usize).saturating_sub(1).max(1)
        };
        let at = self.cursor.min(last);
        let (to, forward) = match command {
            HistoryCommand::Up => (at.saturating_sub(1), false),
            HistoryCommand::Down => (at + 1, true),
            HistoryCommand::PageUp => (at.saturating_sub(page), false),
            HistoryCommand::PageDown => (at + page, true),
            HistoryCommand::Home => (0, false),
            HistoryCommand::End => (last, true),
            HistoryCommand::Open => {
                self.open_row(at, cx);
                return;
            }
            HistoryCommand::Close => {
                cx.emit(HistoryEvent::Close);
                return;
            }
        };
        if self.rows.is_empty() {
            return;
        }
        let mut to = to.min(last);
        // A row that only says something is passed over, unless it is the end.
        while !self.rows[to].is_stop() {
            to = if forward && to < last {
                to + 1
            } else {
                to.saturating_sub(1)
            };
            if !forward || to == last {
                break;
            }
        }
        if self.rows[to].is_stop() {
            self.cursor = to;
            self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn open_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.cursor = row;
        match self.rows.get(row) {
            Some(Row::Current) => self.back_to_current(cx),
            Some(Row::Commit(at)) => {
                let entry = self.entries[*at].clone();
                self.select(entry, cx);
            }
            Some(Row::More) => self.load_more(cx),
            Some(Row::Rename(_)) | None => {}
        }
    }

    // Drawing

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        // Not after a failure: that is asked again only by a person.
        if range.end + LOAD_AHEAD >= self.rows.len() && self.more_error.is_none() {
            self.load_more(cx);
        }
        let palette = Palette::of(window);
        let focused = self.focus.is_focused(window);
        range
            .map(|at| self.draw_row(at, focused, &palette, cx))
            .collect()
    }

    fn draw_row(
        &self,
        at: usize,
        focused: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let row = self.rows.get(at).copied().unwrap_or(Row::Current);
        let is_shown = match row {
            Row::Current => self.selected.is_none(),
            Row::Commit(at) => self
                .selected
                .as_ref()
                .is_some_and(|entry| same_version(entry, &self.entries[at])),
            Row::Rename(_) | Row::More => false,
        };
        let (title, detail, counts) = self.row_text(row, cx);
        let mut label = title.clone();
        if !detail.is_empty() {
            label.push_str(&format!(", {detail}"));
        }
        if let Some((added, removed)) = counts {
            label.push_str(&format!(", {added} lines added, {removed} removed"));
        }
        let hover = palette.hover;
        let on_cursor = at == self.cursor && focused;
        div()
            .id(at)
            .debug_selector(move || format!("history-row-{at}"))
            .role(if row.is_stop() {
                Role::ListBoxOption
            } else {
                Role::Note
            })
            .aria_label(label)
            .aria_selected(is_shown)
            .when(on_cursor, |this| this.aria_active_descendant())
            .h(ROW_HEIGHT)
            .w_full()
            .px(px(10.))
            .flex()
            .flex_col()
            .justify_center()
            .border_1()
            .border_color(if on_cursor {
                palette.accent
            } else {
                gpui::transparent_black()
            })
            .when(is_shown, |this| this.bg(palette.selection))
            .when(row.is_stop(), |this| {
                this.cursor_pointer()
                    .when(!is_shown, |this| this.hover(move |style| style.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_row(at, cx)))
            })
            .child(
                div()
                    .truncate()
                    // Weight as well as colour says which one is on screen.
                    .when(is_shown, |this| this.font_weight(FontWeight::BOLD))
                    .when(matches!(row, Row::Rename(_)), |this| {
                        this.text_color(palette.info)
                    })
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .text_color(palette.muted)
                    .child(div().flex_1().min_w_0().truncate().child(detail))
                    .children(counts.map(|(added, removed)| {
                        div()
                            .flex_none()
                            .flex()
                            .gap(px(4.))
                            .child(div().text_color(palette.ok).child(format!("+{added}")))
                            .child(
                                div()
                                    .text_color(palette.danger)
                                    .child(format!("\u{2212}{removed}")),
                            )
                    })),
            )
    }

    fn row_text(&self, row: Row, cx: &App) -> (String, String, Option<(u64, u64)>) {
        match row {
            Row::Current => {
                let is_dirty = self.current.read(cx).document().read(cx).is_dirty();
                let detail = if is_dirty {
                    "With your unsaved edits"
                } else {
                    "As it is on disk"
                };
                ("Current file".to_string(), detail.to_string(), None)
            }
            Row::Commit(at) => {
                let entry = &self.entries[at];
                let title = if entry.summary.is_empty() {
                    "(no message)".to_string()
                } else {
                    entry.summary.clone()
                };
                let mut detail = format!(
                    "{} \u{b7} {}",
                    // First, so that a long name does not push it out.
                    short_age(entry.timestamp, self.now),
                    entry.author
                );
                let word = match entry.change {
                    FileChangeKind::Added => " \u{b7} added",
                    FileChangeKind::Deleted => " \u{b7} deleted",
                    FileChangeKind::Copied => " \u{b7} copied",
                    FileChangeKind::TypeChanged => " \u{b7} type changed",
                    FileChangeKind::Renamed | FileChangeKind::Modified => "",
                };
                detail.push_str(word);
                if entry.counts.is_none() {
                    detail.push_str(" \u{b7} binary");
                }
                (title, detail, entry.counts)
            }
            Row::Rename(at) => {
                let entry = &self.entries[at];
                let word = if entry.change == FileChangeKind::Copied {
                    "Copied from"
                } else {
                    "Renamed from"
                };
                let from = entry.previous_path.clone().unwrap_or_default();
                (word.to_string(), from, None)
            }
            Row::More if self.loading_more => (
                "Reading older commits\u{2026}".to_string(),
                String::new(),
                None,
            ),
            Row::More => match &self.more_error {
                Some(message) => (
                    "Couldn't read older commits. Try again".to_string(),
                    message.clone(),
                    None,
                ),
                None => ("Load older commits".to_string(), String::new(), None),
            },
        }
    }

    fn message(
        id: &'static str,
        text: impl Into<SharedString>,
        role: Role,
        colour: gpui::Hsla,
    ) -> gpui::Stateful<gpui::Div> {
        let text = text.into();
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .role(role)
            // Drawn text alone is not in the accessibility tree.
            .aria_label(text.clone())
            .flex_none()
            .px(px(10.))
            .py(px(5.))
            .text_color(colour)
            .child(text)
    }
}

impl Focusable for FileHistory {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FileHistory {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = &Palette::of(window);
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        let stepper = |id: &'static str, label: &'static str, older: bool| {
            let can = self.can_step(older);
            button(id, label, palette)
                .aria_keyshortcuts(if older { "Alt+Shift+[" } else { "Alt+Shift+]" })
                .when(!can, |this| this.opacity(0.5))
                .on_click(cx.listener(move |this, _, _, cx| this.step(older, cx)))
        };
        let place = match &self.selected {
            Some(entry) => self.label_of(entry),
            None => "Current file".to_string(),
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(4.))
            .child(stepper("history-older", "Older", true))
            .child(stepper("history-newer", "Newer", false))
            .child(
                div()
                    .id("history-place")
                    .role(Role::Status)
                    .aria_label(place.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(palette.muted)
                    // The panel is too narrow for the word.
                    .child(place.trim_start_matches("Version ").to_string()),
            )
            .child(
                button("history-close", "Close", palette)
                    .aria_label("Close history")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HistoryEvent::Close))),
            );
        let retry = |id: &'static str| {
            div().px(px(10.)).pb(px(5.)).flex().child(
                button(id, "Try again", palette)
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
        };
        let mut notes: Vec<gpui::AnyElement> = Vec::new();
        if let Some(note) = &self.note {
            notes.push(
                Self::message("history-note", note.clone(), Role::Alert, palette.warn)
                    .into_any_element(),
            );
        }
        if let Some(message) = &self.stale {
            let text =
                format!("This list couldn't be read again, so it may be out of date: {message}");
            notes.push(
                Self::message("history-stale", text, Role::Alert, palette.warn).into_any_element(),
            );
            notes.push(retry("history-stale-retry").into_any_element());
        }
        let count = self.entries.len();
        match &self.state {
            ListState::Loading => notes.push(
                Self::message(
                    "history-loading",
                    "Reading this file's history\u{2026}",
                    Role::Status,
                    palette.muted,
                )
                .into_any_element(),
            ),
            ListState::Failed(message) => {
                let text = format!("Couldn't read this file's history: {message}");
                notes.push(
                    Self::message("history-failed", text, Role::Alert, palette.danger)
                        .into_any_element(),
                );
                notes.push(retry("history-retry").into_any_element());
            }
            ListState::Ready => {
                let text = match count {
                    0 => "No commits have changed this file yet.".to_string(),
                    1 if !self.has_more => "1 commit changed this file".to_string(),
                    _ => {
                        let plus = if self.has_more { "+" } else { "" };
                        format!("{count}{plus} commits changed this file")
                    }
                };
                notes.push(
                    Self::message("history-count", text, Role::Status, palette.muted)
                        .into_any_element(),
                );
                if self.shallow {
                    notes.push(
                        Self::message(
                            "history-shallow",
                            "This is a shallow clone, so older commits may be missing.",
                            Role::Status,
                            palette.warn,
                        )
                        .into_any_element(),
                    );
                }
            }
        }
        let list = matches!(self.state, ListState::Ready).then(|| {
            uniform_list(
                "history-rows",
                self.rows.len(),
                cx.processor(Self::draw_rows),
            )
            .track_scroll(&self.scroll)
            .size_full()
        });
        div()
            .id("file-history")
            .debug_selector(|| "file-history".to_string())
            .role(Role::Complementary)
            .aria_label(format!("History of {name}"))
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.surface)
            .child(header)
            .children(notes)
            .child(
                div()
                    .id("history-list")
                    .debug_selector(|| "history-list".to_string())
                    .key_context("ExplorerHistory")
                    .track_focus(&self.focus)
                    .role(Role::ListBox)
                    .aria_label(format!("Commits that changed {name}"))
                    .on_action(cx.listener(Self::run))
                    .flex_1()
                    .min_h_0()
                    .children(list),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_and_newer_walk_the_list_and_know_its_ends() {
        let current = None;
        let at = |at| Some(Some(at));
        let gone = Some(None);
        assert_eq!(step(current, true, 2, false), Some(Step::To(0)));
        assert_eq!(step(current, false, 2, false), None);
        assert_eq!(step(current, true, 0, false), None);
        assert_eq!(step(at(0), true, 2, false), Some(Step::To(1)));
        assert_eq!(step(at(0), false, 2, false), Some(Step::Current));
        assert_eq!(step(at(1), false, 2, false), Some(Step::To(0)));
        assert_eq!(step(at(1), true, 2, false), None);
        assert_eq!(step(at(1), true, 2, true), Some(Step::Load));
        // A version the list does not hold has no neighbours in it.
        assert_eq!(step(gone, true, 2, true), None);
        assert_eq!(step(gone, false, 2, true), Some(Step::Current));
    }

    #[test]
    fn a_short_id_never_splits_a_character() {
        assert_eq!(short_id("0123456789"), "0123456");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(
            short_id("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}")
                .chars()
                .count(),
            7
        );
    }
}
