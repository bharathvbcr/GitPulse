// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Putting `waylode-hook` on every Claude Code session Waylode launches.
//!
//! The shipped plugin (`plugins/waylode/hooks/hooks.json`) runs the hook, but
//! only in a Claude Code configuration directory that enables the plugin. A
//! session launched under `CLAUDE_CONFIG_DIR=~/.claude-chandra` has no hooks at
//! all, so the command gate never sees what that agent runs and the notifier
//! hears only a bell. Waylode already passes every launch a session-scoped
//! `--settings` object ([`super::terminal_command::notify_flags`]); this adds
//! the plugin's gate and notification hooks ([`INJECTED_EVENTS`]) to it.
//!
//! What Claude Code's documentation says, and what follows from it
//! (<https://code.claude.com/docs/en/cli-reference> and `/hooks`):
//!
//! * `--settings` takes "a settings JSON file or an inline JSON string" whose
//!   values "override the same keys in your `settings.json` files"; keys left
//!   out keep their file-based values.
//! * "Hook entries merge across settings levels rather than replacing each
//!   other", so an injected `hooks` key adds to the user's hooks.
//! * "If you define the same handler in more than one settings file, it runs
//!   once. A plugin's or skill's copy of the same handler stays separate."
//!   So a session whose configuration also enables the plugin runs the hook
//!   twice. That configuration cannot be known here: a shell wrapper may set
//!   `CLAUDE_CONFIG_DIR` after Waylode hands over the command line, and a
//!   guess that the plugin is enabled leaves the session ungated — the very
//!   case this exists for. So the hook always goes on, and the hook itself
//!   makes the second run harmless: every check is a read, both copies reach
//!   the same decision, an identical warning for one call is said once
//!   (`hooks::advisory_once`), and a notification said twice is folded by the
//!   order book (`alerts::intake::OrderBook::repeats`).
//!
//! The hook entries are not written out a second time here: they are the
//! plugin manifest's own `PreToolUse` entries with the bare `waylode-hook`
//! name replaced by the absolute path of the binary Waylode ships beside
//! itself. A bare name is not reachable from the released app's PATH, and a
//! mistyped path in settings leaves the gate silently disabled, which is why
//! a missing binary is reported rather than injected.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Map, Value};

/// The plugin's hook manifest: the one owner of which hooks run and when.
const PLUGIN_HOOKS: &str = include_str!("../../../plugins/waylode/hooks/hooks.json");

/// The hook events injected on every launch, by the plugin manifest's own name
/// for each.
///
/// `PreToolUse` is the safety gate. `SessionStart`, `UserPromptSubmit`, and
/// `PostToolUse` carry `waylode-hook peer-inbox` (`timeout: 5`), injecting
/// pending peer or human-confirmed mailbox messages at `0ms` hook boundaries
/// in trusted repos (for `SessionStart`, only `peer-inbox` is injected —
/// `session-brief` stays with the plugin / Settings copy).
/// The remaining entries are the notification hooks that say what a session is
/// doing: a question asked (`PermissionRequest`), a tool run (`PostToolUse`,
/// `PostToolUseFailure`), a prompt answered (`UserPromptSubmit`), a turn ended
/// (`Stop`) and a session ended (`SessionEnd`). Without them a Claude launched
/// under a configuration that does not enable the plugin reports only a bell,
/// which says something happened and never what, and stays "signalled" until
/// someone types. `waylode-hook notify` writes nothing to stdout, so it can
/// neither allow nor deny anything; `peer-inbox` claims one-shot mailbox files
/// under `flock`, so dual plugin + `--settings` loading never double-delivers.
///
/// `Stop` also carries `waylode-hook deliver`, the `asyncRewake` entry that
/// lets a person's message reach an idle session (`hooks::deliver`). It rides
/// in with the rest of `Stop`'s manifest entries, unchanged but for the binary's
/// path: its `timeout` (1800 s) and `asyncRewake` are the manifest's own, and
/// `the_stop_event_carries_the_waiter_in_the_manifest_and_in_every_launch`
/// holds both copies to them. Two copies of it can run for one stop; the
/// mailbox's one-use claim is what keeps that to one wake.
///
/// On Unix launches where the `waylode@waylode` plugin is NOT enabled in the
/// active Claude config directory (`CLAUDE_CONFIG_DIR` or `~/.claude`),
/// [`settings_hooks_for_launch`] also injects `WorktreeCreate` and
/// `WorktreeRemove` (`PLUGIN_LESS_WORKTREE_EVENTS`) so plugin-less / alt-profile
/// Claude sessions still get Waylode worktree provisioning without duplicating
/// those hooks when the plugin is already active.
///
/// Left to the plugin: the `Notification` matchers and `StopFailure`, which
/// are banners, and `SessionStart`'s `session-brief`.
const INJECTED_EVENTS: [&str; 8] = [
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "UserPromptSubmit",
    "Stop",
    "SessionStart",
    "SessionEnd",
];

/// Worktree lifecycle events injected on Unix launches only when the Waylode
/// plugin is not enabled in the active Claude profile (avoiding duplicate
/// `WorktreeCreate`/`WorktreeRemove` invocations when the plugin already owns them).
const PLUGIN_LESS_WORKTREE_EVENTS: [&str; 2] = ["WorktreeCreate", "WorktreeRemove"];

/// The `timeout` of the injected `SessionEnd` hook, in seconds.
///
/// The hooks reference (<https://code.claude.com/docs/en/hooks>) says:
/// "`SessionEnd` hooks share a 1.5-second budget; if your settings set a longer
/// per-hook `timeout`, Claude Code raises the budget to match, up to 60
/// seconds." A `timeout: 5` on `SessionEnd` would be a promise to hold every
/// exit of that session open for up to 5 s whenever the hook is slow, so the
/// plugin manifest's copy has the same 1 s (`hooks::notify_input_tests` and
/// `plugin-contract.test.ts` fail if either exceeds 1.5 s). The docs do not
/// say `SessionEnd` takes `async: true` (they say an async hook is killed at
/// teardown in `-p` mode and give no list of events), so this does not rely
/// on it: both copies ask for less than the default budget, so neither ever
/// raises it. The report is a few
/// milliseconds when GitPulse is up; a slow one is lost, and the process-exit
/// `session_ended` GitPulse records itself covers the session.
pub(crate) const SESSION_END_TIMEOUT_SECS: u64 = crate::hooks::SESSION_END_HOST_TIMEOUT.as_secs();

/// The name the plugin manifest invokes the hook by.
const HOOK_NAME: &str = "waylode-hook";

/// The manifest's matcher for the command gate's `PreToolUse` group.
const COMMAND_GATE_MATCHER: &str = "^Bash$";

/// What a launch does about the hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookInjection {
    /// Put the hook on this launch, run from this binary.
    Inject(PathBuf),
    /// The provider takes no hooks.
    NotApplicable,
    /// There is no binary that can be used, for the reason given. A terminal
    /// launch goes ahead without the hook and the reason is reported.
    BinaryMissing(String),
}

impl HookInjection {
    /// The binary to inject, if this launch injects.
    pub(crate) fn binary(&self) -> Option<&Path> {
        match self {
            Self::Inject(path) => Some(path),
            _ => None,
        }
    }
}

/// Whether `path` is a file this user could execute.
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// How long the binary has to say what it is.
const IDENTIFY_WITHIN: Duration = Duration::from_secs(5);
/// Most answers [`identified`] remembers before it forgets them all.
const MAX_IDENTIFIED: usize = 32;

/// What tells one file at a path from another: when it last changed, and its size.
type FileStamp = (i64, i64, u64);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.ctime(), metadata.ctime_nsec(), metadata.len()))
    }
    #[cfg(not(unix))]
    {
        let changed = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((
            i64::try_from(changed.as_secs()).ok()?,
            i64::from(changed.subsec_nanos()),
            metadata.len(),
        ))
    }
}

/// Whether `--version` printed this program's name and serves the checking hooks
/// ([`crate::hooks::identity`]).
fn names_this_hook(printed: &[u8]) -> bool {
    let printed = String::from_utf8_lossy(printed);
    printed.starts_with("waylode-hook ")
        && printed
            .lines()
            .filter_map(|line| line.strip_prefix("subcommands: "))
            .any(|served| {
                crate::hooks::INJECTED_SUBCOMMANDS
                    .iter()
                    .all(|needed| served.split(", ").any(|name| name == *needed))
            })
}

/// What a program turned out to be when asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Asked {
    /// It identified itself, and says whether its secret scans answer the hook
    /// files.
    Hook { answers_scan: bool },
    /// Certainly not the hook: no program there, or it says something else.
    NotTheHook(&'static str),
    /// It could not be asked this time: not started, timed out or killed.
    NoAnswer(String),
}

/// Runs the program at `path` to hear what it is. Only an identification is
/// remembered, for the file as it is now; anything else is asked again.
pub(crate) fn ask(path: &Path) -> Asked {
    static SEEN: Mutex<BTreeMap<PathBuf, (FileStamp, bool)>> = Mutex::new(BTreeMap::new());
    if !path.is_absolute() {
        return Asked::NotTheHook("is not an absolute path");
    }
    if !is_executable_file(path) {
        return Asked::NotTheHook("is not an executable file");
    }
    let Some(stamp) = file_stamp(path) else {
        return Asked::NoAnswer("its file could not be read".to_owned());
    };
    let remembered = SEEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .copied();
    if let Some((_, answers_scan)) = remembered.filter(|(at, _)| *at == stamp) {
        return Asked::Hook { answers_scan };
    }
    let Some(program) = path.to_str() else {
        return Asked::NotTheHook("has a path that is not UTF-8");
    };
    let run = match crate::engine::process::capture_command(
        program,
        &["--version"],
        None,
        IDENTIFY_WITHIN,
        &[],
    ) {
        Ok(run) if run.success => run,
        Ok(run) => return Asked::NoAnswer(format!("it ended with status {}", run.status_code)),
        Err(e) => return Asked::NoAnswer(e.message().to_owned()),
    };
    if !names_this_hook(&run.stdout) {
        return Asked::NotTheHook("did not identify itself as waylode-hook");
    }
    let answers_scan = String::from_utf8_lossy(&run.stdout)
        .lines()
        .any(|line| line == crate::hooks::SCAN_ANSWER_LINE);
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() >= MAX_IDENTIFIED {
        seen.clear();
    }
    seen.insert(path.to_path_buf(), (stamp, answers_scan));
    Asked::Hook { answers_scan }
}

