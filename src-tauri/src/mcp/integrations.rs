//! Read-write external forge and tracker MCP tool handlers with outbox approval.
//!
//! Safety invariants:
//! - Read-only tools never mutate remote or local state and honor SSRF validation,
//!   512 KiB response caps, and 15-second timeouts via `github::forge` / `task_source`.
//! - Write/propose tools NEVER deliver a remote write directly to GitHub, GitLab,
//!   Bitbucket, Linear, or Jira. Every external mutation enqueues a `confirmed = false`,
//!   `state = "pending"` proposal in `work_external_outbox` (after `dc_redact` secret
//!   scanning and repository trust + command-gate checks) and posts a structured
//!   confirmation ask to the attention inbox (`agent_bus::post_thread_message`).

use crate::engine::agent_bus::{self, MessageOrigin};
use crate::github::forge::{
    self, bitbucket::BitbucketProvider, gitlab::GitLabProvider, trackers, ForgeKind, ForgeProvider,
    ForgeRepoRef,
};
use crate::github::{self, GitHubContext};
use crate::ipc_error::CommandError;
use crate::task_source::{self, TaskFilter, TaskSource};
use crate::workbench::external_outbox::{self, OutboxProposalRequest};
use crate::workbench::intake;
use dc_store::Store;
use serde_json::{json, Value};
use std::path::Path;

fn forge_kind_str(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitHub => "github",
        ForgeKind::GitLab => "gitlab",
        ForgeKind::Bitbucket => "bitbucket",
    }
}

/// Shared document builder for `waylode_forge_context` and `waylode://forge{+repo_path}`.
pub(crate) fn forge_context_document(repo_path: &str) -> Value {
    if let Err(err) = crate::repository_trust::require_git_safe(Path::new(repo_path)) {
        return json!({
            "ok": false,
            "repo_path": repo_path,
            "available": false,
            "forge": null,
            "error": err.into_message(),
            "pull_requests": [],
            "issues": [],
            "workflow_runs": [],
            "releases": [],
        });
    }
    let discovered = match forge::discover_forge_remote(repo_path) {
        Ok(Some(repo_ref)) => repo_ref,
        Ok(None) => {
            return json!({
                "ok": false,
                "repo_path": repo_path,
                "available": false,
                "forge": null,
                "error": "No supported forge remote (GitHub, GitLab, or Bitbucket) found in this repository.",
                "pull_requests": [],
                "issues": [],
                "workflow_runs": [],
                "releases": [],
            });
        }
        Err(err) => {
            return json!({
                "ok": false,
                "repo_path": repo_path,
                "available": false,
                "forge": null,
                "error": err.into_message(),
                "pull_requests": [],
                "issues": [],
                "workflow_runs": [],
                "releases": [],
            });
        }
    };

    let ctx: GitHubContext = match discovered.kind {
        ForgeKind::GitHub => github::load_github_context(repo_path),
        ForgeKind::GitLab | ForgeKind::Bitbucket => forge::load_non_github_forge_context(&discovered),
    };

    json!({
        "ok": ctx.available && ctx.error.is_none(),
        "repo_path": repo_path,
        "available": ctx.available,
        "cli_present": ctx.cli_present,
        "forge": {
            "kind": forge_kind_str(discovered.kind),
            "label": discovered.kind.label(),
            "pr_noun": discovered.kind.pr_noun(),
            "host": discovered.host,
            "owner": discovered.owner,
            "name": discovered.name,
            "full_path": discovered.full_path,
            "html_url": discovered.html_url(),
        },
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
        "warnings": ctx.warnings,
        "error": ctx.error,
    })
}

