//! Tauri IPC commands and core host orchestration for external `TaskSource`
//! configuration, incremental sync with revision-aware `work_items` upserts,
//! and explicitly confirmed outbound status synchronization.

use super::{
    github::{GitHubIssuesSource, GitHubSourceConfig},
    jira::{JiraAdapter, JiraSourceConfig},
    linear::{LinearAdapter, LinearSourceConfig},
    load_external_sources_config,
    outbox_worker::OutboxWorkerHandle,
    save_external_sources_config,
    trello::{TrelloAdapter, TrelloSourceConfig, TRELLO_KEYCHAIN_SERVICE},
    unix_now_secs, NormalizedExternalTask, SourceAvailability, SourceCursor, SourceSyncReport,
    TaskFilter, TaskSource, TaskSourceError, TaskSourceKind,
};
use crate::github::forge::{
    keychain, lookup_forge_token,
    trackers::{JIRA_KEYCHAIN_SERVICE, LINEAR_KEYCHAIN_SERVICE},
};
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::workbench::WorkbenchState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
#[cfg(feature = "gui")]
use tauri::{Emitter, State};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSourceStatus {
    pub kind: TaskSourceKind,
    pub label: String,
    /// `"ready"` | `"needs_setup"` | `"disabled"`
    pub availability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub enabled: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_at: Option<i64>,
    pub has_token: bool,
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cursor: Option<String>,
    pub pending_outbox_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSourceListResponse {
    pub sources: Vec<TaskSourceStatus>,
    pub total_pending_outbox: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveTaskSourceConfigInput {
    pub kind: TaskSourceKind,
    pub enabled: bool,
    pub consent_accepted: bool,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub project_key: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub team_key: Option<String>,
    #[serde(default)]
    pub board_id: Option<String>,
    #[serde(default)]
    pub list_filter: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub clear_token: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTaskSourceInput {
    pub kind: TaskSourceKind,
    pub repo_path: String,
    pub repository_id: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub full_resync: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTaskSourceResponse {
    pub source_kind: TaskSourceKind,
    pub account_id: String,
    pub fetched: usize,
    pub created: usize,
    pub updated: usize,
    pub failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<SourceCursor>,
    pub synced_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueStatusSyncInput {
    pub task_id: String,
    pub source_kind: TaskSourceKind,
    pub external_id: String,
    #[serde(default)]
    pub repo_slug: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    pub target_state: String,
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueStatusSyncResponse {
    pub outbox_id: String,
    pub state: String,
    pub source_kind: TaskSourceKind,
    pub external_id: String,
}

fn availability_parts(avail: SourceAvailability) -> (String, Option<String>) {
    match avail {
        SourceAvailability::Ready => ("ready".into(), None),
        SourceAvailability::NeedsSetup { reason } => ("needs_setup".into(), Some(reason)),
        SourceAvailability::Disabled { reason } => ("disabled".into(), Some(reason)),
    }
}

fn cursor_key(kind: TaskSourceKind, account_id: &str) -> String {
    format!("{}:{}", kind.as_str(), account_id.trim())
}

fn keychain_service_for_kind(kind: TaskSourceKind) -> Option<(&'static str, &'static str)> {
    match kind {
        TaskSourceKind::Jira => Some((JIRA_KEYCHAIN_SERVICE, "WAYLODE_JIRA_TOKEN")),
        TaskSourceKind::Linear => Some((LINEAR_KEYCHAIN_SERVICE, "WAYLODE_LINEAR_TOKEN")),
        TaskSourceKind::Trello => Some((TRELLO_KEYCHAIN_SERVICE, "WAYLODE_TRELLO_TOKEN")),
        _ => None,
    }
}

fn has_token_for_kind(kind: TaskSourceKind) -> bool {
    let Some((service, env_var)) = keychain_service_for_kind(kind) else {
        return true;
    };
    lookup_forge_token(service, "default", &[env_var]).is_some()
}

/// Deterministic workbench item ID derived from a task's SHA-256 `dedup_key`.
pub(crate) fn deterministic_task_id(dedup_key: &str) -> String {
    let prefix: String = dedup_key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(24)
        .collect();
    format!("ext-{prefix}")
}

fn deterministic_sync_id(dedup_key: &str) -> String {
    let prefix: String = dedup_key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(24)
        .collect();
    format!("sync-{prefix}")
}

fn map_external_state_to_workbench(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "closed" | "done" | "completed" | "resolved" | "canceled" | "cancelled"
    ) {
        "done"
    } else if matches!(
        lower.as_str(),
        "in_progress" | "in progress" | "started" | "doing"
    ) {
        "in_progress"
    } else {
        "ready"
    }
}

fn remote_state_from_workbench(status: &str) -> &'static str {
    if status.trim().eq_ignore_ascii_case("done") || status.trim().eq_ignore_ascii_case("closed") {
        "closed"
    } else {
        "open"
    }
}

fn pending_outbox_counts(state: &WorkbenchState) -> (std::collections::BTreeMap<String, usize>, usize) {
    let mut per_source = std::collections::BTreeMap::new();
    let mut total = 0usize;
    if let Ok(resp) = state.query_store(
        "outbox.list",
        &json!({ "state": "pending", "limit": 200 }),
    ) {
        if let Some(items) = resp["items"].as_array() {
            for item in items {
                let kind = item["source_kind"].as_str().unwrap_or("github").to_string();
                *per_source.entry(kind).or_insert(0) += 1;
                total += 1;
            }
        }
    }
    (per_source, total)
}

pub fn list_task_sources_inner(
    state: &WorkbenchState,
    config_dir: Option<&Path>,
) -> Result<TaskSourceListResponse, TaskSourceError> {
    let cfg = load_external_sources_config(config_dir)?.unwrap_or_default();
    let (per_source_outbox, total_pending_outbox) = pending_outbox_counts(state);

    // 1. GitHub Issues
    let gh_source = GitHubIssuesSource::default();
    let (gh_avail, gh_reason) = availability_parts(gh_source.availability(config_dir));
    let gh_cfg = cfg.github.clone();
    let gh_account = gh_cfg
        .as_ref()
        .map(|g| g.account_id.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "github-cli".into());
    let gh_cursor = cfg
        .cursors
        .get(&cursor_key(TaskSourceKind::Github, &gh_account))
        .or_else(|| {
            cfg.cursors
                .values()
                .find(|c| c.source_kind == "github")
        });
    let gh_status = TaskSourceStatus {
        kind: TaskSourceKind::Github,
        label: "GitHub Issues".into(),
        availability: gh_avail,
        reason: gh_reason,
        enabled: gh_cfg.as_ref().map_or(true, |g| g.enabled),
        configured: gh_cfg.as_ref().map_or(true, |g| g.configured),
        consent_at: gh_cfg.as_ref().and_then(|g| g.consent_at),
        has_token: true,
        account_id: gh_account,
        base_url: None,
        project_key: None,
        email: None,
        team_key: None,
        board_id: None,
        list_filter: None,
        last_sync_at: gh_cursor.map(|c| c.updated_at),
        last_cursor: gh_cursor.map(|c| c.cursor.clone()),
        pending_outbox_count: *per_source_outbox.get("github").unwrap_or(&0),
    };

    // 2. Jira
    let jira_adapter = JiraAdapter::default();
    let (jira_avail, jira_reason) = availability_parts(jira_adapter.availability(config_dir));
    let jira_cfg = cfg.jira.clone();
    let jira_account = jira_cfg
        .as_ref()
        .map(|j| j.account_id.clone())
        .unwrap_or_else(|| "jira-default".into());
    let jira_cursor = cfg.cursors.get(&cursor_key(TaskSourceKind::Jira, &jira_account));
    let jira_status = TaskSourceStatus {
        kind: TaskSourceKind::Jira,
        label: "Jira".into(),
        availability: jira_avail,
        reason: jira_reason,
        enabled: jira_cfg.as_ref().is_some_and(|j| j.enabled),
        configured: jira_cfg.as_ref().is_some_and(|j| j.configured),
        consent_at: jira_cfg.as_ref().and_then(|j| j.consent_at),
        has_token: has_token_for_kind(TaskSourceKind::Jira),
        account_id: jira_account,
        base_url: jira_cfg.as_ref().map(|j| j.base_url.clone()),
        project_key: jira_cfg.as_ref().map(|j| j.project_key.clone()),
        email: jira_cfg.as_ref().and_then(|j| j.email.clone()),
        team_key: None,
        board_id: None,
        list_filter: None,
        last_sync_at: jira_cursor.map(|c| c.updated_at),
        last_cursor: jira_cursor.map(|c| c.cursor.clone()),
        pending_outbox_count: *per_source_outbox.get("jira").unwrap_or(&0),
    };

    // 3. Linear
    let linear_adapter = LinearAdapter::default();
    let (linear_avail, linear_reason) = availability_parts(linear_adapter.availability(config_dir));
    let linear_cfg = cfg.linear.clone();
    let linear_account = linear_cfg
        .as_ref()
        .map(|l| l.account_id.clone())
        .unwrap_or_else(|| "linear-default".into());
    let linear_cursor = cfg
        .cursors
        .get(&cursor_key(TaskSourceKind::Linear, &linear_account));
    let linear_status = TaskSourceStatus {
        kind: TaskSourceKind::Linear,
        label: "Linear".into(),
        availability: linear_avail,
        reason: linear_reason,
        enabled: linear_cfg.as_ref().is_some_and(|l| l.enabled),
        configured: linear_cfg.as_ref().is_some_and(|l| l.configured),
        consent_at: linear_cfg.as_ref().and_then(|l| l.consent_at),
        has_token: has_token_for_kind(TaskSourceKind::Linear),
        account_id: linear_account,
        base_url: None,
        project_key: None,
        email: None,
        team_key: linear_cfg.as_ref().and_then(|l| l.team_key.clone()),
        board_id: None,
        list_filter: None,
        last_sync_at: linear_cursor.map(|c| c.updated_at),
        last_cursor: linear_cursor.map(|c| c.cursor.clone()),
        pending_outbox_count: *per_source_outbox.get("linear").unwrap_or(&0),
    };

    // 4. Trello
    let trello_adapter = TrelloAdapter::default();
    let (trello_avail, trello_reason) = availability_parts(trello_adapter.availability(config_dir));
    let trello_cfg = cfg.trello.clone();
    let trello_account = trello_cfg
        .as_ref()
        .map(|t| t.account_id.clone())
        .unwrap_or_else(|| "trello-default".into());
    let trello_cursor = cfg
        .cursors
        .get(&cursor_key(TaskSourceKind::Trello, &trello_account));
    let trello_status = TaskSourceStatus {
        kind: TaskSourceKind::Trello,
        label: "Trello".into(),
        availability: trello_avail,
        reason: trello_reason,
        enabled: trello_cfg.as_ref().is_some_and(|t| t.enabled),
        configured: trello_cfg.as_ref().is_some_and(|t| t.configured),
        consent_at: trello_cfg.as_ref().and_then(|t| t.consent_at),
        has_token: has_token_for_kind(TaskSourceKind::Trello),
        account_id: trello_account,
        base_url: trello_cfg.as_ref().and_then(|t| t.api_base_url.clone()),
        project_key: None,
        email: None,
        team_key: None,
        board_id: trello_cfg.as_ref().map(|t| t.board_id.clone()),
        list_filter: trello_cfg.as_ref().and_then(|t| t.list_filter.clone()),
        last_sync_at: trello_cursor.map(|c| c.updated_at),
        last_cursor: trello_cursor.map(|c| c.cursor.clone()),
        pending_outbox_count: *per_source_outbox.get("trello").unwrap_or(&0),
    };

    Ok(TaskSourceListResponse {
        sources: vec![gh_status, jira_status, linear_status, trello_status],
        total_pending_outbox,
    })
}

pub fn save_task_source_config_inner(
    state: &WorkbenchState,
    config_dir: &Path,
    input: SaveTaskSourceConfigInput,
) -> Result<TaskSourceListResponse, TaskSourceError> {
    let mut cfg = load_external_sources_config(Some(config_dir))?.unwrap_or_default();
    let now = unix_now_secs();
    let consent_at = if input.consent_accepted {
        Some(now)
    } else {
        None
    };

    if let Some((service, _)) = keychain_service_for_kind(input.kind) {
        if input.clear_token == Some(true) {
            keychain::delete_non_interactive(service, "default")
                .map_err(TaskSourceError::InvalidConfig)?;
        } else if let Some(ref raw_token) = input.token {
            let trimmed = raw_token.trim();
            if !trimmed.is_empty() {
                keychain::store_non_interactive(service, "default", trimmed)
                    .map_err(TaskSourceError::InvalidConfig)?;
            }
        }
    }

    match input.kind {
        TaskSourceKind::Github => {
            let account_id = input
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("github-cli")
                .to_string();
            cfg.github = Some(GitHubSourceConfig {
                account_id,
                enabled: input.enabled,
                configured: true,
                consent_at: consent_at.or_else(|| cfg.github.as_ref().and_then(|g| g.consent_at)),
            });
        }
        TaskSourceKind::Jira => {
            let base_url = input.base_url.unwrap_or_default().trim().to_string();
            let project_key = input.project_key.unwrap_or_default().trim().to_string();
            let account_id = input
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("jira-{}", project_key.to_ascii_lowercase()));
            let next = JiraSourceConfig {
                base_url,
                project_key,
                email: input
                    .email
                    .map(|e| e.trim().to_string())
                    .filter(|e| !e.is_empty()),
                account_id,
                enabled: input.enabled,
                configured: true,
                consent_at: consent_at.or_else(|| cfg.jira.as_ref().and_then(|j| j.consent_at)),
            };
            next.validate()?;
            cfg.jira = Some(next);
        }
        TaskSourceKind::Linear => {
            let team_key = input
                .team_key
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            let account_id = input
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| {
                    team_key
                        .as_deref()
                        .map(|t| format!("linear-{}", t.to_ascii_lowercase()))
                        .unwrap_or_else(|| "linear-default".into())
                });
            let next = LinearSourceConfig {
                team_key,
                account_id,
                enabled: input.enabled,
                configured: true,
                consent_at: consent_at.or_else(|| cfg.linear.as_ref().and_then(|l| l.consent_at)),
            };
            next.validate()?;
            cfg.linear = Some(next);
        }
        TaskSourceKind::Trello => {
            let board_id = input.board_id.unwrap_or_default().trim().to_string();
            let account_id = input
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("trello-{}", board_id.to_ascii_lowercase()));
            let next = TrelloSourceConfig {
                api_base_url: input
                    .base_url
                    .map(|b| b.trim().to_string())
                    .filter(|b| !b.is_empty()),
                board_id,
                list_filter: input
                    .list_filter
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty()),
                account_id,
                enabled: input.enabled,
                configured: true,
                consent_at: consent_at.or_else(|| cfg.trello.as_ref().and_then(|t| t.consent_at)),
            };
            next.validate()?;
            cfg.trello = Some(next);
        }
        other => {
            return Err(TaskSourceError::InvalidConfig(format!(
                "TaskSourceKind '{}' does not support external config persistence.",
                other.as_str()
            )));
        }
    }

    save_external_sources_config(config_dir, &cfg)?;
    list_task_sources_inner(state, Some(config_dir))
}

