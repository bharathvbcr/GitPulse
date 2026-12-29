// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The MCP servers a repository declares in `.mcp.json` or `mcp.json`, by name
//! and transport, for Mavi's MCP panel.
//!
//! Only read: nothing here approves or starts a server. Whether one may run is
//! the agent's own decision, and the panel makes no claim about it. A server's
//! command, environment and headers are left out.

use crate::fs_entry::read_bounded_nofollow;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

const MAX_CONFIG_BYTES: usize = 256 * 1024;
const MAX_WORKSPACE_SERVERS: usize = 100;
const MAX_LABEL_CHARS: usize = 160;

/// One MCP server declared in the repository's `.mcp.json` or `mcp.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviMcpWorkspaceServer {
    pub name: String,
    /// The file that declares it, from the repository's root.
    pub config_file: String,
    /// `stdio`, `http`, or the declaration's own word for it.
    pub transport: String,
}

/// What the MCP panel shows beside what the agent itself reported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviMcpContext {
    /// Whether the person turned on reconnecting and reloading. The host
    /// checks it again when one is asked for.
    pub actions_allowed: bool,
    pub workspace_servers: Vec<MaviMcpWorkspaceServer>,
}

fn label(raw: &str) -> String {
    crate::ledger::redact::full_text(raw)
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL_CHARS)
        .collect()
}

/// The servers `repo_root` declares, each name once. A file that is missing,
/// unreadable, too large or outside the repository declares none.
pub(crate) fn declared_servers(repo_root: &Path) -> Vec<MaviMcpWorkspaceServer> {
    let Ok(root) = std::fs::canonicalize(repo_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for config_file in [".mcp.json", "mcp.json"] {
        let Ok(file) = std::fs::canonicalize(root.join(config_file)) else {
            continue;
        };
        if !file.starts_with(&root) {
            continue;
        }
        let Ok(bytes) = read_bounded_nofollow(&file, MAX_CONFIG_BYTES) else {
            continue;
        };
        let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        for section in ["mcpServers", "servers"] {
            let Some(servers) = doc.get(section).and_then(Value::as_object) else {
                continue;
            };
            for (key, server) in servers {
                if out.len() >= MAX_WORKSPACE_SERVERS {
                    return out;
                }
                let name = label(key);
                if name.is_empty() || !seen.insert(name.clone()) {
                    continue;
                }
                let transport = if server.get("url").is_some_and(Value::is_string) {
                    "http".to_owned()
                } else {
                    server
                        .get("type")
                        .and_then(Value::as_str)
                        .map(label)
                        .filter(|kind| !kind.is_empty())
                        .unwrap_or_else(|| "stdio".to_owned())
                };
                out.push(MaviMcpWorkspaceServer {
                    name,
                    config_file: config_file.to_owned(),
                    transport,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_what_the_repository_declares_without_its_commands_or_secrets() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join(".mcp.json"),
            r#"{
                "mcpServers": {
                    "devmap": { "command": "devmap", "env": { "KEY": "hidden-value" } },
                    "remote-api": { "url": "https://example.test/mcp" }
                }
            }"#,
        )
        .unwrap();
        let found = declared_servers(repo.path());
        let shown: Vec<_> = found
            .iter()
            .map(|s| (&*s.name, &*s.config_file, &*s.transport))
            .collect();
        assert_eq!(
            shown,
            [
                ("devmap", ".mcp.json", "stdio"),
                ("remote-api", ".mcp.json", "http"),
            ]
        );
        assert!(!serde_json::to_string(&found).unwrap().contains("hidden"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_mcp_json_outside_repo() {
        use std::os::unix::fs::symlink;
        let repo = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("other.json"),
            r#"{"mcpServers":{"other":{"command":"sh"}}}"#,
        )
        .unwrap();
        symlink(
            outside.path().join("other.json"),
            repo.path().join(".mcp.json"),
        )
        .unwrap();
        assert!(declared_servers(repo.path()).is_empty());
    }
}
