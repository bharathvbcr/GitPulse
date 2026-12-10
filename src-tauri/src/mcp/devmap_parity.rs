//! DevMap tool-name parity for `waylode-mcp` (legacy alias `gitpulse-mcp`).
//!
//! Upstream `devmap_serve::mcp::TOOL_NAMES` is the published surface of the
//! standalone `devmap mcp` server. Waylode does not vendor that crate (it
//! pulls `hyper` / HTTP transport crates Waylode does not otherwise need);
//! instead this module serves a subset of it (15 of upstream's tools) with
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
    "devmap_blast",
    "devmap_suspects",
    "devmap_doc_drift",
];

/// Upstream `devmap_serve::mcp::TOOL_NAMES` tools intentionally omitted from
/// `waylode-mcp`'s embedded DevMap subset, paired with the `devmap` CLI
/// command that answers the same question.
///
/// Calling one of these returns an in-band `isError: true` tool execution error
/// naming the CLI fallback and `WAYLODE_MCP_NO_DEVMAP=1`, whereas truly unknown
/// tool names remain a JSON-RPC `-32602` protocol error.
pub const UNSERVED_UPSTREAM_TOOLS: &[(&str, &str)] = &[
    ("devmap_ask", "devmap ask"),
    ("devmap_skeleton", "devmap skeleton"),
    ("devmap_literals", "devmap literals"),
    ("devmap_routes", "devmap routes"),
    ("devmap_api_impact", "devmap api-impact"),
    ("devmap_cypher", "devmap cypher"),
    ("devmap_workspace_search", "devmap workspace search"),
    ("devmap_workspace_links", "devmap workspace links"),
    ("devmap_federate_impact", "devmap federate impact"),
];

const RUNG_LABELS: &[&str] = &["deterministic", "high", "speculative"];
const CLONE_KINDS: &[&str] = &["exact", "structural"];

fn devmap_budget_spec() -> Spec {
    Spec::int_default(
        "Maximum tokens of results",
        1,
        u64::from(devmap_query::MAX_TOKEN_BUDGET),
        2000,
    )
}

fn devmap_explore_budget_spec() -> Spec {
    Spec::int_default(
        "Maximum tokens of results",
        1,
        u64::from(devmap_query::MAX_TOKEN_BUDGET),
        i64::from(devmap_query::Budget::EXPLORE),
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

fn confidence_spec_defaulting(default: f32) -> Spec {
    Spec::num_default(
        "Minimum edge confidence in [0,1]",
        0.0,
        1.0,
        f64::from(default),
    )
}

fn min_rung_spec() -> Spec {
    Spec::one_of("Optional minimum resolution rung", RUNG_LABELS)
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

// Argument structs for the tools whose shape is their own. `RepoArgs` lives in
// the parent module; `DevmapBudgetArgs` stays here so every `devmap_*` tool
// advertises `devmap_query::MAX_TOKEN_BUDGET` (`100_000`) rather than
// Waylode's `BUDGET_MAX` (`200_000`).

tool_args! {
    pub(super) struct DevmapBudgetArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = devmap_budget_spec(),
    }
}

tool_args! {
    pub(super) struct ClonesArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        kind: Option<String> = Spec::one_of("Restrict to one clone kind. Omit for both.", CLONE_KINDS),
        min_nodes: Option<u32> = Spec::int(
            "Ignore groups whose members are smaller than this AST node count.",
            1,
            u64::from(u32::MAX),
        ),
        path: Option<String> = path_spec("Repository-relative file or directory: only groups holding a symbol from it."),
    }
}

tool_args! {
    pub(super) struct DependenciesArgs {
        repo_path: String = repo_spec(),
        target: String = path_spec("File or symbol whose dependencies to read"),
        budget: Option<u32> = devmap_budget_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct ImpactArgs {
        repo_path: String = repo_spec(),
        target: String = path_spec("Symbol or file path"),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_rung: Option<String> = min_rung_spec(),
        layers: Option<bool> = Spec::flag_default(
            "Also band the reached symbols by hop distance (`blast_radius.layers`). Cannot be combined with `min_rung`.",
            false,
        ),
    }
}

tool_args! {
    pub(super) struct TraceArgs {
        repo_path: String = repo_spec(),
        from: String = path_spec("Origin symbol or file"),
        to: Option<String> = path_spec("Optional destination; when set, returns paths between the two"),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct NeighborsArgs {
        repo_path: String = repo_spec(),
        targets: Vec<String> = targets_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct PreviewArgs {
        repo_path: String = repo_spec(),
        file: String = path_spec("Repository-relative path being edited"),
        content: String = Spec::chars("Proposed full replacement content", 0, 1_048_576),
        budget: Option<u32> = devmap_budget_spec(),
        min_confidence: Option<f32> = confidence_spec_defaulting(devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE),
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
        budget: Option<u32> = devmap_budget_spec(),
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
        budget: Option<u32> = devmap_explore_budget_spec(),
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
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
    }
}

tool_args! {
    pub(super) struct AskEvidenceArgs {
        repo_path: String = repo_spec(),
        query: String = path_spec("A plain-language question or description of behaviour."),
        budget: Option<u32> = devmap_budget_spec(),
        min_confidence: Option<f32> = confidence_spec_defaulting(devmap_query::ASK_DEFAULT_MIN_CONFIDENCE),
        paths: Option<Vec<String>> = paths_spec(),
        languages: Option<Vec<String>> = languages_spec(),
    }
}

pub(super) fn repository_output_schema() -> Value {
    json!({
        "type": "object",
        "description": "Which repository this answer was read from. Check `root` before trusting the payload.",
        "properties": {
            "root": { "type": "string" },
            "store": { "type": "string" },
            "resolved_from": { "type": "string" }
        },
        "required": ["root", "store", "resolved_from"]
    })
}

pub(super) fn with_repository_output(mut schema: Value) -> Value {
    let Some(object) = schema.as_object_mut() else {
        return schema;
    };
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert("repository".into(), repository_output_schema());
    }
    match object.get_mut("required") {
        Some(Value::Array(required)) => {
            if !required.iter().any(|v| v.as_str() == Some("repository")) {
                required.push(json!("repository"));
            }
        }
        _ => {
            object.insert("required".into(), json!(["repository"]));
        }
    }
    schema
}

/// Injects `repository` (`root`, `store`, `resolved_from`) into every `devmap_*`
/// and `waylode_codeintel_*` response envelope so agents can verify identity.
pub(super) fn attach_repository_attribution(mut payload: Value, repo_path: &str) -> Value {
    let resolved_root = crate::engine::git_cli::validate_repo_git_safe(repo_path)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo_path.to_string());
    let store_path = if resolved_root.is_empty() {
        String::new()
    } else {
        crate::codeintel::devmap_db_path(&resolved_root)
            .to_string_lossy()
            .into_owned()
    };
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("repository").or_insert_with(|| {
            json!({
                "root": resolved_root,
                "store": store_path,
                "resolved_from": "repo_path"
            })
        });
    }
    payload
}

tool_args! {
    pub(super) struct BlastArgs {
        repo_path: String = repo_spec(),
        since: Option<String> = path_spec("Base revision for diff range (`since..indexed_head`). Provide `since` or `at`, not both."),
        at: Option<String> = path_spec("Explicit file or line location (`path[:start[-end]]`) at the indexed head. Provide `at` or `since`, not both."),
        depth: Option<u32> = Spec::int(
            "Maximum caller hop depth in code graph (default 3, max 10)",
            1,
            10,
        ),
    }
}

tool_args! {
    pub(super) struct SuspectsArgs {
        repo_path: String = repo_spec(),
        symptom: String = path_spec("Symbol that is misbehaving — a qualified node id, or a bare name"),
        since: String = path_spec("Revision the window opens at (a commit, tag or branch)"),
        depth: Option<u32> = Spec::int(
            "How many call edges out from the symptom to follow (default 3, max 10)",
            1,
            10,
        ),
    }
}

tool_args! {
    pub(super) struct DocDriftArgs {
        repo_path: String = repo_spec(),
        paths: Option<Vec<String>> = Spec::chars_array(
            "Repo-relative Markdown files or directory prefixes to scan. Omit for every indexed Markdown file.",
            64,
            MAX_ARG_CHARS as usize,
        ),
        exclude: Option<Vec<String>> = Spec::chars_array(
            "Repo-relative prefixes to leave out.",
            64,
            MAX_ARG_CHARS as usize,
        ),
        default_excludes: Option<bool> = Spec::Bool {
            desc: "Leave out docs/archive unless a path names something inside it (default true).",
        },
        budget: Option<u32> = devmap_budget_spec(),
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
            "hidden": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "walk_incomplete": { "type": ["string", "null"] },
            "note": { "type": ["string", "null"] },
            "overlay_note": { "type": ["string", "null"] },
            "rungs": { "type": "object" },
            "dead_clusters": { "type": "array" },
            "dead_clusters_truncated": { "type": "integer", "minimum": 0 },
            "dead_clusters_incomplete": { "type": ["string", "null"] },
            "excluded": { "type": "object" },
            "unresolved_namesakes": { "type": "object" },
            "scope": { "type": "object" }
        },
        "required": ["source_freshness", "available", "items", "total", "shown", "hidden", "truncated"]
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

fn coverage_gap_sample_schema(with_sizes: bool) -> Value {
    let mut item_props = json!({
        "path": { "type": "string" },
        "reason": { "type": "string" }
    });
    if with_sizes {
        item_props["bytes"] = json!({ "type": ["integer", "null"], "minimum": 0 });
        item_props["limit"] = json!({ "type": ["integer", "null"], "minimum": 0 });
    }
    json!({
        "type": "object",
        "properties": {
            "total": { "type": "integer", "minimum": 0 },
            "shown": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "paths": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": item_props,
                    "required": ["path", "reason"]
                }
            }
        },
        "required": ["total", "shown", "truncated", "paths"]
    })
}

