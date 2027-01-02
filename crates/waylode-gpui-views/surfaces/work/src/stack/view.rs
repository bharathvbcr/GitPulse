// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The stack page, ported from `CodeStackViewer.svelte`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui::{
    div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::format::{now_seconds, plural, relative_time};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_TITLE};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, chip, code, empty, failure, heading, icon_button, loading,
    notice, row_id, surface, tip, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    icon, Destination, DialogAnswer, DialogSpec, Icon, Load, SurfaceEvent, TextField, Theme,
    ToastKind,
};

use super::submit::{
    describe_force_push, plan_stack_pr_chain, pull_request_for_branch, pull_requests_by_head,
    sync_refusal, BranchScope, Created, PlanItem, StackPrPlan, SyncAction,
};
use super::sync::{read_github, GitHubRead, Sync};
use super::tree::{
    has_branches_above, rootless_branches, stack_branch_facts, stack_tree_rows,
    unresolved_stack_notice, StackTreeRow,
};
use crate::backend::Host;
use crate::restack::{
    branches_moved, describe_plans, describe_restacks, describe_staying, parse_proposal,
    run_restacks, RestackProposal,
};
use crate::text::{count, failure as couldnt};
use crate::ui::{
    ask, button_if, lines, run, settled_head, settled_list, Asking, Asks, Page, Progress,
};
use crate::wire::{
    BranchInfo, GitHubContext, GitHubWriteTarget, MovedBranch, StackHierarchyPayload,
    StackRestackPlan,
};

/// The chain and the pull requests a sync would make, on screen.
struct Preview {
    plan: StackPrPlan,
    target: Option<GitHubWriteTarget>,
    note: Option<String>,
    titles: HashMap<String, Entity<TextField>>,
    created: Created,
    push: bool,
    /// Off until the person turns it on for this plan.
    force: bool,
    draft: bool,
}

enum Submit {
    Closed,
    Reading,
    Ready(Box<Preview>),
}

