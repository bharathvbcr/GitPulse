// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified research runtime registry and double-gated dispatcher.
//!
//! All five Waylode `iterate` research prototypes share one compile-time Cargo
//! feature plus runtime environment guard contract:
//!
//! | Study | Cargo Feature | Runtime Env Guard |
//! | --- | --- | --- |
//! | `007` | `research-patch-fusion` | `WAYLODE_RESEARCH_PATCH_FUSION=1` |
//! | `008` | `research-watchdog` | `WAYLODE_RESEARCH_WATCHDOG=1` |
//! | `009a` | `research-semantic-collision` | `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` |
//! | `009b` | `research-speculative-train` | `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1` |
//! | `010` | `research-task-routing` | `WAYLODE_RESEARCH_TASK_ROUTING=1` |
//!
//! In default (`gui`) and `--no-default-features` headless builds, every hook
//! compiles to a zero-cost no-op stub and writes zero soak records. When an
//! operator opts in with `--features research-all` (or individual `research-*`
//! features) and sets the matching `WAYLODE_RESEARCH_*=1` env var, hooks execute
//! at their production engine boundaries and append deterministic JSONL trial
//! records under `<git-common-dir>/gitpulse/research-soak/trials.jsonl`.

pub mod soak_ledger;

use crate::campaigns::dag::CampaignDagSupervisor;
use crate::engine::agent_bus::{self, PeerResolutionError, ReconciledPeer};
use crate::engine::best_of_n::{BestOfNCandidateSpec, BestOfNCoordinator, BestOfNRace};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub use soak_ledger::{
    append_soak_record, read_soak_records, soak_ledger_path, summarize_soak_ledger,
    SoakLedgerSummary, SoakTrialRecord, MAX_SOAK_LEDGER_BYTES, SOAK_LEDGER_DIR_NAME,
    SOAK_LEDGER_FILE_NAME, SOAK_LEDGER_SCHEMA_VERSION,
};

/// Study 007 runtime env guard (`research-patch-fusion`).
pub const PATCH_FUSION_ENV_FLAG: &str = "WAYLODE_RESEARCH_PATCH_FUSION";
/// Study 008 runtime env guard (`research-watchdog`).
pub const WATCHDOG_ENV_FLAG: &str = "WAYLODE_RESEARCH_WATCHDOG";
/// Study 009a runtime env guard (`research-semantic-collision`).
pub const SEMANTIC_COLLISION_ENV_FLAG: &str = "WAYLODE_RESEARCH_SEMANTIC_COLLISION";
/// Study 009b runtime env guard (`research-speculative-train`).
pub const SPECULATIVE_TRAIN_ENV_FLAG: &str = "WAYLODE_RESEARCH_SPECULATIVE_TRAIN";
/// Study 010 runtime env guard (`research-task-routing`).
pub const TASK_ROUTING_ENV_FLAG: &str = "WAYLODE_RESEARCH_TASK_ROUTING";

/// Status of a single registered research prototype in the current build/process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchStudyStatus {
    pub study_id: String,
    pub feature: String,
    pub env_var: String,
    pub compiled: bool,
    pub runtime_enabled: bool,
    pub active: bool,
    pub soak_records: u64,
    pub fallback_count: u64,
}

/// Snapshot of all five registered research prototypes and optional soak ledger metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchRuntimeStatus {
    pub studies: Vec<ResearchStudyStatus>,
    pub soak_ledger_path: Option<String>,
    pub total_soak_records: u64,
}

/// Summary of an opt-in Study 008 daemon cycle returned to `wayloded` NDJSON output.
#[cfg(feature = "research-watchdog")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonWatchdogSummary {
    pub lanes_checked: usize,
    pub flagged_lanes: usize,
    pub findings_count: usize,
    pub watchdog_advisories_emitted: usize,
    pub collision_push_enabled: bool,
    pub collision_advisories_pushed: usize,
    pub collision_debounced: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

fn env_flag_enabled(var: &str) -> bool {
    std::env::var(var).ok().as_deref() == Some("1")
}

/// Returns `true` iff Study 007 (`research-patch-fusion`) is compiled in AND
/// `WAYLODE_RESEARCH_PATCH_FUSION=1` is set.
#[inline]
pub fn is_patch_fusion_active() -> bool {
    #[cfg(feature = "research-patch-fusion")]
    {
        env_flag_enabled(PATCH_FUSION_ENV_FLAG)
    }
    #[cfg(not(feature = "research-patch-fusion"))]
    {
        false
    }
}

/// Returns `true` iff Study 008 (`research-watchdog`) is compiled in AND
/// `WAYLODE_RESEARCH_WATCHDOG=1` is set.
#[inline]
pub fn is_watchdog_active() -> bool {
    #[cfg(feature = "research-watchdog")]
    {
        env_flag_enabled(WATCHDOG_ENV_FLAG)
    }
    #[cfg(not(feature = "research-watchdog"))]
    {
        false
    }
}

