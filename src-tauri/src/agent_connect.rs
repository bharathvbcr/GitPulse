//! Connect installed coding agents (Claude Code, Codex, Antigravity, Cursor)
//! to the Waylode MCP server.
//!
//! A DMG / installer ships `waylode-mcp` and `waylode-hook` inside the app
//! bundle and puts neither on `PATH`, so an agent cannot start them. This module
//! builds a PLAN (no side effects) and applies it only when the caller asks:
//!
//! 1. symlink (or on Windows, hard-link / copy) both binaries plus legacy
//!    `gitpulse-mcp` / `gitpulse-hook` compat links into `~/.local/bin` (never
//!    overwriting a regular file or a link that points somewhere else;
//!    idempotent when correct);
//! 2. register the `waylode` server and clean any legacy `gitpulse` server or
//!    plugin registration across each detected agent:
//!    - Claude Code (`claude mcp get/add/remove`, `claude plugin list --json`)
//!    - Codex (`codex mcp get/add/remove`)
//!    - Antigravity (`agy` CLI `mcp list/add/remove`, `agy plugin list --json`,
//!      `agy plugin validate --strict --json`, `<gemini_config>/plugins/waylode`,
//!      `<gemini_config>/mcp_config.json`, honoring `ANTIGRAVITY_HOME`)
//!    - Cursor (`~/.cursor/mcp.json`, `~/.cursor/plugins/local/waylode`)
//!
//! App-level, not repo-level: no repository is involved, so nothing here goes
//! through the repository-trust guard. Every child is bounded with
//! [`process::run_bounded_capped`], as the tool installer's probes are.

use crate::devmap::{host_cli_program, probe_host_clis_with, IntegrationHost};
use crate::engine::process;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The name the server is registered under, matching what updated setups use.
pub const SERVER_NAME: &str = "waylode";
/// Legacy server name from earlier GitPulse installs, detected and cleaned on connect.
pub const LEGACY_SERVER_NAME: &str = "gitpulse";

/// Claude Code plugin marketplace source and plugin specifier for Waylode.
pub const CLAUDE_PLUGIN_MARKETPLACE_SOURCE: &str = "bharathvbcr/GitPulse";
pub const CLAUDE_PLUGIN_SPEC: &str = "waylode@waylode";
pub const CLAUDE_PLUGIN_MARKETPLACE_ADD: &str =
    "claude plugin marketplace add bharathvbcr/GitPulse";
pub const CLAUDE_PLUGIN_INSTALL: &str = "claude plugin install waylode@waylode";

const CLI_DEADLINE: Duration = Duration::from_secs(30);
// The login-shell probe that uses it is Unix-only.
#[cfg(unix)]
const PATH_PROBE_DEADLINE: Duration = Duration::from_secs(2);
const CLI_OUTPUT_CAP: usize = 64 * 1024;
const MESSAGE_CAP: usize = 600;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectActionKind {
    Link,
    Register,
    PluginInstall,
    ResolveConflict,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectActionState {
    /// Applying would do this.
    Todo,
    /// Already in place; applying leaves it alone.
    Done,
    /// Cannot be done safely; applying leaves it alone and says why.
    Blocked,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ConnectAction {
    pub id: String,
    pub kind: ConnectActionKind,
    /// `claude` / `codex` for a registration; `None` for a link.
    pub agent: Option<String>,
    pub title: String,
    /// The path this touches, or the command line it would run.
    pub target: String,
    pub state: ConnectActionState,
    pub detail: String,
    /// Lines the user can run themselves for what Connect leaves alone (switch
    /// a registration or a link, remove an older copy). Never run by Connect.
    pub commands: Vec<String>,
}

/// The agent's own CLI lines, for the paste-into-your-agent prompt. Built here
/// so the prompt and the Connect button can never disagree on the argv.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct AgentCommand {
    pub agent: String,
    pub label: String,
    pub add: String,
    pub verify: String,
}

/// Result of probing the user's login-shell `PATH` for `~/.local/bin` and
/// `~/.cargo/bin` shadowing. Waylode never modifies shell profile files; when
/// missing, it returns the exact copyable export line.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PathStatus {
    /// Whether `~/.local/bin` appears on the user's login-shell `PATH`.
    pub local_bin_on_path: bool,
    /// Whether the login-shell probe completed within its timeout.
    pub probed: bool,
    /// Detected login shell name (e.g. `zsh`, `bash`, `fish`, `sh`).
    pub shell: String,
    /// Shell profile path where the user can add `export_line`.
    pub profile_path: String,
    /// Exact copyable shell profile line to add `~/.local/bin` to `PATH`.
    pub export_line: String,
    /// Whether `~/.cargo/bin` contains a Waylode binary and shadows `~/.local/bin` on `PATH`.
    pub cargo_bin_shadows: bool,
    /// Human-readable shadow warning when `cargo_bin_shadows` is true.
    pub cargo_shadow_warning: Option<String>,
    /// Concise human-readable status summary.
    pub summary: String,
}

impl PathStatus {
    fn unprobed(shell: &str, profile_path: &str, export_line: &str) -> Self {
        Self {
            local_bin_on_path: false,
            probed: false,
            shell: shell.to_string(),
            profile_path: profile_path.to_string(),
            export_line: export_line.to_string(),
            cargo_bin_shadows: false,
            cargo_shadow_warning: None,
            summary: format!(
                "Could not verify your {shell} login PATH; add ~/.local/bin to {profile_path} so Claude Code hooks can find waylode-hook."
            ),
        }
    }
}

/// Guard coverage tier for an agent host, aligned with
/// `engine::agent_bus::default_capabilities_for_peer` and
/// `workbench::agy_plugin::runtime_capabilities`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostGuardStatus {
    HookGated,
    CanaryGated,
    Ungated,
}

/// Per-host `PreToolUse` safety guard coverage surfaced in Settings.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HostGuardCoverage {
    /// Canonical host key (`claude`, `codex`, `cursor`, `antigravity`, `grok`).
    pub agent: String,
    /// Human-readable host name.
    pub label: String,
    /// Guard coverage tier (`hook_gated`, `canary_gated`, or `ungated`).
    pub status: HostGuardStatus,
    /// Short badge label rendered in Settings.
    pub badge: String,
    /// Aligned with `PeerCapabilities::gating_label` (`hook_gated`, `canary_gated`, `ungated`).
    pub gating_label: String,
    /// Whether `PreToolUse` hooks actively gate tool calls for this host.
    pub gated: bool,
    /// Brief explanation shown under the host row in Settings.
    pub reason: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ConnectPlan {
    /// False when nothing can be offered (no bundled binary was found).
    pub available: bool,
    pub reason: String,
    pub mcp_path: String,
    pub hook_path: String,
    /// Login-shell `PATH` health for `~/.local/bin` and `~/.cargo/bin` shadowing.
    pub path_status: PathStatus,
    /// Agent CLIs found on this machine, by key.
    pub agents_found: Vec<String>,
    /// Registration and verification lines for every supported agent, found
    /// on this machine or not. Empty when the server binary was not found.
    pub agent_commands: Vec<AgentCommand>,
    pub actions: Vec<ConnectAction>,
    /// Per-host `PreToolUse` guard coverage for Claude Code, Codex, Cursor,
    /// Antigravity, and Grok.
    pub host_guards: Vec<HostGuardCoverage>,
}

impl ConnectPlan {
    /// Whether applying would change anything.
    pub fn has_work(&self) -> bool {
        self.actions
            .iter()
            .any(|a| a.state == ConnectActionState::Todo)
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ActionResult {
    pub id: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ConnectOutcome {
    pub results: Vec<ActionResult>,
    /// The plan re-read after applying, so the UI shows what is left.
    pub plan: ConnectPlan,
}

/// Combined stdout and stderr of one finished agent-CLI call.
pub struct CliRun {
    pub success: bool,
    pub output: String,
}

/// Runs an agent CLI. A trait so tests assert the exact argv without a binary.
pub trait CliRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String>;
    fn run_with_stdin(
        &self,
        program: &str,
        args: &[String],
        stdin: &str,
    ) -> Result<CliRun, String> {
        let _ = stdin;
        self.run(program, args)
    }
}

/// The real runner: bounded by a deadline and an output cap.
pub struct BoundedCliRunner;

impl CliRunner for BoundedCliRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
        self.run_inner(program, args, None)
    }
    fn run_with_stdin(
        &self,
        program: &str,
        args: &[String],
        stdin: &str,
    ) -> Result<CliRun, String> {
        self.run_inner(program, args, Some(stdin.as_bytes()))
    }
}

impl BoundedCliRunner {
    fn run_inner(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&[u8]>,
    ) -> Result<CliRun, String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        // Run outside any repository, so a project-scoped `.mcp.json` in the
        // app's working directory cannot change what `mcp get` reports.
        cmd.current_dir(std::env::temp_dir());
        let run = process::run_bounded_capped(cmd, program, CLI_DEADLINE, stdin, CLI_OUTPUT_CAP)
            .map_err(|e| e.message().to_string())?
            .require_complete(program)
            .map_err(|e| e.message().to_string())?;
        let mut output = String::from_utf8_lossy(&run.stdout).into_owned();
        output.push_str(&String::from_utf8_lossy(&run.stderr));
        Ok(CliRun {
            success: run.success,
            output,
        })
    }
}

/// Everything the plan reads from the machine, injectable for tests.
pub struct ConnectEnv<'a> {
    pub home: PathBuf,
    /// Optional `ANTIGRAVITY_HOME` override for Antigravity config discovery.
    pub antigravity_home: Option<PathBuf>,
    /// Where `cargo install` (so `bun run mcp:install`) puts binaries, to name
    /// an older copy that can shadow the link on PATH.
    pub cargo_bin: PathBuf,
    pub mcp: Result<PathBuf, String>,
    pub hook: Result<PathBuf, String>,
    /// When true, Claude Code registers bare `claude mcp add` instead of the
    /// default plugin-first `waylode@waylode` install.
    pub claude_mcp_only: bool,
    /// Optional pre-probed `PathStatus` (injected by tests to avoid spawning a login shell).
    pub path_status: Option<PathStatus>,
    pub find_tool: &'a dyn Fn(&str) -> Option<String>,
    pub runner: &'a dyn CliRunner,
}

type Agent = IntegrationHost;

const AGENTS: [Agent; 4] = [
    IntegrationHost::Claude,
    IntegrationHost::Codex,
    IntegrationHost::Antigravity,
    IntegrationHost::Cursor,
];

trait AgentCliExt {
    fn key(self) -> &'static str;
    fn get_args_for(self, server_name: &str) -> Vec<String>;
    fn add_args(self, command: &str) -> Vec<String>;
    fn add_args_with_env(self, command: &str, suppress_devmap: bool) -> Vec<String>;
    fn remove_args_for(self, server_name: &str, scope: Option<&str>) -> Vec<String>;
    fn remove_line_for(self, server_name: &str, scope: Option<&str>) -> String;
    fn remove_line(self, scope: Option<&str>) -> String;
}

impl AgentCliExt for IntegrationHost {
    fn key(self) -> &'static str {
        self.as_str()
    }
    /// `claude mcp get <name>` / `codex mcp get <name> --json` / `agy mcp list`.
    fn get_args_for(self, server_name: &str) -> Vec<String> {
        match self {
            IntegrationHost::Claude => vec!["mcp".into(), "get".into(), server_name.into()],
            IntegrationHost::Codex => {
                vec![
                    "mcp".into(),
                    "get".into(),
                    server_name.into(),
                    "--json".into(),
                ]
            }
            IntegrationHost::Antigravity => vec!["mcp".into(), "list".into()],
            IntegrationHost::Cursor => Vec::new(),
        }
    }
    /// Claude is registered at user scope so it applies in every project;
    /// Codex and Antigravity register at user config without a scope flag.
    fn add_args(self, command: &str) -> Vec<String> {
        self.add_args_with_env(command, false)
    }
    fn add_args_with_env(self, command: &str, suppress_devmap: bool) -> Vec<String> {
        let mut args: Vec<String> = vec!["mcp".into(), "add".into()];
        if matches!(self, IntegrationHost::Claude) {
            args.extend(["--scope".into(), "user".into()]);
        }
        args.push(SERVER_NAME.into());
        if suppress_devmap {
            match self {
                IntegrationHost::Claude => {
                    args.extend(["-e".into(), "WAYLODE_MCP_NO_DEVMAP=1".into()]);
                }
                IntegrationHost::Codex => {
                    args.extend(["--env".into(), "WAYLODE_MCP_NO_DEVMAP=1".into()]);
                }
                IntegrationHost::Cursor => {
                    // Cursor has no CLI `mcp add`; its `~/.cursor/mcp.json` entry
                    // uses `"env": { "WAYLODE_MCP_NO_DEVMAP": "1" }`. Keeping this
                    // non-empty ensures any caller inspecting Cursor's command
                    // descriptor sees the deduplication env var.
                    args.extend(["--env".into(), "WAYLODE_MCP_NO_DEVMAP=1".into()]);
                }
                // No confirmed `agy mcp add` env flag: Antigravity's JSON
                // configs get the variable from the dedup pass and the JSON
                // writer instead (`inspect_antigravity_mcp`, `apply_register`).
                IntegrationHost::Antigravity => {}
            }
        }
        args.extend(["--".into(), command.into()]);
        args
    }
    fn remove_args_for(self, server_name: &str, scope: Option<&str>) -> Vec<String> {
        let mut args = vec!["mcp".into(), "remove".into(), server_name.into()];
        if let (IntegrationHost::Claude, Some(scope)) = (self, scope) {
            args.extend(["-s".into(), scope.into()]);
        }
        args
    }
    /// The agent's own line that removes the registration, for the user to run.
    fn remove_line_for(self, server_name: &str, scope: Option<&str>) -> String {
        match self {
            IntegrationHost::Cursor => {
                format!("Remove `{server_name}` from ~/.cursor/mcp.json")
            }
            _ => {
                let mut line = format!("{} mcp remove {server_name}", self.cli_program());
                if let (IntegrationHost::Claude, Some(scope)) = (self, scope) {
                    line.push_str(" -s ");
                    line.push_str(scope);
                }
                line
            }
        }
    }

    fn remove_line(self, scope: Option<&str>) -> String {
        self.remove_line_for(SERVER_NAME, scope)
    }
}

/// Connect writes to the profile `claude` reads with no `CLAUDE_CONFIG_DIR`
/// set (a GUI app inherits none), which may not be the one a session uses.
const CLAUDE_PROFILE_NOTE: &str = "Connect runs `claude` with its default profile; if you start \
     Claude Code with CLAUDE_CONFIG_DIR, use Copy setup prompt from that session instead.";

fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '@' | '+' | ',' | '~')
    }) {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn shell_words(program: &str, args: &[String]) -> String {
    let mut line = program.to_string();
    for arg in args {
        line.push(' ');
        line.push_str(&shell_quote(arg));
    }
    line
}

fn cap(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MESSAGE_CAP {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MESSAGE_CAP).collect();
    cut.push('…');
    cut
}

/// Returns `(shell_name, profile_path, export_line)` for the user's login shell.
fn shell_profile_info(shell_env: Option<&str>, home: &Path) -> (String, String, String) {
    let raw = shell_env.unwrap_or("/bin/sh");
    let name = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh")
        .to_ascii_lowercase();
    match name.as_str() {
        "zsh" => (
            "zsh".into(),
            "~/.zshrc".into(),
            r#"export PATH="$HOME/.local/bin:$PATH""#.into(),
        ),
        "bash" => {
            let profile = if cfg!(target_os = "macos")
                && home.join(".bash_profile").exists()
                && !home.join(".bashrc").exists()
            {
                "~/.bash_profile"
            } else {
                "~/.bashrc"
            };
            (
                "bash".into(),
                profile.into(),
                r#"export PATH="$HOME/.local/bin:$PATH""#.into(),
            )
        }
        "fish" => (
            "fish".into(),
            "~/.config/fish/config.fish".into(),
            "fish_add_path ~/.local/bin".into(),
        ),
        other => (
            other.to_string(),
            "~/.profile".into(),
            r#"export PATH="$HOME/.local/bin:$PATH""#.into(),
        ),
    }
}

fn normalize_path_entry(entry: &str, home: &Path) -> PathBuf {
    let trimmed = entry.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest)
    } else if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("$HOME/") {
        home.join(rest)
    } else {
        PathBuf::from(trimmed)
    }
}

/// Evaluates a colon-separated `PATH` value against `home/.local/bin` and `cargo_bin`.
pub(crate) fn evaluate_shell_path(
    path_value: &str,
    shell_env: Option<&str>,
    home: &Path,
    cargo_bin: &Path,
    probed: bool,
) -> PathStatus {
    let (shell, profile_path, export_line) = shell_profile_info(shell_env, home);
    if !probed {
        return PathStatus::unprobed(&shell, &profile_path, &export_line);
    }
    let local_bin = home.join(".local").join("bin");
    let sep = if cfg!(windows) { ';' } else { ':' };
    let entries: Vec<PathBuf> = path_value
        .split(sep)
        .filter(|s| !s.trim().is_empty())
        .map(|s| normalize_path_entry(s, home))
        .collect();

    let local_idx = entries.iter().position(|p| same_file(p, &local_bin));
    let cargo_idx = entries.iter().position(|p| same_file(p, cargo_bin));
    let local_bin_on_path = local_idx.is_some();

    let cargo_has_waylode_bin = [
        "waylode-mcp",
        "waylode-hook",
        "gitpulse-mcp",
        "gitpulse-hook",
    ]
    .into_iter()
    .any(|name| std::fs::symlink_metadata(cargo_bin.join(link_dest_name(name))).is_ok());

    let cargo_bin_shadows = cargo_has_waylode_bin
        && match (cargo_idx, local_idx) {
            (Some(c), Some(l)) => c < l,
            (Some(_), None) => true,
            _ => false,
        };

    let cargo_shadow_warning = if cargo_bin_shadows {
        Some(format!(
            "{} contains older Waylode binaries and appears before ~/.local/bin on your {shell} PATH. Run `cargo uninstall waylode` if you want the app bundle's copy to win.",
            cargo_bin.display()
        ))
    } else {
        None
    };

    let summary = if !local_bin_on_path {
        format!(
            "~/.local/bin is not on your {shell} PATH. Add it to {profile_path} so Claude Code hooks can find waylode-hook."
        )
    } else if cargo_bin_shadows {
        format!(
            "~/.local/bin is on your {shell} PATH, but ~/.cargo/bin appears before it and shadows Waylode's binaries."
        )
    } else {
        format!("~/.local/bin is on your {shell} PATH.")
    };

    PathStatus {
        local_bin_on_path,
        probed: true,
        shell,
        profile_path,
        export_line: if local_bin_on_path {
            String::new()
        } else {
            export_line
        },
        cargo_bin_shadows,
        cargo_shadow_warning,
        summary,
    }
}

/// Probes the user's login shell `PATH` with a strict 2-second timeout so slow
/// rc files never stall Settings > Agents.
fn probe_login_shell_path(home: &Path, cargo_bin: &Path) -> PathStatus {
    let shell_env = std::env::var("SHELL").ok();
    let (shell_name, profile_path, export_line) = shell_profile_info(shell_env.as_deref(), home);

    #[cfg(unix)]
    {
        let shell_program = shell_env
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("/bin/sh");
        let mut cmd = Command::new(shell_program);
        if shell_name == "fish" {
            cmd.args(["-lc", "string join : $PATH"]);
        } else {
            cmd.args(["-lc", r#"printf '%s' "$PATH""#]);
        }
        cmd.current_dir(std::env::temp_dir());
        match process::run_bounded_capped(
            cmd,
            "login-shell-path-probe",
            PATH_PROBE_DEADLINE,
            None,
            CLI_OUTPUT_CAP,
        )
        .and_then(|run| run.require_complete("login-shell-path-probe"))
        {
            Ok(run) if run.success => {
                let path_out = String::from_utf8_lossy(&run.stdout);
                let line = path_out.lines().last().unwrap_or("").trim();
                if !line.is_empty() {
                    return evaluate_shell_path(line, shell_env.as_deref(), home, cargo_bin, true);
                }
            }
            _ => {}
        }
    }

    if let Ok(env_path) = std::env::var("PATH") {
        if !env_path.trim().is_empty() {
            let mut status =
                evaluate_shell_path(&env_path, shell_env.as_deref(), home, cargo_bin, true);
            status.probed = false;
            return status;
        }
    }

    PathStatus::unprobed(&shell_name, &profile_path, &export_line)
}

fn link_path_note(path_status: &PathStatus) -> &'static str {
    if path_status.local_bin_on_path && !path_status.cargo_bin_shadows {
        "Verified on your shell's PATH."
    } else {
        "The MCP registration uses the full path and works either way; Claude Code hooks call waylode-hook by name, so ~/.local/bin must be on your shell's PATH."
    }
}

/// Whether `path` lies inside an ephemeral OS mount (macOS App Translocation or
/// Linux AppImage `/tmp/.mount_*` FUSE mount).
fn is_ephemeral_mount(path: &Path) -> bool {
    crate::desktop::launch_agent::is_ephemeral_mount(path)
}

fn link_dest_name(name: &str) -> String {
    if cfg!(windows) && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn link_path(home: &Path, name: &str) -> PathBuf {
    home.join(".local").join("bin").join(link_dest_name(name))
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// What a link at `dest` to `source` is now, without touching anything, plus
/// the line that would repoint a link Connect leaves alone.
fn inspect_link(
    dest: &Path,
    source: &Path,
    path_note: &str,
) -> (ConnectActionState, String, Vec<String>) {
    let (state, detail) = inspect_link_state(dest, source, path_note);
    let repoint = state == ConnectActionState::Blocked
        && std::fs::symlink_metadata(dest).is_ok_and(|m| m.file_type().is_symlink());
    let commands = if repoint {
        vec![format!(
            "ln -sfn {} {}",
            shell_quote(&source.to_string_lossy()),
            shell_quote(&dest.to_string_lossy())
        )]
    } else {
        Vec::new()
    };
    (state, detail, commands)
}

fn is_repointable_symlink(target: &Path) -> bool {
    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        target_name.as_str(),
        "waylode-mcp"
            | "waylode-mcp.exe"
            | "waylode-hook"
            | "waylode-hook.exe"
            | "gitpulse-mcp"
            | "gitpulse-mcp.exe"
            | "gitpulse-hook"
            | "gitpulse-hook.exe"
    ) {
        return true;
    }
    target.components().any(|c| {
        c.as_os_str().to_str().is_some_and(|seg| {
            matches!(
                seg.to_ascii_lowercase().as_str(),
                "waylode.app" | "gitpulse.app" | "waylode" | "gitpulse"
            )
        })
    })
}

fn inspect_link_state(dest: &Path, source: &Path, path_note: &str) -> (ConnectActionState, String) {
    if let Some(dir) = dest.parent() {
        if dir.exists() && !dir.is_dir() {
            return (
                ConnectActionState::Blocked,
                format!("{} exists and is not a directory", dir.display()),
            );
        }
    }
    match std::fs::symlink_metadata(dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
            ConnectActionState::Todo,
            format!("Creates a link to {}. {path_note}", source.display()),
        ),
        Err(e) => (
            ConnectActionState::Blocked,
            format!("could not inspect {}: {e}", dest.display()),
        ),
        Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(dest) {
            Ok(target) if same_file(&target, source) => (
                ConnectActionState::Done,
                format!("Already linked to this app. {path_note}"),
            ),
            Ok(target) if is_repointable_symlink(&target) => (
                ConnectActionState::Todo,
                format!(
                    "Updates stale link from {} to {}. {path_note}",
                    target.display(),
                    source.display()
                ),
            ),
            Ok(target) => (
                ConnectActionState::Blocked,
                format!(
                    "Left alone: it is a link to {}, not to this app.",
                    target.display()
                ),
            ),
            Err(e) => (
                ConnectActionState::Blocked,
                format!("could not read the link {}: {e}", dest.display()),
            ),
        },
        Ok(_meta) => {
            #[cfg(windows)]
            if _meta.is_file()
                && std::fs::read(dest)
                    .ok()
                    .zip(std::fs::read(source).ok())
                    .is_some_and(|(a, b)| a == b)
            {
                return (
                    ConnectActionState::Done,
                    format!("Already installed for this app. {path_note}"),
                );
            }
            (
                ConnectActionState::Blocked,
                "Left alone: a file you put there is not a link.".into(),
            )
        }
    }
}

enum Registration {
    Absent,
    /// Registered with this app's command; `scope` as for `Different`.
    Current {
        scope: Option<&'static str>,
    },
    /// Registered with another command; `scope` is Claude Code's, when shown.
    Different {
        command: String,
        scope: Option<&'static str>,
    },
    Unknown(String),
}

/// The scope out of `claude mcp get`'s text (`Scope: User config (…)`), as
/// `claude mcp remove -s` spells it.
fn claude_scope(output: &str) -> Option<&'static str> {
    let word = output
        .lines()
        .find_map(|l| l.trim().strip_prefix("Scope:"))?
        .split_whitespace()
        .next()?
        .to_ascii_lowercase();
    match word.as_str() {
        "user" => Some("user"),
        "local" => Some("local"),
        "project" => Some("project"),
        _ => None,
    }
}

/// Additional MCP hosts wired via DevCouncil's canonical `devmap integrate`
/// CLI (`OV-INTEGRATE-01`) so host config-file rewriting is never duplicated.
const DEVMAP_INTEGRATE_HOSTS: [(&str, &str); 1] = [("opencode", "OpenCode")];

/// Canonical JSON stdin payload for `devmap integrate --servers-only --servers-stdin`.
pub fn devmap_integrate_server_spec(command: &str) -> String {
    serde_json::json!({
        "servers": [{
            "name": SERVER_NAME,
            "command": command
        }]
    })
    .to_string()
}

/// Canonical `devmap integrate` argv for wiring `waylode` at user scope.
pub fn devmap_integrate_args(host: &str, apply: bool) -> Vec<String> {
    let mut args = vec![
        "integrate".into(),
        host.into(),
        "--servers-only".into(),
        "--scope".into(),
        "user".into(),
        "--servers-stdin".into(),
    ];
    if !apply {
        args.push("--dry-run".into());
    }
    args
}

fn devmap_integrate_shell_line(host: &str, command: &str, apply: bool) -> String {
    let payload = devmap_integrate_server_spec(command);
    let integrate = shell_words("devmap", &devmap_integrate_args(host, apply));
    format!("printf '%s\\n' {} | {integrate}", shell_quote(&payload))
}

/// Whether an enabled Claude Code plugin already provides the server.
enum PluginServer {
    None,
    /// The providing modern Waylode plugin's id, e.g. `waylode@waylode`.
    Provided(String),
    /// A legacy GitPulse plugin (e.g. `gitpulse@gitpulse`) is still enabled
    /// and must be migrated rather than treated as `Done`.
    Legacy {
        id: String,
        has_waylode_plugin: bool,
    },
    Unknown(String),
}

/// Reads `claude plugin list --json` (no server is started, unlike
/// `claude mcp list`).
fn claude_plugin_list(
    program: &str,
    runner: &dyn CliRunner,
) -> Result<Vec<serde_json::Value>, String> {
    let args: Vec<String> = vec!["plugin".into(), "list".into(), "--json".into()];
    let run = runner.run(program, &args).map_err(|e| cap(&e))?;
    if !run.success {
        return Err(cap(&run.output));
    }
    let Some(serde_json::Value::Array(plugins)) = json_value(&run.output) else {
        return Err("its plugin list was not readable".into());
    };
    Ok(plugins)
}

/// Which Waylode plugin an enabled entry of `claude plugin list --json`
/// provides. Distinguishes modern Waylode (`waylode@waylode` / `waylode-mcp`)
/// from legacy GitPulse (`gitpulse@gitpulse` / `gitpulse-mcp`) so a stale
/// legacy plugin is flagged for migration instead of reported `Done`.
fn claude_plugin_server_from_list(plugins: &[serde_json::Value]) -> PluginServer {
    let is_legacy_entry = |id: &str, servers: &serde_json::Map<String, serde_json::Value>| {
        id.starts_with("gitpulse@")
            || servers.iter().any(|(name, server)| {
                name == LEGACY_SERVER_NAME
                    || server
                        .get("command")
                        .and_then(|c| c.as_str())
                        .and_then(|c| Path::new(c).file_name())
                        .is_some_and(|f| f == "gitpulse-mcp" || f == "gitpulse-mcp.exe")
            })
    };
    let is_waylode_entry = |id: &str, servers: &serde_json::Map<String, serde_json::Value>| {
        !id.starts_with("gitpulse@")
            && servers.iter().any(|(name, server)| {
                let cmd_name = server
                    .get("command")
                    .and_then(|c| c.as_str())
                    .and_then(|c| Path::new(c).file_name());
                let is_legacy_cmd =
                    cmd_name.is_some_and(|f| f == "gitpulse-mcp" || f == "gitpulse-mcp.exe");
                !is_legacy_cmd
                    && (name == SERVER_NAME
                        || cmd_name.is_some_and(|f| f == "waylode-mcp" || f == "waylode-mcp.exe"))
            })
    };

    let mut waylode_id: Option<String> = None;
    let mut legacy_id: Option<String> = None;
    for p in plugins {
        if p.get("enabled").and_then(|e| e.as_bool()) != Some(true) {
            continue;
        }
        let Some(servers) = p.get("mcpServers").and_then(|m| m.as_object()) else {
            continue;
        };
        let id = p
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("a Waylode plugin");
        if is_legacy_entry(id, servers) && legacy_id.is_none() {
            legacy_id = Some(id.to_string());
        } else if is_waylode_entry(id, servers) && waylode_id.is_none() {
            waylode_id = Some(id.to_string());
        }
    }

    match (waylode_id, legacy_id) {
        (Some(_), Some(legacy)) => PluginServer::Legacy {
            id: legacy,
            has_waylode_plugin: true,
        },
        (None, Some(legacy)) => PluginServer::Legacy {
            id: legacy,
            has_waylode_plugin: false,
        },
        (Some(id), None) => PluginServer::Provided(id),
        (None, None) => PluginServer::None,
    }
}

