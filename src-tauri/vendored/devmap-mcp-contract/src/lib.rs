//! Transport-free MCP contract shared between standalone `devmap-serve` and
//! Waylode (`waylode-mcp`).
//!
//! This crate owns the canonical input schemas, argument structs, defaults,
//! numeric bounds, and `devmap_status` response contract for the 12 `devmap_*`
//! tools served by both processes. It deliberately carries no HTTP, async, or
//! file-watcher dependencies (`tokio`, `hyper`, `notify`) and links `devmap-*`
//! with `default-features = false` (no tree-sitter grammars) so embedders can
//! vendor it directly alongside `devmap-query`.

pub mod args;
pub mod schemas;
pub mod status;

pub use args::{
    validate_impact_args, AffectedTestsArgs, AskEvidenceArgs, ClonesArgs, DeadSymbolsArgs,
    DependenciesArgs, ExploreArgs, ImpactArgs, NeighborsArgs, PreviewArgs, SearchArgs, StatusArgs,
    TraceArgs,
};
pub use schemas::{
    budget_prop, confidence_prop, confidence_prop_defaulting, depth_prop, fan_out_budget_prop,
    rung_prop, scope_kinds_prop, scope_languages_prop, scope_paths_prop,
    shared_tool_description_and_schema, singular_filter_prop, tool_description, tool_input_schema,
};
pub use status::{
    analysis_degraded_clause, budget_degraded_clause, build_status_payload, coverage_gaps_json,
    empty_coverage_gaps_json, freshness_degraded_reason, head_degraded_clause, index_is_fresh,
    source_delta_json, status_output_schema, store_degraded_reason, unavailable_status_payload,
    STATUS_KEYS,
};

/// The 12 `devmap_*` tools shared between `devmap-serve` and Waylode, paired
/// with their canonical IPC command tags.
pub const SHARED_TOOLS: &[(&str, &str)] = &[
    ("devmap_status", "status"),
    ("devmap_search", "search"),
    ("devmap_dependencies", "deps"),
    ("devmap_impact", "impact"),
    ("devmap_trace", "trace"),
    ("devmap_neighbors", "neighbors"),
    ("devmap_dead_symbols", "dead"),
    ("devmap_clones", "clones"),
    ("devmap_preview", "preview"),
    ("devmap_explore", "explore"),
    ("devmap_affected_tests", "affected"),
    ("devmap_ask_evidence", "ask_evidence"),
];

/// Names of the 12 shared `devmap_*` tools, in canonical order.
pub const SHARED_TOOL_NAMES: &[&str] = &{
    let mut names = [""; SHARED_TOOLS.len()];
    let mut i = 0;
    while i < SHARED_TOOLS.len() {
        names[i] = SHARED_TOOLS[i].0;
        i += 1;
    }
    names
};

/// Default token budget for single-budget tools.
pub const DEFAULT_BUDGET: u32 = 2_000;
/// Default token budget for `devmap_explore`.
pub const EXPLORE_DEFAULT_BUDGET: u32 = devmap_query::Budget::EXPLORE;
/// Maximum token budget accepted across all `devmap_*` tools.
pub const MAX_TOKEN_BUDGET: u32 = devmap_query::MAX_TOKEN_BUDGET;
/// Default traversal depth for graph walks.
pub const DEFAULT_DEPTH: usize = 3;
/// Maximum traversal depth accepted across graph walks.
pub const MAX_TRAVERSAL_DEPTH: usize = devmap_query::MAX_TRAVERSAL_DEPTH;
/// Default definition limit for `devmap_explore`.
pub const DEFAULT_EXPLORE_LIMIT: usize = 20;
/// Maximum definition limit accepted by `devmap_explore`.
pub const MAX_EXPLORE_LIMIT: usize = 100;
/// Maximum length (in characters) of general path/symbol/query arguments.
pub const MAX_ARG_CHARS: usize = 4_096;
/// Maximum length (in characters) of language/kind filter arguments.
pub const MAX_FILTER_CHARS: usize = 64;
/// Maximum length (in characters) of enum string arguments (`min_rung`, clone `kind`).
pub const ENUM_MAX_LEN: usize = 32;
/// Maximum length (in characters) of `devmap_preview`'s `content` argument.
pub const MAX_PREVIEW_CONTENT_CHARS: usize = 1_048_576;
/// Maximum AST node threshold accepted by `devmap_clones.min_nodes`.
pub const MAX_CLONE_MIN_NODES: usize = 1_000_000;
/// Maximum number of targets accepted by `devmap_neighbors` and `devmap_affected_tests`.
pub const MAX_NEIGHBOR_TARGETS: usize = devmap_query::MAX_NEIGHBOR_TARGETS;
/// Maximum number of path prefixes accepted by scoped queries.
pub const MAX_SCOPE_PATHS: usize = devmap_query::MAX_SCOPE_PATHS;
/// Maximum number of languages accepted by scoped queries.
pub const MAX_SCOPE_LANGUAGES: usize = devmap_query::MAX_SCOPE_LANGUAGES;
/// Maximum number of symbol kinds accepted by name queries.
pub const MAX_SCOPE_KINDS: usize = devmap_query::MAX_SCOPE_KINDS;
/// Default `min_confidence` for `devmap_ask` and `devmap_ask_evidence`.
pub const ASK_DEFAULT_MIN_CONFIDENCE: f32 = devmap_query::ASK_DEFAULT_MIN_CONFIDENCE;
/// Default `min_confidence` for `devmap_preview`.
pub const PREVIEW_CALLER_MIN_CONFIDENCE: f32 = devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE;
/// Allowed clone kinds for `devmap_clones.kind`.
pub const CLONE_KINDS: &[&str] = &["exact", "structural"];