/// Returns `true` iff Study 009a (`research-semantic-collision`) is compiled in AND
/// `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` is set.
#[inline]
pub fn is_semantic_collision_active() -> bool {
    #[cfg(feature = "research-semantic-collision")]
    {
        env_flag_enabled(SEMANTIC_COLLISION_ENV_FLAG)
    }
    #[cfg(not(feature = "research-semantic-collision"))]
    {
        false
    }
}

/// Returns `true` iff Study 009b (`research-speculative-train`) is compiled in AND
/// `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1` is set.
#[inline]
pub fn is_speculative_train_active() -> bool {
    #[cfg(feature = "research-speculative-train")]
    {
        env_flag_enabled(SPECULATIVE_TRAIN_ENV_FLAG)
    }
    #[cfg(not(feature = "research-speculative-train"))]
    {
        false
    }
}

/// Returns `true` iff Study 010 (`research-task-routing`) is compiled in AND
/// `WAYLODE_RESEARCH_TASK_ROUTING=1` is set.
#[inline]
pub fn is_task_routing_active() -> bool {
    #[cfg(feature = "research-task-routing")]
    {
        env_flag_enabled(TASK_ROUTING_ENV_FLAG)
    }
    #[cfg(not(feature = "research-task-routing"))]
    {
        false
    }
}

/// Builds a deterministic status snapshot of all five research studies and
/// (when `repo_path` is provided) their recorded soak ledger counts.
pub fn runtime_status(repo_path: Option<&Path>) -> ResearchRuntimeStatus {
    let ledger_path = repo_path
        .and_then(soak_ledger_path)
        .map(|p| p.to_string_lossy().into_owned());
    let summary = repo_path.map(summarize_soak_ledger).unwrap_or_default();

    let specs: [(&str, &str, &str, bool); 5] = [
        (
            "007",
            "research-patch-fusion",
            PATCH_FUSION_ENV_FLAG,
            cfg!(feature = "research-patch-fusion"),
        ),
        (
            "008",
            "research-watchdog",
            WATCHDOG_ENV_FLAG,
            cfg!(feature = "research-watchdog"),
        ),
        (
            "009a",
            "research-semantic-collision",
            SEMANTIC_COLLISION_ENV_FLAG,
            cfg!(feature = "research-semantic-collision"),
        ),
        (
            "009b",
            "research-speculative-train",
            SPECULATIVE_TRAIN_ENV_FLAG,
            cfg!(feature = "research-speculative-train"),
        ),
        (
            "010",
            "research-task-routing",
            TASK_ROUTING_ENV_FLAG,
            cfg!(feature = "research-task-routing"),
        ),
    ];

    let studies = specs
        .into_iter()
        .map(|(study_id, feature, env_var, compiled)| {
            let runtime_enabled = env_flag_enabled(env_var);
            let active = compiled && runtime_enabled;
            let soak_records = summary.records_by_study.get(study_id).copied().unwrap_or(0);
            let fallback_count = summary
                .fallbacks_by_study
                .get(study_id)
                .copied()
                .unwrap_or(0);
            ResearchStudyStatus {
                study_id: study_id.to_string(),
                feature: feature.to_string(),
                env_var: env_var.to_string(),
                compiled,
                runtime_enabled,
                active,
                soak_records,
                fallback_count,
            }
        })
        .collect();

    ResearchRuntimeStatus {
        studies,
        soak_ledger_path: ledger_path,
        total_soak_records: summary.total_records,
    }
}

/// The study a soak trial record belongs to: its id and the cargo feature that
/// compiles it in.
#[cfg(any(
    feature = "research-patch-fusion",
    feature = "research-watchdog",
    feature = "research-semantic-collision",
    feature = "research-speculative-train",
    feature = "research-task-routing"
))]
#[derive(Clone, Copy)]
struct TrialStudy {
    id: &'static str,
    feature: &'static str,
}

#[cfg(feature = "research-patch-fusion")]
const STUDY_PATCH_FUSION: TrialStudy = TrialStudy {
    id: "007",
    feature: "research-patch-fusion",
};
#[cfg(feature = "research-watchdog")]
const STUDY_WATCHDOG: TrialStudy = TrialStudy {
    id: "008",
    feature: "research-watchdog",
};
#[cfg(feature = "research-semantic-collision")]
const STUDY_SEMANTIC_COLLISION: TrialStudy = TrialStudy {
    id: "009a",
    feature: "research-semantic-collision",
};
#[cfg(feature = "research-speculative-train")]
const STUDY_SPECULATIVE_TRAIN: TrialStudy = TrialStudy {
    id: "009b",
    feature: "research-speculative-train",
};
#[cfg(feature = "research-task-routing")]
const STUDY_TASK_ROUTING: TrialStudy = TrialStudy {
    id: "010",
    feature: "research-task-routing",
};

#[cfg(any(
    feature = "research-patch-fusion",
    feature = "research-watchdog",
    feature = "research-semantic-collision",
    feature = "research-speculative-train",
    feature = "research-task-routing"
))]
fn record_trial(
    repo_path: &Path,
    study: TrialStudy,
    hook: &str,
    outcome: &str,
    latency_ms: u64,
    fallback_count: u64,
    detail: BTreeMap<String, serde_json::Value>,
) {
    let record = SoakTrialRecord {
        schema_version: SOAK_LEDGER_SCHEMA_VERSION,
        ts_ms: soak_ledger::now_epoch_ms(),
        study_id: study.id.to_string(),
        feature: study.feature.to_string(),
        hook: hook.to_string(),
        outcome: outcome.to_string(),
        latency_ms,
        fallback_count,
        detail,
    };
    let _ = append_soak_record(repo_path, &record);
}

