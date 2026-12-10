//! External issue tracker importers (**Linear GraphQL** & **Jira REST v3**) mapped into
//! Waylode's workbench task-board **schema 17** (`work_items` + `work_issue_sync` + `work_outbox`).
//!
//! Safety guarantees:
//! - Every outbound request passes [`validate_https_api_base`] (HTTPS only, SSRF blocked).
//! - Outbox seeds always start with `confirmed: false`, canonical JSON payload, deterministic
//!   SHA-256 `payload_digest`, and `idempotency_key` matching `dc-store/src/workbench/queue_outbox.sql`.

use super::{forge_http_request, lookup_forge_token, validate_https_api_base};
use crate::ipc_error::CommandError;
use crate::task_source::{sanitize_external_text, validate_safe_https_url};
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const LINEAR_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.tracker.linear";
pub const JIRA_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.tracker.jira";
const LINEAR_API_URL: &str = "https://api.linear.app/graphql";
const MAX_TRACKER_KEY_CHARS: usize = 64;
const MAX_TRACKER_TITLE_CHARS: usize = 240;
const MAX_TRACKER_DESCRIPTION_CHARS: usize = 16 * 1024;
const MAX_TRACKER_LABEL_CHARS: usize = 64;
const MAX_TRACKER_ASSIGNEE_CHARS: usize = 128;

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
    let key = sanitize_external_text(&issue.key, false, MAX_TRACKER_KEY_CHARS);
    let title = sanitize_external_text(&issue.title, false, MAX_TRACKER_TITLE_CHARS);
    let description =
        sanitize_external_text(&issue.description, true, MAX_TRACKER_DESCRIPTION_CHARS);
    let external_url = validate_safe_https_url(&issue.url).unwrap_or_default();
    let mut labels: Vec<String> = issue
        .labels
        .iter()
        .map(|l| sanitize_external_text(l, false, MAX_TRACKER_LABEL_CHARS))
        .filter(|l| !l.is_empty())
        .collect();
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
        "title": title,
        "body": description,
        "labels": labels,
    });
    let canonical_str = canonical_payload.to_string();
    let payload_digest = sha256_hex(canonical_str.as_bytes());
    let key_slug = sanitize_id_slug(&key);
    let tracker_slug = match issue.tracker {
        TrackerKind::Linear => "linear",
        TrackerKind::Jira => "jira",
    };
    let id = format!("ext-{tracker_slug}-{key_slug}");
    let idempotency_key = format!("tracker:{tracker_slug}:{key}:{}", &payload_digest[..16]);

    WorkbenchImportedTask {
        id,
        title: format!("[{key}] {title}"),
        description,
        status,
        priority,
        labels,
        source_tracker: issue.tracker,
        external_key: key,
        external_id: issue.external_id.clone(),
        external_url,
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

/// Fetches issues from Linear's GraphQL API (`https://api.linear.app/graphql`) filtered by
/// optional team key (e.g. `ENG`).
pub fn fetch_linear_issues(
    team_key: Option<&str>,
    limit: usize,
) -> Result<Vec<WorkbenchImportedTask>, CommandError> {
    let token = lookup_forge_token(
        LINEAR_KEYCHAIN_SERVICE,
        "linear",
        &["LINEAR_API_KEY"],
        false,
    )
    .ok_or_else(|| {
        CommandError::from(
            "Linear import requires a token in Keychain or LINEAR_API_KEY environment variable",
        )
    })?;
    let url = validate_https_api_base(LINEAR_API_URL)?;
    let cap = limit.clamp(1, 50);

    let (query, variables) = if let Some(team) = team_key.map(str::trim).filter(|t| !t.is_empty()) {
        (
            "query WaylodeLinearIssues($team: String!, $first: Int!) { \
               issues(first: $first, filter: { team: { key: { eq: $team } } }) { \
                 nodes { id identifier title description priorityLabel url updatedAt \
                   state { name type } assignee { name } labels { nodes { name } } } \
               } \
             }",
            serde_json::json!({ "team": team, "first": cap }),
        )
    } else {
        (
            "query WaylodeLinearIssues($first: Int!) { \
               issues(first: $first) { \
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
    let issues = parse_linear_issues_response(&resp.body)?;
    Ok(issues
        .iter()
        .map(map_tracker_issue_to_workbench_task)
        .collect())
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
struct LinearIssueConnection {
    #[serde(default)]
    nodes: Vec<LinearIssueNode>,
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

/// Parses a Linear GraphQL `issues` response into normalized [`TrackerIssue`] entries.
pub fn parse_linear_issues_response(bytes: &[u8]) -> Result<Vec<TrackerIssue>, CommandError> {
    let parsed: LinearGraphQlResp = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Linear GraphQL response: {e}")))?;
    if !parsed.errors.is_empty() {
        let joined: Vec<&str> = parsed.errors.iter().map(|e| e.message.as_str()).collect();
        return Err(CommandError::from(format!(
            "Linear GraphQL error: {}",
            joined.join("; ")
        )));
    }
    let nodes = parsed.data.map(|d| d.issues.nodes).unwrap_or_default();
    Ok(nodes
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
            let key = sanitize_external_text(&n.identifier, false, MAX_TRACKER_KEY_CHARS);
            let title = sanitize_external_text(&n.title, false, MAX_TRACKER_TITLE_CHARS);
            let description = sanitize_external_text(
                n.description.as_deref().unwrap_or_default(),
                true,
                MAX_TRACKER_DESCRIPTION_CHARS,
            );
            let labels = n
                .labels
                .map(|l| {
                    l.nodes
                        .into_iter()
                        .map(|x| sanitize_external_text(&x.name, false, MAX_TRACKER_LABEL_CHARS))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let assignee = n
                .assignee
                .map(|a| sanitize_external_text(&a.name, false, MAX_TRACKER_ASSIGNEE_CHARS))
                .filter(|s| !s.is_empty());
            let url = validate_safe_https_url(&n.url).unwrap_or_default();
            TrackerIssue {
                tracker: TrackerKind::Linear,
                external_id: n.id,
                key,
                title,
                description,
                status_raw,
                priority_raw: n.priority_label,
                labels,
                assignee,
                url,
                updated_at: n.updated_at,
            }
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Jira REST v3 Client & Parser
// ---------------------------------------------------------------------------

/// Fetches issues from Jira Cloud REST v3 (`/rest/api/3/search/jql`) with SSRF validation.
pub fn fetch_jira_issues(
    site_base_url: &str,
    jql: &str,
    email: Option<&str>,
    limit: usize,
) -> Result<Vec<WorkbenchImportedTask>, CommandError> {
    let base = validate_https_api_base(site_base_url)?;
    let host = base.host_str().unwrap_or("jira").to_string();
    let token = lookup_forge_token(JIRA_KEYCHAIN_SERVICE, &host, &["JIRA_API_TOKEN"], false)
        .ok_or_else(|| {
            CommandError::from(format!(
                "Jira import for {host} requires a token in Keychain or JIRA_API_TOKEN"
            ))
        })?;

    let mut search_url = base.clone();
    search_url.set_path("/rest/api/3/search/jql");
    let cap = limit.clamp(1, 50);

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
        "maxResults": cap,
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
    let issues = parse_jira_search_response(&resp.body, base.as_str().trim_end_matches('/'))?;
    Ok(issues
        .iter()
        .map(map_tracker_issue_to_workbench_task)
        .collect())
}

#[derive(Debug, Deserialize)]
struct JiraSearchResp {
    #[serde(default)]
    issues: Vec<JiraIssueRaw>,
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

/// Parses a Jira REST v3 search response (including Atlassian Document Format descriptions).
pub fn parse_jira_search_response(
    bytes: &[u8],
    site_base_url: &str,
) -> Result<Vec<TrackerIssue>, CommandError> {
    let parsed: JiraSearchResp = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Jira REST v3 JSON: {e}")))?;
    let base = site_base_url.trim_end_matches('/');
    Ok(parsed
        .issues
        .into_iter()
        .map(|issue| {
            let raw_description = issue
                .fields
                .description
                .as_ref()
                .map(extract_jira_adf_text)
                .unwrap_or_default();
            let key = sanitize_external_text(&issue.key, false, MAX_TRACKER_KEY_CHARS);
            let title =
                sanitize_external_text(&issue.fields.summary, false, MAX_TRACKER_TITLE_CHARS);
            let description =
                sanitize_external_text(&raw_description, true, MAX_TRACKER_DESCRIPTION_CHARS);
            let labels = issue
                .fields
                .labels
                .into_iter()
                .map(|l| sanitize_external_text(&l, false, MAX_TRACKER_LABEL_CHARS))
                .filter(|s| !s.is_empty())
                .collect();
            let assignee = issue
                .fields
                .assignee
                .and_then(|a| {
                    if !a.display_name.is_empty() {
                        Some(a.display_name)
                    } else if !a.name.is_empty() {
                        Some(a.name)
                    } else {
                        None
                    }
                })
                .map(|name| sanitize_external_text(&name, false, MAX_TRACKER_ASSIGNEE_CHARS))
                .filter(|s| !s.is_empty());
            let raw_url = format!("{base}/browse/{key}");
            let url = validate_safe_https_url(&raw_url).unwrap_or_default();
            TrackerIssue {
                tracker: TrackerKind::Jira,
                external_id: issue.id,
                key,
                title,
                description,
                status_raw: issue.fields.status.map(|s| s.name).unwrap_or_default(),
                priority_raw: issue.fields.priority.map(|p| p.name).unwrap_or_default(),
                labels,
                assignee,
                url,
                updated_at: issue.fields.updated,
            }
        })
        .collect())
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
    fn sanitizes_bidi_control_chars_secrets_and_unsafe_urls_across_trackers() {
        let fake_secret = format!("{}{}", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz");

        let linear_json = serde_json::json!({
            "data": {
                "issues": {
                    "nodes": [{
                        "id": "lin-uuid-2",
                        "identifier": "ENG-99\u{202E}",
                        "title": format!("Fix\u{0007} auth {fake_secret}"),
                        "description": format!("Line 1\nLine 2\u{202E} {fake_secret}"),
                        "priorityLabel": "High",
                        "url": "javascript:alert(1)",
                        "updatedAt": "2026-03-01T12:00:00Z",
                        "state": {"name": "Todo", "type": "unstarted"},
                        "assignee": {"name": "Ada\u{200B} Lovelace"},
                        "labels": {"nodes": [{"name": "sec\u{202E}urity"}]}
                    }]
                }
            }
        });
        let linear_issues =
            parse_linear_issues_response(linear_json.to_string().as_bytes()).unwrap();
        assert_eq!(linear_issues.len(), 1);
        let li = &linear_issues[0];
        assert_eq!(li.key, "ENG-99");
        assert!(!li.title.contains('\u{0007}'));
        assert!(!li.title.contains(&fake_secret));
        assert!(!li.description.contains('\u{202E}'));
        assert!(!li.description.contains(&fake_secret));
        assert!(li.description.contains('\n'));
        assert_eq!(li.assignee.as_deref(), Some("Ada Lovelace"));
        assert_eq!(li.labels, vec!["security"]);
        assert_eq!(li.url, "");

        let linear_task = map_tracker_issue_to_workbench_task(li);
        assert_eq!(linear_task.external_url, "");
        assert!(!linear_task.title.contains(&fake_secret));
        assert!(!linear_task
            .outbox_seed
            .canonical_payload
            .to_string()
            .contains(&fake_secret));

        // Jira parser with unsafe site base URL and dirty fields.
        let jira_json = serde_json::json!({
            "issues": [{
                "id": "10099",
                "key": "SEC-1\u{202E}",
                "fields": {
                    "summary": format!("Rotate\u{001B} {fake_secret}"),
                    "description": format!("Secret: {fake_secret}"),
                    "status": {"name": "Open"},
                    "priority": {"name": "High"},
                    "labels": ["p0\u{200F}"],
                    "assignee": {"displayName": "Grace\u{202E}"},
                    "updated": "2026-03-02T09:00:00Z"
                }
            }]
        });
        let jira_issues =
            parse_jira_search_response(jira_json.to_string().as_bytes(), "http://127.0.0.1:8080")
                .unwrap();
        assert_eq!(jira_issues[0].key, "SEC-1");
        assert!(!jira_issues[0].title.contains(&fake_secret));
        assert!(!jira_issues[0].description.contains(&fake_secret));
        assert_eq!(jira_issues[0].labels, vec!["p0"]);
        assert_eq!(jira_issues[0].assignee.as_deref(), Some("Grace"));
        assert_eq!(jira_issues[0].url, "");

        // Direct map_tracker_issue_to_workbench_task also sanitizes & strips unsafe URLs.
        let raw_issue = TrackerIssue {
            tracker: TrackerKind::Linear,
            external_id: "raw-1".to_string(),
            key: "RAW-1\u{202E}".to_string(),
            title: format!("Raw {fake_secret}"),
            description: format!("Desc \u{202E} {fake_secret}"),
            status_raw: "open".to_string(),
            priority_raw: "high".to_string(),
            labels: vec!["lbl\u{202E}".to_string()],
            assignee: Some("User\u{202E}".to_string()),
            url: "https://metadata.corp.internal/issue/1".to_string(),
            updated_at: "2026-03-02T09:00:00Z".to_string(),
        };
        let mapped = map_tracker_issue_to_workbench_task(&raw_issue);
        assert_eq!(mapped.external_key, "RAW-1");
        assert_eq!(mapped.external_url, "");
        assert!(!mapped.title.contains(&fake_secret));
        assert!(!mapped.description.contains(&fake_secret));
        assert!(mapped.labels.contains(&"lbl".to_string()));
    }
}
