//! Waylode's stateful, resumable interactive rebase sequencer over cherry-pick.
//!
//! Instead of spawning `git rebase -i` with external `GIT_SEQUENCE_EDITOR` /
//! `GIT_EDITOR` shims (which remain pinned to `true` in `process::env`),
//! Waylode persists its rebase plan and cursor in a per-worktree state file
//! `<private_git_dir>/waylode-rebase-state.json`. Every Git mutation remains
//! direct and visible to the write gate, while conflicts, `edit` steps, and
//! failed `exec` checks pause cleanly and resume through `OperationBanner`.

use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_reader::symbolic_ref_target;
use crate::engine::git_writer::{
    require_plan_covers_range, reworded_message, validate_oid_or_revision, validate_rebase_plan,
    GitWriter, RebaseActionKind, RebaseStep, MAX_REPLAY_COMMITS,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Control file written inside the worktree's private git directory while a
/// Waylode-managed rebase is paused.
pub const STATE_FILE_NAME: &str = "waylode-rebase-state.json";

/// Schema version for [`RebaseSequencerState`].
pub const STATE_SCHEMA_VERSION: u32 = 1;

/// Maximum size of `waylode-rebase-state.json` accepted on read.
const MAX_STATE_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum stdout/stderr captured from an `exec` step.
const REBASE_EXEC_OUTPUT_CAP: usize = 64 * 1024;

/// Timeout for a single `exec` step.
const REBASE_EXEC_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum bytes of command output persisted inside the state file and sent to
/// the UI banner.
const MAX_PERSISTED_OUTPUT_BYTES: usize = 16 * 1024;

/// Maximum remaining queued steps reported to the UI banner.
const MAX_REPORTED_QUEUED_STEPS: usize = 50;

/// One linear commit in `onto..HEAD`, returned oldest-first by
/// `cmd_list_rebase_commits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseCommitEntry {
    pub id: String,
    pub summary: String,
}

/// Why a Waylode-managed rebase is currently paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebasePauseReason {
    Conflict,
    Edit,
    ExecFailed,
}

/// Summary of an upcoming step in a paused Waylode-managed rebase, rendered in
/// the operation banner's collapsible queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseQueuedStep {
    /// 1-based step index in the plan.
    pub step_number: usize,
    /// Short verb (`pick`, `squash`, `fixup`, `reword`, `edit`, `drop`, `exec`).
    pub action_label: String,
    /// Human-facing detail (custom squash note, exec command, or short commit id).
    pub detail: String,
}

/// Versioned state persisted atomically to
/// `<private_git_dir>/waylode-rebase-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseSequencerState {
    pub version: u32,
    pub original_branch: Option<String>,
    pub original_head: String,
    pub onto_commit: String,
    pub steps: Vec<RebaseStep>,
    /// 0-based index into `steps` of the step currently paused on.
    pub current_index: usize,
    pub pause_reason: RebasePauseReason,
    /// HEAD OID recorded when the sequencer paused, used to detect external
    /// CLI commands that moved HEAD unexpectedly.
    pub paused_head: String,
    /// Bounded output from the last failed git or exec command.
    #[serde(default)]
    pub last_output: Option<String>,
    /// Exit code of the last failed git or exec command.
    #[serde(default)]
    pub last_exit_code: Option<i32>,
}

impl RebaseSequencerState {
    /// Remaining queued steps strictly after `current_index`, capped for UI display.
    pub fn remaining_queued_steps(&self) -> Vec<RebaseQueuedStep> {
        let start = self.current_index.saturating_add(1);
        if start >= self.steps.len() {
            return Vec::new();
        }
        self.steps[start..]
            .iter()
            .enumerate()
            .take(MAX_REPORTED_QUEUED_STEPS)
            .map(|(offset, step)| {
                let step_number = start + offset + 1;
                let (action_label, detail) = describe_step(step);
                RebaseQueuedStep {
                    step_number,
                    action_label,
                    detail,
                }
            })
            .collect()
    }
}

