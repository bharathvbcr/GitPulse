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
    let clean = super::sanitize_gh_body(&strip_ansi_escapes(raw));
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
    if let Ok(Some(forge_ref)) = super::forge::discover_forge_remote(repo_path) {
        if forge_ref.kind != super::forge::ForgeKind::GitHub {
            // GitHub Actions workflows do not exist on other forges; their
            // pipelines come through the Remote context instead.
            return WorkflowsReport::unavailable(true, None);
        }
    }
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
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<WorkflowsPage, CommandError> {
    let gh = probe_gh_cli();
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::from("No GitHub remote configured"))?;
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
}
