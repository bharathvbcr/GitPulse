pub mod arch;
pub mod bloat;
pub mod clones;
pub mod clustering;
pub mod dead_clusters;
pub mod dead_tier;
mod edit_shape;
pub mod graph_intel;
pub mod incremental;
pub mod liveness;
pub mod model;
pub mod pdg;
// The producer for `pdg`: source in, `FunctionPdgInput` out. Behind `parse`,
// because it needs a grammar — the whole module, not only its entry point:
// the sink table and its helpers have no reader without one, and left outside
// the gate they were four warnings the embedder shape carried for nobody.
#[cfg(feature = "parse")]
pub mod pdgsrc;
pub mod record_identity;
pub mod resolution_rate;
pub mod scoping;
pub mod traversal;
pub mod unwired;

pub use scoping::*;

pub use arch::{
    analyze_architecture, analyze_architecture_with_context,
    analyze_architecture_with_context_view, diff_architecture, diff_architecture_with_context,
    infer_layer, infer_subsystem, is_architectural_edge_kind, is_excluded_cycle_path,
    is_module_barrel, layer_rank, normalize_go_package_target, resolve_subsystem_with_context,
    ArchAnalysis, ArchContext, ArchDiff, BoundaryConfig, BoundaryDefaults, BoundaryRule,
    BoundaryViolation, RuleAction, SubsystemCycle, SubsystemDef, SubsystemEdge,
    SubsystemGranularity, DEFAULT_LAYER_DIRECTION_ACTION, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE,
    SUBSYSTEM_CYCLE_CAP, SUBSYSTEM_CYCLE_EDGE_CAP,
};
pub use bloat::{
    analyze_bloat, analyze_bloat_with_context, symbol_sizes_from_extractions, BloatOptions,
    BloatSummary, BloatThresholds, GodFile, OversizedSymbol, SymbolSizeRecord,
    DEFAULT_MIN_BODY_NODES, DEFAULT_MIN_EXPORTED_SYMBOLS, DEFAULT_MIN_FILE_BODY_NODES,
    DEFAULT_MIN_FILE_BYTES, DEFAULT_MIN_FILE_SYMBOLS, DEFAULT_MIN_SYMBOL_BYTES,
};
pub use clones::{
    block_candidates_from_extractions, candidates_from_extractions, clone_coverage,
    clone_group_confidence, clone_signatures_under, group_clones, group_clones_with_options,
    path_is_under, CloneCandidate, CloneCoverage, CloneGranularity, CloneGroup, CloneGroupOptions,
    CloneKind, CloneMember, CloneSignatureFilter, CloneSummary, StreamingCloneAggregator,
    DEFAULT_NEAR_MIN_SIMILARITY, MAX_LSH_BUCKET, MAX_LSH_COMPARISONS_PER_SHARD,
};
pub use clustering::{detect_communities, detect_communities_with_packages, CommunityDetection};
pub use dead_clusters::{
    dead_clusters, merge_partitioned_dead_clusters, summarize_repo_scc, DeadClusterReport,
    DeadClusterScan, FileDeclDep, QuotientNode, RepoFileDeclSummary, RepoSccSummary, SinkSccNode,
    UnreachableFileEntry, DEAD_CLUSTER_CAP, DEAD_CLUSTER_CONFIDENCE, DEAD_CLUSTER_MEMBER_CAP,
    DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
};
pub use graph_intel::{
    compute_precomputed_intel, compute_precomputed_intel_view, god_node_path_and_name, graph_intel,
    graph_intel_with_options, graph_intel_with_sizes, score_hotspots_from_coupling, FileChurn,
    FileCouplingRecord, GodNode, GraphIntel, GraphIntelCaps, Hotspot, ImportCycle,
    PrecomputedGraphIntel, GOD_NODE_CAP, HOTSPOT_CAP, IMPORT_CYCLE_CAP,
};
pub use incremental::{
    analyze_incremental, analyze_incremental_view, files_with_moved_resolution,
    try_analyze_incremental_scoped, update_precomputed_intel_incremental,
    update_resolution_rate_incremental, IncrementalAnalysisInput, IncrementalAnalysisOutcome,
    IncrementalFallbackReason, ScopedIncrementalAnalysisInput,
};
pub use liveness::{
    analyze_liveness, analyze_liveness_with_coverage, classify_confident_scope,
    confident_tier_eligible, confident_tier_eligible_any, confident_tier_scopes,
    confident_tier_unproven_reason, earned_confident_tier, exempt_symbol_names, exemption_token,
    extraction_coverage, extraction_gaps, language_can_reference, partial_parse_severity,
    ConfidentScope, DiscoveryCoverage, ExtractionCoverage, ExtractionGap, ExtractionGapEntry,
    LivenessOutcome, CALL_BLIND_REASON, CONFIDENT_TIER_ELIGIBLE, CONFIDENT_TIER_UNPROVEN,
    COVERAGE_LOSS_CONFIDENCE_CAP, COVERAGE_LOSS_REASON, EXPORTED_NOT_EXAMINED_REASON,
    EXPORTED_UNREFERENCED, EXTERNAL_SUPERTYPE, FILE_EXEMPT_REASON, GO_BUILD_VARIANT_REASON,
    GO_STD_INTERFACE_REASON, GO_TYPE_MENTION_REASON, GO_VALUE_MENTION_REASON,
    HIGHEST_DEGRADED_CONFIDENCE, NAMESPACE_READ_UNEXTRACTED, OBJECT_LITERAL_MEMBER,
    ONLY_DEAD_CALLERS_REASON, TEST_SCOPE_EXEMPT_REASON, TRANSITIVE_DEAD_CONFIDENCE,
    UNPROVEN_TIER_CONFIDENCE, UNRESOLVED_NAMESAKE_REASON, VISIBILITY_TOKENS,
};
pub use model::*;
pub use pdg::*;
pub use resolution_rate::{resolution_rate, LanguageResolution, Permille, ResolutionRate};
pub use traversal::*;
pub use unwired::{
    calibrate_unwired_confidence, extract_unwired_repo_summary, extract_wiring_file_edges,
    unwired_candidates, unwired_candidates_from_summaries, UnwiredCandidate, UnwiredExcluded,
    UnwiredFileSummary, UnwiredReason, UnwiredScan, UNWIRED_DIRECT_CONFIDENCE,
    UNWIRED_ISOLATED_CYCLE_CONFIDENCE, UNWIRED_LEGACY_CONFIDENCE, UNWIRED_PEELED_CHAIN_CONFIDENCE,
};

