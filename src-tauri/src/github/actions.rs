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

use super::{
    capture_gh_api, discover_github_remote, gh_api_error_message, gh_cli_reported_present,
    gh_unavailable_reason, outcome, probe_gh_cli, GitHubRepoRef, MAX_GH_ERROR_BYTES,
};
use crate::alerts::text::is_hidden;
use crate::engine::git_cli::validate_repo;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::process::capture_command;
use crate::github::ci_watch_playbook::{
    extract_framed_log_snippet, CiAutoFixPlaybook, CiFailureEvent, CiFixLaneLaunchSpec,
    CiPlaybookEngine, FramedCiLogSnippet, PlaybookEvaluation, MAX_CI_LOG_SNIPPET_BYTES,
    UNTRUSTED_CI_LOG_BEGIN, UNTRUSTED_CI_LOG_END,
};
use crate::github::outcome::RunOutcome;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// The exact argv [`rerun_workflow_run`] runs.
pub fn rerun_run_argv(
    remote: &GitHubRepoRef,
    run_id: u64,
    failed_only: bool,
) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "rerun".to_string(),
        run_id.to_string(),
    ];
    if failed_only {
        args.push("--failed".to_string());
    }
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

pub fn rerun_workflow_run(
    repo_path: &str,
    remote: &GitHubRepoRef,
    run_id: u64,
    failed_only: bool,
) -> Result<String, CommandError> {
    let args = rerun_run_argv(remote, run_id, failed_only)?;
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

/// Upper bound on check run IDs queried in one on-demand annotation fetch.
pub const MAX_ANNOTATION_CHECK_RUNS: usize = 20;
/// Upper bound on annotations retained per on-demand report.
pub const MAX_ANNOTATIONS_TOTAL: usize = 200;

/// One check run on a pull request head commit (`GET /commits/{ref}/check-runs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCheckRun {
    pub id: u64,
    pub run_id: Option<u64>,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub outcome: RunOutcome,
    pub html_url: String,
    pub details_url: String,
    pub started_at: String,
    pub completed_at: String,
    pub annotations_count: u64,
    pub summary: String,
}

/// On-demand check runs for a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrChecksReport {
    pub number: u64,
    pub head_sha: String,
    pub checks: Vec<PrCheckRun>,
    pub truncated: bool,
}

/// One step inside a GitHub Actions workflow job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobStep {
    pub number: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub started_at: String,
    pub completed_at: String,
}

/// One job belonging to a GitHub Actions workflow run (`GET /actions/runs/{id}/jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobInfo {
    pub id: u64,
    pub run_id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub outcome: RunOutcome,
    pub html_url: String,
    pub started_at: String,
    pub completed_at: String,
    pub runner_name: String,
    pub steps: Vec<WorkflowJobStep>,
}

/// On-demand jobs and steps for one workflow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunJobsReport {
    pub run_id: u64,
    pub jobs: Vec<WorkflowJobInfo>,
    pub truncated: bool,
}

/// One check annotation returned by GitHub's Check Runs Annotations API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckAnnotation {
    pub check_run_id: u64,
    pub path: String,
    pub start_line: u64,
    pub end_line: u64,
    pub start_column: Option<u64>,
    pub end_column: Option<u64>,
    /// GitHub annotation level: `failure`, `warning`, or `notice`.
    pub annotation_level: String,
    pub title: String,
    pub message: String,
    pub raw_details: String,
}

/// On-demand check annotations across one or more check runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckAnnotationsReport {
    pub annotations: Vec<CheckAnnotation>,
    pub truncated: bool,
    pub errors: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GhCheckRunOutput {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    annotations_count: u64,
}

#[derive(Debug, Deserialize)]
struct GhCheckRun {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    details_url: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    output: Option<GhCheckRunOutput>,
}

#[derive(Debug, Deserialize)]
struct GhCheckRunsEnvelope {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    check_runs: Vec<GhCheckRun>,
}

