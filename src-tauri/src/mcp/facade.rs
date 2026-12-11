//! Universal 3-tool MCP discovery and invocation facade.
//!
//! Advertising the full 86+ canonical tool catalog in `tools/list` consumes
//! over 200 KB (~50k tokens) on connect and grows with every new capability. By
//! default `tools/list` exposes only three constant-size meta-tools (<4 KB
//! total) backed by on-demand schema lookup (`waylode_tool_describe` and the
//! `waylode://tools/{name}/schema` resource template):
//!
//! * `waylode_catalog_search` — discover enabled canonical tools by keyword,
//!   family, or read-only hint.
//! * `waylode_tool_describe` — fetch full `inputSchema`, optional
//!   `outputSchema`, annotations, and usage guidance for one enabled tool.
//! * `waylode_tool_invoke` — execute any enabled canonical tool through
//!   [`super::handle_tool_call`], preserving all safety gates (alias
//!   canonicalization, `McpFamily` gating, schema validation, repository trust,
//!   `harness::guard_command`, budgeting, and inspector telemetry).

use serde::Deserialize;
use serde_json::{json, Value};

use super::{canonical_tool_name, catalog, suppress_devmap_tools, tool};

pub const TOOL_CATALOG_SEARCH: &str = "waylode_catalog_search";
pub const TOOL_DESCRIBE: &str = "waylode_tool_describe";
pub const TOOL_INVOKE: &str = "waylode_tool_invoke";

const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 100;
const MAX_SUMMARY_CHARS: usize = 160;

/// Returns true if `canonical_name` is one of the three facade meta-tools.
pub(crate) fn is_facade_tool(canonical_name: &str) -> bool {
    matches!(
        canonical_name,
        TOOL_CATALOG_SEARCH | TOOL_DESCRIBE | TOOL_INVOKE
    )
}

/// The three compact meta-tool definitions advertised in default `tools/list`.
///
/// Kept deliberately concise so compact JSON serialization stays well under
/// 4 KB (<1,000 tokens) regardless of how large the canonical catalog grows.
pub(crate) fn facade_tools() -> &'static [Value] {
    static FACADE: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    FACADE.get_or_init(build_facade_tools)
}

fn build_facade_tools() -> Vec<Value> {
    vec![
        tool(
            TOOL_CATALOG_SEARCH,
            "Search Waylode tool catalog",
            "Search enabled Waylode and DevMap tools by keyword, family, or read-only hint. Returns compact tool names, 1-line summaries, and schema resource URIs.",
            json!({
                "query": {
                    "type": "string",
                    "maxLength": 512,
                    "description": "Space-separated keywords matched against tool name, title, description, and family."
                },
                "family": {
                    "type": "string",
                    "maxLength": 64,
                    "description": "Optional family filter (e.g. insights, worktrees, tasks, devmap, terminal, browser, awake, core)."
                },
                "read_only": {
                    "type": "boolean",
                    "description": "Filter by readOnlyHint (true for read-only tools, false for mutating tools)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Maximum matches to return (default 20, max 100)."
                }
            }),
            &[],
            json!({
                "type": "object",
                "properties": {
                    "tools": { "type": "array" },
                    "total": { "type": "integer", "minimum": 0 },
                    "returned": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" }
                },
                "required": ["tools", "total", "returned", "truncated"]
            }),
        ),
        tool(
            TOOL_DESCRIBE,
            "Describe a Waylode tool schema",
            "Return the full inputSchema, optional outputSchema, annotations, and usage guidance for one enabled canonical tool. Same document as resource waylode://tools/{name}/schema.",
            json!({
                "tool_name": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "description": "Canonical tool name (e.g. waylode_insights or devmap_search)."
                }
            }),
            &["tool_name"],
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "families": { "type": "array", "items": { "type": "string" } },
                    "inputSchema": { "type": "object" },
                    "outputSchema": { "type": "object" },
                    "annotations": { "type": "object" },
                    "schema_uri": { "type": "string" },
                    "usage": { "type": "string" }
                },
                "required": ["name", "title", "description", "families", "inputSchema", "annotations", "schema_uri", "usage"]
            }),
        ),
        json!({
            "name": TOOL_INVOKE,
            "title": "Invoke a Waylode tool",
            "description": "Execute any enabled canonical Waylode or DevMap tool by name with a JSON arguments object. WARNING: mixed mutability — this facade can invoke both read-only and destructive/mutating tools (enforcing repository trust, McpFamily, schema, and harness gates). Inspect the target schema via waylode_tool_describe or waylode://tools/{name}/schema first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool_name": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "Canonical tool name to invoke."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "JSON arguments object matching the target tool's inputSchema (defaults to {})."
                    }
                },
                "required": ["tool_name"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": true
            }
        }),
    ]
}

