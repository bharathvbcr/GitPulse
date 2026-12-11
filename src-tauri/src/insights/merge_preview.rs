//! Path-scoped, quarantined three-way merge preview for pending edits.
//!
//! `collision-guard` reads uncommitted `git status` across worktrees, which
//! drops a sibling lane as soon as it commits. This module checks the case
//! that survives a commit: given a pending edit to `target` in this worktree,
//! would the post-edit file merge cleanly against each diverged sibling
//! worktree that committed changes to `target`?
//!
//! Every merge runs in a private [`ScratchDir`] using `git merge-file -q` and
//! never writes an object to `.git/objects`. Partial clones are refused via
//! [`refuse_partial_clone`] before any blob or tree read, and every git
//! invocation is bounded by both the remaining hook budget and a per-sibling
//! sub-deadline.

use crate::engine::git_cli::{
    git_captured_timeout, git_captured_timeout_capped, git_captured_with_stdin_timeout,
    without_lazy_fetch,
};
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{refuse_partial_clone, ScratchDir};
use crate::engine::process::is_run_timeout;
use crate::engine::worktree::{self, WorktreeInfo};
use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
use crate::insights::entity_collision::MAX_INCOMING_FILE_BYTES;
use crate::insights::MAX_COLLISION_SCANS;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// Upper bound on time spent previewing any single diverged sibling HEAD, so
/// one slow sibling cannot starve the remaining siblings or exhaust the hook
/// deadline.
const PER_SIBLING_BUDGET_CAP: Duration = Duration::from_secs(2);

/// Minimum share given to a sibling when subdividing the remaining hook budget,
/// clamped to whatever overall time remains.
const PER_SIBLING_BUDGET_FLOOR: Duration = Duration::from_millis(250);

/// One text replacement inside a pending `Edit` / `MultiEdit` tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditReplacement {
    pub old_string: String,
    pub new_string: String,
    pub replace_all: bool,
}

/// The pending edit payload reconstructed from a `PreToolUse` hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingFileEdit {
    /// Full incoming file content (for example `Write` / `write_file`).
    WholeContent(String),
    /// Sequential search-and-replace operations (for example `Edit` / `MultiEdit`).
    Replacements(Vec<EditReplacement>),
    /// The tool payload cannot be reconstructed into post-edit file content
    /// (for example `NotebookEdit` or an edit missing `old_string`/`new_string`).
    Unreconstructable(String),
}

/// Result of simulating a three-way merge against one diverged sibling that
/// committed changes to the target path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommittedSiblingOutcome {
    /// `git merge-file` exited `0` (clean textual merge, no conflict markers).
    Clean,
    /// Three-way merge produced textual conflict markers or a modify/delete conflict.
    Conflict { reason: String },
    /// Preview could not run for this sibling (binary file, > 4 MiB, unreconstructable
    /// edit, timeout, or git error) — caller must escalate safely to `Ask`.
    FallbackAsk { reason: String, timed_out: bool },
}

/// One diverged sibling worktree that committed changes to `target`, paired
/// with its three-way merge preview outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedSiblingPreview {
    pub worktree: String,
    pub branch: String,
    pub head: String,
    pub outcome: CommittedSiblingOutcome,
}

/// Aggregate result of previewing a pending edit against all diverged sibling
/// worktrees in the repository family.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommittedMergePreview {
    /// Diverged siblings that committed changes to `target` (or timed out
    /// while being checked).
    pub siblings: Vec<CommittedSiblingPreview>,
    /// Non-empty when coverage was incomplete (partial clone refusal, timeout,
    /// worktree cap, or listing failure). Merged into `CollisionFacts.partial`.
    pub partial: String,
}

