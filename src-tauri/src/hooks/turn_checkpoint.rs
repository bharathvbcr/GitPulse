// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The hooks' side of turn checkpoints (`engine::turn_checkpoint`): at the two
//! turn boundaries, ask the running app to take one, or take it here.
//!
//! On macOS this process only decides to ask and only sends a request over the
//! UID-authenticated mailbox; the app writes the ref and the ledger row. It
//! asks only when `turn_checkpoints.enabled` is set in `tools.json`. Elsewhere
//! there is no app to ask, so this process writes both itself, and only when
//! `turn_checkpoints.hook_writes` is set too
//! ([`crate::tool_config::TurnCheckpointSettings::captures`]). When it is not,
//! this returns before any connection, process or ledger row.
//!
//! It never fails the hook, never waits past [`TURN_CHECKPOINT_APP_DEADLINE`],
//! and never prints to the agent: a turn boundary happens every turn, and a
//! warning each time is noise the person cannot act on. What happened is the
//! returned [`Outcome`] (logged at debug) and, for every attempt that is made,
//! its ledger row. An attempt here that is cut off by the end of the process
//! leaves neither.

use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(not(target_os = "macos"))]
use std::time::Instant;

use super::HookInput;
use crate::engine::turn_checkpoint::TurnEvent;

/// How long a hook waits for the app's answer. Short: the agent is waiting. A
/// capture that outlasts it finishes in the app and is recorded there.
#[cfg(target_os = "macos")]
pub(super) const TURN_CHECKPOINT_APP_DEADLINE: Duration = Duration::from_millis(1000);
/// How long a capture made here may take. A slower one is not kept. A test is
/// about what is captured, not about how fast the machine that runs it is.
#[cfg(not(target_os = "macos"))]
pub(super) const TURN_CHECKPOINT_APP_DEADLINE: Duration =
    Duration::from_secs(if cfg!(test) { 60 } else { 3 });
/// When a capture made here has to be over, counted from the start of the
/// process: the agent ends a prompt's hook after 5 s, and then loses the
/// messages the hook was about to print.
#[cfg(not(target_os = "macos"))]
const HOOK_ENDS_AFTER: Duration = Duration::from_millis(4500);

/// The longest label kept.
const MAX_LABEL_BYTES: usize = 1000;

/// What one boundary call came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The setting is off (or unreadable): nothing was attempted.
    Disabled,
    /// The recorder answered: `captured`, `unchanged`, `coalesced`, `skipped`
    /// or `failed`, with its reason.
    Answered {
        outcome: String,
        reason: Option<String>,
    },
    /// The request did not reach a checkpoint: no app, no deadline met, an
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
    let deadline = TURN_CHECKPOINT_APP_DEADLINE;
    #[cfg(not(target_os = "macos"))]
    let deadline = super::STARTED.get().map_or(deadline, |started| {
        deadline.min(HOOK_ENDS_AFTER.saturating_sub(started.elapsed()))
    });
    let outcome = at_boundary_in(profile_dir(&root), &root, input, event, deadline, reach_app);
    log::debug!(target: "hooks", "turn checkpoint ({}): {outcome:?}", event.as_str());
    outcome
}

#[cfg(target_os = "macos")]
fn profile_dir(root: &str) -> Option<PathBuf> {
    super::scan_profile(root)
}

/// Where `tools.json` is. On macOS the profile and it are one folder.
#[cfg(not(target_os = "macos"))]
fn profile_dir(_root: &str) -> Option<PathBuf> {
    let file = crate::tool_config::config_path().ok()?;
    file.parent().map(Path::to_path_buf)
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
    if !crate::tool_config::turn_checkpoint_settings_in(&dir).captures() {
        return Outcome::Disabled;
    }
    let label = (event == TurnEvent::TurnEnd).then(|| label_of(&input.last_assistant_message));
    #[cfg(not(target_os = "macos"))]
    {
        let request = LocalCapture {
            root: root.to_string(),
            session_id: (!input.session_id.trim().is_empty()).then(|| input.session_id.clone()),
            event,
            label: label.filter(|l| !l.is_empty()),
            commit_by: Instant::now() + deadline,
        };
        match super::within_budget(deadline, move || reach(dir, request, deadline)) {
            Some(Ok(reply)) => answered(&reply),
            Some(Err(why)) => Outcome::NotCaptured(format!("not captured: {why}")),
            None => Outcome::NotCaptured("not captured: it took too long".into()),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let request = crate::desktop::instance::Request::RecordTurnCheckpoint {
            id: super::mailbox_id("turn"),
            cwd: root.to_string(),
            session_id: (!input.session_id.trim().is_empty()).then(|| input.session_id.clone()),
            event: event.as_str().to_string(),
            label: label.filter(|l| !l.is_empty()),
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
}

/// What the hook sends the app, or takes to its own recorder where
/// `desktop::instance` does not exist.
#[cfg(target_os = "macos")]
type AppRequest = crate::desktop::instance::Request;
#[cfg(not(target_os = "macos"))]
type AppRequest = LocalCapture;

#[cfg(not(target_os = "macos"))]
struct LocalCapture {
    root: String,
    session_id: Option<String>,
    event: TurnEvent,
    label: Option<String>,
    commit_by: Instant,
}

#[cfg(target_os = "macos")]
fn reach_app(
    dir: PathBuf,
    request: AppRequest,
    deadline: Duration,
) -> Result<serde_json::Value, String> {
    crate::desktop::instance::reach_owner(&dir, deadline)
        .ok_or_else(|| "no GitPulse app is answering".to_string())?
        .record_turn_checkpoint(&request, deadline)
}

#[cfg(not(target_os = "macos"))]
fn reach_app(
    _dir: PathBuf,
    request: AppRequest,
    _deadline: Duration,
) -> Result<serde_json::Value, String> {
    use crate::engine::turn_checkpoint::{
        capture_and_record_turn_checkpoint, CaptureConfig, CaptureRequest,
    };
    let result = capture_and_record_turn_checkpoint(
        &request.root,
        &CaptureRequest {
            event: request.event,
            session_id: request.session_id.as_deref(),
            label: request.label.as_deref(),
        },
        &CaptureConfig {
            commit_by: Some(request.commit_by),
            ..CaptureConfig::production()
        },
    );
    serde_json::to_value(&result).map_err(|e| e.to_string())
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
        None => Outcome::NotCaptured("not captured: the answer named no outcome".into()),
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