#[derive(Debug, Deserialize)]
struct GhWorkflowJobStep {
    #[serde(default)]
    number: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhWorkflowJob {
    id: u64,
    #[serde(default)]
    run_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    runner_name: Option<String>,
    #[serde(default)]
    steps: Vec<GhWorkflowJobStep>,
}

#[derive(Debug, Deserialize)]
struct GhWorkflowJobsEnvelope {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    jobs: Vec<GhWorkflowJob>,
}

#[derive(Debug, Deserialize)]
struct GhCheckAnnotation {
    #[serde(default)]
    path: String,
    #[serde(default)]
    start_line: u64,
    #[serde(default)]
    end_line: u64,
    #[serde(default)]
    start_column: Option<u64>,
    #[serde(default)]
    end_column: Option<u64>,
    #[serde(default)]
    annotation_level: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    raw_details: Option<String>,
}

/// Extracts a GitHub Actions workflow run ID from a check run URL such as
/// `https://github.com/owner/repo/actions/runs/123456/job/789`.
pub fn extract_run_id_from_url(url: &str) -> Option<u64> {
    let marker = "/actions/runs/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok().filter(|&id| id > 0)
}

/// Scrubs secrets and unsafe bidi/control characters from untrusted CI text
/// shown in check summaries and annotations.
fn sanitize_ci_text(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let code = ch as u32;
        let is_bidi = matches!(
            code,
            0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF | 0x061C
        );
        if is_hidden(ch) || is_bidi {
            continue;
        }
        if ch.is_control() && ch != '\n' && ch != '\t' {
            continue;
        }
        cleaned.push(ch);
    }
    dc_redact::redact_secrets(cleaned.trim())
}

fn validate_commit_sha(sha: &str) -> Result<String, String> {
    let trimmed = sha.trim();
    if trimmed.len() < 7 || trimmed.len() > 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid commit SHA".into());
    }
    Ok(trimmed.to_string())
}

/// Parses `GET /repos/{owner}/{name}/commits/{ref}/check-runs` JSON output.
pub fn parse_pr_checks(
    number: u64,
    head_sha: &str,
    stdout: &[u8],
) -> Result<PrChecksReport, String> {
    let envelope: GhCheckRunsEnvelope = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse check runs output: {e}"))?;
    let truncated = envelope.total_count as usize > envelope.check_runs.len();
    let checks = envelope
        .check_runs
        .into_iter()
        .map(|cr| {
            let conclusion = cr.conclusion.unwrap_or_default();
            let outcome = outcome::classify(&cr.status, &conclusion);
            let html_url = cr.html_url.unwrap_or_default();
            let details_url = cr.details_url.unwrap_or_default();
            let run_id = extract_run_id_from_url(&details_url)
                .or_else(|| extract_run_id_from_url(&html_url));
            let (annotations_count, summary) = match cr.output {
                Some(out) => (
                    out.annotations_count,
                    sanitize_ci_text(out.summary.as_deref().unwrap_or("")),
                ),
                None => (0, String::new()),
            };
            PrCheckRun {
                id: cr.id,
                run_id,
                name: sanitize_ci_text(&cr.name),
                status: cr.status,
                conclusion,
                outcome,
                html_url,
                details_url,
                started_at: cr.started_at.unwrap_or_default(),
                completed_at: cr.completed_at.unwrap_or_default(),
                annotations_count,
                summary,
            }
        })
        .collect();
    Ok(PrChecksReport {
        number,
        head_sha: head_sha.to_string(),
        checks,
        truncated,
    })
}

/// Parses `GET /repos/{owner}/{name}/actions/runs/{run_id}/jobs` JSON output.
pub fn parse_run_jobs(run_id: u64, stdout: &[u8]) -> Result<RunJobsReport, String> {
    let envelope: GhWorkflowJobsEnvelope = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse workflow jobs output: {e}"))?;
    let truncated = envelope.total_count as usize > envelope.jobs.len();
    let jobs = envelope
        .jobs
        .into_iter()
        .map(|job| {
            let conclusion = job.conclusion.unwrap_or_default();
            let outcome = outcome::classify(&job.status, &conclusion);
            let steps = job
                .steps
                .into_iter()
                .map(|s| WorkflowJobStep {
                    number: s.number,
                    name: sanitize_ci_text(&s.name),
                    status: s.status,
                    conclusion: s.conclusion.unwrap_or_default(),
                    started_at: s.started_at.unwrap_or_default(),
                    completed_at: s.completed_at.unwrap_or_default(),
                })
                .collect();
            WorkflowJobInfo {
                id: job.id,
                run_id: if job.run_id > 0 { job.run_id } else { run_id },
                name: sanitize_ci_text(&job.name),
                status: job.status,
                conclusion,
                outcome,
                html_url: job.html_url.unwrap_or_default(),
                started_at: job.started_at.unwrap_or_default(),
                completed_at: job.completed_at.unwrap_or_default(),
                runner_name: sanitize_ci_text(job.runner_name.as_deref().unwrap_or("")),
                steps,
            }
        })
        .collect();
    Ok(RunJobsReport {
        run_id,
        jobs,
        truncated,
    })
}

