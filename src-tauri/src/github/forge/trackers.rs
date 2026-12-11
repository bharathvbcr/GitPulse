//! External issue tracker importers (**Linear GraphQL** & **Jira REST v3**) mapped into
//! Waylode's workbench task-board **schema 17** (`work_items` + `work_issue_sync` + `work_outbox`).
//!
//! Safety guarantees:
//! - Every outbound request passes [`validate_https_api_base`] (HTTPS only, SSRF blocked).
//! - Outbox seeds always start with `confirmed: false`, canonical JSON payload, deterministic
//!   SHA-256 `payload_digest`, and `idempotency_key` matching `dc-store/src/workbench/queue_outbox.sql`.

use super::{
    configured_jira_hosts, forge_http_request, is_trusted_jira_host, keychain, lookup_forge_token,
    normalize_forge_host, validate_forge_token, validate_https_api_base,
};
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const LINEAR_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.tracker.linear";
pub const JIRA_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.tracker.jira";
const LINEAR_API_URL: &str = "https://api.linear.app/graphql";

/// Supported external issue trackers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerKind {
    Linear,
    Jira,
}

impl TrackerKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::Jira => "Jira",
        }
    }
}

/// Normalized external tracker issue fetched from Linear or Jira.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerIssue {
    pub tracker: TrackerKind,
    pub external_id: String,
    /// Human key, e.g. `ENG-142` or `WAY-88`.
    pub key: String,
    pub title: String,
    pub description: String,
    pub status_raw: String,
    pub priority_raw: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub url: String,
    pub updated_at: String,
}

/// Canonical schema-17 `work_outbox` seed structure (`op`, `state`, `idempotency_key`,
/// `payload_digest`, `confirmed`) for safe opt-in confirmed outbound sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkbenchOutboxSeed {
    /// Mirrors `work_outbox.op` CHECK constraint (`create_issue` | `update_issue`).
    pub op: String,
    /// Mirrors `work_outbox.state` CHECK constraint (`pending`).
    pub state: String,
    /// Deterministic idempotency key (`tracker:<kind>:<external_key>:<digest_prefix>`).
    pub idempotency_key: String,
    /// Lowercase hex SHA-256 of canonical JSON `{state, title, body, labels}`.
    pub payload_digest: String,
    /// Always `false` until explicit user confirmation (`confirmed = 1` on durable enqueue).
    pub confirmed: bool,
    /// Canonical JSON snapshot matching `dc-store/src/workbench/outbox.rs::IssueSnapshot`.
    pub canonical_payload: serde_json::Value,
}

/// Waylode workbench task item ready to insert into `work_items` alongside its schema-17 outbox seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkbenchImportedTask {
    /// Deterministic task ID slug (`ext-<tracker>-<key>`).
    pub id: String,
    pub title: String,
    pub description: String,
    /// Mapped to Waylode workbench task statuses (`todo`, `in_progress`, `done`).
    pub status: String,
    /// Mapped to Waylode priority (`urgent`, `high`, `medium`, `low`).
    pub priority: String,
    pub labels: Vec<String>,
    pub source_tracker: TrackerKind,
    pub external_key: String,
    pub external_id: String,
    pub external_url: String,
    pub updated_at: String,
    pub outbox_seed: WorkbenchOutboxSeed,
}

