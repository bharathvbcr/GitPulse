//! DevMap tool-name parity for `waylode-mcp` (legacy alias `gitpulse-mcp`).
//!
//! Upstream `devmap_serve::mcp::TOOL_NAMES` is the published surface of the
//! standalone `devmap mcp` server. Waylode does not vendor that crate (it
//! pulls `hyper` / HTTP transport crates Waylode does not otherwise need);
//! instead this module serves a subset of it (12 of upstream's tools) with
//! in-process dispatch through [`crate::codeintel`]. That every name served
//! here is one upstream publishes is checked by `scripts/check-schema-parity.mjs`
//! against `TOOL_NAMES` at the DevCouncil commit vendored in VENDOR.json.
//!
//! Every call still requires Waylode's `repo_path` — this process mediates
//! many repositories. The standalone `devmap mcp` server accepts the same
//! argument and refuses first-wins when more than one store is in scope.

use crate::ipc_error::CommandError;
use serde_json::{json, Value};

use crate::codeintel::{NameQueryOptions, WalkBounds, MCP_DEFAULT_WALK_DEPTH};

use super::validate::{tool_args, Spec, ToolArgs, Unit};
use super::{parse, path_spec, repo_spec, tool, RepoArgs, MAX_ARG_CHARS};

/// The `devmap_*` tools Waylode serves: a subset of
/// `devmap_serve::mcp::TOOL_NAMES` (upstream publishes more), listed in the
/// order Waylode advertises them.
///
/// Waylode does not vendor devmap-serve, so nothing in this crate can read
/// upstream's list. The test below only checks `tool_definitions()` against
/// this list. That every name here is one upstream publishes is checked by the
/// tool-list row of `scripts/check-schema-parity.mjs` (`bun run
/// check:schema-parity`), at the DevCouncil commit vendored in VENDOR.json.
pub const TOOL_NAMES: &[&str] = &[
    "devmap_status",
    "devmap_search",
    "devmap_dependencies",
    "devmap_impact",
    "devmap_trace",
    "devmap_neighbors",
    "devmap_dead_symbols",
    "devmap_clones",
    "devmap_preview",
    "devmap_explore",
    "devmap_affected_tests",
    "devmap_ask_evidence",
];

const RUNG_VALUES: &[&str] = &["deterministic", "high", "speculative"];
const CLONE_KIND_VALUES: &[&str] = &["exact", "structural"];

fn devmap_budget_spec(default: u32) -> Spec {
    Spec::int_default(
        "Token budget for the answer.",
        1,
        u64::from(devmap_query::MAX_TOKEN_BUDGET),
        i64::from(default),
    )
}

fn depth_spec() -> Spec {
    Spec::int_default(
        "Maximum traversal depth (default 3). A walk stopped by this cap sets walk_incomplete.",
        1,
        64,
        MCP_DEFAULT_WALK_DEPTH as i64,
    )
}

fn confidence_spec() -> Spec {
    confidence_spec_defaulting(0.0)
}

fn confidence_spec_defaulting(default: f64) -> Spec {
    Spec::num_default("Minimum edge confidence in [0,1]", 0.0, 1.0, default)
}

fn min_rung_spec() -> Spec {
    Spec::one_of(
        "Admit only edges at or above this rung of the resolution ladder (deterministic, high, speculative).",
        RUNG_VALUES,
    )
}

fn targets_spec() -> Spec {
    Spec::StrArray {
        desc: "Symbols or file paths (max 16)",
        min_items: 1,
        max_items: crate::codeintel::MAX_NEIGHBOR_TARGETS,
        item_min: 1,
        item_max: MAX_ARG_CHARS as usize,
        unit: Unit::Chars,
    }
}

// Argument structs for the tools whose shape is their own. The ones shared with
// the `gitpulse_*` surface (`RepoArgs`, `BudgetArgs`) live in the
// parent module.

tool_args! {
    pub(super) struct DevmapBudgetArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = devmap_budget_spec(2000),
    }
}

tool_args! {
    pub(super) struct DependenciesArgs {
        repo_path: String = repo_spec(),
        target: String = path_spec("File or symbol whose dependencies to read"),
        budget: Option<u32> = devmap_budget_spec(2000),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct ImpactArgs {
        repo_path: String = repo_spec(),
        target: String = path_spec("Symbol or file path"),
        budget: Option<u32> = devmap_budget_spec(2000),
        depth: Option<usize> = depth_spec(),
        min_rung: Option<String> = min_rung_spec(),
        layers: Option<bool> = Spec::flag_default(
            "Also band the reached symbols by hop distance (blast_radius.layers).",
            false,
        ),
    }
}

tool_args! {
    pub(super) struct TraceArgs {
        repo_path: String = repo_spec(),
        from: String = path_spec("Origin symbol or file"),
        to: Option<String> = path_spec("Optional destination; when set, returns paths between the two"),
        budget: Option<u32> = devmap_budget_spec(2000),
        depth: Option<usize> = depth_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct NeighborsArgs {
        repo_path: String = repo_spec(),
        targets: Vec<String> = targets_spec(),
        budget: Option<u32> = devmap_budget_spec(2000),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct ClonesArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = devmap_budget_spec(2000),
        kind: Option<String> = Spec::one_of(
            "Restrict to one clone kind (exact or structural). Omit for both.",
            CLONE_KIND_VALUES,
        ),
        min_nodes: Option<u32> = Spec::int(
            "Ignore groups whose members are smaller than this AST node count.",
            1,
            u64::from(u32::MAX),
        ),
        path: Option<String> = path_spec("Repository-relative file or directory to restrict clone groups to"),
    }
}

tool_args! {
    pub(super) struct PreviewArgs {
        repo_path: String = repo_spec(),
        file: String = path_spec("Repository-relative path being edited"),
        content: String = Spec::chars("Proposed full replacement content", 0, 1_048_576),
        budget: Option<u32> = devmap_budget_spec(2000),
        min_confidence: Option<f32> = confidence_spec_defaulting(
            f64::from(devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE),
        ),
    }
}

// The path, language and kind narrowing `search` and `explore` share. The plural
// lists and the single-value spellings are the standalone server's, and both are
// read: a single value is one more entry of its list.
fn paths_spec() -> Spec {
    Spec::chars_array(
        "Restrict to files under these repository-relative path prefixes (`src/`); a prefix that matches no indexed file is refused",
        devmap_query::MAX_SCOPE_PATHS,
        MAX_ARG_CHARS as usize,
    )
}

fn languages_spec() -> Spec {
    Spec::chars_array(
        "Restrict to files in these languages, as the index labels them (`rust`, `typescript`); a language no indexed file has is refused",
        devmap_query::MAX_SCOPE_LANGUAGES,
        64,
    )
}

fn kinds_spec() -> Spec {
    Spec::chars_array(
        "Restrict to these symbol kinds (`function`, `struct`), ignoring case; an unknown kind is refused and the known ones listed",
        devmap_query::MAX_SCOPE_KINDS,
        64,
    )
}

tool_args! {
    pub(super) struct SearchArgs {
        repo_path: String = repo_spec(),
        query: String = path_spec("Symbol name or prefix"),
        budget: Option<u32> = devmap_budget_spec(2000),
        semantic: Option<bool> = Spec::flag_default(
            "Rank by name similarity instead of FTS prefix matching.",
            false,
        ),
        paths: Option<Vec<String>> = paths_spec(),
        path: Option<String> = path_spec("One path prefix; same as a single entry of paths"),
        languages: Option<Vec<String>> = languages_spec(),
        language: Option<String> = Spec::chars("One language; same as a single entry of languages", 1, 64),
        kinds: Option<Vec<String>> = kinds_spec(),
        kind: Option<String> = Spec::chars("One symbol kind; same as a single entry of kinds", 1, 64),
    }
}

tool_args! {
    pub(super) struct ExploreArgs {
        repo_path: String = repo_spec(),
        query: String = path_spec("Symbol name or fragment"),
        budget: Option<u32> = devmap_budget_spec(devmap_query::Budget::EXPLORE),
        limit: Option<u32> = Spec::int_default("Maximum definitions to return (default 20)", 1, 100, 20),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        paths: Option<Vec<String>> = paths_spec(),
        path: Option<String> = path_spec("One path prefix; same as a single entry of paths"),
        languages: Option<Vec<String>> = languages_spec(),
        language: Option<String> = Spec::chars("One language; same as a single entry of languages", 1, 64),
        kinds: Option<Vec<String>> = kinds_spec(),
        kind: Option<String> = Spec::chars("One symbol kind; same as a single entry of kinds", 1, 64),
    }
}

/// The options both name queries run with on this surface: the caller's
/// filters, a verified freshness verdict, and (for `explore`) the neighbourhood.
#[allow(clippy::too_many_arguments)]
fn name_query_options(
    paths: Option<Vec<String>>,
    path: Option<String>,
    languages: Option<Vec<String>>,
    language: Option<String>,
    kinds: Option<Vec<String>>,
    kind: Option<String>,
    neighborhood: bool,
    semantic: bool,
) -> NameQueryOptions {
    let joined = |list: Option<Vec<String>>, one: Option<String>| -> Vec<String> {
        list.into_iter().flatten().chain(one).collect()
    };
    NameQueryOptions {
        paths: joined(paths, path),
        languages: joined(languages, language),
        kinds: joined(kinds, kind),
        verify_freshness: true,
        neighborhood,
        semantic,
    }
}

tool_args! {
    pub(super) struct AffectedTestsArgs {
        repo_path: String = repo_spec(),
        targets: Vec<String> = targets_spec(),
        budget: Option<u32> = devmap_budget_spec(2000),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
    }
}

tool_args! {
    pub(super) struct AskEvidenceArgs {
        repo_path: String = repo_spec(),
        query: String = path_spec("A plain-language question or description of behaviour."),
        budget: Option<u32> = devmap_budget_spec(2000),
        min_confidence: Option<f32> = confidence_spec_defaulting(
            f64::from(devmap_query::ASK_DEFAULT_MIN_CONFIDENCE),
        ),
        paths: Option<Vec<String>> = paths_spec(),
        languages: Option<Vec<String>> = languages_spec(),
    }
}

/// The `CodeintelResponse<T>` envelope an agent reads before treating an empty
/// list as "nothing exists": freshness, availability, and what was withheld.
/// `item` describes one element of `items`.
fn envelope_schema(item: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_freshness": { "type": "object" },
            "available": { "type": "boolean" },
            "reason": { "type": ["string", "null"] },
            "items": { "type": "array", "items": item },
            "total": { "type": "integer", "minimum": 0 },
            "shown": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "walk_incomplete": { "type": "string" },
            "rungs": { "type": "object" },
            "scope": { "type": "object" }
        },
        "required": ["source_freshness", "available", "items", "total", "shown", "truncated"]
    })
}

