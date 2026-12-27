//! Shared DevMap wire contract and JSON Schema builders.
//!
//! Single owner for the envelope types, status readiness contract, repository
//! attribution, dead-symbol diagnostics, preview delta schema, and runtime
//! `outputSchema` validation consumed by standalone `devmap mcp`, `devmap` CLI,
//! and `waylode-mcp` (via vendored `devmap-query` with `default-features = false`).
//!
//! Zero tree-sitter or transport dependencies: every type and schema builder
//! here compiles cleanly under `--no-default-features`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub use crate::model::{Response as BudgetedEnvelope, SourceFreshness};

/// Host status contract version.
///
/// Bumped from `1` to `2` when `source_freshness` transitioned from a nullable
/// boolean to the 4-field [`SourceFreshness`] object (`fresh`, `generation_id`,
/// `reason`, `verified_age_ms`). Legacy boolean readers can read
/// `source_freshness_verified` during the deprecation window.
///
/// Bumped from `2` to `3` when `access_result` and `writers_result` retyped
/// `walk_incomplete` from a boolean to a nullable string (`["string", "null"]`)
/// and removed `items` and `walk_incomplete_reason` (see `protocols/devmap/stdio.v3.json`).
///
/// Bumped from `3` to `4` when `protocols/devmap/stdio.v4.json` added
/// `repo_map_result` and `lean_tcb_result` and unified `walk_incomplete` to
/// nullable string (`["string", "null"]`) across all `devmap --json` structs
/// and `DevMapCompletenessEnvelope` v2.
pub const HOST_CONTRACT_VERSION: u32 = 4;

/// Canonical required fields on a budgeted query envelope (`devmap-serve`).
pub const CANONICAL_ENVELOPE_REQUIRED_FIELDS: &[&str] = &[
    "source_freshness",
    "items",
    "shown",
    "hidden",
    "total",
    "truncated",
    "tokens_used",
    "resolution",
    "repository",
];

/// Canonical required fields on a Waylode `CodeintelResponse<T>` envelope.
pub const CANONICAL_CODEINTEL_ENVELOPE_REQUIRED_FIELDS: &[&str] = &[
    "source_freshness",
    "available",
    "items",
    "total",
    "shown",
    "hidden",
    "truncated",
    "repository",
];

/// Canonical required readiness fields shared across `devmap_status` on
/// `waylode-mcp`, `devmap_status` on standalone `devmap mcp`, and
/// `devmap status --json`.
pub const CANONICAL_STATUS_REQUIRED_FIELDS: &[&str] = &[
    "index_state",
    "query_ready",
    "is_fresh",
    "rebuild_required",
    "schema_outdated",
    "degraded_reason",
    "source_freshness",
    "repository",
];

/// Canonical dead-symbol envelope diagnostic fields.
pub const CANONICAL_DEAD_SYMBOL_ENVELOPE_FIELDS: &[&str] = &[
    "dead_clusters",
    "dead_clusters_truncated",
    "dead_clusters_incomplete",
    "excluded",
    "unreachable_files",
    "unwired_candidates",
    "unwired_excluded",
    "unwired_incomplete",
];

/// Canonical preview delta fields returned by `devmap preview` and proxied by
/// `waylode-mcp`.
pub const CANONICAL_PREVIEW_DELTA_FIELDS: &[&str] = &[
    "file_path",
    "parse_status",
    "delta_available",
    "file_is_indexed",
    "compared_against",
    "degraded_reason",
    "symbols",
    "bodies_not_compared",
    "ambiguous_callers",
    "broken_callers",
];

/// Repository identity attached to every MCP tool response so agents can verify
/// `repository.root` before trusting graph answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryAttribution {
    pub root: String,
    pub store: Option<String>,
    pub resolved_from: String,
}

impl RepositoryAttribution {
    pub fn new(
        root: impl Into<String>,
        store: Option<String>,
        resolved_from: impl Into<String>,
    ) -> Self {
        Self {
            root: root.into(),
            store,
            resolved_from: resolved_from.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "root": self.root,
            "store": self.store,
            "resolved_from": self.resolved_from,
        })
    }
}

/// Canonical status readiness contract shared across CLI and MCP surfaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalStatus {
    pub query_ready: bool,
    pub is_fresh: bool,
    pub rebuild_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild_reason: Option<String>,
    pub schema_outdated: bool,
    pub degraded_reason: Option<String>,
    pub source_freshness: SourceFreshness,
    /// Legacy boolean compatibility alias during the v1 -> v2 deprecation window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_freshness_verified: Option<bool>,
    pub host_contract_version: u32,
    pub generation_id: Option<u32>,
    pub pending_count: usize,
    pub node_count: usize,
    pub edge_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analyzer_freshness: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_schema_version: Option<i32>,
}

/// Build the canonical 4-field [`SourceFreshness`] object for a status response.
pub fn status_source_freshness(
    fresh: Option<bool>,
    generation_id: Option<u32>,
    reason: Option<String>,
) -> SourceFreshness {
    match fresh {
        Some(true) => SourceFreshness {
            fresh: Some(true),
            generation_id,
            reason: None,
            verified_age_ms: Some(0),
        },
        Some(false) => SourceFreshness {
            fresh: Some(false),
            generation_id,
            reason: reason
                .or_else(|| Some("working tree differs from indexed generation".to_string())),
            verified_age_ms: Some(0),
        },
        None => SourceFreshness {
            fresh: None,
            generation_id,
            reason: reason
                .or_else(|| Some("whole-tree source freshness was not verified".to_string())),
            verified_age_ms: None,
        },
    }
}

/// JSON Schema for the 4-field [`SourceFreshness`] object.
pub fn source_freshness_schema() -> Value {
    json!({
        "type": "object",
        "description": "Whole-tree source freshness for the answered generation. `fresh: null` plus `reason` means the check did not run — never infer freshness from absence.",
        "properties": {
            "fresh": {"type": ["boolean", "null"]},
            "generation_id": {"type": ["integer", "null"]},
            "reason": {"type": ["string", "null"]},
            "verified_age_ms": {"type": ["integer", "null"]}
        },
        "required": ["fresh"]
    })
}

/// JSON Schema for [`RepositoryAttribution`].
pub fn repository_output_schema() -> Value {
    json!({
        "type": "object",
        "description": "Which repository or workspace root this answer was read from. Check `root` before trusting the payload — one MCP process is shared across workspace tabs. `store` is null when a workspace tool answers from an unindexed workspace root holding `.devmap/workspace.json` without a root SQLite database.",
        "properties": {
            "root": {"type": "string"},
            "store": {"type": ["string", "null"]},
            "resolved_from": {"type": "string"}
        },
        "required": ["root", "store", "resolved_from"]
    })
}

/// JSON Schema for [`crate::honesty::HonestySummary`].
pub fn honesty_summary_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "description": "Typed honesty caveats rolled up from inner sections; omitted when there are no caveats.",
        "properties": {
            "caveats": { "type": "array" },
            "omitted_by_depth": { "type": "object" }
        }
    })
}

