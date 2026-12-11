//! Progressive MCP tool discovery, named profiles, and `waylode_discover_tools`.
//!
//! By default (when neither `WAYLODE_MCP_PROFILE` nor `WAYLODE_MCP_PROGRESSIVE`
//! is set), the server preserves full backward compatibility by exposing the
//! complete catalog. When progressive discovery is enabled (or a non-`full`
//! profile such as `core`, `worktree`, or `review` is selected), initial
//! `tools/list` exposes a compact toolset (< 15 tools) plus
//! `waylode_discover_tools`, and callers dynamically activate domain tools on
//! demand for the remainder of the session.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

/// Environment variable selecting a named MCP tool profile (`core`, `worktree`, `review`, `full`).
pub const PROFILE_ENV: &str = "WAYLODE_MCP_PROFILE";
/// Environment variable enabling progressive discovery (defaults to `core` profile).
pub const PROGRESSIVE_ENV: &str = "WAYLODE_MCP_PROGRESSIVE";

/// Canonical meta-tool name for progressive discovery.
pub const DISCOVER_TOOL_NAME: &str = "waylode_discover_tools";

/// Named MCP tool profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpProfile {
    /// Compact core toolset (< 15 tools) plus `waylode_discover_tools`.
    Core,
    /// Core toolset plus worktree, stack, landing, and checkpoint tools.
    Worktree,
    /// Core toolset plus provenance, conflict, ledger, and code-intelligence tools.
    Review,
    /// Full canonical catalog (backward-compatible default when unset).
    Full,
}

impl McpProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            McpProfile::Core => "core",
            McpProfile::Worktree => "worktree",
            McpProfile::Review => "review",
            McpProfile::Full => "full",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "core" | "minimal" | "progressive" => Some(McpProfile::Core),
            "worktree" | "worktrees" => Some(McpProfile::Worktree),
            "review" => Some(McpProfile::Review),
            "full" | "all" => Some(McpProfile::Full),
            _ => None,
        }
    }

    /// Reads the configured profile from the process environment.
    /// Returns `Full` when neither `WAYLODE_MCP_PROFILE` nor `WAYLODE_MCP_PROGRESSIVE` is set.
    pub fn from_env() -> Self {
        if let Ok(raw) = std::env::var(PROFILE_ENV) {
            if let Some(profile) = Self::parse(&raw) {
                return profile;
            }
        }
        if let Ok(raw) = std::env::var(PROGRESSIVE_ENV) {
            let trimmed = raw.trim().to_ascii_lowercase();
            if matches!(trimmed.as_str(), "1" | "true" | "yes" | "on") {
                return McpProfile::Core;
            }
        }
        McpProfile::Full
    }
}

/// Core toolset advertised in `McpProfile::Core` (11 tools total, < 15).
pub const CORE_TOOLS: &[&str] = &[
    DISCOVER_TOOL_NAME,
    "waylode_insights",
    "waylode_status",
    "waylode_sessions",
    "waylode_change_context",
    "waylode_collision_risk",
    "waylode_active_changes",
    "waylode_host_load",
    "waylode_codeintel_search",
    "waylode_codeintel_impact",
    "waylode_worktree_radar",
];

/// Domain descriptor pairing a domain key with its guidance skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DomainDescriptor {
    pub domain: &'static str,
    pub summary: &'static str,
    pub skill: &'static str,
}

