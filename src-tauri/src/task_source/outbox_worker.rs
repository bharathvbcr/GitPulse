//! Background durable outbox delivery worker for external issue trackers
//! (GitHub Issues, Jira, Linear, Trello).
//!
//! Safety invariants:
//! - Only delivers `work_outbox` entries with `state = 'pending'` and `confirmed = 1`.
//! - Every outbound HTTP request URL passes [`validate_safe_https_url`] (SSRF-safe HTTPS only).
//! - API tokens are read from OS Keychain (`lookup_forge_token`) and never logged or persisted.
//! - Retryable transport errors return entries to `pending` via `outbox.fail(retryable: true)`
//!   with exponential backoff (`next_attempt_at`).

use super::{load_external_sources_config, trello::build_trello_auth_header, validate_safe_https_url};
use crate::github::forge::{
    forge_http_request, lookup_forge_token,
    trackers::{JIRA_KEYCHAIN_SERVICE, LINEAR_KEYCHAIN_SERVICE},
};
use crate::task_source::trello::TRELLO_KEYCHAIN_SERVICE;
use crate::workbench::WorkbenchState;
use base64::Engine;
use http::Method;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use url::Url;

const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(5);
const DRAIN_BATCH_LIMIT: usize = 25;
const LINEAR_GRAPHQL_URL: &str = "https://api.linear.app/graphql";

