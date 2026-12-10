//! Versioned per-worktree state for GitPulse's persisted interactive rebase.
//!
//! GitPulse replays interactive rebase plans using detached `git cherry-pick`
//! steps rather than invoking `git rebase -i` with a `GIT_SEQUENCE_EDITOR`.
//! Persisting the remaining plan inside the *per-worktree* git directory
//! (`.git/gitpulse-rebase-state.json` or `.git/worktrees/<name>/gitpulse-rebase-state.json`)
//! lets conflicted steps and `Edit` steps pause cleanly instead of rolling back,
//! while keeping linked worktrees completely isolated.

use crate::engine::git_cli::git_text;
use crate::engine::git_writer::RebaseStep;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// File name stored inside the per-worktree git directory.
pub const REBASE_STATE_FILENAME: &str = "gitpulse-rebase-state.json";

/// Current schema version for [`RebaseState`].
pub const REBASE_STATE_VERSION: u32 = 1;

/// Cap on the state file size we will read from disk (4 MiB, matching `repo_op`).
const MAX_STATE_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Why a persisted interactive rebase is currently paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebasePauseKind {
    /// A `cherry-pick` step stopped with merge conflicts (or an empty pick)
    /// and is waiting for resolution, skip, or abort.
    Conflict,
    /// An `Edit` step finished applying its commit and paused so the user can
    /// inspect or amend the working tree before continuing.
    Edit,
}

/// On-disk session state for an active GitPulse interactive rebase.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebaseState {
    pub version: u32,
    pub original_branch: Option<String>,
    pub original_head: String,
    pub onto_commit: String,
    pub steps: Vec<RebaseStep>,
    pub current_index: usize,
    pub pause_kind: RebasePauseKind,
    /// `HEAD` OID recorded when the rebase paused, used to detect external CLI
    /// mutations before continuing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<String>,
    /// `CHERRY_PICK_HEAD` OID recorded when the rebase paused, if git wrote
    /// one (`cherry-pick -n` does not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_cherry_pick_head: Option<String>,
}

impl RebaseState {
    /// Returns the step currently being executed or paused on, if in bounds.
    pub fn current_step(&self) -> Option<&RebaseStep> {
        self.steps.get(self.current_index)
    }

    /// Returns the ref or commit OID to check out when aborting this rebase.
    pub fn restore_target(&self) -> &str {
        self.original_branch
            .as_deref()
            .unwrap_or(&self.original_head)
    }
}

/// Resolves the per-worktree path to `gitpulse-rebase-state.json`.
pub fn state_file_path(repo: &Path) -> Result<PathBuf, CommandError> {
    let (private, _common) = crate::repository_trust::git_directories(repo)?;
    Ok(private.join(REBASE_STATE_FILENAME))
}

/// Reads the per-worktree `CHERRY_PICK_HEAD` OID if present.
pub fn read_cherry_pick_head(repo: &Path) -> Result<Option<String>, CommandError> {
    let (private, _common) = crate::repository_trust::git_directories(repo)?;
    let path = private.join("CHERRY_PICK_HEAD");
    match std::fs::read_to_string(&path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("Could not read CHERRY_PICK_HEAD: {err}").into()),
    }
}

/// Writes `state` atomically to the per-worktree git directory.
pub fn save_state(repo: &Path, state: &RebaseState) -> Result<(), CommandError> {
    let path = state_file_path(repo)?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|err| CommandError::from(format!("Could not serialize rebase state: {err}")))?;
    let tmp_name = format!(".{REBASE_STATE_FILENAME}.tmp.{}", std::process::id());
    let tmp_path = path
        .parent()
        .ok_or_else(|| CommandError::from("Rebase state path has no parent directory"))?
        .join(tmp_name);
    std::fs::write(&tmp_path, &bytes).map_err(|err| {
        CommandError::from(format!(
            "Could not write temporary rebase state {}: {err}",
            tmp_path.display()
        ))
    })?;
    if let Err(err) = std::fs::rename(&tmp_path, &path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Could not persist rebase state {}: {err}", path.display()).into());
    }
    Ok(())
}

/// Loads and validates `gitpulse-rebase-state.json` from a known file path.
pub fn load_state_from_path(path: &Path) -> Result<Option<RebaseState>, CommandError> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!("Could not stat {}: {err}", path.display()).into());
        }
    };
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(format!(
            "{} is {} bytes, exceeding the {} byte limit",
            path.display(),
            meta.len(),
            MAX_STATE_FILE_BYTES
        )
        .into());
    }
    let bytes = std::fs::read(path)
        .map_err(|err| CommandError::from(format!("Could not read {}: {err}", path.display())))?;
    let state: RebaseState = serde_json::from_slice(&bytes)
        .map_err(|err| CommandError::from(format!("Could not parse {}: {err}", path.display())))?;
    if state.version != REBASE_STATE_VERSION {
        return Err(format!(
            "Unsupported rebase state version {} (expected {})",
            state.version, REBASE_STATE_VERSION
        )
        .into());
    }
    Ok(Some(state))
}