impl CommittedMergePreview {
    /// True if any diverged sibling reported a textual conflict or requires a
    /// safe fallback `Ask`.
    pub fn requires_ask(&self) -> bool {
        self.siblings.iter().any(|s| {
            matches!(
                s.outcome,
                CommittedSiblingOutcome::Conflict { .. }
                    | CommittedSiblingOutcome::FallbackAsk { .. }
            )
        })
    }

    /// True if at least one diverged sibling committed changes to `target` and
    /// every preview merged cleanly without conflict markers.
    pub fn all_clean(&self) -> bool {
        !self.siblings.is_empty()
            && self
                .siblings
                .iter()
                .all(|s| matches!(s.outcome, CommittedSiblingOutcome::Clean))
    }
}

/// Runs a read-only, path-scoped three-way merge preview for a pending edit to
/// `target` in `repo` against every diverged sibling worktree that committed
/// changes to `target`.
///
/// Writes zero objects to `.git/objects` and cleans up its private scratch
/// directory on drop. Never returns silently on a partial clone or timeout:
/// gaps are recorded in [`CommittedMergePreview::partial`].
pub fn preview_committed_merge(
    repo: &Path,
    here: &Path,
    target: &str,
    edit: &PendingFileEdit,
    budget: Duration,
) -> CommittedMergePreview {
    let mut out = CommittedMergePreview::default();
    if target.is_empty() {
        return out;
    }
    let started = Instant::now();
    let overall_deadline = started.checked_add(budget).unwrap_or(started);
    if budget.is_zero() {
        out.partial = "committed merge preview timed out before starting".into();
        return out;
    }

    let repo_str = repo.to_string_lossy();
    let list = match worktree::list_worktrees_lite(&repo_str) {
        Ok(list) => list,
        Err(err) => {
            out.partial = format!(
                "committed merge preview could not list worktrees ({})",
                err.message()
            );
            return out;
        }
    };

    let mut partial_notes: Vec<String> = Vec::new();
    let truncated_count = list.len().saturating_sub(MAX_COLLISION_SCANS);
    if truncated_count > 0 {
        partial_notes.push(format!(
            "{truncated_count} worktree(s) were not checked for committed merge conflicts"
        ));
    }

    let capped: Vec<&WorktreeInfo> = list.iter().take(MAX_COLLISION_SCANS).collect();
    let our_head = capped
        .iter()
        .find(|wt| !wt.is_bare && same_worktree_path(Path::new(&wt.path), repo))
        .and_then(|wt| is_full_oid(&wt.head).then(|| wt.head.clone()));

    let our_head = match our_head {
        Some(oid) => oid,
        None => match resolve_head_oid(repo, overall_deadline) {
            Ok(Some(oid)) => oid,
            // Unborn HEAD (no commits yet): no common merge-base exists with siblings,
            // and siblings cannot have diverged from our commits.
            Ok(None) => {
                out.partial = partial_notes.join("; ");
                return out;
            }
            Err(reason) => {
                partial_notes.push(format!(
                    "committed merge preview could not resolve HEAD ({reason})"
                ));
                out.partial = partial_notes.join("; ");
                return out;
            }
        },
    };

    let diverged: Vec<&WorktreeInfo> = capped
        .into_iter()
        .filter(|wt| {
            !wt.is_bare
                && is_full_oid(&wt.head)
                && wt.head != our_head
                && !same_worktree_path(Path::new(&wt.path), repo)
                && !same_worktree_path(Path::new(&wt.path), here)
        })
        .collect();

    if diverged.is_empty() {
        out.partial = partial_notes.join("; ");
        return out;
    }

    // Refuse partial clones before any merge-base, diff-tree, or cat-file read
    // so Git never triggers lazy blob fetches.
    if let Err(reason) = refuse_partial_clone(repo) {
        partial_notes.push(format!(
            "committed merge preview skipped: {}",
            reason.message()
        ));
        out.partial = partial_notes.join("; ");
        return out;
    }

    // Lazily constructed candidate post-edit content (computed at most once,
    // only after we confirm at least one diverged sibling touched `target`).
    let mut candidate: Option<Result<Vec<u8>, String>> = None;
    // Cache per unique sibling HEAD OID so two worktrees on the same commit
    // pay for only one merge-base / diff-tree / merge-file run.
    let mut head_cache: HashMap<String, Option<CommittedSiblingOutcome>> = HashMap::new();
    let mut timed_out_count: usize = 0;

    let unique_heads: usize = {
        let mut seen = std::collections::HashSet::new();
        diverged.iter().filter(|wt| seen.insert(&wt.head)).count()
    };
    let mut processed_unique: usize = 0;

    without_lazy_fetch(|| {
        for wt in diverged {
            let outcome = if let Some(cached) = head_cache.get(&wt.head) {
                cached.clone()
            } else {
                let remaining_unique = unique_heads.saturating_sub(processed_unique).max(1);
                processed_unique += 1;

                let remaining_overall = overall_deadline.saturating_duration_since(Instant::now());
                let computed = if remaining_overall.is_zero() {
                    timed_out_count += 1;
                    Some(CommittedSiblingOutcome::FallbackAsk {
                        reason: "committed merge preview timed out before checking this sibling"
                            .into(),
                        timed_out: true,
                    })
                } else {
                    let fair_share = remaining_overall
                        .checked_div(remaining_unique as u32)
                        .unwrap_or(remaining_overall);
                    let sub_budget = fair_share
                        .max(PER_SIBLING_BUDGET_FLOOR)
                        .min(PER_SIBLING_BUDGET_CAP)
                        .min(remaining_overall);
                    let sibling_deadline = Instant::now()
                        .checked_add(sub_budget)
                        .unwrap_or(overall_deadline)
                        .min(overall_deadline);

                    let res = preview_one_head(
                        repo,
                        target,
                        &our_head,
                        &wt.head,
                        edit,
                        &mut candidate,
                        sibling_deadline,
                    );
                    if matches!(
                        res,
                        Some(CommittedSiblingOutcome::FallbackAsk {
                            timed_out: true,
                            ..
                        })
                    ) {
                        timed_out_count += 1;
                    }
                    res
                };
                head_cache.insert(wt.head.clone(), computed.clone());
                computed
            };

            if let Some(outcome) = outcome {
                out.siblings.push(CommittedSiblingPreview {
                    worktree: wt.path.clone(),
                    branch: wt.branch.clone().unwrap_or_default(),
                    head: wt.head.clone(),
                    outcome,
                });
            }
        }
    });

    if timed_out_count > 0 {
        partial_notes.push(format!(
            "committed merge preview timed out on {timed_out_count} diverged sibling(s)"
        ));
    }
    out.partial = partial_notes.join("; ");
    out
}

