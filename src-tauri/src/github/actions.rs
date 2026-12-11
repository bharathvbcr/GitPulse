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
    discover_github_remote, gh_cli_reported_present, gh_unavailable_reason, probe_gh_cli,
    GitHubRepoRef, MAX_GH_ERROR_BYTES,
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

/// Upper bound on failed log tails returned to the UI (64 KiB).
pub const FAILED_LOG_MAX_BYTES: usize = 64 * 1024;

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

/// One step inside a GitHub Actions job (`gh run view <id> --json jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobStep {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub number: u64,
}

/// One job inside a GitHub Actions workflow run (`gh run view <id> --json jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobInfo {
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub url: String,
    pub started_at: String,
    pub completed_at: String,
    pub steps: Vec<WorkflowJobStep>,
}

/// Wire payload of `cmd_github_run_jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunJobsReport {
    pub available: bool,
    pub cli_present: bool,
    pub run_id: u64,
    pub jobs: Vec<WorkflowJobInfo>,
    pub error: Option<String>,
}

impl WorkflowRunJobsReport {
    pub fn unavailable(run_id: u64, cli_present: bool, error: Option<String>) -> Self {
        Self {
            available: false,
            cli_present,
            run_id,
            jobs: Vec::new(),
            error,
        }
    }
}

/// Wire payload of `cmd_github_run_failed_log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunFailedLogReport {
    pub available: bool,
    pub cli_present: bool,
    pub run_id: u64,
    pub job_id: Option<u64>,
    pub log: String,
    pub truncated: bool,
    pub total_bytes: usize,
    pub error: Option<String>,
}

impl WorkflowRunFailedLogReport {
    pub fn unavailable(
        run_id: u64,
        job_id: Option<u64>,
        cli_present: bool,
        error: Option<String>,
    ) -> Self {
        Self {
            available: false,
            cli_present,
            run_id,
            job_id,
            log: String::new(),
            truncated: false,
            total_bytes: 0,
            error,
        }
    }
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
    conclusion: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "startedAt", default)]
    started_at: String,
    #[serde(rename = "completedAt", default)]
    completed_at: String,
    #[serde(default)]
    steps: Vec<GhRunJobStep>,
}

#[derive(Debug, Deserialize)]
struct GhRunJobStep {
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: String,
    #[serde(default)]
    number: u64,
}

const BIDI_OVERRIDE_CHARS: &[char] = &[
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
    '\u{2069}',
];

/// Strips ANSI escape sequences (CSI, OSC, and 2-byte ESC sequences),
/// bidirectional overrides, hidden format chars, and unsafe control chars
/// while keeping `\n` and `\t` (normalizing `\r\n` to `\n`).
pub fn strip_ansi_and_controls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI sequence: parameter/intermediate bytes 0x20..=0x3F, final 0x40..=0x7E.
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC sequence terminated by BEL (\x07) or ST (ESC \).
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
                Some(next) if (' '..='~').contains(&next) => {
                    chars.next();
                }
                _ => {}
            }
            continue;
        }
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
                out.push('\n');
            }
            continue;
        }
        if c == '\n' || c == '\t' {
            out.push(c);
            continue;
        }
        if c.is_control() || BIDI_OVERRIDE_CHARS.contains(&c) || crate::alerts::text::is_hidden(c) {
            continue;
        }
        out.push(c);
    }
    out
}

/// Strips control/bidi/ANSI sequences from single-line job and step names.
fn sanitize_single_line(input: &str) -> String {
    strip_ansi_and_controls(input)
        .replace(['\n', '\t'], " ")
        .trim()
        .to_string()
}

