//! Offline cross-agent plugin bundle installer for Waylode.
//!
//! Embeds the canonical Agent Plugins 1.0 manifests from `plugins/waylode/`
//! (plus `.claude-plugin/marketplace.json`) via `include_str!` / `include_bytes!`
//! so one source of truth drives Claude Code profiles, Cursor, and Antigravity,
//! with a portable bare-command CLI fallback for Codex.
//!
//! Every plugin bundle uses bare `waylode-mcp` and `waylode-hook` commands,
//! gated on `~/.local/bin` symlinks and [`PluginPathProbeStatus::Ok`]. Every managed
//! plugin directory carries `.waylode-managed` and fails closed when a target
//! directory is a symlink, non-directory, or lacks the Waylode ownership marker.

use crate::agent_connect::{
    agy_validate_plugin, apply_cleanup_duplicate, apply_link, cap, inspect_link,
    inspect_mcp_servers_json, is_legacy_mcp_command, json_value, link_path,
    registration_for_with_env, remove_mcp_server_from_json, same_file, shell_quote,
    BoundedCliRunner, CliRunner, CommandMode, ConnectActionState, Registration, SERVER_NAME,
};
use crate::devmap::IntegrationHost;
use crate::engine::process;
use crate::hooks::CURSOR_PLUGIN;
use crate::workbench::agy_plugin::{
    check_existing_ancestors_no_symlink, ensure_non_symlink_dir, for_antigravity,
    remove_managed_plugin, resolve_antigravity_config_dir, verify_owned_or_absent,
    write_regular_file, ANTIGRAVITY_SKILL_PREFIX, PRODUCER_MARKER, PRODUCER_MARKER_BODY, SKILLS,
    SKILL_SUBFILES,
};
use crate::workbench::conversation::config_dirs_in;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Canonical Agent Plugins 1.0.0 manifest (`plugins/waylode/plugin.json`).
pub const CANONICAL_PLUGIN_JSON: &str = include_str!("../../plugins/waylode/plugin.json");
/// Claude Code plugin manifest (`plugins/waylode/.claude-plugin/plugin.json`).
pub const CLAUDE_PLUGIN_JSON: &str =
    include_str!("../../plugins/waylode/.claude-plugin/plugin.json");
/// Cursor plugin manifest (`plugins/waylode/.cursor-plugin/plugin.json`).
pub const CURSOR_PLUGIN_JSON: &str =
    include_str!("../../plugins/waylode/.cursor-plugin/plugin.json");
/// Codex plugin manifest (`plugins/waylode/.codex-plugin/plugin.json`).
pub const CODEX_PLUGIN_JSON: &str = include_str!("../../plugins/waylode/.codex-plugin/plugin.json");
/// Local Claude Code marketplace manifest (`.claude-plugin/marketplace.json`).
pub const CLAUDE_MARKETPLACE_JSON: &str = include_str!("../../.claude-plugin/marketplace.json");
/// Bare-command `.mcp.json` (`plugins/waylode/.mcp.json`).
pub const CANONICAL_DOT_MCP_JSON: &str = include_str!("../../plugins/waylode/.mcp.json");
/// Bare-command Agent Plugins 1.0.0 `mcp.json` (`plugins/waylode/mcp.json`).
pub const CANONICAL_MCP_JSON: &str = include_str!("../../plugins/waylode/mcp.json");
/// Bare-command Antigravity `mcp_config.json` (`plugins/waylode/mcp_config.json`).
pub const CANONICAL_MCP_CONFIG_JSON: &str = include_str!("../../plugins/waylode/mcp_config.json");
/// Antigravity hooks manifest (`plugins/waylode/hooks.json`).
pub const CANONICAL_AGY_HOOKS_JSON: &str = include_str!("../../plugins/waylode/hooks.json");
/// Claude Code hooks manifest (`plugins/waylode/hooks/hooks.json`).
pub const CANONICAL_CLAUDE_HOOKS_JSON: &str =
    include_str!("../../plugins/waylode/hooks/hooks.json");
/// Cursor hooks manifest (`plugins/waylode/hooks/cursor-hooks.json`).
pub const CANONICAL_CURSOR_HOOKS_JSON: &str =
    include_str!("../../plugins/waylode/hooks/cursor-hooks.json");
/// Worktree hook launcher (`plugins/waylode/hooks/waylode-worktree.sh`).
pub const CANONICAL_WORKTREE_SH: &str =
    include_str!("../../plugins/waylode/hooks/waylode-worktree.sh");
/// Plugin PNG logo (`plugins/waylode/assets/logo.png`).
const CANONICAL_LOGO_PNG: &[u8] = include_bytes!("../../plugins/waylode/assets/logo.png");
/// Plugin SVG logo (`plugins/waylode/assets/logo.svg`).
const CANONICAL_LOGO_SVG: &str = include_str!("../../plugins/waylode/assets/logo.svg");

/// Subdirectory inside each Claude Code profile holding the offline marketplace.
pub const CLAUDE_MARKETPLACE_DIR_NAME: &str = "waylode-marketplace";
/// Claude Code plugin identifier registered against the local marketplace.
pub const CLAUDE_PLUGIN_ID: &str = "waylode@waylode";

/// Supported target agents for `waylode-hook plugin`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PluginTarget {
    Claude,
    Codex,
    Cursor,
    Antigravity,
}

impl PluginTarget {
    pub const ALL: [PluginTarget; 4] = [
        PluginTarget::Claude,
        PluginTarget::Codex,
        PluginTarget::Cursor,
        PluginTarget::Antigravity,
    ];

    pub fn key(self) -> &'static str {
        match self {
            PluginTarget::Claude => "claude",
            PluginTarget::Codex => "codex",
            PluginTarget::Cursor => "cursor",
            PluginTarget::Antigravity => "antigravity",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PluginTarget::Claude => "Claude Code",
            PluginTarget::Codex => "Codex",
            PluginTarget::Cursor => "Cursor",
            PluginTarget::Antigravity => "Antigravity",
        }
    }

    pub fn parse_list(spec: &str) -> Result<Vec<PluginTarget>, String> {
        let mut out = Vec::new();
        for raw in spec.split(',') {
            let token = raw.trim().to_ascii_lowercase();
            if token.is_empty() {
                continue;
            }
            if token == "all" {
                return Ok(Self::ALL.to_vec());
            }
            let target = match token.as_str() {
                "claude" | "claude-code" => PluginTarget::Claude,
                "codex" => PluginTarget::Codex,
                "cursor" => PluginTarget::Cursor,
                "antigravity" | "agy" => PluginTarget::Antigravity,
                other => {
                    return Err(format!(
                        "unknown agent `{other}`; expected one of: all, claude, codex, cursor, antigravity"
                    ));
                }
            };
            if !out.contains(&target) {
                out.push(target);
            }
        }
        if out.is_empty() {
            return Err(
                "no agents specified; expected one of: all, claude, codex, cursor, antigravity"
                    .into(),
            );
        }
        Ok(out)
    }
}

/// Operation requested on `waylode-hook plugin`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginOperation {
    Install,
    Status,
    Uninstall,
}

/// Result of verifying that `~/.local/bin` is on `PATH` and unshadowed.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PluginPathProbeStatus {
    /// `~/.local/bin` is on `PATH` and neither `waylode-mcp` nor `waylode-hook`
    /// is shadowed by an earlier directory on `PATH`.
    Ok,
    /// `~/.local/bin` is not present on `PATH`.
    MissingFromPath {
        local_bin: PathBuf,
        remediation: Vec<String>,
    },
    /// An earlier `PATH` entry holds a different `waylode-mcp` or `waylode-hook`
    /// binary that shadows `~/.local/bin`.
    Shadowed {
        binary: String,
        expected: PathBuf,
        found: PathBuf,
        remediation: Vec<String>,
    },
}

impl PluginPathProbeStatus {
    pub fn is_ok(&self) -> bool {
        matches!(self, PluginPathProbeStatus::Ok)
    }

    pub fn detail(&self) -> String {
        match self {
            PluginPathProbeStatus::Ok => "~/.local/bin is on PATH and unshadowed.".into(),
            PluginPathProbeStatus::MissingFromPath { local_bin, .. } => format!(
                "{} is not on PATH; bare `waylode-mcp` and `waylode-hook` plugin commands cannot resolve.",
                local_bin.display()
            ),
            PluginPathProbeStatus::Shadowed {
                binary,
                expected,
                found,
                ..
            } => format!(
                "`{binary}` resolves to {} earlier on PATH, shadowing {}.",
                found.display(),
                expected.display()
            ),
        }
    }

    pub fn remediation(&self) -> Vec<String> {
        match self {
            PluginPathProbeStatus::Ok => Vec::new(),
            PluginPathProbeStatus::MissingFromPath { remediation, .. }
            | PluginPathProbeStatus::Shadowed { remediation, .. } => remediation.clone(),
        }
    }
}

/// Probes whether `local_bin` is present in `path_env` and not shadowed for
/// `waylode-mcp` or `waylode-hook`.
pub fn probe_path_status(
    local_bin: &Path,
    path_env: Option<&std::ffi::OsStr>,
) -> PluginPathProbeStatus {
    let Some(raw_path) = path_env.filter(|p| !p.is_empty()) else {
        return PluginPathProbeStatus::MissingFromPath {
            local_bin: local_bin.to_path_buf(),
            remediation: missing_path_remediation(local_bin),
        };
    };

    let entries: Vec<PathBuf> = std::env::split_paths(raw_path).collect();
    let local_idx = entries.iter().position(|dir| same_file(dir, local_bin));

    let Some(local_idx) = local_idx else {
        return PluginPathProbeStatus::MissingFromPath {
            local_bin: local_bin.to_path_buf(),
            remediation: missing_path_remediation(local_bin),
        };
    };

    let binaries = if cfg!(windows) {
        ["waylode-mcp.exe", "waylode-hook.exe"]
    } else {
        ["waylode-mcp", "waylode-hook"]
    };

    for dir in &entries[..local_idx] {
        for bin in binaries {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                let expected = local_bin.join(bin);
                if !same_file(&candidate, &expected) {
                    return PluginPathProbeStatus::Shadowed {
                        binary: bin.to_string(),
                        expected,
                        found: candidate.clone(),
                        remediation: shadowed_path_remediation_for(
                            local_bin,
                            &candidate,
                            cfg!(windows),
                        ),
                    };
                }
            }
        }
    }

    PluginPathProbeStatus::Ok
}

fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn missing_path_remediation(local_bin: &Path) -> Vec<String> {
    missing_path_remediation_for(local_bin, cfg!(windows))
}

fn missing_path_remediation_for(local_bin: &Path, windows: bool) -> Vec<String> {
    if windows {
        let local_bin_str = local_bin.to_string_lossy();
        let quoted = ps_quote(&local_bin_str);
        return vec![
            format!("$env:PATH = \"{local_bin_str};$env:PATH\""),
            format!(
                "[Environment]::SetEnvironmentVariable('PATH', {quoted} + ';' + [Environment]::GetEnvironmentVariable('PATH', 'User'), 'User')"
            ),
        ];
    }
    vec![
        format!("export PATH=\"{}:$PATH\"", local_bin.display()),
        format!(
            "echo 'export PATH=\"{}:$PATH\"' >> ~/.zshrc  # or ~/.bashrc",
            local_bin.display()
        ),
    ]
}

fn shadowed_path_remediation_for(local_bin: &Path, candidate: &Path, windows: bool) -> Vec<String> {
    if windows {
        let local_bin_str = local_bin.to_string_lossy();
        return vec![
            format!(
                "Remove-Item -LiteralPath {}",
                ps_quote(&candidate.to_string_lossy())
            ),
            format!("$env:PATH = \"{local_bin_str};$env:PATH\""),
        ];
    }
    vec![
        format!("rm {}", shell_quote(&candidate.to_string_lossy())),
        format!("export PATH=\"{}:$PATH\"", local_bin.display()),
    ]
}

/// CLI and IPC options for `waylode-hook plugin` and desktop plugin commands.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PluginOptions {
    pub operation: PluginOperation,
    pub agents: Vec<PluginTarget>,
    pub claude_config_dirs: Vec<PathBuf>,
    pub all_claude_profiles: bool,
    pub dry_run: bool,
    pub json: bool,
}

/// Normalizes optional caller options for read-only preview (`cmd_plugin_bundle_plan`).
///
/// Always forces `dry_run = true` so preview calls can inspect `status`,
/// `install`, or `uninstall` plans without ever mutating disk state.
pub fn read_only_plan_options(options: Option<PluginOptions>) -> PluginOptions {
    let mut opts = options.unwrap_or_default();
    opts.dry_run = true;
    opts
}