/// Evaluates one unique diverged sibling HEAD against our pending edit.
/// Returns `None` when the sibling did not commit changes to `target`.
fn preview_one_head(
    repo: &Path,
    target: &str,
    our_head: &str,
    sibling_head: &str,
    edit: &PendingFileEdit,
    candidate_slot: &mut Option<Result<Vec<u8>, String>>,
    deadline: Instant,
) -> Option<CommittedSiblingOutcome> {
    let base_oid = match resolve_merge_base(repo, our_head, sibling_head, deadline) {
        Ok(MergeBase::Commit(oid)) => oid,
        Ok(MergeBase::Unrelated) => {
            // Unrelated histories: if sibling_head holds `target`, there is no
            // common ancestor to merge against, so treat as a conflict.
            return match read_blob_at(repo, sibling_head, target, deadline) {
                Ok(BlobRead::Missing) => None,
                Ok(BlobRead::Present(_)) => Some(CommittedSiblingOutcome::Conflict {
                    reason: "sibling branch holds this file with unrelated commit history".into(),
                }),
                Err(BlobError::TimedOut) => Some(CommittedSiblingOutcome::FallbackAsk {
                    reason: "committed merge preview timed out reading sibling blob".into(),
                    timed_out: true,
                }),
                Err(BlobError::Skip(reason)) => Some(CommittedSiblingOutcome::FallbackAsk {
                    reason,
                    timed_out: false,
                }),
            };
        }
        Err(StepError::TimedOut) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason: "committed merge preview timed out resolving merge-base".into(),
                timed_out: true,
            });
        }
        Err(StepError::Failed(reason)) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason: format!("could not resolve merge-base: {reason}"),
                timed_out: false,
            });
        }
    };

    // Sibling is an ancestor of (or equal to) our HEAD: it has no commits
    // ahead of the merge-base.
    if base_oid == sibling_head {
        return None;
    }

    match sibling_changed_path(repo, &base_oid, sibling_head, target, deadline) {
        Ok(false) => return None,
        Ok(true) => {}
        Err(StepError::TimedOut) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason: "committed merge preview timed out checking sibling diff".into(),
                timed_out: true,
            });
        }
        Err(StepError::Failed(reason)) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason: format!("could not inspect sibling commit diff: {reason}"),
                timed_out: false,
            });
        }
    }

    // Sibling definitely committed changes to `target`. Construct candidate
    // post-edit content lazily and check size/binary constraints.
    let ours_bytes =
        match candidate_slot.get_or_insert_with(|| build_candidate_content(repo, target, edit)) {
            Ok(bytes) => bytes.as_slice(),
            Err(reason) => {
                return Some(CommittedSiblingOutcome::FallbackAsk {
                    reason: reason.clone(),
                    timed_out: false,
                });
            }
        };

    let base_bytes = match read_blob_at(repo, &base_oid, target, deadline) {
        Ok(BlobRead::Present(bytes)) => bytes,
        // Both sides added `target` since the merge-base: merge against an empty base.
        Ok(BlobRead::Missing) => Vec::new(),
        Err(BlobError::TimedOut) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason: "committed merge preview timed out reading merge-base blob".into(),
                timed_out: true,
            });
        }
        Err(BlobError::Skip(reason)) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason,
                timed_out: false,
            });
        }
    };

    let theirs_bytes = match read_blob_at(repo, sibling_head, target, deadline) {
        Ok(BlobRead::Present(bytes)) => bytes,
        // Sibling deleted `target` in its commits while we are editing it.
        Ok(BlobRead::Missing) => {
            return Some(CommittedSiblingOutcome::Conflict {
                reason: "sibling branch committed a deletion of this file (modify/delete conflict)"
                    .into(),
            });
        }
        Err(BlobError::TimedOut) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason: "committed merge preview timed out reading sibling blob".into(),
                timed_out: true,
            });
        }
        Err(BlobError::Skip(reason)) => {
            return Some(CommittedSiblingOutcome::FallbackAsk {
                reason,
                timed_out: false,
            });
        }
    };

    Some(run_merge_file_preview(
        repo,
        ours_bytes,
        &base_bytes,
        &theirs_bytes,
        deadline,
    ))
}