fn identified(path: &Path) -> Result<(), String> {
    match ask(path) {
        Asked::Hook { .. } => Ok(()),
        Asked::NotTheHook(why) => Err(why.to_owned()),
        Asked::NoAnswer(why) => Err(format!("could not be run ({why})")),
    }
}

/// [`identified`] for an agent's terminal: a program that could not be asked, as
/// on a busy machine, is used all the same. It is the one at the place Waylode
/// names, and without it the agent would run unchecked until it ends.
fn not_another_program(path: &Path) -> Result<(), String> {
    match ask(path) {
        Asked::Hook { .. } => Ok(()),
        Asked::NotTheHook(why) => Err(why.to_owned()),
        Asked::NoAnswer(why) => {
            log::warn!(
                target: "workbench",
                "{} did not say what it is ({why}); an agent's terminal uses it all the same",
                path.display()
            );
            Ok(())
        }
    }
}

/// Why the file at `path` cannot be the hook, `identify` having the last word.
fn unusable(path: &Path, identify: impl Fn(&Path) -> Result<(), String>) -> Option<String> {
    if !path.is_absolute() {
        return Some("is not an absolute path".to_owned());
    }
    if !is_executable_file(path) {
        return Some("is not an executable file".to_owned());
    }
    identify(path).err()
}

/// The hook binary: `WAYLODE_HOOK_PATH` (or legacy `GITPULSE_HOOK_PATH`), else
/// the one beside this executable (the app bundle's `Contents/MacOS`, or
/// `target/<profile>` in development) — the way the app finds `waylode-mcp`.
/// It counts only at an absolute path and once `identify` accepts it.
/// An explicit path that does not ends the search rather than falling through to
/// a different binary than the one asked for.
fn resolve_binary(
    explicit: Option<&Path>,
    exe: Option<&Path>,
    identify: impl Fn(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    if let Some(explicit) = explicit {
        return match unusable(explicit, identify) {
            None => Ok(explicit.to_path_buf()),
            Some(why) => Err(format!(
                "WAYLODE_HOOK_PATH is {}, which {why}",
                explicit.display()
            )),
        };
    }
    let name = if cfg!(windows) {
        "waylode-hook.exe"
    } else {
        HOOK_NAME
    };
    let path = exe
        .and_then(Path::parent)
        .map(|dir| dir.join(name))
        .ok_or("this app's own path could not be determined")?;
    if !is_executable_file(&path) {
        return Err(format!("{HOOK_NAME} is not at {}", path.display()));
    }
    match unusable(&path, identify) {
        None => Ok(path),
        Some(why) => Err(format!("{HOOK_NAME} at {} {why}", path.display())),
    }
}

/// The hook binary, once it has said what it is.
pub(crate) fn identified_binary() -> Result<PathBuf, String> {
    binary_by(identified)
}

fn binary_by(identify: impl Fn(&Path) -> Result<(), String>) -> Result<PathBuf, String> {
    let explicit = explicit_binary();
    let exe = std::env::current_exe().ok();
    resolve_binary(explicit.as_deref(), exe.as_deref(), identify)
}

/// Whether there is a program where the hook is looked for that may yet be it:
/// it could not be asked just now.
pub(crate) fn helper_may_be_there() -> bool {
    let name = if cfg!(windows) {
        "waylode-hook.exe"
    } else {
        HOOK_NAME
    };
    explicit_binary()
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            Some(exe.parent()?.join(name))
        })
        .is_some_and(|path| !matches!(ask(&path), Asked::NotTheHook(_)))
}

fn explicit_binary() -> Option<PathBuf> {
    crate::env_compat::var_os_compat("WAYLODE_HOOK_PATH", "GITPULSE_HOOK_PATH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// The pure decision: inject the binary that was found, or say why not.
pub(crate) fn decide(binary: Result<PathBuf, String>) -> HookInjection {
    match binary {
        Ok(path) => HookInjection::Inject(path),
        Err(reason) => HookInjection::BinaryMissing(reason),
    }
}

/// How collision-guard protection attaches to a launched provider session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollisionGuardTransport {
    /// Claude Code inline `--settings '{"hooks": ...}'` injection.
    ClaudeSettings,
    /// Cursor `preToolUse` plugin hook (`cursor-hooks.json`) + local `pre-push` gate.
    CursorPluginAndPrePush,
    /// Providers without active `PreToolUse` hook gating (`agy` / `antigravity`
    /// while IDE `<= 2.32.1` / CLI `1.x` canary stays disabled, plus `codex`,
    /// `gemini`, and `opencode`): enforced deterministically via an installable
    /// local git `pre-push` collision gate.
    LocalPrePushGate,
}

/// Maps a provider name to its collision-guard enforcement transport.
pub(crate) fn collision_guard_transport(provider: &str) -> Option<CollisionGuardTransport> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(CollisionGuardTransport::ClaudeSettings),
        "cursor" | "cursor-agent" => Some(CollisionGuardTransport::CursorPluginAndPrePush),
        "agy" | "antigravity" | "codex" | "gemini" | "gemini-cli" | "opencode" | "acp" => {
            Some(CollisionGuardTransport::LocalPrePushGate)
        }
        _ => None,
    }
}

/// Resolves the `waylode-hook` binary for the terminal of any provider supported
/// by [`collision_guard_transport`] (Claude Code, Cursor, Antigravity, Codex,
/// Gemini CLI, and OpenCode). A program that gave no answer is used
/// ([`not_another_program`]).
///
/// A missing binary is logged here, once per launch, because nothing else
/// will say so: the launch proceeds and the agent runs ungated.
pub(crate) fn for_collision_guard(provider: &str) -> HookInjection {
    if collision_guard_transport(provider).is_none() {
        return HookInjection::NotApplicable;
    }
    let decision = decide(binary_by(not_another_program));
    if let HookInjection::BinaryMissing(reason) = &decision {
        log::warn!(
            target: "workbench",
            "{provider} launches without the Waylode collision guard binary: {reason}"
        );
    }
    decision
}

/// Providers that receive Waylode's pre-execution shell wrapper
/// (`waylode-shell-gate` via `SHELL`) when the hook binary is verified.
pub(crate) fn uses_shell_gate(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "codex" | "grok" | "acp"
    )
}

/// Whether `provider` receives either Claude `--settings` hooks or the
/// `waylode-shell-gate` shell wrapper.
pub(crate) fn supports_command_gate(provider: &str) -> bool {
    provider.trim().eq_ignore_ascii_case("claude") || uses_shell_gate(provider)
}

/// What `provider`'s chat thread does about command-gate hook/shim injection.
/// Claude Code accepts inline `--settings` hooks; local `codex`, `grok`, and
/// `acp` receive the `waylode-shell-gate` shell wrapper shim. The binary has
/// to have said what it is: without it a thread runs unchecked and says so.
#[cfg(any(feature = "gui", test))]
pub(crate) fn for_launch(provider: &str) -> HookInjection {
    if !supports_command_gate(provider) {
        return HookInjection::NotApplicable;
    }
    decide(identified_binary())
}

/// The command-gate injection for a terminal whose start has already looked
/// for the collision guard's binary, so that a program slow to answer is asked
/// once.
pub(crate) fn launch_from(provider: &str, found: &HookInjection) -> HookInjection {
    if !supports_command_gate(provider) {
        return HookInjection::NotApplicable;
    }
    match found {
        HookInjection::NotApplicable => {
            if provider.trim().eq_ignore_ascii_case("claude") {
                for_collision_guard(provider)
            } else {
                decide(binary_by(not_another_program))
            }
        }
        found => found.clone(),
    }
}

/// Materializes the `waylode-shell-gate` shim and returns the `SHELL` /
/// `WAYLODE_SHELL_GATE_REAL_SHELL` environment overrides for a local
/// non-Claude provider (`codex`, `grok`, `acp`).
pub(crate) fn shell_gate_env(
    provider: &str,
    hook: &HookInjection,
) -> Result<Vec<(String, String)>, String> {
    let config_dir = crate::path_layout::state_dir();
    let current_shell = std::env::var_os("SHELL");
    let existing_real = std::env::var_os(crate::hooks::shell_gate::REAL_SHELL_ENV);
    shell_gate_env_in(
        provider,
        hook,
        config_dir.as_deref(),
        current_shell.as_deref(),
        existing_real.as_deref(),
    )
}

/// [`shell_gate_env`] with explicit directory and shell inputs for testing.
pub(crate) fn shell_gate_env_in(
    provider: &str,
    hook: &HookInjection,
    config_dir: Option<&Path>,
    current_shell: Option<&std::ffi::OsStr>,
    existing_real: Option<&std::ffi::OsStr>,
) -> Result<Vec<(String, String)>, String> {
    if !uses_shell_gate(provider) {
        return Ok(Vec::new());
    }
    match hook {
        HookInjection::Inject(binary) => crate::hooks::shell_gate::launch_env_for_binary(
            config_dir,
            binary,
            current_shell,
            existing_real,
        ),
        HookInjection::BinaryMissing(reason) => Err(reason.clone()),
        HookInjection::NotApplicable => Ok(Vec::new()),
    }
}

/// POSIX single-quoting, so a path with spaces or quotes stays one word of
/// the shell command a hook runs as. Windows hooks are never shell form (see
/// [`settings_hooks_for`]), so this is the only quoting there is.
fn shell_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', r"'\''"))
}

