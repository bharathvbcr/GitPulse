//! External issue tracker importers (**Linear GraphQL** & **Jira REST v3**) mapped into
//! Waylode's workbench task-board **schema 17** (`work_items` + `work_issue_sync` + `work_outbox`).
//!
//! Safety guarantees:
//! - Every outbound request passes [`validate_https_api_base`] (HTTPS only, SSRF blocked).
//! - Outbox seeds always start with `confirmed: false`, canonical JSON payload, deterministic
//!   SHA-256 `payload_digest`, and `idempotency_key` matching `dc-store/src/workbench/queue_outbox.sql`.

use super::{forge_http_request, lookup_forge_token, validate_https_api_base};
use crate::github::{clamp_page, clamp_per_page, compute_total_pages, DEFAULT_PER_PAGE};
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

/// Paginated result returned by external issue tracker imports (Linear / Jira).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerImportPage {
    pub items: Vec<WorkbenchImportedTask>,
    pub page: u32,
    pub per_page: u32,
    pub total_count: Option<u64>,
    pub total_pages: Option<u64>,
    pub has_next_page: bool,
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

// ---------------------------------------------------------------------------
// Linear GraphQL Client & Parser
// ---------------------------------------------------------------------------

/// Fetches one page of issues from Linear's GraphQL API (`https://api.linear.app/graphql`)
/// filtered by optional team key (e.g. `ENG`).
pub fn fetch_linear_issues_page(
    team_key: Option<&str>,
    page: u32,
    per_page: u32,
) -> Result<TrackerImportPage, CommandError> {
    let token = lookup_forge_token(LINEAR_KEYCHAIN_SERVICE, "linear", &["LINEAR_API_KEY"])
        .ok_or_else(|| {
            CommandError::from(
                "Linear import requires a token in Keychain or LINEAR_API_KEY environment variable",
            )
        })?;
    let url = validate_https_api_base(LINEAR_API_URL)?;
    let page = clamp_page(Some(page));
    let per_page = clamp_per_page(Some(per_page), DEFAULT_PER_PAGE);
    let team = team_key.map(str::trim).filter(|t| !t.is_empty());
    let headers = [("Authorization", token.as_str(), true)];

    let mut after: Option<String> = None;
    let mut current_page = 1u32;
    loop {
        let (query, variables) = if let Some(team) = team {
            (
                "query WaylodeLinearIssues($team: String!, $first: Int!, $after: String) { \
                   issues(first: $first, after: $after, filter: { team: { key: { eq: $team } } }) { \
                     nodes { id identifier title description priorityLabel url updatedAt \
                       state { name type } assignee { name } labels { nodes { name } } } \
                     pageInfo { hasNextPage endCursor } \
                   } \
                 }",
                serde_json::json!({ "team": team, "first": per_page, "after": after }),
            )
        } else {
            (
                "query WaylodeLinearIssues($first: Int!, $after: String) { \
                   issues(first: $first, after: $after) { \
                     nodes { id identifier title description priorityLabel url updatedAt \
                       state { name type } assignee { name } labels { nodes { name } } } \
                     pageInfo { hasNextPage endCursor } \
                   } \
                 }",
                serde_json::json!({ "first": per_page, "after": after }),
            )
        };

        let payload = serde_json::json!({ "query": query, "variables": variables });
        let resp = forge_http_request(Method::POST, url.clone(), &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Linear GraphQL API returned HTTP {}",
                resp.status
            )));
        }
        let (issues, has_next_page, end_cursor) = parse_linear_issues_page_response(&resp.body)?;
        if current_page >= page {
            let items = issues
                .iter()
                .map(map_tracker_issue_to_workbench_task)
                .collect();
            return Ok(TrackerImportPage {
                items,
                page,
                per_page,
                total_count: None,
                total_pages: None,
                has_next_page,
            });
        }
        if !has_next_page {
            return Ok(TrackerImportPage {
                items: Vec::new(),
                page,
                per_page,
                total_count: None,
                total_pages: None,
                has_next_page: false,
            });
        }
        let Some(cursor) = end_cursor.filter(|c| !c.is_empty()) else {
            return Ok(TrackerImportPage {
                items: Vec::new(),
                page,
                per_page,
                total_count: None,
                total_pages: None,
                has_next_page: false,
            });
        };
        after = Some(cursor);
        current_page += 1;
    }
}