fn describe_step(step: &RebaseStep) -> (String, String) {
    let short_oid: String = step.commit_id.chars().take(8).collect();
    match &step.action {
        RebaseActionKind::Pick => ("pick".into(), short_oid),
        RebaseActionKind::Squash(Some(msg)) if !msg.trim().is_empty() => (
            "squash".into(),
            format!("with custom message ({})", truncate_chars(msg.trim(), 48)),
        ),
        RebaseActionKind::Squash(_) => ("squash".into(), short_oid),
        RebaseActionKind::Fixup => ("fixup".into(), short_oid),
        RebaseActionKind::Drop => ("drop".into(), short_oid),
        RebaseActionKind::Reword(msg) => {
            ("reword".into(), truncate_chars(msg.trim(), 48).to_string())
        }
        RebaseActionKind::Edit => ("edit".into(), short_oid),
        RebaseActionKind::Exec(cmd) => (
            "exec".into(),
            format!("\"{}\"", truncate_chars(cmd.trim(), 64)),
        ),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn bound_output(stdout: &[u8], stderr: &[u8]) -> Option<String> {
    let err_str = String::from_utf8_lossy(stderr).trim().to_string();
    let out_str = String::from_utf8_lossy(stdout).trim().to_string();
    let combined = match (err_str.is_empty(), out_str.is_empty()) {
        (true, true) => return None,
        (false, true) => err_str,
        (true, false) => out_str,
        (false, false) => format!("{err_str}\n{out_str}"),
    };
    if combined.len() <= MAX_PERSISTED_OUTPUT_BYTES {
        Some(combined)
    } else {
        let mut end = MAX_PERSISTED_OUTPUT_BYTES;
        while end > 0 && !combined.is_char_boundary(end) {
            end -= 1;
        }
        Some(format!("{}\n… (output truncated)", &combined[..end]))
    }
}

/// Resolves `<private_git_dir>/waylode-rebase-state.json` via
/// `repository_trust::git_directories`.
pub fn state_path(repo: &Path) -> Result<PathBuf, CommandError> {
    let (private_dir, _common) = crate::repository_trust::git_directories(repo)?;
    Ok(private_dir.join(STATE_FILE_NAME))
}

/// Persists `state` atomically inside the worktree's private git directory.
pub fn write_state(repo: &Path, state: &RebaseSequencerState) -> Result<(), CommandError> {
    let target = state_path(repo)?;
    let parent = target
        .parent()
        .ok_or_else(|| CommandError::from("Rebase state path has no parent directory"))?;
    let payload = serde_json::to_vec_pretty(state)
        .map_err(|e| CommandError::from(format!("Failed to serialize rebase state: {e}")))?;

    let tmp_name = format!("{STATE_FILE_NAME}.tmp.{}", std::process::id());
    let tmp_path = parent.join(tmp_name);
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| {
                CommandError::from(format!(
                    "Failed to create temporary rebase state file {}: {e}",
                    tmp_path.display()
                ))
            })?;
        file.write_all(&payload).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            CommandError::from(format!(
                "Failed to write temporary rebase state file {}: {e}",
                tmp_path.display()
            ))
        })?;
        file.sync_all().map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            CommandError::from(format!(
                "Failed to sync temporary rebase state file {}: {e}",
                tmp_path.display()
            ))
        })?;
    }
    std::fs::rename(&tmp_path, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        CommandError::from(format!(
            "Failed to atomically commit rebase state file {}: {e}",
            target.display()
        ))
    })?;
    Ok(())
}

/// Reads and validates `<private_git_dir>/waylode-rebase-state.json`.
/// Returns `Ok(None)` if the file does not exist.
pub fn read_state(repo: &Path) -> Result<Option<RebaseSequencerState>, CommandError> {
    let target = state_path(repo)?;
    read_state_at(&target)
}

/// Reads and validates a rebase state file at a known path.
pub fn read_state_at(path: &Path) -> Result<Option<RebaseSequencerState>, CommandError> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!("Cannot stat rebase state file {}: {err}", path.display()).into());
        }
    };
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(format!(
            "Rebase state file {} is {} bytes, over the {} byte cap",
            path.display(),
            meta.len(),
            MAX_STATE_FILE_BYTES
        )
        .into());
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Cannot read rebase state file {}: {e}", path.display()))?;
    let state: RebaseSequencerState = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Corrupt rebase state file {}: {e}", path.display()))?;
    if state.version != STATE_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported rebase state schema version {} (expected {})",
            state.version, STATE_SCHEMA_VERSION
        )
        .into());
    }
    if state.steps.is_empty() || state.current_index >= state.steps.len() {
        return Err("Rebase state cursor is out of bounds".into());
    }
    Ok(Some(state))
}

/// Deletes `<private_git_dir>/waylode-rebase-state.json` if present.
pub fn remove_state(repo: &Path) -> Result<(), CommandError> {
    let target = state_path(repo)?;
    match std::fs::remove_file(&target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!(
            "Failed to remove rebase state file {}: {err}",
            target.display()
        )
        .into()),
    }
}