// ---------------------------------------------------------------------------
// Hook 1: Best-of-N race start (Study 010) and compare (Study 007)
// ---------------------------------------------------------------------------

/// Hook invoked at `BestOfNCoordinator::create_race`.
///
/// In default builds, compiles to a zero-cost no-op returning `None`.
/// When `research-task-routing` + `WAYLODE_RESEARCH_TASK_ROUTING=1` is active,
/// evaluates local complexity metrics, selects deterministic adaptive fan-out
/// candidates, and records a Study `010` soak trial.
#[inline]
pub fn select_best_of_n_candidates(
    repo_path: &Path,
    _title: &str,
    prompt: &str,
    specs: &[BestOfNCandidateSpec],
) -> Option<Vec<BestOfNCandidateSpec>> {
    #[cfg(feature = "research-task-routing")]
    {
        if !is_task_routing_active() {
            return None;
        }
        let started = std::time::Instant::now();
        let store = crate::codeintel::open_local_indexed_store(repo_path).ok();
        let csr = store
            .as_ref()
            .and_then(|s| s.open_latest_csr_sidecar().ok().flatten());
        let metrics = crate::engine::research_task_routing::collect_local_repo_metrics(
            repo_path,
            &[],
            prompt,
            csr.as_ref(),
            store.as_ref(),
        );
        let labels: Vec<String> = specs.iter().map(|s| s.label.clone()).collect();
        let mut detail = BTreeMap::new();
        detail.insert(
            "input_candidates".to_string(),
            serde_json::json!(specs.len()),
        );
        match crate::engine::research_task_routing::recommend_best_of_n_fanout(&metrics, &labels) {
            Ok(rec) => {
                let selected: Vec<BestOfNCandidateSpec> = specs
                    .iter()
                    .filter(|s| rec.selected_labels.contains(&s.label))
                    .cloned()
                    .collect();
                let (chosen, outcome, fallback_count) = if selected.len() >= 2 {
                    (Some(selected), "applied", 0)
                } else {
                    (None, "fallback", 1)
                };
                detail.insert(
                    "recommended_n".to_string(),
                    serde_json::json!(rec.recommended_n),
                );
                detail.insert(
                    "selected_count".to_string(),
                    serde_json::json!(chosen.as_ref().map_or(specs.len(), Vec::len)),
                );
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_TASK_ROUTING,
                    "best_of_n.start",
                    outcome,
                    elapsed_ms,
                    fallback_count,
                    detail,
                );
                chosen
            }
            Err(err) => {
                detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_TASK_ROUTING,
                    "best_of_n.start",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
                None
            }
        }
    }
    #[cfg(not(feature = "research-task-routing"))]
    {
        let _ = (repo_path, prompt, specs);
        None
    }
}

/// Hook invoked at `BestOfNCoordinator::comparison_matrix`.
///
/// In default builds, compiles to a zero-cost no-op.
/// When `research-patch-fusion` + `WAYLODE_RESEARCH_PATCH_FUSION=1` is active,
/// evaluates read-only quarantined Study `007` PatchFusion on `race` and appends
/// a soak trial record without mutating the repository or auto-promoting.
#[inline]
pub fn on_best_of_n_compare(coord: &BestOfNCoordinator, race: &BestOfNRace) {
    #[cfg(feature = "research-patch-fusion")]
    {
        if !is_patch_fusion_active() {
            return;
        }
        let started = std::time::Instant::now();
        let repo_path = Path::new(&race.repo_path);
        let mut detail = BTreeMap::new();
        detail.insert("race_id".to_string(), serde_json::json!(race.id));
        detail.insert(
            "candidates".to_string(),
            serde_json::json!(race.candidates.len()),
        );
        match coord.evaluate_race_fusion(
            &race.id,
            &crate::engine::research_patch_fusion::FusionConfig::default(),
            None,
            None,
        ) {
            Ok(eval) => {
                let (outcome, fallback_count) = match eval.materialization_path {
                    crate::engine::best_of_n::FusionMaterializationPath::SingleCandidateFallback => {
                        ("fallback", 1)
                    }
                    crate::engine::best_of_n::FusionMaterializationPath::MergeTreeStreamFastPathUnverified => {
                        ("unverified", 0)
                    }
                    crate::engine::best_of_n::FusionMaterializationPath::MergeTreeStreamFastPath
                        if !eval.fast_path_verified =>
                    {
                        ("unverified", 0)
                    }
                    crate::engine::best_of_n::FusionMaterializationPath::MergeTreeStreamFastPath
                    | crate::engine::best_of_n::FusionMaterializationPath::AtomIndexFallback => {
                        ("applied", 0)
                    }
                };
                detail.insert(
                    "materialization_path".to_string(),
                    serde_json::json!(format!("{:?}", eval.materialization_path)),
                );
                detail.insert(
                    "fused_differs_from_top_single".to_string(),
                    serde_json::json!(eval.fused_differs_from_top_single),
                );
                detail.insert(
                    "merge_tree_steps".to_string(),
                    serde_json::json!(eval.merge_tree_steps),
                );
                detail.insert(
                    "fast_path_verified".to_string(),
                    serde_json::json!(eval.fast_path_verified),
                );
                detail.insert(
                    "skipped_candidates".to_string(),
                    serde_json::json!(eval.skipped_candidates.len()),
                );
                if let Some(ref err) = eval.fast_path_verification_error {
                    detail.insert("verification_error".to_string(), serde_json::json!(err));
                }
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_PATCH_FUSION,
                    "best_of_n.compare",
                    outcome,
                    elapsed_ms,
                    fallback_count,
                    detail,
                );
            }
            Err(err) => {
                detail.insert("error".to_string(), serde_json::json!(err.message()));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_PATCH_FUSION,
                    "best_of_n.compare",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
            }
        }
    }
    #[cfg(not(feature = "research-patch-fusion"))]
    {
        let _ = (coord, race);
    }
}

