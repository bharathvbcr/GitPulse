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

use super::outcome::{self, RunOutcome};
use super::{
    discover_github_remote, gh_cli_reported_present, gh_unavailable_reason, probe_gh_cli,
    resolve_github_remote, sanitize_gh_title, GitHubRepoRef, MAX_GH_ERROR_BYTES,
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

/// Cap on workflow run failure logs returned to the WebView.
pub const MAX_RUN_LOG_BYTES: usize = 128 * 1024;

/// Bounded, sanitized failure log payload from `gh run view <id> --log-failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunLog {
    pub run_id: u64,
    pub log: String,
    pub truncated: bool,
    pub total_bytes: usize,
}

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
    #[serde(default)]
    pub total_count: Option<u64>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
    pub error: Option<String>,
}

/// Paginated workflow slice returned by `cmd_github_workflows_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowsPage {
    pub items: Vec<WorkflowInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

impl WorkflowsReport {
    pub fn unavailable(cli_present: bool, error: Option<String>) -> Self {
        WorkflowsReport {
            available: false,
            cli_present,
            workflows: Vec::new(),
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            error,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RestWorkflowsResp {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    workflows: Vec<GhWorkflow>,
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

pub fn parse_workflows_rest(
    stdout: &[u8],
    page: usize,
    page_size: usize,
) -> Result<WorkflowsPage, String> {
    let resp: RestWorkflowsResp = serde_json::from_slice(stdout)
        .map_err(|error| format!("could not parse gh workflow REST output: {error}"))?;
    let total_count = resp.total_count;
    let items: Vec<WorkflowInfo> = resp
        .workflows
        .into_iter()
        .map(|wf| WorkflowInfo {
            id: wf.id,
            name: if wf.name.trim().is_empty() {
                workflow_file_label(&wf.path)
            } else {
                wf.name
            },
            path: wf.path,
            state: wf.state,
        })
        .collect();
    let page_end = page.saturating_mul(page_size) as u64;
    let has_more = match total_count {
        Some(total) => !items.is_empty() && page_end < total,
        None => items.len() >= page_size,
    };
    let next_cursor = has_more.then(|| (page + 1).to_string());
    Ok(WorkflowsPage {
        items,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

pub fn list_workflows_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<WorkflowsPage, CommandError> {
    let page = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
        None => 1usize,
        Some(raw) => {
            let valid = super::validate_pagination_cursor(raw)?;
            let parsed = valid
                .parse::<usize>()
                .map_err(|_| CommandError::from("Invalid numeric workflow page cursor"))?;
            if parsed == 0 {
                return Err(CommandError::from("Workflow page cursor must be >= 1"));
            }
            parsed
        }
    };
    let limit = page_size.clamp(1, super::MAX_PAGE_SIZE);
    let endpoint = format!(
        "repos/{}/{}/actions/workflows?per_page={limit}&page={page}",
        remote.owner, remote.name
    );
    let stdout = super::capture_gh_api(remote, &endpoint, GH_CALL_TIMEOUT)?;
    if !stdout.success {
        let err = crate::engine::process::byte_tail(&stdout.stderr, MAX_GH_ERROR_BYTES);
        return Err(if err.is_empty() {
            format!("gh exited {}", stdout.status_code).into()
        } else {
            err.trim().to_string().into()
        });
    }
    parse_workflows_rest(&stdout.stdout, page, limit).map_err(CommandError::from)
}

pub fn list_workflows(remote: &GitHubRepoRef) -> Result<(Vec<WorkflowInfo>, bool), CommandError> {
    let page = list_workflows_page(remote, None, WORKFLOW_DISPLAY_LIMIT)?;
    Ok((page.items, page.has_more))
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
pub fn rerun_run_argv(remote: &GitHubRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "rerun".to_string(),
        run_id.to_string(),
    ];
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

pub fn rerun_workflow_run(
    repo_path: &str,
    remote: &GitHubRepoRef,
    run_id: u64,
) -> Result<String, CommandError> {
    let args = rerun_run_argv(remote, run_id)?;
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

/// The exact argv [`fetch_run_failed_log`] runs (`gh run view <run_id> --log-failed`).
pub fn run_failed_log_argv(remote: &GitHubRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "view".to_string(),
        run_id.to_string(),
        "--log-failed".to_string(),
    ];
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

/// Strips ANSI CSI/OSC escape sequences so CI terminal color codes do not render
/// as raw escape characters inside the modal `<pre>` view.
fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Sanitizes and bounds raw `gh run view --log-failed` output to at most
/// [`MAX_RUN_LOG_BYTES`], keeping the tail on a UTF-8 line boundary so the
/// failure summary at the end of the log stays intact.
pub fn parse_run_failed_log(run_id: u64, raw: &str) -> WorkflowRunLog {
    // CI logs are untrusted and routinely echo tokens; scrub secrets before the
    // text reaches the UI or an agent handoff prompt.
    let clean = dc_redact::redact_secrets(&super::sanitize_gh_body(&strip_ansi_escapes(raw)));
    let total_bytes = clean.len();
    if total_bytes <= MAX_RUN_LOG_BYTES {
        return WorkflowRunLog {
            run_id,
            log: clean,
            truncated: false,
            total_bytes,
        };
    }
    let mut start = total_bytes - MAX_RUN_LOG_BYTES;
    while start < total_bytes && !clean.is_char_boundary(start) {
        start += 1;
    }
    let line_start = clean[start..]
        .find('\n')
        .map(|offset| start + offset + 1)
        .filter(|&pos| pos < total_bytes)
        .unwrap_or(start);
    WorkflowRunLog {
        run_id,
        log: clean[line_start..].to_string(),
        truncated: true,
        total_bytes,
    }
}

/// Fetches bounded failure logs for one workflow run (`gh run view <id> --log-failed`).
/// Read-only, like `view_pull_request` and `fetch_pull_request_diff`.
pub fn fetch_run_failed_log(repo_path: &str, run_id: u64) -> Result<WorkflowRunLog, CommandError> {
    validate_run_id(run_id)?;
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = run_failed_log_argv(&remote, run_id)?;
    let raw = run_gh_in(repo_path, &args)?;
    Ok(parse_run_failed_log(run_id, &raw))
}

/// Upper bound on job failure log bytes returned to the WebView so massive
/// CI logs never freeze rendering or exhaust IPC buffers.
pub const MAX_JOB_LOG_BYTES: usize = 256 * 1024;

/// One step inside a GitHub Actions job (`gh run view <id> --json jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobStep {
    pub number: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub outcome: RunOutcome,
    pub started_at: String,
    pub completed_at: String,
}

/// One job inside a GitHub Actions workflow run (`gh run view <id> --json jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobInfo {
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub outcome: RunOutcome,
    pub url: String,
    pub started_at: String,
    pub completed_at: String,
    pub steps: Vec<WorkflowJobStep>,
}

/// Structured job and step breakdown for one workflow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunJobs {
    pub run_id: u64,
    pub jobs: Vec<WorkflowJobInfo>,
}

/// Bounded failure log payload for one GitHub Actions job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobLog {
    pub job_id: u64,
    pub content: String,
    pub truncated: bool,
    pub total_bytes: usize,
    /// Calm informational message when a job has no failure log (e.g. running,
    /// cancelled, skipped, or passed) so the UI does not treat it as an error.
    pub notice: String,
}

#[derive(Debug, Deserialize)]
struct GhRunJobsPayload {
    #[serde(default)]
    jobs: Vec<GhRunJob>,
}

#[derive(Debug, Deserialize)]
struct GhRunJob {
    #[serde(rename = "databaseId", default)]
    database_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(rename = "startedAt", default)]
    started_at: Option<String>,
    #[serde(rename = "completedAt", default)]
    completed_at: Option<String>,
    #[serde(default)]
    steps: Option<Vec<GhRunJobStep>>,
}

#[derive(Debug, Deserialize)]
struct GhRunJobStep {
    #[serde(default)]
    number: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(rename = "startedAt", default)]
    started_at: Option<String>,
    #[serde(rename = "completedAt", default)]
    completed_at: Option<String>,
}

/// The exact argv [`fetch_run_jobs`] runs: `gh run view <run_id> --json jobs`.
pub fn run_jobs_argv(remote: &GitHubRepoRef, run_id: u64) -> Result<Vec<String>, String> {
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

/// The exact argv [`fetch_job_log`] runs: `gh run view --job <job_id> --log-failed`.
pub fn job_log_argv(remote: &GitHubRepoRef, job_id: u64) -> Result<Vec<String>, String> {
    validate_run_id(job_id)?;
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "view".to_string(),
        "--job".to_string(),
        job_id.to_string(),
        "--log-failed".to_string(),
    ];
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

/// Parses `gh run view <run_id> --json jobs` output into structured jobs & steps.
pub fn parse_run_jobs(run_id: u64, stdout: &[u8]) -> Result<WorkflowRunJobs, String> {
    let payload: GhRunJobsPayload = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh run jobs output: {e}"))?;
    let jobs = payload
        .jobs
        .into_iter()
        .map(|job| {
            let status = job.status.trim().to_ascii_lowercase();
            let conclusion = job
                .conclusion
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let job_outcome = outcome::classify(&status, &conclusion);
            let steps = job
                .steps
                .unwrap_or_default()
                .into_iter()
                .map(|step| {
                    let s_status = step.status.trim().to_ascii_lowercase();
                    let s_conclusion = step
                        .conclusion
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    let s_outcome = outcome::classify(&s_status, &s_conclusion);
                    WorkflowJobStep {
                        number: step.number,
                        name: sanitize_gh_title(&step.name),
                        status: s_status,
                        conclusion: s_conclusion,
                        outcome: s_outcome,
                        started_at: step.started_at.unwrap_or_default(),
                        completed_at: step.completed_at.unwrap_or_default(),
                    }
                })
                .collect();
            WorkflowJobInfo {
                id: job.database_id,
                name: sanitize_gh_title(&job.name),
                status,
                conclusion,
                outcome: job_outcome,
                url: job.url.trim().to_string(),
                started_at: job.started_at.unwrap_or_default(),
                completed_at: job.completed_at.unwrap_or_default(),
                steps,
            }
        })
        .collect();
    Ok(WorkflowRunJobs { run_id, jobs })
}

/// Parses and bounds raw `gh run view --job <id> --log-failed` output.
///
/// Keeps the **tail** up to [`MAX_JOB_LOG_BYTES`] on a UTF-8 line boundary
/// because CI failure stack traces and exit summaries appear at the end of a
/// failing step log.
pub fn parse_job_log(job_id: u64, raw: &str) -> WorkflowJobLog {
    let cleaned = dc_redact::redact_secrets(&strip_ansi_escapes(raw));
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return WorkflowJobLog {
            job_id,
            content: String::new(),
            truncated: false,
            total_bytes: 0,
            notice: "No failed step logs were reported for this job.".to_string(),
        };
    }
    let total_bytes = cleaned.len();
    if total_bytes <= MAX_JOB_LOG_BYTES {
        return WorkflowJobLog {
            job_id,
            content: cleaned,
            truncated: false,
            total_bytes,
            notice: String::new(),
        };
    }
    let mut start = total_bytes - MAX_JOB_LOG_BYTES;
    while start < total_bytes && !cleaned.is_char_boundary(start) {
        start += 1;
    }
    let slice = &cleaned[start..];
    let line_start = slice
        .find('\n')
        .map(|pos| pos + 1)
        .filter(|pos| *pos < slice.len())
        .unwrap_or(0);
    WorkflowJobLog {
        job_id,
        content: slice[line_start..].to_string(),
        truncated: true,
        total_bytes,
        notice: String::new(),
    }
}

/// Recognizes non-error stderr replies from `gh run view --log-failed` when a
/// job is still running, cancelled, skipped, or has no failed steps.
pub fn classify_non_failure_job_log_stderr(stderr: &str) -> Option<String> {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("still in progress")
        || lower.contains("in progress")
        || lower.contains("logs will be available")
    {
        return Some(
            "This job is still running; logs will be available once it completes.".to_string(),
        );
    }
    if lower.contains("cancelled") || lower.contains("canceled") {
        return Some("This job was cancelled before producing a failure log.".to_string());
    }
    if lower.contains("skipped") {
        return Some("This job was skipped; no failure log exists.".to_string());
    }
    if lower.contains("no failed") || lower.contains("did not fail") {
        return Some("No failed steps were recorded for this job.".to_string());
    }
    None
}

/// Fetches the structured job and step breakdown for one workflow run. Read-only.
pub fn fetch_run_jobs(repo_path: &str, run_id: u64) -> Result<WorkflowRunJobs, CommandError> {
    validate_run_id(run_id)?;
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = run_jobs_argv(&remote, run_id)?;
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
    parse_run_jobs(run_id, &output.stdout).map_err(CommandError::from)
}

/// Fetches bounded failure logs for one GitHub Actions job. Read-only.
///
/// Jobs that are still running, cancelled, skipped, or passed return `Ok` with
/// a calm `notice` rather than an error so the UI never treats them as failures.
pub fn fetch_job_log(repo_path: &str, job_id: u64) -> Result<WorkflowJobLog, CommandError> {
    validate_run_id(job_id)?;
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = job_log_argv(&remote, job_id)?;
    let refs: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let output = capture_command("gh", &refs, Some(&repo), GH_CALL_TIMEOUT, &[])?;
    if !output.success {
        let err = crate::engine::process::byte_tail(&output.stderr, MAX_GH_ERROR_BYTES);
        if let Some(notice) = classify_non_failure_job_log_stderr(&err) {
            return Ok(WorkflowJobLog {
                job_id,
                content: String::new(),
                truncated: false,
                total_bytes: 0,
                notice,
            });
        }
        return Err(if err.is_empty() {
            format!("gh exited {}", output.status_code).into()
        } else {
            err.trim().to_string().into()
        });
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    Ok(parse_job_log(job_id, &raw))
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
    load_workflows_report_for_remote(repo_path, None)
}

pub fn load_workflows_report_for_remote(
    repo_path: &str,
    remote_name: Option<&str>,
) -> WorkflowsReport {
    if let Ok(named) = super::forge::resolve_forge_remote(repo_path, remote_name) {
        if named.repo.kind != super::forge::ForgeKind::GitHub {
            // GitHub Actions workflows do not exist on other forges; their
            // pipelines come through the Remote context instead.
            return WorkflowsReport::unavailable(true, None);
        }
    }
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match resolve_github_remote(repo_path, remote_name) {
        Ok(Some(named)) => named.github,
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
    match list_workflows_page(&remote, None, WORKFLOW_DISPLAY_LIMIT) {
        Ok(page) => WorkflowsReport {
            available: true,
            cli_present: true,
            workflows: page.items,
            truncated: page.has_more,
            total_count: page.total_count,
            has_more: page.has_more,
            next_cursor: page.next_cursor,
            error: None,
        },
        Err(e) => WorkflowsReport::unavailable(true, Some(e.into_message())),
    }
}

pub fn load_workflows_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<WorkflowsPage, CommandError> {
    let gh = probe_gh_cli();
    let remote = resolve_github_remote(repo_path, remote_name)?
        .ok_or_else(|| CommandError::from("No GitHub remote configured"))?
        .github;
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return Err(CommandError::from(reason));
    }
    let size = super::bound_page_size(page_size, WORKFLOW_DISPLAY_LIMIT);
    list_workflows_page(&remote, cursor, size)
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
            rerun_run_argv(&ghes, 42).unwrap(),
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
            cancel_run_argv(&remote("github.com"), 7).unwrap(),
            vec!["gh", "run", "cancel", "7", "--repo", "acme/gitpulse"]
        );
        assert_eq!(
            rerun_run_argv(&remote("github.com"), 0).unwrap_err(),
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
            rerun_run_argv(&r, 1).unwrap(),
            cancel_run_argv(&r, 1).unwrap(),
            run_failed_log_argv(&r, 1).unwrap(),
            run_jobs_argv(&r, 1).unwrap(),
            job_log_argv(&r, 1).unwrap(),
        ] {
            assert_eq!(argv.first().map(String::as_str), Some("gh"));
        }
    }

    #[test]
    fn parse_workflows_rest_extracts_total_count_and_next_cursor() {
        let json = r#"{
            "total_count": 75,
            "workflows": [
                { "id": 1, "name": "CI", "path": ".github/workflows/ci.yml", "state": "active" },
                { "id": 2, "name": "Release", "path": ".github/workflows/release.yml", "state": "active" }
            ]
        }"#;
        let page1 = parse_workflows_rest(json.as_bytes(), 1, 50).unwrap();
        assert_eq!(page1.total_count, Some(75));
        assert!(page1.has_more);
        assert_eq!(page1.next_cursor.as_deref(), Some("2"));
        assert_eq!(page1.items.len(), 2);

        let page2 = parse_workflows_rest(json.as_bytes(), 2, 50).unwrap();
        assert_eq!(page2.total_count, Some(75));
        assert!(!page2.has_more);
        assert_eq!(page2.next_cursor, None);
    }

