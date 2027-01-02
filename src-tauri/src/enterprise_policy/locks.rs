// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Settings an administrator locks with `locked_tool_config` in `policy.json`.
//!
//! The lockable settings are the closed table [`LOCKABLE`], not "any key of
//! `tools.json`": a setting is listed only when every reader of it goes through
//! `tool_config`, so that a lock really holds. Everything else a policy names is
//! reported as a problem ([`ActiveLocks::problems`]) and never claimed as locked.
//! It is still laid over `tools.json` ([`ActiveLocks::overlay`]), which holds
//! as far as nothing else overrides that setting.
//!
//! A policy that was refused, or a value a setting cannot have, leaves open what
//! was meant to be locked, so it fails closed ([`ActiveLocks::blocked`]).
//!
//! Locks apply to the typed config after `tools.json` was parsed, so a user's
//! malformed neighbour key cannot discard one, and they are taken out again
//! before a save, so the person's own value is still there when a lock is lifted.

use super::{
    load_enterprise_policy, managed_policy_stamp, EnterprisePolicy, PolicyLoadOutcome, PolicyStamp,
};
use crate::engine::land_queue::PostLandRestackMode;
use crate::tool_config::{
    is_known_feature, validate_feature_ids, FeatureSettings, ReviewGateSettings,
    SharedCheckoutGuardMode, ToolConfig, PINNED_FEATURES,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The one lock that adds to the person's choice instead of replacing it.
const FEATURES: &str = "features.disabled";
const RESTACK: &str = "land_queue.post_land_restack";

/// One setting `locked_tool_config` can lock.
pub struct Lockable {
    /// `<block>.<key>`, or the key itself for a top-level setting.
    pub path: &'static str,
    /// What the setting is, for the person reading why it cannot be changed.
    pub label: &'static str,
    validate: fn(&Value) -> Result<(), String>,
    /// Puts a validated value in force.
    apply: fn(&mut ToolConfig, &Value),
    /// Whether `next` leaves this setting as `current` has it.
    unchanged: fn(&ToolConfig, &ToolConfig) -> bool,
    /// Puts what the person's own file says back into a config about to be saved.
    restore: fn(&mut ToolConfig, &ToolConfig, &Value),
    /// Hardens the setting when the policy cannot be applied, never looser than
    /// the person's own choice (`own`).
    when_unknown: fn(&mut ToolConfig, &ToolConfig),
}

impl Lockable {
    /// The values a policy can lock this to; none for the list of features,
    /// which is not a choice of one.
    pub fn choices(&self) -> Vec<Value> {
        [
            Value::Bool(true),
            Value::Bool(false),
            "off".into(),
            "ask".into(),
            "suggest".into(),
            "enforce".into(),
        ]
        .into_iter()
        .filter(|value| (self.validate)(value).is_ok())
        .collect()
    }

    /// Whether `value` is one the setting can have, though a policy may not lock
    /// it to that: `true` where only "off" holds, or automatic restacking.
    fn fits(&self, value: &Value) -> bool {
        if self.path == RESTACK {
            return typed::<PostLandRestackMode>(value).is_ok();
        }
        value.is_boolean() && self.choices().iter().any(Value::is_boolean)
    }
}

fn typed<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    T::deserialize(value).map_err(|e| e.to_string())
}

fn is_bool(value: &Value) -> Result<(), String> {
    typed::<bool>(value)
        .map(drop)
        .map_err(|_| "expected true or false".into())
}

/// A switch an environment variable can also turn off, so only "off" holds.
fn is_off(value: &Value) -> Result<(), String> {
    match typed::<bool>(value) {
        Ok(false) => Ok(()),
        Ok(true) => {
            Err("can only be locked to false: an environment variable can still turn it off".into())
        }
        Err(_) => Err("expected false".into()),
    }
}

/// A switch that sends code to a model. Whether to send it is the person's
/// choice: a policy can forbid it but never make it.
fn is_sending_off(value: &Value) -> Result<(), String> {
    match typed::<bool>(value) {
        Ok(false) => Ok(()),
        Ok(true) => Err(
            "can only be locked to false: a policy cannot choose to send a person's code to a model"
                .into(),
        ),
        Err(_) => Err("expected false".into()),
    }
}