/// Attach the shared top-level [`crate::model::CompositeCompleteness`] fields
/// (`truncated`, `walk_incomplete`, `honesty`, `source_freshness`) to a
/// composite tool's `outputSchema`.
///
/// Marks `truncated` and `source_freshness` as required while keeping
/// `walk_incomplete` and `honesty` optional so clean answers can omit them.
pub fn with_composite_completeness_schema(mut schema: Value) -> Value {
    let Some(object) = schema.as_object_mut() else {
        return schema;
    };
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert(
            "truncated".into(),
            json!({
                "type": "boolean",
                "description": "True when any inner budgeted section was trimmed by the token budget."
            }),
        );
        properties.insert(
            "walk_incomplete".into(),
            json!({
                "type": ["string", "null"],
                "description": "Deduplicated incompleteness summary rolled up from inner sections; omitted when complete."
            }),
        );
        properties.insert("honesty".into(), honesty_summary_schema());
        properties.insert("source_freshness".into(), source_freshness_schema());
    }
    match object.get_mut("required") {
        Some(Value::Array(required)) => {
            for field in ["truncated", "source_freshness"] {
                if !required.iter().any(|value| value.as_str() == Some(field)) {
                    required.push(json!(field));
                }
            }
        }
        _ => {
            object.insert("required".into(), json!(["truncated", "source_freshness"]));
        }
    }
    schema
}

/// Attach `repository` attribution as a required property on a tool's `outputSchema`.
pub fn with_repository_output(mut schema: Value) -> Value {
    let Some(object) = schema.as_object_mut() else {
        return schema;
    };
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert("repository".into(), repository_output_schema());
    }
    match object.get_mut("required") {
        Some(Value::Array(required)) => {
            if !required
                .iter()
                .any(|value| value.as_str() == Some("repository"))
            {
                required.push(json!("repository"));
            }
        }
        _ => {
            object.insert("required".into(), json!(["repository"]));
        }
    }
    schema
}

/// JSON Schema for `devmap_query::Response<T>` (standalone `devmap mcp`).
pub fn budgeted_envelope_schema(items_description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_freshness": source_freshness_schema(),
            "items": {"type": "array", "description": items_description},
            "shown": {"type": "integer", "description": "Entries present in `items`."},
            "hidden": {"type": "integer",
                "description": "Entries the token budget withheld. Non-zero means this answer is a prefix, not a set."},
            "total": {"type": "integer",
                "description": "What a complete answer would have held: shown + hidden."},
            "truncated": {"type": "boolean",
                "description": "True when the budget cut the answer. An empty `items` with `truncated` false is 'nothing matched'; with it true it is 'nothing fitted'."},
            "tokens_used": {"type": "integer"},
            "resolution": {"type": ["string", "object"],
                "description": "\"Available\", or {\"Unavailable\": {\"reason\": …}} when symbol resolution could not run for this generation — in which case an empty answer says nothing about the code."},
            "walk_incomplete": {"type": ["string", "null"],
                "description": "Present only when the *producer* stopped early — a depth cap, a cancellation — as distinct from the budgeter trimming a complete set. Its presence means the answer is partial by an unknown amount, which `hidden` cannot express."},
            "note": {"type": ["string", "null"],
                "description": "Present when a complete answer has something worth reading — for `deps`, an empty list over a target that has callers, or edges hidden by `min_rung`. It is information, not a warning: it never means the answer is partial."},
            "rungs": {"type": ["object", "null"],
                "description": "Edge distribution across resolution rungs before any `min_rung` filter."},
            "unresolved_namesakes": {"type": ["object", "null"],
                "description": "Unresolved call sites whose callee matches the target name."},
            "scope": {"type": ["object", "null"],
                "description": "Present when a path, language or kind filter was applied."}
        },
        "required": ["source_freshness", "items", "shown", "hidden", "total", "truncated", "tokens_used", "resolution"],
        "additionalProperties": true
    })
}

/// JSON Schema for Waylode's `CodeintelResponse<T>` envelope (without top-level
/// `repository`, so it can be used both for nested envelopes and wrapped with
/// [`with_repository_output`] for top-level tool responses).
pub fn codeintel_envelope_schema(item: Option<Value>) -> Value {
    let items_prop = match item {
        Some(item_schema) => json!({ "type": "array", "items": item_schema }),
        None => json!({ "type": "array" }),
    };
    json!({
        "type": "object",
        "properties": {
            "source_freshness": source_freshness_schema(),
            "available": { "type": "boolean" },
            "reason": { "type": ["string", "null"] },
            "items": items_prop,
            "total": { "type": "integer", "minimum": 0 },
            "shown": { "type": "integer", "minimum": 0 },
            "hidden": { "type": "integer", "minimum": 0,
                "description": "Entries withheld by the token budget (shown + hidden == total)." },
            "truncated": { "type": "boolean" },
            "walk_incomplete": { "type": ["string", "null"],
                "description": "Present only when the producer stopped early — distinct from budget truncation." },
            "note": { "type": ["string", "null"],
                "description": "Informational note on a complete answer; never means partial." },
            "overlay_note": { "type": ["string", "null"],
                "description": "Present when uncommitted-overlay symbols were included by a fallback scan, or the overlay or live change list was unreadable, failed or capped." },
            "rungs": { "type": ["object", "null"] },
            "unresolved_namesakes": { "type": ["object", "null"] },
            "scope": { "type": ["object", "null"] }
        },
        "required": ["source_freshness", "available", "items", "total", "shown", "hidden", "truncated"],
        "additionalProperties": true
    })
}

/// JSON Schema builder for composite Waylode responses (`clones`, `explore`,
/// `affected_tests`, `ask_evidence`, `preview`): adds `available`, `reason`,
/// `additionalProperties: true`, and required `repository` attribution.
pub fn composite_response_schema(mut properties: Value, required: &[&str]) -> Value {
    let base = properties
        .as_object_mut()
        .expect("composite_response_schema expects an object of properties");
    base.insert("available".into(), json!({ "type": "boolean" }));
    base.insert("reason".into(), json!({ "type": ["string", "null"] }));
    let mut req: Vec<Value> = required.iter().map(|s| json!(s)).collect();
    if !req.iter().any(|v| v.as_str() == Some("available")) {
        req.push(json!("available"));
    }
    with_repository_output(json!({
        "type": "object",
        "properties": properties,
        "required": req,
        "additionalProperties": true
    }))
}

/// JSON Schema for a single dead-symbol row (`DeadSymbolReport` / `CodeintelDeadSymbol`),
/// including `evidence` for unconfirmed rows.
pub fn dead_symbol_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "symbol_name": { "type": "string" },
            "file_path": { "type": "string" },
            "confidence": { "type": "number" },
            "is_exempt": { "type": "boolean" },
            "exemption_reason": { "type": ["string", "null"] },
            "evidence": {
                "type": ["object", "null"],
                "description": "Candidate reference-site evidence for unconfirmed dead-symbol rows.",
                "properties": {
                    "sites": { "type": "integer", "minimum": 0 },
                    "first_path": { "type": ["string", "null"] },
                    "first_byte": { "type": ["integer", "null"] },
                    "first_line": { "type": ["integer", "null"] }
                },
                "required": ["sites"]
            }
        },
        "required": ["symbol_name", "file_path", "confidence", "is_exempt"]
    })
}

