//! Connect an installed agent (Claude Code, Codex) to the Waylode MCP server.
//!
//! A DMG / installer ships `waylode-mcp` and `waylode-hook` inside the app
//! bundle and puts neither on `PATH`, so an agent cannot start them. This module
//! builds a PLAN (no side effects) and applies it only when the caller asks:
//!
//! 1. symlink (or on Windows, hard-link / copy) both binaries plus legacy
//!    `gitpulse-mcp` / `gitpulse-hook` compat links into `~/.local/bin` (never
//!    overwriting a regular file or a link that points somewhere else;
//!    idempotent when correct);
//! 2. register the `waylode` server with each agent CLI that is installed,
//!    through the agent's own `mcp add`, and clean any legacy `gitpulse` server
//!    registration through the agent's own `mcp remove` — never by editing its
//!    configuration by hand.
//!
//! The flags used come from the CLIs' own help on this machine:
//! `claude mcp add [options] <name> <commandOrUrl> [args...]` with
//! `-s, --scope <scope>` (local, user, project), and
//! `codex mcp add [OPTIONS] <NAME> (--url <URL> | -- <COMMAND>...)`.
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

const CLI_DEADLINE: Duration = Duration::from_secs(30);
const CLI_OUTPUT_CAP: usize = 64 * 1024;
const MESSAGE_CAP: usize = 600;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectActionKind {
    Link,
    Register,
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
}

/// The real runner: bounded by a deadline and an output cap.
pub struct BoundedCliRunner;

impl CliRunner for BoundedCliRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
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
    /// Where `cargo install` (so `bun run mcp:install`) puts binaries, to name
    /// an older copy that can shadow the link on PATH.
    pub cargo_bin: PathBuf,
    pub mcp: Result<PathBuf, String>,
    pub hook: Result<PathBuf, String>,
    pub find_tool: &'a dyn Fn(&str) -> Option<String>,
    pub runner: &'a dyn CliRunner,
}

type Agent = IntegrationHost;

const AGENTS: [Agent; 2] = [IntegrationHost::Claude, IntegrationHost::Codex];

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
        self.cli_program()
    }
    /// `claude mcp get <name>` / `codex mcp get <name> --json`.
    fn get_args_for(self, server_name: &str) -> Vec<String> {
        let mut args = vec!["mcp".into(), "get".into(), server_name.into()];
        if matches!(self, IntegrationHost::Codex) {
            args.push("--json".into());
        }
        args
    }
    /// Claude is registered at user scope so it applies in every project;
    /// Codex has no scope flag, its registry is the one `~/.codex/config.toml`.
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
        let mut line = format!("{} mcp remove {server_name}", self.key());
        if let (IntegrationHost::Claude, Some(scope)) = (self, scope) {
            line.push_str(" -s ");
            line.push_str(scope);
        }
        line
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

/// Why a link can be in place and still not be found. The app cannot read the
/// PATH of the shell an agent starts from (a GUI app's own PATH differs), so
/// it says what depends on it instead of guessing.
const PATH_NOTE: &str = "The MCP registration uses the full path and works either way; \
     Claude Code hooks call waylode-hook by name, so ~/.local/bin must be on your shell's PATH.";

