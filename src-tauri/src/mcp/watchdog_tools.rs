// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The handler of `waylode_watchdog_status`: who looks stuck, from records only.

use crate::engine::agent_bus::{self, watchdog};
use crate::engine::research_watchdog::{retry_loops, WatchdogConfig, WatchdogSweepReport};
use crate::ipc_error::CommandError;
use serde_json::{json, Value};
use std::path::Path;

/// Whether advisories are pushed to agents: never in a build without the research feature, whatever
/// the environment says.
fn collision_push_enabled() -> bool {
    #[cfg(feature = "research-watchdog")]
    {
        crate::engine::research_watchdog::is_collision_push_enabled()
    }
    #[cfg(not(feature = "research-watchdog"))]
    {
        false
    }
}

/// Answers `waylode_watchdog_status`. Writes nothing, posts nothing and pauses nobody. The bus and
/// the ledger fail apart: what one of them could not say is in `error`, with `ok: false`, and its
/// detectors say `no_data`.
#[allow(dead_code)] // registered by the integration step
pub(crate) fn handle_watchdog_status(repo_path: &str) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(repo_path)).map_err(CommandError::into_message)?;
    let now_ms = crate::ledger::ids::now_millis();
    let config = WatchdogConfig::default();
    let mut errors: Vec<String> = Vec::new();

    // Who is at rest is known from the peers, so without them no agent can be called stalled.
    let (peers, listed) = match agent_bus::list_reconciled_peers(repo_path) {
        Ok(peers) => (peers, Ok(())),
        Err(error) => (Vec::new(), Err(error.into_message())),
    };
    let swept = listed.and_then(|()| {
        watchdog::read_status_beside(repo_path, now_ms, &config, &peers).map_err(|e| e.to_string())
    });
    let mut report = swept.unwrap_or_else(|why| {
        let report = WatchdogSweepReport::unread(now_ms, &why);
        errors.push(why);
        report
    });

    errors.extend(report.telemetry_error.clone());

    let loops = retry_loops::scan(repo_path, now_ms, &config, &peers);
    errors.extend(loops.error);
    report.join(loops.findings, loops.detector);
    report.bound_for_answer();
    let truncated = loops.cut
        || report.findings_left_out > 0
        || report.findings.iter().any(|finding| finding.left_out > 0);

    Ok(json!({
        "ok": errors.is_empty(),
        "error": errors.join("; "),
        "repo_path": repo_path,
        "collision_push_enabled": collision_push_enabled(),
        "truncated": truncated,
        "report": report,
    }))
}

#[cfg(test)]
#[path = "watchdog_tools_tests.rs"]
mod tests;