enum Block {
    Notice(&'static str, String, Tone),
    LoadFailed(String),
    Settled(usize),
    Row(usize),
    About,
    Waiting,
    Nothing,
    Submit,
    Unplaced,
}

pub struct StackView {
    host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    stack: Load<StackHierarchyPayload>,
    rows: Vec<StackTreeRow>,
    branches: Load<Vec<BranchInfo>>,
    github: Load<GitHubContext>,
    turn: Turn,
    /// Why nothing can be restacked here.
    unavailable: Option<String>,
    /// The branch a restack was started from.
    restacking: Option<String>,
    progress: Progress,
    problem: Option<String>,
    left_out: Option<String>,
    moved: Vec<MovedBranch>,
    open_settled: HashSet<usize>,
    checking_out: bool,
    submit: Submit,
    submit_turn: Turn,
    syncing: bool,
    sync_notice: Option<String>,
    sync_problem: Option<String>,
}

impl EventEmitter<SurfaceEvent> for StackView {}

impl Focusable for StackView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for StackView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

impl StackView {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            stack: Load::Idle,
            rows: Vec::new(),
            branches: Load::Idle,
            github: Load::Idle,
            turn: Turn::default(),
            unavailable: None,
            restacking: None,
            progress: Progress::default(),
            problem: None,
            left_out: None,
            moved: Vec::new(),
            open_settled: HashSet::new(),
            checking_out: false,
            submit: Submit::Closed,
            submit_turn: Turn::default(),
            syncing: false,
            sync_notice: None,
            sync_problem: None,
        };
        let repo = view.host.repo.clone();
        run(
            &view.host.backend.clone(),
            window,
            cx,
            move |backend| backend.restack_unavailable(&repo),
            |view, why, _, _| view.unavailable = why.unwrap_or_else(Some),
        );
        view.reload(window, cx);
        view.read_pull_requests(window, cx);
        view
    }

    /// Reads the chain again. The report of a restack that stopped half-way
    /// stays: this runs precisely because branches moved.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.stack.start();
        self.branches.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| (backend.stack_hierarchy(&repo), backend.list_branches(&repo)),
            move |view, (stack, branches), _, _| {
                if !view.turn.is_current(turn) {
                    return;
                }
                view.stack.finish(stack);
                view.branches.finish(branches);
                let nodes = view.stack.value().map_or(&[][..], |s| &s.nodes);
                view.rows = stack_tree_rows(nodes);
            },
        );
        cx.notify();
    }

    fn read_pull_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.github.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.github_context(&repo),
            |view, context, _, _| view.github.finish(context),
        );
    }

    fn repo_path(&self) -> PathBuf {
        PathBuf::from(&self.host.repo)
    }

    fn current(&self) -> Option<&str> {
        let branches = self.branches.value()?;
        let current = branches.iter().find(|b| b.is_current && !b.is_remote)?;
        Some(&current.name)
    }

    fn default_branch(&self) -> &str {
        let name = self.stack.value().map_or("", |s| &s.default_branch);
        if name.is_empty() {
            "the default branch"
        } else {
            name
        }
    }

    fn can_submit(&self) -> bool {
        self.rows
            .iter()
            .any(|row| row.node.parent_branch_name.is_some())
    }

    /// Why nothing may be changed right now.
    fn busy(&self) -> Option<&'static str> {
        if self.restacking.is_some() {
            Some("A restack is running.")
        } else if self.syncing {
            Some("A stack sync is running.")
        } else if self.checking_out {
            Some("A checkout is running.")
        } else {
            None
        }
    }

    fn checkout(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_some() {
            return;
        }
        self.checking_out = true;
        let repo = self.host.repo.clone();
        let name = branch.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.checkout_branch(&repo, &name),
            move |view, done, window, cx| {
                view.checking_out = false;
                match done {
                    Ok(_) => view.changed(window, cx),
                    Err(error) => {
                        cx.emit(SurfaceEvent::error(couldnt("check out", &branch, &error)));
                    }
                }
            },
        );
        cx.notify();
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::RepositoryChanged(self.repo_path()));
        self.reload(window, cx);
    }

    /// Plans the whole move first, because only now do the fork points exist;
    /// shows that plan, and then does exactly that.
    fn restack(&mut self, what: RestackProposal, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_some() || self.unavailable.is_some() {
            return;
        }
        self.restacking = Some(what.branch.clone());
        self.problem = None;
        self.left_out = None;
        self.moved.clear();
        self.open_settled.clear();
        self.progress = Progress::default();
        self.progress.set("planning");
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let fork = what.fork_point.as_deref();
                backend.plan_restack(&repo, &what.branch, &what.onto, fork, true)
            },
            |view, plans, window, cx| match plans {
                Ok(plans) => view.ask_restack(plans, window, cx),
                Err(error) => {
                    view.restacking = None;
                    view.problem = Some(error);
                    view.reload(window, cx);
                }
            },
        );
        cx.notify();
    }

    fn ask_restack(
        &mut self,
        plans: Vec<StackRestackPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, yes) = match branches_moved(&plans) {
            0 => return self.run_restack(plans, window, cx),
            1 => ("Restack branch", "Restack".to_string()),
            n => ("Update stack", format!("Restack {n} branches")),
        };
        let spec = DialogSpec::confirm(title, describe_plans(&plans), yes);
        ask(
            self,
            spec,
            window,
            cx,
            |view, answer, window, cx| match answer {
                DialogAnswer::Confirmed(_) => view.run_restack(plans, window, cx),
                _ => view.restacking = None,
            },
        );
    }

    fn run_restack(
        &mut self,
        plans: Vec<StackRestackPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = self.host.repo.clone();
        let progress = self.progress.clone();
        self.progress.watch(cx);
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let mut at = 0;
                let ran = run_restacks(&plans, |plan, agreed| {
                    at += 1;
                    let (branch, onto) = (&plan.branch, &plan.onto);
                    progress.set(format!("{at} of {}: {branch} onto {onto}", plans.len()));
                    backend
                        .restack(&repo, branch, onto, &agreed)
                        .map(|done| done.output)
                });
                (plans, ran)
            },
            |view, (plans, ran), window, cx| {
                view.restacking = None;
                let told = describe_restacks(&plans, &ran);
                view.moved = ran.done.iter().flat_map(|one| one.moved.clone()).collect();
                if ran.failure.is_some() {
                    view.problem = Some(told);
                } else {
                    let whole = ran.done.iter().all(|one| one.note.is_none());
                    let kind = if whole {
                        ToastKind::Success
                    } else {
                        ToastKind::Warning
                    };
                    cx.emit(SurfaceEvent::toast(kind, told));
                    view.left_out = describe_staying(&plans);
                }
                // A failed step can have moved branches too, and a second press
                // would plan from a stale tree.
                view.changed(window, cx);
            },
        );
    }

    fn ask_proposal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let spec = DialogSpec::text("Restack onto another branch", "Branch and target", "", "Show the plan")
            .message("Paste an agent's proposal, or write: branch onto target.\nWith \"after\" and a full commit ID, only the commits after that one move.")
            .validate(|text| {
                parse_proposal(text).is_none().then(|| {
                    "Write it as: branch onto target, or: branch onto target after commit.".into()
                })
            });
        ask(self, spec, window, cx, |view, answer, window, cx| {
            if let DialogAnswer::Confirmed(Some(text)) = answer {
                if let Some(proposal) = parse_proposal(&text) {
                    view.restack(proposal, window, cx);
                }
            }
        });
    }

    fn open_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit() || self.busy().is_some() {
            return;
        }
        self.submit = Submit::Reading;
        self.sync_notice = None;
        self.sync_problem = None;
        let turn = self.submit_turn.next();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| read_github(backend, &repo),
            move |view, read, _, cx| {
                if view.submit_turn.is_current(turn) {
                    view.show_preview(read, cx);
                }
            },
        );
        cx.notify();
    }

    fn show_preview(&mut self, read: GitHubRead, cx: &mut Context<Self>) {
        let Some(stack) = self.stack.value() else {
            self.submit = Submit::Closed;
            return;
        };
        let branches = self.branches.value().map_or(&[][..], Vec::as_slice);
        let plan = plan_stack_pr_chain(
            &stack.nodes,
            &stack.default_branch,
            branches,
            &read.prs,
            self.current(),
        );
        let create = plan
            .items
            .iter()
            .filter(|item| item.action == SyncAction::Create);
        let titles = create
            .map(|item| {
                let id = format!("stack-title-{}", item.branch);
                let label = format!("PR title for {}", item.branch);
                let title = item.suggested_title.clone();
                let field = cx.new(|cx| TextField::new(id, label, cx).with_text(&title));
                (item.branch.clone(), field)
            })
            .collect();
        self.submit = Submit::Ready(Box::new(Preview {
            plan,
            target: read.target,
            note: read.note,
            titles,
            created: Created::new(),
            push: true,
            force: false,
            draft: false,
        }));
    }

    fn close_preview(&mut self, cx: &mut Context<Self>) {
        self.submit_turn.next();
        self.submit = Submit::Closed;
        cx.notify();
    }

    fn start_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_some() {
            return;
        }
        let Submit::Ready(preview) = &self.submit else {
            return;
        };
        self.sync_notice = None;
        self.sync_problem = None;
        // Said before the first push: a sync that cannot open its pull requests
        // must not leave the branches published.
        let Some(target) = &preview.target else {
            self.sync_problem = Some("Waylode couldn't confirm which GitHub repository this stack goes to, so nothing was pushed or changed. Close this and open stack sync again.".into());
            return cx.notify();
        };
        if let Some(refusal) = sync_refusal(&preview.plan, preview.push, preview.force) {
            self.sync_problem = Some(refusal);
            return cx.notify();
        }
        let titles = preview.titles.iter();
        let sync = Sync {
            repo: self.host.repo.clone(),
            repository: target.repository.clone(),
            plan: preview.plan.clone(),
            titles: titles
                .map(|(b, field)| (b.clone(), field.read(cx).text()))
                .collect(),
            push: preview.push,
            draft: preview.draft,
            created: preview.created.clone(),
        };
        self.syncing = true;
        self.progress = Progress::default();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| (sync.remotes(backend), sync),
            |view, (remotes, sync), window, cx| match remotes {
                Err(error) => {
                    view.syncing = false;
                    view.sync_problem = Some(error);
                }
                Ok(to) => match describe_force_push(&sync.plan).filter(|_| sync.push) {
                    None => view.run_sync(sync, to, window, cx),
                    Some((title, message)) => {
                        let spec = DialogSpec::confirm(title, message, "Force push and sync");
                        ask(
                            view,
                            spec.destructive(),
                            window,
                            cx,
                            |view, answer, window, cx| match answer {
                                DialogAnswer::Confirmed(_) => view.run_sync(sync, to, window, cx),
                                _ => view.syncing = false,
                            },
                        );
                    }
                },
            },
        );
        cx.notify();
    }

    fn run_sync(
        &mut self,
        sync: Sync,
        to: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let progress = self.progress.clone();
        self.progress.watch(cx);
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| sync.run(backend, &to, &progress),
            |view, end, window, cx| {
                view.syncing = false;
                if let Submit::Ready(preview) = &mut view.submit {
                    preview.created = end.created;
                }
                if let Some(summary) = &end.summary {
                    cx.emit(SurfaceEvent::toast(ToastKind::Info, summary.clone()));
                }
                view.sync_notice = end.summary;
                view.sync_problem = end.error;
                view.read_pull_requests(window, cx);
                view.changed(window, cx);
            },
        );
    }

    fn edit_preview(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Preview)) {
        if let (Submit::Ready(preview), false) = (&mut self.submit, self.syncing) {
            change(preview);
            cx.notify();
        }
    }

    fn unplaced(&self) -> Vec<String> {
        match (self.stack.value(), self.branches.value()) {
            (Some(s), Some(b)) => rootless_branches(&s.nodes, b, &s.default_branch),
            _ => Vec::new(),
        }
    }

    fn lay_out(&self) -> Vec<Block> {
        let mut out = Vec::new();
        let mut say = |id, text, tone| out.push(Block::Notice(id, text, tone));
        if self.restacking.is_some() {
            let text = format!("Updating stack \u{2014} {}", self.progress.text());
            say("stack-progress", text, Tone::Info);
        }
        if let Some(why) = self.unavailable.as_ref().filter(|_| self.can_submit()) {
            let text = format!("Nothing can be restacked here: {why}");
            say("stack-restack-unavailable", text, Tone::Neutral);
        }
        if let Some(text) = &self.left_out {
            say("stack-left-out", text.clone(), Tone::Neutral);
        }
        if let Some(text) = &self.problem {
            say("stack-problem", text.clone(), Tone::Danger);
        }
        let settled = self
            .moved
            .iter()
            .enumerate()
            .filter(|(_, m)| !m.settled.is_empty());
        out.extend(settled.map(|(at, _)| Block::Settled(at)));
        if let Some(why) = self.stack.error() {
            out.push(Block::LoadFailed(why.to_string()));
        }
        let mut say = |id, text, tone| out.push(Block::Notice(id, text, tone));
        if let Some(why) = self.branches.error() {
            let text = couldnt(
                "read",
                "the branches, so what each one is behind is not known",
                why,
            );
            say("stack-branches-failed", text, Tone::Warn);
        }
        if let Some(text) = self.stack.value().and_then(unresolved_stack_notice) {
            say("stack-unresolved", text, Tone::Warn);
        }
        let branches = self.branches.value().map_or(&[][..], Vec::as_slice);
        let facts = |row: &StackTreeRow| stack_branch_facts(&row.node.branch_name, branches);
        let behind = self
            .rows
            .iter()
            .filter_map(facts)
            .filter(|f| f.behind_base > 0)
            .count();
        if behind > 0 {
            let (branches, are) = (
                plural(behind, "branch", "branches"),
                if behind == 1 { "is" } else { "are" },
            );
            let text = format!(
                "{branches} here {are} behind {}. Updating a branch carries everything stacked above it along; nothing below it moves.",
                self.default_branch()
            );
            say("stack-behind", text, Tone::Warn);
        }
        if !self.rows.is_empty() {
            out.extend((0..self.rows.len()).map(Block::Row));
            out.push(Block::About);
        } else if self.stack.is_loading() {
            out.push(Block::Waiting);
        } else if self.stack.error().is_none() {
            out.push(Block::Nothing);
        }
        if !matches!(self.submit, Submit::Closed) {
            out.push(Block::Submit);
        }
        if !self.unplaced().is_empty() {
            out.push(Block::Unplaced);
        }
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(block) = self.blocks.get(at) else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Notice(id, text, tone) => notice(*id, text.clone(), *tone, &theme).into_any_element(),
            Block::LoadFailed(why) => {
                let retry = button("stack-retry", "Try again", Tone::Neutral, &theme)
                    .on_click(cx.listener(|view, _, window, cx| view.reload(window, cx)));
                failure("stack-failed", "Couldn't load the stack", why, retry, &theme)
                    .into_any_element()
            }
            Block::Settled(at) => self.draw_settled(*at, &theme, cx),
            Block::Row(at) => self.draw_row(*at, &theme, cx),
            Block::About => caption("A branch appears here as a child only while it sits on its parent's current tip. Git records no \u{201c}cut from\u{201d} link, so a branch left behind by a rebase of its parent shows up as its own root, not as a stale child.", &theme).into_any_element(),
            Block::Waiting => loading("stack-loading", "Loading stack hierarchy\u{2026}", &theme, cx).into_any_element(),
            Block::Nothing => empty(
                "stack-empty",
                "No branch sits on another",
                "Every branch here forks straight off the default branch, or below the loaded history. Branches stacked on one another appear as a tree.",
                &theme,
            )
            .into_any_element(),
            Block::Submit => self.draw_preview(&theme, cx),
            Block::Unplaced => self.draw_unplaced(&theme, cx),
        };
        div()
            .px(px(16.))
            .pb(px(8.))
            .child(content)
            .into_any_element()
    }

    fn draw_settled(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(moved) = self.moved.get(at) else {
            return div().into_any_element();
        };
        let open = self.open_settled.contains(&at);
        let id = row_id("stack-settled", at);
        div()
            .child(
                settled_head(id, &moved.settled, Some(&moved.branch), open, theme).on_click(
                    cx.listener(move |view, _, _, cx| {
                        if !view.open_settled.remove(&at) {
                            view.open_settled.insert(at);
                        }
                        cx.notify();
                    }),
                ),
            )
            .when(open, |this| this.child(settled_list(&moved.settled, theme)))
            .into_any_element()
    }

    fn pull_request_chip(
        &self,
        branch: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let context = self.github.value()?;
        let branches = self.branches.value()?;
        let info = branches.iter().find(|b| !b.is_remote && b.name == branch)?;
        let remote = Some(context.remote_name.as_str()).filter(|r| !r.is_empty());
        let scope = BranchScope {
            default_branch: Some(self.default_branch()),
            remote,
        };
        let by = pull_requests_by_head(&context.pull_requests);
        let pr = pull_request_for_branch(&by, info, scope, branches)?;
        Some(self.pr_link(row_id("stack-pr", branch), pr.number, &pr.title, theme, cx))
    }

    fn pr_link(
        &self,
        id: gpui::SharedString,
        number: u64,
        title: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repo = self.repo_path();
        toggle_chip(id, format!("#{number}"), false, theme)
            .tooltip(tip(format!("Open pull request #{number}: {title}")))
            .on_click(cx.listener(move |_, _, _, cx| {
                let repo = repo.clone();
                cx.emit(SurfaceEvent::Go(Destination::PullRequest { repo, number }));
            }))
            .into_any_element()
    }

    fn draw_row(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(at) else {
            return div().into_any_element();
        };
        let (node, name) = (&row.node, row.node.branch_name.clone());
        let branches = self.branches.value().map_or(&[][..], Vec::as_slice);
        let facts = stack_branch_facts(&name, branches);
        let is_current = self.current() == Some(name.as_str());
        let is_root = node.parent_branch_name.is_none() && name == self.default_branch();
        let mut head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(TEXT_TITLE)
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.clone()),
            )
            .when(is_current, |this| {
                this.child(chip("HEAD", Tone::Primary, theme))
            })
            .when(is_root, |this| {
                this.child(chip("ROOT", Tone::Neutral, theme))
            })
            .children(self.pull_request_chip(&name, theme, cx));
        let mut foot = vec![match &node.parent_branch_name {
            Some(parent) => format!("on {parent} +{}", node.commit_count_ahead_of_parent),
            None => "no branch below it".into(),
        }];
        if row.has_children {
            foot.push(format!("carries {} above", node.child_branch_names.len()));
        }
        if let Some(facts) = &facts {
            let base = facts.compared_to.as_deref();
            if facts.behind_base > 0 {
                let why = format!(
                    "{} on {} that this branch does not have",
                    count(facts.behind_base, "commit"),
                    base.unwrap_or("the base")
                );
                let text = format!("{} behind {}", facts.behind_base, base.unwrap_or("base"));
                head = head.child(
                    chip(text, Tone::Warn, theme)
                        .id(row_id("stack-behind", &name))
                        .tooltip(tip(why)),
                );
            }
            head = match &facts.upstream {
                None => head.child(caption("untracked", theme)),
                Some(up) if up.gone => head.child(
                    chip("upstream gone", Tone::Danger, theme)
                        .id(row_id("stack-gone", &name))
                        .tooltip(tip(format!("{} no longer exists on the remote", up.name))),
                ),
                Some(up) if up.ahead + up.behind > 0 => head.child(
                    caption(format!("\u{2191}{} \u{2193}{}", up.ahead, up.behind), theme)
                        .id(row_id("stack-upstream", &name))
                        .tooltip(tip(format!("Against {}", up.name))),
                ),
                Some(_) => head,
            };
            if facts.last_commit_timestamp > 0 {
                let when = relative_time(facts.last_commit_timestamp, now_seconds());
                let by = Some(&facts.last_author).filter(|a| !a.is_empty());
                let by = by.map(|a| format!(" by {a}")).unwrap_or_default();
                foot.push(format!("{when}{by}"));
            }
        }
        let busy = self.busy();
        let mut actions = div().flex().flex_none().items_center().gap(px(6.));
        if let (Some(onto), Some(stack)) = (&node.parent_branch_name, self.stack.value()) {
            let above = has_branches_above(&stack.nodes, &name);
            let label = if self.restacking.as_ref() == Some(&name) {
                "Updating\u{2026}"
            } else if above {
                "Update stack"
            } else {
                "Restack"
            };
            let then = if above {
                ", then what is stacked above it"
            } else {
                ""
            };
            let what = RestackProposal {
                branch: name.clone(),
                onto: onto.clone(),
                fork_point: None,
            };
            actions = actions.child(
                button_if(
                    row_id("stack-restack", &name),
                    label,
                    Tone::Neutral,
                    busy.or(self.unavailable.as_deref()),
                    theme,
                    cx.listener(move |view, _, window, cx| view.restack(what.clone(), window, cx)),
                )
                .when(busy.is_none() && self.unavailable.is_none(), |this| {
                    this.tooltip(tip(format!("Restack {name} onto {onto}{then}")))
                }),
            );
        }
        if !is_current {
            let branch = name.clone();
            actions = actions.child(button_if(
                row_id("stack-checkout", &name),
                "Checkout",
                Tone::Neutral,
                busy,
                theme,
                cx.listener(move |view, _, window, cx| view.checkout(branch.clone(), window, cx)),
            ));
        }
        let ink = if is_current {
            theme.accent
        } else {
            theme.muted
        };
        div()
            .pl(px(20. * row.depth.min(12) as f32))
            .child(
                card(theme)
                    .id(row_id("stack-row", &name))
                    .debug_selector(move || format!("stack-row-{name}"))
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(10.))
                    .p(px(10.))
                    .when(is_current, |this| this.border_color(theme.accent))
                    .child(icon(Icon::GitBranch, px(15.), ink))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(head)
                            .child(caption(foot.join(" \u{b7} "), theme)),
                    )
                    .child(actions),
            )
            .into_any_element()
    }

    fn draw_unplaced(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let names = self.unplaced();
        let about = format!(
            "These local branches met no other branch's tip on their first-parent walk \u{2014} they fork off {} directly, or below the history this scan loaded.",
            self.default_branch()
        );
        let chips = names.iter().map(|name| {
            let branch = name.clone();
            toggle_chip(row_id("stack-unplaced", name), name.clone(), false, theme)
                .tooltip(tip(format!("Checkout {name}")))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.checkout(branch.clone(), window, cx);
                }))
        });
        let chips: Vec<_> = chips.collect();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(heading(format!("On no stack ({})", names.len()), 3, theme))
            .child(caption(about, theme))
            .child(div().flex().flex_wrap().gap(px(6.)).children(chips))
            .into_any_element()
    }

    fn draw_plan_item(
        &self,
        item: &PlanItem,
        field: Option<&Entity<TextField>>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let what = match &item.action {
            SyncAction::Create => chip("create PR", Tone::Primary, theme),
            SyncAction::UpdateBase => {
                let from = item.existing_pr.as_ref().map_or("", |pr| &pr.base_ref);
                let text = format!("retarget {from} \u{2192} {}", item.base_branch);
                chip(text, Tone::Warn, theme)
            }
            SyncAction::InSync => chip("in sync", Tone::Ok, theme),
        };
        let push = item.needs_push.then(|| match item.rewrites {
            Some(_) => chip("force push", Tone::Danger, theme),
            None => chip("push", Tone::Warn, theme),
        });
        let pr = item.existing_pr.as_ref().map(|pr| {
            let id = row_id("stack-plan-pr", &item.branch);
            self.pr_link(id, pr.number, &pr.title, theme, cx)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(8.))
            .bg(theme.bg)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(code(item.branch.clone()))
                    .child(caption(format!("\u{2192} {}", item.base_branch), theme).flex_1())
                    .children(push)
                    .children(pr)
                    .child(what),
            )
            .children(field.cloned())
            .into_any_element()
    }

    fn draw_preview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let head = div()
            .flex()
            .items_center()
            .child(heading("Submit / Sync Stack Preview", 3, theme).flex_1())
            .child(
                icon_button(
                    "stack-submit-close",
                    Icon::X,
                    "Close stack sync preview",
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| view.close_preview(cx))),
            );
        let body = card(theme)
            .id("stack-submit-preview")
            .debug_selector(|| "stack-submit-preview".into())
            .p(px(14.))
            .gap(px(10.))
            .child(head);
        let preview = match &self.submit {
            Submit::Ready(preview) => preview,
            _ => {
                let text = "Reading the open pull requests\u{2026}";
                return body
                    .child(loading("stack-submit-loading", text, theme, cx))
                    .into_any_element();
            }
        };
        if preview.plan.items.is_empty() {
            return body
                .child(caption("No stacked branches to submit.", theme))
                .into_any_element();
        }
        let names: Vec<&str> = preview
            .plan
            .items
            .iter()
            .map(|i| i.branch.as_str())
            .collect();
        let chain = format!(
            "Chain: {} \u{2190} {}",
            preview.plan.root_branch,
            names.join(" \u{2190} ")
        );
        let say = |id: &'static str, text: Option<&String>, tone| {
            text.map(|text| notice(id, text.clone(), tone, theme))
        };
        let rewrites = preview
            .plan
            .items
            .iter()
            .any(|item| item.rewrites.is_some());
        let elsewhere = preview.target.as_ref().filter(|t| t.apart_from_origin);
        let elsewhere = elsewhere.map(|t| format!("This goes to {}, not to origin.", t.repository));
        let progress = self
            .syncing
            .then(|| self.progress.text())
            .filter(|t| !t.is_empty());
        let items: Vec<AnyElement> = preview
            .plan
            .items
            .iter()
            .map(|item| self.draw_plan_item(item, preview.titles.get(&item.branch), theme, cx))
            .collect();
        let choices = div()
            .flex()
            .flex_wrap()
            .gap(px(14.))
            .child(
                checkbox(
                    "stack-push",
                    "Push unpushed branches first",
                    Some(preview.push),
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.edit_preview(cx, |p| p.push = !p.push);
                })),
            )
            .when(rewrites && preview.push, |this| {
                let label = "Force push rewritten branches (replaces their history on the remote)";
                this.child(
                    checkbox("stack-force", label, Some(preview.force), theme).on_click(
                        cx.listener(|view, _, _, cx| view.edit_preview(cx, |p| p.force = !p.force)),
                    ),
                )
            })
            .child(
                checkbox(
                    "stack-draft",
                    "Create new PRs as draft",
                    Some(preview.draft),
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.edit_preview(cx, |p| p.draft = !p.draft);
                })),
            );
        let label = if self.syncing {
            "Syncing stack\u{2026}"
        } else {
            "Execute Stack Sync"
        };
        body.child(code(chain).text_size(TEXT_META).text_color(theme.muted))
            .children(say("stack-submit-read-note", preview.note.as_ref(), Tone::Warn))
            .children(items)
            .child(choices)
            .child(caption("Pull requests are opened and retargeted on GitHub under your account. The stack table in a description is brought up to date; one that lists branches above this chain, or a description without one, is left as it is.", theme))
            .children(say("stack-submit-progress", progress.as_ref(), Tone::Info))
            .children(say("stack-submit-notice", self.sync_notice.as_ref(), Tone::Info))
            .children(self.sync_problem.as_ref().map(|text| {
                notice("stack-submit-problem", "The sync stopped.", Tone::Danger, theme)
                    .aria_description(text.clone())
                    .child(lines(text).w_full())
            }))
            .children(say("stack-submit-target", elsewhere.as_ref(), Tone::Warn))
            .child(
                div().flex().justify_end().gap(px(8.)).child(button_if(
                    "stack-submit-execute",
                    label,
                    Tone::Primary,
                    self.busy(),
                    theme,
                    cx.listener(|view, _, window, cx| view.start_sync(window, cx)),
                )),
            )
            .into_any_element()
    }
}

