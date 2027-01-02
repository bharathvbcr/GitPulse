// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! DevMap tool-name parity for `waylode-mcp` (legacy alias `gitpulse-mcp`).
//!
//! Upstream `devmap_serve::mcp::TOOL_NAMES` is the published surface of the
//! standalone `devmap mcp` server. Waylode does not vendor that crate (it
//! pulls `hyper` / HTTP transport crates Waylode does not otherwise need);
//! instead this module serves a subset of it (13 of upstream's tools) with
//! in-process dispatch through [`crate::codeintel`]. That every name served
//! here is one upstream publishes is checked by `scripts/check-schema-parity.mjs`
//! against `TOOL_NAMES` at the DevCouncil commit vendored in VENDOR.json.
//!
//! Every call still requires Waylode's `repo_path` — this process mediates
//! many repositories. The standalone `devmap mcp` server accepts the same
//! argument and refuses first-wins when more than one store is in scope.

use crate::ipc_error::CommandError;
use devmap_query::contract::{with_repository_output, RepositoryAttribution};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::codeintel::{NameQueryOptions, WalkBounds, MCP_DEFAULT_WALK_DEPTH};

use super::validate::{tool_args, Spec, ToolArgs, Unit};
use super::{parse, path_spec, repo_spec, tool, MAX_ARG_CHARS};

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
];

/// Canonical token budget ceiling for `devmap_*` tools (`devmap.mcp.schema.json`).
pub const DEVMAP_BUDGET_MAX: u32 = 100_000;

/// Canonical maximum targets accepted by `devmap_affected_tests`
/// (`DevCouncil` commit `167f3bfd9` / `devmap.mcp.schema.json`).
/// `devmap_neighbors` remains capped at [`crate::codeintel::MAX_NEIGHBOR_TARGETS`] (16).
pub const MAX_AFFECTED_TEST_TARGETS: usize = 512;

const ACCESS_MODE_LABELS: &[&str] = &["read", "write", "read_write", "unrecorded"];
const CLONE_KIND_LABELS: &[&str] = &["exact", "structural", "near"];
const CLONE_GRANULARITY_LABELS: &[&str] = &["symbols", "blocks", "all"];

fn devmap_budget_spec() -> Spec {
    Spec::int(
        "Maximum tokens of results (1 to 100000)",
        1,
        u64::from(DEVMAP_BUDGET_MAX),
    )
}

fn depth_spec() -> Spec {
    Spec::int(
        "Maximum traversal depth (default 3). A walk stopped by this cap sets walk_incomplete.",
        1,
        64,
    )
}

fn confidence_spec() -> Spec {
    Spec::Num {
        desc: "Minimum edge confidence in [0,1] (default 0.0)",
        min: 0.0,
        max: 1.0,
    }
}

fn min_rung_spec() -> Spec {
    Spec::one_of(
        "Optional minimum resolution rung (`deterministic`, `high`, or `speculative`)",
        devmap_query::RUNG_LABELS,
    )
}

fn access_modes_spec() -> Spec {
    Spec::enum_array(
        "Optional access-mode filter (`read`, `write`, `read_write`, `unrecorded`)",
        1,
        ACCESS_MODE_LABELS.len(),
        ACCESS_MODE_LABELS,
        None,
        32,
    )
}

fn arg_chars_spec(desc: &'static str) -> Spec {
    Spec::chars(desc, 0, MAX_ARG_CHARS as usize)
}

fn neighbor_targets_spec() -> Spec {
    Spec::StrArray {
        desc: "Symbols or file paths (max 16)",
        min_items: 1,
        max_items: crate::codeintel::MAX_NEIGHBOR_TARGETS,
        item_min: 0,
        item_max: MAX_ARG_CHARS as usize,
        unit: Unit::Chars,
    }
}

fn affected_targets_spec() -> Spec {
    Spec::StrArray {
        desc: "Symbols, file paths, or `file::symbol` IDs the change touches (max 512)",
        min_items: 1,
        max_items: MAX_AFFECTED_TEST_TARGETS,
        item_min: 0,
        item_max: MAX_ARG_CHARS as usize,
        unit: Unit::Chars,
    }
}

tool_args! {
    /// Deterministic pagination cursor for layered blast-band queries.
    pub(super) struct CursorArgs {
        depth: usize = Spec::int("1-based depth band to resume from", 1, u64::from(u32::MAX)),
        after_symbol: Option<String> = arg_chars_spec("Exclusive lower bound: resume strictly after this symbol within `depth`"),
        page_limit: Option<usize> = Spec::int("Maximum symbols to include per band on this page", 1, u64::from(u32::MAX)),
        generation_id: Option<u32> = Spec::int("Store generation ID that produced this cursor", 0, u64::from(u32::MAX)),
    }
}

impl CursorArgs {
    fn to_blast_cursor(&self) -> devmap_query::BlastBandCursor {
        devmap_query::BlastBandCursor {
            depth: self.depth,
            after_symbol: self.after_symbol.clone(),
            page_limit: self.page_limit,
            generation_id: self.generation_id,
        }
    }
}

fn cursor_spec() -> Spec {
    Spec::Obj {
        desc: "Optional deterministic pagination cursor from a prior paginated response",
        schema: CursorArgs::object_schema,
    }
}

// Argument structs for all 13 `devmap_*` tools, aligned with canonical
// `devmap.mcp.schema.json` (plus Waylode's required `repo_path`).

tool_args! {
    pub(super) struct StatusArgs {
        repo_path: String = repo_spec(),
        no_freshness_walk: Option<bool> = Spec::flag("Skip the whole-tree filesystem freshness walk"),
        summary: Option<bool> = Spec::flag("Return a compact summary status without verbose coverage-gap details"),
    }
}

tool_args! {
    pub(super) struct DependenciesArgs {
        repo_path: String = repo_spec(),
        target: String = arg_chars_spec("File or symbol whose dependencies to read"),
        budget: Option<u32> = devmap_budget_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
        access_modes: Option<Vec<String>> = access_modes_spec(),
    }
}

tool_args! {
    pub(super) struct ImpactArgs {
        repo_path: String = repo_spec(),
        target: String = arg_chars_spec("Symbol or file path"),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
        access_modes: Option<Vec<String>> = access_modes_spec(),
        layers: Option<bool> = Spec::flag("Return depth-layered blast bands instead of flat edges"),
        cursor: Option<Box<CursorArgs>> = cursor_spec(),
    }
}

tool_args! {
    pub(super) struct TraceArgs {
        repo_path: String = repo_spec(),
        from: String = arg_chars_spec("Origin symbol or file"),
        to: Option<String> = arg_chars_spec("Optional destination symbol or file; omit for outgoing trace from `from`"),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
    }
}

tool_args! {
    pub(super) struct NeighborsArgs {
        repo_path: String = repo_spec(),
        targets: Vec<String> = neighbor_targets_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
        access_modes: Option<Vec<String>> = access_modes_spec(),
    }
}

tool_args! {
    pub(super) struct DeadSymbolsArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        delta: Option<bool> = Spec::flag("Only report dead symbols introduced since `since`"),
        kind: Option<String> = path_spec("One symbol kind; same as a single entry of kinds"),
        kinds: Option<Vec<String>> = kinds_spec(),
        language: Option<String> = path_spec("One language; same as a single entry of languages"),
        languages: Option<Vec<String>> = languages_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        path: Option<String> = path_spec("One path prefix; same as a single entry of paths"),
        paths: Option<Vec<String>> = paths_spec(),
        since: Option<String> = path_spec("Base revision for delta dead-symbol comparison"),
    }
}