#[derive(Debug, Clone, PartialEq)]
pub enum OutboxDeliveryOutcome {
    Delivered {
        external_id: String,
        issue_url: Option<String>,
        remote: Value,
    },
    Failed {
        message: String,
        retryable: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainSummary {
    pub inspected: usize,
    pub delivered: usize,
    pub failed: usize,
    pub skipped: usize,
}

/// Abstracts outbound tracker mutations so the worker state machine can be
/// tested deterministically without live network requests.
pub trait TrackerOutboxTransport: Send + Sync {
    fn deliver_non_github(
        &self,
        entry: &Value,
        config_dir: Option<&Path>,
    ) -> OutboxDeliveryOutcome;
}

pub struct LiveTrackerOutboxTransport;

impl TrackerOutboxTransport for LiveTrackerOutboxTransport {
    fn deliver_non_github(
        &self,
        entry: &Value,
        config_dir: Option<&Path>,
    ) -> OutboxDeliveryOutcome {
        let source_kind = entry["source_kind"].as_str().unwrap_or("github");
        match source_kind {
            "jira" => deliver_jira_entry(entry, config_dir),
            "linear" => deliver_linear_entry(entry),
            "trello" => deliver_trello_entry(entry, config_dir),
            other => OutboxDeliveryOutcome::Failed {
                message: format!("Unsupported outbox source_kind '{other}'"),
                retryable: false,
            },
        }
    }
}

fn is_retryable_status(status: u16) -> bool {
    status == 429 || status >= 500
}

fn remote_snapshot_from_entry(entry: &Value, desired_state: &str) -> Value {
    let payload = &entry["payload"];
    json!({
        "title": payload["title"].as_str().unwrap_or_default(),
        "body": payload["body"].as_str().unwrap_or_default(),
        "state": desired_state,
        "labels": payload["labels"].as_array().cloned().unwrap_or_default(),
    })
}

fn deliver_jira_entry(entry: &Value, config_dir: Option<&Path>) -> OutboxDeliveryOutcome {
    let external_id = match entry["external_id"].as_str().map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => {
            return OutboxDeliveryOutcome::Failed {
                message: "Jira outbox entry is missing external_id".into(),
                retryable: false,
            };
        }
    };
    let desired_state = entry["payload"]["state"].as_str().unwrap_or("open");
    let cfg = match load_external_sources_config(config_dir) {
        Ok(Some(file)) => match file.jira {
            Some(j) => j,
            None => {
                return OutboxDeliveryOutcome::Failed {
                    message: "Jira source is not configured in external-sources.json".into(),
                    retryable: false,
                };
            }
        },
        Ok(None) => {
            return OutboxDeliveryOutcome::Failed {
                message: "external-sources.json not found for Jira delivery".into(),
                retryable: false,
            };
        }
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };

    let clean_base = match validate_safe_https_url(&cfg.base_url) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };
    let token = match lookup_forge_token(JIRA_KEYCHAIN_SERVICE, "default", &["WAYLODE_JIRA_TOKEN"]) {
        Some(t) => t,
        None => {
            return OutboxDeliveryOutcome::Failed {
                message: "Jira API token not found in OS Keychain".into(),
                retryable: false,
            };
        }
    };
    let auth_header = match cfg.email.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(email) => {
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{email}:{}", token.as_str()));
            format!("Basic {encoded}")
        }
        None => format!("Bearer {}", token.as_str()),
    };

    let transitions_url_str = format!(
        "{}/rest/api/3/issue/{}/transitions",
        clean_base.trim_end_matches('/'),
        external_id
    );
    let safe_url_str = match validate_safe_https_url(&transitions_url_str) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };
    let url = match Url::parse(&safe_url_str) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: format!("Invalid Jira transitions URL: {err}"),
                retryable: false,
            };
        }
    };

    let headers = [("Authorization", auth_header.as_str(), true)];
    let list_resp = match forge_http_request(Method::GET, url.clone(), &headers, None) {
        Ok(r) => r,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.into_message(),
                retryable: true,
            };
        }
    };
    if list_resp.status >= 400 {
        return OutboxDeliveryOutcome::Failed {
            message: format!("Jira transitions lookup failed with HTTP {}", list_resp.status),
            retryable: is_retryable_status(list_resp.status),
        };
    }

    let parsed: Value = serde_json::from_slice(&list_resp.body).unwrap_or(Value::Null);
    let transitions = parsed["transitions"].as_array().cloned().unwrap_or_default();
    let target_id = transitions.iter().find_map(|t| {
        let name = t["name"].as_str().unwrap_or_default().to_ascii_lowercase();
        let cat = t["to"]["statusCategory"]["key"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let matches = if desired_state == "closed" {
            cat == "done"
                || name.contains("done")
                || name.contains("close")
                || name.contains("resolve")
        } else {
            cat == "new"
                || cat == "indeterminate"
                || name.contains("reopen")
                || name.contains("to do")
                || name.contains("open")
                || name.contains("progress")
        };
        if matches {
            t["id"].as_str().map(ToOwned::to_owned)
        } else {
            None
        }
    });

    let Some(transition_id) = target_id else {
        return OutboxDeliveryOutcome::Failed {
            message: format!(
                "No matching Jira transition found for state '{desired_state}' on {external_id}"
            ),
            retryable: false,
        };
    };

    let post_body = json!({ "transition": { "id": transition_id } });
    let post_resp = match forge_http_request(Method::POST, url, &headers, Some(&post_body)) {
        Ok(r) => r,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.into_message(),
                retryable: true,
            };
        }
    };
    if post_resp.status >= 400 {
        return OutboxDeliveryOutcome::Failed {
            message: format!("Jira transition POST failed with HTTP {}", post_resp.status),
            retryable: is_retryable_status(post_resp.status),
        };
    }

    let browse_url = format!("{}/browse/{}", clean_base.trim_end_matches('/'), external_id);
    OutboxDeliveryOutcome::Delivered {
        external_id,
        issue_url: Some(browse_url),
        remote: remote_snapshot_from_entry(entry, desired_state),
    }
}