/// Fetches issues from Linear's GraphQL API (`https://api.linear.app/graphql`) filtered by
/// optional team key (e.g. `ENG`).
pub fn fetch_linear_issues(
    team_key: Option<&str>,
    limit: usize,
) -> Result<Vec<WorkbenchImportedTask>, CommandError> {
    fetch_linear_issues_page(team_key, 1, limit.min(u32::MAX as usize) as u32).map(|p| p.items)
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
/// plus `(has_next_page, end_cursor)`.
pub fn parse_linear_issues_page_response(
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
    let conn = parsed.data.map(|d| d.issues);
    let has_next_page = conn
        .as_ref()
        .and_then(|c| c.page_info.as_ref())
        .is_some_and(|p| p.has_next_page);
    let end_cursor = conn
        .as_ref()
        .and_then(|c| c.page_info.as_ref())
        .and_then(|p| p.end_cursor.clone());
    let nodes = conn.map(|c| c.nodes).unwrap_or_default();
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
    Ok((issues, has_next_page, end_cursor))
}

/// Parses a Linear GraphQL `issues` response into normalized [`TrackerIssue`] entries.
pub fn parse_linear_issues_response(bytes: &[u8]) -> Result<Vec<TrackerIssue>, CommandError> {
    parse_linear_issues_page_response(bytes).map(|(issues, _, _)| issues)
}

// ---------------------------------------------------------------------------
// Jira REST v3 Client & Parser
// ---------------------------------------------------------------------------

/// Fetches one page of issues from Jira Cloud REST v3 (`/rest/api/3/search/jql`) with SSRF validation.
pub fn fetch_jira_issues_page(
    site_base_url: &str,
    jql: &str,
    email: Option<&str>,
    page: u32,
    per_page: u32,
) -> Result<TrackerImportPage, CommandError> {
    let base = validate_https_api_base(site_base_url)?;
    let host = base.host_str().unwrap_or("jira").to_string();
    let token =
        lookup_forge_token(JIRA_KEYCHAIN_SERVICE, &host, &["JIRA_API_TOKEN"]).ok_or_else(|| {
            CommandError::from(format!(
                "Jira import for {host} requires a token in Keychain or JIRA_API_TOKEN"
            ))
        })?;

    let mut search_url = base.clone();
    search_url.set_path("/rest/api/3/search/jql");
    let page = clamp_page(Some(page));
    let per_page = clamp_per_page(Some(per_page), DEFAULT_PER_PAGE);
    let start_at = u64::from(page.saturating_sub(1)) * u64::from(per_page);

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

    let payload = serde_json::json!({
        "jql": jql,
        "startAt": start_at,
        "maxResults": per_page,
        "fields": ["summary", "description", "status", "priority", "labels", "assignee", "updated"]
    });
    let headers = [("Authorization", auth_header.as_str(), true)];
    let resp = forge_http_request(Method::POST, search_url, &headers, Some(&payload))?;
    if !(200..300).contains(&resp.status) {
        return Err(CommandError::from(format!(
            "Jira REST v3 search returned HTTP {}",
            resp.status
        )));
    }
    let (issues, total_count, total_pages, has_next_page) = parse_jira_search_page_response(
        &resp.body,
        base.as_str().trim_end_matches('/'),
        page,
        per_page,
    )?;
    let items = issues
        .iter()
        .map(map_tracker_issue_to_workbench_task)
        .collect();
    Ok(TrackerImportPage {
        items,
        page,
        per_page,
        total_count,
        total_pages,
        has_next_page,
    })
}

/// Fetches issues from Jira Cloud REST v3 (`/rest/api/3/search/jql`) with SSRF validation.
pub fn fetch_jira_issues(
    site_base_url: &str,
    jql: &str,
    email: Option<&str>,
    limit: usize,
) -> Result<Vec<WorkbenchImportedTask>, CommandError> {
    fetch_jira_issues_page(
        site_base_url,
        jql,
        email,
        1,
        limit.min(u32::MAX as usize) as u32,
    )
    .map(|p| p.items)
}

#[derive(Debug, Deserialize)]
struct JiraSearchResp {
    #[serde(default)]
    issues: Vec<JiraIssueRaw>,
    #[serde(default)]
    total: Option<u64>,
    #[serde(rename = "isLast", default)]
    is_last: Option<bool>,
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

/// Parsed Jira REST v3 search page: `(issues, total_count, total_pages, has_next_page)`.
pub type JiraSearchPageTuple = (Vec<TrackerIssue>, Option<u64>, Option<u64>, bool);

/// Parses a Jira REST v3 search response with pagination metadata (`total`, `total_pages`, `has_next_page`).
pub fn parse_jira_search_page_response(
    bytes: &[u8],
    site_base_url: &str,
    page: u32,
    per_page: u32,
) -> Result<JiraSearchPageTuple, CommandError> {
    let parsed: JiraSearchResp = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Jira REST v3 JSON: {e}")))?;
    let base = site_base_url.trim_end_matches('/');
    let total_count = parsed.total;
    let total_pages = compute_total_pages(total_count, per_page);
    let issues: Vec<TrackerIssue> = parsed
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
    let has_next_page = if let Some(is_last) = parsed.is_last {
        !is_last
    } else if let Some(tp) = total_pages {
        u64::from(page) < tp
    } else {
        issues.len() >= per_page as usize
    };
    Ok((issues, total_count, total_pages, has_next_page))
}

/// Parses a Jira REST v3 search response (including Atlassian Document Format descriptions).
pub fn parse_jira_search_response(
    bytes: &[u8],
    site_base_url: &str,
) -> Result<Vec<TrackerIssue>, CommandError> {
    parse_jira_search_page_response(bytes, site_base_url, 1, DEFAULT_PER_PAGE)
        .map(|(issues, _, _, _)| issues)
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
    fn parses_linear_and_jira_pagination_metadata() {
        let linear_json = br#"{
            "data": {
                "issues": {
                    "nodes": [],
                    "pageInfo": {"hasNextPage": true, "endCursor": "cursor-42"}
                }
            }
        }"#;
        let (_, has_next, cursor) = parse_linear_issues_page_response(linear_json).unwrap();
        assert!(has_next);
        assert_eq!(cursor.as_deref(), Some("cursor-42"));

        let jira_json = br#"{
            "total": 125,
            "isLast": false,
            "issues": []
        }"#;
        let (_, total_count, total_pages, jira_next) =
            parse_jira_search_page_response(jira_json, "https://acme.atlassian.net", 1, 50)
                .unwrap();
        assert_eq!(total_count, Some(125));
        assert_eq!(total_pages, Some(3));
        assert!(jira_next);

        let jira_last = br#"{"total": 125, "isLast": true, "issues": []}"#;
        let (_, _, _, jira_last_next) =
            parse_jira_search_page_response(jira_last, "https://acme.atlassian.net", 3, 50)
                .unwrap();
        assert!(!jira_last_next);
    }
}