fn is_guard_mode(value: &Value) -> Result<(), String> {
    typed::<SharedCheckoutGuardMode>(value)
        .map(drop)
        .map_err(|_| "expected \"off\", \"ask\" or \"enforce\"".into())
}

/// Automatic restacking rewrites the person's branches, so it stays their own
/// choice: a policy can hold it down but never turn it on.
fn is_restack_ceiling(value: &Value) -> Result<(), String> {
    match typed::<PostLandRestackMode>(value) {
        Ok(PostLandRestackMode::Off | PostLandRestackMode::Suggest) => Ok(()),
        Ok(PostLandRestackMode::Auto) => {
            Err("a policy cannot turn automatic restacking on; use \"off\" or \"suggest\"".into())
        }
        Err(_) => Err("expected \"off\" or \"suggest\"".into()),
    }
}

/// Settling conflicts by rule commits text nobody has read, so it stays the
/// person's own choice: a policy can forbid it but never make it.
fn is_settling_off(value: &Value) -> Result<(), String> {
    match typed::<bool>(value) {
        Ok(false) => Ok(()),
        Ok(true) => Err(
            "can only be locked to false: a policy cannot turn settling conflicts by rule on"
                .into(),
        ),
        Err(_) => Err("expected false".into()),
    }
}

fn is_feature_list(value: &Value) -> Result<(), String> {
    let ids: Vec<String> = typed(value).map_err(|_| "expected a list of feature ids")?;
    validate_feature_ids(&ids)
}

fn stricter_guard_mode(own: SharedCheckoutGuardMode) -> SharedCheckoutGuardMode {
    match own {
        SharedCheckoutGuardMode::Enforce => SharedCheckoutGuardMode::Enforce,
        SharedCheckoutGuardMode::Off | SharedCheckoutGuardMode::Ask => SharedCheckoutGuardMode::Ask,
    }
}

/// A setting that is one plain field: locked to exactly the policy's value.
macro_rules! field {
    ($path:literal, $label:literal, $validate:ident, $($field:ident).+, $when_unknown:expr) => {
        Lockable {
            path: $path,
            label: $label,
            validate: $validate,
            apply: |cfg, value| {
                if let Ok(value) = typed(value) {
                    cfg.$($field).+ = value;
                }
            },
            unchanged: |current, next| current.$($field).+ == next.$($field).+,
            restore: |next, own, _| next.$($field).+ = own.$($field).+,
            when_unknown: $when_unknown,
        }
    };
}

fn locked_ids(value: &Value) -> Vec<String> {
    typed(value).unwrap_or_default()
}