pub const DOMAINS: &[DomainDescriptor] = &[
    DomainDescriptor {
        domain: "core",
        summary: "Compact preflight, insights, collision radar, and symbol search",
        skill: "plugins/waylode/skills/waylode-router/SKILL.md",
    },
    DomainDescriptor {
        domain: "worktree",
        summary: "Worktree lifecycle, DevMap overlays, commits, stacks, landing, and checkpoints",
        skill: "plugins/waylode/skills/worktrees/SKILL.md",
    },
    DomainDescriptor {
        domain: "a2a",
        summary: "Agent-to-agent peers, inbox, handoffs, kickoff, and claim transfers",
        skill: "plugins/waylode/skills/a2a/SKILL.md",
    },
    DomainDescriptor {
        domain: "tasks",
        summary: "Task board views, creation, import, merge, and completion",
        skill: "plugins/waylode/skills/tasks/SKILL.md",
    },
    DomainDescriptor {
        domain: "review",
        summary: "Provenance, landed status, merge conflicts, ledger verdicts, and campaign audits",
        skill: "plugins/waylode/skills/insights/SKILL.md",
    },
    DomainDescriptor {
        domain: "codeintel",
        summary: "In-process DevMap code-graph queries and embedded devmap_* parity tools",
        skill: "plugins/waylode/skills/insights/SKILL.md",
    },
    DomainDescriptor {
        domain: "terminal",
        summary: "Managed terminal sessions, browser panes, and session teardown",
        skill: "plugins/waylode/skills/terminal/SKILL.md",
    },
    DomainDescriptor {
        domain: "host",
        summary: "Host load governor and macOS Keep Awake status/session control",
        skill: "plugins/waylode/skills/load/SKILL.md",
    },
];

/// Classifies any Waylode or DevMap tool name into its primary domain.
pub fn classify_tool_domain(name: &str) -> &'static str {
    if name == DISCOVER_TOOL_NAME {
        return "core";
    }
    if name.starts_with("devmap_") || name.starts_with("waylode_codeintel_") {
        return "codeintel";
    }
    if name.starts_with("waylode_worktree_")
        || name.starts_with("waylode_stack_")
        || name.starts_with("waylode_checkpoint_")
        || name == "waylode_land_proposals"
        || name == "waylode_turn_checkpoints"
    {
        return "worktree";
    }
    if name.starts_with("waylode_agent_")
        || name.starts_with("waylode_inbox_")
        || name == "waylode_kickoff_agent"
        || name == "waylode_claim_transfer"
    {
        return "a2a";
    }
    if name.ends_with("_task") || name.ends_with("_tasks") || name == "waylode_task_view" {
        return "tasks";
    }
    if name.starts_with("waylode_terminal_")
        || name.starts_with("waylode_browser_")
        || name == "waylode_session_teardown"
    {
        return "terminal";
    }
    if name.starts_with("waylode_awake_") || name == "waylode_host_load" {
        return "host";
    }
    if matches!(
        name,
        "waylode_provenance"
            | "waylode_landed"
            | "waylode_merge_conflicts"
            | "waylode_ledger_events"
            | "waylode_campaign_audit"
    ) {
        return "review";
    }
    "core"
}

/// Returns whether a tool belongs to a named profile's initial advertised set.
pub fn tool_in_profile(profile: McpProfile, name: &str) -> bool {
    match profile {
        McpProfile::Full => true,
        McpProfile::Core => CORE_TOOLS.contains(&name),
        McpProfile::Worktree => {
            CORE_TOOLS.contains(&name) || classify_tool_domain(name) == "worktree"
        }
        McpProfile::Review => {
            CORE_TOOLS.contains(&name)
                || matches!(classify_tool_domain(name), "review" | "codeintel")
        }
    }
}

/// Session-scoped progressive discovery state.
#[derive(Debug, Default)]
pub struct DiscoverySession {
    profile_override: Option<McpProfile>,
    activated: BTreeSet<String>,
}

impl DiscoverySession {
    pub fn new(profile: Option<McpProfile>) -> Self {
        Self {
            profile_override: profile,
            activated: BTreeSet::new(),
        }
    }

    pub fn effective_profile(&self) -> McpProfile {
        self.profile_override.unwrap_or_else(McpProfile::from_env)
    }

    pub fn set_profile(&mut self, profile: Option<McpProfile>) {
        self.profile_override = profile;
    }

    pub fn activate_tools<I: IntoIterator<Item = String>>(&mut self, names: I) {
        self.activated.extend(names);
    }

    pub fn activated_tools(&self) -> &BTreeSet<String> {
        &self.activated
    }

    pub fn clear(&mut self) {
        self.profile_override = None;
        self.activated.clear();
    }

