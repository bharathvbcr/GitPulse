// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The dashboard, ported from `WorkView.svelte`: what it reads, and the page.

use std::collections::HashSet;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{button, caption, heading, notice, surface, toolbar, Tone};
use waylode_gpui_views::kit::{
    icon, Destination, Icon, Load, SurfaceEvent, TextField, TextFieldEvent, Theme,
};

use super::cards::{
    agent_entries, owned_by, rank_issues, rank_pull_requests, rank_tasks, read_tasks,
    recent_branches, AgentEntry, Clock, OpenTasks,
};
use super::focus::{filter, here, Facet, Here};
use super::load::{read_github, read_snapshot, Collisions, Glance, DEADLINE, LATE, LEDGER_WINDOW};
use super::projection::{project, Inputs, Insight, Projection, Source};
use crate::backend::Host;
use crate::operation::OperationState;
use crate::provenance::table::{FreshnessTable, MAX_REVISIONS};
use crate::section::Section;
use crate::text::{count, failure, with_unseen_shown};
use crate::ui::{button_if, run, Page};
use crate::wire::{
    AgentsNow, BranchInfo, FileStatus, GitHubContext, GitIdentity, IssueInfo, PullRequestInfo,
    TaskCard,
};

/// Where the person wants to go inside the work view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open(pub Section);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CardId {
    PullRequests,
    Issues,
    Tasks,
    Agents,
    LocalBranches,
    RemoteBranches,
}

impl CardId {
    pub const ALL: [Self; 6] = [
        Self::PullRequests,
        Self::Issues,
        Self::Tasks,
        Self::Agents,
        Self::LocalBranches,
        Self::RemoteBranches,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::PullRequests => "pull-requests",
            Self::Issues => "issues",
            Self::Tasks => "tasks",
            Self::Agents => "agents",
            Self::LocalBranches => "local-branches",
            Self::RemoteBranches => "remote-branches",
        }
    }
}

#[derive(Clone)]
pub(super) struct TasksRead {
    pub open: OpenTasks,
    /// Only marks the person's own tasks; without it none is marked.
    pub identity: Option<GitIdentity>,
    /// No repository matched while the one this checkout belongs to is unknown.
    pub unplaced: bool,
}

/// The lists of the cards in the order they are shown.
#[derive(Default)]
pub(super) struct Ranked {
    pub pull_requests: Option<Vec<PullRequestInfo>>,
    pub issues: Option<Vec<IssueInfo>>,
    pub tasks: Vec<TaskCard>,
    pub agents: Vec<AgentEntry>,
    pub local: Vec<BranchInfo>,
    pub remote: Vec<BranchInfo>,
}

enum Block {
    Problem,
    Here,
    CollisionError,
    Shared,
    Overlap,
    Cards,
    Flight,
    Tiles,
    Filters,
    Degraded,
    Unproven,
    Reading,
    NoMatch,
    Nothing,
    Row(usize),
    More,
    Doors,
}

const ROWS: usize = 100;
/// The list that asks for the freshness of the worktrees' commits.
pub(super) const HEADS: &str = "worktrees";

pub struct DashboardView {
    pub(super) host: Host,
    focus: FocusHandle,
    page: Page,
    blocks: Vec<Block>,
    turn: Turn,
    /// How many of the two reads behind the rows still run.
    pending: usize,
    late: bool,
    pub(super) loaded_at: Option<i64>,
    local: Option<Inputs>,
    github: Option<Result<GitHubContext, String>>,
    pub(super) collisions: Collisions,
    pub(super) projection: Option<Projection>,
    pub(super) insight: Insight,
    pub(super) glance: Glance,
    pub(super) branches: Load<Vec<BranchInfo>>,
    pub(super) statuses: Load<Vec<FileStatus>>,
    pub(super) operation: OperationState,
    /// Files with choices that are kept and not written yet.
    pub(super) drafts: usize,
    pub(super) here: Here,
    pub(super) tasks: Load<TasksRead>,
    tasks_turn: Turn,
    /// The folder of the repository a linked worktree belongs to.
    family_root: Option<String>,
    pub(super) agents: Load<AgentsNow>,
    pub(super) ranked: Ranked,
    pub(super) clock: Clock,
    /// What is recorded for the commit each worktree is on.
    pub(super) freshness: FreshnessTable,
    hidden: HashSet<CardId>,
    pub(super) expanded: HashSet<CardId>,
    pub(super) work_open: bool,
    pub(super) work_toggle: FocusHandle,
    pub(super) facet: Facet,
    pub(super) query: Entity<TextField>,
    pub(super) visible: Vec<usize>,
    limit: usize,
}

