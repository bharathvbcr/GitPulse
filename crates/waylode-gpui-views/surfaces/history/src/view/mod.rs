// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The History view: the commit graph, HEAD's moves and Suspects over the
//! details of one commit.

mod actions;
mod canvas;
mod details;
mod graph;
mod moves;
mod rebase;
mod review;
mod suspects;
mod tooltip;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    actions, div, prelude::*, px, AnyElement, App, Context, Empty, Entity, EventEmitter,
    FocusHandle, Focusable, MouseButton, Role, SharedString, Window,
};
use serde::{Deserialize, Serialize};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{
    button, chip, icon_button, notice, segment, segments, surface, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    self, icon, Destination, Dialog, Icon, Menu, Prefs, SurfaceEvent, TextField, TextFieldEvent,
    Theme, ToastKind,
};

use crate::backend::HistoryBackend;
use crate::model::filter::{self, Flag, Pickaxe};
use crate::model::layout::WidthMode;
use crate::model::lists::{HistoryList, Pinned};
use crate::model::pull::PullRequestRead;
use crate::model::review::{AiChoice, AiReadiness};
use crate::model::scope::{CollapseRuns, RefCap};
use crate::model::selection::CommitSelection;
use crate::model::words::TimeStyle;
use crate::model::{failure, pane};
use crate::wire::{
    BranchInfo, CoarsenMode, GraphOrder, Guarded, LaneLayout, PolicyStatus, PolicyVerdict,
    RefScope, TagInfo,
};

use actions::{Act, Target};
use details::Details;
use graph::Graph;
use moves::Moves;
use rebase::RebaseDialog;
use suspects::Suspects;

actions!(
    waylode_history,
    [
        /// The next commit.
        NextCommit,
        /// The commit before.
        PreviousCommit,
        /// The newest commit.
        FirstCommit,
        /// The oldest loaded commit.
        LastCommit,
        /// A screen of commits down.
        PageDown,
        /// A screen of commits up.
        PageUp,
        /// Selects down to the next commit.
        ExtendDown,
        /// Selects up to the commit before.
        ExtendUp,
        /// Opens the actions of the current commit.
        OpenMenu,
        /// Unfolds the current row when it stands for several commits.
        Expand,
        /// Goes to the filter, or to the symptom on Suspects.
        FindCommits,
        /// Clears the card, a filter being typed or the selection.
        Dismiss,
        /// Shows branch columns further left.
        PanLeft,
        /// Shows branch columns further right.
        PanRight,
        /// A taller details pane.
        PaneGrow,
        /// A shorter details pane.
        PaneShrink
    ]
);

const LIST: &str = "CommitList";
const PANE: &str = "CommitPaneEdge";

/// Binds the keys of the surface. Call it once, after `kit::bind_keys`.
pub fn bind_keys(cx: &mut App) {
    kit::bind(
        cx,
        kit::widgets::SURFACE,
        vec![
            ("secondary-f", Box::new(FindCommits)),
            ("escape", Box::new(Dismiss)),
        ],
    );
    kit::bind(
        cx,
        LIST,
        vec![
            ("j", Box::new(NextCommit)),
            ("down", Box::new(NextCommit)),
            ("k", Box::new(PreviousCommit)),
            ("up", Box::new(PreviousCommit)),
            ("home", Box::new(FirstCommit)),
            ("end", Box::new(LastCommit)),
            ("pagedown", Box::new(PageDown)),
            ("pageup", Box::new(PageUp)),
            ("left", Box::new(PanLeft)),
            ("right", Box::new(PanRight)),
            ("shift-down", Box::new(ExtendDown)),
            ("shift-up", Box::new(ExtendUp)),
            ("shift-f10", Box::new(OpenMenu)),
            ("menu", Box::new(OpenMenu)),
            ("enter", Box::new(Expand)),
            ("space", Box::new(Expand)),
        ],
    );
    kit::bind(
        cx,
        PANE,
        vec![("up", Box::new(PaneGrow)), ("down", Box::new(PaneShrink))],
    );
    rebase::bind_keys(cx);
}

const OPTIONS_KEY: &str = "history.options";
const PANE_KEY: &str = "history.commitPaneHeight";

