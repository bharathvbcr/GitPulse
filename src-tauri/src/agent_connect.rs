// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Connect installed coding agents (Claude Code, Codex, Antigravity, Cursor)
//! to the Waylode MCP server.
//!
//! A DMG / installer ships `waylode-mcp` and `waylode-hook` inside the app
//! bundle and puts neither on `PATH`, so an agent cannot start them. This module
//! builds a PLAN (no side effects) and applies it only when the caller asks:
//!
//! 1. symlink (or on Windows, hard-link / copy) both binaries plus legacy
//!    `gitpulse-mcp` / `gitpulse-hook` compat links into `~/.local/bin` (never
//!    overwriting a link that points somewhere else, or a regular file other
//!    than a copy it installed itself; idempotent when correct);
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
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub mod host_guards;

pub use host_guards::{HostGuard, HostGuardInputs, HostGuardState};

/// The name the server is registered under, matching what updated setups use.
pub const SERVER_NAME: &str = "waylode";
/// Legacy server name from earlier GitPulse installs, detected and cleaned on connect.
pub const LEGACY_SERVER_NAME: &str = "gitpulse";
/// Bare command name written to agent configs in [`CommandMode::Portable`].
pub const BARE_MCP_COMMAND: &str = "waylode-mcp";

/// How agent MCP and hook configs invoke Waylode binaries.
///
/// `Portable` (default) writes bare `waylode-mcp` / `waylode-hook` backed by
/// verified `~/.local/bin` symlinks and a `PATH` probe so synced dotfiles and
/// ephemeral VMs work across hosts without path rewrites. `Absolute` embeds
/// the host's full binary path as an explicit opt-in fallback.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommandMode {
    #[default]
    Portable,
    Absolute,
}

/// Outcome of probing whether `~/.local/bin` is reachable on `PATH` without
/// being shadowed by an earlier binary (for example `~/.cargo/bin`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PathProbeStatus {
    Ok,
    Missing,
    Shadowed,
}

/// Structured result of probing `~/.local/bin` on `PATH` before writing
/// portable bare commands.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PathProbeResult {
    pub status: PathProbeStatus,
    pub local_bin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
    pub detail: String,
    pub remediation_commands: Vec<String>,
}

/// Options shared between the desktop IPC commands and the headless
/// `waylode-hook install` CLI so both surfaces execute the same plan/apply code.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ConnectOptions {
    pub command_mode: CommandMode,
    pub allow_missing_path: bool,
    pub agents: Option<Vec<String>>,
    pub claude_config_dirs: Option<Vec<String>>,
    pub all_claude_profiles: bool,
    /// Opt-in flag to include offline plugin bundle steps from [`crate::plugin_bundle`].
    /// Defaults to `false` so headless `waylode-hook install` callers retain existing behavior.
    pub include_plugins: bool,
    /// Optional plugin operation when `include_plugins` is `true` (defaults to `Install`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_operation: Option<crate::plugin_bundle::PluginOperation>,
}

const CLI_DEADLINE: Duration = Duration::from_secs(30);
const CLI_OUTPUT_CAP: usize = 64 * 1024;
const MESSAGE_CAP: usize = 600;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectActionKind {
    Link,
    Register,
    Plugin,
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
    /// Explicit `CLAUDE_CONFIG_DIR` profile directory this action targets, when
    /// running against a named Claude Code profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_config_dir: Option<String>,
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

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ConnectPlan {
    /// False when nothing can be offered (no bundled binary was found).
    pub available: bool,
    pub reason: String,
    pub mcp_path: String,
    pub hook_path: String,
    /// Agent CLIs found on this machine, by key.
    pub agents_found: Vec<String>,
    /// Registration and verification lines for every supported agent, found
    /// on this machine or not. Empty when the server binary was not found.
    pub agent_commands: Vec<AgentCommand>,
    pub actions: Vec<ConnectAction>,
    pub command_mode: CommandMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_probe: Option<PathProbeResult>,
    /// Canonical OS-aware setup prompt computed by Rust for pasting into an
    /// external coding agent.
    pub setup_prompt: String,
    /// Which agents have Waylode's command check, as found on disk. Empty on
    /// an uninstall plan and when no home directory was found.
    pub host_guards: Vec<HostGuard>,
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
    /// Runs an agent CLI with additional environment variables (for example
    /// `CLAUDE_CONFIG_DIR` when targeting a specific Claude Code profile).
    fn run_with_env(
        &self,
        program: &str,
        args: &[String],
        env_overrides: &[(&str, &OsStr)],
    ) -> Result<CliRun, String> {
        let _ = env_overrides;
        self.run(program, args)
    }
}

/// The real runner: bounded by a deadline and an output cap.
pub struct BoundedCliRunner;

impl CliRunner for BoundedCliRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
        self.run_with_env(program, args, &[])
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[String],
        env_overrides: &[(&str, &OsStr)],
    ) -> Result<CliRun, String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        for (key, val) in env_overrides {
            cmd.env(key, val);
        }
        // Run outside any repository, so a project-scoped `.mcp.json` in the
        // app's working directory cannot change what `mcp get` reports.
        cmd.current_dir(std::env::temp_dir());
        let run = process::run_bounded_capped(cmd, program, CLI_DEADLINE, None, CLI_OUTPUT_CAP)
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
    pub find_tool: &'a dyn Fn(&str) -> Option<String>,
    pub runner: &'a dyn CliRunner,
    /// Portable bare commands (default) vs absolute host paths (opt-in).
    pub command_mode: CommandMode,
    /// `PATH` environment value to probe for `~/.local/bin` reachability.
    pub path_env: Option<OsString>,
    /// Bypass `PathProbeStatus` gating in `Portable` mode when explicitly requested.
    pub allow_missing_path: bool,
    /// Optional subset of agents to plan/apply (`None` means all supported agents).
    pub agents_filter: Option<Vec<IntegrationHost>>,
    /// Claude Code config directories to target. Empty means the single default
    /// profile (no `CLAUDE_CONFIG_DIR` override).
    pub claude_profiles: Vec<Option<PathBuf>>,
    /// Include offline plugin bundle steps delegated to [`crate::plugin_bundle`].
    pub include_plugins: bool,
    /// Operation passed to [`crate::plugin_bundle`] when `include_plugins` is true.
    pub plugin_operation: Option<crate::plugin_bundle::PluginOperation>,
    /// What [`host_guards`] and the Cursor plugin writer need besides `home`.
    pub guards: HostGuardInputs,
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

