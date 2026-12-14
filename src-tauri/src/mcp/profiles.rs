//! Composable MCP tool profiles and compact wire serializer.
//!
//! Default `tools/list` serves the `core` profile (12 essential tools), concise
//! `<240 B` descriptions, and omits `outputSchema` (and `structuredContent` on
//! `tools/call`) unless `WAYLODE_MCP_FULL_SCHEMAS=1` / `--full-schemas` is enabled.
//! All 86 canonical tools remain routable and validated in `tools/call` regardless
//! of the active display profile.

use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Environment variable selecting comma-separated MCP profiles (default: `core`).
pub const PROFILE_ENV: &str = "WAYLODE_MCP_PROFILE";
/// Legacy spelling for [`PROFILE_ENV`].
pub const LEGACY_PROFILE_ENV: &str = "GITPULSE_MCP_PROFILE";

/// Opt-in environment variable enabling full `outputSchema` + `structuredContent`.
pub const FULL_SCHEMAS_ENV: &str = "WAYLODE_MCP_FULL_SCHEMAS";
/// Legacy spelling for [`FULL_SCHEMAS_ENV`].
pub const LEGACY_FULL_SCHEMAS_ENV: &str = "GITPULSE_MCP_FULL_SCHEMAS";

/// Hard upper bound on tool descriptions emitted on compact `tools/list`.
pub const MAX_WIRE_DESCRIPTION_BYTES: usize = 240;

/// The 12 essential tools exposed by default under `--profile core`.
pub const CORE_TOOLS: &[&str] = &[
    "waylode_insights",
    "waylode_collision_risk",
    "waylode_active_changes",
    "waylode_sessions",
    "waylode_status",
    "waylode_list_tasks",
    "waylode_add_task",
    "waylode_complete_task",
    "devmap_status",
    "devmap_search",
    "devmap_explore",
    "devmap_affected_tests",
];

pub const WORKTREE_TOOLS: &[&str] = &[
    "waylode_worktree_create",
    "waylode_worktree_switch",
    "waylode_worktree_isolate",
    "waylode_worktree_prune",
    "waylode_worktree_merge",
    "waylode_worktree_claim",
    "waylode_worktree_release",
    "waylode_worktree_send_message",
    "waylode_worktree_inbox",
    "waylode_worktree_radar",
    "waylode_worktree_overlay_sync",
    "waylode_campaign_audit",
    "waylode_worktree_commit",
    "waylode_worktree_merge_batch",
    "waylode_land_proposals",
    "waylode_stack_info",
    "waylode_stack_restack",
    "waylode_checkpoint_restore",
];

pub const TASK_TOOLS: &[&str] = &[
    "waylode_task_view",
    "waylode_add_task",
    "waylode_import_tasks",
    "waylode_list_tasks",
    "waylode_get_task",
    "waylode_complete_task",
    "waylode_delete_task",
    "waylode_merge_tasks",
];

pub const TERMINAL_TOOLS: &[&str] = &[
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

pub const AGENT_TOOLS: &[&str] = &[
    "waylode_sessions",
    "waylode_inbox_post",
    "waylode_inbox_read",
    "waylode_inbox_withdraw",
    "waylode_inbox_answer",
    "waylode_kickoff_agent",
    "waylode_agent_register",
    "waylode_agent_peers",
    "waylode_agent_send",
    "waylode_agent_inbox",
    "waylode_agent_wait",
    "waylode_agent_status",
    "waylode_agent_peek",
    "waylode_agent_handoff",
    "waylode_agent_result",
    "waylode_agent_deregister",
    "waylode_claim_transfer",
    "waylode_host_load",
    "waylode_terminal_adopt_pool",
    "waylode_session_teardown",
    "waylode_awake_status",
    "waylode_awake_session",
];

pub const GIT_TOOLS: &[&str] = &[
    "waylode_insights",
    "waylode_status",
    "waylode_active_changes",
    "waylode_collision_risk",
    "waylode_merge_conflicts",
    "waylode_change_context",
    "waylode_ledger_events",
    "waylode_turn_checkpoints",
    "waylode_provenance",
    "waylode_landed",
    "waylode_codeintel_blast",
    "waylode_codeintel_dead_symbols",
    "waylode_codeintel_dependencies",
    "waylode_codeintel_impact",
    "waylode_codeintel_search",
    "waylode_codeintel_suspects",
    "waylode_codeintel_trace",
];

pub const TEAM_TOOLS: &[&str] = &[
    "waylode_team_status",
    "waylode_team_presence",
    "waylode_team_channels",
    "waylode_team_propose_report",
    "waylode_team_propose_task_share",
];

/// Named composable profiles accepted by `--profile <list>` and `WAYLODE_MCP_PROFILE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Profile {
    Core,
    Worktrees,
    Tasks,
    Terminal,
    Devmap,
    Agents,
    Git,
    Team,
    Full,
}