impl Default for PluginOptions {
    fn default() -> Self {
        Self {
            operation: PluginOperation::Status,
            agents: PluginTarget::ALL.to_vec(),
            claude_config_dirs: Vec::new(),
            all_claude_profiles: false,
            dry_run: false,
            json: false,
        }
    }
}

/// Everything the plugin installer reads from the host, injectable for tests.
pub struct PluginEnv<'a> {
    pub home: PathBuf,
    pub path_env: Option<OsString>,
    pub antigravity_home: Option<PathBuf>,
    pub claude_config_dir_env: Option<PathBuf>,
    pub claude_extra_dirs_env: Option<OsString>,
    pub xdg_config_home: Option<PathBuf>,
    pub mcp_bin: Result<PathBuf, String>,
    pub hook_bin: Result<PathBuf, String>,
    pub find_tool: &'a dyn Fn(&str) -> Option<String>,
    pub runner: &'a dyn CliRunner,
    /// Whether the Cursor plugin is written with the command check
    /// (`cursor_command_gate` in `tools.json`).
    pub cursor_command_gate: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PluginStep {
    pub id: String,
    pub agent: Option<String>,
    pub title: String,
    pub target: String,
    pub state: ConnectActionState,
    pub detail: String,
    pub commands: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PluginPlan {
    pub operation: PluginOperation,
    pub dry_run: bool,
    pub path_status: PluginPathProbeStatus,
    pub claude_profiles: Vec<PathBuf>,
    pub steps: Vec<PluginStep>,
}

impl PluginPlan {
    pub fn has_blocked(&self) -> bool {
        self.steps
            .iter()
            .any(|s| s.state == ConnectActionState::Blocked)
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PluginStepResult {
    pub id: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PluginOutcome {
    pub plan: PluginPlan,
    pub results: Vec<PluginStepResult>,
}

impl PluginOutcome {
    pub fn all_ok(&self) -> bool {
        if self.plan.dry_run || self.plan.operation == PluginOperation::Status {
            return !self.plan.has_blocked();
        }
        self.results.iter().all(|r| r.ok)
    }
}

/// Resolves the Claude Code profile directories to target.
pub fn resolve_claude_profiles(env: &PluginEnv<'_>, opts: &PluginOptions) -> Vec<PathBuf> {
    if !opts.claude_config_dirs.is_empty() {
        let mut out = Vec::new();
        for dir in &opts.claude_config_dirs {
            if !out.iter().any(|existing| existing == dir) {
                out.push(dir.clone());
            }
        }
        return out;
    }
    if opts.all_claude_profiles {
        let discovered = config_dirs_in(
            env.claude_config_dir_env.clone(),
            env.claude_extra_dirs_env.clone(),
            env.xdg_config_home.clone(),
            Some(&env.home),
        );
        let mut existing: Vec<PathBuf> =
            discovered.dirs.into_iter().filter(|d| d.is_dir()).collect();
        if existing.is_empty() {
            existing.push(default_claude_profile(env));
        }
        return existing;
    }
    vec![default_claude_profile(env)]
}

fn default_claude_profile(env: &PluginEnv<'_>) -> PathBuf {
    env.claude_config_dir_env
        .clone()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| env.home.join(".claude"))
}

/// Builds a side-effect-free plan for `install`, `status`, or `uninstall`.
pub fn build_plan(env: &PluginEnv<'_>, opts: &PluginOptions) -> PluginPlan {
    let local_bin = env.home.join(".local").join("bin");
    let path_status = probe_path_status(&local_bin, env.path_env.as_deref());
    let claude_profiles = if opts.agents.contains(&PluginTarget::Claude) {
        resolve_claude_profiles(env, opts)
    } else {
        Vec::new()
    };

    let mut steps = Vec::new();
    if !env.home.is_absolute() {
        steps.push(PluginStep {
            id: "env:home".into(),
            agent: None,
            title: "Verify HOME directory".into(),
            target: env.home.to_string_lossy().into_owned(),
            state: ConnectActionState::Blocked,
            detail: "HOME is unset or not an absolute path; refusing to modify plugin directories."
                .into(),
            commands: Vec::new(),
        });
        return PluginPlan {
            operation: opts.operation,
            dry_run: opts.dry_run,
            path_status,
            claude_profiles,
            steps,
        };
    }

    match opts.operation {
        PluginOperation::Install | PluginOperation::Status => {
            plan_install_or_status(
                env,
                opts,
                &local_bin,
                &path_status,
                &claude_profiles,
                &mut steps,
            );
        }
        PluginOperation::Uninstall => {
            plan_uninstall(env, opts, &claude_profiles, &mut steps);
        }
    }

    PluginPlan {
        operation: opts.operation,
        dry_run: opts.dry_run,
        path_status,
        claude_profiles,
        steps,
    }
}

fn plan_install_or_status(
    env: &PluginEnv<'_>,
    opts: &PluginOptions,
    local_bin: &Path,
    path_status: &PluginPathProbeStatus,
    claude_profiles: &[PathBuf],
    steps: &mut Vec<PluginStep>,
) {
    // 1. Symlinks in ~/.local/bin
    let mut links_blocked = false;
    for (name, bin_res) in [
        ("waylode-mcp", &env.mcp_bin),
        ("waylode-hook", &env.hook_bin),
    ] {
        let dest = link_path(&env.home, name);
        let (state, detail, commands) = match bin_res {
            Ok(src) => inspect_link(&dest, src),
            Err(err) => (
                ConnectActionState::Blocked,
                format!("Could not locate `{name}` binary: {err}"),
                Vec::new(),
            ),
        };
        if state == ConnectActionState::Blocked {
            links_blocked = true;
        }
        steps.push(PluginStep {
            id: format!("link:{name}"),
            agent: None,
            title: format!("Link `{name}` into ~/.local/bin"),
            target: dest.to_string_lossy().into_owned(),
            state,
            detail,
            commands,
        });
    }

    // 2. PATH verification gate
    let path_gate_state = if path_status.is_ok() {
        ConnectActionState::Done
    } else {
        ConnectActionState::Blocked
    };
    steps.push(PluginStep {
        id: "path:local-bin".into(),
        agent: None,
        title: "Verify ~/.local/bin on PATH".into(),
        target: local_bin.to_string_lossy().into_owned(),
        state: path_gate_state,
        detail: path_status.detail(),
        commands: path_status.remediation(),
    });

    let prereq_blocked = !path_status.is_ok() || links_blocked;
    let prereq_reason = if !path_status.is_ok() {
        format!("Blocked until PATH check passes: {}", path_status.detail())
    } else {
        "Blocked until ~/.local/bin symlinks for `waylode-mcp` and `waylode-hook` are resolved."
            .into()
    };
    let prereq_cmds = path_status.remediation();

    // 3. Per-agent steps
    for target in &opts.agents {
        match target {
            PluginTarget::Cursor => {
                plan_cursor_install(env, prereq_blocked, &prereq_reason, &prereq_cmds, steps);
            }
            PluginTarget::Antigravity => {
                plan_antigravity_install(env, prereq_blocked, &prereq_reason, &prereq_cmds, steps);
            }
            PluginTarget::Claude => {
                for profile in claude_profiles {
                    plan_claude_profile_install(
                        env,
                        profile,
                        prereq_blocked,
                        &prereq_reason,
                        &prereq_cmds,
                        steps,
                    );
                }
            }
            PluginTarget::Codex => {
                plan_codex_install(env, prereq_blocked, &prereq_reason, &prereq_cmds, steps);
            }
        }
    }
}

fn plan_cursor_install(
    env: &PluginEnv<'_>,
    prereq_blocked: bool,
    prereq_reason: &str,
    prereq_cmds: &[String],
    steps: &mut Vec<PluginStep>,
) {
    let plugin_dir = cursor_plugin_dir(&env.home);
    if prereq_blocked {
        steps.push(PluginStep {
            id: "plugin:cursor".into(),
            agent: Some("cursor".into()),
            title: "Install Cursor local plugin bundle".into(),
            target: plugin_dir.to_string_lossy().into_owned(),
            state: ConnectActionState::Blocked,
            detail: prereq_reason.into(),
            commands: prereq_cmds.to_vec(),
        });
        return;
    }

    match verify_owned_or_absent(&plugin_dir) {
        Err(err) => {
            steps.push(PluginStep {
                id: "plugin:cursor".into(),
                agent: Some("cursor".into()),
                title: "Install Cursor local plugin bundle".into(),
                target: plugin_dir.to_string_lossy().into_owned(),
                state: ConnectActionState::Blocked,
                detail: err,
                commands: vec![format!(
                    "rm -rf {}",
                    shell_quote(&plugin_dir.to_string_lossy())
                )],
            });
        }
        Ok(already_owned) => {
            let hook_bin = env.hook_bin.as_ref().ok().map(PathBuf::as_path);
            let up_to_date = already_owned
                && cursor_bundle_matches(&plugin_dir, hook_bin, env.cursor_command_gate);
            steps.push(PluginStep {
                id: "plugin:cursor".into(),
                agent: Some("cursor".into()),
                title: "Install Cursor local plugin bundle".into(),
                target: plugin_dir.to_string_lossy().into_owned(),
                state: if up_to_date {
                    ConnectActionState::Done
                } else {
                    ConnectActionState::Todo
                },
                detail: if up_to_date {
                    "Cursor local plugin bundle is up to date with bare `waylode-mcp` and `waylode-hook`."
                        .into()
                } else if already_owned {
                    "Refreshes managed Cursor local plugin bundle in place.".into()
                } else {
                    "Extracts offline Cursor local plugin bundle with `.waylode-managed` marker."
                        .into()
                },
                commands: Vec::new(),
            });
        }
    }
}

fn plan_antigravity_install(
    env: &PluginEnv<'_>,
    prereq_blocked: bool,
    prereq_reason: &str,
    prereq_cmds: &[String],
    steps: &mut Vec<PluginStep>,
) {
    let config_dir =
        match resolve_antigravity_config_dir(Some(&env.home), env.antigravity_home.as_deref()) {
            Ok(dir) => dir,
            Err(err) => {
                steps.push(PluginStep {
                    id: "plugin:antigravity".into(),
                    agent: Some("antigravity".into()),
                    title: "Install Antigravity plugin bundle".into(),
                    target: String::new(),
                    state: ConnectActionState::Blocked,
                    detail: err,
                    commands: Vec::new(),
                });
                return;
            }
        };
    let plugin_dir = config_dir.join("plugins").join("waylode");
    if prereq_blocked {
        steps.push(PluginStep {
            id: "plugin:antigravity".into(),
            agent: Some("antigravity".into()),
            title: "Install Antigravity plugin bundle".into(),
            target: plugin_dir.to_string_lossy().into_owned(),
            state: ConnectActionState::Blocked,
            detail: prereq_reason.into(),
            commands: prereq_cmds.to_vec(),
        });
        return;
    }

    match verify_owned_or_absent(&plugin_dir) {
        Err(err) => {
            steps.push(PluginStep {
                id: "plugin:antigravity".into(),
                agent: Some("antigravity".into()),
                title: "Install Antigravity plugin bundle".into(),
                target: plugin_dir.to_string_lossy().into_owned(),
                state: ConnectActionState::Blocked,
                detail: err,
                commands: vec![format!(
                    "rm -rf {}",
                    shell_quote(&plugin_dir.to_string_lossy())
                )],
            });
        }
        Ok(already_owned) => {
            let up_to_date = already_owned && antigravity_bundle_matches(&plugin_dir);
            steps.push(PluginStep {
                id: "plugin:antigravity".into(),
                agent: Some("antigravity".into()),
                title: "Install Antigravity plugin bundle".into(),
                target: plugin_dir.to_string_lossy().into_owned(),
                state: if up_to_date {
                    ConnectActionState::Done
                } else {
                    ConnectActionState::Todo
                },
                detail: if up_to_date {
                    "Antigravity plugin bundle is up to date (bare `waylode-mcp` and `waylode-hook`)."
                        .into()
                } else if already_owned {
                    "Refreshes managed Antigravity plugin bundle and validates with `agy plugin validate`."
                        .into()
                } else {
                    "Extracts offline Antigravity plugin bundle with `.waylode-managed` marker and validates with `agy plugin validate`."
                        .into()
                },
                commands: Vec::new(),
            });
        }
    }
}

fn plan_claude_profile_install(
    env: &PluginEnv<'_>,
    profile_dir: &Path,
    prereq_blocked: bool,
    prereq_reason: &str,
    prereq_cmds: &[String],
    steps: &mut Vec<PluginStep>,
) {
    let marketplace_dir = claude_marketplace_dir(profile_dir);
    let profile_str = profile_dir.to_string_lossy().into_owned();
    let step_id = format!("plugin:claude:{profile_str}");

    if prereq_blocked {
        steps.push(PluginStep {
            id: step_id,
            agent: Some("claude".into()),
            title: format!("Install Claude Code offline plugin ({profile_str})"),
            target: marketplace_dir.to_string_lossy().into_owned(),
            state: ConnectActionState::Blocked,
            detail: prereq_reason.into(),
            commands: prereq_cmds.to_vec(),
        });
        return;
    }

    if let Err(err) = verify_owned_or_absent(&marketplace_dir) {
        steps.push(PluginStep {
            id: step_id,
            agent: Some("claude".into()),
            title: format!("Install Claude Code offline plugin ({profile_str})"),
            target: marketplace_dir.to_string_lossy().into_owned(),
            state: ConnectActionState::Blocked,
            detail: err,
            commands: vec![format!(
                "rm -rf {}",
                shell_quote(&marketplace_dir.to_string_lossy())
            )],
        });
        return;
    }

    let claude_program = (env.find_tool)("claude");
    let bundle_matches = claude_bundle_matches(&marketplace_dir);

    let (state, detail, commands) = match claude_program {
        None => (
            ConnectActionState::Todo,
            "Extracts offline Claude Code marketplace bundle; `claude` CLI not found on PATH so marketplace/plugin registration must be run once Claude Code is installed."
                .into(),
            vec![
                format!(
                    "CLAUDE_CONFIG_DIR={} claude plugin marketplace add {}",
                    shell_quote(&profile_str),
                    shell_quote(&marketplace_dir.to_string_lossy())
                ),
                format!(
                    "CLAUDE_CONFIG_DIR={} claude plugin install {CLAUDE_PLUGIN_ID}",
                    shell_quote(&profile_str)
                ),
            ],
        ),
        Some(program) => {
            let envs = [("CLAUDE_CONFIG_DIR", profile_dir.as_os_str())];
            let marketplace_state = inspect_claude_marketplace(&program, env.runner, &marketplace_dir, &envs);
            let plugin_installed = claude_plugin_is_enabled(&program, env.runner, &envs);
            let dup_reg = registration_for_with_env(
                IntegrationHost::Claude,
                SERVER_NAME,
                &program,
                env.runner,
                "waylode-mcp",
                &envs,
            );
            let has_dup_mcp = matches!(
                dup_reg,
                Registration::Current { .. }
                    | Registration::LegacyAbsolute { .. }
                    | Registration::Different { .. }
            );
            if bundle_matches
                && matches!(marketplace_state, MarketplaceState::Current)
                && plugin_installed
                && !has_dup_mcp
            {
                (
                    ConnectActionState::Done,
                    format!(
                        "Offline marketplace and `{CLAUDE_PLUGIN_ID}` plugin are registered for profile {profile_str} with no duplicate bare MCP server."
                    ),
                    Vec::new(),
                )
            } else {
                let mut notes = Vec::new();
                if !bundle_matches {
                    notes.push("writes offline marketplace bundle");
                }
                match marketplace_state {
                    MarketplaceState::Stale(old) => {
                        notes.push("re-registers relocated marketplace path");
                        let _ = old;
                    }
                    MarketplaceState::Missing | MarketplaceState::Unknown => {
                        notes.push("registers local marketplace");
                    }
                    MarketplaceState::Current => {}
                }
                if !plugin_installed {
                    notes.push("installs waylode@waylode");
                }
                if has_dup_mcp {
                    notes.push("removes duplicate bare waylode MCP entry");
                }
                (
                    ConnectActionState::Todo,
                    format!(
                        "Reconciles Claude Code profile {profile_str}: {}.",
                        notes.join(", ")
                    ),
                    Vec::new(),
                )
            }
        }
    };

    steps.push(PluginStep {
        id: step_id,
        agent: Some("claude".into()),
        title: format!("Install Claude Code offline plugin ({profile_str})"),
        target: marketplace_dir.to_string_lossy().into_owned(),
        state,
        detail,
        commands,
    });
}

fn plan_codex_install(
    env: &PluginEnv<'_>,
    prereq_blocked: bool,
    prereq_reason: &str,
    prereq_cmds: &[String],
    steps: &mut Vec<PluginStep>,
) {
    let target_cmd = "codex mcp add waylode -- waylode-mcp".to_string();
    if prereq_blocked {
        steps.push(PluginStep {
            id: "plugin:codex".into(),
            agent: Some("codex".into()),
            title: "Register bare `waylode-mcp` with Codex".into(),
            target: target_cmd,
            state: ConnectActionState::Blocked,
            detail: prereq_reason.into(),
            commands: prereq_cmds.to_vec(),
        });
        return;
    }

    let Some(program) = (env.find_tool)("codex") else {
        steps.push(PluginStep {
            id: "plugin:codex".into(),
            agent: Some("codex".into()),
            title: "Register bare `waylode-mcp` with Codex".into(),
            target: target_cmd.clone(),
            state: ConnectActionState::Blocked,
            detail: "`codex` CLI was not found on PATH.".into(),
            commands: vec![target_cmd],
        });
        return;
    };

    let reg = registration_for_with_env(
        IntegrationHost::Codex,
        SERVER_NAME,
        &program,
        env.runner,
        "waylode-mcp",
        &[],
    );
    let (state, detail, commands) = match reg {
        Registration::Current { .. } => (
            ConnectActionState::Done,
            "Codex is already registered with bare `waylode-mcp`.".into(),
            Vec::new(),
        ),
        Registration::Absent => (
            ConnectActionState::Todo,
            "Registers bare `waylode-mcp` in Codex via `codex mcp add waylode -- waylode-mcp`."
                .into(),
            Vec::new(),
        ),
        Registration::LegacyAbsolute { command, .. } => (
            ConnectActionState::Todo,
            format!(
                "Replaces absolute/legacy Codex MCP registration (`{command}`) with bare `waylode-mcp`."
            ),
            Vec::new(),
        ),
        Registration::Different { command, .. } if is_legacy_mcp_command(&command) => (
            ConnectActionState::Todo,
            format!(
                "Replaces absolute/legacy Codex MCP registration (`{command}`) with bare `waylode-mcp`."
            ),
            Vec::new(),
        ),
        Registration::Different { command, .. } => (
            ConnectActionState::Blocked,
            format!(
                "Left alone: Codex already has a non-Waylode `{SERVER_NAME}` registration (`{command}`)."
            ),
            vec!["codex mcp remove waylode".into(), target_cmd.clone()],
        ),
        Registration::Unknown(why) => (
            ConnectActionState::Blocked,
            format!("Could not inspect Codex MCP registry: {why}"),
            vec![target_cmd.clone()],
        ),
    };

    steps.push(PluginStep {
        id: "plugin:codex".into(),
        agent: Some("codex".into()),
        title: "Register bare `waylode-mcp` with Codex".into(),
        target: target_cmd,
        state,
        detail,
        commands,
    });
}

fn plan_uninstall(
    env: &PluginEnv<'_>,
    opts: &PluginOptions,
    claude_profiles: &[PathBuf],
    steps: &mut Vec<PluginStep>,
) {
    for target in &opts.agents {
        match target {
            PluginTarget::Cursor => {
                let plugin_dir = cursor_plugin_dir(&env.home);
                let (state, detail, commands) = match verify_owned_or_absent(&plugin_dir) {
                    Ok(false) => (
                        ConnectActionState::Done,
                        "No managed Cursor plugin directory present.".into(),
                        Vec::new(),
                    ),
                    Ok(true) => (
                        ConnectActionState::Todo,
                        "Removes Waylode-managed Cursor plugin directory.".into(),
                        Vec::new(),
                    ),
                    Err(err) => (
                        ConnectActionState::Blocked,
                        err,
                        vec![format!(
                            "rm -rf {}",
                            shell_quote(&plugin_dir.to_string_lossy())
                        )],
                    ),
                };
                steps.push(PluginStep {
                    id: "uninstall:cursor".into(),
                    agent: Some("cursor".into()),
                    title: "Uninstall Cursor local plugin bundle".into(),
                    target: plugin_dir.to_string_lossy().into_owned(),
                    state,
                    detail,
                    commands,
                });
            }
            PluginTarget::Antigravity => {
                match resolve_antigravity_config_dir(
                    Some(&env.home),
                    env.antigravity_home.as_deref(),
                ) {
                    Err(err) => {
                        steps.push(PluginStep {
                            id: "uninstall:antigravity".into(),
                            agent: Some("antigravity".into()),
                            title: "Uninstall Antigravity plugin bundle".into(),
                            target: String::new(),
                            state: ConnectActionState::Blocked,
                            detail: err,
                            commands: Vec::new(),
                        });
                    }
                    Ok(config_dir) => {
                        let plugin_dir = config_dir.join("plugins").join("waylode");
                        let (state, detail, commands) = match verify_owned_or_absent(&plugin_dir) {
                            Ok(false) => (
                                ConnectActionState::Done,
                                "No managed Antigravity plugin directory present.".into(),
                                Vec::new(),
                            ),
                            Ok(true) => (
                                ConnectActionState::Todo,
                                "Removes Waylode-managed Antigravity plugin directory.".into(),
                                Vec::new(),
                            ),
                            Err(err) => (
                                ConnectActionState::Blocked,
                                err,
                                vec![format!(
                                    "rm -rf {}",
                                    shell_quote(&plugin_dir.to_string_lossy())
                                )],
                            ),
                        };
                        steps.push(PluginStep {
                            id: "uninstall:antigravity".into(),
                            agent: Some("antigravity".into()),
                            title: "Uninstall Antigravity plugin bundle".into(),
                            target: plugin_dir.to_string_lossy().into_owned(),
                            state,
                            detail,
                            commands,
                        });
                    }
                }
            }
            PluginTarget::Claude => {
                for profile in claude_profiles {
                    let marketplace_dir = claude_marketplace_dir(profile);
                    let profile_str = profile.to_string_lossy().into_owned();
                    let (state, detail, commands) = match verify_owned_or_absent(&marketplace_dir) {
                        Err(err) => (
                            ConnectActionState::Blocked,
                            err,
                            vec![format!(
                                "rm -rf {}",
                                shell_quote(&marketplace_dir.to_string_lossy())
                            )],
                        ),
                        Ok(dir_exists) => {
                            let claude_has_plugin = (env.find_tool)("claude").is_some_and(|prog| {
                                let envs = [("CLAUDE_CONFIG_DIR", profile.as_os_str())];
                                claude_plugin_is_enabled(&prog, env.runner, &envs)
                                    || !matches!(
                                        inspect_claude_marketplace(
                                            &prog,
                                            env.runner,
                                            &marketplace_dir,
                                            &envs,
                                        ),
                                        MarketplaceState::Missing
                                    )
                            });
                            if dir_exists || claude_has_plugin {
                                (
                                    ConnectActionState::Todo,
                                    format!(
                                        "Uninstalls `{CLAUDE_PLUGIN_ID}` and removes managed offline marketplace for profile {profile_str}."
                                    ),
                                    Vec::new(),
                                )
                            } else {
                                (
                                    ConnectActionState::Done,
                                    format!(
                                        "No managed Waylode plugin or marketplace found in profile {profile_str}."
                                    ),
                                    Vec::new(),
                                )
                            }
                        }
                    };
                    steps.push(PluginStep {
                        id: format!("uninstall:claude:{profile_str}"),
                        agent: Some("claude".into()),
                        title: format!("Uninstall Claude Code offline plugin ({profile_str})"),
                        target: marketplace_dir.to_string_lossy().into_owned(),
                        state,
                        detail,
                        commands,
                    });
                }
            }
            PluginTarget::Codex => {
                let Some(program) = (env.find_tool)("codex") else {
                    steps.push(PluginStep {
                        id: "uninstall:codex".into(),
                        agent: Some("codex".into()),
                        title: "Remove Waylode MCP entry from Codex".into(),
                        target: "codex mcp remove waylode".into(),
                        state: ConnectActionState::Done,
                        detail: "`codex` CLI not found on PATH; nothing to uninstall.".into(),
                        commands: Vec::new(),
                    });
                    continue;
                };
                let reg = registration_for_with_env(
                    IntegrationHost::Codex,
                    SERVER_NAME,
                    &program,
                    env.runner,
                    "waylode-mcp",
                    &[],
                );
                let (state, detail, commands) = match reg {
                    Registration::Absent => (
                        ConnectActionState::Done,
                        "No `waylode` MCP entry present in Codex.".into(),
                        Vec::new(),
                    ),
                    Registration::Current { .. } => (
                        ConnectActionState::Todo,
                        "Removes Waylode-owned `waylode` MCP entry from Codex.".into(),
                        Vec::new(),
                    ),
                    Registration::LegacyAbsolute { command, .. } => (
                        ConnectActionState::Todo,
                        format!(
                            "Removes Waylode-owned `{SERVER_NAME}` MCP entry (`{command}`) from Codex."
                        ),
                        Vec::new(),
                    ),
                    Registration::Different { command, .. } if is_legacy_mcp_command(&command) => (
                        ConnectActionState::Todo,
                        format!(
                            "Removes Waylode-owned `{SERVER_NAME}` MCP entry (`{command}`) from Codex."
                        ),
                        Vec::new(),
                    ),
                    Registration::Different { command, .. } => (
                        ConnectActionState::Blocked,
                        format!(
                            "Left alone: Codex `{SERVER_NAME}` points to non-Waylode command `{command}`."
                        ),
                        vec!["codex mcp remove waylode".into()],
                    ),
                    Registration::Unknown(why) => (
                        ConnectActionState::Blocked,
                        format!("Could not inspect Codex MCP registry: {why}"),
                        vec!["codex mcp remove waylode".into()],
                    ),
                };
                steps.push(PluginStep {
                    id: "uninstall:codex".into(),
                    agent: Some("codex".into()),
                    title: "Remove Waylode MCP entry from Codex".into(),
                    target: "codex mcp remove waylode".into(),
                    state,
                    detail,
                    commands,
                });
            }
        }
    }
}

/// Executes a `PluginOptions` request. When `opts.dry_run` is true or
/// `opts.operation == PluginOperation::Status`, returns the plan without
/// mutating disk or running mutating host CLIs.
pub fn execute(env: &PluginEnv<'_>, opts: &PluginOptions) -> PluginOutcome {
    let plan = build_plan(env, opts);
    if opts.dry_run || opts.operation == PluginOperation::Status {
        return PluginOutcome {
            plan,
            results: Vec::new(),
        };
    }

    let mut results = Vec::new();
    for step in &plan.steps {
        let res = match step.state {
            ConnectActionState::Done => PluginStepResult {
                id: step.id.clone(),
                ok: true,
                message: step.detail.clone(),
            },
            ConnectActionState::Blocked => PluginStepResult {
                id: step.id.clone(),
                ok: false,
                message: step.detail.clone(),
            },
            ConnectActionState::Todo => match apply_step(env, step) {
                Ok(msg) => PluginStepResult {
                    id: step.id.clone(),
                    ok: true,
                    message: msg,
                },
                Err(err) => PluginStepResult {
                    id: step.id.clone(),
                    ok: false,
                    message: err,
                },
            },
        };
        results.push(res);
    }

    let updated_plan = build_plan(env, opts);
    PluginOutcome {
        plan: updated_plan,
        results,
    }
}

fn apply_step(env: &PluginEnv<'_>, step: &PluginStep) -> Result<String, String> {
    if let Some(name) = step.id.strip_prefix("link:") {
        let source = if name == "waylode-mcp" {
            env.mcp_bin.as_ref().map_err(Clone::clone)?
        } else {
            env.hook_bin.as_ref().map_err(Clone::clone)?
        };
        apply_link(Path::new(&step.target), source)?;
        return Ok(format!("Linked `{name}` at {}.", step.target));
    }

    if step.id == "plugin:cursor" {
        let plugin_dir = cursor_plugin_dir(&env.home);
        let hook_bin = env.hook_bin.as_ref().ok().map(PathBuf::as_path);
        write_cursor_bundle(&plugin_dir, hook_bin, env.cursor_command_gate)?;
        let cleaned = cleanup_waylode_json_mcp(&env.home.join(".cursor/mcp.json"))?;
        return Ok(if cleaned {
            format!(
                "Installed Cursor plugin bundle at {} and removed duplicate bare MCP entry.",
                plugin_dir.display()
            )
        } else {
            format!(
                "Installed Cursor plugin bundle at {}.",
                plugin_dir.display()
            )
        });
    }

    if step.id == "plugin:antigravity" {
        let config_dir =
            resolve_antigravity_config_dir(Some(&env.home), env.antigravity_home.as_deref())?;
        let plugin_dir = config_dir.join("plugins").join("waylode");
        write_antigravity_bundle(&plugin_dir)?;
        if let Some(program) = (env.find_tool)("agy") {
            agy_validate_plugin(&program, &plugin_dir, env.runner)?;
        }
        let cleaned = cleanup_waylode_json_mcp(&config_dir.join("mcp_config.json"))?;
        return Ok(if cleaned {
            format!(
                "Installed Antigravity plugin bundle at {} and removed duplicate bare MCP entry.",
                plugin_dir.display()
            )
        } else {
            format!(
                "Installed Antigravity plugin bundle at {}.",
                plugin_dir.display()
            )
        });
    }

    if let Some(profile_str) = step.id.strip_prefix("plugin:claude:") {
        let profile_dir = PathBuf::from(profile_str);
        return apply_claude_profile_install(env, &profile_dir);
    }

    if step.id == "plugin:codex" {
        return apply_codex_install(env);
    }

    if step.id == "uninstall:cursor" {
        let plugin_dir = cursor_plugin_dir(&env.home);
        remove_managed_plugin(&plugin_dir)?;
        return Ok(format!(
            "Removed managed Cursor plugin bundle at {}.",
            plugin_dir.display()
        ));
    }

    if step.id == "uninstall:antigravity" {
        let config_dir =
            resolve_antigravity_config_dir(Some(&env.home), env.antigravity_home.as_deref())?;
        let plugin_dir = config_dir.join("plugins").join("waylode");
        remove_managed_plugin(&plugin_dir)?;
        return Ok(format!(
            "Removed managed Antigravity plugin bundle at {}.",
            plugin_dir.display()
        ));
    }

    if let Some(profile_str) = step.id.strip_prefix("uninstall:claude:") {
        let profile_dir = PathBuf::from(profile_str);
        return apply_claude_profile_uninstall(env, &profile_dir);
    }

    if step.id == "uninstall:codex" {
        return apply_codex_uninstall(env);
    }

    Err(format!("unknown plugin step `{}`", step.id))
}

fn apply_claude_profile_install(env: &PluginEnv<'_>, profile_dir: &Path) -> Result<String, String> {
    let marketplace_dir = claude_marketplace_dir(profile_dir);
    write_claude_marketplace_bundle(&marketplace_dir)?;

    let Some(program) = (env.find_tool)("claude") else {
        return Ok(format!(
            "Extracted offline Claude Code marketplace at {} (`claude` CLI not found on PATH).",
            marketplace_dir.display()
        ));
    };

    let profile_str = profile_dir.to_string_lossy().into_owned();
    let envs = [("CLAUDE_CONFIG_DIR", profile_dir.as_os_str())];
    let marketplace_str = marketplace_dir.to_string_lossy().into_owned();

    // Detect relocated home / stale marketplace path and re-register cleanly.
    match inspect_claude_marketplace(&program, env.runner, &marketplace_dir, &envs) {
        MarketplaceState::Current => {}
        MarketplaceState::Stale(_) => {
            let rm_args = vec![
                "plugin".into(),
                "marketplace".into(),
                "remove".into(),
                SERVER_NAME.into(),
            ];
            let _ = env.runner.run_with_env(&program, &rm_args, &envs);
            let add_args = vec![
                "plugin".into(),
                "marketplace".into(),
                "add".into(),
                marketplace_str.clone(),
            ];
            let add_run = env.runner.run_with_env(&program, &add_args, &envs)?;
            if !add_run.success {
                return Err(format!(
                    "Claude Code refused `plugin marketplace add`: {}",
                    cap(&add_run.output)
                ));
            }
        }
        MarketplaceState::Missing | MarketplaceState::Unknown => {
            let add_args = vec![
                "plugin".into(),
                "marketplace".into(),
                "add".into(),
                marketplace_str.clone(),
            ];
            let add_run = env.runner.run_with_env(&program, &add_args, &envs)?;
            if !add_run.success {
                return Err(format!(
                    "Claude Code refused `plugin marketplace add`: {}",
                    cap(&add_run.output)
                ));
            }
        }
    }

    // Install (or refresh) the plugin from the local offline marketplace.
    let install_args = vec!["plugin".into(), "install".into(), CLAUDE_PLUGIN_ID.into()];
    let install_run = env.runner.run_with_env(&program, &install_args, &envs)?;
    if !install_run.success {
        return Err(format!(
            "Claude Code refused `plugin install {CLAUDE_PLUGIN_ID}`: {}",
            cap(&install_run.output)
        ));
    }

    // Remove any duplicate bare `waylode` MCP server in this profile.
    let cleaned = apply_cleanup_duplicate(&program, env.runner, Some(profile_dir))?;
    Ok(if cleaned {
        format!(
            "Installed `{CLAUDE_PLUGIN_ID}` offline for profile {profile_str} and removed duplicate bare MCP entry."
        )
    } else {
        format!("Installed `{CLAUDE_PLUGIN_ID}` offline for profile {profile_str}.")
    })
}

fn apply_claude_profile_uninstall(
    env: &PluginEnv<'_>,
    profile_dir: &Path,
) -> Result<String, String> {
    let marketplace_dir = claude_marketplace_dir(profile_dir);
    let profile_str = profile_dir.to_string_lossy().into_owned();
    let envs = [("CLAUDE_CONFIG_DIR", profile_dir.as_os_str())];

    // Check ownership BEFORE touching CLI or disk.
    let owned_dir = verify_owned_or_absent(&marketplace_dir)?;

    if let Some(program) = (env.find_tool)("claude") {
        let uninstall_args = vec!["plugin".into(), "uninstall".into(), CLAUDE_PLUGIN_ID.into()];
        let _ = env.runner.run_with_env(&program, &uninstall_args, &envs);

        let rm_mkt_args = vec![
            "plugin".into(),
            "marketplace".into(),
            "remove".into(),
            SERVER_NAME.into(),
        ];
        let _ = env.runner.run_with_env(&program, &rm_mkt_args, &envs);
    }

    if owned_dir {
        remove_managed_plugin(&marketplace_dir)?;
    }

    Ok(format!(
        "Uninstalled `{CLAUDE_PLUGIN_ID}` and removed managed marketplace from profile {profile_str}."
    ))
}

fn apply_codex_install(env: &PluginEnv<'_>) -> Result<String, String> {
    let program =
        (env.find_tool)("codex").ok_or_else(|| "`codex` CLI is no longer on PATH".to_string())?;
    let reg = registration_for_with_env(
        IntegrationHost::Codex,
        SERVER_NAME,
        &program,
        env.runner,
        "waylode-mcp",
        &[],
    );
    match reg {
        Registration::Current { .. } => {
            return Ok("Codex already registered with bare `waylode-mcp`.".into());
        }
        Registration::LegacyAbsolute { .. } => {
            let rm_args = vec!["mcp".into(), "remove".into(), SERVER_NAME.into()];
            let rm_run = env.runner.run(&program, &rm_args)?;
            if !rm_run.success {
                return Err(format!(
                    "Codex refused to remove stale `{SERVER_NAME}` registration: {}",
                    cap(&rm_run.output)
                ));
            }
        }
        Registration::Different { command, .. } if is_legacy_mcp_command(&command) => {
            let rm_args = vec!["mcp".into(), "remove".into(), SERVER_NAME.into()];
            let rm_run = env.runner.run(&program, &rm_args)?;
            if !rm_run.success {
                return Err(format!(
                    "Codex refused to remove stale `{SERVER_NAME}` registration: {}",
                    cap(&rm_run.output)
                ));
            }
        }
        Registration::Different { command, .. } => {
            return Err(format!(
                "refusing to overwrite non-Waylode Codex `{SERVER_NAME}` registration (`{command}`)"
            ));
        }
        Registration::Unknown(why) => {
            return Err(format!("could not inspect Codex MCP registry: {why}"));
        }
        Registration::Absent => {}
    }

    let suppress_devmap = (env.find_tool)("devmap").is_some()
        || env
            .runner
            .run(
                &program,
                &["mcp".into(), "get".into(), "devmap".into(), "--json".into()],
            )
            .is_ok_and(|r| r.success);
    let mut add_args = vec!["mcp".into(), "add".into(), SERVER_NAME.into()];
    if suppress_devmap {
        add_args.extend(["--env".into(), "WAYLODE_MCP_NO_DEVMAP=1".into()]);
    }
    add_args.extend(["--".into(), "waylode-mcp".into()]);

    let add_run = env.runner.run(&program, &add_args)?;
    if add_run.success {
        Ok("Registered bare `waylode-mcp` in Codex.".into())
    } else {
        Err(format!("Codex refused `mcp add`: {}", cap(&add_run.output)))
    }
}

fn apply_codex_uninstall(env: &PluginEnv<'_>) -> Result<String, String> {
    let Some(program) = (env.find_tool)("codex") else {
        return Ok("`codex` CLI not found on PATH; nothing removed.".into());
    };
    let reg = registration_for_with_env(
        IntegrationHost::Codex,
        SERVER_NAME,
        &program,
        env.runner,
        "waylode-mcp",
        &[],
    );
    match reg {
        Registration::Absent => Ok("No `waylode` MCP entry present in Codex.".into()),
        Registration::Current { .. } | Registration::LegacyAbsolute { .. } => {
            let rm_args = vec!["mcp".into(), "remove".into(), SERVER_NAME.into()];
            let run = env.runner.run(&program, &rm_args)?;
            if run.success {
                Ok("Removed Waylode MCP entry from Codex.".into())
            } else {
                Err(format!("Codex refused `mcp remove`: {}", cap(&run.output)))
            }
        }
        Registration::Different { command, .. } if is_legacy_mcp_command(&command) => {
            let rm_args = vec!["mcp".into(), "remove".into(), SERVER_NAME.into()];
            let run = env.runner.run(&program, &rm_args)?;
            if run.success {
                Ok("Removed Waylode MCP entry from Codex.".into())
            } else {
                Err(format!("Codex refused `mcp remove`: {}", cap(&run.output)))
            }
        }
        Registration::Different { command, .. } => Err(format!(
            "refusing to remove non-Waylode Codex `{SERVER_NAME}` registration (`{command}`)"
        )),
        Registration::Unknown(why) => Err(format!("could not inspect Codex MCP registry: {why}")),
    }
}

/* ── Bundle writers & checkers ────────────────────────────────────────────── */

pub fn cursor_plugin_dir(home: &Path) -> PathBuf {
    home.join(".cursor")
        .join("plugins")
        .join("local")
        .join("waylode")
}

pub fn claude_marketplace_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(CLAUDE_MARKETPLACE_DIR_NAME)
}

fn ensure_non_symlink_dir_all(dir: &Path) -> Result<(), String> {
    check_existing_ancestors_no_symlink(dir)?;
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(path) = cur {
        if path.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing to traverse symlinked directory {}",
                        path.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!("{} exists and is not a directory", path.display()));
                }
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing.push(path.to_path_buf());
                cur = path.parent();
            }
            Err(err) => return Err(format!("could not inspect {}: {err}", path.display())),
        }
    }
    for path in missing.into_iter().rev() {
        ensure_non_symlink_dir(&path)?;
    }
    Ok(())
}