fn edge_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_file": { "type": "string" },
            "target_file": { "type": "string" },
            "source_symbol": { "type": "string" },
            "target_symbol": { "type": "string" },
            "confidence": { "type": "number" }
        },
        "required": ["source_file", "target_file", "source_symbol", "target_symbol", "confidence"]
    })
}

/// The `available` / `reason` pair every composite answer leads with, plus the
/// fields it requires beyond them.
fn composite_schema(mut properties: Value, required: &[&str]) -> Value {
    let base = properties.as_object_mut().expect("properties object");
    base.insert("available".into(), json!({ "type": "boolean" }));
    base.insert("reason".into(), json!({ "type": ["string", "null"] }));
    let mut required: Vec<&str> = required.to_vec();
    required.push("available");
    json!({ "type": "object", "properties": properties, "required": required })
}

fn blast_radius_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "seeds": { "type": "array", "items": { "type": "string" } },
            "unmatched_targets": { "type": "array", "items": { "type": "string" } },
            "layers": envelope_schema(json!({ "type": "object" })),
            "total_impacted": { "type": "integer", "minimum": 0 }
        },
        "required": ["seeds", "unmatched_targets", "layers", "total_impacted"]
    })
}

/// `devmap_neighbors` answers `CodeintelResponse<CodeintelNeighbors>`;
/// `items[].callers` / `.callees` are themselves edge envelopes.
fn neighbors_output_schema() -> Value {
    envelope_schema(json!({
        "type": "object",
        "properties": {
            "target": { "type": "string" },
            "callers": envelope_schema(edge_schema()),
            "callees": envelope_schema(edge_schema())
        },
        "required": ["target", "callers", "callees"]
    }))
}

fn impact_output_schema() -> Value {
    let mut schema = envelope_schema(edge_schema());
    schema["properties"]["blast_radius"] = blast_radius_schema();
    schema
}

fn coverage_gap_bucket_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "total": { "type": "integer", "minimum": 0 },
            "shown": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "paths": { "type": "array", "items": { "type": "object" } }
        }
    })
}

fn status_output_schema() -> Value {
    let bucket = coverage_gap_bucket_schema();
    json!({
        "type": "object",
        "properties": {
            "available": { "type": "boolean" },
            "db_path": { "type": "string" },
            "reason": { "type": ["string", "null"] },
            "generation_id": { "type": ["integer", "null"] },
            "pending_count": { "type": ["integer", "null"] },
            "node_count": { "type": "integer", "minimum": 0 },
            "edge_count": { "type": "integer", "minimum": 0 },
            "is_fresh": { "type": ["boolean", "null"] },
            "source_freshness": { "type": ["boolean", "null"] },
            "analyzer_freshness": { "type": ["boolean", "null"] },
            "degraded_reason": { "type": ["string", "null"] },
            "head_sha": { "type": ["string", "null"] },
            "delta": { "type": ["object", "null"] },
            "quarantined_count": { "type": "integer", "minimum": 0 },
            "coverage_gaps": {
                "type": "object",
                "properties": {
                    "discovery_refused": bucket,
                    "parse_failed": bucket,
                    "pattern_recovered": bucket,
                    "call_blind": bucket,
                    "import_blind": bucket,
                    "not_parsed": bucket,
                    "partial_parse": bucket,
                    "resolution_budget": bucket,
                    "over_limit": bucket,
                    "excluded_by_policy": bucket
                }
            },
            "edge_resolution_source": { "type": ["string", "null"] },
            "edge_confidence_mismatches": { "type": ["integer", "null"] },
            "resolution_rate": { "type": ["object", "null"] }
        },
        "required": [
            "available",
            "db_path",
            "generation_id",
            "pending_count",
            "node_count",
            "edge_count",
            "is_fresh",
            "source_freshness",
            "analyzer_freshness",
            "degraded_reason",
            "head_sha",
            "delta",
            "quarantined_count",
            "coverage_gaps",
            "edge_resolution_source",
            "edge_confidence_mismatches",
            "resolution_rate"
        ]
    })
}

fn search_output_schema() -> Value {
    envelope_schema(json!({
        "type": "object",
        "properties": {
            "symbol_name": { "type": "string" },
            "file_path": { "type": "string" },
            "kind": { "type": "string" },
            "span_start_line": { "type": "integer" },
            "span_end_line": { "type": "integer" },
            "source_span": { "type": "string" },
            "source_unavailable_reason": { "type": ["string", "null"] },
            "source_span_omitted_bytes": { "type": ["integer", "null"] },
            "score": { "type": "number" }
        },
        "required": ["symbol_name", "file_path", "kind", "score"]
    }))
}

fn dead_symbols_output_schema() -> Value {
    envelope_schema(json!({
        "type": "object",
        "properties": {
            "symbol_name": { "type": "string" },
            "file_path": { "type": "string" },
            "confidence": { "type": "number" },
            "is_exempt": { "type": "boolean" },
            "exemption_reason": { "type": ["string", "null"] }
        },
        "required": ["symbol_name", "file_path", "confidence", "is_exempt"]
    }))
}