/// Whether `path` lies inside a macOS App Translocation mount.
fn is_translocated(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == std::ffi::OsStr::new("AppTranslocation"))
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
fn inspect_link(dest: &Path, source: &Path) -> (ConnectActionState, String, Vec<String>) {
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
                    format!("Already installed for this app. {PATH_NOTE}"),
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

/// Whether an enabled Claude Code plugin already provides the server.
enum PluginServer {
    None,
    /// The providing plugin's id, e.g. `gitpulse@gitpulse`.
    Provided(String),
    Unknown(String),
}

/// Reads `claude plugin list --json` (no server is started, unlike
/// `claude mcp list`). A plugin counts when it is enabled and serves a server
/// named `gitpulse` or one whose command is `gitpulse-mcp`.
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

fn claude_plugin_server_from_list(plugins: &[serde_json::Value]) -> PluginServer {
    let serves_waylode = |servers: &serde_json::Map<String, serde_json::Value>| {
        servers.iter().any(|(name, server)| {
            name == SERVER_NAME
                || name == LEGACY_SERVER_NAME
                || server
                    .get("command")
                    .and_then(|c| c.as_str())
                    .and_then(|c| Path::new(c).file_name())
                    .is_some_and(|f| {
                        f == "waylode-mcp"
                            || f == "waylode-mcp.exe"
                            || f == "gitpulse-mcp"
                            || f == "gitpulse-mcp.exe"
                    })
        })
    };
    plugins
        .iter()
        .find(|p| {
            p.get("enabled").and_then(|e| e.as_bool()) == Some(true)
                && p.get("mcpServers")
                    .and_then(|m| m.as_object())
                    .is_some_and(serves_waylode)
        })
        .map(|p| {
            PluginServer::Provided(
                p.get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("a Waylode plugin")
                    .to_string(),
            )
        })
        .unwrap_or(PluginServer::None)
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

fn is_waylode_server_command(found: &str, expected: &str) -> bool {
    same_file(Path::new(found), Path::new(expected))
        || matches!(
            Path::new(found).file_name().and_then(|n| n.to_str()),
            Some("waylode-mcp" | "waylode-mcp.exe")
        )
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

fn write_mcp_json_root(path: &Path, root: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let mut rendered = serde_json::to_string_pretty(root)
        .map_err(|e| format!("could not serialize {}: {e}", path.display()))?;
    rendered.push('\n');
    devmap_query::write_atomic(path, rendered.as_bytes())
        .map(|_| ())
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Builds a Cursor `~/.cursor/mcp.json` server entry, setting
/// `WAYLODE_MCP_NO_DEVMAP=1` when standalone `devmap mcp` is co-installed.
fn cursor_mcp_server_entry(command: &str, suppress_devmap: bool) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "command": command,
        "args": [],
    });
    if suppress_devmap {
        entry["env"] = serde_json::json!({ "WAYLODE_MCP_NO_DEVMAP": "1" });
    }
    entry
}

fn inspect_cursor_mcp(env: &ConnectEnv, command: &str, actions: &mut Vec<ConnectAction>) {
    let cursor_dir = env.home.join(".cursor");
    let mcp_json = cursor_dir.join("mcp.json");
    if !cursor_dir.is_dir() && !mcp_json.exists() {
        return;
    }
    let parsed = match read_mcp_json_root(&mcp_json) {
        Ok(parsed) => parsed,
        Err(why) => {
            actions.push(ConnectAction {
                id: "register:cursor".into(),
                kind: ConnectActionKind::Register,
                agent: Some("cursor".into()),
                title: "Register with Cursor".into(),
                target: mcp_json.to_string_lossy().into_owned(),
                state: ConnectActionState::Blocked,
                detail: format!("Left alone: {why}"),
                commands: Vec::new(),
            });
            return;
        }
    };
    let servers = parsed
        .as_ref()
        .and_then(|v| v.get("mcpServers"))
        .and_then(|s| s.as_object());
    let has_devmap = has_local_devmap_binary(env) || servers.is_some_and(json_servers_have_devmap);
    let existing = servers.and_then(|s| s.get(SERVER_NAME));
    let (state, detail) = match existing {
        None => (
            ConnectActionState::Todo,
            if has_devmap {
                format!(
                    "Adds `{SERVER_NAME}` to {} with WAYLODE_MCP_NO_DEVMAP=1 because co-installed devmap mcp was detected.",
                    mcp_json.display()
                )
            } else {
                format!("Adds `{SERVER_NAME}` to {}.", mcp_json.display())
            },
        ),
        Some(entry) => {
            let found_cmd = entry
                .get("command")
                .and_then(|c| c.as_str())
                .unwrap_or_default();
            if found_cmd.is_empty() || !is_waylode_server_command(found_cmd, command) {
                (
                    ConnectActionState::Blocked,
                    format!(
                        "Left alone: {SERVER_NAME} is already configured in {} as `{found_cmd}`.",
                        mcp_json.display()
                    ),
                )
            } else if has_devmap && !json_server_has_no_devmap_env(entry) {
                (
                    ConnectActionState::Todo,
                    format!(
                        "Sets WAYLODE_MCP_NO_DEVMAP=1 on `{SERVER_NAME}` in {} because co-installed devmap mcp was detected.",
                        mcp_json.display()
                    ),
                )
            } else if has_devmap {
                (
                    ConnectActionState::Done,
                    format!(
                        "Already configured in {} with WAYLODE_MCP_NO_DEVMAP=1.",
                        mcp_json.display()
                    ),
                )
            } else {
                (
                    ConnectActionState::Done,
                    format!("Already configured in {}.", mcp_json.display()),
                )
            }
        }
    };
    actions.push(ConnectAction {
        id: "register:cursor".into(),
        kind: ConnectActionKind::Register,
        agent: Some("cursor".into()),
        title: "Register with Cursor".into(),
        target: mcp_json.to_string_lossy().into_owned(),
        state,
        detail,
        commands: Vec::new(),
    });
}

fn apply_cursor_mcp(env: &ConnectEnv) -> Result<(), String> {
    let mcp = env.mcp.as_ref().map_err(Clone::clone)?;
    let command = mcp.to_string_lossy().into_owned();
    let mcp_json = env.home.join(".cursor").join("mcp.json");
    let mut root =
        read_mcp_json_root(&mcp_json)?.unwrap_or_else(|| serde_json::json!({ "mcpServers": {} }));
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| format!("{} must be a JSON object", mcp_json.display()))?;
    let servers = root_obj
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("{}: `mcpServers` must be a JSON object", mcp_json.display()))?;
    let has_devmap = has_local_devmap_binary(env) || json_servers_have_devmap(servers);
    if let Some(existing) = servers.get_mut(SERVER_NAME) {
        let found_cmd = existing
            .get("command")
            .and_then(|c| c.as_str())
            .unwrap_or_default();
        if found_cmd.is_empty() || !is_waylode_server_command(found_cmd, &command) {
            return Err(format!(
                "{SERVER_NAME} is already configured in {} as `{found_cmd}`",
                mcp_json.display()
            ));
        }
        if has_devmap && !json_server_has_no_devmap_env(existing) {
            let entry_obj = existing.as_object_mut().ok_or_else(|| {
                format!("{}: `{SERVER_NAME}` must be an object", mcp_json.display())
            })?;
            let env_obj = entry_obj
                .entry("env")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .ok_or_else(|| {
                    format!(
                        "{}: `{SERVER_NAME}.env` must be an object",
                        mcp_json.display()
                    )
                })?;
            env_obj.insert("WAYLODE_MCP_NO_DEVMAP".into(), serde_json::json!("1"));
            write_mcp_json_root(&mcp_json, &root)?;
        }
    } else {
        servers.insert(
            SERVER_NAME.into(),
            cursor_mcp_server_entry(&command, has_devmap),
        );
        write_mcp_json_root(&mcp_json, &root)?;
    }
    Ok(())
}