fn windows_double_quote(raw: &str) -> String {
    format!("\"{}\"", raw.replace('"', "\\\""))
}

/// Rewrites bare `waylode-hook <args>` entries in `cursor-hooks.json` to invoke
/// the resolved `hook_bin` path directly (matching `rewrite_agy_hooks_for` in
/// `agy_plugin.rs`) so Cursor `preToolUse` collision checks work without
/// `waylode-hook` on `PATH`.
pub(crate) fn rewrite_cursor_hooks_for(
    raw_hooks_json: &str,
    hook_bin: Option<&Path>,
    windows: bool,
) -> Result<String, String> {
    let Some(hook_bin) = hook_bin else {
        return Ok(raw_hooks_json.to_owned());
    };
    let mut parsed: serde_json::Value = serde_json::from_str(raw_hooks_json)
        .map_err(|e| format!("plugins/waylode/hooks/cursor-hooks.json is invalid JSON: {e}"))?;
    let quoted_hook = if windows {
        windows_double_quote(&hook_bin.to_string_lossy())
    } else {
        shell_quote(&hook_bin.to_string_lossy())
    };
    let prefix = "waylode-hook ";

    if let Some(root) = parsed
        .get_mut("hooks")
        .and_then(serde_json::Value::as_object_mut)
    {
        for (_event, entries) in root.iter_mut() {
            let Some(arr) = entries.as_array_mut() else {
                continue;
            };
            for item in arr.iter_mut() {
                if let Some(nested) = item
                    .get_mut("hooks")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    for handler in nested.iter_mut() {
                        if let Some(cmd) =
                            handler.get("command").and_then(serde_json::Value::as_str)
                        {
                            if let Some(rest) = cmd.strip_prefix(prefix) {
                                handler["command"] =
                                    serde_json::Value::String(format!("{quoted_hook} {rest}"));
                            }
                        }
                    }
                } else if let Some(cmd) = item.get("command").and_then(serde_json::Value::as_str) {
                    if let Some(rest) = cmd.strip_prefix(prefix) {
                        item["command"] =
                            serde_json::Value::String(format!("{quoted_hook} {rest}"));
                    }
                }
            }
        }
    }

    let mut out = serde_json::to_string_pretty(&parsed)
        .map_err(|e| format!("could not serialize rewritten cursor-hooks.json: {e}"))?;
    out.push('\n');
    Ok(out)
}

