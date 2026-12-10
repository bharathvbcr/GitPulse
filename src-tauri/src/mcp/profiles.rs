//! Composable MCP tool profiles and workspace repository allowlist.
//!
//! Enforces `WAYLODE_MCP_PROFILE` (filtering both `tools/list` and server-side
//! `tools/call`) and optional `WAYLODE_MCP_ALLOWED_REPOS` workspace allowlisting.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

/// Environment variable selecting comma-separated MCP profiles.
pub const PROFILE_ENV: &str = "WAYLODE_MCP_PROFILE";
/// Legacy spelling for [`PROFILE_ENV`].
pub const LEGACY_PROFILE_ENV: &str = "GITPULSE_MCP_PROFILE";

/// Optional OS-path-list (`:` on Unix, `;` on Windows) workspace allowlist
/// restricting which `repo_path` roots `waylode-mcp` will serve on `tools/call`.
pub const ALLOWED_REPOS_ENV: &str = "WAYLODE_MCP_ALLOWED_REPOS";
/// Legacy spelling for [`ALLOWED_REPOS_ENV`].
pub const LEGACY_ALLOWED_REPOS_ENV: &str = "GITPULSE_MCP_ALLOWED_REPOS";

/// macOS-only desktop mailbox tools.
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

/// The 12 essential tools exposed under `--profile core`.
pub const CORE_TOOLS: &[&str] = &[
    "waylode_insights",
    "waylode_collision_risk",
    "waylode_active_changes",
    "waylode_sessions",
    "waylode_list_tasks",
    "waylode_add_task",
    "waylode_complete_task",
    "waylode_agent_explain",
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
    "waylode_sync_email",
    "waylode_propose_task_triage",
];

pub const TERMINAL_TOOLS: &[&str] = MACOS_ONLY_TOOLS;

pub const AGENT_TOOLS: &[&str] = &[
    "waylode_open_repos",
    "waylode_sessions",
    "waylode_agent_explain",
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
    "waylode_features",
    "waylode_open_repos",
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

/// Named composable profiles accepted by `WAYLODE_MCP_PROFILE`.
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
                "empty MCP profile list; valid profiles: {}",
                Profile::ALL_NAMES.join(", ")
            ));
        }
        Ok(Self { profiles })
    }

    /// Reads `WAYLODE_MCP_PROFILE` (or legacy `GITPULSE_MCP_PROFILE`), defaulting
    /// to [`ProfileSet::full`] when unset so existing callers stay compatible.
    pub fn from_env() -> Result<Self, String> {
        match crate::env_compat::var_compat(PROFILE_ENV, LEGACY_PROFILE_ENV) {
            Some(raw) if !raw.trim().is_empty() => Self::parse(&raw),
            _ => Ok(Self::full()),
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

/// Server-side MCP profile and workspace allowlist configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub profiles: ProfileSet,
    /// Optional workspace allowlist restricting `repo_path` on `tools/call`.
    /// Empty means no additional allowlist beyond `repository_trust::require`.
    pub repo_allowlist: Vec<PathBuf>,
}

impl ServerConfig {
    /// Resolve configuration from environment variables (`WAYLODE_MCP_PROFILE`,
    /// `WAYLODE_MCP_ALLOWED_REPOS`).
    pub fn from_env() -> Result<Self, String> {
        let repo_allowlist =
            crate::env_compat::var_compat(ALLOWED_REPOS_ENV, LEGACY_ALLOWED_REPOS_ENV)
                .map(|raw| {
                    std::env::split_paths(&raw)
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
                        .collect()
                })
                .unwrap_or_default();
        Ok(Self {
            profiles: ProfileSet::from_env()?,
            repo_allowlist,
        })
    }

    /// Full-catalog configuration with no additional repo allowlist.
    pub fn legacy_full_compat() -> Self {
        Self {
            profiles: ProfileSet::full(),
            repo_allowlist: Vec::new(),
        }
    }

    /// Checks whether `repo_path` is permitted under [`Self::repo_allowlist`].
    /// When the allowlist is empty, returns `Ok(())`. Otherwise `repo_path` must
    /// be an absolute path resolving inside at least one allowlisted root.
    pub fn check_repo_allowed(&self, repo_path: &str) -> Result<(), String> {
        if self.repo_allowlist.is_empty() {
            return Ok(());
        }
        let target = resolve_for_allowlist(Path::new(repo_path))?;
        let allowed = self.repo_allowlist.iter().any(|root| {
            let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            target.starts_with(&canonical_root)
        });
        if allowed {
            Ok(())
        } else {
            Err(format!(
                "Permission denied: repo_path '{repo_path}' is outside the configured MCP workspace allowlist"
            ))
        }
    }
}

fn resolve_for_allowlist(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "Permission denied: repo_path '{}' must be an absolute path",
            path.display()
        ));
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Ok(canon);
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "Permission denied: repo_path '{}' must not contain '..' segments",
            path.display()
        ));
    }
    let mut suffix = Vec::new();
    let mut cursor = path;
    while !cursor.exists() {
        let Some(name) = cursor.file_name() else {
            return Err(format!(
                "Permission denied: repo_path '{}' could not be resolved",
                path.display()
            ));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return Err(format!(
                "Permission denied: repo_path '{}' could not be resolved",
                path.display()
            ));
        };
        cursor = parent;
    }
    let mut base = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}
