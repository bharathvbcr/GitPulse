//! Launch-time MCP caller access policy for `waylode-mcp` in `GitPulse`.
//!
//! Enforces three immutable launch-time controls on every `tools/call` (and
//! filters `tools/list` accordingly):
//! 1. **Profile scope** (`WAYLODE_MCP_PROFILE` / `GITPULSE_MCP_PROFILE`): e.g.
//!    `core` vs `full` (default `full` when unset).
//! 2. **Immutable caller role** (`WAYLODE_MCP_ROLE` / `GITPULSE_MCP_ROLE`):
//!    `read_only`, `standard` (default), or `admin`.
//! 3. **Canonicalized `repo_path` allowlist** (`WAYLODE_MCP_ALLOWED_REPOS` /
//!    `GITPULSE_MCP_ALLOWED_REPOS`): restricts all repository-scoped tool calls
//!    to canonicalized roots permitted at launch.
//!
//! Every refusal emits a structured `PERMISSION_DENIED:` error and writes a
//! `security_audit` log entry.

use serde_json::Value;
use std::path::{Component, Path, PathBuf};

pub const PROFILE_ENV: &str = "WAYLODE_MCP_PROFILE";
pub const LEGACY_PROFILE_ENV: &str = "GITPULSE_MCP_PROFILE";
pub const CALLER_ROLE_ENV: &str = "WAYLODE_MCP_ROLE";
pub const LEGACY_CALLER_ROLE_ENV: &str = "GITPULSE_MCP_ROLE";
pub const ALLOWED_REPOS_ENV: &str = "WAYLODE_MCP_ALLOWED_REPOS";
pub const LEGACY_ALLOWED_REPOS_ENV: &str = "GITPULSE_MCP_ALLOWED_REPOS";

/// Core read-focused tool allowlist when `WAYLODE_MCP_PROFILE=core` is active.
/// Excludes terminal orchestration, browser preview, agent kickoff/delivery,
/// and destructive/admin tools.
const CORE_PROFILE_TOOLS: &[&str] = &[
    "waylode_status",
    "waylode_repo_status",
    "waylode_diff",
    "waylode_log",
    "waylode_branches",
    "waylode_worktrees",
    "waylode_insights",
    "waylode_tasks",
    "waylode_add_task",
    "waylode_complete_task",
    "waylode_open_repos",
    "waylode_git_status",
    "waylode_git_diff",
    "waylode_git_log",
];

/// Immutable launch-time caller role enforced on every `tools/call`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallerRole {
    /// Only tools marked `annotations.readOnlyHint == true` may execute.
    ReadOnly,
    /// Standard developer/agent role: tools permitted by the active profile.
    #[default]
    Standard,
    /// Administrative role: tools permitted by the active profile.
    Admin,
}

impl CallerRole {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_only" | "readonly" | "observer" => Ok(Self::ReadOnly),
            "standard" | "default" | "agent" => Ok(Self::Standard),
            "admin" | "controller" => Ok(Self::Admin),
            other => Err(format!(
                "unknown MCP caller role '{other}' (expected read_only, standard, or admin)"
            )),
        }
    }

    pub fn from_env() -> Result<Self, String> {
        match crate::env_compat::var_compat(CALLER_ROLE_ENV, LEGACY_CALLER_ROLE_ENV)
            .filter(|s| !s.trim().is_empty())
        {
            Some(raw) => Self::parse(&raw),
            None => Ok(Self::Standard),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Standard => "standard",
            Self::Admin => "admin",
        }
    }
}

/// Active MCP tool profile scope.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProfileScope {
    #[default]
    Full,
    Core,
    Custom(Vec<String>),
}