/// The `cursor-hooks.json` Waylode installs: the shipped file, and with
/// `command_gate` one more `preToolUse` entry, marked [`CURSOR_PLUGIN`], that
/// judges each shell command. The entry is not in the shipped file because
/// Cursor would then start a process for every command of everyone who has the
/// plugin, whether they asked for the check or not.
fn cursor_hooks_json(hook_bin: Option<&Path>, command_gate: bool) -> Result<String, String> {
    if !command_gate {
        return rewrite_cursor_hooks_for(CANONICAL_CURSOR_HOOKS_JSON, hook_bin, cfg!(windows));
    }
    let mut parsed: serde_json::Value = serde_json::from_str(CANONICAL_CURSOR_HOOKS_JSON)
        .map_err(|e| format!("plugins/waylode/hooks/cursor-hooks.json is invalid JSON: {e}"))?;
    parsed
        .pointer_mut("/hooks/preToolUse")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or("plugins/waylode/hooks/cursor-hooks.json has no preToolUse list")?
        .push(serde_json::json!({
            "matcher": "^(Shell|Bash)$",
            "command": format!("waylode-hook command-gate {CURSOR_PLUGIN}"),
            "timeout": 10,
        }));
    let mut raw = serde_json::to_string_pretty(&parsed)
        .map_err(|e| format!("could not serialize cursor-hooks.json: {e}"))?;
    raw.push('\n');
    rewrite_cursor_hooks_for(&raw, hook_bin, cfg!(windows))
}