    /// Filters a full `tools/list` vector according to the active profile and
    /// dynamically activated tools.
    pub fn filter_tools(&self, all_tools: Vec<Value>) -> Vec<Value> {
        let profile = self.effective_profile();
        if profile == McpProfile::Full {
            return all_tools;
        }
        all_tools
            .into_iter()
            .filter(|tool| {
                let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
                tool_in_profile(profile, name) || self.activated.contains(name)
            })
            .collect()
    }
}

fn global_session() -> &'static Mutex<DiscoverySession> {
    static SESSION: OnceLock<Mutex<DiscoverySession>> = OnceLock::new();
    SESSION.get_or_init(|| Mutex::new(DiscoverySession::default()))
}

/// Sets a process-wide profile override (used by `--profile` / `--progressive` CLI flags and tests).
pub fn set_session_profile(profile: Option<McpProfile>) {
    if let Ok(mut guard) = global_session().lock() {
        guard.set_profile(profile);
    }
}

/// Resets the global discovery session (for tests).
pub fn reset_session() {
    if let Ok(mut guard) = global_session().lock() {
        guard.clear();
    }
}

/// Filters `all_tools` using the active process discovery session.
pub fn filter_tools_for_session(all_tools: Vec<Value>) -> Vec<Value> {
    match global_session().lock() {
        Ok(guard) => guard.filter_tools(all_tools),
        Err(_) => all_tools,
    }
}

/// JSON Schema definition of the `waylode_discover_tools` meta-tool.
pub fn discover_tool_definition() -> Value {
    json!({
        "name": DISCOVER_TOOL_NAME,
        "title": "Discover and activate Waylode MCP tools on demand",
        "description": "Progressive discovery meta-tool: search or filter the full Waylode MCP catalog by domain (core, worktree, a2a, tasks, review, codeintel, terminal, host), keyword query, or named profile (core, worktree, review, full), activate matching tools for this session, and return their schemas plus matching skill guidance.",
        "annotations": {
            "title": "Discover and activate Waylode MCP tools on demand",
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "domain": {
                    "type": "string",
                    "description": "Optional tool domain filter: core, worktree, a2a, tasks, review, codeintel, terminal, or host."
                },
                "query": {
                    "type": "string",
                    "description": "Optional case-insensitive substring matched against tool name, title, or description."
                },
                "profile": {
                    "type": "string",
                    "description": "Optional named profile to inspect or activate: core, worktree, review, or full."
                },
                "activate": {
                    "type": "boolean",
                    "description": "When true (default), activates the returned tools in this MCP session so subsequent tools/list responses include them."
                },
                "include_schemas": {
                    "type": "boolean",
                    "description": "When true (default), includes each matched tool's inputSchema in the response."
                }
            },
            "additionalProperties": false
        }
    })
}

