// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The explorer's tree: the files of a root, filtered, picked and acted on.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, App, ClickEvent, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, HighlightStyle, MouseButton, MouseDownEvent, Pixels,
    Point, Role, ScrollStrategy, Stateful, StyledText, Task, UniformListScrollHandle, Window,
};
use waylode_gpui_views::explorer::backend::AgentTarget;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::theme::TEXT_MICRO;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, empty, failure, icon_button, loading, notice, row_id,
    tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{
    icon, Destination, Icon, Load, Menu, MenuEntry, SurfaceEvent, TextField, TextFieldEvent, Theme,
};

use super::actions::{Actions, Host};
use super::ask;
use super::search::{OpenHit, SearchPanel};
use crate::model::agents::AgentEdits;
use crate::model::file_ops::{is_at_or_under, remap};
use crate::model::file_query::{
    classify_path, filter, parse, PathIntent, StatusScope, DEFAULT_FILTER_MAX_MILLIS,
};
use crate::model::file_status::{
    classify, dirty_ancestors, has_unstaged_changes, matches_scope, merge_listed, summarize,
    understated_title, ChangeKind,
};
use crate::model::file_tree::{
    ancestors_of, extensions, name_of, parent_row, range_of, sorted_rows, FileRow, FileSort,
};
use crate::model::formats::{text_format, PreviewMode, TextFormat};
use crate::model::search::{FieldEscape, Rail};
use crate::wire::{FileStatus, ResolvedPathTarget};

const QUERY_SYNTAX: &str = "name · /path/to/file · *.ts glob · /regex/ · ~fuzzy · is:staged";
const FILTER_DELAY: Duration = Duration::from_millis(120);
const PROBE_DELAY: Duration = Duration::from_millis(160);
const PAGE: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum TreeKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Left,
    Right,
    Open,
    PickUp,
    PickDown,
    Menu,
    Escape,
}

/// Keys of the field over the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum FieldKey {
    Escape,
    ToTree,
}

pub(super) fn bind_keys(cx: &mut App) {
    use waylode_gpui_views::kit::bind;
    let tree: [(&str, TreeKey); 15] = [
        ("up", TreeKey::Up),
        ("down", TreeKey::Down),
        ("pageup", TreeKey::PageUp),
        ("pagedown", TreeKey::PageDown),
        ("home", TreeKey::Home),
        ("end", TreeKey::End),
        ("left", TreeKey::Left),
        ("right", TreeKey::Right),
        ("enter", TreeKey::Open),
        ("space", TreeKey::Open),
        ("shift-up", TreeKey::PickUp),
        ("shift-down", TreeKey::PickDown),
        ("shift-f10", TreeKey::Menu),
        ("menu", TreeKey::Menu),
        ("escape", TreeKey::Escape),
    ];
    let tree = tree.map(|(key, it)| (key, Box::new(it) as Box<dyn gpui::Action>));
    bind(cx, "FilesTree", tree.into());
    bind(
        cx,
        "FilesField",
        vec![("escape", Box::new(FieldKey::Escape))],
    );
    // Deeper than the field's own keys, where a one-line field has no use for it.
    bind(
        cx,
        "FilesField > TextField",
        vec![("down", Box::new(FieldKey::ToTree))],
    );
}