/// Returns whether the `waylode@waylode` plugin is enabled AND its installed
/// `hooks/hooks.json` exists on disk under `config_dir`. Legacy `gitpulse@gitpulse`
/// is intentionally ignored so stale legacy profiles still get injected hooks.
/// Fails closed (`false`) on any missing or unreadable config file.
pub(crate) fn waylode_plugin_enabled_in(config_dir: &Path) -> bool {
    matches!(waylode_plugin_hooks_in(config_dir), Ok(Some(hooks)) if hooks.is_file())
}

/// Where the enabled `waylode@waylode` plugin of the Claude Code profile
/// `config_dir` keeps its hooks file; `None` when it is not enabled there, and
/// an error when the profile's files cannot be read.
pub(crate) fn waylode_plugin_hooks_in(config_dir: &Path) -> Result<Option<PathBuf>, String> {
    let read = |path: PathBuf| -> Result<Option<Value>, String> {
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    let Some(settings) = read(config_dir.join("settings.json"))? else {
        return Ok(None);
    };
    let enabled = settings
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .and_then(|map| map.get("waylode@waylode"))
        .and_then(Value::as_bool)
        == Some(true);
    if !enabled {
        return Ok(None);
    }
    let Some(installed) = read(config_dir.join("plugins").join("installed_plugins.json"))? else {
        return Ok(None);
    };
    let entry = installed
        .get("plugins")
        .and_then(|p| p.get("waylode@waylode"))
        .or_else(|| installed.get("waylode@waylode"));
    let install_path = match entry {
        Some(Value::Array(items)) => items
            .first()
            .and_then(|item| item.get("installPath"))
            .and_then(Value::as_str),
        Some(Value::Object(map)) => map.get("installPath").and_then(Value::as_str),
        _ => None,
    };
    Ok(install_path.map(|path| Path::new(path).join("hooks").join("hooks.json")))
}

fn active_claude_config_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".claude"))
}

/// The `hooks` value for a `--settings` object: the plugin manifest's
/// injected events with the hook invoked by absolute path, adding Unix
/// `WorktreeCreate`/`WorktreeRemove` hooks when the `waylode@waylode` plugin
/// is not enabled in the active Claude profile.
pub(crate) fn settings_hooks(binary: &Path) -> Result<Value, String> {
    let plugin_enabled =
        active_claude_config_dir().is_some_and(|dir| waylode_plugin_enabled_in(&dir));
    settings_hooks_for_launch(binary, cfg!(windows), plugin_enabled)
}

/// [`settings_hooks`] parameterized over platform (`windows`) and whether the
/// `waylode@waylode` plugin is already enabled in the target Claude profile.
pub(crate) fn settings_hooks_for_launch(
    binary: &Path,
    windows: bool,
    plugin_enabled: bool,
) -> Result<Value, String> {
    let mut hooks = settings_hooks_for(binary, windows)?;
    if windows || plugin_enabled {
        return Ok(hooks);
    }
    let manifest: Value = serde_json::from_str(PLUGIN_HOOKS)
        .map_err(|e| format!("the plugin hook manifest is not JSON: {e}"))?;
    let events = manifest
        .get("hooks")
        .and_then(Value::as_object)
        .ok_or("the plugin hook manifest has no hooks object")?;
    let binary_str = binary.to_string_lossy();
    let quoted = shell_quote(&binary_str);
    let prefix = format!("{HOOK_NAME} ");
    let Some(out) = hooks.as_object_mut() else {
        return Ok(hooks);
    };
    for event in PLUGIN_LESS_WORKTREE_EVENTS {
        let mut groups = events
            .get(event)
            .cloned()
            .ok_or_else(|| format!("the plugin hook manifest has no {event} hooks"))?;
        let mut rewritten = 0;
        for group in groups.as_array_mut().into_iter().flatten() {
            for hook in group
                .get_mut("hooks")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                let command = hook
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let (bare, _) = crate::hooks::worktree::strip_launcher(&command);
                if let Some(rest) = bare.strip_prefix(&prefix) {
                    hook["command"] = json!(format!("{quoted} {rest}"));
                    rewritten += 1;
                }
            }
        }
        if rewritten == 0 {
            return Err(format!(
                "no {event} hook in the plugin manifest runs {HOOK_NAME}"
            ));
        }
        out.insert(event.to_owned(), groups);
    }
    Ok(hooks)
}

/// Core injected events (`INJECTED_EVENTS`) for the platform `windows` names,
/// with handler-for-handler parity between Unix and Windows.
///
/// On Windows each handler is made by the same generator as the hooks.json the
/// Settings page copies, [`crate::insights::windows_hook_handler`]: Claude
/// Code's documented exec form (`command` is the absolute path, `args` the
/// subcommand words, no shell), with `"onFailure": "block"` on the deciding
/// hooks (`collision-guard`, `command-gate`) and none on the notify-only ones
/// (`notify`, `deliver`, `peer-inbox`), whose loss costs a report, never a
/// verdict. Unix keeps the POSIX-quoted shell form.
pub(crate) fn settings_hooks_for(binary: &Path, windows: bool) -> Result<Value, String> {
    let manifest: Value = serde_json::from_str(PLUGIN_HOOKS)
        .map_err(|e| format!("the plugin hook manifest is not JSON: {e}"))?;
    let events = manifest
        .get("hooks")
        .and_then(Value::as_object)
        .ok_or("the plugin hook manifest has no hooks object")?;
    let binary = binary.to_string_lossy();
    let quoted = shell_quote(&binary);
    let prefix = format!("{HOOK_NAME} ");
    let mut out = Map::new();
    for event in INJECTED_EVENTS {
        let mut groups = events
            .get(event)
            .cloned()
            .ok_or_else(|| format!("the plugin hook manifest has no {event} hooks"))?;
        let mut rewritten = 0;
        for group in groups.as_array_mut().into_iter().flatten() {
            if let Some(hook_list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                // On SessionStart, inject `peer-inbox` and the start's report;
                // `session-brief` stays with the plugin / Settings copy so brief
                // notices are never duplicated.
                if event == "SessionStart" {
                    hook_list.retain(|hook| {
                        hook.get("command")
                            .and_then(Value::as_str)
                            .and_then(|c| c.strip_prefix(&prefix))
                            .is_some_and(|rest| {
                                rest == "peer-inbox" || rest == "notify session_start"
                            })
                    });
                }
                for hook in hook_list.iter_mut() {
                    let command = hook
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if let Some(rest) = command.strip_prefix(&prefix) {
                        if windows {
                            crate::insights::windows_hook_handler(hook, &binary, rest)?;
                        } else {
                            hook["command"] = json!(format!("{quoted} {rest}"));
                        }
                        if event == "SessionEnd" {
                            hook["timeout"] = json!(SESSION_END_TIMEOUT_SECS);
                        }
                        rewritten += 1;
                    }
                }
            }
        }
        if rewritten == 0 {
            return Err(format!(
                "no {event} hook in the plugin manifest runs {HOOK_NAME}"
            ));
        }
        out.insert(event.to_owned(), groups);
    }
    Ok(Value::Object(out))
}

/// The `hooks` value that carries the command gate and nothing else, for an
/// agent that is not in a terminal (Mavi).
///
/// The rest of [`INJECTED_EVENTS`] reports on a terminal tab, which a Mavi
/// thread is not. The collision guard is left out because best-of-N runs its
/// candidates on the same files in sibling worktrees on purpose; a chat gets
/// it from [`chat_thread_hooks`].
pub(crate) fn command_gate_hooks(binary: &Path) -> Result<Value, String> {
    command_gate_hooks_for(binary, cfg!(windows))
}

fn command_gate_hooks_for(binary: &Path, windows: bool) -> Result<Value, String> {
    let mut hooks = settings_hooks_for(binary, windows)?;
    let groups: Vec<Value> = hooks
        .get_mut("PreToolUse")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default()
        .into_iter()
        .filter(|group| group.get("matcher").and_then(Value::as_str) == Some(COMMAND_GATE_MATCHER))
        .collect();
    if groups.is_empty() {
        return Err("the plugin hook manifest has no command gate".to_owned());
    }
    Ok(json!({ "PreToolUse": groups }))
}

/// The `hooks` value for a chat thread: the manifest's collision guard alone,
/// told that it runs in a chat ([`crate::hooks::CHAT_THREAD`]). The page shows
/// a chat's own state, so the notification hooks a terminal needs are left out.
pub(crate) fn chat_thread_hooks(binary: &Path, windows: bool) -> Result<Value, String> {
    const GUARD: &str = "collision-guard";
    let mut hooks = settings_hooks_for(binary, windows)?;
    let mut groups = hooks
        .get_mut("PreToolUse")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default();
    groups.retain_mut(|group| {
        let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            return false;
        };
        handlers.retain_mut(|hook| {
            if let Some(args) = hook.get_mut("args").and_then(Value::as_array_mut) {
                let guards = args.first().and_then(Value::as_str) == Some(GUARD);
                args.push(json!(crate::hooks::CHAT_THREAD));
                return guards;
            }
            let command = hook.get("command").and_then(Value::as_str).unwrap_or("");
            let guards = command.ends_with(&format!(" {GUARD}"));
            let command = format!("{command} {}", crate::hooks::CHAT_THREAD);
            hook["command"] = json!(command);
            guards
        });
        !handlers.is_empty()
    });
    if groups.is_empty() {
        return Err(format!("no hook in the plugin manifest runs {GUARD}"));
    }
    Ok(json!({ "PreToolUse": groups }))
}

