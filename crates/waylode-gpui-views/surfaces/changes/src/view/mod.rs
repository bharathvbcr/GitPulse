// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The changes of a repository: a diff, the files it is of, and what can be
//! done with its lines. Ported from `DiffViewer.svelte`.

mod actions;
mod comments;
pub mod history;
pub mod images;
mod lfs;
mod pane;
#[cfg(test)]
mod pane_tests;
mod panels;
pub mod parts;
pub mod patch;
mod rail;
mod reading;
pub mod review;
#[cfg(test)]
mod tests;
mod toolbar;
pub mod turns;

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    actions, div, prelude::*, px, App, Bounds, Context, Entity, EventEmitter, FocusHandle,
    Focusable, ListAlignment, ListState, MouseButton, MouseMoveEvent, Pixels,
    UniformListScrollHandle, Window,
};
use waylode_gpui_views::diff::word_diff::WordDiffs;
use waylode_gpui_views::explorer::text::LineColours;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::surface;
use waylode_gpui_views::kit::{
    Dialog, Load, Menu, Prefs, SurfaceEvent, TextField, TextFieldEvent, Theme, ToastKind,
};

use crate::backend::{AgentOutlet, ChangeFiles, ChangesBackend};
use crate::model::blast::Blast;
use crate::model::context::{Asked, HunkKey};
use crate::model::document::Document;
use crate::model::drafts::Drafts;
use crate::model::file_rail::FileRail;
use crate::model::history_rail::{RailState, RailTab};
use crate::model::line_search::{SearchOptions, SearchResult};
use crate::model::rail_rows::{RailMode, RailRows};
use crate::model::review_batches::SendProgress;
use crate::model::review_comments::{NewComment, ReviewComments};
use crate::model::selection::Selection;
use crate::model::symbols::Rung;
use crate::model::viewed_files::ViewedFiles;
use crate::model::Question;
use crate::reads::SymbolCounts;
use crate::wire::{AiReadiness, CodeintelEdge, CodeintelResponse, FileStatus};
use history::{History, HistoryEvent};
use images::{ImageDiff, ReadAgain};
use review::AiReviewPanel;
use turns::Turns;

const KEY_CONTEXT: &str = "Changes";
/// Letters act only when nothing takes them as text or as an answer.
const LETTERS: &str = "Changes && !TextField && !KitDialog && !KitMenu";
const ROWS: &str = "ChangesRows";
const FIND: &str = "ChangesFind > TextField";

actions!(
    changes,
    [
        Find,
        FindNext,
        FindPrevious,
        CloseFind,
        ToggleHistory,
        ToggleTurns,
        NextChange,
        PreviousChange,
        NextFile,
        PreviousFile,
        NextUnviewed,
        PreviousUnviewed,
        OpenInEditor,
        StageLines,
        UnstageLines,
        StageFile,
        UnstageFile,
        StageHunk,
        UnstageHunk,
        DiscardFile,
        GoToDefinition,
        RowDown,
        RowUp,
        PageDown,
        PageUp,
        FirstRow,
        LastRow,
        ExtendDown,
        ExtendUp,
        ToggleLine,
        CommentOnLine,
        CopyLines,
        Escape,
        NextMatch,
        PreviousMatch
    ]
);