tool_args! {
    pub(super) struct ClonesArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        clone_kind: Option<String> = Spec::one_of(
            "Only this kind: `exact` (the same code), `structural` (the same shape, other names) or `near` (small edits apart). Omit for all.",
            CLONE_KIND_LABELS,
        ),
        cross_file_only: Option<bool> = Spec::flag("Only report clone groups spanning multiple files"),
        delta: Option<bool> = Spec::flag("Only report clone groups introduced since `since`"),
        granularity: Option<String> = Spec::one_of(
            "Clone comparison granularity (`symbols`, `blocks`, or `all`)",
            CLONE_GRANULARITY_LABELS,
        ),
        include_tests: Option<bool> = Spec::flag("Include test files in clone detection"),
        min_confidence: Option<f32> = confidence_spec(),
        min_nodes: Option<u32> = Spec::int(
            "Leave out groups whose smallest member has fewer syntax nodes than this",
            1,
            u64::from(u32::MAX),
        ),
        min_similarity: Option<f32> = Spec::Num {
            desc: "Minimum similarity threshold in (0, 1] for `near` clones",
            min: 0.0,
            max: 1.0,
        },
        path: Option<String> = path_spec("Only groups holding a symbol from this repository-relative file or directory; one the index does not hold is refused"),
        paths: Option<Vec<String>> = paths_spec(),
        since: Option<String> = path_spec("Base revision for delta clone comparison"),
    }
}

tool_args! {
    pub(super) struct PreviewArgs {
        repo_path: String = repo_spec(),
        file: String = arg_chars_spec("Repository-relative path being edited"),
        content: String = Spec::chars("Proposed full replacement content", 0, 1_048_576),
        budget: Option<u32> = devmap_budget_spec(),
        min_confidence: Option<f32> = confidence_spec(),
    }
}

// The path, language and kind narrowing `search`, `explore`, `dead_symbols`,
// `clones`, and `ask_evidence` share. Both plural lists and single-value
// spellings are accepted and merged.
fn paths_spec() -> Spec {
    Spec::StrArray {
        desc: "Restrict to files under these repository-relative path prefixes (`src/`); a prefix that matches no indexed file is refused",
        min_items: 1,
        max_items: devmap_query::MAX_SCOPE_PATHS,
        item_min: 1,
        item_max: MAX_ARG_CHARS as usize,
        unit: Unit::Chars,
    }
}

fn languages_spec() -> Spec {
    Spec::StrArray {
        desc: "Restrict to files in these languages, as the index labels them (`rust`, `typescript`); a language no indexed file has is refused",
        min_items: 1,
        max_items: devmap_query::MAX_SCOPE_LANGUAGES,
        item_min: 1,
        item_max: 64,
        unit: Unit::Chars,
    }
}

fn kinds_spec() -> Spec {
    Spec::enum_array(
        "Restrict to these symbol kinds (`function`, `struct`), ignoring case; an unknown kind is refused and the known ones listed",
        1,
        devmap_query::MAX_SCOPE_KINDS,
        devmap_query::SYMBOL_KIND_LABELS,
        Some(1),
        64,
    )
}

fn kind_enum_spec() -> Spec {
    Spec::enum_bounded(
        "One symbol kind; same as a single entry of kinds",
        devmap_query::SYMBOL_KIND_LABELS,
        Some(1),
        64,
    )
}

tool_args! {
    pub(super) struct SearchArgs {
        repo_path: String = repo_spec(),
        query: String = arg_chars_spec("Symbol name or prefix"),
        budget: Option<u32> = devmap_budget_spec(),
        paths: Option<Vec<String>> = paths_spec(),
        path: Option<String> = path_spec("One path prefix; same as a single entry of paths"),
        languages: Option<Vec<String>> = languages_spec(),
        language: Option<String> = path_spec("One language; same as a single entry of languages"),
        kinds: Option<Vec<String>> = kinds_spec(),
        kind: Option<String> = kind_enum_spec(),
        semantic: Option<bool> = Spec::flag("Enable semantic search (unsupported in-process; returns a structured error when true)"),
    }
}

tool_args! {
    pub(super) struct ExploreArgs {
        repo_path: String = repo_spec(),
        query: String = arg_chars_spec("Symbol name or fragment"),
        budget: Option<u32> = devmap_budget_spec(),
        limit: Option<u32> = Spec::int("Maximum definitions to return (default 20)", 1, 100),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
        cursor: Option<Box<CursorArgs>> = cursor_spec(),
        paths: Option<Vec<String>> = paths_spec(),
        path: Option<String> = path_spec("One path prefix; same as a single entry of paths"),
        languages: Option<Vec<String>> = languages_spec(),
        language: Option<String> = path_spec("One language; same as a single entry of languages"),
        kinds: Option<Vec<String>> = kinds_spec(),
        kind: Option<String> = kind_enum_spec(),
    }
}

/// The options both name queries run with on this surface: the caller's
/// filters, a verified freshness verdict, and (for `explore`) the neighbourhood.
fn name_query_options(
    paths: Option<Vec<String>>,
    path: Option<String>,
    languages: Option<Vec<String>>,
    language: Option<String>,
    kinds: Option<Vec<String>>,
    kind: Option<String>,
    neighborhood: bool,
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
    }
}

tool_args! {
    pub(super) struct AffectedTestsArgs {
        repo_path: String = repo_spec(),
        targets: Vec<String> = affected_targets_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        depth: Option<usize> = depth_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
        cursor: Option<Box<CursorArgs>> = cursor_spec(),
    }
}

tool_args! {
    pub(super) struct AskEvidenceArgs {
        repo_path: String = repo_spec(),
        query: String = path_spec("A plain-language question or description of behaviour."),
        budget: Option<u32> = devmap_budget_spec(),
        min_confidence: Option<f32> = confidence_spec(),
        min_rung: Option<String> = min_rung_spec(),
        paths: Option<Vec<String>> = paths_spec(),
        path: Option<String> = path_spec("One path prefix; same as a single entry of paths"),
        languages: Option<Vec<String>> = languages_spec(),
        language: Option<String> = path_spec("One language; same as a single entry of languages"),
    }
}

tool_args! {
    pub(super) struct BlastArgs {
        repo_path: String = repo_spec(),
        since: Option<String> = arg_chars_spec("The revision the change is measured from; the change is everything between it and the indexed head. Give this or `at`, never both."),
        at: Option<String> = arg_chars_spec("An explicit location instead of a diff: `path:start-end`, `path:line`, or a bare `path` for the whole file, read at the indexed head. Give this or `since`, never both."),
        depth: Option<u32> = depth_spec(),
        budget: Option<u32> = devmap_budget_spec(),
        cursor: Option<Box<CursorArgs>> = cursor_spec(),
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
            "note": { "type": "string" },
            "rungs": { "type": "object" },
            "scope": { "type": "object" }
        },
        "required": ["source_freshness", "available", "items", "total", "shown", "truncated"]
    })
}

/// `envelope` with the fields only one query sets.
fn with_fields(mut envelope: Value, fields: Value) -> Value {
    if let (Some(properties), Value::Object(fields)) =
        (envelope["properties"].as_object_mut(), fields)
    {
        properties.extend(fields);
    }
    envelope
}

/// `devmap_impact`: the callers found, and the call sites that may be callers.
fn impact_output_schema() -> Value {
    with_fields(
        envelope_schema(edge_schema()),
        json!({
            "unresolved_namesakes": {
                "type": "object",
                "description": "Call sites that name the target and could not be bound to it. Candidates to check before calling it unused, not callers. `names` were looked up; `names_not_checked` and `sites_omitted` count what is not listed.",
                "properties": {
                    "generation_id": { "type": "integer", "minimum": 0 },
                    "names": { "type": "array", "items": { "type": "string" } },
                    "names_not_checked": { "type": "integer", "minimum": 0 },
                    "sites": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "source_file": { "type": "string" },
                                "source_symbol": { "type": "string" },
                                "callee_name": { "type": "string" },
                                "receiver": { "type": "string" },
                                "classification": { "type": "string" },
                                "withheld": { "type": "string" }
                            },
                            "required": ["source_file", "source_symbol", "callee_name", "classification"]
                        }
                    },
                    "sites_omitted": { "type": "integer", "minimum": 0 },
                    "other_language_sites": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" }
                },
                "required": ["generation_id", "names", "sites", "truncated"]
            }
        }),
    )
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