/// How the graph is read and drawn. Kept between runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub width: WidthMode,
    /// Author initials beside the lanes.
    pub avatars: bool,
    pub time: TimeStyle,
    pub ref_scope: RefScope,
    pub ref_cap: RefCap,
    pub collapse: CollapseRuns,
    pub order: GraphOrder,
    pub lanes: LaneLayout,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            width: WidthMode::default(),
            avatars: true,
            time: TimeStyle::default(),
            ref_scope: RefScope::default(),
            ref_cap: RefCap::default(),
            collapse: CollapseRuns::default(),
            order: GraphOrder::default(),
            lanes: LaneLayout::default(),
        }
    }
}

/// What a menu of this view gives back.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    Act(Act, Target),
    Reference(String),
    Options(Options),
}

/// The edge between the lists and the details, while it is dragged.
struct PaneEdge;

/// A branch that was just moved, which can be put back.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MovedBranch {
    name: String,
    previous: String,
    to: String,
}

type Answered =
    Box<dyn FnOnce(&mut HistoryView, Option<String>, &mut Window, &mut Context<HistoryView>)>;

pub struct HistoryView {
    backend: Arc<dyn HistoryBackend>,
    prefs: Arc<dyn Prefs>,
    focus: FocusHandle,
    /// The list of commits: one Tab stop, moved in with the arrow keys.
    rows_focus: FocusHandle,
    repo: Option<PathBuf>,
    /// Rises with every repository shown, so late answers are dropped.
    epoch: u64,
    options: Options,
    coarsen: CoarsenMode,
    list: HistoryList,
    filter: Entity<TextField>,
    filter_turn: Turn,
    /// The filter that is applied; the field may be ahead of it.
    query: String,
    branch: Option<String>,
    pickaxe: Entity<TextField>,
    pickaxe_mode: Pickaxe,
    graph: Graph,
    current: Option<String>,
    pinned: Option<Pinned>,
    chosen: CommitSelection,
    details: Details,
    moves: Moves,
    suspects: Suspects,
    tags: Vec<TagInfo>,
    branches: Vec<BranchInfo>,
    readiness: AiReadiness,
    ai: AiChoice,
    pulls: Option<PullRequestRead>,
    pane: f32,
    moved: Option<MovedBranch>,
    /// What is changing the repository now.
    busy: Option<&'static str>,
    menu: Option<Entity<Menu<Pick>>>,
    dialog: Option<Entity<Dialog>>,
    rebase: Option<Entity<RebaseDialog>>,
}

impl EventEmitter<SurfaceEvent> for HistoryView {}

impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl HistoryView {
    pub fn new(
        backend: Arc<dyn HistoryBackend>,
        prefs: Arc<dyn Prefs>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            TextField::new("history-filter", "Filter commits", cx).placeholder(
                "Filter commits (author:alice, grep:auth, -S:token, -G:regex, path:src/, feat:)…",
            )
        });
        cx.subscribe_in(&filter, window, |this, field, event, window, cx| {
            let typed = field.read(cx).text();
            match event {
                TextFieldEvent::Changed => this.type_filter(typed, window, cx),
                TextFieldEvent::Submitted => this.apply_filter(typed, window, cx),
                TextFieldEvent::Blurred => {}
            }
        })
        .detach();
        let pickaxe = cx.new(|cx| {
            TextField::new("history-pickaxe", "Pickaxe diff search query", cx)
                .placeholder("Diff text (-S)…")
        });
        cx.subscribe_in(&pickaxe, window, |this, field, event, window, cx| {
            let typed = field.read(cx).text();
            let emptied = typed.is_empty() && !filter::pickaxe(&this.query).1.is_empty();
            if matches!(event, TextFieldEvent::Submitted | TextFieldEvent::Blurred) || emptied {
                this.apply_pickaxe(&typed, window, cx);
            }
        })
        .detach();
        let pane = prefs.get(PANE_KEY).unwrap_or(pane::DEFAULT);
        let options = prefs.get(OPTIONS_KEY).unwrap_or_default();
        Self {
            focus: cx.focus_handle(),
            rows_focus: cx.focus_handle().tab_stop(true),
            suspects: Suspects::new(window, cx),
            backend,
            prefs,
            repo: None,
            epoch: 0,
            options,
            coarsen: CoarsenMode::default(),
            list: HistoryList::default(),
            filter,
            filter_turn: Turn::default(),
            query: String::new(),
            branch: None,
            pickaxe,
            pickaxe_mode: Pickaxe::default(),
            graph: Graph::default(),
            current: None,
            pinned: None,
            chosen: CommitSelection::default(),
            details: Details::default(),
            moves: Moves::default(),
            tags: Vec::new(),
            branches: Vec::new(),
            readiness: AiReadiness::default(),
            ai: AiChoice::default(),
            pulls: None,
            pane: pane::clamp(pane),
            moved: None,
            busy: None,
            menu: None,
            dialog: None,
            rebase: None,
        }
    }

    /// Shows a repository, or none. Everything of the last one goes.
    pub fn set_repository(
        &mut self,
        repo: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repo == repo {
            return;
        }
        self.epoch += 1;
        self.repo = repo;
        self.graph = Graph::default();
        self.details = Details::default();
        self.moves = Moves::default();
        self.suspects.clear(cx);
        self.current = None;
        self.pinned = None;
        self.chosen = CommitSelection::default();
        self.coarsen = CoarsenMode::default();
        self.query.clear();
        self.branch = None;
        self.filter_turn.next();
        self.filter.update(cx, |field, cx| field.set_text("", cx));
        self.pickaxe.update(cx, |field, cx| field.set_text("", cx));
        self.tags.clear();
        self.branches.clear();
        self.pulls = None;
        self.moved = None;
        self.busy = None;
        self.menu = None;
        self.dialog = None;
        self.rebase = None;
        self.reload(window, cx);
    }

    /// Reads everything shown again, for a change made elsewhere.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.repo.is_none() {
            return;
        }
        if let Some(rebase) = &self.rebase {
            rebase.update(cx, |rebase, cx| rebase.repository_changed(cx));
        }
        self.load_graph(window, cx);
        self.read_labels(window, cx);
        if self.list == HistoryList::Moves {
            self.load_moves(window, cx);
        }
        self.read_details(window, cx);
    }

    /// Branches and tags: what the chips, menus and the rebase dialog name.
    fn read_labels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read(
            window,
            cx,
            |backend, repo| backend.list_tags(repo),
            |this, tags, _, cx| {
                // Without tags the chips say less, and nothing that is wrong.
                if let Ok(tags) = tags {
                    this.tags = tags.tags;
                    this.label_rows(cx);
                }
            },
        );
        self.read(
            window,
            cx,
            |backend, repo| backend.list_branches(repo),
            |this, branches, window, cx| {
                if let Ok(branches) = branches {
                    this.branches = branches;
                    this.follow_branch(window, cx);
                    cx.notify();
                }
            },
        );
    }

    pub fn list(&self) -> HistoryList {
        self.list
    }

    pub fn show_list(&mut self, list: HistoryList, window: &mut Window, cx: &mut Context<Self>) {
        if self.list == list {
            return;
        }
        self.list = list;
        self.graph.card = None;
        if list == HistoryList::Moves {
            self.load_moves(window, cx);
        }
        cx.notify();
    }

    /// Shows only the history of one branch, tag or commit.
    pub fn filter_branch(
        &mut self,
        branch: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let branch = branch.filter(|name| !name.trim().is_empty());
        if self.branch != branch {
            self.branch = branch;
            self.new_question(window, cx);
        }
    }

    /// Replaces the filter, as "Filter by this author" does.
    pub fn set_filter(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |field, cx| field.set_text(query, cx));
        self.apply_filter(query.to_string(), window, cx);
    }

    fn type_filter(&mut self, typed: String, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.filter_turn.next();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.filter_turn.is_current(turn) {
                    this.apply_filter(typed, window, cx);
                }
            });
        })
        .detach();
    }

    fn apply_filter(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_turn.next();
        let (mode, value) = filter::pickaxe(&query);
        if !value.is_empty() {
            self.set_pickaxe_mode(mode, cx);
        }
        self.pickaxe.update(cx, |field, cx| {
            if field.text() != value {
                field.set_text(&value, cx);
            }
        });
        let same = filter::normalized(&query) == filter::normalized(&self.query);
        self.query = query;
        cx.notify();
        if !same {
            self.new_question(window, cx);
        }
    }

    fn set_pickaxe_mode(&mut self, mode: Pickaxe, cx: &mut Context<Self>) {
        self.pickaxe_mode = mode;
        self.pickaxe.update(cx, |field, cx| {
            field.set_placeholder(
                match mode {
                    Pickaxe::Text => "Diff text (-S)…",
                    Pickaxe::Regex => "Diff regex (-G)…",
                },
                cx,
            );
        });
    }

    fn apply_pickaxe(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        if filter::pickaxe(&self.query) != (self.pickaxe_mode, value.to_string()) {
            let query = filter::with_pickaxe(&self.query, self.pickaxe_mode, value);
            if query != self.query {
                self.set_filter(&query, window, cx);
            }
        }
    }

    /// The filter or the branch changed: another graph.
    fn new_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen = CommitSelection::default();
        self.graph.restart();
        self.load_graph(window, cx);
    }

    pub fn options(&self) -> Options {
        self.options
    }

    pub fn set_options(&mut self, options: Options, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.options, options);
        if old == options {
            return;
        }
        if let Err(problem) = self.prefs.set(OPTIONS_KEY, &options) {
            cx.emit(SurfaceEvent::error(failure::failure_line(
                "Couldn't save the graph options",
                &problem,
            )));
        }
        let drawn_only = Options {
            width: old.width,
            avatars: old.avatars,
            time: old.time,
            ..options
        };
        if drawn_only != old {
            self.load_graph(window, cx);
        }
        cx.notify();
    }

    /// Which model answers, and whether one can. `choice` is what the host's AI
    /// commands are given.
    pub fn set_ai(&mut self, readiness: AiReadiness, choice: AiChoice, cx: &mut Context<Self>) {
        self.readiness = readiness;
        self.ai = choice;
        cx.notify();
    }

    /// The open pull requests the host last read; `None` while it has not.
    pub fn set_pull_requests(&mut self, read: Option<PullRequestRead>, cx: &mut Context<Self>) {
        self.pulls = read;
        cx.notify();
    }

    /// Runs `work` in the background and hands over its answer, unless another
    /// repository is shown by then.
    fn read<T: Send + 'static>(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&dyn HistoryBackend, &Path) -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&mut Self, Result<T, String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let (backend, epoch) = (self.backend.clone(), self.epoch);
        cx.spawn_in(window, async move |this, cx| {
            let answer = cx
                .background_spawn(async move { work(&*backend, &repo) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.epoch == epoch {
                    then(this, answer, window, cx);
                }
            });
        })
        .detach();
    }

    /// Changes the repository. One change runs at a time; `name` says which,
    /// and `failed` starts the message when it does not work.
    fn write<T: Send + 'static>(
        &mut self,
        name: &'static str,
        failed: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&dyn HistoryBackend, &Path) -> Result<Guarded<T>, String> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if let Some(running) = self.busy {
            cx.emit(SurfaceEvent::toast(
                ToastKind::Info,
                format!("{running} is still running."),
            ));
            return;
        }
        self.busy = Some(name);
        cx.notify();
        let (backend, epoch) = (self.backend.clone(), self.epoch);
        cx.spawn_in(window, async move |this, cx| {
            let at = repo.clone();
            let answer = cx
                .background_spawn(async move { work(&*backend, &at) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let shown = this.epoch == epoch;
                if shown {
                    this.busy = None;
                }
                cx.notify();
                match answer {
                    Ok(Guarded { policy, output }) => {
                        say_policy(&policy, cx);
                        cx.emit(SurfaceEvent::RepositoryChanged(repo));
                        if shown {
                            then(this, output, window, cx);
                            this.reload(window, cx);
                        }
                    }
                    Err(problem) => {
                        // A replay that stops on a conflict has changed files.
                        cx.emit(SurfaceEvent::RepositoryChanged(repo));
                        cx.emit(SurfaceEvent::error(failure::failure_line(failed, &problem)));
                        if shown {
                            this.reload(window, cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Asks, then runs `answered` with the text when one was confirmed.
    fn ask(
        &mut self,
        spec: kit::DialogSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
        answered: Answered,
    ) {
        let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
        let mut answered = Some(answered);
        cx.subscribe_in(&dialog, window, move |this, _, answer, window, cx| {
            this.dialog = None;
            cx.notify();
            if let (kit::DialogAnswer::Confirmed(text), Some(answered)) = (answer, answered.take())
            {
                answered(this, text.clone(), window, cx);
            }
        })
        .detach();
        self.dialog = Some(dialog);
        cx.notify();
    }

    fn open_menu(
        &mut self,
        label: &str,
        rows: Vec<kit::MenuEntry<Pick>>,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = label.to_string();
        let menu = cx.new(|cx| Menu::open(label, rows, at, window, cx));
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            match event {
                kit::menu::MenuEvent::Chose(pick) => match pick.clone() {
                    Pick::Act(act, target) => this.act(act, target, window, cx),
                    Pick::Reference(name) => this.choose_reference(name, window, cx),
                    Pick::Options(options) => this.set_options(options, window, cx),
                },
                kit::menu::MenuEvent::Closed => this.menu = None,
            }
            cx.notify();
        })
        .detach();
        self.graph.card = None;
        self.menu = Some(menu);
        cx.notify();
    }

    /// The commit the details describe.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// Chooses a commit from a list that may name one outside the graph.
    pub fn inspect(&mut self, pinned: Pinned, window: &mut Window, cx: &mut Context<Self>) {
        self.current = Some(pinned.commit.clone());
        self.chosen = CommitSelection::default();
        self.pinned = Some(pinned);
        self.reveal_current();
        self.read_details(window, cx);
        cx.notify();
    }

    fn find(&mut self, _: &FindCommits, window: &mut Window, cx: &mut Context<Self>) {
        let field = match self.list {
            HistoryList::Suspects => self.suspects.symptom.clone(),
            _ => self.filter.clone(),
        };
        let focus = field.focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        let typing = |field: &Entity<TextField>, cx: &App| {
            field.focus_handle(cx).is_focused(window) && !field.read(cx).is_empty()
        };
        if self.graph.card.take().is_some() {
        } else if typing(&self.filter, cx) {
            self.set_filter("", window, cx);
        } else if typing(&self.pickaxe, cx) {
            self.pickaxe.update(cx, |field, cx| field.set_text("", cx));
            self.apply_pickaxe("", window, cx);
        } else if self.chosen.ids.len() > 1 {
            self.chosen = CommitSelection::default();
        } else {
            cx.propagate();
            return;
        }
        cx.notify();
    }

    fn resize_pane(&mut self, height: f32, room: f32, cx: &mut Context<Self>) {
        self.pane = pane::fit(pane::clamp(height), room);
        cx.notify();
    }

    fn keep_pane(&mut self, cx: &mut Context<Self>) {
        if let Err(problem) = self.prefs.set(PANE_KEY, &self.pane) {
            cx.emit(SurfaceEvent::error(failure::failure_line(
                "Couldn't save the pane height",
                &problem,
            )));
        }
    }

    fn render_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let lists =
            segments("history-lists", "Graph list", theme).children(HistoryList::ALL.map(|list| {
                let name = format!(
                    "history-list-{}",
                    list.label().to_lowercase().replace(' ', "-")
                );
                segment(name, list.label(), self.list == list, theme)
                    .tooltip(kit::widgets::tip(list.title()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_list(list, window, cx);
                    }))
            }));
        let branch = self.branch.clone().map(|name| {
            toggle_chip("history-branch", name, true, theme)
                .tooltip(kit::widgets::tip("Clear branch filter"))
                .child(icon(Icon::X, px(10.), theme.accent))
                .on_click(cx.listener(|this, _, window, cx| this.filter_branch(None, window, cx)))
        });
        toolbar(theme)
            .child(lists)
            .when(self.list != HistoryList::Suspects, |this| {
                this.child(div().flex_1().min_w(px(180.)).child(self.filter.clone()))
                    .children(branch)
            })
            .when_some(self.busy, |this, name| {
                this.child(
                    div()
                        .id("history-busy")
                        .debug_selector(|| "history-busy".into())
                        .role(Role::Status)
                        .aria_label(format!("{name}…"))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_color(theme.muted)
                        .child(kit::widgets::spinner(
                            "history-busy-ring",
                            px(12.),
                            theme,
                            cx,
                        ))
                        .child(format!("{name}…")),
                )
            })
            .when(self.list == HistoryList::Commits, |this| {
                this.child(
                    button(
                        "history-rebase",
                        "Interactive rebase…",
                        Tone::Neutral,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.open_rebase(window, cx))),
                )
                .child(
                    icon_button("history-options", Icon::Settings, "Graph options", theme)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_options(window, cx);
                        })),
                )
            })
    }

    fn render_search(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let parsed = filter::parse(&self.query);
        let flag =
            |id: &'static str, label: &'static str, flag: Flag, on: bool, title: &'static str| {
                toggle_chip(id, label, on, theme)
                    .tooltip(kit::widgets::tip(title))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let query = filter::with_flag(&this.query, flag, !on);
                        this.set_filter(&query, window, cx);
                    }))
            };
        let grep = div()
            .id("history-grep")
            .role(Role::Group)
            .aria_label("Grep match options")
            .flex()
            .gap(px(4.))
            .child(flag(
                "grep-regex",
                "Regex",
                Flag::GrepRegex,
                parsed.grep_regex,
                "Use regular expressions for grep: (--extended-regexp) and free-text searches",
            ))
            .child(flag(
                "grep-case",
                "Case",
                Flag::GrepCase,
                parsed.grep_case,
                "Match case-sensitively for grep:, author:, and free-text searches",
            ))
            .child(flag(
                "grep-invert",
                "Invert",
                Flag::InvertGrep,
                parsed.invert_grep,
                "Show commits that do NOT match grep: (--invert-grep) or free-text searches",
            ));
        let mode = |id: &'static str, label: &'static str, mode: Pickaxe, title: &'static str| {
            segment(id, label, self.pickaxe_mode == mode, theme)
                .tooltip(kit::widgets::tip(title))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_pickaxe_mode(mode, cx);
                    let typed = this.pickaxe.read(cx).text();
                    let applied = !filter::pickaxe(&this.query).1.is_empty();
                    if !typed.is_empty() || applied {
                        this.apply_pickaxe(&typed, window, cx);
                    }
                    cx.notify();
                }))
        };
        let coarsen =
            |id: &'static str, label: &'static str, mode: CoarsenMode, title: &'static str| {
                segment(id, label, self.coarsen == mode, theme)
                    .tooltip(kit::widgets::tip(title))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.coarsen != mode {
                            this.coarsen = mode;
                            this.graph.unfold_none();
                            this.load_graph(window, cx);
                        }
                    }))
            };
        toolbar(theme)
            .child(grep)
            .child(
                segments("pickaxe-modes", "Pickaxe mode", theme)
                    .child(mode(
                        "pickaxe-text",
                        "-S",
                        Pickaxe::Text,
                        "String pickaxe (git log -S): commits that add or remove occurrences of exact text",
                    ))
                    .child(mode(
                        "pickaxe-regex",
                        "-G",
                        Pickaxe::Regex,
                        "Regex pickaxe (git log -G): commits whose diff matches an extended regex",
                    )),
            )
            .child(div().w(px(200.)).child(self.pickaxe.clone()))
            .child(
                segments("coarsen-modes", "History coarsening", theme)
                    .child(coarsen(
                        "coarsen-auto",
                        "Coarsen: Auto",
                        CoarsenMode::Auto,
                        "Automatically collapse long linear runs and merged side branches on deep histories",
                    ))
                    .child(coarsen(
                        "coarsen-off",
                        "Full",
                        CoarsenMode::Off,
                        "Show every commit without collapsing supernodes",
                    )),
            )
    }

    /// The commit filter as the other lists of History feel it.
    fn render_standing(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.list != HistoryList::Moves {
            return None;
        }
        let query = filter::without_inert_modes(&self.query);
        if query.is_empty() && self.branch.is_none() {
            return None;
        }
        let mut parts = Vec::new();
        if !query.is_empty() {
            parts.push(format!("“{query}”"));
        }
        parts.extend(self.branch.clone());
        Some(
            div()
                .px(px(10.))
                .pt(px(6.))
                .child(
                    toggle_chip(
                        "history-standing",
                        format!("Commits: {}", parts.join(" · ")),
                        true,
                        theme,
                    )
                    .tooltip(kit::widgets::tip(
                        "The commit filter applied in Graph. Clear it",
                    ))
                    .child(icon(Icon::X, px(10.), theme.accent))
                    .on_click(cx.listener(|this, _, window, cx| this.clear_filters(window, cx))),
                )
                .into_any_element(),
        )
    }

    pub fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch = None;
        let asked = !filter::normalized(&self.query).is_empty();
        self.set_filter("", window, cx);
        if !asked {
            self.new_question(window, cx);
        }
    }

    fn render_moved(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let moved = self.moved.clone()?;
        let said = format!(
            "Moved branch \"{}\" to {}",
            moved.name,
            crate::model::short(&moved.to, 7)
        );
        Some(
            div()
                .px(px(10.))
                .py(px(4.))
                .child(
                    notice("branch-moved", said, Tone::Ok, theme)
                        .child(
                            button("branch-moved-undo", "Undo", Tone::Neutral, theme).on_click(
                                cx.listener(|this, _, window, cx| this.undo_move(window, cx)),
                            ),
                        )
                        .child(
                            icon_button("branch-moved-close", Icon::X, "Dismiss", theme).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.moved = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn emit_go(&self, to: Destination, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::Go(to));
    }
}

/// A rule that let a change through with a remark is heard, not swallowed.
fn say_policy(policy: &PolicyVerdict, cx: &mut Context<HistoryView>) {
    if policy.status != PolicyStatus::Warned {
        return;
    }
    let said = [&policy.reason, &policy.detail, &policy.rule]
        .into_iter()
        .find(|text| !text.trim().is_empty())
        .map_or("A policy rule warned about this change.", String::as_str);
    cx.emit(SurfaceEvent::toast(
        ToastKind::Warning,
        failure::one_line(said, failure::DETAIL_MAX),
    ));
}

/// The names worth showing on a commit that Suspects ranked.
fn suspect_chip(mark: &crate::model::suspects::Mark, theme: &Theme) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("suspect-{}", mark.rank)))
        .tooltip(kit::widgets::tip(mark.title.clone()))
        .child(chip(format!("suspect #{}", mark.rank), Tone::Danger, theme))
}