/// Lists all linear commits in `onto..HEAD` oldest-first, matching
/// `git rev-list --reverse --parents <onto>..HEAD`.
pub fn list_rebase_commits(
    repo_path: &str,
    onto_commit: &str,
) -> Result<Vec<RebaseCommitEntry>, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid_or_revision(onto_commit)?;

    let range_spec = format!("{onto_commit}..HEAD");
    let listing = git_text(
        &repo,
        &[
            "rev-list",
            "--reverse",
            "--parents",
            &format!("--max-count={}", MAX_REPLAY_COMMITS + 1),
            &range_spec,
        ],
    )?;

    let mut oids = Vec::new();
    for line in listing.lines() {
        let mut fields = line.split_whitespace();
        let Some(oid) = fields.next() else { continue };
        if fields.nth(1).is_some() {
            return Err(format!(
                "Rebase refused: {onto_commit}..HEAD contains the merge commit {oid}, which a linear replay cannot carry"
            )
            .into());
        }
        oids.push(oid.to_string());
    }
    if oids.len() > MAX_REPLAY_COMMITS {
        return Err(format!(
            "Rebase range {onto_commit}..HEAD holds more than {MAX_REPLAY_COMMITS} commits"
        )
        .into());
    }
    if oids.is_empty() {
        return Ok(Vec::new());
    }

    let log_output = git_text(
        &repo,
        &[
            "log",
            "--reverse",
            "--format=%H%x1f%s",
            &format!("--max-count={}", MAX_REPLAY_COMMITS),
            &range_spec,
        ],
    )?;
    let mut summaries: HashMap<String, String> = HashMap::with_capacity(oids.len());
    for line in log_output.lines() {
        if let Some((oid, subject)) = line.split_once('\x1f') {
            summaries.insert(oid.to_string(), subject.to_string());
        }
    }

    Ok(oids
        .into_iter()
        .map(|id| {
            let summary = summaries.remove(&id).unwrap_or_default();
            RebaseCommitEntry { id, summary }
        })
        .collect())
}

/// Checks whether external Git commands moved `HEAD` or cleared
/// `CHERRY_PICK_HEAD` unexpectedly while `waylode-rebase-state.json` is active.
pub fn stale_state_reason(repo: &Path, state: &RebaseSequencerState) -> Option<String> {
    let current_head = match git_text(repo, &["rev-parse", "HEAD"]) {
        Ok(raw) => raw.trim().to_string(),
        Err(err) => {
            return Some(format!(
                "Could not verify HEAD for paused rebase state: {}",
                err.message()
            ));
        }
    };
    let (private_dir, _) = match crate::repository_trust::git_directories(repo) {
        Ok(dirs) => dirs,
        Err(err) => {
            return Some(format!(
                "Could not resolve git directory for paused rebase state: {}",
                err.message()
            ));
        }
    };
    let cherry_pick_head_exists = private_dir.join("CHERRY_PICK_HEAD").exists();

    match state.pause_reason {
        RebasePauseReason::Conflict => {
            if current_head != state.paused_head {
                return Some(
                    "HEAD moved outside Waylode while the rebase was paused on a conflict. Abort rebase to clean up the saved state."
                        .into(),
                );
            }
            let expects_cherry_pick_head = state
                .steps
                .get(state.current_index)
                .map(|step| {
                    matches!(
                        step.action,
                        RebaseActionKind::Pick
                            | RebaseActionKind::Reword(_)
                            | RebaseActionKind::Edit
                    )
                })
                .unwrap_or(false);
            if expects_cherry_pick_head && !cherry_pick_head_exists {
                return Some(
                    "CHERRY_PICK_HEAD was cleared outside Waylode while the rebase was paused on a conflict. Abort rebase to clean up the saved state."
                        .into(),
                );
            }
        }
        RebasePauseReason::ExecFailed => {
            if current_head != state.paused_head {
                return Some(
                    "HEAD moved outside Waylode while the rebase was paused on a failed exec step. Abort rebase to clean up the saved state."
                        .into(),
                );
            }
        }
        RebasePauseReason::Edit => {
            // During Edit, HEAD is expected to move as the user amends or adds
            // commits, but switching onto a named branch externally invalidates
            // the detached rebase session.
            if let Ok(Some(branch)) = symbolic_ref_target(repo, "HEAD") {
                if !branch.trim().is_empty() {
                    return Some(
                        "Checked out a branch outside Waylode while the rebase was paused for edit. Abort rebase to clean up the saved state."
                            .into(),
                    );
                }
            }
        }
    }
    None
}

/// Starts a new interactive rebase sequence under the caller's repository
/// mutation lock.
pub(crate) fn start_rebase_sequence(
    repo: &Path,
    onto_commit: &str,
    steps: &[RebaseStep],
) -> Result<(), CommandError> {
    validate_oid_or_revision(onto_commit)?;
    if steps.is_empty() {
        return Err("Rebase sequence is empty".into());
    }
    if state_path(repo)?.exists() {
        return Err("A Waylode rebase is already in progress in this worktree".into());
    }
    if let Some(op) = crate::engine::repo_op::detect_kind(repo)? {
        return Err(format!(
            "Cannot start a rebase while a {} is already in progress",
            op.label()
        )
        .into());
    }

    GitWriter::refuse_fixture_identity(repo, false)?;
    validate_rebase_plan(steps)?;
    for step in steps {
        match &step.action {
            RebaseActionKind::Exec(cmd) => {
                if cmd.trim().is_empty() {
                    return Err("Rebase exec step command must not be empty".into());
                }
                if cmd.contains('\0') {
                    return Err("Rebase exec step command must not contain NUL bytes".into());
                }
            }
            _ => validate_oid_or_revision(&step.commit_id)?,
        }
    }

    let dirty = git_text(repo, &["status", "--porcelain"])?;
    if !dirty.trim().is_empty() {
        return Err("Working tree has uncommitted changes; commit or stash before rebasing".into());
    }

    let original_head = git_text(repo, &["rev-parse", "HEAD"])?.trim().to_string();
    require_plan_covers_range(repo, onto_commit, &original_head, steps)?;
    let original_branch = crate::engine::git_reader::head_branch(repo)?;
    let onto_oid = git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{onto_commit}^{{commit}}"),
        ],
    )?
    .trim()
    .to_string();

    git_text(repo, &["checkout", "--detach", &onto_oid])?;

    let state = RebaseSequencerState {
        version: STATE_SCHEMA_VERSION,
        original_branch,
        original_head,
        onto_commit: onto_oid,
        steps: steps.to_vec(),
        current_index: 0,
        pause_reason: RebasePauseReason::Conflict,
        paused_head: String::new(),
        last_output: None,
        last_exit_code: None,
    };

    run_steps_from(repo, state).map(|_| ())
}

