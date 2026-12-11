//! Declarative host adapter registry and safe router-skill installer for Waylode.
//!
//! Covers all 9 supported editor and coding-agent hosts:
//! - Claude Code (`claude`)
//! - Codex (`codex`)
//! - Antigravity (`antigravity`)
//! - Cursor (`cursor`)
//! - VS Code (`vscode`)
//! - Windsurf (`windsurf`)
//! - Zed (`zed`)
//! - JetBrains (`jetbrains`)
//! - Cline / Roo (`cline`)

use crate::mcp_discovery::McpProfile;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// Marker file placed inside Waylode-managed skill directories so updates and
/// uninstalls never overwrite or delete user-authored skills.
pub const WAYLODE_MANAGED_MARKER: &str = ".waylode-managed";

/// Canonical router skill directory name.
pub const ROUTER_SKILL_NAME: &str = "waylode-router";

/// Embedded compact router skill installed across all 9 supported hosts.
pub const ROUTER_SKILL_CONTENT: &str =
    include_str!("../../../plugins/waylode/skills/waylode-router/SKILL.md");

/// Identifier for every editor / coding-agent host supported by Waylode Connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostId {
    Claude,
    Codex,
    Antigravity,
    Cursor,
    Vscode,
    Windsurf,
    Zed,
    Jetbrains,
    Cline,
}

impl HostId {
    pub const ALL: [HostId; 9] = [
        HostId::Claude,
        HostId::Codex,
        HostId::Antigravity,
        HostId::Cursor,
        HostId::Vscode,
        HostId::Windsurf,
        HostId::Zed,
        HostId::Jetbrains,
        HostId::Cline,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HostId::Claude => "claude",
            HostId::Codex => "codex",
            HostId::Antigravity => "antigravity",
            HostId::Cursor => "cursor",
            HostId::Vscode => "vscode",
            HostId::Windsurf => "windsurf",
            HostId::Zed => "zed",
            HostId::Jetbrains => "jetbrains",
            HostId::Cline => "cline",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Some(HostId::Claude),
            "codex" => Some(HostId::Codex),
            "antigravity" | "agy" => Some(HostId::Antigravity),
            "cursor" => Some(HostId::Cursor),
            "vscode" | "vs-code" | "vs_code" | "code" => Some(HostId::Vscode),
            "windsurf" => Some(HostId::Windsurf),
            "zed" => Some(HostId::Zed),
            "jetbrains" | "idea" | "intellij" => Some(HostId::Jetbrains),
            "cline" | "roo" | "cline-roo" | "cline_roo" => Some(HostId::Cline),
            _ => None,
        }
    }

    pub fn adapter(self) -> &'static HostAdapter {
        ADAPTERS
            .iter()
            .find(|a| a.id == self)
            .expect("every HostId has a static HostAdapter")
    }
}

/// How a host registers MCP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationTransport {
    /// Host provides its own CLI (`claude mcp add`, `codex mcp add`, `agy mcp add`).
    Cli,
    /// Host reads a JSON configuration file with a named server map key.
    JsonConfig,
}

/// Declarative descriptor for a single editor / agent host.
#[derive(Debug, Clone, Copy)]
pub struct HostAdapter {
    pub id: HostId,
    pub label: &'static str,
    pub cli_program: Option<&'static str>,
    pub transport: RegistrationTransport,
    /// Relative path under `$HOME` for the host's primary MCP JSON config file, if any.
    pub mcp_config_rel: Option<&'static str>,
    /// Top-level JSON object key holding MCP server definitions (`mcpServers`, `servers`, `context_servers`).
    pub mcp_servers_key: &'static str,
    /// Relative path under `$HOME` for the host's detection directory.
    pub detect_dir_rel: &'static str,
    /// Relative path under `$HOME` where Waylode installs its router skill directory.
    pub skills_dir_rel: &'static str,
    /// Whether this host's JSON entry wraps `command`/`args`/`env` inside a `"command": { "path", "args", "env" }` object (Zed style).
    pub zed_command_shape: bool,
}

impl HostAdapter {
    pub fn key(&self) -> &'static str {
        self.id.as_str()
    }

    pub fn detect_dir(&self, home: &Path) -> PathBuf {
        home.join(self.detect_dir_rel)
    }

    pub fn mcp_config_path(&self, home: &Path) -> Option<PathBuf> {
        self.mcp_config_rel.map(|rel| home.join(rel))
    }

    pub fn skills_root(&self, home: &Path) -> PathBuf {
        home.join(self.skills_dir_rel)
    }

    pub fn router_skill_dir(&self, home: &Path) -> PathBuf {
        self.skills_root(home).join(ROUTER_SKILL_NAME)
    }

    /// Returns true if the host appears installed on this machine (via CLI probe or config directory).
    pub fn is_detected(&self, home: &Path, find_tool: &dyn Fn(&str) -> Option<String>) -> bool {
        if let Some(cli) = self.cli_program {
            if find_tool(cli).is_some() {
                return true;
            }
        }
        self.detect_dir(home).exists() || self.mcp_config_path(home).is_some_and(|p| p.exists())
    }
}

