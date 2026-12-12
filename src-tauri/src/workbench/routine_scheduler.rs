//! Host-owned workbench routine scheduler and GitHub trigger engine.
//!
//! Evaluates scheduled routines (Hourly, Daily, Weekdays, Weekly, custom cron)
//! and polls trusted repositories for matching GitHub PR and CI failure events.
//! Every launch is routed through host-only methods so the renderer cannot
//! forge routine runs, bypass repository trust, or exceed `RateGovernor` caps.
//!
//! Guardrails:
//! - Untrusted repositories are never polled and never execute routines.
//! - Every launch checks `RateGovernor` 429 backoff, sizes its concurrency
//!   through `queue_driver`, and acquires a slot from the `RateGovernor`.
//! - GitHub trigger events are deduplicated by `(routine_id, repository_id, event_key)`
//!   in `dc-store`'s `work_routine_runs` table.
//! - Routine runs always prepare managed attempts with `worktree: true`
//!   (isolated worktrees) and never auto-merge or push.
//! - Completed and failed routine runs record one deduplicated notice in the
//!   Attention Inbox via host-only `signals.record`.

use super::ci_watch::watcher_store;
use super::queue_driver;
use super::rate_governor::RateGovernor;
use super::{
    intake, is_record_id, managed_run, query, terminal_launch, WorkbenchError, WorkbenchState,
};
use crate::github::outcome::RunOutcome;
use crate::github::{
    GitHubRoutinePrsReport, GitHubRunsReport, RoutinePullRequestInfo, WorkflowRunInfo,
};
use dc_store::workbench::cron::CronSchedule;
use dc_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SWEEP_PERIOD: Duration = Duration::from_secs(5);
const GH_POLL_INTERVAL: Duration = Duration::from_secs(60);
const GH_CALL_WINDOW: Duration = Duration::from_secs(600);
const MAX_GH_CALLS_PER_WINDOW: usize = 30;
const RATE_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(50);
const ZERO_SHA: &str = "0000000000000000000000000000000000000000";

static SEQ: AtomicU64 = AtomicU64::new(0);

