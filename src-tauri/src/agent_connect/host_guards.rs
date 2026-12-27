// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which agents have Waylode's command check (`waylode-hook command-gate`), as
//! the files on this machine say.
//!
//! Read-only, and starts no program. It says what is written where an agent
//! would read it, never that the agent ran it: Waylode can't see that.

use super::ConnectEnv;
use crate::hooks::CURSOR_PLUGIN;
use crate::plugin_bundle::cursor_plugin_dir;
use crate::workbench::agy_plugin::PRODUCER_MARKER;
use serde::Serialize;
use serde_json::Value;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

/// The most of a hooks file that is read.
const MAX_HOOKS_FILE_BYTES: u64 = 1024 * 1024;
/// How many folders of Codex's plugin cache are looked into, at each level.
const MAX_CODEX_DIRS: usize = 64;

/// What the list needs besides the home directory and the Claude profiles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostGuardInputs {
    /// `cursor_command_gate` in `tools.json`; `None` when it can't be read.
    pub cursor_command_gate: Option<bool>,
    /// `CODEX_HOME`, when set.
    pub codex_home: Option<PathBuf>,
}

impl HostGuardInputs {
    pub(super) fn from_this_machine() -> Self {
        Self {
            cursor_command_gate: crate::tool_config::cursor_command_gate_shown(),
            codex_home: std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute()),
        }
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostGuardState {
    /// The agent's Waylode plugin names the check, and it is turned on.
    SetUp,
    /// Turned off in Waylode's settings.
    Off,
    /// No plugin, or its hooks file lacks the check.
    NotSetUp,
    /// Waylode has no such check for this agent.
    NotSupported,
    /// A file that would say could not be read.
    Unknown,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HostGuard {
    pub agent: String,
    pub label: String,
    pub state: HostGuardState,
    pub reason: String,
    /// Whether the agent's plugin still has to be written to match Waylode's
    /// setting, which **Connect your agent** offers to do. Cursor only.
    pub plugin_behind: bool,
}

/// The list for `env`, one row per agent.
pub(super) fn found(env: &ConnectEnv) -> Vec<HostGuard> {
    [
        ("claude", "Claude Code", claude(env)),
        ("cursor", "Cursor", cursor(env)),
        ("codex", "Codex", codex(env)),
        (
            "antigravity",
            "Antigravity",
            (
                HostGuardState::NotSupported,
                "Waylode sets up no check there: Antigravity refused every call a hook didn't \
                 explicitly allow."
                    .to_string(),
            ),
        ),
        (
            "grok",
            "Grok",
            (
                HostGuardState::NotSupported,
                "Waylode has no plugin for Grok.".to_string(),
            ),
        ),
    ]
    .into_iter()
    .map(|(agent, label, (state, reason))| HostGuard {
        plugin_behind: agent == "cursor" && cursor_plugin_behind(env),
        agent: agent.to_string(),
        label: label.to_string(),
        state,
        reason,
    })
    .collect()
}

type Finding = (HostGuardState, String);

fn claude(env: &ConnectEnv) -> Finding {
    let profiles: Vec<PathBuf> = if env.claude_profiles.is_empty() {
        vec![env.home.join(".claude")]
    } else {
        env.claude_profiles
            .iter()
            .map(|dir| dir.clone().unwrap_or_else(|| env.home.join(".claude")))
            .collect()
    };
    let own = if env.hook.is_ok() {
        " Sessions Waylode starts carry it without the plugin."
    } else {
        ""
    };
    for profile in &profiles {
        let named = crate::workbench::claude_hook::waylode_plugin_hooks_in(profile)
            .and_then(|hooks| hooks.map_or(Ok(None), |path| gate_in(&path)));
        match named {
            Err(why) => {
                return (
                    HostGuardState::Unknown,
                    format!("Couldn't read {why}.{own}"),
                )
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                return (
                    HostGuardState::NotSetUp,
                    format!(
                        "The Waylode plugin isn't enabled in {}, or doesn't have it.{own}",
                        profile.display()
                    ),
                )
            }
        }
    }
    (
        HostGuardState::SetUp,
        "Written to the plugin, for the sessions you start yourself. Sessions Waylode starts \
         carry it too."
            .to_string(),
    )
}

fn cursor(env: &ConnectEnv) -> Finding {
    let dir = cursor_plugin_dir(&env.home);
    let marker = dir.join(PRODUCER_MARKER);
    match std::fs::symlink_metadata(&marker) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return (
                HostGuardState::Unknown,
                format!("Couldn't read {}: {e}.", marker.display()),
            );
        }
        _ => {
            return (
                HostGuardState::NotSetUp,
                "Cursor has no Waylode plugin written by this app.".to_string(),
            )
        }
    }
    let entry = match gate_in(&dir.join("hooks").join("cursor-hooks.json")) {
        Err(why) => return (HostGuardState::Unknown, format!("Couldn't read {why}.")),
        Ok(entry) => entry,
    };
    match (env.guards.cursor_command_gate, entry) {
        // An entry somebody added by hand has no mark and follows no setting.
        (_, Some(Gate { marked: false })) => (HostGuardState::SetUp, WRITTEN_TO_CURSOR.to_string()),
        (None, _) => (
            HostGuardState::Unknown,
            "Waylode's settings file can't be read, so the check is not running.".to_string(),
        ),
        (Some(false), _) => (
            HostGuardState::Off,
            "Cursor runs shell commands without asking Waylode.".to_string(),
        ),
        (Some(true), None) => (
            HostGuardState::NotSetUp,
            "It is turned on, but the plugin in Cursor doesn't have it yet. Update the plugin."
                .to_string(),
        ),
        (Some(true), Some(_)) => (HostGuardState::SetUp, WRITTEN_TO_CURSOR.to_string()),
    }
}

