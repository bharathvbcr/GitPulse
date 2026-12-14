//! The hooks' side of turn checkpoints (`engine::turn_checkpoint`): at the two
//! turn boundaries, record a turn checkpoint or metadata path summary.
//!
//! Policy is read from `turn_checkpoints` in `tools.json`
//! ([`crate::tool_config::TurnCheckpointSettings`]):
//! - `off` (or unreadable): returns [`Outcome::Disabled`] before any
//!   connection, Git process, or ledger row.
//! - `metadata` (default): records touched file paths and `HEAD`/`default_base`
//!   in `<git-common-dir>/gitpulse/turn-paths.jsonl` via the bounded local
//!   recorder without writing `refs/gitpulse/turns/*` objects.
//! - `full` (`enabled: true` or `mode: "full"`): on macOS, asks the running
//!   desktop app over the UID-authenticated mailbox first and falls back to the
//!   bounded local recorder when no app is answering; on Linux and Windows,
//!   uses the bounded local recorder directly under a cross-process file lock.
//!
//! It never fails the hook, never waits past [`TURN_CHECKPOINT_APP_DEADLINE`],
//! and never prints to the agent: a turn boundary happens every turn, and a
//! warning each time is noise the person cannot act on. What happened is the
//! returned [`Outcome`] (logged at debug) and, for full captures, the ledger row.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::HookInput;
use crate::engine::turn_checkpoint::TurnEvent;
use crate::tool_config::TurnCheckpointMode;

/// How long a hook waits for a checkpoint capture. Short: the agent is waiting.
pub(super) const TURN_CHECKPOINT_APP_DEADLINE: Duration = Duration::from_millis(1000);

/// The longest label kept on a turn checkpoint.
const MAX_LABEL_BYTES: usize = 1000;

#[cfg(target_os = "macos")]
const NO_APP_ANSWERING: &str = "no GitPulse app is answering";

/// What one boundary call came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The setting is off (or unreadable): nothing was attempted.
    Disabled,
    /// The recorder answered: `captured`, `unchanged`, `coalesced`, `skipped` or
    /// `failed`, with its reason.
    Answered {
        outcome: String,
        reason: Option<String>,
    },
    /// The request did not reach a checkpoint: deadline missed or incompatible
    /// app. The reason says which.
    NotCaptured(String),
}

/// The turn is starting (`UserPromptSubmit`, `PreInvocation`, `beforeSubmitPrompt`, `turn_start`).
pub(super) fn at_turn_start(input: &HookInput) -> Outcome {
    at_boundary(input, TurnEvent::TurnStart)
}

/// The turn is really ending: a `Stop` that did not continue, `notify turn_finished`, or `turn_end`.
pub(super) fn at_turn_end(input: &HookInput) -> Outcome {
    at_boundary(input, TurnEvent::TurnEnd)
}

fn at_boundary(input: &HookInput, event: TurnEvent) -> Outcome {
    let Some(root) = super::find_git_root(Path::new(&input.cwd)) else {
        return Outcome::Disabled;
    };
    // An untrusted repository is never asked about: no request, no ledger row.
    if crate::repository_trust::require(&root).is_err() {
        return Outcome::Disabled;
    }
    let root = root.to_string_lossy().into_owned();
    let outcome = at_boundary_in(
        profile_dir(&root),
        &root,
        input,
        event,
        TURN_CHECKPOINT_APP_DEADLINE,
        reach_app,
    );
    log::debug!(target: "hooks", "turn checkpoint ({}): {outcome:?}", event.as_str());
    outcome
}

#[cfg(target_os = "macos")]
fn profile_dir(root: &str) -> Option<PathBuf> {
    super::scan_profile(root).or_else(crate::tool_config::default_config_dir)
}

#[cfg(not(target_os = "macos"))]
fn profile_dir(_root: &str) -> Option<PathBuf> {
    crate::tool_config::default_config_dir()
}

