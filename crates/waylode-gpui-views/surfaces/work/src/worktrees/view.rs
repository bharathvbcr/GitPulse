// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The worktree list, ported from `WorktreesPanel.svelte`: what it reads, and
//! the page around it.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{
    actions, div, prelude::*, px, AnyElement, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, KeyBinding, Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, code, failure, heading, icon_button, loading, notice, surface, toolbar,
    Tone,
};
use waylode_gpui_views::kit::{
    icon, Destination, DialogSpec, Icon, Load, SurfaceEvent, TextField, Theme, ToastKind,
};

use super::form::CreateForm;
use super::landing::Landing;
use super::model::{
    is_clean_ahead, lane_review_base, not_followed_notice, read_scopes, repair_question,
    review_queue, step_review,
};
use super::row::Armed;
use crate::agent_worktree::{agent_layout, is_task_lane};
use crate::backend::{Host, WorkBackend};
use crate::text::failure as couldnt;
use crate::ui::{button_if, confirm, patch_lines, run, Asking, Asks, Page, PATCH_BLOCK};
use crate::wire::{
    AiModel, AutoResolvedFile, BranchInfo, DiffPayload, GitHubContext, LandQueueStatusSnapshot,
    LaneRun, MovedByHand, Relocation, RestackRecord, TaskScope, TaskView, ToolConfigView,
    WorktreeInfo,
};

actions!(worktrees, [NextReview, PreviousReview]);

const KEYS: &str = "Worktrees";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("] l", NextReview, Some(KEYS)),
        KeyBinding::new("[ l", PreviousReview, Some(KEYS)),
    ]);
}

/// What the app around this view has to follow: tabs, pins and drafts are kept
/// by folder.
#[derive(Clone, Debug, PartialEq)]
pub enum WorktreeEvent {
    Moved(Relocation),
    Gone(PathBuf),
    /// A landing was held, and its proposed resolution waits under this ref.
    OpenProposal(String),
}

/// What a worktree is for, read after the list. Each part can fail alone.
#[derive(Default)]
pub(super) struct Around {
    pub branches: Vec<BranchInfo>,
    pub github: Option<GitHubContext>,
    pub tasks: Option<Result<TaskView, String>>,
    /// By path: the bound task, or why it could not be read.
    pub bindings: HashMap<String, Result<Option<String>, String>>,
    pub scopes: HashMap<String, TaskScope>,
    pub runs: Vec<LaneRun>,
}

/// What a person set for every repository, and the restacks of this one.
pub(super) struct Settings {
    pub config: Result<ToolConfigView, String>,
    pub records: Result<Vec<RestackRecord>, String>,
    pub unavailable: Option<String>,
    pub train: Option<LandQueueStatusSnapshot>,
}

pub(super) struct Settled {
    pub branch: String,
    pub target: String,
    pub files: Vec<AutoResolvedFile>,
    pub open: bool,
}

/// The committed changes of one lane, shown under the list.
struct Review {
    name: String,
    branch: String,
    base: String,
    diff: Load<DiffPayload>,
}

pub(super) struct Moving {
    pub path: String,
    pub to: Entity<TextField>,
    pub busy: bool,
}

enum Block {
    Form,
    Problem,
    Queue,
    Train,
    Plan,
    Result,
    Outcome(usize),
    Restacks,
    Merged,
    Rules,
    RestackNotes,
    Earlier(usize),
    Loading,
    Failed(String),
    OnlyMain,
    Row(usize),
    Review,
    Patch(usize),
}

pub struct WorktreesView {
    pub(super) host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    pub(super) worktrees: Load<Vec<WorktreeInfo>>,
    turn: Turn,
    pub(super) around: Around,
    pub(super) problem: Option<String>,
    pub(super) form: Option<CreateForm>,
    /// The model that suggests names, while one is ready.
    pub(super) ai: Option<AiModel>,
    /// The one action that was pressed once and waits for its second press.
    pub(super) armed: Option<Armed>,
    pub(super) arm_turn: Turn,
    /// The row whose submodules are being looked at before it is armed.
    pub(super) checking: Option<String>,
    /// What is running on a row, by path.
    pub(super) acting: HashMap<String, &'static str>,
    repairing: bool,
    pub(super) moving: Option<Moving>,
    pub(super) merged: Option<Settled>,
    pub(super) summaries: HashMap<String, Load<String>>,
    review_at: Option<String>,
    review: Option<Review>,
    review_turn: Turn,
    pub(super) land: Landing,
}

impl EventEmitter<SurfaceEvent> for WorktreesView {}
impl EventEmitter<WorktreeEvent> for WorktreesView {}