impl EventEmitter<SurfaceEvent> for DashboardView {}
impl EventEmitter<Open> for DashboardView {}

impl Focusable for DashboardView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DashboardView {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            TextField::new("work-filter", "Filter work rows", cx)
                .placeholder("Filter by branch, path, task or pull request")
        });
        cx.subscribe(&query, |view, _, event, cx| {
            if matches!(event, TextFieldEvent::Changed) {
                view.narrow(cx);
            }
        })
        .detach();
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            page: Page::default(),
            blocks: Vec::new(),
            turn: Turn::default(),
            pending: 0,
            late: false,
            loaded_at: None,
            local: None,
            github: None,
            collisions: (None, None),
            projection: None,
            insight: Insight::default(),
            glance: Glance::default(),
            branches: Load::Idle,
            statuses: Load::Idle,
            operation: OperationState::default(),
            drafts: 0,
            here: Here::default(),
            tasks: Load::Idle,
            tasks_turn: Turn::default(),
            family_root: None,
            agents: Load::Idle,
            ranked: Ranked::default(),
            clock: Clock::system(),
            freshness: FreshnessTable::default(),
            hidden: HashSet::new(),
            expanded: HashSet::new(),
            work_open: false,
            work_toggle: cx.focus_handle(),
            facet: Facet::All,
            query,
            visible: Vec::new(),
            limit: ROWS,
        };
        view.keep_time(cx);
        view.reload(window, cx);
        view
    }

    /// One clock for every "3h ago" and deadline on the page.
    fn keep_time(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(60))
                .await;
            let told = this.update(cx, |view, cx| {
                view.clock = Clock::system();
                cx.notify();
            });
            if told.is_err() {
                break;
            }
        })
        .detach();
    }

    /// Cards whose page is turned off in the settings: their door leads nowhere.
    pub fn set_hidden(&mut self, cards: impl IntoIterator<Item = CardId>, cx: &mut Context<Self>) {
        self.hidden = cards.into_iter().collect();
        cx.notify();
    }

    /// The host's agent plane finished a sweep.
    pub fn set_agents(&mut self, agents: AgentsNow, cx: &mut Context<Self>) {
        self.agents.finish(Ok(agents));
        self.rank_agents();
        cx.notify();
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.clock = Clock::system();
        self.late = false;
        self.pending = 2;
        let backend = self.host.backend.clone();
        let repo = self.host.repo.clone();
        let at = repo.clone();
        run(
            &backend,
            window,
            cx,
            move |backend| read_snapshot(backend.work_snapshot(&at, Some(LEDGER_WINDOW))),
            move |view, (local, collisions), window, cx| {
                if view.turn.is_current(turn) {
                    view.collisions = collisions;
                    view.local = Some(local);
                    view.answered();
                    view.find_family(window, cx);
                    view.read_freshness(window, cx);
                }
            },
        );
        let at = repo.clone();
        run(
            &backend,
            window,
            cx,
            move |backend| backend.github_context(&at),
            move |view, answer, _, _| {
                if view.turn.is_current(turn) {
                    view.glance.note(&answer, view.clock.now);
                    view.rank_github();
                    view.github = Some(answer);
                    view.answered();
                }
            },
        );
        let limit = cx.background_executor().timer(DEADLINE);
        cx.spawn(async move |this, cx| {
            limit.await;
            let _ = this.update(cx, |view, cx| {
                if view.turn.is_current(turn) && view.pending > 0 {
                    // An answer that still comes is shown: it is this refresh's.
                    view.late = true;
                    cx.notify();
                }
            });
        })
        .detach();
        self.read_here(turn, window, cx);
        self.read_tasks(window, cx);
        cx.notify();
    }

    /// The folder that is open: its branch, its files and what is parked in it.
    fn read_here(&mut self, turn: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.branches.start();
        self.statuses.start();
        self.agents.start();
        self.drafts = self.host.drafts.summaries(&self.host.repo).len();
        let (backend, repo) = (self.host.backend.clone(), self.host.repo.clone());
        let at = repo.clone();
        run(
            &backend,
            window,
            cx,
            move |backend| {
                (
                    backend.list_branches(&at),
                    backend.status(&at),
                    backend.repo_operation(&at),
                )
            },
            move |view, (branches, statuses, operation), _, _| {
                if !view.turn.is_current(turn) {
                    return;
                }
                view.branches.finish(branches);
                view.statuses.finish(statuses);
                view.operation = OperationState::read(operation);
                let all = view.branches.value().map_or(&[][..], Vec::as_slice);
                let side = |remote| recent_branches(all, remote).into_iter().cloned().collect();
                (view.ranked.local, view.ranked.remote) = (side(false), side(true));
                view.look_around();
            },
        );
        run(
            &backend,
            window,
            cx,
            move |backend| backend.agents_now(&repo),
            move |view, agents, _, _| {
                if view.turn.is_current(turn) {
                    view.agents.finish(agents);
                    view.rank_agents();
                }
            },
        );
    }

    fn look_around(&mut self) {
        let branches = self.branches.value().map_or(&[][..], Vec::as_slice);
        let listed = branches
            .iter()
            .find(|branch| branch.is_current && !branch.is_remote);
        let listed = listed.map(|branch| branch.name.clone());
        let current = self
            .this_worktree()
            .map(|wt| wt.branch.clone())
            .unwrap_or(listed);
        let statuses = self.statuses.value().map_or(&[][..], Vec::as_slice);
        self.here = here(current.as_deref(), branches, statuses);
    }

    pub(super) fn this_worktree(&self) -> Option<&crate::wire::WorktreeInfo> {
        let all = &self.local.as_ref()?.worktrees;
        all.iter()
            .find(|wt| wt.path == self.host.repo)
            .map(|wt| wt.as_ref())
    }

    pub(super) fn is_bare(&self) -> bool {
        self.this_worktree().is_some_and(|wt| wt.is_bare)
    }

    /// One of the two reads behind the rows came back.
    fn answered(&mut self) {
        self.pending = self.pending.saturating_sub(1);
        if self.pending == 0 {
            self.late = false;
        }
        self.look_around();
        let Some(mut input) = self.local.clone() else {
            return;
        };
        match &self.github {
            Some(answer) => read_github(answer, &mut input),
            None => input.sources.github = Source::failed("still being read"),
        }
        let projection = project(input);
        self.insight = projection.insight();
        self.projection = Some(projection);
        self.loaded_at = Some(Clock::system().now);
    }

    /// Filters the rows again, from the top.
    fn narrow(&mut self, cx: &mut Context<Self>) {
        self.limit = ROWS;
        cx.notify();
    }

    fn rank_github(&mut self) {
        let Glance {
            pull_requests,
            issues,
            no_remote,
            viewer,
        } = &self.glance;
        // Without a remote there are none, which is known.
        let mut prs = pull_requests
            .items
            .clone()
            .or_else(|| no_remote.then(Vec::new));
        let mut list = issues.items.clone().or_else(|| no_remote.then(Vec::new));
        rank_pull_requests(prs.as_deref_mut().unwrap_or_default(), viewer.as_deref());
        rank_issues(list.as_deref_mut().unwrap_or_default(), viewer.as_deref());
        (self.ranked.pull_requests, self.ranked.issues) = (prs, list);
    }

    fn rank_agents(&mut self) {
        self.ranked.agents = self.agents.value().map(agent_entries).unwrap_or_default();
    }

    /// A linked worktree's tasks are filed under the repository it belongs to,
    /// which the snapshot names.
    fn find_family(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.local.as_ref().map(|local| &local.worktrees);
        let main = all.and_then(|all| all.iter().find(|wt| wt.is_main));
        let root = main.map(|wt| wt.path.clone());
        if root.is_some() && root != self.family_root {
            self.family_root = root;
            self.read_tasks(window, cx);
        }
    }

    /// A failure is said under the rows: no chip also means "nothing recorded".
    fn read_freshness(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(local) = &self.local else { return };
        let heads = local.worktrees.iter().map(|wt| wt.head.as_str());
        let Some(request) = self.freshness.ask(HEADS, heads, None) else {
            return;
        };
        let (repo, asked) = (self.host.repo.clone(), request.asked.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.provenance_freshness_batch(&repo, &asked, None),
            move |view, rows, _, _| view.freshness.answer(&request, rows),
        );
    }

    pub(super) fn read_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.tasks_turn.next();
        self.tasks.start();
        let (repo, root) = (self.host.repo.clone(), self.family_root.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let paths: Vec<&str> = [Some(repo.as_str()), root.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect();
                let open = read_tasks(&paths, backend)?;
                let unplaced = !open.registered && root.is_none();
                Ok(TasksRead {
                    open,
                    identity: backend.git_identity(&repo).ok(),
                    unplaced,
                })
            },
            move |view, read, _, _| {
                if view.tasks_turn.is_current(turn) {
                    let read = read.map_err(|error: String| failure("load", "tasks", &error));
                    view.tasks.finish(read);
                    let read = view.tasks.value();
                    let mut tasks = read.map(|read| read.open.tasks.clone()).unwrap_or_default();
                    let me = read.and_then(|read| read.identity.as_ref());
                    rank_tasks(&mut tasks, |task| owned_by(task.owner.as_deref(), me));
                    view.ranked.tasks = tasks;
                }
            },
        );
        cx.notify();
    }

    pub(super) fn is_loading(&self) -> bool {
        self.pending > 0 && !self.late
    }

    /// Whether the rows say how many worktrees there are.
    pub(super) fn worktrees_known(&self) -> bool {
        let read = |projection: &Projection| projection.sources.worktrees.ok;
        self.projection.as_ref().is_some_and(read) || self.insight.worktrees > 0
    }

    pub(super) fn is_waiting(&self) -> bool {
        self.operation.operation.is_some() || self.operation.probe_failed
    }

    pub(super) fn show_conflicts(&self, cx: &mut Context<Self>) {
        cx.emit(Open(Section::Conflicts));
    }

    pub(super) fn open_checkout(&self, path: &str, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::Go(Destination::Repository(path.into())));
    }

    pub(super) fn preview(&self, path: &str, staged: bool, cx: &mut Context<Self>) {
        let repo = path.into();
        cx.emit(SurfaceEvent::Go(Destination::Diff {
            repo,
            commit: None,
            path: None,
            staged,
        }));
    }

    pub(super) fn set_facet(&mut self, facet: Facet, cx: &mut Context<Self>) {
        self.facet = facet;
        self.narrow(cx);
    }

    pub(super) fn clear_filter(&mut self, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| query.set_text("", cx));
        self.set_facet(Facet::All, cx);
    }

    pub(super) fn is_narrowed(&self, cx: &App) -> bool {
        self.facet != Facet::All || !self.query.read(cx).text().trim().is_empty()
    }

    fn lay_out(&self) -> Vec<Block> {
        let mut out = Vec::new();
        out.extend(self.late.then_some(Block::Problem));
        out.push(Block::Here);
        let (risk, error) = &self.collisions;
        out.extend(error.is_some().then_some(Block::CollisionError));
        if let Some(risk) = risk {
            out.extend((!risk.shared_worktrees.is_empty()).then_some(Block::Shared));
            let gaps = risk.unscanned_worktrees > 0 || risk.failed_worktrees > 0 || risk.truncated;
            out.extend((risk.overlapping_files > 0 || gaps).then_some(Block::Overlap));
        }
        out.extend([Block::Cards, Block::Flight]);
        if self.work_open {
            self.lay_out_rows(&mut out);
        }
        out.push(Block::Doors);
        out
    }

    fn lay_out_rows(&self, out: &mut Vec<Block>) {
        let Some(projection) = &self.projection else {
            out.push(Block::Reading);
            return;
        };
        out.extend([Block::Tiles, Block::Filters]);
        out.extend(projection.sources.degraded().then_some(Block::Degraded));
        let heads = self.freshness.consumer(HEADS);
        out.extend((heads.error.is_some() || heads.truncated).then_some(Block::Unproven));
        if projection.rows.is_empty() {
            out.push(Block::Nothing);
        } else if self.visible.is_empty() {
            out.push(Block::NoMatch);
        } else {
            let shown = self.visible.len().min(self.limit);
            out.extend(self.visible[..shown].iter().map(|at| Block::Row(*at)));
            out.extend((shown < self.visible.len()).then_some(Block::More));
        }
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(block) = self.blocks.get(at) else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Problem => notice("work-late", LATE, Tone::Warn, &theme).into_any_element(),
            Block::Here => self.draw_here(&theme, cx),
            Block::CollisionError => self.draw_collision_error(&theme, cx),
            Block::Shared => self.draw_shared(&theme),
            Block::Overlap => self.draw_overlap(&theme),
            Block::Cards => {
                let shown = CardId::ALL
                    .into_iter()
                    .filter(|card| !self.hidden.contains(card));
                let cards: Vec<_> = shown.map(|card| self.draw_card(card, &theme, cx)).collect();
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .children(cards)
                    .into_any_element()
            }
            Block::Flight => self.draw_flight(&theme, cx),
            Block::Tiles => self.draw_tiles(&theme, cx),
            Block::Filters => self.draw_filters(&theme, cx),
            Block::Degraded => self.draw_degraded(&theme, cx),
            Block::Unproven => {
                let text = match self.freshness.consumer(HEADS).error {
                    Some(error) => with_unseen_shown(&failure("read", "what was checked", &error)),
                    None => format!("Only the first {MAX_REVISIONS} worktrees were looked up for recorded checks."),
                };
                notice("work-freshness", text, Tone::Warn, &theme).into_any_element()
            }
            Block::Reading => self.draw_reading(&theme, cx),
            Block::NoMatch => self.draw_no_match(&theme, cx),
            Block::Nothing => self.draw_nothing(&theme),
            Block::Row(at) => self.draw_row(*at, &theme, cx),
            Block::More => {
                let (shown, all) = (self.limit.min(self.visible.len()), self.visible.len());
                let label = format!("Show more \u{b7} {shown} of {all} matching rows shown");
                let more = button("work-more", label, Tone::Neutral, &theme);
                let more = more.on_click(cx.listener(|view, _, _, cx| {
                    view.limit += ROWS;
                    cx.notify();
                }));
                div().flex().child(more).into_any_element()
            }
            Block::Doors => self.draw_doors(&theme, cx),
        };
        div()
            .px(px(16.))
            .pb(px(12.))
            .child(content)
            .into_any_element()
    }

    /// Parts that answer questions about the repository, not about what goes on.
    fn draw_doors(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let door = |id: &'static str, label: &'static str, section, cx: &mut Context<Self>| {
            button(id, label, Tone::Neutral, theme)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Open(section))))
        };
        div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(door(
                "work-door-stack",
                "Branch chains and stacked diffs",
                Section::Stack,
                cx,
            ))
            .child(door(
                "work-door-cleanup",
                "Branch and tag cleanup",
                Section::Cleanup,
                cx,
            ))
            .into_any_element()
    }

    /// The button that opens the conflicts: its words and the state in them.
    fn conflicts_button(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let conflicted = self.here.conflicted;
        let (label, tone) = if conflicted > 0 {
            (
                format!("Resolve conflicts ({conflicted} conflicted)"),
                Tone::Danger,
            )
        } else if self.operation.probe_failed {
            ("Resolve conflicts (unchecked)".into(), Tone::Warn)
        } else if self.operation.operation.is_some() {
            ("Resolve conflicts (parked)".into(), Tone::Warn)
        } else if self.drafts > 0 {
            (
                format!("Conflicts ({})", count(self.drafts, "saved draft")),
                Tone::Warn,
            )
        } else {
            ("Conflicts".into(), Tone::Neutral)
        };
        let bare = self
            .is_bare()
            .then_some("Bare repositories have no working tree to resolve");
        button_if(
            "work-conflicts",
            label,
            tone,
            bare,
            theme,
            cx.listener(|view, _, _, cx| view.show_conflicts(cx)),
        )
    }
}