use devmap_extract::model::*;
use devmap_resolve::interned::ResolutionView;
use devmap_resolve::model::*;

/// Analyse a corpus that was handed to us directly, with no discovery step.
///
/// Correct for callers that build their own `extractions` — the single-file
/// preview path, and tests. A caller that walked a tree must use
/// [`analyze_with_discovery`] instead and pass what discovery refused, or the
/// summary will report full coverage of a corpus it never fully saw.
pub fn analyze(extractions: &[Extraction], resolution: &ResolutionResult) -> AnalysisSummary {
    analyze_with_discovery(extractions, resolution, DiscoveryCoverage::none())
}

/// Analyse a corpus, told what discovery refused before extraction saw it.
///
/// The refusal count cannot be recovered from `extractions`: a file discovery
/// turned away has no `Extraction` at all. That is why the gap survived the fix
/// which closed the parse-failure half of the same rule — every check was
/// computed from the slice, and the slice is exactly what the missing files are
/// missing from.
pub fn analyze_with_discovery(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    discovery: DiscoveryCoverage,
) -> AnalysisSummary {
    analyze_with_packages(extractions, resolution, discovery, None)
}

/// Analyse a corpus with discovery coverage and optional normalized package
/// boundaries so community detection anchors primary subsystems to declared
/// packages rather than leaf directories.
pub fn analyze_with_packages(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    discovery: DiscoveryCoverage,
    packages: Option<&devmap_extract::PackageManifestSet>,
) -> AnalysisSummary {
    analyze_with_packages_view(extractions, resolution, discovery, packages, None)
}

