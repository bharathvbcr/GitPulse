// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The explorer itself: tree, tabbed editor groups and status bar.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    canvas, div, img, prelude::*, px, relative, uniform_list, AnyElement, App, ClickEvent, Context,
    Entity, FocusHandle, Focusable, FontWeight, MouseButton, Pixels, Role, ScrollStrategy,
    SharedString, Stateful, Subscription, Task, UniformListScrollHandle, Window,
};
use waylode_explorer::buffer::{IndentStyle, LineEnding};
use waylode_explorer::formats;
use waylode_explorer::groups::{EditorGroups, GroupId, SplitError, TabKey, TabKind};
use waylode_explorer::tree::{ExplorerTree, FilterMode, RowKind, TreeRow};

use super::agent::compose_message;
use super::backend::{AgentTarget, ExplorerBackend};
use super::diff_pane::DiffPane;
use super::document::{Body, Document, Loaded};
use super::editor::{Beside, CodeEditor};
use super::filter_input::{FilterChanged, FilterInput};
use super::guards::Guards;
use super::history::{short_id, FileHistory, HistoryEvent};
use super::margin::{Margin, Subject};
use super::margin_view::EditorEvent;
use super::preview_pane::PreviewPane;
use super::settings::{EditorSettings, MarginSide};
use super::text::{human_size, plural, CODE_FONT, UI_FONT};
use super::theme::{status_mark, Palette};
use super::ui::{banner, button, placeholder};
use crate::strip::FollowStrip;

const ROW_HEIGHT: Pixels = px(24.);
const INDENT: Pixels = px(14.);
const MIN_TREE_WIDTH: Pixels = px(140.);
const MIN_EDITOR_WIDTH: Pixels = px(240.);
const HISTORY_WIDTH: Pixels = px(280.);
/// Code narrower than this beside the history is too narrow to read, so the
/// history goes below it instead.
const MIN_WIDTH_BESIDE_HISTORY: Pixels = px(320.);

/// What a key does anywhere in the explorer.
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_explorer, no_json)]
pub enum ExplorerCommand {
    Save,
    CloseTab,
    ReopenTab,
    NextTab,
    PreviousTab,
    NextGroup,
    MoveTabToNextGroup,
    SplitRight,
    FocusTree,
    FocusFilter,
    Refresh,
    OpenChanges,
    ToggleTextView,
    SendToAgent,
    Dismiss,
    /// To the next thing the keyboard can be on.
    NextStop,
    PreviousStop,
    NextChange,
    PreviousChange,
    /// Shows or hides the choices about what stands beside the code.
    MarginOptions,
    /// To the marks beside the code.
    FocusMargin,
    ToggleHistory,
    OlderVersion,
    NewerVersion,
}

/// What a key does in the tree.
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_explorer, no_json)]
pub enum TreeCommand {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    /// Closes a folder, or goes to the one around the row.
    Left,
    /// Opens a folder, or goes into it.
    Right,
    /// Opens a file and goes to it, or folds a folder.
    Open,
    /// Shows a file and stays in the tree, or folds a folder.
    Peek,
}

enum TreeState {
    Loading,
    Failed(String),
    Ready,
}

/// Tabs waiting for an answer about unsaved work.
struct ClosePrompt {
    group: GroupId,
    keys: Vec<TabKey>,
    /// Files whose draft closing would lose.
    unsaved: Vec<String>,
    /// Save was chosen; the tabs close once every file is written.
    saving: bool,
}

enum Agents {
    Loading,
    Failed(String),
    Ready(Vec<AgentTarget>),
}

/// A selection on its way to an agent, until one is chosen.
struct SendDraft {
    place: SharedString,
    text: String,
    agents: Agents,
    _load: Task<()>,
}

#[derive(Clone)]
struct Notice {
    text: SharedString,
    tone: Tone,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    /// It worked, with something to know about it.
    Caution,
    Error,
}

#[derive(Clone)]
struct DraggedTab {
    group: GroupId,
    key: TabKey,
}

struct DraggedTreeEdge;

struct DraggedDivider(usize);

/// What follows the pointer during a drag.
struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        div()
            .when(!self.0.is_empty(), |this| {
                this.px(px(8.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .bg(palette.hover)
                    .text_color(palette.text)
            })
            .child(self.0.clone())
    }
}

pub struct ExplorerView {
    backend: Arc<dyn ExplorerBackend>,
    name: SharedString,

    tree: ExplorerTree,
    tree_state: TreeState,
    /// The list the tree was built from, to tell whether a refresh changed it.
    paths: Vec<String>,
    /// What the tree could not show, or could not find out.
    tree_notes: Vec<SharedString>,
    tree_focus: FocusHandle,
    tree_scroll: UniformListScrollHandle,
    tree_width: Pixels,
    /// How wide all the groups together were last drawn.
    groups_width: Option<Pixels>,
    refresh: Option<Task<()>>,

    filter: Entity<FilterInput>,
    fuzzy: bool,

    groups: EditorGroups,
    documents: HashMap<String, Entity<Document>>,
    editors: HashMap<(GroupId, String), Entity<CodeEditor>>,
    previews: HashMap<(GroupId, String), Entity<PreviewPane>>,
    diffs: HashMap<(GroupId, String), Entity<DiffPane>>,
    tab_strips: HashMap<GroupId, FollowStrip<TabKey>>,
    /// Open history panels.
    histories: HashMap<(GroupId, String), Entity<FileHistory>>,
    /// What each open file has beside its text.
    beside: HashMap<String, Beside>,
    settings: Entity<EditorSettings>,
    /// The bar with the choices of [`EditorSettings`] is open.
    options_open: bool,
    options_focus: FocusHandle,
    /// The last thing a pane said, shown in the status bar.
    announcement: Option<SharedString>,
    subscriptions: HashMap<String, Subscription>,

    prompt: Option<ClosePrompt>,
    send: Option<SendDraft>,
    notice: Option<Notice>,
    /// Reads whose answer came after its file was closed or read again.
    dropped_answers: usize,
    _filter_changed: Subscription,
    _focus_lost: Subscription,
}

impl ExplorerView {
    pub fn new(
        backend: Arc<dyn ExplorerBackend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A button that closes its own bar takes the focus with it, and with
        // nothing focused no key would work.
        let _focus_lost = cx.on_focus_lost(window, |this, window, cx| {
            this.focus_active(window, cx);
            // This runs inside a draw, and gpui draws no other for a focus moved
            // here. Until one is drawn the editor is not registered for typing.
            cx.defer_in(window, |_, _, cx| cx.notify());
        });
        let filter = cx.new(|cx| FilterInput::new("Filter files", cx));
        let _filter_changed = cx.subscribe(&filter, |this, _, _: &FilterChanged, cx| {
            this.apply_filter(cx);
        });
        let mut this = Self {
            name: backend.name().into(),
            backend,
            tree: ExplorerTree::new::<&str>(&[]),
            tree_state: TreeState::Loading,
            paths: Vec::new(),
            tree_notes: Vec::new(),
            tree_focus: cx.focus_handle().tab_stop(true),
            tree_scroll: UniformListScrollHandle::new(),
            tree_width: px(280.),
            groups_width: None,
            refresh: None,
            filter,
            fuzzy: false,
            groups: EditorGroups::new(),
            documents: HashMap::new(),
            editors: HashMap::new(),
            previews: HashMap::new(),
            diffs: HashMap::new(),
            tab_strips: HashMap::new(),
            histories: HashMap::new(),
            beside: HashMap::new(),
            settings: cx.new(|_| EditorSettings::default()),
            options_open: false,
            options_focus: cx.focus_handle().tab_stop(true),
            announcement: None,
            subscriptions: HashMap::new(),
            prompt: None,
            send: None,
            notice: None,
            dropped_answers: 0,
            _filter_changed,
            _focus_lost,
        };
        this.load_tree(cx);
        this
    }

    // State a host or test reads

