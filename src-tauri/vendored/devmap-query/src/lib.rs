// `manifest.rs` builds `repo_map.json` as one `json!` literal, which expands
// recursively once per key. The default limit of 128 is below what that
// artifact needs; raising it is a build knob, not a behaviour change, and
// splitting the literal to stay under the default would scatter one document
// across several builders.
#![recursion_limit = "512"]

pub mod access;
pub mod access_report;
pub mod api_routes;
pub mod arch_check;
pub mod architecture;
pub mod artifacts;
pub mod ast;
pub mod block_layout;
pub mod bounded;
pub mod cancel;
pub mod cas;
pub mod code_graph;
pub use crate::engine::context_pack;
pub mod contract;
pub mod cypher;
pub mod delta;
pub mod diff_check;
pub mod diff_fingerprint;
pub mod digest;
pub mod doc_drift;
pub mod engine;
pub mod escape;
pub mod evidence;
pub mod export;
pub mod federate;
pub mod freshness;
pub mod guides;
pub mod honesty;
pub mod host;
pub mod hybrid;
pub mod hygiene;
pub mod inventory;
pub mod lean_tcb;
pub mod linguist;
pub mod manifest;
pub mod map_preview;
pub mod merge_queue;
pub mod model;
pub mod overlay;
mod page;
pub mod params;
pub mod path_norm;
pub mod query_match;
pub(crate) mod query_view;
pub mod recovery;
pub mod repo_map;
pub mod rung;
pub mod scope;
pub mod snapshots;
pub mod stacked;
pub mod stat_memo;

pub mod ask;
pub mod semantic;
pub mod semantic_conflict;
pub mod viz;
pub mod workspace;
pub mod workspace_answer;
pub mod workspace_index;

// Embedder facade: a host that depends on `devmap-query` should not need a
// second path dependency merely to name the Store accepted by
// `StoreQueryEngine`, or to resolve the canonical store path. These re-export
// the exact crate instances used here.
pub use devmap_analyze;
pub use devmap_extract::paths;
pub use devmap_store;