fn clones_output_schema() -> Value {
    composite_schema(
        json!({
            "groups": envelope_schema(json!({
                "type": "object",
                "properties": {
                    "size": { "type": "integer" },
                    "members": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["size", "members"]
            })),
            "signed_symbols": { "type": "integer", "minimum": 0 },
            "unsigned_symbols": { "type": "integer", "minimum": 0 }
        }),
        &["groups", "signed_symbols", "unsigned_symbols"],
    )
}

fn preview_output_schema() -> Value {
    composite_schema(
        json!({
            "file_path": { "type": "string" },
            "delta_available": { "type": "boolean" }
        }),
        &["file_path", "delta_available"],
    )
}

fn explore_output_schema() -> Value {
    composite_schema(
        json!({
            "definitions": envelope_schema(json!({
                "type": "object",
                "properties": {
                    "symbol_name": { "type": "string" },
                    "file_path": { "type": "string" },
                    "kind": { "type": "string" },
                    "id": { "type": "string" },
                    "span_start_line": { "type": "integer" },
                    "span_end_line": { "type": "integer" },
                    "source_span": { "type": "string" },
                    "source_unavailable_reason": { "type": "string" },
                    "source_span_omitted_bytes": { "type": "integer" },
                    "withheld": { "type": "string" },
                    "language": { "type": "string" },
                    "score": { "type": "number" },
                    "callers": envelope_schema(edge_schema()),
                    "callees": envelope_schema(edge_schema())
                },
                "required": [
                    "symbol_name", "file_path", "kind", "id", "source_span", "callers", "callees"
                ]
            })),
            "blast_radius": blast_radius_schema(),
            "limit": { "type": "integer", "minimum": 0 }
        }),
        &["definitions", "blast_radius", "limit"],
    )
}

fn affected_test_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": { "type": "string" },
            "depth": { "type": "integer", "minimum": 0 },
            "symbols": { "type": "array", "items": { "type": "string" } },
            "reached_symbols": { "type": "integer", "minimum": 0 }
        },
        "required": ["path", "depth", "symbols", "reached_symbols"]
    })
}

fn affected_tests_output_schema() -> Value {
    composite_schema(
        json!({
            "targets": { "type": "array", "items": { "type": "string" } },
            "tests": envelope_schema(affected_test_item_schema()),
            "blast_radius": blast_radius_schema(),
            "fail_closed": { "type": "boolean" },
            "fail_closed_reason": { "type": ["string", "null"] }
        }),
        &["targets", "tests", "blast_radius", "fail_closed"],
    )
}

fn ask_evidence_output_schema() -> Value {
    composite_schema(
        json!({
            "source_freshness": { "type": "object" },
            "files": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string" },
                        "role": { "type": "string", "enum": ["implementation", "test"] },
                        "score": { "type": "number" },
                        "units": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "symbol_name": { "type": "string" },
                                    "file_path": { "type": "string" },
                                    "kind": { "type": "string" },
                                    "span_start_line": { "type": "integer" },
                                    "span_end_line": { "type": "integer" },
                                    "source_span": { "type": "string" },
                                    "source_unavailable_reason": { "type": ["string", "null"] },
                                    "source_span_omitted_bytes": { "type": ["integer", "null"] },
                                    "score": { "type": "number" },
                                    "qualified_name": { "type": "string" },
                                    "role": { "type": "string", "enum": ["implementation", "test"] },
                                    "calls": { "type": "array", "items": { "type": "string" } },
                                    "called_by": { "type": "array", "items": { "type": "string" } },
                                    "contained_in": { "type": ["string", "null"] }
                                },
                                "required": [
                                    "symbol_name",
                                    "file_path",
                                    "kind",
                                    "span_start_line",
                                    "span_end_line",
                                    "source_span",
                                    "score",
                                    "qualified_name",
                                    "role"
                                ]
                            }
                        }
                    },
                    "required": ["file_path", "role", "score", "units"]
                }
            },
            "related_tests": envelope_schema(affected_test_item_schema()),
            "coverage_gap": { "type": ["string", "null"] },
            "shown": { "type": "integer", "minimum": 0 },
            "hidden": { "type": "integer", "minimum": 0 },
            "total": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "tokens_used": { "type": "integer", "minimum": 0 },
            "resolution": { "type": ["string", "object"] },
            "walk_incomplete": { "type": ["string", "null"] },
            "scope": { "type": ["object", "null"] }
        }),
        &[
            "source_freshness",
            "files",
            "related_tests",
            "shown",
            "hidden",
            "total",
            "truncated",
            "tokens_used",
            "resolution",
        ],
    )
}

/// Tool definitions for the DevMap-parity surface, each requiring `repo_path`.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "devmap_status",
            "DevMap status",
            "Index health for a repository: generation, node/edge counts, freshness. Call first when another DevMap tool returns an empty or surprising answer.",
            RepoArgs::properties(),
            &RepoArgs::required(),
            status_output_schema(),
        ),
        tool(
            "devmap_search",
            "DevMap search",
            "Find symbols by name across the indexed repository.",
            SearchArgs::properties(),
            &SearchArgs::required(),
            search_output_schema(),
        ),
        tool(
            "devmap_dependencies",
            "DevMap dependencies",
            "Outgoing edges from a file in the code graph. These are the file's direct edges, so there is no depth to bound.",
            DependenciesArgs::properties(),
            &DependenciesArgs::required(),
            envelope_schema(edge_schema()),
        ),
        tool(
            "devmap_impact",
            "DevMap impact",
            "Downstream blast radius / affected callers for a symbol or file.",
            ImpactArgs::properties(),
            &ImpactArgs::required(),
            impact_output_schema(),
        ),
        tool(
            "devmap_trace",
            "DevMap trace",
            "Forward call paths from a symbol, or the paths between two symbols when `to` is supplied.",
            TraceArgs::properties(),
            &TraceArgs::required(),
            envelope_schema(edge_schema()),
        ),
        tool(
            "devmap_neighbors",
            "DevMap neighbors",
            "Callers and callees for up to 16 targets in one exchange.",
            NeighborsArgs::properties(),
            &NeighborsArgs::required(),
            neighbors_output_schema(),
        ),
        tool(
            "devmap_dead_symbols",
            "DevMap dead symbols",
            "Unreferenced symbols. Unavailable is reported; an empty list never means the check did not run.",
            DevmapBudgetArgs::properties(),
            &DevmapBudgetArgs::required(),
            dead_symbols_output_schema(),
        ),
        tool(
            "devmap_clones",
            "DevMap clones",
            "Duplicate and structurally similar code groups.",
            ClonesArgs::properties(),
            &ClonesArgs::required(),
            clones_output_schema(),
        ),
        tool(
            "devmap_preview",
            "DevMap preview",
            "Speculative edit preview: proxies to `devmap preview --json` in a repository a person approved when `devmap` is available on PATH, and otherwise answers `available: false` with the reason (the binary is missing, or the repository is readable without an approval but running devmap in it needs one).",
            PreviewArgs::properties(),
            &PreviewArgs::required(),
            preview_output_schema(),
        ),
        tool(
            "devmap_explore",
            "DevMap explore",
            "Definitions matching a query plus callers, callees, and layered blast radius.",
            ExploreArgs::properties(),
            &ExploreArgs::required(),
            explore_output_schema(),
        ),
        tool(
            "devmap_affected_tests",
            "DevMap affected tests",
            "Test files reachable through the inbound blast radius of the given targets.",
            AffectedTestsArgs::properties(),
            &AffectedTestsArgs::required(),
            affected_tests_output_schema(),
        ),
        tool(
            "devmap_ask_evidence",
            "DevMap ask evidence",
            "Plain-language behaviour query returning ranked files with verbatim source, call relations between hits, and reachable test files.",
            AskEvidenceArgs::properties(),
            &AskEvidenceArgs::required(),
            ask_evidence_output_schema(),
        ),
    ]
}

