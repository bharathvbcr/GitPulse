// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Landing several worktrees together, and the branches stacked on them.

use std::collections::HashSet;

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, Window};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, chip, code, heading, loading, notice, row_id, segment,
    segments, switch, tip, Tone,
};
use waylode_gpui_views::kit::{DialogAnswer, DialogSpec, Load, SurfaceEvent, Theme, ToastKind};

use super::model::{
    batch_sentence, can_land, merge_lanes, outcome_telemetry, review_queue, TrainWatch,
};
use super::view::{Settings, WorktreeEvent, WorktreesView};
use crate::restack::{
    branches_moved, can_restack, describe_left_out, describe_plans, describe_restacks,
    describe_undo, has_new_tip, mark_restacked, mode_explained, restacks_to_show, run_restacks,
    settled_by_rule, status_label, status_tone,
};
use crate::text::{count, failure as couldnt, head, with_unseen_shown};
use crate::ui::{ask, button_if, on_press, run, settled_head, settled_list};
use crate::wire::{
    AutoResolvedFile, MergeQueuePlanReport, PostLandRestackMode, PostLandRestackStep,
    RestackRecord, StackRestackPlan, WorktreeInfo, WorktreeMergeBatchResult,
};

pub(super) struct Landing {
    pub selected: HashSet<String>,
    remove: bool,
    verify: bool,
    plan: Load<MergeQueuePlanReport>,
    plan_turn: Turn,
    /// Pressed once; the next press lands.
    confirm: bool,
    pub busy: bool,
    pub result: Option<WorktreeMergeBatchResult>,
    pub train: TrainWatch,
    /// The person's own settings, for every repository. `None` until read.
    mode: Option<PostLandRestackMode>,
    mode_busy: bool,
    mode_problem: Option<String>,
    rules: Option<bool>,
    /// Why what is saved has no effect in this run.
    rules_unavailable: Option<String>,
    rules_busy: bool,
    rules_problem: Option<String>,
    records: Vec<RestackRecord>,
    records_problem: Option<String>,
    unavailable: Option<String>,
    /// The branch or the record that is being worked on.
    restacking: Option<String>,
    restack_problem: Option<String>,
    left_out: Option<String>,
    open_lists: HashSet<String>,
}

impl Default for Landing {
    fn default() -> Self {
        Self {
            selected: HashSet::new(),
            remove: true,
            verify: true,
            plan: Load::Idle,
            plan_turn: Turn::default(),
            confirm: false,
            busy: false,
            result: None,
            train: TrainWatch::default(),
            mode: None,
            mode_busy: false,
            mode_problem: None,
            rules: None,
            rules_unavailable: None,
            rules_busy: false,
            rules_problem: None,
            records: Vec::new(),
            records_problem: None,
            unavailable: None,
            restacking: None,
            restack_problem: None,
            left_out: None,
            open_lists: HashSet::new(),
        }
    }
}

impl Landing {
    pub fn settings(&mut self, settings: Settings) {
        self.records_problem = None;
        match settings.config {
            Ok(view) => {
                self.mode = Some(view.config.land_queue.post_land_restack);
                self.rules = Some(view.config.land_queue.auto_resolve_conflicts);
                self.rules_unavailable = view.auto_resolve_unavailable;
            }
            Err(error) => self.mode_problem = Some(couldnt("read", "these settings", &error)),
        }
        match settings.records {
            Ok(records) => self.records = records,
            Err(error) => self.records_problem = Some(couldnt("read", "earlier restacks", &error)),
        }
        self.unavailable = settings.unavailable;
        if let Some(train) = settings.train {
            self.train.answer(train);
        }
    }

    /// What was selected may have changed or gone since; then the press and the
    /// plan are no longer about it.
    pub fn forget_stale(&mut self, list: &[WorktreeInfo]) {
        let had = self.selected.len();
        self.selected
            .retain(|path| list.iter().any(|wt| &wt.path == path && can_land(wt)));
        if self.selected.len() != had {
            self.drop_plan();
        }
    }

    fn drop_plan(&mut self) {
        self.confirm = false;
        self.plan_turn.next();
        self.plan = Load::Idle;
    }

    pub fn shows_train(&self) -> bool {
        let train = self.train.shown();
        train.is_some_and(|t| t.active || !t.slots.is_empty() || t.governor_clamp_reason.is_some())
    }

    pub fn shows_plan(&self) -> bool {
        !matches!(self.plan, Load::Idle)
    }

