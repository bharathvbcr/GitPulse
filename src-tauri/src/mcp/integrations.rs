//! Read-only external forge and issue-tracker MCP views.
//!
//! Every function here is strictly read-only (`readOnlyHint: true`) and reuses
//! the shared forge/tracker backends (`crate::github`, `crate::github::forge`,
//! and `crate::task_source`) so SSRF validation, 512 KiB HTTP caps, 15s
//! timeouts, non-interactive keychain lookups, and secret redaction apply
//! uniformly across desktop IPC and `waylode-mcp`.

use crate::github::forge::{
    bitbucket::BitbucketProvider,
    gitlab::GitLabProvider,
    trackers::{fetch_jira_issues, fetch_linear_issues, WorkbenchImportedTask},
    ForgeKind, ForgeProvider, ForgeRepoRef,
};
use crate::github::{GitHubContext, WorkflowRunInfo, MAX_PR_DIFF_BYTES};
use crate::task_source::{
    compute_dedup_key, github::GitHubIssuesSource, jira::JiraAdapter, linear::LinearAdapter,
    sanitize_external_task_url, sanitize_snippet, sanitize_title, trello::TrelloAdapter,
    validate_safe_https_url, NormalizedExternalTask, SourceAvailability, TaskFilter, TaskSource,
    TaskSourceError, TaskSourceKind,
};
use serde_json::{json, Value};
use std::path::PathBuf;

/// Default inline PR diff cap for MCP calls (64 KiB) so PR details + diff fit
/// comfortably within stdio frame budgets unless a caller asks for more.
pub const DEFAULT_PR_DIFF_BYTES: usize = 64 * 1024;

/// Maximum runs or tracker issues returned per call.
pub const MAX_INTEGRATION_ITEMS: usize = 50;

/// Recursively redacts secrets from every string inside a JSON value.
fn redact_json_strings(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(dc_redact::redact_secrets(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_json_strings).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, redact_json_strings(v)))
                .collect(),
        ),
        other => other,
    }
}

fn redact_text(raw: &str) -> String {
    dc_redact::redact_secrets(raw)
}

fn config_dir() -> Option<PathBuf> {
    crate::tool_config::config_path()
        .ok()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
}

/// Truncates `text` to at most `max_bytes` on a UTF-8 line boundary.
pub(crate) fn bound_diff_text(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = text[..end]
        .rfind('\n')
        .filter(|pos| *pos > 0)
        .unwrap_or(end);
    (text[..line_cut].to_string(), true)
}

fn empty_forge_context(
    checked: bool,
    cli_present: bool,
    forge: Option<ForgeRepoRef>,
    error: String,
) -> Value {
    let (host, owner, repo, html_url) = match &forge {
        Some(f) => (
            f.host.clone(),
            f.owner.clone(),
            f.name.clone(),
            f.html_url(),
        ),
        None => (String::new(), String::new(), String::new(), String::new()),
    };
    json!({
        "ok": false,
        "available": false,
        "checked": checked,
        "cli_present": cli_present,
        "forge": forge,
        "host": host,
        "owner": owner,
        "repo": repo,
        "html_url": html_url,
        "pull_requests": [],
        "prs_truncated": false,
        "prs_error": null,
        "issues": [],
        "issues_truncated": false,
        "issues_error": null,
        "workflow_runs": [],
        "runs_truncated": false,
        "runs_error": null,
        "releases": [],
        "releases_truncated": false,
        "releases_error": null,
        "error": redact_text(&error),
        "warnings": [],
    })
}

fn context_to_document(forge: ForgeRepoRef, ctx: GitHubContext) -> Value {
    let checked = ctx.available || ctx.error.is_none();
    let payload = json!({
        "ok": ctx.available,
        "available": ctx.available,
        "checked": checked,
        "cli_present": ctx.cli_present,
        "forge": forge,
        "host": ctx.host,
        "owner": ctx.owner,
        "repo": ctx.repo,
        "html_url": ctx.html_url,
        "pull_requests": ctx.pull_requests,
        "prs_truncated": ctx.prs_truncated,
        "prs_error": ctx.prs_error,
        "issues": ctx.issues,
        "issues_truncated": ctx.issues_truncated,
        "issues_error": ctx.issues_error,
        "workflow_runs": ctx.workflow_runs,
        "runs_truncated": ctx.runs_truncated,
        "runs_error": ctx.runs_error,
        "releases": ctx.releases,
        "releases_truncated": ctx.releases_truncated,
        "releases_error": ctx.releases_error,
        "error": ctx.error,
        "warnings": ctx.warnings,
    });
    redact_json_strings(payload)
}