fn status_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "available": { "type": "boolean" },
            "db_path": { "type": "string" },
            "reason": { "type": ["string", "null"] },
            "coverage_gaps": {
                "type": ["object", "null"],
                "description": "Files the indexed generation could not read, or read only in part, counted by kind. A fresh index is still missing what these count, so a symbol in such a file can be absent from every answer. Null when no generation was read. `devmap status --json` lists the paths.",
                "properties": {
                    "discovery_refused": { "type": "integer", "minimum": 0 },
                    "parse_failed": { "type": "integer", "minimum": 0 },
                    "pattern_recovered": { "type": "integer", "minimum": 0 },
                    "call_blind": { "type": "integer", "minimum": 0 },
                    "import_blind": { "type": "integer", "minimum": 0 },
                    "not_parsed": { "type": "integer", "minimum": 0 },
                    "partial_parse": { "type": "integer", "minimum": 0 },
                    "resolution_budget": { "type": "integer", "minimum": 0 },
                    "over_limit": { "type": "integer", "minimum": 0 },
                    "excluded_by_policy": { "type": "integer", "minimum": 0 }
                },
                "required": [
                    "discovery_refused",
                    "parse_failed",
                    "pattern_recovered",
                    "call_blind",
                    "import_blind",
                    "not_parsed",
                    "partial_parse",
                    "resolution_budget",
                    "over_limit",
                    "excluded_by_policy"
                ]
            },
            "quarantined_count": {
                "type": ["integer", "null"],
                "minimum": 0,
                "description": "Changed files the indexer has given up retrying; the map holds them as they were."
            }
        },
        "required": ["available", "db_path"]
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
    let rows = envelope_schema(json!({
        "type": "object",
        "properties": {
            "symbol_name": { "type": "string" },
            "file_path": { "type": "string" },
            "confidence": { "type": "number" },
            "is_exempt": { "type": "boolean" },
            "exemption_reason": { "type": ["string", "null"] },
            "evidence": {
                "type": "object",
                "description": "Unresolved call sites naming the symbol: the row may be live code.",
                "properties": {
                    "sites": { "type": "integer", "minimum": 0 },
                    "first_path": { "type": "string" },
                    "first_byte": { "type": "integer", "minimum": 0 },
                    "first_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["sites"]
            },
            "test_reachability": { "type": "string", "enum": ["unreferenced", "tested_only"], "description": "`tested_only`: tests still reach it, so deleting it breaks them." },
            "test_caller_count": { "type": "integer", "minimum": 0 }
        },
        "required": ["symbol_name", "file_path", "confidence", "is_exempt"]
    }));
    with_fields(
        rows,
        json!({
            "dead_clusters": {
                "type": "array",
                "description": "Groups of symbols that reference only each other. Empty: the scan found none; absent: it did not run (`dead_clusters_incomplete` says why).",
                "items": {
                    "type": "object",
                    "properties": {
                        "cluster_id": { "type": "integer", "minimum": 0 },
                        "members": { "type": "array", "items": { "type": "string" } },
                        "size": { "type": "integer", "minimum": 0, "description": "The real member count; `members` is capped." },
                        "confidence": { "type": "number" },
                        "reason": { "type": "string" },
                        "test_reachability": { "type": "string" },
                        "test_caller_count": { "type": "integer", "minimum": 0 }
                    },
                    "required": ["cluster_id", "members", "size", "confidence", "reason"]
                }
            },
            "dead_clusters_truncated": { "type": "integer", "minimum": 0, "description": "Clusters found and not listed." },
            "dead_clusters_incomplete": { "type": "string" },
            "excluded": {
                "type": "object",
                "description": "Uncalled symbols not listed, counted by language and reason: `not_examined` were spared for being exported or public, `exempt` for evidence that something reaches them. A short list is not a clean one while these are high.",
                "properties": {
                    "not_examined": { "type": "integer", "minimum": 0 },
                    "exempt": { "type": "integer", "minimum": 0 },
                    "languages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "language": { "type": "string" },
                                "not_examined": { "type": "integer", "minimum": 0 },
                                "exempt": { "type": "integer", "minimum": 0 },
                                "by_reason": { "type": "object" }
                            },
                            "required": ["language", "not_examined", "exempt", "by_reason"]
                        }
                    }
                },
                "required": ["not_examined", "exempt", "languages"]
            }
        }),
    )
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

fn blast_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "response": envelope_schema(json!({
                "type": "object",
                "properties": {
                    "qualified_name": { "type": "string" },
                    "file_path": { "type": "string" },
                    "distance": { "type": "integer", "minimum": 0 },
                    "confidence": { "type": "number" }
                },
                "required": ["qualified_name", "file_path", "distance", "confidence"]
            })),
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

/// `answer` with the `repository` it was read from, which `with_repository_output`
/// declares. An answer that already names one (the `devmap preview` CLI's) keeps
/// it: replacing it would hide a program that answered about another checkout.
pub(super) fn attributed(repo_path: &str, mut answer: Value) -> Value {
    if let Some(object) = answer.as_object_mut() {
        let named = object
            .get("repository")
            .is_some_and(|own| RepositoryAttribution::deserialize(own).is_ok());
        if !named {
            object.insert(
                "repository".into(),
                crate::codeintel::repository_attribution(repo_path).to_json(),
            );
        }
    }
    answer
}

