//! Dynamic meta-tool gateway with session-scoped on-demand tool loading.
//!
//! Instead of advertising all ~89 canonical tools (~97 KB of schemas) on every
//! MCP session startup, `tools/list` starts with a fixed 5-tool gateway:
//! `waylode_tool_search`, `waylode_tool_activate`, `waylode_tool_invoke`,
//! `waylode_insights`, and `waylode_sessions` (< 6 KB on the wire).
//!
//! Agents discover additional capabilities via `waylode_tool_search`, activate
//! tool names or families into the session's active list via
//! `waylode_tool_activate` (emitting `notifications/tools/list_changed` when
//! the client supports dynamic lists), or invoke discovered tools directly via
//! `waylode_tool_invoke` (or direct `tools/call` for any canonical name).
//! Legacy hosts that require static listing can start `waylode-mcp` with
//! `--full-catalog` or `WAYLODE_MCP_FULL_CATALOG=1`.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::tool_config::McpGate;

/// Environment variable opting into the full static catalog on `tools/list`.
pub const FULL_CATALOG_ENV: &str = "WAYLODE_MCP_FULL_CATALOG";
/// Legacy spelling for [`FULL_CATALOG_ENV`].
pub const LEGACY_FULL_CATALOG_ENV: &str = "GITPULSE_MCP_FULL_CATALOG";

/// Hard upper bound (UTF-8 bytes) on compact tool descriptions returned by
/// `tools/list` and `waylode_tool_search`.
pub const MAX_WIRE_DESCRIPTION_BYTES: usize = 240;

/// Default maximum number of results returned by `waylode_tool_search`.
pub const DEFAULT_SEARCH_LIMIT: usize = 12;
/// Hard ceiling on `waylode_tool_search` results.
pub const MAX_SEARCH_LIMIT: usize = 50;

/// Fixed startup gateway tools advertised on initial `tools/list`.
pub const GATEWAY_TOOLS: &[&str] = &[
    "waylode_tool_search",
    "waylode_tool_activate",
    "waylode_tool_invoke",
    "waylode_insights",
    "waylode_sessions",
];

/// Retired duplicate `waylode_codeintel_*` aliases excluded from search,
/// activation, invocation, and default wire listings.
pub const RETIRED_CODEINTEL_ALIASES: &[&str] = &[
    "waylode_codeintel_search",
    "waylode_codeintel_impact",
    "waylode_codeintel_dependencies",
    "waylode_codeintel_trace",
    "waylode_codeintel_dead_symbols",
    "waylode_codeintel_suspects",
];

/// macOS-only desktop mailbox tools excluded on Linux and Windows.
pub const MACOS_ONLY_TOOLS: &[&str] = &[
    "waylode_browser_open",
    "waylode_terminal_spawn",
    "waylode_terminal_exec",
    "waylode_terminal_open_file",
    "waylode_terminal_list",
    "waylode_terminal_wait",
    "waylode_terminal_read",
    "waylode_terminal_send",
    "waylode_terminal_close",
];

/// All searchable/activatable family names recognized by the gateway.
pub const KNOWN_FAMILIES: &[&str] = &[
    "gateway",
    "insights",
    "worktrees",
    "tasks",
    "devmap",
    "terminal",
    "browser",
    "agents",
    "inbox",
    "awake",
];

pub fn full_catalog_from_env() -> bool {
    crate::env_compat::is_truthy_compat(FULL_CATALOG_ENV, LEGACY_FULL_CATALOG_ENV)
}

pub fn is_gateway_tool(name: &str) -> bool {
    GATEWAY_TOOLS.contains(&name)
}

pub fn is_retired_codeintel_alias(name: &str) -> bool {
    RETIRED_CODEINTEL_ALIASES.contains(&name)
}

pub fn is_macos_only_tool(name: &str) -> bool {
    MACOS_ONLY_TOOLS.contains(&name)
}

