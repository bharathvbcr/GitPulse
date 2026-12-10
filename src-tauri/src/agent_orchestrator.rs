//! Unified declarative agent integration orchestrator.
//!
//! Replaces ad-hoc per-panel setup logic with a single [`AgentAdapter`]
//! reconciliation engine across all 6 launchers (Claude Code, Antigravity,
//! Cursor, Codex, OpenCode, and Grok), modeling four explicit layers:
//!
//! 1. Helper binaries (`~/.local/bin`) and login-shell `PATH` probe (never editing rc files).
//! 2. Managed plugin installation and sync (Claude `waylode@waylode`,
//!    Antigravity `~/.gemini/config/plugins/waylode`, Cursor local plugin).
//! 3. Global MCP registration with atomic duplicate plugin/MCP conflict cleanup.
//! 4. Optional repo-level `devmap integrate` assets strictly separated from global changes.

pub mod adapters;
pub mod shell_path;
pub mod types;

#[cfg(test)]
mod tests;

pub use adapters::{adapter_for, all_adapters, AgentAdapter};
pub use types::*;

use crate::agent_connect::{
    devmap_integrate_args, devmap_integrate_server_spec, is_ephemeral_mount, shell_quote,
    shell_words, AgentCommand, BoundedCliRunner, CliRun, ConnectEnv, SERVER_NAME,
};
use crate::devmap::{IntegrationHost, IntegrationPlan};
use crate::engine::process;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const STDIN_CLI_DEADLINE: Duration = Duration::from_secs(30);

/// Injectable environment for deterministic scanning, reconciliation, and testing.
pub struct OrchestratorEnv<'a> {
    pub connect: ConnectEnv<'a>,
    pub repo_path: Option<String>,
    pub prefs: AgentPreferences,
    pub shell_path_probe: &'a dyn Fn(&Path, &Path) -> ShellPathProbe,
    pub repo_preview: &'a dyn Fn(&str, IntegrationHost) -> IntegrationPlan,
    pub repo_apply: &'a dyn Fn(&str, IntegrationHost) -> IntegrationPlan,
    pub stdin_runner: &'a dyn Fn(&str, &[String], &str) -> Result<CliRun, String>,
    pub save_antigravity_plugin_enabled: &'a dyn Fn(bool) -> Result<(), String>,
}

fn build_agent_commands(mcp_path: &str) -> Vec<AgentCommand> {
    if mcp_path.is_empty() {
        return Vec::new();
    }
    let opencode_args = devmap_integrate_args("opencode", true);
    let opencode_spec = devmap_integrate_server_spec(mcp_path);
    vec![
        AgentCommand {
            agent: "claude".into(),
            label: "Claude Code".into(),
            add: format!(
                "claude mcp add --scope user {SERVER_NAME} -- {}",
                shell_quote(mcp_path)
            ),
            verify: "claude mcp list".into(),
        },
        AgentCommand {
            agent: "codex".into(),
            label: "Codex".into(),
            add: format!("codex mcp add {SERVER_NAME} -- {}", shell_quote(mcp_path)),
            verify: "codex mcp list".into(),
        },
        AgentCommand {
            agent: "antigravity".into(),
            label: "Antigravity".into(),
            add: format!("agy mcp add {SERVER_NAME} -- {}", shell_quote(mcp_path)),
            verify: "agy mcp list".into(),
        },
        AgentCommand {
            agent: "cursor".into(),
            label: "Cursor".into(),
            add: "Write ~/.cursor/mcp.json (server: waylode)".into(),
            verify: "Inspect ~/.cursor/mcp.json".into(),
        },
        AgentCommand {
            agent: "opencode".into(),
            label: "OpenCode".into(),
            add: format!(
                "printf '%s\\n' {} | {}",
                shell_quote(&opencode_spec),
                shell_words("devmap", &opencode_args)
            ),
            verify: "Inspect ~/.config/opencode/opencode.json".into(),
        },
    ]
}