/// Loads `gitpulse-rebase-state.json` for `repo`, returning `Ok(None)` if absent.
pub fn load_state(repo: &Path) -> Result<Option<RebaseState>, CommandError> {
    let path = state_file_path(repo)?;
    load_state_from_path(&path)
}

/// Removes `gitpulse-rebase-state.json` for `repo` if it exists.
pub fn remove_state(repo: &Path) -> Result<(), CommandError> {
    let path = state_file_path(repo)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("Could not remove {}: {err}", path.display()).into()),
    }
}

/// Checks whether external CLI commands have mutated `HEAD` or `CHERRY_PICK_HEAD`
/// away from the saved rebase session.
///
/// Returns `Ok(None)` when the worktree still matches the saved session, or
/// `Ok(Some(reason))` when stale state is detected (in which case continuing or
/// skipping must be refused, while aborting remains available).
pub fn check_stale_state(repo: &Path, state: &RebaseState) -> Result<Option<String>, CommandError> {
    if state.steps.is_empty() || state.current_index >= state.steps.len() {
        return Ok(Some(
            "Saved rebase state has an out-of-range step index; abort the rebase to clean up."
                .to_string(),
        ));
    }

    let current_head = git_text(repo, &["rev-parse", "HEAD"])?.trim().to_string();
    let current_cp_head = read_cherry_pick_head(repo)?;

    match state.pause_kind {
        RebasePauseKind::Conflict => {
            if let Some(ref expected) = state.expected_head {
                if &current_head != expected {
                    return Ok(Some(format!(
                        "HEAD moved externally during the paused rebase (expected {}, found {}); abort the rebase to restore safely.",
                        &expected[..expected.len().min(8)],
                        &current_head[..current_head.len().min(8)]
                    )));
                }
            }
            if state.expected_cherry_pick_head != current_cp_head {
                return Ok(Some(
                    "CHERRY_PICK_HEAD no longer matches the paused rebase session (the worktree was modified externally); abort the rebase to restore safely."
                        .to_string(),
                ));
            }
        }
        RebasePauseKind::Edit => {
            // During an Edit pause, the user is expected to stay on detached HEAD
            // (they may amend HEAD or add commits, changing the HEAD OID), so we
            // check that HEAD was not switched onto a branch, that no unexpected
            // CHERRY_PICK_HEAD appeared, and that `onto_commit` is still an ancestor.
            if let Ok(Some(branch)) = crate::engine::git_reader::head_branch(repo) {
                return Ok(Some(format!(
                    "HEAD is now on branch '{branch}' instead of the detached rebase state; abort the rebase to clean up."
                )));
            }
            if current_cp_head.is_some() {
                return Ok(Some(
                    "An external cherry-pick is in progress during an edit-paused rebase; abort the rebase to restore safely."
                        .to_string(),
                ));
            }
            let ancestor_ok = crate::engine::git_cli::git_captured(
                repo,
                &[
                    "merge-base",
                    "--is-ancestor",
                    &state.onto_commit,
                    &current_head,
                ],
            )
            .map(|r| r.success)
            .unwrap_or(false);
            if !ancestor_ok {
                return Ok(Some(
                    "HEAD is no longer based on the rebase target commit (modified externally); abort the rebase to restore safely."
                        .to_string(),
                ));
            }
        }
    }

    Ok(None)
}

/// Concatenates the preceding `HEAD` commit message and the folded commit
/// message for `RebaseActionKind::Squash`, separated by a blank line.
pub fn compose_squash_message(head_message: &str, folded_message: &str) -> String {
    let head = head_message.trim_end();
    let folded = folded_message.trim_end();
    match (head.is_empty(), folded.is_empty()) {
        (true, true) => String::new(),
        (true, false) => folded.to_string(),
        (false, true) => head.to_string(),
        (false, false) => format!("{head}\n\n{folded}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_squash_message_joins_with_blank_line() {
        assert_eq!(
            compose_squash_message("feat: first\n\nbody one\n", "fix: second\n"),
            "feat: first\n\nbody one\n\nfix: second"
        );
        assert_eq!(compose_squash_message("only head\n", "\n"), "only head");
        assert_eq!(compose_squash_message("", "only folded\n"), "only folded");
    }
}