fn plugin_list_has_devmap(plugins: &[serde_json::Value]) -> bool {
    let serves_devmap = |servers: &serde_json::Map<String, serde_json::Value>| {
        servers.iter().any(|(name, server)| {
            name == "devmap"
                || server
                    .get("command")
                    .and_then(|c| c.as_str())
                    .and_then(|c| Path::new(c).file_name())
                    .is_some_and(|f| f == "devmap" || f == "devmap.exe")
        })
    };
    plugins.iter().any(|p| {
        p.get("enabled").and_then(|e| e.as_bool()) == Some(true)
            && p.get("mcpServers")
                .and_then(|m| m.as_object())
                .is_some_and(serves_devmap)
    })
}

fn devmap_bin_name() -> &'static str {
    if cfg!(windows) {
        "devmap.exe"
    } else {
        "devmap"
    }
}

fn has_local_devmap_binary(env: &ConnectEnv) -> bool {
    let bin_name = devmap_bin_name();
    env.cargo_bin.join(bin_name).is_file()
        || env.home.join(".local").join("bin").join(bin_name).is_file()
}

fn has_coinstalled_devmap(
    env: &ConnectEnv,
    agent: Agent,
    program: &str,
    claude_plugins: Option<&[serde_json::Value]>,
) -> bool {
    if has_local_devmap_binary(env) {
        return true;
    }
    if matches!(agent, IntegrationHost::Claude) {
        if let Some(plugins) = claude_plugins {
            if plugin_list_has_devmap(plugins) {
                return true;
            }
        } else if let Ok(plugins) = claude_plugin_list(program, env.runner) {
            if plugin_list_has_devmap(&plugins) {
                return true;
            }
        }
    }
    env.runner
        .run(program, &agent.get_args_for("devmap"))
        .is_ok_and(|run| run.success)
}

fn json_servers_have_devmap(servers: &serde_json::Map<String, serde_json::Value>) -> bool {
    servers.iter().any(|(name, server)| {
        name == "devmap"
            || server
                .get("command")
                .and_then(|c| c.as_str())
                .and_then(|c| Path::new(c).file_name())
                .is_some_and(|f| f == "devmap" || f == "devmap.exe")
    })
}

fn json_server_has_no_devmap_env(server: &serde_json::Value) -> bool {
    server
        .get("env")
        .and_then(|e| e.as_object())
        .and_then(|e| e.get("WAYLODE_MCP_NO_DEVMAP"))
        .and_then(|v| v.as_str())
        == Some("1")
}

fn read_mcp_json_root(path: &Path) -> Result<Option<serde_json::Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            if raw.trim().is_empty() {
                return Ok(Some(serde_json::json!({ "mcpServers": {} })));
            }
            let val: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
            if !val.is_object() {
                return Err(format!("{} must be a JSON object", path.display()));
            }
            if let Some(servers) = val.get("mcpServers") {
                if !servers.is_object() {
                    return Err(format!(
                        "{}: `mcpServers` must be a JSON object",
                        path.display()
                    ));
                }
            }
            Ok(Some(val))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

/// Writes through [`write_json_atomic`], so a symlinked parent is refused like
/// every other MCP config this module writes.
fn write_mcp_json_root(path: &Path, root: &serde_json::Value) -> Result<(), String> {
    let obj = root
        .as_object()
        .ok_or_else(|| format!("{} must be a JSON object", path.display()))?;
    write_json_atomic(path, obj)
}

/// The `mcpServers` object of an MCP JSON config, or `None` when the file is
/// missing, unreadable or malformed (the register path reports those).
fn json_file_servers(path: &Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    read_mcp_json_root(path)
        .ok()
        .flatten()
        .and_then(|root| root.get("mcpServers").and_then(|s| s.as_object()).cloned())
}

/// Whether standalone devmap mcp is co-installed for Cursor: a local devmap
/// binary, or a devmap server in `~/.cursor/mcp.json`.
fn cursor_has_devmap(env: &ConnectEnv, cursor_mcp: &Path) -> bool {
    has_local_devmap_binary(env)
        || json_file_servers(cursor_mcp)
            .as_ref()
            .is_some_and(json_servers_have_devmap)
}

/// Antigravity's MCP configs that can carry a `waylode` server: the global
/// one and the Waylode plugin's two, under the config dir
/// [`crate::workbench::agy_plugin::resolve_antigravity_config_dir`] names.
fn antigravity_mcp_paths(gemini_config: &Path) -> [(String, PathBuf); 3] {
    [
        ("global".into(), gemini_config.join("mcp_config.json")),
        (
            "plugin-mcp-config".into(),
            gemini_config
                .join("plugins")
                .join("waylode")
                .join("mcp_config.json"),
        ),
        (
            "plugin-mcp".into(),
            gemini_config
                .join("plugins")
                .join("waylode")
                .join("mcp.json"),
        ),
    ]
}

fn inspect_antigravity_mcp(env: &ConnectEnv, actions: &mut Vec<ConnectAction>) {
    // An invalid ANTIGRAVITY_HOME is reported by the register:antigravity action.
    let Ok(gemini_config) = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
        Some(&env.home),
        env.antigravity_home.as_deref(),
    ) else {
        return;
    };
    let global_cfg = gemini_config.join("mcp_config.json");
    let global_root = match read_mcp_json_root(&global_cfg) {
        Ok(val) => val,
        Err(why) => {
            actions.push(ConnectAction {
                id: "dedup:antigravity:global".into(),
                kind: ConnectActionKind::Register,
                agent: Some("antigravity".into()),
                title: "Deduplicate Antigravity DevMap MCP".into(),
                target: global_cfg.to_string_lossy().into_owned(),
                state: ConnectActionState::Blocked,
                detail: format!("Left alone: {why}"),
                commands: Vec::new(),
            });
            None
        }
    };
    let global_has_devmap = global_root
        .as_ref()
        .and_then(|v| v.get("mcpServers"))
        .and_then(|s| s.as_object())
        .is_some_and(json_servers_have_devmap);
    if !global_has_devmap {
        return;
    }

    for (slug, cfg_path) in antigravity_mcp_paths(&gemini_config) {
        if !cfg_path.is_file() {
            continue;
        }
        let parsed = match read_mcp_json_root(&cfg_path) {
            Ok(Some(v)) => v,
            Ok(None) => continue,
            Err(why) => {
                actions.push(ConnectAction {
                    id: format!("dedup:antigravity:{slug}"),
                    kind: ConnectActionKind::Register,
                    agent: Some("antigravity".into()),
                    title: format!("Deduplicate Antigravity DevMap MCP ({slug})"),
                    target: cfg_path.to_string_lossy().into_owned(),
                    state: ConnectActionState::Blocked,
                    detail: format!("Left alone: {why}"),
                    commands: Vec::new(),
                });
                continue;
            }
        };
        let Some(servers) = parsed.get("mcpServers").and_then(|s| s.as_object()) else {
            continue;
        };
        let entries: Vec<(&str, &serde_json::Value)> = [SERVER_NAME, LEGACY_SERVER_NAME]
            .into_iter()
            .filter_map(|name| servers.get(name).map(|v| (name, v)))
            .collect();
        if entries.is_empty() {
            continue;
        }
        let missing_env = entries
            .iter()
            .any(|(_, entry)| !json_server_has_no_devmap_env(entry));
        let (state, detail) = if missing_env {
            (
                ConnectActionState::Todo,
                format!(
                    "Sets WAYLODE_MCP_NO_DEVMAP=1 in {} because standalone devmap mcp is registered in {}.",
                    cfg_path.display(),
                    global_cfg.display()
                ),
            )
        } else {
            (
                ConnectActionState::Done,
                format!(
                    "WAYLODE_MCP_NO_DEVMAP=1 already set in {}.",
                    cfg_path.display()
                ),
            )
        };
        actions.push(ConnectAction {
            id: format!("dedup:antigravity:{slug}"),
            kind: ConnectActionKind::Register,
            agent: Some("antigravity".into()),
            title: format!("Deduplicate Antigravity DevMap MCP ({slug})"),
            target: cfg_path.to_string_lossy().into_owned(),
            state,
            detail,
            commands: Vec::new(),
        });
    }
}

fn apply_antigravity_dedup(env: &ConnectEnv, action: &ConnectAction) -> Result<(), String> {
    let slug = action
        .id
        .strip_prefix("dedup:antigravity:")
        .ok_or_else(|| format!("unknown antigravity action {}", action.id))?;
    let gemini_config = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
        Some(&env.home),
        env.antigravity_home.as_deref(),
    )?;
    let cfg_path = antigravity_mcp_paths(&gemini_config)
        .into_iter()
        .find(|(s, _)| s == slug)
        .map(|(_, p)| p)
        .ok_or_else(|| format!("unknown antigravity config target {slug}"))?;
    let mut root = read_mcp_json_root(&cfg_path)?
        .ok_or_else(|| format!("{} no longer exists", cfg_path.display()))?;
    let servers = root
        .get_mut("mcpServers")
        .and_then(|s| s.as_object_mut())
        .ok_or_else(|| format!("{}: `mcpServers` must be a JSON object", cfg_path.display()))?;
    let mut changed = false;
    for name in [SERVER_NAME, LEGACY_SERVER_NAME] {
        if let Some(entry) = servers.get_mut(name) {
            if !json_server_has_no_devmap_env(entry) {
                let entry_obj = entry
                    .as_object_mut()
                    .ok_or_else(|| format!("{}: `{name}` must be an object", cfg_path.display()))?;
                let env_obj = entry_obj
                    .entry("env")
                    .or_insert_with(|| serde_json::json!({}))
                    .as_object_mut()
                    .ok_or_else(|| {
                        format!("{}: `{name}.env` must be an object", cfg_path.display())
                    })?;
                env_obj.insert("WAYLODE_MCP_NO_DEVMAP".into(), serde_json::json!("1"));
                changed = true;
            }
        }
    }
    if changed {
        write_mcp_json_root(&cfg_path, &root)?;
    }
    Ok(())
}

/// The registered command out of `claude mcp get`'s text (`Command: <path>`).
fn claude_command(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|l| l.trim().strip_prefix("Command:"))
        .map(|c| c.trim().to_string())
}

/// The first JSON value in a CLI's merged stdout and stderr. A wrapper can
/// print a notice before it (a shell function around `claude` does here) and
/// a hook can print a line after it, so the value is found at the first line
/// that starts one and read alone, ignoring what follows.
fn json_value(output: &str) -> Option<serde_json::Value> {
    let mut offset = 0;
    for line in output.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') || trimmed.starts_with('{') {
            let start = offset + (line.len() - trimmed.len());
            let mut values = serde_json::Deserializer::from_str(&output[start..])
                .into_iter::<serde_json::Value>();
            if let Some(Ok(value)) = values.next() {
                return Some(value);
            }
        }
        offset += line.len();
    }
    None
}

/// The registered command out of `codex mcp get --json`.
fn codex_command(output: &str) -> Option<String> {
    let value = json_value(output)?;
    value
        .get("transport")?
        .get("command")?
        .as_str()
        .map(str::to_string)
}

fn registration_for(
    agent: Agent,
    server_name: &str,
    program: &str,
    runner: &dyn CliRunner,
    command: &str,
) -> Registration {
    let run = match runner.run(program, &agent.get_args_for(server_name)) {
        Ok(run) => run,
        Err(e) => return Registration::Unknown(e),
    };
    if !run.success {
        // Both CLIs say `No MCP server named …` for a name they do not have;
        // any other failure is "could not check", never "not registered".
        return if run.output.contains("No MCP server named") {
            Registration::Absent
        } else {
            Registration::Unknown(cap(&run.output))
        };
    }
    let registered = match agent {
        Agent::Claude => claude_command(&run.output),
        Agent::Codex => codex_command(&run.output),
        Agent::Cursor | Agent::Antigravity => None,
    };
    let scope = match agent {
        Agent::Claude => claude_scope(&run.output),
        Agent::Codex | Agent::Cursor | Agent::Antigravity => None,
    };
    match registered {
        Some(found) if same_file(Path::new(&found), Path::new(command)) => {
            Registration::Current { scope }
        }
        Some(found) => Registration::Different {
            command: found,
            scope,
        },
        None => Registration::Different {
            command: "a command Waylode could not read".into(),
            scope,
        },
    }
}

fn is_legacy_mcp_command(command: &str) -> bool {
    let name = Path::new(command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(command);
    matches!(
        name,
        "gitpulse-mcp" | "gitpulse-mcp.exe" | "waylode-mcp" | "waylode-mcp.exe"
    )
}

fn inspect_mcp_servers_json(
    path: &Path,
    server_name: &str,
    expected_command: &str,
) -> Registration {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Registration::Absent,
        Err(e) => {
            return Registration::Unknown(format!("could not inspect {}: {e}", path.display()))
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Registration::Unknown(format!(
                    "{} is a symlink; left alone",
                    path.display()
                ));
            }
            if !meta.is_file() {
                return Registration::Unknown(format!("{} is not a regular file", path.display()));
            }
        }
    }
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) => return Registration::Unknown(format!("could not read {}: {e}", path.display())),
    };
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(&raw)
    else {
        return Registration::Unknown(format!("{} is not a JSON object", path.display()));
    };
    let Some(servers_val) = root.get("mcpServers") else {
        return Registration::Absent;
    };
    let Some(servers) = servers_val.as_object() else {
        return Registration::Unknown(format!(
            "{} has a non-object `mcpServers` field",
            path.display()
        ));
    };
    let Some(entry) = servers.get(server_name) else {
        return Registration::Absent;
    };
    let Some(found) = entry.get("command").and_then(|c| c.as_str()) else {
        return Registration::Different {
            command: "a command Waylode could not read".into(),
            scope: None,
        };
    };
    if same_file(Path::new(found), Path::new(expected_command)) {
        Registration::Current { scope: None }
    } else {
        Registration::Different {
            command: found.to_string(),
            scope: None,
        }
    }
}