pub use access::{
    access_mode_label, hydrate_access_edges, hydrate_reference_edge, AccessDirection,
    AccessHydrationReport, AccessQueryOptions, HydratedAccessEdge, DEFAULT_HYDRATION_FILE_BUDGET,
    UNRECORDED_ACCESS_LABEL,
};
pub use arch_check::{
    arch_check_report, ArchCheckOptions, ArchCheckReport, ArchDiffReport,
    DEFAULT_BOUNDARIES_CONFIG, DEFAULT_DIFF_EDGE_CAP,
};
pub use architecture::{
    build_architecture_report, merge_architecture_with_delta,
    merge_architecture_with_resolved_edges, ArchitectureEdge, ArchitectureLayer, ArchitectureQuery,
    ArchitectureReport, ArchitectureSubsystem, DEFAULT_ARCHITECTURE_BUDGET,
};
pub use artifacts::{
    artifact_stamp_path, should_regenerate, write_atomic, write_atomic_streaming,
    write_consumer_artifacts, write_consumer_artifacts_default, writer_identity, ArtifactCurrency,
    ArtifactFingerprint, ArtifactHooks, ArtifactRecord, ArtifactStamp, ArtifactWriteCancelled,
    ConsumerArtifactOutcome, ConsumerArtifactRequest, GuideRefreshMode, NoopArtifactHooks,
};
pub use ask::*;
pub use bounded::{
    bounded_reason, bounded_text, is_agent_unsafe, is_bidi_control, MAX_REASON_COMPONENT_BYTES,
};
pub use cancel::{cancelled_queries, Cancel, QueryCancelled};
pub use code_graph::{
    build_code_graph_value, build_graph_core_value, decode_compact, encode_compact,
    generate_code_graph_encodings, generate_code_graph_json, write_code_graph_atomically,
    write_verbose_code_graph_atomically, CODE_GRAPH_COMPACT_ENCODING, CODE_GRAPH_EXPORT_MAX_BYTES,
    CODE_GRAPH_SCHEMA_VERSION, CODE_GRAPH_TOP_LEVEL_KEYS, EDGE_KIND_LABELS,
};
pub use context_pack::{
    body_fts_path_for_store, is_context_pack_enabled, parse_exp_flag, BodyFtsBuildStats,
    ContextPackOmissions, ContextPackOptions, ContextPackReport, FocalSymbol, NeighborSkeleton,
    CONTEXT_PACK_DEFAULT_BUDGET, CONTEXT_PACK_DEFAULT_FOCAL_COUNT, CONTEXT_PACK_DEFAULT_HOPS,
    CONTEXT_PACK_DEFAULT_MAX_NODES, CONTEXT_PACK_DEFAULT_MIN_CONFIDENCE,
    CONTEXT_PACK_MAX_FOCAL_COUNT, CONTEXT_PACK_MAX_HOPS, CONTEXT_PACK_MAX_NODES,
    EXP_CONTEXT_PACK_ENV,
};
pub use devmap_analyze::SubsystemGranularity;
pub use diff_check::{
    diff_check_stacked, diff_check_store, is_diff_check_eligible, DiffCheckDegraded,
    DiffCheckFinding, DiffCheckFindingKind, DiffCheckOptions, DiffCheckReport,
};
pub use diff_fingerprint::{
    compare_diff_fingerprints, sketch_jaccard, DiffFileFingerprint, DiffFingerprint,
    DiffFingerprintComparison, DiffMatchKind, DiffSymbolChangeKind, DiffSymbolFingerprint,
    SymbolSignatureEntry, DEFAULT_TYPE3_JACCARD_THRESHOLD, DIFF_FINGERPRINT_MIN_NODES,
    DIFF_FINGERPRINT_SCHEMA_VERSION,
};
#[cfg(feature = "parse")]
pub use diff_fingerprint::{
    compute_diff_fingerprint, compute_diff_fingerprint_with_extra,
    compute_working_tree_diff_fingerprint, extract_file_symbol_signatures,
};
pub use doc_drift::{DocDriftFinding, DocDriftReport, DriftKind};
pub use engine::{
    budget_take, clone_group_tokens, clone_path_scope, god_file_tokens, god_node_tokens,
    graph_core_for_stacked, graph_core_for_stacked_cancellable, graph_core_for_store,
    graph_core_for_store_cancellable, hotspot_tokens, import_cycle_tokens, is_test_path,
    link_candidates, oversized_symbol_tokens, parse_clone_granularity, parse_clone_kind,
    parse_graph_intel_kind, resolved_edge_from_stored, traversal_starts,
    traversed_resolution_edges, workspace_search, CloneQueryOptions, DeadQueryOptions,
    DiagnosticsOptions, InvalidParameter, PathOutsideRepoRoot, QueryEngine, StoreQueryEngine,
    BYTES_PER_TOKEN, EVIDENCE_TEST_BUDGET_SHARE, EVIDENCE_TEST_DEPTH, MAX_NEIGHBOR_TARGETS,
    MAX_TOKEN_BUDGET, MAX_TRAVERSAL_DEPTH, PREVIEW_CALLER_MIN_CONFIDENCE,
};
pub use escape::{html_escape, render_symbol_label};
pub use evidence::{
    EvidenceFile, EvidencePack, EvidenceRole, EvidenceUnit, RankedEvidenceFile,
    EVIDENCE_MAX_RANKED_FILES,
};
pub use federate::{
    federate_clones, federate_clones_in, federate_clones_in_with_options,
    federate_clones_with_options, federate_clones_with_opts, federate_dead, federate_dead_filtered,
    federate_dead_in, federate_dead_in_filtered, federate_dead_with_opts,
    federate_dead_with_opts_filtered, federate_impact, federate_impact_in,
    federate_impact_in_with_hops, federate_impact_with_opts, federate_status, federate_status_in,
    federate_status_with_opts, FederateOptions, FederatedCloneGroup, FederatedCloneMember,
    FederatedCloneOptions, FederatedCloneReport, FederatedConsumerKind, FederatedDeadConsumer,
    FederatedDeadFilter, FederatedDeadReport, FederatedDefinition, FederatedDegradedRepo,
    FederatedExportLiveness, FederatedExportedSymbol, FederatedHitKind, FederatedImpactHit,
    FederatedImpactReport, FederatedInternalDeadSymbol, FederatedRepoSpec, FederatedRepoStatus,
    FederatedStatusReport, FederatedWorkspaceManifest, Freshness, OpenedWorkspace, RootConfinement,
    WorkspaceBound, DEFAULT_FEDERATE_LIMIT, MAX_FEDERATE_LIMIT, MAX_INTRA_REPO_EXPANSION_NODES,
    MAX_INTRA_REPO_HOPS, MAX_REEXPORT_HOPS,
};
pub use honesty::{HonestyCategory, HonestyCaveat, HonestySeverity, HonestySummary};
pub use hybrid::{
    fuse_calibrated, lexical_stale_caveat, lexical_unavailable_caveat, FusionConfig, ScoredPath,
    CALIBRATED_FUSION_K, CALIBRATED_MAX_SYMMETRIC_DEPTH, CALIBRATED_MIN_SYMMETRIC_DEPTH,
    CALIBRATED_OVERLAP_SCALE, CALIBRATED_PRIMARY_WEIGHT, CALIBRATED_SCORE_ALPHA,
    CALIBRATED_SECONDARY_WEIGHT, HYBRID_CANDIDATE_DEPTH,
};
pub use lean_tcb::{
    analyze_lean_tcb, audit_lean_tcb_tree, audit_lean_tcb_tree_with_mode, LeanKernelMode,
    LeanTcbDeclaration, LeanTcbFileAudit, LeanTcbFileDeclaration, LeanTcbFileHole, LeanTcbHole,
    LeanTcbHoleKind, LeanTcbReport, LeanTcbRole, LeanTcbSkippedPath, LeanTcbTreeReport,
    LeanVerificationTier, DEFAULT_MAX_LEAN_FILES,
};
pub use linguist::{palette, swatch, Swatch, LINGUIST_VERSION, NEUTRAL_COLOR};
pub use manifest::{
    generate_lean_manifest_json, generate_manifest, generate_manifest_with_edges,
    generate_manifest_with_edges_and_packages, resolve_manifest_output, write_manifest_atomically,
};
pub use map_preview::{
    build_preview_payload, fingerprint_for, render_map_preview_html, write_map_preview,
    FileAttribution,
};
pub use merge_queue::{
    plan_merge_queue, plan_merge_queue_from_targets,
    plan_merge_queue_from_targets_with_experiments, CompatibleBatch, ExternalConflictPair,
    MergeQueueConflictEdge, MergeQueuePlanOptions, MergeQueuePlanReport, MergeQueueTargetRisk,
    PrecollectedMergeTarget, DEFAULT_MERGE_QUEUE_BUDGET_MS, DEFAULT_MERGE_QUEUE_DIAGNOSTICS_LIMIT,
    DEFAULT_MERGE_QUEUE_MAX_TARGETS, MAX_MERGE_QUEUE_TARGETS,
};
pub use model::*;
pub use semantic_conflict::{
    analyze_pair_semantic_interference, collect_target_semantic_summary,
    parse_semantic_conflict_mode, semantic_conflict_mode, ExtractedCallSite,
    PairInterferenceResult, SemanticConflictMode, SemanticInterferenceFinding,
    SemanticInterferenceKind, SignatureDriftRecord, StateWriteRecord, TargetSemanticSummary,
    EXP_SEMANTIC_CONFLICT_ENV, MAX_SEMANTIC_FILES_PER_TARGET, MAX_SEMANTIC_FILE_BYTES,
    MAX_TWO_HOP_EXPANSIONS_PER_PAIR,
};
pub use snapshots::{
    semantic_snapshot_for_file, semantic_snapshots, semantic_snapshots_from_store, SemanticSnapshot,
};
pub use stacked::{
    base_generation_dir, bases_root_dir, gc_bases_best_effort, gc_bases_with_policy,
    gc_unused_bases, gc_unused_bases_waiting, legacy_base_store_anchor_root,
    provision_stacked_worktree, provision_stacked_worktree_with_gc, publish_base_snapshot,
    query_semantic_conflicts, refuse_legacy_base_store_ref,
    seed_derived_artifacts_and_reuse_caches, BaseKey, BaseManifest, FileRecord, GcBasesPolicy,
    GcBasesReport, StackLease, StackedStatus, StackedStore, StackedSyncReport, SyncTarget,
    BACKGROUND_GC_LOCK_WAIT, DEFAULT_AUTO_GC_MAX_REMOVALS, DEFAULT_AUTO_GC_TIME_BUDGET,
    DEFAULT_BASES_MAX_AGE, DEFAULT_BASES_MAX_BYTES, DEFAULT_GC_MAX_REMOVALS,
    DEFAULT_GC_TIME_BUDGET, DEFAULT_REBASE_DELTA_BYTES, DEFAULT_REBASE_DIRTY_FILES,
    DEFAULT_STAGE_GRACE_WINDOW, STACK_FORMAT_VERSION,
};
pub use workspace_index::{
    sync_workspace_index, workspace_index_path, WorkspaceSyncReport, WORKSPACE_INDEX_FILENAME,
    WORKSPACE_INDEX_SCHEMA_VERSION,
};