/// Performs revision-aware upsert of normalized external tasks into `work_items`
/// and records/refreshes `work_issue_sync` links so repeat syncs update existing
/// tasks in place with zero `revision_conflict` errors.
pub fn upsert_synced_tasks_to_store(
    state: &WorkbenchState,
    repository_id: &str,
    report: &SourceSyncReport,
) -> Result<(usize, usize, usize), TaskSourceError> {
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut failed = 0usize;
    let now = unix_now_secs();

    for task in &report.tasks {
        let task_id = deterministic_task_id(&task.dedup_key);
        let existing = state
            .query_store("items.get", &json!({ "id": task_id }))
            .ok()
            .and_then(|v| v.get("item").cloned())
            .filter(|v| !v.is_null());

        let (expected_revision, existing_status, existing_priority, existing_position, existing_archived, existing_ac, existing_checklist, existing_home_ws) =
            if let Some(ref item) = existing {
                (
                    item["revision"].as_i64().unwrap_or(0),
                    item["status"].as_str().map(ToOwned::to_owned),
                    item["priority"].as_i64().unwrap_or(2),
                    item["position"].as_i64().unwrap_or(0),
                    item["archived"].as_bool().unwrap_or(false),
                    item["acceptance_criteria"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                    item["checklist"].as_array().cloned().unwrap_or_default(),
                    item["home_workspace_id"].clone(),
                )
            } else {
                (0, None, 2, 0, false, Vec::new(), Vec::new(), Value::Null)
            };

        let mapped_status = map_external_state_to_workbench(&task.state);
        let status = existing_status.as_deref().unwrap_or(mapped_status);
        let mut labels = task.labels.clone();
        let source_tag = format!("tracker:{}", task.source_kind.as_str());
        if !labels.iter().any(|l| l == &source_tag) {
            labels.push(source_tag);
        }
        let ext_tag = format!("ext:{}", task.external_id.trim());
        if ext_tag.len() <= 64 && !labels.iter().any(|l| l == &ext_tag) {
            labels.push(ext_tag);
        }
        labels.sort();
        labels.dedup();

        let description = match task.external_url.as_deref() {
            Some(url) if !url.is_empty() => {
                if task.snippet_clean.is_empty() {
                    format!("Source: {url}")
                } else {
                    format!("{}\n\nSource: {url}", task.snippet_clean)
                }
            }
            _ => task.snippet_clean.clone(),
        };

        let links: Vec<Value> = Vec::new();

        let repo_ids: Vec<String> = if repository_id.trim().is_empty() {
            Vec::new()
        } else {
            vec![repository_id.to_string()]
        };
        let primary_repo = if repository_id.trim().is_empty() {
            Value::Null
        } else {
            Value::String(repository_id.to_string())
        };

        let put_req = json!({
            "request_id": format!("sync-{task_id}-r{expected_revision}-{now}"),
            "id": task_id,
            "expected_revision": expected_revision,
            "title": task.title_clean,
            "description": description,
            "kind": "task",
            "status": status,
            "priority": existing_priority,
            "severity": Value::Null,
            "owner": task.assignee,
            "due_at": Value::Null,
            "labels": labels,
            "repository_ids": repo_ids,
            "primary_repository_id": primary_repo,
            "home_workspace_id": existing_home_ws,
            "position": existing_position,
            "archived": existing_archived,
            "acceptance_criteria": existing_ac,
            "checklist": existing_checklist,
            "links": links,
        });

        match state.query_store("items.put", &put_req) {
            Ok(_) => {
                if expected_revision == 0 {
                    created += 1;
                } else {
                    updated += 1;
                }
                let _ = upsert_sync_link(state, &task_id, task, &report.account_id, now);
            }
            Err(err) => {
                log::warn!(
                    target: "task_source::commands",
                    "items.put failed for {task_id}: {} ({})",
                    err.code,
                    err.message
                );
                failed += 1;
            }
        }
    }

    Ok((created, updated, failed))
}

fn upsert_sync_link(
    state: &WorkbenchState,
    task_id: &str,
    task: &NormalizedExternalTask,
    account_id: &str,
    now: i64,
) -> Result<(), TaskSourceError> {
    let sync_id = deterministic_sync_id(&task.dedup_key);
    let existing_rev = state
        .query_store("github_sync.get", &json!({ "id": sync_id }))
        .ok()
        .and_then(|v| v["item"]["revision"].as_i64())
        .unwrap_or(0);

    let scope = task
        .provenance
        .get("repo")
        .or_else(|| task.provenance.get("project_key"))
        .or_else(|| task.provenance.get("team_key"))
        .or_else(|| task.provenance.get("board_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(account_id);

    let issue_number = if task.source_kind == TaskSourceKind::Github {
        task.external_id.trim().parse::<i64>().ok()
    } else {
        None
    };

    let last_seen = json!({
        "title": task.title_clean,
        "body": task.snippet_clean,
        "state": remote_state_from_workbench(map_external_state_to_workbench(&task.state)),
        "labels": task.labels,
    });

    let mut link_req = json!({
        "request_id": format!("link-{sync_id}-r{existing_rev}-{now}"),
        "id": sync_id,
        "expected_revision": existing_rev,
        "task_id": task_id,
        "source_kind": task.source_kind.as_str(),
        "repo_slug": scope,
        "external_id": task.external_id,
        "issue_url": task.external_url,
        "outbound_opt_in": true,
        "last_seen": last_seen,
    });
    if let Some(num) = issue_number {
        link_req["issue_number"] = json!(num);
    }

    state
        .query_store("github_sync.link", &link_req)
        .map_err(|e| TaskSourceError::Store(e.message))?;
    Ok(())
}

pub fn sync_task_source_with_adapter(
    state: &WorkbenchState,
    config_dir: &Path,
    adapter: &dyn TaskSource,
    input: &SyncTaskSourceInput,
) -> Result<SyncTaskSourceResponse, TaskSourceError> {
    let mut cfg = load_external_sources_config(Some(config_dir))?.unwrap_or_default();
    let existing_cursor = if input.full_resync == Some(true) {
        None
    } else {
        cfg.cursors
            .values()
            .find(|c| c.source_kind == input.kind.as_str())
            .cloned()
    };

    let filter = TaskFilter {
        state: None,
        labels: Vec::new(),
        assignee: None,
        limit: input.limit.or(Some(50)),
        since_cursor: existing_cursor,
    };

    let report = adapter.fetch_tasks(&input.repo_path, &filter, Some(config_dir))?;
    let (created, updated, failed) =
        upsert_synced_tasks_to_store(state, &input.repository_id, &report)?;

    if let Some(ref next_cursor) = report.next_cursor {
        cfg.cursors.insert(
            cursor_key(report.source_kind, &report.account_id),
            next_cursor.clone(),
        );
        save_external_sources_config(config_dir, &cfg)?;
    }

    Ok(SyncTaskSourceResponse {
        source_kind: report.source_kind,
        account_id: report.account_id,
        fetched: report.fetched,
        created,
        updated,
        failed,
        next_cursor: report.next_cursor,
        synced_at: unix_now_secs(),
    })
}

pub fn enqueue_status_sync_inner(
    state: &WorkbenchState,
    input: &EnqueueStatusSyncInput,
) -> Result<EnqueueStatusSyncResponse, TaskSourceError> {
    if !input.confirmed {
        return Err(TaskSourceError::InvalidFilter(
            "Explicit user confirmation is required before enqueueing outbound tracker writes."
                .into(),
        ));
    }
    let remote_state = remote_state_from_workbench(&input.target_state);
    let now = unix_now_secs();

    // Update the local task status first if needed so outbox.enqueue snapshots the target state.
    let task_doc = state
        .query_store("items.get", &json!({ "id": input.task_id }))
        .map_err(|e| TaskSourceError::Store(e.message))?;
    let task = &task_doc["item"];
    let sync_list = state
        .query_store("github_sync.list", &json!({ "task_id": input.task_id, "limit": 5 }))
        .ok();
    let linked = sync_list
        .as_ref()
        .and_then(|v| v["items"].as_array())
        .and_then(|arr| arr.first())
        .cloned();

    let repo_slug = input
        .repo_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            linked
                .as_ref()
                .and_then(|l| l["repo_slug"].as_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| input.source_kind.as_str().to_string());

    let outbox_id = format!(
        "outbox-{}-{}",
        input
            .task_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(32)
            .collect::<String>(),
        now
    );

    let mut req = json!({
        "request_id": format!("enq-{outbox_id}"),
        "id": outbox_id,
        "expected_revision": 0,
        "task_id": input.task_id,
        "source_kind": input.source_kind.as_str(),
        "op": "update_issue",
        "repo_slug": repo_slug,
        "external_id": input.external_id,
        "confirmed": true,
        "fields": ["state"],
    });
    if input.source_kind == TaskSourceKind::Github {
        if let Ok(num) = input.external_id.trim().parse::<i64>() {
            req["issue_number"] = json!(num);
        }
    }

    // Ensure the task's persisted status matches `remote_state` before enqueuing
    // so `outbox.enqueue`'s built payload reflects the user's target state.
    let current_status = task["status"].as_str().unwrap_or("ready");
    if remote_state_from_workbench(current_status) != remote_state {
        let rev = task["revision"].as_i64().unwrap_or(1);
        let next_status = if remote_state == "closed" {
            "done"
        } else {
            "ready"
        };
        let mut updated_task = task.clone();
        if let Some(obj) = updated_task.as_object_mut() {
            obj.insert("status".into(), json!(next_status));
            obj.insert("expected_revision".into(), json!(rev));
            obj.insert("request_id".into(), json!(format!("pre-enq-{outbox_id}")));
            obj.remove("revision");
            obj.remove("created_at");
            obj.remove("updated_at");
            obj.remove("deleted_at");
        }
        let _ = state.query_store("items.put", &updated_task);
    }

    let enq = state
        .query_store("outbox.enqueue", &req)
        .map_err(|e| TaskSourceError::Store(e.message))?;

    Ok(EnqueueStatusSyncResponse {
        outbox_id: enq["item"]["id"]
            .as_str()
            .unwrap_or(&outbox_id)
            .to_string(),
        state: enq["item"]["state"]
            .as_str()
            .unwrap_or("pending")
            .to_string(),
        source_kind: input.source_kind,
        external_id: input.external_id.clone(),
    })
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub fn cmd_task_source_list(
    state: State<'_, WorkbenchState>,
) -> Result<TaskSourceListResponse, IpcError> {
    let config_dir = crate::tool_config::default_config_dir();
    list_task_sources_inner(&state, config_dir.as_deref())
        .map_err(|e| IpcError::from(e.to_string()))
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub fn cmd_task_source_save_config(
    state: State<'_, WorkbenchState>,
    input: SaveTaskSourceConfigInput,
) -> Result<TaskSourceListResponse, IpcError> {
    let config_dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| IpcError::from("Could not resolve Waylode config directory."))?;
    save_task_source_config_inner(&state, &config_dir, input)
        .map_err(|e| IpcError::from(e.to_string()))
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub fn cmd_task_source_sync(
    app: tauri::AppHandle,
    state: State<'_, WorkbenchState>,
    input: SyncTaskSourceInput,
) -> Result<SyncTaskSourceResponse, IpcError> {
    let config_dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| IpcError::from("Could not resolve Waylode config directory."))?;
    let resp = match input.kind {
        TaskSourceKind::Github => {
            let adapter = GitHubIssuesSource::default();
            sync_task_source_with_adapter(&state, &config_dir, &adapter, &input)
        }
        TaskSourceKind::Jira => {
            let adapter = JiraAdapter::default();
            sync_task_source_with_adapter(&state, &config_dir, &adapter, &input)
        }
        TaskSourceKind::Linear => {
            let adapter = LinearAdapter::default();
            sync_task_source_with_adapter(&state, &config_dir, &adapter, &input)
        }
        TaskSourceKind::Trello => {
            let adapter = TrelloAdapter::default();
            sync_task_source_with_adapter(&state, &config_dir, &adapter, &input)
        }
        other => Err(TaskSourceError::InvalidConfig(format!(
            "Unsupported external task source '{}'",
            other.as_str()
        ))),
    }
    .map_err(|e| IpcError::from(e.to_string()))?;

    let _ = app.emit("workbench-changed", json!({ "source": input.kind.as_str() }));
    Ok(resp)
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub fn cmd_task_source_enqueue_status_sync(
    state: State<'_, WorkbenchState>,
    worker: State<'_, OutboxWorkerHandle>,
    input: EnqueueStatusSyncInput,
) -> Result<EnqueueStatusSyncResponse, IpcError> {
    let resp = enqueue_status_sync_inner(&state, &input)
        .map_err(|e| IpcError::from(e.to_string()))?;
    worker.wake(input.repo_path);
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_source::compute_dedup_key;
    use std::sync::Mutex;

    struct FakeAdapter {
        kind: TaskSourceKind,
        reports: Mutex<Vec<SourceSyncReport>>,
        seen_cursors: Mutex<Vec<Option<String>>>,
    }

    impl FakeAdapter {
        fn new(kind: TaskSourceKind, reports: Vec<SourceSyncReport>) -> Self {
            Self {
                kind,
                reports: Mutex::new(reports),
                seen_cursors: Mutex::new(Vec::new()),
            }
        }
    }

    impl TaskSource for FakeAdapter {
        fn kind(&self) -> TaskSourceKind {
            self.kind
        }

        fn availability(&self, _config_dir: Option<&Path>) -> SourceAvailability {
            SourceAvailability::Ready
        }

        fn fetch_tasks(
            &self,
            _repo_path: &str,
            filter: &TaskFilter,
            _config_dir: Option<&Path>,
        ) -> Result<SourceSyncReport, TaskSourceError> {
            self.seen_cursors
                .lock()
                .unwrap()
                .push(filter.since_cursor.as_ref().map(|c| c.cursor.clone()));
            Ok(self.reports.lock().unwrap().remove(0))
        }
    }

    #[test]
    fn repeat_sync_updates_existing_tasks_in_place_without_revision_conflict_and_advances_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let state = WorkbenchState::new_for_test_path(dir.path().join("profile.db"));
        let dedup = compute_dedup_key(TaskSourceKind::Jira, "ENG", "ENG-42");

        let report_1 = SourceSyncReport {
            source_kind: TaskSourceKind::Jira,
            account_id: "jira-eng".into(),
            fetched: 1,
            imported: 1,
            skipped_existing: 0,
            next_cursor: Some(SourceCursor {
                source_kind: "jira".into(),
                account_id: "jira-eng".into(),
                cursor: "2026-12-01T10:00:00Z".into(),
                updated_at: 1_700_000_100,
            }),
            tasks: vec![NormalizedExternalTask {
                external_id: "ENG-42".into(),
                source_kind: TaskSourceKind::Jira,
                dedup_key: dedup.clone(),
                title_clean: "Initial title".into(),
                snippet_clean: "Initial snippet".into(),
                state: "open".into(),
                labels: vec!["backend".into()],
                assignee: Some("alice".into()),
                external_url: Some("https://example.atlassian.net/browse/ENG-42".into()),
                updated_at: "2026-12-01T10:00:00Z".into(),
                provenance: json!({ "project_key": "ENG" }),
            }],
        };

        let report_2 = SourceSyncReport {
            source_kind: TaskSourceKind::Jira,
            account_id: "jira-eng".into(),
            fetched: 1,
            imported: 1,
            skipped_existing: 0,
            next_cursor: Some(SourceCursor {
                source_kind: "jira".into(),
                account_id: "jira-eng".into(),
                cursor: "2026-12-02T12:00:00Z".into(),
                updated_at: 1_700_000_200,
            }),
            tasks: vec![NormalizedExternalTask {
                external_id: "ENG-42".into(),
                source_kind: TaskSourceKind::Jira,
                dedup_key: dedup.clone(),
                title_clean: "Updated title".into(),
                snippet_clean: "Updated snippet".into(),
                state: "open".into(),
                labels: vec!["backend".into(), "urgent".into()],
                assignee: Some("bob".into()),
                external_url: Some("https://example.atlassian.net/browse/ENG-42".into()),
                updated_at: "2026-12-02T12:00:00Z".into(),
                provenance: json!({ "project_key": "ENG" }),
            }],
        };

        let adapter = FakeAdapter::new(TaskSourceKind::Jira, vec![report_1, report_2]);
        let input = SyncTaskSourceInput {
            kind: TaskSourceKind::Jira,
            repo_path: "/tmp/repo".into(),
            repository_id: String::new(),
            limit: Some(50),
            full_resync: Some(false),
        };

        let first = sync_task_source_with_adapter(&state, dir.path(), &adapter, &input).unwrap();
        assert_eq!(first.created, 1);
        assert_eq!(first.updated, 0);
        assert_eq!(first.failed, 0);

        let second = sync_task_source_with_adapter(&state, dir.path(), &adapter, &input).unwrap();
        assert_eq!(second.created, 0);
        assert_eq!(second.updated, 1);
        assert_eq!(second.failed, 0);

        let seen = adapter.seen_cursors.lock().unwrap().clone();
        assert_eq!(seen, vec![None, Some("2026-12-01T10:00:00Z".to_string())]);

        let task_id = deterministic_task_id(&dedup);
        let stored = state
            .query_store("items.get", &json!({ "id": task_id }))
            .unwrap();
        assert_eq!(stored["item"]["title"], "Updated title");
        assert_eq!(stored["item"]["revision"], 2);

        let cfg = load_external_sources_config(Some(dir.path()))
            .unwrap()
            .unwrap();
        assert_eq!(
            cfg.cursors.get("jira:jira-eng").unwrap().cursor,
            "2026-12-02T12:00:00Z"
        );
    }

    #[test]
    fn enqueue_status_sync_rejects_unconfirmed_requests() {
        let dir = tempfile::tempdir().unwrap();
        let state = WorkbenchState::new_for_test_path(dir.path().join("profile.db"));
        let err = enqueue_status_sync_inner(
            &state,
            &EnqueueStatusSyncInput {
                task_id: "ext-1".into(),
                source_kind: TaskSourceKind::Jira,
                external_id: "ENG-1".into(),
                repo_slug: Some("ENG".into()),
                repo_path: None,
                target_state: "done".into(),
                confirmed: false,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("confirmation"));
    }
}
