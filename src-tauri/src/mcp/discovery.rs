//! Lean, progressive tool discovery for `waylode-mcp`.
//!
//! Dumping all 86+ full JSON schemas on every `tools/list` call costs >200 KB of
//! context tokens before an IDE workbench or external agent has run a single
//! step. This module provides:
//!
//! 1. **Canonical categories** covering every advertised tool (pinned by test so
//!    a newly added tool cannot be left unclassified).
//! 2. **Progressive discovery mode** (`WAYLODE_MCP_DISCOVERY_MODE=progressive` or
//!    per-request `tools/list` `mode: "progressive"`), which exposes only the
//!    compact bootstrap set (`waylode_insights`, `waylode_tool_catalog`,
//!    `waylode_tool_schema`) in `tools/list` while `tools/call` still dispatches
//!    and validates every tool in the full catalog.
//! 3. **Filtered & summarized `tools/list`** (`category`, `query`, `detail: "summary"`)
//!    so clients can load lightweight summaries without full `inputSchema` /
//!    `outputSchema` payloads.
//! 4. **On-demand discovery tools** (`waylode_tool_catalog` and
//!    `waylode_tool_schema`) and the `waylode://server/categories` resource.

use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Opt-in environment flag selecting `tools/list` discovery mode:
/// - `full` (default): backward-compatible full tool catalog.
/// - `progressive` / `lean`: return only [`BOOTSTRAP_TOOLS`] on unfiltered
///   `tools/list` so external agents and IDE workbenches avoid context-window bloat.
pub const DISCOVERY_MODE_ENV: &str = "WAYLODE_MCP_DISCOVERY_MODE";
/// Legacy spelling for [`DISCOVERY_MODE_ENV`].
pub const LEGACY_DISCOVERY_MODE_ENV: &str = "GITPULSE_MCP_DISCOVERY_MODE";

/// Minimal tool set advertised by an unfiltered `tools/list` in progressive mode.
/// `waylode_insights` stays first to match Waylode's session-start guidance.
pub const BOOTSTRAP_TOOLS: &[&str] = &[
    "waylode_insights",
    "waylode_tool_catalog",
    "waylode_tool_schema",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryMode {
    Full,
    Progressive,
}

impl DiscoveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Progressive => "progressive",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "" => Some(Self::Full),
            "progressive" | "lean" => Some(Self::Progressive),
            _ => None,
        }
    }
}