// ---------------------------------------------------------------------------
// Hook 2: CampaignDagSupervisor scheduling (Study 010) & lifecycle / daemon (Study 008)
// ---------------------------------------------------------------------------

/// Hook invoked at `CampaignDagSupervisor::ready_nodes`.
///
/// In default builds, compiles to a zero-cost no-op returning `baseline_ready`.
/// When `research-task-routing` + `WAYLODE_RESEARCH_TASK_ROUTING=1` is active,
/// partitions ready nodes into non-overlapping DevMap blast-radius cohorts and
/// records a Study `010` soak trial.
#[inline]
pub fn select_campaign_ready_nodes(
    sup: &CampaignDagSupervisor,
    baseline_ready: Vec<String>,
) -> Vec<String> {
    #[cfg(feature = "research-task-routing")]
    {
        if !is_task_routing_active() || baseline_ready.is_empty() {
            return baseline_ready;
        }
        let started = std::time::Instant::now();
        let repo_path = Path::new(&sup.dag.repo_path);
        let store = crate::codeintel::open_local_indexed_store(repo_path).ok();
        let csr = store
            .as_ref()
            .and_then(|s| s.open_latest_csr_sidecar().ok().flatten());
        let mut detail = BTreeMap::new();
        detail.insert("campaign_id".to_string(), serde_json::json!(sup.dag.id));
        detail.insert(
            "baseline_ready".to_string(),
            serde_json::json!(baseline_ready.len()),
        );
        match sup.ready_nodes_blast_radius_aware(
            csr.as_ref(),
            store.as_ref(),
            &crate::engine::research_task_routing::BlastRadiusRoutingConfig::default(),
        ) {
            Ok(plan) => {
                let first_cohort = plan.selected_cohort.clone();
                let limit = sup
                    .dag
                    .max_concurrency
                    .saturating_sub(sup.dag.running_count());
                let selected: Vec<String> = first_cohort.into_iter().take(limit).collect();
                detail.insert(
                    "serialized_cohorts".to_string(),
                    serde_json::json!(plan.serialized_cohorts),
                );
                detail.insert(
                    "deferred_conflicts".to_string(),
                    serde_json::json!(plan.deferred_conflicts.len()),
                );
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let (result, outcome, fallback_count) = if selected.is_empty() {
                    (baseline_ready, "fallback", 1)
                } else {
                    (selected, "applied", 0)
                };
                detail.insert("selected".to_string(), serde_json::json!(result.len()));
                record_trial(
                    repo_path,
                    STUDY_TASK_ROUTING,
                    "campaign.ready_nodes",
                    outcome,
                    elapsed_ms,
                    fallback_count,
                    detail,
                );
                result
            }
            Err(err) => {
                detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_TASK_ROUTING,
                    "campaign.ready_nodes",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
                baseline_ready
            }
        }
    }
    #[cfg(not(feature = "research-task-routing"))]
    {
        let _ = sup;
        baseline_ready
    }
}