/// Runs `git merge-file -q -- <ours> <base> <theirs>` inside a private
/// [`ScratchDir`] that is removed on drop.
fn run_merge_file_preview(
    repo: &Path,
    ours: &[u8],
    base: &[u8],
    theirs: &[u8],
    deadline: Instant,
) -> CommittedSiblingOutcome {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return CommittedSiblingOutcome::FallbackAsk {
            reason: "committed merge preview timed out before running merge-file".into(),
            timed_out: true,
        };
    }

    let scratch = match ScratchDir::new() {
        Ok(dir) => dir,
        Err(err) => {
            return CommittedSiblingOutcome::FallbackAsk {
                reason: format!("could not create scratch directory for merge preview: {err}"),
                timed_out: false,
            };
        }
    };

    let ours_path = scratch.path().join("ours");
    let base_path = scratch.path().join("base");
    let theirs_path = scratch.path().join("theirs");
    for (path, bytes) in [
        (&ours_path, ours),
        (&base_path, base),
        (&theirs_path, theirs),
    ] {
        if let Err(err) = std::fs::write(path, bytes) {
            return CommittedSiblingOutcome::FallbackAsk {
                reason: format!("could not write scratch blob for merge preview: {err}"),
                timed_out: false,
            };
        }
    }

    let (Some(ours_s), Some(base_s), Some(theirs_s)) =
        (ours_path.to_str(), base_path.to_str(), theirs_path.to_str())
    else {
        return CommittedSiblingOutcome::FallbackAsk {
            reason: "scratch directory path is not valid UTF-8".into(),
            timed_out: false,
        };
    };

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return CommittedSiblingOutcome::FallbackAsk {
            reason: "committed merge preview timed out before running merge-file".into(),
            timed_out: true,
        };
    }

    match git_captured_timeout(
        repo,
        &["merge-file", "-q", "--", ours_s, base_s, theirs_s],
        remaining,
    ) {
        Ok(run) if run.cancelled => CommittedSiblingOutcome::FallbackAsk {
            reason: "committed merge preview was cancelled".into(),
            timed_out: true,
        },
        Ok(run) if run.success => CommittedSiblingOutcome::Clean,
        // `git merge-file` exits with the number of conflicts (1..=127) when
        // conflict markers are produced, and negative (255 / >= 128 on Unix)
        // on errors such as binary files.
        Ok(run) if (1..=127).contains(&run.status_code) => {
            let count = run.status_code;
            CommittedSiblingOutcome::Conflict {
                reason: format!(
                    "three-way merge preview produced {count} textual conflict{}",
                    if count == 1 { "" } else { "s" }
                ),
            }
        }
        Ok(run) => {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("git merge-file exited with status {}", run.status_code)
            } else {
                stderr
            };
            CommittedSiblingOutcome::FallbackAsk {
                reason: format!("three-way merge preview failed: {detail}"),
                timed_out: false,
            }
        }
        Err(err) if is_run_timeout(err.message()) => CommittedSiblingOutcome::FallbackAsk {
            reason: "committed merge preview timed out during git merge-file".into(),
            timed_out: true,
        },
        Err(err) => CommittedSiblingOutcome::FallbackAsk {
            reason: format!("could not run git merge-file: {}", err.message()),
            timed_out: false,
        },
    }
}