pub use access::{
    classify_edge as classify_edge_access_mode, narrow as narrow_by_access_modes,
    parse_access_modes, unrecorded_reason as access_unrecorded_reason, AccessAccounting,
};
pub use cas::{blake3_hash, CasAstStore, CAS_TOMBSTONE};
pub use devmap_resolve::model::AccessMode;
pub use overlay::{
    compare_dirty_bitmaps_with_csr, compare_dirty_bitmaps_with_csr_and_deltas,
    parse_old_side_ranges, resolve_hunk_touched_symbols, ConflictDeltaCallEdge, CsrDigestLookup,
    OldLineRange, OldSideHunk, OverlayEdge, RoaringBitmap, SemanticConflictsReport,
    SemanticSymbolLink, SemanticSymbolRef, TargetConflictDelta, WorktreeOverlay,
    DEFAULT_SEMANTIC_CONFLICTS_LIMIT, MAX_SEMANTIC_CONFLICTS_LIMIT,
};
pub use params::{
    DEFAULT_EXPLORE_LIMIT, DEFAULT_MIN_CONFIDENCE, DEFAULT_TOKEN_BUDGET, DEFAULT_WALK_DEPTH,
    MAX_EXPLORE_LIMIT, MAX_LISTED_ALTERNATIVES, NEIGHBOR_FAN_OUT_MULTIPLIER, RUNG_LABELS,
    SYMBOL_KIND_LABELS,
};
pub use repo_map::{
    build_repo_map, RepoMapQuery, RepoMapReport, RepoMapSymbol, DEFAULT_REPO_MAP_BUDGET,
};
pub use rung::{
    filter_by_rung, histogram as rung_histogram, LadderHistogram, ResolutionLadderTier, Rung,
    RungHistogram,
};
pub use scope::{
    missing_kind_message, NameQueryFilter, ResolvedScope, ScopeReport, SymbolScope,
    MAX_SCOPE_KINDS, MAX_SCOPE_LANGUAGES, MAX_SCOPE_PATHS,
};

/// Human-readable JSON type label (`"null"`, `"boolean"`, `"number"`, `"string"`,
/// `"array"`, `"object"`) for diagnostic messages.
pub fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Indefinite-article form of [`json_value_kind`] (`"null"`, `"a boolean"`,
/// `"a number"`, `"a string"`, `"an array"`, `"an object"`).
pub fn json_value_kind_article(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

#[cfg(test)]
mod kind_tests {
    use super::{json_value_kind, json_value_kind_article};
    use serde_json::json;

    #[test]
    fn json_value_kind_covers_every_variant() {
        let cases = [
            (json!(null), "null", "null"),
            (json!(true), "boolean", "a boolean"),
            (json!(42), "number", "a number"),
            (json!("hi"), "string", "a string"),
            (json!([1]), "array", "an array"),
            (json!({"a": 1}), "object", "an object"),
        ];
        for (value, bare, article) in cases {
            assert_eq!(json_value_kind(&value), bare);
            assert_eq!(json_value_kind_article(&value), article);
        }
    }
}