pub(crate) fn forge_pr_view(repo_path: &str, number: u64) -> Result<Value, String> {
    crate::repository_trust::require_git_safe(Path::new(repo_path))
        .map_err(CommandError::into_message)?;
    let discovered = forge::discover_forge_remote(repo_path)
        .map_err(CommandError::into_message)?
        .ok_or_else(|| "No supported forge remote configured for this repository.".to_string())?;
    match discovered.kind {
        ForgeKind::GitHub => {
            let detail = github::view_pull_request(repo_path, number)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": forge_kind_str(discovered.kind),
                "full_path": discovered.full_path,
                "pull_request": detail,
            }))
        }
        ForgeKind::GitLab => {
            let prs = GitLabProvider::new()
                .list_pull_requests(&discovered)
                .map_err(CommandError::into_message)?;
            let pr = prs
                .into_iter()
                .find(|p| p.number == number)
                .ok_or_else(|| format!("Merge request !{number} not found in {}", discovered.full_path))?;
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "gitlab",
                "full_path": discovered.full_path,
                "pull_request": pr,
            }))
        }
        ForgeKind::Bitbucket => {
            let prs = BitbucketProvider::new()
                .list_pull_requests(&discovered)
                .map_err(CommandError::into_message)?;
            let pr = prs
                .into_iter()
                .find(|p| p.number == number)
                .ok_or_else(|| format!("Pull request #{number} not found in {}", discovered.full_path))?;
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "bitbucket",
                "full_path": discovered.full_path,
                "pull_request": pr,
            }))
        }
    }
}

pub(crate) fn forge_pr_diff(
    repo_path: &str,
    number: u64,
    max_bytes: Option<usize>,
) -> Result<Value, String> {
    crate::repository_trust::require_git_safe(Path::new(repo_path))
        .map_err(CommandError::into_message)?;
    let discovered = forge::discover_forge_remote(repo_path)
        .map_err(CommandError::into_message)?
        .ok_or_else(|| "No supported forge remote configured for this repository.".to_string())?;
    let cap = max_bytes.unwrap_or(128 * 1024).clamp(1024, 512 * 1024);
    match discovered.kind {
        ForgeKind::GitHub => {
            let mut diff = github::fetch_pull_request_diff(repo_path, number)
                .map_err(CommandError::into_message)?;
            if diff.patch.len() > cap {
                let mut end = cap;
                while end > 0 && !diff.patch.is_char_boundary(end) {
                    end -= 1;
                }
                diff.patch.truncate(end);
                diff.truncated = true;
            }
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "github",
                "full_path": discovered.full_path,
                "number": number,
                "diff": diff,
            }))
        }
        ForgeKind::GitLab => {
            let changes = GitLabProvider::new()
                .fetch_mr_changes(&discovered, number)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "gitlab",
                "full_path": discovered.full_path,
                "number": number,
                "diff": changes,
            }))
        }
        ForgeKind::Bitbucket => {
            let diffstat = BitbucketProvider::new()
                .fetch_pr_diffstat(&discovered, number)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "bitbucket",
                "full_path": discovered.full_path,
                "number": number,
                "diff": { "diffstat": diffstat },
            }))
        }
    }
}

pub(crate) fn forge_ci_runs(repo_path: &str, limit: Option<usize>) -> Result<Value, String> {
    crate::repository_trust::require_git_safe(Path::new(repo_path))
        .map_err(CommandError::into_message)?;
    let discovered = forge::discover_forge_remote(repo_path)
        .map_err(CommandError::into_message)?
        .ok_or_else(|| "No supported forge remote configured for this repository.".to_string())?;
    let cap = limit.unwrap_or(20).clamp(1, 50);
    match discovered.kind {
        ForgeKind::GitHub => {
            let mut report = github::load_workflow_runs_report(repo_path);
            let truncated = report.runs.len() > cap || report.truncated;
            report.runs.truncate(cap);
            Ok(json!({
                "ok": report.available && report.checked && report.error.is_none(),
                "repo_path": repo_path,
                "forge": "github",
                "full_path": discovered.full_path,
                "available": report.available,
                "checked": report.checked,
                "runs": report.runs,
                "truncated": truncated,
                "error": report.error,
            }))
        }
        ForgeKind::GitLab => {
            let mut runs = GitLabProvider::new()
                .list_pipelines(&discovered)
                .map_err(CommandError::into_message)?;
            let truncated = runs.len() > cap;
            runs.truncate(cap);
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "gitlab",
                "full_path": discovered.full_path,
                "available": true,
                "checked": true,
                "runs": runs,
                "truncated": truncated,
                "error": null,
            }))
        }
        ForgeKind::Bitbucket => {
            let mut runs = BitbucketProvider::new()
                .list_pipelines(&discovered)
                .map_err(CommandError::into_message)?;
            let truncated = runs.len() > cap;
            runs.truncate(cap);
            Ok(json!({
                "ok": true,
                "repo_path": repo_path,
                "forge": "bitbucket",
                "full_path": discovered.full_path,
                "available": true,
                "checked": true,
                "runs": runs,
                "truncated": truncated,
                "error": null,
            }))
        }
    }
}

