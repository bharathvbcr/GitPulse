// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Workflows that can be started, and the runs of them: how long they took,
//! what failed, and re-running or cancelling one.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, Context, Div, Entity, EventEmitter, SharedString, Subscription, Window,
};
use waylode_gpui_views::kit::format::now_seconds;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, empty, icon_button, loading, notice, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{Icon, Load, TextField, Theme};

use super::check::log_lines;
use super::desk::{
    field_text, hear, pass_on, press, problem_notice, retry, Desk, Link, Outcome, Problem, Seat,
    Word,
};
use super::parts::{column, line, more_rows, page_button, panel, section_title};
use super::watch::{phase_ink, timeline, Strip, Watch, Watches};
use super::AgentTarget;
use crate::model::actions::with_verdict;
use crate::model::delivery::{any_in_flight, run_row, TimelineRow};
use crate::model::handoff::{failed_check_message, FailedCheck};
use crate::model::lists::{relative_age, runs_on_branch};
use crate::model::runs::{
    can_cancel, can_rerun, is_dispatchable, preview_len, run_phase, run_state_label,
    workflow_state_label, CheckAction,
};
use crate::model::text::failure;
use crate::wire::{
    CheckRunLogsReport, FailedRunJob, FailedRunJobsReport, GitHubRunsReport, RunOutcome,
    WorkflowInfo, WorkflowRunInfo, WorkflowsReport,
};

fn title_of(run: &WorkflowRunInfo) -> String {
    if run.title.is_empty() {
        run.name.clone()
    } else {
        run.title.clone()
    }
}

/// What the rest of the surface knows about the runs.
#[derive(Clone, Default, PartialEq)]
pub struct Listed {
    pub runs: Rc<Vec<WorkflowRunInfo>>,
    pub truncated: bool,
    pub error: Option<String>,
    /// The repository a change goes to, as the host checks it.
    pub repository: String,
    /// Why a change may go somewhere the person does not expect.
    pub elsewhere: String,
    pub branch: Option<String>,
}

// Workflows

pub struct WorkflowsView {
    desk: Desk<Self>,
    listed: Listed,
    workflows: Load<WorkflowsReport>,
    at: Entity<TextField>,
    starting: bool,
    problem: Option<String>,
    _heard: Subscription,
}

impl EventEmitter<Word> for WorkflowsView {}

