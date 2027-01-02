// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Workflow runs, job logs and local checks: their words, and what can be done to them.

use super::text::LIST_PREVIEW_ROWS;
use crate::wire::{
    CheckRunLogsReport, CiLocalReport, GitHubRemoteOption, PullRequestCheckRun, RunOutcome,
    WorkflowRunInfo,
};

pub fn can_rerun(run: &WorkflowRunInfo) -> bool {
    run.status.eq_ignore_ascii_case("completed")
}

pub fn can_cancel(run: &WorkflowRunInfo) -> bool {
    matches!(
        run.status.to_lowercase().as_str(),
        "in_progress" | "queued" | "pending" | "waiting" | "requested"
    )
}

pub fn workflow_state_label(state: &str) -> &str {
    match state {
        "disabled_manually" => "disabled",
        "disabled_inactivity" => "inactive",
        other => other,
    }
}

pub fn is_dispatchable(state: &str) -> bool {
    state == "active"
}

pub fn ci_local_verdict(report: &CiLocalReport) -> String {
    let scope = if report.test_scope.mode == "affected" && !report.test_scope.fail_closed {
        "affected tests"
    } else {
        "full suite"
    };
    if report.failed > 0 {
        let s = if report.failed == 1 { "" } else { "s" };
        return format!("{scope} failed ({} step{s})", report.failed);
    }
    if report.skipped > 0 {
        return format!("{scope} passed with {} skipped", report.skipped);
    }
    format!("{scope} passed ({} steps)", report.passed)
}

pub const COMPACT_ROW_THRESHOLD: usize = 8;

/// How many rows a collapsed list shows. Never none when there are some.
pub fn preview_len(total: usize, expanded: bool) -> usize {
    if expanded {
        total
    } else {
        total.min(LIST_PREVIEW_ROWS)
    }
}

/// Where a job is: still moving, or how it settled. `Unknown` is no verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    InFlight,
    SettledOk,
    SettledBad,
    Unknown,
}

pub fn run_phase(run: &WorkflowRunInfo) -> Phase {
    match run.outcome {
        RunOutcome::InFlight => Phase::InFlight,
        RunOutcome::Passed => Phase::SettledOk,
        RunOutcome::Failed | RunOutcome::Cancelled => Phase::SettledBad,
        RunOutcome::NeedsPerson | RunOutcome::Unknown => Phase::Unknown,
    }
}

pub fn run_state_label(run: &WorkflowRunInfo) -> String {
    let status = run.status.trim().to_lowercase();
    let conclusion = run.conclusion.trim().to_lowercase();
    let known = match status.as_str() {
        "queued" => "Queued",
        "in_progress" => "Running",
        "requested" => "Requested",
        "waiting" => "Waiting",
        "pending" => "Pending",
        "" => "Unknown (no status reported)",
        "completed" => match conclusion.as_str() {
            "" => "Completed (no conclusion reported)",
            "success" => "Passed",
            "failure" => "Failed",
            "cancelled" => "Canceled",
            "timed_out" => "Timed out",
            "startup_failure" => "Startup failed",
            "neutral" => "Neutral",
            "skipped" => "Skipped",
            "stale" => "Stale",
            "action_required" => "Action required",
            other => return format!("Unknown ({other})"),
        },
        other => return format!("Unknown ({other})"),
    };
    known.to_string()
}

/// A ref GitHub's compare page can take in its address.
pub fn is_compare_ref(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(char::is_whitespace)
        && !value.contains("...")
        && !value.contains(['?', '#'])
}

/// The branch as the compare page must name it: a fork's branch needs its owner.
pub fn compare_head(branch: &str, remotes: &[GitHubRemoteOption], pushed_to: &str) -> String {
    let used = remotes.iter().find(|remote| remote.selected);
    let origin = remotes.iter().find(|remote| remote.name == pushed_to);
    match (used, origin) {
        (Some(used), Some(origin))
            if !branch.is_empty()
                && used.host.eq_ignore_ascii_case(&origin.host)
                && !used.owner.eq_ignore_ascii_case(&origin.owner) =>
        {
            format!("{}:{branch}", origin.owner)
        }
        _ => branch.to_string(),
    }
}