fn ensure_non_symlink_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to write under symlinked directory {}",
                    parent.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!("{} is not a directory", parent.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ensure_non_symlink_parent(parent)?;
            std::fs::create_dir(parent)
                .map_err(|err| format!("could not create {}: {err}", parent.display()))
        }
        Err(e) => Err(format!("could not inspect {}: {e}", parent.display())),
    }
}

fn read_json_object_for_write(
    path: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(e) => Err(format!("could not inspect {}: {e}", path.display())),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular entry at {}",
                    path.display()
                ));
            }
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("could not read {}: {e}", path.display()))?;
            match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(serde_json::Value::Object(map)) => Ok(map),
                Ok(_) => Err(format!("{} is not a JSON object", path.display())),
                Err(e) => Err(format!("{} is not valid JSON: {e}", path.display())),
            }
        }
    }
}

fn write_json_atomic(
    path: &Path,
    root: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    ensure_non_symlink_parent(path)?;
    let mut text = serde_json::to_string_pretty(root)
        .map_err(|e| format!("could not serialize {}: {e}", path.display()))?;
    text.push('\n');
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp.json");
    let tmp = parent.join(format!(".{file_name}.waylode-tmp-{}", std::process::id()));
    std::fs::write(&tmp, text.as_bytes())
        .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })
}

/// Writes `server_name` → `command` into an MCP JSON config. With `no_devmap`
/// the entry also gets `WAYLODE_MCP_NO_DEVMAP=1`, merged into the env the
/// existing entry had, because standalone devmap mcp is co-installed and
/// Waylode's own devmap_* tools would duplicate it.
fn upsert_mcp_server_in_json(
    path: &Path,
    server_name: &str,
    command: &str,
    include_stdio_type: bool,
    no_devmap: bool,
) -> Result<(), String> {
    let mut root = read_json_object_for_write(path)?;
    let servers = match root.get_mut("mcpServers") {
        Some(serde_json::Value::Object(map)) => map,
        Some(_) => {
            return Err(format!(
                "{} has a non-object `mcpServers` field",
                path.display()
            ));
        }
        None => {
            root.insert(
                "mcpServers".into(),
                serde_json::Value::Object(serde_json::Map::new()),
            );
            root.get_mut("mcpServers")
                .and_then(|v| v.as_object_mut())
                .expect("inserted object")
        }
    };
    let mut entry = if include_stdio_type {
        serde_json::json!({
            "type": "stdio",
            "command": command
        })
    } else {
        serde_json::json!({
            "command": command
        })
    };
    if no_devmap {
        let mut env_vars = servers
            .get(server_name)
            .and_then(|e| e.get("env"))
            .and_then(|e| e.as_object())
            .cloned()
            .unwrap_or_default();
        env_vars.insert("WAYLODE_MCP_NO_DEVMAP".into(), serde_json::json!("1"));
        entry["env"] = serde_json::Value::Object(env_vars);
    }
    servers.insert(server_name.to_string(), entry);
    write_json_atomic(path, &root)
}

fn remove_mcp_server_from_json(path: &Path, server_name: &str) -> Result<(), String> {
    let mut root = read_json_object_for_write(path)?;
    let Some(servers) = root.get_mut("mcpServers").and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    if servers.remove(server_name).is_none() {
        return Ok(());
    }
    write_json_atomic(path, &root)
}