fn deliver_linear_entry(entry: &Value) -> OutboxDeliveryOutcome {
    let external_id = match entry["external_id"].as_str().map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => {
            return OutboxDeliveryOutcome::Failed {
                message: "Linear outbox entry is missing external_id".into(),
                retryable: false,
            };
        }
    };
    let desired_state = entry["payload"]["state"].as_str().unwrap_or("open");
    let token = match lookup_forge_token(
        LINEAR_KEYCHAIN_SERVICE,
        "default",
        &["WAYLODE_LINEAR_TOKEN"],
    ) {
        Some(t) => t,
        None => {
            return OutboxDeliveryOutcome::Failed {
                message: "Linear API token not found in OS Keychain".into(),
                retryable: false,
            };
        }
    };
    let safe_url_str = match validate_safe_https_url(LINEAR_GRAPHQL_URL) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };
    let url = match Url::parse(&safe_url_str) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: format!("Invalid Linear GraphQL URL: {err}"),
                retryable: false,
            };
        }
    };
    let headers = [("Authorization", token.as_str(), true)];

    let lookup_body = json!({
        "query": "query($id: String!) { issue(id: $id) { id url team { states { nodes { id name type } } } } }",
        "variables": { "id": external_id },
    });
    let lookup_resp =
        match forge_http_request(Method::POST, url.clone(), &headers, Some(&lookup_body)) {
            Ok(r) => r,
            Err(err) => {
                return OutboxDeliveryOutcome::Failed {
                    message: err.into_message(),
                    retryable: true,
                };
            }
        };
    if lookup_resp.status >= 400 {
        return OutboxDeliveryOutcome::Failed {
            message: format!("Linear issue lookup failed with HTTP {}", lookup_resp.status),
            retryable: is_retryable_status(lookup_resp.status),
        };
    }

    let parsed: Value = serde_json::from_slice(&lookup_resp.body).unwrap_or(Value::Null);
    let issue_node = &parsed["data"]["issue"];
    let issue_uuid = issue_node["id"]
        .as_str()
        .unwrap_or(external_id.as_str())
        .to_string();
    let issue_url = issue_node["url"].as_str().map(ToOwned::to_owned);
    let states = issue_node["team"]["states"]["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    let target_state_id = states.iter().find_map(|s| {
        let stype = s["type"].as_str().unwrap_or_default().to_ascii_lowercase();
        let matches = if desired_state == "closed" {
            stype == "completed"
        } else {
            stype == "unstarted" || stype == "started" || stype == "backlog"
        };
        if matches {
            s["id"].as_str().map(ToOwned::to_owned)
        } else {
            None
        }
    });

    let Some(state_id) = target_state_id else {
        return OutboxDeliveryOutcome::Failed {
            message: format!(
                "No matching Linear workflow state found for '{desired_state}' on {external_id}"
            ),
            retryable: false,
        };
    };

    let mutate_body = json!({
        "query": "mutation($id: String!, $stateId: String!) { issueUpdate(id: $id, input: { stateId: $stateId }) { success issue { id url } } }",
        "variables": { "id": issue_uuid, "stateId": state_id },
    });
    let mutate_resp = match forge_http_request(Method::POST, url, &headers, Some(&mutate_body)) {
        Ok(r) => r,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.into_message(),
                retryable: true,
            };
        }
    };
    if mutate_resp.status >= 400 {
        return OutboxDeliveryOutcome::Failed {
            message: format!("Linear issueUpdate failed with HTTP {}", mutate_resp.status),
            retryable: is_retryable_status(mutate_resp.status),
        };
    }
    let mutate_json: Value = serde_json::from_slice(&mutate_resp.body).unwrap_or(Value::Null);
    if mutate_json["data"]["issueUpdate"]["success"].as_bool() != Some(true) {
        return OutboxDeliveryOutcome::Failed {
            message: "Linear issueUpdate returned success=false".into(),
            retryable: false,
        };
    }

    OutboxDeliveryOutcome::Delivered {
        external_id,
        issue_url,
        remote: remote_snapshot_from_entry(entry, desired_state),
    }
}