impl Profile {
    pub const ALL_NAMES: &[&str] = &[
        "core",
        "worktrees",
        "tasks",
        "terminal",
        "devmap",
        "agents",
        "git",
        "team",
        "full",
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Worktrees => "worktrees",
            Self::Tasks => "tasks",
            Self::Terminal => "terminal",
            Self::Devmap => "devmap",
            Self::Agents => "agents",
            Self::Git => "git",
            Self::Team => "team",
            Self::Full => "full",
        }
    }

    pub fn parse_one(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "core" => Ok(Self::Core),
            "worktrees" => Ok(Self::Worktrees),
            "tasks" => Ok(Self::Tasks),
            "terminal" => Ok(Self::Terminal),
            "devmap" => Ok(Self::Devmap),
            "agents" => Ok(Self::Agents),
            "git" => Ok(Self::Git),
            "team" => Ok(Self::Team),
            "full" => Ok(Self::Full),
            other => Err(format!(
                "unknown MCP profile {other:?}; valid profiles: {}",
                Self::ALL_NAMES.join(", ")
            )),
        }
    }

    pub fn includes_tool(self, name: &str) -> bool {
        match self {
            Self::Core => CORE_TOOLS.contains(&name),
            Self::Worktrees => WORKTREE_TOOLS.contains(&name),
            Self::Tasks => TASK_TOOLS.contains(&name),
            Self::Terminal => TERMINAL_TOOLS.contains(&name),
            Self::Devmap => name.starts_with("devmap_"),
            Self::Agents => AGENT_TOOLS.contains(&name),
            Self::Git => GIT_TOOLS.contains(&name),
            Self::Team => TEAM_TOOLS.contains(&name),
            Self::Full => true,
        }
    }
}

/// A non-empty composable set of [`Profile`]s.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileSet {
    profiles: BTreeSet<Profile>,
}

impl ProfileSet {
    pub fn core() -> Self {
        let mut profiles = BTreeSet::new();
        profiles.insert(Profile::Core);
        Self { profiles }
    }

    pub fn full() -> Self {
        let mut profiles = BTreeSet::new();
        profiles.insert(Profile::Full);
        Self { profiles }
    }

    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut profiles = BTreeSet::new();
        for part in spec.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            profiles.insert(Profile::parse_one(trimmed)?);
        }
        if profiles.is_empty() {
            return Err(format!(
                "empty --profile list; valid profiles: {}",
                Profile::ALL_NAMES.join(", ")
            ));
        }
        Ok(Self { profiles })
    }

    pub fn from_env() -> Result<Self, String> {
        match crate::env_compat::var_compat(PROFILE_ENV, LEGACY_PROFILE_ENV) {
            Some(raw) if !raw.trim().is_empty() => Self::parse(&raw),
            _ => Ok(Self::core()),
        }
    }

    pub fn contains_tool(&self, name: &str) -> bool {
        self.profiles.iter().any(|p| p.includes_tool(name))
    }

    pub fn is_full(&self) -> bool {
        self.profiles.contains(&Profile::Full)
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.profiles.iter().map(|p| p.as_str()).collect()
    }
}

/// Wire presentation configuration for an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerConfig {
    pub profiles: ProfileSet,
    /// When `true`, `tools/list` includes `outputSchema` and modern `tools/call`
    /// includes `structuredContent`. When `false` (default), BOTH are omitted so
    /// strict MCP clients never see an unannounced `structuredContent`.
    pub full_schemas: bool,
    /// When `true` (default), `tools/list` uses concise `<240 B` tool descriptions
    /// (full documentation stays available via `waylode-mcp describe <tool>`).
    pub compact_descriptions: bool,
    /// Mirrors `WAYLODE_MCP_EXPOSE_LEGACY` (always `false` by default).
    pub expose_legacy: bool,
}