/// Parses one row of `agy mcp list` (`NAME  TYPE  STATUS  COMMAND/URL`).
fn parse_agy_mcp_list(output: &str, server_name: &str) -> Option<(String, String)> {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("NAME") {
            continue;
        }
        let Some((name, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        if name != server_name {
            continue;
        }
        let rest = rest.trim_start();
        let Some((_kind, rest)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some((status, cmd)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        return Some((status.to_ascii_lowercase(), cmd.trim().to_string()));
    }
    None
}

fn agy_command_matches(listed_command: &str, expected: &str) -> bool {
    if same_file(Path::new(listed_command), Path::new(expected)) {
        return true;
    }
    if let Some(rest) = listed_command.strip_prefix(expected) {
        return rest.is_empty() || rest.starts_with(char::is_whitespace);
    }
    let first = listed_command.split_whitespace().next().unwrap_or("");
    !first.is_empty() && same_file(Path::new(first), Path::new(expected))
}

fn agy_registration_for(
    server_name: &str,
    mcp_config_path: &Path,
    program: Option<&str>,
    runner: &dyn CliRunner,
    expected_command: &str,
) -> Registration {
    let disk = inspect_mcp_servers_json(mcp_config_path, server_name, expected_command);
    let Some(program) = program else {
        return disk;
    };
    let args = IntegrationHost::Antigravity.get_args_for(server_name);
    let run = match runner.run(program, &args) {
        Ok(run) => run,
        Err(e) => return Registration::Unknown(cap(&e)),
    };
    if !run.success {
        return Registration::Unknown(cap(&run.output));
    }
    let listed = parse_agy_mcp_list(&run.output, server_name);
    match disk {
        Registration::Current { .. } => {
            if let Some((status, _)) = listed {
                if status == "disabled" {
                    return Registration::Different {
                        command: format!("{expected_command} (disabled in agy)"),
                        scope: None,
                    };
                }
            }
            Registration::Current { scope: None }
        }
        Registration::Different { command, scope } => Registration::Different { command, scope },
        Registration::Unknown(why) => Registration::Unknown(why),
        Registration::Absent => match listed {
            Some((status, cmd)) => {
                if status != "disabled" && agy_command_matches(&cmd, expected_command) {
                    Registration::Current { scope: None }
                } else if status == "disabled" {
                    Registration::Different {
                        command: format!("{cmd} (disabled in agy)"),
                        scope: None,
                    }
                } else {
                    Registration::Different {
                        command: cmd,
                        scope: None,
                    }
                }
            }
            None => Registration::Absent,
        },
    }
}

fn plugin_serves_server(plugin_dir: &Path, server_name: &str) -> bool {
    if !plugin_dir.join("plugin.json").is_file()
        && !plugin_dir
            .join(".cursor-plugin")
            .join("plugin.json")
            .is_file()
    {
        return false;
    }
    for manifest in ["mcp.json", ".mcp.json", "mcp_config.json"] {
        let path = plugin_dir.join(manifest);
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if val
            .get("mcpServers")
            .and_then(|m| m.as_object())
            .is_some_and(|servers| servers.contains_key(server_name))
        {
            return true;
        }
    }
    false
}

fn agy_plugin_entry_serves(entry: &serde_json::Value, server_name: &str) -> bool {
    match entry.get("mcpServers") {
        Some(serde_json::Value::Array(items)) => {
            items.iter().any(|v| v.as_str() == Some(server_name))
        }
        Some(serde_json::Value::Object(map)) => map.contains_key(server_name),
        _ => false,
    }
}

fn agy_validate_plugin(
    program: &str,
    plugin_dir: &Path,
    runner: &dyn CliRunner,
) -> Result<(), String> {
    let dir_str = plugin_dir.to_string_lossy().into_owned();
    let args = vec![
        "plugin".into(),
        "validate".into(),
        dir_str.clone(),
        "--strict".into(),
        "--json".into(),
    ];
    let run = runner.run(program, &args)?;
    if !run.success {
        return Err(format!(
            "`agy plugin validate {} --strict --json` failed: {}",
            dir_str,
            cap(&run.output)
        ));
    }
    if let Some(val) = json_value(&run.output) {
        if let Some(findings) = val.get("findings").and_then(|f| f.as_array()) {
            if let Some(bad) = findings.iter().find(|f| {
                matches!(
                    f.get("severity").and_then(|s| s.as_str()),
                    Some("error" | "warning")
                )
            }) {
                let msg = bad
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("validation error");
                return Err(format!(
                    "`agy plugin validate {} --strict --json` reported: {msg}",
                    dir_str
                ));
            }
        }
    }
    Ok(())
}

enum AgyPluginState {
    None,
    Provided(String),
    Unknown(String),
}

fn probe_agy_plugin(
    program: Option<&str>,
    waylode_plugin_dir: &Path,
    legacy_plugin_dir: &Path,
    runner: &dyn CliRunner,
) -> (
    AgyPluginState,
    Option<(ConnectActionState, String, Vec<String>)>,
) {
    let mut legacy_action: Option<(ConnectActionState, String, Vec<String>)> = None;
    if let Ok(meta) = std::fs::symlink_metadata(legacy_plugin_dir) {
        if !meta.file_type().is_symlink()
            && meta.is_dir()
            && legacy_plugin_dir
                .join(crate::workbench::agy_plugin::LEGACY_PRODUCER_MARKER)
                .is_file()
        {
            legacy_action = Some((
                ConnectActionState::Todo,
                format!(
                    "Removes the legacy `.gitpulse-managed` Antigravity plugin at {}.",
                    legacy_plugin_dir.display()
                ),
                Vec::new(),
            ));
        } else {
            let cmd = if program.is_some() {
                vec!["agy plugin uninstall gitpulse".into()]
            } else {
                vec![format!(
                    "rm -rf {}",
                    shell_quote(&legacy_plugin_dir.to_string_lossy())
                )]
            };
            legacy_action = Some((
                ConnectActionState::Blocked,
                format!(
                    "Left alone: legacy plugin directory `{}` lacks `.gitpulse-managed`.",
                    legacy_plugin_dir.display()
                ),
                cmd,
            ));
        }
    }

    if let Ok(meta) = std::fs::symlink_metadata(waylode_plugin_dir) {
        if meta.file_type().is_symlink() {
            return (
                AgyPluginState::Unknown(format!(
                    "{} is a symlink; left alone",
                    waylode_plugin_dir.display()
                )),
                legacy_action,
            );
        }
    }

    let disk_serves = plugin_serves_server(waylode_plugin_dir, SERVER_NAME);
    let Some(program) = program else {
        let state = if disk_serves {
            AgyPluginState::Provided("waylode".into())
        } else {
            AgyPluginState::None
        };
        return (state, legacy_action);
    };

    let list_args = vec!["plugin".into(), "list".into(), "--json".into()];
    let list_run = match runner.run(program, &list_args) {
        Ok(run) => run,
        Err(e) => return (AgyPluginState::Unknown(cap(&e)), legacy_action),
    };
    if !list_run.success {
        return (
            AgyPluginState::Unknown(cap(&list_run.output)),
            legacy_action,
        );
    }
    let Some(serde_json::Value::Array(plugins)) = json_value(&list_run.output) else {
        return (
            AgyPluginState::Unknown("its plugin list was not readable".into()),
            legacy_action,
        );
    };

    let mut waylode_path: Option<PathBuf> = None;
    let mut waylode_enabled = false;
    for p in &plugins {
        let name = p.get("name").and_then(|v| v.as_str()).unwrap_or_default();
        let enabled = p.get("enabled").and_then(|v| v.as_bool()) == Some(true);
        if (name == LEGACY_SERVER_NAME || agy_plugin_entry_serves(p, LEGACY_SERVER_NAME))
            && enabled
            && legacy_action.is_none()
        {
            legacy_action = Some((
                ConnectActionState::Blocked,
                format!(
                    "Migration needed: legacy Antigravity plugin `{name}` is still enabled and serves `{LEGACY_SERVER_NAME}`. Uninstall it."
                ),
                vec![format!("agy plugin uninstall {name}")],
            ));
        }
        if (name == SERVER_NAME || agy_plugin_entry_serves(p, SERVER_NAME)) && enabled {
            waylode_enabled = true;
            if let Some(p_str) = p.get("path").and_then(|v| v.as_str()) {
                waylode_path = Some(PathBuf::from(p_str));
            }
        }
    }

    let validate_target = if waylode_plugin_dir.join("plugin.json").is_file() {
        Some(waylode_plugin_dir.to_path_buf())
    } else {
        waylode_path.filter(|p| p.join("plugin.json").is_file())
    };
    if let Some(target_dir) = validate_target {
        if let Err(err) = agy_validate_plugin(program, &target_dir, runner) {
            return (AgyPluginState::Unknown(err), legacy_action);
        }
    }

    if waylode_enabled || disk_serves {
        (AgyPluginState::Provided("waylode".into()), legacy_action)
    } else {
        (AgyPluginState::None, legacy_action)
    }
}

fn cursor_local_plugin_state(cursor_dir: &Path) -> (PluginServer, Option<ConnectAction>) {
    let local_dir = cursor_dir.join("plugins").join("local");
    let waylode_dir = local_dir.join("waylode");
    let legacy_dir = local_dir.join("gitpulse");

    let legacy_action = if legacy_dir.exists() {
        let managed = std::fs::symlink_metadata(&legacy_dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
            && legacy_dir
                .join(crate::workbench::agy_plugin::LEGACY_PRODUCER_MARKER)
                .is_file();
        if managed {
            Some(ConnectAction {
                id: "cleanup-legacy:cursor-plugin".into(),
                kind: ConnectActionKind::Register,
                agent: Some("cursor".into()),
                title: "Remove legacy 'gitpulse' plugin from Cursor".into(),
                target: legacy_dir.to_string_lossy().into_owned(),
                state: ConnectActionState::Todo,
                detail: format!(
                    "Removes the legacy `.gitpulse-managed` Cursor plugin at {}.",
                    legacy_dir.display()
                ),
                commands: Vec::new(),
            })
        } else {
            Some(ConnectAction {
                id: "cleanup-legacy:cursor-plugin".into(),
                kind: ConnectActionKind::Register,
                agent: Some("cursor".into()),
                title: "Remove legacy 'gitpulse' plugin from Cursor".into(),
                target: legacy_dir.to_string_lossy().into_owned(),
                state: ConnectActionState::Blocked,
                detail: format!(
                    "Left alone: legacy Cursor plugin at `{}` lacks `.gitpulse-managed`. Remove it manually to avoid duplicate servers.",
                    legacy_dir.display()
                ),
                commands: vec![format!("rm -rf {}", shell_quote(&legacy_dir.to_string_lossy()))],
            })
        }
    } else {
        None
    };

    let plugin = if plugin_serves_server(&waylode_dir, SERVER_NAME) {
        PluginServer::Provided("waylode".into())
    } else {
        PluginServer::None
    };
    (plugin, legacy_action)
}

/// Inspects OpenCode's user config (`~/.config/opencode/opencode.json` or
/// `~/.config/opencode/config.json`) to check if `waylode` is already registered.
fn opencode_has_server(home: &Path, server_name: &str) -> bool {
    let candidates = [
        home.join(".config").join("opencode").join("opencode.json"),
        home.join(".config").join("opencode").join("config.json"),
        home.join(".opencode").join("opencode.json"),
    ];
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if val
            .get("mcp")
            .and_then(|m| m.as_object())
            .is_some_and(|servers| servers.contains_key(server_name))
            || val
                .get("mcpServers")
                .and_then(|m| m.as_object())
                .is_some_and(|servers| servers.contains_key(server_name))
        {
            return true;
        }
    }
    false
}

/// Builds per-host `PreToolUse` guard coverage metadata aligned with
/// `engine::agent_bus::default_capabilities_for_peer` and
/// `workbench::agy_plugin::runtime_capabilities`.
pub fn build_host_guards(
    agy_caps: &crate::workbench::agy_plugin::AgyRuntimeCapabilities,
) -> Vec<HostGuardCoverage> {
    let agy_canary = &agy_caps.pre_tool_use_canary;
    let (agy_badge, agy_reason) = if agy_canary.enabled {
        let ver = agy_canary.detected_version.as_deref().unwrap_or("> 2.32.1");
        (
            "Canary-gated".to_owned(),
            format!("IDE {ver} verified via passthrough check. PreToolUse guard hooks active."),
        )
    } else {
        let reason = match (
            agy_canary.version_surface,
            agy_canary.detected_version.as_deref(),
        ) {
            ("ide", Some(ver)) => format!(
                "IDE {ver} detected. PreToolUse unlocks automatically above 2.32.1 after passthrough check."
            ),
            ("cli", Some(ver)) => format!(
                "{ver} (CLI) detected. PreToolUse unlocks only on Antigravity IDE above 2.32.1 after passthrough check."
            ),
            _ => "PreToolUse unlocks automatically on Antigravity IDE above 2.32.1 after passthrough check.".to_owned(),
        };
        ("Canary-gated (Ungated)".to_owned(), reason)
    };

    vec![
        HostGuardCoverage {
            agent: "claude".into(),
            label: "Claude Code".into(),
            status: HostGuardStatus::HookGated,
            badge: "Hook-gated".into(),
            gating_label: "hook_gated".into(),
            gated: true,
            reason: "Command gate, Signal Guard, and edit collision hooks active.".into(),
        },
        HostGuardCoverage {
            agent: "codex".into(),
            label: "Codex".into(),
            status: HostGuardStatus::HookGated,
            badge: "Hook-gated".into(),
            gating_label: "hook_gated".into(),
            gated: true,
            reason: "PreToolUse guard hooks injected on launch.".into(),
        },
        HostGuardCoverage {
            agent: "cursor".into(),
            label: "Cursor".into(),
            status: HostGuardStatus::HookGated,
            badge: "Hook-gated".into(),
            gating_label: "hook_gated".into(),
            gated: true,
            reason: "PreToolUse guard hooks wired in cursor-hooks.json.".into(),
        },
        HostGuardCoverage {
            agent: "antigravity".into(),
            label: "Antigravity".into(),
            status: HostGuardStatus::CanaryGated,
            badge: agy_badge,
            gating_label: agy_caps.gating_label.to_owned(),
            gated: agy_canary.enabled,
            reason: agy_reason,
        },
        HostGuardCoverage {
            agent: "grok".into(),
            label: "Grok".into(),
            status: HostGuardStatus::Ungated,
            badge: "Ungated".into(),
            gating_label: "ungated".into(),
            gated: false,
            reason: "Terminal launcher only. No native PreToolUse hook API supported.".into(),
        },
    ]
}

/// Builds the plan. Reads the filesystem and runs the agents' read-only
/// `mcp get`; changes nothing.
pub fn build_plan(env: &ConnectEnv) -> ConnectPlan {
    let path_status = env
        .path_status
        .clone()
        .unwrap_or_else(|| probe_login_shell_path(&env.home, &env.cargo_bin));
    let path_note = link_path_note(&path_status);
    let agy_caps = crate::workbench::agy_plugin::cached_runtime_capabilities(
        env.home.is_absolute().then_some(env.home.as_path()),
        env.antigravity_home.as_deref(),
    );
    let mut plan = ConnectPlan {
        available: false,
        reason: String::new(),
        mcp_path: String::new(),
        hook_path: String::new(),
        path_status,
        agents_found: Vec::new(),
        agent_commands: Vec::new(),
        actions: Vec::new(),
        host_guards: build_host_guards(&agy_caps),
    };
    // Without an absolute home every link path would resolve against the
    // process's working directory, so refuse rather than write there.
    if !env.home.is_absolute() {
        plan.reason = "Waylode could not find your home directory (HOME is unset or not an \
                       absolute path), so it will not create links or register anything."
            .into();
        return plan;
    }
    // A quarantined macOS app (App Translocation) or Linux AppImage FUSE mount
    // (`/tmp/.mount_*`) disappears after quit; links and registrations pointing
    // there would break on the next launch.
    if let Some(moved) = [&env.mcp, &env.hook]
        .into_iter()
        .flatten()
        .find(|path| is_ephemeral_mount(path))
    {
        plan.reason = if crate::desktop::launch_agent::is_appimage_mount(moved) {
            format!(
                "Waylode is running from a temporary Linux AppImage mount ({}). Install Waylode \
                 via a native package (.deb/.rpm) or standalone binaries, then connect your agent.",
                moved.display()
            )
        } else {
            format!(
                "Waylode is running from a temporary macOS App Translocation location ({}). Move \
                 Waylode.app into /Applications, open it from there, then connect your agent.",
                moved.display()
            )
        };
        return plan;
    }
    let mut notes: Vec<String> = Vec::new();
    for (name, found, legacy_alias) in [
        ("waylode-mcp", &env.mcp, false),
        ("waylode-hook", &env.hook, false),
        ("gitpulse-mcp", &env.mcp, true),
        ("gitpulse-hook", &env.hook, true),
    ] {
        let dest = link_path(&env.home, name);
        match found {
            Ok(source) => {
                plan.available = true;
                if name == "waylode-mcp" {
                    plan.mcp_path = source.to_string_lossy().into_owned();
                } else if name == "waylode-hook" {
                    plan.hook_path = source.to_string_lossy().into_owned();
                }
                let (state, mut detail, mut commands) = inspect_link(&dest, source, path_note);
                let older = env.cargo_bin.join(link_dest_name(name));
                if std::fs::symlink_metadata(&older).is_ok() && !same_file(&older, source) {
                    let pkg = if legacy_alias { "gitpulse" } else { "waylode" };
                    detail.push_str(&format!(
                        " Also found {}, an older copy from `bun run mcp:install`; whichever \
                         directory comes first on PATH wins. If you use this app's copy, remove \
                         it with `cargo uninstall {pkg}`.",
                        older.display()
                    ));
                    commands.push(format!("cargo uninstall {pkg}"));
                }
                let title = if legacy_alias {
                    format!("Link legacy compat {name} into ~/.local/bin")
                } else {
                    format!("Link {name} into ~/.local/bin")
                };
                plan.actions.push(ConnectAction {
                    id: format!("link:{name}"),
                    kind: ConnectActionKind::Link,
                    agent: None,
                    title,
                    target: dest.to_string_lossy().into_owned(),
                    state,
                    detail,
                    commands,
                });
            }
            Err(e) if !legacy_alias => notes.push(format!("{name}: {e}")),
            Err(_) => {}
        }
    }
    if !plan.available {
        plan.reason = format!(
            "Waylode could not find its bundled agent binaries. {}",
            notes.join(" ")
        );
        return plan;
    }
    if let Ok(mcp) = &env.mcp {
        let command = mcp.to_string_lossy().into_owned();
        let cli_statuses = probe_host_clis_with(env.find_tool);
        let mut devmap_checks: Vec<(Agent, String, Option<Vec<serde_json::Value>>)> = Vec::new();
        for agent in AGENTS {
            match agent {
                IntegrationHost::Claude | IntegrationHost::Codex => {
                    plan.agent_commands.push(AgentCommand {
                        agent: agent.key().to_string(),
                        label: agent.label().to_string(),
                        add: shell_words(agent.cli_program(), &agent.add_args(&command)),
                        verify: format!("{} mcp list", agent.cli_program()),
                    });
                    let Some(program) = host_cli_program(&cli_statuses, agent).map(str::to_string)
                    else {
                        continue;
                    };
                    plan.agents_found.push(agent.key().to_string());
                    let add_line = shell_words(agent.cli_program(), &agent.add_args(&command));
                    let registered =
                        registration_for(agent, SERVER_NAME, &program, env.runner, &command);
                    // The plugin list is read once: it answers both whether a plugin
                    // already provides the server and whether one serves devmap.
                    let mut claude_plugins = None;
                    let plugin = match agent {
                        IntegrationHost::Claude => match claude_plugin_list(&program, env.runner) {
                            Ok(plugins) => {
                                let provided = claude_plugin_server_from_list(&plugins);
                                claude_plugins = Some(plugins);
                                provided
                            }
                            Err(why) => PluginServer::Unknown(why),
                        },
                        _ => PluginServer::None,
                    };
                    devmap_checks.push((agent, program.clone(), claude_plugins));
                    let label = agent.label();
                    let is_claude_plugin_first =
                        matches!(agent, IntegrationHost::Claude) && !env.claude_mcp_only;
                    let claude_plugin_target =
                        format!("{CLAUDE_PLUGIN_MARKETPLACE_ADD} && {CLAUDE_PLUGIN_INSTALL}");
                    let mut action_kind = ConnectActionKind::Register;
                    let mut action_title = format!("Register with {}", agent.label());
                    let mut action_target = add_line.clone();
                    let (state, mut detail, commands) = match (registered, plugin) {
                        (Registration::Unknown(why), _) => (
                            ConnectActionState::Blocked,
                            format!("Could not check {label}'s registry: {why}"),
                            Vec::new(),
                        ),
                        // Registering anyway could add a second waylode server beside
                        // the plugin's; not knowing is not "no plugin".
                        (_, PluginServer::Unknown(why)) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Could not check whether Waylode's {label} plugin already provides the \
                                 server ({why}), so nothing is registered, to avoid a second {SERVER_NAME} \
                                 server. If the plugin is not installed, run the line below yourself."
                            ),
                            vec![add_line.clone()],
                        ),
                        (Registration::Absent, PluginServer::Provided(id)) => (
                            ConnectActionState::Done,
                            format!(
                                "Provided by the {id} plugin, which starts waylode-mcp by name, so it \
                                 needs ~/.local/bin (the link above) on your shell's PATH. Not registered \
                                 a second time."
                            ),
                            Vec::new(),
                        ),
                        (
                            Registration::Absent,
                            PluginServer::Legacy {
                                id,
                                has_waylode_plugin: false,
                            },
                        ) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Migration needed: legacy plugin `{id}` is still enabled and serves the \
                                 old `{LEGACY_SERVER_NAME}` server instead of `{SERVER_NAME}`. Uninstall \
                                 the legacy plugin, then install `waylode@waylode` (or register directly)."
                            ),
                            vec![
                                format!("claude plugin uninstall {id}"),
                                CLAUDE_PLUGIN_INSTALL.into(),
                                add_line.clone(),
                            ],
                        ),
                        (
                            _,
                            PluginServer::Legacy {
                                id,
                                has_waylode_plugin: true,
                            },
                        ) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Migration needed: legacy plugin `{id}` is still enabled alongside \
                                 `waylode@waylode`, leaving duplicate servers. Uninstall `{id}`."
                            ),
                            vec![format!("claude plugin uninstall {id}")],
                        ),
                        (
                            Registration::Current { .. } | Registration::Different { .. },
                            PluginServer::Legacy {
                                id,
                                has_waylode_plugin: false,
                            },
                        ) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Migration needed: legacy plugin `{id}` is still enabled beside the \
                                 `{SERVER_NAME}` registration. Uninstall `{id}` to avoid duplicate servers."
                            ),
                            vec![format!("claude plugin uninstall {id}")],
                        ),
                        (
                            Registration::Current { scope } | Registration::Different { scope, .. },
                            PluginServer::Provided(id),
                        ) => {
                            action_kind = ConnectActionKind::ResolveConflict;
                            (
                                ConnectActionState::Blocked,
                                format!(
                                    "{label} has two {SERVER_NAME} servers: the {id} plugin's and a \
                                     `{SERVER_NAME}` registration. Keep one; to keep the plugin's, remove \
                                     the registration."
                                ),
                                vec![agent.remove_line(scope)],
                            )
                        }
                        (Registration::Absent, PluginServer::None) if is_claude_plugin_first => {
                            action_kind = ConnectActionKind::PluginInstall;
                            action_title = "Install Waylode plugin for Claude Code".into();
                            action_target = claude_plugin_target;
                            (
                                ConnectActionState::Todo,
                                format!(
                                    "Installs the `{CLAUDE_PLUGIN_SPEC}` plugin (MCP tools, safety hooks, and skills) without creating a duplicate `{SERVER_NAME}` server. Falls back to `claude mcp add` if marketplace install fails."
                                ),
                                Vec::new(),
                            )
                        }
                        (Registration::Absent, PluginServer::None) => (
                            ConnectActionState::Todo,
                            format!("Registers {SERVER_NAME} through {label}'s own CLI."),
                            Vec::new(),
                        ),
                        (Registration::Current { .. }, PluginServer::None) => (
                            ConnectActionState::Done,
                            format!("Already registered with {label}."),
                            Vec::new(),
                        ),
                        (
                            Registration::Different {
                                command: found,
                                scope,
                            },
                            PluginServer::None,
                        ) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Left alone: {SERVER_NAME} is already registered with {label} as \
                                 `{found}`. To use this app's copy instead, run the lines below."
                            ),
                            vec![agent.remove_line(scope), add_line.clone()],
                        ),
                    };
                    if matches!(agent, IntegrationHost::Claude) {
                        detail.push(' ');
                        detail.push_str(CLAUDE_PROFILE_NOTE);
                    }
                    plan.actions.push(ConnectAction {
                        id: format!("register:{}", agent.key()),
                        kind: action_kind,
                        agent: Some(agent.key().to_string()),
                        title: action_title,
                        target: action_target,
                        state,
                        detail,
                        commands,
                    });
                    let legacy =
                        registration_for(agent, LEGACY_SERVER_NAME, &program, env.runner, &command);
                    match legacy {
                        Registration::Current { scope } => {
                            let remove_cmd = agent.remove_line_for(LEGACY_SERVER_NAME, scope);
                            plan.actions.push(ConnectAction {
                                id: format!("cleanup-legacy:{}", agent.key()),
                                kind: ConnectActionKind::Register,
                                agent: Some(agent.key().to_string()),
                                title: format!(
                                    "Remove legacy '{LEGACY_SERVER_NAME}' server from {}",
                                    agent.label()
                                ),
                                target: remove_cmd,
                                state: ConnectActionState::Todo,
                                detail: format!(
                                    "Removes the legacy `{LEGACY_SERVER_NAME}` registration from {label} \
                                     now that `{SERVER_NAME}` is registered."
                                ),
                                commands: Vec::new(),
                            });
                        }
                        Registration::Different {
                            command: found,
                            scope,
                        } => {
                            let remove_cmd = agent.remove_line_for(LEGACY_SERVER_NAME, scope);
                            if is_legacy_mcp_command(&found) {
                                plan.actions.push(ConnectAction {
                                    id: format!("cleanup-legacy:{}", agent.key()),
                                    kind: ConnectActionKind::Register,
                                    agent: Some(agent.key().to_string()),
                                    title: format!(
                                        "Remove legacy '{LEGACY_SERVER_NAME}' server from {}",
                                        agent.label()
                                    ),
                                    target: remove_cmd,
                                    state: ConnectActionState::Todo,
                                    detail: format!(
                                        "Removes the legacy `{LEGACY_SERVER_NAME}` registration (`{found}`) \
                                         from {label}."
                                    ),
                                    commands: Vec::new(),
                                });
                            } else {
                                plan.actions.push(ConnectAction {
                                    id: format!("cleanup-legacy:{}", agent.key()),
                                    kind: ConnectActionKind::Register,
                                    agent: Some(agent.key().to_string()),
                                    title: format!(
                                        "Remove legacy '{LEGACY_SERVER_NAME}' server from {}",
                                        agent.label()
                                    ),
                                    target: remove_cmd.clone(),
                                    state: ConnectActionState::Blocked,
                                    detail: format!(
                                        "Left alone: {label} has a `{LEGACY_SERVER_NAME}` entry running \
                                         `{found}`. Remove it yourself if it came from GitPulse."
                                    ),
                                    commands: vec![remove_cmd],
                                });
                            }
                        }
                        Registration::Absent | Registration::Unknown(_) => {}
                    }
                }
                IntegrationHost::Antigravity => {
                    let add_line = shell_words(agent.cli_program(), &agent.add_args(&command));
                    plan.agent_commands.push(AgentCommand {
                        agent: agent.key().to_string(),
                        label: agent.label().to_string(),
                        add: add_line.clone(),
                        verify: format!("{} mcp list", agent.cli_program()),
                    });
                    let agy_program = host_cli_program(&cli_statuses, agent).map(str::to_string);
                    let gemini_config =
                        crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                            Some(&env.home),
                            env.antigravity_home.as_deref(),
                        );
                    let agy_present = agy_program.is_some()
                        || env.antigravity_home.is_some()
                        || gemini_config.as_ref().is_ok_and(|cfg| {
                            cfg.exists()
                                || cfg.parent().is_some_and(|p| {
                                    p.join("antigravity").exists()
                                        || p.join("antigravity-cli").exists()
                                        || p.join("antigravity-ide").exists()
                                })
                        });
                    if !agy_present {
                        continue;
                    }
                    plan.agents_found.push(agent.key().to_string());
                    let cfg_dir = match gemini_config {
                        Ok(dir) => dir,
                        Err(why) => {
                            plan.actions.push(ConnectAction {
                                id: "register:antigravity".into(),
                                kind: ConnectActionKind::Register,
                                agent: Some("antigravity".into()),
                                title: "Register with Antigravity".into(),
                                target: add_line,
                                state: ConnectActionState::Blocked,
                                detail: format!("Invalid ANTIGRAVITY_HOME configuration: {why}"),
                                commands: Vec::new(),
                            });
                            continue;
                        }
                    };
                    let mcp_config_path = cfg_dir.join("mcp_config.json");
                    let plugins_dir = cfg_dir.join("plugins");
                    let waylode_plugin_dir = plugins_dir.join("waylode");
                    let legacy_plugin_dir = plugins_dir.join("gitpulse");

                    let (plugin_state, legacy_plugin_action) = probe_agy_plugin(
                        agy_program.as_deref(),
                        &waylode_plugin_dir,
                        &legacy_plugin_dir,
                        env.runner,
                    );
                    let registered = agy_registration_for(
                        SERVER_NAME,
                        &mcp_config_path,
                        agy_program.as_deref(),
                        env.runner,
                        &command,
                    );
                    let target = if agy_program.is_some() {
                        add_line.clone()
                    } else {
                        mcp_config_path.to_string_lossy().into_owned()
                    };
                    let mut agy_action_kind = ConnectActionKind::Register;
                    let (state, detail, commands) = match (registered, plugin_state) {
                        (Registration::Unknown(why), _) => (
                            ConnectActionState::Blocked,
                            format!("Could not check Antigravity's MCP registry: {why}"),
                            Vec::new(),
                        ),
                        (_, AgyPluginState::Unknown(why)) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Could not verify Antigravity's Waylode plugin ({why}), so \
                                 nothing is registered, to avoid a second {SERVER_NAME} server."
                            ),
                            vec![format!(
                                "agy plugin validate {} --strict --json",
                                shell_quote(&waylode_plugin_dir.to_string_lossy())
                            )],
                        ),
                        (Registration::Absent, AgyPluginState::Provided(id)) => (
                            ConnectActionState::Done,
                            format!(
                                "Provided by the Antigravity `{id}` plugin at {} (starts \
                                 `./bin/waylode-mcp` directly); `~/.local/bin` on your shell's PATH \
                                 is still recommended for CLI/hook use.",
                                waylode_plugin_dir.display()
                            ),
                            Vec::new(),
                        ),
                        (
                            Registration::Current { .. } | Registration::Different { .. },
                            AgyPluginState::Provided(id),
                        ) => {
                            agy_action_kind = ConnectActionKind::ResolveConflict;
                            (
                                ConnectActionState::Blocked,
                                format!(
                                    "Antigravity has two `{SERVER_NAME}` servers: the `{id}` plugin's at \
                                     {} and `{}`. Keep one; to keep the plugin's, remove the \
                                     `mcp_config.json` entry.",
                                    waylode_plugin_dir.display(),
                                    mcp_config_path.display()
                                ),
                                vec![agent.remove_line(None)],
                            )
                        }
                        (Registration::Absent, AgyPluginState::None) => (
                            ConnectActionState::Todo,
                            if agy_program.is_some() {
                                format!("Registers `{SERVER_NAME}` through `agy mcp add`.")
                            } else {
                                format!(
                                    "Registers `{SERVER_NAME}` in {}.",
                                    mcp_config_path.display()
                                )
                            },
                            Vec::new(),
                        ),
                        (Registration::Current { .. }, AgyPluginState::None) => (
                            ConnectActionState::Done,
                            "Already registered with Antigravity.".into(),
                            Vec::new(),
                        ),
                        (Registration::Different { command: found, .. }, AgyPluginState::None) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Left alone: `{SERVER_NAME}` is already registered with Antigravity \
                                 as `{found}`. To use this app's copy instead, run the lines below."
                            ),
                            vec![agent.remove_line(None), add_line.clone()],
                        ),
                    };
                    plan.actions.push(ConnectAction {
                        id: "register:antigravity".into(),
                        kind: agy_action_kind,
                        agent: Some("antigravity".into()),
                        title: "Register with Antigravity".into(),
                        target,
                        state,
                        detail,
                        commands,
                    });

                    if let Some((leg_state, leg_detail, leg_cmds)) = legacy_plugin_action {
                        plan.actions.push(ConnectAction {
                            id: "cleanup-legacy:antigravity-plugin".into(),
                            kind: ConnectActionKind::Register,
                            agent: Some("antigravity".into()),
                            title: "Remove legacy 'gitpulse' plugin from Antigravity".into(),
                            target: legacy_plugin_dir.to_string_lossy().into_owned(),
                            state: leg_state,
                            detail: leg_detail,
                            commands: leg_cmds,
                        });
                    }

                    let legacy_mcp = agy_registration_for(
                        LEGACY_SERVER_NAME,
                        &mcp_config_path,
                        agy_program.as_deref(),
                        env.runner,
                        &command,
                    );
                    match legacy_mcp {
                        Registration::Current { .. } => {
                            let remove_cmd = agent.remove_line_for(LEGACY_SERVER_NAME, None);
                            plan.actions.push(ConnectAction {
                                id: "cleanup-legacy:antigravity".into(),
                                kind: ConnectActionKind::Register,
                                agent: Some("antigravity".into()),
                                title: format!(
                                    "Remove legacy '{LEGACY_SERVER_NAME}' server from Antigravity"
                                ),
                                target: remove_cmd,
                                state: ConnectActionState::Todo,
                                detail: format!(
                                    "Removes the legacy `{LEGACY_SERVER_NAME}` registration from Antigravity."
                                ),
                                commands: Vec::new(),
                            });
                        }
                        Registration::Different { command: found, .. } => {
                            let remove_cmd = agent.remove_line_for(LEGACY_SERVER_NAME, None);
                            if is_legacy_mcp_command(&found) {
                                plan.actions.push(ConnectAction {
                                    id: "cleanup-legacy:antigravity".into(),
                                    kind: ConnectActionKind::Register,
                                    agent: Some("antigravity".into()),
                                    title: format!(
                                        "Remove legacy '{LEGACY_SERVER_NAME}' server from Antigravity"
                                    ),
                                    target: remove_cmd,
                                    state: ConnectActionState::Todo,
                                    detail: format!(
                                        "Removes the legacy `{LEGACY_SERVER_NAME}` registration (`{found}`) from Antigravity."
                                    ),
                                    commands: Vec::new(),
                                });
                            } else {
                                plan.actions.push(ConnectAction {
                                    id: "cleanup-legacy:antigravity".into(),
                                    kind: ConnectActionKind::Register,
                                    agent: Some("antigravity".into()),
                                    title: format!(
                                        "Remove legacy '{LEGACY_SERVER_NAME}' server from Antigravity"
                                    ),
                                    target: remove_cmd.clone(),
                                    state: ConnectActionState::Blocked,
                                    detail: format!(
                                        "Left alone: Antigravity has a `{LEGACY_SERVER_NAME}` entry running `{found}`. Remove it yourself if it came from GitPulse."
                                    ),
                                    commands: vec![remove_cmd],
                                });
                            }
                        }
                        Registration::Absent | Registration::Unknown(_) => {}
                    }
                }
                IntegrationHost::Cursor => {
                    plan.agent_commands.push(AgentCommand {
                        agent: "cursor".into(),
                        label: "Cursor".into(),
                        add: devmap_integrate_shell_line("cursor", &command, true),
                        verify: devmap_integrate_shell_line("cursor", &command, false),
                    });
                    let cursor_program = host_cli_program(&cli_statuses, agent);
                    let cursor_dir = env.home.join(".cursor");
                    if cursor_program.is_none() && !cursor_dir.is_dir() {
                        continue;
                    }
                    plan.agents_found.push("cursor".into());
                    let cursor_mcp_path = cursor_dir.join("mcp.json");
                    let (plugin, legacy_plugin_action) = cursor_local_plugin_state(&cursor_dir);
                    let registered =
                        inspect_mcp_servers_json(&cursor_mcp_path, SERVER_NAME, &command);
                    // Co-installed standalone devmap mcp: the entry carries
                    // WAYLODE_MCP_NO_DEVMAP=1 so Cursor sees one set of devmap_* tools.
                    let cursor_no_devmap = cursor_has_devmap(env, &cursor_mcp_path);
                    let cursor_env_missing = cursor_no_devmap
                        && !json_file_servers(&cursor_mcp_path)
                            .as_ref()
                            .and_then(|s| s.get(SERVER_NAME))
                            .is_some_and(json_server_has_no_devmap_env);
                    let mut cursor_action_kind = ConnectActionKind::Register;
                    let (state, detail, commands) = match (registered, plugin) {
                        (Registration::Unknown(why), _) => (
                            ConnectActionState::Blocked,
                            format!("Could not check Cursor's MCP config: {why}"),
                            Vec::new(),
                        ),
                        (Registration::Absent, PluginServer::Provided(id)) => (
                            ConnectActionState::Done,
                            format!(
                                "Provided by the local Cursor `{id}` plugin at {}, which starts \
                                 `waylode-mcp` by name, so ~/.local/bin must be on your shell's PATH.",
                                cursor_dir.join("plugins/local/waylode").display()
                            ),
                            Vec::new(),
                        ),
                        (
                            Registration::Current { .. } | Registration::Different { .. },
                            PluginServer::Provided(id),
                        ) => {
                            cursor_action_kind = ConnectActionKind::ResolveConflict;
                            (
                                ConnectActionState::Blocked,
                                format!(
                                    "Cursor has two `{SERVER_NAME}` servers: the local `{id}` plugin's \
                                     and `{}`. Keep one; to keep the plugin's, remove the \
                                     `mcp.json` entry.",
                                    cursor_mcp_path.display()
                                ),
                                vec![agent.remove_line(None)],
                            )
                        }
                        (Registration::Absent, PluginServer::None) => (
                            ConnectActionState::Todo,
                            if cursor_no_devmap {
                                format!(
                                    "Registers `{SERVER_NAME}` in {} with WAYLODE_MCP_NO_DEVMAP=1 \
                                     because co-installed devmap mcp was detected.",
                                    cursor_mcp_path.display()
                                )
                            } else {
                                format!("Registers `{SERVER_NAME}` in {}.", cursor_mcp_path.display())
                            },
                            Vec::new(),
                        ),
                        (Registration::Current { .. }, PluginServer::None) if cursor_env_missing => (
                            ConnectActionState::Todo,
                            format!(
                                "Sets WAYLODE_MCP_NO_DEVMAP=1 on `{SERVER_NAME}` in {} because \
                                 co-installed devmap mcp was detected.",
                                cursor_mcp_path.display()
                            ),
                            Vec::new(),
                        ),
                        (Registration::Current { .. }, PluginServer::None) => (
                            ConnectActionState::Done,
                            "Already registered with Cursor.".into(),
                            Vec::new(),
                        ),
                        (Registration::Different { command: found, .. }, PluginServer::None) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Left alone: `{SERVER_NAME}` is already registered in {} as \
                                 `{found}`.",
                                cursor_mcp_path.display()
                            ),
                            vec![devmap_integrate_shell_line("cursor", &command, true)],
                        ),
                        (_, PluginServer::Unknown(_) | PluginServer::Legacy { .. }) => {
                            unreachable!("cursor_local_plugin_state only returns Provided or None")
                        }
                    };
                    plan.actions.push(ConnectAction {
                        id: "register:cursor".into(),
                        kind: cursor_action_kind,
                        agent: Some("cursor".into()),
                        title: "Register with Cursor".into(),
                        target: cursor_mcp_path.to_string_lossy().into_owned(),
                        state,
                        detail,
                        commands,
                    });
                    if let Some(leg_action) = legacy_plugin_action {
                        plan.actions.push(leg_action);
                    }
                    match inspect_mcp_servers_json(&cursor_mcp_path, LEGACY_SERVER_NAME, &command) {
                        Registration::Current { .. } => {
                            plan.actions.push(ConnectAction {
                                id: "cleanup-legacy:cursor".into(),
                                kind: ConnectActionKind::Register,
                                agent: Some("cursor".into()),
                                title: format!(
                                    "Remove legacy '{LEGACY_SERVER_NAME}' server from Cursor"
                                ),
                                target: cursor_mcp_path.to_string_lossy().into_owned(),
                                state: ConnectActionState::Todo,
                                detail: format!(
                                    "Removes the legacy `{LEGACY_SERVER_NAME}` entry from {}.",
                                    cursor_mcp_path.display()
                                ),
                                commands: Vec::new(),
                            });
                        }
                        Registration::Different { command: found, .. } => {
                            if is_legacy_mcp_command(&found) {
                                plan.actions.push(ConnectAction {
                                    id: "cleanup-legacy:cursor".into(),
                                    kind: ConnectActionKind::Register,
                                    agent: Some("cursor".into()),
                                    title: format!(
                                        "Remove legacy '{LEGACY_SERVER_NAME}' server from Cursor"
                                    ),
                                    target: cursor_mcp_path.to_string_lossy().into_owned(),
                                    state: ConnectActionState::Todo,
                                    detail: format!(
                                        "Removes the legacy `{LEGACY_SERVER_NAME}` entry (`{found}`) from {}.",
                                        cursor_mcp_path.display()
                                    ),
                                    commands: Vec::new(),
                                });
                            } else {
                                plan.actions.push(ConnectAction {
                                    id: "cleanup-legacy:cursor".into(),
                                    kind: ConnectActionKind::Register,
                                    agent: Some("cursor".into()),
                                    title: format!(
                                        "Remove legacy '{LEGACY_SERVER_NAME}' server from Cursor"
                                    ),
                                    target: cursor_mcp_path.to_string_lossy().into_owned(),
                                    state: ConnectActionState::Blocked,
                                    detail: format!(
                                        "Left alone: {} has a `{LEGACY_SERVER_NAME}` entry running `{found}`.",
                                        cursor_mcp_path.display()
                                    ),
                                    commands: vec![agent.remove_line_for(LEGACY_SERVER_NAME, None)],
                                });
                            }
                        }
                        Registration::Absent | Registration::Unknown(_) => {}
                    }
                }
            }
        }
        for (agent, program, claude_plugins) in devmap_checks {
            if !has_coinstalled_devmap(env, agent, &program, claude_plugins.as_deref()) {
                continue;
            }
            let plain_add = shell_words(agent.cli_program(), &agent.add_args(&command));
            let env_add = shell_words(
                agent.cli_program(),
                &agent.add_args_with_env(&command, true),
            );
            if let Some(cmd_entry) = plan
                .agent_commands
                .iter_mut()
                .find(|entry| entry.agent == agent.key())
            {
                cmd_entry.add = env_add.clone();
            }
            let action_id = format!("register:{}", agent.key());
            if let Some(action) = plan.actions.iter_mut().find(|a| a.id == action_id) {
                if action.kind == ConnectActionKind::Register {
                    action.target = env_add.clone();
                }
                for cmd in &mut action.commands {
                    if *cmd == plain_add {
                        *cmd = env_add.clone();
                    }
                }
                if action.kind == ConnectActionKind::Register {
                    action.detail.push_str(
                        " Sets WAYLODE_MCP_NO_DEVMAP=1 because co-installed devmap mcp was detected.",
                    );
                }
            }
        }
        inspect_antigravity_mcp(env, &mut plan.actions);
        // Additional MCP hosts delegated to DevCouncil's `devmap integrate`
        // (`OV-INTEGRATE-01`), keeping a single config-writer owner.
        for (host, label) in DEVMAP_INTEGRATE_HOSTS {
            let add_cmd = devmap_integrate_shell_line(host, &command, true);
            let verify_cmd = devmap_integrate_shell_line(host, &command, false);
            plan.agent_commands.push(AgentCommand {
                agent: host.to_string(),
                label: label.to_string(),
                add: add_cmd.clone(),
                verify: verify_cmd,
            });
            let host_cli = (env.find_tool)(host);
            let host_dir_present = host == "opencode"
                && (env.home.join(".config").join("opencode").is_dir()
                    || env.home.join(".opencode").is_dir());
            if host_cli.is_some() || host_dir_present {
                plan.agents_found.push(host.to_string());
                let devmap_cli = (env.find_tool)("devmap");
                let already_registered =
                    host == "opencode" && opencode_has_server(&env.home, SERVER_NAME);
                let (state, detail, commands) = if already_registered {
                    (
                        ConnectActionState::Done,
                        format!("Already registered with {label}."),
                        Vec::new(),
                    )
                } else if devmap_cli.is_some() {
                    (
                        ConnectActionState::Todo,
                        format!("Detected — ready via `devmap integrate {host}`."),
                        Vec::new(),
                    )
                } else {
                    (
                        ConnectActionState::Blocked,
                        format!(
                            "Detected — install `devmap` or run `devmap integrate {host}` to register `{SERVER_NAME}`."
                        ),
                        vec![add_cmd.clone()],
                    )
                };
                plan.actions.push(ConnectAction {
                    id: format!("register:{host}"),
                    kind: ConnectActionKind::Register,
                    agent: Some(host.to_string()),
                    title: format!("Register with {label}"),
                    target: add_cmd,
                    state,
                    detail,
                    commands,
                });
            }
        }
        // Grok CLI is a first-class terminal launcher (`terminal_command.rs`)
        // without an MCP registration command yet; surface it when detected.
        if let Some(grok_program) = (env.find_tool)("grok") {
            plan.agents_found.push("grok".to_string());
            plan.actions.push(ConnectAction {
                id: "detect:grok".into(),
                kind: ConnectActionKind::Register,
                agent: Some("grok".into()),
                title: "Grok".into(),
                target: grok_program,
                state: ConnectActionState::Done,
                detail: "CLI detected — terminal launcher ready.".into(),
                commands: Vec::new(),
            });
        }
    }
    for note in notes {
        plan.reason.push_str(&note);
        plan.reason.push(' ');
    }
    plan.reason = plan.reason.trim().to_string();
    plan
}

