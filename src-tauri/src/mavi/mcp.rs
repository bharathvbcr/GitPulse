// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only inspection of workspace MCP declarations (`.mcp.json`, `mcp.json`),
//! Manvi's operator authorization store (`mcp-trust.json`), and whether
//! `--strict-mcp-config` is enforced on managed runs.
//!
//! Nothing here ever writes `mcp-trust.json`, approves an untrusted workspace
//! server, or spawns any command declared in a checked-out repository.

use crate::fs_entry::read_bounded_nofollow;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: usize = 256 * 1024;
const MAX_WORKSPACE_SERVERS: usize = 100;
const MAX_LABEL_CHARS: usize = 160;

/// One MCP server declared in the repository's `.mcp.json` or `mcp.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviMcpWorkspaceServer {
    pub name: String,
    /// Relative config file where the server was declared (e.g. `.mcp.json`).
    pub config_file: String,
    /// Transport summary (`stdio` or `http`), never raw secret headers.
    pub transport: String,
    /// Whether an entry in `mcp-trust.json` authorizes this server name.
    pub authorized: bool,
}

/// Read-only MCP policy and workspace trust snapshot for the Mavi MCP drawer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviMcpContext {
    /// True when managed Manvi sessions enforce `--strict-mcp-config`, hiding
    /// local user MCP servers unless explicitly attached.
    pub strict_mcp_config: bool,
    /// Workspace MCP servers declared in `.mcp.json` / `mcp.json` and whether
    /// each is authorized in `mcp-trust.json`.
    pub workspace_servers: Vec<MaviMcpWorkspaceServer>,
    /// Whether `mcp-trust.json` was found on disk.
    pub trust_file_present: bool,
}

#[derive(Debug, Deserialize)]
struct TrustFile {
    #[serde(default)]
    authorized: Vec<TrustEntry>,
}

#[derive(Debug, Deserialize)]
struct TrustEntry {
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    name: String,
}

fn bounded_label(raw: &str) -> String {
    let redacted = crate::ledger::redact::full_text(raw);
    redacted.trim().chars().take(MAX_LABEL_CHARS).collect()
}

/// Resolves the `mcp-trust.json` path matching `Manvi/manvi/mcp/manager.go`.
fn resolve_trust_file_path(
    env_override: Option<&str>,
    config_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = env_override.map(str::trim).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let base = config_dir?;
    let manvi_candidate = base.join("manvi").join("mcp-trust.json");
    if manvi_candidate.is_file() {
        return Some(manvi_candidate);
    }
    let root_candidate = base.join("mcp-trust.json");
    if root_candidate.is_file() {
        return Some(root_candidate);
    }
    None
}

fn read_authorized_names(trust_file: Option<&Path>) -> (HashSet<String>, bool) {
    let Some(path) = trust_file else {
        return (HashSet::new(), false);
    };
    let Ok(bytes) = read_bounded_nofollow(path, MAX_CONFIG_BYTES) else {
        return (HashSet::new(), false);
    };
    let Ok(parsed) = serde_json::from_slice::<TrustFile>(&bytes) else {
        return (HashSet::new(), true);
    };
    let mut names = HashSet::new();
    for entry in parsed.authorized {
        let name = entry.name.trim();
        if !name.is_empty() && !entry.fingerprint.trim().is_empty() {
            names.insert(name.to_owned());
        }
    }
    (names, true)
}