type Marks = HashMap<String, crate::model::suspects::Mark>;

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let page = surface("history", "History", &theme)
            .relative()
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::dismiss))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if std::mem::take(&mut this.details.resizing) {
                        this.keep_pane(cx);
                    }
                }),
            )
            .on_drag_move::<PaneEdge>(cx.listener(
                |this, drag: &gpui::DragMoveEvent<PaneEdge>, _, cx| {
                    this.details.resizing = true;
                    let height = drag.bounds.bottom() - drag.event.position.y;
                    this.resize_pane(height.as_f32(), drag.bounds.size.height.as_f32(), cx);
                },
            ));
        if self.repo.is_none() {
            return page.child(kit::widgets::empty(
                "history-none",
                "No repository open",
                "Open a repository to see its history.",
                &theme,
            ));
        }
        let list = match self.list {
            HistoryList::Commits => self.render_graph(&theme, window, cx).into_any_element(),
            HistoryList::Moves => self.render_moves(&theme, cx).into_any_element(),
            HistoryList::Suspects => self.render_suspects(&theme, cx).into_any_element(),
        };
        page.child(self.render_bar(&theme, cx))
            .when(self.list == HistoryList::Commits, |this| {
                this.child(self.render_search(&theme, cx))
            })
            .children(self.render_standing(&theme, cx))
            .children(self.render_moved(&theme, cx))
            .child(div().flex().flex_col().flex_1().min_h_0().child(list))
            .children(self.render_details(&theme, window, cx))
            .children(self.render_card(&theme, window))
            .children(self.menu.clone())
            .children(self.dialog.clone())
            .children(self.rebase.clone())
    }
}

/// What a dragged edge looks like: nothing, the edge itself moves.
struct NoGhost;

impl Render for NoGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}