    pub fn tree(&self) -> &ExplorerTree {
        &self.tree
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.tree_state, TreeState::Ready)
    }

    /// Why the files could not be listed.
    pub fn failure(&self) -> Option<&str> {
        match &self.tree_state {
            TreeState::Failed(message) => Some(message),
            _ => None,
        }
    }

    pub fn tree_notes(&self) -> &[SharedString] {
        &self.tree_notes
    }

    pub fn groups(&self) -> &EditorGroups {
        &self.groups
    }

    pub fn document(&self, path: &str) -> Option<&Entity<Document>> {
        self.documents.get(path)
    }

    pub fn editor(&self, group: GroupId, path: &str) -> Option<&Entity<CodeEditor>> {
        self.editors.get(&(group, path.to_string()))
    }

    pub fn diff(&self, group: GroupId, path: &str) -> Option<&Entity<DiffPane>> {
        self.diffs.get(&(group, path.to_string()))
    }

    pub fn history(&self, group: GroupId, path: &str) -> Option<&Entity<FileHistory>> {
        self.histories.get(&(group, path.to_string()))
    }

    /// The marks and checks beside an open file.
    pub fn beside(&self, path: &str) -> Option<&Beside> {
        self.beside.get(path)
    }

    pub fn settings(&self) -> &Entity<EditorSettings> {
        &self.settings
    }

    pub fn announcement(&self) -> Option<&str> {
        self.announcement.as_deref()
    }

    /// The editor on screen: that of an old version while one is shown, and
    /// `None` when the version has no text.
    pub fn shown_editor(&self, group: GroupId, path: &str, cx: &App) -> Option<Entity<CodeEditor>> {
        let pane = (group, path.to_string());
        let history = self.histories.get(&pane).map(|history| history.read(cx));
        match history.filter(|history| history.shown().is_some()) {
            Some(history) => history.shown_editor().cloned(),
            None => self.editors.get(&pane).cloned(),
        }
    }

    /// The commit whose version of the file a pane shows.
    fn shown_commit(&self, group: GroupId, path: &str, cx: &App) -> Option<String> {
        let history = self.history(group, path)?.read(cx);
        Some(history.shown()?.entry.commit.clone())
    }

    /// The file tab in front in the active group.
    fn active_file(&self) -> Option<(GroupId, String)> {
        let group = self.groups.active_group();
        let key = group.active().filter(|key| key.kind == TabKind::File)?;
        Some((group.id(), key.path.clone()))
    }

    pub fn tree_scroll(&self) -> &UniformListScrollHandle {
        &self.tree_scroll
    }

    pub fn filter(&self) -> &Entity<FilterInput> {
        &self.filter
    }

    pub fn dropped_answers(&self) -> usize {
        self.dropped_answers
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|notice| notice.text.as_ref())
    }

    /// Files with unsaved work, for a host about to close the window.
    pub fn unsaved_files(&self, cx: &App) -> Vec<String> {
        let mut paths: Vec<String> = self
            .documents
            .iter()
            .filter(|(_, document)| document.read(cx).is_dirty())
            .map(|(path, _)| path.clone())
            .collect();
        paths.sort();
        paths
    }

    fn say(&mut self, text: impl Into<SharedString>, is_error: bool, cx: &mut Context<Self>) {
        let tone = if is_error { Tone::Error } else { Tone::Good };
        self.say_as(text, tone, cx);
    }

    fn say_as(&mut self, text: impl Into<SharedString>, tone: Tone, cx: &mut Context<Self>) {
        let text = text.into();
        self.notice = Some(Notice { text, tone });
        cx.notify();
    }

    fn announce(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.announcement = Some(text.into());
        cx.notify();
    }

    // Tree

    /// Lists files and statuses again, and reads open files again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load_tree(cx);
        let documents: Vec<_> = self.documents.values().cloned().collect();
        for document in documents {
            self.load_document(&document, cx);
        }
        for diff in self.diffs.values() {
            diff.update(cx, DiffPane::reload);
        }
        // The branch may have moved.
        for beside in self.beside.values() {
            beside.margin.update(cx, Margin::reload);
        }
        for history in self.histories.values() {
            history.update(cx, FileHistory::reload);
        }
    }

    /// The names come first, so the tree is usable before Git has looked at
    /// every file. A newer refresh replaces one still running.
    fn load_tree(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let first = !self.is_ready();
        self.refresh = Some(cx.spawn(async move |this, cx| {
            let lister = backend.clone();
            let listed = cx
                .background_spawn(async move {
                    let paths = lister.list_files()?;
                    let tree = first.then(|| ExplorerTree::new(&paths));
                    Ok::<_, String>((paths, tree))
                })
                .await;
            let shown = this.update(cx, |this, cx| {
                this.take_list(listed, cx);
                this.is_ready()
            });
            if !matches!(shown, Ok(true)) {
                return;
            }
            let statuses = cx.background_spawn(async move { backend.statuses() }).await;
            let _ = this.update(cx, |this, cx| {
                match statuses {
                    Ok(statuses) => {
                        let report = this.tree.set_statuses(statuses);
                        if report.invalid > 0 {
                            this.tree_notes.push(
                                format!(
                                    "{} could not be matched to a file.",
                                    plural(report.invalid, "status", "statuses")
                                )
                                .into(),
                            );
                        }
                    }
                    Err(message) => this
                        .tree_notes
                        .push(format!("Could not read what changed. {message}").into()),
                }
                cx.notify();
            });
        }));
    }

    fn take_list(
        &mut self,
        listed: Result<(Vec<String>, Option<ExplorerTree>), String>,
        cx: &mut Context<Self>,
    ) {
        self.tree_notes.clear();
        match listed {
            Ok((paths, tree)) => {
                match tree {
                    Some(tree) => {
                        self.tree = tree;
                        self.tree_state = TreeState::Ready;
                        self.apply_filter(cx);
                        self.reveal_active(cx);
                    }
                    None if paths != self.paths => {
                        self.tree.update_paths(&paths);
                    }
                    None => {}
                }
                self.paths = paths;
                let report = self.tree.report();
                for (count, reason) in [
                    (report.invalid, "not usable as a path"),
                    (report.shadowed, "both a file and a folder"),
                    (report.over_capacity, "past the most the tree can hold"),
                ] {
                    if count > 0 {
                        self.tree_notes.push(
                            format!("{} left out: {reason}.", plural(count, "entry", "entries"))
                                .into(),
                        );
                    }
                }
            }
            // A tree already shown is kept; it only may be out of date.
            Err(message) if self.is_ready() => self
                .tree_notes
                .push(format!("Could not refresh the file list. {message}").into()),
            Err(message) => self.tree_state = TreeState::Failed(message),
        }
        cx.notify();
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).text().to_string();
        if query.is_empty() {
            self.tree.clear_filter();
            self.reveal_selected();
        } else {
            let mode = if self.fuzzy {
                FilterMode::Fuzzy
            } else {
                FilterMode::Substring
            };
            self.tree.set_filter(mode, &query);
            self.tree_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn selected_row(&self) -> Option<usize> {
        self.tree.index_of(&self.tree.selected()?)
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(row_data) = self.tree.row(row) {
            self.tree.select(&row_data.path);
            self.tree_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    pub fn set_all_folded(&mut self, folded: bool, cx: &mut Context<Self>) {
        if folded {
            self.tree.collapse_all();
        } else {
            self.tree.expand_all();
        }
        self.reveal_selected();
        cx.notify();
    }

    fn reveal_selected(&self) {
        if let Some(row) = self.selected_row() {
            self.tree_scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    pub fn toggle_folder(&mut self, row: usize, cx: &mut Context<Self>) {
        self.tree.toggle_row(row);
        cx.notify();
    }

    fn reveal_active(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.groups.active_group().active() else {
            return;
        };
        // A filter is the person's own view of the tree; leave it alone.
        if self.tree.filter_matches().is_some() {
            return;
        }
        if let Some(row) = self.tree.reveal(&key.path) {
            self.tree.select(&key.path);
            self.tree_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn run_tree(&mut self, command: &TreeCommand, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.tree.visible_len();
        if count == 0 {
            return;
        }
        let selected = self.selected_row();
        let page = {
            let height = self.tree_scroll.0.borrow().base_handle.bounds().size.height;
            ((height / ROW_HEIGHT) as usize).saturating_sub(1).max(1)
        };
        let Some(at) = selected else {
            // The first key press only says where the selection is.
            let row = if *command == TreeCommand::End {
                count - 1
            } else {
                0
            };
            self.select_row(row, cx);
            return;
        };
        let last = count - 1;
        match command {
            TreeCommand::Up => self.select_row(at.saturating_sub(1), cx),
            TreeCommand::Down => self.select_row((at + 1).min(last), cx),
            TreeCommand::PageUp => self.select_row(at.saturating_sub(page), cx),
            TreeCommand::PageDown => self.select_row((at + page).min(last), cx),
            TreeCommand::Home => self.select_row(0, cx),
            TreeCommand::End => self.select_row(last, cx),
            TreeCommand::Left | TreeCommand::Right | TreeCommand::Open | TreeCommand::Peek => {
                let Some(row) = self.tree.row(at) else { return };
                let is_folder = row.kind == RowKind::Folder;
                match command {
                    TreeCommand::Left if is_folder && row.expanded => self.toggle_folder(at, cx),
                    TreeCommand::Left => {
                        if let Some(parent) = self.tree.parent_row(at) {
                            self.select_row(parent, cx);
                        }
                    }
                    TreeCommand::Right if is_folder && !row.expanded => self.toggle_folder(at, cx),
                    TreeCommand::Right if is_folder => self.select_row((at + 1).min(last), cx),
                    TreeCommand::Right => {}
                    _ if is_folder => self.toggle_folder(at, cx),
                    TreeCommand::Open => self.open_file(&row.path, true, true, window, cx),
                    _ => self.open_file(&row.path, false, false, window, cx),
                }
            }
        }
    }

    // Tabs

    /// Opens a file in the active group: `pinned` or as the preview tab, and
    /// with the keyboard in it if `focus`.
    pub fn open_file(
        &mut self,
        path: &str,
        pinned: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open(TabKey::file(path), pinned, focus, window, cx);
    }

    pub fn open_changes(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open(TabKey::diff(path), true, true, window, cx);
    }

    fn open(
        &mut self,
        key: TabKey,
        pinned: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if pinned {
            self.groups.open_pinned(key);
        } else {
            let documents = &self.documents;
            self.groups.open_preview(key, |path| {
                documents
                    .get(path)
                    .is_some_and(|document| document.read(cx).is_dirty())
            });
        }
        self.tabs_changed(focus, window, cx);
    }

    /// Brings panes and documents in line with the tabs. Everything that
    /// changes tabs ends here.
    fn tabs_changed(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let open: Vec<(GroupId, TabKey)> = self
            .groups
            .groups()
            .iter()
            .flat_map(|group| group.tabs().iter().map(|tab| (group.id(), tab.key.clone())))
            .collect();
        let has = |group: GroupId, path: &str, kind: TabKind| {
            open.iter()
                .any(|(id, key)| *id == group && key.kind == kind && key.path == path)
        };
        self.editors
            .retain(|(group, path), _| has(*group, path, TabKind::File));
        self.previews
            .retain(|(group, path), _| has(*group, path, TabKind::File));
        self.histories
            .retain(|(group, path), _| has(*group, path, TabKind::File));
        self.diffs
            .retain(|(group, path), _| has(*group, path, TabKind::Diff));
        let groups = &self.groups;
        self.tab_strips
            .retain(|group, _| groups.group(*group).is_some());
        // A file's changes still being open keeps its draft.
        let is_open = |path: &String| open.iter().any(|(_, key)| key.path == *path);
        self.documents.retain(|path, _| is_open(path));
        self.beside.retain(|path, _| is_open(path));
        self.announcement = None;
        self.subscriptions.retain(|path, _| is_open(path));

        let shown: Vec<(GroupId, TabKey)> = self
            .groups
            .groups()
            .iter()
            .filter_map(|group| Some((group.id(), group.active()?.clone())))
            .collect();
        for (group, key) in shown {
            match key.kind {
                TabKind::File => self.ensure_file(group, &key.path, cx),
                TabKind::Diff => {
                    let backend = self.backend.clone();
                    self.diffs
                        .entry((group, key.path.clone()))
                        .or_insert_with(|| cx.new(|cx| DiffPane::new(key.path, backend, cx)));
                }
            }
        }
        if focus {
            self.focus_active(window, cx);
        }
        self.reveal_active(cx);
        cx.notify();
    }

    fn ensure_file(&mut self, group: GroupId, path: &str, cx: &mut Context<Self>) {
        let document = match self.documents.get(path) {
            Some(document) => document.clone(),
            None => {
                let backend = self.backend.clone();
                let document = cx.new(|_| Document::new(path, backend));
                let watch = cx.observe(&document, Self::document_changed);
                self.subscriptions.insert(path.to_string(), watch);
                self.documents.insert(path.to_string(), document.clone());
                self.load_document(&document, cx);
                document
            }
        };
        let beside = match self.beside.get(path) {
            Some(beside) => beside.clone(),
            None => {
                let beside = self.new_beside(path, &document, cx);
                self.beside.insert(path.to_string(), beside.clone());
                beside
            }
        };
        self.editors
            .entry((group, path.to_string()))
            .or_insert_with(|| {
                let editor = cx.new(|cx| CodeEditor::new(document, beside, cx));
                cx.subscribe(&editor, Self::on_editor_event).detach();
                editor
            });
    }

    fn new_beside(
        &self,
        path: &str,
        document: &Entity<Document>,
        cx: &mut Context<Self>,
    ) -> Beside {
        let subject = Subject::Working {
            path: path.to_string(),
        };
        let (settings, backend) = (self.settings.clone(), self.backend.clone());
        let margin =
            cx.new(|cx| Margin::new(subject, document.clone(), settings.clone(), backend, cx));
        // The status bar counts the changes.
        cx.observe(&margin, |_, _, cx| cx.notify()).detach();
        let guards = cx.new(|cx| Guards::new(document.clone(), settings.clone(), cx));
        Beside {
            settings,
            margin,
            guards: Some(guards),
        }
    }

    fn on_editor_event(
        &mut self,
        editor: Entity<CodeEditor>,
        event: &EditorEvent,
        cx: &mut Context<Self>,
    ) {
        match event.clone() {
            EditorEvent::Announce(text) => self.announce(text, cx),
            EditorEvent::OpenRevision { commit, path } => {
                let pane = self.editors.iter().find(|(_, it)| **it == editor);
                if let Some(pane) = pane.map(|(pane, _)| pane.clone()) {
                    if let Some(history) = self.open_history(&pane, cx) {
                        history.update(cx, |history, cx| history.open_at(commit, path, cx));
                    }
                }
            }
        }
    }

    // History

    fn open_history(
        &mut self,
        pane: &(GroupId, String),
        cx: &mut Context<Self>,
    ) -> Option<Entity<FileHistory>> {
        if let Some(history) = self.histories.get(pane) {
            return Some(history.clone());
        }
        let editor = self.editors.get(pane)?.clone();
        let (settings, backend) = (self.settings.clone(), self.backend.clone());
        let history = cx.new(|cx| FileHistory::new(editor, settings, backend, cx));
        cx.observe(&history, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&history, |this, history, event: &HistoryEvent, cx| {
            match event.clone() {
                HistoryEvent::Announce(text) => this.announce(text, cx),
                // The lost focus then goes back to the editor.
                HistoryEvent::Close => {
                    this.histories.retain(|_, it| *it != history);
                    cx.notify();
                }
                HistoryEvent::OpenRevision { commit, path } => {
                    history.update(cx, |history, cx| history.open_at(commit, path, cx));
                }
            }
        })
        .detach();
        self.histories.insert(pane.clone(), history.clone());
        cx.notify();
        Some(history)
    }

    /// Shows or hides the commits of the file in front.
    pub fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.active_file() else {
            self.announce("Open a file to see its history.", cx);
            return;
        };
        if self.histories.remove(&pane).is_some() {
            self.focus_active(window, cx);
            cx.notify();
        } else if let Some(history) = self.open_history(&pane, cx) {
            let focus = history.focus_handle(cx);
            window.focus(&focus, cx);
        }
    }

    /// Goes to the version before or after the one on screen.
    fn step_version(&mut self, older: bool, cx: &mut Context<Self>) {
        let Some(pane) = self.active_file() else {
            self.announce("Open a file to see its older versions.", cx);
            return;
        };
        if let Some(history) = self.open_history(&pane, cx) {
            history.update(cx, |history, cx| history.step(older, cx));
        }
    }

    /// Runs `f` on the editor in front, if there is text in it.
    fn with_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut CodeEditor, &mut Window, &mut Context<CodeEditor>),
    ) {
        let editor = self
            .active_file()
            .and_then(|(group, path)| self.shown_editor(group, &path, cx))
            .filter(|editor| {
                let document = editor.read(cx).document().read(cx);
                document.buffer().is_some() && document.visible_preview().is_none()
            });
        match editor {
            Some(editor) => editor.update(cx, |editor, cx| f(editor, window, cx)),
            None => self.announce("Open a file as text first.", cx),
        }
    }

    fn toggle_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options_open = !self.options_open;
        if self.options_open {
            let focus = self.options_focus.clone();
            window.focus(&focus, cx);
        } else {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    fn document_changed(&mut self, document: Entity<Document>, cx: &mut Context<Self>) {
        self.announcement = None;
        let document = document.read(cx);
        if document.is_dirty() {
            // Edited is no longer just looked at.
            let key = TabKey::file(document.path());
            let previews: Vec<GroupId> = self
                .groups
                .groups()
                .iter()
                .filter(|group| {
                    let tab = group.position(&key).map(|at| &group.tabs()[at]);
                    tab.is_some_and(|tab| tab.preview)
                })
                .map(|group| group.id())
                .collect();
            for group in previews {
                self.groups.pin(group, &key);
            }
        }
        cx.notify();
    }

    /// Reads a file in the background. The answer is dropped if the file was
    /// closed or read again since.
    fn load_document(&mut self, document: &Entity<Document>, cx: &mut Context<Self>) {
        let load = document.update(cx, |document, _| document.begin_load());
        let path = document.read(cx).path().to_string();
        let backend = self.backend.clone();
        let document = document.downgrade();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    Loaded {
                        content: backend.read(&path),
                        preview: formats::has_preview(&path).then(|| backend.preview(&path)),
                    }
                })
                .await;
            let used = document
                .update(cx, |document, cx| document.finish_load(load, loaded, cx))
                .unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.dropped_answers += usize::from(!used);
                cx.notify();
            });
        })
        .detach();
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.groups.active_group();
        let handle = group.active().and_then(|key| {
            let pane = (group.id(), key.path.clone());
            match key.kind {
                TabKind::File => {
                    let shown = self.shown_editor(pane.0, &pane.1, cx);
                    let editor = shown.or_else(|| self.editors.get(&pane).cloned())?;
                    Some(editor.focus_handle(cx))
                }
                TabKind::Diff => Some(self.diffs.get(&pane)?.focus_handle(cx)),
            }
        });
        let handle = handle.unwrap_or_else(|| self.tree_focus.clone());
        window.focus(&handle, cx);
    }

    fn activate(
        &mut self,
        group: GroupId,
        key: &TabKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.groups.activate(group, key);
        self.tabs_changed(true, window, cx);
    }

    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.groups.active_group();
        let count = group.tabs().len();
        let Some(at) = group.active().and_then(|key| group.position(key)) else {
            return;
        };
        let next = if forward {
            (at + 1) % count
        } else {
            (at + count - 1) % count
        };
        let (id, key) = (group.id(), group.tabs()[next].key.clone());
        self.activate(id, &key, window, cx);
    }

    fn next_group(&self) -> Option<GroupId> {
        let groups = self.groups.groups();
        let active = self.groups.active_group().id();
        let at = groups.iter().position(|group| group.id() == active)?;
        let next = groups[(at + 1) % groups.len()].id();
        (next != active).then_some(next)
    }

    /// Moves a tab, with its cursor and scroll position.
    fn move_tab(
        &mut self,
        from: GroupId,
        key: &TabKey,
        to: GroupId,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.groups.move_tab(from, key, to, index) {
            return;
        }
        if from != to {
            let (old, new) = ((from, key.path.clone()), (to, key.path.clone()));
            match key.kind {
                TabKind::File => {
                    if let Some(editor) = self.editors.remove(&old) {
                        self.editors.entry(new.clone()).or_insert(editor);
                    }
                    if let Some(history) = self.histories.remove(&old) {
                        self.histories.entry(new).or_insert(history);
                    }
                }
                TabKind::Diff => {
                    if let Some(diff) = self.diffs.remove(&old) {
                        self.diffs.entry(new).or_insert(diff);
                    }
                }
            }
        }
        self.groups.activate(to, key);
        self.tabs_changed(true, window, cx);
    }

    pub fn split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.groups.active_group().id();
        match self.groups.split(from) {
            Ok(new) => {
                self.tabs_changed(true, window, cx);
                let key = self.groups.active_group().active().cloned();
                if let Some(key) = key.filter(|key| key.kind == TabKind::File) {
                    let old = self.editors.get(&(from, key.path.clone())).cloned();
                    let new = self.editors.get(&(new, key.path)).cloned();
                    if let (Some(old), Some(new)) = (old, new) {
                        new.update(cx, |new, cx| new.start_at(old.read(cx)));
                    }
                }
            }
            Err(SplitError::NothingToSplit) => {
                self.say("Open a file before splitting.", true, cx);
            }
            Err(SplitError::TooManyGroups) => self.say(
                format!(
                    "At most {} groups can be side by side.",
                    waylode_explorer::groups::MAX_GROUPS
                ),
                true,
                cx,
            ),
        }
    }

    /// Closes tabs, asking first when that would lose unsaved work.
    pub fn close_tabs(
        &mut self,
        group: GroupId,
        keys: Vec<TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unsaved = self.groups.dirty_paths(group, &keys, |path| {
            self.documents
                .get(path)
                .is_some_and(|document| document.read(cx).is_dirty())
        });
        if unsaved.is_empty() {
            self.groups.close_many(group, &keys);
            self.tabs_changed(true, window, cx);
        } else {
            self.prompt = Some(ClosePrompt {
                group,
                keys,
                unsaved,
                saving: false,
            });
            cx.notify();
        }
    }

    fn answer_prompt(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        if save {
            prompt.saving = true;
            for path in prompt.unsaved.clone() {
                self.save(&path, false, window, cx);
            }
            cx.notify();
        } else if let Some(prompt) = self.prompt.take() {
            // A draft kept by a tab opened meanwhile is still a draft, so only
            // files nothing shows any more are dropped, by `tabs_changed`.
            self.groups.close_many(prompt.group, &prompt.keys);
            self.tabs_changed(true, window, cx);
        }
    }

    // Saving

    /// Writes a file's draft in the background.
    pub fn save(
        &mut self,
        path: &str,
        overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.documents.get(path).cloned() else {
            return;
        };
        if let Some(reason) = document.read(cx).read_only() {
            let reason = format!("Not saved. {reason}");
            self.say(reason, true, cx);
            return;
        }
        let Some((text, base, version)) = document.update(cx, |document, cx| {
            cx.notify();
            document.begin_save(overwrite)
        }) else {
            return;
        };
        let (backend, path) = (self.backend.clone(), path.to_string());
        cx.spawn_in(window, async move |this, cx| {
            let (written, target) = (text.clone(), path.clone());
            let answer = cx
                .background_spawn(async move {
                    backend.save(&target, &written, base.as_deref(), overwrite)
                })
                .await;
            let note = answer.as_ref().ok().and_then(|saved| saved.note.clone());
            // Holding the document finishes a save whose tab has gone.
            let saved = document.update(cx, |document, cx| {
                document.finish_save(version, &text, answer, cx)
            });
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(note) = note {
                    this.say_as(note, Tone::Caution, cx);
                }
                this.save_finished(&path, saved, window, cx);
            });
        })
        .detach();
    }

    fn save_finished(
        &mut self,
        path: &str,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if saved {
            for ((_, of), diff) in &self.diffs {
                if of == path {
                    diff.update(cx, DiffPane::reload);
                }
            }
            self.load_tree(cx);
        }
        let Some(prompt) = self.prompt.as_mut().filter(|prompt| prompt.saving) else {
            return;
        };
        if !prompt.unsaved.iter().any(|unsaved| unsaved == path) {
            return;
        }
        if !saved {
            // The pane says why; closing now would lose the draft.
            self.prompt = None;
            cx.notify();
            return;
        }
        prompt.unsaved.retain(|unsaved| unsaved != path);
        if prompt.unsaved.is_empty() {
            if let Some(prompt) = self.prompt.take() {
                // Asks again if something was typed during the save.
                self.close_tabs(prompt.group, prompt.keys, window, cx);
            }
        }
    }

    /// Drops the draft and shows the file on disk.
    fn reload(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(document) = self.documents.get(path).cloned() {
            document.update(cx, |document, _| document.discard());
            self.load_document(&document, cx);
        }
    }

    // Agents

    /// Takes the selection and asks which agent it is for.
    pub fn send_selection(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_file();
        let commit = pane
            .as_ref()
            .and_then(|(group, path)| self.shown_commit(*group, path, cx));
        let editor = pane.and_then(|(group, path)| self.shown_editor(group, &path, cx));
        let selected = editor
            .as_ref()
            .map(|editor| editor.read(cx))
            .and_then(|editor| {
                let text = editor.selected_text(cx);
                let selection = editor.selection(cx);
                let (start, end) = (selection.start(), selection.end());
                // A selection that ends before a line's first character does not
                // include that line.
                let last = if end.column == 0 && end.line > start.line {
                    end.line
                } else {
                    end.line + 1
                };
                let mut path = editor.document().read(cx).path().to_string();
                // Its lines are not those of the file on disk.
                if let Some(commit) = &commit {
                    path = format!("{path} (as of {})", short_id(commit));
                }
                (!text.is_empty()).then_some((path, start.line + 1, last, text))
            });
        let Some((path, first, last, code)) = selected else {
            self.say("Select some code to send first.", true, cx);
            return;
        };
        let text = compose_message(&path, first, last, &code);
        let backend = self.backend.clone();
        let load = cx.spawn(async move |this, cx| {
            let agents = cx.background_spawn(async move { backend.agents() }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(send) = &mut this.send {
                    send.agents = match agents {
                        Ok(agents) => Agents::Ready(agents),
                        Err(message) => Agents::Failed(message),
                    };
                    cx.notify();
                }
            });
        });
        self.send = Some(SendDraft {
            place: text.lines().next().unwrap_or_default().to_string().into(),
            text,
            agents: Agents::Loading,
            _load: load,
        });
        cx.notify();
    }

    fn send_to(&mut self, agent: String, cx: &mut Context<Self>) {
        let Some(send) = self.send.take() else { return };
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move { backend.send_to_agent(&agent, &send.text) })
                .await;
            let _ = this.update(cx, |this, cx| match answer {
                Ok(message) => this.say(message, false, cx),
                Err(message) => this.say(format!("Not sent. {message}"), true, cx),
            });
        })
        .detach();
        cx.notify();
    }

    // Commands

    pub fn run(&mut self, command: &ExplorerCommand, window: &mut Window, cx: &mut Context<Self>) {
        use ExplorerCommand as Command;
        let group = self.groups.active_group();
        let id = group.id();
        let active = group.active().cloned();
        match command {
            Command::Save => {
                // Ctrl+S over an old version must not write a draft nobody sees.
                if active.as_ref().is_some_and(|key| {
                    key.kind == TabKind::File && self.shown_commit(id, &key.path, cx).is_some()
                }) {
                    self.say(
                        "Not saved. This is an old version. Go back to the current file to save it.",
                        true,
                        cx,
                    );
                } else if let Some(key) = active {
                    self.save(&key.path, false, window, cx);
                }
            }
            Command::CloseTab => {
                if let Some(key) = active {
                    self.close_tabs(id, vec![key], window, cx);
                }
            }
            Command::ReopenTab => {
                if self.groups.reopen_last_closed().is_some() {
                    self.tabs_changed(true, window, cx);
                } else {
                    self.say("No closed tab to reopen.", false, cx);
                }
            }
            Command::NextTab => self.step_tab(true, window, cx),
            Command::PreviousTab => self.step_tab(false, window, cx),
            Command::NextGroup => {
                if let Some(next) = self.next_group() {
                    self.groups.focus(next);
                    self.tabs_changed(true, window, cx);
                }
            }
            Command::MoveTabToNextGroup => {
                if let (Some(next), Some(key)) = (self.next_group(), active) {
                    self.move_tab(id, &key, next, None, window, cx);
                }
            }
            Command::SplitRight => self.split(window, cx),
            Command::FocusTree => {
                if self.selected_row().is_none() && self.tree.visible_len() > 0 {
                    self.select_row(0, cx);
                }
                let focus = self.tree_focus.clone();
                window.focus(&focus, cx);
            }
            Command::FocusFilter => {
                let focus = self.filter.focus_handle(cx);
                window.focus(&focus, cx);
            }
            Command::Refresh => self.refresh(cx),
            Command::OpenChanges => {
                let path = if self.tree_focus.is_focused(window) {
                    self.selected_file()
                } else {
                    active.map(|key| key.path)
                };
                if let Some(path) = path {
                    self.open_changes(&path, window, cx);
                }
            }
            Command::NextStop => window.focus_next(cx),
            Command::PreviousStop => window.focus_prev(cx),
            Command::NextChange => self.with_editor(window, cx, |editor, window, cx| {
                editor.step_change(true, window, cx);
            }),
            Command::PreviousChange => self.with_editor(window, cx, |editor, window, cx| {
                editor.step_change(false, window, cx);
            }),
            Command::FocusMargin => self.with_editor(window, cx, CodeEditor::focus_margin),
            Command::MarginOptions => self.toggle_options(window, cx),
            Command::ToggleHistory => self.toggle_history(window, cx),
            Command::OlderVersion => self.step_version(true, cx),
            Command::NewerVersion => self.step_version(false, cx),
            Command::ToggleTextView => {
                if let Some(document) = active.and_then(|key| self.documents.get(&key.path)) {
                    document.update(cx, |document, cx| {
                        if document.can_switch_view() {
                            document.toggle_text(cx);
                        }
                    });
                }
            }
            Command::SendToAgent => self.send_selection(cx),
            Command::Dismiss => {
                let shown = active.and_then(|key| self.shown_editor(id, &key.path, cx));
                if shown.is_some_and(|editor| editor.update(cx, CodeEditor::close_card)) {
                    return;
                }
                if self.send.take().is_some()
                    || self.prompt.take_if(|prompt| !prompt.saving).is_some()
                    || self.notice.take().is_some()
                {
                    cx.notify();
                } else if self.options_open {
                    self.toggle_options(window, cx);
                } else if self.filter.focus_handle(cx).is_focused(window) {
                    if self.filter.read(cx).text().is_empty() {
                        self.run(&Command::FocusTree, window, cx);
                    } else {
                        self.filter.update(cx, |filter, cx| filter.set_text("", cx));
                    }
                }
            }
        }
    }

    fn selected_file(&self) -> Option<String> {
        let row = self.tree.row(self.selected_row()?)?;
        (row.kind == RowKind::File).then_some(row.path)
    }

    // Drawing

    fn draw_tree_row(
        &self,
        at: usize,
        row: TreeRow,
        palette: &Palette,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let is_folder = row.kind == RowKind::Folder;
        let colour = match row.status {
            Some(status) => palette.status(status),
            None if row.changed > 0 => palette.warn,
            None => palette.text,
        };
        let (mark, status) = row.status.map(status_mark).unwrap_or_default();
        let hover = palette.hover;
        let name: String = row
            .name
            .chars()
            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
            .collect();
        div()
            .id(at)
            .debug_selector(move || format!("tree-row-{at}"))
            .role(Role::TreeItem)
            .aria_label(if status.is_empty() {
                name.clone()
            } else {
                format!("{name}, {status}")
            })
            .aria_level(row.depth as usize + 1)
            .aria_selected(row.selected)
            .when(is_folder, |this| this.aria_expanded(row.expanded))
            .when(row.selected && focused, |this| {
                this.aria_active_descendant()
            })
            .h(ROW_HEIGHT)
            .w_full()
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(8.) + INDENT * row.depth as f32)
            .pr(px(8.))
            .cursor_pointer()
            .map(|this| {
                if row.selected {
                    this.bg(palette.selection)
                } else {
                    this.hover(move |style| style.bg(hover))
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select_row(at, cx);
                let Some(row) = this.tree.row(at) else { return };
                if row.kind == RowKind::Folder {
                    this.toggle_folder(at, cx);
                } else {
                    let twice = event.click_count() > 1;
                    this.open_file(&row.path, twice, twice, window, cx);
                }
            }))
            .child(
                div()
                    .w(px(12.))
                    .flex_none()
                    .text_color(palette.muted)
                    .child(match (is_folder, row.expanded) {
                        (true, true) => "\u{25be}",
                        (true, false) => "\u{25b8}",
                        _ => "",
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(colour)
                    .child(name),
            )
            .child(div().flex_none().text_color(colour).child(
                if row.changed > 0 && row.status.is_none() {
                    "\u{2022}"
                } else {
                    mark
                },
            ))
    }

    fn draw_tree(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<gpui::Div>> {
        let palette = Palette::of(window);
        let focused = self.tree_focus.is_focused(window);
        self.tree
            .rows(range.clone())
            .into_iter()
            .zip(range)
            .map(|(row, at)| self.draw_tree_row(at, row, &palette, focused, cx))
            .collect()
    }

    fn render_sidebar(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let files = self.tree.report().files;
        let matches = self.tree.filter_matches();
        let count = match matches {
            Some(found) => format!(
                "{} of {}",
                super::text::grouped(found),
                plural(files, "file", "files")
            )
            .into(),
            None => plural(files, "file", "files"),
        };
        let mut summary = count.to_string();
        for note in &self.tree_notes {
            summary.push_str(". ");
            summary.push_str(note);
        }
        let accent = palette.accent;
        let focused = self.tree_focus.is_focused(window);
        let visible = self.tree.visible_len();
        let body = match &self.tree_state {
            TreeState::Loading => placeholder("Loading files\u{2026}", palette).into_any_element(),
            TreeState::Failed(message) => div()
                .id("tree-failure")
                .role(Role::Alert)
                .aria_label(format!("Could not list the files. {message}"))
                .p(px(12.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(8.))
                .text_color(palette.danger)
                .child(format!("Could not list the files. {message}"))
                .child(
                    button("tree-retry", "Retry", palette)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
                .into_any_element(),
            TreeState::Ready if visible == 0 => placeholder(
                if matches.is_some() {
                    "No file matches."
                } else {
                    "This folder is empty."
                },
                palette,
            )
            .into_any_element(),
            TreeState::Ready => uniform_list("tree-rows", visible, cx.processor(Self::draw_tree))
                .track_scroll(&self.tree_scroll)
                .size_full()
                .into_any_element(),
        };
        div()
            .id("explorer-sidebar")
            .w(self.tree_width)
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::BOLD)
                            .child(self.name.clone()),
                    )
                    .child(
                        button("explorer-collapse", "Collapse all", palette)
                            .on_click(cx.listener(|this, _, _, cx| this.set_all_folded(true, cx))),
                    )
                    .child(
                        button("explorer-refresh", "Refresh", palette)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            )
            .child(
                div()
                    .mx(px(8.))
                    .mb(px(6.))
                    .px(px(6.))
                    .py(px(3.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.bg)
                    .child(self.filter.clone())
                    .child(
                        button("filter-fuzzy", "Fuzzy", palette)
                            .aria_toggled(self.fuzzy.into())
                            .when(self.fuzzy, |this| {
                                this.bg(palette.accent).text_color(palette.on_accent)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.fuzzy = !this.fuzzy;
                                this.apply_filter(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("explorer-tree")
                    .debug_selector(|| "explorer-tree".to_string())
                    .key_context("ExplorerTree")
                    .track_focus(&self.tree_focus)
                    .tab_stop(true)
                    .role(Role::Tree)
                    .aria_label(format!("Files in {}", self.name))
                    .on_action(cx.listener(Self::run_tree))
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .when(focused, |this| this.border_color(accent))
                    .child(body),
            )
            .child(
                div()
                    .id("tree-summary")
                    .role(Role::Status)
                    .aria_label(summary)
                    .px(px(10.))
                    .py(px(4.))
                    .border_t_1()
                    .border_color(palette.border)
                    .text_color(palette.muted)
                    .child(count)
                    .children(
                        self.tree_notes
                            .iter()
                            .map(|note| div().text_color(palette.warn).child(note.clone())),
                    ),
            )
    }

    fn render_tab(
        &self,
        group: GroupId,
        at: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<gpui::Div>> {
        let data = self.groups.group(group)?;
        let tab = data.tabs().get(at)?;
        let key = tab.key.clone();
        let is_active = data.active() == Some(&key);
        let dirty = self
            .documents
            .get(&key.path)
            .is_some_and(|document| document.read(cx).is_dirty());
        let title: SharedString = match key.kind {
            TabKind::File => tab.name().to_string().into(),
            TabKind::Diff => format!("{} (changes)", tab.name()).into(),
        };
        let mut label = title.to_string();
        if dirty {
            label.push_str(", unsaved");
        }
        if tab.preview {
            label.push_str(", preview");
        }
        let dragged = DraggedTab {
            group,
            key: key.clone(),
        };
        let (drag_title, hover) = (title.clone(), palette.hover);
        let (close_key, middle_key, pin_key) = (key.clone(), key.clone(), key.clone());
        Some(
            div()
                .id(("tab", at))
                .debug_selector(move || format!("tab-{at}"))
                .role(Role::Tab)
                .aria_label(label)
                .aria_description(key.path.clone())
                .aria_selected(is_active)
                .aria_position_in_set(at + 1)
                .aria_size_of_set(data.tabs().len())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(30.))
                .pl(px(10.))
                .pr(px(6.))
                .border_r_1()
                .border_color(palette.border)
                .cursor_pointer()
                .text_color(palette.muted)
                .when(is_active, |this| {
                    this.bg(palette.bg).text_color(palette.text)
                })
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if event.click_count() > 1 {
                        this.groups.pin(group, &pin_key);
                    }
                    this.activate(group, &pin_key, window, cx);
                }))
                .on_aux_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if event.is_middle_click() {
                        this.close_tabs(group, vec![middle_key.clone()], window, cx);
                    }
                }))
                .on_drag(dragged, move |_, _, _, cx| {
                    cx.new(|_| DragLabel(drag_title.clone()))
                })
                .drag_over::<DraggedTab>(move |style, _, _, _| style.bg(hover))
                .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                    this.move_tab(tab.group, &tab.key, group, Some(at), window, cx);
                }))
                .child(div().when(tab.preview, |this| this.italic()).child(title))
                .child(div().w(px(8.)).text_color(palette.warn).child(if dirty {
                    "\u{25cf}"
                } else {
                    ""
                }))
                .child(
                    div()
                        .id(("tab-close", at))
                        .debug_selector(move || format!("tab-close-{at}"))
                        .role(Role::Button)
                        .aria_label("Close tab")
                        .px(px(4.))
                        .rounded(px(3.))
                        .hover(move |style| style.bg(hover))
                        .child("\u{00d7}")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tabs(group, vec![close_key.clone()], window, cx);
                        })),
                ),
        )
    }

    fn render_group(
        &mut self,
        at: usize,
        id: GroupId,
        width: f32,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(group) = self.groups.group(id) else {
            return div().into_any_element();
        };
        let count = group.tabs().len();
        let active = group.active().cloned();
        let is_active_group = self.groups.active_group().id() == id;
        let active_at = active
            .as_ref()
            .and_then(|key| group.tabs().iter().position(|tab| tab.key == *key));
        let strip = self.tab_strips.entry(id).or_default();
        strip.follow(active.as_ref(), active_at);
        let tab_scroll = strip.scroll.clone();
        let tabs: Vec<_> = (0..count)
            .filter_map(|tab| self.render_tab(id, tab, palette, cx))
            .collect();
        let hover = palette.hover;
        let pane = match &active {
            None => placeholder("Choose a file to read it here.", palette).into_any_element(),
            Some(key) => match key.kind {
                TabKind::Diff => div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .children(
                        self.documents
                            .get(&key.path)
                            .filter(|document| document.read(cx).is_dirty())
                            .map(|_| {
                                banner("diff-unsaved", palette.warn, palette)
                                    .role(Role::Status)
                                    .aria_label("Unsaved changes are not shown here.")
                                    .child("Unsaved changes are not shown here.")
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .children(self.diffs.get(&(id, key.path.clone())).cloned()),
                    )
                    .into_any_element(),
                TabKind::File => self.render_file(id, &key.path, palette, cx),
            },
        };
        div()
            .id(("group", at))
            .w(relative(width))
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.groups.active_group().id() != id {
                        this.groups.focus(id);
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .id("tab-strip")
                    .debug_selector(move || format!("tab-strip-{at}"))
                    .role(Role::TabList)
                    .aria_label("Open files")
                    .flex()
                    .flex_none()
                    .h(px(31.))
                    .overflow_x_scroll()
                    .track_scroll(&tab_scroll)
                    .bg(palette.surface)
                    .border_b_1()
                    .border_color(if is_active_group {
                        palette.accent
                    } else {
                        palette.border
                    })
                    .drag_over::<DraggedTab>(move |style, _, _, _| style.bg(hover))
                    .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                        let end = this
                            .groups
                            .group(id)
                            .map_or(0, |group| group.tabs().len() - usize::from(tab.group == id));
                        this.move_tab(tab.group, &tab.key, id, Some(end), window, cx);
                    }))
                    .children(tabs),
            )
            .child(
                div()
                    .id("tab-panel")
                    .role(Role::TabPanel)
                    .flex_1()
                    .min_h_0()
                    .child(pane),
            )
            .into_any_element()
    }

    fn render_file(
        &mut self,
        group: GroupId,
        path: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pane = (group, path.to_string());
        let Some(history) = self.histories.get(&pane).cloned() else {
            return self.render_current(group, path, palette, cx);
        };
        let is_narrow = self.is_narrow(group);
        let body = if history.read(cx).shown().is_some() {
            self.render_version(&pane, &history, is_narrow, palette, cx)
        } else {
            self.render_current(group, path, palette, cx)
        };
        // The first version asked for is being read; the file is still shown.
        let opening = (history.read(cx).shown().is_none())
            .then(|| history.read(cx).banner_text())
            .flatten()
            .map(|text| {
                banner("version-opening", palette.muted, palette)
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .child(text)
            });
        div()
            .size_full()
            .flex()
            .when(is_narrow, |this| this.flex_col())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(opening)
                    .child(div().flex_1().min_h_0().child(body)),
            )
            .child(
                div()
                    .flex_none()
                    .border_color(palette.border)
                    .map(|this| {
                        if is_narrow {
                            this.w_full().h(relative(0.4)).border_t_1()
                        } else {
                            this.w(HISTORY_WIDTH).h_full().border_l_1()
                        }
                    })
                    .child(history),
            )
            .into_any_element()
    }

    /// Whether a group has no room for the history beside its code.
    fn is_narrow(&self, group: GroupId) -> bool {
        let part = self.groups.group(group).map_or(1., |it| it.fraction());
        self.groups_width
            .is_some_and(|all| all * (part as f32) < HISTORY_WIDTH + MIN_WIDTH_BESIDE_HISTORY)
    }

    /// An old version, in the place of the editor and marked as what it is.
    fn render_version(
        &self,
        pane: &(GroupId, String),
        history: &Entity<FileHistory>,
        is_narrow: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = history.read(cx);
        let Some(version) = state.shown() else {
            return div().into_any_element();
        };
        let text = state.banner_text().unwrap_or_default();
        let back = history.clone();
        let bar = banner("old-version", palette.text, palette)
            .when(!is_narrow, |this| this.flex_nowrap())
            .role(Role::Status)
            .aria_label(text.clone())
            .bg(palette.selection)
            .child(
                div()
                    .debug_selector(|| "old-version-text".to_string())
                    .min_w_0()
                    .map(|this| {
                        if is_narrow {
                            this.w_full().line_clamp(2)
                        } else {
                            this.flex_1().truncate()
                        }
                    })
                    .child(text),
            )
            .child(
                button("back-to-current", "Back to current", palette)
                    .bg(palette.bg)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        back.update(cx, FileHistory::back_to_current);
                        this.focus_active(window, cx);
                    })),
            );
        let (body, editor) = match &version.file {
            None => (
                placeholder("This commit deleted the file.", palette).into_any_element(),
                None,
            ),
            Some(file) => (
                Self::render_body(
                    file.document.read(cx),
                    None,
                    Some(file.editor.clone()),
                    palette,
                ),
                Some(&file.editor),
            ),
        };
        let has_text = editor.is_some_and(|it| it.read(cx).document().read(cx).buffer().is_some());
        let stand_in = editor.or_else(|| self.editors.get(pane));
        let stand_in = stand_in
            .filter(|_| !has_text)
            .map(|editor| editor.focus_handle(cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .when_some(stand_in, |this, focus| this.track_focus(&focus))
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The file as it is now, with the draft.
    fn render_current(
        &mut self,
        group: GroupId,
        path: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entity) = self.documents.get(path).cloned() else {
            return div().into_any_element();
        };
        let pane = (group, path.to_string());
        let preview = entity.read(cx).visible_preview().cloned();
        let preview = preview.map(|preview| {
            let view = self
                .previews
                .entry(pane.clone())
                .or_insert_with(|| cx.new(|_| PreviewPane::new(preview.clone())))
                .clone();
            view.update(cx, |view, cx| view.set(preview, cx));
            view
        });
        let document = entity.read(cx);
        let mut bars: Vec<AnyElement> = Vec::new();
        if let Some(conflict) = document.conflict() {
            let (reload, overwrite) = (path.to_string(), path.to_string());
            bars.push(
                banner("conflict", palette.warn, palette)
                    .role(Role::Alert)
                    .aria_label(conflict.message.clone())
                    .child(div().flex_1().min_w_0().child(conflict.message.clone()))
                    .child(
                        button("conflict-reload", "Reload and lose my changes", palette)
                            .on_click(cx.listener(move |this, _, _, cx| this.reload(&reload, cx))),
                    )
                    .child(
                        button("conflict-overwrite", "Overwrite the file", palette).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.save(&overwrite, true, window, cx);
                            }),
                        ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(message) = document.save_error() {
            let message = format!("Not saved. {message}");
            let entity = entity.clone();
            bars.push(
                banner("save-error", palette.danger, palette)
                    .role(Role::Alert)
                    .aria_label(message.clone())
                    .child(div().flex_1().min_w_0().child(message))
                    .child(button("save-error-dismiss", "Dismiss", palette).on_click(
                        move |_, _, cx| {
                            entity.update(cx, |document, cx| document.dismiss_save_error(cx));
                        },
                    ))
                    .into_any_element(),
            );
        }
        if document.can_switch_view() {
            let label = if document.visible_preview().is_some() {
                "Show text"
            } else {
                "Show preview"
            };
            let entity = entity.clone();
            bars.push(
                banner("view-switch", palette.muted, palette)
                    .child(button("view-switch-button", label, palette).on_click(
                        move |_, _, cx| {
                            entity.update(cx, |document, cx| document.toggle_text(cx));
                        },
                    ))
                    .into_any_element(),
            );
        }
        let editor_drawn = preview.is_none() && document.buffer().is_some();
        let editor = self.editors.get(&pane).cloned();
        let body = Self::render_body(document, preview, editor, palette);
        // The editor holds the pane's focus. Where something else is drawn, the
        // pane stands in for it, or Close and the rest would have no focus.
        let stand_in = (!editor_drawn)
            .then(|| {
                self.editors
                    .get(&pane)
                    .map(|editor| editor.focus_handle(cx))
            })
            .flatten();
        div()
            .size_full()
            .flex()
            .flex_col()
            .when_some(stand_in, |this, focus| this.track_focus(&focus))
            .children(bars)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_body(
        document: &Document,
        preview: Option<Entity<PreviewPane>>,
        editor: Option<Entity<CodeEditor>>,
        palette: &Palette,
    ) -> AnyElement {
        match (preview, document.body()) {
            (Some(preview), _) => preview.into_any_element(),
            (None, Body::Loading) => placeholder("Loading\u{2026}", palette).into_any_element(),
            (None, Body::Failed(message)) => {
                placeholder(format!("Could not open this file. {message}"), palette)
                    .into_any_element()
            }
            (None, Body::Text(_)) => div()
                .size_full()
                .font_family(CODE_FONT)
                .children(editor)
                .into_any_element(),
            (None, Body::Image(image)) => div()
                .id("image")
                .role(Role::Image)
                .aria_label(document.path().to_string())
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.))
                .child(
                    img(image.clone())
                        .max_w_full()
                        .max_h_full()
                        .object_fit(gpui::ObjectFit::ScaleDown)
                        .with_fallback({
                            let palette = *palette;
                            move || {
                                placeholder("This picture could not be decoded.", &palette)
                                    .into_any_element()
                            }
                        }),
                )
                .into_any_element(),
            (None, Body::Binary { mime, size }) => placeholder(
                format!(
                    "This is a binary file ({mime}, {}), so it is not shown as text.",
                    human_size(*size as u64)
                ),
                palette,
            )
            .into_any_element(),
        }
    }

    fn render_prompt(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<gpui::Div>> {
        let prompt = self.prompt.as_ref()?;
        let message = match prompt.unsaved.as_slice() {
            [path] => format!("Save the changes to '{path}' before closing?"),
            paths => format!("Save the changes to {} files before closing?", paths.len()),
        };
        Some(
            banner("close-prompt", palette.text, palette)
                .role(Role::AlertDialog)
                .aria_label(message.clone())
                .child(div().flex_1().min_w_0().child(message))
                .map(|this| {
                    if prompt.saving {
                        return this.child("Saving\u{2026}");
                    }
                    this.child(button("prompt-save", "Save", palette).on_click(
                        cx.listener(|this, _, window, cx| this.answer_prompt(true, window, cx)),
                    ))
                    .child(button("prompt-discard", "Do not save", palette).on_click(
                        cx.listener(|this, _, window, cx| this.answer_prompt(false, window, cx)),
                    ))
                    .child(
                        button("prompt-cancel", "Cancel", palette).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.prompt = None;
                                cx.notify();
                            },
                        )),
                    )
                }),
        )
    }

    /// What stands beside the code, and why some of it may be missing.
    fn render_options(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<gpui::Div>> {
        if !self.options_open {
            return None;
        }
        let settings = self.settings.read(cx);
        let (side, overview) = (settings.side, settings.overview);
        let chosen = |this: Stateful<gpui::Div>, on: bool| {
            this.when(on, |this| {
                this.bg(palette.accent).text_color(palette.on_accent)
            })
        };
        let choices = MarginSide::ALL.map(|choice| {
            let on = choice == side;
            // A mark as well as the colour says which one it is.
            let label = if on {
                format!("\u{2713} {}", choice.label())
            } else {
                choice.label().to_string()
            };
            let choose = cx.listener(move |this, _, _, cx| {
                this.settings.update(cx, |settings, cx| {
                    settings.side = choice;
                    cx.notify();
                });
                cx.notify();
            });
            chosen(button(choice.id(), label, palette), on)
                .role(Role::RadioButton)
                .aria_label(choice.label())
                .aria_toggled(on.into())
                .when(on, |this| this.track_focus(&self.options_focus))
                .on_click(choose)
        });
        let margin = self
            .active_file()
            .and_then(|(group, path)| self.shown_editor(group, &path, cx))
            .map(|editor| editor.read(cx).margin().clone());
        let state = margin.as_ref().map(|margin| margin.read(cx));
        let notes: Vec<String> = state
            .map(|margin| margin.notes().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        let failed = state.is_some_and(Margin::failed);
        Some(
            banner("margin-options", palette.text, palette)
                .role(Role::Group)
                .aria_label("What stands beside the code")
                .child("Left of the code:")
                .child(
                    div()
                        .id("margin-sides")
                        .role(Role::RadioGroup)
                        .aria_label("Left of the code")
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .children(choices),
                )
                .child(
                    chosen(button("margin-overview", "Overview", palette), overview)
                        .aria_label("Whole-file overview on the right")
                        .aria_toggled(overview.into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.update(cx, |settings, cx| {
                                settings.overview = !overview;
                                cx.notify();
                            });
                            cx.notify();
                        })),
                )
                .child(
                    button("margin-previous", "Previous change", palette)
                        .aria_keyshortcuts("Alt+Shift+F5")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.run(&ExplorerCommand::PreviousChange, window, cx);
                        })),
                )
                .child(
                    button("margin-next", "Next change", palette)
                        .aria_keyshortcuts("Alt+F5")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.run(&ExplorerCommand::NextChange, window, cx);
                        })),
                )
                .when(!notes.is_empty(), |this| {
                    let text = notes.join(" ");
                    let colour = if failed { palette.warn } else { palette.muted };
                    this.child(
                        div()
                            .id("margin-notes")
                            .role(Role::Status)
                            .aria_label(text.clone())
                            .text_color(colour)
                            .child(text),
                    )
                })
                .when_some(margin.filter(|_| failed), |this, margin| {
                    this.child(
                        button("margin-retry", "Try again", palette)
                            .on_click(move |_, _, cx| margin.update(cx, Margin::reload)),
                    )
                })
                .child(div().flex_1())
                .child(
                    button("margin-options-close", "Close", palette)
                        .aria_label("Close these choices")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_options(window, cx);
                        })),
                ),
        )
    }

    fn render_send(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<gpui::Div>> {
        let send = self.send.as_ref()?;
        let bar = banner("send-to-agent", palette.text, palette)
            .role(Role::Dialog)
            .aria_label(format!("Send {} to an agent", send.place))
            .child(format!("Send {} to:", send.place));
        let bar = match &send.agents {
            Agents::Loading => bar.child("Looking for agent sessions\u{2026}"),
            Agents::Failed(message) => bar.child(
                div()
                    .text_color(palette.danger)
                    .child(format!("Could not list agent sessions. {message}")),
            ),
            Agents::Ready(agents) if agents.is_empty() => {
                bar.child("No agent session is running in this project.")
            }
            Agents::Ready(agents) => {
                bar.children(agents.iter().enumerate().map(|(at, agent)| {
                    let id = agent.id.clone();
                    // A wrapper gives each button of the same name its own id.
                    div().id(("agent", at)).child(
                        button("agent-choice", agent.label.clone(), palette).on_click(
                            cx.listener(move |this, _, _, cx| this.send_to(id.clone(), cx)),
                        ),
                    )
                }))
            }
        };
        Some(
            bar.child(div().flex_1())
                .child(
                    button("send-cancel", "Cancel", palette).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.send = None;
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    /// Opens the choices about the margin, and says what it shows.
    fn render_margin_button(
        &self,
        group: GroupId,
        path: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<gpui::Div>> {
        let editor = self.shown_editor(group, path, cx)?;
        let editor = editor.read(cx);
        let document = editor.document().read(cx);
        document.buffer()?;
        if document.visible_preview().is_some() {
            return None;
        }
        let margin = editor.margin().read(cx);
        let side = self.settings.read(cx).side;
        let mut label = format!("Margin: {}", side.short());
        if let Some(drawn) = margin.changes() {
            label = format!(
                "Margin: {}, {}",
                side.short(),
                plural(drawn.marks.len(), "change", "changes")
            );
        }
        if margin.failed() {
            // Nothing drawn must not read as nothing changed.
            label.push_str(" (couldn't be read)");
        }
        Some(
            button("status-margin", label, palette)
                .py(px(0.))
                .aria_expanded(self.options_open)
                .aria_keyshortcuts("Alt+Shift+M")
                .on_click(cx.listener(|this, _, window, cx| this.toggle_options(window, cx))),
        )
    }

    fn render_status(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let group = self.groups.active_group();
        let mut parts: Vec<SharedString> = Vec::new();
        let mut warnings: Vec<SharedString> = Vec::new();
        if let Some(key) = group.active() {
            let shown = (key.kind == TabKind::File)
                .then(|| self.shown_editor(group.id(), &key.path, cx))
                .flatten();
            let commit = self.shown_commit(group.id(), &key.path, cx);
            parts.push(match commit.filter(|_| key.kind == TabKind::File) {
                Some(commit) => format!("{} as of {}", key.path, short_id(&commit)).into(),
                None => key.path.clone().into(),
            });
            let document = shown
                .as_ref()
                .map(|editor| editor.read(cx).document().read(cx));
            if let (TabKind::File, Some(document)) = (key.kind, document) {
                // A table or notebook has no cursor to report.
                let text = document
                    .buffer()
                    .filter(|_| document.visible_preview().is_none());
                if let (Some(buffer), Some(editor)) = (text, &shown) {
                    let head = editor.read(cx).selection(cx).head;
                    let column = buffer.line(head.line)[..head.column].chars().count() + 1;
                    parts.push(format!("Line {}, column {column}", head.line + 1).into());
                    parts.push(match buffer.indent_style() {
                        IndentStyle::Tabs => "Tabs".into(),
                        IndentStyle::Spaces(width) => format!("Spaces: {width}").into(),
                    });
                    parts.push(match buffer.line_ending() {
                        LineEnding::Lf => "LF".into(),
                        LineEnding::CrLf => "CRLF".into(),
                    });
                    if buffer.dropped_undo() > 0 {
                        warnings.push(
                            format!(
                                "{} no longer undoable",
                                plural(buffer.dropped_undo(), "early edit is", "early edits are")
                            )
                            .into(),
                        );
                    }
                }
                if document.is_saving() {
                    parts.push("Saving\u{2026}".into());
                }
                if let Some(reason) = document.read_only() {
                    warnings.push(format!("Read-only: {reason}").into());
                }
                if let Some(note) = document.highlight_note() {
                    warnings.push(note.to_string().into());
                }
            }
        }
        let label = [parts.as_slice(), warnings.as_slice()].concat().join(", ");
        let pane = self.active_file();
        let has_file = pane.is_some();
        let has_history = pane
            .as_ref()
            .is_some_and(|pane| self.histories.contains_key(pane));
        let margin =
            pane.and_then(|(group, path)| self.render_margin_button(group, &path, palette, cx));
        div()
            .id("explorer-status")
            // Not a live region: it changes with every step of the cursor.
            .role(Role::Group)
            .aria_label(label)
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(16.))
            .px(px(10.))
            .py(px(3.))
            .min_h(px(24.))
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .text_color(palette.muted)
            .children(parts)
            .children(
                warnings
                    .into_iter()
                    .map(|text| div().text_color(palette.warn).child(text)),
            )
            .child(div().flex_1())
            .children(self.announcement.clone().map(|text| {
                div()
                    .id("announcement")
                    .debug_selector(|| "announcement".to_string())
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .text_color(palette.text)
                    .child(text)
            }))
            .children(margin)
            .when(has_file, |this| {
                this.child(
                    button("status-history", "History", palette)
                        .py(px(0.))
                        .aria_label("Commits that changed this file")
                        .aria_expanded(has_history)
                        .aria_keyshortcuts("Alt+Shift+H")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_history(window, cx)),
                        ),
                )
            })
    }
}

impl Focusable for ExplorerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.tree_focus.clone()
    }
}