fn antigravity_mcp_paths(home: &Path) -> [(String, PathBuf); 3] {
    let gemini_config = home.join(".gemini").join("config");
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
    let global_cfg = env
        .home
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");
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

    for (slug, cfg_path) in antigravity_mcp_paths(&env.home) {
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
    let cfg_path = antigravity_mcp_paths(&env.home)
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
        Agent::Cursor => None,
    };
    let scope = match agent {
        Agent::Claude => claude_scope(&run.output),
        Agent::Codex | Agent::Cursor => None,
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
    };
    // Without an absolute home every link path would resolve against the
    // process's working directory, so refuse rather than write there.
    if !env.home.is_absolute() {
        plan.reason = "Waylode could not find your home directory (HOME is unset or not an \
                       absolute path), so it will not create links or register anything."
            .into();
        return plan;
    }
    // A quarantined app opened from Downloads runs from a randomized
    // App Translocation mount that disappears after quit; links and
    // registrations pointing there would break on the next launch.
    if let Some(moved) = [&env.mcp, &env.hook]
        .into_iter()
        .flatten()
        .find(|path| is_translocated(path))
    {
        plan.reason = format!(
            "Waylode is running from a temporary macOS App Translocation location ({}). Move \
             Waylode.app into /Applications, open it from there, then connect your agent.",
            moved.display()
        );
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
            plan.agent_commands.push(AgentCommand {
                agent: agent.key().to_string(),
                label: agent.label().to_string(),
                add: shell_words(agent.key(), &agent.add_args(&command)),
                verify: format!("{} mcp list", agent.key()),
            });
            let Some(program) = host_cli_program(&cli_statuses, agent).map(str::to_string) else {
                continue;
            };
            plan.agents_found.push(agent.key().to_string());
            let add_line = shell_words(agent.key(), &agent.add_args(&command));
            let registered = registration_for(agent, SERVER_NAME, &program, env.runner, &command);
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
                IntegrationHost::Codex | IntegrationHost::Cursor => PluginServer::None,
            };
            devmap_checks.push((agent, program.clone(), claude_plugins));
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
                    Registration::Current { scope } | Registration::Different { scope, .. },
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
                kind: ConnectActionKind::Register,
                agent: Some(agent.key().to_string()),
                title: format!("Register with {}", agent.label()),
                target: add_line,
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
        for (agent, program, claude_plugins) in devmap_checks {
            if !has_coinstalled_devmap(env, agent, &program, claude_plugins.as_deref()) {
                continue;
            }
            let plain_add = shell_words(agent.key(), &agent.add_args(&command));
            let env_add = shell_words(agent.key(), &agent.add_args_with_env(&command, true));
            if let Some(cmd_entry) = plan
                .agent_commands
                .iter_mut()
                .find(|entry| entry.agent == agent.key())
            {
                cmd_entry.add = env_add.clone();
            }
            let action_id = format!("register:{}", agent.key());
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
        inspect_cursor_mcp(env, &command, &mut plan.actions);
        inspect_antigravity_mcp(env, &mut plan.actions);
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
        std::os::unix::fs::symlink(source, dest)
            .map_err(|e| format!("could not link {}: {e}", dest.display()))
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
                        if action.id == "register:cursor" {
                            apply_cursor_mcp(env)
                        } else if action.id.starts_with("dedup:antigravity:") {
                            apply_antigravity_dedup(env, action)
                        } else if action.id.starts_with("cleanup-legacy:") {
                            apply_cleanup_legacy(env, action)
                        } else {
                            apply_register(env, action)
                        }
                    }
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
    let program = crate::devmap::probe_host_cli_with(agent, env.find_tool)
        .program
        .ok_or_else(|| format!("{} is no longer installed", agent.label()))?;
    let command = env
        .mcp
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let scope = match registration_for(agent, LEGACY_SERVER_NAME, &program, env.runner, &command) {
        Registration::Current { scope } => scope,
        Registration::Different { scope, command } if is_legacy_mcp_command(&command) => scope,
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

fn apply_register(env: &ConnectEnv, action: &ConnectAction) -> Result<(), String> {
    let key = action.agent.as_deref().unwrap_or_default();
    let agent = AGENTS
        .into_iter()
        .find(|a| a.key() == key)
        .ok_or_else(|| format!("unknown agent {key}"))?;
    let program = crate::devmap::probe_host_cli_with(agent, env.find_tool)
        .program
        .ok_or_else(|| format!("{} is no longer installed", agent.label()))?;
    let mcp = env.mcp.as_ref().map_err(Clone::clone)?;
    let suppress_devmap = has_coinstalled_devmap(env, agent, &program, None);
    let run = env.runner.run(
        &program,
        &agent.add_args_with_env(&mcp.to_string_lossy(), suppress_devmap),
    )?;
    if run.success {
        Ok(())
    } else {
        Err(format!("{} refused: {}", agent.label(), run.output.trim()))
    }
}

/// The plan for this machine and this running app.
pub fn plan_for_this_app() -> ConnectPlan {
    with_real_env(build_plan)
}

/// Applies the plan for this machine and this running app.
pub fn apply_for_this_app() -> ConnectOutcome {
    with_real_env(apply)
}

fn with_real_env<T>(f: impl FnOnce(&ConnectEnv) -> T) -> T {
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
    let env = ConnectEnv {
        home,
        cargo_bin,
        mcp,
        hook,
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
            cargo_bin: home.join(".cargo/bin"),
            mcp: Ok(bundle.join("waylode-mcp")),
            hook: Ok(bundle.join("waylode-hook")),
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