impl ProfileScope {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().to_ascii_lowercase();
        match trimmed.as_str() {
            "" | "full" | "all" => Ok(Self::Full),
            "core" => Ok(Self::Core),
            other => {
                let names: Vec<String> = other
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if names.is_empty() {
                    Ok(Self::Full)
                } else {
                    Ok(Self::Custom(names))
                }
            }
        }
    }

    pub fn from_env() -> Result<Self, String> {
        match crate::env_compat::var_compat(PROFILE_ENV, LEGACY_PROFILE_ENV) {
            Some(raw) => Self::parse(&raw),
            None => Ok(Self::Full),
        }
    }

    pub fn contains_tool(&self, canonical_name: &str) -> bool {
        match self {
            Self::Full => true,
            Self::Core => CORE_PROFILE_TOOLS.contains(&canonical_name),
            Self::Custom(allowed) => allowed.iter().any(|entry| {
                entry == "full"
                    || entry == "all"
                    || (entry == "core" && CORE_PROFILE_TOOLS.contains(&canonical_name))
                    || entry == canonical_name
            }),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Full => "full".to_string(),
            Self::Core => "core".to_string(),
            Self::Custom(v) => v.join(","),
        }
    }
}

/// Immutable launch-time MCP access policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAccessPolicy {
    pub profile: ProfileScope,
    pub caller_role: CallerRole,
    pub allowed_repos: Vec<PathBuf>,
    pub repo_allowlist_enforced: bool,
}

impl McpAccessPolicy {
    /// Permissive default matching pre-policy `GitPulse` behavior when no
    /// restricting environment variables are configured.
    pub fn permissive_default() -> Self {
        Self {
            profile: ProfileScope::Full,
            caller_role: CallerRole::Standard,
            allowed_repos: Vec::new(),
            repo_allowlist_enforced: false,
        }
    }

    /// Loads an immutable policy from launch-time environment variables.
    pub fn from_env() -> Result<Self, String> {
        let profile = ProfileScope::from_env()?;
        let caller_role = CallerRole::from_env()?;
        let (allowed_repos, repo_allowlist_enforced) =
            match crate::env_compat::var_compat(ALLOWED_REPOS_ENV, LEGACY_ALLOWED_REPOS_ENV) {
                Some(raw) => {
                    let mut roots = Vec::new();
                    for part in split_repo_list(&raw) {
                        if let Some(canon) = canonicalize_or_normalize(Path::new(part)) {
                            roots.push(canon);
                        }
                    }
                    (roots, true)
                }
                None => (Vec::new(), false),
            };
        Ok(Self {
            profile,
            caller_role,
            allowed_repos,
            repo_allowlist_enforced,
        })
    }