impl Render for StackView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        self.blocks = self.lay_out();
        let count = self.blocks.len();
        let chain = self
            .stack
            .value()
            .map_or(&[][..], |s| &s.breadcrumb.breadcrumb_chain);
        let wait = self
            .stack
            .is_loading()
            .then_some("The stack is being read.");
        let busy = self.busy().or(wait);
        let nothing = (!self.can_submit()).then_some("No branch sits on another.");
        surface("stack", "Stack", &theme)
            .track_focus(&self.focus)
            .child(
                toolbar(&theme)
                    .child(icon(Icon::Layers, px(16.), theme.accent))
                    .child(heading("Stack", 2, &theme))
                    .child(
                        caption(
                            "which branch is built on which, and what an update would move",
                            &theme,
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                    )
                    .child(button_if(
                        "stack-submit",
                        "Submit / Sync Stack",
                        Tone::Primary,
                        busy.or(nothing),
                        &theme,
                        cx.listener(|view, _, window, cx| view.open_preview(window, cx)),
                    ))
                    .child(button_if(
                        "stack-restack-onto",
                        "Restack onto\u{2026}",
                        Tone::Neutral,
                        busy.or(self.unavailable.as_deref()),
                        &theme,
                        cx.listener(|view, _, window, cx| view.ask_proposal(window, cx)),
                    ))
                    .child(button_if(
                        "stack-refresh",
                        "Refresh",
                        Tone::Neutral,
                        busy,
                        &theme,
                        cx.listener(|view, _, window, cx| view.reload(window, cx)),
                    )),
            )
            .when(chain.len() > 1, |this| {
                let chain = code(chain.join(" \u{203a} ")).text_size(TEXT_META);
                this.child(chain.px(px(16.)).text_color(theme.muted))
            })
            .child(div().h(px(8.)).flex_none())
            .child(self.page.draw(count, cx, Self::draw_block))
            .children(self.asking.dialog())
    }
}

#[cfg(test)]
impl StackView {
    /// Scrolls to the last block, where the preview is.
    pub(super) fn show_end(&self) {
        self.page.show(self.blocks.len().saturating_sub(1));
    }
}