impl Seat for WorkflowsView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl WorkflowsView {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let at = cx.new(|cx| {
            TextField::new("dispatch-ref", "Dispatch ref", cx)
                .placeholder("branch or tag (dispatch ref)")
        });
        let heard = hear(&at, window, cx, |_: &mut Self, _, _| {}, |_, _, _| {});
        let mut view = Self {
            desk: Desk::new(link),
            listed: Listed::default(),
            workflows: Load::Idle,
            at,
            starting: false,
            problem: None,
            _heard: heard,
        };
        view.reload(cx);
        view
    }

    pub fn set(&mut self, listed: Listed, cx: &mut Context<Self>) {
        if self.listed.branch != listed.branch {
            let branch = listed.branch.clone().unwrap_or_default();
            self.at.update(cx, |field, cx| field.set_text(&branch, cx));
        }
        if self.listed != listed {
            self.listed = listed;
            cx.notify();
        }
    }

    pub fn is_loading(&self) -> bool {
        self.workflows.is_loading()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.workflows.is_loading() {
            return;
        }
        self.workflows.start();
        self.read(
            cx,
            |link| {
                let report = link.backend.workflows(&link.repo)?;
                match &report.error {
                    Some(why) => Err(why.clone()),
                    None => Ok(report),
                }
            },
            |this, answer, _| this.workflows.finish(answer),
        );
        cx.notify();
    }

    fn start(&mut self, workflow: WorkflowInfo, cx: &mut Context<Self>) {
        let at = field_text(&self.at, cx).trim().to_string();
        if self.starting {
            return;
        }
        if at.is_empty() {
            self.problem = Some("Enter a branch or tag to dispatch against.".into());
            cx.notify();
            return;
        }
        self.starting = true;
        self.problem = None;
        let repository = self.listed.repository.clone();
        self.read(
            cx,
            move |link| {
                let named = match workflow.name.as_str() {
                    "" => &workflow.path,
                    name => name,
                };
                let b = &link.backend;
                let sent = b.trigger_workflow(&link.repo, &workflow.path, &at, &repository);
                match sent {
                    Ok(done) => {
                        let said = if done.output.is_empty() {
                            format!("Dispatched {named} at {at}. It may take a moment to appear.")
                        } else {
                            done.output.clone()
                        };
                        Ok(with_verdict(&said, &done.policy))
                    }
                    Err(why) => Err(failure("dispatch", named, &why)),
                }
            },
            |this, answer, cx| {
                this.starting = false;
                match answer {
                    Ok(said) => cx.emit(Word::Changed(said)),
                    Err(why) => this.problem = Some(why),
                }
            },
        );
        cx.notify();
    }

    fn row(&self, workflow: &WorkflowInfo, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let can = is_dispatchable(&workflow.state);
        let tone = if can { Tone::Ok } else { Tone::Neutral };
        let off = if !can {
            Some("Only active workflows can be dispatched")
        } else if self.listed.repository.is_empty() {
            Some("The repository is not known yet")
        } else {
            self.starting.then_some("A workflow is being dispatched")
        };
        let at = field_text(&self.at, cx);
        let at = match at.trim() {
            "" => "<ref>",
            at => at,
        };
        let wanted = workflow.clone();
        panel(theme)
            .flex_row()
            .items_start()
            .child(
                column()
                    .gap(px(2.))
                    .flex_1()
                    .child(line().child(workflow.name.clone()).child(chip(
                        workflow_state_label(&workflow.state).to_string(),
                        tone,
                        theme,
                    )))
                    .child(caption(workflow.path.clone(), theme).truncate()),
            )
            .child(
                press(
                    format!("workflow-start-{}", workflow.id),
                    "Dispatch",
                    Tone::Neutral,
                    off,
                    theme,
                    cx,
                    move |this: &mut Self, _, cx| this.start(wanted.clone(), cx),
                )
                .aria_label(format!("Dispatch {} at {at}", workflow.name)),
            )
    }
}

impl Render for WorkflowsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let elsewhere = self.listed.elsewhere.clone();
        let mut out = column()
            .id("workflows")
            .debug_selector(|| "workflows".into())
            .gap(px(8.))
            .child(section_title("Workflows"))
            .when(!elsewhere.is_empty(), |this| {
                this.child(notice("workflow-target", elsewhere, Tone::Warn, theme))
            })
            .children(
                self.problem
                    .clone()
                    .map(|why| notice("workflow-failed", why, Tone::Danger, theme)),
            );
        if let Some(why) = self.workflows.error() {
            let text = format!("Workflow listing unavailable: {why}");
            out = out.child(retry(
                "workflows-failed",
                text,
                theme,
                cx,
                |this: &mut Self, _, cx| this.reload(cx),
            ));
        }
        let Some(report) = self.workflows.value().cloned() else {
            return if self.workflows.is_loading() {
                out.child(loading(
                    "workflows-loading",
                    "Loading workflows…",
                    theme,
                    cx,
                ))
            } else {
                out
            };
        };
        let (all, open) = (&report.workflows, self.desk.is_open("workflows-more"));
        if all.is_empty() {
            return out.child(empty("workflows-empty", "No Actions workflows", "", theme));
        }
        let rows = all.iter().take(preview_len(all.len(), open));
        out.child(self.at.clone())
            .children(rows.map(|workflow| self.row(workflow, theme, cx)))
            .children(more_rows(
                "workflows-more",
                all.len(),
                open,
                "workflows",
                theme,
                cx,
            ))
            .when(report.truncated, |this| {
                this.child(
                    div()
                        .text_color(theme.warn)
                        .child(format!("Showing {} workflows; more exist.", all.len())),
                )
            })
    }
}

// What failed in one run

pub struct RunFailure {
    desk: Desk<Self>,
    run: WorkflowRunInfo,
    jobs: Load<FailedRunJobsReport>,
    open: Option<u64>,
    logs: HashMap<u64, Load<CheckRunLogsReport>>,
}

impl EventEmitter<Word> for RunFailure {}