fn deliver_trello_entry(entry: &Value, config_dir: Option<&Path>) -> OutboxDeliveryOutcome {
    let external_id = match entry["external_id"].as_str().map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => {
            return OutboxDeliveryOutcome::Failed {
                message: "Trello outbox entry is missing external_id".into(),
                retryable: false,
            };
        }
    };
    let desired_state = entry["payload"]["state"].as_str().unwrap_or("open");
    let api_base = load_external_sources_config(config_dir)
        .ok()
        .flatten()
        .and_then(|c| c.trello)
        .and_then(|t| t.api_base_url)
        .unwrap_or_else(|| "https://api.trello.com".to_string());
    let clean_base = match validate_safe_https_url(&api_base) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };
    let token = match lookup_forge_token(
        TRELLO_KEYCHAIN_SERVICE,
        "default",
        &["WAYLODE_TRELLO_TOKEN"],
    ) {
        Some(t) => t,
        None => {
            return OutboxDeliveryOutcome::Failed {
                message: "Trello API token not found in OS Keychain".into(),
                retryable: false,
            };
        }
    };
    let auth_header = match build_trello_auth_header(token.as_str()) {
        Ok(h) => h,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };

    let card_url_str = format!(
        "{}/1/cards/{}",
        clean_base.trim_end_matches('/'),
        external_id
    );
    let safe_url_str = match validate_safe_https_url(&card_url_str) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.to_string(),
                retryable: false,
            };
        }
    };
    let url = match Url::parse(&safe_url_str) {
        Ok(u) => u,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: format!("Invalid Trello card URL: {err}"),
                retryable: false,
            };
        }
    };

    let headers = [("Authorization", auth_header.as_str(), true)];
    let put_body = json!({ "closed": desired_state == "closed" });
    let resp = match forge_http_request(Method::PUT, url, &headers, Some(&put_body)) {
        Ok(r) => r,
        Err(err) => {
            return OutboxDeliveryOutcome::Failed {
                message: err.into_message(),
                retryable: true,
            };
        }
    };
    if resp.status >= 400 {
        return OutboxDeliveryOutcome::Failed {
            message: format!("Trello card update failed with HTTP {}", resp.status),
            retryable: is_retryable_status(resp.status),
        };
    }

    let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    let card_url = parsed["shortUrl"]
        .as_str()
        .or_else(|| parsed["url"].as_str())
        .map(ToOwned::to_owned);

    OutboxDeliveryOutcome::Delivered {
        external_id,
        issue_url: card_url,
        remote: remote_snapshot_from_entry(entry, desired_state),
    }
}

fn worker_request_id(outbox_id: &str, revision: i64, step: &str) -> String {
    let prefix: String = outbox_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect();
    format!("worker-{prefix}-r{revision}-{step}")
}

/// Drains one batch of due, explicitly confirmed `work_outbox` entries.
pub fn drain_due_outbox_once(
    state: &WorkbenchState,
    config_dir: Option<&Path>,
    repo_path: Option<&str>,
    transport: &dyn TrackerOutboxTransport,
) -> DrainSummary {
    let mut summary = DrainSummary::default();
    let list_resp = match state.query_store(
        "outbox.list",
        &json!({
            "state": "pending",
            "due_only": true,
            "limit": DRAIN_BATCH_LIMIT,
        }),
    ) {
        Ok(v) => v,
        Err(err) => {
            log::debug!(target: "task_source::outbox_worker", "outbox.list skipped: {}", err.message);
            return summary;
        }
    };
    let items = list_resp["items"].as_array().cloned().unwrap_or_default();

    for entry in items {
        summary.inspected += 1;
        let Some(id) = entry["id"].as_str() else {
            summary.skipped += 1;
            continue;
        };
        if entry["confirmed"].as_bool() != Some(true) {
            summary.skipped += 1;
            continue;
        }
        let revision = entry["revision"].as_i64().unwrap_or(1);
        let source_kind = entry["source_kind"].as_str().unwrap_or("github");

        if source_kind == "github" {
            let Some(rp) = repo_path.filter(|s| !s.trim().is_empty()) else {
                summary.skipped += 1;
                continue;
            };
            let req = json!({
                "id": id,
                "repo_path": rp,
                "request_id": worker_request_id(id, revision, "gh"),
            });
            match state.deliver_github_outbox(&req.to_string()) {
                Ok(resp) if resp["item"]["state"] == "delivered" => summary.delivered += 1,
                Ok(_) => summary.failed += 1,
                Err(err) => {
                    log::warn!(
                        target: "task_source::outbox_worker",
                        "GitHub outbox delivery error for {id}: {}",
                        err.message
                    );
                    summary.failed += 1;
                }
            }
            continue;
        }

        // Non-GitHub tracker delivery: claim -> deliver -> complete/fail.
        let claim_resp = match state.query_store(
            "outbox.claim",
            &json!({
                "id": id,
                "request_id": worker_request_id(id, revision, "claim"),
                "expected_revision": revision,
            }),
        ) {
            Ok(v) => v,
            Err(err) => {
                log::warn!(
                    target: "task_source::outbox_worker",
                    "outbox.claim failed for {id}: {}",
                    err.message
                );
                summary.skipped += 1;
                continue;
            }
        };
        let claim_rev = claim_resp["item"]["revision"].as_i64().unwrap_or(revision + 1);

        match transport.deliver_non_github(&entry, config_dir) {
            OutboxDeliveryOutcome::Delivered {
                external_id,
                issue_url,
                remote,
            } => {
                let complete_res = state.query_store(
                    "outbox.complete",
                    &json!({
                        "id": id,
                        "request_id": worker_request_id(id, claim_rev, "complete"),
                        "expected_revision": claim_rev,
                        "external_id": external_id,
                        "issue_url": issue_url,
                        "remote": remote,
                    }),
                );
                if complete_res.is_ok() {
                    summary.delivered += 1;
                } else {
                    summary.failed += 1;
                }
            }
            OutboxDeliveryOutcome::Failed { message, retryable } => {
                let _ = state.query_store(
                    "outbox.fail",
                    &json!({
                        "id": id,
                        "request_id": worker_request_id(id, claim_rev, "fail"),
                        "expected_revision": claim_rev,
                        "error": message,
                        "retryable": retryable,
                    }),
                );
                summary.failed += 1;
            }
        }
    }

    summary
}