/// Shared read-only forge context document for `waylode_forge_context` and
/// `waylode://forge{+repo_path}`.
pub fn forge_context_document(repo_path: &str) -> Value {
    let remote = match crate::github::forge::discover_forge_remote(repo_path) {
        Ok(Some(remote)) => remote,
        Ok(None) => {
            return empty_forge_context(
                true,
                crate::github::gh_cli_present(),
                None,
                "No supported GitHub, GitLab, or Bitbucket remote configured for this repository."
                    .to_string(),
            );
        }
        Err(err) => {
            return empty_forge_context(false, false, None, err.into_message());
        }
    };

    let ctx = match remote.kind {
        ForgeKind::GitHub => crate::github::load_github_context(repo_path),
        ForgeKind::GitLab | ForgeKind::Bitbucket => {
            crate::github::forge::load_non_github_forge_context(&remote)
        }
    };
    context_to_document(remote, ctx)
}

/// Read-only pull/merge request detail (and optional bounded diff or diffstat)
/// for `waylode_forge_pr`.
pub fn forge_pr_document(
    repo_path: &str,
    pr_number: u64,
    include_diff: bool,
    max_diff_bytes: Option<usize>,
) -> Value {
    let cap = max_diff_bytes
        .unwrap_or(DEFAULT_PR_DIFF_BYTES)
        .clamp(1, MAX_PR_DIFF_BYTES);
    let remote = match crate::github::forge::discover_forge_remote(repo_path) {
        Ok(Some(remote)) => remote,
        Ok(None) => {
            return json!({
                "ok": false,
                "available": false,
                "checked": true,
                "forge": null,
                "pull_request": null,
                "diff": null,
                "diff_truncated": false,
                "diff_total_bytes": null,
                "diffstat": null,
                "error": "No supported GitHub, GitLab, or Bitbucket remote configured for this repository.",
                "diff_error": null,
            });
        }
        Err(err) => {
            return json!({
                "ok": false,
                "available": false,
                "checked": false,
                "forge": null,
                "pull_request": null,
                "diff": null,
                "diff_truncated": false,
                "diff_total_bytes": null,
                "diffstat": null,
                "error": redact_text(&err.into_message()),
                "diff_error": null,
            });
        }
    };

    match remote.kind {
        ForgeKind::GitHub => match crate::github::view_pull_request(repo_path, pr_number) {
            Ok(detail) => {
                let mut diff_text: Option<String> = None;
                let mut diff_truncated = false;
                let mut diff_total_bytes: Option<usize> = None;
                let mut diff_error: Option<String> = None;

                if include_diff {
                    match crate::github::fetch_pull_request_diff(repo_path, pr_number) {
                        Ok(pr_diff) => {
                            let redacted = redact_text(&pr_diff.patch);
                            let (bounded, cut) = bound_diff_text(&redacted, cap);
                            diff_truncated = pr_diff.truncated || cut;
                            diff_total_bytes = Some(pr_diff.total_bytes);
                            diff_text = Some(bounded);
                        }
                        Err(err) => {
                            diff_error = Some(redact_text(&err.into_message()));
                        }
                    }
                }

                redact_json_strings(json!({
                    "ok": true,
                    "available": true,
                    "checked": true,
                    "forge": remote,
                    "pull_request": detail,
                    "diff": diff_text,
                    "diff_truncated": diff_truncated,
                    "diff_total_bytes": diff_total_bytes,
                    "diffstat": null,
                    "error": null,
                    "diff_error": diff_error,
                }))
            }
            Err(err) => json!({
                "ok": false,
                "available": false,
                "checked": false,
                "forge": remote,
                "pull_request": null,
                "diff": null,
                "diff_truncated": false,
                "diff_total_bytes": null,
                "diffstat": null,
                "error": redact_text(&err.into_message()),
                "diff_error": null,
            }),
        },
        ForgeKind::GitLab => {
            let provider = GitLabProvider::new();
            match provider.list_pull_requests(&remote) {
                Ok(prs) => match prs.into_iter().find(|pr| pr.number == pr_number) {
                    Some(pr) => {
                        let diff_error = include_diff.then(|| {
                            "Inline unified diff is currently supported for GitHub pull requests; GitLab merge request metadata was returned.".to_string()
                        });
                        redact_json_strings(json!({
                            "ok": true,
                            "available": true,
                            "checked": true,
                            "forge": remote,
                            "pull_request": pr,
                            "diff": null,
                            "diff_truncated": false,
                            "diff_total_bytes": null,
                            "diffstat": null,
                            "error": null,
                            "diff_error": diff_error,
                        }))
                    }
                    None => json!({
                        "ok": false,
                        "available": true,
                        "checked": true,
                        "forge": remote,
                        "pull_request": null,
                        "diff": null,
                        "diff_truncated": false,
                        "diff_total_bytes": null,
                        "diffstat": null,
                        "error": format!("Open GitLab merge request !{pr_number} was not found in {}.", remote.full_path),
                        "diff_error": null,
                    }),
                },
                Err(err) => json!({
                    "ok": false,
                    "available": false,
                    "checked": false,
                    "forge": remote,
                    "pull_request": null,
                    "diff": null,
                    "diff_truncated": false,
                    "diff_total_bytes": null,
                    "diffstat": null,
                    "error": redact_text(&err.into_message()),
                    "diff_error": null,
                }),
            }
        }
        ForgeKind::Bitbucket => {
            let provider = BitbucketProvider::new();
            match provider.list_pull_requests(&remote) {
                Ok(prs) => match prs.into_iter().find(|pr| pr.number == pr_number) {
                    Some(pr) => {
                        let (diffstat, diff_error) = if include_diff {
                            match provider.fetch_pr_diffstat(&remote, pr_number) {
                                Ok(entries) => (Some(json!(entries)), None),
                                Err(err) => (None, Some(redact_text(&err.into_message()))),
                            }
                        } else {
                            (None, None)
                        };
                        redact_json_strings(json!({
                            "ok": true,
                            "available": true,
                            "checked": true,
                            "forge": remote,
                            "pull_request": pr,
                            "diff": null,
                            "diff_truncated": false,
                            "diff_total_bytes": null,
                            "diffstat": diffstat,
                            "error": null,
                            "diff_error": diff_error,
                        }))
                    }
                    None => json!({
                        "ok": false,
                        "available": true,
                        "checked": true,
                        "forge": remote,
                        "pull_request": null,
                        "diff": null,
                        "diff_truncated": false,
                        "diff_total_bytes": null,
                        "diffstat": null,
                        "error": format!("Open Bitbucket pull request #{pr_number} was not found in {}.", remote.full_path),
                        "diff_error": null,
                    }),
                },
                Err(err) => json!({
                    "ok": false,
                    "available": false,
                    "checked": false,
                    "forge": remote,
                    "pull_request": null,
                    "diff": null,
                    "diff_truncated": false,
                    "diff_total_bytes": null,
                    "diffstat": null,
                    "error": redact_text(&err.into_message()),
                    "diff_error": null,
                }),
            }
        }
    }
}