pub(crate) fn forge_alerts(repo_path: &str, kind: &str) -> Result<Value, String> {
    crate::repository_trust::require_git_safe(Path::new(repo_path))
        .map_err(CommandError::into_message)?;
    let discovered = forge::discover_forge_remote(repo_path)
        .map_err(CommandError::into_message)?
        .ok_or_else(|| "No supported forge remote configured for this repository.".to_string())?;
    if discovered.kind != ForgeKind::GitHub {
        return Ok(json!({
            "ok": false,
            "repo_path": repo_path,
            "forge": forge_kind_str(discovered.kind),
            "full_path": discovered.full_path,
            "dependabot": null,
            "code_scanning": null,
            "error": format!("Security alerts are currently supported for GitHub repositories (found {}).", discovered.kind.label()),
        }));
    }
    let include_dependabot = matches!(kind, "all" | "dependabot");
    let include_code_scanning = matches!(kind, "all" | "code_scanning");
    let dependabot = if include_dependabot {
        Some(github::load_dependabot_alerts(repo_path))
    } else {
        None
    };
    let code_scanning = if include_code_scanning {
        Some(github::load_code_scanning_alerts(repo_path))
    } else {
        None
    };
    let ok = dependabot
        .as_ref()
        .is_none_or(|d| d.available && d.error.is_none())
        && code_scanning
            .as_ref()
            .is_none_or(|c| c.available && c.error.is_none());
    Ok(json!({
        "ok": ok,
        "repo_path": repo_path,
        "forge": "github",
        "full_path": discovered.full_path,
        "dependabot": dependabot,
        "code_scanning": code_scanning,
        "error": null,
    }))
}

#[derive(Debug)]
pub(crate) struct TrackerQueryParams<'a> {
    pub repo_path: &'a str,
    pub tracker: &'a str,
    pub team_key: Option<&'a str>,
    pub site_base_url: Option<&'a str>,
    pub jql: Option<&'a str>,
    pub email: Option<&'a str>,
    pub state: Option<&'a str>,
    pub labels: &'a [String],
    pub assignee: Option<&'a str>,
    pub limit: usize,
}

pub(crate) fn tracker_issues(params: &TrackerQueryParams<'_>) -> Result<Value, String> {
    crate::repository_trust::require_git_safe(Path::new(params.repo_path))
        .map_err(CommandError::into_message)?;
    let tracker = params.tracker.trim().to_ascii_lowercase();
    let limit = params.limit.clamp(1, 50);
    let config_dir = crate::browser::profile_dir();

    match tracker.as_str() {
        "linear" => {
            let items = trackers::fetch_linear_issues(params.team_key, limit)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "repo_path": params.repo_path,
                "tracker": "linear",
                "returned": items.len(),
                "issues": items,
            }))
        }
        "jira" => {
            if let (Some(base), Some(jql)) = (
                params.site_base_url.map(str::trim).filter(|s| !s.is_empty()),
                params.jql.map(str::trim).filter(|s| !s.is_empty()),
            ) {
                let items = trackers::fetch_jira_issues(base, jql, params.email, limit)
                    .map_err(CommandError::into_message)?;
                return Ok(json!({
                    "ok": true,
                    "repo_path": params.repo_path,
                    "tracker": "jira",
                    "returned": items.len(),
                    "issues": items,
                }));
            }
            let adapter = task_source::jira::JiraAdapter::new(None, None);
            let filter = TaskFilter {
                state: params.state.map(ToOwned::to_owned),
                labels: params.labels.to_vec(),
                assignee: params.assignee.map(ToOwned::to_owned),
                limit: Some(limit),
                since_cursor: None,
            };
            let report = adapter
                .fetch_tasks(params.repo_path, &filter, config_dir.as_deref())
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "repo_path": params.repo_path,
                "tracker": "jira",
                "returned": report.tasks.len(),
                "issues": report.tasks,
            }))
        }
        "github" => {
            let transport = task_source::github::GhCliIssueTransport;
            let adapter = task_source::github::GitHubIssuesSource::with_transport(&transport);
            let filter = TaskFilter {
                state: params.state.map(ToOwned::to_owned),
                labels: params.labels.to_vec(),
                assignee: params.assignee.map(ToOwned::to_owned),
                limit: Some(limit),
                since_cursor: None,
            };
            let report = adapter
                .fetch_tasks(params.repo_path, &filter, config_dir.as_deref())
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "repo_path": params.repo_path,
                "tracker": "github",
                "returned": report.tasks.len(),
                "issues": report.tasks,
            }))
        }
        "trello" => {
            let adapter = task_source::trello::TrelloAdapter::new(None, None);
            let filter = TaskFilter {
                state: params.state.map(ToOwned::to_owned),
                labels: params.labels.to_vec(),
                assignee: params.assignee.map(ToOwned::to_owned),
                limit: Some(limit),
                since_cursor: None,
            };
            let report = adapter
                .fetch_tasks(params.repo_path, &filter, config_dir.as_deref())
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "repo_path": params.repo_path,
                "tracker": "trello",
                "returned": report.tasks.len(),
                "issues": report.tasks,
            }))
        }
        other => Err(format!(
            "Unsupported tracker {other:?}; expected one of: github, linear, jira, trello"
        )),
    }
}