/// How a file is to be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenHow {
    /// In the tab that browsing reuses.
    Look,
    Keep,
    Side,
    Changes,
    As(PreviewMode),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TreeEvent {
    Open {
        path: String,
        how: OpenHow,
        line: Option<usize>,
        column: Option<usize>,
    },
    Blame(String),
    /// Browse a folder outside Git, and open this file of it.
    Browse {
        folder: String,
        file: Option<String>,
        line: Option<usize>,
        column: Option<usize>,
    },
    /// Leave the folder for the repository.
    Back,
    AllowEdits,
    Surface(SurfaceEvent),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MenuChoice {
    Open(OpenHow),
    Edit,
    OpenOutside,
    Reveal,
    Stage,
    Unstage,
    Discard,
    DiffTab,
    Blame,
    Move,
    Delete,
    NewFile,
    NewFolder,
    Send,
    SendTo(String),
    Tray,
    Copy,
    CopyFull,
    ClearPicked,
    Sort(FileSort),
}

/// What the path in the field turned out to be.
struct Probe {
    intent: PathIntent,
    target: Load<ResolvedPathTarget>,
    /// Why the last try to open it did nothing.
    problem: Option<String>,
    /// It was pressed before the host had answered.
    open_when_known: bool,
}

pub struct TreePanel {
    actions: Entity<Actions>,
    host: Host,
    /// The repository to go back to from a folder.
    pub(super) has_repository: bool,
    pub(super) folder_writable: bool,
    pub(super) folder_problem: Option<String>,
    rail: Rail,
    field: Entity<TextField>,
    /// The name filter as typed; the field holds the pattern in contents mode.
    query: String,
    search: Entity<SearchPanel>,
    filter_task: Option<Task<()>>,
    turn: Turn,
    /// Every path there is, and those the filter keeps.
    all: Arc<Vec<String>>,
    shown: Vec<String>,
    partial: bool,
    query_problem: Option<String>,
    statuses: HashMap<String, FileStatus>,
    dirty_folders: HashMap<String, usize>,
    scope: StatusScope,
    ext: Option<String>,
    sort: FileSort,
    filters_open: bool,
    closed: HashSet<String>,
    rows: Vec<FileRow>,
    cursor: Option<usize>,
    picked: HashSet<String>,
    anchor: Option<String>,
    /// The file in front in the editor.
    open_path: Option<String>,
    probe: Option<Probe>,
    probe_turn: Turn,
    probe_task: Option<Task<()>>,
    menu: Option<Entity<Menu<MenuChoice>>>,
    /// The rows the open menu is about.
    menu_rows: Vec<FileRow>,
    agents: Load<Vec<AgentTarget>>,
    pub(super) edits: AgentEdits,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<TreeEvent> for TreePanel {}

impl Focusable for TreePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TreePanel {
    pub fn new(actions: Entity<Actions>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = actions.read(cx).host().clone();
        let field = cx.new(|cx| {
            TextField::new("files-filter", "Filter files", cx).placeholder("Filter files")
        });
        cx.subscribe_in(&field, window, |this, _, event, window, cx| match event {
            TextFieldEvent::Changed => this.field_changed(cx),
            TextFieldEvent::Submitted => this.field_submitted(window, cx),
            TextFieldEvent::Blurred => cx.notify(),
        })
        .detach();
        let search = cx.new(|cx| SearchPanel::new(host.clone(), window, cx));
        cx.subscribe(&search, |_, _, hit: &OpenHit, cx| {
            cx.emit(TreeEvent::Open {
                path: hit.path.clone(),
                how: OpenHow::Look,
                line: hit.line,
                column: hit.column,
            });
        })
        .detach();
        cx.observe(&actions, |this, _, cx| this.take_listing(cx))
            .detach();
        let mut this = Self {
            actions,
            host,
            has_repository: true,
            folder_writable: false,
            folder_problem: None,
            rail: Rail::Files,
            field,
            query: String::new(),
            search,
            filter_task: None,
            turn: Turn::default(),
            all: Arc::default(),
            shown: Vec::new(),
            partial: false,
            query_problem: None,
            statuses: HashMap::new(),
            dirty_folders: HashMap::new(),
            scope: StatusScope::All,
            ext: None,
            sort: FileSort::NameUp,
            filters_open: false,
            closed: HashSet::new(),
            rows: Vec::new(),
            cursor: None,
            picked: HashSet::new(),
            anchor: None,
            open_path: None,
            probe: None,
            probe_turn: Turn::default(),
            probe_task: None,
            menu: None,
            menu_rows: Vec::new(),
            agents: Load::Idle,
            edits: AgentEdits::default(),
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
        };
        this.take_listing(cx);
        this.read_agents(cx);
        this
    }

    pub fn rows(&self) -> &[FileRow] {
        &self.rows
    }

    pub fn rail(&self) -> Rail {
        self.rail
    }

    pub fn search_panel(&self) -> &Entity<SearchPanel> {
        &self.search
    }

    pub fn picked(&self) -> Vec<FileRow> {
        let is_picked = |it: &&FileRow| self.picked.contains(&it.path);
        self.rows.iter().filter(is_picked).cloned().collect()
    }

    fn read_agents(&mut self, cx: &mut Context<Self>) {
        let explorer = self.host.explorer.clone();
        self.agents.start();
        ask(
            cx,
            move || explorer.agents(),
            |this, answer, cx| {
                this.agents.finish(answer);
                cx.notify();
            },
        );
    }

    fn take_listing(&mut self, cx: &mut Context<Self>) {
        let actions = self.actions.read(cx);
        let none = Vec::new();
        let statuses = actions.statuses.value().map_or(&none, |it| it.as_ref());
        self.statuses = actions.status_map();
        self.dirty_folders = dirty_ancestors(statuses.iter().map(|it| it.path.as_str()));
        if let Some(listing) = actions.listing.value() {
            self.all = Arc::new(merge_listed(&listing.files, statuses));
        }
        self.refilter(cx);
    }

    // The filter

    fn is_filtering(&self) -> bool {
        !self.query.trim().is_empty() || self.scope != StatusScope::All || self.ext.is_some()
    }

    fn root_text(&self) -> String {
        self.host.root_text()
    }

    /// Filters in the background: a pattern over many files takes a while.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        let query = parse(&self.query, Some(&self.root_text()));
        self.query_problem = query.error().map(str::to_string);
        // What is typed wins over the chips.
        let scope = match query.status {
            StatusScope::All => self.scope,
            typed => typed,
        };
        let ext = self.ext.clone().or_else(|| query.ext.clone());
        let (all, statuses) = (self.all.clone(), self.statuses.clone());
        self.filter_task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let (mut paths, partial) = filter(&all, &query, DEFAULT_FILTER_MAX_MILLIS);
                    if scope != StatusScope::All {
                        paths.retain(|it| matches_scope(statuses.get(it), scope));
                    }
                    if let Some(ext) = ext {
                        paths.retain(|it| it.to_lowercase().ends_with(&ext));
                    }
                    (paths, partial)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.turn.is_current(turn) {
                    (this.shown, this.partial) = found;
                    this.lay_out(cx);
                }
            });
        }));
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let at = self.cursor.and_then(|it| self.rows.get(it));
        let at = at.map(|it| it.path.clone());
        let filtering = self.is_filtering();
        let closed = &self.closed;
        // A filter shows what it found, in closed folders too.
        self.rows = sorted_rows(&self.shown, &self.statuses, self.sort, |folder| {
            !filtering && closed.contains(folder)
        });
        self.cursor = match at {
            Some(path) => self
                .rows
                .iter()
                .position(|it| it.path == path)
                .or(self.cursor.filter(|_| !self.rows.is_empty()))
                .map(|it| it.min(self.rows.len() - 1)),
            None => None,
        };
        let rows: HashSet<&str> = self.rows.iter().map(|it| it.path.as_str()).collect();
        self.picked.retain(|it| rows.contains(it.as_str()));
        cx.notify();
    }

    fn field_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text();
        if self.rail == Rail::Search {
            self.search
                .update(cx, |search, cx| search.set_pattern(&text, cx));
            return;
        }
        self.query = text;
        self.look_up_path(cx);
        cx.notify();
        self.filter_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILTER_DELAY).await;
            let _ = this.update(cx, |this, cx| this.refilter(cx));
        }));
    }

    fn set_query(&mut self, text: &str, cx: &mut Context<Self>) {
        self.query = text.into();
        self.field.update(cx, |field, cx| field.set_text(text, cx));
        self.probe = None;
        self.probe_turn.next();
        self.refilter(cx);
    }

    fn field_submitted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rail == Rail::Search {
            self.search.update(cx, |search, cx| search.run(cx));
            return;
        }
        if self.probe.is_some() {
            self.open_probed(cx);
            return;
        }
        let root = self.root_text();
        let intent = classify_path(&self.query, Some(&root));
        let (line, column) = intent
            .as_ref()
            .map_or((None, None), |it| (it.line, it.column));
        if let Some(path) = intent.and_then(|it| it.relative) {
            if path.is_empty() {
                self.set_query("", cx);
                return;
            }
            if self.all.contains(&path) {
                self.set_query("", cx);
                self.open(path, OpenHow::Look, line, column, cx);
                return;
            }
            let folder = path.trim_matches('/').to_string();
            if self
                .all
                .iter()
                .any(|it| it != &folder && is_at_or_under(it, &folder))
            {
                self.set_query("", cx);
                self.reveal_folder(&folder, cx);
                return;
            }
        }
        // Enter may come before the delayed filter did.
        let query = parse(&self.query, Some(&root));
        let (found, partial) = filter(&self.all, &query, DEFAULT_FILTER_MAX_MILLIS);
        if let (true, Some(row)) = (self.rows.len() > 1, self.cursor) {
            self.act_on(row, window, cx);
        } else if let ([path], false) = (found.as_slice(), partial) {
            self.open(path.clone(), OpenHow::Look, line, column, cx);
        } else if self.rows.len() == 1 {
            self.act_on(0, window, cx);
        }
    }

    /// Asks the host about a path outside this root.
    fn look_up_path(&mut self, cx: &mut Context<Self>) {
        let turn = self.probe_turn.next();
        let root = self.root_text();
        let intent = classify_path(&self.query, Some(&root)).filter(|it| it.relative.is_none());
        let Some(intent) = intent else {
            self.probe = None;
            self.probe_task = None;
            return;
        };
        let (host, raw) = (self.host.clone(), intent.raw.clone());
        let mut target = Load::Idle;
        target.start();
        self.probe = Some(Probe {
            intent,
            target,
            problem: None,
            open_when_known: false,
        });
        self.probe_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PROBE_DELAY).await;
            let answer = cx
                .background_spawn(async move { host.files.resolve_path_target(&raw, Some(&root)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.probe_turn.is_current(turn) {
                    if let Some(probe) = &mut this.probe {
                        probe.target.finish(answer);
                        if std::mem::take(&mut probe.open_when_known) {
                            this.open_probed(cx);
                        }
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn open_probed(&mut self, cx: &mut Context<Self>) {
        let Some(probe) = &mut self.probe else {
            return;
        };
        let Load::Ready(target) = &probe.target else {
            probe.open_when_known = probe.target.is_loading();
            return;
        };
        if !target.exists {
            probe.problem = Some("Path not found".into());
            cx.notify();
            return;
        }
        let (target, intent) = (target.clone(), probe.intent.clone());
        let is_file = target.target_kind == "file";
        if let Some(root) = target.git_root {
            let inside = target.relative_to_git_root.filter(|it| !it.is_empty());
            let is_here = !self.host.folder && self.host.root == std::path::Path::new(&root);
            self.set_query("", cx);
            match (is_here, inside) {
                (true, Some(path)) if is_file => {
                    self.open(path, OpenHow::Look, intent.line, intent.column, cx);
                }
                (true, Some(path)) => self.reveal_folder(&path, cx),
                (true, None) => {}
                (false, inside) => {
                    let go = match inside.filter(|_| is_file) {
                        Some(path) => Destination::File {
                            repo: root.into(),
                            path,
                            line: intent.line,
                        },
                        None => Destination::Repository(root.into()),
                    };
                    cx.emit(TreeEvent::Surface(SurfaceEvent::Go(go)));
                }
            }
            return;
        }
        let Some(folder) = target.folder_path else {
            probe.problem = Some("This path cannot be opened as a folder.".into());
            cx.notify();
            return;
        };
        self.set_query("", cx);
        cx.emit(TreeEvent::Browse {
            folder,
            file: target.file_name.filter(|_| is_file),
            line: intent.line,
            column: intent.column,
        });
    }

    fn browse_nearest(&mut self, folder: String, cx: &mut Context<Self>) {
        self.set_query("", cx);
        cx.emit(TreeEvent::Browse {
            folder,
            file: None,
            line: None,
            column: None,
        });
    }

    // Names or contents

    pub fn set_rail(&mut self, rail: Rail, window: &mut Window, cx: &mut Context<Self>) {
        if rail == self.rail || (rail == Rail::Search && self.host.folder) {
            return;
        }
        self.rail = rail;
        let text = match rail {
            Rail::Files => self.query.clone(),
            Rail::Search => self.search.read(cx).pattern().to_string(),
        };
        self.field.update(cx, |field, cx| {
            field.set_placeholder(rail.field_label(), cx);
            field.set_text(&text, cx);
        });
        self.focus_field(window, cx);
        cx.notify();
    }

    pub fn focus_field(&self, window: &mut Window, cx: &mut App) {
        let focus = self.field.focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn clear_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.rail {
            Rail::Files => self.set_query("", cx),
            Rail::Search => {
                self.field.update(cx, |field, cx| field.set_text("", cx));
                self.search
                    .update(cx, |search, cx| search.set_pattern("", cx));
            }
        }
        self.focus_field(window, cx);
        cx.notify();
    }

    fn field_key(&mut self, key: &FieldKey, window: &mut Window, cx: &mut Context<Self>) {
        match key {
            FieldKey::ToTree if self.rail == Rail::Files => {
                if self.cursor.is_none() && !self.rows.is_empty() {
                    self.cursor = Some(0);
                }
                let focus = self.focus.clone();
                window.focus(&focus, cx);
                cx.notify();
            }
            FieldKey::ToTree => {}
            FieldKey::Escape => {
                let text = self.field.read(cx).text();
                match self.rail.escape(&text) {
                    FieldEscape::Clear => self.clear_field(window, cx),
                    FieldEscape::LeaveContents => self.set_rail(Rail::Files, window, cx),
                    FieldEscape::None => {}
                }
            }
        }
    }

    // Rows

    fn open(
        &mut self,
        path: String,
        how: OpenHow,
        line: Option<usize>,
        column: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(TreeEvent::Open {
            path,
            how,
            line,
            column,
        });
    }

    /// Opens the folders over a file and puts the cursor on it.
    pub fn show_open_file(&mut self, path: Option<&str>, cx: &mut Context<Self>) {
        if self.open_path.as_deref() == path {
            return;
        }
        self.open_path = path.map(str::to_string);
        if let Some(path) = path {
            self.reveal(path, cx);
        }
        cx.notify();
    }

    fn reveal(&mut self, path: &str, cx: &mut Context<Self>) {
        for folder in ancestors_of(path) {
            self.closed.remove(folder);
        }
        self.lay_out(cx);
        if let Some(at) = self.rows.iter().position(|it| it.path == path) {
            self.go_to(at, cx);
        }
    }

    pub fn reveal_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        self.closed.remove(folder);
        // The filter was cleared just now and its answer is not in yet.
        self.shown = self.all.to_vec();
        self.reveal(folder, cx);
    }

    fn go_to(&mut self, row: usize, cx: &mut Context<Self>) {
        self.cursor = Some(row);
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn toggle(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.closed.remove(folder) {
            self.closed.insert(folder.into());
        }
        self.lay_out(cx);
    }

    fn all_closed(&self) -> bool {
        let mut folders = self.rows.iter().filter(|it| it.is_dir).peekable();
        folders.peek().is_some() && folders.all(|it| self.closed.contains(&it.path))
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.all_closed() {
            self.closed.clear();
        } else {
            let folders = self.rows.iter().filter(|it| it.is_dir);
            self.closed = folders.map(|it| it.path.clone()).collect();
        }
        self.lay_out(cx);
    }

    fn act_on(&mut self, at: usize, _: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(at).cloned() else {
            return;
        };
        if row.is_dir {
            self.toggle(&row.path, cx);
        } else {
            self.open(row.path, OpenHow::Look, None, None, cx);
        }
    }

    fn clear_picked(&mut self, cx: &mut Context<Self>) {
        self.picked.clear();
        self.anchor = None;
        cx.notify();
    }

    fn pick_to(&mut self, at: usize, cx: &mut Context<Self>) {
        if self.anchor.is_none() {
            let from = self.cursor.and_then(|it| self.rows.get(it));
            self.anchor = from.map(|it| it.path.clone());
        }
        let range = range_of(&self.rows, self.anchor.as_deref(), at);
        self.picked = range.into_iter().collect();
        self.go_to(at, cx);
    }

    fn clicked(
        &mut self,
        at: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(at).cloned() else {
            return;
        };
        let keys = event.modifiers();
        let focus = self.focus.clone();
        window.focus(&focus, cx);
        if keys.shift {
            self.pick_to(at, cx);
        } else if keys.secondary(cx) || keys.control {
            if !self.picked.remove(&row.path) {
                self.picked.insert(row.path.clone());
            }
            self.anchor = Some(row.path);
            self.go_to(at, cx);
        } else {
            self.clear_picked(cx);
            self.anchor = Some(row.path.clone());
            self.go_to(at, cx);
            if event.click_count() > 1 && !row.is_dir {
                self.open(row.path, OpenHow::Keep, None, None, cx);
            } else if event.click_count() == 1 || row.is_dir {
                self.act_on(at, window, cx);
            }
        }
    }

    fn tree_key(&mut self, key: &TreeKey, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        let at = self.cursor.unwrap_or(0).min(last);
        let step = |by: isize| match self.cursor {
            Some(_) => at.saturating_add_signed(by).min(last),
            None => 0,
        };
        let row = self.rows.get(at).cloned();
        match key {
            _ if self.rows.is_empty() && *key != TreeKey::Escape => {}
            TreeKey::Up => self.go_to(step(-1), cx),
            TreeKey::Down => self.go_to(step(1), cx),
            TreeKey::PageUp => self.go_to(step(-(PAGE as isize)), cx),
            TreeKey::PageDown => self.go_to(step(PAGE as isize), cx),
            TreeKey::Home => self.go_to(0, cx),
            TreeKey::End => self.go_to(last, cx),
            TreeKey::Open => self.act_on(at, window, cx),
            TreeKey::PickUp => self.pick_to(step(-1), cx),
            TreeKey::PickDown => self.pick_to(step(1), cx),
            TreeKey::Right => {
                let Some(row) = row.filter(|it| it.is_dir) else {
                    return;
                };
                if self.closed.contains(&row.path) && !self.is_filtering() {
                    self.toggle(&row.path, cx);
                } else if self
                    .rows
                    .get(at + 1)
                    .is_some_and(|it| it.depth == row.depth + 1)
                {
                    self.go_to(at + 1, cx);
                }
            }
            TreeKey::Left => {
                let Some(row) = row else { return };
                if row.is_dir && !self.closed.contains(&row.path) && !self.is_filtering() {
                    self.toggle(&row.path, cx);
                } else if let Some(parent) = parent_row(&self.rows, at) {
                    self.go_to(parent, cx);
                }
            }
            TreeKey::Menu => {
                let place = self.scroll.0.borrow().base_handle.bounds();
                let theme = Theme::of(window, cx);
                let down = theme.row_height() * (at as f32 + 1.);
                let top = self.scroll.0.borrow().base_handle.offset().y;
                let at_point = gpui::point(place.left() + px(24.), place.top() + top + down);
                self.open_row_menu(at, at_point, window, cx);
            }
            TreeKey::Escape => {
                if !self.picked.is_empty() {
                    self.clear_picked(cx);
                } else if !self.query.is_empty() {
                    self.set_query("", cx);
                }
            }
        }
    }

    /// Follows a file that was moved by hand.
    pub fn moved(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let closed = std::mem::take(&mut self.closed);
        self.closed = closed.iter().map(|it| remap(it, from, to)).collect();
        if let Some(open) = &self.open_path {
            self.open_path = Some(remap(open, from, to));
        }
        cx.notify();
    }

    // Menus

    fn show_menu(
        &mut self,
        label: String,
        entries: Vec<MenuEntry<MenuChoice>>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = cx.new(|cx| Menu::open(label, entries, at, window, cx));
        cx.subscribe_in(&menu, window, |this, menu, event, window, cx| match event {
            MenuEvent::Chose(choice) => this.chose(choice.clone(), window, cx),
            MenuEvent::Closed => {
                // A choice may have opened the next menu already.
                if this.menu.as_ref() == Some(menu) {
                    this.menu = None;
                }
                cx.notify();
            }
        })
        .detach();
        self.menu = Some(menu);
        cx.notify();
    }

    fn open_row_menu(
        &mut self,
        at: usize,
        place: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(at).cloned() else {
            return;
        };
        self.go_to(at, cx);
        let picked = self.picked();
        if picked.len() > 1 && self.picked.contains(&row.path) {
            let entries = self.picked_entries(&picked);
            self.menu_rows = picked;
            let label = format!("{} selected", self.menu_rows.len());
            self.show_menu(label, entries, place, window, cx);
            return;
        }
        let entries = self.row_entries(&row);
        let label = format!("File actions for {}", row.path);
        self.menu_rows = vec![row];
        self.show_menu(label, entries, place, window, cx);
    }

    fn send_entry(&self, label: String) -> MenuEntry<MenuChoice> {
        match &self.agents {
            Load::Ready(agents) if !agents.is_empty() => {
                MenuEntry::new(label, MenuChoice::Send).icon(Icon::Send)
            }
            Load::Failed { message, .. } => {
                MenuEntry::unavailable(label, format!("the agents could not be read: {message}"))
            }
            Load::Ready(_) => MenuEntry::unavailable(label, "no agent is running here"),
            _ => MenuEntry::unavailable(label, "the agents are still being read"),
        }
    }

    fn tray_entry(&self, label: String) -> MenuEntry<MenuChoice> {
        match self.host.files.tray_unavailable() {
            Some(why) => MenuEntry::unavailable(label, why),
            None => MenuEntry::new(label, MenuChoice::Tray).icon(Icon::ListPlus),
        }
    }

    fn picked_entries(&self, picked: &[FileRow]) -> Vec<MenuEntry<MenuChoice>> {
        let files = picked.iter().filter(|it| !it.is_dir).count();
        let mut out = vec![self.send_entry(format!("Send {} items to agent", picked.len()))];
        if files > 0 {
            let some = if files == 1 {
                "1 file".to_string()
            } else {
                format!("{files} files")
            };
            out.push(self.tray_entry(format!("Add {some} to context tray")));
        }
        out.push(
            MenuEntry::new("Copy relative paths", MenuChoice::Copy)
                .icon(Icon::Copy)
                .apart(),
        );
        out.push(MenuEntry::new("Clear selection", MenuChoice::ClearPicked).icon(Icon::X));
        out
    }

    fn row_entries(&self, row: &FileRow) -> Vec<MenuEntry<MenuChoice>> {
        use MenuChoice as C;
        let entry =
            |label: &str, choice: C, shape| MenuEntry::new(label.to_string(), choice).icon(shape);
        let in_repository = !self.host.folder;
        let mut out = Vec::new();
        if row.is_dir {
            if in_repository {
                out.push(entry("New file in folder…", C::NewFile, Icon::FilePlus));
                out.push(entry(
                    "New folder in folder…",
                    C::NewFolder,
                    Icon::FolderPlus,
                ));
                out.push(entry("Rename or move folder…", C::Move, Icon::PencilLine).apart());
                out.push(entry("Delete folder…", C::Delete, Icon::Trash2).danger());
            }
        } else {
            match text_format(&row.path) {
                Some(TextFormat::Svg) => {
                    let preview = C::Open(OpenHow::As(PreviewMode::Preview));
                    let split = C::Open(OpenHow::As(PreviewMode::Split));
                    let source = C::Open(OpenHow::As(PreviewMode::Source));
                    out.push(entry("Open as Preview", preview, Icon::Eye));
                    out.push(entry("Open Code & Preview", split, Icon::Columns));
                    out.push(entry("Open SVG Code", source, Icon::FileCode));
                }
                _ => out.push(entry(
                    "Open in Code",
                    C::Open(OpenHow::Keep),
                    Icon::FileCode,
                )),
            }
            out.push(entry(
                "Open to the side",
                C::Open(OpenHow::Side),
                Icon::Columns,
            ));
            let status = self.statuses.get(&row.path);
            if in_repository {
                if classify(status) != ChangeKind::Clean {
                    let changes = C::Open(OpenHow::Changes);
                    out.push(entry("Open changes", changes, Icon::FileDiff));
                }
                out.push(entry(
                    "Open in editor",
                    C::Edit,
                    Icon::SquareArrowOutUpRight,
                ));
                if status.is_some_and(|it| it.is_staged) {
                    out.push(entry("Unstage changes", C::Unstage, Icon::Undo2));
                }
                if status.is_some_and(has_unstaged_changes) {
                    out.push(entry("Stage file", C::Stage, Icon::Check));
                    out.push(entry("Discard changes…", C::Discard, Icon::Undo2).danger());
                }
                out.push(entry("View in diff tab", C::DiffTab, Icon::Layers).apart());
                out.push(entry("View Git blame", C::Blame, Icon::GitCommit));
                out.push(entry("Rename or move…", C::Move, Icon::PencilLine).apart());
                out.push(entry("Delete file…", C::Delete, Icon::Trash2).danger());
            }
        }
        let what = if row.is_dir { "folder" } else { "file" };
        out.push(self.send_entry(format!("Send {what} to agent")).apart());
        if !row.is_dir {
            out.push(self.tray_entry("Add to context tray".into()));
        }
        out.push(entry("Copy relative path", C::Copy, Icon::Copy).apart());
        out.push(entry("Copy full path", C::CopyFull, Icon::Copy));
        if in_repository {
            out.push(entry(
                "Open with default app",
                C::OpenOutside,
                Icon::ExternalLink,
            ));
        }
        out.push(entry("Reveal in file manager", C::Reveal, Icon::FolderOpen));
        out
    }

    fn open_sort_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = FileSort::ALL
            .map(|it| MenuEntry::new(it.label(), MenuChoice::Sort(it)).checked(it == self.sort));
        let at = window.mouse_position();
        self.show_menu("Sort".into(), entries.into(), at, window, cx);
    }

    fn chose(&mut self, choice: MenuChoice, window: &mut Window, cx: &mut Context<Self>) {
        if let MenuChoice::Sort(sort) = choice {
            self.sort = sort;
            self.lay_out(cx);
            return;
        }
        let rows = self.menu_rows.clone();
        let Some(row) = rows.first().cloned() else {
            return;
        };
        let path = row.path.clone();
        let paths = || rows.iter().map(|it| it.path.as_str()).collect::<Vec<_>>();
        let copy = |text: String, cx: &mut Context<Self>| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        };
        match choice {
            MenuChoice::Open(how) => self.open(path, how, None, None, cx),
            MenuChoice::Blame => cx.emit(TreeEvent::Blame(path)),
            MenuChoice::DiffTab => {
                let staged = self.statuses.get(&path);
                let staged = staged.is_some_and(|it| it.is_staged && !has_unstaged_changes(it));
                let go = Destination::Diff {
                    repo: self.host.root.clone(),
                    commit: None,
                    path: Some(path),
                    staged,
                };
                cx.emit(TreeEvent::Surface(SurfaceEvent::Go(go)));
            }
            MenuChoice::Reveal => {
                let full = self.host.full_path(&path);
                cx.emit(TreeEvent::Surface(SurfaceEvent::Reveal(full)));
            }
            MenuChoice::Copy => copy(paths().join("\n"), cx),
            MenuChoice::CopyFull => {
                let full = self.host.full_path(&path);
                copy(full.to_string_lossy().into_owned(), cx);
            }
            MenuChoice::ClearPicked => self.clear_picked(cx),
            MenuChoice::Send => self.choose_agent(window, cx),
            MenuChoice::SendTo(agent) => {
                let rows = rows.iter().map(|it| (it.path.clone(), it.is_dir)).collect();
                self.actions
                    .update(cx, |it, cx| it.send_to_agent(agent, rows, cx));
            }
            MenuChoice::Tray => {
                let files = rows.iter().filter(|it| !it.is_dir);
                let files = files.map(|it| it.path.clone()).collect();
                self.actions.update(cx, |it, cx| it.add_to_tray(files, cx));
            }
            MenuChoice::Sort(_) => {}
            other => self.actions.update(cx, |it, cx| match other {
                MenuChoice::Stage => it.change_index(true, Some(vec![path]), cx),
                MenuChoice::Unstage => it.change_index(false, Some(vec![path]), cx),
                MenuChoice::Discard => it.ask_discard(false, Some(path), window, cx),
                MenuChoice::Move => it.ask_move(&path, row.is_dir, window, cx),
                MenuChoice::Delete => it.ask_delete(&path, row.is_dir, window, cx),
                MenuChoice::NewFile => it.new_file(&path, window, cx),
                MenuChoice::NewFolder => it.new_folder(&path, window, cx),
                MenuChoice::Edit => it.open_outside(path, true, cx),
                _ => it.open_outside(path, false, cx),
            }),
        }
    }

    /// One agent is sent to at once; of several the person picks.
    fn choose_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.agents.value().cloned().unwrap_or_default();
        if let [only] = agents.as_slice() {
            let id = only.id.clone();
            self.chose(MenuChoice::SendTo(id), window, cx);
            return;
        }
        let entries = agents
            .into_iter()
            .map(|it| MenuEntry::new(it.label, MenuChoice::SendTo(it.id)).icon(Icon::Bot))
            .collect();
        let at = window.mouse_position();
        self.show_menu("Send to agent".into(), entries, at, window, cx);
    }

    // Drawing

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<gpui::Div>> {
        let theme = Theme::of(window, cx);
        let focused = self.focus.is_focused(window);
        range
            .filter(|&at| at < self.rows.len())
            .map(|at| self.draw_row(at, focused, &theme, cx))
            .collect()
    }

    fn draw_row(
        &self,
        at: usize,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let row = &self.rows[at];
        let path = row.path.clone();
        let is_open = self.open_path.as_ref() == Some(&path);
        let is_picked = self.picked.contains(&path);
        let selected = if self.picked.is_empty() {
            is_open
        } else {
            is_picked
        };
        let is_cursor = self.cursor == Some(at);
        let is_closed = self.closed.contains(&path) && !self.is_filtering();
        let status = self.statuses.get(&path).filter(|_| !row.is_dir);
        let kind = classify(status);
        let dirty = self
            .dirty_folders
            .get(&path)
            .copied()
            .filter(|_| row.is_dir);
        let ink = match kind {
            ChangeKind::Conflict => theme.danger,
            ChangeKind::Staged | ChangeKind::Partial => theme.ok,
            ChangeKind::Untracked => theme.info,
            ChangeKind::Unstaged => theme.warn,
            ChangeKind::Clean => theme.text,
        };
        let name: String = row
            .name()
            .chars()
            .map(|it| if it.is_control() { '\u{fffd}' } else { it })
            .collect();
        let mut words = name.clone();
        if kind != ChangeKind::Clean {
            words = format!("{words}, {}", kind.label());
        }
        let hover = theme.hover;
        let level = px(8.) + px(12.) * row.depth as f32;
        let style = HighlightStyle {
            background_color: Some(theme.warn.opacity(0.3)),
            ..Default::default()
        };
        let marks = name_marks(&name, &self.query)
            .into_iter()
            .map(|it| (it, style));
        let shape = match (row.is_dir, is_closed) {
            (true, true) => Icon::Folder,
            (true, false) => Icon::FolderOpen,
            _ => super::file_icon(&path),
        };
        let menu_path = path.clone();
        div()
            .id(row_id("tree", &path))
            .debug_selector({
                let path = path.clone();
                move || format!("tree-{path}")
            })
            .role(Role::TreeItem)
            .aria_label(words)
            .aria_level(row.depth + 1)
            .aria_selected(selected)
            .when(row.is_dir, |this| this.aria_expanded(!is_closed))
            .when(is_cursor && focused, |this| this.aria_active_descendant())
            .h(theme.row_height())
            .w_full()
            .flex()
            .items_center()
            .gap(px(5.))
            .pl(level)
            .pr(px(4.))
            .border_1()
            .border_color(if is_cursor && focused {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.selection))
            .when(!selected, |this| this.hover(move |it| it.bg(hover)))
            .on_click(cx.listener(move |this, event, window, cx| {
                this.clicked(at, event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let focus = this.focus.clone();
                    window.focus(&focus, cx);
                    this.open_row_menu(at, event.position, window, cx);
                }),
            )
            .child(div().w(px(12.)).flex_none().children(row.is_dir.then(|| {
                let shape = if is_closed {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                };
                icon(shape, px(12.), theme.muted)
            })))
            .child(icon(
                shape,
                px(13.),
                if row.is_dir { theme.muted } else { ink },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(ink)
                    .child(StyledText::new(name).with_highlights(marks.collect::<Vec<_>>())),
            )
            .children(dirty.map(|count| chip(count.to_string(), Tone::Warn, theme)))
            .children(self.edits.get(&path).map(|edit| {
                div()
                    .id("agent")
                    .debug_selector(|| "agent-edit-marker".into())
                    .tooltip(tip(edit.title()))
                    .child(chip("Agent", Tone::Info, theme))
            }))
            .children(status.filter(|_| kind != ChangeKind::Clean).map(|status| {
                let understated = understated_title(status);
                let has_counts = status.additions + status.deletions > 0 || understated.is_some();
                let about = if understated.is_some() { "~" } else { "" };
                div()
                    .id("churn")
                    .flex()
                    .flex_none()
                    .gap(px(4.))
                    .text_size(TEXT_MICRO)
                    .when_some(understated, |this, title| this.tooltip(tip(title)))
                    .child(div().text_color(ink).child(kind.badge()))
                    .when(has_counts, |this| {
                        this.child(
                            div()
                                .text_color(theme.ok)
                                .child(format!("{about}+{}", status.additions)),
                        )
                        .child(
                            div()
                                .text_color(theme.danger)
                                .child(format!("-{}", status.deletions)),
                        )
                    })
            }))
            .child(
                // The row's own keys open this menu, so it is no Tab stop.
                div()
                    .id("more")
                    .debug_selector(move || format!("tree-more-{menu_path}"))
                    .role(Role::Button)
                    .aria_label(format!("Actions for {path}"))
                    .flex_none()
                    .rounded(px(4.))
                    .hover(move |it| it.bg(hover))
                    .child(icon(Icon::MoreVertical, px(12.), theme.muted))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_row_menu(at, event.position(), window, cx);
                    })),
            )
    }

    fn draw_title(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (discardable, untracked) = self.actions.read(cx).counts(cx);
        let (shown, all) = (self.shown.len(), self.all.len());
        let count = match (self.partial, self.is_filtering()) {
            (true, _) => format!("≥{shown}/{all}"),
            (false, true) => format!("{shown}/{all}"),
            (false, false) => shown.to_string(),
        };
        let title = if self.partial {
            format!("At least {shown} of {all} files match — the filter stopped at its time budget, so this is a partial count")
        } else {
            format!("{shown} of {all} files shown")
        };
        let in_repository = !self.host.folder;
        let fold = if self.all_closed() {
            "Expand all folders"
        } else {
            "Collapse all folders"
        };
        let act =
            |id: &'static str, shape, label: &'static str| icon_button(id, shape, label, theme);
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .pt(px(6.))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Explorer"),
            )
            .child(
                div()
                    .id("files-count")
                    .debug_selector(|| "files-count".into())
                    .tooltip(tip(title))
                    .child(caption(count, theme)),
            )
            .children((!self.picked.is_empty()).then(|| {
                div()
                    .id("files-picked")
                    .debug_selector(|| "files-picked".into())
                    .role(Role::Status)
                    .child(chip(
                        format!("{} selected", self.picked.len()),
                        Tone::Info,
                        theme,
                    ))
            }))
            .children((self.edits.dropped() > 0).then(|| {
                let title = format!(
                    "Agents edited more than {} files here. The {} oldest markers were left out.",
                    crate::model::agents::MAX_EDITED_FILES,
                    self.edits.dropped()
                );
                div()
                    .id("agent-edits-dropped")
                    .debug_selector(|| "agent-edits-dropped".into())
                    .tooltip(tip(title))
                    .child(caption("Agent markers partial", theme))
            }))
            .child(div().flex_1())
            .when(in_repository, |this| {
                this.child(
                    act("files-new", Icon::FilePlus, "New file in repository root").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.actions
                                .update(cx, |it, cx| it.new_file("", window, cx));
                        }),
                    ),
                )
                .child(
                    act(
                        "files-new-folder",
                        Icon::FolderPlus,
                        "New folder in repository root",
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.actions
                            .update(cx, |it, cx| it.new_folder("", window, cx));
                    })),
                )
            })
            .when(in_repository && discardable > 0, |this| {
                this.child(
                    act(
                        "files-discard",
                        Icon::Undo2,
                        "Discard all working-tree changes",
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.actions
                            .update(cx, |it, cx| it.ask_discard(false, None, window, cx));
                    })),
                )
            })
            .when(in_repository && untracked > 0, |this| {
                this.child(
                    act("files-delete-new", Icon::Trash2, "Delete new files").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.actions
                                .update(cx, |it, cx| it.ask_discard(true, None, window, cx));
                        }),
                    ),
                )
            })
            .child(
                act("files-fold", Icon::FoldVertical, fold)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
            )
            .child(
                act(
                    "files-filters",
                    Icon::SlidersHorizontal,
                    "Sort and file-type filters",
                )
                .aria_expanded(self.filters_shown())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.filters_open = !this.filters_shown();
                    cx.notify();
                })),
            )
            .child(
                act("files-refresh", Icon::RefreshCw, "Read the files again").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.actions.update(cx, |it, cx| it.refresh(cx));
                        this.read_agents(cx);
                    }),
                ),
            )
    }

    /// A filter that is on is never hidden.
    fn filters_shown(&self) -> bool {
        self.filters_open || self.ext.is_some() || self.sort != FileSort::NameUp
    }

    fn draw_banner(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.host.folder {
            return None;
        }
        let truncated = self
            .actions
            .read(cx)
            .listing
            .value()
            .is_some_and(|it| it.truncated);
        let (back, shape) = if self.has_repository {
            ("Back to repository", Icon::ArrowLeft)
        } else {
            ("Close folder", Icon::X)
        };
        let root = self.root_text();
        let banner = div()
            .id("browse-banner")
            .debug_selector(|| "browse-banner".into())
            .flex()
            .flex_col()
            .gap(px(4.))
            .mx(px(8.))
            .p(px(8.))
            .rounded(px(8.))
            .bg(theme.tint(theme.info))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(Icon::FolderOpen, px(13.), theme.info))
                    .child(
                        div()
                            .id("browse-name")
                            .min_w_0()
                            .truncate()
                            .tooltip(tip(root.clone()))
                            .child(name_of(&root).to_string()),
                    )
                    .child(chip("Folder", Tone::Info, theme))
                    .children(truncated.then(|| {
                        div()
                            .id("browse-partial")
                            .debug_selector(|| "browse-partial".into())
                            .tooltip(tip("Folder listing hit its file or depth limit; showing partial results"))
                            .child(chip("Partial", Tone::Warn, theme))
                    }))
                    .child(div().flex_1())
                    .child(
                        button("browse-back", back, Tone::Neutral, theme)
                            .child(icon(shape, px(11.), theme.muted))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(TreeEvent::Back))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(caption(
                        if self.folder_writable {
                            "Editing allowed until Waylode quits"
                        } else {
                            "Read-only"
                        },
                        theme,
                    ))
                    .when(!self.folder_writable, |this| {
                        this.child(
                            button("browse-allow", "Allow editing…", Tone::Neutral, theme)
                                .tooltip(tip("Let the editor save files in this folder until Waylode quits. You are asked first."))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(TreeEvent::AllowEdits))),
                        )
                    }),
            )
            .children(
                self.folder_problem
                    .clone()
                    .map(|it| notice("browse-problem", it, Tone::Danger, theme)),
            );
        Some(banner.into_any_element())
    }

    fn draw_field(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let has_text = !self.field.read(cx).is_empty();
        let in_contents = self.rail == Rail::Search;
        let clear = if in_contents {
            "Clear search"
        } else {
            "Clear filter"
        };
        let toggle = if self.host.folder {
            "Content search is unavailable when browsing a plain folder"
        } else {
            self.rail.toggle_title()
        };
        div()
            .key_context("FilesField")
            .on_action(cx.listener(Self::field_key))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .py(px(6.))
            .child(div().flex_1().min_w_0().child(self.field.clone()))
            .when(has_text, |this| {
                this.child(
                    icon_button("files-clear", Icon::X, clear, theme)
                        .on_click(cx.listener(|this, _, window, cx| this.clear_field(window, cx))),
                )
            })
            .child(if self.host.folder {
                disabled_button("files-contents", "Contents", toggle, theme)
            } else {
                icon_button("files-contents", Icon::TextSearch, toggle, theme)
                    .aria_toggled(if in_contents {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .when(in_contents, |this| this.bg(theme.selection))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_rail(this.rail.toggled(), window, cx);
                    }))
            })
    }

    fn draw_probe(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let probe = self.probe.as_ref()?;
        let target = probe.target.value();
        let body = match (&probe.target, target) {
            (Load::Failed { message, .. }, _) => {
                notice("path-failed", message.clone(), Tone::Danger, theme).into_any_element()
            }
            (_, Some(target)) if !target.exists => {
                let nearest = target.folder_path.clone().map(|folder| {
                    let label = format!("Open nearest folder {}", name_of(&folder));
                    button("path-nearest", label, Tone::Neutral, theme).on_click(
                        cx.listener(move |this, _, _, cx| this.browse_nearest(folder.clone(), cx)),
                    )
                });
                notice("path-missing", "Path not found", Tone::Warn, theme)
                    .child(caption(target.canonical_path.clone(), theme))
                    .children(nearest)
                    .into_any_element()
            }
            (_, target) => {
                let root = target.and_then(|it| it.git_root.as_deref());
                let folder = target.and_then(|it| it.folder_path.as_deref());
                let label = match (root, folder) {
                    (Some(root), _) => format!("Open repository {}", name_of(root)),
                    (None, Some(folder)) => format!("Open folder {}", name_of(folder)),
                    _ => format!("Open path {}…", probe.intent.name),
                };
                let is_file = target.is_some_and(|it| it.target_kind == "file");
                let inside = target.filter(|_| is_file).and_then(|it| {
                    it.relative_to_git_root
                        .as_deref()
                        .or(it.file_name.as_deref())
                });
                let detail = match (inside, folder) {
                    (Some(file), _) => format!("and open {file}"),
                    (None, Some(folder)) => folder.to_string(),
                    _ => probe.intent.folder.clone(),
                };
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(2.))
                    .child(
                        button("path-open", label, Tone::Neutral, theme)
                            .on_click(cx.listener(|this, _, _, cx| this.open_probed(cx))),
                    )
                    .child(caption(detail, theme))
                    .into_any_element()
            }
        };
        let problem = probe.problem.clone();
        Some(
            div()
                .px(px(8.))
                .pb(px(6.))
                .child(body)
                .children(problem.map(|it| notice("path-problem", it, Tone::Danger, theme)))
                .into_any_element(),
        )
    }

    fn draw_filters(&self, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let statuses: Vec<FileStatus> = self.statuses.values().cloned().collect();
        let sum = summarize(&statuses);
        let scopes = [
            (
                StatusScope::Modified,
                ChangeKind::Unstaged,
                "Modified",
                sum.unstaged,
            ),
            (
                StatusScope::Staged,
                ChangeKind::Staged,
                "Staged",
                sum.staged,
            ),
            (
                StatusScope::Untracked,
                ChangeKind::Untracked,
                "Untracked",
                sum.untracked,
            ),
            (
                StatusScope::Conflict,
                ChangeKind::Conflict,
                "Conflicted",
                sum.conflicted,
            ),
        ];
        let typing = self.field.focus_handle(cx).contains_focused(window, cx);
        let hint = if self.probe.is_some() {
            None
        } else if let Some(why) = &self.query_problem {
            Some(notice("files-query-problem", why.clone(), Tone::Danger, theme).into_any_element())
        } else if self.partial {
            let text =
                "Filter stopped at its time budget — showing partial results. Narrow the pattern.";
            Some(notice("files-partial", text, Tone::Warn, theme).into_any_element())
        } else {
            typing.then(|| caption(QUERY_SYNTAX, theme).into_any_element())
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .px(px(8.))
            .pb(px(6.))
            .children(hint)
            .when(scopes.iter().any(|it| it.3 > 0), |this| {
                let all = self.scope == StatusScope::All;
                this.child(
                    div()
                        .id("files-scopes")
                        .role(Role::Group)
                        .aria_label("Filter by working-tree status")
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .child(
                            toggle_chip("scope-all", "All", all, theme).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.scope = StatusScope::All;
                                    this.refilter(cx);
                                    cx.notify();
                                },
                            )),
                        )
                        .children(scopes.into_iter().filter(|it| it.3 > 0).map(
                            |(scope, kind, label, count)| {
                                let on = self.scope == scope;
                                let id = row_id("scope", label.to_lowercase());
                                let words = format!("{} {count} {label}", kind.badge());
                                toggle_chip(id, words, on, theme).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.scope = if on { StatusScope::All } else { scope };
                                        this.refilter(cx);
                                        cx.notify();
                                    },
                                ))
                            },
                        )),
                )
            })
            .when(self.filters_shown(), |this| {
                this.child(
                    div()
                        .id("files-filter-row")
                        .debug_selector(|| "files-filter-row".into())
                        .role(Role::Group)
                        .aria_label("Filter by file type")
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            button(
                                "files-sort",
                                format!("Sort: {}", self.sort.label()),
                                Tone::Neutral,
                                theme,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.open_sort_menu(window, cx);
                                },
                            )),
                        )
                        .children(extensions(&self.all, 2, 8).into_iter().map(|(ext, _)| {
                            let dotted = format!(".{ext}");
                            let on = self.ext.as_ref() == Some(&dotted);
                            toggle_chip(row_id("ext", &ext), ext.clone(), on, theme).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.ext = (!on).then(|| dotted.clone());
                                    this.refilter(cx);
                                    cx.notify();
                                }),
                            )
                        })),
                )
            })
    }

    fn draw_tree(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let actions = self.actions.read(cx);
        let error = actions.listing.error().map(str::to_string);
        let has_list = actions.listing.value().is_some();
        let waiting = actions.listing.is_loading();
        let retry = || {
            button("files-retry", "Try again", Tone::Neutral, theme).on_click(cx.listener(
                |this, _, _, cx| {
                    this.actions.update(cx, |it, cx| it.refresh(cx));
                },
            ))
        };
        let status_error = actions.statuses.error().map(|why| {
            let text = format!("Couldn't read which files changed: {why}");
            notice("files-status-failed", text, Tone::Warn, theme)
        });
        let body = if !has_list {
            match error {
                Some(why) => failure(
                    "files-failed",
                    "Couldn't list the files",
                    why,
                    retry(),
                    theme,
                )
                .into_any_element(),
                None if waiting => {
                    loading("files-loading", "Reading the files…", theme, cx).into_any_element()
                }
                None => div().into_any_element(),
            }
        } else if self.rows.is_empty() {
            let (title, detail) = if self.probe.is_some() {
                (
                    "External path",
                    "Press Enter or click the path action above to open this folder or file.",
                )
            } else if self.is_filtering() {
                (
                    "No matching files",
                    "Try clearing or relaxing your search/status filter.",
                )
            } else if self.host.folder {
                ("Folder is empty", "No files detected in this folder.")
            } else {
                (
                    "Workspace is empty",
                    "No files detected in this repository.",
                )
            };
            empty("files-empty", title, detail, theme).into_any_element()
        } else {
            uniform_list("files-rows", self.rows.len(), cx.processor(Self::draw_rows))
                .track_scroll(&self.scroll)
                .flex_1()
                .into_any_element()
        };
        let stale = actions.listing.error().filter(|_| has_list).map(|why| {
            let text = "Couldn't refresh the file list. Showing the last successful listing.";
            notice("files-stale", text, Tone::Warn, theme)
                .child(retry())
                .child(caption(why.to_string(), theme))
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(stale)
            .children(status_error)
            .child(
                div()
                    .id("files-tree")
                    .debug_selector(|| "files-tree".into())
                    .key_context("FilesTree")
                    .track_focus(&self.focus)
                    .role(Role::Tree)
                    .aria_label("Workspace files")
                    .on_action(cx.listener(Self::tree_key))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(body),
            )
            .into_any_element()
    }
}

/// Where the typed words are in a name, for a plain filter.
fn name_marks(name: &str, query: &str) -> Vec<Range<usize>> {
    let needle = query.trim().to_lowercase();
    let lower = name.to_lowercase();
    if needle.is_empty() || lower.len() != name.len() {
        return Vec::new();
    }
    let found = lower.match_indices(&needle);
    found.map(|(at, it)| at..at + it.len()).collect()
}

impl Render for TreePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let in_files = self.rail == Rail::Files;
        div()
            .id("files-panel")
            .role(Role::Complementary)
            .aria_label("Explorer")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(theme.surface)
            .child(self.draw_title(&theme, cx))
            .children(self.draw_banner(&theme, cx))
            .child(self.draw_field(&theme, cx))
            .when(in_files, |this| {
                this.children(self.draw_probe(&theme, cx))
                    .child(self.draw_filters(window, &theme, cx))
                    .child(self.draw_tree(&theme, cx))
            })
            .when(!in_files, |this| this.child(self.search.clone()))
            .children(self.menu.clone())
    }
}