fn filter_runs(
    runs: Vec<WorkflowRunInfo>,
    branch: Option<&str>,
    status: Option<&str>,
    limit: usize,
) -> (Vec<WorkflowRunInfo>, bool) {
    let branch_needle = branch.map(str::trim).filter(|s| !s.is_empty());
    let status_needle = status
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut filtered: Vec<WorkflowRunInfo> = runs
        .into_iter()
        .filter(|run| {
            if let Some(b) = branch_needle {
                if !run.head_branch.eq_ignore_ascii_case(b) {
                    return false;
                }
            }
            if let Some(ref s) = status_needle {
                let outcome_str = serde_json::to_value(run.outcome)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let matches_status = run.status.eq_ignore_ascii_case(s)
                    || run.conclusion.eq_ignore_ascii_case(s)
                    || outcome_str == *s;
                if !matches_status {
                    return false;
                }
            }
            true
        })
        .collect();

    let cut = filtered.len() > limit;
    filtered.truncate(limit);
    (filtered, cut)
}

/// Read-only CI workflow / pipeline runs for `waylode_forge_ci_runs`.
pub fn forge_ci_runs_document(
    repo_path: &str,
    branch: Option<&str>,
    status: Option<&str>,
    limit: usize,
) -> Value {
    let limit = limit.clamp(1, MAX_INTEGRATION_ITEMS);
    let remote = match crate::github::forge::discover_forge_remote(repo_path) {
        Ok(Some(remote)) => remote,
        Ok(None) => {
            return json!({
                "ok": false,
                "available": false,
                "checked": true,
                "cli_present": crate::github::gh_cli_present(),
                "forge": null,
                "owner": "",
                "repo": "",
                "returned": 0,
                "truncated": false,
                "runs": [],
                "went_red": [],
                "error": "No supported GitHub, GitLab, or Bitbucket remote configured for this repository.",
            });
        }
        Err(err) => {
            return json!({
                "ok": false,
                "available": false,
                "checked": false,
                "cli_present": false,
                "forge": null,
                "owner": "",
                "repo": "",
                "returned": 0,
                "truncated": false,
                "runs": [],
                "went_red": [],
                "error": redact_text(&err.into_message()),
            });
        }
    };

    match remote.kind {
        ForgeKind::GitHub => {
            let report = crate::github::load_workflow_runs_report(repo_path);
            let (runs, cut) = filter_runs(report.runs, branch, status, limit);
            let truncated = report.truncated || cut;
            redact_json_strings(json!({
                "ok": report.available && report.checked,
                "available": report.available,
                "checked": report.checked,
                "cli_present": report.cli_present,
                "forge": remote,
                "owner": report.owner,
                "repo": report.repo,
                "returned": runs.len(),
                "truncated": truncated,
                "runs": runs,
                "went_red": report.went_red,
                "error": report.error,
            }))
        }
        ForgeKind::GitLab | ForgeKind::Bitbucket => {
            let fetched = match remote.kind {
                ForgeKind::GitLab => GitLabProvider::new().list_pipelines(&remote),
                ForgeKind::Bitbucket => BitbucketProvider::new().list_pipelines(&remote),
                ForgeKind::GitHub => unreachable!(),
            };
            match fetched {
                Ok(raw_runs) => {
                    let converted: Vec<WorkflowRunInfo> =
                        raw_runs.into_iter().map(WorkflowRunInfo::from).collect();
                    let (runs, truncated) = filter_runs(converted, branch, status, limit);
                    redact_json_strings(json!({
                        "ok": true,
                        "available": true,
                        "checked": true,
                        "cli_present": true,
                        "forge": remote,
                        "owner": remote.owner,
                        "repo": remote.name,
                        "returned": runs.len(),
                        "truncated": truncated,
                        "runs": runs,
                        "went_red": [],
                        "error": null,
                    }))
                }
                Err(err) => json!({
                    "ok": false,
                    "available": false,
                    "checked": false,
                    "cli_present": true,
                    "forge": remote,
                    "owner": remote.owner,
                    "repo": remote.name,
                    "returned": 0,
                    "truncated": false,
                    "runs": [],
                    "went_red": [],
                    "error": redact_text(&err.into_message()),
                }),
            }
        }
    }
}