/// The keys of this crate's views. Call it after `kit::bind_keys`.
pub fn bind_keys(cx: &mut App) {
    use waylode_gpui_views::kit::bind;
    bind(
        cx,
        KEY_CONTEXT,
        vec![
            ("secondary-f", Box::new(Find)),
            ("f3", Box::new(FindNext)),
            ("shift-f3", Box::new(FindPrevious)),
            ("alt-h", Box::new(ToggleHistory)),
            ("alt-t", Box::new(ToggleTurns)),
            ("alt-pagedown", Box::new(NextChange)),
            ("alt-pageup", Box::new(PreviousChange)),
            ("alt-down", Box::new(NextFile)),
            ("alt-up", Box::new(PreviousFile)),
            ("f12", Box::new(GoToDefinition)),
        ],
    );
    bind(
        cx,
        LETTERS,
        vec![
            ("o", Box::new(OpenInEditor)),
            ("s", Box::new(StageLines)),
            ("u", Box::new(UnstageLines)),
            ("shift-s", Box::new(StageFile)),
            ("shift-u", Box::new(UnstageFile)),
            ("a", Box::new(StageHunk)),
            ("shift-a", Box::new(UnstageHunk)),
            ("shift-d", Box::new(DiscardFile)),
            ("] f", Box::new(NextUnviewed)),
            ("[ f", Box::new(PreviousUnviewed)),
            ("g d", Box::new(GoToDefinition)),
        ],
    );
    bind(
        cx,
        ROWS,
        vec![
            ("down", Box::new(RowDown)),
            ("up", Box::new(RowUp)),
            ("pagedown", Box::new(PageDown)),
            ("pageup", Box::new(PageUp)),
            ("home", Box::new(FirstRow)),
            ("end", Box::new(LastRow)),
            ("shift-down", Box::new(ExtendDown)),
            ("shift-up", Box::new(ExtendUp)),
            ("space", Box::new(ToggleLine)),
            ("c", Box::new(CommentOnLine)),
            ("secondary-c", Box::new(CopyLines)),
            ("enter", Box::new(NextMatch)),
            ("shift-enter", Box::new(PreviousMatch)),
            ("escape", Box::new(Escape)),
        ],
    );
    bind(
        cx,
        FIND,
        vec![
            ("shift-enter", Box::new(FindPrevious)),
            ("escape", Box::new(CloseFind)),
        ],
    );
    history::bind_keys(cx);
}

/// How a diff is drawn at first, from the settings of the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Defaults {
    pub split: bool,
    pub wrap: bool,
    pub syntax: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            split: false,
            wrap: false,
            syntax: true,
        }
    }
}

struct Search {
    open: bool,
    field: Entity<TextField>,
    options: SearchOptions,
    result: SearchResult,
    current: usize,
    turn: Turn,
}

/// What can be brought back for a while, and where.
struct Undo {
    repo: String,
    text: String,
    what: Undone,
}

#[derive(Clone)]
enum Undone {
    Lines(String),
    /// The stash that holds the discarded files.
    Stash(String),
}

struct Impact {
    answer: Load<CodeintelResponse<CodeintelEdge>>,
    rung: Rung,
    turn: Turn,
    token: Option<String>,
    menu: Option<Entity<Menu<Rung>>>,
}

struct BlastState {
    radius: Load<Blast>,
    paths: Vec<String>,
    open: bool,
    turn: Turn,
    token: Option<String>,
}

/// More of the files around the hunks.
#[derive(Default)]
struct Around {
    files: HashMap<String, Vec<String>>,
    asked: HashMap<HunkKey, Asked>,
    reading: Option<HunkKey>,
}

/// A batch that lies in a message box until the person sends it.
struct Placed {
    scope: String,
    batch: crate::model::review_batches::Batch,
}

pub struct ChangesView {
    backend: Arc<dyn ChangesBackend>,
    prefs: Arc<dyn Prefs>,
    outlet: Option<Arc<dyn AgentOutlet>>,
    repo: String,
    selection: Selection,
    /// The branch that is checked out, to know a range that ends there.
    head_branch: Option<String>,
    ignore_whitespace: bool,
    split: bool,
    wrap: bool,
    syntax: bool,

    statuses: Load<Vec<FileStatus>>,
    status_turn: Turn,
    files: Load<ChangeFiles>,
    files_turn: Turn,
    rail: FileRail,
    diff: Load<Option<Arc<Document>>>,
    diff_turn: Turn,
    request: Option<String>,
    next_id: u64,
    around: Around,
    around_turn: Turn,

    colours: HashMap<usize, LineColours>,
    colour_turn: Turn,
    colour_error: Option<String>,
    words: WordDiffs,
    symbols: Vec<(String, Option<SymbolCounts>)>,
    symbol_turn: Turn,
    impact: Impact,
    blast: BlastState,