#[derive(Default)]
struct WorkerControl {
    stop: bool,
    woken: bool,
    active_repo: Option<String>,
}

/// Handle to the background outbox delivery worker managed in Tauri app state.
#[derive(Clone)]
pub struct OutboxWorkerHandle {
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
}

impl OutboxWorkerHandle {
    pub fn start(state: WorkbenchState, config_dir: Option<PathBuf>) -> Self {
        let control = Arc::new((Mutex::new(WorkerControl::default()), Condvar::new()));
        let thread_control = Arc::clone(&control);
        let _ = std::thread::Builder::new()
            .name("task-source-outbox-worker".into())
            .spawn(move || {
                let transport = LiveTrackerOutboxTransport;
                loop {
                    let repo_path = {
                        let (lock, cvar) = &*thread_control;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if !guard.woken && !guard.stop {
                            let (next_guard, _) = cvar
                                .wait_timeout(guard, WORKER_POLL_INTERVAL)
                                .unwrap_or_else(|e| e.into_inner());
                            guard = next_guard;
                        }
                        if guard.stop {
                            break;
                        }
                        guard.woken = false;
                        guard.active_repo.clone()
                    };

                    if matches!(state.ensure_existing_profile_upgraded(), Ok(true)) {
                        let _ = drain_due_outbox_once(
                            &state,
                            config_dir.as_deref(),
                            repo_path.as_deref(),
                            &transport,
                        );
                    }
                }
            });
        Self { control }
    }