/// Returns a refusal reason if `name` is ineligible for discovery, activation,
/// or gateway invocation under the current platform, `WAYLODE_MCP_NO_DEVMAP`,
/// retired alias policy, or `tools.json` family settings.
pub fn eligibility_refusal_for_target(
    name: &str,
    hide_devmap: bool,
    target_is_macos: bool,
) -> Option<String> {
    if is_retired_codeintel_alias(name) {
        return Some(format!(
            "tool '{name}' is a retired codeintel alias; use the canonical devmap_* tool instead"
        ));
    }
    if hide_devmap && super::devmap_parity::TOOL_NAMES.contains(&name) {
        return Some(format!(
            "tool '{name}' is suppressed because WAYLODE_MCP_NO_DEVMAP=1 is set"
        ));
    }
    if !target_is_macos && is_macos_only_tool(name) {
        return Some(format!(
            "tool '{name}' requires macOS desktop mailbox support and is unavailable on this platform"
        ));
    }
    if let Some(refusal) = crate::tool_config::mcp_tool_refusal(name) {
        return Some(refusal);
    }
    None
}

/// Convenience wrapper for the compiled target OS and current environment.
pub fn eligibility_refusal(name: &str) -> Option<String> {
    eligibility_refusal_for_target(
        name,
        super::suppress_devmap_tools(),
        cfg!(target_os = "macos"),
    )
}

/// Logical family tags for a canonical tool name, used for `waylode_tool_search`
/// and `waylode_tool_activate` family resolution.
pub fn families_for_tool(name: &str) -> Vec<&'static str> {
    let mut tags: Vec<&'static str> = Vec::new();
    if is_gateway_tool(name) {
        tags.push("gateway");
    }
    if let Some(McpGate::Families(families)) = crate::tool_config::mcp_tool_gate(name) {
        for fam in families {
            let key = fam.key();
            if !tags.contains(&key) {
                tags.push(key);
            }
        }
    }
    if (name.starts_with("waylode_agent_")
        || matches!(
            name,
            "waylode_sessions"
                | "waylode_kickoff_agent"
                | "waylode_session_teardown"
                | "waylode_claim_transfer"
                | "waylode_host_load"
                | "waylode_terminal_adopt_pool"
        ))
        && !tags.contains(&"agents")
    {
        tags.push("agents");
    }
    if name.starts_with("waylode_inbox_") && !tags.contains(&"inbox") {
        tags.push("inbox");
    }
    if name == "waylode_status" && !tags.contains(&"insights") {
        tags.push("insights");
    }
    if name == "waylode_awake_status" && !tags.contains(&"awake") {
        tags.push("awake");
    }
    tags
}

/// Normalize a user-supplied family query (e.g. `"worktree"` -> `"worktrees"`).
pub fn normalize_family_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "gateway" | "meta" => Some("gateway"),
        "insight" | "insights" | "git" | "status" => Some("insights"),
        "worktree" | "worktrees" | "stack" | "stacks" | "checkpoint" | "checkpoints" => {
            Some("worktrees")
        }
        "task" | "tasks" | "board" => Some("tasks"),
        "devmap" | "codeintel" | "graph" | "code" => Some("devmap"),
        "terminal" | "terminals" | "shell" => Some("terminal"),
        "browser" => Some("browser"),
        "agent" | "agents" | "a2a" | "session" | "sessions" => Some("agents"),
        "inbox" | "attention" => Some("inbox"),
        "awake" => Some("awake"),
        _ => None,
    }
}

/// Truncate `text` safely at a UTF-8 char boundary so the result is strictly
/// under [`MAX_WIRE_DESCRIPTION_BYTES`] bytes.
pub fn truncate_wire_description(text: &str) -> String {
    let trimmed = text.trim();
    let max_bytes = MAX_WIRE_DESCRIPTION_BYTES - 1;
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let ellipsis = "...";
    let budget = max_bytes.saturating_sub(ellipsis.len());
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let candidate = &trimmed[..end];
    let clean_end = candidate
        .rfind(char::is_whitespace)
        .filter(|&pos| pos >= budget / 2)
        .unwrap_or(end);
    format!("{}{ellipsis}", trimmed[..clean_end].trim_end())
}