/// Parses `GET /repos/{owner}/{name}/check-runs/{check_run_id}/annotations` JSON output.
pub fn parse_check_annotations(
    check_run_id: u64,
    stdout: &[u8],
) -> Result<Vec<CheckAnnotation>, String> {
    let raw: Vec<GhCheckAnnotation> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse check annotations output: {e}"))?;
    Ok(raw
        .into_iter()
        .map(|ann| {
            let level = match ann.annotation_level.to_ascii_lowercase().as_str() {
                "failure" | "error" => "failure",
                "warning" => "warning",
                _ => "notice",
            };
            let end_line = if ann.end_line >= ann.start_line {
                ann.end_line
            } else {
                ann.start_line
            };
            CheckAnnotation {
                check_run_id,
                path: sanitize_ci_text(&ann.path),
                start_line: ann.start_line,
                end_line,
                start_column: ann.start_column,
                end_column: ann.end_column,
                annotation_level: level.to_string(),
                title: sanitize_ci_text(ann.title.as_deref().unwrap_or("")),
                message: sanitize_ci_text(ann.message.as_deref().unwrap_or("")),
                raw_details: sanitize_ci_text(ann.raw_details.as_deref().unwrap_or("")),
            }
        })
        .collect())
}

/// Pure argv builder for `gh run view <run_id> --log-failed [--job <job_id>] --repo <slug>`.
pub fn run_failed_log_argv(
    remote: &GitHubRepoRef,
    run_id: u64,
    job_id: Option<u64>,
) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "view".to_string(),
        run_id.to_string(),
        "--log-failed".to_string(),
    ];
    if let Some(job) = job_id {
        if job == 0 {
            return Err("Invalid workflow job id".into());
        }
        args.push("--job".to_string());
        args.push(job.to_string());
    }
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

fn require_gh_remote(repo_path: &str) -> Result<GitHubRepoRef, CommandError> {
    validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))
}

/// On-demand check runs for a pull request.
pub fn fetch_pr_checks(
    repo_path: &str,
    number: u64,
    head_sha: Option<&str>,
) -> Result<PrChecksReport, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let remote = require_gh_remote(repo_path)?;
    let sha = match head_sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(provided) => validate_commit_sha(provided)?,
        None => {
            let pr_endpoint = format!("repos/{}/{}/pulls/{number}", remote.owner, remote.name);
            let out = capture_gh_api(&remote, &pr_endpoint, GH_CALL_TIMEOUT)?;
            if !out.success {
                return Err(gh_api_error_message(&out).into());
            }
            let val: serde_json::Value = serde_json::from_slice(&out.stdout)
                .map_err(|e| format!("could not parse pull request head commit: {e}"))?;
            let resolved = val
                .pointer("/head/sha")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            validate_commit_sha(resolved)?
        }
    };
    let endpoint = format!(
        "repos/{}/{}/commits/{sha}/check-runs?per_page=100",
        remote.owner, remote.name
    );
    let out = capture_gh_api(&remote, &endpoint, GH_CALL_TIMEOUT)?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    parse_pr_checks(number, &sha, &out.stdout).map_err(CommandError::from)
}

/// On-demand jobs and steps for one workflow run.
pub fn fetch_run_jobs(repo_path: &str, run_id: u64) -> Result<RunJobsReport, CommandError> {
    validate_run_id(run_id)?;
    let remote = require_gh_remote(repo_path)?;
    let endpoint = format!(
        "repos/{}/{}/actions/runs/{run_id}/jobs?per_page=100",
        remote.owner, remote.name
    );
    let out = capture_gh_api(&remote, &endpoint, GH_CALL_TIMEOUT)?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    parse_run_jobs(run_id, &out.stdout).map_err(CommandError::from)
}