/// The boundary call with its profile directory, deadline and transport
/// passed in, so tests can verify disabled settings and transport fallbacks.
fn at_boundary_in<R>(
    dir: Option<PathBuf>,
    root: &str,
    input: &HookInput,
    event: TurnEvent,
    deadline: Duration,
    reach: R,
) -> Outcome
where
    R: FnOnce(PathBuf, AppRequest, Duration) -> Result<serde_json::Value, String> + Send + 'static,
{
    let Some(dir) = dir else {
        return Outcome::Disabled;
    };
    let mode = crate::tool_config::turn_checkpoint_settings_in(&dir).effective_mode();
    if mode == TurnCheckpointMode::Off {
        return Outcome::Disabled;
    }

    let label = (event == TurnEvent::TurnEnd)
        .then(|| label_of(&input.last_assistant_message))
        .filter(|l| !l.is_empty());
    let session_id = (!input.session_id.trim().is_empty()).then(|| input.session_id.clone());

    if mode == TurnCheckpointMode::Metadata {
        let _ = reach;
        return record_local_bounded(root, mode, event, session_id, label, deadline);
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = reach;
        record_local_bounded(root, mode, event, session_id, label, deadline)
    }
    #[cfg(target_os = "macos")]
    {
        let request = crate::desktop::instance::Request::RecordTurnCheckpoint {
            id: super::mailbox_id("turn"),
            cwd: root.to_string(),
            session_id: session_id.clone(),
            event: event.as_str().to_string(),
            label: label.clone(),
        };
        let started = std::time::Instant::now();
        let answer = super::within_budget(deadline + Duration::from_millis(100), move || {
            reach(dir, request, deadline)
        });
        match answer {
            Some(Ok(reply)) => answered(&reply),
            Some(Err(why)) if why == NO_APP_ANSWERING => {
                let remaining = deadline.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    Outcome::NotCaptured("not captured: the app missed its deadline".into())
                } else {
                    record_local_bounded(root, mode, event, session_id, label, remaining)
                }
            }
            Some(Err(why)) => Outcome::NotCaptured(not_captured_reason(&why)),
            None => Outcome::NotCaptured("not captured: the app missed its deadline".into()),
        }
    }
}

fn record_local_bounded(
    root: &str,
    mode: TurnCheckpointMode,
    event: TurnEvent,
    session_id: Option<String>,
    label: Option<String>,
    deadline: Duration,
) -> Outcome {
    let root = root.to_string();
    let answer = super::within_budget(deadline, move || {
        crate::engine::turn_checkpoint::record_local_turn_checkpoint(
            &root,
            mode,
            event,
            session_id.as_deref(),
            label.as_deref(),
        )
    });
    match answer {
        Some(result) => Outcome::Answered {
            outcome: result.outcome.as_str().to_string(),
            reason: result.reason,
        },
        None => Outcome::NotCaptured("not captured: local checkpoint missed its deadline".into()),
    }
}

/// What the hook sends the app when the desktop mailbox exists.
#[cfg(target_os = "macos")]
type AppRequest = crate::desktop::instance::Request;
#[cfg(not(target_os = "macos"))]
type AppRequest = ();

#[cfg(target_os = "macos")]
fn reach_app(
    dir: PathBuf,
    request: AppRequest,
    deadline: Duration,
) -> Result<serde_json::Value, String> {
    crate::desktop::instance::reach_owner(&dir, deadline)
        .ok_or_else(|| NO_APP_ANSWERING.to_string())?
        .record_turn_checkpoint(&request, deadline)
}

#[cfg(not(target_os = "macos"))]
fn reach_app(
    _dir: PathBuf,
    _request: AppRequest,
    _deadline: Duration,
) -> Result<serde_json::Value, String> {
    Err("no GitPulse desktop mailbox on this platform".into())
}

/// One redacted, control-free line of the agent's last words, bounded.
fn label_of(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let clean: String = crate::ledger::redact::text(line)
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let mut end = clean.len().min(MAX_LABEL_BYTES);
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    clean[..end].to_string()
}

#[cfg(target_os = "macos")]
fn answered(reply: &serde_json::Value) -> Outcome {
    match reply.get("outcome").and_then(serde_json::Value::as_str) {
        Some(outcome) => Outcome::Answered {
            outcome: outcome.to_string(),
            reason: reply
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        },
        None => Outcome::NotCaptured("not captured: the app's answer named no outcome".into()),
    }
}

/// An owner that predates the request refuses its `kind` as a malformed
/// frame; say that, rather than a parser's wording.
#[cfg(target_os = "macos")]
fn not_captured_reason(why: &str) -> String {
    if why.contains("unknown variant") {
        "not captured: app does not support checkpoints".to_string()
    } else {
        format!("not captured: {why}")
    }
}

#[cfg(test)]
#[path = "turn_checkpoint_tests.rs"]
mod tests;