/// Static declarative registry of all 9 supported hosts.
pub const ADAPTERS: [HostAdapter; 9] = [
    HostAdapter {
        id: HostId::Claude,
        label: "Claude Code",
        cli_program: Some("claude"),
        transport: RegistrationTransport::Cli,
        mcp_config_rel: None,
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".claude",
        skills_dir_rel: ".claude/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Codex,
        label: "Codex",
        cli_program: Some("codex"),
        transport: RegistrationTransport::Cli,
        mcp_config_rel: None,
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".codex",
        skills_dir_rel: ".codex/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Antigravity,
        label: "Antigravity",
        cli_program: Some("agy"),
        transport: RegistrationTransport::Cli,
        mcp_config_rel: Some(".gemini/config/mcp_config.json"),
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".gemini/config",
        skills_dir_rel: ".gemini/config/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Cursor,
        label: "Cursor",
        cli_program: Some("cursor"),
        transport: RegistrationTransport::JsonConfig,
        mcp_config_rel: Some(".cursor/mcp.json"),
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".cursor",
        skills_dir_rel: ".cursor/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Vscode,
        label: "VS Code",
        cli_program: Some("code"),
        transport: RegistrationTransport::JsonConfig,
        mcp_config_rel: Some(".vscode/mcp.json"),
        mcp_servers_key: "servers",
        detect_dir_rel: ".vscode",
        skills_dir_rel: ".vscode/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Windsurf,
        label: "Windsurf",
        cli_program: Some("windsurf"),
        transport: RegistrationTransport::JsonConfig,
        mcp_config_rel: Some(".codeium/windsurf/mcp_config.json"),
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".codeium/windsurf",
        skills_dir_rel: ".codeium/windsurf/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Zed,
        label: "Zed",
        cli_program: Some("zed"),
        transport: RegistrationTransport::JsonConfig,
        mcp_config_rel: Some(".config/zed/settings.json"),
        mcp_servers_key: "context_servers",
        detect_dir_rel: ".config/zed",
        skills_dir_rel: ".config/zed/skills",
        zed_command_shape: true,
    },
    HostAdapter {
        id: HostId::Jetbrains,
        label: "JetBrains",
        cli_program: None,
        transport: RegistrationTransport::JsonConfig,
        mcp_config_rel: Some(".config/JetBrains/waylode-mcp.json"),
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".config/JetBrains",
        skills_dir_rel: ".config/JetBrains/waylode/skills",
        zed_command_shape: false,
    },
    HostAdapter {
        id: HostId::Cline,
        label: "Cline / Roo",
        cli_program: None,
        transport: RegistrationTransport::JsonConfig,
        mcp_config_rel: Some(".cline/mcp_settings.json"),
        mcp_servers_key: "mcpServers",
        detect_dir_rel: ".cline",
        skills_dir_rel: ".cline/skills",
        zed_command_shape: false,
    },
];

/// Returns all declarative host adapters.
pub fn all_adapters() -> &'static [HostAdapter] {
    &ADAPTERS
}

/// Builds the JSON entry for a declarative JSON-config host.
pub fn build_json_server_entry(
    adapter: &HostAdapter,
    mcp_command: &str,
    profile: Option<McpProfile>,
    suppress_devmap: bool,
) -> Value {
    let mut env = Map::new();
    if let Some(p) = profile {
        env.insert("WAYLODE_MCP_PROFILE".into(), json!(p.as_str()));
        if p != McpProfile::Full {
            env.insert("WAYLODE_MCP_PROGRESSIVE".into(), json!("1"));
        }
    }
    if suppress_devmap {
        env.insert("WAYLODE_MCP_NO_DEVMAP".into(), json!("1"));
    }

    if adapter.zed_command_shape {
        let mut cmd = Map::new();
        cmd.insert("path".into(), json!(mcp_command));
        cmd.insert("args".into(), json!([]));
        if !env.is_empty() {
            cmd.insert("env".into(), Value::Object(env));
        }
        json!({
            "source": "custom",
            "command": Value::Object(cmd),
        })
    } else if adapter.id == HostId::Vscode {
        let mut entry = Map::new();
        entry.insert("type".into(), json!("stdio"));
        entry.insert("command".into(), json!(mcp_command));
        entry.insert("args".into(), json!([]));
        if !env.is_empty() {
            entry.insert("env".into(), Value::Object(env));
        }
        Value::Object(entry)
    } else {
        let mut entry = Map::new();
        entry.insert("command".into(), json!(mcp_command));
        entry.insert("args".into(), json!([]));
        if !env.is_empty() {
            entry.insert("env".into(), Value::Object(env));
        }
        Value::Object(entry)
    }
}