/// Analyse a corpus over any [`ResolutionView`], with optional precomputed
/// [`CloneCoverage`] (for builds whose Stage 1 already computed clone coverage
/// before projecting extractions).
pub fn analyze_with_packages_view<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    discovery: DiscoveryCoverage,
    packages: Option<&devmap_extract::PackageManifestSet>,
    precomputed_clone_coverage: Option<CloneCoverage>,
) -> AnalysisSummary {
    analyze_with_packages_inner(
        extractions,
        resolution,
        None,
        None,
        discovery,
        packages,
        precomputed_clone_coverage,
    )
}

/// Streaming variant of [`analyze_with_packages_view`] that consumes a compact
/// [`devmap_resolve::UnresolvedAnalysisSummary`] instead of requiring the full
/// `resolution.unresolved` vector in heap memory.
pub fn analyze_with_packages_streaming<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    unresolved_summary: &devmap_resolve::UnresolvedAnalysisSummary,
    site_byte_lookup: Option<liveness::SiteByteLookup<'_>>,
    discovery: DiscoveryCoverage,
    packages: Option<&devmap_extract::PackageManifestSet>,
    precomputed_clone_coverage: Option<CloneCoverage>,
) -> AnalysisSummary {
    analyze_with_packages_inner(
        extractions,
        resolution,
        Some(unresolved_summary),
        site_byte_lookup,
        discovery,
        packages,
        precomputed_clone_coverage,
    )
}

fn analyze_with_packages_inner<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    unresolved_summary: Option<&devmap_resolve::UnresolvedAnalysisSummary>,
    site_byte_lookup: Option<liveness::SiteByteLookup<'_>>,
    discovery: DiscoveryCoverage,
    packages: Option<&devmap_extract::PackageManifestSet>,
    precomputed_clone_coverage: Option<CloneCoverage>,
) -> AnalysisSummary {
    let discovery_refused_files = discovery.refused_files();
    let over_limit_files = discovery.over_limit_files();
    let liveness = match unresolved_summary {
        Some(summary) => liveness::analyze_liveness_with_coverage_streaming_view(
            extractions,
            resolution,
            summary,
            site_byte_lookup,
            discovery,
        ),
        None => {
            crate::liveness::analyze_liveness_with_coverage_view(extractions, resolution, discovery)
        }
    };
    let dead_symbols = liveness.reports;
    let detection =
        crate::clustering::detect_communities_with_packages_view(extractions, resolution, packages);
    let clone_coverage = precomputed_clone_coverage.unwrap_or_else(|| clone_coverage(extractions));
    let budget_reason = match unresolved_summary {
        Some(summary) => resolution_budget_reason_from_gaps(&summary.budget_gaps),
        None => resolution_budget_reason(resolution),
    };
    let corpus_wide = detection.degraded.is_some() || budget_reason.is_some();
    let status = match combine_reasons(
        combine_reasons(
            detection.degraded.clone(),
            liveness.coverage.degraded_reason(),
        ),
        budget_reason,
    ) {
        None => AnalysisStatus::Ok,
        Some(reason) => AnalysisStatus::Partial { reason },
    };
    let partial_causes = matches!(status, AnalysisStatus::Partial { .. }).then(|| PartialCauses {
        parse_failed: liveness.coverage.parse_failed_files,
        pattern_recovered: liveness.coverage.pattern_recovered_files,
        call_blind: liveness.coverage.call_blind_files,
        over_limit: liveness.coverage.over_limit_files,
        partial_charged: liveness.coverage.partial_parse_files,
        discovery_refused: discovery_refused_files,
        corpus_wide,
    });

    let total_symbols = extractions.iter().map(|e| e.symbols.len()).sum();
    let unresolved_calls = unresolved_summary
        .map(|s| s.total_unresolved)
        .unwrap_or_else(|| resolution.unresolved_len());
    let resolution_rate = match unresolved_summary {
        Some(summary) => crate::resolution_rate::resolution_rate_with_summary_view(
            extractions,
            resolution,
            summary,
        ),
        None => crate::resolution_rate::resolution_rate_view(extractions, resolution),
    };

    AnalysisSummary {
        total_files: extractions.len(),
        total_symbols,
        total_edges: resolution.edges_len(),
        dead_symbols,
        communities: detection.communities,
        status,
        partial_causes,
        unresolved_calls,
        clone_coverage,
        discovery_refused_files,
        over_limit_files,
        // Computed here rather than in the CLI so every consumer of a summary
        // reads one number: the CLI renders it, the store persists it, and the
        // Python ratchet fences it. A rate computed at the point of printing is
        // a rate nothing else can ratchet.
        resolution_rate,
        // Under a *stricter* coverage ceiling than every other verdict, because
        // the claim is stronger: a cluster finding is wrong outright if one
        // call edge into the component was missed, where the same missed edge
        // costs a single-symbol finding only itself. `cap_cluster` prices that
        // by compounding the ceiling over the membership, so a forty-symbol
        // cluster in a five-percent-blind corpus is no longer priced the same
        // as a two-symbol cluster in a corpus that is one file short.
        dead_clusters: {
            let mut scan = crate::dead_clusters::dead_clusters_with_peeled(
                extractions,
                resolution,
                &liveness.exempt_names,
                &liveness.unresolved_names,
                &liveness.peeled_dead_names,
            );
            let degraded = !liveness.coverage.is_complete();
            for cluster in &mut scan.clusters {
                cluster.confidence = liveness
                    .coverage
                    .cap_cluster(cluster.confidence, cluster.size);
                // The reason has to move with the number. It said "reached by
                // nothing outside the component" — an absolute claim — beside a
                // confidence the coverage hole had already demoted, so a reader
                // taking the prose at face value saw no caveat at all. The
                // single-symbol path swaps in `COVERAGE_LOSS_REASON` for exactly
                // this; a cluster is the *stronger* claim and had the weaker
                // disclosure.
                if degraded {
                    cluster.reason.push_str(
                        " — but call extraction did not cover every file, and one \
                         missed call edge into this component makes the whole \
                         finding wrong",
                    );
                }
            }
            let cluster_conf_by_id: std::collections::HashMap<u32, f32> = scan
                .clusters
                .iter()
                .map(|c| (c.cluster_id, c.confidence))
                .collect();
            for entry in &mut scan.unreachable_files_detailed {
                if let Some(capped) = entry
                    .cluster_id
                    .and_then(|cid| cluster_conf_by_id.get(&cid).copied())
                {
                    entry.confidence = entry.confidence.min(capped);
                } else if degraded {
                    entry.confidence = liveness.coverage.cap(entry.confidence);
                }
            }
            scan
        },
        unwired: Some(crate::unwired::unwired_candidates_view(
            extractions,
            resolution,
        )),
    }
}

