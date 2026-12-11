//! Composable MCP tool profiles, compact wire serializer, and per-session state.
//!
//! Default `tools/list` serves the `core` profile (12 essential tools) plus the
//! ungated `waylode_tools_manage` meta-tool, concise `<240 B` descriptions, and
//! omits `outputSchema` (and `structuredContent` on `tools/call`) unless
//! `--full-schemas` is enabled — cutting initial `tools/list` wire bytes by
//! more than 85% while letting agents progressively activate specialized
//! profiles mid-session via `notifications/tools/list_changed`.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::RwLock;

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

/// Ungated meta-tool always exposed on the wire so clients can list profiles,
/// search inactive tools, inspect full schemas, and activate/deactivate profiles.
pub const META_TOOL_NAME: &str = "waylode_tools_manage";

/// Whether this binary was compiled with the DevMap parse frontend required by
/// `devmap_preview`. `waylode-mcp` is parser-free, so `devmap_preview` is
/// auto-omitted from `tools/list` (still answering cleanly if explicitly called).
pub const PARSE_FRONTEND_COMPILED: bool = false;

/// Retired duplicate `waylode_codeintel_*` aliases omitted from default `tools/list`.
/// Explicit calls still route through `canonical_tool_name()` to `devmap_*`.
pub const RETIRED_CODEINTEL_ALIASES: &[&str] = &[
    "waylode_codeintel_search",
    "waylode_codeintel_impact",
    "waylode_codeintel_dependencies",
    "waylode_codeintel_trace",
    "waylode_codeintel_dead_symbols",
    "waylode_codeintel_suspects",
];

/// macOS-only desktop mailbox tools auto-omitted on Linux and Windows.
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

/// The 12 essential tools exposed by default under `--profile core` (plus
/// [`META_TOOL_NAME`] = 13 tools total).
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

pub const TERMINAL_TOOLS: &[&str] = MACOS_ONLY_TOOLS;

pub const AGENT_TOOLS: &[&str] = &[
    "waylode_sessions",
    "waylode_inbox_post",
    "waylode_inbox_read",
    "waylode_inbox_withdraw",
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
    "waylode_inbox_answer",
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
];

/// Named composable profiles accepted by `--profile <list>`, `WAYLODE_MCP_PROFILE`,
/// and `waylode_tools_manage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Profile {
    Core,
    Worktrees,
    Tasks,
    Terminal,
    Devmap,
    Agents,
    Git,
    Full,
}

impl Profile {
    pub const ALL: &[Self] = &[
        Self::Core,
        Self::Worktrees,
        Self::Tasks,
        Self::Terminal,
        Self::Devmap,
        Self::Agents,
        Self::Git,
        Self::Full,
    ];

    pub const ALL_NAMES: &[&str] = &[
        "core",
        "worktrees",
        "tasks",
        "terminal",
        "devmap",
        "agents",
        "git",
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
            Self::Full => "full",
        }
    }

    pub const fn summary(self) -> &'static str {
        match self {
            Self::Core => "12 essential repo insights, tasks, and DevMap code-search tools",
            Self::Worktrees => {
                "Worktree lifecycle, claims, radar, landing, stacks, and checkpoints"
            }
            Self::Tasks => "Full Waylode task board and DevCouncil task inspection",
            Self::Terminal => "macOS desktop terminal PTY orchestration and browser dock",
            Self::Devmap => "Full DevMap code-graph navigation, impact, traces, and clones",
            Self::Agents => "Multi-agent A2A messaging, handoffs, inbox, host load, and teardown",
            Self::Git => "Git status, merge conflicts, ledger events, checkpoints, and provenance",
            Self::Full => "All enabled tools permitted by tools.json on this platform",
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
            Self::Full => true,
        }
    }

    /// Primary `McpFamily` gate corresponding to this profile, if one exists.
    /// When the operator disables this family in `tools.json`, activating the
    /// profile is rejected with a remediation hint rather than silently
    /// succeeding with only peripheral cross-family tools.
    pub const fn primary_mcp_family(self) -> Option<crate::tool_config::McpFamily> {
        use crate::tool_config::McpFamily;
        match self {
            Self::Worktrees => Some(McpFamily::Worktrees),
            Self::Tasks => Some(McpFamily::Tasks),
            Self::Devmap => Some(McpFamily::Devmap),
            Self::Terminal => Some(McpFamily::Terminal),
            Self::Core | Self::Agents | Self::Git | Self::Full => None,
        }
    }
}