/// Constructs the candidate post-edit file content in memory, enforcing
/// [`MAX_INCOMING_FILE_BYTES`] and rejecting binary files.
pub(crate) fn build_candidate_content(
    repo: &Path,
    target: &str,
    edit: &PendingFileEdit,
) -> Result<Vec<u8>, String> {
    let working_path = repo.join(target);
    let existing_bytes = match read_bounded_nofollow(&working_path, MAX_INCOMING_FILE_BYTES) {
        Ok(bytes) => Some(bytes),
        Err(BoundedRead::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(BoundedRead::TooLarge | BoundedRead::Grew) => {
            return Err(format!(
                "file exceeds the {} MiB merge-preview limit",
                MAX_INCOMING_FILE_BYTES / (1024 * 1024)
            ));
        }
        Err(other) => {
            return Err(format!(
                "working file could not be read for merge preview ({other:?})"
            ));
        }
    };

    if let Some(bytes) = existing_bytes.as_deref() {
        if is_binary_bytes(bytes) {
            return Err("target file is binary, so three-way merge preview was skipped".into());
        }
    }

    match edit {
        PendingFileEdit::WholeContent(content) => {
            let bytes = content.as_bytes();
            if bytes.len() > MAX_INCOMING_FILE_BYTES {
                return Err(format!(
                    "incoming content exceeds the {} MiB merge-preview limit",
                    MAX_INCOMING_FILE_BYTES / (1024 * 1024)
                ));
            }
            if is_binary_bytes(bytes) {
                return Err(
                    "incoming content is binary, so three-way merge preview was skipped".into(),
                );
            }
            Ok(bytes.to_vec())
        }
        PendingFileEdit::Replacements(replacements) => {
            if replacements.is_empty() {
                return Err("edit payload carried no replacements to preview".into());
            }
            let Some(bytes) = existing_bytes else {
                return Err(
                    "working file does not exist on disk, so edit replacements cannot be applied"
                        .into(),
                );
            };
            let mut text = String::from_utf8(bytes).map_err(|_| {
                "target file is not valid UTF-8, so three-way merge preview was skipped".to_string()
            })?;
            for rep in replacements {
                if rep.old_string.is_empty() {
                    return Err("edit payload has an empty old_string".into());
                }
                if rep.replace_all {
                    if !text.contains(&rep.old_string) {
                        return Err("edit old_string was not found in the working file".into());
                    }
                    text = text.replace(&rep.old_string, &rep.new_string);
                } else {
                    let mut matches = text.match_indices(&rep.old_string);
                    let (Some((start, _)), None) = (matches.next(), matches.next()) else {
                        return Err(
                            "edit old_string was not found uniquely in the working file".into()
                        );
                    };
                    text.replace_range(start..start + rep.old_string.len(), &rep.new_string);
                }
                if text.len() > MAX_INCOMING_FILE_BYTES {
                    return Err(format!(
                        "post-edit content exceeds the {} MiB merge-preview limit",
                        MAX_INCOMING_FILE_BYTES / (1024 * 1024)
                    ));
                }
                if is_binary_bytes(text.as_bytes()) {
                    return Err(
                        "post-edit content contains binary data, so merge preview was skipped"
                            .into(),
                    );
                }
            }
            Ok(text.into_bytes())
        }
        PendingFileEdit::Unreconstructable(reason) => Err(reason.clone()),
    }
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.contains(&0)
}

enum StepError {
    TimedOut,
    Failed(String),
}

enum MergeBase {
    Commit(String),
    Unrelated,
}

fn resolve_head_oid(repo: &Path, deadline: Instant) -> Result<Option<String>, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("deadline exceeded".into());
    }
    let run = git_captured_timeout(
        repo,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        remaining,
    )
    .map_err(|e| e.into_message())?;
    if !run.success {
        return Ok(None);
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if is_full_oid(&oid) {
        Ok(Some(oid))
    } else {
        Ok(None)
    }
}