fn fetch_run_failed_log_raw(
    repo_path: &str,
    run_id: u64,
    job_id: Option<u64>,
) -> Result<String, CommandError> {
    let remote = require_gh_remote(repo_path)?;
    let args = run_failed_log_argv(&remote, run_id, job_id)?;
    run_gh_in(repo_path, &args)
}

/// On-demand failing log for a workflow run (or single job), sanitized via
/// [`extract_framed_log_snippet`] and capped at [`MAX_CI_LOG_SNIPPET_BYTES`].
pub fn fetch_run_failed_log(
    repo_path: &str,
    run_id: u64,
    job_id: Option<u64>,
) -> Result<FramedCiLogSnippet, CommandError> {
    let raw = fetch_run_failed_log_raw(repo_path, run_id, job_id)?;
    Ok(extract_framed_log_snippet(&raw, MAX_CI_LOG_SNIPPET_BYTES))
}

/// On-demand check annotations for one or more check run IDs.
pub fn fetch_check_annotations(
    repo_path: &str,
    check_run_ids: &[u64],
) -> Result<CheckAnnotationsReport, CommandError> {
    let remote = require_gh_remote(repo_path)?;
    let mut unique_ids: Vec<u64> = Vec::new();
    for &id in check_run_ids {
        if id == 0 {
            return Err("Invalid check run id".into());
        }
        if !unique_ids.contains(&id) {
            unique_ids.push(id);
        }
    }
    let mut truncated = unique_ids.len() > MAX_ANNOTATION_CHECK_RUNS;
    unique_ids.truncate(MAX_ANNOTATION_CHECK_RUNS);

    let mut annotations = Vec::new();
    let mut errors = Vec::new();
    for check_run_id in unique_ids {
        if annotations.len() >= MAX_ANNOTATIONS_TOTAL {
            truncated = true;
            break;
        }
        let endpoint = format!(
            "repos/{}/{}/check-runs/{check_run_id}/annotations?per_page=100",
            remote.owner, remote.name
        );
        match capture_gh_api(&remote, &endpoint, GH_CALL_TIMEOUT) {
            Ok(out) if out.success => match parse_check_annotations(check_run_id, &out.stdout) {
                Ok(mut parsed) => {
                    let remaining = MAX_ANNOTATIONS_TOTAL.saturating_sub(annotations.len());
                    if parsed.len() > remaining {
                        parsed.truncate(remaining);
                        truncated = true;
                    }
                    annotations.extend(parsed);
                }
                Err(e) => errors.push(format!("Check #{check_run_id}: {e}")),
            },
            Ok(out) => errors.push(format!(
                "Check #{check_run_id}: {}",
                gh_api_error_message(&out)
            )),
            Err(e) => errors.push(format!("Check #{check_run_id}: {}", e.into_message())),
        }
    }

    Ok(CheckAnnotationsReport {
        annotations,
        truncated,
        errors,
    })
}

/// Strips outer untrusted-log delimiters when a caller passes an already-framed
/// snippet back into preview generation so `extract_framed_log_snippet` frames
/// it cleanly once.
fn unwrap_framed_log(raw: &str) -> &str {
    let trimmed = raw.trim();
    let without_begin = trimmed
        .strip_prefix(UNTRUSTED_CI_LOG_BEGIN)
        .unwrap_or(trimmed)
        .trim_start_matches('\n');
    without_begin
        .strip_suffix(UNTRUSTED_CI_LOG_END)
        .unwrap_or(without_begin)
        .trim_end_matches('\n')
}