/// Canonical command tag for a shared tool name, if it is one of [`SHARED_TOOLS`].
pub fn shared_command_for_tool(tool_name: &str) -> Option<&'static str> {
    SHARED_TOOLS
        .iter()
        .find(|(name, _)| *name == tool_name)
        .map(|(_, cmd)| *cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_12_shared_tools_have_schemas_with_strict_closed_objects() {
        assert_eq!(SHARED_TOOL_NAMES.len(), 12);
        for &name in SHARED_TOOL_NAMES {
            let schema = tool_input_schema(name)
                .unwrap_or_else(|| panic!("missing input schema for {name}"));
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            assert!(schema["properties"].is_object(), "{name}");
            if let Some(budget) = schema["properties"].get("budget") {
                assert_eq!(budget["minimum"], 1, "{name}.budget.minimum");
                assert_eq!(
                    budget["maximum"],
                    json!(MAX_TOKEN_BUDGET),
                    "{name}.budget.maximum"
                );
            }
        }
    }

    #[test]
    fn shared_tool_defaults_and_special_fields_match_contract() {
        let trace = tool_input_schema("devmap_trace").unwrap();
        assert_eq!(trace["required"], json!(["from"]));
        assert!(trace["properties"]["to"].is_object());
        assert!(trace["properties"]["min_rung"].is_object());
        assert!(trace["properties"].get("min_confidence").is_none());

        let impact = tool_input_schema("devmap_impact").unwrap();
        assert_eq!(impact["required"], json!(["target"]));
        assert_eq!(impact["properties"]["layers"]["default"], json!(false));
        assert!(impact["properties"]["min_rung"].is_object());
        assert!(impact["properties"].get("min_confidence").is_none());

        let search = tool_input_schema("devmap_search").unwrap();
        assert_eq!(search["properties"]["semantic"]["default"], json!(false));

        let clones = tool_input_schema("devmap_clones").unwrap();
        assert_eq!(
            clones["properties"]["kind"]["enum"],
            json!(["exact", "structural"])
        );
        assert_eq!(clones["properties"]["min_nodes"]["minimum"], json!(1));
        assert!(clones["properties"]["path"].is_object());

        let neighbors = tool_input_schema("devmap_neighbors").unwrap();
        assert!(neighbors["properties"]["min_rung"].is_object());

        let preview = tool_input_schema("devmap_preview").unwrap();
        assert_eq!(
            preview["properties"]["min_confidence"]["default"],
            json!(PREVIEW_CALLER_MIN_CONFIDENCE)
        );

        let ask_evidence = tool_input_schema("devmap_ask_evidence").unwrap();
        assert_eq!(
            ask_evidence["properties"]["min_confidence"]["default"],
            json!(ASK_DEFAULT_MIN_CONFIDENCE)
        );
    }

    #[test]
    fn impact_rejects_layers_and_min_rung_together() {
        assert!(validate_impact_args(true, Some("high")).is_err());
        assert!(validate_impact_args(true, None).is_ok());
        assert!(validate_impact_args(false, Some("high")).is_ok());
        assert!(validate_impact_args(false, None).is_ok());
    }

    #[test]
    fn unavailable_status_payload_contains_all_15_upstream_keys() {
        let payload = unavailable_status_payload("no index");
        let obj = payload.as_object().expect("status object");
        assert_eq!(obj.len(), STATUS_KEYS.len());
        assert_eq!(STATUS_KEYS.len(), 15);
        for key in STATUS_KEYS {
            assert!(obj.contains_key(*key), "missing key {key}");
        }
        assert_eq!(payload["is_fresh"], false);
        assert_eq!(payload["degraded_reason"], "no index");
    }
}