/// Maps a normalized [`TrackerIssue`] into a [`WorkbenchImportedTask`] with a schema-17
/// `work_outbox` seed.
pub fn map_tracker_issue_to_workbench_task(issue: &TrackerIssue) -> WorkbenchImportedTask {
    let status = map_tracker_status(&issue.status_raw).to_string();
    let priority = map_tracker_priority(&issue.priority_raw).to_string();
    let mut labels = issue.labels.clone();
    let tracker_label = match issue.tracker {
        TrackerKind::Linear => "tracker:linear",
        TrackerKind::Jira => "tracker:jira",
    };
    if !labels.iter().any(|l| l == tracker_label) {
        labels.push(tracker_label.to_string());
    }
    labels.sort();
    labels.dedup();

    let remote_state = if status == "done" { "closed" } else { "open" };
    let canonical_payload = serde_json::json!({
        "state": remote_state,
        "title": issue.title,
        "body": issue.description,
        "labels": labels,
    });
    let canonical_str = canonical_payload.to_string();
    let payload_digest = sha256_hex(canonical_str.as_bytes());
    let key_slug = sanitize_id_slug(&issue.key);
    let tracker_slug = match issue.tracker {
        TrackerKind::Linear => "linear",
        TrackerKind::Jira => "jira",
    };
    let id = format!("ext-{tracker_slug}-{key_slug}");
    let idempotency_key = format!(
        "tracker:{tracker_slug}:{}:{}",
        issue.key,
        &payload_digest[..16]
    );

    WorkbenchImportedTask {
        id,
        title: format!("[{}] {}", issue.key, issue.title),
        description: issue.description.clone(),
        status,
        priority,
        labels,
        source_tracker: issue.tracker,
        external_key: issue.key.clone(),
        external_id: issue.external_id.clone(),
        external_url: issue.url.clone(),
        updated_at: issue.updated_at.clone(),
        outbox_seed: WorkbenchOutboxSeed {
            op: "update_issue".to_string(),
            state: "pending".to_string(),
            idempotency_key,
            payload_digest,
            confirmed: false,
            canonical_payload,
        },
    }
}

/// Maps Linear / Jira workflow states into Waylode's `todo` / `in_progress` / `done`.
pub fn map_tracker_status(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "done" | "completed" | "closed" | "resolved" | "canceled" | "cancelled" | "shipped"
    ) {
        "done"
    } else if matches!(
        lower.as_str(),
        "in progress" | "in_progress" | "started" | "in review" | "review" | "active"
    ) {
        "in_progress"
    } else {
        "todo"
    }
}

/// Maps Linear numeric/named priorities or Jira priorities into `urgent` / `high` / `medium` / `low`.
pub fn map_tracker_priority(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "1" | "urgent" | "highest" | "blocker" | "critical" => "urgent",
        "2" | "high" | "major" => "high",
        "3" | "medium" | "normal" => "medium",
        _ => "low",
    }
}

/// Stores a Linear or Jira API token in the OS Keychain under the same service and account
/// that [`fetch_linear_issues`] and [`fetch_jira_issues`] read from.
pub fn save_tracker_token(
    tracker: TrackerKind,
    site_base_url: Option<&str>,
    token: &str,
) -> Result<(), CommandError> {
    let clean_token = validate_forge_token(token).map_err(CommandError::from)?;
    let (service, account) = match tracker {
        TrackerKind::Linear => (LINEAR_KEYCHAIN_SERVICE, "linear".to_string()),
        TrackerKind::Jira => {
            let raw_url = site_base_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CommandError::from("Jira site URL is required before saving a Jira API token")
                })?;
            let base = validate_https_api_base(raw_url)?;
            // Same account key `fetch_jira_issues_with_env_fallback` reads.
            let host = normalize_forge_host(base.host_str().unwrap_or("jira"));
            (JIRA_KEYCHAIN_SERVICE, host)
        }
    };
    keychain::save_non_interactive(service, &account, clean_token).map_err(CommandError::from)
}

// ---------------------------------------------------------------------------
// Linear GraphQL Client & Parser
// ---------------------------------------------------------------------------

/// Paginated tracker import response returned by Linear and Jira commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerImportPage {
    pub items: Vec<WorkbenchImportedTask>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