pub(crate) fn shell_quote(arg: &str) -> String {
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

pub(crate) fn cap(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MESSAGE_CAP {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MESSAGE_CAP).collect();
    cut.push('…');
    cut
}

/// Why a link can be in place and still not be found. The app cannot read the
/// PATH of the shell an agent starts from (a GUI app's own PATH differs), so
/// it says what depends on it instead of guessing.
const PATH_NOTE: &str = "Portable MCP and Claude Code hook entries invoke waylode-mcp and \
     waylode-hook by name, so ~/.local/bin must be on your shell's PATH (or opt into \
     --path-mode absolute).";

/// Shell lines the user can add to their own profile to put `~/.local/bin` on
/// `PATH`. Waylode never edits `.zshrc`, `.bashrc`, or other shell profiles
/// automatically.
pub fn path_remediation_commands(local_bin: &Path) -> Vec<String> {
    let dir = local_bin.display();
    vec![
        format!("export PATH=\"{dir}:$PATH\""),
        format!("echo 'export PATH=\"{dir}:$PATH\"' >> ~/.zshrc"),
        format!("echo 'export PATH=\"{dir}:$PATH\"' >> ~/.bashrc"),
    ]
}

/// Probes whether `~/.local/bin` is present on `path_env` and not shadowed by
/// an earlier directory (such as `~/.cargo/bin`) containing a different
/// `waylode-mcp` or `waylode-hook` binary.
pub fn probe_local_bin_path(
    home: &Path,
    path_env: Option<&OsStr>,
    cargo_bin: &Path,
    mcp_source: Option<&Path>,
    hook_source: Option<&Path>,
) -> PathProbeResult {
    let local_bin = home.join(".local").join("bin");
    let local_bin_str = local_bin.to_string_lossy().into_owned();
    let mut found_local_bin = false;
    let mut shadowed_by: Option<PathBuf> = None;

    if let Some(raw_path) = path_env {
        for entry in std::env::split_paths(raw_path) {
            if entry.as_os_str().is_empty() {
                continue;
            }
            if entry == local_bin || same_file(&entry, &local_bin) {
                found_local_bin = true;
                break;
            }
            if shadowed_by.is_none() {
                for (bin_name, expected_source) in
                    [("waylode-mcp", mcp_source), ("waylode-hook", hook_source)]
                {
                    let candidate = entry.join(link_dest_name(bin_name));
                    if std::fs::symlink_metadata(&candidate).is_ok() {
                        let matches_source =
                            expected_source.is_some_and(|src| same_file(&candidate, src));
                        if !matches_source {
                            shadowed_by = Some(candidate);
                            break;
                        }
                    }
                }
            }
        }
    }

    if !found_local_bin {
        let mut remediation = path_remediation_commands(&local_bin);
        remediation.push("waylode-hook install --with-mcp --path-mode absolute".into());
        return PathProbeResult {
            status: PathProbeStatus::Missing,
            local_bin: local_bin_str.clone(),
            shadowed_by: None,
            detail: format!(
                "{local_bin_str} is not on PATH, so portable `waylode-mcp` / `waylode-hook` \
                 commands would fail to launch. Add {local_bin_str} to PATH or opt into \
                 `--path-mode absolute`."
            ),
            remediation_commands: remediation,
        };
    }

    if let Some(shadow) = shadowed_by {
        let shadow_str = shadow.to_string_lossy().into_owned();
        let mut remediation = Vec::new();
        if shadow
            .parent()
            .is_some_and(|p| p == cargo_bin || same_file(p, cargo_bin))
        {
            remediation.push("cargo uninstall waylode".into());
        }
        remediation.push(format!("export PATH=\"{local_bin_str}:$PATH\""));
        remediation.push("waylode-hook install --with-mcp --path-mode absolute".into());
        return PathProbeResult {
            status: PathProbeStatus::Shadowed,
            local_bin: local_bin_str.clone(),
            shadowed_by: Some(shadow_str.clone()),
            detail: format!(
                "{local_bin_str} is shadowed on PATH by {shadow_str}. Remove the shadowing \
                 copy, put {local_bin_str} earlier on PATH, or opt into `--path-mode absolute`."
            ),
            remediation_commands: remediation,
        };
    }

    PathProbeResult {
        status: PathProbeStatus::Ok,
        local_bin: local_bin_str.clone(),
        shadowed_by: None,
        detail: format!("{local_bin_str} is on PATH and unshadowed."),
        remediation_commands: Vec::new(),
    }
}

fn is_bare_waylode_mcp(command: &str) -> bool {
    matches!(command.trim(), "waylode-mcp" | "waylode-mcp.exe")
}

fn claude_env_overrides(profile: Option<&Path>) -> Vec<(&'static str, &OsStr)> {
    profile
        .map(|dir| vec![("CLAUDE_CONFIG_DIR", dir.as_os_str())])
        .unwrap_or_default()
}

fn run_for_profile(
    runner: &dyn CliRunner,
    program: &str,
    args: &[String],
    profile: Option<&Path>,
) -> Result<CliRun, String> {
    let envs = claude_env_overrides(profile);
    if envs.is_empty() {
        runner.run(program, args)
    } else {
        runner.run_with_env(program, args, &envs)
    }
}

fn shell_command_for_profile(profile: Option<&Path>, program: &str, args: &[String]) -> String {
    let base = shell_words(program, args);
    match profile {
        Some(dir) => format!(
            "CLAUDE_CONFIG_DIR={} {base}",
            shell_quote(&dir.to_string_lossy())
        ),
        None => base,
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

pub(crate) fn link_path(home: &Path, name: &str) -> PathBuf {
    home.join(".local").join("bin").join(link_dest_name(name))
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// Whether starting `installed` starts the program at `source`.
///
/// On Unix [`apply_link`] leaves a symbolic link, which resolves to the source. On
/// Windows it leaves a hard link or a copy, which resolves to itself, so there the
/// file is compared: the same file under another name, or the same bytes.
fn same_program(installed: &Path, source: &Path) -> bool {
    #[cfg(windows)]
    if same_installed_file(installed, source).unwrap_or(false) {
        return true;
    }
    same_file(installed, source)
}

#[cfg(windows)]
fn same_installed_file(installed: &Path, source: &Path) -> std::io::Result<bool> {
    use crate::fs_entry::windows_file_identity;
    if !std::fs::symlink_metadata(installed)?.is_file() {
        return Ok(false);
    }
    let (left, right) = (
        std::fs::File::open(installed)?,
        std::fs::File::open(source)?,
    );
    if windows_file_identity(&left)? == windows_file_identity(&right)? {
        return Ok(true);
    }
    Ok(left.metadata()?.len() == right.metadata()?.len()
        && std::fs::read(installed)? == std::fs::read(source)?)
}

/// The receipt [`install_copy`] leaves beside a binary: the SHA-256 of what it
/// installed. A file that still matches is Connect's own, so a later release may
/// replace it; anything else at that path is the person's.
#[cfg(any(windows, test))]
fn copy_receipt_path(dest: &Path) -> PathBuf {
    let mut path = dest.as_os_str().to_os_string();
    path.push(".waylode-receipt");
    PathBuf::from(path)
}

/// The digest of a regular file, or `None` for a link, a directory, nothing, or
/// a file that cannot be read.
#[cfg(any(windows, test))]
fn regular_file_digest(path: &Path) -> Option<String> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    crate::tool_install::release::file_sha256_hex(path).ok()
}

/// Whether the file at `dest` is, unchanged, the one Connect installed there.
#[cfg(any(windows, test))]
fn is_own_copy(dest: &Path) -> bool {
    let receipt = copy_receipt_path(dest);
    // A receipt is one digest; do not read whatever else has that name.
    if !std::fs::symlink_metadata(&receipt).is_ok_and(|m| m.is_file() && m.len() <= 256) {
        return false;
    }
    std::fs::read_to_string(&receipt)
        .is_ok_and(|recorded| regular_file_digest(dest).is_some_and(|now| now == recorded.trim()))
}

/// Records the file at `dest` as the one Connect installed.
#[cfg(any(windows, test))]
fn record_own_copy(dest: &Path) -> Result<(), String> {
    let digest =
        regular_file_digest(dest).ok_or_else(|| format!("could not read {}", dest.display()))?;
    let receipt = copy_receipt_path(dest);
    std::fs::write(&receipt, digest)
        .map_err(|e| format!("could not write {}: {e}", receipt.display()))
}

/// What a regular file at `dest` that is not this app's binary is: an older copy
/// Connect may replace, or a file to leave alone.
#[cfg(any(windows, test))]
fn inspect_other_copy(dest: &Path, source: &Path) -> (ConnectActionState, String) {
    if is_own_copy(dest) {
        return (
            ConnectActionState::Todo,
            format!(
                "Replaces the copy an earlier Waylode installed with {}. {PATH_NOTE}",
                source.display()
            ),
        );
    }
    (
        ConnectActionState::Blocked,
        "Left alone: Waylode has no record of installing this file. If it is an older copy of \
         Waylode, delete it and connect again."
            .into(),
    )
}

/// What a link at `dest` to `source` is now, without touching anything, plus
/// the line that would repoint a link Connect leaves alone.
pub(crate) fn inspect_link(
    dest: &Path,
    source: &Path,
) -> (ConnectActionState, String, Vec<String>) {
    let (state, detail) = inspect_link_state(dest, source);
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

fn inspect_link_state(dest: &Path, source: &Path) -> (ConnectActionState, String) {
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
            format!("Creates a link to {}. {PATH_NOTE}", source.display()),
        ),
        Err(e) => (
            ConnectActionState::Blocked,
            format!("could not inspect {}: {e}", dest.display()),
        ),
        Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(dest) {
            Ok(target) if same_file(&target, source) => (
                ConnectActionState::Done,
                format!("Already linked to this app. {PATH_NOTE}"),
            ),
            Ok(target) if is_repointable_symlink(&target) => (
                ConnectActionState::Todo,
                format!(
                    "Updates stale link from {} to {}. {PATH_NOTE}",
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
            if _meta.is_file() {
                if same_program(dest, source) {
                    return (
                        ConnectActionState::Done,
                        format!("Already installed for this app. {PATH_NOTE}"),
                    );
                }
                return inspect_other_copy(dest, source);
            }
            (
                ConnectActionState::Blocked,
                "Left alone: a file you put there is not a link.".into(),
            )
        }
    }
}

pub(crate) enum Registration {
    Absent,
    /// Registered with this app's command; `scope` as for `Different`.
    Current {
        scope: Option<&'static str>,
    },
    /// Registered with an absolute path to this app's binary while `Portable`
    /// mode is requested, so Connect can migrate it cleanly to bare `waylode-mcp`.
    LegacyAbsolute {
        command: String,
        scope: Option<&'static str>,
    },
    /// Registered with another command; `scope` is Claude Code's, when shown.
    Different {
        command: String,
        scope: Option<&'static str>,
    },
    Unknown(String),
}

fn classify_registered_command(
    found: &str,
    mode: CommandMode,
    mcp_source: &Path,
    local_bin_mcp: &Path,
    scope: Option<&'static str>,
) -> Registration {
    if is_bare_waylode_mcp(found) {
        if same_program(local_bin_mcp, mcp_source) {
            return Registration::Current { scope };
        }
        return Registration::Different {
            command: found.to_string(),
            scope,
        };
    }
    if same_program(Path::new(found), mcp_source) {
        return match mode {
            CommandMode::Absolute => Registration::Current { scope },
            CommandMode::Portable => Registration::LegacyAbsolute {
                command: found.to_string(),
                scope,
            },
        };
    }
    Registration::Different {
        command: found.to_string(),
        scope,
    }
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
/// `claude mcp list`), honoring an optional `CLAUDE_CONFIG_DIR` override.
fn claude_plugin_list(
    program: &str,
    runner: &dyn CliRunner,
    claude_config_dir: Option<&Path>,
) -> Result<Vec<serde_json::Value>, String> {
    let args: Vec<String> = vec!["plugin".into(), "list".into(), "--json".into()];
    let overrides = claude_env_overrides(claude_config_dir);
    let run = runner
        .run_with_env(program, &args, &overrides)
        .map_err(|e| cap(&e))?;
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
    claude_config_dir: Option<&Path>,
) -> bool {
    if has_local_devmap_binary(env) {
        return true;
    }
    if matches!(agent, IntegrationHost::Claude) {
        if let Some(plugins) = claude_plugins {
            if plugin_list_has_devmap(plugins) {
                return true;
            }
        } else if let Ok(plugins) = claude_plugin_list(program, env.runner, claude_config_dir) {
            if plugin_list_has_devmap(&plugins) {
                return true;
            }
        }
    }
    let overrides = if matches!(agent, IntegrationHost::Claude) {
        claude_env_overrides(claude_config_dir)
    } else {
        Vec::new()
    };
    env.runner
        .run_with_env(program, &agent.get_args_for("devmap"), &overrides)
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
                claude_config_dir: None,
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
                    claude_config_dir: None,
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
            claude_config_dir: None,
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
pub(crate) fn json_value(output: &str) -> Option<serde_json::Value> {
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

#[allow(clippy::too_many_arguments)]
fn registration_for(
    agent: Agent,
    server_name: &str,
    program: &str,
    runner: &dyn CliRunner,
    mode: CommandMode,
    mcp_source: &Path,
    local_bin_mcp: &Path,
    claude_config_dir: Option<&Path>,
) -> Registration {
    let overrides = if matches!(agent, IntegrationHost::Claude) {
        claude_env_overrides(claude_config_dir)
    } else {
        Vec::new()
    };
    let run = match runner.run_with_env(program, &agent.get_args_for(server_name), &overrides) {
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
        Some(found) => classify_registered_command(&found, mode, mcp_source, local_bin_mcp, scope),
        None => Registration::Different {
            command: "a command Waylode could not read".into(),
            scope,
        },
    }
}

/// Inspects an agent CLI MCP registration using explicit environment overrides
/// and compares the registered command against an exact expected command string
/// (for example bare `"waylode-mcp"` for portable plugin bundles).
pub(crate) fn registration_for_with_env(
    agent: IntegrationHost,
    server_name: &str,
    program: &str,
    runner: &dyn CliRunner,
    command: &str,
    envs: &[(&str, &OsStr)],
) -> Registration {
    let run = match runner.run_with_env(program, &agent.get_args_for(server_name), envs) {
        Ok(run) => run,
        Err(e) => return Registration::Unknown(e),
    };
    if !run.success {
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
        Some(found) if found == command || same_file(Path::new(&found), Path::new(command)) => {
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

pub(crate) fn is_legacy_mcp_command(command: &str) -> bool {
    let name = Path::new(command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(command);
    matches!(
        name,
        "gitpulse-mcp" | "gitpulse-mcp.exe" | "waylode-mcp" | "waylode-mcp.exe"
    )
}

pub(crate) fn inspect_mcp_servers_json(
    path: &Path,
    server_name: &str,
    mode: CommandMode,
    mcp_source: &Path,
    local_bin_mcp: &Path,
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
    classify_registered_command(found, mode, mcp_source, local_bin_mcp, None)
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

pub(crate) fn remove_mcp_server_from_json(path: &Path, server_name: &str) -> Result<(), String> {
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

fn agy_classify_listed_command(
    listed_command: &str,
    mode: CommandMode,
    mcp_source: &Path,
    local_bin_mcp: &Path,
) -> Registration {
    let first = listed_command.split_whitespace().next().unwrap_or("");
    if first.is_empty() {
        return Registration::Different {
            command: listed_command.to_string(),
            scope: None,
        };
    }
    let direct = classify_registered_command(listed_command, mode, mcp_source, local_bin_mcp, None);
    if !matches!(direct, Registration::Different { .. }) {
        return direct;
    }
    let mcp_str = mcp_source.to_string_lossy();
    if let Some(rest) = listed_command.strip_prefix(mcp_str.as_ref()) {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return match mode {
                CommandMode::Absolute => Registration::Current { scope: None },
                CommandMode::Portable => Registration::LegacyAbsolute {
                    command: listed_command.to_string(),
                    scope: None,
                },
            };
        }
    }
    classify_registered_command(first, mode, mcp_source, local_bin_mcp, None)
}

fn agy_registration_for(
    server_name: &str,
    mcp_config_path: &Path,
    program: Option<&str>,
    runner: &dyn CliRunner,
    mode: CommandMode,
    mcp_source: &Path,
    local_bin_mcp: &Path,
) -> Registration {
    let disk = inspect_mcp_servers_json(
        mcp_config_path,
        server_name,
        mode,
        mcp_source,
        local_bin_mcp,
    );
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
    let expected_label = match mode {
        CommandMode::Portable => BARE_MCP_COMMAND.to_string(),
        CommandMode::Absolute => mcp_source.to_string_lossy().into_owned(),
    };
    match disk {
        Registration::Current { .. } => {
            if let Some((status, _)) = listed {
                if status == "disabled" {
                    return Registration::Different {
                        command: format!("{expected_label} (disabled in agy)"),
                        scope: None,
                    };
                }
            }
            Registration::Current { scope: None }
        }
        Registration::LegacyAbsolute { command, scope } => {
            if let Some((status, _)) = listed {
                if status == "disabled" {
                    return Registration::Different {
                        command: format!("{command} (disabled in agy)"),
                        scope: None,
                    };
                }
            }
            Registration::LegacyAbsolute { command, scope }
        }
        Registration::Different { command, scope } => Registration::Different { command, scope },
        Registration::Unknown(why) => Registration::Unknown(why),
        Registration::Absent => match listed {
            Some((status, cmd)) => {
                if status == "disabled" {
                    Registration::Different {
                        command: format!("{cmd} (disabled in agy)"),
                        scope: None,
                    }
                } else {
                    agy_classify_listed_command(&cmd, mode, mcp_source, local_bin_mcp)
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

pub(crate) fn agy_validate_plugin(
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
                claude_config_dir: None,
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
                claude_config_dir: None,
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

fn agent_included(env: &ConnectEnv, agent: Agent) -> bool {
    match &env.agents_filter {
        None => true,
        Some(list) if list.is_empty() => true,
        Some(list) => list.contains(&agent),
    }
}

fn claude_target_profiles(env: &ConnectEnv) -> Vec<Option<PathBuf>> {
    if env.claude_profiles.is_empty() {
        vec![None]
    } else {
        env.claude_profiles.clone()
    }
}

fn claude_action_id(prefix: &str, profile: Option<&Path>) -> String {
    match profile {
        None => format!("{prefix}:claude"),
        Some(dir) => format!("{prefix}:claude:{}", dir.display()),
    }
}

/// Target operating system for [`build_setup_prompt_for_os`], injectable so
/// unit tests can verify both Windows PowerShell and POSIX output on any runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptOs {
    Posix,
    Windows,
}

impl PromptOs {
    /// Returns the host operating system family compiled into this binary.
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }
}

/// PowerShell single-quoted string literal escaping (`'` doubled as `''`).
fn ps_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "''"))
}

/// Pinned to the revision this build's code-map reader comes from: the newest
/// DevCouncil can write a map it cannot read.
const DEVMAP_CARGO_INSTALL: &str = concat!(
    "cargo install --git https://github.com/bharathvbcr/DevCouncil.git --rev ",
    env!("WAYLODE_DEVMAP_REV"),
    " --locked --force devmap-cli"
);
const CLAUDE_PLUGIN_MARKETPLACE_ADD: &str = "claude plugin marketplace add bharathvbcr/GitPulse";
const CLAUDE_PLUGIN_INSTALL: &str = "claude plugin install waylode@waylode";

/// Builds the canonical paste-into-your-agent setup prompt for the host OS.
pub fn build_setup_prompt(plan: &ConnectPlan) -> String {
    build_setup_prompt_for_os(plan, PromptOs::current())
}

/// Builds the canonical paste-into-your-agent setup prompt for an explicit
/// [`PromptOs`]. Uses PowerShell commands on Windows and POSIX shell commands
/// on macOS/Linux, always recommending offline `waylode-hook plugin install`
/// before any optional online GitHub command and forbidding profile auto-edits.
pub fn build_setup_prompt_for_os(plan: &ConnectPlan, os: PromptOs) -> String {
    if !plan.available || plan.mcp_path.is_empty() {
        return [
            "Help me connect Waylode to my coding agents.",
            "",
            "Waylode couldn't find its bundled waylode-mcp binary on this machine, so there is nothing to register yet.",
            "Do not install anything from a source checkout. Tell me to reinstall Waylode from its release download and try again.",
        ]
        .join("\n");
    }

    let mut lines: Vec<String> = vec![
        "Help me connect Waylode's MCP server to my coding agents. Waylode is installed as a desktop app; its helper binaries are inside the app bundle and are not on PATH.".into(),
        String::new(),
        "Bundled binaries (absolute paths):".into(),
        format!("- waylode-mcp: {}", plan.mcp_path),
    ];
    if !plan.hook_path.is_empty() {
        lines.push(format!("- waylode-hook: {}", plan.hook_path));
    }

    lines.push(String::new());
    lines.push(
        "Steps. Run each one, never overwrite an existing file or link, and stop and tell me if something already exists with different contents:".into(),
    );

    match os {
        PromptOs::Windows => {
            lines.push(
                "1. Make the binaries reachable by name in %USERPROFILE%\\.local\\bin using PowerShell. Only if the destination does not already exist (create a hard link, or copy the file if cross-volume):".into(),
            );
            lines.push("   $localBin = Join-Path $env:USERPROFILE '.local\\bin'".into());
            lines.push("   New-Item -ItemType Directory -Force -Path $localBin | Out-Null".into());
            lines.push("   $mcpDest = Join-Path $localBin 'waylode-mcp.exe'".into());
            lines.push(format!(
                "   if (-not (Test-Path $mcpDest)) {{ try {{ New-Item -ItemType HardLink -Path $mcpDest -Target {} | Out-Null }} catch {{ Copy-Item -Path {} -Destination $mcpDest }} }}",
                ps_quote(&plan.mcp_path),
                ps_quote(&plan.mcp_path),
            ));
            if !plan.hook_path.is_empty() {
                lines.push("   $hookDest = Join-Path $localBin 'waylode-hook.exe'".into());
                lines.push(format!(
                    "   if (-not (Test-Path $hookDest)) {{ try {{ New-Item -ItemType HardLink -Path $hookDest -Target {} | Out-Null }} catch {{ Copy-Item -Path {} -Destination $hookDest }} }}",
                    ps_quote(&plan.hook_path),
                    ps_quote(&plan.hook_path),
                ));
            }
        }
        PromptOs::Posix => {
            lines.push(
                "1. Make the binaries reachable by name. Only if the destination does not already exist:".into(),
            );
            lines.push("   mkdir -p ~/.local/bin".into());
            lines.push(format!(
                "   ln -s {} ~/.local/bin/waylode-mcp",
                shell_quote(&plan.mcp_path)
            ));
            if !plan.hook_path.is_empty() {
                lines.push(format!(
                    "   ln -s {} ~/.local/bin/waylode-hook",
                    shell_quote(&plan.hook_path)
                ));
            }
        }
    }

    let (agy_hint, cursor_hint, cargo_hint) = match os {
        PromptOs::Windows => (
            "   - Antigravity: run `agy plugin list --json` (or check `%USERPROFILE%\\.gemini\\config\\plugins\\waylode\\plugin.json` and `%USERPROFILE%\\.gemini\\config\\mcp_config.json`). When Waylode syncs its Antigravity plugin bundle, it already provides `waylode` + A2A hooks.",
            "   - Cursor: check `%USERPROFILE%\\.cursor\\plugins\\local\\waylode\\.cursor-plugin\\plugin.json` or `%USERPROFILE%\\.cursor\\mcp.json` for a `waylode` entry.",
            "   - Run `<agent> mcp get waylode` (or `agy mcp list`; also check `gitpulse` for an older registration). If waylode is already registered with a different command (for example an older `cargo install` copy in %USERPROFILE%\\.cargo\\bin), stop and ask me before replacing it. To replace it: `claude mcp remove waylode -s <the scope it shows>` or `codex mcp remove waylode`, then the line below.",
        ),
        PromptOs::Posix => (
            "   - Antigravity: run `agy plugin list --json` (or check `~/.gemini/config/plugins/waylode/plugin.json` and `~/.gemini/config/mcp_config.json`). When Waylode syncs its Antigravity plugin bundle, it already provides `waylode` + A2A hooks.",
            "   - Cursor: check `~/.cursor/plugins/local/waylode/.cursor-plugin/plugin.json` or `~/.cursor/mcp.json` for a `waylode` entry.",
            "   - Run `<agent> mcp get waylode` (or `agy mcp list`; also check `gitpulse` for an older registration). If waylode is already registered with a different command (for example an older `cargo install` copy in ~/.cargo/bin), stop and ask me before replacing it. To replace it: `claude mcp remove waylode -s <the scope it shows>` or `codex mcp remove waylode`, then the line below.",
        ),
    };

    lines.push(
        "2. Register the server with each agent host I have installed (Claude Code, Codex, Antigravity, Cursor), using the host's own command when available (do not overwrite existing configs). Check first, and register only what is missing:".into(),
    );
    lines.push(
        "   - Claude Code: run `claude plugin list --json`. If an enabled plugin lists a waylode (or legacy gitpulse) server under mcpServers (Waylode's plugin), skip Claude Code: the plugin already provides the server, and a second registration would duplicate every tool.".into(),
    );
    lines.push(agy_hint.into());
    lines.push(cursor_hint.into());
    lines.push(cargo_hint.into());

    for command in &plan.agent_commands {
        lines.push(format!("   {}: {}", command.label, command.add));
    }

    lines.push("3. Verify it is registered:".into());
    for command in &plan.agent_commands {
        lines.push(format!("   {}: {}", command.label, command.verify));
    }
    lines.push(
        "   The server is named waylode. Tell me which agents you registered it with, and which you skipped and why.".into(),
    );

    match os {
        PromptOs::Windows => {
            lines.push(
                "4. Check that %USERPROFILE%\\.local\\bin is on PATH (`$env:PATH -split ';'`). Waylode's Claude Code, Cursor, and Antigravity plugins and hooks call `waylode-mcp.exe` and `waylode-hook.exe` by name. If it is missing, tell me which PowerShell or User Environment Variable command would add it; do not edit my PowerShell profile or registry yourself.".into(),
            );
            lines.push(
                "5. Check for older copies: check whether `%USERPROFILE%\\.cargo\\bin\\waylode-mcp.exe` or `%USERPROFILE%\\.cargo\\bin\\waylode-hook.exe` (or legacy `gitpulse-mcp.exe` / `gitpulse-hook.exe`) exists (`Test-Path (Join-Path $env:USERPROFILE '.cargo\\bin\\waylode-mcp.exe')`). If so, it is from an earlier source install and may come before `%USERPROFILE%\\.local\\bin` on `$env:PATH`. Tell me; `cargo uninstall waylode` (or `cargo uninstall gitpulse` for legacy builds) removes them, but ask me first (I may build Waylode from source on purpose).".into(),
            );
        }
        PromptOs::Posix => {
            lines.push(
                "4. Check that ~/.local/bin is on my shell's PATH (echo $PATH). Waylode's Claude Code, Cursor, and Antigravity plugins and hooks call waylode-mcp and waylode-hook by name. If it is missing, tell me which shell profile line would add it; do not edit my profile yourself.".into(),
            );
            lines.push(
                "5. Check for older copies: if ~/.cargo/bin/waylode-mcp or ~/.cargo/bin/waylode-hook (or legacy gitpulse-mcp / gitpulse-hook) exists, it is from an earlier source install and may come before ~/.local/bin on PATH. Tell me; `cargo uninstall waylode` (or `cargo uninstall gitpulse` for legacy builds) removes them, but ask me first (I may build Waylode from source on purpose).".into(),
            );
        }
    }

    let offline_plugin_cmd = match (os, plan.hook_path.is_empty()) {
        (PromptOs::Windows, false) => format!("& {} plugin install", ps_quote(&plan.hook_path)),
        (PromptOs::Windows, true) => "waylode-hook.exe plugin install".into(),
        (PromptOs::Posix, false) => format!("{} plugin install", shell_quote(&plan.hook_path)),
        (PromptOs::Posix, true) => "waylode-hook plugin install".into(),
    };

    lines.push(String::new());
    lines.push(
        "Optional, only if I say yes: install Waylode's offline plugin bundles (hooks, collision guard, command gate, and skills across Claude Code, Cursor, Antigravity, and Codex — zero network access required):".into(),
    );
    lines.push(format!("   {offline_plugin_cmd}"));
    lines.push(
        "   If you registered waylode with Claude Code in step 2, remove that registration afterwards (`claude mcp remove waylode -s user`) so there is one server, not two.".into(),
    );
    lines.push("Optional online fallback for Claude Code only (requires GitHub access):".into());
    lines.push(format!("   {CLAUDE_PLUGIN_MARKETPLACE_ADD}"));
    lines.push(format!("   {CLAUDE_PLUGIN_INSTALL}"));
    lines.push(
        "Optional, only if I say yes: install DevCouncil's code map, which Waylode's Map, Health, Suspects and impact views use. It needs a Rust toolchain (cargo):".into(),
    );
    lines.push(format!("   {DEVMAP_CARGO_INSTALL}"));
    lines.push(
        "Optional, only if I say yes: Manvi (policy checks before commits, pushes and other Git actions) is set up from Waylode itself: Settings > Agents > Manvi policy > Set up Manvi. Building it needs a Go toolchain.".into(),
    );

    lines.join("\n")
}

fn finalize_plan(mut plan: ConnectPlan) -> ConnectPlan {
    plan.setup_prompt = build_setup_prompt(&plan);
    plan
}

fn build_plugin_env_and_options<'a>(
    env: &'a ConnectEnv<'a>,
    dry_run: bool,
) -> (
    crate::plugin_bundle::PluginEnv<'a>,
    crate::plugin_bundle::PluginOptions,
) {
    let agents = match &env.agents_filter {
        None => crate::plugin_bundle::PluginTarget::ALL.to_vec(),
        Some(list) if list.is_empty() => crate::plugin_bundle::PluginTarget::ALL.to_vec(),
        Some(list) => list
            .iter()
            .map(|agent| match agent {
                IntegrationHost::Claude => crate::plugin_bundle::PluginTarget::Claude,
                IntegrationHost::Codex => crate::plugin_bundle::PluginTarget::Codex,
                IntegrationHost::Cursor => crate::plugin_bundle::PluginTarget::Cursor,
                IntegrationHost::Antigravity => crate::plugin_bundle::PluginTarget::Antigravity,
            })
            .collect(),
    };
    let claude_config_dirs: Vec<PathBuf> = env
        .claude_profiles
        .iter()
        .filter_map(|p| p.clone())
        .collect();
    let plugin_env = crate::plugin_bundle::PluginEnv {
        home: env.home.clone(),
        path_env: env.path_env.clone(),
        antigravity_home: env.antigravity_home.clone(),
        claude_config_dir_env: None,
        claude_extra_dirs_env: None,
        xdg_config_home: None,
        mcp_bin: env.mcp.clone(),
        hook_bin: env.hook.clone(),
        find_tool: env.find_tool,
        runner: env.runner,
        cursor_command_gate: env.guards.cursor_command_gate == Some(true),
    };
    let plugin_opts = crate::plugin_bundle::PluginOptions {
        operation: env
            .plugin_operation
            .unwrap_or(crate::plugin_bundle::PluginOperation::Install),
        agents,
        claude_config_dirs,
        all_claude_profiles: false,
        dry_run,
        json: false,
    };
    (plugin_env, plugin_opts)
}

fn map_plugin_step(step: crate::plugin_bundle::PluginStep) -> ConnectAction {
    ConnectAction {
        id: step.id,
        kind: ConnectActionKind::Plugin,
        agent: step.agent,
        title: step.title,
        target: step.target,
        state: step.state,
        detail: step.detail,
        commands: step.commands,
        claude_config_dir: None,
    }
}

/// Builds the plan. Reads the filesystem and runs the agents' read-only
/// `mcp get`; changes nothing.
pub fn build_plan(env: &ConnectEnv) -> ConnectPlan {
    let mut plan = ConnectPlan {
        available: false,
        reason: String::new(),
        mcp_path: String::new(),
        hook_path: String::new(),
        agents_found: Vec::new(),
        agent_commands: Vec::new(),
        actions: Vec::new(),
        command_mode: env.command_mode,
        path_probe: None,
        setup_prompt: String::new(),
        host_guards: Vec::new(),
    };
    // Without an absolute home every link path would resolve against the
    // process's working directory, so refuse rather than write there.
    if !env.home.is_absolute() {
        plan.reason = "Waylode could not find your home directory (HOME is unset or not an \
                       absolute path), so it will not create links or register anything."
            .into();
        return finalize_plan(plan);
    }
    plan.host_guards = host_guards::found(env);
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
        return finalize_plan(plan);
    }
    let path_probe = probe_local_bin_path(
        &env.home,
        env.path_env.as_deref(),
        &env.cargo_bin,
        env.mcp.as_deref().ok(),
        env.hook.as_deref().ok(),
    );
    plan.path_probe = Some(path_probe.clone());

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
                let (state, mut detail, mut commands) = inspect_link(&dest, source);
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
                    claude_config_dir: None,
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
        return finalize_plan(plan);
    }

    let mcp_link_blocked = plan
        .actions
        .iter()
        .any(|a| a.id == "link:waylode-mcp" && a.state == ConnectActionState::Blocked);
    let portable_gate_block: Option<(String, Vec<String>)> =
        if env.command_mode == CommandMode::Portable {
            if mcp_link_blocked {
                Some((
                    format!(
                        "Portable mode blocked: {} could not be linked to this binary. Fix the \
                         link above or opt into `--path-mode absolute`.",
                        link_path(&env.home, "waylode-mcp").display()
                    ),
                    vec!["waylode-hook install --with-mcp --path-mode absolute".into()],
                ))
            } else if !env.allow_missing_path && path_probe.status != PathProbeStatus::Ok {
                Some((
                    format!("Portable mode blocked: {}", path_probe.detail),
                    path_probe.remediation_commands.clone(),
                ))
            } else {
                None
            }
        } else {
            None
        };

    if let Ok(mcp) = &env.mcp {
        let command = match env.command_mode {
            CommandMode::Portable => BARE_MCP_COMMAND.to_string(),
            CommandMode::Absolute => mcp.to_string_lossy().into_owned(),
        };
        let local_bin_mcp = link_path(&env.home, "waylode-mcp");
        let cli_statuses = probe_host_clis_with(env.find_tool);
        struct DevmapCheck {
            agent: Agent,
            program: String,
            claude_plugins: Option<Vec<serde_json::Value>>,
            profile: Option<PathBuf>,
            action_id: String,
        }
        let mut devmap_checks: Vec<DevmapCheck> = Vec::new();
        for agent in AGENTS {
            if !agent_included(env, agent) {
                continue;
            }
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
                    let profiles: Vec<Option<PathBuf>> = if matches!(agent, IntegrationHost::Claude)
                    {
                        claude_target_profiles(env)
                    } else {
                        vec![None]
                    };
                    for profile in profiles {
                        let profile_ref = profile.as_deref();
                        let add_line = shell_command_for_profile(
                            profile_ref,
                            agent.cli_program(),
                            &agent.add_args(&command),
                        );
                        let registered = registration_for(
                            agent,
                            SERVER_NAME,
                            &program,
                            env.runner,
                            env.command_mode,
                            mcp,
                            &local_bin_mcp,
                            profile_ref,
                        );
                        // The plugin list is read once: it answers both whether a plugin
                        // already provides the server and whether one serves devmap.
                        let mut claude_plugins = None;
                        let plugin = match agent {
                            IntegrationHost::Claude => {
                                match claude_plugin_list(&program, env.runner, profile_ref) {
                                    Ok(plugins) => {
                                        let provided = claude_plugin_server_from_list(&plugins);
                                        claude_plugins = Some(plugins);
                                        provided
                                    }
                                    Err(why) => PluginServer::Unknown(why),
                                }
                            }
                            _ => PluginServer::None,
                        };
                        let action_id = if matches!(agent, IntegrationHost::Claude) {
                            claude_action_id("register", profile_ref)
                        } else {
                            format!("register:{}", agent.key())
                        };
                        devmap_checks.push(DevmapCheck {
                            agent,
                            program: program.clone(),
                            claude_plugins,
                            profile: profile.clone(),
                            action_id: action_id.clone(),
                        });
                        let label = agent.label();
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
                                    "claude plugin install waylode@waylode".into(),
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
                                Registration::Current { .. }
                                | Registration::LegacyAbsolute { .. }
                                | Registration::Different { .. },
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
                                Registration::Current { scope }
                                | Registration::LegacyAbsolute { scope, .. }
                                | Registration::Different { scope, .. },
                                PluginServer::Provided(id),
                            ) => (
                                ConnectActionState::Blocked,
                                format!(
                                    "{label} has two {SERVER_NAME} servers: the {id} plugin's and a \
                                     `{SERVER_NAME}` registration. Keep one; to keep the plugin's, remove \
                                     the registration."
                                ),
                                vec![agent.remove_line(scope)],
                            ),
                            (Registration::Absent, PluginServer::None) => {
                                if let Some((reason, cmds)) = &portable_gate_block {
                                    (ConnectActionState::Blocked, reason.clone(), cmds.clone())
                                } else {
                                    (
                                        ConnectActionState::Todo,
                                        format!(
                                            "Registers {SERVER_NAME} through {label}'s own CLI."
                                        ),
                                        Vec::new(),
                                    )
                                }
                            }
                            (
                                Registration::LegacyAbsolute { command: found, .. },
                                PluginServer::None,
                            ) => {
                                if let Some((reason, cmds)) = &portable_gate_block {
                                    (ConnectActionState::Blocked, reason.clone(), cmds.clone())
                                } else {
                                    (
                                        ConnectActionState::Todo,
                                        format!(
                                            "Migrates {SERVER_NAME} in {label} from `{found}` to \
                                             portable `{BARE_MCP_COMMAND}`."
                                        ),
                                        Vec::new(),
                                    )
                                }
                            }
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
                            if let Some(dir) = profile_ref {
                                detail.push_str(&format!(
                                    "Targets Claude Code profile CLAUDE_CONFIG_DIR={}.",
                                    dir.display()
                                ));
                            } else {
                                detail.push_str(CLAUDE_PROFILE_NOTE);
                            }
                        }
                        let title = match (agent, profile_ref) {
                            (IntegrationHost::Claude, Some(dir)) => {
                                format!("Register with {} ({})", agent.label(), dir.display())
                            }
                            _ => format!("Register with {}", agent.label()),
                        };
                        plan.actions.push(ConnectAction {
                            id: action_id,
                            kind: ConnectActionKind::Register,
                            agent: Some(agent.key().to_string()),
                            title,
                            target: add_line,
                            state,
                            detail,
                            commands,
                            claude_config_dir: profile_ref
                                .map(|p| p.to_string_lossy().into_owned()),
                        });
                        let legacy = registration_for(
                            agent,
                            LEGACY_SERVER_NAME,
                            &program,
                            env.runner,
                            env.command_mode,
                            mcp,
                            &local_bin_mcp,
                            profile_ref,
                        );
                        let cleanup_id = if matches!(agent, IntegrationHost::Claude) {
                            claude_action_id("cleanup-legacy", profile_ref)
                        } else {
                            format!("cleanup-legacy:{}", agent.key())
                        };
                        match legacy {
                            Registration::Current { scope }
                            | Registration::LegacyAbsolute { scope, .. } => {
                                let remove_cmd = agent.remove_line_for(LEGACY_SERVER_NAME, scope);
                                plan.actions.push(ConnectAction {
                                    id: cleanup_id,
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
                                    claude_config_dir: profile_ref
                                        .map(|p| p.to_string_lossy().into_owned()),
                                });
                            }
                            Registration::Different {
                                command: found,
                                scope,
                            } => {
                                let remove_cmd = agent.remove_line_for(LEGACY_SERVER_NAME, scope);
                                if is_legacy_mcp_command(&found) {
                                    plan.actions.push(ConnectAction {
                                        id: cleanup_id,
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
                                        claude_config_dir: profile_ref
                                            .map(|p| p.to_string_lossy().into_owned()),
                                    });
                                } else {
                                    plan.actions.push(ConnectAction {
                                        id: cleanup_id,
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
                                        claude_config_dir: profile_ref
                                            .map(|p| p.to_string_lossy().into_owned()),
                                    });
                                }
                            }
                            Registration::Absent | Registration::Unknown(_) => {}
                        }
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
                                claude_config_dir: None,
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
                        env.command_mode,
                        mcp,
                        &local_bin_mcp,
                    );
                    let target = if agy_program.is_some() {
                        add_line.clone()
                    } else {
                        mcp_config_path.to_string_lossy().into_owned()
                    };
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
                            Registration::Current { .. }
                            | Registration::LegacyAbsolute { .. }
                            | Registration::Different { .. },
                            AgyPluginState::Provided(id),
                        ) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Antigravity has two `{SERVER_NAME}` servers: the `{id}` plugin's at \
                                 {} and `{}`. Keep one; to keep the plugin's, remove the \
                                 `mcp_config.json` entry.",
                                waylode_plugin_dir.display(),
                                mcp_config_path.display()
                            ),
                            vec![agent.remove_line(None)],
                        ),
                        (Registration::Absent, AgyPluginState::None) => {
                            if let Some((reason, cmds)) = &portable_gate_block {
                                (ConnectActionState::Blocked, reason.clone(), cmds.clone())
                            } else {
                                (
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
                                )
                            }
                        }
                        (Registration::LegacyAbsolute { command: found, .. }, AgyPluginState::None) => {
                            if let Some((reason, cmds)) = &portable_gate_block {
                                (ConnectActionState::Blocked, reason.clone(), cmds.clone())
                            } else {
                                (
                                    ConnectActionState::Todo,
                                    format!(
                                        "Migrates `{SERVER_NAME}` in Antigravity from `{found}` to \
                                         portable `{BARE_MCP_COMMAND}`."
                                    ),
                                    Vec::new(),
                                )
                            }
                        }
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
                        kind: ConnectActionKind::Register,
                        agent: Some("antigravity".into()),
                        title: "Register with Antigravity".into(),
                        target,
                        state,
                        detail,
                        commands,
                        claude_config_dir: None,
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
                            claude_config_dir: None,
                        });
                    }

                    let legacy_mcp = agy_registration_for(
                        LEGACY_SERVER_NAME,
                        &mcp_config_path,
                        agy_program.as_deref(),
                        env.runner,
                        env.command_mode,
                        mcp,
                        &local_bin_mcp,
                    );
                    match legacy_mcp {
                        Registration::Current { .. } | Registration::LegacyAbsolute { .. } => {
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
                                claude_config_dir: None,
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
                                    claude_config_dir: None,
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
                                    claude_config_dir: None,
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
                    let registered = inspect_mcp_servers_json(
                        &cursor_mcp_path,
                        SERVER_NAME,
                        env.command_mode,
                        mcp,
                        &local_bin_mcp,
                    );
                    // Co-installed standalone devmap mcp: the entry carries
                    // WAYLODE_MCP_NO_DEVMAP=1 so Cursor sees one set of devmap_* tools.
                    let cursor_no_devmap = cursor_has_devmap(env, &cursor_mcp_path);
                    let cursor_env_missing = cursor_no_devmap
                        && !json_file_servers(&cursor_mcp_path)
                            .as_ref()
                            .and_then(|s| s.get(SERVER_NAME))
                            .is_some_and(json_server_has_no_devmap_env);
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
                            Registration::Current { .. }
                            | Registration::LegacyAbsolute { .. }
                            | Registration::Different { .. },
                            PluginServer::Provided(id),
                        ) => (
                            ConnectActionState::Blocked,
                            format!(
                                "Cursor has two `{SERVER_NAME}` servers: the local `{id}` plugin's \
                                 and `{}`. Keep one; to keep the plugin's, remove the \
                                 `mcp.json` entry.",
                                cursor_mcp_path.display()
                            ),
                            vec![agent.remove_line(None)],
                        ),
                        (Registration::Absent, PluginServer::None) => {
                            if let Some((reason, cmds)) = &portable_gate_block {
                                (ConnectActionState::Blocked, reason.clone(), cmds.clone())
                            } else {
                                (
                                    ConnectActionState::Todo,
                                    if cursor_no_devmap {
                                        format!(
                                            "Registers `{SERVER_NAME}` in {} with WAYLODE_MCP_NO_DEVMAP=1 \
                                             because co-installed devmap mcp was detected.",
                                            cursor_mcp_path.display()
                                        )
                                    } else {
                                        format!(
                                            "Registers `{SERVER_NAME}` in {}.",
                                            cursor_mcp_path.display()
                                        )
                                    },
                                    Vec::new(),
                                )
                            }
                        }
                        (Registration::LegacyAbsolute { command: found, .. }, PluginServer::None) => {
                            if let Some((reason, cmds)) = &portable_gate_block {
                                (ConnectActionState::Blocked, reason.clone(), cmds.clone())
                            } else {
                                (
                                    ConnectActionState::Todo,
                                    format!(
                                        "Migrates `{SERVER_NAME}` in {} from `{found}` to portable \
                                         `{BARE_MCP_COMMAND}`.",
                                        cursor_mcp_path.display()
                                    ),
                                    Vec::new(),
                                )
                            }
                        }
                        (Registration::Current { .. }, PluginServer::None)
                            if cursor_env_missing =>
                        {
                            (
                                ConnectActionState::Todo,
                                format!(
                                    "Sets WAYLODE_MCP_NO_DEVMAP=1 on `{SERVER_NAME}` in {} because \
                                     co-installed devmap mcp was detected.",
                                    cursor_mcp_path.display()
                                ),
                                Vec::new(),
                            )
                        }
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
                        kind: ConnectActionKind::Register,
                        agent: Some("cursor".into()),
                        title: "Register with Cursor".into(),
                        target: cursor_mcp_path.to_string_lossy().into_owned(),
                        state,
                        detail,
                        commands,
                        claude_config_dir: None,
                    });
                    if let Some(leg_action) = legacy_plugin_action {
                        plan.actions.push(leg_action);
                    }
                    match inspect_mcp_servers_json(
                        &cursor_mcp_path,
                        LEGACY_SERVER_NAME,
                        env.command_mode,
                        mcp,
                        &local_bin_mcp,
                    ) {
                        Registration::Current { .. } | Registration::LegacyAbsolute { .. } => {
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
                                claude_config_dir: None,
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
                                    claude_config_dir: None,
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
                                    claude_config_dir: None,
                                });
                            }
                        }
                        Registration::Absent | Registration::Unknown(_) => {}
                    }
                }
            }
        }
        for DevmapCheck {
            agent,
            program,
            claude_plugins,
            profile,
            action_id,
        } in devmap_checks
        {
            if !has_coinstalled_devmap(
                env,
                agent,
                &program,
                claude_plugins.as_deref(),
                profile.as_deref(),
            ) {
                continue;
            }
            let plain_add = shell_command_for_profile(
                profile.as_deref(),
                agent.cli_program(),
                &agent.add_args(&command),
            );
            let env_add = shell_command_for_profile(
                profile.as_deref(),
                agent.cli_program(),
                &agent.add_args_with_env(&command, true),
            );
            let unprefixed_env_add = shell_words(
                agent.cli_program(),
                &agent.add_args_with_env(&command, true),
            );
            if let Some(cmd_entry) = plan
                .agent_commands
                .iter_mut()
                .find(|entry| entry.agent == agent.key())
            {
                cmd_entry.add = unprefixed_env_add;
            }
            if let Some(action) = plan.actions.iter_mut().find(|a| a.id == action_id) {
                action.target = env_add.clone();
                for cmd in &mut action.commands {
                    if *cmd == plain_add {
                        *cmd = env_add.clone();
                    }
                }
                action.detail.push_str(
                    " Sets WAYLODE_MCP_NO_DEVMAP=1 because co-installed devmap mcp was detected.",
                );
            }
        }
        if agent_included(env, IntegrationHost::Antigravity) {
            inspect_antigravity_mcp(env, &mut plan.actions);
        }
        // Additional MCP hosts delegated to DevCouncil's `devmap integrate`
        // (`OV-INTEGRATE-01`), keeping a single config-writer owner.
        for (host, label) in DEVMAP_INTEGRATE_HOSTS {
            plan.agent_commands.push(AgentCommand {
                agent: host.to_string(),
                label: label.to_string(),
                add: devmap_integrate_shell_line(host, &command, true),
                verify: devmap_integrate_shell_line(host, &command, false),
            });
        }
    }
    if env.include_plugins {
        let (plugin_env, plugin_opts) = build_plugin_env_and_options(env, true);
        let plugin_plan = crate::plugin_bundle::build_plan(&plugin_env, &plugin_opts);
        for step in plugin_plan.steps {
            // Skip link:* steps already emitted by agent_connect above so action IDs stay unique.
            if step.id.starts_with("link:") {
                continue;
            }
            plan.actions.push(map_plugin_step(step));
        }
    }
    for note in notes {
        plan.reason.push_str(&note);
        plan.reason.push(' ');
    }
    plan.reason = plan.reason.trim().to_string();
    finalize_plan(plan)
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