    pub fn has_notes(&self) -> bool {
        self.restack_problem.is_some() || self.left_out.is_some() || self.records_problem.is_some()
    }

    pub fn earlier(&self) -> Vec<&RestackRecord> {
        let shown = self
            .result
            .as_ref()
            .and_then(|result| result.restack_id.as_deref());
        restacks_to_show(&self.records, shown)
    }
}

impl WorktreesView {
    pub(super) fn select_lane(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.land.busy {
            return;
        }
        if !self.land.selected.remove(path) {
            self.land.selected.insert(path.to_string());
        }
        self.land.drop_plan();
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let all: HashSet<String> = self
            .list()
            .iter()
            .filter(|wt| can_land(wt))
            .map(|wt| wt.path.clone())
            .collect();
        self.land.selected = if self.land.selected == all {
            HashSet::new()
        } else {
            all
        };
        self.land.drop_plan();
        cx.notify();
    }

    fn preview_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lanes = merge_lanes(self.list(), &self.land.selected, self.land.verify);
        if self.land.busy || lanes.is_empty() {
            return;
        }
        let targets: Vec<String> = lanes.into_iter().map(|lane| lane.branch).collect();
        let turn = self.land.plan_turn.next();
        self.land.plan.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.worktree_merge_queue_plan(&repo, None, &targets, None),
            move |view, plan, _, _| {
                if view.land.plan_turn.is_current(turn) {
                    view.land.plan.finish(plan);
                }
            },
        );
        cx.notify();
    }

    fn land(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.land.busy || self.land.selected.is_empty() {
            return;
        }
        if !self.land.confirm {
            self.land.confirm = true;
            if matches!(self.land.plan, Load::Idle) {
                self.preview_plan(window, cx);
            }
            return cx.notify();
        }
        let lanes = merge_lanes(self.list(), &self.land.selected, self.land.verify);
        self.land.drop_plan();
        if lanes.is_empty() {
            return cx.notify();
        }
        self.land.busy = true;
        self.land.result = None;
        self.problem = None;
        let (repo, remove) = (self.host.repo.clone(), self.land.remove);
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.worktree_merge_batch(&repo, None, &lanes, Some(remove)),
            |view, done, window, cx| {
                view.land.busy = false;
                match done {
                    Ok(done) => view.landed(done, cx),
                    Err(error) => view.failed(couldnt("land", "the worktrees", &error), cx),
                }
                // One that stopped half-way can have landed some of them.
                view.changed(window, cx);
            },
        );
        cx.notify();
    }

    fn landed(&mut self, done: WorktreeMergeBatchResult, cx: &mut Context<Self>) {
        for out in done.outcomes.iter().filter(|out| out.worktree_removed) {
            if let Some(path) = &out.worktree_path {
                cx.emit(WorktreeEvent::Gone(path.into()));
            }
        }
        let (text, all) = batch_sentence(&done.outcomes, &done.target_branch);
        cx.emit(SurfaceEvent::toast(
            if all {
                ToastKind::Success
            } else {
                ToastKind::Warning
            },
            text,
        ));
        self.land.selected.clear();
        self.land.open_lists.clear();
        self.land.restack_problem = None;
        self.land.result = Some(done);
    }

    fn save_mode(
        &mut self,
        mode: PostLandRestackMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.land.mode_busy || self.land.mode == Some(mode) {
            return;
        }
        self.land.mode_busy = true;
        self.land.mode_problem = None;
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.set_post_land_restack(mode),
            |view, saved, window, cx| {
                view.land.mode_busy = false;
                match saved {
                    Ok(mode) => {
                        view.land.mode = Some(mode);
                        view.reload(window, cx);
                    }
                    Err(error) => {
                        view.land.mode_problem = Some(couldnt("save", "the setting", &error))
                    }
                }
            },
        );
        cx.notify();
    }

    /// The switch shows what is saved: turning it on can be declined.
    fn save_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(on) = self.land.rules.filter(|_| !self.land.rules_busy) else {
            return;
        };
        self.land.rules_busy = true;
        self.land.rules_problem = None;
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.set_auto_resolve_conflicts(!on),
            |view, saved, _, _| {
                view.land.rules_busy = false;
                match saved {
                    Ok(on) => view.land.rules = Some(on),
                    Err(error) => {
                        view.land.rules_problem = Some(couldnt("save", "the setting", &error))
                    }
                }
            },
        );
        cx.notify();
    }

    fn restack(&mut self, step: PostLandRestackStep, window: &mut Window, cx: &mut Context<Self>) {
        if self.land.restacking.is_some() || self.land.unavailable.is_some() {
            return;
        }
        self.land.restacking = Some(step.branch.clone());
        self.land.restack_problem = None;
        self.land.left_out = None;
        let repo = self.host.repo.clone();
        let asked = step.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                backend.plan_restack(
                    &repo,
                    &asked.branch,
                    &asked.onto,
                    Some(&asked.fork_point),
                    false,
                )
            },
            move |view, plans, window, cx| match plans {
                Ok(plans) => view.ask_restack(step, plans, window, cx),
                Err(error) => view.restack_failed(&step.branch, &error, window, cx),
            },
        );
        cx.notify();
    }

    fn restack_failed(
        &mut self,
        branch: &str,
        why: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.land.restacking = None;
        let what = with_unseen_shown(&format!("Couldn't restack {branch}: {why}"));
        self.land.restack_problem = Some(what);
        // It can fail after branches moved, and the rows have to show that.
        self.changed(window, cx);
    }

    fn ask_restack(
        &mut self,
        step: PostLandRestackStep,
        plans: Vec<StackRestackPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let moves = branches_moved(&plans);
        if moves == 0 {
            return self.restack_now(step, plans, window, cx);
        }
        let mut message = describe_plans(&plans);
        if let Some(note) = &step.note {
            message += &format!(
                "\n\n{}.",
                with_unseen_shown(&format!("{}: {note}", step.branch))
            );
        }
        let yes = if moves == 1 {
            "Restack".into()
        } else {
            format!("Restack {moves} branches")
        };
        let spec = DialogSpec::confirm("Restack branch", message, yes);
        ask(
            self,
            spec,
            window,
            cx,
            |view, answer, window, cx| match answer {
                DialogAnswer::Confirmed(_) => view.restack_now(step, plans, window, cx),
                _ => view.land.restacking = None,
            },
        );
    }

    fn restack_now(
        &mut self,
        step: PostLandRestackStep,
        plans: Vec<StackRestackPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let ran = run_restacks(&plans, |plan, agreed| {
                    backend
                        .restack(&repo, &plan.branch, &plan.onto, &agreed)
                        .map(|done| done.output)
                });
                (plans, ran)
            },
            move |view, (plans, ran), window, cx| {
                if ran.failure.is_some() {
                    let told = describe_restacks(&plans, &ran);
                    return view.restack_failed(&step.branch, &told, window, cx);
                }
                view.land.restacking = None;
                let told = describe_restacks(&[], &ran);
                let whole = ran.done.iter().all(|one| one.note.is_none());
                let kind = if whole {
                    ToastKind::Success
                } else {
                    ToastKind::Warning
                };
                cx.emit(SurfaceEvent::toast(kind, told));
                if let Some(result) = &mut view.land.result {
                    mark_restacked(&mut result.restack_steps, &step.branch);
                }
                let left: Vec<_> = ran.done.into_iter().flat_map(|one| one.left_out).collect();
                view.land.left_out = describe_left_out(&left);
                view.changed(window, cx);
            },
        );
        cx.notify();
    }

    fn undo_restack(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.land.restacking.is_some() {
            return;
        }
        self.land.restacking = Some(id.clone());
        self.land.restack_problem = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                backend
                    .undo_post_land_restack(&repo, &id)
                    .map(|done| (id, done.output))
            },
            |view, done, window, cx| {
                view.land.restacking = None;
                let (id, record) = match done {
                    Ok(done) => done,
                    Err(error) => {
                        view.land.restack_problem = Some(couldnt("undo", "the restack", &error));
                        return view.changed(window, cx);
                    }
                };
                let (text, look) = describe_undo(Some(&record));
                let kind = if look {
                    ToastKind::Warning
                } else {
                    ToastKind::Success
                };
                cx.emit(SurfaceEvent::toast(kind, text.clone()));
                view.land.left_out = look.then_some(text);
                let result = view.land.result.as_mut();
                if let Some(result) = result.filter(|r| r.restack_id.as_ref() == Some(&id)) {
                    result.restack_steps = record.steps;
                    result.restack_id = (!record.undone).then_some(id);
                }
                view.changed(window, cx);
            },
        );
        cx.notify();
    }

    fn dismiss_restack(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.land.restacking.is_some() {
            return;
        }
        self.land.restacking = Some(id.clone());
        self.land.restack_problem = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.acknowledge_post_land_restack(&repo, &id),
            |view, done, window, cx| {
                view.land.restacking = None;
                match done {
                    Ok(()) => view.reload(window, cx),
                    Err(error) => {
                        view.land.restack_problem = Some(couldnt("dismiss", "the restack", &error));
                    }
                }
            },
        );
        cx.notify();
    }

    fn draw_settled(
        &self,
        key: String,
        files: &[AutoResolvedFile],
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if files.is_empty() {
            return None;
        }
        let open = self.land.open_lists.contains(&key);
        let id = row_id("worktrees-settled", &key);
        let press = on_press(cx, move |view: &mut Self, _, _, cx| {
            if !view.land.open_lists.remove(&key) {
                view.land.open_lists.insert(key.clone());
            }
            cx.notify();
        });
        let list = div()
            .flex()
            .flex_col()
            .child(settled_head(id, files, None, open, theme).on_click(press))
            .children(open.then(|| settled_list(files, theme)));
        Some(list.into_any_element())
    }

    fn draw_queue_land(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let land = &self.land;
        let eligible = self.list().iter().filter(|wt| can_land(wt)).count();
        let chosen = land.selected.len();
        let busy = land.busy.then_some("Worktrees are being landed.");
        let none = (chosen == 0).then_some("Select a clean worktree first.");
        let planning = land.plan.is_loading().then_some("The plan is being made.");
        let all = if chosen == eligible {
            "Clear queue".to_string()
        } else {
            format!("Select {eligible} clean")
        };
        let go = if land.busy {
            "Landing\u{2026}".to_string()
        } else if land.confirm {
            format!("Confirm Land ({chosen})")
        } else {
            format!("Land Queue ({chosen})")
        };
        let tone = if land.confirm {
            Tone::Danger
        } else {
            Tone::Primary
        };
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(button_if(
                "worktrees-select-all",
                all,
                Tone::Neutral,
                busy,
                theme,
                cx.listener(|view, _, _, cx| view.select_all(cx)),
            ))
            .child(div().flex_1())
            .child(button_if(
                "worktrees-land-plan",
                if land.plan.is_loading() {
                    "Planning\u{2026}"
                } else {
                    "Preview plan"
                },
                Tone::Neutral,
                busy.or(planning).or(none),
                theme,
                cx.listener(|view, _, window, cx| view.preview_plan(window, cx)),
            ))
            .child(button_if(
                "worktrees-land",
                go,
                tone,
                busy.or(none),
                theme,
                cx.listener(|view, _, window, cx| view.land(window, cx)),
            ));
        let confirm = land.confirm.then(|| {
            let n = count(chosen, "selected branch").replace("branchs", "branches");
            let text = format!("Click Confirm Land once more to batch-merge {n}.");
            notice("worktrees-land-confirm", text, Tone::Warn, theme)
        });
        // What was agreed to is what runs: a changed choice asks again.
        let checks = div()
            .flex()
            .flex_wrap()
            .gap(px(14.))
            .child(
                checkbox(
                    "worktrees-verify",
                    "Verify in scratch",
                    Some(land.verify),
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.land.verify = !view.land.verify;
                    view.land.confirm = false;
                    cx.notify();
                })),
            )
            .child(
                checkbox(
                    "worktrees-remove-after",
                    "Remove worktrees after land",
                    Some(land.remove),
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.land.remove = !view.land.remove;
                    view.land.confirm = false;
                    cx.notify();
                })),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(buttons)
            .children(confirm)
            .child(checks)
            .child(self.draw_mode(theme, cx))
            .into_any_element()
    }

    fn draw_mode(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let land = &self.land;
        let modes = [
            ("off", "Off", PostLandRestackMode::Off),
            ("suggest", "Suggest", PostLandRestackMode::Suggest),
            ("auto", "Automatic", PostLandRestackMode::Auto),
        ];
        let label = "Stacked branches after a landing";
        let mut picks = segments("worktrees-restack-mode", label, theme);
        for (id, name, mode) in modes {
            let on = land.mode == Some(mode);
            let one = segment(row_id("worktrees-restack", id), name, on, theme);
            picks = picks.child(one.when(land.mode.is_some() && !land.mode_busy, |this| {
                this.on_click(
                    cx.listener(move |view, _, window, cx| view.save_mode(mode, window, cx)),
                )
            }));
        }
        let here = land
            .train
            .shown()
            .map_or("", |train| train.post_land_restack_mode.as_str());
        let name = |mode: PostLandRestackMode| match mode {
            PostLandRestackMode::Off => "off",
            PostLandRestackMode::Suggest => "suggest",
            PostLandRestackMode::Auto => "auto",
        };
        let about = land.mode.map(|mode| {
            format!(
                "Your setting for every repository. {}",
                mode_explained(mode)
            )
        });
        let lowered = land
            .mode
            .filter(|mode| !here.is_empty() && here != name(*mode));
        let lowered = lowered.map(|_| {
            let text = format!("Here it is lowered to \u{201c}{here}\u{201d}.");
            notice("worktrees-restack-lowered", text, Tone::Warn, theme)
        });
        let why = land
            .unavailable
            .as_ref()
            .filter(|_| land.mode != Some(PostLandRestackMode::Off));
        let why = why.map(|why| {
            let text = format!("Nothing can be restacked here: {why}");
            notice("worktrees-restack-unavailable", text, Tone::Warn, theme)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(caption(label, theme))
                    .child(picks),
            )
            .children(about.map(|about| caption(about, theme)))
            .children(lowered)
            .children(why)
            .children(land.mode_problem.as_ref().map(|text| {
                notice(
                    "worktrees-restack-setting-failed",
                    text.clone(),
                    Tone::Danger,
                    theme,
                )
            }))
            .into_any_element()
    }

    pub(super) fn draw_queue(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let list = self.list();
        let queue = review_queue(list);
        let at = self.review_position(&queue);
        let review = (!queue.is_empty()).then(|| {
            let at = at.map(|at| format!("{}/", at + 1)).unwrap_or_default();
            let text = format!("Review queue: {at}{} to review", queue.len());
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().flex_1().child(text))
                .child(
                    button("worktree-queue-prev", "Previous", Tone::Neutral, theme)
                        .tooltip(tip("Previous worktree to review ([ l)"))
                        .on_click(cx.listener(|view, _, window, cx| view.step(false, window, cx))),
                )
                .child(
                    button("worktree-queue-next", "Next", Tone::Neutral, theme)
                        .tooltip(tip("Next worktree to review (] l)"))
                        .on_click(cx.listener(|view, _, window, cx| view.step(true, window, cx))),
                )
        });
        let lands = list.iter().any(can_land);
        card(theme)
            .id("worktrees-queue")
            .debug_selector(|| "worktrees-queue".into())
            .p(px(12.))
            .gap(px(8.))
            .children(review)
            .children(lands.then(|| self.draw_queue_land(theme, cx)))
            .into_any_element()
    }

    pub(super) fn draw_train(&self, theme: &Theme) -> AnyElement {
        let Some(train) = self.land.train.shown() else {
            return div().into_any_element();
        };
        let counts = format!(
            "hits {}  inv {}  bisect {}  cache {}  cas {}",
            train.speculative_train_hits,
            train.train_invalidations,
            train.bisection_steps,
            train.tree_verify_cache_hits,
            train.cas_attempts
        );
        let slots = train.slots.iter().map(|slot| {
            div()
                .flex()
                .gap(px(8.))
                .child(
                    code(format!(
                        "Slot {}: {}",
                        slot.slot_index,
                        slot.branches.join(", ")
                    ))
                    .flex_1()
                    .min_w_0(),
                )
                .child(caption(slot.state.clone(), theme))
        });
        card(theme)
            .id("worktrees-train")
            .debug_selector(|| "worktrees-train".into())
            .role(gpui::Role::Status)
            .aria_label(format!("Merge train: {}", train.transition))
            .p(px(12.))
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(heading("Merge train", 3, theme).flex_1())
                    .child(code(train.transition.clone()))
                    .child(caption(
                        format!("depth {}/{}", train.effective_depth, train.configured_depth),
                        theme,
                    )),
            )
            .children(
                train
                    .governor_clamp_reason
                    .as_ref()
                    .map(|why| notice("worktrees-train-clamp", why.clone(), Tone::Warn, theme)),
            )
            .child(code(counts).text_size(TEXT_META).text_color(theme.muted))
            .children(slots)
            .into_any_element()
    }

    pub(super) fn draw_plan(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let body = card(theme)
            .id("worktrees-plan")
            .debug_selector(|| "worktrees-plan".into())
            .p(px(12.))
            .gap(px(4.));
        if let Some(why) = self.land.plan.error() {
            let text = couldnt("plan", "the merge order", why);
            return body
                .child(notice("worktrees-plan-failed", text, Tone::Danger, theme))
                .into_any_element();
        }
        let Some(plan) = self
            .land
            .plan
            .value()
            .filter(|_| !self.land.plan.is_loading())
        else {
            let wait = loading(
                "worktrees-plan-loading",
                "Planning merge order\u{2026}",
                theme,
                cx,
            );
            return body.child(wait).into_any_element();
        };
        let (word, tone) = match plan.has_conflicts {
            Some(true) => ("Conflicts predicted", Tone::Danger),
            Some(false) => ("Clean plan", Tone::Ok),
            None => ("Not fully checked", Tone::Warn),
        };
        let order = (!plan.recommended_order.is_empty()).then(|| {
            caption(
                format!("Order: {}", plan.recommended_order.join(" \u{2192} ")),
                theme,
            )
        });
        let batches = plan.compatible_batches.iter().map(|batch| {
            caption(
                format!(
                    "Batch {}: {}",
                    batch.batch_index + 1,
                    batch.targets.join(", ")
                ),
                theme,
            )
        });
        let cut = plan.truncated.then(|| {
            let text = format!(
                "Only {} of {} were looked at.",
                plan.targets_analyzed,
                count(plan.targets_requested, "branch").replace("branchs", "branches")
            );
            notice("worktrees-plan-cut", text, Tone::Warn, theme)
        });
        body.child(
            div()
                .flex()
                .child(heading("Merge plan", 3, theme).flex_1())
                .child(chip(word, tone, theme)),
        )
        .children(
            plan.degraded_reason
                .as_ref()
                .map(|why| notice("worktrees-plan-degraded", why.clone(), Tone::Warn, theme)),
        )
        .children(cut)
        .children(order)
        .children(batches)
        .into_any_element()
    }

    pub(super) fn draw_result(&self, theme: &Theme) -> AnyElement {
        let Some(result) = &self.land.result else {
            return div().into_any_element();
        };
        let order = if result.plan_applied {
            "Planned order applied"
        } else {
            "FIFO order"
        };
        let warn = |id: &'static str, why: &Option<String>| {
            why.as_ref()
                .map(|why| notice(id, why.clone(), Tone::Warn, theme))
        };
        div()
            .id("worktrees-result")
            .debug_selector(|| "worktrees-result".into())
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(heading(
                format!("Landed into {}", result.target_branch),
                3,
                theme,
            ))
            .child(caption(order, theme))
            .children(warn(
                "worktrees-result-degraded",
                &result.plan_degraded_reason,
            ))
            .children(warn(
                "worktrees-result-clamp",
                &result.governor_clamp_reason,
            ))
            .into_any_element()
    }

    pub(super) fn draw_outcome(
        &self,
        at: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let result = self.land.result.as_ref();
        let Some((result, out)) = result.and_then(|r| Some((r, r.outcomes.get(at)?))) else {
            return div().into_any_element();
        };
        let (word, tone) = match (out.ok, out.already_landed) {
            (true, true) => ("already landed", Tone::Ok),
            (true, false) => ("landed", Tone::Ok),
            _ => (out.error_code.as_deref().unwrap_or("held"), Tone::Danger),
        };
        let mut said: Vec<(&'static str, String, Tone)> = Vec::new();
        if out.ok {
            if let Some(text) = settled_by_rule(&out.auto_resolved) {
                said.push(("settled", text, Tone::Warn));
            }
            said.extend(out.scan_note.clone().map(|note| ("scan", note, Tone::Warn)));
            said.extend(
                out.checkout_note
                    .clone()
                    .map(|note| ("checkout", note, Tone::Info)),
            );
            if let (false, Some(why)) = (out.worktree_removed, &out.removal_error) {
                said.push((
                    "kept",
                    format!("Landed; the worktree was kept: {why}"),
                    Tone::Neutral,
                ));
            }
            if let Some(why) = &out.branch_error {
                let did = if out.branch_deleted {
                    "the branch was deleted"
                } else {
                    "the branch was kept"
                };
                said.push(("branch", format!("Landed; {did}: {why}"), Tone::Neutral));
            }
        } else if let Some(error) = &out.error {
            said.push(("error", error.clone(), Tone::Danger));
        }
        if out.plan_degraded_reason != result.plan_degraded_reason {
            said.extend(
                out.plan_degraded_reason
                    .clone()
                    .map(|why| ("degraded", why, Tone::Warn)),
            );
        }
        let said = said.into_iter().map(|(what, text, tone)| {
            notice(
                row_id("worktrees-outcome", format!("{}-{what}", out.branch)),
                text,
                tone,
                theme,
            )
        });
        let paths = (!out.ok && !out.conflict_paths.is_empty()).then(|| {
            caption(
                format!(
                    "Conflicts in {}",
                    with_unseen_shown(&out.conflict_paths.join(", "))
                ),
                theme,
            )
        });
        let resolve = out
            .proposal_ref
            .clone()
            .filter(|_| !out.ok)
            .map(|proposal| {
                button(
                    row_id("worktrees-resolve", &out.branch),
                    "Resolve proposal",
                    Tone::Neutral,
                    theme,
                )
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(WorktreeEvent::OpenProposal(proposal.clone()));
                }))
            });
        let batch = out
            .plan_batch_index
            .map(|at| caption(format!("B{}", at + 1), theme));
        card(theme)
            .id(row_id("worktrees-outcome", &out.branch))
            .p(px(10.))
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(code(out.branch.clone()).flex_1().min_w_0().truncate())
                    .children(batch)
                    .child(chip(word.to_string(), tone, theme))
                    .children(resolve),
            )
            .children(outcome_telemetry(out).map(|text| caption(text, theme)))
            .children(said)
            .children(paths)
            .children(
                self.draw_settled(
                    format!("outcome-{}", out.branch),
                    &out.auto_resolved,
                    theme,
                    cx,
                )
                .filter(|_| out.ok),
            )
            .into_any_element()
    }

    /// `by_hand` offers a button on each step that can be done now.
    fn draw_steps(
        &self,
        key: &str,
        steps: &[PostLandRestackStep],
        by_hand: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let land = &self.land;
        let busy = land.restacking.is_some().then_some("A restack is running.");
        let blocked = busy.or(land.unavailable.as_deref());
        let mut out = Vec::new();
        for step in steps {
            let went = step
                .new_tip
                .as_ref()
                .filter(|tip| **tip != step.old_tip)
                .map(|new| {
                    caption(
                        format!("{} \u{2192} {}", head(&step.old_tip, 8), head(new, 8)),
                        theme,
                    )
                    .id(row_id("restack-went", format!("{key}-{}", step.branch)))
                    .tooltip(tip(format!("{} \u{2192} {new}", step.old_tip)))
                });
            let press = (by_hand && can_restack(step, steps)).then(|| {
                let running = land.restacking.as_ref() == Some(&step.branch);
                let what = step.clone();
                button_if(
                    row_id("restack-step", &step.branch),
                    if running {
                        "Restacking\u{2026}"
                    } else {
                        "Restack"
                    },
                    Tone::Neutral,
                    blocked,
                    theme,
                    on_press(cx, move |view: &mut Self, _, window, cx| {
                        view.restack(what.clone(), window, cx)
                    }),
                )
                .aria_description(with_unseen_shown(&format!(
                    "{} onto {}",
                    step.branch, step.onto
                )))
            });
            let name = with_unseen_shown(&format!("{} \u{2192} {}", step.branch, step.onto));
            let row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(code(name).flex_1().min_w_0())
                .children(went)
                .child(chip(
                    status_label(step.status),
                    status_tone(step.status),
                    theme,
                ))
                .children(press);
            out.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(row)
                    .children(
                        step.note
                            .as_ref()
                            .map(|note| caption(with_unseen_shown(note), theme)),
                    )
                    .children(self.draw_settled(
                        format!("{key}-{}", step.branch),
                        &step.settled,
                        theme,
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        out
    }

    fn undo_button(&self, id: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.land.restacking.as_deref();
        let label = if busy == Some(id) {
            "Undoing\u{2026}"
        } else {
            "Undo restack"
        };
        let what = id.to_string();
        button_if(
            row_id("worktrees-undo", id),
            label,
            Tone::Neutral,
            busy.map(|_| "A restack is running."),
            theme,
            cx.listener(move |view, _, window, cx| view.undo_restack(what.clone(), window, cx)),
        )
        .into_any_element()
    }

    pub(super) fn draw_restacks(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(result) = &self.land.result else {
            return div().into_any_element();
        };
        let undo = result
            .restack_id
            .as_ref()
            .map(|id| self.undo_button(id, theme, cx));
        div()
            .id("worktrees-restacks")
            .debug_selector(|| "worktrees-restacks".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(heading("Stacked branches", 3, theme).flex_1())
                    .children(undo),
            )
            .children(
                result
                    .restack_note
                    .as_ref()
                    .map(|note| notice("worktrees-restack-note", note.clone(), Tone::Warn, theme)),
            )
            .children(self.draw_steps("landed", &result.restack_steps, true, theme, cx))
            .into_any_element()
    }

    pub(super) fn draw_merged(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(merged) = &self.merged else {
            return div().into_any_element();
        };
        let settled = settled_by_rule(&merged.files).unwrap_or_default();
        let text = with_unseen_shown(&format!(
            "Merged {} into {}. ",
            merged.branch, merged.target
        ));
        div()
            .id("worktrees-merged")
            .debug_selector(|| "worktrees-merged".into())
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(notice(
                "worktrees-merged-note",
                text + &settled,
                Tone::Warn,
                theme,
            ))
            .child(
                settled_head(
                    "worktrees-merged-files",
                    &merged.files,
                    None,
                    merged.open,
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    if let Some(merged) = &mut view.merged {
                        merged.open = !merged.open;
                    }
                    cx.notify();
                })),
            )
            .children(merged.open.then(|| settled_list(&merged.files, theme)))
            .into_any_element()
    }

    pub(super) fn draw_rules(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let land = &self.land;
        let about = "When you merge or restack one branch, in every repository. Covers imports, manifest keys and lockfile packages both sides added, and edits to separate functions. Waylode names each file afterwards, and runs the repository's checks before such a merge, not before a restack. Landing several together always tries these rules, and checks the result.";
        let on = land.rules == Some(true);
        let known = land.rules.is_some() && !land.rules_busy;
        let toggle = switch(
            "worktrees-rules",
            "Settle simple conflicts by rule",
            on,
            theme,
        )
        .when_else(
            known,
            |this| this.on_click(cx.listener(|view, _, window, cx| view.save_rules(window, cx))),
            |this| this.opacity(0.5),
        );
        let without = land.rules_unavailable.as_ref().map(|why| {
            let now = if on {
                "On, but without effect now. "
            } else {
                ""
            };
            notice(
                "worktrees-rules-unavailable",
                format!("{now}{why}."),
                Tone::Warn,
                theme,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().flex().child(toggle))
            .child(caption(about, theme))
            .children(without)
            .children(
                land.rules_problem.as_ref().map(|text| {
                    notice("worktrees-rules-failed", text.clone(), Tone::Danger, theme)
                }),
            )
            .into_any_element()
    }

    pub(super) fn draw_restack_notes(&self, theme: &Theme) -> AnyElement {
        let land = &self.land;
        let say = |id: &'static str, text: &Option<String>, tone| {
            text.as_ref()
                .map(|text| notice(id, text.clone(), tone, theme))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(say(
                "worktrees-restack-error",
                &land.restack_problem,
                Tone::Danger,
            ))
            .children(say(
                "worktrees-restack-left-out",
                &land.left_out,
                Tone::Neutral,
            ))
            .children(say(
                "worktrees-restack-records",
                &land.records_problem,
                Tone::Warn,
            ))
            .into_any_element()
    }

    pub(super) fn draw_earlier(
        &self,
        at: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let earlier = self.land.earlier();
        let Some(record) = earlier.get(at) else {
            return div().into_any_element();
        };
        let text = if record.interrupted {
            format!(
                "Waylode stopped while restacking onto {}. Nothing was continued.",
                record.target_branch
            )
        } else {
            let how = if record.by_hand { "" } else { "automatic " };
            format!("Last {how}restack, onto {}", record.target_branch)
        };
        let ink = if record.interrupted {
            theme.warn
        } else {
            theme.text
        };
        let undo = has_new_tip(record).then(|| self.undo_button(&record.id, theme, cx));
        let keep = record.interrupted.then(|| {
            let id = record.id.clone();
            button_if(
                row_id("worktrees-keep", &record.id),
                "Keep as it is",
                Tone::Neutral,
                self.land
                    .restacking
                    .as_ref()
                    .map(|_| "A restack is running."),
                theme,
                cx.listener(move |view, _, window, cx| {
                    view.dismiss_restack(id.clone(), window, cx)
                }),
            )
        });
        card(theme)
            .id(row_id("worktrees-earlier", &record.id))
            .p(px(10.))
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ink)
                            .child(text),
                    )
                    .children(undo)
                    .children(keep),
            )
            .children(self.draw_steps(&record.id, &record.steps, false, theme, cx))
            .child(caption(
                format!("The old commits are kept in {}.", record.snapshot_ref),
                theme,
            ))
            .into_any_element()
    }
}