/// Concise `<240 B` summary for wire `tools/list` and `waylode_tool_search`.
pub fn concise_description(name: &str, full: &str) -> String {
    let custom = match name {
        "waylode_tool_search" => Some(
            "Search enabled Waylode and DevMap tools by keyword or family name; returns compact <240 B descriptions and inputSchema objects.",
        ),
        "waylode_tool_activate" => Some(
            "Activate requested tool names or families into this session's tools/list and emit notifications/tools/list_changed when supported.",
        ),
        "waylode_tool_invoke" => Some(
            "Invoke any enabled Waylode or DevMap tool by canonical name with full schema validation, trust gate, and family refusal enforcement.",
        ),
        "waylode_insights" => Some(
            "One-shot repo snapshot: worktrees, live agent sessions, uncommitted changes, dirty-file collisions, ledger, and code-graph health.",
        ),
        "waylode_sessions" => Some(
            "List live agent sessions across this repo's worktrees without spawning git (caller-first, bounded by limit, with state and state_source).",
        ),
        _ => None,
    };
    if let Some(short) = custom {
        return truncate_wire_description(short);
    }
    // Use the first sentence if it fits cleanly, otherwise truncate safely.
    let first_sentence = full
        .split_once(". ")
        .map(|(head, _)| format!("{head}."))
        .unwrap_or_else(|| full.to_string());
    truncate_wire_description(&first_sentence)
}

/// Format a catalog tool entry for compact wire transmission (`<240 B`
/// description, no `outputSchema`).
pub fn format_compact_wire_tool(entry: &Value) -> Value {
    let mut tool = entry.clone();
    if let Some(obj) = tool.as_object_mut() {
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let full = obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        obj.insert(
            "description".into(),
            json!(concise_description(&name, &full)),
        );
        obj.remove("outputSchema");
    }
    tool
}

/// Outcome of a `waylode_tool_activate` call.
#[derive(Debug, Clone)]
pub struct ActivationOutcome {
    pub payload: Value,
    pub emit_list_changed: bool,
}

/// Per-stdio-session dynamic tool registry.
///
/// All state lives in memory for the lifetime of one MCP stdio process.
#[derive(Debug)]
pub struct SessionState {
    active_tools: Mutex<BTreeSet<String>>,
    full_catalog: bool,
    client_supports_list_changed: AtomicBool,
}

impl SessionState {
    /// Create a fresh session starting with the 5 fixed gateway tools.
    pub fn new(full_catalog: bool) -> Self {
        let mut active = BTreeSet::new();
        for &name in GATEWAY_TOOLS {
            active.insert(name.to_string());
        }
        Self {
            active_tools: Mutex::new(active),
            full_catalog,
            client_supports_list_changed: AtomicBool::new(true),
        }
    }

    /// Create a session reading `WAYLODE_MCP_FULL_CATALOG` from the environment.
    pub fn from_env() -> Self {
        Self::new(full_catalog_from_env())
    }

    pub fn is_full_catalog(&self) -> bool {
        self.full_catalog
    }

    pub fn set_client_supports_list_changed(&self, supported: bool) {
        self.client_supports_list_changed
            .store(supported, Ordering::Release);
    }

    pub fn client_supports_list_changed(&self) -> bool {
        self.client_supports_list_changed.load(Ordering::Acquire)
    }

    /// Observe client capabilities from `initialize` params or modern `_meta`
    /// and record if the client explicitly disables dynamic tool lists.
    pub fn observe_client_capabilities(&self, client_caps: &Value) {
        if let Some(flag) = client_caps
            .get("tools")
            .and_then(|t| t.get("listChanged"))
            .and_then(Value::as_bool)
        {
            self.set_client_supports_list_changed(flag);
        }
    }

    /// Snapshot of currently active canonical tool names (gateway tools first,
    /// followed by activated tools in sorted order).
    pub fn active_tool_names(&self) -> Vec<String> {
        let guard = self
            .active_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut out = Vec::with_capacity(guard.len());
        for &gw in GATEWAY_TOOLS {
            if guard.contains(gw) {
                out.push(gw.to_string());
            }
        }
        for name in guard.iter() {
            if !is_gateway_tool(name) {
                out.push(name.clone());
            }
        }
        out
    }

    /// Project the catalog into the session's `tools/list` wire entries.
    pub fn wire_tools(&self, catalog: &[Value]) -> Vec<Value> {
        self.wire_tools_for_target(
            catalog,
            super::suppress_devmap_tools(),
            super::expose_legacy_aliases(),
            cfg!(target_os = "macos"),
        )
    }