/// Every setting a policy can lock.
pub static LOCKABLE: &[Lockable] = &[
    field!(
        "mcp.devmap",
        "MCP DevMap tools",
        is_off,
        mcp.devmap,
        |cfg, own| cfg.mcp.devmap &= own.mcp.devmap
    ),
    field!(
        "mcp.tasks",
        "MCP task tools",
        is_bool,
        mcp.tasks,
        |cfg, own| cfg.mcp.tasks &= own.mcp.tasks
    ),
    field!(
        "mcp.terminal",
        "MCP terminal tools",
        is_bool,
        mcp.terminal,
        |cfg, own| cfg.mcp.terminal &= own.mcp.terminal
    ),
    field!(
        "mcp.worktrees",
        "MCP worktree tools",
        is_bool,
        mcp.worktrees,
        |cfg, own| cfg.mcp.worktrees &= own.mcp.worktrees
    ),
    field!(
        "mcp.insights",
        "MCP insights tools",
        is_bool,
        mcp.insights,
        |cfg, own| cfg.mcp.insights &= own.mcp.insights
    ),
    field!(
        "mcp.browser",
        "MCP browser tools",
        is_bool,
        mcp.browser,
        |cfg, own| cfg.mcp.browser &= own.mcp.browser
    ),
    field!(
        "mcp.awake",
        "MCP Keep Awake tool",
        is_bool,
        mcp.awake,
        |cfg, _| cfg.mcp.awake = false
    ),
    field!(
        "mcp.delegation",
        "Agents starting other threads",
        is_off,
        mcp.delegation,
        |cfg, _| cfg.mcp.delegation = false
    ),
    // A floor, not an exact list: the person can turn more features off.
    Lockable {
        path: FEATURES,
        label: "Features turned off",
        validate: is_feature_list,
        apply: |cfg, value| {
            if cfg.features.unreadable {
                cfg.features = FeatureSettings::default();
            }
            for id in locked_ids(value) {
                if !cfg.features.disabled.contains(&id) {
                    cfg.features.disabled.push(id);
                }
            }
        },
        // Compared for a policy that could not be verified; a verified one asks
        // `ActiveLocks::refused`, which allows additions.
        unchanged: |current, next| current.features.disabled == next.features.disabled,
        restore: |next, own, value| {
            if own.features.unreadable {
                next.features = own.features.clone();
                return;
            }
            let locked = locked_ids(value);
            next.features
                .disabled
                .retain(|id| !locked.contains(id) || own.features.disabled.contains(id));
        },
        when_unknown: |cfg, own| cfg.features = own.features.clone(),
    },
    // Repository overrides would undo the lock, so none is in force under it.
    Lockable {
        path: "review_gate.default_on",
        label: "Review before merging agent work",
        validate: is_bool,
        apply: |cfg, value| {
            cfg.review_gate = ReviewGateSettings {
                default_on: value.as_bool().unwrap_or(true),
                ..ReviewGateSettings::default()
            };
        },
        unchanged: |current, next| {
            current.review_gate.default_on == next.review_gate.default_on
                && current.review_gate.repositories == next.review_gate.repositories
        },
        restore: |next, own, _| next.review_gate = own.review_gate.clone(),
        when_unknown: |cfg, own| cfg.review_gate = own.review_gate.clone(),
    },
    field!(
        "browser.local_only",
        "Browser sessions limited to this machine",
        is_bool,
        browser.local_only,
        |cfg, _| cfg.browser.local_only = true
    ),
    field!(
        "shared_checkout_guard",
        "Same-file guard in a shared checkout",
        is_guard_mode,
        shared_checkout_guard,
        |cfg, own| cfg.shared_checkout_guard = stricter_guard_mode(own.shared_checkout_guard)
    ),
    field!(
        "cross_worktree_claim_guard",
        "Same-file guard across worktrees",
        is_guard_mode,
        cross_worktree_claim_guard,
        |cfg, own| {
            cfg.cross_worktree_claim_guard = stricter_guard_mode(own.cross_worktree_claim_guard);
        }
    ),
    field!(
        "cursor_command_gate",
        "Command check in Cursor",
        is_bool,
        cursor_command_gate,
        |cfg, _| cfg.cursor_command_gate = true
    ),
    field!(
        "launch_guard",
        "Checks of races, campaigns and Codex threads against other agents' work",
        is_bool,
        launch_guard,
        |cfg, _| cfg.launch_guard = true
    ),
    field!(
        "manvi_pr_review",
        "Pull request reviews by Manvi",
        is_sending_off,
        manvi_pr_review,
        |cfg, _| cfg.manvi_pr_review = false
    ),
    // The file has one entry for each repository it is on in, so `false` in a
    // policy is "in none".
    Lockable {
        path: "ai_review_ended_runs",
        label: "Automatic AI review of finished agent runs",
        validate: is_sending_off,
        apply: |cfg, _| cfg.ai_review_ended_runs.clear(),
        unchanged: |current, next| current.ai_review_ended_runs == next.ai_review_ended_runs,
        restore: |next, own, _| next.ai_review_ended_runs = own.ai_review_ended_runs.clone(),
        when_unknown: |cfg, _| cfg.ai_review_ended_runs.clear(),
    },
    Lockable {
        path: "agent_starts.hold_to_caller",
        label: "Agents held to the permissions of the agent that starts them",
        validate: is_bool,
        apply: |cfg, value| {
            let mut starts = cfg.agent_starts.readable();
            starts.hold_to_caller = value.as_bool().unwrap_or(true);
            cfg.agent_starts = starts;
        },
        unchanged: |current, next| {
            current.agent_starts.holds_to_caller() == next.agent_starts.holds_to_caller()
        },
        restore: |next, own, _| {
            if own.agent_starts.unreadable {
                next.agent_starts = own.agent_starts.clone();
            } else {
                next.agent_starts.hold_to_caller = own.agent_starts.hold_to_caller;
            }
        },
        when_unknown: |cfg, own| {
            let limits = cfg.agent_starts.is_limited();
            let mut starts = own.agent_starts.readable();
            starts.hold_to_caller = true;
            starts.limits |= limits;
            cfg.agent_starts = starts;
        },
    },
    Lockable {
        path: "agent_starts.limits",
        label: "Limits on how many agents agents can start",
        validate: is_bool,
        apply: |cfg, value| {
            let mut starts = cfg.agent_starts.readable();
            starts.limits = value.as_bool().unwrap_or(true);
            cfg.agent_starts = starts;
        },
        unchanged: |current, next| {
            current.agent_starts.is_limited() == next.agent_starts.is_limited()
        },
        restore: |next, own, _| {
            if own.agent_starts.unreadable {
                next.agent_starts = own.agent_starts.clone();
            } else {
                next.agent_starts.limits = own.agent_starts.limits;
            }
        },
        when_unknown: |cfg, own| {
            let hold_to_caller = cfg.agent_starts.holds_to_caller();
            let mut starts = own.agent_starts.readable();
            starts.hold_to_caller |= hold_to_caller;
            starts.limits = true;
            cfg.agent_starts = starts;
        },
    },
    field!(
        "commit_trailers.assisted_by",
        "Assisted-by commit trailers",
        is_bool,
        commit_trailers.assisted_by,
        |cfg, _| cfg.commit_trailers.assisted_by = false
    ),
    field!(
        "lappi.ask_on_ambiguous_commit_type",
        "Ask Lappi on ambiguous commit types",
        is_bool,
        lappi.ask_on_ambiguous_commit_type,
        |cfg, _| cfg.lappi.ask_on_ambiguous_commit_type = false
    ),
    field!(
        "lappi.ask_on_pr_triage",
        "Ask Lappi on PR triage",
        is_bool,
        lappi.ask_on_pr_triage,
        |cfg, _| cfg.lappi.ask_on_pr_triage = false
    ),
    field!(
        "lappi.record_caller_data",
        "Record Lappi caller data",
        is_off,
        lappi.record_caller_data,
        |cfg, _| cfg.lappi.record_caller_data = false
    ),
    field!(
        "turn_checkpoints.enabled",
        "Turn checkpoints",
        is_bool,
        turn_checkpoints.enabled,
        |cfg, own| cfg.turn_checkpoints = own.turn_checkpoints.clone()
    ),
    field!(
        "land_queue.post_land_restack",
        "Restacking after a landing",
        is_restack_ceiling,
        land_queue.post_land_restack,
        |cfg, own| {
            cfg.land_queue.post_land_restack =
                PostLandRestackMode::Suggest.min(own.land_queue.post_land_restack);
        }
    ),
    field!(
        "land_queue.auto_resolve_conflicts",
        "Settling conflicts by rule",
        is_settling_off,
        land_queue.auto_resolve_conflicts,
        |cfg, _| cfg.land_queue.auto_resolve_conflicts = false
    ),
];

