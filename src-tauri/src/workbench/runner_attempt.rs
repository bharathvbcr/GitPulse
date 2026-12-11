//! Adapter linking a remote runner session to a prepared workbench task attempt.
//!
//! Implements [`crate::runner::service::AttemptLink`] without leaking store
//! details into the runner layer: `claim` delegates to
//! [`super::terminal_launch::claim`] and `abandon` cancels an unclaimed
//! preparation (reclaiming any worktree) or records a `failed` outcome once
//! claimed, so a failed remote start never leaves the checkout locked.

use super::{query, terminal_launch, WorkbenchError, WorkbenchState};
use crate::runner::error::{Code, RunnerRefusal};
use crate::runner::service::AttemptLink;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};

static OWNER_SEQUENCE: AtomicU64 = AtomicU64::new(1);

type Announcer = Arc<dyn Fn(&Value) + Send + Sync>;

/// Bridges [`RunnerService::start`](crate::runner::service::RunnerService::start)
/// with a prepared workbench task attempt stored in `dc_store`.
pub(crate) struct WorkbenchAttemptLink {
    state: WorkbenchState,
    run_id: String,
    owner_id: String,
    claimed_session_id: Mutex<Option<String>>,
    announcer: Option<Announcer>,
}

impl WorkbenchAttemptLink {
    /// Creates an adapter for `run_id` without a Tauri event announcer (for
    /// headless callers and tests).
    #[cfg(test)]
    pub(crate) fn new(state: WorkbenchState, run_id: impl Into<String>) -> Self {
        Self::build(state, run_id.into(), None)
    }

    /// Creates an adapter for `run_id` that emits workbench change notifications
    /// through `app` whenever the attempt transitions.
    #[cfg(feature = "gui")]
    pub(crate) fn new_with_app<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        state: WorkbenchState,
        run_id: impl Into<String>,
    ) -> Self {
        let app = app.clone();
        let announcer: Announcer = Arc::new(move |response: &Value| {
            super::announce(&app, response);
        });
        Self::build(state, run_id.into(), Some(announcer))
    }

    fn build(state: WorkbenchState, run_id: String, announcer: Option<Announcer>) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = OWNER_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let owner_id = format!("runner-{}-{stamp}-{seq}", std::process::id());
        Self {
            state,
            run_id,
            owner_id,
            claimed_session_id: Mutex::new(None),
            announcer,
        }
    }

    fn notify(&self, response: &Value) {
        if let Some(ref announcer) = self.announcer {
            announcer(response);
        }
    }

    fn map_claim_error(err: WorkbenchError) -> RunnerRefusal {
        let code = match err.code.as_str() {
            "launch_consumed" | "revision_conflict" | "checkout_busy" => Code::SessionRunning,
            "checkout_changed" => Code::SnapshotRefused,
            _ => Code::RunnerNotReady,
        };
        RunnerRefusal::new(code, err.message)
    }
}

impl AttemptLink for WorkbenchAttemptLink {
    fn run_id(&self) -> &str {
        &self.run_id
    }