/// Why the resolution itself is incomplete, or `None` when no budget cut it.
///
/// One sentence per exceeded budget, from the same
/// [`devmap_resolve::ResolutionBudgetGap::describe`] the stored coverage-gap row
/// and the build's stderr line use, so the three cannot word the loss
/// differently.
fn resolution_budget_reason<R: ResolutionView>(resolution: &R) -> Option<String> {
    let gaps = resolution.budget_gaps_view();
    resolution_budget_reason_from_gaps(&gaps)
}

fn resolution_budget_reason_from_gaps(
    gaps: &[devmap_resolve::ResolutionBudgetGap],
) -> Option<String> {
    if gaps.is_empty() {
        return None;
    }
    let sentences: Vec<String> = gaps.iter().map(|gap| gap.describe()).collect();
    Some(format!(
        "resolution was capped by a budget, so some ambiguous call sites carry a partial \
         candidate list or none: {}",
        sentences.join("; ")
    ))
}

/// Join two "why this answer is qualified" reasons, keeping `None` when
/// neither fired.
///
/// `None` is load-bearing: here it is the only value that produces
/// `AnalysisStatus::Ok`, and therefore `graph_degraded: false` and
/// `analysis_status: "ok"`. A clean corpus whose partition converged must
/// still report exactly that, or the flag stops meaning anything.
///
/// Concatenated rather than ranked, and public for the same reason: a reader
/// acting on a degraded answer needs every reason it holds, not the first one
/// that happened to fire, and the query layer qualifies its dead-symbol
/// answers with exactly this pair-of-reasons shape.
pub fn combine_reasons(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (None, None) => None,
        (Some(reason), None) | (None, Some(reason)) => Some(reason),
        (Some(first), Some(second)) => Some(format!("{first}; {second}")),
    }
}