fn post_outbox_confirmation_ask(
    repo_path: &str,
    from_agent: &str,
    thread_key: &str,
    title: &str,
    summary: Value,
) -> Result<Value, String> {
    let ask_body = json!({
        "title": title,
        "requires_confirmation": true,
        "outbox_proposal": summary,
    })
    .to_string();
    let msg = agent_bus::post_thread_message(
        repo_path,
        MessageOrigin::Agent,
        from_agent,
        None,
        Some(thread_key),
        "ask",
        &ask_body,
        None,
    )
    .map_err(CommandError::into_message)?;
    Ok(json!(msg))
}

fn require_write_policy(repo_path: &str) -> Result<(), String> {
    crate::repository_trust::require(Path::new(repo_path)).map_err(CommandError::into_message)?;
    crate::harness::guard_command(repo_path, &["git", "remote", "-v"])?;
    Ok(())
}

fn resolve_forge_or_fallback(repo_path: &str, provider_override: Option<&str>) -> Result<(String, String, Option<ForgeRepoRef>), String> {
    if let Ok(Some(repo_ref)) = forge::discover_forge_remote(repo_path) {
        let kind = forge_kind_str(repo_ref.kind).to_string();
        let slug = repo_ref.slug();
        return Ok((kind, slug, Some(repo_ref)));
    }
    if let Some(p) = provider_override.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = p.to_ascii_lowercase();
        if matches!(lower.as_str(), "github" | "gitlab" | "bitbucket") {
            return Ok((lower, String::new(), None));
        }
    }
    Err("No supported forge remote (GitHub, GitLab, or Bitbucket) found in this repository.".into())
}

#[derive(Debug)]
pub(crate) struct ProposeCommentParams<'a> {
    pub repo_path: &'a str,
    pub number: u64,
    pub body: &'a str,
    pub target_kind: &'a str,
    pub provider: Option<&'a str>,
    pub from_agent: &'a str,
    pub thread_key: Option<&'a str>,
}

