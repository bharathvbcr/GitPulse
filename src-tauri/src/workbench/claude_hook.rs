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

use std::path::{Path, PathBuf};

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

/// What a launch does about the hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookInjection {
    /// Put the hook on this launch, run from this binary.
    Inject(PathBuf),
    /// The provider takes no hooks.
    NotApplicable,
    /// The binary could not be found. The launch goes ahead without the hook
    /// and the reason is reported.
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

/// The hook binary: `WAYLODE_HOOK_PATH` (or legacy `GITPULSE_HOOK_PATH`), else
/// the one beside this executable (the app bundle's `Contents/MacOS`, or
/// `target/<profile>` in development) — the way the app finds `waylode-mcp`.
/// An explicit path that is not a file ends the search rather than falling
/// through to a different binary than the one asked for.
pub(crate) fn resolve_binary(
    explicit: Option<&Path>,
    exe: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(explicit) = explicit {
        return if is_executable_file(explicit) {
            Ok(explicit.to_path_buf())
        } else {
            Err(format!(
                "WAYLODE_HOOK_PATH is {}, which is not an executable file",
                explicit.display()
            ))
        };
    }
    let name = if cfg!(windows) {
        "waylode-hook.exe"
    } else {
        HOOK_NAME
    };
    let beside = exe.and_then(Path::parent).map(|dir| dir.join(name));
    match beside {
        Some(path) if is_executable_file(&path) => Ok(path),
        Some(path) => Err(format!("{HOOK_NAME} is not at {}", path.display())),
        None => Err("this app's own path could not be determined".to_owned()),
    }
}

/// The pure decision: inject the binary that was found, or say why not.
pub(crate) fn decide(binary: Result<PathBuf, String>) -> HookInjection {
    match binary {
        Ok(path) => HookInjection::Inject(path),
        Err(reason) => HookInjection::BinaryMissing(reason),
    }
}