fn write_cursor_bundle(
    plugin_dir: &Path,
    hook_bin: Option<&Path>,
    command_gate: bool,
) -> Result<(), String> {
    check_existing_ancestors_no_symlink(plugin_dir)?;
    let _ = verify_owned_or_absent(plugin_dir)?;
    ensure_non_symlink_dir_all(plugin_dir)?;
    ensure_non_symlink_dir(&plugin_dir.join(".cursor-plugin"))?;
    ensure_non_symlink_dir(&plugin_dir.join("hooks"))?;

    write_regular_file(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("plugin.json"),
        CANONICAL_PLUGIN_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join(".cursor-plugin").join("plugin.json"),
        CURSOR_PLUGIN_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join(".mcp.json"),
        CANONICAL_DOT_MCP_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("mcp.json"),
        CANONICAL_MCP_JSON.as_bytes(),
        false,
    )?;
    let cursor_hooks_json = cursor_hooks_json(hook_bin, command_gate)?;
    write_regular_file(
        &plugin_dir.join("hooks").join("cursor-hooks.json"),
        cursor_hooks_json.as_bytes(),
        false,
    )?;
    write_assets(plugin_dir)?;
    write_unprefixed_skills(plugin_dir)?;
    Ok(())
}

fn cursor_bundle_matches(plugin_dir: &Path, hook_bin: Option<&Path>, command_gate: bool) -> bool {
    let Ok(expected_hooks) = cursor_hooks_json(hook_bin, command_gate) else {
        return false;
    };
    file_matches(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
    ) && file_matches(
        &plugin_dir.join("plugin.json"),
        CANONICAL_PLUGIN_JSON.as_bytes(),
    ) && file_matches(
        &plugin_dir.join(".cursor-plugin").join("plugin.json"),
        CURSOR_PLUGIN_JSON.as_bytes(),
    ) && file_matches(
        &plugin_dir.join(".mcp.json"),
        CANONICAL_DOT_MCP_JSON.as_bytes(),
    ) && file_matches(&plugin_dir.join("mcp.json"), CANONICAL_MCP_JSON.as_bytes())
        && file_matches(
            &plugin_dir.join("hooks").join("cursor-hooks.json"),
            expected_hooks.as_bytes(),
        )
}

fn write_antigravity_bundle(plugin_dir: &Path) -> Result<(), String> {
    check_existing_ancestors_no_symlink(plugin_dir)?;
    let _ = verify_owned_or_absent(plugin_dir)?;
    ensure_non_symlink_dir_all(plugin_dir)?;

    write_regular_file(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("plugin.json"),
        CANONICAL_PLUGIN_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("mcp.json"),
        CANONICAL_MCP_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("mcp_config.json"),
        CANONICAL_MCP_CONFIG_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("hooks.json"),
        CANONICAL_AGY_HOOKS_JSON.as_bytes(),
        false,
    )?;
    write_antigravity_skills(plugin_dir)?;
    Ok(())
}

fn antigravity_bundle_matches(plugin_dir: &Path) -> bool {
    file_matches(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
    ) && file_matches(
        &plugin_dir.join("plugin.json"),
        CANONICAL_PLUGIN_JSON.as_bytes(),
    ) && file_matches(&plugin_dir.join("mcp.json"), CANONICAL_MCP_JSON.as_bytes())
        && file_matches(
            &plugin_dir.join("mcp_config.json"),
            CANONICAL_MCP_CONFIG_JSON.as_bytes(),
        )
        && file_matches(
            &plugin_dir.join("hooks.json"),
            CANONICAL_AGY_HOOKS_JSON.as_bytes(),
        )
}

fn write_claude_marketplace_bundle(marketplace_dir: &Path) -> Result<(), String> {
    check_existing_ancestors_no_symlink(marketplace_dir)?;
    let _ = verify_owned_or_absent(marketplace_dir)?;
    ensure_non_symlink_dir_all(marketplace_dir)?;
    ensure_non_symlink_dir(&marketplace_dir.join(".claude-plugin"))?;

    write_regular_file(
        &marketplace_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
        false,
    )?;
    write_regular_file(
        &marketplace_dir
            .join(".claude-plugin")
            .join("marketplace.json"),
        CLAUDE_MARKETPLACE_JSON.as_bytes(),
        false,
    )?;

    let plugin_dir = marketplace_dir.join("plugins").join("waylode");
    ensure_non_symlink_dir_all(&plugin_dir)?;
    ensure_non_symlink_dir(&plugin_dir.join(".claude-plugin"))?;
    ensure_non_symlink_dir(&plugin_dir.join("hooks"))?;
    write_regular_file(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("plugin.json"),
        CANONICAL_PLUGIN_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join(".claude-plugin").join("plugin.json"),
        CLAUDE_PLUGIN_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join(".mcp.json"),
        CANONICAL_DOT_MCP_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("mcp.json"),
        CANONICAL_MCP_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("hooks").join("hooks.json"),
        CANONICAL_CLAUDE_HOOKS_JSON.as_bytes(),
        false,
    )?;
    write_regular_file(
        &plugin_dir.join("hooks").join("waylode-worktree.sh"),
        CANONICAL_WORKTREE_SH.as_bytes(),
        true,
    )?;
    write_assets(&plugin_dir)?;
    write_unprefixed_skills(&plugin_dir)?;
    Ok(())
}

