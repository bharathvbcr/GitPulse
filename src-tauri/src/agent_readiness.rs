//! Unified Agent Readiness service: host CLI detection, machine-wide MCP
//! planning/application, bounded verification probes (`PATH` + `waylode-mcp`
//! stdio `initialize` handshake), optional repository integration survey, and
//! cached snapshot state.
//!
//! All external probes are strictly read-only, bounded to [`PROBE_DEADLINE`]
//! (3 seconds) and [`PROBE_OUTPUT_CAP`] (32 KiB), and run through
//! [`crate::engine::process::run_bounded_capped`] so child processes are
//! terminated cleanly on timeout. Shell profile files are never modified.

use crate::agent_connect::{self, ActionResult, ConnectActionState, ConnectEnv, ConnectPlan};
use crate::devmap::integrate::{self, IntegrationPlan};
use crate::devmap::{host_cli_program, probe_host_clis_with, IntegrationHost};
use crate::engine::process;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Tauri event emitted whenever the cached readiness snapshot changes.
pub const AGENT_READINESS_CHANGED_EVENT: &str = "waylode:agent-readiness-changed";

/// Hard upper bound for every verification probe (shell PATH & MCP handshake).
pub const PROBE_DEADLINE: Duration = Duration::from_secs(3);

/// Maximum stdout/stderr bytes captured by any verification probe.
pub const PROBE_OUTPUT_CAP: usize = 32 * 1024;