/// Enqueues an unconfirmed PR/MR/issue comment into `work_external_outbox` and
/// posts a structured confirmation ask to the attention inbox.
pub(crate) fn forge_propose_comment(
    store: &Store,
    params: &ProposeCommentParams<'_>,
) -> Result<Value, String> {
    require_write_policy(params.repo_path)?;
    let trimmed = params.body.trim();
    if trimmed.is_empty() {
        return Err("Comment body cannot be empty.".into());
    }
    let (provider, repo_slug, repo_ref) =
        resolve_forge_or_fallback(params.repo_path, params.provider)?;
    let target_ref = format!("{}:{}", params.target_kind, params.number);
    let payload = json!({
        "number": params.number,
        "target_kind": params.target_kind,
        "body": trimmed,
        "repo": repo_ref,
    });

    let entry = external_outbox::propose(
        store.connection(),
        &OutboxProposalRequest {
            sync_id: None,
            task_id: None,
            provider: provider.clone(),
            op: "post_comment".into(),
            repo_path: params.repo_path.to_string(),
            repo_slug: repo_slug.clone(),
            target_ref: target_ref.clone(),
            payload,
            idempotency_key: None,
            inbox_thread_key: params.thread_key.map(ToOwned::to_owned),
        },
    )
    .map_err(|e| format!("{}: {}", e.code, e.message))?;

    let outbox_id = entry["id"].as_str().unwrap_or_default();
    let thread_key = entry["inbox_thread_key"]
        .as_str()
        .unwrap_or("outbox:comment");
    let ask_title = format!(
        "Approve {provider} comment on {} #{}",
        params.target_kind, params.number
    );
    let inbox_msg = post_outbox_confirmation_ask(
        params.repo_path,
        params.from_agent,
        thread_key,
        &ask_title,
        json!({
            "outbox_id": outbox_id,
            "provider": provider,
            "op": "post_comment",
            "target_ref": target_ref,
            "idempotency_key": entry["idempotency_key"],
            "payload_digest": entry["payload_digest"],
            "confirmed": false,
            "preview": trimmed.chars().take(400).collect::<String>(),
        }),
    )?;

    Ok(json!({
        "ok": true,
        "repo_path": params.repo_path,
        "outbox_id": outbox_id,
        "provider": provider,
        "op": "post_comment",
        "state": entry["state"],
        "confirmed": entry["confirmed"],
        "idempotency_key": entry["idempotency_key"],
        "payload_digest": entry["payload_digest"],
        "replayed": entry.get("replayed").and_then(Value::as_bool).unwrap_or(false),
        "inbox_thread_key": thread_key,
        "inbox_message_id": inbox_msg["msg_id"]
            .as_str()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("seq:{}", inbox_msg["seq"])),
        "delivered_remotely": false,
    }))
}

#[derive(Debug)]
pub(crate) struct ProposeWorkflowActionParams<'a> {
    pub repo_path: &'a str,
    pub action: &'a str,
    pub run_id: Option<u64>,
    pub workflow: Option<&'a str>,
    pub git_ref: Option<&'a str>,
    pub pipeline_uuid: Option<&'a str>,
    pub reason: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub from_agent: &'a str,
    pub thread_key: Option<&'a str>,
}