/// Non-full profile names that include `name`.
pub fn profiles_for_tool(name: &str) -> Vec<&'static str> {
    if name == META_TOOL_NAME {
        return vec!["always"];
    }
    Profile::ALL
        .iter()
        .copied()
        .filter(|p| *p != Profile::Full && p.includes_tool(name))
        .map(Profile::as_str)
        .collect()
}

/// A non-empty composable set of [`Profile`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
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
        name == META_TOOL_NAME || self.profiles.iter().any(|p| p.includes_tool(name))
    }

    pub fn contains_profile(&self, profile: Profile) -> bool {
        self.profiles.contains(&profile)
    }

    pub fn is_full(&self) -> bool {
        self.profiles.contains(&Profile::Full)
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.profiles.iter().map(|p| p.as_str()).collect()
    }

    /// Add `profile` to the active set. Returns `true` if it was not already present.
    pub fn activate(&mut self, profile: Profile) -> bool {
        self.profiles.insert(profile)
    }

    /// Remove `profile` from the active set, preserving [`Profile::Core`] if the
    /// set would otherwise become empty. Returns `true` if the set changed.
    pub fn deactivate(&mut self, profile: Profile) -> bool {
        let before = self.profiles.clone();
        self.profiles.remove(&profile);
        if self.profiles.is_empty() {
            self.profiles.insert(Profile::Core);
        }
        self.profiles != before
    }
}

/// Wire presentation configuration for an MCP server or CLI `tools` listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub profiles: ProfileSet,
    /// When `true`, `tools/list` includes `outputSchema` and modern `tools/call`
    /// includes `structuredContent`. When `false` (default), BOTH are omitted so
    /// strict MCP `2025-11-25` clients never see an unannounced `structuredContent`.
    pub full_schemas: bool,
    /// When `true` (default), `tools/list` uses concise `<240 B` tool descriptions
    /// (full documentation stays available via `waylode_tools_manage` and `waylode-mcp describe`).
    pub compact_descriptions: bool,
    /// Mirrors `WAYLODE_MCP_EXPOSE_LEGACY` (always `false` by default).
    pub expose_legacy: bool,
    /// When `true` (live stdio sessions), `tools/list` omits long `TOOLS_TTL_MS`
    /// caching so clients do not serve stale cached lists after `list_changed`.
    pub dynamic_profiles: bool,
}

impl ServerConfig {
    /// Default compact wire mode (`core` profile, concise descriptions, no `outputSchema`/`structuredContent`).
    pub fn default_wire() -> Self {
        Self {
            profiles: ProfileSet::core(),
            full_schemas: false,
            compact_descriptions: true,
            expose_legacy: false,
            dynamic_profiles: true,
        }
    }

    /// Resolve configuration from environment variables (`WAYLODE_MCP_PROFILE`,
    /// `WAYLODE_MCP_FULL_SCHEMAS`, `WAYLODE_MCP_EXPOSE_LEGACY`), defaulting to `core`
    /// compact wire mode with dynamic profile activation enabled.
    pub fn from_env() -> Result<Self, String> {
        Ok(Self {
            profiles: ProfileSet::from_env()?,
            full_schemas: crate::env_compat::is_truthy_compat(
                FULL_SCHEMAS_ENV,
                LEGACY_FULL_SCHEMAS_ENV,
            ),
            compact_descriptions: true,
            expose_legacy: super::expose_legacy_aliases(),
            dynamic_profiles: true,
        })
    }

    /// Full compatibility configuration used by the legacy 1-argument `mcp::run`
    /// entry point (tests exercising static full-schema & `structuredContent` parity).
    pub fn legacy_full_compat() -> Self {
        Self {
            profiles: ProfileSet::full(),
            full_schemas: true,
            compact_descriptions: false,
            expose_legacy: super::expose_legacy_aliases(),
            dynamic_profiles: false,
        }
    }
}