    /// Platform- and flag-parameterized projection used by [`Self::wire_tools`]
    /// and unit tests.
    pub fn wire_tools_for_target(
        &self,
        catalog: &[Value],
        hide_devmap: bool,
        expose_legacy: bool,
        target_is_macos: bool,
    ) -> Vec<Value> {
        if self.full_catalog {
            let mut base: Vec<Value> = catalog
                .iter()
                .filter(|entry| {
                    let Some(name) = entry["name"].as_str() else {
                        return false;
                    };
                    if is_retired_codeintel_alias(name) && !expose_legacy {
                        return false;
                    }
                    if hide_devmap && super::devmap_parity::TOOL_NAMES.contains(&name) {
                        return false;
                    }
                    if !target_is_macos && is_macos_only_tool(name) {
                        return false;
                    }
                    crate::tool_config::mcp_tool_refusal(name).is_none()
                })
                .cloned()
                .collect();
            if expose_legacy {
                let snapshot = base.clone();
                for entry in &snapshot {
                    if let Some(name) = entry["name"].as_str() {
                        if let Some(rest) = name.strip_prefix(super::TOOL_PREFIX) {
                            let mut alias = entry.clone();
                            alias["name"] = json!(format!("{}{rest}", super::TOOL_ALIAS_PREFIX));
                            let desc = alias["description"].as_str().unwrap_or("");
                            alias["description"] =
                                json!(format!("[DEPRECATED alias for {name}] {desc}"));
                            base.push(alias);
                        }
                    }
                }
            }
            return base;
        }

        let active = self
            .active_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();

        let mut gateway_entries = Vec::new();
        let mut activated_entries = Vec::new();
        for entry in catalog {
            let Some(name) = entry["name"].as_str() else {
                continue;
            };
            if !active.contains(name) {
                continue;
            }
            if eligibility_refusal_for_target(name, hide_devmap, target_is_macos).is_some() {
                continue;
            }
            let compact = format_compact_wire_tool(entry);
            if is_gateway_tool(name) {
                gateway_entries.push((name.to_string(), compact));
            } else {
                activated_entries.push(compact);
            }
        }

        // Preserve canonical GATEWAY_TOOLS ordering at the front of tools/list.
        let mut out = Vec::with_capacity(gateway_entries.len() + activated_entries.len());
        for &gw in GATEWAY_TOOLS {
            if let Some((_, item)) = gateway_entries.iter().find(|(n, _)| n == gw) {
                out.push(item.clone());
            }
        }
        out.extend(activated_entries);
        out
    }

    /// Search enabled canonical tools by keyword and/or family name.
    pub fn search_tools(
        &self,
        catalog: &[Value],
        query: Option<&str>,
        family: Option<&str>,
        limit: Option<usize>,
    ) -> Value {
        self.search_tools_for_target(
            catalog,
            query,
            family,
            limit,
            super::suppress_devmap_tools(),
            cfg!(target_os = "macos"),
        )
    }

    /// Platform- and flag-parameterized search used by [`Self::search_tools`]
    /// and unit tests.
    pub fn search_tools_for_target(
        &self,
        catalog: &[Value],
        query: Option<&str>,
        family: Option<&str>,
        limit: Option<usize>,
        hide_devmap: bool,
        target_is_macos: bool,
    ) -> Value {
        let cap = limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let family_filter = family
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| normalize_family_name(raw).unwrap_or(raw));
        let query_terms: Vec<String> = query
            .unwrap_or("")
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let active = self
            .active_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();