/// JSON Schema for the [`crate::model::DeltaBasis`] provenance object.
pub fn delta_basis_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "description": "Baseline comparison provenance for `--since` / `--delta` queries. When `delta_incomplete` is non-null, fail closed and never treat an empty list as clean.",
        "properties": {
            "since": {"type": "string"},
            "mode": {"type": "string", "enum": ["touched", "delta"]},
            "base_sha": {"type": ["string", "null"]},
            "base_generation_id": {"type": ["integer", "null"]},
            "head_generation_id": {"type": ["integer", "null"]},
            "delta_incomplete": {"type": ["string", "null"]}
        },
        "required": ["since", "mode"]
    })
}

/// Attach canonical dead-symbol diagnostic properties (`dead_clusters`,
/// `dead_clusters_truncated`, `dead_clusters_incomplete`, `excluded`,
/// `delta_basis`) to an envelope schema.
pub fn with_dead_symbol_envelope_fields(mut schema: Value) -> Value {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert("delta_basis".into(), delta_basis_schema());
        properties.insert(
            "dead_clusters".into(),
            json!({
                "type": "array",
                "description": "Strongly connected groups nothing outside reaches: `cluster_id`, `members` (graph ids, sorted, capped), `size` (real count), `confidence`, `reason`. Empty means the pass ran and found none; absent means not measured."
            }),
        );
        properties.insert(
            "dead_clusters_truncated".into(),
            json!({
                "type": "integer",
                "minimum": 0,
                "description": "Clusters found but not listed because of the producer's cluster cap. Separate from `hidden`."
            }),
        );
        properties.insert(
            "excluded".into(),
            json!({
                "type": "object",
                "description": "Uncalled symbols the dead list never examined: `not_examined`, `exempt`, and per-language `languages` with `by_reason`."
            }),
        );
        properties.insert(
            "dead_clusters_incomplete".into(),
            // A plain string, not `string | null`: the field is omitted
            // (`skip_serializing_if`) when the pass ran, never sent as null,
            // so declaring null would promise a value no producer emits.
            json!({
                "type": "string",
                "description": "Why `dead_clusters` is absent when the pass ran and refused (e.g. oversized graph)."
            }),
        );
        properties.insert(
            "unreachable_files".into(),
            json!({
                "type": "array",
                "items": {"type": "string"},
                "description": "Files whose every declared symbol sits in a dead cluster. Empty means the component pass ran and found none; absent means the pass did not run, refused, or was dropped on a dirty stacked worktree."
            }),
        );
        properties.insert(
            "unwired_candidates".into(),
            json!({
                "type": "array",
                "items": {"type": "string"},
                "description": "Production code files with no inbound production wiring (filtered by `min_confidence`). Empty means the unwired scan ran and found none; absent means it was not recorded or was dropped on a dirty stacked worktree (see `unwired_incomplete`)."
            }),
        );
        properties.insert(
            "unwired_candidates_detailed".into(),
            json!({
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "confidence": {"type": "number", "minimum": 0.0, "maximum": 1.0},
                        "reason": {"type": "string", "enum": ["direct_zero_inbound", "peeled_dead_chain", "isolated_import_cycle"]}
                    },
                    "required": ["path", "confidence", "reason"]
                },
                "description": "Per-file unwired candidates with calibrated confidence and provenance reason (`direct_zero_inbound`, `peeled_dead_chain`, or `isolated_import_cycle`), filtered identically to `unwired_candidates`."
            }),
        );
        properties.insert(
            "unwired_excluded".into(),
            json!({
                "type": "object",
                "description": "Exclusion coverage counts for `unwired_candidates`: `excluded_coverage_loss`, `excluded_import_blind`, `excluded_import_blind_paths`, `excluded_not_code`, `excluded_not_code_reasons`, `excluded_exempt`, and `excluded_directory_unit`."
            }),
        );
        properties.insert(
            "unwired_incomplete".into(),
            json!({
                "type": "string",
                "description": "Why `unwired_candidates` is absent (generation predates persisted unwired scans, or dropped on a dirty stacked worktree). Never read an absent `unwired_candidates` as 'nothing is unwired'."
            }),
        );
    }
    schema
}

/// Canonical status properties shared across `devmap_status` on standalone
/// `devmap mcp` and `waylode-mcp`.
pub fn canonical_status_properties() -> Map<String, Value> {
    let Value::Object(map) = json!({
        "index_state": {
            "type": "string",
            "description": "Machine-readable index health state: `ready`, `missing_store`, `unbuilt`, `stale`, `schema_mismatch`, or `degraded`."
        },
        "recovery_action": {
            "type": ["object", "null"],
            "description": "Structured recovery command (`command`, `summary`) when `index_state` is not `ready`; omitted on healthy `ready` answers."
        },
        "query_ready": {
            "type": "boolean",
            "description": "True when the store schema is current, a generation is indexed, and the search index is healthy."
        },
        "is_fresh": {
            "type": "boolean",
            "description": "True when the index is up to date with the working tree and analyzer."
        },
        "rebuild_required": {
            "type": "boolean",
            "description": "True when schema-behind or payload-obsolete requires `devmap build`."
        },
        "rebuild_reason": {
            "type": ["string", "null"],
            "description": "Why `rebuild_required` is true, or null."
        },
        "schema_outdated": {
            "type": "boolean",
            "description": "True when the on-disk store schema version differs from this binary's expected schema version."
        },
        "schema_version": {
            "type": ["integer", "null"]
        },
        "expected_schema_version": {
            "type": ["integer", "null"]
        },
        "degraded_reason": {
            "type": ["string", "null"],
            "description": "Why the index is not trustworthy, or null when it is."
        },
        "source_freshness": source_freshness_schema(),
        "source_freshness_verified": {
            "type": ["boolean", "null"],
            "description": "Deprecated compatibility alias for `source_freshness.fresh`."
        },
        "host_contract_version": {
            "type": "integer",
            "minimum": 1
        },
        "generation_id": {
            "type": ["integer", "null"],
            "description": "Null when no generation has ever been built."
        },
        "pending_count": { "type": ["integer", "null"] },
        "analyzer_freshness": { "type": ["boolean", "null"] },
        "db_path": { "type": "string" }
    }) else {
        unreachable!("json! object literal is always an object")
    };
    map
}