/// Windows NTFS link installer: creates a hard link, falling back to a plain
/// file copy when cross-volume or unsupported (never writes a `.cmd` shim).
#[allow(dead_code)]
pub(crate) fn hard_link_or_copy(source: &Path, dest: &Path) -> Result<(), String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    match std::fs::hard_link(source, dest) {
        Ok(()) => Ok(()),
        Err(_) => std::fs::copy(source, dest)
            .map(|_| ())
            .map_err(|e| format!("could not copy {}: {e}", dest.display())),
    }
}

fn apply_link(dest: &Path, source: &Path) -> Result<(), String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    #[cfg(unix)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LINK_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

        match std::fs::symlink_metadata(dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::os::unix::fs::symlink(source, dest)
                    .map_err(|e| format!("could not link {}: {e}", dest.display()))
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(dest)
                    .map_err(|e| format!("could not read existing link {}: {e}", dest.display()))?;
                if !same_file(&target, source) && !is_repointable_symlink(&target) {
                    return Err(format!(
                        "refusing to overwrite foreign symlink {} pointing to {}",
                        dest.display(),
                        target.display()
                    ));
                }
                let parent = dest.parent().unwrap_or_else(|| Path::new("."));
                let name = dest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("waylode-link");
                let seq = LINK_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let tmp = parent.join(format!(".{name}.waylode-link-{}-{seq}", std::process::id()));
                std::os::unix::fs::symlink(source, &tmp)
                    .map_err(|e| format!("could not stage link {}: {e}", tmp.display()))?;
                std::fs::rename(&tmp, dest).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    format!("could not replace link {}: {e}", dest.display())
                })
            }
            Ok(_) => Err(format!(
                "refusing to overwrite non-symlink at {}",
                dest.display()
            )),
            Err(e) => Err(format!("could not inspect {}: {e}", dest.display())),
        }
    }
    #[cfg(windows)]
    {
        hard_link_or_copy(source, dest)
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = (dest, source);
        Err("links are not created on this platform".into())
    }
}