impl ServerConfig {
    /// Default compact wire mode (`core` profile, concise descriptions, no `outputSchema`/`structuredContent`).
    pub fn default_wire() -> Self {
        Self {
            profiles: ProfileSet::core(),
            full_schemas: false,
            compact_descriptions: true,
            expose_legacy: false,
        }
    }

    /// Resolve configuration from environment variables (`WAYLODE_MCP_PROFILE`,
    /// `WAYLODE_MCP_FULL_SCHEMAS`, `WAYLODE_MCP_EXPOSE_LEGACY`), defaulting to `core`
    /// compact wire mode.
    pub fn from_env() -> Result<Self, String> {
        let full_schemas =
            crate::env_compat::is_truthy_compat(FULL_SCHEMAS_ENV, LEGACY_FULL_SCHEMAS_ENV);
        Ok(Self {
            profiles: ProfileSet::from_env()?,
            full_schemas,
            compact_descriptions: !full_schemas,
            expose_legacy: super::expose_legacy_aliases(),
        })
    }

    /// Full compatibility configuration used by the 1-argument `mcp::run` entry point
    /// and full-catalog helpers (preserving full schema & `structuredContent` parity).
    pub fn legacy_full_compat() -> Self {
        Self {
            profiles: ProfileSet::full(),
            full_schemas: true,
            compact_descriptions: false,
            expose_legacy: super::expose_legacy_aliases(),
        }
    }
}

/// Project the full catalog into the wire `tools/list` array for `config`.
pub fn wire_tools(catalog: &[Value], config: &ServerConfig, hide_devmap: bool) -> Vec<Value> {
    let mut out = Vec::new();
    for entry in catalog {
        let Some(name) = entry["name"].as_str() else {
            continue;
        };
        if hide_devmap && super::devmap_parity::TOOL_NAMES.contains(&name) {
            continue;
        }
        if !config.profiles.contains_tool(name) {
            continue;
        }
        out.push(format_wire_entry(entry, name, config));
    }

    if config.expose_legacy {
        let canonical_snapshot = out.clone();
        for entry in &canonical_snapshot {
            if let Some(name) = entry["name"].as_str() {
                if let Some(rest) = name.strip_prefix(super::TOOL_PREFIX) {
                    let mut alias = entry.clone();
                    alias["name"] = json!(format!("{}{rest}", super::TOOL_ALIAS_PREFIX));
                    let desc = alias["description"].as_str().unwrap_or("");
                    let prefixed = format!("[DEPRECATED alias for {name}] {desc}");
                    alias["description"] = json!(if config.compact_descriptions {
                        truncate_wire_description(&prefixed)
                    } else {
                        prefixed
                    });
                    out.push(alias);
                }
            }
        }
    }

    out
}

fn format_wire_entry(entry: &Value, name: &str, config: &ServerConfig) -> Value {
    let mut tool = entry.clone();
    if let Some(obj) = tool.as_object_mut() {
        if config.compact_descriptions {
            let full = obj
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            obj.insert("description".into(), json!(concise_description(name, full)));
        }
        if !config.full_schemas {
            obj.remove("outputSchema");
        }
    }
    tool
}