/// As `encodeURIComponent` writes it.
pub fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// GitHub's page for a new pull request, or `None` when it would name the wrong thing.
pub fn compare_url(html_url: &str, base: &str, head: &str) -> Option<String> {
    let repo = html_url.trim().trim_end_matches('/');
    let path = repo
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .and_then(|_| repo.get(8..))?;
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || part.contains(char::is_whitespace))
        || !is_compare_ref(base)
        || !is_compare_ref(head)
        || base == head
    {
        return None;
    }
    Some(format!(
        "{repo}/compare/{}...{}?expand=1",
        encode_component(base),
        encode_component(head)
    ))
}

/// An error line in a job log. `step` is `None` in the raw end of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogError {
    pub step: Option<usize>,
    pub line: usize,
    pub text: String,
}

pub fn is_log_error(line: &str) -> bool {
    let text = line.trim();
    text.starts_with("##[error]")
        || (text.contains("Process completed with exit code ")
            && !text.contains("Process completed with exit code 0"))
        || ["Error: ", "error[E", "error:", "FAIL "]
            .iter()
            .any(|start| text.starts_with(start))
        || text.contains("panicked at ")
}

/// The line without the time GitHub puts before it.
pub fn without_timestamp(line: &str) -> &str {
    let Some((first, rest)) = line.split_once(' ') else {
        return line;
    };
    let bytes = first.as_bytes();
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    let is_time = bytes.len() > 12
        && [0, 1, 2, 3, 5, 6, 8, 9].into_iter().all(digit)
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[bytes.len() - 1] == b'Z'
        && bytes[11..bytes.len() - 1]
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'));
    if is_time {
        rest
    } else {
        line
    }
}

pub fn log_errors(report: &CheckRunLogsReport, query: &str) -> Vec<LogError> {
    if !report.available {
        return Vec::new();
    }
    let needle = query.trim().to_lowercase();
    let hit = |step: Option<usize>, line: usize, raw: &str| {
        let text = without_timestamp(raw);
        (is_log_error(text) && text.to_lowercase().contains(&needle)).then(|| LogError {
            step,
            line,
            text: text.to_string(),
        })
    };
    let mut found = Vec::new();
    for (at, step) in report.steps.iter().enumerate() {
        let lines = step.lines.iter().enumerate();
        found.extend(lines.filter_map(|(line, raw)| hit(Some(at), line, raw)));
    }
    if found.is_empty() {
        let lines = report.log_tail.split('\n').enumerate();
        found.extend(lines.filter_map(|(line, raw)| hit(None, line, raw)));
    }
    found
}