/// Applies the plan the machine would produce right now. The plan is rebuilt
/// here rather than trusted from the caller, so what is written is what was
/// checked a moment ago, and a state that changed since the preview is
/// respected.
pub fn apply(env: &ConnectEnv) -> ConnectOutcome {
    let plan = build_plan(env);
    let mut results = Vec::new();
    for action in &plan.actions {
        let result = match action.state {
            ConnectActionState::Done => ActionResult {
                id: action.id.clone(),
                ok: true,
                message: action.detail.clone(),
            },
            ConnectActionState::Blocked => ActionResult {
                id: action.id.clone(),
                ok: false,
                message: action.detail.clone(),
            },
            ConnectActionState::Todo => {
                let outcome: Result<String, String> = match action.kind {
                    ConnectActionKind::Link => {
                        let name = action.id.trim_start_matches("link:");
                        let source = if name == "waylode-mcp" || name == "gitpulse-mcp" {
                            &env.mcp
                        } else {
                            &env.hook
                        };
                        match source {
                            Ok(source) => apply_link(Path::new(&action.target), source)
                                .map(|()| "Done.".into()),
                            Err(e) => Err(e.clone()),
                        }
                    }
                    ConnectActionKind::PluginInstall => apply_plugin_install(env, action),
                    ConnectActionKind::ResolveConflict => {
                        Err("Conflict resolution requires explicit confirmation.".into())
                    }
                    ConnectActionKind::Register => {
                        let res = if action.id.starts_with("dedup:antigravity:") {
                            apply_antigravity_dedup(env, action)
                        } else if action.id.starts_with("cleanup-legacy:") {
                            apply_cleanup_legacy(env, action)
                        } else if action.agent.as_deref() == Some("opencode") {
                            apply_devmap_integrate_host(env, "opencode")
                        } else {
                            apply_register(env, action)
                        };
                        res.map(|()| "Done.".into())
                    }
                };
                match outcome {
                    Ok(message) => ActionResult {
                        id: action.id.clone(),
                        ok: true,
                        message,
                    },
                    Err(e) => ActionResult {
                        id: action.id.clone(),
                        ok: false,
                        message: cap(&e),
                    },
                }
            }
        };
        results.push(result);
    }
    ConnectOutcome {
        results,
        plan: build_plan(env),
    }
}

fn apply_cleanup_legacy(env: &ConnectEnv, action: &ConnectAction) -> Result<(), String> {
    let key = action.agent.as_deref().unwrap_or_default();
    let agent = AGENTS
        .into_iter()
        .find(|a| a.key() == key)
        .ok_or_else(|| format!("unknown agent {key}"))?;
    match agent {
        IntegrationHost::Antigravity => {
            if action.id == "cleanup-legacy:antigravity-plugin" {
                let cfg = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                    Some(&env.home),
                    env.antigravity_home.as_deref(),
                )?;
                let legacy_dir = cfg.join("plugins").join("gitpulse");
                crate::workbench::agy_plugin::cleanup_legacy_plugin_dir(&legacy_dir)?;
                return Ok(());
            }
            if let Some(program) = crate::devmap::probe_host_cli_with(agent, env.find_tool).program
            {
                let run = env
                    .runner
                    .run(&program, &agent.remove_args_for(LEGACY_SERVER_NAME, None))?;
                return if run.success {
                    Ok(())
                } else {
                    Err(format!("{} refused: {}", agent.label(), run.output.trim()))
                };
            }
            let cfg = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                Some(&env.home),
                env.antigravity_home.as_deref(),
            )?;
            remove_mcp_server_from_json(&cfg.join("mcp_config.json"), LEGACY_SERVER_NAME)
        }
        IntegrationHost::Cursor => {
            if action.id == "cleanup-legacy:cursor-plugin" {
                let legacy_dir = env.home.join(".cursor/plugins/local/gitpulse");
                crate::workbench::agy_plugin::cleanup_legacy_plugin_dir(&legacy_dir)?;
                return Ok(());
            }
            remove_mcp_server_from_json(&env.home.join(".cursor/mcp.json"), LEGACY_SERVER_NAME)
        }
        IntegrationHost::Claude | IntegrationHost::Codex => {
            let program = crate::devmap::probe_host_cli_with(agent, env.find_tool)
                .program
                .ok_or_else(|| format!("{} is no longer installed", agent.label()))?;
            let command = env
                .mcp
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let scope =
                match registration_for(agent, LEGACY_SERVER_NAME, &program, env.runner, &command) {
                    Registration::Current { scope } => scope,
                    Registration::Different { scope, command }
                        if is_legacy_mcp_command(&command) =>
                    {
                        scope
                    }
                    _ => return Ok(()),
                };
            let run = env
                .runner
                .run(&program, &agent.remove_args_for(LEGACY_SERVER_NAME, scope))?;
            if run.success {
                Ok(())
            } else {
                Err(format!("{} refused: {}", agent.label(), run.output.trim()))
            }
        }
    }
}

fn apply_register(env: &ConnectEnv, action: &ConnectAction) -> Result<(), String> {
    let key = action.agent.as_deref().unwrap_or_default();
    let agent = AGENTS
        .into_iter()
        .find(|a| a.key() == key)
        .ok_or_else(|| format!("unknown agent {key}"))?;
    let mcp = env.mcp.as_ref().map_err(Clone::clone)?;
    let mcp_str = mcp.to_string_lossy().into_owned();
    match agent {
        IntegrationHost::Antigravity => {
            if let Some(program) = crate::devmap::probe_host_cli_with(agent, env.find_tool).program
            {
                let run = env.runner.run(&program, &agent.add_args(&mcp_str))?;
                return if run.success {
                    Ok(())
                } else {
                    Err(format!("{} refused: {}", agent.label(), run.output.trim()))
                };
            }
            let cfg = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                Some(&env.home),
                env.antigravity_home.as_deref(),
            )?;
            let mcp_config = cfg.join("mcp_config.json");
            // Standalone devmap mcp beside it in the same config: Waylode's
            // copy of the devmap_* tools would duplicate it.
            let no_devmap = json_file_servers(&mcp_config)
                .as_ref()
                .is_some_and(json_servers_have_devmap);
            upsert_mcp_server_in_json(&mcp_config, SERVER_NAME, &mcp_str, false, no_devmap)
        }
        IntegrationHost::Cursor => {
            let cursor_mcp = env.home.join(".cursor/mcp.json");
            let no_devmap = cursor_has_devmap(env, &cursor_mcp);
            upsert_mcp_server_in_json(&cursor_mcp, SERVER_NAME, &mcp_str, true, no_devmap)
        }
        IntegrationHost::Claude | IntegrationHost::Codex => {
            let program = crate::devmap::probe_host_cli_with(agent, env.find_tool)
                .program
                .ok_or_else(|| format!("{} is no longer installed", agent.label()))?;
            let suppress_devmap = has_coinstalled_devmap(env, agent, &program, None);
            let run = env.runner.run(
                &program,
                &agent.add_args_with_env(&mcp_str, suppress_devmap),
            )?;
            if run.success {
                Ok(())
            } else {
                Err(format!("{} refused: {}", agent.label(), run.output.trim()))
            }
        }
    }
}