/// Resumes a paused Waylode-managed rebase (called under `repo_mutation_lock`).
pub(crate) fn continue_rebase(repo: &Path) -> Result<String, CommandError> {
    let mut state = read_state(repo)?
        .ok_or_else(|| CommandError::from("No Waylode-managed rebase is in progress."))?;
    if let Some(reason) = stale_state_reason(repo, &state) {
        return Err(reason.into());
    }
    let (_, conflicted_total) = crate::engine::repo_op::conflicted_paths(repo)?;
    if conflicted_total > 0 {
        return Err(format!(
            "Cannot continue rebase while {conflicted_total} file{} still ha{} conflict markers.",
            if conflicted_total == 1 { "" } else { "s" },
            if conflicted_total == 1 { "s" } else { "ve" },
        )
        .into());
    }

    match state.pause_reason {
        RebasePauseReason::Conflict => {
            // Integrity check on staged conflict resolutions, matching repo_op.rs.
            git_text(repo, &[
                "-c",
                "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab,-indent-with-non-tab,-tab-in-indent,cr-at-eol",
                "diff",
                "--cached",
                "--check",
                "--no-ext-diff",
                "--no-color",
            ])
            .map_err(|error| {
                error.wrap(|error| {
                    format!(
                        "Cannot continue: the staged integrity check failed. Review the staged changes. {error}"
                    )
                })
            })?;

            let step = state.steps[state.current_index].clone();
            match &step.action {
                RebaseActionKind::Pick => {
                    git_text(repo, &["cherry-pick", "--continue", "--no-edit"])?;
                }
                RebaseActionKind::Reword(new_msg) => {
                    git_text(repo, &["cherry-pick", "--continue", "--no-edit"])?;
                    let original = git_text(repo, &["log", "-1", "--format=%B", &step.commit_id])?;
                    let message = reworded_message(&original, new_msg);
                    GitWriter::commit_inner(repo, &message, true)?;
                }
                RebaseActionKind::Edit => {
                    git_text(repo, &["cherry-pick", "--continue", "--no-edit"])?;
                    // After resolving a conflict on an `edit` step, pause for
                    // the requested edit before advancing to the next step.
                    state.pause_reason = RebasePauseReason::Edit;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = None;
                    state.last_exit_code = None;
                    write_state(repo, &state)?;
                    return Ok("Resolved conflict on edit step; paused for edit.".into());
                }
                RebaseActionKind::Fixup => {
                    git_text(repo, &["commit", "--amend", "--no-edit"])?;
                }
                RebaseActionKind::Squash(custom_msg) => {
                    let message =
                        compose_squash_message(repo, &step.commit_id, custom_msg.as_deref())?;
                    GitWriter::commit_inner(repo, &message, true)?;
                }
                RebaseActionKind::Drop | RebaseActionKind::Exec(_) => {}
            }
            state.current_index += 1;
            state.last_output = None;
            state.last_exit_code = None;
            run_steps_from(repo, state)
        }
        RebasePauseReason::Edit => {
            state.current_index += 1;
            state.last_output = None;
            state.last_exit_code = None;
            run_steps_from(repo, state)
        }
        RebasePauseReason::ExecFailed => {
            // Retry the failed exec step at `current_index`.
            state.last_output = None;
            state.last_exit_code = None;
            run_steps_from(repo, state)
        }
    }
}

/// Skips the current paused step and resumes remaining steps (called under
/// `repo_mutation_lock`).
pub(crate) fn skip_rebase_step(repo: &Path) -> Result<String, CommandError> {
    let mut state = read_state(repo)?
        .ok_or_else(|| CommandError::from("No Waylode-managed rebase is in progress."))?;
    if let Some(reason) = stale_state_reason(repo, &state) {
        return Err(reason.into());
    }

    if state.pause_reason == RebasePauseReason::Conflict {
        let (private_dir, _) = crate::repository_trust::git_directories(repo)?;
        if private_dir.join("CHERRY_PICK_HEAD").exists() {
            git_text(repo, &["cherry-pick", "--abort"])?;
        } else {
            // `cherry-pick -n` leaves no CHERRY_PICK_HEAD; clear unmerged index
            // and working tree changes back to HEAD.
            git_text(repo, &["reset", "--hard", "HEAD"])?;
        }
    }

    state.current_index += 1;
    state.last_output = None;
    state.last_exit_code = None;
    run_steps_from(repo, state)
}