/// Lays `addition` (a `hooks` object) over `existing` event by event: a hook
/// the user's own `--settings` already defines stays, ours is added after it.
pub(crate) fn merge_hooks(existing: Option<&Value>, addition: Value) -> Value {
    let mut merged = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Value::Object(addition) = addition {
        for (event, groups) in addition {
            let slot = merged.entry(event).or_insert_with(|| json!([]));
            if let (Some(have), Some(add)) = (slot.as_array_mut(), groups.as_array()) {
                for group in add {
                    if !have.contains(group) {
                        have.push(group.clone());
                    }
                }
            }
        }
    }
    Value::Object(merged)
}

/// Resolves the Claude Code `settings.json` path for a user profile.
/// Uses `config_dir` if provided, else `CLAUDE_CONFIG_DIR` if set and non-empty,
/// else `~/.claude`.
pub fn claude_settings_path(config_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = config_dir {
        return Ok(dir.join("settings.json"));
    }
    active_claude_config_dir()
        .map(|dir| dir.join("settings.json"))
        .ok_or_else(|| "could not determine Claude config directory (HOME is unset)".to_owned())
}

/// Resolves the project-scoped Claude Code settings path (`<project>/.claude/settings.json`).
pub fn project_claude_settings_path(project_dir: &Path) -> PathBuf {
    project_dir.join(".claude").join("settings.json")
}

/// Builds the full standalone Claude Code `hooks` object from the shipped
/// plugin manifest (`plugins/waylode/hooks/hooks.json`).
///
/// - In [`crate::agent_connect::CommandMode::Portable`], emits bare
///   `waylode-hook <subcommand>` commands (with zero host-specific prefixes,
///   matching `plugins/waylode/hooks/hooks.json` and safe for committed
///   project-scoped `.claude/settings.json`).
/// - In [`crate::agent_connect::CommandMode::Absolute`], embeds the absolute
///   path to `binary` (POSIX single-quoted on Unix; exec form on Windows).
pub fn radar_settings_hooks_for(
    binary: &Path,
    windows: bool,
    mode: crate::agent_connect::CommandMode,
) -> Result<Value, String> {
    let manifest: Value = serde_json::from_str(PLUGIN_HOOKS)
        .map_err(|e| format!("the plugin hook manifest is not JSON: {e}"))?;
    let events = manifest
        .get("hooks")
        .and_then(Value::as_object)
        .ok_or("the plugin hook manifest has no hooks object")?;
    let binary_str = binary.to_string_lossy();
    let quoted = shell_quote(&binary_str);
    let prefix = format!("{HOOK_NAME} ");
    let mut out = Map::new();
    for (event, raw_groups) in events {
        if windows && PLUGIN_LESS_WORKTREE_EVENTS.contains(&event.as_str()) {
            continue;
        }
        let mut groups = raw_groups.clone();
        let mut rewritten = 0usize;
        for group in groups.as_array_mut().into_iter().flatten() {
            for hook in group
                .get_mut("hooks")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                let command = hook
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let (bare, _) = crate::hooks::worktree::strip_launcher(&command);
                if let Some(rest) = bare.strip_prefix(&prefix) {
                    match mode {
                        crate::agent_connect::CommandMode::Portable => {
                            if windows {
                                crate::insights::windows_hook_handler(hook, HOOK_NAME, rest)?;
                            } else {
                                hook["command"] = json!(format!("{HOOK_NAME} {rest}"));
                            }
                        }
                        crate::agent_connect::CommandMode::Absolute => {
                            if windows {
                                crate::insights::windows_hook_handler(hook, &binary_str, rest)?;
                            } else {
                                hook["command"] = json!(format!("{quoted} {rest}"));
                            }
                        }
                    }
                    if event == "SessionEnd" {
                        hook["timeout"] = json!(SESSION_END_TIMEOUT_SECS);
                    }
                    rewritten += 1;
                }
            }
        }
        if rewritten == 0 {
            return Err(format!(
                "no {event} hook in the plugin manifest runs {HOOK_NAME}"
            ));
        }
        out.insert(event.clone(), groups);
    }
    Ok(Value::Object(out))
}

/// Extracts the leading executable token from a hook `command` string,
/// unquoting a leading POSIX single-quoted or double-quoted path.
fn leading_command_token(command: &str) -> &str {
    let trimmed = command.trim_start();
    if let Some(rest) = trimmed.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            return &rest[..end];
        }
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return &rest[..end];
        }
    }
    // Windows exec form stores the raw path verbatim in `command` (possibly with
    // spaces, no args in `command`). Check whether the whole trimmed string ends
    // in a known binary name before splitting on whitespace.
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("waylode-hook.exe")
        || lower.ends_with("gitpulse-hook.exe")
        || lower.ends_with("/waylode-hook")
        || lower.ends_with("/gitpulse-hook")
    {
        return trimmed;
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

/// Returns `true` if `command` invokes `waylode-hook` or legacy `gitpulse-hook`
/// (bare, absolute path, POSIX-quoted, Windows `.exe`, or wrapped by the
/// worktree launcher or in the PowerShell of a Windows session brief). Foreign
/// hooks always return `false`.
pub fn is_waylode_hook_command(command: &str) -> bool {
    let (bare, _) = crate::hooks::worktree::strip_launcher(command);
    let token = crate::insights::session_brief_powershell_binary(bare)
        .unwrap_or_else(|| leading_command_token(bare));
    let file_name = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        file_name.as_str(),
        "waylode-hook" | "waylode-hook.exe" | "gitpulse-hook" | "gitpulse-hook.exe"
    )
}

fn is_waylode_hook_entry(hook: &Value) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(is_waylode_hook_command)
}

/// Summary of a `settings.json` hook install/upgrade or uninstall operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsHookChange {
    pub path: PathBuf,
    pub changed: bool,
    pub migrated_legacy: usize,
    pub removed: usize,
    pub events_written: usize,
}

fn read_settings_object_checked(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "refusing to edit symlinked settings file {}",
            path.display()
        )),
        Ok(meta) if !meta.is_file() => Err(format!(
            "refusing to edit non-file settings path {}",
            path.display()
        )),
        Ok(_) => {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("could not read {}: {e}", path.display()))?;
            if raw.trim().is_empty() {
                return Ok(Map::new());
            }
            let val: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
            val.as_object()
                .cloned()
                .ok_or_else(|| format!("{} must contain a top-level JSON object", path.display()))
        }
        Err(e) => Err(format!("could not inspect {}: {e}", path.display())),
    }
}

fn write_settings_object_atomic(path: &Path, root: &Map<String, Value>) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let serialized = serde_json::to_string_pretty(&Value::Object(root.clone()))
        .map_err(|e| format!("could not serialize settings JSON: {e}"))?
        + "\n";
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{file_name}.waylode-tmp-{}-{seq}",
        std::process::id()
    ));
    std::fs::write(&tmp, serialized)
        .map_err(|e| format!("could not write temporary file {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })
}

/// Strips all Waylode-owned hooks from an existing `hooks` JSON object while
/// leaving every foreign user hook untouched. Returns the number of Waylode
/// hook handlers removed.
fn strip_waylode_hooks(hooks_obj: &mut Map<String, Value>) -> usize {
    let mut removed = 0usize;
    let event_keys: Vec<String> = hooks_obj.keys().cloned().collect();
    for event in event_keys {
        let Some(groups) = hooks_obj.get_mut(&event).and_then(Value::as_array_mut) else {
            continue;
        };
        for group in groups.iter_mut() {
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = list.len();
                list.retain(|h| !is_waylode_hook_entry(h));
                removed += before - list.len();
            }
        }
        groups.retain(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .is_none_or(|list| !list.is_empty())
        });
        if groups.is_empty() {
            hooks_obj.remove(&event);
        }
    }
    removed
}

/// Installs or upgrades Waylode hooks in `settings_path` (`settings.json`).
///
/// Existing non-Waylode hooks and all other top-level keys are preserved
/// verbatim. Any prior Waylode/GitPulse hook entries (including legacy
/// absolute-path entries) are replaced cleanly without duplicates. Refuses
/// symlinked or malformed JSON files fail-closed.
pub fn merge_settings_hooks_in_file(
    settings_path: &Path,
    new_hooks: &Value,
    dry_run: bool,
) -> Result<SettingsHookChange, String> {
    let new_map = new_hooks
        .as_object()
        .ok_or("new_hooks must be a JSON object")?;
    let original = read_settings_object_checked(settings_path)?;
    let mut updated = original.clone();

    let mut hooks_map = match updated.get("hooks") {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            return Err(format!(
                "{} has a non-object `hooks` field; refusing to overwrite",
                settings_path.display()
            ));
        }
    };

    let migrated_legacy = strip_waylode_hooks(&mut hooks_map);
    let merged = merge_hooks(
        Some(&Value::Object(hooks_map)),
        Value::Object(new_map.clone()),
    );
    updated.insert("hooks".to_owned(), merged);

    let changed = updated != original || !settings_path.exists();
    if changed && !dry_run {
        write_settings_object_atomic(settings_path, &updated)?;
    }
    Ok(SettingsHookChange {
        path: settings_path.to_path_buf(),
        changed,
        migrated_legacy,
        removed: 0,
        events_written: new_map.len(),
    })
}

/// Removes all Waylode/GitPulse hooks from `settings_path` (`settings.json`),
/// preserving every foreign user hook and every other top-level setting.
pub fn remove_waylode_hooks_from_settings(
    settings_path: &Path,
    dry_run: bool,
) -> Result<SettingsHookChange, String> {
    if matches!(
        std::fs::symlink_metadata(settings_path),
        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
    ) {
        return Ok(SettingsHookChange {
            path: settings_path.to_path_buf(),
            changed: false,
            migrated_legacy: 0,
            removed: 0,
            events_written: 0,
        });
    }
    let original = read_settings_object_checked(settings_path)?;
    let mut updated = original.clone();
    let mut removed = 0usize;
    if let Some(hooks_val) = updated.get_mut("hooks") {
        let Some(hooks_map) = hooks_val.as_object_mut() else {
            return Err(format!(
                "{} has a non-object `hooks` field; refusing to edit",
                settings_path.display()
            ));
        };
        removed = strip_waylode_hooks(hooks_map);
        if hooks_map.is_empty() {
            updated.remove("hooks");
        }
    }
    let changed = updated != original;
    if changed && !dry_run {
        write_settings_object_atomic(settings_path, &updated)?;
    }
    Ok(SettingsHookChange {
        path: settings_path.to_path_buf(),
        changed,
        migrated_legacy: 0,
        removed,
        events_written: 0,
    })
}