/// Concise `<240 B` summary for `tools/list`. Extended guidance lives in
/// `waylode-mcp describe <tool>`.
pub fn concise_description(name: &str, full: &str) -> String {
    let custom = match name {
        "waylode_insights" => Some(
            "One-shot repo snapshot: worktrees, live agent sessions, uncommitted changes, dirty-file collisions, ledger, and code-graph health. Check each facet's ok/available flag.",
        ),
        "waylode_sessions" => Some(
            "List live agent sessions across this repo's worktrees without spawning git (caller-first, bounded by limit, with state and state_source).",
        ),
        "waylode_status" => Some(
            "Inspect repository status across worktrees, ledger freshness, and DevMap code-graph availability.",
        ),
        "waylode_active_changes" => Some(
            "List uncommitted files (path, staged, conflicted, churn) for a worktree; reports scan failures honestly.",
        ),
        "waylode_collision_risk" => Some(
            "Detect uncommitted file overlaps across worktrees, shared-worktree multi-session edits, and active file claims. Pass optional path to check one file.",
        ),
        "waylode_merge_conflicts" => Some(
            "Check pairwise committed mergeability across worktrees using quarantined git merge-tree (clean, conflict with paths, or unknown). Read-only.",
        ),
        "waylode_change_context" => Some(
            "In-flight context for one worktree: branch, dirty files, parked merge/rebase, bound task, and collisions.",
        ),
        "waylode_ledger_events" => Some(
            "Page durable ledger events (actor, tool, verdict, changes) ascending or newest-first with exact-value filters and freshness metadata.",
        ),
        "waylode_turn_checkpoints" => Some(
            "List this worktree's turn checkpoints or return a bounded secret-redacted patch for one checkpoint id. Read-only.",
        ),
        "waylode_task_view" => Some(
            "Read DevCouncil task leases, evidence, gaps, and verification runs from dc-store without acquiring a lease.",
        ),
        "waylode_add_task" => Some(
            "File or update a task on the Waylode board (trust-gated). Checks related open tasks; pass expected_revision when overwriting.",
        ),
        "waylode_import_tasks" => Some(
            "Import Markdown task briefs from the repo's tasks folder onto the Waylode board (trust-gated, idempotent).",
        ),
        "waylode_list_tasks" => Some(
            "List tasks on the Waylode board (or archive with archived:true) in board order with cursor pagination.",
        ),
        "waylode_get_task" => Some(
            "Read one Waylode board task and its canonical Markdown agent brief by task_id or item_id.",
        ),
        "waylode_complete_task" => Some(
            "Move a board task to done (evidence-gated; falls back to review if unverified), review, or in_progress (trust-gated).",
        ),
        "waylode_delete_task" => Some(
            "Soft-delete a duplicate or obsolete board task with a required reason recorded in history (trust-gated, destructive).",
        ),
        "waylode_merge_tasks" => Some(
            "Merge duplicate board tasks into one target task and soft-delete the sources with a reason (trust-gated, destructive).",
        ),
        "waylode_worktree_create" => Some(
            "Create a git branch and linked worktree with optional sparse cone, zero-copy DevMap seeding, and CoW cache sharing (trust-gated).",
        ),
        "waylode_worktree_switch" => Some(
            "Switch to an existing worktree by branch, or create one with create_if_missing (trust-gated).",
        ),
        "waylode_worktree_isolate" => Some(
            "Provision CoW build caches, DevMap store/CSR, and WorktreeOverlay sync for an existing worktree (trust-gated).",
        ),
        "waylode_worktree_prune" => Some(
            "Prune 6-point-verified integrated worktrees and branches; skips lanes with active claims or live agent sessions (trust-gated, destructive).",
        ),
        "waylode_worktree_merge" => Some(
            "Run 6-point check, quarantined conflict detection, squash/merge, and safe worktree teardown (trust-gated, destructive).",
        ),
        "waylode_worktree_claim" => Some(
            "Register or update an agent lane's worktree, sparse cone, and pre-edit file/symbol claims (trust-gated).",
        ),
        "waylode_worktree_release" => Some(
            "Release an agent lane's claim record from the shared worktree coordination bus (trust-gated).",
        ),
        "waylode_worktree_send_message" => Some(
            "Post a bounded direct or broadcast coordination message to sibling agent lanes (trust-gated).",
        ),
        "waylode_worktree_inbox" => Some(
            "Read direct and broadcast lane coordination messages strictly after since_seq. Read-only.",
        ),
        "waylode_worktree_radar" => Some(
            "Run 3-layer collision radar across worktrees: lane claims, 1-hop CSR semantic overlaps, and quarantined merge-tree conflicts.",
        ),
        "waylode_worktree_overlay_sync" => Some(
            "Synchronize a worktree's ephemeral DevMap delta overlay via Tree-sitter extraction (trust-gated).",
        ),
        "waylode_campaign_audit" => Some(
            "Audit multi-agent campaign safety invariants, lease disjointness, hash chain, and ODB seals. Read-only.",
        ),
        "waylode_browser_open" => Some(
            "Open or reload a loopback dev-server URL in the running Waylode (macOS) terminal dock. Opens only; cannot read or drive the page.",
        ),
        "waylode_terminal_spawn" => Some(
            "Spawn a scoped child terminal (shell or coding agent) inside a trusted repo in Waylode (macOS).",
        ),
        "waylode_terminal_exec" => Some(
            "Run a policy-gated shell command in a scoped child PTY, wait for OSC 133 completion, and return redacted output (macOS).",
        ),
        "waylode_terminal_open_file" => Some(
            "Open a repo-relative file in a right-hand split viewer pane beside the caller's terminal (macOS).",
        ),
        "waylode_terminal_list" => Some(
            "List scoped child terminal sessions with OSC 133 command state, OSC 7501 status, cwd, and dev-server URL (macOS).",
        ),
        "waylode_terminal_wait" => Some(
            "Wait without polling until a child PTY matches a screen pattern, finishes OSC 133, reports OSC 7501 state, or exits (macOS).",
        ),
        "waylode_terminal_read" => Some(
            "Read secret-redacted 2D vt100 screen lines or last OSC 133 block of an owned child terminal (macOS).",
        ),
        "waylode_terminal_send" => Some(
            "Send policy-gated plain-text input or Ctrl-C/Ctrl-D to an owned child terminal; ANSI escapes refused (macOS).",
        ),
        "waylode_terminal_close" => Some(
            "Terminate and close an owned child terminal session and release its concurrency slot (macOS).",
        ),
        "waylode_inbox_post" => Some(
            "Post a structured ask (decide, do, answer, review) or update to a persistent inbox thread (trust-gated).",
        ),
        "waylode_inbox_read" => Some(
            "Read persistent inbox threads, open asks, and message timelines across agents and developers.",
        ),
        "waylode_inbox_withdraw" => Some(
            "Withdraw an open structured ask when resolved independently (trust-gated).",
        ),
        "waylode_kickoff_agent" => Some(
            "Delegate a task to another agent lane, registering claims and posting a handoff thread (trust-gated).",
        ),
        "waylode_agent_register" => Some(
            "Register or update a live peer agent's identity, role, wake_mode, and optional lane claims (trust-gated).",
        ),
        "waylode_agent_peers" => Some(
            "List live and resumable peer agents across all worktrees with reconciled liveness states.",
        ),
        "waylode_agent_send" => Some(
            "Send a peer-to-peer A2A message across agent sessions with hop limits and mailbox delivery (trust-gated).",
        ),
        "waylode_agent_inbox" => Some(
            "Peek unread peer messages deduplicated across agent_bus and mailbox (pass ack:true to cross-acknowledge).",
        ),
        "waylode_agent_wait" => Some(
            "Wait up to 45s via kqueue for an incoming peer reply without busy-polling (max 4 concurrent waiters).",
        ),
        "waylode_agent_status" => Some(
            "Inspect one peer agent's reconciled liveness state, worktree, bound task, recent handoff, and unread inbox counts. Read-only.",
        ),
        "waylode_provenance" => Some(
            "Read Git verification notes, confidence decay, and base-branch reachability for a commit.",
        ),
        "waylode_landed" => Some(
            "Check whether and how a commit reached a base branch (ff, merge, squash, rebase, tree) and whether it was reverted. Read-only.",
        ),
        "devmap_status" => Some(
            "DevMap index health: generation, node/edge counts, and freshness. Call first if another DevMap query looks empty.",
        ),
        "devmap_search" => Some(
            "Find symbols by name or prefix across the indexed repository with optional path, language, and kind filters.",
        ),
        "devmap_dependencies" => Some("Outgoing code-graph edges from a file or symbol."),
        "devmap_impact" => Some("Inbound blast radius / affected callers for a symbol or file."),
        "devmap_trace" => Some("Shortest call/edge path between two symbols in the code graph."),
        "devmap_neighbors" => Some("Callers and callees for up to 16 targets in one call."),
        "devmap_dead_symbols" => Some(
            "Unreferenced symbols with confidence tiers; unavailable is reported explicitly.",
        ),
        "devmap_clones" => Some(
            "Duplicate and structurally similar code groups in the indexed repository.",
        ),
        "devmap_explore" => Some(
            "Definitions matching a query plus callers, callees, and layered blast radius.",
        ),
        "devmap_affected_tests" => Some(
            "Test files reachable through the inbound blast radius of the given targets.",
        ),
        _ => None,
    };

    let candidate = custom.unwrap_or(full);
    truncate_wire_description(candidate)
}