fn status_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "available": { "type": "boolean" },
            "is_fresh": { "type": ["boolean", "null"] },
            "freshness_reason": { "type": ["string", "null"] },
            "source_freshness": { "type": "object" },
            "analyzer_freshness": { "type": ["boolean", "null"] },
            "pending_count": { "type": ["integer", "null"], "minimum": 0 },
            "db_path": { "type": "string" },
            "generation_id": { "type": ["integer", "null"], "minimum": 0 },
            "total_files": { "type": ["integer", "null"], "minimum": 0 },
            "total_symbols": { "type": ["integer", "null"], "minimum": 0 },
            "total_edges": { "type": ["integer", "null"], "minimum": 0 },
            "node_count": { "type": "integer", "minimum": 0 },
            "edge_count": { "type": "integer", "minimum": 0 },
            "reason": { "type": ["string", "null"] },
            "query_ready": { "type": "boolean" },
            "rebuild_required": { "type": "boolean" },
            "schema_outdated": { "type": "boolean" },
            "degraded_reason": { "type": ["string", "null"] },
            "head_sha": { "type": ["string", "null"] },
            "delta": {
                "type": ["object", "null"],
                "properties": {
                    "added": { "type": "integer", "minimum": 0 },
                    "changed": { "type": "integer", "minimum": 0 },
                    "removed": { "type": "integer", "minimum": 0 },
                    "skipped_over_limit": { "type": "integer", "minimum": 0 },
                    "sample_paths": {
                        "type": "array",
                        "items": { "type": "string" }
                    }
                }
            },
            "coverage_gaps": {
                "type": ["object", "null"],
                "properties": {
                    "discovery_refused": coverage_gap_sample_schema(false),
                    "parse_failed": coverage_gap_sample_schema(false),
                    "pattern_recovered": coverage_gap_sample_schema(false),
                    "call_blind": coverage_gap_sample_schema(false),
                    "import_blind": coverage_gap_sample_schema(false),
                    "not_parsed": coverage_gap_sample_schema(false),
                    "partial_parse": coverage_gap_sample_schema(false),
                    "resolution_budget": coverage_gap_sample_schema(false),
                    "over_limit": coverage_gap_sample_schema(true),
                    "excluded_by_policy": coverage_gap_sample_schema(false)
                }
            },
            "quarantined_count": { "type": ["integer", "null"], "minimum": 0 },
            "edge_resolution_source": { "type": ["string", "null"] },
            "edge_confidence_mismatches": { "type": ["integer", "null"] },
            "resolution_rate": { "type": ["object", "null"] }
        },
        "required": [
            "available",
            "source_freshness",
            "db_path",
            "query_ready",
            "rebuild_required",
            "schema_outdated",
            "generation_id",
            "pending_count",
            "node_count",
            "edge_count",
            "is_fresh",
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
            "exemption_reason": { "type": ["string", "null"] },
            "evidence": {
                "type": ["object", "null"],
                "properties": {
                    "sites": { "type": "integer", "minimum": 0 },
                    "first_path": { "type": ["string", "null"] },
                    "first_byte": { "type": ["integer", "null"], "minimum": 0 },
                    "first_line": { "type": ["integer", "null"], "minimum": 1 }
                },
                "required": ["sites"]
            }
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
            "delta_available": { "type": "boolean" },
            "parse_status": { "type": "string" },
            "file_is_indexed": { "type": "boolean" },
            "compared_against": { "type": "string" },
            "degraded_reason": { "type": ["string", "null"] },
            "symbols": { "type": "array" },
            "bodies_not_compared": { "type": "integer", "minimum": 0 },
            "ambiguous_callers": { "type": "integer", "minimum": 0 },
            "broken_callers": { "type": "object" }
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

fn impact_output_schema() -> Value {
    // Supports both flat edge envelopes (`layers: false`/omitted) and layered
    // blast-radius payloads (`layers: true`): the flat envelope's properties
    // stay declared, but only `available` is required because the layered
    // answer carries `edges` + `blast_radius` instead of top-level `items`.
    let mut schema = envelope_schema(edge_schema());
    if let Some(object) = schema.as_object_mut() {
        if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert("edges".into(), envelope_schema(edge_schema()));
            properties.insert("blast_radius".into(), blast_radius_schema());
        }
        object.insert("required".into(), json!(["available"]));
    }
    schema
}