#[cfg(all(test, unix))]
mod notify_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gitpulse-claude-hook-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, relative: &str, text: &str) {
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// What a handler runs, as the one line `binary words`: the shell-form
    /// `command` as it is, or on Windows the exec form's `command` (the bare
    /// path) followed by its `args`.
    fn invocation(handler: &Value) -> String {
        let command = handler["command"].as_str().unwrap().to_owned();
        match handler.get("args").and_then(Value::as_array) {
            Some(args) => args
                .iter()
                .filter_map(Value::as_str)
                .fold(command, |line, word| format!("{line} {word}")),
            None => command,
        }
    }

    fn hook() -> Result<PathBuf, String> {
        Ok(PathBuf::from(
            "/Applications/Waylode.app/Contents/MacOS/waylode-hook",
        ))
    }

    /// The incident case: the seat a wrapper picks may not enable the
    /// plugin even when every configuration Waylode can see does. So the
    /// launch entry point reads no configuration at all: given the binary, a
    /// claude launch is injected.
    #[cfg(unix)]
    #[test]
    fn every_claude_launch_is_injected_when_the_binary_is_there() {
        let dir = temp("launch");
        let binary = dir.join("waylode-hook");
        crate::test_support::write_hook_stand_in(&binary);
        // Only `for_launch` reads this variable. Bound through the env owner so
        // the write is serialized against every other test and restored even if
        // an assertion fails before the end of the test.
        let decision = {
            let serial = crate::test_support::env::env_serial();
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("GITPULSE_HOOK_PATH")
                .set("WAYLODE_HOOK_PATH", &binary);
            for_launch("claude")
        };
        assert_eq!(decision, HookInjection::Inject(binary));
    }

    #[test]
    fn the_command_gate_alone_is_the_manifests_bash_group() {
        let binary = hook().unwrap();
        for windows in [false, true] {
            let hooks = command_gate_hooks_for(&binary, windows).unwrap();
            assert_eq!(
                hooks.as_object().unwrap().keys().collect::<Vec<_>>(),
                ["PreToolUse"]
            );
            let groups = hooks["PreToolUse"].as_array().unwrap();
            assert_eq!(groups.len(), 1);
            let handlers = groups[0]["hooks"].as_array().unwrap();
            assert_eq!(handlers.len(), 1);
            let line = invocation(&handlers[0]);
            assert!(line.ends_with("command-gate"), "{line}");
            assert!(line.contains(&*binary.to_string_lossy()), "{line}");
            // The same handler a terminal gets.
            let whole = settings_hooks_for(&binary, windows).unwrap();
            assert!(whole["PreToolUse"].as_array().unwrap().contains(&groups[0]));
        }
    }

    #[test]
    fn a_missing_binary_is_reported_not_injected() {
        let decision = decide(Err("waylode-hook is not at /x".into()));
        assert_eq!(
            decision,
            HookInjection::BinaryMissing("waylode-hook is not at /x".into())
        );
        assert!(decision.binary().is_none());
    }