pub fn discovery_mode() -> DiscoveryMode {
    match crate::env_compat::var_compat(DISCOVERY_MODE_ENV, LEGACY_DISCOVERY_MODE_ENV) {
        Some(raw) => DiscoveryMode::parse(&raw).unwrap_or(DiscoveryMode::Full),
        None => DiscoveryMode::Full,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CategoryMeta {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
}

/// Ordered category index for progressive discovery.
pub const CATEGORIES: &[CategoryMeta] = &[
    CategoryMeta {
        id: "discovery",
        title: "Tool discovery",
        description: "Browse Waylode tool categories/summaries and load full input/output schemas on demand.",
    },
    CategoryMeta {
        id: "insights",
        title: "Repository insights",
        description: "Worktree snapshots, uncommitted changes, collision risk, merge conflicts, provenance, ledger, and turn checkpoints.",
    },
    CategoryMeta {
        id: "a2a",
        title: "Agent-to-agent (A2A)",
        description: "Peer registration, discovery, direct/provider/split/broadcast messaging, structured handoffs, verified results, and claim transfers.",
    },
    CategoryMeta {
        id: "inbox",
        title: "Structured asks (Inbox)",
        description: "Durable question/answer threads persisted on the repository inbox.",
    },
    CategoryMeta {
        id: "worktrees",
        title: "Worktrees, lanes & landing",
        description: "Zero-copy worktree lifecycle, lane claims, collision radar, stacks, checkpoints, and proposal landing.",
    },
    CategoryMeta {
        id: "tasks",
        title: "Task board",
        description: "Local-first task board creation, listing, completion, merging, and worktree/lease views.",
    },
    CategoryMeta {
        id: "codeintel",
        title: "Code intelligence & DevMap",
        description: "Symbol search, dependencies, impact, blast radius, callers/callees, affected tests, clones, and previews.",
    },
    CategoryMeta {
        id: "terminal",
        title: "Hosted terminals & sessions",
        description: "Spawn, read, wait, drive, and tear down Waylode-hosted child terminal sessions and agent kickoffs.",
    },
    CategoryMeta {
        id: "browser",
        title: "Loopback browser",
        description: "Open loopback URLs inside a trusted repository's dock browser.",
    },
    CategoryMeta {
        id: "system",
        title: "Host status & posture",
        description: "Repository status, live agent sessions, host memory/CPU load, and Keep Awake posture.",
    },
];

pub fn is_valid_category(id: &str) -> bool {
    CATEGORIES.iter().any(|c| c.id == id)
}

pub fn category_ids() -> Vec<&'static str> {
    CATEGORIES.iter().map(|c| c.id).collect()
}

/// Maps any canonical tool name (or legacy `gitpulse_*` alias) to its progressive
/// discovery category.
pub fn category_for_tool(name: &str) -> Option<&'static str> {
    let canonical = super::canonical_tool_name(name);
    let n = canonical.as_ref();
    if matches!(n, "waylode_tool_catalog" | "waylode_tool_schema") {
        return Some("discovery");
    }
    if n.starts_with("waylode_agent_") || n == "waylode_claim_transfer" {
        return Some("a2a");
    }
    if n.starts_with("waylode_inbox_") {
        return Some("inbox");
    }
    if n.starts_with("waylode_worktree_")
        || matches!(
            n,
            "waylode_land_proposals"
                | "waylode_stack_restack"
                | "waylode_stack_info"
                | "waylode_checkpoint_restore"
        )
    {
        return Some("worktrees");
    }
    if n.starts_with("waylode_codeintel_") || n.starts_with("devmap_") {
        return Some("codeintel");
    }
    if n.starts_with("waylode_terminal_")
        || matches!(n, "waylode_kickoff_agent" | "waylode_session_teardown")
    {
        return Some("terminal");
    }
    if n.starts_with("waylode_browser_") {
        return Some("browser");
    }
    if matches!(
        n,
        "waylode_task_view"
            | "waylode_add_task"
            | "waylode_import_tasks"
            | "waylode_list_tasks"
            | "waylode_get_task"
            | "waylode_complete_task"
            | "waylode_delete_task"
            | "waylode_merge_tasks"
    ) {
        return Some("tasks");
    }
    if matches!(
        n,
        "waylode_insights"
            | "waylode_active_changes"
            | "waylode_collision_risk"
            | "waylode_merge_conflicts"
            | "waylode_change_context"
            | "waylode_provenance"
            | "waylode_ledger_events"
            | "waylode_campaign_audit"
            | "waylode_landed"
            | "waylode_turn_checkpoints"
    ) {
        return Some("insights");
    }
    if matches!(
        n,
        "waylode_status"
            | "waylode_sessions"
            | "waylode_host_load"
            | "waylode_awake_status"
            | "waylode_awake_session"
    ) {
        return Some("system");
    }
    None
}

/// First concise sentence or line of a tool's description, capped at 200 chars.
fn concise_summary(description: &str) -> String {
    let first_line = description.lines().next().unwrap_or("").trim();
    let sentence = match first_line.find(". ") {
        Some(idx) => &first_line[..=idx],
        None => first_line,
    };
    const MAX_CHARS: usize = 200;
    if sentence.chars().count() <= MAX_CHARS {
        sentence.to_string()
    } else {
        let mut out: String = sentence.chars().take(MAX_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Compact `tools/list` entry for `detail: "summary"`: strips heavy
/// `inputSchema.properties` and `outputSchema` to prevent context-window bloat.
pub fn summarize_tool_entry(tool: &Value) -> Value {
    let name = tool["name"].as_str().unwrap_or("");
    let category = category_for_tool(name).unwrap_or("system");
    let description = concise_summary(tool["description"].as_str().unwrap_or(""));
    let mut entry = json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object" },
        "_meta": {
            "waylode/category": category,
            "waylode/schemaAvailableVia": "waylode_tool_schema"
        }
    });
    if let Some(title) = tool.get("title") {
        entry["title"] = title.clone();
    }
    if let Some(annotations) = tool.get("annotations") {
        entry["annotations"] = annotations.clone();
    }
    entry
}

fn tool_matches_query(tool: &Value, category: &str, needle: &str) -> bool {
    let name = tool["name"].as_str().unwrap_or("");
    let title = tool["title"].as_str().unwrap_or("");
    let desc = tool["description"].as_str().unwrap_or("");
    name.to_ascii_lowercase().contains(needle)
        || title.to_ascii_lowercase().contains(needle)
        || desc.to_ascii_lowercase().contains(needle)
        || category.to_ascii_lowercase().contains(needle)
}

fn optional_str_param<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("Invalid params: {key} must be a string")),
    }
}

