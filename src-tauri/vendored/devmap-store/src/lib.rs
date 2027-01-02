#[cfg(test)]
include!("../../testsupport/scratch.rs");

pub mod architecture;
pub mod ask_fts;
pub(crate) mod attribution_chunks;
pub mod coverage;
pub mod csr;
pub mod db;
pub mod delta;
pub mod disk_space;
pub mod edge_index;
pub mod index_state;
// The extraction and resolution-reuse caches belong to the *build* path: they
// need the parsing frontend to produce what they cache. A read-only consumer
// never touches them.
#[cfg(feature = "parse")]
pub mod extract_cache;
pub mod full_text;
pub(crate) mod payload_codec;
#[cfg(feature = "parse")]
pub mod payload_stage;
#[cfg(feature = "parse")]
pub mod reuse_cache;
pub(crate) mod route_site_rows;
pub mod schema;
pub mod scoped_attribution;
pub mod seed;
pub mod source_identities;
pub mod strip;
pub mod summary_snapshot;
#[cfg(test)]
#[path = "../tests/support/v45_shape.rs"]
mod v45_shape;

pub use payload_codec::{compress_json_frame, inflate_json_frame};

pub use architecture::{
    derive_generation_architecture, derive_generation_architecture_view, StoredArchitecture,
    StoredFileSubsystem, StoredLayer, StoredSubsystem, StoredSubsystemEdge,
};
pub use delta::{
    DeltaArchitectureOverrides, DeltaBatchOp, DeltaBusy, DeltaDamaged, DeltaEdgeRecord,
    DeltaFileRecord, DeltaFileSubsystemRecord, DeltaScopedAttributionBucketRecord, DeltaSnapshot,
    DeltaStore, DeltaSubsystemEdgeRecord, DeltaSymbolRecord, DEFAULT_READ_WAIT,
};

pub use coverage::{
    add_manifest_refusals, discovery_refusals, excluded_by_policy_inventory, over_limit_inventory,
    refusal_inventory, unindexed_manifest_inventory, CoverageGapCategorySummary,
    CoverageGapPathEntry, CoverageGapRow, CoverageGapSample, CoverageGapSummary, CoverageGaps,
    DiscoveryInventory, DiscoveryRefusal, OverLimitGapEntry, PartialParseGap, COVERAGE_GAP_SAMPLE,
    GAP_DISCOVERY_REFUSED, GAP_EXCLUDED_BY_POLICY, GAP_OVER_LIMIT, GAP_RESOLUTION_BUDGET,
    GAP_UNINDEXED_MANIFEST,
};
pub use csr::{
    AtomicGraphHandle, CsrFileChanged, CsrGraphReader, CsrGraphWriter, CsrHashEntry,
    CsrHashMatches, CsrHeader, CsrNodeRecord, CsrUnsupportedVersion, FastBitSet,
    IncrementalDigestEngine, CSR_FLAG_HASH_INDICES, DC_GRAPH_MAGIC, DC_GRAPH_VERSION,
};
pub use db::EXPORTS_ON_REQUEST;
pub use db::{
    checked_min_confidence, current_git_head, resolve_base_branch_head_shas,
    resolver_snapshot_sidecar_path, AskFtsCandidate, AskFtsOptions, AskFtsPage, BuildHistoryRow,
    CallersPage, CypherEdgeRow, CypherNodeRow, DeadFilter, DeadPage, DeltaGenerationPersist,
    DeltaResolverPatchPersist, FileEdges, FileSymbolsPage, GenerationKindStats, GenerationSidecars,
    GenerationWriteOpts, KeywordNarrowing, LiteralPage, MissingDeclaredIndexes,
    MultiFileSymbolsPage, NoRoomForUpgrade, PageSizeConversion, PendingClaim, PendingEnqueueReport,
    PendingReconcile, PendingSupersede, PendingWatermark, PersistFastPathStats,
    PrecomputedIntelMeta, QuerySourceFreshness, ReaderMemory, ResolverStamp, SearchNarrowing,
    SearchPage, SourceTreeDelta, Store, StoreHealthSummary, StoreStatus, StoredEdge, StoredFile,
    StoredGraphNode, StoredGraphRoute, StoredLiteral, StoredRouteSite, StoredRouteSiteScan,
    StoredSnapshotFile, StoredSnapshotSymbol, StoredSymbol, StoredSymbolDefinition,
    StreamedDeltaFileState, TempBlobFile, UnresolvedSiteRow, UnresolvedSitesByName,
    UnsupportedSchema, VacuumAction, VacuumOutcome, WalCheckpointMode, WalCheckpointResult,
    WriteBreakdown, WriterLock, WriterLockHeld, WriterLockWait,
    DELTA_RESOLVER_PATCH_COMPACT_THRESHOLD, MAX_PENDING_ATTEMPTS, RESOLVER_NEWER_REASON,
    RESOLVER_SNAPSHOT_SIDECAR_NAME, UNAVAILABLE_HEAD,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use db::{count_query_reads, interruption, QueryReadCounts};
#[cfg(feature = "parse")]
pub use db::{
    encode_resolver_snapshot_zst, encode_resolver_snapshot_zst_to_temp_file, encode_seam_state_zst,
    release_freed_heap_pages, serialize_delta_limits_json, serialize_delta_usage_json,
    store_names_its_resolver_snapshot,
};
pub use devmap_analyze::ResolutionRate;
pub use devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH;
pub use edge_index::{
    edge_kind_from_stored, edge_resolution, resolution_kind_from_stored, resolution_kind_label,
    DirectedEdges, EdgeResolution, GenerationEdges, ResolutionSource, StoredResolutionKind,
    UnknownEdgeKind, UnknownResolutionKind,
};
#[cfg(feature = "parse")]
pub use extract_cache::{
    extract_scanned_cached, extract_scanned_cached_with_progress, extract_scanned_for_generation,
    extract_selective_for_generation, extract_selective_from_sources, extract_tree_cached,
    extract_tree_cached_with_report, load_cached_extractions_by_hash,
};
pub use index_state::{IndexError, IndexState, RecoveryAction};
pub use schema::*;
pub use scoped_attribution::{
    build_scoped_attribution_buckets, build_scoped_attribution_buckets_view, AttributionScopeKind,
    ScopedAttributionBucket, ScopedAttributionIndex, ScopedAttributionSite,
    ScopedAttributionStreamBuilder, ScopedBucketKey,
};
pub use seed::{snapshot_files, STORE_FILE_NAME};
pub use summary_snapshot::{
    GenerationSummarySnapshot, GenerationSummarySnapshotBuilder, SummaryFileInput, SummaryFileMeta,
    SummaryUnattributedSite, SummaryUnresolvedInput, SUMMARY_SNAPSHOT_FORMAT_VERSION,
    SUMMARY_UNATTRIBUTED_SITES_PER_KEY,
};