impl Focusable for WorktreesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for WorktreesView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

fn read_around(backend: &dyn WorkBackend, repo: &str, list: &[WorktreeInfo]) -> Around {
    let tasks = backend.task_view(repo);
    let mut around = Around {
        // Without these a row lacks its pull request, and says nothing wrong.
        branches: backend.list_branches(repo).unwrap_or_default(),
        github: backend.github_context(repo).ok(),
        ..Default::default()
    };
    if tasks.is_ok() {
        let read = |wt: &WorktreeInfo| (wt.path.clone(), backend.worktree_task(repo, &wt.path));
        around.bindings = list.iter().map(read).collect();
        let bound = around
            .bindings
            .values()
            .filter_map(|read| read.clone().ok().flatten());
        let bound: Vec<String> = bound.collect();
        around.scopes = read_scopes(backend, repo, bound).unwrap_or_default();
    }
    around.tasks = Some(tasks);
    let lane = |wt: &WorktreeInfo| agent_layout(&wt.path).is_some_and(|l| is_task_lane(&l.kind));
    if list.iter().any(lane) {
        // Without the runs a row names the kind of worktree only.
        around.runs = backend.live_runs().unwrap_or_default();
    }
    around
}

impl WorktreesView {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            worktrees: Load::Idle,
            turn: Turn::default(),
            around: Around::default(),
            problem: None,
            form: None,
            ai: None,
            armed: None,
            arm_turn: Turn::default(),
            checking: None,
            acting: HashMap::new(),
            repairing: false,
            moving: None,
            merged: None,
            summaries: HashMap::new(),
            review_at: None,
            review: None,
            review_turn: Turn::default(),
            land: Landing::default(),
        };
        view.reload(window, cx);
        view
    }

    /// Reads the list, and then what is around it. Rows stay while it runs.
    /// The host says which model is ready. Without one no name is offered.
    pub fn set_ai(&mut self, ai: Option<AiModel>, cx: &mut Context<Self>) {
        self.ai = ai;
        cx.notify();
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.worktrees.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.list_worktrees(&repo, Some(crate::wire::ScanDepth::Full)),
            move |view, list, window, cx| {
                if !view.turn.is_current(turn) {
                    return;
                }
                view.worktrees.finish(list);
                view.forget_stale();
                view.read_rest(turn, window, cx);
            },
        );
        cx.notify();
    }

    /// An armed press was for what its row showed then.
    fn forget_stale(&mut self) {
        let Some(list) = self.worktrees.value() else {
            return;
        };
        if self
            .armed
            .as_ref()
            .is_some_and(|armed| !armed.still_holds(list))
        {
            self.armed = None;
        }
        self.land.forget_stale(list);
    }

    fn read_rest(&mut self, turn: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.worktrees.value().cloned() else {
            return;
        };
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| read_around(backend, &repo, &list),
            move |view, around, _, _| {
                if view.turn.is_current(turn) {
                    view.around = around;
                }
            },
        );
        self.read_settings(turn, window, cx);
    }

    fn read_settings(&mut self, turn: u64, window: &mut Window, cx: &mut Context<Self>) {
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| Settings {
                config: backend.tool_config(),
                records: backend.post_land_restacks(&repo),
                unavailable: backend.restack_unavailable(&repo).unwrap_or_else(Some),
                train: backend.land_queue_status(&repo, None).ok(),
            },
            move |view, settings, _, _| {
                if view.turn.is_current(turn) {
                    view.land.settings(settings);
                }
            },
        );
    }

    /// The host passes every merge train event on; other repositories' are ignored.
    pub fn train_event(&mut self, event: LandQueueStatusSnapshot, cx: &mut Context<Self>) {
        if self.land.train.event(event) {
            cx.notify();
        }
    }

    pub(super) fn list(&self) -> &[WorktreeInfo] {
        self.worktrees.value().map_or(&[], Vec::as_slice)
    }

    pub(super) fn failed(&mut self, text: String, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::error(text.clone()));
        self.problem = Some(text);
        cx.notify();
    }

    pub(super) fn say(&self, notices: Vec<String>, cx: &mut Context<Self>) {
        for text in notices {
            cx.emit(SurfaceEvent::toast(ToastKind::Warning, text));
        }
    }

    /// After a change that went through, or may have gone half-way.
    pub(super) fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::RepositoryChanged(PathBuf::from(
            &self.host.repo,
        )));
        self.reload(window, cx);
    }

    pub(super) fn open_folder(&self, path: &str, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::Go(Destination::Repository(path.into())));
    }

    fn prune(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.prune_worktree(&repo),
            |view, done, window, cx| match done {
                Ok(_) => view.changed(window, cx),
                Err(error) => view.failed(couldnt("prune", "worktrees", &error), cx),
            },
        );
    }

    /// Repairs every link, or records `moved` at its new folder. What gets
    /// written into is named first: whose folders they are by now only the
    /// person can know.
    pub(super) fn repair(
        &mut self,
        moved: Option<MovedByHand>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repairing {
            return;
        }
        self.repairing = true;
        self.problem = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.worktree_repair_preview(&repo),
            |view, preview, window, cx| {
                let preview = match preview {
                    Ok(preview) => preview,
                    Err(error) => {
                        view.repair_ended();
                        view.failed(couldnt("repair", "worktrees", &error), cx);
                        return;
                    }
                };
                let gets_file = preview.gets_git_file.clone();
                let Some(question) = repair_question(moved.as_ref(), &preview) else {
                    return view.repair_now(moved, gets_file, window, cx);
                };
                let spec = DialogSpec::confirm("Repair worktree links", question, "Repair");
                // A closed question leaves nothing under way.
                view.repair_ended();
                confirm(view, spec, window, cx, |view, window, cx| {
                    view.repairing = true;
                    view.repair_now(moved, gets_file, window, cx);
                });
            },
        );
        cx.notify();
    }

    fn repair_ended(&mut self) {
        self.repairing = false;
        if let Some(moving) = &mut self.moving {
            moving.busy = false;
        }
    }

    fn repair_now(
        &mut self,
        moved: Option<MovedByHand>,
        gets_file: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = self.host.repo.clone();
        if let Some(moving) = self.moving.as_mut().filter(|_| moved.is_some()) {
            moving.busy = true;
        }
        let by_hand = moved.is_some();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.repair_worktree(&repo, moved.as_ref(), &gets_file),
            move |view, done, window, cx| {
                view.repair_ended();
                match done {
                    Ok(done) => {
                        if by_hand {
                            view.moving = None;
                        }
                        view.relocated(done.output, window, cx);
                    }
                    Err(error) => view.failed(couldnt("repair", "worktrees", &error), cx),
                }
            },
        );
        cx.notify();
    }

    pub(super) fn relocated(
        &mut self,
        done: Relocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.say(not_followed_notice(&done).into_iter().collect(), cx);
        if !done.moved.is_empty() {
            cx.emit(WorktreeEvent::Moved(done));
        }
        self.changed(window, cx);
    }

    /// The branch new work starts from, as the stack of branches names it.
    fn default_branch(&self) -> Option<&str> {
        let default = self
            .around
            .branches
            .iter()
            .find(|b| b.is_default && !b.is_remote);
        default.map(|b| b.name.as_str())
    }

    pub(super) fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.list();
        let queue = review_queue(list);
        let at = self.review_at.as_deref().or(Some(self.host.repo.as_str()));
        let Some(next) = step_review(&queue, at, forward).cloned() else {
            return cx.emit(SurfaceEvent::toast(
                ToastKind::Info,
                "No worktrees in review queue.",
            ));
        };
        self.review_at = Some(next.path.clone());
        self.review = None;
        self.review_turn.next();
        cx.notify();
        let lane = next.branch.clone().filter(|_| is_clean_ahead(&next));
        let Some(lane) = lane else {
            return cx.emit(SurfaceEvent::Go(Destination::Diff {
                repo: next.path.into(),
                commit: None,
                path: None,
                staged: false,
            }));
        };
        let Some(base) = lane_review_base(&self.around.branches, &lane, self.default_branch())
        else {
            return cx.emit(SurfaceEvent::error("Couldn't tell the default branch, so there is nothing to compare this worktree with."));
        };
        self.read_review(next, lane, base, window, cx);
    }

    pub(super) fn review_position(&self, queue: &[&WorktreeInfo]) -> Option<usize> {
        let at = self.review_at.as_deref().unwrap_or(&self.host.repo);
        queue.iter().position(|wt| wt.path == at)
    }

    fn read_review(
        &mut self,
        wt: WorktreeInfo,
        branch: String,
        base: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn = self.review_turn.next();
        let mut diff = Load::Idle;
        diff.start();
        let review = Review {
            name: wt.name,
            branch: branch.clone(),
            base: base.clone(),
            diff,
        };
        self.review = Some(review);
        self.page.to_top();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.compare_diff(&wt.path, &base, &branch, None, None),
            move |view, diff, _, _| {
                if view.review_turn.is_current(turn) {
                    if let Some(review) = &mut view.review {
                        review.diff.finish(diff);
                    }
                }
            },
        );
    }

    fn typing(&self, window: &Window, cx: &App) -> bool {
        let moving = self.moving.as_ref().map(|moving| &moving.to);
        let fields = self
            .form
            .iter()
            .flat_map(|form| form.fields())
            .chain(moving);
        fields
            .into_iter()
            .any(|field| field.focus_handle(cx).is_focused(window))
    }

    fn lay_out(&self) -> Vec<Block> {
        let list = self.list();
        let mut out = Vec::new();
        out.extend(self.form.is_some().then_some(Block::Form));
        out.extend(self.problem.is_some().then_some(Block::Problem));
        let queued = !review_queue(list).is_empty() || list.iter().any(super::model::can_land);
        out.extend(queued.then_some(Block::Queue));
        if let Some(review) = &self.review {
            out.push(Block::Review);
            let lines = review
                .diff
                .value()
                .map_or(0, |diff| diff.text.lines().count());
            out.extend((0..lines).step_by(PATCH_BLOCK).map(Block::Patch));
        }
        out.extend(self.land.shows_train().then_some(Block::Train));
        out.extend(self.land.shows_plan().then_some(Block::Plan));
        if let Some(result) = &self.land.result {
            out.push(Block::Result);
            out.extend((0..result.outcomes.len()).map(Block::Outcome));
            let restacked = result.restack_note.is_some() || !result.restack_steps.is_empty();
            out.extend(restacked.then_some(Block::Restacks));
        }
        out.extend(self.merged.is_some().then_some(Block::Merged));
        out.extend(self.land.has_notes().then_some(Block::RestackNotes));
        out.extend((0..self.land.earlier().len()).map(Block::Earlier));
        match &self.worktrees {
            Load::Idle | Load::Loading { last: None } => out.push(Block::Loading),
            Load::Failed { message, .. } => out.push(Block::Failed(message.clone())),
            _ => {}
        }
        let only_main = !list.is_empty() && list.iter().all(|wt| wt.is_main);
        out.extend((only_main && self.form.is_none()).then_some(Block::OnlyMain));
        out.extend((0..list.len()).map(Block::Row));
        out.push(Block::Rules);
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(block) = self.blocks.get(at) else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Form => self.draw_form(&theme, cx),
            Block::Problem => {
                let text = self.problem.clone().unwrap_or_default();
                let close = icon_button("worktrees-problem-close", Icon::X, "Close", &theme);
                notice("worktrees-problem", text, Tone::Danger, &theme)
                    .child(close.on_click(cx.listener(|view, _, _, cx| {
                        view.problem = None;
                        cx.notify();
                    })))
                    .into_any_element()
            }
            Block::Queue => self.draw_queue(&theme, cx),
            Block::Train => self.draw_train(&theme),
            Block::Plan => self.draw_plan(&theme, cx),
            Block::Result => self.draw_result(&theme),
            Block::Outcome(at) => self.draw_outcome(*at, &theme, cx),
            Block::Restacks => self.draw_restacks(&theme, cx),
            Block::Merged => self.draw_merged(&theme, cx),
            Block::Rules => self.draw_rules(&theme, cx),
            Block::RestackNotes => self.draw_restack_notes(&theme),
            Block::Earlier(at) => self.draw_earlier(*at, &theme, cx),
            Block::Loading => loading(
                "worktrees-loading",
                "Reading the worktrees\u{2026}",
                &theme,
                cx,
            )
            .into_any_element(),
            Block::Failed(why) => {
                let retry = button("worktrees-retry", "Try again", Tone::Neutral, &theme)
                    .on_click(cx.listener(|view, _, window, cx| view.reload(window, cx)));
                failure(
                    "worktrees-failed",
                    "Couldn't read the worktrees.",
                    why,
                    retry,
                    &theme,
                )
                .into_any_element()
            }
            Block::OnlyMain => self.draw_only_main(&theme, cx),
            Block::Row(at) => self.draw_row(*at, &theme, cx),
            Block::Review => self.draw_review(&theme, cx),
            Block::Patch(start) => {
                let diff = self.review.as_ref().and_then(|review| review.diff.value());
                let lines = diff
                    .map_or("", |diff| &diff.text)
                    .lines()
                    .skip(*start)
                    .take(PATCH_BLOCK);
                return div()
                    .px(px(28.))
                    .child(patch_lines(lines, &theme))
                    .into_any_element();
            }
        };
        div()
            .px(px(16.))
            .pb(px(8.))
            .child(content)
            .into_any_element()
    }

    fn draw_only_main(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let text = "No linked worktrees yet. A worktree checks out another branch in its own folder, so you can work on two things without stashing.";
        card(theme)
            .id("worktrees-empty")
            .debug_selector(|| "worktrees-empty".into())
            .p(px(12.))
            .child(caption(text, theme))
            .child(
                div().flex().child(
                    button(
                        "worktrees-empty-create",
                        "Create worktree",
                        Tone::Primary,
                        theme,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_form(cx))),
                ),
            )
            .into_any_element()
    }

    fn draw_review(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(review) = &self.review else {
            return div().into_any_element();
        };
        let close = icon_button(
            "worktree-review-close",
            Icon::X,
            "Close the lane's changes",
            theme,
        )
        .on_click(cx.listener(|view, _, _, cx| {
            view.review = None;
            view.review_turn.next();
            cx.notify();
        }));
        let range = format!("{}...{}", review.base, review.branch);
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(heading(format!("Commits of {}", review.name), 3, theme).flex_none())
            .child(code(range).flex_1().min_w_0().truncate())
            .child(close);
        let say = |text: String, tone| {
            notice("worktree-review-note", text, tone, theme).into_any_element()
        };
        let note = match (&review.diff, review.diff.value()) {
            (_, Some(diff)) if diff.text.is_empty() => {
                Some(say("No changes between the two.".into(), Tone::Neutral))
            }
            (_, Some(diff)) if diff.truncated => {
                let why = diff
                    .truncation_reason
                    .as_ref()
                    .map(|why| format!(" ({why})"));
                Some(say(
                    format!(
                        "Only part of this diff is shown{}.",
                        why.unwrap_or_default()
                    ),
                    Tone::Warn,
                ))
            }
            (_, Some(_)) => None,
            (Load::Failed { message, .. }, None) => {
                Some(say(couldnt("read", "the diff", message), Tone::Danger))
            }
            _ => Some(
                loading(
                    "worktree-review-loading",
                    "Reading the diff\u{2026}",
                    theme,
                    cx,
                )
                .into_any_element(),
            ),
        };
        div()
            .id("worktree-review")
            .debug_selector(|| "worktree-review".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(head)
            .children(note)
            .into_any_element()
    }
}

