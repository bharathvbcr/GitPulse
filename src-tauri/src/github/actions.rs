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

use super::ci_watch_playbook::{
    extract_framed_log_snippet, FramedCiLogSnippet, MAX_CI_LOG_SNIPPET_BYTES,
};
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

/// Upper bound on jobs retained for one workflow run diagnostics response.
pub const MAX_RUN_DIAGNOSTICS_JOBS: usize = 50;

/// Per-job status from `gh run view <id> --json jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobInfo {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub url: String,
    pub failed_steps: Vec<String>,
}

/// Read-only diagnostics for a workflow run: per-job status plus redacted,
/// bounded, untrusted-delimited failing log snippet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunDiagnostics {
    pub run_id: u64,
    pub jobs: Vec<WorkflowJobInfo>,
    pub jobs_truncated: bool,
    pub failed_job_count: usize,
    pub log_snippet: Option<FramedCiLogSnippet>,
    pub jobs_error: Option<String>,
    pub log_error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhRunJobsEnvelope {
    #[serde(default)]
    jobs: Vec<GhRunJob>,
}

#[derive(Debug, Deserialize)]
struct GhRunJob {
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    steps: Vec<GhRunStep>,
}

#[derive(Debug, Deserialize)]
struct GhRunStep {
    #[serde(default)]
    name: String,
    #[serde(default)]
    conclusion: Option<String>,
}

/// Pure argv builder for `gh run view <id> --json jobs` pinned to `remote`.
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

/// Pure argv builder for `gh run view <id> --log-failed` pinned to `remote`.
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

fn is_failed_conclusion(conclusion: &str) -> bool {
    matches!(
        conclusion.to_ascii_lowercase().as_str(),
        "failure" | "timed_out" | "startup_failure" | "action_required"
    )
}

/// Parses `gh run view <id> --json jobs` into bounded [`WorkflowJobInfo`] rows.
pub fn parse_run_jobs(stdout: &[u8]) -> Result<(Vec<WorkflowJobInfo>, bool, usize), String> {
    let envelope: GhRunJobsEnvelope = serde_json::from_slice(stdout)
        .map_err(|error| format!("could not parse gh run jobs output: {error}"))?;
    let total_failed = envelope
        .jobs
        .iter()
        .filter(|job| job.conclusion.as_deref().is_some_and(is_failed_conclusion))
        .count();
    let truncated = envelope.jobs.len() > MAX_RUN_DIAGNOSTICS_JOBS;
    let jobs = envelope
        .jobs
        .into_iter()
        .take(MAX_RUN_DIAGNOSTICS_JOBS)
        .map(|job| {
            let conclusion = job.conclusion.unwrap_or_default();
            let failed_steps = job
                .steps
                .into_iter()
                .filter(|step| step.conclusion.as_deref().is_some_and(is_failed_conclusion))
                .map(|step| sanitize_gh_title(&step.name))
                .filter(|name| !name.is_empty())
                .collect();
            WorkflowJobInfo {
                name: sanitize_gh_title(&job.name),
                status: job.status,
                conclusion,
                url: job.url,
                failed_steps,
            }
        })
        .collect();
    Ok((jobs, truncated, total_failed))
}

/// Fetches per-job status and redacted failing logs for one workflow run.
///
/// Read-only and ungated. Degrades gracefully if either `jobs` or `--log-failed`
/// fails independently so the UI still shows whichever half succeeded.
pub fn fetch_run_diagnostics(
    repo_path: &str,
    run_id: u64,
) -> Result<WorkflowRunDiagnostics, CommandError> {
    validate_run_id(run_id)?;
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;

    let jobs_args = run_jobs_argv(&remote, run_id)?;
    let (jobs, jobs_truncated, failed_job_count, jobs_error) =
        match run_gh_in(repo_path, &jobs_args) {
            Ok(stdout) => match parse_run_jobs(stdout.as_bytes()) {
                Ok((jobs, truncated, failed)) => (jobs, truncated, failed, None),
                Err(err) => (Vec::new(), false, 0, Some(err)),
            },
            Err(err) => (Vec::new(), false, 0, Some(err.into_message())),
        };

    let log_args = run_failed_log_argv(&remote, run_id)?;
    let (log_snippet, log_error) = match run_gh_in(repo_path, &log_args) {
        Ok(raw_log) => {
            if raw_log.trim().is_empty() {
                (None, None)
            } else {
                (
                    Some(extract_framed_log_snippet(
                        &raw_log,
                        MAX_CI_LOG_SNIPPET_BYTES,
                    )),
                    None,
                )
            }
        }
        Err(err) => (None, Some(err.into_message())),
    };

    if jobs_error.is_some() && log_error.is_some() {
        return Err(CommandError::from(format!(
            "Could not load diagnostics for run #{run_id}: {}",
            jobs_error.unwrap_or_default()
        )));
    }

    Ok(WorkflowRunDiagnostics {
        run_id,
        jobs,
        jobs_truncated,
        failed_job_count,
        log_snippet,
        jobs_error,
        log_error,
    })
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
            run_failed_log_argv(&r, 1).unwrap(),
        ] {
            assert_eq!(argv.first().map(String::as_str), Some("gh"));
        }
    }

    #[test]
    fn run_diagnostics_argv_and_jobs_parsing() {
        let ghes = remote("acme.ghe.com");
        assert_eq!(
            run_jobs_argv(&ghes, 555).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "555",
                "--json",
                "jobs",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert_eq!(
            run_failed_log_argv(&ghes, 555).unwrap(),
            vec![
                "gh",
                "run",
                "view",
                "555",
                "--log-failed",
                "--repo",
                "acme.ghe.com/acme/gitpulse"
            ]
        );
        assert!(run_jobs_argv(&ghes, 0).is_err());
        assert!(run_failed_log_argv(&ghes, 0).is_err());

        let payload = serde_json::json!({
            "jobs": [
                {
                    "name": "test-rust",
                    "status": "completed",
                    "conclusion": "failure",
                    "url": "https://github.com/acme/gitpulse/actions/runs/555/job/1",
                    "steps": [
                        { "name": "Checkout", "conclusion": "success" },
                        { "name": "cargo test", "conclusion": "failure" }
                    ]
                },
                {
                    "name": "lint",
                    "status": "completed",
                    "conclusion": "success",
                    "url": "https://github.com/acme/gitpulse/actions/runs/555/job/2",
                    "steps": []
                }
            ]
        });
        let (jobs, truncated, failed_count) =
            parse_run_jobs(&serde_json::to_vec(&payload).unwrap()).unwrap();
        assert!(!truncated);
        assert_eq!(failed_count, 1);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].name, "test-rust");
        assert_eq!(jobs[0].failed_steps, vec!["cargo test"]);
        assert_eq!(jobs[1].conclusion, "success");
    }

    #[test]
    fn run_diagnostics_framed_log_redacts_secrets() {
        let fake_token = format!("ghp_{}", "b".repeat(36));
        let raw = format!("step 1 ok\nerror: auth failed with token {fake_token}\nexit code 1\n");
        let snippet = extract_framed_log_snippet(&raw, MAX_CI_LOG_SNIPPET_BYTES);
        assert!(snippet.redacted_secrets >= 1);
        assert!(!snippet.framed_text.contains(&fake_token));
        assert!(snippet
            .framed_text
            .starts_with(crate::github::ci_watch_playbook::UNTRUSTED_CI_LOG_BEGIN));
        assert!(snippet
            .framed_text
            .ends_with(crate::github::ci_watch_playbook::UNTRUSTED_CI_LOG_END));
    }
}