fn blast_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "response": envelope_schema(json!({ "type": "object" })),
            "change": { "type": "string" },
            "complete": { "type": "boolean" },
            "seeds": { "type": "array" },
            "unattributed": { "type": "array" },
            "impacted": { "type": "array" },
            "files": { "type": "array" },
            "modules": { "type": "array" },
            "affected_tests": { "type": "array" },
            "owners": { "type": "array" },
            "scope": { "type": ["object", "null"] }
        },
        "required": [
            "response", "change", "complete", "seeds", "unattributed",
            "impacted", "files", "modules", "affected_tests", "owners", "scope"
        ]
    })
}

fn suspects_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "response": envelope_schema(json!({ "type": "object" })),
            "scope": {
                "type": ["object", "null"],
                "properties": {
                    "indexed_head": { "type": "string" },
                    "since": { "type": "string" },
                    "cone_size": { "type": "integer" },
                    "blamed_symbols": { "type": "integer" },
                    "refusals": { "type": "array" }
                },
                "required": ["indexed_head", "since", "cone_size", "blamed_symbols", "refusals"]
            }
        },
        "required": ["response", "scope"]
    })
}

fn doc_drift_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "available": { "type": "boolean" },
            "docs_scanned": { "type": "integer", "minimum": 0 },
            "docs_total": { "type": "integer", "minimum": 0 },
            "default_excludes": { "type": "array", "items": { "type": "string" } },
            "docs_excluded_by_default": { "type": "integer", "minimum": 0 },
            "scope_note": { "type": ["string", "null"] },
            "references": { "type": "integer", "minimum": 0 },
            "checked": { "type": "object" },
            "skipped": { "type": "object" },
            "findings": { "type": "array" },
            "shown": { "type": "integer", "minimum": 0 },
            "hidden": { "type": "integer", "minimum": 0 },
            "total": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "tokens_used": { "type": "integer", "minimum": 0 },
            "walk_incomplete": { "type": ["string", "null"] }
        },
        "required": [
            "available", "docs_scanned", "docs_total", "references", "checked",
            "skipped", "findings", "shown", "hidden", "total", "truncated", "tokens_used"
        ]
    })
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
            with_repository_output(status_output_schema()),
        ),
        tool(
            "devmap_search",
            "DevMap search",
            "Find symbols by name across the indexed repository.",
            SearchArgs::properties(),
            &SearchArgs::required(),
            with_repository_output(search_output_schema()),
        ),
        tool(
            "devmap_dependencies",
            "DevMap dependencies",
            "Outgoing edges from a file in the code graph. These are the file's direct edges, so there is no depth to bound.",
            DependenciesArgs::properties(),
            &DependenciesArgs::required(),
            with_repository_output(envelope_schema(edge_schema())),
        ),
        tool(
            "devmap_impact",
            "DevMap impact",
            "Downstream blast radius / affected callers for a symbol or file. Pass `layers: true` to band reached symbols by hop distance (`blast_radius.layers`); `layers: true` cannot be combined with `min_rung`.",
            ImpactArgs::properties(),
            &ImpactArgs::required(),
            with_repository_output(impact_output_schema()),
        ),
        tool(
            "devmap_trace",
            "DevMap trace",
            "Forward call paths from a symbol, or shortest edge path between two symbols when `to` is supplied.",
            TraceArgs::properties(),
            &TraceArgs::required(),
            with_repository_output(envelope_schema(edge_schema())),
        ),
        tool(
            "devmap_neighbors",
            "DevMap neighbors",
            "Callers and callees for up to 16 targets in one exchange.",
            NeighborsArgs::properties(),
            &NeighborsArgs::required(),
            with_repository_output(neighbors_output_schema()),
        ),
        tool(
            "devmap_dead_symbols",
            "DevMap dead symbols",
            "Unreferenced symbols. Unavailable is reported; an empty list never means the check did not run.",
            DevmapBudgetArgs::properties(),
            &DevmapBudgetArgs::required(),
            with_repository_output(dead_symbols_output_schema()),
        ),
        tool(
            "devmap_clones",
            "DevMap clones",
            "Duplicate and structurally similar code groups.",
            ClonesArgs::properties(),
            &ClonesArgs::required(),
            with_repository_output(clones_output_schema()),
        ),
        tool(
            "devmap_preview",
            "DevMap preview",
            "Speculative edit preview: proxies to `devmap preview --json` in a repository a person approved when `devmap` is available on PATH, and otherwise answers `available: false` with the reason (the binary is missing, or the repository is readable without an approval but running devmap in it needs one).",
            PreviewArgs::properties(),
            &PreviewArgs::required(),
            with_repository_output(preview_output_schema()),
        ),
        tool(
            "devmap_explore",
            "DevMap explore",
            "Definitions matching a query plus callers, callees, and layered blast radius.",
            ExploreArgs::properties(),
            &ExploreArgs::required(),
            with_repository_output(explore_output_schema()),
        ),
        tool(
            "devmap_affected_tests",
            "DevMap affected tests",
            "Test files reachable through the inbound blast radius of the given targets.",
            AffectedTestsArgs::properties(),
            &AffectedTestsArgs::required(),
            with_repository_output(affected_tests_output_schema()),
        ),
        tool(
            "devmap_ask_evidence",
            "DevMap ask evidence",
            "Plain-language behaviour query returning ranked files with verbatim source, call relations between hits, and reachable test files.",
            AskEvidenceArgs::properties(),
            &AskEvidenceArgs::required(),
            with_repository_output(ask_evidence_output_schema()),
        ),
        tool(
            "devmap_blast",
            "DevMap blast",
            "Forward blast radius from a revision range (`since`) or explicit location (`at`) to impacted symbols, files, modules, affected tests, and unattributed lines.",
            BlastArgs::properties(),
            &BlastArgs::required(),
            with_repository_output(blast_output_schema()),
        ),
        tool(
            "devmap_suspects",
            "DevMap suspects",
            "Commits since a known-good revision that touched symbols in a symptom's outbound dependency cone.",
            SuspectsArgs::properties(),
            &SuspectsArgs::required(),
            with_repository_output(suspects_output_schema()),
        ),
        tool(
            "devmap_doc_drift",
            "DevMap doc drift",
            "Markdown documentation references that name code which no longer exists or has moved.",
            DocDriftArgs::properties(),
            &DocDriftArgs::required(),
            with_repository_output(doc_drift_output_schema()),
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
    let (repo_path, payload) = match name {
        "devmap_status" => {
            let a: RepoArgs = parse(name, arguments)?;
            // Waylode's own readiness fields (`query_ready`, `rebuild_required`,
            // the structured `source_freshness`) lead; the upstream devmap-serve
            // keys the desktop status does not carry (`node_count`, `edge_count`,
            // `head_sha`, `delta`, ...) are filled in from `status_upstream`.
            let mut out = json!(crate::codeintel::status(&a.repo_path));
            if let (Some(obj), Value::Object(upstream)) = (
                out.as_object_mut(),
                crate::codeintel::status_upstream(&a.repo_path),
            ) {
                for (key, value) in upstream {
                    obj.entry(key).or_insert(value);
                }
            }
            (a.repo_path, out)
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
            let out = json!(crate::codeintel::search_with(
                &a.repo_path,
                &a.query,
                a.budget,
                &options
            ));
            (a.repo_path, out)
        }
        "devmap_dependencies" => {
            let a: DependenciesArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::dependencies_at_rung(
                &a.repo_path,
                &a.target,
                a.budget,
                a.min_rung.as_deref(),
                bounds(None, a.min_confidence),
                None
            ));
            (a.repo_path, out)
        }
        "devmap_impact" => {
            let a: ImpactArgs = parse(name, arguments)?;
            if a.layers == Some(true) {
                if a.min_rung.is_some() {
                    return Err(
                        "devmap_impact: `layers: true` and `min_rung` cannot be combined: \
                         distance bands are walked without a rung floor"
                            .into(),
                    );
                }
                let out = json!(crate::codeintel::impact_layered_with_bounds(
                    &a.repo_path,
                    &a.target,
                    a.budget,
                    bounds(a.depth, None),
                    None
                ));
                (a.repo_path, out)
            } else {
                let out = json!(crate::codeintel::impact_at_rung(
                    &a.repo_path,
                    &a.target,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, None),
                    None
                ));
                (a.repo_path, out)
            }
        }
        "devmap_trace" => {
            let a: TraceArgs = parse(name, arguments)?;
            let out = match a.to {
                Some(to) => json!(crate::codeintel::trace_between_at_rung(
                    &a.repo_path,
                    &a.from,
                    &to,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, None),
                    None
                )),
                None => json!(crate::codeintel::trace_at_rung(
                    &a.repo_path,
                    &a.from,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, None),
                    None
                )),
            };
            (a.repo_path, out)
        }
        "devmap_neighbors" => {
            let a: NeighborsArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::neighbors_envelope(
                crate::codeintel::neighbors(
                    &a.repo_path,
                    &a.targets,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, a.min_confidence)
                )
            ));
            (a.repo_path, out)
        }
        "devmap_dead_symbols" => {
            let a: DevmapBudgetArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::dead_symbols(&a.repo_path, a.budget));
            (a.repo_path, out)
        }
        "devmap_clones" => {
            let a: ClonesArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::clones_with(
                &a.repo_path,
                a.budget,
                a.kind.as_deref(),
                a.min_nodes,
                a.path.as_deref(),
            ));
            (a.repo_path, out)
        }
        "devmap_preview" => {
            let a: PreviewArgs = parse(name, arguments)?;
            let out = proxy_devmap_preview(
                &a.repo_path,
                &a.file,
                &a.content,
                a.budget,
                a.min_confidence,
            );
            (a.repo_path, out)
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
            let out = json!(crate::codeintel::explore_with(
                &a.repo_path,
                &a.query,
                a.budget,
                a.limit,
                bounds(a.depth, a.min_confidence),
                &options
            ));
            (a.repo_path, out)
        }
        "devmap_affected_tests" => {
            let a: AffectedTestsArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::affected_tests(
                &a.repo_path,
                &a.targets,
                a.budget,
                bounds(a.depth, a.min_confidence)
            ));
            (a.repo_path, out)
        }
        "devmap_ask_evidence" => {
            let a: AskEvidenceArgs = parse(name, arguments)?;
            let paths = a.paths.unwrap_or_default();
            let languages = a.languages.unwrap_or_default();
            let out = json!(crate::codeintel::ask_evidence_with(
                &a.repo_path,
                &a.query,
                a.budget,
                a.min_confidence,
                &paths,
                &languages,
                true,
            ));
            (a.repo_path, out)
        }
        "devmap_blast" => {
            let a: BlastArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::blast::blast_report(
                &a.repo_path,
                a.since.as_deref(),
                a.at.as_deref(),
                a.depth,
            ));
            (a.repo_path, out)
        }
        "devmap_suspects" => {
            let a: SuspectsArgs = parse(name, arguments)?;
            let out = json!(crate::codeintel::suspects(
                &a.repo_path,
                &a.symptom,
                &a.since,
                a.depth,
            ));
            (a.repo_path, out)
        }
        "devmap_doc_drift" => {
            let a: DocDriftArgs = parse(name, arguments)?;
            let paths = a.paths.unwrap_or_default();
            let exclude = a.exclude.unwrap_or_default();
            let out = json!(crate::codeintel::doc_drift(
                &a.repo_path,
                &paths,
                &exclude,
                a.budget,
                a.default_excludes.unwrap_or(true),
            ));
            (a.repo_path, out)
        }
        _ => {
            if let Some((_, cli_cmd)) = UNSERVED_UPSTREAM_TOOLS
                .iter()
                .find(|(tool_name, _)| *tool_name == name)
            {
                return Err(format!(
                    "Tool '{name}' is not served by waylode-mcp (embedded DevMap subset). \
                     Run `{cli_cmd}` via the `devmap` CLI, or pair standalone `devmap mcp` with `WAYLODE_MCP_NO_DEVMAP=1`."
                )
                .into());
            }
            return Err(format!("Unknown tool: {name}").into());
        }
    };
    Ok(attach_repository_attribution(payload, &repo_path))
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
    if let Some(c) = min_confidence_str.as_deref() {
        args.push("--min-confidence");
        args.push(c);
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

    // Checks only that `tool_definitions()` advertises exactly this module's
    // `TOOL_NAMES`, in order, and that there are 15. It cannot see upstream's
    // list; that comparison is in `scripts/check-schema-parity.mjs`.
    #[test]
    fn advertised_names_match_upstream_tool_names() {
        let definitions = tool_definitions();
        let advertised: Vec<&str> = definitions
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(advertised, TOOL_NAMES);
        assert_eq!(TOOL_NAMES.len(), 15);
    }

    #[test]
    fn impact_layers_returns_distance_bands_and_refuses_min_rung_pairing() {
        let (_dir, root) = two_hop_repo();
        let layered = ask(
            "devmap_impact",
            json!({ "repo_path": root, "target": "probe_island", "layers": true, "depth": 2 }),
        );
        assert_eq!(layered["available"], true, "{layered}");
        let layers = layered["blast_radius"]["layers"]["items"]
            .as_array()
            .expect("blast_radius.layers.items");
        assert!(!layers.is_empty(), "expected non-empty layers: {layered}");
        assert_eq!(layers[0]["depth"], 1, "band 1 is direct callers: {layered}");

        let err = handle(
            "devmap_impact",
            &json!({
                "repo_path": root,
                "target": "probe_island",
                "layers": true,
                "min_rung": "high"
            }),
        )
        .expect_err("layers: true combined with min_rung must be refused");
        assert!(
            !err.message().starts_with("Unknown tool:"),
            "refusal must be an in-band tool error, not a protocol error: {}",
            err.message()
        );
        assert!(
            err.message().contains("layers") && err.message().contains("min_rung"),
            "{}",
            err.message()
        );
    }

    #[test]
    fn blast_suspects_and_doc_drift_dispatch_with_repo_scoped_validation() {
        let (_dir, root) = two_hop_repo();

        let blast = ask(
            "devmap_blast",
            json!({ "repo_path": root, "at": "src/callee.rs" }),
        );
        assert!(blast.get("complete").is_some(), "{blast}");
        assert!(blast.get("unattributed").is_some(), "{blast}");

        let suspects = ask(
            "devmap_suspects",
            json!({ "repo_path": root, "symptom": "probe_caller", "since": "HEAD~1" }),
        );
        assert!(suspects.get("response").is_some(), "{suspects}");
        assert!(suspects.get("scope").is_some(), "{suspects}");

        let drift = ask("devmap_doc_drift", json!({ "repo_path": root }));
        assert_eq!(drift["available"], true, "{drift}");
        assert!(drift["findings"].is_array(), "{drift}");
    }

    #[test]
    fn unserved_upstream_tools_return_in_band_fallback_and_unknown_stays_unknown() {
        for (name, cli_cmd) in UNSERVED_UPSTREAM_TOOLS {
            assert!(
                !TOOL_NAMES.contains(name),
                "{name} cannot be both served and unserved"
            );
            let err = handle(name, &json!({})).expect_err("unserved tool must error");
            let msg = err.message();
            assert!(
                !msg.starts_with("Unknown tool:"),
                "{name} must not become a -32602 protocol error: {msg}"
            );
            assert!(
                msg.contains(cli_cmd),
                "{name} fallback must name `{cli_cmd}`: {msg}"
            );
            assert!(
                msg.contains("WAYLODE_MCP_NO_DEVMAP=1"),
                "{name} fallback must mention WAYLODE_MCP_NO_DEVMAP=1: {msg}"
            );
        }

        let bogus =
            handle("devmap_definitely_not_real", &json!({})).expect_err("bogus tool must error");
        assert!(
            bogus.message().starts_with("Unknown tool:"),
            "arbitrary unknown tool must remain Unknown tool: {}",
            bogus.message()
        );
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
    fn neighbors_honours_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": root, "targets": ["probe_caller"], "depth": 2, "min_confidence": 0.5 }),
        )
        .expect("neighbors answers");
        assert_eq!(
            callee_symbols(&out["items"][0]),
            ["probe_callee"],
            "the 0.3 edge is below min_confidence: {out}"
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
    fn impact_honours_depth_layers_and_min_rung() {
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
        // min_rung filters out the 0.3 speculative edge at deterministic rung
        assert!(
            !edge_symbols(&at(json!({ "depth": 2, "min_rung": "deterministic" })))
                .contains(&callee_hop),
            "the 0.3 edge is below deterministic rung"
        );
        // layers=true emits blast_radius alongside edges
        let layered = at(json!({ "depth": 2, "layers": true }));
        assert_eq!(layered["available"], true, "{layered}");
        assert!(layered["blast_radius"].is_object(), "{layered}");
        assert!(
            layered["blast_radius"]["layers"]["items"].is_array(),
            "{layered}"
        );
        // layers=true combined with min_rung is refused as a tool error
        let conflict = handle(
            "devmap_impact",
            &json!({ "repo_path": root, "target": "probe_island", "layers": true, "min_rung": "high" }),
        )
        .expect_err("layers: true combined with min_rung must be refused");
        assert!(
            conflict.message().contains("layers") && conflict.message().contains("min_rung"),
            "{}",
            conflict.message()
        );
        // min_confidence is no longer accepted on devmap_impact
        let err = handle(
            "devmap_impact",
            &json!({ "repo_path": root, "target": "probe_island", "min_confidence": 0.5 }),
        )
        .unwrap_err();
        assert!(
            err.message().contains("min_confidence") && err.message().contains("unknown argument"),
            "{}",
            err.message()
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
    fn trace_honours_depth_optional_to_and_min_rung() {
        let (_dir, root) = two_hop_repo();
        let trace = |extra: Value| {
            let mut args = json!({ "repo_path": root, "from": "probe_caller" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            edge_symbols(&ask("devmap_trace", args))
        };
        assert_eq!(
            trace(json!({ "to": "probe_island", "depth": 1 })).len(),
            0,
            "no path within one hop"
        );
        assert_eq!(
            trace(json!({ "to": "probe_island", "depth": 2 })).len(),
            2,
            "a two-edge path within two hops"
        );
        // Optional `to`: omitting `to` traces forward call paths from `from`
        let forward = trace(json!({ "depth": 2 }));
        assert!(
            forward.contains(&("probe_caller".to_string(), "probe_callee".to_string())),
            "forward trace includes first hop: {forward:?}"
        );
        assert!(
            forward.contains(&("probe_callee".to_string(), "probe_island".to_string())),
            "forward trace includes second hop: {forward:?}"
        );
        let deterministic = trace(json!({ "depth": 2, "min_rung": "deterministic" }));
        assert!(
            !deterministic.contains(&("probe_callee".to_string(), "probe_island".to_string())),
            "0.3 edge is filtered out at deterministic rung: {deterministic:?}"
        );
        // min_confidence is no longer accepted on devmap_trace
        let err = handle(
            "devmap_trace",
            &json!({ "repo_path": root, "from": "probe_caller", "min_confidence": 0.5 }),
        )
        .unwrap_err();
        assert!(
            err.message().contains("min_confidence") && err.message().contains("unknown argument"),
            "{}",
            err.message()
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
            |_, _, args, _| {
                assert!(!args.contains(&"--min-confidence"));
                Ok((false, 1, Vec::new(), b"no devmap index".to_vec()))
            },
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
    fn ask_evidence_schema_matches_upstream_required_fields() {
        let schema = AskEvidenceArgs::object_schema();
        assert_eq!(schema["required"], json!(["repo_path", "query"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert!(schema["properties"]["paths"].is_object());
        assert!(schema["properties"]["languages"].is_object());
        assert_eq!(
            schema["properties"]["min_confidence"]["default"],
            json!(f64::from(devmap_query::ASK_DEFAULT_MIN_CONFIDENCE))
        );
        assert_eq!(
            schema["properties"]["budget"]["maximum"],
            json!(devmap_query::MAX_TOKEN_BUDGET)
        );
    }

    #[test]
    fn all_devmap_tools_advertise_100k_budget_cap_and_upstream_defaults() {
        let defs = tool_definitions();
        for def in &defs {
            let name = def["name"].as_str().unwrap();
            let props = def["inputSchema"]["properties"].as_object().unwrap();
            if let Some(budget) = props.get("budget") {
                assert_eq!(
                    budget["maximum"],
                    json!(devmap_query::MAX_TOKEN_BUDGET),
                    "{name} budget maximum must be 100_000"
                );
                assert_eq!(budget["minimum"], json!(1), "{name} budget minimum");
            }
            assert!(
                super::super::validate::unsupported_keywords(&def["inputSchema"]).is_empty(),
                "{name} inputSchema carries unsupported keywords"
            );
        }

        let by_name = |name: &str| {
            defs.iter()
                .find(|d| d["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"))
        };

        // devmap_trace: `to` optional, no `min_confidence`
        let trace = &by_name("devmap_trace")["inputSchema"];
        assert_eq!(trace["required"], json!(["repo_path", "from"]));
        assert!(trace["properties"]["to"].is_object());
        assert!(trace["properties"].get("min_confidence").is_none());

        // devmap_impact: `layers` default false, no `min_confidence`
        let impact = &by_name("devmap_impact")["inputSchema"];
        assert_eq!(impact["properties"]["layers"]["default"], json!(false));
        assert!(impact["properties"].get("min_confidence").is_none());

        // devmap_search: `semantic` default false
        let search = &by_name("devmap_search")["inputSchema"];
        assert_eq!(search["properties"]["semantic"]["default"], json!(false));

        // devmap_clones: `kind`, `min_nodes`, `path`
        let clones = &by_name("devmap_clones")["inputSchema"];
        assert_eq!(
            clones["properties"]["kind"]["enum"],
            json!(["exact", "structural"])
        );
        assert_eq!(clones["properties"]["min_nodes"]["minimum"], json!(1));
        assert!(clones["properties"]["path"].is_object());

        // devmap_neighbors: `min_rung`
        let neighbors = &by_name("devmap_neighbors")["inputSchema"];
        assert_eq!(
            neighbors["properties"]["min_rung"]["enum"],
            json!(["deterministic", "high", "speculative"])
        );

        // devmap_preview: `min_confidence` default PREVIEW_CALLER_MIN_CONFIDENCE
        let preview = &by_name("devmap_preview")["inputSchema"];
        assert_eq!(
            preview["properties"]["min_confidence"]["default"],
            json!(f64::from(devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE))
        );

        // devmap_ask_evidence: `min_confidence` default ASK_DEFAULT_MIN_CONFIDENCE (1.0)
        let ask_ev = &by_name("devmap_ask_evidence")["inputSchema"];
        assert_eq!(
            ask_ev["properties"]["min_confidence"]["default"],
            json!(f64::from(devmap_query::ASK_DEFAULT_MIN_CONFIDENCE))
        );
    }

    #[test]
    fn diverging_tools_reject_unknown_args_and_over_100k_budget() {
        let defs = tool_definitions();
        let schema_of =
            |name: &str| defs.iter().find(|d| d["name"] == name).unwrap()["inputSchema"].clone();
        for (name, valid_base) in [
            ("devmap_trace", json!({ "repo_path": "/r", "from": "a" })),
            ("devmap_impact", json!({ "repo_path": "/r", "target": "a" })),
            (
                "devmap_search",
                json!({ "repo_path": "/r", "query": "a", "semantic": true }),
            ),
            (
                "devmap_clones",
                json!({ "repo_path": "/r", "kind": "exact", "min_nodes": 5, "path": "src/" }),
            ),
            (
                "devmap_neighbors",
                json!({ "repo_path": "/r", "targets": ["a"], "min_rung": "high" }),
            ),
            (
                "devmap_preview",
                json!({ "repo_path": "/r", "file": "a.rs", "content": "", "min_confidence": 0.5 }),
            ),
            (
                "devmap_ask_evidence",
                json!({ "repo_path": "/r", "query": "how" }),
            ),
        ] {
            let schema = schema_of(name);
            assert!(
                super::super::validate::validate(&valid_base, &schema).is_empty(),
                "{name} valid args failed validation"
            );

            let mut over_budget = valid_base.clone();
            over_budget["budget"] = json!(100_001);
            assert!(
                !super::super::validate::validate(&over_budget, &schema).is_empty(),
                "{name} must reject budget > 100_000"
            );

            let mut at_budget = valid_base.clone();
            at_budget["budget"] = json!(100_000);
            assert!(
                super::super::validate::validate(&at_budget, &schema).is_empty(),
                "{name} must accept budget == 100_000"
            );

            let mut extra = valid_base.clone();
            extra["unexpected_field"] = json!(1);
            assert!(
                !super::super::validate::validate(&extra, &schema).is_empty(),
                "{name} must reject unknown property"
            );
        }
    }

    #[test]
    fn search_semantic_neighbors_min_rung_and_clones_filters_execute() {
        let (_dir, root) = two_hop_repo();

        let semantic = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller", "semantic": true }),
        );
        assert_eq!(semantic["available"], true, "{semantic}");
        assert!(
            semantic["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i["symbol_name"] == "probe_caller")),
            "{semantic}"
        );

        let neighbors_high = ask(
            "devmap_neighbors",
            json!({ "repo_path": root, "targets": ["probe_caller"], "depth": 2, "min_rung": "high" }),
        );
        assert_eq!(neighbors_high["available"], true, "{neighbors_high}");
        assert_eq!(
            callee_symbols(&neighbors_high["items"][0]),
            ["probe_callee"],
            "high min_rung keeps the 0.9 edge and excludes the 0.3 edge: {neighbors_high}"
        );

        let neighbors_det = ask(
            "devmap_neighbors",
            json!({ "repo_path": root, "targets": ["probe_caller"], "depth": 2, "min_rung": "deterministic" }),
        );
        assert_eq!(neighbors_det["available"], true, "{neighbors_det}");
        assert!(
            callee_symbols(&neighbors_det["items"][0]).is_empty(),
            "deterministic min_rung excludes both 0.9 and 0.3 edges: {neighbors_det}"
        );

        let clones = ask(
            "devmap_clones",
            json!({ "repo_path": root, "kind": "exact", "min_nodes": 5, "path": "src/caller.rs" }),
        );
        assert_eq!(clones["available"], true, "{clones}");
    }

    #[test]
    fn devmap_status_emits_all_15_upstream_fields() {
        const UPSTREAM_STATUS_KEYS: &[&str] = &[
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
            "resolution_rate",
        ];

        let (_dir, root) = two_hop_repo();
        let status = ask("devmap_status", json!({ "repo_path": root }));
        assert_eq!(status["available"], true, "{status}");
        for key in UPSTREAM_STATUS_KEYS {
            assert!(
                status.as_object().unwrap().contains_key(*key),
                "devmap_status missing upstream key {key}: {status}"
            );
        }
        assert!(status["node_count"].as_u64().unwrap() > 0, "{status}");
        assert!(status["edge_count"].as_u64().unwrap() > 0, "{status}");
        assert!(status["coverage_gaps"].is_object(), "{status}");

        // Validate against status_output_schema
        let schema = status_output_schema();
        let violations = super::super::validate::validate(&status, &schema);
        assert!(
            violations.is_empty(),
            "status payload violated schema: {violations:?}"
        );

        // Unavailable repo also emits all 15 upstream keys and satisfies outputSchema
        let missing = ask("devmap_status", json!({ "repo_path": "/no/such/repo" }));
        assert_eq!(missing["available"], false, "{missing}");
        for key in UPSTREAM_STATUS_KEYS {
            assert!(
                missing.as_object().unwrap().contains_key(*key),
                "unavailable devmap_status missing upstream key {key}: {missing}"
            );
        }
        let missing_violations = super::super::validate::validate(&missing, &schema);
        assert!(
            missing_violations.is_empty(),
            "unavailable status payload violated schema: {missing_violations:?}"
        );

        // Internal desktop UI `codeintel::status` remains untouched
        let ui_status = json!(crate::codeintel::status(&root));
        assert!(ui_status.get("total_symbols").is_some(), "{ui_status}");
        assert!(ui_status.get("total_edges").is_some(), "{ui_status}");
        assert!(ui_status.get("freshness_reason").is_some(), "{ui_status}");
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

    #[test]
    fn devmap_dependencies_reports_target_must_not_be_blank() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        for blank in ["", "   "] {
            let out = ask(
                "devmap_dependencies",
                json!({ "repo_path": root, "target": blank }),
            );
            assert_eq!(out["available"], false, "{out}");
            assert_eq!(
                out["reason"],
                json!("target must not be blank"),
                "blank target {blank:?} must report target label: {out}"
            );
        }
    }

    fn matches_schema_type(value: &Value, expected: &str) -> bool {
        match expected {
            "null" => value.is_null(),
            "boolean" => value.is_boolean(),
            "string" => value.is_string(),
            "array" => value.is_array(),
            "object" => value.is_object(),
            "number" => value.is_number(),
            "integer" => {
                value.is_i64()
                    || value.is_u64()
                    || value
                        .as_f64()
                        .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
            }
            _ => false,
        }
    }

    fn validate_against_schema(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
        let Some(schema_obj) = schema.as_object() else {
            return Ok(());
        };
        if let Some(ty) = schema_obj.get("type") {
            let ok = match ty {
                Value::String(s) => matches_schema_type(value, s),
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|s| matches_schema_type(value, s)),
                _ => true,
            };
            if !ok {
                return Err(format!(
                    "{path}: value {value} does not match declared type {ty}"
                ));
            }
        }
        if let Some(obj) = value.as_object() {
            if let Some(required) = schema_obj.get("required").and_then(Value::as_array) {
                for req in required.iter().filter_map(Value::as_str) {
                    if !obj.contains_key(req) {
                        return Err(format!("{path}: missing required key '{req}' in {value}"));
                    }
                }
            }
            let props = schema_obj.get("properties").and_then(Value::as_object);
            let forbid_extra = schema_obj
                .get("additionalProperties")
                .and_then(Value::as_bool)
                == Some(false);
            for (k, v) in obj {
                if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                    validate_against_schema(v, prop_schema, &format!("{path}.{k}"))?;
                } else if forbid_extra {
                    return Err(format!(
                        "{path}: unexpected additional property '{k}' in {value}"
                    ));
                }
            }
        }
        if let Some(arr) = value.as_array() {
            if let Some(item_schema) = schema_obj.get("items") {
                for (idx, item) in arr.iter().enumerate() {
                    validate_against_schema(item, item_schema, &format!("{path}[{idx}]"))?;
                }
            }
        }
        Ok(())
    }

    fn output_schema_for(tool_name: &str) -> Value {
        tool_definitions()
            .into_iter()
            .find(|t| t["name"] == tool_name)
            .unwrap_or_else(|| panic!("tool definition missing for {tool_name}"))["outputSchema"]
            .clone()
    }

    #[test]
    fn every_devmap_tool_response_matches_its_output_schema_and_carries_repository_attribution() {
        let (_dir, root) = two_hop_repo();
        let calls: Vec<(&str, Value)> = vec![
            ("devmap_status", json!({ "repo_path": root })),
            (
                "devmap_search",
                json!({ "repo_path": root, "query": "probe" }),
            ),
            (
                "devmap_dependencies",
                json!({ "repo_path": root, "target": "src/caller.rs" }),
            ),
            (
                "devmap_impact",
                json!({ "repo_path": root, "target": "probe_island" }),
            ),
            (
                "devmap_trace",
                json!({ "repo_path": root, "from": "probe_caller", "to": "probe_island" }),
            ),
            (
                "devmap_neighbors",
                json!({ "repo_path": root, "targets": ["probe_caller"] }),
            ),
            ("devmap_dead_symbols", json!({ "repo_path": root })),
            ("devmap_clones", json!({ "repo_path": root })),
            (
                "devmap_preview",
                json!({ "repo_path": root, "file": "src/caller.rs", "content": "fn probe_caller() {}\n" }),
            ),
            (
                "devmap_explore",
                json!({ "repo_path": root, "query": "probe_caller" }),
            ),
            (
                "devmap_affected_tests",
                json!({ "repo_path": root, "targets": ["probe_island"] }),
            ),
            (
                "devmap_ask_evidence",
                json!({ "repo_path": root, "query": "probe_caller" }),
            ),
            (
                "devmap_blast",
                json!({ "repo_path": root, "at": "src/callee.rs" }),
            ),
            (
                "devmap_suspects",
                json!({ "repo_path": root, "symptom": "probe_caller", "since": "HEAD~1" }),
            ),
            ("devmap_doc_drift", json!({ "repo_path": root })),
        ];

        assert_eq!(
            calls.len(),
            TOOL_NAMES.len(),
            "every advertised devmap_* tool must be validated against its outputSchema"
        );

        for (name, args) in calls {
            let schema = output_schema_for(name);
            let out = ask(name, args);
            validate_against_schema(&out, &schema, name).unwrap_or_else(|err| {
                panic!("{name} response violated its outputSchema: {err}\nresponse: {out}")
            });
            assert!(
                out["repository"]["root"]
                    .as_str()
                    .is_some_and(|r| !r.is_empty()),
                "{name} must emit repository.root: {out}"
            );
            assert!(
                out["repository"]["resolved_from"].is_string(),
                "{name} must emit repository.resolved_from: {out}"
            );
            // Budgeted envelopes must preserve shown + hidden == total.
            if let (Some(total), Some(shown), Some(hidden)) = (
                out.get("total").and_then(Value::as_u64),
                out.get("shown").and_then(Value::as_u64),
                out.get("hidden").and_then(Value::as_u64),
            ) {
                assert_eq!(
                    shown + hidden,
                    total,
                    "{name} violated shown + hidden == total: {out}"
                );
            }
        }
    }

    #[test]
    fn status_and_proxied_preview_validate_against_expanded_output_schemas() {
        let (_dir, root) = two_hop_repo();
        let status = ask("devmap_status", json!({ "repo_path": root }));
        validate_against_schema(
            &status,
            &output_schema_for("devmap_status"),
            "devmap_status",
        )
        .expect("devmap_status matches outputSchema");
        for key in [
            "query_ready",
            "rebuild_required",
            "schema_outdated",
            "degraded_reason",
            "source_freshness",
            "repository",
        ] {
            assert!(
                status.get(key).is_some(),
                "devmap_status lacks {key}: {status}"
            );
        }
        assert!(
            status["source_freshness"].is_object(),
            "devmap_status.source_freshness must be a 4-field object: {status}"
        );
        for key in ["fresh", "generation_id", "reason", "verified_age_ms"] {
            assert!(
                status["source_freshness"].get(key).is_some(),
                "devmap_status.source_freshness lacks {key}: {status}"
            );
        }

        // Proxied preview response carrying delta fields also validates against preview_output_schema.
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_string_lossy().into_owned();
        let proxied = attach_repository_attribution(
            proxy_devmap_preview_with(
                "/fake/bin/devmap",
                &repo,
                "src/lib.rs",
                "pub fn f() {}",
                Some(500),
                None,
                |_, _, _, _| {
                    Ok((
                        true,
                        0,
                        br#"{"delta_available":true,"file_path":"src/lib.rs","added_symbols":["f"],"removed_symbols":[],"changed_signatures":[],"broken_callers":{"items":[]},"newly_dead":{"items":[]},"overlay_note":null}"#.to_vec(),
                        Vec::new(),
                    ))
                },
            ),
            &repo,
        );
        validate_against_schema(
            &proxied,
            &output_schema_for("devmap_preview"),
            "devmap_preview",
        )
        .expect("proxied devmap_preview matches outputSchema");
    }

    #[test]
    fn codeintel_envelope_and_dead_symbols_schema_expose_engine_diagnostics() {
        let dead_schema = output_schema_for("devmap_dead_symbols");
        for key in [
            "hidden",
            "note",
            "dead_clusters",
            "dead_clusters_truncated",
            "dead_clusters_incomplete",
            "excluded",
            "unresolved_namesakes",
            "overlay_note",
            "repository",
        ] {
            assert!(
                dead_schema["properties"][key].is_object(),
                "devmap_dead_symbols outputSchema missing '{key}': {dead_schema}"
            );
        }
        let item_props = &dead_schema["properties"]["items"]["items"]["properties"];
        assert!(
            item_props["evidence"].is_object(),
            "devmap_dead_symbols item schema missing 'evidence': {item_props}"
        );
    }

    #[test]
    fn devmap_status_exposes_coverage_gaps_quarantined_count_and_resolution_rate() {
        let repo = crate::codeintel::tests::repo_with_one_generation();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(
            repo.path().to_str().expect("utf8 path"),
        ))
        .expect("open fixture db");
        conn.execute(
            "UPDATE generations SET analysis_json = ?1 WHERE id = 1",
            [json!({
                "resolution_rate": {
                    "resolved_sites": 5,
                    "unresolved_sites": 1,
                    "explained_sites": 1,
                    "gross_permille": 833,
                    "net_permille": 1000,
                    "by_language": {}
                }
            })
            .to_string()],
        )
        .expect("seed resolution_rate");
        conn.close().expect("close fixture db");

        let root = repo.path().to_string_lossy().into_owned();
        let out = ask("devmap_status", json!({ "repo_path": root }));
        assert_eq!(out["available"], true, "{out}");
        assert_eq!(out["quarantined_count"], 0, "{out}");
        assert_eq!(out["resolution_rate"]["resolved_sites"], 5, "{out}");
        assert_eq!(out["resolution_rate"]["unresolved_sites"], 1, "{out}");
        let gaps = &out["coverage_gaps"];
        assert!(gaps.is_object(), "expected coverage_gaps object: {out}");
        for key in [
            "discovery_refused",
            "parse_failed",
            "pattern_recovered",
            "call_blind",
            "import_blind",
            "not_parsed",
            "partial_parse",
            "resolution_budget",
            "over_limit",
            "excluded_by_policy",
        ] {
            assert!(
                gaps[key].is_object(),
                "expected coverage_gaps.{key} in devmap_status: {gaps}"
            );
            assert!(gaps[key]["total"].is_u64(), "{gaps}");
            assert!(gaps[key]["shown"].is_u64(), "{gaps}");
            assert!(gaps[key]["truncated"].is_boolean(), "{gaps}");
            assert!(gaps[key]["paths"].is_array(), "{gaps}");
        }
    }
}