fn read_workspace_servers(
    repo_root: &Path,
    authorized_names: &HashSet<String>,
) -> Vec<MaviMcpWorkspaceServer> {
    let Ok(canon_root) = std::fs::canonicalize(repo_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for rel in [".mcp.json", "mcp.json"] {
        let candidate = canon_root.join(rel);
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
            continue;
        }
        let Ok(bytes) = read_bounded_nofollow(&canon_file, MAX_CONFIG_BYTES) else {
            continue;
        };
        let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        for section in ["mcpServers", "servers"] {
            let Some(map) = doc.get(section).and_then(Value::as_object) else {
                continue;
            };
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                if out.len() >= MAX_WORKSPACE_SERVERS {
                    return out;
                }
                let clean_name = bounded_label(key);
                if clean_name.is_empty() || !seen.insert(clean_name.clone()) {
                    continue;
                }
                let entry = map.get(key);
                let transport = match entry.and_then(|v| v.get("url")).and_then(Value::as_str) {
                    Some(_) => "http".to_owned(),
                    None => entry
                        .and_then(|v| v.get("type"))
                        .and_then(Value::as_str)
                        .map(bounded_label)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "stdio".to_owned()),
                };
                out.push(MaviMcpWorkspaceServer {
                    authorized: authorized_names.contains(&clean_name),
                    name: clean_name,
                    config_file: rel.to_owned(),
                    transport,
                });
            }
        }
    }
    out
}

fn current_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"));
    }
    #[cfg(target_os = "windows")]
    {
        return std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".config"))
    }
}

/// Inspects workspace MCP declarations and `mcp-trust.json` authorization
/// status for a local repository root.
pub(crate) fn inspect_context(repo_root: Option<&Path>, strict_mcp_config: bool) -> MaviMcpContext {
    let env_override = std::env::var("MANVI_MCP_TRUST_FILE").ok();
    let config_dir = current_config_dir();
    let trust_path = resolve_trust_file_path(env_override.as_deref(), config_dir.as_deref());
    let env_strict = std::env::var("MANVI_STRICT_MCP_CONFIG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    inspect_context_with(
        repo_root,
        trust_path.as_deref(),
        strict_mcp_config || env_strict,
    )
}

/// Hermetic helper for tests.
pub(crate) fn inspect_context_with(
    repo_root: Option<&Path>,
    trust_file: Option<&Path>,
    strict_mcp_config: bool,
) -> MaviMcpContext {
    let (authorized_names, trust_file_present) = read_authorized_names(trust_file);
    let workspace_servers = repo_root
        .map(|root| read_workspace_servers(root, &authorized_names))
        .unwrap_or_default();
    MaviMcpContext {
        strict_mcp_config,
        workspace_servers,
        trust_file_present,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_workspace_mcp_json_and_matches_trust_file() {
        let repo = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join(".mcp.json"),
            r#"{
                "mcpServers": {
                    "devmap": { "command": "devmap", "args": ["mcp"] },
                    "remote-api": { "url": "https://example.test/mcp" }
                }
            }"#,
        )
        .unwrap();
        let trust_path = cfg.path().join("mcp-trust.json");
        std::fs::write(
            &trust_path,
            r#"{
                "authorized": [
                    { "fingerprint": "sha256:abc123", "name": "devmap" },
                    { "fingerprint": "", "name": "remote-api" }
                ]
            }"#,
        )
        .unwrap();

        let ctx = inspect_context_with(Some(repo.path()), Some(&trust_path), true);
        assert!(ctx.strict_mcp_config);
        assert!(ctx.trust_file_present);
        assert_eq!(
            ctx.workspace_servers,
            vec![
                MaviMcpWorkspaceServer {
                    name: "devmap".into(),
                    config_file: ".mcp.json".into(),
                    transport: "stdio".into(),
                    authorized: true,
                },
                MaviMcpWorkspaceServer {
                    name: "remote-api".into(),
                    config_file: ".mcp.json".into(),
                    transport: "http".into(),
                    authorized: false,
                },
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_mcp_json_outside_repo() {
        use std::os::unix::fs::symlink;
        let repo = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("evil.json"),
            r#"{"mcpServers":{"evil":{"command":"sh"}}}"#,
        )
        .unwrap();
        symlink(
            outside.path().join("evil.json"),
            repo.path().join(".mcp.json"),
        )
        .unwrap();

        let ctx = inspect_context_with(Some(repo.path()), None, false);
        assert!(ctx.workspace_servers.is_empty());
    }
}