/// Puts `source` at `dest` as [`hard_link_or_copy`] does and records it, so
/// Connect can replace it once a later release has another binary. The new file
/// is staged beside `dest` and renamed over it: writing through an existing file
/// would also change whatever it is hard-linked to.
///
/// Whether a file already at `dest` may be replaced is the caller's question;
/// Connect asks [`inspect_link_state`].
#[cfg(any(windows, test))]
fn install_copy(source: &Path, dest: &Path) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COPY_COUNTER: AtomicU64 = AtomicU64::new(0);

    let existing = regular_file_digest(dest);
    if existing.is_some() && existing == regular_file_digest(source) {
        return record_own_copy(dest);
    }
    let (Some(dir), Some(name)) = (dest.parent(), dest.file_name().and_then(|n| n.to_str())) else {
        return Err(format!("{} is not a file path", dest.display()));
    };
    let old_prefix = format!(".{name}.waylode-old-");
    let unique = format!(
        "{}-{}",
        std::process::id(),
        COPY_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let staged = dir.join(format!(".{name}.waylode-new-{unique}"));
    if let Err(e) = hard_link_or_copy(source, &staged) {
        // A copy that ran out of disk leaves part of a file behind.
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }
    if let Err(refused) = std::fs::rename(&staged, dest) {
        // Windows does not replace a program that is running (an agent's MCP
        // server), but lets it be renamed. Only a regular file is moved aside.
        let aside = dir.join(format!("{old_prefix}{unique}"));
        let replaced = existing.is_some()
            && std::fs::rename(dest, &aside).is_ok()
            && (std::fs::rename(&staged, dest).is_ok() || {
                let _ = std::fs::rename(&aside, dest);
                false
            });
        if !replaced {
            let _ = std::fs::remove_file(&staged);
            return Err(format!("could not replace {}: {refused}", dest.display()));
        }
    }
    // A copy moved aside goes once nothing runs it: now, or at a later update.
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&old_prefix))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    record_own_copy(dest)
}