impl Render for WorktreesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        self.blocks = self.lay_out();
        let count = self.blocks.len();
        let title = match self.worktrees.value() {
            Some(list) => format!("Worktrees ({})", list.len()),
            None => "Worktrees".into(),
        };
        let reading = self
            .worktrees
            .is_loading()
            .then_some("The list is being read.");
        let repairing = self
            .repairing
            .then_some("Worktree links are being repaired.");
        surface("worktrees", "Worktrees", &theme)
            .track_focus(&self.focus)
            // "]" is also a character of a path.
            .when(!self.typing(window, cx), |this| {
                this.key_context("Surface Worktrees")
            })
            .on_action(cx.listener(|view, _: &NextReview, window, cx| view.step(true, window, cx)))
            .on_action(
                cx.listener(|view, _: &PreviousReview, window, cx| view.step(false, window, cx)),
            )
            .child(
                toolbar(&theme)
                    .child(icon(Icon::FolderGit2, px(16.), theme.accent))
                    .child(heading(title, 2, &theme))
                    .child(div().flex_1())
                    .child(button_if(
                        "worktrees-refresh",
                        "Refresh",
                        Tone::Neutral,
                        reading,
                        &theme,
                        cx.listener(|view, _, window, cx| view.reload(window, cx)),
                    ))
                    .child(button_if(
                        "worktrees-repair",
                        "Repair links",
                        Tone::Neutral,
                        repairing,
                        &theme,
                        cx.listener(|view, _, window, cx| view.repair(None, window, cx)),
                    ))
                    .child(button_if(
                        "worktrees-prune",
                        "Prune stale",
                        Tone::Neutral,
                        None,
                        &theme,
                        cx.listener(|view, _, window, cx| view.prune(window, cx)),
                    ))
                    .child(button_if(
                        "worktrees-create",
                        "Create worktree",
                        Tone::Primary,
                        None,
                        &theme,
                        cx.listener(|view, _, _, cx| view.toggle_form(cx)),
                    )),
            )
            .child(div().h(px(8.)).flex_none())
            .child(self.page.draw(count, cx, Self::draw_block))
            .children(self.asking.dialog())
            .children(self.asking.menu())
    }
}

#[cfg(test)]
impl WorktreesView {
    pub(super) fn show(&self, block: usize) {
        self.page.show(block);
    }

    pub(super) fn show_rules(&self) {
        self.page.show(self.blocks.len().saturating_sub(1));
    }
}