/// Tool definitions for the DevMap-parity surface, each requiring `repo_path`.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "devmap_status",
            "DevMap status",
            "Index health for a repository: generation, node/edge counts, freshness, and how many files the index could not read. Call first when another DevMap tool returns an empty or surprising answer.",
            StatusArgs::properties(),
            &StatusArgs::required(),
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
            "Downstream blast radius / affected callers for a symbol or file.",
            ImpactArgs::properties(),
            &ImpactArgs::required(),
            with_repository_output(impact_output_schema()),
        ),
        tool(
            "devmap_trace",
            "DevMap trace",
            "Shortest edge path between two symbols in the code graph.",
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
            "Unreferenced symbols, the groups that only reference each other, and counts of what was not listed. Read `evidence` and `excluded` before deleting. Unavailable is reported; an empty list never means the check did not run.",
            DeadSymbolsArgs::properties(),
            &DeadSymbolsArgs::required(),
            with_repository_output(dead_symbols_output_schema()),
        ),
        tool(
            "devmap_clones",
            "DevMap clones",
            "Duplicate and structurally similar code groups, optionally of one kind, size or path.",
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
            "Forward change-set blast radius over a revision range (`since`) or explicit location (`at`), returning impacted symbols, files, modules, affected tests, and unattributed ranges.",
            BlastArgs::properties(),
            &BlastArgs::required(),
            with_repository_output(blast_output_schema()),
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
            let a: StatusArgs = parse(name, arguments)?;
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::status_with(
                    &a.repo_path,
                    a.no_freshness_walk.unwrap_or(false),
                    a.summary.unwrap_or(false),
                )),
            ))
        }
        "devmap_search" => {
            let a: SearchArgs = parse(name, arguments)?;
            if a.semantic == Some(true) {
                return Err("devmap_search: `semantic: true` is not supported in-process by waylode-mcp; use standalone `devmap mcp` or `devmap search --semantic`".into());
            }
            let options = name_query_options(
                a.paths,
                a.path,
                a.languages,
                a.language,
                a.kinds,
                a.kind,
                false,
            );
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::search_with(
                    &a.repo_path,
                    &a.query,
                    a.budget,
                    &options
                )),
            ))
        }
        "devmap_dependencies" => {
            let a: DependenciesArgs = parse(name, arguments)?;
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::dependencies_with_access_modes(
                    &a.repo_path,
                    &a.target,
                    a.budget,
                    a.min_rung.as_deref(),
                    a.access_modes.as_deref(),
                    bounds(None, a.min_confidence),
                    None
                )),
            ))
        }
        "devmap_impact" => {
            let a: ImpactArgs = parse(name, arguments)?;
            if a.layers == Some(true) || a.cursor.is_some() {
                return Err("devmap_impact: `layers: true` and `cursor` pagination are not supported in-process by waylode-mcp; use standalone `devmap mcp`".into());
            }
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::impact_with_access_modes(
                    &a.repo_path,
                    &a.target,
                    a.budget,
                    a.min_rung.as_deref(),
                    a.access_modes.as_deref(),
                    bounds(a.depth, a.min_confidence),
                    None
                )),
            ))
        }
        "devmap_trace" => {
            let a: TraceArgs = parse(name, arguments)?;
            let response = match a.to.as_deref() {
                Some(to) => crate::codeintel::trace_between_at_rung(
                    &a.repo_path,
                    &a.from,
                    to,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, a.min_confidence),
                    None,
                ),
                None => crate::codeintel::trace_from_at_rung(
                    &a.repo_path,
                    &a.from,
                    a.budget,
                    a.min_rung.as_deref(),
                    bounds(a.depth, a.min_confidence),
                    None,
                ),
            };
            Ok(attributed(&a.repo_path, json!(response)))
        }
        "devmap_neighbors" => {
            let a: NeighborsArgs = parse(name, arguments)?;
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::neighbors_envelope(
                    crate::codeintel::neighbors_with_access_modes(
                        &a.repo_path,
                        &a.targets,
                        a.budget,
                        a.min_rung.as_deref(),
                        a.access_modes.as_deref(),
                        bounds(a.depth, a.min_confidence)
                    )
                )),
            ))
        }
        "devmap_dead_symbols" => {
            let a: DeadSymbolsArgs = parse(name, arguments)?;
            let paths: Vec<String> = a.paths.into_iter().flatten().chain(a.path).collect();
            let languages: Vec<String> = a
                .languages
                .into_iter()
                .flatten()
                .chain(a.language)
                .collect();
            let kinds: Vec<String> = a.kinds.into_iter().flatten().chain(a.kind).collect();
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::dead_symbols_with_options(
                    &a.repo_path,
                    a.budget,
                    &paths,
                    &languages,
                    &kinds,
                    a.min_confidence,
                    a.since.as_deref(),
                    a.delta.unwrap_or(false),
                )),
            ))
        }
        "devmap_clones" => {
            let a: ClonesArgs = parse(name, arguments)?;
            let paths = a.paths.unwrap_or_default();
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::clones_with_options(
                    &a.repo_path,
                    a.budget,
                    a.clone_kind.as_deref(),
                    a.min_nodes,
                    a.path.as_deref(),
                    &paths,
                    a.include_tests.unwrap_or(false),
                    a.cross_file_only.unwrap_or(false),
                    a.min_similarity,
                    a.min_confidence,
                    a.granularity.as_deref(),
                    a.since.as_deref(),
                    a.delta.unwrap_or(false),
                )),
            ))
        }
        "devmap_preview" => {
            let a: PreviewArgs = parse(name, arguments)?;
            Ok(attributed(
                &a.repo_path,
                proxy_devmap_preview(
                    &a.repo_path,
                    &a.file,
                    &a.content,
                    a.budget,
                    a.min_confidence,
                ),
            ))
        }
        "devmap_explore" => {
            let a: ExploreArgs = parse(name, arguments)?;
            if a.min_rung.is_some() {
                return Err("devmap_explore: `min_rung` is not supported in-process by waylode-mcp; use standalone `devmap mcp`".into());
            }
            let options = name_query_options(
                a.paths,
                a.path,
                a.languages,
                a.language,
                a.kinds,
                a.kind,
                true,
            );
            let cursor = a.cursor.as_deref().map(CursorArgs::to_blast_cursor);
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::explore_with_cursor(
                    &a.repo_path,
                    &a.query,
                    a.budget,
                    a.limit,
                    bounds(a.depth, a.min_confidence),
                    &options,
                    cursor.as_ref(),
                )),
            ))
        }
        "devmap_affected_tests" => {
            let a: AffectedTestsArgs = parse(name, arguments)?;
            if a.min_rung.is_some() {
                return Err("devmap_affected_tests: `min_rung` is not supported in-process by waylode-mcp; use standalone `devmap mcp`".into());
            }
            if a.cursor.is_some() && a.targets.len() > crate::codeintel::MAX_NEIGHBOR_TARGETS {
                return Err(format!(
                    "devmap_affected_tests: `cursor` pagination is only supported for up to {} targets in-process; got {}",
                    crate::codeintel::MAX_NEIGHBOR_TARGETS,
                    a.targets.len()
                )
                .into());
            }
            let cursor = a.cursor.as_deref().map(CursorArgs::to_blast_cursor);
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::affected_tests_with_cursor(
                    &a.repo_path,
                    &a.targets,
                    a.budget,
                    bounds(a.depth, a.min_confidence),
                    cursor.as_ref(),
                )),
            ))
        }
        "devmap_ask_evidence" => {
            let a: AskEvidenceArgs = parse(name, arguments)?;
            if a.min_rung.is_some() {
                return Err("devmap_ask_evidence: `min_rung` is not supported in-process by waylode-mcp; use standalone `devmap mcp`".into());
            }
            let paths: Vec<String> = a.paths.into_iter().flatten().chain(a.path).collect();
            let languages: Vec<String> = a
                .languages
                .into_iter()
                .flatten()
                .chain(a.language)
                .collect();
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::ask_evidence_with(
                    &a.repo_path,
                    &a.query,
                    a.budget,
                    a.min_confidence,
                    &paths,
                    &languages,
                    true,
                )),
            ))
        }
        "devmap_blast" => {
            let a: BlastArgs = parse(name, arguments)?;
            if a.cursor.is_some() {
                return Err("devmap_blast: `cursor` pagination is not supported in-process by waylode-mcp; use standalone `devmap mcp`".into());
            }
            if let Some(depth) = a.depth {
                if depth == 0 || depth > crate::codeintel::MAX_BLAST_DEPTH {
                    return Err(format!(
                        "devmap_blast: `depth` must be between 1 and {}; got {depth}",
                        crate::codeintel::MAX_BLAST_DEPTH
                    )
                    .into());
                }
            }
            let since = a.since.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let at = a.at.as_deref().map(str::trim).filter(|s| !s.is_empty());
            match (since, at) {
                (Some(_), Some(_)) => {
                    return Err("devmap_blast: provide either `since` or `at`, never both".into());
                }
                (None, None) => {
                    return Err("devmap_blast: provide either `since` or `at`".into());
                }
                _ => {}
            }
            Ok(attributed(
                &a.repo_path,
                json!(crate::codeintel::blast::blast_report_with_budget(
                    &a.repo_path,
                    since,
                    at,
                    a.depth,
                    a.budget,
                )),
            ))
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
    proxy_devmap_preview_with_options(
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

#[cfg_attr(not(test), allow(dead_code))]
fn proxy_devmap_preview_with<F>(
    binary_path: &str,
    repo_path: &str,
    file: &str,
    content: &str,
    budget: Option<u32>,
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
    proxy_devmap_preview_with_options(binary_path, repo_path, file, content, budget, None, runner)
}

fn proxy_devmap_preview_with_options<F>(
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
    let min_confidence_str = min_confidence.map(|mc| mc.to_string());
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

    // Checks only that `tool_definitions()` advertises exactly this module's
    // `TOOL_NAMES`, in order, and that there are 13. It cannot see upstream's
    // list; that comparison is in `scripts/check-schema-parity.mjs`.
    #[test]
    fn advertised_names_match_upstream_tool_names() {
        let definitions = tool_definitions();
        let advertised: Vec<&str> = definitions
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(advertised, TOOL_NAMES);
        assert_eq!(TOOL_NAMES.len(), 13);
    }

    /// A two-hop chain behind one indexed generation: `probe_caller` calls
    /// `probe_callee` (confidence 0.9), which calls `probe_island` (0.3).
    fn two_hop_repo() -> (tempfile::TempDir, String) {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        let root = dir.path().to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
            .expect("open fixture db");
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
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
    fn impact_honours_depth_and_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let at = |extra: Value| {
            let mut args = json!({ "repo_path": root, "target": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            edge_symbols(&ask("devmap_impact", args))
        };
        let callee_hop = ("probe_callee".to_string(), "probe_island".to_string());
        let caller_hop = ("probe_caller".to_string(), "probe_callee".to_string());
        assert_eq!(
            at(json!({ "depth": 1 })),
            std::slice::from_ref(&callee_hop),
            "depth 1 stops at the direct caller"
        );
        assert!(
            at(json!({ "depth": 2 })).contains(&caller_hop),
            "depth 2 reaches the second caller"
        );
        assert!(
            !at(json!({ "depth": 2, "min_confidence": 0.5 })).contains(&callee_hop),
            "the 0.3 edge is below min_confidence"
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
    fn trace_honours_depth_and_min_confidence() {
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
            trace(json!({ "depth": 2, "min_confidence": 0.5 })),
            0,
            "the path needs the 0.3 edge"
        );
    }

    /// Adds `links` as `(source file id, source, target file id, target, confidence)`.
    fn add_links(root: &str, links: &[(i64, &str, i64, &str, f64)]) {
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(root))
            .expect("open fixture db");
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        for (id, link) in (100i64..).zip(links) {
            conn.execute(
                "INSERT INTO edge_rows
                   (edge_id, source_file_id, target_file_id,
                    source_symbol, target_symbol, edge_kind, confidence,
                    valid_from, valid_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', ?6, 1, NULL)",
                (id, link.0, link.2, link.1, link.3, link.4),
            )
            .expect("insert link");
        }
        conn.close().expect("close fixture db");
    }

    fn trace_to_island(root: &str, extra: Value) -> Value {
        let mut args = json!({ "repo_path": root, "from": "probe_caller", "to": "probe_island" });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        ask("devmap_trace", args)
    }

    fn assert_counts_match_the_items(out: &Value) {
        let items = out["items"].as_array().expect("items").len();
        assert_eq!(out["total"], items, "{out}");
        assert_eq!(out["shown"], items, "{out}");
    }

    #[test]
    fn a_trace_at_a_rung_never_returns_part_of_a_weaker_path() {
        let (_dir, root) = two_hop_repo();
        for rung in ["high", "deterministic"] {
            let out = trace_to_island(&root, json!({ "min_rung": rung }));
            assert_eq!(out["available"], false, "{rung}: {out}");
            assert_counts_match_the_items(&out);
            assert_eq!(out["total"], 0, "{rung}: {out}");
            let reason = out["reason"].as_str().expect("reason");
            assert!(reason.starts_with("no indexed path from"), "{reason}");
            assert!(
                reason.contains(&format!("min_rung {rung}"))
                    && reason.contains("a path of 2 link(s) exists through weaker ones"),
                "a weaker path must not read as unrelated: {reason}"
            );
        }
        // The same path, whole, once its weak link is allowed.
        let out = trace_to_island(&root, json!({ "min_rung": "speculative" }));
        assert_eq!(edge_symbols(&out).len(), 2, "{out}");
        assert_counts_match_the_items(&out);
        assert_eq!(out["rungs"]["speculative"], 1, "{out}");
    }

    #[test]
    fn a_trace_at_a_rung_takes_a_longer_path_made_of_strong_links() {
        let (_dir, root) = two_hop_repo();
        // 0.7 is the floor of `high` itself.
        add_links(
            &root,
            &[
                (2, "probe_callee", 2, "probe_bridge", 0.7),
                (2, "probe_bridge", 3, "probe_island", 1.0),
            ],
        );
        assert_eq!(edge_symbols(&trace_to_island(&root, json!({}))).len(), 2);

        let out = trace_to_island(&root, json!({ "min_rung": "high" }));
        assert_eq!(
            edge_symbols(&out),
            [
                ("probe_caller".to_string(), "probe_callee".to_string()),
                ("probe_callee".to_string(), "probe_bridge".to_string()),
                ("probe_bridge".to_string(), "probe_island".to_string()),
            ]
        );
        assert_counts_match_the_items(&out);
        assert_eq!(out["rungs"]["filtered_out"], 0, "{out}");

        // Too deep for the walk: unknown, not "no path".
        let out = trace_to_island(&root, json!({ "min_rung": "high", "depth": 2 }));
        assert_eq!(out["available"], false, "{out}");
        let reason = out["reason"].as_str().expect("reason");
        assert!(
            reason.contains("whether a path exists is unknown")
                && reason.contains("; only links at min_rung high or stronger were followed"),
            "{reason}"
        );

        // Too long for the budget: counted, and marked as cut.
        let out = trace_to_island(&root, json!({ "min_rung": "high", "budget": 60 }));
        assert_eq!(
            (&out["available"], &out["total"], &out["shown"]),
            (&json!(true), &json!(3), &json!(0)),
            "{out}"
        );
        assert_eq!(out["truncated"], true, "{out}");
    }

    #[test]
    fn a_trace_at_a_rung_still_refuses_an_ambiguous_name() {
        let (_dir, root) = two_hop_repo();
        // A second `probe_island`, reachable through a strong link only.
        add_links(&root, &[(2, "probe_callee", 1, "probe_island", 0.9)]);
        let plain = trace_to_island(&root, json!({}));
        assert_eq!(plain["available"], false, "{plain}");
        assert!(
            plain["reason"].as_str().unwrap().contains("ambiguous"),
            "{plain}"
        );
        let narrowed = trace_to_island(&root, json!({ "min_rung": "high" }));
        assert_eq!(narrowed["available"], false, "{narrowed}");
        assert_eq!(narrowed["reason"], plain["reason"]);
    }

    #[test]
    fn a_trace_at_a_rung_says_when_the_weaker_links_were_not_all_searched() {
        let (_dir, root) = two_hop_repo();
        let out = trace_to_island(&root, json!({ "min_rung": "high", "depth": 1 }));
        let reason = out["reason"].as_str().expect("reason");
        assert!(reason.starts_with("no indexed path from"), "{reason}");
        assert!(
            reason.contains("whether weaker ones connect the two is unknown"),
            "{reason}"
        );

        // A rung that leaves out nothing does not claim that it did.
        let any = trace_to_island(&root, json!({ "min_rung": "speculative", "depth": 1 }));
        let plain = trace_to_island(&root, json!({ "depth": 1 }));
        assert_eq!(any["available"], false, "{any}");
        assert_eq!(any["reason"], plain["reason"]);
    }

    /// With no strong link to follow, the narrowed walk visits nothing and so
    /// cannot see the calls in `from` that were never resolved.
    #[test]
    fn a_trace_at_a_rung_keeps_the_note_about_unresolved_calls() {
        let (_dir, root) = two_hop_repo();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
            .expect("open fixture db");
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_ledger_rows.sql"))
            .unwrap();
        conn.execute_batch(
            r#"UPDATE edge_facts SET confidence = 0.3;
               UPDATE generations SET analysis_json = json_set(analysis_json,
                 '$.unresolved_calls', 1,
                 '$.resolution_rate', json('{"unresolved_sites":1,"explained_sites":0}'));
               INSERT INTO unresolved_texts (id, text) VALUES (900, 'unresolved');
               INSERT INTO unresolved_rows
                 (unresolved_id, source_file_id, source_symbol, callee_name,
                  reason_id, classification_id, receiver, valid_from, valid_to)
               VALUES (1, 1, 'probe_caller', 'probe_lost', 900, 900, NULL, 1, NULL);"#,
        )
        .expect("weaken every link and leave one call unresolved");
        conn.close().expect("close fixture db");
        let plain = trace_to_island(&root, json!({}));
        assert!(
            plain["walk_incomplete"]
                .as_str()
                .is_some_and(|note| note.contains("probe_lost")),
            "{plain}"
        );
        let out = trace_to_island(&root, json!({ "min_rung": "high" }));
        assert_eq!(out["available"], false, "{out}");
        assert_eq!(out["walk_incomplete"], plain["walk_incomplete"], "{out}");
    }

    #[test]
    fn a_trace_at_a_rung_says_so_when_nothing_connects_the_two() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_trace",
            json!({ "repo_path": root, "from": "probe_island", "to": "probe_caller", "min_rung": "high" }),
        );
        assert_eq!(out["available"], false, "{out}");
        let reason = out["reason"].as_str().expect("reason");
        assert!(!reason.contains("weaker"), "{reason}");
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
                conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
                    .unwrap();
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
        assert!(
            neighbors["walk_incomplete"].is_string(),
            "the cut is not disclosed on the whole answer: {neighbors}"
        );
    }

    /// An answer about several symbols is only as good as its worst one: a
    /// caller that reads `available` must not take one unresolved name for
    /// "nothing calls it".
    #[test]
    fn neighbors_says_when_one_of_several_targets_was_not_found() {
        let (_dir, root) = caller_chain_repo();
        let about = |targets: Value| {
            ask(
                "devmap_neighbors",
                json!({ "repo_path": root, "targets": targets, "budget": 20000 }),
            )
        };
        assert_eq!(about(json!(["chain_0"]))["available"], true);
        let mixed = about(json!(["chain_0", "no_such_symbol"]));
        assert_eq!(mixed["available"], false, "{mixed}");
        assert!(
            mixed["reason"]
                .as_str()
                .is_some_and(|r| r.contains("no_such_symbol")),
            "{mixed}"
        );
        assert_eq!(
            mixed["items"].as_array().map(Vec::len),
            Some(2),
            "the symbol that was found is still answered: {mixed}"
        );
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
            |bin, _, args, stdin| {
                assert_eq!(bin, "/fake/bin/devmap");
                assert!(args.contains(&"--json"));
                assert!(args.contains(&"preview"));
                assert!(args.windows(2).any(|w| w == ["--budget", "500"]));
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
    fn blast_schema_and_argument_validation_match_upstream_contract() {
        let schema = BlastArgs::object_schema();
        assert_eq!(schema["required"], json!(["repo_path"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["properties"]["depth"]["minimum"], json!(1));
        assert_eq!(schema["properties"]["depth"]["maximum"], json!(64));
        assert!(schema["properties"]["since"].is_object());
        assert!(schema["properties"]["at"].is_object());

        let both = handle(
            "devmap_blast",
            &json!({ "repo_path": "/tmp/nonexistent", "since": "HEAD", "at": "src/lib.rs:1" }),
        );
        assert!(
            both.is_err(),
            "passing both `since` and `at` must be rejected: {both:?}"
        );

        let neither = handle("devmap_blast", &json!({ "repo_path": "/tmp/nonexistent" }));
        assert!(
            neither.is_err(),
            "passing neither `since` nor `at` must be rejected: {neither:?}"
        );

        let bad_depth_zero = handle(
            "devmap_blast",
            &json!({ "repo_path": "/tmp/nonexistent", "since": "HEAD", "depth": 0 }),
        );
        assert!(
            bad_depth_zero.is_err(),
            "depth=0 must be rejected: {bad_depth_zero:?}"
        );

        let bad_depth_high = handle(
            "devmap_blast",
            &json!({ "repo_path": "/tmp/nonexistent", "since": "HEAD", "depth": 65 }),
        );
        assert!(
            bad_depth_high.is_err(),
            "depth=65 must be rejected: {bad_depth_high:?}"
        );
    }

    #[test]
    fn devmap_blast_returns_valid_reports_for_since_and_at_queries() {
        let (dir, c1, _c2) = crate::codeintel::blast::tests::indexed_blast_fixture();
        let root = dir.path().to_string_lossy().into_owned();

        let by_since = ask(
            "devmap_blast",
            json!({ "repo_path": root, "since": c1, "depth": 3 }),
        );
        assert_eq!(by_since["response"]["available"], true, "{by_since}");
        assert!(
            by_since["impacted"].as_array().is_some_and(|items| items
                .iter()
                .any(|s| s["qualified_name"] == "src/caller.rs::caller")),
            "expected caller in since blast: {by_since}"
        );
        assert!(
            by_since["affected_tests"]
                .as_array()
                .is_some_and(|tests| tests.iter().any(|t| t["path"] == "tests/caller_test.rs")),
            "expected tests/caller_test.rs in since blast: {by_since}"
        );

        let by_at = ask(
            "devmap_blast",
            json!({ "repo_path": root, "at": "src/callee.rs", "depth": 3 }),
        );
        assert_eq!(by_at["response"]["available"], true, "{by_at}");
        assert!(
            by_at["impacted"].as_array().is_some_and(|items| items
                .iter()
                .any(|s| s["qualified_name"] == "src/caller.rs::caller")),
            "expected caller in at blast: {by_at}"
        );
    }

    /// One call per tool that answers from `root`'s code map.
    fn a_call_per_codeintel_tool(root: &str) -> Vec<(&'static str, Value)> {
        vec![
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
                json!({ "repo_path": root, "file": "src/caller.rs", "content": "" }),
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
                json!({ "repo_path": root, "query": "probe" }),
            ),
            (
                "devmap_blast",
                json!({ "repo_path": root, "at": "src/caller.rs" }),
            ),
            (
                "waylode_codeintel_search",
                json!({ "repo_path": root, "query": "probe" }),
            ),
            (
                "waylode_codeintel_impact",
                json!({ "repo_path": root, "target": "probe_island" }),
            ),
            (
                "waylode_codeintel_dependencies",
                json!({ "repo_path": root, "file_path": "src/caller.rs" }),
            ),
            (
                "waylode_codeintel_trace",
                json!({ "repo_path": root, "from": "probe_caller", "to": "probe_island" }),
            ),
            (
                "waylode_codeintel_dead_symbols",
                json!({ "repo_path": root }),
            ),
            (
                "waylode_codeintel_suspects",
                json!({ "repo_path": root, "symptom": "probe_island", "since": "HEAD" }),
            ),
            (
                "waylode_codeintel_blast",
                json!({ "repo_path": root, "at": "src/caller.rs" }),
            ),
        ]
    }

    #[test]
    fn every_codeintel_answer_names_the_repository_it_was_read_from() {
        let (dir, root) = two_hop_repo();
        let canonical = dir.path().canonicalize().unwrap();
        let expected = json!({
            "root": canonical.to_string_lossy(),
            "store": devmap_query::paths::store_path(&canonical).to_string_lossy(),
            "resolved_from": "repo_path",
        });
        let calls = a_call_per_codeintel_tool(&root);
        let definitions = crate::mcp::tools();
        let mut advertised = 0;
        for tool in &definitions {
            let name = tool["name"].as_str().unwrap();
            if !name.starts_with("devmap_") && !name.starts_with("waylode_codeintel_") {
                continue;
            }
            advertised += 1;
            let (_, arguments) = calls
                .iter()
                .find(|(called, _)| *called == name)
                .unwrap_or_else(|| panic!("{name} is not checked here"));
            let out = crate::mcp::handle_tool_call(name, arguments)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let schema = &tool["outputSchema"];
            assert!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("repository")),
                "{name} does not promise it: {schema}"
            );
            let violations: Vec<String> = super::super::validate::validate(&out, schema)
                .iter()
                .map(super::super::validate::Violation::render)
                .collect();
            assert!(violations.is_empty(), "{name}: {violations:?}\n{out}");
            // With `devmap` on PATH the preview answer carries the program's own.
            if name != "devmap_preview" {
                assert_eq!(out["repository"], expected, "{name}");
            }
        }
        assert_eq!(advertised, calls.len());
    }

    #[test]
    fn a_refused_path_is_not_named_as_a_repository_that_was_read() {
        let out = ask("devmap_status", json!({ "repo_path": "/no/such/repo" }));
        assert_eq!(out["available"], false, "{out}");
        assert_eq!(
            out["repository"],
            json!({ "root": "", "store": null, "resolved_from": "unresolved" })
        );

        let unbuilt = tempfile::tempdir().unwrap();
        crate::test_support::git_in(unbuilt.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(unbuilt.path());
        let out = ask(
            "devmap_search",
            json!({ "repo_path": unbuilt.path().to_string_lossy(), "query": "probe" }),
        );
        assert_eq!(out["available"], false, "{out}");
        assert_eq!(
            out["repository"]["root"],
            json!(unbuilt.path().canonicalize().unwrap().to_string_lossy())
        );
        assert_eq!(out["repository"]["store"], Value::Null, "{out}");
    }

    #[test]
    fn a_program_that_names_its_own_repository_is_not_overruled() {
        let own = json!({ "root": "/elsewhere", "store": null, "resolved_from": "cwd" });
        let kept = attributed(
            "/no/such/repo",
            json!({ "available": true, "repository": own }),
        );
        assert_eq!(kept["repository"], own);
        // A shape that is not an attribution would break the declared schema.
        let replaced = attributed("/no/such/repo", json!({ "repository": "elsewhere" }));
        assert_eq!(replaced["repository"]["resolved_from"], "unresolved");
    }

    #[test]
    fn devmap_status_says_a_generation_is_missing_files_it_could_not_parse() {
        let (_dir, root) = two_hop_repo();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        conn.execute(
            "INSERT INTO generation_coverage_gaps (generation_id, gap, path, reason)
             VALUES (1, 'parse_failed', 'src/broken.rs', 'syntax')",
            [],
        )
        .unwrap();
        conn.close().unwrap();
        let out = ask("devmap_status", json!({ "repo_path": root }));
        assert_eq!(out["coverage_gaps"]["parse_failed"], 1, "{out}");
        assert_eq!(out["coverage_gaps"]["over_limit"], 0, "{out}");
        assert_eq!(out["quarantined_count"], 0, "{out}");
        let violations: Vec<String> =
            super::super::validate::validate(&out, &with_repository_output(status_output_schema()))
                .iter()
                .map(super::super::validate::Violation::render)
                .collect();
        assert!(violations.is_empty(), "{violations:?}\n{out}");
    }

    fn assert_meets(schema: Value, out: &Value) {
        let violations: Vec<String> =
            super::super::validate::validate(out, &with_repository_output(schema))
                .iter()
                .map(super::super::validate::Violation::render)
                .collect();
        assert!(violations.is_empty(), "{violations:?}\n{out}");
    }

    #[test]
    fn dead_symbols_say_what_was_left_out_and_why_a_row_may_be_live() {
        let (_dir, root) = two_hop_repo();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_ledger_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO generation_dead_symbols
               (generation_id, ordinal, file_path, symbol_name, confidence, is_exempt,
                exemption_reason, evidence_sites, evidence_path, evidence_byte,
                test_reachability, test_caller_count)
             VALUES (1, 0, 'src/callee.rs', 'probe_callee', 0.4, 0,
                     'unresolved_namesake', 2, 'src/caller.rs', 4, 'tested_only', 3),
                    (1, 1, 'src/island.rs', 'probe_island', 0.0, 1, NULL, NULL, NULL, NULL,
                     NULL, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE generations SET analysis_json = json_set(analysis_json, '$.dead_clusters', json(?1))",
            [json!({
                "clusters": [{
                    "cluster_id": 0,
                    "members": ["probe_callee", "probe_island"],
                    "size": 2,
                    "confidence": 0.5,
                    "reason": "reached by nothing outside the component"
                }],
                "unreachable_files": [],
                "truncated_clusters": 1,
                "refused_oversized_graph": false
            })
            .to_string()],
        )
        .unwrap();
        conn.close().unwrap();

        let out = ask("devmap_dead_symbols", json!({ "repo_path": root }));
        assert_eq!(out["items"][0]["evidence"]["sites"], 2, "{out}");
        assert_eq!(
            out["items"][0]["evidence"]["first_path"], "src/caller.rs",
            "{out}"
        );
        assert_eq!(out["items"][0]["test_reachability"], "tested_only", "{out}");
        assert_eq!(out["items"][0]["test_caller_count"], 3, "{out}");
        assert_eq!(out["dead_clusters"][0]["size"], 2, "{out}");
        assert_eq!(out["dead_clusters_truncated"], 1, "{out}");
        assert_eq!(out["excluded"]["languages"][0]["language"], "rust", "{out}");
        assert_eq!(out["excluded"]["not_examined"], 1, "{out}");
        assert_meets(dead_symbols_output_schema(), &out);
    }

    #[test]
    fn impact_lists_the_call_sites_that_may_be_callers() {
        let (_dir, root) = two_hop_repo();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_ledger_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO unresolved_texts (text) VALUES ('uninferred_receiver')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO unresolved_rows
               (source_file_id, source_symbol, callee_name, reason_id, classification_id,
                receiver, valid_from, valid_to)
             SELECT 3, 'probe_island', 'probe_caller', id, id, 'job', 1, NULL
               FROM unresolved_texts WHERE text = 'uninferred_receiver'",
            [],
        )
        .unwrap();
        conn.close().unwrap();

        let out = ask(
            "devmap_impact",
            json!({ "repo_path": root, "target": "probe_caller" }),
        );
        let namesakes = &out["unresolved_namesakes"];
        assert_eq!(namesakes["names"], json!(["probe_caller"]), "{out}");
        assert_eq!(
            namesakes["sites"][0]["source_symbol"], "probe_island",
            "{out}"
        );
        assert_meets(impact_output_schema(), &out);
    }

    #[test]
    fn clones_are_narrowed_by_kind_size_and_path() {
        let (_dir, root) = two_hop_repo();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        // The same body in all three files: one exact group of 40 nodes.
        conn.execute(
            "UPDATE payload_nodes SET body_exact = 7, body_structural = 7, body_nodes = 40",
            [],
        )
        .unwrap();
        conn.close().unwrap();
        let groups = |filter: Value| {
            let mut arguments = json!({ "repo_path": root });
            arguments
                .as_object_mut()
                .unwrap()
                .extend(filter.as_object().unwrap().clone());
            let out = ask("devmap_clones", arguments);
            assert_meets(clones_output_schema(), &out);
            out
        };
        let shown = |filter: Value| {
            let out = groups(filter);
            assert_eq!(out["available"], true, "{out}");
            out["groups"]["items"].as_array().unwrap().len()
        };
        assert_eq!(shown(json!({})), 1);
        assert_eq!(shown(json!({ "clone_kind": "exact", "min_nodes": 40 })), 1);
        assert_eq!(shown(json!({ "clone_kind": "structural" })), 0);
        assert_eq!(shown(json!({ "min_nodes": 41 })), 0);
        assert_eq!(shown(json!({ "path": "src/island.rs" })), 1);

        let nowhere = groups(json!({ "path": "lib/absent" }));
        assert_eq!(nowhere["available"], false, "{nowhere}");
        // An unknown clone_kind is refused, not answered unfiltered.
        let unknown = groups(json!({ "clone_kind": "similar" }));
        assert_eq!(unknown["available"], false, "{unknown}");
        assert!(
            unknown["reason"].as_str().unwrap().contains("similar"),
            "{unknown}"
        );
    }

    #[test]
    fn a_clone_answer_says_when_near_comparison_was_skipped() {
        let (_dir, root) = two_hop_repo();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        // More symbols with one sketch than a bucket is compared pair by pair for.
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 257)
             INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end,
                is_exported, body_exact, body_structural, body_nodes, body_sketch)
             SELECT 1, 1000 + i, 'alike_' || i, 'alike_' || i, 'Function', i * 10, i * 10 + 5,
                    0, 1000 + i, 5000 + i, 40, zeroblob(128)
               FROM n",
            [],
        )
        .unwrap();
        conn.close().unwrap();
        let gap = |arguments: Value| {
            let out = ask("devmap_clones", arguments);
            assert_eq!(out["available"], true, "{out}");
            assert_meets(clones_output_schema(), &out);
            out["groups"]["walk_incomplete"].to_string()
        };
        let all = gap(json!({ "repo_path": root }));
        assert!(all.contains("257 symbol(s)"), "{all}");
        let exact = gap(json!({ "repo_path": root, "clone_kind": "exact" }));
        assert!(!exact.contains("too alike"), "{exact}");
    }

    /// Compares a single property schema in Waylode against the canonical
    /// `devmap.mcp.schema.json` contract, collecting every disagreement.
    fn compare_contract_property(
        tool: &str,
        prop_path: &str,
        ours: &Value,
        contract: &Value,
        diffs: &mut Vec<String>,
    ) {
        if prop_path == "repo_path" {
            // Waylode requires non-empty `repo_path: string` because one server
            // mediates multiple repositories; canonical allows null/optional.
            if ours["type"] != "string" {
                diffs.push(format!(
                    "{tool}.{prop_path}: expected type string, got {}",
                    ours["type"]
                ));
            }
            return;
        }
        if ours["type"] != contract["type"] {
            diffs.push(format!(
                "{tool}.{prop_path}: type mismatch (ours={}, contract={})",
                ours["type"], contract["type"]
            ));
            return;
        }
        for key in [
            "enum",
            "minItems",
            "minLength",
            "minimum",
            "maximum",
            "maxLength",
        ] {
            if let Some(expected) = contract.get(key) {
                if ours.get(key) != Some(expected) {
                    diffs.push(format!(
                        "{tool}.{prop_path}.{key}: ours={:?}, contract={expected}",
                        ours.get(key)
                    ));
                }
            }
        }
        if let Some(ex_min) = contract.get("exclusiveMinimum") {
            let ours_min = ours.get("exclusiveMinimum").or_else(|| ours.get("minimum"));
            if ours_min != Some(ex_min) {
                diffs.push(format!(
                    "{tool}.{prop_path}.exclusiveMinimum: ours={ours_min:?}, contract={ex_min}"
                ));
            }
        }
        if let Some(expected_max_items) = contract.get("maxItems") {
            // Canonical DevCouncil commit 167f3bfd9 raised `devmap_affected_tests.targets.maxItems`
            // from 16 to 512; vendored 0.2.5 still holds 16.
            let expected = if tool == "devmap_affected_tests"
                && prop_path == "targets"
                && expected_max_items == &json!(16)
            {
                json!(MAX_AFFECTED_TEST_TARGETS)
            } else {
                expected_max_items.clone()
            };
            if ours.get("maxItems") != Some(&expected) {
                diffs.push(format!(
                    "{tool}.{prop_path}.maxItems: ours={:?}, expected={expected}",
                    ours.get("maxItems")
                ));
            }
        }
        if contract["type"] == "array" {
            if let (Some(our_items), Some(contract_items)) =
                (ours.get("items"), contract.get("items"))
            {
                compare_contract_property(
                    tool,
                    &format!("{prop_path}[]"),
                    our_items,
                    contract_items,
                    diffs,
                );
            }
        }
        if contract["type"] == "object" {
            let our_props = ours["properties"].as_object();
            let contract_props = contract["properties"].as_object();
            if let (Some(op), Some(cp)) = (our_props, contract_props) {
                let our_keys: std::collections::BTreeSet<&str> =
                    op.keys().map(String::as_str).collect();
                let contract_keys: std::collections::BTreeSet<&str> =
                    cp.keys().map(String::as_str).collect();
                if our_keys != contract_keys {
                    diffs.push(format!(
                        "{tool}.{prop_path}.properties: ours={our_keys:?}, contract={contract_keys:?}"
                    ));
                }
                for key in contract_keys.intersection(&our_keys) {
                    compare_contract_property(
                        tool,
                        &format!("{prop_path}.{key}"),
                        &op[*key],
                        &cp[*key],
                        diffs,
                    );
                }
            }
            let our_req: std::collections::BTreeSet<&str> = ours["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let contract_req: std::collections::BTreeSet<&str> = contract["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if our_req != contract_req {
                diffs.push(format!(
                    "{tool}.{prop_path}.required: ours={our_req:?}, contract={contract_req:?}"
                ));
            }
        }
    }

    #[test]
    fn all_devmap_input_schemas_match_vendored_contract() {
        let contract_doc: Value =
            serde_json::from_str(include_str!("../../../contracts/devmap.mcp.schema.json"))
                .expect("vendored devmap.mcp.schema.json parses as JSON");
        let contract_tools: std::collections::BTreeMap<&str, &Value> = contract_doc["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| (t["name"].as_str().expect("tool name"), &t["inputSchema"]))
            .collect();
        assert_eq!(contract_tools.len(), 39, "contract should declare 39 tools");

        let mut diffs = Vec::new();
        for tool in tool_definitions() {
            let name = tool["name"].as_str().expect("name");
            let ours = &tool["inputSchema"];
            let Some(contract) = contract_tools.get(name) else {
                diffs.push(format!("{name}: missing from devmap.mcp.schema.json"));
                continue;
            };
            assert!(
                super::super::validate::unsupported_keywords(ours).is_empty(),
                "{name} advertised an unsupported JSON Schema keyword"
            );
            assert_eq!(
                ours["additionalProperties"], false,
                "{name} must keep additionalProperties: false"
            );

            let our_props = ours["properties"].as_object().expect("our properties");
            let contract_props = contract["properties"]
                .as_object()
                .expect("contract properties");
            let our_keys: std::collections::BTreeSet<&str> =
                our_props.keys().map(String::as_str).collect();
            let contract_keys: std::collections::BTreeSet<&str> =
                contract_props.keys().map(String::as_str).collect();
            for missing in contract_keys.difference(&our_keys) {
                diffs.push(format!("{name}: missing canonical property `{missing}`"));
            }
            for extra in our_keys.difference(&contract_keys) {
                diffs.push(format!("{name}: unexpected extra property `{extra}`"));
            }
            for key in contract_keys.intersection(&our_keys) {
                compare_contract_property(
                    name,
                    key,
                    &our_props[*key],
                    &contract_props[*key],
                    &mut diffs,
                );
            }

            let our_req: std::collections::BTreeSet<&str> = ours["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let mut expected_req: std::collections::BTreeSet<&str> = contract["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            expected_req.insert("repo_path");
            if our_req != expected_req {
                diffs.push(format!(
                    "{name}.required: ours={our_req:?}, expected={expected_req:?}"
                ));
            }
        }
        assert!(
            diffs.is_empty(),
            "devmap_* input schema drift against contracts/devmap.mcp.schema.json:\n{}",
            diffs.join("\n")
        );
    }

    #[test]
    fn canonical_devmap_arguments_pass_validation_and_bounds() {
        let validate = |name: &str, args: Value| super::super::validate_arguments(name, &args);

        // 1. devmap_clones accepts canonical `clone_kind` and rejects legacy `kind`.
        assert!(validate(
            "devmap_clones",
            json!({ "repo_path": "/tmp/r", "clone_kind": "exact", "granularity": "blocks", "budget": 100_000 })
        )
        .is_ok());
        assert!(validate(
            "devmap_clones",
            json!({ "repo_path": "/tmp/r", "kind": "exact" })
        )
        .is_err());

        // 2. devmap_trace accepts calls without optional `to`.
        assert!(validate(
            "devmap_trace",
            json!({ "repo_path": "/tmp/r", "from": "src/a.rs" })
        )
        .is_ok());

        // 3. devmap_affected_tests accepts 17..512 targets and rejects 513,
        // while devmap_neighbors remains capped at 16.
        let targets_17: Vec<String> = (0..17).map(|i| format!("src/f{i}.rs")).collect();
        let targets_512: Vec<String> = (0..512).map(|i| format!("src/f{i}.rs")).collect();
        let targets_513: Vec<String> = (0..513).map(|i| format!("src/f{i}.rs")).collect();
        assert!(validate(
            "devmap_affected_tests",
            json!({ "repo_path": "/tmp/r", "targets": targets_17 })
        )
        .is_ok());
        assert!(validate(
            "devmap_affected_tests",
            json!({ "repo_path": "/tmp/r", "targets": targets_512 })
        )
        .is_ok());
        assert!(validate(
            "devmap_affected_tests",
            json!({ "repo_path": "/tmp/r", "targets": targets_513 })
        )
        .is_err());
        assert!(validate(
            "devmap_neighbors",
            json!({ "repo_path": "/tmp/r", "targets": targets_17 })
        )
        .is_err());

        // 4. devmap_blast accepts `budget` up to 100_000 and rejects 100_001.
        assert!(validate(
            "devmap_blast",
            json!({ "repo_path": "/tmp/r", "since": "HEAD~1", "budget": 16_384 })
        )
        .is_ok());
        assert!(validate(
            "devmap_blast",
            json!({ "repo_path": "/tmp/r", "since": "HEAD~1", "budget": 100_001 })
        )
        .is_err());

        // 5. Unsupported in-process optional flags return explicit errors instead of being silently dropped.
        assert!(handle(
            "devmap_search",
            &json!({ "repo_path": "/tmp/r", "query": "foo", "semantic": true })
        )
        .is_err());
        assert!(handle(
            "devmap_impact",
            &json!({ "repo_path": "/tmp/r", "target": "foo", "layers": true })
        )
        .is_err());
        assert!(handle(
            "devmap_explore",
            &json!({ "repo_path": "/tmp/r", "query": "foo", "min_rung": "high" })
        )
        .is_err());
        assert!(handle(
            "devmap_affected_tests",
            &json!({ "repo_path": "/tmp/r", "targets": ["foo"], "min_rung": "high" })
        )
        .is_err());
        assert!(handle(
            "devmap_ask_evidence",
            &json!({ "repo_path": "/tmp/r", "query": "foo", "min_rung": "high" })
        )
        .is_err());
        assert!(handle(
            "devmap_blast",
            &json!({ "repo_path": "/tmp/r", "since": "HEAD~1", "cursor": { "depth": 1 } })
        )
        .is_err());
    }
}