/// Fetches issues from Linear's GraphQL API (`https://api.linear.app/graphql`) filtered by
/// optional team key (e.g. `ENG`) and optional cursor.
pub fn fetch_linear_issues(
    team_key: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> Result<TrackerImportPage, CommandError> {
    let token = lookup_forge_token(LINEAR_KEYCHAIN_SERVICE, "linear", &["LINEAR_API_KEY"], true)
        .ok_or_else(|| {
            CommandError::from(
                "Linear import requires a token in Keychain or LINEAR_API_KEY environment variable",
            )
        })?;
    let url = validate_https_api_base(LINEAR_API_URL)?;
    let cap = limit.clamp(1, 100);
    let after = cursor.map(str::trim).filter(|c| !c.is_empty());

    let (query, variables) = if let Some(team) = team_key.map(str::trim).filter(|t| !t.is_empty()) {
        if let Some(after_cursor) = after {
            (
                "query WaylodeLinearIssues($team: String!, $first: Int!, $after: String) { \
                   issues(first: $first, after: $after, filter: { team: { key: { eq: $team } } }) { \
                     pageInfo { hasNextPage endCursor } \
                     nodes { id identifier title description priorityLabel url updatedAt \
                       state { name type } assignee { name } labels { nodes { name } } } \
                   } \
                 }",
                serde_json::json!({ "team": team, "first": cap, "after": after_cursor }),
            )
        } else {
            (
                "query WaylodeLinearIssues($team: String!, $first: Int!) { \
                   issues(first: $first, filter: { team: { key: { eq: $team } } }) { \
                     pageInfo { hasNextPage endCursor } \
                     nodes { id identifier title description priorityLabel url updatedAt \
                       state { name type } assignee { name } labels { nodes { name } } } \
                   } \
                 }",
                serde_json::json!({ "team": team, "first": cap }),
            )
        }
    } else if let Some(after_cursor) = after {
        (
            "query WaylodeLinearIssues($first: Int!, $after: String) { \
               issues(first: $first, after: $after) { \
                 pageInfo { hasNextPage endCursor } \
                 nodes { id identifier title description priorityLabel url updatedAt \
                   state { name type } assignee { name } labels { nodes { name } } } \
               } \
             }",
            serde_json::json!({ "first": cap, "after": after_cursor }),
        )
    } else {
        (
            "query WaylodeLinearIssues($first: Int!) { \
               issues(first: $first) { \
                 pageInfo { hasNextPage endCursor } \
                 nodes { id identifier title description priorityLabel url updatedAt \
                   state { name type } assignee { name } labels { nodes { name } } } \
               } \
             }",
            serde_json::json!({ "first": cap }),
        )
    };

    let payload = serde_json::json!({ "query": query, "variables": variables });
    let headers = [("Authorization", token.as_str(), true)];
    let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
    if !(200..300).contains(&resp.status) {
        return Err(CommandError::from(format!(
            "Linear GraphQL API returned HTTP {}",
            resp.status
        )));
    }
    let (issues, has_more, next_cursor) = parse_linear_issues_page(&resp.body)?;
    let items: Vec<WorkbenchImportedTask> = issues
        .iter()
        .map(map_tracker_issue_to_workbench_task)
        .collect();
    let total_count = if after.is_none() && !has_more {
        Some(items.len() as u64)
    } else {
        None
    };
    Ok(TrackerImportPage {
        items,
        total_count,
        has_more,
        next_cursor,
    })
}

#[derive(Debug, Deserialize)]
struct LinearGraphQlResp {
    #[serde(default)]
    data: Option<LinearData>,
    #[serde(default)]
    errors: Vec<LinearError>,
}

#[derive(Debug, Deserialize)]
struct LinearError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct LinearData {
    issues: LinearIssueConnection,
}

#[derive(Debug, Deserialize)]
struct LinearPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LinearIssueConnection {
    #[serde(default)]
    nodes: Vec<LinearIssueNode>,
    #[serde(rename = "pageInfo", default)]
    page_info: Option<LinearPageInfo>,
}

#[derive(Debug, Deserialize)]
struct LinearState {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct LinearName {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct LinearLabels {
    #[serde(default)]
    nodes: Vec<LinearName>,
}

#[derive(Debug, Deserialize)]
struct LinearIssueNode {
    id: String,
    identifier: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "priorityLabel", default)]
    priority_label: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    #[serde(default)]
    state: Option<LinearState>,
    #[serde(default)]
    assignee: Option<LinearName>,
    #[serde(default)]
    labels: Option<LinearLabels>,
}

/// Parses a Linear GraphQL `issues` response into normalized [`TrackerIssue`] entries
/// plus `(has_more, next_cursor)`.
pub fn parse_linear_issues_page(
    bytes: &[u8],
) -> Result<(Vec<TrackerIssue>, bool, Option<String>), CommandError> {
    let parsed: LinearGraphQlResp = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Linear GraphQL response: {e}")))?;
    if !parsed.errors.is_empty() {
        let joined: Vec<&str> = parsed.errors.iter().map(|e| e.message.as_str()).collect();
        return Err(CommandError::from(format!(
            "Linear GraphQL error: {}",
            joined.join("; ")
        )));
    }
    let (nodes, page_info) = parsed
        .data
        .map(|d| (d.issues.nodes, d.issues.page_info))
        .unwrap_or_default();
    let has_more = page_info.as_ref().is_some_and(|p| p.has_next_page);
    let next_cursor = if has_more {
        page_info
            .and_then(|p| p.end_cursor)
            .filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    let issues = nodes
        .into_iter()
        .map(|n| {
            let status_raw = n
                .state
                .as_ref()
                .map(|s| {
                    if !s.kind.is_empty() {
                        s.kind.clone()
                    } else {
                        s.name.clone()
                    }
                })
                .unwrap_or_default();
            TrackerIssue {
                tracker: TrackerKind::Linear,
                external_id: n.id,
                key: n.identifier,
                title: n.title,
                description: n.description.unwrap_or_default(),
                status_raw,
                priority_raw: n.priority_label,
                labels: n
                    .labels
                    .map(|l| l.nodes.into_iter().map(|x| x.name).collect())
                    .unwrap_or_default(),
                assignee: n.assignee.map(|a| a.name).filter(|s| !s.is_empty()),
                url: n.url,
                updated_at: n.updated_at,
            }
        })
        .collect();
    Ok((issues, has_more, next_cursor))
}

/// Parses a Linear GraphQL `issues` response into normalized [`TrackerIssue`] entries.
pub fn parse_linear_issues_response(bytes: &[u8]) -> Result<Vec<TrackerIssue>, CommandError> {
    Ok(parse_linear_issues_page(bytes)?.0)
}

// ---------------------------------------------------------------------------
// Jira REST v3 Client & Parser
// ---------------------------------------------------------------------------

/// Fetches issues from Jira Cloud REST v3 (`/rest/api/3/search/jql`) with SSRF validation
/// and optional `nextPageToken` cursor pagination.
///
/// Ambient `JIRA_API_TOKEN` fallback is restricted to hosts explicitly listed in
/// `WAYLODE_JIRA_HOSTS`; host-scoped OS Keychain entries remain active for any exact host.
pub fn fetch_jira_issues(
    site_base_url: &str,
    jql: &str,
    email: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> Result<TrackerImportPage, CommandError> {
    fetch_jira_issues_with_env_fallback(site_base_url, jql, email, limit, cursor, false)
}

/// Internal Jira fetch helper allowing callers with a saved, explicitly consented
/// Jira source configuration to opt into ambient `JIRA_API_TOKEN` fallback.
/// (The `task_source` module that held `JiraSourceConfig` was removed as unused,
/// so today only [`fetch_jira_issues`] calls this, with the override off.)
pub(crate) fn fetch_jira_issues_with_env_fallback(
    site_base_url: &str,
    jql: &str,
    email: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
    allow_env_fallback_override: bool,
) -> Result<TrackerImportPage, CommandError> {
    let base = validate_https_api_base(site_base_url)?;
    let host = normalize_forge_host(base.host_str().unwrap_or("jira"));
    let allow_env_fallback =
        allow_env_fallback_override || is_trusted_jira_host(&host, &configured_jira_hosts());
    let token = lookup_forge_token(
        JIRA_KEYCHAIN_SERVICE,
        &host,
        &["JIRA_API_TOKEN"],
        allow_env_fallback,
    )
    .ok_or_else(|| {
        CommandError::from(format!(
            "Jira import for {host} requires a token in Keychain or JIRA_API_TOKEN (add {host} to WAYLODE_JIRA_HOSTS to allow ambient JIRA_API_TOKEN)"
        ))
    })?;

    let mut search_url = base.clone();
    search_url.set_path("/rest/api/3/search/jql");
    let cap = limit.clamp(1, 100);
    let page_token = cursor.map(str::trim).filter(|c| !c.is_empty());

    let auth_header = if let Some(addr) = email.map(str::trim).filter(|e| !e.is_empty()) {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{addr}:{}", token.as_str()));
        format!("Basic {encoded}")
    } else if token.contains(':') {
        let encoded = base64::engine::general_purpose::STANDARD.encode(token.as_bytes());
        format!("Basic {encoded}")
    } else {
        format!("Bearer {}", token.as_str())
    };

    let mut payload = serde_json::json!({
        "jql": jql,
        "maxResults": cap,
        "fields": ["summary", "description", "status", "priority", "labels", "assignee", "updated"]
    });
    if let Some(tok) = page_token {
        payload["nextPageToken"] = serde_json::Value::String(tok.to_string());
    }
    let headers = [("Authorization", auth_header.as_str(), true)];
    let resp = forge_http_request(Method::POST, search_url, &headers, Some(&payload))?;
    if !(200..300).contains(&resp.status) {
        return Err(CommandError::from(format!(
            "Jira REST v3 search returned HTTP {}",
            resp.status
        )));
    }
    let (issues, total_count, has_more, next_cursor) =
        parse_jira_search_page(&resp.body, base.as_str().trim_end_matches('/'))?;
    let items: Vec<WorkbenchImportedTask> = issues
        .iter()
        .map(map_tracker_issue_to_workbench_task)
        .collect();
    let resolved_total = total_count.or_else(|| {
        if page_token.is_none() && !has_more {
            Some(items.len() as u64)
        } else {
            None
        }
    });
    Ok(TrackerImportPage {
        items,
        total_count: resolved_total,
        has_more,
        next_cursor,
    })
}

#[derive(Debug, Deserialize)]
struct JiraSearchResp {
    #[serde(default)]
    issues: Vec<JiraIssueRaw>,
    #[serde(rename = "nextPageToken", default)]
    next_page_token: Option<String>,
    #[serde(rename = "isLast", default)]
    is_last: Option<bool>,
    #[serde(default)]
    total: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct JiraNamed {
    #[serde(default)]
    name: String,
    #[serde(rename = "displayName", default)]
    display_name: String,
}

#[derive(Debug, Deserialize)]
struct JiraFields {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    description: Option<serde_json::Value>,
    #[serde(default)]
    status: Option<JiraNamed>,
    #[serde(default)]
    priority: Option<JiraNamed>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    assignee: Option<JiraNamed>,
    #[serde(default)]
    updated: String,
}

#[derive(Debug, Deserialize)]
struct JiraIssueRaw {
    id: String,
    key: String,
    fields: JiraFields,
}

/// One Jira search page: `(issues, total_count, has_more, next_cursor)`.
pub type JiraSearchPage = (Vec<TrackerIssue>, Option<u64>, bool, Option<String>);

/// Parses a Jira REST v3 search response into `(issues, total_count, has_more, next_cursor)`.
pub fn parse_jira_search_page(
    bytes: &[u8],
    site_base_url: &str,
) -> Result<JiraSearchPage, CommandError> {
    let parsed: JiraSearchResp = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Jira REST v3 JSON: {e}")))?;
    let base = site_base_url.trim_end_matches('/');
    let next_cursor = parsed
        .next_page_token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let has_more = next_cursor.is_some() && parsed.is_last != Some(true);
    let next_cursor = if has_more { next_cursor } else { None };
    let total_count = parsed.total;
    let issues = parsed
        .issues
        .into_iter()
        .map(|issue| {
            let description = issue
                .fields
                .description
                .as_ref()
                .map(extract_jira_adf_text)
                .unwrap_or_default();
            let assignee = issue.fields.assignee.and_then(|a| {
                if !a.display_name.is_empty() {
                    Some(a.display_name)
                } else if !a.name.is_empty() {
                    Some(a.name)
                } else {
                    None
                }
            });
            TrackerIssue {
                tracker: TrackerKind::Jira,
                external_id: issue.id,
                key: issue.key.clone(),
                title: issue.fields.summary,
                description,
                status_raw: issue.fields.status.map(|s| s.name).unwrap_or_default(),
                priority_raw: issue.fields.priority.map(|p| p.name).unwrap_or_default(),
                labels: issue.fields.labels,
                assignee,
                url: format!("{base}/browse/{}", issue.key),
                updated_at: issue.fields.updated,
            }
        })
        .collect();
    Ok((issues, total_count, has_more, next_cursor))
}

/// Parses a Jira REST v3 search response (including Atlassian Document Format descriptions).
pub fn parse_jira_search_response(
    bytes: &[u8],
    site_base_url: &str,
) -> Result<Vec<TrackerIssue>, CommandError> {
    Ok(parse_jira_search_page(bytes, site_base_url)?.0)
}

/// Extracts readable plain text from Jira's Atlassian Document Format (ADF) JSON tree
/// or passes through a plain string description.
pub fn extract_jira_adf_text(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => {
            let mut out = String::new();
            if let Some(serde_json::Value::String(text)) = map.get("text") {
                out.push_str(text);
            }
            if let Some(serde_json::Value::Array(children)) = map.get("content") {
                for child in children {
                    let piece = extract_jira_adf_text(child);
                    if !piece.is_empty() {
                        if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                            out.push('\n');
                        }
                        out.push_str(&piece);
                    }
                }
            }
            out
        }
        serde_json::Value::Array(items) => items
            .iter()
            .map(extract_jira_adf_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn sanitize_id_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linear_graphql_and_maps_to_schema17_outbox() {
        let json = br#"{
            "data": {
                "issues": {
                    "nodes": [{
                        "id": "lin-uuid-1",
                        "identifier": "ENG-404",
                        "title": "Support stacked PR retargeting",
                        "description": "Retarget child PRs automatically on parent merge.",
                        "priorityLabel": "High",
                        "url": "https://linear.app/acme/issue/ENG-404",
                        "updatedAt": "2026-03-01T12:00:00Z",
                        "state": {"name": "In Progress", "type": "started"},
                        "assignee": {"name": "Ada"},
                        "labels": {"nodes": [{"name": "git"}, {"name": "forge"}]}
                    }]
                }
            }
        }"#;
        let issues = parse_linear_issues_response(json).unwrap();
        assert_eq!(issues.len(), 1);
        let task = map_tracker_issue_to_workbench_task(&issues[0]);
        assert_eq!(task.id, "ext-linear-eng-404");
        assert_eq!(task.status, "in_progress");
        assert_eq!(task.priority, "high");
        assert!(task.labels.contains(&"tracker:linear".to_string()));
        assert!(!task.outbox_seed.confirmed);
        assert_eq!(task.outbox_seed.op, "update_issue");
        assert_eq!(task.outbox_seed.state, "pending");
        assert_eq!(task.outbox_seed.payload_digest.len(), 64);
        assert!(task
            .outbox_seed
            .idempotency_key
            .starts_with("tracker:linear:ENG-404:"));
    }

    #[test]
    fn parses_jira_rest_v3_with_adf_description_and_maps_done_state() {
        let json = br#"{
            "issues": [{
                "id": "10042",
                "key": "WAY-88",
                "fields": {
                    "summary": "Add GitLab REST v4 client",
                    "description": {
                        "type": "doc",
                        "version": 1,
                        "content": [{
                            "type": "paragraph",
                            "content": [{"type": "text", "text": "Implement MR and pipeline reads."}]
                        }]
                    },
                    "status": {"name": "Done"},
                    "priority": {"name": "Highest"},
                    "labels": ["gitlab"],
                    "assignee": {"displayName": "Grace Hopper"},
                    "updated": "2026-03-02T09:00:00Z"
                }
            }]
        }"#;
        let issues = parse_jira_search_response(json, "https://acme.atlassian.net").unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].description, "Implement MR and pipeline reads.");
        assert_eq!(issues[0].url, "https://acme.atlassian.net/browse/WAY-88");

        let task = map_tracker_issue_to_workbench_task(&issues[0]);
        assert_eq!(task.id, "ext-jira-way-88");
        assert_eq!(task.status, "done");
        assert_eq!(task.priority, "urgent");
        assert_eq!(task.outbox_seed.canonical_payload["state"], "closed");
    }

    #[test]
    fn ambient_jira_token_is_refused_for_unconfigured_hosts() {
        let _lock = super::super::test_env::lock();
        let _hosts = super::super::test_env::ScopedEnvVar::set("WAYLODE_JIRA_HOSTS", "");
        let _token =
            super::super::test_env::ScopedEnvVar::set("JIRA_API_TOKEN", "jira-canary-inert-0000");

        let jira_err = fetch_jira_issues(
            "https://jira.untrusted.invalid",
            "project = TEST",
            None,
            1,
            None,
        )
        .expect_err("must reject untrusted host")
        .into_message();
        assert!(
            jira_err.contains("requires a token"),
            "unexpected error: {jira_err}"
        );

        let _configured = super::super::test_env::ScopedEnvVar::set(
            "WAYLODE_JIRA_HOSTS",
            "Jira.Company.Example., acme.atlassian.net",
        );
        let configured_hosts = configured_jira_hosts();
        assert!(is_trusted_jira_host(
            "jira.company.example",
            &configured_hosts
        ));
        assert!(is_trusted_jira_host(
            "ACME.ATLASSIAN.NET.",
            &configured_hosts
        ));
        assert!(!is_trusted_jira_host(
            "jira.untrusted.invalid",
            &configured_hosts
        ));
    }

    #[test]
    fn save_tracker_token_validates_token_and_jira_https_ssrf_rules() {
        assert!(save_tracker_token(TrackerKind::Linear, None, "   ").is_err());
        assert!(save_tracker_token(TrackerKind::Linear, None, "bad\ntoken").is_err());
        assert!(save_tracker_token(TrackerKind::Jira, None, "valid_token_123").is_err());
        assert!(save_tracker_token(
            TrackerKind::Jira,
            Some("http://acme.atlassian.net"),
            "valid_token_123"
        )
        .is_err());
        assert!(save_tracker_token(
            TrackerKind::Jira,
            Some("https://127.0.0.1"),
            "valid_token_123"
        )
        .is_err());
    }

    #[test]
    fn parses_linear_and_jira_cursor_pagination_metadata() {
        let linear_json = br#"{
            "data": {
                "issues": {
                    "pageInfo": { "hasNextPage": true, "endCursor": "lin-cur-2" },
                    "nodes": [{
                        "id": "lin-1",
                        "identifier": "ENG-10",
                        "title": "Cursor test",
                        "description": "",
                        "priority": 2,
                        "url": "https://linear.app/acme/issue/ENG-10",
                        "updatedAt": "2026-04-01T00:00:00Z",
                        "state": { "name": "Todo", "type": "unstarted" },
                        "labels": { "nodes": [] }
                    }]
                }
            }
        }"#;
        let (lin_issues, lin_has_more, lin_cursor) = parse_linear_issues_page(linear_json).unwrap();
        assert_eq!(lin_issues.len(), 1);
        assert!(lin_has_more);
        assert_eq!(lin_cursor.as_deref(), Some("lin-cur-2"));

        let jira_json = br#"{
            "total": 91,
            "isLast": false,
            "nextPageToken": "jira-tok-2",
            "issues": [{
                "id": "2001",
                "key": "WAY-90",
                "fields": {
                    "summary": "Jira cursor test",
                    "status": { "name": "Open" },
                    "priority": { "name": "Medium" },
                    "labels": [],
                    "updated": "2026-04-01T00:00:00Z"
                }
            }]
        }"#;
        let (jira_issues, jira_total, jira_has_more, jira_cursor) =
            parse_jira_search_page(jira_json, "https://acme.atlassian.net").unwrap();
        assert_eq!(jira_issues.len(), 1);
        assert_eq!(jira_total, Some(91));
        assert!(jira_has_more);
        assert_eq!(jira_cursor.as_deref(), Some("jira-tok-2"));
    }
}
