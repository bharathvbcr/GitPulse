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
pub(super) const TURN_CHECKPOINT_APP_DEADLINE: Duration = Duration::from_millis(1000);

/// The longest label sent to the app or recorded locally.
const MAX_LABEL_BYTES: usize = 1000;

/// What one boundary call came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The setting is off (or unreadable): nothing was attempted.
    Disabled,
    /// The app (or local recorder off macOS) answered: `captured`, `unchanged`,
    /// `coalesced`, `skipped` or `failed`, with its reason.
    Answered {
        outcome: String,
        reason: Option<String>,
    },
    /// The request did not reach a checkpoint: no app, no deadline met, an
    /// older app, an unsupported platform. The reason says which.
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
    if !crate::tool_config::turn_checkpoint_settings_in(&dir).enabled {
        return Outcome::Disabled;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (deadline, reach);
        capture_local_under_lock(&dir, root, input, event)
    }
    #[cfg(target_os = "macos")]
    {
        let label = (event == TurnEvent::TurnEnd).then(|| label_of(&input.last_assistant_message));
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

/// Direct local checkpoint capture used off macOS where `desktop::instance` is
/// unavailable. Serializes concurrent hook processes per repository via a
/// non-blocking exclusive lockfile under `<profile_dir>/turn-checkpoint-locks/`.
#[cfg(not(target_os = "macos"))]
fn capture_local_under_lock(
    profile_dir: &Path,
    root: &str,
    input: &HookInput,
    event: TurnEvent,
) -> Outcome {
    let lock_path = repo_lock_path(profile_dir, root);
    if let Some(parent) = lock_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            return Outcome::NotCaptured(format!(
                "not captured: could not create checkpoint lock directory: {err}"
            ));
        }
    }
    let lock_file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err) => {
            return Outcome::NotCaptured(format!(
                "not captured: could not open checkpoint lockfile: {err}"
            ));
        }
    };
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Outcome::Answered {
                outcome: crate::engine::turn_checkpoint::CaptureOutcome::Coalesced
                    .as_str()
                    .to_string(),
                reason: Some(
                    "another checkpoint capture is already running for this repository".into(),
                ),
            };
        }
        Err(std::fs::TryLockError::Error(err)) => {
            return Outcome::NotCaptured(format!(
                "not captured: could not lock checkpoint lockfile: {err}"
            ));
        }
    }

    let label = (event == TurnEvent::TurnEnd)
        .then(|| label_of(&input.last_assistant_message))
        .filter(|l| !l.is_empty());
    let session_id = (!input.session_id.trim().is_empty()).then_some(input.session_id.as_str());
    let cfg = crate::engine::turn_checkpoint::CaptureConfig::production();
    let result = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        root,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event,
            session_id,
            label: label.as_deref(),
        },
        &cfg,
    );
    crate::ledger::record_turn_checkpoint_event(
        root,
        session_id,
        result.event.as_str(),
        result.outcome.as_str(),
        result.reason.as_deref(),
        result.ref_name.as_deref(),
        result.head.as_deref(),
        &serde_json::json!({
            "untracked_found": result.omissions.untracked_found,
            "untracked_admitted": result.omissions.untracked_admitted,
            "untracked_omitted": result.omissions.untracked_omitted(),
            "env_files": result.omissions.env_files,
            "secret_flagged": result.omissions.secret_flagged,
            "unreadable_or_special": result.omissions.unreadable_or_special,
            "too_large": result.omissions.too_large,
            "nested_repos": result.omissions.nested_repos,
            "tool_state": result.omissions.tool_state,
            "wholesale": result.omissions.wholesale,
            "wholesale_detail": result.omissions.wholesale_detail,
            "cap_files": result.omissions.cap_files,
            "cap_bytes": result.omissions.cap_bytes,
            "found_bytes": result.omissions.found_bytes,
            "pruned": result.pruned,
            "prune_error": result.prune_error,
        }),
        cfg.now_ms,
    );
    drop(lock_file);
    Outcome::Answered {
        outcome: result.outcome.as_str().to_string(),
        reason: result.reason,
    }
}