/// Returns whether a canonical tool in [`catalog`] is currently enabled and
/// visible (neither suppressed by `WAYLODE_MCP_NO_DEVMAP` nor disabled by
/// `McpFamily` in `tools.json`).
pub(crate) fn is_canonical_tool_enabled(canonical_name: &str) -> bool {
    if suppress_devmap_tools() && super::devmap_parity::TOOL_NAMES.contains(&canonical_name) {
        return false;
    }
    crate::tool_config::mcp_tool_refusal(canonical_name).is_none()
}

/// All currently enabled canonical tool names in stable catalog order.
pub(crate) fn enabled_canonical_tool_names() -> Vec<String> {
    catalog()
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .filter(|name| is_canonical_tool_enabled(name))
        .map(str::to_owned)
        .collect()
}

/// Builds the full schema document for one enabled canonical tool.
///
/// Shared by `waylode_tool_describe` and `resources::read` for
/// `waylode://tools/{name}/schema`. Refuses disabled or unknown tools with a
/// structured error without leaking disabled tool definitions.
pub(crate) fn tool_schema_document(requested: &str) -> Result<Value, String> {
    let canonical = canonical_tool_name(requested);
    let name = canonical.as_ref();
    if let Some(refusal) = crate::tool_config::mcp_tool_refusal(name) {
        return Err(refusal);
    }
    if suppress_devmap_tools() && super::devmap_parity::TOOL_NAMES.contains(&name) {
        return Err(format!(
            "Tool '{name}' is unavailable while {} is enabled.",
            super::NO_DEVMAP_ENV
        ));
    }
    let Some(entry) = catalog().iter().find(|t| t["name"] == name) else {
        return Err(format!("Unknown tool: {requested}"));
    };
    let families = crate::tool_config::mcp_tool_family_keys(name);
    let schema_uri = format!("{}tools/{name}/schema", super::uri::SCHEME);
    let mut doc = json!({
        "name": entry["name"],
        "title": entry["title"],
        "description": entry["description"],
        "families": families,
        "inputSchema": entry["inputSchema"],
        "annotations": entry["annotations"],
        "schema_uri": schema_uri,
        "usage": format!(
            "Invoke via {TOOL_INVOKE} with {{\"tool_name\": \"{name}\", \"arguments\": {{...}}}}."
        ),
    });
    if let Some(output_schema) = entry.get("outputSchema") {
        doc["outputSchema"] = output_schema.clone();
    }
    Ok(doc)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogSearchArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    read_only: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolDescribeArgs {
    tool_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolInvokeArgs {
    tool_name: String,
    #[serde(default)]
    arguments: Option<Value>,
}

/// Extracts a concise 1-line summary from a tool's full description.
fn one_line_summary(description: &str) -> String {
    let trimmed = description.trim();
    let first_sentence = trimmed
        .find(". ")
        .map(|idx| &trimmed[..=idx])
        .unwrap_or(trimmed);
    let single_line = first_sentence
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if single_line.chars().count() <= MAX_SUMMARY_CHARS {
        return single_line;
    }
    let mut out: String = single_line
        .chars()
        .take(MAX_SUMMARY_CHARS.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

/// Scores a tool against whitespace-separated lowercase query tokens.
/// Returns `None` if any token fails to match (AND semantics), or `Some(score)`
/// where higher scores rank exact/name/title hits above description hits.
fn match_score(
    name: &str,
    title: &str,
    description: &str,
    families: &[&str],
    tokens: &[String],
) -> Option<u32> {
    if tokens.is_empty() {
        return Some(0);
    }
    let name_lc = name.to_ascii_lowercase();
    let title_lc = title.to_ascii_lowercase();
    let desc_lc = description.to_ascii_lowercase();
    let fam_lc = families.join(" ").to_ascii_lowercase();

    let mut score = 0u32;
    for token in tokens {
        let mut token_best = 0u32;
        if name_lc == *token {
            token_best = token_best.max(100);
        } else if name_lc.contains(token.as_str()) {
            token_best = token_best.max(40);
        }
        if title_lc.contains(token.as_str()) {
            token_best = token_best.max(25);
        }
        if fam_lc.contains(token.as_str()) {
            token_best = token_best.max(15);
        }
        if desc_lc.contains(token.as_str()) {
            token_best = token_best.max(10);
        }
        if token_best == 0 {
            return None;
        }
        score = score.saturating_add(token_best);
    }
    Some(score)
}

fn handle_catalog_search(arguments: &Value) -> Result<Value, String> {
    let args: CatalogSearchArgs = serde_json::from_value(arguments.clone())
        .map_err(|e| format!("invalid arguments for {TOOL_CATALOG_SEARCH}: {e}"))?;
    let limit = args
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let family_filter = args
        .family
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let tokens: Vec<String> = args
        .query
        .as_deref()
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();

    let mut scored: Vec<(u32, usize, Value)> = Vec::new();
    for (idx, entry) in catalog().iter().enumerate() {
        let Some(name) = entry["name"].as_str() else {
            continue;
        };
        if !is_canonical_tool_enabled(name) {
            continue;
        }
        let read_only = entry["annotations"]["readOnlyHint"] == true;
        if let Some(want_ro) = args.read_only {
            if read_only != want_ro {
                continue;
            }
        }
        let families = crate::tool_config::mcp_tool_family_keys(name);
        if let Some(ref want_family) = family_filter {
            let matches_family = families.iter().any(|f| f.eq_ignore_ascii_case(want_family))
                || (want_family == "ungated" && families.contains(&"core"));
            if !matches_family {
                continue;
            }
        }
        let title = entry["title"].as_str().unwrap_or_default();
        let description = entry["description"].as_str().unwrap_or_default();
        let Some(score) = match_score(name, title, description, &families, &tokens) else {
            continue;
        };
        scored.push((
            score,
            idx,
            json!({
                "name": name,
                "title": title,
                "summary": one_line_summary(description),
                "read_only": read_only,
                "families": families,
                "schema_uri": format!("{}tools/{name}/schema", super::uri::SCHEME),
            }),
        ));
    }

    // Sort by descending relevance score, preserving stable catalog order on ties.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let total = scored.len();
    let truncated = total > limit;
    let items: Vec<Value> = scored
        .into_iter()
        .take(limit)
        .map(|(_, _, item)| item)
        .collect();
    let returned = items.len();
    Ok(json!({
        "tools": items,
        "total": total,
        "returned": returned,
        "truncated": truncated,
    }))
}

fn handle_tool_describe(arguments: &Value) -> Result<Value, String> {
    let args: ToolDescribeArgs = serde_json::from_value(arguments.clone())
        .map_err(|e| format!("invalid arguments for {TOOL_DESCRIBE}: {e}"))?;
    tool_schema_document(&args.tool_name)
}

fn handle_tool_invoke(arguments: &Value) -> Result<Value, String> {
    let args: ToolInvokeArgs = serde_json::from_value(arguments.clone())
        .map_err(|e| format!("invalid arguments for {TOOL_INVOKE}: {e}"))?;
    let canonical = canonical_tool_name(&args.tool_name);
    if is_facade_tool(canonical.as_ref()) {
        return Err(format!(
            "invalid arguments for {TOOL_INVOKE}: cannot invoke facade meta-tool '{}' recursively; call it directly.",
            args.tool_name
        ));
    }
    if suppress_devmap_tools() && super::devmap_parity::TOOL_NAMES.contains(&canonical.as_ref()) {
        return Err(format!(
            "Tool '{}' is unavailable while {} is enabled.",
            canonical,
            super::NO_DEVMAP_ENV
        ));
    }
    let inner_args = args.arguments.unwrap_or_else(|| json!({}));
    super::handle_tool_call(&args.tool_name, &inner_args)
}

/// Dispatches the three facade meta-tools from [`super::handle_tool_call`].
/// Returns `None` for any non-facade tool name.
pub(crate) fn try_handle(name: &str, arguments: &Value) -> Option<Result<Value, String>> {
    match name {
        TOOL_CATALOG_SEARCH => Some(handle_catalog_search(arguments)),
        TOOL_DESCRIBE => Some(handle_tool_describe(arguments)),
        TOOL_INVOKE => Some(handle_tool_invoke(arguments)),
        _ => None,
    }
}

/// Resolves the `(tool_name, repo_path)` pair that inspector telemetry should
/// record for a `tools/call` invocation.
///
/// When called through `waylode_tool_invoke`, records the underlying canonical
/// tool name and its `repo_path` argument so per-tool inspector stats and logs
/// remain faithful in facade mode.
pub(crate) fn resolve_telemetry_target(name: &str, arguments: &Value) -> (String, Option<String>) {
    let canonical = canonical_tool_name(name);
    if canonical.as_ref() == TOOL_INVOKE {
        if let Some(inner_name) = arguments
            .get("tool_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let inner_canonical = canonical_tool_name(inner_name).into_owned();
            let repo_path = arguments
                .get("arguments")
                .and_then(|a| a.get("repo_path"))
                .and_then(Value::as_str)
                .map(str::to_string);
            return (inner_canonical, repo_path);
        }
    }
    let repo_path = arguments
        .get("repo_path")
        .and_then(Value::as_str)
        .map(str::to_string);
    (name.to_string(), repo_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{
        self, listed_tools, process_request, Era, JsonRpcRequest, FLAT_TOOLS_ENV,
        LEGACY_FLAT_TOOLS_ENV, PROTOCOL_VERSION,
    };

    fn modern_req(method: &str, params: Value) -> Value {
        let mut p = params;
        p["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        let mut era = Era::Unknown;
        let resp = process_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: method.into(),
                params: p,
            },
            &mut era,
        )
        .expect("answered");
        serde_json::to_value(resp).expect("serializes")
    }

    #[test]
    fn default_tools_list_is_three_facade_tools_under_4kb() {
        let serial = crate::test_support::env::env_serial();
        let _off = crate::test_support::env::bind_env(&serial)
            .remove(FLAT_TOOLS_ENV)
            .remove(LEGACY_FLAT_TOOLS_ENV);
        mcp::set_legacy_flat_tools(false);

        let listed = listed_tools();
        let names: Vec<&str> = listed.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec![TOOL_CATALOG_SEARCH, TOOL_DESCRIBE, TOOL_INVOKE]);
        let compact = serde_json::to_string(&listed).expect("serialize");
        assert!(
            compact.len() < 4096,
            "default facade tools/list is {} bytes, must be < 4096",
            compact.len()
        );
        let resp = modern_req("tools/list", json!({}));
        let resp_bytes = serde_json::to_string(&resp["result"])
            .expect("serialize")
            .len();
        assert!(
            resp_bytes < 4096,
            "full tools/list result is {} bytes, must be < 4096",
            resp_bytes
        );

        // waylode_tool_invoke must not claim readOnlyHint: true and must warn about mixed mutability.
        let invoke = &listed[2];
        assert_eq!(invoke["annotations"]["readOnlyHint"], false);
        assert_eq!(invoke["annotations"]["destructiveHint"], true);
        let desc = invoke["description"].as_str().unwrap().to_ascii_lowercase();
        assert!(
            desc.contains("mixed mutability") || desc.contains("destructive"),
            "invoke description must warn about mixed mutability: {desc}"
        );
    }

    #[test]
    fn catalog_search_matches_keywords_and_excludes_disabled_families() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        // Disable worktrees; awake is off by default.
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"worktrees":false}}"#)
            .expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);

        // Worktrees disabled => waylode_worktree_merge must not appear.
        let wt = handle_catalog_search(&json!({ "query": "worktree merge" })).expect("search");
        let wt_names: Vec<&str> = wt["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            !wt_names.contains(&"waylode_worktree_merge"),
            "disabled worktrees tool leaked: {wt_names:?}"
        );

        // Awake disabled by default => waylode_awake_session must not appear.
        let awake = handle_catalog_search(&json!({ "family": "awake" })).expect("search");
        assert_eq!(awake["total"], 0, "disabled awake family leaked: {awake}");

        // Re-enable worktrees and verify "worktree merge" finds waylode_worktree_merge.
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"worktrees":true}}"#)
            .expect("write tools.json");
        crate::tool_config::invalidate_cache();
        let wt_on = handle_catalog_search(&json!({ "query": "worktree merge" })).expect("search");
        let wt_on_names: Vec<&str> = wt_on["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            wt_on_names.contains(&"waylode_worktree_merge"),
            "expected waylode_worktree_merge: {wt_on_names:?}"
        );
    }

    #[test]
    fn tool_describe_returns_canonical_schema_and_refuses_unknown_or_disabled() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1}"#).expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);

        let desc = handle_tool_describe(&json!({ "tool_name": "waylode_insights" }))
            .expect("describe waylode_insights");
        assert_eq!(desc["name"], "waylode_insights");
        assert_eq!(
            desc["schema_uri"],
            "waylode://tools/waylode_insights/schema"
        );
        assert!(desc["inputSchema"]["properties"]["repo_path"].is_object());
        assert!(desc["outputSchema"].is_object());

        // Disabled awake family tool must be refused without leaking schema.
        let disabled = handle_tool_describe(&json!({ "tool_name": "waylode_awake_session" }))
            .expect_err("disabled tool must error");
        assert!(disabled.contains("awake"), "{disabled}");

        // Unknown tool must error.
        let unknown = handle_tool_describe(&json!({ "tool_name": "waylode_no_such_tool" }))
            .expect_err("unknown tool must error");
        assert!(unknown.contains("Unknown tool"), "{unknown}");
    }

    #[test]
    fn tool_invoke_delegates_enforces_gates_and_blocks_recursion() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1}"#).expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);

        // Invoking a real read-only tool works and returns budgeted result.
        let ok_resp = modern_req(
            "tools/call",
            json!({
                "name": TOOL_INVOKE,
                "arguments": {
                    "tool_name": "waylode_host_load",
                    "arguments": {}
                }
            }),
        );
        assert_eq!(ok_resp["result"]["isError"], false, "{ok_resp}");
        assert!(ok_resp["result"]["structuredContent"].is_object());

        // Invoking a disabled McpFamily tool is refused.
        let refused_resp = modern_req(
            "tools/call",
            json!({
                "name": TOOL_INVOKE,
                "arguments": {
                    "tool_name": "waylode_awake_session",
                    "arguments": { "action": "start" }
                }
            }),
        );
        assert_eq!(refused_resp["result"]["isError"], true, "{refused_resp}");
        let msg = refused_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(msg.contains("awake"), "{msg}");

        // Recursive invocation of waylode_tool_invoke is refused.
        let recur = modern_req(
            "tools/call",
            json!({
                "name": TOOL_INVOKE,
                "arguments": {
                    "tool_name": TOOL_INVOKE,
                    "arguments": { "tool_name": "waylode_host_load" }
                }
            }),
        );
        assert_eq!(recur["result"]["isError"], true, "{recur}");

        // Inspector telemetry recorded the resolved underlying tool name.
        let snap = crate::mcp::inspector::McpCallInspector::global().snapshot(None, Some(20));
        assert!(
            snap.entries
                .iter()
                .any(|e| e.tool_name == "waylode_host_load"),
            "inspector should record resolved canonical tool name: {:?}",
            snap.entries
        );
    }

    #[test]
    fn flat_tools_mode_restores_canonical_tools_and_excludes_disabled_families() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"browser":false}}"#)
            .expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .set(FLAT_TOOLS_ENV, "1")
            .invalidating(crate::tool_config::invalidate_cache);

        let listed = listed_tools();
        let names: Vec<&str> = listed.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"waylode_insights"), "{names:?}");
        assert!(
            !names.contains(&"waylode_browser_open"),
            "disabled browser family must be excluded in flat mode"
        );
        assert!(
            !names.contains(&"waylode_awake_session"),
            "default-off awake family must be excluded in flat mode"
        );
    }

    #[test]
    fn discover_instructions_are_concise_and_exclude_disabled_families() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"worktrees":false}}"#)
            .expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .remove(FLAT_TOOLS_ENV)
            .remove(LEGACY_FLAT_TOOLS_ENV)
            .invalidating(crate::tool_config::invalidate_cache);
        mcp::set_legacy_flat_tools(false);

        let resp = modern_req("server/discover", json!({}));
        let instructions = resp["result"]["instructions"]
            .as_str()
            .expect("instructions string");
        assert!(
            instructions.len() < 1024,
            "instructions should be concise, got {} bytes: {instructions}",
            instructions.len()
        );
        assert!(instructions.contains(TOOL_CATALOG_SEARCH), "{instructions}");
        assert!(instructions.contains(TOOL_DESCRIBE), "{instructions}");
        assert!(instructions.contains(TOOL_INVOKE), "{instructions}");
        assert!(
            !instructions.contains("worktrees"),
            "disabled worktrees family must not appear in instructions: {instructions}"
        );
        assert!(
            !instructions.contains("awake"),
            "disabled awake family must not appear in instructions: {instructions}"
        );
    }
}