/// A setting in force because the policy says so.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockedSetting {
    pub path: String,
    pub label: String,
    /// The locked value: a string as it is, anything else as JSON text.
    pub value: String,
}

#[derive(Default)]
enum Source {
    #[default]
    None,
    Policy(PathBuf),
    /// The locked settings are unknown, so none of the lockable ones may be
    /// changed until the file is fixed.
    Rejected {
        path: PathBuf,
        reason: String,
    },
}

/// What the policy locks right now.
#[derive(Default)]
pub struct ActiveLocks {
    source: Source,
    locks: Vec<(&'static Lockable, Value)>,
    /// Entries of the policy that are not in force, each with the reason.
    pub problems: Vec<String>,
    /// Entries outside [`LOCKABLE`], in the shape of `tools.json`.
    overlay: Map<String, Value>,
    /// The first entry whose value its setting cannot have.
    unfit: Option<String>,
}

impl ActiveLocks {
    pub fn from_outcome(outcome: &PolicyLoadOutcome) -> Self {
        match outcome {
            PolicyLoadOutcome::Absent => Self::default(),
            PolicyLoadOutcome::Rejected { path, reason } => Self {
                source: Source::Rejected {
                    path: path.clone(),
                    reason: reason.clone(),
                },
                ..Self::default()
            },
            PolicyLoadOutcome::Loaded { policy, path } => {
                let Parsed {
                    locks,
                    problems,
                    overlay,
                    unfit,
                } = Parsed::of(policy);
                Self {
                    source: Source::Policy(path.clone()),
                    locks,
                    problems,
                    overlay,
                    unfit,
                }
            }
        }
    }

