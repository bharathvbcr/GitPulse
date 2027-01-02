// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The merge queue: duplicates among the open pull requests, a dry run of
//! merging them in order, and that plan carried out once a person approved it.

use std::rc::Rc;

use gpui::{div, prelude::*, px, Context, Div, Entity, EventEmitter, Subscription, Window};
use waylode_gpui_views::kit::format::short_hash;
use waylode_gpui_views::kit::widgets::{caption, checkbox, chip, notice, tip, Tone};
use waylode_gpui_views::kit::{Load, TextField, Theme};

use super::desk::{
    field_text, hear, pick, press, problem_notice, select, Desk, Link, Problem, Seat, Word,
};
use super::parts::{column, line, panel, section_title};
use crate::backend::{PlanRequest, PlanRun};
use crate::model::actions::{change_page, elsewhere_notice, Change, MANVI_REFUSED};
use crate::model::merge::{ignored_dependency_lines, policy_help, receipt_names_plan};
use crate::model::text::failure;
use crate::wire::{
    GitHubWriteTarget, PrAdvisoryMatchKind, PrClusterMatchKind, PrClusterResult,
    PrDependencyPolicy, PrDryRunPlan, PrExecuteResult, PrMergeMethod, PrOrderReport, PrPlanAction,
    PrPlanActionKind, PrRefusalCode, PrSyncResult,
};

fn plural(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

fn numbers(numbers: &[u64]) -> String {
    let numbers: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    numbers.join(", ")
}

fn action_words(kind: PrPlanActionKind) -> (&'static str, Tone) {
    match kind {
        PrPlanActionKind::Merge => ("merge", Tone::Ok),
        PrPlanActionKind::CloseDuplicate => ("close duplicate", Tone::Info),
        PrPlanActionKind::SkipConflict => ("skip conflict", Tone::Danger),
        PrPlanActionKind::SkipDependency => ("skip dependency", Tone::Warn),
        PrPlanActionKind::SkipCycle => ("skip cycle", Tone::Danger),
        PrPlanActionKind::SkipEmpty => ("skip empty", Tone::Neutral),
        PrPlanActionKind::SkipUnknown => ("skip unknown", Tone::Muted),
    }
}

fn policy_name(policy: PrDependencyPolicy) -> &'static str {
    match policy {
        PrDependencyPolicy::Strict => "Wait for all",
        PrDependencyPolicy::StackedOnly => "Ignore guessed ones",
    }
}

pub struct Orchestration {
    desk: Desk<Self>,
    base: Option<String>,
    order: Option<Rc<PrOrderReport>>,
    order_reading: bool,
    order_error: Option<String>,
    offline: bool,
    policy: PrDependencyPolicy,
    sync: Load<PrSyncResult>,
    analysis: Load<(PrClusterResult, PrDryRunPlan)>,
    /// The policy was changed, so the plan no longer stands.
    plan_dropped: bool,
    target: Option<GitHubWriteTarget>,
    receipt: Entity<TextField>,
    approver: Entity<TextField>,
    confirmed: bool,
    executing: bool,
    result: Option<Result<PrExecuteResult, Problem>>,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for Orchestration {}

impl Seat for Orchestration {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Orchestration {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let receipt = cx.new(|cx| {
            TextField::new("plan-receipt", "Approval receipt ID", cx)
                .placeholder("Approval receipt with the plan's whole hash (required)")
        });
        let approver = cx.new(|cx| {
            TextField::new("plan-approver", "Approved by", cx).placeholder("Approved by (optional)")
        });
        let heard = vec![hear(
            &receipt,
            window,
            cx,
            |_: &mut Self, _, _| {},
            |_, _, _| {},
        )];
        Self {
            desk: Desk::new(link),
            base: None,
            order: None,
            order_reading: false,
            order_error: None,
            offline: true,
            policy: PrDependencyPolicy::Strict,
            sync: Load::Idle,
            analysis: Load::Idle,
            plan_dropped: false,
            target: None,
            receipt,
            approver,
            confirmed: false,
            executing: false,
            result: None,
            _heard: heard,
        }
    }