/// `depth` and `min_confidence` as the caller sent them. A number out of range
/// is refused by [`WalkBounds`], so neither is silently replaced by a default.
/// A call that names no depth walks [`MCP_DEFAULT_WALK_DEPTH`], the figure
/// `depth_spec` advertises, not the app's own deeper default.
fn bounds(depth: Option<usize>, min_confidence: Option<f32>) -> WalkBounds {
    WalkBounds {
        max_depth: Some(depth.unwrap_or(MCP_DEFAULT_WALK_DEPTH)),
        min_confidence,
    }
}

/// Dispatch one DevMap-parity tool through the in-process codeintel layer.
pub fn handle(name: &str, arguments: &Value) -> Result<Value, CommandError> {
    match name {
        "devmap_status" => {
            let a: RepoArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::status(&a.repo_path)))
        }
        "devmap_search" => {
            let a: SearchArgs = parse(name, arguments)?;
            let options = name_query_options(
                a.paths,
                a.path,
                a.languages,
                a.language,
                a.kinds,
                a.kind,
                false,
                a.semantic.unwrap_or(false),
            );
            Ok(json!(crate::codeintel::search_with(
                &a.repo_path,
                &a.query,
                a.budget,
                &options
            )))
        }
        "devmap_dependencies" => {
            let a: DependenciesArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::dependencies_at_rung(
                &a.repo_path,
                &a.target,
                a.budget,
                a.min_rung.as_deref(),
                bounds(None, a.min_confidence),
                None
            )))
        }
        "devmap_impact" => {
            let a: ImpactArgs = parse(name, arguments)?;
            if a.layers.unwrap_or(false) {
                if a.min_rung.is_some() {
                    return Ok(json!(crate::codeintel::CodeintelResponse::<
                        crate::codeintel::CodeintelEdge,
                    >::unavailable(
                        "`layers` and `min_rung` cannot be combined: distance bands are walked without a rung floor"
                    )));
                }
                let layered = crate::codeintel::impact_layered_with_bounds(
                    &a.repo_path,
                    &a.target,
                    a.budget,
                    bounds(a.depth, None),
                    None,
                );
                let mut out = json!(layered.edges);
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("blast_radius".into(), json!(layered.blast_radius));
                }
                Ok(out)
            } else {
                Ok(json!(crate::codeintel::impact_at_rung(
                    &a.repo_path,
                    &a.target,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, None),
                    None
                )))
            }
        }
        "devmap_trace" => {
            let a: TraceArgs = parse(name, arguments)?;
            if let Some(to) = a.to.as_deref() {
                Ok(json!(crate::codeintel::trace_between_at_rung(
                    &a.repo_path,
                    &a.from,
                    to,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, None),
                    None
                )))
            } else {
                Ok(json!(crate::codeintel::trace_from_at_rung(
                    &a.repo_path,
                    &a.from,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, None),
                    None
                )))
            }
        }
        "devmap_neighbors" => {
            let a: NeighborsArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::neighbors_envelope(
                crate::codeintel::neighbors(
                    &a.repo_path,
                    &a.targets,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, a.min_confidence)
                )
            )))
        }
        "devmap_dead_symbols" => {
            let a: DevmapBudgetArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::dead_symbols(
                &a.repo_path,
                a.budget
            )))
        }
        "devmap_clones" => {
            let a: ClonesArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::clones_with(
                &a.repo_path,
                a.budget,
                a.kind.as_deref(),
                a.min_nodes,
                a.path.as_deref(),
            )))
        }
        "devmap_preview" => {
            let a: PreviewArgs = parse(name, arguments)?;
            Ok(proxy_devmap_preview(
                &a.repo_path,
                &a.file,
                &a.content,
                a.budget,
                a.min_confidence,
            ))
        }
        "devmap_explore" => {
            let a: ExploreArgs = parse(name, arguments)?;
            let options = name_query_options(
                a.paths,
                a.path,
                a.languages,
                a.language,
                a.kinds,
                a.kind,
                true,
                false,
            );
            Ok(json!(crate::codeintel::explore_with(
                &a.repo_path,
                &a.query,
                a.budget.or(Some(devmap_query::Budget::EXPLORE)),
                a.limit,
                bounds(a.depth, a.min_confidence),
                &options
            )))
        }
        "devmap_affected_tests" => {
            let a: AffectedTestsArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::affected_tests(
                &a.repo_path,
                &a.targets,
                a.budget,
                bounds(a.depth, a.min_confidence)
            )))
        }
        "devmap_ask_evidence" => {
            let a: AskEvidenceArgs = parse(name, arguments)?;
            let paths = a.paths.unwrap_or_default();
            let languages = a.languages.unwrap_or_default();
            Ok(json!(crate::codeintel::ask_evidence_with(
                &a.repo_path,
                &a.query,
                a.budget,
                a.min_confidence,
                &paths,
                &languages,
                true,
            )))
        }
        _ => Err(format!("Unknown tool: {name}").into()),
    }
}

fn preview_unavailable(file: &str, reason: impl Into<String>) -> Value {
    json!({
        "available": false,
        "reason": reason.into(),
        "file_path": file,
        "delta_available": false,
    })
}

fn proxy_devmap_preview(
    repo_path: &str,
    file: &str,
    content: &str,
    budget: Option<u32>,
    min_confidence: Option<f32>,
) -> Value {
    // Trust is decided before anything else, so the answer for a repository
    // does not depend on whether `devmap` happens to be on this host's PATH.
    // A repository that names a program is refused, as every other devmap_*
    // read refuses it.
    let repo = match crate::engine::git_cli::validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(e) => return preview_unavailable(file, e.into_message()),
    };
    // An inert repository is readable without an approval, but the preview runs
    // the `devmap` program in it, which only an approval allows.
    if crate::repository_trust::require(&repo).is_err() {
        return preview_unavailable(
            file,
            format!(
                "devmap_preview runs the devmap program, which Waylode starts only in a repository a person approved; \
                 this one is readable without an approval, so the other devmap_* reads answer here. Approve it in Waylode \
                 or with {}, or run `devmap preview` yourself",
                crate::repository_trust::trust_command(&repo)
            ),
        );
    }
    let binary = match crate::devmap::cli::resolve_binary() {
        Ok(b) => b,
        Err(_) => {
            return json!(crate::codeintel::preview(repo_path, file, content, budget));
        }
    };
    proxy_devmap_preview_with(
        &binary.path,
        repo_path,
        file,
        content,
        budget,
        min_confidence,
        |bin, repo, args, stdin| {
            let cmd = crate::engine::process::build_capture_command(
                bin,
                args,
                Some(repo),
                &[],
                None,
                None,
            );
            crate::engine::process::run_bounded_capped(
                cmd,
                "devmap",
                crate::devmap::cli::PREVIEW_DEADLINE,
                Some(stdin),
                crate::devmap::cli::STDOUT_CAP,
            )?
            .require_complete("devmap")
            .map(|run| (run.success, run.status_code, run.stdout, run.stderr))
        },
    )
}

