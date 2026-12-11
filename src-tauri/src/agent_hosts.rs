//! Declarative registry of coding agent and IDE hosts supported by
//! [`crate::agent_connect`].
//!
//! Adding a new JSON-configured IDE host is a single entry in [`HOSTS`] rather
//! than a hardcoded branch in `agent_connect.rs`. Each descriptor names the
//! host's detection probes, config format, JSON server container key
//! (`mcpServers`, `servers`, or `context_servers`), default [`ToolProfile`],
//! and managed router skill directory.

use crate::devmap::IntegrationHost;
use crate::mcp::ToolProfile;
use std::path::{Path, PathBuf};

/// How Waylode registers its MCP server with a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostConfigFormat {
    /// Registered through the host's own CLI (`claude mcp add`, `codex mcp add`,
    /// `agy mcp add` with JSON fallback).
    Cli,
    /// Registered by atomically updating a host JSON config file.
    JsonFile,
}

/// Top-level JSON object key holding MCP server definitions in a host config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonServerContainer {
    McpServers,
    Servers,
    ContextServers,
}

impl JsonServerContainer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::McpServers => "mcpServers",
            Self::Servers => "servers",
            Self::ContextServers => "context_servers",
        }
    }
}

/// Read-only probes used during `build_plan` to detect whether a host is
/// installed on the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostProbe {
    /// Optional CLI executable name searched on `PATH` via `find_tool`.
    pub cli_program: Option<&'static str>,
    /// Directories relative to `$HOME` whose presence indicates the host is installed.
    pub dirs: &'static [&'static str],
    /// Files relative to `$HOME` whose presence indicates the host is installed.
    pub files: &'static [&'static str],
}

/// Declarative specification of one agent or IDE host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostDescriptor {
    pub key: &'static str,
    pub label: &'static str,
    /// Corresponding `devmap::IntegrationHost` for the four legacy CLI/plugin hosts.
    pub integration_host: Option<IntegrationHost>,
    pub probe: HostProbe,
    pub config_format: HostConfigFormat,
    /// Config file path relative to `$HOME` for JSON-configured hosts.
    pub config_rel_path: Option<&'static str>,
    /// JSON container key (`mcpServers`, `servers`, or `context_servers`).
    pub server_container: Option<JsonServerContainer>,
    /// Whether JSON server entries include `"type": "stdio"`.
    pub include_stdio_type: bool,
    /// Default MCP tool profile assigned when registering this host.
    pub default_profile: ToolProfile,
    /// Managed skills directory relative to `$HOME` for installing the compact
    /// `waylode-router` skill with a `.waylode-managed` producer marker.
    pub skills_rel_dir: Option<&'static str>,
}

impl HostDescriptor {
    pub const fn server_container_key(&self) -> Option<&'static str> {
        match self.server_container {
            Some(c) => Some(c.as_str()),
            None => None,
        }
    }

    pub fn config_path(&self, home: &Path) -> Option<PathBuf> {
        self.config_rel_path.map(|rel| home.join(rel))
    }

    pub fn skills_dir(&self, home: &Path) -> Option<PathBuf> {
        self.skills_rel_dir.map(|rel| home.join(rel))
    }

    /// Returns true if any probe directory or file exists under `home` without
    /// modifying disk state.
    pub fn is_detected_on_disk(&self, home: &Path) -> bool {
        self.probe.dirs.iter().any(|rel| home.join(rel).is_dir())
            || self.probe.files.iter().any(|rel| home.join(rel).is_file())
    }

    /// Returns the `WAYLODE_MCP_PROFILE` value to write for this host, or `None`
    /// when the host uses the default `full` profile (preserving backward-compatible
    /// bare invocations).
    pub const fn profile_env_value(&self) -> Option<&'static str> {
        match self.default_profile {
            ToolProfile::Full => None,
            other => Some(other.as_str()),
        }
    }
}