impl Render for DashboardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let rows = self
            .projection
            .as_ref()
            .map_or(&[][..], |p| p.rows.as_slice());
        self.visible = filter(rows, self.facet, &self.query.read(cx).text());
        self.blocks = self.lay_out();
        let count = self.blocks.len();
        let loading = self.is_loading();
        let loaded = self
            .loaded_at
            .map(|at| format!("Loaded {}", self.clock.time(at)));
        surface("dashboard", "Dashboard", &theme)
            .track_focus(&self.focus)
            .child(
                toolbar(&theme)
                    .child(icon(Icon::LayoutDashboard, px(16.), theme.accent))
                    .child(heading("Dashboard", 2, &theme))
                    .child(
                        caption(
                            "What needs you, what is due, and who is working on it.",
                            &theme,
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                    )
                    .children(loaded.map(|text| caption(text, &theme).flex_none()))
                    .child(self.conflicts_button(&theme, cx))
                    .child(button_if(
                        "work-refresh",
                        if loading { "Refreshing" } else { "Refresh" },
                        Tone::Neutral,
                        loading.then_some("The dashboard is being read."),
                        &theme,
                        cx.listener(|view, _, window, cx| view.reload(window, cx)),
                    )),
            )
            .child(div().h(px(8.)).flex_none())
            .child(self.page.draw(count, cx, Self::draw_block))
    }
}

#[cfg(test)]
impl DashboardView {
    /// Scrolls to the first block that `is` names.
    pub(super) fn show(&self, name: &str) {
        let is = |block: &Block| match block {
            Block::Here => name == "here",
            Block::Cards => name == "cards",
            Block::Flight => name == "flight",
            Block::Filters => name == "filters",
            Block::Row(_) => name == "rows",
            Block::NoMatch => name == "none",
            Block::Doors => name == "doors",
            _ => false,
        };
        if let Some(at) = self.blocks.iter().position(is) {
            self.page.show(at);
        }
    }
}