impl Seat for RunFailure {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl RunFailure {
    fn new(link: Link, run: WorkflowRunInfo, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            desk: Desk::new(link),
            run,
            jobs: Load::Idle,
            open: None,
            logs: HashMap::new(),
        };
        view.read_jobs(cx);
        view
    }

    fn read_jobs(&mut self, cx: &mut Context<Self>) {
        self.jobs.start();
        let run = self.run.id;
        self.read(
            cx,
            move |link| {
                let report = link.backend.run_failed_jobs(&link.repo, run);
                let report = report.map_err(|why| failure("load", "the failed jobs", &why))?;
                if report.available {
                    return Ok(report);
                }
                let why = report.error.unwrap_or_default();
                Err(failure("load", "the failed jobs", &why))
            },
            |this, answer, cx| {
                this.jobs.finish(answer);
                // The first one is most often the cause of the rest.
                let first = this.jobs.value().and_then(|report| report.jobs.first());
                if let Some(id) = first.map(|job| job.id).filter(|_| this.open.is_none()) {
                    this.show(id, cx);
                }
            },
        );
        cx.notify();
    }

    fn show(&mut self, id: u64, cx: &mut Context<Self>) {
        self.open = (self.open != Some(id)).then_some(id);
        if self.open.is_some() && !self.logs.contains_key(&id) {
            self.read_log(id, cx);
        }
        cx.notify();
    }

    fn read_log(&mut self, id: u64, cx: &mut Context<Self>) {
        self.logs.entry(id).or_default().start();
        let head = self.run.head_sha.clone();
        self.read(
            cx,
            move |link| {
                let report = link.backend.check_logs(&link.repo, id, &head, true);
                let report = report.map_err(|why| failure("load", "the job log", &why))?;
                if report.available {
                    return Ok(report);
                }
                let why = report.error.unwrap_or_default();
                Err(failure("load", "the job log", &why))
            },
            move |this, answer, _| this.logs.entry(id).or_default().finish(answer),
        );
        cx.notify();
    }

    fn message(&self, job: &FailedRunJob) -> String {
        failed_check_message(
            &FailedCheck {
                workflow: &self.run.name,
                name: &job.name,
                pr: None,
                branch: &self.run.head_branch,
                head_oid: &self.run.head_sha,
            },
            self.logs.get(&job.id).and_then(Load::value),
        )
    }

    fn job(&self, job: &FailedRunJob, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (id, open) = (job.id, self.open == Some(job.id));
        let label = if open { "Hide log" } else { "Show log" };
        let conclusion = match job.conclusion.as_str() {
            "" => "failed",
            conclusion => conclusion,
        };
        let logs = self.logs.get(&id);
        let reading = logs.is_some_and(|log| log.is_loading());
        let off = reading.then_some("The log is still being read");
        let (agent, manvi) = (self.message(job), self.message(job));
        let send = |id: String, label: &'static str, text: String, to, cx: &mut Context<Self>| {
            press(
                id,
                label,
                Tone::Neutral,
                off,
                theme,
                cx,
                move |this: &mut Self, _, cx| this.hand_over(text.clone(), to, cx),
            )
        };
        let mut out = column()
            .child(
                line()
                    .child(chip(conclusion.to_string(), Tone::Danger, theme))
                    .child(div().flex_1().min_w(px(100.)).child(job.name.clone()))
                    .child(
                        button(format!("job-log-{id}"), label, Tone::Neutral, theme)
                            .aria_expanded(open)
                            .on_click(cx.listener(move |this, _, _, cx| this.show(id, cx))),
                    )
                    .child(send(
                        format!("job-agent-{id}"),
                        "Send to agent",
                        agent,
                        AgentTarget::Terminal,
                        cx,
                    ))
                    .child(send(
                        format!("job-manvi-{id}"),
                        "Send to Manvi",
                        manvi,
                        AgentTarget::Manvi,
                        cx,
                    )),
            )
            .children(job.failed_steps.iter().map(|step| {
                div()
                    .text_color(theme.danger)
                    .child(format!("Step failed: {step}"))
            }));
        let Some(log) = logs.filter(|_| open) else {
            return out;
        };
        if let Some(why) = log.error() {
            out = out.child(
                notice(
                    format!("job-failed-{id}"),
                    why.to_string(),
                    Tone::Danger,
                    theme,
                )
                .child(
                    button(format!("job-retry-{id}"), "Try again", Tone::Neutral, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.read_log(id, cx))),
                ),
            );
        }
        if reading {
            out = out.child(caption("Loading the job log…", theme));
        }
        let Some(report) = log.value() else {
            return out;
        };
        let out = if report.log_tail.is_empty() {
            out.child(caption("Job log output was empty.", theme))
        } else {
            let lines = report.log_tail.split('\n');
            let lines: Vec<SharedString> = lines.map(|l| l.to_string().into()).collect();
            out.child(log_lines(
                format!("job-lines-{id}"),
                Rc::new(lines),
                None,
                None,
                theme,
            ))
        };
        out.when(report.truncated, |this| {
            let size = (report.total_bytes as f64 / 1024.).round();
            this.child(caption(
                format!("Showing the end of {size} KiB of log output."),
                theme,
            ))
        })
    }
}