        let mut scored: Vec<(u32, Value)> = Vec::new();
        for entry in catalog {
            let Some(name) = entry["name"].as_str() else {
                continue;
            };
            if eligibility_refusal_for_target(name, hide_devmap, target_is_macos).is_some() {
                continue;
            }
            let families = families_for_tool(name);
            if let Some(fam) = family_filter {
                let fam_lower = fam.to_ascii_lowercase();
                if !families.iter().any(|f| f.eq_ignore_ascii_case(&fam_lower)) {
                    continue;
                }
            }

            let title = entry["title"].as_str().unwrap_or_default();
            let full_desc = entry["description"].as_str().unwrap_or_default();
            let short_desc = concise_description(name, full_desc);

            let score = if query_terms.is_empty() {
                1
            } else {
                let name_l = name.to_ascii_lowercase();
                let title_l = title.to_ascii_lowercase();
                let desc_l = full_desc.to_ascii_lowercase();
                let mut total = 0u32;
                let mut all_matched = true;
                for term in &query_terms {
                    let norm_fam = normalize_family_name(term);
                    let mut term_score = 0u32;
                    if name_l == *term {
                        term_score += 100;
                    } else if name_l.contains(term.as_str()) {
                        term_score += 40;
                    }
                    if let Some(nf) = norm_fam {
                        if families.contains(&nf) {
                            term_score += 30;
                        }
                    }
                    if title_l.contains(term.as_str()) {
                        term_score += 20;
                    }
                    if desc_l.contains(term.as_str()) {
                        term_score += 10;
                    }
                    if term_score == 0 {
                        all_matched = false;
                        break;
                    }
                    total += term_score;
                }
                if !all_matched {
                    continue;
                }
                total
            };

            let read_only = entry["annotations"]["readOnlyHint"]
                .as_bool()
                .unwrap_or(false);
            let is_active = self.full_catalog || active.contains(name);

            scored.push((
                score,
                json!({
                    "name": name,
                    "title": title,
                    "description": short_desc,
                    "families": families,
                    "read_only": read_only,
                    "active": is_active,
                    "inputSchema": entry["inputSchema"].clone()
                }),
            ));
        }

        // Highest relevance first; break ties by tool name for deterministic output.
        scored.sort_by(|(sa, va), (sb, vb)| {
            sb.cmp(sa)
                .then_with(|| va["name"].as_str().cmp(&vb["name"].as_str()))
        });

        let total_matches = scored.len();
        let truncated = total_matches > cap;
        let matches: Vec<Value> = scored.into_iter().take(cap).map(|(_, v)| v).collect();