/// Keeps the tail of a sanitized log within `max_bytes` on a valid UTF-8 char
/// boundary, preferring to start on a newline boundary when one is nearby.
pub fn cap_log_tail(sanitized: &str, max_bytes: usize) -> (String, bool) {
    if sanitized.len() <= max_bytes {
        return (sanitized.to_string(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }
    let mut start = sanitized.len().saturating_sub(max_bytes);
    while start < sanitized.len() && !sanitized.is_char_boundary(start) {
        start += 1;
    }
    if let Some(nl_offset) = sanitized[start..].find('\n') {
        if nl_offset < 256 && start + nl_offset + 1 < sanitized.len() {
            start += nl_offset + 1;
        }
    }
    (sanitized[start..].to_string(), true)
}

/// Exact argv for fetching jobs and steps of a workflow run (`gh run view <run_id> --json jobs`).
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

/// Exact argv for fetching failed logs of a workflow run (`gh run view <run_id> --log-failed`),
/// optionally filtered to a single job via `--job <job_id>`.
pub fn run_failed_log_argv(
    remote: &GitHubRepoRef,
    run_id: u64,
    job_id: Option<u64>,
) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    if let Some(jid) = job_id {
        if jid == 0 {
            return Err("Invalid workflow job id".into());
        }
    }
    let mut args = vec![
        "gh".to_string(),
        "run".to_string(),
        "view".to_string(),
        run_id.to_string(),
        "--log-failed".to_string(),
    ];
    if let Some(jid) = job_id {
        args.push("--job".to_string());
        args.push(jid.to_string());
    }
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

pub fn parse_run_jobs(stdout: &[u8]) -> Result<Vec<WorkflowJobInfo>, String> {
    let payload: GhRunJobsPayload = serde_json::from_slice(stdout)
        .map_err(|error| format!("could not parse gh run jobs output: {error}"))?;
    Ok(payload
        .jobs
        .into_iter()
        .map(|job| WorkflowJobInfo {
            id: job.database_id,
            name: sanitize_single_line(&job.name),
            status: sanitize_single_line(&job.status),
            conclusion: sanitize_single_line(&job.conclusion),
            url: sanitize_single_line(&job.url),
            started_at: sanitize_single_line(&job.started_at),
            completed_at: sanitize_single_line(&job.completed_at),
            steps: job
                .steps
                .into_iter()
                .map(|step| WorkflowJobStep {
                    name: sanitize_single_line(&step.name),
                    status: sanitize_single_line(&step.status),
                    conclusion: sanitize_single_line(&step.conclusion),
                    number: step.number,
                })
                .collect(),
        })
        .collect())
}

/// Fetches jobs and steps for one Actions run on demand. Read-only.
pub fn load_run_jobs_report(repo_path: &str, run_id: u64) -> WorkflowRunJobsReport {
    if let Err(err) = validate_run_id(run_id) {
        return WorkflowRunJobsReport::unavailable(run_id, false, Some(err));
    }
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return WorkflowRunJobsReport::unavailable(
                run_id,
                cli_present,
                Some("No GitHub remote configured".into()),
            )
        }
        Err(e) => {
            return WorkflowRunJobsReport::unavailable(run_id, cli_present, Some(e.into_message()))
        }
    };
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return WorkflowRunJobsReport::unavailable(run_id, cli_present, Some(reason));
    }
    let args = match run_jobs_argv(&remote, run_id) {
        Ok(a) => a,
        Err(e) => return WorkflowRunJobsReport::unavailable(run_id, true, Some(e)),
    };
    let repo = match validate_repo(repo_path) {
        Ok(r) => r,
        Err(e) => return WorkflowRunJobsReport::unavailable(run_id, true, Some(e.into_message())),
    };
    let refs: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let output = match capture_command("gh", &refs, Some(&repo), GH_CALL_TIMEOUT, &[]) {
        Ok(out) => out,
        Err(e) => return WorkflowRunJobsReport::unavailable(run_id, true, Some(e.into_message())),
    };
    if !output.success {
        let err = crate::engine::process::byte_tail(&output.stderr, MAX_GH_ERROR_BYTES);
        let msg = if err.is_empty() {
            format!("gh exited {}", output.status_code)
        } else {
            err.trim().to_string()
        };
        return WorkflowRunJobsReport::unavailable(run_id, true, Some(msg));
    }
    match parse_run_jobs(&output.stdout) {
        Ok(jobs) => WorkflowRunJobsReport {
            available: true,
            cli_present: true,
            run_id,
            jobs,
            error: None,
        },
        Err(e) => WorkflowRunJobsReport::unavailable(run_id, true, Some(e)),
    }
}