/// Extracts the registered command string for `server_name` from a JSON config value.
pub fn read_registered_command(
    adapter: &HostAdapter,
    doc: &Value,
    server_name: &str,
) -> Option<String> {
    let entry = doc.get(adapter.mcp_servers_key)?.get(server_name)?;
    if adapter.zed_command_shape {
        entry
            .get("command")
            .and_then(|c| c.get("path"))
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        entry
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_string)
    }
}

/// Non-destructively upserts `waylode` into a declarative host's JSON config file.
pub fn upsert_json_host_config(
    adapter: &HostAdapter,
    config_path: &Path,
    mcp_command: &str,
    profile: Option<McpProfile>,
    suppress_devmap: bool,
) -> Result<(), String> {
    let mut doc: Value = if config_path.exists() {
        let raw = std::fs::read_to_string(config_path)
            .map_err(|e| format!("failed to read {}: {e}", config_path.display()))?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw)
                .map_err(|e| format!("invalid JSON in {}: {e}", config_path.display()))?
        }
    } else {
        json!({})
    };

    let root = doc
        .as_object_mut()
        .ok_or_else(|| format!("{} root must be a JSON object", config_path.display()))?;

    let servers_val = root
        .entry(adapter.mcp_servers_key.to_string())
        .or_insert_with(|| json!({}));
    let servers = servers_val.as_object_mut().ok_or_else(|| {
        format!(
            "{} field `{}` must be a JSON object",
            config_path.display(),
            adapter.mcp_servers_key
        )
    })?;

    servers.insert(
        "waylode".to_string(),
        build_json_server_entry(adapter, mcp_command, profile, suppress_devmap),
    );

    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let rendered = serde_json::to_string_pretty(&doc)
        .map_err(|e| format!("failed to serialize {}: {e}", config_path.display()))?;
    std::fs::write(config_path, format!("{rendered}\n"))
        .map_err(|e| format!("failed to write {}: {e}", config_path.display()))
}

/// Inspection state for a host's `waylode-router` skill installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillInstallState {
    /// Not installed or outdated (and safe to write because managed or absent).
    Todo,
    /// Already installed with matching content and `.waylode-managed` marker.
    Done,
    /// Directory exists without `.waylode-managed`; left untouched to protect user edits.
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillStatus {
    pub host: String,
    pub label: String,
    pub skill: String,
    pub path: String,
    pub state: SkillInstallState,
    pub detail: String,
}

/// Inspects whether `waylode-router` is installed safely for `host`.
pub fn inspect_router_skill(host: HostId, home: &Path) -> SkillStatus {
    let adapter = host.adapter();
    let dir = adapter.router_skill_dir(home);
    let skill_file = dir.join("SKILL.md");
    let marker_file = dir.join(WAYLODE_MANAGED_MARKER);

    if !dir.exists() {
        return SkillStatus {
            host: adapter.key().to_string(),
            label: adapter.label.to_string(),
            skill: ROUTER_SKILL_NAME.to_string(),
            path: skill_file.to_string_lossy().into_owned(),
            state: SkillInstallState::Todo,
            detail: format!(
                "Will install {ROUTER_SKILL_NAME} skill with {WAYLODE_MANAGED_MARKER} marker."
            ),
        };
    }

    if !marker_file.exists() {
        return SkillStatus {
            host: adapter.key().to_string(),
            label: adapter.label.to_string(),
            skill: ROUTER_SKILL_NAME.to_string(),
            path: skill_file.to_string_lossy().into_owned(),
            state: SkillInstallState::Blocked,
            detail: format!(
                "{} exists without {WAYLODE_MANAGED_MARKER}; leaving user-managed skill untouched.",
                dir.display()
            ),
        };
    }

    let current = std::fs::read_to_string(&skill_file).unwrap_or_default();
    if current == ROUTER_SKILL_CONTENT {
        SkillStatus {
            host: adapter.key().to_string(),
            label: adapter.label.to_string(),
            skill: ROUTER_SKILL_NAME.to_string(),
            path: skill_file.to_string_lossy().into_owned(),
            state: SkillInstallState::Done,
            detail: format!("{ROUTER_SKILL_NAME} skill is installed and up to date."),
        }
    } else {
        SkillStatus {
            host: adapter.key().to_string(),
            label: adapter.label.to_string(),
            skill: ROUTER_SKILL_NAME.to_string(),
            path: skill_file.to_string_lossy().into_owned(),
            state: SkillInstallState::Todo,
            detail: format!("{ROUTER_SKILL_NAME} skill is managed by Waylode and will be updated."),
        }
    }
}