/// Aborts a Waylode-managed rebase, restoring `original_branch` or
/// `original_head` and removing `waylode-rebase-state.json` (called under
/// `repo_mutation_lock`).
pub(crate) fn abort_rebase(repo: &Path) -> Result<String, CommandError> {
    let (private_dir, _) = crate::repository_trust::git_directories(repo)?;
    let state_result = read_state(repo);

    if private_dir.join("CHERRY_PICK_HEAD").exists() {
        if let Err(err) = git_text(repo, &["cherry-pick", "--abort"]) {
            log::warn!(
                target: "engine",
                "rebase abort: cherry-pick --abort failed in {}: {}",
                repo.display(),
                err.message()
            );
        }
    }

    match state_result {
        Ok(Some(state)) => {
            let restore_target = state
                .original_branch
                .as_deref()
                .unwrap_or(&state.original_head);
            git_text(repo, &["checkout", "-f", restore_target])?;
            remove_state(repo)?;
            Ok(format!("Rebase aborted; restored {restore_target}."))
        }
        Ok(None) => Ok("No Waylode-managed rebase state found.".into()),
        Err(_) => {
            // Corrupt/unreadable state file: remove it so the user is never stranded.
            remove_state(repo)?;
            Ok("Removed corrupt Waylode rebase state file.".into())
        }
    }
}

fn current_head_oid(repo: &Path) -> Result<String, CommandError> {
    Ok(git_text(repo, &["rev-parse", "HEAD"])?.trim().to_string())
}

fn compose_squash_message(
    repo: &Path,
    squashed_commit_id: &str,
    custom_msg: Option<&str>,
) -> Result<String, CommandError> {
    if let Some(msg) = custom_msg {
        if !msg.trim().is_empty() {
            return Ok(msg.to_string());
        }
    }
    let previous = git_text(repo, &["log", "-1", "--format=%B", "HEAD"])?;
    let squashed = git_text(repo, &["log", "-1", "--format=%B", squashed_commit_id])?;
    let prev_trimmed = previous.trim_end();
    let squashed_trimmed = squashed.trim_end();
    match (prev_trimmed.is_empty(), squashed_trimmed.is_empty()) {
        (true, true) => Ok(String::new()),
        (false, true) => Ok(prev_trimmed.to_string()),
        (true, false) => Ok(squashed_trimmed.to_string()),
        (false, false) => Ok(format!("{prev_trimmed}\n\n{squashed_trimmed}")),
    }
}

fn run_exec_command(
    repo: &Path,
    cmd_str: &str,
) -> Result<crate::engine::process::BoundedRun, CommandError> {
    crate::repository_trust::require(repo)?;

    #[cfg(target_os = "windows")]
    let mut child = {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd_str]);
        c
    };

    #[cfg(not(target_os = "windows"))]
    let mut child = {
        let mut c = Command::new("sh");
        c.args(["-c", cmd_str]);
        c
    };

    child.current_dir(repo);
    crate::engine::process::run_bounded_capped(
        child,
        "rebase exec",
        REBASE_EXEC_TIMEOUT,
        None,
        REBASE_EXEC_OUTPUT_CAP,
    )
}