/// Performs a read-only scan across all 6 coding agent adapters.
pub fn scan_with_env(env: &OrchestratorEnv) -> AgentHubScan {
    let shell_path = (env.shell_path_probe)(&env.connect.home, &env.connect.cargo_bin);

    let (available, reason, mcp_path, hook_path) = match &env.connect.mcp {
        Ok(mcp) if is_ephemeral_mount(mcp) => (
            false,
            "Waylode is running from an ephemeral mount; move it to Applications first.".into(),
            String::new(),
            String::new(),
        ),
        Ok(mcp) => (
            true,
            String::new(),
            mcp.to_string_lossy().into_owned(),
            env.connect
                .hook
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        Err(err) => (false, err.clone(), String::new(), String::new()),
    };

    let mut agents = Vec::with_capacity(AgentId::ALL.len());
    let mut total_global_changes = 0usize;
    let mut total_repo_changes = 0usize;
    let mut has_conflicts = false;

    for adapter in all_adapters() {
        let detected = adapter.detect(env);
        let desired = adapter.desired_state(env, &detected, &env.prefs);
        let diff = adapter.diff(env, &detected, &desired);

        let actionable_global = diff.global_changes.iter().filter(|c| !c.blocked).count();
        let actionable_repo = diff.repo_changes.iter().filter(|c| !c.blocked).count();
        total_global_changes += actionable_global;
        total_repo_changes += actionable_repo;
        if matches!(diff.status, AgentRowStatus::Conflicted) {
            has_conflicts = true;
        }

        let can_sync = available && (actionable_global > 0 || actionable_repo > 0);
        agents.push(AgentHubRow {
            id: diff.id,
            label: diff.id.label().into(),
            cli_program: diff.id.cli_program().into(),
            detected: detected.cli_program_path.is_some() || detected.config_detected,
            status: diff.status,
            plugin: diff.plugin,
            mcp: diff.mcp,
            hooks: diff.hooks,
            repo: diff.repo,
            global_changes: diff.global_changes,
            repo_changes: diff.repo_changes,
            protected_files: diff.protected_files,
            notes: diff.notes,
            can_sync,
        });
    }

    AgentHubScan {
        schema_version: ORCHESTRATOR_SCHEMA_VERSION,
        available,
        reason,
        mcp_path: mcp_path.clone(),
        hook_path,
        repo_path: env.repo_path.clone(),
        shell_path,
        agents,
        agent_commands: build_agent_commands(&mcp_path),
        total_global_changes,
        total_repo_changes,
        has_conflicts,
    }
}

/// Reconciles only the user-approved agent IDs and layers, then re-scans and verifies.
pub fn reconcile_with_env(
    env: &mut OrchestratorEnv,
    request: &AgentHubReconcileRequest,
) -> AgentHubReconcileOutcome {
    let mut results = Vec::new();

    for selection in &request.selections {
        if selection.agent == AgentId::Antigravity {
            if let Some(enabled) = selection.plugin_enabled {
                env.prefs.antigravity_plugin_enabled = enabled;
                if let Err(err) = (env.save_antigravity_plugin_enabled)(enabled) {
                    results.push(ReconcileOperationResult {
                        agent: AgentId::Antigravity,
                        layer: ReconciliationLayer::Plugin,
                        id: "prefs:antigravity:plugin_enabled".into(),
                        ok: false,
                        message: err,
                    });
                }
            }
        }

        let adapter = adapter_for(selection.agent);
        let detected = adapter.detect(env);
        let desired = adapter.desired_state(env, &detected, &env.prefs);
        let diff = adapter.diff(env, &detected, &desired);
        let op_results = adapter.reconcile(env, &diff, &selection.layers);
        let _verification = adapter.verify(env, &env.prefs);
        results.extend(op_results);
    }

    let scan = scan_with_env(env);
    AgentHubReconcileOutcome {
        schema_version: ORCHESTRATOR_SCHEMA_VERSION,
        results,
        scan,
    }
}

fn run_with_stdin(program: &str, args: &[String], stdin_body: &str) -> Result<CliRun, String> {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start {program}: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_body.as_bytes());
    }

    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < STDIN_CLI_DEADLINE => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out"));
            }
            Err(e) => return Err(format!("could not wait on {program}: {e}")),
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("could not read {program} output: {e}"))?;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok(CliRun {
        success: output.status.success(),
        output: combined,
    })
}

fn with_real_env<T>(repo_path: Option<String>, f: impl FnOnce(&mut OrchestratorEnv) -> T) -> T {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let antigravity_home = std::env::var_os("ANTIGRAVITY_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let cargo_bin = std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"))
        .join("bin");
    let info = crate::insights::mcp_info();
    let mcp = if info.binary_found {
        Ok(PathBuf::from(info.binary_path))
    } else {
        Err(info.binary_error)
    };
    let hook = if info.hook_found {
        Ok(PathBuf::from(info.hook_path))
    } else {
        Err(info.hook_error)
    };
    let runner = BoundedCliRunner;
    let find_tool = process::find_external_tool;
    let hub_settings = crate::tool_config::agent_hub_settings();
    let prefs = AgentPreferences {
        antigravity_plugin_enabled: hub_settings.effective_antigravity_plugin_enabled(),
    };

    let mut env = OrchestratorEnv {
        connect: ConnectEnv {
            home,
            antigravity_home,
            cargo_bin,
            mcp,
            hook,
            find_tool: &find_tool,
            runner: &runner,
        },
        repo_path,
        prefs,
        shell_path_probe: &shell_path::probe_login_shell_path,
        repo_preview: &crate::devmap::integrate::preview,
        repo_apply: &crate::devmap::integrate::apply,
        stdin_runner: &run_with_stdin,
        save_antigravity_plugin_enabled: &crate::tool_config::set_antigravity_plugin_enabled,
    };
    f(&mut env)
}

/// Entry point for `cmd_agent_hub_scan`.
pub fn scan_for_this_app(repo_path: Option<String>) -> AgentHubScan {
    with_real_env(repo_path, |env| scan_with_env(env))
}

/// Entry point for `cmd_agent_hub_reconcile`.
pub fn reconcile_for_this_app(request: AgentHubReconcileRequest) -> AgentHubReconcileOutcome {
    with_real_env(request.repo_path.clone(), |env| {
        reconcile_with_env(env, &request)
    })
}