fn claude_bundle_matches(marketplace_dir: &Path) -> bool {
    let plugin_dir = marketplace_dir.join("plugins").join("waylode");
    file_matches(
        &marketplace_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
    ) && file_matches(
        &marketplace_dir
            .join(".claude-plugin")
            .join("marketplace.json"),
        CLAUDE_MARKETPLACE_JSON.as_bytes(),
    ) && file_matches(
        &plugin_dir.join(".claude-plugin").join("plugin.json"),
        CLAUDE_PLUGIN_JSON.as_bytes(),
    ) && file_matches(
        &plugin_dir.join(".mcp.json"),
        CANONICAL_DOT_MCP_JSON.as_bytes(),
    ) && file_matches(
        &plugin_dir.join("hooks").join("hooks.json"),
        CANONICAL_CLAUDE_HOOKS_JSON.as_bytes(),
    ) && file_matches(
        &plugin_dir.join("hooks").join("waylode-worktree.sh"),
        CANONICAL_WORKTREE_SH.as_bytes(),
    )
}

fn write_assets(plugin_dir: &Path) -> Result<(), String> {
    let assets_dir = plugin_dir.join("assets");
    ensure_non_symlink_dir(&assets_dir)?;
    write_regular_file(&assets_dir.join("logo.png"), CANONICAL_LOGO_PNG, false)?;
    write_regular_file(
        &assets_dir.join("logo.svg"),
        CANONICAL_LOGO_SVG.as_bytes(),
        false,
    )?;
    Ok(())
}

fn write_unprefixed_skills(plugin_dir: &Path) -> Result<(), String> {
    let skills_root = plugin_dir.join("skills");
    ensure_non_symlink_dir(&skills_root)?;
    for (installed_name, body) in SKILLS {
        let short = installed_name
            .strip_prefix(ANTIGRAVITY_SKILL_PREFIX)
            .unwrap_or(installed_name);
        let dir = skills_root.join(short);
        ensure_non_symlink_dir(&dir)?;
        write_regular_file(&dir.join("SKILL.md"), body.as_bytes(), false)?;
    }
    for (installed_name, rel_path, body) in SKILL_SUBFILES {
        let short = installed_name
            .strip_prefix(ANTIGRAVITY_SKILL_PREFIX)
            .unwrap_or(installed_name);
        let target = skills_root.join(short).join(rel_path);
        if let Some(parent) = target.parent() {
            ensure_non_symlink_dir(parent)?;
        }
        write_regular_file(&target, body.as_bytes(), false)?;
    }
    Ok(())
}

fn write_antigravity_skills(plugin_dir: &Path) -> Result<(), String> {
    let skills_root = plugin_dir.join("skills");
    ensure_non_symlink_dir(&skills_root)?;
    for (installed_name, body) in SKILLS {
        let dir = skills_root.join(installed_name);
        ensure_non_symlink_dir(&dir)?;
        let rewritten = for_antigravity(installed_name, body);
        write_regular_file(&dir.join("SKILL.md"), rewritten.as_bytes(), false)?;
    }
    for (installed_name, rel_path, body) in SKILL_SUBFILES {
        let target = skills_root.join(installed_name).join(rel_path);
        if let Some(parent) = target.parent() {
            ensure_non_symlink_dir(parent)?;
        }
        write_regular_file(&target, body.as_bytes(), false)?;
    }
    Ok(())
}

fn file_matches(path: &Path, expected: &[u8]) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        && std::fs::read(path).is_ok_and(|bytes| bytes == expected)
}

/// Removes a duplicate `waylode` entry from a host JSON MCP file (`~/.cursor/mcp.json`
/// or `<antigravity_config>/mcp_config.json`) ONLY if it points to a Waylode MCP binary.
fn cleanup_waylode_json_mcp(path: &Path) -> Result<bool, String> {
    match inspect_mcp_servers_json(
        path,
        SERVER_NAME,
        CommandMode::Portable,
        Path::new(""),
        Path::new(""),
    ) {
        Registration::Current { .. } | Registration::LegacyAbsolute { .. } => {
            remove_mcp_server_from_json(path, SERVER_NAME)?;
            Ok(true)
        }
        Registration::Different { command, .. } if is_legacy_mcp_command(&command) => {
            remove_mcp_server_from_json(path, SERVER_NAME)?;
            Ok(true)
        }
        Registration::Absent | Registration::Different { .. } | Registration::Unknown(_) => {
            Ok(false)
        }
    }
}

/* ── Claude Code marketplace & plugin inspection ──────────────────────────── */

#[derive(Debug, PartialEq, Eq)]
enum MarketplaceState {
    Current,
    Stale(String),
    Missing,
    Unknown,
}

fn inspect_claude_marketplace(
    program: &str,
    runner: &dyn CliRunner,
    expected_dir: &Path,
    envs: &[(&str, &OsStr)],
) -> MarketplaceState {
    let args = vec![
        "plugin".into(),
        "marketplace".into(),
        "list".into(),
        "--json".into(),
    ];
    let Ok(run) = runner.run_with_env(program, &args, envs) else {
        return MarketplaceState::Unknown;
    };
    if !run.success {
        return MarketplaceState::Unknown;
    }
    let Some(serde_json::Value::Array(items)) = json_value(&run.output) else {
        return MarketplaceState::Unknown;
    };
    for item in items {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if name != SERVER_NAME {
            continue;
        }
        let loc = item
            .get("path")
            .or_else(|| item.get("location"))
            .or_else(|| item.get("installLocation"))
            .or_else(|| item.get("source").and_then(|s| s.get("path")))
            .or_else(|| item.get("source"))
            .and_then(|v| v.as_str());
        return match loc {
            Some(found) if same_file(Path::new(found), expected_dir) => MarketplaceState::Current,
            Some(found) => MarketplaceState::Stale(found.to_string()),
            None => MarketplaceState::Stale(String::new()),
        };
    }
    MarketplaceState::Missing
}

fn claude_plugin_is_enabled(
    program: &str,
    runner: &dyn CliRunner,
    envs: &[(&str, &OsStr)],
) -> bool {
    let args = vec!["plugin".into(), "list".into(), "--json".into()];
    let Ok(run) = runner.run_with_env(program, &args, envs) else {
        return false;
    };
    if !run.success {
        return false;
    }
    let Some(serde_json::Value::Array(plugins)) = json_value(&run.output) else {
        return false;
    };
    plugins.iter().any(|p| {
        p.get("enabled").and_then(|e| e.as_bool()) == Some(true)
            && p.get("id")
                .and_then(|i| i.as_str())
                .is_some_and(|id| id == CLAUDE_PLUGIN_ID || id.starts_with("waylode@"))
    })
}

/* ── Real environment entrypoint & formatting ─────────────────────────────── */