        json!({
            "ok": true,
            "query": query.unwrap_or(""),
            "family": family.unwrap_or(""),
            "total_matches": total_matches,
            "returned": matches.len(),
            "truncated": truncated,
            "available_families": KNOWN_FAMILIES,
            "tools": matches
        })
    }

    /// Activate requested tool names and/or families in this session.
    pub fn activate_tools(
        &self,
        catalog: &[Value],
        requested_tools: &[String],
        requested_families: &[String],
    ) -> ActivationOutcome {
        self.activate_tools_for_target(
            catalog,
            requested_tools,
            requested_families,
            super::suppress_devmap_tools(),
            cfg!(target_os = "macos"),
        )
    }

    /// Platform- and flag-parameterized activation used by
    /// [`Self::activate_tools`] and unit tests.
    pub fn activate_tools_for_target(
        &self,
        catalog: &[Value],
        requested_tools: &[String],
        requested_families: &[String],
        hide_devmap: bool,
        target_is_macos: bool,
    ) -> ActivationOutcome {
        let mut activated: Vec<String> = Vec::new();
        let mut already_active: Vec<String> = Vec::new();
        let mut rejected: Vec<Value> = Vec::new();

        let catalog_names: BTreeSet<&str> =
            catalog.iter().filter_map(|e| e["name"].as_str()).collect();

        let mut guard = self
            .active_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 1. Explicit tool names
        for raw in requested_tools {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canonical = super::canonical_tool_name(trimmed);
            let name = canonical.as_ref();
            if !catalog_names.contains(name) {
                rejected.push(json!({
                    "name": trimmed,
                    "reason": format!("unknown tool '{trimmed}'")
                }));
                continue;
            }
            if let Some(reason) = eligibility_refusal_for_target(name, hide_devmap, target_is_macos)
            {
                rejected.push(json!({
                    "name": name,
                    "reason": reason
                }));
                continue;
            }
            if guard.insert(name.to_string()) {
                activated.push(name.to_string());
            } else if !already_active.iter().any(|n| n == name) {
                already_active.push(name.to_string());
            }
        }

        // 2. Family names
        for raw_fam in requested_families {
            let trimmed = raw_fam.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(family) = normalize_family_name(trimmed) else {
                rejected.push(json!({
                    "family": trimmed,
                    "reason": format!(
                        "unknown tool family '{trimmed}'; known families: {}",
                        KNOWN_FAMILIES.join(", ")
                    )
                }));
                continue;
            };
            let mut matched_any = false;
            let mut eligible_any = false;
            let mut first_refusal: Option<String> = None;
            for entry in catalog {
                let Some(name) = entry["name"].as_str() else {
                    continue;
                };
                if !families_for_tool(name).contains(&family) {
                    continue;
                }
                matched_any = true;
                if let Some(reason) =
                    eligibility_refusal_for_target(name, hide_devmap, target_is_macos)
                {
                    if first_refusal.is_none() {
                        first_refusal = Some(reason);
                    }
                    continue;
                }
                eligible_any = true;
                if guard.insert(name.to_string()) {
                    activated.push(name.to_string());
                } else if !already_active.iter().any(|n| n == name) {
                    already_active.push(name.to_string());
                }
            }
            if matched_any && !eligible_any {
                rejected.push(json!({
                    "family": family,
                    "reason": first_refusal.unwrap_or_else(|| {
                        format!("no tools in family '{family}' are eligible on this host")
                    })
                }));
            }
        }

        let active_count = guard.len();
        drop(guard);

        let emit_list_changed = !activated.is_empty() && self.client_supports_list_changed();
        let payload = json!({
            "ok": true,
            "activated": activated,
            "already_active": already_active,
            "rejected": rejected,
            "active_count": active_count,
            "list_changed_emitted": emit_list_changed
        });
        ActivationOutcome {
            payload,
            emit_list_changed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{process_request_in_session, Era, JsonRpcRequest, PROTOCOL_VERSION};

    fn modern_req(id: u64, method: &str, params: Value) -> JsonRpcRequest {
        let mut p = params;
        p["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(id)),
            method: method.into(),
            params: p,
        }
    }

    #[test]
    fn startup_tools_list_is_5_gateway_tools_under_6kb() {
        let session = SessionState::new(false);
        let mut era = Era::Unknown;
        let out =
            process_request_in_session(modern_req(1, "tools/list", json!({})), &mut era, &session)
                .expect("tools/list answered");
        assert!(out.notifications.is_empty());
        let wire_bytes = serde_json::to_vec(&out.response).unwrap().len();
        let result = out.response.result.expect("result");
        let tools = result["tools"].as_array().expect("tools array");
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, GATEWAY_TOOLS);
        for tool in tools {
            let desc = tool["description"].as_str().unwrap();
            assert!(
                desc.len() < MAX_WIRE_DESCRIPTION_BYTES,
                "gateway tool description exceeded 240 B"
            );
            assert!(
                tool.get("outputSchema").is_none(),
                "compact wire tool must omit outputSchema"
            );
        }
        assert!(
            wire_bytes < 6144,
            "startup tools/list wire JSON must be under 6 KB, got {wire_bytes}"
        );
    }

    #[test]
    fn search_excludes_retired_aliases_non_macos_tools_suppressed_devmap_and_disabled_families() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"tasks":false}}"#)
            .expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);

        let session = SessionState::new(false);
        let all = session.search_tools_for_target(
            super::super::catalog(),
            None,
            None,
            Some(MAX_SEARCH_LIMIT),
            true,  // hide_devmap = true
            false, // target_is_macos = false
        );
        let listed = all["tools"].as_array().expect("tools");
        assert!(!listed.is_empty());
        for entry in listed {
            let name = entry["name"].as_str().unwrap();
            let desc = entry["description"].as_str().unwrap();
            assert!(
                desc.len() < MAX_WIRE_DESCRIPTION_BYTES,
                "search description exceeded 240 B"
            );
            assert!(entry["inputSchema"].is_object());
            assert!(
                !is_retired_codeintel_alias(name),
                "retired alias leaked into search: {name}"
            );
            assert!(
                !is_macos_only_tool(name),
                "macOS-only tool leaked on non-macOS: {name}"
            );
            assert!(
                !super::super::devmap_parity::TOOL_NAMES.contains(&name),
                "devmap tool leaked with hide_devmap=true: {name}"
            );
            assert!(
                !name.contains("_task"),
                "disabled tasks family tool leaked: {name}"
            );
            assert_ne!(
                name, "waylode_awake_session",
                "off-by-default awake family leaked"
            );
        }

        // Keyword search for "worktree" finds worktree tools with compact schemas.
        let wt = session.search_tools_for_target(
            super::super::catalog(),
            Some("worktree"),
            None,
            Some(25),
            false,
            false,
        );
        let wt_names: Vec<&str> = wt["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(wt_names.contains(&"waylode_worktree_claim"));
        assert!(wt_names.contains(&"waylode_worktree_radar"));
    }

    #[test]
    fn activate_updates_session_tools_list_and_emits_list_changed_notification() {
        let session = SessionState::new(false);
        let mut era = Era::Unknown;

        let act = process_request_in_session(
            modern_req(
                2,
                "tools/call",
                json!({
                    "name": "waylode_tool_activate",
                    "arguments": {
                        "tools": ["waylode_worktree_claim", "waylode_worktree_radar"]
                    }
                }),
            ),
            &mut era,
            &session,
        )
        .expect("activate answered");
        assert_eq!(act.notifications.len(), 1);
        assert_eq!(
            act.notifications[0].method,
            "notifications/tools/list_changed"
        );

        let list =
            process_request_in_session(modern_req(3, "tools/list", json!({})), &mut era, &session)
                .expect("tools/list answered");
        let list_result = list.response.result.unwrap();
        let names: Vec<&str> = list_result["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"waylode_worktree_claim"));
        assert!(names.contains(&"waylode_worktree_radar"));
        assert_eq!(names.len(), GATEWAY_TOOLS.len() + 2);

        // discover_result reflects the newly activated tools.
        let disc = process_request_in_session(
            modern_req(4, "server/discover", json!({})),
            &mut era,
            &session,
        )
        .expect("discover answered");
        let instructions = disc.response.result.unwrap()["instructions"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(instructions.contains("waylode_tool_search"));
        assert!(instructions.contains("waylode_worktree_claim"));

        // If client disables listChanged, activation still succeeds without emitting notification.
        session.set_client_supports_list_changed(false);
        let act2 = process_request_in_session(
            modern_req(
                5,
                "tools/call",
                json!({
                    "name": "waylode_tool_activate",
                    "arguments": { "tools": ["waylode_collision_risk"] }
                }),
            ),
            &mut era,
            &session,
        )
        .expect("activate2 answered");
        assert!(act2.notifications.is_empty());
    }

    #[test]
    fn activate_and_invoke_enforce_refusal_no_devmap_retired_and_recursion_guards() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"tasks":false}}"#)
            .expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .set(super::super::NO_DEVMAP_ENV, "1")
            .invalidating(crate::tool_config::invalidate_cache);

        let session = SessionState::new(false);
        let outcome = session.activate_tools(
            super::super::catalog(),
            &[
                "waylode_list_tasks".into(),
                "devmap_search".into(),
                "waylode_codeintel_search".into(),
            ],
            &["tasks".into()],
        );
        assert!(!outcome.emit_list_changed);
        assert!(outcome.payload["activated"].as_array().unwrap().is_empty());
        assert_eq!(outcome.payload["rejected"].as_array().unwrap().len(), 4);

        // waylode_tool_invoke blocks self-recursion, disabled family, suppressed devmap, retired alias, and invalid args.
        assert!(super::super::handle_tool_call_in_session(
            "waylode_tool_invoke",
            &json!({ "name": "waylode_tool_invoke", "arguments": {} }),
            &session,
        )
        .is_err());

        assert!(super::super::handle_tool_call_in_session(
            "waylode_tool_invoke",
            &json!({ "name": "waylode_list_tasks", "arguments": { "repo_path": "/tmp" } }),
            &session,
        )
        .is_err());

        assert!(super::super::handle_tool_call_in_session(
            "waylode_tool_invoke",
            &json!({ "name": "devmap_search", "arguments": { "repo_path": "/tmp", "query": "foo" } }),
            &session,
        )
        .is_err());

        assert!(super::super::handle_tool_call_in_session(
            "waylode_tool_invoke",
            &json!({ "name": "waylode_codeintel_search", "arguments": { "repo_path": "/tmp", "query": "foo" } }),
            &session,
        )
        .is_err());

        // Schema validation is enforced inside waylode_tool_invoke.
        let invalid = super::super::handle_tool_call_in_session(
            "waylode_tool_invoke",
            &json!({ "name": "waylode_status", "arguments": { "unknown_key": 123 } }),
            &session,
        );
        assert!(invalid.is_err());
    }
}