/// Executes `waylode_discover_tools` against the provided full tool catalog and
/// updates the active `DiscoverySession` when `activate` is true.
pub fn handle_discover_tools(arguments: &Value, all_tools: &[Value]) -> Result<Value, String> {
    let domain = arguments
        .get("domain")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let requested_profile = match arguments.get("profile").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => Some(McpProfile::parse(raw).ok_or_else(|| {
            format!("Unknown profile '{raw}'; expected core, worktree, review, or full")
        })?),
        _ => None,
    };
    let activate = arguments
        .get("activate")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_schemas = arguments
        .get("include_schemas")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    if let Some(ref d) = domain {
        if !DOMAINS.iter().any(|desc| desc.domain == d.as_str()) {
            let valid: Vec<&str> = DOMAINS.iter().map(|desc| desc.domain).collect();
            return Err(format!(
                "Unknown domain '{d}'; expected one of: {}",
                valid.join(", ")
            ));
        }
    }

    let mut matched_tools = Vec::new();
    let mut matched_names = Vec::new();
    let mut matched_domains = BTreeSet::new();

    for tool in all_tools {
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
        let title = tool.get("title").and_then(Value::as_str).unwrap_or("");
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let tool_domain = classify_tool_domain(name);

        if let Some(ref d) = domain {
            if tool_domain != d.as_str() {
                continue;
            }
        }
        if let Some(p) = requested_profile {
            if !tool_in_profile(p, name) {
                continue;
            }
        }
        if let Some(ref q) = query {
            let haystack = format!("{name} {title} {description}").to_ascii_lowercase();
            if !haystack.contains(q.as_str()) {
                continue;
            }
        }

        matched_names.push(name.to_string());
        matched_domains.insert(tool_domain);

        let mut item = json!({
            "name": name,
            "domain": tool_domain,
            "title": title,
            "description": description,
        });
        if include_schemas {
            if let Some(schema) = tool.get("inputSchema") {
                item["inputSchema"] = schema.clone();
            }
        }
        matched_tools.push(item);
    }

    let (active_profile, active_tool_count) = {
        let mut guard = global_session()
            .lock()
            .map_err(|_| "discovery session lock poisoned".to_string())?;
        if activate {
            if let Some(p) = requested_profile {
                if p == McpProfile::Full {
                    guard.set_profile(Some(McpProfile::Full));
                }
            }
            guard.activate_tools(matched_names.clone());
        }
        let filtered_count = guard.filter_tools(all_tools.to_vec()).len();
        (guard.effective_profile(), filtered_count)
    };

    let skills: Vec<Value> = DOMAINS
        .iter()
        .filter(|d| matched_domains.contains(d.domain))
        .map(|d| {
            json!({
                "domain": d.domain,
                "skill": d.skill,
                "summary": d.summary,
            })
        })
        .collect();

    Ok(json!({
        "ok": true,
        "profile": active_profile.as_str(),
        "activated": activate,
        "matched_count": matched_tools.len(),
        "active_tool_count": active_tool_count,
        "total_catalog_count": all_tools.len(),
        "tools": matched_tools,
        "skills": skills,
        "available_domains": DOMAINS,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_catalog() -> Vec<Value> {
        let mut list = vec![discover_tool_definition()];
        for name in [
            "waylode_insights",
            "waylode_status",
            "waylode_sessions",
            "waylode_change_context",
            "waylode_collision_risk",
            "waylode_active_changes",
            "waylode_host_load",
            "waylode_codeintel_search",
            "waylode_codeintel_impact",
            "waylode_worktree_radar",
            "waylode_worktree_create",
            "waylode_worktree_merge",
            "waylode_agent_send",
            "waylode_agent_handoff",
            "waylode_add_task",
            "waylode_provenance",
            "waylode_terminal_spawn",
            "devmap_search",
        ] {
            list.push(json!({
                "name": name,
                "title": format!("Title for {name}"),
                "description": format!("Description for {name}"),
                "inputSchema": { "type": "object", "properties": {} }
            }));
        }
        list
    }

    #[test]
    fn core_profile_exposes_fewer_than_15_tools_including_discover() {
        let catalog = sample_catalog();
        let session = DiscoverySession::new(Some(McpProfile::Core));
        let listed = session.filter_tools(catalog);
        assert!(
            listed.len() < 15,
            "core profile should expose < 15 tools, got {}",
            listed.len()
        );
        assert!(
            listed.iter().any(|t| t["name"] == DISCOVER_TOOL_NAME),
            "core profile must expose waylode_discover_tools"
        );
        assert!(
            !listed.iter().any(|t| t["name"] == "waylode_agent_handoff"),
            "a2a tools should not be in initial core profile"
        );
    }

    #[test]
    fn discover_tools_activates_domain_tools_on_demand() {
        let catalog = sample_catalog();
        reset_session();
        set_session_profile(Some(McpProfile::Core));

        let initial = filter_tools_for_session(catalog.clone());
        assert!(initial.len() < 15);
        assert!(!initial.iter().any(|t| t["name"] == "waylode_agent_handoff"));

        let res =
            handle_discover_tools(&json!({ "domain": "a2a" }), &catalog).expect("discover a2a");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["matched_count"], json!(2));
        assert!(res["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["domain"] == "a2a"));

        let after = filter_tools_for_session(catalog);
        assert!(after.iter().any(|t| t["name"] == "waylode_agent_handoff"));
        assert!(after.iter().any(|t| t["name"] == "waylode_agent_send"));

        reset_session();
    }
}