fn truncate_wire_description(text: &str) -> String {
    let single_line = text.lines().next().unwrap_or(text).trim();
    if single_line.len() < MAX_WIRE_DESCRIPTION_BYTES {
        return single_line.to_string();
    }
    // Truncate cleanly at a UTF-8 word boundary strictly below MAX_WIRE_DESCRIPTION_BYTES.
    let limit = MAX_WIRE_DESCRIPTION_BYTES.saturating_sub(4);
    let mut end = 0;
    for (idx, ch) in single_line.char_indices() {
        let next = idx + ch.len_utf8();
        if next > limit {
            break;
        }
        end = next;
    }
    let slice = &single_line[..end];
    let cut = slice
        .rfind(' ')
        .filter(|&pos| pos > limit / 2)
        .unwrap_or(end);
    format!("{}...", slice[..cut].trim_end_matches(['.', ',', ';', ' ']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_set_parses_single_and_composed_names_and_rejects_invalid() {
        let core = ProfileSet::parse("core").expect("core parses");
        assert_eq!(core.names(), vec!["core"]);
        assert!(!core.is_full());

        let combo = ProfileSet::parse(" worktrees , core , git ").expect("combo parses");
        assert_eq!(combo.names(), vec!["core", "worktrees", "git"]);
        assert!(combo.contains_tool("waylode_insights"));
        assert!(combo.contains_tool("waylode_worktree_merge"));
        assert!(combo.contains_tool("waylode_provenance"));
        assert!(!combo.contains_tool("waylode_terminal_spawn"));

        let full = ProfileSet::parse("full").expect("full parses");
        assert!(full.is_full());
        assert!(full.contains_tool("any_tool_name"));

        assert!(ProfileSet::parse("").is_err());
        assert!(ProfileSet::parse(" , ").is_err());
        assert!(ProfileSet::parse("core,bogus").is_err());
    }

    #[test]
    fn default_core_profile_returns_12_tools_under_25kb_with_no_output_schema() {
        let cfg = ServerConfig::default_wire();
        let projected = wire_tools(super::super::catalog(), &cfg, false);
        assert_eq!(projected.len(), 12, "core profile must expose 12 tools");
        for tool in &projected {
            let name = tool["name"].as_str().unwrap();
            let desc = tool["description"].as_str().unwrap();
            assert!(
                desc.len() < MAX_WIRE_DESCRIPTION_BYTES,
                "{name} description is {} bytes (>= {MAX_WIRE_DESCRIPTION_BYTES})",
                desc.len()
            );
            assert!(
                tool.get("outputSchema").is_none(),
                "{name} must omit outputSchema in default compact mode"
            );
        }
        let compact = serde_json::to_string(&json!({ "tools": projected })).unwrap();
        assert!(
            compact.len() < 25_000,
            "default core tools/list payload is {} bytes (>= 25 KB)",
            compact.len()
        );
    }

    #[test]
    fn full_profile_with_full_schemas_restores_all_86_tools_with_output_schema() {
        let cfg = ServerConfig {
            profiles: ProfileSet::full(),
            full_schemas: true,
            compact_descriptions: false,
            expose_legacy: false,
        };
        let projected = wire_tools(super::super::catalog(), &cfg, false);
        assert_eq!(projected.len(), 86);
        for tool in &projected {
            assert!(
                tool.get("outputSchema").is_some(),
                "{} should include outputSchema when full_schemas=true",
                tool["name"]
            );
        }
    }

    #[test]
    fn no_devmap_and_expose_legacy_compose_with_profiles() {
        let cfg = ServerConfig {
            profiles: ProfileSet::core(),
            full_schemas: false,
            compact_descriptions: true,
            expose_legacy: true,
        };
        let projected = wire_tools(super::super::catalog(), &cfg, true);
        // Core has 8 waylode_* tools + 4 devmap_* tools.
        // With hide_devmap=true, only the 8 waylode_* tools remain, and expose_legacy=true
        // adds 8 gitpulse_* aliases -> 16 entries total.
        assert_eq!(projected.len(), 16);
        assert!(projected
            .iter()
            .all(|t| !t["name"].as_str().unwrap().starts_with("devmap_")));
        assert!(projected
            .iter()
            .any(|t| t["name"].as_str().unwrap() == "gitpulse_insights"));
    }
}