pub(crate) fn apply_link(dest: &Path, source: &Path) -> Result<(), String> {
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
        install_copy(source, dest)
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
        if action.kind == ConnectActionKind::Plugin {
            continue;
        }
        // A hard link follows an installer that rewrites the app's binary in
        // place, and earlier releases left no receipt: when Connect runs for other
        // work, record what is there now, so the next release can replace it.
        #[cfg(windows)]
        if action.kind == ConnectActionKind::Link && action.state == ConnectActionState::Done {
            let _ = record_own_copy(Path::new(&action.target));
        }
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
                let outcome = match action.kind {
                    ConnectActionKind::Link => {
                        let name = action.id.trim_start_matches("link:");
                        let source = if name == "waylode-mcp" || name == "gitpulse-mcp" {
                            &env.mcp
                        } else {
                            &env.hook
                        };
                        match source {
                            Ok(source) => apply_link(Path::new(&action.target), source),
                            Err(e) => Err(e.clone()),
                        }
                    }
                    ConnectActionKind::Register => {
                        if action.id.starts_with("dedup:antigravity:") {
                            apply_antigravity_dedup(env, action)
                        } else if action.id.starts_with("cleanup-legacy:") {
                            apply_cleanup_legacy(env, action)
                        } else {
                            apply_register(env, action)
                        }
                    }
                    ConnectActionKind::Plugin => unreachable!("handled via plugin_bundle::execute"),
                };
                match outcome {
                    Ok(()) => ActionResult {
                        id: action.id.clone(),
                        ok: true,
                        message: "Done.".into(),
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
    if env.include_plugins && plan.available {
        let (plugin_env, plugin_opts) = build_plugin_env_and_options(env, false);
        let plugin_outcome = crate::plugin_bundle::execute(&plugin_env, &plugin_opts);
        for res in plugin_outcome.results {
            if res.id.starts_with("link:") {
                continue;
            }
            results.push(ActionResult {
                id: res.id,
                ok: res.ok,
                message: res.message,
            });
        }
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
    let profile_dir = action.claude_config_dir.as_deref().map(Path::new);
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
            let local_bin_mcp = link_path(&env.home, "waylode-mcp");
            let mcp_path = env.mcp.as_deref().unwrap_or_else(|_| Path::new(""));
            let scope = match registration_for(
                agent,
                LEGACY_SERVER_NAME,
                &program,
                env.runner,
                env.command_mode,
                mcp_path,
                &local_bin_mcp,
                profile_dir,
            ) {
                Registration::Current { scope } | Registration::LegacyAbsolute { scope, .. } => {
                    scope
                }
                Registration::Different { scope, command } if is_legacy_mcp_command(&command) => {
                    scope
                }
                _ => return Ok(()),
            };
            let run = run_for_profile(
                env.runner,
                &program,
                &agent.remove_args_for(LEGACY_SERVER_NAME, scope),
                profile_dir,
            )?;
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
    let local_bin_mcp = link_path(&env.home, "waylode-mcp");
    let command = match env.command_mode {
        CommandMode::Portable => {
            if !same_program(&local_bin_mcp, mcp) {
                return Err(format!(
                    "Portable mode requires {} to resolve to {}; link failed or points elsewhere.",
                    local_bin_mcp.display(),
                    mcp.display()
                ));
            }
            if !env.allow_missing_path {
                let probe = probe_local_bin_path(
                    &env.home,
                    env.path_env.as_deref(),
                    &env.cargo_bin,
                    Some(mcp),
                    env.hook.as_deref().ok(),
                );
                if probe.status != PathProbeStatus::Ok {
                    return Err(format!("Portable mode blocked: {}", probe.detail));
                }
            }
            BARE_MCP_COMMAND.to_string()
        }
        CommandMode::Absolute => mcp.to_string_lossy().into_owned(),
    };
    let profile_dir = action.claude_config_dir.as_deref().map(Path::new);
    match agent {
        IntegrationHost::Antigravity => {
            if let Some(program) = crate::devmap::probe_host_cli_with(agent, env.find_tool).program
            {
                let cfg = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                    Some(&env.home),
                    env.antigravity_home.as_deref(),
                )?;
                let mcp_config = cfg.join("mcp_config.json");
                if matches!(
                    agy_registration_for(
                        SERVER_NAME,
                        &mcp_config,
                        Some(&program),
                        env.runner,
                        env.command_mode,
                        mcp,
                        &local_bin_mcp,
                    ),
                    Registration::LegacyAbsolute { .. }
                ) {
                    let rm = env
                        .runner
                        .run(&program, &agent.remove_args_for(SERVER_NAME, None))?;
                    if !rm.success {
                        return Err(format!(
                            "{} refused to remove legacy entry before migration: {}",
                            agent.label(),
                            rm.output.trim()
                        ));
                    }
                }
                let run = env.runner.run(&program, &agent.add_args(&command))?;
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
            upsert_mcp_server_in_json(&mcp_config, SERVER_NAME, &command, false, no_devmap)
        }
        IntegrationHost::Cursor => {
            let cursor_mcp = env.home.join(".cursor/mcp.json");
            let no_devmap = cursor_has_devmap(env, &cursor_mcp);
            upsert_mcp_server_in_json(&cursor_mcp, SERVER_NAME, &command, true, no_devmap)
        }
        IntegrationHost::Claude | IntegrationHost::Codex => {
            let program = crate::devmap::probe_host_cli_with(agent, env.find_tool)
                .program
                .ok_or_else(|| format!("{} is no longer installed", agent.label()))?;
            if let Registration::LegacyAbsolute { scope, .. } = registration_for(
                agent,
                SERVER_NAME,
                &program,
                env.runner,
                env.command_mode,
                mcp,
                &local_bin_mcp,
                profile_dir,
            ) {
                let rm = run_for_profile(
                    env.runner,
                    &program,
                    &agent.remove_args_for(SERVER_NAME, scope),
                    profile_dir,
                )?;
                if !rm.success {
                    return Err(format!(
                        "{} refused to remove legacy entry before migration: {}",
                        agent.label(),
                        rm.output.trim()
                    ));
                }
            }
            let suppress_devmap = has_coinstalled_devmap(env, agent, &program, None, profile_dir);
            let run = run_for_profile(
                env.runner,
                &program,
                &agent.add_args_with_env(&command, suppress_devmap),
                profile_dir,
            )?;
            if run.success {
                Ok(())
            } else {
                Err(format!("{} refused: {}", agent.label(), run.output.trim()))
            }
        }
    }
}

/// Removes a duplicate bare `waylode` MCP registration in Claude Code (scoped
/// to `claude_config_dir` when provided) so it does not duplicate the server
/// already provided by the Waylode plugin. Only removes entries whose command
/// resolves to `waylode-mcp` / `gitpulse-mcp`; foreign entries are left alone.
pub(crate) fn apply_cleanup_duplicate(
    program: &str,
    runner: &dyn CliRunner,
    claude_config_dir: Option<&Path>,
) -> Result<bool, String> {
    let envs = claude_env_overrides(claude_config_dir);
    let reg = registration_for_with_env(
        IntegrationHost::Claude,
        SERVER_NAME,
        program,
        runner,
        "waylode-mcp",
        &envs,
    );
    let scope = match reg {
        Registration::Current { scope } | Registration::LegacyAbsolute { scope, .. } => scope,
        Registration::Different { scope, command } if is_legacy_mcp_command(&command) => scope,
        Registration::Absent => return Ok(false),
        Registration::Different { command, .. } => {
            return Err(format!(
                "refusing to remove non-Waylode `{SERVER_NAME}` MCP entry (`{command}`)"
            ));
        }
        Registration::Unknown(why) => {
            return Err(format!(
                "could not inspect Claude Code `{SERVER_NAME}` MCP entry: {why}"
            ));
        }
    };
    let remove_args = IntegrationHost::Claude.remove_args_for(SERVER_NAME, scope);
    let run = runner.run_with_env(program, &remove_args, &envs)?;
    if run.success {
        Ok(true)
    } else {
        Err(format!(
            "Claude Code refused to remove duplicate `{SERVER_NAME}` MCP entry: {}",
            cap(&run.output)
        ))
    }
}

/// Installs or updates a symlink in `~/.local/bin/<name>` pointing to `binary`.
/// Enforces absolute-home, ephemeral-mount, and non-symlink/foreign-symlink safety.
pub fn link_local_bin(home: &Path, binary: &Path, name: &str) -> Result<PathBuf, String> {
    if !home.is_absolute() {
        return Err("HOME is unset or not an absolute path".into());
    }
    if is_ephemeral_mount(binary) {
        return Err(format!(
            "refusing to link binary from ephemeral mount {}",
            binary.display()
        ));
    }
    let dest = link_path(home, name);
    apply_link(&dest, binary)?;
    Ok(dest)
}

/// Removes a Waylode-owned symlink from `~/.local/bin/<name>`.
/// Never removes regular files or foreign symlinks. Returns `Ok(true)` if removed,
/// `Ok(false)` if not present.
pub fn unlink_local_bin(home: &Path, name: &str) -> Result<bool, String> {
    if !home.is_absolute() {
        return Err("HOME is unset or not an absolute path".into());
    }
    let dest = link_path(home, name);
    match std::fs::symlink_metadata(&dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = std::fs::read_link(&dest)
                .map_err(|e| format!("could not read link {}: {e}", dest.display()))?;
            if !is_repointable_symlink(&target) {
                return Err(format!(
                    "refusing to remove foreign symlink {} pointing to {}",
                    dest.display(),
                    target.display()
                ));
            }
            std::fs::remove_file(&dest)
                .map_err(|e| format!("could not remove link {}: {e}", dest.display()))?;
            Ok(true)
        }
        Ok(_) => Err(format!(
            "refusing to remove non-symlink at {}",
            dest.display()
        )),
        Err(e) => Err(format!("could not inspect {}: {e}", dest.display())),
    }
}

/// Builds an uninstall plan for Waylode MCP registrations and `~/.local/bin` symlinks.
/// Foreign MCP servers and foreign symlinks/regular files are never touched.
pub fn plan_uninstall(env: &ConnectEnv) -> ConnectPlan {
    let mut plan = ConnectPlan {
        available: false,
        reason: String::new(),
        mcp_path: env
            .mcp
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        hook_path: env
            .hook
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        agents_found: Vec::new(),
        agent_commands: Vec::new(),
        actions: Vec::new(),
        command_mode: env.command_mode,
        path_probe: None,
        setup_prompt: String::new(),
        host_guards: Vec::new(),
    };
    if !env.home.is_absolute() {
        plan.reason = "Waylode could not find your home directory (HOME is unset or not an \
                       absolute path), so it will not modify links or registrations."
            .into();
        return finalize_plan(plan);
    }
    plan.available = true;

    let local_bin_mcp = link_path(&env.home, "waylode-mcp");
    let mcp_path = env.mcp.as_deref().unwrap_or_else(|_| Path::new(""));
    let cli_statuses = probe_host_clis_with(env.find_tool);

    for agent in AGENTS {
        if !agent_included(env, agent) {
            continue;
        }
        match agent {
            IntegrationHost::Claude | IntegrationHost::Codex => {
                let Some(program) = host_cli_program(&cli_statuses, agent).map(str::to_string)
                else {
                    continue;
                };
                plan.agents_found.push(agent.key().to_string());
                let profiles: Vec<Option<PathBuf>> = if matches!(agent, IntegrationHost::Claude) {
                    claude_target_profiles(env)
                } else {
                    vec![None]
                };
                for profile in profiles {
                    let profile_ref = profile.as_deref();
                    let action_id = if matches!(agent, IntegrationHost::Claude) {
                        claude_action_id("uninstall", profile_ref)
                    } else {
                        format!("uninstall:{}", agent.key())
                    };
                    let title = match (agent, profile_ref) {
                        (IntegrationHost::Claude, Some(dir)) => {
                            format!("Unregister from {} ({})", agent.label(), dir.display())
                        }
                        _ => format!("Unregister from {}", agent.label()),
                    };
                    let registered = registration_for(
                        agent,
                        SERVER_NAME,
                        &program,
                        env.runner,
                        env.command_mode,
                        mcp_path,
                        &local_bin_mcp,
                        profile_ref,
                    );
                    let (state, detail, target) = match registered {
                        Registration::Absent => (
                            ConnectActionState::Done,
                            format!("`{SERVER_NAME}` is not registered with {}.", agent.label()),
                            agent.remove_line_for(SERVER_NAME, None),
                        ),
                        Registration::Current { scope }
                        | Registration::LegacyAbsolute { scope, .. } => (
                            ConnectActionState::Todo,
                            format!(
                                "Removes `{SERVER_NAME}` registration from {}.",
                                agent.label()
                            ),
                            shell_command_for_profile(
                                profile_ref,
                                agent.cli_program(),
                                &agent.remove_args_for(SERVER_NAME, scope),
                            ),
                        ),
                        Registration::Different { command, scope }
                            if command == BARE_MCP_COMMAND
                                || is_legacy_mcp_command(&command) =>
                        {
                            (
                                ConnectActionState::Todo,
                                format!(
                                    "Removes Waylode `{SERVER_NAME}` registration (`{command}`) from {}.",
                                    agent.label()
                                ),
                                shell_command_for_profile(
                                    profile_ref,
                                    agent.cli_program(),
                                    &agent.remove_args_for(SERVER_NAME, scope),
                                ),
                            )
                        }
                        Registration::Different { command, scope } => (
                            ConnectActionState::Blocked,
                            format!(
                                "Left alone: `{SERVER_NAME}` in {} points to foreign command `{command}`.",
                                agent.label()
                            ),
                            agent.remove_line_for(SERVER_NAME, scope),
                        ),
                        Registration::Unknown(why) => (
                            ConnectActionState::Blocked,
                            format!("Could not check {}'s registry: {why}", agent.label()),
                            agent.remove_line_for(SERVER_NAME, None),
                        ),
                    };
                    plan.actions.push(ConnectAction {
                        id: action_id,
                        kind: ConnectActionKind::Register,
                        agent: Some(agent.key().to_string()),
                        title,
                        target,
                        state,
                        detail,
                        commands: Vec::new(),
                        claude_config_dir: profile_ref.map(|p| p.to_string_lossy().into_owned()),
                    });
                }
            }
            IntegrationHost::Cursor => {
                let cursor_dir = env.home.join(".cursor");
                let cursor_mcp_path = cursor_dir.join("mcp.json");
                if !cursor_mcp_path.exists() {
                    continue;
                }
                plan.agents_found.push("cursor".into());
                let registered = inspect_mcp_servers_json(
                    &cursor_mcp_path,
                    SERVER_NAME,
                    env.command_mode,
                    mcp_path,
                    &local_bin_mcp,
                );
                let (state, detail) = match registered {
                    Registration::Absent => (
                        ConnectActionState::Done,
                        format!("`{SERVER_NAME}` is not in {}.", cursor_mcp_path.display()),
                    ),
                    Registration::Current { .. } | Registration::LegacyAbsolute { .. } => (
                        ConnectActionState::Todo,
                        format!(
                            "Removes `{SERVER_NAME}` from {}.",
                            cursor_mcp_path.display()
                        ),
                    ),
                    Registration::Different { command, .. }
                        if command == BARE_MCP_COMMAND || is_legacy_mcp_command(&command) =>
                    {
                        (
                            ConnectActionState::Todo,
                            format!(
                                "Removes Waylode `{SERVER_NAME}` (`{command}`) from {}.",
                                cursor_mcp_path.display()
                            ),
                        )
                    }
                    Registration::Different { command, .. } => (
                        ConnectActionState::Blocked,
                        format!(
                            "Left alone: `{SERVER_NAME}` in {} points to foreign command `{command}`.",
                            cursor_mcp_path.display()
                        ),
                    ),
                    Registration::Unknown(why) => (
                        ConnectActionState::Blocked,
                        format!("Could not check Cursor's MCP config: {why}"),
                    ),
                };
                plan.actions.push(ConnectAction {
                    id: "uninstall:cursor".into(),
                    kind: ConnectActionKind::Register,
                    agent: Some("cursor".into()),
                    title: "Unregister from Cursor".into(),
                    target: cursor_mcp_path.to_string_lossy().into_owned(),
                    state,
                    detail,
                    commands: Vec::new(),
                    claude_config_dir: None,
                });
            }
            IntegrationHost::Antigravity => {
                let agy_program = host_cli_program(&cli_statuses, agent).map(str::to_string);
                let Ok(cfg_dir) = crate::workbench::agy_plugin::resolve_antigravity_config_dir(
                    Some(&env.home),
                    env.antigravity_home.as_deref(),
                ) else {
                    continue;
                };
                let mcp_config_path = cfg_dir.join("mcp_config.json");
                if agy_program.is_none() && !mcp_config_path.exists() {
                    continue;
                }
                plan.agents_found.push("antigravity".into());
                let registered = agy_registration_for(
                    SERVER_NAME,
                    &mcp_config_path,
                    agy_program.as_deref(),
                    env.runner,
                    env.command_mode,
                    mcp_path,
                    &local_bin_mcp,
                );
                let (state, detail) = match registered {
                    Registration::Absent => (
                        ConnectActionState::Done,
                        "Not registered with Antigravity.".into(),
                    ),
                    Registration::Current { .. } | Registration::LegacyAbsolute { .. } => (
                        ConnectActionState::Todo,
                        "Removes `waylode` registration from Antigravity.".into(),
                    ),
                    Registration::Different { command, .. }
                        if command == BARE_MCP_COMMAND || is_legacy_mcp_command(&command) =>
                    {
                        (
                            ConnectActionState::Todo,
                            format!(
                                "Removes Waylode `waylode` registration (`{command}`) from Antigravity."
                            ),
                        )
                    }
                    Registration::Different { command, .. } => (
                        ConnectActionState::Blocked,
                        format!(
                            "Left alone: `waylode` in Antigravity points to foreign command `{command}`."
                        ),
                    ),
                    Registration::Unknown(why) => (
                        ConnectActionState::Blocked,
                        format!("Could not check Antigravity's MCP registry: {why}"),
                    ),
                };
                plan.actions.push(ConnectAction {
                    id: "uninstall:antigravity".into(),
                    kind: ConnectActionKind::Register,
                    agent: Some("antigravity".into()),
                    title: "Unregister from Antigravity".into(),
                    target: mcp_config_path.to_string_lossy().into_owned(),
                    state,
                    detail,
                    commands: Vec::new(),
                    claude_config_dir: None,
                });
            }
        }
    }

    for name in [
        "waylode-mcp",
        "waylode-hook",
        "gitpulse-mcp",
        "gitpulse-hook",
    ] {
        let dest = link_path(&env.home, name);
        let (state, detail) = match std::fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(&dest) {
                Ok(target) if is_repointable_symlink(&target) => (
                    ConnectActionState::Todo,
                    format!("Removes Waylode symlink -> {}.", target.display()),
                ),
                Ok(target) => (
                    ConnectActionState::Blocked,
                    format!(
                        "Left alone: symlink points to foreign target {}.",
                        target.display()
                    ),
                ),
                Err(e) => (
                    ConnectActionState::Blocked,
                    format!("Could not read symlink: {e}"),
                ),
            },
            Ok(_) => (
                ConnectActionState::Blocked,
                "Left alone: non-symlink file exists at this path.".into(),
            ),
            Err(e) => (
                ConnectActionState::Blocked,
                format!("Could not inspect path: {e}"),
            ),
        };
        plan.actions.push(ConnectAction {
            id: format!("unlink:{name}"),
            kind: ConnectActionKind::Link,
            agent: None,
            title: format!("Remove {name} symlink from ~/.local/bin"),
            target: dest.to_string_lossy().into_owned(),
            state,
            detail,
            commands: Vec::new(),
            claude_config_dir: None,
        });
    }

    finalize_plan(plan)
}

/// Applies the uninstall plan for Waylode MCP registrations and `~/.local/bin` symlinks.
pub fn apply_uninstall(env: &ConnectEnv) -> ConnectOutcome {
    let plan = plan_uninstall(env);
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
                let outcome = match action.kind {
                    ConnectActionKind::Link => {
                        let name = action.id.trim_start_matches("unlink:");
                        unlink_local_bin(&env.home, name).map(|_| ())
                    }
                    ConnectActionKind::Register => apply_unregister(env, action),
                    ConnectActionKind::Plugin => Ok(()),
                };
                match outcome {
                    Ok(()) => ActionResult {
                        id: action.id.clone(),
                        ok: true,
                        message: "Removed.".into(),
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
        plan: plan_uninstall(env),
    }
}

fn apply_unregister(env: &ConnectEnv, action: &ConnectAction) -> Result<(), String> {
    let key = action.agent.as_deref().unwrap_or_default();
    let agent = AGENTS
        .into_iter()
        .find(|a| a.key() == key)
        .ok_or_else(|| format!("unknown agent {key}"))?;
    let profile_dir = action.claude_config_dir.as_deref().map(Path::new);
    let local_bin_mcp = link_path(&env.home, "waylode-mcp");
    let mcp_path = env.mcp.as_deref().unwrap_or_else(|_| Path::new(""));
    match agent {
        IntegrationHost::Antigravity => {
            if let Some(program) = crate::devmap::probe_host_cli_with(agent, env.find_tool).program
            {
                let run = env
                    .runner
                    .run(&program, &agent.remove_args_for(SERVER_NAME, None))?;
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
            remove_mcp_server_from_json(&cfg.join("mcp_config.json"), SERVER_NAME)
        }
        IntegrationHost::Cursor => {
            remove_mcp_server_from_json(&env.home.join(".cursor/mcp.json"), SERVER_NAME)
        }
        IntegrationHost::Claude | IntegrationHost::Codex => {
            let program = crate::devmap::probe_host_cli_with(agent, env.find_tool)
                .program
                .ok_or_else(|| format!("{} is no longer installed", agent.label()))?;
            let scope = match registration_for(
                agent,
                SERVER_NAME,
                &program,
                env.runner,
                env.command_mode,
                mcp_path,
                &local_bin_mcp,
                profile_dir,
            ) {
                Registration::Current { scope } | Registration::LegacyAbsolute { scope, .. } => {
                    scope
                }
                Registration::Different { scope, command }
                    if command == BARE_MCP_COMMAND || is_legacy_mcp_command(&command) =>
                {
                    scope
                }
                _ => return Ok(()),
            };
            let run = run_for_profile(
                env.runner,
                &program,
                &agent.remove_args_for(SERVER_NAME, scope),
                profile_dir,
            )?;
            if run.success {
                Ok(())
            } else {
                Err(format!("{} refused: {}", agent.label(), run.output.trim()))
            }
        }
    }
}

/// Parses agent names from `ConnectOptions::agents`. Returns `None` when all
/// agents are selected (empty list or contains `"all"`).
pub fn parse_agents_filter(agents: &[String]) -> Result<Option<Vec<Agent>>, String> {
    if agents.is_empty() || agents.iter().any(|a| a.eq_ignore_ascii_case("all")) {
        return Ok(None);
    }
    let mut out = Vec::new();
    for raw in agents {
        let key = raw.trim().to_ascii_lowercase();
        let agent = match key.as_str() {
            "claude" | "claude-code" => IntegrationHost::Claude,
            "codex" => IntegrationHost::Codex,
            "cursor" => IntegrationHost::Cursor,
            "antigravity" | "agy" => IntegrationHost::Antigravity,
            other => {
                return Err(format!(
                    "unknown agent `{other}` (expected one of: all, claude, codex, cursor, antigravity)"
                ));
            }
        };
        if !out.contains(&agent) {
            out.push(agent);
        }
    }
    Ok(Some(out))
}

/// Resolves the list of Claude Code profile directories from [`ConnectOptions`].
/// Returns an empty `Vec` when only the default profile (`None`, i.e., current
/// `CLAUDE_CONFIG_DIR` or `~/.claude`) should be targeted.
pub fn resolve_claude_profiles(options: &ConnectOptions) -> Vec<Option<PathBuf>> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for raw in options.claude_config_dirs.as_deref().unwrap_or(&[]) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    if options.all_claude_profiles {
        let discovered = crate::workbench::conversation::claude_config_dirs();
        for dir in discovered.dirs {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs.into_iter().map(Some).collect()
}

/// The plan for this machine and this running app (with default options).
pub fn plan_for_this_app() -> ConnectPlan {
    plan_for_this_app_with_options(&ConnectOptions::default())
}

/// The plan for this machine and this running app with explicit [`ConnectOptions`].
pub fn plan_for_this_app_with_options(options: &ConnectOptions) -> ConnectPlan {
    with_real_env_with_options(options, build_plan)
}

/// Applies the plan for this machine and this running app (with default options).
pub fn apply_for_this_app() -> ConnectOutcome {
    apply_for_this_app_with_options(&ConnectOptions::default())
}

/// Applies the plan for this machine and this running app with explicit [`ConnectOptions`].
pub fn apply_for_this_app_with_options(options: &ConnectOptions) -> ConnectOutcome {
    with_real_env_with_options(options, apply)
}

/// Builds an uninstall plan for this machine with explicit [`ConnectOptions`].
pub fn plan_uninstall_for_this_app_with_options(options: &ConnectOptions) -> ConnectPlan {
    with_real_env_with_options(options, plan_uninstall)
}

/// Applies uninstall for this machine with explicit [`ConnectOptions`].
pub fn apply_uninstall_for_this_app_with_options(options: &ConnectOptions) -> ConnectOutcome {
    with_real_env_with_options(options, apply_uninstall)
}

#[cfg(test)]
fn with_real_env<T>(f: impl FnOnce(&ConnectEnv) -> T) -> T {
    with_real_env_with_options(&ConnectOptions::default(), f)
}

fn with_real_env_with_options<T>(options: &ConnectOptions, f: impl FnOnce(&ConnectEnv) -> T) -> T {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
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
    let find = |name: &str| process::find_external_tool(name);
    let cargo_bin = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cargo"))
        .join("bin");
    let antigravity_home = std::env::var_os("ANTIGRAVITY_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let agents_filter = options
        .agents
        .as_deref()
        .and_then(|a| parse_agents_filter(a).ok().flatten());
    let claude_profiles = resolve_claude_profiles(options);
    let env = ConnectEnv {
        home,
        antigravity_home,
        cargo_bin,
        mcp,
        hook,
        find_tool: &find,
        runner: &BoundedCliRunner,
        command_mode: options.command_mode,
        path_env: std::env::var_os("PATH"),
        allow_missing_path: options.allow_missing_path,
        agents_filter,
        claude_profiles,
        include_plugins: options.include_plugins,
        plugin_operation: options.plugin_operation,
        guards: HostGuardInputs::from_this_machine(),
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
            find_tool: find,
            runner,
            command_mode: CommandMode::Portable,
            path_env: Some(home.join(".local/bin").into_os_string()),
            allow_missing_path: false,
            agents_filter: None,
            claude_profiles: Vec::new(),
            include_plugins: false,
            plugin_operation: None,
            guards: Default::default(),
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

    #[test]
    fn with_real_env_resolves_bundled_exe_binaries_via_compat() {
        let serial = crate::harness::sidecar::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let mcp = dir.path().join("waylode-mcp.exe");
        let hook = dir.path().join("waylode-hook.exe");
        std::fs::write(&mcp, b"MZ").unwrap();
        std::fs::write(&hook, b"MZ").unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_MCP_PATH", &mcp)
            .set("WAYLODE_HOOK_PATH", &hook);

        let (got_mcp, got_hook) = with_real_env(|env| (env.mcp.clone(), env.hook.clone()));
        assert_eq!(got_mcp.as_deref(), Ok(mcp.as_path()));
        assert_eq!(got_hook.as_deref(), Ok(hook.as_path()));
    }
}

#[cfg(test)]
mod unified_plugin_and_prompt_tests {
    use super::*;

    struct NoopRunner;
    impl CliRunner for NoopRunner {
        fn run(&self, _program: &str, _args: &[String]) -> Result<CliRun, String> {
            Err("not expected".into())
        }
    }

    fn sample_plan(mcp: &str, hook: &str) -> ConnectPlan {
        ConnectPlan {
            available: true,
            reason: String::new(),
            mcp_path: mcp.into(),
            hook_path: hook.into(),
            agents_found: vec!["claude".into(), "cursor".into()],
            agent_commands: vec![
                AgentCommand {
                    agent: "claude".into(),
                    label: "Claude Code".into(),
                    add: "claude mcp add --scope user waylode -- waylode-mcp".into(),
                    verify: "claude mcp list".into(),
                },
                AgentCommand {
                    agent: "codex".into(),
                    label: "Codex".into(),
                    add: "codex mcp add waylode -- waylode-mcp".into(),
                    verify: "codex mcp list".into(),
                },
            ],
            actions: Vec::new(),
            command_mode: CommandMode::Portable,
            path_probe: None,
            setup_prompt: String::new(),
            host_guards: Vec::new(),
        }
    }

    #[test]
    fn windows_setup_prompt_uses_powershell_and_offline_plugins() {
        let plan = sample_plan(
            r"C:\Program Files\Waylode's App\waylode-mcp.exe",
            r"C:\Program Files\Waylode's App\waylode-hook.exe",
        );
        let prompt = build_setup_prompt_for_os(&plan, PromptOs::Windows);

        // Must emit Windows PowerShell commands for directory, hard-link/copy, PATH, cargo, and offline plugin install.
        assert!(prompt.contains(r"%USERPROFILE%\.local\bin"), "{prompt}");
        assert!(
            prompt.contains("New-Item -ItemType Directory -Force"),
            "{prompt}"
        );
        assert!(prompt.contains("New-Item -ItemType HardLink"), "{prompt}");
        assert!(prompt.contains("Copy-Item"), "{prompt}");
        assert!(prompt.contains("$env:PATH"), "{prompt}");
        assert!(prompt.contains(r"%USERPROFILE%\.cargo\bin"), "{prompt}");
        assert!(
            prompt.contains(r"& 'C:\Program Files\Waylode''s App\waylode-hook.exe' plugin install"),
            "{prompt}"
        );
        assert!(
            prompt.contains("do not edit my PowerShell profile or registry yourself"),
            "{prompt}"
        );

        // Must NEVER emit Unix shell commands on Windows.
        assert!(!prompt.contains("mkdir -p"), "{prompt}");
        assert!(!prompt.contains("ln -s"), "{prompt}");
        assert!(!prompt.contains("echo $PATH"), "{prompt}");

        // Offline plugin install must be recommended before any optional online GitHub command.
        let offline_idx = prompt.find("plugin install").unwrap();
        let online_idx = prompt.find(CLAUDE_PLUGIN_MARKETPLACE_ADD).unwrap();
        assert!(offline_idx < online_idx, "{prompt}");
    }

    #[test]
    fn posix_setup_prompt_uses_shell_quote_and_offline_plugins_first() {
        let plan = sample_plan("/My Apps/it's/waylode-mcp", "/My Apps/it's/waylode-hook");
        let prompt = build_setup_prompt_for_os(&plan, PromptOs::Posix);

        assert!(prompt.contains("mkdir -p ~/.local/bin"), "{prompt}");
        assert!(
            prompt.contains("ln -s '/My Apps/it'\\''s/waylode-mcp' ~/.local/bin/waylode-mcp"),
            "{prompt}"
        );
        assert!(
            prompt.contains("ln -s '/My Apps/it'\\''s/waylode-hook' ~/.local/bin/waylode-hook"),
            "{prompt}"
        );
        assert!(prompt.contains("echo $PATH"), "{prompt}");
        assert!(prompt.contains("~/.cargo/bin/waylode-hook"), "{prompt}");
        assert!(
            prompt.contains("do not edit my profile yourself"),
            "{prompt}"
        );
        assert!(
            prompt.contains("'/My Apps/it'\\''s/waylode-hook' plugin install"),
            "{prompt}"
        );
        assert!(prompt.contains("Rust toolchain (cargo)"), "{prompt}");
        // The code map is built at the revision this build can read.
        assert!(
            prompt.contains(concat!(
                "DevCouncil.git --rev ",
                env!("WAYLODE_DEVMAP_REV"),
                " --locked --force devmap-cli"
            )),
            "{prompt}"
        );
        assert!(
            prompt.contains("Settings > Agents > Manvi policy > Set up Manvi"),
            "{prompt}"
        );

        // Offline plugin install must appear before the optional online GitHub fallback.
        let offline_idx = prompt
            .find("'/My Apps/it'\\''s/waylode-hook' plugin install")
            .unwrap();
        let online_idx = prompt.find(CLAUDE_PLUGIN_MARKETPLACE_ADD).unwrap();
        assert!(offline_idx < online_idx, "{prompt}");
    }

    #[test]
    fn unavailable_plan_setup_prompt_asks_to_reinstall() {
        let mut plan = sample_plan("", "");
        plan.available = false;
        let prompt = build_setup_prompt_for_os(&plan, PromptOs::Posix);
        assert!(prompt.contains("reinstall Waylode"), "{prompt}");
        assert!(!prompt.contains("cargo build"), "{prompt}");
        assert!(!prompt.contains("mcp:install"), "{prompt}");
    }

    #[test]
    fn default_connect_options_keep_include_plugins_false() {
        let opts = ConnectOptions::default();
        assert!(!opts.include_plugins);
        assert_eq!(opts.plugin_operation, None);
    }

    #[test]
    fn include_plugins_plan_and_apply_installs_offline_cursor_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bundle = dir.path().join("Waylode.app/Contents/MacOS");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
        std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();

        let runner = NoopRunner;
        let none = |_: &str| None;
        let mut env = ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(bundle.join("waylode-mcp")),
            hook: Ok(bundle.join("waylode-hook")),
            find_tool: &none,
            runner: &runner,
            command_mode: CommandMode::Portable,
            path_env: Some(local_bin.clone().into_os_string()),
            allow_missing_path: false,
            agents_filter: Some(vec![IntegrationHost::Cursor]),
            claude_profiles: Vec::new(),
            include_plugins: false,
            plugin_operation: None,
            guards: Default::default(),
        };

        // Without include_plugins, no Plugin actions are emitted.
        let without = build_plan(&env);
        assert!(
            !without
                .actions
                .iter()
                .any(|a| a.kind == ConnectActionKind::Plugin),
            "{:?}",
            without.actions
        );
        assert!(!without.setup_prompt.is_empty());

        // With include_plugins: true, plugin:cursor is planned and applied offline.
        env.include_plugins = true;
        let plan = build_plan(&env);
        let cursor_plugin = plan
            .actions
            .iter()
            .find(|a| a.id == "plugin:cursor")
            .expect("plugin:cursor action");
        assert_eq!(cursor_plugin.kind, ConnectActionKind::Plugin);
        assert_eq!(cursor_plugin.state, ConnectActionState::Todo);

        // No duplicate link:waylode-mcp IDs when plugins are enabled.
        let mcp_link_count = plan
            .actions
            .iter()
            .filter(|a| a.id == "link:waylode-mcp")
            .count();
        assert_eq!(mcp_link_count, 1);

        let outcome = apply(&env);
        let plugin_res = outcome
            .results
            .iter()
            .find(|r| r.id == "plugin:cursor")
            .expect("plugin:cursor result");
        assert!(plugin_res.ok, "{}", plugin_res.message);
        assert!(home
            .join(".cursor/plugins/local/waylode/.waylode-managed")
            .is_file());

        let after_cursor = outcome
            .plan
            .actions
            .iter()
            .find(|a| a.id == "plugin:cursor")
            .expect("plugin:cursor after apply");
        assert_eq!(after_cursor.state, ConnectActionState::Done);
    }

    #[test]
    fn include_plugins_fails_closed_when_path_missing_or_plugin_dir_unowned() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bundle = dir.path().join("Waylode.app/Contents/MacOS");
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("waylode-mcp"), b"#!/bin/sh\n").unwrap();
        std::fs::write(bundle.join("waylode-hook"), b"#!/bin/sh\n").unwrap();

        let runner = NoopRunner;
        let none = |_: &str| None;

        // 1. Missing PATH fails closed with Blocked actions and copyable remediation commands.
        let missing_path_env = ConnectEnv {
            home: home.clone(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(bundle.join("waylode-mcp")),
            hook: Ok(bundle.join("waylode-hook")),
            find_tool: &none,
            runner: &runner,
            command_mode: CommandMode::Portable,
            path_env: Some(OsString::from("/usr/bin")),
            allow_missing_path: false,
            agents_filter: Some(vec![IntegrationHost::Cursor]),
            claude_profiles: Vec::new(),
            include_plugins: true,
            plugin_operation: None,
            guards: Default::default(),
        };
        let blocked_plan = build_plan(&missing_path_env);
        let path_step = blocked_plan
            .actions
            .iter()
            .find(|a| a.id == "path:local-bin")
            .expect("path:local-bin step");
        assert_eq!(path_step.kind, ConnectActionKind::Plugin);
        assert_eq!(path_step.state, ConnectActionState::Blocked);
        assert!(!path_step.commands.is_empty());

        let cursor_blocked = blocked_plan
            .actions
            .iter()
            .find(|a| a.id == "plugin:cursor")
            .expect("plugin:cursor step");
        assert_eq!(cursor_blocked.state, ConnectActionState::Blocked);
        assert!(!cursor_blocked.commands.is_empty());

        // 1b. Shadowed PATH fails closed with Blocked actions and remediation commands.
        let shadow_bin = dir.path().join("shadow-bin");
        std::fs::create_dir_all(&shadow_bin).unwrap();
        std::fs::write(
            shadow_bin.join(link_dest_name("waylode-mcp")),
            b"#!/bin/sh\n# stale",
        )
        .unwrap();
        let shadowed_path = std::env::join_paths([&shadow_bin, &local_bin]).unwrap();
        let shadowed_env = ConnectEnv {
            path_env: Some(shadowed_path),
            ..missing_path_env
        };
        let shadowed_plan = build_plan(&shadowed_env);
        let shadowed_path_step = shadowed_plan
            .actions
            .iter()
            .find(|a| a.id == "path:local-bin")
            .expect("path:local-bin shadowed step");
        assert_eq!(shadowed_path_step.state, ConnectActionState::Blocked);
        assert!(!shadowed_path_step.commands.is_empty());

        // 2. Unowned plugin directory (missing .waylode-managed) fails closed and is untouched on apply.
        let unowned_dir = home.join(".cursor/plugins/local/waylode");
        std::fs::create_dir_all(&unowned_dir).unwrap();
        std::fs::write(unowned_dir.join("custom.txt"), "keep me").unwrap();

        let unowned_env = ConnectEnv {
            path_env: Some(local_bin.into_os_string()),
            ..shadowed_env
        };
        let unowned_plan = build_plan(&unowned_env);
        let cursor_unowned = unowned_plan
            .actions
            .iter()
            .find(|a| a.id == "plugin:cursor")
            .expect("plugin:cursor step");
        assert_eq!(cursor_unowned.state, ConnectActionState::Blocked);
        assert!(!cursor_unowned.commands.is_empty());

        let outcome = apply(&unowned_env);
        let res = outcome
            .results
            .iter()
            .find(|r| r.id == "plugin:cursor")
            .expect("plugin:cursor result");
        assert!(!res.ok);
        assert_eq!(
            std::fs::read_to_string(unowned_dir.join("custom.txt")).unwrap(),
            "keep me"
        );
    }
}