/// What `provider`'s launch does about the hook. Claude Code and Codex take
/// launch-time `PreToolUse` hooks (`claude` via `--settings`, `codex` via
/// `-c` config overrides).
///
/// A missing binary is logged here, once per launch, because nothing else
/// will say so: the launch proceeds and the agent runs ungated.
pub(crate) fn for_launch(provider: &str) -> HookInjection {
    if !matches!(provider, "claude" | "codex") {
        return HookInjection::NotApplicable;
    }
    let explicit = crate::env_compat::var_os_compat("WAYLODE_HOOK_PATH", "GITPULSE_HOOK_PATH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    let decision = decide(resolve_binary(explicit.as_deref(), exe.as_deref()));
    if let HookInjection::BinaryMissing(reason) = &decision {
        log::warn!(
            target: "workbench",
            "{provider} launches without the Waylode command gate: {reason}"
        );
    }
    decision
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
    let settings_raw = match std::fs::read_to_string(config_dir.join("settings.json")) {
        Ok(raw) => raw,
        Err(_) => return false,
    };
    let settings: Value = match serde_json::from_str(&settings_raw) {
        Ok(val) => val,
        Err(_) => return false,
    };
    let enabled = settings
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .and_then(|map| map.get("waylode@waylode"))
        .and_then(Value::as_bool)
        == Some(true);
    if !enabled {
        return false;
    }
    let installed_raw =
        match std::fs::read_to_string(config_dir.join("plugins").join("installed_plugins.json")) {
            Ok(raw) => raw,
            Err(_) => return false,
        };
    let installed: Value = match serde_json::from_str(&installed_raw) {
        Ok(val) => val,
        Err(_) => return false,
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
    install_path.is_some_and(|p| Path::new(p).join("hooks").join("hooks.json").is_file())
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
                // On SessionStart, inject only `peer-inbox`; `session-brief` stays
                // with the plugin / Settings copy so brief notices are never duplicated.
                if event == "SessionStart" {
                    hook_list.retain(|hook| {
                        hook.get("command")
                            .and_then(Value::as_str)
                            .and_then(|c| c.strip_prefix(&prefix))
                            .is_some_and(|rest| rest == "peer-inbox")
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

/// Minimum Claude Code version documented to support `"onFailure": "block"` on
/// `PreToolUse` hooks (spec 004 research: Claude Code v2.1.295+).
pub const MIN_ON_FAILURE_BLOCK_CLAUDE_VERSION: (u32, u32, u32) = (2, 1, 295);

/// Parses a `claude --version` string (e.g. `"2.1.295 (Claude Code)"`) and
/// returns `true` iff the probed version supports `"onFailure": "block"`.
#[must_use]
pub fn claude_version_supports_on_failure_block(version_output: &str) -> bool {
    let token = version_output
        .split_whitespace()
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()));
    let Some(raw) = token else {
        return false;
    };
    let core = raw.split(['-', '+']).next().unwrap_or(raw);
    let mut parts = core.split('.');
    let (Some(maj), Some(min), Some(patch)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let (Ok(maj), Ok(min), Ok(patch)) =
        (maj.parse::<u32>(), min.parse::<u32>(), patch.parse::<u32>())
    else {
        return false;
    };
    (maj, min, patch) >= MIN_ON_FAILURE_BLOCK_CLAUDE_VERSION
}

/// Builds remote `PreToolUse` hook entries from the canonical plugin manifest,
/// setting `"onFailure": "block"` on deciding hooks (`collision-guard`,
/// `command-gate`) ONLY when `remote_claude_version` proves the remote Claude
/// binary supports it (spec 004 T-38).
pub fn remote_pre_tool_use_hooks(
    hook_binary: &str,
    remote_claude_version: Option<&str>,
) -> Result<Value, String> {
    let manifest: Value = serde_json::from_str(PLUGIN_HOOKS)
        .map_err(|e| format!("the plugin hook manifest is not JSON: {e}"))?;
    let mut groups = manifest
        .pointer("/hooks/PreToolUse")
        .cloned()
        .ok_or("the plugin hook manifest has no PreToolUse hooks")?;
    let add_on_failure =
        remote_claude_version.is_some_and(claude_version_supports_on_failure_block);
    let prefix = format!("{HOOK_NAME} ");
    let quoted = shell_quote(hook_binary);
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
            if let Some(rest) = command.strip_prefix(&prefix) {
                hook["command"] = json!(format!("{quoted} {rest}"));
                let subcommand = rest.split_whitespace().next().unwrap_or("");
                if add_on_failure && matches!(subcommand, "collision-guard" | "command-gate") {
                    hook["onFailure"] = json!("block");
                }
            }
        }
    }
    Ok(groups)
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

/// Serializes a subset of JSON values (strings, booleans, integers, arrays,
/// objects) into a single-line TOML inline value for Codex `-c key=value`
/// overrides.
fn json_to_toml_inline(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c.is_control() => {
                        return Err(format!(
                            "cannot encode control character U+{:04X} in Codex hook config",
                            c as u32
                        ));
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
            Ok(out)
        }
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.to_owned()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(json_to_toml_inline(item)?);
            }
            Ok(format!("[{}]", parts.join(",")))
        }
        Value::Object(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (k, v) in map {
                let key = if k
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    && !k.is_empty()
                {
                    k.clone()
                } else {
                    json_to_toml_inline(&Value::String(k.clone()))?
                };
                parts.push(format!("{key}={}", json_to_toml_inline(v)?));
            }
            Ok(format!("{{{}}}", parts.join(",")))
        }
        Value::Null => Err("TOML does not support null values in Codex hook config".to_owned()),
    }
}

/// Codex CLI `-c` overrides that enable hooks and inject Waylode's `PreToolUse`
/// guard hooks (`collision-guard` and `command-gate`) even when the user's
/// Codex profile has not enabled the Waylode plugin manually.
pub(crate) fn codex_launch_flags(binary: &Path) -> Result<Vec<String>, String> {
    codex_launch_flags_for(binary, cfg!(windows))
}

/// [`codex_launch_flags`] parameterized over platform (`windows`).
pub(crate) fn codex_launch_flags_for(binary: &Path, windows: bool) -> Result<Vec<String>, String> {
    let hooks = settings_hooks_for(binary, windows)?;
    let pre_tool_use = hooks
        .get("PreToolUse")
        .ok_or_else(|| "the plugin hook manifest has no PreToolUse hooks".to_owned())?;
    let encoded = json_to_toml_inline(pre_tool_use)?;
    Ok(vec![
        "-c".to_owned(),
        "features.codex_hooks=true".to_owned(),
        "-c".to_owned(),
        format!("hooks.PreToolUse={encoded}"),
    ])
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
    #[test]
    fn every_claude_launch_is_injected_when_the_binary_is_there() {
        let dir = temp("launch");
        let binary = dir.join("waylode-hook");
        write(&dir, "waylode-hook", "#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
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
        let exe = dir.join("waylode");
        let hook_path = dir.join(if cfg!(windows) {
            "waylode-hook.exe"
        } else {
            "waylode-hook"
        });
        let err = resolve_binary(None, Some(&exe)).unwrap_err();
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
            assert!(resolve_binary(None, Some(&exe)).is_err());
            std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(resolve_binary(None, Some(&exe)), Ok(hook_path.clone()));
        assert!(resolve_binary(None, None).is_err());
        // An explicit path that is wrong does not fall back to the sibling.
        let wrong = dir.join("elsewhere");
        let err = resolve_binary(Some(&wrong), Some(&exe)).unwrap_err();
        assert!(err.contains("WAYLODE_HOOK_PATH"), "{err}");
        assert_eq!(resolve_binary(Some(&hook_path), None), Ok(hook_path));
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
        // SessionStart injects peer-inbox only (never session-brief).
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
    fn codex_launches_are_injected_when_the_binary_is_there() {
        let dir = temp("codex-launch");
        let binary = dir.join("waylode-hook");
        write(&dir, "waylode-hook", "#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let decision = {
            let serial = crate::test_support::env::env_serial();
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("GITPULSE_HOOK_PATH")
                .set("WAYLODE_HOOK_PATH", &binary);
            for_launch("codex")
        };
        assert_eq!(decision, HookInjection::Inject(binary.clone()));

        let flags = codex_launch_flags_for(&binary, false).unwrap();
        assert_eq!(flags[0], "-c");
        assert_eq!(flags[1], "features.codex_hooks=true");
        assert_eq!(flags[2], "-c");
        assert!(flags[3].starts_with("hooks.PreToolUse=["), "{}", flags[3]);
        assert!(flags[3].contains("collision-guard"), "{}", flags[3]);
        assert!(flags[3].contains("command-gate"), "{}", flags[3]);
        assert!(flags[3].contains("timeout=10"), "{}", flags[3]);
    }

    #[test]
    fn other_providers_are_never_injected() {
        assert_eq!(for_launch("agy"), HookInjection::NotApplicable);
        assert_eq!(for_launch("grok"), HookInjection::NotApplicable);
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
                                == Some("peer-inbox")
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
                                || sh["command"].as_str().unwrap() == "waylode-hook peer-inbox"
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
    fn remote_pre_tool_use_sets_on_failure_block_only_when_probed_claude_supports_it() {
        assert!(!claude_version_supports_on_failure_block(""));
        assert!(!claude_version_supports_on_failure_block(
            "2.1.294 (Claude Code)"
        ));
        assert!(claude_version_supports_on_failure_block(
            "2.1.295 (Claude Code)"
        ));
        assert!(claude_version_supports_on_failure_block("claude 2.1.332"));
        assert!(claude_version_supports_on_failure_block("3.0.0-beta.1"));

        let supported =
            remote_pre_tool_use_hooks("waylode-hook", Some("2.1.295 (Claude Code)")).unwrap();
        for group in supported.as_array().unwrap() {
            for hook in group["hooks"].as_array().unwrap() {
                assert_eq!(hook["onFailure"], json!("block"), "{hook}");
            }
        }

        for old_or_unknown in [None, Some("2.1.294 (Claude Code)"), Some("unknown")] {
            let unsupported = remote_pre_tool_use_hooks("waylode-hook", old_or_unknown).unwrap();
            for group in unsupported.as_array().unwrap() {
                for hook in group["hooks"].as_array().unwrap() {
                    assert!(
                        hook.get("onFailure").is_none(),
                        "older/unknown Claude ({old_or_unknown:?}) must not receive onFailure: {hook}"
                    );
                }
            }
        }
    }
}