    /// Lockstep with the hook: the checking subcommands injected here are
    /// exactly the ones the hook deduplicates advisories for. One injected but
    /// not deduplicated would print every warning twice; one deduplicated but
    /// not injected is dead. (`notify` is a report, folded by the order book
    /// instead; see `notify_tests`.)
    #[test]
    fn the_injected_subcommands_are_the_ones_the_hook_deduplicates() {
        let hooks = settings_hooks(&hook().unwrap()).unwrap();
        let mut injected: Vec<String> = hooks["PreToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["hooks"].as_array().unwrap().clone())
            .map(|hook| {
                let line = invocation(&hook);
                line.rsplit(' ').next().unwrap().to_owned()
            })
            .collect();
        injected.sort();
        let mut deduped: Vec<String> = crate::hooks::INJECTED_SUBCOMMANDS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        deduped.sort();
        assert_eq!(injected, deduped);
    }

    #[test]
    fn the_binary_is_found_beside_the_app_and_a_missing_one_says_where_it_looked() {
        let dir = temp("binary");
        // Where it is looked for; what it has to say is tested on its own.
        let found =
            |explicit: Option<&Path>, exe: Option<&Path>| resolve_binary(explicit, exe, |_| Ok(()));
        let exe = dir.join("waylode");
        let hook_path = dir.join(if cfg!(windows) {
            "waylode-hook.exe"
        } else {
            "waylode-hook"
        });
        let err = found(None, Some(&exe)).unwrap_err();
        assert!(err.contains(&hook_path.display().to_string()), "{err}");
        write(
            &dir,
            hook_path.file_name().unwrap().to_str().unwrap(),
            "#!/bin/sh\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Present but not executable is as good as missing.
            assert!(found(None, Some(&exe)).is_err());
            std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(found(None, Some(&exe)), Ok(hook_path.clone()));
        assert!(found(None, None).is_err());
        // An explicit path that is wrong does not fall back to the sibling.
        let wrong = dir.join("elsewhere");
        let err = found(Some(&wrong), Some(&exe)).unwrap_err();
        assert!(err.contains("WAYLODE_HOOK_PATH"), "{err}");
        assert_eq!(found(Some(&hook_path), None), Ok(hook_path));
    }

    /// A file that can be executed is not yet the hook: it counts only when it
    /// says it is, at an absolute path.
    #[cfg(unix)]
    #[test]
    fn a_program_counts_only_after_it_has_identified_itself() {
        let dir = temp("identify");
        let named = |name: &str, body: &str| {
            let path = dir.join(name);
            crate::test_support::write_path_stub(&dir, name, body, "");
            path
        };
        let hook = dir.join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        assert_eq!(
            resolve_binary(Some(&hook), None, identified),
            Ok(hook.clone())
        );
        assert!(names_this_hook(crate::hooks::identity().as_bytes()));

        for (name, body) in [
            ("silent", "#!/bin/sh\n"),
            ("other", "#!/bin/sh\necho 'other-tool 1.0'\n"),
            ("failing", "#!/bin/sh\necho 'waylode-hook 1'\nexit 3\n"),
            ("broken", "#!/nonexistent/interpreter\n"),
        ] {
            let path = named(name, body);
            let why = resolve_binary(Some(&path), None, identified).expect_err(name);
            assert!(why.contains("WAYLODE_HOOK_PATH"), "{name}: {why}");
        }
        let why = resolve_binary(Some(Path::new("waylode-hook")), None, identified).unwrap_err();
        assert!(why.contains("not an absolute path"), "{why}");

        // A run that gave no answer is asked again, the file unchanged.
        let once = dir.join("ran-once");
        let flaky = named(
            "flaky",
            &format!(
                "#!/bin/sh\nif [ ! -e '{0}' ]; then : > '{0}'; exit 9; fi\nprintf 'waylode-hook 1\\nsubcommands: collision-guard, command-gate\\n'\n",
                once.display()
            ),
        );
        assert!(matches!(ask(&flaky), Asked::NoAnswer(_)));
        assert_eq!(
            ask(&flaky),
            Asked::Hook {
                answers_scan: false
            }
        );

        // Replaced, so asked again.
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        assert!(resolve_binary(Some(&hook), None, identified).is_err());
    }

    /// A busy machine does not take the checks from an agent's terminal. A chat
    /// thread says that it has none instead.
    #[cfg(unix)]
    #[test]
    fn a_terminal_keeps_the_hook_when_the_program_gives_no_answer() {
        let dir = temp("no-answer");
        let at = |name: &str, body: &str| {
            crate::test_support::write_path_stub(&dir, name, body, "");
            dir.join(name)
        };
        let killed = at("killed", "#!/bin/sh\nkill -9 $$\n");
        let other = at("other", "#!/bin/sh\necho 'other-tool 1.0'\n");
        let serial = crate::test_support::env::env_serial();
        let mut env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_HOOK_PATH", &killed);
        let found = for_collision_guard("claude");
        assert_eq!(found, HookInjection::Inject(killed.clone()));
        assert_eq!(launch_from("claude", &found), found);
        assert_eq!(for_collision_guard("codex"), found);
        assert!(for_launch("claude").binary().is_none());
        assert!(identified_binary().is_err());

        // One that answers as something else is not used.
        env = env.set("WAYLODE_HOOK_PATH", &other);
        assert!(for_collision_guard("claude").binary().is_none());
        drop(env);
    }

    #[test]
    fn the_injected_hooks_are_the_manifests_pre_tool_use_by_absolute_path() {
        let binary = Path::new("/Applications/Waylode App.app/Contents/MacOS/waylode-hook");
        let hooks = settings_hooks_for(binary, cfg!(windows)).unwrap();
        let mut keys: Vec<&str> = hooks
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let mut events = INJECTED_EVENTS.to_vec();
        events.sort_unstable();
        assert_eq!(keys, events);
        // SessionStart injects peer-inbox and the start's report, never
        // session-brief.
        let started = hooks["SessionStart"][1]["hooks"].as_array().unwrap();
        assert_eq!(started.len(), 1);
        assert!(invocation(&started[0]).ends_with(" notify session_start"));
        let session_start_hooks = hooks["SessionStart"][0]["hooks"].as_array().unwrap();
        assert_eq!(session_start_hooks.len(), 1);
        assert!(invocation(&session_start_hooks[0]).ends_with(" peer-inbox"));
        let manifest: Value = serde_json::from_str(PLUGIN_HOOKS).unwrap();
        let shipped = manifest["hooks"]["PreToolUse"].as_array().unwrap();
        let injected = hooks["PreToolUse"].as_array().unwrap();
        assert_eq!(injected.len(), shipped.len());
        let mut subcommands = Vec::new();
        for (injected, shipped) in injected.iter().zip(shipped) {
            assert_eq!(injected["matcher"], shipped["matcher"]);
            let command = invocation(&injected["hooks"][0]);
            let original = shipped["hooks"][0]["command"].as_str().unwrap();
            let subcommand = original.strip_prefix("waylode-hook ").unwrap();
            // Shell form quotes the path; Windows runs the bare path with the
            // subcommand in `args` (see `settings_hooks_for`).
            let path = "/Applications/Waylode App.app/Contents/MacOS/waylode-hook";
            assert_eq!(
                command,
                if cfg!(windows) {
                    format!("{path} {subcommand}")
                } else {
                    format!("'{path}' {subcommand}")
                }
            );
            assert_eq!(
                injected["hooks"][0]["timeout"],
                shipped["hooks"][0]["timeout"]
            );
            subcommands.push(subcommand.to_owned());
        }
        subcommands.sort();
        assert_eq!(subcommands, ["collision-guard", "command-gate"]);
    }

    #[test]
    fn a_chat_gets_the_collision_guard_alone_and_told_it_is_a_chat() {
        let binary = Path::new("/opt/Waylode App/waylode-hook");
        for windows in [false, true] {
            let hooks = chat_thread_hooks(binary, windows).unwrap();
            assert_eq!(hooks.as_object().unwrap().len(), 1);
            let groups = hooks["PreToolUse"].as_array().unwrap();
            assert_eq!(groups.len(), 1);
            assert!(groups[0]["matcher"].as_str().unwrap().contains("Edit"));
            let handlers = groups[0]["hooks"].as_array().unwrap();
            assert_eq!(handlers.len(), 1);
            if windows {
                assert_eq!(
                    handlers[0]["args"],
                    json!(["collision-guard", "chat-thread"])
                );
                assert_eq!(handlers[0]["onFailure"], "block");
            } else {
                assert_eq!(
                    handlers[0]["command"],
                    "'/opt/Waylode App/waylode-hook' collision-guard chat-thread"
                );
            }
        }
    }

    #[test]
    fn plugin_less_unix_launch_injects_worktree_hooks_and_enabled_plugin_avoids_duplicates() {
        let binary = Path::new("/Applications/Waylode.app/Contents/MacOS/waylode-hook");
        let plugin_less = settings_hooks_for_launch(binary, false, false).unwrap();
        assert_eq!(
            plugin_less["WorktreeCreate"][0]["hooks"][0]["command"],
            "'/Applications/Waylode.app/Contents/MacOS/waylode-hook' worktree-create"
        );
        assert_eq!(
            plugin_less["WorktreeRemove"][0]["hooks"][0]["command"],
            "'/Applications/Waylode.app/Contents/MacOS/waylode-hook' worktree-remove"
        );
        assert_eq!(
            plugin_less["SessionStart"][0]["hooks"][0]["command"],
            "'/Applications/Waylode.app/Contents/MacOS/waylode-hook' peer-inbox"
        );

        let with_plugin = settings_hooks_for_launch(binary, false, true).unwrap();
        assert!(with_plugin.get("WorktreeCreate").is_none());
        assert!(with_plugin.get("WorktreeRemove").is_none());
        assert!(with_plugin.get("SessionStart").is_some());

        let windows_plugin_less = settings_hooks_for_launch(binary, true, false).unwrap();
        assert!(windows_plugin_less.get("WorktreeCreate").is_none());
        assert!(windows_plugin_less.get("WorktreeRemove").is_none());
    }

    #[test]
    fn waylode_plugin_detection_requires_enabled_waylode_plugin_with_hooks_file() {
        let dir = temp("plugin-detect");
        assert!(!waylode_plugin_enabled_in(&dir));

        let install_dir = dir.join("installed/waylode");
        write(&install_dir, "hooks/hooks.json", "{}");

        // Legacy gitpulse@gitpulse never satisfies waylode@waylode.
        write(
            &dir,
            "settings.json",
            r#"{"enabledPlugins":{"gitpulse@gitpulse":true}}"#,
        );
        write(
            &dir,
            "plugins/installed_plugins.json",
            &json!({"plugins":{"gitpulse@gitpulse":[{"installPath": install_dir}]}}).to_string(),
        );
        assert!(!waylode_plugin_enabled_in(&dir));

        // Enabled waylode@waylode with valid installPath/hooks/hooks.json returns true.
        write(
            &dir,
            "settings.json",
            r#"{"enabledPlugins":{"waylode@waylode":true}}"#,
        );
        write(
            &dir,
            "plugins/installed_plugins.json",
            &json!({"plugins":{"waylode@waylode":[{"installPath": install_dir}]}}).to_string(),
        );
        assert!(waylode_plugin_enabled_in(&dir));

        // Disabled waylode@waylode returns false.
        write(
            &dir,
            "settings.json",
            r#"{"enabledPlugins":{"waylode@waylode":false}}"#,
        );
        assert!(!waylode_plugin_enabled_in(&dir));
    }

    /// The injected Windows hooks are the documented exec form: `command` the
    /// bare executable path, `args` the words, no shell, nothing quoted. A
    /// quoted path plus bare words is a PowerShell parse error, which blocked
    /// every tool call on a host without Git Bash. The deciding hooks carry
    /// `onFailure: block` (Claude Code >= 2.1.295; an older host ignores it and
    /// lets a hook that cannot start through, the stated F2 policy, recorded on
    /// `windows_hook_handler`); the notify-only ones carry none. Built by the
    /// OS-parameterised function; not executed on Windows.
    #[test]
    fn the_injected_windows_hooks_are_exec_form_with_on_failure_on_the_deciding_ones() {
        let binary = r"C:\Program Files\GitPulse\gitpulse-hook.exe";
        let hooks = settings_hooks_for(Path::new(binary), true).unwrap();
        let pre = hooks["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        for (group, sub) in pre.iter().zip(["collision-guard", "command-gate"]) {
            assert_eq!(
                group["hooks"][0],
                json!({
                    "type": "command",
                    "command": binary,
                    "args": [sub],
                    "onFailure": "block",
                    "timeout": group["hooks"][0]["timeout"],
                }),
                "{sub}"
            );
        }
        for (event, groups) in hooks.as_object().unwrap() {
            for group in groups.as_array().unwrap() {
                for handler in group["hooks"].as_array().unwrap() {
                    let sub = handler["args"][0].as_str().unwrap();
                    assert_eq!(handler["command"], binary, "{event}");
                    assert!(handler.get("shell").is_none(), "{event}");
                    assert_eq!(
                        handler.get("onFailure").is_some(),
                        matches!(sub, "collision-guard" | "command-gate"),
                        "{event} {sub}"
                    );
                }
            }
        }
        assert_eq!(
            hooks["SessionEnd"][0]["hooks"][0]["timeout"],
            json!(SESSION_END_TIMEOUT_SECS)
        );
    }

    /// A path PowerShell-or-not cannot be carried as one `command` string is
    /// refused, not emitted: an injected hook is never half-formed.
    #[test]
    fn a_windows_path_with_a_control_character_is_refused() {
        assert!(settings_hooks_for(Path::new("C:\\a\nb\\gitpulse-hook.exe"), true).is_err());
    }

    #[test]
    fn a_quote_in_the_path_cannot_end_the_quoting() {
        let hooks = settings_hooks_for(Path::new("/tmp/it's/gitpulse-hook"), false).unwrap();
        let command = hooks["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            command.starts_with(r"'/tmp/it'\''s/gitpulse-hook' "),
            "{command}"
        );
        // Windows runs no shell, so a quote has nothing to end: the path
        // arrives in `command` unquoted and whole.
        let hooks = settings_hooks_for(Path::new(r"C:\it's\gitpulse-hook.exe"), true).unwrap();
        let handler = &hooks["PreToolUse"][0]["hooks"][0];
        assert_eq!(handler["command"], r"C:\it's\gitpulse-hook.exe");
        assert_eq!(handler["args"][0], "collision-guard");
    }

    #[test]
    fn merging_keeps_the_callers_hooks_and_adds_ours_once() {
        let ours = settings_hooks(Path::new("/bin/gitpulse-hook")).unwrap();
        let theirs = json!({"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "mine"}]}],
                            "Stop": [{"hooks": []}]});
        let merged = merge_hooks(Some(&theirs), ours.clone());
        assert_eq!(merged["PreToolUse"].as_array().unwrap().len(), 3);
        assert_eq!(merged["PreToolUse"][0]["hooks"][0]["command"], "mine");
        assert!(merged.get("Stop").is_some());
        assert_eq!(merge_hooks(Some(&merged), ours.clone()), merged);
        assert_eq!(merge_hooks(None, ours.clone()), ours);
    }

    /// The mailbox waiter is a `Stop` entry marked `asyncRewake` with a
    /// `timeout` Claude Code enforces (default 600 s when none is given). Both
    /// the plugin's copy and the one every launch carries must have it, must not
    /// be `async` (which cannot wake), and must outlast the hook's own wait.
    #[test]
    fn the_stop_event_carries_the_waiter_in_the_manifest_and_in_every_launch() {
        let manifest: Value = serde_json::from_str(PLUGIN_HOOKS).unwrap();
        let injected =
            settings_hooks(Path::new("/Applications/Waylode App.app/waylode-hook")).unwrap();
        for (label, stop) in [
            ("manifest", &manifest["hooks"]["Stop"]),
            ("injected", &injected["Stop"]),
        ] {
            let handlers: Vec<&Value> = stop
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|group| group["hooks"].as_array().unwrap())
                .collect();
            let waiters: Vec<&&Value> = handlers
                .iter()
                .filter(|hook| invocation(hook).ends_with(" deliver"))
                .collect();
            assert_eq!(waiters.len(), 1, "{label}: {handlers:?}");
            let waiter = waiters[0];
            assert_eq!(waiter["asyncRewake"], json!(true), "{label}");
            assert!(
                waiter.get("async").is_none(),
                "{label}: an async hook cannot wake"
            );
            let timeout = waiter["timeout"]
                .as_u64()
                .unwrap_or_else(|| panic!("{label}: no timeout"));
            assert!(timeout <= 1800, "{label}: {timeout}");
            assert!(
                timeout > crate::hooks::deliver::DELIVER_WAIT.as_secs(),
                "{label}: the host would kill the waiter before it gave up"
            );
            // The existing report is still there, still in the background.
            let report = handlers
                .iter()
                .find(|hook| invocation(hook).ends_with("notify turn_finished"))
                .unwrap_or_else(|| panic!("{label}: turn_finished is gone"));
            assert_eq!(report["async"], json!(true), "{label}");
            assert!(report.get("asyncRewake").is_none(), "{label}");
        }
        let command = injected["Stop"][0]["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .map(invocation)
            .find(|command| command.ends_with(" deliver"))
            .unwrap();
        assert_eq!(
            command,
            if cfg!(windows) {
                "/Applications/Waylode App.app/waylode-hook deliver"
            } else {
                "'/Applications/Waylode App.app/waylode-hook' deliver"
            }
        );
    }

    #[test]
    fn ungated_providers_stay_not_applicable_while_shell_gate_providers_resolve() {
        assert_eq!(for_launch("agy"), HookInjection::NotApplicable);
        assert_eq!(for_launch("shell"), HookInjection::NotApplicable);
        assert_eq!(for_launch("manvi"), HookInjection::NotApplicable);
        assert!(uses_shell_gate("codex"));
        assert!(uses_shell_gate("grok"));
        assert!(uses_shell_gate("acp"));
        assert!(!uses_shell_gate("claude"));
        assert!(!uses_shell_gate("agy"));
        // `codex`, `grok`, and `acp` no longer short-circuit to NotApplicable.
        assert_ne!(for_launch("codex"), HookInjection::NotApplicable);
        assert_ne!(for_launch("grok"), HookInjection::NotApplicable);
        assert_ne!(for_launch("acp"), HookInjection::NotApplicable);
    }

    #[test]
    /// The bridge can answer `allow`, and its client trusts whatever answers on
    /// approval-broker.sock, which no release binds: any same-user process could
    /// bind it and approve every prompt. Neither the manifest nor an injected
    /// launch carries it until the broker authenticates itself to the hook.
    fn permission_request_carries_async_notify_and_no_unauthenticated_bridge() {
        // Matched on what a handler runs (`invocation`), never on `command`
        // alone: the Windows exec form puts the bare path in `command` and the
        // words in `args`, so a `command` match found no notify there and
        // could never have seen a bridge.
        let runs = |handler: &Value, words: &str| invocation(handler).ends_with(words);
        // A bridge is any handler that runs the `permission-bridge` word,
        // wherever it sits and however it is set off: arguments after it,
        // shell quotes around it, a `;` or `&&` after it, or an `=` before
        // it (`--mode=permission-bridge`) must not hide it.
        let is_bridge = |handler: &Value| {
            invocation(handler)
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, '\'' | '"' | '=' | ';' | '&' | '|' | '(' | ')')
                })
                .any(|word| word == "permission-bridge")
        };
        let binary = Path::new("/Applications/Git Pulse.app/gitpulse-hook");
        // The bridge check sees a bridge in either shape before it is trusted
        // to report that there is none.
        let planted_unix = json!({
            "type": "command",
            "command": "'/x/gitpulse-hook' permission-bridge",
        });
        let planted_windows = json!({
            "type": "command",
            "command": "C:\\x\\gitpulse-hook.exe",
            "args": ["permission-bridge"],
        });
        let planted_unix_with_args = json!({
            "type": "command",
            "command": "'/x/gitpulse-hook' permission-bridge --broker approval-broker.sock",
        });
        let planted_windows_with_args = json!({
            "type": "command",
            "command": "C:\\x\\gitpulse-hook.exe",
            "args": ["permission-bridge", "--broker", "approval-broker.sock"],
        });
        let planted_unix_quoted = json!({
            "type": "command",
            "command": "'/x/gitpulse-hook' 'permission-bridge'",
        });
        let planted_unix_double_quoted = json!({
            "type": "command",
            "command": "\"/x/gitpulse-hook\" \"permission-bridge\" --broker x",
        });
        let planted_unix_chained = json!({
            "type": "command",
            "command": "'/x/gitpulse-hook' permission-bridge; true",
        });
        let planted_unix_as_value = json!({
            "type": "command",
            "command": "'/x/gitpulse-hook' --mode=permission-bridge",
        });
        let planted_windows_as_value = json!({
            "type": "command",
            "command": "C:\\x\\gitpulse-hook.exe",
            "args": ["--mode=permission-bridge"],
        });
        for planted in [
            &planted_unix,
            &planted_windows,
            &planted_unix_with_args,
            &planted_windows_with_args,
            &planted_unix_quoted,
            &planted_unix_double_quoted,
            &planted_unix_chained,
            &planted_unix_as_value,
            &planted_windows_as_value,
        ] {
            assert!(is_bridge(planted), "the bridge check misses {planted}");
        }