/// Build the `devmap_status` `outputSchema` from the canonical status properties
/// plus surface-specific properties and required fields.
pub fn status_output_schema(extra_properties: Value, extra_required: &[&str]) -> Value {
    let mut properties = canonical_status_properties();
    if let Value::Object(extra) = extra_properties {
        for (k, v) in extra {
            properties.insert(k, v);
        }
    }
    properties
        .entry("index_state".to_string())
        .or_insert_with(|| {
            json!({
                "type": "string",
                "description": "Machine-readable index health state: `ready`, `missing_store`, `unbuilt`, `stale`, `schema_mismatch`, or `degraded`."
            })
        });
    properties
        .entry("recovery_action".to_string())
        .or_insert_with(|| {
            json!({
                "type": "object",
                "description": "Structured recovery command (`command`, `summary`) when `index_state` is not `ready`; omitted on healthy `ready` answers."
            })
        });
    let mut required: Vec<Value> = CANONICAL_STATUS_REQUIRED_FIELDS
        .iter()
        .map(|s| json!(s))
        .collect();
    if !required.iter().any(|v| v.as_str() == Some("index_state")) {
        required.push(json!("index_state"));
    }
    for &field in extra_required {
        if !required.iter().any(|v| v.as_str() == Some(field)) {
            required.push(json!(field));
        }
    }
    with_repository_output(json!({
        "type": "object",
        "properties": Value::Object(properties),
        "required": required,
        "additionalProperties": true
    }))
}

/// Derive canonical `(IndexState, Option<RecoveryAction>)` for status responses.
#[allow(clippy::too_many_arguments)]
pub fn status_index_health(
    has_store: bool,
    schema_outdated: bool,
    generation_id: Option<u32>,
    is_fresh: bool,
    search_index_damaged: bool,
    rebuild_required: bool,
    degraded_reason: Option<&str>,
    repo_root: Option<&std::path::Path>,
) -> (
    devmap_store::IndexState,
    Option<devmap_store::RecoveryAction>,
) {
    let default_recovery = || {
        repo_root
            .map(devmap_store::RecoveryAction::for_repo_root)
            .unwrap_or_else(devmap_store::RecoveryAction::build_index)
    };
    if !has_store {
        return (
            devmap_store::IndexState::MissingStore,
            Some(default_recovery()),
        );
    }
    if schema_outdated {
        return (
            devmap_store::IndexState::SchemaMismatch,
            Some(devmap_store::RecoveryAction::build_index()),
        );
    }
    if generation_id.is_none() {
        return (devmap_store::IndexState::Unbuilt, Some(default_recovery()));
    }
    if search_index_damaged || rebuild_required {
        return (
            devmap_store::IndexState::Degraded,
            Some(devmap_store::RecoveryAction::build_index()),
        );
    }
    if !is_fresh {
        return (devmap_store::IndexState::Stale, Some(default_recovery()));
    }
    if let Some(reason) = degraded_reason {
        // Files no build of this binary can read in full leave the index
        // degraded for good: naming a build here would send a reader round the
        // same loop on every answer. Any other reason keeps its remedy.
        let recovery =
            (!devmap_analyze::liveness::is_only_unreadable_corpus(reason)).then(default_recovery);
        return (devmap_store::IndexState::Degraded, recovery);
    }
    (devmap_store::IndexState::Ready, None)
}

/// Severity rank for monotonic `index_state` merging:
/// `schema_mismatch` > `missing_store` > `unbuilt` > `degraded` > `stale` > `ready`.
pub fn index_state_rank(state: devmap_store::IndexState) -> u8 {
    match state {
        devmap_store::IndexState::Ready => 0,
        devmap_store::IndexState::Stale => 1,
        devmap_store::IndexState::Degraded => 2,
        devmap_store::IndexState::Unbuilt => 3,
        devmap_store::IndexState::MissingStore => 4,
        devmap_store::IndexState::SchemaMismatch => 5,
    }
}

/// Parse a wire `index_state` string into its typed [`devmap_store::IndexState`].
pub fn parse_index_state(raw: &str) -> Option<devmap_store::IndexState> {
    match raw {
        "ready" => Some(devmap_store::IndexState::Ready),
        "stale" => Some(devmap_store::IndexState::Stale),
        "degraded" => Some(devmap_store::IndexState::Degraded),
        "unbuilt" => Some(devmap_store::IndexState::Unbuilt),
        "missing_store" => Some(devmap_store::IndexState::MissingStore),
        "schema_mismatch" => Some(devmap_store::IndexState::SchemaMismatch),
        _ => None,
    }
}

/// Find the worst nested `index_state` (and its `recovery_action`, if any) in
/// child objects up to depth 4, excluding the top-level object itself.
pub fn worst_nested_index_health(
    value: &Value,
) -> Option<(devmap_store::IndexState, Option<Value>)> {
    const MAX_DEPTH: usize = 4;

    fn walk(
        value: &Value,
        depth: usize,
        best: &mut Option<(u8, devmap_store::IndexState, Option<Value>)>,
    ) {
        match value {
            Value::Object(map) => {
                if depth > 0 {
                    if let Some(raw) = map.get("index_state").and_then(Value::as_str) {
                        if let Some(state) = parse_index_state(raw) {
                            let rank = index_state_rank(state);
                            let recovery = map
                                .get("recovery_action")
                                .filter(|v| v.is_object())
                                .cloned();
                            let replace = match best {
                                None => true,
                                Some((best_rank, _, best_recovery)) => {
                                    rank > *best_rank
                                        || (rank == *best_rank
                                            && best_recovery.is_none()
                                            && recovery.is_some())
                                }
                            };
                            if replace {
                                *best = Some((rank, state, recovery));
                            }
                        }
                    }
                }
                if depth >= MAX_DEPTH {
                    return;
                }
                for child in map.values() {
                    walk(child, depth + 1, best);
                }
            }
            Value::Array(items) => {
                if depth >= MAX_DEPTH {
                    return;
                }
                for child in items {
                    walk(child, depth + 1, best);
                }
            }
            _ => {}
        }
    }

    let mut best = None;
    walk(value, 0, &mut best);
    best.map(|(_, state, recovery)| (state, recovery))
}

/// Derive `(IndexState, Option<RecoveryAction>)` from an opened store and a
/// JSON payload, using `Store::store_health()` (cached per generation) and
/// source freshness.
pub fn derive_store_json_health(
    store: &devmap_store::Store,
    repo_root: &std::path::Path,
    value: &Value,
) -> (
    devmap_store::IndexState,
    Option<devmap_store::RecoveryAction>,
) {
    derive_store_json_health_with_freshness(store, repo_root, value, None)
}

/// Like [`derive_store_json_health`], with an optional pre-computed freshness
/// override (for stacked worktree lanes whose delta freshness differs from the
/// base store).
pub fn derive_store_json_health_with_freshness(
    store: &devmap_store::Store,
    repo_root: &std::path::Path,
    value: &Value,
    freshness_override: Option<Option<bool>>,
) -> (
    devmap_store::IndexState,
    Option<devmap_store::RecoveryAction>,
) {
    let health = match store.store_health() {
        Ok(health) => health,
        Err(_) => {
            return (
                devmap_store::IndexState::Degraded,
                Some(devmap_store::RecoveryAction::for_repo_root(repo_root)),
            );
        }
    };
    let payload_fresh = value
        .as_object()
        .and_then(|obj| obj.get("source_freshness"))
        .and_then(|sf| sf.get("fresh"))
        .and_then(Value::as_bool);
    let is_fresh = match payload_fresh {
        Some(false) => false,
        Some(true) => true,
        None => match freshness_override {
            Some(fresh) => fresh != Some(false),
            None => store.query_source_freshness().fresh != Some(false),
        },
    };
    status_index_health(
        true,
        false,
        health.generation_id,
        is_fresh,
        health.search_index_damage.is_some(),
        health.extraction_obsolete,
        health.degraded_reason.as_deref(),
        Some(repo_root),
    )
}