/// Read-only JSON-RPC `initialize` request sent to `waylode-mcp` over stdio.
const MCP_INITIALIZE_REQUEST: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"waylode-readiness","version":"1.0"}}}"#,
    "\n"
);

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
    Warning,
    Error,
    NotConfigured,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    Pass,
    Warn,
    Error,
    Skipped,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ProbeCheck {
    pub status: ProbeStatus,
    pub summary: String,
    pub detail: String,
    pub remediation_commands: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PathProbeResult {
    pub status: ProbeStatus,
    pub summary: String,
    pub detail: String,
    pub remediation_commands: Vec<String>,
    pub local_bin_on_path: Option<bool>,
    pub shadowing_binaries: Vec<String>,
    pub shell_name: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ReadinessProbes {
    pub path_probe: PathProbeResult,
    pub mcp_probe: ProbeCheck,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HostReadiness {
    pub key: String,
    pub label: String,
    pub program: String,
    pub installed: bool,
    pub resolved_path: Option<String>,
    pub mcp_supported: bool,
    pub mcp_registered: Option<bool>,
    pub launcher_kind: Option<String>,
    pub install_hint: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct RepoIntegrationSummary {
    pub repo_path: String,
    pub available: bool,
    pub reason: Option<String>,
    pub plans: Vec<IntegrationPlan>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct AgentReadinessSnapshot {
    pub checked_at_ms: u64,
    pub overall: ReadinessStatus,
    pub machine_ready: bool,
    pub hosts: Vec<HostReadiness>,
    pub connect_plan: ConnectPlan,
    pub probes: ReadinessProbes,
    pub repo_integration: Option<RepoIntegrationSummary>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct AgentReadinessApplyOutcome {
    pub results: Vec<ActionResult>,
    pub snapshot: AgentReadinessSnapshot,
}

/// Managed backend cache for the latest [`AgentReadinessSnapshot`].
#[derive(Default)]
pub struct AgentReadinessState {
    latest: RwLock<Option<AgentReadinessSnapshot>>,
}

impl AgentReadinessState {
    pub fn cached(&self) -> Option<AgentReadinessSnapshot> {
        self.latest.read().ok().and_then(|guard| guard.clone())
    }

    pub fn update(&self, snapshot: AgentReadinessSnapshot) -> AgentReadinessSnapshot {
        if let Ok(mut guard) = self.latest.write() {
            *guard = Some(snapshot.clone());
        }
        snapshot
    }
}

/// Result of one bounded probe execution.
#[derive(Debug, Clone)]
pub struct ProbeRun {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Abstraction over bounded subprocess execution so probes can be tested
/// deterministically without spawning user shells.
pub trait ProbeRunner {
    fn run_probe(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&[u8]>,
        deadline: Duration,
        cap: usize,
    ) -> Result<ProbeRun, String>;
}

/// Production bounded probe runner backed by [`process::run_bounded_capped`].
pub struct BoundedProbeRunner;

impl ProbeRunner for BoundedProbeRunner {
    fn run_probe(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&[u8]>,
        deadline: Duration,
        cap: usize,
    ) -> Result<ProbeRun, String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd.current_dir(std::env::temp_dir());
        match process::run_bounded_capped(cmd, program, deadline, stdin, cap) {
            Ok(bounded) => Ok(ProbeRun {
                success: bounded.success,
                stdout: String::from_utf8_lossy(&bounded.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&bounded.stderr).into_owned(),
                timed_out: false,
            }),
            Err(e) if process::is_timed_out(e.message()) => Ok(ProbeRun {
                success: false,
                stdout: String::new(),
                stderr: e.message().to_string(),
                timed_out: true,
            }),
            Err(e) => Err(e.message().to_string()),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

fn detect_shadowing_binaries(
    cargo_bin: &Path,
    mcp: Option<&Path>,
    hook: Option<&Path>,
) -> Vec<String> {
    let mut found = Vec::new();
    for (name, source) in [
        ("waylode-mcp", mcp),
        ("waylode-hook", hook),
        ("gitpulse-mcp", mcp),
        ("gitpulse-hook", hook),
    ] {
        let candidate_name = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        let candidate = cargo_bin.join(candidate_name);
        if std::fs::symlink_metadata(&candidate).is_ok()
            && !source.is_some_and(|src| same_file(&candidate, src))
        {
            found.push(candidate.to_string_lossy().into_owned());
        }
    }
    found
}

fn normalize_path_entry(entry: &str, home: &Path) -> PathBuf {
    let trimmed = entry.trim();
    if trimmed == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.join(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("$HOME/") {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

fn path_entry_matches(entry: &str, target: &Path, home: &Path) -> bool {
    if entry.trim().is_empty() {
        return false;
    }
    let normalized = normalize_path_entry(entry, home);
    normalized == target
        || matches!(
            (std::fs::canonicalize(&normalized), std::fs::canonicalize(target)),
            (Ok(a), Ok(b)) if a == b
        )
}

fn shell_path_remediation_line(shell_name: Option<&str>) -> String {
    match shell_name {
        Some("fish") => "fish_add_path ~/.local/bin".to_string(),
        _ => r#"export PATH="$HOME/.local/bin:$PATH""#.to_string(),
    }
}

/// Checks whether `~/.local/bin` is reachable on the user's login-shell `PATH`
/// and detects shadowing copies in `~/.cargo/bin`.
pub fn probe_shell_path_with(
    home: &Path,
    cargo_bin: &Path,
    shell_program: Option<&str>,
    mcp_source: Option<&Path>,
    hook_source: Option<&Path>,
    runner: &dyn ProbeRunner,
) -> PathProbeResult {
    let local_bin = home.join(".local").join("bin");
    let shadowing_binaries = detect_shadowing_binaries(cargo_bin, mcp_source, hook_source);
    let shell_path = shell_program
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("/bin/sh");
    let shell_name = Path::new(shell_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string);

    let mut remediation_commands = Vec::new();

    let path_output = if cfg!(unix) {
        let args = if shell_name.as_deref() == Some("fish") {
            vec!["-lc".to_string(), "string join : $PATH".to_string()]
        } else {
            vec!["-lc".to_string(), r#"printf %s "$PATH""#.to_string()]
        };
        runner.run_probe(shell_path, &args, None, PROBE_DEADLINE, PROBE_OUTPUT_CAP)
    } else {
        Ok(ProbeRun {
            success: true,
            stdout: std::env::var("PATH").unwrap_or_default(),
            stderr: String::new(),
            timed_out: false,
        })
    };

    let mut cargo_uninstall_cmds = Vec::new();
    if !shadowing_binaries.is_empty() {
        let has_waylode = shadowing_binaries.iter().any(|p| p.contains("waylode-"));
        let has_gitpulse = shadowing_binaries.iter().any(|p| p.contains("gitpulse-"));
        if has_waylode {
            cargo_uninstall_cmds.push("cargo uninstall waylode".to_string());
        }
        if has_gitpulse {
            cargo_uninstall_cmds.push("cargo uninstall gitpulse".to_string());
        }
    }

    match path_output {
        Ok(run) if run.timed_out => {
            remediation_commands.push(shell_path_remediation_line(shell_name.as_deref()));
            remediation_commands.extend(cargo_uninstall_cmds);
            PathProbeResult {
                status: ProbeStatus::Warn,
                summary: "Login-shell PATH check timed out".to_string(),
                detail: format!(
                    "Checking `{shell_path}` did not finish within {}s, so ~/.local/bin could not be verified automatically.",
                    PROBE_DEADLINE.as_secs()
                ),
                remediation_commands,
                local_bin_on_path: None,
                shadowing_binaries,
                shell_name,
            }
        }
        Ok(run) if !run.success => {
            remediation_commands.push(shell_path_remediation_line(shell_name.as_deref()));
            remediation_commands.extend(cargo_uninstall_cmds);
            PathProbeResult {
                status: ProbeStatus::Warn,
                summary: "Could not read login-shell PATH".to_string(),
                detail: format!(
                    "`{shell_path}` exited unsuccessfully while reading PATH. Ensure ~/.local/bin is in your shell profile."
                ),
                remediation_commands,
                local_bin_on_path: None,
                shadowing_binaries,
                shell_name,
            }
        }
        Ok(run) => {
            let sep = if cfg!(windows) { ';' } else { ':' };
            let entries: Vec<&str> = run.stdout.trim().split(sep).collect();
            let local_idx = entries
                .iter()
                .position(|entry| path_entry_matches(entry, &local_bin, home));
            let cargo_idx = entries
                .iter()
                .position(|entry| path_entry_matches(entry, cargo_bin, home));
            let local_on_path = local_idx.is_some();
            let cargo_precedes_local = match (cargo_idx, local_idx) {
                (Some(c), Some(l)) => c < l,
                (Some(_), None) => true,
                _ => false,
            };

            if !local_on_path {
                remediation_commands.push(shell_path_remediation_line(shell_name.as_deref()));
                remediation_commands.extend(cargo_uninstall_cmds);
                let mut detail = format!(
                    "`{}` was not found on your login shell's PATH. Add the line below to your shell profile so agent hooks and plugins can invoke `waylode-hook` by name.",
                    local_bin.display()
                );
                if !shadowing_binaries.is_empty() {
                    detail.push_str(&format!(
                        " Also found older copies in ~/.cargo/bin: {}.",
                        shadowing_binaries.join(", ")
                    ));
                }
                PathProbeResult {
                    status: ProbeStatus::Warn,
                    summary: "~/.local/bin is not on your login-shell PATH".to_string(),
                    detail,
                    remediation_commands,
                    local_bin_on_path: Some(false),
                    shadowing_binaries,
                    shell_name,
                }
            } else if !shadowing_binaries.is_empty() && cargo_precedes_local {
                remediation_commands.extend(cargo_uninstall_cmds);
                PathProbeResult {
                    status: ProbeStatus::Warn,
                    summary: "~/.cargo/bin shadows ~/.local/bin on PATH".to_string(),
                    detail: format!(
                        "Older copies ({}) appear earlier on PATH than `{}` and will take precedence until removed.",
                        shadowing_binaries.join(", "),
                        local_bin.display()
                    ),
                    remediation_commands,
                    local_bin_on_path: Some(true),
                    shadowing_binaries,
                    shell_name,
                }
            } else if !shadowing_binaries.is_empty() {
                remediation_commands.extend(cargo_uninstall_cmds);
                PathProbeResult {
                    status: ProbeStatus::Warn,
                    summary: "Older binaries found in ~/.cargo/bin".to_string(),
                    detail: format!(
                        "`{}` is on PATH, but older copies exist in ~/.cargo/bin ({}). Remove them if you prefer the bundled app binaries.",
                        local_bin.display(),
                        shadowing_binaries.join(", ")
                    ),
                    remediation_commands,
                    local_bin_on_path: Some(true),
                    shadowing_binaries,
                    shell_name,
                }
            } else {
                PathProbeResult {
                    status: ProbeStatus::Pass,
                    summary: "~/.local/bin is on your login-shell PATH".to_string(),
                    detail: format!(
                        "Verified `{}` is reachable from `{shell_path}` with no shadowing copies in ~/.cargo/bin.",
                        local_bin.display()
                    ),
                    remediation_commands: Vec::new(),
                    local_bin_on_path: Some(true),
                    shadowing_binaries: Vec::new(),
                    shell_name,
                }
            }
        }
        Err(err) => {
            remediation_commands.push(shell_path_remediation_line(shell_name.as_deref()));
            remediation_commands.extend(cargo_uninstall_cmds);
            PathProbeResult {
                status: ProbeStatus::Warn,
                summary: "Could not probe login-shell PATH".to_string(),
                detail: format!("Shell probe failed ({err}). Ensure ~/.local/bin is on your PATH."),
                remediation_commands,
                local_bin_on_path: None,
                shadowing_binaries,
                shell_name,
            }
        }
    }
}

/// Runs a bounded, read-only JSON-RPC `initialize` handshake against
/// `waylode-mcp` over stdio.
pub fn probe_waylode_mcp_with(mcp_binary: Option<&Path>, runner: &dyn ProbeRunner) -> ProbeCheck {
    let Some(binary) = mcp_binary.filter(|p| !p.as_os_str().is_empty()) else {
        return ProbeCheck {
            status: ProbeStatus::Warn,
            summary: "waylode-mcp binary not found".to_string(),
            detail: "Waylode could not locate its bundled waylode-mcp binary to run the startup handshake.".to_string(),
            remediation_commands: Vec::new(),
        };
    };

    let binary_str = binary.to_string_lossy().into_owned();
    let verify_cmd = format!(
        r#"printf '%s\n' '{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"check","version":"1.0"}}}}}}' | '{}'"#,
        binary_str.replace('\'', "'\\''")
    );

    match runner.run_probe(
        &binary_str,
        &[],
        Some(MCP_INITIALIZE_REQUEST.as_bytes()),
        PROBE_DEADLINE,
        PROBE_OUTPUT_CAP,
    ) {
        Ok(run) if run.timed_out => ProbeCheck {
            status: ProbeStatus::Error,
            summary: "waylode-mcp health check timed out".to_string(),
            detail: format!(
                "`{binary_str}` did not answer the stdio initialize handshake within {}s and was terminated.",
                PROBE_DEADLINE.as_secs()
            ),
            remediation_commands: vec![verify_cmd],
        },
        Ok(run) => {
            if let Some(parsed) = parse_initialize_response(&run.stdout) {
                ProbeCheck {
                    status: ProbeStatus::Pass,
                    summary: "waylode-mcp stdio handshake passed".to_string(),
                    detail: parsed,
                    remediation_commands: Vec::new(),
                }
            } else {
                let stderr_snippet = run.stderr.trim();
                let detail = if !stderr_snippet.is_empty() {
                    format!(
                        "`{binary_str}` did not return a valid MCP initialize result: {}",
                        truncate_detail(stderr_snippet, 240)
                    )
                } else {
                    format!(
                        "`{binary_str}` exited {} without a valid JSON-RPC initialize response.",
                        if run.success { "0" } else { "non-zero" }
                    )
                };
                ProbeCheck {
                    status: ProbeStatus::Error,
                    summary: "waylode-mcp handshake failed".to_string(),
                    detail,
                    remediation_commands: vec![verify_cmd],
                }
            }
        }
        Err(err) => ProbeCheck {
            status: ProbeStatus::Error,
            summary: "Could not start waylode-mcp".to_string(),
            detail: format!("Failed to execute `{binary_str}`: {}", truncate_detail(&err, 240)),
            remediation_commands: vec![verify_cmd],
        },
    }
}

fn parse_initialize_response(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if value.get("id") != Some(&Value::from(1)) {
            continue;
        }
        let Some(result) = value.get("result").and_then(Value::as_object) else {
            continue;
        };
        let protocol = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let server_name = result
            .get("serverInfo")
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("waylode-mcp");
        let server_version = result
            .get("serverInfo")
            .and_then(|s| s.get("version"))
            .and_then(Value::as_str);
        return Some(match server_version {
            Some(ver) => format!("{server_name} {ver} (protocol {protocol})"),
            None => format!("{server_name} (protocol {protocol})"),
        });
    }
    None
}

fn truncate_detail(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn mcp_registered_for_host(plan: &ConnectPlan, host_key: &str) -> Option<bool> {
    let mut saw_register = false;
    let mut all_done = true;
    for action in &plan.actions {
        if action.agent.as_deref() == Some(host_key) {
            saw_register = true;
            if action.state != ConnectActionState::Done {
                all_done = false;
            }
        }
    }
    if saw_register {
        Some(all_done)
    } else {
        Some(false)
    }
}

fn build_hosts_readiness(
    find_tool: &dyn Fn(&str) -> Option<String>,
    plan: &ConnectPlan,
) -> Vec<HostReadiness> {
    let cli_statuses = probe_host_clis_with(find_tool);
    let mut hosts = Vec::with_capacity(6);

    for host in [
        IntegrationHost::Claude,
        IntegrationHost::Codex,
        IntegrationHost::Antigravity,
        IntegrationHost::Cursor,
    ] {
        let resolved = host_cli_program(&cli_statuses, host).map(str::to_string);
        let key = match host {
            IntegrationHost::Antigravity => "agy".to_string(),
            _ => host.as_str().to_string(),
        };
        let launcher_kind = match host {
            IntegrationHost::Claude => Some("claude".to_string()),
            IntegrationHost::Codex => Some("codex".to_string()),
            IntegrationHost::Antigravity => Some("agy".to_string()),
            IntegrationHost::Cursor => None,
        };
        let install_hint = match host {
            IntegrationHost::Claude => "npm install -g @anthropic-ai/claude-code".to_string(),
            IntegrationHost::Codex => "npm install -g @openai/codex".to_string(),
            IntegrationHost::Antigravity => {
                "Install Antigravity and ensure `agy` is on your PATH.".to_string()
            }
            IntegrationHost::Cursor => {
                "Install Cursor and enable the `cursor` shell command.".to_string()
            }
        };
        hosts.push(HostReadiness {
            key,
            label: host.label().to_string(),
            program: host.cli_program().to_string(),
            installed: resolved.is_some(),
            resolved_path: resolved,
            mcp_supported: true,
            mcp_registered: mcp_registered_for_host(plan, host.as_str()),
            launcher_kind,
            install_hint,
        });
    }

    for (key, label, program, hint) in [
        (
            "manvi",
            "Manvi",
            "manvi",
            "Install Manvi from Settings > Agents > External CLIs.",
        ),
        (
            "grok",
            "Grok",
            "grok",
            "Install the `grok` CLI and ensure it is on your PATH.",
        ),
    ] {
        let resolved = find_tool(program);
        hosts.push(HostReadiness {
            key: key.to_string(),
            label: label.to_string(),
            program: program.to_string(),
            installed: resolved.is_some(),
            resolved_path: resolved,
            mcp_supported: false,
            mcp_registered: None,
            launcher_kind: Some(key.to_string()),
            install_hint: hint.to_string(),
        });
    }

    hosts
}

fn compute_overall_and_ready(
    plan: &ConnectPlan,
    probes: &ReadinessProbes,
) -> (ReadinessStatus, bool) {
    if !plan.available {
        return (ReadinessStatus::NotConfigured, false);
    }
    if probes.mcp_probe.status == ProbeStatus::Error
        || probes.path_probe.status == ProbeStatus::Error
    {
        return (ReadinessStatus::Error, false);
    }
    if plan.has_work() {
        return (ReadinessStatus::NotConfigured, false);
    }
    let has_blocked = plan
        .actions
        .iter()
        .any(|a| a.state == ConnectActionState::Blocked);
    if has_blocked
        || probes.path_probe.status != ProbeStatus::Pass
        || probes.mcp_probe.status != ProbeStatus::Pass
    {
        return (ReadinessStatus::Warning, false);
    }
    (ReadinessStatus::Ready, true)
}

fn build_repo_integration_summary(repo_path: &str) -> RepoIntegrationSummary {
    let plans = integrate::survey(repo_path);
    let available = plans.iter().any(|p| p.available);
    let reason = if available {
        None
    } else {
        plans.iter().find_map(|p| p.reason.clone()).or_else(|| {
            Some("Optional repository integration requires DevMap (`devmap` CLI).".to_string())
        })
    };
    RepoIntegrationSummary {
        repo_path: repo_path.to_string(),
        available,
        reason,
        plans,
    }
}

/// Builds a complete readiness snapshot from injectable dependencies.
pub fn build_snapshot_with(
    env: &ConnectEnv,
    shell_program: Option<&str>,
    probe_runner: &dyn ProbeRunner,
    repo_integration: Option<RepoIntegrationSummary>,
) -> AgentReadinessSnapshot {
    let connect_plan = agent_connect::build_plan(env);
    let hosts = build_hosts_readiness(env.find_tool, &connect_plan);
    let mcp_path = if !connect_plan.mcp_path.is_empty() {
        Some(PathBuf::from(&connect_plan.mcp_path))
    } else {
        env.mcp.as_ref().ok().cloned()
    };
    let hook_path = if !connect_plan.hook_path.is_empty() {
        Some(PathBuf::from(&connect_plan.hook_path))
    } else {
        env.hook.as_ref().ok().cloned()
    };
    let path_probe = probe_shell_path_with(
        &env.home,
        &env.cargo_bin,
        shell_program,
        mcp_path.as_deref(),
        hook_path.as_deref(),
        probe_runner,
    );
    let mcp_probe = probe_waylode_mcp_with(mcp_path.as_deref(), probe_runner);
    let probes = ReadinessProbes {
        path_probe,
        mcp_probe,
    };
    let (overall, machine_ready) = compute_overall_and_ready(&connect_plan, &probes);
    AgentReadinessSnapshot {
        checked_at_ms: now_ms(),
        overall,
        machine_ready,
        hosts,
        connect_plan,
        probes,
        repo_integration,
    }
}

/// Probes the real machine for the current app and optional repository path.
pub fn probe_for_this_app(repo_path: Option<&str>) -> AgentReadinessSnapshot {
    let connect_plan = agent_connect::plan_for_this_app();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let cargo_bin = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cargo"))
        .join("bin");
    let shell_program = std::env::var("SHELL").ok();
    let find = |name: &str| process::find_external_tool(name);
    let hosts = build_hosts_readiness(&find, &connect_plan);
    let mcp_path = if !connect_plan.mcp_path.is_empty() {
        Some(PathBuf::from(&connect_plan.mcp_path))
    } else {
        let candidate = home.join(".local").join("bin").join("waylode-mcp");
        candidate.exists().then_some(candidate)
    };
    let hook_path = if !connect_plan.hook_path.is_empty() {
        Some(PathBuf::from(&connect_plan.hook_path))
    } else {
        None
    };
    let runner = BoundedProbeRunner;
    let path_probe = probe_shell_path_with(
        &home,
        &cargo_bin,
        shell_program.as_deref(),
        mcp_path.as_deref(),
        hook_path.as_deref(),
        &runner,
    );
    let mcp_probe = probe_waylode_mcp_with(mcp_path.as_deref(), &runner);
    let probes = ReadinessProbes {
        path_probe,
        mcp_probe,
    };
    let (overall, machine_ready) = compute_overall_and_ready(&connect_plan, &probes);
    let repo_integration = repo_path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(build_repo_integration_summary);

    AgentReadinessSnapshot {
        checked_at_ms: now_ms(),
        overall,
        machine_ready,
        hosts,
        connect_plan,
        probes,
        repo_integration,
    }
}

/// Applies Stage 1 (machine-wide links + MCP registration) and immediately
/// re-probes health and CLI status.
pub fn apply_stage1_for_this_app(repo_path: Option<&str>) -> AgentReadinessApplyOutcome {
    let outcome = agent_connect::apply_for_this_app();
    let snapshot = probe_for_this_app(repo_path);
    AgentReadinessApplyOutcome {
        results: outcome.results,
        snapshot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_connect::{CliRun, CliRunner};

    struct StubCliRunner;
    impl CliRunner for StubCliRunner {
        fn run(&self, _program: &str, args: &[String]) -> Result<CliRun, String> {
            if args.first().map(String::as_str) == Some("plugin") {
                return Ok(CliRun {
                    success: true,
                    output: "[]".into(),
                });
            }
            Ok(CliRun {
                success: false,
                output: "not found".into(),
            })
        }
    }

    struct StubProbeRunner {
        path_result: Result<ProbeRun, String>,
        mcp_result: Result<ProbeRun, String>,
    }

    impl ProbeRunner for StubProbeRunner {
        fn run_probe(
            &self,
            _program: &str,
            _args: &[String],
            stdin: Option<&[u8]>,
            _deadline: Duration,
            _cap: usize,
        ) -> Result<ProbeRun, String> {
            if stdin.is_some() {
                self.mcp_result.clone()
            } else {
                self.path_result.clone()
            }
        }
    }

    fn valid_mcp_response() -> ProbeRun {
        ProbeRun {
            success: true,
            stdout: r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"waylode-mcp","version":"0.2.0"}}}"#.into(),
            stderr: String::new(),
            timed_out: false,
        }
    }

    #[test]
    fn path_probe_passes_when_local_bin_on_path_and_no_shadowing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let local_bin = home.join(".local/bin");
        let cargo_bin = home.join(".cargo/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: true,
                stdout: format!("{}:/usr/bin:/bin", local_bin.display()),
                stderr: String::new(),
                timed_out: false,
            }),
            mcp_result: Ok(valid_mcp_response()),
        };

        let result =
            probe_shell_path_with(&home, &cargo_bin, Some("/bin/zsh"), None, None, &runner);
        assert_eq!(result.status, ProbeStatus::Pass);
        assert_eq!(result.local_bin_on_path, Some(true));
        assert!(result.shadowing_binaries.is_empty());
        assert!(result.remediation_commands.is_empty());
    }

    #[test]
    fn path_probe_warns_with_copyable_line_when_local_bin_missing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cargo_bin = home.join(".cargo/bin");
        let runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: true,
                stdout: "/usr/local/bin:/usr/bin:/bin".into(),
                stderr: String::new(),
                timed_out: false,
            }),
            mcp_result: Ok(valid_mcp_response()),
        };

        let result =
            probe_shell_path_with(&home, &cargo_bin, Some("/bin/zsh"), None, None, &runner);
        assert_eq!(result.status, ProbeStatus::Warn);
        assert_eq!(result.local_bin_on_path, Some(false));
        assert!(result
            .remediation_commands
            .iter()
            .any(|c| c.contains(r#"export PATH="$HOME/.local/bin:$PATH""#)));
    }

    #[test]
    fn path_probe_detects_shadowing_cargo_bin_copies() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let local_bin = home.join(".local/bin");
        let cargo_bin = home.join(".cargo/bin");
        let bundle = dir.path().join("bundle");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&cargo_bin).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        let mcp = bundle.join("waylode-mcp");
        std::fs::write(&mcp, b"bundled").unwrap();
        std::fs::write(cargo_bin.join("waylode-mcp"), b"older").unwrap();

        let runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: true,
                stdout: format!("{}:{}:/usr/bin", cargo_bin.display(), local_bin.display()),
                stderr: String::new(),
                timed_out: false,
            }),
            mcp_result: Ok(valid_mcp_response()),
        };

        let result = probe_shell_path_with(
            &home,
            &cargo_bin,
            Some("/bin/bash"),
            Some(&mcp),
            None,
            &runner,
        );
        assert_eq!(result.status, ProbeStatus::Warn);
        assert_eq!(result.shadowing_binaries.len(), 1);
        assert!(result
            .remediation_commands
            .iter()
            .any(|c| c == "cargo uninstall waylode"));
    }

    #[test]
    fn path_probe_handles_timeout_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cargo_bin = home.join(".cargo/bin");
        let runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: false,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
            }),
            mcp_result: Ok(valid_mcp_response()),
        };

        let result =
            probe_shell_path_with(&home, &cargo_bin, Some("/bin/zsh"), None, None, &runner);
        assert_eq!(result.status, ProbeStatus::Warn);
        assert_eq!(result.local_bin_on_path, None);
        assert!(result.summary.contains("timed out"));
    }

    #[test]
    fn mcp_probe_validates_initialize_handshake_and_reports_errors() {
        let pass_runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: true,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            }),
            mcp_result: Ok(valid_mcp_response()),
        };
        let ok = probe_waylode_mcp_with(Some(Path::new("/app/waylode-mcp")), &pass_runner);
        assert_eq!(ok.status, ProbeStatus::Pass);
        assert!(ok.detail.contains("waylode-mcp 0.2.0"));

        let timeout_runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: true,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            }),
            mcp_result: Ok(ProbeRun {
                success: false,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
            }),
        };
        let timed = probe_waylode_mcp_with(Some(Path::new("/app/waylode-mcp")), &timeout_runner);
        assert_eq!(timed.status, ProbeStatus::Error);
        assert!(timed.summary.contains("timed out"));
        assert!(!timed.remediation_commands.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn bounded_probe_runner_enforces_deadline_and_terminates_hanging_child() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("hang-mcp.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let runner = BoundedProbeRunner;
        let start = std::time::Instant::now();
        let run = runner
            .run_probe(
                &script.to_string_lossy(),
                &[],
                Some(MCP_INITIALIZE_REQUEST.as_bytes()),
                Duration::from_millis(250),
                PROBE_OUTPUT_CAP,
            )
            .expect("probe runner should return timed_out result");
        assert!(run.timed_out, "hanging child must time out");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "bounded probe must finish well within 3s"
        );
    }

    #[test]
    fn snapshot_degrades_gracefully_without_devmap_or_manvi_and_caches() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let local_bin = home.join(".local/bin");
        let bundle = dir.path().join("bundle");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        let mcp = bundle.join("waylode-mcp");
        let hook = bundle.join("waylode-hook");
        std::fs::write(&mcp, b"mcp").unwrap();
        std::fs::write(&hook, b"hook").unwrap();

        let find = |name: &str| match name {
            "claude" => Some("/usr/local/bin/claude".to_string()),
            _ => None,
        };
        let env = ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(mcp),
            hook: Ok(hook),
            find_tool: &find,
            runner: &StubCliRunner,
        };
        let probe_runner = StubProbeRunner {
            path_result: Ok(ProbeRun {
                success: true,
                stdout: format!("{}:/usr/bin", local_bin.display()),
                stderr: String::new(),
                timed_out: false,
            }),
            mcp_result: Ok(valid_mcp_response()),
        };

        let snapshot = build_snapshot_with(&env, Some("/bin/zsh"), &probe_runner, None);
        assert!(snapshot.connect_plan.available);
        assert_eq!(snapshot.probes.path_probe.status, ProbeStatus::Pass);
        assert_eq!(snapshot.probes.mcp_probe.status, ProbeStatus::Pass);
        let claude = snapshot.hosts.iter().find(|h| h.key == "claude").unwrap();
        assert!(claude.installed);
        let manvi = snapshot.hosts.iter().find(|h| h.key == "manvi").unwrap();
        assert!(!manvi.installed);

        let state = AgentReadinessState::default();
        assert!(state.cached().is_none());
        let stored = state.update(snapshot.clone());
        assert_eq!(state.cached(), Some(stored));
    }
}