    pub fn set(
        &mut self,
        base: Option<String>,
        order: Option<Rc<PrOrderReport>>,
        reading: bool,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.base != base
            || self.order != order
            || self.order_reading != reading
            || self.order_error != error
        {
            self.base = base;
            self.order = order;
            self.order_reading = reading;
            self.order_error = error;
            cx.notify();
        }
    }

    fn plan(&self) -> Option<&PrDryRunPlan> {
        let analysis = self.analysis.value().filter(|_| !self.plan_dropped);
        analysis.map(|(_, plan)| plan)
    }

    fn drop_approval(&mut self, cx: &mut Context<Self>) {
        self.confirmed = false;
        self.result = None;
        self.receipt.update(cx, |field, cx| field.set_text("", cx));
    }

    fn read_refs(&mut self, cx: &mut Context<Self>) {
        let offline = self.offline;
        self.sync.start();
        self.read(
            cx,
            move |link| {
                let read = link.backend.sync_refs(&link.repo, offline);
                read.map_err(|why| failure("sync PR refs for", &link.repo, &why))
            },
            |this, answer, _| this.sync.finish(answer),
        );
        cx.notify();
    }

    fn analyze(&mut self, cx: &mut Context<Self>) {
        if self.analysis.is_loading() || self.executing {
            return;
        }
        self.analysis.start();
        self.confirmed = false;
        self.result = None;
        let request = PlanRequest {
            base_ref: self.base.clone(),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            dependency_policy: self.policy,
        };
        self.read(
            cx,
            move |link| {
                let (b, repo) = (&link.backend, &link.repo);
                let base = request.base_ref.as_deref();
                let read = b
                    .cluster(repo, base)
                    .and_then(|found| Ok((found, b.plan(repo, &request)?)));
                let read =
                    read.map_err(|why| failure("run PR orchestration dry-run for", repo, &why));
                (read, b.write_target(repo).ok())
            },
            |this, (answer, target), _| {
                this.plan_dropped &= answer.is_err();
                this.target = target;
                this.analysis.finish(answer);
            },
        );
        cx.notify();
    }

    /// Why the plan cannot be carried out now.
    fn hold(&self, plan: &PrDryRunPlan, cx: &Context<Self>) -> Option<&'static str> {
        if self.executing {
            Some("The plan is being executed")
        } else if self.analysis.is_loading() {
            Some("A new plan is being made")
        } else if plan.ready_to_merge == 0 && plan.duplicate_closures == 0 {
            Some("This plan changes nothing")
        } else if self.target.is_none() {
            Some("Couldn't read which repository this would change")
        } else if !receipt_names_plan(&field_text(&self.receipt, cx), &plan.plan_hash) {
            Some("The approval receipt must hold the plan's whole hash")
        } else if !self.confirmed {
            Some("Confirm that you reviewed the plan")
        } else {
            None
        }
    }

    fn execute(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.plan().cloned() else {
            return;
        };
        let Some(target) = self
            .target
            .clone()
            .filter(|_| self.hold(&plan, cx).is_none())
        else {
            return;
        };
        let approver = field_text(&self.approver, cx).trim().to_string();
        let heads = plan.actions.iter();
        let run = PlanRun {
            plan_hash: plan.plan_hash,
            approval_receipt: field_text(&self.receipt, cx).trim().into(),
            approved_by: (!approver.is_empty()).then_some(approver),
            request: PlanRequest {
                base_ref: self.base.clone(),
                merge_method: plan.merge_method,
                delete_branch: false,
                dependency_policy: plan.dependency_policy,
            },
            expected_head_shas: heads
                .map(|step| (step.pr_number, step.head_sha.clone()))
                .collect(),
        };
        self.executing = true;
        self.result = None;
        let repository = target.repository.clone();
        self.read(
            cx,
            move |link| {
                let sent = link.backend.execute_plan(&link.repo, &run, &repository);
                sent.map_err(|why| failure("execute PR plan for", &link.repo, &why))
            },
            move |this, answer, cx| {
                this.executing = false;
                this.confirmed = false;
                this.result = Some(answer.map_err(Problem::from));
                if let Some(Ok(done)) = this
                    .result
                    .as_ref()
                    .filter(|r| r.as_ref().is_ok_and(|done| done.ok))
                {
                    cx.emit(Word::Changed(format!(
                        "Executed PR plan {}: {} completed, {} skipped.",
                        short_hash(&done.plan_hash),
                        done.executed_count,
                        done.skipped_count
                    )));
                }
            },
        );
        cx.notify();
    }