impl Render for RunFailure {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let mut out = column().debug_selector(|| "run-failure".into());
        if let Some(why) = self.jobs.error() {
            let why = why.to_string();
            out = out.child(retry(
                "jobs-failed",
                why,
                theme,
                cx,
                |this: &mut Self, _, cx| this.read_jobs(cx),
            ));
        }
        let Some(report) = self.jobs.value().cloned() else {
            return out.when(self.jobs.is_loading(), |this| {
                this.child(caption("Reading the failed jobs…", theme))
            });
        };
        if report.jobs.is_empty() {
            return out.child(caption(
                "GitHub reports no failed job in this run. Open it there for the rest.",
                theme,
            ));
        }
        let shown = report.jobs.len();
        out.children(report.jobs.iter().map(|job| self.job(job, theme, cx)))
            .when(report.failed_total > shown as u64, |this| {
                this.child(caption(
                    format!(
                        "Showing {shown} of {} failed jobs; the rest are on GitHub.",
                        report.failed_total
                    ),
                    theme,
                ))
            })
    }
}

// Runs

pub struct RunsView {
    desk: Desk<Self>,
    listed: Listed,
    /// What the clock read after the last whole read of GitHub.
    later: Option<GitHubRunsReport>,
    watch: Watch,
    active: bool,
    this_branch: bool,
    /// Runs that failed while the person looked on.
    went_red: Option<String>,
    busy: Option<CheckAction>,
    problem: Option<Problem>,
    open: Option<u64>,
    failures: HashMap<u64, (Entity<RunFailure>, Subscription)>,
}

impl EventEmitter<Word> for RunsView {}

impl Seat for RunsView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Watches for RunsView {
    fn watch(&mut self) -> &mut Watch {
        &mut self.watch
    }

    fn moving(&self) -> bool {
        any_in_flight(&self.rows(&self.runs()))
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let before = self.listed.runs.clone();
        self.read(
            cx,
            |link| link.backend.runs(&link.repo),
            move |this, answer, cx| {
                // A whole read came meanwhile, and it is newer.
                let current = Rc::ptr_eq(&before, &this.listed.runs);
                let ok = match answer {
                    Ok(report) if report.checked && current => {
                        let red = report.went_red.iter();
                        let red: Vec<TimelineRow> = red.map(run_row).collect();
                        match red.as_slice() {
                            [] => {}
                            [one] => {
                                this.went_red = Some(format!("{} — {}", one.label, one.state_label))
                            }
                            more => this.went_red = Some(format!("{} runs failed", more.len())),
                        }
                        this.later = Some(report);
                        true
                    }
                    Ok(report) => report.checked,
                    Err(_) => false,
                };
                this.looked(ok, cx);
            },
        );
    }
}

impl RunsView {
    pub fn new(link: Link) -> Self {
        Self {
            desk: Desk::new(link),
            listed: Listed::default(),
            later: None,
            watch: Watch::default(),
            active: true,
            this_branch: false,
            went_red: None,
            busy: None,
            problem: None,
            open: None,
            failures: HashMap::new(),
        }
    }

    pub fn set(&mut self, listed: Listed, cx: &mut Context<Self>) {
        if !Rc::ptr_eq(&self.listed.runs, &listed.runs) {
            self.later = None;
        }
        if self.listed != listed || !Rc::ptr_eq(&self.listed.runs, &listed.runs) {
            self.listed = listed;
            self.follow(cx);
            cx.notify();
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        self.follow(cx);
    }

    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.start_over(cx);
    }