/// Resolves the tool list for a JSON-RPC `tools/list` call, honoring
/// `WAYLODE_MCP_DISCOVERY_MODE` and optional per-request `mode`, `category`,
/// `query`, and `detail` parameters.
///
/// When called with no filter parameters in default `full` mode, returns the
/// exact unmodified `super::tools()` catalog for 100% backward compatibility.
pub fn list_tools_for_request(params: &Value) -> Result<Vec<Value>, String> {
    let mode_param = optional_str_param(params, "mode")?;
    let category_param = optional_str_param(params, "category")?
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query_param = optional_str_param(params, "query")?
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let detail_param = optional_str_param(params, "detail")?
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mode = match mode_param {
        Some(raw) => DiscoveryMode::parse(raw).ok_or_else(|| {
            format!("Invalid params: mode must be 'full' or 'progressive', got {raw:?}")
        })?,
        None => discovery_mode(),
    };

    let summary_only = match detail_param {
        None | Some("full") => false,
        Some("summary") => true,
        Some(other) => {
            return Err(format!(
                "Invalid params: detail must be 'full' or 'summary', got {other:?}"
            ));
        }
    };

    if let Some(cat) = category_param {
        if !is_valid_category(cat) {
            return Err(format!(
                "Invalid params: unknown category {cat:?}; valid categories: [{}]",
                category_ids().join(", ")
            ));
        }
    }

    let all = super::tools();

    // Fast path: default full mode with no filters returns the exact catalog.
    if mode == DiscoveryMode::Full
        && category_param.is_none()
        && query_param.is_none()
        && !summary_only
    {
        return Ok(all);
    }

    let needle = query_param.map(|q| q.to_ascii_lowercase());
    let progressive_bootstrap =
        mode == DiscoveryMode::Progressive && category_param.is_none() && needle.is_none();

    let mut out = Vec::new();
    for tool in all {
        let name = tool["name"].as_str().unwrap_or("");
        if progressive_bootstrap {
            let canonical = super::canonical_tool_name(name);
            if !BOOTSTRAP_TOOLS.contains(&canonical.as_ref()) {
                continue;
            }
        }
        let cat = category_for_tool(name).unwrap_or("system");
        if let Some(wanted_cat) = category_param {
            if cat != wanted_cat {
                continue;
            }
        }
        if let Some(ref q) = needle {
            if !tool_matches_query(&tool, cat, q) {
                continue;
            }
        }
        if summary_only {
            out.push(summarize_tool_entry(&tool));
        } else {
            out.push(tool);
        }
    }
    Ok(out)
}

/// Compact category index document (used by `waylode://server/categories` and
/// unfiltered `waylode_tool_catalog`).
pub fn categories_document() -> Value {
    let all = super::tools();
    let mut grouped: BTreeMap<&'static str, (usize, usize, Vec<String>)> = BTreeMap::new();
    for tool in &all {
        let name = tool["name"].as_str().unwrap_or("");
        let cat = category_for_tool(name).unwrap_or("system");
        let is_read = tool["annotations"]["readOnlyHint"] == true;
        let entry = grouped.entry(cat).or_insert_with(|| (0, 0, Vec::new()));
        if is_read {
            entry.0 += 1;
        } else {
            entry.1 += 1;
        }
        entry.2.push(name.to_string());
    }

    let categories: Vec<Value> = CATEGORIES
        .iter()
        .filter_map(|meta| {
            let (read_count, write_count, names) = grouped.remove(meta.id)?;
            Some(json!({
                "id": meta.id,
                "title": meta.title,
                "description": meta.description,
                "tool_count": names.len(),
                "read_count": read_count,
                "write_count": write_count,
                "tools": names,
            }))
        })
        .collect();

    json!({
        "ok": true,
        "discovery_mode": discovery_mode().as_str(),
        "total_tools": all.len(),
        "categories": categories,
        "hint": "Call waylode_tool_catalog with category or query for one-line tool summaries, and waylode_tool_schema with names: [...] to load full JSON schemas on demand.",
    })
}

