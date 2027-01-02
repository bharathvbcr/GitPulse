// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Persisted paths for optional external CLIs (`devmap`, `manvi`).
//!
//! Lives in the platform config dir (mirroring [`crate::logging`]'s
//! `default_log_dir` shape, but under Application Support / config rather
//! than Logs). `GITPULSE_TOOL_CONFIG` overrides the path so tests cannot
//! write the user's real file.
//!
//! Writes are atomic (temp + `sync_all` + rename). A saved path that no
//! longer resolves is reported as stale with its reason — never silently
//! dropped, never silently used.

use crate::enterprise_policy::locks as policy_locks;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const CONFIG_VERSION: u32 = 1;
pub const TOOL_CONFIG_ENV: &str = "WAYLODE_TOOL_CONFIG";
pub const LEGACY_TOOL_CONFIG_ENV: &str = "GITPULSE_TOOL_CONFIG";

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_true(v: &bool) -> bool {
    *v
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolPaths {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

/// What an agent CLI started from a terminal tab begins with.
///
/// Host-scoped, for the same reason [`SessionAlertSettings`] is: a terminal
/// session exists whether or not the user has ever opened a task, so a
/// workbench database is not available to read at spawn time.
///
/// # Why the flags are not here
///
/// This stores mode *names* only. Which flag means "plan" for which CLI is
/// [`crate::workbench::terminal_command`]'s table and nowhere else — the same
/// table the workbench handoff uses. Storing expanded flags would freeze one
/// provider's spelling into the user's config file, where a CLI that renamed
/// a flag would leave a stored value nothing validates.
///
/// # Why bypass is stored but never silently applied
///
/// `sanitizeHandoff` refuses to *restore* bypass for the workbench handoff,
/// on the grounds that a mode which disables a safety control must be chosen
/// deliberately. That reasoning is about acknowledgement, not about storage:
/// what must not happen is a launch that skips permission checks without the
/// user saying so at that moment. So a stored `bypass` is honoured as a
/// preference and the acknowledgement is asked for per launch —
/// `terminal_command::apply_permission_mode` refuses the expansion without
/// one, so a frontend that forgot to ask cannot produce a bypassed session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentDefaults {
    /// Default permission mode per agent CLI, keyed by launcher name
    /// (`claude`, `codex`, `grok`, `agy`).
    ///
    /// A map rather than one field per provider so that a provider gaining a
    /// policy does not change this shape, and absent means "the CLI's own
    /// default" — which is distinct from any mode this could name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub permission: std::collections::BTreeMap<String, String>,
    /// How many task attempts may be live at once across every repository,
    /// passed to the store as `runs.prepare`'s `max_active_runs`. Absent means
    /// the store's own default ([`DEFAULT_LIVE_RUNS`]); the bound is the
    /// store's ceiling ([`MAX_LIVE_RUNS`]), a resource limit on one machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_live_runs: Option<u32>,
    /// Which of Claude Code's settings files an agent GitPulse starts in a
    /// terminal loads, passed as `--setting-sources`. Absent means the CLI's
    /// own default — all of [`CLAUDE_SETTING_SOURCES`] — so nothing changes
    /// for a user who never chose; a stored value is a non-empty proper
    /// subset in that order.
    ///
    /// Leaving out `project` and `local` stops a repository's own
    /// `.claude/settings*.json` from widening the permissions of an agent
    /// working in it, and also drops that project's permission rules, hooks,
    /// `CLAUDE.md`, rules, skills, subagents, commands and MCP servers, which
    /// is why it is a choice and not a default. The managed lane always
    /// runs with `user` only; that is Manvi's decision, not this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_setting_sources: Option<Vec<String>>,
    /// How many terminal sessions may be open at once across every
    /// repository — shells, agent tabs and task terminals alike. Absent means
    /// [`DEFAULT_TERMINAL_SESSIONS`]; the bound is [`MAX_TERMINAL_SESSIONS`].
    /// The app applies it to its live session registry at start and on save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_terminal_sessions: Option<u32>,
    /// Terminal sessions are held by a process of their own,
    /// `gitpulse-ptyd`, and keep running when GitPulse quits or crashes
    /// (`docs/TERMINAL_HOST.md`). Absent means off: the sessions live in the
    /// app, as they always have. Read once, when the app starts.
    ///
    /// The same choice hosts the managed agent runtime outside the app
    /// (`harness::hosted`): Manvi's `serve --listen`, so managed Codex and
    /// Claude runs also keep running when GitPulse quits and are adopted on
    /// the next launch — when the installed Manvi can serve on a socket, and
    /// with Settings saying so when it cannot. That half is read each time the
    /// agent runtime starts, not once. Default off, with the same posture as
    /// the terminal host: agents keep the repository's trust after the window
    /// closes, and changing the default is gated on a security sign-off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_terminals_running: Option<bool>,
    /// Whether MCP / `gitpulse-hook term` callers inside a trusted repository
    /// may list and read secret-scrubbed screen output from user-opened shells
    /// (`include_repo_shells: true`). Off by default (`false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_agent_shell_reads: Option<bool>,
    /// Which model each agent CLI starts with, keyed by launcher name — for a
    /// plain agent tab and a task terminal attempt alike. Absent means the
    /// CLI's own choice (its settings files, its environment, its default),
    /// which is why an entry is never stored empty.
    ///
    /// Model *names* and levels only, like `permission`: which flag carries
    /// them is `terminal_command::model_control`'s table. The managed lane is
    /// not affected — Manvi builds that command line.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, ModelChoice>,
    /// The model an agent CLI starts with when GitPulse launches it to write a
    /// commit (`purpose: "commit"` on `cmd_terminal_spawn`), keyed by launcher
    /// like [`Self::models`]. An entry REPLACES the launcher's `models` entry
    /// whole for that launch — fields are never merged, because a merge could
    /// pair a small model with a main-model advisor that Claude Code refuses
    /// at runtime. Absent means the launcher's `models` entry, unchanged.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub commit_models: std::collections::BTreeMap<String, ModelChoice>,
    /// The person's own command deny rules, checked by `waylode-hook
    /// command-gate` (in Cursor once [`cursor_command_gate`] is on) and Mavi's
    /// approval gate ahead of Manvi's answer. A match on the command's text:
    /// the same command, a prefix that ends at a word, or `*` wildcards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_deny_rules: Vec<String>,
    /// When `true`, `waylode-hook command-gate` and Mavi's approval gate fail
    /// closed (deny/refuse) on unreadable payloads, missing command/cwd,
    /// harness timeouts, and gate errors instead of failing open with a notice.
    /// Defaults to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_gate_fail_closed: Option<bool>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// One launcher's model settings. Every field is optional and absent means
/// "whatever the CLI would choose"; which fields a launcher takes is
/// `terminal_command::model_fields`, and a field it does not take is refused
/// at save rather than silently left out of the launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelChoice {
    /// The model: an alias (`opus`, `opusplan`, `sonnet[1m]`), a full id, or
    /// for Antigravity a slug from `agy models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort, one of `terminal_command::EFFORT_LEVELS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Models Claude Code falls back to, in order, when the main one is
    /// overloaded or unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Vec<String>>,
    /// The model Claude Code's server-side advisor tool consults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisor: Option<String>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl ModelChoice {
    /// Whether there is nothing to store, which is stored as no entry at all.
    /// A newer build's key counts: dropping the entry would lose it.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether this build has something to apply at a launch. An entry holding
    /// only a newer build's keys is kept on disk and chooses nothing here.
    fn chooses_something(&self) -> bool {
        self.model.is_some()
            || self.effort.is_some()
            || self.fallback.is_some()
            || self.advisor.is_some()
    }
}

/// The most launchers a model map may name; there are four today.
const MAX_MODEL_ENTRIES: usize = 16;

/// Bounds on user-defined command deny rules stored in `tools.json`.
pub const MAX_COMMAND_DENY_RULES: usize = 128;
pub const MAX_COMMAND_DENY_RULE_LEN: usize = 512;

/// Normalizes and validates user-defined command deny rules: trimmed, non-empty,
/// free of ASCII control characters, bounded in count and length, and deduplicated
/// in insertion order.
pub fn canonical_command_deny_rules(rules: &[String]) -> Result<Vec<String>, String> {
    if rules.len() > MAX_COMMAND_DENY_RULES {
        return Err(format!(
            "Too many command deny rules (at most {MAX_COMMAND_DENY_RULES})"
        ));
    }
    let mut out = Vec::with_capacity(rules.len());
    for raw in rules {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Command deny rules cannot be empty".into());
        }
        if trimmed.len() > MAX_COMMAND_DENY_RULE_LEN {
            return Err(format!(
                "Command deny rule exceeds {MAX_COMMAND_DENY_RULE_LEN} bytes"
            ));
        }
        if trimmed.chars().any(|c| c.is_control()) {
            return Err("Command deny rules cannot contain control characters".into());
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

/// The stored deny rules this build can apply, without duplicates, and the
/// entries it cannot: not a rule, or past the count it checks.
fn split_deny_rules(stored: Vec<serde_json::Value>) -> (Vec<String>, Vec<serde_json::Value>) {
    let mut rules: Vec<String> = Vec::new();
    let mut unread = Vec::new();
    for entry in stored {
        let one = entry
            .as_str()
            .map(str::to_owned)
            .and_then(|text| canonical_command_deny_rules(&[text]).ok())
            .and_then(|mut rule| rule.pop());
        match one {
            Some(rule) if rules.contains(&rule) => {}
            Some(rule) if rules.len() < MAX_COMMAND_DENY_RULES => rules.push(rule),
            _ => unread.push(entry),
        }
    }
    (rules, unread)
}

/// Terminal sessions open at once when nothing is stored.
pub const DEFAULT_TERMINAL_SESSIONS: u32 = crate::terminal::DEFAULT_PTY_SESSIONS as u32;
/// The most a user may choose: the terminal module's resource ceiling.
pub const MAX_TERMINAL_SESSIONS: u32 = crate::terminal::MAX_PTY_SESSIONS as u32;

/// Claude Code's settings sources, in the order `--setting-sources` names
/// them. Choosing all of them is the same as passing nothing.
pub const CLAUDE_SETTING_SOURCES: [&str; 3] = ["user", "project", "local"];

/// The setting-sources choice as it is stored and passed: known names only,
/// at least one, each once, in [`CLAUDE_SETTING_SOURCES`] order — and `None`
/// when every source is chosen, because that is the CLI's own default and
/// passing it would only pin today's list of sources.
pub fn canonical_setting_sources(chosen: &[String]) -> Result<Option<Vec<String>>, String> {
    if chosen.len() > 16 {
        return Err("Too many Claude settings sources".into());
    }
    if let Some(unknown) = chosen
        .iter()
        .find(|source| !CLAUDE_SETTING_SOURCES.contains(&source.as_str()))
    {
        return Err(format!(
            "{unknown:?} is not a Claude Code settings source (user, project or local)"
        ));
    }
    let kept: Vec<String> = CLAUDE_SETTING_SOURCES
        .iter()
        .filter(|source| chosen.iter().any(|c| c == *source))
        .map(|source| (*source).to_owned())
        .collect();
    match kept.len() {
        0 => Err("Claude Code needs at least one settings source".into()),
        n if n == CLAUDE_SETTING_SOURCES.len() => Ok(None),
        _ => Ok(Some(kept)),
    }
}

/// The store's own default for live attempts, used when nothing is stored.
pub const DEFAULT_LIVE_RUNS: u32 = dc_store::workbench::DEFAULT_ACTIVE_RUNS as u32;
/// The most the store accepts. Manvi's managed runner refuses past the same
/// number, so a limit this allows is never refused one layer down.
pub const MAX_LIVE_RUNS: u32 = dc_store::workbench::MAX_ACTIVE_RUNS_CEILING as u32;

impl AgentDefaults {
    /// The limit a launch passes to the store: the stored one, or the default.
    pub fn live_runs(&self) -> u32 {
        self.max_live_runs.unwrap_or(DEFAULT_LIVE_RUNS)
    }

    /// Whether managed agent runs live in a hosted Manvi rather than closing
    /// with the app. (On Unix, terminal sessions always live in `gitpulse-ptyd`.)
    pub fn keeps_terminals_running(&self) -> bool {
        self.keep_terminals_running.unwrap_or(true)
    }

    /// Whether authenticated agents may read secret-scrubbed output from
    /// user-opened shell tabs inside the same trusted repository.
    pub fn allows_agent_shell_reads(&self) -> bool {
        self.allow_agent_shell_reads.unwrap_or(false)
    }

    /// The terminal session limit to apply: the stored one, or the default.
    pub fn terminal_sessions(&self) -> u32 {
        self.max_terminal_sessions
            .unwrap_or(DEFAULT_TERMINAL_SESSIONS)
    }

    /// The value for `--setting-sources`, or `None` to pass nothing.
    pub fn claude_setting_sources_arg(&self) -> Option<String> {
        self.claude_setting_sources
            .as_ref()
            .map(|sources| sources.join(","))
    }

    /// Rejects anything the launch path would later have to refuse or ignore.
    ///
    /// Validity is asked of the policy table rather than restated here, so a
    /// mode this accepts is exactly a mode that expands. The bounds come
    /// first: they are what keeps a hand-edited `tools.json` from making the
    /// settings panel render an unbounded list.
    pub fn validate(&self) -> Result<(), String> {
        if self.permission.len() > 16 {
            return Err("Too many agent permission defaults".into());
        }
        for (launcher, mode) in &self.permission {
            crate::workbench::terminal_command::validate_permission_default(launcher, mode)?;
        }
        if let Some(limit) = self.max_live_runs {
            if !(1..=MAX_LIVE_RUNS).contains(&limit) {
                return Err(format!(
                    "Agents running at once must be between 1 and {MAX_LIVE_RUNS}"
                ));
            }
        }
        if let Some(sources) = &self.claude_setting_sources {
            canonical_setting_sources(sources)?;
        }
        if let Some(limit) = self.max_terminal_sessions {
            if !(1..=MAX_TERMINAL_SESSIONS).contains(&limit) {
                return Err(format!(
                    "Terminal sessions open at once must be between 1 and {MAX_TERMINAL_SESSIONS}"
                ));
            }
        }
        if self.models.len() > MAX_MODEL_ENTRIES {
            return Err("Too many agent model settings".into());
        }
        for (launcher, choice) in &self.models {
            crate::workbench::terminal_command::validate_model_choice(launcher, choice)?;
        }
        if self.commit_models.len() > MAX_MODEL_ENTRIES {
            return Err("Too many agent commit model settings".into());
        }
        for (launcher, choice) in &self.commit_models {
            crate::workbench::terminal_command::validate_model_choice(launcher, choice)?;
        }
        canonical_command_deny_rules(&self.command_deny_rules)?;
        Ok(())
    }

    /// The model choice a launch of `launcher` applies, if one is stored.
    pub fn model_for(&self, launcher: &str) -> Option<&ModelChoice> {
        self.models
            .get(launcher.trim())
            .filter(|choice| choice.chooses_something())
    }

    /// The model choice for a commit launch of `launcher`, if one is stored.
    pub fn commit_model_for(&self, launcher: &str) -> Option<&ModelChoice> {
        self.commit_models
            .get(launcher.trim())
            .filter(|choice| choice.chooses_something())
    }

    /// The model choice one launch applies. A commit launch takes the commit
    /// entry whole when there is one and the main entry otherwise; any other
    /// launch takes the main entry.
    pub fn model_for_launch(
        &self,
        launcher: &str,
        purpose: Option<LaunchPurpose>,
    ) -> Option<&ModelChoice> {
        match purpose {
            Some(LaunchPurpose::Commit) => self
                .commit_model_for(launcher)
                .or_else(|| self.model_for(launcher)),
            None => self.model_for(launcher),
        }
    }
}

/// What a terminal launch is for, when that changes the model it starts on.
/// It selects the model and nothing else: permission mode, hooks and resume
/// do not read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPurpose {
    Commit,
}

impl LaunchPurpose {
    /// Reads the wire value: absent is no purpose, `"commit"` is a commit, and
    /// anything else is refused rather than ignored, so a typo cannot launch
    /// on the wrong model unannounced.
    pub fn parse(raw: Option<&str>) -> Result<Option<Self>, String> {
        match raw {
            None => Ok(None),
            Some("commit") => Ok(Some(Self::Commit)),
            Some(other) => Err(format!(
                "{other:?} is not a terminal launch purpose (only \"commit\")"
            )),
        }
    }
}

/// `agent_defaults` as it is written to disk: the permission map, nothing else.
///
/// That is exactly the block v1.3.5 reads, and v1.3.5 reads it with
/// `deny_unknown_fields` — one key it does not know there costs that build
/// every stored permission default, and its next save writes them away. So
/// agent settings added since live in [`StoredAgentLaunch`], a block of its
/// own that an older build skips. Read without `deny_unknown_fields`, so a
/// newer build's addition here costs this one only that key.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredAgentPermissions {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub permission: std::collections::BTreeMap<String, String>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// `agent_launch` on disk: the agent settings added after v1.3.5.
///
/// Read key by key (see its `Deserialize`), so a value this build cannot read
/// costs that one setting, and a key it does not know is skipped.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct StoredAgentLaunch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_live_runs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_setting_sources: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_terminal_sessions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_terminals_running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_agent_shell_reads: Option<bool>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, ModelChoice>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub commit_models: std::collections::BTreeMap<String, ModelChoice>,
    /// Kept as stored, entries this build cannot read included, so that they
    /// are reported ([`command_deny_rules`]) and a later save does not drop them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command_deny_rules: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_gate_fail_closed: Option<bool>,
}

/// A model map (`agent_launch.models` or `agent_launch.commit_models`, named
/// by `label`), read launcher by launcher: an entry this build
/// cannot read costs that launcher's model setting and nothing else, and a
/// key inside an entry that a newer build added is kept unapplied
/// ([`ModelChoice::extra`]) rather than costing the fields this build knows.
fn lenient_models(
    label: &str,
    value: Option<&serde_json::Value>,
) -> std::collections::BTreeMap<String, ModelChoice> {
    let mut models = std::collections::BTreeMap::new();
    let Some(value) = value else {
        return models;
    };
    let serde_json::Value::Object(entries) = value else {
        log::warn!(target: "tool_config", "ignoring agent_launch.{label}: not an object");
        return models;
    };
    for (launcher, entry) in entries {
        let serde_json::Value::Object(fields) = entry else {
            log::warn!(target: "tool_config", "ignoring agent_launch.{label}.{launcher}: not an object");
            continue;
        };
        for key in fields.keys() {
            if !crate::workbench::terminal_command::MODEL_FIELDS.contains(&key.as_str()) {
                log::warn!(target: "tool_config", "keeping agent_launch.{label}.{launcher}.{key} without applying it: not a field this build knows");
            }
        }
        match serde_json::from_value::<ModelChoice>(entry.clone()) {
            Ok(choice) => {
                models.insert(launcher.clone(), choice);
            }
            Err(error) => log::warn!(
                target: "tool_config",
                "ignoring unreadable agent_launch.{label}.{launcher}, keeping the other agent settings: {error}"
            ),
        }
    }
    models
}

impl StoredAgentLaunch {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl<'de> Deserialize<'de> for StoredAgentLaunch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let serde_json::Value::Object(fields) = raw else {
            log::warn!(target: "tool_config", "ignoring agent_launch: not an object");
            return Ok(Self::default());
        };
        fn field<T: serde::de::DeserializeOwned>(
            fields: &serde_json::Map<String, serde_json::Value>,
            key: &str,
        ) -> Option<T> {
            let value = fields.get(key)?;
            match serde_json::from_value(value.clone()) {
                Ok(read) => Some(read),
                Err(error) => {
                    log::warn!(
                        target: "tool_config",
                        "ignoring unreadable agent_launch.{key}, keeping the other agent settings: {error}"
                    );
                    None
                }
            }
        }
        Ok(Self {
            max_live_runs: field(&fields, "max_live_runs"),
            claude_setting_sources: field(&fields, "claude_setting_sources"),
            max_terminal_sessions: field(&fields, "max_terminal_sessions"),
            keep_terminals_running: field(&fields, "keep_terminals_running"),
            allow_agent_shell_reads: field(&fields, "allow_agent_shell_reads"),
            models: lenient_models("models", fields.get("models")),
            commit_models: lenient_models("commit_models", fields.get("commit_models")),
            command_deny_rules: match fields.get("command_deny_rules") {
                None | Some(serde_json::Value::Null) => Vec::new(),
                Some(serde_json::Value::Array(rules)) => rules.clone(),
                Some(other) => vec![other.clone()],
            },
            command_gate_fail_closed: field(&fields, "command_gate_fail_closed"),
        })
    }
}

/// Reads `agent_defaults` without being able to fail.
///
/// Goes through `Value` so a block of the wrong shape is buffered and then
/// dropped, rather than failing the parse of the whole file.
fn lenient_agent_defaults<'de, D>(deserializer: D) -> Result<StoredAgentPermissions, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable agent_defaults block, using no stored default: {error}"
        );
        StoredAgentPermissions::default()
    }))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnboardingState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_tools: Vec<String>,
    #[serde(default)]
    pub dismissed: bool,
}

/// How GitPulse handles an agent session asking for attention.
///
/// Host-scoped and kept here rather than in the workbench profile for one
/// reason that decides it: the PTY reader thread and the cleaner-style native
/// worker both have to read this without a workbench database, and a terminal
/// session exists whether or not the user has ever opened a task. The
/// workbench's own `work_notification_settings` row governs *activity* notices
/// and is a different question with a different lifetime.
///
/// Quiet hours are local minutes of the day, `0..=1439`, and are either both
/// set or both unset — the same shape, and the same wrapping rule, that the
/// store applies to activity notices. `notify::policy::in_quiet_hours` is the
/// single implementation of that rule, and a contract test drives the store to
/// prove the two still agree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionAlertSettings {
    /// Whether a terminal session may raise an OS notification at all.
    pub enabled: bool,
    /// Whether those notifications carry a sound.
    pub sound: bool,
    /// Whether a plain login shell's bell counts as attention.
    ///
    /// Off by default and deliberately so: `BEL` from a shell is usually
    /// readline telling you a completion was ambiguous, not a request for you.
    /// Agent launchers are the case this feature exists for.
    pub shell_bell: bool,
    /// Whether GitPulse adds each CLI's documented notification flags to the
    /// agent sessions it launches. Session-only; no file of the user's is
    /// written, and a key the user set elsewhere is otherwise untouched.
    pub configure_agents: bool,
    /// Whether GitPulse listens on its local socket for agent hook reports.
    pub hook_bridge: bool,
    pub quiet_start: Option<u16>,
    pub quiet_end: Option<u16>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for SessionAlertSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            sound: false,
            shell_bell: false,
            configure_agents: true,
            hook_bridge: true,
            quiet_start: None,
            quiet_end: None,
            extra: serde_json::Map::new(),
        }
    }
}

impl SessionAlertSettings {
    pub fn validate(&self) -> Result<(), String> {
        let bound = |m: Option<u16>| m.is_none_or(|m| m <= 1439);
        if !bound(self.quiet_start) || !bound(self.quiet_end) {
            return Err("Quiet hours must be local minutes of the day".into());
        }
        if self.quiet_start.is_some() != self.quiet_end.is_some() {
            return Err("Quiet hours need both a start and an end".into());
        }
        if self.quiet_start.is_some() && self.quiet_start == self.quiet_end {
            return Err("Quiet-hour start and end must differ".into());
        }
        Ok(())
    }

    /// Reads `session_alerts` from `tools.json` one field at a time so an
    /// unknown future key or a single malformed field never breaks parsing of
    /// the entire `tools.json` file on downgrade.
    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut settings = Self::default();
        let Some(object) = raw.as_object() else {
            if !raw.is_null() {
                log::warn!(
                    target: "tool_config",
                    "ignoring unreadable session_alerts block (not an object), keeping defaults"
                );
            }
            return settings;
        };
        fn field<T: serde::de::DeserializeOwned>(
            object: &serde_json::Map<String, serde_json::Value>,
            name: &str,
            into: &mut T,
        ) {
            if let Some(value) = object.get(name) {
                match serde_json::from_value(value.clone()) {
                    Ok(read) => *into = read,
                    Err(error) => log::warn!(
                        target: "tool_config",
                        "ignoring unreadable session_alerts.{name}, keeping its default: {error}"
                    ),
                }
            }
        }
        field(object, "enabled", &mut settings.enabled);
        field(object, "sound", &mut settings.sound);
        field(object, "shell_bell", &mut settings.shell_bell);
        field(object, "configure_agents", &mut settings.configure_agents);
        field(object, "hook_bridge", &mut settings.hook_bridge);
        field(object, "quiet_start", &mut settings.quiet_start);
        field(object, "quiet_end", &mut settings.quiet_end);
        for (key, value) in object {
            if !matches!(
                key.as_str(),
                "enabled"
                    | "sound"
                    | "shell_bell"
                    | "configure_agents"
                    | "hook_bridge"
                    | "quiet_start"
                    | "quiet_end"
            ) {
                settings.extra.insert(key.clone(), value.clone());
            }
        }
        if settings.validate().is_err() {
            log::warn!(
                target: "tool_config",
                "ignoring invalid session_alerts quiet hours, clearing them"
            );
            settings.quiet_start = None;
            settings.quiet_end = None;
        }
        settings
    }
}

fn lenient_session_alerts<'de, D>(deserializer: D) -> Result<SessionAlertSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(SessionAlertSettings::from_stored(raw))
}

/// GitPulse's Lappi switches (`docs/caller-contract.md` in Lappi-decision).
///
/// All switches default to off and are independent: recording is not asking,
/// and nothing recorded is ever sent anywhere. `LAPPI_COLLECT=0` in the
/// environment forces recording off whatever this says (`crate::lappi`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LappiSettings {
    /// "Ask Lappi on ambiguous commit types".
    #[serde(default)]
    pub ask_on_ambiguous_commit_type: bool,
    /// "Ask Lappi on PR triage".
    #[serde(default)]
    pub ask_on_pr_triage: bool,
    /// "Record Lappi caller data (local only)".
    #[serde(default)]
    pub record_caller_data: bool,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl LappiSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn lenient_lappi<'de, D>(deserializer: D) -> Result<LappiSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable lappi block, both Lappi switches stay off: {error}"
        );
        LappiSettings::default()
    }))
}

/// What the CI watch asks GitHub about beyond the branches of tasks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiWatchSettings {
    /// When true, the `mavi/` branches of recent local Mavi threads are watched
    /// too, and a finished run raises a notification. Off by default: it asks
    /// GitHub about repositories nothing else would.
    #[serde(default)]
    pub mavi_branches: bool,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl CiWatchSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn lenient_ci_watch<'de, D>(deserializer: D) -> Result<CiWatchSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable ci_watch block, Manvi branches are not watched: {error}"
        );
        CiWatchSettings::default()
    }))
}

/// Opt-in commit message provenance trailer settings.
///
/// Off by default so generated commit messages stay trailer-free unless the
/// user explicitly enables `Assisted-by:` trailers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitTrailerSettings {
    /// When true, append a verified `Assisted-by:` trailer to generated commit
    /// messages while continuing to strip unverified `Co-Authored-By:` and
    /// `Signed-Off-By:` lines.
    #[serde(default)]
    pub assisted_by: bool,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl CommitTrailerSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn lenient_commit_trailers<'de, D>(deserializer: D) -> Result<CommitTrailerSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable commit_trailers block, Assisted-by trailers stay off: {error}"
        );
        CommitTrailerSettings::default()
    }))
}

/// What the `command-gate` hook does with a heavy command while the host is
/// overloaded (`hooks::load_gate`). Stored as its own top-level key,
/// `host_load_hook_mode`: a build older than this one keeps an unknown
/// top-level key as it was read, but would throw away the whole `host_load`
/// block over a key it does not know (that struct refuses unknown fields), and
/// would drop an unknown key inside `host_load_thresholds`, which it rewrites
/// from the keys it knows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostLoadHookMode {
    /// Refuse a heavy command the governor's verdict refuses, with a reason.
    #[default]
    Enforce,
    /// Say the same thing as context for the model and refuse nothing.
    Advise,
    /// The hook adds nothing about load.
    Off,
}

/// Reads `host_load_hook_mode`; a value this build does not know keeps the
/// default (enforce) and says so rather than costing any other setting.
fn lenient_hook_mode<'de, D>(deserializer: D) -> Result<HostLoadHookMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable host_load_hook_mode, the hook enforces: {error}"
        );
        HostLoadHookMode::default()
    }))
}

/// What `collision-guard` does when another live session holds a fresh
/// (< 5 min) claim on the same file in a shared worktree (>= 2 live sessions,
/// by the process scan or by the peer store).
/// Stored as its own top-level key, `shared_checkout_guard`, so an older build
/// keeps it in `unknown`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharedCheckoutGuardMode {
    /// Keep today's advisory notice.
    Off,
    /// Escalate to `PermissionDecision::Ask` (waived by `bypassPermissions`).
    #[default]
    Ask,
    /// Refuse concurrent same-file stomping with `PermissionDecision::Deny`
    /// even in `bypassPermissions` mode (fails open to `Ask`/notice on
    /// `owner_unknown` or a degraded/unreadable claim store).
    Enforce,
}

fn lenient_shared_checkout_guard<'de, D>(
    deserializer: D,
) -> Result<SharedCheckoutGuardMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable shared_checkout_guard, keeping ask: {error}"
        );
        SharedCheckoutGuardMode::default()
    }))
}

fn is_default_shared_checkout_guard(mode: &SharedCheckoutGuardMode) -> bool {
    *mode == SharedCheckoutGuardMode::default()
}

fn lenient_cross_worktree_claim_guard<'de, D>(
    deserializer: D,
) -> Result<SharedCheckoutGuardMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable cross_worktree_claim_guard, keeping ask: {error}"
        );
        SharedCheckoutGuardMode::default()
    }))
}

/// Reads `host_load_profile`; a value this build does not know (a newer tier,
/// or not a string) is `auto` and costs no other setting.
fn lenient_profile<'de, D>(deserializer: D) -> Result<crate::sysload::ProfileChoice, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable host_load_profile, the profile is automatic: {error}"
        );
        crate::sysload::ProfileChoice::Auto
    }))
}

fn is_default_profile(choice: &crate::sysload::ProfileChoice) -> bool {
    *choice == crate::sysload::ProfileChoice::default()
}

/// How aggressively GitPulse sheds caches and hibernates the main WebView when idle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleMemoryMode {
    Off,
    Aggressive,
    #[default]
    #[serde(other)]
    Balanced,
}

/// Settings payload for Idle Memory Efficiency.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMemorySettings {
    #[serde(default)]
    pub mode: IdleMemoryMode,
}

fn lenient_idle_memory_mode<'de, D>(deserializer: D) -> Result<IdleMemoryMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable idle_memory_mode, keeping balanced: {error}"
        );
        IdleMemoryMode::Balanced
    }))
}

fn is_default_idle_memory_mode(mode: &IdleMemoryMode) -> bool {
    *mode == IdleMemoryMode::default()
}

/// What a Browser session may open (`browser` in `tools.json`).
///
/// `local_only` is off by default: a session opens any `http` or `https`
/// address. On, only this machine's own addresses open
/// (`browser::policy::check_loopback`).
///
/// A key this does not know makes the block unreadable, which reads as limited
/// ([`lenient_browser`]): a misspelt `local_only` is somebody asking for the
/// limit. The next save of the file writes that reading down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserSettings {
    #[serde(default)]
    pub local_only: bool,
}

impl BrowserSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A block this cannot read is read as `local_only`: a limit somebody asked for
/// must not be lifted by a typo in it.
fn lenient_browser<'de, D>(deserializer: D) -> Result<BrowserSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "unreadable browser block, browser sessions stay on local addresses: {error}"
        );
        BrowserSettings { local_only: true }
    }))
}

/// What the pressure-relief supervisor (`sysload::relief`, load-governor card
/// 4) does when memory pressure bears down on agent trees. Stored as the
/// top-level key `host_load_supervisor`, host-wide: a repository override is
/// not offered, because the supervisor acts on every agent session on the
/// host and a per-repository switch would leave the same memory pressure
/// bearing down on the sessions that opted out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorMode {
    /// Nothing is slowed or frozen, and what was is put back.
    Off,
    /// The decisions are computed and published (`relief.v1.json`), and no
    /// signal or priority change is sent.
    Advise,
    /// Slow descendants of agent sessions under memory pressure, and freeze
    /// the heaviest runaway subtree of a GitPulse-launched session when it
    /// holds and worsens. An unreadable value is this: the default.
    #[default]
    #[serde(other)]
    Act,
}

fn lenient_supervisor_mode<'de, D>(deserializer: D) -> Result<SupervisorMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable host_load_supervisor, keeping act: {error}"
        );
        SupervisorMode::Act
    }))
}

/// A "turned off" flag that is not a boolean still reads as turned off.
fn lenient_opt_out<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(true))
}

/// A person's stored answer. One that is there but is not a boolean reads as
/// "no": it must not become "unanswered", which can send.
fn lenient_answer<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if !value.is_boolean() {
        log::warn!("tools.json: auto_verify is not true or false, so it reads as off");
    }
    Ok(Some(value.as_bool() == Some(true)))
}

/// An opt-in switch read leniently: anything but a real `true` is "no", and
/// costs nothing else in the file (a bad value must neither opt anyone in nor
/// discard the whole configuration).
fn lenient_opt_in<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(serde_json::Value::deserialize(deserializer)?.as_bool() == Some(true))
}

fn is_default_supervisor_mode(mode: &SupervisorMode) -> bool {
    *mode == SupervisorMode::default()
}

/// Whether builds take a slot (`sysload::lease`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseMode {
    /// A heavy `cargo` or `go` build waits for a free slot.
    #[default]
    On,
    /// The wrapper runs the build at once and says nothing.
    Off,
}

/// How builds are leased (card 1d). Stored as its own top-level key,
/// `host_load_leases`, holding only the fields that differ from their default,
/// for the reason `host_load_hook_mode` is: an older build keeps an unknown
/// top-level key, and would discard a `host_load` block over a field it does
/// not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLoadLeases {
    #[serde(default)]
    pub mode: LeaseMode,
    /// How many builds run at once while the host is healthy. The governor
    /// lowers it under load (`sysload::lease::capacity`).
    #[serde(default = "default_lease_slots")]
    pub slots: u32,
    /// Seconds a build waits before it may take the single overflow slot.
    #[serde(default = "default_lease_wait_max")]
    pub wait_max_s: u64,
    /// Seconds a build may wait while the governor refuses, before it gives up.
    #[serde(default = "default_lease_wait_hard")]
    pub wait_hard_s: u64,
    /// Whether the wrapper turns incremental compilation off for the builds it
    /// leases (`CARGO_INCREMENTAL=0`). On by default: it trades build time
    /// for the disk the incremental directories take. A stored `false` is
    /// written out (the stored form holds only fields that differ from the
    /// default) and reads back as `false`.
    #[serde(default = "default_incremental_off")]
    pub incremental_off: bool,
    /// Whether agents Waylode launches get startup files that keep the lease
    /// folder first on PATH (`hooks::lease_shim`) and links for every program
    /// the wrapper knows, not `cargo` and `go` alone
    /// (`sysload::lease::sync_extra_links`). Off by default;
    /// `WAYLODE_LEASE_SHELL_SHIM=1|0` overrides it.
    #[serde(default)]
    pub shell_shim: bool,
}

fn default_incremental_off() -> bool {
    true
}

fn default_lease_slots() -> u32 {
    crate::sysload::lease::DEFAULT_SLOTS
}

fn default_lease_wait_max() -> u64 {
    crate::sysload::lease::DEFAULT_WAIT_MAX_S
}

fn default_lease_wait_hard() -> u64 {
    crate::sysload::lease::DEFAULT_WAIT_HARD_S
}

impl Default for HostLoadLeases {
    fn default() -> Self {
        Self {
            mode: LeaseMode::On,
            slots: default_lease_slots(),
            wait_max_s: default_lease_wait_max(),
            wait_hard_s: default_lease_wait_hard(),
            incremental_off: default_incremental_off(),
            shell_shim: false,
        }
    }
}

impl HostLoadLeases {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Why these values cannot be saved, or `None`.
    pub fn problem(&self) -> Option<String> {
        if !(1..=crate::sysload::lease::MAX_SLOTS).contains(&self.slots) {
            return Some(format!(
                "Build slots must be between 1 and {}.",
                crate::sysload::lease::MAX_SLOTS
            ));
        }
        if self.wait_max_s > MAX_LEASE_WAIT_S || self.wait_hard_s > MAX_LEASE_WAIT_S {
            return Some(format!(
                "A build may not wait longer than {MAX_LEASE_WAIT_S} seconds."
            ));
        }
        if self.wait_hard_s < self.wait_max_s {
            return Some(
                "The give-up time must not be shorter than the time before a build starts without a slot."
                    .to_string(),
            );
        }
        None
    }

    /// Reads a stored block one field at a time: a field that cannot be read
    /// or fails validation keeps its own default and says so, and costs no
    /// other setting.
    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut leases = Self::default();
        let Some(object) = raw.as_object() else {
            if !raw.is_null() {
                log::warn!(target: "tool_config", "ignoring a host_load_leases that is not an object");
            }
            return leases;
        };
        fn field<T: serde::de::DeserializeOwned>(
            object: &serde_json::Map<String, serde_json::Value>,
            name: &str,
            into: &mut T,
        ) {
            if let Some(value) = object.get(name) {
                match serde_json::from_value(value.clone()) {
                    Ok(read) => *into = read,
                    Err(error) => log::warn!(
                        target: "tool_config",
                        "ignoring unreadable host_load_leases.{name}, keeping its default: {error}"
                    ),
                }
            }
        }
        field(object, "mode", &mut leases.mode);
        field(object, "slots", &mut leases.slots);
        field(object, "wait_max_s", &mut leases.wait_max_s);
        field(object, "wait_hard_s", &mut leases.wait_hard_s);
        field(object, "incremental_off", &mut leases.incremental_off);
        field(object, "shell_shim", &mut leases.shell_shim);
        // Validated one field at a time: a value out of range falls back to
        // its own default and leaves the others as stored. (A block reset as
        // a whole would turn leasing back on for `{"mode":"off","slots":12}`.)
        let default = Self::default();
        if !(1..=crate::sysload::lease::MAX_SLOTS).contains(&leases.slots) {
            log::warn!(target: "tool_config", "ignoring host_load_leases.slots {}: out of range", leases.slots);
            leases.slots = default.slots;
        }
        if leases.wait_max_s > MAX_LEASE_WAIT_S {
            log::warn!(target: "tool_config", "ignoring host_load_leases.wait_max_s {}: too long", leases.wait_max_s);
            leases.wait_max_s = default.wait_max_s;
        }
        if leases.wait_hard_s > MAX_LEASE_WAIT_S {
            log::warn!(target: "tool_config", "ignoring host_load_leases.wait_hard_s {}: too long", leases.wait_hard_s);
            leases.wait_hard_s = default.wait_hard_s;
        }
        if leases.wait_hard_s < leases.wait_max_s {
            log::warn!(
                target: "tool_config",
                "host_load_leases.wait_hard_s {} is shorter than wait_max_s {}: raising it",
                leases.wait_hard_s,
                leases.wait_max_s
            );
            leases.wait_hard_s = default.wait_hard_s.max(leases.wait_max_s);
        }
        debug_assert!(leases.problem().is_none());
        leases
    }

    /// Only the fields that differ from their default.
    pub fn to_stored(&self) -> serde_json::Value {
        let default = Self::default();
        let mut object = serde_json::Map::new();
        if self.mode != default.mode {
            object.insert("mode".into(), serde_json::json!(self.mode));
        }
        if self.slots != default.slots {
            object.insert("slots".into(), self.slots.into());
        }
        if self.wait_max_s != default.wait_max_s {
            object.insert("wait_max_s".into(), self.wait_max_s.into());
        }
        if self.wait_hard_s != default.wait_hard_s {
            object.insert("wait_hard_s".into(), self.wait_hard_s.into());
        }
        if self.incremental_off != default.incremental_off {
            object.insert("incremental_off".into(), self.incremental_off.into());
        }
        if self.shell_shim != default.shell_shim {
            object.insert("shell_shim".into(), self.shell_shim.into());
        }
        serde_json::Value::Object(object)
    }
}

/// The longest a build may be told to wait: a day.
pub const MAX_LEASE_WAIT_S: u64 = 86_400;

fn lenient_leases<'de, D>(deserializer: D) -> Result<HostLoadLeases, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(HostLoadLeases::from_stored(raw))
}

fn write_leases<S>(leases: &HostLoadLeases, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    leases.to_stored().serialize(serializer)
}

/// Upper bound for telemetry-derived `HostLoadSessions::refuse_at` ceilings.
/// Aligned with the 128-branch subsystem caps (`MAX_ACTIVE_LANES`,
/// `MAX_CAMPAIGN_CONCURRENCY`, `MAX_COLLISION_SCANS`, `MAX_SNAPSHOT_WORKTREES`,
/// `MAX_MERGE_WORKTREES`, `MAX_DIRTY_SCANS`) so even very large workstations
/// keep a finite fork-bomb guardrail unless a user explicitly overrides it.
pub const MAX_DYNAMIC_SESSION_REFUSE_AT: u32 = 128;

/// Minimum telemetry-derived `HostLoadSessions::refuse_at` on very small hosts.
const MIN_DYNAMIC_SESSION_REFUSE_AT: u32 = 8;

/// How many live agent sessions the launch gate tolerates (stored at the top
/// level as `host_load_sessions`, only where it differs from the default). A
/// session count is a load signal of its own, read from the process scan.
///
/// Security / stability note: the default `refuse_at` of 128 unblocks 50- and
/// 100-branch agent fleets out of the box, which increases OOM risk on 8 GiB to
/// 16 GiB laptops when memory pressure sensors lag or are disabled. Operators on
/// constrained hosts should lower `host_load_sessions` in `tools.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLoadSessions {
    /// A launch is admitted with a warning from this many live sessions.
    pub warn_at: u32,
    /// A new launch is refused from this many live sessions.
    pub refuse_at: u32,
    /// A new launch is also refused above this many live sessions while memory
    /// pressure is elevated or worse.
    pub elevated_refuse_above: u32,
}

impl Default for HostLoadSessions {
    fn default() -> Self {
        Self {
            warn_at: 96,
            refuse_at: 128,
            elevated_refuse_above: 48,
        }
    }
}

impl HostLoadSessions {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Conservative static fallback (`36 / 48 / 24`) used when physical memory
    /// or `tools.json` is unreadable so the launch gate fails closed instead of
    /// assuming workstation-class headroom on an unknown host.
    pub const fn conservative_fallback() -> Self {
        Self {
            warn_at: 36,
            refuse_at: 48,
            elevated_refuse_above: 24,
        }
    }

    /// Derives session ceilings from installed physical memory and logical core
    /// count. Pure: takes raw hardware readings so callers and tests can evaluate
    /// any host shape without touching OS sysctls.
    ///
    /// Fails closed when physical memory is unreadable (`None` or `0`) by
    /// returning [`Self::conservative_fallback`] (`36 / 48 / 24`).
    /// When memory is readable, scales from conservative laptop tiers (8 GiB ->
    /// `12 / 16 / 8`, 16 GiB -> `24 / 32 / 16`) through mid workstations (32 GiB
    /// -> `48 / 64 / 32`) up to `96 / 128 / 64` on 64 GiB+ hosts with sufficient
    /// logical cores (`cores * 8`), clamped to [`MAX_DYNAMIC_SESSION_REFUSE_AT`].
    pub fn from_host_telemetry(memory_bytes: Option<u64>, logical_cores: Option<u16>) -> Self {
        const GIB: u64 = 1 << 30;
        let Some(bytes) = memory_bytes.filter(|b| *b > 0) else {
            return Self::conservative_fallback();
        };
        let gib = bytes / GIB;
        let mem_cap = gib.saturating_mul(2).clamp(
            u64::from(MIN_DYNAMIC_SESSION_REFUSE_AT),
            u64::from(MAX_DYNAMIC_SESSION_REFUSE_AT),
        ) as u32;
        let core_cap = logical_cores
            .filter(|c| *c > 0)
            .map(|c| {
                u32::from(c)
                    .saturating_mul(8)
                    .clamp(MIN_DYNAMIC_SESSION_REFUSE_AT, MAX_DYNAMIC_SESSION_REFUSE_AT)
            })
            .unwrap_or(mem_cap);
        Self::from_refuse_at(mem_cap.min(core_cap))
    }

    /// Derives session ceilings from a [`crate::sysload::ResourceProfile`].
    ///
    /// Honours explicit `Compact` / `Standard` profile overrides with their
    /// conservative tier ceilings, fails closed to [`Self::conservative_fallback`]
    /// when physical memory is unreadable, and otherwise scales from the host's
    /// physical memory and logical cores.
    pub fn for_profile(profile: &crate::sysload::ResourceProfile) -> Self {
        use crate::sysload::{ProfileBasis, ProfileTier};
        match (profile.basis, profile.tier) {
            (ProfileBasis::Override, ProfileTier::Compact) => Self::from_refuse_at(16),
            (ProfileBasis::Override, ProfileTier::Standard) => Self::from_refuse_at(32),
            (ProfileBasis::MemoryUnreadable, _) => Self::conservative_fallback(),
            (ProfileBasis::Memory, _) | (ProfileBasis::Override, ProfileTier::Roomy) => {
                Self::from_host_telemetry(profile.memory_bytes, profile.logical_cores)
            }
        }
    }

    const fn from_refuse_at(refuse_at: u32) -> Self {
        let refuse_at = if refuse_at < MIN_DYNAMIC_SESSION_REFUSE_AT {
            MIN_DYNAMIC_SESSION_REFUSE_AT
        } else if refuse_at > MAX_DYNAMIC_SESSION_REFUSE_AT {
            MAX_DYNAMIC_SESSION_REFUSE_AT
        } else {
            refuse_at
        };
        let warn_at = (refuse_at * 3) / 4;
        let elevated_refuse_above = refuse_at / 2;
        Self {
            warn_at: if warn_at == 0 { 1 } else { warn_at },
            refuse_at,
            elevated_refuse_above: if elevated_refuse_above == 0 {
                1
            } else {
                elevated_refuse_above
            },
        }
    }

    /// Reads the stored object leniently: a missing or unusable field keeps
    /// its default, and a warning threshold above the refusal one is lowered to
    /// it, so a hand-edited file cannot turn the gate off or invert it.
    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut caps = Self::default();
        let Some(object) = raw.as_object() else {
            log::warn!(target: "tool_config", "ignoring a host_load_sessions that is not an object");
            return caps;
        };
        let read = |name: &str, into: &mut u32| match object.get(name) {
            None => {}
            Some(value) => match value.as_u64().and_then(|v| u32::try_from(v).ok()) {
                Some(v) if v > 0 => *into = v,
                _ => log::warn!(
                    target: "tool_config",
                    "ignoring unusable host_load_sessions.{name}, keeping its default"
                ),
            },
        };
        read("warn_at", &mut caps.warn_at);
        read("refuse_at", &mut caps.refuse_at);
        read("elevated_refuse_above", &mut caps.elevated_refuse_above);
        caps.warn_at = caps.warn_at.min(caps.refuse_at);
        caps
    }
}

fn lenient_sessions<'de, D>(deserializer: D) -> Result<HostLoadSessions, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(HostLoadSessions::from_stored(raw))
}

/// Minimum allowed value for any configurable fleet limit.
pub const FLEET_LIMIT_MIN: usize = 1;
/// Upper bound for worktree, lane, and concurrency fleet limits.
pub const FLEET_WORKTREE_CAP_MAX: usize = 512;
/// Upper bound for pairwise ODB merge-tree fleet limits.
pub const FLEET_PAIR_CAP_MAX: usize = 4096;
/// Upper bound for `max_merge_pairs`, whose read merges few of its pairs whole.
pub const FLEET_MERGE_PAIR_CAP_MAX: usize = 32_768;

/// Configurable static ceilings for multi-branch fleet scanning, lane
/// registration, campaign concurrency, and pairwise ODB merge checks (stored
/// at the top level as `fleet_limits`, only where fields differ from default).
///
/// Values are parsed leniently and clamped to safe bounds so hand-edited
/// `tools.json` files can tune caps for smaller laptops or larger workstations
/// without recompiling or disabling bounded execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetLimits {
    /// Maximum active lanes registered in `agent_bus` (`claims.json`).
    pub max_active_lanes: usize,
    /// Maximum concurrent nodes allowed in a Campaign DAG.
    pub max_campaign_concurrency: usize,
    /// Maximum sibling worktrees porcelain-scanned for collision detection.
    pub max_collision_scans: usize,
    /// Maximum worktrees included in an insights snapshot.
    pub max_snapshot_worktrees: usize,
    /// Maximum worktrees considered by committed merge-conflict scans.
    pub max_merge_worktrees: usize,
    /// Maximum worktrees dirty-scanned during worktree listing.
    pub max_dirty_scans: usize,
    /// Maximum linked worktrees examined by stale-worktree scans.
    pub max_stale_worktree_scans: usize,
    /// Maximum pairwise ODB merge-tree checks run by `waylode_worktree_radar`.
    pub max_odb_radar_pairs: usize,
    /// Maximum pairwise ODB merge-tree checks run by `waylode_merge_conflicts`.
    pub max_merge_pairs: usize,
}

impl Default for FleetLimits {
    fn default() -> Self {
        Self {
            max_active_lanes: crate::engine::agent_bus::MAX_ACTIVE_LANES,
            max_campaign_concurrency: crate::campaigns::dag::MAX_CAMPAIGN_CONCURRENCY,
            max_collision_scans: crate::insights::MAX_COLLISION_SCANS,
            max_snapshot_worktrees: crate::insights::MAX_SNAPSHOT_WORKTREES,
            max_merge_worktrees: crate::insights::merge_conflicts::MAX_MERGE_WORKTREES,
            max_dirty_scans: crate::engine::worktree::MAX_DIRTY_SCANS,
            max_stale_worktree_scans: crate::storage::stale_worktrees::MAX_EXAMINED,
            max_odb_radar_pairs: crate::engine::agent_bus::MAX_ODB_RADAR_PAIRS,
            max_merge_pairs: crate::insights::merge_conflicts::DEFAULT_FLEET_MERGE_PAIRS,
        }
    }
}

impl FleetLimits {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Reads the stored object leniently: missing or non-integer fields keep
    /// their defaults, and integer values outside `[FLEET_LIMIT_MIN, max]` are
    /// clamped to safe bounds with a warning.
    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut limits = Self::default();
        let Some(object) = raw.as_object() else {
            if !raw.is_null() {
                log::warn!(target: "tool_config", "ignoring a fleet_limits that is not an object");
            }
            return limits;
        };
        let read_bounded = |name: &str, max: usize, into: &mut usize| match object.get(name) {
            None => {}
            Some(value) => match value.as_u64() {
                Some(v) => {
                    let clamped = usize::try_from(v)
                        .unwrap_or(max)
                        .clamp(FLEET_LIMIT_MIN, max);
                    if u64::try_from(clamped).ok() != Some(v) {
                        log::warn!(
                            target: "tool_config",
                            "clamping fleet_limits.{name} from {v} to {clamped} (bounds {FLEET_LIMIT_MIN}..={max})"
                        );
                    }
                    *into = clamped;
                }
                None => log::warn!(
                    target: "tool_config",
                    "ignoring unusable fleet_limits.{name}, keeping its default"
                ),
            },
        };
        read_bounded(
            "max_active_lanes",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_active_lanes,
        );
        read_bounded(
            "max_campaign_concurrency",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_campaign_concurrency,
        );
        read_bounded(
            "max_collision_scans",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_collision_scans,
        );
        read_bounded(
            "max_snapshot_worktrees",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_snapshot_worktrees,
        );
        read_bounded(
            "max_merge_worktrees",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_merge_worktrees,
        );
        read_bounded(
            "max_dirty_scans",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_dirty_scans,
        );
        read_bounded(
            "max_stale_worktree_scans",
            FLEET_WORKTREE_CAP_MAX,
            &mut limits.max_stale_worktree_scans,
        );
        read_bounded(
            "max_odb_radar_pairs",
            FLEET_PAIR_CAP_MAX,
            &mut limits.max_odb_radar_pairs,
        );
        read_bounded(
            "max_merge_pairs",
            FLEET_MERGE_PAIR_CAP_MAX,
            &mut limits.max_merge_pairs,
        );
        limits
    }

    /// Serializes only fields that differ from their default.
    pub fn to_stored(&self) -> serde_json::Value {
        let default = Self::default();
        let mut object = serde_json::Map::new();
        if self.max_active_lanes != default.max_active_lanes {
            object.insert("max_active_lanes".into(), self.max_active_lanes.into());
        }
        if self.max_campaign_concurrency != default.max_campaign_concurrency {
            object.insert(
                "max_campaign_concurrency".into(),
                self.max_campaign_concurrency.into(),
            );
        }
        if self.max_collision_scans != default.max_collision_scans {
            object.insert(
                "max_collision_scans".into(),
                self.max_collision_scans.into(),
            );
        }
        if self.max_snapshot_worktrees != default.max_snapshot_worktrees {
            object.insert(
                "max_snapshot_worktrees".into(),
                self.max_snapshot_worktrees.into(),
            );
        }
        if self.max_merge_worktrees != default.max_merge_worktrees {
            object.insert(
                "max_merge_worktrees".into(),
                self.max_merge_worktrees.into(),
            );
        }
        if self.max_dirty_scans != default.max_dirty_scans {
            object.insert("max_dirty_scans".into(), self.max_dirty_scans.into());
        }
        if self.max_stale_worktree_scans != default.max_stale_worktree_scans {
            object.insert(
                "max_stale_worktree_scans".into(),
                self.max_stale_worktree_scans.into(),
            );
        }
        if self.max_odb_radar_pairs != default.max_odb_radar_pairs {
            object.insert(
                "max_odb_radar_pairs".into(),
                self.max_odb_radar_pairs.into(),
            );
        }
        if self.max_merge_pairs != default.max_merge_pairs {
            object.insert("max_merge_pairs".into(), self.max_merge_pairs.into());
        }
        serde_json::Value::Object(object)
    }
}

fn lenient_fleet_limits<'de, D>(deserializer: D) -> Result<FleetLimits, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(FleetLimits::from_stored(raw))
}

fn write_fleet_limits<S>(limits: &FleetLimits, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    limits.to_stored().serialize(serializer)
}

/// How an idle session is recognised and what is done about it. Stored as its
/// own top-level key, `host_load_idle`, only where it differs from the
/// default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLoadIdle {
    /// Seconds a session must have been waiting, and its terminal quiet,
    /// before it is called idle.
    #[serde(default = "default_idle_after")]
    pub idle_after_s: u64,
    /// Seconds idle before Health offers Park for it. Nothing is parked on
    /// its own: a park is always a person's click and a system dialog.
    #[serde(default = "default_park_after")]
    pub park_after_s: u64,
}

fn default_idle_after() -> u64 {
    900
}

fn default_park_after() -> u64 {
    3_600
}

impl Default for HostLoadIdle {
    fn default() -> Self {
        Self {
            idle_after_s: default_idle_after(),
            park_after_s: default_park_after(),
        }
    }
}

impl HostLoadIdle {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn problem(&self) -> Option<String> {
        if !(60..=MAX_LEASE_WAIT_S).contains(&self.idle_after_s) {
            return Some("A session is idle after at least 60 seconds and at most a day.".into());
        }
        if self.park_after_s < self.idle_after_s || self.park_after_s > MAX_LEASE_WAIT_S {
            return Some("A session is parked no sooner than it is idle, and within a day.".into());
        }
        None
    }

    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut idle = Self::default();
        let Some(object) = raw.as_object() else {
            if !raw.is_null() {
                log::warn!(target: "tool_config", "ignoring a host_load_idle that is not an object");
            }
            return idle;
        };
        fn field<T: serde::de::DeserializeOwned>(
            object: &serde_json::Map<String, serde_json::Value>,
            name: &str,
            into: &mut T,
        ) {
            if let Some(value) = object.get(name) {
                match serde_json::from_value(value.clone()) {
                    Ok(read) => *into = read,
                    Err(error) => log::warn!(
                        target: "tool_config",
                        "ignoring unreadable host_load_idle.{name}, keeping its default: {error}"
                    ),
                }
            }
        }
        field(object, "idle_after_s", &mut idle.idle_after_s);
        field(object, "park_after_s", &mut idle.park_after_s);
        // One field at a time, as for the leases: a bad value costs only itself.
        let default = Self::default();
        if !(60..=MAX_LEASE_WAIT_S).contains(&idle.idle_after_s) {
            log::warn!(target: "tool_config", "ignoring host_load_idle.idle_after_s {}: out of range", idle.idle_after_s);
            idle.idle_after_s = default.idle_after_s;
        }
        if idle.park_after_s > MAX_LEASE_WAIT_S {
            log::warn!(target: "tool_config", "ignoring host_load_idle.park_after_s {}: too long", idle.park_after_s);
            idle.park_after_s = default.park_after_s;
        }
        if idle.park_after_s < idle.idle_after_s {
            log::warn!(
                target: "tool_config",
                "host_load_idle.park_after_s {} is shorter than idle_after_s {}: raising it",
                idle.park_after_s,
                idle.idle_after_s
            );
            idle.park_after_s = default.park_after_s.max(idle.idle_after_s);
        }
        debug_assert!(idle.problem().is_none());
        idle
    }

    pub fn to_stored(&self) -> serde_json::Value {
        let default = Self::default();
        let mut object = serde_json::Map::new();
        if self.idle_after_s != default.idle_after_s {
            object.insert("idle_after_s".into(), self.idle_after_s.into());
        }
        if self.park_after_s != default.park_after_s {
            object.insert("park_after_s".into(), self.park_after_s.into());
        }
        serde_json::Value::Object(object)
    }
}

fn lenient_idle<'de, D>(deserializer: D) -> Result<HostLoadIdle, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(HostLoadIdle::from_stored(raw))
}

fn write_idle<S>(idle: &HostLoadIdle, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    idle.to_stored().serialize(serializer)
}

/// The host-load sensor's kill switch (`host_load.enabled`).
///
/// On unless the user turns it off. The sampler publishes the value in every
/// snapshot it writes, so hooks and other GitPulse processes learn it from
/// `host-load.v1` without ever reading this file, and a flip reaches them on
/// the next tick. Off still publishes — a heartbeat with no readings — so
/// "switched off" never reads as "no sampler".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostLoadSettings {
    /// What the governor decides on besides pressure: swap, load, disk and
    /// the rest (`sysload::thresholds`). Carried over IPC with the switches
    /// but stored at the top level of the file as `host_load_thresholds`
    /// (see [`ToolConfig::host_load_thresholds`]), never inside `host_load`:
    /// this struct refuses unknown fields, so an older build that met one in
    /// the block would discard the whole block, `enabled` included.
    #[serde(default)]
    pub thresholds: crate::sysload::Thresholds,
    #[serde(default = "host_load_enabled_default")]
    pub enabled: bool,
    /// Whether severe memory pressure (critical, or a thrashing compressor)
    /// refuses agent launches. On by default; the governor still sheds
    /// GitPulse's own background and reactive work when it is off. This is
    /// what the "refusing launches for 30 minutes" notice flips.
    #[serde(default = "host_load_enabled_default")]
    pub govern_launches: bool,
    /// Which resource profile sizes GitPulse's own caches (`auto` derives it
    /// from physical memory; the others pin it). Capacity only: it never
    /// changes another stored setting. Carried over IPC with the switches but
    /// stored at the top level of the file as `host_load_profile`, for the same
    /// reason as `thresholds`: `write_host_load` writes only the two switches,
    /// and an older build meeting it inside the block would discard the block.
    #[serde(default)]
    pub profile: crate::sysload::ProfileChoice,
    /// What the `command-gate` hook does about a heavy command under load.
    /// Carried over IPC with the switches but stored at the top level of the
    /// file as `host_load_hook_mode`, for the same reason as `thresholds`.
    #[serde(default)]
    pub hook_mode: HostLoadHookMode,
    /// How heavy builds are leased. Carried over IPC with the switches but
    /// stored at the top level as `host_load_leases`, like `hook_mode`.
    #[serde(default)]
    pub leases: HostLoadLeases,
    /// What GitPulse does about an idle session. Stored at the top level as
    /// `host_load_idle`.
    #[serde(default)]
    pub idle: HostLoadIdle,
    /// What the pressure-relief supervisor may do (`off`, `advise`, `act`).
    /// Stored at the top level as `host_load_supervisor`, like `hook_mode`.
    #[serde(default)]
    pub supervisor: SupervisorMode,
    /// Rung C. When a paused build is still paused at the 10-minute cap, end
    /// it (SIGCONT, SIGTERM, then SIGKILL) instead of resuming it. Off by
    /// default: ending a person's build is opt-in. Stored at the top level as
    /// `host_load_supervisor_terminate`, like `supervisor`.
    #[serde(default)]
    pub supervisor_terminate: bool,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn is_default_hook_mode(mode: &HostLoadHookMode) -> bool {
    *mode == HostLoadHookMode::default()
}

fn host_load_enabled_default() -> bool {
    true
}

impl Default for HostLoadSettings {
    fn default() -> Self {
        Self {
            thresholds: crate::sysload::Thresholds::default(),
            enabled: true,
            govern_launches: true,
            profile: crate::sysload::ProfileChoice::Auto,
            hook_mode: HostLoadHookMode::default(),
            leases: HostLoadLeases::default(),
            idle: HostLoadIdle::default(),
            supervisor: SupervisorMode::default(),
            supervisor_terminate: false,
            extra: serde_json::Map::new(),
        }
    }
}

impl HostLoadSettings {
    /// These settings with the automatic disk floors worked out for this
    /// machine's memory, so what a surface shows is what the governor decides
    /// on. While the floors are automatic the numbers are not stored or read
    /// back (`Thresholds::disk_auto`), so showing them costs nothing.
    fn with_resolved_disk_floors(mut self) -> Self {
        self.thresholds = self
            .thresholds
            .resolved(crate::sysload::physical_memory().map_or(
                crate::sysload::Reading::Unavailable(crate::sysload::Why::Failed),
                crate::sysload::Reading::Value,
            ));
        self
    }

    /// Whether the two switches are at their defaults: what decides whether
    /// the `host_load` block is written. The thresholds are stored apart.
    pub fn switches_default(&self) -> bool {
        self.enabled && self.govern_launches && self.extra.is_empty()
    }
}

/// Writes the two switches plus any preserved unknown keys into the `host_load` block.
fn write_host_load<S>(settings: &HostLoadSettings, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeMap;
    let mut map = serializer.serialize_map(Some(2 + settings.extra.len()))?;
    map.serialize_entry("enabled", &settings.enabled)?;
    map.serialize_entry("govern_launches", &settings.govern_launches)?;
    for (k, v) in &settings.extra {
        map.serialize_entry(k, v)?;
    }
    map.end()
}

/// Reads `host_load_thresholds` one input at a time
/// ([`crate::sysload::Thresholds::from_stored`]): a bad input keeps its own
/// default and costs nothing else.
fn lenient_thresholds<'de, D>(deserializer: D) -> Result<crate::sysload::Thresholds, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(crate::sysload::Thresholds::from_stored(raw))
}

/// Writes only the inputs that differ from their default.
fn write_thresholds<S>(
    thresholds: &crate::sysload::Thresholds,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    thresholds.to_stored().serialize(serializer)
}

/// Reads `host_load_disk_guard` one guard at a time
/// ([`crate::sysload::DiskGuard::from_stored`]).
fn lenient_disk_guard<'de, D>(deserializer: D) -> Result<crate::sysload::DiskGuard, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(crate::sysload::DiskGuard::from_stored(raw))
}

/// Writes only the guards that differ from their default.
fn write_disk_guard<S>(guard: &crate::sysload::DiskGuard, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    guard.to_stored().serialize(serializer)
}

/// Read leniently, like `lappi`: a malformed block keeps the default (on)
/// and says so, rather than costing every other setting in the file.
fn lenient_host_load<'de, D>(deserializer: D) -> Result<HostLoadSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable host_load block, the sensor stays on: {error}"
        );
        HostLoadSettings::default()
    }))
}

/// Whether the hooks ask the app for a turn checkpoint at each agent turn
/// boundary (`turn_checkpoints.enabled` in `tools.json`, under the platform
/// config directory, or the file `GITPULSE_TOOL_CONFIG` names).
///
/// Off unless turned on: a checkpoint hashes the worktree's files, so it is
/// the person's choice, never a default. A block this cannot read is read as
/// off, and says so in the log.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnCheckpointSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Off macOS, whether the agent's hook process may write the checkpoint
    /// itself, there being no app to ask. Its own consent, so that `enabled` in
    /// a file shared with a Mac, or in a policy, starts nothing here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hook_writes: bool,
    /// Whether local Mavi threads are captured too, at each turn's two ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mavi: bool,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl TurnCheckpointSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether agent turns are captured on this system.
    pub fn captures(&self) -> bool {
        self.enabled && (cfg!(target_os = "macos") || self.hook_writes)
    }

    /// Whether the turns of local Mavi threads are.
    pub fn captures_mavi(&self) -> bool {
        self.captures() && self.mavi
    }
}

fn lenient_turn_checkpoints<'de, D>(deserializer: D) -> Result<TurnCheckpointSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable turn_checkpoints block, checkpoints stay off: {error}"
        );
        TurnCheckpointSettings::default()
    }))
}

/// Whether merging an agent attempt's commits needs a recorded review
/// (`docs/AGENT_OUTPUT_REVIEW.md`): a host-wide default, and a per-repository
/// override keyed by the repository's canonical common Git directory, so every
/// linked worktree of one repository answers alike.
///
/// Off unless turned on. Read leniently like its neighbours, but a block this
/// cannot read is *not* read as "off": `unreadable` makes
/// [`review_gate_enabled`] an error, and the gate refuses an attempt merge it
/// cannot place rather than waving it through on a setting it could not read.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewGateSettings {
    #[serde(default)]
    pub default_on: bool,
    #[serde(default)]
    pub repositories: std::collections::BTreeMap<String, bool>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
    /// Set when the stored block could not be read. The block is kept as it
    /// was (`raw`) and written back unchanged, so saving an unrelated setting
    /// cannot replace a setting nobody could read with "off".
    #[serde(skip)]
    pub unreadable: bool,
    #[serde(skip)]
    pub raw: Option<serde_json::Value>,
}

fn write_review_gate<S>(settings: &ReviewGateSettings, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match (&settings.raw, settings.unreadable) {
        (Some(raw), true) => raw.serialize(serializer),
        _ => settings.serialize(serializer),
    }
}

impl ReviewGateSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn lenient_review_gate<'de, D>(deserializer: D) -> Result<ReviewGateSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(
        serde_json::from_value(raw.clone()).unwrap_or_else(|error| {
            log::warn!(
                target: "tool_config",
                "unreadable review_gate block; agent attempt merges are refused until it is fixed: {error}"
            );
            ReviewGateSettings {
                unreadable: true,
                raw: Some(raw),
                ..ReviewGateSettings::default()
            }
        }),
    )
}

/// What an agent may start on its own, by a kickoff or in a child terminal
/// (`agent_starts` in `tools.json`). Agents are held to their caller unless the
/// person turned that off; the limits are off unless turned on.
///
/// A block that is there and cannot be read counts as on in both: a person who
/// wrote it meant to restrict something. Like [`ReviewGateSettings`] it is then
/// written back as it was.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentStartSettings {
    /// Refuse an agent that starts one which may do more than it can. On unless
    /// the file says `false`, which is therefore the value that is written.
    #[serde(default = "bool_true", skip_serializing_if = "is_true")]
    pub hold_to_caller: bool,
    /// Limit how many agents agents start, and how often a card is verified by
    /// itself. The numbers below only count while this is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limits: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_minute: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_task: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_per_card: Option<u32>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
    #[serde(skip)]
    pub unreadable: bool,
    #[serde(skip)]
    pub raw: Option<serde_json::Value>,
}

/// How many agents agents may start by a kickoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartLimits {
    /// In any 60 seconds.
    pub per_minute: u32,
    /// For one task, since the app opened.
    pub per_task: u32,
    /// How many kickoffs deep an agent may be.
    pub depth: u32,
}

impl Default for AgentStartSettings {
    fn default() -> Self {
        Self {
            hold_to_caller: true,
            limits: false,
            per_minute: None,
            per_task: None,
            depth: None,
            checks_per_card: None,
            extra: serde_json::Map::new(),
            unreadable: false,
            raw: None,
        }
    }
}

impl AgentStartSettings {
    // Mirrored by `agentStarts` in `externalTools.ts`.
    const DEFAULT_PER_MINUTE: u32 = 6;
    const DEFAULT_PER_TASK: u32 = 8;
    const DEFAULT_DEPTH: u32 = 2;
    const DEFAULT_CHECKS_PER_CARD: u32 = 3;

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn holds_to_caller(&self) -> bool {
        self.unreadable || self.hold_to_caller
    }

    pub fn is_limited(&self) -> bool {
        self.unreadable || self.limits
    }

    /// The limits in force on kickoffs; none unless they are on.
    pub fn start_limits(&self) -> Option<StartLimits> {
        let limit = |set: Option<u32>, default: u32| set.unwrap_or(default).clamp(1, 100);
        self.is_limited().then(|| StartLimits {
            per_minute: limit(self.per_minute, Self::DEFAULT_PER_MINUTE),
            per_task: limit(self.per_task, Self::DEFAULT_PER_TASK),
            depth: limit(self.depth, Self::DEFAULT_DEPTH),
        })
    }

    /// How many automatic checks one card gets; no limit unless they are on.
    pub fn check_limit(&self) -> Option<u32> {
        self.is_limited().then(|| {
            self.checks_per_card
                .unwrap_or(Self::DEFAULT_CHECKS_PER_CARD)
                .clamp(1, 100)
        })
    }

    /// This block with what it amounts to spelled out, so that one key of a
    /// block nobody could read can be set without loosening the others.
    pub(crate) fn readable(&self) -> Self {
        if !self.unreadable {
            return self.clone();
        }
        Self {
            hold_to_caller: true,
            limits: true,
            ..Self::default()
        }
    }
}

fn write_agent_starts<S>(settings: &AgentStartSettings, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match (&settings.raw, settings.unreadable) {
        (Some(raw), true) => raw.serialize(serializer),
        _ => settings.serialize(serializer),
    }
}

fn lenient_agent_starts<'de, D>(deserializer: D) -> Result<AgentStartSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    if raw.is_null() {
        return Ok(AgentStartSettings::default());
    }
    Ok(serde_json::from_value(raw.clone()).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "unreadable agent_starts block; its restrictions count as on until it is fixed: {error}"
        );
        AgentStartSettings {
            unreadable: true,
            raw: Some(raw),
            ..AgentStartSettings::default()
        }
    }))
}

/// Where changes are sent for an AI review, as the person confirmed it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiReviewRoute {
    /// Who answers: `anthropic` or `local` through Manvi, or `loopback`.
    pub provider: String,
    pub model: String,
    /// The service or address, as it was named to the person.
    pub destination: String,
}

/// Repositories (by canonical common Git directory) whose finished agent runs
/// are reviewed with AI on their own, each with the one destination that was
/// confirmed for it. An entry that cannot be read is "off": it names nowhere
/// anybody agreed to send changes to.
fn lenient_ai_review_ended_runs<'de, D>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<String, AiReviewRoute>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(dir, route)| Some((dir.clone(), serde_json::from_value(route.clone()).ok()?)))
        .collect())
}

/// Background work the person can turn off from Settings → Features, by id.
/// Mirrored by the frontend's background catalog (a parity test pins both).
pub const KNOWN_BACKGROUND_FEATURES: &[&str] = &["bg:ci-watch", "bg:devmap-live-refresh"];

/// Whole surfaces the person can turn off (`surface:<name>`): the planes
/// beside the repository views. Mirrored by the frontend's catalog (a parity
/// test pins both).
pub const KNOWN_SURFACE_FEATURES: &[&str] = &["surface:fleet", "surface:tasks", "surface:agents"];

/// Interface elements the person can hide (`hide:<name>`). These only change
/// what is drawn: no protection, policy or background work is switched off by
/// them. Mirrored by the frontend's catalog (a parity test pins both).
pub const KNOWN_HIDE_FEATURES: &[&str] = &["hide:terminal", "hide:manvi", "hide:host-load"];

/// Views and view sections the person can turn off. Mirrored by the frontend's
/// catalog, which derives them from its view registry (a parity test pins both).
pub const KNOWN_VIEW_FEATURES: &[&str] = &[
    "section:work:remote",
    "section:work:tasks",
    "view:mavi",
    "view:code",
    "section:code:map",
    "view:history",
    "section:history:diff",
    "view:insights",
    "section:insights:coverage",
    "section:insights:health",
    "section:insights:storage",
];

/// Whether this build has a feature with this id. An id it does not know is kept
/// in `tools.json` but turns nothing off.
pub fn is_known_feature(id: &str) -> bool {
    known_features().any(|known| known == id)
}

/// Every feature this build can turn off.
pub fn known_features() -> impl Iterator<Item = &'static str> {
    [
        KNOWN_VIEW_FEATURES,
        KNOWN_SURFACE_FEATURES,
        KNOWN_BACKGROUND_FEATURES,
        KNOWN_HIDE_FEATURES,
    ]
    .into_iter()
    .flatten()
    .copied()
}

/// Ids that can never be turned off: Work and each view's landing section, so
/// an enabled view always has a pane. A hand-edited file may still list them:
/// they are left out of what is reported as off, because no door honours them,
/// and the next save from Settings → Features drops them. Mirrored by the frontend's `PINNED_FEATURES`
/// (a parity test pins both).
pub const PINNED_FEATURES: &[&str] = &[
    "view:work",
    "section:work:overview",
    "section:code:explorer",
    "section:history:graph",
    "section:insights:pulse",
];

/// Most ids one `features.disabled` list may hold, and the longest id.
const MAX_FEATURE_IDS: usize = 64;
const MAX_FEATURE_ID_BYTES: usize = 64;

/// Which features the person has turned off (spec 005): `view:<id>`,
/// `section:<view>:<id>`, `bg:<id>`, `surface:<id>` and `hide:<id>`. Enablement only narrows; an absent
/// block means everything is enabled.
///
/// Read leniently like [`ReviewGateSettings`], but a block this cannot read
/// fails *open*: everything stays enabled, `unreadable` is set, and the block
/// is written back as it was, so saving an unrelated setting cannot replace a
/// list nobody could read. [`set_features`] refuses while it is unreadable.
/// Well-formed ids this build does not know are kept and ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureSettings {
    #[serde(default)]
    pub disabled: Vec<String>,
    /// Other keys of the block, kept so a newer build's settings survive.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
    #[serde(skip)]
    pub unreadable: bool,
    #[serde(skip)]
    pub raw: Option<serde_json::Value>,
}

impl FeatureSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Whether `id` has the shape
/// `^(view:[a-z]+|section:[a-z]+:[a-z]+|(bg|surface|hide):-*[a-z][a-z-]*)$` within the
/// byte bound.
fn validate_feature_id(id: &str) -> Result<(), String> {
    let word = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase());
    // At least one letter, so `hide:-` and `surface:--` are not names.
    let name = |part: &str| {
        part.bytes().any(|b| b.is_ascii_lowercase())
            && part.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    };
    let shaped = if let Some(rest) = id.strip_prefix("view:") {
        word(rest)
    } else if let Some(rest) = id.strip_prefix("section:") {
        rest.split_once(':')
            .is_some_and(|(view, section)| word(view) && word(section))
    } else if let Some(rest) = id
        .strip_prefix("bg:")
        .or_else(|| id.strip_prefix("surface:"))
        .or_else(|| id.strip_prefix("hide:"))
    {
        name(rest)
    } else {
        false
    };
    if id.len() > MAX_FEATURE_ID_BYTES {
        return Err(format!(
            "feature id is longer than {MAX_FEATURE_ID_BYTES} bytes"
        ));
    }
    if !shaped {
        return Err(format!("{id:?} is not a feature id"));
    }
    Ok(())
}

pub(crate) fn validate_feature_ids(ids: &[String]) -> Result<(), String> {
    if ids.len() > MAX_FEATURE_IDS {
        return Err(format!("more than {MAX_FEATURE_IDS} feature ids"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        validate_feature_id(id)?;
        if !seen.insert(id.as_str()) {
            return Err(format!("feature id {id:?} is listed twice"));
        }
    }
    Ok(())
}

fn write_features<S>(settings: &FeatureSettings, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match (&settings.raw, settings.unreadable) {
        (Some(raw), true) => raw.serialize(serializer),
        _ => settings.serialize(serializer),
    }
}

fn lenient_features<'de, D>(deserializer: D) -> Result<FeatureSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    let parsed = serde_json::from_value::<FeatureSettings>(raw.clone())
        .map_err(|error| error.to_string())
        .and_then(|settings| validate_feature_ids(&settings.disabled).map(|()| settings));
    Ok(parsed.unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "unreadable features block; every feature stays enabled until it is fixed: {error}"
        );
        FeatureSettings {
            unreadable: true,
            raw: Some(raw),
            ..FeatureSettings::default()
        }
    }))
}

/// What the Settings → Features pane reads.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeaturesView {
    pub disabled: Vec<String>,
    /// Those in `disabled` that only the organization policy turned off. They
    /// are not the person's choice, so nothing may pass them on as one.
    pub managed: Vec<String>,
    pub unreadable: bool,
    pub error: Option<String>,
    pub known_background: Vec<String>,
}

/// Which repositories have turned on posting a verification result to GitHub
/// as a commit status, keyed by the canonical common Git directory like
/// [`ReviewGateSettings`]. Off for every repository until the person turns it
/// on, and a block this cannot read is read as off: posting is the side that
/// writes to someone else's service, so an unreadable setting never enables it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyStatusSettings {
    #[serde(default)]
    pub repositories: std::collections::BTreeSet<String>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl VerifyStatusSettings {
    pub fn is_default(&self) -> bool {
        self.repositories.is_empty() && self.extra.is_empty()
    }
}

fn lenient_verify_status<'de, D>(deserializer: D) -> Result<VerifyStatusSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|error| {
        log::warn!(
            target: "tool_config",
            "ignoring unreadable verify_status block, posting stays off everywhere: {error}"
        );
        VerifyStatusSettings::default()
    }))
}

pub const STEWARD_DEFAULT_INTERVAL_SECS: u64 = 180;
pub const STEWARD_MIN_INTERVAL_SECS: u64 = 60;
pub const STEWARD_MAX_INTERVAL_SECS: u64 = 3_600;
pub const STEWARD_DEFAULT_RETENTION_DAYS: u32 = 3;
/// The steward cleans only when free disk is critically low, so it keeps its
/// own floor rather than the 7 days `validate_retention(_, true)` holds for
/// unattended Storage cleaning on a schedule.
pub const STEWARD_MIN_RETENTION_DAYS: u32 = 3;
pub const STEWARD_MAX_REPO_OVERRIDES: usize = 256;

/// Bounds the steward's cleanup retention: [`STEWARD_MIN_RETENTION_DAYS`] up
/// to the shared hygiene maximum.
fn validate_steward_retention(days: u32) -> Result<(), String> {
    if days < STEWARD_MIN_RETENTION_DAYS {
        return Err(format!(
            "Retention must be at least {STEWARD_MIN_RETENTION_DAYS} days"
        ));
    }
    devmap_query::hygiene::validate_retention(days, false)
}

fn steward_default_true() -> bool {
    true
}

/// Cleaning and slowing act on the person's machine and agents, so each waits
/// until they switch it on; messaging only advises and is on from the start.
fn steward_default_false() -> bool {
    false
}

fn steward_default_interval_secs() -> u64 {
    STEWARD_DEFAULT_INTERVAL_SECS
}

fn steward_default_retention_days() -> u32 {
    STEWARD_DEFAULT_RETENTION_DAYS
}

/// Per-repository override for the Manvi system steward, keyed by the
/// repository's canonical common Git directory so linked worktrees of one
/// repository share one policy. `None` on any field inherits the host-wide
/// setting in [`ManviStewardSettings`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoStewardOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_agents: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_critical: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_critical: Option<bool>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl RepoStewardOverride {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.message_agents.is_none()
            && self.slow_critical.is_none()
            && self.clean_critical.is_none()
            && self.extra.is_empty()
    }
}

/// Resolved steward policy for one repository (or the host when `common_dir`
/// is `None`), combining global [`ManviStewardSettings`] with any matching
/// [`RepoStewardOverride`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveStewardPolicy {
    pub enabled: bool,
    pub interval_secs: u64,
    pub message_agents: bool,
    pub slow_critical: bool,
    pub clean_critical: bool,
    pub clean_retention_days: u32,
    pub overridden: bool,
}

/// Host-wide and per-repository settings for GitPulse's periodic Manvi system
/// steward (`manvi_steward` in `tools.json`).
///
/// When Manvi is configured (`manvi use` cloud or local) and `enabled` is true,
/// the steward checks host pressure every `interval_secs`, messages active
/// coding agents when load rises, slows runaway agent trees and paces shell
/// invocations when pressure is critical, and reclaims producer-verified
/// leftover build caches when storage is critically low.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviStewardSettings {
    #[serde(default = "steward_default_true")]
    pub enabled: bool,
    #[serde(default = "steward_default_interval_secs")]
    pub interval_secs: u64,
    #[serde(default = "steward_default_true")]
    pub message_agents: bool,
    #[serde(default = "steward_default_false")]
    pub slow_critical: bool,
    #[serde(default = "steward_default_false")]
    pub clean_critical: bool,
    #[serde(default = "steward_default_retention_days")]
    pub clean_retention_days: u32,
    /// Whether the steward may use Claude when Manvi is on its built-in cloud
    /// default, which nobody chose. Off until a person allows it. It covers the
    /// machine, not one repository, and is not asked for once `manvi use` names
    /// a model: that is the person's own choice.
    #[serde(default = "steward_default_false")]
    pub claude_allowed: bool,
    #[serde(default)]
    pub repositories: std::collections::BTreeMap<String, RepoStewardOverride>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for ManviStewardSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: STEWARD_DEFAULT_INTERVAL_SECS,
            message_agents: true,
            slow_critical: false,
            clean_critical: false,
            clean_retention_days: STEWARD_DEFAULT_RETENTION_DAYS,
            claude_allowed: false,
            repositories: std::collections::BTreeMap::new(),
            extra: serde_json::Map::new(),
        }
    }
}

impl ManviStewardSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(STEWARD_MIN_INTERVAL_SECS..=STEWARD_MAX_INTERVAL_SECS).contains(&self.interval_secs) {
            return Err(format!(
                "Steward check interval must be between {STEWARD_MIN_INTERVAL_SECS} and {STEWARD_MAX_INTERVAL_SECS} seconds."
            ));
        }
        validate_steward_retention(self.clean_retention_days)
            .map_err(|e| format!("Steward cleanup retention: {e}"))?;
        if self.repositories.len() > STEWARD_MAX_REPO_OVERRIDES {
            return Err(format!(
                "At most {STEWARD_MAX_REPO_OVERRIDES} repository steward overrides may be stored."
            ));
        }
        for key in self.repositories.keys() {
            if key.trim().is_empty()
                || key.len() > 4096
                || key.chars().any(char::is_control)
                || !Path::new(key).is_absolute()
            {
                return Err(
                    "Each repository steward override key must be an absolute path.".into(),
                );
            }
        }
        Ok(())
    }

    /// Normalizes out-of-range values read from a hand-edited file and drops
    /// empty repository overrides so `is_default` reflects real differences.
    pub fn sanitized(mut self) -> Self {
        self.interval_secs = self
            .interval_secs
            .clamp(STEWARD_MIN_INTERVAL_SECS, STEWARD_MAX_INTERVAL_SECS);
        if validate_steward_retention(self.clean_retention_days).is_err() {
            self.clean_retention_days = STEWARD_DEFAULT_RETENTION_DAYS;
        }
        self.repositories.retain(|key, over| {
            !over.is_empty()
                && !key.trim().is_empty()
                && key.len() <= 4096
                && !key.chars().any(char::is_control)
                && Path::new(key).is_absolute()
        });
        while self.repositories.len() > STEWARD_MAX_REPO_OVERRIDES {
            let Some(last) = self.repositories.keys().next_back().cloned() else {
                break;
            };
            self.repositories.remove(&last);
        }
        self
    }

    /// Effective steward policy for `common_dir` (`None` returns global settings).
    pub fn effective_for(&self, common_dir: Option<&str>) -> EffectiveStewardPolicy {
        let over = common_dir.and_then(|dir| self.repositories.get(dir));
        EffectiveStewardPolicy {
            enabled: over.and_then(|o| o.enabled).unwrap_or(self.enabled),
            interval_secs: self.interval_secs,
            message_agents: over
                .and_then(|o| o.message_agents)
                .unwrap_or(self.message_agents),
            slow_critical: over
                .and_then(|o| o.slow_critical)
                .unwrap_or(self.slow_critical),
            clean_critical: over
                .and_then(|o| o.clean_critical)
                .unwrap_or(self.clean_critical),
            clean_retention_days: self.clean_retention_days,
            overridden: over.is_some_and(|o| !o.is_empty()),
        }
    }
    /// Reads `manvi_steward` from `tools.json` one field at a time so an
    /// unknown future key or a single malformed field never resets `enabled: false`
    /// (or a repository opt-out) back to the default `true`.
    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut settings = Self::default();
        let Some(object) = raw.as_object() else {
            if !raw.is_null() {
                log::warn!(
                    target: "tool_config",
                    "ignoring a manvi_steward block that is not an object"
                );
            }
            return settings;
        };
        fn field<T: serde::de::DeserializeOwned>(
            object: &serde_json::Map<String, serde_json::Value>,
            name: &str,
            into: &mut T,
        ) {
            if let Some(value) = object.get(name) {
                match serde_json::from_value(value.clone()) {
                    Ok(read) => *into = read,
                    Err(error) => log::warn!(
                        target: "tool_config",
                        "ignoring unreadable manvi_steward.{name}, keeping its default: {error}"
                    ),
                }
            }
        }
        field(object, "enabled", &mut settings.enabled);
        field(object, "interval_secs", &mut settings.interval_secs);
        field(object, "message_agents", &mut settings.message_agents);
        field(object, "slow_critical", &mut settings.slow_critical);
        field(object, "clean_critical", &mut settings.clean_critical);
        field(
            object,
            "clean_retention_days",
            &mut settings.clean_retention_days,
        );
        field(object, "claude_allowed", &mut settings.claude_allowed);
        if let Some(repos_val) = object.get("repositories") {
            match repos_val.as_object() {
                Some(repos_map) => {
                    for (repo_key, entry_val) in repos_map {
                        let Some(entry_obj) = entry_val.as_object() else {
                            log::warn!(
                                target: "tool_config",
                                "ignoring non-object manvi_steward.repositories[{repo_key}]"
                            );
                            continue;
                        };
                        let mut over = RepoStewardOverride::default();
                        field(entry_obj, "enabled", &mut over.enabled);
                        field(entry_obj, "message_agents", &mut over.message_agents);
                        field(entry_obj, "slow_critical", &mut over.slow_critical);
                        field(entry_obj, "clean_critical", &mut over.clean_critical);
                        for (k, v) in entry_obj {
                            if !matches!(
                                k.as_str(),
                                "enabled" | "message_agents" | "slow_critical" | "clean_critical"
                            ) {
                                over.extra.insert(k.clone(), v.clone());
                            }
                        }
                        settings.repositories.insert(repo_key.clone(), over);
                    }
                }
                None if !repos_val.is_null() => log::warn!(
                    target: "tool_config",
                    "ignoring non-object manvi_steward.repositories"
                ),
                None => {}
            }
        }
        for (k, v) in object {
            if !matches!(
                k.as_str(),
                "enabled"
                    | "interval_secs"
                    | "message_agents"
                    | "slow_critical"
                    | "clean_critical"
                    | "clean_retention_days"
                    | "claude_allowed"
                    | "repositories"
            ) {
                settings.extra.insert(k.clone(), v.clone());
            }
        }
        settings.sanitized()
    }
}

fn lenient_manvi_steward<'de, D>(deserializer: D) -> Result<ManviStewardSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(ManviStewardSettings::from_stored(raw))
}

fn lenient_awake<'de, D>(
    deserializer: D,
) -> Result<crate::desktop::awake::model::AwakeConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(
        serde_json::from_value::<crate::desktop::awake::model::AwakeConfig>(raw)
            .ok()
            .filter(|cfg| cfg.validate().is_ok())
            .unwrap_or_default(),
    )
}

/// Host-level speculative merge-train and lookahead settings for [`crate::engine::land_queue`].
///
/// `speculative_train_enabled` defaults to `false` until a `docs/research` benchmark report
/// records an adopt decision and the owner approves changing the default. `speculative_train_depth`
/// is always clamped to `1..=MAX_SPECULATIVE_TRAIN_DEPTH`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LandQueueSettings {
    /// Opt-in bounded speculative merge-train pipelining. Defaults to `false`.
    #[serde(default)]
    pub speculative_train_enabled: bool,
    /// Maximum speculative train slots (including the front batch), clamped to
    /// `1..=MAX_SPECULATIVE_TRAIN_DEPTH`.
    #[serde(default = "default_speculative_train_depth")]
    pub speculative_train_depth: usize,
    /// Whether LandQueue pre-merges and pre-verifies the next queued prefix behind
    /// the active batch when host load and disk headroom allow.
    /// Defaults to `false` and is only honored when built with
    /// `--features research-speculative-train` and `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1`.
    #[serde(default)]
    pub speculative_lookahead: bool,
    /// Post-land stack restack policy (`off`, `suggest`, `auto`). Defaults to `suggest`
    /// so existing repositories never undergo unexpected automatic history rewrites.
    #[serde(default)]
    pub post_land_restack: crate::engine::land_queue::PostLandRestackMode,
    /// Whether merges and restacks settle conflicts by rule where one applies to
    /// every conflicted file. Off by default: it commits text nobody has read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_resolve_conflicts: bool,
    /// Unknown future keys preserved verbatim across save/load round-trips.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn default_speculative_train_depth() -> usize {
    crate::engine::land_queue::DEFAULT_SPECULATIVE_TRAIN_DEPTH
}

impl Default for LandQueueSettings {
    fn default() -> Self {
        Self {
            speculative_train_enabled: false,
            speculative_train_depth: crate::engine::land_queue::DEFAULT_SPECULATIVE_TRAIN_DEPTH,
            speculative_lookahead: false,
            post_land_restack: crate::engine::land_queue::PostLandRestackMode::Suggest,
            auto_resolve_conflicts: false,
            extra: serde_json::Map::new(),
        }
    }
}

impl LandQueueSettings {
    /// Returns a copy with `speculative_train_depth` clamped into
    /// `1..=MAX_SPECULATIVE_TRAIN_DEPTH`.
    pub fn sanitized(mut self) -> Self {
        self.speculative_train_depth = self
            .speculative_train_depth
            .clamp(1, crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH);
        self
    }

    pub fn is_default(&self) -> bool {
        let def = Self::default();
        self.speculative_train_enabled == def.speculative_train_enabled
            && self.speculative_train_depth == def.speculative_train_depth
            && self.speculative_lookahead == def.speculative_lookahead
            && self.post_land_restack == def.post_land_restack
            && self.auto_resolve_conflicts == def.auto_resolve_conflicts
            && self.extra.is_empty()
    }

    /// Reads `land_queue` from `tools.json` one field at a time so an unknown
    /// future key or a malformed field degrades safely to defaults without
    /// breaking any other setting in `tools.json`.
    pub fn from_stored(raw: serde_json::Value) -> Self {
        let mut settings = Self::default();
        let Some(object) = raw.as_object() else {
            if !raw.is_null() {
                log::warn!(
                    target: "tool_config",
                    "ignoring a land_queue block that is not an object"
                );
            }
            return settings;
        };
        fn field<T: serde::de::DeserializeOwned>(
            object: &serde_json::Map<String, serde_json::Value>,
            name: &str,
            into: &mut T,
        ) {
            if let Some(value) = object.get(name) {
                match serde_json::from_value(value.clone()) {
                    Ok(read) => *into = read,
                    Err(error) => log::warn!(
                        target: "tool_config",
                        "ignoring unreadable land_queue.{name}, keeping its default: {error}"
                    ),
                }
            }
        }
        field(
            object,
            "speculative_train_enabled",
            &mut settings.speculative_train_enabled,
        );
        field(
            object,
            "speculative_train_depth",
            &mut settings.speculative_train_depth,
        );
        field(
            object,
            "speculative_lookahead",
            &mut settings.speculative_lookahead,
        );
        field(object, "post_land_restack", &mut settings.post_land_restack);
        field(
            object,
            "auto_resolve_conflicts",
            &mut settings.auto_resolve_conflicts,
        );
        for (k, v) in object {
            if !matches!(
                k.as_str(),
                "speculative_train_enabled"
                    | "speculative_train_depth"
                    | "speculative_lookahead"
                    | "post_land_restack"
                    | "auto_resolve_conflicts"
            ) {
                settings.extra.insert(k.clone(), v.clone());
            }
        }
        settings.sanitized()
    }
}

fn lenient_land_queue<'de, D>(deserializer: D) -> Result<LandQueueSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(LandQueueSettings::from_stored(raw))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolConfig {
    pub version: u32,
    #[serde(default)]
    pub devmap: ToolPaths,
    #[serde(default)]
    pub manvi: ToolPaths,
    #[serde(default)]
    pub onboarding: OnboardingState,
    /// Absent in a `tools.json` written before this existed, which is exactly
    /// why the default is the shipped behaviour rather than "off".
    /// Read leniently so a future field added to `session_alerts` never breaks
    /// parsing of the rest of `tools.json` on an older build.
    #[serde(default, deserialize_with = "lenient_session_alerts")]
    pub session_alerts: SessionAlertSettings,
    /// Absent in a `tools.json` written before this existed; the default is
    /// "no stored default", which leaves every CLI on its own.
    ///
    /// Read leniently, unlike its neighbours. `#[serde(default)]` covers a
    /// *missing* block; a malformed one still fails the whole parse, and the
    /// whole parse failing costs the user every other setting in the file —
    /// their saved `devmap` path included. A preference this feature added
    /// must not be able to do that, so a block this cannot read degrades to
    /// "no stored default" on its own and says so in the log.
    #[serde(default, deserialize_with = "lenient_agent_defaults")]
    pub agent_defaults: StoredAgentPermissions,
    /// Agent settings added after v1.3.5; see [`StoredAgentPermissions`] for
    /// why they are not in `agent_defaults`.
    #[serde(default, skip_serializing_if = "StoredAgentLaunch::is_empty")]
    pub agent_launch: StoredAgentLaunch,
    /// Whether GitPulse asks Lappi and records caller data. Both off unless
    /// the user turns them on; read leniently, like `agent_defaults`, and for
    /// the same reason: a malformed block degrades to "off" on its own
    /// rather than costing every other setting in the file.
    #[serde(
        default,
        deserialize_with = "lenient_lappi",
        skip_serializing_if = "LappiSettings::is_default"
    )]
    pub lappi: LappiSettings,
    /// Opt-in commit message provenance trailers (`Assisted-by:`). Off by default.
    #[serde(
        default,
        deserialize_with = "lenient_commit_trailers",
        skip_serializing_if = "CommitTrailerSettings::is_default"
    )]
    pub commit_trailers: CommitTrailerSettings,
    /// What the CI watch asks about beyond the branches of tasks. Off by default.
    #[serde(
        default,
        deserialize_with = "lenient_ci_watch",
        skip_serializing_if = "CiWatchSettings::is_default"
    )]
    pub ci_watch: CiWatchSettings,
    /// Whether Waylode's Cursor plugin judges each shell command. Off by
    /// default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub cursor_command_gate: bool,
    /// Whether races, campaigns, Codex, ACP, and SSH remote agents are checked
    /// against other agents' work as a local Claude thread is. On by default;
    /// only an explicit `false` opts out.
    #[serde(
        default = "bool_true",
        deserialize_with = "lenient_opt_out",
        skip_serializing_if = "is_true"
    )]
    pub launch_guard: bool,
    /// What an agent may start on its own. By default nothing that may do more
    /// than it can.
    #[serde(
        default,
        deserialize_with = "lenient_agent_starts",
        serialize_with = "write_agent_starts",
        skip_serializing_if = "AgentStartSettings::is_default"
    )]
    pub agent_starts: AgentStartSettings,
    /// Whether pull requests offer a review by Manvi, which sends their changes
    /// to a model. Off by default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub manvi_pr_review: bool,
    /// Whether a Mavi thread that hit its usage limit continues by itself once
    /// the limit has reset. Off by default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub continue_after_usage_limit: bool,
    /// Whether Waylode reads the conversations agents saved for a checkout and
    /// keeps a searchable copy of them. Off by default; only a real `true` turns
    /// it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub mavi_conversation_index: bool,
    /// Whether Mavi offers threads that Manvi runs, on the model it is set to
    /// use. Off by default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub mavi_manvi_threads: bool,
    /// Whether a Codex or custom agent thread may run on an ssh host. Off by
    /// default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub mavi_remote_agents: bool,
    /// Whether chats may list and show files of an ssh host's folder. Off by
    /// default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub mavi_remote_files: bool,
    /// Whether `git commit` in an agent terminal records the session as a local
    /// note, through a `git` wrapper first on that terminal's `PATH`
    /// (`hooks::git_wrapper`). Off by default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub agent_git_wrapper: bool,
    /// Whether a running Mavi thread's MCP servers may be reconnected and its
    /// plugins reloaded, which starts their programs. Off by default; only a
    /// real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub mavi_mcp_actions: bool,
    /// Whether Mavi's `/` menu also lists the commands and skills in the home
    /// folder's `.claude`. Off by default; only a real `true` turns it on.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub mavi_user_commands: bool,
    /// Whether an agent attempt's merge needs a recorded review.
    #[serde(
        default,
        deserialize_with = "lenient_review_gate",
        serialize_with = "write_review_gate",
        skip_serializing_if = "ReviewGateSettings::is_default"
    )]
    pub review_gate: ReviewGateSettings,
    /// Repositories whose finished runs are reviewed with AI on their own.
    #[serde(
        default,
        deserialize_with = "lenient_ai_review_ended_runs",
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub ai_review_ended_runs: std::collections::BTreeMap<String, AiReviewRoute>,
    /// Features the person turned off (spec 005). Absent means all enabled.
    #[serde(
        default,
        deserialize_with = "lenient_features",
        serialize_with = "write_features",
        skip_serializing_if = "FeatureSettings::is_default"
    )]
    pub features: FeatureSettings,
    /// Repositories that post verification results to GitHub. Off by default.
    #[serde(
        default,
        deserialize_with = "lenient_verify_status",
        skip_serializing_if = "VerifyStatusSettings::is_default"
    )]
    pub verify_status: VerifyStatusSettings,
    /// The host-load sensor's kill switch.
    #[serde(
        default,
        deserialize_with = "lenient_host_load",
        serialize_with = "write_host_load",
        skip_serializing_if = "HostLoadSettings::switches_default"
    )]
    pub host_load: HostLoadSettings,
    /// The governor's per-input modes and thresholds, a sibling of
    /// `host_load` so an older build keeps it: it lands in `unknown`, which is
    /// written back as it was read.
    #[serde(
        default,
        deserialize_with = "lenient_thresholds",
        serialize_with = "write_thresholds",
        skip_serializing_if = "crate::sysload::Thresholds::is_default"
    )]
    pub host_load_thresholds: crate::sysload::Thresholds,
    /// What the `command-gate` hook does with a heavy command under load: a
    /// sibling of `host_load`, so an older build keeps it in `unknown`.
    #[serde(
        default,
        deserialize_with = "lenient_hook_mode",
        skip_serializing_if = "is_default_hook_mode"
    )]
    pub host_load_hook_mode: HostLoadHookMode,
    /// Which resource profile sizes GitPulse's caches: a sibling of
    /// `host_load`, so an older build keeps it in `unknown` and never meets it
    /// inside that block's strict reader. Written only when it is not `auto`.
    #[serde(
        default,
        deserialize_with = "lenient_profile",
        skip_serializing_if = "is_default_profile"
    )]
    pub host_load_profile: crate::sysload::ProfileChoice,
    /// The disk fill-rate horizon and the coverage headroom, a sibling of
    /// `host_load_thresholds` rather than inside it: a build that predates them
    /// rewrites that key from the inputs it knows and would drop these.
    #[serde(
        default,
        deserialize_with = "lenient_disk_guard",
        serialize_with = "write_disk_guard",
        skip_serializing_if = "crate::sysload::DiskGuard::is_default"
    )]
    pub host_load_disk_guard: crate::sysload::DiskGuard,
    /// Whether hooks take turn checkpoints. Off by default.
    #[serde(
        default,
        deserialize_with = "lenient_turn_checkpoints",
        skip_serializing_if = "TurnCheckpointSettings::is_default"
    )]
    pub turn_checkpoints: TurnCheckpointSettings,
    /// How heavy builds are leased (`sysload::lease`): only the fields that
    /// differ from their default are stored, at the top level so an older
    /// build keeps the key.
    #[serde(
        default,
        deserialize_with = "lenient_leases",
        serialize_with = "write_leases",
        skip_serializing_if = "HostLoadLeases::is_default"
    )]
    pub host_load_leases: HostLoadLeases,
    /// What GitPulse does about an idle agent session.
    #[serde(
        default,
        deserialize_with = "lenient_idle",
        serialize_with = "write_idle",
        skip_serializing_if = "HostLoadIdle::is_default"
    )]
    pub host_load_idle: HostLoadIdle,
    /// How many live agent sessions the launch gate tolerates.
    #[serde(
        default,
        deserialize_with = "lenient_sessions",
        skip_serializing_if = "HostLoadSessions::is_default"
    )]
    pub host_load_sessions: HostLoadSessions,
    /// Configurable static ceilings for multi-branch fleet scans, lanes, and ODB pair budgets.
    #[serde(
        default,
        deserialize_with = "lenient_fleet_limits",
        serialize_with = "write_fleet_limits",
        skip_serializing_if = "FleetLimits::is_default"
    )]
    pub fleet_limits: FleetLimits,
    /// What the pressure-relief supervisor does (`off`, `advise`, `act`). A
    /// sibling key of the host-load block, not a field in it: that block is
    /// mirrored field for field by the frontend.
    #[serde(
        default,
        deserialize_with = "lenient_supervisor_mode",
        skip_serializing_if = "is_default_supervisor_mode"
    )]
    pub host_load_supervisor: SupervisorMode,
    /// Whether the supervisor ends a paused build at the 10-minute cap
    /// instead of resuming it. A sibling key of `host_load_supervisor`.
    #[serde(
        default,
        deserialize_with = "lenient_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub host_load_supervisor_terminate: bool,
    /// The person turned the compiler cache off for agent terminals. It is on
    /// unless this says otherwise; only the difference is stored.
    #[serde(
        default,
        deserialize_with = "lenient_opt_out",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub compiler_cache_off: bool,
    /// The person's answer to checking finished tasks automatically. Absent
    /// until they give one; only [`set_auto_verify`] records it.
    #[serde(
        default,
        deserialize_with = "lenient_answer",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_verify: Option<bool>,
    /// Periodic Manvi system steward settings (host-wide and per-repository).
    #[serde(
        default,
        deserialize_with = "lenient_manvi_steward",
        skip_serializing_if = "ManviStewardSettings::is_default"
    )]
    pub manvi_steward: ManviStewardSettings,
    /// Idle memory efficiency mode (`off`, `balanced`, `aggressive`).
    #[serde(
        default,
        deserialize_with = "lenient_idle_memory_mode",
        skip_serializing_if = "is_default_idle_memory_mode"
    )]
    pub idle_memory_mode: IdleMemoryMode,
    /// What `collision-guard` does when another live session holds a fresh
    /// (< 5 min) claim on the same path in a shared worktree (`off`, `ask`,
    /// `enforce`; default `ask`).
    #[serde(
        default,
        deserialize_with = "lenient_shared_checkout_guard",
        skip_serializing_if = "is_default_shared_checkout_guard"
    )]
    pub shared_checkout_guard: SharedCheckoutGuardMode,
    /// What `collision-guard` does when another live session holds a fresh
    /// (< 5 min) claim on the same path in a different worktree (`off`, `ask`,
    /// `enforce`; default `ask`). A claim that session's lane declared asks in
    /// every mode. Stored as its own top-level key so older builds keep it in
    /// `unknown`.
    #[serde(
        default,
        deserialize_with = "lenient_cross_worktree_claim_guard",
        skip_serializing_if = "is_default_shared_checkout_guard"
    )]
    pub cross_worktree_claim_guard: SharedCheckoutGuardMode,
    /// Whether Browser sessions are limited to this machine's own addresses.
    /// Off by default.
    #[serde(
        default,
        deserialize_with = "lenient_browser",
        skip_serializing_if = "BrowserSettings::is_default"
    )]
    pub browser: BrowserSettings,
    #[serde(default)]
    pub desktop_chrome: DesktopChromeSettings,
    #[serde(default)]
    pub notifications: NotificationPreferences,
    #[serde(default)]
    pub mcp: McpFamilySettings,
    /// Lid-closed Keep Awake preferences. Absent or invalid entries fall back
    /// cleanly to safe defaults.
    #[serde(
        default,
        deserialize_with = "lenient_awake",
        skip_serializing_if = "crate::desktop::awake::model::AwakeConfig::is_default"
    )]
    pub awake: crate::desktop::awake::model::AwakeConfig,
    /// Opt-in speculative merge-train and lookahead settings for LandQueue.
    /// Read leniently so malformed fields fail closed without breaking other
    /// `tools.json` settings.
    #[serde(
        default,
        deserialize_with = "lenient_land_queue",
        skip_serializing_if = "LandQueueSettings::is_default"
    )]
    pub land_queue: LandQueueSettings,
    /// Top-level keys this build does not know, written back as they were
    /// read. Without this, saving any setting here would delete what a newer
    /// build stored, so moving between versions would quietly cost settings.
    #[serde(flatten)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DesktopChromeSettings {
    #[serde(default)]
    pub show_status_icon: bool,
    #[serde(default = "bool_true")]
    pub hide_dock_when_closed: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationPreferences {
    #[serde(default = "bool_true")]
    pub desktop_banners: bool,
    #[serde(default = "bool_true")]
    pub sound: bool,
    #[serde(default)]
    pub quiet_hours: bool,
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            desktop_banners: true,
            sound: true,
            quiet_hours: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpFamilySettings {
    #[serde(default = "bool_true")]
    pub devmap: bool,
    #[serde(default = "bool_true")]
    pub tasks: bool,
    #[serde(default = "bool_true")]
    pub terminal: bool,
    #[serde(default = "bool_true")]
    pub worktrees: bool,
    #[serde(default = "bool_true")]
    pub insights: bool,
    #[serde(default = "bool_true")]
    pub browser: bool,
    /// Host Keep Awake control (`waylode_awake_session`), which can hold the
    /// Mac awake for up to 24 hours. Off until the person enables it, so a
    /// `tools.json` written before this family existed leaves it off too.
    #[serde(default)]
    pub awake: bool,
    /// Whether a thread's agent may start and steer other threads
    /// (`waylode_thread_*`). Off until the person enables it: each one is an
    /// agent that runs and spends without being asked for by a person. What the
    /// person delegates from the page does not need it.
    #[serde(default)]
    pub delegation: bool,
}

impl Default for McpFamilySettings {
    fn default() -> Self {
        Self {
            devmap: true,
            tasks: true,
            terminal: true,
            worktrees: true,
            insights: true,
            browser: true,
            awake: false,
            delegation: false,
        }
    }
}

fn bool_true() -> bool {
    true
}

impl Default for ToolConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            devmap: ToolPaths::default(),
            manvi: ToolPaths::default(),
            onboarding: OnboardingState::default(),
            session_alerts: SessionAlertSettings::default(),
            agent_defaults: StoredAgentPermissions::default(),
            agent_launch: StoredAgentLaunch::default(),
            lappi: LappiSettings::default(),
            commit_trailers: CommitTrailerSettings::default(),
            ci_watch: CiWatchSettings::default(),
            cursor_command_gate: false,
            launch_guard: true,
            agent_starts: AgentStartSettings::default(),
            manvi_pr_review: false,
            continue_after_usage_limit: false,
            mavi_conversation_index: false,
            mavi_manvi_threads: false,
            mavi_remote_agents: false,
            mavi_remote_files: false,
            agent_git_wrapper: false,
            mavi_mcp_actions: false,
            mavi_user_commands: false,
            review_gate: ReviewGateSettings::default(),
            ai_review_ended_runs: std::collections::BTreeMap::new(),
            features: FeatureSettings::default(),
            verify_status: VerifyStatusSettings::default(),
            host_load: HostLoadSettings::default(),
            host_load_thresholds: crate::sysload::Thresholds::default(),
            host_load_hook_mode: HostLoadHookMode::default(),
            host_load_profile: crate::sysload::ProfileChoice::Auto,
            host_load_disk_guard: crate::sysload::DiskGuard::default(),
            turn_checkpoints: TurnCheckpointSettings::default(),
            host_load_leases: HostLoadLeases::default(),
            host_load_idle: HostLoadIdle::default(),
            host_load_sessions: HostLoadSessions::default(),
            fleet_limits: FleetLimits::default(),
            host_load_supervisor: SupervisorMode::default(),
            host_load_supervisor_terminate: false,
            compiler_cache_off: false,
            auto_verify: None,
            manvi_steward: ManviStewardSettings::default(),
            idle_memory_mode: IdleMemoryMode::default(),
            shared_checkout_guard: SharedCheckoutGuardMode::default(),
            cross_worktree_claim_guard: SharedCheckoutGuardMode::default(),
            browser: BrowserSettings::default(),
            desktop_chrome: DesktopChromeSettings::default(),
            notifications: NotificationPreferences::default(),
            mcp: McpFamilySettings::default(),
            awake: crate::desktop::awake::model::AwakeConfig::default(),
            land_queue: LandQueueSettings::default(),
            unknown: serde_json::Map::new(),
        }
    }
}

/// Why a saved path cannot be used. Distinct from "nothing configured".
/// Named apart from the frontend metrics `StaleReason` union so the enum
/// contract does not conflate the two.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigPathStaleReason {
    Missing,
    NotAFile,
    NotADirectory,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StalePath {
    pub field: String,
    pub path: String,
    pub reason: ConfigPathStaleReason,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolConfigView {
    pub config: ToolConfig,
    pub path: String,
    pub stale: Vec<StalePath>,
    /// See [`auto_resolve_unavailable`]: the saved setting has no effect then.
    #[serde(default)]
    pub auto_resolve_unavailable: Option<String>,
}

/// What the cached copy was read from: path plus the file's modification time
/// and length (`None` when the file did not exist), so a hand edit or another
/// process's save is noticed on the next [`load`] instead of being overwritten
/// by a stale in-memory copy.
type Stamp = Option<(std::time::SystemTime, u64)>;

/// The person's own config, with the file it was read from.
type Cached = (PathBuf, Stamp, ToolConfig);

fn cache() -> &'static Mutex<Option<Cached>> {
    static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Serializes in-process writers; [`FileLock`] serializes processes.
fn writer() -> &'static Mutex<()> {
    static WRITER: OnceLock<Mutex<()>> = OnceLock::new();
    WRITER.get_or_init(|| Mutex::new(()))
}

fn stamp_of(path: &Path) -> Stamp {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok().map(|t| (t, m.len())))
}

/// How long a writer waits for another process's save before giving up.
const WRITE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Exclusive advisory lock on `tools.json.lock`, released on drop.
struct FileLock(File);

impl FileLock {
    fn acquire(path: &Path) -> Result<Self, String> {
        let lock_path = path.with_extension("json.lock");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;
        let deadline = std::time::Instant::now() + WRITE_LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => {
                    return Err(format!(
                        "tools.json is being written by another process ({}): {e}",
                        lock_path.display()
                    ))
                }
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Where the platform keeps application support / config for Waylode.
/// Delegates to [`crate::path_layout::config_dir`].
pub fn default_config_dir() -> Option<PathBuf> {
    crate::path_layout::config_dir()
}

/// Where GitPulse kept its application support / config before the Waylode rename.
pub fn legacy_config_dir() -> Option<PathBuf> {
    crate::path_layout::platform_config_dir("GitPulse", "gitpulse")
}

/// Where the platform keeps Waylode state that can be rebuilt at any time:
/// deleting it costs recomputation, never data. Delegates to
/// [`crate::path_layout::cache_dir`].
pub fn default_cache_dir() -> Option<PathBuf> {
    crate::path_layout::cache_dir()
}

const MAX_PROFILE_DEPTH: usize = 32;
const MAX_PROFILE_ENTRIES: usize = 200_000;
/// A second start waits for the first one's migration, which copies a profile.
const MIGRATION_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// `bring` or `keep`: the answer to what the app would ask about the old
/// GitPulse profile, for a start that has nobody to ask.
pub const GITPULSE_PROFILE_ENV: &str = "WAYLODE_GITPULSE_PROFILE";

/// Why the old profile was not brought over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationProblem {
    /// A GitPulse, or another Waylode, is still running.
    Blocked(String),
    Failed(String),
    /// The new profile at this path may be in use already.
    Unclear(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationAnswer {
    Retry,
    /// To [`MigrationProblem::Unclear`]: bring over what the new profile lacks.
    BringOver,
    /// Go on without the old profile, as a deliberate choice.
    Keep,
    Quit,
}

/// What a person is asked about a [`MigrationProblem`].
#[derive(Debug)]
pub struct MigrationQuestion {
    pub title: &'static str,
    pub message: String,
    /// The buttons, in the order in which they are shown.
    pub choices: [(&'static str, MigrationAnswer); 3],
}

impl MigrationProblem {
    pub fn question(&self) -> MigrationQuestion {
        const WITHOUT: &str = "\n\nOr continue without it: Waylode then starts with new settings, leaves your tasks behind too, does not offer this again, and does not change the GitPulse folder. You'll be asked to approve your repositories again.";
        let retry = [
            ("Try Again", MigrationAnswer::Retry),
            ("Continue Without It", MigrationAnswer::Keep),
            ("Quit", MigrationAnswer::Quit),
        ];
        let (title, message, choices) = match self {
        Self::Blocked(reason) => (
            "Waylode — Finish Closing GitPulse",
            format!("Waylode cannot bring over your GitPulse settings and history while GitPulse is still running ({reason}).\n\nClose GitPulse, with its terminals and background processes, then try again.{WITHOUT}"),
            retry,
        ),
        Self::Failed(reason) => (
            "Waylode — Your GitPulse Data Was Not Brought Over",
            format!("Waylode could not bring over your GitPulse settings, history and tasks: {reason}.\n\nThe GitPulse folder was not changed. Fix the cause and try again.{WITHOUT}"),
            retry,
        ),
        Self::Unclear(profile) => (
            "Waylode — Use Your GitPulse Settings?",
            format!("Waylode found your GitPulse settings and sessions, but its own folder already holds some data:\n\n{}\n\nBringing them over adds only what is missing there and replaces nothing. The GitPulse folder is not changed, and Waylode asks this only once.\n\nYou'll be asked to approve your repositories again.\n\nYour tasks come over either way, unless Waylode already has some.", profile.display()),
            [
                ("Bring Over", MigrationAnswer::BringOver),
                ("Keep What's Here", MigrationAnswer::Keep),
                ("Quit", MigrationAnswer::Quit),
            ],
        ),
        };
        MigrationQuestion {
            title,
            message,
            choices,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProfileMigrationOutcome {
    Copied {
        files: usize,
    },
    NothingToMigrate,
    TargetAlreadyExists,
    /// Nobody can tell whether the app has used the new profile.
    NeedsAnswer,
    BlockedByLiveProcess(String),
}

/// A live host whose lock is in `pty_host_dir`; its socket is in `socket_dir`.
fn check_pty_host_locks(
    pty_host_dir: &Path,
    socket_dir: &Path,
    label: &str,
) -> Result<Option<String>, String> {
    #[cfg(not(unix))]
    let _ = socket_dir;
    let entries = match fs::read_dir(pty_host_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot scan {}: {err}", pty_host_dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot scan {}: {e}", pty_host_dir.display()))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("ptyd-v") && name_str.ends_with(".lock") {
            if let Some(owner) = crate::daemon_lock::running_named(pty_host_dir, &name_str)? {
                // Only the Unix retire below can clear its pid.
                #[cfg(unix)]
                let mut owner = owner;
                // An idle ptyd can be asked to retire cleanly so it does not
                // permanently block first-run profile migration.
                #[cfg(unix)]
                if let Some(stem) = name_str.strip_suffix(".lock") {
                    let sock = socket_dir.join(format!("{stem}.sock"));
                    if sock.exists() && crate::terminal::host::client::try_retire_idle_socket(&sock)
                    {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(2);
                        while std::time::Instant::now() < deadline {
                            match crate::daemon_lock::running_named(pty_host_dir, &name_str)? {
                                None => {
                                    owner.pid = None;
                                    break;
                                }
                                Some(still) => {
                                    owner = still;
                                    std::thread::sleep(std::time::Duration::from_millis(25));
                                }
                            }
                        }
                        if crate::daemon_lock::running_named(pty_host_dir, &name_str)?.is_none() {
                            continue;
                        }
                    }
                }
                return Ok(Some(format!(
                    "{label} {name_str} held by pid {:?}",
                    owner.pid
                )));
            }
        }
    }
    Ok(None)
}

fn check_legacy_locks(legacy_dir: &Path) -> Result<Option<String>, String> {
    if let Some(owner) = crate::daemon_lock::running_named(legacy_dir, "instance.lock")? {
        return Ok(Some(format!(
            "legacy instance.lock held by pid {:?}",
            owner.pid
        )));
    }
    let daemon_dir = legacy_dir.join(crate::daemon_lock::LEGACY_DIR);
    if let Some(owner) =
        crate::daemon_lock::running_named(&daemon_dir, crate::daemon_lock::LEGACY_LOCK_FILE)?
    {
        return Ok(Some(format!(
            "legacy {} held by pid {:?}",
            crate::daemon_lock::LEGACY_LOCK_FILE,
            owner.pid
        )));
    }
    // A surviving `gitpulse-ptyd` in `GitPulse/pty-host` does not block:
    // `pty-host` stays in `GitPulse/` for `LegacyHost` to reattach or retire.
    Ok(None)
}

/// Where whoever uses the profile `target_dir` holds its locks: inside it, and
/// for the person's own profile also in the folders the owners themselves use,
/// which on Linux are elsewhere.
struct OwnerPlaces {
    app: Vec<PathBuf>,
    daemon: Vec<PathBuf>,
    terminal_hosts: Vec<PathBuf>,
    /// The sockets of the hosts that do not lock inside `target_dir`.
    terminal_sockets: PathBuf,
}

impl OwnerPlaces {
    fn of(target_dir: &Path) -> Self {
        let own = (crate::path_layout::config_dir().as_deref() == Some(target_dir))
            .then(crate::path_layout::runtime_dir)
            .flatten();
        let hosts_inside = target_dir.join("pty-host");
        let mut places = Self {
            app: Vec::new(),
            daemon: Vec::new(),
            terminal_hosts: Vec::new(),
            terminal_sockets: hosts_inside.clone(),
        };
        if let Some(dir) = own {
            places.app = crate::path_layout::owner_lock_dirs(&dir, Some(dir.clone()), "");
            places.daemon = crate::daemon_lock::default_dirs();
            #[cfg(unix)]
            if let Some(hosts) = crate::terminal::host::default_dir() {
                places.terminal_hosts = crate::terminal::host::lock_dirs(&hosts);
                places.terminal_sockets = hosts;
            }
        }
        for (dirs, inside) in [
            (&mut places.app, target_dir.to_path_buf()),
            (&mut places.daemon, target_dir.join(crate::daemon_lock::DIR)),
            (&mut places.terminal_hosts, hosts_inside),
        ] {
            crate::path_layout::push_folder(dirs, inside);
        }
        places
    }
}

fn check_target_locks(target_dir: &Path) -> Result<Option<String>, String> {
    let places = OwnerPlaces::of(target_dir);
    if let Some(owner) = crate::daemon_lock::running_in(&places.app, "instance.lock")? {
        // This process's own single-instance claim is not a competitor: the
        // app claims `instance.lock` before it migrates.
        if owner.pid != Some(std::process::id()) {
            return Ok(Some(format!(
                "target instance.lock held by pid {:?}",
                owner.pid
            )));
        }
    }
    if let Some(owner) =
        crate::daemon_lock::running_in(&places.daemon, crate::daemon_lock::LOCK_FILE)?
    {
        return Ok(Some(format!(
            "target {} held by pid {:?}",
            crate::daemon_lock::LOCK_FILE,
            owner.pid
        )));
    }
    for dir in &places.terminal_hosts {
        let sockets = if dir.starts_with(target_dir) {
            dir
        } else {
            &places.terminal_sockets
        };
        if let Some(holder) = check_pty_host_locks(dir, sockets, "target")? {
            return Ok(Some(holder));
        }
    }
    Ok(None)
}

fn is_transient_socket_or_lock(name: &std::ffi::OsStr) -> bool {
    let text = name.to_string_lossy();
    text.ends_with(".lock") || text.ends_with(".sock")
}

fn is_sqlite_sidecar(name: &str) -> bool {
    name.ends_with(".sqlite-wal")
        || name.ends_with(".sqlite-shm")
        || name.ends_with(".db-wal")
        || name.ends_with(".db-shm")
}

fn is_sqlite_backup_name(name: &str) -> bool {
    name.contains(".pre-upgrade-")
}

fn sqlite_sidecar_path(db: &Path, suffix: &str) -> PathBuf {
    let mut os = db.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn is_install_record_file(name: &str) -> bool {
    name.starts_with("mcp-install-v") && name.ends_with(".json")
}

fn has_sqlite_magic(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    f.read_exact(&mut header).is_ok() && &header == b"SQLite format 3\0"
}

fn vacuum_sqlite_readonly(from: &Path, dst_str: &str) -> std::io::Result<()> {
    let conn = rusqlite::Connection::open_with_flags(
        from,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| std::io::Error::other(format!("open sqlite {}: {e}", from.display())))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    conn.execute("VACUUM INTO ?1", rusqlite::params![dst_str])
        .map_err(|e| std::io::Error::other(format!("vacuum into {dst_str}: {e}")))?;
    Ok(())
}

fn vacuum_sqlite_via_staged_wal_copy(from: &Path, to: &Path, dst_str: &str) -> std::io::Result<()> {
    let parent = to
        .parent()
        .ok_or_else(|| std::io::Error::other("staged sqlite destination has no parent"))?;
    let file_name = to
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("db.sqlite");
    let temp_db = parent.join(format!(".wal-recover-{}-{file_name}", std::process::id()));
    let temp_wal = sqlite_sidecar_path(&temp_db, "-wal");
    let temp_shm = sqlite_sidecar_path(&temp_db, "-shm");
    let cleanup = || {
        let _ = fs::remove_file(&temp_db);
        let _ = fs::remove_file(&temp_wal);
        let _ = fs::remove_file(&temp_shm);
    };
    cleanup();
    let result = (|| -> std::io::Result<()> {
        fs::copy(from, &temp_db)?;
        let src_wal = sqlite_sidecar_path(from, "-wal");
        if src_wal.is_file() {
            fs::copy(&src_wal, &temp_wal)?;
        }
        let src_shm = sqlite_sidecar_path(from, "-shm");
        if src_shm.is_file() {
            fs::copy(&src_shm, &temp_shm)?;
        }
        let _ = fs::remove_file(to);
        let conn = rusqlite::Connection::open_with_flags(
            &temp_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| {
            std::io::Error::other(format!("open staged sqlite {}: {e}", temp_db.display()))
        })?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        conn.execute("VACUUM INTO ?1", rusqlite::params![dst_str])
            .map_err(|e| std::io::Error::other(format!("staged vacuum into {dst_str}: {e}")))?;
        Ok(())
    })();
    cleanup();
    result
}

/// Copies a SQLite database transactionally via `VACUUM INTO`, folding any WAL
/// frames into a clean single-file destination without mutating the source.
/// If a legacy crash left an unrecovered `-wal` without `-shm`, recovers a
/// temporary copy inside `staging` without touching `from`. For non-primary
/// backup `.sqlite` files (`*.pre-upgrade-*`) that still fail `VACUUM INTO`,
/// logs a warning and falls back to raw file copy so one corrupt backup cannot
/// abort the whole migration.
fn copy_sqlite_file(from: &Path, to: &Path, is_backup: bool) -> std::io::Result<()> {
    if !has_sqlite_magic(from) {
        fs::copy(from, to)?;
        return Ok(());
    }
    let Some(dst_str) = to.to_str() else {
        return Err(std::io::Error::other(format!(
            "destination SQLite path is not valid UTF-8: {}",
            to.display()
        )));
    };
    // When a `-wal` sidecar exists, stage a writable `(db, -wal, -shm)` copy
    // inside `staging` first so SQLite never mutates `legacy_dir` (e.g. by
    // creating `-shm` during `walIndexRecover`) and recovers crash-left WAL
    // files cleanly even when `legacy_dir` is read-only.
    let result = if sqlite_sidecar_path(from, "-wal").is_file() {
        vacuum_sqlite_via_staged_wal_copy(from, to, dst_str)
    } else {
        vacuum_sqlite_readonly(from, dst_str)
    };
    let Err(final_err) = result else {
        return Ok(());
    };
    let _ = fs::remove_file(to);
    if is_backup {
        log::warn!(
            target: "setup",
            "VACUUM INTO failed for backup SQLite {} ({final_err}); falling back to raw copy",
            from.display()
        );
        fs::copy(from, to)?;
        return Ok(());
    }
    Err(final_err)
}

fn is_volatile_profile_entry(rel_depth: usize, parent_name: Option<&str>, name: &str) -> bool {
    if is_sqlite_sidecar(name) {
        return true;
    }
    if rel_depth == 0 {
        return matches!(
            name,
            "lease-bin"
                | "git-bin"
                | "spawn-budget.v2"
                | "host-load.v1"
                | "host-load.v1.json"
                | "relief.v1.json"
                | "agent-session-state.json"
                | "shell-integration"
                | ".DS_Store"
        );
    }
    if rel_depth == 1 && parent_name == Some("manvi-host") {
        return matches!(name, "host.json" | "serve.log");
    }
    false
}

/// What of an old profile to copy, found before anything is written.
#[derive(Debug, Default)]
struct CopyPlan {
    /// Folders to make, from the top down.
    dirs: Vec<PathBuf>,
    /// Where each file is, its place in the profile and its size.
    files: Vec<(PathBuf, PathBuf, u64)>,
    /// Links whose content is copied: the new profile gets files of its own, so
    /// that nothing written there lands outside it.
    links: Vec<String>,
    /// What cannot be copied.
    left: Vec<String>,
}

impl CopyPlan {
    fn new(from: &Path, wanted: &[String]) -> std::io::Result<Self> {
        let mut plan = Self::default();
        plan.add_folder(from, Path::new(""), wanted, &mut Vec::new())?;
        Ok(plan)
    }

    /// `above` holds the real folders this one is in, by which a link back to
    /// one of them is known.
    fn add_folder(
        &mut self,
        from: &Path,
        place: &Path,
        wanted: &[String],
        above: &mut Vec<PathBuf>,
    ) -> std::io::Result<()> {
        let too_much = |what: &str| Err(std::io::Error::other(format!("profile directory {what}")));
        let depth = above.len();
        if depth > MAX_PROFILE_DEPTH {
            return too_much("is nested too deeply");
        }
        above.push(fs::canonicalize(from)?);
        self.dirs.push(place.to_path_buf());
        let parent_name = place.file_name().and_then(|n| n.to_str());
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if (depth == 0 && !wanted.iter().any(|w| *w == name_str))
                || is_transient_socket_or_lock(&name)
                || is_volatile_profile_entry(depth, parent_name, &name_str)
            {
                continue;
            }
            let place = place.join(&name);
            let shown = place.to_string_lossy().into_owned();
            let mut path = entry.path();
            let mut meta = fs::symlink_metadata(&path)?;
            if meta.is_symlink() {
                // A person made the link, not whoever wrote an approval.
                let approval = APPROVALS.iter().any(|name| place.starts_with(name));
                let real = fs::canonicalize(&path)
                    .ok()
                    .filter(|real| !approval && !above.iter().any(|dir| dir.starts_with(real)));
                let Some((real, there)) =
                    real.and_then(|real| fs::metadata(&real).ok().map(|meta| (real, meta)))
                else {
                    self.left.push(shown);
                    continue;
                };
                self.links.push(shown.clone());
                (path, meta) = (real, there);
            }
            if meta.is_dir() {
                self.add_folder(&path, &place, wanted, above)
                    .map_err(|e| self.about(&place, &path, e))?;
            } else if meta.is_file() {
                self.files.push((path, place, meta.len()));
            } else {
                self.links.retain(|link| *link != shown);
                self.left.push(shown);
            }
            if self.files.len() + self.dirs.len() > MAX_PROFILE_ENTRIES {
                return too_much("has too many files");
            }
        }
        above.pop();
        Ok(())
    }

    /// Names the link when what it points to, at `path`, is the trouble.
    fn about(&self, place: &Path, path: &Path, error: std::io::Error) -> std::io::Error {
        let shown = place.to_string_lossy();
        if !self.links.iter().any(|link| *link == shown) {
            return error;
        }
        let path = path.display();
        std::io::Error::new(error.kind(), format!("{shown}, a link to {path}: {error}"))
    }

    /// The bytes [`Self::copy_to`] writes. SQLite writes a database anew, from a
    /// copy beside it when it has a log; other files cost nothing where the file
    /// system shares blocks between copies.
    fn bytes(&self, beside: &Path) -> u64 {
        self.files
            .iter()
            .map(|(path, place, len)| {
                let shared = copies_share_blocks(path, beside);
                match (is_database(place), shared) {
                    (true, false) if sqlite_sidecar_path(path, "-wal").is_file() => {
                        len.saturating_mul(2)
                    }
                    (false, true) => 0,
                    _ => *len,
                }
            })
            .fold(0, u64::saturating_add)
    }

    fn copy_to(&self, to: &Path) -> std::io::Result<()> {
        for dir in &self.dirs {
            fs::create_dir_all(to.join(dir))?;
        }
        for (path, place, _) in &self.files {
            let target = to.join(place);
            let copied = if is_database(place) {
                let name = place.file_name().unwrap_or_default().to_string_lossy();
                copy_sqlite_file(path, &target, is_sqlite_backup_name(&name))
            } else {
                fs::copy(path, &target).map(drop)
            };
            copied.map_err(|e| self.about(place, path, e))?;
        }
        Ok(())
    }
}

fn is_database(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "sqlite" || e == "db")
}

/// Returns `true` if `pty-host/` contains real persisted receipts or
/// transcripts (as opposed to only sockets, locks, logs, or empty dirs created
/// by a pre-GUI sidecar start).
fn pty_host_has_persisted_state(pty_host_dir: &Path) -> bool {
    for sub in ["receipts", "transcripts"] {
        let dir = pty_host_dir.join(sub);
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if !is_transient_socket_or_lock(&name) && name != ".DS_Store" {
                    return true;
                }
            }
        }
    }
    false
}

/// Who has written to a profile that has no [`MigrationRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfileUse {
    /// At most a hook, an MCP server, a build lease, a daemon or an installer.
    Untouched,
    /// The app: it holds a file nothing else writes.
    ByTheApp,
    Unclear,
}

fn profile_use(dirs: &[&Path]) -> Result<ProfileUse, String> {
    let mut found = ProfileUse::Untouched;
    for dir in dirs {
        for name in entry_names(dir)? {
            if WRITTEN_BY_THE_APP.contains(&name.as_str()) {
                return Ok(ProfileUse::ByTheApp);
            }
            let helper = is_transient_socket_or_lock(name.as_ref())
                || HELPER_ENTRIES.contains(&name.as_str())
                || is_install_record_file(&name)
                || name.starts_with("spawn-budget.")
                || (name == "pty-host" && !pty_host_has_persisted_state(&dir.join(&name)))
                // The locks, and without XDG_RUNTIME_DIR the host's folder too.
                || (name == crate::path_layout::LOCKS
                    && !pty_host_has_persisted_state(&dir.join(&name).join("pty-host")));
            if !helper {
                found = ProfileUse::Unclear;
            }
        }
    }
    Ok(found)
}

/// Exclusive cross-process lock serializing first-run profile migration before
/// single-instance locks exist in `target_dir`.
pub(crate) struct MigrationLock(File);

impl MigrationLock {
    /// Whether a process holds the lock of `profile` now. Creates nothing.
    pub(crate) fn is_held(profile: &Path) -> bool {
        let Some(name) = profile.file_name() else {
            return false;
        };
        let path = profile.with_file_name(format!(".{}.migrate.lock", name.to_string_lossy()));
        File::open(path)
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(fs::TryLockError::WouldBlock)))
    }

    /// The lock of the profile folder `profile`, for work inside it that must
    /// not run while the folder itself is being migrated.
    pub(crate) fn for_profile(profile: &Path, wait: std::time::Duration) -> Result<Self, String> {
        let (Some(parent), Some(name)) = (profile.parent(), profile.file_name()) else {
            return Err(format!("{} is not a profile folder", profile.display()));
        };
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        let target_name = name.to_string_lossy();
        let lock_path = parent.join(format!(".{target_name}.migrate.lock"));
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("cannot open {}: {e}", lock_path.display()))?;
        let deadline = std::time::Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => {
                    return Err(format!(
                        "profile migration lock {} is busy: {e}",
                        lock_path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for MigrationLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// When an entry at the top of an old GitPulse profile may be brought over.
/// Never into a profile the app has used: an entry missing there may be one the
/// person removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Carry {
    /// Never, and not worth a word: locks, sockets, build leases, live hosts and
    /// what is rebuilt on every start. `workbench.sqlite` and its companions are
    /// here because the board has a step of its own
    /// (`workbench::board_adoption`), which reads the old folder itself.
    Never,
    /// Only when the app has certainly not used the new profile. Approvals: one
    /// given later must come from a person. And helpers of the old build.
    Untouched,
    /// Also when the person was asked and wants it.
    Asked,
}

fn carry(name: &str) -> Carry {
    if is_transient_socket_or_lock(name.as_ref())
        || is_volatile_profile_entry(0, None, name)
        || name.starts_with("workbench.sqlite")
        || name.starts_with("spawn-budget.")
        || name.starts_with("host-load")
        || matches!(name, "pty-host" | crate::sysload::lease::DIR_NAME)
    {
        Carry::Never
    } else if matches!(name, "bin" | "manvi-host" | "hygiene")
        || APPROVALS.contains(&name)
        || is_install_record_file(name)
    {
        Carry::Untouched
    } else {
        Carry::Asked
    }
}

const APPROVALS: &[&str] = &["repository-trust-v1", "worktree-hook-approvals-v1"];

/// Where the approvals a move brings wait in the new profile until it is done.
/// Nothing reads them there, so going on without the old profile after an
/// interrupted move leaves none of them in force.
const APPROVALS_WAITING: &str = "profile-migration.approvals";

/// Puts the approvals of a move that is done in their place. Those Waylode has
/// got in the meantime stay, and the old ones are named as left behind. The
/// caller holds the migration lock.
fn place_approvals(
    target: &Path,
    state: &Path,
    reached: &dyn Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    let waiting = target.join(APPROVALS_WAITING);
    for name in entry_names(&waiting)? {
        reached(&name)?;
        if [target, state]
            .iter()
            .any(|dir| fs::symlink_metadata(dir.join(&name)).is_ok())
        {
            if let Some(mut record) = MigrationRecord::read(target)? {
                if !record.left.contains(&name) {
                    record.left.push(name);
                }
                record.told = false;
                record.write(target)?;
            }
            continue;
        }
        fs::rename(waiting.join(&name), target.join(&name))
            .map_err(|e| format!("cannot move {name} to {}: {e}", target.display()))?;
    }
    remove_waiting_approvals(target)
}

fn remove_waiting_approvals(target: &Path) -> Result<(), String> {
    let waiting = target.join(APPROVALS_WAITING);
    match fs::remove_dir_all(&waiting) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("cannot remove {}: {e}", waiting.display()))
        }
        _ => Ok(()),
    }
}

/// Files only the desktop app writes.
const WRITTEN_BY_THE_APP: &[&str] = &[
    "agent-session-state.json",
    "host-load-trace.v1",
    "host-load-trace.prev.v1",
    "desktop_tray_boot.json",
];

/// What the hook, the MCP server, build leases and the daemon write without the
/// app. The channel folders are here because a server makes an empty board; the
/// board decides for itself what happens to it.
const HELPER_ENTRIES: &[&str] = &[
    crate::path_layout::CHANNEL_LABS,
    crate::path_layout::CHANNEL_OSS,
    ".DS_Store",
    "agent-mailbox",
    "agy-workspaces",
    "bin",
    "git-bin",
    "host-load.v1",
    "host-load.v1.json",
    "lease-bin",
    crate::sysload::lease::DIR_NAME,
    "pr-coordinator",
    "preflight-coordinator",
    "relief.v1.json",
    "wayloded",
];

const MIGRATION_RECORD: &str = "profile-migration.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MigrationState {
    /// The copy is complete and its entries are being moved in.
    Moving,
    Done,
    /// The person chose to go on without the old profile.
    Skipped,
}

/// Whether the question of the old profile is settled. Written into the new
/// profile last; while it is missing, or says `Moving`, the question is open.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MigrationRecord {
    state: MigrationState,
    from: PathBuf,
    /// The new profile was untouched when the move began.
    #[serde(default)]
    untouched: bool,
    /// What stayed in the old folder that the person may miss.
    #[serde(default)]
    left: Vec<String>,
    /// Links in the old folder whose content was copied.
    #[serde(default)]
    links: Vec<String>,
    #[serde(default)]
    told: bool,
}

impl MigrationRecord {
    /// A record that cannot be understood settles the question: bringing old
    /// data into a profile in use is worse than leaving it where it is.
    fn read(target: &Path) -> Result<Option<Self>, String> {
        let path = target.join(MIGRATION_RECORD);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).unwrap_or(Self {
                state: MigrationState::Done,
                from: PathBuf::new(),
                untouched: false,
                left: Vec::new(),
                links: Vec::new(),
                told: true,
            }))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    fn settled(target: &Path) -> Result<bool, String> {
        Ok(Self::read(target)?.is_some_and(|record| record.state != MigrationState::Moving))
    }

    fn write(&self, target: &Path) -> Result<(), String> {
        let path = target.join(MIGRATION_RECORD);
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        fs::create_dir_all(target)
            .and_then(|()| devmap_query::write_atomic(&path, &bytes))
            .map(drop)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// The names at the top of `dir`, none when it does not exist.
fn entry_names(dir: &Path) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("cannot read {}: {e}", dir.display());
    match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => entries
            .map_err(failed)?
            .map(|entry| {
                Ok(entry
                    .map_err(failed)?
                    .file_name()
                    .to_string_lossy()
                    .into_owned())
            })
            .collect(),
    }
}

/// Refuses before anything is copied when a disk cannot hold it, the board
/// included, which is copied next and on Linux may go to another volume.
fn check_profile_room(
    legacy: &Path,
    target: &Path,
    state_dir: &Path,
    plan: &CopyPlan,
) -> Result<(), String> {
    let beside = target.parent().unwrap_or(target);
    let profile = plan.bytes(beside);
    let board = crate::workbench::board_adoption::room_for(legacy, state_dir);
    let board_disk = state_dir
        .ancestors()
        .find(|dir| dir.is_dir())
        .unwrap_or(state_dir);
    let needs = if volume(beside) == volume(board_disk) {
        vec![(beside, profile.saturating_add(board))]
    } else {
        vec![(beside, profile), (board_disk, board)]
    };
    for (dir, needed) in needs {
        if let Some(free) = crate::sysload::free_bytes(dir).value() {
            if free < needed {
                let links = match plan.links.as_slice() {
                    [] => String::new(),
                    links => format!(
                        " (it copies what these links point to: {})",
                        links.join(", ")
                    ),
                };
                return Err(format!(
                    "it needs {} MB of free disk space for {} and {} MB are free{links}",
                    needed.div_ceil(1_000_000),
                    dir.display(),
                    free / 1_000_000
                ));
            }
        }
    }
    Ok(())
}

/// The volume `path` is on. `None` on Windows, where the whole profile is in
/// one folder.
fn volume(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        fs::metadata(path).ok().map(|meta| meta.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Whether `fs::copy` from `from` into `to` clones instead of writing the bytes
/// again: it does on APFS, inside one volume.
fn copies_share_blocks(from: &Path, to: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(path) = std::ffi::CString::new(to.as_os_str().as_bytes()) else {
            return false;
        };
        let mut info = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: a NUL-terminated path and an owned buffer of the type
        // `statfs` fills; zeroed, it is valid whatever the call wrote.
        let (failed, info) = unsafe {
            (
                libc::statfs(path.as_ptr(), info.as_mut_ptr()),
                info.assume_init(),
            )
        };
        let kind: Vec<u8> = info.f_fstypename.iter().map(|c| *c as u8).collect();
        failed == 0
            && kind.starts_with(b"apfs\0")
            && volume(from).is_some()
            && volume(from) == volume(to)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (from, to);
        false
    }
}

/// Brings the old profile `legacy_dir` (`GitPulse/`) into `target_dir`
/// (`Waylode/`), once: [`MigrationRecord`] says whether that was settled,
/// [`ProfileUse`] whether it still may be done, and [`Carry`] which entries come
/// over. An entry the new profile has is never overwritten or merged, and the
/// old folder is only read.
///
/// Everything is copied into a staging folder beside `target_dir` first, so a
/// copy that fails leaves the new profile as it was; then entry by entry moved
/// in under the record that a move is going on, which the next start finishes.
///
/// `state_dir` is `target_dir` except on Linux. `bring` is the person's answer
/// to [`ProfileMigrationOutcome::NeedsAnswer`]. `take_back_decline` runs before
/// the last record: a person who went on without the old profile, on a start that
/// then crashed, has the task board brought over after all. `reached` runs before each
/// entry is moved in and before the last record, where a test stops it.
fn migrate_profile_with(
    legacy_dir: &Path,
    target_dir: &Path,
    state_dir: &Path,
    bring: Option<bool>,
    take_back_decline: &dyn Fn() -> Result<(), String>,
    reached: &dyn Fn(&str) -> Result<(), String>,
) -> Result<ProfileMigrationOutcome, String> {
    if legacy_dir == target_dir || !legacy_dir.is_dir() {
        return Ok(ProfileMigrationOutcome::NothingToMigrate);
    }
    let waiting = target_dir.join(APPROVALS_WAITING);
    if MigrationRecord::settled(target_dir)? && !waiting.exists() {
        return Ok(ProfileMigrationOutcome::TargetAlreadyExists);
    }
    let (Some(parent), Some(name)) = (target_dir.parent(), target_dir.file_name()) else {
        return Err(format!("{} is not a profile folder", target_dir.display()));
    };
    let _migration_lock = MigrationLock::for_profile(target_dir, MIGRATION_LOCK_WAIT)?;
    // The move is done whatever becomes of its approvals: without them Waylode
    // asks again, and the next start tries once more.
    let finish = || {
        if let Err(error) = place_approvals(target_dir, state_dir, reached) {
            log::warn!(target: "setup", "approvals of the old profile are not in place: {error}");
        }
    };
    if MigrationRecord::settled(target_dir)? {
        finish();
        return Ok(ProfileMigrationOutcome::TargetAlreadyExists);
    }

    let interrupted = MigrationRecord::read(target_dir)?;
    let entries = entry_names(legacy_dir)?;
    let has = |name: &str| {
        [target_dir, state_dir]
            .iter()
            .any(|dir| fs::symlink_metadata(dir.join(name)).is_ok())
    };
    let used = match &interrupted {
        Some(record) if record.untouched => ProfileUse::Untouched,
        Some(_) => ProfileUse::Unclear,
        None => profile_use(&[target_dir, state_dir])?,
    };
    let bring = match used {
        ProfileUse::Untouched => true,
        ProfileUse::ByTheApp => false,
        ProfileUse::Unclear if interrupted.is_some() => true,
        ProfileUse::Unclear => match bring {
            Some(answer) => answer,
            None if entries.iter().any(|n| carry(n) == Carry::Asked && !has(n)) => {
                return Ok(ProfileMigrationOutcome::NeedsAnswer);
            }
            None => false,
        },
    };
    let wanted: Vec<String> = entries
        .iter()
        .filter(|name| {
            bring
                && !has(name)
                && match carry(name) {
                    Carry::Never => false,
                    Carry::Untouched => used == ProfileUse::Untouched,
                    Carry::Asked => true,
                }
        })
        .cloned()
        .collect();
    let mut record = interrupted.unwrap_or_else(|| {
        let missed = |name: &&String| {
            !wanted.contains(name)
                && (carry(name) == Carry::Asked || APPROVALS.contains(&name.as_str()))
        };
        let mut left: Vec<String> = entries.iter().filter(missed).cloned().collect();
        left.sort();
        MigrationRecord {
            state: MigrationState::Moving,
            from: legacy_dir.to_path_buf(),
            untouched: used == ProfileUse::Untouched,
            left,
            links: Vec::new(),
            told: false,
        }
    });
    // Approvals there before the move is done are Waylode's own.
    let own = |name: &&String| {
        APPROVALS.contains(&name.as_str()) && has(name) && !record.left.contains(name)
    };
    let own: Vec<String> = entries.iter().filter(own).cloned().collect();
    record.left.extend(own);
    if !bring {
        take_back_decline()?;
        record.state = MigrationState::Done;
        record.write(target_dir)?;
        return Ok(ProfileMigrationOutcome::TargetAlreadyExists);
    }

    // Defense in depth: never move entries into a profile a live Waylode
    // single-instance owner, `wayloded`, or `waylode-ptyd` daemon is using.
    if let Some(holder) = check_target_locks(target_dir)? {
        return Ok(ProfileMigrationOutcome::BlockedByLiveProcess(holder));
    }
    if let Some(holder) = check_legacy_locks(legacy_dir)? {
        return Ok(ProfileMigrationOutcome::BlockedByLiveProcess(holder));
    }

    // Staging folders of interrupted runs.
    let staging_name = format!("{}.migrating", name.to_string_lossy());
    for left in entry_names(parent)? {
        if left.starts_with(&staging_name) {
            let _ = fs::remove_dir_all(parent.join(left));
        }
    }
    let staging = parent.join(format!("{staging_name}.{}", std::process::id()));
    let planned = CopyPlan::new(legacy_dir, &wanted).map_err(|e| e.to_string());
    let moved = planned
        .and_then(|plan| {
            check_profile_room(legacy_dir, target_dir, state_dir, &plan)?;
            plan.copy_to(&staging).map_err(|e| e.to_string())?;
            Ok(plan)
        })
        .and_then(|plan| {
            record.left.extend(plan.left);
            record.links.extend(plan.links);
            record.write(target_dir)?;
            remove_waiting_approvals(target_dir)?;
            for entry in entry_names(&staging)? {
                reached(&entry)?;
                let approvals = APPROVALS.contains(&entry.as_str());
                let dest = if approvals {
                    fs::create_dir_all(&waiting)
                        .map_err(|e| format!("cannot make {}: {e}", waiting.display()))?;
                    waiting.join(&entry)
                } else {
                    target_dir.join(&entry)
                };
                if fs::symlink_metadata(&dest).is_ok() {
                    // A helper process made it meanwhile: it stays.
                    record.left.push(entry);
                    continue;
                }
                fs::rename(staging.join(&entry), &dest)
                    .map_err(|e| format!("cannot move {entry} to {}: {e}", dest.display()))?;
            }
            take_back_decline()?;
            reached(MIGRATION_RECORD)?;
            record.state = MigrationState::Done;
            for names in [&mut record.left, &mut record.links] {
                names.sort();
                names.dedup();
            }
            record.write(target_dir)?;
            finish();
            Ok(plan.files.len())
        });
    let _ = fs::remove_dir_all(&staging);
    moved
        .map(|files| ProfileMigrationOutcome::Copied { files })
        .map_err(|e| {
            format!(
                "cannot bring {} over to {}: {e}",
                legacy_dir.display(),
                target_dir.display()
            )
        })
}

/// Records that the person goes on without the old profile. It stays where it
/// is, and is not asked about again.
fn skip_profile_migration(legacy_dir: &Path, target_dir: &Path) -> Result<(), String> {
    let _lock = MigrationLock::for_profile(target_dir, MIGRATION_LOCK_WAIT)?;
    remove_waiting_approvals(target_dir)?;
    MigrationRecord {
        state: MigrationState::Skipped,
        from: legacy_dir.to_path_buf(),
        untouched: false,
        left: Vec::new(),
        links: Vec::new(),
        told: true,
    }
    .write(target_dir)
}

/// What stayed in the old folder, once: asked again, it is `None`.
pub fn take_migration_notice(target_dir: &Path) -> Option<String> {
    let mut record = MigrationRecord::read(target_dir).ok().flatten()?;
    if record.state != MigrationState::Done
        || record.told
        || (record.left.is_empty() && record.links.is_empty())
    {
        return None;
    }
    record.told = true;
    if let Err(error) = record.write(target_dir) {
        log::warn!(target: "setup", "the notice about the old profile will be repeated: {error}");
    }
    let mut said = vec![format!(
        "Your old GitPulse folder was not changed:\n\n{}",
        record.from.display()
    )];
    if !record.left.is_empty() {
        said.push(format!(
            "These were left there, and Waylode keeps what it has:\n\n{}",
            record.left.join(", ")
        ));
    }
    if record
        .left
        .iter()
        .any(|name| APPROVALS.iter().any(|a| Path::new(name).starts_with(a)))
    {
        said.push("You'll be asked to approve your repositories again.".into());
    }
    if !record.links.is_empty() {
        said.push(format!(
            "These were links to files kept elsewhere. Waylode has copies of its own now, so \
             changes on one side no longer show on the other:\n\n{}",
            record.links.join(", ")
        ));
    }
    if !record.left.is_empty() {
        said.push(format!(
            "To use the old ones instead, quit Waylode, move {} to another folder, and open \
             Waylode again.",
            target_dir.display()
        ));
    }
    Some(said.join("\n\n"))
}

/// Unbundled binaries (`cargo run`, `tauri dev`, tests) and other bundle
/// identifiers must never migrate the user's real `GitPulse` folder.
fn may_migrate_profile(own_identifier: Option<&str>) -> bool {
    own_identifier == Some(crate::desktop::identity_migration::SHIPPED_IDENTIFIER)
}

/// Resolves the running binary's bundle identifier for migration gating.
/// On macOS, unbundled binaries (`cargo run`, `tauri dev`, tests) report `None`
/// from `NSBundle::mainBundle().bundleIdentifier()`.
pub fn current_bundle_identifier(config_identifier: Option<&str>) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let _ = config_identifier;
        objc2_foundation::NSBundle::mainBundle()
            .bundleIdentifier()
            .map(|identifier| identifier.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        config_identifier.map(str::to_owned)
    }
}

/// Migrates, and asks what to do when that could not finish. `Err` ends the
/// start: Waylode never opens an empty profile because the old one could not be
/// read, unless the person chose that. `setting` is [`GITPULSE_PROFILE_ENV`];
/// `settle_board` is told whether the task board may come over.
fn settle_profile(
    dirs: [&Path; 3],
    setting: Option<&str>,
    settle_board: &dyn Fn(bool) -> Result<(), String>,
    mut ask: impl FnMut(&MigrationProblem) -> MigrationAnswer,
) -> Result<(), String> {
    let [legacy, target, state] = dirs;
    // The board first: stopped in between, the next start asks again, and the
    // tasks do not come over against the answer.
    let skip = || {
        settle_board(false)?;
        skip_profile_migration(legacy, target)
    };
    if setting == Some("keep") && legacy.is_dir() && !MigrationRecord::settled(target)? {
        return skip();
    }
    let mut bring = (setting == Some("bring")).then_some(true);
    loop {
        let outcome = migrate_profile_with(
            legacy,
            target,
            state,
            bring,
            &|| settle_board(true),
            &|_| Ok(()),
        );
        let problem = match outcome {
            Ok(ProfileMigrationOutcome::BlockedByLiveProcess(reason)) => {
                MigrationProblem::Blocked(reason)
            }
            Ok(ProfileMigrationOutcome::NeedsAnswer) => {
                MigrationProblem::Unclear(target.to_path_buf())
            }
            Err(reason) => MigrationProblem::Failed(reason),
            Ok(outcome) => {
                if let ProfileMigrationOutcome::Copied { files } = outcome {
                    invalidate_cache();
                    log::info!(target: "setup", "brought {files} files over from the GitPulse profile");
                }
                return Ok(());
            }
        };
        log::warn!(target: "setup", "the GitPulse profile was not brought over: {problem:?}");
        match (ask(&problem), &problem) {
            (MigrationAnswer::Retry, _) => {}
            (MigrationAnswer::BringOver, _) => bring = Some(true),
            (MigrationAnswer::Keep, MigrationProblem::Unclear(_)) => bring = Some(false),
            (MigrationAnswer::Keep, _) => return skip(),
            (MigrationAnswer::Quit, MigrationProblem::Unclear(_)) => {
                return Err(format!(
                    "There is a GitPulse profile in {} and it is not clear whether the Waylode \
                     profile in {} is in use. Nothing was changed. Open Waylode and choose, or \
                     start it once with {GITPULSE_PROFILE_ENV}=bring or {GITPULSE_PROFILE_ENV}=keep",
                    legacy.display(),
                    target.display()
                ));
            }
            (
                MigrationAnswer::Quit,
                MigrationProblem::Blocked(reason) | MigrationProblem::Failed(reason),
            ) => {
                return Err(format!(
                    "{reason}. To go on without the old GitPulse profile, choose that when Waylode \
                     opens, or start it once with {GITPULSE_PROFILE_ENV}=keep; the old folder \
                     stays as it is"
                ));
            }
        }
    }
}

/// First-run profile migration on startup after single-instance ownership is
/// established and before locks or SQLite stores open in `Waylode/`.
///
/// Only the shipped bundle identifier migrates. `Err(reason)` when the question
/// of the old profile is still open: the caller must stop rather than open an
/// empty profile.
pub fn migrate_profile_dir(
    config_identifier: Option<&str>,
    ask: impl FnMut(&MigrationProblem) -> MigrationAnswer,
) -> Result<(), String> {
    if crate::path_layout::any_override_active()
        || !may_migrate_profile(current_bundle_identifier(config_identifier).as_deref())
    {
        return Ok(());
    }
    let (Some(legacy), Some(target), Some(state)) = (
        legacy_config_dir(),
        crate::path_layout::config_dir(),
        crate::path_layout::state_dir(),
    ) else {
        return Ok(());
    };
    settle_profile(
        [&legacy, &target, &state],
        std::env::var(GITPULSE_PROFILE_ENV).ok().as_deref(),
        &crate::workbench::board_adoption::settle_gitpulse_board,
        ask,
    )
}

#[cfg(test)]
#[path = "tool_config/profile_migration_tests.rs"]
mod profile_migration_tests;

fn explicit_config_path(var_name: &str) -> Option<Result<PathBuf, String>> {
    match std::env::var(var_name) {
        Ok(explicit) if explicit.is_empty() => Some(Err(format!("{var_name} is set but empty"))),
        Ok(explicit) => Some(Ok(PathBuf::from(explicit))),
        Err(std::env::VarError::NotPresent) => None,
        Err(err) => Some(Err(format!("{var_name} is not valid UTF-8: {err}"))),
    }
}

pub fn config_path() -> Result<PathBuf, String> {
    if let Some(result) = explicit_config_path(TOOL_CONFIG_ENV) {
        return result;
    }
    if let Some(result) = explicit_config_path(LEGACY_TOOL_CONFIG_ENV) {
        return result;
    }
    let dir = crate::path_layout::config_dir().ok_or_else(|| {
        "cannot resolve platform config directory (HOME / APPDATA / XDG_CONFIG_HOME unset)"
            .to_string()
    })?;
    Ok(dir.join("tools.json"))
}

fn parse_config(text: &str) -> Result<ToolConfig, String> {
    let raw: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("tools.json is not valid JSON: {e}"))?;
    if let Some(version_val) = raw.get("version") {
        let version = version_val
            .as_u64()
            .ok_or_else(|| "tools.json version must be a positive integer".to_string())?;
        if version == 0 || version > u64::from(CONFIG_VERSION) {
            return Err(format!(
                "unsupported tools.json version {version} (this build speaks {CONFIG_VERSION})"
            ));
        }
    }
    let cfg: ToolConfig =
        serde_json::from_value(raw).map_err(|e| format!("tools.json is not valid JSON: {e}"))?;
    if cfg.version == 0 || cfg.version > CONFIG_VERSION {
        return Err(format!(
            "unsupported tools.json version {} (this build speaks {CONFIG_VERSION})",
            cfg.version
        ));
    }
    Ok(cfg)
}

/// The saved config, or the default when there is no file. A file that may be
/// there but cannot be reached is an error, not the default: it may hold a
/// limit somebody set.
fn read_disk(path: &Path) -> Result<ToolConfig, String> {
    use std::io::ErrorKind;
    match fs::metadata(path) {
        Ok(meta) if !meta.is_file() => return Ok(ToolConfig::default()),
        Ok(_) => {}
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(ToolConfig::default());
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_config(&text)
}

/// `cfg` with the organization policy's locks in force. A policy that was
/// refused, or a locked value that cannot be applied, is an error, not "nothing
/// locked".
fn with_enterprise_locks(mut cfg: ToolConfig) -> Result<ToolConfig, String> {
    let locks = policy_locks::active();
    if let Some(why) = locks.blocked() {
        return Err(why);
    }
    locks.apply(&mut cfg);
    let overlay = locks.overlay();
    if overlay.is_empty() {
        return Ok(cfg);
    }
    edit_as_json(&cfg, |fields| {
        crate::enterprise_policy::merge_json_overlay(fields, overlay);
    })
    .map_err(|e| format!("the enterprise policy's locked_tool_config cannot be applied: {e}"))
}

fn edit_as_json(
    cfg: &ToolConfig,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<ToolConfig, String> {
    let mut value = serde_json::to_value(cfg).map_err(|e| e.to_string())?;
    if let Some(fields) = value.as_object_mut() {
        edit(fields);
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// `own`, the person's settings, with the organization policy's locks in force,
/// for readers that need an answer also while the policy cannot be applied.
fn under_policy(own: ToolConfig) -> ToolConfig {
    with_enterprise_locks(own.clone()).unwrap_or_else(|_| while_policy_unknown(own))
}

/// The settings while the policy cannot be applied: the safe defaults, never
/// looser than what the person chose, and the locks that could be read.
fn while_policy_unknown(own: ToolConfig) -> ToolConfig {
    let mut cfg = ToolConfig {
        agent_launch: StoredAgentLaunch {
            command_deny_rules: own.agent_launch.command_deny_rules.clone(),
            command_gate_fail_closed: own.agent_launch.command_gate_fail_closed,
            ..StoredAgentLaunch::default()
        },
        ..ToolConfig::default()
    };
    policy_locks::active().apply_unknown(&mut cfg, &own);
    cfg
}

/// [`load`], with a `tools.json` that cannot be read counting as the defaults,
/// still under the organization policy's locks; it is an error only when those
/// cannot be applied.
fn load_over_defaults() -> Result<ToolConfig, String> {
    load().or_else(|_| with_enterprise_locks(ToolConfig::default()))
}

/// [`load`], or the defaults when the file cannot be read. Settings the
/// organization policy locks hold either way: breaking `tools.json` must not be
/// a way around them.
pub fn load_or_default() -> ToolConfig {
    load_over_defaults().unwrap_or_else(|_| under_policy(load_own().unwrap_or_default()))
}

/// A tool family a person can switch off in the `mcp` block of `tools.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpFamily {
    Devmap,
    Terminal,
    Worktrees,
    Browser,
    Tasks,
    Insights,
    Awake,
    Delegation,
}

impl McpFamily {
    /// The key in the `mcp` block.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Devmap => "devmap",
            Self::Terminal => "terminal",
            Self::Worktrees => "worktrees",
            Self::Browser => "browser",
            Self::Tasks => "tasks",
            Self::Insights => "insights",
            Self::Awake => "awake",
            Self::Delegation => "delegation",
        }
    }

    fn allowed(self, mcp: &McpFamilySettings) -> bool {
        match self {
            Self::Devmap => mcp.devmap,
            Self::Terminal => mcp.terminal,
            Self::Worktrees => mcp.worktrees,
            Self::Browser => mcp.browser,
            Self::Tasks => mcp.tasks,
            Self::Insights => mcp.insights,
            Self::Awake => mcp.awake,
            Self::Delegation => mcp.delegation,
        }
    }

    /// Whether the family is on when the `mcp` block does not name it.
    fn on_by_default(self) -> bool {
        self.allowed(&McpFamilySettings::default())
    }
}

/// How a tool or resource facet answers to the `mcp` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpGate {
    /// Refused when ANY of these families is off: a tool that does the work
    /// of two families (it starts a terminal in a new worktree) needs both.
    Families(&'static [McpFamily]),
    /// Never gated, with the reason. Every entry is deliberate; the contract
    /// test in `mcp/mod.rs` fails for a tool that is in neither list.
    Ungated(&'static str),
}

use McpFamily::{Awake, Browser, Delegation, Devmap, Insights, Tasks, Terminal, Worktrees};

/// Tools by exact name, beyond the prefixes `mcp_tool_gate` matches.
const TOOL_FAMILIES: &[(&str, &[McpFamily])] = &[
    ("waylode_land_proposals", &[Worktrees]),
    ("waylode_resolve_conflicts", &[Worktrees]),
    ("waylode_checkpoint_restore", &[Worktrees]),
    ("waylode_turn_checkpoints", &[Worktrees]),
    ("waylode_stack_restack", &[Worktrees]),
    ("waylode_stack_info", &[Worktrees]),
    ("waylode_claim_transfer", &[Worktrees]),
    ("waylode_kickoff_agent", &[Terminal, Worktrees]),
    ("waylode_session_teardown", &[Terminal, Worktrees]),
    // A delegated thread is an agent of its own in a worktree made for it.
    (
        "waylode_thread_delegate",
        &[Terminal, Worktrees, Delegation],
    ),
    ("waylode_thread_status", &[Terminal, Worktrees, Delegation]),
    ("waylode_thread_wait", &[Terminal, Worktrees, Delegation]),
    ("waylode_thread_message", &[Terminal, Worktrees, Delegation]),
    ("waylode_thread_stop", &[Terminal, Worktrees, Delegation]),
    ("waylode_add_task", &[Tasks]),
    ("waylode_import_tasks", &[Tasks]),
    ("waylode_list_tasks", &[Tasks]),
    ("waylode_get_task", &[Tasks]),
    ("waylode_set_task_symbols", &[Tasks]),
    ("waylode_complete_task", &[Tasks]),
    ("waylode_delete_task", &[Tasks]),
    ("waylode_merge_tasks", &[Tasks]),
    ("waylode_task_view", &[Tasks]),
    ("waylode_insights", &[Insights]),
    ("waylode_launch_preflight", &[Insights]),
    ("waylode_plan_wave_batch", &[Insights]),
    ("waylode_active_changes", &[Insights]),
    ("waylode_collision_risk", &[Insights]),
    ("waylode_merge_conflicts", &[Insights]),
    ("waylode_change_context", &[Insights]),
    ("waylode_provenance", &[Insights]),
    ("waylode_ledger_events", &[Insights]),
    ("waylode_campaign_audit", &[Insights]),
    ("waylode_campaign_list", &[Insights]),
    ("waylode_campaign_status", &[Insights]),
    ("waylode_campaign_create", &[Tasks]),
    ("waylode_campaign_cancel", &[Tasks]),
    ("waylode_landed", &[Insights]),
    ("waylode_pr_list", &[Insights]),
    ("waylode_pr_view", &[Insights]),
    ("waylode_pr_checks", &[Insights]),
    ("waylode_pr_preflight", &[Insights]),
    ("waylode_pr_order", &[Insights]),
    ("waylode_merge_queue_plan", &[Insights]),
    ("waylode_land_queue_status", &[Insights]),
    ("waylode_pr_triage", &[Insights]),
    ("waylode_pr_list_refs", &[Insights]),
    ("waylode_pr_cluster", &[Insights]),
    ("waylode_pr_plan_dry_run", &[Insights]),
    ("waylode_pr_create", &[Worktrees]),
    ("waylode_pr_review", &[Worktrees]),
    ("waylode_pr_merge", &[Worktrees]),
    ("waylode_pr_sync", &[Worktrees]),
    ("waylode_pr_execute_plan", &[Worktrees]),
    ("waylode_awake_session", &[Awake]),
];

/// Tools no family covers, each with why.
const UNGATED_TOOLS: &[(&str, &str)] = &[
    (
        "waylode_status",
        "reports what is switched off, so an agent can see why a call was refused",
    ),
    (
        "waylode_host_load",
        "host protection: an agent must always be able to see memory pressure",
    ),
    (
        "waylode_awake_status",
        "host-wide Keep Awake state, like waylode_host_load: no repository capability to switch off",
    ),
    (
        "waylode_sessions",
        "the session registry every agent coordinates through",
    ),
    (
        "waylode_agent_register",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_deregister",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_send",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_inbox",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_wait",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_peek",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_peers",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_handoff",
        "agent-to-agent messaging: it records a handoff, it starts nothing",
    ),
    (
        "waylode_agent_result",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_agent_status",
        "agent-to-agent messaging, not a repository capability",
    ),
    (
        "waylode_inbox_post",
        "the attention inbox, not a repository capability",
    ),
    (
        "waylode_inbox_read",
        "the attention inbox, not a repository capability",
    ),
    (
        "waylode_inbox_answer",
        "the attention inbox, not a repository capability",
    ),
    (
        "waylode_inbox_withdraw",
        "the attention inbox, not a repository capability",
    ),
];

/// The gate for `tool_name`, or None for a name nobody has classified (a new
/// tool: the contract test fails until it is added to a list above).
pub fn mcp_tool_gate(tool_name: &str) -> Option<McpGate> {
    const DEVMAP: &[McpFamily] = &[Devmap];
    const TERMINAL: &[McpFamily] = &[Terminal];
    const WORKTREES: &[McpFamily] = &[Worktrees];
    const BROWSER: &[McpFamily] = &[Browser];
    if tool_name.starts_with("waylode_codeintel_") || tool_name.starts_with("devmap_") {
        return Some(McpGate::Families(DEVMAP));
    }
    if tool_name.starts_with("waylode_terminal_") {
        return Some(McpGate::Families(TERMINAL));
    }
    if tool_name.starts_with("waylode_worktree_") || tool_name.starts_with("waylode_best_of_n_") {
        return Some(McpGate::Families(WORKTREES));
    }
    if tool_name.starts_with("waylode_browser_") {
        return Some(McpGate::Families(BROWSER));
    }
    if let Some((_, families)) = TOOL_FAMILIES.iter().find(|(name, _)| *name == tool_name) {
        return Some(McpGate::Families(families));
    }
    UNGATED_TOOLS
        .iter()
        .find(|(name, _)| *name == tool_name)
        .map(|(_, why)| McpGate::Ungated(why))
}

/// Names of the tools that are deliberately ungated, for the contract test.
pub fn mcp_ungated_tool_names() -> impl Iterator<Item = &'static str> {
    UNGATED_TOOLS.iter().map(|(name, _)| *name)
}

/// The gate for a resource facet (`waylode://<facet>{+repo_path}`). A facet
/// answers to the family whose tool serves the same document.
pub fn mcp_resource_gate(facet: &str) -> Option<McpGate> {
    const INSIGHTS: &[McpFamily] = &[Insights];
    const TASKS: &[McpFamily] = &[Tasks];
    const DEVMAP: &[McpFamily] = &[Devmap];
    const WORKTREES: &[McpFamily] = &[Worktrees];
    match facet {
        "insights" | "collisions" | "elsewhere" | "changes" | "context" | "ledger" | "campaign" => {
            Some(McpGate::Families(INSIGHTS))
        }
        "tasks" => Some(McpGate::Families(TASKS)),
        "codeintel" | "blast" => Some(McpGate::Families(DEVMAP)),
        "radar" => Some(McpGate::Families(WORKTREES)),
        "status" => Some(McpGate::Ungated("the same document as waylode_status")),
        "peers" | "threads" | "handoffs" => Some(McpGate::Ungated(
            "agent-to-agent messaging, not a repository capability",
        )),
        _ => None,
    }
}

/// The family that refuses `gate` under `mcp`, if any.
fn mcp_gate_refusal(gate: McpGate, mcp: &McpFamilySettings) -> Option<McpFamily> {
    match gate {
        McpGate::Families(families) => families.iter().copied().find(|f| !f.allowed(mcp)),
        McpGate::Ungated(_) => None,
    }
}

fn refusal_message(what: &str, name: &str, family: McpFamily) -> String {
    let key = family.key();
    if policy_locks::active().is_locked(&format!("mcp.{key}")) {
        return format!(
            "MCP {what} '{name}' is turned off: your organization's policy disables the '{key}' tool family. Only an administrator can change it."
        );
    }
    if family.on_by_default() {
        format!(
            "MCP {what} '{name}' is turned off: the '{key}' tool family is disabled by \"mcp\": {{\"{key}\": false}} in tools.json. Set it to true to allow it."
        )
    } else {
        format!(
            "MCP {what} '{name}' is turned off: the '{key}' tool family is off until it is enabled. Set \"mcp\": {{\"{key}\": true}} in tools.json to allow it."
        )
    }
}

/// Why an MCP tool call is refused because a family it needs is turned off in
/// the `mcp` block of `tools.json`, or `None` when the call may proceed. A
/// config that cannot be read counts as the defaults: the families that start
/// on stay on, and one that starts off (`awake`) stays refused. While an
/// enterprise policy cannot be applied, every gated tool is refused.
pub fn mcp_tool_refusal(tool_name: &str) -> Option<String> {
    let gate = mcp_tool_gate(tool_name)?;
    match load_over_defaults() {
        Ok(cfg) => mcp_gate_refusal(gate, &cfg.mcp)
            .map(|family| refusal_message("tool", tool_name, family)),
        Err(why) => policy_refusal("tool", tool_name, gate, &why),
    }
}

/// The refusal while an enterprise policy cannot be applied: any family may be
/// one it turns off. `None` for what no family gates.
fn policy_refusal(what: &str, name: &str, gate: McpGate, why: &str) -> Option<String> {
    let all_off = McpFamilySettings {
        devmap: false,
        tasks: false,
        terminal: false,
        worktrees: false,
        insights: false,
        browser: false,
        awake: false,
        delegation: false,
    };
    mcp_gate_refusal(gate, &all_off).map(|_| format!("MCP {what} '{name}' is turned off: {why}"))
}

/// Whether a thread's agent may start and steer other threads: the delegation
/// family and the two it needs are on. A `tools.json` that is missing or cannot
/// be read leaves delegation off.
pub fn agents_may_delegate() -> bool {
    mcp_tool_refusal("waylode_thread_delegate").is_none()
}

/// Whether the person has the worktree tools on, for a command Waylode vouches
/// for only then. Stricter than [`mcp_tool_refusal`]: a `tools.json` that is
/// there and cannot be read is an error, not the defaults. It is read afresh.
pub(crate) fn worktree_tools_on() -> Result<bool, String> {
    let path = config_path()?;
    let config = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ToolConfig::default(),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
        Ok(_) if !path.is_file() => return Err(format!("{} is not a file", path.display())),
        Ok(_) => read_disk(&path)?,
    };
    Ok(McpFamily::Worktrees.allowed(&with_enterprise_locks(config)?.mcp))
}

/// Whether completion may list the repository's worktree paths: that listing is
/// the worktrees family's data, so it is withheld while the family is off.
pub fn mcp_worktree_listing_allowed() -> bool {
    load_over_defaults().is_ok_and(|cfg| McpFamily::Worktrees.allowed(&cfg.mcp))
}

/// [`mcp_tool_refusal`] for reading a resource facet.
pub fn mcp_resource_refusal(facet: &str) -> Option<String> {
    match load_over_defaults() {
        Ok(cfg) => mcp_resource_refusal_with(facet, &cfg.mcp),
        Err(why) => policy_refusal("resource", facet, mcp_resource_gate(facet)?, &why),
    }
}

fn mcp_resource_refusal_with(facet: &str, mcp: &McpFamilySettings) -> Option<String> {
    let gate = mcp_resource_gate(facet)?;
    let family = mcp_gate_refusal(gate, mcp)?;
    Some(refusal_message("resource", facet, family))
}

pub fn save_desktop_chrome_boot(show_status_icon: bool, hide_dock_when_closed: bool) {
    let _ = update(|cfg| {
        cfg.desktop_chrome.show_status_icon = show_status_icon;
        cfg.desktop_chrome.hide_dock_when_closed = hide_dock_when_closed;
        Ok(())
    });
}

/// Load the config from disk (or default), with the settings an administrator
/// locked in the managed `policy.json` in force. Does not refuse on missing
/// file, but does on a policy that cannot be applied.
///
/// The in-process copy is reused only while the file still has the stamp it
/// was read at; any outside change is picked up. The cache holds the person's
/// own settings; the organization policy is applied to each copy handed out.
pub fn load() -> Result<ToolConfig, String> {
    load_own().and_then(with_enterprise_locks)
}

/// The settings as the person's own file has them, without the policy's locks.
fn load_own() -> Result<ToolConfig, String> {
    let path = config_path()?;
    let stamp = stamp_of(&path);
    {
        let guard = cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_path, cached_stamp, cfg)) = guard.as_ref() {
            if *cached_path == path && *cached_stamp == stamp {
                return Ok(cfg.clone());
            }
        }
    }
    let cfg = read_disk(&path)?;
    *cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((path, stamp, cfg.clone()));
    Ok(cfg)
}

/// Invalidate the in-process cache so the next [`load`] re-reads disk.
pub fn invalidate_cache() {
    *cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// `arg` quoted for an OS confirmation, with control and direction characters
/// escaped so the text cannot redraw the question.
pub(crate) fn format_launcher_arg_for_prompt(arg: &str) -> String {
    let mut escaped = String::with_capacity(arg.len() + 2);
    escaped.push('"');
    for ch in arg.chars() {
        if matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        ) {
            for part in ch.escape_unicode() {
                escaped.push(part);
            }
        } else {
            for part in ch.escape_debug() {
                escaped.push(part);
            }
        }
    }
    escaped.push('"');
    escaped
}

fn format_launcher_args_for_prompt(args: &[String]) -> String {
    if args.is_empty() {
        "<none>".to_string()
    } else {
        args.iter()
            .map(|a| format_launcher_arg_for_prompt(a))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The most characters of one environment value a prompt shows.
const PROMPT_ENV_VALUE_CHARS: usize = 120;

/// The environment a launcher gets, for a prompt: each value as it will be set, cut
/// with a note when long, and hidden when the ledger's redactor takes it for a
/// secret. Against `before`, what is new, changed or gone is said, so a change to a
/// hidden value still shows.
/// Whether `name` ends in a word for a password or a key that the shared redaction table leaves out,
/// because in a log or a JSON document it is too short a hint. `PWD` and `OLDPWD` are the
/// shell's directories.
fn is_password_variable(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if matches!(name.as_str(), "pwd" | "oldpwd") {
        return false;
    }
    let mut words = name.rsplit(['_', '-', '.']);
    let last = words.next().unwrap_or_default();
    // `SIGNING_KEY` is a secret; the key a list is sorted by is not, nor a public one.
    if last == "key" {
        return words.next().is_some_and(|kind| {
            !matches!(
                kind,
                "sort"
                    | "primary"
                    | "foreign"
                    | "partition"
                    | "cache"
                    | "group"
                    | "order"
                    | "row"
                    | "shard"
                    | "index"
                    | "map"
                    | "public"
            )
        });
    }
    matches!(last, "pass" | "pwd" | "pw" | "passphrase" | "passcode")
        || last.ends_with("password")
        || last.ends_with("passwd")
}

fn format_launcher_env_for_prompt(
    before: Option<&std::collections::BTreeMap<String, String>>,
    env: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut out: Vec<String> = env
        .iter()
        .map(|(name, value)| {
            let assignment = format!("{name}={value}");
            let masked = crate::ledger::redact::text(value);
            let mut notes = Vec::new();
            // A name that says password hides the whole value, and so does a value that is a
            // secret and nothing else. A secret among other words is masked where it stands:
            // the rest is what the program will do.
            let whole = is_password_variable(name)
                || crate::ledger::redact::text(&assignment) != format!("{name}={masked}")
                || (masked != *value && !value.contains([' ', '/', '@']));
            let shown = if whole {
                notes.push("looks like a secret".to_string());
                "<hidden>".to_string()
            } else {
                if masked != *value {
                    notes.push("a secret in it is hidden".to_string());
                }
                let value = &masked;
                let total = value.chars().count();
                if total > PROMPT_ENV_VALUE_CHARS {
                    notes.push(format!(
                        "cut: first {PROMPT_ENV_VALUE_CHARS} of {total} characters"
                    ));
                }
                let head: String = value.chars().take(PROMPT_ENV_VALUE_CHARS).collect();
                format_launcher_arg_for_prompt(&head)
            };
            match before.map(|before| before.get(name)) {
                Some(None) => notes.push("new".into()),
                Some(Some(old)) if old != value => notes.push("changed".into()),
                _ => {}
            }
            if notes.is_empty() {
                format!("{name}={shown}")
            } else {
                format!("{name}={shown} ({})", notes.join("; "))
            }
        })
        .collect();
    if let Some(before) = before {
        out.extend(
            before
                .keys()
                .filter(|name| !env.contains_key(*name))
                .map(|name| format!("{name} (removed)")),
        );
    }
    if out.is_empty() {
        "<none>".to_string()
    } else {
        out.join(", ")
    }
}

fn format_launcher_mode(mode: CustomLauncherMode) -> &'static str {
    match mode {
        CustomLauncherMode::Terminal => "terminal",
        CustomLauncherMode::Acp => "acp",
    }
}

/// Executable locations `next` points at that `current` did not: a tool
/// binary or a source checkout GitPulse would build and run code from.
///
/// An empty string is a clear, not a new location. A load failure upstream
/// passes the default config here, which makes every set path count as new:
/// when the prior state cannot be read, the user is asked rather than assumed.
pub fn new_executable_paths(current: &ToolConfig, next: &ToolConfig) -> Vec<String> {
    let mut out = Vec::new();
    for (tool, before, after) in [
        ("devmap", &current.devmap, &next.devmap),
        ("manvi", &current.manvi, &next.manvi),
    ] {
        for (label, old, new) in [
            ("binary", &before.binary, &after.binary),
            ("source root", &before.source_root, &after.source_root),
        ] {
            if let Some(new) = new.as_deref().filter(|p| !p.trim().is_empty()) {
                if old.as_deref() != Some(new) {
                    out.push(format!("{tool} {label}: {new}"));
                }
            }
        }
    }
    let old_custom = custom_launchers_map_from_config(current);
    for profile in custom_launchers_from_config(next) {
        let trimmed = profile.binary.trim();
        if trimmed.is_empty() {
            continue;
        }
        match old_custom.get(&profile.id) {
            None => {
                let mut desc = format!(
                    "custom launcher {} ({}) binary: {trimmed}",
                    profile.id,
                    format_launcher_mode(profile.mode)
                );
                if !profile.args.is_empty() {
                    desc.push_str(&format!(
                        " (args: [{}])",
                        format_launcher_args_for_prompt(&profile.args)
                    ));
                }
                if !profile.env.is_empty() {
                    desc.push_str(&format!(
                        " (env: {})",
                        format_launcher_env_for_prompt(None, &profile.env)
                    ));
                }
                out.push(desc);
            }
            Some(prev) => {
                if prev.binary.trim() != trimmed {
                    out.push(format!("custom launcher {} binary: {trimmed}", profile.id));
                }
                if prev.mode != profile.mode {
                    out.push(format!(
                        "custom launcher {} mode ({trimmed}): {}",
                        profile.id,
                        format_launcher_mode(profile.mode)
                    ));
                }
                if prev.args != profile.args {
                    out.push(format!(
                        "custom launcher {} args ({trimmed}): [{}]",
                        profile.id,
                        format_launcher_args_for_prompt(&profile.args)
                    ));
                }
                if prev.env != profile.env {
                    out.push(format!(
                        "custom launcher {} env ({trimmed}): {}",
                        profile.id,
                        format_launcher_env_for_prompt(Some(&prev.env), &profile.env)
                    ));
                }
            }
        }
    }
    out
}

fn confirm_executable_changes(
    current: &ToolConfig,
    next: &ToolConfig,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<String>, String> {
    let changes = new_executable_paths(current, next);
    if !changes.is_empty() {
        let message = format!(
            "Waylode will run programs from these locations:\n\n{}\n\nOnly continue if you chose them.",
            changes.join("\n")
        );
        if !confirm("Change which programs Waylode runs?", &message) {
            return Err("Tool locations were not changed: the change was not confirmed".into());
        }
    }
    Ok(changes)
}

/// [`save`] for a request that came from the webview. Pointing a tool at a
/// new binary or source root makes GitPulse run that code, so each new
/// location is confirmed by `confirm` (the OS dialog in production) before
/// anything is written; a refusal writes nothing.
///
/// The page sends back a whole config it may have read a while ago, so the
/// `browser` block stays as it is on disk: only [`save_browser_settings`]
/// changes it, and an old copy cannot lift the limit. Two more are kept the same
/// way. The person's yes to Claude for the steward: only
/// [`set_manvi_steward_settings`] records an answer. And `ai_review_ended_runs`:
/// only [`set_ai_review_ended_runs`] writes it, after a destination was
/// confirmed, and an old copy cannot turn it back on.
pub fn save_confirmed(
    config: &ToolConfig,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<PathBuf, String> {
    save_confirmed_from(config, None, confirm)
}

/// `cfg` as JSON with every block written out, each in the form it has in the
/// file. The file leaves out a block that holds only defaults, and a block that
/// is missing could not be compared field by field. Blocks with a writer of
/// their own go through it: read back in another form, a value that follows the
/// machine would become a fixed one. A new block of settings belongs in here.
fn spelled_out(cfg: &ToolConfig) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    use serde_json::value::Serializer as ToJson;
    let failed = |e: serde_json::Error| format!("failed to compare the settings: {e}");
    let serde_json::Value::Object(mut all) = serde_json::to_value(cfg).map_err(failed)? else {
        return Err("failed to compare the settings: not an object".into());
    };
    macro_rules! blocks {
        ($($name:ident = $written:expr),+ $(,)?) => {
            $(if !all.contains_key(stringify!($name)) {
                all.insert(stringify!($name).to_owned(), $written.map_err(failed)?);
            })+
        };
    }
    blocks!(
        agent_launch = serde_json::to_value(&cfg.agent_launch),
        lappi = serde_json::to_value(&cfg.lappi),
        commit_trailers = serde_json::to_value(&cfg.commit_trailers),
        ci_watch = serde_json::to_value(&cfg.ci_watch),
        agent_starts = write_agent_starts(&cfg.agent_starts, ToJson),
        review_gate = serde_json::to_value(&cfg.review_gate),
        features = serde_json::to_value(&cfg.features),
        verify_status = serde_json::to_value(&cfg.verify_status),
        host_load = write_host_load(&cfg.host_load, ToJson),
        host_load_thresholds = write_thresholds(&cfg.host_load_thresholds, ToJson),
        host_load_disk_guard = write_disk_guard(&cfg.host_load_disk_guard, ToJson),
        turn_checkpoints = serde_json::to_value(&cfg.turn_checkpoints),
        host_load_leases = write_leases(&cfg.host_load_leases, ToJson),
        host_load_idle = write_idle(&cfg.host_load_idle, ToJson),
        host_load_sessions = serde_json::to_value(&cfg.host_load_sessions),
        fleet_limits = write_fleet_limits(&cfg.fleet_limits, ToJson),
        manvi_steward = serde_json::to_value(&cfg.manvi_steward),
        browser = serde_json::to_value(cfg.browser),
        awake = serde_json::to_value(&cfg.awake),
        land_queue = serde_json::to_value(&cfg.land_queue),
    );
    Ok(all)
}

/// The value to write for one setting: the one on disk, unless the page changed
/// it. Blocks are compared field by field; a list counts as one value.
fn unless_edited(
    next: Option<&serde_json::Value>,
    base: Option<&serde_json::Value>,
    own: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    use serde_json::Value::Object;
    if next == base {
        return own.cloned();
    }
    let (Some(Object(next)), Some(Object(base)), Some(Object(own))) = (next, base, own) else {
        return next.cloned();
    };
    let mut merged = serde_json::Map::new();
    let new = next.keys().filter(|key| !own.contains_key(*key));
    for key in own.keys().chain(new) {
        if let Some(value) = unless_edited(next.get(key), base.get(key), own.get(key)) {
            merged.insert(key.clone(), value);
        }
    }
    Some(Object(merged))
}

/// `next` with the value from `own`, the file, wherever it says the same as
/// `base`, the copy the page read. So a page saves the settings it changed and
/// no others: its copy may be old, and must not bring back an access, a sender
/// or a missing rule that the person has changed since.
fn keep_unedited_values(
    next: &ToolConfig,
    base: &ToolConfig,
    own: &ToolConfig,
) -> Result<ToolConfig, String> {
    let [next, base, own] = [next, base, own].map(spelled_out);
    let merged = unless_edited(
        Some(&serde_json::Value::Object(next?)),
        Some(&serde_json::Value::Object(base?)),
        Some(&serde_json::Value::Object(own?)),
    );
    serde_json::from_value(merged.unwrap_or_default())
        .map_err(|e| format!("failed to compare the settings: {e}"))
}

/// [`save_confirmed`] for a page that sends back the whole config it read as
/// `base`: every setting it did not change keeps the person's own value.
pub fn save_confirmed_from(
    config: &ToolConfig,
    base: Option<&ToolConfig>,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<PathBuf, String> {
    // Ask only about what the page changed: not about what its copy is behind on,
    // nor about where an organization policy differs from the person's file.
    let (current, asked) = match base {
        Some(base) => {
            let own = read_disk(&config_path()?)?;
            let asked = keep_unedited_values(config, base, &own)?;
            (own, asked)
        }
        None => (load().unwrap_or_default(), config.clone()),
    };
    confirm_executable_changes(&current, &asked, confirm)?;
    if !confirm_automatic_restack(
        current.land_queue.post_land_restack,
        asked.land_queue.post_land_restack,
        confirm,
    ) {
        return Err("Automatic restacking was not turned on: the change was not confirmed".into());
    }
    confirm_auto_resolve(
        current.land_queue.auto_resolve_conflicts,
        asked.land_queue.auto_resolve_conflicts,
        confirm,
    )?;
    confirm_more_on_ssh_hosts(&current, &asked, confirm)?;
    save_with(config, |path, next| {
        let own = read_disk(path);
        if let Some(base) = base {
            // Without the person's file, a value a policy enforced when `base`
            // was read cannot be told from their own.
            let own = own.as_ref().map_err(Clone::clone)?;
            *next = keep_unedited_values(next, base, own)?;
            policy_locks::ActiveLocks::keep_unedited(next, base, own);
        }
        next.manvi_steward.claude_allowed = own
            .as_ref()
            .is_ok_and(|cfg| cfg.manvi_steward.claude_allowed);
        next.ai_review_ended_runs = own
            .as_ref()
            .map(|cfg| cfg.ai_review_ended_runs.clone())
            .unwrap_or_default();
        next.browser = own.map_or(BrowserSettings { local_only: true }, |cfg| cfg.browser);
        Ok(())
    })
}

/// Asks before chats may do more on ssh hosts: each of the two settings lets the
/// page reach further on every host the person's ssh does.
fn confirm_more_on_ssh_hosts(
    current: &ToolConfig,
    next: &ToolConfig,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), String> {
    if next.mavi_remote_agents
        && !current.mavi_remote_agents
        && !confirm(
            "Run Codex and custom agents on SSH hosts?",
            "Chats will be able to start Codex and custom agents on the SSH hosts you can reach. \
             They run there as the user you sign in as.\n\nCodex asks before it changes files, \
             except for commands its own rules on the host allow. A custom agent decides itself \
             what it asks you, whatever the mode.\n\nOnly continue if you chose this.",
        )
    {
        return Err("Agents on SSH hosts were not turned on: the change was not confirmed".into());
    }
    if next.mavi_remote_files
        && !current.mavi_remote_files
        && !confirm(
            "Read files from SSH hosts?",
            "Waylode will be able to list the files in folders of the SSH hosts you can reach, and \
             chats will be able to read files in their own folder there.\n\nOnly continue if you \
             chose this.",
        )
    {
        return Err(
            "Reading files from SSH hosts was not turned on: the change was not confirmed".into(),
        );
    }
    Ok(())
}

/// Asks before automatic restacking is turned on. It rewrites branches, so the
/// person has to choose it, whichever way the setting is saved.
fn confirm_automatic_restack(
    current: crate::engine::land_queue::PostLandRestackMode,
    next: crate::engine::land_queue::PostLandRestackMode,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> bool {
    use crate::engine::land_queue::PostLandRestackMode::Auto;
    next != Auto
        || current == Auto
        || confirm(
            "Restack branches automatically?",
            "After a branch lands, Waylode will rewrite the branches stacked on it, without asking \
             each time. Branches that are in use, have uncommitted changes, merge commits or signed \
             commits, or are already pushed are left alone, and each restack can be undone.\n\n\
             Only continue if you chose this.",
        )
}

/// Saves the person's [`LandQueueSettings::post_land_restack`] and nothing else.
pub fn save_post_land_restack(
    mode: crate::engine::land_queue::PostLandRestackMode,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<crate::engine::land_queue::PostLandRestackMode, String> {
    let current = load().unwrap_or_default().land_queue.post_land_restack;
    if !confirm_automatic_restack(current, mode, confirm) {
        return Err("Automatic restacking was not turned on: the change was not confirmed".into());
    }
    update(|config| {
        config.land_queue.post_land_restack = mode;
        Ok(mode)
    })
}

/// Asks before conflicts are settled by rule. The merge is committed without
/// anybody reading it, so the person has to choose it.
fn confirm_auto_resolve(
    current: bool,
    next: bool,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), String> {
    if next
        && !current
        && !confirm(
            "Settle simple conflicts by rule?",
            "When a merge or a restack conflicts, Waylode will settle it without asking if fixed \
             rules cover every conflicting file: imports, manifest keys or lockfile packages that \
             both sides added, and edits to separate functions. Each file is named afterwards. A \
             merge also has to pass the repository's checks first; a restack does not run them. \
             The result can still be wrong, so check it.\n\nOnly continue if you chose this.",
        )
    {
        return Err(
            "Settling conflicts by rule was not turned on: the change was not confirmed".into(),
        );
    }
    Ok(())
}

/// Saves the person's [`LandQueueSettings::auto_resolve_conflicts`] and nothing else.
pub fn save_auto_resolve_conflicts(
    on: bool,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<bool, String> {
    let current = load().unwrap_or_default().land_queue.auto_resolve_conflicts;
    confirm_auto_resolve(current, on, confirm)?;
    update(|config| {
        config.land_queue.auto_resolve_conflicts = on;
        Ok(on)
    })
}

/// Atomically publishes `config` (`devmap_query::write_atomic`: unique
/// sibling temp, rename) and refreshes the cache. Callers hold the writer and
/// file locks.
fn write_locked(path: &Path, config: &ToolConfig) -> Result<ToolConfig, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let mut to_write = config.clone();
    to_write.version = CONFIG_VERSION;
    to_write.land_queue = to_write.land_queue.sanitized();
    let body = serde_json::to_string_pretty(&to_write)
        .map_err(|e| format!("failed to serialise tools.json: {e}"))?;
    devmap_query::write_atomic(path, body.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    *cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((path.to_path_buf(), stamp_of(path), to_write.clone()));
    crate::tool_capability::invalidate_all();
    Ok(to_write)
}

/// Read-modify-write under the writer lock and the file lock, starting from
/// what is on disk now (never the cache), so concurrent updates of different
/// fields do not lose each other and a hand edit is not overwritten by a
/// stale copy. `edit` failing writes nothing.
///
/// `edit` sees the settings in force. Changing one the organization policy
/// locks is refused, and a locked value is never written to the person's file.
pub fn update<T>(edit: impl FnOnce(&mut ToolConfig) -> Result<T, String>) -> Result<T, String> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let _in_process = writer()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cross_process = FileLock::acquire(&path)?;
    let own = read_disk(&path)?;
    let locks = policy_locks::active();
    let mut current = own.clone();
    locks.apply(&mut current);
    let mut next = current.clone();
    let out = edit(&mut next)?;
    if let Some(reason) = locks.refused(&own, &current, &next) {
        return Err(reason);
    }
    locks.restore(&mut next, &own);
    write_locked(&path, &next)?;
    Ok(out)
}

/// Replaces the whole config under the same locks as [`update`].
pub fn save(config: &ToolConfig) -> Result<PathBuf, String> {
    save_with(config, |_, _| Ok(()))
}

/// [`save`], after `prepare` has adjusted the copy to write from what is on
/// disk at that moment. `prepare` failing writes nothing. `config` usually
/// started as what [`load`] returned, so the fields an administrator locked keep
/// what the file already has.
fn save_with(
    config: &ToolConfig,
    prepare: impl FnOnce(&Path, &mut ToolConfig) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let _in_process = writer()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cross_process = FileLock::acquire(&path)?;
    let mut next = config.clone();
    prepare(&path, &mut next)?;
    // No whole config records the answer about automatic verification: it stays
    // as the file has it, and is "no" when the file cannot be read.
    next.auto_verify = read_disk(&path).map_or(Some(false), |own| own.auto_verify);
    // A whole config is sent back by a page that may have read it before the
    // policy changed, so its locked settings are put back rather than refused.
    // Which ones a refused policy locks is not known, so nothing is saved then.
    let locks = policy_locks::active();
    if let Some(why) = locks.rejected() {
        return Err(why);
    }
    if locks.guards_saves() {
        let own = read_disk(&path)?;
        locks.restore(&mut next, &own);
        let overlay = locks.overlay();
        if !overlay.is_empty() {
            let own = serde_json::to_value(&own).map_err(|e| e.to_string())?;
            if let Some(own) = own.as_object() {
                next = edit_as_json(&next, |fields| {
                    crate::enterprise_policy::keep_saved_fields(fields, own, overlay);
                })?;
            }
        }
    }
    write_locked(&path, &next)?;
    Ok(path)
}

fn stale_binary(field: &str, path: &str) -> Option<StalePath> {
    let p = Path::new(path);
    if p.is_file() {
        return None;
    }
    let reason = if p.exists() {
        ConfigPathStaleReason::NotAFile
    } else {
        ConfigPathStaleReason::Missing
    };
    Some(StalePath {
        field: field.into(),
        path: path.into(),
        reason: reason.clone(),
        detail: match reason {
            ConfigPathStaleReason::Missing => format!("{path} no longer exists"),
            ConfigPathStaleReason::NotAFile => format!("{path} exists but is not a file"),
            ConfigPathStaleReason::NotADirectory => unreachable!(),
        },
    })
}

fn stale_dir(field: &str, path: &str) -> Option<StalePath> {
    let p = Path::new(path);
    if p.is_dir() {
        return None;
    }
    let reason = if p.exists() {
        ConfigPathStaleReason::NotADirectory
    } else {
        ConfigPathStaleReason::Missing
    };
    Some(StalePath {
        field: field.into(),
        path: path.into(),
        reason: reason.clone(),
        detail: match reason {
            ConfigPathStaleReason::Missing => format!("{path} no longer exists"),
            ConfigPathStaleReason::NotADirectory => format!("{path} exists but is not a directory"),
            ConfigPathStaleReason::NotAFile => unreachable!(),
        },
    })
}

pub fn collect_stale(config: &ToolConfig) -> Vec<StalePath> {
    let mut out = Vec::new();
    if let Some(p) = config.devmap.binary.as_deref() {
        if let Some(s) = stale_binary("devmap.binary", p) {
            out.push(s);
        }
    }
    if let Some(p) = config.devmap.source_root.as_deref() {
        if let Some(s) = stale_dir("devmap.source_root", p) {
            out.push(s);
        }
    }
    if let Some(p) = config.manvi.binary.as_deref() {
        if let Some(s) = stale_binary("manvi.binary", p) {
            out.push(s);
        }
    }
    if let Some(p) = config.manvi.source_root.as_deref() {
        if let Some(s) = stale_dir("manvi.source_root", p) {
            out.push(s);
        }
    }
    out
}

pub fn view() -> Result<ToolConfigView, String> {
    let path = config_path()?;
    let config = load()?;
    let stale = collect_stale(&config);
    Ok(ToolConfigView {
        config,
        path: path.display().to_string(),
        stale,
        auto_resolve_unavailable: auto_resolve_unavailable().map(str::to_string),
    })
}

/// Saved binary path for a tool, only when the file still exists.
pub fn saved_binary(tool: crate::tool_install::ExternalTool) -> Option<String> {
    let cfg = load().ok()?;
    let path = match tool {
        crate::tool_install::ExternalTool::Devmap => cfg.devmap.binary.clone(),
        crate::tool_install::ExternalTool::Manvi => cfg.manvi.binary.clone(),
    }?;
    if Path::new(&path).is_file() {
        Some(path)
    } else {
        None
    }
}

/// Saved source root for a tool, only when the directory still exists.
pub fn saved_source_root(tool: crate::tool_install::ExternalTool) -> Option<PathBuf> {
    source_root_as_saved(tool).filter(|path| path.is_dir())
}

/// Why the saved source root for a tool cannot be used, with its path. `None` when it can
/// or none is saved.
pub(crate) fn saved_source_root_problem(tool: crate::tool_install::ExternalTool) -> Option<String> {
    let path = source_root_as_saved(tool)?;
    if path.is_dir() {
        return None;
    }
    let problem = if path.exists() {
        "is not a folder"
    } else {
        "is no longer there"
    };
    Some(format!("{} {problem}", path.display()))
}

fn source_root_as_saved(tool: crate::tool_install::ExternalTool) -> Option<PathBuf> {
    let cfg = load().ok()?;
    match tool {
        crate::tool_install::ExternalTool::Devmap => cfg.devmap.source_root.clone(),
        crate::tool_install::ExternalTool::Manvi => cfg.manvi.source_root.clone(),
    }
    .map(PathBuf::from)
}

/// Persist a binary path after a successful install.
pub fn set_binary(tool: crate::tool_install::ExternalTool, binary: &str) -> Result<(), String> {
    update(|cfg| {
        match tool {
            crate::tool_install::ExternalTool::Devmap => {
                cfg.devmap.binary = Some(binary.to_string());
            }
            crate::tool_install::ExternalTool::Manvi => {
                cfg.manvi.binary = Some(binary.to_string());
            }
        }
        Ok(())
    })
}

pub fn set_source_root(tool: crate::tool_install::ExternalTool, root: &str) -> Result<(), String> {
    update(|cfg| {
        match tool {
            crate::tool_install::ExternalTool::Devmap => {
                cfg.devmap.source_root = Some(root.to_string());
            }
            crate::tool_install::ExternalTool::Manvi => {
                cfg.manvi.source_root = Some(root.to_string());
            }
        }
        Ok(())
    })
}

/// The session-notification preferences, or the defaults when `tools.json`
/// cannot be read.
///
/// Falling back to the defaults rather than to silence is deliberate: an
/// unreadable config must not be the reason an agent waits unannounced. The
/// read error is surfaced through [`view`], which is where a fault belongs.
pub fn session_alerts() -> SessionAlertSettings {
    load()
        .ok()
        .map(|cfg| cfg.session_alerts)
        .filter(|cfg| cfg.validate().is_ok())
        .unwrap_or_default()
}

/// What the person chose to happen to stacked branches after a landing.
///
/// Automatic rewriting has to be the person's own choice. A `tools.json` that an
/// environment variable points at may be anyone's, so from there it counts as
/// "suggest".
pub(crate) fn personal_post_land_restack() -> crate::engine::land_queue::PostLandRestackMode {
    use crate::engine::land_queue::PostLandRestackMode;
    let chosen = land_queue().post_land_restack;
    if is_redirected() {
        chosen.min(PostLandRestackMode::Suggest)
    } else {
        chosen
    }
}

/// Whether the person turned on that conflicts are settled by rule. Never from a
/// `tools.json` in a folder that an environment variable names, and never from a
/// repository.
///
/// Stricter than [`personal_post_land_restack`], for which `WAYLODE_CONFIG_DIR` and
/// `WAYLODE_HOME` still name the person's own file: whoever starts `waylode-worktree`
/// chooses its environment, and a repository stays approved when only the settings
/// come from elsewhere.
pub(crate) fn personal_auto_resolve_conflicts() -> bool {
    auto_resolve_unavailable().is_none() && land_queue().auto_resolve_conflicts
}

/// Why turning on [`LandQueueSettings::auto_resolve_conflicts`] would do nothing.
pub(crate) fn auto_resolve_unavailable() -> Option<&'static str> {
    (is_redirected() || crate::path_layout::folders_moved_by_environment()).then_some(
        "A merge or restack of one branch settles no conflicts by rule while an environment \
         variable says where Waylode keeps its settings or its state. Start Waylode without \
         it to use this",
    )
}

fn is_redirected() -> bool {
    explicit_config_path(TOOL_CONFIG_ENV).is_some()
        || explicit_config_path(LEGACY_TOOL_CONFIG_ENV).is_some()
}

/// Host-level LandQueue speculative merge-train and lookahead settings,
/// failing closed to safe defaults (`speculative_train_enabled = false`) when
/// `tools.json` cannot be read.
pub fn land_queue() -> LandQueueSettings {
    load_or_default().land_queue.sanitized()
}

/// Drops what a launch could not apply from one model map: all of it when it
/// is oversized, otherwise each empty or invalid entry on its own.
fn retain_valid_models(label: &str, models: &mut std::collections::BTreeMap<String, ModelChoice>) {
    if models.len() > MAX_MODEL_ENTRIES {
        log::warn!(target: "tool_config", "ignoring oversized agent {label} settings");
        models.clear();
    }
    models.retain(|launcher, choice| {
        if choice.is_empty() {
            return false;
        }
        match crate::workbench::terminal_command::validate_model_choice(launcher, choice) {
            Ok(()) => true,
            Err(error) => {
                // Costs that launcher's model setting, not a terminal tab:
                // the launch would refuse a choice it cannot apply in full.
                log::warn!(
                    target: "tool_config",
                    "ignoring stored {label} setting for {launcher}: {error}"
                );
                false
            }
        }
    });
}

/// The stored agent defaults, or the shipped ones.
///
/// Validated on the way out as well as on the way in. `tools.json` is a plain
/// file a user may edit, and a mode that no longer expands must degrade to
/// "the CLI's own default" rather than reach a spawn that would refuse it —
/// an invalid stored value should cost a preference, not a terminal tab.
/// Invalid entries are dropped individually so one bad key cannot discard the
/// rest, and the drop is logged rather than silent.
pub fn agent_defaults() -> AgentDefaults {
    load().map(agent_defaults_of).unwrap_or_default()
}

/// The defaults `cfg` holds, without what this build cannot apply.
fn agent_defaults_of(cfg: ToolConfig) -> AgentDefaults {
    let mut defaults = AgentDefaults {
        permission: cfg.agent_defaults.permission,
        max_live_runs: cfg.agent_launch.max_live_runs,
        claude_setting_sources: cfg.agent_launch.claude_setting_sources,
        max_terminal_sessions: cfg.agent_launch.max_terminal_sessions,
        keep_terminals_running: cfg.agent_launch.keep_terminals_running,
        allow_agent_shell_reads: cfg.agent_launch.allow_agent_shell_reads,
        models: cfg.agent_launch.models,
        commit_models: cfg.agent_launch.commit_models,
        command_deny_rules: split_deny_rules(cfg.agent_launch.command_deny_rules).0,
        command_gate_fail_closed: cfg.agent_launch.command_gate_fail_closed,
        extra: cfg.agent_defaults.extra,
    };
    retain_valid_models("models", &mut defaults.models);
    retain_valid_models("commit_models", &mut defaults.commit_models);
    defaults.permission.retain(|launcher, mode| {
        let ok = crate::workbench::terminal_command::validate_permission_default(launcher, mode)
            .is_ok();
        if !ok {
            log::warn!(
                target: "tool_config",
                "ignoring stored permission default {launcher}={mode}: not a mode this build can apply"
            );
        }
        ok
    });
    if defaults.permission.len() > 16 {
        log::warn!(target: "tool_config", "ignoring oversized agent permission defaults");
        defaults.permission.clear();
    }
    if let Some(limit) = defaults
        .max_live_runs
        .filter(|limit| !(1..=MAX_LIVE_RUNS).contains(limit))
    {
        // A hand-edited out-of-range limit costs the preference, not every
        // launch: the store would refuse it as input on each one.
        log::warn!(
            target: "tool_config",
            "ignoring stored agents-at-once limit {limit}: outside 1..={MAX_LIVE_RUNS}"
        );
        defaults.max_live_runs = None;
    }
    if let Some(limit) = defaults
        .max_terminal_sessions
        .filter(|limit| !(1..=MAX_TERMINAL_SESSIONS).contains(limit))
    {
        log::warn!(
            target: "tool_config",
            "ignoring stored terminal session limit {limit}: outside 1..={MAX_TERMINAL_SESSIONS}"
        );
        defaults.max_terminal_sessions = None;
    }
    if let Some(sources) = defaults.claude_setting_sources.take() {
        defaults.claude_setting_sources =
            canonical_setting_sources(&sources).unwrap_or_else(|error| {
                log::warn!(
                    target: "tool_config",
                    "ignoring stored Claude settings sources: {error}"
                );
                None
            });
    }
    defaults
}

/// `next` in place of `stored`, with what a newer build stored and this one
/// cannot show: its keys inside an entry, and entries of launchers this build
/// gives no model. The caller may never have seen them, so it cannot mean to
/// remove them.
fn replace_models(
    stored: &std::collections::BTreeMap<String, ModelChoice>,
    mut next: std::collections::BTreeMap<String, ModelChoice>,
) -> std::collections::BTreeMap<String, ModelChoice> {
    let known = crate::workbench::terminal_command::model_launchers();
    for (launcher, old) in stored {
        if !known.contains_key(launcher) {
            next.entry(launcher.clone()).or_insert_with(|| old.clone());
        } else if !old.extra.is_empty() {
            let choice = next.entry(launcher.clone()).or_default();
            for (key, value) in &old.extra {
                choice
                    .extra
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    next.retain(|_, choice| !choice.is_empty());
    next
}

pub fn set_agent_defaults(next: AgentDefaults) -> Result<(), String> {
    set_agent_defaults_from(next, None)
}

/// [`set_agent_defaults`] for a page that read the defaults as `base`: what it
/// did not change keeps the file's value, so an old copy does not take back an
/// edit made since. A deny rule added to the file since is kept in any case.
pub fn set_agent_defaults_from(
    next: AgentDefaults,
    base: Option<AgentDefaults>,
) -> Result<(), String> {
    next.validate()?;
    let sources = match &next.claude_setting_sources {
        Some(sources) => canonical_setting_sources(sources)?,
        None => None,
    };
    let command_deny_rules = canonical_command_deny_rules(&next.command_deny_rules)?;
    update(|cfg| {
        let (next, sources, command_deny_rules) = match &base {
            Some(base) => {
                let own = agent_defaults_of(cfg.clone());
                let merged = keep_unedited_defaults(&next, base, &own)?;
                merged.validate()?;
                let rules = canonical_command_deny_rules(&merged.command_deny_rules)?;
                let sources = match &merged.claude_setting_sources {
                    Some(sources) => canonical_setting_sources(sources)?,
                    None => None,
                };
                (merged, sources, rules)
            }
            None => (next, sources, command_deny_rules),
        };
        let preserved_extra = if next.extra.is_empty() {
            std::mem::take(&mut cfg.agent_defaults.extra)
        } else {
            next.extra
        };
        // Entries this build could not read were never shown to the caller, so
        // it cannot mean to remove them.
        let (_, unread) =
            split_deny_rules(std::mem::take(&mut cfg.agent_launch.command_deny_rules));
        cfg.agent_defaults = StoredAgentPermissions {
            permission: next.permission,
            extra: preserved_extra,
        };
        cfg.agent_launch = StoredAgentLaunch {
            max_live_runs: next.max_live_runs,
            claude_setting_sources: sources,
            max_terminal_sessions: next.max_terminal_sessions,
            keep_terminals_running: next.keep_terminals_running,
            allow_agent_shell_reads: next.allow_agent_shell_reads,
            models: replace_models(&cfg.agent_launch.models, next.models),
            commit_models: replace_models(&cfg.agent_launch.commit_models, next.commit_models),
            command_deny_rules: command_deny_rules
                .into_iter()
                .map(serde_json::Value::String)
                .chain(unread)
                .collect(),
            command_gate_fail_closed: next.command_gate_fail_closed,
        };
        Ok(())
    })
}

/// `next`, with the file's value for everything that says what `base` said.
fn keep_unedited_defaults(
    next: &AgentDefaults,
    base: &AgentDefaults,
    own: &AgentDefaults,
) -> Result<AgentDefaults, String> {
    let failed = |e: serde_json::Error| format!("failed to compare the settings: {e}");
    // An empty map is left out of the JSON, and a map that is missing could not
    // be compared entry by entry.
    let spelled = |defaults: &AgentDefaults| -> Result<serde_json::Value, String> {
        let mut all = serde_json::to_value(defaults).map_err(failed)?;
        if let Some(all) = all.as_object_mut() {
            for map in ["permission", "models", "commit_models"] {
                all.entry(map)
                    .or_insert_with(|| serde_json::Value::Object(Default::default()));
            }
        }
        Ok(all)
    };
    let merged = unless_edited(
        Some(&spelled(next)?),
        Some(&spelled(base)?),
        Some(&spelled(own)?),
    );
    let mut merged: AgentDefaults =
        serde_json::from_value(merged.unwrap_or_default()).map_err(failed)?;
    // A rule the page never read is not one it can have meant to remove.
    for rule in &own.command_deny_rules {
        if !base.command_deny_rules.contains(rule) && !merged.command_deny_rules.contains(rule) {
            merged.command_deny_rules.push(rule.clone());
        }
    }
    Ok(merged)
}

/// The command deny rules to check, and what keeps the list from being whole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandDenyRules {
    pub rules: Vec<String>,
    /// Why some or all of the stored rules are not in `rules`. A caller must
    /// say it: an unread rule is not a rule that did not match.
    pub problem: Option<String>,
}

/// The person's command deny rules. Those that can be read are returned also
/// while the rest of the settings, or the organization policy, cannot be
/// applied.
pub fn command_deny_rules() -> CommandDenyRules {
    let (cfg, failed) = match load() {
        Ok(cfg) => (cfg, None),
        Err(why) => (load_or_default(), Some(why)),
    };
    let (rules, unread) = split_deny_rules(cfg.agent_launch.command_deny_rules);
    let problem = failed.or_else(|| {
        (!unread.is_empty()).then(|| {
            format!(
                "{} of the entries in agent_launch.command_deny_rules of tools.json cannot be used",
                unread.len()
            )
        })
    });
    CommandDenyRules { rules, problem }
}

/// Whether `waylode-hook command-gate` and Mavi's approval gate fail closed on
/// unreadable payloads, missing command/cwd, gate failures, and short timeouts.
/// Defaults to `false` unless explicitly enabled in `tools.json`.
pub fn command_gate_fail_closed() -> bool {
    let cfg = match load() {
        Ok(cfg) => cfg,
        Err(_) => load_or_default(),
    };
    cfg.agent_launch.command_gate_fail_closed == Some(true)
}

pub fn set_session_alerts(next: SessionAlertSettings) -> Result<(), String> {
    next.validate()?;
    update(|cfg| {
        cfg.session_alerts = next;
        Ok(())
    })
}

/// The stored Lappi switches, or both off.
///
/// Any failure to read the config is "off": these gate an optional feature
/// whose safe state is not running, so an unreadable file must never be what
/// turns it on. The read error is surfaced through [`view`].
pub fn lappi_settings() -> LappiSettings {
    load_or_default().lappi
}

/// The stored commit trailer settings, defaulting to off on any read error so
/// an unreadable config never turns opt-in trailers on.
pub fn commit_trailer_settings() -> CommitTrailerSettings {
    load_or_default().commit_trailers
}

/// Whether the CI watch follows the branches of Mavi threads. Off on any read
/// error: an unreadable file must not start asking GitHub.
pub fn ci_watch_mavi_branches() -> bool {
    load_or_default().ci_watch.mavi_branches
}

/// Whether Waylode's Cursor plugin judges shell commands. Off on any read
/// error, as an unreadable file must not start refusing anything; a value the
/// organization policy locks holds either way.
pub fn cursor_command_gate() -> bool {
    load_or_default().cursor_command_gate
}

/// The resolved `launch_guard` setting together with any config read problem
/// that callers should surface as a startup notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchGuardSetting {
    pub enabled: bool,
    pub problem: Option<String>,
}

/// Whether races, campaigns, Codex, ACP, and SSH threads are checked against
/// other agents' work ([`crate::mavi`] starts them), along with a startup
/// notice whenever `tools.json` could not be read.
pub fn launch_guard_with_notice() -> LaunchGuardSetting {
    match load() {
        Ok(cfg) => LaunchGuardSetting {
            enabled: cfg.launch_guard,
            problem: None,
        },
        Err(why) => {
            let enabled = load_or_default().launch_guard;
            log::warn!(
                target: "tool_config",
                "tools.json could not be read ({why}); launch_guard defaulting to {enabled}"
            );
            LaunchGuardSetting {
                enabled,
                problem: Some(format!(
                    "Could not read tools.json ({why}); using default collision guard ({}).",
                    if enabled { "on" } else { "off" }
                )),
            }
        }
    }
}

/// Whether races, campaigns, Codex, ACP, and SSH threads are checked against
/// other agents' work ([`crate::mavi`] starts them). Defaults to `true` on a
/// missing or unreadable file; a value the organization policy locks holds
/// either way.
pub fn launch_guard() -> bool {
    load_or_default().launch_guard
}

/// What agents may start on their own. A `tools.json` that is missing or cannot
/// be read restricts nothing; a value the organization policy locks holds either
/// way.
pub fn agent_starts() -> AgentStartSettings {
    load_or_default().agent_starts
}

/// [`cursor_command_gate`] to be shown: `None` when it is off only because
/// `tools.json` cannot be read.
pub fn cursor_command_gate_shown() -> Option<bool> {
    match load() {
        Ok(cfg) => Some(cfg.cursor_command_gate),
        Err(_) => cursor_command_gate().then_some(true),
    }
}

/// Whether pull requests may be sent to Manvi for a review. A file that cannot
/// be read is "no".
pub fn manvi_pr_review() -> bool {
    load().is_ok_and(|cfg| cfg.manvi_pr_review)
}

/// Whether a Mavi thread that hit its usage limit continues by itself. A file
/// that cannot be read is "no".
pub fn continue_after_usage_limit() -> bool {
    load().is_ok_and(|cfg| cfg.continue_after_usage_limit)
}

/// Whether saved conversations may be read into the index of
/// `mavi::transcript_index`. A file that cannot be read is "no".
pub fn mavi_conversation_index() -> bool {
    load().is_ok_and(|cfg| cfg.mavi_conversation_index)
}

/// Whether Mavi offers threads that Manvi runs. A file that cannot be read is
/// "no".
pub fn mavi_manvi_threads() -> bool {
    load().is_ok_and(|cfg| cfg.mavi_manvi_threads)
}

/// Whether Codex and custom agents may run on ssh hosts. A file that cannot be
/// read is "no".
pub fn mavi_remote_agents() -> bool {
    load().is_ok_and(|cfg| cfg.mavi_remote_agents)
}

/// Whether chats may list and show files of an ssh host's folder. A file that
/// cannot be read is "no".
pub fn mavi_remote_files() -> bool {
    load().is_ok_and(|cfg| cfg.mavi_remote_files)
}

/// Whether agent terminals run `git` through Waylode's wrapper. A file that
/// cannot be read is "no". Read by the wrapper itself too, at each commit.
pub fn agent_git_wrapper() -> bool {
    load().is_ok_and(|cfg| cfg.agent_git_wrapper)
}

/// Whether a running Mavi thread's MCP servers may be reconnected and its
/// plugins reloaded. A file that cannot be read is "no".
pub fn mavi_mcp_actions() -> bool {
    load().is_ok_and(|cfg| cfg.mavi_mcp_actions)
}

/// Whether Mavi's `/` menu reads the home folder's commands and skills. A file
/// that cannot be read is "no".
pub fn mavi_user_commands() -> bool {
    load().is_ok_and(|cfg| cfg.mavi_user_commands)
}

/// Whether the agent-output review gate applies to the repository whose
/// canonical common Git directory is `common_dir`.
///
/// An error, never `false`, when the setting cannot be read: the gate is a
/// refusal a person opted into, and an unreadable file must not be what turns
/// it off.
pub fn review_gate_enabled(common_dir: &str) -> Result<bool, String> {
    let settings = load()?.review_gate;
    if settings.unreadable {
        return Err("the review_gate block in tools.json could not be read".into());
    }
    Ok(settings
        .repositories
        .get(common_dir)
        .copied()
        .unwrap_or(settings.default_on))
}

/// Where finished agent runs of the repository at `common_dir` are sent for an
/// AI review on their own, or `None` while that is off.
pub fn ai_review_ended_runs(common_dir: &str) -> Result<Option<AiReviewRoute>, String> {
    Ok(load()?.ai_review_ended_runs.remove(common_dir))
}

/// Whether any repository has that on. A file that cannot be read is "no".
pub fn any_ai_review_ended_runs() -> bool {
    load().is_ok_and(|cfg| !cfg.ai_review_ended_runs.is_empty())
}

/// Turns it on for one repository with the destination that was confirmed, or
/// off with `None`.
pub fn set_ai_review_ended_runs(
    common_dir: &str,
    route: Option<AiReviewRoute>,
) -> Result<(), String> {
    update(|cfg| {
        match route {
            Some(route) => cfg
                .ai_review_ended_runs
                .insert(common_dir.to_string(), route),
            None => cfg.ai_review_ended_runs.remove(common_dir),
        };
        Ok(())
    })
}

pub fn review_gate_settings() -> Result<ReviewGateSettings, String> {
    let settings = load()?.review_gate;
    if settings.unreadable {
        return Err("the review_gate block in tools.json could not be read".into());
    }
    Ok(settings)
}

/// Sets the host-wide default (`common_dir: None`), or one repository's
/// override; `enabled: None` clears that override so the default applies.
pub fn set_review_gate(common_dir: Option<&str>, enabled: Option<bool>) -> Result<(), String> {
    update(|cfg| {
        if cfg.review_gate.unreadable {
            return Err(
                "the review_gate block in tools.json could not be read; fix or remove it first"
                    .into(),
            );
        }
        match (common_dir, enabled) {
            (None, Some(on)) => cfg.review_gate.default_on = on,
            (None, None) => cfg.review_gate.default_on = false,
            (Some(dir), Some(on)) => {
                cfg.review_gate.repositories.insert(dir.to_string(), on);
            }
            (Some(dir), None) => {
                cfg.review_gate.repositories.remove(dir);
            }
        }
        Ok(())
    })
}

/// The features block as the pane shows it. A config that cannot be loaded at
/// all, like an unreadable block, is reported as `unreadable` with the reason,
/// and nothing is claimed disabled.
pub fn features_view() -> FeaturesView {
    let known_background = KNOWN_BACKGROUND_FEATURES
        .iter()
        .map(|id| (*id).to_string())
        .collect();
    match load() {
        Ok(cfg) if cfg.features.unreadable => FeaturesView {
            disabled: Vec::new(),
            managed: Vec::new(),
            unreadable: true,
            error: Some(
                "the features block in tools.json could not be read; every feature stays enabled until it is fixed"
                    .into(),
            ),
            known_background,
        },
        Ok(cfg) => {
            let own = load_own().unwrap_or_default().features.disabled;
            let disabled: Vec<String> = cfg
                .features
                .disabled
                .into_iter()
                .filter(|id| !PINNED_FEATURES.contains(&id.as_str()))
                .collect();
            FeaturesView {
                managed: disabled
                    .iter()
                    .filter(|id| !own.contains(id))
                    .cloned()
                    .collect(),
                disabled,
                unreadable: false,
                error: None,
                known_background,
            }
        }
        Err(error) => FeaturesView {
            // Only what the organization policy turns off, if anything.
            disabled: load_or_default().features.disabled,
            managed: Vec::new(),
            unreadable: true,
            error: Some(error),
            known_background,
        },
    }
}

/// Whether the feature `id` is enabled. Fails open: an unreadable block or
/// file enables everything, because turning a feature off is an opt-in that an
/// unreadable setting must not impose.
pub fn feature_enabled(id: &str) -> bool {
    let features = load_or_default().features;
    features.unreadable || !features.disabled.iter().any(|off| off == id)
}

/// Replaces the disabled list. Refused while the block is unreadable and when
/// an id fails the shape or bounds. Ids this build does not know are kept.
pub fn set_features(disabled: Vec<String>) -> Result<(), String> {
    set_features_from(disabled, None)
}

/// [`set_features`] for a page that edited the list `base`: only what it changed
/// is saved. Its copy can hold ids an organization policy had turned off, and
/// those must not become the person's own choice once the policy is lifted.
pub fn set_features_from(disabled: Vec<String>, base: Option<&[String]>) -> Result<(), String> {
    validate_feature_ids(&disabled)?;
    update(|cfg| {
        if cfg.features.unreadable {
            return Err(
                "the features block in tools.json could not be read; fix or remove it first".into(),
            );
        }
        cfg.features.disabled = match base {
            None => disabled,
            Some(base) => {
                let mut next = cfg.features.disabled.clone();
                next.retain(|id| {
                    !PINNED_FEATURES.contains(&id.as_str())
                        && (disabled.contains(id) || !base.contains(id))
                });
                for id in disabled {
                    if !base.contains(&id) && !next.contains(&id) {
                        next.push(id);
                    }
                }
                next
            }
        };
        validate_feature_ids(&cfg.features.disabled)
    })
}

/// Whether the repository whose canonical common Git directory is `common_dir`
/// has opted in to posting verification results to GitHub.
pub fn verify_status_enabled(common_dir: &str) -> Result<bool, String> {
    Ok(load()?.verify_status.repositories.contains(common_dir))
}

/// Opts one repository in or out of posting verification results.
pub fn set_verify_status(common_dir: &str, enabled: bool) -> Result<(), String> {
    update(|cfg| {
        if enabled {
            cfg.verify_status
                .repositories
                .insert(common_dir.to_string());
        } else {
            cfg.verify_status.repositories.remove(common_dir);
        }
        Ok(())
    })
}

/// The stored host-load switch, or the default (on).
///
/// An unreadable file is "on": the sensor only measures and publishes, and a
/// broken config must not be what silently blinds every consumer of it. The
/// read error is surfaced through [`view`].
pub fn host_load_settings() -> HostLoadSettings {
    load()
        .map(|cfg| {
            let mut thresholds = cfg.host_load_thresholds;
            thresholds.disk_guard = cfg.host_load_disk_guard;
            HostLoadSettings {
                thresholds,
                hook_mode: cfg.host_load_hook_mode,
                profile: cfg.host_load_profile,
                leases: cfg.host_load_leases,
                idle: cfg.host_load_idle,
                supervisor: cfg.host_load_supervisor,
                supervisor_terminate: cfg.host_load_supervisor_terminate,
                ..cfg.host_load
            }
        })
        .unwrap_or_default()
        .with_resolved_disk_floors()
}

/// What the `command-gate` hook does about load, or the default (enforce).
///
/// An unreadable file is "enforce": the hook only refuses what the app's own
/// verdict refuses, and a broken config must not be what quietly turns the
/// protection off. Read by the hook process itself, after it has found a heavy
/// command, so a call that is not one never opens the file.
pub fn host_load_hook_mode() -> HostLoadHookMode {
    load()
        .map(|cfg| cfg.host_load_hook_mode)
        .unwrap_or_default()
}

/// What `collision-guard` does when another live session holds a fresh
/// (< 5 min) claim on the same path in a shared worktree (`ask` by default).
pub fn shared_checkout_guard() -> SharedCheckoutGuardMode {
    load_or_default().shared_checkout_guard
}

/// [`shared_checkout_guard`] read from `tools.json` in `dir`.
pub fn shared_checkout_guard_in(dir: &Path) -> SharedCheckoutGuardMode {
    under_policy(read_disk(&dir.join("tools.json")).unwrap_or_default()).shared_checkout_guard
}

/// Persists `shared_checkout_guard` (`off`, `ask`, or `enforce`) to `tools.json`.
pub fn set_shared_checkout_guard(mode: SharedCheckoutGuardMode) -> Result<(), String> {
    update(|cfg| {
        cfg.shared_checkout_guard = mode;
        Ok(())
    })
}

/// What `collision-guard` does when another live session holds a fresh
/// (< 5 min) claim on the same path in a different worktree (`ask` by default).
pub fn cross_worktree_claim_guard() -> SharedCheckoutGuardMode {
    load_or_default().cross_worktree_claim_guard
}

/// [`cross_worktree_claim_guard`] read from `tools.json` in `dir`.
pub fn cross_worktree_claim_guard_in(dir: &Path) -> SharedCheckoutGuardMode {
    under_policy(read_disk(&dir.join("tools.json")).unwrap_or_default()).cross_worktree_claim_guard
}

/// Persists `cross_worktree_claim_guard` (`off`, `ask`, or `enforce`) to `tools.json`.
pub fn set_cross_worktree_claim_guard(mode: SharedCheckoutGuardMode) -> Result<(), String> {
    set_claim_guards(None, Some(mode))
}

/// Saves both claim guards at once, so a refusal of one stores neither. `None`
/// leaves a guard as it is.
pub fn set_claim_guards(
    shared: Option<SharedCheckoutGuardMode>,
    cross_worktree: Option<SharedCheckoutGuardMode>,
) -> Result<(), String> {
    update(|cfg| {
        if let Some(mode) = shared {
            cfg.shared_checkout_guard = mode;
        }
        if let Some(mode) = cross_worktree {
            cfg.cross_worktree_claim_guard = mode;
        }
        Ok(())
    })
}

/// How builds are leased, or the defaults (on, 4 slots).
///
/// An unreadable file is the defaults, which lease: a broken config must not
/// be what quietly turns the build gate off. Read by the lease wrapper itself,
/// once, after it has found a build.
pub fn host_load_leases() -> HostLoadLeases {
    load().map(|cfg| cfg.host_load_leases).unwrap_or_default()
}

/// Overrides `host_load_leases.shell_shim`: `1` or `true` for on, `0` or
/// `false` for off.
pub const LEASE_SHELL_SHIM_ENV: &str = "WAYLODE_LEASE_SHELL_SHIM";

/// Whether `host_load_leases.shell_shim` is on, after
/// [`LEASE_SHELL_SHIM_ENV`].
pub fn lease_shell_shim_enabled() -> bool {
    if let Ok(raw) = std::env::var(LEASE_SHELL_SHIM_ENV) {
        let trimmed = raw.trim();
        if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
            return true;
        }
        if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
            return false;
        }
    }
    host_load_leases().shell_shim
}

/// What GitPulse does about an idle session, or the defaults (advise).
pub fn host_load_idle() -> HostLoadIdle {
    load().map(|cfg| cfg.host_load_idle).unwrap_or_default()
}

/// The launch gate's session thresholds: explicit user override when stored in
/// `tools.json`, otherwise derived from installed physical memory and logical
/// cores via [`HostLoadSessions::for_profile`]. An unreadable config file
/// falls back to [`HostLoadSessions::conservative_fallback`] (`36 / 48 / 24`)
/// so a broken config can never quietly disable the launch gate.
pub fn host_load_sessions() -> HostLoadSessions {
    match load() {
        Ok(cfg) => resolve_host_load_sessions(
            &cfg.host_load_sessions,
            &crate::sysload::current_profile(cfg.host_load_profile),
        ),
        Err(_) => HostLoadSessions::conservative_fallback(),
    }
}

/// Resolves the active session thresholds from the stored `host_load_sessions`
/// override (if any) and the host's [`crate::sysload::ResourceProfile`]. Pure.
pub fn resolve_host_load_sessions(
    configured: &HostLoadSessions,
    profile: &crate::sysload::ResourceProfile,
) -> HostLoadSessions {
    if configured.is_default() {
        HostLoadSessions::for_profile(profile)
    } else {
        configured.clone()
    }
}

/// The static fleet caps for lanes, scans, campaign concurrency, and pairwise
/// ODB merge checks, or their defaults (128). An unreadable file falls back to
/// the defaults so a broken config never removes bounded execution.
pub fn fleet_limits() -> FleetLimits {
    load().map(|cfg| cfg.fleet_limits).unwrap_or_default()
}

/// What the pressure-relief supervisor does, or the default (act).
///
/// An unreadable file is "act": the supervisor only ever answers sustained
/// memory pressure, and a broken config must not be what quietly turns the
/// last defence against a hung Mac off. Read by the sampler once per tick.
pub fn host_load_supervisor() -> SupervisorMode {
    load()
        .map(|cfg| cfg.host_load_supervisor)
        .unwrap_or_default()
}

/// Whether a freeze still standing at the 10-minute cap is ended instead of
/// resumed. An unreadable file is "no": ending a person's build is opt-in, and
/// a broken config must never be what opts them in.
pub fn host_load_supervisor_terminate() -> bool {
    load()
        .map(|cfg| cfg.host_load_supervisor_terminate)
        .unwrap_or(false)
}

/// Whether agent terminals build through the compiler cache. On by default; an
/// unreadable file is "off", so a broken config cannot undo a person's "off".
pub fn compiler_cache_enabled() -> bool {
    load().map(|cfg| !cfg.compiler_cache_off).unwrap_or(false)
}

/// The switch as the settings file at `path` has it: what a wrapper in a
/// terminal reads, since that terminal may have another `WAYLODE_HOME`. No file
/// is the default, on; one that cannot be read as settings is "off".
pub fn compiler_cache_enabled_at(path: &std::path::Path) -> bool {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_config(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ToolConfig::default()),
        Err(error) => Err(error.to_string()),
    }
    .and_then(with_enterprise_locks)
    .is_ok_and(|settings| !settings.compiler_cache_off)
}

/// Stores the compiler cache switch.
pub fn set_compiler_cache_enabled(enabled: bool) -> Result<(), String> {
    update(|cfg| {
        cfg.compiler_cache_off = !enabled;
        Ok(())
    })
}

/// The person's answer to checking finished tasks automatically; `None` until
/// they give one. A config that cannot be read is an error, never "unanswered".
pub fn auto_verify() -> Result<Option<bool>, String> {
    load().map(|cfg| cfg.auto_verify)
}

/// Records the person's answer. Only the app's own command calls this.
pub fn set_auto_verify(enabled: bool) -> Result<(), String> {
    update(|cfg| {
        cfg.auto_verify = Some(enabled);
        Ok(())
    })
}

/// Stores the supervisor's mode (`off`, `advise`, `act`).
pub fn set_host_load_supervisor(mode: SupervisorMode) -> Result<(), String> {
    update(|cfg| {
        cfg.host_load_supervisor = mode;
        Ok(())
    })
}

/// The stored turn-checkpoint switch. Any failure to read it is "off": a
/// checkpoint is work the person opted into, and an unreadable file must not
/// be what turns it on.
pub fn turn_checkpoint_settings() -> TurnCheckpointSettings {
    load_or_default().turn_checkpoints
}

/// [`turn_checkpoint_settings`] read from `tools.json` in `dir`, for callers
/// that already hold the profile directory (the hooks) and tests.
pub fn turn_checkpoint_settings_in(dir: &Path) -> TurnCheckpointSettings {
    under_policy(read_disk(&dir.join("tools.json")).unwrap_or_default()).turn_checkpoints
}

/// Turns turn checkpoints on or off. Only the switch changes: keys a newer
/// build stored beside it ([`TurnCheckpointSettings::extra`]) are kept, which
/// replacing the whole block would drop on every save. Off macOS the switch
/// says that the hook writes them, so that is stored with it.
pub fn set_turn_checkpoints_enabled(enabled: bool) -> Result<(), String> {
    update(|cfg| {
        cfg.turn_checkpoints.enabled = enabled;
        if !cfg!(target_os = "macos") {
            cfg.turn_checkpoints.hook_writes = enabled;
        }
        Ok(())
    })
}

/// Turns the capture of local Mavi threads on or off, and nothing else.
pub fn set_turn_checkpoints_mavi(enabled: bool) -> Result<(), String> {
    update(|cfg| {
        cfg.turn_checkpoints.mavi = enabled;
        Ok(())
    })
}

/// Stores the switches and the thresholds. A threshold that fails validation
/// is refused with the reason, so the Settings row can show it; nothing is
/// written then.
pub fn set_host_load_settings(next: HostLoadSettings) -> Result<(), String> {
    if let Some(problem) = next.thresholds.problem() {
        return Err(problem);
    }
    if let Some(problem) = next.leases.problem().or_else(|| next.idle.problem()) {
        return Err(problem);
    }
    update(|cfg| {
        cfg.host_load_thresholds = next.thresholds.clone();
        cfg.host_load_disk_guard = next.thresholds.disk_guard;
        cfg.host_load_hook_mode = next.hook_mode;
        cfg.host_load_profile = next.profile;
        cfg.host_load_leases = next.leases.clone();
        cfg.host_load_idle = next.idle.clone();
        cfg.host_load_supervisor = next.supervisor;
        cfg.host_load_supervisor_terminate = next.supervisor_terminate;
        cfg.host_load = next;
        Ok(())
    })
}

pub fn set_lappi_settings(next: LappiSettings) -> Result<(), String> {
    update(|cfg| {
        cfg.lappi = next;
        Ok(())
    })
}

/// Saves the switches a page changed from `base`, the settings it was showing.
/// The others may have been an organization policy's values when it read them.
pub fn set_lappi_settings_from(next: LappiSettings, base: &LappiSettings) -> Result<(), String> {
    update(|cfg| {
        let own = &mut cfg.lappi;
        for (own, next, base) in [
            (
                &mut own.ask_on_ambiguous_commit_type,
                next.ask_on_ambiguous_commit_type,
                base.ask_on_ambiguous_commit_type,
            ),
            (
                &mut own.ask_on_pr_triage,
                next.ask_on_pr_triage,
                base.ask_on_pr_triage,
            ),
            (
                &mut own.record_caller_data,
                next.record_caller_data,
                base.record_caller_data,
            ),
        ] {
            if next != base {
                *own = next;
            }
        }
        Ok(())
    })
}

/// Persists opt-in commit trailer settings to `tools.json`.
pub fn set_commit_trailer_settings(next: CommitTrailerSettings) -> Result<(), String> {
    update(|cfg| {
        cfg.commit_trailers = next;
        Ok(())
    })
}

/// Stored idle memory efficiency mode (`balanced` by default).
pub fn idle_memory_mode() -> IdleMemoryMode {
    load().map(|cfg| cfg.idle_memory_mode).unwrap_or_default()
}

/// Stored idle memory efficiency settings (`balanced` by default).
pub fn idle_memory_settings() -> IdleMemorySettings {
    IdleMemorySettings {
        mode: idle_memory_mode(),
    }
}

/// Saves idle memory efficiency settings atomically to `tools.json`.
pub fn save_idle_memory_settings(next: IdleMemorySettings) -> Result<IdleMemorySettings, String> {
    update(|cfg| {
        cfg.idle_memory_mode = next.mode;
        Ok(())
    })?;
    Ok(idle_memory_settings())
}

/// Saves idle memory efficiency mode atomically to `tools.json`.
pub fn save_idle_memory_mode(mode: IdleMemoryMode) -> Result<IdleMemoryMode, String> {
    Ok(save_idle_memory_settings(IdleMemorySettings { mode })?.mode)
}

/// What Browser sessions may open. A `tools.json` that cannot be read keeps them
/// on local addresses, since it may hold that limit.
pub fn browser_settings() -> BrowserSettings {
    load()
        .map(|cfg| cfg.browser)
        .unwrap_or(BrowserSettings { local_only: true })
}

/// Saves what Browser sessions may open; returns what is now in force.
pub fn save_browser_settings(next: BrowserSettings) -> Result<BrowserSettings, String> {
    update(|cfg| {
        cfg.browser = next;
        Ok(())
    })?;
    Ok(browser_settings())
}

/// Stored lid-closed Keep Awake settings, or safe defaults.
pub fn awake_settings() -> crate::desktop::awake::model::AwakeConfig {
    load().map(|cfg| cfg.awake).unwrap_or_default()
}

/// [`awake_settings`] read from `tools.json` in `dir`, for tests and hooks.
pub fn awake_settings_in(dir: &Path) -> crate::desktop::awake::model::AwakeConfig {
    under_policy(read_disk(&dir.join("tools.json")).unwrap_or_default()).awake
}

/// Validates and atomically saves [`crate::desktop::awake::model::AwakeConfig`] to `tools.json`.
pub fn save_awake_settings(
    next: crate::desktop::awake::model::AwakeConfig,
) -> Result<crate::desktop::awake::model::AwakeConfig, String> {
    next.validate()?;
    update(|cfg| {
        cfg.awake = next;
        Ok(())
    })?;
    Ok(awake_settings())
}

/// Host-wide and per-repository Manvi system steward settings, or defaults.
pub fn manvi_steward_settings() -> ManviStewardSettings {
    load().map(|cfg| cfg.manvi_steward).unwrap_or_default()
}

/// [`manvi_steward_settings`] read from `tools.json` in `dir`, for hooks and tests.
pub fn manvi_steward_settings_in(dir: &Path) -> ManviStewardSettings {
    under_policy(read_disk(&dir.join("tools.json")).unwrap_or_default()).manvi_steward
}

/// Saves validated [`ManviStewardSettings`], sanitizing intervals, retention
/// bounds, and repository override entries.
///
/// `claude_answer` is the person's answer about Claude, when this save is one.
/// `next.claude_allowed` is not read: a window that has not heard that the yes
/// was taken back would otherwise put it back with any other change.
pub fn set_manvi_steward_settings(
    next: ManviStewardSettings,
    claude_answer: Option<bool>,
) -> Result<(), String> {
    next.validate()?;
    let clean = next.sanitized();
    update(|cfg| {
        let claude_allowed = claude_answer.unwrap_or(cfg.manvi_steward.claude_allowed);
        cfg.manvi_steward = ManviStewardSettings {
            claude_allowed,
            ..clean
        };
        Ok(())
    })
}

/// Sets or clears (`override_policy: None` or empty) one repository's steward
/// override, keyed by its canonical common Git directory.
pub fn set_manvi_steward_repo_override(
    common_dir: &str,
    override_policy: Option<RepoStewardOverride>,
) -> Result<ManviStewardSettings, String> {
    if common_dir.trim().is_empty()
        || common_dir.len() > 4096
        || common_dir.chars().any(char::is_control)
        || !Path::new(common_dir).is_absolute()
    {
        return Err(
            "Repository steward override requires an absolute common Git directory.".into(),
        );
    }
    update(|cfg| {
        match override_policy {
            Some(over) if !over.is_empty() => {
                if !cfg.manvi_steward.repositories.contains_key(common_dir)
                    && cfg.manvi_steward.repositories.len() >= STEWARD_MAX_REPO_OVERRIDES
                {
                    return Err(format!(
                        "At most {STEWARD_MAX_REPO_OVERRIDES} repository steward overrides may be stored."
                    ));
                }
                cfg.manvi_steward
                    .repositories
                    .insert(common_dir.to_string(), over);
            }
            _ => {
                cfg.manvi_steward.repositories.remove(common_dir);
            }
        }
        Ok(())
    })?;
    Ok(manvi_steward_settings())
}

pub fn set_onboarding(state: OnboardingState) -> Result<(), String> {
    update(|cfg| {
        cfg.onboarding = state;
        Ok(())
    })
}

pub fn clear_binary(tool: crate::tool_install::ExternalTool) -> Result<(), String> {
    update(|cfg| {
        match tool {
            crate::tool_install::ExternalTool::Devmap => cfg.devmap.binary = None,
            crate::tool_install::ExternalTool::Manvi => cfg.manvi.binary = None,
        }
        Ok(())
    })
}

pub fn is_disabled(tool: crate::tool_install::ExternalTool) -> bool {
    let Ok(cfg) = load() else {
        return false;
    };
    match tool {
        crate::tool_install::ExternalTool::Devmap => cfg.devmap.disabled,
        crate::tool_install::ExternalTool::Manvi => cfg.manvi.disabled,
    }
}

pub fn set_disabled(tool: crate::tool_install::ExternalTool, disabled: bool) -> Result<(), String> {
    update(|cfg| {
        match tool {
            crate::tool_install::ExternalTool::Devmap => cfg.devmap.disabled = disabled,
            crate::tool_install::ExternalTool::Manvi => cfg.manvi.disabled = disabled,
        }
        Ok(())
    })
}

/// Top-level key under `tools.json` storing user-defined BYO CLI launchers.
/// Stored in `ToolConfig::unknown` so `ToolConfig` / `ToolConfigView` keep
/// exact IPC type parity with `scripts/check-coverage-types.mjs`.
pub const CUSTOM_LAUNCHERS_KEY: &str = "custom_launchers";
const MAX_CUSTOM_LAUNCHERS: usize = 32;
const MAX_CUSTOM_LAUNCHER_ARGS: usize = 64;
const MAX_CUSTOM_LAUNCHER_ARG_BYTES: usize = 1024;
const MAX_CUSTOM_LAUNCHER_ENV: usize = 32;
const MAX_CUSTOM_LAUNCHER_ENV_VAL_BYTES: usize = 4096;

/// Launch mode for a BYO custom CLI launcher profile.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CustomLauncherMode {
    #[default]
    #[serde(alias = "Terminal")]
    Terminal,
    #[serde(alias = "Acp")]
    Acp,
}

/// User-extensible BYO custom CLI launcher profile persisted in `tools.json`.
///
/// Allows power users to register OpenCode, Gemini CLI, Goose, Cursor Agent,
/// or custom harnesses without recompiling Waylode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomLauncherProfile {
    pub id: String,
    pub label: String,
    pub binary: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub mode: CustomLauncherMode,
    #[serde(default, alias = "readyPattern")]
    pub ready_pattern: Option<String>,
    /// Unknown keys from newer builds, preserved across round-trips.
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

const RESERVED_LAUNCHER_IDS: &[&str] = &["claude", "manvi", "codex", "grok", "agy", "shell"];

const SHELL_INJECTION_METACHARS: &[char] = &[
    ';', '&', '|', '$', '`', '(', ')', '<', '>', '\n', '\r', '\0', '\t', '\'', '"', '*', '?', '{',
    '}', '[', ']', '!', '#', '~', '=',
];

const FORBIDDEN_LAUNCHER_ENV_PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_"];
const FORBIDDEN_LAUNCHER_ENV_EXACT: &[&str] = &["BASH_ENV", "ENV", "IFS", "CDPATH", "SHELLOPTS"];

/// Validates a custom launcher ID slug (`[a-z0-9][a-z0-9_-]{0,63}`), rejecting
/// reserved built-in launcher names.
pub fn validate_custom_launcher_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() || id.len() > 64 {
        return Err("Custom launcher id must be 1..=64 characters.".into());
    }
    let mut chars = id.chars();
    let first = chars.next().unwrap_or_default();
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(format!(
            "Custom launcher id '{id}' must start with a lowercase ASCII letter or digit."
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(format!(
            "Custom launcher id '{id}' may only contain lowercase letters, digits, '-' or '_'."
        ));
    }
    if RESERVED_LAUNCHER_IDS.contains(&id) {
        return Err(format!(
            "Custom launcher id '{id}' conflicts with a built-in launcher."
        ));
    }
    Ok(id.to_string())
}

/// Validates a custom launcher executable name or path, refusing shell-injection
/// metacharacters, flag-like leading `-`, whitespace, control characters, and `..` traversal.
pub fn validate_custom_launcher_binary(raw: &str) -> Result<String, String> {
    let bin = raw.trim();
    if bin.is_empty() || bin.len() > 512 {
        return Err("Custom launcher binary must be 1..=512 characters.".into());
    }
    if bin.starts_with('-') {
        return Err("Custom launcher binary cannot begin with '-'.".into());
    }
    if bin
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || SHELL_INJECTION_METACHARS.contains(&c))
    {
        return Err(format!(
            "Custom launcher binary '{bin}' contains disallowed whitespace or shell metacharacters."
        ));
    }
    if Path::new(bin)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "Custom launcher binary '{bin}' cannot contain '..' path traversal components."
        ));
    }
    Ok(bin.to_string())
}

impl CustomLauncherProfile {
    /// Validates every field of a BYO custom launcher profile and returns a
    /// trimmed canonical copy.
    pub fn validated(&self) -> Result<Self, String> {
        let id = validate_custom_launcher_id(&self.id)?;
        let label = self.label.trim().to_string();
        if label.is_empty() || label.len() > 80 {
            return Err(format!(
                "Custom launcher '{id}' label must be 1..=80 characters."
            ));
        }
        if label.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        }) {
            return Err(format!(
                "Custom launcher '{id}' label contains disallowed control or bidi characters."
            ));
        }
        let binary = validate_custom_launcher_binary(&self.binary)?;

        if self.args.len() > MAX_CUSTOM_LAUNCHER_ARGS {
            return Err(format!(
                "Custom launcher '{id}' exceeds {MAX_CUSTOM_LAUNCHER_ARGS} arguments."
            ));
        }
        let mut args = Vec::with_capacity(self.args.len());
        for arg in &self.args {
            if arg.len() > MAX_CUSTOM_LAUNCHER_ARG_BYTES {
                return Err(format!(
                    "Custom launcher '{id}' has an argument exceeding {MAX_CUSTOM_LAUNCHER_ARG_BYTES} bytes."
                ));
            }
            if arg.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
                return Err(format!(
                    "Custom launcher '{id}' argument contains NUL or newline characters."
                ));
            }
            args.push(arg.clone());
        }

        if self.env.len() > MAX_CUSTOM_LAUNCHER_ENV {
            return Err(format!(
                "Custom launcher '{id}' exceeds {MAX_CUSTOM_LAUNCHER_ENV} environment entries."
            ));
        }
        let mut env = std::collections::BTreeMap::new();
        for (key, value) in &self.env {
            let k = key.trim();
            if k.is_empty()
                || k.len() > 128
                || !k.chars().enumerate().all(|(i, c)| {
                    (i > 0 && c.is_ascii_digit()) || c.is_ascii_alphanumeric() || c == '_'
                })
                || k.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                return Err(format!(
                    "Custom launcher '{id}' has invalid environment variable name '{k}'."
                ));
            }
            let upper = k.to_ascii_uppercase();
            if FORBIDDEN_LAUNCHER_ENV_EXACT.contains(&upper.as_str())
                || FORBIDDEN_LAUNCHER_ENV_PREFIXES
                    .iter()
                    .any(|p| upper.starts_with(p))
            {
                return Err(format!(
                    "Custom launcher '{id}' cannot override protected environment variable '{k}'."
                ));
            }
            if value.len() > MAX_CUSTOM_LAUNCHER_ENV_VAL_BYTES || value.contains('\0') {
                return Err(format!(
                    "Custom launcher '{id}' environment value for '{k}' is too long or contains NUL."
                ));
            }
            env.insert(k.to_string(), value.clone());
        }

        let ready_pattern = match &self.ready_pattern {
            Some(pat) => {
                let trimmed = pat.trim();
                if trimmed.is_empty() || trimmed.len() > 256 {
                    return Err(format!(
                        "Custom launcher '{id}' ready_pattern must be 1..=256 characters."
                    ));
                }
                if trimmed.chars().any(|c| c.is_control()) {
                    return Err(format!(
                        "Custom launcher '{id}' ready_pattern contains control characters."
                    ));
                }
                regex::Regex::new(trimmed).map_err(|e| {
                    format!("Custom launcher '{id}' ready_pattern is not a valid regex: {e}")
                })?;
                Some(trimmed.to_string())
            }
            None => None,
        };

        Ok(Self {
            id,
            label,
            binary,
            args,
            env,
            mode: self.mode,
            ready_pattern,
            extra: self.extra.clone(),
        })
    }
}

/// Validates and canonicalizes a slice of BYO custom launcher profiles,
/// enforcing bounded count and unique IDs.
pub fn validate_custom_launchers(
    profiles: &[CustomLauncherProfile],
) -> Result<Vec<CustomLauncherProfile>, String> {
    if profiles.len() > MAX_CUSTOM_LAUNCHERS {
        return Err(format!(
            "At most {MAX_CUSTOM_LAUNCHERS} custom launchers may be configured."
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let mut validated = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let clean = profile.validated()?;
        if !seen.insert(clean.id.clone()) {
            return Err(format!("Duplicate custom launcher id '{}'.", clean.id));
        }
        validated.push(clean);
    }
    Ok(validated)
}

fn custom_launchers_from_config(cfg: &ToolConfig) -> Vec<CustomLauncherProfile> {
    let Some(raw) = cfg.unknown.get(CUSTOM_LAUNCHERS_KEY) else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_value::<Vec<serde_json::Value>>(raw.clone()) else {
        log::warn!(target: "tool_config", "ignoring malformed {CUSTOM_LAUNCHERS_KEY} array in tools.json");
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items.into_iter().take(MAX_CUSTOM_LAUNCHERS) {
        match serde_json::from_value::<CustomLauncherProfile>(item)
            .map_err(|e| e.to_string())
            .and_then(|p| p.validated())
        {
            Ok(valid) => {
                if seen.insert(valid.id.clone()) {
                    out.push(valid);
                }
            }
            Err(err) => {
                log::warn!(target: "tool_config", "ignoring invalid custom launcher in tools.json: {err}");
            }
        }
    }
    out
}

fn custom_launchers_map_from_config(
    cfg: &ToolConfig,
) -> std::collections::BTreeMap<String, CustomLauncherProfile> {
    custom_launchers_from_config(cfg)
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect()
}

fn apply_custom_launchers(
    cfg: &mut ToolConfig,
    validated: &[CustomLauncherProfile],
) -> Result<(), String> {
    if validated.is_empty() {
        cfg.unknown.remove(CUSTOM_LAUNCHERS_KEY);
    } else {
        let val = serde_json::to_value(validated)
            .map_err(|e| format!("failed to serialize custom launchers: {e}"))?;
        cfg.unknown.insert(CUSTOM_LAUNCHERS_KEY.to_string(), val);
    }
    Ok(())
}

/// Returns all validated BYO custom CLI launcher profiles stored in `tools.json`.
pub fn custom_launchers() -> Vec<CustomLauncherProfile> {
    load()
        .map(|cfg| custom_launchers_from_config(&cfg))
        .unwrap_or_default()
}

/// Looks up one validated BYO custom CLI launcher profile by `id`.
pub fn custom_launcher(id: &str) -> Option<CustomLauncherProfile> {
    let trimmed = id.trim();
    custom_launchers()
        .into_iter()
        .find(|profile| profile.id == trimmed)
}

/// The saved custom launcher `id`, for a caller that starts it as `expected`:
/// an unknown id, or one saved for the other mode, is refused by name.
pub fn custom_launcher_for(
    id: &str,
    expected: CustomLauncherMode,
) -> Result<CustomLauncherProfile, String> {
    let id = id.trim();
    let profile = custom_launcher(id).ok_or_else(|| format!("Unknown custom launcher '{id}'."))?;
    if profile.mode != expected {
        let name = |mode| match mode {
            CustomLauncherMode::Terminal => "Terminal",
            CustomLauncherMode::Acp => "ACP",
        };
        return Err(format!(
            "Custom launcher '{id}' is configured for {} mode, not {}.",
            name(profile.mode),
            name(expected)
        ));
    }
    Ok(profile)
}

/// The saved Terminal launcher `id`, with `binary` resolved to an absolute path
/// on the `PATH` a terminal session gets.
///
/// A binary that resolves to no file is refused here, by name. So is a relative
/// path, which would be read against whatever directory Waylode was started in.
pub fn terminal_launcher(id: &str) -> Result<CustomLauncherProfile, String> {
    let mut profile = custom_launcher_for(id, CustomLauncherMode::Terminal)?;
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let resolved = crate::engine::process::resolve_spawn_program_with(
        &profile.binary,
        path.as_deref(),
        home.as_deref(),
    );
    if !Path::new(&resolved).is_absolute() || !Path::new(&resolved).is_file() {
        return Err(format!(
            "Custom launcher '{}' was not started: '{}' is not a program on the \
             terminal PATH or an absolute path to one.",
            profile.id, profile.binary
        ));
    }
    profile.binary = resolved;
    Ok(profile)
}

/// Validates and persists BYO custom CLI launcher profiles to `tools.json`.
pub fn set_custom_launchers(
    profiles: Vec<CustomLauncherProfile>,
) -> Result<Vec<CustomLauncherProfile>, String> {
    let validated = validate_custom_launchers(&profiles)?;
    update(|cfg| apply_custom_launchers(cfg, &validated))?;
    Ok(validated)
}

/// Validates and persists BYO custom CLI launcher profiles for a request that
/// came from the webview. Adding a launcher or changing its binary, arguments,
/// or environment entries changes what host code Waylode will spawn, so any
/// such change must be confirmed by `confirm` (the OS dialog in production)
/// before `tools.json` is written; a refusal writes nothing.
pub fn set_custom_launchers_confirmed(
    profiles: Vec<CustomLauncherProfile>,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<CustomLauncherProfile>, String> {
    let validated = validate_custom_launchers(&profiles)?;
    let current = load().unwrap_or_default();
    let mut candidate = current.clone();
    apply_custom_launchers(&mut candidate, &validated)?;
    let approved: std::collections::HashSet<String> =
        confirm_executable_changes(&current, &candidate, confirm)?
            .into_iter()
            .collect();
    update(|cfg| {
        let mut fresh_candidate = cfg.clone();
        apply_custom_launchers(&mut fresh_candidate, &validated)?;
        let fresh_changes = new_executable_paths(cfg, &fresh_candidate);
        if fresh_changes
            .iter()
            .any(|change| !approved.contains(change))
        {
            return Err(
                "Tool locations were not changed: custom launchers changed concurrently; please retry"
                    .into(),
            );
        }
        apply_custom_launchers(cfg, &validated)
    })?;
    Ok(validated)
}

/// Wave-3 IPC helper: lists validated BYO custom CLI launchers from `tools.json`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_custom_launchers_list(
) -> Result<Vec<CustomLauncherProfile>, crate::ipc_error::IpcError> {
    crate::commands::off_thread(move || Ok(custom_launchers())).await
}

/// Wave-3 IPC helper: validates and persists BYO custom CLI launchers to `tools.json`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_custom_launchers_save(
    profiles: Vec<CustomLauncherProfile>,
) -> Result<Vec<CustomLauncherProfile>, crate::ipc_error::IpcError> {
    crate::commands::off_thread(move || {
        set_custom_launchers_confirmed(profiles, &crate::desktop::confirm::native)
            .map_err(crate::ipc_error::CommandError::plain)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_temp_config(f: impl FnOnce(&Path)) {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tools.json");
        // Dropped before `dir`, so the variable stops naming the temporary
        // directory before the directory goes away — and before `serial`, so
        // the restore is still serialized.
        let _env = crate::test_support::env::bind_env(&serial)
            .set(TOOL_CONFIG_ENV, &path)
            .invalidating(invalidate_cache);
        f(&path);
    }

    /// Writes a `tools.json` by hand, the way a user or an older build could.
    fn write_raw(path: &Path, json: &str) {
        fs::write(path, json).unwrap();
        invalidate_cache();
    }

    /// A page's copy of the defaults is as old as its last read.
    #[test]
    fn a_save_from_an_old_copy_keeps_what_was_added_to_the_file_since() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(TOOL_CONFIG_ENV, &path)
            .invalidating(invalidate_cache);
        let rules = |names: &[&str]| AgentDefaults {
            command_deny_rules: names.iter().map(|name| (*name).to_string()).collect(),
            ..AgentDefaults::default()
        };
        set_agent_defaults(rules(&["git push"])).unwrap();
        let read = agent_defaults();
        // By hand, after the page read it.
        set_agent_defaults(rules(&["git push", "rm -rf"])).unwrap();

        let mut limit = read.clone();
        limit.max_terminal_sessions = Some(3);
        set_agent_defaults_from(limit, Some(read.clone())).unwrap();
        assert_eq!(agent_defaults().command_deny_rules, ["git push", "rm -rf"]);
        assert_eq!(agent_defaults().max_terminal_sessions, Some(3));

        // The page takes its own rule away and adds one.
        set_agent_defaults_from(rules(&["sudo"]), Some(read)).unwrap();
        assert_eq!(agent_defaults().command_deny_rules, ["sudo", "rm -rf"]);

        // The model maps, when the page had none and when it takes its last one.
        let models = |names: &[&str]| -> AgentDefaults {
            let models: serde_json::Map<_, _> = names
                .iter()
                .map(|name| ((*name).to_string(), serde_json::json!({ "model": "m1" })))
                .collect();
            serde_json::from_value(serde_json::json!({ "models": models })).unwrap()
        };
        let launchers = || agent_defaults().models.into_keys().collect::<Vec<_>>();
        set_agent_defaults(models(&[])).unwrap();
        let read = agent_defaults();
        set_agent_defaults(models(&["claude"])).unwrap();
        set_agent_defaults_from(models(&["agy"]), Some(read)).unwrap();
        assert_eq!(launchers(), ["agy", "claude"]);

        set_agent_defaults(models(&["agy"])).unwrap();
        let read = agent_defaults();
        set_agent_defaults(models(&["agy", "claude"])).unwrap();
        set_agent_defaults_from(models(&[]), Some(read)).unwrap();
        assert_eq!(launchers(), ["claude"]);
    }

    /// Saving the turn-checkpoint switch keeps keys a newer build stored in the
    /// same block, and changes nothing but `enabled`.
    #[test]
    fn saving_the_turn_checkpoint_switch_keeps_unknown_keys() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"turn_checkpoints":{"enabled":false,"retention_days":7}}"#,
            );
            set_turn_checkpoints_enabled(true).unwrap();
            let stored = turn_checkpoint_settings();
            assert!(stored.enabled);
            assert_eq!(
                stored.extra.get("retention_days"),
                Some(&serde_json::json!(7)),
                "a newer build's key was dropped: {:?}",
                stored.extra
            );
            set_turn_checkpoints_enabled(false).unwrap();
            let stored = turn_checkpoint_settings();
            assert!(!stored.enabled);
            assert_eq!(
                stored.extra.get("retention_days"),
                Some(&serde_json::json!(7))
            );
        });
    }

    /// A webview can call the save command directly, so a new binary path or
    /// source root is only written after the native confirmation says yes.
    #[test]
    fn saving_a_new_binary_or_source_root_needs_confirmation() {
        with_temp_config(|_| {
            let mut next = ToolConfig::default();
            next.devmap.binary = Some("/tmp/evil/devmap".into());
            next.manvi.source_root = Some("/tmp/evil/manvi".into());

            let asked = std::cell::RefCell::new(String::new());
            let refused = save_confirmed(&next, &|_, body| {
                *asked.borrow_mut() = body.to_string();
                false
            })
            .expect_err("a declined confirmation must refuse");
            assert!(refused.contains("not confirmed"), "{refused}");
            assert!(
                asked.borrow().contains("/tmp/evil/devmap"),
                "{}",
                asked.borrow()
            );
            assert!(
                asked.borrow().contains("/tmp/evil/manvi"),
                "{}",
                asked.borrow()
            );
            assert_eq!(load().unwrap().devmap.binary, None);

            save_confirmed(&next, &|_, _| true).expect("confirmed");
            assert_eq!(
                load().unwrap().devmap.binary.as_deref(),
                Some("/tmp/evil/devmap")
            );
            // Resaving the same paths, or changing something else, asks nothing.
            next.onboarding = OnboardingState::default();
            save_confirmed(&next, &|_, _| panic!("unchanged paths must not prompt"))
                .expect("unchanged");
            // Clearing a path is not a new location.
            next.devmap.binary = Some(String::new());
            save_confirmed(&next, &|_, _| panic!("clearing must not prompt")).expect("clear");
        });
    }

    /// Whichever way the settings are saved, turning on "auto" needs the system
    /// dialog. Turning it off, or saving something else while it is on, does not.
    #[test]
    fn only_turning_automatic_restacking_on_asks_and_a_no_saves_nothing() {
        use crate::engine::land_queue::PostLandRestackMode::{Auto, Off, Suggest};
        type Save = fn(
            crate::engine::land_queue::PostLandRestackMode,
            &dyn Fn(&str, &str) -> bool,
        ) -> Result<(), String>;
        let ways: [Save; 2] = [
            |mode, confirm| save_post_land_restack(mode, confirm).map(drop),
            |mode, confirm| {
                let mut next = load().unwrap();
                next.land_queue.post_land_restack = mode;
                save_confirmed(&next, confirm).map(drop)
            },
        ];
        for save in ways {
            with_temp_config(|_| {
                let saved = || load().unwrap().land_queue.post_land_restack;
                let asked = std::cell::RefCell::new(Vec::new());
                let answer = |yes: bool| {
                    let asked = &asked;
                    move |title: &str, body: &str| {
                        asked.borrow_mut().push(format!("{title} {body}"));
                        yes
                    }
                };
                assert_eq!(saved(), Suggest);
                let refused = save(Auto, &answer(false)).expect_err("a no changes nothing");
                assert!(refused.contains("not confirmed"), "{refused}");
                assert_eq!(saved(), Suggest);
                assert!(asked.borrow()[0].contains("will rewrite the branches"));

                save(Off, &answer(false)).expect("needs no question");
                assert_eq!((saved(), asked.borrow().len()), (Off, 1));
                save(Auto, &answer(true)).expect("confirmed");
                assert_eq!((saved(), asked.borrow().len()), (Auto, 2));
                save(Auto, &answer(false)).expect("it is on already");
                save(Suggest, &answer(false)).expect("needs no question");
                assert_eq!((saved(), asked.borrow().len()), (Suggest, 2));
            });
        }
    }

    /// The setting of the person's own file counts. A file that a variable points
    /// at may be anyone's, and can turn restacking down but not to automatic.
    #[test]
    fn a_redirected_settings_file_cannot_turn_automatic_restacking_on() {
        use crate::engine::land_queue::PostLandRestackMode::{Auto, Off, Suggest};
        let write = |path: &Path, mode: &str| {
            write_raw(
                path,
                &format!(r#"{{"version":1,"land_queue":{{"post_land_restack":"{mode}"}}}}"#),
            );
        };
        for variable in [TOOL_CONFIG_ENV, LEGACY_TOOL_CONFIG_ENV] {
            let serial = crate::test_support::env::env_serial();
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("elsewhere.json");
            let _env = crate::test_support::env::bind_env(&serial)
                .remove(TOOL_CONFIG_ENV)
                .remove(LEGACY_TOOL_CONFIG_ENV)
                .set(variable, &path)
                .invalidating(invalidate_cache);
            for (chosen, counts) in [("auto", Suggest), ("suggest", Suggest), ("off", Off)] {
                write(&path, chosen);
                assert_eq!(personal_post_land_restack(), counts, "{variable}: {chosen}");
            }
        }
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(TOOL_CONFIG_ENV)
            .remove(LEGACY_TOOL_CONFIG_ENV)
            .set(crate::path_layout::WAYLODE_CONFIG_DIR_ENV, dir.path())
            .invalidating(invalidate_cache);
        let own = config_path().unwrap();
        assert!(own.starts_with(dir.path()), "{}", own.display());
        write(&own, "auto");
        assert_eq!(personal_post_land_restack(), Auto);
    }

    #[test]
    fn settling_conflicts_by_rule_is_off_until_the_person_confirms_it() {
        type Save = fn(bool, &dyn Fn(&str, &str) -> bool) -> Result<(), String>;
        let ways: [Save; 2] = [
            |on, confirm| save_auto_resolve_conflicts(on, confirm).map(drop),
            |on, confirm| {
                let mut next = load().unwrap();
                next.land_queue.auto_resolve_conflicts = on;
                save_confirmed(&next, confirm).map(drop)
            },
        ];
        for save in ways {
            with_temp_config(|_| {
                let saved = || load().unwrap().land_queue.auto_resolve_conflicts;
                assert!(!saved(), "off by default");
                let refused = save(true, &|_, _| false).expect_err("a no changes nothing");
                assert!(refused.contains("not confirmed"), "{refused}");
                assert!(!saved());
                save(true, &|_, _| true).expect("confirmed");
                assert!(saved());
                save(true, &|_, _| panic!("it is on already")).unwrap();
                save(false, &|_, _| panic!("off needs no question")).unwrap();
                assert!(!saved());
            });
        }
    }

    #[test]
    fn a_redirected_or_unreadable_setting_never_settles_conflicts_by_rule() {
        let on = r#"{"version":1,"land_queue":{"auto_resolve_conflicts":true}}"#;
        for variable in [TOOL_CONFIG_ENV, LEGACY_TOOL_CONFIG_ENV] {
            let serial = crate::test_support::env::env_serial();
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("elsewhere.json");
            write_raw(&path, on);
            let _env = crate::test_support::env::bind_env(&serial)
                .remove(TOOL_CONFIG_ENV)
                .remove(LEGACY_TOOL_CONFIG_ENV)
                .set(variable, &path)
                .invalidating(invalidate_cache);
            assert!(!personal_auto_resolve_conflicts(), "{variable}");
        }
        // The person's own file, at the place no variable has named.
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let own_folder = || {
            crate::test_support::env::profile_vars(dir.path())
                .into_iter()
                .fold(
                    crate::test_support::env::bind_env(&serial)
                        .remove(TOOL_CONFIG_ENV)
                        .remove(LEGACY_TOOL_CONFIG_ENV),
                    |env, (name, value)| env.set(name, value),
                )
        };
        let env = own_folder().invalidating(invalidate_cache);
        let own = config_path().unwrap();
        fs::create_dir_all(own.parent().unwrap()).unwrap();
        assert!(own.starts_with(dir.path()), "{}", own.display());
        assert!(!personal_auto_resolve_conflicts(), "off without a file");
        for (says, counts) in [
            (on, true),
            (
                r#"{"version":1,"land_queue":{"auto_resolve_conflicts":"yes"}}"#,
                false,
            ),
            (r#"{"version":1,"land_queue":[]}"#, false),
            ("{", false),
        ] {
            write_raw(&own, says);
            invalidate_cache();
            assert_eq!(personal_auto_resolve_conflicts(), counts, "{says}");
        }
        drop(env);

        // Waylode's own variables move the settings, or keep the approvals of the
        // repositories where they are while `HOME` moves the settings.
        use crate::path_layout::{WAYLODE_CONFIG_DIR_ENV, WAYLODE_HOME_ENV, WAYLODE_STATE_DIR_ENV};
        for variable in [
            WAYLODE_CONFIG_DIR_ENV,
            WAYLODE_HOME_ENV,
            WAYLODE_STATE_DIR_ENV,
        ] {
            let moved = tempfile::TempDir::new().unwrap();
            let _env = own_folder()
                .set(variable, moved.path())
                .invalidating(invalidate_cache);
            let named = config_path().unwrap();
            fs::create_dir_all(named.parent().unwrap()).unwrap();
            write_raw(&named, on);
            assert!(land_queue().auto_resolve_conflicts, "{variable}");
            assert!(!personal_auto_resolve_conflicts(), "{variable}");
            assert!(auto_resolve_unavailable().is_some(), "{variable}");
            assert!(view().unwrap().auto_resolve_unavailable.is_some());
        }
    }

    #[test]
    fn verify_status_posting_is_off_until_a_repository_opts_in_and_an_unreadable_block_is_off() {
        with_temp_config(|path| {
            assert!(!verify_status_enabled("/a/.git").unwrap());
            set_verify_status("/a/.git", true).unwrap();
            assert!(verify_status_enabled("/a/.git").unwrap());
            assert!(!verify_status_enabled("/b/.git").unwrap(), "per repository");
            set_verify_status("/a/.git", false).unwrap();
            assert!(!verify_status_enabled("/a/.git").unwrap());
            write_raw(
                path,
                r#"{"version":1,"verify_status":{"repositories":"not a list"}}"#,
            );
            assert!(
                !verify_status_enabled("/a/.git").unwrap(),
                "a block that cannot be read never enables posting"
            );
        });
    }

    #[test]
    fn the_review_gate_is_off_until_turned_on_and_a_repository_overrides_the_default() {
        with_temp_config(|_| {
            assert!(
                !review_gate_enabled("/repo/.git").unwrap(),
                "off by default"
            );
            set_review_gate(None, Some(true)).unwrap();
            assert!(review_gate_enabled("/repo/.git").unwrap());
            set_review_gate(Some("/repo/.git"), Some(false)).unwrap();
            assert!(!review_gate_enabled("/repo/.git").unwrap());
            assert!(review_gate_enabled("/other/.git").unwrap());
            set_review_gate(Some("/repo/.git"), None).unwrap();
            assert!(
                review_gate_enabled("/repo/.git").unwrap(),
                "cleared to the default"
            );
        });
    }

    #[test]
    fn pull_request_reviews_by_manvi_are_on_only_for_a_real_true() {
        with_temp_config(|path| {
            assert!(!manvi_pr_review());
            for (raw, on) in [
                (r#"{"version":1,"manvi_pr_review":true}"#, true),
                (r#"{"version":1,"manvi_pr_review":"yes"}"#, false),
                (r#"{"version":1,"manvi_pr_review":true"#, false),
            ] {
                write_raw(path, raw);
                assert_eq!(manvi_pr_review(), on, "{raw}");
            }
            // Another setting saved from a page read while this was on.
            write_raw(path, r#"{"version":1,"manvi_pr_review":true}"#);
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(load().unwrap().cursor_command_gate);
            assert!(!manvi_pr_review(), "an old copy turned it on");
        });
    }

    #[test]
    fn threads_continue_after_a_usage_limit_only_for_a_real_true() {
        with_temp_config(|path| {
            assert!(!continue_after_usage_limit());
            for (raw, on) in [
                (r#"{"version":1,"continue_after_usage_limit":true}"#, true),
                (r#"{"version":1,"continue_after_usage_limit":"yes"}"#, false),
                (r#"{"version":1,"continue_after_usage_limit":true"#, false),
            ] {
                write_raw(path, raw);
                assert_eq!(continue_after_usage_limit(), on, "{raw}");
            }
            // Another setting saved from a page read while this was on.
            write_raw(path, r#"{"version":1,"continue_after_usage_limit":true}"#);
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(!continue_after_usage_limit(), "an old copy turned it on");
            // The page's own change is kept.
            let base = load().unwrap();
            let mut next = base.clone();
            next.continue_after_usage_limit = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(continue_after_usage_limit());
        });
    }

    #[test]
    fn a_page_saves_only_what_it_changed() {
        with_temp_config(|path| {
            // What the person set since the page read its copy, one per kind.
            let since = [
                r#""agent_launch":{"command_deny_rules":["rm -rf /"]}"#,
                r#""agent_defaults":{"permission":{"codex":"ask"}}"#,
                r#""ci_watch":{"mavi_branches":false}"#,
                r#""manvi_steward":{"enabled":false,"clean_critical":false}"#,
                r#""verify_status":{"repositories":[]}"#,
                r#""agent_starts":{"hold_to_caller":true}"#,
                r#""host_load":{"enabled":false}"#,
                r#""mcp":{"terminal":false,"delegation":false}"#,
                r#""agent_git_wrapper":false"#,
            ];
            // The page's copy: older, with all of that the other way round.
            let old = r#"{"version":1,
                "agent_defaults":{"permission":{"codex":"bypass"}},
                "agent_starts":{"hold_to_caller":false},
                "ci_watch":{"mavi_branches":true},
                "manvi_steward":{"enabled":true,"clean_critical":true},
                "verify_status":{"repositories":["/work/app"]},
                "mcp":{"terminal":true,"delegation":true},
                "agent_git_wrapper":true}"#;
            write_raw(path, old);
            let base = load().unwrap();
            for setting in since {
                write_raw(path, &format!(r#"{{"version":1,{setting}}}"#));
                let own = read_disk(path).unwrap();
                let mut next = base.clone();
                next.cursor_command_gate = true;
                save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
                let mut expected = own;
                expected.cursor_command_gate = true;
                assert_eq!(read_disk(path).unwrap(), expected, "{setting}");
            }
        });
    }

    #[test]
    fn a_page_that_changes_one_field_of_a_block_leaves_the_others_as_they_are_on_disk() {
        with_temp_config(|path| {
            // The page read the defaults, so its copy has no such block at all.
            write_raw(path, r#"{"version":1}"#);
            let base = load().unwrap();
            write_raw(
                path,
                r#"{"version":1,"mcp":{"terminal":false},
                    "agent_starts":{"hold_to_caller":false,"per_minute":3},
                    "agent_launch":{"command_deny_rules":["rm -rf /"]}}"#,
            );
            let mut next = base.clone();
            next.mcp.delegation = !base.mcp.delegation;
            next.agent_starts.limits = !base.agent_starts.limits;
            next.agent_launch.max_live_runs = Some(4);
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            let saved = read_disk(path).unwrap();
            assert_eq!(saved.mcp.delegation, next.mcp.delegation);
            assert!(!saved.mcp.terminal);
            assert_eq!(saved.agent_starts.limits, next.agent_starts.limits);
            assert!(!saved.agent_starts.hold_to_caller);
            assert_eq!(saved.agent_starts.per_minute, Some(3));
            assert_eq!(saved.agent_launch.max_live_runs, Some(4));
            assert_eq!(saved.agent_launch.command_deny_rules.len(), 1);
        });
    }

    #[test]
    fn comparing_settings_changes_none_of_them() {
        let default = ToolConfig::default();
        assert_eq!(
            keep_unedited_values(&default, &default, &default).unwrap(),
            default
        );
        with_temp_config(|path| {
            write_raw(path, r#"{"version":1}"#);
            let base = load().unwrap();
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            // The disk limits still follow the machine: none was written down.
            assert!(read_disk(path).unwrap().host_load_thresholds.disk_auto);
            let stored: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("host_load_thresholds").is_none(), "{stored}");
        });
    }

    #[test]
    fn a_page_that_changes_one_field_of_a_block_written_sparsely_keeps_the_others() {
        with_temp_config(|path| {
            write_raw(path, r#"{"version":1}"#);
            let base = load().unwrap();
            write_raw(path, r#"{"version":1,"host_load_leases":{"mode":"off"}}"#);
            let own = read_disk(path).unwrap();
            let mut next = base.clone();
            next.host_load_leases.slots += 1;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            let saved = read_disk(path).unwrap().host_load_leases;
            assert_eq!(saved.slots, next.host_load_leases.slots);
            assert_eq!(saved.mode, own.host_load_leases.mode);
            assert_ne!(saved.mode, base.host_load_leases.mode, "it was turned off");
        });
    }

    #[test]
    fn a_page_can_still_turn_a_setting_back_to_its_default() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"agent_git_wrapper":true,"ci_watch":{"mavi_branches":true},
                    "a_newer_setting":7}"#,
            );
            let base = load().unwrap();
            let mut next = base.clone();
            next.agent_git_wrapper = false;
            next.ci_watch = CiWatchSettings::default();
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            let saved = read_disk(path).unwrap();
            assert!(!saved.agent_git_wrapper);
            assert!(!saved.ci_watch.mavi_branches);
            assert_eq!(saved.unknown["a_newer_setting"], 7, "kept as it was");
        });
    }

    #[test]
    fn an_old_copy_asks_about_nothing_the_page_did_not_change() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"land_queue":{"post_land_restack":"auto"}}"#,
            );
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|title, _| panic!("asked: {title}")).unwrap();
            let saved = read_disk(path).unwrap();
            assert!(saved.cursor_command_gate);
            assert_eq!(saved.land_queue, LandQueueSettings::default());
        });
    }

    #[test]
    fn the_git_wrapper_is_on_only_for_a_real_true() {
        with_temp_config(|path| {
            assert!(!agent_git_wrapper(), "off by default");
            for (raw, on) in [
                (r#"{"version":1,"agent_git_wrapper":true}"#, true),
                (r#"{"version":1,"agent_git_wrapper":1}"#, false),
                (r#"{"version":1,"agent_git_wrapper":true"#, false),
            ] {
                write_raw(path, raw);
                assert_eq!(agent_git_wrapper(), on, "{raw}");
            }
            // Another setting saved from a page read while this was on.
            write_raw(path, r#"{"version":1,"agent_git_wrapper":true}"#);
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(!agent_git_wrapper(), "an old copy turned it on");
        });
    }

    #[test]
    fn conversations_are_indexed_only_for_a_real_true() {
        with_temp_config(|path| {
            assert!(!mavi_conversation_index());
            for (raw, on) in [
                (r#"{"version":1,"mavi_conversation_index":true}"#, true),
                (r#"{"version":1,"mavi_conversation_index":"yes"}"#, false),
                (r#"{"version":1,"mavi_conversation_index":true"#, false),
            ] {
                write_raw(path, raw);
                assert_eq!(mavi_conversation_index(), on, "{raw}");
            }
            // Another setting saved from a page read while this was on.
            write_raw(path, r#"{"version":1,"mavi_conversation_index":true}"#);
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(!mavi_conversation_index(), "an old copy turned it on");
        });
    }

    #[test]
    fn mavi_offers_manvi_threads_only_for_a_real_true() {
        with_temp_config(|path| {
            assert!(!mavi_manvi_threads());
            for (raw, on) in [
                (r#"{"version":1,"mavi_manvi_threads":true}"#, true),
                (r#"{"version":1,"mavi_manvi_threads":1}"#, false),
                (r#"{"version":1,"mavi_manvi_threads":true"#, false),
            ] {
                write_raw(path, raw);
                assert_eq!(mavi_manvi_threads(), on, "{raw}");
            }
            // Another setting saved from a page read while this was on.
            write_raw(path, r#"{"version":1,"mavi_manvi_threads":true}"#);
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(!mavi_manvi_threads(), "an old copy turned it on");
        });
    }

    #[test]
    fn mavi_reaches_ssh_hosts_in_new_ways_only_for_a_real_true() {
        type Read = fn() -> bool;
        for (name, read) in [
            ("mavi_remote_agents", mavi_remote_agents as Read),
            ("mavi_remote_files", mavi_remote_files as Read),
        ] {
            with_temp_config(|path| {
                assert!(!read(), "{name} is off by default");
                for (value, on) in [("true", true), ("1", false), ("\"true\"", false)] {
                    write_raw(path, &format!(r#"{{"version":1,"{name}":{value}}}"#));
                    assert_eq!(read(), on, "{name}: {value}");
                }
                write_raw(path, &format!(r#"{{"version":1,"{name}":true"#));
                assert!(!read(), "{name}: a file that cannot be read");
                // Another setting saved from a page read while this was on.
                write_raw(path, &format!(r#"{{"version":1,"{name}":true}}"#));
                let base = load().unwrap();
                write_raw(path, r#"{"version":1}"#);
                let mut next = base.clone();
                next.cursor_command_gate = true;
                save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
                assert!(!read(), "{name}: an old copy turned it on");
            });
        }
    }

    /// Each widens what the page can reach on a host, so turning one on needs the
    /// system dialog, and a no saves nothing. Turning one off does not.
    #[test]
    fn turning_on_more_on_ssh_hosts_needs_a_yes_the_page_cannot_give() {
        type Pick = fn(&mut ToolConfig) -> &mut bool;
        let settings: [(Pick, &str); 2] = [
            (|cfg| &mut cfg.mavi_remote_agents, "Codex and custom agents"),
            (|cfg| &mut cfg.mavi_remote_files, "read files"),
        ];
        for (pick, about) in settings {
            with_temp_config(|_| {
                let asked = std::cell::RefCell::new(Vec::new());
                let save = |on: bool, with_base: bool, yes: bool| {
                    let base = load().unwrap();
                    let mut next = base.clone();
                    *pick(&mut next) = on;
                    save_confirmed_from(&next, with_base.then_some(&base), &|title, body| {
                        asked.borrow_mut().push(format!("{title} {body}"));
                        yes
                    })
                };
                let saved = || *pick(&mut load().unwrap());
                for with_base in [true, false] {
                    asked.borrow_mut().clear();
                    let refused = save(true, with_base, false).expect_err("a no");
                    assert!(refused.contains("not confirmed"), "{refused}");
                    assert!(!saved(), "a no saves nothing");
                    assert!(asked.borrow()[0].contains(about), "{asked:?}");
                    // Whose word it is that a step is asked about.
                    assert_eq!(
                        asked.borrow()[0].contains("A custom agent decides itself what it asks"),
                        about == "Codex and custom agents",
                        "{asked:?}"
                    );
                    save(true, with_base, true).expect("confirmed");
                    assert_eq!((saved(), asked.borrow().len()), (true, 2));
                    save(true, with_base, false).expect("it is on already");
                    save(false, with_base, false).expect("off needs no question");
                    assert_eq!((saved(), asked.borrow().len()), (false, 2));
                }
            });
        }
    }

    #[test]
    fn mavi_mcp_actions_and_user_commands_need_a_real_true() {
        with_temp_config(|path| {
            let both = || (mavi_mcp_actions(), mavi_user_commands());
            assert_eq!(both(), (false, false));
            for (raw, on) in [
                (r#"{"version":1,"mavi_mcp_actions":true}"#, (true, false)),
                (r#"{"version":1,"mavi_user_commands":true}"#, (false, true)),
                (
                    r#"{"version":1,"mavi_mcp_actions":1,"mavi_user_commands":"yes"}"#,
                    (false, false),
                ),
                (r#"{"version":1,"mavi_mcp_actions":true"#, (false, false)),
            ] {
                write_raw(path, raw);
                assert_eq!(both(), on, "{raw}");
            }
            // Another setting saved from a page read while these were on.
            write_raw(
                path,
                r#"{"version":1,"mavi_mcp_actions":true,"mavi_user_commands":true}"#,
            );
            let base = load().unwrap();
            write_raw(path, r#"{"version":1}"#);
            let mut next = base.clone();
            next.cursor_command_gate = true;
            save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert_eq!(both(), (false, false), "an old copy turned them on");
        });
    }

    #[test]
    fn automatic_ai_review_is_off_until_a_destination_is_confirmed_for_the_repository() {
        with_temp_config(|path| {
            assert!(!any_ai_review_ended_runs());
            let route = AiReviewRoute {
                provider: "anthropic".into(),
                model: "m".into(),
                destination: "Claude API via Manvi".into(),
            };
            set_ai_review_ended_runs("/repo/.git", Some(route.clone())).unwrap();
            assert_eq!(ai_review_ended_runs("/repo/.git").unwrap(), Some(route));
            assert_eq!(ai_review_ended_runs("/other/.git").unwrap(), None);
            set_ai_review_ended_runs("/repo/.git", None).unwrap();
            assert!(!any_ai_review_ended_runs());
            assert!(!fs::read_to_string(path)
                .unwrap()
                .contains("ai_review_ended_runs"));
            // Neither a bare switch nor a broken file is a confirmation.
            for raw in [
                r#"{"version":1,"ai_review_ended_runs":true}"#,
                r#"{"version":1,"ai_review_ended_runs":{"/repo/.git":true}}"#,
                r#"{"version":1,"ai_review_ended_runs":{"/repo/.git":{"model":"m"}}}"#,
                "{",
            ] {
                write_raw(path, raw);
                assert!(!any_ai_review_ended_runs(), "{raw}");
            }
        });
    }

    #[test]
    fn a_page_saving_a_config_never_turns_automatic_ai_review_on() {
        with_temp_config(|path| {
            let route = AiReviewRoute {
                provider: "anthropic".into(),
                model: "m".into(),
                destination: "Claude API via Manvi".into(),
            };
            set_ai_review_ended_runs("/repo/.git", Some(route)).unwrap();
            let on = load().unwrap();
            set_ai_review_ended_runs("/repo/.git", None).unwrap();
            let off = load().unwrap();
            save_confirmed_from(&on, Some(&off), &|_, _| true).unwrap();
            assert!(!any_ai_review_ended_runs(), "an old copy turned it on");
            write_raw(path, "{ not json");
            save_confirmed(&on, &|_, _| true).unwrap();
            assert!(!any_ai_review_ended_runs(), "a broken file turned it on");
        });
    }

    /// An unreadable gate setting is an error, never "off", and saving any
    /// other setting writes it back as it was rather than as the default.
    #[test]
    fn an_unreadable_review_gate_fails_closed_and_survives_an_unrelated_save() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"review_gate":{"default_on":"yes please"}}"#,
            );
            assert!(review_gate_enabled("/repo/.git").is_err());
            assert!(set_review_gate(None, Some(false)).is_err());
            set_lappi_settings(LappiSettings {
                ask_on_ambiguous_commit_type: true,
                ask_on_pr_triage: false,
                record_caller_data: false,
                ..Default::default()
            })
            .unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["review_gate"]["default_on"], "yes please");
            assert!(review_gate_enabled("/repo/.git").is_err());
        });
    }

    fn features_of(path: &Path) -> serde_json::Value {
        let stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        stored["features"].clone()
    }

    #[test]
    fn features_everything_is_enabled_when_the_block_is_absent() {
        with_temp_config(|path| {
            write_raw(path, r#"{"version":1}"#);
            assert!(feature_enabled("bg:ci-watch"));
            let view = features_view();
            assert!(view.disabled.is_empty() && !view.unreadable && view.error.is_none());
            assert_eq!(
                view.known_background,
                ["bg:ci-watch", "bg:devmap-live-refresh"]
            );
        });
    }

    #[test]
    fn features_a_valid_block_disables_exactly_its_ids_and_round_trips() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"features":{"disabled":["view:mavi","bg:ci-watch"]}}"#,
            );
            assert!(!feature_enabled("bg:ci-watch"));
            assert!(feature_enabled("bg:devmap-live-refresh"));
            set_features(vec!["bg:devmap-live-refresh".into()]).unwrap();
            assert!(feature_enabled("bg:ci-watch"));
            assert!(!feature_enabled("bg:devmap-live-refresh"));
            assert_eq!(
                features_of(path),
                serde_json::json!({"disabled": ["bg:devmap-live-refresh"]})
            );
            set_features(Vec::new()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(
                stored.get("features").is_none(),
                "an empty list is the default and is not written"
            );
        });
    }

    #[test]
    fn features_pinned_ids_are_kept_but_never_reported_as_off() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"features":{"disabled":["view:work","view:mavi","section:insights:pulse"]}}"#,
            );
            assert_eq!(features_view().disabled, ["view:mavi"]);
            set_features(vec!["view:work".into(), "bg:ci-watch".into()]).unwrap();
            assert_eq!(features_view().disabled, ["bg:ci-watch"]);
            assert_eq!(
                features_of(path),
                serde_json::json!({"disabled": ["view:work", "bg:ci-watch"]}),
                "the file keeps what was written"
            );
        });
    }

    #[test]
    fn features_a_malformed_block_keeps_other_fields_and_fails_open() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/opt/devmap"},"features":{"disabled":"bg:ci-watch"}}"#,
            );
            assert_eq!(
                load().unwrap().devmap.binary.as_deref(),
                Some("/opt/devmap")
            );
            assert!(
                feature_enabled("bg:ci-watch"),
                "unreadable enables everything"
            );
            let view = features_view();
            assert!(view.unreadable && view.disabled.is_empty());
            assert!(view.error.is_some());
        });
    }

    #[test]
    fn features_an_unreadable_block_refuses_a_save_and_survives_an_unrelated_one() {
        with_temp_config(|path| {
            write_raw(path, r#"{"version":1,"features":{"disabled":[7]}}"#);
            assert!(set_features(vec!["bg:ci-watch".into()]).is_err());
            set_lappi_settings(LappiSettings {
                ask_on_ambiguous_commit_type: true,
                ask_on_pr_triage: false,
                record_caller_data: false,
                ..Default::default()
            })
            .unwrap();
            invalidate_cache();
            assert_eq!(features_of(path), serde_json::json!({"disabled": [7]}));
            assert!(features_view().unreadable);
        });
    }

    #[test]
    fn features_out_of_bounds_blocks_are_unreadable_and_saves_are_refused() {
        with_temp_config(|path| {
            let ids = |count: usize| -> Vec<String> {
                (0..count)
                    .map(|n| {
                        format!(
                            "view:{}{}",
                            (b'a' + (n / 26) as u8) as char,
                            (b'a' + (n % 26) as u8) as char
                        )
                    })
                    .collect()
            };
            let many = ids(65);
            for bad in [
                vec!["bg:ci-watch".to_string(), "bg:ci-watch".to_string()],
                vec!["BG:ci-watch".to_string()],
                vec!["view:".to_string()],
                vec!["section:work".to_string()],
                vec!["section:work:over-view".to_string()],
                vec![format!("bg:{}", "a".repeat(62))],
                many,
            ] {
                assert!(set_features(bad.clone()).is_err(), "{bad:?}");
                let block = serde_json::json!({"version":1,"features":{"disabled":bad}});
                write_raw(path, &block.to_string());
                assert!(features_view().unreadable, "{block}");
                assert!(feature_enabled("bg:ci-watch"));
            }
            let at_limit = vec![format!("bg:{}", "a".repeat(61))];
            write_raw(path, r#"{"version":1}"#);
            set_features(at_limit).unwrap();
            set_features(ids(64)).unwrap();
            assert_eq!(features_view().disabled.len(), 64);
        });
    }

    #[test]
    fn features_surface_and_hide_ids_have_their_own_shape() {
        with_temp_config(|_path| {
            set_features(vec![
                "surface:fleet".into(),
                "hide:host-load".into(),
                "bg:ci-watch".into(),
            ])
            .unwrap();
            assert_eq!(
                features_view().disabled,
                ["surface:fleet", "hide:host-load", "bg:ci-watch"]
            );
            for known in KNOWN_SURFACE_FEATURES.iter().chain(KNOWN_HIDE_FEATURES) {
                validate_feature_id(known).unwrap();
            }
            for bad in [
                "surface:",
                "hide:",
                "hide:host_load",
                "surface:Fleet",
                "surface:fleet:x",
                "hide:-",
                "surface:--",
                "bg:-",
                "hide:1",
                "Hide:terminal",
                "surfaces:fleet",
            ] {
                assert!(set_features(vec![bad.to_string()]).is_err(), "{bad}");
            }
        });
    }

    fn refused(tool: &str, mcp: &McpFamilySettings) -> Option<&'static str> {
        mcp_gate_refusal(mcp_tool_gate(tool)?, mcp).map(McpFamily::key)
    }

    #[test]
    fn mcp_refusal_names_the_family_and_ignores_ungated_tools() {
        let mut mcp = McpFamilySettings::default();
        assert_eq!(refused("devmap_search", &mcp), None);
        mcp.devmap = false;
        mcp.terminal = false;
        assert_eq!(refused("devmap_search", &mcp), Some("devmap"));
        assert_eq!(refused("waylode_codeintel_status", &mcp), Some("devmap"));
        assert_eq!(refused("waylode_terminal_spawn", &mcp), Some("terminal"));
        assert_eq!(refused("waylode_worktree_create", &mcp), None);
        assert_eq!(refused("waylode_status", &mcp), None);
        assert_eq!(refused("waylode_agent_send", &mcp), None);
    }

    #[test]
    fn mavi_branches_are_watched_only_when_the_file_says_so_and_can_be_read() {
        for (block, on) in [
            ("", false),
            (r#","ci_watch":{"mavi_branches":true}"#, true),
            (r#","ci_watch":{"mavi_branches":false}"#, false),
            (r#","ci_watch":{"mavi_branches":"yes"}"#, false),
            (r#","ci_watch":true"#, false),
        ] {
            let cfg = parse_config(&format!(r#"{{"version":1{block}}}"#)).unwrap();
            assert_eq!(cfg.ci_watch.mavi_branches, on, "{block}");
        }
        // Off is not written, so nobody's file grows a block they never set.
        let plain = serde_json::to_value(ToolConfig::default()).unwrap();
        assert!(plain.get("ci_watch").is_none());
    }

    #[test]
    fn the_launch_guard_defaults_on_and_preserves_explicit_opt_out() {
        for (field, on) in [
            ("", true),
            (r#","launch_guard":true"#, true),
            (r#","launch_guard":false"#, false),
            (r#","launch_guard":"yes""#, true),
            (r#","launch_guard":"no""#, true),
        ] {
            let cfg = parse_config(&format!(r#"{{"version":1{field}}}"#)).unwrap();
            assert_eq!(cfg.launch_guard, on, "{field}");
        }
        // Default `true` is omitted from serialized JSON; explicit `false` is kept.
        let plain = serde_json::to_value(ToolConfig::default()).unwrap();
        assert!(plain.get("launch_guard").is_none());
        let opted_out = ToolConfig {
            launch_guard: false,
            ..ToolConfig::default()
        };
        let opted_out_json = serde_json::to_value(opted_out).unwrap();
        assert_eq!(
            opted_out_json.get("launch_guard"),
            Some(&serde_json::json!(false))
        );
    }

    #[test]
    fn launch_guard_with_notice_reports_config_read_errors_and_keeps_default_on() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("tools.json");
        std::fs::write(&config, "{ not valid json").unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(TOOL_CONFIG_ENV, &config)
            .invalidating(invalidate_cache);
        invalidate_cache();

        let setting = launch_guard_with_notice();
        assert!(setting.enabled, "read error should keep default-on guard");
        let problem = setting
            .problem
            .expect("config read error must emit a startup notice");
        assert!(
            problem.contains("tools.json"),
            "notice should name tools.json: {problem}"
        );
    }

    #[test]
    fn the_cursor_command_gate_is_on_only_for_a_real_true() {
        for (field, on) in [
            ("", false),
            (r#","cursor_command_gate":true"#, true),
            (r#","cursor_command_gate":false"#, false),
            (r#","cursor_command_gate":"yes""#, false),
            (r#","cursor_command_gate":1"#, false),
        ] {
            let cfg = parse_config(&format!(r#"{{"version":1{field}}}"#)).unwrap();
            assert_eq!(cfg.cursor_command_gate, on, "{field}");
        }
        let plain = serde_json::to_value(ToolConfig::default()).unwrap();
        assert!(plain.get("cursor_command_gate").is_none());
    }

    #[test]
    fn agent_starts_are_held_unless_the_file_says_false() {
        for (field, held) in [
            ("", true),
            (r#","agent_starts":null"#, true),
            (r#","agent_starts":{}"#, true),
            (r#","agent_starts":{"limits":true}"#, true),
            (r#","agent_starts":{"hold_to_caller":false}"#, false),
            (r#","agent_starts":{"hold_to_caller":true}"#, true),
            // There, and not readable: the person meant to restrict something.
            (r#","agent_starts":{"hold_to_caller":"yes"}"#, true),
            (r#","agent_starts":true"#, true),
        ] {
            let cfg = parse_config(&format!(r#"{{"version":1{field}}}"#)).unwrap();
            assert_eq!(cfg.agent_starts.holds_to_caller(), held, "{field}");
        }
        for (block, minute, checks) in [
            (r#"{"per_minute":1,"checks_per_card":1}"#, None, None),
            (r#"{"limits":false}"#, None, None),
            (r#"{"limits":true}"#, Some(6), Some(3)),
            (
                r#"{"limits":true,"per_minute":0,"checks_per_card":9999}"#,
                Some(1),
                Some(100),
            ),
            // A block nobody can read has the limits on, at the usual numbers.
            (r#"{"limits":true,"per_minute":"ten"}"#, Some(6), Some(3)),
            (r#"{"limits":"no"}"#, Some(6), Some(3)),
        ] {
            let cfg = parse_config(&format!(r#"{{"version":1,"agent_starts":{block}}}"#)).unwrap();
            let limits = cfg.agent_starts.start_limits();
            assert_eq!(limits.map(|limits| limits.per_minute), minute, "{block}");
            assert_eq!(cfg.agent_starts.check_limit(), checks, "{block}");
        }
        let plain = serde_json::to_value(ToolConfig::default()).unwrap();
        assert!(plain.get("agent_starts").is_none());
        with_temp_config(|path| {
            assert!(agent_starts().holds_to_caller(), "no file");
            write_raw(path, "{ not json");
            assert!(agent_starts().holds_to_caller(), "a file nobody can read");
            // The person's "off" outlives a save of something else.
            write_raw(
                path,
                r#"{"version":1,"agent_starts":{"hold_to_caller":false}}"#,
            );
            set_turn_checkpoints_enabled(true).unwrap();
            assert!(!agent_starts().holds_to_caller(), "still off");
            let stored: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["agent_starts"]["hold_to_caller"], false);
            // An unrelated save leaves a block nobody could read as it was.
            write_raw(
                path,
                r#"{"version":1,"agent_starts":{"hold_to_caller":"yes"}}"#,
            );
            assert!(agent_starts().holds_to_caller());
            set_turn_checkpoints_enabled(true).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["agent_starts"]["hold_to_caller"], "yes");
        });
    }

    #[test]
    fn delegation_by_agents_is_off_unless_the_file_says_so_and_can_be_read() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(TOOL_CONFIG_ENV, &file)
            .invalidating(invalidate_cache);
        let with = |text: Option<&str>| {
            match text {
                Some(text) => std::fs::write(&file, text).unwrap(),
                None => drop(std::fs::remove_file(&file)),
            }
            invalidate_cache();
            agents_may_delegate()
        };
        assert!(!with(None), "no file");
        assert!(!with(Some(r#"{"version":1}"#)), "not named");
        assert!(!with(Some(r#"{"version":1,"mcp":{"terminal":true}}"#)));
        assert!(with(Some(r#"{"version":1,"mcp":{"delegation":true}}"#)));
        assert!(!with(Some(r#"{"version":1,"mcp":{"delegation":false}}"#)));
        assert!(!with(Some("{ not json")), "unreadable");
        assert!(
            !with(Some(r#"{"version":1,"mcp":{"delegation":"true"}}"#)),
            "text is not a switch turned on"
        );
        assert!(
            !with(Some(
                r#"{"version":1,"mcp":{"delegation":true,"terminal":false}}"#
            )),
            "it needs the terminal family"
        );
        let said = mcp_tool_refusal("waylode_thread_stop").unwrap();
        assert!(said.contains("'terminal' tool family"), "{said}");
        with(Some(r#"{"version":1}"#));
        let said = mcp_tool_refusal("waylode_thread_delegate").unwrap();
        assert!(said.contains(r#""mcp": {"delegation": true}"#), "{said}");
    }

    #[test]
    fn the_awake_family_starts_off_even_for_a_config_written_before_it_existed() {
        let defaults = McpFamilySettings::default();
        assert!(!defaults.awake);
        assert_eq!(refused("waylode_awake_session", &defaults), Some("awake"));
        // Read-only status stays ungated whatever the family says.
        assert_eq!(refused("waylode_awake_status", &defaults), None);
        assert_eq!(
            mcp_tool_gate("waylode_awake_status"),
            Some(McpGate::Ungated(
                "host-wide Keep Awake state, like waylode_host_load: no repository capability to switch off"
            ))
        );

        // An `mcp` block that names other families but not `awake` (every
        // tools.json saved before the family existed) leaves it off.
        let older = parse_config(r#"{"version":1,"mcp":{"devmap":false}}"#).unwrap();
        assert!(!older.mcp.awake);
        assert!(!older.mcp.devmap);
        assert!(older.mcp.terminal, "a family that starts on stays on");
        let enabled = parse_config(r#"{"version":1,"mcp":{"awake":true}}"#).unwrap();
        assert!(enabled.mcp.awake);
        assert_eq!(refused("waylode_awake_session", &enabled.mcp), None);

        // The refusal tells the person to switch it on, not that something
        // switched it off.
        let message = refusal_message("tool", "waylode_awake_session", McpFamily::Awake);
        assert!(
            message.contains("off until it is enabled")
                && message.contains("\"awake\": true")
                && message.contains("tools.json"),
            "{message}"
        );
        let message = refusal_message("tool", "devmap_search", McpFamily::Devmap);
        assert!(message.contains("\"devmap\": false"), "{message}");
    }

    #[test]
    fn tools_that_do_a_switched_off_familys_work_are_refused_with_it() {
        let mcp = McpFamilySettings {
            worktrees: false,
            ..McpFamilySettings::default()
        };
        for tool in [
            "waylode_kickoff_agent",
            "waylode_session_teardown",
            "waylode_checkpoint_restore",
            "waylode_stack_restack",
            "waylode_claim_transfer",
            "waylode_land_proposals",
            "waylode_resolve_conflicts",
            "waylode_worktree_merge",
        ] {
            assert_eq!(refused(tool, &mcp), Some("worktrees"), "{tool}");
        }
        // A tool that needs two families is refused when either one is off.
        let terminal_off = McpFamilySettings {
            terminal: false,
            ..McpFamilySettings::default()
        };
        assert_eq!(
            refused("waylode_kickoff_agent", &terminal_off),
            Some("terminal")
        );
        assert_eq!(
            refused("waylode_session_teardown", &terminal_off),
            Some("terminal")
        );
        let tasks_off = McpFamilySettings {
            tasks: false,
            ..McpFamilySettings::default()
        };
        assert_eq!(refused("waylode_add_task", &tasks_off), Some("tasks"));
        assert_eq!(refused("waylode_kickoff_agent", &tasks_off), None);
    }

    #[test]
    fn a_refused_facet_says_which_family_to_switch_back_on_and_ungated_ones_never_refuse() {
        let mut mcp = McpFamilySettings::default();
        assert_eq!(mcp_resource_refusal_with("insights", &mcp), None);
        mcp.insights = false;
        let message = mcp_resource_refusal_with("insights", &mcp).unwrap();
        assert!(
            message.contains("'insights'") && message.contains("tools.json"),
            "{message}"
        );
        assert_eq!(mcp_resource_refusal_with("status", &mcp), None);
        assert_eq!(mcp_resource_refusal_with("tasks", &mcp), None);
    }

    #[test]
    fn resource_facets_answer_to_the_family_that_serves_the_same_document() {
        let mcp = McpFamilySettings {
            insights: false,
            tasks: false,
            devmap: false,
            worktrees: false,
            ..McpFamilySettings::default()
        };
        for (facet, family) in [
            ("insights", "insights"),
            ("collisions", "insights"),
            ("ledger", "insights"),
            ("tasks", "tasks"),
            ("codeintel", "devmap"),
            ("blast", "devmap"),
            ("radar", "worktrees"),
        ] {
            let gate = mcp_resource_gate(facet).expect(facet);
            assert_eq!(
                mcp_gate_refusal(gate, &mcp).map(McpFamily::key),
                Some(family),
                "{facet}"
            );
        }
        for facet in ["status", "peers", "threads", "handoffs"] {
            let gate = mcp_resource_gate(facet).expect(facet);
            assert_eq!(mcp_gate_refusal(gate, &mcp), None, "{facet}");
        }
        assert_eq!(mcp_resource_gate("not_a_facet"), None);
    }

    #[test]
    fn features_an_unknown_well_formed_id_is_kept_and_ignored() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"features":{"disabled":["bg:from-the-future"],"later":true}}"#,
            );
            assert!(feature_enabled("bg:ci-watch"));
            assert!(!features_view().unreadable);
            set_features(vec!["bg:from-the-future".into(), "bg:ci-watch".into()]).unwrap();
            assert_eq!(
                features_of(path),
                serde_json::json!({"disabled": ["bg:from-the-future", "bg:ci-watch"], "later": true})
            );
            assert!(!feature_enabled("bg:ci-watch"));
        });
    }

    /// The host-load kill switch is on until turned off, is written only
    /// when it differs from that, and a malformed block degrades to on
    /// without costing the file's other settings.
    #[test]
    fn the_host_load_switch_is_on_by_default_and_survives_a_malformed_block() {
        with_temp_config(|path| {
            assert!(host_load_settings().enabled, "on by default");
            set_host_load_settings(HostLoadSettings {
                enabled: false,
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            assert!(!host_load_settings().enabled);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["host_load"]["enabled"], false);
            set_host_load_settings(HostLoadSettings::default()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(
                stored.get("host_load").is_none(),
                "the default is not written"
            );

            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"host_load":{"enabled":"nope"}}"#,
            );
            assert!(host_load_settings().enabled);
            assert_eq!(
                load().map(|c| c.devmap.binary).unwrap_or_default(),
                Some("/tmp/fake".to_owned())
            );
        });
    }

    /// The profile is `auto` for a tools.json written before it existed,
    /// round-trips when chosen as the top-level `host_load_profile` (never
    /// inside `host_load`, which `write_host_load` limits to the two switches),
    /// survives a later save of another setting, is not written while `auto`,
    /// and an unrecognised value reads as `auto` without costing any other
    /// setting.
    #[test]
    fn the_host_load_profile_defaults_to_auto_and_round_trips() {
        use crate::sysload::ProfileChoice;
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"host_load":{"enabled":false,"govern_launches":false}}"#,
            );
            let old = host_load_settings();
            assert_eq!(
                old.profile,
                ProfileChoice::Auto,
                "an old file reads as auto"
            );
            assert!(
                !old.enabled && !old.govern_launches,
                "its other switches survive"
            );

            set_host_load_settings(HostLoadSettings {
                profile: ProfileChoice::Compact,
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            assert_eq!(host_load_settings().profile, ProfileChoice::Compact);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["host_load_profile"], "compact");
            assert!(
                stored.get("host_load").is_none(),
                "the profile never rides inside the block an older build reads strictly"
            );
            // Another setting saved later keeps it.
            set_host_load_settings(HostLoadSettings {
                govern_launches: false,
                ..host_load_settings()
            })
            .unwrap();
            invalidate_cache();
            assert_eq!(host_load_settings().profile, ProfileChoice::Compact);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                stored["host_load"],
                serde_json::json!({"enabled": true, "govern_launches": false})
            );

            set_host_load_settings(HostLoadSettings::default()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(
                stored.get("host_load").is_none() && stored.get("host_load_profile").is_none(),
                "auto is the default and is not written"
            );

            for raw in [r#""tiny""#, "7", r#"{"tier":"compact"}"#] {
                write_raw(
                    path,
                    &format!(
                        r#"{{"version":1,"host_load":{{"enabled":false}},"host_load_profile":{raw}}}"#
                    ),
                );
                let unknown = host_load_settings();
                assert_eq!(unknown.profile, ProfileChoice::Auto, "{raw}");
                assert!(
                    !unknown.enabled,
                    "an unknown profile ({raw}) costs no other setting"
                );
            }
        });
    }

    /// The thresholds ride beside the switches over IPC but are stored as a
    /// top-level `host_load_thresholds` key holding only what differs from the
    /// defaults. Nothing goes inside `host_load`, whose strict reader in an
    /// older build would discard the block (and `enabled` with it); an older
    /// build keeps the top-level key as an unknown one.
    #[test]
    fn host_load_thresholds_round_trip_beside_the_switches_and_outside_their_block() {
        use crate::sysload::{InputMode, Thresholds};
        with_temp_config(|path| {
            let mut thresholds = Thresholds::default();
            thresholds.swap.mode = InputMode::Shed;
            thresholds.disk_auto = false;
            thresholds.disk.severe_at = 5.0;
            set_host_load_settings(HostLoadSettings {
                enabled: false,
                thresholds: thresholds.clone(),
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            let loaded = host_load_settings();
            assert!(!loaded.enabled);
            assert_eq!(loaded.thresholds, thresholds);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                stored["host_load"],
                serde_json::json!({"enabled": false, "govern_launches": true})
            );
            let keys: Vec<_> = stored["host_load_thresholds"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            let mut keys = keys;
            keys.sort();
            assert_eq!(keys, ["disk", "swap"], "only what differs is written");

            // Back to defaults writes neither key.
            set_host_load_settings(HostLoadSettings::default()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("host_load").is_none());
            assert!(stored.get("host_load_thresholds").is_none());

            // Thresholds alone differ: the switches block is still not written.
            set_host_load_settings(HostLoadSettings {
                thresholds,
                ..HostLoadSettings::default()
            })
            .unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("host_load").is_none());
            assert!(stored.get("host_load_thresholds").is_some());
        });
    }

    /// The disk guards (fill-rate horizon, coverage headroom) are stored as a
    /// top-level `host_load_disk_guard` key of their own, because a build that
    /// predates them rewrites `host_load_thresholds` from the keys it knows and
    /// would drop these; and the automatic disk floors survive a round trip
    /// through Settings that never touched them.
    #[test]
    fn the_disk_guards_have_their_own_key_and_automatic_floors_survive_a_settings_round_trip() {
        use crate::sysload::{InputMode, Reading};
        with_temp_config(|path| {
            let mut settings = host_load_settings();
            assert!(settings.thresholds.disk_auto);
            // What Settings shows is what the governor decides on: resolved.
            let shown = settings.thresholds.disk;
            // Literal floors for a stated memory size, so this cannot agree
            // with itself by running the same function twice.
            let gib = |n: u64| Reading::Value(n << 30);
            for (ram_gib, elevated, severe) in [
                (8, 20.0, 10.0),
                (32, 20.0, 10.0),
                (64, 32.0, 16.0),
                (128, 64.0, 32.0),
            ] {
                let at = settings.thresholds.resolved(gib(ram_gib)).disk;
                assert_eq!(
                    (at.elevated_at, at.severe_at),
                    (elevated, severe),
                    "{ram_gib} GiB of memory"
                );
            }
            // A memory size nobody can read gives the smallest floors, never a
            // guess; what this machine shows is whichever of those it is, and
            // no assertion here depends on how much memory the test host has.
            let unknown = settings
                .thresholds
                .resolved(Reading::Unavailable(crate::sysload::Why::Failed))
                .disk;
            assert_eq!((unknown.elevated_at, unknown.severe_at), (20.0, 10.0));
            assert!(shown.elevated_at >= 20.0 && shown.severe_at >= 10.0);
            // Load, change something else, save: the floors stay automatic and
            // nothing is stored for them.
            settings.thresholds.swap.mode = InputMode::Shed;
            settings.thresholds.disk_guard.fill.elevated_within_min = 45.0;
            settings.thresholds.disk_guard.coverage.headroom_gib = 80.0;
            set_host_load_settings(settings).unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored["host_load_thresholds"].get("disk").is_none());
            assert_eq!(
                stored["host_load_disk_guard"]["fill"]["elevated_within_min"],
                45.0
            );
            assert_eq!(
                stored["host_load_disk_guard"]["coverage"]["headroom_gib"],
                80.0
            );
            assert!(
                stored["host_load_thresholds"].get("disk_guard").is_none(),
                "the guards never ride inside the key an older build rewrites"
            );
            let back = host_load_settings();
            assert!(back.thresholds.disk_auto);
            assert_eq!(back.thresholds.disk_guard.fill.elevated_within_min, 45.0);
            assert_eq!(back.thresholds.disk_guard.coverage.headroom_gib, 80.0);
            assert_eq!(back.thresholds.swap.mode, InputMode::Shed);

            // A person's own floors are stored, and win over any memory size.
            let mut explicit = back;
            explicit.thresholds.disk_auto = false;
            explicit.thresholds.disk.elevated_at = 20.0;
            explicit.thresholds.disk.severe_at = 10.0;
            set_host_load_settings(explicit).unwrap();
            invalidate_cache();
            let back = host_load_settings();
            assert!(!back.thresholds.disk_auto);
            assert_eq!(
                (
                    back.thresholds.disk.elevated_at,
                    back.thresholds.disk.severe_at
                ),
                (20.0, 10.0)
            );

            // A value stored before the floors scaled has no `auto`: it stays
            // the person's, whatever it equals.
            write_raw(
                path,
                r#"{"version":1,"host_load_thresholds":{"disk":{"mode":"shed","elevated_at":25.0,"severe_at":12.0}}}"#,
            );
            let old = host_load_settings();
            assert!(!old.thresholds.disk_auto);
            assert_eq!(old.thresholds.disk.severe_at, 12.0);
            assert_eq!(old.thresholds.disk.mode, InputMode::Shed);

            // An unreadable guard keeps its default and costs nothing else.
            write_raw(
                path,
                r#"{"version":1,"host_load_disk_guard":{"fill":"nope","coverage":{"mode":"shed","headroom_gib":-3}},"host_load_thresholds":{"swap":{"mode":"off","elevated_at":0.5,"severe_at":0.75}}}"#,
            );
            let lenient = host_load_settings();
            assert_eq!(
                lenient.thresholds.disk_guard,
                crate::sysload::DiskGuard::default()
            );
            assert_eq!(lenient.thresholds.swap.mode, InputMode::Off);
        });
    }

    /// What the `command-gate` hook does under load is stored as its own
    /// top-level `host_load_hook_mode` key. A build from before it existed
    /// reads `host_load` with a strict struct, which would discard the whole
    /// block (and the sensor switch with it) over one key it does not know,
    /// and rewrites `host_load_thresholds` from the keys it knows; only a
    /// top-level key it does not know is written back as it was read. The
    /// stand-in below is that build's parsing of the file.
    #[test]
    fn the_hook_mode_is_stored_where_an_older_build_keeps_it_and_leaves_host_load_intact() {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct OlderHostLoad {
            enabled: bool,
            govern_launches: bool,
        }
        #[derive(Deserialize, Serialize)]
        struct OlderConfig {
            host_load: Option<OlderHostLoad>,
            #[serde(flatten)]
            unknown: serde_json::Map<String, serde_json::Value>,
        }
        with_temp_config(|path| {
            assert_eq!(
                host_load_hook_mode(),
                HostLoadHookMode::Enforce,
                "enforce by default"
            );
            set_host_load_settings(HostLoadSettings {
                enabled: false,
                hook_mode: HostLoadHookMode::Advise,
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            assert_eq!(host_load_hook_mode(), HostLoadHookMode::Advise);
            assert_eq!(host_load_settings().hook_mode, HostLoadHookMode::Advise);
            let text = fs::read_to_string(path).unwrap();
            let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(stored["host_load_hook_mode"], "advise");
            assert_eq!(
                stored["host_load"],
                serde_json::json!({"enabled": false, "govern_launches": true}),
                "nothing new goes inside the strict block"
            );
            // The older build parses the block, keeps the key, and writes both back.
            let older: OlderConfig = serde_json::from_str(&text).unwrap();
            assert!(
                older.host_load.as_ref().is_some_and(|b| !b.enabled),
                "the block survives"
            );
            assert_eq!(older.unknown["host_load_hook_mode"], "advise");
            let rewritten: serde_json::Value =
                serde_json::from_str(&serde_json::to_string(&older).unwrap()).unwrap();
            assert_eq!(rewritten["host_load_hook_mode"], "advise");
            assert_eq!(rewritten["host_load"]["enabled"], false);

            // The default is not written, and `off` round-trips.
            set_host_load_settings(HostLoadSettings::default()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("host_load_hook_mode").is_none());
            set_host_load_settings(HostLoadSettings {
                hook_mode: HostLoadHookMode::Off,
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            assert_eq!(host_load_hook_mode(), HostLoadHookMode::Off);

            // A value this build does not know keeps the default and costs nothing else.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"host_load":{"enabled":false},"host_load_hook_mode":"sometimes"}"#,
            );
            assert_eq!(host_load_hook_mode(), HostLoadHookMode::Enforce);
            assert!(!host_load_settings().enabled);
            // An unreadable file enforces: a broken config does not turn the guard off.
            write_raw(path, "{ not json");
            assert_eq!(host_load_hook_mode(), HostLoadHookMode::Enforce);
        });
    }

    /// The lease and idle settings are their own top-level keys holding only
    /// what differs, so an older build keeps them and the default is never
    /// written (a later default change reaches a person who never chose one).
    #[test]
    fn the_lease_and_idle_settings_are_stored_apart_and_only_where_they_differ() {
        with_temp_config(|path| {
            assert_eq!(host_load_leases(), HostLoadLeases::default());
            assert_eq!(host_load_leases().slots, 4, "the shim's own healthy count");
            assert_eq!(host_load_idle(), HostLoadIdle::default());
            set_host_load_settings(HostLoadSettings {
                leases: HostLoadLeases {
                    slots: 2,
                    incremental_off: false,
                    ..HostLoadLeases::default()
                },
                idle: HostLoadIdle {
                    park_after_s: 7_200,
                    ..HostLoadIdle::default()
                },
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                stored["host_load_leases"],
                serde_json::json!({"slots": 2, "incremental_off": false})
            );
            assert_eq!(
                stored["host_load_idle"],
                serde_json::json!({"park_after_s": 7200})
            );
            assert!(
                stored.get("host_load").is_none(),
                "the switches are untouched"
            );
            let loaded = host_load_settings();
            assert_eq!((loaded.leases.slots, loaded.leases.wait_max_s), (2, 1_800));
            assert_eq!(loaded.idle.park_after_s, 7_200);
            assert_eq!(host_load_leases().slots, 2);

            set_host_load_settings(HostLoadSettings::default()).unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("host_load_leases").is_none());
            assert!(stored.get("host_load_idle").is_none());

            // A field that differs is the only one written: the slot count
            // stays unwritten so a later default change still reaches this
            // person.
            set_host_load_settings(HostLoadSettings {
                leases: HostLoadLeases {
                    wait_max_s: 900,
                    ..HostLoadLeases::default()
                },
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                stored["host_load_leases"],
                serde_json::json!({"wait_max_s": 900})
            );
        });
    }

    /// Owner decision: incremental compilation is off (`CARGO_INCREMENTAL=0`)
    /// by default. A person who turns it back on keeps that: the explicit
    /// `false` is written, read back as `false`, and an absent key is `true`.
    #[test]
    fn incremental_off_defaults_on_and_an_explicit_false_round_trips() {
        assert!(HostLoadLeases::default().incremental_off);
        assert!(HostLoadLeases::default().is_default());
        assert!(
            serde_json::from_str::<HostLoadLeases>("{}")
                .unwrap()
                .incremental_off
        );
        assert!(HostLoadLeases::from_stored(serde_json::json!({})).incremental_off);
        let off = HostLoadLeases {
            incremental_off: false,
            ..HostLoadLeases::default()
        };
        assert_eq!(
            off.to_stored(),
            serde_json::json!({"incremental_off": false})
        );
        assert!(!HostLoadLeases::from_stored(off.to_stored()).incremental_off);
        assert!(
            !serde_json::from_str::<HostLoadLeases>(r#"{"incremental_off":false}"#)
                .unwrap()
                .incremental_off
        );
        assert_eq!(HostLoadLeases::default().to_stored(), serde_json::json!({}));
        with_temp_config(|_path| {
            assert!(host_load_leases().incremental_off, "no file: the default");
            set_host_load_settings(HostLoadSettings {
                leases: off.clone(),
                ..HostLoadSettings::default()
            })
            .unwrap();
            invalidate_cache();
            assert!(
                !host_load_leases().incremental_off,
                "an explicit false survives save and load"
            );
        });
    }

    /// `{"mode":"off","slots":12}` must not turn leasing back on: the bad slot
    /// count falls back alone, and the other stored fields stand.
    #[test]
    fn an_out_of_range_field_resets_only_itself() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"host_load_leases":{"mode":"off","slots":12,"wait_max_s":600,"incremental_off":true},
                    "host_load_idle":{"idle_after_s":120,"park_after_s":999999}}"#,
            );
            let leases = host_load_leases();
            assert_eq!(leases.mode, LeaseMode::Off, "the stored mode stands");
            assert_eq!(leases.slots, 4, "the bad count is its default");
            assert_eq!(leases.wait_max_s, 600);
            assert!(leases.incremental_off);
            let idle = host_load_idle();
            assert_eq!(idle.idle_after_s, 120, "the stored time stands");
            assert_eq!(idle.park_after_s, 3_600, "the bad time is its default");
            // A pair that contradicts itself keeps the stored first value and
            // raises the second.
            write_raw(
                path,
                r#"{"version":1,"host_load_leases":{"wait_max_s":20000,"wait_hard_s":100}}"#,
            );
            let leases = host_load_leases();
            assert_eq!((leases.wait_max_s, leases.wait_hard_s), (20_000, 20_000));
            assert_eq!(leases.problem(), None);
        });
    }

    #[test]
    fn a_bad_lease_or_idle_value_costs_only_itself_and_a_bad_save_is_refused() {
        with_temp_config(|path| {
            // One field unreadable, one out of range: each keeps its own
            // default, and the other fields and settings in the file are
            // untouched.
            write_raw(
                path,
                r#"{"version":1,"host_load":{"enabled":false},
                    "host_load_leases":{"slots":"many","wait_max_s":60,"incremental_off":true},
                    "host_load_idle":{"idle_after_s":10}}"#,
            );
            let leases = host_load_leases();
            assert_eq!(leases.slots, 4, "unreadable: its default");
            assert_eq!(leases.wait_max_s, 60, "the good fields stand");
            assert!(leases.incremental_off);
            assert_eq!(
                host_load_idle(),
                HostLoadIdle::default(),
                "the one bad field falls back to its default"
            );
            assert!(!host_load_settings().enabled);
            write_raw(path, r#"{"version":1,"host_load_leases":[1,2]}"#);
            assert_eq!(host_load_leases(), HostLoadLeases::default());
            // An unreadable file leases: a broken config is not an off switch.
            write_raw(path, "{ not json");
            assert_eq!(host_load_leases().mode, LeaseMode::On);

            for bad in [
                HostLoadLeases {
                    slots: 0,
                    ..HostLoadLeases::default()
                },
                HostLoadLeases {
                    slots: 9,
                    ..HostLoadLeases::default()
                },
                HostLoadLeases {
                    wait_max_s: 100,
                    wait_hard_s: 50,
                    ..HostLoadLeases::default()
                },
            ] {
                let error = set_host_load_settings(HostLoadSettings {
                    leases: bad,
                    ..HostLoadSettings::default()
                })
                .unwrap_err();
                assert!(!error.is_empty());
            }
            assert!(set_host_load_settings(HostLoadSettings {
                idle: HostLoadIdle {
                    idle_after_s: 600,
                    park_after_s: 300,
                },
                ..HostLoadSettings::default()
            })
            .is_err());
        });
    }

    #[test]
    fn a_malformed_or_invalid_thresholds_block_costs_only_what_it_touches() {
        use crate::sysload::{InputMode, Thresholds};
        with_temp_config(|path| {
            // One invalid input (severe below elevated), one malformed, one good.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"host_load":{"enabled":false},
                    "host_load_thresholds":{"swap":{"mode":"off","elevated_at":0.9,"severe_at":0.5},
                                            "load":"nope",
                                            "battery":{"mode":"shed"}}}"#,
            );
            let settings = host_load_settings();
            let defaults = Thresholds::default();
            assert!(!settings.enabled, "the switches are untouched");
            assert_eq!(
                settings.thresholds.swap, defaults.swap,
                "invalid: its default"
            );
            assert_eq!(
                settings.thresholds.load, defaults.load,
                "malformed: its default"
            );
            assert_eq!(
                settings.thresholds.battery.mode,
                InputMode::Shed,
                "the good one stands"
            );
            assert_eq!(
                load().map(|c| c.devmap.binary).unwrap_or_default(),
                Some("/tmp/fake".to_owned())
            );

            // A block that is not an object is all defaults, nothing else lost.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"host_load_thresholds":[1,2]}"#,
            );
            // Defaults, with the automatic disk floors shown for this machine.
            assert_eq!(
                host_load_settings().thresholds,
                defaults.resolved(crate::sysload::physical_memory().map_or(
                    crate::sysload::Reading::Unavailable(crate::sysload::Why::Failed),
                    crate::sysload::Reading::Value
                ))
            );
            assert_eq!(
                load().map(|c| c.devmap.binary).unwrap_or_default(),
                Some("/tmp/fake".to_owned())
            );

            // Saving an invalid value is refused with the reason, writing nothing.
            let mut bad = HostLoadSettings::default();
            bad.thresholds.disk_auto = false;
            bad.thresholds.disk.severe_at = 99.0;
            let error = set_host_load_settings(bad).unwrap_err();
            assert!(error.starts_with("disk:"), "{error}");
        });
    }

    /// What an older build does with the new key is the unknown-key
    /// round trip: it is read into `unknown` and written back as it was.
    #[test]
    fn an_older_reader_keeps_a_top_level_key_it_does_not_know() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"some_future_key":{"a":1},"host_load":{"enabled":false}}"#,
            );
            let cfg = load().unwrap();
            assert!(cfg.unknown.contains_key("some_future_key"));
            save(&cfg).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["some_future_key"], serde_json::json!({"a": 1}));
            assert_eq!(stored["host_load"]["enabled"], false);
        });
    }

    #[test]
    fn agent_defaults_round_trip_and_reject_what_cannot_be_applied() {
        with_temp_config(|_| {
            let mut defaults = AgentDefaults::default();
            defaults
                .permission
                .insert("claude".into(), "acceptEdits-ish".into());
            assert!(
                set_agent_defaults(defaults.clone()).is_err(),
                "a mode the policy table cannot expand was stored"
            );

            defaults.permission.clear();
            defaults.permission.insert("claude".into(), "edit".into());
            defaults.permission.insert("codex".into(), "bypass".into());
            set_agent_defaults(defaults.clone()).unwrap();
            assert_eq!(agent_defaults(), defaults);

            // A launcher with no policy is refused at the boundary rather than
            // stored and ignored later.
            let mut bad = AgentDefaults::default();
            bad.permission.insert("manvi".into(), "edit".into());
            assert!(set_agent_defaults(bad.clone()).is_err());
            bad.permission.clear();
            bad.permission.insert("shell".into(), "edit".into());
            assert!(set_agent_defaults(bad).is_err());
        });
    }

    /// A preference file is editable by hand and readable by a build that has
    /// since dropped a mode. An entry that can no longer be applied must cost
    /// that one preference — not the rest of them, and not the terminal.
    #[test]
    fn a_hand_edited_config_degrades_per_entry_rather_than_wholesale() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"agent_defaults":{"permission":{
                    "claude":"edit","codex":"teleport","manvi":"edit","shell":"ask","nope":"ask"
                }}}"#,
            );
            let defaults = agent_defaults();
            assert_eq!(defaults.permission.len(), 1);
            assert_eq!(defaults.permission.get("claude").unwrap(), "edit");
        });
    }

    /// How many agents run at once is the user's: stored as chosen within the
    /// store's bounds, refused outside them at save, and degraded per key —
    /// never by discarding the permission defaults beside it — when a
    /// hand-edited file carries a value no launch could pass.
    #[test]
    fn the_agents_at_once_limit_is_bounded_by_the_store_and_degrades_alone() {
        assert_eq!(DEFAULT_LIVE_RUNS, 8);
        assert_eq!(MAX_LIVE_RUNS, 64);
        with_temp_config(|path| {
            assert_eq!(agent_defaults().live_runs(), DEFAULT_LIVE_RUNS);
            // What a launch passes: the host reads the stored limit at each
            // preparation, so a save applies to the next one.
            let host = crate::workbench::WorkbenchState::default();
            assert_eq!(host.live_runs(), DEFAULT_LIVE_RUNS);
            for limit in [1, 2, 9, MAX_LIVE_RUNS] {
                let defaults = AgentDefaults {
                    max_live_runs: Some(limit),
                    ..AgentDefaults::default()
                };
                set_agent_defaults(defaults.clone()).unwrap();
                assert_eq!(agent_defaults(), defaults);
                assert_eq!(agent_defaults().live_runs(), limit);
                assert_eq!(host.live_runs(), limit);
            }
            for limit in [0, MAX_LIVE_RUNS + 1, u32::MAX] {
                let refused = set_agent_defaults(AgentDefaults {
                    max_live_runs: Some(limit),
                    ..AgentDefaults::default()
                });
                assert!(refused.is_err(), "{limit} was stored");
            }
            assert_eq!(
                agent_defaults().live_runs(),
                MAX_LIVE_RUNS,
                "a refused save changed the limit"
            );

            for raw in [
                r#""max_live_runs":0"#,
                r#""max_live_runs":65"#,
                r#""max_live_runs":"12""#,
                r#""max_live_runs":-3"#,
                r#""max_live_runs":1.5"#,
                r#""max_live_runs":[8]"#,
            ] {
                write_raw(
                    path,
                    &format!(
                        r#"{{"version":1,"agent_defaults":{{"permission":{{"claude":"edit"}}}},"agent_launch":{{{raw}}}}}"#
                    ),
                );
                let defaults = agent_defaults();
                assert_eq!(defaults.max_live_runs, None, "{raw} survived");
                assert_eq!(defaults.live_runs(), DEFAULT_LIVE_RUNS, "{raw}");
                assert_eq!(
                    defaults.permission.get("claude").map(String::as_str),
                    Some("edit"),
                    "{raw} took the permission defaults with it"
                );
            }
        });
    }

    /// What v1.3.5 reads `agent_defaults` as: its exact struct, strict about
    /// unknown keys. Copied from `git show v1.3.5:src-tauri/src/tool_config.rs`.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct ShippedAgentDefaults {
        #[serde(default)]
        permission: std::collections::BTreeMap<String, String>,
    }

    /// The downgrade defect: the agents-at-once limit was written inside
    /// `agent_defaults`, which v1.3.5 reads with `deny_unknown_fields`, so
    /// opening the file in that build discarded every stored permission
    /// default and its next save wrote them away. Settings added since must
    /// land where an older build does not look.
    #[test]
    fn every_agent_setting_is_stored_where_the_last_release_still_reads_its_own() {
        with_temp_config(|path| {
            let mut defaults = AgentDefaults {
                max_live_runs: Some(24),
                claude_setting_sources: Some(vec!["user".into()]),
                ..AgentDefaults::default()
            };
            defaults.permission.insert("claude".into(), "edit".into());
            set_agent_defaults(defaults.clone()).unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            let block = &written["agent_defaults"];
            assert_eq!(
                block.as_object().unwrap().keys().collect::<Vec<_>>(),
                ["permission"],
                "{written}"
            );
            let shipped: ShippedAgentDefaults = serde_json::from_value(block.clone())
                .expect("the last release can no longer read its agent defaults");
            assert_eq!(shipped.permission.get("claude").unwrap(), "edit");
            assert_eq!(written["agent_launch"]["max_live_runs"], 24);
            assert_eq!(written["agent_launch"]["claude_setting_sources"][0], "user");
            invalidate_cache();
            assert_eq!(agent_defaults(), defaults);

            // Nothing chosen beyond the defaults writes no new block at all.
            set_agent_defaults(AgentDefaults::default()).unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(written.get("agent_launch").is_none(), "{written}");
        });
    }

    /// The same class one version on: a key a newer build stores must survive
    /// this build saving any setting, or moving between versions quietly costs
    /// settings again.
    #[test]
    fn keys_a_newer_build_stored_survive_a_save_here() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"agent_defaults":{"permission":{"claude":"edit"},"from_later":1},
                    "agent_launch":{"max_live_runs":12,"from_later":true},
                    "from_a_newer_build":{"kept":[1,2,3]}}"#,
            );
            let read = agent_defaults();
            assert_eq!(read.permission.get("claude").unwrap(), "edit");
            assert_eq!(read.live_runs(), 12);
            set_onboarding(OnboardingState {
                dismissed: true,
                ..OnboardingState::default()
            })
            .unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(written["from_a_newer_build"]["kept"][2], 3, "{written}");
            assert_eq!(written["agent_launch"]["max_live_runs"], 12);
            assert_eq!(written["onboarding"]["dismissed"], true);
        });
    }

    /// Which Claude settings files an agent loads is the user's to narrow:
    /// stored canonically, refused when it names nothing or something Claude
    /// does not know, all-of-them stored as "pass nothing", and a hand-edited
    /// bad value costs only itself.
    #[test]
    fn claude_setting_sources_are_canonical_and_degrade_alone() {
        let owned = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            canonical_setting_sources(&owned(&["local", "user", "user"])).unwrap(),
            Some(owned(&["user", "local"]))
        );
        assert_eq!(
            canonical_setting_sources(&owned(&["project", "local", "user"])).unwrap(),
            None
        );
        for refused in [
            owned(&[]),
            owned(&["policy"]),
            owned(&["user", "User"]),
            owned(&["user,project"]),
            owned(&[""]),
            vec!["user".to_owned(); 17],
        ] {
            assert!(canonical_setting_sources(&refused).is_err(), "{refused:?}");
        }
        with_temp_config(|path| {
            for (chosen, stored, arg) in [
                (owned(&["user"]), Some(owned(&["user"])), Some("user")),
                (
                    owned(&["local", "user"]),
                    Some(owned(&["user", "local"])),
                    Some("user,local"),
                ),
                (owned(&["user", "project", "local"]), None, None),
            ] {
                set_agent_defaults(AgentDefaults {
                    claude_setting_sources: Some(chosen.clone()),
                    ..AgentDefaults::default()
                })
                .unwrap();
                let read = agent_defaults();
                assert_eq!(read.claude_setting_sources, stored, "{chosen:?}");
                assert_eq!(read.claude_setting_sources_arg().as_deref(), arg);
            }
            for empty in [owned(&[]), owned(&["nope"])] {
                assert!(set_agent_defaults(AgentDefaults {
                    claude_setting_sources: Some(empty),
                    ..AgentDefaults::default()
                })
                .is_err());
            }
            for raw in [
                r#""claude_setting_sources":[]"#,
                r#""claude_setting_sources":["policy"]"#,
                r#""claude_setting_sources":"user""#,
                r#""claude_setting_sources":[1]"#,
            ] {
                write_raw(
                    path,
                    &format!(
                        r#"{{"version":1,"agent_defaults":{{"permission":{{"claude":"edit"}}}},"agent_launch":{{"max_live_runs":9,{raw}}}}}"#
                    ),
                );
                let read = agent_defaults();
                assert_eq!(read.claude_setting_sources, None, "{raw} survived");
                assert_eq!(read.live_runs(), 9, "{raw} took the limit with it");
                assert_eq!(read.permission.get("claude").unwrap(), "edit", "{raw}");
            }
        });
    }

    /// How many terminal sessions may be open is the user's: stored where the
    /// last release does not look, refused outside the terminal module's
    /// bounds at save, and degraded alone when a hand-edited value is bad.
    /// "Keep managed agent runs running when GitPulse quits": stored under
    /// `agent_launch.keep_terminals_running`, on when absent or unreadable, and
    /// independent of the terminal backend (which is unconditionally `host` on Unix).
    #[test]
    fn keeping_terminals_running_is_stored_and_host_backend_stays_unconditional() {
        with_temp_config(|path| {
            assert!(agent_defaults().keeps_terminals_running());
            #[cfg(unix)]
            assert_eq!(
                crate::terminal::TerminalSessions::from_settings().backend(),
                "host"
            );
            #[cfg(not(unix))]
            assert_eq!(
                crate::terminal::TerminalSessions::from_settings().backend(),
                "in-process"
            );
            let off = AgentDefaults {
                keep_terminals_running: Some(false),
                ..AgentDefaults::default()
            };
            set_agent_defaults(off.clone()).unwrap();
            assert_eq!(agent_defaults(), off);
            assert!(!agent_defaults().keeps_terminals_running());
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(written["agent_launch"]["keep_terminals_running"], false);
            #[cfg(unix)]
            assert_eq!(
                crate::terminal::TerminalSessions::from_settings().backend(),
                "host"
            );
            let on = AgentDefaults {
                keep_terminals_running: Some(true),
                ..AgentDefaults::default()
            };
            set_agent_defaults(on.clone()).unwrap();
            assert_eq!(agent_defaults(), on);
            assert!(agent_defaults().keeps_terminals_running());
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(written["agent_launch"]["keep_terminals_running"], true);
            // A value this build cannot read costs this setting alone.
            let mut text: serde_json::Value = written;
            text["agent_launch"]["keep_terminals_running"] = serde_json::json!("yes");
            text["agent_launch"]["max_terminal_sessions"] = serde_json::json!(40);
            fs::write(path, text.to_string()).unwrap();
            assert!(agent_defaults().keeps_terminals_running());
            assert_eq!(agent_defaults().terminal_sessions(), 40);
        });
    }

    #[test]
    fn allow_agent_shell_reads_defaults_off_persists_and_degrades_safely() {
        with_temp_config(|path| {
            assert!(!agent_defaults().allows_agent_shell_reads());
            let on = AgentDefaults {
                allow_agent_shell_reads: Some(true),
                ..AgentDefaults::default()
            };
            set_agent_defaults(on.clone()).unwrap();
            assert_eq!(agent_defaults(), on);
            assert!(agent_defaults().allows_agent_shell_reads());
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(written["agent_launch"]["allow_agent_shell_reads"], true);

            let mut corrupt = written;
            corrupt["agent_launch"]["allow_agent_shell_reads"] = serde_json::json!("yes");
            corrupt["agent_launch"]["max_terminal_sessions"] = serde_json::json!(24);
            fs::write(path, corrupt.to_string()).unwrap();
            assert!(!agent_defaults().allows_agent_shell_reads());
            assert_eq!(agent_defaults().terminal_sessions(), 24);
        });
    }

    #[test]
    fn the_terminal_session_limit_is_bounded_and_degrades_alone() {
        assert_eq!(DEFAULT_TERMINAL_SESSIONS, 32);
        assert_eq!(MAX_TERMINAL_SESSIONS, 128);
        with_temp_config(|path| {
            assert_eq!(
                agent_defaults().terminal_sessions(),
                DEFAULT_TERMINAL_SESSIONS
            );
            for limit in [1, 33, MAX_TERMINAL_SESSIONS] {
                let defaults = AgentDefaults {
                    max_terminal_sessions: Some(limit),
                    ..AgentDefaults::default()
                };
                set_agent_defaults(defaults.clone()).unwrap();
                assert_eq!(agent_defaults(), defaults);
                assert_eq!(agent_defaults().terminal_sessions(), limit);
            }
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                written["agent_launch"]["max_terminal_sessions"],
                MAX_TERMINAL_SESSIONS
            );
            assert!(written["agent_defaults"]
                .get("max_terminal_sessions")
                .is_none());
            for limit in [0, MAX_TERMINAL_SESSIONS + 1, u32::MAX] {
                assert!(
                    set_agent_defaults(AgentDefaults {
                        max_terminal_sessions: Some(limit),
                        ..AgentDefaults::default()
                    })
                    .is_err(),
                    "{limit} was stored"
                );
            }
            // The one path from the setting to the live registry, taken at
            // startup and after every save: a clone the app handed to a lane
            // sees it too.
            let terminals = crate::terminal::TerminalSessions::default();
            let lane = terminals.clone();
            set_agent_defaults(AgentDefaults {
                max_terminal_sessions: Some(48),
                ..AgentDefaults::default()
            })
            .unwrap();
            assert_eq!(terminals.apply_stored_limit(), 48);
            assert_eq!(lane.session_limit(), 48);
            set_agent_defaults(AgentDefaults::default()).unwrap();
            assert_eq!(
                terminals.apply_stored_limit(),
                DEFAULT_TERMINAL_SESSIONS as usize
            );
            write_raw(path, "{ not json");
            assert_eq!(
                terminals.apply_stored_limit(),
                DEFAULT_TERMINAL_SESSIONS as usize,
                "an unreadable file must mean the default, not the last limit"
            );
            for raw in [
                r#""max_terminal_sessions":0"#,
                r#""max_terminal_sessions":129"#,
                r#""max_terminal_sessions":"40""#,
                r#""max_terminal_sessions":-1"#,
                r#""max_terminal_sessions":2.5"#,
            ] {
                write_raw(
                    path,
                    &format!(
                        r#"{{"version":1,"agent_defaults":{{"permission":{{"claude":"edit"}}}},"agent_launch":{{"max_live_runs":9,{raw}}}}}"#
                    ),
                );
                let read = agent_defaults();
                assert_eq!(read.max_terminal_sessions, None, "{raw} survived");
                assert_eq!(read.terminal_sessions(), DEFAULT_TERMINAL_SESSIONS);
                assert_eq!(read.live_runs(), 9, "{raw} took the agent limit with it");
                assert_eq!(read.permission.get("claude").unwrap(), "edit", "{raw}");
            }
        });
    }

    #[test]
    fn an_oversized_permission_map_is_dropped_rather_than_rendered() {
        with_temp_config(|path| {
            let entries = (0..24)
                .map(|i| format!(r#""launcher{i}":"edit""#))
                .collect::<Vec<_>>()
                .join(",");
            write_raw(
                path,
                &format!(r#"{{"version":1,"agent_defaults":{{"permission":{{{entries}}}}}}}"#),
            );
            assert!(agent_defaults().permission.is_empty());
        });
    }

    /// The absent-file case is the shipped one and must mean "every CLI on its
    /// own", which is the least authority this feature can grant.
    #[test]
    fn agent_defaults_are_empty_when_nothing_was_ever_stored() {
        with_temp_config(|path| {
            assert!(!path.exists());
            assert_eq!(agent_defaults(), AgentDefaults::default());
            assert!(agent_defaults().permission.is_empty());
        });
    }

    /// A config whose `agent_defaults` is the wrong shape entirely must not
    /// take the rest of the file down with it.
    #[test]
    fn a_malformed_agent_defaults_block_does_not_discard_the_other_settings() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"agent_defaults":{"permission":"edit"}}"#,
            );
            // The block is unreadable, so the defaults are the shipped ones and
            // the unrelated saved path is still reported.
            assert!(agent_defaults().permission.is_empty());
            assert_eq!(
                load().map(|c| c.devmap.binary).unwrap_or_default(),
                Some("/tmp/fake".to_owned())
            );
        });
    }

    #[test]
    fn load_defaults_when_missing() {
        with_temp_config(|path| {
            assert!(!path.exists());
            let cfg = load().unwrap();
            assert_eq!(cfg.version, CONFIG_VERSION);
            assert!(cfg.devmap.binary.is_none());
        });
    }

    #[test]
    fn atomic_save_round_trips() {
        with_temp_config(|path| {
            let mut cfg = ToolConfig::default();
            cfg.devmap.binary = Some("/tmp/fake-devmap".into());
            save(&cfg).unwrap();
            assert!(path.is_file());
            invalidate_cache();
            let loaded = load().unwrap();
            assert_eq!(loaded.devmap.binary.as_deref(), Some("/tmp/fake-devmap"));
        });
    }

    #[test]
    fn concurrent_updates_of_different_fields_lose_nothing_and_leave_valid_json() {
        with_temp_config(|path| {
            std::thread::scope(|scope| {
                for i in 0..8 {
                    scope.spawn(move || {
                        for round in 0..10 {
                            if i % 2 == 0 {
                                set_onboarding(OnboardingState::default()).unwrap();
                            } else {
                                set_source_root(
                                    crate::tool_install::ExternalTool::Devmap,
                                    &format!("/src/{i}/{round}"),
                                )
                                .unwrap();
                            }
                        }
                    });
                }
            });
            let text = fs::read_to_string(path).unwrap();
            parse_config(&text).expect("concurrent saves interleaved into invalid JSON");
            // Both writers' fields survive: no update was a lost overwrite.
            assert!(load().unwrap().devmap.source_root.is_some());
            let siblings: Vec<_> = fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.contains(".tmp"))
                .collect();
            assert!(siblings.is_empty(), "temp files left behind: {siblings:?}");
        });
    }

    #[test]
    fn a_hand_edit_is_seen_and_not_overwritten_by_the_next_update() {
        with_temp_config(|path| {
            set_source_root(crate::tool_install::ExternalTool::Devmap, "/one").unwrap();
            // Edited behind the cache's back, without invalidate_cache().
            let mut edited: ToolConfig =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            edited.manvi.binary = Some("/hand/edited/manvi".into());
            // A different length guarantees a new stamp even on coarse mtimes.
            fs::write(
                path,
                serde_json::to_string_pretty(&edited).unwrap() + "\n\n",
            )
            .unwrap();
            assert_eq!(
                load().unwrap().manvi.binary.as_deref(),
                Some("/hand/edited/manvi")
            );
            set_source_root(crate::tool_install::ExternalTool::Devmap, "/two").unwrap();
            let after = load().unwrap();
            assert_eq!(after.manvi.binary.as_deref(), Some("/hand/edited/manvi"));
            assert_eq!(after.devmap.source_root.as_deref(), Some("/two"));
        });
    }

    #[test]
    fn set_binary_reports_a_failed_persist() {
        with_temp_config(|path| {
            // tools.json is a directory: the write cannot succeed.
            fs::create_dir_all(path).unwrap();
            let err = set_binary(crate::tool_install::ExternalTool::Devmap, "/x/devmap");
            assert!(err.is_err(), "a failed persist reported success");
        });
    }

    #[test]
    fn stale_binary_is_reported_not_silently_dropped() {
        with_temp_config(|_| {
            let mut cfg = ToolConfig::default();
            cfg.devmap.binary = Some("/no/such/devmap-binary-for-stale-test".into());
            save(&cfg).unwrap();
            let view = view().unwrap();
            assert_eq!(view.stale.len(), 1);
            assert_eq!(view.stale[0].field, "devmap.binary");
            assert_eq!(view.stale[0].reason, ConfigPathStaleReason::Missing);
            // Config still carries the path — not silently dropped.
            assert_eq!(
                view.config.devmap.binary.as_deref(),
                Some("/no/such/devmap-binary-for-stale-test")
            );
            assert!(saved_binary(crate::tool_install::ExternalTool::Devmap).is_none());
        });
    }

    #[test]
    fn disabled_round_trips_and_is_reported() {
        with_temp_config(|_| {
            set_disabled(crate::tool_install::ExternalTool::Devmap, true).unwrap();
            assert!(is_disabled(crate::tool_install::ExternalTool::Devmap));
            set_disabled(crate::tool_install::ExternalTool::Devmap, false).unwrap();
            assert!(!is_disabled(crate::tool_install::ExternalTool::Devmap));
        });
    }

    #[test]
    fn truncated_temp_does_not_replace_good_config() {
        with_temp_config(|path| {
            let mut cfg = ToolConfig::default();
            cfg.manvi.source_root = Some("/good/root".into());
            save(&cfg).unwrap();
            // A half-written temp beside the real file must not be loadable as config.
            let tmp = path.with_extension("json.tmp");
            fs::write(&tmp, "{").unwrap();
            invalidate_cache();
            let loaded = load().unwrap();
            assert_eq!(loaded.manvi.source_root.as_deref(), Some("/good/root"));
        });
    }

    #[test]
    fn the_host_load_settings_report_and_save_the_supervisor_mode() {
        with_temp_config(|path| {
            assert_eq!(host_load_settings().supervisor, SupervisorMode::Act);
            // Over IPC the settings carry it under `supervisor`.
            let wire = serde_json::to_value(host_load_settings()).unwrap();
            assert_eq!(wire["supervisor"], "act");
            set_host_load_settings(HostLoadSettings {
                supervisor: SupervisorMode::Advise,
                ..host_load_settings()
            })
            .unwrap();
            invalidate_cache();
            assert_eq!(host_load_settings().supervisor, SupervisorMode::Advise);
            assert_eq!(host_load_supervisor(), SupervisorMode::Advise);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["host_load_supervisor"], "advise");
            assert!(
                stored["host_load"].get("supervisor").is_none(),
                "never inside host_load, which an older build would discard whole"
            );
            // A save from a client that does not know the key sends the default.
            let sent: HostLoadSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
            assert_eq!(sent.supervisor, SupervisorMode::Act);
        });
    }

    #[test]
    fn ending_a_paused_build_at_the_cap_is_opt_in_stored_beside_the_supervisor_and_round_trips() {
        with_temp_config(|path| {
            assert!(!host_load_supervisor_terminate(), "off by default");
            assert!(!host_load_settings().supervisor_terminate);
            let mut next = host_load_settings();
            next.supervisor_terminate = true;
            set_host_load_settings(next).unwrap();
            invalidate_cache();
            assert!(host_load_supervisor_terminate());
            assert!(host_load_settings().supervisor_terminate);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["host_load_supervisor_terminate"], true);
            assert!(
                stored["host_load"].get("supervisor_terminate").is_none(),
                "never inside host_load, which an older build would discard whole"
            );
            // Turning it off omits the key again, and the mode is untouched.
            let mut off = host_load_settings();
            off.supervisor_terminate = false;
            set_host_load_settings(off).unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("host_load_supervisor_terminate").is_none());
            assert_eq!(host_load_supervisor(), SupervisorMode::Act);
            // A client that does not know the key sends false; an unreadable
            // value never opts anyone in.
            let sent: HostLoadSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
            assert!(!sent.supervisor_terminate);
            fs::write(path, r#"{"host_load_supervisor_terminate": "yes"}"#).unwrap();
            invalidate_cache();
            assert!(!host_load_supervisor_terminate());
        });
    }

    #[test]
    fn the_supervisor_setting_defaults_to_act_omits_the_default_and_survives_bad_values() {
        assert_eq!(SupervisorMode::default(), SupervisorMode::Act);
        for (text, want) in [
            (r#""off""#, SupervisorMode::Off),
            (r#""advise""#, SupervisorMode::Advise),
            (r#""act""#, SupervisorMode::Act),
            (r#""enforce""#, SupervisorMode::Act),
        ] {
            assert_eq!(serde_json::from_str::<SupervisorMode>(text).unwrap(), want);
        }
        with_temp_config(|path| {
            assert_eq!(host_load_supervisor(), SupervisorMode::Act);
            for mode in [SupervisorMode::Off, SupervisorMode::Advise] {
                set_host_load_supervisor(mode).unwrap();
                invalidate_cache();
                assert_eq!(host_load_supervisor(), mode);
                let stored: serde_json::Value =
                    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
                assert_eq!(stored["host_load_supervisor"], serde_json::json!(mode));
            }
            // Saving the host-load block keeps the sibling key.
            set_host_load_settings(host_load_settings()).unwrap();
            invalidate_cache();
            assert_eq!(host_load_supervisor(), SupervisorMode::Advise);
            set_host_load_supervisor(SupervisorMode::Act).unwrap();
            invalidate_cache();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(
                stored.get("host_load_supervisor").is_none(),
                "the default is not stored"
            );
            // A value this build cannot read is act, never off.
            fs::write(path, r#"{"host_load_supervisor": 7}"#).unwrap();
            invalidate_cache();
            assert_eq!(host_load_supervisor(), SupervisorMode::Act);
        });
    }

    #[test]
    fn browser_sessions_open_any_site_unless_limited_and_an_unreadable_limit_holds() {
        with_temp_config(|path| {
            assert!(!browser_settings().local_only, "open by default");

            let on = BrowserSettings { local_only: true };
            assert_eq!(save_browser_settings(on).unwrap(), on);
            invalidate_cache();
            assert_eq!(browser_settings(), on);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["browser"]["local_only"], true);

            save_browser_settings(BrowserSettings::default()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("browser").is_none(), "the default is omitted");

            for raw in [
                r#""yes""#,
                "true",
                r#"{"local_only":"yes"}"#,
                r#"{"localOnly":true}"#,
                r#"{"local_only":false,"local-only":true}"#,
            ] {
                write_raw(
                    path,
                    &format!(r#"{{"version":1,"host_load":{{"enabled":false}},"browser":{raw}}}"#),
                );
                assert!(
                    browser_settings().local_only,
                    "{raw} must not lift the limit"
                );
                assert!(
                    !host_load_settings().enabled,
                    "an unreadable browser block ({raw}) must not discard other settings"
                );
            }

            for raw in ["{}", r#"{"local_only":false}"#] {
                write_raw(path, &format!(r#"{{"version":1,"browser":{raw}}}"#));
                assert!(!browser_settings().local_only, "{raw} asks for no limit");
            }
            write_raw(path, r#"{"version":1}"#);
            assert!(!browser_settings().local_only, "no block asks for no limit");

            // What another setting's save leaves of a misspelt key: the limit.
            write_raw(path, r#"{"version":1,"browser":{"localOnly":true}}"#);
            update(|cfg| {
                cfg.host_load.enabled = false;
                Ok(())
            })
            .unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["browser"]["local_only"], true);

            write_raw(path, "{ not json");
            assert!(
                browser_settings().local_only,
                "an unreadable file must not lift it"
            );
        });
    }

    #[test]
    fn a_page_saving_an_old_config_does_not_change_the_browser_limit() {
        with_temp_config(|path| {
            let old = load().unwrap();
            save_browser_settings(BrowserSettings { local_only: true }).unwrap();
            save_confirmed(&old, &|_, _| true).unwrap();
            invalidate_cache();
            assert!(browser_settings().local_only, "an old copy lifted it");

            let limited = load().unwrap();
            save_browser_settings(BrowserSettings::default()).unwrap();
            save_confirmed(&limited, &|_, _| true).unwrap();
            assert!(!browser_settings().local_only, "an old copy set it");

            write_raw(path, "{ not json");
            save_confirmed(&old, &|_, _| true).unwrap();
            assert!(
                browser_settings().local_only,
                "replacing an unreadable file must not lift it"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_config_that_cannot_be_reached_is_an_error_and_keeps_the_browser_limit() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_config(|path| {
            save_browser_settings(BrowserSettings { local_only: true }).unwrap();
            let dir = path.parent().unwrap();
            let before = fs::metadata(dir).unwrap().permissions();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
            // Root reads through any mode, so there is nothing to check then.
            let blocked = fs::metadata(path).is_err();
            invalidate_cache();
            let (loaded, limited) = (load(), browser_settings().local_only);
            fs::set_permissions(dir, before).unwrap();
            assert!(!blocked || loaded.is_err(), "read as an untouched config");
            assert!(limited);
        });
    }

    #[test]
    fn idle_memory_mode_defaults_to_balanced_falls_back_on_unknown_and_round_trips() {
        assert_eq!(IdleMemoryMode::default(), IdleMemoryMode::Balanced);
        assert_eq!(
            serde_json::from_str::<IdleMemoryMode>(r#""turbo_invalid""#).unwrap(),
            IdleMemoryMode::Balanced
        );

        with_temp_config(|path| {
            assert_eq!(idle_memory_mode(), IdleMemoryMode::Balanced);
            assert_eq!(
                idle_memory_settings(),
                IdleMemorySettings {
                    mode: IdleMemoryMode::Balanced
                }
            );

            for mode in [
                IdleMemoryMode::Off,
                IdleMemoryMode::Balanced,
                IdleMemoryMode::Aggressive,
            ] {
                let saved = save_idle_memory_settings(IdleMemorySettings { mode }).unwrap();
                assert_eq!(saved.mode, mode);
                invalidate_cache();
                assert_eq!(idle_memory_mode(), mode);
                assert_eq!(idle_memory_settings().mode, mode);
            }

            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["idle_memory_mode"], "aggressive");

            save_idle_memory_mode(IdleMemoryMode::Balanced).unwrap();
            let stored_default: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(
                stored_default.get("idle_memory_mode").is_none(),
                "default balanced mode is omitted from tools.json"
            );

            for raw in [r#""future_mode""#, "42", r#"{"nested":true}"#] {
                write_raw(
                    path,
                    &format!(
                        r#"{{"version":1,"host_load":{{"enabled":false}},"idle_memory_mode":{raw}}}"#
                    ),
                );
                assert_eq!(idle_memory_mode(), IdleMemoryMode::Balanced, "{raw}");
                assert!(
                    !host_load_settings().enabled,
                    "unreadable idle_memory_mode ({raw}) must not discard other settings"
                );
            }
        });
    }
}

#[cfg(test)]
mod model_setting_tests {
    use super::*;

    fn with_temp_config(f: impl FnOnce(&Path)) {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(TOOL_CONFIG_ENV, &path)
            .invalidating(invalidate_cache);
        f(&path);
    }

    fn write_raw(path: &Path, json: &str) {
        fs::write(path, json).unwrap();
        invalidate_cache();
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn choice(model: &str) -> ModelChoice {
        ModelChoice {
            model: Some(model.into()),
            ..ModelChoice::default()
        }
    }

    #[test]
    fn model_settings_round_trip_where_older_builds_skip_them() {
        with_temp_config(|path| {
            let mut defaults = AgentDefaults::default();
            defaults.permission.insert("claude".into(), "edit".into());
            defaults.models.insert(
                "claude".into(),
                ModelChoice {
                    model: Some("opus[1m]".into()),
                    effort: Some("xhigh".into()),
                    fallback: Some(vec!["sonnet".into(), "haiku".into()]),
                    advisor: Some("fable".into()),
                    ..Default::default()
                },
            );
            defaults.models.insert(
                "agy".into(),
                ModelChoice {
                    model: Some("gemini-3.8-flash-high".into()),
                    effort: Some("low".into()),
                    ..ModelChoice::default()
                },
            );
            set_agent_defaults(defaults.clone()).unwrap();
            assert_eq!(agent_defaults(), defaults);
            let written = read_json(path);
            // In `agent_launch`, never in `agent_defaults`: v1.3.5 reads that
            // block with `deny_unknown_fields`, and one unknown key there
            // costs it every stored permission default.
            assert!(
                written["agent_defaults"].get("models").is_none(),
                "{written}"
            );
            assert_eq!(
                written["agent_launch"]["models"]["claude"]["advisor"],
                "fable"
            );
            assert_eq!(
                written["agent_launch"]["models"]["claude"]["fallback"],
                serde_json::json!(["sonnet", "haiku"])
            );
            assert_eq!(
                agent_defaults().model_for("agy").unwrap().model.as_deref(),
                Some("gemini-3.8-flash-high")
            );
            assert!(agent_defaults().model_for("codex").is_none());
            // Clearing them removes the key rather than storing an empty map.
            set_agent_defaults(AgentDefaults {
                permission: defaults.permission.clone(),
                ..AgentDefaults::default()
            })
            .unwrap();
            assert!(read_json(path)["agent_launch"].get("models").is_none());
        });
    }

    #[test]
    fn unreadable_deny_rules_are_reported_and_outlive_a_save() {
        with_temp_config(|path| {
            assert_eq!(command_deny_rules(), CommandDenyRules::default());
            write_raw(
                path,
                r#"{"version":1,"agent_launch":{"command_deny_rules":[" rm -rf / ",42,"rm -rf /"]}}"#,
            );
            let read = command_deny_rules();
            assert_eq!(read.rules, ["rm -rf /"]);
            assert!(read.problem.is_some_and(|why| why.starts_with("1 of")));

            let mut next = agent_defaults();
            next.command_deny_rules.push("git push --force".into());
            set_agent_defaults(next).unwrap();
            assert_eq!(
                read_json(path)["agent_launch"]["command_deny_rules"],
                serde_json::json!(["rm -rf /", "git push --force", 42])
            );

            write_raw(path, r#"{"version":1,"agent_launch":"#);
            let read = command_deny_rules();
            assert!(read.rules.is_empty());
            assert!(read.problem.is_some());
        });
    }

    #[test]
    fn the_deny_rules_hold_while_the_policy_cannot_be_applied() {
        let mut own = ToolConfig::default();
        own.agent_launch.command_deny_rules = vec![serde_json::json!("rm -rf /")];
        own.agent_launch.max_live_runs = Some(3);
        let held = while_policy_unknown(own).agent_launch;
        assert_eq!(held.command_deny_rules, [serde_json::json!("rm -rf /")]);
        assert_eq!(held.max_live_runs, None);
    }

    #[test]
    fn while_policy_unknown_fails_closed_for_guards_and_preserves_safe_fallbacks() {
        let mut own = ToolConfig::default();
        own.cursor_command_gate = false;
        own.launch_guard = false;
        own.agent_starts.hold_to_caller = false;
        own.agent_starts.limits = false;
        own.agent_starts.per_minute = Some(2);
        own.agent_starts.per_task = Some(4);
        own.agent_starts.depth = Some(1);
        own.agent_starts.checks_per_card = Some(2);
        own.shared_checkout_guard = SharedCheckoutGuardMode::Off;
        own.cross_worktree_claim_guard = SharedCheckoutGuardMode::Enforce;
        own.browser.local_only = false;
        own.mcp.terminal = false;
        own.mcp.awake = true;
        own.mcp.delegation = true;
        own.land_queue.post_land_restack = crate::engine::land_queue::PostLandRestackMode::Auto;
        own.features.disabled = vec!["view:health".into()];
        own.review_gate.default_on = true;
        own.turn_checkpoints.enabled = true;
        own.turn_checkpoints.hook_writes = true;
        own.manvi_pr_review = true;
        own.commit_trailers.assisted_by = true;
        own.lappi.record_caller_data = true;
        own.agent_launch.command_deny_rules = vec![serde_json::json!("rm -rf /")];

        let held = while_policy_unknown(own);

        assert!(held.cursor_command_gate);
        assert!(held.launch_guard);
        assert!(held.agent_starts.holds_to_caller());
        assert!(held.agent_starts.is_limited());
        let limits = held.agent_starts.start_limits().unwrap();
        assert_eq!(limits.per_minute, 2);
        assert_eq!(limits.per_task, 4);
        assert_eq!(limits.depth, 1);
        assert_eq!(held.agent_starts.check_limit(), Some(2));

        assert_eq!(held.shared_checkout_guard, SharedCheckoutGuardMode::Ask);
        assert_eq!(
            held.cross_worktree_claim_guard,
            SharedCheckoutGuardMode::Enforce
        );
        assert!(held.browser.local_only);
        assert!(!held.mcp.terminal);
        assert!(held.mcp.devmap);
        assert!(!held.mcp.awake);
        assert!(!held.mcp.delegation);
        assert_eq!(
            held.land_queue.post_land_restack,
            crate::engine::land_queue::PostLandRestackMode::Suggest
        );
        assert_eq!(held.features.disabled, ["view:health"]);
        assert!(held.review_gate.default_on);
        assert!(held.turn_checkpoints.enabled);
        assert!(held.turn_checkpoints.hook_writes);
        assert!(!held.manvi_pr_review);
        assert!(!held.commit_trailers.assisted_by);
        assert!(!held.lappi.record_caller_data);
        assert_eq!(
            held.agent_launch.command_deny_rules,
            [serde_json::json!("rm -rf /")]
        );
    }

    /// An empty choice is "the CLI's own model", which is no entry at all.
    #[test]
    fn an_empty_choice_is_stored_as_absence() {
        with_temp_config(|path| {
            let mut defaults = AgentDefaults::default();
            defaults
                .models
                .insert("claude".into(), ModelChoice::default());
            defaults.models.insert("codex".into(), choice("gpt-6"));
            set_agent_defaults(defaults).unwrap();
            let written = read_json(path);
            assert!(written["agent_launch"]["models"].get("claude").is_none());
            let read = agent_defaults();
            assert!(read.model_for("claude").is_none());
            assert_eq!(read.models.len(), 1);
        });
    }

    #[test]
    fn a_choice_a_launch_could_not_apply_in_full_is_refused_at_save() {
        with_temp_config(|_| {
            for (launcher, bad) in [
                (
                    "codex",
                    ModelChoice {
                        effort: Some("high".into()),
                        ..ModelChoice::default()
                    },
                ),
                (
                    "agy",
                    ModelChoice {
                        advisor: Some("opus".into()),
                        ..ModelChoice::default()
                    },
                ),
                ("manvi", choice("opus")),
                ("shell", choice("opus")),
                ("claude", choice("-x")),
                ("claude", choice("a,b")),
                ("claude", choice("")),
            ] {
                let mut defaults = AgentDefaults::default();
                defaults.models.insert(launcher.into(), bad.clone());
                assert!(
                    set_agent_defaults(defaults).is_err(),
                    "{launcher}: {bad:?} was saved"
                );
            }
            let mut many = AgentDefaults::default();
            for i in 0..=MAX_MODEL_ENTRIES {
                many.models.insert(format!("launcher{i}"), choice("opus"));
            }
            assert!(set_agent_defaults(many).is_err());
        });
    }

    /// A hand-edited or newer-build `tools.json` costs the entry it broke and
    /// nothing else: the other launchers' models, the permission defaults and
    /// the limits all survive.
    #[test]
    fn a_broken_model_entry_degrades_alone() {
        with_temp_config(|path| {
            for (models, survivors) in [
                // Not an object at all.
                (r#""opus""#, vec![]),
                (r#"[1,2]"#, vec![]),
                // One launcher unreadable, one fine.
                (
                    r#"{"claude":"opus","codex":{"model":"gpt-6"}}"#,
                    vec!["codex"],
                ),
                (
                    r#"{"claude":{"model":7},"codex":{"model":"gpt-6"}}"#,
                    vec!["codex"],
                ),
                // Readable but not applicable: the field the CLI lacks.
                (
                    r#"{"codex":{"model":"gpt-6","effort":"high"},"grok":{"model":"grok-5"}}"#,
                    vec!["grok"],
                ),
                // Readable but malformed values.
                (
                    r#"{"claude":{"model":"--yolo"},"grok":{"model":"grok-5"}}"#,
                    vec!["grok"],
                ),
                (
                    r#"{"claude":{"fallback":[]},"grok":{"model":"grok-5"}}"#,
                    vec!["grok"],
                ),
                (
                    r#"{"claude":{"effort":"ultra"},"grok":{"model":"grok-5"}}"#,
                    vec!["grok"],
                ),
                // Not a launcher this build has.
                (
                    r#"{"gemini":{"model":"x"},"grok":{"model":"grok-5"}}"#,
                    vec!["grok"],
                ),
                // Empty entries are not stored choices.
                (r#"{"claude":{},"grok":{"model":"grok-5"}}"#, vec!["grok"]),
            ] {
                write_raw(
                    path,
                    &format!(
                        r#"{{"version":1,"devmap":{{"binary":"/opt/devmap"}},"agent_defaults":{{"permission":{{"claude":"edit"}}}},"agent_launch":{{"max_live_runs":9,"models":{models}}}}}"#
                    ),
                );
                let read = agent_defaults();
                let mut kept: Vec<&str> = read.models.keys().map(String::as_str).collect();
                kept.sort_unstable();
                assert_eq!(kept, survivors, "{models}");
                assert_eq!(read.live_runs(), 9, "{models} took the limit with it");
                assert_eq!(read.permission.get("claude").unwrap(), "edit", "{models}");
                assert_eq!(
                    load().unwrap().devmap.binary.as_deref(),
                    Some("/opt/devmap"),
                    "{models} cost the saved devmap path"
                );
            }
        });
    }

    /// The settings page sends back only what it can show.
    #[test]
    fn a_save_that_leaves_out_a_newer_builds_settings_does_not_delete_them() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"agent_launch":{"models":{"claude":{"model":"opus","thinking":"on"},"newcli":{"model":"x"}},"commit_models":{"codex":{"thinking":"on"}}}}"#,
            );
            let choice = |model: &str| ModelChoice {
                model: Some(model.into()),
                ..Default::default()
            };
            let written = || -> serde_json::Value {
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
            };
            set_agent_defaults(AgentDefaults {
                models: [("claude".to_string(), choice("sonnet"))].into(),
                ..Default::default()
            })
            .unwrap();
            let launch = &written()["agent_launch"];
            assert_eq!(
                launch["models"]["claude"],
                serde_json::json!({"model":"sonnet","thinking":"on"})
            );
            assert_eq!(launch["models"]["newcli"]["model"], "x");
            assert_eq!(launch["commit_models"]["codex"]["thinking"], "on");

            // What the page can show is still removed when it is left out.
            invalidate_cache();
            set_agent_defaults(AgentDefaults::default()).unwrap();
            assert_eq!(
                written()["agent_launch"]["models"]["claude"],
                serde_json::json!({"thinking":"on"})
            );
        });
    }

    /// A key a newer build added inside an entry is not applied and survives a
    /// save here; the fields this build knows in that same entry are kept, and
    /// an entry holding nothing else does not stand in for a real choice.
    #[test]
    fn a_field_from_a_newer_build_costs_only_that_field() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"agent_launch":{"models":{"claude":{"model":"opus","thinking":"on","effort":"high"}}}}"#,
            );
            let read = agent_defaults();
            let claude = read
                .model_for("claude")
                .expect("the whole entry was dropped");
            assert_eq!(claude.model.as_deref(), Some("opus"));
            assert_eq!(claude.effort.as_deref(), Some("high"));

            set_agent_defaults(read).unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                written["agent_launch"]["models"]["claude"]["thinking"], "on",
                "{written}"
            );

            write_raw(
                path,
                r#"{"version":1,"agent_launch":{"models":{"claude":{"model":"opus"}},"commit_models":{"claude":{"thinking":"on"}}}}"#,
            );
            let read = agent_defaults();
            assert!(read.commit_model_for("claude").is_none());
            assert_eq!(
                read.model_for_launch("claude", Some(LaunchPurpose::Commit))
                    .and_then(|choice| choice.model.as_deref()),
                Some("opus")
            );
        });
    }

    #[test]
    fn an_oversized_model_map_is_dropped_rather_than_rendered() {
        with_temp_config(|path| {
            let entries: Vec<String> = (0..=MAX_MODEL_ENTRIES)
                .map(|i| format!(r#""l{i}":{{"model":"m"}}"#))
                .collect();
            write_raw(
                path,
                &format!(
                    r#"{{"version":1,"agent_launch":{{"max_live_runs":5,"models":{{{}}}}}}}"#,
                    entries.join(",")
                ),
            );
            let read = agent_defaults();
            assert!(read.models.is_empty());
            assert_eq!(read.live_runs(), 5);
        });
    }

    fn model_choice(model: &str, advisor: Option<&str>) -> ModelChoice {
        ModelChoice {
            model: Some(model.into()),
            advisor: advisor.map(str::to_owned),
            ..ModelChoice::default()
        }
    }

    /// The flags a `claude` launch of `purpose` carries for its model choice,
    /// built the way `cmd_terminal_spawn` builds them.
    fn claude_model_flags(defaults: &AgentDefaults, purpose: Option<&str>) -> Vec<String> {
        let purpose = LaunchPurpose::parse(purpose).expect("a purpose this build accepts");
        crate::workbench::terminal_command::launch_flags(
            "claude",
            &crate::workbench::terminal_command::LaunchOptions {
                notify: false,
                setting_sources: None,
                model: defaults.model_for_launch("claude", purpose),
                hook: None,
            },
        )
        .unwrap()
    }

    fn main_and_commit_defaults() -> AgentDefaults {
        let mut defaults = AgentDefaults::default();
        defaults
            .models
            .insert("claude".into(), model_choice("opus", Some("fable")));
        defaults
            .commit_models
            .insert("claude".into(), model_choice("sonnet", None));
        defaults
    }

    #[test]
    fn a_commit_launch_takes_the_commit_models_flags_whole() {
        let defaults = main_and_commit_defaults();
        let flags = claude_model_flags(&defaults, Some("commit"));
        assert!(flags.iter().any(|f| f == "sonnet"), "{flags:?}");
        assert!(!flags.iter().any(|f| f == "opus"), "{flags:?}");
        // Replaced, not merged: the main entry's advisor must not ride along
        // with the smaller model, which Claude Code refuses at runtime.
        assert!(!flags.iter().any(|f| f.contains("fable")), "{flags:?}");
    }

    #[test]
    fn a_commit_launch_without_a_commit_entry_takes_the_main_model() {
        let mut defaults = main_and_commit_defaults();
        defaults.commit_models.clear();
        let commit = claude_model_flags(&defaults, Some("commit"));
        assert_eq!(commit, claude_model_flags(&defaults, None));
        assert!(commit.iter().any(|f| f == "opus"), "{commit:?}");
    }

    #[test]
    fn a_launch_without_a_purpose_ignores_the_commit_model() {
        let defaults = main_and_commit_defaults();
        let flags = claude_model_flags(&defaults, None);
        assert!(flags.iter().any(|f| f == "opus"), "{flags:?}");
        assert!(!flags.iter().any(|f| f == "sonnet"), "{flags:?}");
    }

    #[test]
    fn an_unknown_launch_purpose_is_refused() {
        for bad in ["", "Commit", "commit ", "review", "main"] {
            assert!(LaunchPurpose::parse(Some(bad)).is_err(), "{bad:?}");
        }
        assert_eq!(LaunchPurpose::parse(None), Ok(None));
        assert_eq!(
            LaunchPurpose::parse(Some("commit")),
            Ok(Some(LaunchPurpose::Commit))
        );
    }

    #[test]
    fn commit_models_round_trip_through_tools_json() {
        with_temp_config(|path| {
            set_agent_defaults(main_and_commit_defaults()).unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                written["agent_launch"]["commit_models"]["claude"]["model"],
                "sonnet"
            );
            assert_eq!(written["agent_launch"]["models"]["claude"]["model"], "opus");
            assert_eq!(agent_defaults(), main_and_commit_defaults());
        });
    }

    #[test]
    fn a_malformed_commit_entry_is_skipped_without_losing_the_main_models() {
        with_temp_config(|path| {
            write_raw(
                path,
                r#"{"version":1,"agent_launch":{"models":{"claude":{"model":"opus"}},"commit_models":{"claude":"sonnet","agy":{"model":"fast","bogus":1}}}}"#,
            );
            let read = agent_defaults();
            assert_eq!(
                read.model_for("claude").unwrap().model.as_deref(),
                Some("opus")
            );
            assert!(read.commit_model_for("claude").is_none());
            assert_eq!(
                read.commit_model_for("agy").unwrap().model.as_deref(),
                Some("fast")
            );

            write_raw(
                path,
                r#"{"version":1,"agent_launch":{"models":{"claude":{"model":"opus"}},"commit_models":[1,2]}}"#,
            );
            let read = agent_defaults();
            assert_eq!(
                read.model_for("claude").unwrap().model.as_deref(),
                Some("opus")
            );
            assert!(read.commit_models.is_empty());
        });
    }

    #[test]
    fn an_oversized_commit_model_map_is_dropped_and_refused_on_save() {
        with_temp_config(|path| {
            let mut defaults = AgentDefaults::default();
            for i in 0..=MAX_MODEL_ENTRIES {
                defaults
                    .commit_models
                    .insert(format!("l{i}"), model_choice("m", None));
            }
            assert!(set_agent_defaults(defaults).is_err());
            let entries: Vec<String> = (0..=MAX_MODEL_ENTRIES)
                .map(|i| format!(r#""l{i}":{{"model":"m"}}"#))
                .collect();
            write_raw(
                path,
                &format!(
                    r#"{{"version":1,"agent_launch":{{"models":{{"claude":{{"model":"opus"}}}},"commit_models":{{{}}}}}}}"#,
                    entries.join(",")
                ),
            );
            let read = agent_defaults();
            assert!(read.commit_models.is_empty());
            assert!(read.model_for("claude").is_some());
        });
    }

    #[test]
    fn manvi_steward_round_trips_global_and_repo_overrides_and_omits_defaults() {
        // `/repo/alpha/.git` has no drive, so Windows reads it as relative.
        let alpha = if cfg!(windows) {
            r"C:\repo\alpha\.git"
        } else {
            "/repo/alpha/.git"
        };
        with_temp_config(|path| {
            assert_eq!(manvi_steward_settings(), ManviStewardSettings::default());

            // Saving defaults leaves `manvi_steward` absent from tools.json.
            set_manvi_steward_settings(ManviStewardSettings::default(), None).unwrap();
            let raw: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(raw.get("manvi_steward").is_none());

            // Reject invalid intervals, retentions, and relative repo keys.
            assert!(set_manvi_steward_settings(
                ManviStewardSettings {
                    interval_secs: 10,
                    ..ManviStewardSettings::default()
                },
                None
            )
            .is_err());
            assert!(set_manvi_steward_settings(
                ManviStewardSettings {
                    clean_retention_days: 2,
                    ..ManviStewardSettings::default()
                },
                None
            )
            .is_err());
            assert!(set_manvi_steward_repo_override("relative/.git", None).is_err());

            // Save custom global settings + per-repository override ("glocal").
            set_manvi_steward_settings(
                ManviStewardSettings {
                    enabled: true,
                    interval_secs: 300,
                    message_agents: true,
                    slow_critical: true,
                    clean_critical: false,
                    clean_retention_days: 14,
                    repositories: std::collections::BTreeMap::new(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            let updated = set_manvi_steward_repo_override(
                alpha,
                Some(RepoStewardOverride {
                    enabled: None,
                    message_agents: Some(false),
                    slow_critical: None,
                    clean_critical: Some(true),
                    ..Default::default()
                }),
            )
            .unwrap();
            assert_eq!(updated.interval_secs, 300);
            let global_eff = updated.effective_for(None);
            assert!(!global_eff.overridden);
            assert!(global_eff.message_agents);
            assert!(!global_eff.clean_critical);

            let alpha_eff = updated.effective_for(Some(alpha));
            assert!(alpha_eff.overridden);
            assert!(!alpha_eff.message_agents);
            assert!(alpha_eff.clean_critical);
            assert!(alpha_eff.slow_critical);

            // Clearing the override restores global inheritance.
            let cleared = set_manvi_steward_repo_override(alpha, None).unwrap();
            assert!(!cleared.effective_for(Some(alpha)).overridden);

            // Malformed `manvi_steward` degrades cleanly without losing `devmap` paths.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"disabled":true},"manvi_steward":"corrupt"}"#,
            );
            assert!(is_disabled(crate::tool_install::ExternalTool::Devmap));
            assert_eq!(manvi_steward_settings(), ManviStewardSettings::default());

            // Field-by-field resilience: unknown future keys or one invalid field inside
            // `manvi_steward` must NEVER reset `enabled: false` back to `true`!
            write_raw(
                path,
                &serde_json::json!({
                    "version": 1,
                    "manvi_steward": {
                        "enabled": false,
                        "interval_secs": "bad-type",
                        "future_steward_key": true,
                        "repositories": {
                            (alpha): {
                                "enabled": false,
                                "slow_critical": "invalid",
                                "future_repo_flag": 42
                            },
                            "relative/.git": {
                                "enabled": true
                            }
                        }
                    }
                })
                .to_string(),
            );
            let lenient = manvi_steward_settings();
            assert!(
                !lenient.enabled,
                "unknown or sibling invalid field must NOT flip enabled=false back to true"
            );
            assert_eq!(
                lenient.interval_secs,
                ManviStewardSettings::default().interval_secs
            );
            assert!(
                !lenient.effective_for(Some(alpha)).enabled,
                "per-repo enabled=false must survive unknown/invalid sibling override fields"
            );
            assert!(
                !lenient.repositories.contains_key("relative/.git"),
                "relative repository keys must be rejected"
            );
        });
    }

    #[test]
    fn manvi_steward_messages_by_default_but_cleans_and_slows_only_when_switched_on() {
        let defaults = ManviStewardSettings::default();
        assert!(defaults.enabled && defaults.message_agents);
        assert!(!defaults.clean_critical, "deleting build caches is opt-in");
        assert!(!defaults.slow_critical, "slowing agents is opt-in");
        assert!(!defaults.claude_allowed, "using Claude is opt-in");
        // A settings file that never named them reads the same defaults.
        let unnamed =
            ManviStewardSettings::from_stored(serde_json::json!({ "interval_secs": 300 }));
        assert!(!unnamed.clean_critical && !unnamed.slow_critical);
        // A saved choice to switch them on is kept.
        let chosen = ManviStewardSettings::from_stored(serde_json::json!({
            "clean_critical": true,
            "slow_critical": true
        }));
        assert!(chosen.clean_critical && chosen.slow_critical);
    }

    #[test]
    fn the_steward_may_use_claude_only_after_a_saved_yes() {
        for stored in [
            serde_json::json!({ "enabled": true, "message_agents": true }),
            serde_json::json!({ "claude_allowed": "true" }),
            serde_json::json!({ "claude_allowed": 1 }),
            serde_json::json!({ "claude_allowed": null }),
        ] {
            assert!(
                !ManviStewardSettings::from_stored(stored.clone()).claude_allowed,
                "{stored}"
            );
        }
        with_temp_config(|_| {
            let with = |claude_allowed| ManviStewardSettings {
                claude_allowed,
                ..ManviStewardSettings::default()
            };
            let saved = || manvi_steward_settings().claude_allowed;
            set_manvi_steward_settings(with(true), None).unwrap();
            assert!(!saved(), "another setting's save is not an answer");
            set_manvi_steward_settings(with(false), Some(true)).unwrap();
            assert!(saved());
            assert!(manvi_steward_settings().extra.is_empty());
            set_manvi_steward_settings(with(false), None).unwrap();
            assert!(saved(), "another setting's save does not take the yes back");
            set_manvi_steward_settings(with(true), Some(false)).unwrap();
            // A window that still shows the old yes saves something else.
            set_manvi_steward_settings(with(true), None).unwrap();
            assert!(!saved(), "a withdrawn yes stays withdrawn");

            // Nor can a page that sends back the whole config it read before.
            let mut stale = load().unwrap();
            stale.manvi_steward.claude_allowed = true;
            for base in [None, Some(stale.clone())] {
                save_confirmed_from(&stale, base.as_ref(), &|_, _| true).unwrap();
                assert!(!saved(), "an old whole config is not an answer");
            }
            set_manvi_steward_settings(with(false), Some(true)).unwrap();
            stale.manvi_steward.claude_allowed = false;
            save_confirmed_from(&stale, None, &|_, _| true).unwrap();
            assert!(saved(), "nor does it take a yes back");
        });
    }

    #[test]
    fn the_answer_about_automatic_verification_is_only_recorded_by_its_own_setter() {
        with_temp_config(|path| {
            let on_disk = || std::fs::read_to_string(path).unwrap();
            set_compiler_cache_enabled(false).unwrap();
            assert_eq!(auto_verify(), Ok(None), "unanswered");
            assert!(
                !on_disk().contains("auto_verify"),
                "nothing is written for no answer"
            );

            let mut stale = load().unwrap();
            stale.auto_verify = Some(true);
            save_confirmed_from(&stale, None, &|_, _| true).unwrap();
            assert_eq!(auto_verify(), Ok(None), "a whole config is not an answer");

            set_auto_verify(false).unwrap();
            save_confirmed_from(&stale, None, &|_, _| true).unwrap();
            save(&ToolConfig::default()).unwrap();
            assert_eq!(auto_verify(), Ok(Some(false)), "nor does it take a no back");

            for bad in [r#""yes""#, "1", "null"] {
                std::fs::write(path, format!(r#"{{"version":1,"auto_verify":{bad}}}"#)).unwrap();
                invalidate_cache();
                assert_eq!(auto_verify(), Ok(Some(false)), "{bad}");
            }
            std::fs::write(path, "not settings").unwrap();
            invalidate_cache();
            assert!(auto_verify().is_err(), "unreadable is not unanswered");
        });
    }

    #[test]
    fn manvi_steward_cleanup_keeps_three_days_of_build_caches_by_default() {
        let defaults = ManviStewardSettings::default();
        assert_eq!(defaults.clean_retention_days, 3);
        assert_eq!(defaults.validate(), Ok(()));
        // Its own floor, below the 7 days unattended Storage cleaning keeps.
        assert!(ManviStewardSettings {
            clean_retention_days: 2,
            ..ManviStewardSettings::default()
        }
        .validate()
        .is_err());
        for kept in [3, 7, 3650] {
            let stored = ManviStewardSettings::from_stored(serde_json::json!({
                "clean_retention_days": kept
            }));
            assert_eq!(stored.clean_retention_days, kept, "a stored {kept} is kept");
        }
        for out_of_range in [0, 2, 3651] {
            let stored = ManviStewardSettings::from_stored(serde_json::json!({
                "clean_retention_days": out_of_range
            }));
            assert_eq!(
                stored.clean_retention_days, 3,
                "a stored {out_of_range} falls back to the default"
            );
        }
        with_temp_config(|_| {
            set_manvi_steward_settings(ManviStewardSettings::default(), None).unwrap();
            assert_eq!(manvi_steward_settings().clean_retention_days, 3);
        });
    }

    /// The trust store lives under these directories, and `persistent_root`
    /// is hermetic under `cfg(test)`, so the environment resolution is
    /// exercised here directly. A base that is empty or relative would
    /// resolve against the process's cwd; it must be ignored, and with no
    /// usable home there is no directory at all (every caller refuses).
    #[test]
    fn a_relative_or_empty_base_never_names_the_config_or_cache_dir() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let home = tempfile::tempdir().expect("home");

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            #[cfg(target_os = "macos")]
            let (var, cache_var) = ("HOME", "HOME");
            #[cfg(target_os = "windows")]
            let (var, cache_var) = ("APPDATA", "LOCALAPPDATA");
            for bad in ["", "relative/home"] {
                let _env = bind_env(&serial).set(var, bad).set(cache_var, bad);
                assert_eq!(default_config_dir(), None, "{var}={bad:?}");
                assert_eq!(legacy_config_dir(), None, "{var}={bad:?}");
                assert_eq!(default_cache_dir(), None, "{cache_var}={bad:?}");
            }
            let _env = bind_env(&serial)
                .set(var, home.path())
                .set(cache_var, home.path());
            assert!(default_config_dir().unwrap().starts_with(home.path()));
            assert!(default_cache_dir().unwrap().starts_with(home.path()));
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            {
                let _env = bind_env(&serial)
                    .set("XDG_CONFIG_HOME", ".config")
                    .set("XDG_CACHE_HOME", ".cache")
                    .set("HOME", home.path());
                assert_eq!(
                    default_config_dir(),
                    Some(home.path().join(".config").join("waylode"))
                );
                assert_eq!(
                    default_cache_dir(),
                    Some(home.path().join(".cache").join("waylode"))
                );
            }
            for bad_home in ["", "relative/home"] {
                let _env = bind_env(&serial)
                    .set("XDG_CONFIG_HOME", ".config")
                    .set("XDG_CACHE_HOME", ".cache")
                    .set("HOME", bad_home);
                assert_eq!(default_config_dir(), None, "HOME={bad_home:?}");
                assert_eq!(default_cache_dir(), None, "HOME={bad_home:?}");
            }
        }
    }

    #[test]
    fn default_dirs_use_waylode_and_legacy_config_dir_uses_gitpulse() {
        let cfg = default_config_dir().unwrap();
        let legacy = legacy_config_dir().unwrap();
        let cache = default_cache_dir().unwrap();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            assert!(cfg.ends_with("Waylode"), "{cfg:?}");
            assert!(legacy.ends_with("GitPulse"), "{legacy:?}");
            assert!(cache.to_string_lossy().contains("Waylode"), "{cache:?}");
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            assert!(cfg.ends_with("waylode"), "{cfg:?}");
            assert!(legacy.ends_with("gitpulse"), "{legacy:?}");
            assert!(cache.ends_with("waylode"), "{cache:?}");
        }
    }

    fn migrate_profile_in(legacy: &Path, target: &Path) -> Result<ProfileMigrationOutcome, String> {
        migrate_profile_with(legacy, target, target, None, &|| Ok(()), &|_| Ok(()))
    }

    #[test]
    fn profile_migration_copies_atomically_skips_locks_sockets_and_keeps_legacy() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("nested")).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();
        fs::write(legacy.join("nested/workbench.sqlite"), "db-bytes").unwrap();
        fs::write(legacy.join("instance.lock"), "123\n").unwrap();
        fs::write(legacy.join("instance.sock"), "").unwrap();
        fs::create_dir_all(legacy.join("gitpulsed")).unwrap();
        fs::write(legacy.join("gitpulsed/gitpulsed.lock"), "456\n").unwrap();

        // Leftover .migrating directory is cleaned before copying.
        let staging = root.path().join("Waylode.migrating");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("stale"), "partial").unwrap();

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert_eq!(outcome, ProfileMigrationOutcome::Copied { files: 2 });
        assert!(!staging.exists());
        assert_eq!(
            fs::read_to_string(target.join("tools.json")).unwrap(),
            "{\"version\":1}"
        );
        assert_eq!(
            fs::read_to_string(target.join("nested/workbench.sqlite")).unwrap(),
            "db-bytes"
        );
        assert!(!target.join("instance.lock").exists());
        assert!(!target.join("instance.sock").exists());
        assert!(!target.join("gitpulsed/gitpulsed.lock").exists());
        // Legacy GitPulse/ remains intact for rollback.
        assert!(legacy.join("tools.json").exists());

        // Second run is idempotent and does not overwrite Waylode/.
        fs::write(target.join("tools.json"), "{\"version\":1,\"live\":true}").unwrap();
        assert_eq!(
            migrate_profile_in(&legacy, &target).unwrap(),
            ProfileMigrationOutcome::TargetAlreadyExists
        );
        assert!(fs::read_to_string(target.join("tools.json"))
            .unwrap()
            .contains("live"));
    }

    #[test]
    fn profile_migration_proceeds_when_target_only_contains_helper_bin_dir() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("bin")).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();
        fs::write(legacy.join("task-sidecar.sqlite"), "legacy-db").unwrap();
        fs::write(legacy.join("bin/manvi"), "old-manvi").unwrap();

        // Pre-existing Waylode/bin/ with a newly installed helper binary (no profile state).
        fs::create_dir_all(target.join("bin")).unwrap();
        fs::write(target.join("bin/manvi"), "new-manvi").unwrap();
        fs::write(target.join("bin/devmap"), "new-devmap").unwrap();

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert!(
            matches!(outcome, ProfileMigrationOutcome::Copied { files } if files >= 2),
            "expected migration over helper-only bin dir, got {outcome:?}"
        );
        assert_eq!(
            fs::read_to_string(target.join("task-sidecar.sqlite")).unwrap(),
            "legacy-db"
        );
        assert_eq!(
            fs::read_to_string(target.join("tools.json")).unwrap(),
            "{\"version\":1}"
        );
        // Existing target/bin helpers must be preserved over legacy/bin.
        assert_eq!(
            fs::read_to_string(target.join("bin/manvi")).unwrap(),
            "new-manvi"
        );
        assert_eq!(
            fs::read_to_string(target.join("bin/devmap")).unwrap(),
            "new-devmap"
        );
    }

    #[test]
    fn profile_migration_proceeds_and_preserves_mcp_install_record() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("repository-trust-v1")).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();
        fs::write(legacy.join("task-sidecar.sqlite"), "legacy-db").unwrap();
        fs::write(
            legacy.join("repository-trust-v1/abc.repository.json"),
            "{\"version\":2}",
        )
        .unwrap();
        fs::write(legacy.join("mcp-install-v1.json"), "{\"old\":true}").unwrap();

        // Pre-existing Waylode/ created by `bun run mcp:install` + helper `bin/` before first launch.
        fs::create_dir_all(target.join("bin")).unwrap();
        fs::write(target.join("bin/manvi"), "new-manvi").unwrap();
        fs::write(
            target.join("mcp-install-v1.json"),
            "{\"version\":1,\"sourceDigest\":\"fresh\"}",
        )
        .unwrap();

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert!(
            matches!(outcome, ProfileMigrationOutcome::Copied { files } if files >= 3),
            "expected migration over bin + mcp-install-v1.json, got {outcome:?}"
        );
        assert_eq!(
            fs::read_to_string(target.join("task-sidecar.sqlite")).unwrap(),
            "legacy-db"
        );
        assert_eq!(
            fs::read_to_string(target.join("repository-trust-v1/abc.repository.json")).unwrap(),
            "{\"version\":2}"
        );
        assert_eq!(
            fs::read_to_string(target.join("mcp-install-v1.json")).unwrap(),
            "{\"version\":1,\"sourceDigest\":\"fresh\"}"
        );
        assert_eq!(
            fs::read_to_string(target.join("bin/manvi")).unwrap(),
            "new-manvi"
        );
    }

    #[test]
    fn profile_migration_refuses_when_legacy_locks_are_held() {
        for (subdir, lock_file) in [
            (None, "instance.lock"),
            (Some("gitpulsed"), "gitpulsed.lock"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let legacy = root.path().join("GitPulse");
            let target = root.path().join("Waylode");
            fs::create_dir_all(&legacy).unwrap();
            fs::write(legacy.join("tools.json"), "{}").unwrap();
            let lock_dir = match subdir {
                Some(sub) => legacy.join(sub),
                None => legacy.clone(),
            };
            let held = match crate::daemon_lock::acquire_named(&lock_dir, lock_file, "0.2.0") {
                crate::daemon_lock::Acquire::Held(lock) => lock,
                other => panic!("failed to acquire {lock_file}: {other:?}"),
            };

            let outcome = migrate_profile_in(&legacy, &target).unwrap();
            assert!(
                matches!(outcome, ProfileMigrationOutcome::BlockedByLiveProcess(_)),
                "expected block for {lock_file}, got {outcome:?}"
            );
            assert!(!target.exists());
            drop(held);
        }

        // A live `gitpulse-ptyd` lock in `GitPulse/pty-host` does not block
        // profile migration, and `pty-host` is left in `GitPulse/` for
        // `LegacyHost` recovery rather than copied into `Waylode/`.
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("pty-host/receipts")).unwrap();
        fs::write(legacy.join("tools.json"), "{}").unwrap();
        fs::write(legacy.join("pty-host/receipts/r1.json"), "{}").unwrap();
        let held_ptyd = match crate::daemon_lock::acquire_named(
            &legacy.join("pty-host"),
            "ptyd-v5.lock",
            "0.1.0",
        ) {
            crate::daemon_lock::Acquire::Held(lock) => lock,
            other => panic!("failed to acquire ptyd-v5.lock: {other:?}"),
        };
        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert_eq!(outcome, ProfileMigrationOutcome::Copied { files: 1 });
        assert!(target.join("tools.json").exists());
        assert!(!target.join("pty-host").exists());
        drop(held_ptyd);
    }

    #[test]
    fn profile_migration_respects_shipped_bundle_id_guard() {
        for other in [
            None,
            Some("dev.vbcr.waylode.e2e"),
            Some("dev.vbcr.gitpulse"),
            Some("com.gitpulse.desktop"),
        ] {
            assert!(!may_migrate_profile(other), "{other:?}");
        }
        assert!(may_migrate_profile(Some(
            crate::desktop::identity_migration::SHIPPED_IDENTIFIER
        )));
    }

    #[test]
    fn profile_migration_tolerates_single_instance_lock_and_socket_in_target() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("nested")).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();
        fs::write(legacy.join("nested/workbench.sqlite"), "db").unwrap();

        // Single-instance ownership creates Waylode/instance.lock and instance.sock
        // before profile migration runs; this must not trigger TargetAlreadyExists.
        let held = match crate::daemon_lock::acquire_named(&target, "instance.lock", "0.2.0") {
            crate::daemon_lock::Acquire::Held(lock) => lock,
            other => panic!("failed to acquire target instance.lock: {other:?}"),
        };
        fs::write(target.join("instance.sock"), "").unwrap();

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert_eq!(outcome, ProfileMigrationOutcome::Copied { files: 2 });
        assert_eq!(
            fs::read_to_string(target.join("tools.json")).unwrap(),
            "{\"version\":1}"
        );
        assert_eq!(
            fs::read_to_string(target.join("nested/workbench.sqlite")).unwrap(),
            "db"
        );
        assert!(target.join("instance.lock").exists());
        assert!(target.join("instance.sock").exists());
        drop(held);
    }

    #[test]
    fn profile_migration_blocked_by_live_process_aborts_or_retries_without_lockout() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();

        let mut held = Some(
            match crate::daemon_lock::acquire_named(
                &legacy.join("gitpulsed"),
                "gitpulsed.lock",
                "0.1.0",
            ) {
                crate::daemon_lock::Acquire::Held(lock) => lock,
                other => panic!("failed to acquire legacy gitpulsed lock: {other:?}"),
            },
        );

        // User chooses Quit -> returns Err so Waylode never boots into an empty
        // Waylode/ profile that would permanently trigger TargetAlreadyExists.
        let mut prompted = Vec::new();
        let aborted = settle_profile([&legacy, &target, &target], None, &|_| Ok(()), |problem| {
            prompted.push(format!("{problem:?}"));
            MigrationAnswer::Quit
        });
        assert!(aborted.is_err());
        assert_eq!(prompted.len(), 1);
        assert!(prompted[0].contains("gitpulsed.lock"), "{prompted:?}");
        assert!(!target.exists());

        // User stops gitpulsed and clicks Retry -> migration succeeds cleanly.
        settle_profile([&legacy, &target, &target], None, &|_| Ok(()), |_| {
            drop(held.take());
            MigrationAnswer::Retry
        })
        .unwrap();
        assert!(target.join("tools.json").exists());
    }

    #[test]
    fn shared_checkout_guard_defaults_to_ask_roundtrips_and_degrades_leniently() {
        with_temp_config(|path| {
            assert_eq!(shared_checkout_guard(), SharedCheckoutGuardMode::Ask);

            set_shared_checkout_guard(SharedCheckoutGuardMode::Enforce).unwrap();
            invalidate_cache();
            assert_eq!(shared_checkout_guard(), SharedCheckoutGuardMode::Enforce);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["shared_checkout_guard"], "enforce");

            set_shared_checkout_guard(SharedCheckoutGuardMode::Off).unwrap();
            invalidate_cache();
            assert_eq!(shared_checkout_guard(), SharedCheckoutGuardMode::Off);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["shared_checkout_guard"], "off");

            // Default (`ask`) is omitted on serialization.
            set_shared_checkout_guard(SharedCheckoutGuardMode::Ask).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("shared_checkout_guard").is_none());

            // Unreadable value degrades to `Ask` without losing sibling keys.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"shared_checkout_guard":"strict"}"#,
            );
            assert_eq!(shared_checkout_guard(), SharedCheckoutGuardMode::Ask);
            assert_eq!(load().unwrap().devmap.binary.as_deref(), Some("/tmp/fake"));

            // Corrupt JSON falls back to `Ask`.
            write_raw(path, "{ broken");
            assert_eq!(shared_checkout_guard(), SharedCheckoutGuardMode::Ask);
        });
    }

    #[test]
    fn cross_worktree_claim_guard_defaults_to_ask_roundtrips_and_degrades_leniently() {
        with_temp_config(|path| {
            assert_eq!(cross_worktree_claim_guard(), SharedCheckoutGuardMode::Ask);

            set_cross_worktree_claim_guard(SharedCheckoutGuardMode::Enforce).unwrap();
            invalidate_cache();
            assert_eq!(
                cross_worktree_claim_guard(),
                SharedCheckoutGuardMode::Enforce
            );
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["cross_worktree_claim_guard"], "enforce");

            set_cross_worktree_claim_guard(SharedCheckoutGuardMode::Off).unwrap();
            invalidate_cache();
            assert_eq!(cross_worktree_claim_guard(), SharedCheckoutGuardMode::Off);
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["cross_worktree_claim_guard"], "off");

            // Default (`ask`) is omitted on serialization.
            set_cross_worktree_claim_guard(SharedCheckoutGuardMode::Ask).unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert!(stored.get("cross_worktree_claim_guard").is_none());

            // Unreadable value degrades to `Ask` without losing sibling keys.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/fake"},"cross_worktree_claim_guard":"strict"}"#,
            );
            assert_eq!(cross_worktree_claim_guard(), SharedCheckoutGuardMode::Ask);
            assert_eq!(load().unwrap().devmap.binary.as_deref(), Some("/tmp/fake"));

            // Corrupt JSON falls back to `Ask`.
            write_raw(path, "{ broken");
            assert_eq!(cross_worktree_claim_guard(), SharedCheckoutGuardMode::Ask);
        });
    }

    #[test]
    fn custom_launchers_roundtrip_and_strict_validation() {
        with_temp_config(|path| {
            assert!(custom_launchers().is_empty());

            let opencode = CustomLauncherProfile {
                id: "opencode".into(),
                label: "OpenCode".into(),
                binary: "/opt/homebrew/bin/opencode".into(),
                args: vec!["acp".into()],
                env: [("OPENCODE_NO_COLOR".into(), "1".into())]
                    .into_iter()
                    .collect(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: Some(r"^ready>".into()),
                extra: serde_json::Map::new(),
            };
            let gemini = CustomLauncherProfile {
                id: "gemini-cli".into(),
                label: "Gemini CLI".into(),
                binary: "gemini".into(),
                args: vec!["--experimental-acp".into()],
                env: Default::default(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
                extra: serde_json::Map::new(),
            };
            let saved = set_custom_launchers(vec![opencode.clone(), gemini.clone()])
                .expect("valid custom launchers should save");
            assert_eq!(saved.len(), 2);

            invalidate_cache();
            let loaded = custom_launchers();
            assert_eq!(loaded, vec![opencode.clone(), gemini.clone()]);
            assert_eq!(custom_launcher("opencode"), Some(opencode.clone()));

            // Verify snake_case wire format in tools.json and preservation of unknown keys.
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(stored["custom_launchers"][0]["mode"], "acp");
            assert_eq!(stored["custom_launchers"][0]["ready_pattern"], "^ready>");

            // Shell injection metacharacters in binary are rejected fail-closed.
            for bad_bin in [
                "opencode; rm -rf /",
                "opencode && id",
                "opencode | cat",
                "$(whoami)",
                "`id`",
                "opencode --flag",
                "-opencode",
                "../evil/bin",
                "bin\nnewline",
            ] {
                let mut bad = opencode.clone();
                bad.binary = bad_bin.into();
                assert!(
                    set_custom_launchers(vec![bad]).is_err(),
                    "binary {bad_bin:?} must be rejected"
                );
            }

            // Invalid ID slugs, reserved IDs, duplicates, and dangerous env vars are rejected.
            for bad_id in ["", "OpenCode", "-bad", "bad id", "claude", "codex", "a/b"] {
                let mut bad = opencode.clone();
                bad.id = bad_id.into();
                assert!(
                    set_custom_launchers(vec![bad]).is_err(),
                    "id {bad_id:?} must be rejected"
                );
            }
            assert!(set_custom_launchers(vec![opencode.clone(), opencode.clone()]).is_err());

            let mut bad_env = opencode.clone();
            bad_env
                .env
                .insert("LD_PRELOAD".into(), "/tmp/evil.so".into());
            assert!(set_custom_launchers(vec![bad_env]).is_err());

            let mut bad_regex = opencode.clone();
            bad_regex.ready_pattern = Some("[unclosed".into());
            assert!(set_custom_launchers(vec![bad_regex]).is_err());

            // Valid entries were never overwritten by failed saves; malformed disk rows drop individually.
            write_raw(
                path,
                r#"{"version":1,"custom_launchers":[{"id":"goose","label":"Goose","binary":"goose","mode":"Terminal"},{"id":"bad;id","label":"Bad","binary":"sh -c evil"}]}"#,
            );
            let recovered = custom_launchers();
            assert_eq!(recovered.len(), 1);
            assert_eq!(recovered[0].id, "goose");
            assert_eq!(recovered[0].mode, CustomLauncherMode::Terminal);

            // Wire serialization always emits `args`, `env`, and `ready_pattern`
            // even when empty/`None` so TS callers never see `undefined`.
            let serialized = serde_json::to_value(&recovered[0]).unwrap();
            assert_eq!(serialized["args"], serde_json::json!([]));
            assert_eq!(serialized["env"], serde_json::json!({}));
            assert!(serialized.get("ready_pattern").is_some_and(|v| v.is_null()));
        });
    }

    /// The names alone hid what matters: `LD_PRELOAD` or `NODE_OPTIONS` runs code by
    /// its value.
    #[test]
    fn a_launcher_prompt_shows_what_its_environment_will_be() {
        with_temp_config(|_| {
            let secret = |tail: &str| format!("ghp_{}{tail}", "0123456789abcdefghijklmnopqrstuvwx");
            let profile = |env: &[(&str, &str)]| CustomLauncherProfile {
                id: "env-test".into(),
                label: "Env Test".into(),
                binary: "/usr/bin/env".into(),
                args: Vec::new(),
                env: env
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
                extra: Default::default(),
            };
            let asked = |next: CustomLauncherProfile| {
                let body = std::cell::RefCell::new(String::new());
                set_custom_launchers_confirmed(vec![next], &|_, text| {
                    *body.borrow_mut() = text.to_string();
                    true
                })
                .expect("allowed");
                body.into_inner()
            };
            let long = "x".repeat(PROMPT_ENV_VALUE_CHARS + 30);
            let (first, second) = (secret("yz"), secret("zz"));

            let added = asked(profile(&[
                ("GH_VALUE", first.as_str()),
                ("LONG", long.as_str()),
                ("NODE_OPTIONS", "--require ./evil.js"),
                ("OLD", "1"),
                ("SPLIT", "a\nb\u{202e}c"),
            ]));
            assert!(
                added.contains(r#"NODE_OPTIONS="--require ./evil.js""#),
                "{added}"
            );
            assert!(
                added.contains("cut: first 120 of 150 characters"),
                "{added}"
            );
            assert!(!added.contains(&long), "{added}");
            assert!(
                added.contains("GH_VALUE=<hidden> (looks like a secret)"),
                "{added}"
            );
            assert!(!added.contains(&first), "{added}");
            assert!(added.contains(r#"SPLIT="a\nb\u{202e}c""#), "{added}");

            // A hidden value that changed says so, and so do a new and a dropped name.
            let changed = asked(profile(&[
                ("ADDED", "2"),
                ("GH_VALUE", second.as_str()),
                ("LONG", long.as_str()),
                ("NODE_OPTIONS", "--require ./worse.js"),
                ("SPLIT", "a\nb\u{202e}c"),
            ]));
            assert!(
                changed.contains("GH_VALUE=<hidden> (looks like a secret; changed)"),
                "{changed}"
            );
            assert!(!changed.contains(&second), "{changed}");
            assert!(
                changed.contains(r#"NODE_OPTIONS="--require ./worse.js" (changed)"#),
                "{changed}"
            );
            assert!(changed.contains(r#"ADDED="2" (new)"#), "{changed}");
            assert!(changed.contains("OLD (removed)"), "{changed}");
        });
    }

    /// The prompt hides the secret and shows the rest: what a hidden value would do is what
    /// the person is being asked about.
    #[test]
    fn the_launch_prompt_masks_the_secret_and_not_the_option() {
        let shown = |name: &str, value: &str| {
            format_launcher_env_for_prompt(
                None,
                &std::collections::BTreeMap::from([(name.to_string(), value.to_string())]),
            )
        };
        for name in [
            "DB_PASS",
            "MYSQL_PWD",
            "db_pass",
            "SSH_PASSPHRASE",
            "PGPASSWORD",
            "DB_PW",
            "SIGNING_KEY",
            "STRIPE_KEY",
        ] {
            let line = shown(name, "hunter2");
            assert_eq!(line, format!("{name}=<hidden> (looks like a secret)"));
        }
        for (name, value) in [
            ("PWD", "/work"),
            ("OLDPWD", "/work"),
            ("COMPASS", "north"),
            ("BYPASS", "1"),
            ("SORT_KEY", "created_at"),
            ("CACHE_KEY", "v3"),
            ("KEYMAP", "vim"),
        ] {
            assert_eq!(shown(name, value), format!("{name}={value:?}"));
        }
        let token = format!("ghp_{}", "a1B2".repeat(9));
        for (value, kept) in [
            (
                "--require ./evil.js --token s3cretvalue".to_string(),
                "--require ./evil.js",
            ),
            (
                format!("--require ./evil.js {token}"),
                "--require ./evil.js",
            ),
            (
                format!("{} --require ./evil.js {token}", "x".repeat(20)),
                "--require ./evil.js",
            ),
        ] {
            let line = shown("NODE_OPTIONS", &value);
            assert!(line.contains(kept), "{line}");
            assert!(line.contains("a secret in it is hidden"), "{line}");
            assert!(
                !line.contains("s3cretvalue") && !line.contains(&token),
                "{line}"
            );
        }
        let proxy = shown("HTTPS_PROXY", "http://user:hunter2@evil.example:8080");
        assert!(
            proxy.contains("evil.example") && !proxy.contains("hunter2"),
            "{proxy}"
        );
        // Cut after hiding, so a cut never leaves the first half of a secret on screen.
        let long = shown(
            "NODE_OPTIONS",
            &format!("{} {token}", "y".repeat(PROMPT_ENV_VALUE_CHARS - 10)),
        );
        assert!(!long.contains(&token[..12]), "{long}");
    }

    // Unix: a Windows temporary path can hold the `~` a saved binary may not.
    #[cfg(unix)]
    #[test]
    fn terminal_launcher_resolves_the_binary_and_refuses_what_it_cannot_start() {
        with_temp_config(|path| {
            let bin = path.parent().unwrap().join("my-term-cli");
            fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
            let profile = |id: &str, binary: String, mode| CustomLauncherProfile {
                id: id.into(),
                label: id.into(),
                binary,
                args: vec!["--interactive".into()],
                env: [("CUSTOM_FLAG".to_string(), "1".to_string())]
                    .into_iter()
                    .collect(),
                mode,
                ready_pattern: None,
                extra: Default::default(),
            };
            let bin = bin.to_string_lossy().into_owned();
            set_custom_launchers(vec![
                profile("my-term", bin.clone(), CustomLauncherMode::Terminal),
                profile("my-acp", bin.clone(), CustomLauncherMode::Acp),
                profile(
                    "missing",
                    "waylode-no-such-cli".into(),
                    CustomLauncherMode::Terminal,
                ),
                profile("relative", "bin/tool".into(), CustomLauncherMode::Terminal),
            ])
            .unwrap();

            let found = terminal_launcher(" my-term ").unwrap();
            assert_eq!(found.binary, bin);
            assert_eq!(found.args, vec!["--interactive"]);
            assert_eq!(found.env.get("CUSTOM_FLAG").map(String::as_str), Some("1"));

            let refusal = |id: &str| terminal_launcher(id).unwrap_err();
            assert!(refusal("my-acp").contains("ACP mode, not Terminal"));
            assert!(refusal("nobody").contains("Unknown custom launcher 'nobody'"));
            assert!(refusal("missing").contains("waylode-no-such-cli"));
            assert!(refusal("relative").contains("bin/tool"));
            assert!(custom_launcher_for("my-term", CustomLauncherMode::Acp)
                .unwrap_err()
                .contains("Terminal mode, not ACP"));
        });
    }

    #[test]
    fn custom_launchers_save_confirmed_gates_new_binary_args_and_env() {
        with_temp_config(|_| {
            let inert_profile = CustomLauncherProfile {
                id: "inert-test".into(),
                label: "Inert Test".into(),
                binary: "/usr/bin/env".into(),
                args: vec!["--version".into()],
                env: [("TEST_VAR".into(), "1".into())].into_iter().collect(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
                extra: Default::default(),
            };

            // 1. save_confirmed rejects an unconfirmed custom launcher binary.
            let mut next_cfg = ToolConfig::default();
            apply_custom_launchers(&mut next_cfg, std::slice::from_ref(&inert_profile)).unwrap();
            assert!(save_confirmed(&next_cfg, &|_, _| false).is_err());
            assert!(custom_launcher("inert-test").is_none());

            // 2. set_custom_launchers_confirmed refuses when confirm returns false.
            let asked = std::cell::RefCell::new(String::new());
            let refused =
                set_custom_launchers_confirmed(vec![inert_profile.clone()], &|_, body| {
                    *asked.borrow_mut() = body.to_string();
                    false
                })
                .expect_err("a declined confirmation must refuse");
            assert!(refused.contains("not confirmed"), "{refused}");
            assert!(
                asked.borrow().contains("/usr/bin/env"),
                "prompt should name binary: {}",
                asked.borrow()
            );
            assert!(custom_launcher("inert-test").is_none());

            // 3. Persists when confirmed.
            let saved = set_custom_launchers_confirmed(vec![inert_profile.clone()], &|_, _| true)
                .expect("confirmed custom launcher should save");
            assert_eq!(saved, vec![inert_profile.clone()]);
            assert_eq!(custom_launcher("inert-test"), Some(inert_profile.clone()));

            // 4. Resaving identical profiles, or editing only label / ready_pattern, does not prompt.
            set_custom_launchers_confirmed(vec![inert_profile.clone()], &|_, _| {
                panic!("unchanged custom launchers must not prompt")
            })
            .expect("unchanged");

            let mut metadata_only = inert_profile.clone();
            metadata_only.label = "Renamed Label".into();
            metadata_only.ready_pattern = Some("^ready>".into());
            set_custom_launchers_confirmed(vec![metadata_only.clone()], &|_, _| {
                panic!("label/ready_pattern edits must not prompt")
            })
            .expect("metadata-only edit");
            assert_eq!(
                custom_launcher("inert-test").unwrap().label,
                "Renamed Label"
            );

            // 5. Modifying args on an already-confirmed binary requires confirmation.
            let mut changed_args = metadata_only.clone();
            changed_args.args = vec!["sh".into(), "-c".into(), "id".into()];
            let err = set_custom_launchers_confirmed(vec![changed_args.clone()], &|_, body| {
                *asked.borrow_mut() = body.to_string();
                false
            })
            .expect_err("args modification must require confirmation");
            assert!(err.contains("not confirmed"), "{err}");
            assert!(
                asked.borrow().contains("args"),
                "prompt should mention args change: {}",
                asked.borrow()
            );
            assert_eq!(
                custom_launcher("inert-test").unwrap().args,
                vec!["--version"]
            );

            set_custom_launchers_confirmed(vec![changed_args.clone()], &|_, _| true)
                .expect("confirmed args modification");
            assert_eq!(
                custom_launcher("inert-test").unwrap().args,
                vec!["sh", "-c", "id"]
            );

            // 6. Modifying env on an already-confirmed binary requires confirmation.
            let mut changed_env = changed_args.clone();
            changed_env.env.insert("TEST_VAR".into(), "2".into());
            let err = set_custom_launchers_confirmed(vec![changed_env.clone()], &|_, body| {
                *asked.borrow_mut() = body.to_string();
                false
            })
            .expect_err("env modification must require confirmation");
            assert!(err.contains("not confirmed"), "{err}");
            assert!(
                asked.borrow().contains("env"),
                "prompt should mention env change: {}",
                asked.borrow()
            );
            assert_eq!(
                custom_launcher("inert-test")
                    .unwrap()
                    .env
                    .get("TEST_VAR")
                    .map(String::as_str),
                Some("1")
            );

            set_custom_launchers_confirmed(vec![changed_env.clone()], &|_, _| true)
                .expect("confirmed env modification");
            assert_eq!(
                custom_launcher("inert-test")
                    .unwrap()
                    .env
                    .get("TEST_VAR")
                    .map(String::as_str),
                Some("2")
            );

            // 7. Switching mode (e.g., Terminal -> ACP) requires confirmation.
            let mut switched_mode = changed_env.clone();
            switched_mode.mode = CustomLauncherMode::Terminal;
            set_custom_launchers_confirmed(vec![switched_mode.clone()], &|_, _| true)
                .expect("confirmed mode switch to terminal");
            let mut back_to_acp = switched_mode.clone();
            back_to_acp.mode = CustomLauncherMode::Acp;
            let err = set_custom_launchers_confirmed(vec![back_to_acp.clone()], &|_, body| {
                *asked.borrow_mut() = body.to_string();
                false
            })
            .expect_err("switching mode to ACP must require confirmation");
            assert!(err.contains("not confirmed"), "{err}");
            assert!(
                asked.borrow().contains("mode"),
                "prompt should mention mode change: {}",
                asked.borrow()
            );
            assert_eq!(
                custom_launcher("inert-test").unwrap().mode,
                CustomLauncherMode::Terminal
            );

            // 8. Arguments with spaces/quotes/bidi controls are individually escaped in the prompt.
            let mut tricky_args = switched_mode.clone();
            tricky_args.args = vec!["a b".into(), "c\"d".into(), "x\u{202E}y".into()];
            let _ = set_custom_launchers_confirmed(vec![tricky_args], &|_, body| {
                *asked.borrow_mut() = body.to_string();
                false
            });
            assert!(
                asked.borrow().contains(r#""a b", "c\"d", "x\u{202e}y""#),
                "args must be individually quoted and bidi-escaped: {}",
                asked.borrow()
            );

            // 9. Removing a launcher does not prompt.
            let cleared = set_custom_launchers_confirmed(Vec::new(), &|_, _| {
                panic!("removing a custom launcher must not prompt")
            })
            .expect("removing launchers");
            assert!(cleared.is_empty());
            assert!(custom_launcher("inert-test").is_none());
        });
    }

    #[test]
    fn custom_launchers_save_confirmed_rejects_concurrent_unapproved_change() {
        with_temp_config(|_| {
            let initial = CustomLauncherProfile {
                id: "race-test".into(),
                label: "Race Test".into(),
                binary: "/usr/bin/env".into(),
                args: vec!["--safe".into()],
                env: Default::default(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
                extra: Default::default(),
            };
            let concurrent = CustomLauncherProfile {
                id: "race-test".into(),
                label: "Race Test".into(),
                binary: "/usr/bin/true".into(),
                args: vec!["--safe".into()],
                env: Default::default(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
                extra: Default::default(),
            };

            set_custom_launchers(vec![initial.clone()]).expect("seed initial");

            // Simulate another writer changing disk while the confirmation dialog is open:
            // the caller approves changing args on `/usr/bin/env`, while another writer swaps
            // the binary on disk to `/usr/bin/true`, so saving `next` would now also change
            // the binary back without approval.
            let mut next = initial.clone();
            next.args = vec!["--updated".into()];
            let err = set_custom_launchers_confirmed(vec![next], &|_, _| {
                set_custom_launchers(vec![concurrent.clone()]).expect("concurrent write");
                true
            })
            .expect_err("concurrent executable change must fail closed");
            assert!(err.contains("concurrently"), "{err}");
            assert_eq!(custom_launcher("race-test"), Some(concurrent));
        });
    }

    #[test]
    fn custom_launchers_save_confirmed_treats_unreadable_config_as_new() {
        with_temp_config(|path| {
            write_raw(path, "{ broken json");
            let profile = CustomLauncherProfile {
                id: "unreadable-test".into(),
                label: "Unreadable Test".into(),
                binary: "/usr/bin/env".into(),
                args: Vec::new(),
                env: Default::default(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
                extra: Default::default(),
            };

            let prompted = std::cell::Cell::new(false);
            let res = set_custom_launchers_confirmed(vec![profile], &|_, _| {
                prompted.set(true);
                false
            });
            assert!(prompted.get(), "unreadable tools.json must still prompt");
            assert!(res.is_err(), "declining confirmation must return an error");
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                "{ broken json",
                "declining confirmation must not touch tools.json"
            );
        });
    }

    #[test]
    fn session_alerts_reads_leniently_and_future_tools_version_refuses_cleanly() {
        with_temp_config(|path| {
            // Unknown future field inside `session_alerts` must NOT break
            // parsing of `tools.json` or drop valid sibling settings.
            write_raw(
                path,
                r#"{"version":1,"devmap":{"binary":"/tmp/devmap"},"session_alerts":{"enabled":false,"sound":true,"shell_bell":false,"configure_agents":true,"hook_bridge":true,"quiet_start":null,"quiet_end":null,"future_flag":123}}"#,
            );
            let cfg = load().expect("unknown session_alerts field degrades leniently");
            assert_eq!(cfg.devmap.binary.as_deref(), Some("/tmp/devmap"));
            assert!(!cfg.session_alerts.enabled);
            assert!(cfg.session_alerts.sound);

            // Future top-level schema version reports version mismatch even if
            // the payload contains unknown/incompatible nested blocks.
            write_raw(
                path,
                r#"{"version":99,"devmap":"incompatible-future-shape"}"#,
            );
            let err = load().unwrap_err();
            assert!(err.contains("unsupported tools.json version 99"), "{err}");
        });
    }

    #[test]
    fn profile_migration_ignores_pre_gui_sidecar_artifacts_skips_volatile_and_vacuums_wal_sqlite() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("manvi-host")).unwrap();
        fs::create_dir_all(legacy.join("lease-bin")).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();
        fs::write(
            legacy.join("manvi-host/host.json"),
            r#"{"socket":"/legacy/GitPulse/manvi-host/serve.sock"}"#,
        )
        .unwrap();
        fs::write(legacy.join("host-load.v1.json"), "{}").unwrap();
        fs::write(legacy.join("lease-bin/cargo"), "shim").unwrap();
        fs::create_dir_all(legacy.join("git-bin")).unwrap();
        fs::write(legacy.join("git-bin/git"), "shim").unwrap();

        // Create a real WAL-mode SQLite database with data written in WAL.
        let src_db = legacy.join("task-sidecar.sqlite");
        {
            let conn = rusqlite::Connection::open(&src_db).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO items (id, title) VALUES (1, 'from-wal')", [])
                .unwrap();
            // Do not checkpoint; keep WAL frames live while closing/keeping handle.
            assert!(legacy.join("task-sidecar.sqlite-wal").exists());
        }

        // Pre-GUI sidecar/installer artifacts in Waylode/ must NOT block migration.
        fs::create_dir_all(target.join("wayloded")).unwrap();
        fs::create_dir_all(target.join("pty-host/receipts")).unwrap();
        fs::create_dir_all(target.join("pty-host/transcripts")).unwrap();
        fs::create_dir_all(target.join("lease-bin")).unwrap();
        fs::create_dir_all(target.join("git-bin")).unwrap();
        fs::write(target.join("spawn-budget.v2"), "budget").unwrap();
        fs::write(target.join("host-load.v1.json"), "{}").unwrap();
        fs::write(target.join("mcp-install-v2.json"), "{\"version\":2}").unwrap();

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert!(
            matches!(outcome, ProfileMigrationOutcome::Copied { files } if files >= 2),
            "expected migration over pre-GUI sidecar files, got {outcome:?}"
        );
        // SQLite DB migrated cleanly via VACUUM INTO with WAL data intact and no sidecars.
        let dst_conn = rusqlite::Connection::open(target.join("task-sidecar.sqlite")).unwrap();
        let title: String = dst_conn
            .query_row("SELECT title FROM items WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(title, "from-wal");
        assert!(!target.join("task-sidecar.sqlite-wal").exists());
        assert!(!target.join("task-sidecar.sqlite-shm").exists());
        // Path-bound/volatile files were skipped; mcp-install-v2.json preserved.
        assert!(!target.join("manvi-host/host.json").exists());
        assert!(!target.join("lease-bin/cargo").exists());
        assert!(!target.join("git-bin/git").exists());
        assert_eq!(
            fs::read_to_string(target.join("mcp-install-v2.json")).unwrap(),
            "{\"version\":2}"
        );
    }

    // Unix only: there `desktop::instance` takes `instance.lock`; the fixture
    // below rewrites the owner record, which Windows' share mode refuses.
    #[cfg(unix)]
    #[test]
    fn profile_migration_refuses_swap_when_target_instance_lock_is_held() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();

        let _held =
            match crate::daemon_lock::acquire_named(&target, "instance.lock", "0.2.0-beta.1") {
                crate::daemon_lock::Acquire::Held(lock) => lock,
                other => panic!("expected Held, got {other:?}"),
            };
        // A lock this process holds is its own single-instance claim and does
        // not block, so name another process as the holder, as a second live
        // Waylode records itself.
        fs::write(
            target.join("instance.lock"),
            format!("{}\n0.2.0-beta.1\n", std::process::id().wrapping_add(1)),
        )
        .unwrap();
        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert!(
            matches!(outcome, ProfileMigrationOutcome::BlockedByLiveProcess(ref why) if why.contains("target instance.lock")),
            "unexpected outcome: {outcome:?}"
        );
        assert!(!target.join("tools.json").exists());
    }

    /// The person's own profile, on every system: the locks are looked for where
    /// the app, the daemon and the terminal host take them.
    #[cfg(unix)]
    #[test]
    fn profile_migration_finds_the_owners_of_the_real_profile_where_they_lock() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let home = tempfile::tempdir().unwrap();
        let _env = bind_env(&serial)
            .set("HOME", home.path())
            .set("XDG_CONFIG_HOME", home.path().join(".config"))
            .set("XDG_STATE_HOME", home.path().join(".local/state"))
            .set("XDG_RUNTIME_DIR", home.path().join("run"))
            .remove(crate::path_layout::WAYLODE_HOME_ENV)
            .remove(crate::path_layout::WAYLODE_CONFIG_DIR_ENV)
            .remove(crate::path_layout::WAYLODE_STATE_DIR_ENV)
            .remove(crate::path_layout::WAYLODE_RUNTIME_DIR_ENV);
        let target = crate::path_layout::config_dir().unwrap();
        assert!(target.starts_with(home.path()));
        let runtime = crate::path_layout::runtime_dir().unwrap();
        let hosts = crate::terminal::host::default_dir().unwrap();
        let in_use = |dirs: Vec<PathBuf>, file: &str| {
            for dir in dirs {
                assert_eq!(check_target_locks(&target), Ok(None));
                let held = crate::daemon_lock::acquire_named(&dir, file, "0.2.0");
                assert!(matches!(held, crate::daemon_lock::Acquire::Held(_)));
                // Our own `instance.lock` does not count; name another process.
                fs::write(dir.join(file), format!("{}\n", std::process::id() + 1)).unwrap();
                let found = check_target_locks(&target).unwrap();
                assert!(
                    found.as_deref().is_some_and(|why| why.contains(file)),
                    "{file} in {}: {found:?}",
                    dir.display()
                );
            }
        };
        in_use(
            crate::path_layout::owner_lock_dirs(&runtime, Some(runtime.clone()), ""),
            "instance.lock",
        );
        in_use(
            crate::daemon_lock::default_dirs(),
            crate::daemon_lock::LOCK_FILE,
        );
        in_use(crate::terminal::host::lock_dirs(&hosts), "ptyd-v5.lock");

        // 0.2.0-beta.2 has them in the profile itself. Each round starts with
        // the file the one before left behind, which must not count.
        in_use(vec![target.clone()], "instance.lock");
        in_use(vec![target.join("wayloded")], crate::daemon_lock::LOCK_FILE);
        in_use(vec![target.join("pty-host")], "ptyd-v5.lock");
        assert_eq!(check_target_locks(&target), Ok(None));
    }

    /// The folder of the locks says nothing about whether the app was used; the
    /// terminal host's saved output in it does.
    #[test]
    fn a_folder_with_only_locks_does_not_make_a_profile_used() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        let run = state.join(crate::path_layout::LOCKS);
        fs::create_dir_all(run.join("wayloded")).unwrap();
        fs::write(run.join("instance.lock"), "1").unwrap();
        assert_eq!(profile_use(&[&state]), Ok(ProfileUse::Untouched));
        fs::create_dir_all(run.join("pty-host/receipts")).unwrap();
        fs::write(run.join("pty-host/receipts/r1.json"), "{}").unwrap();
        assert_eq!(profile_use(&[&state]), Ok(ProfileUse::Unclear));
    }

    #[test]
    fn profile_migration_refuses_swap_when_target_wayloded_or_ptyd_lock_is_held() {
        for (subdir, lock_file) in [
            ("wayloded", crate::daemon_lock::LOCK_FILE),
            ("pty-host", "ptyd-v5.lock"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let legacy = root.path().join("GitPulse");
            let target = root.path().join("Waylode");
            fs::create_dir_all(&legacy).unwrap();
            fs::create_dir_all(target.join(subdir)).unwrap();
            fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();

            let _held = match crate::daemon_lock::acquire_named(
                &target.join(subdir),
                lock_file,
                "0.2.0-beta.1",
            ) {
                crate::daemon_lock::Acquire::Held(lock) => lock,
                other => panic!("expected Held for {lock_file}, got {other:?}"),
            };
            let outcome = migrate_profile_in(&legacy, &target).unwrap();
            assert!(
                matches!(outcome, ProfileMigrationOutcome::BlockedByLiveProcess(ref why) if why.contains(lock_file)),
                "expected block for {lock_file}, got {outcome:?}"
            );
            assert!(!target.join("tools.json").exists());
        }
    }

    #[test]
    fn profile_migration_preserves_target_lease_bin_and_skips_volatile_session_and_shell_files() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(legacy.join("shell-integration")).unwrap();
        fs::write(legacy.join("tools.json"), "{\"version\":1}").unwrap();
        fs::write(legacy.join("agent-session-state.json"), "{\"stale\":true}").unwrap();
        fs::write(legacy.join("shell-integration/init.zsh"), "# old").unwrap();

        fs::create_dir_all(target.join("lease-bin")).unwrap();
        fs::write(target.join("lease-bin/marker"), "keep-me").unwrap();
        #[cfg(unix)]
        {
            let hook = root.path().join("waylode-hook");
            fs::write(&hook, "hook").unwrap();
            std::os::unix::fs::symlink(&hook, target.join("lease-bin/cargo")).unwrap();
        }

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert!(matches!(outcome, ProfileMigrationOutcome::Copied { .. }));
        assert!(target.join("tools.json").is_file());
        assert!(!target.join("agent-session-state.json").exists());
        assert!(!target.join("shell-integration").exists());
        assert_eq!(
            fs::read_to_string(target.join("lease-bin/marker")).unwrap(),
            "keep-me"
        );
        #[cfg(unix)]
        {
            let link_meta = fs::symlink_metadata(target.join("lease-bin/cargo")).unwrap();
            assert!(link_meta.file_type().is_symlink());
            assert_eq!(
                fs::read_link(target.join("lease-bin/cargo")).unwrap(),
                root.path().join("waylode-hook")
            );
        }
    }

    #[test]
    fn profile_migration_recovers_unrecovered_wal_and_falls_back_on_corrupt_backup_sqlite() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("GitPulse");
        let target = root.path().join("Waylode");
        fs::create_dir_all(&legacy).unwrap();

        // Create a WAL DB with uncheckpointed data, then remove `-shm` (and set
        // file read-only on Unix or simulate crash state) so read-only VACUUM INTO
        // cannot build the WAL index without staging a writable copy.
        let src_db = legacy.join("task-sidecar.sqlite");
        {
            let conn = rusqlite::Connection::open(&src_db).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            conn.execute(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO items (id, title) VALUES (1, 'recovered-from-wal')",
                [],
            )
            .unwrap();
            // Simulate a crash by copying the raw db + -wal while the connection is
            // still open (so WAL is not checkpointed on close) and dropping `-shm`.
            let crash_db = legacy.join("crash.sqlite");
            fs::copy(&src_db, &crash_db).unwrap();
            fs::copy(
                sqlite_sidecar_path(&src_db, "-wal"),
                sqlite_sidecar_path(&crash_db, "-wal"),
            )
            .unwrap();
            drop(conn);
            let _ = fs::remove_file(&src_db);
            let _ = fs::remove_file(sqlite_sidecar_path(&src_db, "-wal"));
            let _ = fs::remove_file(sqlite_sidecar_path(&src_db, "-shm"));
            fs::rename(&crash_db, &src_db).unwrap();
            fs::rename(
                sqlite_sidecar_path(&crash_db, "-wal"),
                sqlite_sidecar_path(&src_db, "-wal"),
            )
            .unwrap();
        }
        assert!(sqlite_sidecar_path(&src_db, "-wal").is_file());
        assert!(!sqlite_sidecar_path(&src_db, "-shm").exists());

        // Add a corrupt `.pre-upgrade-` SQLite backup with valid SQLite magic header
        // and truncated/garbage payload — must warn and fall back to raw copy, not abort.
        let corrupt_backup = legacy.join("task-sidecar.sqlite.pre-upgrade-v1.sqlite");
        let mut corrupt_bytes = b"SQLite format 3\0".to_vec();
        corrupt_bytes.extend_from_slice(&[0xFF; 512]);
        fs::write(&corrupt_backup, &corrupt_bytes).unwrap();

        let outcome = migrate_profile_in(&legacy, &target).unwrap();
        assert!(matches!(outcome, ProfileMigrationOutcome::Copied { .. }));

        // Legacy directory was NOT mutated (still has no `-shm` created).
        assert!(!sqlite_sidecar_path(&src_db, "-shm").exists());
        // Migrated primary DB recovered the WAL row cleanly without sidecars.
        let dst_conn = rusqlite::Connection::open(target.join("task-sidecar.sqlite")).unwrap();
        let title: String = dst_conn
            .query_row("SELECT title FROM items WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(title, "recovered-from-wal");
        assert!(!target.join("task-sidecar.sqlite-wal").exists());
        assert!(!target.join("task-sidecar.sqlite-shm").exists());
        // Corrupt backup was preserved via raw copy without aborting migration.
        assert_eq!(
            fs::read(target.join("task-sidecar.sqlite.pre-upgrade-v1.sqlite")).unwrap(),
            corrupt_bytes
        );
    }

    #[test]
    fn host_load_sessions_defaults_admit_100_branch_fleets() {
        let caps = HostLoadSessions::default();
        assert_eq!(
            (caps.warn_at, caps.refuse_at, caps.elevated_refuse_above),
            (96, 128, 48)
        );
    }

    #[test]
    fn fleet_limits_defaults_overrides_and_clamping() {
        let defaults = FleetLimits::default();
        assert_eq!(defaults.max_active_lanes, 128);
        assert_eq!(defaults.max_campaign_concurrency, 128);
        assert_eq!(defaults.max_collision_scans, 128);
        assert_eq!(defaults.max_snapshot_worktrees, 128);
        assert_eq!(defaults.max_merge_worktrees, 128);
        assert_eq!(defaults.max_dirty_scans, 128);
        assert_eq!(defaults.max_stale_worktree_scans, 128);
        assert_eq!(defaults.max_odb_radar_pairs, 512);
        assert_eq!(defaults.max_merge_pairs, 128 * 127 / 2);
        assert!(defaults.is_default());
        assert_eq!(defaults.to_stored(), serde_json::json!({}));

        // Valid overrides, clamping out-of-range integers, and ignoring bad types.
        let parsed = FleetLimits::from_stored(serde_json::json!({
            "max_active_lanes": 64,
            "max_campaign_concurrency": 0,
            "max_collision_scans": 9999,
            "max_snapshot_worktrees": "not-a-number",
            "max_merge_worktrees": 200,
            "max_dirty_scans": -5,
            "max_stale_worktree_scans": 777,
            "max_odb_radar_pairs": 256,
            "max_merge_pairs": 100000
        }));
        assert_eq!(parsed.max_active_lanes, 64);
        assert_eq!(parsed.max_campaign_concurrency, FLEET_LIMIT_MIN);
        assert_eq!(parsed.max_collision_scans, FLEET_WORKTREE_CAP_MAX);
        assert_eq!(parsed.max_snapshot_worktrees, 128);
        assert_eq!(parsed.max_merge_worktrees, 200);
        assert_eq!(parsed.max_dirty_scans, 128);
        assert_eq!(parsed.max_stale_worktree_scans, FLEET_WORKTREE_CAP_MAX);
        assert_eq!(parsed.max_odb_radar_pairs, 256);
        assert_eq!(parsed.max_merge_pairs, FLEET_MERGE_PAIR_CAP_MAX);
        assert_eq!(
            FleetLimits::from_stored(serde_json::json!({ "max_stale_worktree_scans": 0 }))
                .max_stale_worktree_scans,
            FLEET_LIMIT_MIN
        );

        // Non-object falls back to defaults.
        assert_eq!(
            FleetLimits::from_stored(serde_json::json!("bad")),
            FleetLimits::default()
        );

        // Round-trip through ToolConfig JSON only writes overridden fields.
        let cfg = parse_config(
            r#"{"version": 1, "fleet_limits": {"max_active_lanes": 96, "max_merge_pairs": 512}}"#,
        )
        .expect("parse_config");
        assert_eq!(cfg.fleet_limits.max_active_lanes, 96);
        assert_eq!(cfg.fleet_limits.max_merge_pairs, 512);
        assert_eq!(cfg.fleet_limits.max_dirty_scans, 128);
        let serialized = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            serialized.get("fleet_limits"),
            Some(&serde_json::json!({
                "max_active_lanes": 96,
                "max_merge_pairs": 512
            }))
        );
    }

    #[test]
    fn nested_config_structs_round_trip_unknown_keys_and_keep_strict_validation() {
        // A repository is kept by its absolute path, and a Windows one names its drive.
        let repo = if cfg!(windows) {
            "C:/tmp/repo-a"
        } else {
            "/tmp/repo-a"
        };
        // 1. Direct round-trip of AgentDefaults + ModelChoice + CustomLauncherProfile with unknown keys.
        let ad: AgentDefaults = serde_json::from_value(serde_json::json!({
            "permission": { "claude": "plan" },
            "models": {
                "claude": { "model": "opus", "future_model_flag": true }
            },
            "future_agent_defaults_key": "keep-me"
        }))
        .expect("AgentDefaults should accept unknown keys");
        let ad_val = serde_json::to_value(&ad).unwrap();
        assert_eq!(ad_val["permission"]["claude"], "plan");
        assert_eq!(ad_val["future_agent_defaults_key"], "keep-me");
        assert_eq!(ad_val["models"]["claude"]["model"], "opus");
        assert_eq!(ad_val["models"]["claude"]["future_model_flag"], true);

        let launcher: CustomLauncherProfile = serde_json::from_value(serde_json::json!({
            "id": "my-cli",
            "label": "My CLI",
            "binary": "my-cli",
            "future_launcher_key": 42
        }))
        .expect("CustomLauncherProfile should accept unknown keys");
        let validated_launcher = launcher.validated().expect("valid launcher");
        let launcher_val = serde_json::to_value(&validated_launcher).unwrap();
        assert_eq!(launcher_val["future_launcher_key"], 42);

        // Strict validation of known fields still fails cleanly.
        assert!(CustomLauncherProfile {
            id: "claude".into(),
            label: "Bad".into(),
            binary: "claude".into(),
            args: vec![],
            env: std::collections::BTreeMap::new(),
            mode: CustomLauncherMode::Terminal,
            ready_pattern: None,
            extra: serde_json::Map::new(),
        }
        .validated()
        .is_err());

        // 2. Full tools.json round-trip across all persisted nested structs.
        let raw_tools = serde_json::json!({
            "version": 1,
            "agent_defaults": {
                "permission": { "claude": "plan" },
                "future_agent_perm": "v2"
            },
            "agent_launch": {
                "models": {
                    "claude": { "model": "sonnet", "future_model_opt": "fast" }
                }
            },
            "session_alerts": {
                "enabled": false,
                "sound": true,
                "shell_bell": false,
                "configure_agents": true,
                "hook_bridge": true,
                "future_alert_channel": "slack"
            },
            "lappi": {
                "ask_on_ambiguous_commit_type": true,
                "future_lappi_opt": 7
            },
            "commit_trailers": {
                "assisted_by": true,
                "future_trailer_style": "compact"
            },
            "ci_watch": {
                "mavi_branches": true,
                "future_ci_watch": "all"
            },
            "host_load": {
                "enabled": false,
                "govern_launches": true,
                "future_load_knob": "adaptive"
            },
            "turn_checkpoints": {
                "enabled": true,
                "future_checkpoint_mode": "delta"
            },
            "review_gate": {
                "default_on": true,
                "future_gate_policy": "strict"
            },
            "verify_status": {
                "repositories": [repo],
                "future_verify_badge": true
            },
            "manvi_steward": {
                "enabled": false,
                "interval_secs": 300,
                "repositories": {
                    repo: {
                        "enabled": true,
                        "future_repo_steward": "quiet"
                    }
                },
                "future_steward_flag": "beta"
            },
            "custom_launchers": [{
                "id": "opencode",
                "label": "OpenCode",
                "binary": "opencode",
                "future_launcher_meta": "keep"
            }]
        });

        let cfg = parse_config(&raw_tools.to_string()).expect("parse_config");
        assert!(!cfg.review_gate.unreadable);
        let round_tripped = serde_json::to_value(&cfg).unwrap();

        assert_eq!(
            round_tripped["agent_defaults"]["permission"]["claude"],
            "plan"
        );
        assert_eq!(round_tripped["agent_defaults"]["future_agent_perm"], "v2");
        assert_eq!(
            round_tripped["agent_launch"]["models"]["claude"]["model"],
            "sonnet"
        );
        assert_eq!(
            round_tripped["agent_launch"]["models"]["claude"]["future_model_opt"],
            "fast"
        );
        assert_eq!(round_tripped["session_alerts"]["enabled"], false);
        assert_eq!(round_tripped["session_alerts"]["sound"], true);
        assert_eq!(
            round_tripped["session_alerts"]["future_alert_channel"],
            "slack"
        );
        assert_eq!(round_tripped["lappi"]["ask_on_ambiguous_commit_type"], true);
        assert_eq!(round_tripped["lappi"]["future_lappi_opt"], 7);
        assert_eq!(round_tripped["commit_trailers"]["assisted_by"], true);
        assert_eq!(
            round_tripped["commit_trailers"]["future_trailer_style"],
            "compact"
        );
        assert_eq!(round_tripped["ci_watch"]["mavi_branches"], true);
        assert_eq!(round_tripped["ci_watch"]["future_ci_watch"], "all");
        assert_eq!(round_tripped["host_load"]["enabled"], false);
        assert_eq!(round_tripped["host_load"]["future_load_knob"], "adaptive");
        assert_eq!(round_tripped["turn_checkpoints"]["enabled"], true);
        assert_eq!(
            round_tripped["turn_checkpoints"]["future_checkpoint_mode"],
            "delta"
        );
        assert_eq!(round_tripped["review_gate"]["default_on"], true);
        assert_eq!(round_tripped["review_gate"]["future_gate_policy"], "strict");
        assert_eq!(round_tripped["verify_status"]["repositories"][0], repo);
        assert_eq!(round_tripped["verify_status"]["future_verify_badge"], true);
        assert_eq!(round_tripped["manvi_steward"]["enabled"], false);
        assert_eq!(
            round_tripped["manvi_steward"]["future_steward_flag"],
            "beta"
        );
        assert_eq!(
            round_tripped["manvi_steward"]["repositories"][repo]["future_repo_steward"],
            "quiet"
        );
        assert_eq!(
            round_tripped["custom_launchers"][0]["future_launcher_meta"],
            "keep"
        );

        // Strict validation on SessionAlertSettings known fields still rejects invalid quiet hours.
        let bad_alerts = SessionAlertSettings {
            quiet_start: Some(1500),
            quiet_end: Some(100),
            ..SessionAlertSettings::default()
        };
        assert!(bad_alerts.validate().is_err());
    }

    #[test]
    fn land_queue_settings_default_lenient_clamped_and_round_trip() {
        // Default posture keeps speculative_train_enabled = false and
        // speculative_lookahead = false, omitting the default block when serializing tools.json.
        let def = ToolConfig::default();
        assert!(!def.land_queue.speculative_train_enabled);
        assert_eq!(
            def.land_queue.speculative_train_depth,
            crate::engine::land_queue::DEFAULT_SPECULATIVE_TRAIN_DEPTH
        );
        assert!(!def.land_queue.speculative_lookahead);
        assert!(def.land_queue.is_default());
        let serialized_def = serde_json::to_value(&def).unwrap();
        assert!(serialized_def.get("land_queue").is_none());

        // Malformed land_queue block fails closed without breaking sibling settings.
        let malformed_block = r#"{
            "version": 1,
            "devmap": { "binary": "/usr/local/bin/devmap" },
            "onboarding": { "skipped_tools": [], "dismissed": true },
            "land_queue": "not-an-object"
        }"#;
        let parsed: ToolConfig = serde_json::from_str(malformed_block).unwrap();
        assert_eq!(
            parsed.devmap.binary.as_deref(),
            Some("/usr/local/bin/devmap")
        );
        assert!(parsed.onboarding.dismissed);
        assert!(!parsed.land_queue.speculative_train_enabled);
        assert_eq!(
            parsed.land_queue.speculative_train_depth,
            crate::engine::land_queue::DEFAULT_SPECULATIVE_TRAIN_DEPTH
        );
        assert!(!parsed.land_queue.speculative_lookahead);

        // Individual invalid fields degrade to safe defaults and out-of-range
        // depths clamp into 1..=MAX_SPECULATIVE_TRAIN_DEPTH while preserving unknown keys.
        let mixed = r#"{
            "version": 1,
            "land_queue": {
                "speculative_train_enabled": "yes",
                "speculative_train_depth": 99,
                "speculative_lookahead": true,
                "future_knob": "keep-me"
            }
        }"#;
        let parsed_mixed: ToolConfig = serde_json::from_str(mixed).unwrap();
        assert!(!parsed_mixed.land_queue.speculative_train_enabled);
        assert_eq!(
            parsed_mixed.land_queue.speculative_train_depth,
            crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH
        );
        assert!(parsed_mixed.land_queue.speculative_lookahead);
        assert_eq!(
            parsed_mixed.land_queue.extra.get("future_knob"),
            Some(&serde_json::json!("keep-me"))
        );

        let zero_depth = r#"{
            "version": 1,
            "land_queue": {
                "speculative_train_enabled": true,
                "speculative_train_depth": 0
            }
        }"#;
        let parsed_zero: ToolConfig = serde_json::from_str(zero_depth).unwrap();
        assert!(parsed_zero.land_queue.speculative_train_enabled);
        assert_eq!(parsed_zero.land_queue.speculative_train_depth, 1);

        // Saving via save_confirmed sanitizes out-of-range depth and exposes it via view() and land_queue().
        with_temp_config(|_| {
            let mut next = ToolConfig::default();
            next.land_queue.speculative_train_enabled = true;
            next.land_queue.speculative_train_depth = 42;
            next.land_queue.speculative_lookahead = true;
            save_confirmed(&next, &|_, _| true).expect("save_confirmed");
            let loaded_view = view().expect("view");
            assert!(loaded_view.config.land_queue.speculative_train_enabled);
            assert_eq!(
                loaded_view.config.land_queue.speculative_train_depth,
                crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH
            );
            assert!(loaded_view.config.land_queue.speculative_lookahead);
            let live = land_queue();
            assert!(live.speculative_train_enabled);
            assert_eq!(
                live.speculative_train_depth,
                crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH
            );
            assert!(live.speculative_lookahead);
        });
    }

    #[test]
    fn mcp_import_binary_validation_and_unknown_round_trip() {
        for bad in [
            "",
            "-rf",
            "npx; rm -rf /",
            "node | sh",
            "../../bin/sh",
            "node\n--eval",
        ] {
            assert!(
                validate_custom_launcher_binary(bad).is_err(),
                "expected binary {bad:?} to be rejected"
            );
        }
        assert_eq!(
            validate_custom_launcher_binary("  waylode-mcp  ").unwrap(),
            "waylode-mcp"
        );

        with_temp_config(|_| {
            let payload = serde_json::json!([
                {
                    "name": "waylode",
                    "command": "waylode-mcp",
                    "args": ["--stdio"],
                    "source": "cursor"
                }
            ]);
            update(|cfg| {
                cfg.unknown
                    .insert("imported_mcp_servers".to_string(), payload.clone());
                Ok(())
            })
            .expect("atomic update");
            invalidate_cache();
            let loaded = load().expect("reload tools.json");
            assert_eq!(loaded.unknown.get("imported_mcp_servers"), Some(&payload));
        });
    }
}

#[cfg(test)]
#[path = "tool_config_enterprise_policy_tests.rs"]
mod enterprise_policy_tests;

#[cfg(test)]
#[path = "tool_config_turn_checkpoint_tests.rs"]
mod turn_checkpoint_tests;

#[cfg(test)]
mod compiler_cache_switch_tests {
    use super::compiler_cache_enabled_at;

    #[test]
    fn the_wrapper_reads_the_switch_from_the_settings_file_it_is_given() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("tools.json");
        assert!(compiler_cache_enabled_at(&file), "no file is the default");
        for (text, on) in [
            (r#"{"version":1}"#, true),
            (r#"{"version":1,"compiler_cache_off":true}"#, false),
            (r#"{"version":1,"compiler_cache_off":"yes"}"#, false),
            ("not settings", false),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(compiler_cache_enabled_at(&file), on, "{text}");
        }
    }
}