/// All nine host environments supported by Waylode's one-click connect flow.
pub const HOSTS: &[HostDescriptor] = &[
    HostDescriptor {
        key: "claude",
        label: "Claude Code",
        integration_host: Some(IntegrationHost::Claude),
        probe: HostProbe {
            cli_program: Some("claude"),
            dirs: &[],
            files: &[],
        },
        config_format: HostConfigFormat::Cli,
        config_rel_path: None,
        server_container: None,
        include_stdio_type: false,
        default_profile: ToolProfile::Full,
        skills_rel_dir: None,
    },
    HostDescriptor {
        key: "codex",
        label: "Codex",
        integration_host: Some(IntegrationHost::Codex),
        probe: HostProbe {
            cli_program: Some("codex"),
            dirs: &[],
            files: &[],
        },
        config_format: HostConfigFormat::Cli,
        config_rel_path: None,
        server_container: None,
        include_stdio_type: false,
        default_profile: ToolProfile::Full,
        skills_rel_dir: None,
    },
    HostDescriptor {
        key: "antigravity",
        label: "Antigravity",
        integration_host: Some(IntegrationHost::Antigravity),
        probe: HostProbe {
            cli_program: Some("agy"),
            dirs: &[".gemini/config"],
            files: &[],
        },
        config_format: HostConfigFormat::Cli,
        config_rel_path: Some(".gemini/config/mcp_config.json"),
        server_container: Some(JsonServerContainer::McpServers),
        include_stdio_type: false,
        default_profile: ToolProfile::Full,
        skills_rel_dir: None,
    },
    HostDescriptor {
        key: "cursor",
        label: "Cursor",
        integration_host: Some(IntegrationHost::Cursor),
        probe: HostProbe {
            cli_program: Some("cursor"),
            dirs: &[".cursor"],
            files: &[".cursor/mcp.json"],
        },
        config_format: HostConfigFormat::JsonFile,
        config_rel_path: Some(".cursor/mcp.json"),
        server_container: Some(JsonServerContainer::McpServers),
        include_stdio_type: true,
        default_profile: ToolProfile::Core,
        skills_rel_dir: Some(".cursor/skills"),
    },
    HostDescriptor {
        key: "vscode",
        label: "VS Code",
        integration_host: None,
        probe: HostProbe {
            cli_program: Some("code"),
            dirs: &[".vscode"],
            files: &[".vscode/mcp.json"],
        },
        config_format: HostConfigFormat::JsonFile,
        config_rel_path: Some(".vscode/mcp.json"),
        server_container: Some(JsonServerContainer::Servers),
        include_stdio_type: true,
        default_profile: ToolProfile::Core,
        skills_rel_dir: Some(".vscode/skills"),
    },
    HostDescriptor {
        key: "windsurf",
        label: "Windsurf",
        integration_host: None,
        probe: HostProbe {
            cli_program: Some("windsurf"),
            dirs: &[".codeium/windsurf"],
            files: &[".codeium/windsurf/mcp_config.json"],
        },
        config_format: HostConfigFormat::JsonFile,
        config_rel_path: Some(".codeium/windsurf/mcp_config.json"),
        server_container: Some(JsonServerContainer::McpServers),
        include_stdio_type: false,
        default_profile: ToolProfile::Core,
        skills_rel_dir: Some(".codeium/windsurf/skills"),
    },
    HostDescriptor {
        key: "zed",
        label: "Zed",
        integration_host: None,
        probe: HostProbe {
            cli_program: Some("zed"),
            dirs: &[".config/zed"],
            files: &[".config/zed/settings.json"],
        },
        config_format: HostConfigFormat::JsonFile,
        config_rel_path: Some(".config/zed/settings.json"),
        server_container: Some(JsonServerContainer::ContextServers),
        include_stdio_type: false,
        default_profile: ToolProfile::Core,
        skills_rel_dir: Some(".config/zed/skills"),
    },
    HostDescriptor {
        key: "jetbrains",
        label: "JetBrains",
        integration_host: None,
        probe: HostProbe {
            cli_program: None,
            dirs: &[".config/jetbrains", ".jetbrains"],
            files: &[".config/jetbrains/mcp.json"],
        },
        config_format: HostConfigFormat::JsonFile,
        config_rel_path: Some(".config/jetbrains/mcp.json"),
        server_container: Some(JsonServerContainer::McpServers),
        include_stdio_type: false,
        default_profile: ToolProfile::Core,
        skills_rel_dir: Some(".config/jetbrains/skills"),
    },
    HostDescriptor {
        key: "cline",
        label: "Cline / Roo",
        integration_host: None,
        probe: HostProbe {
            cli_program: None,
            dirs: &[".cline", ".roo"],
            files: &[".cline/mcp_settings.json"],
        },
        config_format: HostConfigFormat::JsonFile,
        config_rel_path: Some(".cline/mcp_settings.json"),
        server_container: Some(JsonServerContainer::McpServers),
        include_stdio_type: false,
        default_profile: ToolProfile::Core,
        skills_rel_dir: Some(".cline/skills"),
    },
];

/// Look up a host descriptor by its stable key.
pub fn host_by_key(key: &str) -> Option<&'static HostDescriptor> {
    HOSTS.iter().find(|h| h.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn host_registry_defines_all_nine_hosts_with_unique_keys() {
        assert_eq!(HOSTS.len(), 9);
        let keys: BTreeSet<&str> = HOSTS.iter().map(|h| h.key).collect();
        assert_eq!(keys.len(), 9);
        for expected in [
            "claude",
            "codex",
            "antigravity",
            "cursor",
            "vscode",
            "windsurf",
            "zed",
            "jetbrains",
            "cline",
        ] {
            assert!(host_by_key(expected).is_some(), "missing host {expected}");
        }
    }

    #[test]
    fn ide_hosts_default_to_core_profile_and_expected_containers() {
        assert_eq!(
            host_by_key("vscode").unwrap().server_container_key(),
            Some("servers")
        );
        assert_eq!(
            host_by_key("zed").unwrap().server_container_key(),
            Some("context_servers")
        );
        for ide in ["cursor", "vscode", "windsurf", "zed", "jetbrains", "cline"] {
            let desc = host_by_key(ide).unwrap();
            assert_eq!(desc.default_profile, ToolProfile::Core, "{ide}");
            assert_eq!(desc.profile_env_value(), Some("core"), "{ide}");
            assert!(desc.skills_rel_dir.is_some(), "{ide} needs skills_rel_dir");
        }
        for cli in ["claude", "codex", "antigravity"] {
            let desc = host_by_key(cli).unwrap();
            assert_eq!(desc.default_profile, ToolProfile::Full, "{cli}");
            assert_eq!(desc.profile_env_value(), None, "{cli}");
        }
    }
}
