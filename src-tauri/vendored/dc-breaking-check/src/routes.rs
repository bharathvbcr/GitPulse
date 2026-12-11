//! Unified API route impact and response-shape contract checks.
//!
//! Wraps `devmap_query::api_routes::{shape_check, api_impact}` and scopes
//! findings to routes whose handler or consumer files were touched by the diff.

use std::collections::BTreeSet;
use std::path::Path;

use devmap_query::api_routes::{api_impact, shape_check, ScanBudget};
use devmap_store::Store;

use crate::model::RouteContractFinding;

/// Evaluate route response-shape mismatches and API impact for routes
/// associated with `changed_files`.
pub fn evaluate_route_contracts(
    repo_root: &Path,
    store: &Store,
    changed_files: &BTreeSet<String>,
) -> anyhow::Result<Vec<RouteContractFinding>> {
    if changed_files.is_empty() {
        return Ok(Vec::new());
    }
    let graph = devmap_query::graph_core_for_store(store)?;
    let budget = ScanBudget::default();
    let checked = shape_check(repo_root, &graph, &budget, None);

    let mut findings = Vec::new();
    let checks = checked
        .get("checks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    for check in checks {
        let route = check
            .get("route")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if route.is_empty() {
            continue;
        }
        let verb = check
            .get("verb")
            .and_then(|v| v.as_str())
            .unwrap_or("ANY")
            .to_string();
        let verdict = check.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
        let handler_file = check
            .get("handler_file")
            .and_then(|v| v.as_str())
            .map(str::to_string);

        // Check if this route's handler file (or any consumer file) was touched.
        let handler_touched = handler_file
            .as_deref()
            .map(|f| changed_files.contains(f))
            .unwrap_or(false);

        let route_id = format!("{verb} {route}");
        let impact = api_impact(repo_root, &graph, &budget, &route_id);
        let consumers = impact
            .get("consumers")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let consumer_touched = consumers.iter().any(|c| {
            c.get("path")
                .and_then(|p| p.as_str())
                .map(|p| changed_files.contains(p))
                .unwrap_or(false)
        });

        if !handler_touched && !consumer_touched {
            continue;
        }

        let risk = impact
            .get("risk")
            .and_then(|v| v.as_str())
            .unwrap_or("low")
            .to_string();
        let mut missing_in_handler: Vec<String> = check
            .get("missing_in_handler")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        missing_in_handler.sort();
        missing_in_handler.dedup();

        let is_mismatch = verdict == "mismatch" && !missing_in_handler.is_empty();
        let is_high_risk = risk.eq_ignore_ascii_case("high") && handler_touched;

        if is_mismatch || is_high_risk {
            findings.push(RouteContractFinding {
                verb,
                route,
                handler_file,
                missing_in_handler,
                consumer_count: consumers.len(),
                risk,
                blocking: is_mismatch,
            });
        }
    }

    findings
        .sort_by(|a, b| (!a.blocking, &a.route, &a.verb).cmp(&(!b.blocking, &b.route, &b.verb)));
    Ok(findings)
}