fn resolve_merge_base(
    repo: &Path,
    ours: &str,
    theirs: &str,
    deadline: Instant,
) -> Result<MergeBase, StepError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(StepError::TimedOut);
    }
    let run =
        git_captured_timeout(repo, &["merge-base", ours, theirs], remaining).map_err(|e| {
            if is_run_timeout(e.message()) {
                StepError::TimedOut
            } else {
                StepError::Failed(e.into_message())
            }
        })?;
    if run.cancelled {
        return Err(StepError::TimedOut);
    }
    if run.success {
        let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
        if is_full_oid(&oid) {
            return Ok(MergeBase::Commit(oid));
        }
        return Err(StepError::Failed(format!(
            "merge-base returned invalid object id {oid:?}"
        )));
    }
    // `git merge-base` exits 1 with empty stderr when two commits share no ancestor.
    if run.status_code == 1 && run.stderr.is_empty() {
        return Ok(MergeBase::Unrelated);
    }
    let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
    Err(StepError::Failed(if stderr.is_empty() {
        format!("git merge-base exited with status {}", run.status_code)
    } else {
        stderr
    }))
}

fn sibling_changed_path(
    repo: &Path,
    base_oid: &str,
    sibling_head: &str,
    target: &str,
    deadline: Instant,
) -> Result<bool, StepError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(StepError::TimedOut);
    }
    let run = git_captured_timeout(
        repo,
        &[
            "diff-tree",
            "-r",
            "--name-only",
            "-z",
            base_oid,
            sibling_head,
            "--",
            target,
        ],
        remaining,
    )
    .map_err(|e| {
        if is_run_timeout(e.message()) {
            StepError::TimedOut
        } else {
            StepError::Failed(e.into_message())
        }
    })?;
    if run.cancelled {
        return Err(StepError::TimedOut);
    }
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(StepError::Failed(if stderr.is_empty() {
            format!("git diff-tree exited with status {}", run.status_code)
        } else {
            stderr
        }));
    }
    Ok(run.stdout.iter().any(|&b| b != 0))
}