/// Enqueues an unconfirmed CI workflow/pipeline action (`rerun` | `cancel` | `trigger`)
/// into `work_external_outbox` and posts a confirmation ask to the attention inbox.
pub(crate) fn forge_propose_workflow_action(
    store: &Store,
    params: &ProposeWorkflowActionParams<'_>,
) -> Result<Value, String> {
    require_write_policy(params.repo_path)?;
    match params.action {
        "rerun" | "cancel" => {
            if params.run_id.is_none()
                && params
                    .pipeline_uuid
                    .map(str::trim)
                    .is_none_or(str::is_empty)
            {
                return Err(format!(
                    "Workflow action '{}' requires run_id (or pipeline_uuid for Bitbucket).",
                    params.action
                ));
            }
        }
        "trigger" => {
            if params.git_ref.map(str::trim).is_none_or(str::is_empty) {
                return Err("Workflow action 'trigger' requires git_ref.".into());
            }
        }
        other => {
            return Err(format!(
                "Unsupported workflow action {other:?}; allowed: rerun, cancel, trigger"
            ));
        }
    }

    let (provider, repo_slug, repo_ref) =
        resolve_forge_or_fallback(params.repo_path, params.provider)?;
    let target_ref = if let Some(id) = params.run_id {
        format!("run:{id}:{}", params.action)
    } else if let Some(wf) = params.workflow {
        format!("workflow:{wf}:{}", params.git_ref.unwrap_or("head"))
    } else {
        format!("pipeline:{}", params.action)
    };
    let payload = json!({
        "action": params.action,
        "run_id": params.run_id,
        "workflow": params.workflow,
        "git_ref": params.git_ref,
        "pipeline_uuid": params.pipeline_uuid,
        "reason": params.reason,
        "repo": repo_ref,
    });

    let entry = external_outbox::propose(
        store.connection(),
        &OutboxProposalRequest {
            sync_id: None,
            task_id: None,
            provider: provider.clone(),
            op: "workflow_action".into(),
            repo_path: params.repo_path.to_string(),
            repo_slug: repo_slug.clone(),
            target_ref: target_ref.clone(),
            payload,
            idempotency_key: None,
            inbox_thread_key: params.thread_key.map(ToOwned::to_owned),
        },
    )
    .map_err(|e| format!("{}: {}", e.code, e.message))?;

    let outbox_id = entry["id"].as_str().unwrap_or_default();
    let thread_key = entry["inbox_thread_key"]
        .as_str()
        .unwrap_or("outbox:workflow");
    let ask_title = format!("Approve {provider} workflow action: {}", params.action);
    let inbox_msg = post_outbox_confirmation_ask(
        params.repo_path,
        params.from_agent,
        thread_key,
        &ask_title,
        json!({
            "outbox_id": outbox_id,
            "provider": provider,
            "op": "workflow_action",
            "action": params.action,
            "target_ref": target_ref,
            "idempotency_key": entry["idempotency_key"],
            "payload_digest": entry["payload_digest"],
            "confirmed": false,
            "reason": params.reason,
        }),
    )?;

    Ok(json!({
        "ok": true,
        "repo_path": params.repo_path,
        "outbox_id": outbox_id,
        "provider": provider,
        "op": "workflow_action",
        "action": params.action,
        "state": entry["state"],
        "confirmed": entry["confirmed"],
        "idempotency_key": entry["idempotency_key"],
        "payload_digest": entry["payload_digest"],
        "replayed": entry.get("replayed").and_then(Value::as_bool).unwrap_or(false),
        "inbox_thread_key": thread_key,
        "inbox_message_id": inbox_msg["msg_id"]
            .as_str()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("seq:{}", inbox_msg["seq"])),
        "delivered_remotely": false,
    }))
}

/// Imports external tracker issues onto the local Waylode task board with full
/// structured provenance (`work_external_sync`) and schema-17 `outbox_seed`.
pub(crate) fn tracker_import(
    store: &Store,
    params: &TrackerQueryParams<'_>,
) -> Result<Value, String> {
    require_write_policy(params.repo_path)?;
    let tracker = params.tracker.trim().to_ascii_lowercase();
    let limit = params.limit.clamp(1, 50);

    let imported_tasks: Vec<trackers::WorkbenchImportedTask> = match tracker.as_str() {
        "linear" => trackers::fetch_linear_issues(params.team_key, limit)
            .map_err(CommandError::into_message)?,
        "jira" => {
            let base = params
                .site_base_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Jira import requires site_base_url.".to_string())?;
            let jql = params
                .jql
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Jira import requires jql.".to_string())?;
            trackers::fetch_jira_issues(base, jql, params.email, limit)
                .map_err(CommandError::into_message)?
        }
        other => {
            return Err(format!(
                "waylode_tracker_import currently supports 'linear' and 'jira' (got {other:?})."
            ));
        }
    };

    let mut report = intake::import_external_tasks(store, params.repo_path, &imported_tasks)
        .map_err(|e| format!("{}: {}", e.code, e.message))?;
    if let Some(obj) = report.as_object_mut() {
        obj.insert("tracker".into(), json!(tracker));
        obj.insert("delivered_remotely".into(), json!(false));
    }
    Ok(report)
}

#[derive(Debug)]
pub(crate) struct ProposeTrackerUpdateParams<'a> {
    pub repo_path: &'a str,
    pub task_id: &'a str,
    pub state: Option<&'a str>,
    pub title: Option<&'a str>,
    pub body: Option<&'a str>,
    pub labels: Option<&'a [String]>,
    pub site_base_url: Option<&'a str>,
    pub email: Option<&'a str>,
    pub from_agent: &'a str,
    pub thread_key: Option<&'a str>,
}