/// Monotonically merge store health and payload health signals onto a JSON
/// response object so a hardcoded `"index_state": "ready"` can never mask a
/// stale, degraded, unbuilt, missing-store, or schema-mismatched state.
pub fn stamp_json_index_health(
    value: &mut Value,
    repo_root: &std::path::Path,
    store_verdict: Option<(
        devmap_store::IndexState,
        Option<devmap_store::RecoveryAction>,
    )>,
) {
    let Some(object) = value.as_object() else {
        return;
    };

    fn merge(
        best: &mut (devmap_store::IndexState, Option<Value>),
        candidate_state: devmap_store::IndexState,
        candidate_recovery: Option<Value>,
    ) {
        let best_rank = index_state_rank(best.0);
        let cand_rank = index_state_rank(candidate_state);
        if cand_rank > best_rank {
            best.0 = candidate_state;
            best.1 = if candidate_state.is_ready() {
                None
            } else {
                candidate_recovery.or_else(|| best.1.take())
            };
        } else if cand_rank == best_rank && !best.0.is_ready() && best.1.is_none() {
            best.1 = candidate_recovery;
        }
    }

    let mut best: (devmap_store::IndexState, Option<Value>) =
        (devmap_store::IndexState::Ready, None);

    // 1. Existing top-level `index_state` and `recovery_action` on the payload.
    if let Some(raw) = object.get("index_state").and_then(Value::as_str) {
        if let Some(state) = parse_index_state(raw) {
            let recovery = object
                .get("recovery_action")
                .filter(|v| v.is_object())
                .cloned();
            merge(&mut best, state, recovery);
        }
    }

    // 2. Worst nested `index_state` across composite envelopes.
    if let Some((nested_state, nested_recovery)) = worst_nested_index_health(value) {
        merge(&mut best, nested_state, nested_recovery);
    }

    let declared_degraded = best.0 == devmap_store::IndexState::Degraded;
    let healthy_store = matches!(
        &store_verdict,
        Some((devmap_store::IndexState::Ready, None))
    );
    let unimprovable_store = matches!(
        &store_verdict,
        Some((devmap_store::IndexState::Degraded, None))
    );
    // 3. Store-derived health verdict (when backed by a repository store).
    if let Some((store_state, store_recovery)) = store_verdict {
        let rec_val = store_recovery.and_then(|r| serde_json::to_value(r).ok());
        merge(&mut best, store_state, rec_val);
    }

    // 4. Payload-level `unavailable` non-empty array (e.g. graph_health panels).
    if object
        .get("unavailable")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty())
    {
        merge(&mut best, devmap_store::IndexState::Degraded, None);
    }

    // 5. Payload-level `stale` boolean, non-empty `stale` array, or `source_freshness.fresh == false`.
    let payload_stale = object.get("stale").and_then(Value::as_bool) == Some(true)
        || object
            .get("stale")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty())
        || object
            .get("source_freshness")
            .and_then(|sf| sf.get("fresh"))
            .and_then(Value::as_bool)
            == Some(false);
    if payload_stale {
        merge(&mut best, devmap_store::IndexState::Stale, None);
    }
    // Rows that carry a `kind` say what one analysis could not do (a walk that
    // stopped at its depth, a revision git could not resolve); building the
    // index again changes none of that. `graph_empty` is the one that is about
    // the index, as is a bare panel name from `graph_health`.
    let unavailable = object
        .get("unavailable")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let index_named_unavailable = unavailable.iter().any(|row| {
        row.get("kind")
            .and_then(Value::as_str)
            .is_none_or(|kind| kind == "graph_empty")
    });
    // A payload that calls itself degraded over a healthy store, and gives no
    // such row, has not said why, so it keeps the general advice.
    let explained =
        unimprovable_store || (healthy_store && !(declared_degraded && unavailable.is_empty()));
    let no_remedy = best.0 == devmap_store::IndexState::Degraded
        && explained
        && !index_named_unavailable
        && !payload_stale;

    if let Some(object) = value.as_object_mut() {
        object.insert("index_state".into(), json!(best.0.as_str()));
        if !best.0.is_ready() {
            // No remedy is made up for a state a build would not change: see
            // `status_index_health`.
            let recovery = best.1.or_else(|| {
                (!no_remedy)
                    .then(|| {
                        serde_json::to_value(devmap_store::RecoveryAction::for_repo_root(repo_root))
                            .ok()
                    })
                    .flatten()
            });
            if let Some(rec) = recovery {
                object.insert("recovery_action".into(), rec);
            }
        }
    }
}

/// Canonical preview delta properties returned by `devmap preview` and proxied
/// by `waylode-mcp`.
pub fn preview_delta_properties() -> Map<String, Value> {
    let Value::Object(map) = json!({
        "index_state": {"type": "string",
            "description": "Machine-readable index health state: `ready`, `missing_store`, `unbuilt`, `stale`, `schema_mismatch`, or `degraded`."},
        "recovery_action": {"type": ["object", "null"],
            "description": "Structured recovery command (`command`, `summary`) when `index_state` is not `ready`; omitted on healthy `ready` answers."},
        "file_path": {"type": "string"},
        "parse_status": {"type": "string",
            "description": "Clean, Partial, Fallback or Failed, from the proposed buffer's parse."},
        "delta_available": {"type": "boolean",
            "description": "False when the buffer did not parse well enough to diff. The symbol list below is then not a delta."},
        "file_is_indexed": {"type": "boolean",
            "description": "False means the caller graph has nothing to say about this file, so an empty `broken_callers` is uninformative."},
        "compared_against": {"type": "string",
            "description": "`disk`, `nothing` (no such file, so every symbol is an addition) or `unreadable` (the comparison did not happen)."},
        "degraded_reason": {"type": ["string", "null"]},
        "symbols": {"type": "array"},
        "bodies_not_compared": {"type": "integer",
            "description": "Symbols whose bodies nothing compared. Not found unchanged — not examined."},
        "ambiguous_callers": {"type": "integer",
            "description": "Call edges below the confidence floor, and so absent from `broken_callers`."},
        "broken_callers": {"type": "object",
            "description": "A budgeted envelope of calls this edit would break. Inspect `walk_incomplete`, `honesty`, and `unresolved_namesakes` before treating zero callers as safe."}
    }) else {
        unreachable!("json! object literal is always an object")
    };
    map
}