fn compact_tool_summary(tool: &Value) -> Value {
    let name = tool["name"].as_str().unwrap_or("");
    let category = category_for_tool(name).unwrap_or("system");
    let read_only = tool["annotations"]["readOnlyHint"] == true;
    let destructive = tool["annotations"]["destructiveHint"] == true;
    let required_args: Vec<&str> = tool["inputSchema"]["required"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    json!({
        "name": name,
        "category": category,
        "title": tool["title"].as_str().unwrap_or(name),
        "summary": concise_summary(tool["description"].as_str().unwrap_or("")),
        "read_only": read_only,
        "destructive": destructive,
        "required_args": required_args,
    })
}

pub(crate) fn handle_tool_catalog(a: super::ToolCatalogArgs) -> Result<Value, String> {
    let category = a
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query = a.query.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let access = a
        .access
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all");

    if let Some(cat) = category {
        if !is_valid_category(cat) {
            return Err(format!(
                "unknown category {cat:?}; valid categories: [{}]",
                category_ids().join(", ")
            ));
        }
    }

    let include_tools = a
        .include_tools
        .unwrap_or(category.is_some() || query.is_some() || access != "all");

    if !include_tools {
        return Ok(categories_document());
    }

    let needle = query.map(|q| q.to_ascii_lowercase());
    let all = super::tools();
    let mut matched = Vec::new();
    for tool in &all {
        let name = tool["name"].as_str().unwrap_or("");
        let cat = category_for_tool(name).unwrap_or("system");
        if let Some(wanted) = category {
            if cat != wanted {
                continue;
            }
        }
        let is_read = tool["annotations"]["readOnlyHint"] == true;
        match access {
            "all" => {}
            "read" if !is_read => continue,
            "write" if is_read => continue,
            "read" | "write" => {}
            other => {
                return Err(format!(
                    "invalid access filter {other:?}; expected 'all', 'read', or 'write'"
                ));
            }
        }
        if let Some(ref q) = needle {
            if !tool_matches_query(tool, cat, q) {
                continue;
            }
        }
        matched.push(compact_tool_summary(tool));
    }

    Ok(json!({
        "ok": true,
        "discovery_mode": discovery_mode().as_str(),
        "total_tools": all.len(),
        "matched_count": matched.len(),
        "category": category,
        "query": query,
        "access": access,
        "tools": matched,
        "hint": "Call waylode_tool_schema with names: [...] to load full inputSchema for only the tools you need.",
    }))
}

pub(crate) fn handle_tool_schema(a: super::ToolSchemaArgs) -> Result<Value, String> {
    let include_output_schema = a.include_output_schema.unwrap_or(false);
    let all = super::catalog();
    let mut found = Vec::new();
    let mut missing = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for raw in &a.names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canonical = super::canonical_tool_name(trimmed);
        if !seen.insert(canonical.as_ref().to_string()) {
            continue;
        }
        if let Some(entry) = all.iter().find(|t| t["name"] == canonical.as_ref()) {
            let cat = category_for_tool(canonical.as_ref()).unwrap_or("system");
            let mut item = json!({
                "name": entry["name"],
                "requested_name": trimmed,
                "category": cat,
                "title": entry["title"],
                "description": entry["description"],
                "annotations": entry["annotations"],
                "inputSchema": entry["inputSchema"],
            });
            if include_output_schema {
                if let Some(output_schema) = entry.get("outputSchema") {
                    item["outputSchema"] = output_schema.clone();
                }
            }
            found.push(item);
        } else {
            missing.push(trimmed.to_string());
        }
    }

    Ok(json!({
        "ok": true,
        "count": found.len(),
        "tools": found,
        "missing": missing,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_tool_has_a_valid_category() {
        let mut uncategorized = Vec::new();
        for tool in super::super::catalog() {
            let name = tool["name"].as_str().unwrap();
            match category_for_tool(name) {
                Some(cat) => assert!(
                    is_valid_category(cat),
                    "{name} mapped to unknown category {cat:?}"
                ),
                None => uncategorized.push(name.to_string()),
            }
        }
        assert!(
            uncategorized.is_empty(),
            "tools missing progressive discovery category: {uncategorized:?}"
        );
    }

    #[test]
    fn progressive_mode_dramatically_shrinks_tools_list() {
        let full = list_tools_for_request(&json!({ "mode": "full" })).unwrap();
        let lean = list_tools_for_request(&json!({ "mode": "progressive" })).unwrap();
        let full_bytes = serde_json::to_vec(&full).unwrap().len();
        let lean_bytes = serde_json::to_vec(&lean).unwrap().len();

        assert_eq!(lean.len(), BOOTSTRAP_TOOLS.len());
        assert_eq!(lean[0]["name"], "waylode_insights");
        assert!(
            lean_bytes * 10 < full_bytes,
            "progressive mode ({lean_bytes} B) should be >90% smaller than full ({full_bytes} B)"
        );
    }

    #[test]
    fn tools_list_supports_category_query_and_summary_detail() {
        let a2a = list_tools_for_request(&json!({ "category": "a2a", "detail": "summary" }))
            .expect("a2a summary");
        assert!(!a2a.is_empty());
        for t in &a2a {
            assert_eq!(t["_meta"]["waylode/category"], "a2a");
            assert_eq!(t["inputSchema"], json!({ "type": "object" }));
            assert!(t.get("outputSchema").is_none());
        }

        let queried =
            list_tools_for_request(&json!({ "query": "handoff", "detail": "summary" })).unwrap();
        assert!(queried.iter().any(|t| t["name"] == "waylode_agent_handoff"));

        assert!(list_tools_for_request(&json!({ "category": "nope" })).is_err());
        assert!(list_tools_for_request(&json!({ "detail": "invalid" })).is_err());
        assert!(list_tools_for_request(&json!({ "mode": "invalid" })).is_err());
    }

    #[test]
    fn tool_catalog_and_schema_handlers_roundtrip() {
        let index = handle_tool_catalog(super::super::ToolCatalogArgs {
            category: None,
            query: None,
            access: None,
            include_tools: None,
        })
        .expect("category index");
        assert_eq!(index["ok"], true);
        let categories = index["categories"].as_array().unwrap();
        assert!(categories.len() >= 8);
        let index_bytes = serde_json::to_vec(&index).unwrap().len();
        let full_bytes = serde_json::to_vec(&super::super::tools()).unwrap().len();
        assert!(
            index_bytes * 10 < full_bytes,
            "category index ({index_bytes} B) should be >90% smaller than full catalog ({full_bytes} B)"
        );

        let a2a = handle_tool_catalog(super::super::ToolCatalogArgs {
            category: Some("a2a".into()),
            query: None,
            access: Some("read".into()),
            include_tools: None,
        })
        .expect("a2a read tools");
        let a2a_tools = a2a["tools"].as_array().unwrap();
        assert!(a2a_tools.iter().all(|t| t["read_only"] == true));
        assert!(a2a_tools.iter().any(|t| t["name"] == "waylode_agent_peers"));

        let schema = handle_tool_schema(super::super::ToolSchemaArgs {
            names: vec![
                "waylode_agent_send".into(),
                "gitpulse_status".into(),
                "waylode_nonexistent".into(),
            ],
            include_output_schema: Some(false),
        })
        .expect("tool schema");
        assert_eq!(schema["count"], 2);
        let tools = schema["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "waylode_agent_send");
        assert!(tools[0]["inputSchema"]["properties"]["to_peer"].is_object());
        assert!(tools[0].get("outputSchema").is_none());
        assert_eq!(tools[1]["name"], "waylode_status");
        assert_eq!(tools[1]["requested_name"], "gitpulse_status");
        assert_eq!(schema["missing"], json!(["waylode_nonexistent"]));
    }
}