/// Enqueues an unconfirmed remote issue update for an imported/linked task into
/// `work_external_outbox` and posts a confirmation ask to the attention inbox.
pub(crate) fn tracker_propose_update(
    store: &Store,
    params: &ProposeTrackerUpdateParams<'_>,
) -> Result<Value, String> {
    require_write_policy(params.repo_path)?;
    let task_doc =
        intake::get_task(store, params.repo_path, params.task_id).map_err(|e| e.message)?;
    let resolved_item_id = task_doc["item_id"]
        .as_str()
        .unwrap_or(params.task_id)
        .to_string();
    let external = task_doc
        .get("external")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            format!(
                "Task {resolved_item_id:?} has no linked external tracker provenance. Import or link it first."
            )
        })?;

    let provider = external["provider"]
        .as_str()
        .or_else(|| external["source_tracker"].as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(provider.as_str(), "github" | "linear" | "jira") {
        return Err(format!(
            "Outbound tracker updates are supported for github, linear, and jira (found {provider:?})."
        ));
    }
    let external_id = external["external_id"].as_str().unwrap_or_default();
    let external_key = external["external_key"].as_str().unwrap_or_default();
    let repo_slug = external["repo_slug"].as_str().unwrap_or_default();
    let sync_id = external["id"].as_str().map(ToOwned::to_owned);

    let mut payload_map = serde_json::Map::new();
    payload_map.insert("external_id".into(), json!(external_id));
    payload_map.insert("external_key".into(), json!(external_key));
    if let Some(s) = params.state {
        payload_map.insert("state".into(), json!(s));
    }
    if let Some(t) = params.title {
        payload_map.insert("title".into(), json!(t));
    }
    if let Some(b) = params.body {
        payload_map.insert("body".into(), json!(b));
    }
    if let Some(lbls) = params.labels {
        payload_map.insert("labels".into(), json!(lbls));
    }
    if let Some(base) = params.site_base_url {
        payload_map.insert("site_base_url".into(), json!(base));
    }
    if let Some(email) = params.email {
        payload_map.insert("email".into(), json!(email));
    }
    if provider == "github" {
        if let Ok(num) = external_id.parse::<u64>() {
            payload_map.insert("issue_number".into(), json!(num));
        }
    }

    let target_ref = if !external_key.is_empty() {
        external_key.to_string()
    } else {
        external_id.to_string()
    };

    let entry = external_outbox::propose(
        store.connection(),
        &OutboxProposalRequest {
            sync_id,
            task_id: Some(resolved_item_id.clone()),
            provider: provider.clone(),
            op: "update_issue".into(),
            repo_path: params.repo_path.to_string(),
            repo_slug: repo_slug.to_string(),
            target_ref: target_ref.clone(),
            payload: Value::Object(payload_map),
            idempotency_key: None,
            inbox_thread_key: params.thread_key.map(ToOwned::to_owned),
        },
    )
    .map_err(|e| format!("{}: {}", e.code, e.message))?;

    let outbox_id = entry["id"].as_str().unwrap_or_default();
    let thread_key = entry["inbox_thread_key"]
        .as_str()
        .unwrap_or("outbox:tracker");
    let ask_title = format!("Approve {provider} issue update for {target_ref}");
    let inbox_msg = post_outbox_confirmation_ask(
        params.repo_path,
        params.from_agent,
        thread_key,
        &ask_title,
        json!({
            "outbox_id": outbox_id,
            "task_id": resolved_item_id,
            "provider": provider,
            "op": "update_issue",
            "target_ref": target_ref,
            "idempotency_key": entry["idempotency_key"],
            "payload_digest": entry["payload_digest"],
            "confirmed": false,
            "changes": {
                "state": params.state,
                "title": params.title,
                "has_body": params.body.is_some(),
                "labels": params.labels,
            },
        }),
    )?;

    Ok(json!({
        "ok": true,
        "repo_path": params.repo_path,
        "task_id": resolved_item_id,
        "outbox_id": outbox_id,
        "provider": provider,
        "op": "update_issue",
        "target_ref": target_ref,
        "state": entry["state"],
        "confirmed": entry["confirmed"],
        "idempotency_key": entry["idempotency_key"],
        "payload_digest": entry["payload_digest"],
        "replayed": entry.get("replayed").and_then(Value::as_bool).unwrap_or(false),
        "inbox_thread_key": thread_key,
        "inbox_message_id": inbox_msg["msg_id"]
            .as_str()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("seq:{}", inbox_msg["seq"])),
        "delivered_remotely": false,
    }))
}