/// Thread-safe per-session MCP configuration holding mutable active [`ProfileSet`].
///
/// Created once per stdio session in `waylode-mcp` and shared across worker
/// threads so `waylode_tools_manage` can activate or deactivate profiles at
/// runtime without restarting the server.
pub struct SessionState {
    config: RwLock<ServerConfig>,
}

impl SessionState {
    pub fn new(config: ServerConfig) -> Self {
        Self {
            config: RwLock::new(config),
        }
    }

    pub fn snapshot(&self) -> ServerConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn with_config_mut<R>(&self, f: impl FnOnce(&mut ServerConfig) -> R) -> R {
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

pub fn is_retired_codeintel_alias(name: &str) -> bool {
    RETIRED_CODEINTEL_ALIASES.contains(&name)
}

pub fn is_macos_only_tool(name: &str) -> bool {
    MACOS_ONLY_TOOLS.contains(&name)
}

/// Returns whether a catalog entry is eligible on this platform/environment
/// (ignoring active profile membership and `tools.json` family gates).
pub fn is_platform_eligible(
    name: &str,
    expose_legacy: bool,
    hide_devmap: bool,
    target_is_macos: bool,
    parse_frontend_compiled: bool,
) -> bool {
    if is_retired_codeintel_alias(name) && !expose_legacy {
        return false;
    }
    if hide_devmap && super::devmap_parity::TOOL_NAMES.contains(&name) {
        return false;
    }
    if name == "devmap_preview" && !parse_frontend_compiled {
        return false;
    }
    if !target_is_macos && is_macos_only_tool(name) {
        return false;
    }
    true
}

/// Project the full catalog into the wire `tools/list` array for `config`,
/// filtering out platform-inapplicable tools and any tool refused by
/// `crate::tool_config::mcp_tool_refusal`.
pub fn wire_tools(catalog: &[Value], config: &ServerConfig) -> Vec<Value> {
    wire_tools_for_target(
        catalog,
        config,
        cfg!(target_os = "macos"),
        PARSE_FRONTEND_COMPILED,
    )
}

/// Platform- and parser-parameterized projection used by [`wire_tools`] and tests.
pub fn wire_tools_for_target(
    catalog: &[Value],
    config: &ServerConfig,
    target_is_macos: bool,
    parse_frontend_compiled: bool,
) -> Vec<Value> {
    let hide_devmap = super::suppress_devmap_tools();
    let mut out = Vec::new();
    for entry in catalog {
        let Some(name) = entry["name"].as_str() else {
            continue;
        };
        if !is_platform_eligible(
            name,
            config.expose_legacy,
            hide_devmap,
            target_is_macos,
            parse_frontend_compiled,
        ) {
            continue;
        }
        if crate::tool_config::mcp_tool_refusal(name).is_some() {
            continue;
        }
        if !config.profiles.contains_tool(name) {
            continue;
        }
        let formatted = format_wire_entry(entry, name, config);
        out.push(formatted);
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
/// `waylode_tools_manage` (`action: "describe"`) and `waylode-mcp describe <tool>`.
pub fn concise_description(name: &str, full: &str) -> String {
    let custom = match name {
        "waylode_tools_manage" => Some(
            "List MCP tool profiles, search inactive tools, describe any tool's full schema, or activate/deactivate profiles for this session.",
        ),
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
        "devmap_dependencies" => Some(
            "Outgoing code-graph edges from a file or symbol.",
        ),
        "devmap_impact" => Some(
            "Inbound blast radius / affected callers for a symbol or file.",
        ),
        "devmap_trace" => Some(
            "Shortest call/edge path between two symbols in the code graph.",
        ),
        "devmap_neighbors" => Some(
            "Callers and callees for up to 16 targets in one call.",
        ),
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
        "devmap_ask_evidence" => Some(
            "Verify code-graph claims and return grounded symbol/edge evidence for a target.",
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