        let manifest: Value = serde_json::from_str(PLUGIN_HOOKS).unwrap();
        let injected = settings_hooks(binary).unwrap();
        let injected_unix = settings_hooks_for_launch(binary, false, false).unwrap();
        let injected_windows = settings_hooks_for_launch(binary, true, false).unwrap();
        let plugin_unix = settings_hooks_for_launch(binary, false, true).unwrap();
        let plugin_windows = settings_hooks_for_launch(binary, true, true).unwrap();
        for (label, event_val) in [
            ("manifest", &manifest["hooks"]["PermissionRequest"]),
            ("injected", &injected["PermissionRequest"]),
            ("injected (unix)", &injected_unix["PermissionRequest"]),
            ("injected (windows)", &injected_windows["PermissionRequest"]),
            ("plugin enabled (unix)", &plugin_unix["PermissionRequest"]),
            (
                "plugin enabled (windows)",
                &plugin_windows["PermissionRequest"],
            ),
        ] {
            let handlers: Vec<&Value> = event_val
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|group| group["hooks"].as_array().unwrap())
                .collect();
            let notify = handlers
                .iter()
                .find(|h| runs(h, " notify permission_request"))
                .unwrap_or_else(|| panic!("{label}: missing notify permission_request"));
            assert_eq!(notify["async"], json!(true), "{label}");
            assert!(
                !handlers.iter().any(|h| is_bridge(h)),
                "{label}: permission-bridge is registered, but the broker is not authenticated"
            );
        }
    }

    /// Adversary: base 0ea2cc37's Unix renderer, reproduced literally, equals
    /// the new one for awkward paths.
    #[test]
    fn adv_unix_output_is_byte_identical_to_the_base_renderer() {
        let manifest: Value = serde_json::from_str(PLUGIN_HOOKS).unwrap();
        for binary in [
            "/opt/waylode/waylode-hook",
            "/Applications/Waylode App.app/Contents/MacOS/waylode-hook",
            "/tmp/it's/a\"b$c`d/waylode-hook",
            "/tmp/\u{e9}\u{4e16}/waylode-hook",
        ] {
            let quoted = format!("'{}'", binary.replace('\'', r"'\''"));
            let mut out = Map::new();
            for event in INJECTED_EVENTS {
                let mut groups = manifest["hooks"][event].clone();
                for group in groups.as_array_mut().unwrap() {
                    let hook_list = group["hooks"].as_array_mut().unwrap();
                    if event == "SessionStart" {
                        hook_list.retain(|hook| {
                            hook["command"]
                                .as_str()
                                .unwrap()
                                .strip_prefix("waylode-hook ")
                                .is_some_and(|rest| {
                                    rest == "peer-inbox" || rest == "notify session_start"
                                })
                        });
                    }
                    for hook in hook_list {
                        let command = hook["command"].as_str().unwrap().to_owned();
                        if let Some(rest) = command.strip_prefix("waylode-hook ") {
                            hook["command"] = json!(format!("{quoted} {rest}"));
                            if event == "SessionEnd" {
                                hook["timeout"] = json!(SESSION_END_TIMEOUT_SECS);
                            }
                        }
                    }
                }
                out.insert(event.to_owned(), groups);
            }
            let expected = serde_json::to_string(&Value::Object(out)).unwrap();
            let got = settings_hooks_for(Path::new(binary), false).unwrap();
            assert_eq!(serde_json::to_string(&got).unwrap(), expected, "{binary}");
            assert_eq!(
                serde_json::to_string(
                    &settings_hooks_for_launch(Path::new(binary), cfg!(windows), true).unwrap()
                )
                .unwrap(),
                if cfg!(windows) {
                    serde_json::to_string(&settings_hooks_for(Path::new(binary), true).unwrap())
                        .unwrap()
                } else {
                    expected
                },
            );
        }
    }

    /// Adversary: awkward Windows paths ride in `command` verbatim, survive a
    /// JSON round trip, and the deciding set / timeout / async fields match the
    /// shipped hooks.json exactly.
    #[test]
    fn adv_windows_paths_are_verbatim_and_fields_survive() {
        let manifest: Value = serde_json::from_str(PLUGIN_HOOKS).unwrap();
        let long = format!(r"C:\{}\gitpulse-hook.exe", "d".repeat(4000));
        for binary in [
            r"C:\Program Files (x86)\Git Pulse & Co\100%\^caret\it's\gitpulse-hook.exe",
            r"\\server\share\Git Pulse\gitpulse-hook.exe",
            "C:\\caf\u{e9}\\\u{4e16}\u{754c}\\gitpulse-hook.exe",
            r#"C:\a"b\gitpulse-hook.exe"#,
            r"C:\trailing\",
            long.as_str(),
        ] {
            let hooks = settings_hooks_for(Path::new(binary), true).unwrap();
            let round: Value =
                serde_json::from_str(&serde_json::to_string(&hooks).unwrap()).unwrap();
            assert_eq!(round, hooks);
            for event in INJECTED_EVENTS {
                let src = manifest["hooks"][event].as_array().unwrap();
                let got = hooks[event].as_array().unwrap();
                assert_eq!(src.len(), got.len(), "{event}");
                for (sg, gg) in src.iter().zip(got) {
                    assert_eq!(sg["matcher"], gg["matcher"], "{event}");
                    let filtered_src: Vec<&Value> = sg["hooks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|sh| {
                            event != "SessionStart"
                                || [
                                    "waylode-hook peer-inbox",
                                    "waylode-hook notify session_start",
                                ]
                                .contains(&sh["command"].as_str().unwrap())
                        })
                        .collect();
                    let got_hooks = gg["hooks"].as_array().unwrap();
                    assert_eq!(filtered_src.len(), got_hooks.len(), "{event}");
                    for (sh, gh) in filtered_src.into_iter().zip(got_hooks) {
                        let cmd = sh["command"].as_str().unwrap();
                        let rest = cmd.strip_prefix("waylode-hook ").unwrap();
                        assert_eq!(gh["command"], binary);
                        let words: Vec<&str> = rest.split_whitespace().collect();
                        assert_eq!(gh["args"], json!(words));
                        let deciding = matches!(words[0], "collision-guard" | "command-gate");
                        assert_eq!(
                            gh["onFailure"] == json!("block"),
                            deciding,
                            "{event} {rest}"
                        );
                        for key in ["async", "asyncRewake", "matcher", "statusMessage", "if"] {
                            assert_eq!(sh.get(key), gh.get(key), "{event} {rest} {key}");
                        }
                        if event != "SessionEnd" {
                            assert_eq!(sh["timeout"], gh["timeout"], "{event} {rest}");
                        }
                    }
                }
            }
        }
    }

    /// Adversary: every control character refuses (no omitted hook), for every
    /// event, and the refusal is an Err, not a smaller object.
    #[test]
    fn adv_windows_control_characters_refuse_the_whole_injection() {
        for bad in ["\n", "\r", "\0", "\u{7f}", "\t", "\u{1b}", "\u{85}"] {
            let path = format!("C:\\a{bad}b\\gitpulse-hook.exe");
            assert!(
                settings_hooks_for(Path::new(&path), true).is_err(),
                "{bad:?}"
            );
        }
        assert!(settings_hooks_for(Path::new(""), true).is_err());
    }

    #[test]
    fn radar_settings_hooks_portable_emits_bare_commands_with_zero_host_prefixes() {
        let binary = Path::new("/Users/alice/Waylode.app/Contents/MacOS/waylode-hook");
        let hooks =
            radar_settings_hooks_for(binary, false, crate::agent_connect::CommandMode::Portable)
                .unwrap();
        let serialized = serde_json::to_string(&hooks).unwrap();
        assert!(
            !serialized.contains("/Users/alice"),
            "portable hooks must not contain host paths: {serialized}"
        );
        assert!(
            !serialized.contains("CLAUDE_PLUGIN_ROOT"),
            "portable hooks must strip plugin launcher wrapper: {serialized}"
        );
        for (event, groups) in hooks.as_object().unwrap() {
            for group in groups.as_array().unwrap() {
                for handler in group["hooks"].as_array().unwrap() {
                    let cmd = handler["command"].as_str().unwrap();
                    assert!(
                        cmd.starts_with("waylode-hook "),
                        "{event} handler must be bare waylode-hook: {cmd}"
                    );
                }
            }
        }
        assert_eq!(
            hooks["WorktreeCreate"][0]["hooks"][0]["command"],
            "waylode-hook worktree-create"
        );
        assert_eq!(
            hooks["WorktreeRemove"][0]["hooks"][0]["command"],
            "waylode-hook worktree-remove"
        );
    }

    /// Every hook a Windows install writes is known as ours again: one that is not
    /// would be added once more by each install and left behind by an uninstall.
    #[test]
    fn a_windows_install_is_idempotent_and_uninstalls_whole() {
        use crate::agent_connect::CommandMode;
        let binary = Path::new(r"C:\Users\it's me\Waylode App\waylode-hook.exe");
        let dir = temp("windows-install");
        for mode in [CommandMode::Portable, CommandMode::Absolute] {
            let settings = dir.join(format!("{mode:?}.json"));
            let hooks = radar_settings_hooks_for(binary, true, mode).unwrap();
            merge_settings_hooks_in_file(&settings, &hooks, false).unwrap();
            let once = std::fs::read_to_string(&settings).unwrap();
            merge_settings_hooks_in_file(&settings, &hooks, false).unwrap();
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), once);
            remove_waylode_hooks_from_settings(&settings, false).unwrap();
            let left = std::fs::read_to_string(&settings).unwrap();
            assert!(!left.contains("waylode-hook"), "{mode:?}: {left}");
        }
        // Somebody's own check around another program is not ours.
        let foreign = "if (-not (Test-Path -LiteralPath 'C:\\waylode-hook.exe' -PathType Leaf)) { [Console]::Out.Write('x'); exit 0 }; & 'C:\\mine.exe' session-brief; exit $LASTEXITCODE";
        assert!(!is_waylode_hook_command(foreign));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn radar_settings_hooks_absolute_embeds_quoted_binary_path() {
        let binary = Path::new("/Applications/Waylode App.app/Contents/MacOS/waylode-hook");
        let hooks =
            radar_settings_hooks_for(binary, false, crate::agent_connect::CommandMode::Absolute)
                .unwrap();
        let cmd = hooks["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            cmd,
            "'/Applications/Waylode App.app/Contents/MacOS/waylode-hook' collision-guard"
        );
    }

    #[test]
    fn merge_and_remove_settings_hooks_preserve_foreign_hooks_and_migrate_legacy() {
        let dir = temp("merge-remove");
        let settings_path = dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&json!({
                "theme": "dark",
                "hooks": {
                    "PreToolUse": [
                        {
                            "matcher": "^Bash$",
                            "hooks": [
                                {"type": "command", "command": "/usr/local/bin/my-linter check"},
                                {"type": "command", "command": "'/Applications/Waylode.app/Contents/MacOS/waylode-hook' command-gate", "timeout": 10}
                            ]
                        }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let binary = Path::new("/Applications/Waylode.app/Contents/MacOS/waylode-hook");
        let portable =
            radar_settings_hooks_for(binary, false, crate::agent_connect::CommandMode::Portable)
                .unwrap();
        let change = merge_settings_hooks_in_file(&settings_path, &portable, false).unwrap();
        assert!(change.changed);
        assert_eq!(change.migrated_legacy, 1);

        let after_install: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(after_install["theme"], "dark");
        let serialized = serde_json::to_string(&after_install).unwrap();
        assert!(serialized.contains("/usr/local/bin/my-linter check"));
        assert!(!serialized.contains("/Applications/Waylode.app"));
        assert!(serialized.contains("waylode-hook command-gate"));

        // Second install is idempotent.
        let second = merge_settings_hooks_in_file(&settings_path, &portable, false).unwrap();
        assert!(!second.changed);

        // Uninstall removes Waylode hooks and preserves the foreign linter hook.
        let rm = remove_waylode_hooks_from_settings(&settings_path, false).unwrap();
        assert!(rm.changed);
        assert!(rm.removed > 0);
        let after_remove: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(after_remove["theme"], "dark");
        let serialized_rm = serde_json::to_string(&after_remove).unwrap();
        assert!(serialized_rm.contains("/usr/local/bin/my-linter check"));
        assert!(!serialized_rm.contains("waylode-hook"));
    }

    #[cfg(unix)]
    #[test]
    fn shell_gate_env_injects_shim_for_local_codex_and_grok_and_fails_cleanly_when_missing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake_hook = dir.path().join("fake-waylode-hook");
        std::fs::write(
            &fake_hook,
            "#!/bin/sh\necho 'waylode-hook 0.2.0'\necho 'subcommands: collision-guard, command-gate, lease, git-wrapper, waylode-shell-gate'\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&fake_hook).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_hook, perms).unwrap();

        let state_dir = dir.path().join("state");
        let injected = HookInjection::Inject(fake_hook.clone());
        for provider in ["codex", "grok", "acp"] {
            let env = shell_gate_env_in(
                provider,
                &injected,
                Some(&state_dir),
                Some(std::ffi::OsStr::new("/bin/zsh")),
                None,
            )
            .expect("shell gate env for local non-Claude provider");
            let shell = env
                .iter()
                .find(|(k, _)| k == "SHELL")
                .map(|(_, v)| v.as_str());
            let real = env
                .iter()
                .find(|(k, _)| k == crate::hooks::shell_gate::REAL_SHELL_ENV)
                .map(|(_, v)| v.as_str());
            assert_eq!(
                shell,
                Some(
                    crate::hooks::shell_gate::shim_path(&state_dir)
                        .to_string_lossy()
                        .as_ref()
                ),
                "{provider}"
            );
            assert_eq!(real, Some("/bin/zsh"), "{provider}");
        }

        // Claude and agy do not receive the shell-gate shim env.
        assert!(
            shell_gate_env_in("claude", &injected, Some(&state_dir), None, None)
                .unwrap()
                .is_empty()
        );
        assert!(
            shell_gate_env_in("agy", &injected, Some(&state_dir), None, None)
                .unwrap()
                .is_empty()
        );

        // Missing hook binary returns Err so caller falls back cleanly / marks unchecked.
        let missing = HookInjection::BinaryMissing("not installed".into());
        assert!(shell_gate_env_in("codex", &missing, Some(&state_dir), None, None).is_err());
        assert!(shell_gate_env_in("grok", &missing, Some(&state_dir), None, None).is_err());
    }
}
