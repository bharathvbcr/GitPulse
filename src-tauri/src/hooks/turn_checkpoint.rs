//! The hooks' side of turn checkpoints (`engine::turn_checkpoint`): at the two
//! turn boundaries, ask the running app to take one.
//!
//! This process only decides to ask and only sends a request over the
//! UID-authenticated mailbox; the app writes the ref and the ledger row. It
//! asks only when `turn_checkpoints.enabled` is set in `tools.json`
//! ([`crate::tool_config::TurnCheckpointSettings`]), and when it is not, this
//! returns before any connection, process or ledger row.
//!
//! It never fails the hook, never waits past [`TURN_CHECKPOINT_APP_DEADLINE`],
//! and never prints to the agent: a turn boundary happens every turn, and a
//! warning each time is noise the person cannot act on. What happened is the
//! returned [`Outcome`] (logged at debug) and, for every attempt that reaches
//! the app, the app's ledger row.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::HookInput;
use crate::engine::turn_checkpoint::TurnEvent;

/// How long a hook waits for the app's answer. Short: the agent is waiting. A
/// capture that outlasts it finishes in the app and is recorded there.
pub(super) const TURN_CHECKPOINT_APP_DEADLINE: Duration =
    crate::broker::TURN_CHECKPOINT_APP_DEADLINE;

/// The longest label sent to the app.
const MAX_LABEL_BYTES: usize = 1000;

/// What one boundary call came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The setting is off (or unreadable): nothing was attempted.
    Disabled,
    /// The app broker answered: `captured`, `unchanged`, `coalesced`, `skipped`
    /// or `failed`, with its reason.
    Answered {
        outcome: String,
        reason: Option<String>,
    },
    /// The request did not reach a checkpoint: no app, no deadline met, or an
    /// older app. The reason says which.
    NotCaptured(String),
}

/// The turn is starting (`UserPromptSubmit`).
pub(super) fn at_turn_start(input: &HookInput) -> Outcome {
    at_boundary(input, TurnEvent::TurnStart)
}

/// The turn is really ending: a `Stop` that did not continue.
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
    super::scan_profile(root)
}

#[cfg(not(target_os = "macos"))]
fn profile_dir(_root: &str) -> Option<PathBuf> {
    crate::tool_config::default_config_dir()
}

/// The boundary call with its profile directory, deadline and transport
/// passed in, so a test can see that a disabled setting never reaches `reach`.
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
    if !crate::tool_config::turn_checkpoint_enabled_in(&dir, Path::new(root)) {
        return Outcome::Disabled;
    }
    let label = (event == TurnEvent::TurnEnd).then(|| label_of(&input.last_assistant_message));
    let runtime = match input.host {
        super::HostKind::Claude => "claude",
        super::HostKind::Cursor => "cursor",
        super::HostKind::Antigravity => "antigravity",
    };
    let request = crate::broker::BrokerRequest::RecordTurnCheckpoint {
        id: crate::broker::next_request_id("turn"),
        cwd: root.to_string(),
        session_id: (!input.session_id.trim().is_empty()).then(|| input.session_id.clone()),
        event: event.as_str().to_string(),
        label: label.filter(|l| !l.is_empty()),
        runtime: Some(runtime.to_string()),
    };
    let answer = super::within_budget(deadline + Duration::from_millis(100), move || {
        reach(dir, request, deadline)
    });
    match answer {
        Some(Ok(reply)) => answered(&reply),
        Some(Err(why)) => Outcome::NotCaptured(not_captured_reason(&why)),
        None => Outcome::NotCaptured("not captured: the app missed its deadline".into()),
    }
}

/// Cross-platform broker request sent by hooks on macOS, Linux, and Windows.
type AppRequest = crate::broker::BrokerRequest;

fn reach_app(
    dir: PathBuf,
    request: AppRequest,
    deadline: Duration,
) -> Result<serde_json::Value, String> {
    match crate::broker::client::send_request(&dir, &request, deadline) {
        Ok(reply) => Ok(reply),
        Err(broker_err) => {
            #[cfg(target_os = "macos")]
            {
                if let crate::broker::BrokerRequest::RecordTurnCheckpoint {
                    id,
                    cwd,
                    session_id,
                    event,
                    label,
                    ..
                } = request
                {
                    let legacy = crate::desktop::instance::Request::RecordTurnCheckpoint {
                        id,
                        cwd,
                        session_id,
                        event,
                        label,
                    };
                    if let Some(owner) = crate::desktop::instance::reach_owner(&dir, deadline) {
                        return owner.record_turn_checkpoint(&legacy, deadline);
                    }
                }
            }
            Err(broker_err)
        }
    }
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
fn not_captured_reason(why: &str) -> String {
    if why.contains("unknown variant") {
        "not captured: app does not support checkpoints".to_string()
    } else {
        format!("not captured: {why}")
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "turn_checkpoint_tests.rs"]
mod tests;