/// The next error, going round at either end.
pub fn step_error(current: Option<usize>, forward: bool, total: usize) -> Option<usize> {
    if total == 0 {
        return None;
    }
    Some(match (current, forward) {
        (None, true) => 0,
        (None, false) => total - 1,
        (Some(at), true) => (at + 1) % total,
        (Some(at), false) => (at + total - 1) % total,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CheckAction {
    RerunFailed {
        run_id: u64,
        workflow: String,
    },
    RerunJob {
        run_id: u64,
        job_id: u64,
        workflow: String,
        job: String,
    },
    CancelRun {
        run_id: u64,
        workflow: String,
    },
}

/// Words for a question, before something is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    pub message: String,
    pub confirm: String,
    pub destructive: bool,
}

impl CheckAction {
    /// For "Could not …": the verb and what it was about.
    pub fn failure(&self) -> (&'static str, &str) {
        match self {
            Self::RerunFailed { workflow, .. } => ("re-run the failed jobs of", workflow),
            Self::RerunJob { job, .. } => ("re-run", job),
            Self::CancelRun { workflow, .. } => ("cancel", workflow),
        }
    }

    pub fn done(&self) -> String {
        match self {
            Self::RerunFailed { workflow, .. } => {
                format!("Re-running the failed jobs of {workflow}.")
            }
            Self::RerunJob { job, .. } => format!("Re-running {job}."),
            Self::CancelRun { workflow, .. } => format!("Asked GitHub to cancel {workflow}."),
        }
    }

    pub fn question(&self, repository: &str) -> Question {
        let place = format!("This is done on GitHub ({repository}) under your account.");
        let (title, confirm, body, destructive) = match self {
            Self::RerunFailed { run_id, workflow } => (
                "Re-run Failed Jobs",
                "Re-run Failed Jobs",
                format!("Re-run every failed job of {workflow} (workflow run {run_id}), and the jobs that depend on them?"),
                false,
            ),
            Self::RerunJob { run_id, workflow, job, .. } => (
                "Re-run Job",
                "Re-run Job",
                format!("Re-run the job {job} of {workflow} (workflow run {run_id}), and the jobs that depend on it?"),
                false,
            ),
            Self::CancelRun { run_id, workflow } => (
                "Cancel Workflow Run",
                "Cancel Run",
                format!("Cancel {workflow} (workflow run {run_id})?\n\nEvery job of this run that has not finished stops, not only this one."),
                true,
            ),
        };
        Question {
            title: title.into(),
            message: format!("{body}\n\n{place}"),
            confirm: confirm.into(),
            destructive,
        }
    }
}

fn workflow_of(check: &PullRequestCheckRun, run_id: u64) -> String {
    if check.workflow_name.is_empty() {
        format!("run {run_id}")
    } else {
        check.workflow_name.clone()
    }
}

fn is_unfinished(checks: &[PullRequestCheckRun], run_id: u64) -> bool {
    checks
        .iter()
        .any(|check| check.bucket == "pending" && check.workflow_run_id == Some(run_id))
}

/// What one check's row offers: a re-run, or a cancel while it is running.
pub fn check_row_action(
    check: &PullRequestCheckRun,
    checks: &[PullRequestCheckRun],
) -> Option<CheckAction> {
    let run_id = check.workflow_run_id.filter(|id| *id != 0)?;
    if !check.is_actions_job {
        return None;
    }
    let workflow = workflow_of(check, run_id);
    if check.bucket == "pending" {
        return Some(CheckAction::CancelRun { run_id, workflow });
    }
    // GitHub refuses to re-run a job while its run is still going.
    let job_id = check.check_run_id.filter(|id| *id != 0)?;
    (!is_unfinished(checks, run_id)).then(|| CheckAction::RerunJob {
        run_id,
        job_id,
        workflow,
        job: check.name.clone(),
    })
}

/// One action per finished run that has failed jobs.
pub fn failed_run_actions(checks: &[PullRequestCheckRun]) -> Vec<CheckAction> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for check in checks {
        let Some(run_id) = check.workflow_run_id.filter(|id| *id != 0) else {
            continue;
        };
        if check.bucket != "fail"
            || !check.is_actions_job
            || seen.contains(&run_id)
            || is_unfinished(checks, run_id)
        {
            continue;
        }
        seen.push(run_id);
        out.push(CheckAction::RerunFailed {
            run_id,
            workflow: workflow_of(check, run_id),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{CheckLogStep, CiTestScope};

    fn run(status: &str, conclusion: &str) -> WorkflowRunInfo {
        WorkflowRunInfo {
            status: status.into(),
            conclusion: conclusion.into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_a_finished_run_reruns_and_only_a_moving_one_cancels() {
        for status in ["completed", "COMPLETED"] {
            assert!(can_rerun(&run(status, "")));
        }
        for status in ["in_progress", "queued", ""] {
            assert!(!can_rerun(&run(status, "")));
        }
        for status in [
            "in_progress",
            "queued",
            "pending",
            "waiting",
            "requested",
            "QUEUED",
        ] {
            assert!(can_cancel(&run(status, "")), "{status}");
        }
        for status in ["completed", "cancelled", "failure", ""] {
            assert!(!can_cancel(&run(status, "")), "{status}");
        }
    }

    #[test]
    fn workflow_states_have_words() {
        assert_eq!(workflow_state_label("active"), "active");
        assert_eq!(workflow_state_label("disabled_manually"), "disabled");
        assert_eq!(workflow_state_label("disabled_inactivity"), "inactive");
        assert_eq!(workflow_state_label("deleted_foo"), "deleted_foo");
        assert!(is_dispatchable("active"));
        assert!(!is_dispatchable("disabled_manually") && !is_dispatchable(""));
    }

    #[test]
    fn local_checks_fail_loudly_first() {
        let report = |passed, failed, skipped| CiLocalReport {
            passed,
            failed,
            skipped,
            ..Default::default()
        };
        assert_eq!(
            ci_local_verdict(&report(2, 1, 3)),
            "full suite failed (1 step)"
        );
        assert_eq!(
            ci_local_verdict(&report(1, 2, 0)),
            "full suite failed (2 steps)"
        );
        assert_eq!(
            ci_local_verdict(&report(5, 0, 1)),
            "full suite passed with 1 skipped"
        );
        assert_eq!(
            ci_local_verdict(&report(6, 0, 0)),
            "full suite passed (6 steps)"
        );
        let scoped = |mode: &str, fail_closed| CiLocalReport {
            test_scope: CiTestScope {
                mode: mode.into(),
                fail_closed,
                ..Default::default()
            },
            ..report(2, 0, 0)
        };
        assert_eq!(
            ci_local_verdict(&scoped("affected", false)),
            "affected tests passed (2 steps)"
        );
        assert_eq!(
            ci_local_verdict(&scoped("affected", true)),
            "full suite passed (2 steps)"
        );
        assert_eq!(
            ci_local_verdict(&scoped("full_suite", true)),
            "full suite passed (2 steps)"
        );
    }

    #[test]
    fn a_preview_never_hides_everything() {
        assert_eq!(preview_len(50, false), 5);
        assert_eq!(preview_len(50, true), 50);
        assert_eq!(preview_len(0, false), 0);
        assert_eq!(preview_len(3, false), 3);
    }

    #[test]
    fn the_phase_is_the_hosts_outcome_and_nothing_else() {
        for (outcome, phase) in [
            (RunOutcome::InFlight, Phase::InFlight),
            (RunOutcome::Passed, Phase::SettledOk),
            (RunOutcome::Failed, Phase::SettledBad),
            (RunOutcome::Cancelled, Phase::SettledBad),
            (RunOutcome::NeedsPerson, Phase::Unknown),
            (RunOutcome::Unknown, Phase::Unknown),
        ] {
            let run = WorkflowRunInfo {
                outcome,
                ..run("completed", "success")
            };
            assert_eq!(run_phase(&run), phase);
        }
        let newer: RunOutcome = serde_json::from_str("\"quarantined\"").unwrap();
        assert_eq!(newer, RunOutcome::Unknown);
    }

    #[test]
    fn every_word_gh_documents_has_a_label() {
        for status in ["queued", "in_progress", "requested", "waiting", "pending"] {
            assert!(!run_state_label(&run(status, "")).starts_with("Unknown"));
        }
        for conclusion in [
            "action_required",
            "cancelled",
            "failure",
            "neutral",
            "skipped",
            "stale",
            "startup_failure",
            "success",
            "timed_out",
        ] {
            assert!(!run_state_label(&run("completed", conclusion)).starts_with("Unknown"));
        }
        assert!(run_state_label(&run("completed", "")).contains("no conclusion"));
        assert!(run_state_label(&run("", "")).contains("no status"));
        assert_eq!(
            run_state_label(&run("completed", "teleported")),
            "Unknown (teleported)"
        );
        assert_eq!(run_state_label(&run(" COMPLETED ", " Success ")), "Passed");
    }

    #[test]
    fn compare_refs_cannot_break_the_address() {
        for good in ["main", "feat/x", "claude/session-1"] {
            assert!(is_compare_ref(good));
        }
        for bad in [
            "",
            "feat x",
            "a...b",
            "main?expand=1",
            "main#diff",
            "feat\nmain",
        ] {
            assert!(!is_compare_ref(bad), "{bad}");
        }
    }

    fn remote(name: &str, owner: &str, selected: bool) -> GitHubRemoteOption {
        GitHubRemoteOption {
            name: name.into(),
            host: "github.com".into(),
            owner: owner.into(),
            repo: "app".into(),
            selected,
        }
    }

    #[test]
    fn a_forks_branch_is_named_with_its_owner() {
        let remotes = [
            remote("origin", "me", false),
            remote("upstream", "acme", true),
        ];
        assert_eq!(compare_head("feat/x", &remotes, "origin"), "me:feat/x");
        assert_eq!(
            compare_url("https://github.com/acme/app", "main", "me:feat/x").unwrap(),
            "https://github.com/acme/app/compare/main...me%3Afeat%2Fx?expand=1"
        );
        let own = [
            remote("origin", "me", true),
            remote("upstream", "acme", false),
        ];
        assert_eq!(compare_head("feat", &own, "origin"), "feat");
        assert_eq!(compare_head("feat", &[], "origin"), "feat");
        assert_eq!(compare_head("", &remotes, "origin"), "");
    }

    #[test]
    fn the_compare_address_is_refused_when_it_would_mislead() {
        let app = "https://github.com/acme/app";
        assert_eq!(
            compare_url(&format!("{app}/"), "main", "feat/x").unwrap(),
            "https://github.com/acme/app/compare/main...feat%2Fx?expand=1"
        );
        for (url, base, head) in [
            ("", "main", "feat"),
            (app, "main", "main"),
            (app, "", "feat"),
            ("javascript:alert(1)", "main", "feat"),
            (app, "a...b", "feat"),
            ("http://github.com/acme/app", "main", "feat"),
        ] {
            assert_eq!(compare_url(url, base, head), None, "{url} {base} {head}");
        }
    }

    fn step(name: &str, lines: &[&str]) -> CheckLogStep {
        CheckLogStep {
            name: name.into(),
            lines: lines.iter().map(|line| line.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn log_errors_are_found_by_step_and_narrowed() {
        let log = CheckRunLogsReport {
            available: true,
            steps: vec![
                step("a", &["fine", "error: one"]),
                step("b", &["##[error]Process completed with exit code 1."]),
            ],
            ..Default::default()
        };
        let all = log_errors(&log, "");
        assert_eq!((all[0].step, all[0].line), (Some(0), 1));
        assert_eq!((all[1].step, all[1].line), (Some(1), 0));
        assert_eq!(log_errors(&log, " ONE ").len(), 1);
    }

    #[test]
    fn an_error_only_in_the_raw_end_is_found() {
        let log = CheckRunLogsReport {
            available: true,
            steps: vec![step("a", &["fine"])],
            log_tail: "2026-12-28T21:55:34.0413584Z fine\n2026-12-28T21:55:34.5068952Z ##[error]Process completed with exit code 1.".into(),
            ..Default::default()
        };
        assert_eq!(
            log_errors(&log, ""),
            [LogError {
                step: None,
                line: 1,
                text: "##[error]Process completed with exit code 1.".into()
            }]
        );
        let unread = CheckRunLogsReport {
            log_tail: "error: x".into(),
            ..Default::default()
        };
        assert!(log_errors(&unread, "").is_empty());
    }

    #[test]
    fn stepping_through_errors_goes_round() {
        assert_eq!(step_error(None, true, 3), Some(0));
        assert_eq!(step_error(None, false, 3), Some(2));
        assert_eq!(step_error(Some(2), true, 3), Some(0));
        assert_eq!(step_error(Some(0), false, 3), Some(2));
        assert_eq!(step_error(Some(0), true, 0), None);
    }

    fn check(name: &str, bucket: &str, run: Option<u64>) -> PullRequestCheckRun {
        PullRequestCheckRun {
            name: name.into(),
            bucket: bucket.into(),
            workflow_run_id: run,
            check_run_id: Some(70),
            is_actions_job: run.is_some(),
            workflow_name: "CI".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_check_offers_only_what_github_would_take() {
        let failed = check("test", "fail", Some(7));
        let running = check("lint", "pending", Some(7));
        let other = check("vercel", "fail", None);
        let job = check_row_action(&failed, std::slice::from_ref(&failed)).unwrap();
        assert_eq!(job.failure(), ("re-run", "test"));
        assert_eq!(
            check_row_action(&failed, &[failed.clone(), running.clone()]),
            None
        );
        assert!(matches!(
            check_row_action(&running, std::slice::from_ref(&running)),
            Some(CheckAction::CancelRun { run_id: 7, .. })
        ));
        assert_eq!(check_row_action(&other, std::slice::from_ref(&other)), None);
    }

    #[test]
    fn failed_runs_are_offered_once_each_when_finished() {
        let checks = [
            check("a", "fail", Some(7)),
            check("b", "fail", Some(7)),
            check("c", "fail", Some(8)),
            check("d", "pending", Some(8)),
        ];
        assert_eq!(
            failed_run_actions(&checks),
            [CheckAction::RerunFailed {
                run_id: 7,
                workflow: "CI".into()
            }]
        );
        let mut unnamed = check("a", "fail", Some(9));
        unnamed.workflow_name.clear();
        assert_eq!(
            failed_run_actions(&[unnamed])[0].done(),
            "Re-running the failed jobs of run 9."
        );
    }

    #[test]
    fn a_cancel_names_the_run_and_says_it_stops_every_job() {
        let action = CheckAction::CancelRun {
            run_id: 7,
            workflow: "CI".into(),
        };
        let asked = action.question("acme/app");
        assert!(asked.destructive);
        assert!(asked.message.contains("workflow run 7"));
        assert!(asked.message.contains("not only this one"));
        assert!(asked
            .message
            .contains("GitHub (acme/app) under your account"));
    }
}