fn run_steps_from(repo: &Path, mut state: RebaseSequencerState) -> Result<String, CommandError> {
    while state.current_index < state.steps.len() {
        let step = state.steps[state.current_index].clone();
        match &step.action {
            RebaseActionKind::Drop => {
                state.current_index += 1;
            }
            RebaseActionKind::Pick => {
                let run = git_captured(repo, &["cherry-pick", &step.commit_id])?;
                if !run.success {
                    state.pause_reason = RebasePauseReason::Conflict;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = bound_output(&run.stdout, &run.stderr);
                    state.last_exit_code = Some(run.status_code);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on conflict at step {} of {}.",
                        state.current_index + 1,
                        state.steps.len()
                    ));
                }
                state.current_index += 1;
            }
            RebaseActionKind::Edit => {
                let run = git_captured(repo, &["cherry-pick", &step.commit_id])?;
                if !run.success {
                    state.pause_reason = RebasePauseReason::Conflict;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = bound_output(&run.stdout, &run.stderr);
                    state.last_exit_code = Some(run.status_code);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on conflict at edit step {} of {}.",
                        state.current_index + 1,
                        state.steps.len()
                    ));
                }
                state.pause_reason = RebasePauseReason::Edit;
                state.paused_head = current_head_oid(repo)?;
                state.last_output = None;
                state.last_exit_code = None;
                write_state(repo, &state)?;
                return Ok(format!(
                    "Rebase paused for edit at step {} of {}.",
                    state.current_index + 1,
                    state.steps.len()
                ));
            }
            RebaseActionKind::Reword(new_msg) => {
                let run = git_captured(repo, &["cherry-pick", &step.commit_id])?;
                if !run.success {
                    state.pause_reason = RebasePauseReason::Conflict;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = bound_output(&run.stdout, &run.stderr);
                    state.last_exit_code = Some(run.status_code);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on conflict at reword step {} of {}.",
                        state.current_index + 1,
                        state.steps.len()
                    ));
                }
                let original = git_text(repo, &["log", "-1", "--format=%B", &step.commit_id])?;
                let message = reworded_message(&original, new_msg);
                GitWriter::commit_inner(repo, &message, true)?;
                state.current_index += 1;
            }
            RebaseActionKind::Fixup => {
                let run = git_captured(repo, &["cherry-pick", "-n", &step.commit_id])?;
                if !run.success {
                    state.pause_reason = RebasePauseReason::Conflict;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = bound_output(&run.stdout, &run.stderr);
                    state.last_exit_code = Some(run.status_code);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on conflict at fixup step {} of {}.",
                        state.current_index + 1,
                        state.steps.len()
                    ));
                }
                git_text(repo, &["commit", "--amend", "--no-edit"])?;
                state.current_index += 1;
            }
            RebaseActionKind::Squash(custom_msg) => {
                let run = git_captured(repo, &["cherry-pick", "-n", &step.commit_id])?;
                if !run.success {
                    state.pause_reason = RebasePauseReason::Conflict;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = bound_output(&run.stdout, &run.stderr);
                    state.last_exit_code = Some(run.status_code);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on conflict at squash step {} of {}.",
                        state.current_index + 1,
                        state.steps.len()
                    ));
                }
                let message = compose_squash_message(repo, &step.commit_id, custom_msg.as_deref())?;
                GitWriter::commit_inner(repo, &message, true)?;
                state.current_index += 1;
            }
            RebaseActionKind::Exec(cmd) => match run_exec_command(repo, cmd) {
                Ok(output) if output.success => {
                    state.current_index += 1;
                }
                Ok(output) => {
                    state.pause_reason = RebasePauseReason::ExecFailed;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = bound_output(&output.stdout, &output.stderr);
                    state.last_exit_code = Some(output.status_code);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on failed exec step {} of {} (exit {}).",
                        state.current_index + 1,
                        state.steps.len(),
                        output.status_code
                    ));
                }
                Err(err) => {
                    state.pause_reason = RebasePauseReason::ExecFailed;
                    state.paused_head = current_head_oid(repo)?;
                    state.last_output = Some(err.message().to_string());
                    state.last_exit_code = Some(1);
                    write_state(repo, &state)?;
                    return Ok(format!(
                        "Rebase paused on failed exec step {} of {}.",
                        state.current_index + 1,
                        state.steps.len()
                    ));
                }
            },
        }
    }

    finalize_rebase(repo, &state)?;
    Ok("Rebase completed.".into())
}