/// JSON Schema for `devmap_preview`.
///
/// When `waylode_wrapper` is `true`, includes `available` / `reason` and requires
/// `["available", "file_path", "delta_available", "repository"]` (so an unavailable
/// response when `devmap` CLI is missing or repo is untrusted validates cleanly,
/// while all proxied delta fields are declared and type-checked when present).
/// When `waylode_wrapper` is `false` (standalone `devmap mcp`), requires all
/// core preview delta fields plus `repository`.
pub fn preview_output_schema(waylode_wrapper: bool) -> Value {
    let mut properties = preview_delta_properties();
    if waylode_wrapper {
        properties.insert("available".into(), json!({ "type": "boolean" }));
        properties.insert("reason".into(), json!({ "type": ["string", "null"] }));
        properties.insert(
            "truncated".into(),
            json!({
                "type": "boolean",
                "description": "True when any inner budgeted section was trimmed by the token budget."
            }),
        );
        properties.insert(
            "walk_incomplete".into(),
            json!({
                "type": ["string", "null"],
                "description": "Deduplicated incompleteness summary rolled up from inner sections; omitted when complete."
            }),
        );
        properties.insert("honesty".into(), honesty_summary_schema());
        properties.insert("source_freshness".into(), source_freshness_schema());
        with_repository_output(json!({
            "type": "object",
            "properties": Value::Object(properties),
            "required": ["available", "file_path", "delta_available"],
            "additionalProperties": true
        }))
    } else {
        with_repository_output(with_composite_completeness_schema(json!({
            "type": "object",
            "properties": Value::Object(properties),
            "required": [
                "index_state",
                "file_path",
                "parse_status",
                "delta_available",
                "file_is_indexed",
                "compared_against",
                "symbols",
                "broken_callers"
            ],
            "additionalProperties": true
        })))
    }
}

/// Validate a tool's `structuredContent` value against its published `outputSchema`.
///
/// Fails closed on any schema keyword it does not implement so an unchecked
/// constraint never passes silently.
pub fn validate_output_against_schema(tool: &str, schema: &Value, value: &Value) -> Option<String> {
    validate_node(tool, "the result", schema, value)
}

fn validate_node(tool: &str, path: &str, schema: &Value, value: &Value) -> Option<String> {
    const UNDERSTOOD: &[&str] = &[
        "type",
        "properties",
        "required",
        "additionalProperties",
        "description",
        "minimum",
        "maximum",
        "enum",
        "items",
    ];
    let Some(object) = schema.as_object() else {
        return Some(format!("{tool}: schema at {path} is not an object"));
    };
    if let Some(unknown) = object
        .keys()
        .find(|key| !UNDERSTOOD.contains(&key.as_str()))
    {
        return Some(format!(
            "{tool}'s outputSchema uses '{unknown}' at {path}, which this checker does not \
implement — so the result was not checked, and an unchecked result must not be reported as a \
conforming one"
        ));
    }
    if let Some(fault) = type_violation(path, object.get("type"), value) {
        return Some(format!("{tool}: {fault}"));
    }
    if let Some(allowed) = object.get("enum").and_then(Value::as_array) {
        if !allowed.iter().any(|candidate| candidate == value) {
            return Some(format!(
                "{tool}: {path} value {value} is not one of the allowed enum values"
            ));
        }
    }
    if let Some(min) = object.get("minimum").and_then(Value::as_f64) {
        if let Some(actual) = value.as_f64() {
            if actual < min {
                return Some(format!("{tool}: {path} is {actual}, below minimum {min}"));
            }
        }
    }
    if let Some(max) = object.get("maximum").and_then(Value::as_f64) {
        if let Some(actual) = value.as_f64() {
            if actual > max {
                return Some(format!("{tool}: {path} is {actual}, above maximum {max}"));
            }
        }
    }
    if let Some(members) = value.as_object() {
        for required in object
            .get("required")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let Some(required) = required.as_str() else {
                return Some(format!(
                    "{tool}: a non-string entry in `required` at {path}"
                ));
            };
            if !members.contains_key(required) {
                let loc = if path == "the result" {
                    format!("required field '{required}' is absent")
                } else {
                    format!("{path}: required field '{required}' is absent")
                };
                return Some(format!("{tool}: {loc}"));
            }
        }
        for (property, rules) in object
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let Some(present) = members.get(property) else {
                continue;
            };
            let child_path = if path == "the result" {
                property.clone()
            } else {
                format!("{path}.{property}")
            };
            if let Some(fault) = validate_node(tool, &child_path, rules, present) {
                return Some(fault);
            }
        }
    } else if let Some(items) = value.as_array() {
        if let Some(item_schema) = object.get("items") {
            for (idx, item) in items.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                if let Some(fault) = validate_node(tool, &child_path, item_schema, item) {
                    return Some(fault);
                }
            }
        }
    }
    None
}