    #[test]
    fn run_failed_log_argv_validates_id_and_pins_repo() {
        let ghes = remote("acme.ghe.com");
        assert_eq!(
            run_failed_log_argv(&ghes, 99).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "99",
                "--log-failed",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            run_failed_log_argv(&remote("github.com"), 0).unwrap_err(),
            "Invalid workflow run id"
        );
    }

    #[test]
    fn parse_run_failed_log_strips_ansi_bidi_and_caps_on_utf8_boundary() {
        let small = parse_run_failed_log(7, "\x1b[31mFAIL\x1b[0m \u{202E}test\u{0007}\nline2");
        assert!(!small.truncated);
        assert_eq!(small.log, "FAIL test\nline2");

        let oversized = format!("header\n{}\nTAIL_ERROR_é", "é".repeat(MAX_RUN_LOG_BYTES));
        let capped = parse_run_failed_log(8, &oversized);
        assert!(capped.truncated);
        assert!(capped.log.len() <= MAX_RUN_LOG_BYTES);
        assert!(capped.log.ends_with("TAIL_ERROR_é"));
        assert!(capped.total_bytes > MAX_RUN_LOG_BYTES);
    }

    #[test]
    fn run_jobs_and_job_log_argv_validate_ids_and_pin_repo() {
        let ghes = remote("acme.ghe.com");
        assert_eq!(
            run_jobs_argv(&ghes, 99).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "99",
                "--json",
                "jobs",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            job_log_argv(&remote("github.com"), 555).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "--job",
                "555",
                "--log-failed",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert!(run_jobs_argv(&ghes, 0).is_err());
        assert!(job_log_argv(&ghes, 0).is_err());
    }

    #[test]
    fn parse_run_jobs_classifies_failed_running_cancelled_and_skipped_jobs() {
        let json = serde_json::json!({
            "jobs": [
                {
                    "databaseId": 101,
                    "name": "Frontend (ubuntu-latest)",
                    "status": "completed",
                    "conclusion": "failure",
                    "url": "https://github.com/acme/gitpulse/actions/runs/50/job/101",
                    "startedAt": "2026-12-01T10:00:00Z",
                    "completedAt": "2026-12-01T10:03:00Z",
                    "steps": [
                        { "number": 1, "name": "Checkout", "status": "completed", "conclusion": "success" },
                        { "number": 2, "name": "Unit tests", "status": "completed", "conclusion": "failure" },
                        { "number": 3, "name": "Upload", "status": "completed", "conclusion": "skipped" }
                    ]
                },
                {
                    "databaseId": 102,
                    "name": "Rust (macos-latest)",
                    "status": "in_progress",
                    "conclusion": null,
                    "steps": null
                },
                {
                    "databaseId": 103,
                    "name": "Lint",
                    "status": "completed",
                    "conclusion": "cancelled",
                    "steps": []
                }
            ]
        });
        let parsed = parse_run_jobs(50, json.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.run_id, 50);
        assert_eq!(parsed.jobs.len(), 3);
        assert_eq!(parsed.jobs[0].outcome, RunOutcome::Failed);
        assert_eq!(parsed.jobs[0].steps.len(), 3);
        assert_eq!(parsed.jobs[0].steps[1].outcome, RunOutcome::Failed);
        assert_eq!(parsed.jobs[0].steps[2].outcome, RunOutcome::Unknown);
        assert_eq!(parsed.jobs[1].outcome, RunOutcome::InFlight);
        assert!(parsed.jobs[1].steps.is_empty());
        assert_eq!(parsed.jobs[2].outcome, RunOutcome::Cancelled);
        assert!(parse_run_jobs(50, b"not json").is_err());
    }

    #[test]
    fn parse_job_log_strips_ansi_caps_tail_on_line_boundary_and_handles_empty() {
        let empty = parse_job_log(7, "   \n  ");
        assert!(empty.content.is_empty());
        assert!(!empty.truncated);
        assert!(!empty.notice.is_empty());

        let ansi = parse_job_log(7, "\x1b[31mFAIL\x1b[0m src/app.test.ts\n");
        assert_eq!(ansi.content, "FAIL src/app.test.ts\n");
        assert!(!ansi.truncated);
        assert!(ansi.notice.is_empty());

        let mut big = String::new();
        for i in 0..8000 {
            big.push_str(&format!("line {i:05}: test output payload padding here\n"));
        }
        big.push_str("FINAL ERROR: assertion failed\n");
        let capped = parse_job_log(7, &big);
        assert!(capped.truncated);
        assert_eq!(capped.total_bytes, big.len());
        assert!(capped.content.len() <= MAX_JOB_LOG_BYTES);
        assert!(capped.content.ends_with("FINAL ERROR: assertion failed\n"));
        assert!(capped.content.starts_with("line "));

        assert!(classify_non_failure_job_log_stderr(
            "run 50 is still in progress; logs will be available when it is complete"
        )
        .is_some());
        assert!(classify_non_failure_job_log_stderr("job was cancelled").is_some());
        assert!(classify_non_failure_job_log_stderr("job was skipped").is_some());
        assert!(classify_non_failure_job_log_stderr("HTTP 500 internal server error").is_none());
    }

    #[test]
    fn failed_and_job_logs_redact_secrets() {
        let synthetic_token = format!("ghp_{}", "b".repeat(36));
        let raw = format!(
            "step 1 ok\n\x1b[31merror: assertion failed with token={synthetic_token}\x1b[0m\n"
        );
        let run_log = parse_run_failed_log(99, &raw);
        assert!(!run_log.log.contains(&synthetic_token));
        assert!(!run_log.log.contains("\x1b["));
        assert!(run_log.log.contains("assertion failed"));
        let job_log = parse_job_log(7, &raw);
        assert!(!job_log.content.contains(&synthetic_token));
        assert!(job_log.content.contains("assertion failed"));
    }
}
