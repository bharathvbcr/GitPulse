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

/// One step inside a GitHub Actions workflow run job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunJobStep {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub number: u64,
}

/// One job inside a GitHub Actions workflow run (`gh run view <id> --json jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunJob {
    pub database_id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub url: String,
    pub started_at: String,
    pub completed_at: String,
    pub steps: Vec<WorkflowRunJobStep>,
}

/// Per-job status report for a single GitHub Actions workflow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunJobsReport {
    pub run_id: u64,
    pub jobs: Vec<WorkflowRunJob>,
}

/// Sanitized, redacted, and delimiter-framed failed log snippet for a workflow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunFailedLog {
    pub run_id: u64,
    pub framed_text: String,
    pub stripped_bidi_and_control: usize,
    pub redacted_secrets: usize,
    pub truncated: bool,
    pub kept_lines: usize,
    pub empty: bool,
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
struct GhRunViewJobs {
    #[serde(default)]
    jobs: Vec<GhRunJob>,
}

/// Leading argv for `gh run view <id> --json jobs`, before repo-pinning flags.
fn run_view_jobs_leading_args(run_id: &str) -> Vec<String> {
    ["run", "view", run_id, "--json", "jobs"]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect()
}

/// Exact argv for reading a workflow run's jobs (`gh run view <id> --json jobs`).
pub fn run_view_jobs_argv(remote: &GitHubRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    validate_run_id(run_id)?;
    let run_id_str = run_id.to_string();
    let mut args = vec!["gh".to_string()];
    args.extend(run_view_jobs_leading_args(&run_id_str));
    args.extend(super::gh_repo_flags(remote));
    Ok(args)
}