fn fresh_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        intake::now_millis(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RoutineRecord {
    pub id: String,
    pub revision: i64,
    pub name: String,
    pub repository_id: String,
    pub repo_path: String,
    pub prompt: String,
    pub provider: String,
    pub permission_mode: String,
    pub trigger_kind: String,
    #[serde(default)]
    pub cron_expr: Option<String>,
    #[serde(default)]
    pub github_base_branch: Option<String>,
    #[serde(default)]
    pub github_author: Option<String>,
    #[serde(default)]
    pub github_labels: Vec<String>,
    #[serde(default = "default_true")]
    pub catch_up: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub next_run_at: Option<i64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub(crate) struct LaunchContext {
    pub trigger_source: String,
    pub event_key: Option<String>,
    pub event_id: Option<String>,
    pub scheduled_for: Option<i64>,
    pub skipped_intervals: i64,
    pub context_summary: String,
    pub context_url: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct LaunchOutcome {
    pub task_id: String,
    pub run_id: String,
    pub branch: String,
    pub head_sha: String,
}

/// Summary of one scheduler sweep, for logging and deterministic tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SweepReport {
    pub launched: usize,
    pub skipped: usize,
    pub deduplicated: usize,
    pub reconciled: usize,
    pub signals_recorded: usize,
    pub refused_untrusted: usize,
    pub refused_rate_limited: usize,
    pub errors: usize,
}

/// Abstracts host I/O (trust, GitHub `gh`, `RateGovernor`, managed launch,
/// notifications, clock) so the scheduler can be unit-tested deterministically.
pub(crate) trait Backend {
    fn trusted(&self, checkout: &str) -> Result<bool, String>;
    fn poll_prs(&self, checkout: &str) -> GitHubRoutinePrsReport;
    fn poll_ci_runs(&self, checkout: &str) -> GitHubRunsReport;
    fn rate_governor(&self) -> &RateGovernor;
    fn launch_managed(
        &self,
        store: &Store,
        routine: &RoutineRecord,
        ctx: &LaunchContext,
    ) -> Result<LaunchOutcome, WorkbenchError>;
    fn wake_notifications(&self);
    fn now(&self) -> Instant;
    fn unix_now(&self) -> i64;
    fn cancelled(&self) -> bool;
}

/// Host scheduler state retained between sweeps.
#[derive(Default)]
pub(crate) struct Scheduler {
    /// Per-checkout next allowed GitHub poll timestamp.
    repo_next_poll: HashMap<String, Instant>,
    /// Sliding window of recent `gh` calls across all routine repositories.
    gh_calls: VecDeque<Instant>,
}

impl Scheduler {
    /// Runs one bounded sweep:
    /// 1. Reconciles active routine runs and posts Attention Inbox notices.
    /// 2. Evaluates due scheduled routines with missed-interval catch-up.
    /// 3. Polls trusted repositories for matching GitHub PR / CI failure triggers.
    pub(crate) fn sweep(&mut self, store: &Store, backend: &dyn Backend) -> SweepReport {
        let mut report = SweepReport::default();
        if backend.cancelled() {
            return report;
        }
        let now_instant = backend.now();
        let now_unix = backend.unix_now();

        self.reconcile_running(store, backend, now_unix, &mut report);

        let routines = match list_enabled_routines(store) {
            Ok(list) => list,
            Err(error) => {
                log::warn!(target: "workbench", "routine scheduler could not list routines: {}", error.message);
                report.errors += 1;
                return report;
            }
        };

        // 1. Scheduled routines
        for routine in routines
            .iter()
            .filter(|r| r.trigger_kind == "schedule" && r.enabled)
        {
            if backend.cancelled() {
                return report;
            }
            self.evaluate_scheduled(store, backend, routine, now_unix, &mut report);
        }

        // 2. GitHub PR & CI failure triggers, grouped by checkout path so each
        // repository is polled at most once per poll interval.
        let mut pr_by_checkout: HashMap<String, Vec<&RoutineRecord>> = HashMap::new();
        let mut ci_by_checkout: HashMap<String, Vec<&RoutineRecord>> = HashMap::new();
        for routine in &routines {
            if !routine.enabled {
                continue;
            }
            match routine.trigger_kind.as_str() {
                "github_pr" => {
                    pr_by_checkout
                        .entry(routine.repo_path.clone())
                        .or_default()
                        .push(routine);
                }
                "github_ci_failure" => {
                    ci_by_checkout
                        .entry(routine.repo_path.clone())
                        .or_default()
                        .push(routine);
                }
                _ => {}
            }
        }

        let mut all_checkouts: Vec<String> = pr_by_checkout
            .keys()
            .chain(ci_by_checkout.keys())
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        all_checkouts.sort();

        for checkout in all_checkouts {
            if backend.cancelled() {
                return report;
            }
            if self
                .repo_next_poll
                .get(&checkout)
                .is_some_and(|due| *due > now_instant)
            {
                continue;
            }
            let pr_routines = pr_by_checkout
                .get(&checkout)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let ci_routines = ci_by_checkout
                .get(&checkout)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            match backend.trusted(&checkout) {
                Ok(true) => {}
                Ok(false) => {
                    let reason = "Repository is not trusted; approve it in Repository Trust before polling GitHub triggers.";
                    for routine in pr_routines.iter().chain(ci_routines.iter()) {
                        let _ = advance_routine(
                            store,
                            routine,
                            None,
                            None,
                            Some("untrusted"),
                            Some(reason),
                        );
                        report.refused_untrusted += 1;
                    }
                    self.repo_next_poll
                        .insert(checkout, now_instant + GH_POLL_INTERVAL);
                    continue;
                }
                Err(err) => {
                    let reason = format!("Repository trust could not be verified: {err}");
                    for routine in pr_routines.iter().chain(ci_routines.iter()) {
                        let _ = advance_routine(
                            store,
                            routine,
                            None,
                            None,
                            Some("untrusted"),
                            Some(&reason),
                        );
                        report.refused_untrusted += 1;
                    }
                    self.repo_next_poll
                        .insert(checkout, now_instant + GH_POLL_INTERVAL);
                    continue;
                }
            }

            self.repo_next_poll
                .insert(checkout.clone(), now_instant + GH_POLL_INTERVAL);

            if !pr_routines.is_empty() && self.take_gh_budget(now_instant) {
                let prs_report = backend.poll_prs(&checkout);
                if prs_report.checked {
                    let slug = format!("{}/{}", prs_report.owner, prs_report.repo);
                    for routine in pr_routines {
                        self.handle_pr_events(
                            store,
                            backend,
                            routine,
                            &slug,
                            &prs_report.pull_requests,
                            now_unix,
                            &mut report,
                        );
                    }
                } else {
                    let reason = prs_report
                        .error
                        .unwrap_or_else(|| "GitHub pull requests could not be polled".into());
                    for routine in pr_routines {
                        let _ = advance_routine(
                            store,
                            routine,
                            None,
                            None,
                            Some("failed"),
                            Some(&reason),
                        );
                    }
                }
            }

            if !ci_routines.is_empty() && self.take_gh_budget(now_instant) {
                let ci_report = backend.poll_ci_runs(&checkout);
                if ci_report.checked {
                    let slug = format!("{}/{}", ci_report.owner, ci_report.repo);
                    for routine in ci_routines {
                        self.handle_ci_events(
                            store,
                            backend,
                            routine,
                            &slug,
                            &ci_report.runs,
                            now_unix,
                            &mut report,
                        );
                    }
                } else {
                    let reason = ci_report
                        .error
                        .unwrap_or_else(|| "GitHub workflow runs could not be polled".into());
                    for routine in ci_routines {
                        let _ = advance_routine(
                            store,
                            routine,
                            None,
                            None,
                            Some("failed"),
                            Some(&reason),
                        );
                    }
                }
            }
        }

        report
    }

    fn take_gh_budget(&mut self, now: Instant) -> bool {
        while self
            .gh_calls
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= GH_CALL_WINDOW)
        {
            self.gh_calls.pop_front();
        }
        if self.gh_calls.len() >= MAX_GH_CALLS_PER_WINDOW {
            return false;
        }
        self.gh_calls.push_back(now);
        true
    }

    fn evaluate_scheduled(
        &self,
        store: &Store,
        backend: &dyn Backend,
        routine: &RoutineRecord,
        now_unix: i64,
        report: &mut SweepReport,
    ) {
        let Some(expr) = routine.cron_expr.as_deref() else {
            return;
        };
        let Ok(schedule) = CronSchedule::parse(expr) else {
            return;
        };
        let Some(scheduled_at) = routine.next_run_at else {
            if let Some(next) = schedule.next_after(now_unix) {
                let _ = advance_routine(store, routine, Some(next), None, None, None);
            }
            return;
        };
        if scheduled_at > now_unix {
            return;
        }
        let Some(eval) = schedule.evaluate_due(scheduled_at, now_unix) else {
            return;
        };

        // Always advance `next_run_at` first so a crash or refusal never causes
        // a tight retry loop on the same missed window.
        let mut current_routine = routine.clone();
        if let Ok(updated) = advance_routine(
            store,
            &current_routine,
            Some(eval.next_run_at),
            None,
            None,
            None,
        ) {
            current_routine = updated;
        }

        if eval.due_count > 1 && !current_routine.catch_up {
            let reason = format!(
                "Skipped {} missed scheduled interval(s) after sleep (catch-up disabled).",
                eval.due_count
            );
            let _ = record_skipped_run(
                store,
                &current_routine,
                "schedule",
                None,
                None,
                Some(scheduled_at),
                eval.due_count as i64,
                &reason,
                now_unix,
            );
            let _ = advance_routine(
                store,
                &current_routine,
                None,
                None,
                Some("skipped"),
                Some(&reason),
            );
            report.skipped += 1;
            return;
        }

        let skipped_before_catchup = if eval.due_count > 1 {
            let collapsed = (eval.due_count - 1) as i64;
            let skip_reason = format!(
                "Collapsed {} missed scheduled interval(s) after wake into one catch-up run.",
                eval.due_count
            );
            let _ = record_skipped_run(
                store,
                &current_routine,
                "schedule",
                None,
                None,
                Some(scheduled_at),
                collapsed,
                &skip_reason,
                now_unix,
            );
            report.skipped += 1;
            collapsed
        } else {
            0
        };

        let ctx = LaunchContext {
            trigger_source: "schedule".into(),
            event_key: None,
            event_id: None,
            scheduled_for: Some(scheduled_at),
            skipped_intervals: skipped_before_catchup,
            context_summary: format!("Scheduled run ({expr})"),
            context_url: None,
        };
        let _ = execute_routine_launch(store, backend, &current_routine, &ctx, now_unix, report);
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_pr_events(
        &self,
        store: &Store,
        backend: &dyn Backend,
        routine: &RoutineRecord,
        repo_slug: &str,
        prs: &[RoutinePullRequestInfo],
        now_unix: i64,
        report: &mut SweepReport,
    ) {
        for pr in prs {
            if !matches_pr_filter(routine, pr) {
                continue;
            }
            let sha_part = if pr.head_sha.is_empty() {
                pr.updated_at.as_str()
            } else {
                pr.head_sha.as_str()
            };
            let event_key = format!("gh:pr:{repo_slug}:{}@{sha_part}", pr.number);
            let event_id = format!("pr-{}", pr.number);
            if event_already_recorded(store, &routine.id, &routine.repository_id, &event_key) {
                report.deduplicated += 1;
                continue;
            }
            let ctx = LaunchContext {
                trigger_source: "github_pr".into(),
                event_key: Some(event_key),
                event_id: Some(event_id),
                scheduled_for: None,
                skipped_intervals: 0,
                context_summary: format!(
                    "Pull request #{} ({}) targeting {} by {}",
                    pr.number, pr.title, pr.base_ref, pr.author
                ),
                context_url: (!pr.url.is_empty()).then(|| pr.url.clone()),
            };
            let _ = execute_routine_launch(store, backend, routine, &ctx, now_unix, report);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_ci_events(
        &self,
        store: &Store,
        backend: &dyn Backend,
        routine: &RoutineRecord,
        repo_slug: &str,
        runs: &[WorkflowRunInfo],
        now_unix: i64,
        report: &mut SweepReport,
    ) {
        for run in runs {
            if !matches_ci_filter(routine, run) {
                continue;
            }
            let event_key = format!("gh:ci:{repo_slug}:{}", run.id);
            let event_id = format!("ci-{}", run.id);
            if event_already_recorded(store, &routine.id, &routine.repository_id, &event_key) {
                report.deduplicated += 1;
                continue;
            }
            let ctx = LaunchContext {
                trigger_source: "github_ci_failure".into(),
                event_key: Some(event_key),
                event_id: Some(event_id),
                scheduled_for: None,
                skipped_intervals: 0,
                context_summary: format!(
                    "CI failure in workflow '{}' on branch '{}' (conclusion: {})",
                    run.name, run.head_branch, run.conclusion
                ),
                context_url: (!run.url.is_empty()).then(|| run.url.clone()),
            };
            let _ = execute_routine_launch(store, backend, routine, &ctx, now_unix, report);
        }
    }

    fn reconcile_running(
        &self,
        store: &Store,
        backend: &dyn Backend,
        now_unix: i64,
        report: &mut SweepReport,
    ) {
        let Ok(page) = query(
            store,
            "routines.runs.list",
            &json!({ "status": "running", "limit": 50 }).to_string(),
        ) else {
            return;
        };
        let Some(items) = page["items"].as_array() else {
            return;
        };
        let mut woke = false;
        for row in items {
            let Some(rr_id) = row["id"].as_str() else {
                continue;
            };
            let Some(rr_rev) = row["revision"].as_i64() else {
                continue;
            };
            let Some(routine_id) = row["routine_id"].as_str() else {
                continue;
            };
            let Some(task_id) = row["task_id"].as_str() else {
                continue;
            };
            let Some(run_id) = row["run_id"].as_str() else {
                continue;
            };
            let Ok(run_res) = query(store, "runs.get", &json!({ "id": run_id }).to_string()) else {
                continue;
            };
            let run_item = &run_res["item"];
            let state = run_item["state"].as_str().unwrap_or("");
            if !matches!(state, "exited" | "failed" | "cancelled" | "unresolved") {
                continue;
            }
            let exit_code = run_item["exit_code"].as_i64().unwrap_or(0);
            let provider_state = run_item["provider_state"].as_str().unwrap_or("");
            let succeeded = state == "exited" && exit_code == 0 && provider_state != "failed";
            let final_status = if succeeded { "completed" } else { "failed" };
            let final_reason = if succeeded {
                "Managed routine run completed cleanly.".to_string()
            } else {
                run_item["reason"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Managed routine run ended in state '{state}'."))
            };

            let update_req = json!({
                "request_id": fresh_id("rr-done"),
                "id": rr_id,
                "expected_revision": rr_rev,
                "status": final_status,
                "reason": final_reason,
                "finished_at": now_unix,
            });
            if query(store, "routines.runs.record", &update_req.to_string()).is_err() {
                report.errors += 1;
                continue;
            }
            report.reconciled += 1;

            let routine_name = match query(
                store,
                "routines.get",
                &json!({ "id": routine_id }).to_string(),
            ) {
                Ok(res) => {
                    if let Ok(routine) =
                        serde_json::from_value::<RoutineRecord>(res["item"].clone())
                    {
                        if succeeded {
                            backend.rate_governor().record_success(&routine.provider);
                        }
                        let _ = advance_routine(
                            store,
                            &routine,
                            None,
                            None,
                            Some(final_status),
                            Some(&final_reason),
                        );
                        routine.name
                    } else {
                        "Routine".to_string()
                    }
                }
                Err(_) => "Routine".to_string(),
            };

            let branch = run_item["head_ref"]
                .as_str()
                .and_then(|r| r.strip_prefix("refs/heads/"))
                .filter(|s| !s.is_empty())
                .unwrap_or("worktree")
                .to_string();
            let head_sha = run_item["head_oid"]
                .as_str()
                .filter(|s| {
                    [40, 64].contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .unwrap_or(ZERO_SHA)
                .to_string();
            let signal_kind = if succeeded {
                "routine_completed"
            } else {
                "routine_failed"
            };
            let signal_req = json!({
                "request_id": fresh_id("sig-rt"),
                "run_id": run_id,
                "task_id": task_id,
                "source": "routine",
                "external_id": rr_id,
                "kind": signal_kind,
                "conclusion": final_status,
                "workflow": routine_name.chars().filter(|c| !c.is_control()).take(200).collect::<String>(),
                "branch": branch,
                "head_sha": head_sha,
            });
            match query(store, "signals.record", &signal_req.to_string()) {
                Ok(ans) if ans["recorded"] == true => {
                    report.signals_recorded += 1;
                    woke = true;
                }
                Ok(_) => {}
                Err(error) => {
                    log::warn!(
                        target: "workbench",
                        "routine scheduler could not record inbox signal for {rr_id}: {}",
                        error.message
                    );
                    report.errors += 1;
                }
            }
        }
        if woke {
            backend.wake_notifications();
        }
    }
}

/// Checks whether a pull request matches a routine's base branch, author, and
/// label filters.
pub(crate) fn matches_pr_filter(routine: &RoutineRecord, pr: &RoutinePullRequestInfo) -> bool {
    if let Some(base) = routine
        .github_base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if pr.base_ref != base {
            return false;
        }
    }
    if let Some(author) = routine
        .github_author
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
    {
        if !pr.author.eq_ignore_ascii_case(author) {
            return false;
        }
    }
    for required_label in &routine.github_labels {
        let req = required_label.trim();
        if req.is_empty() {
            continue;
        }
        if !pr
            .labels
            .iter()
            .any(|present| present.eq_ignore_ascii_case(req))
        {
            return false;
        }
    }
    true
}

/// Checks whether a workflow run is a failure matching the routine's branch
/// filter.
pub(crate) fn matches_ci_filter(routine: &RoutineRecord, run: &WorkflowRunInfo) -> bool {
    if run.outcome != RunOutcome::Failed {
        return false;
    }
    if let Some(base) = routine
        .github_base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if run.head_branch != base {
            return false;
        }
    }
    true
}

fn event_already_recorded(
    store: &Store,
    routine_id: &str,
    repository_id: &str,
    event_key: &str,
) -> bool {
    store
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM work_routine_runs WHERE routine_id=?1 AND repository_id=?2 AND event_key=?3)",
            rusqlite::params![routine_id, repository_id, event_key],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

fn execute_routine_launch(
    store: &Store,
    backend: &dyn Backend,
    routine: &RoutineRecord,
    ctx: &LaunchContext,
    now_unix: i64,
    report: &mut SweepReport,
) -> Result<Value, WorkbenchError> {
    // 1. Repository trust gate (never bypassable).
    match backend.trusted(&routine.repo_path) {
        Ok(true) => {}
        Ok(false) => {
            let reason = "Repository is not trusted; approve it in Repository Trust before running routines.";
            let _ = record_skipped_run(
                store,
                routine,
                &ctx.trigger_source,
                None,
                ctx.event_id.as_deref(),
                ctx.scheduled_for,
                ctx.skipped_intervals,
                reason,
                now_unix,
            );
            let _ = advance_routine(store, routine, None, None, Some("untrusted"), Some(reason));
            report.refused_untrusted += 1;
            return Err(WorkbenchError::new("repository_untrusted", reason));
        }
        Err(err) => {
            let reason = format!("Repository trust could not be verified: {err}");
            let _ = record_skipped_run(
                store,
                routine,
                &ctx.trigger_source,
                None,
                ctx.event_id.as_deref(),
                ctx.scheduled_for,
                ctx.skipped_intervals,
                &reason,
                now_unix,
            );
            let _ = advance_routine(store, routine, None, None, Some("untrusted"), Some(&reason));
            report.refused_untrusted += 1;
            return Err(WorkbenchError::new("repository_untrusted", reason));
        }
    }

    // 2. RateGovernor 429 backoff & concurrency gate.
    if let Err(err) =
        queue_driver::governed_concurrency_limit(None, backend.rate_governor(), &routine.provider)
    {
        let _ = record_skipped_run(
            store,
            routine,
            &ctx.trigger_source,
            None,
            ctx.event_id.as_deref(),
            ctx.scheduled_for,
            ctx.skipped_intervals,
            &err.message,
            now_unix,
        );
        let _ = advance_routine(
            store,
            routine,
            None,
            None,
            Some("rate_limited"),
            Some(&err.message),
        );
        report.refused_rate_limited += 1;
        return Err(err);
    }
    let _permit = match backend
        .rate_governor()
        .acquire_within(&routine.provider, RATE_ACQUIRE_TIMEOUT)
    {
        Ok(permit) => permit,
        Err(wait) => {
            let reason = wait.to_string();
            let _ = record_skipped_run(
                store,
                routine,
                &ctx.trigger_source,
                None,
                ctx.event_id.as_deref(),
                ctx.scheduled_for,
                ctx.skipped_intervals,
                &reason,
                now_unix,
            );
            let _ = advance_routine(
                store,
                routine,
                None,
                None,
                Some("rate_limited"),
                Some(&reason),
            );
            report.refused_rate_limited += 1;
            return Err(WorkbenchError::new("rate_limited", reason));
        }
    };

    // 3. Reserve run history row (with event_key dedup if GitHub-triggered)
    // before launching the managed agent so duplicate polls never race.
    let rr_id = fresh_id("rr");
    let reserve_req = json!({
        "request_id": fresh_id("rr-new"),
        "id": rr_id,
        "expected_revision": 0,
        "routine_id": routine.id,
        "repository_id": routine.repository_id,
        "event_key": ctx.event_key,
        "trigger_source": ctx.trigger_source,
        "event_id": ctx.event_id,
        "status": "queued",
        "reason": ctx.context_summary,
        "scheduled_for": ctx.scheduled_for,
        "skipped_intervals": ctx.skipped_intervals,
        "started_at": now_unix,
    });
    let reserved = match query(store, "routines.runs.record", &reserve_req.to_string()) {
        Ok(res) => res,
        Err(err) if err.code == "duplicate_event" => {
            report.deduplicated += 1;
            return Err(err);
        }
        Err(err) => {
            report.errors += 1;
            return Err(err);
        }
    };
    let reserved_rev = reserved["item"]["revision"].as_i64().unwrap_or(1);

    // 4. Launch isolated managed run.
    match backend.launch_managed(store, routine, ctx) {
        Ok(outcome) => {
            let running_req = json!({
                "request_id": fresh_id("rr-run"),
                "id": rr_id,
                "expected_revision": reserved_rev,
                "task_id": outcome.task_id,
                "run_id": outcome.run_id,
                "status": "running",
                "reason": format!("Running in isolated worktree ({})", outcome.branch),
            });
            let updated = query(store, "routines.runs.record", &running_req.to_string())?;
            let _ = advance_routine(
                store,
                routine,
                None,
                Some(now_unix),
                Some("running"),
                Some(&format!("Launched isolated run {}", outcome.run_id)),
            );
            log::info!(
                target: "workbench",
                "routine {} launched run {} on {} at {}",
                routine.id,
                outcome.run_id,
                outcome.branch,
                outcome.head_sha
            );
            report.launched += 1;
            Ok(updated)
        }
        Err(err) => {
            let failed_req = json!({
                "request_id": fresh_id("rr-fail"),
                "id": rr_id,
                "expected_revision": reserved_rev,
                "status": "failed",
                "reason": err.message,
                "finished_at": now_unix,
            });
            let _ = query(store, "routines.runs.record", &failed_req.to_string());
            let _ = advance_routine(
                store,
                routine,
                None,
                Some(now_unix),
                Some("failed"),
                Some(&err.message),
            );
            report.errors += 1;
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_skipped_run(
    store: &Store,
    routine: &RoutineRecord,
    trigger_source: &str,
    event_key: Option<&str>,
    event_id: Option<&str>,
    scheduled_for: Option<i64>,
    skipped_intervals: i64,
    reason: &str,
    now_unix: i64,
) -> Result<Value, WorkbenchError> {
    let req = json!({
        "request_id": fresh_id("rr-skip"),
        "id": fresh_id("rr"),
        "expected_revision": 0,
        "routine_id": routine.id,
        "repository_id": routine.repository_id,
        "event_key": event_key,
        "trigger_source": trigger_source,
        "event_id": event_id,
        "status": "skipped",
        "reason": reason,
        "scheduled_for": scheduled_for,
        "skipped_intervals": skipped_intervals,
        "started_at": now_unix,
        "finished_at": now_unix,
    });
    query(store, "routines.runs.record", &req.to_string())
}

fn advance_routine(
    store: &Store,
    routine: &RoutineRecord,
    next_run_at: Option<i64>,
    last_run_at: Option<i64>,
    last_status: Option<&str>,
    last_reason: Option<&str>,
) -> Result<RoutineRecord, WorkbenchError> {
    // Re-read current revision to avoid stale conflict after concurrent edits.
    let current = query(
        store,
        "routines.get",
        &json!({ "id": routine.id }).to_string(),
    )?;
    let rev = current["item"]["revision"]
        .as_i64()
        .unwrap_or(routine.revision);
    let mut payload = json!({
        "request_id": fresh_id("rt-adv"),
        "id": routine.id,
        "expected_revision": rev,
    });
    if let Some(next) = next_run_at {
        payload["next_run_at"] = json!(next);
    }
    if let Some(last) = last_run_at {
        payload["last_run_at"] = json!(last);
    }
    if let Some(status) = last_status {
        payload["last_status"] = json!(status);
    }
    if let Some(reason) = last_reason {
        payload["last_reason"] = json!(reason);
    }
    let updated = query(store, "routines.advance", &payload.to_string())?;
    serde_json::from_value(updated["item"].clone())
        .map_err(|e| WorkbenchError::new("protocol_error", e.to_string()))
}

fn list_enabled_routines(store: &Store) -> Result<Vec<RoutineRecord>, WorkbenchError> {
    let page = query(
        store,
        "routines.list",
        &json!({ "enabled": true, "limit": 200 }).to_string(),
    )?;
    let items = page["items"]
        .as_array()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid routines page."))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(parsed) = serde_json::from_value::<RoutineRecord>(item.clone()) {
            out.push(parsed);
        }
    }
    Ok(out)
}

/// Live host backend backed by `WorkbenchState`, `repository_trust`, bounded
/// `gh` helpers, `RateGovernor::shared()`, and `terminal_launch`/`managed_run`.
pub(crate) struct HostBackend(pub WorkbenchState);

impl Backend for HostBackend {
    fn trusted(&self, checkout: &str) -> Result<bool, String> {
        if !Path::new(checkout).is_dir() {
            return Ok(false);
        }
        crate::repository_trust::inspect(checkout)
            .map(|preview| preview.scope.runs_code())
            .map_err(|error| error.into_message())
    }

    fn poll_prs(&self, checkout: &str) -> GitHubRoutinePrsReport {
        crate::github::watch_pull_requests_for_routines(checkout)
    }

    fn poll_ci_runs(&self, checkout: &str) -> GitHubRunsReport {
        crate::github::watch_workflow_runs_report(checkout)
    }

    fn rate_governor(&self) -> &RateGovernor {
        RateGovernor::shared()
    }

    fn launch_managed(
        &self,
        store: &Store,
        routine: &RoutineRecord,
        ctx: &LaunchContext,
    ) -> Result<LaunchOutcome, WorkbenchError> {
        let repo_res = query(
            store,
            "repositories.get",
            &json!({ "id": routine.repository_id }).to_string(),
        )?;
        let repo_rev = repo_res["item"]["revision"].as_u64().unwrap_or(1);

        let task_id = fresh_id("rtask");
        let title = format!("[Routine] {}", routine.name);
        let mut description = routine.prompt.clone();
        description.push_str("\n\n---\nRoutine trigger: ");
        description.push_str(&ctx.context_summary);
        if let Some(url) = &ctx.context_url {
            description.push_str("\nReference: ");
            description.push_str(url);
        }

        let task_req = json!({
            "request_id": fresh_id("rt-task"),
            "id": task_id,
            "expected_revision": 0,
            "title": title,
            "description": description,
            "kind": "chore",
            "status": "ready",
            "priority": 2,
            "labels": ["routine"],
            "repository_ids": [routine.repository_id],
            "primary_repository_id": routine.repository_id,
            "position": 0,
        });
        let created_task = query(store, "items.put", &task_req.to_string())?;
        let task_rev = created_task["item"]["revision"].as_u64().unwrap_or(1);

        let run_id = fresh_id("rrun");
        let prep_req = json!({
            "id": run_id,
            "request_id": fresh_id("rt-prep"),
            "task_id": task_id,
            "source_revision": task_rev,
            "repository_id": routine.repository_id,
            "repository_revision": repo_rev,
            "provider": routine.provider,
            "permission_mode": routine.permission_mode,
            "acknowledge_bypass": false,
            "repo_path": routine.repo_path,
            "worktree": true,
        });
        let prepared = terminal_launch::prepare_managed(&self.0, &prep_req.to_string())?;
        let branch = prepared["item"]["head_ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .unwrap_or("worktree")
            .to_string();
        let head_sha = prepared["item"]["head_oid"]
            .as_str()
            .unwrap_or(ZERO_SHA)
            .to_string();

        let launch_req = json!({ "id": run_id });
        managed_run::launch(&self.0, &launch_req.to_string())?;

        Ok(LaunchOutcome {
            task_id,
            run_id,
            branch,
            head_sha,
        })
    }

    fn wake_notifications(&self) {
        self.0.wake_notifications();
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_now(&self) -> i64 {
        intake::now_millis() / 1000
    }

    fn cancelled(&self) -> bool {
        self.0.check_open().is_err()
    }
}

/// Host-only RPC entry point for `routines.run_now`.
pub(super) fn run_now(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RunNowInput {
        id: String,
    }
    let parsed: RunNowInput = serde_json::from_str(raw_input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !is_record_id(&parsed.id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "id must be a valid routine identifier",
        ));
    }
    let routine: RoutineRecord = state.with_store(|store| {
        let res = query(
            store,
            "routines.get",
            &json!({ "id": parsed.id }).to_string(),
        )?;
        serde_json::from_value(res["item"].clone())
            .map_err(|e| WorkbenchError::new("protocol_error", e.to_string()))
    })?;

    let backend = HostBackend(state.clone());
    let ctx = LaunchContext {
        trigger_source: "manual".into(),
        event_key: None,
        event_id: None,
        scheduled_for: None,
        skipped_intervals: 0,
        context_summary: "Manual Run now trigger".into(),
        context_url: None,
    };
    let mut report = SweepReport::default();
    let store = state.open_writable_upgraded()?;
    execute_routine_launch(
        &store,
        &backend,
        &routine,
        &ctx,
        backend.unix_now(),
        &mut report,
    )
}

#[derive(Debug, Serialize)]
struct RoutineRuntimeStatus {
    id: String,
    trusted: bool,
    trust_reason: String,
    provider_backoff_ms: u64,
    provider_in_flight: usize,
    provider_cap: usize,
}

/// Host-only RPC entry point for `routines.status`.
pub(super) fn status(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    if !raw_input.trim().is_empty() && raw_input.trim() != "{}" {
        let parsed: Value = serde_json::from_str(raw_input)
            .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
        if !parsed.is_object() {
            return Err(WorkbenchError::new(
                "invalid_input",
                "routines.status expects a JSON object",
            ));
        }
    }
    let routines = state.with_store(|store| {
        let page = query(store, "routines.list", &json!({ "limit": 200 }).to_string())?;
        let mut out = Vec::new();
        if let Some(items) = page["items"].as_array() {
            for item in items {
                if let Ok(parsed) = serde_json::from_value::<RoutineRecord>(item.clone()) {
                    out.push(parsed);
                }
            }
        }
        Ok(out)
    })?;
    let backend = HostBackend(state.clone());
    let gov = backend.rate_governor();
    let mut statuses = Vec::with_capacity(routines.len());
    for routine in routines {
        let (trusted, trust_reason) = match backend.trusted(&routine.repo_path) {
            Ok(true) => (true, String::new()),
            Ok(false) => (
                false,
                "Repository is not trusted; approve it in Repository Trust before running routines."
                    .to_string(),
            ),
            Err(err) => (false, format!("Repository trust could not be verified: {err}")),
        };
        let snap = gov.snapshot(&routine.provider);
        statuses.push(RoutineRuntimeStatus {
            id: routine.id,
            trusted,
            trust_reason,
            provider_backoff_ms: snap.backoff_remaining_ms,
            provider_in_flight: snap.in_flight,
            provider_cap: snap.max_concurrent,
        });
    }
    Ok(json!({ "ok": true, "items": statuses }))
}

/// Installs the host-owned routine scheduler loop alongside `ci_watch::install`.
pub(crate) fn install(host: WorkbenchState) {
    if let Err(error) = crate::supervisor::spawn_service("workbench-routine-scheduler", move || {
        let backend = HostBackend(host.clone());
        let mut scheduler = Scheduler::default();
        let mut held: Option<(Store, super::store_probe::FileId)> = None;
        while host.check_open().is_ok() {
            if let Some(open) = watcher_store(&host, &mut held) {
                let report = scheduler.sweep(open, &backend);
                if report != SweepReport::default() {
                    log::info!(target: "workbench", "routine scheduler: {report:?}");
                }
            }
            std::thread::sleep(SWEEP_PERIOD);
        }
    }) {
        log::warn!(target: "workbench", "routine scheduler did not start: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::rate_governor::RateGovernorConfig;
    use std::cell::{Cell, RefCell};

    struct MockBackend {
        trusted_paths: HashSet<String>,
        prs: Vec<RoutinePullRequestInfo>,
        ci_runs: Vec<WorkflowRunInfo>,
        governor: RateGovernor,
        launches: RefCell<Vec<(String, String)>>,
        woken: Cell<usize>,
        now_instant: Instant,
        now_unix: Cell<i64>,
    }

    impl MockBackend {
        fn new(now_unix: i64) -> Self {
            Self {
                trusted_paths: HashSet::new(),
                prs: Vec::new(),
                ci_runs: Vec::new(),
                governor: RateGovernor::new(RateGovernorConfig::default()),
                launches: RefCell::new(Vec::new()),
                woken: Cell::new(0),
                now_instant: Instant::now(),
                now_unix: Cell::new(now_unix),
            }
        }
    }

    impl Backend for MockBackend {
        fn trusted(&self, checkout: &str) -> Result<bool, String> {
            Ok(self.trusted_paths.contains(checkout))
        }

        fn poll_prs(&self, _checkout: &str) -> GitHubRoutinePrsReport {
            GitHubRoutinePrsReport {
                checked: true,
                owner: "acme".into(),
                repo: "demo".into(),
                pull_requests: self.prs.clone(),
                error: None,
            }
        }

        fn poll_ci_runs(&self, _checkout: &str) -> GitHubRunsReport {
            GitHubRunsReport {
                available: true,
                checked: true,
                cli_present: true,
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "demo".into(),
                runs: self.ci_runs.clone(),
                truncated: false,
                total_count: None,
                has_more: false,
                next_cursor: None,
                error: None,
                went_red: Vec::new(),
            }
        }

        fn rate_governor(&self) -> &RateGovernor {
            &self.governor
        }

        fn launch_managed(
            &self,
            store: &Store,
            routine: &RoutineRecord,
            ctx: &LaunchContext,
        ) -> Result<LaunchOutcome, WorkbenchError> {
            self.launches
                .borrow_mut()
                .push((routine.id.clone(), ctx.trigger_source.clone()));
            let task_id = fresh_id("mtask");
            let run_id = fresh_id("mrun");
            query(
                store,
                "items.put",
                &json!({
                    "request_id": fresh_id("req-t"),
                    "id": task_id,
                    "expected_revision": 0,
                    "title": format!("[Routine] {}", routine.name),
                    "description": routine.prompt,
                    "kind": "chore",
                    "status": "ready",
                    "priority": 2,
                    "repository_ids": [routine.repository_id],
                    "primary_repository_id": routine.repository_id,
                    "position": 0,
                })
                .to_string(),
            )?;
            let git_common = Path::new(&routine.repo_path).join(".git");
            let git_dir = git_common.join("worktrees").join(&run_id);
            let _ = std::fs::create_dir_all(&git_dir);
            query(
                store,
                "runs.prepare",
                &json!({
                    "request_id": fresh_id("req-r"),
                    "id": run_id,
                    "expected_revision": 0,
                    "task_id": task_id,
                    "source_revision": 1,
                    "repository_id": routine.repository_id,
                    "repository_revision": 1,
                    "kind": "managed",
                    "provider": routine.provider,
                    "permission_mode": routine.permission_mode,
                    "cwd": routine.repo_path,
                    "git_dir": git_dir.to_string_lossy(),
                    "git_common_dir": git_common.to_string_lossy(),
                    "head_oid": ZERO_SHA,
                    "head_ref": format!("refs/heads/gitpulse/{task_id}-{run_id}"),
                    "max_active_runs": 4,
                })
                .to_string(),
            )?;
            Ok(LaunchOutcome {
                task_id,
                branch: format!("gitpulse/routine-{run_id}"),
                run_id,
                head_sha: ZERO_SHA.to_string(),
            })
        }

        fn wake_notifications(&self) {
            self.woken.set(self.woken.get() + 1);
        }

        fn now(&self) -> Instant {
            self.now_instant
        }

        fn unix_now(&self) -> i64 {
            self.now_unix.get()
        }

        fn cancelled(&self) -> bool {
            false
        }
    }

    /// The checkout the seeded repository is registered at. A run is prepared
    /// only against the Git common directory its repository was registered
    /// with, and the store resolves that directory, so it has to exist.
    fn trusted_checkout(dir: &Path) -> String {
        let checkout = dir.join("trusted-repo");
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        std::fs::canonicalize(&checkout)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    fn seed_store_with_repo(dir: &Path) -> Store {
        let store = Store::open(dir.join("wb.sqlite")).unwrap();
        store.upgrade_workbench_profile().unwrap();
        let common = Path::new(&trusted_checkout(dir)).join(".git");
        query(
            &store,
            "repositories.put",
            &json!({
                "request_id": "repo-1",
                "id": "repo-acme",
                "expected_revision": 0,
                "name": "acme/demo",
                "identity_key": format!("local:{}", common.to_string_lossy()),
                "remote_url": "https://github.com/acme/demo",
            })
            .to_string(),
        )
        .unwrap();
        store
    }

    #[test]
    fn host_only_routine_methods_are_refused_through_renderer_request() {
        let dir = tempfile::tempdir().unwrap();
        let state = WorkbenchState::for_profile(&dir.path().join("wb.sqlite"));
        let err1 = state.request("routines.runs.record", "{}").unwrap_err();
        assert_eq!(err1.code, "host_only");
        let err2 = state.request("routines.advance", "{}").unwrap_err();
        assert_eq!(err2.code, "host_only");
    }

    #[test]
    fn untrusted_repository_refuses_scheduled_and_github_routines() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_repo(dir.path());
        // Create an hourly routine whose next_run_at is in the past.
        query(
            &store,
            "routines.put",
            &json!({
                "request_id": "put-1",
                "id": "rt-untrusted",
                "expected_revision": 0,
                "name": "Morning checks",
                "repository_id": "repo-acme",
                "repo_path": "/tmp/untrusted-repo",
                "prompt": "Run tests",
                "provider": "codex",
                "permission_mode": "auto_review",
                "trigger_kind": "schedule",
                "schedule_preset": "hourly",
                "catch_up": true,
                "enabled": true,
            })
            .to_string(),
        )
        .unwrap();
        // Force next_run_at into the past.
        let now = intake::now_millis() / 1000;
        let past = now - 120;
        query(
            &store,
            "routines.advance",
            &json!({
                "request_id": "adv-1",
                "id": "rt-untrusted",
                "expected_revision": 1,
                "next_run_at": past,
            })
            .to_string(),
        )
        .unwrap();

        let backend = MockBackend::new(now);
        let mut scheduler = Scheduler::default();
        let report = scheduler.sweep(&store, &backend);
        assert_eq!(report.refused_untrusted, 1);
        assert_eq!(report.launched, 0);
        assert!(backend.launches.borrow().is_empty());

        let got = query(&store, "routines.get", r#"{"id":"rt-untrusted"}"#).unwrap();
        assert_eq!(got["item"]["last_status"], "untrusted");
    }

    #[test]
    fn rate_governor_429_backoff_refuses_launch_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_repo(dir.path());
        let now = intake::now_millis() / 1000;
        query(
            &store,
            "routines.put",
            &json!({
                "request_id": "put-rl",
                "id": "rt-rl",
                "expected_revision": 0,
                "name": "Hourly lint",
                "repository_id": "repo-acme",
                "repo_path": trusted_checkout(dir.path()),
                "prompt": "Lint code",
                "provider": "codex",
                "permission_mode": "auto_review",
                "trigger_kind": "schedule",
                "schedule_preset": "hourly",
                "catch_up": true,
                "enabled": true,
            })
            .to_string(),
        )
        .unwrap();
        query(
            &store,
            "routines.advance",
            &json!({
                "request_id": "adv-rl",
                "id": "rt-rl",
                "expected_revision": 1,
                "next_run_at": now - 60,
            })
            .to_string(),
        )
        .unwrap();

        let mut backend = MockBackend::new(now);
        backend.trusted_paths.insert(trusted_checkout(dir.path()));
        backend
            .governor
            .record_rate_limit("codex", Some(Duration::from_secs(30)));

        let mut scheduler = Scheduler::default();
        let report = scheduler.sweep(&store, &backend);
        assert_eq!(report.refused_rate_limited, 1);
        assert_eq!(report.launched, 0);

        let got = query(&store, "routines.get", r#"{"id":"rt-rl"}"#).unwrap();
        assert_eq!(got["item"]["last_status"], "rate_limited");
        assert!(got["item"]["last_reason"]
            .as_str()
            .unwrap_or("")
            .contains("429"));
    }

    #[test]
    fn missed_intervals_collapse_into_one_catchup_or_skip_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_repo(dir.path());
        // 2026-01-05 11:15 UTC; scheduled_at was 08:00 UTC -> 4 missed hourly ticks
        let base = 1_767_600_000;
        let wake = base + 3 * 3600 + 15 * 60;

        for (id, catch_up) in [("rt-catchup", true), ("rt-skip", false)] {
            query(
                &store,
                "routines.put",
                &json!({
                    "request_id": format!("put-{id}"),
                    "id": id,
                    "expected_revision": 0,
                    "name": id,
                    "repository_id": "repo-acme",
                    "repo_path": trusted_checkout(dir.path()),
                    "prompt": "Check health",
                    "provider": "codex",
                    "permission_mode": "auto_review",
                    "trigger_kind": "schedule",
                    "schedule_preset": "hourly",
                    "catch_up": catch_up,
                    "enabled": true,
                })
                .to_string(),
            )
            .unwrap();
            query(
                &store,
                "routines.advance",
                &json!({
                    "request_id": format!("adv-{id}"),
                    "id": id,
                    "expected_revision": 1,
                    "next_run_at": base,
                })
                .to_string(),
            )
            .unwrap();
        }

        let mut backend = MockBackend::new(wake);
        backend.trusted_paths.insert(trusted_checkout(dir.path()));
        let mut scheduler = Scheduler::default();
        let report = scheduler.sweep(&store, &backend);

        // rt-catchup launched once and recorded 3 skipped; rt-skip skipped all 4 with 0 launches.
        assert_eq!(report.launched, 1);
        assert_eq!(report.skipped, 2);
        assert_eq!(backend.launches.borrow().len(), 1);
        assert_eq!(backend.launches.borrow()[0].0, "rt-catchup");

        let skip_runs = query(
            &store,
            "routines.runs.list",
            r#"{"routine_id":"rt-skip","limit":10}"#,
        )
        .unwrap();
        assert_eq!(skip_runs["items"][0]["status"], "skipped");
        assert_eq!(skip_runs["items"][0]["skipped_intervals"], 4);
    }

    #[test]
    fn github_pr_filters_match_and_deduplicate_across_polls() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_repo(dir.path());
        let now = intake::now_millis() / 1000;
        query(
            &store,
            "routines.put",
            &json!({
                "request_id": "put-pr",
                "id": "rt-pr",
                "expected_revision": 0,
                "name": "PR triage",
                "repository_id": "repo-acme",
                "repo_path": trusted_checkout(dir.path()),
                "prompt": "Review PR",
                "provider": "claude",
                "permission_mode": "inspect",
                "trigger_kind": "github_pr",
                "github_base_branch": "main",
                "github_author": "octocat",
                "github_labels": ["triage"],
                "enabled": true,
            })
            .to_string(),
        )
        .unwrap();

        let mut backend = MockBackend::new(now);
        backend.trusted_paths.insert(trusted_checkout(dir.path()));
        backend.prs = vec![
            RoutinePullRequestInfo {
                number: 42,
                title: "Matching PR".into(),
                state: "OPEN".into(),
                head_ref: "feat/a".into(),
                base_ref: "main".into(),
                url: "https://github.com/acme/demo/pull/42".into(),
                author: "octocat".into(),
                labels: vec!["triage".into(), "bug".into()],
                updated_at: "2026-12-10T09:00:00Z".into(),
                head_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            },
            RoutinePullRequestInfo {
                number: 43,
                title: "Wrong label".into(),
                state: "OPEN".into(),
                head_ref: "feat/b".into(),
                base_ref: "main".into(),
                url: "https://github.com/acme/demo/pull/43".into(),
                author: "octocat".into(),
                labels: vec!["docs".into()],
                updated_at: "2026-12-10T09:00:00Z".into(),
                head_sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            },
        ];

        let mut scheduler = Scheduler::default();
        let r1 = scheduler.sweep(&store, &backend);
        assert_eq!(r1.launched, 1);
        assert_eq!(r1.deduplicated, 0);

        // Clear poll timer and re-poll the exact same PR -> must deduplicate!
        scheduler.repo_next_poll.clear();
        let r2 = scheduler.sweep(&store, &backend);
        assert_eq!(r2.launched, 0);
        assert_eq!(r2.deduplicated, 1);
    }

    #[test]
    fn reconciling_finished_run_creates_deduplicated_attention_inbox_notice() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_repo(dir.path());
        let now = intake::now_millis() / 1000;
        query(
            &store,
            "routines.put",
            &json!({
                "request_id": "put-rec",
                "id": "rt-rec",
                "expected_revision": 0,
                "name": "Nightly audit",
                "repository_id": "repo-acme",
                "repo_path": trusted_checkout(dir.path()),
                "prompt": "Audit deps",
                "provider": "codex",
                "permission_mode": "inspect",
                "trigger_kind": "schedule",
                "schedule_preset": "hourly",
                "enabled": true,
            })
            .to_string(),
        )
        .unwrap();
        query(
            &store,
            "routines.advance",
            &json!({
                "request_id": "adv-rec",
                "id": "rt-rec",
                "expected_revision": 1,
                "next_run_at": now - 10,
            })
            .to_string(),
        )
        .unwrap();

        let mut backend = MockBackend::new(now);
        backend.trusted_paths.insert(trusted_checkout(dir.path()));
        let mut scheduler = Scheduler::default();
        let r1 = scheduler.sweep(&store, &backend);
        assert_eq!(r1.launched, 1);

        let runs_page = query(
            &store,
            "routines.runs.list",
            r#"{"routine_id":"rt-rec","limit":5}"#,
        )
        .unwrap();
        let run_id = runs_page["items"][0]["run_id"]
            .as_str()
            .unwrap()
            .to_string();

        // Walk the attempt through the lifecycle its owner reports (claimed,
        // started, then exited with exit_code=0): the store accepts an exit
        // only from the recorded owner of a running attempt.
        let pid = std::process::id();
        let birth = crate::workbench::process_birth::read(pid).unwrap();
        query(
            &store,
            "runs.claim",
            &json!({
                "request_id": "claim-1",
                "id": run_id,
                "expected_revision": 1,
                "owner_id": "owner-1",
                "session_id": "sess-1",
                "kind": "managed",
            })
            .to_string(),
        )
        .unwrap();
        query(
            &store,
            "runs.started",
            &json!({
                "request_id": "start-1",
                "id": run_id,
                "expected_revision": 2,
                "owner_id": "owner-1",
                "session_id": "sess-1",
                "process_id": pid,
                "process_start": birth,
            })
            .to_string(),
        )
        .unwrap();
        query(
            &store,
            "runs.finish",
            &json!({
                "request_id": "fin-1",
                "id": run_id,
                "expected_revision": 3,
                "owner_id": "owner-1",
                "session_id": "sess-1",
                "outcome": "exited",
                "exit_code": 0,
                "reason": "the routine's agent exited",
            })
            .to_string(),
        )
        .unwrap();

        let r2 = scheduler.sweep(&store, &backend);
        assert_eq!(r2.reconciled, 1);
        assert_eq!(r2.signals_recorded, 1);
        assert_eq!(backend.woken.get(), 1);

        let inbox = query(
            &store,
            "attention.list",
            r#"{"filter":"active","limit":10}"#,
        )
        .unwrap();
        let routine_notices: Vec<&Value> = inbox["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "run_routine_completed")
            .collect();
        assert_eq!(routine_notices.len(), 1);
        assert_eq!(routine_notices[0]["signal"]["source"], "routine");
        assert_eq!(routine_notices[0]["signal"]["workflow"], "Nightly audit");
    }
}