fn imported_task_to_normalized(
    source_kind: TaskSourceKind,
    scope: &str,
    task: WorkbenchImportedTask,
) -> NormalizedExternalTask {
    let title_clean = sanitize_title(&task.title);
    let snippet_clean = sanitize_snippet(&task.description);
    let labels: Vec<String> = task
        .labels
        .into_iter()
        .map(|l| sanitize_title(&l))
        .filter(|l| !l.is_empty())
        .collect();
    let external_url = sanitize_external_task_url(&task.external_url);
    let external_key = sanitize_title(&task.external_key);
    let external_id = sanitize_title(&task.external_id);
    let dedup_key = compute_dedup_key(
        source_kind,
        scope,
        if !external_id.is_empty() {
            &external_id
        } else {
            &external_key
        },
    );
    NormalizedExternalTask {
        external_id: if !external_key.is_empty() {
            external_key.clone()
        } else {
            external_id.clone()
        },
        source_kind,
        dedup_key,
        title_clean,
        snippet_clean,
        state: task.status,
        labels,
        assignee: None,
        external_url,
        updated_at: task.updated_at,
        provenance: json!({
            "source_tracker": task.source_tracker,
            "external_key": external_key,
            "external_id": external_id,
            "priority": task.priority,
        }),
    }
}