/// Safely installs or updates `waylode-router/SKILL.md` with a `.waylode-managed` marker.
/// Refuses to overwrite a directory that exists without `.waylode-managed`.
pub fn install_router_skill(host: HostId, home: &Path) -> Result<SkillStatus, String> {
    let status = inspect_router_skill(host, home);
    match status.state {
        SkillInstallState::Done => Ok(status),
        SkillInstallState::Blocked => Err(status.detail),
        SkillInstallState::Todo => {
            let adapter = host.adapter();
            let dir = adapter.router_skill_dir(home);
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
            let skill_file = dir.join("SKILL.md");
            let marker_file = dir.join(WAYLODE_MANAGED_MARKER);
            std::fs::write(&skill_file, ROUTER_SKILL_CONTENT)
                .map_err(|e| format!("failed to write {}: {e}", skill_file.display()))?;
            let marker_body = format!(
                "managed-by=waylode\nskill={ROUTER_SKILL_NAME}\nhost={}\nversion={}\n",
                adapter.key(),
                env!("CARGO_PKG_VERSION")
            );
            std::fs::write(&marker_file, marker_body)
                .map_err(|e| format!("failed to write {}: {e}", marker_file.display()))?;
            Ok(inspect_router_skill(host, home))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn registry_covers_all_nine_supported_hosts() {
        let keys: Vec<&str> = all_adapters().iter().map(|a| a.key()).collect();
        assert_eq!(
            keys,
            vec![
                "claude",
                "codex",
                "antigravity",
                "cursor",
                "vscode",
                "windsurf",
                "zed",
                "jetbrains",
                "cline"
            ]
        );
        for key in keys {
            assert!(HostId::parse(key).is_some(), "HostId::parse({key})");
        }
    }

    #[test]
    fn router_skill_installs_safely_with_marker_across_all_nine_hosts() {
        let home = TempDir::new().expect("temp home");
        for host in HostId::ALL {
            let before = inspect_router_skill(host, home.path());
            assert_eq!(before.state, SkillInstallState::Todo);

            let after = install_router_skill(host, home.path()).expect("install skill");
            assert_eq!(after.state, SkillInstallState::Done);

            let dir = host.adapter().router_skill_dir(home.path());
            assert!(dir.join(WAYLODE_MANAGED_MARKER).exists());
            assert_eq!(
                std::fs::read_to_string(dir.join("SKILL.md")).unwrap(),
                ROUTER_SKILL_CONTENT
            );

            // Idempotent second call.
            let again = install_router_skill(host, home.path()).expect("idempotent install");
            assert_eq!(again.state, SkillInstallState::Done);
        }
    }

    #[test]
    fn router_skill_refuses_to_overwrite_unmanaged_directory() {
        let home = TempDir::new().expect("temp home");
        let dir = HostId::Vscode.adapter().router_skill_dir(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "user custom skill").unwrap();

        let status = inspect_router_skill(HostId::Vscode, home.path());
        assert_eq!(status.state, SkillInstallState::Blocked);
        assert!(install_router_skill(HostId::Vscode, home.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("SKILL.md")).unwrap(),
            "user custom skill"
        );
    }

    #[test]
    fn json_host_upsert_preserves_existing_keys_and_writes_profile_env() {
        let home = TempDir::new().expect("temp home");
        for host in [
            HostId::Cursor,
            HostId::Vscode,
            HostId::Windsurf,
            HostId::Zed,
            HostId::Jetbrains,
            HostId::Cline,
        ] {
            let adapter = host.adapter();
            let path = adapter
                .mcp_config_path(home.path())
                .expect("json config path");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, r#"{"unrelated": true}"#).unwrap();

            upsert_json_host_config(
                adapter,
                &path,
                "/usr/local/bin/waylode-mcp",
                Some(McpProfile::Core),
                true,
            )
            .expect("upsert config");

            let doc: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(doc["unrelated"], json!(true));
            assert_eq!(
                read_registered_command(adapter, &doc, "waylode").as_deref(),
                Some("/usr/local/bin/waylode-mcp")
            );
        }
    }
}