    // Drawing.

    fn head(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let mut names = line().child(section_title("Merge Queue & Orchestration"));
        let tag = |text: String, tone: Tone| chip(text, tone, theme);
        match self.order.as_ref().filter(|order| order.available) {
            Some(order) => {
                let (map, tone) = if order.devmap_available {
                    ("DevMap active", Tone::Ok)
                } else {
                    ("DevMap unavailable", Tone::Neutral)
                };
                let pairs = order.conflicts.iter().filter(|c| c.state == "conflict");
                let (pairs, deps) = (pairs.count(), order.dependencies.len());
                let cycles = order.cycles.len();
                names = names
                    .child(tag(map.into(), tone))
                    .child(tag(
                        plural(order.prs_analyzed as usize, "PR"),
                        Tone::Neutral,
                    ))
                    .when(deps > 0, |this| {
                        this.child(tag(plural(deps, "dep"), Tone::Warn))
                    })
                    .when(pairs > 0, |this| {
                        this.child(tag(plural(pairs, "conflict"), Tone::Danger))
                    })
                    .when(cycles > 0, |this| {
                        this.child(tag(plural(cycles, "cycle"), Tone::Danger))
                    })
                    .when(order.from_cache, |this| {
                        this.child(tag("cached".into(), Tone::Neutral))
                    });
            }
            None if self.order_reading => {
                names = names.child(caption("Analyzing merge queue…", theme));
            }
            None => {}
        }
        if let Some(plan) = self.plan() {
            let label = format!("plan {}", short_hash(&plan.plan_hash));
            names = names.child(tag(label, Tone::Neutral));
        }
        let (queue, queue_off) = if self.order_reading {
            ("Refreshing…", Some("The merge queue is being analyzed"))
        } else {
            ("Refresh queue", None)
        };
        let (sync, sync_off) = if self.sync.is_loading() {
            ("Syncing…", Some("The refs are being synced"))
        } else {
            ("Sync PR refs", None)
        };
        let busy = self.analysis.is_loading() || self.executing;
        let plan_off = busy.then_some("The merge train is busy");
        let plan = if self.analysis.is_loading() {
            "Simulating…"
        } else {
            "Cluster & dry-run"
        };
        let offline = self.offline;
        column().child(names).child(
            line()
                .child(press(
                    "queue-refresh",
                    queue,
                    Tone::Neutral,
                    queue_off,
                    theme,
                    cx,
                    |_: &mut Self, _, cx| cx.emit(Word::ReadOrder),
                ))
                .child(caption("dependencies", theme))
                .child(select(
                    "queue-policy",
                    "Dependencies that hold a pull request back",
                    policy_name(self.policy),
                    plan_off,
                    theme,
                    cx,
                    |this: &mut Self| {
                        let now = this.policy;
                        let all = [PrDependencyPolicy::Strict, PrDependencyPolicy::StackedOnly];
                        let rows = all.into_iter().map(|policy| {
                            pick(
                                policy_name(policy),
                                Some(policy == now),
                                move |this: &mut Self, _, cx| {
                                    if this.policy != policy {
                                        this.policy = policy;
                                        this.plan_dropped = true;
                                        this.drop_approval(cx);
                                    }
                                    cx.notify();
                                },
                            )
                        });
                        rows.collect()
                    },
                ))
                .child(
                    checkbox("queue-offline", "offline", Some(offline), theme).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.offline = !offline;
                            cx.notify();
                        }),
                    ),
                )
                .child(press(
                    "queue-sync",
                    sync,
                    Tone::Neutral,
                    sync_off,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.read_refs(cx),
                ))
                .child(press(
                    "queue-plan",
                    plan,
                    Tone::Primary,
                    plan_off,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.analyze(cx),
                )),
        )
    }

    fn clusters(found: &PrClusterResult, theme: &Theme) -> Div {
        let advisory = &found.advisory_clusters;
        let facts = [
            format!("PRs: {}", found.total_prs),
            format!("clusters: {}", found.unique_clusters),
            format!("deterministic duplicates: {}", found.duplicate_count),
            format!("advisory overlaps: {}", advisory.len()),
        ];
        let mut out = column().child(
            line()
                .gap(px(12.))
                .children(facts.into_iter().map(|fact| caption(fact, theme))),
        );
        let twins = found
            .clusters
            .iter()
            .filter(|c| !c.duplicate_prs.is_empty());
        for (at, cluster) in twins.enumerate() {
            let kind = match cluster.match_kind {
                PrClusterMatchKind::AstType1Exact => "Stage-2 AST Type-1 Exact",
                PrClusterMatchKind::PatchId => "Stage-1 Patch-ID",
            };
            let mut hashes = format!("patch-id: {}", short_hash(&cluster.patch_id));
            if let Some(hash) = cluster.ast_type1_hash.as_ref().filter(|h| !h.is_empty()) {
                hashes.push_str(&format!(" · ast-type1: {}", short_hash(hash)));
            }
            out = out
                .when(at == 0, |this| {
                    this.child(section_title("Deterministic Duplicate Clusters"))
                })
                .child(
                    line()
                        .child(chip(kind, Tone::Info, theme))
                        .child(format!("canonical #{}", cluster.canonical_pr))
                        .child(caption(
                            format!("duplicates: {}", numbers(&cluster.duplicate_prs)),
                            theme,
                        ))
                        .child(caption(hashes, theme)),
                );
        }
        if !advisory.is_empty() {
            out = out.child(section_title(
                "Advisory AST Overlaps (review hint only — never auto-closed)",
            ));
        }
        for overlap in advisory {
            let kind = match overlap.match_kind {
                PrAdvisoryMatchKind::AstType2Structural => "AST Type-2 Structural".to_string(),
                PrAdvisoryMatchKind::AstType3NearClone => format!(
                    "AST Type-3 Near-Clone ({}%)",
                    (overlap.similarity * 100.).round()
                ),
            };
            let related = numbers(&overlap.related_prs);
            out = out.child(
                line()
                    .child(chip(kind, Tone::Warn, theme))
                    .child(format!("#{} ↔ {related}", overlap.canonical_pr))
                    .child(caption(overlap.reason.clone(), theme)),
            );
        }
        out
    }

    fn step(step: &PrPlanAction, theme: &Theme) -> Div {
        let (label, tone) = action_words(step.action);
        let tag = |text: String, tone: Tone| chip(text, tone, theme);
        let some = |before: &str, list: &[u64], tone: Tone| {
            (!list.is_empty()).then(|| chip(format!("{before} {}", numbers(list)), tone, theme))
        };
        let stacked = step.stacked_on.filter(|on| *on != 0);
        column()
            .gap(px(2.))
            .p(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .child(
                line()
                    .child(caption(format!("#{}", step.order), theme))
                    .child(format!("PR #{}", step.pr_number))
                    .child(tag(label.into(), tone))
                    .child(caption(short_hash(&step.head_sha).to_string(), theme))
                    .children(stacked.map(|on| tag(format!("stacked on #{on}"), Tone::Neutral)))
                    .children(some("blocked by", &step.blocked_by, Tone::Danger))
                    .children(some("ignores", &step.ignored_dependencies, Tone::Warn))
                    .children(some("after", &step.depends_on, Tone::Warn))
                    .children(some("conflicts", &step.conflicts_with, Tone::Danger))
                    .when(step.in_cycle, |this| {
                        this.child(tag("cycle".into(), Tone::Danger))
                    })
                    .when(step.is_locked_in, |this| {
                        this.child(tag("locked branch".into(), Tone::Warn))
                    }),
            )
            .child(caption(step.reason.clone(), theme))
            .when(!step.conflict_files.is_empty(), |this| {
                let files: Vec<&str> = step
                    .conflict_files
                    .iter()
                    .take(6)
                    .map(String::as_str)
                    .collect();
                this.child(
                    div()
                        .text_color(theme.danger)
                        .child(format!("Conflict files: {}", files.join(", "))),
                )
            })
    }

    fn approval(&mut self, plan: &PrDryRunPlan, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let short = short_hash(&plan.plan_hash).to_string();
        let mut out = panel(theme);
        if plan.dependency_policy == PrDependencyPolicy::StackedOnly {
            let lines = ignored_dependency_lines(plan);
            let text = if lines.is_empty() {
                "No guessed dependency stood in the way, so this plan ignores none.".to_string()
            } else {
                format!(
                    "Guessed dependencies this plan ignores:\n{}",
                    lines.join("\n")
                )
            };
            out = out.child(notice("plan-ignored", text, Tone::Warn, theme));
        }
        let (hash, confirmed) = (plan.plan_hash.clone(), self.confirmed);
        let fill_off = self.executing.then_some("The plan is being executed");
        let elsewhere = elsewhere_notice(self.target.as_ref());
        let target = self.target.as_ref().map(|target| {
            caption(
                format!("This changes pull requests in {}.", target.repository),
                theme,
            )
        });
        let label = if self.executing {
            "Executing…"
        } else {
            "Execute Approved Plan"
        };
        let hold = self.hold(plan, cx);
        out.child(section_title(format!(
            "Explicit Approval Gate (pinned to {short})"
        )))
        .child(
            line()
                .child(div().flex_1().min_w(px(180.)).child(self.receipt.clone()))
                .child(press(
                    "plan-fill",
                    "Fill in plan hash",
                    Tone::Neutral,
                    fill_off,
                    theme,
                    cx,
                    move |this: &mut Self, _, cx| {
                        this.receipt
                            .update(cx, |field, cx| field.set_text(&hash, cx));
                        cx.notify();
                    },
                ))
                .child(div().w(px(170.)).child(self.approver.clone())),
        )
        .children(target)
        .when(!elsewhere.is_empty(), |this| {
            this.child(notice("plan-target", elsewhere, Tone::Warn, theme))
        })
        .child(
            line()
                .child(
                    checkbox(
                        "plan-confirm",
                        format!("I reviewed plan {short} and approve remote execution"),
                        Some(confirmed),
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.executing {
                            this.confirmed = !confirmed;
                            cx.notify();
                        }
                    })),
                )
                .child(div().flex_1())
                .child(press(
                    "plan-execute",
                    label,
                    Tone::Danger,
                    hold,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.execute(cx),
                )),
        )
    }

    fn dry_run(&mut self, plan: &PrDryRunPlan, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let pairs = plan.conflicts.iter().filter(|c| c.state == "conflict");
        let (pairs, deps, cycles) = (pairs.count(), plan.dependencies.len(), plan.cycles.len());
        let mut facts = vec![
            format!(
                "Merge train against {} ({}): {} merge",
                plan.base_ref,
                short_hash(&plan.base_sha),
                plan.ready_to_merge
            ),
            format!("{} close", plan.duplicate_closures),
            format!("{} skipped", plan.skipped),
            match plan.dependency_policy {
                PrDependencyPolicy::StackedOnly => "guessed dependencies ignored".into(),
                PrDependencyPolicy::Strict => "all dependencies".into(),
            },
            format!(
                "DevMap {}",
                if plan.devmap_available {
                    "active"
                } else {
                    "unavailable"
                }
            ),
        ];
        if deps > 0 {
            facts.push(plural(deps, "dep"));
        }
        if pairs > 0 {
            facts.push(plural(pairs, "conflict pair"));
        }
        if cycles > 0 {
            facts.push(plural(cycles, "cycle"));
        }
        if plan.order_from_cache {
            facts.push("cached".into());
        }
        if plan.truncated {
            facts.push("analysis truncated".into());
        }
        let out = column()
            .child(
                line().child(caption(facts.join(" · "), theme)).child(
                    caption(format!("sha256: {}", short_hash(&plan.plan_hash)), theme)
                        .id("plan-hash")
                        .tooltip(tip(plan.plan_hash.clone())),
                ),
            )
            .children(
                plan.warnings
                    .iter()
                    .map(|warning| div().text_color(theme.warn).child(format!("• {warning}"))),
            );
        if plan.actions.is_empty() {
            return out.child(caption(
                "No local PR refs found. Sync PR refs first to simulate a cumulative merge train.",
                theme,
            ));
        }
        out.children(plan.actions.iter().map(|step| Self::step(step, theme)))
            .child(self.approval(plan, theme, cx))
    }

    fn outcome(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let done = match self.result.as_ref()? {
            Err(why) => return Some(column().child(problem_notice("plan-failed", why, theme, cx))),
            Ok(done) => done,
        };
        let said = match &done.refusal {
            None => notice(
                "plan-done",
                format!(
                    "Executed {} action(s), skipped {}.",
                    done.executed_count, done.skipped_count
                ),
                Tone::Ok,
                theme,
            ),
            Some(refusal) => {
                let code = serde_json::to_value(refusal.code).unwrap_or_default();
                let code = code.as_str().unwrap_or("refused").to_string();
                let by_manvi = refusal.code == PrRefusalCode::ManviRefused;
                let message = if by_manvi {
                    format!("{MANVI_REFUSED}\n\n{}", refusal.message)
                } else {
                    refusal.message.clone()
                };
                let target = self.target.as_ref().filter(|_| by_manvi);
                let page = target.zip(refusal.pr_number).and_then(|(target, number)| {
                    change_page(&target.repository, &Change::Number(number))
                });
                let problem = Problem {
                    message: format!("Refused ({code}): {message}"),
                    page,
                };
                problem_notice("plan-refused", &problem, theme, cx)
            }
        };
        Some(
            column()
                .child(said)
                .children(done.actions.iter().map(|step| {
                    caption(
                        format!("PR #{} [{}]: {}", step.pr_number, step.status, step.detail),
                        theme,
                    )
                })),
        )
    }
}