    scroll: UniformListScrollHandle,
    wrapped: ListState,
    rows_focus: FocusHandle,
    cursor: Option<usize>,
    selected: BTreeSet<usize>,
    /// Where a range of selected lines begins.
    anchor: Option<usize>,
    dragging: bool,
    search: Search,

    rail_state: RailState,
    rail_width: f32,
    resizing: Option<(f32, f32)>,
    rail_mode: RailMode,
    rail_filter: Entity<TextField>,
    rail_collapsed: HashSet<String>,
    rail_rows: RailRows,
    rail_cursor: Option<usize>,
    rail_scroll: UniformListScrollHandle,
    rail_focus: FocusHandle,
    viewed: ViewedFiles,
    collapse_viewed: bool,
    history: Entity<History>,
    turns: Option<Entity<Turns>>,
    pick_turn: Turn,

    comments: ReviewComments,
    drafts: Drafts,
    composer: Option<NewComment>,
    note: Entity<TextField>,
    drawer: bool,
    progress: HashMap<String, SendProgress>,
    placed: Vec<Placed>,
    sending: bool,

    readiness: Load<AiReadiness>,
    review: Option<Entity<AiReviewPanel>>,
    images: Entity<ImageDiff>,
    image_turn: Turn,
    svg_as_code: bool,
    lfs: lfs::Lfs,

    /// A change to the repository is under way; a second press waits for it.
    acting: bool,
    undo: Option<Undo>,
    undo_turn: Turn,
    copied: Turn,
    shows_copied: bool,
    dialog: Option<Entity<Dialog>>,
    focus: FocusHandle,
    row_height: f32,
    /// Where the map was last drawn.
    map_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl EventEmitter<SurfaceEvent> for ChangesView {}

impl ChangesView {
    pub fn new(
        backend: Arc<dyn ChangesBackend>,
        prefs: Arc<dyn Prefs>,
        repo: impl Into<String>,
        selection: Selection,
        defaults: Defaults,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repo = repo.into();
        let find = cx.new(|cx| {
            TextField::new("diff-find", "Find in this diff", cx).placeholder("Find in this diff…")
        });
        cx.subscribe_in(&find, window, |this, _, event, _, cx| match event {
            TextFieldEvent::Changed => this.run_search(cx),
            TextFieldEvent::Submitted => this.step_match(1, cx),
            _ => {}
        })
        .detach();
        let rail_filter = cx.new(|cx| {
            TextField::new("rail-filter", "Filter files in this diff", cx)
                .placeholder("Filter files…")
        });
        cx.subscribe_in(&rail_filter, window, |this, _, event, _, cx| {
            if *event == TextFieldEvent::Changed {
                this.lay_out_rail(cx);
            }
        })
        .detach();
        let note = cx.new(|cx| {
            TextField::new("comment-note", "Review comment", cx)
                .placeholder("Write review feedback for the agent…")
                .multiline(3, 8)
        });
        cx.subscribe_in(&note, window, |this, _, event, window, cx| match event {
            TextFieldEvent::Changed => this.keep_draft(cx),
            TextFieldEvent::Submitted => this.submit_comment(window, cx),
            _ => {}
        })
        .detach();
        let history = cx.new(|cx| History::new(backend.clone(), repo.clone(), window, cx));
        cx.subscribe_in(&history, window, Self::on_history).detach();
        parts::keep_focus(window, cx);
        let images = cx.new(|cx| ImageDiff::new(window, cx));
        cx.subscribe_in(&images, window, |this, _, _: &ReadAgain, _, cx| {
            this.read_images(cx)
        })
        .detach();
        let mut this = Self {
            comments: ReviewComments::open(prefs.clone()),
            drafts: Drafts::open(prefs.clone()),
            viewed: ViewedFiles::open(prefs.clone()),
            backend,
            prefs,
            outlet: None,
            repo,
            selection,
            head_branch: None,
            ignore_whitespace: false,
            split: defaults.split,
            wrap: defaults.wrap,
            syntax: defaults.syntax,
            statuses: Load::Idle,
            status_turn: Turn::default(),
            files: Load::Idle,
            files_turn: Turn::default(),
            rail: FileRail::default(),
            diff: Load::Idle,
            diff_turn: Turn::default(),
            request: None,
            next_id: 0,
            around: Around::default(),
            around_turn: Turn::default(),
            colours: HashMap::new(),
            colour_turn: Turn::default(),
            colour_error: None,
            words: WordDiffs::default(),
            symbols: Vec::new(),
            symbol_turn: Turn::default(),
            impact: Impact {
                answer: Load::Idle,
                rung: Rung::All,
                turn: Turn::default(),
                token: None,
                menu: None,
            },
            blast: BlastState {
                radius: Load::Idle,
                paths: Vec::new(),
                open: false,
                turn: Turn::default(),
                token: None,
            },
            scroll: UniformListScrollHandle::new(),
            wrapped: ListState::new(0, ListAlignment::Top, px(400.)),
            rows_focus: cx.focus_handle().tab_stop(true),
            cursor: None,
            selected: BTreeSet::new(),
            anchor: None,
            dragging: false,
            search: Search {
                open: false,
                field: find,
                options: SearchOptions::default(),
                result: SearchResult::default(),
                current: 0,
                turn: Turn::default(),
            },
            rail_state: RailState {
                open: true,
                tab: RailTab::Files,
            },
            rail_width: rail::WIDTH,
            resizing: None,
            rail_mode: RailMode::List,
            rail_filter,
            rail_collapsed: HashSet::new(),
            rail_rows: RailRows::default(),
            rail_cursor: None,
            rail_scroll: UniformListScrollHandle::new(),
            rail_focus: cx.focus_handle().tab_stop(true),
            collapse_viewed: false,
            history,
            turns: None,
            pick_turn: Turn::default(),
            composer: None,
            note,
            drawer: false,
            progress: HashMap::new(),
            placed: Vec::new(),
            sending: false,
            readiness: Load::Idle,
            review: None,
            images,
            image_turn: Turn::default(),
            svg_as_code: false,
            lfs: lfs::Lfs::default(),
            acting: false,
            undo: None,
            undo_turn: Turn::default(),
            copied: Turn::default(),
            shows_copied: false,
            dialog: None,
            focus: cx.focus_handle(),
            row_height: 20.,
            map_bounds: Rc::default(),
        };
        this.read_statuses(cx);
        this.read_selection(cx);
        this
    }