    fn claim(&self, session_id: &str) -> Result<(), RunnerRefusal> {
        let payload = json!({
            "id": self.run_id,
            "request_id": format!("{}-claim", self.owner_id),
            "expected_revision": terminal_launch::PREPARED_REVISION,
            "owner_id": self.owner_id,
            "session_id": session_id,
        });
        let claimed = terminal_launch::claim(&self.state, &payload.to_string())
            .map_err(Self::map_claim_error)?;
        *self
            .claimed_session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id.to_owned());
        self.notify(&claimed);
        Ok(())
    }

    fn abandon(&self, reason: &str) {
        let current = match self
            .state
            .with_store(|store| query(store, "runs.get", &json!({ "id": self.run_id }).to_string()))
        {
            Ok(value) => value,
            Err(error) => {
                log::warn!(
                    target: "workbench",
                    "runner abandon {}: could not read attempt: {}: {}",
                    self.run_id,
                    error.code,
                    error.message
                );
                return;
            }
        };
        let item = &current["item"];
        let state = item["state"].as_str().unwrap_or("");
        if matches!(state, "exited" | "failed" | "cancelled") {
            return;
        }
        let revision = item["revision"]
            .as_u64()
            .unwrap_or(terminal_launch::PREPARED_REVISION);
        if state == "prepared" {
            let payload = json!({
                "id": self.run_id,
                "request_id": format!("{}-cancel", self.owner_id),
                "expected_revision": revision,
            });
            match terminal_launch::cancel(&self.state, &payload.to_string()) {
                Ok(cancelled) => self.notify(&cancelled),
                Err(error) => log::warn!(
                    target: "workbench",
                    "runner abandon {}: could not cancel prepared attempt: {}: {}",
                    self.run_id,
                    error.code,
                    error.message
                ),
            }
            return;
        }

        let session_id = self
            .claimed_session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| item["session_id"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let owner_id = item["owner_id"]
            .as_str()
            .filter(|o| !o.is_empty())
            .unwrap_or(&self.owner_id);
        let truncated_reason: String = reason.chars().take(512).collect();
        let payload = json!({
            "id": self.run_id,
            "request_id": format!("{}-failed", self.owner_id),
            "expected_revision": revision,
            "owner_id": owner_id,
            "session_id": session_id,
            "outcome": "failed",
            "reason": truncated_reason,
            "exit_code": Value::Null,
        });
        match self
            .state
            .with_store(|store| query(store, "runs.finish", &payload.to_string()))
        {
            Ok(finished) => self.notify(&finished),
            Err(error) => log::warn!(
                target: "workbench",
                "runner abandon {}: could not record failed attempt: {}: {}",
                self.run_id,
                error.code,
                error.message
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Inner, WorkbenchState};
    use super::WorkbenchAttemptLink;
    use crate::engine::git_cli::git_global;
    use crate::runner::service::AttemptLink;
    use serde_json::{json, Value};
    use std::path::Path;
    use std::sync::Arc;

    fn test_state(path: &Path) -> WorkbenchState {
        WorkbenchState(Arc::new(Inner {
            path: Some(path.to_path_buf()),
            ..Inner::default()
        }))
    }

    fn init_repo(dir: &Path) {
        git_global(&["init", "-q", "-b", "main", &dir.to_string_lossy()]).unwrap();
        git_global(&["-C", &dir.to_string_lossy(), "config", "user.name", "Test"]).unwrap();
        git_global(&[
            "-C",
            &dir.to_string_lossy(),
            "config",
            "user.email",
            "test@example.com",
        ])
        .unwrap();
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        git_global(&["-C", &dir.to_string_lossy(), "add", "README.md"]).unwrap();
        git_global(&[
            "-C",
            &dir.to_string_lossy(),
            "commit",
            "-q",
            "-m",
            "initial",
        ])
        .unwrap();
    }

    fn prepare_attempt(state: &WorkbenchState, repo: &Path, run_id: &str) -> Value {
        let reg = state
            .request(
                "repositories.register",
                &json!({
                    "id": "repo-1",
                    "request_id": "reg-1",
                    "name": "repo",
                    "path": repo.to_string_lossy(),
                })
                .to_string(),
            )
            .unwrap();
        let repo_rev = reg["item"]["revision"].as_u64().unwrap();
        let task = state
            .request(
                "tasks.create",
                &json!({
                    "id": "task-1",
                    "request_id": "task-create-1",
                    "title": "Run on remote host",
                    "description": "Verify remote runner attempt link.",
                    "status": "ready",
                    "priority": "medium",
                    "repository_ids": ["repo-1"],
                    "primary_repository_id": "repo-1",
                })
                .to_string(),
            )
            .unwrap();
        let task_rev = task["item"]["revision"].as_u64().unwrap();
        state
            .request(
                "runs.prepare_external_terminal",
                &json!({
                    "id": run_id,
                    "request_id": format!("prep-{run_id}"),
                    "task_id": "task-1",
                    "source_revision": task_rev,
                    "repository_id": "repo-1",
                    "repository_revision": repo_rev,
                    "repo_path": repo.to_string_lossy(),
                    "provider": "claude",
                    "permission_mode": "ask",
                    "acknowledge_bypass": false,
                })
                .to_string(),
            )
            .unwrap()
    }

    #[test]
    fn claim_transitions_prepared_attempt_to_starting_with_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let state = test_state(&tmp.path().join("workbench.db"));
        prepare_attempt(&state, &repo, "run-claim-1");

        let link = WorkbenchAttemptLink::new(state.clone(), "run-claim-1");
        assert_eq!(link.run_id(), "run-claim-1");
        link.claim("sess-abcdef0123456789").unwrap();

        let got = state
            .request("runs.get", &json!({ "id": "run-claim-1" }).to_string())
            .unwrap();
        assert_eq!(got["item"]["state"], "starting");
        assert_eq!(got["item"]["session_id"], "sess-abcdef0123456789");
    }

    #[test]
    fn abandon_before_claim_cancels_prepared_attempt() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let state = test_state(&tmp.path().join("workbench.db"));
        prepare_attempt(&state, &repo, "run-cancel-1");

        let link = WorkbenchAttemptLink::new(state.clone(), "run-cancel-1");
        link.abandon("runner unreachable");

        let got = state
            .request("runs.get", &json!({ "id": "run-cancel-1" }).to_string())
            .unwrap();
        assert_eq!(got["item"]["state"], "cancelled");
    }

    #[test]
    fn abandon_after_claim_marks_attempt_failed_and_releases_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let state = test_state(&tmp.path().join("workbench.db"));
        prepare_attempt(&state, &repo, "run-fail-1");

        let link = WorkbenchAttemptLink::new(state.clone(), "run-fail-1");
        link.claim("sess-1234567890abcdef").unwrap();
        link.abandon("ssh upload failed");

        let got = state
            .request("runs.get", &json!({ "id": "run-fail-1" }).to_string())
            .unwrap();
        assert_eq!(got["item"]["state"], "failed");
        assert_eq!(got["item"]["reason"], "ssh upload failed");
    }
}