/// Hook invoked after `CampaignDagSupervisor::start_node` transitions a node to `Running`.
///
/// In default builds, compiles to a zero-cost no-op.
/// When `research-watchdog` + `WAYLODE_RESEARCH_WATCHDOG=1` is active, records
/// the initial node heartbeat, sweeps the deterministic watchdog, and appends a
/// Study `008` soak trial.
#[inline]
pub fn on_campaign_node_started(sup: &mut CampaignDagSupervisor, node_id: &str, now_ms: u64) {
    #[cfg(feature = "research-watchdog")]
    {
        if !is_watchdog_active() {
            return;
        }
        let started = std::time::Instant::now();
        let repo_path = Path::new(&sup.dag.repo_path).to_path_buf();
        let mut detail = BTreeMap::new();
        detail.insert("campaign_id".to_string(), serde_json::json!(sup.dag.id));
        detail.insert("node_id".to_string(), serde_json::json!(node_id));
        let hb_res = sup.record_node_heartbeat(node_id, now_ms);
        let sweep_res = sup.sweep_watchdog(
            now_ms,
            &crate::engine::research_watchdog::WatchdogConfig::default(),
        );
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        match (hb_res, sweep_res) {
            (Ok(()), Ok(sweep)) => {
                detail.insert(
                    "findings".to_string(),
                    serde_json::json!(sweep.report.findings.len()),
                );
                detail.insert(
                    "paused_nodes".to_string(),
                    serde_json::json!(sweep.paused_nodes.len()),
                );
                record_trial(
                    &repo_path,
                    STUDY_WATCHDOG,
                    "campaign.node_started",
                    "applied",
                    elapsed_ms,
                    0,
                    detail,
                );
            }
            (Err(err), _) | (_, Err(err)) => {
                detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                record_trial(
                    &repo_path,
                    STUDY_WATCHDOG,
                    "campaign.node_started",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
            }
        }
    }
    #[cfg(not(feature = "research-watchdog"))]
    {
        let _ = (sup, node_id, now_ms);
    }
}

#[cfg(feature = "research-watchdog")]
fn sync_campaign_node_telemetry_for(
    sup: &mut CampaignDagSupervisor,
    node_id: &str,
    node_branch: Option<&str>,
    bus_lanes: &BTreeMap<String, crate::engine::research_watchdog::LaneWatchdogTelemetry>,
    now_ms: u64,
) {
    use crate::engine::research_watchdog::DEFAULT_HASH_WINDOW_SIZE;

    let matching: Vec<&crate::engine::research_watchdog::LaneWatchdogTelemetry> = bus_lanes
        .iter()
        .filter(|(agent_id, tel)| {
            agent_id.as_str() == node_id
                || node_branch.is_some_and(|b| tel.branch.as_deref() == Some(b))
        })
        .map(|(_, tel)| tel)
        .collect();
    if matching.is_empty() {
        return;
    }

    let mut max_hb = 0u64;
    let mut target_retries = 0u32;
    let mut newest_retry_hb = 0u64;
    for tel in &matching {
        max_hb = max_hb.max(tel.last_heartbeat_ms);
        if tel.last_heartbeat_ms >= newest_retry_hb {
            newest_retry_hb = tel.last_heartbeat_ms;
            target_retries = tel.consecutive_retries;
        }
    }

    let current_retries = sup
        .watchdog_telemetry
        .get(node_id)
        .map_or(0, |t| t.consecutive_retries);
    let retry_ts = max_hb.max(now_ms);
    if target_retries < current_retries {
        let _ = sup.record_node_retry(node_id, false, retry_ts);
        for _ in 0..target_retries {
            let _ = sup.record_node_retry(node_id, true, retry_ts);
        }
    } else if target_retries > current_retries {
        for _ in current_retries..target_retries {
            let _ = sup.record_node_retry(node_id, true, retry_ts);
        }
    }

    for tel in &matching {
        for (path, samples) in &tel.file_hash_history {
            let existing_last_ts = sup
                .watchdog_telemetry
                .get(node_id)
                .and_then(|t| t.file_hash_history.get(path))
                .and_then(|hist| hist.back())
                .map(|s| s.observed_at_ms);
            for sample in samples {
                if existing_last_ts.is_none_or(|last| sample.observed_at_ms > last) {
                    let _ = sup.record_node_file_edit(
                        node_id,
                        path,
                        &sample.sha256,
                        sample.observed_at_ms,
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                }
            }
        }
        for path in &tel.touched_files {
            if !tel.file_hash_history.contains_key(path) {
                let already_tracked = sup
                    .watchdog_telemetry
                    .get(node_id)
                    .is_some_and(|t| t.touched_files.contains(path));
                if !already_tracked {
                    let _ = sup.record_node_file_edit(
                        node_id,
                        path,
                        "",
                        tel.last_heartbeat_ms.max(now_ms),
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                }
            }
        }
    }

    if max_hb > 0 {
        let _ = sup.record_node_heartbeat(node_id, max_hb);
    }
}

#[cfg(feature = "research-watchdog")]
fn sync_campaign_node_telemetry_from_bus(sup: &mut CampaignDagSupervisor, now_ms: u64) {
    let Ok(bus_lanes) =
        crate::engine::agent_bus::watchdog::read_merged_telemetry(&sup.dag.repo_path)
    else {
        return;
    };
    if bus_lanes.is_empty() {
        return;
    }
    let running_nodes: Vec<(String, Option<String>)> = sup
        .dag
        .nodes
        .iter()
        .filter(|n| n.status == crate::campaigns::dag::NodeStatus::Running)
        .map(|n| (n.id.clone(), n.branch.clone()))
        .collect();
    for (node_id, branch) in running_nodes {
        sync_campaign_node_telemetry_for(sup, &node_id, branch.as_deref(), &bus_lanes, now_ms);
    }
}

/// Hook invoked by `CampaignRunner` when a running node completes or fails.
///
/// Double-gated behind `research-watchdog` + `WAYLODE_RESEARCH_WATCHDOG=1`.
/// Bridges per-lane file edits from the agent bus into `CampaignDagSupervisor`
/// and records the node's retry outcome before completion.
#[inline]
pub fn on_campaign_node_outcome(
    sup: &mut CampaignDagSupervisor,
    node_id: &str,
    passed: bool,
    now_ms: u64,
) {
    #[cfg(feature = "research-watchdog")]
    {
        if !is_watchdog_active() {
            return;
        }
        let branch = sup
            .dag
            .nodes
            .iter()
            .find(|n| n.id == node_id)
            .and_then(|n| n.branch.clone());
        if let Ok(bus_lanes) =
            crate::engine::agent_bus::watchdog::read_merged_telemetry(&sup.dag.repo_path)
        {
            sync_campaign_node_telemetry_for(sup, node_id, branch.as_deref(), &bus_lanes, now_ms);
        }
        let _ = sup.record_node_retry(node_id, !passed, now_ms);
        let _ = sup.sweep_watchdog(
            now_ms,
            &crate::engine::research_watchdog::WatchdogConfig::default(),
        );
    }
    #[cfg(not(feature = "research-watchdog"))]
    {
        let _ = (sup, node_id, passed, now_ms);
    }
}

/// Hook invoked from campaign lifecycle commands (`campaigns/commands.rs`) to run
/// a deterministic Study `008` watchdog sweep on persisted campaign supervisors.
#[inline]
pub fn on_campaign_supervisor_tick(sup: &mut CampaignDagSupervisor, now_ms: u64) {
    #[cfg(feature = "research-watchdog")]
    {
        if !is_watchdog_active() {
            return;
        }
        let started = std::time::Instant::now();
        let repo_path = Path::new(&sup.dag.repo_path).to_path_buf();
        sync_campaign_node_telemetry_from_bus(sup, now_ms);
        let mut detail = BTreeMap::new();
        detail.insert("campaign_id".to_string(), serde_json::json!(sup.dag.id));
        match sup.sweep_watchdog(
            now_ms,
            &crate::engine::research_watchdog::WatchdogConfig::default(),
        ) {
            Ok(sweep) => {
                detail.insert(
                    "findings".to_string(),
                    serde_json::json!(sweep.report.findings.len()),
                );
                detail.insert(
                    "paused_nodes".to_string(),
                    serde_json::json!(sweep.paused_nodes.len()),
                );
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    &repo_path,
                    STUDY_WATCHDOG,
                    "campaign.supervisor_tick",
                    "applied",
                    elapsed_ms,
                    0,
                    detail,
                );
            }
            Err(err) => {
                detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    &repo_path,
                    STUDY_WATCHDOG,
                    "campaign.supervisor_tick",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
            }
        }
    }
    #[cfg(not(feature = "research-watchdog"))]
    {
        let _ = (sup, now_ms);
    }
}

/// Hook invoked by `wayloded` on each repository catch-up cycle for Study `008`.
///
/// Preserves the exact NDJSON `watchdog` summary schema while routing through
/// `research_runtime` and appending a JSONL soak trial record.
#[cfg(feature = "research-watchdog")]
pub fn on_daemon_cycle(repo_anchor: &str) -> Option<DaemonWatchdogSummary> {
    use crate::engine::agent_bus::watchdog as bus_watchdog;
    use crate::engine::research_watchdog::{
        is_collision_push_enabled, is_runtime_flag_enabled, CollisionPushCoordinator,
        PushCoordinatorConfig, PushTrigger, WatchdogConfig,
    };

    if !is_runtime_flag_enabled() {
        return None;
    }

    let started = std::time::Instant::now();
    let repo_path = Path::new(repo_anchor);
    if let Err(err) = crate::repository_trust::require(repo_path) {
        let err_msg = err.into_message();
        let mut detail = BTreeMap::new();
        detail.insert("error".to_string(), serde_json::json!(err_msg));
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        record_trial(
            repo_path,
            STUDY_WATCHDOG,
            "daemon.cycle",
            "fallback",
            elapsed_ms,
            1,
            detail,
        );
        return Some(DaemonWatchdogSummary {
            lanes_checked: 0,
            flagged_lanes: 0,
            findings_count: 0,
            watchdog_advisories_emitted: 0,
            collision_push_enabled: is_collision_push_enabled(),
            collision_advisories_pushed: 0,
            collision_debounced: false,
            error: err_msg,
        });
    }

    let now_ms = soak_ledger::now_epoch_ms();
    let mut errors = Vec::new();
    let (lanes_checked, flagged_lanes, findings_count, watchdog_advisories_emitted) =
        match bus_watchdog::read_status(repo_anchor, now_ms, &WatchdogConfig::default()) {
            Ok(report) => {
                let emitted =
                    match bus_watchdog::emit_advisories(repo_anchor, &report.findings, None) {
                        Ok(n) => n,
                        Err(err) => {
                            errors.push(err.to_string());
                            0
                        }
                    };
                (
                    report.lanes_checked,
                    report.flagged_lanes,
                    report.findings.len(),
                    emitted,
                )
            }
            Err(err) => {
                errors.push(err.to_string());
                (0, 0, 0, 0)
            }
        };

    let collision_push_enabled = is_collision_push_enabled();
    let (collision_advisories_pushed, collision_debounced) = if collision_push_enabled {
        let coord = CollisionPushCoordinator::new(repo_anchor, PushCoordinatorConfig::default());
        match coord.poll_once(PushTrigger::Tick, now_ms) {
            Ok(outcome) => (outcome.advisories_pushed.len(), outcome.debounced),
            Err(err) => {
                errors.push(err.to_string());
                (0, false)
            }
        }
    } else {
        (0, false)
    };

    let error = errors.join("; ");
    let mut detail = BTreeMap::new();
    detail.insert(
        "lanes_checked".to_string(),
        serde_json::json!(lanes_checked),
    );
    detail.insert(
        "findings_count".to_string(),
        serde_json::json!(findings_count),
    );
    detail.insert(
        "collision_advisories_pushed".to_string(),
        serde_json::json!(collision_advisories_pushed),
    );
    if !error.is_empty() {
        detail.insert("error".to_string(), serde_json::json!(error));
    }
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    record_trial(
        repo_path,
        STUDY_WATCHDOG,
        "daemon.cycle",
        if error.is_empty() {
            "applied"
        } else {
            "fallback"
        },
        elapsed_ms,
        if error.is_empty() { 0 } else { 1 },
        detail,
    );

    Some(DaemonWatchdogSummary {
        lanes_checked,
        flagged_lanes,
        findings_count,
        watchdog_advisories_emitted,
        collision_push_enabled,
        collision_advisories_pushed,
        collision_debounced,
        error,
    })
}

// ---------------------------------------------------------------------------
// Hook 3: Worktree radar and preflight (Study 009a)
// ---------------------------------------------------------------------------

/// Hook invoked at `agent_bus::scan_parallel_agent_radar_internal`.
///
/// In default builds, compiles to a zero-cost no-op.
/// When `research-semantic-collision` + `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`
/// is active, runs bounded multi-hop CSR collision prediction and appends a
/// Study `009a` soak trial record.
#[inline]
pub fn on_worktree_radar_semantic_scan(
    anchor_path: &Path,
    overlays: &[(String, Option<String>, devmap_query::RoaringBitmap)],
    csr_opt: Option<&devmap_store::CsrGraphReader>,
) {
    #[cfg(feature = "research-semantic-collision")]
    {
        if !is_semantic_collision_active() {
            return;
        }
        let started = std::time::Instant::now();
        let repo_path = anchor_path;
        let mut detail = BTreeMap::new();
        detail.insert("overlays".to_string(), serde_json::json!(overlays.len()));
        let Some(csr) = csr_opt else {
            detail.insert("reason".to_string(), serde_json::json!("csr_unavailable"));
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            record_trial(
                repo_path,
                STUDY_SEMANTIC_COLLISION,
                "agent_bus.radar",
                "fallback",
                elapsed_ms,
                1,
                detail,
            );
            return;
        };
        // With no symbols the prediction would find fewer conflicts and record
        // that as a result, so a map that can not be read is recorded instead.
        let store = match crate::codeintel::open_local_indexed_store(repo_path) {
            Ok(store) => store,
            Err(error) => {
                detail.insert("reason".to_string(), serde_json::json!("not_checked"));
                detail.insert("error".to_string(), serde_json::json!(error));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_SEMANTIC_COLLISION,
                    "agent_bus.radar",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
                return;
            }
        };
        let symbol_table =
            crate::engine::research_semantic_collision::CsrSymbolTable::from_store_and_csr(
                &store, csr,
            );
        let cfg = crate::engine::research_semantic_collision::MultiHopConfig::default();
        match agent_bus::compute_semantic_conflicts_multihop(
            overlays,
            csr,
            &symbol_table,
            &cfg,
            Some(repo_path),
        ) {
            Ok(conflicts) => {
                detail.insert(
                    "multihop_conflicts".to_string(),
                    serde_json::json!(conflicts.len()),
                );
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_SEMANTIC_COLLISION,
                    "agent_bus.radar",
                    "applied",
                    elapsed_ms,
                    0,
                    detail,
                );
            }
            Err(err) => {
                detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_SEMANTIC_COLLISION,
                    "agent_bus.radar",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
            }
        }
    }
    #[cfg(not(feature = "research-semantic-collision"))]
    {
        let _ = (anchor_path, overlays, csr_opt);
    }
}

/// Hook invoked at `agent_bus::evaluate_launch_preflight` when CSR data is available.
///
/// In default builds, compiles to a zero-cost no-op.
/// When `research-semantic-collision` + `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`
/// is active, runs bounded multi-hop preflight analysis and appends a Study `009a`
/// soak trial record.
#[inline]
pub fn on_worktree_preflight_semantic_scan(
    anchor_path: &Path,
    checkout_ref: &str,
    cand_branch: Option<&str>,
    cand_bits: &devmap_query::RoaringBitmap,
    overlays: &[(String, Option<String>, devmap_query::RoaringBitmap)],
    csr: &devmap_store::CsrGraphReader,
) {
    #[cfg(feature = "research-semantic-collision")]
    {
        if !is_semantic_collision_active() {
            return;
        }
        let started = std::time::Instant::now();
        let repo_path = anchor_path;
        let symbol_table = crate::codeintel::open_local_indexed_store(repo_path)
            .ok()
            .map(|store| {
                crate::engine::research_semantic_collision::CsrSymbolTable::from_store_and_csr(
                    &store, csr,
                )
            })
            .unwrap_or_default();
        let cfg = crate::engine::research_semantic_collision::MultiHopConfig::default();
        let mut detail = BTreeMap::new();
        detail.insert("overlays".to_string(), serde_json::json!(overlays.len()));
        detail.insert(
            "candidate_nodes".to_string(),
            serde_json::json!(cand_bits.len()),
        );
        match agent_bus::preflight_lane_change_multihop(
            checkout_ref,
            cand_branch,
            cand_bits,
            overlays,
            csr,
            &symbol_table,
            &cfg,
            Some(repo_path),
        ) {
            Ok(conflicts) => {
                detail.insert(
                    "multihop_conflicts".to_string(),
                    serde_json::json!(conflicts.len()),
                );
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_SEMANTIC_COLLISION,
                    "agent_bus.preflight",
                    "applied",
                    elapsed_ms,
                    0,
                    detail,
                );
            }
            Err(err) => {
                detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                record_trial(
                    repo_path,
                    STUDY_SEMANTIC_COLLISION,
                    "agent_bus.preflight",
                    "fallback",
                    elapsed_ms,
                    1,
                    detail,
                );
            }
        }
    }
    #[cfg(not(feature = "research-semantic-collision"))]
    {
        let _ = (
            anchor_path,
            checkout_ref,
            cand_branch,
            cand_bits,
            overlays,
            csr,
        );
    }
}