fn proxy_devmap_preview_with<F>(
    binary_path: &str,
    repo_path: &str,
    file: &str,
    content: &str,
    budget: Option<u32>,
    min_confidence: Option<f32>,
    runner: F,
) -> Value
where
    F: FnOnce(
        &str,
        &std::path::Path,
        &[&str],
        &[u8],
    ) -> Result<(bool, i32, Vec<u8>, Vec<u8>), CommandError>,
{
    if file.trim().is_empty() {
        return preview_unavailable(file, "file must not be blank");
    }
    let repo = match crate::engine::git_cli::validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(e) => return preview_unavailable(file, e.into_message()),
    };
    let repo_str = repo.to_string_lossy().into_owned();
    let budget_str = budget.map(|b| b.to_string());
    let min_confidence_str = min_confidence.map(|c| c.to_string());
    let mut args: Vec<&str> = vec![
        "preview",
        "--file",
        file,
        "--content",
        "-",
        "--root",
        &repo_str,
        "--json",
        "--progress",
        "never",
    ];
    if let Some(b) = budget_str.as_deref() {
        args.push("--budget");
        args.push(b);
    }
    if let Some(mc) = min_confidence_str.as_deref() {
        args.push("--min-confidence");
        args.push(mc);
    }
    let (success, status_code, stdout, stderr) =
        match runner(binary_path, &repo, &args, content.as_bytes()) {
            Ok(out) => out,
            Err(e) => return preview_unavailable(file, e.into_message()),
        };
    let stdout_str = String::from_utf8_lossy(&stdout);
    let stderr_str = String::from_utf8_lossy(&stderr);
    if !success {
        let msg = stderr_str.trim();
        let detail = if msg.is_empty() {
            stdout_str.trim()
        } else {
            msg
        };
        let reason = if detail.is_empty() {
            format!("devmap preview exited {status_code}")
        } else {
            detail.chars().take(512).collect()
        };
        return preview_unavailable(file, reason);
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(stdout_str.trim()) else {
        return preview_unavailable(file, "devmap preview returned non-JSON stdout");
    };
    if let Some(err) = obj.get("error").and_then(Value::as_str) {
        return preview_unavailable(file, err);
    }
    obj.insert("available".into(), json!(true));
    obj.insert("reason".into(), Value::Null);
    obj.entry("file_path").or_insert_with(|| json!(file));
    obj.entry("delta_available").or_insert_with(|| json!(false));
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_values_match(actual: Option<&Value>, expected: Option<&Value>) -> bool {
        match (actual, expected) {
            (None, None) => true,
            (Some(Value::Number(a)), Some(Value::Number(b))) => {
                if let (Some(ai), Some(bi)) = (a.as_i64(), b.as_i64()) {
                    ai == bi
                } else if let (Some(af), Some(bf)) = (a.as_f64(), b.as_f64()) {
                    (af - bf).abs() < 1e-9
                } else {
                    false
                }
            }
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// Verifies that every one of Waylode's 12 `devmap_*` MCP tools matches
    /// the vendored DevCouncil contract (`contracts/devmap.mcp.schema.json`) in
    /// parameter names, `required`, `type`, `enum`, `default`, `minimum`, and
    /// `maximum`, and that `devmap_status` emits all 15 upstream status fields.
    #[test]
    fn advertised_schemas_and_status_match_vendored_contract() {
        let contract: Value =
            serde_json::from_str(include_str!("../../../contracts/devmap.mcp.schema.json"))
                .expect("vendored devmap.mcp.schema.json must parse");

        let definitions = tool_definitions();
        let advertised: Vec<&str> = definitions
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(advertised, TOOL_NAMES);
        assert_eq!(TOOL_NAMES.len(), 12);

        let contract_tools = contract["tools"].as_array().expect("contract.tools array");
        for def in &definitions {
            let name = def["name"].as_str().unwrap();
            let upstream = contract_tools
                .iter()
                .find(|t| t["name"].as_str() == Some(name))
                .unwrap_or_else(|| panic!("{name} missing from vendored contract"));

            let waylode_schema = &def["inputSchema"];
            let upstream_schema = &upstream["inputSchema"];
            assert_eq!(
                waylode_schema["additionalProperties"],
                json!(false),
                "{name}: additionalProperties must be false"
            );

            let waylode_props = waylode_schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{name}: missing waylode properties"));
            let upstream_props = upstream_schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{name}: missing upstream properties"));

            let waylode_keys: std::collections::BTreeSet<&str> =
                waylode_props.keys().map(String::as_str).collect();
            let upstream_keys: std::collections::BTreeSet<&str> = upstream_props
                .keys()
                .map(String::as_str)
                .filter(|k| *k != "root")
                .collect();
            assert_eq!(
                waylode_keys, upstream_keys,
                "{name}: inputSchema properties drift from upstream contract"
            );

            let waylode_req: std::collections::BTreeSet<&str> = waylode_schema["required"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut expected_req: std::collections::BTreeSet<&str> = upstream_schema["required"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            expected_req.insert("repo_path");
            assert_eq!(
                waylode_req, expected_req,
                "{name}: required fields drift from upstream contract"
            );

            for (prop_name, up_prop) in upstream_props {
                if prop_name == "root" {
                    continue;
                }
                let wl_prop = &waylode_props[prop_name];
                assert_eq!(
                    wl_prop["type"], up_prop["type"],
                    "{name}.{prop_name}: type mismatch"
                );
                assert_eq!(
                    wl_prop.get("enum"),
                    up_prop.get("enum"),
                    "{name}.{prop_name}: enum mismatch"
                );
                assert!(
                    json_values_match(wl_prop.get("default"), up_prop.get("default")),
                    "{name}.{prop_name}: default mismatch: waylode={:?}, upstream={:?}",
                    wl_prop.get("default"),
                    up_prop.get("default")
                );
                if up_prop.get("minimum").is_some() {
                    assert!(
                        json_values_match(wl_prop.get("minimum"), up_prop.get("minimum")),
                        "{name}.{prop_name}: minimum mismatch: waylode={:?}, upstream={:?}",
                        wl_prop.get("minimum"),
                        up_prop.get("minimum")
                    );
                }
                if up_prop.get("maximum").is_some() {
                    assert!(
                        json_values_match(wl_prop.get("maximum"), up_prop.get("maximum")),
                        "{name}.{prop_name}: maximum mismatch: waylode={:?}, upstream={:?}",
                        wl_prop.get("maximum"),
                        up_prop.get("maximum")
                    );
                }
            }
        }

        // Verify live `devmap_status` payload and its outputSchema contain every
        // required field from the vendored contract's `status_output`.
        let status_required: Vec<&str> = contract["status_output"]["required"]
            .as_array()
            .expect("status_output.required")
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(status_required.len(), 15);

        let status_def = definitions
            .iter()
            .find(|t| t["name"] == "devmap_status")
            .unwrap();
        let status_schema_props = status_def["outputSchema"]["properties"]
            .as_object()
            .expect("devmap_status outputSchema.properties");
        let status_schema_req: std::collections::BTreeSet<&str> = status_def["outputSchema"]
            ["required"]
            .as_array()
            .expect("devmap_status outputSchema.required")
            .iter()
            .filter_map(Value::as_str)
            .collect();

        let (_dir, root) = two_hop_repo();
        let live_status = ask("devmap_status", json!({ "repo_path": root }));
        let live_obj = live_status
            .as_object()
            .expect("devmap_status must return a JSON object");

        for field in &status_required {
            assert!(
                status_schema_props.contains_key(*field),
                "devmap_status outputSchema.properties missing upstream field `{field}`"
            );
            assert!(
                status_schema_req.contains(*field),
                "devmap_status outputSchema.required missing upstream field `{field}`"
            );
            assert!(
                live_obj.contains_key(*field),
                "live devmap_status response missing upstream field `{field}`: {live_status}"
            );
        }
    }

    /// A two-hop chain behind one indexed generation: `probe_caller` calls
    /// `probe_callee` (confidence 0.9), which calls `probe_island` (0.3).
    fn two_hop_repo() -> (tempfile::TempDir, String) {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        let root = dir.path().to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
            .expect("open fixture db");
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (1, 2, 3, 'probe_callee', 'probe_island', 'Calls', 0.3, 1, NULL)",
            [],
        )
        .expect("insert second hop");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (3, 0, 'probe_island', 'probe_island', 'Function', 0, 20, 1)",
            [],
        )
        .expect("insert island node");
        let fts_rowid = 3i64 << 24;
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, 'probe_island', 'probe_island', 'src/island.rs')",
            [fts_rowid],
        )
        .expect("insert island fts row");
        conn.close().expect("close fixture db");
        (dir, root)
    }

    fn callee_symbols(entry: &Value) -> Vec<String> {
        entry["callees"]["items"]
            .as_array()
            .expect("callees.items")
            .iter()
            .map(|e| e["target_symbol"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn neighbors_answers_an_object_in_the_codeintel_envelope() {
        let (_dir, root) = two_hop_repo();
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": root, "targets": ["probe_caller"] }),
        )
        .expect("neighbors answers");
        assert!(
            out.is_object(),
            "an array fails the declared outputSchema: {out}"
        );
        for key in [
            "source_freshness",
            "available",
            "total",
            "shown",
            "truncated",
        ] {
            assert!(out.get(key).is_some(), "envelope lacks {key}: {out}");
        }
        assert_eq!(out["available"], true, "{out}");
        assert_eq!(out["items"][0]["target"], "probe_caller", "{out}");
    }

    #[test]
    fn neighbors_honours_depth() {
        let (_dir, root) = two_hop_repo();
        let walk = |depth: u64| {
            let out = handle(
                "devmap_neighbors",
                &json!({ "repo_path": root, "targets": ["probe_caller"], "depth": depth }),
            )
            .expect("neighbors answers");
            callee_symbols(&out["items"][0])
        };
        assert_eq!(
            walk(1),
            ["probe_callee"],
            "depth 1 must not reach the second hop"
        );
        assert!(
            walk(2).contains(&"probe_island".to_string()),
            "depth 2 reaches the second hop"
        );
    }

    #[test]
    fn neighbors_honours_min_rung() {
        let (_dir, root) = two_hop_repo();
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": root, "targets": ["probe_caller"], "depth": 2, "min_rung": "high" }),
        )
        .expect("neighbors answers");
        assert_eq!(
            callee_symbols(&out["items"][0]),
            ["probe_callee"],
            "the 0.3 edge is below min_rung=high: {out}"
        );
    }

    fn edge_symbols(out: &Value) -> Vec<(String, String)> {
        out["items"]
            .as_array()
            .unwrap_or_else(|| panic!("no items: {out}"))
            .iter()
            .map(|e| {
                (
                    e["source_symbol"].as_str().unwrap().to_string(),
                    e["target_symbol"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn ask(name: &str, arguments: Value) -> Value {
        handle(name, &arguments).unwrap_or_else(|e| panic!("{name} errored: {e}", e = e.message()))
    }

    #[test]
    fn impact_honours_depth_min_rung_and_layers() {
        let (_dir, root) = two_hop_repo();
        let at = |extra: Value| {
            let mut args = json!({ "repo_path": root, "target": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            ask("devmap_impact", args)
        };
        let callee_hop = ("probe_callee".to_string(), "probe_island".to_string());
        let caller_hop = ("probe_caller".to_string(), "probe_callee".to_string());
        assert_eq!(
            edge_symbols(&at(json!({ "depth": 1 }))),
            std::slice::from_ref(&callee_hop),
            "depth 1 stops at the direct caller"
        );
        assert!(
            edge_symbols(&at(json!({ "depth": 2 }))).contains(&caller_hop),
            "depth 2 reaches the second caller"
        );
        assert!(
            !edge_symbols(&at(json!({ "depth": 2, "min_rung": "high" }))).contains(&callee_hop),
            "the 0.3 edge is below min_rung=high"
        );
        let layered = at(json!({ "depth": 2, "layers": true }));
        assert_eq!(layered["available"], true, "{layered}");
        assert!(
            layered["blast_radius"]["layers"]["items"]
                .as_array()
                .is_some_and(|layers| !layers.is_empty()),
            "layers=true must populate blast_radius.layers: {layered}"
        );
        let refused = at(json!({ "depth": 2, "layers": true, "min_rung": "high" }));
        assert_eq!(
            refused["available"], false,
            "layers=true with min_rung must be refused: {refused}"
        );
    }

    #[test]
    fn dependencies_honour_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let edges = |min_confidence: f64| {
            edge_symbols(&ask(
                "devmap_dependencies",
                json!({ "repo_path": root, "target": "src/caller.rs", "min_confidence": min_confidence }),
            ))
        };
        assert_eq!(
            edges(0.5),
            [("probe_caller".to_string(), "probe_callee".to_string())]
        );
        assert!(
            edges(0.95).is_empty(),
            "the 0.9 edge is below min_confidence"
        );
        let refused = ask(
            "devmap_dependencies",
            json!({ "repo_path": root, "target": "src/caller.rs", "min_confidence": 2 }),
        );
        assert_eq!(refused["available"], false, "{refused}");
    }

    #[test]
    fn trace_honours_depth_min_rung_and_optional_to() {
        let (_dir, root) = two_hop_repo();
        let trace = |extra: Value| {
            let mut args =
                json!({ "repo_path": root, "from": "probe_caller", "to": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            edge_symbols(&ask("devmap_trace", args)).len()
        };
        assert_eq!(trace(json!({ "depth": 1 })), 0, "no path within one hop");
        assert_eq!(
            trace(json!({ "depth": 2 })),
            2,
            "a two-edge path within two hops"
        );
        assert_eq!(
            trace(json!({ "depth": 2, "min_rung": "high" })),
            0,
            "the path needs the 0.3 edge"
        );
        // Omitting `to` walks forward from `from`.
        let forward = ask(
            "devmap_trace",
            json!({ "repo_path": root, "from": "probe_caller", "depth": 2 }),
        );
        assert_eq!(forward["available"], true, "{forward}");
        assert!(
            edge_symbols(&forward)
                .contains(&("probe_caller".to_string(), "probe_callee".to_string())),
            "from-only trace must walk forward callees: {forward}"
        );
    }

    #[test]
    fn explore_honours_depth_and_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let reach = |extra: Value| {
            let mut args = json!({ "repo_path": root, "query": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            ask("devmap_explore", args)["blast_radius"]["layers"]["items"]
                .as_array()
                .expect("layers")
                .iter()
                .map(|l| l["depth"].as_u64().unwrap())
                .max()
                .unwrap_or(0)
        };
        assert_eq!(
            reach(json!({ "depth": 1 })),
            1,
            "depth 1 yields no depth-2 layer"
        );
        assert_eq!(
            reach(json!({ "depth": 2 })),
            2,
            "depth 2 yields the second layer"
        );
        assert_eq!(
            reach(json!({ "depth": 2, "min_confidence": 0.5 })),
            0,
            "the only edge into probe_island is 0.3"
        );
    }

    #[test]
    fn out_of_range_bounds_are_refused_not_clamped() {
        let (_dir, root) = two_hop_repo();
        for (name, base) in [
            ("devmap_impact", json!({ "target": "probe_island" })),
            ("devmap_dependencies", json!({ "target": "src/caller.rs" })),
            (
                "devmap_trace",
                json!({ "from": "probe_caller", "to": "probe_island" }),
            ),
            ("devmap_explore", json!({ "query": "probe_island" })),
            (
                "devmap_affected_tests",
                json!({ "targets": ["probe_island"] }),
            ),
            ("devmap_neighbors", json!({ "targets": ["probe_island"] })),
        ] {
            for bad in [
                json!({ "depth": 0 }),
                json!({ "depth": 65 }),
                json!({ "min_confidence": 1.5 }),
                json!({ "min_confidence": -0.1 }),
            ] {
                let key = bad.as_object().unwrap().keys().next().unwrap();
                let declared = tool_definitions().into_iter().any(|t| {
                    t["name"] == name && t["inputSchema"]["properties"][key.as_str()].is_object()
                });
                if !declared {
                    continue;
                }
                let mut args = json!({ "repo_path": root });
                args.as_object_mut()
                    .unwrap()
                    .extend(base.as_object().unwrap().clone());
                args.as_object_mut()
                    .unwrap()
                    .extend(bad.as_object().unwrap().clone());
                let out = ask(name, args);
                assert_eq!(
                    out["available"], false,
                    "{name} {bad} must be refused: {out}"
                );
            }
        }
    }

    #[test]
    fn neighbors_reports_a_failed_walk_as_unavailable_not_an_error() {
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": "/no/such/repo", "targets": ["x"] }),
        )
        .expect("an unavailable envelope, not a protocol error");
        assert_eq!(out["available"], false, "{out}");
        assert!(out["reason"].is_string(), "{out}");
    }

    /// Drops every `source_freshness.verified_age_ms`: the milliseconds since
    /// the store's cached walk, which grow between two otherwise identical
    /// asks (1 then 2 when a millisecond boundary falls between them), so two
    /// answers are compared on what the arguments decide.
    fn without_verification_age(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.remove("verified_age_ms");
                object.values_mut().for_each(without_verification_age);
            }
            Value::Array(items) => items.iter_mut().for_each(without_verification_age),
            _ => {}
        }
    }

    /// The validator calls `5.0` an integer, so the handler has to answer it as
    /// 5 rather than refuse it or read it as absent.
    #[test]
    fn devmap_depth_5_0_matches_depth_5() {
        let (_dir, root) = two_hop_repo();
        for (name, base) in [
            ("devmap_impact", json!({ "target": "probe_island" })),
            (
                "devmap_trace",
                json!({ "from": "probe_caller", "to": "probe_island" }),
            ),
            ("devmap_explore", json!({ "query": "probe_island" })),
            (
                "devmap_affected_tests",
                json!({ "targets": ["probe_island"] }),
            ),
            ("devmap_neighbors", json!({ "targets": ["probe_caller"] })),
        ] {
            let answer = |depth: Value| {
                let mut args = json!({ "repo_path": root, "depth": depth, "budget": 5000 });
                args.as_object_mut()
                    .unwrap()
                    .extend(base.as_object().unwrap().clone());
                let mut out = ask(name, args);
                without_verification_age(&mut out);
                out
            };
            assert_eq!(answer(json!(5.0)), answer(json!(5)), "{name}");
            assert_eq!(answer(json!(1.0)), answer(json!(1)), "{name}");
        }
    }

    /// `chain_4 -> chain_3 -> chain_2 -> chain_1 -> chain_0`, so the callers of
    /// `chain_0` sit one to four hops away. Each hop is a deterministic edge.
    fn caller_chain_repo() -> (tempfile::TempDir, String) {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        let root = dir.path().to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
            .expect("open fixture db");
        // `generation_nodes` and `nodes_fts_map` are views over `file_rows` +
        // `payload_nodes`, so the chain lives in `src/island.rs`'s payload (3)
        // and its FTS rowid is `payload_id << 24 | ord_in_file`.
        for k in 0i64..=4 {
            let name = format!("chain_{k}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (3, ?1, ?2, ?2, 'Function', 0, 20, 1)",
                (k, &name),
            )
            .expect("insert chain node");
            let fts_rowid = (3i64 << 24) | k;
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?2, 'src/island.rs')",
                (fts_rowid, &name),
            )
            .expect("insert chain fts row");
            if k > 0 {
                conn.execute(
                    "INSERT INTO edge_rows
                       (edge_id, source_file_id, target_file_id,
                        source_symbol, target_symbol, edge_kind, confidence,
                        valid_from, valid_to)
                     VALUES (?1, 3, 3, ?2, ?3, 'Calls', 0.9, 1, NULL)",
                    (20 + k, &name, format!("chain_{}", k - 1)),
                )
                .expect("insert chain edge");
            }
        }
        conn.close().expect("close fixture db");
        (dir, root)
    }

    /// The schema says "default 3", and so does the standalone `devmap mcp`. A
    /// call that names no depth has to walk that far, not the app's own cap of 10.
    #[test]
    fn the_default_depth_is_the_advertised_one() {
        let (_dir, root) = caller_chain_repo();
        for definition in tool_definitions() {
            let depth = &definition["inputSchema"]["properties"]["depth"];
            if depth.is_object() {
                assert!(
                    depth["description"].as_str().unwrap().contains(&format!(
                        "default {}",
                        crate::codeintel::MCP_DEFAULT_WALK_DEPTH
                    )),
                    "{}: {depth}",
                    definition["name"]
                );
            }
        }
        let reached = |extra: Value| {
            let mut args = json!({ "repo_path": root, "target": "chain_0" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let out = ask("devmap_impact", args);
            (edge_symbols(&out).len(), out["walk_incomplete"].is_string())
        };
        assert_eq!(
            reached(json!({})),
            reached(json!({ "depth": 3 })),
            "no depth must mean the advertised depth"
        );
        assert_eq!(reached(json!({})).0, 3, "three hops of a four-hop chain");
        assert!(reached(json!({})).1, "the cut is disclosed");
        assert_eq!(reached(json!({ "depth": 10 })), (4, false));
    }

    /// `explore` and `neighbors` take the same default through the same
    /// `bounds()`; `affected_tests` does too, but refuses a fixture whose source
    /// tree differs from the index, so it cannot be driven from this one.
    #[test]
    fn the_default_depth_bounds_explore_and_neighbors() {
        let (_dir, root) = caller_chain_repo();
        let explored = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "chain_0", "budget": 20000 }),
        );
        let deepest = explored["blast_radius"]["layers"]["items"]
            .as_array()
            .expect("layers")
            .iter()
            .map(|l| l["depth"].as_u64().unwrap())
            .max();
        assert_eq!(deepest, Some(3), "{explored}");
        let neighbors = ask(
            "devmap_neighbors",
            json!({ "repo_path": root, "targets": ["chain_0"], "budget": 20000 }),
        );
        let callers = neighbors["items"][0]["callers"]["items"]
            .as_array()
            .expect("callers");
        assert_eq!(callers.len(), 3, "{neighbors}");
    }

    #[test]
    fn explore_carries_source_callers_and_callees() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        let definition = &out["definitions"]["items"][0];
        assert_eq!(definition["symbol_name"], "probe_caller", "{out}");
        assert_eq!(
            definition["source_span"], "fn probe_caller() { probe_callee(); }\n",
            "{definition}"
        );
        let callees = definition["callees"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("explore carries no callees: {definition}"));
        assert_eq!(callees.len(), 1, "{definition}");
        assert_eq!(callees[0]["target_symbol"], "probe_callee");
        let callers = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe_callee" }),
        );
        let callers = callers["definitions"]["items"][0]["callers"]["items"]
            .as_array()
            .expect("explore carries callers");
        assert_eq!(callers.len(), 1);
        assert_eq!(callers[0]["source_symbol"], "probe_caller");
    }

    #[test]
    fn explore_output_schema_declares_what_it_returns() {
        let definitions = tool_definitions();
        let explore = definitions
            .iter()
            .find(|t| t["name"] == "devmap_explore")
            .unwrap();
        let item =
            &explore["outputSchema"]["properties"]["definitions"]["properties"]["items"]["items"];
        for key in ["source_span", "callers", "callees"] {
            assert!(item["properties"][key].is_object(), "{key}: {item}");
            assert!(
                item["required"].as_array().unwrap().contains(&json!(key)),
                "{key} is always present on this surface: {item}"
            );
        }
    }

    #[test]
    fn search_filters_by_kind_path_and_language() {
        let (_dir, root) = two_hop_repo();
        let names = |extra: Value| {
            let mut args = json!({ "repo_path": root, "query": "probe" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let out = ask("devmap_search", args);
            assert_eq!(out["available"], true, "{out}");
            let mut names: Vec<String> = out["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["symbol_name"].as_str().unwrap().to_string())
                .collect();
            names.sort();
            (names, out)
        };
        assert_eq!(names(json!({})).0.len(), 3, "unfiltered baseline");
        let (by_path, out) = names(json!({ "paths": ["src/caller.rs"] }));
        assert_eq!(by_path, ["probe_caller"], "{out}");
        assert_eq!(out["total"], 1, "total counts only what passes: {out}");
        assert!(out["scope"].is_object(), "the filter is echoed: {out}");
        let (by_singular, _) = names(json!({ "path": "src/island.rs" }));
        assert_eq!(by_singular, ["probe_island"]);
        assert_eq!(names(json!({ "language": "rust" })).0.len(), 3);
        assert_eq!(names(json!({ "kind": "Function" })).0.len(), 3);
        let refused = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe", "kinds": ["no-such-kind"] }),
        );
        assert_eq!(refused["available"], false, "{refused}");
        assert!(
            refused["reason"].as_str().unwrap().contains("no-such-kind"),
            "{refused}"
        );
        let missing = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe", "paths": ["nowhere/"] }),
        );
        assert_eq!(
            missing["available"], false,
            "a prefix that names nothing is refused, not answered empty: {missing}"
        );
    }

    #[test]
    fn explore_filters_by_path() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe", "paths": ["src/callee.rs"] }),
        );
        let names: Vec<&str> = out["definitions"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["symbol_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["probe_callee"], "{out}");
        assert!(out["definitions"]["scope"].is_object(), "{out}");
    }

    /// `source_freshness.fresh` is a verified boolean when the tree matches the
    /// index, and the answer says why when it cannot be.
    #[test]
    fn search_and_explore_verify_whole_tree_freshness() {
        let repo = crate::codeintel::tests::freshness_audit_matching_source_fixture();
        let root = repo.path().to_string_lossy().into_owned();
        // The fixture's payloads carry stamps no current analyzer wrote. The
        // tree matches the stored hashes, but the index is not the one this
        // build would write (a resolver-stale base), so the walk certifies
        // nothing and says why rather than answering `true`.
        let obsolete = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert_eq!(
            obsolete["source_freshness"]["fresh"],
            Value::Null,
            "{obsolete}"
        );
        assert!(
            obsolete["source_freshness"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("resolver-stale base")),
            "{obsolete}"
        );
        // Restamped as the current analyzer and resolver wrote it, the same
        // matching tree is verified fresh.
        crate::codeintel::tests::stamp_current_payload_identity(repo.path());
        let search = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert_eq!(search["source_freshness"]["fresh"], true, "{search}");
        let explore = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        let definitions = &explore["definitions"];
        assert_eq!(definitions["source_freshness"]["fresh"], true, "{explore}");
        let first = &definitions["items"][0];
        assert_eq!(first["callees"]["source_freshness"]["fresh"], true);
        assert_eq!(
            explore["blast_radius"]["layers"]["source_freshness"]["fresh"], true,
            "{explore}"
        );

        std::fs::write(repo.path().join("src/caller.rs"), "fn changed() {}\n").unwrap();
        let stale = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert_eq!(stale["source_freshness"]["fresh"], false, "{stale}");
    }

    #[test]
    fn an_unrunnable_freshness_check_says_why_instead_of_passing() {
        let repo = crate::codeintel::tests::freshness_audit_matching_source_fixture();
        let root = repo.path().to_string_lossy().into_owned();
        let store = devmap_store::Store::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        store
            .enqueue_pending_paths(&["src/caller.rs".to_string()])
            .unwrap();
        drop(store);
        let search = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert!(search["source_freshness"]["fresh"].is_null(), "{search}");
        assert!(
            search["source_freshness"]["reason"]
                .as_str()
                .unwrap()
                .contains("queued"),
            "{search}"
        );
    }

    #[test]
    fn preview_proxies_to_devmap_cli_when_present_and_falls_back_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_string_lossy().into_owned();

        let ok = proxy_devmap_preview_with(
            "/fake/bin/devmap",
            &repo,
            "src/lib.rs",
            "pub fn f() {}",
            Some(500),
            Some(0.75),
            |bin, _, args, stdin| {
                assert_eq!(bin, "/fake/bin/devmap");
                assert!(args.contains(&"--json"));
                assert!(args.contains(&"preview"));
                assert!(args.windows(2).any(|w| w == ["--budget", "500"]));
                assert!(args.windows(2).any(|w| w == ["--min-confidence", "0.75"]));
                assert_eq!(stdin, b"pub fn f() {}");
                Ok((
                    true,
                    0,
                    br#"{"delta_available":true,"file_path":"src/lib.rs","broken_callers":{"items":[]}}"#.to_vec(),
                    Vec::new(),
                ))
            },
        );
        assert_eq!(ok["available"], true);
        assert_eq!(ok["reason"], Value::Null);
        assert_eq!(ok["delta_available"], true);
        assert_eq!(ok["file_path"], "src/lib.rs");
        assert!(ok["broken_callers"].is_object());

        let failed = proxy_devmap_preview_with(
            "/fake/bin/devmap",
            &repo,
            "src/lib.rs",
            "pub fn f() {}",
            None,
            None,
            |_, _, _, _| Ok((false, 1, Vec::new(), b"no devmap index".to_vec())),
        );
        assert_eq!(failed["available"], false);
        assert_eq!(failed["delta_available"], false);
        assert!(failed["reason"]
            .as_str()
            .unwrap()
            .contains("no devmap index"));

        // Missing binary fallback via codeintel::preview.
        let fallback = json!(crate::codeintel::preview(&repo, "src/lib.rs", "x", None));
        assert_eq!(fallback["available"], false);
        assert_eq!(fallback["delta_available"], false);
        assert!(fallback["reason"]
            .as_str()
            .unwrap()
            .contains("devmap preview"));

        // Untrusted repo is refused before spawning devmap.
        let untrusted = tempfile::tempdir().unwrap();
        let refused = proxy_devmap_preview_with(
            "/fake/bin/devmap",
            untrusted.path().to_str().unwrap(),
            "src/lib.rs",
            "x",
            None,
            None,
            |_, _, _, _| panic!("must not spawn devmap on untrusted repo"),
        );
        assert_eq!(refused["available"], false);
        assert_eq!(refused["delta_available"], false);
    }

    #[test]
    fn search_supports_semantic_ranking() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe caller", "semantic": true }),
        );
        assert_eq!(out["available"], true, "{out}");
        assert!(
            out["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|h| h["symbol_name"] == "probe_caller")),
            "semantic search should match probe_caller: {out}"
        );
    }

    #[test]
    fn clones_honours_kind_min_nodes_and_path() {
        let (_dir, root) = two_hop_repo();
        let ok = ask(
            "devmap_clones",
            json!({
                "repo_path": root,
                "kind": "exact",
                "min_nodes": 5,
                "path": "src/"
            }),
        );
        assert_eq!(ok["available"], true, "{ok}");
        let refused = ask(
            "devmap_clones",
            json!({ "repo_path": root, "kind": "not_a_clone_kind" }),
        );
        assert_eq!(refused["available"], false, "{refused}");
        assert!(
            refused["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("not_a_clone_kind"),
            "{refused}"
        );
    }

    #[test]
    fn ask_evidence_schema_matches_upstream_required_fields() {
        let schema = AskEvidenceArgs::object_schema();
        assert_eq!(schema["required"], json!(["repo_path", "query"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert!(schema["properties"]["paths"].is_object());
        assert!(schema["properties"]["languages"].is_object());
    }

    #[test]
    fn devmap_ask_evidence_returns_file_grouped_evidence_on_indexed_fixture() {
        let (_sandbox, _anchor, lane, _c1, _c2, _devmap) =
            crate::codeintel::tests::stacked_regress_fixture();
        let root = lane.to_string_lossy().into_owned();
        let out = ask(
            "devmap_ask_evidence",
            json!({ "repo_path": root, "query": "delta_symptom", "min_confidence": 0.0 }),
        );
        assert_eq!(out["available"], true, "{out}");
        assert!(
            out["files"].as_array().is_some_and(|files| files
                .iter()
                .any(|f| f["file_path"] == "src/delta_caller.rs")),
            "expected delta_caller.rs in ask_evidence files: {out}"
        );
        assert!(out["related_tests"]["available"].is_boolean(), "{out}");
    }
}