#[cfg(not(target_os = "macos"))]
fn repo_lock_path(profile_dir: &Path, root: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| PathBuf::from(root));
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    profile_dir
        .join("turn-checkpoint-locks")
        .join(format!("{hex}.lock"))
}

/// What the hook sends the app. `desktop::instance` exists on macOS only, so
/// elsewhere there is no request to build, and this says so in the type.
#[cfg(target_os = "macos")]
type AppRequest = crate::desktop::instance::Request;
#[cfg(not(target_os = "macos"))]
type AppRequest = std::convert::Infallible;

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
    _request: AppRequest,
    _deadline: Duration,
) -> Result<serde_json::Value, String> {
    Err("the app-side recorder is unavailable off macOS".into())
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

#[cfg(all(test, target_os = "macos"))]
#[path = "turn_checkpoint_tests.rs"]
mod tests;

#[cfg(all(test, not(target_os = "macos")))]
mod non_macos_tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn git(repo: &Path, args: &[&str]) {
        let mut command = std::process::Command::new("git");
        let status = crate::test_support::pin_git(&mut command)
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(repo)
            .status_locked()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("README.md"), "hello\n").unwrap();
        git(root, &["add", "README.md"]);
        git(root, &["commit", "-q", "-m", "init"]);
        dir
    }

    fn profile(enabled: bool) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("tools.json"),
            format!(r#"{{"version":1,"turn_checkpoints":{{"enabled":{enabled}}}}}"#),
        )
        .unwrap();
        dir
    }

    #[test]
    fn disabled_setting_returns_disabled_off_macos() {
        let repo = init_repo();
        let dir = profile(false);
        let input = HookInput {
            cwd: repo.path().to_string_lossy().into_owned(),
            session_id: "sess-off".into(),
            ..HookInput::default()
        };
        let outcome = at_boundary_in(
            Some(dir.path().to_path_buf()),
            &repo.path().to_string_lossy(),
            &input,
            TurnEvent::TurnStart,
            Duration::from_millis(500),
            reach_app,
        );
        assert_eq!(outcome, Outcome::Disabled);
    }

    #[test]
    fn enabled_setting_captures_turn_checkpoint_locally_off_macos() {
        let repo = init_repo();
        crate::test_support::trust_repo(repo.path());
        let dir = profile(true);
        std::fs::write(repo.path().join("README.md"), "hello\nworld\n").unwrap();
        let input = HookInput {
            cwd: repo.path().to_string_lossy().into_owned(),
            session_id: "sess-linux-1".into(),
            last_assistant_message: "Updated README".into(),
            ..HookInput::default()
        };
        let outcome = at_boundary_in(
            Some(dir.path().to_path_buf()),
            &repo.path().to_string_lossy(),
            &input,
            TurnEvent::TurnEnd,
            Duration::from_millis(1000),
            reach_app,
        );
        assert_eq!(
            outcome,
            Outcome::Answered {
                outcome: "captured".into(),
                reason: None,
            }
        );
        let listed = crate::engine::turn_checkpoint::list_turn_checkpoints(
            &repo.path().to_string_lossy(),
            10,
        )
        .unwrap();
        assert_eq!(listed.entries.len(), 1);
        assert_eq!(listed.entries[0].label, "Updated README");
    }

    #[test]
    fn held_lockfile_coalesces_concurrent_capture_off_macos() {
        let repo = init_repo();
        let dir = profile(true);
        let root_str = repo.path().to_string_lossy().into_owned();
        let lock_path = repo_lock_path(dir.path(), &root_str);
        std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        held.try_lock().unwrap();

        let input = HookInput {
            cwd: root_str.clone(),
            session_id: "sess-linux-2".into(),
            ..HookInput::default()
        };
        let outcome = at_boundary_in(
            Some(dir.path().to_path_buf()),
            &root_str,
            &input,
            TurnEvent::TurnStart,
            Duration::from_millis(500),
            reach_app,
        );
        match outcome {
            Outcome::Answered { outcome, .. } => assert_eq!(outcome, "coalesced"),
            other => panic!("expected coalesced, got {other:?}"),
        }
        drop(held);
    }
}