enum BlobRead {
    Missing,
    Present(Vec<u8>),
}

enum BlobError {
    TimedOut,
    Skip(String),
}

fn read_blob_at(
    repo: &Path,
    rev: &str,
    target: &str,
    deadline: Instant,
) -> Result<BlobRead, BlobError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(BlobError::TimedOut);
    }
    let spec = format!("{rev}:{target}");
    let stdin = format!("{spec}\n");
    let meta = git_captured_with_stdin_timeout(
        repo,
        &["cat-file", "--batch-check=%(objecttype) %(objectsize)"],
        stdin.as_bytes(),
        remaining,
    )
    .map_err(|e| {
        if is_run_timeout(e.message()) {
            BlobError::TimedOut
        } else {
            BlobError::Skip(format!(
                "could not inspect git blob {spec}: {}",
                e.message()
            ))
        }
    })?;
    if meta.cancelled {
        return Err(BlobError::TimedOut);
    }
    if !meta.success {
        return Err(BlobError::Skip(format!(
            "git cat-file --batch-check failed for {spec}"
        )));
    }
    let line = String::from_utf8_lossy(&meta.stdout).trim().to_string();
    if line.ends_with(" missing") {
        return Ok(BlobRead::Missing);
    }
    let Some((kind, size_str)) = line.split_once(' ') else {
        return Err(BlobError::Skip(format!(
            "unexpected cat-file metadata for {spec}: {line:?}"
        )));
    };
    if kind != "blob" {
        return Err(BlobError::Skip(format!(
            "committed entry at {target} is a {kind}, not a regular text blob"
        )));
    }
    let size: usize = size_str
        .parse()
        .map_err(|_| BlobError::Skip(format!("invalid blob size {size_str:?} for {spec}")))?;
    if size > MAX_INCOMING_FILE_BYTES {
        return Err(BlobError::Skip(format!(
            "committed blob at {target} exceeds the {} MiB merge-preview limit",
            MAX_INCOMING_FILE_BYTES / (1024 * 1024)
        )));
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(BlobError::TimedOut);
    }
    let run = git_captured_timeout_capped(
        repo,
        &["cat-file", "blob", &spec],
        remaining,
        MAX_INCOMING_FILE_BYTES + 1,
    )
    .map_err(|e| {
        if is_run_timeout(e.message()) {
            BlobError::TimedOut
        } else {
            BlobError::Skip(format!("could not read git blob {spec}: {}", e.message()))
        }
    })?;
    if run.cancelled {
        return Err(BlobError::TimedOut);
    }
    if run.incomplete.is_some() || run.stdout.len() > MAX_INCOMING_FILE_BYTES {
        return Err(BlobError::Skip(format!(
            "committed blob at {target} exceeds the {} MiB merge-preview limit",
            MAX_INCOMING_FILE_BYTES / (1024 * 1024)
        )));
    }
    if !run.success {
        return Err(BlobError::Skip(format!(
            "git cat-file blob failed for {spec}"
        )));
    }
    if is_binary_bytes(&run.stdout) {
        return Err(BlobError::Skip(
            "committed blob is binary, so three-way merge preview was skipped".into(),
        ));
    }
    Ok(BlobRead::Present(run.stdout))
}

fn same_worktree_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}