fn apply_tracker_filter(
    tasks: Vec<NormalizedExternalTask>,
    filter: &TaskFilter,
    limit: usize,
) -> (Vec<NormalizedExternalTask>, bool) {
    let state_needle = filter
        .state
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let assignee_needle = filter
        .assignee
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let label_needles: Vec<String> = filter
        .labels
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();

    let mut filtered: Vec<NormalizedExternalTask> = tasks
        .into_iter()
        .filter(|task| {
            if let Some(ref st) = state_needle {
                if !task.state.eq_ignore_ascii_case(st) {
                    return false;
                }
            }
            if let Some(ref who) = assignee_needle {
                if !task
                    .assignee
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(who))
                {
                    return false;
                }
            }
            if !label_needles.is_empty() {
                let has_all = label_needles
                    .iter()
                    .all(|need| task.labels.iter().any(|l| l.eq_ignore_ascii_case(need)));
                if !has_all {
                    return false;
                }
            }
            true
        })
        .collect();
    let truncated = filtered.len() > limit;
    filtered.truncate(limit);
    (filtered, truncated)
}

fn tracker_error_doc(source: &str, err: TaskSourceError) -> Value {
    let setup_required = matches!(
        err,
        TaskSourceError::NeedsSetup(_) | TaskSourceError::Disabled(_)
    );
    json!({
        "ok": false,
        "available": false,
        "checked": false,
        "source": source,
        "setup_required": setup_required,
        "returned": 0,
        "truncated": false,
        "issues": [],
        "error": redact_text(&err.to_string()),
    })
}

fn tracker_success_doc(
    source: &str,
    account_id: Option<&str>,
    issues: Vec<NormalizedExternalTask>,
    truncated: bool,
) -> Value {
    redact_json_strings(json!({
        "ok": true,
        "available": true,
        "checked": true,
        "source": source,
        "account_id": account_id,
        "setup_required": false,
        "returned": issues.len(),
        "truncated": truncated,
        "issues": issues,
        "error": null,
    }))
}

/// Parameters for [`tracker_issues_document`].
pub struct TrackerIssuesQuery<'a> {
    pub repo_path: &'a str,
    pub source: &'a str,
    pub state: Option<&'a str>,
    pub labels: &'a [String],
    pub assignee: Option<&'a str>,
    pub limit: usize,
    pub team_key: Option<&'a str>,
    pub site_base_url: Option<&'a str>,
    pub jql: Option<&'a str>,
    pub email: Option<&'a str>,
}