    fn runs(&self) -> Rc<Vec<WorkflowRunInfo>> {
        match &self.later {
            Some(report) => Rc::new(report.runs.clone()),
            None => self.listed.runs.clone(),
        }
    }

    fn rows(&self, runs: &[WorkflowRunInfo]) -> Vec<TimelineRow> {
        runs.iter().map(run_row).collect()
    }

    fn act_on(
        &mut self,
        run: &WorkflowRunInfo,
        cancel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let (run_id, title) = (run.id, title_of(run));
        let workflow = title.clone();
        let action = if cancel {
            CheckAction::CancelRun { run_id, workflow }
        } else {
            CheckAction::RerunFailed { run_id, workflow }
        };
        self.busy = Some(action.clone());
        self.problem = None;
        let repository = self.listed.repository.clone();
        if cancel {
            let done = |this: &mut Self, outcome, _: &mut Window, cx: &mut Context<Self>| {
                this.busy = None;
                match outcome {
                    Outcome::Cancelled => {}
                    Outcome::Done(said) => cx.emit(Word::Changed(said)),
                    Outcome::Failed(why) => this.problem = Some(why),
                }
            };
            self.act_on_check(action, &repository, window, cx, done);
            return;
        }
        self.read(
            cx,
            move |link| {
                let b = &link.backend;
                let sent = b.rerun_run(&link.repo, run_id, &repository, None, None);
                match sent {
                    Ok(done) => {
                        let said = if done.output.is_empty() {
                            format!("Re-running “{title}”.")
                        } else {
                            done.output.clone()
                        };
                        Ok(with_verdict(&said, &done.policy))
                    }
                    Err(why) => Err(failure("re-run", "the workflow run", &why)),
                }
            },
            |this, answer, cx| {
                this.busy = None;
                match answer {
                    Ok(said) => cx.emit(Word::Changed(said)),
                    Err(why) => this.problem = Some(why.into()),
                }
            },
        );
        cx.notify();
    }

    fn toggle(&mut self, run: &WorkflowRunInfo, cx: &mut Context<Self>) {
        let id = run.id;
        self.open = (self.open != Some(id)).then_some(id);
        if self.open.is_some() && !self.failures.contains_key(&id) {
            let (link, run) = (self.desk.link.clone(), run.clone());
            let view = cx.new(|cx| RunFailure::new(link, run, cx));
            let heard = cx.subscribe(&view, |_, _, word: &Word, cx| {
                pass_on(word, cx);
            });
            self.failures.insert(id, (view, heard));
        }
        cx.notify();
    }

    fn run(&self, run: &WorkflowRunInfo, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (id, title) = (run.id, title_of(run));
        let failed = run.outcome == RunOutcome::Failed;
        let open = failed && self.open == Some(id);
        let mut facts = vec![run.name.clone()];
        if !run.head_branch.is_empty() {
            facts.push(run.head_branch.clone());
        }
        let age = relative_age(&run.created_at, now_seconds());
        if !age.is_empty() {
            facts.push(age);
        }
        let what = failed.then(|| {
            let label = if open { "Hide" } else { "What failed" };
            let verb = if open { "Hide" } else { "Show" };
            let wanted = run.clone();
            button(format!("run-failed-{id}"), label, Tone::Neutral, theme)
                .aria_label(format!("{verb} what failed in {title}"))
                .aria_expanded(open)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(&wanted, cx)))
        });
        let off = if self.busy.is_some() {
            Some("Another run is being changed")
        } else {
            let unknown = self.listed.repository.is_empty();
            unknown.then_some("The repository is not known yet")
        };
        let cancel = can_cancel(run);
        let act = (cancel || can_rerun(run)).then(|| {
            let wanted = run.clone();
            let label = if cancel { "Cancel…" } else { "Re-run" };
            let named = if cancel {
                format!("Cancel run {title}")
            } else {
                format!("Re-run workflow {title}")
            };
            press(
                format!("run-act-{id}"),
                label,
                if cancel { Tone::Danger } else { Tone::Neutral },
                off,
                theme,
                cx,
                move |this: &mut Self, window, cx| this.act_on(&wanted, cancel, window, cx),
            )
            .aria_label(named)
        });
        panel(theme)
            .child(
                line()
                    .child(
                        column()
                            .gap(px(2.))
                            .flex_1()
                            .min_w(px(130.))
                            .child(div().truncate().child(title.clone()))
                            .child(
                                line().child(caption(facts.join(" · "), theme)).child(
                                    div()
                                        .text_color(phase_ink(run_phase(run), theme))
                                        .child(run_state_label(run)),
                                ),
                            ),
                    )
                    .children(what)
                    .children(act)
                    .children(page_button(
                        format!("run-open-{id}"),
                        format!("Open workflow run {title}"),
                        &run.url,
                        theme,
                        cx,
                    )),
            )
            .children(
                self.failures
                    .get(&id)
                    .filter(|_| open)
                    .map(|(view, _)| view.clone()),
            )
    }
}