/// Whether the plugin in Cursor has the marked entry although the setting is
/// off, or lacks it (or is missing) although it is on.
fn cursor_plugin_behind(env: &ConnectEnv) -> bool {
    let hooks = cursor_plugin_dir(&env.home)
        .join("hooks")
        .join("cursor-hooks.json");
    let marked = matches!(gate_in(&hooks), Ok(Some(Gate { marked: true })));
    env.guards
        .cursor_command_gate
        .is_some_and(|on| on != marked)
}

const WRITTEN_TO_CURSOR: &str = "Written to the plugin. Waylode can't see whether Cursor ran it.";

fn codex(env: &ConnectEnv) -> Finding {
    let home = env
        .guards
        .codex_home
        .clone()
        .unwrap_or_else(|| env.home.join(".codex"));
    let mut unreadable = None;
    let mut seen = false;
    for marketplace in folders(&home.join("plugins").join("cache")) {
        for version in folders(&marketplace.join("waylode")) {
            seen = true;
            match gate_in(&version.join("hooks").join("hooks.json")) {
                Ok(Some(_)) => {
                    return (
                        HostGuardState::SetUp,
                        "The plugin is installed. Codex runs its hooks only after you trust them \
                         with /hooks; Waylode can't see whether you did."
                            .to_string(),
                    )
                }
                Ok(None) => {}
                Err(why) => unreadable = Some(why),
            }
        }
    }
    match unreadable {
        Some(why) => (HostGuardState::Unknown, format!("Couldn't read {why}.")),
        None if seen => (
            HostGuardState::NotSetUp,
            "The Waylode plugin in Codex doesn't have it. Update the plugin in Codex.".to_string(),
        ),
        None => (
            HostGuardState::NotSetUp,
            "The Waylode plugin wasn't found in Codex. Connecting here registers only the MCP \
             server."
                .to_string(),
        ),
    }
}

fn folders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .take(MAX_CODEX_DIRS)
        .collect()
}

/// The command check a hooks file registers.
#[derive(Debug, PartialEq, Eq)]
struct Gate {
    /// Whether every entry of it follows Cursor's setting ([`CURSOR_PLUGIN`]).
    marked: bool,
}

/// The command check named before a tool call in the hooks file at `path`:
/// `None` when there is no file or it names none.
fn gate_in(path: &Path) -> Result<Option<Gate>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None)
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut text = String::new();
    file.take(MAX_HOOKS_FILE_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let parsed: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut gate: Option<Gate> = None;
    for event in ["PreToolUse", "preToolUse"] {
        let entries = parsed["hooks"][event].as_array().into_iter().flatten();
        for entry in entries {
            let nested = entry["hooks"].as_array().into_iter().flatten();
            for command in std::iter::once(entry)
                .chain(nested)
                .filter_map(|handler| handler["command"].as_str())
            {
                let words: Vec<&str> = command.split_whitespace().collect();
                if !command.contains("waylode-hook") || !words.contains(&"command-gate") {
                    continue;
                }
                let marked = words.contains(&CURSOR_PLUGIN);
                gate = Some(Gate {
                    marked: marked && gate.as_ref().is_none_or(|seen| seen.marked),
                });
            }
        }
    }
    Ok(gate)
}

#[cfg(test)]
mod tests {
    use super::super::{CliRun, CliRunner, CommandMode};
    use super::*;

    const GATE: &str = r#"{"hooks":{"PreToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"waylode-hook command-gate"}]}]}}"#;
    const NO_GATE: &str = r#"{"hooks":{"PreToolUse":[{"hooks":[{"command":"waylode-hook collision-guard"}]}],"PostToolUse":[{"hooks":[{"command":"waylode-hook command-gate"}]}]}}"#;
    const MARKED: &str = r#"{"hooks":{"preToolUse":[{"command":"'/a b/waylode-hook' command-gate cursor-plugin"}]}}"#;
    const UNMARKED: &str = r#"{"hooks":{"preToolUse":[{"command":"waylode-hook command-gate"}]}}"#;