    pub fn wake(&self, repo_path: Option<String>) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rp) = repo_path.filter(|s| !s.trim().is_empty()) {
            guard.active_repo = Some(rp);
        }
        guard.woken = true;
        cvar.notify_one();
    }

    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.stop = true;
        cvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct MockOutboxTransport {
        outcomes: StdMutex<Vec<OutboxDeliveryOutcome>>,
    }

    impl MockOutboxTransport {
        fn new(outcomes: Vec<OutboxDeliveryOutcome>) -> Self {
            Self {
                outcomes: StdMutex::new(outcomes),
            }
        }
    }

    impl TrackerOutboxTransport for MockOutboxTransport {
        fn deliver_non_github(
            &self,
            _entry: &Value,
            _config_dir: Option<&Path>,
        ) -> OutboxDeliveryOutcome {
            self.outcomes.lock().unwrap().remove(0)
        }
    }

    fn seed_task_and_link(
        state: &WorkbenchState,
        task_id: &str,
        source_kind: &str,
        repo_slug: &str,
        external_id: &str,
    ) {
        state
            .query_store(
                "items.put",
                &json!({
                    "request_id": format!("seed-task-{task_id}"),
                    "id": task_id,
                    "expected_revision": 0,
                    "title": "Fix OAuth callback",
                    "description": "Synced issue",
                    "kind": "task",
                    "status": "done",
                    "priority": 1,
                    "labels": ["auth"],
                    "repository_ids": [],
                    "primary_repository_id": null,
                    "home_workspace_id": null,
                    "position": 0,
                    "archived": false,
                    "acceptance_criteria": [],
                    "checklist": [],
                    "links": [],
                }),
            )
            .unwrap();
        state
            .query_store(
                "github_sync.link",
                &json!({
                    "request_id": format!("seed-link-{task_id}"),
                    "id": format!("sync-{task_id}"),
                    "expected_revision": 0,
                    "task_id": task_id,
                    "source_kind": source_kind,
                    "repo_slug": repo_slug,
                    "external_id": external_id,
                    "issue_url": format!("https://example.com/{external_id}"),
                    "outbound_opt_in": true,
                }),
            )
            .unwrap();
    }

    #[test]
    fn drains_confirmed_jira_outbox_entry_to_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let state = WorkbenchState::new_for_test_path(dir.path().join("profile.db"));
        seed_task_and_link(&state, "ext-jira-eng-1", "jira", "ENG", "ENG-1");

        let enq = state
            .query_store(
                "outbox.enqueue",
                &json!({
                    "request_id": "enq-jira-1",
                    "id": "outbox-jira-1",
                    "expected_revision": 0,
                    "task_id": "ext-jira-eng-1",
                    "source_kind": "jira",
                    "op": "update_issue",
                    "repo_slug": "ENG",
                    "external_id": "ENG-1",
                    "confirmed": true,
                    "fields": ["state"],
                }),
            )
            .unwrap();
        assert_eq!(enq["item"]["state"], "pending");

        let transport = MockOutboxTransport::new(vec![OutboxDeliveryOutcome::Delivered {
            external_id: "ENG-1".into(),
            issue_url: Some("https://example.atlassian.net/browse/ENG-1".into()),
            remote: json!({
                "title": "Fix OAuth callback",
                "body": "Synced issue",
                "state": "closed",
                "labels": ["auth"],
            }),
        }]);

        let summary = drain_due_outbox_once(&state, None, None, &transport);
        assert_eq!(summary.inspected, 1);
        assert_eq!(summary.delivered, 1);
        assert_eq!(summary.failed, 0);

        let after = state
            .query_store("outbox.get", &json!({ "id": "outbox-jira-1" }))
            .unwrap();
        assert_eq!(after["item"]["state"], "delivered");
        assert_eq!(after["item"]["source_kind"], "jira");
    }

    #[test]
    fn retryable_failure_returns_to_pending_with_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let state = WorkbenchState::new_for_test_path(dir.path().join("profile.db"));
        seed_task_and_link(&state, "ext-linear-eng-9", "linear", "ENG", "ENG-9");

        state
            .query_store(
                "outbox.enqueue",
                &json!({
                    "request_id": "enq-linear-1",
                    "id": "outbox-linear-1",
                    "expected_revision": 0,
                    "task_id": "ext-linear-eng-9",
                    "source_kind": "linear",
                    "op": "update_issue",
                    "repo_slug": "ENG",
                    "external_id": "ENG-9",
                    "confirmed": true,
                    "fields": ["state"],
                }),
            )
            .unwrap();

        let transport = MockOutboxTransport::new(vec![OutboxDeliveryOutcome::Failed {
            message: "HTTP 503 upstream unavailable".into(),
            retryable: true,
        }]);

        let summary = drain_due_outbox_once(&state, None, None, &transport);
        assert_eq!(summary.inspected, 1);
        assert_eq!(summary.delivered, 0);
        assert_eq!(summary.failed, 1);

        let after = state
            .query_store("outbox.get", &json!({ "id": "outbox-linear-1" }))
            .unwrap();
        assert_eq!(after["item"]["state"], "pending");
        assert_eq!(after["item"]["attempts"], 1);
        assert!(
            after["item"]["next_attempt_at"].as_i64().unwrap_or(0)
                > after["item"]["updated_at"].as_i64().unwrap_or(0),
            "retryable failure must schedule backoff next_attempt_at"
        );
    }
}