fn type_violation(what: &str, declared: Option<&Value>, value: &Value) -> Option<String> {
    let declared = declared?;
    let names: Vec<&str> = match declared {
        Value::String(name) => vec![name.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        other => {
            return Some(format!(
                "{what}: `type` is {}, not a name",
                crate::json_value_kind(other)
            ))
        }
    };
    if names.is_empty() {
        return Some(format!("{what}: `type` names nothing"));
    }
    for name in &names {
        let matched = match *name {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "null" => value.is_null(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            unknown => {
                return Some(format!(
                    "{what}: `type: {unknown}` is not a type this checker implements, so nothing \
was checked"
                ));
            }
        };
        if matched {
            return None;
        }
    }
    Some(format!(
        "{what} is {}, and the schema allows only {}",
        crate::json_value_kind(value),
        names.join(" or ")
    ))
}

/// Validate `semantic_conflicts` inputs at CLI, IPC, and MCP boundaries.
///
/// Enforces non-empty `target_a` and `target_b` and `limit` in
/// `1..=MAX_SEMANTIC_CONFLICTS_LIMIT` (`1..=128`).
pub fn validate_semantic_conflicts_inputs(
    target_a: &str,
    target_b: &str,
    limit: usize,
) -> Result<(), String> {
    if target_a.trim().is_empty() || target_b.trim().is_empty() {
        return Err("semantic_conflicts requires non-empty target_a and target_b".to_string());
    }
    if limit == 0 || limit > crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT {
        return Err(format!(
            "semantic_conflicts limit must be between 1 and {}, got {limit}",
            crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT
        ));
    }
    Ok(())
}

/// Validate `merge_queue_plan` inputs at CLI, IPC, and MCP boundaries.
///
/// Enforces `1..=MAX_MERGE_QUEUE_TARGETS` (`1..=32`) non-empty targets,
/// `max_targets` in `1..=MAX_MERGE_QUEUE_TARGETS` (`1..=32`), and `limit` in
/// `1..=MAX_SEMANTIC_CONFLICTS_LIMIT` (`1..=128`).
pub fn validate_merge_queue_plan_inputs(
    targets: &[String],
    max_targets: usize,
    limit: usize,
) -> Result<(), String> {
    if targets.is_empty() {
        return Err("merge_queue_plan requires at least one target".to_string());
    }
    if targets.len() > crate::merge_queue::MAX_MERGE_QUEUE_TARGETS {
        return Err(format!(
            "merge_queue_plan accepts at most {} targets, got {}",
            crate::merge_queue::MAX_MERGE_QUEUE_TARGETS,
            targets.len()
        ));
    }
    if targets.iter().any(|t| t.trim().is_empty()) {
        return Err("merge_queue_plan targets must be non-empty".to_string());
    }
    if max_targets == 0 || max_targets > crate::merge_queue::MAX_MERGE_QUEUE_TARGETS {
        return Err(format!(
            "merge_queue_plan max_targets must be between 1 and {}, got {max_targets}",
            crate::merge_queue::MAX_MERGE_QUEUE_TARGETS
        ));
    }
    if limit == 0 || limit > crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT {
        return Err(format!(
            "merge_queue_plan limit must be between 1 and {}, got {limit}",
            crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgeted_envelope_declares_source_freshness_and_walk_incomplete() {
        let schema = with_repository_output(budgeted_envelope_schema("Test items."));
        let props = schema["properties"].as_object().unwrap();
        assert!(props.contains_key("source_freshness"));
        assert!(props.contains_key("repository"));
        assert_eq!(props["walk_incomplete"]["type"], json!(["string", "null"]));
        let req = schema["required"].as_array().unwrap();
        for field in CANONICAL_ENVELOPE_REQUIRED_FIELDS {
            assert!(
                req.iter().any(|v| v.as_str() == Some(*field)),
                "missing required field {field}"
            );
        }
    }

    #[test]
    fn status_schema_requires_canonical_readiness_fields() {
        let schema = status_output_schema(json!({}), &[]);
        let req = schema["required"].as_array().unwrap();
        for field in CANONICAL_STATUS_REQUIRED_FIELDS {
            assert!(
                req.iter().any(|v| v.as_str() == Some(*field)),
                "status schema missing required field {field}"
            );
        }
        assert!(
            req.iter().any(|v| v.as_str() == Some("index_state")),
            "status schema must require index_state"
        );
        assert!(
            schema["properties"]["index_state"].is_object(),
            "status schema must declare index_state property"
        );
        assert!(
            schema["properties"]["recovery_action"].is_object(),
            "status schema must declare recovery_action property"
        );
        assert!(
            !req.iter().any(|v| v.as_str() == Some("recovery_action")),
            "status schema must keep recovery_action optional"
        );
        assert_eq!(schema["properties"]["source_freshness"]["type"], "object");
    }

    #[test]
    fn dead_symbol_schema_declares_evidence_and_diagnostics() {
        let schema = with_repository_output(with_dead_symbol_envelope_fields(
            codeintel_envelope_schema(Some(dead_symbol_item_schema())),
        ));
        let props = schema["properties"].as_object().unwrap();
        for field in CANONICAL_DEAD_SYMBOL_ENVELOPE_FIELDS {
            assert!(
                props.contains_key(*field),
                "missing dead symbol field {field}"
            );
        }
        assert!(props["items"]["items"]["properties"]["evidence"].is_object());
    }

    #[test]
    fn preview_schema_covers_all_proxied_delta_fields() {
        let schema = preview_output_schema(true);
        let props = schema["properties"].as_object().unwrap();
        for field in CANONICAL_PREVIEW_DELTA_FIELDS {
            assert!(
                props.contains_key(*field),
                "missing preview delta field {field}"
            );
        }
        assert!(props.contains_key("repository"));
    }

    #[test]
    fn validator_accepts_conforming_payload_and_rejects_missing_repository() {
        let schema = with_repository_output(codeintel_envelope_schema(None));
        let valid = json!({
            "source_freshness": { "fresh": true, "generation_id": 1, "verified_age_ms": 0 },
            "available": true,
            "reason": null,
            "items": [],
            "total": 0,
            "shown": 0,
            "hidden": 0,
            "truncated": false,
            "repository": {
                "root": "/tmp/repo",
                "store": "/tmp/repo/.devcouncil/codeintel/devmap.sqlite",
                "resolved_from": "repo_path"
            }
        });
        assert_eq!(
            validate_output_against_schema("devmap_search", &schema, &valid),
            None
        );

        let mut missing_repo = valid.clone();
        missing_repo.as_object_mut().unwrap().remove("repository");
        let err = validate_output_against_schema("devmap_search", &schema, &missing_repo)
            .expect("missing repository must fail validation");
        assert!(err.contains("repository"), "{err}");
    }

    #[test]
    fn validator_rejects_unknown_schema_keyword() {
        let schema = json!({
            "type": "object",
            "patternProperties": { "^x-": { "type": "string" } }
        });
        let err = validate_output_against_schema("test_tool", &schema, &json!({}))
            .expect("unknown keyword must fail closed");
        assert!(err.contains("patternProperties"), "{err}");
    }

    #[test]
    fn validate_semantic_conflicts_inputs_enforces_bounds() {
        assert!(validate_semantic_conflicts_inputs("main", "HEAD", 1).is_ok());
        assert!(validate_semantic_conflicts_inputs(
            "main",
            "HEAD",
            crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT
        )
        .is_ok());
        assert!(validate_semantic_conflicts_inputs("", "HEAD", 16).is_err());
        assert!(validate_semantic_conflicts_inputs("main", "   ", 16).is_err());
        assert!(validate_semantic_conflicts_inputs("main", "HEAD", 0).is_err());
        assert!(validate_semantic_conflicts_inputs(
            "main",
            "HEAD",
            crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT + 1
        )
        .is_err());
    }

    #[test]
    fn validate_merge_queue_plan_inputs_enforces_bounds() {
        let one = vec!["HEAD".to_string()];
        assert!(validate_merge_queue_plan_inputs(&one, 1, 1).is_ok());

        let max_targets: Vec<String> = (0..crate::merge_queue::MAX_MERGE_QUEUE_TARGETS)
            .map(|i| format!("branch-{i}"))
            .collect();
        assert!(validate_merge_queue_plan_inputs(
            &max_targets,
            crate::merge_queue::MAX_MERGE_QUEUE_TARGETS,
            crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT
        )
        .is_ok());

        // Empty targets or whitespace target
        assert!(validate_merge_queue_plan_inputs(&[], 1, 16).is_err());
        assert!(validate_merge_queue_plan_inputs(&["  ".to_string()], 1, 16).is_err());

        // Too many targets (> 32)
        let mut too_many = max_targets.clone();
        too_many.push("branch-overflow".to_string());
        assert!(validate_merge_queue_plan_inputs(&too_many, 32, 16).is_err());

        // Out-of-range max_targets
        assert!(validate_merge_queue_plan_inputs(&one, 0, 16).is_err());
        assert!(validate_merge_queue_plan_inputs(
            &one,
            crate::merge_queue::MAX_MERGE_QUEUE_TARGETS + 1,
            16
        )
        .is_err());

        // Out-of-range limit
        assert!(validate_merge_queue_plan_inputs(&one, 1, 0).is_err());
        assert!(validate_merge_queue_plan_inputs(
            &one,
            1,
            crate::overlay::MAX_SEMANTIC_CONFLICTS_LIMIT + 1
        )
        .is_err());
    }

    /// A build that would leave the same reason behind is not a remedy; every
    /// other degraded, stale or unbuilt state still names one.
    #[test]
    fn a_state_a_build_would_repeat_names_no_build() {
        let root = std::path::Path::new("/tmp/devmap-contract-test");
        let unreadable = "partial: call extraction did not cover the whole corpus: 0 file(s) \
failed to parse, 23 recovered by pattern (no calls extracted), 0 refused by discovery and never \
read at all — dead-code and unwired findings are a lower bound; findings in every language are \
capped below the confident tier";
        let health = |fresh, damaged, rebuild, reason| {
            status_index_health(
                true,
                false,
                Some(1),
                fresh,
                damaged,
                rebuild,
                reason,
                Some(root),
            )
        };
        let (state, recovery) = health(true, false, false, Some(unreadable));
        assert_eq!(state, devmap_store::IndexState::Degraded);
        assert_eq!(recovery, None);
        for (fresh, damaged, rebuild, reason) in [
            (false, false, false, unreadable),
            (true, true, false, unreadable),
            (true, false, true, unreadable),
            (true, false, false, "resolver epoch unverified: locked"),
            (true, false, false, "partial"),
        ] {
            let (_, recovery) = health(fresh, damaged, rebuild, Some(reason));
            assert!(recovery.is_some(), "{fresh} {damaged} {rebuild} {reason}");
        }

        let stamped = |mut payload: Value, state| {
            stamp_json_index_health(&mut payload, root, Some((state, None)));
            payload
        };
        let (ready, degraded) = (
            devmap_store::IndexState::Ready,
            devmap_store::IndexState::Degraded,
        );
        let answer = stamped(json!({"items": []}), degraded);
        assert_eq!(answer["index_state"], json!("degraded"));
        assert!(answer.get("recovery_action").is_none(), "{answer}");
        // What an analysis could not do is not a fault of the index.
        let depth = json!({"unavailable": [{"kind": "impact_incomplete", "depth": 3}]});
        let once = stamped(depth, ready);
        assert_eq!(once["index_state"], json!("degraded"));
        assert!(once.get("recovery_action").is_none(), "{once}");
        assert_eq!(
            stamped(once.clone(), ready),
            once,
            "a second stamp adds nothing"
        );
        for payload in [
            json!({"unavailable": ["hotspots"]}),
            json!({"unavailable": [{"kind": "graph_empty", "reason": "unbuilt"}]}),
            json!({"stale": true}),
            json!({"index_state": "degraded"}),
        ] {
            let answer = stamped(payload, ready);
            assert!(answer["recovery_action"].is_object(), "{answer}");
        }
        let stale = stamped(json!({"stale": ["a.py"]}), degraded);
        assert!(stale["recovery_action"].is_object(), "{stale}");
    }

    #[test]
    fn stamp_json_index_health_merges_monotonically_and_blocks_hardcoded_ready() {
        let root = std::path::Path::new("/tmp/devmap-contract-test");

        // 1. Hardcoded "ready" on payload cannot mask a stale, degraded, unbuilt,
        //    missing_store, or schema_mismatch store verdict.
        for worst in [
            devmap_store::IndexState::Stale,
            devmap_store::IndexState::Degraded,
            devmap_store::IndexState::Unbuilt,
            devmap_store::IndexState::MissingStore,
            devmap_store::IndexState::SchemaMismatch,
        ] {
            let mut payload = json!({"index_state": "ready", "ok": true});
            stamp_json_index_health(
                &mut payload,
                root,
                Some((worst, Some(devmap_store::RecoveryAction::build_index()))),
            );
            assert_eq!(
                payload["index_state"],
                json!(worst.as_str()),
                "hardcoded ready must not mask {worst:?}"
            );
            assert!(
                payload["recovery_action"].is_object(),
                "non-ready {worst:?} must include recovery_action"
            );
        }

        // 2. A healthy Ready store verdict never downgrades a worse payload state.
        let mut degraded_payload = json!({"index_state": "degraded", "available": false});
        stamp_json_index_health(
            &mut degraded_payload,
            root,
            Some((devmap_store::IndexState::Ready, None)),
        );
        assert_eq!(degraded_payload["index_state"], json!("degraded"));
        assert!(degraded_payload["recovery_action"].is_object());

        // 3. Boolean `stale: true` and non-empty `unavailable` arrays upgrade hardcoded `ready`.
        let mut stale_bool = json!({"index_state": "ready", "stale": true});
        stamp_json_index_health(&mut stale_bool, root, None);
        assert_eq!(stale_bool["index_state"], json!("stale"));
        assert!(stale_bool["recovery_action"].is_object());

        let mut unavailable_arr = json!({"index_state": "ready", "unavailable": ["hotspots"]});
        stamp_json_index_health(&mut unavailable_arr, root, None);
        assert_eq!(unavailable_arr["index_state"], json!("degraded"));
        assert!(unavailable_arr["recovery_action"].is_object());

        // 4. Non-store tools (store_verdict = None) with clean payload preserve `ready`.
        let mut non_store = json!({"ok": true});
        stamp_json_index_health(&mut non_store, root, None);
        assert_eq!(non_store["index_state"], json!("ready"));
        assert!(non_store.get("recovery_action").is_none());
    }

    #[test]
    fn with_composite_completeness_schema_enforces_required_and_optional_fields() {
        let schema = with_composite_completeness_schema(json!({
            "type": "object",
            "properties": {
                "index_state": {"type": "string"},
                "neighbors": {"type": "array"}
            },
            "required": ["index_state", "neighbors"],
            "additionalProperties": true
        }));
        let props = schema["properties"].as_object().expect("properties");
        let required = schema["required"].as_array().expect("required");
        for field in [
            "truncated",
            "walk_incomplete",
            "honesty",
            "source_freshness",
        ] {
            assert!(props.contains_key(field), "missing property {field}");
        }
        assert!(required.iter().any(|v| v.as_str() == Some("truncated")));
        assert!(required
            .iter()
            .any(|v| v.as_str() == Some("source_freshness")));
        assert!(!required
            .iter()
            .any(|v| v.as_str() == Some("walk_incomplete")));
        assert!(!required.iter().any(|v| v.as_str() == Some("honesty")));

        let clean = json!({
            "index_state": "ready",
            "neighbors": [],
            "truncated": false,
            "source_freshness": {"fresh": true, "generation_id": 1}
        });
        assert_eq!(
            validate_output_against_schema("devmap_neighbors", &schema, &clean),
            None
        );

        let degraded = json!({
            "index_state": "ready",
            "neighbors": [],
            "truncated": true,
            "walk_incomplete": "the analysis is partial: 1 file failed to parse",
            "honesty": {"caveats": [{"kind": "coverage_gap", "category": "coverage_gap", "message": "the analysis is partial: 1 file failed to parse"}]},
            "source_freshness": {"fresh": null, "reason": "unverified"}
        });
        assert_eq!(
            validate_output_against_schema("devmap_neighbors", &schema, &degraded),
            None
        );

        let missing_truncated = json!({
            "index_state": "ready",
            "neighbors": [],
            "source_freshness": {"fresh": true}
        });
        assert!(
            validate_output_against_schema("devmap_neighbors", &schema, &missing_truncated)
                .is_some(),
            "missing required truncated must fail validation"
        );
    }
}