    pub fn settings(&self) -> Vec<LockedSetting> {
        self.locks
            .iter()
            .map(|(lockable, value)| LockedSetting {
                path: lockable.path.into(),
                label: lockable.label.into(),
                value: value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            })
            .collect()
    }

    /// Whether the policy decides the setting at `path`.
    pub fn is_locked(&self, path: &str) -> bool {
        self.locks.iter().any(|(lockable, _)| lockable.path == path)
    }

    /// What the policy says about settings outside [`LOCKABLE`].
    pub(crate) fn overlay(&self) -> &Map<String, Value> {
        &self.overlay
    }

    /// Why the settings the policy locks are not known, when it was refused.
    pub(crate) fn rejected(&self) -> Option<String> {
        match &self.source {
            Source::Rejected { path, reason } => Some(format!(
                "the enterprise policy {} was refused, so the settings it locks are not known: {reason}",
                path.display()
            )),
            Source::None | Source::Policy(_) => None,
        }
    }

    /// Why the settings cannot be read under this policy: it was refused, or it
    /// locks a setting to a value that setting cannot have.
    pub(crate) fn blocked(&self) -> Option<String> {
        self.rejected().or_else(|| {
            self.unfit
                .as_ref()
                .map(|problem| format!("the enterprise policy cannot be applied: {problem}"))
        })
    }

    /// Puts every lock in force on a config read from the person's file.
    pub(crate) fn apply(&self, cfg: &mut ToolConfig) {
        for (lockable, value) in &self.locks {
            (lockable.apply)(cfg, value);
        }
    }

    /// Hardens every lockable setting to its fail-closed fallback (never looser
    /// than `own`) and then puts any valid locks that could be read in force.
    pub(crate) fn apply_unknown(&self, cfg: &mut ToolConfig, own: &ToolConfig) {
        for lockable in LOCKABLE {
            (lockable.when_unknown)(cfg, own);
        }
        self.apply(cfg);
    }

    /// Why an edit from `current` (the config in force) to `next` is refused.
    pub(crate) fn refused(
        &self,
        own: &ToolConfig,
        current: &ToolConfig,
        next: &ToolConfig,
    ) -> Option<String> {
        if let Source::Rejected { path, reason } = &self.source {
            let lockable = LOCKABLE.iter().find(|l| !(l.unchanged)(current, next))?;
            return Some(format!(
                "\"{}\" cannot be changed: the organization policy at {} could not be verified ({reason}). Ask your administrator to fix it.",
                lockable.label,
                path.display()
            ));
        }
        for (lockable, value) in &self.locks {
            let kept = if lockable.path == FEATURES {
                if own.features.unreadable && current.features != next.features {
                    return Some(
                        "the features block in tools.json could not be read; fix or remove it first"
                            .into(),
                    );
                }
                locked_ids(value)
                    .iter()
                    .all(|id| next.features.disabled.contains(id))
            } else {
                (lockable.unchanged)(current, next)
            };
            if !kept {
                return Some(self.managed_message(lockable));
            }
        }
        None
    }

    fn managed_message(&self, lockable: &Lockable) -> String {
        let place = match &self.source {
            Source::Policy(path) => format!(" ({})", path.display()),
            Source::None | Source::Rejected { .. } => String::new(),
        };
        format!(
            "\"{}\" is managed by your organization{place} and cannot be changed here",
            lockable.label
        )
    }