// ---------------------------------------------------------------------------
// Hook 4: A2A provider-class resolution (Study 010)
// ---------------------------------------------------------------------------

/// Hook invoked at `mcp::a2a` provider-class resolution (`@claude`, `@codex`, etc.).
///
/// In default builds, forwards directly to `agent_bus::resolve_provider_class`.
/// When `research-task-routing` + `WAYLODE_RESEARCH_TASK_ROUTING=1` is active,
/// applies deterministic complexity-adaptive target capping via
/// `agent_bus::resolve_provider_class_adaptive` and records a Study `010` soak trial.
#[inline]
pub fn resolve_a2a_provider_class(
    repo_path: &str,
    peers: &[ReconciledPeer],
    target: &str,
    from_peer: &str,
    prompt: &str,
) -> Result<Vec<ReconciledPeer>, PeerResolutionError> {
    #[cfg(feature = "research-task-routing")]
    {
        if is_task_routing_active() {
            let started = std::time::Instant::now();
            let repo = Path::new(repo_path);
            let store = crate::codeintel::open_local_indexed_store(repo).ok();
            let csr = store
                .as_ref()
                .and_then(|s| s.open_latest_csr_sidecar().ok().flatten());
            let metrics = crate::engine::research_task_routing::collect_local_repo_metrics(
                repo,
                &[],
                prompt,
                csr.as_ref(),
                store.as_ref(),
            );
            let mut detail = BTreeMap::new();
            detail.insert("target".to_string(), serde_json::json!(target));
            match agent_bus::resolve_provider_class_adaptive(peers, target, from_peer, &metrics) {
                Ok((matched, rec)) => {
                    detail.insert("matched".to_string(), serde_json::json!(matched.len()));
                    detail.insert(
                        "max_targets".to_string(),
                        serde_json::json!(rec.max_targets),
                    );
                    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                    record_trial(
                        repo,
                        STUDY_TASK_ROUTING,
                        "a2a.provider_class",
                        "applied",
                        elapsed_ms,
                        0,
                        detail,
                    );
                    return Ok(matched);
                }
                Err(err) => {
                    detail.insert("error".to_string(), serde_json::json!(err.to_string()));
                    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                    record_trial(
                        repo,
                        STUDY_TASK_ROUTING,
                        "a2a.provider_class",
                        "fallback",
                        elapsed_ms,
                        1,
                        detail,
                    );
                }
            }
        }
    }
    let _ = (repo_path, prompt);
    agent_bus::resolve_provider_class(peers, target, from_peer)
}

// ---------------------------------------------------------------------------
// Hook 5: LandQueue speculative merge train & lookahead (Study 009b)
// ---------------------------------------------------------------------------

/// Hook invoked by `LandQueue` when Study `009b` speculative lookahead or train
/// slots execute under `research-speculative-train` + `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1`.
///
/// In default builds, compiles to a zero-cost no-op.
#[inline]
pub fn on_land_queue_speculative_event(
    repo_path: &Path,
    hook: &str,
    outcome: &str,
    latency_ms: u64,
    fallback_count: u64,
    detail: BTreeMap<String, serde_json::Value>,
) {
    #[cfg(feature = "research-speculative-train")]
    {
        if !is_speculative_train_active() {
            return;
        }
        record_trial(
            repo_path,
            STUDY_SPECULATIVE_TRAIN,
            hook,
            outcome,
            latency_ms,
            fallback_count,
            detail,
        );
    }
    #[cfg(not(feature = "research-speculative-train"))]
    {
        let _ = (repo_path, hook, outcome, latency_ms, fallback_count, detail);
    }
}