    /// Filters `tools/list` entries so restricted callers only see permitted tools.
    pub fn filter_tools(&self, catalog: Vec<Value>) -> Vec<Value> {
        catalog
            .into_iter()
            .filter(|tool| {
                let Some(name) = tool.get("name").and_then(Value::as_str) else {
                    return false;
                };
                let canonical = super::canonical_tool_name(name);
                if !self.profile.contains_tool(&canonical) {
                    return false;
                }
                if self.caller_role == CallerRole::ReadOnly && !tool_is_read_only(tool) {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Authorizes a single `tools/call` invocation before `handle_tool_call` runs.
    pub fn authorize_tool_call(&self, name: &str, arguments: &Value) -> Result<(), String> {
        let canonical = super::canonical_tool_name(name);
        let caller = format!(
            "mcp(role={},profile={})",
            self.caller_role.as_str(),
            self.profile.label()
        );

        if !self.profile.contains_tool(&canonical) {
            return Err(crate::terminal::host::auth::audit_denied(
                "waylode-mcp",
                &caller,
                name,
                &format!(
                    "tool '{canonical}' is outside active MCP profile '{}'",
                    self.profile.label()
                ),
            ));
        }

        let catalog = super::tools();
        let schema_entry = catalog.iter().find(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| super::canonical_tool_name(n) == canonical)
        });

        if self.caller_role == CallerRole::ReadOnly {
            let is_ro = schema_entry.is_some_and(tool_is_read_only);
            if !is_ro {
                return Err(crate::terminal::host::auth::audit_denied(
                    "waylode-mcp",
                    &caller,
                    name,
                    "caller role 'read_only' prohibits non-read-only tools",
                ));
            }
        }

        if self.repo_allowlist_enforced {
            let path_fields = ["repo_path", "worktree_path", "target_repo_path"];
            let mut saw_any_path = false;
            for field in path_fields {
                if let Some(raw) = arguments
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    saw_any_path = true;
                    if !self.is_path_allowed(Path::new(raw)) {
                        return Err(crate::terminal::host::auth::audit_denied(
                            "waylode-mcp",
                            &caller,
                            name,
                            &format!("{field} '{raw}' is outside the allowed repository allowlist"),
                        ));
                    }
                }
            }
            let tool_takes_repo_path = schema_entry
                .and_then(|e| e.pointer("/inputSchema/properties/repo_path"))
                .is_some();
            if tool_takes_repo_path && !saw_any_path {
                return Err(crate::terminal::host::auth::audit_denied(
                    "waylode-mcp",
                    &caller,
                    name,
                    "repo_path is required when repository allowlist is enforced",
                ));
            }
        }

        Ok(())
    }

    fn is_path_allowed(&self, candidate: &Path) -> bool {
        if self.allowed_repos.is_empty() {
            return false;
        }
        let Some(canon) = canonicalize_or_normalize(candidate) else {
            return false;
        };
        self.allowed_repos
            .iter()
            .any(|allowed| canon == *allowed || canon.starts_with(allowed))
    }
}

fn tool_is_read_only(tool: &Value) -> bool {
    tool.pointer("/annotations/readOnlyHint")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn split_repo_list(raw: &str) -> Vec<&str> {
    raw.split([',', ':'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Canonicalizes `path` if it exists; otherwise canonicalizes its nearest
/// existing ancestor and appends the normalized remaining components.
fn canonicalize_or_normalize(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    let mut current = path.to_path_buf();
    let mut tail = Vec::new();
    while !current.exists() {
        let name = current.file_name()?.to_os_string();
        tail.push(name);
        if !current.pop() {
            break;
        }
    }
    let mut base = std::fs::canonicalize(&current).ok()?;
    for seg in tail.into_iter().rev() {
        let seg_path = Path::new(&seg);
        for comp in seg_path.components() {
            match comp {
                Component::Normal(n) => base.push(n),
                Component::CurDir => {}
                Component::ParentDir => {
                    base.pop();
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
    }
    Some(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn core_profile_rejects_terminal_spawn_and_allows_status() {
        let policy = McpAccessPolicy {
            profile: ProfileScope::Core,
            caller_role: CallerRole::Standard,
            allowed_repos: Vec::new(),
            repo_allowlist_enforced: false,
        };
        let err = policy
            .authorize_tool_call("waylode_terminal_spawn", &json!({}))
            .expect_err("terminal_spawn must be blocked in core profile");
        assert!(err.starts_with("PERMISSION_DENIED:"), "{err}");
        assert!(policy
            .authorize_tool_call("waylode_status", &json!({}))
            .is_ok());
    }

    #[test]
    fn readonly_role_rejects_mutating_tools() {
        let policy = McpAccessPolicy {
            profile: ProfileScope::Full,
            caller_role: CallerRole::ReadOnly,
            allowed_repos: Vec::new(),
            repo_allowlist_enforced: false,
        };
        let err = policy
            .authorize_tool_call("waylode_add_task", &json!({ "repo_path": "/tmp" }))
            .expect_err("add_task must be blocked for read_only role");
        assert!(err.starts_with("PERMISSION_DENIED:"), "{err}");
    }

    #[test]
    fn repo_allowlist_enforces_canonical_containment() {
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let allowed_canon = allowed.path().canonicalize().unwrap();
        let policy = McpAccessPolicy {
            profile: ProfileScope::Full,
            caller_role: CallerRole::Standard,
            allowed_repos: vec![allowed_canon.clone()],
            repo_allowlist_enforced: true,
        };
        assert!(policy
            .authorize_tool_call(
                "waylode_status",
                &json!({ "repo_path": allowed_canon.to_string_lossy() })
            )
            .is_ok());
        let err = policy
            .authorize_tool_call(
                "waylode_status",
                &json!({ "repo_path": outside.path().to_string_lossy() }),
            )
            .expect_err("outside repo must be blocked");
        assert!(err.starts_with("PERMISSION_DENIED:"), "{err}");
    }
}