impl Render for ExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let layout: Vec<(GroupId, f32)> = self
            .groups
            .groups()
            .iter()
            .map(|group| (group.id(), group.fraction() as f32))
            .collect();
        let mut panes: Vec<AnyElement> = Vec::new();
        for (at, (id, width)) in layout.into_iter().enumerate() {
            if at > 0 {
                panes.push(
                    div()
                        .id(("divider", at))
                        .debug_selector(move || format!("divider-{at}"))
                        .role(Role::Splitter)
                        .aria_label("Resize the groups")
                        .w(px(4.))
                        .flex_none()
                        .h_full()
                        .bg(palette.border)
                        .cursor_col_resize()
                        .on_drag(DraggedDivider(at - 1), |_, _, _, cx| {
                            cx.new(|_| DragLabel(SharedString::default()))
                        })
                        .into_any_element(),
                );
            }
            panes.push(self.render_group(at, id, width, &palette, cx));
        }
        // Where the history goes depends on the room there is, which only a
        // drawn frame knows. It is asked after the frame: a change noted while
        // drawing would not draw again.
        let (this, known) = (cx.weak_entity(), self.groups_width);
        let measure = canvas(
            move |bounds, _, cx| {
                let width = Some(bounds.size.width);
                if width != known {
                    cx.defer(move |cx| {
                        // Nothing to lay out once the view is gone.
                        let _ = this.update(cx, |this, cx| {
                            this.groups_width = width;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let notice = self.notice.clone().map(|notice| {
            let is_error = notice.tone == Tone::Error;
            let colour = match notice.tone {
                Tone::Good => palette.ok,
                Tone::Caution => palette.warn,
                Tone::Error => palette.danger,
            };
            banner("notice", colour, &palette)
                .role(if is_error { Role::Alert } else { Role::Status })
                .aria_label(notice.text.clone())
                .child(div().flex_1().min_w_0().child(notice.text))
                .child(
                    button("notice-dismiss", "Dismiss", &palette).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        },
                    )),
                )
        });
        div()
            .id("explorer")
            .key_context("Explorer")
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.bg)
            .text_color(palette.text)
            .font_family(UI_FONT)
            .text_size(px(13.))
            .line_height(px(18.))
            .on_action(cx.listener(Self::run))
            .children(self.render_prompt(&palette, cx))
            .children(self.render_send(&palette, cx))
            .children(self.render_options(&palette, cx))
            .children(notice)
            .child(
                div()
                    .id("explorer-body")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .on_drag_move::<DraggedTreeEdge>(cx.listener(
                        |this, event: &gpui::DragMoveEvent<DraggedTreeEdge>, _, cx| {
                            let most = event.bounds.size.width - MIN_EDITOR_WIDTH;
                            let width = event.event.position.x - event.bounds.left();
                            this.tree_width = width.min(most).max(MIN_TREE_WIDTH);
                            cx.notify();
                        },
                    ))
                    .child(self.render_sidebar(&palette, window, cx))
                    .child(
                        div()
                            .id("tree-edge")
                            .debug_selector(|| "tree-edge".to_string())
                            .role(Role::Splitter)
                            .aria_label("Resize the file tree")
                            .w(px(4.))
                            .flex_none()
                            .h_full()
                            .bg(palette.border)
                            .cursor_col_resize()
                            .on_drag(DraggedTreeEdge, |_, _, _, cx| {
                                cx.new(|_| DragLabel(SharedString::default()))
                            }),
                    )
                    .child(
                        div()
                            .id("groups")
                            .debug_selector(|| "groups".to_string())
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .on_drag_move::<DraggedDivider>(cx.listener(
                                |this, event: &gpui::DragMoveEvent<DraggedDivider>, _, cx| {
                                    let divider = event.drag(cx).0;
                                    let left: f64 = this.groups.groups()[..=divider]
                                        .iter()
                                        .map(|group| group.fraction())
                                        .sum();
                                    let at = f64::from(
                                        (event.event.position.x - event.bounds.left())
                                            / event.bounds.size.width,
                                    );
                                    this.groups.resize(divider, at - left);
                                    cx.notify();
                                },
                            ))
                            .relative()
                            .children(panes)
                            .child(measure),
                    ),
            )
            .child(self.render_status(&palette, cx))
    }
}