impl Render for RunsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let all = self.runs();
        let (error, truncated) = match &self.later {
            Some(report) => (None, report.truncated),
            None => (self.listed.error.clone(), self.listed.truncated),
        };
        let branch = self.listed.branch.clone().unwrap_or_default();
        let only = if self.this_branch {
            branch.as_str()
        } else {
            ""
        };
        let shown = runs_on_branch(&all, only);
        let rows = self.rows(&shown);
        let on = self.this_branch;
        let elsewhere = self.listed.elsewhere.clone();
        let mut out = column()
            .id("runs")
            .debug_selector(|| "runs".into())
            .gap(px(8.))
            .child(
                line()
                    .child(section_title("Workflow runs"))
                    .child(div().flex_1())
                    .when(!branch.is_empty() && !all.is_empty(), |this| {
                        this.child(
                            toggle_chip("runs-branch", "this branch", on, theme).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.this_branch = !on;
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            )
            .when(!elsewhere.is_empty(), |this| {
                this.child(notice("run-target", elsewhere, Tone::Warn, theme))
            })
            .children(self.went_red.clone().map(|red| {
                let text = format!("Failed while watching: {red}");
                notice("runs-red", text, Tone::Danger, theme).child(
                    icon_button("runs-red-dismiss", Icon::X, "Dismiss", theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.went_red = None;
                            cx.notify();
                        }),
                    ),
                )
            }))
            .children(
                self.problem
                    .clone()
                    .map(|why| problem_notice("run-failed", &why, theme, cx)),
            );
        if !shown.is_empty() {
            let strip = Strip {
                title: "Run duration and outcome",
                rows: &rows,
                now: now_seconds(),
                checked: error.is_none(),
                truncated,
                error: error.as_deref(),
                noun: "runs",
                live: &self.watch.live,
                expanded: self.desk.is_open("runs-strip"),
            };
            out = out.child(timeline(
                "runs-strip",
                strip,
                theme,
                cx,
                |_: &mut Self, _, cx| cx.emit(Word::ReadAgain),
            ));
        }
        out = if let Some(why) = error.filter(|_| all.is_empty()) {
            let text = format!("Run listing unavailable: {why}");
            out.child(notice("runs-failed", text, Tone::Muted, theme))
        } else if all.is_empty() {
            out.child(empty("runs-empty", "No recent Actions runs", "", theme))
        } else if shown.is_empty() {
            let hint = format!(
                "{} recent runs are loaded, none of them for {branch}.",
                all.len()
            );
            out.child(empty("runs-none", "No run on this branch", hint, theme))
                .child(line().justify_center().child(
                    button("runs-all", "Show all runs", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.this_branch = false;
                            cx.notify();
                        }),
                    ),
                ))
        } else {
            let open = self.desk.is_open("runs-more");
            let some = shown.iter().take(preview_len(shown.len(), open));
            out.children(some.map(|run| self.run(run, theme, cx)))
                .children(more_rows("runs-more", shown.len(), open, "runs", theme, cx))
        };
        out.when(truncated, |this| {
            this.child(div().text_color(theme.warn).child(format!(
                "Showing the {} most recent runs; older runs exist.",
                all.len()
            )))
        })
        .children(self.desk.draw())
    }
}