/// Builds a reviewable [`CiFixLaneLaunchSpec`] on explicit user click using
/// [`CiPlaybookEngine::evaluate`]. Never launches a lane automatically.
#[allow(clippy::too_many_arguments)]
pub fn build_ci_autofix_preview(
    repo_path: &str,
    run_id: u64,
    workflow_name: &str,
    check_name: &str,
    branch: &str,
    head_sha: &str,
    run_url: &str,
    raw_log: &str,
) -> Result<CiFixLaneLaunchSpec, CommandError> {
    validate_run_id(run_id)?;
    let branch_trimmed = branch.trim();
    if branch_trimmed.is_empty() || branch_trimmed.contains("..") {
        return Err("A valid branch name is required to preview a CI fix lane".into());
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let playbook = CiAutoFixPlaybook {
        id: "on-demand-ci-fix".to_string(),
        name: "On-demand CI Failure Inspector".to_string(),
        enabled: true,
        workflow_pattern: "*".to_string(),
        check_pattern: "*".to_string(),
        branch_prefix: String::new(),
        launcher: "claude".to_string(),
        instruction_template:
            "Diagnose the failing CI check using the sanitized log below and apply the minimal fix."
                .to_string(),
        max_retries: 3,
        cooldown_secs: 0,
        labels: vec!["ci-inspector".to_string()],
    };
    let mut engine = CiPlaybookEngine::new(vec![playbook]);
    let event = CiFailureEvent {
        repo_path: repo_path.to_string(),
        run_id,
        workflow_name: if workflow_name.trim().is_empty() {
            format!("Workflow run #{run_id}")
        } else {
            workflow_name.trim().to_string()
        },
        check_name: if check_name.trim().is_empty() {
            "failing job".to_string()
        } else {
            check_name.trim().to_string()
        },
        branch: branch_trimmed.to_string(),
        head_sha: head_sha.trim().to_string(),
        conclusion: "failure".to_string(),
        outcome: RunOutcome::Failed,
        run_url: run_url.trim().to_string(),
        raw_log: unwrap_framed_log(raw_log).to_string(),
        observed_at_secs: now_secs,
    };
    match engine.evaluate(&event) {
        PlaybookEvaluation::Trigger(spec) => Ok(*spec),
        PlaybookEvaluation::Skip(reason) => {
            Err(format!("Could not build CI fix lane preview: {reason:?}").into())
        }
    }
}

/// On-demand preview command helper: uses provided log text if present, or
/// fetches the failing run/job log first, then evaluates [`CiPlaybookEngine`].
#[allow(clippy::too_many_arguments)]
pub fn preview_ci_autofix(
    repo_path: &str,
    run_id: u64,
    workflow_name: &str,
    check_name: &str,
    branch: &str,
    head_sha: &str,
    run_url: &str,
    job_id: Option<u64>,
    raw_log: Option<&str>,
) -> Result<CiFixLaneLaunchSpec, CommandError> {
    let log_text = match raw_log.map(str::trim).filter(|s| !s.is_empty()) {
        Some(existing) => existing.to_string(),
        None => fetch_run_failed_log_raw(repo_path, run_id, job_id)?,
    };
    build_ci_autofix_preview(
        repo_path,
        run_id,
        workflow_name,
        check_name,
        branch,
        head_sha,
        run_url,
        &log_text,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn rerun_and_cancel_argv_pin_the_repo() {
        let ghes = remote("acme.ghe.com");
        assert_eq!(
            rerun_run_argv(&ghes, 42, false).unwrap(),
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
            rerun_run_argv(&remote("github.com"), 42, true).unwrap(),
            vec![
                "gh",
                "run",
                "rerun",
                "42",
                "--failed",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert_eq!(
            cancel_run_argv(&remote("github.com"), 7).unwrap(),
            vec!["gh", "run", "cancel", "7", "--repo", "acme/gitpulse"]
        );
        assert_eq!(
            rerun_run_argv(&remote("github.com"), 0, false).unwrap_err(),
            "Invalid workflow run id"
        );
        assert_eq!(
            rerun_run_argv(&remote("github.com"), 0, true).unwrap_err(),
            "Invalid workflow run id"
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
            rerun_run_argv(&r, 1, false).unwrap(),
            rerun_run_argv(&r, 1, true).unwrap(),
            cancel_run_argv(&r, 1).unwrap(),
            run_failed_log_argv(&r, 1, None).unwrap(),
            run_failed_log_argv(&r, 1, Some(99)).unwrap(),
        ] {
            assert_eq!(argv.first().map(String::as_str), Some("gh"));
        }
    }

    #[test]
    fn run_failed_log_argv_validates_ids_and_includes_job_flag() {
        let r = remote("github.com");
        assert_eq!(
            run_failed_log_argv(&r, 55, None).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "55",
                "--log-failed",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert_eq!(
            run_failed_log_argv(&r, 55, Some(901)).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "55",
                "--log-failed",
                "--job",
                "901",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert!(run_failed_log_argv(&r, 0, None).is_err());
        assert!(run_failed_log_argv(&r, 55, Some(0)).is_err());
    }

    #[test]
    fn parses_pr_checks_and_extracts_run_ids() {
        let payload = serde_json::json!({
            "total_count": 2,
            "check_runs": [
                {
                    "id": 9001,
                    "name": "Rust Tests (Linux)",
                    "status": "completed",
                    "conclusion": "failure",
                    "html_url": "https://github.com/acme/gitpulse/actions/runs/4242/job/9001",
                    "details_url": "https://github.com/acme/gitpulse/actions/runs/4242/job/9001",
                    "started_at": "2026-12-15T01:00:00Z",
                    "completed_at": "2026-12-15T01:05:00Z",
                    "output": { "annotations_count": 3, "summary": "3 tests failed" }
                }
            ]
        });
        let report = parse_pr_checks(17, "abcdef1234567", &serde_json::to_vec(&payload).unwrap())
            .expect("parse pr checks");
        assert_eq!(report.number, 17);
        assert!(report.truncated);
        assert_eq!(report.checks.len(), 1);
        assert_eq!(report.checks[0].id, 9001);
        assert_eq!(report.checks[0].run_id, Some(4242));
        assert_eq!(report.checks[0].outcome, RunOutcome::Failed);
        assert_eq!(report.checks[0].annotations_count, 3);
    }

    #[test]
    fn parses_run_jobs_and_steps() {
        let payload = serde_json::json!({
            "total_count": 1,
            "jobs": [
                {
                    "id": 7001,
                    "run_id": 4242,
                    "name": "Frontend",
                    "status": "completed",
                    "conclusion": "failure",
                    "html_url": "https://github.com/acme/gitpulse/actions/runs/4242/job/7001",
                    "runner_name": "ubuntu-24.04",
                    "steps": [
                        { "number": 1, "name": "Checkout", "status": "completed", "conclusion": "success" },
                        { "number": 2, "name": "Vitest", "status": "completed", "conclusion": "failure" }
                    ]
                }
            ]
        });
        let report =
            parse_run_jobs(4242, &serde_json::to_vec(&payload).unwrap()).expect("parse jobs");
        assert!(!report.truncated);
        assert_eq!(report.jobs.len(), 1);
        assert_eq!(report.jobs[0].outcome, RunOutcome::Failed);
        assert_eq!(report.jobs[0].steps.len(), 2);
        assert_eq!(report.jobs[0].steps[1].name, "Vitest");
    }

    #[test]
    fn parses_check_annotations_and_scrubs_secrets_and_bidi() {
        let ghp = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let payload = serde_json::json!([
            {
                "path": "src/lib/auth.ts",
                "start_line": 42,
                "end_line": 40,
                "annotation_level": "failure",
                "title": "Type error \u{202E}evil",
                "message": format!("token={ghp} missing return value"),
                "raw_details": ""
            }
        ]);
        let anns = parse_check_annotations(9001, &serde_json::to_vec(&payload).unwrap())
            .expect("parse annotations");
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].check_run_id, 9001);
        assert_eq!(anns[0].start_line, 42);
        assert_eq!(anns[0].end_line, 42);
        assert_eq!(anns[0].annotation_level, "failure");
        assert!(!anns[0].title.contains('\u{202E}'));
        assert!(!anns[0].message.contains(&ghp));
    }

    #[test]
    fn builds_sanitized_ci_autofix_preview_via_playbook_engine() {
        let ghp = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let raw_log = format!("error[E0308]: mismatched types\ntoken={ghp}\n");
        let spec = build_ci_autofix_preview(
            "/tmp/repo",
            4242,
            "CI",
            "Rust Tests",
            "feat/ci-inspector",
            "deadbeef",
            "https://github.com/acme/gitpulse/actions/runs/4242",
            &raw_log,
        )
        .expect("preview spec");
        assert_eq!(spec.playbook_id, "on-demand-ci-fix");
        assert_eq!(spec.branch, "feat/ci-inspector");
        assert!(!spec.prompt.contains(&ghp));
        assert!(spec.prompt.contains(UNTRUSTED_CI_LOG_BEGIN));
        assert!(spec.prompt.contains(UNTRUSTED_CI_LOG_END));
        assert!(spec.snippet.redacted_secrets >= 1);
    }
}