fn finalize_rebase(repo: &Path, state: &RebaseSequencerState) -> Result<(), CommandError> {
    if let Some(ref branch) = state.original_branch {
        git_text(repo, &["branch", "-f", branch, "HEAD"])?;
        if let Err(checkout_err) = git_text(repo, &["checkout", branch]) {
            if git_text(repo, &["checkout", branch]).is_err() {
                let _ = remove_state(repo);
                return Err(checkout_err.wrap(|checkout_err| {
                    format!(
                        "rebase was applied to '{branch}', but working-tree checkout failed: \
                         {checkout_err}"
                    )
                }));
            }
        }
    }
    remove_state(repo)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::repo_op::{detect, run_action_with, OperationAction, OperationKind};
    use crate::test_support::{git_in, trust_repo};

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git_in(p, &["init", "-q", "-b", "main", "."]);
        git_in(p, &["config", "user.email", "t@gitpulse.local"]);
        git_in(p, &["config", "user.name", "Tester"]);
        trust_repo(p);
        dir
    }

    fn commit_file(repo: &Path, name: &str, content: &str, msg: &str) -> String {
        std::fs::write(repo.join(name), content).unwrap();
        git_in(repo, &["add", name]);
        git_in(repo, &["commit", "-qm", msg]);
        git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    fn head_msg(repo: &Path) -> String {
        git_text(repo, &["log", "-1", "--format=%B", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn list_rebase_commits_returns_more_than_12_commits_oldest_first() {
        let dir = init_repo();
        let p = dir.path();
        let base = commit_file(p, "base.txt", "base\n", "base");
        let mut expected = Vec::new();
        for i in 1..=30 {
            let oid = commit_file(
                p,
                &format!("f{i}.txt"),
                &format!("v{i}\n"),
                &format!("commit {i}"),
            );
            expected.push((oid, format!("commit {i}")));
        }
        let listed = list_rebase_commits(p.to_str().unwrap(), &base).unwrap();
        assert_eq!(listed.len(), 30);
        assert_eq!(listed[0].id, expected[0].0);
        assert_eq!(listed[0].summary, "commit 1");
        assert_eq!(listed[29].id, expected[29].0);
        assert_eq!(listed[29].summary, "commit 30");
    }

    #[test]
    fn conflict_pauses_then_continues_to_completion() {
        let dir = init_repo();
        let p = dir.path();
        commit_file(p, "shared.txt", "base\n", "base");
        git_in(p, &["checkout", "-qb", "feature"]);
        let c1 = commit_file(p, "shared.txt", "feature-1\n", "feature 1");
        let c2 = commit_file(p, "other.txt", "other\n", "feature 2");
        git_in(p, &["checkout", "-q", "main"]);
        let main_tip = commit_file(p, "shared.txt", "main-change\n", "main change");
        git_in(p, &["checkout", "-q", "feature"]);

        let steps = vec![
            RebaseStep {
                commit_id: c1.clone(),
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: c2.clone(),
                action: RebaseActionKind::Pick,
            },
        ];
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &main_tip, &steps).unwrap();

        // Paused on conflict at step 1 of 2 with CHERRY_PICK_HEAD intact.
        let (private_dir, _) = crate::repository_trust::git_directories(p).unwrap();
        assert!(private_dir.join(STATE_FILE_NAME).exists());
        assert!(private_dir.join("CHERRY_PICK_HEAD").exists());

        let op = detect(p).unwrap().expect("paused rebase must be detected");
        assert_eq!(op.kind, OperationKind::Rebase);
        assert_eq!(op.current_step, Some(1));
        assert_eq!(op.total_steps, Some(2));
        assert_eq!(op.head_ref.as_deref(), Some("feature"));
        assert_eq!(op.pause_reason, Some(RebasePauseReason::Conflict));
        assert_eq!(op.waylode_managed, Some(true));
        assert_eq!(op.conflicted_total, 1);
        assert!(!op.allows(OperationAction::Continue));

        // Resolve conflict and stage.
        std::fs::write(p.join("shared.txt"), "resolved\n").unwrap();
        git_in(p, &["add", "shared.txt"]);

        let op_ready = detect(p).unwrap().unwrap();
        assert!(op_ready.allows(OperationAction::Continue));

        run_action_with(p.to_str().unwrap(), OperationAction::Continue, |_| Ok(())).unwrap();

        assert!(!private_dir.join(STATE_FILE_NAME).exists());
        assert!(detect(p).unwrap().is_none());
        let branch = git_text(p, &["symbolic-ref", "--short", "HEAD"]).unwrap();
        assert_eq!(branch.trim(), "feature");
        assert_eq!(
            std::fs::read_to_string(p.join("shared.txt")).unwrap(),
            "resolved\n"
        );
        assert!(p.join("other.txt").exists());
    }

    #[test]
    fn conflict_skip_and_abort_work_cleanly() {
        let dir = init_repo();
        let p = dir.path();
        commit_file(p, "shared.txt", "base\n", "base");
        git_in(p, &["checkout", "-qb", "feature"]);
        let c1 = commit_file(p, "shared.txt", "feature-1\n", "feature 1");
        let c2 = commit_file(p, "other.txt", "other\n", "feature 2");
        let orig_feature = c2.clone();
        git_in(p, &["checkout", "-q", "main"]);
        let main_tip = commit_file(p, "shared.txt", "main-change\n", "main change");
        git_in(p, &["checkout", "-q", "feature"]);

        let steps = vec![
            RebaseStep {
                commit_id: c1,
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: c2,
                action: RebaseActionKind::Pick,
            },
        ];

        // First test Abort: restores feature branch and deletes state file.
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &main_tip, &steps).unwrap();
        run_action_with(p.to_str().unwrap(), OperationAction::Abort, |_| Ok(())).unwrap();
        assert!(detect(p).unwrap().is_none());
        assert_eq!(
            git_text(p, &["rev-parse", "HEAD"]).unwrap().trim(),
            orig_feature
        );
        assert_eq!(
            git_text(p, &["symbolic-ref", "--short", "HEAD"])
                .unwrap()
                .trim(),
            "feature"
        );

        // Now test Skip: skips c1 and replays c2.
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &main_tip, &steps).unwrap();
        run_action_with(p.to_str().unwrap(), OperationAction::Skip, |_| Ok(())).unwrap();
        assert!(detect(p).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(p.join("shared.txt")).unwrap(),
            "main-change\n"
        );
        assert!(p.join("other.txt").exists());
    }

    #[test]
    fn edit_step_pauses_and_resumes_after_amend() {
        let dir = init_repo();
        let p = dir.path();
        let base = commit_file(p, "a.txt", "base\n", "base");
        let c1 = commit_file(p, "b.txt", "b1\n", "first");
        let c2 = commit_file(p, "c.txt", "c1\n", "second");

        let steps = vec![
            RebaseStep {
                commit_id: c1,
                action: RebaseActionKind::Edit,
            },
            RebaseStep {
                commit_id: c2,
                action: RebaseActionKind::Pick,
            },
        ];
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &base, &steps).unwrap();

        let op = detect(p).unwrap().expect("paused for edit");
        assert_eq!(op.pause_reason, Some(RebasePauseReason::Edit));
        assert_eq!(op.current_step, Some(1));
        assert_eq!(op.total_steps, Some(2));
        assert!(op.allows(OperationAction::Continue));

        // User amends commit 1.
        std::fs::write(p.join("b.txt"), "b1-edited\n").unwrap();
        git_in(p, &["add", "b.txt"]);
        git_in(p, &["commit", "--amend", "--no-edit"]);

        run_action_with(p.to_str().unwrap(), OperationAction::Continue, |_| Ok(())).unwrap();
        assert!(detect(p).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(p.join("b.txt")).unwrap(),
            "b1-edited\n"
        );
        assert!(p.join("c.txt").exists());
    }

    #[test]
    fn exec_step_pauses_on_failure_and_resumes_when_fixed() {
        let dir = init_repo();
        let p = dir.path();
        let base = commit_file(p, "a.txt", "base\n", "base");
        let c1 = commit_file(p, "b.txt", "b\n", "first");
        let c2 = commit_file(p, "c.txt", "c\n", "second");

        let steps = vec![
            RebaseStep {
                commit_id: c1,
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: String::new(),
                action: RebaseActionKind::Exec("test -f ready.flag".into()),
            },
            RebaseStep {
                commit_id: c2,
                action: RebaseActionKind::Pick,
            },
        ];
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &base, &steps).unwrap();

        let op = detect(p).unwrap().expect("paused on exec failure");
        assert_eq!(op.pause_reason, Some(RebasePauseReason::ExecFailed));
        assert_eq!(op.current_step, Some(2));
        assert_eq!(op.total_steps, Some(3));
        assert_eq!(op.last_exit_code, Some(1));

        // Fix condition and retry via Continue.
        std::fs::write(p.join("ready.flag"), "ok\n").unwrap();
        run_action_with(p.to_str().unwrap(), OperationAction::Continue, |_| Ok(())).unwrap();
        assert!(detect(p).unwrap().is_none());
        assert!(p.join("c.txt").exists());
    }

    #[test]
    fn squash_with_custom_and_default_messages() {
        let dir = init_repo();
        let p = dir.path();
        let base = commit_file(p, "a.txt", "base\n", "base");
        let c1 = commit_file(p, "b.txt", "b\n", "first commit");
        let c2 = commit_file(p, "c.txt", "c\n", "second commit");

        // Custom message
        let steps_custom = vec![
            RebaseStep {
                commit_id: c1.clone(),
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: c2.clone(),
                action: RebaseActionKind::Squash(Some("combined custom title".into())),
            },
        ];
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &base, &steps_custom).unwrap();
        assert_eq!(head_msg(p), "combined custom title");

        // Default message (None) combines previous + squashed commit messages
        let base2 = git_text(p, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let d1 = commit_file(p, "d1.txt", "1\n", "part one");
        let d2 = commit_file(p, "d2.txt", "2\n", "part two");
        let steps_default = vec![
            RebaseStep {
                commit_id: d1,
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: d2,
                action: RebaseActionKind::Squash(None),
            },
        ];
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &base2, &steps_default).unwrap();
        assert_eq!(head_msg(p), "part one\n\npart two");
    }

    #[test]
    fn stale_state_is_detected_and_abortable() {
        let dir = init_repo();
        let p = dir.path();
        commit_file(p, "shared.txt", "base\n", "base");
        git_in(p, &["checkout", "-qb", "feature"]);
        let c1 = commit_file(p, "shared.txt", "feature-1\n", "feature 1");
        git_in(p, &["checkout", "-q", "main"]);
        let main_tip = commit_file(p, "shared.txt", "main-change\n", "main change");
        git_in(p, &["checkout", "-q", "feature"]);

        let steps = vec![RebaseStep {
            commit_id: c1,
            action: RebaseActionKind::Pick,
        }];
        GitWriter::execute_rebase_sequence(p.to_str().unwrap(), &main_tip, &steps).unwrap();

        // External CLI clears CHERRY_PICK_HEAD unexpectedly.
        git_in(p, &["cherry-pick", "--abort"]);

        let op = detect(p)
            .unwrap()
            .expect("stale state must still be detected");
        assert_eq!(op.stale_state, Some(true));
        assert_eq!(op.available, vec![OperationAction::Abort]);
        assert!(!op.warnings.is_empty());

        run_action_with(p.to_str().unwrap(), OperationAction::Abort, |_| Ok(())).unwrap();
        assert!(detect(p).unwrap().is_none());
    }
}
