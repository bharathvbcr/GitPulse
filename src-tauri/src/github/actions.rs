// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub Actions CI/CD: listing, dispatching, re-running and cancelling.
//!
//! Read-only context (runs, releases) lives in `super`; everything here is an
//! action against the repository's workflows, so every mutating call is
//! policy-gated: the command wrappers build the exact argv the executor will
//! run via the same `*_argv` builders this module owns, and a refusal happens
//! before the first byte leaves the process.
//!
//! Repo pinning is `super::gh_repo_flags`, gh's documented `[HOST/]OWNER/REPO`
//! form for `-R`; these subcommands have no separate `--hostname` flag.

use super::outcome::{classify, RunOutcome};
use super::{
    discover_github_remote, gh_cli_reported_present, gh_unavailable_reason, probe_gh_cli,
    sanitize_gh_title, GitHubRepoRef, MAX_GH_ERROR_BYTES,
};
use crate::engine::git_cli::validate_repo;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::process::capture_command;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const GH_CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound on workflows shown. One extra row is fetched so a capped list
/// is reported instead of silently looking complete.
pub const WORKFLOW_DISPLAY_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowInfo {
    pub id: u64,
    pub name: String,
    /// Repository-relative workflow file path (e.g.
    /// `.github/workflows/ci.yml`). This — not the human name — is what the
    /// UI passes back to `workflow run`: it is stable and argv-safe.
    pub path: String,
    /// GitHub's state vocabulary: `active`, `disabled_manually`,
    /// `disabled_inactivity`.
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowsReport {
    pub available: bool,
    pub cli_present: bool,
    pub workflows: Vec<WorkflowInfo>,
    pub truncated: bool,
    pub error: Option<String>,
}

impl WorkflowsReport {
    pub fn unavailable(cli_present: bool, error: Option<String>) -> Self {
        WorkflowsReport {
            available: false,
            cli_present,
            workflows: Vec::new(),
            truncated: false,
            error,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GhWorkflow {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    state: String,
}

/// Leading argv for `gh workflow list`, before the repo-pinning flags.
fn workflow_list_leading_args(fetch_limit: &str) -> Vec<String> {
    [
        "workflow",
        "list",
        "--limit",
        fetch_limit,
        "--json",
        "id,name,path,state",
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect()
}

pub fn parse_workflow_list(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<WorkflowInfo>, bool), String> {
    let mut workflows: Vec<GhWorkflow> = serde_json::from_slice(stdout)
        .map_err(|error| format!("could not parse gh workflow output: {error}"))?;
    let truncated = workflows.len() > display_limit;
    workflows.truncate(display_limit);
    Ok((
        workflows
            .into_iter()
            .map(|wf| WorkflowInfo {
                id: wf.id,
                name: if wf.name.trim().is_empty() {
                    // A workflow file with no top-level `name:` falls back to
                    // its file name in the UI; empty would render as nothing.
                    workflow_file_label(&wf.path)
                } else {
                    wf.name
                },
                path: wf.path,
                state: wf.state,
            })
            .collect(),
        truncated,
    ))
}

/// `.github/workflows/release.yml` → `release.yml`.
fn workflow_file_label(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

pub fn list_workflows(remote: &GitHubRepoRef) -> Result<(Vec<WorkflowInfo>, bool), CommandError> {
    let fetch_limit = (WORKFLOW_DISPLAY_LIMIT + 1).to_string();
    let mut args = workflow_list_leading_args(&fetch_limit);
    args.extend(super::gh_repo_flags(remote));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let stdout = capture_command("gh", &refs, None, GH_CALL_TIMEOUT, &[])?;
    if !stdout.success {
        let err = crate::engine::process::byte_tail(&stdout.stderr, MAX_GH_ERROR_BYTES);
        return Err(if err.is_empty() {
            format!("gh exited {}", stdout.status_code).into()
        } else {
            err.trim().to_string().into()
        });
    }
    parse_workflow_list(&stdout.stdout, WORKFLOW_DISPLAY_LIMIT).map_err(CommandError::from)
}

/// Upper bound for a workflow selector passed to `gh workflow run`. Real
/// paths and names are far shorter; this caps crafted input before it can
/// reach argv or logs.
const MAX_SELECTOR_LEN: usize = 200;

/// Validates a `gh workflow run` selector (workflow file path or name).
///
/// The selector is one argv element — never shell-interpolated — so spaces
/// inside workflow *names* are legitimate and allowed. What must never pass:
/// flag-shaped values (`-f`, `--repo=evil`) that gh would re-parse as flags,
/// control characters that corrupt argv and logs, and unbounded payloads.
pub fn validate_workflow_selector(selector: &str) -> Result<String, String> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err("Workflow selector must not be empty".into());
    }
    if trimmed.len() > MAX_SELECTOR_LEN {
        return Err(format!(
            "Workflow selector exceeds the {MAX_SELECTOR_LEN} character limit"
        ));
    }
    if trimmed.starts_with('-') {
        return Err("Workflow selector must not start with '-'".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Workflow selector contains control characters".into());
    }
    Ok(trimmed.to_string())
}

/// The exact argv [`trigger_workflow`] runs — program name included — so
/// the command gate judges the real line and executor cannot drift from it.
pub fn trigger_workflow_argv(
    remote: &GitHubRepoRef,
    selector: &str,
    r#ref: &str,
) -> Result<Vec<String>, CommandError> {
    let selector = validate_workflow_selector(selector)?;
    // A ref reaches gh as `--ref <value>`; git's own ref rules are the right
    // vocabulary here and already refuse flag-shaped or malformed names.
    validate_ref_name(r#ref)?;
    let mut args = vec![
        "gh".to_string(),
        "workflow".to_string(),
        "run".to_string(),
        selector,
        "--ref".to_string(),
        r#ref.to_string(),
    ];
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

pub fn trigger_workflow(
    repo_path: &str,
    remote: &GitHubRepoRef,
    selector: &str,
    r#ref: &str,
) -> Result<String, CommandError> {
    let args = trigger_workflow_argv(remote, selector, r#ref)?;
    run_gh_in(repo_path, &args)
}

/// Target scope when re-running a GitHub Actions workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RerunMode {
    /// Re-run every job in the workflow run (`gh run rerun <run_id>`).
    #[default]
    All,
    /// Re-run only failed jobs in the workflow run (`gh run rerun <run_id> --failed`).
    Failed,
    /// Re-run a single job (`gh run rerun --job <job_id>`).
    Job(u64),
}

impl RerunMode {
    /// Resolves optional IPC parameters into a [`RerunMode`].
    pub fn from_ipc(mode: Option<&str>, job_id: Option<u64>) -> Result<Self, String> {
        // A job id with a mode that ignores it would re-run more than was asked.
        match (mode.unwrap_or("all"), job_id) {
            ("all", None) => Ok(Self::All),
            ("failed", None) => Ok(Self::Failed),
            ("job", Some(id)) => Ok(Self::Job(id)),
            ("job", None) => Err("Re-running one job needs its id".into()),
            ("all" | "failed", Some(_)) => {
                Err("A job id goes only with the rerun mode \"job\"".into())
            }
            (other, _) => Err(format!("Invalid rerun mode: {other}")),
        }
    }
}

/// The exact argv [`rerun_workflow_run`] runs.
pub fn rerun_run_argv(
    remote: &GitHubRepoRef,
    run_id: u64,
    mode: RerunMode,
) -> Result<Vec<String>, String> {
    let mut args = vec!["gh".to_string(), "run".to_string(), "rerun".to_string()];
    match mode {
        RerunMode::All => {
            validate_run_id(run_id)?;
            args.push(run_id.to_string());
        }
        RerunMode::Failed => {
            validate_run_id(run_id)?;
            args.push(run_id.to_string());
            args.push("--failed".to_string());
        }
        RerunMode::Job(job_id) => {
            validate_job_id(job_id)?;
            args.push("--job".to_string());
            args.push(job_id.to_string());
        }
    }
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

pub fn rerun_workflow_run(
    repo_path: &str,
    remote: &GitHubRepoRef,
    run_id: u64,
    mode: RerunMode,
) -> Result<String, CommandError> {
    let args = rerun_run_argv(remote, run_id, mode)?;
    run_gh_in(repo_path, &args)
}

/// The exact argv [`cancel_workflow_run`] runs.
pub fn cancel_run_argv(remote: &GitHubRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "cancel".to_string(),
        run_id.to_string(),
    ];
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

pub fn cancel_workflow_run(
    repo_path: &str,
    remote: &GitHubRepoRef,
    run_id: u64,
) -> Result<String, CommandError> {
    let args = cancel_run_argv(remote, run_id)?;
    run_gh_in(repo_path, &args)
}

/// Run ids are positive database ids; zero would be a fabricated target.
fn validate_run_id(run_id: u64) -> Result<(), String> {
    if run_id == 0 {
        return Err("Invalid workflow run id".into());
    }
    Ok(())
}

/// Job ids are positive database ids; zero would be a fabricated target.
fn validate_job_id(job_id: u64) -> Result<(), String> {
    if job_id == 0 {
        return Err("Invalid workflow job id".into());
    }
    Ok(())
}

/// Runs one gh invocation inside the repository with the module's timeout.
/// `args` is a full argv line starting with the program name; everything
/// after it is passed to gh verbatim. Non-zero exits surface gh's stderr,
/// tail-capped so a chatty failure cannot flood a report.
pub(crate) fn run_gh_in(repo_path: &str, args: &[String]) -> Result<String, CommandError> {
    debug_assert!(
        args.first().map(String::as_str) == Some("gh"),
        "argv builders must include the program name"
    );
    let repo = validate_repo(repo_path)?;
    let refs: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let output = capture_command("gh", &refs, Some(&repo), GH_CALL_TIMEOUT, &[])?;
    if !output.success {
        let err = crate::engine::process::byte_tail(&output.stderr, MAX_GH_ERROR_BYTES);
        return Err(if err.is_empty() {
            format!("gh exited {}", output.status_code).into()
        } else {
            err.trim().to_string().into()
        });
    }
    Ok(output.stdout_text().trim().to_string())
}

/// Loads the workflow list for the opened repository, degrading exactly like
/// [`super::load_github_context`] does: every preventing condition comes back
/// as an unavailable report with an explicit reason, never as "no workflows".
pub fn load_workflows_report(repo_path: &str) -> WorkflowsReport {
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return WorkflowsReport::unavailable(
                cli_present,
                Some("No GitHub remote configured".into()),
            )
        }
        Err(e) => return WorkflowsReport::unavailable(cli_present, Some(e.into_message())),
    };
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return WorkflowsReport::unavailable(cli_present, Some(reason));
    }
    match list_workflows(&remote) {
        Ok((workflows, truncated)) => WorkflowsReport {
            available: true,
            cli_present: true,
            workflows,
            truncated,
            error: None,
        },
        Err(e) => WorkflowsReport::unavailable(true, Some(e.into_message())),
    }
}

/// Failed jobs shown for one run. A matrix can fail hundreds at once; the
/// count past this is reported.
const FAILED_JOB_LIMIT: usize = 20;
/// Failed steps named per job.
const FAILED_STEP_LIMIT: usize = 20;

/// One failed job of a workflow run. Its id is also its check run id, which is
/// what [`super::fetch_check_run_logs_cached`] reads a log by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRunJob {
    pub id: u64,
    pub name: String,
    pub conclusion: String,
    /// The steps that failed, in order.
    pub failed_steps: Vec<String>,
}

/// Wire payload of `cmd_github_run_failed_jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRunJobsReport {
    /// False when the jobs could not be read; `error` says why. An empty
    /// `jobs` with `available` true is a run with no failed job.
    pub available: bool,
    pub run_id: u64,
    pub jobs: Vec<FailedRunJob>,
    /// Failed jobs in the run, `jobs` being the first of them.
    pub failed_total: usize,
    pub error: Option<String>,
}

impl FailedRunJobsReport {
    pub fn unavailable(run_id: u64, error: impl Into<String>) -> Self {
        Self {
            available: false,
            run_id,
            jobs: Vec::new(),
            failed_total: 0,
            error: Some(error.into()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GhRunView {
    jobs: Vec<GhRunJob>,
}

#[derive(Debug, Deserialize)]
struct GhRunJob {
    #[serde(rename = "databaseId")]
    database_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: String,
    #[serde(default)]
    steps: Vec<GhRunStep>,
}

#[derive(Debug, Deserialize)]
struct GhRunStep {
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: String,
}

/// The exact argv [`load_failed_run_jobs`] runs. Read-only.
fn run_jobs_view_argv(remote: &GitHubRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "view".to_string(),
        run_id.to_string(),
        "--json".to_string(),
        "jobs".to_string(),
    ];
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

fn parse_failed_run_jobs(run_id: u64, stdout: &[u8]) -> Result<FailedRunJobsReport, String> {
    let view: GhRunView = serde_json::from_slice(stdout)
        .map_err(|error| format!("could not parse gh run jobs output: {error}"))?;
    let mut jobs: Vec<FailedRunJob> = view
        .jobs
        .into_iter()
        .filter(|job| classify(&job.status, &job.conclusion) == RunOutcome::Failed)
        .map(|job| FailedRunJob {
            id: job.database_id,
            name: sanitize_gh_title(&job.name),
            conclusion: job.conclusion,
            failed_steps: job
                .steps
                .iter()
                .filter(|step| classify(&step.status, &step.conclusion) == RunOutcome::Failed)
                .take(FAILED_STEP_LIMIT)
                .map(|step| sanitize_gh_title(&step.name))
                .collect(),
        })
        .collect();
    let failed_total = jobs.len();
    jobs.truncate(FAILED_JOB_LIMIT);
    Ok(FailedRunJobsReport {
        available: true,
        run_id,
        jobs,
        failed_total,
        error: None,
    })
}

/// The jobs of one run that failed, with the steps that failed in each. Read
/// only when a person opens a failed run, so listings spend no API calls on it.
pub fn load_failed_run_jobs(repo_path: &str, run_id: u64) -> FailedRunJobsReport {
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(remote)) => remote,
        Ok(None) => return FailedRunJobsReport::unavailable(run_id, "No GitHub remote configured"),
        Err(error) => return FailedRunJobsReport::unavailable(run_id, error.into_message()),
    };
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return FailedRunJobsReport::unavailable(run_id, reason);
    }
    run_jobs_view_argv(&remote, run_id)
        .map_err(CommandError::from)
        .and_then(|args| run_gh_in(repo_path, &args))
        .map_err(CommandError::into_message)
        .and_then(|stdout| parse_failed_run_jobs(run_id, stdout.as_bytes()))
        .unwrap_or_else(|error| FailedRunJobsReport::unavailable(run_id, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_run_jobs_keep_only_what_failed() {
        let json = serde_json::json!({ "jobs": [
            { "databaseId": 11, "name": "build\u{202e}", "status": "completed", "conclusion": "failure",
              "url": "https://github.com/acme/gitpulse/actions/runs/7/job/11",
              "steps": [
                { "name": "Checkout", "number": 1, "status": "completed", "conclusion": "success" },
                { "name": "Run tests", "number": 2, "status": "completed", "conclusion": "failure" },
                { "name": "Upload", "number": 3, "status": "completed", "conclusion": "skipped" },
              ] },
            { "databaseId": 12, "name": "lint", "status": "completed", "conclusion": "success", "steps": [] },
            { "databaseId": 13, "name": "other", "status": "completed", "conclusion": "cancelled", "steps": [] },
            { "databaseId": 14, "name": "slow", "status": "in_progress", "conclusion": "", "steps": [] },
            { "databaseId": 15, "name": "hung", "status": "completed", "conclusion": "timed_out" },
        ] });
        let report = parse_failed_run_jobs(7, json.to_string().as_bytes()).unwrap();
        assert!(report.available);
        assert_eq!(report.run_id, 7);
        assert_eq!(report.failed_total, 2);
        assert_eq!(
            report.jobs,
            vec![
                FailedRunJob {
                    id: 11,
                    name: "build".to_string(),
                    conclusion: "failure".to_string(),
                    failed_steps: vec!["Run tests".to_string()],
                },
                FailedRunJob {
                    id: 15,
                    name: "hung".to_string(),
                    conclusion: "timed_out".to_string(),
                    failed_steps: vec![],
                },
            ]
        );
    }

    #[test]
    fn failed_run_jobs_are_capped_and_counted() {
        let jobs: Vec<serde_json::Value> = (1..=FAILED_JOB_LIMIT + 5)
            .map(|id| {
                serde_json::json!({
                    "databaseId": id, "name": format!("shard {id}"),
                    "status": "completed", "conclusion": "failure", "steps": []
                })
            })
            .collect();
        let json = serde_json::json!({ "jobs": jobs }).to_string();
        let report = parse_failed_run_jobs(7, json.as_bytes()).unwrap();
        assert_eq!(report.jobs.len(), FAILED_JOB_LIMIT);
        assert_eq!(report.failed_total, FAILED_JOB_LIMIT + 5);
    }

    #[test]
    fn unreadable_run_jobs_are_an_error_not_a_run_without_failures() {
        for garbage in [&b""[..], b"[]", b"{}", b"not json"] {
            assert!(
                parse_failed_run_jobs(7, garbage).is_err(),
                "run jobs parse must fail loudly on {:?}",
                String::from_utf8_lossy(garbage)
            );
        }
        let report = FailedRunJobsReport::unavailable(7, "no gh");
        assert!(!report.available);
        assert_eq!(report.error.as_deref(), Some("no gh"));
    }

    #[test]
    fn run_jobs_view_argv_only_reads_and_pins_the_repo() {
        assert_eq!(
            run_jobs_view_argv(&remote("acme.ghe.com"), 42).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "42",
                "--json",
                "jobs",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            run_jobs_view_argv(&remote("github.com"), 0).unwrap_err(),
            "Invalid workflow run id"
        );
    }

    fn remote(host: &str) -> GitHubRepoRef {
        GitHubRepoRef {
            host: host.to_string(),
            owner: "acme".to_string(),
            name: "gitpulse".to_string(),
        }
    }

    #[test]
    fn repo_flag_value_prefixes_host_only_for_ghes() {
        assert_eq!(
            crate::github::gh_repo_flag_value(&remote("github.com")),
            "acme/gitpulse"
        );
        assert_eq!(
            crate::github::gh_repo_flag_value(&remote("acme.ghe.com")),
            "acme.ghe.com/acme/gitpulse"
        );
    }

    #[test]
    fn valid_workflow_output_maps_and_caps() {
        let rows: Vec<serde_json::Value> = (1..=3)
            .map(|i| {
                serde_json::json!({
                    "id": i,
                    "name": if i == 2 { "".to_string() } else { format!("WF {i}") },
                    "path": format!(".github/workflows/w{i}.yml"),
                    "state": "active"
                })
            })
            .collect();
        let json = serde_json::to_vec(&rows).unwrap();
        let (workflows, truncated) = parse_workflow_list(&json, 2).unwrap();
        assert_eq!(workflows.len(), 2);
        assert!(truncated);
        // Empty-name workflows fall back to their file label.
        assert_eq!(workflows[1].name, "w2.yml");
    }

    #[test]
    fn garbage_workflow_output_is_a_parse_error_not_an_empty_success() {
        for garbage in [&b""[..], b"warning preamble\n[]", b"{\"no\":true}"] {
            assert!(
                parse_workflow_list(garbage, 50).is_err(),
                "workflow parse must fail loudly on {:?}",
                String::from_utf8_lossy(garbage)
            );
        }
    }

    #[test]
    fn selector_validation_refuses_hostile_shapes() {
        assert!(validate_workflow_selector("").is_err());
        assert!(validate_workflow_selector("   ").is_err());
        assert!(validate_workflow_selector("-f").is_err());
        assert!(validate_workflow_selector("--repo=evil").is_err());
        assert!(validate_workflow_selector("ci\u{7}.yml").is_err());
        assert!(validate_workflow_selector(&"x".repeat(201)).is_err());
        // Ordinary shapes stay valid: file paths, and names with spaces
        // (one argv element, never shell-interpolated).
        assert_eq!(
            validate_workflow_selector(".github/workflows/ci.yml").unwrap(),
            ".github/workflows/ci.yml"
        );
        assert_eq!(
            validate_workflow_selector("  Code Coverage  ").unwrap(),
            "Code Coverage"
        );
    }

    #[test]
    fn trigger_argv_is_exact_and_validated() {
        let argv = trigger_workflow_argv(&remote("github.com"), ".github/workflows/ci.yml", "main")
            .unwrap();
        assert_eq!(
            argv,
            vec![
                "gh",
                "workflow",
                "run",
                ".github/workflows/ci.yml",
                "--ref",
                "main",
                "--repo",
                "acme/gitpulse"
            ]
        );
        // Flag-shaped selectors and malformed refs are refused before argv
        // exists at all.
        assert!(trigger_workflow_argv(&remote("github.com"), "-f", "main").is_err());
        assert!(trigger_workflow_argv(&remote("github.com"), "ci.yml", "bad ref").is_err());
        assert!(trigger_workflow_argv(&remote("github.com"), "ci.yml", "").is_err());
    }

    #[test]
    fn a_rerun_never_covers_more_than_was_asked() {
        assert_eq!(RerunMode::from_ipc(None, None), Ok(RerunMode::All));
        assert_eq!(
            RerunMode::from_ipc(Some("failed"), None),
            Ok(RerunMode::Failed)
        );
        assert_eq!(
            RerunMode::from_ipc(Some("job"), Some(9)),
            Ok(RerunMode::Job(9))
        );
        for (mode, job) in [
            (None, Some(9)),
            (Some("all"), Some(9)),
            (Some("failed"), Some(9)),
            (Some("job"), None),
            (Some("everything"), None),
        ] {
            assert!(RerunMode::from_ipc(mode, job).is_err(), "{mode:?} {job:?}");
        }
    }

    #[test]
    fn rerun_and_cancel_argv_pin_the_repo() {
        let ghes = remote("acme.ghe.com");
        assert_eq!(
            rerun_run_argv(&ghes, 42, RerunMode::All).unwrap(),
            vec![
                "gh",
                "run",
                "rerun",
                "42",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            rerun_run_argv(&ghes, 42, RerunMode::Failed).unwrap(),
            vec![
                "gh",
                "run",
                "rerun",
                "42",
                "--failed",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            rerun_run_argv(&ghes, 0, RerunMode::Job(9001)).unwrap(),
            vec![
                "gh",
                "run",
                "rerun",
                "--job",
                "9001",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            cancel_run_argv(&remote("github.com"), 7).unwrap(),
            vec!["gh", "run", "cancel", "7", "--repo", "acme/gitpulse"]
        );
        assert_eq!(
            rerun_run_argv(&remote("github.com"), 0, RerunMode::All).unwrap_err(),
            "Invalid workflow run id"
        );
        assert_eq!(
            rerun_run_argv(&remote("github.com"), 0, RerunMode::Failed).unwrap_err(),
            "Invalid workflow run id"
        );
        assert_eq!(
            rerun_run_argv(&remote("github.com"), 42, RerunMode::Job(0)).unwrap_err(),
            "Invalid workflow job id"
        );
        assert_eq!(
            cancel_run_argv(&remote("github.com"), 0).unwrap_err(),
            "Invalid workflow run id"
        );
    }

    /// The gate must judge the real process line: every builder's first
    /// element is the program name, matching what `run_gh_in` spawns.
    #[test]
    fn action_builders_always_lead_with_the_program_name() {
        let r = remote("github.com");
        for argv in [
            trigger_workflow_argv(&r, "ci.yml", "main").unwrap(),
            rerun_run_argv(&r, 1, RerunMode::All).unwrap(),
            rerun_run_argv(&r, 1, RerunMode::Failed).unwrap(),
            rerun_run_argv(&r, 0, RerunMode::Job(2)).unwrap(),
            cancel_run_argv(&r, 1).unwrap(),
        ] {
            assert_eq!(argv.first().map(String::as_str), Some("gh"));
        }
    }
}
