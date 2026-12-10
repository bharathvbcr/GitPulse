//! Batched, read-only snapshot of every live (checkout-holding) agent run and
//! its pending provider decisions.
//!
//! Replaces the frontend's 4 parallel `runs.list` calls plus N parallel
//! `decisions.list` calls per poll tick with a single IPC round-trip over an
//! independent read-only SQLite connection (`open_readonly_upgraded`), so
//! live-run monitoring never contends for `Inner.store` write locks or commits
//! to the WAL.

use super::{managed_run, query, WorkbenchError, WorkbenchState};
use serde_json::{json, Map, Value};

/// Holding states queried for live runs, matching `client.ts::holdingRuns`.
const HOLDING_STATES: [&str; 4] = ["prepared", "starting", "running", "unresolved"];

/// Above the store's live-attempt ceiling (64), matching `client.ts::HOLDING_PAGE`.
const HOLDING_PAGE: usize = 100;

/// First page size for pending provider decisions, matching `client.ts::listPendingDecisions`.
const PENDING_DECISIONS_LIMIT: usize = 30;

/// Host review records stored alongside provider decisions that must be
/// excluded from provider pending counts, matching `client.ts::HOST_REVIEW_KINDS`.
const HOST_REVIEW_KINDS: [&str; 2] = ["change_review", "merge_unreviewed"];

fn is_host_review_kind(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| HOST_REVIEW_KINDS.contains(&k))
}

fn validate_input(input: &str) -> Result<(), WorkbenchError> {
    let parsed: Value = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !parsed.is_object() {
        return Err(WorkbenchError::new(
            "invalid_input",
            "runs.live_snapshot expects a JSON object.",
        ));
    }
    Ok(())
}

/// Reads all holding runs across tasks and pending provider decision counts for
/// each live managed run with a `session_id` in one read-only round-trip.
pub(crate) fn read(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    validate_input(input)?;
    if !state.ensure_existing_profile_upgraded()? {
        return Ok(json!({
            "ok": true,
            "runs": [],
            "complete": true,
            "working_complete": true,
            "pending": {},
        }));
    }
    let store = state.open_readonly_upgraded()?;
    let mut runs = Vec::new();
    let mut complete = true;
    let mut working_complete = true;

    for run_state in HOLDING_STATES {
        let req = json!({
            "state": run_state,
            "limit": HOLDING_PAGE,
            "newest": true,
        })
        .to_string();
        let page = query(&store, "runs.list", &req)?;
        let has_more = page["has_more"].as_bool().unwrap_or(false);
        if has_more {
            complete = false;
            if run_state != "prepared" {
                working_complete = false;
            }
        }
        if let Some(items) = page["items"].as_array() {
            runs.extend(items.iter().cloned());
        }
    }

    let mut pending = Map::new();
    for item in &runs {
        // Preserve `runs.list` peer sync: when a live managed run has a
        // `provider_thread_id`, refresh `peers.json` so A2A callers learn its
        // real `provider_session_id` without waiting.
        if item["kind"] == "managed"
            && matches!(item["state"].as_str(), Some("starting" | "running"))
            && item["provider_thread_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        {
            let _ = managed_run::sync_peer_from_run_item(item, None, None);
        }

        if item["kind"] != "managed" {
            continue;
        }
        let Some(run_id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let has_session = item["session_id"].as_str().is_some_and(|s| !s.is_empty());
        if !has_session {
            continue;
        }

        let req = json!({
            "run_id": run_id,
            "state": "pending",
            "limit": PENDING_DECISIONS_LIMIT,
        })
        .to_string();
        // A run whose decision read fails is left out of `pending` rather than
        // reported as 0, matching `taskSessions.ts::readPendingRequests`.
        let Ok(page) = query(&store, "decisions.list", &req) else {
            continue;
        };
        let more = page["has_more"].as_bool().unwrap_or(false);
        let count = page["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter(|decision| {
                        !is_host_review_kind(decision["kind"].as_str())
                            && decision["state"] == "pending"
                            && decision["actionable"] == true
                    })
                    .count()
            })
            .unwrap_or(0);
        pending.insert(run_id.to_owned(), json!({ "count": count, "more": more }));
    }

    Ok(json!({
        "ok": true,
        "runs": runs,
        "complete": complete,
        "working_complete": working_complete,
        "pending": pending,
    }))
}

#[cfg(test)]
#[path = "live_snapshot_tests.rs"]
mod tests;