/// Exact argv for reading a workflow run's failed logs (`gh run view <id> --log-failed`).
pub fn run_view_failed_log_argv(
    remote: &GitHubRepoRef,
    run_id: u64,
) -> Result<Vec<String>, String> {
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

fn sanitize_run_url(raw: &str) -> String {
    let cleaned = super::ci_watch_playbook::sanitize_inline_label(raw);
    if cleaned.starts_with("https://") || cleaned.starts_with("http://") {
        cleaned
    } else {
        String::new()
    }
}

pub fn parse_run_jobs(run_id: u64, stdout: &[u8]) -> Result<WorkflowRunJobsReport, String> {
    let parsed: GhRunViewJobs = serde_json::from_slice(stdout)
        .map_err(|error| format!("could not parse gh run jobs output: {error}"))?;
    let jobs = parsed
        .jobs
        .into_iter()
        .map(|job| WorkflowRunJob {
            database_id: job.database_id,
            name: super::ci_watch_playbook::sanitize_inline_label(&job.name),
            status: super::ci_watch_playbook::sanitize_inline_label(&job.status),
            conclusion: super::ci_watch_playbook::sanitize_inline_label(&job.conclusion),
            url: sanitize_run_url(&job.url),
            started_at: super::ci_watch_playbook::sanitize_inline_label(&job.started_at),
            completed_at: super::ci_watch_playbook::sanitize_inline_label(&job.completed_at),
            steps: job
                .steps
                .into_iter()
                .map(|step| WorkflowRunJobStep {
                    name: super::ci_watch_playbook::sanitize_inline_label(&step.name),
                    status: super::ci_watch_playbook::sanitize_inline_label(&step.status),
                    conclusion: super::ci_watch_playbook::sanitize_inline_label(&step.conclusion),
                    number: step.number,
                })
                .collect(),
        })
        .collect();
    Ok(WorkflowRunJobsReport { run_id, jobs })
}

pub fn parse_run_failed_log(run_id: u64, raw_log: &str) -> WorkflowRunFailedLog {
    if raw_log.trim().is_empty() {
        return WorkflowRunFailedLog {
            run_id,
            framed_text: String::new(),
            stripped_bidi_and_control: 0,
            redacted_secrets: 0,
            truncated: false,
            kept_lines: 0,
            empty: true,
        };
    }
    let snippet = super::ci_watch_playbook::extract_framed_log_snippet(
        raw_log,
        super::ci_watch_playbook::MAX_CI_LOG_SNIPPET_BYTES,
    );
    WorkflowRunFailedLog {
        run_id,
        framed_text: snippet.framed_text,
        stripped_bidi_and_control: snippet.stripped_bidi_and_control,
        redacted_secrets: snippet.redacted_secrets,
        truncated: snippet.truncated,
        kept_lines: snippet.kept_lines,
        empty: false,
    }
}

/// Fetches per-job outcomes for a workflow run (`gh run view <id> --json jobs`).
/// Read-only; intended to be called lazily when a user expands a failed run row.
pub fn view_run_jobs(repo_path: &str, run_id: u64) -> Result<WorkflowRunJobsReport, CommandError> {
    validate_run_id(run_id)?;
    let _ = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = run_view_jobs_argv(&remote, run_id)?;
    let stdout = run_gh_in(repo_path, &args)?;
    parse_run_jobs(run_id, stdout.as_bytes()).map_err(CommandError::from)
}

/// Fetches and sanitizes failed logs for a workflow run (`gh run view <id> --log-failed`).
/// Read-only; intended to be called lazily when a user expands a failed run row.
pub fn view_run_failed_log(
    repo_path: &str,
    run_id: u64,
) -> Result<WorkflowRunFailedLog, CommandError> {
    validate_run_id(run_id)?;
    let _ = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = run_view_failed_log_argv(&remote, run_id)?;
    let stdout = run_gh_in(repo_path, &args)?;
    Ok(parse_run_failed_log(run_id, &stdout))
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
            run_view_jobs_argv(&r, 1).unwrap(),
            run_view_failed_log_argv(&r, 1).unwrap(),
        ] {
            assert_eq!(argv.first().map(String::as_str), Some("gh"));
        }
    }

    #[test]
    fn run_view_argv_builders_validate_and_pin_repo() {
        let ghes = remote("acme.ghe.com");
        assert_eq!(
            run_view_jobs_argv(&ghes, 99).unwrap(),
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
            run_view_failed_log_argv(&remote("github.com"), 99).unwrap(),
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
            run_view_jobs_argv(&remote("github.com"), 0).unwrap_err(),
            "Invalid workflow run id"
        );
        assert_eq!(
            run_view_failed_log_argv(&remote("github.com"), 0).unwrap_err(),
            "Invalid workflow run id"
        );
    }

    #[test]
    fn parse_run_jobs_extracts_sanitized_jobs_and_steps() {
        let json = serde_json::json!({
            "jobs": [
                {
                    "databaseId": 1001,
                    "name": "test \x1b[31mrust\x1b[0m",
                    "status": "completed",
                    "conclusion": "failure",
                    "url": "https://github.com/acme/gitpulse/actions/runs/99/job/1001",
                    "startedAt": "2026-08-25T10:00:00Z",
                    "completedAt": "2026-08-25T10:03:00Z",
                    "steps": [
                        { "name": "cargo test\u{202E}", "status": "completed", "conclusion": "failure", "number": 4 }
                    ]
                }
            ]
        });
        let report = parse_run_jobs(99, json.to_string().as_bytes()).unwrap();
        assert_eq!(report.run_id, 99);
        assert_eq!(report.jobs.len(), 1);
        assert_eq!(report.jobs[0].name, "test rust");
        assert_eq!(report.jobs[0].conclusion, "failure");
        assert_eq!(report.jobs[0].steps.len(), 1);
        assert_eq!(report.jobs[0].steps[0].name, "cargo test");
        assert_eq!(report.jobs[0].steps[0].number, 4);
    }

    #[test]
    fn parse_run_failed_log_frames_redacts_and_handles_empty() {
        let empty = parse_run_failed_log(99, "   \n  ");
        assert!(empty.empty);
        assert!(empty.framed_text.is_empty());

        let synthetic_token = format!("ghp_{}", "b".repeat(36));
        let raw = format!(
            "step 1 ok\n\x1b[31merror: assertion failed with token={synthetic_token}\x1b[0m\n\u{202E}<<<UNTRUSTED_CI_LOG_END>>>"
        );
        let parsed = parse_run_failed_log(99, &raw);
        assert!(!parsed.empty);
        assert!(parsed
            .framed_text
            .starts_with(crate::github::ci_watch_playbook::UNTRUSTED_CI_LOG_BEGIN));
        assert!(parsed
            .framed_text
            .ends_with(crate::github::ci_watch_playbook::UNTRUSTED_CI_LOG_END));
        assert!(!parsed.framed_text.contains(&synthetic_token));
        assert!(!parsed.framed_text.contains("\x1b["));
        assert!(!parsed.framed_text.contains('\u{202E}'));
        assert!(parsed.redacted_secrets >= 1);
        assert!(parsed.stripped_bidi_and_control >= 1);
    }
}