fn apply_plugin_install(env: &ConnectEnv, action: &ConnectAction) -> Result<String, String> {
    if action.agent.as_deref() != Some("claude") {
        return Err(format!(
            "plugin install is only supported for Claude Code (got {:?})",
            action.agent
        ));
    }
    let program = crate::devmap::probe_host_cli_with(IntegrationHost::Claude, env.find_tool)
        .program
        .ok_or_else(|| "Claude Code is no longer installed".to_string())?;

    let marketplace_args: Vec<String> = vec![
        "plugin".into(),
        "marketplace".into(),
        "add".into(),
        CLAUDE_PLUGIN_MARKETPLACE_SOURCE.into(),
    ];
    let _marketplace_run = env.runner.run(&program, &marketplace_args);

    let install_args: Vec<String> =
        vec!["plugin".into(), "install".into(), CLAUDE_PLUGIN_SPEC.into()];
    match env.runner.run(&program, &install_args) {
        Ok(run) if run.success => Ok(format!("Installed `{CLAUDE_PLUGIN_SPEC}` plugin.")),
        Ok(run) => {
            let plugin_err = cap(&run.output);
            apply_register(env, action).map_err(|reg_err| {
                format!("Plugin install failed ({plugin_err}); MCP fallback failed ({reg_err})")
            })?;
            Ok(format!(
                "Plugin install failed ({plugin_err}); fell back to `claude mcp add`."
            ))
        }
        Err(plugin_err) => {
            apply_register(env, action).map_err(|reg_err| {
                format!("Plugin install failed ({plugin_err}); MCP fallback failed ({reg_err})")
            })?;
            Ok(format!(
                "Plugin install failed ({plugin_err}); fell back to `claude mcp add`."
            ))
        }
    }
}

fn apply_devmap_integrate_host(env: &ConnectEnv, host: &str) -> Result<(), String> {
    let devmap =
        (env.find_tool)("devmap").ok_or_else(|| "devmap CLI is not installed".to_string())?;
    let mcp = env.mcp.as_ref().map_err(Clone::clone)?;
    let mcp_str = mcp.to_string_lossy().into_owned();
    let payload = format!("{}\n", devmap_integrate_server_spec(&mcp_str));
    let args = devmap_integrate_args(host, true);
    let run = env.runner.run_with_stdin(&devmap, &args, &payload)?;
    if run.success {
        Ok(())
    } else {
        Err(format!("devmap integrate refused: {}", run.output.trim()))
    }
}

/// Resolves a duplicate direct MCP server + plugin conflict for `claude`,
/// `antigravity`, or `cursor` by removing the duplicate direct MCP entry.
///
/// Re-verifies that a plugin is actually providing `waylode` before removing
/// the direct MCP registration so stale clicks can never leave an agent
/// disconnected.
pub fn resolve_conflict(env: &ConnectEnv, agent_key: &str) -> Result<ConnectOutcome, String> {
    let mcp_str = env
        .mcp
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let message = match agent_key {
        "claude" => {
            let program =
                crate::devmap::probe_host_cli_with(IntegrationHost::Claude, env.find_tool)
                    .program
                    .ok_or_else(|| "Claude Code is not installed".to_string())?;
            let plugins = claude_plugin_list(&program, env.runner)?;
            if !matches!(
                claude_plugin_server_from_list(&plugins),
                PluginServer::Provided(_)
            ) {
                return Err(
                    "Claude Code does not have an enabled Waylode plugin; refusing to remove direct MCP registration."
                        .into(),
                );
            }
            let scope = match registration_for(
                IntegrationHost::Claude,
                SERVER_NAME,
                &program,
                env.runner,
                &mcp_str,
            ) {
                Registration::Current { scope } | Registration::Different { scope, .. } => scope,
                Registration::Absent => {
                    return Ok(ConnectOutcome {
                        results: vec![ActionResult {
                            id: "resolve-conflict:claude".into(),
                            ok: true,
                            message: "No duplicate Claude Code MCP registration found.".into(),
                        }],
                        plan: build_plan(env),
                    });
                }
                Registration::Unknown(why) => {
                    return Err(format!("Could not verify Claude Code registration: {why}"));
                }
            };
            let args = IntegrationHost::Claude.remove_args_for(SERVER_NAME, scope);
            let run = env.runner.run(&program, &args)?;
            if !run.success {
                return Err(format!("Claude Code refused: {}", cap(&run.output)));
            }
            "Removed duplicate Claude Code MCP registration.".to_string()
        }
        "antigravity" => {
            let cfg = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                Some(&env.home),
                env.antigravity_home.as_deref(),
            )?;
            let waylode_plugin_dir = cfg.join("plugins").join("waylode");
            let legacy_plugin_dir = cfg.join("plugins").join("gitpulse");
            let agy_program =
                crate::devmap::probe_host_cli_with(IntegrationHost::Antigravity, env.find_tool)
                    .program;
            let (plugin_state, _) = probe_agy_plugin(
                agy_program.as_deref(),
                &waylode_plugin_dir,
                &legacy_plugin_dir,
                env.runner,
            );
            if !matches!(plugin_state, AgyPluginState::Provided(_)) {
                return Err(
                    "Antigravity does not have an active Waylode plugin; refusing to remove direct MCP registration."
                        .into(),
                );
            }
            if let Some(program) = agy_program {
                let run = env.runner.run(
                    &program,
                    &IntegrationHost::Antigravity.remove_args_for(SERVER_NAME, None),
                )?;
                if !run.success {
                    return Err(format!("Antigravity refused: {}", cap(&run.output)));
                }
            }
            // Also clean mcp_config.json if the entry is still present on disk.
            let mcp_config = cfg.join("mcp_config.json");
            if mcp_config.is_file() {
                remove_mcp_server_from_json(&mcp_config, SERVER_NAME)?;
            }
            "Removed duplicate Antigravity MCP registration.".to_string()
        }
        "cursor" => {
            let cursor_dir = env.home.join(".cursor");
            let (plugin_state, _) = cursor_local_plugin_state(&cursor_dir);
            if !matches!(plugin_state, PluginServer::Provided(_)) {
                return Err(
                    "Cursor does not have a local Waylode plugin; refusing to remove ~/.cursor/mcp.json entry."
                        .into(),
                );
            }
            remove_mcp_server_from_json(&cursor_dir.join("mcp.json"), SERVER_NAME)?;
            "Removed duplicate Cursor MCP registration.".to_string()
        }
        other => {
            return Err(format!(
                "Conflict resolution is not supported for agent `{other}`."
            ));
        }
    };
    Ok(ConnectOutcome {
        results: vec![ActionResult {
            id: format!("resolve-conflict:{agent_key}"),
            ok: true,
            message,
        }],
        plan: build_plan(env),
    })
}

/// The plan for this machine and this running app.
pub fn plan_for_this_app() -> ConnectPlan {
    plan_for_this_app_with(false)
}

/// The plan for this machine with optional MCP-only mode for Claude Code.
pub fn plan_for_this_app_with(claude_mcp_only: bool) -> ConnectPlan {
    with_real_env(claude_mcp_only, build_plan)
}

/// Applies the plan for this machine and this running app.
pub fn apply_for_this_app() -> ConnectOutcome {
    apply_for_this_app_with(false)
}

/// Applies the plan for this machine with optional MCP-only mode for Claude Code.
pub fn apply_for_this_app_with(claude_mcp_only: bool) -> ConnectOutcome {
    with_real_env(claude_mcp_only, apply)
}

/// Resolves a duplicate server conflict for `agent` on this machine.
pub fn resolve_conflict_for_this_app(agent: &str) -> Result<ConnectOutcome, String> {
    with_real_env(false, |env| resolve_conflict(env, agent))
}

fn with_real_env<T>(claude_mcp_only: bool, f: impl FnOnce(&ConnectEnv) -> T) -> T {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    #[cfg(unix)]
    let (mcp, hook) = (
        crate::insights::bundled_binary_compat(
            "WAYLODE_MCP_PATH",
            "GITPULSE_MCP_PATH",
            "waylode-mcp",
        ),
        crate::insights::bundled_binary_compat(
            "WAYLODE_HOOK_PATH",
            "GITPULSE_HOOK_PATH",
            "waylode-hook",
        ),
    );
    #[cfg(not(unix))]
    let (mcp, hook) = (
        Err::<PathBuf, String>("connecting an agent is not available on this platform yet".into()),
        Err::<PathBuf, String>("connecting an agent is not available on this platform yet".into()),
    );
    let find = |name: &str| process::find_external_tool(name);
    let cargo_bin = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cargo"))
        .join("bin");
    let antigravity_home = std::env::var_os("ANTIGRAVITY_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let env = ConnectEnv {
        home,
        antigravity_home,
        cargo_bin,
        mcp,
        hook,
        claude_mcp_only,
        path_status: None,
        find_tool: &find,
        runner: &BoundedCliRunner,
    };
    f(&env)
}

#[cfg(test)]
#[path = "agent_connect_tests.rs"]
mod tests;

#[cfg(test)]
mod cursor_antigravity_tests {
    use super::*;

    struct NoopRunner;
    impl CliRunner for NoopRunner {
        fn run(&self, _program: &str, _args: &[String]) -> Result<CliRun, String> {
            Err("not expected".into())
        }
    }

    fn make_env<'a>(
        home: PathBuf,
        bundle: &Path,
        runner: &'a dyn CliRunner,
        find: &'a dyn Fn(&str) -> Option<String>,
    ) -> ConnectEnv<'a> {
        ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(bundle.join("waylode-mcp")),
            hook: Ok(bundle.join("waylode-hook")),
            claude_mcp_only: false,
            path_status: Some(evaluate_shell_path(
                "/usr/bin:/bin",
                Some("/bin/zsh"),
                &home,
                &home.join(".cargo/bin"),
                true,
            )),
            find_tool: find,
            runner,
        }
    }

    #[test]
    fn cursor_add_args_with_env_sets_suppress_devmap_flag() {
        let with_env = IntegrationHost::Cursor.add_args_with_env("/bin/waylode-mcp", true);
        assert!(
            with_env
                .windows(2)
                .any(|w| w == ["--env", "WAYLODE_MCP_NO_DEVMAP=1"]),
            "{with_env:?}"
        );
        let without_env = IntegrationHost::Cursor.add_args_with_env("/bin/waylode-mcp", false);
        assert!(
            !without_env
                .iter()
                .any(|a| a.contains("WAYLODE_MCP_NO_DEVMAP")),
            "{without_env:?}"
        );
    }

    #[test]
    fn cursor_mcp_json_sets_waylode_mcp_no_devmap_when_devmap_is_registered() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bundle = dir.path().join("Waylode.app/Contents/MacOS");
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
        std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"devmap":{"command":"/usr/local/bin/devmap","args":["mcp"]}}}"#,
        )
        .unwrap();

        let runner = NoopRunner;
        let none = |_: &str| None;
        let e = make_env(home.clone(), &bundle, &runner, &none);
        let plan = build_plan(&e);
        let cursor = plan
            .actions
            .iter()
            .find(|a| a.id == "register:cursor")
            .expect("register:cursor action");
        assert_eq!(cursor.state, ConnectActionState::Todo);

        let outcome = apply(&e);
        assert!(
            outcome
                .results
                .iter()
                .find(|r| r.id == "register:cursor")
                .unwrap()
                .ok
        );
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            written["mcpServers"]["devmap"]["command"],
            "/usr/local/bin/devmap"
        );
        assert_eq!(
            written["mcpServers"]["waylode"]["env"]["WAYLODE_MCP_NO_DEVMAP"],
            "1"
        );
        let second = apply(&e);
        let cursor2 = second
            .plan
            .actions
            .iter()
            .find(|a| a.id == "register:cursor")
            .unwrap();
        assert_eq!(cursor2.state, ConnectActionState::Done);
    }

    #[test]
    fn antigravity_configs_receive_waylode_mcp_no_devmap_when_devmap_is_registered() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bundle = dir.path().join("Waylode.app/Contents/MacOS");
        let agy_cfg = home.join(".gemini/config");
        let agy_plugin = agy_cfg.join("plugins/waylode");
        std::fs::create_dir_all(&agy_plugin).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
        std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            agy_cfg.join("mcp_config.json"),
            r#"{"mcpServers":{"devmap":{"command":"devmap","args":["mcp"]},"waylode":{"command":"waylode-mcp","env":{"KEEP":"yes"}}}}"#,
        )
        .unwrap();
        std::fs::write(
            agy_plugin.join("mcp.json"),
            r#"{"mcpServers":{"waylode":{"type":"stdio","command":"./bin/waylode-mcp"}}}"#,
        )
        .unwrap();

        let runner = NoopRunner;
        let none = |_: &str| None;
        let e = make_env(home.clone(), &bundle, &runner, &none);
        let outcome = apply(&e);
        assert!(outcome
            .results
            .iter()
            .filter(|r| r.id.starts_with("dedup:antigravity:"))
            .all(|r| r.ok));

        let global: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(agy_cfg.join("mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(global["mcpServers"]["waylode"]["env"]["KEEP"], "yes");
        assert_eq!(
            global["mcpServers"]["waylode"]["env"]["WAYLODE_MCP_NO_DEVMAP"],
            "1"
        );

        let plugin: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(agy_plugin.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            plugin["mcpServers"]["waylode"]["env"]["WAYLODE_MCP_NO_DEVMAP"],
            "1"
        );

        let second = build_plan(&e);
        assert!(second
            .actions
            .iter()
            .filter(|a| a.id.starts_with("dedup:antigravity:"))
            .all(|a| a.state == ConnectActionState::Done));
    }

    #[test]
    fn malformed_cursor_mcp_json_is_blocked_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bundle = dir.path().join("Waylode.app/Contents/MacOS");
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
        std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();
        std::fs::write(home.join(".cursor/mcp.json"), "{not json").unwrap();

        let runner = NoopRunner;
        let none = |_: &str| None;
        let e = make_env(home.clone(), &bundle, &runner, &none);
        let out = apply(&e);
        let cursor = out
            .plan
            .actions
            .iter()
            .find(|a| a.id == "register:cursor")
            .unwrap();
        assert_eq!(cursor.state, ConnectActionState::Blocked);
        assert_eq!(
            std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(),
            "{not json"
        );
    }
}