/// Fetches bounded, sanitized failed logs for one Actions run (and optional job)
/// on demand. Read-only.
pub fn load_run_failed_log_report(
    repo_path: &str,
    run_id: u64,
    job_id: Option<u64>,
) -> WorkflowRunFailedLogReport {
    if let Err(err) = validate_run_id(run_id) {
        return WorkflowRunFailedLogReport::unavailable(run_id, job_id, false, Some(err));
    }
    if let Some(0) = job_id {
        return WorkflowRunFailedLogReport::unavailable(
            run_id,
            job_id,
            false,
            Some("Invalid workflow job id".into()),
        );
    }
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return WorkflowRunFailedLogReport::unavailable(
                run_id,
                job_id,
                cli_present,
                Some("No GitHub remote configured".into()),
            )
        }
        Err(e) => {
            return WorkflowRunFailedLogReport::unavailable(
                run_id,
                job_id,
                cli_present,
                Some(e.into_message()),
            )
        }
    };
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return WorkflowRunFailedLogReport::unavailable(run_id, job_id, cli_present, Some(reason));
    }
    let args = match run_failed_log_argv(&remote, run_id, job_id) {
        Ok(a) => a,
        Err(e) => return WorkflowRunFailedLogReport::unavailable(run_id, job_id, true, Some(e)),
    };
    let repo = match validate_repo(repo_path) {
        Ok(r) => r,
        Err(e) => {
            return WorkflowRunFailedLogReport::unavailable(
                run_id,
                job_id,
                true,
                Some(e.into_message()),
            )
        }
    };
    let refs: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let output = match capture_command("gh", &refs, Some(&repo), GH_CALL_TIMEOUT, &[]) {
        Ok(out) => out,
        Err(e) => {
            return WorkflowRunFailedLogReport::unavailable(
                run_id,
                job_id,
                true,
                Some(e.into_message()),
            )
        }
    };
    if !output.success {
        let err = crate::engine::process::byte_tail(&output.stderr, MAX_GH_ERROR_BYTES);
        let msg = if err.is_empty() {
            format!("gh exited {}", output.status_code)
        } else {
            err.trim().to_string()
        };
        return WorkflowRunFailedLogReport::unavailable(run_id, job_id, true, Some(msg));
    }
    let sanitized = strip_ansi_and_controls(&output.stdout_text());
    let total_bytes = sanitized.len();
    let (log, truncated) = cap_log_tail(&sanitized, FAILED_LOG_MAX_BYTES);
    WorkflowRunFailedLogReport {
        available: true,
        cli_present: true,
        run_id,
        job_id,
        log,
        truncated,
        total_bytes,
        error: None,
    }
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
            run_jobs_argv(&r, 1).unwrap(),
            run_failed_log_argv(&r, 1, None).unwrap(),
            run_failed_log_argv(&r, 1, Some(2)).unwrap(),
        ] {
            assert_eq!(argv.first().map(String::as_str), Some("gh"));
        }
    }

    #[test]
    fn run_jobs_and_failed_log_argv_validate_and_pin_repo() {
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
            run_failed_log_argv(&remote("github.com"), 99, None).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "99",
                "--log-failed",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert_eq!(
            run_failed_log_argv(&remote("github.com"), 99, Some(555)).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "99",
                "--log-failed",
                "--job",
                "555",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert!(run_jobs_argv(&ghes, 0).is_err());
        assert!(run_failed_log_argv(&ghes, 0, None).is_err());
        assert!(run_failed_log_argv(&ghes, 99, Some(0)).is_err());
    }

    #[test]
    fn parse_run_jobs_extracts_jobs_and_failed_steps() {
        let json = serde_json::json!({
            "jobs": [
                {
                    "databaseId": 1001,
                    "name": "rust-tests (ubuntu-latest)",
                    "status": "completed",
                    "conclusion": "failure",
                    "url": "https://github.com/acme/gitpulse/actions/runs/99/job/1001",
                    "startedAt": "2026-12-11T00:00:00Z",
                    "completedAt": "2026-12-11T00:01:42Z",
                    "steps": [
                        {"name": "Checkout", "status": "completed", "conclusion": "success", "number": 1},
                        {"name": "Run cargo test --workspace", "status": "completed", "conclusion": "failure", "number": 2}
                    ]
                }
            ]
        });
        let jobs = parse_run_jobs(json.to_string().as_bytes()).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, 1001);
        assert_eq!(jobs[0].name, "rust-tests (ubuntu-latest)");
        assert_eq!(jobs[0].conclusion, "failure");
        assert_eq!(jobs[0].steps.len(), 2);
        assert_eq!(jobs[0].steps[1].name, "Run cargo test --workspace");
        assert_eq!(jobs[0].steps[1].conclusion, "failure");
        assert!(parse_run_jobs(b"not json").is_err());
    }

    #[test]
    fn strip_ansi_and_controls_removes_escapes_and_bidi_while_keeping_newlines() {
        let raw = "\x1b[31merror\x1b[0m: test\u{202E} failed\x07\r\n\tleft: \"a\"\x1b]0;title\x07\nright: \"b\"";
        assert_eq!(
            strip_ansi_and_controls(raw),
            "error: test failed\n\tleft: \"a\"\nright: \"b\""
        );
    }

    #[test]
    fn cap_log_tail_keeps_last_bytes_on_utf8_boundary() {
        let body = format!(
            "prefix\n{}é\nfinal error line",
            "x".repeat(FAILED_LOG_MAX_BYTES)
        );
        let (tail, truncated) = cap_log_tail(&body, FAILED_LOG_MAX_BYTES);
        assert!(truncated);
        assert!(tail.len() <= FAILED_LOG_MAX_BYTES);
        assert!(tail.ends_with("final error line"));
    }
}