/// Read-only external issue tracker query for `waylode_tracker_issues`.
pub fn tracker_issues_document(q: TrackerIssuesQuery<'_>) -> Value {
    let limit = q.limit.clamp(1, MAX_INTEGRATION_ITEMS);
    let filter = TaskFilter {
        state: q.state.map(str::to_owned),
        labels: q.labels.to_vec(),
        assignee: q.assignee.map(str::to_owned),
        limit: Some(limit),
        since_cursor: None,
    };
    let cfg_dir = config_dir();
    let cfg_ref = cfg_dir.as_deref();

    match q.source.trim().to_ascii_lowercase().as_str() {
        "github" => {
            let adapter = GitHubIssuesSource::default();
            match adapter.fetch_tasks(q.repo_path, &filter, cfg_ref) {
                Ok(report) => {
                    let truncated = report.tasks.len() >= limit;
                    tracker_success_doc("github", Some(&report.account_id), report.tasks, truncated)
                }
                Err(err) => tracker_error_doc("github", err),
            }
        }
        "linear" => {
            let explicit_team = q.team_key.map(str::trim).filter(|s| !s.is_empty());
            let adapter = LinearAdapter::default();
            if explicit_team.is_none()
                && matches!(adapter.availability(cfg_ref), SourceAvailability::Ready)
            {
                match adapter.fetch_tasks(q.repo_path, &filter, cfg_ref) {
                    Ok(report) => {
                        let truncated = report.tasks.len() >= limit;
                        return tracker_success_doc(
                            "linear",
                            Some(&report.account_id),
                            report.tasks,
                            truncated,
                        );
                    }
                    Err(err) => return tracker_error_doc("linear", err),
                }
            }
            match fetch_linear_issues(explicit_team, limit) {
                Ok(items) => {
                    let scope = explicit_team.unwrap_or("default");
                    let normalized: Vec<NormalizedExternalTask> = items
                        .into_iter()
                        .map(|t| imported_task_to_normalized(TaskSourceKind::Linear, scope, t))
                        .collect();
                    let (filtered, truncated) = apply_tracker_filter(normalized, &filter, limit);
                    tracker_success_doc("linear", explicit_team, filtered, truncated)
                }
                Err(err) => {
                    let msg = err.into_message();
                    let ts_err = if msg.contains("requires a token") {
                        TaskSourceError::NeedsSetup(msg)
                    } else {
                        TaskSourceError::Transport(msg)
                    };
                    tracker_error_doc("linear", ts_err)
                }
            }
        }
        "jira" => {
            let explicit_site = q.site_base_url.map(str::trim).filter(|s| !s.is_empty());
            let explicit_jql = q.jql.map(str::trim).filter(|s| !s.is_empty());
            if let (Some(site), Some(jql)) = (explicit_site, explicit_jql) {
                if let Err(err) = validate_safe_https_url(site) {
                    return tracker_error_doc("jira", err);
                }
                return match fetch_jira_issues(site, jql, q.email, limit) {
                    Ok(items) => {
                        let normalized: Vec<NormalizedExternalTask> = items
                            .into_iter()
                            .map(|t| imported_task_to_normalized(TaskSourceKind::Jira, site, t))
                            .collect();
                        let (filtered, truncated) =
                            apply_tracker_filter(normalized, &filter, limit);
                        tracker_success_doc("jira", Some(site), filtered, truncated)
                    }
                    Err(err) => {
                        let msg = err.into_message();
                        let ts_err = if msg.contains("requires a token") {
                            TaskSourceError::NeedsSetup(msg)
                        } else {
                            TaskSourceError::Transport(msg)
                        };
                        tracker_error_doc("jira", ts_err)
                    }
                };
            }
            let adapter = JiraAdapter::default();
            match adapter.fetch_tasks(q.repo_path, &filter, cfg_ref) {
                Ok(report) => {
                    let truncated = report.tasks.len() >= limit;
                    tracker_success_doc("jira", Some(&report.account_id), report.tasks, truncated)
                }
                Err(err) => tracker_error_doc("jira", err),
            }
        }
        "trello" => {
            let adapter = TrelloAdapter::default();
            match adapter.fetch_tasks(q.repo_path, &filter, cfg_ref) {
                Ok(report) => {
                    let truncated = report.tasks.len() >= limit;
                    tracker_success_doc("trello", Some(&report.account_id), report.tasks, truncated)
                }
                Err(err) => tracker_error_doc("trello", err),
            }
        }
        other => tracker_error_doc(
            other,
            TaskSourceError::InvalidFilter(format!(
                "unsupported tracker source {other:?}; expected one of: github, linear, jira, trello"
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_diff_text_cuts_on_line_boundary_and_reports_truncation() {
        let diff = "line1\nline2\nline3\nline4\n";
        let (full, cut_full) = bound_diff_text(diff, 100);
        assert_eq!(full, diff);
        assert!(!cut_full);

        let (partial, cut_partial) = bound_diff_text(diff, 14);
        assert_eq!(partial, "line1\nline2");
        assert!(cut_partial);
    }

    #[test]
    fn redact_json_strings_redacts_nested_secrets() {
        let token = concat!("ghp_", "Fx7Qa9Lm2Rt8Vw3Yz6Bc1Dn4Ej5Hk0Pq7Su");
        let payload = json!({
            "error": format!("failed with {token}"),
            "pull_requests": [{ "title": format!("Use {token}") }],
        });
        let clean = redact_json_strings(payload);
        assert!(!clean["error"].as_str().unwrap().contains(token));
        assert!(!clean["pull_requests"][0]["title"]
            .as_str()
            .unwrap()
            .contains(token));
    }

    #[test]
    fn forge_context_reports_structured_unavailable_when_repo_has_no_remote() {
        let dir = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        crate::test_support::trust_repo(dir.path());

        let doc = forge_context_document(dir.path().to_str().unwrap());
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["available"], false);
        assert_eq!(doc["checked"], true);
        assert!(doc["forge"].is_null());
        assert!(doc["error"]
            .as_str()
            .is_some_and(|e| e.contains("No supported GitHub, GitLab, or Bitbucket remote")));
    }

    #[test]
    fn tracker_issues_rejects_ssrf_jira_site_url() {
        let doc = tracker_issues_document(TrackerIssuesQuery {
            repo_path: "/tmp",
            source: "jira",
            state: None,
            labels: &[],
            assignee: None,
            limit: 10,
            team_key: None,
            site_base_url: Some("http://127.0.0.1:8080"),
            jql: Some("project = WAY"),
            email: None,
        });
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["available"], false);
        assert!(doc["error"]
            .as_str()
            .is_some_and(|e| e.contains("https://")));
    }
}