    /// Gives the view a way to an agent, and with it the send buttons.
    pub fn set_outlet(&mut self, outlet: Arc<dyn AgentOutlet>, cx: &mut Context<Self>) {
        self.outlet = Some(outlet);
        cx.notify();
    }

    pub fn set_head_branch(&mut self, branch: Option<String>, cx: &mut Context<Self>) {
        if self.head_branch != branch {
            self.head_branch = branch;
            self.read_symbols(cx);
        }
    }

    /// The filters of the history view, which its rail follows.
    pub fn set_history_filters(
        &mut self,
        query: Option<String>,
        revision: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.history
            .update(cx, |history, cx| history.set_filters(query, revision, cx));
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn repository(&self) -> &str {
        &self.repo
    }

    /// Shows another repository, or worktree, with this selection in it.
    pub fn set_repository(
        &mut self,
        repo: impl Into<String>,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        let repo = repo.into();
        if self.repo == repo {
            return self.set_selection(selection, cx);
        }
        self.repo = repo.clone();
        self.statuses = Load::Idle;
        self.files = Load::Idle;
        self.rail = FileRail::default();
        self.head_branch = None;
        self.review = None;
        self.readiness = Load::Idle;
        self.history
            .update(cx, |history, cx| history.set_repository(repo.clone(), cx));
        if let Some(turns) = &self.turns {
            turns.update(cx, |turns, cx| turns.set_repository(repo, cx));
        }
        if self.rail_state.tab == RailTab::History {
            self.history.update(cx, |history, cx| history.refresh(cx));
        }
        self.selection = selection;
        self.forget_place(cx);
        self.read_statuses(cx);
        self.read_selection(cx);
    }

    pub fn set_selection(&mut self, selection: Selection, cx: &mut Context<Self>) {
        // A commit that was being looked up is no longer the one wanted.
        self.pick_turn.next();
        if self.selection == selection {
            return;
        }
        let same_change = self.selection.with_path(None) == selection.with_path(None)
            && self.files.value().is_some();
        self.selection = selection;
        self.forget_place(cx);
        if same_change {
            self.diff = Load::Idle;
            self.lay_out_rail(cx);
            self.read_diff(cx);
            self.read_impact(cx);
        } else {
            self.files = Load::Idle;
            self.read_selection(cx);
        }
    }

    /// Reads everything again, as after a change made elsewhere. What is on
    /// screen stays until the answers come.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.read_statuses(cx);
        self.read_files(cx);
        self.read_diff(cx);
        self.read_impact(cx);
        let history = self.history.clone();
        history.update(cx, |history, cx| {
            if history.is_loaded() {
                history.refresh(cx);
            }
        });
        if let Some(turns) = &self.turns {
            turns.update(cx, |turns, cx| turns.refresh(cx));
        }
    }