    struct NoRunner;
    impl CliRunner for NoRunner {
        fn run(&self, program: &str, _args: &[String]) -> Result<CliRun, String> {
            panic!("the list must start no program, and started {program}")
        }
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The row for `agent` with everything under `home`.
    fn row(home: &Path, agent: &str, switch: Option<bool>) -> HostGuard {
        let find = |_: &str| None;
        let env = ConnectEnv {
            home: home.to_path_buf(),
            antigravity_home: None,
            cargo_bin: home.join(".cargo/bin"),
            mcp: Err("none".into()),
            hook: Ok(home.join("waylode-hook")),
            find_tool: &find,
            runner: &NoRunner,
            command_mode: CommandMode::Portable,
            path_env: None,
            allow_missing_path: false,
            agents_filter: None,
            claude_profiles: Vec::new(),
            include_plugins: false,
            plugin_operation: None,
            guards: HostGuardInputs {
                cursor_command_gate: switch,
                codex_home: None,
            },
        };
        let rows = found(&env);
        assert_eq!(rows.len(), 5);
        rows.into_iter().find(|row| row.agent == agent).unwrap()
    }

    #[test]
    fn nothing_installed_is_never_shown_as_set_up() {
        let home = tempfile::tempdir().unwrap();
        for switch in [None, Some(false), Some(true)] {
            for agent in ["claude", "cursor", "codex"] {
                let row = row(home.path(), agent, switch);
                assert_eq!(row.state, HostGuardState::NotSetUp, "{row:?}");
                let behind = agent == "cursor" && switch == Some(true);
                assert_eq!(row.plugin_behind, behind, "{switch:?}: {row:?}");
            }
            for agent in ["antigravity", "grok"] {
                let row = row(home.path(), agent, switch);
                assert_eq!(row.state, HostGuardState::NotSupported, "{row:?}");
            }
        }
    }

    #[test]
    fn cursors_row_follows_its_plugin_file_and_the_switch() {
        use HostGuardState::{NotSetUp, Off, SetUp, Unknown};
        let home = tempfile::tempdir().unwrap();
        let dir = cursor_plugin_dir(home.path());
        let hooks = dir.join("hooks/cursor-hooks.json");

        // A plugin this app did not write is not counted, whatever it names.
        write(hooks.clone(), MARKED);
        assert_eq!(row(home.path(), "cursor", Some(true)).state, NotSetUp);

        write(dir.join(PRODUCER_MARKER), "");
        let shipped = crate::plugin_bundle::CANONICAL_CURSOR_HOOKS_JSON;
        for (file, off, on, unreadable) in [
            (shipped, Off, NotSetUp, Unknown),
            (MARKED, Off, SetUp, Unknown),
            (UNMARKED, SetUp, SetUp, SetUp),
            ("{", Unknown, Unknown, Unknown),
        ] {
            write(hooks.clone(), file);
            for (switch, expected) in [(Some(false), off), (Some(true), on), (None, unreadable)] {
                let row = row(home.path(), "cursor", switch);
                assert_eq!(row.state, expected, "{switch:?} {file}: {row:?}");
                let behind = switch.is_some_and(|on| on != (file == MARKED));
                assert_eq!(row.plugin_behind, behind, "{switch:?} {file}: {row:?}");
            }
        }
    }

    #[test]
    fn codex_is_set_up_only_by_an_installed_plugin_and_never_said_to_run() {
        let home = tempfile::tempdir().unwrap();
        let plugin = home.path().join(".codex/plugins/cache/any/waylode");
        write(plugin.join("0.1.0/hooks/hooks.json"), NO_GATE);
        let old = row(home.path(), "codex", None);
        assert_eq!(old.state, HostGuardState::NotSetUp, "{old:?}");

        write(plugin.join("0.2.0/hooks/hooks.json"), "{");
        let broken = row(home.path(), "codex", None);
        assert_eq!(broken.state, HostGuardState::Unknown, "{broken:?}");

        write(plugin.join("0.3.0/hooks/hooks.json"), GATE);
        let new = row(home.path(), "codex", None);
        assert_eq!(new.state, HostGuardState::SetUp, "{new:?}");
        assert!(new.reason.contains("only after you trust them"), "{new:?}");
    }

    #[test]
    fn claudes_row_reads_the_enabled_plugins_own_hooks_file() {
        let home = tempfile::tempdir().unwrap();
        let profile = home.path().join(".claude");
        let install = home.path().join("plugin");
        write(
            profile.join("settings.json"),
            r#"{"enabledPlugins":{"waylode@waylode":true}}"#,
        );
        write(
            profile.join("plugins/installed_plugins.json"),
            &serde_json::json!({
                "plugins": { "waylode@waylode": [{ "installPath": install }] }
            })
            .to_string(),
        );
        let state = || row(home.path(), "claude", None).state;
        assert_eq!(state(), HostGuardState::NotSetUp);
        write(install.join("hooks/hooks.json"), NO_GATE);
        assert_eq!(state(), HostGuardState::NotSetUp);
        write(install.join("hooks/hooks.json"), GATE);
        assert_eq!(state(), HostGuardState::SetUp);
        write(profile.join("settings.json"), "{");
        assert_eq!(state(), HostGuardState::Unknown);
    }
}