    /// Takes the locks out of a config about to be written to the person's file.
    pub(crate) fn restore(&self, next: &mut ToolConfig, own: &ToolConfig) {
        for (lockable, value) in &self.locks {
            (lockable.restore)(next, own, value);
        }
    }

    /// Keeps the person's own value of every lockable setting a page did not
    /// change from the `base` it read. That copy holds what a policy enforced at
    /// the time, and the policy may be gone by the save.
    pub(crate) fn keep_unedited(next: &mut ToolConfig, base: &ToolConfig, own: &ToolConfig) {
        for lockable in LOCKABLE {
            if !(lockable.unchanged)(base, next) {
                continue;
            }
            if lockable.path == FEATURES {
                next.features = own.features.clone();
            } else {
                (lockable.restore)(next, own, &Value::Null);
            }
        }
    }

    /// Whether a save has to be compared with the person's file first.
    pub(crate) fn guards_saves(&self) -> bool {
        !self.locks.is_empty() || !self.overlay.is_empty()
    }
}

/// What `locked_tool_config` asks for, sorted by how far each entry holds.
#[derive(Default)]
struct Parsed {
    locks: Vec<(&'static Lockable, Value)>,
    problems: Vec<String>,
    overlay: Map<String, Value>,
    unfit: Option<String>,
}

impl Parsed {
    fn of(policy: &EnterprisePolicy) -> Self {
        let mut parsed = Self::default();
        for (key, value) in policy.locked_tool_config.iter().flatten() {
            // The file's own format number, not a setting.
            if key == "version" {
                continue;
            }
            let is_block = LOCKABLE.iter().any(|l| {
                l.path
                    .strip_prefix(key.as_str())
                    .is_some_and(|r| r.starts_with('.'))
            });
            match value.as_object() {
                Some(block) if is_block => {
                    for (inner, value) in block {
                        if !parsed.take(&format!("{key}.{inner}"), value) {
                            let rest = parsed
                                .overlay
                                .entry(key.clone())
                                .or_insert_with(|| Value::Object(Map::new()));
                            if let Some(rest) = rest.as_object_mut() {
                                rest.insert(inner.clone(), value.clone());
                            }
                        }
                    }
                }
                None if is_block => parsed.unfit(format!(
                    "locked_tool_config: \"{key}\": expected a block of settings"
                )),
                _ => {
                    if !parsed.take(key, value) {
                        parsed.overlay.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        parsed.withhold_consents();
        parsed
    }

    /// An administrator may forbid what needs a person's yes, and may not give
    /// that yes for them.
    fn withhold_consents(&mut self) {
        let mut withheld = Vec::new();
        if withhold(&mut self.overlay, "auto_verify") {
            withheld.push("auto_verify");
        }
        if let Some(Value::Object(steward)) = self.overlay.get_mut("manvi_steward") {
            if withhold(steward, "claude_allowed") {
                withheld.push("manvi_steward.claude_allowed");
            }
        }
        self.problems.extend(withheld.into_iter().map(|path| {
            format!("locked_tool_config: \"{path}\" can only be false: the yes is the person's")
        }));
    }

    /// Takes one entry; `false` when `path` is not in [`LOCKABLE`].
    fn take(&mut self, path: &str, value: &Value) -> bool {
        let Some(lockable) = LOCKABLE.iter().find(|lockable| lockable.path == path) else {
            self.problems.push(format!(
                "locked_tool_config: \"{path}\" is not a setting that can be locked. Its value replaces the one in tools.json, but something else may still override it"
            ));
            return false;
        };
        // Once in its block and once as "block.key".
        if self.locks.iter().any(|(taken, _)| taken.path == path) {
            self.problems.push(format!(
                "locked_tool_config: \"{path}\" is there twice, and only the first is in force"
            ));
            return true;
        }
        let mut value = value.clone();
        if path == FEATURES {
            // One id that is always on does not cost the others their lock.
            if let Ok(ids) = typed::<Vec<String>>(&value) {
                let (pinned, ids): (Vec<_>, Vec<_>) = ids
                    .into_iter()
                    .partition(|id| PINNED_FEATURES.contains(&id.as_str()));
                self.problems.extend(pinned.iter().map(|id| {
                    format!("locked_tool_config: \"{path}\": {id:?} can never be turned off")
                }));
                if ids.is_empty() && !pinned.is_empty() {
                    return true;
                }
                value = ids.into();
            }
        }
        match (lockable.validate)(&value) {
            Ok(()) => {
                if path == FEATURES {
                    self.problems.extend(
                        locked_ids(&value)
                            .iter()
                            .filter(|id| !is_known_feature(id))
                            .map(|id| {
                                format!("locked_tool_config: \"{path}\": {id:?} is not a feature this version knows")
                            }),
                    );
                }
                self.locks.push((lockable, value));
            }
            Err(why) => {
                let problem = format!("locked_tool_config: \"{path}\": {why}");
                if lockable.fits(&value) {
                    self.problems.push(problem);
                } else {
                    self.unfit(problem);
                }
            }
        }
        true
    }

    /// A value the setting cannot have: what it was meant to lock is not known.
    fn unfit(&mut self, problem: String) {
        self.problems.push(format!(
            "{problem}. Until this is fixed, settings are not read and agents do not get the MCP tools that can be switched off"
        ));
        self.unfit.get_or_insert(problem);
    }
}

/// Keeps a yes of `key` from a policy and says whether the entry was wrong. A
/// `true` is taken out; anything else that is not `false` was meant to forbid
/// and counts as `false`.
fn withhold(block: &mut Map<String, Value>, key: &str) -> bool {
    match block.get(key) {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => {
            block.remove(key);
            true
        }
        Some(_) => {
            block.insert(key.to_owned(), Value::Bool(false));
            true
        }
    }
}

/// The enforceable locks of `policy`, and why each other entry is not one.
pub fn locks_of(policy: &EnterprisePolicy) -> (Vec<(&'static Lockable, Value)>, Vec<String>) {
    let parsed = Parsed::of(policy);
    (parsed.locks, parsed.problems)
}

/// How long a read of the policy is reused. Settings are read on hot paths
/// (hooks, MCP calls). A policy file that was added, changed or removed is read at
/// once; a change its stamp does not show, such as its owner, takes this long.
const REUSE_FOR: Duration = Duration::from_secs(5);

/// The locks in force, read again when the file changed or after [`REUSE_FOR`].
#[cfg_attr(test, allow(dead_code))]
fn read_active() -> Arc<ActiveLocks> {
    static READ: Mutex<Option<(Instant, PolicyStamp, Arc<ActiveLocks>)>> = Mutex::new(None);
    let stamp = managed_policy_stamp();
    let mut read = READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, read_stamp, locks)) = read.as_ref() {
        if at.elapsed() < REUSE_FOR && *read_stamp == stamp {
            return locks.clone();
        }
    }
    let locks = Arc::new(ActiveLocks::from_outcome(&load_enterprise_policy()));
    *read = Some((Instant::now(), stamp, locks.clone()));
    locks
}

#[cfg(not(test))]
pub fn active() -> Arc<ActiveLocks> {
    read_active()
}

#[cfg(test)]
thread_local! {
    static TEST_LOCKS: std::cell::RefCell<Option<Arc<ActiveLocks>>> =
        const { std::cell::RefCell::new(None) };
}

/// Unit tests never see the policy of the machine they run on, only the one
/// [`with_policy`] or `test_managed::Managed` gives them.
#[cfg(test)]
pub fn active() -> Arc<ActiveLocks> {
    if let Some(locks) = TEST_LOCKS.with(|locks| locks.borrow().clone()) {
        return locks;
    }
    if super::test_managed::dir().is_some() {
        return Arc::new(ActiveLocks::from_outcome(&load_enterprise_policy()));
    }
    Arc::default()
}

#[cfg(test)]
pub(crate) fn with_policy<T>(outcome: &PolicyLoadOutcome, run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_LOCKS.with(|locks| *locks.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    let locks = Arc::new(ActiveLocks::from_outcome(outcome));
    TEST_LOCKS.with(|test| *test.borrow_mut() = Some(locks));
    run()
}

#[cfg(test)]
#[path = "locks_tests.rs"]
mod tests;
