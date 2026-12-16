//! Pre-dispatch structural feature extraction from DevMap `blast_report`.
//!
//! Reads `files`, `modules`, `affected_tests`, `complete`, and `scope.refusals`
//! from [`crate::codeintel::blast::blast_report`] before model dispatch. Any
//! unavailable map, incomplete walk, or refusal is preserved explicitly so the
//! policy layer fails safe to the baseline frontier `N=1` path.

use crate::codeintel::blast::{blast_report, CodeintelBlastPayload};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::Instant;

/// Aggregated pre-dispatch structural features extracted from DevMap blast
/// queries for one coding task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlastFeatures {
    /// Target file/location paths queried before dispatch.
    pub target_paths: Vec<String>,
    /// Number of unique files touched or reached by the inbound blast walk.
    pub impacted_files: usize,
    /// Number of unique directory modules reached by the blast walk.
    pub impacted_modules: usize,
    /// Number of unique reachable test files reported in `affected_tests`.
    pub affected_tests: usize,
    /// True iff every queried target had an available DevMap index.
    pub available: bool,
    /// True iff every queried target reported `complete == true` with zero
    /// `scope.refusals` and an available index.
    pub complete: bool,
    /// Aggregated refusals from `scope.refusals` or unavailable responses.
    pub refusals: Vec<String>,
    /// Total unattributed line ranges across queried targets.
    pub unattributed_count: usize,
    /// Maximum call-graph distance observed among impacted files/tests.
    pub max_distance: u32,
    /// Number of `blast_report` invocations performed (used for benchmark
    /// adoption accounting).
    pub devmap_invocations: usize,
    /// Wall-clock duration spent in pre-dispatch feature extraction (ms).
    pub extraction_wall_ms: u64,
}

impl BlastFeatures {
    /// Placeholder returned when `WAYLODE_RESEARCH_TASK_ROUTER` is disabled so
    /// no DevMap query is executed.
    pub fn disabled(target_paths: Vec<String>) -> Self {
        Self {
            target_paths,
            impacted_files: 0,
            impacted_modules: 0,
            affected_tests: 0,
            available: false,
            complete: false,
            refusals: Vec::new(),
            unattributed_count: 0,
            max_distance: 0,
            devmap_invocations: 0,
            extraction_wall_ms: 0,
        }
    }

    /// Returns `true` when DevMap gave a complete, refusal-free structural
    /// picture suitable for cheap-first or selective fan-out routing.
    pub fn is_trustworthy(&self) -> bool {
        self.available && self.complete && self.refusals.is_empty()
    }
}

/// Calls [`blast_report`] for each target path in `target_paths` and aggregates
/// the resulting [`CodeintelBlastPayload`]s into a single [`BlastFeatures`]
/// summary.
pub fn extract_blast_features(
    repo_path: &str,
    target_paths: &[String],
    depth: Option<u32>,
) -> BlastFeatures {
    let started = Instant::now();
    if target_paths.is_empty() {
        return BlastFeatures {
            target_paths: Vec::new(),
            impacted_files: 0,
            impacted_modules: 0,
            affected_tests: 0,
            available: false,
            complete: false,
            refusals: vec!["no target paths supplied for pre-dispatch blast query".to_string()],
            unattributed_count: 0,
            max_distance: 0,
            devmap_invocations: 0,
            extraction_wall_ms: started.elapsed().as_millis() as u64,
        };
    }

    let payloads: Vec<CodeintelBlastPayload> = target_paths
        .iter()
        .map(|target| blast_report(repo_path, None, Some(target.as_str()), depth))
        .collect();

    aggregate_blast_payloads(
        &payloads,
        target_paths.to_vec(),
        started.elapsed().as_millis() as u64,
    )
}

/// Pure aggregation over one or more [`CodeintelBlastPayload`] values.
///
/// Separated from [`extract_blast_features`] so unit tests can exercise every
/// completeness, refusal, and multi-target aggregation case deterministically.
pub fn aggregate_blast_payloads(
    payloads: &[CodeintelBlastPayload],
    target_paths: Vec<String>,
    extraction_wall_ms: u64,
) -> BlastFeatures {
    if payloads.is_empty() {
        return BlastFeatures {
            target_paths,
            impacted_files: 0,
            impacted_modules: 0,
            affected_tests: 0,
            available: false,
            complete: false,
            refusals: vec!["no DevMap blast payloads returned".to_string()],
            unattributed_count: 0,
            max_distance: 0,
            devmap_invocations: 0,
            extraction_wall_ms,
        };
    }

    let mut files = BTreeSet::new();
    let mut modules = BTreeSet::new();
    let mut tests = BTreeSet::new();
    let mut refusals = Vec::new();
    let mut available = true;
    let mut complete = true;
    let mut unattributed_count = 0usize;
    let mut max_distance = 0u32;

    for payload in payloads {
        if !payload.response.available {
            available = false;
            complete = false;
            if let Some(reason) = &payload.response.reason {
                refusals.push(reason.clone());
            } else {
                refusals.push("DevMap blast response unavailable".to_string());
            }
        }

        if !payload.complete {
            complete = false;
        }

        if let Some(scope) = &payload.scope {
            unattributed_count =
                unattributed_count.saturating_add(scope.unattributed_count as usize);
            for r in &scope.refusals {
                if !refusals.contains(r) {
                    refusals.push(r.clone());
                }
            }
            if !scope.refusals.is_empty() {
                complete = false;
            }
        } else if payload.response.available {
            // Available without scope metadata cannot prove absence of refusals.
            complete = false;
            refusals.push("DevMap blast payload missing scope metadata".to_string());
        }

        for f in &payload.files {
            files.insert(f.path.clone());
            max_distance = max_distance.max(f.nearest_distance);
        }
        for m in &payload.modules {
            modules.insert(m.path.clone());
            max_distance = max_distance.max(m.nearest_distance);
        }
        for t in &payload.affected_tests {
            tests.insert(t.path.clone());
            max_distance = max_distance.max(t.distance);
        }
    }

    BlastFeatures {
        target_paths,
        impacted_files: files.len(),
        impacted_modules: modules.len(),
        affected_tests: tests.len(),
        available,
        complete,
        refusals,
        unattributed_count,
        max_distance,
        devmap_invocations: payloads.len(),
        extraction_wall_ms,
    }
}