    /// Comments and viewed marks follow a worktree that moved.
    pub fn worktree_moved(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let warning = self.comments.follow(from, to);
        self.warn(warning, cx);
        cx.notify();
    }

    /// What belongs to the selection that was left.
    fn forget_place(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.anchor = None;
        self.dragging = false;
        self.cursor = None;
        self.scroll = UniformListScrollHandle::new();
        self.around = Around::default();
        self.around_turn.next();
        self.close_composer_now(cx);
        self.lfs.forget();
        self.symbols.clear();
    }

    fn document(&self) -> Option<&Arc<Document>> {
        self.diff.value()?.as_ref()
    }

    fn fresh_id(&mut self, cx: &Context<Self>) -> String {
        self.next_id += 1;
        format!("changes-{}-{}", cx.entity_id(), self.next_id)
    }

    fn is_working_tree_file(&self) -> bool {
        let Selection::File { path, .. } = &self.selection else {
            return false;
        };
        let statuses = self.statuses.value();
        statuses.is_some_and(|statuses| statuses.iter().any(|status| status.path == *path))
    }

    /// The model is asked about all uncommitted work, so only from there.
    fn reviews_working_tree(&self) -> bool {
        matches!(self.selection, Selection::File { .. })
            && self
                .statuses
                .value()
                .is_some_and(|statuses| !statuses.is_empty())
    }

    /// What the comparison or commit on screen is called.
    fn change_label(&self) -> String {
        use crate::model::history_rail::{commit_label, compare_label};
        match &self.selection {
            Selection::Nothing | Selection::File { .. } => "Uncommitted changes".into(),
            Selection::Stash { name, .. } => format!("Stash: {name}"),
            Selection::Range { from, to, .. } => format!("Range {from}...{to}"),
            Selection::Compare { base, target, .. } => compare_label(base, target),
            Selection::Commit { oid, .. } => match self.files.value() {
                Some(files) => commit_label(&files.summary).to_string(),
                None => waylode_gpui_views::kit::format::short_hash(oid).to_string(),
            },
        }
    }

    fn emit_toast(&self, kind: ToastKind, text: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::toast(kind, text));
    }

    fn warn(&self, warning: Option<String>, cx: &mut Context<Self>) {
        if let Some(warning) = warning {
            self.emit_toast(ToastKind::Warning, warning, cx);
        }
    }