/// Executes a `waylode-hook plugin ...` request against the real host environment.
pub fn run_for_this_host(opts: &PluginOptions) -> PluginOutcome {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let path_env = std::env::var_os("PATH");
    let antigravity_home = std::env::var_os("ANTIGRAVITY_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let claude_config_dir_env = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let claude_extra_dirs_env =
        std::env::var_os("GITPULSE_CLAUDE_CONFIG_DIRS").filter(|v| !v.is_empty());
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mcp_bin = crate::insights::bundled_binary_compat(
        "WAYLODE_MCP_PATH",
        "GITPULSE_MCP_PATH",
        "waylode-mcp",
    );
    let hook_bin = crate::insights::bundled_binary_compat(
        "WAYLODE_HOOK_PATH",
        "GITPULSE_HOOK_PATH",
        "waylode-hook",
    );
    let find = |name: &str| process::find_external_tool(name);
    let env = PluginEnv {
        home,
        path_env,
        antigravity_home,
        claude_config_dir_env,
        claude_extra_dirs_env,
        xdg_config_home,
        mcp_bin,
        hook_bin,
        find_tool: &find,
        runner: &BoundedCliRunner,
        cursor_command_gate: crate::tool_config::cursor_command_gate(),
    };
    execute(&env, opts)
}

/// Formats a `PluginOutcome` as human-readable text for terminal output.
pub fn format_outcome_text(outcome: &PluginOutcome) -> String {
    let mut out = String::new();
    let op_label = match outcome.plan.operation {
        PluginOperation::Install => {
            if outcome.plan.dry_run {
                "install (dry-run)"
            } else {
                "install"
            }
        }
        PluginOperation::Status => "status",
        PluginOperation::Uninstall => {
            if outcome.plan.dry_run {
                "uninstall (dry-run)"
            } else {
                "uninstall"
            }
        }
    };
    out.push_str(&format!("waylode-hook plugin {op_label}\n"));
    for step in &outcome.plan.steps {
        let tag = match step.state {
            ConnectActionState::Done => "ok",
            ConnectActionState::Todo => "todo",
            ConnectActionState::Blocked => "blocked",
        };
        out.push_str(&format!("  [{tag:<7}] {} ({})\n", step.title, step.target));
        out.push_str(&format!("            {}\n", step.detail));
        for cmd in &step.commands {
            out.push_str(&format!("            remediation: {cmd}\n"));
        }
    }
    if !outcome.results.is_empty() {
        out.push_str("Results:\n");
        for r in &outcome.results {
            let tag = if r.ok { "ok" } else { "err" };
            out.push_str(&format!("  [{tag:<3}] {}: {}\n", r.id, r.message));
        }
    }
    out
}

/* ── Tests ────────────────────────────────────────────────────────────────── */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_connect::CliRun;
    use std::cell::RefCell;

    #[derive(Clone, Debug)]
    struct RecordedCall {
        program: String,
        args: Vec<String>,
        envs: Vec<(String, String)>,
    }

    type MockResponder = Box<dyn Fn(&str, &[String], &[(&str, &str)]) -> Result<CliRun, String>>;

    struct MockRunner {
        calls: RefCell<Vec<RecordedCall>>,
        responder: MockResponder,
    }

    impl MockRunner {
        fn new(
            f: impl Fn(&str, &[String], &[(&str, &str)]) -> Result<CliRun, String> + 'static,
        ) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                responder: Box::new(f),
            }
        }

        fn calls(&self) -> Vec<RecordedCall> {
            self.calls.borrow().clone()
        }
    }

    impl CliRunner for MockRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
            self.run_with_env(program, args, &[])
        }

        fn run_with_env(
            &self,
            program: &str,
            args: &[String],
            envs: &[(&str, &OsStr)],
        ) -> Result<CliRun, String> {
            let owned_envs: Vec<(String, String)> = envs
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.to_string_lossy().into_owned()))
                .collect();
            self.calls.borrow_mut().push(RecordedCall {
                program: program.to_string(),
                args: args.to_vec(),
                envs: owned_envs.clone(),
            });
            let str_envs: Vec<(&str, &str)> = owned_envs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            (self.responder)(program, args, &str_envs)
        }
    }

    fn make_fake_bins(root: &Path) -> (PathBuf, PathBuf) {
        let bin_dir = root.join("app-bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = bin_dir.join("waylode-mcp");
        let hook = bin_dir.join("waylode-hook");
        std::fs::write(&mcp, b"#!/bin/sh\n").unwrap();
        std::fs::write(&hook, b"#!/bin/sh\n").unwrap();
        (mcp, hook)
    }

    fn env_with_path<'a>(
        home: PathBuf,
        mcp: PathBuf,
        hook: PathBuf,
        path_env: Option<OsString>,
        find_tool: &'a dyn Fn(&str) -> Option<String>,
        runner: &'a dyn CliRunner,
    ) -> PluginEnv<'a> {
        PluginEnv {
            home,
            path_env,
            antigravity_home: None,
            claude_config_dir_env: None,
            claude_extra_dirs_env: None,
            xdg_config_home: None,
            mcp_bin: Ok(mcp),
            hook_bin: Ok(hook),
            find_tool,
            runner,
            cursor_command_gate: false,
        }
    }

    #[test]
    fn embedded_manifests_are_valid_json_with_bare_commands() {
        let plugin: serde_json::Value = serde_json::from_str(CANONICAL_PLUGIN_JSON).unwrap();
        assert_eq!(plugin["name"], "waylode");

        let dot_mcp: serde_json::Value = serde_json::from_str(CANONICAL_DOT_MCP_JSON).unwrap();
        assert_eq!(dot_mcp["mcpServers"]["waylode"]["command"], "waylode-mcp");

        let mcp: serde_json::Value = serde_json::from_str(CANONICAL_MCP_JSON).unwrap();
        assert_eq!(mcp["mcpServers"]["waylode"]["command"], "waylode-mcp");

        let mcp_cfg: serde_json::Value = serde_json::from_str(CANONICAL_MCP_CONFIG_JSON).unwrap();
        assert_eq!(mcp_cfg["mcpServers"]["waylode"]["command"], "waylode-mcp");

        let claude_hooks: serde_json::Value =
            serde_json::from_str(CANONICAL_CLAUDE_HOOKS_JSON).unwrap();
        assert!(claude_hooks["hooks"]["PreToolUse"].is_array());
        assert!(CANONICAL_CLAUDE_HOOKS_JSON.contains("waylode-hook collision-guard"));

        let cursor_hooks: serde_json::Value =
            serde_json::from_str(CANONICAL_CURSOR_HOOKS_JSON).unwrap();
        assert_eq!(
            cursor_hooks["hooks"]["sessionStart"][0]["command"],
            "waylode-hook peer-inbox"
        );

        let agy_hooks: serde_json::Value = serde_json::from_str(CANONICAL_AGY_HOOKS_JSON).unwrap();
        assert!(agy_hooks["waylode"]["SessionStart"].is_array());
        assert!(agy_hooks["waylode"].get("PreToolUse").is_none());
    }

    #[test]
    fn path_probe_detects_ok_missing_and_shadowed() {
        let tmp = tempfile::tempdir().unwrap();
        let local_bin = tmp.path().join(".local/bin");
        let cargo_bin = tmp.path().join(".cargo/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&cargo_bin).unwrap();

        // Missing from PATH
        let missing = probe_path_status(&local_bin, Some(cargo_bin.as_os_str()));
        assert!(matches!(
            missing,
            PluginPathProbeStatus::MissingFromPath { .. }
        ));
        assert!(!missing.remediation().is_empty());

        // Present and unshadowed
        let ok_path = std::env::join_paths([&local_bin, &cargo_bin]).unwrap();
        assert_eq!(
            probe_path_status(&local_bin, Some(&ok_path)),
            PluginPathProbeStatus::Ok
        );

        // Shadowed by earlier binary in ~/.cargo/bin
        let bin_name = if cfg!(windows) {
            "waylode-mcp.exe"
        } else {
            "waylode-mcp"
        };
        std::fs::write(cargo_bin.join(bin_name), b"old").unwrap();
        std::fs::write(local_bin.join(bin_name), b"new").unwrap();
        let shadowed_path = std::env::join_paths([&cargo_bin, &local_bin]).unwrap();
        let shadowed = probe_path_status(&local_bin, Some(&shadowed_path));
        assert!(matches!(shadowed, PluginPathProbeStatus::Shadowed { .. }));
        assert!(!shadowed.remediation().is_empty());
    }

    #[test]
    fn dry_run_install_all_agents_plans_everything_without_mutating_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());

        let runner = MockRunner::new(|_prog, args, _envs| {
            if args == ["plugin", "marketplace", "list", "--json"]
                || args == ["plugin", "list", "--json"]
            {
                return Ok(CliRun {
                    success: true,
                    output: "[]".into(),
                });
            }
            if args.first().map(String::as_str) == Some("mcp")
                && args.get(1).map(String::as_str) == Some("get")
            {
                return Ok(CliRun {
                    success: false,
                    output: "No MCP server named waylode".into(),
                });
            }
            panic!("unexpected mutating CLI call during dry-run: {args:?}");
        });
        let find = |name: &str| match name {
            "claude" | "codex" | "agy" => Some(name.to_string()),
            _ => None,
        };
        let env = env_with_path(
            home.clone(),
            mcp,
            hook,
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &runner,
        );
        let opts = PluginOptions {
            operation: PluginOperation::Install,
            agents: PluginTarget::ALL.to_vec(),
            dry_run: true,
            ..Default::default()
        };

        let outcome = execute(&env, &opts);
        assert!(outcome.results.is_empty());
        assert_eq!(outcome.plan.path_status, PluginPathProbeStatus::Ok);
        assert!(outcome
            .plan
            .steps
            .iter()
            .any(|s| s.id == "link:waylode-mcp" && s.state == ConnectActionState::Todo));
        assert!(outcome
            .plan
            .steps
            .iter()
            .any(|s| s.id == "link:waylode-hook" && s.state == ConnectActionState::Todo));
        assert!(outcome
            .plan
            .steps
            .iter()
            .any(|s| s.id == "plugin:cursor" && s.state == ConnectActionState::Todo));
        assert!(outcome
            .plan
            .steps
            .iter()
            .any(|s| s.id == "plugin:antigravity" && s.state == ConnectActionState::Todo));
        assert!(outcome
            .plan
            .steps
            .iter()
            .any(|s| s.id.starts_with("plugin:claude:") && s.state == ConnectActionState::Todo));
        assert!(outcome
            .plan
            .steps
            .iter()
            .any(|s| s.id == "plugin:codex" && s.state == ConnectActionState::Todo));

        // Zero disk mutations.
        assert!(!link_path(&home, "waylode-mcp").exists());
        assert!(!cursor_plugin_dir(&home).exists());
        assert!(!home.join(".gemini/config/plugins/waylode").exists());
        assert!(!home.join(".claude/waylode-marketplace").exists());
    }

    #[test]
    fn install_blocks_when_path_is_missing_local_bin() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());
        let runner = MockRunner::new(|_, _, _| panic!("no CLI calls expected when blocked"));
        let find = |_: &str| None;
        let env = env_with_path(
            home.clone(),
            mcp,
            hook,
            Some(OsString::from("/usr/bin")),
            &find,
            &runner,
        );
        let opts = PluginOptions {
            operation: PluginOperation::Install,
            agents: vec![PluginTarget::Cursor, PluginTarget::Antigravity],
            dry_run: false,
            ..Default::default()
        };

        let outcome = execute(&env, &opts);
        assert!(!outcome.all_ok());
        assert!(outcome.plan.has_blocked());
        assert!(!cursor_plugin_dir(&home).exists());
        assert!(!home.join(".gemini/config/plugins/waylode").exists());
    }

    #[test]
    fn cursor_and_antigravity_extract_validate_and_protect_unmanaged_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());

        let runner = MockRunner::new(|prog, args, _envs| {
            if prog == "agy"
                && args.first().map(String::as_str) == Some("plugin")
                && args.get(1).map(String::as_str) == Some("validate")
            {
                return Ok(CliRun {
                    success: true,
                    output: r#"{"findings":[]}"#.into(),
                });
            }
            Ok(CliRun {
                success: true,
                output: String::new(),
            })
        });
        let find = |name: &str| (name == "agy").then(|| "agy".to_string());
        let env = env_with_path(
            home.clone(),
            mcp.clone(),
            hook.clone(),
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &runner,
        );

        // Install Cursor + Antigravity
        let opts = PluginOptions {
            operation: PluginOperation::Install,
            agents: vec![PluginTarget::Cursor, PluginTarget::Antigravity],
            ..Default::default()
        };
        let outcome = execute(&env, &opts);
        assert!(outcome.all_ok(), "{outcome:?}");

        let cursor_dir = cursor_plugin_dir(&home);
        assert!(cursor_dir.join(PRODUCER_MARKER).is_file());
        assert!(cursor_dir.join(".cursor-plugin/plugin.json").is_file());
        assert!(cursor_dir.join("hooks/cursor-hooks.json").is_file());
        assert!(cursor_dir.join("skills/insights/SKILL.md").is_file());

        let agy_dir = home.join(".gemini/config/plugins/waylode");
        assert!(agy_dir.join(PRODUCER_MARKER).is_file());
        assert!(agy_dir.join("plugin.json").is_file());
        assert!(agy_dir.join("mcp.json").is_file());
        assert!(agy_dir.join("hooks.json").is_file());
        assert!(agy_dir.join("skills/waylode-insights/SKILL.md").is_file());
        assert!(runner.calls().iter().any(
            |c| c.program == "agy" && c.args.starts_with(&["plugin".into(), "validate".into()])
        ));

        // Uninstall removes managed directories cleanly
        let uninstall_opts = PluginOptions {
            operation: PluginOperation::Uninstall,
            agents: vec![PluginTarget::Cursor, PluginTarget::Antigravity],
            ..Default::default()
        };
        let uninstall_out = execute(&env, &uninstall_opts);
        assert!(uninstall_out.all_ok(), "{uninstall_out:?}");
        assert!(!cursor_dir.exists());
        assert!(!agy_dir.exists());

        // Create UNMANAGED (no `.waylode-managed`) directories — both install and uninstall MUST refuse!
        std::fs::create_dir_all(&cursor_dir).unwrap();
        std::fs::write(cursor_dir.join("user-file.txt"), b"keep me").unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();
        std::fs::write(agy_dir.join("user-file.txt"), b"keep me too").unwrap();

        let blocked_install = execute(&env, &opts);
        assert!(!blocked_install.all_ok());
        assert!(cursor_dir.join("user-file.txt").is_file());
        assert!(agy_dir.join("user-file.txt").is_file());

        let blocked_uninstall = execute(&env, &uninstall_opts);
        assert!(!blocked_uninstall.all_ok());
        assert!(cursor_dir.join("user-file.txt").is_file());
        assert!(agy_dir.join("user-file.txt").is_file());
    }

    #[test]
    fn claude_multi_profile_relocated_marketplace_and_duplicate_mcp_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin");
        let profile_default = home.join(".claude");
        let profile_work = home.join(".claude-work");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&profile_default).unwrap();
        std::fs::create_dir_all(&profile_work).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());

        let runner = MockRunner::new(|_prog, args, envs| {
            let profile = envs
                .iter()
                .find(|(k, _)| *k == "CLAUDE_CONFIG_DIR")
                .map(|(_, v)| *v)
                .unwrap_or("");
            if args == ["plugin", "marketplace", "list", "--json"] {
                if profile.ends_with(".claude-work") {
                    // Simulate a relocated home path on an older VM
                    return Ok(CliRun {
                        success: true,
                        output: r#"[{"name":"waylode","path":"/old-vm/home/.claude-work/waylode-marketplace"}]"#.into(),
                    });
                }
                return Ok(CliRun {
                    success: true,
                    output: "[]".into(),
                });
            }
            if args == ["plugin", "list", "--json"] {
                return Ok(CliRun {
                    success: true,
                    output: "[]".into(),
                });
            }
            if args == ["mcp", "get", "waylode"] {
                return Ok(CliRun {
                    success: true,
                    output: "waylode:\n  Scope: User config\n  Command: /old/path/waylode-mcp\n"
                        .into(),
                });
            }
            Ok(CliRun {
                success: true,
                output: "ok".into(),
            })
        });
        let find = |name: &str| (name == "claude").then(|| "claude".to_string());
        let env = env_with_path(
            home.clone(),
            mcp,
            hook,
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &runner,
        );

        let opts = PluginOptions {
            operation: PluginOperation::Install,
            agents: vec![PluginTarget::Claude],
            all_claude_profiles: true,
            ..Default::default()
        };
        let outcome = execute(&env, &opts);
        assert!(outcome.all_ok(), "{outcome:?}");

        // Both profiles received offline marketplace bundles with `.waylode-managed`
        for profile in [&profile_default, &profile_work] {
            let mkt = claude_marketplace_dir(profile);
            assert!(mkt.join(PRODUCER_MARKER).is_file());
            assert!(mkt.join(".claude-plugin/marketplace.json").is_file());
            assert!(mkt
                .join("plugins/waylode/.claude-plugin/plugin.json")
                .is_file());
            assert!(mkt.join("plugins/waylode/hooks/hooks.json").is_file());
            assert!(mkt
                .join("plugins/waylode/hooks/waylode-worktree.sh")
                .is_file());
        }

        let calls = runner.calls();
        // Relocated `.claude-work` marketplace was removed before re-adding
        assert!(calls.iter().any(|c| {
            c.args == ["plugin", "marketplace", "remove", "waylode"]
                && c.envs
                    .iter()
                    .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.ends_with(".claude-work"))
        }));
        // Both profiles ran `claude plugin marketplace add <profile>/waylode-marketplace`
        for profile in [&profile_default, &profile_work] {
            let expected_mkt = claude_marketplace_dir(profile)
                .to_string_lossy()
                .into_owned();
            let p_str = profile.to_string_lossy().into_owned();
            assert!(calls.iter().any(|c| {
                c.args == ["plugin", "marketplace", "add", expected_mkt.as_str()]
                    && c.envs
                        .iter()
                        .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v == &p_str)
            }));
            assert!(calls.iter().any(|c| {
                c.args == ["plugin", "install", CLAUDE_PLUGIN_ID]
                    && c.envs
                        .iter()
                        .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v == &p_str)
            }));
            // Duplicate bare MCP entry cleaned up via `claude mcp remove waylode -s user`
            assert!(calls.iter().any(|c| {
                c.args == ["mcp", "remove", "waylode", "-s", "user"]
                    && c.envs
                        .iter()
                        .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v == &p_str)
            }));
        }
    }

    #[test]
    fn codex_registers_bare_waylode_mcp_and_uninstall_protects_foreign_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());

        let registered = RefCell::new(false);
        let runner = MockRunner::new(move |_prog, args, _envs| {
            if args == ["mcp", "get", "waylode", "--json"] {
                if *registered.borrow() {
                    return Ok(CliRun {
                        success: true,
                        output: r#"{"transport":{"command":"waylode-mcp"}}"#.into(),
                    });
                }
                return Ok(CliRun {
                    success: false,
                    output: "No MCP server named waylode".into(),
                });
            }
            if args == ["mcp", "get", "devmap", "--json"] {
                return Ok(CliRun {
                    success: false,
                    output: "No MCP server named devmap".into(),
                });
            }
            if args == ["mcp", "add", "waylode", "--", "waylode-mcp"] {
                *registered.borrow_mut() = true;
                return Ok(CliRun {
                    success: true,
                    output: "added".into(),
                });
            }
            if args == ["mcp", "remove", "waylode"] {
                *registered.borrow_mut() = false;
                return Ok(CliRun {
                    success: true,
                    output: "removed".into(),
                });
            }
            panic!("unexpected codex call: {args:?}");
        });
        let find = |name: &str| (name == "codex").then(|| "codex".to_string());
        let env = env_with_path(
            home.clone(),
            mcp.clone(),
            hook.clone(),
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &runner,
        );

        let install_opts = PluginOptions {
            operation: PluginOperation::Install,
            agents: vec![PluginTarget::Codex],
            ..Default::default()
        };
        let out = execute(&env, &install_opts);
        assert!(out.all_ok(), "{out:?}");
        assert!(runner
            .calls()
            .iter()
            .any(|c| c.args == ["mcp", "add", "waylode", "--", "waylode-mcp"]));

        let uninstall_opts = PluginOptions {
            operation: PluginOperation::Uninstall,
            agents: vec![PluginTarget::Codex],
            ..Default::default()
        };
        let uout = execute(&env, &uninstall_opts);
        assert!(uout.all_ok(), "{uout:?}");
        assert!(runner
            .calls()
            .iter()
            .any(|c| c.args == ["mcp", "remove", "waylode"]));

        // Foreign Codex entry must NEVER be removed on uninstall
        let foreign_runner = MockRunner::new(|_prog, args, _envs| {
            if args == ["mcp", "get", "waylode", "--json"] {
                return Ok(CliRun {
                    success: true,
                    output: r#"{"transport":{"command":"/usr/local/bin/custom-server"}}"#.into(),
                });
            }
            panic!("foreign entry must not be modified: {args:?}");
        });
        let foreign_env = env_with_path(
            home,
            mcp,
            hook,
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &foreign_runner,
        );
        let foreign_out = execute(&foreign_env, &uninstall_opts);
        assert!(!foreign_out.all_ok());
        assert!(foreign_out.plan.has_blocked());
    }

    #[test]
    fn plugin_options_deserialization_uses_strict_defaults_and_rejects_invalid_values() {
        let defaults: PluginOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults, PluginOptions::default());
        assert_eq!(defaults.operation, PluginOperation::Status);
        assert_eq!(defaults.agents, PluginTarget::ALL.to_vec());
        assert!(!defaults.dry_run);

        let install: PluginOptions = serde_json::from_str(
            r#"{"operation":"install","agents":["claude","cursor"],"all_claude_profiles":true}"#,
        )
        .unwrap();
        assert_eq!(install.operation, PluginOperation::Install);
        assert_eq!(
            install.agents,
            vec![PluginTarget::Claude, PluginTarget::Cursor]
        );
        assert!(install.all_claude_profiles);

        // Unknown agent name is rejected
        assert!(serde_json::from_str::<PluginOptions>(r#"{"agents":["unknown_agent"]}"#).is_err());
        // Unknown operation is rejected
        assert!(serde_json::from_str::<PluginOptions>(r#"{"operation":"nuke"}"#).is_err());
        // Unknown field is rejected
        assert!(serde_json::from_str::<PluginOptions>(r#"{"unexpected":true}"#).is_err());
    }

    #[test]
    fn read_only_plan_options_enforces_dry_run_and_never_mutates_disk() {
        let default_plan = read_only_plan_options(None);
        assert_eq!(default_plan.operation, PluginOperation::Status);
        assert!(default_plan.dry_run);

        let install_preview = read_only_plan_options(Some(PluginOptions {
            operation: PluginOperation::Install,
            agents: vec![PluginTarget::Cursor],
            dry_run: false,
            ..Default::default()
        }));
        assert_eq!(install_preview.operation, PluginOperation::Install);
        assert!(install_preview.dry_run);

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());
        let runner = MockRunner::new(|_prog, _args, _envs| {
            panic!("read-only plan must not invoke mutating CLIs")
        });
        let find = |_name: &str| None;
        let env = env_with_path(
            home.clone(),
            mcp,
            hook,
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &runner,
        );

        let outcome = execute(&env, &install_preview);
        assert!(outcome.results.is_empty());
        assert!(!home.join(".cursor/plugins/local/waylode").exists());
    }

    #[test]
    fn missing_path_and_unowned_plugin_dir_fail_closed_as_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let (mcp, hook) = make_fake_bins(tmp.path());
        let runner =
            MockRunner::new(|_prog, _args, _envs| panic!("blocked plan must not invoke host CLIs"));
        let find = |_name: &str| None;

        // Missing PATH blocks install and emits remediation commands
        let missing_path_env = env_with_path(
            home.clone(),
            mcp.clone(),
            hook.clone(),
            Some(OsString::from("/usr/bin")),
            &find,
            &runner,
        );
        let install_cursor = PluginOptions {
            operation: PluginOperation::Install,
            agents: vec![PluginTarget::Cursor],
            ..Default::default()
        };
        let blocked_path = execute(&missing_path_env, &install_cursor);
        assert!(blocked_path.plan.has_blocked());
        assert!(!blocked_path.all_ok());
        assert!(blocked_path
            .plan
            .steps
            .iter()
            .any(|s| s.state == ConnectActionState::Blocked && !s.commands.is_empty()));
        assert!(!home.join(".cursor/plugins/local/waylode").exists());

        // Unowned target directory (no .waylode-managed marker) blocks install and is never overwritten
        let unowned_dir = home.join(".cursor/plugins/local/waylode");
        std::fs::create_dir_all(&unowned_dir).unwrap();
        std::fs::write(unowned_dir.join("user-file.txt"), b"keep me").unwrap();

        let ok_path_env = env_with_path(
            home.clone(),
            mcp,
            hook,
            Some(local_bin.as_os_str().to_os_string()),
            &find,
            &runner,
        );
        let blocked_unowned = execute(&ok_path_env, &install_cursor);
        let cursor_step = blocked_unowned
            .plan
            .steps
            .iter()
            .find(|s| s.id == "plugin:cursor")
            .unwrap();
        assert_eq!(cursor_step.state, ConnectActionState::Blocked);
        assert_eq!(
            std::fs::read_to_string(unowned_dir.join("user-file.txt")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn path_remediation_emits_windows_powershell_lines_when_windows_is_true() {
        let local_bin = Path::new(r"C:\Users\me\.local\bin");
        let candidate = Path::new(r"C:\Users\me\.cargo\bin\waylode-mcp.exe");

        let win_missing = missing_path_remediation_for(local_bin, true);
        assert!(win_missing.iter().any(|l| l.contains("$env:PATH")));
        assert!(win_missing
            .iter()
            .any(|l| l.contains("SetEnvironmentVariable")));
        assert!(!win_missing.iter().any(|l| l.contains("export PATH=")));
        assert!(!win_missing.iter().any(|l| l.contains("~/.zshrc")));

        let win_shadowed = shadowed_path_remediation_for(local_bin, candidate, true);
        assert!(win_shadowed
            .iter()
            .any(|l| l.contains("Remove-Item -LiteralPath")));
        assert!(win_shadowed.iter().any(|l| l.contains("$env:PATH")));
        assert!(!win_shadowed.iter().any(|l| l.starts_with("rm ")));

        let posix_missing = missing_path_remediation_for(Path::new("/home/me/.local/bin"), false);
        assert!(posix_missing.iter().any(|l| l.contains("export PATH=")));
    }

    #[test]
    fn the_cursor_command_check_is_written_only_when_on_and_the_up_to_date_check_agrees() {
        let tmp = tempfile::tempdir().unwrap();
        let hook = tmp.path().join("bin with spaces").join("waylode-hook");
        for hook_bin in [None, Some(hook.as_path())] {
            // Off, the file is what it was before the setting existed.
            assert_eq!(
                cursor_hooks_json(hook_bin, false).unwrap(),
                rewrite_cursor_hooks_for(CANONICAL_CURSOR_HOOKS_JSON, hook_bin, cfg!(windows))
                    .unwrap()
            );
            let plugin_dir = tmp
                .path()
                .join(if hook_bin.is_some() { "full" } else { "bare" });
            for on in [false, true, false] {
                assert!(!cursor_bundle_matches(&plugin_dir, hook_bin, on));
                write_cursor_bundle(&plugin_dir, hook_bin, on).unwrap();
                assert!(cursor_bundle_matches(&plugin_dir, hook_bin, on));
                assert!(!cursor_bundle_matches(&plugin_dir, hook_bin, !on));

                let raw =
                    std::fs::read_to_string(plugin_dir.join("hooks/cursor-hooks.json")).unwrap();
                let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
                let entries = file["hooks"]["preToolUse"].as_array().unwrap();
                assert_eq!(entries.len(), if on { 2 } else { 1 }, "{raw}");
                assert!(entries[0]["command"]
                    .as_str()
                    .unwrap()
                    .ends_with(" collision-guard"));
                if on {
                    assert_eq!(entries[1]["matcher"], "^(Shell|Bash)$");
                    assert_eq!(entries[1]["timeout"], 10);
                    let command = entries[1]["command"].as_str().unwrap();
                    assert!(command.ends_with("command-gate cursor-plugin"), "{command}");
                    assert_eq!(command.starts_with("waylode-hook "), hook_bin.is_none());
                }
            }
        }
        // Both platforms' quoting keeps the argument.
        let entry =
            r#"{"hooks":{"preToolUse":[{"command":"waylode-hook command-gate cursor-plugin"}]}}"#;
        for windows in [false, true] {
            let raw = rewrite_cursor_hooks_for(entry, Some(&hook), windows).unwrap();
            let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let command = file["hooks"]["preToolUse"][0]["command"].as_str().unwrap();
            assert!(
                command.ends_with(" command-gate cursor-plugin"),
                "{command}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn cursor_hooks_rewrites_waylode_hook_path_and_runs_without_path() {
        use crate::procguard::LockedSpawn as _;
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let hook_dir = tmp.path().join("bin with spaces");
        std::fs::create_dir_all(&hook_dir).unwrap();
        let stub_hook = hook_dir.join("waylode-hook");
        let ran_marker = tmp.path().join("hook-ran.txt");
        std::fs::write(
            &stub_hook,
            format!(
                "#!/bin/sh\necho \"$*\" > '{}'\nexit 0\n",
                ran_marker.to_string_lossy().replace('\'', r"'\''")
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub_hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let plugin_dir = tmp.path().join("cursor-waylode");
        write_cursor_bundle(&plugin_dir, Some(&stub_hook), false).unwrap();
        assert!(cursor_bundle_matches(&plugin_dir, Some(&stub_hook), false));
        // Bare canonical hooks no longer match when a resolved hook_bin is provided.
        assert!(!cursor_bundle_matches(&plugin_dir, None, false));

        let raw = std::fs::read_to_string(plugin_dir.join("hooks/cursor-hooks.json")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let cmd = parsed["hooks"]["preToolUse"][0]["command"]
            .as_str()
            .expect("preToolUse command");
        assert!(
            cmd.contains(&stub_hook.to_string_lossy().to_string()),
            "expected resolved waylode-hook path in cursor-hooks.json: {cmd}"
        );
        assert!(cmd.ends_with(" collision-guard"), "{cmd}");

        // Execute the rewritten command with an empty PATH (no waylode-hook on PATH).
        let out = Command::new("/bin/sh")
            .env("PATH", "")
            .args(["-c", cmd])
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "rewritten cursor preToolUse hook must run without PATH: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&ran_marker).unwrap().trim(),
            "collision-guard"
        );
    }
}
