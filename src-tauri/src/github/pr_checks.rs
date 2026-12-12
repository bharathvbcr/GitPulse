//! Pull-request status-check summarization and check-run visibility seam.
//!
//! Extracted from `github/mod.rs` so detailed check-run and CI log inspection
//! branches can land cleanly inside this module.

use serde::{Deserialize, Serialize};

use crate::ipc_error::CommandError;

/// One check run or commit status associated with a pull request head commit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCheckRun {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub details_url: String,
}

/// Aggregated check-run view for a single pull request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrChecksView {
    pub number: u64,
    pub summary: String,
    pub checks: Vec<PrCheckRun>,
    pub truncated: bool,
}

/// GitHub's check/conclusion vocabulary that means the pipeline is broken.
/// `TIMED_OUT`, `ACTION_REQUIRED`, `STARTUP_FAILURE` and `STALE` contain no
/// "FAIL" substring yet are genuine failures; rendering them green used to
/// tell the user a timed-out pipeline was healthy.
fn check_state_is_failure(state: &str) -> bool {
    matches!(
        state,
        "FAILURE"
            | "ERROR"
            | "CANCELLED"
            | "TIMED_OUT"
            | "ACTION_REQUIRED"
            | "STARTUP_FAILURE"
            | "STALE"
    )
}

/// States that mean work is still in flight.
fn check_state_is_pending(state: &str) -> bool {
    matches!(
        state,
        "PENDING" | "IN_PROGRESS" | "QUEUED" | "EXPECTED" | "WAITING"
    )
}

/// Collapses a GitHub `statusCheckRollup` JSON value into a single display
/// status: `"failure"`, `"pending"`, `"unknown"`, `"none"`, or `"success"`.
pub(super) fn summarize_checks(value: &Option<serde_json::Value>) -> String {
    let Some(v) = value else {
        return "unknown".into();
    };
    let checks = match v {
        serde_json::Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    };
    if checks.is_empty() {
        return "none".into();
    }
    let mut pending = false;
    let mut failed = false;
    let mut unknown = false;
    for check in &checks {
        let state = check
            .get("state")
            .or_else(|| check.get("conclusion"))
            .or_else(|| check.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        if state.is_empty() {
            // An entry with no readable state is a check we could not run
            // our logic on — it must never count as a pass.
            unknown = true;
        } else if check_state_is_failure(&state) {
            failed = true;
        } else if check_state_is_pending(&state) {
            pending = true;
        }
        // SUCCESS / NEUTRAL / SKIPPED / COMPLETED fall through as passing:
        // a rollup of only those genuinely has nothing red or in flight.
    }
    if failed {
        "failure".into()
    } else if pending {
        "pending".into()
    } else if unknown {
        "unknown".into()
    } else {
        "success".into()
    }
}

/// Default seam implementation for fetching pull request check runs.
///
/// Validates the pull request number and returns an empty view until the
/// canonical checks/CI-logs branch populates detailed check queries.
pub fn fetch_pull_request_checks(
    _repo_path: &str,
    number: u64,
) -> Result<PrChecksView, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    Ok(PrChecksView {
        number,
        summary: "unknown".into(),
        checks: Vec::new(),
        truncated: false,
    })
}