impl Render for Orchestration {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let mut out = panel(theme)
            .child(self.head(theme, cx))
            .child(caption(policy_help(self.policy), theme));
        if let Some(why) = &self.order_error {
            out = out.child(notice("queue-failed", why.clone(), Tone::Warn, theme));
        } else if let Some(order) = self.order.as_ref().filter(|order| order.truncated) {
            out = out.child(div().text_color(theme.warn).child(format!(
                "Merge queue analysis truncated ({}/{} PRs, {}/{} pairs).",
                order.prs_analyzed, order.prs_total, order.pairs_checked, order.pairs_total
            )));
        }
        if let Some(why) = self.sync.error() {
            out = out.child(notice("sync-failed", why.to_string(), Tone::Danger, theme));
        } else if let Some(done) = self.sync.value() {
            let how = if done.offline { "offline" } else { "fetched" };
            out = out
                .child(
                    line()
                        .gap(px(12.))
                        .child(caption(format!("remote: {} ({how})", done.remote), theme))
                        .child(caption(
                            format!("local PR refs: {}", done.total_local_refs),
                            theme,
                        )),
                )
                .children(
                    done.warnings
                        .iter()
                        .map(|warning| div().text_color(theme.warn).child(format!("• {warning}"))),
                );
        }
        if let Some(why) = self.analysis.error() {
            out = out.child(notice("plan-unread", why.to_string(), Tone::Danger, theme));
        }
        if let Some((found, _)) = self.analysis.value() {
            out = out.child(Self::clusters(found, theme));
        }
        if let Some(plan) = self.plan().cloned() {
            out = out.child(self.dry_run(&plan, theme, cx));
        }
        out.children(self.outcome(theme, cx))
            .children(self.desk.draw())
    }
}