    fn changed(&self, repo: &str, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::RepositoryChanged(PathBuf::from(repo)));
    }

    fn ask(
        &mut self,
        question: Question,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let close = |this: &mut Self| this.dialog = None;
        self.dialog = Some(parts::ask(question, window, cx, close, then));
        cx.notify();
    }

    fn on_history(
        &mut self,
        _: &Entity<History>,
        event: &HistoryEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            HistoryEvent::Open(oid) => self.pick_commit(oid.clone(), cx),
            HistoryEvent::Compare { base, target } => {
                self.rail_state.tab = RailTab::Files;
                let selection = Selection::Compare {
                    base: base.clone(),
                    target: target.clone(),
                    path: None,
                };
                self.set_selection(selection, cx);
            }
            HistoryEvent::ExitCompare => self.exit_compare(cx),
            HistoryEvent::WorkingTree => {
                self.rail_state = RailState {
                    open: true,
                    tab: RailTab::Files,
                };
                self.show_working_tree(cx);
            }
            HistoryEvent::ClearFilters => {}
        }
        cx.notify();
    }

    /// The first changed file of the working tree, or nothing when it is clean.
    fn show_working_tree(&mut self, cx: &mut Context<Self>) {
        let statuses = self.statuses.value().map_or(&[][..], Vec::as_slice);
        let rail = crate::model::file_rail::worktree_rail(statuses);
        let selection = match rail.entries.first() {
            Some(first) => Selection::File {
                path: first.path.clone(),
                staged: first.is_staged,
            },
            None => Selection::Nothing,
        };
        self.set_selection(selection, cx);
    }

    fn exit_compare(&mut self, cx: &mut Context<Self>) {
        if let Selection::Compare { target, .. } = &self.selection {
            self.pick_commit(target.clone(), cx);
        }
    }

    fn toggle_tab(&mut self, tab: RailTab, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.rail_state.toggle(tab);
        self.show_tab(state, window, cx);
    }

    fn show_tab(&mut self, state: RailState, window: &mut Window, cx: &mut Context<Self>) {
        self.rail_state = state;
        match state.tab {
            RailTab::History => {
                self.history.update(cx, |history, cx| {
                    if !history.is_loaded() {
                        history.refresh(cx);
                    }
                });
                window.focus(&self.history.focus_handle(cx), cx);
            }
            RailTab::Turns => {
                let turns = self.turns.get_or_insert_with(|| {
                    let (backend, prefs) = (self.backend.clone(), self.prefs.clone());
                    let repo = self.repo.clone();
                    let turns = cx.new(|cx| Turns::new(backend, prefs, repo, window, cx));
                    cx.subscribe_in(&turns, window, |this, _, event: &SurfaceEvent, _, cx| {
                        cx.emit(event.clone());
                        if matches!(event, SurfaceEvent::RepositoryChanged(_)) {
                            this.read_statuses(cx);
                            this.read_diff(cx);
                        }
                    })
                    .detach();
                    turns
                });
                let turns = turns.clone();
                window.focus(&turns.focus_handle(cx), cx);
            }
            RailTab::Files => {}
        }
        cx.notify();
    }
}

impl Focusable for ChangesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ChangesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        self.row_height = f32::from(theme.row_height()) - 2.;
        surface("changes", "Changes", &theme)
            .key_context("Changes")
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    (this.resizing, this.dragging) = (None, false);
                } else if let Some((from, width)) = this.resizing {
                    this.set_rail_width(width + f32::from(event.position.x) - from, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| (this.resizing, this.dragging) = (None, false)),
            )
            .map(|root| self.with_actions(root, cx))
            .child(self.render_title(&theme, cx))
            .child(self.render_toolbar(&theme, cx))
            .children(self.render_find(&theme, cx))
            .children(self.render_notices(&theme, cx))
            .children(
                self.review
                    .clone()
                    .filter(|_| self.reviews_working_tree())
                    .map(|review| {
                        div()
                            .id("review-box")
                            .flex_none()
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .child(review)
                    }),
            )
            .children(self.render_blast(&theme, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(self.rail_state.open, |this| {
                        this.child(self.render_rail(&theme, window, cx))
                            .child(self.render_handle(&theme, cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .children(self.render_place(&theme, cx))
                            .child(self.render_body(&theme, window, cx)),
                    ),
            )
            .children(self.render_composer(&theme, cx))
            .children(self.render_drawer(&theme, cx))
            .children(self.render_selected(&theme, cx))
            .children(self.render_undo(&theme, cx))
            .children(self.impact.menu.clone())
            .children(self.dialog.clone())
    }
}
